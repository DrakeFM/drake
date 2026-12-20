use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::detail_row::ColumnLayout;

mod imp {
    // A GObject `imp` module shares its wrapper module's namespace.
    #[allow(clippy::wildcard_imports)]
    use super::*;

    #[derive(glib::Properties)]
    #[properties(wrapper_type = super::DetailBody)]
    pub struct DetailBody {
        #[property(override_interface = gtk4::Scrollable, get, set = Self::set_hadj, nullable)]
        pub hadjustment: RefCell<Option<gtk4::Adjustment>>,
        #[property(override_interface = gtk4::Scrollable, get, set = Self::set_vadj, nullable)]
        pub vadjustment: RefCell<Option<gtk4::Adjustment>>,
        #[property(override_interface = gtk4::Scrollable, get, set, builder(gtk4::ScrollablePolicy::Minimum))]
        pub hscroll_policy: Cell<gtk4::ScrollablePolicy>,
        #[property(override_interface = gtk4::Scrollable, get, set, builder(gtk4::ScrollablePolicy::Minimum))]
        pub vscroll_policy: Cell<gtk4::ScrollablePolicy>,
        pub header: RefCell<Option<gtk4::Widget>>,
        pub list: RefCell<Option<gtk4::ListView>>,
        pub layout: RefCell<Option<Rc<ColumnLayout>>>,
        pub hadj_handler: RefCell<Option<glib::SignalHandlerId>>,
    }

    impl Default for DetailBody {
        fn default() -> Self {
            Self {
                hadjustment: RefCell::new(None),
                vadjustment: RefCell::new(None),
                hscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                vscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                header: RefCell::new(None),
                list: RefCell::new(None),
                layout: RefCell::new(None),
                hadj_handler: RefCell::new(None),
            }
        }
    }

    impl DetailBody {
        fn set_hadj(&self, adj: Option<gtk4::Adjustment>) {
            if let (Some(old), Some(id)) =
                (self.hadjustment.borrow().as_ref(), self.hadj_handler.take())
            {
                old.disconnect(id);
            }
            if let Some(adj) = &adj {
                let weak = self.obj().downgrade();
                let id = adj.connect_value_changed(move |_| {
                    if let Some(body) = weak.upgrade() {
                        body.queue_allocate();
                    }
                });
                *self.hadj_handler.borrow_mut() = Some(id);
            }
            *self.hadjustment.borrow_mut() = adj;
            self.obj().queue_allocate();
        }

        fn set_vadj(&self, adj: Option<gtk4::Adjustment>) {
            if let Some(list) = self.list.borrow().as_ref() {
                list.set_vadjustment(adj.as_ref());
            }
            *self.vadjustment.borrow_mut() = adj;
        }

        fn header_height(&self, width: i32) -> i32 {
            self.header
                .borrow()
                .as_ref()
                .map_or(0, |h| h.measure(gtk4::Orientation::Vertical, width).1)
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DetailBody {
        const NAME: &'static str = "DrakeDetailBody";
        type Type = super::DetailBody;
        type ParentType = gtk4::Widget;
        type Interfaces = (gtk4::Scrollable,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("detailbody");
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for DetailBody {
        fn dispose(&self) {
            if let Some(h) = self.header.take() {
                h.unparent();
            }
            if let Some(l) = self.list.take() {
                l.unparent();
            }
        }
    }

    impl WidgetImpl for DetailBody {
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                let w = self.layout.borrow().as_ref().map_or(0, |l| l.total_width());
                (0, w, -1, -1)
            } else {
                let h = self.header_height(for_size);
                (h, h, -1, -1)
            }
        }

        // Scroll offsets and widget coordinates are GUI geometry well inside `f32`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let content_w = self
                .layout
                .borrow()
                .as_ref()
                .map_or(0, |l| l.total_width())
                .max(width);
            let header_h = self.header_height(content_w);
            let x = match self.hadjustment.borrow().as_ref() {
                Some(adj) => {
                    let max = f64::from((content_w - width).max(0));
                    let value = adj.value().clamp(0.0, max);
                    adj.configure(
                        value,
                        0.0,
                        f64::from(content_w),
                        f64::from(width) * 0.1,
                        f64::from(width) * 0.9,
                        f64::from(width),
                    );
                    value
                }
                None => 0.0,
            };
            let shift = |dy: i32| {
                gtk4::gsk::Transform::new()
                    .translate(&gtk4::graphene::Point::new(-x as f32, dy as f32))
            };
            if let Some(h) = self.header.borrow().as_ref() {
                h.allocate(content_w, header_h, -1, Some(shift(0)));
            }
            if let Some(l) = self.list.borrow().as_ref() {
                l.allocate(
                    content_w,
                    (height - header_h).max(0),
                    -1,
                    Some(shift(header_h)),
                );
            }
        }

        fn grab_focus(&self) -> bool {
            self.list
                .borrow()
                .as_ref()
                .is_some_and(gtk4::prelude::WidgetExt::grab_focus)
        }
    }

    impl ScrollableImpl for DetailBody {}
}

glib::wrapper! {
    pub struct DetailBody(ObjectSubclass<imp::DetailBody>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Scrollable;
}

impl DetailBody {
    pub fn new(
        header: &impl IsA<gtk4::Widget>,
        list: &gtk4::ListView,
        layout: Rc<ColumnLayout>,
    ) -> Self {
        let body: Self = glib::Object::new();
        body.set_overflow(gtk4::Overflow::Hidden);
        let imp = body.imp();
        // The window's hit tests read the first child as the header band.
        header.set_parent(&body);
        list.set_parent(&body);
        *imp.header.borrow_mut() = Some(header.clone().upcast());
        *imp.list.borrow_mut() = Some(list.clone());
        *imp.layout.borrow_mut() = Some(layout);
        body
    }

    pub fn set_header(&self, header: &impl IsA<gtk4::Widget>) {
        let imp = self.imp();
        if let Some(old) = imp.header.take() {
            old.unparent();
        }
        let first = self.first_child();
        header.insert_before(self, first.as_ref());
        *imp.header.borrow_mut() = Some(header.clone().upcast());
        self.queue_resize();
    }

    pub fn list(&self) -> gtk4::ListView {
        self.imp().list.borrow().clone().expect("body has a list")
    }
}
