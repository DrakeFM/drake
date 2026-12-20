use std::path::Path;

use tokio::sync::mpsc::UnboundedSender;

use super::wire::{Command, Event};

pub struct Session {
    cmd_tx: UnboundedSender<Command>,
}

impl Session {
    pub fn spawn(path: &Path, on_event: impl Fn(Event) + 'static) -> Session {
        let exe = crate::helper_exe();
        let path = path.to_path_buf();

        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
        let (ev_tx, ev_rx) = async_channel::bounded::<Event>(8);

        crate::TOKIO.spawn(pump(exe, path, cmd_rx, ev_tx));

        gtk4::glib::spawn_future_local(async move {
            while let Ok(ev) = ev_rx.recv().await {
                on_event(ev);
            }
        });

        Session { cmd_tx }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.cmd_tx.send(cmd);
    }
}

async fn pump(
    exe: std::path::PathBuf,
    path: std::path::PathBuf,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
    ev_tx: async_channel::Sender<Event>,
) {
    use std::process::Stdio;
    use tokio::process::Command as TokioCommand;

    let mut child = match TokioCommand::new(&exe)
        .arg("--preview-session")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = ev_tx
                .send(Event::Error(crate::strings::msg_preview_spawn_failed(e)))
                .await;
            return;
        }
    };

    // Async pipes let both I/O futures cancel when kill_on_drop closes them.
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    // Distinguish intentional session shutdown from an unexpected child exit.
    let wanted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));

    if let Some(mut stdin) = stdin {
        let wanted = wanted.clone();
        tokio::spawn(async move {
            use std::sync::atomic::Ordering;
            while let Some(cmd) = cmd_rx.recv().await {
                if cmd == Command::Stop {
                    wanted.store(false, Ordering::Relaxed);
                }
                if cmd.write_async(&mut stdin).await.is_err() || cmd == Command::Stop {
                    return;
                }
            }
            wanted.store(false, Ordering::Relaxed);
        });
    }

    let terminal = if let Some(mut stdout) = stdout {
        let mut term = None;
        loop {
            match Event::read_async(&mut stdout).await {
                Ok(Some(ev)) => {
                    if ev_tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    term = Some(e.to_string());
                    break;
                }
            }
        }
        term
    } else {
        Some(crate::strings::MSG_PREVIEW_CHILD_DIED.to_string())
    };

    let _ = child.wait().await;
    let ev = match terminal {
        Some(msg) => Some(Event::Error(msg)),
        None if wanted.load(std::sync::atomic::Ordering::Relaxed) => Some(Event::Error(
            crate::strings::MSG_PREVIEW_CHILD_DIED.to_string(),
        )),
        None => None,
    };
    if let Some(ev) = ev {
        let _ = ev_tx.send(ev).await;
    }
}
