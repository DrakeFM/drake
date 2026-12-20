use std::sync::RwLock;
use std::time::Duration;

pub const DEFAULT_STAT_MS: u64 = 2000;
pub const DEFAULT_PROBE_MS: u64 = 4000;
pub const DEFAULT_MUTATE_MS: u64 = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadlines {
    pub stat: Duration,
    pub probe: Duration,
    pub mutate: Duration,
}

impl Default for Deadlines {
    fn default() -> Self {
        Self {
            stat: Duration::from_millis(DEFAULT_STAT_MS),
            probe: Duration::from_millis(DEFAULT_PROBE_MS),
            mutate: Duration::from_millis(DEFAULT_MUTATE_MS),
        }
    }
}

static CURRENT: RwLock<Option<Deadlines>> = RwLock::new(None);

pub fn set(deadlines: Deadlines) {
    if let Ok(mut slot) = CURRENT.write() {
        *slot = Some(deadlines);
    }
}

pub fn current() -> Deadlines {
    CURRENT
        .read()
        .ok()
        .and_then(|slot| *slot)
        .unwrap_or_default()
}
