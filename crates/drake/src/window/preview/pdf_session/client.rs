use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use super::wire::{Command, Event};

pub const PDF_RENDER_DEADLINE: Duration = crate::tuning::preview::PDF_PAGE_TIMEOUT;

pub struct PdfSession {
    cmd_tx: UnboundedSender<Command>,
}

impl PdfSession {
    pub fn spawn(path: &Path, on_event: impl Fn(Event) + 'static) -> PdfSession {
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
        let (ev_tx, ev_rx) = async_channel::bounded::<Event>(4);
        crate::TOKIO.spawn(pump(path.to_path_buf(), cmd_rx, ev_tx));
        gtk4::glib::spawn_future_local(async move {
            while let Ok(ev) = ev_rx.recv().await {
                on_event(ev);
            }
        });
        PdfSession { cmd_tx }
    }

    pub fn select(
        &self,
        seq: u32,
        page: u32,
        rect: super::wire::PtRect,
        style: super::wire::SelectStyle,
    ) {
        let _ = self.cmd_tx.send(Command::Select {
            seq,
            page,
            rect,
            style,
        });
    }

    pub fn find(&self, seq: u32, page: u32, query: &str) {
        let _ = self.cmd_tx.send(Command::Find {
            seq,
            page,
            query: query.to_string(),
        });
    }

    pub fn has_text(&self, seq: u32, page: u32) {
        let _ = self.cmd_tx.send(Command::HasText { seq, page });
    }

    pub fn render(&self, page: u32, width_px: u32) {
        let _ = self.cmd_tx.send(Command::Render { page, width_px });
    }
}

async fn pump(
    path: std::path::PathBuf,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
    ev_tx: async_channel::Sender<Event>,
) {
    use std::process::Stdio;
    use tokio::process::Command as TokioCommand;

    let mut child = match TokioCommand::new(crate::helper_exe())
        .arg("--pdf-session")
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
                .send(Event::Error(crate::strings::msg_pdf_failed(e)))
                .await;
            return;
        }
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = ev_tx
            .send(Event::Error(crate::strings::MSG_PDF_CHILD_DIED.to_string()))
            .await;
        return;
    };

    let outstanding = Arc::new(AtomicUsize::new(0));
    let wanted = Arc::new(AtomicBool::new(true));

    {
        let outstanding = outstanding.clone();
        let wanted = wanted.clone();
        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                if matches!(
                    cmd,
                    Command::Render { .. }
                        | Command::Select { .. }
                        | Command::Find { .. }
                        | Command::HasText { .. }
                ) {
                    outstanding.fetch_add(1, Ordering::Relaxed);
                }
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

    let mut sizes: Vec<(f64, f64)> = Vec::new();
    let failure: Option<String> = loop {
        let next = if outstanding.load(Ordering::Relaxed) > 0 {
            match tokio::time::timeout(PDF_RENDER_DEADLINE, Event::read_async(&mut stdout)).await {
                Ok(r) => r,
                Err(_) => break Some(crate::strings::MSG_PDF_RENDER_TIMED_OUT.to_string()),
            }
        } else {
            Event::read_async(&mut stdout).await
        };
        match next {
            Ok(Some(ev)) => {
                if let Event::Page {
                    w, h, stride, bgra, ..
                } = &ev
                {
                    if !Event::page_is_sane(*w, *h, *stride, bgra.len()) {
                        break Some(crate::strings::MSG_PDF_CHILD_DIED.to_string());
                    }
                }
                if let Event::Opened { pages } = &ev {
                    sizes = pages.clone();
                }
                if let Event::Selection { page, rects, .. } = &ev {
                    let sane = sizes
                        .get(*page as usize)
                        .is_some_and(|size| Event::selection_is_sane(rects, *size));
                    if !sane {
                        break Some(crate::strings::MSG_PDF_CHILD_DIED.to_string());
                    }
                }
                if let Event::Found { page, matches, .. } = &ev {
                    let rects: Vec<_> = matches.iter().flatten().copied().collect();
                    let sane = sizes
                        .get(*page as usize)
                        .is_some_and(|size| Event::selection_is_sane(&rects, *size));
                    if !sane {
                        break Some(crate::strings::MSG_PDF_CHILD_DIED.to_string());
                    }
                }
                if matches!(
                    ev,
                    Event::Page { .. }
                        | Event::PageError { .. }
                        | Event::Selection { .. }
                        | Event::Found { .. }
                ) {
                    let _ = outstanding
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
                }
                if ev_tx.send(ev).await.is_err() {
                    break None;
                }
            }
            Ok(None) if !wanted.load(Ordering::Relaxed) => break None,
            Ok(None) | Err(_) => break Some(crate::strings::MSG_PDF_CHILD_DIED.to_string()),
        }
    };
    if let Some(msg) = failure {
        tracing::debug!(%msg, path = %path.display(), "pdf-session: ended");
        let _ = ev_tx.send(Event::Error(msg)).await;
    }
}
