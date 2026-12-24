#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeId(pub(crate) u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActionId(pub(crate) u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModeId(pub(crate) u8);

impl ModeId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

// Each flag is an independent per-mode switch read from the catalogue table.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModePolicy {
    pub first_arrow: FirstArrow,
    pub printables: Printables,
    pub type_ahead_selects: bool,
    pub shift_click_bulk: bool,
    pub cursor_frame: bool,
    pub indicate_always: bool,
    pub target_marks: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Printables {
    TypeAhead,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstArrow {
    First,
    FromFirst,
}

#[derive(Debug)]
pub struct ModeDef {
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub defaults: &'static str,
    pub policy: ModePolicy,
    pub indicator: &'static str,
}

#[derive(Debug)]
pub struct TransitionDef {
    pub from: &'static str,
    pub to: &'static str,
    pub action: &'static str,
}

#[derive(Debug)]
pub struct ScopeDef {
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub modal: bool,
    pub field: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Press,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub trigger: Trigger,
    pub repeat: bool,
}

pub const PRESS: Timing = Timing {
    trigger: Trigger::Press,
    repeat: true,
};
pub const ONCE: Timing = Timing {
    trigger: Trigger::Press,
    repeat: false,
};
pub const RELEASE: Timing = Timing {
    trigger: Trigger::Release,
    repeat: false,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Implemented,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Action,
    Alias(&'static str),
    Printable,
}

impl Kind {
    pub fn accepts_character(self, character: Option<char>) -> bool {
        match self {
            Self::Action => character.is_none(),
            Self::Printable => character.is_some_and(|c| !c.is_control() && !c.is_whitespace()),
            Self::Alias(_) => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionDef {
    pub name: &'static str,
    pub offered: &'static [&'static str],
    pub timing: Timing,
    pub holder: Option<&'static str>,
    pub kind: Kind,
    pub status: Status,
    pub legacy: Option<&'static str>,
}

// Each flag is an independent observation of the focused text field.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FieldFacts {
    pub selection: bool,
    pub caret_at_end: bool,
    pub completion: bool,
    pub inline: bool,
    pub empty: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct When {
    pub selection: Option<bool>,
    pub caret_at_end: Option<bool>,
    pub completion: Option<bool>,
    pub inline: Option<bool>,
    pub empty: Option<bool>,
}

impl When {
    pub const ALWAYS: When = When {
        selection: None,
        caret_at_end: None,
        completion: None,
        inline: None,
        empty: None,
    };

    pub fn matches(&self, f: &FieldFacts) -> bool {
        let ok = |want: Option<bool>, have: bool| want.is_none_or(|w| w == have);
        ok(self.selection, f.selection)
            && ok(self.caret_at_end, f.caret_at_end)
            && ok(self.completion, f.completion)
            && ok(self.inline, f.inline)
            && ok(self.empty, f.empty)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Gtk,
    Drake,
}

#[derive(Debug, Clone, Copy)]
pub enum ModMatch {
    Exact(super::Mods),
    Any,
}

#[derive(Debug)]
pub struct FieldEntry {
    pub scopes: &'static [&'static str],
    pub key: &'static str,
    pub mods: ModMatch,
    pub when: When,
    pub owner: Owner,
    pub action: Option<&'static str>,
    pub confined: bool,
}

#[derive(Debug)]
pub struct Catalogue {
    pub scopes: &'static [ScopeDef],
    pub actions: &'static [ActionDef],
    pub fields: &'static [FieldEntry],
    pub native: &'static [NativeRoute],
    pub defaults: &'static str,
    pub modes: &'static [ModeDef],
    pub transitions: &'static [TransitionDef],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WidgetClass {
    #[default]
    Other,
    ListItem,
    Button,
    ListBoxRow,
    Range,
    Document,
    Popover,
}

#[derive(Debug)]
pub struct NativeRoute {
    pub scopes: &'static [&'static str],
    pub widget: WidgetClass,
    pub key: &'static str,
    pub mods: ModMatch,
    pub action: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    Unknown,
    NotAvailable,
}

impl Catalogue {
    pub const ROOT: ScopeId = ScopeId(0);

    pub fn scope(&self, name: &str) -> Option<ScopeId> {
        self.scopes
            .iter()
            .position(|s| s.name == name)
            .and_then(|i| u8::try_from(i).ok())
            .map(ScopeId)
    }

    pub fn scope_def(&self, id: ScopeId) -> &ScopeDef {
        &self.scopes[id.0 as usize]
    }

    pub fn parent(&self, id: ScopeId) -> Option<ScopeId> {
        self.scope_def(id).parent.and_then(|p| self.scope(p))
    }

    pub fn chain(&self, id: ScopeId) -> Vec<ScopeId> {
        let mut out = vec![id];
        let mut cur = id;
        while let Some(p) = self.parent(cur) {
            out.push(p);
            cur = p;
        }
        out
    }

    pub fn in_modal(&self, id: ScopeId) -> bool {
        self.chain(id).iter().any(|s| self.scope_def(*s).modal)
    }

    pub fn child(&self, parent: ScopeId, local: &str) -> Option<ScopeId> {
        let p = self.scope_def(parent).name;
        let name = if p.is_empty() {
            local.to_string()
        } else {
            format!("{p}.{local}")
        };
        self.scope(&name)
            .filter(|c| self.parent(*c) == Some(parent))
    }

    pub fn action(&self, name: &str) -> Result<ActionId, NameError> {
        let i = self
            .actions
            .iter()
            .position(|a| a.name == name)
            .ok_or(NameError::Unknown)?;
        let id = u16::try_from(i).map_err(|_| NameError::Unknown)?;
        match self.actions[i].status {
            Status::Implemented => Ok(ActionId(id)),
            Status::Unavailable => Err(NameError::NotAvailable),
        }
    }

    pub(crate) fn declared(&self, name: &str) -> Option<ActionId> {
        self.actions
            .iter()
            .position(|a| a.name == name)
            .and_then(|i| u16::try_from(i).ok())
            .map(ActionId)
    }

    pub fn action_def(&self, id: ActionId) -> &ActionDef {
        &self.actions[id.0 as usize]
    }

    pub fn ids(&self) -> impl Iterator<Item = ActionId> + '_ {
        (0..self.actions.len()).map_while(|i| u16::try_from(i).ok().map(ActionId))
    }

    pub fn implemented(&self, id: ActionId) -> bool {
        matches!(self.action_def(id).status, Status::Implemented)
    }

    pub fn is_family(&self, name: &str) -> bool {
        self.actions.iter().any(|a| {
            a.name.len() > name.len()
                && a.name.starts_with(name)
                && a.name.as_bytes()[name.len()] == b'.'
        })
    }

    pub fn offered_at(&self, id: ActionId, scope: ScopeId) -> bool {
        let name = self.scope_def(scope).name;
        self.action_def(id).offered.contains(&name)
    }

    pub fn mode(&self, name: &str) -> Option<ModeId> {
        self.modes
            .iter()
            .position(|m| m.name == name)
            .and_then(|i| u8::try_from(i).ok())
            .map(ModeId)
    }

    pub fn mode_def(&self, id: ModeId) -> &ModeDef {
        &self.modes[id.0 as usize]
    }

    pub fn mode_ids(&self) -> impl Iterator<Item = ModeId> + '_ {
        (0..self.modes.len()).map_while(|i| u8::try_from(i).ok().map(ModeId))
    }

    pub fn first_mode(&self) -> Option<ModeId> {
        self.mode_ids().next()
    }

    pub fn mode_chain(&self, id: ModeId) -> Vec<ModeId> {
        let mut out = vec![id];
        let mut cur = id;
        while out.len() < self.modes.len() {
            let Some(p) = self.mode_def(cur).parent.and_then(|p| self.mode(p)) else {
                break;
            };
            if out.contains(&p) {
                break;
            }
            out.push(p);
            cur = p;
        }
        out
    }

    pub fn transition(&self, from: ModeId, action: ActionId) -> Option<ModeId> {
        let from = self.mode_def(from).name;
        let name = self.action_def(action).name;
        self.transitions
            .iter()
            .find(|t| t.from == from && t.action == name)
            .and_then(|t| self.mode(t.to))
    }

    pub fn is_transition(&self, action: ActionId) -> bool {
        let name = self.action_def(action).name;
        self.transitions.iter().any(|t| t.action == name)
    }

    pub fn transitions_from(&self, from: ModeId) -> impl Iterator<Item = ActionId> + '_ {
        let name = self.mode_def(from).name;
        self.transitions
            .iter()
            .filter(move |t| t.from == name)
            .filter_map(|t| self.declared(t.action))
    }
}

pub(crate) fn family_chain(name: &str) -> impl Iterator<Item = &str> {
    let mut next = Some(name);
    std::iter::from_fn(move || {
        let cur = next?;
        next = cur.rfind('.').map(|i| &cur[..i]);
        Some(cur)
    })
}

pub(crate) fn depth(name: &str) -> usize {
    name.split('.').count()
}

const fn scope(name: &'static str, parent: &'static str) -> ScopeDef {
    ScopeDef {
        name,
        parent: Some(parent),
        modal: false,
        field: false,
    }
}
const fn field(name: &'static str, parent: &'static str) -> ScopeDef {
    ScopeDef {
        field: true,
        ..scope(name, parent)
    }
}
const fn modal(name: &'static str) -> ScopeDef {
    ScopeDef {
        modal: true,
        ..scope(name, "")
    }
}

const SCOPES: &[ScopeDef] = &[
    ScopeDef {
        name: "",
        parent: None,
        modal: false,
        field: false,
    },
    scope("file-view", ""),
    scope("file-view.headers", "file-view"),
    scope("tab-strip", ""),
    field("file-view.rename", "file-view"),
    scope("preview", ""),
    field("preview.find", "preview"),
    scope("sidebar", ""),
    scope("header", ""),
    field("path-bar", ""),
    modal("popup"),
    field("popup.field", "popup"),
    scope("popup.link", "popup"),
    field("popup.link.target", "popup.link"),
    modal("menu"),
    scope("menu.picker", "menu"),
    field("menu.picker.filter", "menu.picker"),
    modal("picker"),
    field("picker.filter", "picker"),
    field("search-line", ""),
];

const fn act(name: &'static str, offered: &'static [&'static str]) -> ActionDef {
    ActionDef {
        name,
        offered,
        timing: PRESS,
        holder: None,
        kind: Kind::Action,
        status: Status::Implemented,
        legacy: None,
    }
}
const fn reg(
    name: &'static str,
    offered: &'static [&'static str],
    legacy: &'static str,
) -> ActionDef {
    ActionDef {
        legacy: Some(legacy),
        ..act(name, offered)
    }
}
const fn alias(name: &'static str, arrow: &'static str, legacy: &'static str) -> ActionDef {
    ActionDef {
        kind: Kind::Alias(arrow),
        ..reg(name, WINDOW, legacy)
    }
}

const WINDOW: &[&str] = &[""];
const FILE_VIEW: &[&str] = &["file-view"];
const COMPLETION_FIELDS: &[&str] = &["path-bar", "popup.link.target"];
const PICKER_FIELDS: &[&str] = &["picker.filter", "menu.picker.filter"];
const ALL_FIELDS: &[&str] = &[
    "file-view.rename",
    "preview.find",
    "path-bar",
    "popup.field",
    "popup.link.target",
    "menu.picker.filter",
    "picker.filter",
    "search-line",
];

const ACTIONS: &[ActionDef] = &[
    // Recursive-mode edges precede shared bindings at equal depth; empty-line Enter must precede hit confirmation.
    act("mode.search-recursive", WINDOW),
    act("mode.recursive-search", WINDOW),
    act("mode.recursive-flat", WINDOW),
    act("mode.recursive-confirm.folder", WINDOW),
    act("mode.recursive-confirm.file", WINDOW),
    act("mode.recursive-confirm", WINDOW),
    act("mode.recursive-open.file", WINDOW),
    act("mode.recursive-cancel", WINDOW),
    reg("history.undo", WINDOW, "undo"),
    reg("history.redo", WINDOW, "redo"),
    reg("path-bar.edit", WINDOW, "location-bar"),
    reg("view.hidden", WINDOW, "toggle-hidden"),
    reg("view.flat", WINDOW, "toggle-flat"),
    reg("nav.back", WINDOW, "go-back"),
    reg("nav.forward", WINDOW, "go-forward"),
    reg("nav.up", WINDOW, "go-up"),
    reg("file.rename", WINDOW, "rename"),
    reg("view.refresh", WINDOW, "refresh"),
    reg("file.trash", WINDOW, "trash"),
    reg("file.delete", FILE_VIEW, "delete-permanently"),
    act("link.edit", FILE_VIEW),
    reg("copy", WINDOW, "copy"),
    reg("cut", WINDOW, "cut"),
    reg("paste", WINDOW, "paste"),
    ActionDef {
        timing: ONCE,
        ..reg("view.mode", WINDOW, "toggle-view")
    },
    ActionDef {
        timing: RELEASE,
        ..reg("preview.toggle", WINDOW, "toggle-preview")
    },
    reg("preview.theater", WINDOW, "toggle-theater"),
    reg("find", WINDOW, "find"),
    reg("menu.context", &["file-view", "sidebar"], "context-menu"),
    reg("region.next", WINDOW, "next-region"),
    reg("region.previous", WINDOW, "previous-region"),
    reg("region.up", WINDOW, "region-up"),
    reg("region.down", WINDOW, "region-down"),
    reg("region.left", WINDOW, "region-left"),
    reg("region.right", WINDOW, "region-right"),
    act("tab.new", WINDOW),
    ActionDef {
        timing: ONCE,
        ..act("tab.close", WINDOW)
    },
    ActionDef {
        timing: ONCE,
        ..act("tab.reopen", WINDOW)
    },
    act("tab.next", WINDOW),
    act("tab.previous", WINDOW),
    act("tab.go-1", WINDOW),
    act("tab.go-2", WINDOW),
    act("tab.go-3", WINDOW),
    act("tab.go-4", WINDOW),
    act("tab.go-5", WINDOW),
    act("tab.go-6", WINDOW),
    act("tab.go-7", WINDOW),
    act("tab.go-8", WINDOW),
    act("tab.go-last", WINDOW),
    act("tab.duplicate", WINDOW),
    act("tab.close-others", WINDOW),
    ActionDef {
        timing: ONCE,
        ..act("tab.move-left", WINDOW)
    },
    ActionDef {
        timing: ONCE,
        ..act("tab.move-right", WINDOW)
    },
    ActionDef {
        timing: ONCE,
        ..act("pane.split", WINDOW)
    },
    act("focus.tabs", WINDOW),
    reg("media.play-pause", &["file-view", "preview"], "play-pause"),
    alias("arrow.down", "Down", "arrow-down"),
    alias("arrow.up", "Up", "arrow-up"),
    alias("arrow.left", "Left", "arrow-left"),
    alias("arrow.right", "Right", "arrow-right"),
    act("mode.shallow-normal", WINDOW),
    act("mode.normal-shallow", WINDOW),
    act("mode.normal-search", WINDOW),
    act("mode.search-confirm.folder", WINDOW),
    act("mode.search-confirm.file", WINDOW),
    act("mode.search-confirm", WINDOW),
    act("mode.search-open.file", WINDOW),
    act("mode.search-cancel", WINDOW),
    ActionDef {
        holder: Some("preview.toggle"),
        ..act("preview.width.wider", WINDOW)
    },
    ActionDef {
        holder: Some("preview.toggle"),
        ..act("preview.width.narrower", WINDOW)
    },
    act("copy.selection", &["preview"]),
    act("cancel.selection", &["preview"]),
    act("cancel.theater", &["preview"]),
    act(
        "cancel",
        &[
            "file-view",
            "file-view.headers",
            "file-view.rename",
            "preview",
            "preview.find",
            "path-bar",
            "popup",
            "popup.field",
            "popup.link.target",
            "menu",
            "menu.picker.filter",
            "picker",
            "picker.filter",
        ],
    ),
    act(
        "confirm",
        &[
            "file-view",
            "file-view.headers",
            "tab-strip",
            "file-view.rename",
            "sidebar",
            "path-bar",
            "popup",
            "popup.field",
            "popup.link.target",
            "menu",
            "menu.picker.filter",
            "picker",
            "picker.filter",
        ],
    ),
    act("confirm.step-up", &["file-view.rename"]),
    act("confirm.step-down", &["file-view.rename"]),
    act("confirm.control", &["header", "preview", "popup"]),
    act("select.toggle", &["file-view", "sidebar"]),
    act("select.all", FILE_VIEW),
    act("select.none", FILE_VIEW),
    act(
        "move.up",
        &[
            "file-view",
            "sidebar",
            "menu",
            "menu.picker.filter",
            "picker.filter",
        ],
    ),
    act(
        "move.down",
        &[
            "file-view",
            "sidebar",
            "menu",
            "menu.picker.filter",
            "picker.filter",
        ],
    ),
    act("move.left", &["file-view", "sidebar"]),
    act("move.right", &["file-view", "sidebar"]),
    act("move.first", FILE_VIEW),
    act("move.last", FILE_VIEW),
    act("move.page-up", FILE_VIEW),
    act("move.page-down", FILE_VIEW),
    act("cursor.up", FILE_VIEW),
    act("cursor.down", FILE_VIEW),
    act("cursor.left", FILE_VIEW),
    act("cursor.right", FILE_VIEW),
    act("cursor.first", FILE_VIEW),
    act("cursor.last", FILE_VIEW),
    act("cursor.page-up", FILE_VIEW),
    act("cursor.page-down", FILE_VIEW),
    act("select.grow.up", FILE_VIEW),
    act("select.grow.down", FILE_VIEW),
    act("select.grow.left", FILE_VIEW),
    act("select.grow.right", FILE_VIEW),
    act("select.grow.first", FILE_VIEW),
    act("select.grow.last", FILE_VIEW),
    act("select.grow.page-up", FILE_VIEW),
    act("select.grow.page-down", FILE_VIEW),
    act("select.extend.up", FILE_VIEW),
    act("select.extend.down", FILE_VIEW),
    act("select.extend.left", FILE_VIEW),
    act("select.extend.right", FILE_VIEW),
    act("select.extend.first", FILE_VIEW),
    act("select.extend.last", FILE_VIEW),
    act("select.extend.page-up", FILE_VIEW),
    act("select.extend.page-down", FILE_VIEW),
    act("select.shrink.up", FILE_VIEW),
    act("select.shrink.down", FILE_VIEW),
    act("select.shrink.left", FILE_VIEW),
    act("select.shrink.right", FILE_VIEW),
    act("select.shrink.first", FILE_VIEW),
    act("select.shrink.last", FILE_VIEW),
    act("select.shrink.page-up", FILE_VIEW),
    act("select.shrink.page-down", FILE_VIEW),
    ActionDef {
        kind: Kind::Printable,
        ..act("find.type-ahead", &["file-view", "menu"])
    },
    act("scroll.up", &["preview"]),
    act("scroll.down", &["preview"]),
    act("scroll.left", &["preview"]),
    act("scroll.right", &["preview"]),
    act("focus.headers", FILE_VIEW),
    act("focus.body", &["file-view.headers", "tab-strip"]),
    act(
        "focus.next",
        &[
            "file-view.headers",
            "tab-strip",
            "header",
            "preview",
            "popup",
        ],
    ),
    act(
        "focus.previous",
        &[
            "file-view.headers",
            "tab-strip",
            "header",
            "preview",
            "popup",
        ],
    ),
    act("focus.next-group", &["sidebar"]),
    act("focus.previous-group", &["sidebar"]),
    act("shelf.remove", &["sidebar"]),
    act("shelf.copy-here", &["sidebar"]),
    act("shelf.move-here", &["sidebar"]),
    act("shelf.copy-all-here", &["sidebar"]),
    act("shelf.move-all-here", &["sidebar"]),
    act("shelf.clear", &["sidebar"]),
    act("media.seek.forward", &["preview"]),
    act("media.seek.backward", &["preview"]),
    act("menu.drill", &["menu"]),
    act("menu.back", &["menu"]),
    act("menu.close", &["menu"]),
    act("completion.accept", COMPLETION_FIELDS),
    act("completion.accept-at-end", COMPLETION_FIELDS),
    act("completion.next", COMPLETION_FIELDS),
    act("completion.previous", COMPLETION_FIELDS),
    act("delete.segment", COMPLETION_FIELDS),
    act("find.next", &["preview.find"]),
    act("find.previous", &["preview.find"]),
    act("search.next", &["file-view", "search-line"]),
    act("search.previous", &["file-view", "search-line"]),
    act("search.enter", &["search-line"]),
    act("search.open.file", &["search-line"]),
    act("search.back", &["search-line"]),
    act("recursive.enter", &["search-line"]),
    act("recursive.back", &["search-line"]),
    act("recursive.open.file", &["search-line"]),
];

use super::Mods;
use ModMatch::{Any, Exact};
use Owner::{Drake, Gtk};

const PLAIN: ModMatch = Exact(Mods::NONE);
const CTRL_SHIFT: Mods = Mods::CTRL.union(Mods::SHIFT);

const fn row(
    scopes: &'static [&'static str],
    key: &'static str,
    mods: ModMatch,
    owner: Owner,
    action: Option<&'static str>,
) -> FieldEntry {
    FieldEntry {
        scopes,
        key,
        mods,
        when: When::ALWAYS,
        owner,
        action,
        confined: false,
    }
}
// Table builders take rows by value so they nest as plain calls in const items.
#[allow(clippy::needless_pass_by_value)]
const fn confined(entry: FieldEntry) -> FieldEntry {
    FieldEntry {
        confined: true,
        ..entry
    }
}
const fn drake(
    scopes: &'static [&'static str],
    key: &'static str,
    mods: ModMatch,
    action: &'static str,
) -> FieldEntry {
    row(scopes, key, mods, Drake, Some(action))
}
const fn gtk(scopes: &'static [&'static str], key: &'static str, mods: ModMatch) -> FieldEntry {
    row(scopes, key, mods, Gtk, None)
}
#[allow(clippy::needless_pass_by_value)]
const fn when(entry: FieldEntry, when: When) -> FieldEntry {
    FieldEntry { when, ..entry }
}

const NO_SELECTION: When = When {
    selection: Some(false),
    ..When::ALWAYS
};
const SELECTION: When = When {
    selection: Some(true),
    ..When::ALWAYS
};
const INLINE: When = When {
    inline: Some(true),
    ..When::ALWAYS
};
const POPOVER: When = When {
    inline: Some(false),
    ..When::ALWAYS
};
const AT_END_WITH_COMPLETION: When = When {
    selection: Some(false),
    caret_at_end: Some(true),
    completion: Some(true),
    ..When::ALWAYS
};
const EMPTY: When = When {
    empty: Some(true),
    ..When::ALWAYS
};

const RENAME: &[&str] = &["file-view.rename"];
const FIND: &[&str] = &["preview.find"];
const SEARCH_LINE: &[&str] = &["search-line"];
const FORMS: &[&str] = &["popup.field", "popup.link.target"];

const FIELDS: &[FieldEntry] = &[
    drake(COMPLETION_FIELDS, "Tab", PLAIN, "completion.accept"),
    drake(
        COMPLETION_FIELDS,
        "Tab",
        Exact(Mods::SHIFT),
        "completion.next",
    ),
    when(
        drake(
            COMPLETION_FIELDS,
            "Right",
            PLAIN,
            "completion.accept-at-end",
        ),
        AT_END_WITH_COMPLETION,
    ),
    drake(COMPLETION_FIELDS, "Down", PLAIN, "completion.next"),
    drake(COMPLETION_FIELDS, "Up", PLAIN, "completion.previous"),
    // Modified arrows must not reach GtkWindow fallback focus moves.
    row(COMPLETION_FIELDS, "Down", Any, Drake, None),
    row(COMPLETION_FIELDS, "Up", Any, Drake, None),
    when(
        gtk(COMPLETION_FIELDS, "BackSpace", Exact(Mods::NONE)),
        SELECTION,
    ),
    when(
        gtk(COMPLETION_FIELDS, "BackSpace", Exact(Mods::SHIFT)),
        SELECTION,
    ),
    when(
        gtk(COMPLETION_FIELDS, "BackSpace", Exact(Mods::CTRL)),
        SELECTION,
    ),
    when(
        drake(
            COMPLETION_FIELDS,
            "BackSpace",
            Exact(Mods::CTRL),
            "delete.segment",
        ),
        NO_SELECTION,
    ),
    drake(COMPLETION_FIELDS, "Escape", PLAIN, "cancel"),
    drake(COMPLETION_FIELDS, "Return", PLAIN, "confirm"),
    drake(COMPLETION_FIELDS, "KP_Enter", PLAIN, "confirm"),
    drake(RENAME, "Escape", PLAIN, "cancel"),
    drake(RENAME, "Return", PLAIN, "confirm"),
    drake(RENAME, "KP_Enter", PLAIN, "confirm"),
    drake(RENAME, "Up", PLAIN, "confirm.step-up"),
    drake(RENAME, "Down", PLAIN, "confirm.step-down"),
    row(RENAME, "Up", Any, Drake, None),
    row(RENAME, "Down", Any, Drake, None),
    // GtkPopover closes on modified Escape before `closed` can commit; Drake must cancel or consume it first.
    when(row(RENAME, "Escape", Any, Drake, None), POPOVER),
    when(row(RENAME, "Page_Up", Any, Drake, None), INLINE),
    when(row(RENAME, "Page_Down", Any, Drake, None), INLINE),
    when(gtk(RENAME, "Page_Up", Any), POPOVER),
    when(gtk(RENAME, "Page_Down", Any), POPOVER),
    drake(FIND, "Return", PLAIN, "find.next"),
    drake(FIND, "KP_Enter", PLAIN, "find.next"),
    drake(FIND, "Return", Exact(Mods::SHIFT), "find.previous"),
    drake(FIND, "KP_Enter", Exact(Mods::SHIFT), "find.previous"),
    drake(FIND, "Escape", PLAIN, "cancel"),
    confined(when(
        drake(SEARCH_LINE, "BackSpace", PLAIN, "search.back"),
        EMPTY,
    )),
    drake(SEARCH_LINE, "Return", PLAIN, "mode.search-confirm"),
    drake(SEARCH_LINE, "KP_Enter", PLAIN, "mode.search-confirm"),
    drake(
        SEARCH_LINE,
        "Return",
        Exact(Mods::SHIFT),
        "mode.search-confirm",
    ),
    drake(
        SEARCH_LINE,
        "KP_Enter",
        Exact(Mods::SHIFT),
        "mode.search-confirm",
    ),
    drake(SEARCH_LINE, "Escape", PLAIN, "mode.search-cancel"),
    drake(SEARCH_LINE, "Down", PLAIN, "search.next"),
    drake(SEARCH_LINE, "Up", PLAIN, "search.previous"),
    row(SEARCH_LINE, "Up", Any, Drake, None),
    row(SEARCH_LINE, "Down", Any, Drake, None),
    drake(PICKER_FIELDS, "Up", PLAIN, "move.up"),
    drake(PICKER_FIELDS, "Down", PLAIN, "move.down"),
    drake(PICKER_FIELDS, "Return", PLAIN, "confirm"),
    drake(PICKER_FIELDS, "KP_Enter", PLAIN, "confirm"),
    drake(PICKER_FIELDS, "Escape", PLAIN, "cancel"),
    drake(FORMS, "Return", PLAIN, "confirm"),
    drake(FORMS, "KP_Enter", PLAIN, "confirm"),
    drake(FORMS, "Escape", PLAIN, "cancel"),
    gtk(&["popup.field"], "Tab", Any),
    // Exact GTK editing chords leave unbound window chords available to Drake.
    gtk(ALL_FIELDS, "Left", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "Left", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Left", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "Left", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "Right", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "Right", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Right", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "Right", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "Home", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "Home", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Home", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "Home", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "End", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "End", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "End", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "End", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "BackSpace", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "BackSpace", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "BackSpace", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Delete", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "Delete", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "Delete", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "u", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Insert", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "Insert", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "Insert", Exact(Mods::SHIFT)),
    gtk(ALL_FIELDS, "c", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "x", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "v", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "a", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "slash", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "a", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "backslash", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "z", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "z", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "y", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "period", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "semicolon", Exact(Mods::CTRL)),
    gtk(ALL_FIELDS, "t", Exact(CTRL_SHIFT)),
    gtk(ALL_FIELDS, "Menu", Exact(Mods::NONE)),
    gtk(ALL_FIELDS, "F10", Exact(Mods::SHIFT)),
];

const fn native(
    scopes: &'static [&'static str],
    widget: WidgetClass,
    key: &'static str,
    mods: Mods,
    action: &'static str,
) -> NativeRoute {
    NativeRoute {
        scopes,
        widget,
        key,
        mods: Exact(mods),
        action,
    }
}

const FV: &[&str] = &["file-view"];
const HEADERS: &[&str] = &["file-view.headers"];
const LIST: WidgetClass = WidgetClass::ListItem;
const BUTTON: WidgetClass = WidgetClass::Button;
const RANGE: WidgetClass = WidgetClass::Range;
const DOC: WidgetClass = WidgetClass::Document;
const PREVIEW: &[&str] = &["preview"];
const N: Mods = Mods::NONE;
const C: Mods = Mods::CTRL;
const S: Mods = Mods::SHIFT;
const CS: Mods = CTRL_SHIFT;

const POPOVER_SCOPES: &[&str] = &["menu", "menu.picker.filter", "picker", "picker.filter"];

const NATIVE: &[NativeRoute] = &[
    // GtkPopover closes on Escape before class bindings; the menu route must cancel.
    NativeRoute {
        scopes: POPOVER_SCOPES,
        widget: WidgetClass::Popover,
        key: "Escape",
        mods: Any,
        action: "cancel",
    },
    native(&["menu"], WidgetClass::Popover, "Up", N, "move.up"),
    native(&["menu"], WidgetClass::Popover, "Up", C, "move.up"),
    native(&["menu"], WidgetClass::Popover, "Down", N, "move.down"),
    native(&["menu"], WidgetClass::Popover, "Down", C, "move.down"),
    native(&["menu"], WidgetClass::Popover, "Left", N, "menu.back"),
    native(&["menu"], WidgetClass::Popover, "Left", C, "menu.back"),
    native(&["menu"], WidgetClass::Popover, "Right", N, "menu.drill"),
    native(&["menu"], WidgetClass::Popover, "Right", C, "menu.drill"),
    native(&["popup"], BUTTON, "Return", N, "confirm.control"),
    native(&["popup"], BUTTON, "ISO_Enter", N, "confirm.control"),
    native(&["popup"], BUTTON, "KP_Enter", N, "confirm.control"),
    native(&["popup"], BUTTON, "space", N, "confirm.control"),
    native(&["popup"], BUTTON, "KP_Space", N, "confirm.control"),
    native(&["popup"], BUTTON, "Tab", N, "focus.next"),
    native(&["popup"], BUTTON, "Tab", S, "focus.previous"),
    native(&["header"], BUTTON, "Return", N, "confirm.control"),
    native(&["header"], BUTTON, "ISO_Enter", N, "confirm.control"),
    native(&["header"], BUTTON, "KP_Enter", N, "confirm.control"),
    native(&["header"], BUTTON, "space", N, "confirm.control"),
    native(&["header"], BUTTON, "KP_Space", N, "confirm.control"),
    native(&["header"], BUTTON, "Tab", N, "focus.next"),
    native(&["header"], BUTTON, "Tab", S, "focus.previous"),
    native(&["header"], BUTTON, "Right", N, "focus.next"),
    native(&["header"], BUTTON, "Down", N, "focus.next"),
    native(&["header"], BUTTON, "Left", N, "focus.previous"),
    native(&["header"], BUTTON, "Up", N, "focus.previous"),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Return",
        N,
        "confirm",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "KP_Enter",
        N,
        "confirm",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "ISO_Enter",
        N,
        "confirm",
    ),
    native(&["sidebar"], WidgetClass::ListBoxRow, "space", N, "confirm"),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "KP_Space",
        N,
        "confirm",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "space",
        C,
        "select.toggle",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Tab",
        N,
        "focus.next-group",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Tab",
        S,
        "focus.previous-group",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Left",
        N,
        "move.left",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Right",
        N,
        "move.right",
    ),
    native(&["sidebar"], WidgetClass::ListBoxRow, "Up", N, "move.up"),
    native(&["sidebar"], WidgetClass::ListBoxRow, "Up", S, "move.up"),
    native(&["sidebar"], WidgetClass::ListBoxRow, "Up", C, "move.up"),
    native(&["sidebar"], WidgetClass::ListBoxRow, "Up", CS, "move.up"),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Down",
        N,
        "move.down",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Down",
        S,
        "move.down",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Down",
        C,
        "move.down",
    ),
    native(
        &["sidebar"],
        WidgetClass::ListBoxRow,
        "Down",
        CS,
        "move.down",
    ),
    native(FV, LIST, "Up", N, "move.up"),
    native(FV, LIST, "Down", N, "move.down"),
    native(FV, LIST, "Left", N, "move.left"),
    native(FV, LIST, "Right", N, "move.right"),
    native(FV, LIST, "Home", N, "move.first"),
    native(FV, LIST, "End", N, "move.last"),
    native(FV, LIST, "Page_Up", N, "move.page-up"),
    native(FV, LIST, "Page_Down", N, "move.page-down"),
    native(FV, LIST, "Up", C, "cursor.up"),
    native(FV, LIST, "Down", C, "cursor.down"),
    native(FV, LIST, "Left", C, "cursor.left"),
    native(FV, LIST, "Right", C, "cursor.right"),
    native(FV, LIST, "Home", C, "cursor.first"),
    native(FV, LIST, "End", C, "cursor.last"),
    native(FV, LIST, "Page_Up", C, "cursor.page-up"),
    native(FV, LIST, "Page_Down", C, "cursor.page-down"),
    native(FV, LIST, "Up", S, "select.extend.up"),
    native(FV, LIST, "Down", S, "select.extend.down"),
    native(FV, LIST, "Left", S, "select.extend.left"),
    native(FV, LIST, "Right", S, "select.extend.right"),
    native(FV, LIST, "Home", S, "select.extend.first"),
    native(FV, LIST, "End", S, "select.extend.last"),
    native(FV, LIST, "Page_Up", S, "select.extend.page-up"),
    native(FV, LIST, "Page_Down", S, "select.extend.page-down"),
    native(FV, LIST, "Up", CS, "select.shrink.up"),
    native(FV, LIST, "Down", CS, "select.shrink.down"),
    native(FV, LIST, "Left", CS, "select.shrink.left"),
    native(FV, LIST, "Right", CS, "select.shrink.right"),
    native(FV, LIST, "Home", CS, "select.shrink.first"),
    native(FV, LIST, "End", CS, "select.shrink.last"),
    native(FV, LIST, "Page_Up", CS, "select.shrink.page-up"),
    native(FV, LIST, "Page_Down", CS, "select.shrink.page-down"),
    native(FV, LIST, "a", C, "select.all"),
    native(FV, LIST, "slash", C, "select.all"),
    native(FV, LIST, "a", CS, "select.none"),
    native(FV, LIST, "backslash", C, "select.none"),
    native(FV, LIST, "Return", N, "confirm"),
    native(FV, LIST, "ISO_Enter", N, "confirm"),
    native(FV, LIST, "KP_Enter", N, "confirm"),
    native(FV, LIST, "space", N, "select.toggle"),
    native(FV, LIST, "space", C, "select.toggle"),
    native(FV, LIST, "space", S, "select.toggle"),
    native(FV, LIST, "space", CS, "select.toggle"),
    native(FV, LIST, "KP_Space", N, "select.toggle"),
    native(FV, LIST, "KP_Space", C, "select.toggle"),
    native(FV, LIST, "KP_Space", S, "select.toggle"),
    native(FV, LIST, "KP_Space", CS, "select.toggle"),
    native(HEADERS, BUTTON, "Return", N, "confirm"),
    native(HEADERS, BUTTON, "ISO_Enter", N, "confirm"),
    native(HEADERS, BUTTON, "KP_Enter", N, "confirm"),
    native(HEADERS, BUTTON, "space", N, "confirm"),
    native(HEADERS, BUTTON, "KP_Space", N, "confirm"),
    native(PREVIEW, BUTTON, "Return", N, "confirm.control"),
    native(PREVIEW, BUTTON, "ISO_Enter", N, "confirm.control"),
    native(PREVIEW, BUTTON, "KP_Enter", N, "confirm.control"),
    native(PREVIEW, BUTTON, "space", N, "confirm.control"),
    native(PREVIEW, BUTTON, "KP_Space", N, "confirm.control"),
    // GtkScale reverses vertical step direction on horizontal scales.
    native(PREVIEW, RANGE, "Right", N, "media.seek.forward"),
    native(PREVIEW, RANGE, "Up", N, "media.seek.forward"),
    native(PREVIEW, RANGE, "Left", N, "media.seek.backward"),
    native(PREVIEW, RANGE, "Down", N, "media.seek.backward"),
    native(PREVIEW, DOC, "Up", N, "scroll.up"),
    native(PREVIEW, DOC, "Down", N, "scroll.down"),
    native(PREVIEW, DOC, "Left", N, "scroll.left"),
    native(PREVIEW, DOC, "Right", N, "scroll.right"),
    native(PREVIEW, DOC, "c", C, "copy.selection"),
];

const MODES: &[ModeDef] = &[
    ModeDef {
        name: "shallow",
        parent: None,
        defaults: include_str!("modes/shallow.toml"),
        policy: ModePolicy {
            first_arrow: FirstArrow::First,
            printables: Printables::TypeAhead,
            type_ahead_selects: true,
            shift_click_bulk: false,
            cursor_frame: false,
            indicate_always: false,
            target_marks: true,
        },
        indicator: crate::strings::MODE_SHALLOW,
    },
    ModeDef {
        name: "normal",
        parent: None,
        defaults: include_str!("modes/normal.toml"),
        policy: NORMAL_POLICY,
        indicator: crate::strings::MODE_NORMAL,
    },
    ModeDef {
        name: "search",
        parent: Some("normal"),
        defaults: include_str!("modes/search.toml"),
        policy: NORMAL_POLICY,
        indicator: crate::strings::MODE_SEARCH,
    },
    ModeDef {
        name: "recursive",
        parent: Some("normal"),
        defaults: include_str!("modes/recursive.toml"),
        policy: NORMAL_POLICY,
        indicator: crate::strings::MODE_RECURSIVE,
    },
];

const NORMAL_POLICY: ModePolicy = ModePolicy {
    first_arrow: FirstArrow::FromFirst,
    printables: Printables::Off,
    type_ahead_selects: false,
    shift_click_bulk: true,
    cursor_frame: true,
    indicate_always: true,
    target_marks: false,
};

const TRANSITIONS: &[TransitionDef] = &[
    TransitionDef {
        from: "shallow",
        to: "normal",
        action: "mode.shallow-normal",
    },
    TransitionDef {
        from: "normal",
        to: "shallow",
        action: "mode.normal-shallow",
    },
    TransitionDef {
        from: "normal",
        to: "search",
        action: "mode.normal-search",
    },
    TransitionDef {
        from: "search",
        to: "normal",
        action: "mode.search-confirm.folder",
    },
    TransitionDef {
        from: "search",
        to: "normal",
        action: "mode.search-confirm.file",
    },
    TransitionDef {
        from: "search",
        to: "normal",
        action: "mode.search-confirm",
    },
    TransitionDef {
        from: "search",
        to: "normal",
        action: "mode.search-open.file",
    },
    TransitionDef {
        from: "search",
        to: "normal",
        action: "mode.search-cancel",
    },
    TransitionDef {
        from: "search",
        to: "recursive",
        action: "mode.search-recursive",
    },
    TransitionDef {
        from: "recursive",
        to: "search",
        action: "mode.recursive-search",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-flat",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-confirm.folder",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-confirm.file",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-confirm",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-open.file",
    },
    TransitionDef {
        from: "recursive",
        to: "normal",
        action: "mode.recursive-cancel",
    },
];

pub static DRAKE: Catalogue = Catalogue {
    scopes: SCOPES,
    actions: ACTIONS,
    fields: FIELDS,
    native: NATIVE,
    defaults: include_str!("defaults.toml"),
    modes: MODES,
    transitions: TRANSITIONS,
};
