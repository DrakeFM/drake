use glib::prelude::*;
use glib::subclass::prelude::*;
use glib::Properties;
use std::cell::RefCell;

#[derive(Properties, Default)]
#[properties(wrapper_type = super::FileEntry)]
pub struct FileEntry {
    #[property(get, set)]
    pub name: RefCell<String>,
    #[property(get, set)]
    pub size: RefCell<u64>,
    #[property(get, set)]
    pub mtime: RefCell<i64>,
    #[property(get, set)]
    pub mime_type: RefCell<String>,
    #[property(get, set)]
    pub type_text: RefCell<String>,
    #[property(get, set)]
    pub is_dir: RefCell<bool>,
    pub hit_rank: std::cell::Cell<u32>,
    #[property(get, set)]
    pub link: std::cell::Cell<u32>,
    pub link_mime: RefCell<String>,
    pub link_type_text: RefCell<String>,
    pub link_size: std::cell::Cell<Option<u64>>,
    pub link_tried: std::cell::Cell<bool>,
    #[property(get, set)]
    pub size_text: RefCell<String>,
    #[property(get, set)]
    pub mtime_text: RefCell<String>,
    #[property(get, set)]
    pub info: RefCell<String>,
    #[property(get, set)]
    pub access_text: RefCell<String>,
    #[property(get, set)]
    pub git_symbol: RefCell<String>,
    #[property(get, set)]
    pub cut: RefCell<bool>,
    #[property(get, set)]
    pub pinned: RefCell<bool>,
    #[property(get, set)]
    pub rel_dir: RefCell<String>,
    #[property(get)]
    pub sort_key: RefCell<String>,
    #[property(get)]
    pub folder_key: RefCell<String>,
    pub path: RefCell<std::path::PathBuf>,
    pub meta_loaded: std::cell::Cell<bool>,
    pub info_bound: std::cell::Cell<u32>,
    pub info_key: std::cell::Cell<crate::model::file_info::InfoKey>,
    pub is_dot: std::cell::Cell<bool>,
    #[property(get, set, nullable)]
    pub thumbnail: RefCell<Option<gdk4::Texture>>,
}

#[glib::object_subclass]
impl ObjectSubclass for FileEntry {
    const NAME: &'static str = "DrakeFileEntry";
    type Type = super::FileEntry;
}

impl ObjectImpl for FileEntry {
    fn properties() -> &'static [glib::ParamSpec] {
        Self::derived_properties()
    }
    fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        self.derived_property(id, pspec)
    }
    fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
        self.derived_set_property(id, value, pspec);
    }
}
