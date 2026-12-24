mod status;
pub use status::PreviewStatus;
pub mod audio;
#[cfg(feature = "preview-rich")]
mod cache;
#[cfg(feature = "preview-rich")]
pub mod csv;
#[cfg(feature = "preview-rich")]
mod find;
pub mod image;
#[cfg(feature = "preview-rich")]
pub mod pandoc;
#[cfg(feature = "preview-rich")]
pub mod pdf;
#[cfg(feature = "preview-rich")]
mod pdf_find;
#[cfg(feature = "preview-rich")]
pub mod pdf_session;
pub mod session;
#[cfg(feature = "preview-rich")]
pub mod soffice;
pub mod svg;
#[cfg(feature = "preview-rich")]
pub mod text;
pub mod video;
#[cfg(feature = "preview-rich")]
pub mod web;

use gtk4::gio;
use gtk4::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn preview_deadline() -> Duration {
    crate::config::get().timeouts.preview()
}

pub const PREVIEW_LANDING: &str = "preview-landing";

pub(super) fn build_transport() -> (gtk4::Button, gtk4::Scale, gtk4::Label, gtk4::Box) {
    let play_btn = gtk4::Button::from_icon_name("media-playback-start-symbolic");
    play_btn.add_css_class("flat");
    play_btn.set_widget_name(PREVIEW_LANDING);
    play_btn.set_tooltip_text(Some(crate::strings::LBL_MEDIA_PLAY));

    let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 1.0, 1.0);
    scale.set_increments(5.0, 30.0);
    scale.set_hexpand(true);
    scale.set_draw_value(false);

    let time_label = gtk4::Label::new(Some("0:00 / 0:00"));
    time_label.add_css_class("preview-audio-time");

    let next_btn = gtk4::ToggleButton::new();
    next_btn.set_icon_name("media-playlist-repeat-symbolic");
    next_btn.add_css_class("flat");
    next_btn.add_css_class("play-next");
    next_btn.set_tooltip_text(Some(crate::strings::LBL_MEDIA_PLAY_NEXT));
    next_btn.set_active(play_next_on());
    next_btn.connect_toggled(|b| set_play_next(b.is_active()));

    let controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    controls.add_css_class("preview-audio");
    controls.add_css_class("preview-transport");
    controls.set_hexpand(true);
    controls.append(&play_btn);
    controls.append(&scale);
    controls.append(&time_label);
    controls.append(&next_btn);
    (play_btn, scale, time_label, controls)
}

pub(super) fn set_play_icon(btn: &gtk4::Button, playing: bool) {
    if playing {
        btn.set_icon_name("media-playback-pause-symbolic");
        btn.set_tooltip_text(Some(crate::strings::LBL_MEDIA_PAUSE));
    } else {
        btn.set_icon_name("media-playback-start-symbolic");
        btn.set_tooltip_text(Some(crate::strings::LBL_MEDIA_PLAY));
    }
}

/// A transport slider position in seconds as milliseconds; negative values clamp to
/// zero and `as` saturates past `u64::MAX`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn slider_secs_to_ms(secs: f64) -> u64 {
    (secs.max(0.0) * 1000.0) as u64
}

/// Milliseconds as a transport slider position in seconds; media lengths stay far
/// below the 2^52 ms where `f64` starts rounding.
#[allow(clippy::cast_precision_loss)]
pub(super) fn ms_to_slider_secs(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

pub(super) fn fmt_mmss(total_secs: u64) -> String {
    format!("{}:{:02}", total_secs / 60, total_secs % 60)
}

#[cfg(feature = "preview-rich")]
pub static LINE_NUMBERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "preview-rich")]
pub fn init_line_numbers_default() {
    let on = crate::config::get().preview.line_numbers;
    LINE_NUMBERS.store(on, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    static MEDIA_TOGGLE: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_media_toggle(toggle: std::rc::Rc<dyn Fn()>) {
    MEDIA_TOGGLE.with(|m| *m.borrow_mut() = Some(toggle));
}

pub(crate) fn clear_media_toggle() {
    MEDIA_TOGGLE.with(|m| *m.borrow_mut() = None);
}

pub(crate) fn clear_media_toggle_if(toggle: &std::rc::Rc<dyn Fn()>) {
    MEDIA_TOGGLE.with(|m| {
        let mut slot = m.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|cur| std::rc::Rc::ptr_eq(cur, toggle))
        {
            *slot = None;
        }
    });
}

pub fn media_toggle_registered() -> bool {
    MEDIA_TOGGLE.with(|m| m.borrow().is_some())
}

pub fn toggle_media_playback() -> bool {
    MEDIA_TOGGLE.with(|m| {
        if let Some(toggle) = m.borrow().as_ref() {
            toggle();
            true
        } else {
            false
        }
    })
}

thread_local! {
    static PLAY_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ADVANCE_FOR_RENDER: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
    static AUTOPLAY: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn play_next_on() -> bool {
    PLAY_NEXT.with(std::cell::Cell::get)
}

pub(super) fn set_play_next(on: bool) {
    PLAY_NEXT.with(|p| p.set(on));
}

pub(super) fn advance_hook() -> Option<std::rc::Rc<dyn Fn()>> {
    ADVANCE_FOR_RENDER.with(|a| a.borrow().clone())
}

pub(super) fn media_ended(advance: Option<&std::rc::Rc<dyn Fn()>>) {
    if !play_next_on() {
        return;
    }
    if let Some(f) = advance.cloned() {
        tracing::debug!("preview: media ended, play-next advancing");
        gtk4::glib::idle_add_local_once(move || f());
    }
}

pub fn request_autoplay(path: &Path) {
    AUTOPLAY.with(|a| *a.borrow_mut() = Some(path.to_path_buf()));
}

pub(super) fn take_autoplay(path: &Path) -> bool {
    AUTOPLAY
        .with(|a| a.borrow_mut().take())
        .is_some_and(|p| p == path)
}

pub fn is_media_path(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
        return false;
    };
    let (mime, _) = gio::functions::content_type_guess(Some(name.as_ref()), None::<&[u8]>);
    mime.starts_with("audio/") || mime.starts_with("video/")
}

pub fn next_row(current: u32, len: u32) -> Option<u32> {
    current.checked_add(1).filter(|&n| n < len)
}

#[cfg(feature = "preview-rich")]
fn sync_theater_icon(btn: &gtk4::Button, on: bool) {
    if on {
        btn.set_icon_name("view-restore-symbolic");
        btn.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_THEATER_OFF_TIP));
    } else {
        btn.set_icon_name("view-fullscreen-symbolic");
        btn.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_THEATER_TIP));
    }
}

pub(crate) fn missing_plugin(msg: &gstreamer::MessageRef) -> Option<String> {
    gstreamer_pbutils::MissingPluginMessage::parse(msg)
        .ok()
        .map(|m| m.description().to_string())
}

pub(crate) fn error_widget(msg: &str) -> gtk4::Widget {
    let label = gtk4::Label::new(Some(msg));
    label.set_wrap(true);
    label.set_margin_top(12);
    label.set_margin_start(12);
    label.set_margin_end(12);
    label.add_css_class("preview-error");
    crate::window::copy_on_click(&label, |l| Some(l.text().to_string()));
    label.upcast()
}

#[cfg(feature = "preview-rich")]
type HtmlStatusLoad = Box<dyn FnOnce(&Cancel) -> Result<(String, String), String> + Send>;
type HtmlLoad = Box<dyn FnOnce(&Cancel) -> Result<String, String> + Send>;
type StagedPayload = Box<dyn std::any::Any + Send>;
type StagedLoad = Box<dyn FnOnce(&Cancel) -> Result<StagedPayload, String> + Send>;
type StagedBuild = Box<dyn FnOnce(StagedPayload) -> gtk4::Widget>;
/// A replaceable toolbar action shared between the panel and its render context.
#[cfg(feature = "preview-rich")]
type ActionSlot<F> = std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<F>>>>;
type NextContentSlot = std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn(bool)>>>>;

pub enum Preview {
    Sync(gtk4::Widget),
    #[cfg(feature = "preview-rich")]
    HtmlStatus {
        load: HtmlStatusLoad,
    },
    Html {
        load: HtmlLoad,
        base: Option<std::path::PathBuf>,
    },
    #[cfg(feature = "preview-rich")]
    Uri(String),
    Staged {
        load: StagedLoad,
        build: StagedBuild,
    },
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<std::sync::atomic::AtomicBool>);

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

struct CancelOnDrop(Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0 .0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Reader,
    Text,
    Table,
}

#[derive(Clone, Copy)]
pub struct PreviewView {
    pub kind: ViewKind,
    pub glyph: &'static str,
}

pub trait Renderer: Send + Sync {
    fn render(&self, path: &Path) -> Preview;

    fn views(&self) -> &'static [PreviewView] {
        &[PreviewView {
            kind: ViewKind::Reader,
            glyph: "◱",
        }]
    }

    fn interactive(&self) -> bool {
        false
    }

    fn render_view(&self, path: &Path, _kind: ViewKind) -> Preview {
        self.render(path)
    }

    fn render_with_status(&self, path: &Path, kind: ViewKind, _status: PreviewStatus) -> Preview {
        self.render_view(path, kind)
    }

    fn deadline(&self) -> Duration {
        preview_deadline()
    }
}

#[cfg(feature = "preview-rich")]
pub(crate) fn new_web_view(related: Option<&webkit6::WebView>) -> webkit6::WebView {
    use webkit6::prelude::*;
    let view = match related {
        Some(anchor) => webkit6::WebView::builder().related_view(anchor).build(),
        None => webkit6::WebView::new(),
    };
    view.set_vexpand(true);
    view.set_hexpand(true);
    view.set_can_focus(true);
    view.set_focusable(true);
    view.set_focus_on_click(true);
    view.add_css_class(crate::window::focus::OWNS_ARROWS_CLASS);
    // Preview = display, never execute: the page's own JavaScript is stripped at
    // parse time (`enable-javascript-markup` off). JavaScript itself stays on only
    // so Drake's API scripts (`evaluate_javascript`: read / clear the selection)
    // run — WebKit documents exactly this pairing for that purpose.
    if let Some(settings) = webkit6::prelude::WebViewExt::settings(&view) {
        settings.set_enable_javascript(true);
        settings.set_enable_javascript_markup(false);
        settings.set_enable_webgl(false);
        settings.set_media_playback_requires_user_gesture(true);
        settings.set_enable_page_cache(false);
    }
    if let Some(ctx) = webkit6::prelude::WebViewExt::web_context(&view) {
        ctx.set_cache_model(webkit6::CacheModel::DocumentViewer);
    }
    // What a navigation in the preview may do is `link_route`'s decision. The
    // markup setting already strips the page's scripts; `javascript:` URLs are
    // refused here as well. A clicked local link goes through the window's
    // navigation, so the preview then shows its target the normal way.
    view.connect_decide_policy(|view, decision, kind| {
        use webkit6::prelude::{PolicyDecisionExt, WebViewExt};
        if kind != webkit6::PolicyDecisionType::NavigationAction
            && kind != webkit6::PolicyDecisionType::NewWindowAction
        {
            return false;
        }
        let action = decision
            .downcast_ref::<webkit6::NavigationPolicyDecision>()
            .and_then(webkit6::NavigationPolicyDecision::navigation_action);
        let clicked = action
            .as_ref()
            .is_some_and(|a| a.navigation_type() == webkit6::NavigationType::LinkClicked);
        let uri = action.and_then(|a| a.request()).and_then(|r| r.uri());
        let Some(uri) = uri else {
            return false;
        };
        let external = crate::config::get().preview.external_links;
        let route = link_route(view.uri().as_deref(), &uri, clicked, external);
        if route == LinkRoute::Pass {
            return false;
        }
        decision.ignore();
        let window = view
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok());
        tracing::debug!(
            ?route,
            routed = window.is_some(),
            "preview: navigation refused"
        );
        let Some(window) = window else {
            return true;
        };
        match route {
            LinkRoute::Local(target) => window.open_preview_link(target),
            LinkRoute::External => window.open_external_link(uri.to_string()),
            LinkRoute::ExternalOff => window.show_status_message(
                crate::strings::MSG_PREVIEW_EXTERNAL_LINKS_OFF,
                tracing::Level::INFO,
            ),
            LinkRoute::Pass | LinkRoute::Refuse => {}
        }
        true
    });
    // WebKit's own menu copies through GTK's clipboard, which clipboard managers
    // don't see. Keep only Copy (Drake's clipboard path) and Select All.
    view.connect_context_menu(|view, menu, hit| {
        menu.remove_all();
        if hit.context_is_selection() {
            let copy = gtk4::gio::SimpleAction::new("copy-text", None);
            let weak = view.downgrade();
            copy.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    copy_view_selection(&view, || true);
                }
            });
            menu.append(&webkit6::ContextMenuItem::from_gaction(
                &copy,
                crate::strings::LBL_PREVIEW_COPY_TEXT,
                None,
            ));
        }
        menu.append(&webkit6::ContextMenuItem::from_stock_action(
            webkit6::ContextMenuAction::SelectAll,
        ));
        false
    });
    view
}

/// A text-view toggle (line numbers, diff) after a click on its button: the
/// text view flips it; from another view the click opens the text view with
/// it on.
#[cfg(feature = "preview-rich")]
fn text_toggle_after_click(in_text: bool, on: bool) -> bool {
    !(in_text && on)
}

/// What a navigation in the preview leads to.
#[cfg(feature = "preview-rich")]
#[derive(Debug, PartialEq, Eq)]
enum LinkRoute {
    /// The web view takes it: Drake's own loads, and a fragment of the shown page.
    Pass,
    /// A clicked link to a local file or folder: the window navigates to it.
    Local(std::path::PathBuf),
    /// A clicked link to another target, opted in: the system handler opens it.
    External,
    /// A clicked link to another target without the opt-in: refused, and the
    /// status bar names the setting.
    ExternalOff,
    /// Refused without a word: `javascript:`, a file on another host, and any
    /// navigation away from local content nobody clicked (a refresh tag).
    Refuse,
}

/// The route of a navigation to `uri` from the page `current` shows; `clicked`
/// when a link click started it, `external` when `[preview] external_links`
/// is on.
#[cfg(feature = "preview-rich")]
fn link_route(current: Option<&str>, uri: &str, clicked: bool, external: bool) -> LinkRoute {
    let scheme = uri
        .split_once(':')
        .map_or("", |(s, _)| s)
        .to_ascii_lowercase();
    if scheme == "javascript" {
        return LinkRoute::Refuse;
    }
    if !clicked {
        return if matches!(scheme.as_str(), "file" | "about" | "data" | "blob") {
            LinkRoute::Pass
        } else {
            LinkRoute::Refuse
        };
    }
    if let Some((document, _)) = uri.split_once('#') {
        let shown = current.map(|c| c.split_once('#').map_or(c, |(d, _)| d));
        if shown == Some(document) {
            return LinkRoute::Pass;
        }
    }
    if scheme == "file" {
        return local_link_target(current, uri).map_or(LinkRoute::Refuse, LinkRoute::Local);
    }
    if external {
        LinkRoute::External
    } else {
        LinkRoute::ExternalOff
    }
}

/// The local path a clicked link to `uri` names, when the window's navigation
/// takes it: a `file:` URI on this host, other than a fragment of the document
/// `current` shows (that one scrolls in place). Query and fragment are dropped.
#[cfg(feature = "preview-rich")]
fn local_link_target(current: Option<&str>, uri: &str) -> Option<std::path::PathBuf> {
    if !uri
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
    {
        return None;
    }
    let (document, fragment) = match uri.split_once('#') {
        Some((document, _)) => (document, true),
        None => (uri, false),
    };
    let same_document = current
        .map(|c| c.split_once('#').map_or(c, |(d, _)| d))
        .is_some_and(|c| c == document);
    if fragment && same_document {
        return None;
    }
    let document = document.split_once('?').map_or(document, |(d, _)| d);
    let (path, host) = gtk4::glib::filename_from_uri(document).ok()?;
    match host.as_deref() {
        None | Some("" | "localhost") => Some(path),
        Some(_) => None,
    }
}

#[cfg(feature = "preview-rich")]
const SCRIPT_WORLD: &str = "drake";

#[cfg(feature = "preview-rich")]
fn eval_script(
    view: &webkit6::WebView,
    script: &str,
    done: impl FnOnce(Option<webkit6::javascriptcore::Value>) + 'static,
) {
    use webkit6::prelude::WebViewExt;
    view.evaluate_javascript(
        script,
        Some(SCRIPT_WORLD),
        None,
        gtk4::gio::Cancellable::NONE,
        move |res| {
            if let Err(e) = &res {
                tracing::debug!(error = %e, "preview: script failed");
            }
            done(res.ok());
        },
    );
}

#[cfg(feature = "preview-rich")]
fn copy_view_selection(view: &webkit6::WebView, still_current: impl FnOnce() -> bool + 'static) {
    eval_script(view, "window.getSelection().toString()", move |value| {
        // `javascriptcore6` is not a direct dependency, so `Value::is_string` has no nameable path.
        #[allow(clippy::redundant_closure_for_method_calls)]
        let text = value
            .filter(|v| v.is_string())
            .map(|v| v.to_str().to_string());
        let Some(text) = text.filter(|t| !t.is_empty()) else {
            return;
        };
        if !still_current() {
            tracing::debug!("preview: stale selection copy dropped");
            return;
        }
        tracing::debug!(
            chars = text.chars().count(),
            "preview: copied the text selection"
        );
        crate::window::copy_text_to_clipboard(text);
    });
}

fn lock_read_only(widget: &gtk4::Widget) {
    #[cfg(feature = "preview-rich")]
    if widget.is::<webkit6::WebView>() || widget.has_css_class(pdf::SELECTABLE_CONTENT_CLASS) {
        return;
    }
    widget.set_can_focus(false);
}

#[cfg(feature = "preview-rich")]
fn blank_page() -> String {
    format!(
        "<html><head><title>{BLANK_TITLE}</title></head><body style=\"margin:0;background:{}\"></body></html>",
        web::ThemeColors::current().bg
    )
}

#[cfg(feature = "preview-rich")]
pub(super) const BLANK_TITLE: &str = "drake-blank";

#[cfg(feature = "preview-rich")]
fn blank_then(view: &webkit6::WebView, then: impl FnOnce() + 'static) {
    use webkit6::prelude::*;
    let then = std::rc::Rc::new(std::cell::RefCell::new(Some(
        Box::new(then) as Box<dyn FnOnce()>
    )));
    let fire: std::rc::Rc<dyn Fn()> = {
        let then = then.clone();
        std::rc::Rc::new(move || {
            if let Some(f) = then.borrow_mut().take() {
                f();
            }
        })
    };
    let handler = std::rc::Rc::new(std::cell::RefCell::new(None::<gtk4::glib::SignalHandlerId>));
    let id = {
        let fire = fire.clone();
        let handler = handler.clone();
        view.connect_load_changed(move |v, ev| {
            if ev != webkit6::LoadEvent::Finished {
                return;
            }
            if let Some(id) = handler.borrow_mut().take() {
                v.disconnect(id);
            }
            let fire = fire.clone();
            let ticks = std::cell::Cell::new(0u8);
            v.add_tick_callback(move |_, _| {
                ticks.set(ticks.get() + 1);
                if ticks.get() < 2 {
                    return gtk4::glib::ControlFlow::Continue;
                }
                fire();
                gtk4::glib::ControlFlow::Break
            });
        })
    };
    *handler.borrow_mut() = Some(id);
    gtk4::glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || fire());
    view.load_html(&blank_page(), None);
}

#[cfg(feature = "preview-rich")]
fn paint_theme_bg(view: &webkit6::WebView) {
    if let Ok(bg) = web::ThemeColors::current().bg.parse::<gtk4::gdk::RGBA>() {
        webkit6::prelude::WebViewExt::set_background_color(view, &bg);
    }
}

#[derive(Debug)]
enum ContentProbe {
    Note(String),
    NotAFile,
    Unreadable,
    Present { is_text: bool },
}

struct ContentFacts<'a> {
    is_symlink: bool,
    target_is_file: Option<bool>,
    size: u64,
    head: &'a [u8],
}

fn classify_content(f: &ContentFacts, link_target: &str) -> Option<String> {
    if f.is_symlink && f.target_is_file.is_none() {
        return Some(crate::strings::msg_content_broken_link(link_target));
    }
    if f.target_is_file == Some(true) && f.size == 0 {
        return Some(crate::strings::MSG_CONTENT_EMPTY.to_string());
    }
    if f.size < 1024
        && f.head
            .starts_with(b"version https://git-lfs.github.com/spec/v1")
    {
        return Some(crate::strings::MSG_CONTENT_LFS_POINTER.to_string());
    }
    None
}

fn probe_content(path: &Path, needs_sniff: bool) -> ContentProbe {
    let Ok(lmeta) = std::fs::symlink_metadata(path) else {
        return ContentProbe::Unreadable;
    };
    let is_symlink = lmeta.file_type().is_symlink();
    let meta = std::fs::metadata(path).ok();
    let target_is_file = meta.as_ref().map(std::fs::Metadata::is_file);
    if meta.as_ref().is_some_and(|m| !m.is_file()) {
        return ContentProbe::NotAFile;
    }
    let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
    let mut head = Vec::new();
    if meta.is_some() && size > 0 && size < 1024 {
        use std::io::Read;
        if let Ok(f) = std::fs::File::open(path) {
            let _ = f.take(64).read_to_end(&mut head);
        }
    }
    let link_target = if is_symlink {
        std::fs::read_link(path).map_or_default(|t| t.display().to_string())
    } else {
        String::new()
    };
    let facts = ContentFacts {
        is_symlink,
        target_is_file,
        size,
        head: &head,
    };
    if let Some(note) = classify_content(&facts, &link_target) {
        return ContentProbe::Note(note);
    }
    ContentProbe::Present {
        is_text: needs_sniff && sniffs_as_text(path),
    }
}

struct NoteRenderer(String);

impl Renderer for NoteRenderer {
    fn render(&self, _path: &Path) -> Preview {
        Preview::Sync(error_widget(&self.0))
    }
}

#[cfg(not(feature = "preview-rich"))]
struct MissingFeatureRenderer;

#[cfg(not(feature = "preview-rich"))]
impl Renderer for MissingFeatureRenderer {
    fn render(&self, _path: &Path) -> Preview {
        Preview::Sync(error_widget(crate::strings::MSG_PREVIEW_NEEDS_RICH))
    }
}

pub enum Route {
    Found(Arc<dyn Renderer>),
    NeedsSniff,
    None,
}

pub struct RendererRegistry {
    map: HashMap<String, Arc<dyn Renderer>>,
    ext_map: HashMap<String, Arc<dyn Renderer>>,
    text_fallback: Option<Arc<dyn Renderer>>,
    category: HashMap<String, Arc<dyn Renderer>>,
}

impl Default for RendererRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl RendererRegistry {
    pub fn new() -> Self {
        let mut r = Self {
            map: HashMap::new(),
            ext_map: HashMap::new(),
            text_fallback: None,
            category: HashMap::new(),
        };
        let img = Arc::new(image::ImageRenderer);
        r.register("image/png", img.clone());
        r.register("image/jpeg", img.clone());
        r.register("image/webp", img.clone());
        r.register("image/gif", img.clone());
        r.register("image/avif", img.clone());
        r.register("image/svg+xml", Arc::new(svg::SvgRenderer));

        r.register_category("audio", Arc::new(audio::AudioRenderer));
        r.register_category("video", Arc::new(video::VideoRenderer));

        #[cfg(feature = "preview-rich")]
        {
            let web = Arc::new(web::WebRenderer);
            r.register("text/html", web.clone());
            r.register("text/markdown", web.clone());
            r.register("application/pdf", Arc::new(pdf::PdfRenderer));
            let table = Arc::new(csv::CsvRenderer);
            r.register("text/csv", table.clone());
            r.register("text/tab-separated-values", table);

            let pandoc_binary = Arc::new(pandoc::PandocRenderer::binary());
            for ext in ["docx", "odt", "epub", "rtf", "fb2"] {
                r.register_ext(ext, pandoc_binary.clone());
            }
            let pandoc_text = Arc::new(pandoc::PandocRenderer::text());
            for ext in [
                "rst",
                "org",
                "tex",
                "latex",
                "ltx",
                "textile",
                "wiki",
                "mediawiki",
                "docbook",
                "opml",
                "typ",
            ] {
                r.register_ext(ext, pandoc_text.clone());
            }

            let office = Arc::new(soffice::SofficeRenderer);
            for ext in soffice::EXTENSIONS {
                r.register_ext(ext, office.clone());
            }

            r.text_fallback = Some(Arc::new(text::TextRenderer));
        }

        #[cfg(not(feature = "preview-rich"))]
        {
            let missing: Arc<dyn Renderer> = Arc::new(MissingFeatureRenderer);
            for mime in ["text/html", "text/markdown", "application/pdf"] {
                r.register(mime, missing.clone());
            }
            for ext in [
                "docx",
                "odt",
                "epub",
                "rtf",
                "fb2",
                "rst",
                "org",
                "tex",
                "latex",
                "ltx",
                "textile",
                "wiki",
                "mediawiki",
                "docbook",
                "opml",
                "typ",
                "xlsx",
                "xlsm",
                "xls",
                "ods",
                "pptx",
                "ppt",
                "odp",
            ] {
                r.register_ext(ext, missing.clone());
            }
            r.text_fallback = Some(missing);
        }
        r
    }

    pub fn register(&mut self, mime: &str, renderer: Arc<dyn Renderer>) {
        self.map.insert(mime.to_string(), renderer);
    }

    pub fn register_ext(&mut self, ext: &str, renderer: Arc<dyn Renderer>) {
        self.ext_map.insert(ext.to_ascii_lowercase(), renderer);
    }

    pub fn register_category(&mut self, top_level: &str, renderer: Arc<dyn Renderer>) {
        self.category.insert(top_level.to_string(), renderer);
    }

    pub fn route_by_name(&self, path: &Path) -> Route {
        let Some(filename) = path.file_name().map(|f| f.to_string_lossy()) else {
            return Route::None;
        };
        let (mime, _uncertain) =
            gio::functions::content_type_guess(Some(filename.as_ref()), None::<&[u8]>);
        if let Some(r) = self.map.get(mime.as_str()) {
            return Route::Found(r.clone());
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(r) = self.ext_map.get(&ext.to_ascii_lowercase()) {
                return Route::Found(r.clone());
            }
        }
        if is_text_mime(&mime) {
            if let Some(r) = &self.text_fallback {
                return Route::Found(r.clone());
            }
        }
        if let Some((top_level, _)) = mime.split_once('/') {
            if let Some(r) = self.category.get(top_level) {
                return Route::Found(r.clone());
            }
        }
        if self.text_fallback.is_some() {
            return Route::NeedsSniff;
        }
        Route::None
    }

    pub fn resolve_sniffed(&self, is_text: bool) -> Option<Arc<dyn Renderer>> {
        if is_text {
            self.text_fallback.clone()
        } else {
            None
        }
    }

    pub fn get_for_path(&self, path: &Path) -> Option<Arc<dyn Renderer>> {
        match self.route_by_name(path) {
            Route::Found(r) => Some(r),
            Route::None => None,
            Route::NeedsSniff => self.resolve_sniffed(sniffs_as_text(path)),
        }
    }
}

fn is_text_mime(mime: &str) -> bool {
    gio::functions::content_type_is_a(mime, "text/plain")
}

fn sniffs_as_text(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4096];
    let Ok(n) = f.read(&mut head) else {
        return false;
    };
    let head = &head[..n];
    if head.is_empty() || head.contains(&0) {
        return false;
    }
    let (mime, _uncertain) = gio::functions::content_type_guess(None::<&str>, Some(head));
    is_text_mime(&mime)
}

/// What Esc did to the preview's find bar.
#[cfg(feature = "preview-rich")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindCancel {
    /// The bar was closed already.
    NotOpen,
    /// The bar closed; focus is on a live control.
    FocusKept,
    /// The bar closed from its own focused control and the place focus came
    /// from is gone.
    FocusLost,
}

#[derive(Clone)]
pub struct PreviewPanel {
    overlay: gtk4::Overlay,
    strip: gtk4::Box,
    ring: gtk4::Widget,
    ctx: std::rc::Rc<RenderCtx>,
    #[cfg(feature = "preview-rich")]
    line_num_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    toolbar: gtk4::Box,
    #[cfg(feature = "preview-rich")]
    name_label: gtk4::Label,
    #[cfg(all(feature = "preview-rich", feature = "git"))]
    diff_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    theater_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    theater_action: ActionSlot<dyn Fn(bool)>,
    #[cfg(feature = "preview-rich")]
    theater_on: std::rc::Rc<std::cell::Cell<bool>>,
    on_next_content: NextContentSlot,
    #[cfg(feature = "preview-rich")]
    pin_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    goto_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    pin_action: ActionSlot<dyn Fn()>,
    #[cfg(feature = "preview-rich")]
    goto_action: ActionSlot<dyn Fn()>,
    pinned: std::rc::Rc<std::cell::Cell<bool>>,
    has_content: std::rc::Rc<std::cell::Cell<bool>>,
}

struct RenderCtx {
    scroll: gtk4::ScrolledWindow,
    registry: RendererRegistry,
    current: std::cell::RefCell<Option<std::path::PathBuf>>,
    renderer: std::cell::RefCell<Option<Arc<dyn Renderer>>>,
    content_effect: std::cell::Cell<Option<crate::core::effect::EffectId>>,
    #[cfg(feature = "preview-rich")]
    web_anchor: std::cell::RefCell<Option<webkit6::WebView>>,
    #[cfg(feature = "preview-rich")]
    web_view: std::cell::RefCell<Option<webkit6::WebView>>,
    show_gen: std::cell::Cell<u64>,
    advance_action: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>>,
    render_effect: std::cell::Cell<Option<crate::core::effect::EffectId>>,
    #[cfg(feature = "git")]
    probe_effect: std::cell::Cell<Option<crate::core::effect::EffectId>>,
    #[cfg(feature = "git")]
    diff_text: std::cell::RefCell<Option<(std::path::PathBuf, String)>>,
    window_id: std::cell::Cell<u32>,
    // The Reader/Text view choice exists with `preview-rich`; the lean preview has one view.
    #[cfg_attr(not(feature = "preview-rich"), allow(dead_code))]
    mode: std::cell::Cell<ViewKind>,
    #[cfg(feature = "preview-rich")]
    view_btn: gtk4::Button,
    #[cfg(feature = "preview-rich")]
    views: std::cell::Cell<&'static [PreviewView]>,
    #[cfg(feature = "preview-rich")]
    line_btn: gtk4::Button,
    #[cfg(all(feature = "preview-rich", feature = "git"))]
    diff_btn: gtk4::Button,
    // The diff view is a Text-view mode, so it is read only with `preview-rich`.
    #[cfg(feature = "git")]
    #[cfg_attr(not(feature = "preview-rich"), allow(dead_code))]
    diff: std::cell::Cell<bool>,
    status: std::rc::Rc<status::StatusHost>,
    #[cfg(feature = "preview-rich")]
    find: find::FindBar,
}

impl RenderCtx {
    fn render_current(self: &std::rc::Rc<Self>) {
        if let Some(prev) = self.render_effect.take() {
            crate::SCHEDULER.cancel(prev);
            tracing::debug!(gen = prev.0, "preview: cancel superseded render");
        }
        let status = self.status.begin();
        let cur = self.current.borrow().clone();
        let Some(p) = cur else {
            return;
        };
        #[cfg(all(feature = "git", feature = "preview-rich"))]
        if self.mode.get() == ViewKind::Text && self.diff.get() {
            let cached = self
                .diff_text
                .borrow()
                .as_ref()
                .filter(|(dp, _)| *dp == p)
                .map(|(_, t)| t.clone());
            let path = p.clone();
            self.spawn_html(
                p.clone(),
                format!("diff {}", p.display()),
                preview_deadline(),
                None,
                Box::new(move |cancel| {
                    let diff = match cached {
                        Some(t) => Some(t),
                        None => crate::git::diff_cancellable(&path, &|| cancel.is_cancelled()),
                    };
                    match diff {
                        Some(d) => {
                            let (html, stat) = text::diff_page(&d);
                            Ok((html, Some(stat)))
                        }
                        None => Err(crate::strings::MSG_DIFF_NONE.to_string()),
                    }
                }),
            );
            return;
        }
        #[cfg(feature = "preview-rich")]
        let chosen: Option<std::sync::Arc<dyn Renderer>> = if self.mode.get() == ViewKind::Text {
            Some(std::sync::Arc::new(text::TextRenderer))
        } else {
            self.renderer.borrow().clone()
        };
        #[cfg(not(feature = "preview-rich"))]
        let chosen = self.renderer.borrow().clone();
        let Some(r) = chosen else { return };
        let t0 = std::time::Instant::now();
        ADVANCE_FOR_RENDER.with(|a| a.borrow_mut().clone_from(&self.advance_action.borrow()));
        #[cfg(feature = "preview-rich")]
        let preview = r.render_with_status(&p, self.mode.get(), status.clone());
        #[cfg(not(feature = "preview-rich"))]
        let preview = r.render_with_status(&p, ViewKind::Reader, status.clone());
        ADVANCE_FOR_RENDER.with(|a| *a.borrow_mut() = None);
        tracing::debug!(
            path = %p.display(),
            ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
            "preview: render() on the main thread"
        );
        match preview {
            Preview::Sync(w) => {
                if !r.interactive() {
                    lock_read_only(&w);
                }
                self.show_child(Some(&w));
            }
            #[cfg(feature = "preview-rich")]
            Preview::Uri(uri) => {
                let view = self.web_view();
                webkit6::prelude::WebViewExt::load_uri(&view, &uri);
                self.show_child(Some(view.upcast_ref()));
            }
            #[cfg(feature = "preview-rich")]
            Preview::Html { load, base } => {
                self.spawn_html(
                    p.clone(),
                    format!("preview {}", p.display()),
                    r.deadline(),
                    base,
                    Box::new(move |cancel| load(cancel).map(|html| (html, None))),
                );
            }
            #[cfg(feature = "preview-rich")]
            Preview::HtmlStatus { load } => {
                let ctx = self.clone();
                self.spawn_render(
                    p.clone(),
                    format!("preview {}", p.display()),
                    r.deadline(),
                    load,
                    Box::new(move |(html, summary)| {
                        let view = ctx.web_view();
                        webkit6::prelude::WebViewExt::load_html(&view, &html, None);
                        status.set_text(&summary);
                        (view.upcast(), None)
                    }),
                );
            }
            Preview::Staged { load, build } => {
                self.spawn_render(
                    p.clone(),
                    format!("preview {}", p.display()),
                    r.deadline(),
                    load,
                    Box::new(move |payload| (build(payload), None)),
                );
            }
            #[cfg(not(feature = "preview-rich"))]
            Preview::Html { .. } => {}
        }
    }

    #[cfg(feature = "preview-rich")]
    #[allow(clippy::type_complexity)]
    fn spawn_html(
        self: &std::rc::Rc<Self>,
        want: std::path::PathBuf,
        label: String,
        deadline: Duration,
        base: Option<std::path::PathBuf>,
        load: Box<dyn FnOnce(&Cancel) -> Result<(String, Option<(u32, u32)>), String> + Send>,
    ) {
        let ctx = self.clone();
        self.spawn_render(
            want,
            label,
            deadline,
            load,
            Box::new(move |(html, stat): (String, Option<(u32, u32)>)| {
                let view = ctx.web_view();
                // `base` is a directory: without the trailing slash a relative
                // `img/x.png` would resolve against its parent instead.
                let base_uri = base
                    .as_deref()
                    .and_then(|d| gtk4::glib::filename_to_uri(d, None).ok())
                    .map(|u| {
                        if u.ends_with('/') {
                            u.to_string()
                        } else {
                            format!("{u}/")
                        }
                    });
                webkit6::prelude::WebViewExt::load_html(&view, &html, base_uri.as_deref());
                (view.upcast(), stat)
            }),
        );
    }

    #[cfg(feature = "preview-rich")]
    fn web_view(&self) -> webkit6::WebView {
        let existing = self.web_view.borrow().clone();
        let view = if let Some(v) = existing {
            v
        } else {
            let anchor = self
                .web_anchor
                .borrow_mut()
                .get_or_insert_with(|| new_web_view(None))
                .clone();
            let v = new_web_view(Some(&anchor));
            self.find.attach(&v);
            *self.web_view.borrow_mut() = Some(v.clone());
            v
        };
        paint_theme_bg(&view);
        view
    }

    fn show_child(self: &std::rc::Rc<Self>, w: Option<&gtk4::Widget>) {
        let gen = self.show_gen.get().wrapping_add(1);
        self.show_gen.set(gen);
        #[cfg(feature = "preview-rich")]
        self.find_follow(w);
        #[cfg(feature = "preview-rich")]
        {
            let showing = self
                .web_view
                .borrow()
                .clone()
                .filter(|v| v.parent().is_some());
            if let Some(view) = showing {
                if w.is_some_and(|w| view.upcast_ref::<gtk4::Widget>() == w) {
                    return;
                }
                let ctx = self.clone();
                let next = w.cloned();
                blank_then(&view, move || {
                    if ctx.show_gen.get() == gen {
                        ctx.scroll.set_child(next.as_ref());
                    }
                });
                return;
            }
        }
        match w {
            Some(w) if w.parent().is_some() => {}
            _ => self.scroll.set_child(w),
        }
    }

    #[cfg(feature = "preview-rich")]
    fn find_follow(&self, w: Option<&gtk4::Widget>) {
        if !self.find.is_open() {
            return;
        }
        let web = self.web_view.borrow().clone();
        let target = match (w, web) {
            (Some(w), Some(view)) if view.upcast_ref::<gtk4::Widget>() == w => {
                Some(find::Target::Web(view))
            }
            (Some(w), _) => pdf::view_in(w).map(find::Target::Pdf),
            (None, _) => None,
        };
        match target {
            Some(target) => self.find.follow(target),
            None => self.find.hide(),
        }
    }

    #[allow(clippy::type_complexity)]
    fn spawn_render<T: Send + 'static>(
        self: &std::rc::Rc<Self>,
        want: std::path::PathBuf,
        label: String,
        deadline: Duration,
        load: Box<dyn FnOnce(&Cancel) -> Result<T, String> + Send>,
        build: Box<dyn FnOnce(T) -> (gtk4::Widget, Option<(u32, u32)>)>,
    ) {
        use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
        let (tx, rx) = async_channel::bounded::<Result<T, String>>(1);
        let cancel = Cancel::default();
        let id = crate::window::submit_window_effect(
            self.window_id.get(),
            Priority::Interactive,
            EffectKind::Preview,
            Some(deadline),
            label,
            async move {
                let _raise_on_cancel = CancelOnDrop(cancel.clone());
                let res = tokio::task::spawn_blocking(move || load(&cancel))
                    .await
                    .unwrap_or_else(|_| Err(crate::strings::MSG_PREVIEW_TASK_FAILED.to_string()));
                let _ = tx.send(res).await;
                EffectState::Done(EffectOutcome::Unit)
            },
        );
        self.render_effect.set(Some(id));
        let ctx = self.clone();
        #[cfg(feature = "git")]
        let status = self.status.writer();
        gtk4::glib::spawn_future_local(async move {
            let Ok(res) = rx.recv().await else { return };
            if ctx.render_effect.get() != Some(id)
                || ctx.current.borrow().as_deref() != Some(want.as_path())
            {
                return;
            }
            ctx.render_effect.set(None);
            let t0 = std::time::Instant::now();
            let (widget, stat) = match res {
                Ok(payload) => build(payload),
                Err(msg) => (error_widget(&msg), None),
            };
            tracing::debug!(
                path = %want.display(),
                ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
                "preview: build on the main thread"
            );
            lock_read_only(&widget);
            ctx.show_child(Some(&widget));
            #[cfg(feature = "git")]
            if let Some((add, del)) = stat {
                status.set_diff(add, del);
            }
            #[cfg(not(feature = "git"))]
            let _ = stat;
        });
    }

    #[cfg(feature = "preview-rich")]
    fn has_text_view(&self) -> bool {
        self.views.get().iter().any(|v| v.kind == ViewKind::Text)
    }

    #[cfg(feature = "preview-rich")]
    fn sync_view_button(&self) {
        let views = self.views.get();
        let active = self.mode.get();
        let glyph = views
            .iter()
            .find(|v| v.kind == active)
            .or_else(|| views.first())
            .map_or("", |v| v.glyph);
        self.view_btn.set_label(glyph);
        self.view_btn.set_sensitive(views.len() >= 2);
    }

    #[cfg(feature = "preview-rich")]
    fn sync_toggle_buttons(&self) {
        fn set_active(b: &gtk4::Button, on: bool) {
            if on {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
        }
        let in_text = self.mode.get() == ViewKind::Text;
        set_active(&self.line_btn, in_text && RenderCtx::line_numbers_active());
        #[cfg(feature = "git")]
        set_active(&self.diff_btn, in_text && self.diff.get());
    }

    #[cfg(feature = "preview-rich")]
    fn enter_text_mode(self: &std::rc::Rc<Self>) {
        self.mode.set(ViewKind::Text);
        self.sync_view_button();
        self.sync_toggle_buttons();
        self.render_current();
    }

    #[cfg(feature = "preview-rich")]
    fn cycle_view(self: &std::rc::Rc<Self>) {
        let views = self.views.get();
        if views.len() < 2 {
            return;
        }
        let cur = self.mode.get();
        let idx = views.iter().position(|v| v.kind == cur).unwrap_or(0);
        let next = views[(idx + 1) % views.len()].kind;
        self.mode.set(next);
        self.sync_view_button();
        self.sync_toggle_buttons();
        self.render_current();
    }

    #[cfg(feature = "preview-rich")]
    fn line_numbers_active() -> bool {
        LINE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(feature = "preview-rich")]
    fn set_line_numbers_active(on: bool) {
        LINE_NUMBERS.store(on, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Default for PreviewPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewPanel {
    pub fn new() -> Self {
        let container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        container.add_css_class("preview-panel");

        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        // Read-only preview content is never a keyboard-focus target (CLAUDE.md): the
        // region's focusable content is the toolbar buttons only. Without this the scroll
        // (focusable, and first in tree order) would win `enter_first`, so cycling into
        // the preview landed on the scrolled window instead of the first toolbar button.
        scroll.set_focusable(false);

        let status = status::StatusHost::new();

        // The preview toolbar is the preview region's Tab order (two-level focus): the
        // buttons are focusable so F6 into the preview lands here and Tab walks
        // them. The rendered content stays `set_can_focus(false)` (read-only); only
        // these controls take focus.
        #[cfg(feature = "preview-rich")]
        let view_btn = {
            let b = gtk4::Button::new();
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_VIEW_TIP));
            b
        };
        #[cfg(feature = "preview-rich")]
        let line_btn = {
            let b = gtk4::Button::new();
            b.set_label(crate::strings::LBL_PREVIEW_LINE_NUMBERS);
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_LINE_NUMBERS_TIP));
            b
        };
        #[cfg(all(feature = "preview-rich", feature = "git"))]
        let diff_btn = {
            let b = gtk4::Button::new();
            b.set_label(crate::strings::LBL_PREVIEW_DIFF);
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_DIFF_TIP));
            b.set_visible(false);
            b
        };
        #[cfg(feature = "preview-rich")]
        let name_label = {
            let l = gtk4::Label::new(None);
            l.add_css_class("preview-filename");
            l.set_hexpand(true);
            l.set_xalign(0.0);
            l.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
            l.set_single_line_mode(true);
            l
        };
        #[cfg(feature = "preview-rich")]
        let theater_btn = {
            let b = gtk4::Button::from_icon_name("view-fullscreen-symbolic");
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_THEATER_TIP));
            b
        };
        #[cfg(feature = "preview-rich")]
        let pin_btn = {
            let b = gtk4::Button::from_icon_name("view-pin-symbolic");
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_PIN_TIP));
            b
        };
        #[cfg(feature = "preview-rich")]
        let goto_btn = {
            let b = gtk4::Button::from_icon_name("folder-open-symbolic");
            b.add_css_class("flat");
            b.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_GOTO_PINNED_TIP));
            b.set_visible(false);
            b
        };

        let ctx = std::rc::Rc::new(RenderCtx {
            scroll: scroll.clone(),
            registry: RendererRegistry::new(),
            current: std::cell::RefCell::new(None),
            renderer: std::cell::RefCell::new(None),
            content_effect: std::cell::Cell::new(None),
            #[cfg(feature = "preview-rich")]
            web_anchor: std::cell::RefCell::new(None),
            #[cfg(feature = "preview-rich")]
            web_view: std::cell::RefCell::new(None),
            show_gen: std::cell::Cell::new(0),
            advance_action: std::cell::RefCell::new(None),
            render_effect: std::cell::Cell::new(None),
            #[cfg(feature = "git")]
            probe_effect: std::cell::Cell::new(None),
            #[cfg(feature = "git")]
            diff_text: std::cell::RefCell::new(None),
            window_id: std::cell::Cell::new(0),
            mode: std::cell::Cell::new(ViewKind::Reader),
            #[cfg(feature = "preview-rich")]
            view_btn: view_btn.clone(),
            #[cfg(feature = "preview-rich")]
            views: std::cell::Cell::new(&[]),
            #[cfg(feature = "preview-rich")]
            line_btn: line_btn.clone(),
            #[cfg(all(feature = "preview-rich", feature = "git"))]
            diff_btn: diff_btn.clone(),
            #[cfg(feature = "git")]
            diff: std::cell::Cell::new(false),
            status: status.clone(),
            #[cfg(feature = "preview-rich")]
            find: find::FindBar::new(),
        });
        #[cfg(feature = "test-hooks")]
        {
            let any: std::rc::Rc<dyn std::any::Any> = ctx.clone();
            crate::window::lifecycle::component_rc("preview-ctx", std::rc::Rc::downgrade(&any));
        }

        #[cfg(feature = "preview-rich")]
        let theater_action: ActionSlot<dyn Fn(bool)> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        #[cfg(feature = "preview-rich")]
        let theater_on = std::rc::Rc::new(std::cell::Cell::new(false));
        let has_content = std::rc::Rc::new(std::cell::Cell::new(false));
        #[cfg(feature = "preview-rich")]
        let pin_action: ActionSlot<dyn Fn()> = std::rc::Rc::new(std::cell::RefCell::new(None));
        #[cfg(feature = "preview-rich")]
        let goto_action: ActionSlot<dyn Fn()> = std::rc::Rc::new(std::cell::RefCell::new(None));

        #[cfg(feature = "preview-rich")]
        let toolbar = {
            let toolbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            toolbar.add_css_class("preview-toolbar");
            toolbar.set_visible(false);

            {
                let ctx = std::rc::Rc::downgrade(&ctx);
                view_btn.connect_clicked(move |_| {
                    if let Some(ctx) = ctx.upgrade() {
                        ctx.cycle_view();
                    }
                });
            }
            toolbar.append(&view_btn);

            {
                let ctx = std::rc::Rc::downgrade(&ctx);
                line_btn.connect_clicked(move |_| {
                    let Some(ctx) = ctx.upgrade() else { return };
                    let in_text = ctx.mode.get() == ViewKind::Text;
                    RenderCtx::set_line_numbers_active(text_toggle_after_click(
                        in_text,
                        RenderCtx::line_numbers_active(),
                    ));
                    if in_text {
                        ctx.sync_toggle_buttons();
                        ctx.render_current();
                    } else {
                        ctx.enter_text_mode();
                    }
                });
            }
            toolbar.append(&line_btn);

            #[cfg(feature = "git")]
            {
                let ctx = std::rc::Rc::downgrade(&ctx);
                diff_btn.connect_clicked(move |_| {
                    let Some(ctx) = ctx.upgrade() else { return };
                    let in_text = ctx.mode.get() == ViewKind::Text;
                    ctx.diff
                        .set(text_toggle_after_click(in_text, ctx.diff.get()));
                    if in_text {
                        ctx.sync_toggle_buttons();
                        ctx.render_current();
                    } else {
                        ctx.enter_text_mode();
                    }
                });
            }
            #[cfg(feature = "git")]
            toolbar.append(&diff_btn);

            crate::window::copy_on_click(&name_label, |l| Some(l.text().to_string()));
            toolbar.append(&name_label);

            for (btn, action) in [(&goto_btn, &goto_action), (&pin_btn, &pin_action)] {
                let action = action.clone();
                btn.connect_clicked(move |_| {
                    let act = action.borrow().clone();
                    if let Some(act) = act {
                        act();
                    }
                });
                toolbar.append(btn);
            }

            {
                let action = theater_action.clone();
                let on = theater_on.clone();
                theater_btn.connect_clicked(move |_| {
                    if let Some(act) = action.borrow().as_ref() {
                        act(!on.get());
                    }
                });
            }
            toolbar.append(&theater_btn);

            container.append(&toolbar);
            container.append(ctx.find.widget());
            toolbar
        };

        container.append(&scroll);
        let strip = status.strip().clone();
        let bottom_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        bottom_bar.add_css_class("preview-bottom-bar");
        bottom_bar.append(&strip);
        container.append(&bottom_bar);

        // Wrap the panel in an overlay carrying the focus ring, so cycling into the
        // preview can flash it (a region's own box-shadow is overdrawn by opaque
        // children — see focus.rs / resources/style.css `#region-ring`).
        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&container));
        let ring = crate::window::focus::new_ring();
        overlay.add_overlay(&ring);

        Self {
            overlay,
            strip,
            ring,
            ctx,
            #[cfg(feature = "preview-rich")]
            line_num_btn: line_btn,
            #[cfg(feature = "preview-rich")]
            toolbar,
            #[cfg(feature = "preview-rich")]
            name_label,
            #[cfg(all(feature = "preview-rich", feature = "git"))]
            diff_btn,
            #[cfg(feature = "preview-rich")]
            theater_btn,
            #[cfg(feature = "preview-rich")]
            theater_action,
            #[cfg(feature = "preview-rich")]
            theater_on,
            #[cfg(feature = "preview-rich")]
            pin_btn,
            #[cfg(feature = "preview-rich")]
            goto_btn,
            #[cfg(feature = "preview-rich")]
            pin_action,
            #[cfg(feature = "preview-rich")]
            goto_action,
            pinned: std::rc::Rc::new(std::cell::Cell::new(false)),
            has_content,
            on_next_content: std::rc::Rc::new(std::cell::RefCell::new(None)),
        }
    }

    #[cfg(feature = "preview-rich")]
    pub fn set_pin_actions(&self, toggle: std::rc::Rc<dyn Fn()>, goto: std::rc::Rc<dyn Fn()>) {
        *self.pin_action.borrow_mut() = Some(toggle);
        *self.goto_action.borrow_mut() = Some(goto);
    }

    pub fn set_pinned_state(&self, pinned: bool) {
        self.pinned.set(pinned);
        #[cfg(feature = "preview-rich")]
        {
            if pinned {
                self.pin_btn.add_css_class("active");
            } else {
                self.pin_btn.remove_css_class("active");
            }
            self.pin_btn.set_tooltip_text(Some(if pinned {
                crate::strings::LBL_PREVIEW_UNPIN_TIP
            } else {
                crate::strings::LBL_PREVIEW_PIN_TIP
            }));
            self.goto_btn.set_visible(pinned);
        }
    }

    pub fn strip(&self) -> &gtk4::Box {
        &self.strip
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.overlay.clone().upcast()
    }

    pub fn ring(&self) -> gtk4::Widget {
        self.ring.clone()
    }

    #[cfg(feature = "preview-rich")]
    pub fn set_theater_action(&self, action: std::rc::Rc<dyn Fn(bool)>) {
        *self.theater_action.borrow_mut() = Some(action);
    }

    pub fn set_advance_action(&self, action: std::rc::Rc<dyn Fn()>) {
        *self.ctx.advance_action.borrow_mut() = Some(action);
    }

    #[cfg(feature = "preview-rich")]
    pub fn set_theater_state(&self, on: bool) {
        self.theater_on.set(on);
        sync_theater_icon(&self.theater_btn, on);
    }

    #[cfg(feature = "preview-rich")]
    pub fn theater_on(&self) -> bool {
        self.theater_on.get()
    }

    pub fn may_show(&self, path: &Path) -> bool {
        !matches!(self.ctx.registry.route_by_name(path), Route::None)
    }

    pub fn on_next_content(&self, f: impl Fn(bool) + 'static) {
        *self.on_next_content.borrow_mut() = Some(Box::new(f));
    }

    fn fire_next_content(&self, has: bool) {
        if let Some(f) = self.on_next_content.borrow_mut().take() {
            glib::idle_add_local_once(move || f(has));
        }
    }

    pub fn has_content(&self) -> bool {
        self.has_content.get()
    }

    pub fn on_navigate(&self) {
        if self.pinned.get() {
            return;
        }
        self.ctx.status.begin();
        #[cfg(feature = "preview-rich")]
        if let Some(view) = self.ctx.web_view.borrow().as_ref() {
            if view.parent().is_some() {
                webkit6::prelude::WebViewExt::load_html(view, &blank_page(), None);
                tracing::debug!("preview: navigation, web view blanked");
            }
        }
    }

    /// the scroll child so a media widget UNREALIZES — that is what stops audio
    /// playback and reaps the session child. Hiding the panel with
    /// `set_visible(false)` alone doesn't unrealize a still-parented child, so the
    /// media keeps playing without this. Clears the remembered path so a re-show
    /// re-renders from scratch.
    pub fn clear_content(&self) {
        self.ctx.status.begin();
        self.ctx
            .show_gen
            .set(self.ctx.show_gen.get().wrapping_add(1));
        self.ctx.scroll.set_child(gtk4::Widget::NONE);
        *self.ctx.current.borrow_mut() = None;
        *self.ctx.renderer.borrow_mut() = None;
        self.has_content.set(false);
        #[cfg(feature = "preview-rich")]
        {
            self.ctx.find.hide();
            *self.ctx.web_view.borrow_mut() = None;
            *self.ctx.web_anchor.borrow_mut() = None;
        }
        clear_media_toggle();
        #[cfg(feature = "preview-rich")]
        {
            self.toolbar.set_visible(false);
            self.name_label.set_text("");
        }
    }

    #[cfg(feature = "preview-rich")]
    fn live_web_view(&self) -> Option<webkit6::WebView> {
        self.ctx
            .web_view
            .borrow()
            .clone()
            .filter(|v| v.parent().is_some())
    }

    pub fn content_generation(&self) -> u64 {
        self.ctx.show_gen.get()
    }

    #[cfg(feature = "preview-rich")]
    pub fn content_has_focus(&self) -> bool {
        self.web_has_focus() || self.focused_pdf().is_some()
    }

    #[cfg(feature = "preview-rich")]
    pub fn web_has_focus(&self) -> bool {
        let Some(view) = self.live_web_view() else {
            return false;
        };
        let focus = self.overlay.root().and_then(|r| r.focus());
        focus.is_some_and(|f| f == *view.upcast_ref::<gtk4::Widget>() || f.is_ancestor(&view))
    }

    #[cfg(feature = "preview-rich")]
    fn focused_pdf(&self) -> Option<pdf::PdfHandle> {
        let focus = self.overlay.root().and_then(|r| r.focus())?;
        pdf::focused_view(&focus)
    }

    #[cfg(feature = "preview-rich")]
    pub fn copy_selection(&self) {
        if let Some(pdf) = self.focused_pdf() {
            if let Some(text) = pdf.selected_text() {
                tracing::debug!(
                    chars = text.chars().count(),
                    "preview: copied the PDF selection"
                );
                crate::window::copy_text_to_clipboard(text);
            }
            return;
        }
        let Some(view) = self.live_web_view() else {
            return;
        };
        let gen = self.content_generation();
        let ctx = std::rc::Rc::downgrade(&self.ctx);
        copy_view_selection(&view, move || {
            ctx.upgrade().is_some_and(|c| c.show_gen.get() == gen)
        });
    }

    #[cfg(feature = "preview-rich")]
    pub fn scroll_by_arrow(&self, arrow: gtk4::gdk::Key) {
        let Some(view) = self.live_web_view() else {
            return;
        };
        let (dx, dy) = match arrow {
            gtk4::gdk::Key::Up => (0, -40),
            gtk4::gdk::Key::Down => (0, 40),
            gtk4::gdk::Key::Left => (-40, 0),
            _ => (40, 0),
        };
        eval_script(&view, &format!("window.scrollBy({dx}, {dy})"), |_| {});
    }

    /// Esc in the document: clear the text selection and tell `done` whether
    /// there was one. Check and clear are one script, so replies to repeated
    /// presses arrive in key order and each sees what the previous one left.
    #[cfg(feature = "preview-rich")]
    pub fn take_selection(&self, done: impl FnOnce(bool) + 'static) {
        if let Some(pdf) = self.focused_pdf() {
            return done(pdf.clear_selection());
        }
        let Some(view) = self.live_web_view() else {
            return done(false);
        };
        const TAKE: &str = "(() => { const s = window.getSelection(); \
            const had = !s.isCollapsed && s.toString() !== ''; \
            s.removeAllRanges(); return had; })()";
        eval_script(&view, TAKE, move |value| {
            done(value.is_some_and(|v| v.to_boolean()));
        });
    }

    #[cfg(feature = "preview-rich")]
    pub fn can_find(&self) -> bool {
        self.find_target().is_some()
    }

    #[cfg(feature = "preview-rich")]
    pub fn open_find(&self) -> bool {
        match self.find_target() {
            Some(target) => {
                self.ctx.find.open(target);
                true
            }
            None => false,
        }
    }

    #[cfg(feature = "preview-rich")]
    fn find_target(&self) -> Option<find::Target> {
        if let Some(view) = self.live_web_view() {
            return Some(find::Target::Web(view));
        }
        let shown = self.ctx.scroll.child()?;
        pdf::view_in(&shown).map(find::Target::Pdf)
    }

    #[cfg(feature = "preview-rich")]
    pub fn find_step(&self, forward: bool) -> bool {
        if !self.ctx.find.is_open() {
            return false;
        }
        self.ctx.find.step(forward);
        true
    }

    /// Esc for the find bar. From one of the bar's own controls (its entry or
    /// a button) the bar closes and focus goes back to where Ctrl+F was
    /// pressed; from another control of the preview the bar closes and focus
    /// stays on that control.
    #[cfg(feature = "preview-rich")]
    pub fn cancel_find(&self) -> FindCancel {
        if !self.ctx.find.is_open() {
            return FindCancel::NotOpen;
        }
        if self.ctx.find.has_focus_within() {
            return if self.ctx.find.close() {
                FindCancel::FocusKept
            } else {
                FindCancel::FocusLost
            };
        }
        self.ctx.find.hide();
        tracing::debug!("preview: find closed from the preview region");
        FindCancel::FocusKept
    }

    #[cfg(all(feature = "preview-rich", feature = "test-hooks"))]
    pub fn validation_find(&self) -> serde_json::Value {
        self.ctx.find.validation_state()
    }

    /// What the panel shows: the file it renders, whether a render landed,
    /// and whether its content widget is in place and drawn.
    #[cfg(feature = "test-hooks")]
    pub fn validation_content(&self) -> serde_json::Value {
        use gtk4::prelude::*;
        let child = self.ctx.scroll.child();
        serde_json::json!({
            "current": self.ctx.current.borrow().as_ref().map(|p| p.to_string_lossy().into_owned()),
            "has_content": self.has_content.get(),
            "child": child.as_ref().map(|c| c.type_().name().to_string()),
            "child_mapped": child.as_ref().is_some_and(WidgetExt::is_mapped),
            "child_width": child.as_ref().map(WidgetExt::width),
            "panel_width": self.overlay.width(),
        })
    }

    /// The shown view and whether the line-number toggle is on.
    #[cfg(all(feature = "preview-rich", feature = "test-hooks"))]
    pub fn validation_toggles(&self) -> serde_json::Value {
        let mode = match self.ctx.mode.get() {
            ViewKind::Reader => "reader",
            ViewKind::Text => "text",
            ViewKind::Table => "table",
        };
        #[cfg_attr(not(feature = "git"), allow(unused_mut))]
        let mut toggles = serde_json::json!({
            "mode": mode,
            "line_numbers": self.ctx.line_btn.has_css_class("active"),
        });
        #[cfg(feature = "git")]
        {
            toggles["diff_offered"] = self.ctx.diff_btn.is_visible().into();
            toggles["diff"] = self.ctx.diff_btn.has_css_class("active").into();
        }
        toggles
    }

    /// The mapped web view's bounds in its window, for a real click into it.
    #[cfg(all(feature = "preview-rich", feature = "test-hooks"))]
    pub fn validation_web_bounds(&self) -> Option<serde_json::Value> {
        use gtk4::prelude::*;
        let view = self.ctx.web_view.borrow().clone()?;
        if !view.is_mapped() {
            return None;
        }
        let native = view.native()?;
        let b = view.compute_bounds(&native)?;
        Some(serde_json::json!({
            "x": b.x(), "y": b.y(), "width": b.width(), "height": b.height(),
        }))
    }

    pub fn show_note(&self, msg: &str) {
        let note = error_widget(msg);
        note.set_can_focus(false);
        self.ctx.show_child(Some(&note));
    }

    #[cfg(feature = "preview-rich")]
    pub fn rerender(&self) {
        self.ctx.sync_toggle_buttons();
        self.ctx.render_current();
    }

    pub fn update(&self, path: Option<&Path>, window_id: u32) {
        let preserve_view = path.is_some() && self.ctx.current.borrow().as_deref() == path;
        self.ctx.status.begin();
        self.ctx.window_id.set(window_id);
        *self.ctx.current.borrow_mut() = path.map(std::path::Path::to_path_buf);
        if let Some(prev) = self.ctx.content_effect.take() {
            crate::SCHEDULER.cancel(prev);
        }
        if let Some(prev) = self.ctx.render_effect.take() {
            crate::SCHEDULER.cancel(prev);
            tracing::debug!(gen = prev.0, "preview: cancel superseded render");
        }
        #[cfg(feature = "git")]
        {
            if let Some(prev) = self.ctx.probe_effect.take() {
                crate::SCHEDULER.cancel(prev);
                tracing::debug!(gen = prev.0, "preview: cancel superseded diff probe");
            }
            *self.ctx.diff_text.borrow_mut() = None;
        }
        let Some(p) = path else {
            self.apply_resolved(None, None, false);
            return;
        };
        let route = self.ctx.registry.route_by_name(p);
        self.probe_then_apply(p.to_path_buf(), route, window_id, preserve_view);
    }

    fn probe_then_apply(
        &self,
        p: std::path::PathBuf,
        route: Route,
        window_id: u32,
        preserve_view: bool,
    ) {
        use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
        let needs_sniff = matches!(route, Route::NeedsSniff);
        let (tx, rx) = async_channel::bounded::<ContentProbe>(1);
        let target = p.clone();
        let t0 = std::time::Instant::now();
        let id = crate::window::submit_window_effect(
            window_id,
            Priority::Interactive,
            EffectKind::Preview,
            Some(preview_deadline()),
            format!("preview-probe {}", p.display()),
            async move {
                let probe =
                    tokio::task::spawn_blocking(move || probe_content(&target, needs_sniff))
                        .await
                        .unwrap_or(ContentProbe::Unreadable);
                let _ = tx.send(probe).await;
                EffectState::Done(EffectOutcome::Unit)
            },
        );
        self.ctx.content_effect.set(Some(id));
        let panel = self.clone();
        glib::spawn_future_local(async move {
            let Ok(probe) = rx.recv().await else { return };
            if panel.ctx.content_effect.get() != Some(id)
                || panel.ctx.current.borrow().as_deref() != Some(p.as_path())
            {
                return;
            }
            panel.ctx.content_effect.set(None);
            tracing::debug!(
                gen = id.0,
                ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
                ?probe,
                "preview: probe folded"
            );
            let renderer: Option<Arc<dyn Renderer>> = match probe {
                ContentProbe::Note(msg) => Some(Arc::new(NoteRenderer(msg))),
                ContentProbe::NotAFile | ContentProbe::Unreadable => None,
                ContentProbe::Present { is_text } => match route {
                    Route::Found(r) => Some(r),
                    Route::None => None,
                    Route::NeedsSniff => panel.ctx.registry.resolve_sniffed(is_text),
                },
            };
            panel.apply_resolved(Some(&p), renderer.as_ref(), preserve_view);
        });
    }

    fn apply_resolved(
        &self,
        path: Option<&Path>,
        renderer: Option<&Arc<dyn Renderer>>,
        #[cfg_attr(not(feature = "preview-rich"), allow(unused_variables))] preserve_view: bool,
    ) {
        *self.ctx.renderer.borrow_mut() = renderer.cloned();
        #[cfg(all(feature = "git", feature = "preview-rich"))]
        let window_id = self.ctx.window_id.get();

        #[cfg(feature = "preview-rich")]
        {
            let views: &'static [PreviewView] = renderer.map_or(&[], |r| r.views());
            self.ctx.views.set(views);
            if !preserve_view || !views.iter().any(|view| view.kind == self.ctx.mode.get()) {
                self.ctx
                    .mode
                    .set(views.first().map_or(ViewKind::Reader, |v| v.kind));
                #[cfg(feature = "git")]
                self.ctx.diff.set(false);
            }
            self.ctx.sync_view_button();
            self.ctx.sync_toggle_buttons();
        }

        #[cfg(all(feature = "preview-rich", feature = "git"))]
        {
            self.diff_btn.set_visible(false);
            if let Some(p) = path
                .map(std::path::Path::to_path_buf)
                .filter(|_| self.ctx.has_text_view())
            {
                use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
                let (tx, rx) = async_channel::bounded::<Option<String>>(1);
                let probe = p.clone();
                let cancel = Cancel::default();
                let id = crate::window::submit_window_effect(
                    window_id,
                    Priority::Interactive,
                    EffectKind::Preview,
                    Some(preview_deadline()),
                    format!("diff-probe {}", p.display()),
                    async move {
                        let _raise_on_cancel = CancelOnDrop(cancel.clone());
                        let text = tokio::task::spawn_blocking(move || {
                            crate::git::diff_cancellable(&probe, &|| cancel.is_cancelled())
                        })
                        .await
                        .unwrap_or(None);
                        let _ = tx.send(text).await;
                        EffectState::Done(EffectOutcome::Unit)
                    },
                );
                self.ctx.probe_effect.set(Some(id));
                let btn = self.diff_btn.clone();
                let ctx = self.ctx.clone();
                glib::spawn_future_local(async move {
                    if let Ok(text) = rx.recv().await {
                        if ctx.probe_effect.get() == Some(id)
                            && ctx.current.borrow().as_deref() == Some(p.as_path())
                        {
                            ctx.probe_effect.set(None);
                            btn.set_visible(text.is_some());
                            *ctx.diff_text.borrow_mut() = text.map(|t| (p, t));
                        }
                    }
                });
            }
        }

        match path {
            #[cfg_attr(not(feature = "preview-rich"), allow(unused_variables))]
            Some(p) if renderer.is_some() => {
                self.has_content.set(true);
                self.fire_next_content(true);
                self.ctx.render_current();
                #[cfg(feature = "preview-rich")]
                {
                    self.toolbar.set_visible(true);
                    self.line_num_btn.set_visible(self.ctx.has_text_view());
                    self.ctx.sync_toggle_buttons();
                    let name = p
                        .file_name()
                        .map_or_default(|n| n.to_string_lossy().into_owned());
                    self.name_label.set_text(&name);
                    self.name_label.set_tooltip_text(Some(&name));
                }
            }
            _ => {
                self.has_content.set(false);
                self.fire_next_content(false);
                self.ctx.show_child(None);
                clear_media_toggle();
                #[cfg(feature = "preview-rich")]
                {
                    self.toolbar.set_visible(false);
                    self.name_label.set_text("");
                    if self.theater_on.get() {
                        let on = self.theater_on.clone();
                        let has = self.has_content.clone();
                        let action = self.theater_action.clone();
                        glib::idle_add_local_once(move || {
                            if on.get() && !has.get() {
                                tracing::debug!("theater: content gone, leaving theater");
                                if let Some(act) = action.borrow().as_ref() {
                                    act(false);
                                }
                            }
                        });
                    }
                }
            }
        }
    }
}

#[cfg(all(test, feature = "preview-rich"))]
mod tests {
    use super::*;

    fn route(name: &str) -> &'static str {
        match RendererRegistry::new().route_by_name(Path::new(name)) {
            Route::Found(_) => "found",
            Route::NeedsSniff => "sniff",
            Route::None => "none",
        }
    }

    #[test]
    fn a_text_toggle_flips_in_text_and_turns_on_from_elsewhere() {
        assert!(text_toggle_after_click(true, false));
        assert!(!text_toggle_after_click(true, true));
        assert!(text_toggle_after_click(false, false));
        assert!(text_toggle_after_click(false, true));
    }

    #[test]
    fn a_navigation_routes_by_scheme_click_and_opt_in() {
        use std::path::PathBuf;
        let page = Some("file:///docs/");
        let local = |p: &str| LinkRoute::Local(PathBuf::from(p));
        let cases = [
            (
                page,
                "file:///docs/other.md",
                true,
                false,
                local("/docs/other.md"),
            ),
            (page, "file:///docs/#below", true, false, LinkRoute::Pass),
            (page, "file://elsewhere/x.md", true, true, LinkRoute::Refuse),
            (
                page,
                "https://example.org/",
                true,
                false,
                LinkRoute::ExternalOff,
            ),
            (
                page,
                "https://example.org/",
                true,
                true,
                LinkRoute::External,
            ),
            (
                page,
                "mailto:user@example.org",
                true,
                false,
                LinkRoute::ExternalOff,
            ),
            (
                page,
                "mailto:user@example.org",
                true,
                true,
                LinkRoute::External,
            ),
            (page, "JavaScript:alert(1)", true, true, LinkRoute::Refuse),
            (None, "file:///docs/", false, false, LinkRoute::Pass),
            (None, "about:blank", false, false, LinkRoute::Pass),
            (page, "https://example.org/", false, true, LinkRoute::Refuse),
        ];
        for (current, uri, clicked, external, want) in cases {
            assert_eq!(
                link_route(current, uri, clicked, external),
                want,
                "{uri} clicked {clicked} external {external}"
            );
        }
    }

    #[test]
    fn a_clicked_local_link_names_its_path_and_nothing_else_does() {
        use std::path::PathBuf;
        let page = Some("file:///docs/");
        let cases: [(Option<&str>, &str, Option<&str>); 9] = [
            (page, "file:///docs/other.md", Some("/docs/other.md")),
            (page, "file:///docs/sub/", Some("/docs/sub/")),
            (page, "file:///docs/a%20b.md#part", Some("/docs/a b.md")),
            (page, "file:///docs/other.md?x=1", Some("/docs/other.md")),
            (
                page,
                "file://localhost/docs/other.md",
                Some("/docs/other.md"),
            ),
            (page, "file:///docs/#below", None),
            (page, "file://elsewhere/docs/other.md", None),
            (page, "https://example.org/", None),
            (None, "mailto:user@example.org", None),
        ];
        for (current, uri, want) in cases {
            assert_eq!(
                local_link_target(current, uri),
                want.map(PathBuf::from),
                "{uri}"
            );
        }
    }

    #[test]
    fn name_routes_known_types_without_reading() {
        assert_eq!(route("/x/photo.png"), "found");
        assert_eq!(route("/x/notes.md"), "found");
        assert_eq!(route("/x/paper.pdf"), "found");
        assert_eq!(route("/x/main.rs"), "found");
        assert_eq!(route("/x/song.mp3"), "found");
        assert_eq!(route("/x/thesis.rst"), "found");
        assert_eq!(route("/x/budget.xlsx"), "found");
        assert_eq!(route("/x/talk.pptx"), "found");
    }

    #[test]
    fn unplaced_names_need_a_sniff() {
        assert_eq!(route("/x/blobfile_q1x"), "sniff");
        assert_eq!(route("/x/data.qqzz"), "sniff");
    }

    fn note(
        is_symlink: bool,
        target_is_file: Option<bool>,
        size: u64,
        head: &[u8],
    ) -> Option<String> {
        classify_content(
            &ContentFacts {
                is_symlink,
                target_is_file,
                size,
                head,
            },
            "/gone",
        )
    }

    #[test]
    fn content_notes() {
        assert!(note(true, None, 0, b"").unwrap().contains("/gone"));
        assert_eq!(
            note(false, Some(true), 0, b"").as_deref(),
            Some(crate::strings::MSG_CONTENT_EMPTY)
        );
        let lfs = b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 12\n";
        assert_eq!(
            note(false, Some(true), lfs.len() as u64, lfs).as_deref(),
            Some(crate::strings::MSG_CONTENT_LFS_POINTER)
        );
        assert_eq!(note(false, Some(true), 5, b"hello"), None);
        assert_eq!(note(false, Some(true), 50_000, lfs), None);
        assert_eq!(note(true, Some(true), 5, b"hello"), None);
    }

    #[test]
    fn next_row_stops_at_the_end() {
        assert_eq!(next_row(0, 3), Some(1));
        assert_eq!(next_row(1, 3), Some(2));
        assert_eq!(next_row(2, 3), None);
        assert_eq!(next_row(0, 1), None);
        assert_eq!(next_row(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn media_is_judged_by_name() {
        assert!(is_media_path(Path::new("/m/song.mp3")));
        assert!(is_media_path(Path::new("/m/clip.mp4")));
        assert!(!is_media_path(Path::new("/m/paper.pdf")));
        assert!(!is_media_path(Path::new("/m/notes.md")));
    }

    #[test]
    fn sniff_result_picks_text_or_nothing() {
        let r = RendererRegistry::new();
        assert!(r.resolve_sniffed(true).is_some());
        assert!(r.resolve_sniffed(false).is_none());
    }
}
