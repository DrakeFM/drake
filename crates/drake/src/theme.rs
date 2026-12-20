use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

thread_local! {
    static PROVIDER: RefCell<Option<gtk4::CssProvider>> = const { RefCell::new(None) };
    static MONITORS: RefCell<Vec<gtk4::gio::FileMonitor>> = const { RefCell::new(Vec::new()) };
    static WATCH_PLAN: RefCell<Vec<crate::config::WatchDirectory>> = const { RefCell::new(Vec::new()) };
    static RELOAD_RUNNING: Cell<bool> = const { Cell::new(false) };
    static RELOAD_DIRTY: Cell<bool> = const { Cell::new(false) };
    /// Debounce groups an editor's write, rename, and chmod save events.
    static RELOAD_DEBOUNCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
}

pub fn apply() {
    let config = crate::config::get();
    crate::config::set_active_theme(&config.theme);

    let mut css = String::from(":root {\n");
    for (name, value) in &config.theme {
        let _ = writeln!(css, "  --{name}: {value};");
    }
    css.push_str("}\n\n");
    css.push_str(&stylesheet());

    let provider = gtk4::CssProvider::new();
    provider.load_from_string(&css);

    if let Some(display) = gtk4::gdk::Display::default() {
        PROVIDER.with(|slot| {
            if let Some(old) = slot.borrow_mut().take() {
                gtk4::style_context_remove_provider_for_display(&display, &old);
            }
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_USER,
            );
            slot.borrow_mut().replace(provider);
        });
    }
}

fn stylesheet() -> String {
    let ms = |d: std::time::Duration| d.as_millis().to_string();
    include_str!("../resources/style.css")
        .replace(
            "@GUTTER_HOVER_DELAY_MS@",
            &ms(crate::tuning::motion::GUTTER_HOVER_DELAY),
        )
        .replace(
            "@GUTTER_HOVER_MS@",
            &ms(crate::tuning::motion::GUTTER_HOVER),
        )
        .replace("@CONFIRM_MS@", &ms(crate::tuning::motion::CONFIRM))
        .replace("@REGION_RING_MS@", &ms(crate::tuning::motion::REGION_RING))
        .replace("@SHELF_HOVER_MS@", &ms(crate::tuning::motion::SHELF_HOVER))
}

pub fn log_warnings(warnings: &[String]) {
    for w in warnings {
        tracing::warn!("config: {w}");
    }
}

pub fn watch_config() {
    let mut warnings = Vec::new();
    replace_watches(&crate::config::get().watches, &mut warnings);
    log_warnings(&warnings);
    request_reload();
}

// Replace monitors only after the new set is connected, so unchanged paths
// have no unobserved gap.
fn replace_watches(plan: &[crate::config::WatchDirectory], warnings: &mut Vec<String>) -> bool {
    let changed = WATCH_PLAN.with(|old| *old.borrow() != plan);
    let mut monitors = Vec::new();
    for watch in plan {
        let file = gtk4::gio::File::for_path(&watch.path);
        match file.monitor_directory(
            gtk4::gio::FileMonitorFlags::WATCH_MOVES,
            gtk4::gio::Cancellable::NONE,
        ) {
            Ok(monitor) => {
                // GFile normalizes dot segments, so compare normalized paths.
                let children: Vec<_> = watch
                    .children
                    .iter()
                    .map(gtk4::gio::File::for_path)
                    .collect();
                monitor.connect_changed(move |_, file, other, event| {
                    use gtk4::gio::FileMonitorEvent as Ev;
                    if matches!(
                        event,
                        Ev::Changed
                            | Ev::ChangesDoneHint
                            | Ev::Created
                            | Ev::Deleted
                            | Ev::Renamed
                            | Ev::MovedIn
                            | Ev::MovedOut
                    ) && children
                        .iter()
                        .any(|c| c.equal(file) || other.is_some_and(|o| c.equal(o)))
                    {
                        request_reload();
                    }
                });
                monitors.push(monitor);
            }
            Err(error) => warnings.push(crate::strings::msg_config_file_problem(
                &watch.path,
                format!("cannot watch for configuration changes: {error}"),
            )),
        }
    }
    MONITORS.with(|slot| {
        for old in slot.replace(monitors) {
            old.cancel();
        }
    });
    WATCH_PLAN.with(|slot| {
        slot.replace(plan.to_vec());
    });
    changed
}

fn request_reload() {
    // Mark dirty immediately so an in-flight read cannot apply stale settings.
    RELOAD_DIRTY.set(true);
    RELOAD_DEBOUNCE.with(|slot| {
        if let Some(old) = slot.borrow_mut().take() {
            old.remove();
        }
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(150), || {
            RELOAD_DEBOUNCE.with(|slot| slot.borrow_mut().take());
            reload();
        });
        slot.borrow_mut().replace(id);
    });
}

// At most one read runs at a time. Events during it request another pass, so
// an obsolete result never replaces a more recent configuration.
fn reload() {
    if RELOAD_RUNNING.replace(true) {
        return;
    }
    glib::spawn_future_local(async {
        loop {
            RELOAD_DIRTY.set(false);
            let result = crate::TOKIO.spawn_blocking(crate::config::load).await;
            let (config, mut warnings) = match result {
                Ok(loaded) => loaded,
                Err(error) => {
                    let message = crate::strings::msg_config_reload_failed(error);
                    log_warnings(std::slice::from_ref(&message));
                    notify_windows(&crate::config::get(), &[message]);
                    break;
                }
            };
            if RELOAD_DIRTY.get() {
                continue;
            }
            if replace_watches(&config.watches, &mut warnings) {
                // Subscribe to newly discovered files before reading again.
                log_warnings(&warnings);
                continue;
            }
            log_warnings(&warnings);
            let old = crate::config::get();
            crate::config::set(config);
            apply();
            warnings.extend(crate::window::keys::warnings());
            notify_windows(&old, &warnings);
            break;
        }
        RELOAD_RUNNING.set(false);
    });
}

// `old` and `new` are only compared for settings that exist with `preview-rich` or `git`.
#[cfg_attr(
    not(any(feature = "preview-rich", feature = "git")),
    allow(unused_variables)
)]
fn notify_windows(old: &crate::config::Config, warnings: &[String]) {
    let Some(app) =
        gtk4::gio::Application::default().and_then(|a| a.downcast::<gtk4::Application>().ok())
    else {
        return;
    };
    let new = crate::config::get();
    #[cfg(feature = "preview-rich")]
    if old.preview.line_numbers != new.preview.line_numbers {
        crate::window::preview::init_line_numbers_default();
    }
    #[cfg(feature = "git")]
    let git_symbols_changed = old.git.symbols != new.git.symbols;

    for w in app.windows() {
        if let Ok(win) = w.downcast::<crate::window::DrakeWindow>() {
            win.key_interrupt(crate::core::binding::Interrupt::ConfigReloaded);
            win.apply_mode_presentation();
            win.reload_column_config();
            #[cfg(feature = "git")]
            if git_symbols_changed {
                win.reload_git_symbols();
            }
            #[cfg(feature = "preview-rich")]
            win.rerender_preview();
            if warnings.is_empty() {
                win.show_status_message(crate::strings::MSG_CONFIG_RELOADED, tracing::Level::INFO);
            } else {
                for msg in warnings {
                    win.show_status_message(msg, tracing::Level::WARN);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stylesheet_fills_every_duration_placeholder() {
        let css = super::stylesheet();
        assert!(
            !css.contains("_MS@"),
            "an @NAME_MS@ placeholder has no tuning value"
        );
        assert!(css.contains(&format!(
            "drake-confirm {}ms",
            crate::tuning::motion::CONFIRM.as_millis()
        )));
    }
}
