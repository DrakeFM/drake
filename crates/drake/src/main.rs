use drake::{app, log, TOKIO};
use gtk4::prelude::*;
use std::sync::LazyLock;

fn main() {
    drake::perf::init();
    // Parse flags before GTK so CLI-only launches do not trigger GDK portal warnings.
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    #[cfg(feature = "test-hooks")]
    if let Some(code) = drake::ops::crash_test::driver(&argv) {
        std::process::exit(code);
    }
    match drake::adapters::cli::parse(&argv) {
        drake::adapters::cli::CliAction::PrintHelp => {
            println!("{}", drake::adapters::cli::USAGE);
        }
        drake::adapters::cli::CliAction::PrintVersion => {
            println!("{}", drake::version::marker());
        }
        drake::adapters::cli::CliAction::PrintDaemonProtocol => {
            println!("{}", drake::core::ipc::DAEMON_PROTOCOL);
        }
        drake::adapters::cli::CliAction::Helper(mode) => {
            std::process::exit(drake::headless::mode::run(mode));
        }
        drake::adapters::cli::CliAction::PreviewSession(path) => {
            std::process::exit(drake::window::preview::session::child::run(&path));
        }
        drake::adapters::cli::CliAction::PdfSession(path) => {
            #[cfg(feature = "preview-rich")]
            std::process::exit(drake::window::preview::pdf_session::child::run(&path));
            #[cfg(not(feature = "preview-rich"))]
            {
                let _ = path;
                eprintln!("drake: built without +preview-rich, no PDF renderer");
                std::process::exit(1);
            }
        }
        drake::adapters::cli::CliAction::FileManager1 => {
            // D-Bus tracks this process and its windows, so activation stays attached.
            if let Some(renderer) = pinned_renderer() {
                exec_with_renderer(&argv, renderer);
            }
            LazyLock::force(&TOKIO);
            let _log_guard = log::init_drake(false);
            run_gui();
        }
        drake::adapters::cli::CliAction::Error(msg) => {
            eprintln!("drake: {msg}");
            eprintln!("{}", drake::adapters::cli::USAGE);
            std::process::exit(1);
        }
        drake::adapters::cli::CliAction::Open { debug, .. } => {
            // Re-exec rather than fork: GTK/GLib and Tokio start threads below.
            if !debug
                && std::env::var_os("DRAKE_DETACHED").is_none()
                && on_terminal()
                && relaunch_detached(&argv)
            {
                return;
            }
            if let Some(renderer) = pinned_renderer() {
                exec_with_renderer(&argv, renderer);
            }

            LazyLock::force(&TOKIO);
            let _log_guard = log::init_drake(debug);
            drake::perf::mark("log-ready");
            run_gui();
        }
    }
}

fn on_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || std::io::stderr().is_terminal()
}

// `pre_exec` requires unsafe code; `setsid(1)` creates the session before exec.
fn relaunch_detached(argv: &[std::ffi::OsString]) -> bool {
    use std::process::{Command, Stdio};

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut cmd = Command::new("setsid");
    if std::env::var_os(drake::perf::T0_WALL_ENV).is_none() {
        cmd.env(drake::perf::T0_WALL_ENV, drake::perf::wall_ns().to_string());
    }
    if let Some(renderer) = pinned_renderer() {
        cmd.env("GSK_RENDERER", renderer);
    }
    cmd.arg(exe)
        .args(argv.iter().skip(1))
        .env("DRAKE_DETACHED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().is_ok()
}

fn pinned_renderer() -> Option<&'static str> {
    let renderer = drake::tuning::display::RENDERER;
    (renderer != "auto" && std::env::var_os("GSK_RENDERER").is_none()).then_some(renderer)
}

// GTK reads its renderer at initialization; exec sets it before threads exist.
fn exec_with_renderer(argv: &[std::ffi::OsString], renderer: &str) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(argv.iter().skip(1)).env("GSK_RENDERER", renderer);
    if std::env::var_os(drake::perf::T0_WALL_ENV).is_none() {
        cmd.env(drake::perf::T0_WALL_ENV, drake::perf::wall_ns().to_string());
    }
    let err = cmd.exec();
    eprintln!("drake: could not restart with GSK_RENDERER={renderer}, using GTK's default: {err}");
}

fn watch_main_loop_stalls() {
    if !tracing::enabled!(tracing::Level::DEBUG) && !drake::perf::enabled() {
        return;
    }
    let perf = drake::perf::enabled();
    let (tick, report_over) = if perf {
        (
            drake_core::tuning::perf::STALL_TICK,
            drake_core::tuning::perf::STALL_REPORT,
        )
    } else {
        (
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(150),
        )
    };
    let last = std::cell::Cell::new(std::time::Instant::now());
    glib::timeout_add_local_full(tick, glib::Priority::HIGH, move || {
        let now = std::time::Instant::now();
        let prev = last.replace(now);
        let gap = now - prev;
        if gap < report_over {
            return glib::ControlFlow::Continue;
        }
        if perf {
            // Outermost spans include their children.
            let culprits: Vec<String> = drake::perf::recent_since(prev)
                .iter()
                .filter(|c| c.depth == 0)
                .map(|c| format!("{}={:.1}", c.label, c.dur.as_secs_f64() * 1000.0))
                .collect();
            tracing::debug!(
                target: "drake::perf",
                ms = gap.as_secs_f64() * 1000.0,
                spans = culprits.join(" "),
                "perf: main loop stalled"
            );
        } else {
            tracing::debug!(
                ms = u64::try_from(gap.as_millis()).unwrap_or(u64::MAX),
                "main loop stalled"
            );
        }
        glib::ControlFlow::Continue
    });
}

fn run_gui() {
    tracing::info!(
        renderer = std::env::var("GSK_RENDERER")
            .as_deref()
            .unwrap_or("auto (GTK default)"),
        "display: GTK renderer"
    );
    let (config, warnings) = {
        let _s = drake::perf::span("config-load");
        drake::config::load()
    };
    drake::theme::log_warnings(&warnings);
    drake::config::set(config);
    drake::model::file_entry::load_local_time_zone();
    drake::headless::exe::start_pin();
    let app = app::DrakeApp::new();
    let weak = app.downgrade();
    drake::perf::set_exit_hook(move || {
        if let Some(app) = weak.upgrade() {
            drake::window::teardown_all(app.upcast_ref());
            app.quit();
        }
    });
    app.connect_startup(move |app| {
        drake::perf::mark("gtk-startup");
        app.install_stop_signals();
        {
            let _s = drake::perf::span("theme-apply");
            drake::theme::apply();
        }
        let mut startup_warnings = warnings.clone();
        startup_warnings.extend(drake::window::keys::warnings());
        drake::app::stash_startup_warnings(startup_warnings);
        drake::theme::watch_config();
        #[cfg(feature = "preview-rich")]
        drake::window::preview::init_line_numbers_default();
        watch_main_loop_stalls();
        drake::perf::mark("gtk-startup-done");
    });
    drake::perf::mark("app-run");
    let code = app.run();
    drake::window::finish_session_saves();
    drake::window::finish_socket_cleanups();
    std::process::exit(code.into());
}
