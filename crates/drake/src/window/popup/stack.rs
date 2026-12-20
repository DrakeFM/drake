#[derive(Debug, Clone)]
pub enum Slot {
    Prose(String),
    Field {
        label: String,
        value: String,
        placeholder: Option<String>,
        suffix: Option<String>,
        bind: Option<FieldRef>,
    },
    Choice {
        label: String,
        value: String,
        options: Vec<String>,
    },
    KeyValue {
        key: String,
        value: String,
        mono: bool,
    },
    Rule,
    Paths {
        items: Vec<String>,
        limit: Option<usize>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct FieldRef(std::rc::Rc<std::cell::RefCell<Option<gtk4::Entry>>>);

impl FieldRef {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entry(&self) -> Option<gtk4::Entry> {
        self.0.borrow().clone()
    }

    pub fn text(&self) -> String {
        use gtk4::prelude::EditableExt;
        self.entry().map_or_default(|e| e.text().to_string())
    }

    fn set(&self, entry: &gtk4::Entry) {
        *self.0.borrow_mut() = Some(entry.clone());
    }
}

pub(super) fn paths_shown(items: &[String], limit: Option<usize>) -> (&[String], usize) {
    match limit {
        Some(n) if items.len() > n => (&items[..n], items.len() - n),
        _ => (items, 0),
    }
}

impl Slot {
    pub fn prose(text: impl Into<String>) -> Self {
        Slot::Prose(text.into())
    }
    pub fn field(label: impl Into<String>, value: impl Into<String>) -> Self {
        Slot::Field {
            label: label.into(),
            value: value.into(),
            placeholder: None,
            suffix: None,
            bind: None,
        }
    }
    pub fn key_value(key: impl Into<String>, value: impl Into<String>) -> Self {
        Slot::KeyValue {
            key: key.into(),
            value: value.into(),
            mono: false,
        }
    }
    pub fn key_value_mono(key: impl Into<String>, value: impl Into<String>) -> Self {
        Slot::KeyValue {
            key: key.into(),
            value: value.into(),
            mono: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Stack {
    slots: Vec<Slot>,
}

impl Stack {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn slot(mut self, s: Slot) -> Self {
        self.slots.push(s);
        self
    }

    #[must_use]
    pub fn prose(self, text: impl Into<String>) -> Self {
        self.slot(Slot::prose(text))
    }

    #[must_use]
    pub fn field(self, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.slot(Slot::field(label, value))
    }

    #[must_use]
    pub fn field_ref(
        self,
        label: impl Into<String>,
        value: impl Into<String>,
        placeholder: Option<String>,
        suffix: Option<String>,
        bind: &FieldRef,
    ) -> Self {
        self.slot(Slot::Field {
            label: label.into(),
            value: value.into(),
            placeholder,
            suffix,
            bind: Some(bind.clone()),
        })
    }

    #[must_use]
    pub fn key_value(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.slot(Slot::key_value(key, value))
    }

    #[must_use]
    pub fn rule(self) -> Self {
        self.slot(Slot::Rule)
    }

    #[must_use]
    pub fn paths(self, items: Vec<String>, limit: Option<usize>) -> Self {
        self.slot(Slot::Paths { items, limit })
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn label_width_hint(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|s| match s {
                Slot::Field { label, .. } | Slot::Choice { label, .. } => {
                    Some(label.chars().count())
                }
                Slot::KeyValue { key, .. } => Some(key.chars().count()),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    pub fn is_editable(&self) -> bool {
        self.slots
            .iter()
            .any(|s| matches!(s, Slot::Field { .. } | Slot::Choice { .. }))
    }
}

pub(crate) fn build_with_fields(stack: &Stack) -> (gtk4::Widget, Vec<gtk4::Entry>) {
    use gtk4::prelude::*;
    let mut fields = Vec::new();
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    col.add_css_class("drake-stack");
    let label_ch = i32::try_from(stack.label_width_hint()).unwrap_or(i32::MAX);

    let labelled_row = |label: &str, value_widget: &gtk4::Widget| -> gtk4::Widget {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let l = gtk4::Label::new(Some(label));
        l.set_xalign(0.0);
        l.add_css_class("drake-stack-label");
        l.set_width_chars(label_ch.max(1));
        row.append(&l);
        value_widget.set_hexpand(true);
        row.append(value_widget);
        row.upcast()
    };

    for slot in stack.slots() {
        match slot {
            Slot::Prose(text) => {
                let l = gtk4::Label::new(Some(text));
                l.set_xalign(0.0);
                l.set_wrap(true);
                l.add_css_class("drake-stack-prose");
                crate::window::copy_on_click(&l, |l| Some(l.text().to_string()));
                col.append(&l);
            }
            Slot::Field {
                label,
                value,
                placeholder,
                suffix,
                bind,
            } => {
                let entry_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                entry_box.add_css_class("drake-stack-field");
                let entry = gtk4::Entry::new();
                entry.set_text(value);
                entry.set_has_frame(false);
                entry.set_hexpand(true);
                if let Some(ph) = placeholder {
                    entry.set_placeholder_text(Some(ph));
                }
                if let Some(b) = bind {
                    b.set(&entry);
                }
                fields.push(entry.clone());
                entry_box.append(&entry);
                if let Some(sfx) = suffix {
                    let s = gtk4::Label::new(Some(sfx));
                    s.add_css_class("suffix");
                    entry_box.append(&s);
                }
                col.append(&labelled_row(label, entry_box.upcast_ref()));
            }
            Slot::Choice {
                label,
                value,
                options,
            } => {
                let seg = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
                // Adwaita's linked styling overrides the custom segmented borders.
                seg.add_css_class("drake-segmented");
                let mut group: Option<gtk4::ToggleButton> = None;
                for opt in options {
                    let t = gtk4::ToggleButton::with_label(opt);
                    t.add_css_class("flat");
                    if let Some(g) = &group {
                        t.set_group(Some(g));
                    } else {
                        group = Some(t.clone());
                    }
                    if opt == value {
                        t.set_active(true);
                    }
                    seg.append(&t);
                }
                col.append(&labelled_row(label, seg.upcast_ref()));
            }
            Slot::KeyValue { key, value, mono } => {
                let v = gtk4::Label::new(Some(value));
                v.set_xalign(1.0);
                v.add_css_class("drake-stack-value");
                if *mono {
                    v.add_css_class("mono");
                }
                crate::window::copy_on_click(&v, |l| Some(l.text().to_string()));
                col.append(&labelled_row(key, v.upcast_ref()));
            }
            Slot::Rule => {
                let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                r.add_css_class("drake-surface-rule");
                r.set_size_request(-1, 1);
                col.append(&r);
            }
            Slot::Paths { items, limit } => {
                const MAX_HEIGHT_PX: i32 = 240;
                let (shown, more) = paths_shown(items, *limit);
                let lines = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                lines.add_css_class("drake-stack-paths");
                for item in shown {
                    let l = gtk4::Label::new(Some(item));
                    l.set_xalign(0.0);
                    l.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                    l.set_tooltip_text(Some(item));
                    l.add_css_class("mono");
                    lines.append(&l);
                }
                if more > 0 {
                    let l = gtk4::Label::new(Some(&crate::strings::msg_conflict_more(more)));
                    l.set_xalign(0.0);
                    l.add_css_class("drake-stack-prose");
                    lines.append(&l);
                }
                let scroll = gtk4::ScrolledWindow::new();
                scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
                scroll.set_propagate_natural_height(true);
                scroll.set_max_content_height(MAX_HEIGHT_PX);
                scroll.set_child(Some(&lines));
                col.append(&scroll);
            }
        }
    }
    (col.upcast(), fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cut_after_the_limit_and_count_the_rest() {
        let items: Vec<String> = (0..15).map(|i| format!("f{i}")).collect();
        let (shown, more) = paths_shown(&items, Some(12));
        assert_eq!((shown.len(), more), (12, 3));
        let (shown, more) = paths_shown(&items, None);
        assert_eq!((shown.len(), more), (15, 0));
        let (shown, more) = paths_shown(&items[..5], Some(12));
        assert_eq!((shown.len(), more), (5, 0));
    }

    #[test]
    fn dialog_is_prose_only_and_read_only() {
        let s = Stack::new().prose("a").prose("b");
        assert!(!s.is_editable());
        assert_eq!(s.slots().len(), 2);
    }

    #[test]
    fn form_is_editable() {
        let s = Stack::new().field("Target", "/x").field("Name", "y");
        assert!(s.is_editable());
    }

    #[test]
    fn panel_key_values_are_read_only() {
        let s = Stack::new()
            .key_value("Kind", "PNG")
            .key_value("Git", "modified");
        assert!(!s.is_editable());
    }

    #[test]
    fn label_column_takes_the_widest_label() {
        let s = Stack::new()
            .field("Name", "a")
            .field("Compression", "b")
            .prose("ignored");
        assert_eq!(s.label_width_hint(), "Compression".chars().count());
    }
}
