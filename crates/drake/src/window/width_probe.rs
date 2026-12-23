use std::cell::{Cell, RefCell};

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

/// Told the probe's new width after each allocation that changed it.
type WidthListener = Box<dyn Fn(i32)>;
/// Told the old and the new width before the probe allocates its child at a
/// changed width, so the child's size requests can follow in the same pass.
type AllocatingListener = Box<dyn Fn(i32, i32)>;

mod imp {
    use super::{glib, AllocatingListener, Cell, RefCell, WidthListener};
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    pub struct WidthProbe {
        pub width: Cell<i32>,
        /// A natural width the probe asks for instead of its child's, with
        /// no minimum: `-1` asks for the child's.
        pub natural: Cell<i32>,
        pub on_change: RefCell<Option<WidthListener>>,
        pub on_allocating: RefCell<Option<AllocatingListener>>,
    }

    impl Default for WidthProbe {
        fn default() -> Self {
            Self {
                width: Cell::new(0),
                natural: Cell::new(-1),
                on_change: RefCell::default(),
                on_allocating: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WidthProbe {
        const NAME: &'static str = "DrakeWidthProbe";
        type Type = super::WidthProbe;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for WidthProbe {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    // GTK skips `size_allocate` when a layout manager is installed.
    impl WidgetImpl for WidthProbe {
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let natural = self.natural.get();
            if orientation == gtk4::Orientation::Horizontal && natural >= 0 {
                return (0, natural, -1, -1);
            }
            match self.obj().first_child() {
                Some(child) => child.measure(orientation, for_size),
                None => (0, 0, -1, -1),
            }
        }

        // A probe is transparent to layout: its child's expand flags are
        // its own, so wrapping a widget never changes how it is packed.
        fn compute_expand(&self, hexpand: &mut bool, vexpand: &mut bool) {
            if let Some(child) = self.obj().first_child() {
                *hexpand = child.compute_expand(gtk4::Orientation::Horizontal);
                *vexpand = child.compute_expand(gtk4::Orientation::Vertical);
            }
        }

        fn request_mode(&self) -> gtk4::SizeRequestMode {
            self.obj()
                .first_child()
                .map_or(gtk4::SizeRequestMode::ConstantSize, |c| c.request_mode())
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let old = self.width.get();
            if old != width {
                if let Some(f) = self.on_allocating.borrow().as_ref() {
                    f(old, width);
                }
            }
            if let Some(child) = self.obj().first_child() {
                child.allocate(width, height, baseline, None);
            }
            if self.width.replace(width) != width {
                if let Some(f) = self.on_change.borrow().as_ref() {
                    f(width);
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct WidthProbe(ObjectSubclass<imp::WidthProbe>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl WidthProbe {
    pub fn new(child: &impl IsA<gtk4::Widget>) -> Self {
        let probe: Self = glib::Object::new();
        child.set_parent(&probe);
        probe
    }

    pub fn last_width(&self) -> i32 {
        self.imp().width.get()
    }

    /// Asks for `width` as the probe's natural width with no minimum, so a
    /// container may give it less when space runs short. `-1` asks for the
    /// child's sizes again.
    pub fn set_natural_width(&self, width: i32) {
        if self.imp().natural.replace(width) != width {
            self.queue_resize();
        }
    }

    pub fn natural_width(&self) -> i32 {
        self.imp().natural.get()
    }

    /// `f(old, new)` runs before the child is allocated at a changed width.
    pub fn connect_allocating(&self, f: impl Fn(i32, i32) + 'static) {
        *self.imp().on_allocating.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_width_changed(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_change.borrow_mut() = Some(Box::new(f));
    }
}
