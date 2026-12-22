pub mod actions;
mod app_catalogue;
mod bookmarks;
mod bulk;
mod col_widths;
mod command_line;
pub mod focus;
pub mod jobs_bar;
mod key_router;
pub mod keys;
pub(crate) mod latency;
#[cfg(feature = "test-hooks")]
mod lifecycle;
mod link_form;
pub mod path_bar;
pub mod path_complete;
// Scripted measurement steps write into a marked fixture folder and inject
// changes, so only a build made for measuring carries them.
#[cfg(feature = "perf-script")]
mod perf_script;
pub mod popup;
pub mod preview;
mod preview_width;
mod recursive;
mod region_actions;
mod search;
pub mod shelf;
mod shelf_height;
pub mod sidebar;
mod sidebar_slide;
mod trash_end;
#[cfg(feature = "test-hooks")]
mod validation;
pub mod views;
mod width_probe;

mod imp;
mod pane;

use glib::subclass::prelude::*;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::core::window_core::{self as wcore, WindowCore};
use crate::core::{Command, CommandResult, Event, ViewKind as CoreViewKind};
use crate::model::FileEntry;
use crate::strings;
use views::ViewKind;

fn to_core_view(k: ViewKind) -> CoreViewKind {
    match k {
        ViewKind::Detail => CoreViewKind::Detail,
        ViewKind::Thumb => CoreViewKind::Thumb,
    }
}

fn from_core_view(k: CoreViewKind) -> ViewKind {
    match k {
        CoreViewKind::Detail => ViewKind::Detail,
        CoreViewKind::Thumb => ViewKind::Thumb,
    }
}

thread_local! {
    static WINDOWS: std::cell::RefCell<std::collections::HashMap<u32, glib::WeakRef<DrakeWindow>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static EFFECT_PUMP_STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn register_window(win: &DrakeWindow) {
    let id = win.window_id();
    WINDOWS.with(|m| {
        let previous = m.borrow_mut().insert(id, win.downgrade());
        if let Some(other) = previous.and_then(|w| w.upgrade()) {
            if &other != win {
                tracing::warn!(
                    window_id = id,
                    "window registry: id already held by another live window"
                );
            }
        }
    });
}

fn unregister_window(win: &DrakeWindow) {
    let id = win.window_id();
    WINDOWS.with(|m| {
        let mut m = m.borrow_mut();
        let owned = m
            .get(&id)
            .is_some_and(|w| w.upgrade().is_none_or(|other| &other == win));
        if owned {
            m.remove(&id);
        }
    });
}

thread_local! {
    static PARKED_CORES: std::cell::RefCell<Vec<Rc<std::cell::RefCell<WindowCore>>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn park_core_if_busy(core: &Rc<std::cell::RefCell<WindowCore>>) {
    if core.borrow().jobs.is_empty() {
        return;
    }
    tracing::debug!(
        window_id = core.borrow().window_id,
        "window: core parked until its jobs finish"
    );
    PARKED_CORES.with(|p| p.borrow_mut().push(core.clone()));
}

fn unpark_core_if_idle(core: &Rc<std::cell::RefCell<WindowCore>>) {
    if !core.borrow().jobs.is_empty() {
        return;
    }
    PARKED_CORES.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.len();
        p.retain(|c| !Rc::ptr_eq(c, core));
        if p.len() != before {
            tracing::debug!(
                window_id = core.borrow().window_id,
                "window: parked core released"
            );
        }
    });
}

pub(crate) fn parked_cores() -> usize {
    PARKED_CORES.with(|p| p.borrow().len())
}

pub fn teardown_all(app: &gtk4::Application) {
    for win in app.windows() {
        if let Ok(win) = win.downcast::<DrakeWindow>() {
            win.teardown();
        }
    }
}

pub(crate) fn arm_effect_row(
    window_id: u32,
    id: crate::core::effect::EffectId,
    kind: crate::core::effect::EffectKind,
) {
    if let Some(win) = WINDOWS.with(|m| m.borrow().get(&window_id).and_then(glib::WeakRef::upgrade))
    {
        win.on_effect_started(id, kind);
    }
}

fn set_density_class(scroll: &impl IsA<gtk4::Widget>) {
    let density = crate::config::get().view.density;
    for d in [
        crate::config::Density::Compact,
        crate::config::Density::Wide,
    ] {
        if let Some(class) = d.css_class() {
            scroll.remove_css_class(class);
        }
    }
    if let Some(class) = density.css_class() {
        scroll.add_css_class(class);
    }
    tracing::debug!(?density, "view: density");
}

pub enum NewItemFollowUp {
    Rename(views::SelectMode),
    Reveal,
}

/// Called with the rows whose metadata just arrived.
type MetadataHook = Rc<dyn Fn(&[FileEntry])>;

/// A status message's button: its label and what it runs.
type StatusAction<'a> = (&'a str, Box<dyn Fn()>);

/// Whether a status message is already in the log: a routed log event is, a
/// message a window builds itself is not yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Logged {
    Yes,
    No,
}

/// Opens `paths` with the application `id`, in a terminal when its desktop
/// entry asks for one. Runs off the main loop: finding the application reads
/// every `.desktop` file.
fn open_with(id: &str, paths: &[PathBuf]) -> Result<(), String> {
    use gtk4::gio::prelude::AppInfoExt;
    let Some(app) = gio::AppInfo::all()
        .into_iter()
        .find(|a| a.id().as_deref() == Some(id))
    else {
        return Err(crate::strings::msg_open_with_failed(
            id,
            crate::strings::ERR_APP_NOT_INSTALLED,
        ));
    };
    let name = app.name().to_string();
    if app_needs_terminal(id) {
        return launch_in_terminal(&name, &app.executable(), paths);
    }
    tracing::debug!(app = %name, "open-with: launching via GIO");
    let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
    app.launch(&files, gio::AppLaunchContext::NONE)
        .map_err(|e| crate::strings::msg_open_with_failed(&name, e))
}

fn app_needs_terminal(id: &str) -> bool {
    let Some(path) = desktop_file_path(id) else {
        return false;
    };
    let kf = glib::KeyFile::new();
    if kf.load_from_file(&path, glib::KeyFileFlags::NONE).is_err() {
        return false;
    }
    kf.boolean("Desktop Entry", "Terminal").unwrap_or(false)
}

fn desktop_file_path(id: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        Some(h) => dirs.push(PathBuf::from(h)),
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join(".local/share"));
            }
        }
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("/usr/local/share:/usr/share"));
    dirs.extend(std::env::split_paths(&data_dirs));
    dirs.into_iter()
        .map(|d| d.join("applications").join(id))
        .find(|p| p.is_file())
}

fn resolve_terminal() -> Option<String> {
    if let Some(t) = std::env::var_os("TERMINAL") {
        let t = t.to_string_lossy().trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    const CANDIDATES: &[&str] = &[
        "foot",
        "kitty",
        "alacritty",
        "wezterm",
        "ghostty",
        "gnome-terminal",
        "konsole",
        "xterm",
    ];
    if let Some(t) = CANDIDATES.iter().copied().find(|t| program_on_path(t)) {
        return Some(t.to_string());
    }
    let term = std::env::var("TERM").ok()?;
    let term = term.trim();
    (!term.is_empty() && !term.contains('/') && program_on_path(term)).then(|| term.to_string())
}

fn terminal_dir_args(term: &str, folder: &Path) -> Option<Vec<std::ffi::OsString>> {
    use std::ffi::OsString;
    let name = Path::new(term).file_name()?.to_str()?;
    let flag_then = |flag: &str| vec![OsString::from(flag), folder.as_os_str().to_owned()];
    let joined = |flag: &str| {
        let mut arg = OsString::from(flag);
        arg.push(folder.as_os_str());
        vec![arg]
    };
    Some(match name {
        "alacritty" | "foot" | "footclient" => flag_then("--working-directory"),
        "kitty" => flag_then("--directory"),
        "konsole" => flag_then("--workdir"),
        "wezterm" => vec![
            OsString::from("start"),
            OsString::from("--cwd"),
            folder.as_os_str().to_owned(),
        ],
        "ghostty" | "gnome-terminal" => joined("--working-directory="),
        _ => return None,
    })
}

async fn open_terminal_in(folder: PathBuf) -> Result<(), String> {
    let shown = folder.display().to_string();
    let term = tokio::task::spawn_blocking(resolve_terminal)
        .await
        .map_err(|e| e.to_string())?;
    let Some(term) = term else {
        return Err(crate::strings::msg_no_terminal_for_folder(&shown));
    };
    let dir_args = terminal_dir_args(&term, &folder);
    tracing::debug!(terminal = %term, folder = %shown, flag = dir_args.is_some(), "open-terminal: launching");
    let mut child = tokio::process::Command::new(&term)
        .args(dir_args.unwrap_or_default())
        .current_dir(&folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| crate::strings::msg_terminal_failed(&term, &shown, e))?;
    crate::TOKIO.spawn(async move {
        let status = child.wait().await;
        tracing::debug!(?status, "open-terminal: terminal exited");
    });
    Ok(())
}

fn program_on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

fn launch_in_terminal(name: &str, exe: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let Some(term) = resolve_terminal() else {
        return Err(crate::strings::msg_no_terminal(name));
    };
    tracing::debug!(app = name, terminal = %term, exe = %exe.display(), "open-with: launching in terminal");
    spawn_reaped(
        std::process::Command::new("setsid")
            .arg(&term)
            .arg("-e")
            .arg(exe)
            .args(paths),
    )
    .map_err(|e| crate::strings::msg_open_with_failed(name, e))
}

/// Starts a program Drake does not wait on, and reaps it in the background once it
/// exits, so it never stays behind as a zombie for the rest of the session.
fn spawn_reaped(cmd: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = cmd.spawn()?;
    std::thread::Builder::new()
        .name("drake-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

pub(crate) const ANIMATION_MARGIN: std::time::Duration = std::time::Duration::from_millis(50);

pub(crate) fn copy_on_click(
    label: &gtk4::Label,
    text: impl Fn(&gtk4::Label) -> Option<String> + 'static,
) {
    let gesture = gtk4::GestureClick::new();
    let weak = label.downgrade();
    gesture.connect_released(move |_, _, _, _| {
        let Some(label) = weak.upgrade() else { return };
        let Some(copied) = text(&label).filter(|t| !t.is_empty()) else {
            return;
        };
        copy_text_to_clipboard(copied);
        label.remove_css_class("drake-copied");
        label.add_css_class("drake-copied");
        let label = label.downgrade();
        let after_animation = crate::tuning::motion::CONFIRM + ANIMATION_MARGIN;
        glib::timeout_add_local_once(after_animation, move || {
            if let Some(label) = label.upgrade() {
                label.remove_css_class("drake-copied");
            }
        });
    });
    label.add_controller(gesture);
}

pub(crate) fn copy_text_to_clipboard(text: String) {
    crate::TOKIO.spawn(async move {
        let _ = tokio::task::spawn_blocking(move || crate::clipboard_sys::write_text(&text)).await;
    });
}

pub(crate) fn submit_window_effect<F>(
    window_id: u32,
    priority: crate::core::effect::Priority,
    kind: crate::core::effect::EffectKind,
    deadline: Option<std::time::Duration>,
    label: String,
    fut: F,
) -> crate::core::effect::EffectId
where
    F: std::future::Future<Output = crate::core::effect::EffectState> + Send + 'static,
{
    use crate::core::effect::{EffectClass, EffectMeta};
    let id = crate::SCHEDULER.next_id();
    let meta = EffectMeta {
        id,
        class: EffectClass::Read,
        priority,
        deadline,
        label,
        window: Some(window_id),
    };
    arm_effect_row(window_id, id, kind);
    crate::SCHEDULER.submit(meta, fut);
    id
}

fn start_effect_pump_once() {
    if EFFECT_PUMP_STARTED.with(|s| s.replace(true)) {
        return;
    }
    let rx = crate::SCHEDULER.completions();
    glib::spawn_future_local(async move {
        while let Ok(crate::core::scheduler::Completion { id, window, state }) = rx.recv().await {
            let owner = WINDOWS.with(|m| {
                m.borrow()
                    .values()
                    .filter_map(glib::WeakRef::upgrade)
                    .find_map(|win| win.effect_kind_of(id).map(|kind| (win, kind)))
            });
            match (owner, window) {
                (Some((win, kind)), _) => win.on_effect_finished(id, kind),
                (None, None) => {}
                (None, Some(window)) => tracing::debug!(
                    effect = ?id, window, ?state, "effect completion: no window owns it"
                ),
            }
        }
    });
}

/// Row and mark counts saturate at `u32::MAX`, the widest position a GTK list model has.
pub(super) fn saturating_u32(n: impl TryInto<u32>) -> u32 {
    n.try_into().unwrap_or(u32::MAX)
}

/// A widget-local point for graphene, which works in `f32`.
#[allow(clippy::cast_possible_truncation)] // pointer coordinates are widget pixels, far inside f32's range
fn graphene_point(x: f64, y: f64) -> gtk4::graphene::Point {
    gtk4::graphene::Point::new(x as f32, y as f32)
}

/// A widget size in graphene's `f32`.
#[allow(clippy::cast_precision_loss)] // widget sizes in pixels stay far below f32's exact-integer range
fn px_f32(px: i32) -> f32 {
    px as f32
}

fn c_type_name(w: &gtk4::Widget) -> String {
    use gtk4::glib::prelude::ObjectExt;
    w.type_().name().to_string()
}

fn press_on_own_handle(c: &gtk4::EventControllerLegacy, event: &gtk4::gdk::Event) -> bool {
    use gtk4::prelude::*;
    event.position().zip(c.widget()).is_some_and(|((x, y), p)| {
        let Some(root) = p.root() else { return false };
        let (sx, sy) = root.surface_transform();
        let Some(pt) = root.compute_point(&p, &graphene_point(x - sx, y - sy)) else {
            return false;
        };
        p.pick(
            f64::from(pt.x()),
            f64::from(pt.y()),
            gtk4::PickFlags::DEFAULT,
        )
        .is_some_and(|w| w.type_().name() == "GtkPanedHandle" && w.parent().as_ref() == Some(&p))
    })
}

fn grab_first_selectable_row(list: &gtk4::Widget) -> bool {
    use gtk4::prelude::*;
    let mut child = list.first_child();
    while let Some(c) = child {
        if let Some(row) = c.downcast_ref::<gtk4::ListBoxRow>() {
            if row.is_selectable() && row.grab_focus() {
                return true;
            }
        }
        child = c.next_sibling();
    }
    false
}

struct LinkFormKeys {
    completion: path_complete::PathCompletion,
    name: gtk4::Entry,
}

impl popup::keys::KeyTarget for LinkFormKeys {
    fn run(&self, action: &str) -> Option<bool> {
        let c = &self.completion;
        match action {
            // binding: completion.* / delete.segment (popup.link.target) — as in the path bar.
            "completion.accept" if !c.completions_nonempty() => {
                self.name.grab_focus();
            }
            "completion.accept" => c.accept(),
            "completion.accept-at-end" => return Some(c.accept_at_end()),
            "completion.next" => c.cycle(1),
            "completion.previous" => c.cycle(-1),
            "delete.segment" => c.delete_segment(),
            _ => return None,
        }
        Some(true)
    }

    fn has_completion(&self) -> bool {
        self.completion.completions_nonempty()
    }
}

fn find_editing_name_cell(root: &gtk4::Widget) -> Option<views::DrakeNameCell> {
    use gtk4::prelude::*;
    if let Some(cell) = root.downcast_ref::<views::DrakeNameCell>() {
        if cell.is_editing() {
            return Some(cell.clone());
        }
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find_editing_name_cell(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn first_name_cell(root: &gtk4::Widget) -> Option<views::DrakeNameCell> {
    use gtk4::prelude::*;
    if let Some(cell) = root.downcast_ref::<views::DrakeNameCell>() {
        return Some(cell.clone());
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = first_name_cell(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

pub(crate) fn find_name_cell(
    root: &gtk4::Widget,
    target: &std::path::Path,
) -> Option<views::DrakeNameCell> {
    use gtk4::prelude::*;
    if let Some(cell) = root.downcast_ref::<views::DrakeNameCell>() {
        if cell.path() == target {
            return Some(cell.clone());
        }
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find_name_cell(&c, target) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn mime_to_ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        "image/gif" => ".gif",
        "image/avif" => ".avif",
        "image/bmp" => ".bmp",
        "image/tiff" => ".tiff",
        _ => ".bin",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ShelfOrigin {
    Drop,
    Hotkey,
    ContextMenu,
    Adapter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferOrigin {
    Plain,
    CutPaste,
    Shelf(crate::core::ShelfAfter),
}

async fn read_dropped_local_files(drop: &gtk4::gdk::Drop) -> Vec<PathBuf> {
    if !drop.formats().contain_mime_type("text/uri-list") {
        return Vec::new();
    }
    let Ok((stream, _)) = drop
        .read_future(&["text/uri-list"], glib::Priority::DEFAULT)
        .await
    else {
        return Vec::new();
    };
    let mut text = Vec::new();
    while let Ok(chunk) = stream
        .read_bytes_future(16 * 1024, glib::Priority::DEFAULT)
        .await
    {
        if chunk.is_empty() || text.len() > 1024 * 1024 {
            break;
        }
        text.extend_from_slice(&chunk);
    }
    String::from_utf8_lossy(&text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|uri| glib::filename_from_uri(uri).ok().map(|(path, _)| path))
        .collect()
}

async fn read_dropped_image(
    drop: &gtk4::gdk::Drop,
    mimes: &[&str],
) -> Result<(String, Vec<u8>), String> {
    const CHUNK: usize = 64 * 1024;
    let limit = crate::tuning::clipboard::COPY_CONTENTS_MIB * 1024 * 1024;
    let (stream, mime) = drop
        .read_future(mimes, glib::Priority::DEFAULT)
        .await
        .map_err(|e| strings::msg_drop_read_failed(&e.to_string()))?;
    let mut data = Vec::new();
    loop {
        let chunk = stream
            .read_bytes_future(CHUNK, glib::Priority::DEFAULT)
            .await
            .map_err(|e| strings::msg_drop_read_failed(&e.to_string()))?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
        if data.len() > limit {
            return Err(strings::msg_drop_image_too_large(
                crate::tuning::clipboard::COPY_CONTENTS_MIB,
            ));
        }
    }
    Ok((mime.to_string(), data))
}

fn filter_transfer_sources(
    sources: Vec<PathBuf>,
    dest: &std::path::Path,
    is_move: bool,
) -> Vec<PathBuf> {
    sources
        .into_iter()
        .filter(|s| {
            if dest.starts_with(s) {
                return false;
            }
            if is_move && s.parent() == Some(dest) {
                return false;
            }
            true
        })
        .collect()
}

glib::wrapper! {
    pub struct DrakeWindow(ObjectSubclass<imp::DrakeWindow>)
        @extends gtk4::ApplicationWindow, gtk4::Window, gtk4::Widget,
        @implements gio::ActionGroup, gio::ActionMap,
                    gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget,
                    gtk4::Native, gtk4::Root, gtk4::ShortcutManager;
}

#[derive(Clone, Copy, Debug)]
enum NavIntent {
    Push,
    ReplacePos(usize),
    Open { retry: bool },
}

impl DrakeWindow {
    pub fn window_id(&self) -> u32 {
        self.imp().window_id.get()
    }

    pub fn new(
        app: &gtk4::Application,
        window_id: u32,
        start_path: PathBuf,
        reveal: Option<PathBuf>,
        cold_open: bool,
    ) -> Self {
        let win: Self = {
            let _s = crate::perf::span("window-object");
            glib::Object::builder()
                .property("application", app)
                .property("title", "Drake")
                .property("default-width", 1200i32)
                .property("default-height", 750i32)
                .build()
        };

        win.imp().window_id.set(window_id);
        win.imp().tab().dir_model.set_window_id(window_id);
        register_window(&win);
        start_effect_pump_once();

        let core = WindowCore::new(window_id, start_path.clone());
        *win.imp().core.borrow_mut() = Some(core);
        latency::install(win.upcast_ref());
        latency::install_perf_flush(win.upcast_ref());

        {
            let _s = crate::perf::span("setup-ui");
            win.setup_ui();
            #[cfg(feature = "test-hooks")]
            win.record_components();
        }
        actions::register(&win);
        win.apply_mode_presentation();
        win.connect_is_active_notify(|w| {
            if w.is_active() {
                keys::set_hint_mode(w.core().borrow().mode());
            }
        });
        win.subscribe_to_core();
        win.start_job_pump();
        win.start_shelf();
        win.request_bookmark_edit(sidebar::BookmarkEdit::Load);
        win.subscribe_status_router();
        match reveal {
            Some(file) => {
                tracing::debug!(?file, "launch: reveal file");
                win.navigate(file);
            }
            None if cold_open => win.navigate_intent(&start_path, NavIntent::Open { retry: false }),
            None => win.navigate(start_path),
        }
        win.start_daemon_integration();

        win.connect_close_request(|win| {
            tracing::debug!(window_id = win.window_id(), "window: close requested");
            if win.imp().force_close.get() || win.core().borrow().jobs.is_empty() {
                win.teardown();
                return glib::Propagation::Proceed;
            }
            win.confirm_close_with_jobs();
            glib::Propagation::Stop
        });

        match win.imp().tab().current_view.get() {
            ViewKind::Detail => {
                if let Some(dv) = win.imp().tab().detail_view.borrow().as_ref() {
                    dv.widget().grab_focus();
                }
            }
            ViewKind::Thumb => {
                if let Some(tv) = win.imp().tab().thumbnail_view.borrow().as_ref() {
                    tv.widget().grab_focus();
                }
            }
        }

        win
    }

    fn core(&self) -> Rc<std::cell::RefCell<WindowCore>> {
        self.imp()
            .core
            .borrow()
            .clone()
            .expect("WindowCore not initialised")
    }

    fn dispatch(&self, cmd: Command) -> CommandResult {
        if self.imp().closed.get() {
            return CommandResult::error("window closed");
        }
        if let Command::Navigate { path, .. } = cmd {
            self.navigate(path);
            return CommandResult::Ok;
        }
        if !matches!(
            cmd,
            Command::Delete { .. } | Command::Undo { .. } | Command::Redo { .. }
        ) {
            self.imp().last_was_perm_delete.set(false);
        }
        if let Command::ModeTransition { action, .. } = &cmd {
            if self.popup_open() {
                tracing::debug!(target: "drake::mode", action, "mode: transition refused behind a dialog");
                return CommandResult::error(strings::MSG_MODE_CHANGE_BEHIND_DIALOG);
            }
            let action = action.clone();
            let result = wcore::dispatch(&self.core(), cmd);
            if matches!(result, CommandResult::Ok) {
                self.apply_mode_change();
                self.after_transition(&action);
            }
            return result;
        }
        wcore::dispatch(&self.core(), cmd)
    }

    fn apply_mode_change(&self) {
        let mode = self.core().borrow().mode();
        self.imp().tab().bulk.replace(None);
        let line_modes = [
            crate::core::binding::DRAKE.mode("search"),
            crate::core::binding::DRAKE.mode("recursive"),
        ];
        if !line_modes.contains(&Some(mode)) {
            self.line_closed();
        }
        self.key_interrupt(crate::core::binding::Interrupt::ModeChanged);
        self.apply_mode_presentation();
        tracing::debug!(target: "drake::mode", mode = crate::core::binding::DRAKE.mode_def(mode).name, "mode: applied");
    }

    pub(super) fn mode_policy(&self) -> crate::core::binding::ModePolicy {
        crate::core::binding::DRAKE
            .mode_def(self.core().borrow().mode())
            .policy
    }

    pub(crate) fn apply_mode_presentation(&self) {
        use crate::core::binding::DRAKE;
        let mode = self.core().borrow().mode();
        let def = DRAKE.mode_def(mode);
        if def.policy.cursor_frame {
            self.add_css_class("cursor-frame");
        } else {
            self.remove_css_class("cursor-frame");
        }
        let keymap = keys::keymap(mode);
        let leavable = DRAKE.transitions_from(mode).any(|a| {
            !keymap
                .chords(a, crate::core::binding::Catalogue::ROOT)
                .is_empty()
        });
        let text = if def.policy.indicate_always || leavable {
            def.indicator
        } else {
            ""
        };
        if let Some(label) = self.imp().mode_indicator.borrow().as_ref() {
            label.set_text(text);
            label.set_visible(!text.is_empty());
        }
        keys::set_hint_mode(mode);
    }

    fn subscribe_to_core(&self) {
        let mut rx = self.core().borrow().subscribe();
        let win_weak = self.downgrade();
        glib::spawn_future_local(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let Some(win) = win_weak.upgrade() else { break };
                        win.handle_event(ev);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        });
    }

    fn start_job_pump(&self) {
        let rx = self.core().borrow_mut().jobs.take_receiver();
        let Some(rx) = rx else { return };
        let core_weak = std::rc::Rc::downgrade(&self.core());
        let win_weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(core) = core_weak.upgrade() else {
                    break;
                };
                match msg {
                    crate::ops::jobs::JobMsg::Finished {
                        id,
                        outcome,
                        completion: _completion,
                    } => {
                        let pasted = match &outcome {
                            crate::ops::jobs::WorkerOutcome::WrittenBytes { path, .. } => {
                                Some(path.clone())
                            }
                            _ => None,
                        };
                        let created = match &outcome {
                            crate::ops::jobs::WorkerOutcome::Mutated { commit, .. } => match commit
                            {
                                crate::core::effect::MutationCommit::Mkdir { path }
                                | crate::core::effect::MutationCommit::Touch { path } => {
                                    Some(path.clone())
                                }
                                crate::core::effect::MutationCommit::Symlink {
                                    link_path, ..
                                }
                                | crate::core::effect::MutationCommit::Hardlink {
                                    link_path, ..
                                } => Some(link_path.clone()),
                                _ => None,
                            },
                            _ => None,
                        };
                        let folded = wcore::handle_job_finished(&core, id, outcome);
                        unpark_core_if_idle(&core);
                        if let Some(result) = folded {
                            if let Some(win) = win_weak.upgrade() {
                                if let Some(path) = created {
                                    if let Some((pending, _)) =
                                        win.imp().new_item_jobs.borrow_mut().get_mut(&id)
                                    {
                                        *pending = path;
                                    }
                                }
                                if let Some(path) = pasted {
                                    if path.parent()
                                        == Some(win.imp().tab().dir_model.current_path().as_path())
                                    {
                                        *win.imp().tab().pending_rename_focus.borrow_mut() =
                                            Some((
                                                path,
                                                2,
                                                std::time::Instant::now()
                                                    + std::time::Duration::from_secs(2),
                                                win.imp().tab().marks_gen.get(),
                                            ));
                                    }
                                }
                                win.on_job_finished(id, &result);
                            }
                        }
                    }
                }
            }
        });
    }

    fn submit_effect<F>(
        &self,
        priority: crate::core::effect::Priority,
        kind: crate::core::effect::EffectKind,
        deadline: Option<std::time::Duration>,
        label: String,
        fut: F,
    ) -> crate::core::effect::EffectId
    where
        F: std::future::Future<Output = crate::core::effect::EffectState> + Send + 'static,
    {
        submit_window_effect(self.window_id(), priority, kind, deadline, label, fut)
    }

    pub fn request_bookmark_edit(&self, edit: sidebar::BookmarkEdit) {
        bookmarks::request(self, edit);
    }

    fn handle_event(&self, ev: Event) {
        let _s = crate::perf::span(ev.name());
        match ev {
            Event::FolderChanged { path, .. } => self.on_folder_changed(&path),
            Event::FolderRefreshed { path, .. } => self.on_folder_refreshed(&path),
            Event::ViewChanged { kind, .. } => self.apply_view(from_core_view(kind)),
            Event::FlatViewChanged { on, .. } => self.set_flat_view(on, "adapter"),
            Event::FileOpDone { edit, changes, .. } if self.search_hit_view_shown() => {
                #[cfg(feature = "test-hooks")]
                self.imp().last_file_op.replace(Some(
                    serde_json::json!({ "edit": edit, "changes": changes }),
                ));
                self.recursive_fold_enqueue(edit, changes);
            }
            Event::UndoMoved { .. } if self.search_hit_view_shown() => {}
            Event::FileOpDone { .. } | Event::UndoMoved { .. } => self.refresh(),
            Event::ClipboardChanged { kind, paths, .. } => {
                let cut_set: std::collections::HashSet<PathBuf> = match kind {
                    Some(crate::core::ClipKind::Cut) => paths.iter().cloned().collect(),
                    _ => std::collections::HashSet::new(),
                };
                self.imp().tab().dir_model.mark_cut(&cut_set);
                match kind {
                    Some(k) => self.write_system_clipboard(k, paths),
                    None => Self::clear_system_clipboard(),
                }
            }
            Event::ShelfChanged { paths, .. } => self.on_shelf_changed(&paths),
            Event::ShelfRestore { paths, .. } => self.offer_shelf_restore(paths),
            Event::JobStarted { id, kind, .. } => self.on_job_started(id, kind),
            Event::SelectionChanged { .. }
            | Event::ModeChanged { .. }
            | Event::WindowOpened { .. }
            | Event::WindowClosed { .. }
            | Event::JobProgress { .. }
            | Event::JobFinished { .. } => {}
        }
    }

    pub fn start_daemon_integration(&self) {
        let pid = std::process::id();
        let local_id = self.window_id();
        let sock = crate::core::ipc::window_sock_path(local_id);
        let sock_unreg = sock.clone();

        type Reply = tokio::sync::oneshot::Sender<crate::core::CommandResult>;
        let (cmd_tx, cmd_rx) = async_channel::bounded::<(Command, Reply)>(16);
        let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        *self.imp().socket_control.borrow_mut() = Some(WindowSocketControl {
            closed: closed.clone(),
            shutdown: shutdown_tx,
        });

        {
            let sock_serve = sock.clone();
            let tx = cmd_tx;
            crate::TOKIO.spawn(async move {
                if !tokio::fs::try_exists(crate::core::ipc::sock_path())
                    .await
                    .unwrap_or(false)
                {
                    return;
                }
                match crate::core::ipc::send_cmd(&crate::core::ipc::WireCmd::Hello).await {
                    Some(crate::core::ipc::DaemonReply::Hello {
                        git_sha,
                        semver,
                        protocol,
                    }) => {
                        if protocol != crate::core::ipc::DAEMON_PROTOCOL {
                            tracing::warn!(
                                daemon_protocol = protocol,
                                drake_protocol = crate::core::ipc::DAEMON_PROTOCOL,
                                daemon_sha = %git_sha, daemon_semver = %semver,
                                "daemon speaks another protocol — running standalone; \
                                 run `cargo xtask install-daemon` to update it"
                            );
                            return;
                        }
                        bind_and_register(
                            sock_serve,
                            pid,
                            local_id,
                            closed,
                            tx,
                            shutdown_rx,
                            |cmd| async move {
                                crate::core::ipc::send_cmd(&cmd).await;
                            },
                        )
                        .await;
                    }
                    other => {
                        tracing::warn!(
                            ?other,
                            "daemon did not answer the version probe (stale or \
                             incompatible daemon) — running standalone"
                        );
                    }
                }
            });
        }

        let win_weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok((cmd, reply)) = cmd_rx.recv().await {
                let Some(win) = win_weak.upgrade() else { break };
                if win.imp().closed.get() {
                    let _ = reply.send(CommandResult::error("window closed"));
                    continue;
                }
                if let Some(target) = cmd.window_id().filter(|t| *t != win.window_id()) {
                    tracing::warn!(
                        target,
                        window_id = win.window_id(),
                        "window socket: command for another window refused"
                    );
                    let _ = reply.send(CommandResult::error(format!(
                        "this socket belongs to window {}, not window {target}",
                        win.window_id()
                    )));
                    continue;
                }
                let result = match cmd {
                    Command::Navigate { path, .. } => {
                        win.navigate_request(&path, NavIntent::Push, Some(reply));
                        continue;
                    }
                    Command::CloseWindow { .. } => {
                        win.close();
                        CommandResult::Ok
                    }
                    Command::Action {
                        window_id,
                        action,
                        character,
                    } => {
                        win.run_named_action(window_id, &action, character, reply);
                        continue;
                    }
                    other => win.dispatch(other),
                };
                let _ = reply.send(result);
            }
        });

        *self.imp().daemon_sock.borrow_mut() = Some(sock_unreg);
    }

    fn setup_ui(&self) {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        header.add_css_class("drake-header");

        let back_btn = gtk4::Button::from_icon_name("go-previous-symbolic");
        back_btn.set_tooltip_text(Some("Back"));
        back_btn.set_sensitive(false);
        back_btn.add_css_class("flat");

        let forward_btn = gtk4::Button::from_icon_name("go-next-symbolic");
        forward_btn.set_tooltip_text(Some("Forward"));
        forward_btn.set_sensitive(false);
        forward_btn.add_css_class("flat");

        let up_btn = gtk4::Button::from_icon_name("go-up-symbolic");
        up_btn.set_tooltip_text(Some("Parent directory"));
        up_btn.set_sensitive(false);
        up_btn.add_css_class("flat");

        let nav_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        nav_box.append(&back_btn);
        nav_box.append(&forward_btn);
        nav_box.append(&up_btn);
        header.append(&nav_box);

        let loc_bar = {
            let _s = crate::perf::span("setup-path-bar");
            path_bar::PathBar::new()
        };
        crate::window::focus::mark_region(&loc_bar, "path-bar");
        self.register_binding_scope(&loc_bar, "path-bar");
        {
            let win = self.downgrade();
            loc_bar.connect_navigate(move |p| {
                let Some(win) = win.upgrade() else { return };
                win.imp().tab().nav_focus_intent.set(true);
                win.navigate(p);
            });
        }
        {
            let win = self.downgrade();
            loc_bar.connect_edit_changed(move |_editing| {
                let Some(win) = win.upgrade() else { return };
                win.refresh_outside_commit_watcher();
            });
        }
        header.append(&loc_bar);

        let view_btn = gtk4::Button::from_icon_name("view-grid-symbolic");
        view_btn.set_tooltip_text(Some("Toggle detail / thumbnail view (F4)"));
        view_btn.add_css_class("flat");
        {
            let win = self.downgrade();
            view_btn.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.toggle_view();
                }
            });
        }
        header.append(&view_btn);

        let flat_btn = gtk4::Button::from_icon_name("view-continuous-symbolic");
        flat_btn.set_tooltip_text(Some(&match crate::window::keys::hint("view.flat", "") {
            Some(chord) => format!("{} ({chord})", strings::LBL_FLAT_VIEW_TIP),
            None => strings::LBL_FLAT_VIEW_TIP.to_string(),
        }));
        flat_btn.add_css_class("flat");
        flat_btn.add_css_class("drake-flat-toggle");
        flat_btn.set_action_name(Some("win.toggle-flat"));
        header.append(&flat_btn);

        let preview_btn = gtk4::Button::from_icon_name("view-dual-symbolic");
        preview_btn.set_tooltip_text(Some("Preview"));
        preview_btn.add_css_class("flat");
        {
            let win = self.downgrade();
            preview_btn.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.toggle_preview();
                }
            });
        }
        header.append(&preview_btn);

        let win_controls = gtk4::WindowControls::new(gtk4::PackType::End);
        win_controls.set_focusable(false);
        header.append(&win_controls);

        let (header_overlay, header_ring) = crate::window::focus::ring_wrap(&header);
        crate::window::focus::mark_region(&header_overlay, "header");
        self.register_binding_scope(&header_overlay, "header");
        {
            let header = header.clone();
            let node = crate::window::focus::RegionNode::new(
                "header",
                header_overlay.clone().upcast(),
                header_ring,
                false,
                Box::new(move || crate::window::focus::enter_first(header.upcast_ref())),
                Box::new(|| true),
            );
            self.imp().regions.borrow_mut().push(node);
        }

        self.set_titlebar(Some(&header_overlay));

        {
            let bar = loc_bar.downgrade();
            let action = gio::SimpleAction::new("location-bar", None);
            action.connect_activate(move |_, _| {
                if let Some(bar) = bar.upgrade() {
                    bar.enter_edit_mode();
                }
            });
            self.add_action(&action);
        }

        {
            let win = self.downgrade();
            let action = gio::SimpleAction::new("toggle-hidden", None);
            action.connect_activate(move |_, _| {
                let Some(win) = win.upgrade() else { return };
                let started = glib::monotonic_time();
                let new_val = !win.imp().tab().show_hidden.get();
                win.imp().tab().show_hidden.set(new_val);
                tracing::debug!(show = new_val, "hidden: toggled");
                if let Some(f) = win.imp().tab().dir_filter.borrow().as_ref() {
                    f.changed(if new_val {
                        gtk4::FilterChange::LessStrict
                    } else {
                        gtk4::FilterChange::MoreStrict
                    });
                }
                if win.imp().tab().flat_view.get() {
                    win.refresh();
                } else {
                    win.recursive_hidden_changed();
                    win.refresh_status_total();
                }
                latency::trace(
                    &win,
                    if new_val {
                        "show-hidden"
                    } else {
                        "hide-hidden"
                    },
                    started,
                );
            });
            self.add_action(&action);
        }

        {
            let win = self.downgrade();
            let action = gio::SimpleAction::new("toggle-flat", None);
            action.connect_activate(move |_, _| {
                let Some(win) = win.upgrade() else { return };
                let on = !win.imp().tab().flat_view.get();
                win.set_flat_view(on, "button");
            });
            self.add_action(&action);
        }

        let paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        paned.add_css_class("sidebar-split");
        paned.set_position(150);
        paned.set_vexpand(true);
        paned.set_resize_start_child(false);
        paned.set_shrink_start_child(false);
        paned.set_resize_end_child(true);
        paned.set_focusable(false);
        paned.set_wide_handle(true);

        {
            let watch = gtk4::EventControllerLegacy::new();
            watch.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let win = self.downgrade();
            watch.connect_event(move |c, event| {
                let Some(win) = win.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                match event.event_type() {
                    gtk4::gdk::EventType::ButtonPress => {
                        let on_handle = press_on_own_handle(c, event);
                        if on_handle {
                            win.imp().sidebar_dragging.set(true);
                            win.imp().sidebar_drag_limit.set(0);
                            tracing::debug!("sidebar: divider drag begin");
                        }
                    }
                    gtk4::gdk::EventType::ButtonRelease
                        if win.imp().sidebar_dragging.replace(false) =>
                    {
                        win.imp().sidebar_drag_limit.set(0);
                        tracing::debug!("sidebar: divider drag end");
                        win.refit_detail();
                    }
                    _ => {}
                }
                glib::Propagation::Proceed
            });
            paned.add_controller(watch);
        }
        {
            let win = self.downgrade();
            paned.connect_notify_local(Some("position"), move |paned, _| {
                let Some(win) = win.upgrade() else { return };
                let limit = win.imp().sidebar_drag_limit.get();
                if win.imp().sidebar_dragging.get() && limit > 0 && paned.position() > limit {
                    paned.set_position(limit);
                }
            });
        }

        let sidebar_scroll = gtk4::ScrolledWindow::new();
        sidebar_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        sidebar_scroll.set_min_content_width(150);
        let sidebar = {
            let win = self.downgrade();
            sidebar::Sidebar::new(move |p| {
                let Some(win) = win.upgrade() else { return };
                win.imp().tab().nav_focus_intent.set(true);
                win.navigate(p);
            })
        };
        sidebar_scroll.set_child(Some(sidebar.widget()));
        let shelf = {
            let w = self.downgrade();
            let w2 = self.downgrade();
            let w3 = self.downgrade();
            let w4 = self.downgrade();
            shelf::Shelf::new(shelf::ShelfActions {
                transfer: Box::new(move |is_move, only| {
                    if let Some(win) = w.upgrade() {
                        win.shelf_transfer(is_move, only);
                    }
                }),
                remove: Box::new(move |path| {
                    if let Some(win) = w2.upgrade() {
                        tracing::debug!(?path, "shelf: remove one");
                        win.dispatch(Command::ShelfRemove {
                            window_id: win.window_id(),
                            paths: vec![path],
                        });
                    }
                }),
                clear: Box::new(move || {
                    if let Some(win) = w3.upgrade() {
                        win.confirm_shelf_clear();
                    }
                }),
                add: Box::new(move |paths| {
                    if let Some(win) = w4.upgrade() {
                        win.shelf_add(paths, ShelfOrigin::Drop);
                    }
                }),
            })
        };
        let shelf_split = gtk4::Paned::new(gtk4::Orientation::Vertical);
        shelf_split.add_css_class("shelf-split");
        shelf_split.add_css_class("shelf-empty");
        shelf_split.set_start_child(Some(&sidebar_scroll));
        shelf_split.set_end_child(Some(shelf.widget()));
        shelf_split.set_resize_start_child(true);
        shelf_split.set_resize_end_child(false);
        shelf_split.set_shrink_start_child(false);
        shelf_split.set_shrink_end_child(false);
        shelf_split.set_focusable(false);
        shelf_split.set_wide_handle(true);
        {
            let win = self.downgrade();
            shelf_split.connect_notify_local(Some("max-position"), move |_, _| {
                if let Some(win) = win.upgrade() {
                    win.apply_shelf_layout();
                }
            });
            let win = self.downgrade();
            shelf_split.connect_notify_local(Some("position"), move |_, _| {
                if let Some(win) = win.upgrade() {
                    win.on_shelf_split_moved();
                }
            });
        }
        *self.imp().shelf.borrow_mut() = Some(shelf);
        *self.imp().shelf_split.borrow_mut() = Some(shelf_split.clone());
        let (sidebar_overlay, sidebar_ring) = crate::window::focus::ring_wrap(&shelf_split);
        crate::window::focus::mark_region(&sidebar_overlay, "sidebar");
        self.register_binding_scope(&sidebar_overlay, "sidebar");
        {
            let list: gtk4::Widget = sidebar.widget().clone().upcast();
            let win = self.downgrade();
            let node = crate::window::focus::RegionNode::new(
                "sidebar",
                sidebar_overlay.clone().upcast(),
                sidebar_ring,
                true,
                Box::new(move || grab_first_selectable_row(&list)),
                Box::new(move || win.upgrade().is_some_and(|w| !w.imp().sidebar_hidden.get())),
            );
            self.imp().regions.borrow_mut().push(node);
        }
        *self.imp().sidebar_scroll.borrow_mut() = Some(sidebar_scroll.clone());
        *self.imp().sidebar.borrow_mut() = Some(sidebar);
        sidebar_overlay.set_opacity(0.0);
        paned.set_start_child(Some(&sidebar_overlay));
        *self.imp().sidebar_paned.borrow_mut() = Some(paned.clone());
        {
            let win = self.downgrade();
            sidebar_scroll.connect_map(move |_| {
                let Some(win) = win.upgrade() else { return };
                let win = win.clone();
                glib::idle_add_local_once(move || {
                    win.fit_sidebar_width();
                    win.update_shelf_ceiling();
                });
            });
        }

        let file_area = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

        let filter = {
            let win_weak = self.downgrade();
            gtk4::CustomFilter::new(move |obj| {
                match (obj.downcast_ref::<FileEntry>(), win_weak.upgrade()) {
                    (Some(e), Some(w)) => w.row_shown(e),
                    _ => true,
                }
            })
        };
        *self.imp().tab().dir_filter.borrow_mut() = Some(filter.clone());

        let filter_model =
            gtk4::FilterListModel::new(Some(self.imp().tab().dir_model.clone()), Some(filter));
        let sort_model = crate::model::sorted::SortedModel::new(&filter_model);
        let selection = gtk4::MultiSelection::new(Some(sort_model.clone()));

        let on_rename: views::detail::RenameCommit = {
            let win = self.downgrade();
            std::rc::Rc::new(move |path: PathBuf, new_name: String| {
                let Some(win) = win.upgrade() else { return };
                if let Some(parent) = path.parent() {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    let new_path = parent.join(new_name.trim());
                    *win.imp().tab().pending_rename_focus.borrow_mut() =
                        Some((new_path.clone(), 2, until, win.imp().tab().marks_gen.get()));
                    let tab = win.imp().tab();
                    let mut renamed = tab.renamed_marks.borrow_mut();
                    renamed.retain(|(_, _, deadline)| std::time::Instant::now() <= *deadline);
                    renamed.push((path.clone(), new_path, until));
                }
                win.dispatch(Command::Rename { path, new_name });
            })
        };
        let detail_view = {
            let _s = crate::perf::span("setup-detail-view");
            views::DetailView::new(
                self.window_id(),
                &sort_model,
                selection.clone(),
                on_rename.clone(),
            )
        };
        let thumbnail_view = {
            let _s = crate::perf::span("setup-thumbnail-view");
            views::ThumbnailView::new(selection.clone(), on_rename)
        };
        thumbnail_view.set_window_id(self.window_id());

        {
            let win = self.downgrade();
            detail_view.connect_activate(move |entry| {
                let Some(win) = win.upgrade() else { return };
                win.launch_file(entry.path());
            });
        }
        {
            let win = self.downgrade();
            thumbnail_view.connect_activate(move |entry| {
                let Some(win) = win.upgrade() else { return };
                win.launch_file(entry.path());
            });
        }
        thumbnail_view.set_selection_model(None);

        {
            let win = self.downgrade();
            detail_view.connect_sort_refused(move || {
                if let Some(win) = win.upgrade() {
                    win.show_status_message(
                        strings::MSG_RECURSIVE_DISCOVERY_ORDER,
                        tracing::Level::INFO,
                    );
                }
            });
        }
        {
            let win = self.downgrade();
            detail_view.connect_sort_changed(move || {
                let Some(win) = win.upgrade() else { return };
                if win.imp().tab().applying_sort.get() {
                    return;
                }
                win.save_sort_memory();
            });
            let win = self.downgrade();
            detail_view.connect_sort_changed(move || {
                if let Some(win) = win.upgrade() {
                    win.stat_rows_for_sort();
                }
            });
        }

        let scroll = gtk4::ScrolledWindow::new();
        scroll.add_css_class("file-scroll");
        set_density_class(&scroll);
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        scroll.set_child(Some(&detail_view.widget()));

        self.setup_context_menu(&scroll);

        let file_overlay = self.setup_file_view_region(&scroll);

        {
            let win = self.downgrade();
            let scroll_ctrl = gtk4::EventControllerScroll::new(
                gtk4::EventControllerScrollFlags::VERTICAL
                    | gtk4::EventControllerScrollFlags::DISCRETE,
            );
            scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
                let Some(win) = win.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let mods = ctrl.current_event_state();
                if mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                    if win.imp().tab().current_view.get() == ViewKind::Thumb {
                        if let Some(tv) = win.imp().tab().thumbnail_view.borrow().as_ref() {
                            let cur = win.imp().tab().thumb_cell_size.get();
                            let view_width = u32::try_from(tv.widget().width()).unwrap_or(0);
                            let view_width = if view_width > 40 { view_width } else { 1200 };
                            let max_px = (view_width / 2).saturating_sub(12).max(64);
                            let new_px = if dy < 0.0 {
                                (cur + 16).min(max_px)
                            } else {
                                cur.saturating_sub(16).max(48)
                            };
                            if new_px != cur {
                                tracing::debug!(cur, new_px, max_px, view_width, "thumb zoom");
                                win.imp().tab().thumb_cell_size.set(new_px);
                                tv.set_pixel_size(new_px);
                            }
                        }
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            scroll.add_controller(scroll_ctrl);
        }

        let jobs_overlay = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        jobs_overlay.add_css_class("jobs-overlay");
        jobs_overlay.set_valign(gtk4::Align::End);
        jobs_overlay.set_halign(gtk4::Align::Fill);
        jobs_overlay.set_can_target(true);
        file_overlay.add_overlay(&jobs_overlay);

        file_area.append(&file_overlay);

        let bottom_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        bottom_bar.add_css_class("bottom-bar");

        let status_bar = gtk4::Label::new(Some(""));
        status_bar.set_xalign(0.0);
        status_bar.add_css_class("status-bar");
        status_bar.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        status_bar.set_single_line_mode(true);
        status_bar.set_hexpand(true);
        status_bar.set_max_width_chars(60);

        let win = self.downgrade();
        copy_on_click(&status_bar, move |label| {
            let message = win.upgrade().is_some_and(|w| w.has_active_status_message());
            let full = message
                .then(|| label.tooltip_text())
                .flatten()
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            Some(full.unwrap_or_else(|| label.text().to_string()))
        });

        let status_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        status_row.add_css_class("bottom-strip");
        {
            let indicator = gtk4::Label::new(None);
            indicator.add_css_class("mode-indicator");
            indicator.set_visible(false);
            status_row.append(&indicator);
            *self.imp().mode_indicator.borrow_mut() = Some(indicator);
        }
        status_row.append(&status_bar);
        {
            let action = gtk4::Button::new();
            action.add_css_class("flat");
            action.add_css_class("status-action");
            action.set_focusable(false);
            action.set_valign(gtk4::Align::Center);
            action.set_visible(false);
            status_row.append(&action);
            *self.imp().status_action.borrow_mut() = Some(action);
        }
        {
            let motion = gtk4::EventControllerMotion::new();
            let win = self.downgrade();
            motion.connect_enter(move |_, _, _| {
                if let Some(win) = win.upgrade() {
                    win.set_status_hovered(true);
                }
            });
            let win = self.downgrade();
            motion.connect_leave(move |_| {
                if let Some(win) = win.upgrade() {
                    win.set_status_hovered(false);
                }
            });
            status_row.add_controller(motion);
        }
        #[cfg(feature = "git")]
        {
            let git_label = gtk4::Label::new(Some(""));
            git_label.set_xalign(1.0);
            git_label.add_css_class("git-label");
            git_label.set_single_line_mode(true);
            status_row.append(&git_label);
            *self.imp().git_label.borrow_mut() = Some(git_label);
        }
        bottom_bar.append(&status_row);
        {
            let line = command_line::CommandLine::new();
            bottom_bar.append(line.widget());
            self.register_binding_scope(line.widget(), "search-line");
            let weak = self.downgrade();
            line.text_widget().connect_changed(move |_| {
                if let Some(win) = weak.upgrade() {
                    win.search_changed();
                    win.recursive_changed();
                }
            });
            let focus = gtk4::EventControllerFocus::new();
            let weak = self.downgrade();
            focus.connect_leave(move |_| {
                if let Some(win) = weak.upgrade() {
                    win.search_focus_left();
                    win.recursive_focus_left();
                }
            });
            line.text_widget().add_controller(focus);
            *self.imp().command_line.borrow_mut() = Some(line);
        }
        let strip_heights = gtk4::SizeGroup::new(gtk4::SizeGroupMode::Vertical);
        strip_heights.add_widget(&status_row);
        if let Some(shelf) = self.imp().shelf.borrow().as_ref() {
            strip_heights.add_widget(shelf.strip());
        }

        file_area.append(&bottom_bar);

        let content_paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        content_paned.add_css_class("preview-split");
        content_paned.set_hexpand(true);
        content_paned.set_focusable(false);
        content_paned.set_wide_handle(true);
        let file_view_probe = width_probe::WidthProbe::new(&file_area);
        {
            let win = self.downgrade();
            file_view_probe.connect_width_changed(move |_| {
                let win = win.clone();
                glib::idle_add_local_once(move || {
                    if let Some(win) = win.upgrade() {
                        win.on_file_view_width();
                    }
                });
            });
        }
        file_view_probe.connect_map(|p| {
            tracing::debug!(
                child_visible = p.is_child_visible(),
                width = p.width(),
                "file view: mapped"
            );
        });
        file_view_probe.connect_unmap(|p| {
            let paned = p.parent().and_downcast::<gtk4::Paned>();
            tracing::debug!(
                child_visible = p.is_child_visible(),
                width = p.width(),
                paned_position = paned.as_ref().map(gtk4::Paned::position),
                paned_position_set = paned.as_ref().map(gtk4::Paned::is_position_set),
                paned_width = paned.as_ref().map(gtk4::prelude::WidgetExt::width),
                end_visible = paned
                    .as_ref()
                    .and_then(gtk4::Paned::end_child)
                    .map(|e| e.is_visible()),
                "file view: unmapped"
            );
        });
        *self.imp().file_view_probe.borrow_mut() = Some(file_view_probe.clone());
        content_paned.set_start_child(Some(&file_view_probe));
        content_paned.set_resize_start_child(true);
        content_paned.set_shrink_start_child(false);

        let preview_panel = {
            let _s = crate::perf::span("setup-preview-panel");
            preview::PreviewPanel::new()
        };
        strip_heights.add_widget(preview_panel.strip());
        let preview_widget = preview_panel.widget();
        let preview_ring = preview_panel.ring();
        crate::window::focus::mark_region(&preview_widget, "preview");
        self.register_binding_scope(&preview_widget, "preview");
        {
            let root_for_grab = preview_widget.clone();
            let root_for_wants = preview_widget.clone();
            let node = crate::window::focus::RegionNode::new(
                "preview",
                preview_widget.clone(),
                preview_ring,
                false,
                Box::new(move || {
                    crate::window::focus::enter_named_or_first(
                        &root_for_grab,
                        preview::PREVIEW_LANDING,
                    )
                }),
                Box::new(move || {
                    root_for_wants.is_visible()
                        && !crate::window::focus::focusable_descendants(&root_for_wants).is_empty()
                }),
            );
            self.imp().regions.borrow_mut().push(node);
        }
        preview_widget.set_visible(false);
        content_paned.set_end_child(Some(&preview_widget));
        content_paned.set_resize_end_child(false);
        content_paned.set_shrink_end_child(true);
        preview_width::load_once(self.window_id());
        col_widths::load_once(self.window_id());
        {
            let watch = gtk4::EventControllerLegacy::new();
            watch.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let win = self.downgrade();
            watch.connect_event(move |c, event| {
                let Some(win) = win.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                use gtk4::gdk::EventType;
                match event.event_type() {
                    EventType::ButtonPress | EventType::TouchBegin
                        if press_on_own_handle(c, event) =>
                    {
                        win.imp().preview_divider_held.set(true);
                        if let Some(paned) = c.widget().and_downcast::<gtk4::Paned>() {
                            paned.set_shrink_start_child(true);
                        }
                        tracing::debug!("preview: divider held");
                    }
                    EventType::ButtonRelease | EventType::TouchEnd | EventType::TouchCancel => {
                        win.imp().preview_divider_held.set(false);
                        if let Some(paned) = c.widget().and_downcast::<gtk4::Paned>() {
                            paned.set_shrink_start_child(false);
                            tracing::debug!(
                                position = paned.position(),
                                "preview: divider released"
                            );
                        }
                    }
                    _ => {}
                }
                glib::Propagation::Proceed
            });
            content_paned.add_controller(watch);
        }
        {
            let win = self.downgrade();
            content_paned.connect_notify_local(Some("position"), move |paned, _| {
                let Some(win) = win.upgrade() else { return };
                let imp = win.imp();
                let total = paned.width();
                let resized = imp.preview_paned_total.replace(total) != total
                    || !imp.preview_divider_held.get();
                if imp.preview_width_applying.get() {
                    return;
                }
                if let Some(old) = imp.preview_width_debounce.take() {
                    old.remove();
                }
                if !resized && win.preview_dragged_to_end(paned) {
                    return;
                }
                let weak = win.downgrade();
                if resized {
                    glib::idle_add_local_once(move || {
                        if let Some(win) = weak.upgrade() {
                            win.apply_preview_width();
                        }
                    });
                    return;
                }
                let id = glib::timeout_add_local_once(preview_width::SAVE_DEBOUNCE, move || {
                    let Some(win) = weak.upgrade() else { return };
                    win.imp().preview_width_debounce.take();
                    win.note_preview_width();
                    win.refit_detail();
                });
                *imp.preview_width_debounce.borrow_mut() = Some(id);
            });
        }

        let content_probe = width_probe::WidthProbe::new(&content_paned);
        {
            let win = self.downgrade();
            content_probe.connect_width_changed(move |w| {
                if let Some(win) = win.upgrade() {
                    win.imp().preview_paned_total.set(w);
                }
            });
        }
        paned.set_end_child(Some(&content_probe));
        root.append(&paned);
        let popup_layer = gtk4::Overlay::new();
        popup_layer.set_child(Some(&root));
        *self.imp().popup_layer.borrow_mut() = Some(popup_layer.clone());
        self.set_child(Some(&popup_layer));

        {
            let win = self.downgrade();
            back_btn.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.go_back();
                }
            });
        }
        {
            let win = self.downgrade();
            forward_btn.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.go_forward();
                }
            });
        }
        {
            let win = self.downgrade();
            up_btn.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.go_up();
                }
            });
        }

        *self.imp().back_btn.borrow_mut() = Some(back_btn);
        *self.imp().forward_btn.borrow_mut() = Some(forward_btn);
        *self.imp().up_btn.borrow_mut() = Some(up_btn);
        *self.imp().view_btn.borrow_mut() = Some(view_btn);
        *self.imp().flat_btn.borrow_mut() = Some(flat_btn);
        *self.imp().preview_btn.borrow_mut() = Some(preview_btn);
        *self.imp().preview_paned.borrow_mut() = Some(content_paned);
        *self.imp().preview_panel.borrow_mut() = Some(preview_panel);

        #[cfg(feature = "preview-rich")]
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            let win = self.downgrade();
            panel.set_theater_action(std::rc::Rc::new(move |on| {
                let Some(win) = win.upgrade() else { return };
                win.set_theater_mode(on);
            }));
            let toggle = self.downgrade();
            let goto = self.downgrade();
            panel.set_pin_actions(
                std::rc::Rc::new(move || {
                    if let Some(win) = toggle.upgrade() {
                        win.toggle_preview_pin();
                    }
                }),
                std::rc::Rc::new(move || {
                    if let Some(win) = goto.upgrade() {
                        win.goto_pinned_preview();
                    }
                }),
            );
        }
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            let win = self.downgrade();
            panel.set_advance_action(std::rc::Rc::new(move || {
                if let Some(win) = win.upgrade() {
                    win.advance_to_next_row();
                }
            }));
        }
        *self.imp().path_bar.borrow_mut() = Some(loc_bar);
        *self.imp().tab().file_scroll.borrow_mut() = Some(scroll);
        *self.imp().tab().detail_view.borrow_mut() = Some(detail_view);
        *self.imp().tab().thumbnail_view.borrow_mut() = Some(thumbnail_view);
        *self.imp().tab().selection.borrow_mut() = Some(selection.clone());
        *self.imp().tab().sort_model.borrow_mut() = Some(sort_model);
        *self.imp().status_bar.borrow_mut() = Some(status_bar);
        *self.imp().bottom_bar.borrow_mut() = Some(bottom_bar);
        *self.imp().jobs_overlay.borrow_mut() = Some(jobs_overlay);

        let win_weak = self.downgrade();
        selection.connect_selection_changed(move |sel, position, n_items| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let _s = crate::perf::span("selection-changed");
            let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
            let selected = saturating_u32(sel.selection().size());
            tracing::debug!(selected, total, position, n_items, "selection changed");
            if win.imp().tab().recursive_marks_quiet.get() {
                win.update_status(total, selected);
                return;
            }
            win.recursive_sync_marks(sel, position, n_items);
            win.update_status(total, selected);
            {
                let _s = crate::perf::span("selection-preview");
                win.update_preview(sel);
            }
            let paths = {
                let _s = crate::perf::span("selection-paths");
                win.selected_paths()
            };
            // The Open-with picker of this selection should find its answers
            // ready; the first path's type stands for the selection.
            app_catalogue::prefetch(Self::content_type_of(&paths[..paths.len().min(1)]).as_deref());
            win.dispatch(Command::SetSelection {
                window_id: win.window_id(),
                paths,
            });
        });

        {
            let weak = self.downgrade();
            self.imp()
                .tab()
                .dir_model
                .connect_items_changed(move |model, _, _, added| {
                    if added > 0 && model.n_items() > 0 {
                        if let Some(win) = weak.upgrade() {
                            win.mark_first_listing_frame();
                        }
                    }
                });
        }

        {
            let weak = self.downgrade();
            self.imp().tab().dir_model.connect_closure(
                "load-started",
                false,
                glib::closure_local!(move |_model: crate::model::DirModel| {
                    if let Some(win) = weak.upgrade() {
                        if let Some(view) = win.imp().tab().detail_view.borrow().as_ref() {
                            view.cancel_autofit();
                        }
                        if let Some(sort) = win.imp().tab().sort_model.borrow().as_ref() {
                            sort.set_streaming(true);
                        }
                    }
                }),
            );
        }

        {
            let win_weak = self.downgrade();
            self.imp().tab().dir_model.connect_closure(
                "delta-applied",
                false,
                glib::closure_local!(move |model: crate::model::DirModel| {
                    let Some(win) = win_weak.upgrade() else {
                        return;
                    };
                    model.resolve_links();
                    let added = model.take_recent();
                    if let Some(clip) = win.core().borrow().clipboard.clone() {
                        if clip.kind == crate::core::ClipKind::Cut {
                            let set: std::collections::HashSet<PathBuf> =
                                clip.paths.into_iter().collect();
                            crate::model::dir_model::mark_cut_in(&added, &set);
                        }
                    }
                    if let Some(pinned) = win.imp().tab().pinned_preview.borrow().clone() {
                        for e in &added {
                            if e.path_is(&pinned) {
                                e.set_pinned(true);
                            }
                        }
                    }
                    win.refresh_status_total();
                    #[cfg(feature = "git")]
                    win.queue_git_refresh();
                }),
            );
        }

        {
            let win_weak = self.downgrade();
            self.imp().tab().dir_model.connect_closure(
                "delta-failed",
                false,
                glib::closure_local!(move |_model: crate::model::DirModel| {
                    if let Some(win) = win_weak.upgrade() {
                        win.refresh();
                    }
                }),
            );
        }

        let win_weak2 = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "load-done",
            false,
            glib::closure_local!(move |model: crate::model::DirModel| {
                let Some(win) = win_weak2.upgrade() else {
                    return;
                };
                if let Some(sort) = win.imp().tab().sort_model.borrow().as_ref() {
                    sort.set_streaming(false);
                }
                model.resolve_links();
                let mut load_done_span = crate::perf::span("load-done");
                let entered = win
                    .imp()
                    .tab()
                    .zoxide_entered
                    .borrow()
                    .clone()
                    .filter(|d| *d == win.imp().tab().dir_model.current_path());
                if let Some(dir) = entered {
                    let weak = win.downgrade();
                    glib::idle_add_local_once(move || {
                        let Some(win) = weak.upgrade() else { return };
                        let still = win.imp().tab().zoxide_entered.borrow().as_ref() == Some(&dir);
                        if still {
                            win.imp().tab().zoxide_entered.replace(None);
                            crate::core::zoxide::submit_add(dir);
                        }
                    });
                }
                let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
                load_done_span.count(total as usize);
                win.recount_dot_entries();
                win.update_status(total, 0);
                use crate::model::dir_model::FlatEnd;
                match win.imp().tab().dir_model.flat_end() {
                    Some(FlatEnd::Partial(u)) => {
                        win.show_status_message(
                            &strings::msg_flat_partial(&u),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Capped(crate::model::walk_helper::CapCause::Rows)) => win
                        .show_status_message(
                            &strings::msg_flat_capped(crate::model::dir_model::max_flat_files()),
                            tracing::Level::WARN,
                        ),
                    Some(FlatEnd::Capped(crate::model::walk_helper::CapCause::Queue(why))) => {
                        win.show_status_message(
                            &strings::msg_flat_capped_queue(&why),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Failed(why)) => {
                        win.show_status_message(
                            &strings::msg_flat_failed(&why),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Cancelled) => {
                        win.show_status_message(strings::MSG_FLAT_STOPPED, tracing::Level::WARN);
                    }
                    Some(FlatEnd::Complete) | None => {}
                }
                win.autofit_detail_columns();
                {
                    let _s = crate::perf::span("load-done-stat-for-sort");
                    win.stat_rows_for_sort();
                }
                #[cfg(feature = "git")]
                win.update_git_symbols(&win.imp().tab().dir_model.current_path());

                if let Some(clip) = win.core().borrow().clipboard.clone() {
                    if clip.kind == crate::core::ClipKind::Cut {
                        let _s = crate::perf::span("load-done-mark-cut");
                        let set: std::collections::HashSet<PathBuf> =
                            clip.paths.into_iter().collect();
                        win.imp().tab().dir_model.mark_cut(&set);
                    }
                }
                let pinned = win.imp().tab().pinned_preview.borrow().clone();
                if pinned.is_some() {
                    let _s = crate::perf::span("load-done-mark-pinned");
                    win.imp().tab().dir_model.mark_pinned(pinned.as_deref());
                }

                let restore = win.imp().tab().pending_select_restore.borrow_mut().take();
                if let Some(state) = restore {
                    let cur = win.imp().tab().dir_model.current_path();
                    let gen_now = win.imp().tab().dir_model.generation();
                    let belongs = state.dir == cur && state.generation == gen_now;
                    if belongs && win.imp().tab().pending_rename.borrow().is_none() {
                        let _s = crate::perf::span("load-done-restore");
                        let intent_path = state.intent.then(|| state.focus_path.clone()).flatten();
                        win.restore_after_refresh(state);
                        if let Some(path) = intent_path {
                            win.consume_rename_focus_intent(&path);
                        }
                        if let Some(sel) = win.imp().tab().selection.borrow().as_ref() {
                            win.update_status(total, saturating_u32(sel.selection().size()));
                        }
                    }
                }
                win.apply_trash_remark();
                let gen_now = win.imp().tab().dir_model.generation();
                if win.imp().tab().refresh_after_load.get() == Some(gen_now) {
                    win.imp().tab().refresh_after_load.set(None);
                    win.queue_watch_refresh();
                }

                win.dispatch(Command::SetSelection {
                    window_id: win.window_id(),
                    paths: win.selected_paths(),
                });
                win.mark_first_listing_frame();
                win.queue_preview_refresh();
                win.start_pending_rename_after_listing();
                win.search_changed();
            }),
        );

        let applying_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "refresh-applying",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = applying_win.upgrade() else {
                    return;
                };
                let cursor_gen = win.imp().tab().cursor_gen.get();
                let (should_capture, marks_stale) = win
                    .imp()
                    .tab()
                    .pending_select_restore
                    .borrow()
                    .as_ref()
                    .map_or((false, false), |state| {
                        (
                            !state.intent || state.cursor_gen != cursor_gen,
                            state.marks_gen != win.imp().tab().marks_gen.get(),
                        )
                    });
                if !should_capture {
                    if marks_stale {
                        win.recapture_restore_marks("refresh");
                    }
                    return;
                }
                let select_all = win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|sel| {
                        sel.n_items() > 0 && sel.selection().size() == u64::from(sel.n_items())
                    });
                let selection = if select_all {
                    Vec::new()
                } else {
                    win.marks_by_path()
                };
                let focus_path = win.snapshot_cursor_path();
                let focus_index = focus_path
                    .as_ref()
                    .and_then(|p| win.index_of_path(p))
                    .unwrap_or(0);
                let (landing_after, landing_before) =
                    win.vanish_landing(focus_path.is_some().then_some(focus_index));
                let had_view_focus = win.focus_is_in_file_view() && !win.focus_in_headers();
                let tab = win.imp().tab();
                let mut restore = tab.pending_select_restore.borrow_mut();
                if let Some(state) = restore.as_mut() {
                    state.selection = selection;
                    state.select_all = select_all;
                    state.focus_path = focus_path;
                    state.focus_index = focus_index;
                    state.landing_after = landing_after;
                    state.landing_before = landing_before;
                    state.had_view_focus = had_view_focus;
                    state.intent = false;
                    state.marks_gen = win.imp().tab().marks_gen.get();
                }
            }),
        );

        let fold_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "listing-applying",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = fold_win.upgrade() else {
                    return;
                };
                let stale = win
                    .imp()
                    .tab()
                    .pending_select_restore
                    .borrow()
                    .as_ref()
                    .is_some_and(|state| state.marks_gen != win.imp().tab().marks_gen.get());
                if stale {
                    win.recapture_restore_marks("load");
                }
                win.imp()
                    .tab()
                    .fold_had_view_focus
                    .set(win.focus_is_in_file_view());
            }),
        );

        let cleared_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "listing-cleared",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = cleared_win.upgrade() else {
                    return;
                };
                if win.imp().tab().fold_had_view_focus.replace(false)
                    && !win.focus_is_in_file_view()
                {
                    let grabbed = win.grab_active_view_focus();
                    tracing::debug!(
                        grabbed,
                        "fold: focus back to the list after its rows were cleared"
                    );
                }
            }),
        );

        let tier_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "link-tier-changed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = tier_win.upgrade() else {
                    return;
                };
                if win.imp().tab().tier_resort_armed.replace(true) {
                    return;
                }
                let weak = win.downgrade();
                glib::timeout_add_local_once(crate::tuning::listing::RESORT_GAP, move || {
                    let Some(win) = weak.upgrade() else { return };
                    win.imp().tab().tier_resort_armed.set(false);
                    tracing::debug!("sort: re-sort, links resolved (folders' tier, Type, Size)");
                    let sort = win.imp().tab().sort_model.borrow().clone();
                    if let Some(sort) = sort {
                        sort.resort();
                    }
                });
            }),
        );
        let refreshed_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "refreshed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = refreshed_win.upgrade() else {
                    return;
                };
                let _refresh = crate::perf::span("refresh-window");
                win.imp().tab().dir_model.resolve_links();
                let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
                win.recount_dot_entries();
                let recent = win.imp().tab().dir_model.take_recent();
                if !recent.is_empty() {
                    if let Some(clip) = win.core().borrow().clipboard.clone() {
                        if clip.kind == crate::core::ClipKind::Cut {
                            let paths: std::collections::HashSet<PathBuf> =
                                clip.paths.into_iter().collect();
                            for entry in &recent {
                                entry.set_cut(paths.contains(&entry.path()));
                            }
                        }
                    }
                    let pinned = win.imp().tab().pinned_preview.borrow().clone();
                    for entry in &recent {
                        entry.set_pinned(pinned.as_deref().is_some_and(|p| entry.path_is(p)));
                    }
                }
                {
                    let _stat = crate::perf::span("refresh-window-stat");
                    win.stat_rows_for_sort();
                }
                if let Some(view) = win.imp().tab().detail_view.borrow().as_ref() {
                    let _visible = crate::perf::span("refresh-window-visible");
                    view.request_visible_metadata();
                }
                #[cfg(feature = "git")]
                win.update_git_symbols(&win.imp().tab().dir_model.current_path());
                let restore = win.imp().tab().pending_select_restore.borrow_mut().take();
                if let Some(state) = restore {
                    let model = &win.imp().tab().dir_model;
                    if state.dir == model.current_path()
                        && state.generation == model.generation()
                        && win.imp().tab().pending_rename.borrow().is_none()
                    {
                        let intent_path = state.intent.then(|| state.focus_path.clone()).flatten();
                        let _restore = crate::perf::span("refresh-window-restore");
                        win.restore_after_refresh(state);
                        if let Some(path) = intent_path {
                            win.consume_rename_focus_intent(&path);
                        }
                    }
                }
                win.apply_trash_remark();
                let selected = win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .map_or(0, |sel| saturating_u32(sel.selection().size()));
                {
                    let _status = crate::perf::span("refresh-window-status");
                    win.update_status(total, selected);
                }
                win.queue_preview_refresh();
                win.start_pending_rename_after_listing();
            }),
        );

        let failed_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "refresh-failed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel, message: String| {
                if let Some(win) = failed_win.upgrade() {
                    win.imp().tab().pending_select_restore.borrow_mut().take();
                    win.show_status_message(&message, tracing::Level::WARN);
                }
            }),
        );
        let load_failed_win = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "load-failed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel, message: String| {
                if let Some(win) = load_failed_win.upgrade() {
                    if let Some(dir) = win.imp().tab().zoxide_entered.borrow_mut().take() {
                        tracing::debug!(target: "drake::zoxide", ?dir, "zoxide: not told, the listing failed");
                    }
                    win.show_status_message(&message, tracing::Level::WARN);
                }
            }),
        );

        let win_weak3 = self.downgrade();
        self.imp().tab().dir_model.connect_closure(
            "flat-batch",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = win_weak3.upgrade() else {
                    return;
                };
                win.refresh_status_total();
            }),
        );

        self.install_key_router();

        {
            let win = self.downgrade();
            let ctrl = gtk4::EventControllerLegacy::new();
            ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            ctrl.connect_event(move |_, event| {
                let Some(win) = win.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if event.event_type() == gtk4::gdk::EventType::ButtonPress && !win.popup_open() {
                    if let Some(e) = event.downcast_ref::<gtk4::gdk::ButtonEvent>() {
                        match e.button() {
                            8 => {
                                win.go_back();
                                return glib::Propagation::Stop;
                            }
                            9 => {
                                win.go_forward();
                                return glib::Propagation::Stop;
                            }
                            _ => {}
                        }
                    }
                }
                glib::Propagation::Proceed
            });
            self.add_controller(ctrl);
        }

        let last_focus: std::rc::Rc<glib::WeakRef<gtk4::Widget>> = std::rc::Rc::default();
        self.connect_notify_local(Some("focus-widget"), move |win, _| {
            let fallout = last_focus
                .upgrade()
                .is_none_or(|before| !before.is_mapped());
            win.imp().tab().focus_by_fallout.set(fallout);
            let Some(w) = gtk4::prelude::GtkWindowExt::focus(win) else {
                let before = last_focus.upgrade();
                let gone = before.as_ref().and_then(|b| {
                    let mut cur = Some(b.clone());
                    while let Some(c) = cur {
                        if !c.is_visible() || !c.is_child_visible() || !c.is_mapped() {
                            return Some(c);
                        }
                        cur = c.parent();
                    }
                    None
                });
                tracing::debug!(
                    before = before
                        .as_ref()
                        .map_or_else(|| "(dropped)".to_string(), c_type_name),
                    gone = gone
                        .as_ref()
                        .map_or_else(|| "(none)".to_string(), c_type_name),
                    gone_visible = gone.as_ref().map(gtk4::prelude::WidgetExt::is_visible),
                    gone_child_visible = gone
                        .as_ref()
                        .map(gtk4::prelude::WidgetExt::is_child_visible),
                    gone_mapped = gone.as_ref().map(gtk4::prelude::WidgetExt::is_mapped),
                    gone_width = gone.as_ref().map(gtk4::prelude::WidgetExt::width),
                    "focus → (none)"
                );
                return;
            };
            last_focus.set(Some(&w));
            fn tagged(w: &gtk4::Widget) -> Option<std::path::PathBuf> {
                if let Some(p) = crate::window::views::row_path(w) {
                    return Some(p);
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    if let Some(hit) = tagged(&c) {
                        return Some(hit);
                    }
                    child = c.next_sibling();
                }
                None
            }
            let mut focused = tagged(&w);
            if focused.is_none() {
                let mut cur = w.parent();
                while let Some(c) = cur {
                    if let Some(p) = crate::window::views::row_path(&c) {
                        focused = Some(p);
                        break;
                    }
                    cur = c.parent();
                }
            }
            tracing::debug!(
                widget = c_type_name(&w),
                row = %focused.as_ref().map_or_default(|p| p.display().to_string()),
                "focus →"
            );
            if let Some(p) = focused {
                if win.focus_is_in_file_view() {
                    win.preview_path(Some(&p));
                }
            }
            win.refresh_status();
        });

        self.build_region_ring();
    }

    fn setup_file_view_region(&self, scroll: &gtk4::ScrolledWindow) -> gtk4::Overlay {
        let (overlay, ring) = crate::window::focus::ring_wrap(scroll);
        crate::window::focus::mark_region(&overlay, "file-view");
        self.register_binding_scope(&overlay, "file-view");
        {
            let ops = crate::window::focus::BodyHeaderOps {
                in_header: {
                    let win = self.downgrade();
                    Box::new(move || win.upgrade().is_some_and(|w| w.focus_is_in_headers()))
                },
                header_count: {
                    let win = self.downgrade();
                    Box::new(move || {
                        win.upgrade()
                            .filter(|w| w.imp().tab().current_view.get() == ViewKind::Detail)
                            .and_then(|w| {
                                w.imp()
                                    .tab()
                                    .detail_view
                                    .borrow()
                                    .as_ref()
                                    .map(|dv| dv.header_titles().len())
                            })
                            .unwrap_or(0)
                    })
                },
                focused_header: {
                    let win = self.downgrade();
                    Box::new(move || {
                        win.upgrade().and_then(|w| {
                            w.imp()
                                .tab()
                                .detail_view
                                .borrow()
                                .as_ref()
                                .and_then(views::detail::DetailView::focused_header_index)
                        })
                    })
                },
                focus_header: {
                    let win = self.downgrade();
                    Box::new(move |i| {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                if let Some(t) = dv.header_titles().get(i) {
                                    t.grab_focus();
                                }
                            }
                        }
                    })
                },
                enter_headers: {
                    let win = self.downgrade();
                    Box::new(move || {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.focus_first_header();
                            }
                        }
                    })
                },
                sort_header: {
                    let win = self.downgrade();
                    Box::new(move |i| {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.sort_header_at(i);
                            }
                        }
                    })
                },
                return_to_body: {
                    let win = self.downgrade();
                    Box::new(move || {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.set_header_focusable(false);
                            }
                            let ret = w.imp().tab().header_return.take();
                            let back = ret.as_ref().and_then(|p| w.index_of_path(p));
                            tracing::debug!(?ret, ?back, "headers: return to body");
                            match back {
                                Some(i) => w.focus_active_view(i),
                                None => {
                                    w.grab_active_view_focus();
                                }
                            }
                        }
                    })
                },
            };
            let ops = std::rc::Rc::new(ops);
            self.imp().tab().header_ops.replace(Some(ops.clone()));
            let yielder = crate::window::focus::body_header_yield(ops);
            if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                dv.set_header_yield(yielder);
            }
        }
        {
            let press = gtk4::GestureClick::new();
            press.set_button(0);
            press.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let win = self.downgrade();
            let root = overlay.downgrade();
            press.connect_pressed(move |_, _, _, _| {
                let (Some(win), Some(root)) = (win.upgrade(), root.upgrade()) else {
                    return;
                };
                let focus = gtk4::prelude::GtkWindowExt::focus(&win);
                if !focus.is_some_and(|f| f.is_ancestor(&root)) {
                    tracing::debug!("file view: click takes focus back");
                    win.grab_active_view_focus();
                }
            });
            overlay.add_controller(press);
        }
        {
            let win = self.downgrade();
            let node = crate::window::focus::RegionNode::new(
                "file-view",
                overlay.clone().upcast(),
                ring,
                false,
                Box::new(move || win.upgrade().is_some_and(|w| w.grab_active_view_focus())),
                Box::new(|| true),
            );
            self.imp().regions.borrow_mut().push(node);
        }

        {
            let win = self.downgrade();
            let leave = gtk4::EventControllerFocus::new();
            leave.connect_leave(move |_| {
                if let Some(w) = win.upgrade() {
                    if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                        dv.set_header_focusable(false);
                    }
                }
            });
            scroll.add_controller(leave);
        }

        let click = gtk4::GestureClick::new();
        click.set_button(0);
        let win = self.downgrade();
        let scroll_w = scroll.downgrade();
        click.connect_pressed(move |gesture, _, sx, sy| {
            let Some(win) = win.upgrade() else { return };
            let mods = gesture.current_event_state();
            if mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
            {
                return;
            }
            if let Some(scroll) = scroll_w.upgrade() {
                win.unselect_if_view_empty_space(&scroll, sx, sy);
            }
        });
        scroll.add_controller(click);
        overlay
    }

    fn unselect_if_view_empty_space(&self, scroll: &gtk4::ScrolledWindow, sx: f64, sy: f64) {
        if self.press_is_on_detail_header_local(scroll, sx, sy) {
            return;
        }
        if let Some(leaf) = scroll.pick(sx, sy, gtk4::PickFlags::DEFAULT) {
            let mut w = leaf;
            loop {
                if crate::window::views::row_path(&w).is_some() {
                    return;
                }
                let tn = w.type_().name();
                if tn == "GtkColumnViewCell"
                    || tn == "GtkColumnViewRowWidget"
                    || tn == "GtkListItemWidget"
                {
                    return;
                }
                match w.parent() {
                    Some(p) => w = p,
                    None => break,
                }
            }
        }
        self.user_changed_marks("click on empty space");
        if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
            if sel.selection().size() > 0 {
                sel.unselect_all();
            }
        }
        self.recursive_marks_replaced("click on empty space");
    }

    fn press_is_on_detail_header_local(
        &self,
        scroll: &gtk4::ScrolledWindow,
        sx: f64,
        sy: f64,
    ) -> bool {
        if self.imp().tab().current_view.get() != ViewKind::Detail {
            return false;
        }
        let tab = self.imp().tab();
        let dv_ref = tab.detail_view.borrow();
        let Some(dv) = dv_ref.as_ref() else {
            return false;
        };
        let cv = dv.widget();
        let Some(header) = cv.first_child() else {
            return false;
        };
        let Some(bounds) = header.compute_bounds(scroll) else {
            return false;
        };
        bounds.contains_point(&graphene_point(sx, sy))
    }

    pub(crate) fn clear_selection(&self) {
        self.user_changed_marks("click on a cell's padding");
        if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
            if sel.selection().size() > 0 {
                sel.unselect_all();
            }
        }
        self.recursive_marks_replaced("click on a cell's padding");
    }

    fn set_anchor(&self, path: Option<std::path::PathBuf>, why: &str) {
        let name = |p: &std::path::Path| {
            p.file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned())
        };
        let old = self.imp().tab().sel_anchor.borrow().clone();
        let old_idx = old.as_deref().and_then(|p| self.index_of_path(p));
        let new_idx = path.as_deref().and_then(|p| self.index_of_path(p));
        tracing::debug!(
            target: "drake::selection",
            why,
            old = old.as_deref().map(name), old_idx,
            new = path.as_deref().map(name), new_idx,
            "sel/anchor",
        );
        self.imp().tab().sel_anchor.replace(path);
    }

    pub fn select_path_with_modifiers(
        &self,
        path: &std::path::Path,
        mods: gtk4::gdk::ModifierType,
    ) {
        self.user_changed_marks("click");
        if mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK) && self.mode_policy().shift_click_bulk
        {
            let Some(i) = self.index_of_path(path) else {
                return;
            };
            let to = if mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                let to = self.unmark_click(i);
                self.user_placed_cursor();
                to
            } else {
                let to = self.bulk_click(i);
                self.user_placed_cursor();
                self.keep_bulk_open();
                to
            };
            self.focus_row_at_index(to.unwrap_or(i));
            return;
        }
        self.user_placed_cursor();
        let tab = self.imp().tab();
        let sel_ref = tab.selection.borrow();
        let Some(sel) = sel_ref.as_ref() else { return };

        let mut idx: Option<u32> = None;
        for i in 0..sel.n_items() {
            if let Some(e) = sel.item(i).and_downcast::<FileEntry>() {
                if e.path() == path {
                    idx = Some(i);
                    break;
                }
            }
        }
        let Some(i) = idx else { return };

        let ctrl = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);

        let anchor_idx: Option<u32> = if shift {
            self.imp()
                .tab()
                .sel_anchor
                .borrow()
                .as_deref()
                .and_then(|p| self.index_of_path(p))
        } else {
            None
        };

        tracing::debug!(
            target: "drake::selection",
            i, ctrl, shift, ?anchor_idx,
            path = %path.file_name().map_or_default(|n| n.to_string_lossy().into_owned()),
            "sel/click",
        );

        if shift {
            if let Some(anchor) = anchor_idx {
                let (lo, hi) = if anchor <= i {
                    (anchor, i)
                } else {
                    (i, anchor)
                };
                tracing::debug!(target: "drake::selection", anchor, i, lo, hi, replace = !ctrl, "sel/range");
                sel.select_range(lo, hi - lo + 1, !ctrl);
            } else {
                sel.select_item(i, !ctrl);
                self.set_anchor(Some(path.to_path_buf()), "shift-click without anchor");
            }
        } else if ctrl {
            if sel.is_selected(i) {
                sel.unselect_item(i);
            } else {
                sel.select_item(i, false);
            }
            self.set_anchor(Some(path.to_path_buf()), "ctrl-click");
        } else {
            sel.select_item(i, true);
            self.set_anchor(Some(path.to_path_buf()), "plain click");
        }

        drop(sel_ref);
        self.focus_row_at_index(i);
        if !ctrl {
            self.recursive_marks_replaced("click");
        }
    }

    fn focus_row_at_index(&self, i: u32) {
        tracing::debug!(i, view = ?self.imp().tab().current_view.get(), "focus_row_at_index");
        match self.imp().tab().current_view.get() {
            ViewKind::Detail => {
                if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                    dv.focus_to(i);
                }
            }
            ViewKind::Thumb => {
                if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
                    tv.focus_to(i);
                }
            }
        }
    }

    pub(crate) fn focus_path_row(&self, path: &std::path::Path) {
        if let Some(i) = self.index_of_path(path) {
            self.focus_row_at_index(i);
        }
    }

    pub(crate) fn commit_rename_and_step(&self, downward: bool) {
        self.imp().tab().cursor_placed.set(true);
        let Some(cell) = self.editing_name_cell() else {
            return;
        };
        let old_path = cell.path();
        cell.stop_editing(true);

        let Some(i) = self.index_of_path(&old_path) else {
            return;
        };
        let neighbour = {
            let tab = self.imp().tab();
            let sel_ref = tab.selection.borrow();
            let Some(sel) = sel_ref.as_ref() else { return };
            let n = sel.n_items();
            let j = match downward {
                true if i + 1 < n => i + 1,
                false if i > 0 => i - 1,
                _ => return,
            };
            let Some(p) = sel.item(j).and_downcast::<FileEntry>().map(|e| e.path()) else {
                return;
            };
            p
        };
        {
            if self.mode_policy().target_marks {
                self.user_changed_marks("rename step");
            }
            let tab = self.imp().tab();
            let mut pending = tab.pending_rename_focus.borrow_mut();
            if let Some((_, n, until, _)) = pending.take() {
                *pending = Some((
                    neighbour.clone(),
                    n,
                    until,
                    self.imp().tab().marks_gen.get(),
                ));
            }
        }
        self.place_target(&neighbour);
    }

    fn place_target(&self, path: &std::path::Path) {
        if self.mode_policy().target_marks {
            self.select_and_scroll_to(path);
        } else if let Some(i) = self.index_of_path(path) {
            self.focus_row_at_index(i);
        }
    }

    fn page_bulk_edge(&self, key: gtk4::gdk::Key, grow: bool) {
        let Some((down, step)) = self.page_step(key) else {
            return;
        };
        self.adjust_selection_edge(grow, down, step);
    }

    fn page_step(&self, key: gtk4::gdk::Key) -> Option<(bool, u32)> {
        use gtk4::gdk::Key;
        let n = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, gio::prelude::ListModelExt::n_items);
        if n == 0 {
            return None;
        }
        let down = matches!(key, Key::End | Key::Page_Down);
        if matches!(key, Key::Home | Key::End) {
            return Some((down, n));
        }
        let height = self
            .imp()
            .tab()
            .file_scroll
            .borrow()
            .as_ref()
            .map_or(1.0, |scroll| scroll.vadjustment().page_size());
        let step = match self.imp().tab().current_view.get() {
            ViewKind::Detail => self
                .imp()
                .tab()
                .detail_view
                .borrow()
                .as_ref()
                .map_or(1, |view| view.page_step(height)),
            ViewKind::Thumb => self
                .imp()
                .tab()
                .thumbnail_view
                .borrow()
                .as_ref()
                .map_or(1, |view| view.page_step(height)),
        };
        Some((down, step))
    }

    pub(super) fn motion_target(&self, key: gtk4::gdk::Key) -> Option<u32> {
        use gtk4::gdk::Key;
        let n = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, gio::prelude::ListModelExt::n_items);
        if n == 0 {
            return None;
        }
        let cursor = self.focused_path().and_then(|p| self.index_of_path(&p));
        if matches!(key, Key::Home | Key::End | Key::Page_Up | Key::Page_Down) {
            let (down, step) = self.page_step(key)?;
            let current = cursor.unwrap_or_else(|| {
                self.imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .map(gtk4::prelude::SelectionModelExt::selection)
                    .filter(|b| !b.is_empty())
                    .map_or(0, |b| b.minimum().min(n - 1))
            });
            return Some(if down {
                current.saturating_add(step).min(n - 1)
            } else {
                current.saturating_sub(step)
            });
        }
        let thumb = self.imp().tab().current_view.get() == ViewKind::Thumb;
        let row = if thumb {
            self.imp()
                .tab()
                .thumbnail_view
                .borrow()
                .as_ref()
                .map_or(1, |tv| tv.columns().max(1))
        } else {
            1
        };
        let cursor = cursor?;
        match key {
            Key::Down => cursor.checked_add(row),
            Key::Up => cursor.checked_sub(row),
            Key::Right if thumb => cursor.checked_add(1),
            Key::Left if thumb => cursor.checked_sub(1),
            _ => None,
        }
        .filter(|&t| t < n)
    }

    pub(super) fn move_and_select(&self, target: u32) {
        self.user_changed_marks("move");
        let path = {
            let tab = self.imp().tab();
            let sel_ref = tab.selection.borrow();
            let Some(sel) = sel_ref.as_ref() else { return };
            sel.select_item(target, true);
            sel.item(target)
                .and_downcast::<FileEntry>()
                .map(|e| e.path())
        };
        self.focus_row_at_index(target);
        tracing::debug!(target: "drake::selection", target, "sel/move");
        self.set_anchor(path, "move");
        self.recursive_marks_replaced("move");
    }

    pub(super) fn extend_to(&self, target: u32) {
        self.user_changed_marks("extend");
        let anchor = self
            .imp()
            .tab()
            .sel_anchor
            .borrow()
            .as_deref()
            .and_then(|p| self.index_of_path(p));
        let anchor = if let Some(a) = anchor {
            a
        } else {
            let Some(cursor) = self.focused_path() else {
                return;
            };
            let Some(i) = self.index_of_path(&cursor) else {
                return;
            };
            self.set_anchor(Some(cursor), "extend without anchor");
            i
        };
        let (lo, hi) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
            sel.select_range(lo, hi - lo + 1, true);
        }
        tracing::debug!(target: "drake::selection", anchor, target, lo, hi, "sel/extend");
        self.focus_row_at_index(target);
        self.recursive_marks_replaced("extend");
    }

    fn unmark_click(&self, target: u32) -> Option<u32> {
        let sel = self.imp().tab().selection.borrow().clone()?;
        if target >= sel.n_items() {
            return None;
        }
        let from = self
            .focused_path()
            .and_then(|p| self.index_of_path(&p))
            .or_else(|| {
                self.imp()
                    .tab()
                    .sel_anchor
                    .borrow()
                    .as_deref()
                    .and_then(|p| self.index_of_path(p))
            })
            .unwrap_or(target);
        let (lo, hi) = if from <= target {
            (from, target)
        } else {
            (target, from)
        };
        tracing::debug!(target: "drake::selection", from, target, "sel/unmark-click");
        sel.unselect_range(lo, hi - lo + 1);
        Some(target)
    }

    fn bulk_click(&self, target: u32) -> Option<u32> {
        let sel = self.imp().tab().selection.borrow().clone()?;
        let n = sel.n_items();
        if target >= n {
            return None;
        }
        let path_at = |i: u32| sel.item(i).and_downcast::<FileEntry>().map(|e| e.path());
        let live = sel.selection();
        let cursor_gen = self.imp().tab().cursor_gen.get();
        let cursor = self.focused_path().and_then(|p| self.index_of_path(&p));
        let open = self.imp().tab().bulk.borrow().clone().and_then(|b| {
            if b.still_open(n, path_at, &live, cursor_gen) {
                Some(b)
            } else {
                b.split(n, path_at, &live, cursor)
            }
        });
        let (base, holes, fixed, old, opened) = if let Some(b) = open {
            let fixed = if cursor == Some(b.lo) && b.lo != b.hi {
                b.hi
            } else {
                b.lo
            };
            (b.base, b.holes, fixed, (b.lo, b.hi), false)
        } else {
            let from = cursor
                .or_else(|| {
                    self.imp()
                        .tab()
                        .sel_anchor
                        .borrow()
                        .as_deref()
                        .and_then(|p| self.index_of_path(p))
                })
                .unwrap_or(target);
            let base = if crate::config::get().selection.additive_bulk {
                live.copy()
            } else {
                gtk4::Bitset::new_empty()
            };
            (base, gtk4::Bitset::new_empty(), from, (from, from), true)
        };
        let (lo, hi) = if fixed <= target {
            (fixed, target)
        } else {
            (target, fixed)
        };
        let mut range = bulk::Bulk {
            base,
            holes: bulk::holes_within(&holes, lo, hi),
            lo,
            hi,
            lo_path: PathBuf::new(),
            hi_path: PathBuf::new(),
            n_items: n,
            cursor_gen,
        };
        range.absorb(old.0, old.1, n);
        let moving = if target >= fixed { range.hi } else { range.lo };
        let (Some(lo_path), Some(hi_path)) = (path_at(range.lo), path_at(range.hi)) else {
            return None;
        };
        range.lo_path = lo_path;
        range.hi_path = hi_path;
        let marks = range.marks();
        tracing::debug!(target: "drake::selection", target, fixed, opened, lo = range.lo, hi = range.hi,
            marked = marks.size(), "sel/bulk-click");
        self.imp().tab().bulk.replace(Some(range));
        sel.set_selection(&marks, &gtk4::Bitset::new_range(0, n));
        Some(moving)
    }

    fn adjust_selection_edge(&self, grow: bool, downward: bool, step: u32) {
        self.user_changed_marks("bulk step");
        let Some(sel) = self.imp().tab().selection.borrow().clone() else {
            return;
        };
        let n = sel.n_items();
        if n == 0 {
            self.imp().tab().bulk.replace(None);
            return;
        }
        let path_at = |i: u32| sel.item(i).and_downcast::<FileEntry>().map(|e| e.path());
        let live = sel.selection();
        let cursor_gen = self.imp().tab().cursor_gen.get();
        let cursor = self.focused_path().and_then(|p| self.index_of_path(&p));
        let open = self.imp().tab().bulk.borrow().clone().and_then(|b| {
            if b.still_open(n, path_at, &live, cursor_gen) {
                Some(b)
            } else {
                let split = b.split(n, path_at, &live, cursor);
                if split.is_some() {
                    tracing::debug!(target: "drake::selection", "sel/bulk: split around unmarked rows");
                }
                split
            }
        });
        let (base, holes, lo, hi, opened) = if let Some(b) = open {
            (b.base, b.holes, b.lo, b.hi, false)
        } else {
            self.imp().tab().bulk.replace(None);
            let Some(c) = cursor else {
                tracing::debug!(target: "drake::selection", "sel/bulk: no cursor row");
                return;
            };
            if !grow {
                tracing::debug!(target: "drake::selection", "sel/bulk: shrink without an open range");
                return;
            }
            let base = if crate::config::get().selection.additive_bulk {
                live.copy()
            } else {
                gtk4::Bitset::new_empty()
            };
            (base, gtk4::Bitset::new_empty(), c, c, true)
        };
        let (old_lo, old_hi) = (lo, hi);
        let (lo, hi, edge) = match bulk::step(lo, hi, n, grow, downward, step) {
            Some(moved) => moved,
            None if opened => (lo, hi, lo),
            None => return,
        };
        let mut range = bulk::Bulk {
            base,
            holes: bulk::holes_within(&holes, lo, hi),
            lo,
            hi,
            lo_path: PathBuf::new(),
            hi_path: PathBuf::new(),
            n_items: n,
            cursor_gen,
        };
        range.absorb(old_lo, old_hi, n);
        let (lo, hi) = (range.lo, range.hi);
        let edge = if !grow {
            edge
        } else if downward {
            hi
        } else {
            lo
        };
        let (Some(lo_path), Some(hi_path)) = (path_at(lo), path_at(hi)) else {
            return;
        };
        range.lo_path = lo_path;
        range.hi_path = hi_path;
        let marks = range.marks();
        tracing::debug!(target: "drake::selection", grow, downward, step, opened, lo, hi,
            marked = marks.size(), "sel/bulk");
        self.imp().tab().bulk.replace(Some(range));
        sel.set_selection(&marks, &gtk4::Bitset::new_range(0, n));

        match self.imp().tab().current_view.get() {
            ViewKind::Detail => {
                if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                    dv.focus_to(edge);
                }
            }
            ViewKind::Thumb => {
                if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
                    tv.focus_to(edge);
                }
            }
        }
    }

    fn focus_in_dismissed_path_bar(&self) -> bool {
        let Some(pb) = self.imp().path_bar.borrow().clone() else {
            return false;
        };
        let Some(focused) = self.root().and_then(|r| r.focus()) else {
            return false;
        };
        !pb.is_editing() && focused.is_ancestor(&pb)
    }

    fn focused_is_text_editable(&self) -> bool {
        let Some(root) = self.root() else {
            return false;
        };
        let Some(focused) = root.focus() else {
            return false;
        };
        focused.is::<gtk4::Text>() || focused.is::<gtk4::Editable>()
    }

    fn press_is_on_detail_header(&self, x: f64, y: f64) -> bool {
        if self.imp().tab().current_view.get() != ViewKind::Detail {
            return false;
        }
        let tab = self.imp().tab();
        let dv_ref = tab.detail_view.borrow();
        let Some(dv) = dv_ref.as_ref() else {
            return false;
        };
        let cv = dv.widget();
        let Some(header) = cv.first_child() else {
            return false;
        };
        let header_h = header.height();
        if header_h <= 0 {
            return false;
        }
        let Some(pt) = self.compute_point(&cv, &graphene_point(x, y)) else {
            return false;
        };
        let cy = pt.y();
        cy >= 0.0 && cy <= px_f32(header_h)
    }

    fn focus_is_in_file_view(&self) -> bool {
        let tab = self.imp().tab();
        let scroll_ref = tab.file_scroll.borrow();
        let Some(scroll) = scroll_ref.as_ref() else {
            return false;
        };
        let Some(root) = self.root() else {
            return false;
        };
        let Some(focused) = root.focus() else {
            return false;
        };
        let mut w: gtk4::Widget = focused;
        loop {
            if &w == scroll.upcast_ref::<gtk4::Widget>() {
                return true;
            }
            match w.parent() {
                Some(p) => w = p,
                None => return false,
            }
        }
    }

    fn focus_is_in_headers(&self) -> bool {
        let tab = self.imp().tab();
        let dv_ref = tab.detail_view.borrow();
        let Some(dv) = dv_ref.as_ref() else {
            return false;
        };
        let Some(focused) = self.root().and_then(|r| r.focus()) else {
            return false;
        };
        dv.header_titles()
            .iter()
            .any(|t| *t == focused || focused.is_ancestor(t))
    }

    fn commit_path_bar_if_outside(&self, x: f64, y: f64) {
        let pb_ref = self.imp().path_bar.borrow();
        let Some(pb) = pb_ref.as_ref() else { return };
        if !pb.is_editing() {
            return;
        }

        if self.click_landed_on_nav_button(x, y) {
            return;
        }

        let widget = pb.upcast_ref::<gtk4::Widget>();
        if let Some(point) = self.compute_point(widget, &graphene_point(x, y)) {
            let cx = f64::from(point.x());
            let cy = f64::from(point.y());
            let w = f64::from(widget.width());
            let h = f64::from(widget.height());
            let inside = cx >= 0.0 && cy >= 0.0 && cx < w && cy < h;
            if !inside {
                pb.commit_current();
            }
        }
    }

    fn click_landed_on_nav_button(&self, x: f64, y: f64) -> bool {
        let buttons = [
            self.imp().back_btn.borrow().clone(),
            self.imp().forward_btn.borrow().clone(),
            self.imp().up_btn.borrow().clone(),
        ];
        for btn in buttons.into_iter().flatten() {
            let w = btn.upcast::<gtk4::Widget>();
            if let Some(point) = self.compute_point(&w, &graphene_point(x, y)) {
                let cx = f64::from(point.x());
                let cy = f64::from(point.y());
                let bw = f64::from(w.width());
                let bh = f64::from(w.height());
                if cx >= 0.0 && cy >= 0.0 && cx < bw && cy < bh {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn editing_name_cell(&self) -> Option<views::DrakeNameCell> {
        let tab = self.imp().tab();
        let scroll_ref = tab.file_scroll.borrow();
        let root = scroll_ref.as_ref()?.child()?;
        find_editing_name_cell(&root)
    }

    fn rename_edit_active(&self) -> bool {
        self.editing_name_cell().is_some()
    }

    fn path_bar_is_editing(&self) -> bool {
        self.imp()
            .path_bar
            .borrow()
            .as_ref()
            .is_some_and(path_bar::PathBar::is_editing)
    }

    fn refresh_outside_commit_watcher(&self) {
        let want = self.rename_edit_active() || self.path_bar_is_editing();
        let have = self.imp().outside_commit_watcher.borrow().is_some();
        if want && !have {
            let win = self.downgrade();
            let click = gtk4::GestureClick::new();
            click.set_button(0);
            click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            click.connect_pressed(move |_, _, x, y| {
                let Some(win) = win.upgrade() else { return };
                if win.press_is_on_detail_header(x, y) {
                    return;
                }
                win.commit_active_rename_if_outside(x, y);
                win.commit_path_bar_if_outside(x, y);
            });
            self.add_controller(click.clone());
            self.imp().outside_commit_watcher.replace(Some(click));
        } else if !want && have {
            if let Some(click) = self.imp().outside_commit_watcher.take() {
                self.remove_controller(&click);
            }
        }
    }

    fn commit_active_rename_if_outside(&self, x: f64, y: f64) {
        let Some(editing) = self.editing_name_cell() else {
            return;
        };

        if let Some(point) = self.compute_point(&editing, &graphene_point(x, y)) {
            let cx = f64::from(point.x());
            let cy = f64::from(point.y());
            let w = f64::from(editing.width());
            let h = f64::from(editing.height());
            let inside = cx >= 0.0 && cy >= 0.0 && cx < w && cy < h;
            if !inside {
                editing.stop_editing(true);
            }
        }
    }

    pub fn toggle_view(&self) {
        let next = match self.imp().tab().current_view.get() {
            ViewKind::Detail => ViewKind::Thumb,
            ViewKind::Thumb => ViewKind::Detail,
        };
        let started = glib::monotonic_time();
        self.apply_view(next);
        self.dispatch(Command::SetView {
            window_id: self.window_id(),
            kind: to_core_view(next),
        });
        latency::trace(self, "view-toggle", started);
    }

    pub fn set_flat_view(&self, on: bool, reason: &str) {
        if self.imp().tab().flat_view.get() == on {
            return;
        }
        tracing::info!(on, reason, "flat: switch");
        self.imp().tab().flat_view.set(on);
        self.dispatch(Command::SetFlatView {
            window_id: self.window_id(),
            on,
        });
        if let Some(btn) = self.imp().flat_btn.borrow().as_ref() {
            if on {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
        if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
            self.imp().tab().applying_sort.set(true);
            dv.set_flat(on);
            self.imp().tab().applying_sort.set(false);
        }
        if reason != "navigate" {
            self.refresh();
        }
    }

    fn load_folder(&self, path: &std::path::Path) {
        if self.imp().tab().flat_view.get() {
            self.imp()
                .tab()
                .dir_model
                .load_flat(path, self.imp().tab().show_hidden.get());
        } else {
            self.imp().tab().dir_model.load(path);
        }
    }

    pub fn apply_view(&self, kind: ViewKind) {
        let tab = self.imp().tab();
        let scroll_ref = tab.file_scroll.borrow();
        let Some(scroll) = scroll_ref.as_ref() else {
            return;
        };

        if self.imp().tab().current_view.get() == kind {
            return;
        }
        let _span = crate::perf::span("view-apply");

        let refocus_idx = {
            let _s = crate::perf::span("view-refocus-lookup");
            self.focus_is_in_file_view().then(|| {
                self.snapshot_cursor_path()
                    .and_then(|p| self.index_of_path(&p))
                    .unwrap_or(0)
            })
        };

        if kind != ViewKind::Detail {
            if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                dv.set_header_focusable(false);
            }
            self.imp().tab().header_return.take();
        }

        self.imp().tab().current_view.set(kind);

        if let Some(btn) = self.imp().view_btn.borrow().as_ref() {
            match kind {
                ViewKind::Detail => btn.set_icon_name("view-grid-symbolic"),
                ViewKind::Thumb => btn.set_icon_name("view-list-symbolic"),
            }
        }

        let selection = self.imp().tab().selection.borrow().clone();
        if let (Some(dv), Some(tv)) = (
            self.imp().tab().detail_view.borrow().as_ref(),
            self.imp().tab().thumbnail_view.borrow().as_ref(),
        ) {
            match kind {
                ViewKind::Detail => {
                    {
                        let _s = crate::perf::span("view-detach");
                        tv.set_selection_model(None);
                    }
                    let _s = crate::perf::span("view-attach");
                    dv.set_selection_model(selection.as_ref());
                }
                ViewKind::Thumb => {
                    {
                        let _s = crate::perf::span("view-detach");
                        dv.set_selection_model(None);
                    }
                    let _s = crate::perf::span("view-attach");
                    tv.prepare_width(scroll.width());
                    tv.set_selection_model(selection.as_ref());
                }
            }
        }

        let swap_span = crate::perf::span("view-swap-child");
        match kind {
            ViewKind::Detail => {
                scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
                if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                    scroll.set_child(Some(&dv.widget()));
                }
            }
            ViewKind::Thumb => {
                scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
                if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
                    tv.set_pixel_size(self.imp().tab().thumb_cell_size.get());
                    scroll.set_child(Some(tv.widget()));
                }
            }
        }

        drop(swap_span);
        drop(scroll_ref);
        if let Some(idx) = refocus_idx {
            let _s = crate::perf::span("view-refocus");
            self.focus_active_view(idx);
        }
    }

    fn fit_sidebar_width(&self) {
        const MIN: i32 = crate::tuning::sidebar::MIN_PX;
        const MAX: i32 = crate::tuning::sidebar::MAX_PX;
        const SLACK: i32 = crate::tuning::sidebar::FIT_SLACK_PX;
        let Some(paned) = self.imp().sidebar_paned.borrow().clone() else {
            return;
        };
        let list = match self.imp().sidebar.borrow().as_ref() {
            Some(sb) => sb.widget().clone(),
            None => return,
        };
        let (_min, natural, _, _) = list.measure(gtk4::Orientation::Horizontal, -1);
        let width = (natural + SLACK).clamp(MIN, MAX);
        self.imp().sidebar_width.set(width);
        if !self.imp().sidebar_hidden.get() && self.imp().sidebar_slide.borrow().is_none() {
            paned.set_position(width);
        }
    }

    #[cfg(feature = "preview-rich")]
    fn set_theater(&self, on: bool) {
        self.sync_sidebar(on, false);
        if let Some(p) = self.imp().preview_paned.borrow().as_ref() {
            if let Some(start) = p.start_child() {
                start.set_visible(!on);
            }
        }
    }

    #[cfg(feature = "preview-rich")]
    fn set_theater_mode(&self, on: bool) -> bool {
        let (current, has_content) = match self.imp().preview_panel.borrow().as_ref() {
            Some(p) => (p.theater_on(), p.has_content()),
            None => return false,
        };
        if on == current {
            return false;
        }
        if on && !has_content {
            tracing::debug!("theater: refused, nothing previewable showing");
            let panel = self.imp().preview_panel.borrow().clone();
            match panel.filter(|p| p.widget().is_visible()) {
                Some(p) => p.show_note(strings::MSG_THEATER_NOTHING_TO_SHOW),
                None => self.show_status_message(
                    strings::MSG_THEATER_NOTHING_TO_SHOW,
                    tracing::Level::INFO,
                ),
            }
            return false;
        }
        let t0 = std::time::Instant::now();
        self.set_theater(on);
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            panel.set_theater_state(on);
            panel.widget().add_tick_callback(move |_, _| {
                tracing::debug!(
                    on,
                    ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "theater: first frame"
                );
                glib::ControlFlow::Break
            });
        }
        tracing::debug!(
            on,
            ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
            "theater: layout applied"
        );
        if !on {
            let theater_width = self
                .imp()
                .preview_paned
                .borrow()
                .as_ref()
                .map_or(0, gtk4::prelude::WidgetExt::width);
            self.apply_preview_width_after_relayout(theater_width);
        }
        let target = if on { "preview" } else { "file-view" };
        let node = self
            .imp()
            .regions
            .borrow()
            .iter()
            .find(|r| r.name() == target)
            .cloned();
        if let Some(node) = node {
            node.enter(!on);
        }
        if !on && self.imp().theater_opened_preview.replace(false) {
            let open = self
                .imp()
                .preview_panel
                .borrow()
                .as_ref()
                .is_some_and(|p| p.widget().is_visible());
            if open {
                tracing::debug!("theater: left, closing the preview it opened");
                self.toggle_preview();
            }
        }
        true
    }

    #[cfg(feature = "preview-rich")]
    pub fn toggle_theater(&self) {
        let visible = self
            .imp()
            .preview_panel
            .borrow()
            .as_ref()
            .is_some_and(|p| p.widget().is_visible());
        if !visible {
            let pinned = self.imp().tab().pinned_preview.borrow().is_some();
            let candidate = self
                .imp()
                .tab()
                .selection
                .borrow()
                .as_ref()
                .and_then(|sel| self.preview_target(sel))
                .filter(|p| self.entry_of(p).is_some_and(|e| !e.is_dir()));
            let may_show = pinned
                || candidate.as_deref().is_some_and(|p| {
                    self.imp()
                        .preview_panel
                        .borrow()
                        .as_ref()
                        .is_some_and(|panel| panel.may_show(p))
                });
            if !may_show {
                tracing::debug!(
                    ?candidate,
                    "theater: nothing to preview, preview stays closed"
                );
                self.set_theater_mode(true);
                return;
            }
            self.toggle_preview();
            let pending = self
                .imp()
                .preview_panel
                .borrow()
                .as_ref()
                .filter(|p| !p.has_content())
                .cloned();
            if let Some(panel) = pending {
                tracing::debug!("theater: preview opened, waiting for its content");
                let win = self.downgrade();
                panel.on_next_content(move |has| {
                    let Some(win) = win.upgrade() else { return };
                    tracing::debug!(has, "theater: preview content resolved");
                    if !has {
                        win.toggle_preview();
                    }
                    if win.set_theater_mode(true) {
                        win.imp().theater_opened_preview.set(true);
                    }
                });
                return;
            }
        }
        let want = !self
            .imp()
            .preview_panel
            .borrow()
            .as_ref()
            .is_some_and(preview::PreviewPanel::theater_on);
        let entered = self.set_theater_mode(want);
        if want && !visible {
            if entered {
                self.imp().theater_opened_preview.set(true);
            } else {
                self.toggle_preview();
            }
        }
    }

    fn preview_paned_in_use(&self) -> Option<gtk4::Paned> {
        let paned = self.imp().preview_paned.borrow().clone()?;
        let panel_ref = self.imp().preview_panel.borrow();
        let panel = panel_ref.as_ref()?;
        if !panel.widget().is_visible() {
            return None;
        }
        #[cfg(feature = "preview-rich")]
        if panel.theater_on() {
            return None;
        }
        Some(paned)
    }

    fn sync_sidebar(&self, theater: bool, animate: bool) -> bool {
        const HANDLE_PX: i32 = 5;
        let imp = self.imp();
        let Some(paned) = imp.sidebar_paned.borrow().clone() else {
            return false;
        };
        let Some(sidebar) = paned.start_child() else {
            return false;
        };
        if !theater && imp.sidebar_slide.borrow().is_some() {
            return false;
        }
        let width = match imp.sidebar_width.get() {
            0 => paned.position(),
            w => w,
        };
        let min_file_view = self.min_file_view();
        let file_view = imp
            .file_view_probe
            .borrow()
            .as_ref()
            .map_or(0, width_probe::WidthProbe::last_width);
        let measured_without = imp.sidebar_hidden.get() && !imp.sidebar_hidden_for_theater.get();
        let fits = min_file_view == 0
            || file_view == 0
            || if measured_without {
                file_view - width - HANDLE_PX >= min_file_view
            } else {
                file_view >= min_file_view
            };
        let show = !theater && fits;
        imp.sidebar_hidden_for_theater.set(!show && fits);
        if imp.sidebar_hidden.get() != show {
            return false;
        }
        imp.sidebar_hidden.set(!show);
        let was_sliding = imp
            .sidebar_slide
            .borrow_mut()
            .take()
            .map(gtk4::TickCallbackId::remove)
            .is_some();
        if !was_sliding && sidebar.is_visible() {
            imp.sidebar_width
                .set(paned.position().min(crate::tuning::sidebar::MAX_PX));
        }
        let width = match imp.sidebar_width.get() {
            0 => paned.position(),
            w => w,
        };
        let animate = animate
            && imp.sidebar_slide_ready.get()
            && gtk4::Settings::default().is_some_and(|s| s.is_gtk_enable_animations());
        tracing::debug!(
            show,
            theater,
            file_view,
            min_file_view,
            animate,
            "sidebar: visibility"
        );
        if !animate {
            sidebar.set_visible(show);
            paned.set_shrink_start_child(false);
            paned.set_position(width);
            return true;
        }
        paned.set_shrink_start_child(true);
        if show && !sidebar.is_visible() {
            paned.set_position(0);
            sidebar.set_visible(true);
        }
        let win = self.downgrade();
        let id = sidebar_slide::slide(&paned, if show { width } else { 0 }, move |paned| {
            let Some(win) = win.upgrade() else { return };
            if !show {
                if let Some(sidebar) = paned.start_child() {
                    sidebar.set_visible(false);
                }
                paned.set_position(width);
            }
            paned.set_shrink_start_child(false);
            tracing::debug!(show, "sidebar: slide done");
            win.apply_preview_width();
            win.imp().sidebar_slide.borrow_mut().take();
            win.refit_detail();
            let weak = win.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(win) = weak.upgrade() {
                    if win.imp().preview_width_debounce.borrow().is_none()
                        && !win.imp().sidebar_dragging.get()
                    {
                        win.decide_sidebar(true);
                    }
                }
            });
        });
        *imp.sidebar_slide.borrow_mut() = Some(id);
        true
    }

    pub(crate) fn popup_layer(&self) -> Option<gtk4::Overlay> {
        self.imp().popup_layer.borrow().clone()
    }

    pub(crate) fn popup_open(&self) -> bool {
        self.imp().popup_depth.get() > 0
    }

    pub(crate) fn popup_opened(&self) {
        let depth = self.imp().popup_depth.get() + 1;
        self.imp().popup_depth.set(depth);
        if depth == 1 {
            self.set_popup_mode(true);
            self.key_interrupt(crate::core::binding::Interrupt::PopupOpened);
        }
    }

    pub(crate) fn popup_closed(&self) {
        let depth = self.imp().popup_depth.get().saturating_sub(1);
        self.imp().popup_depth.set(depth);
        if depth == 0 {
            self.set_popup_mode(false);
        }
    }

    fn set_popup_mode(&self, on: bool) {
        if let Some(content) = self.popup_layer().and_then(|l| l.child()) {
            if on {
                content.add_css_class("popup-scrim-active");
            } else {
                content.remove_css_class("popup-scrim-active");
            }
        }
        tracing::debug!(
            on,
            "popup: window shortcuts {}",
            if on { "held" } else { "released" }
        );
    }

    pub(crate) fn on_file_view_width(&self) {
        let imp = self.imp();
        let file_view = imp
            .file_view_probe
            .borrow()
            .as_ref()
            .map_or(0, width_probe::WidthProbe::last_width);
        if imp.tab().current_view.get() == ViewKind::Thumb {
            if let Some(view) = imp.tab().thumbnail_view.borrow().as_ref() {
                view.prepare_width(file_view);
            }
        }
        self.decide_sidebar_for_width(file_view);
        self.refit_detail();
    }

    fn min_file_view(&self) -> i32 {
        let configured = crate::config::get().sidebar.min_file_view_px;
        let imp = self.imp();
        if configured == 0 || imp.tab().current_view.get() != ViewKind::Detail {
            return configured;
        }
        let tab = imp.tab();
        let view_ref = tab.detail_view.borrow();
        let Some(view) = view_ref.as_ref() else {
            return configured;
        };
        let file_view = imp
            .file_view_probe
            .borrow()
            .as_ref()
            .map_or(0, width_probe::WidthProbe::last_width);
        let body = view.body_width();
        let chrome = if file_view > 0 && body > 0 {
            (file_view - body).max(0)
        } else {
            0
        };
        configured.max(view.required_width() + chrome)
    }

    fn layout_pending(&self) -> bool {
        let imp = self.imp();
        imp.preview_width_debounce.borrow().is_some()
            || imp.sidebar_slide.borrow().is_some()
            || imp.sidebar_dragging.get()
            || !imp.sidebar_slide_ready.get()
    }

    fn refit_detail(&self) {
        let imp = self.imp();
        if imp.tab().current_view.get() != ViewKind::Detail {
            return;
        }
        let settled = !self.layout_pending();
        if let Some(view) = imp.tab().detail_view.borrow().as_ref() {
            view.refit(settled);
        }
    }

    fn decide_sidebar_for_width(&self, file_view: i32) {
        let imp = self.imp();
        if imp.preview_width_debounce.borrow().is_some() {
            tracing::debug!(
                file_view,
                "sidebar: file list width changed, divider drag pending"
            );
            return;
        }
        tracing::debug!(
            file_view,
            hidden = imp.sidebar_hidden.get(),
            "sidebar: file list width changed"
        );
        if imp.sidebar_dragging.get() {
            let min_file_view = crate::config::get().sidebar.min_file_view_px;
            let paned = imp.sidebar_paned.borrow().clone();
            if let Some(paned) =
                paned.filter(|_| min_file_view > 0 && file_view > 0 && file_view < min_file_view)
            {
                let stop = (paned.position() - (min_file_view - file_view)).max(0);
                let limit = match imp.sidebar_drag_limit.get() {
                    0 => stop,
                    l => l.min(stop),
                };
                tracing::debug!(
                    file_view,
                    min_file_view,
                    stop = limit,
                    "sidebar: drag stopped at the file list's minimum"
                );
                imp.sidebar_drag_limit.set(limit);
                paned.set_position(limit);
            }
            return;
        }
        if !imp.sidebar_slide_ready.get() {
            self.settle_first_sidebar_decision();
            return;
        }
        self.decide_sidebar(true);
    }

    fn decide_sidebar(&self, animate: bool) {
        #[cfg(feature = "preview-rich")]
        let theater = self
            .imp()
            .preview_panel
            .borrow()
            .as_ref()
            .is_some_and(preview::PreviewPanel::theater_on);
        #[cfg(not(feature = "preview-rich"))]
        let theater = false;
        if self.sync_sidebar(theater, animate) && !theater {
            self.apply_preview_width();
        }
    }

    fn settle_first_sidebar_decision(&self) {
        const STABLE_FRAMES: u32 = 3;
        const SETTLE_CAP_US: i64 = 600_000;
        let imp = self.imp();
        if imp.sidebar_settle.borrow().is_some() {
            return;
        }
        let last = std::cell::Cell::new(-1);
        let stable = std::cell::Cell::new(0);
        let started = std::cell::Cell::new(None::<i64>);
        let id = self.add_tick_callback(move |win, clock| {
            let now = clock.frame_time();
            let elapsed = now - started.get().unwrap_or(now);
            if started.get().is_none() {
                started.set(Some(now));
            }
            let width = win
                .imp()
                .file_view_probe
                .borrow()
                .as_ref()
                .map_or(0, width_probe::WidthProbe::last_width);
            if width == last.get() && width > 0 {
                stable.set(stable.get() + 1);
            } else {
                stable.set(0);
                last.set(width);
            }
            let fitted = win.imp().sidebar_fitted.get();
            if stable.get() < STABLE_FRAMES || (!fitted && elapsed < SETTLE_CAP_US) {
                return glib::ControlFlow::Continue;
            }
            tracing::debug!(
                file_view = width,
                fitted,
                elapsed_ms = elapsed / 1000,
                "sidebar: first width settled"
            );
            crate::perf::mark_once("sidebar-settled");
            win.imp().sidebar_settle.borrow_mut().take();
            win.decide_sidebar(false);
            win.imp().sidebar_slide_ready.set(true);
            win.refit_detail();
            if let Some(sidebar) = win
                .imp()
                .sidebar_paned
                .borrow()
                .as_ref()
                .and_then(gtk4::Paned::start_child)
            {
                sidebar.set_opacity(1.0);
            }
            glib::ControlFlow::Break
        });
        *imp.sidebar_settle.borrow_mut() = Some(id);
    }

    fn preview_row_width(&self) -> Option<i32> {
        self.imp()
            .sidebar_paned
            .borrow()
            .as_ref()
            .map(gtk4::prelude::WidgetExt::width)
            .filter(|&w| w > 0)
    }

    fn note_preview_width(&self) {
        let Some(paned) = self.preview_paned_in_use() else {
            return;
        };
        let Some(row) = self.preview_row_width() else {
            return;
        };
        let before = paned.width();
        preview_width::user_set(before - paned.position(), row, self.window_id());
        if self.sync_sidebar(false, true) {
            self.apply_preview_width_after_relayout(before);
        }
    }

    fn preview_dragged_to_end(&self, paned: &gtk4::Paned) -> bool {
        if self.preview_paned_in_use().is_none() {
            return false;
        }
        let pos = paned.position();
        let preview_shut = pos >= paned.max_position();
        let list_shut = pos <= paned.min_position();
        if !preview_shut && !list_shut {
            return false;
        }
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else { return };
            if win.preview_paned_in_use().is_none() {
                return;
            }
            if preview_shut {
                tracing::debug!("preview: dragged shut");
                win.toggle_preview();
            } else {
                tracing::debug!("preview: file list dragged shut, theater");
                #[cfg(feature = "preview-rich")]
                {
                    preview_width::user_set_share(preview_width::WIDEST_NOTCH, win.window_id());
                    win.set_theater_mode(true);
                }
            }
        });
        true
    }

    fn apply_preview_width(&self) {
        let Some(paned) = self.preview_paned_in_use() else {
            return;
        };
        let before = paned.width();
        if self.sync_sidebar(false, true) {
            self.apply_preview_width_after_relayout(before);
            return;
        }
        let Some(row) = self.preview_row_width() else {
            return;
        };
        let Some(px) = preview_width::preview_px(preview_width::share(), row, before) else {
            return;
        };
        let pos = before - px;
        if pos == paned.position() {
            return;
        }
        tracing::debug!(row, paned = before, px, "preview: width applied");
        self.move_preview_divider(&paned, pos);
    }

    fn move_preview_divider(&self, paned: &gtk4::Paned, pos: i32) {
        let imp = self.imp();
        imp.preview_width_applying.set(true);
        paned.set_position(pos);
        imp.preview_width_applying.set(false);
    }

    fn step_preview_width(&self, grow: bool) {
        let Some(paned) = self.imp().preview_paned.borrow().clone() else {
            return;
        };
        let (visible, theater) = match self.imp().preview_panel.borrow().as_ref() {
            #[cfg(feature = "preview-rich")]
            Some(p) => (p.widget().is_visible(), p.theater_on()),
            #[cfg(not(feature = "preview-rich"))]
            Some(p) => (p.widget().is_visible(), false),
            None => return,
        };
        if !visible {
            if grow {
                self.toggle_preview();
            }
            return;
        }
        let Some(row) = self.preview_row_width() else {
            return;
        };
        let total = paned.width();
        let px = total - paned.position();
        let sidebar_shown = self
            .imp()
            .sidebar_paned
            .borrow()
            .as_ref()
            .and_then(gtk4::Paned::start_child)
            .is_some_and(|s| s.is_visible());
        let narrow = if sidebar_shown {
            total
        } else {
            self.imp()
                .sidebar_paned
                .borrow()
                .as_ref()
                .map_or(total, |p| row - p.position())
        };
        let min_file_view = self.min_file_view();
        let step = preview_width::notch_step(px, row, narrow, min_file_view, theater, grow);
        tracing::debug!(px, row, narrow, theater, grow, ?step, "preview: notch");
        match step {
            preview_width::Step::Share(share) => {
                preview_width::user_set_share(share, self.window_id());
                self.apply_preview_width();
            }
            #[cfg(feature = "preview-rich")]
            preview_width::Step::EnterTheater => {
                self.set_theater_mode(true);
            }
            #[cfg(feature = "preview-rich")]
            preview_width::Step::LeaveTheater => {
                preview_width::user_set_share(preview_width::WIDEST_NOTCH, self.window_id());
                self.imp().theater_opened_preview.set(false);
                self.set_theater_mode(false);
            }
            preview_width::Step::Close => self.toggle_preview(),
            _ => {}
        }
    }

    fn apply_preview_width_after_relayout(&self, from: i32) {
        let Some(paned) = self.imp().preview_paned.borrow().clone() else {
            return;
        };
        let win = self.downgrade();
        let frames = std::cell::Cell::new(0);
        paned.add_tick_callback(move |paned, _| {
            frames.set(frames.get() + 1);
            if paned.width() == from && frames.get() < 10 {
                return glib::ControlFlow::Continue;
            }
            if let Some(win) = win.upgrade() {
                win.apply_preview_width();
            }
            glib::ControlFlow::Break
        });
    }

    pub fn toggle_preview(&self) {
        let paned_ref = self.imp().preview_paned.borrow();
        let panel_ref = self.imp().preview_panel.borrow();
        let (Some(paned), Some(panel)) = (paned_ref.as_ref(), panel_ref.as_ref()) else {
            return;
        };

        let widget = panel.widget();
        tracing::debug!(
            opening = !widget.is_visible(),
            position = paned.position(),
            position_set = paned.is_position_set(),
            paned_width = paned.width(),
            max = paned.max_position(),
            "preview: toggle"
        );
        if widget.is_visible() {
            widget.set_visible(false);
            panel.clear_content();
            *self.imp().last_preview_path.borrow_mut() = None;
            self.arm_preview_watch(None);
            drop(panel_ref);
            drop(paned_ref);
            #[cfg(feature = "preview-rich")]
            self.set_theater_mode(false);
            self.sync_sidebar(false, true);
        } else {
            widget.set_visible(true);
            drop(panel_ref);
            drop(paned_ref);
            self.apply_preview_width();
            if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
                self.update_preview(sel);
            }
        }
    }

    pub fn reload_column_config(&self) {
        let folders_first = crate::config::load_folders_first();
        if let Some(scroll) = self.imp().tab().file_scroll.borrow().as_ref() {
            set_density_class(scroll);
        }
        if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
            dv.apply_column_config();
            dv.apply_folders_first(folders_first);
        }
        self.autofit_detail_columns();
        self.refresh();
    }

    #[cfg(feature = "preview-rich")]
    pub fn rerender_preview(&self) {
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            panel.rerender();
        }
    }

    fn autofit_detail_columns(&self) {
        if self.imp().tab().current_view.get() != ViewKind::Detail {
            return;
        }
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else { return };
            let tab = win.imp().tab();
            let dv_ref = tab.detail_view.borrow();
            let Some(dv) = dv_ref.as_ref() else { return };
            let tab = win.imp().tab();
            let sm_ref = tab.sort_model.borrow();
            let Some(sm) = sm_ref.as_ref() else { return };
            dv.autofit_sliced(sm.upcast_ref::<gtk4::gio::ListModel>());
        });
    }

    fn mark_first_listing_frame(&self) {
        if crate::perf::enabled() && !crate::perf::seen("first-listing") {
            crate::perf::mark_once("first-listing");
            let started = glib::monotonic_time();
            #[cfg(feature = "perf-script")]
            let script_win = self.downgrade();
            latency::measure(self, started, move |t| {
                crate::perf::mark_once_ago("first-frame-rows", latency::ago(t.as_ref()));
                #[cfg(feature = "perf-script")]
                if let Some(win) = script_win.upgrade() {
                    perf_script::start(&win);
                }
                if let Some(t) = t {
                    tracing::debug!(
                        target: "drake::perf",
                        layout_ms = t.layout_ms, paint_ms = t.paint_ms,
                        present_ms = t.present_ms, wait_ms = t.wait_ms,
                        "perf: first frame (rows) timings"
                    );
                }
            });
        }
    }

    fn update_preview(&self, sel: &gtk4::MultiSelection) {
        self.preview_path(self.preview_target(sel).as_deref());
    }

    fn preview_target(&self, sel: &gtk4::MultiSelection) -> Option<PathBuf> {
        self.cursor_file().or_else(|| {
            let bitset = sel.selection();
            (bitset.size() > 0)
                .then(|| {
                    sel.item(bitset.nth(0))
                        .and_downcast::<FileEntry>()
                        .map(|e| e.path())
                })
                .flatten()
        })
    }

    fn preview_path(&self, path: Option<&std::path::Path>) {
        let panel_ref = self.imp().preview_panel.borrow();
        let Some(panel) = panel_ref.as_ref() else {
            return;
        };
        if !panel.widget().is_visible() {
            return;
        }
        let pinned = self.imp().tab().pinned_preview.borrow().clone();
        let path = pinned.as_deref().or(path);
        let same = self.imp().last_preview_path.borrow().as_deref() == path;
        if same {
            return;
        }
        *self.imp().last_preview_path.borrow_mut() = path.map(std::path::Path::to_path_buf);
        self.arm_preview_watch(path);
        panel.update(path, self.window_id());
    }

    fn arm_preview_watch(&self, path: Option<&std::path::Path>) {
        if let Some(monitor) = self.imp().preview_monitor.borrow_mut().take() {
            monitor.cancel();
        }
        if let Some(id) = self.imp().preview_refresh_debounce.borrow_mut().take() {
            id.remove();
        }
        let Some(path) = path else { return };
        let Some(parent) = path.parent() else { return };
        let monitor = match gio::File::for_path(parent)
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        {
            Ok(monitor) => monitor,
            Err(error) => {
                tracing::warn!(%error, "preview: could not watch content changes");
                return;
            }
        };
        let path = path.to_path_buf();
        let weak = self.downgrade();
        monitor.connect_changed(move |_, file, other, _| {
            if file.path().as_ref() == Some(&path)
                || other.and_then(gio::prelude::FileExt::path).as_ref() == Some(&path)
            {
                if let Some(win) = weak.upgrade() {
                    win.queue_preview_refresh();
                }
            }
        });
        *self.imp().preview_monitor.borrow_mut() = Some(monitor);
    }

    fn queue_preview_refresh(&self) {
        if self.imp().preview_refresh_debounce.borrow().is_some() {
            return;
        }
        let Some(path) = self.imp().last_preview_path.borrow().clone() else {
            return;
        };
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(
            crate::tuning::listing::FOLDER_WATCH_DEBOUNCE,
            move || {
                let Some(win) = weak.upgrade() else { return };
                win.imp().preview_refresh_debounce.borrow_mut().take();
                if win.imp().last_preview_path.borrow().as_ref() != Some(&path) {
                    return;
                }
                if let Some(panel) = win.imp().preview_panel.borrow().as_ref() {
                    if panel.widget().is_visible() {
                        tracing::debug!(path = %path.display(), "preview: refreshing changed content");
                        panel.update(Some(&path), win.window_id());
                    }
                };
            },
        );
        *self.imp().preview_refresh_debounce.borrow_mut() = Some(id);
    }

    #[cfg(feature = "preview-rich")]
    fn toggle_preview_pin(&self) {
        if self.imp().tab().pinned_preview.borrow().is_some() {
            self.unpin_preview("button");
            return;
        }
        let Some(path) = self.imp().last_preview_path.borrow().clone() else {
            return;
        };
        tracing::debug!(path = %path.display(), "preview: pin");
        self.imp().tab().dir_model.mark_pinned(Some(&path));
        *self.imp().tab().pinned_preview.borrow_mut() = Some(path);
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            panel.set_pinned_state(true);
        }
    }

    fn unpin_preview(&self, reason: &str) {
        let Some(path) = self.imp().tab().pinned_preview.borrow_mut().take() else {
            return;
        };
        tracing::debug!(path = %path.display(), reason, "preview: unpin");
        self.imp().tab().dir_model.mark_pinned(None);
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            panel.set_pinned_state(false);
        }
        let sel = self.imp().tab().selection.borrow().clone();
        if let Some(sel) = sel {
            self.update_preview(&sel);
        }
    }

    #[cfg(feature = "preview-rich")]
    fn goto_pinned_preview(&self) {
        let Some(path) = self.imp().tab().pinned_preview.borrow().clone() else {
            return;
        };
        tracing::debug!(path = %path.display(), "preview: go to pinned file");
        #[cfg(feature = "preview-rich")]
        self.set_theater_mode(false);
        self.reveal_in_folder(path);
    }

    fn open_terminal(&self, folder: PathBuf) {
        let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
        let label = strings::msg_opening_terminal(&folder.display().to_string());
        tracing::debug!(folder = %folder.display(), "open-terminal: submitted");
        self.submit_effect(
            crate::core::effect::Priority::Interactive,
            crate::core::effect::EffectKind::Navigating,
            None,
            label,
            async move {
                let _ = tx.send(open_terminal_in(folder).await).await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(result) = rx.recv().await else { return };
            let Some(win) = weak.upgrade() else { return };
            if let Err(msg) = result {
                win.show_status_message(&msg, tracing::Level::WARN);
            }
        });
    }

    /// A local link clicked in the preview. A file the shown listing holds gets
    /// the cursor without a reload; anything else goes through navigation, which
    /// enters a folder and reveals a file in its folder.
    #[cfg(feature = "preview-rich")]
    pub(crate) fn open_preview_link(&self, path: PathBuf) {
        if self.entry_of(&path).is_some_and(|e| !e.is_dir()) {
            self.reveal_in_folder(path);
        } else {
            self.navigate(path);
        }
    }

    /// An external link clicked in the preview, opted in: the system handler
    /// opens it, started and reaped off the main loop.
    #[cfg(feature = "preview-rich")]
    pub(crate) fn open_external_link(&self, uri: String) {
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let target = uri.clone();
            let launched = crate::TOKIO
                .spawn_blocking(move || {
                    spawn_reaped(std::process::Command::new("xdg-open").arg(&target))
                })
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
            tracing::debug!(uri, ok = launched.is_ok(), "preview: external link opened");
            if let (Err(e), Some(win)) = (launched, win.upgrade()) {
                win.show_status_message(
                    &strings::msg_external_link_failed(&uri, &e.to_string()),
                    tracing::Level::WARN,
                );
            }
        });
    }

    fn reveal_in_folder(&self, path: PathBuf) {
        let Some(dir) = path.parent().map(std::path::Path::to_path_buf) else {
            return;
        };
        let here = dir == self.imp().tab().dir_model.current_path();
        let search_hit_view = self.search_hit_view_shown();
        tracing::debug!(path = %path.display(), here, flat = self.imp().tab().flat_view.get(), search_hit_view, "reveal in folder");
        if here && search_hit_view {
            self.recursive_reveal_in_root(path);
            return;
        }
        if here && !self.imp().tab().flat_view.get() {
            self.focus_file(&path);
            return;
        }
        *self.imp().tab().pending_reveal.borrow_mut() =
            Some((dir.clone(), path, self.imp().tab().marks_gen.get()));
        if here {
            self.set_flat_view(false, "show-in-folder");
        } else {
            self.navigate(dir);
        }
    }

    pub fn set_view(&self, kind: ViewKind) {
        self.dispatch(Command::SetView {
            window_id: self.window_id(),
            kind: to_core_view(kind),
        });
    }

    pub fn focus_file(&self, path: &Path) {
        self.place_target(path);
        if let Some(i) = self.index_of_path(path) {
            self.focus_active_view(i);
        }
        self.dispatch(Command::FocusFile {
            window_id: self.window_id(),
            path: path.to_path_buf(),
        });
    }

    fn clear_type_ahead(&self) {
        self.imp().tab().type_ahead_buf.borrow_mut().clear();
        if let Some(id) = self.imp().tab().type_ahead_reset.borrow_mut().take() {
            id.remove();
        }
    }

    fn type_ahead(&self, ch: char) {
        self.user_placed_cursor();
        let typing = crate::config::get().typing.clone();

        let ch = ch.to_ascii_lowercase();
        let query = {
            let tab = self.imp().tab();
            let mut buf = tab.type_ahead_buf.borrow_mut();
            buf.push(ch);
            buf.clone()
        };
        let mut best = self.best_type_ahead_match(&query);
        if best.is_none() && query.chars().count() > 1 {
            let restart = ch.to_string();
            best = self.best_type_ahead_match(&restart);
            if best.is_some() {
                tracing::debug!(dropped = %query, "type-ahead: no match, restarted from the last key");
                *self.imp().tab().type_ahead_buf.borrow_mut() = restart;
            }
        }
        if best.is_none() {
            tracing::debug!(query = %query, "type-ahead: no match, buffer cleared");
            self.imp().tab().type_ahead_buf.borrow_mut().clear();
        }

        if let Some(id) = self.imp().tab().type_ahead_reset.borrow_mut().take() {
            id.remove();
        }
        {
            let win = self.downgrade();
            let delay = std::time::Duration::from_millis(if best.is_some() {
                typing.type_ahead_ms
            } else {
                typing.type_ahead_miss_ms
            });
            let id = glib::timeout_add_local_once(delay, move || {
                let Some(win) = win.upgrade() else { return };
                win.imp().tab().type_ahead_buf.borrow_mut().clear();
                *win.imp().tab().type_ahead_reset.borrow_mut() = None;
            });
            *self.imp().tab().type_ahead_reset.borrow_mut() = Some(id);
        }

        if let Some(i) = best {
            if self.mode_policy().type_ahead_selects {
                self.move_and_select(i);
            } else {
                self.focus_row_at_index(i);
            }
        }
    }

    fn stat_rows_for_sort(&self) {
        let key = self
            .imp()
            .tab()
            .detail_view
            .borrow()
            .as_ref()
            .and_then(views::detail::DetailView::primary_sort)
            .map(|(key, _)| key);
        let Some(key) = key.filter(|k| k == "size" || k == "mtime" || k == "acl") else {
            return;
        };
        let win = self.downgrade();
        let hook: MetadataHook = Rc::new(move |filled| {
            if let Some(win) = win.upgrade() {
                win.metadata_landed(filled);
            }
        });
        crate::model::stat_entry::request_all(
            &self.imp().tab().dir_model,
            self.window_id(),
            key == "acl",
            hook,
        );
    }

    fn metadata_landed(&self, filled: &[FileEntry]) {
        let by_meta = self
            .imp()
            .tab()
            .detail_view
            .borrow()
            .as_ref()
            .and_then(views::detail::DetailView::primary_sort)
            .is_some_and(|(key, _)| key == "size" || key == "mtime" || key == "acl");
        if !by_meta {
            return;
        }
        let sorting = self
            .imp()
            .tab()
            .sort_model
            .borrow()
            .as_ref()
            .is_some_and(super::model::sorted::SortedModel::pending);
        if !sorting && filled.len() <= crate::tuning::listing::SORT_UPDATE_ROWS {
            self.imp().tab().dir_model.entries_changed(filled);
        } else {
            self.schedule_resort();
        }
    }

    fn schedule_resort(&self) {
        if self.imp().tab().resort_timer.borrow().is_some() {
            self.imp().tab().resort_pending.set(true);
            return;
        }
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = win.upgrade() {
                win.resort_by_meta("first batch");
            }
        });
        self.arm_resort_gap();
    }

    fn arm_resort_gap(&self) {
        const RESORT_GAP: std::time::Duration = crate::tuning::listing::RESORT_GAP;
        let win = self.downgrade();
        let id = glib::timeout_add_local_once(RESORT_GAP, move || {
            let Some(win) = win.upgrade() else { return };
            *win.imp().tab().resort_timer.borrow_mut() = None;
            if win.imp().tab().resort_pending.replace(false) {
                win.resort_by_meta("coalesced batches");
                win.arm_resort_gap();
            }
        });
        *self.imp().tab().resort_timer.borrow_mut() = Some(id);
    }

    fn resort_by_meta(&self, why: &str) {
        let tab = self.imp().tab();
        let dv = tab.detail_view.borrow();
        let by_meta = dv
            .as_ref()
            .and_then(views::detail::DetailView::primary_sort)
            .is_some_and(|(key, _)| key == "size" || key == "mtime" || key == "acl");
        if let Some(dv) = dv.as_ref().filter(|_| by_meta) {
            tracing::debug!(why, "sort: re-sort after metadata landed");
            dv.resort();
        }
    }

    fn best_type_ahead_match(&self, query: &str) -> Option<u32> {
        let pattern = crate::core::fuzzy::compile(query);
        self.best_match_by(|name| crate::core::fuzzy::score_compiled(&pattern, name))
    }

    pub(super) fn best_match_by(&self, score: impl Fn(&str) -> Option<u32>) -> Option<u32> {
        let tab = self.imp().tab();
        let sel_ref = tab.selection.borrow();
        let sel = sel_ref.as_ref()?;
        let mut best: Option<(u32, u32)> = None;
        for i in 0..sel.n_items() {
            let Some(e) = sel.item(i).and_downcast::<FileEntry>() else {
                continue;
            };
            if let Some(s) = score(&e.name()) {
                if best.is_none_or(|(bs, _)| s > bs) {
                    best = Some((s, i));
                }
            }
        }
        best.map(|(_, i)| i)
    }

    fn advance_to_next_row(&self) {
        let Some(current) = self.imp().last_preview_path.borrow().clone() else {
            return;
        };
        let Some(idx) = self.index_of_path(&current) else {
            return;
        };
        let len = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, gio::prelude::ListModelExt::n_items);
        let Some(next) = preview::next_row(idx, len) else {
            tracing::debug!("play-next: last row, stopping");
            return;
        };
        let Some(path) = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .and_then(|s| s.item(next))
            .and_downcast::<FileEntry>()
            .map(|e| e.path())
        else {
            return;
        };
        tracing::debug!(path = %path.display(), "play-next: advancing");
        if preview::is_media_path(&path) {
            preview::request_autoplay(&path);
        }
        let cursor_follows = self.focus_is_in_file_view();
        if self.mode_policy().target_marks {
            self.select_and_scroll_to(&path);
        } else if !cursor_follows {
            self.reveal_row(next);
            self.preview_path(Some(&path));
        }
        if cursor_follows {
            self.focus_active_view(next);
        }
    }

    fn select_and_scroll_to(&self, path: &std::path::Path) {
        let tab = self.imp().tab();
        let sel_ref = tab.selection.borrow();
        if let Some(sel) = sel_ref.as_ref() {
            for i in 0..sel.n_items() {
                if let Some(e) = sel.item(i).and_downcast::<FileEntry>() {
                    if e.path() == path {
                        sel.select_item(i, true);
                        match self.imp().tab().current_view.get() {
                            ViewKind::Detail => {
                                if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                                    dv.scroll_to(i);
                                }
                            }
                            ViewKind::Thumb => {
                                if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref()
                                {
                                    tv.scroll_to(i);
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    fn setup_context_menu(&self, scroll: &gtk4::ScrolledWindow) {
        let open_action = gio::SimpleAction::new("open-selected", None);
        {
            let win = self.downgrade();
            open_action.connect_activate(move |_, _| {
                let Some(win) = win.upgrade() else { return };
                let row = win
                    .imp()
                    .menu_row
                    .borrow()
                    .clone()
                    .or_else(|| win.cursor_file());
                if let Some(path) = row {
                    win.launch_file(path);
                }
            });
        }
        self.add_action(&open_action);

        let rename_action = gio::SimpleAction::new("rename-selected", None);
        {
            let win = self.downgrade();
            rename_action.connect_activate(move |_, _| {
                if let Some(win) = win.upgrade() {
                    win.start_rename_selected();
                }
            });
        }
        self.add_action(&rename_action);

        let pin_action = gio::SimpleAction::new("pin-to-sidebar", None);
        {
            let win = self.downgrade();
            pin_action.connect_activate(move |_, _| {
                let Some(win) = win.upgrade() else { return };
                if let Some(entry) = win.first_target_entry() {
                    if entry.is_dir() {
                        win.request_bookmark_edit(sidebar::BookmarkEdit::Add(entry.path()));
                    }
                }
            });
        }
        self.add_action(&pin_action);

        let open_with_action = gio::SimpleAction::new("open-with", Some(glib::VariantTy::STRING));
        {
            let win = self.downgrade();
            open_with_action.connect_activate(move |_, param| {
                let Some(win) = win.upgrade() else { return };
                use gtk4::gio::prelude::*;
                let Some(id) = param.and_then(|v| v.str().map(std::borrow::ToOwned::to_owned))
                else {
                    return;
                };
                let paths = win.operation_targets();
                if paths.is_empty() {
                    return;
                }
                let name = app_catalogue::name_of(&id).unwrap_or_else(|| id.clone());
                let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
                {
                    let (id, name, paths) = (id.clone(), name.clone(), paths.clone());
                    win.submit_effect(
                        crate::core::effect::Priority::Interactive,
                        crate::core::effect::EffectKind::Navigating,
                        None,
                        strings::msg_opening_with(&name),
                        async move {
                            // Finding the application reads every `.desktop` file.
                            let launched =
                                tokio::task::spawn_blocking(move || open_with(&id, &paths))
                                    .await
                                    .unwrap_or_else(|e| Err(e.to_string()));
                            let _ = tx.send(launched).await;
                            crate::core::effect::EffectState::Done(
                                crate::core::effect::EffectOutcome::Unit,
                            )
                        },
                    );
                }
                tracing::debug!(app = %id, n = paths.len(), "open-with: launch submitted");
                let weak = win.downgrade();
                glib::spawn_future_local(async move {
                    let Ok(launched) = rx.recv().await else {
                        return;
                    };
                    let Some(win) = weak.upgrade() else { return };
                    if let Err(msg) = launched {
                        win.show_status_message(&msg, tracing::Level::WARN);
                    }
                });
            });
        }
        self.add_action(&open_with_action);

        let gesture = gtk4::GestureClick::new();
        gesture.set_button(3);
        {
            let win = self.downgrade();
            gesture.connect_released(move |_, _, x, y| {
                let Some(win) = win.upgrade() else { return };
                win.show_row_context_menu_at(x, y);
            });
        }
        scroll.add_controller(gesture);

        let drop = gtk4::DropTarget::new(
            gtk4::gdk::FileList::static_type(),
            gtk4::gdk::DragAction::COPY | gtk4::gdk::DragAction::MOVE,
        );
        drop.connect_enter(|t, _, _| crate::window::views::drop_action(t));

        let hover: std::rc::Rc<std::cell::RefCell<Option<gtk4::Widget>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let probed_folder: std::rc::Rc<std::cell::RefCell<Option<PathBuf>>> =
            std::rc::Rc::default();
        {
            let win = self.downgrade();
            let hover = hover.clone();
            let probed_folder = probed_folder.clone();
            drop.connect_motion(move |t, x, y| {
                let Some(win) = win.upgrade() else {
                    return gtk4::gdk::DragAction::empty();
                };
                let candidate = win.pick_row_at(x, y);
                let mut cur = hover.borrow_mut();
                let same = matches!(
                    (cur.as_ref(), candidate.as_ref()),
                    (Some(w), Some((c, _))) if w == c
                );
                if !same {
                    if let Some(old) = cur.take() {
                        old.remove_css_class("drop-hover");
                    }
                    probed_folder.borrow_mut().take();
                    if let Some((w, path)) = candidate {
                        *cur = Some(w.clone());
                        let (tx, rx) = async_channel::bounded::<crate::core::path::Probe>(1);
                        let id = {
                            let path = path.clone();
                            let tx = tx.clone();
                            win.submit_effect(
                                crate::core::effect::Priority::Interactive,
                                crate::core::effect::EffectKind::Navigating,
                                Some(crate::model::stat_helper::probe_deadline()),
                                strings::msg_loading_path(&path),
                                async move {
                                    let probe =
                                        crate::model::stat_helper::probe_via_helper(&path).await;
                                    let _ = tx.send(probe).await;
                                    crate::core::effect::EffectState::Done(
                                        crate::core::effect::EffectOutcome::Unit,
                                    )
                                },
                            )
                        };
                        let prev = win.imp().tab().hover_probe_gen.replace(id);
                        crate::SCHEDULER.cancel(prev);
                        tracing::debug!(
                            gen = id.0,
                            ?path,
                            "drop-hover: probe submitted (off-loop)"
                        );
                        let win2 = win.downgrade();
                        let hover2 = hover.clone();
                        let probed_folder = probed_folder.clone();
                        glib::spawn_future_local(async move {
                            let Ok(probe) = rx.recv().await else { return };
                            let Some(win2) = win2.upgrade() else { return };
                            if win2.imp().tab().hover_probe_gen.get() != id {
                                tracing::debug!(
                                    gen = id.0,
                                    "drop-hover: probe superseded, dropping"
                                );
                                return;
                            }
                            let is_dir = matches!(
                                probe,
                                crate::core::path::Probe::DirOk
                                    | crate::core::path::Probe::DirNoPerm
                            );
                            tracing::debug!(gen = id.0, ?probe, "drop-hover: probe folded");
                            let cur = hover2.borrow();
                            if is_dir && cur.as_ref() == Some(&w) {
                                w.add_css_class("drop-hover");
                                *probed_folder.borrow_mut() = Some(path);
                            }
                        });
                    }
                }
                crate::window::views::drop_action(t)
            });
        }
        {
            let hover = hover.clone();
            drop.connect_leave(move |_| {
                if let Some(w) = hover.borrow_mut().take() {
                    w.remove_css_class("drop-hover");
                }
            });
        }
        {
            let win = self.downgrade();
            let hover = hover.clone();
            drop.connect_drop(move |target, value, x, y| {
                let Some(win) = win.upgrade() else {
                    return false;
                };
                if let Some(w) = hover.borrow_mut().take() {
                    w.remove_css_class("drop-hover");
                }
                let folder = probed_folder.borrow_mut().take();
                let into = win
                    .pick_row_at(x, y)
                    .map(|(_, p)| p)
                    .filter(|p| folder.as_ref() == Some(p));
                let Some((paths, is_move)) = crate::window::views::drop_paths(target, value) else {
                    return false;
                };
                let dest = into.unwrap_or_else(|| win.imp().tab().dir_model.current_path());
                tracing::debug!(dest = %dest.display(), "drop: destination");
                win.drop_files_to(paths, dest, is_move)
            });
        }
        scroll.add_controller(drop);
        self.setup_image_drop(scroll);
    }

    fn setup_image_drop(&self, scroll: &gtk4::ScrolledWindow) {
        const IMAGE_MIMES: &[&str] = &[
            "image/png",
            "image/jpeg",
            "image/webp",
            "image/gif",
            "image/avif",
        ];
        let formats = gtk4::gdk::ContentFormats::new(IMAGE_MIMES);
        let target = gtk4::DropTargetAsync::new(Some(formats), gtk4::gdk::DragAction::COPY);
        target.connect_accept(|_, drop| {
            let formats = drop.formats();
            let foreign_image =
                drop.drag().is_none() && IMAGE_MIMES.iter().any(|m| formats.contain_mime_type(m));
            tracing::debug!(foreign_image, formats = %formats.to_str(), "image drop: offered");
            foreign_image
        });
        let win = self.downgrade();
        target.connect_drop(move |_, drop, _, _| {
            let Some(win) = win.upgrade() else {
                return false;
            };
            let drop = drop.clone();
            let dest = win.imp().tab().dir_model.current_path();
            glib::spawn_future_local(async move {
                let local = read_dropped_local_files(&drop).await;
                if !local.is_empty() {
                    drop.finish(gtk4::gdk::DragAction::COPY);
                    tracing::debug!(
                        n = local.len(),
                        "image drop: carries local files; copying them"
                    );
                    win.drop_files_to(local, dest, false);
                    return;
                }
                let result = read_dropped_image(&drop, IMAGE_MIMES).await;
                match result {
                    Ok((mime, data)) => {
                        drop.finish(gtk4::gdk::DragAction::COPY);
                        tracing::debug!(%mime, bytes = data.len(), "image drop: read");
                        win.apply_transfer(
                            crate::transfer_data::TransferData::Bytes { mime, data },
                            dest,
                        );
                    }
                    Err(message) => {
                        drop.finish(gtk4::gdk::DragAction::empty());
                        win.show_status_message(&message, tracing::Level::WARN);
                    }
                }
            });
            true
        });
        scroll.add_controller(target);
    }

    fn pick_row_at(&self, x: f64, y: f64) -> Option<(gtk4::Widget, PathBuf)> {
        let scroll = self.imp().tab().file_scroll.borrow().clone()?;
        let mut w = scroll.pick(x, y, gtk4::PickFlags::DEFAULT)?;
        loop {
            if let Some(path) = crate::window::views::row_path(&w) {
                return Some((w, path));
            }
            w = w.parent()?;
        }
    }

    pub(crate) fn drop_files_to(
        &self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
    ) -> bool {
        let sources = filter_transfer_sources(sources, &dest, is_move);
        if sources.is_empty() {
            return false;
        }
        self.copy_or_move_with_conflicts(sources, dest, is_move, TransferOrigin::Plain);
        true
    }

    fn copy_or_move_with_conflicts(
        &self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        origin: TransferOrigin,
    ) {
        let (tx, rx) =
            async_channel::bounded::<Vec<(PathBuf, crate::ops::transfer::ConflictKind)>>(1);
        {
            let sources = sources.clone();
            let dest = dest.clone();
            let tx = tx.clone();
            self.submit_effect(
                crate::core::effect::Priority::Interactive,
                crate::core::effect::EffectKind::Listing,
                None,
                strings::msg_loading_path(&dest),
                async move {
                    let conflicts =
                        crate::ops::transfer::find_conflicts_via_helper(&sources, &dest).await;
                    let _ = tx.send(conflicts).await;
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
        }
        tracing::debug!(
            ?dest,
            n_sources = sources.len(),
            "conflict-scan: submitted (off-loop)"
        );
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(conflicts) = rx.recv().await else {
                return;
            };
            let Some(win) = win.upgrade() else { return };
            let n = conflicts.len();
            let folders = conflicts
                .iter()
                .filter(|(_, k)| *k == crate::ops::transfer::ConflictKind::DirOnDir)
                .count();
            let files = n - folders;
            tracing::debug!(n_conflicts = n, files, folders, "conflict-scan: folded");
            if conflicts.is_empty() {
                win.dispatch_copy_or_move(
                    sources,
                    dest,
                    is_move,
                    origin,
                    crate::core::ConflictPolicy::KeepBoth,
                );
                return;
            }
            if conflicts
                .iter()
                .all(|(src, _)| src.parent() == Some(dest.as_path()))
            {
                tracing::debug!(
                    n_conflicts = n,
                    "conflict-scan: every clash is a source onto itself → keep both"
                );
                win.dispatch_copy_or_move(
                    sources,
                    dest,
                    is_move,
                    origin,
                    crate::core::ConflictPolicy::KeepBoth,
                );
                return;
            }
            use crate::core::ConflictPolicy;
            use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
            let names: Vec<String> = conflicts
                .iter()
                .filter_map(|(c, _)| c.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            let overwrite = match (files > 0, folders > 0) {
                (_, false) => strings::LBL_CONFLICT_REPLACE,
                (false, true) => strings::LBL_CONFLICT_MERGE,
                (true, true) => strings::LBL_CONFLICT_REPLACE_MERGE,
            };
            let go: std::rc::Rc<dyn Fn(ConflictPolicy)> = {
                let win = win.downgrade();
                std::rc::Rc::new(move |policy| {
                    let Some(win) = win.upgrade() else { return };
                    tracing::debug!(?policy, "conflict: chosen");
                    win.dispatch_copy_or_move(
                        sources.clone(),
                        dest.clone(),
                        is_move,
                        origin,
                        policy,
                    );
                })
            };
            let (skip, keep, over) = (go.clone(), go.clone(), go);
            Surface::centred(strings::msg_conflict_title(files, folders))
                .body(Body::Stack(
                    Stack::new()
                        .prose(strings::msg_conflict_explain(files, folders))
                        .paths(names, Some(12)),
                ))
                .action_close(Role::Cancel, strings::LBL_CANCEL)
                .action(Role::Neutral, strings::LBL_CONFLICT_SKIP, move || {
                    skip(ConflictPolicy::Skip);
                })
                .action(Role::Primary, strings::LBL_CONFLICT_KEEP_BOTH, move || {
                    keep(ConflictPolicy::KeepBoth);
                })
                .action(Role::Destructive, overwrite, move || {
                    over(ConflictPolicy::Overwrite);
                })
                .present(&win);
        });
    }

    fn dispatch_copy_or_move(
        &self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        origin: TransferOrigin,
        policy: crate::core::ConflictPolicy,
    ) {
        let shelf = match origin {
            TransferOrigin::Shelf(after) => Some(after),
            _ => None,
        };
        let cmd = if is_move {
            Command::Move {
                sources,
                destination: dest,
                conflict: policy,
                shelf,
            }
        } else {
            Command::Copy {
                sources,
                destination: dest,
                conflict: policy,
                shelf,
            }
        };
        let result = self.dispatch(cmd);
        if let (CommandResult::JobStarted { id }, TransferOrigin::CutPaste, true) =
            (result, origin, is_move)
        {
            self.imp().cut_paste_jobs.borrow_mut().insert(id);
        }
    }

    pub fn show_row_context_menu_at(&self, x: f64, y: f64) {
        let tab = self.imp().tab();
        let scroll_ref = tab.file_scroll.borrow();
        let Some(scroll) = scroll_ref.as_ref().cloned() else {
            return;
        };
        let tab = self.imp().tab();
        let sel_ref = tab.selection.borrow();
        let Some(selection) = sel_ref.as_ref() else {
            return;
        };

        let mut on_empty = true;
        let mut replaced = false;
        let mut clicked = None;
        if let Some(leaf) = scroll.pick(x, y, gtk4::PickFlags::DEFAULT) {
            let mut w = leaf;
            let path = loop {
                if let Some(path) = crate::window::views::row_path(&w) {
                    break Some(path);
                }
                match w.parent() {
                    Some(p) => w = p,
                    None => break None,
                }
            };
            if let Some(path) = path {
                on_empty = false;
                clicked = Some(path.clone());
                if let Some(i) = self.index_of_path(&path) {
                    if !selection.is_selected(i) {
                        self.user_changed_marks("right-click outside the marks");
                        selection.select_item(i, true);
                        self.set_anchor(Some(path.clone()), "right-click outside set");
                        replaced = true;
                    }
                    self.focus_row_at_index(i);
                }
            }
        }

        drop(sel_ref);
        if replaced {
            self.recursive_marks_replaced("right-click outside the marks");
        }
        self.present_context_menu_at(&scroll, x, y, on_empty, clicked);
    }

    fn present_context_menu_at_focus(&self) {
        let Some(scroll) = self.imp().tab().file_scroll.borrow().clone() else {
            return;
        };
        let (x, y) = self
            .root()
            .and_then(|r| r.focus())
            .and_then(|f| f.compute_bounds(&scroll))
            .map_or((8.0, 8.0), |b| {
                (f64::from(b.x()) + 8.0, f64::from(b.y() + b.height()))
            });
        let row = self.cursor_file();
        self.present_context_menu_at(&scroll, x, y, false, row);
    }

    fn clipboard_has_paste(&self) -> bool {
        self.core().borrow().clipboard.is_some()
    }

    fn present_context_menu_at(
        &self,
        anchor: &gtk4::ScrolledWindow,
        x: f64,
        y: f64,
        on_empty: bool,
        row: Option<PathBuf>,
    ) {
        use crate::window::popup::list::{List, Row, RowState};
        use crate::window::popup::menu::{Menu, Page};

        let can_paste = self.clipboard_has_paste();

        let keyed = |row: Row, action: &str| row.key(action);
        let targets = if on_empty {
            Vec::new()
        } else {
            self.operation_targets()
        };
        let n_selected = targets.len();
        let first = targets.first().and_then(|p| self.entry_of(p));
        let cwd = self.imp().tab().dir_model.current_path();
        let (title, detail) = match (n_selected, first.as_ref()) {
            (1, Some(e)) => {
                let detail = (!e.is_dir() && e.meta_loaded())
                    .then(|| crate::model::file_entry::format_size(e.size()));
                (e.name(), detail)
            }
            (n, _) if n > 1 => (strings::msg_menu_items(n), None),
            _ => (
                cwd.file_name()
                    .map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned()),
                None,
            ),
        };
        let mut groups: Vec<Vec<Row>> = Vec::new();
        let for_folder = n_selected == 0 || first.is_none();
        let on_one_dir = n_selected == 1
            && first
                .as_ref()
                .is_some_and(super::model::file_entry::FileEntry::is_dir);
        let target_dir = match first.as_ref().filter(|_| on_one_dir) {
            Some(e) => e.path(),
            None => cwd.clone(),
        };
        tracing::debug!(target_dir = %target_dir.display(), on_one_dir, "context menu: target dir");
        let cwd_listed = self
            .imp()
            .sidebar
            .borrow()
            .as_ref()
            .is_some_and(|sb| sb.contains(&cwd));
        let folder_groups = |prefix: &str| -> Vec<Vec<Row>> {
            let mut edit = Vec::new();
            if can_paste {
                edit.push(keyed(
                    Row::new(format!("{prefix}paste"), strings::LBL_MENU_PASTE)
                        .icon("edit-paste-symbolic"),
                    "paste",
                ));
            }
            if !cwd_listed {
                edit.push(
                    Row::new(
                        format!("{prefix}pin-cwd"),
                        strings::LBL_MENU_PIN_THIS_FOLDER,
                    )
                    .icon("view-pin-symbolic"),
                );
            }
            let terminal = Row::new(
                format!("{prefix}open-terminal"),
                strings::LBL_MENU_OPEN_TERMINAL,
            )
            .icon("utilities-terminal-symbolic");
            vec![
                vec![terminal],
                edit,
                vec![Row::new(format!("{prefix}new"), strings::LBL_MENU_NEW)
                    .icon("list-add-symbolic")
                    .submenu()],
            ]
        };
        match (n_selected, first) {
            (0, _) | (_, None) => groups.extend(folder_groups("")),
            (n, Some(entry)) => {
                let one = n == 1;
                let mut open = vec![
                    Row::new("open", strings::LBL_MENU_OPEN).icon("document-open-symbolic"),
                    Row::new("open-with", strings::LBL_MENU_OPEN_WITH).submenu(),
                ];
                if one || row.is_some() {
                    open.push(keyed(
                        Row::new("rename", strings::LBL_MENU_RENAME).icon("document-edit-symbolic"),
                        "file.rename",
                    ));
                }
                if one && entry.link_kind() != crate::model::file_entry::LinkKind::No {
                    open.push(keyed(
                        Row::new("edit-link", strings::LBL_MENU_EDIT_LINK)
                            .icon("insert-link-symbolic"),
                        "link.edit",
                    ));
                }
                if one && (self.imp().tab().flat_view.get() || self.search_hit_view_shown()) {
                    open.push(
                        Row::new("show-in-folder", strings::LBL_MENU_SHOW_IN_FOLDER)
                            .icon("folder-open-symbolic"),
                    );
                }
                if on_one_dir {
                    open.push(
                        Row::new("open-terminal", strings::LBL_MENU_OPEN_TERMINAL)
                            .icon("utilities-terminal-symbolic"),
                    );
                }
                groups.push(open);
                let mut clip = vec![
                    keyed(
                        Row::new("cut", strings::LBL_MENU_CUT).icon("edit-cut-symbolic"),
                        "cut",
                    ),
                    keyed(
                        Row::new("copy", strings::LBL_MENU_COPY).icon("edit-copy-symbolic"),
                        "copy",
                    ),
                ];
                if one && !entry.is_dir() {
                    clip.push(Row::new("copy-contents", strings::LBL_MENU_COPY_CONTENTS));
                }
                if on_one_dir && can_paste {
                    clip.push(keyed(
                        Row::new("paste", strings::LBL_MENU_PASTE).icon("edit-paste-symbolic"),
                        "paste",
                    ));
                }
                groups.push(clip);
                if on_one_dir {
                    groups.push(vec![Row::new("new", strings::LBL_MENU_NEW)
                        .icon("list-add-symbolic")
                        .submenu()]);
                }
                let mut rest = vec![keyed(
                    Row::new("delete", strings::LBL_MENU_MOVE_TO_TRASH)
                        .icon("user-trash-symbolic")
                        .state(RowState::Danger),
                    "file.trash",
                )];
                if one && entry.is_dir() {
                    rest.push(
                        Row::new("pin", strings::LBL_MENU_PIN_TO_FAVORITES)
                            .icon("view-pin-symbolic"),
                    );
                }
                groups.push(rest);
                if !self.search_hit_view_shown() {
                    groups.push(vec![Row::new("cwd", strings::LBL_MENU_CURRENT_FOLDER)
                        .icon("folder-symbolic")
                        .submenu()]);
                }
            }
        }
        tracing::debug!(n_selected, on_empty, "context menu: built for its target");
        let mut root = List::menu().header(title, detail);
        for (i, group) in groups.into_iter().filter(|g| !g.is_empty()).enumerate() {
            if i > 0 {
                root = root.rule();
            }
            for row in group {
                root = root.row(row);
            }
        }

        let mut menu = Menu::new(root);
        let with_new = |menu: Menu, prefix: &str| {
            let id = |s: &str| format!("{prefix}{s}");
            let new_sub = List::menu()
                .row(
                    Row::new(id("new-folder"), strings::LBL_MENU_NEW_DIRECTORY)
                        .icon("folder-new-symbolic"),
                )
                .row(
                    Row::new(id("new-file"), strings::LBL_MENU_NEW_FILE)
                        .icon("document-new-symbolic"),
                )
                .row(Row::new(id("new-symlink"), strings::LBL_MENU_NEW_SYMLINK))
                .row(Row::new(id("new-hardlink"), strings::LBL_MENU_NEW_HARDLINK));
            menu.drill(id("new"), Page::Submenu(new_sub))
        };
        if for_folder || on_one_dir {
            menu = with_new(menu, "");
        }
        if !for_folder {
            let mut page = List::menu();
            for (i, group) in folder_groups("cwd-")
                .into_iter()
                .filter(|g| !g.is_empty())
                .enumerate()
            {
                if i > 0 {
                    page = page.rule();
                }
                for row in group {
                    page = page.row(row);
                }
            }
            menu = with_new(menu.drill("cwd", Page::Submenu(page)), "cwd-");
        }
        if !for_folder {
            menu = menu.drill(
                "open-with",
                Page::Picker(Self::build_open_with_picker(&targets)),
            );
        }

        let chosen: std::rc::Rc<std::cell::RefCell<Option<String>>> = std::rc::Rc::default();
        let pick = chosen.clone();
        let win_close = self.downgrade();
        menu.on_activate(move |id| *pick.borrow_mut() = Some(id.to_string()))
            .on_close(move || {
                let Some(win_close) = win_close.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                win_close.grab_active_view_focus();
                if let Some(id) = chosen.borrow_mut().take() {
                    win_close.imp().menu_targets.replace(Some(targets.clone()));
                    win_close.imp().menu_row.replace(row.clone());
                    win_close.activate_menu_id(&id, &target_dir);
                    win_close.imp().menu_targets.replace(None);
                    win_close.imp().menu_row.replace(None);
                }
            })
            .present(anchor, x, y);
    }

    fn activate_menu_id(&self, id: &str, target_dir: &std::path::Path) {
        tracing::debug!(id, target_dir = %target_dir.display(), "context menu: activate id");
        let cwd = self.imp().tab().dir_model.current_path();
        let (id, target_dir) = match id.strip_prefix("cwd-") {
            Some(rest) => (rest, cwd.as_path()),
            None => (id, target_dir),
        };
        match id {
            "paste" => return self.paste_into(target_dir.to_path_buf()),
            "new-folder" => return self.new_folder_in(target_dir.to_path_buf()),
            "new-file" => return self.new_file_in(target_dir.to_path_buf()),
            "new-symlink" => {
                return self.show_link_form(
                    crate::window::actions::LinkKind::Symbolic,
                    target_dir.to_path_buf(),
                    None,
                )
            }
            "new-hardlink" => {
                return self.show_link_form(
                    crate::window::actions::LinkKind::Hard,
                    target_dir.to_path_buf(),
                    None,
                )
            }
            "open-terminal" => return self.open_terminal(target_dir.to_path_buf()),
            _ => {}
        }
        if id == "pin-cwd" {
            let cwd = self.imp().tab().dir_model.current_path();
            tracing::debug!(window_id = self.window_id(), path = %cwd.display(), "context menu: pin open folder");
            self.request_bookmark_edit(sidebar::BookmarkEdit::Add(cwd));
            return;
        }
        if id == "edit-link" {
            if let Some(path) = self.operation_targets().into_iter().next() {
                self.request_link_edit(path);
            }
            return;
        }
        if id == "show-in-folder" {
            if let Some(path) = self.operation_targets().into_iter().next() {
                self.reveal_in_folder(path);
            }
            return;
        }
        let action = match id {
            "open" => "win.open-selected",
            "open-with" => return,
            "rename" => "win.rename-selected",
            "cut" => "win.cut",
            "copy" => "win.copy",
            "copy-contents" => "win.copy-contents",
            "delete" => "win.delete",
            "pin" => "win.pin-to-sidebar",
            desktop_id => {
                let _ = gtk4::prelude::WidgetExt::activate_action(
                    self,
                    "win.open-with",
                    Some(&desktop_id.to_variant()),
                );
                return;
            }
        };
        let _ = gtk4::prelude::WidgetExt::activate_action(self, action, None);
    }

    fn build_open_with_picker(targets: &[PathBuf]) -> crate::window::popup::list::List {
        use crate::window::popup::list::{List, Row, RowState};

        let ctype = Self::content_type_of(targets);
        let (all, for_type) = app_catalogue::known(ctype.as_deref());
        let rows =
            app_catalogue::picker_rows(all.as_deref().unwrap_or_default(), for_type.as_ref());
        let mut picker = List::picker("search apps…");
        if all.is_none() && rows.is_empty() {
            // The first answer is still on its way; the next opening has it.
            return picker
                .row(Row::new("", strings::LBL_LOADING_APPLICATIONS).state(RowState::Disabled));
        }
        for r in rows {
            let mut row = Row::new(r.id, r.name);
            if r.divider_above {
                row = row.divider_above();
            }
            if r.default {
                row = row
                    .meta(strings::LBL_OPEN_WITH_DEFAULT)
                    .state(RowState::Current);
            }
            picker = picker.row(row);
        }
        picker
    }

    /// Opens the link form to edit the symbolic link at `path`. Its raw
    /// target is read by a helper first; a file that is no symbolic link, a
    /// failed read, a newer request or a closed window open nothing.
    pub(crate) fn request_link_edit(&self, path: PathBuf) {
        let Some(entry) = self.entry_of(&path) else {
            return;
        };
        if entry.link_kind() == crate::model::file_entry::LinkKind::No {
            tracing::debug!(path = %path.display(), "edit link: not a symbolic link");
            return;
        }
        let Some(base) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let asked = self.imp().link_edit_gen.get().wrapping_add(1);
        self.imp().link_edit_gen.set(asked);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let link = path.clone();
        crate::SCHEDULER.submit(
            crate::core::effect::EffectMeta {
                id: crate::SCHEDULER.next_id(),
                class: crate::core::effect::EffectClass::Read,
                priority: crate::core::effect::Priority::Interactive,
                deadline: None,
                label: strings::msg_loading_path(&path),
                window: Some(self.window_id()),
            },
            async move {
                let _ = tx.send(crate::headless::stat_helper::read_link_via_helper(&link).await);
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let target = rx.await.ok().flatten();
            let Some(win) = weak.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            if win.imp().link_edit_gen.get() != asked {
                tracing::debug!("edit link: a newer request replaced this one");
                return;
            }
            let Some(target) = target else {
                win.show_status_message(strings::MSG_LINK_UNREADABLE, tracing::Level::WARN);
                return;
            };
            tracing::debug!(path = %path.display(), target = %target.display(), "edit link: form");
            win.show_link_form(
                crate::window::actions::LinkKind::Symbolic,
                base,
                Some(link_form::Editing {
                    link_path: path,
                    target,
                }),
            );
        });
    }

    /// The edit form's confirm: one `EditLink` for what the fields ask, or
    /// nothing when they are as they were. False keeps the form open.
    fn apply_link_edit(
        &self,
        editing: &link_form::Editing,
        base: &Path,
        name: &str,
        target: &str,
    ) -> bool {
        let (new_name, new_target) = match link_form::edit_request(editing, name, target) {
            link_form::EditRequest::Unchanged => return true,
            link_form::EditRequest::Apply {
                new_name,
                new_target,
            } => (new_name, new_target),
        };
        let new_link_path = base.join(&new_name);
        tracing::debug!(link = %editing.link_path.display(), new = %new_link_path.display(),
            target = %new_target.display(), "link form: editing link");
        match self.dispatch(Command::EditLink {
            window_id: self.window_id(),
            link_path: editing.link_path.clone(),
            old_target: editing.target.clone(),
            new_link_path: new_link_path.clone(),
            new_target,
        }) {
            CommandResult::JobStarted { id } => {
                if base == self.imp().tab().dir_model.current_path() {
                    *self.imp().tab().pending_reveal.borrow_mut() = Some((
                        base.to_path_buf(),
                        new_link_path,
                        self.imp().tab().marks_gen.get(),
                    ));
                } else {
                    self.imp()
                        .new_item_jobs
                        .borrow_mut()
                        .insert(id, (new_link_path, NewItemFollowUp::Reveal));
                }
                true
            }
            CommandResult::Error { message } => {
                self.show_status_message(&message, tracing::Level::WARN);
                false
            }
            _ => true,
        }
    }

    fn show_link_form(
        &self,
        kind: crate::window::actions::LinkKind,
        base: PathBuf,
        editing: Option<link_form::Editing>,
    ) {
        use crate::window::popup::{
            actions::{ActionGate, Role},
            stack::{FieldRef, Stack},
            Body, NoteLine, NoteSeverity, Surface,
        };
        let (target_ref, name_ref) = (FieldRef::new(), FieldRef::new());
        let (name_note, target_note) = (NoteLine::new(), NoteLine::new());
        let create_gate = ActionGate::new();
        let state = std::rc::Rc::new(link_form::State::default());
        let verdict = {
            let (state, target_ref, name_ref) =
                (state.clone(), target_ref.clone(), name_ref.clone());
            move || {
                link_form::verdict(&link_form::Input {
                    kind,
                    target: target_ref.text().trim(),
                    name: name_ref.text().trim(),
                    numbered: state.numbered.get(),
                    taken: state.taken.borrow().as_ref(),
                    target_fact: state.target_fact.get(),
                })
            }
        };
        let refresh = {
            let (verdict, create_gate, name_note, target_note) = (
                verdict.clone(),
                create_gate.clone(),
                name_note.clone(),
                target_note.clone(),
            );
            move || {
                let v = verdict();
                for (line, note) in [(&name_note, &v.name_note), (&target_note, &v.target_note)] {
                    line.set(note.as_ref().map(|(tone, text)| {
                        let severity = match tone {
                            link_form::Tone::Info => NoteSeverity::Info,
                            link_form::Tone::Danger => NoteSeverity::Danger,
                        };
                        (severity, text.as_str())
                    }));
                }
                create_gate.set(v.can_create);
            }
        };
        let create = {
            let win = self.downgrade();
            let (verdict, base, target_ref, name_ref) = (
                verdict.clone(),
                base.clone(),
                target_ref.clone(),
                name_ref.clone(),
            );
            let editing = editing.clone();
            move || {
                let Some(win) = win.upgrade() else {
                    return true;
                };
                if !verdict().can_create {
                    return false;
                }
                let target_str = target_ref.text().trim().to_string();
                let name_str = name_ref.text().trim().to_string();
                if let Some(editing) = &editing {
                    return win.apply_link_edit(editing, &base, &name_str, &target_str);
                }
                let target_path = PathBuf::from(crate::window::path_bar::expand_tilde(&target_str));
                let target_path = match kind {
                    crate::window::actions::LinkKind::Hard if target_path.is_relative() => {
                        base.join(target_path)
                    }
                    _ => target_path,
                };
                let link_path = base.join(&name_str);
                tracing::debug!(?target_path, ?link_path, ?kind, "link form: creating link");
                let create_kind = match kind {
                    crate::window::actions::LinkKind::Symbolic => {
                        crate::core::UniqueCreateKind::Symlink {
                            target: target_path,
                        }
                    }
                    crate::window::actions::LinkKind::Hard => {
                        crate::core::UniqueCreateKind::Hardlink {
                            target: target_path,
                        }
                    }
                };
                match win.dispatch(Command::CreateUnique {
                    dir: base.clone(),
                    stem: name_str,
                    kind: create_kind,
                }) {
                    CommandResult::JobStarted { id } => {
                        if base == win.imp().tab().dir_model.current_path() {
                            *win.imp().tab().pending_reveal.borrow_mut() =
                                Some((base.clone(), link_path, win.imp().tab().marks_gen.get()));
                        } else {
                            win.imp()
                                .new_item_jobs
                                .borrow_mut()
                                .insert(id, (link_path, NewItemFollowUp::Reveal));
                        }
                        true
                    }
                    CommandResult::Error { message } => {
                        win.show_status_message(&message, tracing::Level::WARN);
                        false
                    }
                    _ => true,
                }
            }
        };
        let (title, confirm) = match (&editing, kind) {
            (Some(_), _) => (strings::TTL_EDIT_LINK, strings::LBL_SAVE),
            (None, crate::window::actions::LinkKind::Symbolic) => {
                (strings::TTL_NEW_SYMLINK, strings::LBL_CREATE)
            }
            (None, crate::window::actions::LinkKind::Hard) => {
                (strings::TTL_NEW_HARDLINK, strings::LBL_CREATE)
            }
        };
        let (target_text, name_text) = editing.as_ref().map_or_else(Default::default, |e| {
            (
                e.target.to_string_lossy().into_owned(),
                e.name().to_string_lossy().into_owned(),
            )
        });
        Surface::centred(title)
            .body(Body::Stack(
                Stack::new()
                    .key_value(
                        strings::LBL_FIELD_LINK_FOLDER,
                        crate::core::path_complete::display_tilde(&base),
                    )
                    .field_ref(
                        strings::LBL_FIELD_TARGET,
                        target_text,
                        Some(strings::LBL_TARGET_PATH.to_string()),
                        None,
                        &target_ref,
                    )
                    .field_ref(
                        strings::LBL_FIELD_NAME,
                        name_text,
                        Some(strings::LBL_LINK_NAME_PLACEHOLDER.to_string()),
                        None,
                        &name_ref,
                    ),
            ))
            .note_line(&name_note)
            .note_line(&target_note)
            .action_close(Role::Cancel, strings::LBL_CANCEL)
            .action_check(Role::Primary, confirm, create)
            .gate(&create_gate)
            .present(self);
        let (Some(target), Some(name)) = (target_ref.entry(), name_ref.entry()) else {
            tracing::warn!("link form: the surface was not presented");
            return;
        };
        let target_completion = crate::window::path_complete::PathCompletion::attach_bare(
            &target,
            crate::window::path_complete::Opts {
                include_files: true,
            },
        );
        target_completion.set_base(base.clone());
        self.register_binding_scope(&target, "popup.link.target");
        crate::window::popup::keys::register(
            &target,
            std::rc::Rc::new(LinkFormKeys {
                completion: target_completion,
                name: name.clone(),
            }),
        );

        // An edited link keeps its name unless the user changes it.
        let name_touched = std::rc::Rc::new(std::cell::Cell::new(editing.is_some()));
        let autofill = {
            let (state, name, target, name_touched) = (
                state.clone(),
                name.clone(),
                target.clone(),
                name_touched.clone(),
            );
            move || {
                if name_touched.get() {
                    return;
                }
                let text = crate::window::path_bar::expand_tilde(target.text().trim());
                let (filled, numbered) =
                    link_form::autofill_name(&text, state.taken.borrow().as_ref());
                state.numbered.set(numbered);
                state.filling.set(true);
                name.set_text(&filled);
                state.filling.set(false);
            }
        };
        {
            let (state, name_touched, refresh) =
                (state.clone(), name_touched.clone(), refresh.clone());
            name.connect_changed(move |e| {
                if e.has_focus() && !state.filling.get() {
                    name_touched.set(true);
                    state.numbered.set(false);
                }
                refresh();
            });
        }
        {
            let (state, autofill, refresh) = (state.clone(), autofill.clone(), refresh.clone());
            let listed = base.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            crate::SCHEDULER.submit(
                crate::core::effect::EffectMeta {
                    id: crate::SCHEDULER.next_id(),
                    class: crate::core::effect::EffectClass::Read,
                    priority: crate::core::effect::Priority::Interactive,
                    deadline: Some(crate::model::stat_helper::read_dir_deadline()),
                    label: strings::msg_loading_path(&listed),
                    window: Some(self.window_id()),
                },
                async move {
                    let _ = tx.send(crate::model::stat_helper::read_dir_via_helper(&listed).await);
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
            glib::spawn_future_local(async move {
                let Ok(Ok(entries)) = rx.await else {
                    tracing::debug!("link form: the folder's names stay unknown");
                    return;
                };
                // The edited link's own name is not taken from itself.
                let own = editing
                    .as_ref()
                    .map(|e| e.name().to_string_lossy().into_owned());
                *state.taken.borrow_mut() = Some(
                    entries
                        .into_iter()
                        .map(|(n, _)| n.to_string_lossy().into_owned())
                        .filter(|n| own.as_ref() != Some(n))
                        .collect(),
                );
                autofill();
                refresh();
            });
        }
        {
            let (state, autofill, refresh) = (state.clone(), autofill.clone(), refresh.clone());
            let weak = self.downgrade();
            target.connect_changed(move |e| {
                let asked = state.target_gen.get().wrapping_add(1);
                state.target_gen.set(asked);
                state.target_fact.set(link_form::TargetFact::Unknown);
                autofill();
                refresh();
                let text = e.text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let path = base.join(crate::window::path_bar::expand_tilde(&text));
                let (state, refresh, weak, base) =
                    (state.clone(), refresh.clone(), weak.clone(), base.clone());
                glib::timeout_add_local_once(
                    crate::tuning::layout::LINK_TARGET_CHECK_GAP,
                    move || {
                        if state.target_gen.get() != asked {
                            return;
                        }
                        let Some(win) = weak.upgrade() else { return };
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        let paths = vec![base.clone(), path.clone()];
                        crate::SCHEDULER.submit(
                            crate::core::effect::EffectMeta {
                                id: crate::SCHEDULER.next_id(),
                                class: crate::core::effect::EffectClass::Read,
                                priority: crate::core::effect::Priority::Interactive,
                                deadline: None,
                                label: strings::msg_loading_path(&path),
                                window: Some(win.window_id()),
                            },
                            async move {
                                let _ =
                                    tx.send(crate::headless::stat_helper::stat_links(&paths).await);
                                crate::core::effect::EffectState::Done(
                                    crate::core::effect::EffectOutcome::Unit,
                                )
                            },
                        );
                        glib::spawn_future_local(async move {
                            let Ok(stats) = rx.await else { return };
                            if state.target_gen.get() != asked {
                                return;
                            }
                            state
                                .target_fact
                                .set(link_form::target_fact(kind, &base, &path, &stats));
                            refresh();
                        });
                    },
                );
            });
        }
        refresh();
    }

    #[allow(clippy::needless_pass_by_value)] // the window's public entry point keeps taking an owned path
    pub fn navigate(&self, path: PathBuf) {
        self.navigate_intent(&path, NavIntent::Push);
    }

    fn navigate_intent(&self, path: &Path, intent: NavIntent) {
        self.navigate_request(path, intent, None);
    }

    fn navigate_request(
        &self,
        path: &Path,
        intent: NavIntent,
        reply: Option<tokio::sync::oneshot::Sender<CommandResult>>,
    ) {
        if self.imp().closed.get() {
            if let Some(reply) = reply {
                let _ = reply.send(CommandResult::error("window closed"));
            }
            return;
        }
        type Resolved = Result<(PathBuf, Option<PathBuf>, Option<String>), String>;
        let (tx, rx) = async_channel::bounded::<Resolved>(1);
        let candidate = crate::core::path::absolutize(path);
        let collapse_loops = crate::config::get().view.collapse_link_loops;
        let id = {
            let candidate = candidate.clone();
            let tx = tx.clone();
            self.submit_effect(
                crate::core::effect::Priority::Nav,
                crate::core::effect::EffectKind::Navigating,
                Some(crate::model::stat_helper::probe_deadline()),
                strings::msg_loading_path(&candidate),
                async move {
                    let (probe, real) = crate::model::stat_helper::probe_resolved_via_helper(&candidate).await;
                    let target = match real {
                        Some(real) if collapse_loops => {
                            tracing::debug!(link = %candidate.display(), real = %real.display(), "nav: link loop collapsed");
                            real
                        }
                        _ => candidate,
                    };
                    let res = match intent {
                        NavIntent::Open { .. } => Ok(crate::navigation::classify_open(&target, probe)),
                        _ => crate::navigation::classify_reveal(&target, probe).map(|(dir, file)| (dir, file, None)),
                    };
                    let _ = tx.send(res).await;
                    crate::core::effect::EffectState::Done(
                        crate::core::effect::EffectOutcome::Unit,
                    )
                },
            )
        };
        let prev = self.imp().tab().nav_generation.replace(id);
        crate::SCHEDULER.cancel(prev);

        tracing::debug!(gen = id.0, ?candidate, ?intent, "nav: probe submitted");
        let candidate_for_fallback = candidate.clone();
        crate::perf::mark_once("first-nav-submitted");
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let res = rx.recv().await;
            #[cfg(feature = "test-hooks")]
            if let Err(e) = crate::ops::wayland_test::navigation().await {
                tracing::error!("Wayland navigation gate: {e}");
                return;
            }
            let Some(win) = win.upgrade() else { return };
            let cur = win.imp().tab().nav_generation.get();
            if cur != id {
                tracing::debug!(
                    gen = id.0,
                    current = cur.0,
                    "nav: probe superseded, dropping"
                );
                if let Some(reply) = reply {
                    let _ = reply.send(CommandResult::error("navigation superseded"));
                }
                return;
            }
            match res {
                Ok(Ok((resolved, reveal, warning))) => {
                    let imp = win.imp();
                    if let Some(msg) = warning {
                        tracing::warn!(window_id = win.window_id(), "{msg}");
                    }
                    match intent {
                        NavIntent::Push | NavIntent::Open { .. } => {
                            let tab = imp.tab();
                            let mut history = tab.nav_history.borrow_mut();
                            let pos = imp.tab().nav_pos.get();
                            history.truncate(pos + 1);
                            history.push(resolved.clone());
                            let new_pos = history.len() - 1;
                            drop(history);
                            imp.tab().nav_pos.set(new_pos);
                            tracing::debug!(
                                gen = id.0,
                                ?resolved,
                                pos = new_pos,
                                "nav: committed (push)"
                            );
                            crate::perf::mark_once("first-nav-committed");
                        }
                        NavIntent::ReplacePos(target) => {
                            if target >= imp.tab().nav_history.borrow().len() {
                                tracing::debug!(
                                    gen = id.0,
                                    target,
                                    "nav: replace-pos out of range, dropping"
                                );
                                return;
                            }
                            imp.tab().nav_pos.set(target);
                            tracing::debug!(
                                gen = id.0,
                                ?resolved,
                                pos = target,
                                "nav: committed (replace-pos)"
                            );
                        }
                    }
                    if let Some(file) = reveal {
                        tracing::debug!(gen = id.0, ?file, dir = ?resolved, "nav: reveal file");
                        *imp.tab().pending_reveal.borrow_mut() =
                            Some((resolved.clone(), file, imp.tab().marks_gen.get()));
                    }
                    let result = wcore::commit_navigate(&win.core(), resolved.clone());
                    if crate::config::get().zoxide.add
                        && !matches!(result, CommandResult::Error { .. })
                    {
                        *imp.tab().zoxide_entered.borrow_mut() = Some(resolved);
                    }
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                }
                Ok(Err(msg)) => {
                    if let Some(reply) = reply {
                        let _ = reply.send(CommandResult::error(msg.clone()));
                    }
                    win.imp().tab().nav_focus_intent.set(false);
                    win.line_nav_failed(id);
                    win.show_status_message(&msg, tracing::Level::WARN);
                }
                Err(_) => {
                    win.imp().tab().nav_focus_intent.set(false);
                    win.line_nav_failed(id);
                    if let Some(reply) = reply {
                        let _ =
                            reply.send(CommandResult::error("navigation cancelled or timed out"));
                    }
                    if let NavIntent::Open { retry: false } = intent {
                        tracing::warn!(
                            window_id = win.window_id(),
                            "{}",
                            strings::msg_open_fallback_no_answer(&candidate_for_fallback)
                        );
                        win.navigate_intent(
                            &crate::navigation::home_candidate(),
                            NavIntent::Open { retry: true },
                        );
                    }
                }
            }
        });
    }

    fn on_folder_changed(&self, path: &Path) {
        self.set_flat_view(false, "navigate");
        self.clear_type_ahead();
        let line_nav = self.line_nav_arrived();
        self.search_folder_changed(line_nav.as_ref());
        self.recursive_folder_changed(path, line_nav.as_ref());
        self.imp().tab().cursor_placed.set(false);
        let nav_intent = self.imp().tab().nav_focus_intent.replace(false);
        let had_view_focus = self.focus_is_in_file_view() || nav_intent;
        tracing::debug!(nav_intent, had_view_focus, "nav: focus home on load");
        let reveal = self
            .imp()
            .tab()
            .pending_reveal
            .take()
            .and_then(|(dir, file, marks_gen)| (dir == path).then_some((file, marks_gen)));
        let marks_gen = reveal
            .as_ref()
            .map_or(self.imp().tab().marks_gen.get(), |(_, gen)| *gen);
        let reveal = reveal.map(|(file, _)| file);
        let same_folder = self.imp().tab().dir_model.current_path() == path;
        let (selection, marks_exact, marks_gen) = if self.mode_policy().target_marks {
            (reveal.iter().cloned().collect(), false, marks_gen)
        } else if same_folder {
            (self.marks_by_path(), true, self.imp().tab().marks_gen.get())
        } else {
            (Vec::new(), false, marks_gen)
        };
        self.imp()
            .tab()
            .nav_epoch
            .set(self.imp().tab().nav_epoch.get().wrapping_add(1));
        self.imp().tab().dir_model.load(path);
        *self.imp().tab().pending_select_restore.borrow_mut() = Some(imp::RestoreState {
            dir: self.imp().tab().dir_model.current_path(),
            generation: self.imp().tab().dir_model.generation(),
            selection,
            select_all: false,
            focus_index: 0,
            landing_after: None,
            landing_before: None,
            had_view_focus: had_view_focus || reveal.is_some(),
            focus_region: self.focus_region_weak(),
            intent: reveal.is_some(),
            focus_path: reveal,
            cursor_gen: self.imp().tab().cursor_gen.get(),
            marks_gen,
            marks_exact,
        });
        self.arm_watch(path);

        if let Some(pb) = self.imp().path_bar.borrow().as_ref() {
            pb.exit_edit_mode();
            pb.set_path(path);
        }
        if let Some(panel) = self.imp().preview_panel.borrow().as_ref() {
            panel.on_navigate();
        }

        {
            let load_path = path.to_path_buf();
            let (tx, rx) = async_channel::bounded::<(String, String)>(1);
            let id = {
                let tx = tx.clone();
                let load_path = load_path.clone();
                self.submit_effect(
                    crate::core::effect::Priority::Background,
                    crate::core::effect::EffectKind::Listing,
                    None,
                    strings::msg_loading_path(&load_path),
                    async move {
                        let sort = tokio::task::spawn_blocking(move || {
                            crate::db::folder_memory_load_owned(&load_path)
                        })
                        .await
                        .unwrap_or_else(|_| ("name".to_string(), "asc".to_string()));
                        let _ = tx.send(sort).await;
                        crate::core::effect::EffectState::Done(
                            crate::core::effect::EffectOutcome::Unit,
                        )
                    },
                )
            };
            let prev = self.imp().tab().folder_memory_gen.replace(id);
            crate::SCHEDULER.cancel(prev);
            tracing::debug!(
                gen = id.0,
                ?load_path,
                "folder-memory: load submitted (off-loop)"
            );
            let win = self.downgrade();
            glib::spawn_future_local(async move {
                let Ok((col, dir)) = rx.recv().await else {
                    return;
                };
                let Some(win) = win.upgrade() else { return };
                if win.imp().tab().folder_memory_gen.get() != id {
                    tracing::debug!(gen = id.0, "folder-memory: load superseded, dropping");
                    return;
                }
                if win.imp().tab().dir_model.current_path() != load_path {
                    tracing::debug!(gen = id.0, "folder-memory: load stale path, dropping");
                    return;
                }
                let order = if dir == "desc" {
                    gtk4::SortType::Descending
                } else {
                    gtk4::SortType::Ascending
                };
                if let Some(dv) = win.imp().tab().detail_view.borrow().as_ref() {
                    win.imp().tab().applying_sort.set(true);
                    dv.apply_sort(&col, order);
                    win.imp().tab().applying_sort.set(false);
                }
                tracing::debug!(gen = id.0, %col, %dir, "folder-memory: load folded");
                crate::perf::mark_once("first-folder-memory");
            });
        }

        let tab = self.imp().tab();
        let history = tab.nav_history.borrow();
        let pos = self.imp().tab().nav_pos.get();
        if let Some(b) = self.imp().back_btn.borrow().as_ref() {
            b.set_sensitive(pos > 0);
        }
        if let Some(b) = self.imp().forward_btn.borrow().as_ref() {
            b.set_sensitive(pos + 1 < history.len());
        }
        if let Some(b) = self.imp().up_btn.borrow().as_ref() {
            b.set_sensitive(path.parent().is_some());
        }

        self.set_title(Some(&strings::ttl_window(&crate::version::marker(), path)));

        #[cfg(feature = "git")]
        self.update_git_label(path);
    }

    #[cfg(feature = "git")]
    fn update_git_label(&self, dir: &std::path::Path) {
        self.submit_git(
            |imp| &imp.git_label_effect,
            "git-label",
            strings::msg_git_branch(dir),
            dir.to_path_buf(),
            {
                let dir = dir.to_path_buf();
                async move {
                    crate::git::branch_status(&dir)
                        .await
                        .map_or_default(|s| s.display())
                }
            },
            |win, text: String| {
                if let Some(label) = win.imp().git_label.borrow().as_ref() {
                    label.set_text(&text);
                }
            },
        );
    }

    #[cfg(feature = "git")]
    fn submit_git<T: Send + 'static>(
        &self,
        slot: fn(&imp::DrakeWindow) -> &std::cell::Cell<crate::core::effect::EffectId>,
        perf_label: &'static str,
        label: String,
        dir: PathBuf,
        work: impl std::future::Future<Output = T> + Send + 'static,
        fold: impl FnOnce(&DrakeWindow, T) + 'static,
    ) {
        let (tx, rx) = async_channel::bounded::<T>(1);
        let id = self.submit_effect(
            crate::core::effect::Priority::Background,
            crate::core::effect::EffectKind::Details,
            Some(crate::tuning::listing::GIT_DEADLINE),
            label,
            async move {
                let started = std::time::Instant::now();
                let value = work.await;
                crate::perf::record(perf_label, started.elapsed(), None);
                let _ = tx.send(value).await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        crate::SCHEDULER.cancel(slot(self.imp()).replace(id));
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(value) = rx.recv().await else { return };
            let Some(win) = win.upgrade() else { return };
            if slot(win.imp()).get() != id || win.imp().tab().dir_model.current_path() != dir {
                tracing::debug!(what = perf_label, dir = %dir.display(), "git: stale result dropped");
                return;
            }
            fold(&win, value);
        });
    }

    #[cfg(feature = "git")]
    pub(crate) fn reload_git_symbols(&self) {
        tracing::debug!("config: git symbols changed, redrawing the git column");
        self.update_git_symbols(&self.imp().tab().dir_model.current_path());
    }

    #[cfg(feature = "git")]
    fn update_git_symbols(&self, dir: &std::path::Path) {
        self.submit_git(
            |imp| &imp.git_symbols_effect,
            "git-status-worker",
            strings::msg_git_status(dir),
            dir.to_path_buf(),
            {
                let dir = dir.to_path_buf();
                async move { crate::git::folder_status(&dir).await }
            },
            |win, result| {
                let Some(map) = result else {
                    if let Some(dv) = win.imp().tab().detail_view.borrow().as_ref() {
                        dv.set_git_column_visible(false);
                    }
                    return;
                };
                if let Some(dv) = win.imp().tab().detail_view.borrow().as_ref() {
                    dv.set_git_column_visible(true);
                }
                let symbols = crate::git::Symbols::load();
                let entries = win.imp().tab().dir_model.imp().items.borrow().clone();
                let generation = win.imp().tab().dir_model.generation();
                let effect = win.imp().git_symbols_effect.get();
                let weak = win.downgrade();
                glib::spawn_future_local(async move {
                    let mut entries = entries.into_iter().peekable();
                    while entries.peek().is_some() {
                        let Some(win) = weak.upgrade() else { return };
                        if win.imp().git_symbols_effect.get() != effect
                            || win.imp().tab().dir_model.generation() != generation
                        {
                            return;
                        }
                        {
                            let _span = crate::perf::span("git-symbols-fold");
                            let started = std::time::Instant::now();
                            for entry in entries.by_ref() {
                                let status = entry
                                    .with_path(|path| map.get(path).copied())
                                    .unwrap_or(crate::git::FileStatus::CLEAN);
                                let glyph = symbols.cell(status);
                                if entry.git_symbol() != glyph {
                                    entry.set_git_symbol(glyph.as_str());
                                }
                                if started.elapsed() >= std::time::Duration::from_millis(2) {
                                    break;
                                }
                            }
                        }
                        drop(win);
                        if entries.peek().is_some() {
                            glib::timeout_future_with_priority(
                                glib::Priority::LOW,
                                std::time::Duration::from_millis(1),
                            )
                            .await;
                        }
                    }
                });
            },
        );
    }

    fn consume_rename_focus_intent(&self, path: &std::path::Path) {
        let tab = self.imp().tab();
        let mut pending = tab.pending_rename_focus.borrow_mut();
        if let Some((p, charges, until, _)) = pending.as_mut() {
            if p == path && std::time::Instant::now() <= *until {
                if *charges > 1 {
                    *charges -= 1;
                } else {
                    pending.take();
                }
            }
        }
    }

    fn start_pending_rename_after_listing(&self) {
        let cur = self.imp().tab().dir_model.current_path();
        let pending = {
            let tab = self.imp().tab();
            let mut slot = tab.pending_rename.borrow_mut();
            match slot.as_ref() {
                Some((p, _, _)) if p.parent() == Some(cur.as_path()) => slot.take(),
                _ => None,
            }
        };
        if let Some((path, mode, region)) = pending {
            self.rename_when_shown(path, mode, Self::place_target, Some(region));
        }
    }

    fn on_folder_refreshed(&self, path: &Path) {
        let intent = {
            let tab = self.imp().tab();
            let mut pending = tab.pending_rename_focus.borrow_mut();
            match pending.as_ref() {
                Some((p, _, until, gen)) if std::time::Instant::now() <= *until => {
                    Some((p.clone(), *gen))
                }
                Some(_) => {
                    pending.take();
                    None
                }
                None => None,
            }
        };
        let reveal = {
            let tab = self.imp().tab();
            let mut pending = tab.pending_reveal.borrow_mut();
            match pending.as_ref() {
                Some((dir, _, _)) if *dir == path => {
                    pending.take().map(|(_, file, gen)| (file, gen))
                }
                _ => None,
            }
        };
        let intent = intent.or(reveal);
        let marks_gen = intent
            .as_ref()
            .map_or(self.imp().tab().marks_gen.get(), |(_, gen)| *gen);
        let intent = intent.map(|(p, _)| p);
        let focus_path_is_intent = intent.is_some();
        let target_marks = self.mode_policy().target_marks;
        let (marks_gen, marks_exact) = if focus_path_is_intent && !target_marks {
            (self.imp().tab().marks_gen.get(), true)
        } else {
            (marks_gen, false)
        };
        let select_all = !focus_path_is_intent
            && self
                .imp()
                .tab()
                .selection
                .borrow()
                .as_ref()
                .is_some_and(|sel| {
                    sel.n_items() > 0 && sel.selection().size() == u64::from(sel.n_items())
                });
        let (selection, focus_path) = match intent {
            Some(p) if target_marks => (vec![p.clone()], Some(p)),
            Some(p) => (self.marks_by_path(), Some(p)),
            None => (
                if select_all {
                    Vec::new()
                } else {
                    self.selected_paths()
                },
                self.snapshot_cursor_path(),
            ),
        };
        let focus_index = focus_path
            .as_ref()
            .and_then(|p| self.index_of_path(p))
            .unwrap_or(0);
        let (landing_after, landing_before) =
            self.vanish_landing(focus_path.as_ref().and_then(|p| self.index_of_path(p)));
        let delete_intent = self.imp().tab().delete_focus_intent.replace(false);
        let had_view_focus = focus_path_is_intent
            || delete_intent
            || (self.focus_is_in_file_view() && !self.focus_in_headers());

        if self.imp().tab().flat_view.get() {
            self.load_folder(path);
        } else {
            self.imp().tab().dir_model.refresh(path);
        }
        *self.imp().tab().pending_select_restore.borrow_mut() = Some(imp::RestoreState {
            dir: self.imp().tab().dir_model.current_path(),
            generation: self.imp().tab().dir_model.generation(),
            selection,
            select_all,
            focus_path,
            focus_index,
            landing_after,
            landing_before,
            had_view_focus,
            focus_region: self.focus_region_weak(),
            intent: focus_path_is_intent,
            cursor_gen: self.imp().tab().cursor_gen.get(),
            marks_gen,
            marks_exact,
        });

        #[cfg(feature = "git")]
        self.update_git_label(path);
    }

    fn queue_watch_refresh(&self) {
        if let Some(id) = self.imp().tab().watch_debounce.borrow_mut().take() {
            id.remove();
        }
        let win_inner = self.downgrade();
        let id =
            glib::timeout_add_local(crate::tuning::listing::FOLDER_WATCH_DEBOUNCE, move || {
                if let Some(win) = win_inner.upgrade() {
                    win.imp().tab().watch_debounce.borrow_mut().take();
                    win.refresh();
                }
                glib::ControlFlow::Break
            });
        *self.imp().tab().watch_debounce.borrow_mut() = Some(id);
    }

    fn arm_watch(&self, dir: &std::path::Path) {
        if let Some(id) = self.imp().tab().watch_debounce.borrow_mut().take() {
            id.remove();
        }

        let _span = crate::perf::span("arm-watch");
        let gfile = gio::File::for_path(dir);
        let watched = {
            let _s = crate::perf::span("arm-watch-monitor");
            gfile.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        };
        let monitor = match watched {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("auto-refresh: could not watch {}: {e}", dir.display());
                *self.imp().tab().file_monitor.borrow_mut() = None;
                return;
            }
        };

        let win_weak = self.downgrade();
        monitor.connect_changed(move |_m, file, other, ev| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            if win.imp().tab().flat_view.get() || win.imp().tab().dir_model.is_hits() {
                win.recursive_kept_listing_changed();
                return;
            }
            #[cfg(feature = "git")]
            win.queue_git_refresh();
            if win.try_apply_watch_delta(file, other, ev) {
                win.refresh_status_total();
                return;
            }
            win.queue_watch_refresh();
        });

        *self.imp().tab().file_monitor.borrow_mut() = Some(monitor);

        #[cfg(feature = "git")]
        self.arm_git_watch(dir);
    }

    fn try_apply_watch_delta(
        &self,
        file: &gio::File,
        other: Option<&gio::File>,
        ev: gio::FileMonitorEvent,
    ) -> bool {
        use gio::FileMonitorEvent as Ev;
        let model = &self.imp().tab().dir_model;
        let cwd = model.current_path();
        let child_of_cwd = |f: &gio::File| -> Option<PathBuf> {
            let p = f.path()?;
            (p.parent() == Some(cwd.as_path())).then_some(p)
        };

        match ev {
            Ev::Created | Ev::MovedIn => {
                let Some(p) = child_of_cwd(file) else {
                    return false;
                };
                model.apply_created(&p)
            }
            Ev::Deleted | Ev::MovedOut => {
                let Some(p) = child_of_cwd(file) else {
                    return false;
                };
                let focused_at = (self.focused_path().as_deref() == Some(p.as_path()))
                    .then(|| self.index_of_path(&p))
                    .flatten();
                let had_view_focus = self.focus_is_in_file_view();
                let removed = model.apply_deleted(&p);
                if removed {
                    self.repreview_if_gone(&p);
                    if let Some(idx) = focused_at.and_then(|i| self.successor_after_vanish(i)) {
                        if had_view_focus {
                            self.focus_active_view(idx);
                        } else {
                            self.focus_row_at_index(idx);
                        }
                    }
                }
                removed
            }
            Ev::Renamed => {
                let Some(old) = child_of_cwd(file) else {
                    return false;
                };
                let Some(new) = other.and_then(child_of_cwd) else {
                    return false;
                };
                let renamed = model.apply_renamed(&old, &new);
                if renamed {
                    self.repreview_if_gone(&old);
                }
                renamed
            }
            Ev::Changed | Ev::AttributeChanged | Ev::ChangesDoneHint => {
                let Some(p) = child_of_cwd(file) else {
                    return false;
                };
                model.apply_changed(&p, self.window_id());
                true
            }
            _ => false,
        }
    }

    fn repreview_if_gone(&self, gone: &std::path::Path) {
        if self.imp().tab().pinned_preview.borrow().as_deref() == Some(gone) {
            self.unpin_preview("gone");
            self.show_status_message(strings::MSG_PIN_RELEASED_GONE, tracing::Level::INFO);
            return;
        }
        if self.imp().last_preview_path.borrow().as_deref() != Some(gone) {
            return;
        }
        tracing::debug!(path = %gone.display(), "preview: previewed file removed, re-deriving");
        let sel = self.imp().tab().selection.borrow().clone();
        if let Some(sel) = sel {
            self.update_preview(&sel);
        }
    }

    fn refresh_status_total(&self) {
        self.dispatch(Command::SetSelection {
            window_id: self.window_id(),
            paths: self.selected_paths(),
        });
        self.recount_dot_entries();
        self.refresh_status();
    }

    fn refresh_status(&self) {
        let total = saturating_u32(self.imp().tab().dir_model.imp().items.borrow().len());
        let selected = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, |s| saturating_u32(s.selection().size()));
        self.update_status(total, selected);
    }

    fn recount_dot_entries(&self) {
        self.imp()
            .tab()
            .dot_entries
            .set(self.imp().tab().dir_model.imp().dots.get());
    }

    #[cfg(feature = "git")]
    fn arm_git_watch(&self, dir: &std::path::Path) {
        if let Some(id) = self.imp().tab().git_watch_debounce.borrow_mut().take() {
            id.remove();
        }
        *self.imp().tab().git_monitor.borrow_mut() = None;
        self.submit_git(
            |imp| &imp.git_dir_effect,
            "git-dir",
            strings::msg_git_dir(dir),
            dir.to_path_buf(),
            {
                let dir = dir.to_path_buf();
                async move { crate::git::git_dir(&dir).await }
            },
            |win, git_dir| {
                if let Some(git_dir) = git_dir {
                    win.watch_git_dir(&git_dir);
                }
            },
        );
    }

    #[cfg(feature = "git")]
    fn queue_git_refresh(&self) {
        if let Some(id) = self.imp().tab().git_watch_debounce.borrow_mut().take() {
            id.remove();
        }
        let weak = self.downgrade();
        let id =
            glib::timeout_add_local_once(crate::tuning::listing::GIT_WATCH_DEBOUNCE, move || {
                if let Some(win) = weak.upgrade() {
                    win.imp().tab().git_watch_debounce.borrow_mut().take();
                    let dir = win.imp().tab().dir_model.current_path();
                    win.update_git_symbols(&dir);
                    win.update_git_label(&dir);
                }
            });
        *self.imp().tab().git_watch_debounce.borrow_mut() = Some(id);
    }

    #[cfg(feature = "git")]
    fn watch_git_dir(&self, git_dir: &std::path::Path) {
        let gfile = gio::File::for_path(git_dir);
        let monitor =
            match gfile.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!("git watch: could not watch {}: {e}", git_dir.display());
                    return;
                }
            };

        let win_weak = self.downgrade();
        monitor.connect_changed(move |_m, _f, _other, _ev| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            win.queue_git_refresh();
            win.queue_preview_refresh();
        });

        *self.imp().tab().git_monitor.borrow_mut() = Some(monitor);
    }

    pub fn go_back(&self) {
        if self.imp().tab().flat_view.get() {
            self.set_flat_view(false, "back");
            return;
        }
        let pos = self.imp().tab().nav_pos.get();
        if pos == 0 {
            return;
        }
        let target = pos - 1;
        let path = self.imp().tab().nav_history.borrow()[target].clone();
        self.navigate_intent(&path, NavIntent::ReplacePos(target));
    }

    pub fn go_forward(&self) {
        let pos = self.imp().tab().nav_pos.get();
        let len = self.imp().tab().nav_history.borrow().len();
        if pos + 1 >= len {
            return;
        }
        let target = pos + 1;
        let path = self.imp().tab().nav_history.borrow()[target].clone();
        self.navigate_intent(&path, NavIntent::ReplacePos(target));
    }

    pub fn go_up(&self) {
        if let Some(pb) = self.imp().path_bar.borrow().as_ref() {
            if pb.is_editing() {
                pb.pop_typed_segment();
                return;
            }
        }
        let cwd = self.imp().tab().dir_model.current_path();
        let Some(parent) = cwd.parent() else { return };
        self.navigate(parent.to_path_buf());
    }

    pub fn refresh(&self) {
        if self.search_hit_view_active() {
            self.recursive_kept_listing_changed();
            self.show_status_message(strings::MSG_RECURSIVE_NO_REFRESH, tracing::Level::INFO);
            return;
        }
        if self.rename_edit_active() {
            return;
        }
        if self.imp().tab().refresh_pending.replace(true) {
            return;
        }
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else { return };
            win.imp().tab().refresh_pending.set(false);
            win.dispatch(Command::Refresh {
                window_id: win.window_id(),
            });
        });
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let shown: Vec<PathBuf> = {
            let tab = self.imp().tab();
            let sel = tab.selection.borrow();
            let Some(sel) = sel.as_ref() else {
                return vec![];
            };
            let bits = sel.selection();
            (0..saturating_u32(bits.size()))
                .filter_map(|i| sel.item(bits.nth(i)).and_downcast::<FileEntry>())
                .map(|e| e.path())
                .collect()
        };
        let mut all = shown;
        if self.recursive_marks_len().is_some_and(|n| n > all.len()) {
            let hidden = self.recursive_hidden_marks(&all);
            all.extend(hidden);
        }
        all
    }

    fn cursor_file(&self) -> Option<PathBuf> {
        (self.focus_is_in_file_view() && !self.focus_in_headers())
            .then(|| self.focused_path())
            .flatten()
    }

    fn operation_targets(&self) -> Vec<PathBuf> {
        if let Some(targets) = self.imp().menu_targets.borrow().clone() {
            return targets;
        }
        let marks = self.selected_paths();
        if !marks.is_empty() {
            return marks;
        }
        self.cursor_file().into_iter().collect()
    }

    fn entry_of(&self, path: &std::path::Path) -> Option<FileEntry> {
        let i = self.index_of_path(path)?;
        self.imp()
            .tab()
            .selection
            .borrow()
            .as_ref()?
            .item(i)
            .and_downcast::<FileEntry>()
    }

    fn first_target_entry(&self) -> Option<FileEntry> {
        self.operation_targets()
            .first()
            .and_then(|p| self.entry_of(p))
    }

    fn content_type_of(paths: &[PathBuf]) -> Option<String> {
        let mut ctype: Option<String> = None;
        for path in paths {
            let (t, _uncertain) = gio::content_type_guess(Some(path), None);
            if t.is_empty() {
                return None;
            }
            let t = t.to_string();
            match &ctype {
                None => ctype = Some(t),
                Some(prev) if *prev != t => return None,
                _ => {}
            }
        }
        ctype
    }

    pub(crate) fn is_path_selected(&self, path: &std::path::Path) -> bool {
        let tab = self.imp().tab();
        let sel = tab.selection.borrow();
        let Some(sel) = sel.as_ref() else {
            return false;
        };
        let bits = sel.selection();
        (0..sel.n_items())
            .filter(|&i| bits.contains(i))
            .filter_map(|i| sel.item(i).and_downcast::<FileEntry>())
            .any(|e| e.path() == path)
    }

    pub(crate) fn drag_payload_for(&self, dragged: &std::path::Path) -> Vec<PathBuf> {
        let selected = self.selected_paths();
        if selected.iter().any(|p| p.as_path() == dragged) {
            selected
        } else {
            vec![dragged.to_path_buf()]
        }
    }

    pub(super) fn user_placed_cursor(&self) {
        let imp = self.imp();
        imp.tab().cursor_placed.set(true);
        imp.tab().cursor_gen.set(imp.tab().cursor_gen.get() + 1);
        imp.tab().pending_rename_focus.replace(None);
    }

    pub(super) fn user_changed_marks(&self, why: &str) {
        let imp = self.imp();
        imp.tab().marks_gen.set(imp.tab().marks_gen.get() + 1);
        tracing::debug!(target: "drake::selection", why, marks_gen = imp.tab().marks_gen.get(), "sel/user-marks");
    }

    fn marks_by_path(&self) -> Vec<PathBuf> {
        let tab = self.imp().tab();
        let mut renamed = tab.renamed_marks.borrow_mut();
        let now = std::time::Instant::now();
        renamed.retain(|(_, _, deadline)| now <= *deadline);
        let mut marks = self.selected_paths();
        for mark in &mut marks {
            if let Some((_, new, _)) = renamed.iter().find(|(old, _, _)| old == mark) {
                *mark = new.clone();
            }
        }
        marks
    }

    fn recapture_restore_marks(&self, why: &str) {
        let selection = self.marks_by_path();
        tracing::debug!(target: "drake::selection", why, marks = selection.len(),
            "sel/restore-marks-recaptured");
        if let Some(state) = self
            .imp()
            .tab()
            .pending_select_restore
            .borrow_mut()
            .as_mut()
        {
            state.selection = selection;
            state.select_all = false;
            state.marks_exact = true;
            state.marks_gen = self.imp().tab().marks_gen.get();
        }
    }

    pub(super) fn keep_bulk_open(&self) {
        let imp = self.imp();
        if let Some(bulk) = imp.tab().bulk.borrow_mut().as_mut() {
            bulk.cursor_gen = imp.tab().cursor_gen.get();
        }
    }

    fn focus_in_headers(&self) -> bool {
        self.imp()
            .tab()
            .detail_view
            .borrow()
            .as_ref()
            .is_some_and(|dv| dv.focused_header_index().is_some())
    }

    fn snapshot_cursor_path(&self) -> Option<PathBuf> {
        self.focused_path().or_else(|| {
            self.focus_in_headers()
                .then(|| self.imp().tab().header_return.borrow().clone())
                .flatten()
        })
    }

    fn focused_path(&self) -> Option<PathBuf> {
        let root = self.root()?;
        let focused = root.focus()?;
        if let Some(cell) = first_name_cell(&focused) {
            return Some(cell.path());
        }
        if focused.type_().name() == "GtkListItemWidget" {
            if let Some(p) = focused.first_child().as_ref().and_then(views::row_path) {
                return Some(p);
            }
        }
        let mut w = focused;
        loop {
            if let Some(cell) = w.downcast_ref::<views::name_cell::DrakeNameCell>() {
                return Some(cell.path());
            }
            if let Some(row) = w.downcast_ref::<views::detail_row::DetailRow>() {
                return row.row_path();
            }
            w = w.parent()?;
        }
    }

    fn step_from_empty_selection(&self, key: gtk4::gdk::Key, select: bool) -> bool {
        use gtk4::gdk::Key;
        if self.imp().tab().cursor_placed.get() {
            return false;
        }
        let thumb = self.imp().tab().current_view.get() == ViewKind::Thumb;
        if !thumb && matches!(key, Key::Left | Key::Right) {
            return false;
        }
        let n = {
            let tab = self.imp().tab();
            let sel_ref = tab.selection.borrow();
            let Some(sel) = sel_ref.as_ref() else {
                return false;
            };
            if sel.selection().size() > 0 {
                return false;
            }
            sel.n_items()
        };
        if n == 0 {
            return false;
        }
        let row = if thumb {
            self.imp()
                .tab()
                .thumbnail_view
                .borrow()
                .as_ref()
                .map_or(1, |tv| tv.columns().max(1))
        } else {
            1
        };
        let target = match (self.mode_policy().first_arrow, key) {
            (_, Key::Up | Key::Left) | (crate::core::binding::FirstArrow::First, _) => 0,
            (_, Key::Down) => row,
            (_, Key::Right) => 1,
            _ => return false,
        };
        let target = if target < n { target } else { 0 };
        tracing::debug!(target: "drake::selection", target, select, "sel/first-arrow");
        if select {
            self.move_and_select(target);
        } else {
            self.focus_row_at_index(target);
        }
        true
    }

    pub(super) fn row_shown(&self, e: &FileEntry) -> bool {
        !e.is_dot() || self.imp().tab().show_hidden.get()
    }

    pub(super) fn shown_row_count(&self) -> u32 {
        self.imp()
            .tab()
            .sort_model
            .borrow()
            .as_ref()
            .map_or(0, gio::prelude::ListModelExt::n_items)
    }

    fn path_at_index(&self, idx: u32) -> Option<PathBuf> {
        use gtk4::prelude::ListModelExt;
        let tab = self.imp().tab();
        let model = tab.sort_model.borrow();
        model
            .as_ref()?
            .item(idx)
            .and_downcast::<crate::model::FileEntry>()
            .map(|e| e.path())
    }

    fn index_of_path(&self, path: &std::path::Path) -> Option<u32> {
        self.imp()
            .tab()
            .sort_model
            .borrow()
            .as_ref()?
            .position_of(path)
    }

    fn successor_after_vanish(&self, old_idx: u32) -> Option<u32> {
        let n = self.imp().tab().selection.borrow().as_ref()?.n_items();
        if n == 0 {
            return None;
        }
        self.land_after_vanish(old_idx.min(n - 1))
    }

    fn vanish_landing(&self, cursor: Option<u32>) -> (Option<PathBuf>, Option<PathBuf>) {
        const VANISH_LANDING_SCAN: u32 = 4096;
        let Some(c) = cursor else { return (None, None) };
        let Some(sel) = self.imp().tab().selection.borrow().clone() else {
            return (None, None);
        };
        let n = sel.n_items();
        let path_at = |i: u32| sel.item(i).and_downcast::<FileEntry>().map(|e| e.path());
        let after = (c.saturating_add(1)
            ..n.min(c.saturating_add(1).saturating_add(VANISH_LANDING_SCAN)))
            .find(|&i| !sel.is_selected(i))
            .and_then(path_at);
        let before = (c.saturating_sub(VANISH_LANDING_SCAN)..c.min(n))
            .rev()
            .find(|&i| !sel.is_selected(i))
            .and_then(path_at);
        (after, before)
    }

    fn land_after_vanish(&self, idx: u32) -> Option<u32> {
        let sel = self.imp().tab().selection.borrow().clone()?;
        if idx >= sel.n_items() {
            return None;
        }
        Some(idx)
    }

    fn restore_after_refresh(&self, state: imp::RestoreState) {
        let tab = self.imp().tab();
        let sel = tab.selection.borrow();
        let Some(sel) = sel.as_ref() else { return };
        let n = sel.n_items();
        let focus_position = state
            .focus_path
            .as_ref()
            .and_then(|path| self.index_of_path(path));
        let mut state = state;
        let typing = self.focused_is_text_editable() && !self.focus_in_dismissed_path_bar();
        let popup = self.popup_open() || self.focus_in_popover();
        if state.had_view_focus && (typing || popup) {
            tracing::debug!(typing, popup, "refresh: restore leaves focus where it is");
            state.had_view_focus = false;
        }
        if state.had_view_focus && !self.focus_still_free(state.focus_region.upgrade().as_ref()) {
            tracing::debug!(
                "refresh: focus moved elsewhere since the request; restore moves the cursor only"
            );
            state.had_view_focus = false;
        }
        tracing::debug!(focus_path = ?state.focus_path, ?focus_position, had_view_focus = state.had_view_focus,
            intent = state.intent, "refresh: restore");

        let listed = || {
            let selected = gtk4::Bitset::new_empty();
            for path in &state.selection {
                if let Some(i) = self.index_of_path(path) {
                    selected.add(i);
                }
            }
            selected
        };
        match state.marks_plan(self.imp().tab().marks_gen.get()) {
            imp::MarksPlan::Leave => tracing::debug!(target: "drake::selection",
                snapshot = state.marks_gen, now = self.imp().tab().marks_gen.get(), "sel/restore-marks-skipped"),
            imp::MarksPlan::All => {
                if sel.selection().size() != u64::from(n) {
                    sel.select_all();
                }
            }
            imp::MarksPlan::Exact => {
                sel.set_selection(&listed(), &gtk4::Bitset::new_range(0, n));
            }
            imp::MarksPlan::Add => {
                let selected = listed();
                if selected.size() > 0 {
                    sel.set_selection(&selected, &selected);
                }
            }
        }

        let anchor_gone = self
            .imp()
            .tab()
            .sel_anchor
            .borrow()
            .as_deref()
            .is_some_and(|p| self.index_of_path(p).is_none());
        if anchor_gone {
            self.set_anchor(None, "refresh: anchor vanished");
        }

        if !state.intent
            && state.focus_path.is_none()
            && self
                .focused_path()
                .is_some_and(|path| self.index_of_path(&path).is_some())
        {
            return;
        }
        if !state.intent && focus_position.is_some() {
            return;
        }

        if n == 0 {
            if state.had_view_focus {
                self.grab_active_view_focus();
            }
            return;
        }
        let filtered_out = state.focus_path.as_ref().filter(|p| {
            focus_position.is_none()
                && self
                    .imp()
                    .tab()
                    .dir_model
                    .imp()
                    .items
                    .borrow()
                    .iter()
                    .any(|e| e.path_is(p))
        });
        if let Some(p) = filtered_out {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            tracing::debug!(path = %p.display(), "refresh: focused file is hidden by the filter, no landing select");
            self.show_status_message(
                &strings::msg_now_hidden(
                    &name,
                    crate::window::keys::hint("view.hidden", "").as_deref(),
                ),
                tracing::Level::INFO,
            );
            if state.had_view_focus {
                self.grab_active_view_focus();
            }
            return;
        }
        let focus_idx = match focus_position {
            Some(i) => Some(i),
            None if state.focus_path.is_some() => {
                let found = [&state.landing_after, &state.landing_before]
                    .into_iter()
                    .find_map(|p| p.as_ref().and_then(|p| self.index_of_path(p)));
                match found {
                    Some(idx) => self.land_after_vanish(idx),
                    None => self.successor_after_vanish(state.focus_index),
                }
            }
            None => state.had_view_focus.then_some(0),
        };
        if let Some(idx) = focus_idx {
            if state.had_view_focus {
                self.focus_active_view(idx);
            } else {
                self.focus_row_at_index(idx);
            }
        }
    }

    fn focus_active_view(&self, idx: u32) {
        let Some(target) = self.path_at_index(idx) else {
            tracing::debug!(idx, "focus_active_view: no row there; view focus only");
            self.grab_active_view_focus();
            return;
        };
        let done = move |win: &Self, retry: bool| -> bool {
            if win.imp().closed.get() {
                return true;
            }
            if retry && !win.focus_still_free(None) {
                tracing::debug!(path = %target.display(), "focus_active_view: focus moved elsewhere; giving up");
                return true;
            }
            let Some(i) = win.index_of_path(&target) else {
                tracing::debug!(path = %target.display(), "focus_active_view: target left the list; giving up");
                return true;
            };
            win.grab_active_view_focus();
            win.focus_row_at_index(i);
            win.focus_is_in_file_view() && win.focused_path().as_deref() == Some(target.as_path())
        };
        if done(self, false) {
            return;
        }
        let win = self.downgrade();
        let attempts = std::rc::Rc::new(std::cell::Cell::new(0u32));
        glib::idle_add_local(move || {
            let Some(win) = win.upgrade() else {
                return glib::ControlFlow::Break;
            };
            attempts.set(attempts.get() + 1);
            if done(&win, true) || attempts.get() >= 10 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    pub(super) fn focus_region_weak(&self) -> glib::WeakRef<gtk4::Widget> {
        let weak = glib::WeakRef::new();
        weak.set(crate::window::focus::owning_region(self).as_ref());
        weak
    }

    pub(super) fn focus_still_free(&self, region_then: Option<&gtk4::Widget>) -> bool {
        let Some(focused) = gtk4::prelude::GtkWindowExt::focus(self) else {
            return true;
        };
        if self.focus_is_in_file_view()
            || !focused.is_mapped()
            || self.imp().tab().focus_by_fallout.get()
        {
            return true;
        }
        let now = crate::window::focus::owning_region(self);
        now.is_some() && now.as_ref() == region_then
    }

    pub(crate) fn grab_active_view_focus(&self) -> bool {
        match self.imp().tab().current_view.get() {
            ViewKind::Detail => self
                .imp()
                .tab()
                .detail_view
                .borrow()
                .as_ref()
                .is_some_and(|dv| dv.widget().grab_focus()),
            ViewKind::Thumb => self
                .imp()
                .tab()
                .thumbnail_view
                .borrow()
                .as_ref()
                .is_some_and(|tv| tv.widget().grab_focus()),
        }
    }

    fn cycle_regions(&self) -> Vec<std::rc::Rc<crate::window::focus::RegionNode>> {
        self.imp().regions.borrow().clone()
    }

    fn build_region_ring(&self) {
        const ORDER: [&str; 4] = ["file-view", "preview", "header", "sidebar"];
        let mut ordered = Vec::with_capacity(ORDER.len());
        {
            let regions = self.imp().regions.borrow();
            for name in ORDER {
                if let Some(node) = regions.iter().find(|r| r.name() == name) {
                    ordered.push(node.clone());
                } else {
                    tracing::warn!(region = name, "build_region_ring: region missing");
                }
            }
        }
        for pair in ordered.windows(2) {
            crate::window::focus::RegionNode::link(&pair[0], &pair[1]);
        }
        if ordered.len() > 1 {
            crate::window::focus::RegionNode::link(&ordered[ordered.len() - 1], &ordered[0]);
        }
        *self.imp().regions.borrow_mut() = ordered;
    }

    pub fn trash_selected(&self) {
        let paths = self.operation_targets();
        self.announce_marked(paths.len(), strings::msg_trash_marked);
        self.trash_paths(paths);
    }

    fn targets_are_marks(&self) -> Option<bool> {
        if self.imp().menu_targets.borrow().is_some() {
            return None;
        }
        let marks = self.selected_paths();
        if marks.is_empty() {
            return None;
        }
        Some(self.cursor_file().is_some_and(|c| !marks.contains(&c)))
    }

    fn announce_marked(&self, n: usize, message: fn(usize) -> String) {
        if self
            .targets_are_marks()
            .is_some_and(|outside| n > 1 || outside)
        {
            self.show_status_message(&message(n), tracing::Level::INFO);
        }
    }

    pub(crate) fn trash_paths(&self, paths: Vec<PathBuf>) -> bool {
        self.start_trash(paths.into_iter().map(|p| (p, None)).collect())
    }

    pub fn cut_selected(&self) {
        if self.focused_is_text_editable() {
            return;
        }
        let paths = self.operation_targets();
        if paths.is_empty() {
            return;
        }
        self.announce_marked(paths.len(), strings::msg_cut_marked);
        tracing::debug!(
            window_id = self.window_id(),
            "cut_selected: {} path(s): {:?}",
            paths.len(),
            paths
        );
        self.dispatch(Command::ClipCut {
            window_id: self.window_id(),
            paths,
        });
    }

    pub fn copy_selected(&self) {
        if self.focused_is_text_editable() {
            return;
        }
        let paths = self.operation_targets();
        if paths.is_empty() {
            return;
        }
        self.announce_marked(paths.len(), strings::msg_copy_marked);
        tracing::debug!(
            window_id = self.window_id(),
            "copy_selected: {} path(s): {:?}",
            paths.len(),
            paths
        );
        self.dispatch(Command::ClipCopy {
            window_id: self.window_id(),
            paths,
        });
    }

    fn write_system_clipboard(&self, kind: crate::core::ClipKind, paths: Vec<std::path::PathBuf>) {
        use crate::transfer_data::TransferData;
        tracing::debug!(
            window_id = self.window_id(),
            "write_system_clipboard: kind={kind:?} paths={paths:?}"
        );
        let data = TransferData::Files { kind, paths };
        crate::TOKIO.spawn(async move {
            match tokio::task::spawn_blocking(move || crate::clipboard_sys::write(&data)).await {
                Ok(Ok(())) => tracing::debug!("write_system_clipboard: background write OK"),
                Ok(Err(msg)) => tracing::warn!("clipboard write: {msg}"),
                Err(e) => tracing::warn!("clipboard write task panicked: {e}"),
            }
        });
    }

    fn clear_system_clipboard() {
        crate::TOKIO.spawn(async {
            tokio::task::spawn_blocking(crate::clipboard_sys::clear)
                .await
                .ok();
        });
    }

    pub fn paste_into_cwd(&self) {
        if self.focused_is_text_editable() {
            return;
        }
        self.paste_into(self.imp().tab().dir_model.current_path());
    }

    pub fn paste_into(&self, destination: PathBuf) {
        tracing::debug!(
            window_id = self.window_id(),
            "paste_into: destination={destination:?} — reading system clipboard"
        );
        let (tx, rx) =
            async_channel::bounded::<Result<Option<crate::transfer_data::TransferData>, String>>(1);
        crate::TOKIO.spawn(async move {
            let result = tokio::task::spawn_blocking(crate::clipboard_sys::read_best)
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            tx.send(result).await.ok();
        });
        let win = self.downgrade();
        let wid = self.window_id();
        glib::spawn_future_local(async move {
            let received = rx.recv().await;
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            match received {
                Ok(Ok(Some(transfer))) => {
                    tracing::debug!(window_id = wid, "paste_into: received {transfer:?}");
                    win.apply_transfer(transfer, destination);
                }
                Ok(Ok(None)) => {
                    tracing::debug!(
                        window_id = wid,
                        "paste_into: system clipboard returned nothing usable"
                    );
                    win.show_status_message(strings::MSG_CLIPBOARD_EMPTY, tracing::Level::WARN);
                }
                Ok(Err(msg)) => {
                    tracing::debug!(window_id = wid, "paste_into: system clipboard error");
                    win.show_status_message(
                        &strings::msg_clipboard_note(&msg),
                        tracing::Level::WARN,
                    );
                }
                Err(_) => {}
            }
        });
    }

    fn apply_transfer(
        &self,
        data: crate::transfer_data::TransferData,
        destination: std::path::PathBuf,
    ) {
        use crate::core::ClipKind;
        use crate::transfer_data::TransferData;
        tracing::debug!(
            window_id = self.window_id(),
            "apply_transfer: {data:?} → dest={destination:?}"
        );
        match data {
            TransferData::Files {
                kind: ClipKind::Copy,
                paths,
            } => {
                let sources = filter_transfer_sources(paths, &destination, false);
                if sources.is_empty() {
                    return;
                }
                tracing::debug!(
                    window_id = self.window_id(),
                    "apply_transfer: Copy {} file(s) to {destination:?}: {sources:?}",
                    sources.len()
                );
                self.copy_or_move_with_conflicts(
                    sources,
                    destination,
                    false,
                    TransferOrigin::Plain,
                );
            }
            TransferData::Files {
                kind: ClipKind::Cut,
                paths,
            } => {
                let sources = filter_transfer_sources(paths, &destination, true);
                if sources.is_empty() {
                    return;
                }
                tracing::debug!(
                    window_id = self.window_id(),
                    "apply_transfer: Move {} file(s) to {destination:?}: {sources:?}",
                    sources.len()
                );
                self.copy_or_move_with_conflicts(
                    sources,
                    destination,
                    true,
                    TransferOrigin::CutPaste,
                );
            }
            TransferData::Bytes { mime, data } if mime.starts_with("image/") => {
                tracing::debug!(
                    window_id = self.window_id(),
                    "apply_transfer: image paste mime={mime} {} bytes",
                    data.len()
                );
                self.show_image_paste_dialog(&mime, data, destination);
            }
            TransferData::Bytes { mime, .. } => {
                tracing::debug!(
                    window_id = self.window_id(),
                    "apply_transfer: unhandled mime={mime}"
                );
                self.show_status_message(
                    &strings::msg_cant_paste_clipboard_content(&mime),
                    tracing::Level::WARN,
                );
            }
        }
    }

    pub fn confirm_and_delete_selected(&self) {
        let paths = self.operation_targets();
        if paths.is_empty() {
            return;
        }

        let n = paths.len();
        let marked = self
            .targets_are_marks()
            .is_some_and(|outside| n > 1 || outside);
        if n == 1 {
            if let Some(i) = self.index_of_path(&paths[0]) {
                self.reveal_row(i);
            }
        }
        let message = if marked {
            strings::msg_perm_delete_marked(n)
        } else if n == 1 {
            strings::MSG_PERM_DELETE_ONE.to_string()
        } else {
            strings::msg_perm_delete_many(n)
        };
        self.confirm_permanent_delete(&paths, message, strings::MSG_PERM_DELETE_DETAIL_HEAD);
    }

    fn confirm_permanent_delete(&self, paths: &[PathBuf], message: String, explain: &str) {
        let win = self.downgrade();
        let targets = paths.to_vec();
        self.confirm_permanent_delete_then(paths, message, explain, move || {
            let Some(win) = win.upgrade() else { return };
            win.dispatch(Command::Delete {
                paths: targets.clone(),
            });
            win.imp().last_was_perm_delete.set(true);
        });
    }

    pub(super) fn confirm_permanent_delete_then(
        &self,
        paths: &[PathBuf],
        message: String,
        explain: &str,
        on_confirm: impl Fn() + 'static,
    ) {
        use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
        let had_view_focus = self.focus_is_in_file_view();
        let lines: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        let win = self.downgrade();
        let once = std::rc::Rc::new(std::cell::Cell::new(false));
        tracing::debug!(n = paths.len(), "delete: permanent-delete prompt");
        Surface::centred(message)
            .body(Body::Stack(Stack::new().prose(explain).paths(lines, None)))
            .action_close(Role::Cancel, strings::LBL_CANCEL)
            .action(Role::Destructive, strings::LBL_DELETE, move || {
                let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                if once.replace(true) {
                    return;
                }
                win.imp().tab().delete_focus_intent.set(had_view_focus);
                on_confirm();
            })
            .present(self);
    }

    fn confirm_close_with_jobs(&self) {
        use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
        if self.imp().close_prompt_open.replace(true) {
            return;
        }
        let core = self.core();
        let (n, stuck) = {
            let c = core.borrow();
            (
                c.jobs.len(),
                c.jobs.iter().filter(|h| h.progress.is_cancelled()).count(),
            )
        };
        tracing::debug!(n, stuck, "close: running-jobs prompt");
        let detail = if stuck > 0 {
            strings::msg_close_jobs_stuck(stuck)
        } else {
            strings::MSG_CLOSE_JOBS_DETAIL.to_string()
        };
        let stay = self.downgrade();
        let close = self.downgrade();
        Surface::centred(strings::msg_close_jobs_running(n))
            .body(Body::Stack(Stack::new().prose(detail)))
            .action(Role::Cancel, strings::LBL_CANCEL, move || {
                if let Some(win) = stay.upgrade() {
                    win.imp().close_prompt_open.set(false);
                }
            })
            .default()
            .action(
                Role::Destructive,
                strings::LBL_CLOSE_CANCEL_JOBS,
                move || {
                    let Some(win) = close.upgrade().filter(|w| !w.imp().closed.get()) else {
                        return;
                    };
                    win.close_cancelling_jobs();
                },
            )
            .present(self);
    }

    pub(crate) fn close_cancelling_jobs(&self) {
        if self.imp().closed.get() {
            return;
        }
        let jobs = self.core().borrow().jobs.len();
        tracing::info!(
            window_id = self.window_id(),
            jobs,
            "window: close, cancelling jobs"
        );
        self.imp().close_prompt_open.set(false);
        self.core().borrow().jobs.cancel_all();
        let app = self
            .application()
            .and_then(|a| a.downcast::<crate::app::DrakeApp>().ok());
        self.imp().force_close.set(true);
        self.close();
        if let Some(app) = app {
            app.hold_for_jobs();
        }
    }

    pub fn new_folder(&self) {
        self.new_folder_in(self.imp().tab().dir_model.current_path());
    }

    pub fn new_folder_in(&self, dir: PathBuf) {
        let path = dir.join("new-folder");
        if let CommandResult::JobStarted { id } = self.dispatch(Command::CreateUnique {
            dir,
            stem: "new-folder".into(),
            kind: crate::core::UniqueCreateKind::Folder,
        }) {
            self.imp()
                .new_item_jobs
                .borrow_mut()
                .insert(id, (path, NewItemFollowUp::Rename(views::SelectMode::All)));
        }
    }

    pub fn new_file(&self) {
        self.new_file_in(self.imp().tab().dir_model.current_path());
    }

    pub fn new_file_in(&self, dir: PathBuf) {
        let path = dir.join("new-file.txt");
        if let CommandResult::JobStarted { id } = self.dispatch(Command::CreateUnique {
            dir,
            stem: "new-file.txt".into(),
            kind: crate::core::UniqueCreateKind::File,
        }) {
            self.imp()
                .new_item_jobs
                .borrow_mut()
                .insert(id, (path, NewItemFollowUp::Rename(views::SelectMode::Stem)));
        }
    }

    fn show_image_paste_dialog(&self, mime: &str, data: Vec<u8>, destination: PathBuf) {
        use crate::window::popup::{
            actions::Role,
            stack::{FieldRef, Stack},
            Body, Surface,
        };
        let ext = mime_to_ext(mime);
        let name = FieldRef::new();
        let hint = strings::lbl_image_paste_hint(mime, data.len());
        tracing::debug!(%mime, bytes = data.len(), dest = %destination.display(), "paste-image: naming form");
        let win = self.downgrade();
        let field = name.clone();
        Surface::centred(strings::TTL_PASTE_IMAGE)
            .body(Body::Stack(Stack::new().prose(hint).field_ref(
                strings::LBL_FIELD_NAME,
                strings::LBL_DEFAULT_PASTED_IMAGE_STEM,
                Some(strings::LBL_FILE_NAME_NO_EXT.to_string()),
                Some(ext.to_string()),
                &name,
            )))
            .action_close(Role::Cancel, strings::LBL_CANCEL)
            .action_check(Role::Primary, strings::LBL_SAVE, move || {
                let Some(win) = win.upgrade() else {
                    return true;
                };
                let stem = field.text().trim().to_string();
                if stem.is_empty() {
                    win.show_status_message(strings::MSG_ENTER_FILE_NAME, tracing::Level::WARN);
                    return false;
                }
                if stem.contains('/') {
                    win.show_status_message(strings::MSG_FILE_NAME_NO_SLASH, tracing::Level::WARN);
                    return false;
                }
                tracing::debug!(name = %format!("{stem}{ext}"), "paste-image: save");
                let result = win.dispatch(Command::CreateUnique {
                    dir: destination.clone(),
                    stem: format!("{stem}{ext}"),
                    kind: crate::core::UniqueCreateKind::Bytes {
                        bytes: data.clone(),
                    },
                });
                if let CommandResult::Error { message } = result {
                    win.show_status_message(&message, tracing::Level::ERROR);
                }
                true
            })
            .present(self);
    }

    pub fn copy_contents_of_selected(&self) {
        let Some(entry) = self.first_target_entry() else {
            self.show_status_message(strings::MSG_NOTHING_SELECTED, tracing::Level::WARN);
            return;
        };
        if entry.is_dir() {
            self.show_status_message(strings::MSG_CANT_COPY_DIR_CONTENTS, tracing::Level::WARN);
            return;
        }
        let path = entry.path();
        let mime = entry.mime_type();
        let (tx, rx) = async_channel::bounded::<Result<(), std::io::Error>>(1);
        {
            let path = path.clone();
            self.submit_effect(
                crate::core::effect::Priority::Interactive,
                crate::core::effect::EffectKind::Preview,
                None,
                strings::msg_loading_path(&path),
                async move {
                    let read = tokio::task::spawn_blocking(move || {
                        crate::clipboard_sys::read_contents(&path)
                    })
                    .await;
                    match read {
                        Ok(Ok(bytes)) => {
                            let n = bytes.len();
                            let data =
                                crate::transfer_data::TransferData::Bytes { mime, data: bytes };
                            match tokio::task::spawn_blocking(move || {
                                crate::clipboard_sys::write(&data)
                            })
                            .await
                            {
                                Ok(Ok(())) => {
                                    tracing::debug!(bytes = n, "copy-contents: clipboard written");
                                }
                                Ok(Err(msg)) => tracing::warn!("copy contents: {msg}"),
                                Err(e) => tracing::warn!("copy contents task panicked: {e}"),
                            }
                            let _ = tx.send(Ok(())).await;
                        }
                        Ok(Err(e)) => {
                            tracing::debug!(?e, "copy-contents: read failed");
                            let _ = tx.send(Err(e)).await;
                        }
                        Err(e) => tracing::warn!("copy contents read task panicked: {e}"),
                    }
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
        }
        tracing::debug!(?path, "copy-contents: read submitted (off-loop)");
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(res) = rx.recv().await else { return };
            let Some(win) = win.upgrade() else { return };
            if let Err(e) = res {
                win.show_status_message(&strings::msg_cant_read_file(e), tracing::Level::ERROR);
            }
        });
    }

    pub fn start_rename_selected(&self) {
        let row = self
            .imp()
            .menu_row
            .borrow()
            .clone()
            .or_else(|| self.cursor_file());
        let path = if let Some(path) = row {
            path
        } else {
            let targets = self.operation_targets();
            match targets.as_slice() {
                [one] => one.clone(),
                _ => return,
            }
        };

        self.rename_when_shown(
            path,
            views::SelectMode::Stem,
            |win, p| {
                if let Some(i) = win.index_of_path(p) {
                    win.focus_row_at_index(i);
                }
            },
            None,
        );
    }

    fn rename_when_shown(
        &self,
        path: PathBuf,
        mode: views::SelectMode,
        place: fn(&Self, &std::path::Path),
        late: Option<glib::WeakRef<gtk4::Widget>>,
    ) {
        let taken = move |win: &Self| -> bool {
            let Some(region) = late.as_ref() else {
                return false;
            };
            let typing = win.focused_is_text_editable() && !win.focus_in_dismissed_path_bar();
            let popup = win.popup_open() || win.focus_in_popover();
            let taken = typing || popup || !win.focus_still_free(region.upgrade().as_ref());
            if taken {
                tracing::debug!(typing, popup,
                    "rename: focus was taken elsewhere; the cursor moves to the new item, no editor");
            }
            taken
        };
        place(self, &path);
        if taken(self) {
            return;
        }
        if self.row_bounds_in_view(&path).is_some() && self.begin_rename_at(&path, mode) {
            return;
        }
        let win = self.downgrade();
        let attempts = std::rc::Rc::new(std::cell::Cell::new(0u32));
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let Some(win) = win.upgrade() else {
                return glib::ControlFlow::Break;
            };
            attempts.set(attempts.get() + 1);
            if taken(&win) {
                return glib::ControlFlow::Break;
            }
            if win.row_bounds_in_view(&path).is_some() && win.begin_rename_at(&path, mode) {
                return glib::ControlFlow::Break;
            }
            if attempts.get() >= 30 {
                tracing::warn!(
                    window_id = win.window_id(),
                    "rename: row for {} never came into view",
                    path.display()
                );
                return glib::ControlFlow::Break;
            }
            place(&win, &path);
            glib::ControlFlow::Continue
        });
    }

    pub(super) fn row_bounds_in_view(
        &self,
        path: &std::path::Path,
    ) -> Option<gtk4::graphene::Rect> {
        let scroll = self.imp().tab().file_scroll.borrow().clone()?;
        let widget: Option<gtk4::Widget> = match self.imp().tab().current_view.get() {
            ViewKind::Detail => self
                .imp()
                .tab()
                .detail_view
                .borrow()
                .as_ref()
                .and_then(|dv| dv.row_widget(path)),
            ViewKind::Thumb => scroll
                .child()
                .and_then(|root| find_name_cell(&root, path))
                .map(glib::object::Cast::upcast),
        };
        widget
            .filter(gtk4::prelude::WidgetExt::is_mapped)
            .and_then(|w| w.compute_bounds(&scroll))
            .filter(|b| b.y() >= 0.0 && b.y() + b.height() <= px_f32(scroll.height()))
    }

    fn begin_rename_at(&self, path: &std::path::Path, mode: views::SelectMode) -> bool {
        let started = if self.imp().tab().current_view.get() == ViewKind::Detail {
            self.imp()
                .tab()
                .detail_view
                .borrow()
                .as_ref()
                .is_some_and(|dv| dv.begin_rename(path, mode))
        } else {
            let tab = self.imp().tab();
            let scroll_ref = tab.file_scroll.borrow();
            scroll_ref
                .as_ref()
                .and_then(gtk4::ScrolledWindow::child)
                .and_then(|root| find_name_cell(&root, path))
                .map(|cell| cell.begin_rename(mode))
                .is_some()
        };
        if started {
            self.refresh_outside_commit_watcher();
        }
        started
    }

    pub fn undo(&self) {
        if self.imp().last_was_perm_delete.replace(false) {
            self.show_status_message(strings::MSG_CANT_UNDO_PERM_DELETE, tracing::Level::WARN);
            return;
        }
        self.dispatch(Command::Undo {
            window_id: self.window_id(),
        });
    }

    pub fn redo(&self) {
        self.dispatch(Command::Redo {
            window_id: self.window_id(),
        });
    }

    pub fn launch_file(&self, path: PathBuf) {
        thread_local! {
            static LAUNCHING: std::cell::RefCell<std::collections::HashSet<PathBuf>> =
                std::cell::RefCell::new(std::collections::HashSet::new());
        }
        let fresh = LAUNCHING.with(|s| s.borrow_mut().insert(path.clone()));
        if !fresh {
            return;
        }

        let (tx, rx) = async_channel::bounded::<crate::core::path::Probe>(1);
        let candidate = crate::core::path::absolutize(&path);
        {
            let candidate = candidate.clone();
            let tx = tx.clone();
            self.submit_effect(
                crate::core::effect::Priority::Nav,
                crate::core::effect::EffectKind::Navigating,
                Some(crate::model::stat_helper::probe_deadline()),
                strings::msg_loading_path(&candidate),
                async move {
                    let probe = crate::model::stat_helper::probe_via_helper(&candidate).await;
                    let _ = tx.send(probe).await;
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
        }

        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let res = rx.recv().await;
            LAUNCHING.with(|s| {
                s.borrow_mut().remove(&path);
            });
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            use crate::core::path::Probe;
            match res {
                Ok(Probe::DirOk | Probe::DirNoPerm) => win.navigate(path),
                Ok(Probe::File | Probe::Special) => {
                    let opener = path.clone();
                    let launched = crate::TOKIO
                        .spawn_blocking(move || {
                            spawn_reaped(std::process::Command::new("xdg-open").arg(&opener))
                        })
                        .await
                        .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                    if let Err(e) = launched {
                        win.show_status_message(
                            &strings::msg_launch_failed(&path, &e.to_string()),
                            tracing::Level::WARN,
                        );
                    }
                }
                Ok(failed) => {
                    let reason = match failed {
                        Probe::NotFound => strings::LBL_LAUNCH_NOT_FOUND,
                        Probe::NoPerm => strings::LBL_LAUNCH_NOT_READABLE,
                        Probe::Timeout => strings::LBL_LAUNCH_TIMED_OUT,
                        Probe::HelperGone => strings::LBL_LAUNCH_HELPER_FAILED,
                        _ => strings::LBL_LAUNCH_OTHER,
                    };
                    win.show_status_message(
                        &strings::msg_launch_failed(&path, reason),
                        tracing::Level::WARN,
                    );
                }
                Err(_) => {}
            }
        });
    }

    fn update_status(&self, total: u32, selected: u32) {
        if self.has_active_status_message() {
            return;
        }
        let selected = self.recursive_marks_len().map_or(selected, |n| {
            u32::try_from(n).unwrap_or(u32::MAX).max(selected)
        });
        if let Some(bar) = self.imp().status_bar.borrow().as_ref() {
            let model = &self.imp().tab().dir_model;
            let folder = if let Some(text) = self.recursive_status_text() {
                text
            } else if selected == 0 && model.is_flat() {
                let folders = model.flat_dirs();
                let files = total.checked_sub(folders).unwrap_or_else(|| {
                    tracing::error!(total, folders, "flat view: more folders counted than rows");
                    total
                });
                match model.flat_end() {
                    None => strings::msg_flat_scanning(total),
                    Some(crate::model::dir_model::FlatEnd::Complete) => {
                        strings::msg_flat_total(files, folders)
                    }
                    Some(_) => strings::msg_flat_total_incomplete(files, folders),
                }
            } else {
                let hidden = if self.imp().tab().show_hidden.get() {
                    0
                } else {
                    self.imp().tab().dot_entries.get().min(total)
                };
                let visible = total - hidden;
                if selected == 0 {
                    let status = &crate::config::get().status;
                    strings::msg_items_total(
                        total,
                        visible,
                        hidden,
                        &status.visible_symbol,
                        &status.hidden_symbol,
                    )
                } else {
                    let outside = self.cursor_file().filter(|c| {
                        let tab = self.imp().tab();
                        let sel = tab.selection.borrow();
                        !self
                            .index_of_path(c)
                            .zip(sel.as_ref())
                            .is_some_and(|(i, s)| s.is_selected(i))
                    });
                    let name = outside
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned());
                    strings::msg_marked(selected, name.as_deref())
                }
            };
            let cursor = (selected == 0)
                .then(|| self.cursor_file())
                .flatten()
                .and_then(|p| self.entry_of(&p));
            let text = match cursor {
                Some(e) => {
                    let size = (!e.is_dir() && e.meta_loaded())
                        .then(|| crate::model::file_entry::format_size(e.size()));
                    strings::msg_cursor_status(&e.name(), size.as_deref(), &folder)
                }
                None => folder,
            };
            bar.set_text(&text);
            bar.remove_css_class("status-warn");
            bar.remove_css_class("status-error");
        }
    }

    fn has_active_status_message(&self) -> bool {
        self.imp().status_active.get()
    }

    /// Shows `text` in the status bar and writes it to the log at `level`.
    pub fn show_status_message(&self, text: &str, level: tracing::Level) {
        self.show_status(text, level, None, Logged::No);
    }

    /// Shows `text` in the status bar without writing it to the log, for a
    /// message whose content the caller has already logged.
    pub(crate) fn show_logged_status_message(&self, text: &str, level: tracing::Level) {
        self.show_status(text, level, None, Logged::Yes);
    }

    pub(crate) fn show_status_action(
        &self,
        text: &str,
        level: tracing::Level,
        label: &str,
        action: impl Fn() + 'static,
    ) {
        self.show_status(text, level, Some((label, Box::new(action))), Logged::No);
    }

    fn show_status(
        &self,
        text: &str,
        level: tracing::Level,
        action: Option<StatusAction<'_>>,
        logged: Logged,
    ) {
        let Some(bar) = self.imp().status_bar.borrow().clone() else {
            return;
        };
        if logged == Logged::No {
            drake_core::log::log_shown_status(self.window_id(), text, level);
        }
        let gen = self.imp().status_msg_gen.get().wrapping_add(1);
        self.imp().status_msg_gen.set(gen);
        self.imp().status_active.set(true);
        self.imp().status_expired.set(false);
        if let Some(button) = self.imp().status_action.borrow().as_ref() {
            if let Some(id) = self.imp().status_action_handler.borrow_mut().take() {
                button.disconnect(id);
            }
            match action {
                Some((label, run)) => {
                    button.set_label(label);
                    let win = self.downgrade();
                    let id = button.connect_clicked(move |_| {
                        run();
                        if let Some(win) = win.upgrade() {
                            let gen = win.imp().status_msg_gen.get();
                            win.clear_status_message(gen);
                        }
                    });
                    *self.imp().status_action_handler.borrow_mut() = Some(id);
                    button.set_visible(true);
                }
                None => button.set_visible(false),
            }
        }

        bar.set_text(text);
        bar.set_tooltip_text(Some(text));
        bar.remove_css_class("status-warn");
        bar.remove_css_class("status-error");
        match level {
            tracing::Level::ERROR => bar.add_css_class("status-error"),
            tracing::Level::WARN => bar.add_css_class("status-warn"),
            _ => {}
        }

        let win = self.downgrade();
        let shown_for = std::time::Duration::from_secs(crate::config::get().status.message_secs);
        glib::timeout_add_local_once(shown_for, move || {
            let Some(win) = win.upgrade() else { return };
            if win.imp().status_msg_gen.get() != gen {
                return;
            }
            if win.imp().status_hovered.get() {
                win.imp().status_expired.set(true);
                return;
            }
            win.clear_status_message(gen);
        });
    }

    fn clear_status_message(&self, gen: u64) {
        if self.imp().status_msg_gen.get() != gen {
            return;
        }
        self.imp().status_active.set(false);
        self.imp().status_expired.set(false);
        if let Some(bar) = self.imp().status_bar.borrow().as_ref() {
            bar.remove_css_class("status-warn");
            bar.remove_css_class("status-error");
            bar.set_text("");
            bar.set_tooltip_text(None);
        }
        if let Some(button) = self.imp().status_action.borrow().as_ref() {
            button.set_visible(false);
        }
        self.refresh_status();
    }

    fn set_status_hovered(&self, hovered: bool) {
        self.imp().status_hovered.set(hovered);
        if !hovered && self.imp().status_expired.get() {
            tracing::debug!("status: message expired under the pointer, cleared on leave");
            self.clear_status_message(self.imp().status_msg_gen.get());
        }
    }

    fn subscribe_status_router(&self) {
        let (rx, registration) = crate::log::router().register(self.window_id());
        let win_weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(win) = win_weak.upgrade() else { break };
                win.show_logged_status_message(&msg.text, msg.level);
            }
        });
        self.imp().status_registration.set(Some(registration));
    }

    #[cfg(feature = "test-hooks")]
    fn record_components(&self) {
        use crate::window::lifecycle::component;
        let imp = self.imp();
        if let Some(s) = imp.shelf.borrow().as_ref() {
            component("shelf", s.widget());
        }
        if let Some(p) = imp.preview_panel.borrow().as_ref() {
            component("preview-panel", &p.widget());
        }
        if let Some(s) = imp.sidebar.borrow().as_ref() {
            component("sidebar", s.widget());
        }
        if let Some(p) = imp.path_bar.borrow().as_ref() {
            component("path-bar", p);
        }
        if let Some(d) = imp.tab().detail_view.borrow().as_ref() {
            component("detail-view", &d.widget());
        }
        if let Some(t) = imp.tab().thumbnail_view.borrow().as_ref() {
            component("thumbnail-view", t.widget());
        }
    }

    pub(crate) fn teardown(&self) {
        let imp = self.imp();
        if imp.closed.replace(true) {
            return;
        }
        tracing::debug!(window_id = self.window_id(), "window: teardown");
        self.key_interrupt(crate::core::binding::Interrupt::WindowDestroyed);
        let tabs = imp.panes.borrow().all_tabs();
        for tab in &tabs {
            tab.retire();
        }
        #[cfg(feature = "git")]
        for effect in [
            &imp.git_dir_effect,
            &imp.git_label_effect,
            &imp.git_symbols_effect,
        ] {
            crate::SCHEDULER.cancel(effect.replace(crate::core::effect::EffectId(0)));
        }
        if let Some(panel) = imp.preview_panel.borrow().as_ref() {
            panel.clear_content();
        }
        for debounce in [&imp.preview_refresh_debounce, &imp.shelf_height_debounce] {
            if let Some(id) = debounce.borrow_mut().take() {
                id.remove();
            }
        }
        for monitor in [&imp.preview_monitor, &imp.shelf_monitor] {
            if let Some(m) = monitor.borrow_mut().take() {
                m.cancel();
            }
        }
        unregister_window(self);
        crate::model::stat_entry::forget_window(self.window_id());
        self.clear_effect_rows();
        if let Some(core) = imp.core.borrow().as_ref() {
            park_core_if_busy(core);
        }
        if let Some(registration) = imp.status_registration.take() {
            crate::log::router().unregister(registration);
        }
        if let Some(control) = imp.socket_control.borrow_mut().take() {
            control
                .closed
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = control.shutdown.send(true);
        }
        if let Some(sock) = imp.daemon_sock.borrow_mut().take() {
            // The socket goes first: a command draked routes meanwhile finds
            // no window instead of a closed one.
            track_cleanup(
                &SOCKET_CLEANUPS,
                crate::TOKIO.spawn(async move {
                    let _ = tokio::fs::remove_file(&sock).await;
                    crate::core::ipc::send_cmd(&crate::core::ipc::WireCmd::UnregisterWindow {
                        sock,
                    })
                    .await;
                }),
            );
        }
    }

    fn save_sort_memory(&self) {
        let path = self.imp().tab().dir_model.current_path();
        if path == PathBuf::new() {
            return;
        }
        if self.imp().tab().flat_view.get() {
            return;
        }
        let (col, dir) = match self
            .imp()
            .tab()
            .detail_view
            .borrow()
            .as_ref()
            .and_then(views::detail::DetailView::primary_sort)
        {
            Some((key, order)) => {
                let dir = if order == gtk4::SortType::Descending {
                    "desc"
                } else {
                    "asc"
                };
                (key, dir.to_string())
            }
            None => ("name".to_string(), "asc".to_string()),
        };
        tracing::debug!(?path, %col, %dir, "folder-memory: save submitted (off-loop)");
        self.submit_effect(
            crate::core::effect::Priority::Background,
            crate::core::effect::EffectKind::Listing,
            None,
            strings::msg_loading_path(&path),
            async move {
                let _ = tokio::task::spawn_blocking(move || {
                    crate::db::folder_memory_save_owned(&path, &col, &dir);
                })
                .await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
    }
}

type Cleanups = std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>;

/// The socket removals and unregistrations of torn-down windows. They run on
/// the tokio runtime, which the process exit does not wait for.
static SOCKET_CLEANUPS: Cleanups = std::sync::Mutex::new(Vec::new());

fn track_cleanup(cleanups: &Cleanups, task: tokio::task::JoinHandle<()>) {
    if let Ok(mut c) = cleanups.lock() {
        c.retain(|t| !t.is_finished());
        c.push(task);
    }
}

/// Waits, after the main loop has ended, for the window sockets' cleanups:
/// each is one bounded draked exchange (`daemon.ipc`) after a file removal.
pub fn finish_socket_cleanups() {
    finish_cleanups(
        &SOCKET_CLEANUPS,
        crate::tuning::daemon::IPC.saturating_add(std::time::Duration::from_secs(1)),
    );
}

fn finish_cleanups(cleanups: &Cleanups, deadline: std::time::Duration) {
    let pending = match cleanups.lock() {
        Ok(mut c) => std::mem::take(&mut *c),
        Err(_) => return,
    };
    if pending.is_empty() {
        return;
    }
    let all = async {
        for task in pending {
            let _ = task.await;
        }
    };
    if crate::TOKIO
        .block_on(async { tokio::time::timeout(deadline, all).await })
        .is_err()
    {
        tracing::warn!("window socket cleanup did not finish before the exit");
    }
}

pub(crate) struct WindowSocketControl {
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    shutdown: tokio::sync::watch::Sender<bool>,
}

async fn bind_and_register<F, Fut>(
    sock: PathBuf,
    pid: u32,
    local_id: u32,
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tx: async_channel::Sender<(Command, tokio::sync::oneshot::Sender<CommandResult>)>,
    shutdown: tokio::sync::watch::Receiver<bool>,
    daemon: F,
) where
    F: Fn(crate::core::ipc::WireCmd) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use std::sync::atomic::Ordering::SeqCst;
    if closed.load(SeqCst) {
        return;
    }
    let Some(listener) = bind_window_socket(&sock, local_id).await else {
        return;
    };
    if closed.load(SeqCst) {
        drop(listener);
        let _ = tokio::fs::remove_file(&sock).await;
        return;
    }
    crate::TOKIO.spawn(serve_window_socket(listener, tx, shutdown));
    daemon(crate::core::ipc::WireCmd::RegisterWindow {
        pid,
        local_id,
        sock: sock.clone(),
        open_token: crate::app::take_open_token(),
    })
    .await;
    if closed.load(SeqCst) {
        daemon(crate::core::ipc::WireCmd::UnregisterWindow { sock: sock.clone() }).await;
        let _ = tokio::fs::remove_file(&sock).await;
    }
}

/// Longest path `bind(2)` takes for a Unix socket: `sun_path` holds 108 bytes
/// with the terminating NUL.
const SOCKET_PATH_MAX: usize = 107;

/// The status message of a window that runs without its socket at `path`.
fn window_socket_message(path: &std::path::Path, error: &std::io::Error) -> String {
    let len = path.as_os_str().len();
    if len > SOCKET_PATH_MAX {
        strings::msg_window_socket_path_too_long(len, SOCKET_PATH_MAX)
    } else {
        strings::msg_window_socket_unbound(error)
    }
}

/// Binds window `window_id`'s socket at `path`. A failure is logged, and the
/// `window_id` field routes its status message to that window's status bar.
async fn bind_window_socket(
    path: &std::path::Path,
    window_id: u32,
) -> Option<tokio::net::UnixListener> {
    if let Some(dir) = path.parent().map(std::path::Path::to_path_buf) {
        if let Err(e) = crate::core::ipc::ensure_socket_dir(&dir).await {
            tracing::error!("window socket not bound: {e}");
            tracing::warn!(window_id, "{}", strings::msg_window_socket_unbound(&e));
            return None;
        }
        let _ = tokio::task::spawn_blocking(move || drake_core::window_sockets::sweep_orphan(&dir))
            .await;
    }
    let _ = tokio::fs::remove_file(path).await;
    match tokio::net::UnixListener::bind(path) {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::error!("window socket bind error: {e}");
            tracing::warn!(window_id, "{}", window_socket_message(path, &e));
            None
        }
    }
}

async fn serve_window_socket(
    listener: tokio::net::UnixListener,
    cmd_tx: async_channel::Sender<(Command, tokio::sync::oneshot::Sender<CommandResult>)>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    loop {
        let mut stop = shutdown.clone();
        let accepted = tokio::select! {
            biased;
            _ = stop.wait_for(|closed| *closed) => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _)) = accepted else { break };
        let tx = cmd_tx.clone();
        let mut stop = shutdown.clone();
        tokio::spawn(async move {
            let (read_half, mut write_half) = stream.into_split();
            let limit = crate::tuning::daemon::REQUEST_BYTES as u64;
            let mut reader = BufReader::new(read_half.take(limit));
            let mut line = String::new();
            let read = tokio::select! {
                biased;
                _ = stop.wait_for(|closed| *closed) => return,
                read = tokio::time::timeout(crate::tuning::daemon::REQUEST_READ, reader.read_line(&mut line)) => read,
            };
            let result = match read {
                Ok(Ok(_)) if !line.ends_with('\n') => {
                    CommandResult::error("request line too long or unfinished")
                }
                Ok(Ok(_)) => match serde_json::from_str::<Command>(line.trim()) {
                    Ok(cmd) => {
                        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                        if tx.send((cmd, reply_tx)).await.is_err() {
                            CommandResult::error("window event loop gone")
                        } else {
                            reply_rx
                                .await
                                .unwrap_or_else(|_| CommandResult::error("dispatch dropped"))
                        }
                    }
                    Err(e) => CommandResult::error(format!("parse error: {e}")),
                },
                Ok(Err(_)) | Err(_) => return,
            };
            let s = serde_json::to_string(&result).unwrap_or_default();
            let _ = write_half.write_all(format!("{s}\n").as_bytes()).await;
        });
    }
}

#[cfg(test)]
mod terminal_dir_tests {
    use super::terminal_dir_args;
    use std::path::Path;

    fn args(term: &str) -> Option<Vec<String>> {
        terminal_dir_args(term, Path::new("/x/sub dir")).map(|v| {
            v.into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        })
    }

    #[test]
    fn known_terminals_get_their_flag_with_the_folder_as_one_argument() {
        assert_eq!(
            args("alacritty").unwrap(),
            ["--working-directory", "/x/sub dir"]
        );
        assert_eq!(
            args("/usr/bin/foot").unwrap(),
            ["--working-directory", "/x/sub dir"]
        );
        assert_eq!(args("kitty").unwrap(), ["--directory", "/x/sub dir"]);
        assert_eq!(args("konsole").unwrap(), ["--workdir", "/x/sub dir"]);
        assert_eq!(args("wezterm").unwrap(), ["start", "--cwd", "/x/sub dir"]);
        assert_eq!(args("ghostty").unwrap(), ["--working-directory=/x/sub dir"]);
        assert_eq!(
            args("gnome-terminal").unwrap(),
            ["--working-directory=/x/sub dir"]
        );
    }

    #[test]
    fn unknown_terminals_get_no_flag() {
        assert_eq!(args("xterm"), None);
        assert_eq!(args("/tmp/fake-terminal"), None);
        assert_eq!(args(""), None);
    }
}

#[cfg(test)]
mod page_navigation_tests {
    use super::*;

    #[test]
    fn a_launched_program_is_reaped_when_it_exits() {
        let pid_file = std::env::temp_dir().join(format!("drake-reap-{}", std::process::id()));
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "echo $$ > \"$1\"", "sh"]).arg(&pid_file);
        spawn_reaped(&mut cmd).expect("spawn");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the program never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = std::fs::remove_file(&pid_file);
        let stat = std::path::PathBuf::from(format!("/proc/{pid}/stat"));
        while std::time::Instant::now() < deadline {
            if std::fs::read_to_string(&stat).is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!(
            "pid {pid} is still there: {:?}",
            std::fs::read_to_string(&stat)
        );
    }

    fn settle() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(80);
        while std::time::Instant::now() < until {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    #[ignore = "Wayland file-view navigation; run alone with --ignored --test-threads=1"]
    fn file_page_navigation() {
        gtk4::init().expect("GTK display");
        let source = gio::ListStore::new::<FileEntry>();
        for i in 0..200 {
            let entry = FileEntry::new(
                &PathBuf::from(format!("/fixture/file{i:03}.txt")),
                crate::core::effect::DType::File,
            );
            entry.set_meta(12, 1_700_000_000);
            entry.set_info("1 line");
            source.append(&entry);
        }
        let model = crate::model::sorted::SortedModel::new(&source);
        let selection = gtk4::MultiSelection::new(Some(model.clone()));
        let detail =
            views::DetailView::new(0, &model, selection.clone(), std::rc::Rc::new(|_, _| {}));
        let thumb = views::ThumbnailView::new(selection.clone(), std::rc::Rc::new(|_, _| {}));
        thumb.set_selection_model(None);
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_child(Some(&detail.widget()));
        let win: DrakeWindow = glib::Object::builder()
            .property("default-width", 900i32)
            .property("default-height", 600i32)
            .build();
        win.set_child(Some(&scroll));
        win.imp().tab().selection.replace(Some(selection.clone()));
        win.imp().tab().sort_model.replace(Some(model));
        win.imp().tab().detail_view.replace(Some(detail));
        win.imp().tab().thumbnail_view.replace(Some(thumb));
        win.imp().tab().file_scroll.replace(Some(scroll));
        win.present();
        settle();
        for kind in [
            ViewKind::Detail,
            ViewKind::Thumb,
            ViewKind::Detail,
            ViewKind::Thumb,
        ] {
            win.apply_view(kind);
            settle();
            if kind == ViewKind::Thumb {
                let tab = win.imp().tab();
                let view = tab.thumbnail_view.borrow();
                let view = view.as_ref().unwrap();
                assert!(
                    view.widget().max_columns() > 1,
                    "entering thumbnails must preserve the prepared viewport cap"
                );
                assert!(
                    view.columns() > 1,
                    "thumbnails must fill the viewport without a zoom gesture"
                );
            }
            selection.select_item(12, true);
            win.focus_active_view(12);
            settle();
            let cursor = || win.focused_path().and_then(|p| win.index_of_path(&p));
            let target = |key| win.motion_target(key).expect("a target");
            win.focus_row_at_index(target(gtk4::gdk::Key::End));
            settle();
            assert_eq!(cursor(), Some(199));
            assert_eq!(
                selection.selection().minimum(),
                12,
                "cursor moves leave the marks"
            );
            win.focus_row_at_index(target(gtk4::gdk::Key::Home));
            settle();
            assert_eq!(cursor(), Some(0));
            win.focus_row_at_index(target(gtk4::gdk::Key::Page_Down));
            settle();
            let page = cursor().unwrap_or(0);
            assert!(page > 1 && page < 199, "PageDown must move a viewport");
            win.focus_row_at_index(target(gtk4::gdk::Key::Page_Up));
            settle();
            assert_eq!(cursor(), Some(0));
            assert_eq!(selection.selection().size(), 1, "page keys leave the marks");
            win.move_and_select(target(gtk4::gdk::Key::Page_Down));
            settle();
            assert_eq!(selection.selection().size(), 1);
            assert_eq!(
                Some(selection.selection().minimum()),
                cursor(),
                "the selection follows the page"
            );
            let anchor = cursor().unwrap_or(0);
            win.extend_to(target(gtk4::gdk::Key::End));
            settle();
            assert_eq!(
                saturating_u32(selection.selection().size()),
                200 - anchor,
                "Shift+End ranges from the anchor"
            );
            win.extend_to(target(gtk4::gdk::Key::Home));
            settle();
            assert_eq!(
                saturating_u32(selection.selection().size()),
                anchor + 1,
                "the range pivots on the anchor"
            );

            selection.unselect_all();
            win.focus_active_view(10);
            settle();
            win.page_bulk_edge(gtk4::gdk::Key::End, true);
            settle();
            assert_eq!(
                selection.selection().size(),
                190,
                "Shift+End grows to last item"
            );
            win.page_bulk_edge(gtk4::gdk::Key::End, false);
            settle();
            assert_eq!(
                selection.selection().size(),
                1,
                "Ctrl+Shift+End shrinks to one item"
            );
            assert_eq!(selection.selection().minimum(), 199);
        }
        win.close();
    }
}

#[cfg(test)]
mod socket_tests {
    use super::{bind_and_register, serve_window_socket, Command, CommandResult};

    #[test]
    fn the_status_message_names_a_socket_path_over_the_limit() {
        let error = std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path must be shorter than SUN_LEN",
        );
        let at_limit = std::path::PathBuf::from(format!("/{}", "s".repeat(106)));
        let over = std::path::PathBuf::from(format!("/{}", "s".repeat(107)));
        assert_eq!(
            super::window_socket_message(&over, &error),
            crate::strings::msg_window_socket_path_too_long(108, 107)
        );
        assert_eq!(
            super::window_socket_message(&at_limit, &error),
            crate::strings::msg_window_socket_unbound(&error),
            "a path that fits failed for another reason"
        );
    }

    #[test]
    fn the_exit_waits_for_a_pending_socket_cleanup() {
        static CLEANUPS: super::Cleanups = std::sync::Mutex::new(Vec::new());
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        super::track_cleanup(
            &CLEANUPS,
            crate::TOKIO.spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                flag.store(true, SeqCst);
            }),
        );
        super::finish_cleanups(&CLEANUPS, Duration::from_secs(5));
        assert!(done.load(SeqCst), "the exit did not wait for the cleanup");
    }

    #[test]
    fn the_exit_wait_ends_at_its_deadline() {
        static CLEANUPS: super::Cleanups = std::sync::Mutex::new(Vec::new());
        super::track_cleanup(
            &CLEANUPS,
            crate::TOKIO.spawn(async { tokio::time::sleep(Duration::from_secs(30)).await }),
        );
        let started = std::time::Instant::now();
        super::finish_cleanups(&CLEANUPS, Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("drake-socket-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    type Tx = async_channel::Sender<(Command, tokio::sync::oneshot::Sender<CommandResult>)>;

    fn channel() -> (
        Tx,
        async_channel::Receiver<(Command, tokio::sync::oneshot::Sender<CommandResult>)>,
    ) {
        async_channel::bounded(4)
    }

    #[test]
    fn a_shutdown_sent_before_serving_stops_it_at_once() {
        let dir = scratch("early");
        let (tx, _rx) = channel();
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let _ = stop.send(true);
        let ended = crate::TOKIO.block_on(async {
            let listener = tokio::net::UnixListener::bind(dir.join("w.sock")).expect("bind");
            tokio::time::timeout(
                Duration::from_secs(2),
                serve_window_socket(listener, tx, shutdown),
            )
            .await
        });
        assert!(
            ended.is_ok(),
            "serve kept running after an earlier shutdown"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_endless_request_line_is_refused() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let dir = scratch("long");
        let sock = dir.join("w.sock");
        let (tx, _rx) = channel();
        let (_stop, shutdown) = tokio::sync::watch::channel(false);
        let reply = crate::TOKIO.block_on(async {
            let listener = tokio::net::UnixListener::bind(&sock).expect("bind");
            tokio::spawn(serve_window_socket(listener, tx, shutdown));
            let mut stream = tokio::net::UnixStream::connect(&sock)
                .await
                .expect("connect");
            let long = vec![b'x'; crate::tuning::daemon::REQUEST_BYTES + 1024];
            let _ = stream.write_all(&long).await;
            let mut line = String::new();
            tokio::time::timeout(
                Duration::from_secs(5),
                tokio::io::BufReader::new(stream).read_line(&mut line),
            )
            .await
            .expect("a reply, not a hang")
            .expect("read");
            line
        });
        assert!(reply.contains("too long"), "reply: {reply}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_ends_a_connection_that_waits_for_its_request() {
        use tokio::io::AsyncReadExt;
        let dir = scratch("idle");
        let sock = dir.join("w.sock");
        let (tx, _rx) = channel();
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let ended = crate::TOKIO.block_on(async {
            let listener = tokio::net::UnixListener::bind(&sock).expect("bind");
            tokio::spawn(serve_window_socket(listener, tx, shutdown));
            let mut stream = tokio::net::UnixStream::connect(&sock)
                .await
                .expect("connect");
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = stop.send(true);
            let mut buf = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut buf)).await
        });
        assert!(ended.is_ok(), "the idle connection outlived the shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn register(
        name: &str,
        closed_before: bool,
        close_on_register: bool,
    ) -> (Vec<&'static str>, bool) {
        let dir = scratch(name);
        let sock = dir.join("w.sock");
        let closed = Arc::new(AtomicBool::new(closed_before));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, _rx) = channel();
        let (_stop, shutdown) = tokio::sync::watch::channel(false);
        {
            let (closed, seen) = (closed.clone(), seen.clone());
            crate::TOKIO.block_on(bind_and_register(
                sock.clone(),
                1,
                1,
                closed.clone(),
                tx,
                shutdown,
                move |cmd| {
                    let (closed, seen) = (closed.clone(), seen.clone());
                    async move {
                        let kind = match cmd {
                            crate::core::ipc::WireCmd::RegisterWindow { .. } => {
                                if close_on_register {
                                    closed.store(true, SeqCst);
                                }
                                "register"
                            }
                            crate::core::ipc::WireCmd::UnregisterWindow { .. } => "unregister",
                            _ => "other",
                        };
                        seen.lock().expect("record").push(kind);
                    }
                },
            ));
        }
        let exists = sock.exists();
        let _ = std::fs::remove_dir_all(&dir);
        let seen = seen.lock().expect("record").clone();
        (seen, exists)
    }

    #[test]
    fn an_open_window_binds_and_registers() {
        assert_eq!(register("open", false, false), (vec!["register"], true));
    }

    #[test]
    fn a_window_closed_before_binding_binds_nothing() {
        assert_eq!(register("before", true, false), (vec![], false));
    }

    #[test]
    fn a_window_closed_while_registering_withdraws_and_unlinks() {
        assert_eq!(
            register("during", false, true),
            (vec!["register", "unregister"], false)
        );
    }
}
