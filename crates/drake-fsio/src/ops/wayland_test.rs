use std::sync::Mutex;

#[derive(Default)]
struct Gate {
    id: Option<uuid::Uuid>,
    name: Option<String>,
    reached: bool,
    tx: Option<async_channel::Sender<bool>>,
    rx: Option<async_channel::Receiver<bool>>,
    child_events: Option<std::sync::mpsc::Sender<super::reversal_helper::wire::Event>>,
}
static GATE: std::sync::LazyLock<Mutex<Gate>> =
    std::sync::LazyLock::new(|| Mutex::new(Gate::default()));

pub fn arm(name: &str) -> Result<(), String> {
    if !matches!(
        name,
        "navigation"
            | "reversal"
            | "walk"
            | "hits"
            | "verdict"
            | "zoxide"
            | "fold"
            | "mutation"
            | "mutation_reply"
            | "compensation"
            | "ack"
    ) {
        return Err("unknown gate".into());
    }
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    if gate.name.is_some() {
        return Err("test gate already armed".into());
    }
    let (tx, rx) = async_channel::bounded(1);
    *gate = Gate {
        id: Some(uuid::Uuid::new_v4()),
        name: Some(name.into()),
        reached: false,
        tx: Some(tx),
        rx: Some(rx),
        child_events: None,
    };
    Ok(())
}
fn take(name: &str) -> Result<Option<async_channel::Receiver<bool>>, String> {
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    if gate.name.as_deref() != Some(name) {
        return Ok(None);
    }
    let rx = gate.rx.take();
    if rx.is_some() {
        gate.reached = true;
        if let Some(events) = &gate.child_events {
            events
                .send(super::reversal_helper::wire::Event::TestGateReached)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(rx)
}
const CHILD_CHECKPOINTS: [&str; 2] = ["reversal", "compensation"];

pub(crate) type ReversalGate = (uuid::Uuid, async_channel::Receiver<bool>, String);

/// A gate identity prevents a late child event from marking a newly armed gate reached.
pub(crate) fn reserve_reversal() -> Result<Option<ReversalGate>, String> {
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    let Some(name) = gate
        .name
        .clone()
        .filter(|n| CHILD_CHECKPOINTS.contains(&n.as_str()))
    else {
        return Ok(None);
    };
    let id = gate.id.ok_or("test gate has no identity")?;
    Ok(gate.rx.take().map(|rx| (id, rx, name)))
}

pub(crate) fn reversal_reached(id: uuid::Uuid) -> Result<(), String> {
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    if gate.id == Some(id) {
        gate.reached = true;
    }
    Ok(())
}

/// Install the same checkpoint in the child.
pub(crate) fn arm_reversal_child(
    events: std::sync::mpsc::Sender<super::reversal_helper::wire::Event>,
    name: &str,
) -> Result<(), String> {
    if !CHILD_CHECKPOINTS.contains(&name) {
        return Err(format!("unknown reversal checkpoint {name:?}"));
    }
    arm(name)?;
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    gate.child_events = Some(events);
    Ok(())
}
static TRASH_HOLD: Mutex<Option<String>> = Mutex::new(None);

pub fn arm_trash_hold(spec: &str) -> Result<(), String> {
    *TRASH_HOLD.lock().map_err(|_| "trash hold lock poisoned")? = Some(spec.to_string());
    Ok(())
}

pub(crate) fn take_trash_hold() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let Ok(mut hold) = TRASH_HOLD.lock() else {
        return Vec::new();
    };
    let Some(spec) = hold.take() else {
        return Vec::new();
    };
    let (point, release) = match spec.split_once('@') {
        Some((p, r)) => (p.to_string(), Some(r.to_string())),
        None => (spec, None),
    };
    let mut env = vec![("DRAKE_TEST_TRASH_HOLD".into(), point.into())];
    if let Some(r) = release {
        env.push(("DRAKE_TEST_TRASH_RELEASE".into(), r.into()));
    }
    env
}

pub fn status() -> Result<serde_json::Value, String> {
    let gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    Ok(serde_json::json!({"name": gate.name, "reached": gate.reached}))
}
pub fn release(fail: bool) -> Result<(), String> {
    let mut gate = GATE.lock().map_err(|_| "test gate lock poisoned")?;
    let tx = gate.tx.take().ok_or("no armed gate")?;
    *gate = Gate::default();
    match tx.try_send(fail) {
        // The held work was dropped (cancelled) meanwhile: nothing to release.
        Ok(()) | Err(async_channel::TrySendError::Closed(_)) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
/// A cancel wakes the held mutation checkpoint but must not disarm the compensation that cancel is about to start.
pub(crate) fn release_checkpoint(name: &str) -> Result<(), String> {
    let armed = GATE
        .lock()
        .map_err(|_| "test gate lock poisoned")?
        .name
        .as_deref()
        == Some(name);
    if armed {
        release(false)
    } else {
        Ok(())
    }
}
pub async fn navigation() -> Result<(), String> {
    if let Some(rx) = take("navigation")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn walk() -> Result<(), String> {
    if let Some(rx) = take("walk")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn hits() -> Result<(), String> {
    if let Some(rx) = take("hits")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn verdict() -> Result<(), String> {
    if let Some(rx) = take("verdict")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn zoxide() -> Result<(), String> {
    if let Some(rx) = take("zoxide")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn fold() -> Result<(), String> {
    if let Some(rx) = take("fold")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub async fn transfer_done() -> Result<(), String> {
    if let Some(rx) = take("ack")? {
        rx.recv().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
/// Holds a registered mutation before its helper starts; no operation is committed yet.
pub fn mutation() -> Result<(), String> {
    if let Some(rx) = take("mutation")? {
        if rx.recv_blocking().map_err(|e| e.to_string())? {
            return Err("injected Wayland mutation failure".into());
        }
    }
    Ok(())
}
/// Holds a mutation the helper committed before its result reaches the
/// window: the change is on disk, the history does not have it yet.
pub fn mutation_reply() {
    if let Ok(Some(rx)) = take("mutation_reply") {
        let _ = rx.recv_blocking();
    }
}
pub fn reversal() -> std::io::Result<()> {
    if let Some(rx) = take("reversal").map_err(std::io::Error::other)? {
        if rx.recv_blocking().map_err(std::io::Error::other)? {
            return Err(std::io::Error::other(
                "injected Wayland reversal I/O failure",
            ));
        }
    }
    Ok(())
}
/// Hold compensation after its first restored unit in the reversal child.
/// Progress precedes the reached event on the ordered pipe so the parent knows the restored count before the hold.
pub(crate) fn compensation(progress: impl FnOnce() -> super::reversal_helper::wire::Event) {
    let rx = {
        let Ok(mut gate) = GATE.lock() else { return };
        if gate.name.as_deref() != Some("compensation") {
            return;
        }
        let Some(rx) = gate.rx.take() else { return };
        gate.reached = true;
        if let Some(events) = &gate.child_events {
            let _ = events.send(progress());
            let _ = events.send(super::reversal_helper::wire::Event::TestGateReached);
        }
        rx
    };
    let _ = rx.recv_blocking();
}

#[derive(Default)]
struct ListingHold {
    on: bool,
    next: u64,
    held: std::collections::BTreeMap<u64, async_channel::Sender<()>>,
}
static LISTINGS: std::sync::LazyLock<Mutex<ListingHold>> =
    std::sync::LazyLock::new(|| Mutex::new(ListingHold::default()));

pub fn hold_listings(on: bool) -> Result<(), String> {
    let mut hold = LISTINGS.lock().map_err(|_| "listing hold lock poisoned")?;
    hold.on = on;
    if !on {
        hold.held.clear();
    }
    Ok(())
}

pub fn release_listing(seq: u64) -> Result<(), String> {
    let mut hold = LISTINGS.lock().map_err(|_| "listing hold lock poisoned")?;
    hold.held
        .remove(&seq)
        .map(drop)
        .ok_or_else(|| format!("no listing {seq} held"))
}

pub fn held_listings() -> Vec<u64> {
    LISTINGS
        .lock()
        .map_or_default(|hold| hold.held.keys().copied().collect())
}

/// Listings are checked against the current model after release, so stale results cannot overwrite newer state.
pub async fn listing() {
    let rx = {
        let Ok(mut hold) = LISTINGS.lock() else {
            return;
        };
        if !hold.on {
            return;
        }
        hold.next += 1;
        let seq = hold.next;
        let (tx, rx) = async_channel::bounded::<()>(1);
        hold.held.insert(seq, tx);
        tracing::debug!(seq, "test: listing held");
        rx
    };
    let _ = rx.recv().await;
}
