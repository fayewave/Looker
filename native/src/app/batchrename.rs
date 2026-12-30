//! Rename with several items picked (F2, the row menu's Rename, the command row's): a window of its own beside the
//! explorer window ("so you can both look at the files and the rename panel at the same time"),
//! owned by it, so it stays over it. It follows what's picked there as it changes (`sync_rename_window`, each frame
//! the explorer window draws, sends the items when the picked set, the cursor or the listing changed), and Rename
//! leaves it open: the explorer window renames (its undo step, its toast), keeps the renamed items picked, and the
//! window shows them under their new names. Close, Escape or the window's own close button close it.
//!
//! Its page is the Subtitle styles page's (2026-12-04; `presets.rs` draws both): the presets down the left (picked, dragged
//! to sort, right-click: Rename, Duplicate, Delete; New preset keeps the options in the boxes), the picked preset's
//! column on the right: Find and Replace with boxes, Match case / Regular expression / Include extension / case
//! toggles, and every item's new name listed as it will be (`renamer::plan`), problems in the warning colour. The
//! options are a draft of the picked preset: the footer offers Discard and Save while they differ, and picking
//! another preset asks first. They're remembered as they were left (`Settings::rename_last`), so the page opens with
//! the options used last. Rename does them all on a file-op thread (two passes when one's new name is another's old
//! one, so swaps work) as one undo step (`Step::RenameMany`). (3.1.14.0; the page 3.1.143.0).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::Instant;

use super::presets::{FOOTER_H, PANE_LEFT, PANE_RIGHT, PresetList};
use super::*;
use crate::fileops::{self, Done, Origin};
use crate::motion::{self, Glide};
use crate::renamer::{self, Item, Options, Planned};
use crate::textedit::TextEdit;
use crate::theme::mix;
use crate::ui::{Kind, State, TextField};

const HEAD: f32 = 24.0;
fn row_h() -> f32 {
    26.0 + crate::gfx::row_extra().round()
}
const TOGGLE_H: f32 = 30.0;
const BUTTON_H: f32 = 30.0;

/// Explorer window to its batch rename window: the items picked now (a boxed [`Items`] in lparam).
pub(super) const WM_RENAME_ITEMS: u32 = WM_APP + 56;
/// Batch rename window to its explorer window: rename these (a boxed `Vec<(PathBuf, PathBuf)>` in lparam).
pub(super) const WM_RENAME_PAIRS: u32 = WM_APP + 57;
/// Explorer window to its batch rename window: how many were renamed (wparam) and how many couldn't be (lparam).
pub(super) const WM_RENAME_DONE: u32 = WM_APP + 58;

/// What's picked in the explorer window, and its listing's serial (the folders' names are read again when it changes).
pub(super) struct Items {
    items: Vec<Item>,
    serial: usize,
}

const HELP: &str = "Leave Find empty to replace each whole name. In Replace with, {n} counts up (1, 2, 3; {nn} 01, 02), {name} is the old name, {date} the date taken, {folder} its folder.";

pub(super) struct BatchRename {
    items: Vec<Item>,
    /// The lower-cased names in each folder the items are in (`renamer::plan`'s clashes), and the explorer
    /// listing's serial they were read for.
    existing: HashMap<String, HashSet<String>>,
    existing_serial: usize,
    /// The folders whose names have been asked for since the listing last changed (read on a thread; until they come,
    /// what was there before stands).
    asked: HashSet<String>,
    /// Find, Replace with.
    pub(super) fields: [TextField; 2],
    pub(super) focus: usize,
    /// The control the keys are on instead of a box: a toggle, a button, the picked preset's row.
    pub(super) kb: Option<Hit>,
    /// The options as they are now: a draft of the picked preset's (Find and Replace with follow the boxes).
    opts: Options,
    plan: Result<Vec<Planned>, String>,
    scroll: f32,
    glide: Option<Glide>,
    /// The list's furthest scroll, as last drawn.
    max_scroll: f32,
    /// Another preset picked: the column's content eases in.
    switched: Instant,
}

impl BatchRename {
    fn changes(&self) -> usize {
        match &self.plan {
            Ok(p) => p.iter().zip(&self.items).filter(|(p, it)| p.changed(&it.name())).count(),
            Err(_) => 0,
        }
    }

    fn problems(&self) -> usize {
        match &self.plan {
            Ok(p) => p.iter().filter(|p| p.problem.is_some()).count(),
            Err(_) => 0,
        }
    }

    fn can_rename(&self) -> bool {
        self.changes() > 0 && self.problems() == 0
    }

    fn replan(&mut self) {
        self.opts.find = self.fields[0].edit.text();
        self.opts.replace = self.fields[1].edit.text();
        self.plan = renamer::plan(&self.items, &self.opts, &self.existing);
    }

    /// The options as they are now.
    pub(super) fn options(&self) -> Options {
        self.opts.clone()
    }

    /// What's picked in the explorer window now: the new names again (the list keeps its place where it can).
    fn set_items(&mut self, items: Vec<Item>, serial: usize) {
        if serial != self.existing_serial {
            self.asked.clear();
            self.existing_serial = serial;
        }
        self.items = items;
        self.replan();
    }

    /// The folders to read the names in: those the items are in, once per listing.
    fn unread(&mut self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        for it in &self.items {
            let k = renamer::folder_key(&it.path);
            if !self.asked.contains(&k) {
                self.asked.insert(k.clone());
                out.extend(it.path.parent().map(|d| (k, d.to_path_buf())));
            }
        }
        out
    }

    /// Takes `o` (a preset picked, a draft discarded): the boxes say what it says.
    fn set_options(&mut self, o: Options) {
        self.fields = [TextField::new(TextEdit::new(&o.find)), TextField::new(TextEdit::new(&o.replace))];
        self.opts = o;
        self.replan();
    }

    fn toggle_label(&self, i: usize) -> &'static str {
        match i {
            0 => "Match case",
            1 => "Regular expression",
            2 => "Include extension",
            _ => self.opts.case.label(),
        }
    }

    fn toggle_on(&self, i: usize) -> bool {
        match i {
            0 => self.opts.match_case,
            1 => self.opts.regex,
            2 => self.opts.extension,
            _ => self.opts.case != renamer::Case::AsIs,
        }
    }

    /// Where the items are, for the line under the head: one folder by name, else how many.
    fn whereabouts(&self) -> String {
        let folders: HashSet<String> = self.items.iter().map(|it| renamer::folder_key(&it.path)).collect();
        let n = self.items.len();
        if n == 0 {
            return "Pick the files you want to rename in the explorer window.".into();
        }
        let what = if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        match (folders.len(), self.items.first().and_then(|it| it.path.parent())) {
            (1, Some(dir)) => format!("{what} in \u{201C}{}\u{201D}", dir.file_name().map_or_else(|| dir.to_string_lossy().into_owned(), |f| f.to_string_lossy().into_owned())),
            (k, _) => format!("{what} in {k} folders"),
        }
    }
}

impl App {
    /// Rename with more than one item picked: the batch rename window, or the one open brought forward.
    pub(super) fn open_batch_rename(&mut self, paths: Vec<PathBuf>) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !fileops::is_shell_name(p) && p.parent().is_some()).collect();
        if paths.len() < 2 {
            if let Some(p) = paths.into_iter().next() {
                self.explorer_begin_rename(p);
            }
            return;
        }
        if let Some(h) = multi::renamer_of(self.hwnd) {
            self.rename_sent = 0;
            self.invalidate();
            if !multi::test_run() {
                unsafe {
                    let _ = SetForegroundWindow(h);
                }
            }
            return;
        }
        let items = self.rename_items(paths);
        self.rename_sent = self.rename_signature();
        self.open_rename_window(items);
    }

    /// `paths` as the renamer's items, in the list's order (so {n} counts as the rows read), with the dates {date}
    /// gives: taken, else modified.
    fn rename_items(&self, paths: Vec<PathBuf>) -> Vec<Item> {
        let mut ordered: Vec<(usize, PathBuf)> = paths.into_iter().map(|p| (self.explorer.index_of(&p).unwrap_or(usize::MAX), p)).collect();
        ordered.sort_by_key(|(i, _)| *i);
        ordered
            .into_iter()
            .map(|(vi, p)| {
                let row = self.explorer.row(vi).filter(|r| crate::explorer::same_path(&r.path, &p)).cloned();
                let is_dir = row.as_ref().map_or_else(|| p.is_dir(), |r| r.is_folder());
                let taken = row.as_ref().and_then(|r| self.explorer.meta.get(&crate::explorer::norm(&r.path)).filter(|m| m.stamp == r.stamp)).and_then(|m| m.taken).map(|t| (t.year, t.month, t.day));
                let date = taken.unwrap_or_else(|| modified_date(row.as_ref().map_or(0, |r| r.stamp)));
                Item { path: p, is_dir, date }
            })
            .collect()
    }

    /// What's picked in the explorer, cheaply: the listing, the picked set (in any order), the cursor, the rows
    /// showing. A change means the batch rename window is sent the items again. (The rows' buffers are part of it:
    /// the serial moves when a listing is asked for, the rows only when it lands, as after a rename.)
    fn rename_signature(&self) -> u64 {
        let e = &self.explorer;
        let mut set = 0u64;
        for k in &e.selected {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            k.hash(&mut h);
            set = set.wrapping_add(h.finish());
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (e.serial, e.selected.len(), set, &e.cursor, e.view.len(), e.rows.len(), e.rows.as_ptr() as usize, e.view.as_ptr() as usize).hash(&mut h);
        h.finish() | 1
    }

    /// An explorer window with a batch rename window (each frame it draws): the items picked now, sent when they
    /// changed.
    pub(super) fn sync_rename_window(&mut self) {
        if self.rename_owner.is_some() {
            return;
        }
        let Some(h) = multi::renamer_of(self.hwnd) else {
            self.rename_sent = 0;
            return;
        };
        let sig = self.rename_signature();
        if sig == self.rename_sent {
            return;
        }
        self.rename_sent = sig;
        let paths: Vec<PathBuf> = self.explorer.targets().into_iter().filter(|p| !fileops::is_shell_name(p) && p.parent().is_some()).collect();
        let items = Box::into_raw(Box::new(Items { items: self.rename_items(paths), serial: self.explorer.serial }));
        unsafe {
            if PostMessageW(Some(h), WM_RENAME_ITEMS, WPARAM(0), LPARAM(items as isize)).is_err() {
                drop(Box::from_raw(items));
            }
        }
    }

    /// A batch rename window opening (`open_window`): the page, for `items`, with the options used last, else the
    /// picked preset's.
    pub(super) fn begin_rename_window(&mut self, owner: HWND, items: Vec<Item>) {
        self.rename_owner = Some(owner);
        let s = &self.settings;
        let opts = s.rename_last.clone().unwrap_or_else(|| s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts.clone());
        let mut b = BatchRename {
            items: Vec::new(),
            existing: HashMap::new(),
            existing_serial: 0,
            asked: HashSet::new(),
            fields: [TextField::new(TextEdit::new("")), TextField::new(TextEdit::new(""))],
            focus: 0,
            kb: None,
            opts: Options::default(),
            plan: Ok(Vec::new()),
            scroll: 0.0,
            glide: None,
            max_scroll: 0.0,
            switched: Instant::now() - std::time::Duration::from_secs(1),
        };
        b.set_options(opts);
        b.set_items(items, 0);
        b.fields[0].edit.select_all();
        self.batch = Some(b);
        self.read_rename_folders();
        self.set_ime(true);
        self.restart_caret();
    }

    /// The explorer window's picked items, sent as they change.
    pub(super) fn on_rename_items(&mut self, lp: LPARAM) {
        let Items { items, serial } = *unsafe { Box::from_raw(lp.0 as *mut Items) };
        if let Some(b) = &mut self.batch {
            b.set_items(items, serial);
        }
        self.read_rename_folders();
        self.invalidate();
    }

    /// Reads which names are taken in the items' folders, on a thread (a network drive's can take a while).
    fn read_rename_folders(&mut self) {
        let Some(b) = &mut self.batch else { return };
        let (serial, folders) = (b.existing_serial, b.unread());
        if folders.is_empty() {
            return;
        }
        fileops::spawn_reading(self.hwnd, false, move || {
            let read = |d: &Path| std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect()).unwrap_or_default();
            Done::RenameFolders { serial, names: folders.into_iter().map(|(k, d)| (k, read(&d))).collect() }
        });
    }

    /// The names came: which new ones are taken.
    pub(super) fn on_rename_folders(&mut self, serial: usize, names: Vec<(String, HashSet<String>)>) {
        if let Some(b) = self.batch.as_mut().filter(|b| b.existing_serial == serial) {
            b.existing.extend(names);
            b.replan();
            self.invalidate();
        }
    }

    /// The batch rename window asked: the explorer window renames them (on a file-op thread, one undo step).
    pub(super) fn on_rename_pairs(&mut self, lp: LPARAM) {
        let pairs = *unsafe { Box::from_raw(lp.0 as *mut Vec<(PathBuf, PathBuf)>) };
        self.release_watchers(&pairs.iter().map(|(from, _)| from.clone()).collect::<Vec<_>>());
        fileops::spawn(self.hwnd, false, move || {
            let (done, failed) = fileops::rename_many(&pairs);
            Done::RenamedMany { pairs: done, failed, left: Vec::new(), origin: Origin::User }
        });
    }

    /// Back in the batch rename window: how it went.
    pub(super) fn on_rename_done(&mut self, done: usize, failed: usize) {
        let what = if done == 1 { "1 item".to_string() } else { format!("{done} items") };
        let msg = match (done, failed) {
            (0, _) => "Nothing could be renamed".to_string(),
            (_, 0) => format!("Renamed {what}"),
            (_, f) => format!("Renamed {what} ({f} couldn't be)"),
        };
        self.show_toast(msg, false);
        self.invalidate();
    }

    /// The options as left, remembered for next time (None when they're the picked preset's own).
    fn remember_rename_options(&mut self) {
        let Some(b) = &self.batch else { return };
        let s = &mut self.settings;
        let preset = &s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts;
        let last = (b.opts != *preset).then(|| b.opts.clone());
        if last != s.rename_last {
            s.rename_last = last;
            settings::save(&self.settings);
        }
    }

    /// The batch rename window closing (WM_CLOSE): the options as left and where the window was, remembered.
    pub(super) fn rename_window_closing(&mut self) {
        let r = self.normal_rect;
        if r.right > r.left && r.bottom > r.top {
            self.settings.rename_window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: false });
        }
        let Some(b) = &self.batch else { return };
        let s = &mut self.settings;
        let preset = &s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts;
        s.rename_last = (b.opts != *preset).then(|| b.opts.clone());
        settings::save(&self.settings);
    }

    pub(super) fn batch_open(&self) -> bool {
        self.batch.is_some()
    }

    pub(super) fn batch_field(&mut self) -> Option<&mut TextField> {
        self.batch.as_mut().map(|b| &mut b.fields[b.focus])
    }

    pub(super) fn batch_field_rect(&self) -> Option<D2D_RECT_F> {
        let b = self.batch.as_ref()?;
        self.hits.rect_of(Hit::BatchField(b.focus as u8))
    }

    /// The text changed (typing, paste, undo in a box): every new name again.
    pub(super) fn batch_changed(&mut self) {
        if let Some(b) = &mut self.batch {
            b.replan();
        }
    }

    pub(super) fn batch_char(&mut self, unit: u16) {
        let Some(b) = &mut self.batch else { return };
        // Tab and Enter come as characters too; the keys handle them.
        if unit == 9 || unit == 13 || unit == 27 || b.kb.is_some() {
            return;
        }
        b.fields[b.focus].edit.type_unit(unit);
        b.replan();
        self.restart_caret();
    }

    /// Tab's stops, in order: the boxes, the toggles, the buttons under the list, then the presets and their buttons.
    fn batch_stops(&self) -> Vec<Hit> {
        use super::presets::act;
        let current = self.preset_current(PresetList::Rename) as u8;
        let rank = |h: Hit| {
            Some(match h {
                Hit::BatchField(i) => i,
                Hit::BatchToggle(i) => 10 + i,
                Hit::PresetAct(PresetList::Rename, act::DISCARD) => 20,
                Hit::PresetAct(PresetList::Rename, act::SAVE) => 21,
                Hit::BatchButton(i) => 30 + i,
                Hit::PresetRow(PresetList::Rename, i) if i == current => 40,
                Hit::PresetAct(PresetList::Rename, act::NEW) => 41,
                Hit::PresetAct(PresetList::Rename, a) => 50 + a,
                _ => return None,
            })
        };
        let mut stops: Vec<(u8, Hit)> = self.hits.items().iter().filter_map(|(h, _)| Some((rank(*h)?, *h))).collect();
        stops.sort_by_key(|s| s.0);
        stops.dedup_by_key(|s| s.0);
        stops.into_iter().map(|s| s.1).collect()
    }

    /// Tab, or Shift+Tab: the next box or control.
    fn batch_tab(&mut self, forward: bool) {
        let stops = self.batch_stops();
        let Some(b) = &mut self.batch else { return };
        if stops.is_empty() {
            return;
        }
        let at = b.kb.unwrap_or(Hit::BatchField(b.focus as u8));
        match stops[super::pagekeys::next(stops.iter().position(|h| *h == at), stops.len(), forward)] {
            Hit::BatchField(i) => (b.kb, b.focus) = (None, i as usize),
            h => b.kb = Some(h),
        }
        self.restart_caret();
    }

    /// Enter or Space on the control the keys are on: it's clicked. What that opens is the keys' too.
    fn batch_press(&mut self, h: Hit) {
        let Some(r) = self.hits.rect_of(h) else { return };
        let had = self.dialog.is_some();
        self.press_in(r);
        if let Some((_, d)) = self.dialog.as_mut().filter(|_| !had) {
            d.focus_visible = true;
        }
        if let Some(b) = &mut self.batch {
            b.kb = Some(h);
        }
    }

    pub(super) fn batch_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let kb = self.batch.as_ref().and_then(|b| b.kb);
        match (vk, kb) {
            (VK_RETURN | VK_SPACE, Some(h)) => {
                if !self.key_held {
                    self.batch_press(h);
                }
                return self.invalidate();
            }
            (VK_UP | VK_DOWN, Some(Hit::PresetRow(list, i))) => {
                self.preset_row(list, if vk == VK_UP { (i as usize).saturating_sub(1) } else { i as usize + 1 });
                let now = self.preset_current(list) as u8;
                if let Some(b) = &mut self.batch {
                    b.kb = Some(Hit::PresetRow(list, now));
                }
                return self.invalidate();
            }
            _ => {}
        }
        match vk {
            VK_ESCAPE => self.close_batch(),
            VK_RETURN => self.batch_commit(),
            VK_TAB => self.batch_tab(!shift),
            VK_PRIOR | VK_NEXT => self.batch_wheel(if vk == VK_PRIOR { -2.0 } else { 2.0 }),
            _ if kb.is_some() => {}
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
        self.invalidate();
    }

    /// A press in Find or Replace with: that box takes the keys, the caret goes under the pointer.
    pub(super) fn batch_field_press(&mut self, i: u8, x: f32, double: bool) {
        if let Some(b) = &mut self.batch {
            b.focus = (i as usize).min(1);
            b.kb = None;
        }
        self.field_press(x, double);
    }

    pub(super) fn batch_toggle(&mut self, i: u8) {
        let Some(b) = &mut self.batch else { return };
        match i {
            0 => b.opts.match_case = !b.opts.match_case,
            1 => b.opts.regex = !b.opts.regex,
            2 => b.opts.extension = !b.opts.extension,
            _ => b.opts.case = b.opts.case.next(),
        }
        b.replan();
        self.invalidate();
    }

    /// For screen readers (app/a11y.rs): a box's name and text, a toggle's label and state, whether Rename can go.
    pub(super) fn batch_a11y(&self, h: Hit) -> Option<(String, Option<String>, Option<bool>, bool)> {
        let b = self.batch.as_ref()?;
        Some(match h {
            Hit::BatchField(i) => ((if i == 0 { "Find" } else { "Replace with" }).into(), Some(b.fields[(i as usize).min(1)].edit.text()), None, true),
            Hit::BatchToggle(i) => (b.toggle_label(i as usize).into(), None, (i < 3).then(|| b.toggle_on(i as usize)), true),
            Hit::BatchButton(i) => ((if i == 0 { "Rename" } else { "Close" }).into(), None, None, i != 0 || b.can_rename()),
            Hit::BatchList => {
                let n = b.changes();
                (format!("{n} of {} will change", b.items.len()), None, None, true)
            }
            _ => return None,
        })
    }

    pub(super) fn batch_button(&mut self, i: u8) {
        if i == 0 { self.batch_commit() } else { self.close_batch() }
    }

    /// The wheel over the page (`notches`, down positive): the list glides, four rows a notch.
    pub(super) fn batch_wheel(&mut self, notches: f32) {
        let Some(b) = &mut self.batch else { return };
        let max = b.max_scroll;
        motion::glide_by(&mut b.glide, &mut b.scroll, notches * row_h() * explorer::WHEEL_ITEMS, max);
        self.invalidate();
    }

    /// Away (Close, Escape, the head's Close): the window closes (remembering the options: `rename_window_closing`).
    pub(super) fn close_batch(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// Rename (Enter): every item whose name changes, if none has a problem, renamed by the explorer window. The
    /// window stays: the renamed items stay picked there, and come back here under their new names.
    fn batch_commit(&mut self) {
        let Some(b) = &self.batch else { return };
        if !b.can_rename() {
            return;
        }
        let Ok(plan) = &b.plan else { return };
        let pairs: Vec<(PathBuf, PathBuf)> = b.items.iter().zip(plan).filter(|(it, p)| p.changed(&it.name())).map(|(it, p)| (it.path.clone(), it.path.with_file_name(&p.new))).collect();
        let Some(owner) = self.rename_owner else { return };
        self.remember_rename_options();
        let pairs = Box::into_raw(Box::new(pairs));
        unsafe {
            if PostMessageW(Some(owner), WM_RENAME_PAIRS, WPARAM(0), LPARAM(pairs as isize)).is_err() {
                drop(Box::from_raw(pairs));
            }
        }
    }

    /// Back from the file-op thread: tags, history and tabs follow, the renamed rows stay picked, one undo step.
    pub(super) fn on_renamed_many(&mut self, pairs: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)>, left: Vec<(PathBuf, PathBuf)>, origin: Origin) {
        // In an order each can be followed in: with IMG_1 now IMG_2 and IMG_2 now IMG_3, IMG_1's star isn't
        // carried on to IMG_3.
        for (from, to) in &crate::explorer::in_order(&pairs) {
            self.explorer.tags.moved(from, to);
            self.explorer.history.moved(from, to);
            self.tabs_moved(from, to);
            if self.settings.folder_moved(from, to) {
                settings::save(&self.settings);
            }
            self.on_renamed(from.clone(), Ok(to.clone()));
        }
        // The items stay picked under their new names (or their old ones again, undone), so the batch rename
        // window follows them.
        if !pairs.is_empty() {
            self.explorer.selected = pairs.iter().map(|(_, to)| crate::explorer::norm(to)).collect();
            self.explorer.cursor = pairs.first().map(|(_, to)| to.clone());
        }
        if origin == Origin::User {
            if let Some(h) = multi::renamer_of(self.hwnd) {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_RENAME_DONE, WPARAM(pairs.len()), LPARAM(failed.len() as isize));
                }
            }
        }
        let n = pairs.len();
        let what = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let msg = match origin {
            Origin::User => format!("Renamed {}", what(n)),
            Origin::Undo => "Undo".to_string(),
            Origin::Redo => "Redo".to_string(),
        };
        if n > 0 {
            self.record_step(super::explorer_ops::Step::RenameMany(pairs), origin);
        }
        if !left.is_empty() {
            self.put_back(super::explorer_ops::Step::RenameMany(left), origin);
        }
        match failed.first() {
            Some((p, why)) if n == 0 => self.show_tab_toast(format!("Couldn't rename {}: {why}", file_name(p)), false),
            Some(_) => self.show_tab_toast(format!("{msg} ({} couldn't be)", failed.len()), false),
            None if n > 0 && origin == Origin::User => self.show_undo_toast(msg),
            None => self.show_tab_toast(msg, false),
        }
        self.explorer_refresh();
        self.explorer_tags_changed();
    }

    // --- The presets' side (presets.rs asks) -----------------------------------------------------------------

    fn rename_saved_options(&self) -> &Options {
        let s = &self.settings;
        &s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts
    }

    /// The options differ from the picked preset's.
    pub(super) fn rename_dirty(&self) -> bool {
        self.batch.as_ref().is_some_and(|b| b.opts != *self.rename_saved_options())
    }

    pub(super) fn rename_switched(&mut self) {
        if let Some(b) = &mut self.batch {
            b.switched = Instant::now();
            b.glide = None;
            b.scroll = 0.0;
        }
        self.invalidate();
    }

    /// The picked preset's options into the boxes.
    pub(super) fn rename_load_preset(&mut self) {
        let o = self.rename_saved_options().clone();
        if let Some(b) = &mut self.batch {
            b.set_options(o);
        }
        self.restart_caret();
        self.invalidate();
    }

    /// Save: the options become the picked preset's.
    pub(super) fn save_rename_draft(&mut self) {
        let Some(o) = self.batch.as_ref().map(|b| b.options()) else { return };
        let s = &mut self.settings;
        let i = s.rename_preset.min(s.rename_presets.len() - 1);
        s.rename_presets[i].opts = o;
        settings::save(&self.settings);
        self.show_toast("Preset saved", true);
        self.invalidate();
    }

    /// Discard: the picked preset's options back (nothing to do when they're the same).
    pub(super) fn discard_rename_draft(&mut self) {
        if self.rename_dirty() {
            self.rename_load_preset();
        }
    }

    // --- Drawing ---------------------------------------------------------------------------------------------

    /// A batch rename window's frame: its page over the whole window, then its menus, dialogs, tooltips and toasts.
    pub(super) fn render_rename(&mut self, mut g: Gfx) {
        crate::motion::ensure_read();
        self.hits.clear();
        self.a11y_marks.clear();
        *g.texts.borrow_mut() = self.a11y_recording().then(Vec::new);
        self.fades.begin();
        theme::set_glass(false, self.active, g.space().is_scrgb());
        let bg = theme::raised().popup;
        g.begin(bg, 1.0, None, &[]);
        g.begin_ui(Some(bg));
        let (frame, side, pane) = self.begin_preset_frame(&g, 1.0, true, Hit::BatchSurface, Hit::BatchSurface);
        let scrolling = self.draw_preset_sidebar(&g, PresetList::Rename, side, true);
        let moving = self.draw_batch_column(&g, pane, true) | scrolling;
        if let Some(r) = self.batch.as_ref().and_then(|b| b.kb).and_then(|h| self.hits.rect_of(h)) {
            ui::focus_ring(&g, r, ui::CONTROL_R);
        }
        self.end_preset_frame(&g, frame);
        g.pop_fade();
        self.draw_rename_title(&g);
        let overlays = self.step_dim() | self.draw_overlays(&g);
        let switching = self.step_switch_fade(&g);
        if let Err(e) = g.end() {
            crate::trace::mark(format!("present failed: {e}"));
        }
        self.present_menu_popup(&g);
        let texts = g.texts.borrow_mut().take();
        self.gfx = Some(g);
        if let Some(t) = texts {
            self.a11y_publish(t, 0, 0);
        }
        if crate::shell_icons::fading() || moving || overlays || switching || self.fades.moving || crate::ui::caret_trail_moving() || crate::ui::lift_moving() {
            self.invalidate();
        }
    }

    /// The window's title row: Looker's icon in the corner, where an explorer window has it, and
    /// "Batch rename" beside it, as a Looker View window shows its file's name. Neither is a button.
    fn draw_rename_title(&mut self, g: &Gfx) {
        let t = theme::raised();
        if self.icon_tint != t.text {
            self.icon = self.icon_pixels.as_ref().and_then(|i| super::chrome::tinted_icon(g, i, t.text));
            self.icon_tint = t.text;
        }
        let s = TITLE_ICON;
        let (cx, cy) = (super::explorer_view::RAIL_W / 2.0, TITLE_H / 2.0);
        if let Some(icon) = &self.icon {
            g.draw_bitmap(icon, rect(g.snap(cx - s / 2.0), g.snap(cy - s / 2.0), s, s), 1.0);
        }
        self.draw_title_text(g, "Batch rename", t.text, t.placeholder, 1.0);
    }

    /// The picked preset's column: the head, the boxes and toggles, the list, the footer. True while it moves.
    fn draw_batch_column(&mut self, g: &Gfx, pane: D2D_RECT_F, open: bool) -> bool {
        let t = theme::raised();
        let x = pane.left + PANE_LEFT;
        let w = pane.right - pane.left - PANE_LEFT - PANE_RIGHT;
        let dirty = self.rename_dirty();
        self.draw_preset_head(g, PresetList::Rename, rect(x, pane.top + 18.0, w, 28.0), open);
        let Some(b) = &self.batch else { return false };
        let e = motion::switch_in(b.switched);
        self.switch_fade_column(g, pane);
        let (changes, can) = (b.changes(), b.can_rename());
        let labels: [&'static str; 4] = std::array::from_fn(|i| b.toggle_label(i));
        g.text(&wide(&b.whereabouts()), &g.fonts.caption, rect(x, pane.top + 48.0, w, 18.0), rgb(t.label), Align::Left);

        // The footer: unsaved changes on the left, Cancel and Rename on the right.
        let foot_top = pane.bottom - FOOTER_H;
        g.hline(pane.left, g.snap(foot_top), pane.right - pane.left, rgb(t.divider));
        let row = rect(x, foot_top + (FOOTER_H - BUTTON_H) / 2.0, w, BUTTON_H);
        let rename_label = match changes {
            0 => "Rename".to_string(),
            1 => "Rename 1 item".to_string(),
            n => format!("Rename {n} items"),
        };
        let bw = |s: &str| (g.measure(&wide(s), &g.fonts.body) + 32.0).ceil().max(100.0);
        let rw = bw(&rename_label);
        let rename_b = rect(g.snap(row.right - rw), g.snap(row.top), rw, BUTTON_H);
        let cw = bw("Close");
        let cancel_b = rect(g.snap(rename_b.left - 8.0 - cw), g.snap(row.top), cw, BUTTON_H);
        for (i, r) in [(0u8, rename_b), (1, cancel_b)] {
            let live = open && (i == 1 || can);
            if open {
                self.hits.add(Hit::BatchButton(i), r);
            }
            let st = State { enabled: live, ..self.state(Hit::BatchButton(i), live) };
            let kind = if i == 0 { Kind::Accent } else { Kind::Standard };
            let fg = ui::field_button_frame(g, r, kind, &st);
            let fg = if live { fg } else { rgb(t.placeholder) };
            ui::label(g, if i == 0 { &rename_label } else { "Close" }, &g.fonts.body, r, fg, Align::Center);
        }
        let f = self.fades.get(Hit::PresetFooter(PresetList::Rename), dirty);
        g.push_clip(rect(row.left, foot_top + 1.0, (cancel_b.left - 12.0 - row.left).max(0.0), FOOTER_H - 1.0));
        self.draw_preset_unsaved(g, PresetList::Rename, row, f, true, open);
        g.pop_clip();
        let mut moving = f > 0.0 && f < 1.0;

        // The options, fading in when another preset is picked.
        let body = rect(pane.left, pane.top + 74.0, pane.right - pane.left, (foot_top - 12.0 - pane.top - 74.0).max(0.0));
        g.push_clip(body);
        g.push_fade(e, 1.0, 0.0, 0.0);
        let mut cy = body.top;
        let mut heads = [rect(0.0, 0.0, 0.0, 0.0); 2];
        let mut fields = [rect(0.0, 0.0, 0.0, 0.0); 2];
        for i in 0..2 {
            heads[i] = rect(x, cy, w, HEAD - 8.0);
            cy += HEAD;
            fields[i] = rect(x, cy, w, ui::FIELD_H);
            cy += ui::FIELD_H + if i == 0 { 10.0 } else { 8.0 };
        }
        let help_h = g.measure_height(&wide(HELP), &g.fonts.caption_wrap, w).ceil();
        let help = rect(x, cy, w, help_h);
        cy += help_h + 14.0;
        let mut toggles = [rect(0.0, 0.0, 0.0, 0.0); 4];
        let mut tx = x;
        let case_w = ["Case as is", "lowercase", "UPPERCASE", "Title Case"].map(|s| g.measure(&wide(s), &g.fonts.body)).iter().copied().fold(0.0, f32::max);
        for (i, r) in toggles.iter_mut().enumerate() {
            let tw = if i == 3 { (case_w + 28.0).ceil() } else { (g.measure(&wide(labels[i]), &g.fonts.body) + 24.0).ceil() };
            *r = rect(tx, cy, tw, TOGGLE_H);
            tx += tw + 8.0;
        }
        cy += TOGGLE_H + 16.0;
        let status_r = rect(x, cy, w, HEAD - 8.0);
        cy += HEAD;
        let list = rect(x, cy, w, (body.bottom - cy).max(row_h() * 3.0 + 2.0));

        if open {
            self.hits.add(Hit::BatchList, list);
            for i in 0..2u8 {
                self.hits.add(Hit::BatchField(i), fields[i as usize]);
            }
            for (i, r) in toggles.iter().enumerate() {
                self.hits.add(Hit::BatchToggle(i as u8), *r);
            }
        }
        let field_hover = [self.state(Hit::BatchField(0), open).hover, self.state(Hit::BatchField(1), open).hover];
        let toggle_states: Vec<State> = (0..4u8).map(|i| self.state(Hit::BatchToggle(i), open)).collect();
        let Some(b) = &mut self.batch else { return moving };
        for (i, head) in ["FIND", "REPLACE WITH"].iter().enumerate() {
            g.text(&wide(head), &g.fonts.overline, heads[i], rgb(t.label), Align::Left);
        }
        let mut caret = None;
        for i in 0..2 {
            let focused = open && b.focus == i && b.kb.is_none();
            if let Some(r) = b.fields[i].draw(g, fields[i], t, focused, field_hover[i], None) {
                caret = Some(r);
            }
        }
        g.text(&wide(HELP), &g.fonts.caption_wrap, help, rgb(t.label), Align::Left);
        for (i, r) in toggles.iter().enumerate() {
            let fg = ui::button_frame(g, *r, Kind::Toggle(b.toggle_on(i)), &toggle_states[i]);
            ui::label(g, b.toggle_label(i), &g.fonts.body, *r, fg, Align::Center);
        }
        // The status line: how many change, or what's wrong (and the first problem spelt out).
        let (status, bad) = match &b.plan {
            Err(e) => (e.clone(), true),
            Ok(_) => {
                let (n, p) = (b.changes(), b.problems());
                if p > 0 {
                    (format!("{p} can't be renamed like this"), true)
                } else if n == 0 {
                    ("Nothing changes yet".to_string(), false)
                } else {
                    (format!("{n} of {} will change", b.items.len()), false)
                }
            }
        };
        g.text(&wide(&status), &g.fonts.caption, status_r, if bad { rgb(t.warn) } else { rgb(t.label) }, Align::Left);
        if let Ok(p) = &b.plan {
            if let Some((i, pr)) = p.iter().enumerate().find_map(|(i, p)| p.problem.map(|pr| (i, pr))) {
                let why = format!("{}: {}", p[i].new, pr.text());
                let left = status_r.left + g.measure(&wide(&status), &g.fonts.caption) + 12.0;
                ui::label(g, &why, &g.fonts.caption, D2D_RECT_F { left, ..status_r }, rgb(t.label), Align::Left);
            }
        }

        // The list: old name, an arrow, the new one; it glides on the wheel.
        let view = list.bottom - list.top - 2.0;
        b.max_scroll = (b.items.len() as f32 * row_h() - view).max(0.0);
        if let Some(gl) = &mut b.glide {
            gl.to = gl.to.min(b.max_scroll);
        }
        moving |= motion::glide_step(&mut b.glide, &mut b.scroll);
        b.scroll = b.scroll.clamp(0.0, b.max_scroll);
        g.fill_round(list, ui::CONTROL_R, rgb(t.field));
        ui::stroke(g, list, ui::CONTROL_R, rgb(t.divider));
        g.push_clip(rect(list.left + 1.0, list.top + 1.0, list.right - list.left - 2.0, view));
        let first = (b.scroll / row_h()).floor() as usize;
        let shown = (view / row_h()).ceil() as usize + 1;
        let half = (list.right - list.left - 40.0) / 2.0;
        for i in first..(first + shown).min(b.items.len()) {
            let top = list.top + 1.0 + i as f32 * row_h() - b.scroll;
            let old = b.items[i].name();
            let (new, problem) = match &b.plan {
                Ok(p) => p.get(i).map_or((old.clone(), None), |p| (p.new.clone(), p.problem)),
                Err(_) => (old.clone(), None),
            };
            let changed = new != old;
            if i % 2 == 1 {
                g.fill(rect(list.left + 1.0, top, list.right - list.left - 2.0, row_h()), gfx::rgba(t.ink, 0.03));
            }
            ui::label(g, &old, &g.fonts.body, rect(list.left + 12.0, top, half - 12.0, row_h()), rgb(if changed { t.label } else { t.text }), Align::Left);
            g.text(&[0xE72A], &g.fonts.small_icons, rect(list.left + half, top, 40.0, row_h()), rgb(t.label), Align::Center);
            let fg = if problem.is_some() { rgb(t.warn) } else if changed { rgb(t.text) } else { mix(t.label, t.field, 0.4) };
            ui::label(g, if changed || problem.is_some() { &new } else { "\u{2014}" }, &g.fonts.body, rect(list.left + half + 40.0, top, half - 12.0, row_h()), fg, Align::Left);
        }
        g.pop_clip();
        if b.max_scroll > 0.0 {
            let total = b.items.len() as f32 * row_h();
            let th = (view * view / total).max(24.0);
            let ty = list.top + 1.0 + b.scroll / b.max_scroll * (view - th);
            ui::scroll_thumb(g, rect(list.right - 3.0 - ui::SCROLL_W, ty, ui::SCROLL_W, th), 0.0);
        }
        g.pop_fade();
        g.pop_clip();
        moving |= e < 1.0;
        if open {
            self.caret_rect = caret;
        }
        moving
    }
}

/// A FILETIME's local date: (year, month, day).
fn modified_date(stamp: u64) -> (u16, u16, u16) {
    let ft = FILETIME { dwLowDateTime: stamp as u32, dwHighDateTime: (stamp >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if stamp == 0 || FileTimeToSystemTime(&ft, &mut utc).is_err() {
            return (1970, 1, 1);
        }
        if SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            local = utc;
        }
    }
    (local.wYear, local.wMonth, local.wDay)
}
