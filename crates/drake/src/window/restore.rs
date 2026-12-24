//! Bringing back the last window's panes and tabs, and saving them, its
//! size and its folder when a window closes. The stored forms live in
//! `crate::session`; this side reads them off the window and builds them
//! back through the same tab and split paths the keys use.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::pane::{Pane, PaneRole, Tab};
use super::tabs::{TabSeed, TabState};
use super::{strings, DrakeWindow, ViewKind};
use crate::core::path::Probe;
use crate::session::{self, Layout, Role, StoredPath, View, WindowSize};

/// Frames a restored window waits for its first layout and for the
/// primary's shown tab to land its first listing before it decides whether
/// the secondary fits; a hung folder does not hold the split longer.
const SETTLE_FRAMES: u32 = 90;

fn role(r: Role) -> PaneRole {
    match r {
        Role::Primary => PaneRole::Primary,
        Role::Secondary => PaneRole::Secondary,
    }
}

fn stored_role(r: PaneRole) -> Role {
    match r {
        PaneRole::Primary => Role::Primary,
        PaneRole::Secondary => Role::Secondary,
    }
}

fn view(v: View) -> ViewKind {
    match v {
        View::Detail => ViewKind::Detail,
        View::Thumb => ViewKind::Thumb,
    }
}

fn stored_view(v: ViewKind) -> View {
    match v {
        ViewKind::Detail => View::Detail,
        ViewKind::Thumb => View::Thumb,
    }
}

/// How long a restored tab's navigation may take: one probe for the folder
/// and one for each parent it may fall back to.
pub(super) fn walk_deadline(folder: &Path) -> Duration {
    let probes = u32::try_from(folder.ancestors().count()).unwrap_or(u32::MAX);
    crate::model::stat_helper::probe_deadline()
        .checked_mul(probes.max(1))
        .unwrap_or(Duration::MAX)
}

/// Where a restored tab whose folder probed as `probe` opens: the folder
/// itself when it is one, else its nearest parent that probes as a
/// readable folder, with a message saying so; with no such parent, home,
/// as a path that cannot be opened does.
pub(super) async fn resolve(
    folder: &Path,
    probe: Probe,
) -> (PathBuf, Option<PathBuf>, Option<String>) {
    if probe == Probe::DirOk {
        return (folder.to_path_buf(), None, None);
    }
    tracing::info!(folder = %folder.display(), ?probe, "restore: the tab's folder cannot be opened; looking for its nearest parent");
    let parent = session::nearest_existing(folder, |p| async move {
        let found = crate::model::stat_helper::probe_via_helper(&p).await;
        tracing::debug!(parent = %p.display(), probe = ?found, "restore: parent probed");
        found == Probe::DirOk
    })
    .await;
    if let Some(parent) = parent {
        tracing::info!(folder = %folder.display(), parent = %parent.display(), "restore: the tab opens at the nearest parent");
        let message = strings::msg_restore_at_parent(folder, &parent, probe);
        (parent, None, Some(message))
    } else {
        let (home, warning) = crate::navigation::classify_probe(folder, probe);
        tracing::info!(folder = %folder.display(), home = %home.display(), "restore: no parent answers; the tab opens home");
        (home, None, warning)
    }
}

impl DrakeWindow {
    /// The first tab of a restored layout is the window's own first tab:
    /// it takes the stored home and view settings before its folder lists.
    pub(super) fn restore_first_tab_settings(&self, stored: &session::Tab) {
        let tab = self.imp().tab();
        tab.home.set(role(stored.home));
        tab.thumb_cell_size.set(stored.thumb_px);
        if stored.hidden != tab.show_hidden.get() {
            tab.show_hidden.set(stored.hidden);
            if let Some(f) = tab.dir_filter.borrow().as_ref() {
                f.changed(gtk4::FilterChange::Different);
            }
        }
        tab.restore_flat.set(stored.flat);
        let kind = view(stored.view);
        tracing::debug!(tab = tab.id.raw(), home = ?stored.home, view = ?kind, flat = stored.flat,
            hidden = stored.hidden, thumb_px = stored.thumb_px, "restore: the first tab takes its settings");
        if kind != ViewKind::Detail {
            self.set_view(kind);
        }
    }

    /// Builds the rest of `layout` behind the first tab: every other tab in
    /// the primary, the secondary's behind the primary's own as while it is
    /// hidden, each keeping its home. Once the window has its width, a
    /// secondary that was shown comes back if it fits, else it waits folded
    /// for room.
    pub(super) fn restore_layout(&self, layout: &Layout) {
        let primary = self.imp().pane();
        let mut built: Vec<Rc<Tab>> = vec![self.imp().tab()];
        for stored in layout.tabs().skip(1) {
            let folder = stored.folder.path();
            let tab = Tab::new();
            tab.home.set(role(stored.home));
            tab.restoring.set(true);
            tab.restore_flat.set(stored.flat);
            let state = TabState {
                folder: folder.clone(),
                history: Vec::new(),
                pos: 0,
                seed: TabSeed {
                    dir: folder.clone(),
                    ..TabSeed::default()
                },
                view: view(stored.view),
                flat: false,
                hidden: stored.hidden,
                thumb_px: stored.thumb_px,
                pinned: None,
            };
            let at = primary.tabs().len();
            built.push(self.open_tab_at(&primary, at, tab, folder, Some(state), false));
        }
        let primary_active = built.get(layout.primary.active).cloned();
        if let Some(tab) = &primary_active {
            self.show_tab(tab);
        }
        tracing::info!(
            tabs = built.len(),
            primary = layout.primary.tabs.len(),
            secondary = layout.secondary.as_ref().map(|p| p.tabs.len()),
            folded = layout.folded,
            ratio = ?layout.ratio,
            focused = ?layout.focused,
            "restore: tabs built"
        );
        if layout.tabs().count() != built.len() {
            tracing::warn!(
                stored = layout.tabs().count(),
                built = built.len(),
                "restore: not every stored tab was built"
            );
        }
        if !layout.wants_secondary() {
            return;
        }
        if let Some(ratio) = layout.ratio {
            self.imp().split_ratio.set(ratio);
            self.imp().split_ratio_by_user.set(true);
            tracing::debug!(ratio, "restore: the divider ratio comes back");
        }
        let secondary_active = layout.secondary.as_ref().and_then(|p| {
            built
                .get(layout.primary.tabs.len().saturating_add(p.active))
                .cloned()
        });
        let focus_secondary = layout.focused == Role::Secondary && layout.secondary.is_some();
        let win = self.downgrade();
        let frames = std::cell::Cell::new(0_u32);
        self.add_tick_callback(move |_, _| {
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return glib::ControlFlow::Break;
            };
            frames.set(frames.get().saturating_add(1));
            let widths = win.fold_widths();
            let shown = win.imp().pane().active();
            let landed = !shown.dir_model.current_path().as_os_str().is_empty()
                && shown.pending_select_restore.borrow().is_none();
            if (widths.is_none() || !landed) && frames.get() < SETTLE_FRAMES {
                return glib::ControlFlow::Continue;
            }
            tracing::debug!(
                frames = frames.get(),
                landed,
                laid_out = widths.is_some(),
                "restore: the window settled; the secondary is decided"
            );
            win.restore_secondary(widths, secondary_active.as_ref(), focus_secondary);
            glib::ControlFlow::Break
        });
    }

    fn restore_secondary(
        &self,
        widths: Option<super::fold::Widths>,
        shown: Option<&Rc<Tab>>,
        take_focus: bool,
    ) {
        use super::fold::SplitPlan;
        let plan = widths.map(super::fold::plan_split);
        tracing::debug!(
            ?widths,
            ?plan,
            take_focus,
            "restore: deciding whether the secondary fits"
        );
        if take_focus {
            self.drop_primary_focus_landings();
        }
        if matches!(plan, Some(SplitPlan::Show)) && self.split(false, take_focus) {
            if let Some(tab) = shown.filter(|t| t.open.get()) {
                self.show_tab(tab);
            }
            if take_focus {
                self.focus_pane(PaneRole::Secondary);
            }
            tracing::info!(take_focus, "restore: the secondary is shown again");
            if !self.imp().panes.borrow().is_split() {
                tracing::warn!("restore: the secondary was shown, yet the window is not split");
            }
            return;
        }
        tracing::info!(
            ?plan,
            "restore: the secondary does not fit now; it waits folded for room"
        );
        self.imp().secondary_folded.set(true);
        self.schedule_fold_decision();
    }

    /// Focus the primary's tabs asked for with their first listing and did
    /// not get yet is dropped: the restored focus belongs to the secondary.
    fn drop_primary_focus_landings(&self) {
        for tab in self.imp().pane().tabs() {
            if let Some(state) = tab.pending_select_restore.borrow_mut().as_mut() {
                if state.had_view_focus {
                    tracing::debug!(
                        tab = tab.id.raw(),
                        "restore: the primary tab's pending focus is dropped for the secondary"
                    );
                    state.had_view_focus = false;
                }
            }
        }
    }

    /// The window's panes and tabs as `Layout` stores them; `None` when no
    /// tab has a folder yet.
    pub(crate) fn layout_snapshot(&self) -> Option<Layout> {
        let panes = self.imp().panes.borrow();
        let pane = |pane: &Rc<Pane>| -> session::Pane {
            let active = pane.active_index();
            let mut tabs = Vec::new();
            let mut stored_active = 0;
            for (index, tab) in pane.tabs().iter().enumerate() {
                let Some(folder) = self.tab_folder(tab) else {
                    tracing::debug!(
                        tab = tab.id.raw(),
                        "session: a tab without a folder yet is not stored"
                    );
                    continue;
                };
                if index <= active {
                    stored_active = tabs.len();
                }
                tabs.push(session::Tab {
                    folder: StoredPath::new(&folder),
                    home: stored_role(tab.home.get()),
                    view: stored_view(tab.current_view.get()),
                    flat: tab.flat_view.get(),
                    hidden: tab.show_hidden.get(),
                    thumb_px: tab.thumb_cell_size.get(),
                });
            }
            session::Pane {
                tabs,
                active: stored_active,
            }
        };
        let primary = pane(&panes.primary());
        if primary.tabs.is_empty() {
            return None;
        }
        let secondary = panes
            .secondary()
            .map(|p| pane(&p))
            .filter(|p| !p.tabs.is_empty());
        let imp = self.imp();
        Some(Layout {
            version: session::LAYOUT_VERSION,
            focused: if secondary.is_some() {
                stored_role(panes.focused_role())
            } else {
                Role::Primary
            },
            primary,
            secondary,
            folded: imp.secondary_folded.get(),
            ratio: imp
                .split_ratio_by_user
                .get()
                .then(|| imp.split_ratio.get())
                .filter(|r| *r > 0.0 && *r < 1.0),
        })
    }

    /// A closing window stores its layout, size and shown folder, off the
    /// main loop; the process waits for the write before it exits. The last
    /// window to close is what the next `drake` without a path brings back.
    pub(super) fn save_on_close(&self) {
        let layout = self.layout_snapshot();
        let (width, height) = self.default_size();
        let size = WindowSize {
            width,
            height,
            maximized: self.is_maximized(),
        };
        let size = (width > 0 && height > 0).then_some(size);
        if let Some(size) = size {
            crate::app::remember_window_size(size);
        }
        let folder = layout.as_ref().map(Layout::shown_folder);
        tracing::info!(
            window_id = self.window_id(),
            tabs = layout.as_ref().map(|l| l.tabs().count()),
            split = layout.as_ref().is_some_and(|l| l.secondary.is_some()),
            folded = layout.as_ref().is_some_and(|l| l.folded),
            size = ?size,
            folder = ?folder,
            "session: the closing window saves its layout"
        );
        if layout.is_none() {
            tracing::warn!(
                window_id = self.window_id(),
                "session: the closing window has no tab with a folder; its layout is not saved"
            );
        }
        let task = crate::TOKIO.spawn(async move {
            let saved = tokio::task::spawn_blocking(move || {
                let conn = crate::db::open()?;
                if let Some(layout) = &layout {
                    crate::db::ui_state_save(&conn, session::LAYOUT_KEY, &layout.encode());
                }
                if let Some(size) = size {
                    crate::db::ui_state_save(&conn, session::WINDOW_SIZE_KEY, &size.encode());
                }
                if let Some(folder) = &folder {
                    crate::db::ui_state_save(
                        &conn,
                        session::LAST_FOLDER_KEY,
                        &session::encode_folder(folder),
                    );
                }
                Ok::<(), rusqlite::Error>(())
            })
            .await;
            match saved {
                Ok(Ok(())) => tracing::debug!("session: saved"),
                Ok(Err(e)) => tracing::warn!("session: not saved, the UI database failed: {e}"),
                Err(e) => tracing::warn!("session: not saved: {e}"),
            }
        });
        super::track_cleanup(&super::SESSION_SAVES, task);
    }
}
