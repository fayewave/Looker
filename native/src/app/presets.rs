//! Named presets down the left of a page, the rest of the page the picked one's settings (the
//! batch rename page as the Subtitle styles page, on one system so both can be tweaked together). `PresetList` says
//! whose list: the Subtitle styles (`substyle.rs`, in the Settings card as its `Mode::Styles`: a floating panel
//! again since 3.1.149.0) or the batch rename presets (`batchrename.rs`, its own window). Shared here: the batch
//! rename window's frame (its title row with Windows' buttons), the sidebar (a row per preset, dragged to sort, right-click: Rename,
//! Duplicate, Delete; New under them), the head (the name, Rename/Duplicate/Delete, Close), the footer's unsaved
//! changes (Discard, Save), and the Save/Discard/Cancel question before leaving unsaved changes. What differs per
//! list (where the presets live, what a draft is, what New starts from) is in the `preset_*` primitives below.

use super::*;

/// Whose presets.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum PresetList {
    SubStyles,
    Rename,
}

/// The buttons and row menu items (`Hit::PresetAct`, `menus::Action::PresetAct`).
pub(super) mod act {
    pub const NEW: u8 = 0;
    pub const RENAME: u8 = 1;
    pub const DUPLICATE: u8 = 2;
    pub const DELETE: u8 = 3;
    pub const SAVE: u8 = 4;
    pub const DISCARD: u8 = 5;
    /// Subtitle styles' row menu: Use as default (Settings > Video and audio's Default subtitle style).
    pub const DEFAULT: u8 = 6;
    pub const CLOSE: u8 = 7;
}

/// What waits on the Save / Discard / Cancel question about unsaved changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Pending {
    Close,
    /// The window's own close.
    CloseWindow,
    Pick(usize),
    New,
    Duplicate,
}

pub(super) const SIDEBAR_W: f32 = 210.0;
/// The footer's height while it shows.
pub(super) const FOOTER_H: f32 = 60.0;
/// The picked preset's column, centred in the room right of the sidebar.
const COLUMN_MAX: f32 = 980.0;
/// The size the page grows from (and shrinks back to), about the window's middle.
const FROM: f32 = 0.94;
pub(super) const PANE_LEFT: f32 = 28.0;
pub(super) const PANE_RIGHT: f32 = 24.0;

/// A preset's row held in the sidebar (drag to sort): whose list, which, where the press was,
/// where the pointer is, and whether it has moved far enough to be a drag.
#[derive(Clone, Copy, Debug)]
pub(super) struct PresetDrag {
    list: PresetList,
    from: usize,
    y0: f32,
    y: f32,
    active: bool,
}

impl PresetDrag {
    /// The place in the list it would go to now, of `n`.
    fn target(&self, n: usize) -> usize {
        let step = crate::gfx::row(34.0);
        ((self.from as f32 + (self.y - self.y0) / step).round().max(0.0) as usize).min(n.saturating_sub(1))
    }
}

/// The sidebar's list of presets when there are more than fit.
#[derive(Default)]
pub(super) struct PresetScroll {
    pos: f32,
    glide: Option<crate::motion::Glide>,
    max: f32,
    /// Where the rows are, as last drawn.
    view: D2D_RECT_F,
    /// The preset last brought into view, and how many there were.
    shown: Option<(PresetList, usize, usize)>,
}

/// What's left of a row at `r` inside `view`, if anything.
fn seen(r: D2D_RECT_F, view: D2D_RECT_F) -> Option<D2D_RECT_F> {
    let r = D2D_RECT_F { top: r.top.max(view.top), bottom: r.bottom.min(view.bottom), ..r };
    (r.bottom - r.top > 1.0).then_some(r)
}

/// Where item `k` ends up when the one at `from` moves to `to`.
pub(super) fn moved_index(k: usize, from: usize, to: usize) -> usize {
    if k == from {
        return to;
    }
    let k = if k > from { k - 1 } else { k };
    if k >= to { k + 1 } else { k }
}

/// `base`, or `base 2`, `base 3`... whichever no name in `names` has (case ignored).
pub(super) fn unique_name(names: &[String], base: &str) -> String {
    let taken = |n: &str| names.iter().any(|s| s.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_default()
}

/// What `begin_preset_frame` changed, for `end_preset_frame` to put back.
pub(super) struct Frame {
    prev: windows_numerics::Matrix3x2,
}

impl App {
    // --- Per list --------------------------------------------------------------------------------------------

    fn preset_names(&self, list: PresetList) -> Vec<String> {
        match list {
            PresetList::SubStyles => self.settings.subtitle_styles.iter().map(|s| s.name.clone()).collect(),
            PresetList::Rename => self.settings.rename_presets.iter().map(|p| p.name.clone()).collect(),
        }
    }

    /// Preset `i`'s name (for screen readers).
    pub(super) fn preset_name(&self, list: PresetList, i: usize) -> Option<String> {
        match list {
            PresetList::SubStyles => self.settings.subtitle_styles.get(i).map(|s| s.name.clone()),
            PresetList::Rename => self.settings.rename_presets.get(i).map(|p| p.name.clone()),
        }
    }

    /// Where the preset of this name is now.
    pub(super) fn preset_named(&self, list: PresetList, name: &str) -> Option<usize> {
        self.preset_names(list).iter().position(|n| n == name)
    }

    fn preset_len(&self, list: PresetList) -> usize {
        match list {
            PresetList::SubStyles => self.settings.subtitle_styles.len(),
            PresetList::Rename => self.settings.rename_presets.len(),
        }
    }

    fn preset_max(list: PresetList) -> usize {
        match list {
            PresetList::SubStyles => 100,
            PresetList::Rename => crate::renamer::MAX_PRESETS,
        }
    }

    pub(super) fn preset_current(&self, list: PresetList) -> usize {
        match list {
            PresetList::SubStyles => self.settings.subtitle_style,
            PresetList::Rename => self.settings.rename_preset,
        }
    }

    /// The indexes into the list that must keep naming the same preset when it changes: the one picked first.
    fn preset_indexes(&mut self, list: PresetList) -> Vec<&mut usize> {
        let s = &mut self.settings;
        match list {
            PresetList::SubStyles => vec![&mut s.subtitle_style, &mut s.subtitle_style_default],
            PresetList::Rename => vec![&mut s.rename_preset],
        }
    }

    /// The draft differs from the saved preset.
    pub(super) fn preset_dirty(&self, list: PresetList) -> bool {
        match list {
            PresetList::SubStyles => self.style_dirty(),
            PresetList::Rename => self.rename_dirty(),
        }
    }

    fn preset_title(list: PresetList) -> &'static str {
        match list {
            PresetList::SubStyles => "Subtitle styles",
            PresetList::Rename => "Rename presets",
        }
    }

    fn preset_new_label(list: PresetList) -> &'static str {
        match list {
            PresetList::SubStyles => "New style",
            PresetList::Rename => "New preset",
        }
    }

    fn preset_noun(list: PresetList) -> &'static str {
        match list {
            PresetList::SubStyles => "style",
            PresetList::Rename => "preset",
        }
    }

    /// Its page takes input (and so its sidebar's rows their right-click).
    pub(super) fn preset_page_open(&self, list: PresetList) -> bool {
        match list {
            PresetList::SubStyles => self.styles_shown() && self.page_open(),
            PresetList::Rename => self.batch.is_some(),
        }
    }

    /// The list or a preset changed: saved, drawn again.
    fn presets_changed(&mut self) {
        settings::save(&self.settings);
        self.invalidate();
    }

    /// The picked preset's settings come in again (another picked, or one deleted): its page's content eases in.
    fn preset_switched(&mut self, list: PresetList) {
        match list {
            PresetList::SubStyles => {
                if let Some(p) = &mut self.page {
                    p.switched = std::time::Instant::now();
                }
            }
            PresetList::Rename => self.rename_switched(),
        }
    }

    /// Preset `i` picked (the question about unsaved changes already answered).
    fn preset_pick_now(&mut self, list: PresetList, i: usize) {
        if self.preset_page_open(list) && (list == PresetList::Rename || self.page_settled()) {
            self.begin_switch_fade();
        }
        match list {
            PresetList::SubStyles => {
                self.settings.subtitle_style = i;
                self.set_video_style(i);
            }
            PresetList::Rename => {
                self.settings.rename_preset = i;
                self.rename_load_preset();
            }
        }
        self.preset_switched(list);
        self.presets_changed();
    }

    fn preset_save_draft(&mut self, list: PresetList) {
        match list {
            PresetList::SubStyles => self.save_style_draft(),
            PresetList::Rename => self.save_rename_draft(),
        }
    }

    pub(super) fn preset_discard_draft(&mut self, list: PresetList) {
        match list {
            PresetList::SubStyles => self.discard_style_draft(),
            PresetList::Rename => self.discard_rename_draft(),
        }
    }

    fn preset_close_now(&mut self, list: PresetList) {
        match list {
            PresetList::SubStyles => self.close_page_now(),
            PresetList::Rename => self.close_batch(),
        }
    }

    /// Closing asks about unsaved changes first (the rename page keeps its options as the last used instead).
    fn preset_asks_on_close(list: PresetList) -> bool {
        list == PresetList::SubStyles
    }

    /// New: a style starts from Looker's (after the question about the picked one's changes); a rename preset
    /// keeps the options in the boxes, the picked preset left as it was saved.
    fn preset_new_from_draft(list: PresetList) -> bool {
        list == PresetList::Rename
    }

    // --- Shared ----------------------------------------------------------------------------------------------

    /// `then` now, or once the unsaved changes are saved or discarded (asked first). True if it can go now.
    fn preset_leave(&mut self, list: PresetList, then: Pending) -> bool {
        if !self.preset_dirty(list) {
            self.preset_discard_draft(list);
            return true;
        }
        let name = self.preset_names(list).get(self.preset_current(list)).cloned().unwrap_or_default();
        let buttons = vec![
            ui::DialogButton::new("Save", actions::Choice::Confirm),
            ui::DialogButton::new("Discard", actions::Choice::Discard),
            ui::DialogButton::new("Cancel", actions::Choice::Cancel),
        ];
        let body = format!("Your changes to this {} haven't been saved.", Self::preset_noun(list));
        self.open_dialog_ui(actions::DialogKind::PresetUnsaved(list, then), ui::Dialog::new(format!("Save changes to \u{201C}{name}\u{201D}?"), body, buttons, 0, false));
        false
    }

    /// The answer to `preset_leave`'s question.
    pub(super) fn preset_leave_answer(&mut self, list: PresetList, then: Pending, choice: actions::Choice) {
        match choice {
            actions::Choice::Cancel => return,
            actions::Choice::Confirm => self.preset_save_draft(list),
            actions::Choice::Discard => self.preset_discard_draft(list),
        }
        match then {
            Pending::Close => self.preset_close_now(list),
            Pending::CloseWindow => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Pending::Pick(i) => self.preset_row(list, i),
            Pending::New => self.preset_act(list, act::NEW),
            Pending::Duplicate => self.preset_act(list, act::DUPLICATE),
        }
    }

    /// The window is closing (`close`), or another file or folder opening, with a subtitle style changed and not saved:
    /// asked about first, as the card's own close does. True while that waits on the answer.
    pub(super) fn ask_style_close(&mut self, close: bool) -> bool {
        if !self.page.as_ref().is_some_and(|p| p.open) || !self.style_dirty() {
            return false;
        }
        self.dialog.is_some() || !self.preset_leave(PresetList::SubStyles, if close { Pending::CloseWindow } else { Pending::Close })
    }

    /// Another window saved the settings, with `old` names and picks before them: this window keeps its picks, and a
    /// preset deleted there while it's being changed here comes back, so Save doesn't write over the one that took its
    /// place.
    pub(super) fn presets_synced(&mut self, old: &Settings, style_dirty: bool, rename_dirty: bool) {
        let names = |s: &Settings| (s.subtitle_styles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), s.rename_presets.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
        let ((was_s, was_r), (now_s, now_r)) = (names(old), names(&self.settings));
        let mut back = false;
        if style_dirty && Settings::pick_after(&was_s, old.subtitle_style, &now_s).is_none() {
            let at = old.subtitle_style.min(now_s.len());
            let s = &mut self.settings;
            s.subtitle_styles.insert(at, old.subtitle_styles[old.subtitle_style].clone());
            s.subtitle_style = at;
            s.subtitle_style_default += (s.subtitle_style_default >= at) as usize;
            back = true;
        }
        if self.batch.is_some() {
            match Settings::pick_after(&was_r, old.rename_preset, &now_r) {
                Some(i) => self.settings.rename_preset = i,
                None if rename_dirty => {
                    let at = old.rename_preset.min(now_r.len());
                    self.settings.rename_presets.insert(at, old.rename_presets[old.rename_preset].clone());
                    self.settings.rename_preset = at;
                    back = true;
                }
                None => {
                    self.settings.rename_preset = old.rename_preset.min(now_r.len() - 1);
                    self.rename_load_preset();
                }
            }
            // Its boxes held the preset as it was saved, and that changed.
            if !rename_dirty {
                self.discard_rename_draft();
            }
        }
        if back {
            self.presets_changed();
        }
    }

    /// Close (its button, Escape, a press outside): asked first if it asks.
    pub(super) fn preset_close(&mut self, list: PresetList) {
        if !Self::preset_asks_on_close(list) || self.preset_leave(list, Pending::Close) {
            self.preset_close_now(list);
        }
    }

    /// A row clicked: that preset picked.
    pub(super) fn preset_row(&mut self, list: PresetList, i: usize) {
        if i < self.preset_len(list) && i != self.preset_current(list) {
            if !self.preset_leave(list, Pending::Pick(i)) {
                return;
            }
            self.preset_pick_now(list, i);
        }
    }

    pub(super) fn preset_row_press(&mut self, list: PresetList, i: usize, y: f32) {
        self.preset_drag = Some(PresetDrag { list, from: i, y0: y, y, active: false });
    }

    pub(super) fn preset_row_drag_to(&mut self, y: f32) {
        let Some(d) = self.preset_drag.as_mut() else { return };
        d.y = y;
        if !d.active && (y - d.y0).abs() > 4.0 {
            d.active = true;
            self.hide_tooltip();
        }
        self.invalidate();
    }

    /// The held row let go: moved to where it was dragged (true), or a click (false).
    pub(super) fn preset_row_release(&mut self) -> bool {
        let Some(d) = self.preset_drag.take() else { return false };
        if !d.active {
            return false;
        }
        let n = self.preset_len(d.list);
        let to = d.target(n);
        if d.from < n && to != d.from {
            let s = &mut self.settings;
            match d.list {
                PresetList::SubStyles => {
                    let x = s.subtitle_styles.remove(d.from);
                    s.subtitle_styles.insert(to, x);
                }
                PresetList::Rename => {
                    let x = s.rename_presets.remove(d.from);
                    s.rename_presets.insert(to, x);
                }
            }
            for k in self.preset_indexes(d.list) {
                *k = moved_index(*k, d.from, to);
            }
            self.presets_changed();
        }
        self.invalidate();
        true
    }

    /// A preset row's right-click menu.
    pub(super) fn open_preset_row_menu(&mut self, list: PresetList, i: usize, x: f32, y: f32) {
        use menus::{Action, item};
        let n = self.preset_len(list);
        if i >= n {
            return;
        }
        let mut entries = vec![
            item(Action::PresetAct(act::RENAME), 0xE8AC, "Rename", None, true),
            item(Action::PresetAct(act::DUPLICATE), 0xE8C8, "Duplicate", None, n < Self::preset_max(list)),
            item(Action::PresetAct(act::DELETE), 0xE74D, "Delete", None, n > 1),
        ];
        if list == PresetList::SubStyles {
            entries.push(ui::Entry::Separator);
            entries.push(menus::check(Action::PresetAct(act::DEFAULT), "Use as default", i == self.settings.subtitle_style_default));
        }
        self.show_menu(menus::MenuKind::PresetRow(list, i), entries, x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    /// The row menu's pick for preset `i` (it needn't be the one picked in the sidebar).
    pub(super) fn preset_row_act(&mut self, list: PresetList, i: usize, a: u8) {
        if i >= self.preset_len(list) {
            return;
        }
        match a {
            act::RENAME => self.rename_preset(list, i),
            act::DUPLICATE => self.duplicate_preset(list, i),
            act::DELETE => self.ask_delete_preset(list, i),
            act::DEFAULT if list == PresetList::SubStyles => {
                self.settings.subtitle_style_default = i;
                self.presets_changed();
                let name = self.settings.subtitle_styles[i].name.clone();
                self.show_toast(&format!("Default subtitle style: {name}"), true);
            }
            _ => {}
        }
    }

    /// A copy of preset `i` (as saved) under it, picked unless the one picked has unsaved changes.
    fn duplicate_preset(&mut self, list: PresetList, i: usize) {
        let keep = self.preset_dirty(list);
        let n = self.preset_len(list);
        if n >= Self::preset_max(list) || i >= n {
            return;
        }
        let names = self.preset_names(list);
        let name = unique_name(&names, &format!("{} copy", names[i]));
        let at = i + 1;
        let s = &mut self.settings;
        match list {
            PresetList::SubStyles => {
                let mut copy = s.subtitle_styles[i].clone();
                copy.name = name;
                s.subtitle_styles.insert(at, copy);
            }
            PresetList::Rename => {
                let mut copy = s.rename_presets[i].clone();
                copy.name = name;
                s.rename_presets.insert(at, copy);
            }
        }
        for (k, idx) in self.preset_indexes(list).into_iter().enumerate() {
            // The picked one moves to the copy unless it has unsaved changes; the others keep naming theirs.
            if *idx >= at && (k > 0 || keep) {
                *idx += 1;
            }
        }
        if keep {
            self.presets_changed();
        } else {
            self.preset_discard_draft(list);
            self.preset_pick_now(list, at);
        }
    }

    fn ask_delete_preset(&mut self, list: PresetList, i: usize) {
        let names = self.preset_names(list);
        if names.len() < 2 || i >= names.len() {
            return;
        }
        let buttons = vec![ui::DialogButton::serious("Delete", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        let body = match list {
            PresetList::SubStyles if i == self.settings.subtitle_style_default => format!("It's the default style: the style {} it in the list becomes the default.", if i == 0 { "below" } else { "above" }),
            PresetList::SubStyles => "Videos that use it go back to the default style.".to_string(),
            PresetList::Rename => String::new(),
        };
        self.open_dialog_ui(actions::DialogKind::DeletePreset(list, names[i].clone()), ui::Dialog::new(format!("Delete \u{201C}{}\u{201D}?", names[i]), body, buttons, 1, false));
    }

    /// A button on the page (`act`), for the picked preset.
    pub(super) fn preset_act(&mut self, list: PresetList, a: u8) {
        let from_draft = a == act::NEW && Self::preset_new_from_draft(list);
        let leaving = match a {
            act::NEW if !from_draft => Some(Pending::New),
            act::DUPLICATE => Some(Pending::Duplicate),
            _ => None,
        };
        if let Some(then) = leaving {
            if !self.preset_leave(list, then) {
                return;
            }
        }
        let i = self.preset_current(list);
        match a {
            act::SAVE => self.preset_save_draft(list),
            act::DISCARD => self.preset_discard_draft(list),
            act::CLOSE => self.preset_close(list),
            act::NEW if self.preset_len(list) < Self::preset_max(list) => {
                let name = unique_name(&self.preset_names(list), Self::preset_new_label(list));
                let s = &mut self.settings;
                match list {
                    PresetList::SubStyles => s.subtitle_styles.push(crate::substyle::SubStyle::named(&name)),
                    PresetList::Rename => {
                        let opts = self.batch.as_ref().map(|b| b.options()).unwrap_or_default();
                        s.rename_presets.push(crate::renamer::Preset { name, opts });
                    }
                }
                let at = self.preset_len(list) - 1;
                self.preset_pick_now(list, at);
                self.rename_preset(list, at);
            }
            act::DUPLICATE => self.duplicate_preset(list, i),
            act::RENAME => self.rename_preset(list, i),
            act::DELETE => self.ask_delete_preset(list, i),
            _ => {}
        }
    }

    fn rename_preset(&mut self, list: PresetList, i: usize) {
        let Some(name) = self.preset_names(list).get(i).cloned() else { return };
        let mut edit = crate::textedit::TextEdit::new(&name);
        edit.select_all();
        let buttons = vec![ui::DialogButton::new("Rename", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        let title = format!("Rename {}", Self::preset_noun(list));
        let d = ui::Dialog::new(title, String::new(), buttons, 0, true).with_field(ui::TextField::new(edit));
        self.open_dialog_ui(actions::DialogKind::RenamePreset(list, name), d);
    }

    /// The rename dialog's name, for preset `i`.
    pub(super) fn preset_renamed(&mut self, list: PresetList, i: usize, name: &str) {
        let name = name.trim().replace(['\t', '\n', '\r'], " ");
        let names = self.preset_names(list);
        if name.is_empty() || i >= names.len() {
            return;
        }
        let others: Vec<String> = names.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, n)| n.clone()).collect();
        let name = unique_name(&others, &name);
        match list {
            PresetList::SubStyles => {
                let old = std::mem::replace(&mut self.settings.subtitle_styles[i].name, name.clone());
                self.video_style_renamed(&old, &name);
                if let Some(d) = self.page.as_mut().and_then(|p| p.draft.as_mut()).filter(|_| i == self.settings.subtitle_style) {
                    d.name = name;
                }
            }
            PresetList::Rename => self.settings.rename_presets[i].name = name,
        }
        self.presets_changed();
    }

    pub(super) fn preset_deleted(&mut self, list: PresetList, i: usize) {
        let n = self.preset_len(list);
        if n < 2 || i >= n {
            return;
        }
        // The one picked goes: its draft with it, the one above picked. Another: the picked one stays picked.
        let picked = self.preset_current(list) == i;
        match list {
            PresetList::SubStyles => {
                self.settings.subtitle_styles.remove(i);
            }
            PresetList::Rename => {
                self.settings.rename_presets.remove(i);
            }
        }
        let last = n - 2;
        for k in self.preset_indexes(list) {
            *k = if *k > i { *k - 1 } else if *k == i { i.saturating_sub(1) } else { *k }.min(last);
        }
        if picked {
            // (A video in a style that's gone goes to the default one, as the question said.)
            let now = if list == PresetList::SubStyles { self.settings.subtitle_style_default } else { self.preset_current(list) };
            self.preset_discard_draft(list);
            self.preset_pick_now(list, now);
        } else {
            self.presets_changed();
        }
    }

    /// Tooltips for the page's buttons.
    pub(super) fn preset_tooltip(list: PresetList, a: u8) -> Option<&'static str> {
        Some(match (list, a) {
            (_, act::RENAME) => "Rename",
            (_, act::DUPLICATE) => "Duplicate",
            (_, act::DELETE) => "Delete",
            (_, act::CLOSE) => "Close",
            (PresetList::SubStyles, act::NEW) => "A new style, starting from Looker's",
            (PresetList::Rename, act::NEW) => "Save the options as a new preset",
            (PresetList::SubStyles, act::SAVE) => "Keep the changes to this style",
            (PresetList::Rename, act::SAVE) => "Keep the changes to this preset",
            (PresetList::SubStyles, act::DISCARD) => "Put the style back as it was saved",
            (PresetList::Rename, act::DISCARD) => "Put the preset's options back",
            _ => return None,
        })
    }

    // --- Drawing ---------------------------------------------------------------------------------------------

    /// The batch rename window's page over the whole window, `k` of the way in: the
    /// window's title row (its empty space drags the window; `surface` covers the rest, modal), the sidebar's room
    /// down the left, the column centred in the rest, no wider than `COLUMN_MAX`. Returns the sidebar's and the
    /// column's rectangles; `end_preset_frame` after drawing them.
    pub(super) fn begin_preset_frame(&mut self, g: &Gfx, k: f32, open: bool, surface: Hit, card: Hit) -> (Frame, D2D_RECT_F, D2D_RECT_F) {
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        let body = rect(0.0, TITLE_H, w, h - TITLE_H);
        if open {
            self.hits.add(surface, window);
            self.hits.add(card, body);
        }
        let t = theme::raised();
        let prev = {
            let mut m = windows_numerics::Matrix3x2::identity();
            unsafe { g.dev.dc.GetTransform(&mut m) };
            m
        };
        // In: growing from the middle as it fades in (it popped in; then not from the right); out:
        // the same way back as it fades.
        g.push_fade(k, 1.0, w / 2.0, h / 2.0);
        let s = FROM + (1.0 - FROM) * k;
        if s < 1.0 {
            let grow = windows_numerics::Matrix3x2::scale_around(s, s, windows_numerics::Vector2 { X: w / 2.0, Y: h / 2.0 });
            unsafe { g.dev.dc.SetTransform(&(grow * prev)) };
        }
        g.fill(window, rgb(t.popup));
        crate::ui::hairline_h(g, 0.0, g.snap(TITLE_H), w, t.divider);
        let side = rect(0.0, TITLE_H, SIDEBAR_W, h - TITLE_H);
        let room = (w - side.right - 1.0).max(0.0);
        let cw = room.min(COLUMN_MAX);
        let left = g.snap(side.right + 1.0 + (room - cw) / 2.0);
        let pane = rect(left, TITLE_H, cw, h - TITLE_H);
        (Frame { prev }, side, pane)
    }

    /// After the page's content: the transform back, Windows' buttons over it. The fade is still pushed (pop it).
    pub(super) fn end_preset_frame(&mut self, g: &Gfx, f: Frame) {
        let t = theme::raised();
        unsafe { g.dev.dc.SetTransform(&f.prev) };
        self.draw_captions(g, t.text, t.placeholder, t.ink);
    }

    /// The wheel over the sidebar's presets scrolls them. False when it isn't over them or they all fit.
    pub(super) fn preset_wheel(&mut self, x: f32, y: f32, notches: f32) -> bool {
        let up = self.batch.is_some() || (self.styles_shown() && self.page_open());
        let s = &mut self.preset_scroll;
        if !up || s.max <= 0.0 || !ui::contains(&s.view, x, y) {
            return false;
        }
        crate::motion::glide_by(&mut s.glide, &mut s.pos, notches * crate::gfx::row(34.0) * explorer::WHEEL_ITEMS, s.max);
        self.hide_tooltip();
        self.invalidate();
        true
    }

    /// The presets' scroll this frame, `n` of them and New in `view`. The one picked comes into view when another is or
    /// the list changes, and a row held near an edge scrolls the rest under it. True while it moves.
    fn step_preset_scroll(&mut self, list: PresetList, n: usize, view: D2D_RECT_F) -> bool {
        let (item_h, view_h) = (crate::gfx::row(34.0), view.bottom - view.top);
        let current = self.preset_current(list);
        let s = &mut self.preset_scroll;
        s.view = view;
        s.max = ((n + 1) as f32 * item_h - view_h).max(0.0);
        let before = s.pos;
        let mut moving = crate::motion::glide_step(&mut s.glide, &mut s.pos);
        if s.shown != Some((list, current, n)) {
            s.shown = Some((list, current, n));
            s.glide = None;
            let row = current as f32 * item_h;
            // (The last one with New under it.)
            let below = if current + 1 == n { 2.0 } else { 1.0 };
            s.pos = s.pos.max(row + below * item_h - view_h).min(row);
        }
        let drag = self.preset_drag.as_mut().filter(|d| d.list == list && d.active);
        if let Some(d) = &drag {
            let by = if d.y > view.bottom - 12.0 { 5.0 } else if d.y < view.top + 12.0 { -5.0 } else { 0.0 };
            s.pos += by;
            moving |= by != 0.0 && s.pos > 0.0 && s.pos < s.max;
        }
        s.pos = s.pos.clamp(0.0, s.max);
        if let Some(d) = drag {
            d.y0 -= s.pos - before; // (the row stays under the pointer)
        }
        moving
    }

    /// The presets down the left. True while they scroll.
    pub(super) fn draw_preset_sidebar(&mut self, g: &Gfx, list: PresetList, side: D2D_RECT_F, open: bool) -> bool {
        let t = theme::raised();
        // (On Settings' card the sidebar has a shade of its own instead.)
        if list != PresetList::SubStyles {
            g.fill(rect(side.right, side.top + 1.0, g.px(), side.bottom - side.top - 2.0), rgb(t.divider));
        }
        let down = if list == PresetList::SubStyles { 24.0 } else { 18.0 };
        g.text(&wide(Self::preset_title(list)), &g.fonts.page_title, rect(side.left + 22.0, side.top + down, SIDEBAR_W - 34.0, 28.0), rgb(t.text), Align::Left);
        let item_h = crate::gfx::row(34.0);
        let top = side.top + 64.0;
        let current = self.preset_current(list);
        let n = self.preset_len(list);
        let max = Self::preset_max(list);
        let dirty = self.preset_dirty(list);
        let view = rect(side.left, top, SIDEBAR_W, (side.bottom - top - 8.0).max(0.0));
        let moving = self.step_preset_scroll(list, n, view);
        let (pos, max_pos) = (self.preset_scroll.pos, self.preset_scroll.max);
        // A row dragged: the others close up and open a place where it would land; it follows the pointer, raised.
        let drag = self.preset_drag.filter(|d| d.list == list && d.active && d.from < n);
        let order: Vec<usize> = match drag {
            Some(d) => {
                let mut o: Vec<usize> = (0..n).filter(|&k| k != d.from).collect();
                o.insert(d.target(n).min(o.len()), d.from);
                o
            }
            None => (0..n).collect(),
        };
        g.push_clip(view);
        for slot in 0..=n {
            let r = rect(side.left + 12.0, top + slot as f32 * item_h - pos, SIDEBAR_W - 24.0, item_h);
            let Some(in_view) = seen(r, view) else { continue };
            let i = order.get(slot).copied();
            if drag.is_some_and(|d| Some(d.from) == i) {
                continue;
            }
            let id = match i {
                Some(i) => Hit::PresetRow(list, i as u8),
                None => Hit::PresetAct(list, act::NEW),
            };
            let enabled = open && (i.is_some() || n < max);
            if enabled {
                self.hits.add(id, in_view);
            }
            if let Some(i) = i {
                self.a11y_mark(id, super::a11y::Mark::Selected(i == current));
            }
            let on = i.map_or(0.0, |i| self.fades.get(Hit::PresetRowOn(list, i as u8), i == current));
            let hov = if drag.is_some() { 0.0 } else { self.state(id, enabled).hover };
            self.draw_preset_row(g, list, r, i, on, hov, dirty);
        }
        g.pop_clip();
        if max_pos > 0.0 {
            let view_h = view.bottom - view.top;
            let th = (view_h * view_h / (view_h + max_pos)).max(24.0);
            ui::scroll_thumb(g, rect(side.right - 3.0 - ui::SCROLL_W, top + pos / max_pos * (view_h - th), ui::SCROLL_W, th), 0.0);
        }
        if let Some(d) = self.preset_drag.filter(|_| drag.is_some()) {
            let last = (top + (n as f32 - 0.5) * item_h - pos).min(view.bottom - item_h / 2.0).max(top);
            let y = (top + d.from as f32 * item_h - pos + d.y - d.y0).clamp(top - item_h / 2.0, last);
            let r = rect(side.left + 12.0, y, SIDEBAR_W - 24.0, item_h);
            ui::shadow(g, r, ui::CONTROL_R);
            g.fill_round(r, ui::CONTROL_R, rgb(t.popup));
            ui::stroke(g, r, ui::CONTROL_R, rgb(t.divider));
            let on = if d.from == current { 1.0 } else { 0.0 };
            self.draw_preset_row(g, list, r, Some(d.from), on, 1.0, dirty);
        }
        moving
    }

    /// One row of the sidebar at `r`: preset `i` (its mark and name; None: New), lit `on` and hovered `hov`.
    #[allow(clippy::too_many_arguments)]
    fn draw_preset_row(&self, g: &Gfx, list: PresetList, r: D2D_RECT_F, i: Option<usize>, on: f32, hov: f32, dirty: bool) {
        let t = theme::raised();
        let item_h = r.bottom - r.top;
        if hov > 0.0 && on < 1.0 {
            g.fill_round(r, ui::CONTROL_R, ui::ghost_fill(t, hov * (1.0 - on)));
        }
        if on > 0.0 {
            let c = ui::current_fill(t);
            g.fill_round(r, ui::CONTROL_R, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: c.a * on, ..c });
        }
        let fg = theme::mix(t.label, t.text, on.max(hov));
        let Some(i) = i else {
            g.text(&[0xE710], &g.fonts.small_icons, rect(r.left + 6.0, r.top, 24.0, item_h), fg, Align::Center);
            g.text(&wide(Self::preset_new_label(list)), &g.fonts.body, rect(r.left + 38.0, r.top, r.right - r.left - 42.0, item_h), fg, Align::Left);
            return;
        };
        let current = i == self.preset_current(list);
        let name = match list {
            PresetList::SubStyles => {
                self.draw_style_swatch(g, r, i, current);
                self.settings.subtitle_styles[i].name.as_str()
            }
            PresetList::Rename => {
                g.text(&[0xE8AC], &g.fonts.small_icons, rect(r.left + 6.0, r.top, 24.0, item_h), fg, Align::Center);
                self.settings.rename_presets[i].name.as_str()
            }
        };
        g.text(&wide(name), &g.fonts.body, rect(r.left + 38.0, r.top, r.right - r.left - 56.0, item_h), fg, Align::Left);
        // Unsaved changes, marked where they are.
        if current && dirty {
            g.fill_round(rect(r.right - 16.0, r.top + (item_h - 7.0) / 2.0, 7.0, 7.0), 3.5, rgb(t.accent));
        }
    }

    /// The column's head at `head`: the picked preset's name, then Rename, Duplicate, Delete and Close. (No Close
    /// in a batch rename window: Windows' own close button is just above.)
    pub(super) fn draw_preset_head(&mut self, g: &Gfx, list: PresetList, head: D2D_RECT_F, open: bool) {
        let t = theme::raised();
        let count = self.preset_len(list);
        let name = self.preset_names(list).get(self.preset_current(list)).cloned().unwrap_or_default();
        let mut bx = head.right;
        let closes = self.rename_owner.is_none();
        let buttons = [(act::CLOSE, 0xE8BB, true), (act::DELETE, 0xE74D, count > 1), (act::DUPLICATE, 0xE8C8, count < Self::preset_max(list)), (act::RENAME, 0xE8AC, true)];
        for (k, (a, glyph, enabled)) in buttons.into_iter().enumerate().filter(|(k, _)| closes || *k > 0) {
            bx -= 30.0;
            if k == 1 && closes {
                bx -= 10.0; // a gap between the preset's buttons and Close
            }
            let id = Hit::PresetAct(list, a);
            let b = rect(bx, head.top, 30.0, 28.0);
            if open && enabled {
                self.hits.add(id, b);
            }
            let st = self.state(id, open && enabled);
            let fg = ui::button_frame(g, b, ui::Kind::Subtle, &st);
            let fg = if enabled { fg } else { rgb(t.placeholder) };
            g.text(&[glyph], &g.fonts.small_icons, b, fg, Align::Center);
        }
        g.text(&wide(&name), &g.fonts.page_title, rect(head.left, head.top, (bx - head.left - 8.0).max(0.0), head.bottom - head.top), rgb(t.text), Align::Left);
    }

    /// "Unsaved changes" with Discard and Save in the footer's row `row`, `f` of the way in (`PresetFooter`'s fade):
    /// the buttons at the row's right end, or (`beside`) just after the words. Returns the room it took from the left.
    pub(super) fn draw_preset_unsaved(&mut self, g: &Gfx, list: PresetList, row: D2D_RECT_F, f: f32, beside: bool, open: bool) -> f32 {
        let t = theme::raised();
        if f <= 0.0 {
            return 0.0;
        }
        let dirty = self.preset_dirty(list);
        g.push_fade(f, 1.0, 0.0, 0.0);
        let words = "Unsaved changes";
        let words_w = g.measure(&wide(words), &g.fonts.body).ceil();
        // A narrow page has no room for the words beside the two buttons.
        if beside || row.right - row.left >= words_w + 16.0 + 208.0 {
            g.text(&wide(words), &g.fonts.body, row, rgb(t.label), Align::Left);
        }
        let (save, discard) = if beside {
            let discard = rect(g.snap(row.left + words_w + 16.0), g.snap(row.top), 100.0, 30.0);
            (rect(g.snap(discard.right + 8.0), g.snap(row.top), 100.0, 30.0), discard)
        } else {
            let save = rect(g.snap(row.right - 100.0), g.snap(row.top), 100.0, 30.0);
            (save, rect(g.snap(save.left - 8.0 - 100.0), g.snap(row.top), 100.0, 30.0))
        };
        // Beside the rename page's own Rename, its Save is a plain button: one accent button on the row.
        let save_kind = if beside { ui::Kind::Standard } else { ui::Kind::Accent };
        for (b, a, label, kind) in [(discard, act::DISCARD, "Discard", ui::Kind::Standard), (save, act::SAVE, "Save", save_kind)] {
            let id = Hit::PresetAct(list, a);
            let live = open && dirty;
            if live {
                self.hits.add(id, b);
            }
            let st = self.state(id, live);
            let fg = ui::field_button_frame(g, b, kind, &st);
            g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
        }
        g.pop_fade();
        save.right - row.left
    }
}

#[cfg(test)]
mod tests {
    use super::{moved_index, rect, seen, unique_name};

    /// Every index lands where `Vec::remove` + `insert` puts its item.
    #[test]
    fn moved_indexes_follow_the_list() {
        for n in 1..6 {
            for from in 0..n {
                for to in 0..n {
                    let mut v: Vec<usize> = (0..n).collect();
                    let x = v.remove(from);
                    v.insert(to, x);
                    for k in 0..n {
                        assert_eq!(v[moved_index(k, from, to)], k, "n {n} from {from} to {to} k {k}");
                    }
                }
            }
        }
    }

    /// A row half out of view takes clicks where it shows, one out of view none.
    #[test]
    fn rows_out_of_view_take_no_clicks() {
        let view = rect(0.0, 100.0, 200.0, 100.0);
        assert!(seen(rect(12.0, 210.0, 180.0, 34.0), view).is_none() && seen(rect(12.0, 60.0, 180.0, 34.0), view).is_none());
        let r = seen(rect(12.0, 180.0, 180.0, 34.0), view).unwrap();
        assert_eq!((r.top, r.bottom), (180.0, 200.0));
    }

    #[test]
    fn unique_names() {
        let names: Vec<String> = ["New preset", "new preset 2", "Other"].iter().map(|s| s.to_string()).collect();
        assert_eq!(unique_name(&names, "Mine"), "Mine");
        assert_eq!(unique_name(&names, "New preset"), "New preset 3");
        assert_eq!(unique_name(&names, "other"), "other 2");
    }
}
