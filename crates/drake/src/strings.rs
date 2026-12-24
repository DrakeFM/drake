pub use crate::ops::messages::{
    human_reason, msg_mutate_no_reply, msg_op_already_there, msg_op_into_self,
    msg_op_invalid_new_name, msg_op_no_file_name, msg_op_no_parent_dir, msg_op_path_failed,
    msg_op_two_path_failed, msg_transfer_child_panicked, msg_trash_changed, msg_undo_copy_not_ours,
    OpCause, OpVerb, MSG_CHECKING_HELPER, MSG_TRANSFER_CHILD_DIED,
};

pub const PATH_PICKER_FILTER: &str = "filter folders…";
pub const MSG_TOO_NARROW_FOR_TWO_PANES: &str = "The window is too narrow for two panes";
pub const MSG_SECONDARY_WOULD_EMPTY_PRIMARY: &str =
    "The secondary pane stays hidden: showing it would leave the primary without a tab";

pub fn msg_blocked_by_popup(command: &str) -> String {
    format!("'{command}' not run: a dialog or menu is open in that window")
}

pub fn msg_open_tab_relative(path: &std::path::Path) -> String {
    format!(
        "{} is a relative path; open_tab needs an absolute one",
        path.display()
    )
}

pub const LBL_MENU_OPEN: &str = "Open";
pub const LBL_MENU_OPEN_WITH: &str = "Open with";
pub const LBL_OPEN_WITH_DEFAULT: &str = "default";
pub const LBL_MENU_RENAME: &str = "Rename";
pub const LBL_MENU_EDIT_LINK: &str = "Edit link…";
pub const LBL_MENU_CUT: &str = "Cut";
pub const LBL_MENU_COPY: &str = "Copy";
pub const LBL_MENU_COPY_CONTENTS: &str = "Copy Contents";
pub const LBL_MENU_PASTE: &str = "Paste";
pub const LBL_MENU_MOVE_TO_TRASH: &str = "Move to Trash";
pub const LBL_MENU_PIN_TO_FAVORITES: &str = "Pin to Favorites";
pub const LBL_MENU_PIN_THIS_FOLDER: &str = "Pin This Folder to Favorites";
pub const LBL_MENU_SHOW_IN_FOLDER: &str = "Show in Folder";
pub const LBL_MENU_OPEN_TERMINAL: &str = "Open in Terminal";
pub const LBL_MENU_OPEN_IN_NEW_TAB: &str = "Open in New Tab";
pub const LBL_TAB_NEW: &str = "New tab";
pub const MSG_TAB_CLOSED: &str = "the tab is closed";

pub fn msg_tab_closed(id: u64) -> String {
    format!("tab {id} is closed")
}

pub fn msg_tab_unknown(id: u64) -> String {
    format!("this window has no tab {id}")
}

pub fn msg_not_listed(path: &std::path::Path) -> String {
    format!(
        "{} is not listed in this tab; nothing changed",
        path.display()
    )
}

pub fn msg_action_takes_no_tab(action: &str) -> String {
    format!("'{action}' acts where focus is and takes no tab; nothing was run")
}
pub const LBL_TAB_CLOSE: &str = "Close tab";
pub const LBL_TAB_MENU_MOVE_OTHER: &str = "Move to Other Pane";
pub const LBL_TAB_MENU_MOVE_NEW: &str = "Move to New Pane";
pub const LBL_TAB_MENU_DUPLICATE: &str = "Duplicate";
pub const LBL_TAB_MENU_CLOSE: &str = "Close";
pub const LBL_TAB_MENU_CLOSE_OTHERS: &str = "Close Others";
pub const LBL_TAB_MENU_REOPEN: &str = "Reopen Closed Tab";
pub const TIP_PATH_OVERFLOW: &str = "Folders above";
pub const LBL_MENU_NEW: &str = "New";
pub const LBL_MENU_CURRENT_FOLDER: &str = "Current Folder";
pub const LBL_MENU_NEW_DIRECTORY: &str = "Directory";
pub const LBL_MENU_NEW_FILE: &str = "File";
pub const LBL_MENU_NEW_SYMLINK: &str = "Symlink…";
pub const LBL_MENU_NEW_HARDLINK: &str = "Hardlink…";

pub const LBL_CANCEL: &str = "Cancel";
pub const LBL_CANCELLING: &str = "Cancelling…";
pub fn msg_cancelling_restored(done: u64, total: u64) -> String {
    format!("{LBL_CANCELLING}  ·  {done} of {total} restored")
}
pub fn msg_restored(done: u64, total: u64) -> String {
    format!("{done} of {total} restored")
}
pub fn msg_count_compact(done: u64, total: u64) -> String {
    format!("{done}/{total}")
}
pub const LBL_DELETE: &str = "Delete";
pub const LBL_CREATE: &str = "Create";
pub const LBL_SAVE: &str = "Save";
pub const LBL_REMOVE_FROM_FAVORITES: &str = "Remove from Favorites";

pub const MSG_SORTING_FILES: &str = "Sorting files";
pub fn msg_git_dir(p: &std::path::Path) -> String {
    format!("git repository of {}", p.display())
}
pub fn msg_git_branch(p: &std::path::Path) -> String {
    format!("git branch of {}", p.display())
}
pub fn msg_git_status(p: &std::path::Path) -> String {
    format!("git status of {}", p.display())
}

pub const MSG_SORT_FAILED: &str = "Sorting did not finish; keeping the current order.";
pub const LBL_COL_ACL: &str = "ACL";
pub const LBL_COL_NAME: &str = "Name";
pub const LBL_COL_SIZE: &str = "Size";
pub const LBL_COL_MODIFIED: &str = "Modified";
pub const LBL_COL_TYPE: &str = "Type";
pub const LBL_COL_INFO: &str = "Info";
pub const LBL_COL_GIT: &str = "Git";
pub const LBL_COL_FOLDER: &str = "Folder";

pub const TYPE_BROKEN_LINK: &str = "Broken link";

pub fn type_label_link(target: &str) -> String {
    format!("→ {target}")
}

pub fn type_label(mime: &str, name: &str) -> String {
    const KNOWN: &[(&str, &str)] = &[
        ("inode/directory", "Folder"),
        ("text/plain", "Text"),
        ("text/markdown", "Markdown"),
        ("text/html", "HTML document"),
        ("text/css", "CSS stylesheet"),
        ("text/csv", "CSV table"),
        ("text/xml", "XML document"),
        ("text/javascript", "JavaScript source"),
        ("text/x-rust", "Rust source"),
        ("text/x-python", "Python script"),
        ("text/x-c", "C source"),
        ("text/x-c++", "C++ source"),
        ("text/x-shellscript", "Shell script"),
        ("text/x-toml", "TOML file"),
        ("text/x-yaml", "YAML file"),
        ("application/json", "JSON"),
        ("application/xml", "XML document"),
        ("application/toml", "TOML file"),
        ("application/x-yaml", "YAML file"),
        ("application/javascript", "JavaScript source"),
        ("application/x-sh", "Shell script"),
        ("application/pdf", "PDF document"),
        ("application/zip", "ZIP archive"),
        ("application/gzip", "GZip archive"),
        ("application/x-tar", "TAR archive"),
        ("application/x-7z-compressed", "7-Zip archive"),
        ("application/x-rar-compressed", "RAR archive"),
        ("application/vnd.rar", "RAR archive"),
        ("application/x-bzip2", "BZip2 archive"),
        ("application/x-xz", "XZ archive"),
        ("application/zstd", "Zstandard archive"),
        ("application/x-iso9660-image", "Disc image"),
        ("application/msword", "Word document"),
        (
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "Word document",
        ),
        ("application/vnd.ms-excel", "Excel spreadsheet"),
        (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "Excel spreadsheet",
        ),
        ("application/vnd.ms-powerpoint", "PowerPoint presentation"),
        (
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "PowerPoint presentation",
        ),
        (
            "application/vnd.oasis.opendocument.text",
            "ODF text document",
        ),
        (
            "application/vnd.oasis.opendocument.spreadsheet",
            "ODF spreadsheet",
        ),
        (
            "application/vnd.oasis.opendocument.presentation",
            "ODF presentation",
        ),
        ("application/epub+zip", "EPUB book"),
        ("application/x-executable", "Program"),
        ("application/x-sharedlib", "Shared library"),
        ("application/vnd.debian.binary-package", "Debian package"),
        ("application/x-msdownload", "Windows program"),
        ("application/sql", "SQL script"),
        ("application/x-sqlite3", "SQLite database"),
        ("application/wasm", "WebAssembly module"),
        ("image/svg+xml", "SVG image"),
        ("image/jpeg", "JPEG image"),
        ("audio/mpeg", "MP3 audio"),
    ];
    if let Some((_, label)) = KNOWN.iter().find(|(m, _)| *m == mime) {
        return (*label).to_string();
    }
    let (family, sub) = mime.split_once('/').unwrap_or((mime, ""));
    let format = sub
        .trim_start_matches("x-")
        .trim_start_matches("vnd.")
        .split(['+', '.', ';'])
        .next()
        .unwrap_or_default()
        .to_uppercase();
    let noun = match family {
        "image" => Some("image"),
        "audio" => Some("audio"),
        "video" => Some("video"),
        "font" => Some("font"),
        _ => None,
    };
    if let (Some(noun), false) = (noun, format.is_empty()) {
        return format!("{format} {noun}");
    }
    if mime == "application/octet-stream" {
        let ext = std::path::Path::new(name)
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .filter(|e| !e.is_empty());
        return match ext {
            Some(ext) => format!("{ext} file"),
            None => "File".to_string(),
        };
    }
    mime.to_string()
}

pub const LBL_PREVIEW_LINE_NUMBERS: &str = "#";
pub const LBL_FLAT_VIEW_TIP: &str = "Flat view — every file in this folder and its subfolders";
pub const LBL_SPLIT_VIEW_TIP: &str = "Split view";
pub const LBL_PREVIEW_LINE_NUMBERS_TIP: &str = "Toggle line numbers";
pub const MSG_PREVIEW_EXTERNAL_LINKS_OFF: &str =
    "External links are off: set external_links = true under [preview] in drake.toml";
pub fn msg_external_link_failed(uri: &str, reason: &str) -> String {
    format!("Couldn't open {uri}: {reason}")
}
pub const LBL_PREVIEW_DIFF: &str = "±";
pub const LBL_PREVIEW_DIFF_TIP: &str = "Toggle diff view";
pub const LBL_PREVIEW_VIEW_TIP: &str = "Switch view (rendered / source)";
pub const LBL_PREVIEW_THEATER_TIP: &str = "Theater mode (full width)";
pub const LBL_MEDIA_PLAY: &str = "Play";
pub const LBL_MEDIA_PAUSE: &str = "Pause";
pub const LBL_MEDIA_PLAY_NEXT: &str = "Play next: at the end, go on to the next row";
pub const MSG_THEATER_NOTHING_TO_SHOW: &str =
    "Nothing to show in theater mode \u{2014} select a file to preview";
pub const LBL_PREVIEW_THEATER_OFF_TIP: &str = "Exit theater mode";
pub const LBL_PREVIEW_PIN_TIP: &str = "Pin this preview \u{2014} it stays while you browse";
pub const LBL_PREVIEW_UNPIN_TIP: &str = "Unpin \u{2014} the preview follows the selection again";
pub const LBL_PREVIEW_GOTO_PINNED_TIP: &str = "Show the pinned file in its folder";
pub const LBL_PREVIEW_COPY_TEXT: &str = "Copy";
pub const LBL_PDF_SELECT_PAGE: &str = "Select page";
pub const LBL_PREVIEW_FIND_PLACEHOLDER: &str = "Find in preview";
pub const LBL_PREVIEW_FIND_PREV_TIP: &str = "Previous match (Shift+Enter)";
pub const LBL_PREVIEW_FIND_NEXT_TIP: &str = "Next match (Enter)";
pub const LBL_PREVIEW_FIND_CLOSE_TIP: &str = "Close (Esc)";
pub const LBL_PREVIEW_FIND_NONE: &str = "no match";
pub const LBL_PREVIEW_FIND_NO_TEXT: &str = "no text in this PDF";
pub const LBL_PREVIEW_FIND_SEARCHING: &str = "searching\u{2026}";
pub fn lbl_preview_find_so_far(total: u32) -> String {
    format!("{total} so far\u{2026}")
}
pub fn lbl_preview_find_count_so_far(current: u32, total: u32) -> String {
    format!("{current} / {total}\u{2026}")
}
pub fn lbl_preview_find_count(current: u32, total: u32) -> String {
    format!("{current} / {total}")
}
pub fn lbl_preview_find_many(limit: u32) -> String {
    format!("more than {limit}")
}
pub const MSG_PIN_RELEASED_GONE: &str =
    "The pinned file is gone \u{2014} the preview follows the selection again";
pub const MSG_DIFF_NONE: &str = "No changes to diff";

pub const LBL_PLACE_HOME: &str = "Home";
pub const LBL_PLACE_DESKTOP: &str = "Desktop";
pub const LBL_PLACE_DOWNLOADS: &str = "Downloads";
pub const LBL_PLACE_DOCUMENTS: &str = "Documents";
pub const LBL_PLACE_MUSIC: &str = "Music";
pub const LBL_PLACE_PICTURES: &str = "Pictures";
pub const LBL_PLACE_VIDEOS: &str = "Videos";
pub const LBL_PLACE_TRASH: &str = "Trash";

pub const TTL_PASTE_IMAGE: &str = "Paste Image";
pub const TTL_NEW_SYMLINK: &str = "New Symlink";
pub const TTL_NEW_HARDLINK: &str = "New Hardlink";
pub const TTL_EDIT_LINK: &str = "Edit Link";
pub const MSG_LINK_UNREADABLE: &str = "The link could not be read";

pub const LBL_TARGET_PATH: &str = "Target path";
/// `n` followed by `one` for exactly one, `many` otherwise ("1 line", "2 lines").
fn count<N: Copy + PartialEq + From<u8> + std::fmt::Display>(
    n: N,
    one: &str,
    many: &str,
) -> String {
    if n == N::from(1) {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

pub fn msg_menu_items(n: usize) -> String {
    format!("{n} items")
}
pub const LBL_FIELD_TARGET: &str = "Target";
pub const LBL_FIELD_LINK_FOLDER: &str = "In";
pub const LBL_FIELD_NAME: &str = "Name";
pub const LBL_LINK_NAME_PLACEHOLDER: &str = "link name";
pub const LBL_LINK_NAME: &str = "Link name";
pub const LBL_FILE_NAME_NO_EXT: &str = "File name (without extension)";
pub const LBL_DEFAULT_PASTED_IMAGE_STEM: &str = "pasted-image";
pub const LBL_LOADING_SIDEBAR: &str = "Loading sidebar";
pub const LBL_LOADING_APPLICATIONS: &str = "Loading applications";
pub const ERR_APP_NOT_INSTALLED: &str = "it is no longer installed";

pub fn ttl_window(marker: &str, path: &std::path::Path) -> String {
    format!("Drake {} — {}", marker, path.display())
}

pub fn lbl_extension_hint(ext: &str) -> String {
    format!("Extension: {ext}")
}

pub fn lbl_image_paste_hint(mime: &str, bytes: usize) -> String {
    format!("{mime} · {}", count(bytes, "byte", "bytes"))
}

pub fn msg_items_total(
    total: u32,
    visible: u32,
    hidden: u32,
    visible_label: &str,
    hidden_label: &str,
) -> String {
    let glyphs = visible_label.chars().count() == 1 && hidden_label.chars().count() == 1;
    let sep = if glyphs { "" } else { "," };
    let total = count(total, "item", "items");
    format!("{total} ({visible} {visible_label}{sep} {hidden} {hidden_label})")
}

pub fn msg_flat_scanning(entries: u32) -> String {
    format!("{}…", count(entries, "entry", "entries"))
}

pub fn msg_flat_total(files: u32, folders: u32) -> String {
    let files = if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    };
    let folders = if folders == 1 {
        "1 folder".to_string()
    } else {
        format!("{folders} folders")
    };
    format!("{files} and {folders}")
}

pub fn msg_flat_total_incomplete(files: u32, folders: u32) -> String {
    format!("{} — incomplete", msg_flat_total(files, folders))
}

pub fn msg_flat_capped(limit: usize) -> String {
    if limit == 1 {
        "Flat view shows the first entry".to_string()
    } else {
        format!("Flat view shows the first {limit} entries")
    }
}

pub fn msg_flat_capped_queue(reason: &str) -> String {
    format!("Flat view stopped early: {reason}")
}

pub const MSG_LISTING_STOPPED: &str = "Folder loading stopped; press F5 to reload";

pub const MSG_FLAT_STOPPED: &str = "Flat view scan stopped — the list is incomplete";

pub fn msg_flat_partial(u: &crate::headless::walk_helper::Unreadable) -> String {
    let n = u.total();
    let items = if n == 1 {
        "1 item".to_string()
    } else {
        format!("{n} items")
    };
    match &u.first {
        Some((first, why)) => {
            let first = if first.as_os_str().is_empty() {
                ".".into()
            } else {
                first.display().to_string()
            };
            format!("Flat view is incomplete: {items} could not be read (first: {first} — {why})")
        }
        None => format!("Flat view is incomplete: {items} could not be read"),
    }
}

pub fn msg_flat_failed(reason: &str) -> String {
    format!("Flat view scan failed: {reason} — the list is incomplete")
}

pub fn msg_walking(p: &std::path::Path) -> String {
    format!("scanning {}…", p.display())
}

pub fn msg_cursor_status(name: &str, size: Option<&str>, folder: &str) -> String {
    match size {
        Some(size) => format!("{name}, {size} · {folder}"),
        None => format!("{name} · {folder}"),
    }
}

pub fn msg_marked(marked: u32, cursor_outside: Option<&str>) -> String {
    match cursor_outside {
        Some(name) => {
            format!("{marked} marked · file operations target marks · cursor outside marks: {name}")
        }
        None => format!("{marked} marked · file operations target marks"),
    }
}

pub fn msg_trash_marked(n: usize) -> String {
    if n == 1 {
        "Moving 1 marked item to the trash".into()
    } else {
        format!("Moving {n} marked items to the trash")
    }
}
pub fn msg_copy_marked(n: usize) -> String {
    if n == 1 {
        "Copied 1 marked item".into()
    } else {
        format!("Copied {n} marked items")
    }
}
pub fn msg_cut_marked(n: usize) -> String {
    if n == 1 {
        "Cut 1 marked item".into()
    } else {
        format!("Cut {n} marked items")
    }
}

pub fn msg_diff_stat(added: u32, removed: u32) -> String {
    format!(
        "<span foreground=\"#3fb950\">+{added}</span>  \
         <span foreground=\"#f85149\">−{removed}</span>"
    )
}

pub const MSG_CLIPBOARD_EMPTY: &str = "Clipboard is empty";
pub const MSG_NOTHING_SELECTED: &str = "Nothing selected.";
pub const MSG_CANT_COPY_DIR_CONTENTS: &str = "Can't copy directory contents.";
pub const MSG_ENTER_FILE_NAME: &str = "Enter a file name.";
pub const MSG_FILE_NAME_NO_SLASH: &str = "File name may not contain '/'.";
pub const MSG_LINK_NAME_NUMBERED: &str = "Link name numbered: the target's own name exists here.";
pub const MSG_LINK_NAME_TAKEN: &str = "Name already exists here: choose another.";
pub const MSG_LINK_NAME_INVALID: &str = "A name can't be . or .. or contain a slash.";
pub const MSG_LINK_TARGET_MISSING_SYMLINK: &str = "Target missing: the link will be broken.";
pub const MSG_LINK_TARGET_MISSING_HARDLINK: &str =
    "Target missing: a hard link needs an existing file.";
pub const MSG_LINK_TARGET_FOLDER_HARDLINK: &str = "Folders can't be hard-linked.";

pub fn msg_clipboard_note(note: &str) -> String {
    format!("Clipboard: {note}")
}

pub fn msg_paste_failed(err: impl std::fmt::Display) -> String {
    format!("Paste failed: {err}")
}

pub fn msg_no_terminal(app: &str) -> String {
    format!("Couldn't open {app}: no terminal emulator found. Set $TERMINAL or install one (foot, kitty, alacritty…).")
}

pub fn msg_open_with_failed(app: &str, err: impl std::fmt::Display) -> String {
    format!("Couldn't open with {app}: {err}")
}

pub fn msg_no_terminal_for_folder(folder: &str) -> String {
    format!("Couldn't open a terminal in {folder}: no terminal emulator found. Set $TERMINAL or install one (foot, kitty, alacritty…).")
}

pub fn msg_terminal_failed(terminal: &str, folder: &str, err: impl std::fmt::Display) -> String {
    format!("Couldn't start {terminal} in {folder}: {err}")
}

pub fn msg_cant_read_file(err: impl std::fmt::Display) -> String {
    format!("Can't read file: {err}")
}

pub fn msg_cant_paste_clipboard_content(mime: &str) -> String {
    format!("Can't paste clipboard content ({mime})")
}

pub const MSG_RECOVERY_SCANNING: &str = "Checking for interrupted operations…";
pub const MSG_PERM_DELETE_ONE: &str = "Permanently delete this file?";
pub const MSG_PERM_DELETE_DETAIL_HEAD: &str = "This cannot be undone.";
pub const MSG_TRASH_FALLBACK_ONE: &str = "Couldn't move this to the trash. Delete it permanently?";
pub const MSG_TRASH_FALLBACK_DETAIL_HEAD: &str =
    "This location has no trash (e.g. a removable or read-only drive). \
     Permanent deletion cannot be undone.";

pub fn msg_close_jobs_running(n: usize) -> String {
    if n == 1 {
        "A file operation is still running.".to_string()
    } else {
        format!("{n} file operations are still running.")
    }
}
pub const MSG_CLOSE_JOBS_DETAIL: &str =
    "Closing now cancels them. What they have done so far is rolled back in the \
     background; if that can't finish, Drake rolls it back the next time it starts.";
pub fn msg_close_jobs_stuck(n: usize) -> String {
    let what = if n == 1 {
        "One operation isn't responding to cancel".to_string()
    } else {
        format!("{n} operations aren't responding to cancel")
    };
    format!(
        "{what} — the drive may not be answering. Drake closes now and leaves it behind; \
         its changes are rolled back the next time Drake starts."
    )
}
pub const LBL_CLOSE_CANCEL_JOBS: &str = "Close & cancel jobs";
pub fn msg_close_asks(n: usize) -> String {
    let what = if n == 1 {
        "a file operation is still running".to_string()
    } else {
        format!("{n} file operations are still running")
    };
    format!("the window stays open: {what}; it asks whether to cancel")
}

pub fn msg_recovery_completed(n: usize) -> String {
    if n == 1 {
        "Drake found a completed file operation from a previous session that it could not record."
            .to_string()
    } else {
        format!("Drake found {n} completed file operations from a previous session that it could not record.")
    }
}

pub fn msg_recovery_found(n: usize) -> String {
    if n == 1 {
        "Drake found an interrupted file operation from a previous session.".to_string()
    } else {
        format!("Drake found {n} interrupted file operations from a previous session.")
    }
}
pub const MSG_RECOVERY_DETAIL: &str = "Revert restores recorded changes when ownership is clear. \
    If a path is occupied, Drake keeps the journal and backup for manual resolution. \
    Keep accepts the current files and discards recovery backups.";
pub const MSG_RECOVERY_COMPLETED_DETAIL: &str = "Keep accepts the files as they are and discards \
    recovery backups. Revert restores the state before the operation when ownership is clear. \
    Esc decides later: Drake asks again at the next start.";
pub const LBL_RECOVERY_KEEP: &str = "Keep";
pub const LBL_RECOVERY_REVERT: &str = "Revert";

pub fn msg_perm_delete_many(n: usize) -> String {
    format!("Permanently delete {n} files?")
}
pub fn msg_perm_delete_marked(n: usize) -> String {
    if n == 1 {
        "Permanently delete this marked file?".into()
    } else {
        format!("Permanently delete {n} marked files?")
    }
}

pub fn msg_trash_fallback_many(n: usize) -> String {
    format!("Couldn't move {n} items to the trash. Delete them permanently?")
}

pub fn msg_trash_cancelled(trashed: usize, total: usize) -> String {
    format!("Trashed {trashed} of {total} — cancelled.")
}

pub const MSG_TRASH_DISK_STOPPED: &str = "The disk stopped responding";
pub const MSG_TRASH_HELPER_FAILED: &str = "The trash helper failed";

pub fn msg_trash_stall_counts(trashed: usize, not_trashed: usize) -> String {
    let them = if trashed == 1 { "it" } else { "them" };
    format!("{trashed} moved to the trash (Ctrl+Z restores {them}). {not_trashed} not moved.")
}

pub fn msg_trash_unknown(p: &std::path::Path) -> String {
    format!("Not known whether {} was moved to the trash.", p.display())
}

pub fn msg_trash_unidentified(n: usize) -> String {
    if n == 1 {
        "1 file was not checked before the disk stopped; select it again to act on it.".into()
    } else {
        format!(
            "{n} files were not checked before the disk stopped; select them again to act on them."
        )
    }
}

pub const LBL_TRASH_LEAVE: &str = "Leave them";

pub fn lbl_trash_retry(n: usize) -> String {
    format!("Retry {n}")
}

pub fn lbl_trash_delete(n: usize) -> String {
    format!("Delete permanently {n}")
}

pub const MSG_TRASH_DELETE_DETAIL: &str =
    "Only files that are still the same file are deleted. Permanent deletion cannot be undone.";

pub fn msg_trash_delete_skipped(n: usize) -> String {
    if n == 1 {
        "1 file changed or vanished and was not deleted.".into()
    } else {
        format!("{n} files changed or vanished and were not deleted.")
    }
}

pub fn msg_trash_delete_unchecked(reason: &str) -> String {
    format!("Nothing deleted: the files could not be checked ({reason}).")
}

pub fn msg_trash_progress(done: usize, total: usize) -> String {
    format!("{done} of {total}")
}

pub fn msg_trash_stalled(trashed: usize, total: usize) -> String {
    format!("Trash stopped: the disk stopped responding. {trashed} of {total} moved to the trash.")
}

pub fn msg_trash_broken(trashed: usize, total: usize, reason: &str) -> String {
    format!("Trash stopped: the trash helper failed ({reason}). {trashed} of {total} moved to the trash.")
}

pub const LBL_SHELF: &str = "Shelf";
pub const LBL_SHELF_COPY_HERE: &str = "Copy here";
pub const LBL_SHELF_MOVE_HERE: &str = "Move here";
pub const LBL_SHELF_CLEAR: &str = "Clear";
pub const LBL_SHELF_REMOVE: &str = "Remove from shelf";
pub const LBL_SHELF_COPY_ALL_HERE: &str = "Copy all here";
pub const LBL_SHELF_MOVE_ALL_HERE: &str = "Move all here";
pub const LBL_SHELF_CLEAR_MENU: &str = "Clear shelf…";
pub const MSG_SHELF_EMPTY_HINT: &str = "Drop files here";
pub const MSG_SHELF_CLEAR_DETAIL: &str = "The files stay where they are.";

pub fn msg_shelf_count(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "1 item".to_string(),
        n => format!("{n} items"),
    }
}

pub const LBL_SHELF_RESTORE_UNDO: &str = "Remove";
pub const LBL_SHELF_LEAVE_AS_IS: &str = "Leave shelf as is";
pub const LBL_SHELF_ADD_BACK: &str = "Add them back";

pub fn msg_shelf_restored(n: usize) -> String {
    match n {
        1 => "1 item back on the shelf".to_string(),
        n => format!("{n} items back on the shelf"),
    }
}

pub fn msg_shelf_restore_ask(n: usize) -> String {
    match n {
        1 => "Undo also returns 1 item to the shelf.".to_string(),
        n => format!("Undo also returns {n} items to the shelf."),
    }
}

pub fn msg_shelf_restore_ask_detail(others: usize) -> String {
    match others {
        1 => "The shelf now holds 1 other item.".to_string(),
        n => format!("The shelf now holds {n} other items."),
    }
}

pub fn msg_shelf_clear(n: usize) -> String {
    match n {
        1 => "Clear the 1 item from the shelf?".to_string(),
        n => format!("Clear all {n} items from the shelf?"),
    }
}

pub const LBL_CONFLICT_SKIP: &str = "Skip";
pub const LBL_CONFLICT_KEEP_BOTH: &str = "Keep both";
pub const LBL_CONFLICT_REPLACE: &str = "Replace";
pub const LBL_CONFLICT_MERGE: &str = "Merge";
pub const LBL_CONFLICT_REPLACE_MERGE: &str = "Replace and merge";

pub fn msg_conflict_title(files: usize, folders: usize) -> String {
    match (files, folders) {
        (1, 0) => "A file with the same name already exists here.".to_string(),
        (0, 1) => "A folder with the same name already exists here.".to_string(),
        (n, 0) => format!("{n} files with the same names already exist here."),
        (0, n) => format!("{n} folders with the same names already exist here."),
        (f, d) => format!("{} items with the same names already exist here.", f + d),
    }
}

pub fn msg_conflict_explain(files: usize, folders: usize) -> &'static str {
    match (files > 0, folders > 0) {
        (_, false) => "Replace overwrites the existing file. Undo brings it back.",
        (false, true) => {
            "Merge copies into the existing folder: files with the same name \
                          inside are replaced, everything else stays. Undo brings the replaced \
                          files back."
        }
        (true, true) => {
            "Files are replaced; folders are merged — files with the same name \
                         inside are replaced, everything else stays. Undo brings them back."
        }
    }
}

pub fn msg_conflict_more(n: usize) -> String {
    format!("… and {n} more")
}

pub const MSG_CANT_UNDO_PERM_DELETE: &str = "Can't undo a permanent delete — you were warned.";
pub const MSG_NOTHING_LEFT_TO_UNDO: &str = "nothing left to undo";
pub fn msg_copy_contents_too_large(mib: usize) -> String {
    format!("Copy Contents is limited to {mib} MiB")
}
pub fn msg_paste_too_large(mib: usize) -> String {
    format!("The clipboard holds more than the {mib} MiB a paste accepts")
}
pub fn msg_drop_image_too_large(mib: usize) -> String {
    format!("A dropped image is limited to {mib} MiB")
}
pub fn msg_drop_read_failed(cause: &str) -> String {
    format!("Couldn't read the dropped image: {cause}")
}
pub const MSG_NOTHING_LEFT_TO_REDO: &str = "nothing left to redo";
pub const MSG_UNDONE: &str = "undone";
pub const MSG_REDONE: &str = "redone";
pub const MSG_UNDO_REDO_IN_PROGRESS: &str = "an undo/redo is in progress — please wait";

pub fn msg_cant_undo(edit: &str, job: &str, path: &std::path::Path) -> String {
    format!("Can't undo {edit}: {job} is using {}", path.display())
}

pub fn msg_cant_redo(edit: &str, job: &str, path: &std::path::Path) -> String {
    format!("Can't redo {edit}: {job} is using {}", path.display())
}

pub fn msg_nothing_to_undo_yet(job: &str) -> String {
    format!("Nothing to undo yet: {job} is still running")
}

pub fn msg_undid_skipping(edit: impl std::fmt::Display, skipped: usize) -> String {
    let s = if skipped == 1 { "" } else { "s" };
    format!("Undid {edit}; {skipped} running operation{s} skipped")
}

pub fn msg_undo_broken_step(err: impl std::fmt::Display) -> String {
    format!("can't undo past a broken step: {err}")
}

pub fn msg_redo_broken_step(err: impl std::fmt::Display) -> String {
    format!("can't redo past a broken step: {err}")
}

pub fn msg_undo_retry(err: impl std::fmt::Display) -> String {
    format!("undo failed (you can retry): {err}")
}

pub fn msg_redo_retry(err: impl std::fmt::Display) -> String {
    format!("redo failed (you can retry): {err}")
}

pub fn msg_open_fallback_not_readable(p: &std::path::Path) -> String {
    format!("{} is not readable; opened ~ instead", p.display())
}

pub fn msg_open_fallback_is_file(p: &std::path::Path) -> String {
    format!("{} is a file; opened its directory instead", p.display())
}

pub fn msg_open_fallback_file_no_parent(p: &std::path::Path) -> String {
    format!(
        "{} is a file with no parent directory; opened ~ instead",
        p.display()
    )
}

pub fn msg_open_fallback_not_a_directory(p: &std::path::Path) -> String {
    format!("{} is not a directory; opened ~ instead", p.display())
}

pub fn msg_open_fallback_does_not_exist(p: &std::path::Path) -> String {
    format!("{} does not exist; opened ~ instead", p.display())
}

pub fn msg_open_fallback_error_generic(p: &std::path::Path) -> String {
    format!("{} could not be opened; opened ~ instead", p.display())
}

pub fn msg_open_fallback_timed_out(p: &std::path::Path) -> String {
    format!(
        "{} timed out (unreachable mount?); opened ~ instead",
        p.display()
    )
}

/// A restored tab whose folder `p` probed as `probe` opened at `parent`.
pub fn msg_restore_at_parent(
    p: &std::path::Path,
    parent: &std::path::Path,
    probe: crate::core::path::Probe,
) -> String {
    use crate::core::path::Probe;
    let what = match probe {
        Probe::NotFound => "is gone",
        Probe::Timeout => "did not answer (unreachable mount?)",
        Probe::File | Probe::Special => "is no folder any more",
        Probe::DirNoPerm | Probe::NoPerm => "cannot be read",
        Probe::DirOk | Probe::OtherError | Probe::HelperGone => "could not be opened",
    };
    format!(
        "Restored tab: {} {what}; opened {} instead",
        p.display(),
        parent.display()
    )
}

pub fn msg_open_fallback_no_answer(p: &std::path::Path) -> String {
    format!(
        "{} did not answer (timed out or cancelled); opened ~ instead",
        p.display()
    )
}

pub fn msg_open_fallback_helper_failed(p: &std::path::Path) -> String {
    format!(
        "Couldn't check {} (Drake couldn't start a helper); opened ~ instead",
        p.display()
    )
}

pub fn msg_navigate_not_readable(p: &std::path::Path) -> String {
    format!("{} is not readable", p.display())
}

pub fn msg_navigate_bad_file_uri(uri: &str) -> String {
    format!("{uri} is not a local file:// path")
}

pub fn msg_navigate_is_file(p: &std::path::Path) -> String {
    format!("{} is a file, not a directory", p.display())
}

pub fn msg_navigate_not_a_directory(p: &std::path::Path) -> String {
    format!("{} is not a directory", p.display())
}

pub fn msg_navigate_does_not_exist(p: &std::path::Path) -> String {
    format!("{} does not exist", p.display())
}

pub fn msg_navigate_error_generic(p: &std::path::Path) -> String {
    format!("{} could not be opened", p.display())
}

pub fn msg_navigate_timed_out(p: &std::path::Path) -> String {
    format!("{} timed out (unreachable mount?)", p.display())
}

pub fn msg_launch_failed(p: &std::path::Path, reason: &str) -> String {
    format!("Couldn't open {}: {reason}", p.display())
}
pub const LBL_LAUNCH_NOT_FOUND: &str = "does not exist";
pub const LBL_LAUNCH_NOT_READABLE: &str = "not readable";
pub const LBL_LAUNCH_TIMED_OUT: &str = "timed out (unreachable mount?)";
pub const LBL_LAUNCH_HELPER_FAILED: &str = "Drake couldn't start a helper (too many open files?)";
pub const LBL_LAUNCH_OTHER: &str = "could not be opened";

pub fn msg_navigate_helper_failed(p: &std::path::Path) -> String {
    format!(
        "Couldn't check {}: Drake couldn't start a helper (too many open files?)",
        p.display()
    )
}

pub fn msg_scope_busy(paths: &[std::path::PathBuf]) -> String {
    match paths.split_first() {
        Some((first, [])) => {
            let name = first.file_name().unwrap_or(first.as_os_str());
            format!(
                "{} is busy (another operation is in progress)",
                name.to_string_lossy()
            )
        }
        Some((first, rest)) => {
            let name = first.file_name().unwrap_or(first.as_os_str());
            format!(
                "{} (+{} more) is busy (another operation is in progress)",
                name.to_string_lossy(),
                rest.len()
            )
        }
        None => "that item is busy (another operation is in progress)".to_string(),
    }
}

pub fn msg_loading_path(p: &std::path::Path) -> String {
    format!("loading {}…", p.display())
}

pub fn msg_now_hidden(name: &str, chord: Option<&str>) -> String {
    match chord {
        Some(c) => format!("{name} is hidden — {c} shows hidden files"),
        None => format!("{name} is hidden — hidden files are not shown"),
    }
}

pub fn msg_opening_with(app: &str) -> String {
    format!("opening with {app}…")
}

pub fn msg_opening_terminal(folder: &str) -> String {
    format!("opening a terminal in {folder}…")
}

pub fn msg_resolving_links(n: usize) -> String {
    if n == 1 {
        "reading a link's target…".to_string()
    } else {
        format!("reading {n} links' targets…")
    }
}

pub fn msg_statting_files(n: usize) -> String {
    if n == 1 {
        "reading file details…".to_string()
    } else {
        format!("reading details for {n} files…")
    }
}

pub fn msg_reading_info(p: &std::path::Path) -> String {
    let name = p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    format!("reading {name}…")
}

pub fn msg_decoding_thumbnail(p: &std::path::Path) -> String {
    let name = p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    format!("thumbnail {name}…")
}

pub const MSG_CONFIG_RELOADED: &str = "Config reloaded";

pub const MODE_SHALLOW: &str = "SHALLOW";
pub const MODE_NORMAL: &str = "NORMAL";
pub const MODE_SEARCH: &str = "SEARCH";
pub const MODE_RECURSIVE: &str = "RECURSIVE";
pub const SEARCH_PROMPT: &str = "/";
pub fn msg_mode_transition_refused(action: &str, mode: &str) -> String {
    format!("{action} is not available in {mode} mode")
}
pub fn msg_config_unknown_mode(value: &str, fallback: &str) -> String {
    format!("drake.mode: unknown mode \"{value}\"; using \"{fallback}\"")
}
pub fn msg_config_unknown_search_case(value: &str, fallback: &str) -> String {
    format!("search.case: unknown setting \"{value}\" (smart, insensitive or sensitive); using \"{fallback}\"")
}
pub fn msg_config_unknown_recursive_match(value: &str, fallback: &str) -> String {
    format!("recursive.match: unknown setting \"{value}\" (substring, fuzzy or mixed); using \"{fallback}\"")
}
pub const MSG_MODE_CHANGE_BEHIND_DIALOG: &str = "Close the dialog or menu before changing the mode";

pub fn msg_config_reload_failed(detail: impl std::fmt::Display) -> String {
    format!("Could not reload configuration; previous settings kept: {detail}")
}

pub fn msg_config_file_problem(path: &std::path::Path, detail: impl std::fmt::Display) -> String {
    format!("Config {}: {detail}", path.display())
}

pub fn msg_config_invalid(err: impl std::fmt::Display) -> String {
    format!("drake.toml is invalid, using defaults: {err}")
}

pub fn msg_config_section_invalid(section: &str, err: impl std::fmt::Display) -> String {
    format!("drake.toml [{section}] is invalid, using its defaults: {err}")
}

pub const MSG_ACTION_NOT_ROUTED: &str =
    "an action by name reached the core instead of its window (routing bug)";

pub fn msg_action_wrong_window(asked: u32, own: u32) -> String {
    format!("action for window {asked} reached window {own}; nothing was run")
}

pub fn msg_action_unknown(action: &str) -> String {
    format!("no action named '{action}'")
}

pub fn msg_action_not_available(action: &str) -> String {
    format!("'{action}' is not available in this version of Drake")
}

pub fn msg_action_blocked_by_dialog(action: &str) -> String {
    format!("'{action}' not run: a dialog is open in that window")
}

pub fn msg_action_not_offered(action: &str) -> String {
    format!("'{action}' not run: it is not offered where focus is")
}

pub fn msg_action_not_applicable(action: &str) -> String {
    format!("'{action}' not run: it does not apply right now")
}

pub const MSG_KEYS_REPLACED: &str =
    "drake.toml [keys] is no longer read: key bindings moved to [bindings] (see the template, `cargo xtask config`)";

pub fn msg_binding(w: &crate::core::binding::Warning) -> String {
    use crate::core::binding::{GestureProblem as G, Source, Warning as W};
    let section = |scope: &str| {
        if scope.is_empty() {
            "[bindings]".to_string()
        } else {
            format!("[bindings.{scope}]")
        }
    };
    let origin = |source: &Source| match source {
        Source::User => "drake.toml",
        Source::Default => "built-in bindings",
    };
    match w {
        W::UnknownScope { source, path } => format!(
            "{} {}: no such scope, ignored",
            origin(source),
            section(path)
        ),
        W::UnknownAction {
            source,
            scope,
            action,
        } => {
            format!(
                "{} {}: unknown action '{action}' ignored",
                origin(source),
                section(scope)
            )
        }
        W::BadValue {
            source,
            scope,
            action,
        } => format!(
            "{} {} {action}: expected a key, a list of keys, [] or {{ keys = … }}; ignored",
            origin(source),
            section(scope)
        ),
        W::BadChord {
            source,
            scope,
            action,
            chord,
        } => {
            format!(
                "{} {} {action}: '{chord}' is not a key, ignored",
                origin(source),
                section(scope)
            )
        }
        W::BadGesture {
            source,
            scope,
            action,
            problem,
        } => {
            let why = match problem {
                G::UnknownField(f) => format!("unknown field '{f}'"),
                G::BadKeys => "'keys' must be a key or a list of keys".to_string(),
                G::BadTrigger => "'trigger' must be \"press\" or \"release\"".to_string(),
                G::BadRepeat => "'repeat' must be true or false".to_string(),
                G::BadHolder => "'while-held' must name an action or be false".to_string(),
                G::UnknownHolder(h) => format!("while-held names unknown action '{h}'"),
                G::HolderNotRelease => {
                    "while-held must name an action that triggers on release".to_string()
                }
                G::NestedHold => "the held action waits for another held key itself".to_string(),
                G::ReleaseRepeat => "a release action cannot repeat".to_string(),
            };
            format!(
                "{} {} {action}: {why}; ignored",
                origin(source),
                section(scope)
            )
        }
        W::NotAvailable {
            source,
            scope,
            action,
        } => {
            format!(
                "{} {} {action}: not available yet, the binding does nothing",
                origin(source),
                section(scope)
            )
        }
        W::GtkOwned {
            source,
            scope,
            action,
            chord,
        } => format!(
            "{} {} {action}: '{chord}' is text editing in this field and stays the field's",
            origin(source),
            section(scope)
        ),
        W::ShadowedByAlias {
            source,
            scope,
            action,
            chord,
            alias,
        } => format!(
            "{} {} {action}: '{chord}' is taken by the arrow alias {alias}; rebind the alias first",
            origin(source),
            section(scope)
        ),
        W::CatalogueKey { key } => {
            format!("built-in bindings: key name '{key}' unknown to this GTK")
        }
    }
}

pub fn msg_config_value_clamped(
    key: &str,
    given: impl std::fmt::Display,
    used: impl std::fmt::Display,
) -> String {
    format!("drake.toml {key} = {given} is out of range, using {used}")
}

pub const MSG_BOOKMARKS_UNAVAILABLE: &str =
    "Bookmarks are unavailable: a previous change is still stuck on the disk";

pub const MSG_BOOKMARKS_TIMED_OUT: &str = "Saving bookmarks timed out; showing what the file holds";

pub fn msg_window_socket_path_too_long(len: usize, max: usize) -> String {
    format!(
        "draked cannot reach this window: its socket path is {len} bytes, a Unix socket takes \
         at most {max}; a shorter XDG_RUNTIME_DIR fixes it"
    )
}

pub fn msg_window_socket_unbound(err: impl std::fmt::Display) -> String {
    format!("draked cannot reach this window: its socket could not be bound: {err}")
}

pub const MSG_BOOKMARKS_NO_CONFIG_DIR: &str =
    "no configuration folder: neither XDG_CONFIG_HOME nor HOME is usable";

pub fn msg_bookmark_add_failed(err: impl std::fmt::Display) -> String {
    format!("Couldn't save bookmark: {err}")
}

pub fn msg_bookmark_remove_failed(err: impl std::fmt::Display) -> String {
    format!("Couldn't remove bookmark: {err}")
}

pub fn msg_bookmark_move_failed(err: impl std::fmt::Display) -> String {
    format!("Couldn't reorder bookmarks: {err}")
}

pub fn msg_not_pinned(n: usize) -> String {
    if n == 1 {
        "Only folders can be pinned — 1 file skipped".to_string()
    } else {
        format!("Only folders can be pinned — {n} files skipped")
    }
}

pub fn msg_theme_unreadable(
    preset: &str,
    path: &std::path::Path,
    err: impl std::fmt::Display,
) -> String {
    format!(
        "theme '{preset}' ({}) unreadable, using built-in: {err}",
        path.display()
    )
}

pub fn msg_theme_unknown_var(preset: &str, key: &str) -> String {
    format!("theme '{preset}': unknown variable '{key}' ignored")
}

pub fn msg_theme_var_not_string(preset: &str, key: &str) -> String {
    format!("theme '{preset}': '{key}' is not a string, ignored")
}

pub fn msg_theme_parse_failed(preset: &str, err: impl std::fmt::Display) -> String {
    format!("theme '{preset}' failed to parse, using dark: {err}")
}

pub fn msg_theme_var_missing(preset: &str, role: &str) -> String {
    format!("theme '{preset}': '{role}' missing, using dark default")
}

pub fn msg_config_unknown_theme_key(key: &str) -> String {
    format!("drake.toml [theme]: unknown key '{key}' ignored")
}

pub fn msg_config_theme_key_not_string(key: &str) -> String {
    format!("drake.toml [theme]: '{key}' is not a string, ignored")
}

pub fn msg_config_theme_key_unsafe(key: &str) -> String {
    format!("drake.toml [theme]: '{key}' is not a colour (it holds ; {{ }} < > \\ quotes / ! or a control character), ignored")
}

pub fn msg_theme_var_unsafe(preset: &str, key: &str) -> String {
    format!("theme '{preset}': '{key}' is not a colour (it holds ; {{ }} < > \\ quotes / ! or a control character), ignored")
}

pub fn msg_theme_unknown_preset(preset: &str, builtins: &str, fallback: &str) -> String {
    format!("unknown theme preset '{preset}' (built-ins: {builtins}), using '{fallback}'")
}

pub fn msg_toml_duplicate_key(label: &str, key: &str) -> String {
    format!("{label}: duplicate key '{key}' — the later value wins")
}

pub fn msg_pdf_failed(err: impl std::fmt::Display) -> String {
    format!("PDF preview failed: {err}")
}

pub fn msg_pdf_page_failed(page_no: i32, err: impl std::fmt::Display) -> String {
    format!("page {page_no}: {err}")
}

pub fn msg_md_cannot_read(err: impl std::fmt::Display) -> String {
    format!("Markdown preview: cannot read file: {err}")
}

pub fn msg_html_bad_path(err: impl std::fmt::Display) -> String {
    format!("HTML preview: bad path: {err}")
}

pub const MSG_PANDOC_NOT_INSTALLED: &str =
    "Rich preview needs pandoc — install it (e.g. `pacman -S pandoc`) to render this file.";

pub fn msg_pandoc_failed(err: impl std::fmt::Display) -> String {
    format!("pandoc could not convert this file: {err}")
}

pub fn msg_pandoc_cannot_run(err: impl std::fmt::Display) -> String {
    format!("pandoc preview: cannot run pandoc: {err}")
}

pub const MSG_SOFFICE_NOT_INSTALLED: &str =
    "LibreOffice isn't installed — spreadsheets and presentations need it for a preview.";

pub fn msg_soffice_failed(err: impl std::fmt::Display) -> String {
    format!("LibreOffice could not convert this file: {err}")
}

pub fn msg_soffice_cannot_run(err: impl std::fmt::Display) -> String {
    format!("LibreOffice preview: cannot run LibreOffice: {err}")
}

pub fn msg_text_cannot_read(err: impl std::fmt::Display) -> String {
    format!("Text preview: cannot read file: {err}")
}

pub const MSG_TEXT_BINARY: &str = "Text preview: file looks binary, not shown";

pub const TEXT_TRUNCATED_MARKER: &str = "\n\n… (preview truncated)";

pub const MSG_PREVIEW_TASK_FAILED: &str = "Preview failed to load";

pub fn msg_audio_cannot_play(err: impl std::fmt::Display) -> String {
    format!("Cannot play: {err}")
}

pub fn msg_media_missing_plugin(plugin: &str) -> String {
    format!(
        "Cannot play: the GStreamer plugin for \u{201c}{plugin}\u{201d} is not installed \
         (usually in gst-plugins-good, -bad, -ugly or gst-libav)."
    )
}

pub fn msg_audio_init_failed(err: impl std::fmt::Display) -> String {
    format!("Audio preview: GStreamer init failed: {err}")
}

pub fn msg_audio_bad_path(err: impl std::fmt::Display) -> String {
    format!("Audio preview: bad path: {err}")
}

pub fn msg_audio_no_playbin(err: impl std::fmt::Display) -> String {
    format!("Audio preview: playbin unavailable: {err}")
}

pub fn msg_audio_no_bus() -> String {
    "Audio preview: pipeline has no bus".to_string()
}

pub fn msg_audio_bus_watch(err: impl std::fmt::Display) -> String {
    format!("Audio preview: bus watch failed: {err}")
}

pub const MSG_VIDEO_NO_SINK: &str =
    "Video preview: could not build the decode pipeline (check the GStreamer base plugins).";

pub const MSG_PREVIEW_CHILD_DIED: &str = "Preview failed (the decoder stopped unexpectedly).";

pub fn msg_preview_spawn_failed(err: impl std::fmt::Display) -> String {
    format!("Preview failed (couldn't start the decoder: {err}).")
}
pub const MSG_IMAGE_TOO_LARGE: &str = "Image too large to preview (over 100 megapixels).";
pub const MSG_CONTENT_EMPTY: &str = "Empty file.";
pub const MSG_CONTENT_LFS_POINTER: &str =
    "Git LFS pointer \u{2014} the content isn't downloaded. `git lfs pull` fetches it.";

pub fn msg_content_broken_link(target: &str) -> String {
    format!("Broken link \u{2014} the target doesn't exist: {target}")
}

pub const MSG_PREVIEW_NEEDS_RICH: &str =
    "This preview needs Drake built with preview-rich (WebKitGTK and poppler).";
pub const MSG_CSV_UNREADABLE: &str = "Table can't be read (not a readable CSV/TSV file).";

pub fn msg_csv_truncated(rows: usize) -> String {
    format!("Showing the first {rows} rows \u{2014} the source view (Aa) has the rest.")
}

pub const MSG_SVG_UNREADABLE: &str = "SVG can't be read (not valid SVG or a damaged file).";
pub const MSG_IMAGE_UNREADABLE: &str = "Image can't be read (unsupported format or damaged file).";
pub const MSG_PDF_CHILD_DIED: &str = "PDF preview failed (the renderer stopped unexpectedly).";
pub const MSG_PDF_RENDER_TIMED_OUT: &str = "PDF preview failed (a page took too long to render).";

// The Info column's texts; its cache keeps values, so their wording may change freely.

pub const INFO_ONE_ITEM: &str = "1 item";
pub const INFO_ONE_LINE: &str = "1 line";
pub const INFO_ONE_PAGE: &str = "1 page";

pub fn info_items(grouped: &str) -> String {
    format!("{grouped} items")
}

pub fn info_items_capped(grouped_cap: &str) -> String {
    format!("> {grouped_cap} items")
}

pub fn info_lines(grouped: &str) -> String {
    format!("{grouped} lines")
}

pub fn info_lines_capped(grouped: &str) -> String {
    format!("> {grouped} lines")
}

pub fn info_dimensions_px(w: u64, h: u64) -> String {
    format!("{w} × {h} px")
}

pub fn info_pages(n: u64) -> String {
    format!("{n} pages")
}

pub fn info_duration_hours(h: u64, m: u64, s: u64) -> String {
    format!("{h}:{m:02}:{s:02} h")
}

pub fn info_duration_minutes(m: u64, s: u64) -> String {
    format!("{m}:{s:02} min")
}

pub fn msg_preview_image(w: f64, h: f64, scale: Option<f64>) -> String {
    match scale {
        Some(scale) => format!("{w} × {h} px · {:.0}%", scale * 100.0),
        None => format!("{w} × {h} px"),
    }
}

pub fn msg_preview_page(page: usize, total: usize) -> String {
    format!("Page {page} of {total}")
}

pub fn msg_preview_text(lines: usize, truncated: bool, valid_utf8: bool) -> String {
    let encoding = if valid_utf8 {
        if truncated {
            "UTF-8 preview"
        } else {
            "UTF-8"
        }
    } else {
        "unknown encoding · replacement characters"
    };
    if truncated {
        format!("{} shown · {encoding}", count(lines, "line", "lines"))
    } else {
        format!("{} · {encoding}", count(lines, "line", "lines"))
    }
}

pub fn msg_action_is_alias(action: &str) -> String {
    format!("'{action}' configures key translation; invoke the destination action instead")
}

pub fn msg_action_character(action: &str, required: bool) -> String {
    if required {
        format!("'{action}' requires one printable, non-whitespace character")
    } else {
        format!("'{action}' does not accept a character")
    }
}

pub const MSG_ACTION_INTERRUPTED: &str =
    "action interrupted by changed window context or newer input; no fallback was run";
pub const MSG_ACTION_TIMEOUT: &str =
    "action did not answer within five seconds; its eventual reply will be ignored";

pub fn msg_term_error(e: &crate::core::recursive_search::term::TermError) -> String {
    use crate::core::recursive_search::term::TermError as E;
    match e {
        E::TooLong { max } => format!("Search term too long (at most {max} bytes)"),
        E::TooManyAlternatives { max } => format!("Too many | alternatives (at most {max})"),
        E::TooManySegments { max } => {
            format!("Too many / segments in one alternative (at most {max})")
        }
        E::EmptyAlternative => "Empty alternative: nothing before or after a |".into(),
        E::UnknownEscape(c) => format!("Unknown escape \\{c}: only \\| and \\\\ are escapes"),
        E::TrailingBackslash => "A lone \\ at the end: write \\\\ for a backslash".into(),
        E::TooManySlashes => "Three or more / in a row".into(),
        E::LeadingDoubleSlash => "// at the start: a single / already anchors at the root".into(),
        E::TrailingDoubleSlash => "// at the end: a single / finds folders only".into(),
        E::OnlySlashes => "Only / in an alternative: nothing to look for".into(),
    }
}

pub fn msg_search_term_invalid(e: &crate::core::recursive_search::term::TermError) -> String {
    format!("Search: {}", msg_term_error(e))
}

pub const MSG_RECURSIVE_MATCH_INTERRUPTED: &str = "Matching stopped before it finished";

pub const MSG_RECURSIVE_MATCHING: &str = "matching…";
pub const MSG_ZOXIDE_QUERY: &str = "asking zoxide…";
pub const MSG_ZOXIDE_ADD: &str = "telling zoxide…";
pub const MSG_RECURSIVE_ZOXIDE_TIMED_OUT: &str = "zoxide timed out, walk only";
pub fn msg_recursive_zoxide_failed(why: &str) -> String {
    format!("zoxide failed ({why}), walk only")
}
pub const MSG_RECURSIVE_CANDIDATE_MISSING: &str = "A candidate to compare is missing";
pub const MSG_RECURSIVE_RECEIVER_GONE: &str = "Nobody is taking the hits any more";

pub const RECURSIVE_PROMPT: &str = "//";
pub const MSG_RECURSIVE_TYPE_A_TERM: &str = "Recursive search: type a term (Enter: flat view)";
pub fn msg_recursive_searching(hits: usize, candidates: usize) -> String {
    let h = if hits == 1 {
        "1 hit".to_string()
    } else {
        format!("{hits} hits")
    };
    format!(
        "{h} in {}, searching…",
        count(candidates, "entry", "entries")
    )
}
pub fn msg_recursive_hits(hits: usize, candidates: usize) -> String {
    let h = if hits == 1 {
        "1 hit".to_string()
    } else {
        format!("{hits} hits")
    };
    format!("{h} in {}", count(candidates, "entry", "entries"))
}
pub fn msg_recursive_capped(hits: usize, candidates: usize) -> String {
    format!(
        "{}, walk stopped at cap",
        msg_recursive_hits(hits, candidates)
    )
}
pub fn msg_recursive_incomplete(hits: usize) -> String {
    let h = if hits == 1 {
        "1 hit".to_string()
    } else {
        format!("{hits} hits")
    };
    format!("{h} — incomplete")
}
pub fn msg_recursive_marks(marked: usize, hidden: usize) -> String {
    if hidden == 0 {
        format!("{marked} marked")
    } else {
        format!("{marked} marked, {hidden} hidden")
    }
}
pub fn msg_recursive_failed(why: &str) -> String {
    format!("Recursive search failed: {why}")
}
pub const MSG_RECURSIVE_NO_REFRESH: &str =
    "The search hit view is a search result; leave it (Escape) to reload the folder";

#[cfg(test)]
mod tests {
    #[test]
    fn a_count_of_one_takes_the_singular() {
        assert_eq!(super::msg_preview_text(1, false, true), "1 line · UTF-8");
        assert_eq!(super::msg_preview_text(2, false, true), "2 lines · UTF-8");
        assert_eq!(
            super::msg_preview_text(1, true, true),
            "1 line shown · UTF-8 preview"
        );
        assert_eq!(
            super::msg_items_total(1, 1, 0, "visible", "hidden"),
            "1 item (1 visible, 0 hidden)"
        );
        assert_eq!(
            super::msg_items_total(0, 0, 0, "visible", "hidden"),
            "0 items (0 visible, 0 hidden)"
        );
        assert_eq!(super::msg_flat_scanning(1), "1 entry…");
        assert_eq!(super::msg_flat_scanning(5), "5 entries…");
        assert_eq!(super::msg_flat_capped(1), "Flat view shows the first entry");
        assert_eq!(super::msg_recursive_hits(1, 1), "1 hit in 1 entry");
        assert_eq!(
            super::msg_recursive_searching(2, 3),
            "2 hits in 3 entries, searching…"
        );
        assert_eq!(
            super::msg_trash_stall_counts(1, 2),
            "1 moved to the trash (Ctrl+Z restores it). 2 not moved."
        );
        assert_eq!(
            super::lbl_image_paste_hint("image/png", 1),
            "image/png · 1 byte"
        );
    }

    #[test]
    fn marked_status_names_the_target_rule_and_a_cursor_outside() {
        assert_eq!(
            super::msg_marked(3, None),
            "3 marked · file operations target marks"
        );
        assert_eq!(
            super::msg_marked(1, Some("f_290.txt")),
            "1 marked · file operations target marks · cursor outside marks: f_290.txt"
        );
        assert_eq!(
            super::msg_trash_marked(1),
            "Moving 1 marked item to the trash"
        );
        assert_eq!(
            super::msg_trash_marked(4),
            "Moving 4 marked items to the trash"
        );
        assert_eq!(
            super::msg_perm_delete_marked(1),
            "Permanently delete this marked file?"
        );
        assert_eq!(
            super::msg_perm_delete_marked(2),
            "Permanently delete 2 marked files?"
        );
    }

    use super::*;
    use std::path::Path;

    fn io(errno: rustix::io::Errno) -> OpCause {
        OpCause::Io(errno.into())
    }

    #[test]
    fn type_labels_speak_drakes_voice() {
        assert_eq!(type_label("inode/directory", "src"), "Folder");
        assert_eq!(type_label("application/pdf", "a.pdf"), "PDF document");
        assert_eq!(type_label("image/png", "a.png"), "PNG image");
        assert_eq!(type_label("image/x-icon", "a.ico"), "ICON image");
        assert_eq!(type_label("audio/flac", "a.flac"), "FLAC audio");
        assert_eq!(type_label("video/mp4", "a.mp4"), "MP4 video");
        assert_eq!(type_label("video/x-matroska", "a.mkv"), "MATROSKA video");
        assert_eq!(
            type_label("application/octet-stream", "blob.bin"),
            "BIN file"
        );
        assert_eq!(type_label("application/octet-stream", "README"), "File");
        assert_eq!(type_label("chemical/x-pdb", "a.pdb"), "chemical/x-pdb");
    }

    #[test]
    fn item_count_names_visible_and_hidden() {
        assert_eq!(
            msg_items_total(45, 6, 39, "visible", "hidden"),
            "45 items (6 visible, 39 hidden)"
        );
        assert_eq!(msg_items_total(45, 45, 0, "󰈈", "󰈉"), "45 items (45 󰈈 0 󰈉)");
    }

    #[test]
    fn errno_becomes_a_reason() {
        use rustix::io::Errno as E;
        assert_eq!(
            human_reason(OpVerb::Copy, &io(E::NOSPC)),
            "there isn't enough space"
        );
        assert_eq!(
            human_reason(OpVerb::Copy, &io(E::ROFS)),
            "the drive is read-only"
        );
        assert_eq!(
            human_reason(OpVerb::Delete, &io(E::ACCESS)),
            "you don't have permission"
        );
        assert_eq!(
            human_reason(OpVerb::Hardlink, &io(E::XDEV)),
            "they're on different drives"
        );
        assert_eq!(
            human_reason(OpVerb::Rmdir, &io(E::NOTEMPTY)),
            "the folder isn't empty"
        );
        assert_eq!(
            human_reason(OpVerb::Hardlink, &io(E::PERM)),
            "the system doesn't allow a hard link here"
        );
        assert_eq!(
            human_reason(OpVerb::Delete, &io(E::PERM)),
            "the system doesn't allow it"
        );
    }

    #[test]
    fn gio_kind_becomes_a_reason() {
        let unsupported = gio::glib::Error::new(
            gio::IOErrorEnum::NotSupported,
            "Trashing on system internal mounts is not supported",
        );
        assert_eq!(
            human_reason(OpVerb::Trash, &OpCause::Gio(unsupported)),
            "this drive has no trash"
        );
        let exists =
            gio::glib::Error::new(gio::IOErrorEnum::Exists, "Error renaming file: File exists");
        assert_eq!(
            human_reason(OpVerb::Rename, &OpCause::Gio(exists)),
            "something with that name already exists"
        );
    }

    #[test]
    fn unknown_error_keeps_its_own_message() {
        let odd = gio::glib::Error::new(gio::IOErrorEnum::Failed, "something odd");
        assert_eq!(
            human_reason(OpVerb::Copy, &OpCause::Gio(odd)),
            "something odd"
        );
    }

    #[test]
    fn message_names_verb_path_and_reason() {
        let msg = msg_op_two_path_failed(
            OpVerb::Hardlink,
            Path::new("/tmp/link"),
            Path::new("/home"),
            OpCause::Reason("folders can't be hard-linked"),
        );
        assert_eq!(
            msg,
            "Couldn't create hard link /tmp/link → /home: folders can't be hard-linked."
        );
    }
}
