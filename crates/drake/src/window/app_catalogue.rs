//! The applications the Open-with picker offers. GIO answers these questions by
//! reading every `.desktop` file, so they are asked off the main loop and the
//! picker is built from the answers kept here.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk4::gio;
use gtk4::glib;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct App {
    pub id: String,
    pub name: String,
}

/// The default and the recommended applications of one content type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ForType {
    pub default: Option<String>,
    pub recommended: Vec<App>,
}

/// One row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickerRow {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub divider_above: bool,
}

/// Content types whose answers are kept; past this the kept answers are dropped
/// and asked again on use.
const TYPES_KEPT: usize = 64;

#[derive(Default)]
struct Catalogue {
    all: Option<Rc<[App]>>,
    types: HashMap<String, ForType>,
    asking_all: bool,
    asking: HashSet<String>,
    /// Raised by every change of the installed applications; an answer asked
    /// under an older generation is dropped.
    generation: u64,
    monitor: Option<gio::AppInfoMonitor>,
}

thread_local! {
    static CATALOGUE: RefCell<Catalogue> = RefCell::new(Catalogue::default());
}

/// The picker rows: the recommended applications first, then every other one
/// below a divider. Without `all` only the recommended ones are offered.
pub(crate) fn picker_rows(all: &[App], for_type: Option<&ForType>) -> Vec<PickerRow> {
    let default = for_type.and_then(|t| t.default.as_deref());
    let recommended = for_type.map_or(&[][..], |t| t.recommended.as_slice());
    let row = |app: &App, divider_above: bool| PickerRow {
        id: app.id.clone(),
        name: app.name.clone(),
        default: default == Some(app.id.as_str()),
        divider_above,
    };
    let mut rows: Vec<PickerRow> = recommended.iter().map(|a| row(a, false)).collect();
    let listed: HashSet<&str> = recommended.iter().map(|a| a.id.as_str()).collect();
    let mut first_rest = true;
    for app in all.iter().filter(|a| !listed.contains(a.id.as_str())) {
        rows.push(row(app, first_rest && !recommended.is_empty()));
        first_rest = false;
    }
    rows
}

/// What is known now for `ctype`: every application (`None` until the first
/// answer) and the type's own answer. Asks for what is missing.
pub(crate) fn known(ctype: Option<&str>) -> (Option<Rc<[App]>>, Option<ForType>) {
    prefetch(ctype);
    CATALOGUE.with(|c| {
        let c = c.borrow();
        (c.all.clone(), ctype.and_then(|t| c.types.get(t).cloned()))
    })
}

/// The display name of an application already known, for status messages.
pub(crate) fn name_of(id: &str) -> Option<String> {
    CATALOGUE.with(|c| {
        c.borrow()
            .all
            .as_ref()
            .and_then(|all| all.iter().find(|a| a.id == id).map(|a| a.name.clone()))
    })
}

/// Asks off the main loop for whatever `ctype` needs and is not known yet.
pub(crate) fn prefetch(ctype: Option<&str>) {
    let (ask_all, ask_type, generation) = CATALOGUE.with(|c| {
        let mut c = c.borrow_mut();
        watch(&mut c);
        let ask_all = c.all.is_none() && !c.asking_all;
        c.asking_all |= ask_all;
        let ask_type = ctype
            .filter(|t| !c.types.contains_key(*t) && !c.asking.contains(*t))
            .map(str::to_owned);
        if let Some(t) = &ask_type {
            c.asking.insert(t.clone());
        }
        (ask_all, ask_type, c.generation)
    });
    if ask_all {
        ask(generation, load_all, |c, all| {
            c.asking_all = false;
            c.all = Some(all.into());
        });
    }
    if let Some(t) = ask_type {
        let key = t.clone();
        ask(
            generation,
            move || load_type(&t),
            move |c, answer| {
                c.asking.remove(&key);
                if c.types.len() >= TYPES_KEPT {
                    c.types.clear();
                }
                c.types.insert(key, answer);
            },
        );
    }
}

/// Keeps the answers in step with installed applications: a change drops the
/// type answers and asks for the full list again, keeping the old one until
/// the new one arrives.
fn watch(c: &mut Catalogue) {
    if c.monitor.is_some() {
        return;
    }
    let monitor = gio::AppInfoMonitor::get();
    monitor.connect_changed(|_| {
        CATALOGUE.with(|c| {
            let mut c = c.borrow_mut();
            c.generation = c.generation.wrapping_add(1);
            c.types.clear();
            c.asking.clear();
            c.asking_all = false;
        });
        refresh_all();
    });
    c.monitor = Some(monitor);
}

fn refresh_all() {
    let generation = CATALOGUE.with(|c| {
        let mut c = c.borrow_mut();
        c.asking_all = true;
        c.generation
    });
    ask(generation, load_all, |c, all| {
        c.asking_all = false;
        c.all = Some(all.into());
    });
}

/// Runs `load` on a blocking thread and folds its answer in on the main loop,
/// unless the installed applications changed meanwhile.
fn ask<T, L, F>(generation: u64, load: L, fold: F)
where
    T: Send + 'static,
    L: FnOnce() -> T + Send + 'static,
    F: FnOnce(&mut Catalogue, T) + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    let id = crate::SCHEDULER.next_id();
    crate::SCHEDULER.submit(
        crate::core::effect::EffectMeta {
            id,
            class: crate::core::effect::EffectClass::Read,
            priority: crate::core::effect::Priority::Interactive,
            deadline: None,
            label: crate::strings::LBL_LOADING_APPLICATIONS.into(),
            window: None,
        },
        async move {
            let answer = tokio::task::spawn_blocking(load).await.ok();
            let _ = tx.send(answer).await;
            crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let answer = rx.recv().await.ok().flatten();
        CATALOGUE.with(|c| {
            let mut c = c.borrow_mut();
            if c.generation != generation {
                return;
            }
            if let Some(answer) = answer {
                fold(&mut c, answer);
            } else {
                // A failed load is asked again on the next use.
                c.asking_all = false;
                c.asking.clear();
            }
        });
    });
}

fn app_of(info: &gio::AppInfo) -> Option<App> {
    use gio::prelude::AppInfoExt;
    Some(App {
        id: info.id()?.to_string(),
        name: info.display_name().to_string(),
    })
}

fn sorted(mut apps: Vec<App>) -> Vec<App> {
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    apps
}

fn load_all() -> Vec<App> {
    use gio::prelude::AppInfoExt;
    sorted(
        gio::AppInfo::all()
            .iter()
            .filter(|a| a.should_show())
            .filter_map(app_of)
            .collect(),
    )
}

fn load_type(ctype: &str) -> ForType {
    use gio::prelude::AppInfoExt;
    ForType {
        default: gio::AppInfo::default_for_type(ctype, false)
            .and_then(|a| a.id())
            .map(|id| id.to_string()),
        recommended: sorted(
            gio::AppInfo::recommended_for_type(ctype)
                .iter()
                .filter(|a| a.should_show())
                .filter_map(app_of)
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn recommended_first_then_the_rest_below_one_divider() {
        let all = [app("a", "Alpha"), app("b", "Beta"), app("c", "Gamma")];
        let for_type = ForType {
            default: Some("c".into()),
            recommended: vec![app("c", "Gamma")],
        };
        let rows = picker_rows(&all, Some(&for_type));
        let summary: Vec<(&str, bool, bool)> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.default, r.divider_above))
            .collect();
        assert_eq!(
            summary,
            [("c", true, false), ("a", false, true), ("b", false, false)]
        );
    }

    #[test]
    fn without_a_type_answer_every_application_is_offered_without_a_divider() {
        let all = [app("a", "Alpha"), app("b", "Beta")];
        let rows = picker_rows(&all, None);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.divider_above && !r.default));
    }

    #[test]
    fn without_the_full_list_the_recommended_ones_are_offered() {
        let for_type = ForType {
            default: None,
            recommended: vec![app("c", "Gamma")],
        };
        let rows = picker_rows(&[], Some(&for_type));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "c");
    }
}
