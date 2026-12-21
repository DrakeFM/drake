use gtk4::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowState {
    #[default]
    Normal,
    Cursor,
    Disabled,
    Danger,
    Current,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub accel: Option<String>,
    pub meta: Option<String>,
    pub state: RowState,
    pub has_submenu: bool,
    pub key_action: Option<String>,
    pub divider_above: bool,
}

impl Row {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Row {
            id: id.into(),
            label: label.into(),
            icon: None,
            accel: None,
            meta: None,
            state: RowState::Normal,
            has_submenu: false,
            key_action: None,
            divider_above: false,
        }
    }

    #[must_use]
    pub fn divider_above(mut self) -> Self {
        self.divider_above = true;
        self
    }

    #[must_use]
    pub fn key(mut self, action: &str) -> Self {
        if let Some(hint) = crate::window::keys::hint(action, "menu") {
            self.accel = Some(hint);
            self.key_action = Some(action.to_string());
        }
        self
    }
    #[must_use]
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon = Some(name.into());
        self
    }
    #[must_use]
    pub fn accel(mut self, a: impl Into<String>) -> Self {
        self.accel = Some(a.into());
        self
    }
    #[must_use]
    pub fn meta(mut self, m: impl Into<String>) -> Self {
        self.meta = Some(m.into());
        self
    }
    #[must_use]
    pub fn state(mut self, s: RowState) -> Self {
        self.state = s;
        self
    }
    #[must_use]
    pub fn submenu(mut self) -> Self {
        self.has_submenu = true;
        self
    }
    pub fn is_enabled(&self) -> bool {
        self.state != RowState::Disabled
    }
}

#[derive(Debug, Clone)]
pub enum Item {
    Row(Row),
    Rule,
}

#[derive(Debug, Clone, Default)]
pub struct List {
    items: Vec<Item>,
    filtered: bool,
    filter_placeholder: Option<String>,
    header: Option<(String, Option<String>)>,
}

impl List {
    pub fn menu() -> Self {
        List {
            filtered: false,
            ..Default::default()
        }
    }

    pub fn picker(placeholder: impl Into<String>) -> Self {
        List {
            filtered: true,
            filter_placeholder: Some(placeholder.into()),
            ..Default::default()
        }
    }

    #[must_use]
    pub fn row(mut self, r: Row) -> Self {
        self.items.push(Item::Row(r));
        self
    }

    #[must_use]
    pub fn rule(mut self) -> Self {
        self.items.push(Item::Rule);
        self
    }

    #[must_use]
    pub fn header(mut self, title: impl Into<String>, detail: Option<String>) -> Self {
        self.header = Some((title.into(), detail));
        self
    }

    fn has_icons(&self) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i, Item::Row(r) if r.icon.is_some()))
    }

    pub fn is_filtered(&self) -> bool {
        self.filtered
    }

    pub fn filter_placeholder(&self) -> Option<&str> {
        self.filter_placeholder.as_deref()
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn matching(&self, query: &str) -> Vec<&Row> {
        let rows: Vec<&Row> = self
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Row(r) => Some(r),
                Item::Rule => None,
            })
            .collect();
        if !self.filtered || query.is_empty() {
            return rows;
        }
        let mut scored: Vec<(&Row, u32)> = rows
            .into_iter()
            .filter_map(|r| crate::core::fuzzy::score(query, &r.label).map(|s| (r, s)))
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.1)); // Stable sorting preserves declaration order for ties.
        scored.into_iter().map(|(r, _)| r).collect()
    }
}

pub(super) fn build(list: &List) -> gtk4::Widget {
    if list.is_filtered() {
        build_picker(list, None)
    } else {
        build_menu(list)
    }
}

pub(super) struct PickerHooks {
    pub on_pick: std::rc::Rc<dyn Fn(&str)>,
    pub on_dismiss: std::rc::Rc<dyn Fn()>,
}

pub(super) fn build_picker_activatable(list: &List, hooks: PickerHooks) -> gtk4::Widget {
    build_picker(list, Some(hooks))
}

pub(super) fn build_root_picker(list: &List, hooks: PickerHooks) -> gtk4::Widget {
    build_picker(list, Some(hooks))
}

fn build_menu(list: &List) -> gtk4::Widget {
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    col.add_css_class("drake-list");
    append_header(&col, list);
    let icon_slot = list.has_icons();
    for item in list.items() {
        match item {
            Item::Rule => col.append(&rule_widget()),
            Item::Row(row) => col.append(&build_row(row, icon_slot)),
        }
    }
    col.upcast()
}

fn append_header(col: &gtk4::Box, list: &List) {
    let Some((title, detail)) = &list.header else {
        return;
    };
    let h = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    h.add_css_class("drake-list-header");
    let t = gtk4::Label::new(Some(title));
    t.add_css_class("title");
    t.set_xalign(0.0);
    t.set_hexpand(true);
    t.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    h.append(&t);
    if let Some(d) = detail {
        let l = gtk4::Label::new(Some(d));
        l.add_css_class("detail");
        h.append(&l);
    }
    col.append(&h);
    col.append(&rule_widget());
}

pub(super) fn build_menu_activatable(
    list: &List,
    on_row: std::rc::Rc<dyn Fn(&str)>,
) -> gtk4::Widget {
    use std::cell::Cell;
    use std::rc::Rc;

    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    col.add_css_class("drake-list");
    col.set_focusable(true);

    let mut nav_rows: Vec<NavRow> = Vec::new();

    append_header(&col, list);
    let icon_slot = list.has_icons();
    for item in list.items() {
        match item {
            Item::Rule => col.append(&rule_widget()),
            Item::Row(row) => {
                let w = build_row(row, icon_slot);
                if row.is_enabled() {
                    let click = gtk4::GestureClick::new();
                    let id = row.id.clone();
                    let on_row = on_row.clone();
                    click.connect_released(move |g, _, _, _| {
                        // Claim the release so GTK does not dismiss the popover when a drill page mounts.
                        g.set_state(gtk4::EventSequenceState::Claimed);
                        on_row(&id);
                    });
                    w.add_controller(click);
                    nav_rows.push(NavRow {
                        id: row.id.clone(),
                        current: row.state == RowState::Current,
                        submenu: row.has_submenu,
                        label: row.label.to_lowercase(),
                        widget: w.clone(),
                        key_action: row.key_action.clone(),
                    });
                }
                col.append(&w);
            }
        }
    }

    let nav: Rc<Vec<NavRow>> = Rc::new(nav_rows);
    let start = nav.iter().position(|r| r.current).unwrap_or(0);
    let cursor: Rc<Cell<usize>> = Rc::new(Cell::new(start));
    if let Some(r) = nav.get(start) {
        r.widget.add_css_class("cursor");
    }

    let move_cursor = {
        let nav = nav.clone();
        let cursor = cursor.clone();
        Rc::new(move |target: usize| {
            if nav.is_empty() {
                return;
            }
            if let Some(r) = nav.get(cursor.get()) {
                r.widget.remove_css_class("cursor");
            }
            let t = target.min(nav.len() - 1);
            nav[t].widget.add_css_class("cursor");
            cursor.set(t);
        })
    };

    // The page is built hidden, so focus must be grabbed when it maps.
    col.connect_map(|c| {
        c.grab_focus();
    });

    super::keys::register(
        &col,
        Rc::new(MenuPage {
            nav,
            cursor,
            move_cursor,
            on_row,
        }),
    );

    col.upcast()
}

struct NavRow {
    id: String,
    current: bool,
    submenu: bool,
    label: String,
    widget: gtk4::Widget,
    key_action: Option<String>,
}

struct MenuPage {
    nav: std::rc::Rc<Vec<NavRow>>,
    cursor: std::rc::Rc<std::cell::Cell<usize>>,
    move_cursor: std::rc::Rc<dyn Fn(usize)>,
    on_row: std::rc::Rc<dyn Fn(&str)>,
}

impl super::keys::KeyTarget for MenuPage {
    fn run(&self, action: &str) -> Option<bool> {
        let n = self.nav.len();
        let at = self.nav.get(self.cursor.get());
        match action {
            // binding: move.down / move.up (menu) — wrap at the ends (Explorer-style)
            "move.down" => {
                if n > 0 {
                    (self.move_cursor)(if self.cursor.get() + 1 >= n {
                        0
                    } else {
                        self.cursor.get() + 1
                    });
                }
                Some(true)
            }
            "move.up" => {
                if n > 0 {
                    (self.move_cursor)(if self.cursor.get() == 0 {
                        n - 1
                    } else {
                        self.cursor.get() - 1
                    });
                }
                Some(true)
            }
            // binding: confirm (menu) — choose the cursor row
            "confirm" => {
                if let Some(r) = at {
                    (self.on_row)(&r.id);
                }
                Some(true)
            }
            // binding: menu.drill (menu) — open the cursor row's submenu; a leaf
            // ignores it (Enter activates a leaf)
            "menu.drill" => {
                if let Some(r) = at.filter(|r| r.submenu) {
                    (self.on_row)(&r.id);
                }
                Some(true)
            }
            other => self
                .nav
                .iter()
                .find(|r| r.key_action.as_deref() == Some(other))
                .map(|r| {
                    tracing::debug!(id = %r.id, "menu: row chosen by its hotkey");
                    (self.on_row)(&r.id);
                    true
                }),
        }
    }

    fn permitted(&self) -> Vec<&str> {
        self.nav
            .iter()
            .filter_map(|r| r.key_action.as_deref())
            .collect()
    }

    fn type_ahead(&self, c: char) -> bool {
        let n = self.nav.len();
        if n == 0 {
            return false;
        }
        let needle = c.to_lowercase().next().unwrap_or(c);
        let start = self.cursor.get();
        if let Some(i) = (1..=n)
            .map(|off| (start + off) % n)
            .find(|&i| self.nav[i].label.starts_with(needle))
        {
            (self.move_cursor)(i);
        }
        true
    }
}

struct PickerKeys {
    shown: std::rc::Rc<std::cell::RefCell<Vec<(String, bool)>>>,
    cursor: std::rc::Rc<std::cell::Cell<usize>>,
    move_cursor: std::rc::Rc<dyn Fn(i32)>,
    hooks: Option<PickerHooks>,
}

impl super::keys::KeyTarget for PickerKeys {
    fn run(&self, action: &str) -> Option<bool> {
        match action {
            // binding: move.down / move.up (picker.filter, menu.picker.filter) — clamp at the ends
            "move.down" => (self.move_cursor)(1),
            "move.up" => (self.move_cursor)(-1),
            // binding: confirm (picker, picker.filter, menu.picker.filter) — pick the cursor row
            "confirm" => {
                if let Some(hooks) = &self.hooks {
                    let id = pick_at(&self.shown.borrow(), self.cursor.get()).map(str::to_owned);
                    if let Some(id) = id {
                        (hooks.on_pick)(&id);
                    }
                }
            }
            // binding: cancel (picker, picker.filter, menu.picker.filter) — the housing decides what dismissing means
            "cancel" => {
                if let Some(hooks) = &self.hooks {
                    (hooks.on_dismiss)();
                }
            }
            _ => return None,
        }
        Some(true)
    }
}

fn picker_max_rows() -> i32 {
    i32::try_from(crate::tuning::layout::PICKER_ROWS).unwrap_or(i32::MAX)
}

/// Row pitch in pixels, including 1px inter-row spacing; used for viewport sizing and cursor scrolling.
const PICKER_ROW_H: i32 = 37;

/// Top edge of row `index` in the picker viewport; an index past `u32::MAX` saturates.
fn picker_row_top(index: usize) -> f64 {
    f64::from(u32::try_from(index).unwrap_or(u32::MAX)) * f64::from(PICKER_ROW_H)
}

fn build_picker(list: &List, hooks: Option<PickerHooks>) -> gtk4::Widget {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    let on_pick = hooks.as_ref().map(|h| h.on_pick.clone());

    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    col.add_css_class("drake-list");

    let filter = gtk4::Entry::new();
    filter.add_css_class("drake-list-filter");
    filter.set_has_frame(false);
    if let Some(ph) = list.filter_placeholder() {
        filter.set_placeholder_text(Some(ph));
    }
    col.append(&filter);

    let rows = i32::try_from(list.matching("").len())
        .unwrap_or(i32::MAX)
        .clamp(1, picker_max_rows());
    let rows_box = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    rows_box.add_css_class("drake-list-rows");
    rows_box.set_valign(gtk4::Align::Start);
    let rows_scroll = gtk4::ScrolledWindow::new();
    rows_scroll.add_css_class("drake-list-scroll");
    rows_scroll.set_has_frame(false);
    rows_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    rows_scroll.set_propagate_natural_height(false);
    rows_scroll.set_min_content_height(rows * PICKER_ROW_H);
    rows_scroll.set_max_content_height(rows * PICKER_ROW_H);
    rows_scroll.set_child(Some(&rows_box));
    col.append(&rows_scroll);

    let owned: Rc<List> = Rc::new(list.clone());
    let shown: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let cursor: Rc<Cell<usize>> = Rc::new(Cell::new(0));

    let refill = {
        let owned = owned.clone();
        let shown = shown.clone();
        let cursor = cursor.clone();
        let rows_box = rows_box.clone();
        let rows_scroll = rows_scroll.clone();
        let on_pick = on_pick.clone();
        Rc::new(move |query: &str| {
            while let Some(child) = rows_box.first_child() {
                rows_box.remove(&child);
            }
            let matches = owned.matching(query);
            let start = if query.is_empty() {
                matches
                    .iter()
                    .position(|r| r.state == RowState::Current)
                    .unwrap_or(0)
            } else {
                0
            };
            let mut ids = Vec::with_capacity(matches.len());
            for (i, row) in matches.iter().enumerate() {
                let w = build_row(row, owned.has_icons());
                if i == start && row.is_enabled() {
                    w.add_css_class("cursor");
                }
                if row.divider_above && query.is_empty() {
                    w.add_css_class("drake-list-sep-top");
                }
                if let Some(on_pick) = &on_pick {
                    if row.is_enabled() {
                        let click = gtk4::GestureClick::new();
                        let id = row.id.clone();
                        let on_pick = on_pick.clone();
                        click.connect_released(move |g, _, _, _| {
                            g.set_state(gtk4::EventSequenceState::Claimed);
                            on_pick(&id);
                        });
                        w.add_controller(click);
                    }
                }
                rows_box.append(&w);
                ids.push((row.id.clone(), row.is_enabled()));
            }
            *shown.borrow_mut() = ids;
            cursor.set(start);
            rows_scroll.vadjustment().set_value(picker_row_top(start));
        })
    };
    refill("");

    let move_cursor = {
        let cursor = cursor.clone();
        let shown = shown.clone();
        let rows_box = rows_box.clone();
        let rows_scroll = rows_scroll.clone();
        Rc::new(move |delta: i32| {
            let n = shown.borrow().len();
            if n == 0 {
                return;
            }
            let cur = cursor.get();
            let step = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
            let next = if delta < 0 {
                cur.saturating_sub(step)
            } else {
                cur.saturating_add(step)
            }
            .min(n - 1);
            let mut i = 0;
            let mut child = rows_box.first_child();
            while let Some(w) = child {
                let next_sibling = w.next_sibling();
                if i == cursor.get() {
                    w.remove_css_class("cursor");
                }
                if i == next {
                    w.add_css_class("cursor");
                }
                child = next_sibling;
                i += 1;
            }
            cursor.set(next);
            let vadj = rows_scroll.vadjustment();
            let row_h = f64::from(PICKER_ROW_H);
            let top = picker_row_top(next);
            let bottom = top + row_h;
            let page = vadj.page_size();
            if top < vadj.value() {
                vadj.set_value(top);
            } else if bottom > vadj.value() + page {
                vadj.set_value(bottom - page);
            }
        })
    };

    {
        let refill = refill.clone();
        filter.connect_changed(move |e| refill(&e.text()));
    }

    let move_by: Rc<dyn Fn(i32)> = move_cursor.clone();
    super::keys::register(
        &col,
        Rc::new(PickerKeys {
            shown: shown.clone(),
            cursor: cursor.clone(),
            move_cursor: move_by,
            hooks,
        }),
    );

    // The picker is prebuilt hidden; grab filter focus when it maps into view.
    {
        let cursor = cursor.clone();
        let rows_scroll = rows_scroll.clone();
        filter.connect_map(move |f| {
            f.grab_focus();
            let cursor = cursor.clone();
            let rows_scroll = rows_scroll.clone();
            gtk4::glib::idle_add_local_once(move || {
                let vadj = rows_scroll.vadjustment();
                let top = picker_row_top(cursor.get());
                vadj.set_value(top.min(vadj.upper() - vadj.page_size()).max(0.0));
            });
        });
    }

    col.upcast()
}

fn rule_widget() -> gtk4::Widget {
    let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    r.add_css_class("drake-surface-rule");
    r.set_size_request(-1, 1);
    r.upcast()
}

fn build_row(row: &Row, icon_slot: bool) -> gtk4::Widget {
    let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 9);
    r.add_css_class("drake-list-row");
    match row.state {
        RowState::Cursor => r.add_css_class("cursor"),
        RowState::Disabled => r.add_css_class("disabled"),
        RowState::Danger => r.add_css_class("danger"),
        RowState::Current => r.add_css_class("current"),
        RowState::Normal => {}
    }
    match &row.icon {
        Some(icon) => {
            let i = gtk4::Image::from_icon_name(icon);
            i.add_css_class("icon");
            r.append(&i);
        }
        None if icon_slot => {
            let gap = gtk4::Image::new();
            gap.set_pixel_size(16);
            r.append(&gap);
        }
        None => {}
    }
    let l = gtk4::Label::new(Some(&row.label));
    l.set_xalign(0.0);
    r.append(&l);
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    r.append(&spacer);
    if let Some(meta) = &row.meta {
        let m = gtk4::Label::new(Some(meta));
        m.add_css_class("meta");
        r.append(&m);
    }
    if let Some(accel) = &row.accel {
        let a = gtk4::Label::new(Some(accel));
        a.add_css_class("accel");
        r.append(&a);
    }
    if row.has_submenu {
        let arrow = gtk4::Label::new(Some("›"));
        arrow.add_css_class("submenu-arrow");
        r.append(&arrow);
    }
    r.upcast()
}

/// The id Enter picks at the cursor of a picker's shown rows (id, enabled).
fn pick_at(shown: &[(String, bool)], cursor: usize) -> Option<&str> {
    shown
        .get(cursor)
        .filter(|(_, enabled)| *enabled)
        .map(|(id, _)| id.as_str())
}

#[cfg(test)]
mod tests {
    #[test]
    fn enter_never_picks_a_disabled_row() {
        let shown = vec![("kate".to_string(), true), ("gimp".to_string(), false)];
        assert_eq!(pick_at(&shown, 0), Some("kate"));
        assert_eq!(
            pick_at(&shown, 1),
            None,
            "a disabled row is shown but not pickable"
        );
        assert_eq!(pick_at(&shown, 2), None);
    }

    use super::*;

    #[test]
    fn menu_returns_all_rows_unfiltered() {
        let l = List::menu()
            .row(Row::new("open", "Open"))
            .rule()
            .row(Row::new("del", "Delete").state(RowState::Danger));
        assert_eq!(l.matching("zzz").len(), 2);
        assert_eq!(l.matching("").len(), 2);
    }

    #[test]
    fn picker_ranks_by_fuzzy_prefix_first() {
        let l = List::picker("filter")
            .row(Row::new("a", "dirtyfrag"))
            .row(Row::new("b", "drake"));
        let out = l.matching("dra");
        assert_eq!(out[0].label, "drake");
    }

    #[test]
    fn picker_empty_query_keeps_all_in_order() {
        let l = List::picker("f")
            .row(Row::new("a", "b"))
            .row(Row::new("b", "a"));
        let out = l.matching("");
        assert_eq!(
            out.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            vec!["b", "a"]
        );
    }

    #[test]
    fn disabled_row_is_not_enabled() {
        let r = Row::new("x", "Inkscape")
            .state(RowState::Disabled)
            .meta("wrong type");
        assert!(!r.is_enabled());
    }
}
