use drake_core::{log, TOKIO};
use drake_daemon as daemon;
use std::sync::Arc;
use std::sync::LazyLock;

fn main() {
    // Without a matching drake-fsio next to draked, helper children run from
    // this executable, as they do from drake.
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let drake_fsio::headless::mode::HelperArgs::Mode(mode) =
        drake_fsio::headless::mode::parse_helper_args(&argv)
    {
        std::process::exit(drake_fsio::headless::mode::run(mode));
    }
    LazyLock::force(&TOKIO);
    let _log_guard = log::init_draked();

    TOKIO.block_on(async {
        let sock = drake_core::ipc::sock_path();
        let daemon_alive = sock.exists() && tokio::net::UnixStream::connect(&sock).await.is_ok();

        if daemon_alive {
            tracing::error!("already running (socket at {})", sock.display());
            std::process::exit(1);
        }

        if sock.exists() {
            tracing::warn!("removing stale socket at {}", sock.display());
            let _ = tokio::fs::remove_file(&sock).await;
        }

        let state = Arc::new(daemon::DaemonState::new());
        drake_fsio::headless::exe::start_pin();

        let (signal_tx, signal_rx) = async_channel::unbounded();
        if let Err(e) = drake_core::stop::forward_termination(signal_tx) {
            tracing::warn!("stop: cannot handle termination signals ({e}); they end draked without cancelling its held jobs");
        }

        {
            let s = state.clone();
            tokio::spawn(async move { daemon::serve_socket(s).await });
        }

        tracing::info!(
            "daemon started, socket at {}",
            drake_core::ipc::sock_path().display()
        );

        let Ok(signal) = signal_rx.recv().await else {
            std::future::pending::<()>().await;
            return;
        };
        let cause = drake_core::stop::signal_name(signal);
        tracing::info!(cause, "draked: stop");
        // A repeated signal is only logged; the stop already runs.
        tokio::spawn(async move {
            while let Ok(again) = signal_rx.recv().await {
                tracing::info!(
                    cause = drake_core::stop::signal_name(again),
                    "draked: stop already in progress"
                );
            }
        });
        let summary = state.jobs.stop(cause).await;
        tracing::info!(?summary, "draked: stopped; exiting");
    });
    std::process::exit(0);
}
