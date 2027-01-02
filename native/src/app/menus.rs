//! Menus: the viewport's right-click menu and the toolbar's sort drop-down (as in MainWindow.xaml), what
//! their items do, and the clipboard. Items for features that haven't landed yet are shown disabled, in the
//! C# app's order, so the menu doesn't change shape as they arrive.

use super::*;
use crate::folder::{Sort, SortField};
use crate::ui::{Entry, Menu, MenuItem};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    /// Looker's menu (the title bar's icon): open Settings.
    OpenSettings,
    /// Looker's menu and Alt+Space (or Ctrl+Shift+P): the command palette (app/palette.rs).
    CommandPalette,
    /// Looker's menu and Ctrl+N: a new window (app/multi.rs).
    /// Looker's menu: an explorer window, and a Looker View window at its home page.
    NewExplorerWindow,
    NewViewerWindow,
    /// The explorer's: this folder in a new window; a tab's: the tab moved to a new window.
    OpenInNewWindow,
    MoveTabToWindow,
    /// A tab's: a new pane of it on this side (app/panes.rs; Ctrl+Alt+arrows); to the other pane.
    SplitTab(super::panes::Side),
    TabToOtherPane,
    RotateRight,
    RotateLeft,
    CopyImage,
    /// The text selected on a document's pages (app/doctext.rs).
    CopyText,
    /// Ctrl+F's find bar on a document (app/docfind.rs).
    FindInDocument,
    TogglePageMap,
    CopyPath,
    Rename,
    Delete,
    Wallpaper,
    /// Edit mode (app/edit.rs), from the viewer's menu or a row's in the explorer.
    Edit,
    /// Paste edits (round 3): in the viewer, edit mode with the edit pasted; on the explorer's rows, saved onto
    /// each photo, over it or (true) as copies (app/batchedit.rs).
    PasteEdits(bool),
    Reveal,
    ToggleExplorer,
    ToggleStrip,
    ToggleInfo,
    /// Clean view (app/clean.rs), as a click on the photo does.
    HideUi,
    ToggleCheckerboard,
    /// The thumbnail strip's menu: thumbnails fill their cells (cropped) or show whole.
    ToggleStripFill,
    SortField(SortField),
    SortDescending(bool),
    /// The explorer card: open the item the menu is for (a file in the viewer, a folder as the viewer's folder).
    OpenItem,
    /// A crumb folded into "…".
    Crumb(usize),
    /// A ComboBox's item, by index.
    Choose(usize),
    /// The home page: forget one recent file.
    RemoveRecent,
    /// The video bar's Settings menu: loop on/off.
    ToggleVideoLoop,
    /// The context menu: the video one picture on (true) or back.
    VideoStep(bool),
    /// An audio file's Waveform (0) or Spectrogram (1) under the cover: shown, or hidden when it's the one up.
    AudioGraph(u8),
    /// The context menu: play this audio stream of the video.
    AudioTrack(i32),
    /// The context menu's Video track: show this stream.
    VideoTrack(i32),
    /// The video bar's times: picture numbers (true) or timecode.
    VideoFrames(bool),
    /// The video bar's Settings menu: go to this chapter (its place in the list).
    Chapter(usize),
    /// The video bar's Settings menu: passthrough to a receiver on/off.
    TogglePassthrough,
    /// The context menu's Subtitles: none, one of the video's streams, a sidecar (by its place in the list), a
    /// file picked by hand, the delay (-1 earlier, +1 later, 0 none).
    SubOff,
    SubStream(i32),
    SubFile(usize),
    SubAdd,
    SubDelay(i32),
    /// A subtitle style (its place in the settings' list), and "Customise styles…" (the Subtitle styles card).
    SubStyle(usize),
    SubStyles,
    /// A preset page's row menu (`MenuKind::PresetRow`): Rename, Duplicate, Delete or (subtitle styles) Use as
    /// default (`presets::act`'s codes).
    PresetAct(u8),
    // The explorer's (explorer_ops.rs).
    OpenInViewer,
    /// A DVD drive's or VIDEO_TS folder's: Rip DVD (app/rip.rs).
    RipDvd,
    Cut,
    CopyFiles,
    Paste,
    PasteInto,
    Favourite,
    Colour(Option<u8>),
    Bookmark,
    NewFolder,
    /// The command row's New ▸ Text document.
    NewTextFile,
    Refresh,
    Properties,
    SelectAll,
    HistoryJump(usize),
    Group(crate::explorer::Group),
    /// Sort by and Group by, as the list's own menu and the command bar's Sort have them.
    ListSort(crate::explorer::ColKind),
    ListSortDesc(bool),
    GroupBy(Option<crate::listgroups::GroupBy>),
    GroupByDesc(bool),
    ToggleSubfolders,
    ToggleHidden,
    ToggleStatusBar,
    /// A sidebar heading's menu: fold or open the section, and its rows' order back to the default.
    ToggleSection(crate::explorer::SideSection),
    /// The Storage heading's Drive space: the space bars under the drives on or off.
    ToggleDriveSpace,
    /// The filter box's funnel (app/explorer.rs `filter_menu`): a kind (0), size (1) or date (2) word by its index in
    /// `rowfilter`'s lists, and taking them all out.
    FilterTerm(u8, u8),
    /// The filter menu's Type list: ten more types (`App::filter_types_shown`).
    FilterTypesMore,
    ClearFilterTerms,
    /// The whole filter emptied, typed words too (shown when it has some).
    ClearFilterAll,
    ResetSectionOrder(crate::explorer::SideSection),
    /// The History heading's Clear history (it asks first).
    ClearHistory,
    /// History's length, from its heading's menu.
    HistoryLength(u8),
    /// A sidebar row's "Hide from sidebar" (the row is the menu's `MenuKind::Side` place; this its section).
    HideSideRow(crate::explorer::SideSection),
    /// A heading's "Show hidden items" pick: the index in `Settings::sidebar_hidden`.
    ShowSideRow(usize),
    /// The Bookmarks heading's "Add File Explorer's pinned folders": Quick access's pins added as bookmarks.
    ImportQuickAccess,
    /// The view menu's Folder sizes (`foldersize.rs`).
    ToggleFolderSizes,
    /// A search result's: its folder opened with it selected.
    OpenLocation,
    /// The Recycle Bin's: put the picked items back, delete them for good, put everything back, empty it.
    Restore,
    DeleteForever,
    RestoreAll,
    EmptyBin,
    /// A right-drag's drop menu: copy (0), move (1), shortcuts (2), cancel (3).
    DropHere(u8),
    /// The date columns' options: 0 the date, 1 the time, 2 a two-digit year.
    DateOption(u8),
    /// The column menu's Standard > Cloud status icons: beside names, where there's no Status column.
    CloudIcons,
    NewTab,
    CloseTab,
    CloseOtherTabs,
    ReopenClosedTab,
    OpenInNewTab,
    SavedView(Option<crate::explorer::Scope>),
    SetDefaultView,
    Undo,
    Redo,
    // The column header menu's.
    ColShift(bool),
    ColFit,
    ColClose,
    ColFitAll,
    /// The explorer's layout (the view menu), and column view's edge menu.
    Layout(crate::explorer::Layout),
    /// The Inspector to this side of the list.
    InspectorSide(crate::settings::InspectorSide),
    ColumnFit,
    ColumnFitAll,
    ColumnAllThis,
    ColumnReset,
    ColumnResetAll,
    ColRestore,
    ColToggle(crate::explorer::ColKind),
    /// The text editor's right-click menu and foot (textview.rs).
    Text(super::textview::TextAct),
    /// The info card's: copy the property the menu is for, or every one of them.
    InfoCopy,
    InfoCopyAll,
    /// A Location row's: the photo's coordinates on a map (the browser), or to the clipboard as "lat, lon".
    InfoMap,
    InfoCopyCoordinates,
    /// "+ Add a field": start typing this one.
    InfoAddField(crate::metawrite::Field),
    /// A field's menu: edit it.
    InfoEditField(crate::metawrite::Field),
    /// A field's menu: remove it (from every selected file).
    InfoRemoveField(crate::metawrite::Field),
    /// An archive's rows (app/archive.rs): go into the folder, extract beside the archive or to a folder picked,
    /// copy as files, select all.
    ArchiveOpen,
    /// What a search found: its folder, with it selected.
    ArchiveShowInFolder,
    /// The viewer's archive in a window of its own (app/archive/window.rs).
    ArchiveWindow,
    ArchiveExtractHere,
    ArchiveExtractTo,
    /// The explorer's row menu: Compress to ▸ ZIP file / 7z file (app/extract.rs).
    Compress(crate::imaging::archive::NewKind),
    /// Its ZIP file with password… (app/unlock.rs).
    CompressLocked,
    /// Convert to ▸ a format (app/extract.rs, convert.rs): the explorer's rows or the viewer's picture.
    Convert(crate::convert::Target),
    ArchiveCopy,
    ArchiveSelectAll,
    /// Files or folders picked to put in the archive, and a new archive made (app/archive/change.rs).
    ArchiveAddFiles,
    ArchiveAddFolder,
    NewArchive,
    /// Open with (shellverbs.rs): the app at this place in the list for the file's type, or Windows' picker.
    OpenWith(u8),
    /// One of Windows' own rows (`shellitems.rs`), by its place in the open menu.
    Shell(u16),
    ChooseApp,
    /// Open with's last row: Settings > File types at this file's type. In its list of apps, a program found on disk.
    FileTypes,
    BrowseApp,
    /// Windows' share sheet, and its Print Pictures dialog (photos).
    Share,
    Print,
}

pub(super) fn item(action: Action, glyph: u16, label: &str, accel: Option<&'static str>, enabled: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: Some(glyph), label: label.into(), accel, check: None, enabled, current: false })
}

/// An item with a tickbox at the right: ticked when on (a setting, or the one picked of several).
pub(super) fn check(action: Action, label: &str, on: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label: label.into(), accel: None, check: Some(on), enabled: true, current: false })
}

/// A panel toggle: its icon and key, and a tickbox showing whether it's out.
fn toggle(action: Action, glyph: u16, label: &str, accel: Option<&'static str>, enabled: bool, on: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: Some(glyph), label: label.into(), accel, check: Some(on), enabled, current: false })
}

impl App {
    pub(super) fn context_entries(&self) -> Vec<Entry<Action>> {
        if self.archive_only {
            return self.archive_file_entries();
        }
        let has = self.viewer.current.is_some();
        // A file Looker can't open covers the photo: the file actions are for it, the image ones are off.
        let image = has && self.placeholder.is_none();
        let file = has || self.placeholder.is_some();
        let rotate = image && self.can_rotate();
        // Set as wallpaper for photos only (not videos, documents or 3D models).
        use format::Format as F;
        let kind = self.viewer.current_entry().map(|e| e.format);
        let photo = image && kind.is_some_and(|f| !matches!(f, F::Video | F::Audio | F::Pdf | F::Docx | F::Slides | F::Sheet | F::Text | F::Model | F::Mtl | F::Archive));
        // Copy (the picture) for what shows one: a photo, a page, a video's first picture, an audio file's cover;
        // not a text file (its own menu copies text), an archive or a file Looker can't open.
        let copyable = image && !kind.is_some_and(|f| matches!(f, F::Text | F::Sheet | F::Archive));
        // The checkerboard only where it shows behind something: not an audio file (it sits on the page), text, an
        // archive's card or a file Looker can't open.
        let checker = image && !kind.is_some_and(|f| matches!(f, F::Audio | F::Text | F::Sheet | F::Archive));
        // Rotate only for what can turn: otherwise not there at all, rather than greyed.
        let mut e = Vec::new();
        if rotate {
            e.extend([
                item(Action::RotateRight, 0xE7AD, "Rotate right", accel(Cmd::RotateRight), true),
                item(Action::RotateLeft, 0xF800, "Rotate left", accel(Cmd::RotateLeft), true),
            ]);
        }
        // Edit for what edit mode takes, not there otherwise, as Rotate.
        if self.can_edit() {
            e.push(item(Action::Edit, 0xE70F, "Edit", accel(Cmd::Edit), true));
            if super::batchedit::copied().is_some() {
                e.push(item(Action::PasteEdits(false), 0xE77F, "Paste edits", None, true));
            }
            if let Some(p) = self.target_path() {
                e.extend(self.convert_entry(&[p]));
            }
        }
        if !e.is_empty() {
            e.push(Entry::Separator);
        }
        if self.archive_shown() {
            e.push(item(Action::ArchiveWindow, 0xE8A7, "Open in Looker Archive Viewer", None, true));
        }
        if self.text_doc().is_some() {
            e.push(item(Action::FindInDocument, 0xE721, "Find in document", accel(Cmd::Find), true));
        } else if self.sheet_loaded() {
            e.push(item(Action::FindInDocument, 0xE721, "Find in workbook", accel(Cmd::Find), true));
        }
        // The small pages down a document's left (app/pagemap.rs).
        if image && self.page_count() >= 1 {
            e.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::TogglePageMap, glyph: Some(0xF809), label: "Page thumbnails".into(), accel: None, check: Some(self.settings.page_map), enabled: true, current: false }));
        }
        let text = self.doc_has_selection();
        if text {
            e.push(item(Action::CopyText, 0xE8C8, "Copy text", accel(Cmd::Copy), true));
        }
        if copyable {
            e.push(item(Action::CopyImage, 0xE8C8, if text { "Copy page" } else { "Copy" }, if text { None } else { accel(Cmd::Copy) }, true));
        }
        e.extend([
            item(Action::CopyPath, 0xE71B, "Copy path", accel(Cmd::CopyPath), file),
            item(Action::Rename, 0xE8AC, "Rename", accel(Cmd::Rename), file),
            item(Action::Delete, 0xE74D, "Delete", accel(Cmd::Delete), file),
            Entry::Separator,
        ]);
        // Open with, Share and Print, as Explorer's menu has them: Print for photos only.
        if let Some(path) = self.target_path().filter(|_| file) {
            e.extend(self.open_with_entry(std::slice::from_ref(&path)));
            e.push(item(Action::Share, 0xE72D, "Share\u{2026}", None, true));
        }
        // Print for photos, PDFs and Word documents (2026-11-30).
        if photo || (image && matches!(kind, Some(F::Pdf | F::Docx | F::Slides))) {
            e.push(item(Action::Print, 0xE749, "Print\u{2026}", accel(Cmd::Print), true));
        }
        if photo {
            e.push(item(Action::Wallpaper, 0xE91B, "Set as wallpaper", None, true));
        }
        e.push(item(Action::Reveal, 0xEC50, "Reveal in Explorer\u{2026}", accel(Cmd::Reveal), file));
        // A video: which audio stream plays, in a submenu, there even with one.
        if self.video_shown() && self.player_ref().is_some() {
            e.push(Entry::Separator);
            // A picture at a time; a sound file has none.
            if self.player_ref().is_some_and(|p| !p.is_audio()) {
                e.push(item(Action::VideoStep(true), 0xF80B, "Next frame", accel(Cmd::NextFrame), true));
                e.push(item(Action::VideoStep(false), 0xF80C, "Previous frame", accel(Cmd::PrevFrame), true));
            }
            // Loop, ticked as the player is now, as in the bar's Settings.
            let looping = self.player_ref().is_some_and(|p| p.looping());
            e.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::ToggleVideoLoop, glyph: Some(0xE8EE), label: "Loop".into(), accel: None, check: Some(looping), enabled: true, current: false }));
            e.extend(self.audio_graph_entries());
            // Which picture and sound streams play, and the subtitles: off, the video's own, the files beside it,
            // one picked by hand; delay, size.
            e.extend(self.track_entries());
        }
        e.push(Entry::Separator);
        if checker {
            // The checkerboard for this kind of file: videos have a setting of their own.
            e.push(Entry::Item(MenuItem {
                icon: None,
                tint: None,
                action: Action::ToggleCheckerboard,
                glyph: Some(0xF0E2),
                label: "Checkerboard background".into(),
                accel: None,
                check: Some(self.checkerboard_on()),
                enabled: true,
                current: false,
            }));
            // Apart from the panel switches under it.
            e.push(Entry::Separator);
        }
        // The File explorer toggle in a Looker View window only, under the checkerboard's group; an
        // explorer window's explorer is always there (2026-11-17).
        if self.view_only {
            e.push(toggle(Action::ToggleExplorer, 0xE8B7, "File explorer", accel(Cmd::Explorer), has || self.home_explorer(), self.explorer_shown()));
        }
        e.extend([
            toggle(Action::ToggleStrip, 0xE90E, "Thumbnail strip", accel(Cmd::Strip), has && !self.folder_inspected(), self.strip_shown() && !self.clean()),
            toggle(Action::ToggleInfo, 0xE946, "Info panel", accel(Cmd::Info), has && !self.folder_inspected(), self.info_shown()),
        ]);
        // What a click on the photo does, for those with that off too.
        if self.clean_possible() {
            e.push(Entry::Separator);
            e.push(toggle(Action::HideUi, 0xED1A, "Hide UI", None, true, self.clean()));
        }
        e
    }

    /// The checkerboard is on for what's showing: a video's setting, or the one for every other file.
    pub(super) fn checkerboard_on(&self) -> bool {
        if self.video_shown() { self.settings.checkerboard_video } else { self.settings.checkerboard }
    }

    pub(super) fn sort_entries(&self) -> Vec<Entry<Action>> {
        use super::explorer_groups::sort_glyph;
        use crate::explorer::ColKind;
        let s = self.viewer_sort();
        let by = |f: SortField, c: ColKind, label: &str| toggle(Action::SortField(f), sort_glyph(c), label, None, true, s.field == f);
        vec![
            by(SortField::Name, ColKind::Name, "Name"),
            by(SortField::Date, ColKind::Modified, "Date modified"),
            by(SortField::Created, ColKind::Created, "Date created"),
            by(SortField::Size, ColKind::Size, "Size"),
            Entry::Separator,
            toggle(Action::SortDescending(false), 0xE74A, "Ascending", None, true, !s.descending),
            toggle(Action::SortDescending(true), 0xE74B, "Descending", None, true, s.descending),
        ]
    }

    pub(super) fn open_context_menu(&mut self, x: f32, y: f32) {
        self.show_menu(MenuKind::Context, self.context_entries(), x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    /// The sort drop-down, under the sort button; a second click on the button closes it.
    pub(super) fn toggle_sort_menu(&mut self) {
        if matches!(self.menu, Some((MenuKind::Sort, _))) {
            self.close_menu();
            return;
        }
        let Some(r) = self.hits.rect_of(Hit::Tool(Tool::Sort)) else { return };
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::Sort, Menu::below(g, self.sort_entries(), r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// The right-click menu without the toolbar's own buttons (Rotate right, Delete, the panel switches).
    fn more_entries(&self) -> Vec<Entry<Action>> {
        let mut out: Vec<Entry<Action>> = Vec::new();
        for e in self.context_entries() {
            match &e {
                Entry::Item(m) if matches!(m.action, Action::RotateRight | Action::Edit | Action::Delete | Action::ToggleExplorer | Action::ToggleStrip | Action::ToggleInfo) => {}
                Entry::Separator if matches!(out.last(), None | Some(Entry::Separator)) => {}
                _ => out.push(e),
            }
        }
        if matches!(out.last(), Some(Entry::Separator)) {
            out.pop();
        }
        out
    }

    /// The ⋯ drop-down, under its button; a second click on the button closes it.
    pub(super) fn toggle_more_menu(&mut self) {
        if matches!(self.menu, Some((MenuKind::More, _))) {
            self.close_menu();
            return;
        }
        let Some(r) = self.hits.rect_of(Hit::Tool(Tool::More)) else { return };
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::More, Menu::below(g, self.more_entries(), r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    pub(super) fn close_menu(&mut self) {
        if self.retire_menu().is_some() {
            self.invalidate();
        }
    }

    /// The open menu, or a submenu of it.
    fn menu_part(&mut self, sub: u8) -> Option<&mut Menu<Action>> {
        self.menu.as_mut()?.1.level_mut(sub as usize)
    }

    /// A press on a menu's scrollbar or its top or bottom edge, which then follow the pointer; false for anything else.
    pub(super) fn menu_drag_press(&mut self, h: Option<Hit>, y: f32) -> bool {
        let bounds = self.menu_bounds().bounds;
        match h {
            Some(Hit::MenuThumb(sub)) => {
                if let Some(m) = self.menu_part(sub) {
                    m.bar_press(y);
                }
            }
            Some(Hit::MenuEdge(sub, top)) => {
                if self.menu_part(sub).is_some_and(|m| m.edge_press(top, y, bounds)) {
                    self.menu_edge_reset(sub, top);
                }
            }
            _ => return false,
        }
        self.invalidate();
        true
    }

    pub(super) fn menu_drag_move(&mut self, y: f32) {
        if !self.menu.as_ref().is_some_and(|(_, m)| m.held()) {
            return;
        }
        let bounds = self.menu_bounds().bounds;
        for sub in 0..=self.menu.as_ref().map_or(0, |(_, m)| m.depth() as u8) {
            if let Some(m) = self.menu_part(sub) {
                m.bar_move(y);
                m.edge_move(y, bounds);
            }
        }
        self.invalidate();
    }

    /// The scrollbar or the edge let go: the height it was dragged to is every menu's from now on.
    pub(super) fn menu_drag_release(&mut self) {
        if !self.menu.as_ref().is_some_and(|(_, m)| m.held()) {
            return;
        }
        for sub in 0..=self.menu.as_ref().map_or(0, |(_, m)| m.depth() as u8) {
            let Some(m) = self.menu_part(sub) else { continue };
            m.bar_release();
            if let Some(h) = m.edge_release() {
                self.settings.menu_height = h.round();
                crate::settings::save(&self.settings);
            }
        }
        self.invalidate();
    }

    /// A double-click on a menu's top or bottom edge: menus are as tall as they started again, this one gliding there.
    pub(super) fn menu_edge_reset(&mut self, sub: u8, top: bool) {
        if self.settings.menu_height != 0.0 {
            self.settings.menu_height = 0.0;
            crate::settings::save(&self.settings);
        }
        let room = self.menu_bounds();
        if let Some(m) = self.menu_part(sub) {
            m.edge_reset(top, room);
        }
        self.invalidate();
    }

    /// Takes the open menu away, leaving it to play its opening backwards (`menus_out`); its kind.
    pub(super) fn retire_menu(&mut self) -> Option<MenuKind> {
        let (kind, mut m) = self.menu.take()?;
        self.shell_menu_closed();
        m.close();
        self.menus_out.push(m);
        Some(kind)
    }

    fn strip_entries(&self) -> Vec<Entry<Action>> {
        vec![
            toggle(Action::ToggleStrip, 0xE90E, "Thumbnail strip", accel(Cmd::Strip), true, self.strip_shown()),
            // Off by default: the whole picture, letterboxed.
            Entry::Separator,
            check(Action::ToggleStripFill, "Fill thumbnails", self.settings.strip_fill),
        ]
    }

    /// The thumbnail strip's menu.
    pub(super) fn open_strip_menu(&mut self, x: f32, y: f32) {
        self.show_menu(MenuKind::Strip, self.strip_entries(), x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    /// The info card's right-click menu: copy this property (or show the file, on its path), or copy them all.
    /// A recent file's menu on the home page.
    pub(super) fn open_recent_menu(&mut self, i: usize, x: f32, y: f32) {
        let Some(path) = self.recent_path(i) else { return };
        let entries = vec![item(Action::RemoveRecent, 0xE711, "Remove from recent", None, true)];
        self.show_menu(MenuKind::Recent(path), entries, x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    pub(super) fn open_info_menu(&mut self, i: Option<usize>, x: f32, y: f32) {
        let mut entries = Vec::new();
        if let Some((label, _, path)) = i.and_then(|i| self.info_property(i)) {
            entries.push(item(Action::InfoCopy, 0xE8C8, &format!("Copy {label}"), None, true));
            if path {
                entries.push(item(Action::Reveal, 0xEC50, "Show in File Explorer", None, true));
            }
            if let Some(f) = i.and_then(|i| self.info_row_field(i)) {
                entries.push(item(Action::InfoEditField(f), 0xE70F, &format!("Edit {label}"), None, true));
                if self.info_has_field(f) {
                    let text = if self.info_many() { format!("Remove {label} from all") } else { format!("Remove {label}") };
                    entries.push(item(Action::InfoRemoveField(f), 0xE74D, &text, None, true));
                }
            }
            if super::info::LOCATION_ROWS.contains(&label) && !self.info_many() && self.photo_coordinates().is_some() {
                entries.push(item(Action::InfoCopyCoordinates, 0xE8C8, "Copy coordinates", None, true));
                entries.push(item(Action::InfoMap, 0xE707, "Show on a map", None, true));
            }
            entries.push(Entry::Separator);
        }
        entries.push(item(Action::InfoCopyAll, 0xF803, "Copy all details", None, true));
        self.show_menu(MenuKind::Info(i), entries, x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    /// "+ Add a field": the fields the photo doesn't have yet.
    pub(super) fn open_info_add(&mut self, fields: Vec<crate::metawrite::Field>, r: D2D_RECT_F) {
        if fields.is_empty() {
            return;
        }
        let entries = fields.iter().map(|&f| item(Action::InfoAddField(f), 0xE710, f.label(), None, true)).collect();
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::InfoAdd, Menu::below(g, entries, r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// The breadcrumb "…": the folded-away ancestors, top-down.
    pub(super) fn open_crumb_menu(&mut self) {
        let hidden = self.hidden_crumbs();
        let Some(r) = self.hits.rect_of(Hit::CrumbMore) else { return };
        let entries = hidden
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let glyph = if p == &crate::explorer::Place::Computer { 0xE7F4 } else { 0xE8B7 };
                item(Action::Crumb(i), glyph, &p.name(), None, true)
            })
            .collect();
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::Crumbs(hidden), Menu::below(g, entries, r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// A menu that stays open after a pick takes `entries` (made afresh), the submenu it was picked in still out.
    /// A track pick (or passthrough) reopens the player, and until it's back the video's rows can't be made: the
    /// menu became a different one, its tracks gone. Then it keeps its rows and just moves the
    /// tick to what was picked.
    fn refresh_open_menu(&mut self, entries: Vec<Entry<Action>>, picked: Action) {
        let passthrough = self.settings.video_passthrough;
        let reopening = self.video_shown() && self.player_ref().is_none();
        let Some((_, m)) = self.menu.as_mut() else { return };
        if reopening {
            let tick = |rows: &mut Vec<Entry<Action>>| {
                for e in rows.iter_mut() {
                    match e {
                        Entry::Item(it) if it.check.is_some() => match (it.action, picked) {
                            (Action::AudioTrack(_), Action::AudioTrack(_)) | (Action::VideoTrack(_), Action::VideoTrack(_)) => it.check = Some(it.action == picked),
                            (Action::TogglePassthrough, Action::TogglePassthrough) => it.check = Some(passthrough),
                            _ => {}
                        },
                        Entry::Sub(_, _, sub) => {
                            for s in sub.iter_mut() {
                                if let Entry::Item(it) = s {
                                    if let (Action::AudioTrack(_), Action::AudioTrack(_)) | (Action::VideoTrack(_), Action::VideoTrack(_)) = (it.action, picked) {
                                        it.check = Some(it.action == picked);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            };
            tick(&mut m.entries);
            if let Some(all) = &mut m.all {
                tick(all);
            }
            if let Some((_, sub)) = m.sub.as_mut() {
                tick(&mut sub.entries);
            }
            return;
        }
        let entries = self.menu_rows(entries);
        let Some((_, m)) = self.menu.as_mut() else { return };
        if let Some((i, sub)) = m.sub.as_mut() {
            if let Some(Entry::Sub(_, _, rows)) = entries.get(*i) {
                sub.entries = rows.clone();
            }
        }
        m.entries = entries;
    }

    /// The video's Video track, Audio track and Subtitles submenus, for the right-click menu and the video bar's
    /// Settings both (an audio file plays its one stream: none). The audio track's is there even with one stream.
    pub(super) fn track_entries(&self) -> Vec<Entry<Action>> {
        let mut e = Vec::new();
        if !(self.video_shown() && self.player_ref().is_some()) {
            return e;
        }
        let pictures: Vec<Entry<Action>> =
            self.video_picture_tracks().into_iter().map(|(stream, label, showing)| check(Action::VideoTrack(stream), &label, showing)).collect();
        if !pictures.is_empty() {
            e.push(Entry::Sub(Some(0xE714), "Video track".into(), pictures));
        }
        if !self.player_ref().is_some_and(video::Engine::is_audio) {
            let tracks = self.video_audio_tracks();
            let rows: Vec<Entry<Action>> = if tracks.is_empty() {
                vec![Entry::Item(MenuItem { icon: None, tint: None, action: Action::AudioTrack(-1), glyph: None, label: "No audio".into(), accel: None, check: None, enabled: false, current: false })]
            } else {
                let mixed = self.video_audio_mixed();
                let several = tracks.len() > 1;
                let mut rows: Vec<Entry<Action>> =
                    tracks.into_iter().map(|(stream, label, playing)| check(Action::AudioTrack(stream), &label, playing && !mixed)).collect();
                if several {
                    rows.push(Entry::Separator);
                    rows.push(check(Action::AudioTrack(crate::imaging::video::ALL_AUDIO), "All tracks at once", mixed));
                }
                rows
            };
            e.push(Entry::Sub(Some(0xE8D6), "Audio track".into(), rows));
            e.push(Entry::Sub(Some(0xE7F0), "Subtitles".into(), self.subtitle_entries()));
        }
        e
    }

    /// Runs the item at `index` of the open menu (if enabled) and closes the menu.
    pub(super) fn activate_menu(&mut self, index: usize) {
        let Some(action) = self.menu.as_ref().and_then(|(_, m)| m.action_at(index)) else { return };
        // The video bar's Settings stays open, its ticks moved.
        if matches!(self.menu, Some((MenuKind::VideoSettings, _))) {
            match action {
                Action::Choose(i) => self.set_video_speed(video::SPEEDS[i.min(video::SPEEDS.len() - 1)]),
                Action::ToggleVideoLoop => self.toggle_video_loop(),
                Action::AudioGraph(i) => self.toggle_audio_graph(i),
                Action::VideoFrames(on) => self.set_video_frames(on),
                Action::Chapter(i) => self.go_to_chapter(i),
                Action::TogglePassthrough => self.toggle_passthrough(),
                // Add subtitle file opens a dialog, Customise styles the styles card: the menu goes.
                Action::SubAdd => {
                    self.close_menu();
                    self.add_subtitle_file();
                    return;
                }
                Action::SubStyles => {
                    self.close_menu();
                    self.open_sub_styles();
                    return;
                }
                // The tracks and subtitles, as the right-click menu has them.
                a @ (Action::AudioTrack(_) | Action::VideoTrack(_) | Action::SubOff | Action::SubStream(_) | Action::SubFile(_) | Action::SubDelay(_) | Action::SubStyle(_)) => self.run_action(a),
                _ => {}
            }
            let entries = self.video_settings_entries();
            self.refresh_open_menu(entries, action);
            self.invalidate();
            return;
        }
        // So do the Sort and View buttons' switches (what's shown, where folders go, which folders it's for), as the Folders
        // and files button's did; a sort or a layout picked closes them.
        let switch = matches!(action, Action::Group(_) | Action::ToggleSubfolders | Action::ToggleHidden | Action::ToggleFolderSizes | Action::ToggleStatusBar | Action::SavedView(_));
        if let (Some((kind @ (MenuKind::Layout | MenuKind::ListSort), _)), true) = (&self.menu, switch) {
            let kind = kind.clone();
            self.run_explorer_action(action, kind.clone());
            if self.menu.is_some() {
                let entries = if matches!(kind, MenuKind::Layout) { self.view_menu_entries() } else { self.sort_menu_entries() };
                if let Some((_, m)) = self.menu.as_mut() {
                    if let Some((i, sub)) = m.sub.as_mut() {
                        if let Some(Entry::Sub(_, _, rows)) = entries.get(*i) {
                            sub.entries = rows.clone();
                        }
                    }
                    m.entries = entries;
                }
            }
            self.invalidate();
            return;
        }
        // The context menu's track, Loop and subtitle picks leave it open with its ticks moved, the submenu they
        // were picked in still out, and so do its toggles at the end (the checkerboard, the
        // explorer, the strip and the info panel). Add subtitle file opens a dialog: that one closes it.
        let stays = matches!(
            action,
            Action::AudioTrack(_)
                | Action::VideoTrack(_)
                | Action::ToggleVideoLoop
                | Action::VideoStep(_)
                | Action::AudioGraph(_)
                | Action::SubOff
                | Action::SubStream(_)
                | Action::SubFile(_)
                | Action::SubDelay(_)
                | Action::SubStyle(_)
                | Action::ToggleCheckerboard
                | Action::ToggleExplorer
                | Action::ToggleStrip
                | Action::ToggleInfo
                | Action::TogglePageMap
        );
        if stays && matches!(self.menu, Some((MenuKind::VideoSubs, _))) {
            self.run_action(action);
            let entries = self.subtitle_entries();
            self.refresh_open_menu(entries, action);
            self.invalidate();
            return;
        }
        if let (true, Some((kind @ (MenuKind::Context | MenuKind::More | MenuKind::Strip), _))) = (stays, &self.menu) {
            let kind = kind.clone();
            self.run_action(action);
            let entries = match kind {
                MenuKind::More => self.more_entries(),
                MenuKind::Strip => self.strip_entries(),
                _ => self.context_entries(),
            };
            self.refresh_open_menu(entries, action);
            self.invalidate();
            return;
        }
        // The column header menu's column and date ticks: it stays open, its submenu out (VEIL Transient's).
        if let (Some((kind @ (MenuKind::Columns(col) | MenuKind::ArchiveColumns(col)), _)), Action::ColToggle(_) | Action::DateOption(_) | Action::CloudIcons) = (&self.menu, action) {
            let (col, archive) = (*col, matches!(kind, MenuKind::ArchiveColumns(_)));
            let entries = if archive {
                self.archive_column_action(action, col);
                self.archive_column_entries(col)
            } else {
                self.run_explorer_action(action, MenuKind::Columns(col));
                self.column_entries(col)
            };
            let entries = self.menu_rows(entries);
            if let Some((_, m)) = self.menu.as_mut() {
                if let Some((i, sub)) = m.sub.as_mut() {
                    if let Some(Entry::Sub(_, _, rows)) = entries.get(*i) {
                        sub.entries = rows.clone();
                    }
                }
                m.entries = entries;
            }
            self.invalidate();
            return;
        }
        // The filter box's funnel: its ticks stay open too, so several kinds can be picked in a row.
        if let (Some((MenuKind::FilterMenu, _)), Action::FilterTerm(..) | Action::FilterTypesMore | Action::ClearFilterTerms | Action::ClearFilterAll) = (&self.menu, action) {
            self.run_explorer_action(action, MenuKind::FilterMenu);
            self.refresh_filter_menu();
            return;
        }
        let kind = self.retire_menu();
        self.invalidate();
        self.dispatch_action(kind, action);
    }

    /// What a menu's pick does, by the kind of menu it was in (a menu's, or the command palette's).
    pub(super) fn dispatch_action(&mut self, kind: Option<MenuKind>, action: Action) {
        match kind {
            Some(k @ (MenuKind::Layout | MenuKind::ListSort | MenuKind::Rows(_) | MenuKind::ExplorerBg | MenuKind::NewItem | MenuKind::Side(_) | MenuKind::SideHeader(_) | MenuKind::FilterMenu | MenuKind::History | MenuKind::Columns(_) | MenuKind::ColumnEdge(_) | MenuKind::Tab(_))) => {
                self.run_explorer_action(action, k)
            }
            Some(MenuKind::InspectorSide) => {
                if let Action::InspectorSide(side) = action {
                    self.set_inspector_side(side);
                }
            }
            Some(MenuKind::DropHere) => self.drop_here(action),
            Some(MenuKind::Recent(path)) => self.remove_recent(&path),
            Some(MenuKind::PresetRow(list, i)) => {
                if let Action::PresetAct(a) = action {
                    self.preset_row_act(list, i, a);
                }
            }
            Some(MenuKind::Archive | MenuKind::ArchiveAdd) => self.archive_action(action),
            Some(MenuKind::ArchiveHistory) => {
                if let Action::HistoryJump(i) = action {
                    self.archive_history_jump(i);
                }
            }
            Some(MenuKind::ArchiveCrumbs(_, folders)) => {
                if let Action::Crumb(i) = action {
                    if let Some(dir) = folders.into_iter().nth(i) {
                        self.archive_go(dir);
                    }
                }
            }
            Some(MenuKind::ArchiveColumns(k)) => self.archive_column_action(action, k),
            Some(MenuKind::Info(i)) => self.info_action(action, i),
            Some(MenuKind::InfoAdd) => {
                if let Action::InfoAddField(f) = action {
                    self.info_start_edit(f);
                }
            }
            Some(MenuKind::Text | MenuKind::TextBar(_) | MenuKind::TextFoot(_)) => {
                if let Action::Text(a) = action {
                    self.text_action(a);
                }
            }
            Some(MenuKind::VideoTime) => {
                if let Action::VideoFrames(on) = action {
                    self.set_video_frames(on);
                }
            }
            Some(MenuKind::VideoSpeed) => {
                if let Action::Choose(i) = action {
                    self.set_video_speed(video::SPEEDS[i.min(video::SPEEDS.len() - 1)]);
                }
            }
            Some(MenuKind::Opener(slot)) => self.opener_action(slot, action),
            Some(MenuKind::AppPicker(slot)) => self.app_picker_action(slot, action),
            Some(MenuKind::Combo(which)) => {
                if let Action::Choose(i) = action {
                    self.choose(which, i);
                }
            }
            Some(MenuKind::Crumbs(places)) => {
                if let Action::Crumb(i) = action {
                    if let Some(p) = places.get(i) {
                        self.explorer_crumb(p.clone());
                    }
                }
            }
            _ => self.run_action(action),
        }
    }

    /// A colour swatch in the open menu was picked.
    pub(super) fn activate_swatch(&mut self, i: usize, k: usize) {
        let Some(action) = self.menu.as_ref().and_then(|(_, m)| m.swatch_action(i, k)) else { return };
        // A stepper's minus or plus: the menu stays, showing the new value.
        if self.menu.as_ref().is_some_and(|(_, m)| m.is_stepper(i)) {
            let Some(kind) = self.menu.as_ref().map(|(k, _)| k.clone()) else { return };
            self.run_explorer_action(action, kind.clone());
            let entries = match kind {
                MenuKind::SideHeader(sec) => Some(self.section_entries(sec)),
                _ => None,
            };
            if let Some(entries) = entries {
                if let Some((_, m)) = self.menu.as_mut() {
                    m.entries = entries;
                }
            }
            self.invalidate();
            return;
        }
        let kind = self.retire_menu();
        self.invalidate();
        if let Some(kind) = kind {
            self.run_explorer_action(action, kind);
        }
    }

    pub(super) fn run_action(&mut self, a: Action) {
        match a {
            Action::CopyPath => self.copy_path(),
            Action::CopyImage => self.copy_image(),
            Action::CopyText => {
                self.copy_doc_text();
            }
            Action::FindInDocument => self.open_doc_find(),
            Action::ArchiveWindow => self.open_in_archive_window(),
            Action::TogglePageMap => self.toggle_page_map(),
            Action::RotateRight => self.rotate_preview(true),
            Action::RotateLeft => self.rotate_preview(false),
            Action::Delete => self.confirm_delete(false),
            Action::Wallpaper => self.set_wallpaper(),
            Action::Edit => self.begin_edit(),
            Action::Convert(t) => {
                if let Some(p) = self.target_path() {
                    self.convert_files(vec![p], t);
                }
            }
            Action::PasteEdits(_) => {
                // (From an explorer window's preview, in a Looker View window.)
                if let (true, Some(p)) = (self.can_edit(), self.current_path().map(Path::to_path_buf)) {
                    self.edit_file(p, true);
                }
            }
            Action::Reveal => self.reveal(),
            Action::OpenWith(i) => {
                if let Some(p) = self.target_path() {
                    self.open_with(i as usize, &[p]);
                }
            }
            Action::FileTypes => {
                if let Some(p) = self.target_path() {
                    self.open_file_types(&p);
                }
            }
            Action::BrowseApp => {}
            Action::ChooseApp => {
                if let Some(p) = self.target_path() {
                    self.choose_app(&p);
                }
            }
            Action::Share => {
                if let Some(p) = self.target_path() {
                    self.share(vec![p]);
                }
            }
            Action::Print => self.print_current(),
            Action::SortField(f) => self.set_sort(Sort { field: f, ..self.viewer_sort() }),
            Action::SortDescending(d) => self.set_sort(Sort { descending: d, ..self.viewer_sort() }),
            Action::Rename => self.begin_rename(false),
            Action::ToggleInfo => self.toggle_info(),
            Action::HideUi => self.set_clean(!self.clean_view),
            Action::ToggleExplorer => self.toggle_explorer(),
            Action::ToggleCheckerboard => {
                let video = self.video_shown();
                let s = &mut self.settings;
                if video { s.checkerboard_video = !s.checkerboard_video } else { s.checkerboard = !s.checkerboard }
                settings::save(&self.settings);
                self.invalidate();
            }
            Action::ToggleStrip => self.toggle_strip(),
            Action::ToggleStripFill => {
                self.settings.strip_fill = !self.settings.strip_fill;
                settings::save(&self.settings);
                self.invalidate();
            }
            Action::AudioTrack(s) => self.set_audio_track(s),
            Action::VideoTrack(s) => self.set_video_track(s),
            Action::ToggleVideoLoop => self.toggle_video_loop(),
            Action::VideoStep(on) => self.step_video(on),
            Action::AudioGraph(i) => self.toggle_audio_graph(i),
            Action::Chapter(i) => self.go_to_chapter(i),
            Action::TogglePassthrough => self.toggle_passthrough(),
            Action::SubOff => self.set_subtitles(crate::subs::Choice::Off),
            Action::SubStream(s) => self.set_subtitles(crate::subs::Choice::Stream(s)),
            Action::SubFile(i) => {
                if let Some(p) = self.video.as_ref().and_then(|v| v.subs.sidecars.get(i)).map(|s| s.path.clone()) {
                    self.set_subtitles(crate::subs::Choice::File(p));
                }
            }
            Action::SubAdd => self.add_subtitle_file(),
            Action::SubDelay(d) => self.subtitle_delay(d),
            Action::SubStyle(i) => self.pick_subtitle_style(i),
            Action::SubStyles => self.open_sub_styles(),
            Action::OpenSettings => {
                if !self.page_open() {
                    self.open_page();
                }
            }
            Action::NewExplorerWindow => self.new_window(None),
            Action::NewViewerWindow => self.new_viewer_window(),
            Action::CommandPalette => self.open_palette(),
            _ => {}
        }
    }

    /// The toolbar's Sort menu: kept for the viewer's folder (`set_viewer_sort`).
    pub(super) fn set_sort(&mut self, sort: Sort) {
        self.set_viewer_sort(sort);
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(super) enum MenuKind {
    Context,
    /// The thumbnail strip's.
    Strip,
    /// The explorer's Layout button.
    Layout,
    /// Its Sort button.
    ListSort,
    /// The arrow beside the Inspector's button.
    InspectorSide,
    /// An archive's rows or list, and its window's Add.
    Archive,
    ArchiveAdd,
    /// The folders visited in an archive; the folders one of its path's drop-downs lists.
    ArchiveHistory,
    ArchiveCrumbs(Hit, Vec<String>),
    Sort,
    /// The toolbar's ⋯: the right-click menu without what the toolbar already has.
    More,
    /// The explorer's: a row's menu (on these paths), the list's, a sidebar row's, a crumb's folders, History,
    /// and the folders/files grouping.
    Rows(Vec<PathBuf>),
    ExplorerBg,
    /// The command row's New drop-down.
    NewItem,
    Side(crate::explorer::Place),
    /// A sidebar section's heading.
    SideHeader(crate::explorer::SideSection),
    /// The filter box's funnel.
    FilterMenu,
    History,
    /// A column header's menu (its own column, wherever it is by now).
    Columns(crate::explorer::ColKind),
    /// An archive's.
    ArchiveColumns(crate::explorer::ColKind),
    /// Column view's edge menu, for the column at this index.
    ColumnEdge(usize),
    /// An explorer tab's menu, for the tab at this index.
    Tab(usize),
    /// The breadcrumb overflow, holding these places.
    Crumbs(Vec<crate::explorer::Place>),
    /// A Settings drop-down.
    Combo(page::Setting),
    /// A File types drop-down, and its "Choose an app…" list.
    Opener(crate::filetypes::Slot),
    AppPicker(crate::filetypes::Slot),
    /// A recent file on the home page.
    Recent(PathBuf),
    /// A preset's row in a preset page's sidebar, by its place in the list.
    PresetRow(super::presets::PresetList, usize),
    /// The video bar's Settings menu: speed, loop and Timecode/Frames.
    VideoSettings,
    /// The menu off the video bar's times: Timecode or Frames.
    VideoTime,
    /// The menus off its speed and subtitles buttons.
    VideoSpeed,
    VideoSubs,
    /// A right-drag's drop: Copy here, Move here, Create shortcuts here (`explorer::PendingDrop`).
    DropHere,
    /// The text editor's right-click menu.
    Text,
    /// The text editor's menu bar: File, Edit or View.
    TextBar(u8),
    /// The text editor's foot: its encodings (0) or line endings (1).
    TextFoot(u8),
    /// The info card's, for the property at this place in `info_blocks` (None: the card around them).
    Info(Option<usize>),
    /// The info card's "+ Add a field".
    InfoAdd,
    /// The title bar's icon and wordmark.
    Logo,
}

/// Which row of drop-down buttons `h` belongs to, if it opens a drop-down. While one of a row's drop-downs is
/// open, hovering another button of the row opens that one instead, as a menu bar does (the
/// text editor's File/Edit/View did; every row of drop-downs should).
fn menu_bar_of(h: Hit) -> Option<u8> {
    match h {
        Hit::ExplorerHistory | Hit::ExplorerLayout | Hit::ExplorerSort => Some(0),
        Hit::CrumbMore | Hit::CrumbChevron(_) => Some(1),
        Hit::VideoSettings | Hit::VideoTime | Hit::VideoSpeed | Hit::VideoSubs => Some(2),
        Hit::TextMenuBar(_) => Some(3),
        Hit::TextFoot(0 | 1) => Some(4),
        _ => None,
    }
}

impl App {
    /// The button whose drop-down is open now: the open menu's, or the breadcrumb chevron whose folder popup is.
    fn open_menu_button(&self) -> Option<Hit> {
        if let Some((kind, _)) = &self.menu {
            return match kind {
                MenuKind::History => Some(Hit::ExplorerHistory),
                MenuKind::Layout => Some(Hit::ExplorerLayout),
                MenuKind::ListSort => Some(Hit::ExplorerSort),
                MenuKind::InspectorSide => Some(Hit::InspectorSide),
                MenuKind::NewItem => Some(Hit::ExplorerCommand(0)),
                MenuKind::ArchiveAdd => Some(Hit::ArchiveTool(super::archive::ADD)),
                MenuKind::Logo => Some(Hit::TitleLogo),
                MenuKind::Crumbs(_) => Some(Hit::CrumbMore),
                MenuKind::VideoSettings => Some(Hit::VideoSettings),
                MenuKind::VideoTime => Some(Hit::VideoTime),
                MenuKind::VideoSpeed => Some(Hit::VideoSpeed),
                MenuKind::VideoSubs => Some(Hit::VideoSubs),
                MenuKind::TextBar(k) => Some(Hit::TextMenuBar(*k)),
                MenuKind::TextFoot(i) => Some(Hit::TextFoot(*i)),
                _ => None,
            };
        }
        // A chevron opens the folder popup of the crumb after it.
        self.explorer.path_edit.as_ref().and_then(|p| p.crumb).filter(|&c| c > 0).map(|c| Hit::CrumbChevron(c - 1))
    }

    /// The pointer moved onto another button of the row whose drop-down is open: open that one's.
    pub(super) fn menu_bar_hover(&mut self) {
        let Some(h) = self.hover else { return };
        let Some(bar) = menu_bar_of(h) else { return };
        let Some(open) = self.open_menu_button() else { return };
        if open == h || menu_bar_of(open) != Some(bar) {
            return;
        }
        let Some(r) = self.hits.rect_of(h) else { return };
        match h {
            Hit::ExplorerHistory => self.explorer_history_menu(r),
            Hit::ExplorerLayout => self.explorer_layout_menu(r),
            Hit::ExplorerSort => self.explorer_sort_menu(r),
            Hit::CrumbMore => {
                self.close_popup();
                self.open_crumb_menu();
            }
            Hit::CrumbChevron(i) => self.crumb_popup(i + 1, r),
            Hit::VideoSettings | Hit::VideoTime | Hit::VideoSpeed | Hit::VideoSubs => self.video_bar_click(h),
            Hit::TextMenuBar(k) => self.text_menubar_click(k),
            Hit::TextFoot(i) => self.text_foot_click(i),
            _ => {}
        }
        self.invalidate();
    }
}

impl App {
    /// The title bar's icon and wordmark: Looker's menu (Settings, for now), under it.
    pub(super) fn logo_menu(&mut self, anchor: D2D_RECT_F) {
        if matches!(self.menu, Some((MenuKind::Logo, _))) {
            self.close_menu();
            return;
        }
        let entries = self.logo_entries();
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::Logo, Menu::below(g, entries, anchor, self.menu_bounds_at(anchor))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// Looker's menu's entries (the command palette lists them too).
    pub(super) fn logo_entries(&self) -> Vec<Entry<Action>> {
        vec![
            item(Action::NewExplorerWindow, 0xF81F, "New Explorer window", accel(Cmd::NewWindow), true),
            item(Action::NewViewerWindow, 0xE91B, "New Viewer window", None, true),
            Entry::Separator,
            item(Action::CommandPalette, 0xE721, "Command palette", accel(Cmd::Palette), true),
            item(Action::OpenSettings, 0xE713, "Settings", accel(Cmd::Settings), true),
        ]
    }
}
