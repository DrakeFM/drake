use super::DrakeApp;
use crate::adapters::file_manager1::{self as fm1, Reveal};
use crate::core::path::Probe;
use crate::navigation::classify_probe;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;

impl DrakeApp {
    pub fn serve_file_manager1(&self) {
        let idle_ms = u32::try_from(crate::tuning::desktop::FILE_MANAGER1_IDLE.as_millis())
            .unwrap_or(u32::MAX);
        self.set_inactivity_timeout(idle_ms);
        let hold = Rc::new(RefCell::new(Some(self.hold())));
        let hold_lost = hold.clone();
        let app = self.downgrade();
        gio::bus_own_name(
            gio::BusType::Session,
            fm1::BUS_NAME,
            gio::BusNameOwnerFlags::NONE,
            move |conn, _| register(&conn, app.clone()),
            move |_, name| {
                tracing::info!("file-manager1: owns {name}");
                hold.borrow_mut().take();
            },
            move |_, name| {
                tracing::warn!("file-manager1: couldn't own {name}");
                hold_lost.borrow_mut().take();
            },
        );
    }

    fn open_reveal(&self, reveal: Reveal, startup_id: Option<String>) {
        let hold = self.hold();
        let app = self.clone();
        glib::spawn_future_local(async move {
            let _hold = hold;
            let Reveal { dir, select } = reveal;
            let probe_dir = dir.clone();
            let probe = crate::TOKIO
                .spawn(async move { crate::model::stat_helper::probe_via_helper(&probe_dir).await })
                .await
                .unwrap_or(Probe::HelperGone);
            let (path, warning) = classify_probe(&dir, probe);
            let select = select.filter(|_| probe == Probe::DirOk);
            tracing::info!(dir = %path.display(), select = ?select, ?probe, "file-manager1: open");
            let id = app.open_window_with(path, select, startup_id.as_deref());
            if let Some(msg) = warning {
                tracing::warn!(window_id = ?id, "{msg}");
            }
        });
    }
}

fn register(conn: &gio::DBusConnection, app: glib::WeakRef<DrakeApp>) {
    let info = gio::DBusNodeInfo::for_xml(fm1::INTERFACE_XML)
        .ok()
        .and_then(|node| node.lookup_interface(fm1::INTERFACE));
    let Some(info) = info else {
        tracing::error!("file-manager1: interface description doesn't parse");
        return;
    };
    let registered = conn
        .register_object(fm1::OBJECT_PATH, &info)
        .method_call(move |_, sender, _, _, method, params, invocation| {
            let Some((uris, startup_id)) = params.get::<(Vec<String>, String)>() else {
                invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "expected (as, s)",
                );
                return;
            };
            let Some(plan) = fm1::plan(method, &uris) else {
                invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method);
                return;
            };
            tracing::info!(
                sender = sender.unwrap_or("?"),
                method,
                ?uris,
                windows = plan.len(),
                "file-manager1: call"
            );
            if let Some(app) = app.upgrade() {
                let mut startup_id = Some(startup_id).filter(|s| !s.is_empty());
                for reveal in plan {
                    app.open_reveal(reveal, startup_id.take());
                }
            }
            invocation.return_value(None);
        })
        .build();
    if let Err(e) = registered {
        tracing::error!("file-manager1: couldn't register {}: {e}", fm1::OBJECT_PATH);
    }
}
