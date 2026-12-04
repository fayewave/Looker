//! Rename with several items picked (F2, the row menu's Rename, the command row's): a page over the whole window,
//! as the Subtitle styles page (2026-12-04; `presets.rs` draws both): the presets down the left (picked, dragged
//! to sort, right-click: Rename, Duplicate, Delete; New preset keeps the options in the boxes), the picked preset's
//! column on the right: Find and Replace with boxes, Match case / Regular expression / Include extension / case
//! toggles, and every item's new name listed as it will be (`renamer::plan`), problems in the warning colour. The
//! options are a draft of the picked preset: the footer offers Discard and Save while they differ, and picking
//! another preset asks first. They're remembered as they were left (`Settings::rename_last`), so the page opens with
//! the options used last. Rename does them all on a file-op thread (two passes when one's new name is another's old
//! one, so swaps work) as one undo step (`Step::RenameMany`). Looker Pro (3.1.14.0; the page 3.1.143.0).

use std::collections::{HashMap, HashSet};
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
const ROW_H: f32 = 26.0;
const TOGGLE_H: f32 = 30.0;
const BUTTON_H: f32 = 30.0;

const HELP: &str = "Leave Find empty to replace each whole name. In Replace with, {n} counts up (1, 2, 3; {nn} 01, 02), {name} is the old name, {date} the date taken, {folder} its folder.";

pub(super) struct BatchRename {
    items: Vec<Item>,
    /// The lower-cased names in each folder the items are in (`renamer::plan`'s clashes).
    existing: HashMap<String, HashSet<String>>,
    /// Find, Replace with.
    pub(super) fields: [TextField; 2],
    pub(super) focus: usize,
    /// The options as they are now: a draft of the picked preset's (Find and Replace with follow the boxes).
    opts: Options,
    plan: Result<Vec<Planned>, String>,
    scroll: f32,
    glide: Option<Glide>,
    /// The list's furthest scroll, as last drawn.
    max_scroll: f32,
    opened: Instant,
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
        match (folders.len(), self.items.first().and_then(|it| it.path.parent())) {
            (1, Some(dir)) => format!("{n} items in \u{201C}{}\u{201D}", dir.file_name().map_or_else(|| dir.to_string_lossy().into_owned(), |f| f.to_string_lossy().into_owned())),
            (k, _) => format!("{n} items in {k} folders"),
        }
    }
}

impl App {
    /// Rename with more than one item picked: the page (Looker Pro).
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
        // The options used last, else the picked preset's.
        let s = &self.settings;
        let opts = s.rename_last.clone().unwrap_or_else(|| s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts.clone());
        let now = Instant::now();
        let mut b = BatchRename {
            items,
            existing,
            fields: [TextField::new(TextEdit::new("")), TextField::new(TextEdit::new(""))],
            focus: 0,
            opts: Options::default(),
            plan: Ok(Vec::new()),
            scroll: 0.0,
            glide: None,
            max_scroll: 0.0,
            opened: now,
            switched: now,
        };
        b.set_options(opts);
        b.fields[0].edit.select_all();
        self.close_menu();
        self.hide_tooltip();
        self.batch_closing = None;
        self.batch = Some(b);
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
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
            VK_PRIOR | VK_NEXT => self.batch_wheel(if vk == VK_PRIOR { -2.0 } else { 2.0 }),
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

    /// The wheel over the page (`notches`, down positive): the list glides, four rows a notch.
    pub(super) fn batch_wheel(&mut self, notches: f32) {
        let Some(b) = &mut self.batch else { return };
        let max = b.max_scroll;
        motion::glide_by(&mut b.glide, &mut b.scroll, notches * ROW_H * explorer::WHEEL_ITEMS, max);
        self.invalidate();
    }

    /// Away (Cancel, Escape, Close, Rename): the options are remembered as they were left, and the page fades out.
    pub(super) fn close_batch(&mut self) {
        let Some(b) = self.batch.take() else { return };
        let s = &mut self.settings;
        let preset = &s.rename_presets[s.rename_preset.min(s.rename_presets.len() - 1)].opts;
        let last = (b.opts != *preset).then(|| b.opts.clone());
        if last != s.rename_last {
            s.rename_last = last;
            settings::save(&self.settings);
        }
        self.batch_closing = Some((b, Instant::now()));
        self.preset_drag = None;
        self.text_drag = None;
        self.caret_rect = None;
        self.set_ime(false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
        }
        self.invalidate();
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

    /// Draws the page (over the Settings page's place in the frame, before the title and the menus) and the one
    /// closing, fading out. Returns whether it's still moving.
    pub(super) fn draw_batch(&mut self, g: &mut Gfx) -> bool {
        let open = self.batch.is_some();
        let k = if open {
            self.batch.as_ref().map_or(1.0, |b| motion::progress(b.opened))
        } else {
            match &self.batch_closing {
                Some((_, at)) => 1.0 - motion::progress(*at),
                None => return false,
            }
        };
        if !open && k <= 0.0 {
            self.batch_closing = None;
            return false;
        }
        // The one closing is drawn from `batch` for this frame only, taking no input.
        if !open {
            let Some((b, at)) = self.batch_closing.take() else { return false };
            self.batch = Some(b);
            self.draw_batch_page(g, k, false);
            self.batch_closing = self.batch.take().map(|b| (b, at));
            return true;
        }
        self.draw_batch_page(g, k, true) || k < 1.0
    }

    fn draw_batch_page(&mut self, g: &mut Gfx, k: f32, open: bool) -> bool {
        let (w, h) = self.size_dip();
        g.blur_backdrop(super::page::BACKDROP_BLUR * k);
        g.fill(rect(0.0, 0.0, w, h), gfx::rgba(0x000000, 0.5 * k));
        let (frame, side, pane) = self.begin_preset_frame(g, k, open, Hit::BatchSurface, Hit::BatchSurface);
        self.draw_preset_sidebar(g, PresetList::Rename, side, open);
        let moving = self.draw_batch_column(g, pane, open);
        self.end_preset_frame(g, frame);
        g.pop_fade();
        moving
    }

    /// The picked preset's column: the head, the boxes and toggles, the list, the footer. True while it moves.
    fn draw_batch_column(&mut self, g: &Gfx, pane: D2D_RECT_F, open: bool) -> bool {
        let t = theme::raised();
        let x = pane.left + PANE_LEFT;
        let w = pane.right - pane.left - PANE_LEFT - PANE_RIGHT;
        let dirty = self.rename_dirty();
        self.draw_preset_head(g, PresetList::Rename, rect(x, pane.top + 18.0, w, 28.0), open);
        let Some(b) = &self.batch else { return false };
        let e = motion::progress(b.switched);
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
        let cw = bw("Cancel");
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
            ui::label(g, if i == 0 { &rename_label } else { "Cancel" }, &g.fonts.body, r, fg, Align::Center);
        }
        let f = self.fades.get(Hit::PresetFooter(PresetList::Rename), dirty);
        g.push_clip(rect(row.left, foot_top + 1.0, (cancel_b.left - 12.0 - row.left).max(0.0), FOOTER_H - 1.0));
        self.draw_preset_unsaved(g, PresetList::Rename, row, f, true, open);
        g.pop_clip();
        let mut moving = f > 0.0 && f < 1.0;

        // The options, easing in when another preset is picked.
        let rise = (1.0 - e) * 10.0;
        let body = rect(pane.left, pane.top + 74.0, pane.right - pane.left, (foot_top - 12.0 - pane.top - 74.0).max(0.0));
        g.push_clip(body);
        g.push_fade(e, 1.0, 0.0, 0.0);
        let mut cy = body.top + rise;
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
        let list = rect(x, cy, w, (body.bottom - cy).max(ROW_H * 3.0 + 2.0));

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
            let focused = open && b.focus == i;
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
        b.max_scroll = (b.items.len() as f32 * ROW_H - view).max(0.0);
        if let Some(gl) = &mut b.glide {
            gl.to = gl.to.min(b.max_scroll);
        }
        moving |= motion::glide_step(&mut b.glide, &mut b.scroll);
        b.scroll = b.scroll.clamp(0.0, b.max_scroll);
        g.fill_round(list, 6.0, rgb(t.field));
        ui::stroke(g, list, 6.0, rgb(t.divider));
        g.push_clip(rect(list.left + 1.0, list.top + 1.0, list.right - list.left - 2.0, view));
        let first = (b.scroll / ROW_H).floor() as usize;
        let shown = (view / ROW_H).ceil() as usize + 1;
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
                g.fill(rect(list.left + 1.0, top, list.right - list.left - 2.0, ROW_H), gfx::rgba(t.ink, 0.03));
            }
            ui::label(g, &old, &g.fonts.body, rect(list.left + 12.0, top, half - 12.0, ROW_H), rgb(if changed { t.label } else { t.text }), Align::Left);
            g.text(&[0xE72A], &g.fonts.small_icons, rect(list.left + half, top, 40.0, ROW_H), rgb(t.label), Align::Center);
            let fg = if problem.is_some() { rgb(t.warn) } else if changed { rgb(t.text) } else { mix(t.label, t.field, 0.4) };
            ui::label(g, if changed || problem.is_some() { &new } else { "\u{2014}" }, &g.fonts.body, rect(list.left + half + 40.0, top, half - 12.0, ROW_H), fg, Align::Left);
        }
        g.pop_clip();
        if b.max_scroll > 0.0 {
            let total = b.items.len() as f32 * ROW_H;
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
