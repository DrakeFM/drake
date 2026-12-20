use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub(super) struct StatusHost {
    strip: gtk4::Box,
    label: gtk4::Label,
    generation: Cell<u64>,
    cleanup: RefCell<Option<Box<dyn FnOnce()>>>,
}

#[derive(Clone)]
pub struct PreviewStatus {
    host: Weak<StatusHost>,
    generation: u64,
}

impl StatusHost {
    pub(super) fn new() -> Rc<Self> {
        let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        strip.add_css_class("bottom-strip");
        let label = gtk4::Label::new(None);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_single_line_mode(true);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let host = Rc::new(Self {
            strip,
            label,
            generation: Cell::new(0),
            cleanup: RefCell::new(None),
        });
        #[cfg(feature = "test-hooks")]
        {
            crate::window::lifecycle::component("status-host", &host.strip);
            let any: Rc<dyn std::any::Any> = host.clone();
            crate::window::lifecycle::component_rc("status-host-state", Rc::downgrade(&any));
        }
        host
    }

    #[cfg(feature = "git")]
    pub(super) fn writer(self: &Rc<Self>) -> PreviewStatus {
        PreviewStatus {
            host: Rc::downgrade(self),
            generation: self.generation.get(),
        }
    }

    pub(super) fn strip(&self) -> &gtk4::Box {
        &self.strip
    }

    pub(super) fn begin(self: &Rc<Self>) -> PreviewStatus {
        self.generation.set(self.generation.get().wrapping_add(1));
        let cleanup = self.cleanup.borrow_mut().take();
        if let Some(cleanup) = cleanup {
            cleanup();
        }
        while let Some(child) = self.strip.first_child() {
            self.strip.remove(&child);
        }
        self.label.set_text("");
        self.label.set_tooltip_text(None);
        PreviewStatus {
            host: Rc::downgrade(self),
            generation: self.generation.get(),
        }
    }
}

impl Drop for StatusHost {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.get_mut().take() {
            cleanup();
        }
    }
}

impl PreviewStatus {
    pub fn on_end(&self, cleanup: impl FnOnce() + 'static) {
        if let Some(host) = self.host() {
            let previous = host.cleanup.replace(Some(Box::new(cleanup)));
            if let Some(previous) = previous {
                previous();
            }
        } else {
            cleanup();
        }
    }

    fn host(&self) -> Option<Rc<StatusHost>> {
        self.host
            .upgrade()
            .filter(|h| h.generation.get() == self.generation)
    }

    pub fn is_current(&self) -> bool {
        self.host().is_some()
    }

    pub fn set_text(&self, text: &str) {
        if let Some(host) = self.host() {
            if host.label.parent().is_none() {
                host.strip.append(&host.label);
            }
            if host.label.text() != text {
                host.label.set_text(text);
                host.label.set_tooltip_text(Some(text));
            }
        }
    }

    pub fn set_widget(&self, widget: &impl IsA<gtk4::Widget>) {
        if let Some(host) = self.host() {
            while let Some(child) = host.strip.first_child() {
                host.strip.remove(&child);
            }
            host.strip.append(widget);
        }
    }

    #[cfg(feature = "git")]
    pub fn set_diff(&self, added: u32, removed: u32) {
        self.set_text(&format!("+{added} −{removed}"));
        if let Some(host) = self.host() {
            host.label
                .set_markup(&crate::strings::msg_diff_stat(added, removed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display; run separately with --ignored"]
    fn replaced_status_cannot_update_or_retain_the_strip() {
        gtk4::init().unwrap();
        let host = StatusHost::new();
        let old = host.begin();
        let stops = Rc::new(Cell::new(0));
        let count = stops.clone();
        old.on_end(move || count.set(count.get() + 1));
        old.set_text("old file");
        let new = host.begin();
        assert_eq!(stops.get(), 1);
        let count = stops.clone();
        new.on_end(move || count.set(count.get() + 1));
        new.set_text("new file");
        old.set_text("late result");
        old.set_widget(&gtk4::Button::with_label("old transport"));
        assert_eq!(host.label.text(), "new file");
        assert_eq!(host.strip.first_child(), Some(host.label.clone().upcast()));
        assert_eq!(host.strip.last_child(), host.strip.first_child());
        assert!(!old.is_current());
        assert!(new.is_current());
        let weak = Rc::downgrade(&host);
        drop(host);
        assert_eq!(stops.get(), 2);
        let count = stops.clone();
        old.on_end(move || count.set(count.get() + 1));
        assert_eq!(stops.get(), 3);
        assert!(weak.upgrade().is_none());
        assert!(!new.is_current());
        new.set_text("after teardown");
    }
}
