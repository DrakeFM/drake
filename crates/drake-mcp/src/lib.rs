//! **Scope:** MCP lets an AI agent act in Drake on the user's behalf, and
//! its tools grow toward everything the user can do there. It moves within
//! Drake (windows, tabs, navigation, views), finds and highlights files,
//! walks the GUI's undo history (`undo`, `redo`) and stops running jobs,
//! a window's or those draked holds (`cancel_job`). Starting file
//! operations (trash/delete/copy/move/rename/mkdir/touch/symlink/hardlink)
//! is not among its tools; the agent reaches the filesystem through the
//! shell.
//!
//! This adapter is intentionally thin. It owns no file-system state, no
//! undo history, no session cwd — everything user-visible lives in a
//! drake window; this process just forwards.

// rmcp's `tool_router(server_handler)` generates async trait methods that need not await.
#![allow(clippy::unused_async_trait_impl)]

use std::fmt::Write as _;
use std::path::PathBuf;

use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use drake_core::command::{Command, CommandResult, ViewKind};
use drake_core::ipc::{
    request, DaemonReply, HeldJob, HeldState, RequestError, WindowInfo, WireCmd,
};
use drake_core::state::{PaneRole, StateView};
use uuid::Uuid;

/// One decision of a tool, on stderr: stdout carries the MCP session.
macro_rules! decision {
    ($($arg:tt)*) => {
        eprintln!("[drake-mcp] {}", format_args!($($arg)*))
    };
}

#[derive(Clone)]
struct Manager;

fn request_failed(e: RequestError) -> String {
    match e {
        RequestError::NotRunning => "draked is not running".into(),
        RequestError::NoReply => "draked did not reply".into(),
        RequestError::TooLarge => "draked's reply exceeds the size limit".into(),
    }
}

impl Manager {
    async fn list_windows(&self) -> Result<Vec<WindowInfo>, String> {
        match request(&WireCmd::ListWindows)
            .await
            .map_err(request_failed)?
        {
            DaemonReply::Windows { windows } => Ok(windows),
            DaemonReply::Error { message } => Err(message),
            _ => Err("unexpected reply from draked".into()),
        }
    }

    /// The window a tool acts on: the one asked for, or else the only open
    /// window.
    async fn window(&self, requested: Option<u32>) -> Result<u32, String> {
        if let Some(id) = requested {
            return Ok(id);
        }
        let ids: Vec<u32> = self.list_windows().await?.iter().map(|w| w.id).collect();
        pick_window(&ids)
    }

    async fn held_jobs(&self) -> Result<Vec<HeldJob>, String> {
        match request(&WireCmd::ListHeldJobs)
            .await
            .map_err(request_failed)?
        {
            DaemonReply::HeldJobs { jobs } => Ok(jobs),
            DaemonReply::Error { message } => Err(message),
            _ => Err("unexpected reply from draked".into()),
        }
    }

    async fn cancel_held(&self, id: Uuid) -> Result<DaemonReply, RequestError> {
        request(&WireCmd::CancelHeldJob { id }).await
    }

    async fn dispatch(&self, command: Command) -> CommandResult {
        match request(&WireCmd::Cmd { command }).await {
            Ok(DaemonReply::Cmd { result }) => result,
            Ok(DaemonReply::Error { message }) => CommandResult::error(message),
            Ok(_) => CommandResult::error("unexpected reply from draked"),
            Err(e) => CommandResult::error(request_failed(e)),
        }
    }
}

/// Without an explicit `window_id` a tool acts on the only open window; with
/// several open, guessing one would act on a window the caller did not choose.
fn pick_window(ids: &[u32]) -> Result<u32, String> {
    match ids {
        [] => Err("no drake window; call open_window first".into()),
        [only] => Ok(*only),
        several => {
            let list: Vec<String> = several.iter().map(u32::to_string).collect();
            Err(format!(
                "{} drake windows are open (ids {}); pass window_id to choose one",
                several.len(),
                list.join(", ")
            ))
        }
    }
}

fn parse_job_id(input: &str) -> Result<Uuid, String> {
    Uuid::parse_str(input.trim())
        .map_err(|_| format!("{input:?} is not a job id; list_jobs shows the ids"))
}

/// draked's answer to `CancelHeldJob`: the confirmation, or why it was
/// refused or failed.
fn held_cancel_reply(id: Uuid, reply: Result<DaemonReply, RequestError>) -> Result<String, String> {
    match reply {
        Ok(DaemonReply::Ack) => Ok(format!("cancelling held job {id}")),
        Ok(DaemonReply::Error { message }) => Err(message),
        Ok(_) => Err("unexpected reply from draked".into()),
        Err(e) => Err(request_failed(e)),
    }
}

/// A refused held cancel, with a pointer to `window_id` when the held list
/// read after the refusal confirms draked does not hold the job.
fn held_refusal(id: Uuid, message: &str, held: &Result<Vec<HeldJob>, String>) -> String {
    match held {
        Ok(jobs) if !jobs.iter().any(|j| j.id == id) => {
            format!("{message}; a window's job needs window_id (see list_jobs)")
        }
        _ => message.to_string(),
    }
}

#[derive(Clone)]
pub struct DrakeServer {
    manager: Manager,
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

impl Default for DrakeServer {
    fn default() -> Self {
        Self::new()
    }
}

impl DrakeServer {
    pub fn new() -> Self {
        Self {
            manager: Manager,
            tool_router: Self::tool_router(),
        }
    }

    /// `input` as an absolute path and the tab the command goes to. A
    /// relative path is joined to the folder of `tab`, or of the focused
    /// pane's active tab when `tab` is omitted; that tab is then named, so
    /// the command acts on the tab whose folder the path was resolved in.
    async fn resolve(
        &self,
        window_id: u32,
        tab: Option<u64>,
        input: &str,
    ) -> Result<(PathBuf, Option<u64>), String> {
        let p = PathBuf::from(input);
        if p.is_absolute() {
            return Ok((p, tab));
        }
        let snapshot = self.snapshot(window_id, tab).await?;
        Ok((snapshot.cwd.join(p), Some(snapshot.tab)))
    }

    async fn snapshot(&self, window_id: u32, tab: Option<u64>) -> Result<StateView, String> {
        match self
            .manager
            .dispatch(Command::Snapshot { window_id, tab })
            .await
        {
            CommandResult::State { snapshot } => Ok(snapshot),
            CommandResult::Error { message } => Err(message),
            _ => Err("snapshot did not return state".into()),
        }
    }

    async fn run(&self, cmd: Command) -> Result<CommandResult, String> {
        let result = self.manager.dispatch(cmd).await;
        match &result {
            CommandResult::Error { message } => Err(message.clone()),
            _ => Ok(result),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct PathParam {
    path: String,
    #[serde(default)]
    window_id: Option<u32>,
    /// The tab to act on, by id (see `get_state`); omitted: the focused
    /// pane's active tab. A closed tab is an error.
    #[serde(default)]
    tab: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct OptPathParam {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct WindowIdParam {
    window_id: u32,
}

#[derive(Deserialize, JsonSchema)]
struct OptWindowIdParam {
    #[serde(default)]
    window_id: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct CancelJobParams {
    /// The job's id, as `list_jobs` shows it.
    id: String,
    /// The window whose job to cancel; omitted: a job draked holds.
    #[serde(default)]
    window_id: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct SetViewParams {
    kind: String,
    #[serde(default)]
    window_id: Option<u32>,
    /// The tab to act on, by id (see `get_state`); omitted: the focused
    /// pane's active tab. A closed tab is an error.
    #[serde(default)]
    tab: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct ShowTabParams {
    /// The tab to show, by id (see `list_tabs`). A closed tab is an error.
    tab: u64,
    #[serde(default)]
    window_id: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct OpenTabParams {
    /// The folder to open. A relative path is resolved in the folder of the
    /// focused pane's active tab.
    path: String,
    /// `primary` or `secondary`; omitted: the focused pane. A hidden
    /// secondary is shown first, as `Ctrl+P` would.
    #[serde(default)]
    pane: Option<String>,
    /// Show the new tab and focus its pane (the default); `false` opens it
    /// in the background.
    #[serde(default)]
    activate: Option<bool>,
    #[serde(default)]
    window_id: Option<u32>,
}

/// The pane an `open_tab` names.
fn parse_pane(input: &str) -> Result<PaneRole, String> {
    match input.trim().to_lowercase().as_str() {
        "primary" => Ok(PaneRole::Primary),
        "secondary" => Ok(PaneRole::Secondary),
        other => Err(format!(
            "unknown pane {other:?}; use 'primary' or 'secondary'"
        )),
    }
}

#[derive(Deserialize, JsonSchema)]
struct StateParams {
    #[serde(default)]
    window_id: Option<u32>,
    /// The tab whose folder, view and selection to report, by id; omitted:
    /// the focused pane's active tab. A closed tab is an error.
    #[serde(default)]
    tab: Option<u64>,
}

fn role(r: PaneRole) -> &'static str {
    match r {
        PaneRole::Primary => "primary",
        PaneRole::Secondary => "secondary",
    }
}

/// The window's panes and their tabs, one line per tab: `*` marks a pane's
/// shown tab, and a tab sitting outside its home pane names its home.
fn format_panes(s: &StateView) -> String {
    let mut out = format!("focused_pane: {}", role(s.focused_pane));
    for pane in &s.panes {
        let _ = write!(out, "\n{} pane:", role(pane.role));
        for t in &pane.tabs {
            let shown = if t.id == pane.active_tab { "*" } else { " " };
            let _ = write!(out, "\n {shown} tab={} cwd={}", t.id, t.cwd.display());
            if t.home != pane.role {
                let _ = write!(out, " home={}", role(t.home));
            }
        }
    }
    out
}

fn format_state(s: &StateView) -> String {
    let mut out = format!(
        "window_id:  {}\ntab:        {}\ncwd:        {}\nview:       {:?}\nundo_depth: {}",
        s.window_id,
        s.tab,
        s.cwd.display(),
        s.view,
        s.undo_depth,
    );
    if !s.selection.is_empty() {
        out.push_str("\nselection:");
        for p in &s.selection {
            let _ = write!(out, "\n  {}", p.display());
        }
    }
    if let Some(clip) = &s.clipboard {
        let _ = write!(out, "\nclipboard: {:?}", clip.kind);
        for p in &clip.paths {
            let _ = write!(out, "\n  {}", p.display());
        }
    }
    out.push('\n');
    out.push_str(&format_panes(s));
    out
}

/// draked's jobs, one line each: id, kind, state, progress and label.
fn format_held_jobs(jobs: &[HeldJob]) -> String {
    if jobs.is_empty() {
        return "draked holds no jobs".into();
    }
    let mut out = String::from("held by draked:");
    for job in jobs {
        let state = match &job.state {
            HeldState::Running => "running".to_string(),
            HeldState::Cancelling => "cancelling".to_string(),
            HeldState::Ended {
                outcome,
                failed,
                secs_ago,
            } => format!(
                "{} {secs_ago} s ago: {outcome}",
                if *failed { "failed" } else { "ended" }
            ),
        };
        let p = &job.progress;
        let _ = write!(
            out,
            "\n{} {} [{}] {} — {}/{} items, {}/{} bytes",
            job.id,
            job.kind.name(),
            state,
            job.label,
            p.items,
            p.total_items,
            p.bytes,
            p.total_bytes
        );
    }
    out
}

fn format_result(r: &CommandResult) -> String {
    match r {
        CommandResult::Ok => "ok".into(),
        CommandResult::JobStarted { id } => format!("job started id={id}"),
        CommandResult::WindowId { id } => format!("window id={id}"),
        CommandResult::TabId { id } => format!("tab id={id}"),
        CommandResult::State { snapshot } => format_state(snapshot),
        CommandResult::Text { text } => text.clone(),
        CommandResult::Cancelled => "cancelled".into(),
        CommandResult::Error { message } => format!("error: {message}"),
    }
}

#[tool_router(server_handler)]
impl DrakeServer {
    #[tool]
    async fn list_windows(&self) -> String {
        let ids: Vec<u32> = match self.manager.list_windows().await {
            Ok(windows) => windows.into_iter().map(|w| w.id).collect(),
            Err(message) => return format!("error: {message}"),
        };
        if ids.is_empty() {
            return "no windows open".into();
        }

        let mut lines = Vec::with_capacity(ids.len());
        for id in ids {
            let line = match self
                .manager
                .dispatch(Command::Snapshot {
                    window_id: id,
                    tab: None,
                })
                .await
            {
                CommandResult::State { snapshot } => {
                    let tabs: usize = snapshot.panes.iter().map(|p| p.tabs.len()).sum();
                    format!(
                        "id={} cwd={} tab={} tabs={tabs}",
                        id,
                        snapshot.cwd.display(),
                        snapshot.tab
                    )
                }
                _ => format!("id={id} cwd=<unreachable>"),
            };
            lines.push(line);
        }
        lines.join("\n")
    }

    #[tool]
    async fn open_window(&self, params: Parameters<OptPathParam>) -> String {
        let path = params.0.path.map(PathBuf::from);
        format_result(&self.manager.dispatch(Command::OpenWindow { path }).await)
    }

    #[tool]
    async fn close_window(&self, params: Parameters<WindowIdParam>) -> String {
        format_result(
            &self
                .manager
                .dispatch(Command::CloseWindow {
                    window_id: params.0.window_id,
                })
                .await,
        )
    }

    #[tool]
    async fn get_state(&self, params: Parameters<StateParams>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self
            .run(Command::Snapshot {
                window_id,
                tab: params.0.tab,
            })
            .await
        {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }

    /// The window's panes and tabs with their ids; `*` marks each pane's
    /// shown tab.
    #[tool]
    async fn list_tabs(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self.snapshot(window_id, None).await {
            Ok(s) => format_panes(&s),
            Err(e) => format!("error: {e}"),
        }
    }

    /// The window's undo history, newest first from the cursor: finished
    /// operations, running ones in place marked `(running)`, and operations
    /// whose outcome is unknown marked `(outcome unknown)`, where undo stops.
    #[tool]
    async fn undo_history(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self.run(Command::UndoHistory { window_id }).await {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }

    #[tool]
    async fn navigate(&self, params: Parameters<PathParam>) -> String {
        let wid = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        let (path, tab) = match self.resolve(wid, params.0.tab, &params.0.path).await {
            Ok(p) => p,
            Err(e) => return format!("error: {e}"),
        };
        // The core must validate navigation paths; this resolver only joins paths.
        match self
            .run(Command::Navigate {
                window_id: wid,
                path: path.clone(),
                already_resolved: false,
                tab,
            })
            .await
        {
            Ok(_) => format!("navigated to {}", path.display()),
            Err(e) => format!("error: {e}"),
        }
    }

    #[tool]
    async fn set_view(&self, params: Parameters<SetViewParams>) -> String {
        let kind = match params.0.kind.to_lowercase().as_str() {
            "detail" => ViewKind::Detail,
            "thumb" | "thumbnail" => ViewKind::Thumb,
            other => return format!("error: unknown view {other:?} — use 'detail' or 'thumb'"),
        };
        let wid = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self
            .run(Command::SetView {
                window_id: wid,
                kind,
                tab: params.0.tab,
            })
            .await
        {
            Ok(_) => "view changed".into(),
            Err(e) => format!("error: {e}"),
        }
    }

    #[tool]
    async fn focus_file(&self, params: Parameters<PathParam>) -> String {
        let wid = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        let (path, tab) = match self.resolve(wid, params.0.tab, &params.0.path).await {
            Ok(p) => p,
            Err(e) => return format!("error: {e}"),
        };
        match self
            .run(Command::FocusFile {
                window_id: wid,
                path,
                tab,
            })
            .await
        {
            Ok(_) => "focused".into(),
            Err(e) => format!("error: {e}"),
        }
    }

    /// Shows a tab by id in the pane that holds it and focuses that pane,
    /// with keyboard focus in its file list. A closed or unknown tab is an
    /// error, and so is a dialog open in the window.
    #[tool]
    async fn show_tab(&self, params: Parameters<ShowTabParams>) -> String {
        let wid = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        let tab = params.0.tab;
        decision!("show_tab: tab {tab} of window {wid}");
        match self
            .run(Command::ShowTab {
                window_id: wid,
                tab,
            })
            .await
        {
            Ok(_) => format!("tab {tab} shown"),
            Err(e) => {
                decision!("show_tab: tab {tab} of window {wid} refused: {e}");
                format!("error: {e}")
            }
        }
    }

    /// Opens a folder in a new tab, right of the active tab of `pane` (the
    /// focused pane by default), and answers the new tab's id. A hidden
    /// secondary is shown first as `Ctrl+P` would; a window too narrow for
    /// two panes is an error. With `activate` (the default) the tab is shown
    /// and its pane focused; `false` opens it in the background.
    #[tool]
    async fn open_tab(&self, params: Parameters<OpenTabParams>) -> String {
        let pane = match params.0.pane.as_deref().map(parse_pane).transpose() {
            Ok(pane) => pane,
            Err(e) => {
                decision!("open_tab: refused: {e}");
                return format!("error: {e}");
            }
        };
        let wid = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        let (path, _) = match self.resolve(wid, None, &params.0.path).await {
            Ok(p) => p,
            Err(e) => return format!("error: {e}"),
        };
        let activate = params.0.activate.unwrap_or(true);
        decision!(
            "open_tab: {} in window {wid}, pane {}, activate {activate}",
            path.display(),
            pane.map_or("focused", role)
        );
        match self
            .run(Command::OpenTab {
                window_id: wid,
                path: path.clone(),
                pane,
                activate,
                select: None,
                activation_token: None,
            })
            .await
        {
            Ok(CommandResult::TabId { id }) => {
                decision!("open_tab: window {wid} opened tab {id}");
                format!("opened tab {id} at {}", path.display())
            }
            Ok(other) => format!("error: unexpected answer: {}", format_result(&other)),
            Err(e) => {
                decision!("open_tab: window {wid} refused: {e}");
                format!("error: {e}")
            }
        }
    }

    /// Undoes the window's newest finished operation; running operations are
    /// skipped, and one that started less than the job-row grace ago is
    /// waited for. Refused (error) while an undo or redo runs in the window,
    /// or when the undo would touch a running operation's paths.
    #[tool]
    async fn undo(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self.run(Command::Undo { window_id }).await {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }

    /// Redoes the operation the last undo reverted. Refused (error) while an
    /// undo or redo runs in the window, or when the redo would touch a
    /// running operation's paths.
    #[tool]
    async fn redo(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self.run(Command::Redo { window_id }).await {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }

    /// A window's jobs; without `window_id` also the jobs draked holds,
    /// handed over by a closed last window, and only those when no window is
    /// open.
    #[tool]
    async fn list_jobs(&self, params: Parameters<OptWindowIdParam>) -> String {
        if let Some(window_id) = params.0.window_id {
            return match self.run(Command::ListJobs { window_id }).await {
                Ok(r) => format_result(&r),
                Err(e) => format!("error: {e}"),
            };
        }
        let windows: Vec<u32> = match self.manager.list_windows().await {
            Ok(windows) => windows.into_iter().map(|w| w.id).collect(),
            Err(message) => return format!("error: {message}"),
        };
        let held = match self.manager.held_jobs().await {
            Ok(jobs) => format_held_jobs(&jobs),
            Err(message) => format!("error: {message}"),
        };
        match windows.as_slice() {
            [] => held,
            [only] => {
                let window = match self.run(Command::ListJobs { window_id: *only }).await {
                    Ok(r) => format_result(&r),
                    Err(e) => format!("error: {e}"),
                };
                format!("window {only}:\n{window}\n{held}")
            }
            several => {
                let list: Vec<String> = several.iter().map(u32::to_string).collect();
                format!(
                    "{held}\n{} drake windows are open (ids {}); pass window_id for a window's jobs",
                    several.len(),
                    list.join(", ")
                )
            }
        }
    }

    /// Cancels a job: with `window_id` that window's job, without it a job
    /// draked holds after a closing window handed it over. A job already
    /// cancelling is asked again; an ended or unknown job is an error.
    #[tool]
    async fn cancel_job(&self, params: Parameters<CancelJobParams>) -> String {
        let id = match parse_job_id(&params.0.id) {
            Ok(id) => id,
            Err(e) => {
                decision!("cancel_job: refused: {e}");
                return format!("error: {e}");
            }
        };
        if let Some(window_id) = params.0.window_id {
            decision!("cancel_job {id}: window {window_id}'s job, sent to the window");
            return match self.run(Command::CancelJob { window_id, id }).await {
                Ok(r) => {
                    let text = format_result(&r);
                    decision!("cancel_job {id}: window {window_id} answered: {text}");
                    text
                }
                Err(e) => {
                    decision!("cancel_job {id}: window {window_id} refused: {e}");
                    format!("error: window {window_id}: {e}")
                }
            };
        }
        decision!("cancel_job {id}: no window given, sent to draked as a held job");
        match held_cancel_reply(id, self.manager.cancel_held(id).await) {
            Ok(text) => {
                decision!("cancel_job {id}: draked accepted");
                text
            }
            Err(message) => {
                let held = self.manager.held_jobs().await;
                let message = held_refusal(id, &message, &held);
                decision!("cancel_job {id}: draked refused: {message}");
                format!("error: {message}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        format_held_jobs, format_panes, format_result, format_state, held_cancel_reply,
        held_refusal, parse_job_id, parse_pane, pick_window,
    };
    use drake_core::state::{PaneRole, PaneView, StateView, TabInfo};
    use std::path::PathBuf;

    fn split_state() -> StateView {
        let tab = |id, cwd: &str, home| TabInfo {
            id,
            cwd: PathBuf::from(cwd),
            home,
        };
        StateView {
            window_id: 5,
            cwd: PathBuf::from("/b"),
            view: drake_core::command::ViewKind::Detail,
            flat: false,
            selection: Vec::new(),
            undo_depth: 0,
            clipboard: None,
            shelf: Vec::new(),
            mode: "shallow".into(),
            tab: 3,
            focused_pane: PaneRole::Secondary,
            panes: vec![
                PaneView {
                    role: PaneRole::Primary,
                    active_tab: 1,
                    tabs: vec![
                        tab(1, "/a", PaneRole::Primary),
                        tab(2, "/c", PaneRole::Secondary),
                    ],
                },
                PaneView {
                    role: PaneRole::Secondary,
                    active_tab: 3,
                    tabs: vec![tab(3, "/b", PaneRole::Secondary)],
                },
            ],
        }
    }

    #[test]
    fn the_panes_list_every_tab_with_its_id_the_shown_one_and_a_foreign_home() {
        assert_eq!(
            format_panes(&split_state()),
            "focused_pane: secondary\n\
             primary pane:\n * tab=1 cwd=/a\n   tab=2 cwd=/c home=secondary\n\
             secondary pane:\n * tab=3 cwd=/b"
        );
    }

    #[test]
    fn the_state_names_the_tab_it_describes() {
        let text = format_state(&split_state());
        assert!(text.contains("tab:        3\ncwd:        /b"), "{text}");
        assert!(text.ends_with("secondary pane:\n * tab=3 cwd=/b"), "{text}");
    }

    #[test]
    fn held_jobs_list_their_state_progress_and_label() {
        use drake_core::ipc::{HeldJob, HeldKind, HeldProgress, HeldState, JobOrigin};
        let job = |n: u128, state| HeldJob {
            id: uuid::Uuid::from_u128(n),
            kind: HeldKind::Transfer,
            label: "Copy a.bin to /d".into(),
            paths: Vec::new(),
            progress: HeldProgress {
                bytes: 5,
                items: 0,
                total_bytes: 10,
                total_items: 1,
            },
            state,
            origin: JobOrigin {
                pid: 1,
                window: 1,
                build: "b".into(),
            },
        };
        assert_eq!(format_held_jobs(&[]), "draked holds no jobs");
        let text = format_held_jobs(&[
            job(1, HeldState::Running),
            job(
                2,
                HeldState::Ended {
                    outcome: "no space left".into(),
                    failed: true,
                    secs_ago: 7,
                },
            ),
        ]);
        assert!(text.starts_with("held by draked:"), "{text}");
        assert!(
            text.contains("transfer [running] Copy a.bin to /d — 0/1 items, 5/10 bytes"),
            "{text}"
        );
        assert!(text.contains("[failed 7 s ago: no space left]"), "{text}");
    }

    #[test]
    fn a_pane_is_primary_or_secondary() {
        assert_eq!(parse_pane("primary"), Ok(PaneRole::Primary));
        assert_eq!(parse_pane(" Secondary "), Ok(PaneRole::Secondary));
        assert!(parse_pane("right").is_err(), "panes go by their role");
        let message = parse_pane("middle").unwrap_err();
        assert!(message.contains("'primary' or 'secondary'"), "{message}");
    }

    #[test]
    fn open_tab_parameters_default_to_the_focused_pane_and_activate() {
        let params: super::OpenTabParams =
            rmcp::serde_json::from_str(r#"{"path":"/x"}"#).expect("parameters");
        assert!(params.pane.is_none() && params.activate.is_none() && params.window_id.is_none());
        let params: super::ShowTabParams =
            rmcp::serde_json::from_str(r#"{"tab":4,"window_id":2}"#).expect("parameters");
        assert_eq!((params.tab, params.window_id), (4, Some(2)));
        assert!(
            rmcp::serde_json::from_str::<super::ShowTabParams>(r#"{"window_id":2}"#).is_err(),
            "show_tab needs its tab"
        );
    }

    #[test]
    fn an_opened_tab_reports_its_id() {
        assert_eq!(
            format_result(&drake_core::command::CommandResult::TabId { id: 7 }),
            "tab id=7"
        );
    }

    #[test]
    fn the_only_window_is_picked() {
        assert_eq!(pick_window(&[7]), Ok(7));
    }

    #[test]
    fn no_window_asks_to_open_one() {
        assert_eq!(
            pick_window(&[]),
            Err("no drake window; call open_window first".to_string())
        );
    }

    #[test]
    fn several_windows_are_listed_and_none_is_guessed() {
        let message = pick_window(&[3, 9, 12]).unwrap_err();
        assert!(message.contains("ids 3, 9, 12"), "{message}");
        assert!(message.contains("pass window_id"), "{message}");
    }

    #[test]
    fn a_job_id_must_be_a_uuid() {
        let id = uuid::Uuid::from_u128(9);
        assert_eq!(parse_job_id(&format!(" {id} ")), Ok(id));
        let message = parse_job_id("7").unwrap_err();
        assert!(message.contains("not a job id"), "{message}");
    }

    #[test]
    fn a_held_cancel_reports_draked_s_answer() {
        use drake_core::ipc::{DaemonReply, RequestError};
        let id = uuid::Uuid::from_u128(9);
        assert_eq!(
            held_cancel_reply(id, Ok(DaemonReply::Ack)),
            Ok(format!("cancelling held job {id}"))
        );
        assert_eq!(
            held_cancel_reply(id, Ok(DaemonReply::err("held job x already ended: done"))),
            Err("held job x already ended: done".to_string())
        );
        assert_eq!(
            held_cancel_reply(id, Err(RequestError::NotRunning)),
            Err("draked is not running".to_string())
        );
        assert!(held_cancel_reply(id, Ok(DaemonReply::HeldJobs { jobs: Vec::new() })).is_err());
    }

    #[test]
    fn only_a_job_draked_does_not_hold_points_to_window_id() {
        use drake_core::ipc::{HeldJob, HeldKind, HeldProgress, HeldState, JobOrigin};
        let id = uuid::Uuid::from_u128(9);
        let ended = HeldJob {
            id,
            kind: HeldKind::Trash,
            label: "Trash a".into(),
            paths: Vec::new(),
            progress: HeldProgress {
                bytes: 0,
                items: 1,
                total_bytes: 0,
                total_items: 1,
            },
            state: HeldState::Ended {
                outcome: "done".into(),
                failed: false,
                secs_ago: 1,
            },
            origin: JobOrigin {
                pid: 1,
                window: 1,
                build: "b".into(),
            },
        };
        let unknown = held_refusal(id, "draked holds no job", &Ok(Vec::new()));
        assert!(
            unknown.ends_with("needs window_id (see list_jobs)"),
            "{unknown}"
        );
        assert_eq!(
            held_refusal(id, "already ended", &Ok(vec![ended])),
            "already ended"
        );
        assert_eq!(
            held_refusal(
                id,
                "draked holds no job",
                &Err("draked did not reply".into())
            ),
            "draked holds no job"
        );
    }
}
