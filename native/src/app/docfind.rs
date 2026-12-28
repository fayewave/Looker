//! Find in a PDF or Word document: Ctrl+F opens a find bar at the top right of the pages; every
//! match is lit, the current one brighter, and Enter / Shift+Enter (or F3 / Shift+F3, or the bar's arrows) step
//! through them, gliding each into view. Escape closes it. Pages' text comes from the same reader as selection
//! (`crate::doctext`); a long document is searched as its pages' text comes in, from the page showing on, and goes
//! to its first match only once every page up to it is read.
//!
//! In an explorer window whose file list has the keys, Ctrl+F stays the list's (its filter box, as Explorer's).
//!
//! The same bar finds in an Excel workbook (`app/sheetview.rs`): every visible sheet's cells as they show, a match
//! being (sheet, row, column); stepping to one goes to its sheet, picks the cell and scrolls it into view.

use std::path::PathBuf;
use std::rc::Rc;

use super::*;
use crate::viewer::Entry;

const BAR_W: f32 = 380.0;
const BAR_PAD: f32 = 4.0;
const BAR_BTN: f32 = 32.0;
const COUNT_W: f32 = 84.0;
/// All matches, and the current one, on white paper.
const MATCH: u32 = 0xFFD84D;
const MATCH_ALPHA: f32 = 0.5;
const CURRENT: u32 = 0xFF8A1F;
const CURRENT_ALPHA: f32 = 0.6;
/// The current match "pops": a box shrinking onto it from round it, as it fades in.
const POP_SECS: f32 = 0.55;
/// The bar slides down this far as it fades in (and back up as it goes).
const BAR_DROP: f32 = 8.0;

pub(super) struct DocFind {
    pub(super) field: crate::ui::TextField,
    /// The bar's box has the keys (a press elsewhere takes them; the bar stays open).
    pub(super) focused: bool,
    /// Where the box was drawn, for placing the caret under a press.
    pub(super) rect: D2D_RECT_F,
    /// (page, from, to) in reading order.
    matches: Vec<(usize, usize, usize)>,
    current: Option<usize>,
    /// The file the matches are for, and which of its pages have been searched (the others' text is still to come).
    file: Option<(PathBuf, u64)>,
    read: Vec<bool>,
    /// Finding in a workbook: matches are (sheet, row, column).
    sheet: bool,
    /// When it opened, and when it began closing (it fades out, then goes).
    opened: std::time::Instant,
    closing: Option<std::time::Instant>,
    /// When the current match last changed (its pop).
    pop: Option<std::time::Instant>,
}

impl DocFind {
    fn open(&self) -> bool {
        self.closing.is_none()
    }

    fn current_match(&self) -> Option<(usize, usize, usize)> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }
}

/// Puts page `p`'s matches in their place among the others.
fn add_page(matches: &mut Vec<(usize, usize, usize)>, p: usize, found: &[(usize, usize)]) {
    let at = matches.partition_point(|m| m.0 < p);
    matches.splice(at..at, found.iter().map(|(a, b)| (p, *a, *b)));
}

/// The match to go to first: the first from page `here` on, else (none to the end) the file's first. None while a page
/// before it still has to be read (`read`: the pages that are).
fn first_from(matches: &[(usize, usize, usize)], here: usize, read: &[bool]) -> Option<usize> {
    let all_read = |from: usize, to: usize| read.get(from..to.min(read.len())).is_none_or(|r| r.iter().all(|r| *r));
    match matches.iter().position(|m| m.0 >= here) {
        Some(i) => all_read(here, matches[i].0 + 1).then_some(i),
        None => (!matches.is_empty() && all_read(here, read.len()) && all_read(0, matches[0].0 + 1)).then_some(0),
    }
}

impl App {
    /// Ctrl+F reaches the document: one is showing, and (in an explorer window) the file list doesn't have the keys.
    fn doc_find_wanted(&self) -> bool {
        (self.text_doc().is_some() || self.sheet_loaded()) && (self.view_only || !(self.explorer_shown() && self.explorer.focused))
    }

    /// What the bar finds in: a document's file or a workbook's, and whether it's a workbook.
    fn find_target(&self) -> Option<((PathBuf, u64), bool)> {
        if let Some(e) = self.text_doc() {
            return Some(((e.key.path.clone(), e.key.stamp), false));
        }
        self.sheet_file().map(|f| (f, true))
    }

    pub(super) fn doc_find_focused(&self) -> bool {
        self.doc_find.as_ref().is_some_and(|f| f.focused && f.open())
    }

    fn doc_find_open(&self) -> bool {
        self.doc_find.as_ref().is_some_and(DocFind::open)
    }

    /// The bar coming or going, or a match popping: frames keep coming.
    pub(super) fn doc_find_animating(&self) -> bool {
        let Some(f) = self.doc_find.as_ref() else { return false };
        if !crate::motion::enabled() {
            return f.closing.is_some();
        }
        f.closing.is_some() || f.opened.elapsed().as_secs_f32() < crate::motion::POPUP + 0.05 || f.pop.is_some_and(|p| p.elapsed().as_secs_f32() < POP_SECS)
    }

    /// Opens the find bar (or gives it the keys again with its text selected), and asks for every page's text.
    pub(super) fn open_doc_find(&mut self) {
        let doc = self.text_doc();
        let Some((_, sheet)) = self.find_target() else { return };
        self.cancel_page_entry();
        match self.doc_find.as_mut() {
            Some(f) => {
                if f.closing.take().is_some() {
                    f.opened = std::time::Instant::now();
                }
                f.sheet = sheet;
                f.focused = true;
                f.field.edit.select_all();
            }
            None => {
                self.doc_find = Some(DocFind {
                    field: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
                    focused: true,
                    rect: D2D_RECT_F::default(),
                    matches: Vec::new(),
                    current: None,
                    file: None,
                    read: Vec::new(),
                    sheet,
                    opened: std::time::Instant::now(),
                    closing: None,
                    pop: None,
                });
            }
        }
        if let Some(e) = doc {
            self.want_all_page_text(&e);
        }
        self.restart_caret();
        self.invalidate();
    }

    /// Asks for every page's text, the page showing and those after it first.
    fn want_all_page_text(&mut self, e: &Rc<Entry>) {
        let n = e.page_count();
        let here = self.pdf_page.min(n);
        for p in (here..n).chain(0..here) {
            self.want_page_text(&e.key, p);
        }
    }

    /// Closes the bar: it fades out and goes (`draw_doc_find` drops it once gone); keys and presses stop now.
    pub(super) fn close_doc_find(&mut self) {
        let Some(f) = self.doc_find.as_mut() else { return };
        if !crate::motion::enabled() {
            self.doc_find = None;
        } else if f.closing.is_none() {
            f.closing = Some(std::time::Instant::now());
            f.focused = false;
        }
        self.invalidate();
    }

    /// Keys while the find box has them.
    pub(super) fn doc_find_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let k = Chord::now(vk);
        match vk {
            VK_RETURN => self.doc_find_step(if shift { -1 } else { 1 }),
            VK_ESCAPE => self.close_doc_find(),
            _ if k.is(Cmd::FindNext) => self.doc_find_step(1),
            _ if k.is(Cmd::FindPrev) => self.doc_find_step(-1),
            _ if k.is(Cmd::Find) => self.open_doc_find(),
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
    }

    /// Keys anywhere else: Find opens the bar, next and previous step while it's open, Escape closes it. True when used.
    pub(super) fn doc_find_global_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let k = Chord::now(vk);
        if k.is(Cmd::Find) && self.doc_find_wanted() {
            self.open_doc_find();
            return true;
        }
        if !self.doc_find_open() || self.find_target().is_none() {
            return false;
        }
        match vk {
            _ if k.is(Cmd::FindNext) => self.doc_find_step(1),
            _ if k.is(Cmd::FindPrev) => self.doc_find_step(-1),
            VK_ESCAPE => self.close_doc_find(),
            _ => return false,
        }
        true
    }

    pub(super) fn doc_find_char(&mut self, unit: u16) {
        let Some(f) = self.doc_find.as_mut().filter(|f| f.focused) else { return };
        if unit < 32 || unit == 127 {
            return;
        }
        f.field.edit.type_unit(unit);
        self.doc_find_changed();
        self.restart_caret();
    }

    /// The query changed (typed, pasted, deleted): find again and go to the first match from the page showing.
    pub(super) fn doc_find_changed(&mut self) {
        if self.doc_find_open() {
            self.doc_find_search(true);
        }
    }

    /// Pages' text came in: finds in those, keeping the current match. (Only those: a long document's pages come one
    /// by one, and searching all of it for each kept the window busy for as long as it was being read.)
    pub(super) fn doc_find_refresh(&mut self, came: &[(crate::engine::Key, usize)]) {
        if !self.doc_find_open() {
            return;
        }
        let Some(e) = self.text_doc() else { return };
        let file = (e.key.path.clone(), e.key.stamp);
        let (q, before) = match self.doc_find.as_ref() {
            Some(f) if f.file.as_ref() == Some(&file) && f.read.len() == e.page_count() => (f.field.edit.text(), f.current_match()),
            _ => return self.doc_find_search(false),
        };
        let found: Vec<(usize, Vec<(usize, usize)>)> =
            came.iter().filter(|(k, _)| k.stamp == file.1 && k.path == file.0).filter_map(|(_, p)| Some((*p, self.page_text_of(&e.key, *p)?.find(&q)))).collect();
        let here = self.pdf_page;
        let Some(f) = self.doc_find.as_mut() else { return };
        let mut new = false;
        for (p, m) in found {
            if f.read.get(p) == Some(&false) {
                f.read[p] = true;
                add_page(&mut f.matches, p, &m);
                new = true;
            }
        }
        if new {
            self.doc_find_settle(before, false, (here, 0, 0));
        }
    }

    fn doc_find_search(&mut self, typed: bool) {
        let doc = self.text_doc();
        let mut here = (self.pdf_page, 0, 0);
        let mut matches = Vec::new();
        let mut read = Vec::new();
        let q = self.doc_find.as_ref().map(|f| f.field.edit.text()).unwrap_or_default();
        let sheet = doc.is_none() && self.sheet_loaded();
        if sheet {
            matches = self.sheet_find(&q);
            if let Some(at) = self.sheet_here() {
                here = at;
            }
        }
        let file = match &doc {
            Some(e) => {
                for p in 0..e.page_count() {
                    let text = self.page_text_of(&e.key, p);
                    read.push(text.is_some());
                    if let Some(t) = text {
                        matches.extend(t.find(&q).into_iter().map(|(a, b)| (p, a, b)));
                    }
                }
                Some((e.key.path.clone(), e.key.stamp))
            }
            None if sheet => self.sheet_file(),
            None => None,
        };
        let Some(f) = self.doc_find.as_mut() else { return };
        let before = f.current_match();
        f.sheet = sheet;
        f.matches = matches;
        f.file = file;
        f.read = read;
        self.doc_find_settle(before, typed, here);
    }

    /// The matches changed: the current one stays (`before`), or it goes to the first from `here` on.
    fn doc_find_settle(&mut self, before: Option<(usize, usize, usize)>, typed: bool, here: (usize, usize, usize)) {
        let Some(f) = self.doc_find.as_mut() else { return };
        let mut jump = None;
        f.current = if f.matches.is_empty() {
            None
        } else if typed || before.is_none() {
            jump = if f.sheet { Some(f.matches.iter().position(|m| *m >= here).unwrap_or(0)) } else { first_from(&f.matches, here.0, &f.read) };
            jump
        } else {
            before.and_then(|b| f.matches.binary_search(&b).ok()).or(Some(0))
        };
        if let Some(i) = jump {
            self.show_find_match(i);
        }
        self.invalidate();
    }

    fn doc_find_step(&mut self, by: isize) {
        let here = self.pdf_page;
        let Some(f) = self.doc_find.as_mut() else { return };
        let n = f.matches.len();
        if n == 0 {
            return;
        }
        let i = match f.current {
            Some(c) => (c as isize + by).rem_euclid(n as isize) as usize,
            // Still reading: the nearest of the ones found so far.
            None => {
                let after = f.matches.partition_point(|m| m.0 < here);
                (after as isize + by.min(0)).rem_euclid(n as isize) as usize
            }
        };
        f.current = Some(i);
        self.show_find_match(i);
        self.invalidate();
    }

    /// Glides match `i` into view (its page becomes the current one).
    fn show_find_match(&mut self, i: usize) {
        if let Some(f) = self.doc_find.as_mut() {
            f.pop = Some(std::time::Instant::now());
        }
        if self.doc_find.as_ref().is_some_and(|f| f.sheet) {
            if let Some(&(s, r, c)) = self.doc_find.as_ref().and_then(|f| f.matches.get(i)) {
                self.sheet_show_cell(s, r as u32, c as u32);
            }
            return;
        }
        let Some(e) = self.text_doc() else { return };
        let Some(&(p, a, b)) = self.doc_find.as_ref().and_then(|f| f.matches.get(i)) else { return };
        let Some(page) = e.layout.as_ref().and_then(|l| l.pages.get(p)).copied() else { return };
        let Some(t) = self.page_text_of(&e.key, p) else { return };
        let rs = t.rects(a, b);
        if rs.is_empty() {
            return;
        }
        let (l, top, r, bot) = rs.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |m, q| (m.0.min(q.0), m.1.min(q.1), m.2.max(q.2), m.3.max(q.3)));
        // Some room round it, so it isn't left on the view's very edge.
        let pad = 48.0;
        self.view.show(crate::view::Rect {
            x: page.x + l as f64 - pad,
            y: page.y + top as f64 - pad,
            w: (r - l) as f64 + 2.0 * pad,
            h: (bot - top) as f64 + 2.0 * pad,
        });
        self.sync_page_to_view();
    }

    /// A press anywhere: in the find box it takes the keys (caret under the pointer); on the bar's other parts
    /// nothing (its buttons act on release); elsewhere the box lets the keys go, the bar staying open.
    pub(super) fn doc_find_press(&mut self, h: Option<Hit>, x: f32) {
        if !self.doc_find_open() {
            return;
        }
        match h {
            Some(Hit::DocFindField) => {
                self.cancel_page_entry();
                if let Some(f) = self.doc_find.as_mut() {
                    f.focused = true;
                }
                self.field_press(x, false);
            }
            Some(Hit::DocFind | Hit::DocFindButton(_)) => {}
            _ => {
                if let Some(f) = self.doc_find.as_mut() {
                    f.focused = false;
                }
                self.invalidate();
            }
        }
    }

    pub(super) fn doc_find_click(&mut self, button: u8) {
        match button {
            0 => self.doc_find_step(-1),
            1 => self.doc_find_step(1),
            _ => self.close_doc_find(),
        }
    }

    /// The bar, at the top right of the pages.
    pub(super) fn draw_doc_find(&mut self, g: &Gfx) {
        let Some((file, sheet)) = self.find_target() else { return };
        let Some(f) = self.doc_find.as_ref() else { return };
        // Opening: fades in, sliding down and growing from 97 %; closing, the same backwards, then it's gone.
        let k = match f.closing {
            Some(t) => {
                let p = crate::motion::popup(t);
                if p >= 1.0 {
                    self.doc_find = None;
                    return;
                }
                1.0 - p
            }
            None => crate::motion::popup(f.opened),
        };
        let open = f.open();
        // Another file came up with the bar open: find in that one.
        if open && f.file.as_ref() != Some(&file) {
            if let Some(e) = self.text_doc() {
                self.want_all_page_text(&e);
            }
            self.doc_find_search(false);
        }
        // Over a workbook, at the top right of its cells (the formula bar stays clear).
        let a = if sheet { self.sheet_grid_rect().unwrap_or_else(|| self.image_area()) } else { self.image_area() };
        let w = BAR_W.min(a.right - a.left - 24.0).max(200.0);
        let h = BAR_PAD * 2.0 + BAR_BTN;
        let r = rect(g.snap(a.right - 12.0 - w), g.snap(a.top + 8.0 - BAR_DROP * (1.0 - k)), w, h);
        g.push_fade(k, 0.97 + 0.03 * k, (r.left + r.right) / 2.0, r.top);
        let raised = theme::raised();
        ui::shadow(g, r, ui::R_SURFACE);
        g.fill_round(r, ui::R_SURFACE, rgb(raised.popup));
        ui::stroke(g, r, ui::R_SURFACE, rgb(raised.divider));
        // Going, it takes no presses (they reach what's under it).
        let hits_from = self.hits.len();
        self.hits.add(Hit::DocFind, r);
        let y = r.top + BAR_PAD;
        let close = rect(r.right - BAR_PAD - BAR_BTN, y, BAR_BTN, BAR_BTN);
        let next = rect(close.left - 2.0 - BAR_BTN, y, BAR_BTN, BAR_BTN);
        let prev = rect(next.left - BAR_BTN, y, BAR_BTN, BAR_BTN);
        let count = rect(prev.left - 4.0 - COUNT_W, y, COUNT_W, BAR_BTN);
        let field = rect(r.left + BAR_PAD, y, count.left - 4.0 - (r.left + BAR_PAD), BAR_BTN);
        let (n, cur, has_query, searching) = {
            let f = self.doc_find.as_ref().unwrap();
            (f.matches.len(), f.current, !f.field.edit.units().is_empty(), f.read.contains(&false))
        };
        let label = if !has_query {
            String::new()
        } else if n == 0 || (searching && cur.is_none()) {
            if searching { "Searching\u{2026}".into() } else { "No results".into() }
        } else {
            format!("{} of {}", cur.map_or(0, |c| c + 1), n)
        };
        g.text_tabular(&wide(&label), &g.fonts.body, count, rgb(raised.label), Align::Right);
        for (i, b, glyph) in [(0u8, prev, 0xE70Eu16), (1, next, 0xE70D), (2, close, 0xE711)] {
            let id = Hit::DocFindButton(i);
            let enabled = i == 2 || n > 0;
            self.hits.add(id, b);
            let st = self.state(id, enabled);
            let fg = ui::bar_button(g, b, ui::Kind::Subtle, &st);
            g.text(&[glyph], &g.fonts.icons, b, fg, Align::Center);
        }
        self.hits.add(Hit::DocFindField, field);
        let hover = self.state(Hit::DocFindField, true).hover;
        if let Some(f) = self.doc_find.as_mut() {
            f.rect = field;
            let focused = f.focused;
            // The buttons' corner, as they sit in the bar alike.
            f.field.draw_box(g, field, ui::R_SMALL, &raised, focused, hover);
            f.field.draw_text(g, field, &raised, focused, None);
            if f.field.edit.units().is_empty() {
                let hint = D2D_RECT_F { left: field.left + ui::FIELD_PAD, ..field };
                g.text(&wide(if sheet { "Find in workbook" } else { "Find in document" }), &g.fonts.body, hint, rgb(raised.label), Align::Left);
            }
        }
        g.pop_fade();
        if !open {
            self.hits.truncate(hits_from);
        }
    }

    /// A workbook's matched cells on sheet `s`: (row, column, current?), and how far the current one's pop is.
    pub(super) fn find_cells_on(&self, s: usize) -> (Vec<(u32, u32, bool)>, Option<f32>) {
        let Some(f) = self.doc_find.as_ref().filter(|f| f.open() && f.sheet) else { return (Vec::new(), None) };
        let cells = f.matches.iter().enumerate().filter(|(_, m)| m.0 == s).map(|(k, m)| (m.1 as u32, m.2 as u32, f.current == Some(k))).collect();
        let pop = f.pop.map(|p| p.elapsed().as_secs_f32() / POP_SECS).filter(|&t| t < 1.0 && crate::motion::enabled());
        (cells, pop)
    }

    /// The matches on page `i` (drawn at `r`, `scale` screen per page pixel), the current one brighter.
    pub(super) fn draw_find_matches(&self, g: &Gfx, e: &Rc<Entry>, i: usize, r: D2D_RECT_F, scale: f32) {
        let Some(f) = self.doc_find.as_ref().filter(|f| f.open() && !f.sheet) else { return };
        if f.file.as_ref() != Some(&(e.key.path.clone(), e.key.stamp)) || f.matches.is_empty() {
            return;
        }
        let pop = f.pop.map(|p| p.elapsed().as_secs_f32() / POP_SECS).filter(|&t| t < 1.0 && crate::motion::enabled());
        let Some(t) = self.page_text_of(&e.key, i) else { return };
        let start = f.matches.partition_point(|m| m.0 < i);
        for (k, &(p, a, b)) in f.matches.iter().enumerate().skip(start) {
            if p != i {
                break;
            }
            let current = f.current == Some(k);
            let mut c = g.photo_rgb(if current { CURRENT } else { MATCH });
            c.a = if current { CURRENT_ALPHA } else { MATCH_ALPHA };
            for (l, top, rr, bb) in t.rects(a, b) {
                let mut m = D2D_RECT_F { left: r.left + l * scale, top: r.top + top * scale, right: r.left + rr * scale, bottom: r.top + bb * scale };
                if let (true, Some(t)) = (current, pop) {
                    // The highlight swells a little and settles, as a ring closes on it from well round the word
                    // and a glow fills in behind it.
                    let k = crate::motion::ease_out(t);
                    let h = m.bottom - m.top;
                    let swell = (std::f32::consts::PI * t).sin() * (h * 0.18 + 1.5);
                    let grow = (1.0 - k) * (h * 1.6 + 14.0);
                    let big = D2D_RECT_F { left: m.left - grow, top: m.top - grow, right: m.right + grow, bottom: m.bottom + grow };
                    let mut glow = g.photo_rgb(CURRENT);
                    glow.a = 0.7 * k * (1.0 - t);
                    g.fill_round(big, 4.0 + grow * 0.3, glow);
                    let mut ring = g.photo_rgb(CURRENT);
                    ring.a = (1.0 - t).min(1.0);
                    g.outline_round(big, 4.0 + grow * 0.3, ring, 2.5);
                    m = D2D_RECT_F { left: m.left - swell, top: m.top - swell, right: m.right + swell, bottom: m.bottom + swell };
                }
                g.fill(m, c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_matches_go_in_reading_order() {
        let mut m = Vec::new();
        for p in [5, 7, 6, 0] {
            add_page(&mut m, p, &[(1, 3), (8, 10)]);
        }
        add_page(&mut m, 3, &[]);
        assert_eq!(m, [(0, 1, 3), (0, 8, 10), (5, 1, 3), (5, 8, 10), (6, 1, 3), (6, 8, 10), (7, 1, 3), (7, 8, 10)]);
    }

    #[test]
    fn find_starts_at_the_page_showing() {
        let m = [(1, 0, 3), (4, 0, 3), (7, 0, 3)];
        let all = [true; 10];
        assert_eq!(first_from(&m, 3, &all), Some(1));
        assert_eq!(first_from(&m, 4, &all), Some(1));
        // None after the page: round to the first.
        assert_eq!(first_from(&m, 8, &all), Some(0));
        assert_eq!(first_from(&[], 0, &all), None);
        // Pages still being read: page 3 may have one before page 4's, and pages 8 and 9 before page 1's.
        let mut some = all;
        some[3] = false;
        assert_eq!(first_from(&m, 3, &some), None);
        assert_eq!(first_from(&m, 4, &some), Some(1));
        some = all;
        some[9] = false;
        assert_eq!(first_from(&m, 8, &some), None);
    }
}
