pub mod command;
pub mod effect;
pub mod event;
pub mod file_uri;
pub mod ipc;
pub mod log;
pub mod path;
pub mod perf;
pub mod process;
pub mod protocol;
pub mod scheduler;
pub mod state;
pub mod stop;
pub mod version;
pub mod window_sockets;

#[allow(dead_code)]
pub mod tuning {
    include!(concat!(env!("OUT_DIR"), "/tuning.rs"));
}

pub static TOKIO: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("tokio runtime")
});

pub static SCHEDULER: std::sync::LazyLock<scheduler::Scheduler> =
    std::sync::LazyLock::new(scheduler::Scheduler::new);
