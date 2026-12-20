use std::rc::Rc;

use gtk4::prelude::*;

use super::list::{self, List};
use super::pages::Pages;

pub enum Page {
    Submenu(List),
    Picker(List),
}

type ActivateFn = Box<dyn Fn(&str)>;

pub struct Menu {
    root: List,
    pages: Vec<(String, Page)>,
    on_activate: Option<ActivateFn>,
    on_close: Option<Box<dyn Fn()>>,
}

impl Menu {
    pub fn new(root: List) -> Self {
        Menu {
            root,
            pages: Vec::new(),
            on_activate: None,
            on_close: None,
        }
    }

    #[must_use]
    pub fn drill(mut self, id: impl Into<String>, page: Page) -> Self {
        self.pages.push((id.into(), page));
        self
    }

    #[must_use]
    pub fn on_activate<F: Fn(&str) + 'static>(mut self, f: F) -> Self {
        self.on_activate = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_close<F: Fn() + 'static>(mut self, f: F) -> Self {
        self.on_close = Some(Box::new(f));
        self
    }

    pub fn present(self, anchor: &impl IsA<gtk4::Widget>, x: f64, y: f64) {
        let popover = gtk4::Popover::new();
        #[cfg(feature = "test-hooks")]
        crate::window::lifecycle::component("menu", &popover);
        popover.set_parent(anchor);
        let binding_window = anchor
            .as_ref()
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok());
        if let Some(win) = &binding_window {
            win.register_binding_scope(
                &popover,
                if self.root.is_filtered() {
                    "picker"
                } else {
                    "menu"
                },
            );
            win.key_interrupt(crate::core::binding::Interrupt::PopupOpened);
        }
        popover.set_has_arrow(false);
        // Autohide grabs input and steals focus from the picker's search entry.
        // Manual Esc and outside-click dismissal preserves typing in the filter.
        popover.set_autohide(false);
        popover.add_css_class("drake-surface");
        popover.add_css_class("anchored");
        // Pointer coordinates inside the anchor fit i32; `as` saturates otherwise.
        #[allow(clippy::cast_possible_truncation)]
        let rect = gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1);
        popover.set_pointing_to(Some(&rect));

        let on_activate: Rc<Option<ActivateFn>> = Rc::new(self.on_activate);
        let popover_w = popover.downgrade();

        // Register every page before popup(): changing the child tree while open
        // recreates the surface. Pages owns the stable root box for page 0.
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        root_box.add_css_class("drake-list");
        let pages = Pages::new(root_box.upcast_ref());
        popover.set_child(Some(&pages.widget()));
        // GTK won't resize an open popup for a page switch unless it falls below
        // its minimum; Pages keeps that minimum tiny, so explicitly re-present.
        if let Ok(stack) = pages.widget().downcast::<gtk4::Stack>() {
            let popover_w = popover.downgrade();
            stack.connect_visible_child_notify(move |_| {
                if let Some(p) = popover_w
                    .upgrade()
                    .filter(gtk4::prelude::WidgetExt::is_mapped)
                {
                    tracing::debug!("menu: page switched → re-present popover");
                    p.present();
                }
            });
        }

        if self.root.is_filtered() {
            let on_pick: Rc<dyn Fn(&str)> = {
                let on_activate = on_activate.clone();
                let popover = popover_w.clone();
                Rc::new(move |id: &str| {
                    tracing::debug!(
                        id,
                        "menu close-path: root picker pick → on_activate + popdown"
                    );
                    if let Some(f) = on_activate.as_ref() {
                        f(id);
                    }
                    if let Some(p) = popover.upgrade() {
                        p.popdown();
                    }
                })
            };
            let on_dismiss: Rc<dyn Fn()> = {
                let popover = popover_w.clone();
                Rc::new(move || {
                    if let Some(p) = popover.upgrade() {
                        p.popdown();
                    }
                })
            };
            root_box.append(&list::build_root_picker(
                &self.root,
                list::PickerHooks {
                    on_pick,
                    on_dismiss,
                },
            ));
        } else {
            fill_menu_rows(
                &root_box,
                &self.root,
                None,
                &pages,
                &on_activate,
                &popover_w,
            );
        }

        for (id, page) in &self.pages {
            let widget = build_drill_page(page, &pages, &on_activate, &popover_w);
            if matches!(page, Page::Picker(_)) {
                if let Some(win) = &binding_window {
                    win.register_binding_scope(&widget, "menu.picker");
                }
            }
            pages.add_page(id, &widget);
        }

        if let Some(win) = &binding_window {
            win.route_popover_keys(&popover);
        }
        super::keys::register(
            &popover,
            Rc::new(MenuSurface {
                pages: pages.clone(),
                popover: popover.downgrade(),
            }),
        );

        // Defer and recheck focus loss: drilling briefly moves focus between pages
        // inside the popover and must not dismiss the menu.
        {
            let popover_w = popover.downgrade();
            let focus = gtk4::EventControllerFocus::new();
            focus.connect_leave(move |ctrl| {
                let ctrl = ctrl.clone();
                let popover_w = popover_w.clone();
                gtk4::glib::idle_add_local_once(move || {
                    if ctrl.contains_focus() {
                        return;
                    }
                    if let Some(p) = popover_w.upgrade() {
                        if p.is_mapped() {
                            tracing::debug!("menu close-path: focus left the popover → popdown");
                            p.popdown();
                        }
                    }
                });
            });
            popover.add_controller(focus);
        }

        // Capture every toplevel press without claiming it: empty space and the
        // read-only preview may not move focus. Defer popdown so the target still
        // receives the click before the menu closes.
        let toplevel = anchor.root().and_downcast::<gtk4::Window>();
        let outside = gtk4::GestureClick::new();
        outside.set_button(0);
        outside.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let popover_w = popover.downgrade();
            outside.connect_pressed(move |_, _, _, _| {
                let popover_w = popover_w.clone();
                gtk4::glib::idle_add_local_once(move || {
                    if let Some(p) = popover_w.upgrade() {
                        if p.is_mapped() {
                            tracing::debug!("menu close-path: press outside the popover → popdown");
                            p.popdown();
                        }
                    }
                });
            });
        }
        if let Some(root) = &toplevel {
            root.add_controller(outside.clone());
        }

        let on_close = self.on_close;
        popover.connect_closed(move |p| {
            tracing::debug!("menu: popover closed");
            if let Some(f) = on_close.as_ref() {
                f();
            }
            if let Some(root) = &toplevel {
                root.remove_controller(&outside);
            }
            let p = p.clone();
            gtk4::glib::idle_add_local_once(move || p.unparent());
        });

        popover.popup();
    }
}

struct MenuSurface {
    pages: Pages,
    popover: glib::WeakRef<gtk4::Popover>,
}

impl MenuSurface {
    fn close(&self) {
        if let Some(p) = self.popover.upgrade() {
            p.popdown();
        }
    }
}

impl super::keys::KeyTarget for MenuSurface {
    fn run(&self, action: &str) -> Option<bool> {
        match action {
            // binding: cancel (menu, picker) — pop a page, or close at the root
            "cancel" => {
                if self.pages.can_pop() {
                    self.pages.pop();
                } else {
                    self.close();
                }
                Some(true)
            }
            // binding: menu.back (menu) — pop a page; at the root nothing to do
            "menu.back" => {
                let can = self.pages.can_pop();
                if can {
                    self.pages.pop();
                }
                Some(can)
            }
            // binding: menu.close (menu) — the Menu key toggles: it opened the menu,
            // so it closes it from any page, all the way
            "menu.close" => {
                self.close();
                Some(true)
            }
            _ => None,
        }
    }
}

fn fill_menu_rows(
    col: &gtk4::Box,
    listing: &List,
    back_label: Option<&str>,
    pages: &Pages,
    on_activate: &Rc<Option<ActivateFn>>,
    popover: &gtk4::glib::WeakRef<gtk4::Popover>,
) {
    if let Some(label) = back_label {
        col.append(&back_header(label, pages));
        col.append(&super::hairline());
    }

    let on_row: Rc<dyn Fn(&str)> = {
        let pages = pages.clone();
        let on_activate = on_activate.clone();
        let popover = popover.clone();
        Rc::new(move |id: &str| {
            if pages.has_page(id) {
                tracing::debug!(id, "menu open-path: drill row → navigate to prebuilt page");
                pages.navigate(id);
                return;
            }
            tracing::debug!(
                id,
                "menu close-path: leaf row activated → on_activate + popdown"
            );
            if let Some(f) = on_activate.as_ref() {
                f(id);
            }
            if let Some(p) = popover.upgrade() {
                p.popdown();
            } else {
                tracing::warn!(id, "menu close-path: leaf popdown — popover already gone");
            }
        })
    };

    col.append(&list::build_menu_activatable(listing, on_row));
}

fn back_header(label: &str, pages: &Pages) -> gtk4::Widget {
    let back = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    back.add_css_class("drake-list-row");
    back.add_css_class("drake-menu-back");
    back.append(&gtk4::Label::new(Some("‹")));
    let l = gtk4::Label::new(Some(label));
    l.set_xalign(0.0);
    back.append(&l);
    let click = gtk4::GestureClick::new();
    let pages = pages.clone();
    click.connect_released(move |g, _, _, _| {
        g.set_state(gtk4::EventSequenceState::Claimed);
        pages.pop();
    });
    back.add_controller(click);
    back.upcast()
}

fn build_drill_page(
    page: &Page,
    pages: &Pages,
    on_activate: &Rc<Option<ActivateFn>>,
    popover: &glib::WeakRef<gtk4::Popover>,
) -> gtk4::Widget {
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    col.add_css_class("drake-list");
    match page {
        Page::Submenu(sub) => {
            fill_menu_rows(&col, sub, Some("Back"), pages, on_activate, popover);
        }
        Page::Picker(picker) => {
            col.append(&back_header("Back", pages));
            col.append(&super::hairline());
            let on_pick: Rc<dyn Fn(&str)> = {
                let on_activate = on_activate.clone();
                let popover = popover.clone();
                Rc::new(move |pick_id: &str| {
                    if let Some(f) = on_activate.as_ref() {
                        f(pick_id);
                    }
                    if let Some(p) = popover.upgrade() {
                        p.popdown();
                    }
                })
            };
            let on_dismiss: Rc<dyn Fn()> = {
                let pages = pages.clone();
                Rc::new(move || pages.pop())
            };
            col.append(&list::build_picker_activatable(
                picker,
                list::PickerHooks {
                    on_pick,
                    on_dismiss,
                },
            ));
        }
    }
    col.upcast()
}
