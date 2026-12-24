use super::{strings, DrakeWindow, Event, Rc};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use serde_json::{json, Value};

impl DrakeWindow {
    pub(crate) fn start_validation(&self) {
        let Some(path) = std::env::var_os("DRAKE_WAYLAND_TEST_SOCKET") else {
            return;
        };
        let paints = Rc::new(std::cell::Cell::new(0_u64));
        fn observe_paints(win: &DrakeWindow, paints: Rc<std::cell::Cell<u64>>) {
            if let Some(clock) = win.frame_clock() {
                clock.connect_after_paint(move |_| paints.set(paints.get().saturating_add(1)));
            }
        }
        if self.frame_clock().is_some() {
            observe_paints(self, paints.clone());
        } else {
            let paints = paints.clone();
            self.connect_map(move |win| observe_paints(win, paints.clone()));
        }
        let (tx, rx) = async_channel::bounded::<(Value, tokio::sync::oneshot::Sender<Value>)>(16);
        let (event_tx, event_rx) = async_channel::bounded(128);
        let mut events = self.core().borrow().subscribe();
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let event = event.event;
                if matches!(event, Event::JobFinished { .. }) {
                    if let Ok(value) = serde_json::to_value(event) {
                        let _ = event_tx.try_send(value);
                    }
                }
            }
        });
        crate::TOKIO.spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let listener = match tokio::net::UnixListener::bind(path) {
                Ok(listener) => listener,
                Err(e) => {
                    tracing::error!("Wayland validation socket: {e}");
                    return;
                }
            };
            let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
            loop {
                let Ok(slot) = slots.clone().acquire_owned().await else {
                    break;
                };
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let tx = tx.clone();
                crate::TOKIO.spawn(async move {
                    let _slot = slot;
                    use tokio::io::AsyncReadExt;
                    let (read, mut write) = stream.into_split();
                    let mut reader = tokio::io::BufReader::new(read).take(64 * 1024);
                    let mut line = String::new();
                    if !matches!(
                        tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            reader.read_line(&mut line)
                        )
                        .await,
                        Ok(Ok(_))
                    ) {
                        return;
                    }
                    let Ok(value) = serde_json::from_str(&line) else {
                        return;
                    };
                    let (reply, response) = tokio::sync::oneshot::channel();
                    if tx.send((value, reply)).await.is_err() {
                        return;
                    }
                    if let Ok(value) = response.await {
                        if let Ok(mut bytes) = serde_json::to_vec(&value) {
                            bytes.push(b'\n');
                            let _ = write.write_all(&bytes).await;
                        }
                    }
                });
            }
        });
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok((request, reply)) = rx.recv().await {
                if let Some(value) = process_request(&request) {
                    let _ = reply.send(value.unwrap_or_else(|message| json!({"error": message})));
                    continue;
                }
                let Some(win) = weak.upgrade() else {
                    let _ = reply.send(json!({"error": "window gone"}));
                    continue;
                };
                let value = win
                    .validation_request(&request, &event_rx, &paints)
                    .unwrap_or_else(|message| json!({"error": message}));
                let _ = reply.send(value);
            }
        });
    }

    fn validation_request(
        &self,
        request: &Value,
        events: &async_channel::Receiver<Value>,
        paints: &std::cell::Cell<u64>,
    ) -> Result<Value, String> {
        match request["action"].as_str() {
            Some("paint") => {
                self.queue_draw();
                Ok(json!({"paint_count": paints.get()}))
            }
            Some("inspect") => {
                let core = self.core();
                let c = core.borrow();
                let raw = RawPaths::default();
                let jobs: Vec<_> = c
                    .jobs
                    .iter()
                    .map(|job| {
                        json!({
                            "id": job.id, "cancelling": job.progress.is_cancelled(),
                            "bytes": job.progress.bytes(), "reversal": job.reversal.is_some(),
                            "total_bytes": job.progress.total_bytes(), "preparing": job.progress.preparing(),
                            "scan_done": job.progress.scan_done(), "compensation": job.progress.compensation(),
                        })
                    })
                    .collect();
                let rows: Vec<_> = self.imp().job_rows.borrow().iter().map(|(id, row)| {
                    let mut widgets = Vec::new();
                    let mut child = row.container.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        widgets.push(json!({
                            "type": widget.type_().name(), "width": widget.width(),
                            "mapped": widget.is_mapped(), "sensitive": widget.is_sensitive(),
                            "text": widget.downcast_ref::<gtk4::Label>().map(|l| l.text().to_string()),
                            "bounds": widget.compute_bounds(&row.container).map(|r| [r.x(), r.y(), r.width(), r.height()]),
                        }));
                    }
                    json!({
                    "id": id, "mapped": row.container.is_mapped(), "width": row.container.width(), "counter": row.counter.text().to_string(),
                    "reversal": row.reversal, "tooltip": row.counter.tooltip_text().map(|s| s.to_string()),
                    "fraction": row.bar.fraction(), "widgets": widgets,
                    "counter_ellipsized": row.counter.layout().is_ellipsized(),
                    "view": row.view.get().map(|v| format!("{v:?}")),
                })}).collect();
                let model = &self.imp().tab().dir_model;
                let paths: Vec<_> = (0..model.n_items().min(200))
                    .filter_map(|i| model.entry_at(i).map(|e| raw.token(&e.path())))
                    .collect();
                let mut terminal = Vec::new();
                while let Ok(event) = events.try_recv() {
                    terminal.push(event);
                }
                #[cfg(feature = "preview-rich")]
                let theater = self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .is_some_and(super::preview::PreviewPanel::theater_on);
                #[cfg(not(feature = "preview-rich"))]
                let theater = false;
                #[cfg(feature = "preview-rich")]
                let find = self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .map(super::preview::PreviewPanel::validation_find);
                #[cfg(not(feature = "preview-rich"))]
                let find: Option<serde_json::Value> = None;
                let preview_handle = self.imp().preview_paned.borrow().as_ref().and_then(|p| {
                    let mut child = p.first_child();
                    let mut handle = None;
                    while let Some(c) = child {
                        if c.type_().name() == "GtkPanedHandle" {
                            handle = Some(c.clone());
                        }
                        child = c.next_sibling();
                    }
                    let b = handle?.compute_bounds(self)?;
                    Some(
                        json!({"x": b.x() + b.width() / 2.0, "y": b.y() + b.height() / 2.0,
                                "list_width": p.start_child().map(|c| c.width()),
                                "list_mapped": p.start_child().map(|c| c.is_mapped())}),
                    )
                });
                let file_list_mapped = self
                    .imp()
                    .file_view_probe
                    .borrow()
                    .as_ref()
                    .map(gtk4::prelude::WidgetExt::is_mapped);
                let mut state = json!({
                    "paint_count": paints.get(), "width": self.width(), "height": self.height(),
                    "mapped": self.is_mapped(), "title": self.title().map(|s| s.to_string()),
                    "snapshot": raw.view(c.snapshot()), "model_path": raw.token(&model.current_path()), "paths": paths,
                    "nav_history": raw.tokens(&self.imp().tab().nav_history.borrow()),
                    "history_depth": c.undo.len(), "history": c.undo.display().to_string(),
                    "jobs": jobs, "rows": rows, "gate": crate::ops::wayland_test::status()?,
                    "events": terminal,
                    "config": {
                        "accent": crate::config::active_theme_vars().get("accent"),
                        "folders_first": crate::config::get().view.folders_first,
                        "type_ahead_ms": crate::config::get().typing.type_ahead_ms,
                        "columns": crate::config::get().columns.order,
                        "copy_keys": crate::config::get().bindings.get("copy").cloned(),
                        "bindings": crate::config::get().bindings.clone(),
                    },
                    "keys": {
                        "presses": self.imp().key_presses_seen.borrow().clone(),
                        "actions": self.imp().actions_run.borrow().clone(),
                        "scope": self.binding_context()
                            .map(|(s, _)| crate::core::binding::DRAKE.scope_def(s).name),
                        "popup_open": self.popup_open(),
                        "view": format!("{:?}", self.imp().tab().current_view.get()),
                        "preview_visible": self.imp().preview_panel.borrow().as_ref().is_some_and(|p| p.widget().is_visible()),
                        "preview_position": self.imp().preview_paned.borrow().as_ref().map(gtk4::Paned::position),
                        "focus": gtk4::prelude::GtkWindowExt::focus(self).map(|w| w.type_().name().to_string()),
                        "focus_region": crate::window::focus::owning_region(self).map(|w| w.widget_name().to_string()),
                        "window_id": c.window_id,
                        "active": self.is_active(),
                        "header_focus": crate::window::focus::owning_region(self)
                            .filter(|r| r.widget_name() == "header")
                            .and_then(|r| gtk4::prelude::GtkWindowExt::focus(self).and_then(|f|
                                crate::window::focus::focusable_descendants(&r).iter()
                                    .position(|w| w == &f || f.is_ancestor(w)))),
                        "sidebar_selected": self.imp().sidebar.borrow().as_ref()
                            .and_then(|s| s.widget().selected_row()).map(|r| r.index()),
                        "sidebar_row": gtk4::prelude::GtkWindowExt::focus(self)
                            .and_then(|w| w.downcast::<gtk4::ListBoxRow>().ok()).map(|r| r.index()),
                        "focus_name": gtk4::prelude::GtkWindowExt::focus(self).map(|w| w.widget_name().to_string()),
                        "widget": format!("{:?}", self.focus_widget_class()),
                        "theater": theater,
                        "cursor": self.focus_is_in_file_view().then(|| self.focused_path()).flatten().map(|p| raw.token(&p)),
                        "cursor_placed": self.imp().tab().cursor_placed.get(),
                        "focus_visible": gtk4::prelude::GtkWindowExt::gets_focus_visible(self),
                        "renaming": self.editing_name_cell()
                            .map(|c| if c.editing_inline() { "inline" } else { "popover" }),
                        "boundary": self.focus_in_popover(),
                        "find": find,
                        "focus_label": gtk4::prelude::GtkWindowExt::focus(self)
                            .and_then(|w| w.downcast::<gtk4::Button>().ok())
                            .and_then(|b| first_label(b.upcast_ref())),
                    },
                    "path_selected": self.imp().path_bar.borrow().as_ref().and_then(super::path_bar::PathBar::validation_selected),
                    "path_text": self.imp().path_bar.borrow().as_ref().and_then(super::path_bar::PathBar::validation_text),
                    "path_editing": self.imp().path_bar.borrow().as_ref().is_some_and(super::path_bar::PathBar::is_editing),
                });
                state["keys"]["focus_text"] = json!(gtk4::prelude::GtkWindowExt::focus(self)
                    .and_then(|w| w.downcast::<gtk4::Editable>().ok())
                    .map(|e| e.text().to_string()));
                state["model_loaded"] = json!(model.is_loaded());
                state["tabs"] = self.validation_tabs(&raw);
                state["listings_held"] = json!(crate::ops::wayland_test::held_listings());
                state["marks_gen"] = json!(self.imp().tab().marks_gen.get());
                state["marked"] = json!(raw.tokens(&self.selected_paths()));
                state["keys"]["preview_handle"] = json!(preview_handle);
                state["keys"]["file_list_mapped"] = json!(file_list_mapped);
                state["keys"]["headers_focusable"] =
                    json!(self.imp().tab().detail_view.borrow().as_ref().map(|dv| dv
                        .header_titles()
                        .iter()
                        .any(gtk4::prelude::WidgetExt::is_focusable)));
                state["preview_rich"] = json!(cfg!(feature = "preview-rich"));
                state["git"] = json!(cfg!(feature = "git"));
                state["keys"]["status_text"] = json!(self
                    .imp()
                    .status_bar
                    .borrow()
                    .as_ref()
                    .map(|b| b.text().to_string()));
                state["keys"]["preview_path"] = json!(self
                    .imp()
                    .last_preview_path
                    .borrow()
                    .as_deref()
                    .map(|p| raw.token(p)));
                #[cfg(feature = "preview-rich")]
                {
                    state["keys"]["preview_web"] = json!(self
                        .imp()
                        .preview_panel
                        .borrow()
                        .as_ref()
                        .and_then(super::preview::PreviewPanel::validation_web_bounds));
                    state["keys"]["preview_toggles"] = json!(self
                        .imp()
                        .preview_panel
                        .borrow()
                        .as_ref()
                        .map(super::preview::PreviewPanel::validation_toggles));
                }
                state["keys"]["transport"] = transport_state(self);
                state["keys"]["preview_content"] = json!(self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .map(super::preview::PreviewPanel::validation_content));
                state["keys"]["sidebar_hidden"] = json!(self.imp().sidebar_hidden.get());
                state["keys"]["shelf_item"] =
                    json!(self.focused_shelf_item().map(|p| raw.token(&p)));
                state["shelf"] = json!(raw.tokens(&self.core().borrow().shelf));
                state["config"]["min_file_view_px"] =
                    json!(crate::config::get().sidebar.min_file_view_px);
                state["config"]["additive_bulk"] =
                    json!(crate::config::get().selection.additive_bulk);
                state["config"]["external_links"] =
                    json!(crate::config::get().preview.external_links);
                state["config"]["start_mode"] = json!(crate::config::get().drake.mode.clone());
                state["config"]["mutate_ms"] = json!(crate::config::get().timeouts.mutate_ms);
                state["config"]["search_end_on_focus_leave"] =
                    json!(crate::config::get().search.end_on_focus_leave);
                state["config"]["flat_max_entries"] = json!(crate::config::get().flat.max_entries);
                state["config"]["recursive_match"] =
                    json!(crate::config::get().recursive.match_mode.clone());
                state["config"]["recursive_max_entries"] =
                    json!(crate::config::get().recursive.max_entries);
                let mut links = serde_json::Map::new();
                let mut link_cells = serde_json::Map::new();
                let mut type_cut = serde_json::Map::new();
                for i in 0..super::saturating_u32(model.row_count().min(100_000)) {
                    let Some(e) = model.entry_at(i) else { continue };
                    if e.link_kind() != crate::model::file_entry::LinkKind::No && links.len() < 200
                    {
                        links.insert(
                            e.path().display().to_string(),
                            json!(format!("{:?}", e.link_kind())),
                        );
                        link_cells.insert(
                            e.path().display().to_string(),
                            json!([e.type_text(), e.size_text()]),
                        );
                        // Whether the shown row cuts its Type text (None: no row).
                        let cut = self
                            .imp()
                            .tab()
                            .detail_view
                            .borrow()
                            .as_ref()
                            .and_then(|dv| dv.row_widget(&e.path()))
                            .and_then(|row| {
                                row.downcast::<super::views::detail_row::DetailRow>().ok()
                            })
                            .and_then(|row| row.text_cut("type"));
                        type_cut.insert(e.path().display().to_string(), json!(cut));
                    }
                }
                state["links"] = serde_json::Value::Object(links);
                state["link_cells"] = serde_json::Value::Object(link_cells);
                state["link_type_cut"] = serde_json::Value::Object(type_cut);
                // Shown rows out of ascending size order, over the whole
                // list (`sorted_paths` shows only its start).
                state["size_order_breaks"] =
                    json!(self.imp().tab().selection.borrow().as_ref().map_or(0, |s| {
                        let sizes: Vec<_> = (0..s.n_items())
                            .filter_map(|i| s.item(i).and_downcast::<crate::model::FileEntry>())
                            .map(|e| e.sort_key_of("size").0)
                            .collect();
                        sizes.windows(2).filter(|w| w[0] > w[1]).count()
                    }));
                state["shown_rows"] = json!(self.shown_row_count());
                state["sorted_paths"] = json!(self
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .map_or_default(|s| (0..s.n_items().min(200))
                        .filter_map(|i| s.item(i).and_downcast::<crate::model::FileEntry>())
                        .map(|e| e.path().display().to_string())
                        .collect::<Vec<_>>()));
                state["favorites"] =
                    json!(self.imp().sidebar.borrow().as_ref().map_or_default(|s| s
                        .favorites()
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()));
                state["meta_loaded"] = json!(self
                    .imp()
                    .tab()
                    .dir_model
                    .imp()
                    .items
                    .borrow()
                    .iter()
                    .filter(|e| e.meta_loaded())
                    .count());
                let (live, ever, reachable) = crate::window::lifecycle::counts();
                state["windows"] = json!({"live": live, "ever": ever, "reachable": reachable,
                                          "parked_cores": crate::window::parked_cores()});
                state["identity"] = json!({
                    "window": self.window_id(),
                    "core": self.core().borrow().window_id,
                    "dir_model": self.imp().tab().dir_model.window_id(),
                    "sort_model": self.imp().tab().sort_model.borrow().as_ref().and_then(crate::model::sorted::SortedModel::window),
                    "thumbnail_view": self.imp().tab().thumbnail_view.borrow().as_ref().map(super::views::thumbnail::ThumbnailView::window_id),
                });
                state["config"]["zoxide_add"] = json!(crate::config::get().zoxide.add);
                state["config"]["zoxide_query"] = json!(crate::config::get().zoxide.query);
                state["effect_rows"] = json!(self
                    .imp()
                    .effect_rows
                    .borrow()
                    .iter()
                    .filter(|(_, r)| r.container.is_mapped())
                    .map(|(k, _)| format!("{k:?}"))
                    .collect::<Vec<_>>());
                state["keys"]["status_message"] = json!({
                    "active": self.imp().status_active.get(),
                    "expired": self.imp().status_expired.get(),
                    "hovered": self.imp().status_hovered.get(),
                });
                state["flat"] = json!({
                    "on": self.imp().tab().dir_model.is_flat(),
                    "dirs": self.imp().tab().dir_model.flat_dirs(),
                    "end": self.imp().tab().dir_model.flat_end().map(|end| {
                        use crate::model::dir_model::FlatEnd;
                        match end {
                            FlatEnd::Complete => json!({"kind": "complete"}),
                            FlatEnd::Partial(u) => json!({
                                "kind": "partial", "dirs": u.dirs, "entries": u.entries,
                                "first": u.first.as_ref().map(|(p, _)| p.to_string_lossy().into_owned()),
                                "reason": u.first.map(|(_, why)| why),
                            }),
                            FlatEnd::Capped(cause) => {
                                use crate::model::walk_helper::CapCause;
                                match cause {
                                    CapCause::Rows => json!({"kind": "capped", "cause": "rows"}),
                                    CapCause::Queue(why) => json!({"kind": "capped", "cause": "queue", "reason": why}),
                                }
                            }
                            FlatEnd::Failed(why) => json!({"kind": "failed", "reason": why}),
                            FlatEnd::Cancelled => json!({"kind": "cancelled"}),
                        }
                    }),
                });
                state["keys"]["mode_indicator"] = json!(self
                    .imp()
                    .mode_indicator
                    .borrow()
                    .as_ref()
                    .filter(|l| l.is_visible())
                    .map(|l| l.text().to_string()));
                state["keys"]["cursor_frame"] = json!(self.has_css_class("cursor-frame"));
                state["keys"]["search"] = self.search_validation_state();
                state["keys"]["recursive"] = self.recursive_validation_state(&raw);
                raw.restore(&mut state);
                Ok(state)
            }
            Some("path" | "type") => {
                let text = request["text"].as_str().ok_or("path text missing")?;
                let bar = self
                    .imp()
                    .path_bar
                    .borrow()
                    .clone()
                    .ok_or("path bar absent")?;
                bar.validation_type(text, request["action"] == "path")?;
                Ok(json!({"ok": true}))
            }
            Some("cancel") => {
                let id = request["id"].as_str().ok_or("job id missing")?;
                let id = uuid::Uuid::parse_str(id).map_err(|e| e.to_string())?;
                let row = self
                    .imp()
                    .job_rows
                    .borrow()
                    .get(&id)
                    .map(|r| r.container.clone())
                    .ok_or("job row absent")?;
                let mut child = row.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if let Ok(button) = widget.downcast::<gtk4::Button>() {
                        let sensitive = button.is_sensitive();
                        if sensitive {
                            button.emit_clicked();
                        }
                        return Ok(json!({"ok": true, "activated": sensitive}));
                    }
                }
                Err("cancel button absent".into())
            }
            Some("cancel-effect") => {
                let kind = request["kind"].as_str().ok_or("effect kind missing")?;
                let row = self
                    .imp()
                    .effect_rows
                    .borrow()
                    .iter()
                    .find(|(k, _)| format!("{k:?}") == kind)
                    .map(|(_, r)| r.container.clone())
                    .ok_or("effect row absent")?;
                let mut child = row.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if let Ok(button) = widget.downcast::<gtk4::Button>() {
                        let sensitive = button.is_sensitive();
                        if sensitive {
                            button.emit_clicked();
                        }
                        return Ok(json!({"ok": true, "activated": sensitive}));
                    }
                }
                Err("cancel button absent".into())
            }
            Some("click-label") => {
                fn has_label(widget: &gtk4::Widget, label: &str) -> bool {
                    if widget
                        .downcast_ref::<gtk4::Label>()
                        .is_some_and(|l| l.text() == label)
                    {
                        return true;
                    }
                    let mut child = widget.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if has_label(&widget, label) {
                            return true;
                        }
                    }
                    false
                }
                fn find(
                    widget: &gtk4::Widget,
                    label: &str,
                    any_state: bool,
                ) -> Option<gtk4::Button> {
                    if let Some(button) = widget.downcast_ref::<gtk4::Button>() {
                        if button.is_mapped()
                            && (any_state || button.is_sensitive())
                            && has_label(widget, label)
                        {
                            return Some(button.clone());
                        }
                    }
                    let mut child = widget.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if let Some(button) = find(&widget, label, any_state) {
                            return Some(button);
                        }
                    }
                    None
                }
                let label = request["label"].as_str().ok_or("button label missing")?;
                // A mapped popover button may still be clipped by its scrolled page.
                if request["look"].as_bool().unwrap_or(false) {
                    let button =
                        find(self.upcast_ref(), label, true).ok_or("mapped button absent")?;
                    let page = button
                        .ancestor(gtk4::ScrolledWindow::static_type())
                        .unwrap_or_else(|| self.clone().upcast::<gtk4::Widget>());
                    let bounds = button
                        .compute_bounds(&page)
                        .ok_or("button bounds unknown")?;
                    let inside = bounds.y() >= 0.0
                        && bounds.y() + bounds.height() <= super::px_f32(page.height())
                        && bounds.x() >= 0.0
                        && bounds.x() + bounds.width() <= super::px_f32(page.width());
                    return Ok(
                        json!({"ok": true, "in_view": inside, "sensitive": button.is_sensitive()}),
                    );
                }
                let button = find(self.upcast_ref(), label, false).ok_or("mapped button absent")?;
                button.emit_clicked();
                Ok(json!({"ok": true}))
            }
            Some("label" | "link-notes") => {
                fn place(label: &gtk4::Label) -> Option<(f64, f64)> {
                    let native = label.native()?;
                    let bounds = label.compute_bounds(&native)?;
                    // Half the label's height plus 12 px in from its start edge, vertically centred:
                    // a point on the text even when the label is wider than what it shows.
                    let (x, y) = (
                        f64::from(bounds.x() + bounds.height() / 2.0) + 12.0,
                        f64::from(bounds.y() + bounds.height() / 2.0),
                    );
                    match native.surface()?.downcast::<gtk4::gdk::Popup>() {
                        Ok(popup) => {
                            let (ox, oy) = native.surface_transform();
                            let (wx, wy) = label
                                .root()
                                .and_then(|r| r.downcast::<gtk4::Window>().ok())
                                .map_or((0.0, 0.0), |w| {
                                    gtk4::prelude::NativeExt::surface_transform(&w)
                                });
                            Some((
                                f64::from(popup.position_x()) + ox - wx + x,
                                f64::from(popup.position_y()) + oy - wy + y,
                            ))
                        }
                        Err(_) => Some((x, y)),
                    }
                }
                fn describe(label: &gtk4::Label) -> serde_json::Value {
                    let tone = ["info", "warn", "danger"]
                        .into_iter()
                        .find(|c| label.has_css_class(c))
                        .unwrap_or("");
                    let at = place(label);
                    json!({
                        "text": label.text().to_string(), "tone": tone,
                        "x": at.map(|c| c.0), "y": at.map(|c| c.1),
                        "confirming": label.has_css_class("drake-copied"),
                    })
                }
                fn collect(
                    widget: &gtk4::Widget,
                    wanted: &dyn Fn(&gtk4::Label) -> bool,
                    out: &mut Vec<serde_json::Value>,
                ) {
                    if let Some(label) = widget.downcast_ref::<gtk4::Label>() {
                        if label.is_mapped() && wanted(label) {
                            out.push(describe(label));
                        }
                    }
                    let mut child = widget.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        collect(&widget, wanted, out);
                    }
                }
                let mut found = Vec::new();
                if request["action"].as_str() == Some("label") {
                    let text = request["text"]
                        .as_str()
                        .ok_or("label text missing")?
                        .to_string();
                    collect(self.upcast_ref(), &|l| l.text() == text, &mut found);
                    return found
                        .into_iter()
                        .next()
                        .ok_or_else(|| "no mapped label with that text".into());
                }
                collect(
                    self.upcast_ref(),
                    &|l| l.widget_name() == "drake-note-line" && !l.text().is_empty(),
                    &mut found,
                );
                Ok(json!({"ok": true, "notes": found}))
            }
            Some("listing-hold") => {
                crate::ops::wayland_test::hold_listings(request["on"].as_bool().unwrap_or(true))?;
                Ok(json!({"ok": true}))
            }
            Some("listing-release") => {
                crate::ops::wayland_test::release_listing(
                    request["seq"].as_u64().ok_or("seq missing")?,
                )?;
                Ok(json!({"ok": true}))
            }
            Some("selection-reply-delay") => {
                let ms = request["ms"].as_u64().ok_or("delay ms missing")?;
                super::key_router::SELECTION_REPLY_DELAY_MS
                    .store(ms, std::sync::atomic::Ordering::Relaxed);
                Ok(json!({"ok": true}))
            }
            Some("hide-focus-ring") => {
                gtk4::prelude::GtkWindowExt::set_focus_visible(self, false);
                Ok(json!({"ok": true}))
            }
            Some("click") => {
                let path = RawPaths::parse(&request["path"]).ok_or("path missing")?;
                let mut mods = gtk4::gdk::ModifierType::empty();
                if request["shift"].as_bool().unwrap_or(false) {
                    mods |= gtk4::gdk::ModifierType::SHIFT_MASK;
                }
                if request["ctrl"].as_bool().unwrap_or(false) {
                    mods |= gtk4::gdk::ModifierType::CONTROL_MASK;
                }
                self.select_path_with_modifiers(&path, mods);
                Ok(json!({"ok": true}))
            }
            Some("present-surface") => {
                use crate::window::popup::{actions::Role, Surface};
                let title = request["title"]
                    .as_str()
                    .unwrap_or("test surface")
                    .to_string();
                tracing::debug!(title, "validation: present test surface");
                Surface::centred(title)
                    .action_close(Role::Cancel, strings::LBL_CANCEL)
                    .present(self);
                Ok(json!({"ok": true}))
            }
            Some("row-in-view") => {
                let path = RawPaths::parse(&request["path"]).ok_or("path missing")?;
                let bounds = self.row_bounds_in_view(&path);
                let inside = bounds.is_some();
                let centre = bounds.map(|b| {
                    (
                        f64::from(b.x() + b.width().min(200.0) / 2.0),
                        f64::from(b.y() + b.height() / 2.0),
                    )
                });
                // The same point in window coordinates, for real pointer input.
                let scroll = self.imp().tab().file_scroll.borrow().clone();
                let window = centre.zip(scroll).and_then(|((x, y), scroll)| {
                    #[allow(clippy::cast_possible_truncation)]
                    let point = gtk4::graphene::Point::new(x as f32, y as f32);
                    scroll.compute_point(self, &point)
                });
                Ok(json!({
                    "ok": true, "in_view": inside, "x": centre.map(|c| c.0), "y": centre.map(|c| c.1),
                    "window_x": window.map(|p| p.x()), "window_y": window.map(|p| p.y()),
                }))
            }
            Some("context-click") => {
                let x = request["x"].as_f64().ok_or("x missing")?;
                let y = request["y"].as_f64().ok_or("y missing")?;
                self.show_row_context_menu_at(x, y);
                Ok(json!({"ok": true}))
            }
            Some("bookmark") => {
                let path = std::path::PathBuf::from(
                    request["path"].as_str().ok_or("bookmark path missing")?,
                );
                let edit = match request["op"].as_str() {
                    Some("add") => crate::window::sidebar::BookmarkEdit::Add(path),
                    Some("remove") => crate::window::sidebar::BookmarkEdit::Remove(path),
                    Some("pin") => crate::window::sidebar::BookmarkEdit::Pin {
                        paths: vec![path],
                        before: None,
                    },
                    _ => return Err("bookmark op must be add, remove or pin".into()),
                };
                self.request_bookmark_edit(edit);
                Ok(json!({"ok": true}))
            }
            _ => Err("unknown validation action".into()),
        }
    }
}

fn process_request(request: &Value) -> Option<Result<Value, String>> {
    Some(match request["action"].as_str() {
        Some("lifecycle") => {
            let (live, ever, reachable) = crate::window::lifecycle::counts();
            let components: serde_json::Map<String, Value> = crate::window::lifecycle::components()
                .into_iter()
                .map(|(name, (ever, reachable))| {
                    (
                        name.to_string(),
                        json!({"ever": ever, "reachable": reachable}),
                    )
                })
                .collect();
            Ok(json!({"live": live, "ever": ever, "reachable": reachable,
                      "components": components,
                      "parked_cores": crate::window::parked_cores(),
                      "gate": crate::ops::wayland_test::status().ok()}))
        }
        Some("arm") => request["name"]
            .as_str()
            .ok_or_else(|| "gate name missing".to_string())
            .and_then(crate::ops::wayland_test::arm)
            .map(|()| json!({"ok": true})),
        Some("trash-hold") => request["hold"]
            .as_str()
            .ok_or_else(|| "hold missing".to_string())
            .and_then(crate::ops::wayland_test::arm_trash_hold)
            .map(|()| json!({"ok": true})),
        Some("hold-slots") => {
            crate::ops::jobs::hold_slots(request["hold"].as_bool().unwrap_or(true))
                .map(|held| json!({"held": held}))
        }
        Some("release") => {
            crate::ops::wayland_test::release(request["fail"].as_bool().unwrap_or(false))
                .map(|()| json!({"ok": true}))
        }
        _ => return None,
    })
}

/// The media transport strip as drawn: the play button's, the seek trough's
/// and its knob's bounds in window coordinates, the colour the trough
/// paints, and the theme's two surfaces it sits on. Null without a mapped
/// strip.
fn transport_state(win: &DrakeWindow) -> Value {
    fn find(w: &gtk4::Widget, class: &str) -> Option<gtk4::Widget> {
        if w.has_css_class(class) && w.is_mapped() {
            return Some(w.clone());
        }
        std::iter::successors(w.first_child(), gtk4::Widget::next_sibling)
            .find_map(|c| find(&c, class))
    }
    fn named(w: &gtk4::Widget, css: &str) -> Option<gtk4::Widget> {
        if w.css_name() == css {
            return Some(w.clone());
        }
        std::iter::successors(w.first_child(), gtk4::Widget::next_sibling)
            .find_map(|c| named(&c, css))
    }
    fn first_colour(node: &gtk4::gsk::RenderNode) -> Option<[f32; 4]> {
        use gtk4::gsk::{self, RenderNodeType as T};
        let child = |n: Option<gsk::RenderNode>| n.and_then(|n| first_colour(&n));
        match node.node_type() {
            T::ColorNode => node.downcast_ref::<gsk::ColorNode>().map(|c| {
                let c = c.color();
                [c.red(), c.green(), c.blue(), c.alpha()]
            }),
            T::ContainerNode => node
                .downcast_ref::<gsk::ContainerNode>()
                .and_then(|c| (0..c.n_children()).find_map(|i| first_colour(&c.child(i)))),
            T::TransformNode => child(
                node.downcast_ref::<gsk::TransformNode>()
                    .map(gsk::TransformNode::child),
            ),
            T::ClipNode => child(
                node.downcast_ref::<gsk::ClipNode>()
                    .map(gsk::ClipNode::child),
            ),
            T::RoundedClipNode => child(
                node.downcast_ref::<gsk::RoundedClipNode>()
                    .map(gsk::RoundedClipNode::child),
            ),
            T::OpacityNode => child(
                node.downcast_ref::<gsk::OpacityNode>()
                    .map(gsk::OpacityNode::child),
            ),
            _ => None,
        }
    }
    let root: &gtk4::Widget = win.upcast_ref();
    let Some(strip) = find(root, "preview-transport") else {
        return Value::Null;
    };
    let bounds = |w: &gtk4::Widget| {
        w.compute_bounds(root)
            .map(|b| [b.x(), b.y(), b.width(), b.height()])
    };
    let play = strip.first_child().filter(|c| c.css_name() == "button");
    let trough = named(&strip, "trough");
    let slider = trough.as_ref().and_then(|t| named(t, "slider"));
    let trough_bg = trough.as_ref().and_then(|t| {
        let paintable = gtk4::WidgetPaintable::new(Some(t));
        let snapshot = gtk4::Snapshot::new();
        paintable.snapshot(&snapshot, f64::from(t.width()), f64::from(t.height()));
        snapshot.to_node().and_then(|n| first_colour(&n))
    });
    let vars = crate::config::active_theme_vars();
    json!({
        "play": play.as_ref().and_then(bounds),
        "trough": trough.as_ref().and_then(bounds),
        "slider": slider.as_ref().and_then(bounds),
        "trough_bg": trough_bg,
        "bg": vars.get("bg"),
        "bg_raised": vars.get("bg-raised"),
    })
}

fn first_label(w: &gtk4::Widget) -> Option<String> {
    use gtk4::prelude::*;
    if let Some(l) = w.downcast_ref::<gtk4::Label>() {
        return Some(l.text().to_string());
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(t) = first_label(&c) {
            return Some(t);
        }
        child = c.next_sibling();
    }
    None
}

/// Paths for the inspect reply, which is JSON: a UTF-8 path stays text, any
/// other path is reported as `{"bytes": [...], "lossy": "..."}`, its exact
/// bytes and a readable form. Serde refuses a path that is not UTF-8, so such
/// a path first stands in as a token holding a NUL, which no path contains,
/// and [`RawPaths::restore`] puts the bytes in its place.
#[derive(Default)]
pub(super) struct RawPaths {
    raw: std::cell::RefCell<Vec<std::path::PathBuf>>,
}

const RAW_PATH_TOKEN: &str = "\0drake-raw-path:";

impl RawPaths {
    /// `path` itself when it is UTF-8, else its token.
    pub(super) fn token(&self, path: &std::path::Path) -> std::path::PathBuf {
        if path.to_str().is_some() {
            return path.to_path_buf();
        }
        let mut raw = self.raw.borrow_mut();
        let index = raw.len();
        raw.push(path.to_path_buf());
        std::path::PathBuf::from(format!("{RAW_PATH_TOKEN}{index}"))
    }

    pub(super) fn tokens(&self, paths: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
        paths.iter().map(|p| self.token(p)).collect()
    }

    /// The window's snapshot with every path through [`RawPaths::token`].
    pub(super) fn view(
        &self,
        mut view: crate::core::state::StateView,
    ) -> crate::core::state::StateView {
        view.cwd = self.token(&view.cwd);
        view.selection = self.tokens(&view.selection);
        view.shelf = self.tokens(&view.shelf);
        if let Some(clipboard) = view.clipboard.as_mut() {
            clipboard.paths = self.tokens(&clipboard.paths);
        }
        for tab in view.panes.iter_mut().flat_map(|p| p.tabs.iter_mut()) {
            tab.cwd = self.token(&tab.cwd);
        }
        view
    }

    /// A path a request names: text, or `{"bytes": [...]}` as inspect reports
    /// a path that is not UTF-8.
    pub(super) fn parse(value: &Value) -> Option<std::path::PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        if let Some(text) = value.as_str() {
            return Some(text.into());
        }
        let bytes = value["bytes"]
            .as_array()?
            .iter()
            .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
            .collect::<Option<Vec<u8>>>()?;
        Some(std::ffi::OsString::from_vec(bytes).into())
    }

    /// Replaces every token string in `value` with its path's bytes.
    pub(super) fn restore(&self, value: &mut Value) {
        use std::os::unix::ffi::OsStrExt;
        match value {
            Value::String(text) => {
                let Some(index) = text
                    .strip_prefix(RAW_PATH_TOKEN)
                    .and_then(|i| i.parse::<usize>().ok())
                else {
                    return;
                };
                if let Some(path) = self.raw.borrow().get(index) {
                    *value = json!({
                        "bytes": path.as_os_str().as_bytes(),
                        "lossy": path.to_string_lossy(),
                    });
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.restore(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.restore(v)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_path_that_is_not_utf8_is_reported_with_its_bytes() {
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/d/bad-\xff\xfe.txt"));
        let raw = RawPaths::default();
        let mut value = json!({
            "good": raw.token(Path::new("/d/good.txt")),
            "paths": raw.tokens(&[bad.clone(), PathBuf::from("/d/x")]),
            "nested": {"cursor": Some(raw.token(&bad))},
            "text": "\0drake-raw-path:99",
        });
        raw.restore(&mut value);
        let bytes =
            json!({"bytes": b"/d/bad-\xff\xfe.txt", "lossy": "/d/bad-\u{fffd}\u{fffd}.txt"});
        assert_eq!(value["good"], "/d/good.txt");
        assert_eq!(value["paths"], json!([bytes.clone(), "/d/x"]));
        assert_eq!(value["nested"]["cursor"], bytes);
        assert_eq!(
            value["text"], "\0drake-raw-path:99",
            "an unknown token stays"
        );
        assert_eq!(RawPaths::parse(&value["nested"]["cursor"]), Some(bad));
        assert_eq!(
            RawPaths::parse(&value["good"]),
            Some(PathBuf::from("/d/good.txt"))
        );
        assert_eq!(RawPaths::parse(&json!({"bytes": [256]})), None);
    }
}
