use super::catalogue::Trigger;
use super::resolve::Hit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupt {
    FocusChanged,
    ScopeLost,
    ContentChanged,
    PopupOpened,
    ConfigReloaded,
    ModeChanged,
    WindowDeactivated,
    WindowDestroyed,
}

impl Interrupt {
    /// Focus and content changes keep the active holder after an accepted secondary; every other interrupt cancels it.
    pub fn cancels_gestures(self) -> bool {
        !matches!(self, Interrupt::FocusChanged | Interrupt::ContentChanged)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Armed {
    pub phys: u32,
    pub hit: Hit,
    pub trigger: Trigger,
    pub chorded: bool,
    pub generation: u64,
}

#[derive(Debug, Default)]
pub struct Gestures {
    armed: Vec<Armed>,
}

impl Gestures {
    pub(crate) fn is_armed(&self, phys: u32) -> bool {
        self.armed.iter().any(|a| a.phys == phys)
    }

    pub(crate) fn arm(&mut self, armed: Armed) {
        self.armed.retain(|a| a.phys != armed.phys);
        self.armed.push(armed);
    }

    pub(crate) fn disarm(&mut self, phys: u32) -> Option<Armed> {
        let i = self.armed.iter().position(|a| a.phys == phys)?;
        Some(self.armed.remove(i))
    }

    pub(crate) fn holders(&self, generation: u64) -> impl Iterator<Item = &Armed> {
        self.armed
            .iter()
            .filter(move |a| a.trigger == Trigger::Release && a.generation == generation)
    }

    pub(crate) fn mark_chorded(&mut self, phys: u32) {
        if let Some(a) = self.armed.iter_mut().find(|a| a.phys == phys) {
            a.chorded = true;
        }
    }

    pub(crate) fn retain(&mut self, keep: impl FnMut(&Armed) -> bool) {
        self.armed.retain(keep);
    }

    pub fn cancel(&mut self) -> usize {
        let n = self.armed.len();
        self.armed.clear();
        n
    }

    pub fn is_idle(&self) -> bool {
        self.armed.is_empty()
    }
}
