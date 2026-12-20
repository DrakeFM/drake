#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Primary,
    Destructive,
    Neutral,
    Cancel,
    Back,
}

impl Role {
    pub fn order(self) -> u8 {
        match self {
            Role::Back => 0,
            Role::Neutral => 1,
            Role::Cancel => 2,
            Role::Destructive => 3,
            Role::Primary => 4,
        }
    }

    pub fn is_left_cluster(self) -> bool {
        matches!(self, Role::Back)
    }

    pub fn hint(self, is_primary: bool) -> Option<&'static str> {
        match self {
            Role::Cancel => Some("Esc"),
            Role::Primary => Some("Enter"),
            Role::Destructive if is_primary => Some("Enter"),
            _ => None,
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Destructive => "destructive",
            Role::Neutral | Role::Back => "neutral",
            Role::Cancel => "cancel",
        }
    }

    pub fn is_confirm(self) -> bool {
        matches!(self, Role::Primary | Role::Destructive)
    }
}

#[derive(Clone)]
pub enum Handler {
    Then(std::rc::Rc<dyn Fn()>),
    Check(std::rc::Rc<dyn Fn() -> bool>),
}

#[derive(Clone, Default)]
pub struct ActionGate(std::rc::Rc<GateState>);

#[derive(Default)]
struct GateState {
    off: std::cell::Cell<bool>,
    buttons: std::cell::RefCell<Vec<gtk4::glib::WeakRef<gtk4::Button>>>,
}

impl ActionGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_on(&self) -> bool {
        !self.0.off.get()
    }

    pub fn set(&self, on: bool) {
        use gtk4::prelude::WidgetExt;
        self.0.off.set(!on);
        for button in self
            .0
            .buttons
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
        {
            button.set_sensitive(on);
        }
    }

    pub(super) fn attach(&self, button: &gtk4::Button) {
        use gtk4::prelude::{ObjectExt, WidgetExt};
        button.set_sensitive(self.is_on());
        let mut buttons = self.0.buttons.borrow_mut();
        buttons.retain(|b| b.upgrade().is_some());
        buttons.push(button.downgrade());
    }
}

#[derive(Clone)]
pub struct Action {
    pub role: Role,
    pub label: String,
    pub handler: Option<Handler>,
    pub gate: Option<ActionGate>,
}

impl Action {
    pub fn is_on(&self) -> bool {
        self.gate.as_ref().is_none_or(ActionGate::is_on)
    }
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Action")
            .field("role", &self.role)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Actions {
    items: Vec<Action>,
    marked_default: Option<usize>,
}

impl Actions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, role: Role, label: String, handler: Option<Handler>) {
        self.items.push(Action {
            role,
            label,
            handler,
            gate: None,
        });
    }

    pub fn gate_last(&mut self, gate: &ActionGate) {
        if let Some(action) = self.items.last_mut() {
            action.gate = Some(gate.clone());
        }
    }

    pub fn mark_default(&mut self) {
        if !self.items.is_empty() {
            self.marked_default = Some(self.items.len() - 1);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn ordered(&self) -> Vec<(&Action, bool)> {
        let default_idx = self.default_index();
        let mut idx: Vec<usize> = (0..self.items.len()).collect();
        idx.sort_by_key(|&i| self.items[i].role.order());
        idx.into_iter()
            .map(|i| (&self.items[i], Some(i) == default_idx))
            .collect()
    }

    fn default_index(&self) -> Option<usize> {
        self.marked_default
            .or_else(|| self.items.iter().position(|a| a.role == Role::Primary))
            .or_else(|| self.items.iter().position(|a| a.role == Role::Destructive))
    }

    pub fn default_action(&self) -> Option<&Action> {
        self.default_index().map(|i| &self.items[i])
    }

    pub fn has_confirm(&self) -> bool {
        self.default_index().is_some()
    }

    pub fn cancel_action(&self) -> Option<&Action> {
        self.items.iter().find(|a| a.role == Role::Cancel)
    }

    pub fn has_cancel(&self) -> bool {
        self.cancel_action().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_is_by_role_not_declaration() {
        let mut a = Actions::new();
        a.push(Role::Primary, "Replace".into(), None);
        a.push(Role::Cancel, "Cancel".into(), None);
        a.push(Role::Neutral, "Keep both".into(), None);
        let order: Vec<&str> = a.ordered().iter().map(|(x, _)| x.label.as_str()).collect();
        assert_eq!(order, vec!["Keep both", "Cancel", "Replace"]);
    }

    #[test]
    fn back_leads_left_cluster_primary_trails() {
        let mut a = Actions::new();
        a.push(Role::Primary, "Next".into(), None);
        a.push(Role::Cancel, "Cancel".into(), None);
        a.push(Role::Back, "Back".into(), None);
        let order: Vec<&str> = a.ordered().iter().map(|(x, _)| x.label.as_str()).collect();
        assert_eq!(order, vec!["Back", "Cancel", "Next"]);
        assert!(Role::Back.is_left_cluster());
        assert!(!Role::Cancel.is_left_cluster());
    }

    #[test]
    fn primary_is_the_enter_target() {
        let mut a = Actions::new();
        a.push(Role::Cancel, "Cancel".into(), None);
        a.push(Role::Primary, "Create".into(), None);
        let primary: Vec<&str> = a
            .ordered()
            .iter()
            .filter(|(_, p)| *p)
            .map(|(x, _)| x.label.as_str())
            .collect();
        assert_eq!(primary, vec!["Create"]);
        assert!(a.has_confirm());
    }

    #[test]
    fn destructive_is_primary_when_no_primary() {
        let mut a = Actions::new();
        a.push(Role::Cancel, "Cancel".into(), None);
        a.push(Role::Destructive, "Delete".into(), None);
        let (act, is_primary) = a
            .ordered()
            .into_iter()
            .find(|(x, _)| x.label == "Delete")
            .unwrap();
        assert!(is_primary);
        assert_eq!(act.role.hint(true), Some("Enter"));
        assert!(a.has_confirm());
    }

    #[test]
    fn no_committing_role_means_enter_is_noop() {
        let mut a = Actions::new();
        a.push(Role::Cancel, "Close".into(), None);
        assert!(!a.has_confirm());
        assert!(a.has_cancel());
    }

    #[test]
    fn marked_default_wins_over_destructive() {
        let mut a = Actions::new();
        a.push(Role::Cancel, "Cancel".into(), None);
        a.mark_default();
        a.push(Role::Destructive, "Close & cancel jobs".into(), None);
        assert_eq!(a.default_action().map(|x| x.label.as_str()), Some("Cancel"));
        let marked: Vec<&str> = a
            .ordered()
            .iter()
            .filter(|(_, d)| *d)
            .map(|(x, _)| x.label.as_str())
            .collect();
        assert_eq!(marked, vec!["Cancel"]);
        assert_eq!(a.cancel_action().map(|x| x.label.as_str()), Some("Cancel"));
    }

    #[test]
    fn a_gate_switches_only_its_action() {
        let gate = ActionGate::new();
        let mut a = Actions::new();
        a.push(Role::Cancel, "Cancel".into(), None);
        a.push(Role::Primary, "Create".into(), None);
        a.gate_last(&gate);
        assert!(a.default_action().unwrap().is_on(), "a gate starts on");
        gate.set(false);
        assert!(!a.default_action().unwrap().is_on());
        assert!(
            a.cancel_action().unwrap().is_on(),
            "Cancel is never behind the gate"
        );
        gate.set(true);
        assert!(a.default_action().unwrap().is_on());
    }

    #[test]
    fn hints_come_from_the_role_table() {
        assert_eq!(Role::Cancel.hint(false), Some("Esc"));
        assert_eq!(Role::Primary.hint(true), Some("Enter"));
        assert_eq!(Role::Neutral.hint(false), None);
        assert_eq!(Role::Destructive.hint(false), None);
    }
}
