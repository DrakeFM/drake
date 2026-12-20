use std::cell::RefCell;
use std::path::{Path, PathBuf};

use gtk4::glib;
use gtk4::subclass::prelude::*;

mod imp {
    // A GObject `imp` module shares its wrapper module's namespace.
    #[allow(clippy::wildcard_imports)]
    use super::*;

    #[derive(Default)]
    pub struct DrakeRow {
        pub path: RefCell<Option<PathBuf>>,
        pub cut_binding: RefCell<Option<glib::Binding>>,
        pub(crate) thumb_request: RefCell<Option<crate::model::dir_model::ThumbnailRequest>>,
        pub thumb_signal: RefCell<Option<glib::SignalHandlerId>>,
        pub link_signal: RefCell<Option<glib::SignalHandlerId>>,
        pub pinned_signal: RefCell<
            Option<(
                glib::WeakRef<crate::model::FileEntry>,
                glib::SignalHandlerId,
            )>,
        >,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DrakeRow {
        const NAME: &'static str = "DrakeRow";
        type Type = super::DrakeRow;
        type ParentType = gtk4::Box;
    }
    impl ObjectImpl for DrakeRow {}
    impl WidgetImpl for DrakeRow {}
    impl BoxImpl for DrakeRow {}

    #[derive(Default)]
    pub struct DrakeSidebarRow {
        pub path: RefCell<Option<PathBuf>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DrakeSidebarRow {
        const NAME: &'static str = "DrakeSidebarRow";
        type Type = super::DrakeSidebarRow;
        type ParentType = gtk4::ListBoxRow;
    }
    impl ObjectImpl for DrakeSidebarRow {}
    impl WidgetImpl for DrakeSidebarRow {}
    impl ListBoxRowImpl for DrakeSidebarRow {}
}

glib::wrapper! {
    pub struct DrakeRow(ObjectSubclass<imp::DrakeRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

glib::wrapper! {
    pub struct DrakeSidebarRow(ObjectSubclass<imp::DrakeSidebarRow>)
        @extends gtk4::ListBoxRow, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Actionable;
}

impl DrakeRow {
    pub fn new(orientation: gtk4::Orientation, spacing: i32) -> Self {
        glib::Object::builder()
            .property("orientation", orientation)
            .property("spacing", spacing)
            .build()
    }

    pub fn set_row_path(&self, path: &Path) {
        self.imp().path.replace(Some(path.to_path_buf()));
    }

    pub fn row_path(&self) -> Option<PathBuf> {
        self.imp().path.borrow().clone()
    }

    pub fn set_cut_binding(&self, binding: glib::Binding) {
        if let Some(old) = self.imp().cut_binding.replace(Some(binding)) {
            old.unbind();
        }
    }

    pub fn take_cut_binding(&self) -> Option<glib::Binding> {
        self.imp().cut_binding.take()
    }

    pub(crate) fn set_thumb_request(
        &self,
        request: Option<crate::model::dir_model::ThumbnailRequest>,
    ) {
        self.imp().thumb_request.replace(request);
    }

    pub fn set_thumb_signal(&self, id: glib::SignalHandlerId) {
        self.imp().thumb_signal.replace(Some(id));
    }

    pub fn take_thumb_signal(&self) -> Option<glib::SignalHandlerId> {
        self.imp().thumb_signal.take()
    }

    pub fn set_link_signal(&self, id: glib::SignalHandlerId) {
        self.imp().link_signal.replace(Some(id));
    }

    pub fn take_link_signal(&self) -> Option<glib::SignalHandlerId> {
        self.imp().link_signal.take()
    }

    pub fn set_pinned_signal(&self, entry: &crate::model::FileEntry, id: glib::SignalHandlerId) {
        use gtk4::prelude::ObjectExt;
        self.imp()
            .pinned_signal
            .replace(Some((entry.downgrade(), id)));
    }

    pub fn take_pinned_signal(
        &self,
    ) -> Option<(
        glib::WeakRef<crate::model::FileEntry>,
        glib::SignalHandlerId,
    )> {
        self.imp().pinned_signal.take()
    }
}

impl Default for DrakeSidebarRow {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl DrakeSidebarRow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_row_path(&self, path: &Path) {
        self.imp().path.replace(Some(path.to_path_buf()));
    }

    pub fn row_path(&self) -> Option<PathBuf> {
        self.imp().path.borrow().clone()
    }
}
