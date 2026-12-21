use std::path::PathBuf;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

pub struct Crumb {
    pub button: gtk4::Button,
    pub sep: Option<gtk4::Label>,
    pub label: String,
    pub target: PathBuf,
}

type OverflowFn = Box<dyn Fn(&gtk4::Button, Vec<(String, PathBuf)>)>;

mod imp {
    use super::{crumb_px, glib, nat_px, Crumb, OverflowFn};
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    #[derive(Default)]
    pub struct CrumbStrip {
        pub overflow: RefCell<Option<gtk4::Button>>,
        pub crumbs: RefCell<Vec<Crumb>>,
        pub tail: RefCell<Vec<gtk4::Widget>>,
        pub hidden: Cell<usize>,
        pub on_overflow: RefCell<Option<OverflowFn>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CrumbStrip {
        const NAME: &'static str = "DrakeCrumbStrip";
        type Type = super::CrumbStrip;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for CrumbStrip {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let overflow = gtk4::Button::with_label("…");
            overflow.set_focusable(false);
            overflow.add_css_class("path-btn");
            overflow.add_css_class("path-overflow");
            overflow.set_tooltip_text(Some(crate::strings::TIP_PATH_OVERFLOW));
            overflow.set_child_visible(false);
            let strip = obj.downgrade();
            overflow.connect_clicked(move |btn| {
                let Some(strip) = strip.upgrade() else { return };
                let imp = strip.imp();
                let crumbs = imp.crumbs.borrow();
                // `hidden` comes from the last allocation; new crumbs may be fewer.
                let shown_from = imp.hidden.get().min(crumbs.len());
                let hidden: Vec<(String, PathBuf)> = crumbs[..shown_from]
                    .iter()
                    .map(|c| (c.label.clone(), c.target.clone()))
                    .collect();
                drop(crumbs);
                tracing::debug!(n = hidden.len(), "path_bar: overflow opened");
                let cb = imp.on_overflow.borrow();
                if let Some(f) = cb.as_ref() {
                    f(btn, hidden);
                }
            });
            overflow.set_parent(&*obj);
            *self.overflow.borrow_mut() = Some(overflow);
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for CrumbStrip {
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let crumbs = self.crumbs.borrow();
            let tail = self.tail.borrow();
            if orientation == gtk4::Orientation::Vertical {
                let (mut min, mut nat) = (0, 0);
                let mut child = self.obj().first_child();
                while let Some(c) = child {
                    let (m, n, _, _) = c.measure(orientation, -1);
                    min = min.max(m);
                    nat = nat.max(n);
                    child = c.next_sibling();
                }
                return (min, nat, -1, -1);
            }
            let _ = for_size;
            let natural: i32 =
                crumbs.iter().map(crumb_px).sum::<i32>() + tail.iter().map(nat_px).sum::<i32>();
            let min = match crumbs.last() {
                None => 0,
                Some(last) if crumbs.len() == 1 => crumb_px(last),
                Some(last) => self.overflow.borrow().as_ref().map_or(0, nat_px) + crumb_px(last),
            };
            (min, natural.max(min), -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let crumbs = self.crumbs.borrow();
            let tail = self.tail.borrow();
            let Some(overflow) = self.overflow.borrow().clone() else {
                return;
            };
            let n = crumbs.len();
            let total: i32 = crumbs.iter().map(crumb_px).sum();
            // Keep the current crumb visible while fitting ancestors backward.
            let first = if total <= width || n == 0 {
                0
            } else {
                let avail = width - nat_px(&overflow);
                let mut first = n - 1;
                let mut used = crumb_px(&crumbs[first]);
                while first > 0 && used + crumb_px(&crumbs[first - 1]) <= avail {
                    first -= 1;
                    used += crumb_px(&crumbs[first]);
                }
                first
            };
            if self.hidden.replace(first) != first {
                tracing::debug!(hidden = first, of = n, width, "path_bar: crumbs collapsed");
            }

            let mut x = 0;
            let place = |w: &gtk4::Widget, x: &mut i32, px: i32| {
                w.set_child_visible(true);
                w.size_allocate(&gtk4::Allocation::new(*x, 0, px, height), -1);
                *x += px;
            };
            overflow.set_child_visible(first > 0);
            if first > 0 {
                place(overflow.upcast_ref(), &mut x, nat_px(&overflow));
            }
            for (i, c) in crumbs.iter().enumerate() {
                let shown = i >= first;
                if !shown {
                    c.button.set_child_visible(false);
                    if let Some(sep) = &c.sep {
                        sep.set_child_visible(false);
                    }
                    continue;
                }
                place(c.button.upcast_ref(), &mut x, nat_px(&c.button));
                if let Some(sep) = &c.sep {
                    place(sep.upcast_ref(), &mut x, nat_px(sep));
                }
            }
            let left = width - x;
            let tail_min: i32 = tail
                .iter()
                .map(|w| w.measure(gtk4::Orientation::Horizontal, -1).0)
                .sum();
            if tail.is_empty() || left < tail_min {
                for w in tail.iter() {
                    w.set_child_visible(false);
                }
                return;
            }
            let mut room = left;
            let last = tail.len() - 1;
            for (i, w) in tail.iter().enumerate() {
                let (min, nat, _, _) = w.measure(gtk4::Orientation::Horizontal, -1);
                let rest_min: i32 = tail[i + 1..]
                    .iter()
                    .map(|t| t.measure(gtk4::Orientation::Horizontal, -1).0)
                    .sum();
                let px = if i == last {
                    room.min(nat)
                } else {
                    nat.min(room - rest_min).max(min)
                };
                place(w, &mut x, px);
                room -= px;
            }
        }
    }
}

fn nat_px(w: &impl IsA<gtk4::Widget>) -> i32 {
    w.measure(gtk4::Orientation::Horizontal, -1).1
}

fn crumb_px(c: &Crumb) -> i32 {
    nat_px(&c.button) + c.sep.as_ref().map_or(0, nat_px)
}

glib::wrapper! {
    pub struct CrumbStrip(ObjectSubclass<imp::CrumbStrip>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl CrumbStrip {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_crumbs(&self, crumbs: Vec<Crumb>, tail: Vec<gtk4::Widget>) {
        let imp = self.imp();
        for c in imp.crumbs.borrow_mut().drain(..) {
            c.button.unparent();
            if let Some(sep) = c.sep {
                sep.unparent();
            }
        }
        for w in imp.tail.borrow_mut().drain(..) {
            w.unparent();
        }
        for c in &crumbs {
            c.button.set_parent(self);
            if let Some(sep) = &c.sep {
                sep.set_parent(self);
            }
        }
        for w in &tail {
            w.set_parent(self);
        }
        *imp.crumbs.borrow_mut() = crumbs;
        *imp.tail.borrow_mut() = tail;
        self.queue_resize();
    }

    pub fn connect_overflow(&self, f: impl Fn(&gtk4::Button, Vec<(String, PathBuf)>) + 'static) {
        *self.imp().on_overflow.borrow_mut() = Some(Box::new(f));
    }
}
