use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::rc::{Rc, Weak};

use gtk4::{glib, prelude::*};

use crate::core::effect::{DType, EffectId};
use crate::core::path_complete as kernel;

#[derive(Clone)]
pub struct GhostRenderer {
    pub entry: gtk4::Entry,
    pub ghost_label: gtk4::Label,
    pub width_source: glib::WeakRef<gtk4::Widget>,
}

#[derive(Clone, Copy, Default)]
pub struct Opts {
    pub include_files: bool,
}

/// A listed directory string and its entries.
type DirListing = (String, Vec<(OsString, DType)>);

struct Inner {
    typed_text: RefCell<String>,
    completions: RefCell<Vec<String>>,
    completion_idx: Cell<usize>,
    in_completion: Cell<bool>,
    dir_cache: RefCell<Option<DirListing>>,
    gen: Cell<EffectId>,
    opts: Opts,
    base: RefCell<Option<std::path::PathBuf>>,
    renderer: GhostRenderer,
    on_cancel: RefCell<Option<Box<dyn Fn()>>>,
}

#[derive(Clone)]
pub struct PathCompletion(Rc<Inner>);

impl PathCompletion {
    pub fn attach(entry: &gtk4::Entry, renderer: GhostRenderer, opts: Opts) -> Self {
        let this = PathCompletion(Rc::new(Inner {
            typed_text: RefCell::new(String::new()),
            completions: RefCell::new(Vec::new()),
            completion_idx: Cell::new(0),
            in_completion: Cell::new(false),
            dir_cache: RefCell::new(None),
            gen: Cell::new(EffectId(0)),
            opts,
            base: RefCell::new(None),
            renderer,
            on_cancel: RefCell::new(None),
        }));
        this.wire(entry);
        #[cfg(feature = "test-hooks")]
        {
            let any: Rc<dyn std::any::Any> = this.0.clone();
            crate::window::lifecycle::component_rc("path-completion", Rc::downgrade(&any));
        }
        this
    }

    pub fn attach_bare(entry: &gtk4::Entry, opts: Opts) -> Self {
        let ghost = gtk4::Label::new(None);
        ghost.add_css_class("path-ghost");
        ghost.set_halign(gtk4::Align::Start);
        ghost.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        ghost.set_max_width_chars(30);
        ghost.set_margin_start(4); // a little air between the text and the ghost
        entry.set_hexpand(false);
        let width_source: gtk4::Widget = match entry.parent() {
            Some(parent) => {
                if let Some(b) = parent.downcast_ref::<gtk4::Box>() {
                    b.insert_child_after(&ghost, Some(entry));
                }
                parent
            }
            None => entry.clone().upcast(),
        };
        let this = Self::attach(
            entry,
            GhostRenderer {
                entry: entry.clone(),
                ghost_label: ghost.clone(),
                width_source: width_source.downgrade(),
            },
            opts,
        );
        {
            let scroll =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            let weak = this.weak();
            scroll.connect_scroll(move |_, _dx, dy| {
                let Some(inner) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let this = PathCompletion(inner);
                if dy > 0.0 {
                    this.cycle(1);
                } else if dy < 0.0 {
                    this.cycle(-1);
                }
                glib::Propagation::Stop
            });
            ghost.add_controller(scroll);
        }
        {
            let click = gtk4::GestureClick::new();
            click.set_button(1);
            let weak = this.weak();
            click.connect_released(move |_, _, _, _| {
                if let Some(inner) = weak.upgrade() {
                    PathCompletion(inner).accept();
                }
            });
            ghost.add_controller(click);
        }
        this
    }

    pub fn set_on_cancel(&self, f: impl Fn() + 'static) {
        *self.0.on_cancel.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_base(&self, dir: std::path::PathBuf) {
        *self.0.base.borrow_mut() = Some(dir);
    }

    fn bare_in_base(&self, text: &str) -> bool {
        self.0.base.borrow().is_some() && !text.contains('/') && !text.starts_with('~')
    }

    fn split(&self, text: &str) -> Option<kernel::CompletionSplit> {
        if self.bare_in_base(text) {
            return Some(kernel::CompletionSplit {
                tilde: false,
                dir_str: String::new(),
                fragment: text.to_string(),
            });
        }
        kernel::split_completion_text(&kernel::completion_query(text))
    }

    fn segment_start(&self, typed: &str) -> usize {
        if self.bare_in_base(typed) {
            0
        } else {
            kernel::completion_segment_start(typed)
        }
    }

    fn listing_dir(&self, dir_str: &str) -> std::path::PathBuf {
        match self.0.base.borrow().as_ref() {
            Some(base) if !dir_str.starts_with('/') => base.join(dir_str),
            _ => std::path::PathBuf::from(dir_str),
        }
    }

    pub fn typed(&self) -> String {
        self.0.typed_text.borrow().clone()
    }

    pub fn selected(&self) -> Option<String> {
        let c = self.0.completions.borrow();
        c.get(self.0.completion_idx.get()).cloned()
    }

    pub fn completions_nonempty(&self) -> bool {
        !self.0.completions.borrow().is_empty()
    }

    pub fn completions(&self) -> Vec<String> {
        self.0.completions.borrow().clone()
    }

    pub fn selected_index(&self) -> usize {
        self.0.completion_idx.get()
    }

    pub fn segment_start_of_typed(&self) -> usize {
        self.segment_start(&self.typed())
    }

    pub fn select(&self, i: usize) {
        if i < self.0.completions.borrow().len() {
            self.0.completion_idx.set(i);
            self.render(None);
        }
    }

    pub fn clear(&self) {
        self.0.completions.borrow_mut().clear();
        self.0.completion_idx.set(0);
        self.0.typed_text.borrow_mut().clear();
        self.0.renderer.ghost_label.set_text("");
    }

    pub fn cache_names_entry(&self, typed: &str) -> bool {
        let Some(split) = self.split(typed) else {
            return false;
        };
        let cache = self.0.dir_cache.borrow();
        cache.as_ref().is_some_and(|(dir, entries)| {
            *dir == split.dir_str
                && entries
                    .iter()
                    .any(|(name, _)| name.to_str() == Some(split.fragment.as_str()))
        })
    }

    pub fn cancel(&self) -> bool {
        match self.0.on_cancel.borrow().as_ref() {
            Some(f) => {
                f();
                true
            }
            None => false,
        }
    }

    pub fn accept_at_end(&self) -> bool {
        let entry = &self.0.renderer.entry;
        let typed = self.0.typed_text.borrow().clone();
        let at_end = entry.selection_bounds().is_none()
            && caret_char_pos(entry, &typed) == char_count(&typed);
        if at_end && !self.0.completions.borrow().is_empty() {
            self.accept();
            true
        } else {
            false
        }
    }

    pub fn delete_segment(&self) {
        let new_typed = kernel::pop_segment(&self.0.typed_text.borrow());
        let caret = char_count(&new_typed);
        self.0.typed_text.borrow_mut().clone_from(&new_typed);
        self.refresh(&new_typed, Some(caret));
    }

    fn backspace(&self) {
        let entry = &self.0.renderer.entry;
        let typed = self.0.typed_text.borrow().clone();
        let (new_typed, caret) = if let Some((s, e)) = entry.selection_bounds() {
            (
                kernel::delete_char_range(&typed, char_index(s), char_index(e)),
                s,
            )
        } else {
            let pos = caret_char_pos(entry, &typed);
            if pos == 0 {
                (typed, 0)
            } else {
                (
                    kernel::delete_char_range(&typed, char_index(pos - 1), char_index(pos)),
                    pos - 1,
                )
            }
        };
        self.0.typed_text.borrow_mut().clone_from(&new_typed);
        self.refresh(&new_typed, Some(caret));
    }

    fn delete_forward(&self) {
        let entry = &self.0.renderer.entry;
        let typed = self.0.typed_text.borrow().clone();
        let (new_typed, caret) = if let Some((s, e)) = entry.selection_bounds() {
            (
                kernel::delete_char_range(&typed, char_index(s), char_index(e)),
                s,
            )
        } else {
            let pos = caret_char_pos(entry, &typed);
            let n = char_count(&typed);
            if pos >= n {
                (typed, pos)
            } else {
                (
                    kernel::delete_char_range(&typed, char_index(pos), char_index(pos + 1)),
                    pos,
                )
            }
        };
        self.0.typed_text.borrow_mut().clone_from(&new_typed);
        self.refresh(&new_typed, Some(caret));
    }

    pub fn prime(&self, text: &str) {
        *self.0.typed_text.borrow_mut() = text.to_string();
        self.0.in_completion.set(true);
        self.0.renderer.entry.set_text(text);
        self.0.in_completion.set(false);
        self.refresh(text, None);
    }

    pub fn cycle(&self, delta: i32) {
        let len = self.0.completions.borrow().len();
        if len == 0 {
            return;
        }
        let cur = self.0.completion_idx.get();
        let next = if delta >= 0 {
            (cur + 1) % len
        } else if cur == 0 {
            len - 1
        } else {
            cur - 1
        };
        self.0.completion_idx.set(next);
        self.render(None);
    }

    pub fn accept(&self) {
        let full = {
            let completions = self.0.completions.borrow();
            if completions.is_empty() {
                return;
            }
            completions[self.0.completion_idx.get()].clone()
        };
        if self.completion_is_dir(&full) {
            let accepted = format!("{full}/");
            self.0.typed_text.borrow_mut().clone_from(&accepted);
            self.refresh(&accepted, None);
        } else {
            *self.0.typed_text.borrow_mut() = full;
            self.0.completions.borrow_mut().clear();
            self.0.completion_idx.set(0);
            self.render(None);
        }
        self.0.renderer.entry.grab_focus();
        self.0.renderer.entry.set_position(-1);
    }

    fn completion_is_dir(&self, full: &str) -> bool {
        let name = full.rsplit('/').next().unwrap_or(full);
        let cache = self.0.dir_cache.borrow();
        match cache.as_ref() {
            Some((_, entries)) => entries
                .iter()
                .find(|(n, _)| n.to_str() == Some(name))
                .is_none_or(|(_, dt)| *dt == DType::Dir),
            None => true,
        }
    }

    fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    pub fn refresh(&self, text: &str, caret: Option<i32>) {
        use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
        let Some(split) = self.split(text) else {
            self.0.completions.borrow_mut().clear();
            self.0.completion_idx.set(0);
            self.render(caret);
            return;
        };
        {
            let cache = self.0.dir_cache.borrow();
            if let Some((cached_dir, entries)) = cache.as_ref() {
                if *cached_dir == split.dir_str {
                    let ranked =
                        kernel::rank_completions(entries, &split, self.0.opts.include_files);
                    drop(cache);
                    tracing::debug!(dir = %split.dir_str, "completions: cache hit (no io)");
                    *self.0.completions.borrow_mut() = ranked;
                    self.0.completion_idx.set(0);
                    self.render(caret);
                    return;
                }
            }
        }
        self.0.completions.borrow_mut().clear();
        self.0.completion_idx.set(0);
        let dir_str = split.dir_str.clone();
        let listing_dir = self.listing_dir(&dir_str);
        let window_id = self
            .0
            .renderer
            .entry
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            .map_or(0, |w| w.window_id());
        let id = crate::SCHEDULER.next_id();
        crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Listing);
        let (tx, rx) = async_channel::bounded::<Vec<(OsString, DType)>>(2);
        let meta = EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Interactive,
            deadline: Some(crate::model::stat_helper::read_dir_deadline()),
            label: crate::strings::msg_loading_path(&listing_dir),
            window: Some(window_id),
        };
        crate::SCHEDULER.submit(meta, {
            let listing_dir = listing_dir.clone();
            let tx = tx.clone();
            async move {
                let entries = crate::model::stat_helper::read_dir_via_helper(&listing_dir)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!("completions: {e}");
                        Vec::new()
                    });
                if tx.send(entries.clone()).await.is_err() {
                    return EffectState::Done(EffectOutcome::Unit);
                }
                if let Some(with_links) = resolve_folder_links(&listing_dir, entries).await {
                    let _ = tx.send(with_links).await;
                }
                EffectState::Done(EffectOutcome::Unit)
            }
        });
        let prev = self.0.gen.replace(id);
        crate::SCHEDULER.cancel(prev);
        tracing::debug!(gen = id.0, dir = %dir_str, "completions: read submitted (off-loop)");

        self.render(caret);

        let weak = self.weak();
        glib::spawn_future_local(async move {
            let mut first = true;
            while let Ok(entries) = rx.recv().await {
                let Some(inner) = weak.upgrade() else { return };
                let this = PathCompletion(inner);
                if this.0.gen.get() != id {
                    tracing::debug!(gen = id.0, "completions: read superseded, dropping");
                    return;
                }
                let current = this.0.typed_text.borrow().clone();
                let Some(split) = this.split(&current) else {
                    return;
                };
                if split.dir_str != dir_str {
                    tracing::debug!(gen = id.0, "completions: read stale dir, dropping");
                    return;
                }
                tracing::debug!(gen = id.0, dir = %dir_str, n = entries.len(), first, "completions: read folded");
                let ranked = kernel::rank_completions(&entries, &split, this.0.opts.include_files);
                *this.0.dir_cache.borrow_mut() = Some((dir_str.clone(), entries));
                let keep = (!first)
                    .then(|| {
                        this.0
                            .completions
                            .borrow()
                            .get(this.0.completion_idx.get())
                            .cloned()
                    })
                    .flatten();
                let idx = keep
                    .and_then(|k| ranked.iter().position(|c| *c == k))
                    .unwrap_or(0);
                *this.0.completions.borrow_mut() = ranked;
                this.0.completion_idx.set(idx);
                this.render(caret);
                first = false;
            }
        });
    }

    fn render(&self, caret: Option<i32>) {
        let entry = &self.0.renderer.entry;
        let ghost = &self.0.renderer.ghost_label;
        let typed = self.0.typed_text.borrow().clone();

        let src_px = self
            .0
            .renderer
            .width_source
            .upgrade()
            .map_or(0, |w| w.width())
            .max(0);
        let char_px = average_char_px(entry).max(1);
        let cap_in_chars = (src_px / char_px).max(10);
        let want = char_count(&typed).saturating_add(2).max(10);
        let width = want.min(cap_in_chars);
        self.0.in_completion.set(true);
        // From the entry's own `changed` the text already is the typed text,
        // and the user's edit is still open: GTK refuses (and warns about) the
        // irreversible action a `set_text` starts there.
        if entry.text() != typed.as_str() {
            entry.set_text(&typed);
        }
        entry.set_width_chars(width);
        entry.set_position(caret.unwrap_or(-1));
        self.0.in_completion.set(false);

        let completions = self.0.completions.borrow();
        if completions.is_empty() {
            ghost.set_text("");
            return;
        }
        let completion = &completions[self.0.completion_idx.get()];
        let comp_name = completion.get(self.segment_start(&typed)..).unwrap_or("");
        ghost.set_text(comp_name);
    }

    fn wire(&self, entry: &gtk4::Entry) {
        {
            let weak = self.weak();
            entry.connect_changed(move |e| {
                let Some(inner) = weak.upgrade() else { return };
                let this = PathCompletion(inner);
                if this.0.in_completion.get() {
                    return;
                }
                let text = e.text().to_string();
                this.0.typed_text.borrow_mut().clone_from(&text);
                this.refresh(&text, None);
            });
        }
        let key_ctrl = gtk4::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let weak = self.weak();
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            let Some(inner) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let this = PathCompletion(inner);
            match key {
                gtk4::gdk::Key::BackSpace => {
                    this.backspace();
                    glib::Propagation::Stop
                }
                gtk4::gdk::Key::Delete => {
                    this.delete_forward();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        entry.add_controller(key_ctrl);
    }
}

pub(crate) async fn resolve_folder_links(
    dir: &std::path::Path,
    entries: Vec<(OsString, DType)>,
) -> Option<Vec<(OsString, DType)>> {
    let links: Vec<std::path::PathBuf> = entries
        .iter()
        .filter(|(_, dt)| *dt == DType::Symlink)
        .map(|(n, _)| dir.join(n))
        .collect();
    if links.is_empty() {
        return None;
    }
    let stats = crate::headless::stat_helper::stat_links(&links).await;
    let dirs: std::collections::HashSet<OsString> = stats
        .iter()
        .filter(|s| matches!(s.link, Some(crate::headless::stat_helper::LinkTarget::Dir)))
        .filter_map(|s| s.path.file_name().map(std::ffi::OsStr::to_os_string))
        .collect();
    if dirs.is_empty() {
        return None;
    }
    tracing::debug!(dir = %dir.display(), links = links.len(), folders = dirs.len(), "completions: folder links resolved");
    Some(
        entries
            .into_iter()
            .map(|(n, dt)| {
                if dt == DType::Symlink && dirs.contains(&n) {
                    (n, DType::Dir)
                } else {
                    (n, dt)
                }
            })
            .collect(),
    )
}

/// Character count as a GTK text position; a text past `i32::MAX` characters saturates.
fn char_count(text: &str) -> i32 {
    i32::try_from(text.chars().count()).unwrap_or(i32::MAX)
}

/// A GTK text position as a character index; GTK positions are never negative here.
fn char_index(pos: i32) -> usize {
    usize::try_from(pos).unwrap_or(0)
}

fn caret_char_pos(entry: &gtk4::Entry, typed: &str) -> i32 {
    let n = char_count(typed);
    let p = entry.position();
    if p < 0 {
        n
    } else {
        p.min(n)
    }
}

fn average_char_px(widget: &impl IsA<gtk4::Widget>) -> i32 {
    let layout = widget.as_ref().create_pango_layout(Some("M"));
    let (w, _) = layout.pixel_size();
    w
}
