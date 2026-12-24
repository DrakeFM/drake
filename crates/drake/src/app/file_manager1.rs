use super::DrakeApp;
use crate::adapters::file_manager1::{self as fm1, Reveal};
use crate::core::path::Probe;
use crate::navigation::classify_probe;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::cell::RefCell;
use std::path::Path;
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
            if probe != Probe::DirOk {
                tracing::info!(dir = %dir.display(), ?probe,
                    "file-manager1: the folder did not probe clean; a new window opens to explain it");
            } else if routing_allowed() {
                match route_to_window(&path, select.as_deref(), startup_id.as_deref()).await {
                    Routed::Shown { window_id, tab } => {
                        tracing::info!(dir = %path.display(), select = ?select, window_id, tab,
                            "file-manager1: routed by draked as a new tab");
                        return;
                    }
                    Routed::NotRouted(why) => {
                        tracing::info!(dir = %path.display(), %why, "file-manager1: not routed; a new window opens");
                    }
                }
            }
            tracing::info!(dir = %path.display(), select = ?select, ?probe, "file-manager1: open");
            let id = app
                .open_window_with(path, select, startup_id.as_deref())
                .await;
            if let Some(msg) = warning {
                tracing::warn!(window_id = ?id, "{msg}");
            }
        });
    }
}

/// Whether a call may become a tab of an open window. Suites that need
/// several windows in one process switch it off with the test-hooks
/// variable `DRAKE_TEST_FM1_NEW_WINDOWS`.
fn routing_allowed() -> bool {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("DRAKE_TEST_FM1_NEW_WINDOWS").is_some() {
        tracing::info!(
            "file-manager1: routing is off (DRAKE_TEST_FM1_NEW_WINDOWS); a new window opens"
        );
        return false;
    }
    true
}

enum Routed {
    Shown { window_id: u32, tab: u64 },
    NotRouted(String),
}

/// Asks draked to open `dir` as a new tab of the most recently focused
/// window. Without draked, or with no window open or one that refuses, the
/// caller opens a window itself.
async fn route_to_window(dir: &Path, select: Option<&Path>, startup_id: Option<&str>) -> Routed {
    use crate::core::ipc::{request, DaemonReply, RequestError, WireCmd};
    let cmd = WireCmd::ShowInFolder {
        path: dir.to_path_buf(),
        select: select.map(Path::to_path_buf),
        activation_token: startup_id.map(str::to_owned),
    };
    let reply = crate::TOKIO
        .spawn(async move { request(&cmd).await })
        .await
        .unwrap_or(Err(RequestError::NoReply));
    match reply {
        Ok(DaemonReply::Shown { window_id, tab }) => Routed::Shown { window_id, tab },
        Ok(DaemonReply::Error { message }) => Routed::NotRouted(format!("draked: {message}")),
        Ok(other) => Routed::NotRouted(format!("draked answered {other:?}")),
        Err(RequestError::NotRunning) => Routed::NotRouted("draked is not running".into()),
        Err(RequestError::NoReply) => Routed::NotRouted("draked did not reply".into()),
        Err(RequestError::TooLarge) => Routed::NotRouted("draked's reply was too large".into()),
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
