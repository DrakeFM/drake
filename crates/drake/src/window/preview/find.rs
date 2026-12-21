use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use webkit6::prelude::*;

use super::pdf::PdfHandle;
use super::pdf_find::FindStatus;

const MAX_MATCHES: u32 = 100_000;

fn options() -> u32 {
    (webkit6::FindOptions::CASE_INSENSITIVE | webkit6::FindOptions::WRAP_AROUND).bits()
}

#[derive(Clone)]
pub(super) enum Target {
    Web(webkit6::WebView),
    Pdf(PdfHandle),
}

struct State {
    target: RefCell<Option<Target>>,
    matches: Cell<u32>,
    current: Cell<u32>,
    capped: Cell<bool>,
    searching: Cell<bool>,
    no_text: Cell<bool>,
    return_focus: RefCell<Option<glib::WeakRef<gtk4::Widget>>>,
}

#[derive(Clone)]
pub(super) struct FindBar {
    revealer: gtk4::Revealer,
    entry: gtk4::Entry,
    count: gtk4::Label,
    prev: gtk4::Button,
    next: gtk4::Button,
    close: gtk4::Button,
    notice: gtk4::Label,
    state: Rc<State>,
}

impl FindBar {
    pub(super) fn new() -> Self {
        let entry = gtk4::Entry::new();
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some(crate::strings::LBL_PREVIEW_FIND_PLACEHOLDER));
        let count = gtk4::Label::new(None);
        count.add_css_class("preview-find-count");
        let prev = gtk4::Button::from_icon_name("go-up-symbolic");
        prev.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_FIND_PREV_TIP));
        let next = gtk4::Button::from_icon_name("go-down-symbolic");
        next.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_FIND_NEXT_TIP));
        let close = gtk4::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some(crate::strings::LBL_PREVIEW_FIND_CLOSE_TIP));
        for b in [&prev, &next, &close] {
            b.add_css_class("flat");
        }

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        row.add_css_class("preview-find");
        let notice = gtk4::Label::new(Some(crate::strings::LBL_PREVIEW_FIND_NO_TEXT));
        notice.set_hexpand(true);
        notice.set_xalign(0.0);
        notice.add_css_class("preview-find-notice");
        notice.set_visible(false);
        crate::window::copy_on_click(&notice, |l| Some(l.text().to_string()));
        row.append(&entry);
        row.append(&notice);
        row.append(&count);
        row.append(&prev);
        row.append(&next);
        row.append(&close);

        let revealer = gtk4::Revealer::new();
        revealer.set_transition_type(gtk4::RevealerTransitionType::None);
        revealer.set_child(Some(&row));
        revealer.set_reveal_child(false);
        revealer.set_visible(false);

        let bar = Self {
            revealer,
            entry: entry.clone(),
            count,
            prev: prev.clone(),
            next: next.clone(),
            close: close.clone(),
            notice,
            state: Rc::new(State {
                target: RefCell::new(None),
                matches: Cell::new(0),
                current: Cell::new(0),
                capped: Cell::new(false),
                searching: Cell::new(false),
                no_text: Cell::new(false),
                return_focus: RefCell::new(None),
            }),
        };
        #[cfg(feature = "test-hooks")]
        {
            crate::window::lifecycle::component("find-bar", &bar.revealer);
            let state: Rc<dyn std::any::Any> = bar.state.clone();
            crate::window::lifecycle::component_rc("find-bar-state", Rc::downgrade(&state));
        }

        // The bar owns these widgets: their handlers hold it weakly, or
        // widget → handler → bar → widget is a cycle that outlives the window.
        {
            let bar = bar.downgrade();
            entry.connect_changed(move |_| {
                if let Some(bar) = bar.upgrade() {
                    bar.search();
                }
            });
        }
        {
            let bar = bar.downgrade();
            prev.connect_clicked(move |_| {
                if let Some(bar) = bar.upgrade() {
                    bar.step(false);
                }
            });
        }
        {
            let bar = bar.downgrade();
            next.connect_clicked(move |_| {
                if let Some(bar) = bar.upgrade() {
                    bar.step(true);
                }
            });
        }
        {
            let bar = bar.downgrade();
            close.connect_clicked(move |_| {
                if let Some(bar) = bar.upgrade() {
                    bar.close();
                }
            });
        }
        bar
    }

    fn downgrade(&self) -> WeakFindBar {
        WeakFindBar {
            revealer: self.revealer.downgrade(),
            entry: self.entry.downgrade(),
            count: self.count.downgrade(),
            prev: self.prev.downgrade(),
            next: self.next.downgrade(),
            close: self.close.downgrade(),
            notice: self.notice.downgrade(),
            state: Rc::downgrade(&self.state),
        }
    }

    pub(super) fn widget(&self) -> &gtk4::Revealer {
        &self.revealer
    }

    pub(super) fn is_open(&self) -> bool {
        self.revealer.reveals_child()
    }

    pub(super) fn attach(&self, view: &webkit6::WebView) {
        let Some(finder) = view.find_controller() else {
            return;
        };
        // The WebView is held by the bar's state while the bar is open: its
        // handlers hold the bar weakly (WebView → handler → bar → WebView).
        {
            let bar = self.downgrade();
            finder.connect_counted_matches(move |_, n| {
                let Some(bar) = bar.upgrade() else { return };
                // Past the limit WebKit reports G_MAXUINT, "more than asked for".
                bar.state.capped.set(n > MAX_MATCHES);
                let n = n.min(MAX_MATCHES);
                bar.state.matches.set(n);
                if n == 0 {
                    bar.state.current.set(0);
                } else if bar.state.current.get() == 0 || bar.state.current.get() > n {
                    bar.state.current.set(1);
                }
                bar.sync_count();
            });
        }
        {
            let bar = self.downgrade();
            finder.connect_failed_to_find_text(move |_| {
                let Some(bar) = bar.upgrade() else { return };
                bar.state.capped.set(false);
                bar.state.matches.set(0);
                bar.state.current.set(0);
                bar.sync_count();
            });
        }
        {
            let bar = self.downgrade();
            view.connect_load_changed(move |v, ev| {
                let Some(bar) = bar.upgrade() else { return };
                let blank = v.title().is_some_and(|t| t == super::BLANK_TITLE);
                let searched =
                    matches!(&*bar.state.target.borrow(), Some(Target::Web(w)) if w == v);
                if ev == webkit6::LoadEvent::Finished && bar.is_open() && searched && !blank {
                    bar.search();
                }
            });
        }
    }

    pub(super) fn open(&self, target: Target) {
        self.set_target(Some(target));
        let before = self.entry.root().and_then(|r| r.focus());
        if !before
            .as_ref()
            .is_some_and(|w| w.is_ancestor(&self.revealer))
        {
            *self.state.return_focus.borrow_mut() = before.map(|w| w.downgrade());
        }
        self.revealer.set_visible(true);
        self.revealer.set_reveal_child(true);
        if self.state.no_text.get() {
            self.close.grab_focus();
        } else {
            self.entry.grab_focus();
            self.entry.select_region(0, -1);
        }
        tracing::debug!("preview: find opened");
        self.search();
    }

    /// Closes the bar and puts focus back where it was when the bar opened.
    /// False when that widget is gone or unmapped: hiding the focused control
    /// leaves focus wherever GTK moves it, and the caller picks a place.
    pub(super) fn close(&self) -> bool {
        if !self.is_open() {
            return true;
        }
        self.hide();
        let back = self
            .state
            .return_focus
            .borrow_mut()
            .take()
            .and_then(|w| w.upgrade());
        let restored = back
            .filter(gtk4::prelude::WidgetExt::is_mapped)
            .is_some_and(|w| w.grab_focus());
        tracing::debug!(restored, "preview: find closed");
        restored
    }

    pub(super) fn hide(&self) {
        self.set_target(None);
        self.revealer.set_reveal_child(false);
        self.revealer.set_visible(false);
    }

    pub(super) fn follow(&self, target: Target) {
        if !self.is_open() {
            return;
        }
        let same = match (&*self.state.target.borrow(), &target) {
            (Some(Target::Web(a)), Target::Web(b)) => a == b,
            (Some(Target::Pdf(a)), Target::Pdf(b)) => a.same(b),
            _ => false,
        };
        if same {
            return;
        }
        self.set_target(Some(target));
        self.search();
    }

    fn set_target(&self, target: Option<Target>) {
        self.leave_no_text();
        let probe = match &target {
            Some(Target::Pdf(pdf)) => Some(pdf.clone()),
            _ => None,
        };
        let old = self.state.target.replace(target);
        match old {
            Some(Target::Web(view)) => {
                if let Some(finder) = view.find_controller() {
                    finder.search_finish();
                }
            }
            Some(Target::Pdf(pdf)) => pdf.release(),
            None => {}
        }
        // After the old target let go: it may be the same PDF, and its clear
        // drops whoever waits for its text.
        if let Some(pdf) = probe {
            let bar = self.downgrade();
            pdf.probe_text(Rc::new(move |has_text| {
                if let Some(bar) = bar.upgrade().filter(|_| !has_text) {
                    bar.show_no_text();
                }
            }));
        }
    }

    fn show_no_text(&self) {
        if self.state.no_text.replace(true) {
            return;
        }
        let had_focus = self.entry_has_focus();
        self.entry.set_visible(false);
        self.notice.set_visible(true);
        self.prev.set_sensitive(false);
        self.next.set_sensitive(false);
        self.count.set_text("");
        if had_focus {
            self.close.grab_focus();
        }
        tracing::debug!("preview: find over a PDF without text");
    }

    fn leave_no_text(&self) {
        if !self.state.no_text.replace(false) {
            return;
        }
        let had_focus = self.close.has_focus();
        self.notice.set_visible(false);
        self.entry.set_visible(true);
        self.prev.set_sensitive(true);
        self.next.set_sensitive(true);
        if had_focus && self.is_open() {
            self.entry.grab_focus();
        }
    }

    /// Whether keyboard focus is on one of the bar's own controls.
    pub(super) fn has_focus_within(&self) -> bool {
        let focus = self.revealer.root().and_then(|r| r.focus());
        focus.is_some_and(|f| f.is_ancestor(&self.revealer))
    }

    fn entry_has_focus(&self) -> bool {
        let focus = self.entry.root().and_then(|r| r.focus());
        focus.is_some_and(|f| {
            f == *self.entry.upcast_ref::<gtk4::Widget>() || f.is_ancestor(&self.entry)
        })
    }

    fn reset_count(&self) {
        self.state.current.set(0);
        self.state.matches.set(0);
        self.state.capped.set(false);
        self.state.searching.set(false);
        self.count.set_text("");
    }

    fn search(&self) {
        if self.state.no_text.get() {
            return;
        }
        let Some(target) = self.state.target.borrow().clone() else {
            return;
        };
        let text = self.entry.text();
        self.reset_count();
        match target {
            Target::Web(view) => {
                let Some(finder) = view.find_controller() else {
                    return;
                };
                if text.is_empty() {
                    finder.search_finish();
                    return;
                }
                finder.search(&text, options(), MAX_MATCHES);
                finder.count_matches(&text, options(), MAX_MATCHES);
            }
            Target::Pdf(pdf) => {
                if text.is_empty() {
                    pdf.find_clear();
                    return;
                }
                if text.len() > super::pdf_session::wire::MAX_FIND_QUERY {
                    pdf.find_clear();
                    self.sync_count();
                    return;
                }
                self.state.searching.set(true);
                self.sync_count();
                let bar = self.downgrade();
                pdf.find(
                    &text,
                    Rc::new(move |st| {
                        if let Some(bar) = bar.upgrade() {
                            bar.on_pdf_status(st);
                        }
                    }),
                );
            }
        }
    }

    fn on_pdf_status(&self, st: FindStatus) {
        if st.no_text {
            self.show_no_text();
            return;
        }
        self.state.matches.set(
            u32::try_from(st.matches)
                .unwrap_or(u32::MAX)
                .min(MAX_MATCHES),
        );
        self.state.current.set(
            u32::try_from(st.current.unwrap_or(0))
                .unwrap_or(u32::MAX)
                .min(MAX_MATCHES),
        );
        self.state.capped.set(st.capped);
        self.state.searching.set(!st.done);
        self.sync_count();
    }

    pub(super) fn step(&self, forward: bool) {
        let target = self.state.target.borrow().clone();
        let finder = match target {
            Some(Target::Web(view)) => view.find_controller(),
            Some(Target::Pdf(pdf)) => {
                pdf.find_step(forward);
                return;
            }
            None => None,
        };
        let Some(finder) = finder else {
            return;
        };
        let n = self.state.matches.get();
        if n == 0 {
            return;
        }
        let cur = self.state.current.get().max(1);
        self.state.current.set(if forward {
            cur % n + 1
        } else {
            (cur + n - 2) % n + 1
        });
        if forward {
            finder.search_next();
        } else {
            finder.search_previous();
        }
        self.sync_count();
    }

    #[cfg(feature = "test-hooks")]
    pub(super) fn validation_state(&self) -> serde_json::Value {
        serde_json::json!({
            "open": self.is_open(),
            "current": self.state.current.get(),
            "matches": self.state.matches.get(),
            "searching": self.state.searching.get(),
            "label": self.count.text().to_string(),
            "entry": self.entry.text().to_string(),
            "entry_visible": self.entry.get_visible(),
            "notice": if self.notice.get_visible() { self.notice.text().to_string() } else { String::new() },
            "no_text": self.state.no_text.get(),
            "focus_in_bar": self.has_focus_within(),
        })
    }

    fn sync_count(&self) {
        let (n, cur) = (self.state.matches.get(), self.state.current.get());
        let searching = self.state.searching.get();
        let text = if self.entry.text().is_empty() || self.state.no_text.get() {
            String::new()
        } else if n == 0 && searching {
            crate::strings::LBL_PREVIEW_FIND_SEARCHING.to_string()
        } else if n == 0 {
            crate::strings::LBL_PREVIEW_FIND_NONE.to_string()
        } else if self.state.capped.get() {
            crate::strings::lbl_preview_find_many(MAX_MATCHES)
        } else if searching && cur == 0 {
            crate::strings::lbl_preview_find_so_far(n)
        } else if searching {
            crate::strings::lbl_preview_find_count_so_far(cur, n)
        } else {
            crate::strings::lbl_preview_find_count(cur, n)
        };
        self.count.set_text(&text);
    }
}

struct WeakFindBar {
    revealer: glib::WeakRef<gtk4::Revealer>,
    entry: glib::WeakRef<gtk4::Entry>,
    count: glib::WeakRef<gtk4::Label>,
    prev: glib::WeakRef<gtk4::Button>,
    next: glib::WeakRef<gtk4::Button>,
    close: glib::WeakRef<gtk4::Button>,
    notice: glib::WeakRef<gtk4::Label>,
    state: std::rc::Weak<State>,
}

impl WeakFindBar {
    fn upgrade(&self) -> Option<FindBar> {
        Some(FindBar {
            revealer: self.revealer.upgrade()?,
            entry: self.entry.upgrade()?,
            count: self.count.upgrade()?,
            prev: self.prev.upgrade()?,
            next: self.next.upgrade()?,
            close: self.close.upgrade()?,
            notice: self.notice.upgrade()?,
            state: self.state.upgrade()?,
        })
    }
}
