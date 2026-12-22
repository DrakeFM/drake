use std::cell::{Cell, RefCell};

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

/// Told the probe's new width after each allocation that changed it.
type WidthListener = Box<dyn Fn(i32)>;

mod imp {
    use super::{glib, Cell, RefCell, WidthListener};
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    #[derive(Default)]
    pub struct WidthProbe {
        pub width: Cell<i32>,
        pub on_change: RefCell<Option<WidthListener>>,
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

    pub fn connect_width_changed(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_change.borrow_mut() = Some(Box::new(f));
    }
}
