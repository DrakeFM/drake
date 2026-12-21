use std::cell::RefCell;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;

pub(crate) trait KeyTarget {
    fn run(&self, action: &str) -> Option<bool>;

    fn permitted(&self) -> Vec<&str> {
        Vec::new()
    }

    fn has_completion(&self) -> bool {
        false
    }

    fn type_ahead(&self, _c: char) -> bool {
        false
    }
}

type Registered = (glib::WeakRef<gtk4::Widget>, Rc<dyn KeyTarget>);

thread_local! {
    static TARGETS: RefCell<Vec<Registered>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn register(widget: &impl IsA<gtk4::Widget>, target: Rc<dyn KeyTarget>) {
    TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        t.retain(|(w, _)| w.upgrade().is_some());
        t.push((widget.as_ref().downgrade(), target));
    });
}

pub(crate) fn around(focus: &gtk4::Widget) -> Vec<Rc<dyn KeyTarget>> {
    TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        // A closed popup's target goes with its widget, not with the next popup.
        t.retain(|(w, _)| w.upgrade().is_some());
        let mut out = Vec::new();
        let mut w = Some(focus.clone());
        while let Some(widget) = w {
            out.extend(
                t.iter()
                    .filter(|(r, _)| r.upgrade().is_some_and(|r| r == widget))
                    .map(|(_, k)| k.clone()),
            );
            w = widget.parent();
        }
        out
    })
}
