//! What's been typed in the explorer's filter box before: a list under the box while it has the keys,
//! each with an X that forgets it. One list for every folder, tab and window, latest first, in `filter-history.txt` in the
//! data folder. A search is remembered when it's done with: Enter, Escape, the box's X, or the keys going elsewhere.

use super::explorer::EField;
use super::*;
use crate::theme;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Kept, and shown at once.
const KEEP: usize = 50;
const SHOW: usize = 8;
/// The list's narrowest: the box shrinks in a small pane.
const MIN_W: f32 = 240.0;

static LIST: Mutex<Vec<String>> = Mutex::new(Vec::new());
static READ: AtomicBool = AtomicBool::new(false);

fn file() -> Option<PathBuf> {
    crate::settings::data_dir().map(|d| d.join("filter-history.txt"))
}

fn list() -> Vec<String> {
    let mut l = LIST.lock().unwrap_or_else(|e| e.into_inner());
    if !READ.swap(true, Ordering::Relaxed) {
        if let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) {
            *l = text.lines().filter(|s| !s.trim().is_empty()).take(KEEP).map(String::from).collect();
        }
    }
    l.clone()
}

fn store(new: Vec<String>) {
    if let Some(f) = file() {
        if new.is_empty() {
            let _ = std::fs::remove_file(f);
        } else {
            let _ = std::fs::write(f, new.iter().map(|s| format!("{s}\n")).collect::<String>());
        }
    }
    READ.store(true, Ordering::Relaxed);
    *LIST.lock().unwrap_or_else(|e| e.into_inner()) = new;
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// `l` with `q` at the front. A single letter isn't worth keeping.
fn with(mut l: Vec<String>, q: &str) -> Vec<String> {
    let q = q.trim();
    if q.chars().count() < 2 || q.contains(['\n', '\r']) {
        return l;
    }
    l.retain(|x| !same(x, q));
    l.insert(0, q.to_string());
    l.truncate(KEEP);
    l
}

/// The ones to offer for what's typed: those with it in them, but not the very same.
fn matching(l: Vec<String>, typed: &str) -> Vec<String> {
    let t = typed.trim().to_lowercase();
    l.into_iter().filter(|x| x.to_lowercase() != t && x.to_lowercase().contains(&t)).take(SHOW).collect()
}

/// Settings > General's Clear all search history.
pub(super) fn clear() {
    store(Vec::new());
}

/// The list under the box. The focused pane's box alone has the keys, so there's one for the window.
#[derive(Default)]
pub(super) struct FilterPop {
    opened: Option<Instant>,
    closing: Option<Instant>,
    /// As last drawn: it closes looking so.
    shown: Vec<String>,
    panel: D2D_RECT_F,
    cursor: Option<usize>,
    /// Picked from: away until something's typed or the box is clicked.
    dismissed: bool,
}

impl App {
    /// The filter's text is done with: to the front of the history.
    pub(super) fn remember_filter(&mut self) {
        let q = self.explorer.filter.edit.text();
        let l = list();
        let new = with(l.clone(), &q);
        if new != l {
            store(new);
        }
    }

    pub(super) fn filter_pop_reset(&mut self) {
        self.filter_pop.cursor = None;
        self.filter_pop.dismissed = false;
    }

    fn filter_pop_items(&self) -> Vec<String> {
        if self.explorer.field != Some(EField::Filter) || self.filter_pop.dismissed || self.menu.is_some() || self.dialog.is_some() || self.page_open() {
            return Vec::new();
        }
        matching(list(), &self.explorer.filter.edit.text())
    }

    /// Up, Down, Enter and Delete in the list. The arrows go to it from an empty box; with something typed they're the
    /// files' as before. True when used.
    pub(super) fn filter_pop_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let items = self.filter_pop_items();
        let at = self.filter_pop.cursor.filter(|i| *i < items.len());
        match (vk, at) {
            _ if items.is_empty() => return false,
            (VK_DOWN, None) if self.explorer.filter.edit.units().is_empty() => self.filter_pop.cursor = Some(0),
            (VK_DOWN, Some(i)) => self.filter_pop.cursor = Some((i + 1).min(items.len() - 1)),
            (VK_UP, Some(i)) => self.filter_pop.cursor = i.checked_sub(1),
            (VK_RETURN, Some(i)) => self.filter_pop_pick(i),
            (VK_DELETE, Some(i)) => self.filter_pop_forget(i),
            _ => return false,
        }
        self.invalidate();
        true
    }

    pub(super) fn filter_pop_pick(&mut self, i: usize) {
        let Some(q) = self.filter_pop.shown.get(i).cloned() else { return };
        let mut edit = crate::textedit::TextEdit::new(&q);
        let n = edit.units().len();
        edit.select(n, n);
        self.explorer.filter.edit = edit;
        self.explorer_filter_changed();
        self.remember_filter();
        self.filter_pop.dismissed = true;
        self.restart_caret();
    }

    pub(super) fn filter_pop_forget(&mut self, i: usize) {
        let Some(q) = self.filter_pop.shown.get(i).cloned() else { return };
        let mut l = list();
        l.retain(|x| !same(x, &q));
        store(l);
        let left = self.filter_pop_items().len();
        self.filter_pop.cursor = self.filter_pop.cursor.filter(|_| left > 0).map(|c| c.min(left - 1));
        self.invalidate();
    }

    /// Whether it's still moving.
    pub(super) fn draw_filter_pop(&mut self, g: &Gfx) -> bool {
        let items = self.filter_pop_items();
        let anchor = self.hits.rect_of(Hit::ExplorerFilter);
        if let (false, Some(fr)) = (items.is_empty(), anchor) {
            let p = &mut self.filter_pop;
            p.closing = None;
            let opened = *p.opened.get_or_insert_with(Instant::now);
            let w = (fr.right - fr.left).max(MIN_W);
            let h = items.len() as f32 * super::explorer_view::popup_row() + 12.0;
            p.panel = D2D_RECT_F { left: g.snap((fr.right - w).max(8.0)), top: g.snap(fr.bottom + 4.0), right: fr.right, bottom: g.snap(fr.bottom + 4.0) + h };
            p.shown = items;
            let k = crate::motion::popup(opened);
            self.draw_filter_pop_at(g, k, true);
            return k < 1.0;
        }
        if self.filter_pop.opened.take().is_some() {
            self.filter_pop.closing = Some(Instant::now());
        }
        let Some(at) = self.filter_pop.closing else { return false };
        let k = 1.0 - crate::motion::popup(at);
        if k <= 0.0 {
            self.filter_pop.closing = None;
            return false;
        }
        self.draw_filter_pop_at(g, k, false);
        true
    }

    fn draw_filter_pop_at(&mut self, g: &Gfx, k: f32, live: bool) {
        let t = theme::raised();
        let row_h = super::explorer_view::popup_row();
        let panel = self.filter_pop.panel;
        let items = self.filter_pop.shown.clone();
        if live {
            self.hits.add(Hit::FilterPop, panel);
        }
        // From the box's corner, as a menu grows from what opened it.
        g.push_fade(k, 0.94 + 0.06 * k, panel.right, panel.top);
        ui::shadow(g, panel, ui::R_SURFACE);
        g.fill_round(panel, ui::R_SURFACE, rgb(t.popup));
        ui::stroke(g, panel, ui::R_SURFACE, rgb(t.divider));
        for (i, q) in items.iter().enumerate() {
            let row = rect(panel.left + 6.0, panel.top + 6.0 + i as f32 * row_h, panel.right - panel.left - 12.0, row_h);
            let x = rect(g.snap(row.right - 26.0), g.snap(row.top + (row_h - 22.0) / 2.0), 22.0, 22.0);
            let (id, xid) = (Hit::FilterPopRow(i), Hit::FilterPopForget(i));
            if live {
                self.hits.add(id, row);
                self.hits.add(xid, x);
            }
            // The row stays lit with the pointer on its X.
            let over = live && (self.hover == Some(id) || self.hover == Some(xid));
            let lit = if self.filter_pop.cursor == Some(i) { 1.0 } else { self.fades.hover(id, over) };
            if lit > 0.0 {
                g.fill_round(row, ui::R_SMALL, ui::ghost_fill(t, lit));
            }
            g.text(&[0xE81C], &g.fonts.body_icons, rect(row.left + 8.0, row.top, 18.0, row_h), rgb(t.placeholder), Align::Center);
            g.text(&wide(q), &g.fonts.body, rect(row.left + 34.0, row.top, (x.left - 6.0 - row.left - 34.0).max(0.0), row_h), rgb(t.text), Align::Left);
            let st = self.state(xid, true);
            let fg = ui::button_frame(g, x, ui::Kind::Subtle, &st);
            g.text(&[0xE711], &g.fonts.body_icons, x, fg, Align::Center);
        }
        g.pop_fade();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn latest_first_without_repeats() {
        let l = with(with(with(Vec::new(), "beach"), "ext:jpg"), " Beach ");
        assert_eq!(l, v(&["Beach", "ext:jpg"]));
        assert_eq!(with(l.clone(), "b"), l);
        assert_eq!(with(l.clone(), "  "), l);
        assert_eq!((0..80).fold(Vec::new(), |l, i| with(l, &format!("s{i}"))).len(), KEEP);
    }

    #[test]
    fn offers_what_has_the_typed_text() {
        let l = v(&["Beach", "ext:jpg", "beach 2025"]);
        assert_eq!(matching(l.clone(), ""), l);
        assert_eq!(matching(l.clone(), "BEA"), v(&["Beach", "beach 2025"]));
        assert_eq!(matching(l, "beach"), v(&["beach 2025"]));
    }
}
