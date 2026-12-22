//! **Scope:** AI agents help the user *manoeuvre* within Drake and *find /
//! highlight* files. MCP is **not** for manipulating the filesystem. The
//! only mutating tools exposed are `undo` and `redo` — they walk the GUI's
//! existing history; they don't author new history. File operations
//! (trash/delete/copy/move/rename/mkdir/touch/symlink/hardlink) belong to
//! the human via the GUI or bash — the AI already has shell access.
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
use drake_core::ipc::{request, DaemonReply, RequestError, WindowInfo, WireCmd};
use drake_core::state::StateView;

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

    async fn resolve(&self, window_id: u32, input: &str) -> Result<PathBuf, String> {
        let p = PathBuf::from(input);
        if p.is_absolute() {
            return Ok(p);
        }
        let cwd = self.window_cwd(window_id).await?;
        Ok(cwd.join(p))
    }

    async fn window_cwd(&self, window_id: u32) -> Result<PathBuf, String> {
        match self
            .manager
            .dispatch(Command::Snapshot {
                window_id,
                tab: None,
            })
            .await
        {
            CommandResult::State { snapshot } => Ok(snapshot.cwd),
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
struct SetViewParams {
    kind: String,
    #[serde(default)]
    window_id: Option<u32>,
}

fn format_state(s: &StateView) -> String {
    let mut out = format!(
        "window_id:  {}\ncwd:        {}\nview:       {:?}\nundo_depth: {}",
        s.window_id,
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
    out
}

fn format_result(r: &CommandResult) -> String {
    match r {
        CommandResult::Ok => "ok".into(),
        CommandResult::JobStarted { id } => format!("job started id={id}"),
        CommandResult::WindowId { id } => format!("window id={id}"),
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
                    format!("id={} cwd={}", id, snapshot.cwd.display())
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
    async fn get_state(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self
            .run(Command::Snapshot {
                window_id,
                tab: None,
            })
            .await
        {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }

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
        let path = match self.resolve(wid, &params.0.path).await {
            Ok(p) => p,
            Err(e) => return format!("error: {e}"),
        };
        // The core must validate navigation paths; this resolver only joins paths.
        match self
            .run(Command::Navigate {
                window_id: wid,
                path: path.clone(),
                already_resolved: false,
                tab: None,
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
                tab: None,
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
        let path = match self.resolve(wid, &params.0.path).await {
            Ok(p) => p,
            Err(e) => return format!("error: {e}"),
        };
        match self
            .run(Command::FocusFile {
                window_id: wid,
                path,
                tab: None,
            })
            .await
        {
            Ok(_) => "focused".into(),
            Err(e) => format!("error: {e}"),
        }
    }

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

    #[tool]
    async fn list_jobs(&self, params: Parameters<OptWindowIdParam>) -> String {
        let window_id = match self.manager.window(params.0.window_id).await {
            Ok(id) => id,
            Err(e) => return format!("error: {e}"),
        };
        match self.run(Command::ListJobs { window_id }).await {
            Ok(r) => format_result(&r),
            Err(e) => format!("error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pick_window;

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
}
