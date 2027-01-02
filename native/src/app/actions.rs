//! The file actions behind the toolbar, context menu and keys (MainViewModel's M7 commands): the rotation
//! preview and its save, copy image, set as wallpaper, delete with a confirm dialog, plus the OSD toast
//! that reports them. Disk work runs in `fileops` and comes back as `WM_FILE_OP`.

use super::*;
use crate::fileops::{self, Done};
use crate::textedit::{Move, TextEdit};
use crate::ui::{Dialog, DialogButton, Entry, Focus, MenuItem, TextField, Toast};
use super::menus::{Action, item};
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, HIMC, IACE_DEFAULT, ImmAssociateContextEx, ImmGetContext,
    ImmReleaseContext, ImmSetCompositionWindow,
};
use crate::viewer::Removed;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Choice {
    Confirm,
    Cancel,
    /// The text editor's "Don't save".
    Discard,
}

impl DialogKind {
    /// A press outside the card closes it, as its Cancel (2026-11-24: every
    /// delete's).
    pub(super) fn light_dismiss(&self) -> bool {
        matches!(self, DialogKind::Delete(_) | DialogKind::DeleteMany(_) | DialogKind::DeleteForever(_) | DialogKind::EmptyBin | DialogKind::ClearHistory | DialogKind::ClearRecents | DialogKind::IndexOff | DialogKind::ArchiveReplace { .. })
    }
}

pub(super) enum DialogKind {
    Delete(PathBuf),
    /// The explorer's Delete on a selection.
    DeleteMany(Vec<PathBuf>),
    /// Recycle Bin items deleted for good, and the whole bin emptied (`shellplace.rs`).
    DeleteForever(Vec<PathBuf>),
    EmptyBin,
    /// The whole history (Settings, the sidebar's History heading), and Home's recent files alone.
    ClearHistory,
    ClearRecents,
    /// Settings' Search index turned off (it deletes the index).
    IndexOff,
    Rename(PathBuf),
    /// A locked archive's password (unlock.rs). Discard: go on without what's locked.
    Password(Box<super::unlock::Locked>),
    /// A password for a new archive, typed twice: the first once there is one (unlock.rs).
    NewPassword(super::unlock::NewLock, Option<String>),
    /// Files for an archive's folder, some of them there already (archive/change.rs).
    ArchiveReplace { archive: PathBuf, paths: Vec<PathBuf>, dir: String },
    Reset,
    /// The keys this command is to have, some of them another's; every keybind back to its default (keybinds.rs).
    KeyTaken(Cmd, keys::Keys),
    KeysReset,
    TypesReset,
    /// View > Apply this view to > All folders (it replaces every saved view).
    DefaultView,
    /// Rip DVD's dialog, and a message with only OK.
    Rip(Box<super::rip::RipSetup>),
    /// A copy-protected disc in a drive and no libdvdcss added: Choose file… (Confirm) adds one, then reads it again.
    DvdNeedsCss(PathBuf),
    Notice,
    /// Closing a text document with unsaved edits: Save, Don't save, Cancel (its id).
    TextClose(u64),
    /// Closing the window with the info card's edits unsaved: Save, Don't save, Cancel.
    InfoClose,
    /// Closing the window during a photo edit: Save (or Save a copy), Don't save, Cancel.
    EditClose,
    /// The info card's Discard all.
    InfoDiscard,
    /// A preset page's Rename and Delete, for the preset of this name (`presets.rs`; another window can change the list
    /// meanwhile, and with it every place in it).
    RenamePreset(super::presets::PresetList, String),
    DeletePreset(super::presets::PresetList, String),
    /// Unsaved changes to a preset: Save, Discard or Cancel, then what was asked.
    PresetUnsaved(super::presets::PresetList, super::presets::Pending),
}

pub(super) use crate::format::is_photo as photo_format;

thread_local! {
    /// The apps in the Open with menu last put together (`Action::OpenWith`'s number is one's place in it).
    static OPEN_WITH: std::cell::RefCell<Arc<Vec<crate::shellverbs::App>>> = std::cell::RefCell::default();
}

impl App {
    // --- Toast --------------------------------------------------------------------------------------

    pub(super) fn show_toast(&mut self, text: impl Into<String>, quick: bool) {
        let text = text.into();
        self.a11y_say(&text);
        self.toast = Some(Toast::new(text, quick, self.toast.as_ref()));
        self.invalidate();
    }

    /// One about the tab showing (a refresh, a sort, its files copied...): at the bottom middle of its files, in the pane
    /// it's in (`tab_toast_at`).
    pub(super) fn show_tab_toast(&mut self, text: impl Into<String>, quick: bool) {
        self.show_toast(text, quick);
        let key = self.explorer.pane_key();
        if let Some(t) = &mut self.toast {
            t.pane = Some(key);
        }
    }

    /// `show_tab_toast` about something just put on the undo list: with a button that undoes it.
    pub(super) fn show_undo_toast(&mut self, text: impl Into<String>) {
        self.show_tab_toast(text, false);
        let at = self.explorer.undo_at;
        if let Some(t) = &mut self.toast {
            t.with_undo(at);
        }
    }

    /// A video readout (volume, speed, frame step, loop): held as long as a normal toast (`TOAST_HOLD_MS`), at the
    /// top middle of the preview.
    pub(super) fn show_video_toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.a11y_say(&text);
        self.toast = Some(Toast::new(text, true, self.toast.as_ref()).video(crate::ui::TOAST_HOLD_MS));
        self.invalidate();
    }

    // --- Rotation preview ---------------------------------------------------------------------------

    pub(super) fn can_rotate(&self) -> bool {
        self.rotating.is_none()
            && self.placeholder.is_none()
            && !self.current_path().is_some_and(|p| crate::explorer::is_recycled(p) || crate::tempfiles::is_opened(p))
            && self.viewer.current_entry().is_some_and(|e| {
                use format::Format as F;
                e.pages == 0 && !matches!(e.format, F::Model | F::Video | F::Audio | F::Text | F::Archive | F::Mtl | F::Pdf)
            })
    }

    /// Turns the image on screen 90° as a preview only: the file is untouched until it is saved, so the
    /// folder doesn't re-sort under the user. Re-fits to the turned bounds.
    pub(super) fn rotate_preview(&mut self, clockwise: bool) {
        if !self.can_rotate() {
            return;
        }
        self.drop_given_turn();
        let Some((nw, nh)) = self.viewer.current_entry().map(|e| (e.native_w, e.native_h)) else { return };
        self.turns = (self.turns + if clockwise { 1 } else { 3 }) & 3;
        self.reset_view(nw, nh);
        self.schedule_upgrade();
        self.invalidate();
    }

    /// The turn went with its tab: this preview, turned until it was closed, has the photo as it is in the file.
    pub(super) fn drop_given_turn(&mut self) {
        if std::mem::take(&mut self.turn_gone) {
            self.turn_to(0);
        }
    }

    /// The current photo as turned in the preview its tab came from: at once, or with its first frame.
    pub(super) fn turn_to(&mut self, turns: u8) {
        self.turn_next = 0;
        match self.viewer.current_entry().map(|e| (e.native_w, e.native_h)) {
            Some((nw, nh)) if self.turns != turns => {
                self.turns = turns;
                self.reset_view(nw, nh);
                self.schedule_upgrade();
                self.invalidate();
            }
            Some(_) => {}
            None => self.turn_next = turns,
        }
    }

    /// Bakes the preview into the file. The turned preview stays up until the re-decode of the saved file
    /// lands, so nothing flips back in between.
    pub(super) fn save_rotation(&mut self) {
        if self.turns == 0 || self.turn_gone || self.rotating.is_some() {
            return;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else { return };
        let degrees = self.turns as i32 * 90;
        self.rotating = Some(path.clone());
        self.invalidate();
        fileops::spawn(self.hwnd, false, move || {
            let r = fileops::rotate(&path, degrees);
            if let Err(e) = &r {
                crate::trace::mark(format!("rotate failed: {e}"));
            }
            Done::Rotated { path, ok: r.is_ok() }
        });
    }

    /// This preview's part of `on_rotated`.
    fn rotated(&mut self, path: &Path, ok: bool) {
        let mine = self.rotating.as_deref() == Some(path);
        if mine {
            self.rotating = None;
        }
        if !ok {
            return;
        }
        // Renamed while it was being saved: still the photo up, turned (moving on to another drops the turn).
        let path = if mine && self.turns != 0 { self.current_path().unwrap_or(path).to_path_buf() } else { path.to_path_buf() };
        let stamp = self.viewer.listing.as_mut().and_then(|l| l.refresh(&path)).unwrap_or_else(|| crate::engine::stamp(&path));
        self.viewer.forget(&path);
        if self.current_path() == Some(path.as_path()) {
            // (Another preview of it, turned too, starts from the saved file.)
            self.rotation_saved = true;
            let out = self.viewer.show(path, stamp, self.gfx.as_ref());
            self.apply(out);
            self.current_changed();
        }
    }

    /// A rotation was saved, or couldn't be: every preview showing the file takes it, wherever the keys are by now.
    fn on_rotated(&mut self, path: PathBuf, ok: bool) {
        self.rotated(&path, ok);
        self.for_bands(|a| a.rotated(&path, ok));
        if !ok {
            self.show_toast("Couldn't save rotation", false);
            return;
        }
        self.show_toast("Rotation saved", false);
    }

    // --- Clipboard and wallpaper --------------------------------------------------------------------

    /// The file and its full-size pixels (decoded off the UI thread), so it pastes into Explorer and into
    /// image editors alike.
    pub(super) fn copy_image(&mut self) {
        let Some(path) = self.current_path().map(Path::to_path_buf) else { return };
        // A video: the picture on screen, full size, decoded again from the file at that time;
        // its first picture if that fails.
        if let Some((video, at)) = self.video_copy_spot() {
            fileops::spawn_reading(self.hwnd, false, move || {
                let image = crate::imaging::video::Decoder::picture_at(&path, video, at)
                    .map_err(|e| crate::trace::mark(format!("video frame copy failed: {e}")))
                    .ok()
                    .map(|(width, height, rgba)| fileops::Image { width, height, pixels: fileops::premultiplied_bgra(rgba) })
                    .or_else(|| fileops::full_image(&path, 0));
                Done::Copied { path, image }
            });
            return;
        }
        let page = self.pdf_page_of_current();
        fileops::spawn_reading(self.hwnd, false, move || {
            let image = fileops::full_image(&path, page);
            Done::Copied { path, image }
        });
    }

    pub(super) fn copy_path(&mut self) {
        if let Some(path) = self.target_path() {
            self.copy_path_of(&path);
        }
    }

    pub(super) fn copy_path_of(&mut self, path: &Path) {
        if clipboard::set_text(self.hwnd, &path.to_string_lossy()) {
            self.show_tab_toast("Copied path", false);
        }
    }

    pub(super) fn set_wallpaper(&mut self) {
        let Some(path) = self.current_path().map(Path::to_path_buf) else { return };
        let page = self.pdf_page_of_current();
        fileops::spawn(self.hwnd, false, move || Done::Wallpaper { ok: fileops::set_wallpaper(&path, page) });
    }

    // --- Open with, Share, Print (shellverbs.rs) ----------------------------------------------------

    /// Open with's submenu for these files: the apps Windows recommends for their type, each with its icon, then
    /// Windows' own picker.
    pub(super) fn open_with_entry(&self, paths: &[PathBuf]) -> Option<Entry<Action>> {
        let first = paths.first()?;
        let apps = crate::shellverbs::apps_for(first);
        OPEN_WITH.with(|o| *o.borrow_mut() = apps.clone());
        let mut rows: Vec<Entry<Action>> = apps
            .iter()
            .take(u8::MAX as usize)
            .enumerate()
            .map(|(i, a)| {
                Entry::Item(MenuItem { icon: a.icon.clone(), tint: None, action: Action::OpenWith(i as u8), glyph: Some(0xE737), label: a.name.clone(), accel: None, check: None, enabled: true, current: false })
            })
            .collect();
        if !rows.is_empty() {
            rows.push(Entry::Separator);
        }
        rows.push(item(Action::ChooseApp, 0xE712, "Choose another app\u{2026}", None, paths.len() == 1));
        if paths.len() == 1 {
            rows.extend(Self::file_types_item(first));
        }
        Some(Entry::Sub(Some(0xE7AC), "Open with".into(), rows))
    }

    pub(super) fn open_with(&mut self, index: usize, paths: &[PathBuf]) {
        // The app the menu showed there: Windows' list may have been read again since.
        let r = match OPEN_WITH.with(|o| o.borrow().get(index).cloned()) {
            Some(app) => crate::shellverbs::open_with(&app, paths),
            None => Err("That app isn't there any more".into()),
        };
        if let Err(e) = r {
            self.show_tab_toast(e, false);
        }
    }

    pub(super) fn choose_app(&mut self, path: &Path) {
        crate::shellverbs::choose_app(self.hwnd, path);
    }

    pub(super) fn share(&mut self, paths: Vec<PathBuf>) {
        if let Err(e) = crate::shellverbs::share(self.hwnd, paths) {
            self.show_tab_toast(e, false);
        }
    }

    /// Print: Windows' print dialog (print.rs) for photos and PDFs; the pages are decoded as it asks for them.
    pub(super) fn print(&mut self, paths: Vec<PathBuf>) {
        if let Err(e) = crate::print::print(self.hwnd, paths) {
            self.show_tab_toast(e, false);
        }
    }

    /// Ctrl+P and the viewer's Print: the photo, PDF or Word document showing (not a video, text or file Looker
    /// can't open).
    pub(super) fn print_current(&mut self) {
        if self.placeholder.is_some() || !self.viewer.current_entry().is_some_and(|e| matches!(e.format, crate::format::Format::Pdf | crate::format::Format::Docx | crate::format::Format::Slides) || photo_format(e.format)) {
            return;
        }
        if let Some(p) = self.current_path().map(Path::to_path_buf) {
            self.print(vec![p]);
        }
    }

    // --- Delete -------------------------------------------------------------------------------------

    /// Asks before recycling. Delete is the default button (2026-11-24; the Recycle Bin and undo bring it back);
    /// deleting for good keeps Cancel's.
    pub(super) fn confirm_delete(&mut self, from_keyboard: bool) {
        if let Some(path) = self.target_path() {
            self.confirm_delete_path(path, from_keyboard);
        }
    }

    /// Any file (the explorer card's menu reaches files outside the open folder).
    pub(super) fn confirm_delete_path(&mut self, path: PathBuf, from_keyboard: bool) {
        self.close_menu();
        self.hide_tooltip();
        // Already in the Recycle Bin: only for good, and that always asks.
        if crate::explorer::is_recycled(&path) {
            self.ask_delete_forever(vec![path]);
            return;
        }
        if crate::tempfiles::is_opened(&path) {
            self.show_toast("This file is in an archive, so it can't be deleted here", false);
            return;
        }
        // Settings > General's "Ask before moving files to the Recycle Bin" off: at once.
        if !self.settings.confirm_recycle {
            self.recycle_now(path);
            return;
        }
        let body = format!("Move \u{201C}{}\u{201D} to the Recycle Bin?", file_name(&path));
        let buttons = vec![DialogButton::serious("Delete", Choice::Confirm), DialogButton::new("Cancel", Choice::Cancel)];
        let folder = self.explorer.files_among(std::slice::from_ref(&path)).is_empty();
        let title = if folder { "Delete folder" } else if photo_format(crate::format::of_path(&path)) { "Delete photo" } else { "Delete file" };
        self.open_dialog_ui(DialogKind::Delete(path), Dialog::new(title.into(), body, buttons, 0, from_keyboard));
    }

    // --- Rename -------------------------------------------------------------------------------------

    /// The rename box opens with just the base name selected, so typing replaces it and keeps the extension.
    pub(super) fn begin_rename(&mut self, from_keyboard: bool) {
        if let Some(path) = self.target_path() {
            self.begin_rename_path(path, from_keyboard);
        }
    }

    pub(super) fn begin_rename_path(&mut self, path: PathBuf, from_keyboard: bool) {
        if crate::explorer::is_recycled(&path) {
            self.show_toast("Restore the file from the Recycle Bin to rename it", false);
            return;
        }
        if crate::tempfiles::is_opened(&path) {
            self.show_toast("This file is in an archive, so it can't be renamed here", false);
            return;
        }
        let name = file_name(&path);
        let mut edit = TextEdit::new(&name);
        let end = match name.rfind('.') {
            Some(dot) if dot > 0 => name[..dot].encode_utf16().count(),
            _ => edit.units().len(),
        };
        edit.select(0, end);
        let buttons = vec![DialogButton::new("Rename", Choice::Confirm), DialogButton::new("Cancel", Choice::Cancel)];
        let d = Dialog::new("Rename file".into(), String::new(), buttons, 0, from_keyboard).with_field(TextField::new(edit));
        self.open_dialog_ui(DialogKind::Rename(path), d);
    }

    pub(super) fn on_renamed(&mut self, from: PathBuf, to: Result<PathBuf, String>) {
        match to {
            Ok(to) if to != from => self.photo_renamed(&from, &to),
            Ok(_) => {}
            Err(e) => self.show_tab_toast(e, false),
        }
    }

    /// This preview goes on showing a file under its new name.
    pub(super) fn photo_renamed(&mut self, from: &Path, to: &Path) {
        self.info_moved(from, to);
        self.viewer.renamed(from, to);
        self.video_renamed(from, to); // plays on under its new name, not from the start
        // The covering file keeps covering under its new name.
        if let Some(p) = self.placeholder.as_mut().filter(|p| p.path == from) {
            p.path = to.to_path_buf();
            self.file_title(to);
        }
        if self.current_path() == Some(to) {
            self.current_changed();
        }
        self.invalidate();
    }

    // --- Dialog plumbing ----------------------------------------------------------------------------

    pub(super) fn open_dialog_ui(&mut self, kind: DialogKind, d: Dialog<Choice>) {
        self.close_menu();
        self.hide_tooltip();
        let field = d.field.is_some();
        // (Windows' own password boxes have no IME either: its window would show what's typed.)
        let ime = d.field.as_ref().is_some_and(|f| !f.hidden);
        self.dialog = Some((kind, d));
        self.pressed = None;
        self.set_ime(ime);
        if field {
            self.restart_caret();
        }
        self.invalidate();
    }

    /// The IME is only on while a text box has the keyboard, so typing shortcuts in the viewer with a
    /// Japanese or Chinese keyboard never opens a composition window.
    pub(super) fn set_ime(&self, on: bool) {
        unsafe {
            let _ = ImmAssociateContextEx(self.hwnd, HIMC::default(), if on { IACE_DEFAULT } else { 0 });
        }
    }

    /// What was over the window has gone (a dialog, the palette): the keys are the box's or the text's under it again, its
    /// caret and IME with them, or nobody's.
    pub(super) fn keys_back(&mut self) {
        let typing = self.dialog.is_some() || self.palette.is_some() || self.batch.is_some() || self.page_entry.is_some() || self.find_focused() || self.explorer.field.is_some() || self.doc_find_focused() || self.archive_find_focused() || self.info_editing() || self.text_focused();
        self.set_ime(typing);
        if typing {
            self.restart_caret();
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
        }
    }

    /// Puts the IME's composition window at the caret.
    pub(super) fn place_ime(&self) {
        let Some(c) = self.caret_rect else { return };
        let s = self.scale();
        unsafe {
            let himc = ImmGetContext(self.hwnd);
            if himc.is_invalid() {
                return;
            }
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x: (c.left * s) as i32, y: (c.top * s) as i32 },
                ..Default::default()
            };
            let _ = ImmSetCompositionWindow(himc, &form);
            let _ = ImmReleaseContext(self.hwnd, himc);
        }
    }

    /// The text box with the keys: the dialog's, else one of the explorer's.
    fn active_field(&mut self) -> Option<&mut TextField> {
        if self.picker_field().is_some() {
            return self.picker_field();
        }
        if self.filter_menu_open() && self.dialog.is_none() {
            return self.filter_menu_field();
        }
        if self.palette.is_some() && self.dialog.is_none() {
            return self.palette_field();
        }
        if self.batch_open() && self.dialog.is_none() {
            return self.batch_field();
        }
        if self.dialog.is_some() {
            return self.dialog.as_mut().and_then(|(_, d)| d.field.as_mut());
        }
        if self.find_focused() {
            return self.page.as_mut().map(|p| p.find_field());
        }
        if self.info_editing() {
            return self.info_field_mut();
        }
        if self.doc_find_focused() {
            return self.doc_find.as_mut().map(|f| &mut f.field);
        }
        if self.archive_find_focused() {
            return self.archive_find_field();
        }
        if self.page_entry.is_some() {
            return self.page_entry.as_mut().map(|p| &mut p.field);
        }
        self.explorer_field_mut()
    }

    /// Where the active text box's text is drawn, for placing the caret under the pointer.
    fn active_field_rect(&self) -> Option<D2D_RECT_F> {
        if self.picker_live() {
            return self.hits.rect_of(Hit::PickerHex);
        }
        if self.filter_menu_open() && self.dialog.is_none() {
            return self.filter_menu_field_rect();
        }
        if self.palette.is_some() && self.dialog.is_none() {
            return self.palette.as_ref().map(|p| p.text_box);
        }
        if self.batch_open() && self.dialog.is_none() {
            return self.batch_field_rect();
        }
        if self.dialog.is_some() {
            return self.hits.rect_of(Hit::DialogField);
        }
        if self.find_focused() {
            return self.page.as_ref().map(|p| p.find_field_rect());
        }
        if self.info_editing() {
            return self.hits.rect_of(Hit::InfoField);
        }
        if let Some(f) = self.doc_find.as_ref().filter(|f| f.focused) {
            return Some(f.rect);
        }
        if self.archive_find_focused() {
            return self.archive_find_rect();
        }
        if let Some(p) = &self.page_entry {
            return Some(p.rect);
        }
        let h = self.explorer_field_hit()?;
        let r = self.hits.rect_of(h)?;
        // The filter's text starts after its search glyph, inside its box; the path's after its folder.
        Some(match h {
            Hit::ExplorerFilter => super::explorer_view::filter_text_rect(r),
            Hit::ExplorerPath if !self.explorer.path_edit.as_ref().is_some_and(|p| p.inline) => super::explorer_view::path_text_rect(r),
            _ => r,
        })
    }

    /// Shows the caret and restarts its blink (after any edit or move).
    pub(super) fn restart_caret(&mut self) {
        if let Some(f) = self.active_field() {
            f.caret_on = true;
        }
        let blink = unsafe { GetCaretBlinkTime() };
        unsafe {
            if blink != 0 && blink != u32::MAX {
                // The caret fades out and in by the clock (`ui::caret_fx`, VEIL's launcher's): ticks to draw it by,
                // about 30 a second (a 1 px line fading over a second needs no more; vsync would be 360).
                SetTimer(Some(self.hwnd), TIMER_CARET, CARET_TICK_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
        }
        self.invalidate();
    }

    pub(super) fn blink_caret(&mut self) {
        // Holding still (the window's in the background, or nothing typed for Windows' caret timeout): one last
        // frame draws it solid, and the ticks stop until it moves again (`render` starts them). It ticked every
        // 33 ms forever, each a whole frame, also behind other apps.
        if !self.active || crate::ui::caret_idle() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
            self.invalidate();
            return;
        }
        // The filter menu's search box has the keys while it's open (its caret is drawn by the clock).
        if self.filter_menu_open() && self.dialog.is_none() {
            self.invalidate();
            return;
        }
        // The text editor (or its find bar) has the keyboard: its caret.
        if !self.picker_live() && self.dialog.is_none() && self.text_blink() {
            return;
        }
        let field = if self.picker_live() {
            self.picker_field()
        } else if self.palette.is_some() && self.dialog.is_none() {
            self.palette_field()
        } else if self.batch_open() && self.dialog.is_none() {
            self.batch_field()
        } else if self.dialog.is_some() {
            self.dialog.as_mut().filter(|(_, d)| d.field_focused()).and_then(|(_, d)| d.field.as_mut())
        } else if self.find_focused() {
            self.page.as_mut().map(|p| p.find_field())
        } else if self.info_editing() {
            self.info_field_mut()
        } else if self.doc_find_focused() {
            self.doc_find.as_mut().map(|f| &mut f.field)
        } else if self.archive_find_focused() {
            self.archive_find_field()
        } else if self.page_entry.is_some() {
            self.page_entry.as_mut().map(|p| &mut p.field)
        } else {
            self.explorer_field_mut()
        };
        match field {
            Some(f) => {
                f.caret_on = true;
                self.invalidate();
            }
            None => unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            },
        }
    }

    /// After the text changed: Rename can't commit an empty name, nor an archive's password be empty.
    fn field_changed(&mut self) {
        if let Some((DialogKind::Password(_) | DialogKind::NewPassword(..), d)) = &mut self.dialog {
            d.buttons[0].enabled = d.field.as_ref().is_some_and(|f| !f.edit.units().is_empty());
        }
        if let Some((DialogKind::Rename(_), d)) = &mut self.dialog {
            let blank = d.field.as_ref().is_none_or(|f| f.edit.text().trim().is_empty());
            d.buttons[0].enabled = !blank;
        }
        if self.dialog.is_none() {
            self.batch_changed();
            self.palette_changed();
            if self.doc_find_focused() {
                self.doc_find_changed();
            }
            if self.archive_find_focused() {
                self.archive_find_changed();
            }
            if self.find_focused() {
                self.find_changed();
            }
        }
        self.restart_caret();
    }

    /// A character from WM_CHAR, for the focused text box.
    pub(super) fn dialog_char(&mut self, unit: u16) {
        let Some(f) = self.dialog.as_mut().filter(|(_, d)| d.field_focused()).and_then(|(_, d)| d.field.as_mut()) else { return };
        f.edit.type_unit(unit);
        self.field_changed();
    }

    /// Text box keys: caret moves, deletes, clipboard, undo. Returns false for keys it doesn't use.
    pub(super) fn field_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        let hwnd = self.hwnd;
        let Some(f) = self.active_field() else { return false };
        // (A password's words aren't given away by where the caret stops, nor is it copied.)
        let hidden = f.hidden;
        let word = ctrl && !hidden;
        let e = &mut f.edit;
        let mut changed = false;
        match vk {
            VK_LEFT if ctrl && hidden => e.move_caret(Move::Home, shift),
            VK_RIGHT if ctrl && hidden => e.move_caret(Move::End, shift),
            VK_C | VK_X if ctrl && hidden => {}
            VK_LEFT => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            VK_RIGHT => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            VK_HOME | VK_UP => e.move_caret(Move::Home, shift),
            VK_END | VK_DOWN => e.move_caret(Move::End, shift),
            VK_BACK => {
                e.backspace(word);
                changed = true;
            }
            VK_DELETE => {
                e.delete(word);
                changed = true;
            }
            VK_A if ctrl => e.select_all(),
            VK_C if ctrl => {
                if e.has_selection() {
                    clipboard::set_text(hwnd, &e.selected());
                }
            }
            VK_X if ctrl => {
                if let Some(s) = e.cut() {
                    clipboard::set_text(hwnd, &s);
                    changed = true;
                }
            }
            VK_V if ctrl => {
                if let Some(s) = clipboard::get_text(hwnd) {
                    e.insert(&s);
                    changed = true;
                }
            }
            VK_Z if ctrl => changed = e.undo(),
            VK_Y if ctrl => changed = e.redo(),
            _ => return false,
        }
        if changed {
            self.field_changed();
        } else {
            self.restart_caret();
        }
        true
    }

    /// A press in the text box: focus it and put the caret there (Shift extends the selection); a
    /// double-click selects the word.
    pub(super) fn field_press(&mut self, x: f32, double: bool) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let Some(r) = self.active_field_rect() else { return };
        let Some(g) = self.gfx.take() else { return };
        let filter_menu = self.filter_menu_open();
        let find = self.find_focused();
        let archive_find = self.archive_find_focused();
        let with_clear = match &mut self.dialog {
            None if find => false,
            None if self.batch.is_some() || self.palette.is_some() || filter_menu => false,
            Some((_, d)) => {
                let wc = d.field_focused() && d.field.as_ref().is_some_and(|f| !f.edit.units().is_empty());
                d.focus = Focus::Field;
                wc
            }
            None if archive_find => self.archive_find_filled(),
            None => self.explorer.field == Some(super::explorer::EField::Filter) && !self.explorer.filter.edit.units().is_empty(),
        };
        let Some(f) = self.active_field() else {
            self.gfx = Some(g);
            return;
        };
        let pos = f.position_at(&g, r, with_clear, x);
        if double {
            let (a, b) = if f.hidden { (0, f.edit.units().len()) } else { f.edit.word_at(pos) };
            f.edit.select(a, b);
        } else if shift {
            let (a, b) = f.edit.selection();
            let anchor = if f.edit.caret() == a { b } else { a };
            f.edit.select(anchor, pos);
        } else {
            f.edit.select(pos, pos);
            self.text_drag = Some(pos);
        }
        self.gfx = Some(g);
        self.restart_caret();
    }

    /// Dragging across the text box selects from where the press was.
    pub(super) fn field_drag(&mut self, x: f32) {
        let Some(anchor) = self.text_drag else { return };
        let Some(r) = self.active_field_rect() else { return };
        let Some(g) = self.gfx.take() else { return };
        if let Some(f) = self.active_field() {
            let with_clear = !f.edit.units().is_empty();
            let pos = f.position_at(&g, r, with_clear, x);
            f.edit.select(anchor, pos);
        }
        self.gfx = Some(g);
        self.restart_caret();
    }

    pub(super) fn field_clear(&mut self) {
        if let Some(f) = self.dialog.as_mut().and_then(|(_, d)| d.field.as_mut()) {
            f.edit.clear();
            self.field_changed();
        }
    }

    /// A dialog button was chosen (click, Enter, Escape = Cancel).
    pub(super) fn dialog_choose(&mut self, choice: Choice) {
        let Some((kind, mut d)) = self.dialog.take() else { return };
        let field = d.field.as_ref().map(|f| f.edit.text());
        let (first, second) = (d.picked(0), d.picked(1));
        d.close();
        self.dialog_closing = Some(d);
        self.text_drag = None;
        self.caret_rect = None;
        self.keys_back();
        self.invalidate();
        if let DialogKind::TextClose(id) = kind {
            return self.text_close_answer(id, choice);
        }
        if let DialogKind::InfoClose = kind {
            return self.info_close_answer(choice);
        }
        if let DialogKind::EditClose = kind {
            return self.edit_close_answer(choice);
        }
        if let DialogKind::PresetUnsaved(list, then) = kind {
            return self.preset_leave_answer(list, then, choice);
        }
        if let DialogKind::Password(l) = kind {
            return self.password_answer(*l, choice, field.unwrap_or_default());
        }
        if let DialogKind::NewPassword(what, first) = kind {
            return self.new_password_answer(what, first, choice, field.unwrap_or_default());
        }
        if choice != Choice::Confirm {
            return;
        }
        match kind {
            DialogKind::NewPassword(..) | DialogKind::TextClose(_) | DialogKind::InfoClose | DialogKind::EditClose | DialogKind::PresetUnsaved(..) | DialogKind::Password(_) => {}
            DialogKind::InfoDiscard => self.info_discard_all(),
            DialogKind::Notice => {}
            DialogKind::DvdNeedsCss(path) => self.choose_dvdcss(Some(path)),
            DialogKind::Rip(setup) => {
                self.start_rip(*setup, first, second == 1, field.unwrap_or_default());
            }
            DialogKind::ArchiveReplace { archive, paths, dir } => self.archive_replace(&archive, paths, dir),
            DialogKind::Reset => self.reset_app(),
            DialogKind::KeyTaken(cmd, keys) => self.keybind_take(cmd, keys),
            DialogKind::KeysReset => self.keys_reset(),
            DialogKind::TypesReset => self.types_reset(),
            DialogKind::RenamePreset(list, was) => {
                if let Some(i) = self.preset_named(list, &was) {
                    self.preset_renamed(list, i, &field.unwrap_or_default());
                }
            }
            DialogKind::DeletePreset(list, was) => {
                if let Some(i) = self.preset_named(list, &was) {
                    self.preset_deleted(list, i);
                }
            }
            DialogKind::DefaultView => self.set_default_view(),
            DialogKind::Rename(path) => {
                let name = field.unwrap_or_default();
                if name.trim().is_empty() || name == file_name(&path) {
                    return;
                }
                fileops::spawn(self.hwnd, false, move || {
                    let to = fileops::rename_item(&path, &name);
                    Done::RenamedItem { from: path, to, want: None, origin: fileops::Origin::User }
                });
            }
            DialogKind::DeleteMany(paths) => self.recycle_many(paths, None),
            DialogKind::DeleteForever(paths) => self.bin_op("delete", move |owner| crate::shellplace::delete_forever(&paths, owner)),
            DialogKind::EmptyBin => self.bin_op("empty", crate::shellplace::empty),
            DialogKind::ClearHistory => self.clear_history(),
            DialogKind::ClearRecents => self.clear_recents(),
            DialogKind::IndexOff => self.set_search_index(false),
            DialogKind::Delete(path) => self.recycle_now(path),
        }
    }

    /// One file to the Recycle Bin (asked, or not with the setting off).
    pub(super) fn recycle_now(&mut self, path: PathBuf) {
        if self.refuse_roots(std::slice::from_ref(&path), "deleted") {
            return;
        }
        let owner = self.hwnd.0 as isize;
        self.release_watchers(std::slice::from_ref(&path));
        fileops::spawn(self.hwnd, true, move || {
            let (ok, bin) = fileops::recycle_to(&path, owner);
            Done::Recycled { path, ok, bin }
        });
    }

    /// Keys while a dialog is up: it has them all.
    pub(super) fn dialog_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let Some((_, d)) = &mut self.dialog else { return };
        let in_field = d.field_focused();
        match vk {
            VK_ESCAPE => self.dialog_choose(Choice::Cancel),
            // (Still held from what opened it: Enter on a menu's Delete doesn't answer the question too.)
            VK_RETURN | VK_SPACE if self.key_held && !(in_field && vk == VK_SPACE) => {}
            VK_RETURN => {
                if let Some(c) = d.enter_action() {
                    self.dialog_choose(c);
                }
            }
            VK_TAB => {
                d.move_focus(!shift);
                if d.field_focused() {
                    self.restart_caret();
                }
            }
            _ if in_field => {
                self.field_key(vk, shift, ctrl);
            }
            VK_SPACE => {
                if let Some(c) = d.enter_action() {
                    self.dialog_choose(c);
                }
            }
            VK_UP | VK_DOWN if d.step_choice(vk == VK_DOWN) => {}
            VK_LEFT | VK_UP => d.move_focus(false),
            VK_RIGHT | VK_DOWN => d.move_focus(true),
            _ => {}
        }
        self.invalidate();
    }

    pub(super) fn dialog_pick(&mut self, list: usize, row: usize) {
        if let Some((_, d)) = &mut self.dialog {
            d.pick(list, row);
            self.invalidate();
        }
    }

    pub(super) fn dialog_click(&mut self, index: usize) {
        let Some(c) = self.dialog.as_ref().and_then(|(_, d)| d.buttons.get(index)).filter(|b| b.enabled).map(|b| b.action) else {
            return;
        };
        self.dialog_choose(c);
    }

    pub(super) fn on_recycled(&mut self, path: PathBuf, ok: bool) {
        if !ok {
            self.show_toast("Couldn't delete", false);
            return;
        }
        // The other columns' previews showing it move on too.
        if !self.other_band {
            self.for_bands(|a| {
                if a.current_path() == Some(path.as_path()) || a.placeholder.as_ref().is_some_and(|p| p.path == path) {
                    a.on_recycled(path.clone(), true);
                }
            });
        }
        // The covering file: the strip's next file takes its place when the strip lists them all, else the
        // photo underneath comes back.
        if self.placeholder.as_ref().is_some_and(|p| p.path == path) {
            let rank = self.viewer.listing.as_ref().and_then(|l| l.rank_of(&path)).filter(|_| self.strip_lists_all()).and_then(|r| self.strip_cell_of(r));
            self.viewer.remove(&path, None, self.gfx.as_ref());
            self.placeholder = None;
            self.sync_strip_filter();
            let n = self.strip_len();
            match rank {
                Some(r) if n > 0 => self.open_strip_item(r.min(n - 1)),
                _ => self.current_changed(),
            }
            self.invalidate();
            return;
        }
        let mut next = None;
        if self.current_path() == Some(path.as_path()) {
            // With a filter on, the next file it lets through, not one it hides.
            self.sync_strip_filter();
            next = self.filtered_neighbour(&path, |_| true);
            self.begin_navigation();
        }
        if let Some(None) = next {
            self.viewer.remove(&path, None, self.gfx.as_ref());
            return self.close_to_empty();
        }
        let next = next.flatten();
        let photo = next.as_ref().filter(|n| n.1).map(|n| n.0.as_path());
        match self.viewer.remove(&path, photo, self.gfx.as_ref()) {
            Removed::Other => self.invalidate(),
            Removed::Current(out) => {
                self.apply(out);
                self.current_changed();
                if let Some((file, false)) = next {
                    self.show_placeholder(file);
                }
            }
            Removed::Emptied => self.close_to_empty(),
        }
    }

    // --- Results ------------------------------------------------------------------------------------

    pub(super) fn on_file_op(&mut self, done: Done) {
        // Any of them may have filled or emptied the Recycle Bin (an edit's original goes there too).
        crate::shell_icons::bin_changed();
        match done {
            Done::Rotated { path, ok } => self.on_rotated(path, ok),
            Done::MetaWritten { results } => self.on_meta_written(results),
            Done::Edited { path, out, copy } => self.on_edited(path, out, copy),
            Done::Recycled { path, ok, bin } => {
                self.on_recycled(path.clone(), ok);
                if ok {
                    self.deleted(vec![(path, bin)], 1, fileops::Origin::User);
                }
                // The list shows it gone at once, as after deleting several (`on_recycled_many`): left to the
                // folder watcher, places without one (search results, collections, This PC) kept the row.
                // (Refused too: `release_watchers` ended watches this starts again.)
                self.explorer_refresh();
            }
            Done::Wallpaper { ok } => self.show_toast(if ok { "Wallpaper set" } else { "Couldn't set the wallpaper" }, false),
            Done::Copied { path, image } => {
                if clipboard::set_image(self.hwnd, &path, image.as_ref()) {
                    self.show_toast("Copied", false);
                }
            }
            Done::DvdOpened { path, result } => self.on_dvd_opened(path, result),
            Done::Ripped { out, result } => self.on_ripped(out, result),
            Done::Extracted(r) => self.on_extracted(r),
            Done::Compressed { dest, result } => self.on_compressed(dest, result),
            Done::ArchiveAdded { archive, dir, result } => self.on_archive_added(archive, dir, result),
            Done::ArchiveMade { result } => self.on_archive_made(result),
            Done::ArchiveOpened { archive, entry, result } => self.on_archive_opened(archive, entry, result),
            Done::ArchiveCopied { result } => self.on_archive_copied(result),
            Done::ArchiveLocked(l) => {
                self.job_over(super::extract::Slot::Files);
                self.ask_password(*l);
            }
            Done::PasswordTried { locked, result } => self.on_password_tried(*locked, result),
            Done::Converted { target, written, failed, cancelled } => self.on_converted(target, written, failed, cancelled),
            Done::RenameFolders { serial, names } => self.on_rename_folders(serial, names),
            Done::RenamedMany { pairs, failed, left, origin } => self.on_renamed_many(pairs, failed, left, origin),
            Done::EditsPasted(r) => self.on_edits_pasted(r),
            Done::SignedIn(r) => self.on_signed_in(r),
            Done::TaggedFolders(f) => self.on_tagged_folders(f),
            Done::FolderFacts => self.invalidate(),
            Done::QuickAccess(pins) => self.on_quick_access(pins),
            Done::BinDone { what, result } => self.on_bin_done(what, result),
            Done::Fetched(r) => self.on_fetched(r),
            Done::Shortcuts { dest, made, failed, origin } => self.on_shortcuts(dest, made, failed, origin),
            Done::VirtualDropped { written, open } => self.on_virtual_dropped(written, open),
            other => self.on_explorer_file_op(other),
        }
    }
}
