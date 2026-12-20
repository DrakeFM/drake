use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;

/// A tiny minimum lets GTK finish the old-size layout pass before resizing the
/// popover to the new page; external scrollbars are not drawn.
fn size_as_natural(page: &gtk4::Widget) -> gtk4::Widget {
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::External);
    scroll.set_propagate_natural_width(true);
    scroll.set_propagate_natural_height(true);
    scroll.set_has_frame(false);
    scroll.set_child(Some(page));
    scroll.upcast()
}

#[derive(Clone)]
pub struct Pages {
    stack: gtk4::Stack,
    names: Rc<RefCell<Vec<String>>>,
}

impl Pages {
    pub fn new(root: &gtk4::Widget) -> Self {
        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_transition_duration(0);
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);
        stack.connect_visible_child_name_notify(|s| {
            tracing::debug!(page = ?s.visible_child_name(), "pages: visible page changed");
        });
        stack.add_named(&size_as_natural(root), Some("p0"));
        stack.set_visible_child_name("p0");
        Pages {
            stack,
            names: Rc::new(RefCell::new(vec!["p0".to_string()])),
        }
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.stack.clone().upcast()
    }

    /// Add pages before showing the popover; changing its child tree while shown
    /// recreates its surface and closes it.
    pub fn add_page(&self, name: &str, page: &gtk4::Widget) {
        self.stack.add_named(&size_as_natural(page), Some(name));
    }

    pub fn navigate(&self, name: &str) {
        if self.stack.child_by_name(name).is_none() {
            tracing::warn!(page = name, "pages: navigate to unknown page — ignored");
            return;
        }
        self.names.borrow_mut().push(name.to_string());
        self.stack
            .set_visible_child_full(name, gtk4::StackTransitionType::None);
    }

    pub fn pop(&self) {
        let mut names = self.names.borrow_mut();
        if names.len() < 2 {
            return;
        }
        names.pop();
        let back_to = names.last().unwrap().clone();
        drop(names);
        self.stack
            .set_visible_child_full(&back_to, gtk4::StackTransitionType::None);
    }

    pub fn has_page(&self, name: &str) -> bool {
        self.stack.child_by_name(name).is_some()
    }

    pub fn can_pop(&self) -> bool {
        self.names.borrow().len() >= 2
    }
}
