//! Rename with several items picked (F2, the row menu's Rename, the command row's): a card over the window, in
//! the dialogs' style, with Find and Replace with boxes, Match case / Regular expression / Include extension /
//! case toggles, and every item's new name listed as it will be (`renamer::plan`), problems in the warning colour.
//! Rename does them all on a file-op thread (two passes when one's new name is another's old one, so swaps work)
//! as one undo step (`Step::RenameMany`). Looker Pro (3.1.14.0).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::*;
use crate::fileops::{self, Done, Origin};
use crate::renamer::{self, Item, Options, Planned};
use crate::textedit::TextEdit;
use crate::theme::mix;
use crate::ui::{Kind, State, TextField};

const PAD: f32 = 20.0;
const HEAD: f32 = 24.0;
const ROW_H: f32 = 26.0;
const TOGGLE_H: f32 = 30.0;
const BUTTON_H: f32 = 30.0;
const MAX_W: f32 = 700.0;
const MAX_ROWS: usize = 10;

const HELP: &str = "Leave Find empty to replace each whole name. In Replace with, {n} counts up (1, 2, 3; {nn} 01, 02), {name} is the old name, {date} the date taken, {folder} its folder.";

pub(super) struct BatchRename {
    items: Vec<Item>,
    /// The lower-cased names in each folder the items are in (`renamer::plan`'s clashes).
    existing: HashMap<String, HashSet<String>>,
    /// Find, Replace with.
    pub(super) fields: [TextField; 2],
    pub(super) focus: usize,
    opts: Options,
    plan: Result<Vec<Planned>, String>,
    scroll: f32,
    opened: Instant,
}

pub(super) struct Layout {
    card: D2D_RECT_F,
    title: D2D_RECT_F,
    heads: [D2D_RECT_F; 2],
    pub(super) fields: [D2D_RECT_F; 2],
    help: D2D_RECT_F,
    toggles: [D2D_RECT_F; 4],
    status: D2D_RECT_F,
    list: D2D_RECT_F,
    buttons: [D2D_RECT_F; 2],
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

    fn rows_shown(&self) -> usize {
        self.items.len().clamp(3, MAX_ROWS)
    }

    pub(super) fn layout(&self, g: &Gfx, window: D2D_RECT_F) -> Layout {
        let ww = window.right - window.left;
        let wh = window.bottom - window.top;
        let w = MAX_W.min(ww - 32.0).max(360.0);
        let inner = w - PAD * 2.0;
        let help_h = g.measure_height(&wide(HELP), &g.fonts.caption_wrap, inner).ceil();
        let fixed = 18.0 + 22.0 + 14.0 + (HEAD + ui::FIELD_H) * 2.0 + 8.0 + 6.0 + help_h + 12.0 + TOGGLE_H + 14.0 + HEAD + 18.0 + BUTTON_H + 18.0;
        // As many rows as fit, at least three.
        let room = ((wh - 32.0 - fixed) / ROW_H).floor().max(3.0) as usize;
        let rows = self.rows_shown().min(room).max(3);
        let h = fixed + rows as f32 * ROW_H + 2.0;
        let x = g.snap(window.left + (ww - w) / 2.0);
        let y = g.snap(window.top + ((wh - h) / 2.0).max(16.0));
        let card = rect(x, y, w, h);
        let left = x + PAD;
        let mut cy = y + 18.0;
        let title = rect(left, cy, inner, 22.0);
        cy += 22.0 + 14.0;
        let mut heads = [rect(0.0, 0.0, 0.0, 0.0); 2];
        let mut fields = [rect(0.0, 0.0, 0.0, 0.0); 2];
        for i in 0..2 {
            heads[i] = rect(left, cy, inner, HEAD - 8.0);
            cy += HEAD;
            fields[i] = rect(left, cy, inner, ui::FIELD_H);
            cy += ui::FIELD_H + if i == 0 { 8.0 } else { 6.0 };
        }
        let help = rect(left, cy, inner, help_h);
        cy += help_h + 12.0;
        let mut toggles = [rect(0.0, 0.0, 0.0, 0.0); 4];
        let mut tx = left;
        for (i, t) in toggles.iter_mut().enumerate() {
            let label_w = ["Match case", "Regular expression", "Include extension", "Title Case"].map(|s| g.measure(&wide(s), &g.fonts.body)).iter().copied().fold(0.0, f32::max);
            let tw = if i == 3 { (label_w + 28.0).ceil() } else { (g.measure(&wide(self.toggle_label(i)), &g.fonts.body) + 24.0).ceil() };
            *t = rect(tx, cy, tw, TOGGLE_H);
            tx += tw + 8.0;
        }
        cy += TOGGLE_H + 14.0;
        let status = rect(left, cy, inner, HEAD - 8.0);
        cy += HEAD;
        let list = rect(left, cy, inner, rows as f32 * ROW_H + 2.0);
        let by = y + h - 18.0 - BUTTON_H;
        let bw = |s: &str| (g.measure(&wide(s), &g.fonts.body) + 32.0).ceil().max(80.0);
        let rw = bw("Rename");
        let buttons = [rect(x + w - PAD - rw, by, rw, BUTTON_H), rect(left, by, bw("Cancel"), BUTTON_H)];
        Layout { card, title, heads, fields, help, toggles, status, list, buttons }
    }

    fn max_scroll(&self, l: &Layout) -> f32 {
        (self.items.len() as f32 * ROW_H - (l.list.bottom - l.list.top - 2.0)).max(0.0)
    }
}

impl App {
    /// Rename with more than one item picked: the card (Looker Pro).
    pub(super) fn open_batch_rename(&mut self, paths: Vec<PathBuf>) {
        if !crate::licence::pro() {
            self.offer_pro("Renaming several files at once");
            return;
        }
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !fileops::is_shell_name(p) && p.parent().is_some()).collect();
        if paths.len() < 2 {
            if let Some(p) = paths.into_iter().next() {
                self.explorer_begin_rename(p);
            }
            return;
        }
        // In the list's order, so {n} counts as the rows read.
        let mut ordered: Vec<(usize, PathBuf)> = paths.into_iter().map(|p| (self.explorer.index_of(&p).unwrap_or(usize::MAX), p)).collect();
        ordered.sort_by_key(|(i, _)| *i);
        let items: Vec<Item> = ordered
            .into_iter()
            .map(|(vi, p)| {
                let row = self.explorer.row(vi).filter(|r| crate::explorer::same_path(&r.path, &p)).cloned();
                let is_dir = row.as_ref().map_or_else(|| p.is_dir(), |r| r.is_folder());
                let taken = row.as_ref().and_then(|r| self.explorer.meta.get(&crate::explorer::norm(&r.path)).filter(|m| m.stamp == r.stamp)).and_then(|m| m.taken).map(|t| (t.year, t.month, t.day));
                let date = taken.unwrap_or_else(|| modified_date(row.as_ref().map_or(0, |r| r.stamp)));
                Item { path: p, is_dir, date }
            })
            .collect();
        let mut existing: HashMap<String, HashSet<String>> = HashMap::new();
        for it in &items {
            let k = renamer::folder_key(&it.path);
            if !existing.contains_key(&k) {
                let names = it.path.parent().and_then(|d| std::fs::read_dir(d).ok()).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect()).unwrap_or_default();
                existing.insert(k, names);
            }
        }
        let mut b = BatchRename {
            items,
            existing,
            fields: [TextField::new(TextEdit::new("")), TextField::new(TextEdit::new(""))],
            focus: 0,
            opts: Options::default(),
            plan: Ok(Vec::new()),
            scroll: 0.0,
            opened: Instant::now(),
        };
        b.replan();
        self.close_menu();
        self.batch = Some(b);
        self.set_ime(true);
        self.restart_caret();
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
        if unit == 9 || unit == 13 || unit == 27 {
            return;
        }
        b.fields[b.focus].edit.type_unit(unit);
        b.replan();
        self.restart_caret();
    }

    pub(super) fn batch_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        match vk {
            VK_ESCAPE => self.close_batch(),
            VK_RETURN => self.batch_commit(),
            VK_TAB => {
                if let Some(b) = &mut self.batch {
                    b.focus = 1 - b.focus;
                }
                self.restart_caret();
            }
            VK_PRIOR | VK_NEXT => self.batch_scroll(if vk == VK_PRIOR { -1.0 } else { 1.0 } * ROW_H * 8.0),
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
            Hit::BatchButton(i) => ((if i == 0 { "Rename" } else { "Cancel" }).into(), None, None, i != 0 || b.can_rename()),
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

    pub(super) fn batch_scroll(&mut self, by: f32) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = self.size_dip();
        let Some(b) = &self.batch else { return };
        let l = b.layout(g, rect(0.0, 0.0, w, h));
        let max = b.max_scroll(&l);
        if let Some(b) = &mut self.batch {
            b.scroll = (b.scroll + by).clamp(0.0, max);
        }
        self.invalidate();
    }

    pub(super) fn close_batch(&mut self) {
        if self.batch.take().is_some() {
            self.text_drag = None;
            self.caret_rect = None;
            self.set_ime(false);
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
            self.invalidate();
        }
    }

    /// Rename (Enter): every item whose name changes, if none has a problem.
    fn batch_commit(&mut self) {
        let Some(b) = &self.batch else { return };
        if !b.can_rename() {
            return;
        }
        let Ok(plan) = &b.plan else { return };
        let pairs: Vec<(PathBuf, PathBuf)> = b.items.iter().zip(plan).filter(|(it, p)| p.changed(&it.name())).map(|(it, p)| (it.path.clone(), it.path.with_file_name(&p.new))).collect();
        self.close_batch();
        fileops::spawn(self.hwnd, false, move || {
            let (done, failed) = fileops::rename_many(&pairs);
            Done::RenamedMany { pairs: done, failed, origin: Origin::User }
        });
    }

    /// Back from the file-op thread: tags, history and tabs follow, the renamed rows stay picked, one undo step.
    pub(super) fn on_renamed_many(&mut self, pairs: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)>, origin: Origin) {
        for (from, to) in &pairs {
            self.explorer.tags.moved(from, to);
            self.explorer.history.moved(from, to);
            self.tabs_moved(from, to);
            if self.settings.folder_moved(from, to) {
                settings::save(&self.settings);
            }
            self.on_renamed(from.clone(), Ok(to.clone()));
        }
        if origin == Origin::User && !pairs.is_empty() {
            self.explorer.selected = pairs.iter().map(|(_, to)| crate::explorer::norm(to)).collect();
            self.explorer.cursor = pairs.first().map(|(_, to)| to.clone());
        }
        let n = pairs.len();
        let what = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let msg = match origin {
            Origin::User => format!("Renamed {}", what(n)),
            Origin::Undo => "Undid the rename".to_string(),
            Origin::Redo => "Redid the rename".to_string(),
        };
        if n > 0 {
            self.record_step(super::explorer_ops::Step::RenameMany(pairs), origin);
        }
        match failed.first() {
            Some((p, why)) if n == 0 => self.show_toast(format!("Couldn't rename {}: {why}", file_name(p)), false),
            Some(_) => self.show_toast(format!("{msg} ({} couldn't be)", failed.len()), false),
            None => self.show_toast(msg, false),
        }
        self.explorer_refresh();
        self.explorer_tags_changed();
    }

    /// Draws the card (from `draw_overlays`). Returns whether it's still moving.
    pub(super) fn draw_batch(&mut self, g: &Gfx) -> bool {
        let Some(b) = &self.batch else { return false };
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        let l = b.layout(g, window);
        let max = b.max_scroll(&l);
        self.hits.add(Hit::BatchSurface, window);
        self.hits.add(Hit::BatchList, l.list);
        let field_hover = [self.state(Hit::BatchField(0), true).hover, self.state(Hit::BatchField(1), true).hover];
        let toggle_states: Vec<State> = (0..4u8).map(|i| self.state(Hit::BatchToggle(i), true)).collect();
        let can = self.batch.as_ref().is_some_and(|b| b.can_rename());
        let button_states = [State { enabled: can, ..self.state(Hit::BatchButton(0), can) }, self.state(Hit::BatchButton(1), true)];
        for i in 0..2u8 {
            self.hits.add(Hit::BatchField(i), l.fields[i as usize]);
        }
        for (i, r) in l.toggles.iter().enumerate() {
            self.hits.add(Hit::BatchToggle(i as u8), *r);
        }
        for (i, r) in l.buttons.iter().enumerate() {
            self.hits.add(Hit::BatchButton(i as u8), *r);
        }
        let Some(b) = &mut self.batch else { return false };
        b.scroll = b.scroll.clamp(0.0, max);
        let e = crate::motion::progress(b.opened);
        let raised = theme::raised();
        g.fill(window, gfx::rgba(0x000000, 0.5 * e));
        let c = l.card;
        g.push_fade(e, 0.96 + 0.04 * e, (c.left + c.right) / 2.0, (c.top + c.bottom) / 2.0);
        ui::shadow(g, c, 10.0);
        g.fill_round(c, 10.0, rgb(raised.popup));
        ui::stroke(g, c, 10.0, rgb(raised.divider));
        let title = format!("Rename {} items", b.items.len());
        ui::label(g, &title, &g.fonts.title, l.title, rgb(raised.text), Align::Left);
        for (i, head) in ["FIND", "REPLACE WITH"].iter().enumerate() {
            g.text(&wide(head), &g.fonts.overline, l.heads[i], rgb(raised.label), Align::Left);
        }
        let mut caret = None;
        for i in 0..2 {
            let focused = b.focus == i;
            if let Some(r) = b.fields[i].draw(g, l.fields[i], raised, focused, field_hover[i], None) {
                caret = Some(r);
            }
        }
        g.text(&wide(HELP), &g.fonts.caption_wrap, l.help, rgb(raised.label), Align::Left);
        for (i, r) in l.toggles.iter().enumerate() {
            let fg = ui::button_frame(g, *r, Kind::Toggle(b.toggle_on(i)), &toggle_states[i]);
            ui::label(g, b.toggle_label(i), &g.fonts.body, *r, fg, Align::Center);
        }
        // The status line: how many change, or what's wrong.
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
        g.text(&wide(&status), &g.fonts.caption, l.status, if bad { rgb(raised.warn) } else { rgb(raised.label) }, Align::Left);
        // The list: old name, an arrow, the new one.
        let list = l.list;
        g.fill_round(list, 6.0, rgb(raised.field));
        ui::stroke(g, list, 6.0, rgb(raised.divider));
        g.push_clip(rect(list.left + 1.0, list.top + 1.0, list.right - list.left - 2.0, list.bottom - list.top - 2.0));
        let first = (b.scroll / ROW_H).floor() as usize;
        let shown = ((list.bottom - list.top) / ROW_H).ceil() as usize + 1;
        let half = (list.right - list.left - 40.0) / 2.0;
        for i in first..(first + shown).min(b.items.len()) {
            let top = list.top + 1.0 + i as f32 * ROW_H - b.scroll;
            let old = b.items[i].name();
            let (new, problem) = match &b.plan {
                Ok(p) => p.get(i).map_or((old.clone(), None), |p| (p.new.clone(), p.problem)),
                Err(_) => (old.clone(), None),
            };
            let changed = new != old;
            if i % 2 == 1 {
                g.fill(rect(list.left + 1.0, top, list.right - list.left - 2.0, ROW_H), gfx::rgba(raised.ink, 0.03));
            }
            let lr = rect(list.left + 10.0, top, half - 10.0, ROW_H);
            ui::label(g, &old, &g.fonts.body, lr, rgb(if changed { raised.label } else { raised.text }), Align::Left);
            let ar = rect(list.left + half, top, 40.0, ROW_H);
            g.text(&[0xE72A], &g.fonts.small_icons, ar, rgb(raised.label), Align::Center);
            let nr = rect(list.left + half + 40.0, top, half - 10.0, ROW_H);
            let fg = if problem.is_some() { rgb(raised.warn) } else if changed { rgb(raised.text) } else { mix(raised.label, raised.popup, 0.4) };
            ui::label(g, if changed || problem.is_some() { &new } else { "\u{2014}" }, &g.fonts.body, nr, fg, Align::Left);
        }
        g.pop_clip();
        if max > 0.0 {
            let view = list.bottom - list.top - 2.0;
            let total = b.items.len() as f32 * ROW_H;
            let th = (view * view / total).max(24.0);
            let ty = list.top + 1.0 + b.scroll / max * (view - th);
            ui::scroll_thumb(g, rect(list.right - 3.0 - ui::SCROLL_W, ty, ui::SCROLL_W, th), 0.0);
        }
        // A problem's reason as the row's tooltip would hide under the pointer; the first one is spelt out here.
        if let Ok(p) = &b.plan {
            if let Some((i, pr)) = p.iter().enumerate().find_map(|(i, p)| p.problem.map(|pr| (i, pr))) {
                let why = format!("{}: {}", p[i].new, pr.text());
                let r = rect(l.status.left + g.measure(&wide(&status), &g.fonts.caption) + 12.0, l.status.top, l.status.right - l.status.left, l.status.bottom - l.status.top);
                let r = D2D_RECT_F { right: l.status.right, ..r };
                ui::label(g, &why, &g.fonts.caption, r, rgb(raised.label), Align::Left);
            }
        }
        for (i, r) in l.buttons.iter().enumerate() {
            let kind = if i == 0 { Kind::Accent } else { Kind::Standard };
            let fg = ui::button_frame(g, *r, kind, &button_states[i]);
            ui::label(g, if i == 0 { "Rename" } else { "Cancel" }, &g.fonts.body, *r, fg, Align::Center);
        }
        g.pop_fade();
        let moving = e < 1.0;
        self.caret_rect = caret;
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
