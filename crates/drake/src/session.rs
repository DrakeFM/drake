//! What Drake remembers between runs in its UI database: the layout of the
//! last window closed (its panes and tabs), the window size, and the last
//! folder. The stored forms are versioned JSON; a value Drake cannot read is
//! ignored and logged, never an error that keeps a window from opening.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// `ui_state` key of the last window's layout.
pub const LAYOUT_KEY: &str = "session_layout";
/// `ui_state` key of the window size.
pub const WINDOW_SIZE_KEY: &str = "window_size";
/// `ui_state` key of the last folder.
pub const LAST_FOLDER_KEY: &str = "last_folder";

/// The version of [`Layout`]'s stored form. A stored layout of another
/// version is ignored.
pub const LAYOUT_VERSION: u32 = 1;

/// Most tabs one stored pane holds; a stored layout with more is refused.
pub const MAX_TABS: usize = 512;

/// A path as stored: a string when it is UTF-8, its bytes otherwise, so a
/// folder with any name comes back unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredPath {
    Text(String),
    Bytes(Vec<u8>),
}

impl StoredPath {
    pub fn new(path: &Path) -> Self {
        match path.to_str() {
            Some(text) => StoredPath::Text(text.to_owned()),
            None => StoredPath::Bytes(path.as_os_str().as_bytes().to_vec()),
        }
    }

    pub fn path(&self) -> PathBuf {
        match self {
            StoredPath::Text(text) => PathBuf::from(text),
            StoredPath::Bytes(bytes) => PathBuf::from(OsString::from_vec(bytes.clone())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    Detail,
    Thumb,
}

/// One tab: its folder, its home pane and its view settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub folder: StoredPath,
    pub home: Role,
    pub view: View,
    pub flat: bool,
    pub hidden: bool,
    pub thumb_px: u32,
}

/// One shown pane: its tabs in strip order and the index of its active tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub tabs: Vec<Tab>,
    pub active: usize,
}

/// The panes and tabs of a window as it closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub version: u32,
    /// The primary pane. While the secondary is hidden or folded, the tabs
    /// whose home it is stand here, behind the primary's own.
    pub primary: Pane,
    /// The secondary pane, while it is shown.
    pub secondary: Option<Pane>,
    /// The secondary was folded for want of room and comes back once there
    /// is room again.
    pub folded: bool,
    /// The divider ratio the user set, if any.
    pub ratio: Option<f64>,
    pub focused: Role,
}

/// Why a stored layout is not used.
#[derive(Debug, PartialEq, Eq)]
pub enum Unusable {
    Unreadable(String),
    OtherVersion(u32),
    NoTabs,
    TooManyTabs(usize),
    ActiveOutside {
        pane: Role,
        active: usize,
        tabs: usize,
    },
    RelativeFolder(PathBuf),
    BadRatio,
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Unreadable(e) => write!(f, "unreadable: {e}"),
            Unusable::OtherVersion(v) => {
                write!(
                    f,
                    "stored as version {v}, this build reads {LAYOUT_VERSION}"
                )
            }
            Unusable::NoTabs => f.write_str("the primary pane has no tab"),
            Unusable::TooManyTabs(n) => write!(f, "{n} tabs in one pane, at most {MAX_TABS}"),
            Unusable::ActiveOutside { pane, active, tabs } => {
                write!(
                    f,
                    "active tab {active} of the {pane:?} pane, which has {tabs}"
                )
            }
            Unusable::RelativeFolder(p) => write!(f, "relative folder {}", p.display()),
            Unusable::BadRatio => f.write_str("a divider ratio outside 0..1"),
        }
    }
}

impl Layout {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The stored layout `text`, checked: a primary with tabs, active
    /// indices inside their panes, absolute folders, a ratio inside 0..1.
    pub fn decode(text: &str) -> Result<Self, Unusable> {
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let versioned: Versioned =
            serde_json::from_str(text).map_err(|e| Unusable::Unreadable(e.to_string()))?;
        if versioned.version != LAYOUT_VERSION {
            return Err(Unusable::OtherVersion(versioned.version));
        }
        let layout: Layout =
            serde_json::from_str(text).map_err(|e| Unusable::Unreadable(e.to_string()))?;
        layout.check()?;
        Ok(layout)
    }

    fn check(&self) -> Result<(), Unusable> {
        if self.primary.tabs.is_empty() {
            return Err(Unusable::NoTabs);
        }
        for (role, pane) in [
            (Role::Primary, Some(&self.primary)),
            (Role::Secondary, self.secondary.as_ref()),
        ] {
            let Some(pane) = pane else { continue };
            if pane.tabs.len() > MAX_TABS {
                return Err(Unusable::TooManyTabs(pane.tabs.len()));
            }
            if pane.active >= pane.tabs.len() {
                return Err(Unusable::ActiveOutside {
                    pane: role,
                    active: pane.active,
                    tabs: pane.tabs.len(),
                });
            }
            if let Some(tab) = pane.tabs.iter().find(|t| !t.folder.path().is_absolute()) {
                return Err(Unusable::RelativeFolder(tab.folder.path()));
            }
        }
        if self.ratio.is_some_and(|r| !(r > 0.0 && r < 1.0)) {
            return Err(Unusable::BadRatio);
        }
        Ok(())
    }

    /// Every tab in the order a window gets them back: the primary's, then
    /// the secondary's, which stand behind the primary's until the secondary
    /// shows.
    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.primary
            .tabs
            .iter()
            .chain(self.secondary.iter().flat_map(|p| p.tabs.iter()))
    }

    /// Whether the window should show the secondary again: it was shown, or
    /// folded with tabs whose home it is.
    pub fn wants_secondary(&self) -> bool {
        self.secondary.is_some() || (self.folded && self.tabs().any(|t| t.home == Role::Secondary))
    }

    /// The folder of the tab the window showed in its focused pane.
    pub fn shown_folder(&self) -> PathBuf {
        let pane = match (self.focused, &self.secondary) {
            (Role::Secondary, Some(secondary)) => secondary,
            _ => &self.primary,
        };
        pane.tabs
            .get(pane.active)
            .map_or_else(PathBuf::new, |t| t.folder.path())
    }
}

/// The window size as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

impl WindowSize {
    /// The smallest width and height Drake restores.
    pub const MIN: i32 = 200;
    /// The largest width and height Drake restores.
    pub const MAX: i32 = 32_768;

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The stored size `text`; `None` when unreadable or out of range.
    pub fn decode(text: &str) -> Option<Self> {
        let size: WindowSize = serde_json::from_str(text).ok()?;
        let fits = |v: i32| (Self::MIN..=Self::MAX).contains(&v);
        (fits(size.width) && fits(size.height)).then_some(size)
    }
}

/// The stored last folder `text`; `None` when unreadable or relative.
pub fn decode_folder(text: &str) -> Option<PathBuf> {
    let stored: StoredPath = serde_json::from_str(text).ok()?;
    let path = stored.path();
    path.is_absolute().then_some(path)
}

pub fn encode_folder(path: &Path) -> String {
    serde_json::to_string(&StoredPath::new(path)).unwrap_or_default()
}

/// How a window started without a path opens.
#[derive(Debug, PartialEq)]
pub enum Start {
    /// The stored layout comes back.
    Restore(Layout),
    /// One tab on this folder.
    Fresh(PathBuf),
}

/// Why a window started without a path opens as it does, for the log.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Why {
    Restored,
    RestoreOff,
    OtherWindowOpen,
    NothingStored,
    Unusable,
}

/// What a window that `drake` opens without a path shows: the stored
/// layout when tab restore is on, no other Drake window is open and a
/// usable layout is stored; otherwise one tab on the last folder, or on
/// `home` when none is stored.
pub fn decide(
    restore_on: bool,
    other_window_open: bool,
    layout: Option<Result<Layout, Unusable>>,
    last_folder: Option<PathBuf>,
    home: PathBuf,
) -> (Start, Why) {
    let why = if !restore_on {
        Why::RestoreOff
    } else if other_window_open {
        Why::OtherWindowOpen
    } else {
        match layout {
            Some(Ok(layout)) => return (Start::Restore(layout), Why::Restored),
            Some(Err(_)) => Why::Unusable,
            None => Why::NothingStored,
        }
    };
    (Start::Fresh(last_folder.unwrap_or(home)), why)
}

/// The folder a restored tab opens when its own `folder` did not probe as
/// one: the nearest ancestor that `probe` finds a readable folder, else
/// `None`. `probe` is called from the folder's parent upwards and stops at
/// the first folder that answers.
pub async fn nearest_existing<F, Fut>(folder: &Path, mut probe: F) -> Option<PathBuf>
where
    F: FnMut(PathBuf) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for ancestor in folder.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        if probe(ancestor.to_path_buf()).await {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(folder: &str, home: Role) -> Tab {
        Tab {
            folder: StoredPath::new(Path::new(folder)),
            home,
            view: View::Detail,
            flat: false,
            hidden: false,
            thumb_px: 64,
        }
    }

    fn layout() -> Layout {
        Layout {
            version: LAYOUT_VERSION,
            primary: Pane {
                tabs: vec![tab("/home/user", Role::Primary), tab("/srv", Role::Primary)],
                active: 1,
            },
            secondary: Some(Pane {
                tabs: vec![Tab {
                    view: View::Thumb,
                    hidden: true,
                    flat: true,
                    thumb_px: 128,
                    ..tab("/home/user/Pictures", Role::Secondary)
                }],
                active: 0,
            }),
            folded: false,
            ratio: Some(0.4),
            focused: Role::Secondary,
        }
    }

    #[test]
    fn a_layout_round_trips_with_every_setting() {
        let stored = layout();
        let back = Layout::decode(&stored.encode()).expect("decodes");
        assert_eq!(back, stored);
        let order: Vec<PathBuf> = back.tabs().map(|t| t.folder.path()).collect();
        assert_eq!(
            order,
            ["/home/user", "/srv", "/home/user/Pictures"].map(PathBuf::from),
            "the secondary's tabs follow the primary's"
        );
        assert_eq!(back.shown_folder(), PathBuf::from("/home/user/Pictures"));
        assert!(back.wants_secondary());
    }

    #[test]
    fn a_folder_that_is_no_utf8_comes_back_unchanged() {
        let raw = PathBuf::from(OsString::from_vec(b"/data/caf\xe9".to_vec()));
        let mut stored = layout();
        stored.primary.tabs[0].folder = StoredPath::new(&raw);
        assert!(matches!(
            stored.primary.tabs[0].folder,
            StoredPath::Bytes(_)
        ));
        let back = Layout::decode(&stored.encode()).expect("decodes");
        assert_eq!(back.primary.tabs[0].folder.path(), raw);
        assert_eq!(decode_folder(&encode_folder(&raw)), Some(raw));
    }

    #[test]
    fn a_layout_that_does_not_hold_together_is_refused() {
        let mut empty = layout();
        empty.primary.tabs.clear();
        assert_eq!(Layout::decode(&empty.encode()), Err(Unusable::NoTabs));
        let mut outside = layout();
        outside.primary.active = 2;
        assert!(matches!(
            Layout::decode(&outside.encode()),
            Err(Unusable::ActiveOutside {
                pane: Role::Primary,
                active: 2,
                tabs: 2
            })
        ));
        let mut relative = layout();
        relative.secondary = Some(Pane {
            tabs: vec![tab("rel/dir", Role::Secondary)],
            active: 0,
        });
        assert!(matches!(
            Layout::decode(&relative.encode()),
            Err(Unusable::RelativeFolder(_))
        ));
        let mut ratio = layout();
        ratio.ratio = Some(1.5);
        assert_eq!(Layout::decode(&ratio.encode()), Err(Unusable::BadRatio));
        let mut many = layout();
        many.primary.tabs = vec![tab("/x", Role::Primary); MAX_TABS + 1];
        assert_eq!(
            Layout::decode(&many.encode()),
            Err(Unusable::TooManyTabs(MAX_TABS + 1))
        );
        let mut newer = layout();
        newer.version = LAYOUT_VERSION + 1;
        assert_eq!(
            Layout::decode(&newer.encode()),
            Err(Unusable::OtherVersion(LAYOUT_VERSION + 1))
        );
        assert!(matches!(Layout::decode("{"), Err(Unusable::Unreadable(_))));
        assert!(matches!(
            Layout::decode(r#"{"version":1}"#),
            Err(Unusable::Unreadable(_))
        ));
    }

    #[test]
    fn a_folded_secondary_comes_back_only_with_tabs_of_its_own() {
        let mut folded = layout();
        let secondary = folded.secondary.take().expect("secondary");
        folded.primary.tabs.extend(secondary.tabs);
        folded.folded = true;
        folded.focused = Role::Primary;
        assert!(folded.wants_secondary());
        assert_eq!(folded.shown_folder(), PathBuf::from("/srv"));
        folded.primary.tabs.retain(|t| t.home == Role::Primary);
        assert!(!folded.wants_secondary(), "no tab waits for the secondary");
    }

    #[test]
    fn the_window_size_is_kept_within_bounds() {
        let size = WindowSize {
            width: 1300,
            height: 800,
            maximized: true,
        };
        assert_eq!(WindowSize::decode(&size.encode()), Some(size));
        for (width, height) in [(0, 800), (1300, -5), (WindowSize::MAX + 1, 800)] {
            let bad = WindowSize {
                width,
                height,
                maximized: false,
            };
            assert_eq!(WindowSize::decode(&bad.encode()), None, "{width}x{height}");
        }
        assert_eq!(WindowSize::decode("garbage"), None);
    }

    #[test]
    fn a_relative_last_folder_is_ignored() {
        assert_eq!(decode_folder(&encode_folder(Path::new("rel"))), None);
        assert_eq!(decode_folder("7"), None);
    }

    #[test]
    fn a_window_without_a_path_restores_only_when_it_may() {
        let home = PathBuf::from("/home/user");
        let last = Some(PathBuf::from("/srv/last"));
        let (start, why) = decide(true, false, Some(Ok(layout())), last.clone(), home.clone());
        assert_eq!((start, why), (Start::Restore(layout()), Why::Restored));
        let fresh_last = Start::Fresh(PathBuf::from("/srv/last"));
        assert_eq!(
            decide(false, false, Some(Ok(layout())), last.clone(), home.clone()),
            (Start::Fresh(PathBuf::from("/srv/last")), Why::RestoreOff)
        );
        assert_eq!(
            decide(true, true, Some(Ok(layout())), last.clone(), home.clone()),
            (
                Start::Fresh(PathBuf::from("/srv/last")),
                Why::OtherWindowOpen
            )
        );
        assert_eq!(
            decide(
                true,
                false,
                Some(Err(Unusable::NoTabs)),
                last.clone(),
                home.clone()
            )
            .1,
            Why::Unusable
        );
        assert_eq!(
            decide(true, false, None, last, home.clone()),
            (fresh_last, Why::NothingStored)
        );
        assert_eq!(
            decide(true, false, None, None, home.clone()),
            (Start::Fresh(home), Why::NothingStored),
            "without a last folder, home"
        );
    }

    #[test]
    fn the_nearest_existing_folder_is_searched_upwards() {
        let exists = |p: PathBuf| async move { p == Path::new("/data") || p == Path::new("/") };
        let got =
            drake_core::TOKIO.block_on(nearest_existing(Path::new("/data/gone/deeper"), exists));
        assert_eq!(got, Some(PathBuf::from("/data")));
        let none = |_: PathBuf| async { false };
        assert_eq!(
            drake_core::TOKIO.block_on(nearest_existing(Path::new("/a/b"), none)),
            None
        );
        let mut asked = Vec::new();
        let record = |p: PathBuf| {
            asked.push(p);
            async { false }
        };
        drake_core::TOKIO.block_on(nearest_existing(Path::new("/a/b/c"), record));
        assert_eq!(
            asked,
            ["/a/b", "/a", "/"].map(PathBuf::from),
            "parent first, root last"
        );
    }
}
