use std::sync::atomic::{AtomicBool, Ordering};

static STOPPING: AtomicBool = AtomicBool::new(false);

pub fn begin() -> bool {
    !STOPPING.swap(true, Ordering::SeqCst)
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

pub const TERMINATION: [i32; 3] = [
    rustix::process::Signal::TERM.as_raw(),
    rustix::process::Signal::INT.as_raw(),
    rustix::process::Signal::HUP.as_raw(),
];

pub fn signal_name(signal: i32) -> &'static str {
    match signal {
        s if s == rustix::process::Signal::TERM.as_raw() => "SIGTERM",
        s if s == rustix::process::Signal::INT.as_raw() => "SIGINT",
        s if s == rustix::process::Signal::HUP.as_raw() => "SIGHUP",
        _ => "signal",
    }
}

/// A flag handler avoids `SIG_IGN`, which a later `exec` would inherit.
/// `SA_RESTART` resumes interrupted calls.
pub fn ignore_termination() {
    let ignored = std::sync::Arc::new(AtomicBool::new(false));
    for signal in TERMINATION {
        if let Err(e) = signal_hook::flag::register(signal, ignored.clone()) {
            tracing::warn!(
                signal = signal_name(signal),
                "stop: cannot ignore a termination signal in a helper ({e})"
            );
        }
    }
}

pub fn forward_termination(tx: async_channel::Sender<i32>) -> std::io::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new(TERMINATION)?;
    std::thread::Builder::new()
        .name("drake-signals".into())
        .spawn(move || {
            for signal in signals.forever() {
                tracing::debug!(signal = signal_name(signal), "stop: signal received");
                if tx.send_blocking(signal).is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}
