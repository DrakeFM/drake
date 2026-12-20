use drake_core::{log, TOKIO};
use drake_daemon as daemon;
use std::sync::Arc;
use std::sync::LazyLock;

fn main() {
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

        {
            let s = state.clone();
            tokio::spawn(async move { daemon::serve_socket(s).await });
        }

        tracing::info!(
            "daemon started, socket at {}",
            drake_core::ipc::sock_path().display()
        );

        std::future::pending::<()>().await;
    });
}
