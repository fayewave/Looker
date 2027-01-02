//! What the explorer does to files, as VEIL Transient does it: drag rows onto a folder to move them (Ctrl copies),
//! Ctrl+C / Ctrl+X / Ctrl+V with Explorer's clipboard (files copied here paste in Explorer and the other way
//! round), Delete (to the Recycle Bin), Ctrl+Shift+N for a new folder with its name ready to type, F2 to
//! rename in the row, Ctrl+D and Alt+1..7 for favourites and colour tags. Moves, copies, renames and new
//! folders go on an undo stack: Ctrl+Z puts a move back, sends a copy's copies to the Recycle Bin, renames
//! back, or removes a new folder that's still empty; Ctrl+Y does it again. Disk work runs in `fileops` and
//! comes back as `WM_FILE_OP`. Also the explorer's menus: a row's, the list's, the sidebar's, a crumb's
//! folders, History and the folders/files grouping.

use std::collections::HashSet;

use super::explorer::{EField, SideTarget};
use super::menus::{Action, MenuKind};
use super::*;
use crate::explorer::{self, ColKind, Kind, Layout, Place, Scope};
use crate::fileops::{self, Done, Origin, Transfer};
use crate::textedit::TextEdit;
use crate::ui::{Entry, Menu, MenuItem, TextField};

/// One undoable file operation, as it was done: `(from, to)` for each item moved, copied or renamed.
pub(super) enum Step {
    /// And the folders undoing it made again (`Transfer::made`), which the redo removes.
    Move(Vec<(PathBuf, PathBuf)>, Vec<PathBuf>),
    Copy(Vec<(PathBuf, PathBuf)>),
    /// A new folder, or (true) a new empty file.
    NewFolder(PathBuf, bool),
    Rename(PathBuf, PathBuf),
    /// Several renamed at once (app/batchrename.rs).
    RenameMany(Vec<(PathBuf, PathBuf)>),
    /// Shortcuts made (Alt-drag, a right-drag's menu): each target and its `.lnk`.
    Shortcuts(Vec<(PathBuf, PathBuf)>),
    /// Sent to the Recycle Bin: where each was and its file in the bin.
    Delete(Vec<(PathBuf, PathBuf)>),
}

impl Step {
    /// What undoing it does, for the menu: "move", "copy", "rename", "new folder".
    fn what(&self) -> &'static str {
        match self {
            Step::Move(..) => "move",
            Step::Copy(_) => "copy",
            Step::NewFolder(_, false) => "new folder",
            Step::NewFolder(_, true) => "new file",
            Step::Rename(..) | Step::RenameMany(_) => "rename",
            Step::Shortcuts(_) => "shortcuts",
            Step::Delete(_) => "delete",
        }
    }
}

const CLIPBOARD_BUSY: &str = "Another app is using the clipboard. Try again.";

fn items(n: usize) -> String {
    if n == 1 { "1 item".into() } else { format!("{n} items") }
}

pub(super) fn item(action: Action, glyph: u16, label: &str, accel: Option<&'static str>, enabled: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: Some(glyph), label: label.into(), accel, check: None, enabled, current: false })
}

thread_local! {
    /// Cut files being pasted, in whichever window, and the clipboard's number then: they've moved, it empties (unless
    /// something else has gone on it since).
    static PASTED: std::cell::RefCell<Option<(HashSet<String>, u32)>> = const { std::cell::RefCell::new(None) };
}

fn clipboard_has_files() -> bool {
    use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    unsafe {
        // Files, or shell items (a phone's, copied in Looker or Explorer).
        IsClipboardFormatAvailable(windows::Win32::System::Ole::CF_HDROP.0 as u32).is_ok()
            || IsClipboardFormatAvailable(RegisterClipboardFormatW(windows::core::w!("Shell IDList Array"))).is_ok()
    }
}

impl App {
    pub(super) fn record_step(&mut self, step: Step, origin: Origin) {
        self.record(step, origin);
    }

    fn record(&mut self, step: Step, origin: Origin) {
        let e = &mut self.explorer;
        e.undo_at += 1;
        match origin {
            Origin::User => {
                e.undo.push(step);
                e.redo.clear();
            }
            Origin::Undo => e.redo.push(step),
            Origin::Redo => e.undo.push(step),
        }
    }

    /// An undo or redo that failed goes back where it was, to be tried again.
    pub(super) fn put_back(&mut self, step: Step, origin: Origin) {
        self.explorer.undo_at += 1;
        match origin {
            Origin::User => {}
            Origin::Undo => self.explorer.undo.push(step),
            Origin::Redo => self.explorer.redo.push(step),
        }
    }

    // --- Moves and copies ---------------------------------------------------------------------------

    pub(super) fn explorer_transfer(&mut self, paths: Vec<PathBuf>, dest: PathBuf, copy: bool) {
        if paths.is_empty() || !copy && self.refuse_roots(&paths, "moved") {
            return;
        }
        if !copy && paths.iter().all(|p| p.parent().is_some_and(|d| explorer::same_path(d, &dest))) {
            let what = if paths.len() == 1 { format!("\u{201c}{}\u{201d} is", explorer::folder_name(&paths[0])) } else { "They're".into() };
            self.show_tab_toast(format!("{what} already in \u{201c}{}\u{201d}", explorer::folder_name(&dest)), false);
            return;
        }
        // An STA: Windows' copy engine shows its progress window and asks about name clashes, owned by ours.
        let owner = Some(self.hwnd.0 as isize);
        if !copy {
            self.release_watchers(&paths);
        }
        fileops::spawn(self.hwnd, true, move || Done::Transferred(fileops::transfer(&paths, &dest, copy, Origin::User, owner)));
    }

    /// Says so when a drive or a share is among `paths`: they can't be `done` ("moved").
    pub(super) fn refuse_roots(&mut self, paths: &[PathBuf], done: &str) -> bool {
        let any = paths.iter().any(|p| explorer::is_root(p));
        if any {
            self.show_tab_toast(format!("Drives and shared folders can't be {done}"), false);
        }
        any
    }

    fn on_transferred(&mut self, t: Transfer) {
        if !t.copy {
            for (from, to) in &t.pairs {
                self.explorer.tags.moved(from, to);
                self.explorer.history.moved(from, to);
                self.video_moved_to(from, to);
                self.info_moved(from, to);
                self.tabs_moved(from, to);
                if self.settings.folder_moved(from, to) {
                    settings::save(&self.settings);
                }
            }
        }
        let n = t.pairs.len();
        let dest = t.pairs.first().and_then(|(_, to)| to.parent()).map(explorer::folder_name).unwrap_or_default();
        let verb = if t.copy { "copy" } else { "move" };
        let msg = match t.origin {
            // Cancelled in Windows' progress window: what went before stays (and can be undone).
            // (Or every one was skipped.)
            _ if n == 0 => String::new(),
            _ if t.stopped => format!("Stopped after {} {}", if t.copy { "copying" } else { "moving" }, items(n)),
            Origin::User if t.copy => format!("Copied {} to {dest}", items(n)),
            Origin::User => format!("Moved {} to {dest}", items(n)),
            Origin::Undo => "Undo".to_string(),
            Origin::Redo => "Redo".to_string(),
        };
        // Cut files that have been pasted: the clipboard empties, as after Explorer's paste.
        if !t.copy && t.origin == Origin::User {
            let moved: HashSet<String> = t.pairs.iter().map(|(f, _)| explorer::norm(f)).collect();
            let ours = |c: &Option<(HashSet<String>, u32)>| c.as_ref().filter(|(set, _)| set.iter().any(|k| moved.contains(k))).map(|(_, seq)| *seq);
            let was = [ours(&self.explorer.cut), PASTED.with(|p| ours(&p.borrow()))];
            if was[0].is_some() {
                self.explorer.cut = None;
            }
            if was[1].is_some() {
                PASTED.with(|p| p.borrow_mut().take());
            }
            if was.into_iter().flatten().any(|seq| !clipboard::changed_since(seq)) {
                clipboard::clear(self.hwnd);
            }
        }
        if n > 0 {
            let step = if t.copy { Step::Copy(t.pairs) } else { Step::Move(t.pairs, t.made.clone()) };
            self.record(step, t.origin);
        }
        if !t.left.is_empty() {
            self.put_back(if t.copy { Step::Copy(t.left) } else { Step::Move(t.left, Vec::new()) }, t.origin);
        }
        match t.failed.first() {
            Some((p, why)) if n == 0 => self.show_tab_toast(format!("Couldn't {verb} {}: {why}", explorer::folder_name(p)), false),
            Some(_) => self.show_tab_toast(format!("{msg} ({} couldn't)", t.failed.len()), false),
            None if n > 0 && t.origin == Origin::User => self.show_undo_toast(msg),
            None if !msg.is_empty() => self.show_tab_toast(msg, false),
            None => {}
        }
        self.explorer_refresh();
        self.explorer_tags_changed();
    }

    // --- Clipboard ----------------------------------------------------------------------------------

    /// Ctrl+C / Ctrl+X: the selection onto the clipboard as files. Cut rows show faded until they're pasted
    /// or something else goes on the clipboard.
    pub(super) fn explorer_clip(&mut self, cut: bool) {
        self.clip_paths(self.explorer.targets(), cut);
    }

    fn clip_paths(&mut self, paths: Vec<PathBuf>, cut: bool) {
        // Recycled items leave the bin by Restore (their files there have the bin's own names).
        if self.explorer.place == Some(Place::RecycleBin) {
            self.show_tab_toast("Restore items to use them again", false);
            return;
        }
        // (A share can be copied, as any folder.)
        let roots: Vec<PathBuf> = paths.iter().filter(|p| cut || !p.to_string_lossy().starts_with(r"\\")).cloned().collect();
        if paths.is_empty() || self.refuse_roots(&roots, if cut { "cut" } else { "copied" }) {
            return;
        }
        let set = if paths.iter().any(|p| p.to_string_lossy().starts_with("::")) {
            clipboard::set_shell_items(&paths)
        } else {
            clipboard::set_files(self.hwnd, &paths, cut)
        };
        match set {
            Some(seq) => {
                self.explorer.cut = cut.then(|| (paths.iter().map(|p| explorer::norm(p)).collect(), seq));
                self.show_tab_toast(format!("{} {}", if cut { "Cut" } else { "Copied" }, items(paths.len())), false);
            }
            None => self.show_tab_toast(CLIPBOARD_BUSY, false),
        }
    }

    /// Ctrl+V: the clipboard's files into the folder showing (or `into`): a copy copies, a cut moves.
    pub(super) fn explorer_paste(&mut self, into: Option<PathBuf>) {
        let Some(dest) = into.or_else(|| self.write_dest()) else {
            self.show_tab_toast("Open a folder to paste into", false);
            return;
        };
        let (paths, cut) = match clipboard::get_files(self.hwnd) {
            Ok(Some(x)) => x,
            Ok(None) => return self.show_tab_toast("No files on the clipboard", false),
            Err(()) => return self.show_tab_toast(CLIPBOARD_BUSY, false),
        };
        if cut {
            let keys = paths.iter().map(|p| explorer::norm(p)).collect();
            PASTED.with(|p| *p.borrow_mut() = Some((keys, clipboard::sequence())));
        }
        self.explorer_transfer(paths, dest, !cut);
    }

    // --- Delete -------------------------------------------------------------------------------------

    /// Del: the selection to the Recycle Bin, after asking (one item asks as the viewer's Delete does).
    pub(super) fn explorer_delete(&mut self) {
        self.delete_paths(self.explorer.targets());
    }

    fn delete_paths(&mut self, paths: Vec<PathBuf>) {
        if self.explorer.place == Some(Place::RecycleBin) {
            self.ask_delete_forever(paths);
            return;
        }
        if self.refuse_roots(&paths, "deleted") {
            return;
        }
        match paths.len() {
            0 => {}
            1 => self.confirm_delete_path(paths[0].clone(), true),
            _ if !self.settings.confirm_recycle => self.recycle_many(paths, None),
            n => {
                let body = format!("Move these {n} items to the Recycle Bin?");
                let buttons = vec![ui::DialogButton::serious("Delete", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
                self.open_dialog_ui(actions::DialogKind::DeleteMany(paths), ui::Dialog::new(format!("Delete {n} items"), body, buttons, 0, true));
            }
        }
    }

    pub(super) fn recycle_many(&mut self, paths: Vec<PathBuf>, undo: Option<(Vec<(PathBuf, PathBuf)>, Origin, bool)>) {
        self.recycle_as(paths, undo, Origin::User);
    }

    fn recycle_as(&mut self, paths: Vec<PathBuf>, undo: Option<(Vec<(PathBuf, PathBuf)>, Origin, bool)>, origin: Origin) {
        if self.refuse_roots(&paths, "deleted") {
            return;
        }
        let owner = self.hwnd.0 as isize;
        self.release_watchers(&paths);
        fileops::spawn(self.hwnd, true, move || Done::RecycledMany { paths: fileops::recycle_all(paths, owner), undo, origin });
    }

    /// Deleted (or deleted again, `origin` a redo), of `asked` items: on the undo list, and said. Not one Windows deleted
    /// for good.
    pub(super) fn deleted(&mut self, gone: Vec<(PathBuf, Option<PathBuf>)>, asked: usize, origin: Origin) {
        let n = gone.len();
        let what = if n < asked { format!("Deleted {n} of {}", items(asked)) } else { format!("Deleted {}", items(n)) };
        let pairs: Vec<(PathBuf, PathBuf)> = gone.into_iter().filter_map(|(p, bin)| Some((p, bin?))).collect();
        let all = pairs.len() == n;
        if !pairs.is_empty() {
            self.record(Step::Delete(pairs), origin);
        }
        match origin {
            Origin::Redo if n == asked => self.show_tab_toast("Redo", false),
            _ if all => self.show_undo_toast(what),
            _ => self.show_tab_toast(what, false),
        }
    }

    /// A delete undone.
    fn on_undeleted(&mut self, back: Vec<(PathBuf, PathBuf)>, left: Vec<(PathBuf, PathBuf)>, why: Option<String>) {
        let n = back.len();
        if !back.is_empty() {
            self.explorer.selected = back.iter().map(|(p, _)| explorer::norm(p)).collect();
            self.explorer.cursor = back.first().map(|(p, _)| p.clone());
            self.record(Step::Delete(back), Origin::Undo);
        }
        if !left.is_empty() {
            self.put_back(Step::Delete(left), Origin::Undo);
        }
        match why {
            None => self.show_tab_toast("Undo", false),
            Some(why) if n == 0 => self.show_tab_toast(format!("Couldn't restore: {why}"), false),
            Some(why) => self.show_tab_toast(format!("Restored {}, but couldn't restore the rest: {why}", items(n)), false),
        }
        self.explorer_refresh();
    }

    fn on_recycled_many(&mut self, paths: Vec<(PathBuf, bool, Option<PathBuf>)>, undo: Option<(Vec<(PathBuf, PathBuf)>, Origin, bool)>, origin: Origin) {
        let asked = paths.len();
        let gone: Vec<(PathBuf, Option<PathBuf>)> = paths.into_iter().filter(|(_, ok, _)| *ok).map(|(p, _, bin)| (p, bin)).collect();
        for (p, _) in &gone {
            self.on_recycled(p.clone(), true);
        }
        match undo {
            Some((pairs, origin, links)) => {
                let step = if links { Step::Shortcuts } else { Step::Copy };
                // Those still there (open in an app) can be undone another time. (A phone's can't be looked for: Windows
                // said which went.)
                let still = |c: &PathBuf| if fileops::is_shell_name(c) { !gone.iter().any(|(p, _)| p == c) } else { std::fs::symlink_metadata(c).is_ok() };
                let (left, went): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|(_, c)| still(c));
                let n = left.len();
                if !went.is_empty() {
                    self.record(step(went), origin);
                }
                if n > 0 {
                    self.put_back(step(left), origin);
                }
                self.show_tab_toast(if n == 0 { "Undo".to_string() } else { format!("Couldn't delete {}", items(n)) }, false);
            }
            None if !gone.is_empty() => self.deleted(gone, asked, origin),
            None => self.show_tab_toast("Couldn't delete", false),
        }
        self.explorer_refresh();
    }

    // --- New folder and rename ----------------------------------------------------------------------

    /// Ctrl+Shift+N: "New folder" in the folder showing, its name ready to type once it's listed.
    pub(super) fn explorer_new_folder(&mut self) {
        let Some(dir) = self.write_dest() else {
            self.show_tab_toast("Open a folder to make one in", false);
            return;
        };
        fileops::spawn(self.hwnd, false, move || Done::NewFolder { path: fileops::new_folder(&dir), want: None, origin: Origin::User, file: false });
    }

    /// The command row's New ▸ Text document: "New Text Document.txt" in the folder showing, its name ready to type.
    pub(super) fn explorer_new_text_file(&mut self) {
        let Some(dir) = self.write_dest() else {
            self.show_tab_toast("Open a folder to make one in", false);
            return;
        };
        fileops::spawn(self.hwnd, false, move || Done::NewFolder { path: fileops::new_text_file(&dir), want: None, origin: Origin::User, file: true });
    }

    /// The command row's New: a folder or a text document.
    pub(super) fn explorer_new_menu(&mut self, anchor: D2D_RECT_F) {
        if matches!(self.menu, Some((MenuKind::NewItem, _))) {
            self.close_menu();
            return;
        }
        let folder = self.write_dest().is_some();
        let e = vec![
            item(Action::NewFolder, 0xE8F4, "Folder", accel(Cmd::NewFolder), folder),
            item(Action::NewTextFile, 0xE8A5, "Text document", None, folder),
            item(Action::NewArchive, 0xF012, "Archive\u{2026}", None, folder),
        ];
        self.show_menu_below(MenuKind::NewItem, e, anchor);
    }

    /// A command row button pressed (`explorer_view::COMMANDS`).
    pub(super) fn explorer_command(&mut self, i: u8, anchor: D2D_RECT_F) {
        match i {
            0 => self.explorer_new_menu(anchor),
            1 => self.explorer_clip(true),
            2 => self.explorer_clip(false),
            3 => self.explorer_paste(None),
            4 => self.explorer_rename_cursor(),
            5 => {
                let files = self.explorer.files_among(&self.explorer.targets());
                if files.is_empty() {
                    self.show_tab_toast("Pick files to share", false);
                } else {
                    self.share(files);
                }
            }
            6 => self.explorer_delete(),
            _ => {}
        }
        self.invalidate();
    }

    /// Whether command `i` can act now (cheap: drawn every frame).
    pub(super) fn explorer_command_enabled(&self, i: u8) -> bool {
        let e = &self.explorer;
        let bin = e.place == Some(Place::RecycleBin);
        let n = if e.selected.is_empty() { e.cursor.as_ref().is_some_and(|c| e.index_of(c).is_some()) as usize } else { e.selected.len() };
        // Drives (`norm` keys: "d:"), which aren't in any folder.
        let drives = !matches!(e.place, Some(Place::Folder(_)))
            && if e.selected.is_empty() { e.cursor.as_deref().is_some_and(explorer::is_root) } else { e.selected.iter().any(|k| k.len() <= 3) };
        match i {
            0 => self.write_dest().is_some(),
            1 | 2 | 5 => n > 0 && !bin && !drives,
            3 => self.write_dest().is_some() && clipboard_has_files(),
            4 => n >= 1 && !bin && !drives,
            6 => n > 0 && !drives,
            _ => false,
        }
    }

    /// F2: the row's name becomes a text box, the name without its extension selected (a folder: all of it).
    pub(super) fn explorer_begin_rename(&mut self, path: PathBuf) {
        if self.explorer.place == Some(Place::RecycleBin) || self.refuse_roots(std::slice::from_ref(&path), "renamed here") {
            return;
        }
        let Some(vi) = self.explorer.index_of(&path) else { return };
        let is_dir = self.explorer.row(vi).is_some_and(|r| r.is_folder());
        // A phone's item: its name, not its shell name's last part (an object id).
        let name = self.explorer.row(vi).filter(|r| r.is_device()).map_or_else(|| explorer::folder_name(&path), |r| r.name.clone());
        let mut edit = TextEdit::new(&name);
        let end = match name.rfind('.') {
            Some(dot) if dot > 0 && !is_dir => name[..dot].encode_utf16().count(),
            _ => edit.units().len(),
        };
        edit.select(0, end);
        self.explorer.rename = Some((path, TextField::new(edit)));
        self.explorer.reveal = Some(vi);
        self.explorer_focus_field(EField::Rename);
    }

    /// F2 and the command row's Rename: the row's name in place, or with several picked, the batch rename card.
    pub(super) fn explorer_rename_cursor(&mut self) {
        let targets = self.explorer.targets();
        if targets.len() > 1 {
            self.open_batch_rename(targets);
        } else if let Some(p) = targets.into_iter().next() {
            self.explorer_begin_rename(p);
        }
    }

    /// Enter (or a press elsewhere) commits the name; Escape drops it.
    pub(super) fn explorer_finish_rename(&mut self, commit: bool) {
        let Some((path, f)) = self.explorer.rename.take() else { return };
        if self.explorer.field == Some(EField::Rename) {
            self.explorer_blur_field();
        }
        let name = f.edit.text();
        if !commit || name.trim().is_empty() || name == explorer::folder_name(&path) {
            self.invalidate();
            return;
        }
        self.release_watchers(std::slice::from_ref(&path));
        fileops::spawn(self.hwnd, false, move || {
            let to = fileops::rename_item(&path, &name);
            Done::RenamedItem { from: path, to, want: None, origin: Origin::User }
        });
    }

    fn on_renamed_item(&mut self, from: PathBuf, to: Result<PathBuf, String>, want: Option<PathBuf>, origin: Origin) {
        match to {
            Ok(to) => {
                self.explorer.tags.moved(&from, &to);
                self.explorer.history.moved(&from, &to);
                self.tabs_moved(&from, &to);
                if self.settings.folder_moved(&from, &to) {
                    settings::save(&self.settings);
                }
                if self.explorer.cursor.as_deref().is_some_and(|c| explorer::same_path(c, &from)) {
                    self.explorer.cursor = Some(to.clone());
                    self.explorer.selected = [explorer::norm(&to)].into();
                }
                self.on_renamed(from.clone(), Ok(to.clone()));
                if !fileops::is_shell_name(&to) {
                    self.record(Step::Rename(from, to), origin);
                }
                if origin != Origin::User {
                    self.show_tab_toast(if origin == Origin::Undo { "Undo" } else { "Redo" }, false);
                }
                self.explorer_refresh();
                self.explorer_tags_changed();
            }
            Err(e) => {
                if let Some(want) = want {
                    for (now, name) in fileops::could_retry(&[(from, want)]) {
                        self.put_back(Step::Rename(name, now), origin);
                    }
                }
                self.explorer_refresh();
                self.show_tab_toast(e, false);
            }
        }
    }

    // --- Favourites and colours ---------------------------------------------------------------------

    /// Ctrl+D: stars the selection (or takes the star off, if they all have it).
    pub(super) fn explorer_favourite(&mut self) {
        let paths = self.explorer.all_targets();
        self.favourite_paths(paths);
    }

    /// Stars `paths` (or takes the star off, if they all have it).
    fn favourite_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let on = self.explorer.tags.toggle_favourite(&paths);
        self.show_tab_toast(if on { "Added to favourites" } else { "Removed from favourites" }, false);
        self.explorer_tags_changed();
    }

    /// Alt+1..7 (Alt+0 clears): a colour tag on the selection; the colour they all have already comes off.
    pub(super) fn explorer_colour(&mut self, c: Option<u8>) {
        let paths = self.explorer.all_targets();
        self.colour_paths(paths, c);
    }

    /// A colour tag on `paths`; the colour they all have already comes off.
    fn colour_paths(&mut self, paths: Vec<PathBuf>, c: Option<u8>) {
        if paths.is_empty() {
            return;
        }
        self.explorer.tags.set_colour(&paths, c);
        self.explorer_tags_changed();
    }

    // --- Undo and redo ------------------------------------------------------------------------------

    pub(super) fn explorer_undo(&mut self) {
        self.explorer.undo_at += 1;
        match self.explorer.undo.pop() {
            Some(s) => self.replay(s, Origin::Undo),
            None => self.show_tab_toast("Nothing to undo", false),
        }
    }

    pub(super) fn explorer_redo(&mut self) {
        self.explorer.undo_at += 1;
        match self.explorer.redo.pop() {
            Some(s) => self.replay(s, Origin::Redo),
            None => self.show_tab_toast("Nothing to redo", false),
        }
    }

    /// Does a step the other way: a move goes back, a copy's copies are recycled (or made again, redoing it),
    /// a rename goes back, a new folder is removed while it's empty (or made again).
    fn replay(&mut self, step: Step, origin: Origin) {
        let owner = Some(self.hwnd.0 as isize);
        match step {
            Step::Move(pairs, made) => {
                self.release_watchers(&pairs.iter().map(|(_, to)| to.clone()).collect::<Vec<_>>());
                fileops::spawn(self.hwnd, true, move || Done::Transferred(fileops::transfer_back(&pairs, &made, origin, owner)));
            }
            Step::Copy(pairs) if origin == Origin::Undo => {
                let copies = pairs.iter().map(|(_, c)| c.clone()).collect();
                self.recycle_many(copies, Some((pairs, origin, false)));
            }
            Step::Copy(pairs) => {
                fileops::spawn(self.hwnd, true, move || Done::Transferred(fileops::copy_again(&pairs, owner)));
            }
            Step::Shortcuts(pairs) if origin == Origin::Undo => {
                let links = pairs.iter().map(|(_, l)| l.clone()).collect();
                self.recycle_many(links, Some((pairs, origin, true)));
            }
            Step::Shortcuts(pairs) => {
                let Some(dest) = pairs.first().and_then(|(_, l)| l.parent()).map(Path::to_path_buf) else { return };
                let targets = pairs.into_iter().map(|(t, _)| t).collect();
                self.make_shortcuts(targets, dest, origin);
            }
            Step::Delete(pairs) if origin == Origin::Undo => {
                let owner = self.hwnd.0 as isize;
                fileops::spawn(self.hwnd, true, move || fileops::undelete(pairs, owner));
            }
            Step::Delete(pairs) => self.recycle_as(pairs.into_iter().map(|(p, _)| p).collect(), None, origin),
            Step::NewFolder(p, file) if origin == Origin::Undo => {
                fileops::spawn(self.hwnd, false, move || {
                    let ok = if file { fileops::remove_empty_file(&p) } else { fileops::remove_empty_folder(&p) };
                    Done::FolderRemoved { path: p, ok, origin, file }
                });
            }
            Step::NewFolder(p, file) => {
                fileops::spawn(self.hwnd, false, move || {
                    let want = Some(p.clone());
                    let path = if file {
                        fileops::make_empty_file(&p)
                    } else {
                        std::fs::create_dir(&p).map(|_| p).map_err(|e| format!("Couldn't make the folder again: {e}"))
                    };
                    Done::NewFolder { path, want, origin, file }
                });
            }
            Step::RenameMany(pairs) => {
                let back: Vec<(PathBuf, PathBuf)> = pairs.into_iter().map(|(f, t)| (t, f)).collect();
                self.release_watchers(&back.iter().map(|(now, _)| now.clone()).collect::<Vec<_>>());
                fileops::spawn(self.hwnd, false, move || {
                    let (done, failed) = fileops::rename_many(&back);
                    let stuck: Vec<_> = back.into_iter().filter(|(f, _)| failed.iter().any(|(p, _)| p == f)).collect();
                    let left = fileops::could_retry(&stuck).into_iter().map(|(now, name)| (name, now)).collect();
                    Done::RenamedMany { pairs: done, failed, left, origin }
                });
            }
            Step::Rename(from, to) => {
                self.release_watchers(std::slice::from_ref(&to));
                fileops::spawn(self.hwnd, false, move || {
                    let back = fileops::rename_exact(&to, &from);
                    Done::RenamedItem { from: to, to: back, want: Some(from), origin }
                });
            }
        }
    }

    /// The explorer's file operations, back from their threads.
    pub(super) fn on_explorer_file_op(&mut self, done: Done) {
        match done {
            Done::Transferred(t) => self.on_transferred(t),
            Done::RenamedItem { from, to, want, origin } => self.on_renamed_item(from, to, want, origin),
            Done::RecycledMany { paths, undo, origin } => self.on_recycled_many(paths, undo, origin),
            Done::Undeleted { back, left, why } => self.on_undeleted(back, left, why),
            Done::NewFolder { path: Ok(p), origin, file, .. } => {
                if !fileops::is_shell_name(&p) {
                    self.record(Step::NewFolder(p.clone(), file), origin);
                }
                match origin {
                    // (Moved on meanwhile, or in another pane: no name box here.)
                    Origin::User if fileops::is_shell_name(&p) || self.explorer.folder().is_some_and(|f| explorer::within(&p, &f)) => self.explorer.pending_rename = Some(p),
                    Origin::User => {}
                    Origin::Redo => self.show_tab_toast(if file { "Made the file again" } else { "Made the folder again" }, false),
                    Origin::Undo => {}
                }
                self.explorer_refresh();
            }
            Done::NewFolder { path: Err(e), want, origin, file } => {
                // (Not when something has its name now: that would block what's before it.)
                if let Some(p) = want.filter(|p| std::fs::symlink_metadata(p).is_err()) {
                    self.put_back(Step::NewFolder(p, file), origin);
                }
                self.show_tab_toast(e, false);
            }
            Done::FolderRemoved { path, ok, origin, file } => {
                if ok {
                    self.record(Step::NewFolder(path, file), origin);
                    self.show_tab_toast(if file { "Removed the new file" } else { "Removed the new folder" }, false);
                } else if file {
                    self.show_tab_toast("The file isn't empty any more, so it stays", false);
                } else {
                    self.show_tab_toast("The folder isn't empty any more, so it stays", false);
                }
                self.explorer_refresh();
            }
            _ => {}
        }
    }

    // --- Menus --------------------------------------------------------------------------------------

    pub(super) fn show_menu_below(&mut self, kind: MenuKind, entries: Vec<Entry<Action>>, anchor: D2D_RECT_F) {
        let Some(g) = &self.gfx else { return };
        self.menu = Some((kind, Menu::below(g, entries, anchor, self.menu_bounds_at(anchor))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// The favourites row and the colour swatches, for a row's menu.
    fn tag_entries(&self, paths: &[PathBuf]) -> Vec<Entry<Action>> {
        let fav = !paths.is_empty() && paths.iter().all(|p| self.explorer.tags.get(p).favourite);
        let colours: Vec<Option<u8>> = paths.iter().map(|p| self.explorer.tags.get(p).colour).collect();
        let all = |c: u8| !colours.is_empty() && colours.iter().all(|&x| x == Some(c));
        vec![
            item(Action::Favourite, if fav { 0xE735 } else { 0xE734 }, if fav { "Remove from favourites" } else { "Add to favourites" }, accel(Cmd::Favourite), true),
            Entry::Swatches(explorer::COLOURS.iter().enumerate().map(|(i, &(_, rgb_))| (Action::Colour(Some(i as u8)), rgb_, all(i as u8))).collect()),
        ]
    }

    /// The favourites row and the colours for one folder that isn't the selection (a tab's, a sidebar row's): the
    /// star's Ctrl+D is the selection's, so it isn't shown.
    fn folder_tag_entries(&self, f: &Path) -> Vec<Entry<Action>> {
        let mut tags = self.tag_entries(&[f.to_path_buf()]);
        if let Some(Entry::Item(it)) = tags.first_mut() {
            it.accel = None;
        }
        tags
    }

    /// A row's menu (right-click): what Explorer offers for it, on the selection when it's part of one.
    pub(super) fn explorer_menu(&mut self, vi: usize, x: f32, y: f32) {
        let Some(r) = self.explorer.row(vi).cloned() else { return };
        self.explorer.focused = true;
        self.explorer_commit_fields();
        if !self.explorer.is_selected(&r.path) {
            self.explorer.selected = [explorer::norm(&r.path)].into();
            self.explorer.anchor = Some(r.path.clone());
        }
        self.explorer.cursor = Some(r.path.clone());
        let paths = self.explorer.targets();
        let (e, skip) = self.row_entries(&r, &paths);
        if self.explorer.place == Some(Place::RecycleBin) {
            self.show_menu(MenuKind::Rows(paths), e, x, y);
            return;
        }
        let target = crate::shellmenu::Target::Items(paths.clone(), skip.into_iter().map(String::from).collect());
        self.show_menu_with_shell(MenuKind::Rows(paths), e, x, y, target);
    }

    /// A row's menu's own entries (`r` the row pressed, `paths` what it acts on), and the Windows verbs Looker
    /// has its own of here (shellmenu.rs leaves them out). The command palette lists them too.
    pub(super) fn row_entries(&self, r: &explorer::Row, paths: &[PathBuf]) -> (Vec<Entry<Action>>, Vec<&'static str>) {
        let paths = paths.to_vec();
        if self.explorer.place == Some(Place::RecycleBin) {
            let open = if r.kind == Kind::Image { "Open" } else { "Preview" };
            let e = vec![
                item(Action::Restore, 0xE7A7, "Restore", None, true),
                item(Action::DeleteForever, 0xE74D, "Delete permanently\u{2026}", accel(Cmd::Delete), true),
                Entry::Separator,
                item(Action::OpenItem, 0xE8A7, open, Some("Enter"), paths.len() == 1 && !r.is_folder()),
            ];
            return (e, Vec::new());
        }
        let n = paths.len();
        let single = n == 1;
        let folder = single && r.is_folder();
        let can_paste = clipboard_has_files();
        let mut e = Vec::new();
        if single && matches!(self.explorer.place, Some(Place::Search(..))) {
            e.push(item(Action::OpenLocation, 0xE838, "Open file location", None, true));
            e.push(Entry::Separator);
        }
        // Windows' rows Looker shows its own of here (shellmenu.rs leaves out the ones it always has).
        let mut skip: Vec<&'static str> = Vec::new();
        if single {
            match r.kind {
                Kind::Folder | Kind::Drive => {
                    e.push(item(Action::OpenItem, 0xE8B7, "Open", Some("Enter"), true));
                    e.push(item(Action::OpenInViewer, 0xE8A7, "Open in the viewer", None, r.kind == Kind::Folder));
                    e.push(item(Action::OpenInNewTab, 0xE8A0, "Open in new tab", Some("Middle-click"), r.kind == Kind::Folder));
                    e.push(item(Action::OpenInNewWindow, 0xE78B, "Open in new window", None, r.kind == Kind::Folder));
                    if crate::dvd::is_dvd(&r.path) {
                        e.push(item(Action::RipDvd, 0xE958, "Rip DVD\u{2026}", None, self.ripping.is_none()));
                    }
                }
                Kind::Image => {
                    e.push(item(Action::OpenItem, 0xE8A7, "Open", Some("Enter"), true));
                    // A still picture: Edit opens it in edit mode.
                    if super::edit::editable_format(&r.path) {
                        e.push(item(Action::Edit, 0xE70F, "Edit", None, true));
                        skip.push("edit");
                    }
                }
                Kind::Other => e.push(item(Action::OpenItem, 0xE8A7, "Open", Some("Enter"), true)),
            }
        }
        // Open with, Share and Print (shellverbs.rs), as Explorer's menu has them: files only, Open with for one
        // type at a time (one app gets them all), Print for photos.
        let files = self.explorer.all_files(&paths);
        if files {
            let ext = |p: &PathBuf| p.extension().map(|x| x.to_ascii_lowercase());
            if paths.iter().all(|p| ext(p) == ext(&paths[0])) {
                e.extend(self.open_with_entry(&paths));
            }
            e.push(item(Action::Share, 0xE72D, "Share\u{2026}", None, true));
            if paths.iter().all(|p| crate::print::printable(p)) {
                e.push(item(Action::Print, 0xE749, "Print\u{2026}", None, true));
                skip.push("print");
            }
        }
        if single || files {
            e.push(Entry::Separator);
        }
        // Paste edits (round 3): the edit copied or last saved, onto every photo picked.
        if super::batchedit::copied().is_some() {
            let photos = super::batchedit::pasteable(&paths).len();
            if photos > 0 {
                let free = self.pasting.is_none();
                let label = if photos == 1 { "Paste edits".to_string() } else { format!("Paste edits onto {photos} photos") };
                e.push(item(Action::PasteEdits(false), 0xE77F, &label, None, free));
                e.push(item(Action::PasteEdits(true), 0xE8C8, if photos == 1 { "Paste edits as a copy" } else { "Paste edits as copies" }, None, free));
                e.push(Entry::Separator);
            }
        }
        // Archives: unpacked beside themselves in one click, or into a folder picked.
        if super::extract::all_archives(&paths) {
            let free = self.extracting.is_none();
            let here = if single { format!("Extract to \u{201c}{}\u{201d}", super::archive::base_name(&r.path)) } else { format!("Extract {n} archives, each to its own folder") };
            e.push(item(Action::ArchiveExtractHere, 0xE8B7, &here, None, free));
            e.push(item(Action::ArchiveExtractTo, 0xE8DE, "Extract to\u{2026}", None, free));
            e.push(Entry::Separator);
        }
        // Compress to ▸ (Explorer's): files and folders on a disk, not drives, phones or search's mixed folders.
        let on_disk = paths.iter().all(|p| !fileops::is_shell_name(p)) && r.kind != Kind::Drive;
        if on_disk {
            use crate::imaging::archive::NewKind;
            let free = self.extracting.is_none();
            let rows = vec![
                item(Action::Compress(NewKind::Zip), 0xF012, "ZIP file", None, free),
                item(Action::Compress(NewKind::SevenZip), 0xF012, "7z file", None, free),
                item(Action::CompressLocked, 0xF012, "ZIP file with password\u{2026}", None, free),
            ];
            e.push(Entry::Sub(Some(0xF012), "Compress to".into(), rows));
            skip.push("compress");
        }
        // Convert to ▸ (3.1.144.0): still pictures written again in another format beside themselves.
        e.extend(self.convert_entry(&paths));
        let drive = r.kind == Kind::Drive;
        e.push(item(Action::Cut, 0xE8C6, "Cut", accel(Cmd::Cut), !drive));
        e.push(item(Action::CopyFiles, 0xE8C8, "Copy", accel(Cmd::Copy), !drive));
        if folder {
            e.push(item(Action::PasteInto, 0xE77F, "Paste into this folder", None, can_paste));
        } else {
            e.push(item(Action::Paste, 0xE77F, "Paste", accel(Cmd::Paste), can_paste && self.explorer.folder().is_some()));
        }
        e.push(Entry::Separator);
        let rename = if single { "Rename".to_string() } else { format!("Rename {n} items\u{2026}") };
        e.push(item(Action::Rename, 0xE8AC, &rename, accel(Cmd::Rename), !drive));
        e.push(item(Action::Delete, 0xE74D, &if single { "Delete".to_string() } else { format!("Delete {n} items") }, accel(Cmd::Delete), !drive));
        e.push(Entry::Separator);
        // Bookmark sits with the favourites star and the colours, as in a tab's menu.
        if folder {
            let marked = self.settings.is_bookmarked(&r.path);
            e.push(item(Action::Bookmark, if marked { 0xE840 } else { 0xE718 }, if marked { "Remove bookmark" } else { "Add bookmark" }, None, true));
        }
        e.extend(self.tag_entries(&paths));
        e.push(Entry::Separator);
        e.push(item(Action::CopyPath, 0xE71B, "Copy path", None, single));
        e.push(item(Action::Reveal, 0xEC50, "Reveal in Explorer\u{2026}", None, true));
        e.push(item(Action::Properties, 0xE946, "Properties", None, single));
        (e, skip)
    }

    /// The list's own menu, away from any row.
    pub(super) fn explorer_bg_menu(&mut self, x: f32, y: f32) {
        self.explorer.focused = true;
        // View, Sort by and Group by first, as File Explorer has them.
        let mut e = self.arrange_entries();
        e.push(Entry::Separator);
        e.extend(self.bg_entries());
        match self.explorer.folder().filter(|_| self.explorer.place != Some(Place::RecycleBin)) {
            Some(f) => self.show_menu_with_shell(MenuKind::ExplorerBg, e, x, y, crate::shellmenu::Target::Background(f)),
            None => self.show_menu(MenuKind::ExplorerBg, e, x, y),
        }
    }

    /// The list's own menu's entries under those (the command palette lists them too).
    pub(super) fn bg_entries(&self) -> Vec<Entry<Action>> {
        if self.explorer.place == Some(Place::RecycleBin) {
            let any = !self.explorer.rows.is_empty();
            return vec![
                item(Action::RestoreAll, 0xE7A7, "Restore all items", None, any),
                item(Action::EmptyBin, 0xE74D, "Empty Recycle Bin\u{2026}", None, any),
                Entry::Separator,
                item(Action::SelectAll, 0xE8B3, "Select all", accel(Cmd::SelectAll), any),
                item(Action::Refresh, 0xE72C, "Refresh", accel(Cmd::Refresh), true),
            ];
        }
        let folder = self.explorer.folder().is_some();
        let undo = self.explorer.undo.last().map(|s| format!("Undo {}", s.what()));
        let redo = self.explorer.redo.last().map(|s| format!("Redo {}", s.what()));
        let mut e = vec![
            item(Action::Undo, 0xE7A7, undo.as_deref().unwrap_or("Undo"), accel(Cmd::Undo), undo.is_some()),
            item(Action::Redo, 0xE7A6, redo.as_deref().unwrap_or("Redo"), accel(Cmd::Redo), redo.is_some()),
            Entry::Separator,
            item(Action::NewFolder, 0xE8F4, "New folder", accel(Cmd::NewFolder), folder),
            item(Action::Paste, 0xE77F, "Paste", accel(Cmd::Paste), folder && clipboard_has_files()),
            Entry::Separator,
            item(Action::SelectAll, 0xE8B3, "Select all", accel(Cmd::SelectAll), !self.explorer.view.is_empty()),
            item(Action::Refresh, 0xE72C, "Refresh", accel(Cmd::Refresh), true),
        ];
        if self.explorer.folder().is_some_and(|f| crate::dvd::is_dvd(&f)) {
            e.push(Entry::Separator);
            e.push(item(Action::RipDvd, 0xE958, "Rip DVD\u{2026}", None, self.ripping.is_none()));
        }
        e
    }

    /// A sidebar row's menu.
    pub(super) fn sidebar_menu(&mut self, i: usize, x: f32, y: f32) {
        let items_ = self.sidebar_items();
        let Some(SideTarget::Place(p)) = items_.get(i).map(|it| it.target.clone()) else { return };
        let mut e = vec![item(Action::OpenItem, 0xE8B7, "Open", None, true)];
        if p == Place::RecycleBin {
            e.push(item(Action::OpenInNewTab, 0xE8A0, "Open in new tab", None, true));
            e.push(item(Action::OpenInNewWindow, 0xE78B, "Open in new window", None, true));
            e.push(Entry::Separator);
            let marked = self.settings.is_bookmarked(Path::new(explorer::BIN_TARGET));
            e.push(item(Action::Bookmark, if marked { 0xE840 } else { 0xE718 }, if marked { "Remove bookmark" } else { "Add bookmark" }, None, true));
            e.push(item(Action::EmptyBin, 0xE74D, "Empty Recycle Bin\u{2026}", None, true));
        }
        if let Place::Folder(f) = &p {
            e.push(item(Action::OpenInViewer, 0xE8A7, "Open in the viewer", None, true));
            e.push(item(Action::OpenInNewTab, 0xE8A0, "Open in new tab", None, true));
            e.push(item(Action::OpenInNewWindow, 0xE78B, "Open in new window", None, true));
            e.push(Entry::Separator);
            e.push(item(Action::PasteInto, 0xE77F, "Paste into this folder", None, clipboard_has_files()));
            e.push(Entry::Separator);
            // Bookmark, the favourites star and the colours, as a folder's row and tab have them
            // (the sidebar's folders had Bookmark alone).
            let marked = self.settings.is_bookmarked(f);
            e.push(item(Action::Bookmark, if marked { 0xE840 } else { 0xE718 }, if marked { "Remove bookmark" } else { "Add bookmark" }, None, true));
            e.extend(self.folder_tag_entries(f));
            e.push(Entry::Separator);
            e.push(item(Action::CopyPath, 0xE71B, "Copy path", None, true));
            e.push(item(Action::Reveal, 0xEC50, "Reveal in Explorer\u{2026}", None, true));
            e.push(item(Action::Properties, 0xE946, "Properties", None, true));
        }
        // One of Looker's own rows (not a bookmark, a folder opened out under one, or History) can be hidden; its
        // heading's menu shows it again.
        if let Some((sec, _)) = self.side_entry(i).filter(|(s, _)| s.hides()) {
            e.push(Entry::Separator);
            // A folder dropped into the section is taken out instead.
            let (glyph, label) = if self.side_row_added(sec, &p) { (0xE738, "Remove from sidebar") } else { (0xED1A, "Hide from sidebar") };
            e.push(item(Action::HideSideRow(sec), glyph, label, None, true));
        }
        match &p {
            Place::Folder(f) => {
                let target = crate::shellmenu::Target::Items(vec![f.clone()], Vec::new());
                self.show_menu_with_shell(MenuKind::Side(p.clone()), e, x, y, target);
            }
            _ => self.show_menu(MenuKind::Side(p), e, x, y),
        }
    }

    /// The History drop-down, as VEIL Transient's: Back and Forward's places, oldest first, each with its icon,
    /// the current one outlined in the accent.
    pub(super) fn explorer_history_menu(&mut self, anchor: D2D_RECT_F) {
        let (places, at) = self.explorer.history.entries();
        if places.is_empty() {
            return;
        }
        let e = places
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let glyph = match p {
                    Place::Computer => 0xE7F8u16,
                    Place::Folder(_) => 0xE8B7,
                    Place::Collection(crate::explorer::Collection::Favourites) => 0xE734,
                    Place::Collection(_) => 0xE8EC,
                    Place::RecycleBin => 0xE74D,
                    Place::Shell(_) => 0xE8EA,
                    Place::Search(..) => 0xE721,
                };
                Entry::Item(MenuItem { icon: super::explorer_view::place_icon(p), tint: None, action: Action::HistoryJump(i), glyph: Some(glyph), label: p.name(), accel: None, check: None, enabled: true, current: Some(i) == at })
            })
            .collect();
        self.show_menu_below(MenuKind::History, e, anchor);
    }

    /// "Apply this view to": where the way this place is shown goes. Any change to it is kept for the place alone ("Only this
    /// folder"); All folders is the only way to change what every folder shows. The Folders and files
    /// button's until 4.0.28.0, when Sort and View took over its menu.
    pub(super) fn apply_view_entries(&self) -> Vec<Entry<Action>> {
        let ticked = |action, label: &str, on: bool, enabled: bool| {
            Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label: label.into(), accel: None, check: Some(on), enabled, current: false })
        };
        let plain = |action, label: String, enabled: bool| Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label, accel: None, check: None, enabled, current: false });
        let folder = self.explorer.folder().is_some();
        let view_place = self.view_place();
        let place = view_place.as_ref();
        let any = place.is_some();
        let entry = self.view_entry().map(|i| &self.settings.views[i]);
        let inherited = self.view_from();
        let scope = entry.filter(|_| inherited.is_none()).map(|s| s.scope);
        let default = scope.is_none() && inherited.is_none();
        let mut e = Vec::new();
        // A parent's covering this folder: said so, nothing of this folder's own ticked.
        if let Some(name) = &inherited {
            e.push(plain(Action::Crumb(usize::MAX), format!("Using the view set for \u{201C}{name}\u{201D}"), false));
            e.push(Entry::Separator);
        }
        e.push(ticked(Action::SavedView(Some(Scope::Folder)), "Only this folder", scope == Some(Scope::Folder), any));
        e.push(ticked(Action::SavedView(Some(Scope::Tree)), "This folder and its subfolders", scope == Some(Scope::Tree), folder));
        // It also clears every saved view, so it's worth it while any exist even if this one matches.
        let shown = place.map_or_else(|| self.explorer.look.clone(), |p| self.look_to_keep(p));
        let can = place.map_or(true, |p| shown != self.default_view_for(p)) || self.settings.views.iter().any(|s| s.scope != Scope::Off);
        e.push(ticked(Action::SetDefaultView, "All folders\u{2026}", default, can));
        e.push(Entry::Separator);
        e.push(plain(Action::SavedView(None), "Reset to default".into(), any && !default));
        e
    }

    /// The parent folder whose "and its subfolders" view this folder is shown in, by name.
    fn view_from(&self) -> Option<String> {
        let key = crate::explorer::view_key(self.view_place().as_ref()?);
        let s = &self.settings.views[self.view_entry()?];
        (crate::explorer::norm(&s.path) != crate::explorer::norm(&key)).then(|| crate::explorer::Place::Folder(s.path.clone()).name())
    }

    /// The place showing has a view of its own (or a parent's) that looks different from the default: View's dot.
    pub(super) fn own_view(&self) -> bool {
        let Some(place) = self.view_place() else { return false };
        self.view_entry().is_some_and(|i| !self.settings.views[i].view.looks_like(&self.default_view_for(&place)))
    }

    /// View's tooltip: the view, and why this folder's isn't like the rest.
    pub(super) fn view_tooltip(&self) -> String {
        let view = format!("View: {}", self.explorer.look.layout.label().0);
        match self.view_from() {
            _ if !self.own_view() => view,
            Some(name) => format!("{view}\nThis folder uses the view set for \u{201C}{name}\u{201D}"),
            None => format!("{view}\nThis folder has its own view"),
        }
    }

    /// The View button's menu: List or Columns, for this tab (no longer kept per folder).
    pub(super) fn explorer_layout_menu(&mut self, anchor: D2D_RECT_F) {
        if matches!(self.menu, Some((MenuKind::Layout, _))) {
            self.close_menu();
            return;
        }
        let e = self.view_menu_entries();
        self.show_menu_below(MenuKind::Layout, e, anchor);
    }

    /// The View button's: how files are laid out, what's shown, and which folders it goes for.
    pub(super) fn view_menu_entries(&self) -> Vec<Entry<Action>> {
        let mut e = self.layout_entries();
        e.push(Entry::Separator);
        e.push(Entry::Sub(Some(0xF801), "Apply this view to".into(), self.apply_view_entries()));
        e
    }

    /// The arrow beside the Inspector's button: which side of the list it's on.
    pub(super) fn inspector_side_menu(&mut self, anchor: D2D_RECT_F) {
        if matches!(self.menu, Some((MenuKind::InspectorSide, _))) {
            self.close_menu();
            return;
        }
        let e = self.inspector_side_entries();
        self.show_menu_below(MenuKind::InspectorSide, e, anchor);
    }

    /// Its entries (the command palette lists them too).
    pub(super) fn inspector_side_entries(&self) -> Vec<Entry<Action>> {
        let now = self.settings.inspector_side;
        let mut e = vec![Entry::Heading("Inspector position".into())];
        e.extend(crate::settings::InspectorSide::ALL.into_iter().map(|s| {
            let (label, glyph) = s.label();
            Entry::Item(MenuItem { icon: None, tint: None, action: Action::InspectorSide(s), glyph: Some(glyph), label: label.into(), accel: None, check: Some(s == now), enabled: true, current: false })
        }));
        e
    }

    /// The View button's menu's entries (the command palette lists them too).
    pub(super) fn layout_entries(&self) -> Vec<Entry<Action>> {
        let l = self.explorer.look.layout;
        let ticked = |action, glyph, label: &str, on: bool| {
            Entry::Item(MenuItem { icon: None, tint: None, action, glyph: Some(glyph), label: label.into(), accel: None, check: Some(on), enabled: true, current: false })
        };
        // In the order Ctrl+wheel steps through them: wheel up goes up the list, to the biggest. Then
        // columns, which it leaves out.
        let mut e = vec![Entry::Heading("View".into())];
        for z in explorer::ZOOM.iter().rev() {
            let v = match *z {
                explorer::Zoom::View(v) => v,
                explorer::Zoom::Details(_) => Layout::List,
            };
            let (label, glyph) = v.label();
            e.push(ticked(Action::Layout(v), glyph, label, l == v));
        }
        e.push(Entry::Separator);
        let (label, glyph) = Layout::Columns.label();
        e.push(ticked(Action::Layout(Layout::Columns), glyph, label, l == Layout::Columns));
        e.push(Entry::Separator);
        e.push(Entry::Heading("Show".into()));
        let v = &self.explorer.look;
        // Column view lists each folder alone.
        if let Entry::Item(mut i) = ticked(Action::ToggleSubfolders, 0xE8B7, "Files in subfolders", v.subfolders) {
            i.enabled = self.explorer.folder().is_some() && v.layout != Layout::Columns;
            e.push(Entry::Item(i));
        }
        // Every folder's, not the view's (as Explorer's): AppData, .git and the like.
        e.push(ticked(Action::ToggleHidden, 0xE890, "Hidden files", self.settings.explorer_hidden));
        // Every folder's: the Size column adds up what's in each folder.
        e.push(ticked(Action::ToggleFolderSizes, 0xEDA2, "Folder sizes", self.settings.explorer_folder_sizes));
        // The floating counts bar at the list's bottom right: the view's.
        e.push(ticked(Action::ToggleStatusBar, 0xF807, "Status bar", v.status_bar));
        e
    }

    /// Ctrl+Alt+arrow: the front tab split off to `side`, as its menu's Split items.
    pub(super) fn split_front_tab(&mut self, side: super::panes::Side) {
        let i = self.explorer.active_tab;
        let me = self.explorer.pane_key();
        self.split_with(me, i, side);
    }

    /// A tab's menu (right-click), as VEIL Transient's: a new tab, close it, close the others; for a folder's tab also
    /// Bookmark, the favourite star and the colour labels, for that folder.
    pub(super) fn tab_menu(&mut self, i: usize, x: f32, y: f32) {
        let e = self.tab_entries(i);
        self.show_menu(MenuKind::Tab(i), e, x, y);
    }

    /// A tab's menu's entries (the command palette lists the front tab's too).
    pub(super) fn tab_entries(&self, i: usize) -> Vec<Entry<Action>> {
        let n = self.explorer.tabs.len();
        let mut e = vec![
            item(Action::NewTab, 0xE710, "New tab", accel(Cmd::NewTab), true),
            item(Action::CloseTab, 0xE711, "Close tab", accel(Cmd::CloseTab), n > 1 || self.dual_on() || !self.view_only),
            item(Action::CloseOtherTabs, 0xE711, "Close other tabs", None, n > 1),
            item(Action::ReopenClosedTab, 0xE7A7, "Reopen closed tab", accel(Cmd::ReopenTab), !self.explorer.closed_tabs.is_empty()),
            item(Action::MoveTabToWindow, 0xE78B, "Move to new window", None, n > 1),
            Entry::Separator,
        ];
        // Several panes (app/panes.rs): split this one (up to four), or send the tab to the next.
        let panes = self.dual.as_ref().map_or(1, |d| d.order().len());
        if panes < super::panes::MAX_PANES && (n > 1 || panes == 1) {
            use super::panes::Side;
            // Hotkeys: Ctrl+Alt and the arrow towards the new pane.
            e.push(item(Action::SplitTab(Side::Right), 0xF805, "Split right", accel(Cmd::SplitRight), true));
            e.push(item(Action::SplitTab(Side::Left), 0xF805, "Split left", accel(Cmd::SplitLeft), true));
            e.push(item(Action::SplitTab(Side::Bottom), 0xF806, "Split down", accel(Cmd::SplitDown), true));
            e.push(item(Action::SplitTab(Side::Top), 0xF806, "Split up", accel(Cmd::SplitUp), true));
        }
        if self.dual_on() {
            e.push(item(Action::TabToOtherPane, 0xE8AB, "Move to next pane", None, true));
        }
        if self.tab_place(i) == Some(Place::RecycleBin) {
            let marked = self.settings.is_bookmarked(Path::new(explorer::BIN_TARGET));
            e.push(Entry::Separator);
            e.push(item(Action::Bookmark, if marked { 0xE840 } else { 0xE718 }, if marked { "Remove bookmark" } else { "Add bookmark" }, None, true));
        }
        if let Some(Place::Folder(f)) = self.tab_place(i) {
            let marked = self.settings.is_bookmarked(&f);
            e.push(Entry::Separator);
            e.push(item(Action::Bookmark, if marked { 0xE840 } else { 0xE718 }, if marked { "Remove bookmark" } else { "Add bookmark" }, None, true));
            e.extend(self.folder_tag_entries(&f));
        }
        e
    }

    /// A column header's menu (right-click), as VEIL Transient's: move it, size it, close it, then every column
    /// by group, ticked while it shows.
    pub(super) fn column_menu(&mut self, idx: usize, x: f32, y: f32) {
        let Some(&(col, _)) = self.explorer.look.columns.get(idx) else { return };
        self.show_menu(MenuKind::Columns(col), self.column_entries(col), x, y);
    }

    /// The header menu's rows: the column's own actions, then a submenu per category (VEIL Transient's), ticked
    /// while any of its columns shows. The column's own are greyed once it's unticked in here.
    pub(super) fn column_entries(&self, c: ColKind) -> Vec<Entry<Action>> {
        self.column_rows(c, &self.explorer.look.columns, &ColKind::GROUPS)
    }

    /// Those rows, for a list with `cols` that can have the ones in `groups` (an archive's has fewer).
    pub(super) fn column_rows(&self, c: ColKind, cols: &[(ColKind, f32)], groups: &[(&'static str, &'static [ColKind])]) -> Vec<Entry<Action>> {
        let at = cols.iter().position(|(k, _)| *k == c);
        let mut e = vec![
            item(Action::ColShift(false), 0xE76B, "Shift column left", None, at.is_some_and(|i| i > 0)),
            item(Action::ColShift(true), 0xE76C, "Shift column right", None, at.is_some_and(|i| i + 1 < cols.len())),
            item(Action::ColFit, 0xF808, "Size column to fit", Some("Double-click edge"), at.is_some() && c != ColKind::Name),
            item(Action::ColClose, 0xE711, "Close column", Some("Middle-click"), at.is_some() && c != ColKind::Name),
            Entry::Separator,
            item(Action::ColFitAll, 0xF808, "Size all columns to fit", None, true),
            item(Action::ColRestore, 0xE7A7, "Restore default columns", None, true),
        ];
        e.push(Entry::Separator);
        for &(name, kinds) in groups {
            let mut sub = Vec::new();
            let mut any = false;
            for &k in kinds {
                let shown = cols.iter().any(|(s, _)| *s == k);
                any |= shown;
                sub.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::ColToggle(k), glyph: None, label: k.label().into(), accel: None, check: Some(shown), enabled: k != ColKind::Name, current: false }));
            }
            let e_sub = &mut sub;
            // The icons at the end of names, greyed while the Status column has them.
            if kinds.contains(&ColKind::Status) && crate::syncstatus::any() {
                let col = cols.iter().any(|(s, _)| *s == ColKind::Status);
                e_sub.push(Entry::Separator);
                e_sub.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::CloudIcons, glyph: None, label: "Cloud status icons".into(), accel: None, check: Some(self.settings.cloud_icons && !col), enabled: !col, current: false }));
            }
            // VEIL Transient's Date and Time options, under its columns: how the dates read.
            if kinds.contains(&ColKind::Modified) {
                e_sub.push(Entry::Separator);
                let s = &self.settings;
                for (i, label, on) in [(0u8, "Show the date", s.date_show_date), (1, "Show the time", s.date_show_time), (2, "Two-digit year", s.date_two_digit_year), (3, "Leading zeros in the date", s.date_pad), (4, "Align times", s.date_align), (5, "24-hour time", s.date_24h)] {
                    // The date can't go while the time is off (something has to show), nor the year without the date.
                    let enabled = match i {
                        0 => s.date_show_time,
                        2 => s.date_show_date,
                        4 | 5 => s.date_show_time,
                        _ => s.date_show_date,
                    };
                    e_sub.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::DateOption(i), glyph: None, label: label.into(), accel: None, check: Some(on), enabled, current: false }));
                }
            }
            e.push(Entry::Sub(any.then_some(0xE73E), name.into(), sub));
        }
        e
    }

    /// Bookmarks the folder showing (or takes it off).
    pub(super) fn explorer_toggle_bookmark(&mut self, folder: Option<PathBuf>) {
        let Some(f) = folder.or_else(|| self.bookmarkable()) else { return };
        let on = self.settings.toggle_bookmark(&f);
        settings::save(&self.settings);
        self.show_tab_toast(if on { "Bookmarked" } else { "Bookmark removed" }, false);
    }

    /// What the place showing is bookmarked as: its folder, or the Recycle Bin's `BIN_TARGET`.
    fn bookmarkable(&self) -> Option<PathBuf> {
        self.explorer.folder().or_else(|| self.explorer.place.as_ref().filter(|p| **p == Place::RecycleBin).and_then(explorer::bookmark_key))
    }

    /// Windows' own Properties window for a file or folder.
    fn properties(&self, path: &Path) {
        use windows::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
        unsafe {
            let _ = SHObjectProperties(Some(self.hwnd), SHOP_FILEPATH, &HSTRING::from(path.as_os_str()), PCWSTR::null());
        }
    }

    /// A pick in one of the explorer's menus.
    pub(super) fn run_explorer_action(&mut self, a: Action, kind: MenuKind) {
        let paths: Vec<PathBuf> = match &kind {
            MenuKind::Rows(p) => p.clone(),
            MenuKind::Side(Place::Folder(f)) => vec![f.clone()],
            MenuKind::Tab(i) => match self.tab_place(*i) {
                Some(Place::Folder(f)) => vec![f],
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let first = paths.first().cloned();
        // A column's place now, whatever was ticked or moved since its menu opened.
        let col = match &kind {
            MenuKind::Columns(c) => self.explorer.look.columns.iter().position(|(k, _)| k == c),
            _ => None,
        };
        match (a, kind) {
            (Action::OpenLocation, MenuKind::Rows(_)) => {
                if let Some(p) = first {
                    self.reveal_from_shell(p, false);
                }
            }
            (Action::Restore, MenuKind::Rows(_)) => self.bin_restore(paths),
            (Action::DeleteForever, MenuKind::Rows(_)) => self.ask_delete_forever(paths),
            (Action::RestoreAll, _) => {
                let all: Vec<PathBuf> = self.explorer.rows.iter().map(|r| r.path.clone()).collect();
                self.bin_restore(all);
            }
            (Action::EmptyBin, _) => self.ask_empty_bin(),
            (Action::OpenInNewTab, MenuKind::Side(Place::RecycleBin)) => self.new_tab(Some(Place::RecycleBin)),
            (Action::HistoryJump(i), _) => self.explorer_history_jump(i),
            (Action::Group(g), _) => self.set_explorer_group(g),
            (a @ (Action::ListSort(_) | Action::ListSortDesc(_) | Action::GroupBy(_) | Action::GroupByDesc(_)), _) => self.list_sort_action(a),
            (Action::OpenItem, MenuKind::Side(p)) => self.explorer_crumb(p),
            (Action::OpenItem, MenuKind::Rows(_)) => {
                if let Some(vi) = first.as_deref().and_then(|p| self.explorer.index_of(p)) {
                    self.explorer_double_click(vi);
                }
            }
            (Action::OpenInViewer, _) => {
                if let Some(f) = first {
                    // The viewer is a Looker View window's: from an explorer window, one opens on the folder.
                    if self.view_only {
                        self.open_folder(f);
                    } else {
                        self.open_folder_in_viewer_window(f);
                    }
                }
            }
            (Action::Edit, MenuKind::Rows(_)) => {
                if let Some(p) = first {
                    self.edit_file(p, false);
                }
            }
            (Action::RipDvd, _) => {
                if let Some(p) = first.or_else(|| self.explorer.folder()) {
                    self.open_dvd(p);
                }
            }
            (Action::ArchiveExtractHere, MenuKind::Rows(_)) => self.extract_archives(paths, false),
            (Action::PasteEdits(copy), MenuKind::Rows(_)) => self.paste_edits(paths, copy),
            (Action::ArchiveExtractTo, MenuKind::Rows(_)) => self.extract_archives(paths, true),
            (Action::Compress(kind), MenuKind::Rows(_)) => self.compress(paths, kind, None),
            (Action::CompressLocked, MenuKind::Rows(_)) => self.ask_new_password(NewLock::Compress(paths)),
            (Action::Convert(t), MenuKind::Rows(_)) => self.convert_files(paths, t),
            // A row's menu's own files, whatever is selected by now.
            (Action::Cut, MenuKind::Rows(_)) => self.clip_paths(paths, true),
            (Action::CopyFiles, MenuKind::Rows(_)) => self.clip_paths(paths, false),
            (Action::Cut, _) => self.explorer_clip(true),
            (Action::CopyFiles, _) => self.explorer_clip(false),
            (Action::Paste, _) => self.explorer_paste(None),
            (Action::PasteInto, _) => self.explorer_paste(first),
            (Action::Rename, MenuKind::Rows(_)) if paths.len() > 1 => self.open_batch_rename(paths),
            (Action::Rename, _) => {
                if let Some(p) = first {
                    self.explorer_begin_rename(p);
                }
            }
            (Action::Delete, MenuKind::Rows(_)) => self.delete_paths(paths),
            (Action::Delete, _) => self.explorer_delete(),
            (Action::Favourite, MenuKind::Tab(_) | MenuKind::Side(_)) => self.favourite_paths(paths),
            (Action::Colour(c), MenuKind::Tab(_) | MenuKind::Side(_)) => self.colour_paths(paths, c),
            (Action::Favourite, MenuKind::Rows(_)) if self.explorer.targets() != paths => self.favourite_paths(paths),
            (Action::Colour(c), MenuKind::Rows(_)) if self.explorer.targets() != paths => self.colour_paths(paths, c),
            (Action::Favourite, _) => self.explorer_favourite(),
            (Action::Colour(c), _) => self.explorer_colour(c),
            (Action::Bookmark, MenuKind::Side(p)) => self.explorer_toggle_bookmark(explorer::bookmark_key(&p)),
            (Action::Bookmark, MenuKind::Tab(i)) => self.explorer_toggle_bookmark(self.tab_place(i).as_ref().and_then(explorer::bookmark_key)),
            (Action::Bookmark, _) => self.explorer_toggle_bookmark(first),
            (Action::CopyPath, _) => {
                if let Some(p) = first {
                    self.copy_path_of(&p);
                }
            }
            (Action::Reveal, _) => {
                if let Some(p) = first {
                    self.reveal_path(&p);
                }
            }
            (Action::OpenWith(i), MenuKind::Rows(_)) => self.open_with(i as usize, &paths),
            (Action::FileTypes, MenuKind::Rows(_)) => {
                if let Some(p) = first {
                    self.open_file_types(&p);
                }
            }
            (Action::ChooseApp, MenuKind::Rows(_)) => {
                if let Some(p) = first {
                    self.choose_app(&p);
                }
            }
            (Action::Share, MenuKind::Rows(_)) => self.share(paths),
            (Action::Shell(i), _) => self.shell_pick(i),
            (Action::Print, MenuKind::Rows(_)) => self.print(paths),
            (Action::Properties, _) => {
                if let Some(p) = first {
                    self.properties(&p);
                }
            }
            (Action::NewFolder, _) => self.explorer_new_folder(),
            (Action::NewTextFile, _) => self.explorer_new_text_file(),
            (Action::NewArchive, _) => {
                if let Some(dir) = self.write_dest() {
                    self.new_archive(Some(dir));
                }
            }
            (Action::SelectAll, _) => self.explorer_select_all(),
            (Action::Refresh, _) => self.explorer_refresh_all(),
            (Action::ColShift(_) | Action::ColFit | Action::ColClose, MenuKind::Columns(_)) => {
                if let Some(i) = col {
                    match a {
                        Action::ColShift(right) => self.col_shift(i, right),
                        Action::ColFit => self.col_fit(i),
                        _ => self.col_close(i),
                    }
                }
            }
            (Action::ColFitAll, _) => self.col_fit_all(),
            (Action::Layout(l), _) => self.change_layout(l),
            (Action::ColumnFit, MenuKind::ColumnEdge(i)) => self.column_fit(i),
            (Action::ColumnFitAll, _) => self.column_fit_all(),
            (Action::ColumnAllThis, MenuKind::ColumnEdge(i)) => self.column_all_this(i),
            (Action::ColumnReset, MenuKind::ColumnEdge(i)) => self.column_reset(i),
            (Action::ColumnResetAll, _) => self.column_reset_all(),
            (Action::ColRestore, _) => self.col_restore(),
            (Action::ColToggle(k), _) => self.col_toggle(k),
            (Action::CloudIcons, _) => {
                self.settings.cloud_icons = !self.settings.cloud_icons;
                settings::save(&self.settings);
                self.invalidate();
            }
            (Action::Undo, _) => self.explorer_undo(),
            (Action::Redo, _) => self.explorer_redo(),
            (Action::ToggleSubfolders, _) => self.toggle_subfolders(),
            (Action::ToggleHidden, _) => self.toggle_hidden(),
            (Action::ToggleFolderSizes, _) => self.toggle_folder_sizes(),
            (Action::ToggleSection(sec), _) => self.toggle_section(sec),
            (Action::FilterTerm(field, i), _) => self.filter_term(field, i),
            (Action::ClearFilterTerms, _) => self.clear_filter_terms(),
            (Action::FilterTypesMore, _) => self.filter_types_shown += super::explorer::TYPES_MORE,
            (Action::ClearFilterAll, _) => {
                self.explorer.filter.edit.clear();
                self.explorer_filter_changed();
            }
            (Action::ResetSectionOrder(sec), _) => self.reset_section_order(sec),
            (Action::ClearHistory, _) => self.ask_clear_history(),
            (Action::HistoryLength(n), _) => self.set_history_length(n as usize),
            (Action::HideSideRow(sec), MenuKind::Side(p)) if self.side_row_added(sec, &p) => self.remove_side_row(sec, &p),
            (Action::HideSideRow(sec), MenuKind::Side(p)) => self.hide_side_row(sec, &p),
            (Action::ShowSideRow(i), _) => self.show_side_row(i),
            (Action::ImportQuickAccess, _) => self.import_quick_access(),
            (Action::ToggleDriveSpace, _) => {
                // The bars fold away (or open out) with their rows' extra room (`draw_sidebar`'s `drive_space`).
                self.settings.sidebar_drive_space = !self.settings.sidebar_drive_space;
                settings::save(&self.settings);
                self.invalidate();
            }
            (Action::ToggleStatusBar, _) => {
                // Kept for the place showing, as every view change (Apply this view to all folders makes it every folder's).
                self.explorer.look.status_bar = !self.explorer.look.status_bar;
                self.store_view();
                self.invalidate();
            }
            (Action::DateOption(i), _) => {
                let s = &mut self.settings;
                match i {
                    0 => s.date_show_date = !s.date_show_date,
                    1 => s.date_show_time = !s.date_show_time,
                    2 => s.date_two_digit_year = !s.date_two_digit_year,
                    3 => s.date_pad = !s.date_pad,
                    4 => s.date_align = !s.date_align,
                    _ => s.date_24h = !s.date_24h,
                }
                super::set_date_columns(s);
                settings::save(&self.settings);
                self.col_fit_dates();
                self.invalidate();
            }
            (Action::NewTab, MenuKind::Tab(i)) => {
                let p = self.tab_place(i);
                self.new_tab(p);
            }
            (Action::NewTab, _) => {
                let p = self.explorer.place.clone();
                self.new_tab(p);
            }
            (Action::CloseTab, MenuKind::Tab(i)) => self.close_tab(i),
            (Action::CloseOtherTabs, MenuKind::Tab(i)) => self.close_other_tabs(i),
            (Action::ReopenClosedTab, _) => self.reopen_closed_tabs(),
            (Action::OpenInNewTab, _) => {
                if let Some(f) = first.filter(|f| f.is_dir()) {
                    self.new_tab(Some(Place::Folder(f)));
                }
            }
            (Action::OpenInNewWindow, MenuKind::Side(p)) => self.new_window(Some(p)),
            (Action::OpenInNewWindow, _) => {
                if let Some(f) = first.filter(|f| f.is_dir()) {
                    self.new_window(Some(Place::Folder(f)));
                }
            }
            (Action::MoveTabToWindow, MenuKind::Tab(i)) => self.move_tab_to_window(i),
            (Action::SplitTab(side), MenuKind::Tab(i)) => {
                self.switch_tab(i);
                let me = self.explorer.pane_key();
                self.split_with(me, i, side);
            }
            (Action::TabToOtherPane, MenuKind::Tab(i)) => self.move_to_other(i),
            (Action::SavedView(s), _) => self.set_saved_view(s),
            (Action::SetDefaultView, _) => self.confirm_default_view(),
            _ => {}
        }
    }
}
