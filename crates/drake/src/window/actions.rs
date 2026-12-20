use gtk4::gio;
use gtk4::prelude::*;

use super::DrakeWindow;

#[derive(Debug, Clone, Copy)]
pub enum LinkKind {
    Symbolic,
    Hard,
}

/// A `win.` action's name and the window method it runs.
type WindowAction = (&'static str, fn(&DrakeWindow));

pub fn register(win: &DrakeWindow) {
    let actions: [WindowAction; 10] = [
        ("undo", DrakeWindow::undo),
        ("redo", DrakeWindow::redo),
        ("delete", DrakeWindow::trash_selected),
        (
            "delete-permanently",
            DrakeWindow::confirm_and_delete_selected,
        ),
        ("cut", DrakeWindow::cut_selected),
        ("copy", DrakeWindow::copy_selected),
        ("paste", DrakeWindow::paste_into_cwd),
        ("new-folder", DrakeWindow::new_folder),
        ("new-file", DrakeWindow::new_file),
        ("copy-contents", DrakeWindow::copy_contents_of_selected),
    ];
    for (name, run) in actions {
        add_window_action(win, name, run);
    }
}

/// The window owns its actions, so a strong capture would keep it alive.
fn add_window_action(win: &DrakeWindow, name: &str, run: fn(&DrakeWindow)) {
    let action = gio::SimpleAction::new(name, None);
    let weak = win.downgrade();
    action.connect_activate(move |_, _| {
        if let Some(win) = weak.upgrade() {
            run(&win);
        }
    });
    win.add_action(&action);
}
