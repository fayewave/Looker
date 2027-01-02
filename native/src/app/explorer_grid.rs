//! Explorer's other views: List (names flowing down, then across, scrolling sideways), Small
//! icons (names in rows), Tiles (a picture with the name, type and size beside it), and Medium, Large and Extra large
//! icons (thumbnails in a grid, the name under each). All are a grid of cells (`Grid`); Details (the list, its rows
//! 1-4 tall) and the columns are drawn elsewhere. Ctrl+wheel steps through them all by size (`explorer::ZOOM`).
//!
//! The cells are the list's rows by another shape: each records the same `Hit::ExplorerRow(vi)`, so clicks, drags,
//! menus, type-ahead and the drag label work as in the list. What the shape changes is here: the arrow keys (Left
//! and Right move along a line, Up and Down across), the selection rectangle and keeping the cursor in view.

use std::time::Instant;

use super::explorer::EField;
use super::explorer_view::{BAR_MARGIN, RowLook, SYNC_W, draw_sync_status, row_h, row_look, sync_status};
use super::*;
use crate::explorer::{self, Kind, Layout, Zoom};
use crate::motion;

/// How much a Ctrl+wheel step zooms while it eases: the view left grows (or shrinks) by this as it fades out, the
/// new one comes from the inverse to its own size.
const ZOOM_GROW: f32 = 1.2;

/// Ctrl+wheel's change of view on its way (the one curve, `motion::EASE`): the view left (its layout, height and
/// scroll) drawn fading out and zooming away from the pointer while the new one zooms in to its place. `s0`/`a0`:
/// the left view's scale and opacity when it started (a step taken mid-way carries on from where the last was).
#[derive(Clone, Copy, Debug)]
pub(super) struct ZoomFade {
    from: Layout,
    from_h: u8,
    from_scroll: f32,
    up: bool,
    at: (f32, f32),
    start: Instant,
    s0: f32,
    a0: f32,
}

impl ZoomFade {
    fn k(&self) -> f32 {
        if !motion::enabled() {
            return 1.0;
        }
        motion::progress(self.start)
    }

    fn grow(&self) -> f32 {
        if self.up { ZOOM_GROW } else { 1.0 / ZOOM_GROW }
    }

    /// The new view's scale and opacity now.
    fn incoming(&self) -> (f32, f32) {
        let k = self.k();
        let g = self.grow();
        (1.0 / g + (1.0 - 1.0 / g) * k, k)
    }

    /// The left view's scale and opacity now.
    fn outgoing(&self) -> (f32, f32) {
        let k = self.k();
        (self.s0 * (1.0 + (self.grow() - 1.0) * k), self.a0 * (1.0 - k))
    }
}

/// A grid's shape this frame: where it is, its cells' size, how many in a line, and which way lines go (`across`:
/// Explorer's List, filling down then across and scrolling sideways; else filling across then down).
#[derive(Clone, Debug)]
pub(super) struct Grid {
    pub list: D2D_RECT_F,
    pub cw: f32,
    pub ch: f32,
    pub per: usize,
    pub across: bool,
    /// The groups' headings' height: over each group's first line, or (`across`) along the top. 0 without groups.
    pub head: f32,
    /// The groups, in order (one, of everything, without): each starts a new line.
    pub parts: std::rc::Rc<[Part]>,
    /// All of it, along the lines.
    pub len: f32,
}

/// A group's cells: the first and past the last, where its first line is along the content, and how far they go (less
/// while it folds; a collapsed one's heading still has a column to itself in Explorer's List).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Part {
    pub start: usize,
    pub end: usize,
    pub at: f32,
    pub len: f32,
}

impl Grid {
    pub fn line_len(&self) -> f32 {
        if self.across { self.cw } else { self.ch }
    }

    fn view_len(&self) -> f32 {
        if self.across { self.list.right - self.list.left } else { self.list.bottom - self.list.top }
    }

    /// Its `n` cells in groups starting at `starts` (none: all together). `fold`: a group opening or closing, how many
    /// cells it has open, and how open it is.
    fn with_parts(mut self, starts: &[usize], n: usize, fold: Option<(usize, usize, f32)>) -> Grid {
        let line = self.line_len();
        if starts.is_empty() {
            self.head = 0.0;
            self.len = n.div_ceil(self.per.max(1)) as f32 * line;
            self.parts = [Part { start: 0, end: n, at: 0.0, len: self.len }].into();
            return self;
        }
        let mut at = 0.0;
        let mut parts = Vec::with_capacity(starts.len());
        for (k, &start) in starts.iter().enumerate() {
            if !self.across {
                at += self.head;
            }
            let end = starts.get(k + 1).copied().unwrap_or(n);
            let (cells, open) = fold.filter(|f| f.0 == k).map_or((end - start, 1.0), |f| (f.1, f.2));
            let lines = cells.div_ceil(self.per.max(1)) as f32;
            let len = if self.across { line + (lines - 1.0).max(0.0) * line * open } else { lines * line * open };
            parts.push(Part { start, end, at, len });
            at += len;
        }
        self.len = at;
        self.parts = parts.into();
        self
    }

    fn lines(&self, p: Part) -> usize {
        (p.end - p.start).div_ceil(self.per.max(1))
    }

    /// The group cell `i` is in, and its line and place along that there.
    fn place(&self, i: usize) -> (usize, usize, usize) {
        let k = self.parts.partition_point(|p| p.start <= i).saturating_sub(1);
        let j = i - self.parts.get(k).map_or(0, |p| p.start.min(i));
        (k, j / self.per.max(1), j % self.per.max(1))
    }

    /// Where cell `i`'s line starts along the content.
    fn line_at(&self, i: usize) -> f32 {
        let (k, line, _) = self.place(i);
        self.parts.get(k).map_or(0.0, |p| p.at) + line as f32 * self.line_len()
    }

    /// Which of group `p`'s cells (counted in it) have their lines in sight, from `a` to `b` along the content (and a line
    /// more).
    fn in_sight(&self, p: Part, a: f32, b: f32) -> std::ops::Range<usize> {
        let (len, lines) = (self.line_len(), self.lines(p));
        if lines == 0 || p.at > b + len || p.at + lines as f32 * len < a {
            return 0..0;
        }
        let lo = ((a - p.at) / len).floor().max(0.0) as usize;
        let hi = (((b - p.at) / len).ceil().max(0.0) as usize + 1).min(lines);
        lo.min(hi) * self.per..(hi * self.per).min(p.end - p.start)
    }

    /// Cell `j` of group `p`, `scroll` along the lines.
    fn cell(&self, p: Part, j: usize, scroll: f32) -> D2D_RECT_F {
        let pos = (j % self.per.max(1)) as f32;
        let at = p.at + (j / self.per.max(1)) as f32 * self.line_len() - scroll;
        let (x, y) = if self.across {
            (self.list.left + at, self.list.top + self.head + pos * self.ch)
        } else {
            (self.list.left + pos * self.cw, self.list.top + at)
        };
        rect(x, y, self.cw, self.ch)
    }

    /// A point in the grid's content (scroll included), from one on screen.
    fn content_point(&self, x: f32, y: f32, scroll: f32) -> (f32, f32) {
        if self.across { (x - self.list.left + scroll, y - self.list.top) } else { (x - self.list.left, y - self.list.top + scroll) }
    }

    /// The cells a rectangle in content coordinates crosses.
    fn cells_in(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<usize> {
        let (a0, a1, b0, b1) = if self.across { (x0, x1, y0 - self.head, y1 - self.head) } else { (y0, y1, x0, x1) };
        let (line_len, pos_len) = if self.across { (self.cw, self.ch) } else { (self.ch, self.cw) };
        let first_pos = (b0 / pos_len).floor().max(0.0) as usize;
        let last_pos = ((b1 / pos_len).floor().max(0.0) as usize).min(self.per.saturating_sub(1));
        let mut out = Vec::new();
        if a1 < 0.0 || b1 < 0.0 {
            return out;
        }
        for &p in self.parts.iter().filter(|p| p.at <= a1) {
            let first_line = ((a0 - p.at) / line_len).floor().max(0.0) as usize;
            let end_line = (((a1 - p.at) / line_len).floor() as usize + 1).min(self.lines(p));
            for line in first_line..end_line {
                for pos in first_pos..=last_pos {
                    let i = p.start + line * self.per + pos;
                    if i < p.end {
                        out.push(i);
                    }
                }
            }
        }
        out
    }

    /// How far an arrow key moves the cursor.
    pub fn step(&self, vk: VIRTUAL_KEY) -> isize {
        let per = self.per.max(1) as isize;
        match (vk, self.across) {
            (VK_LEFT, false) | (VK_UP, true) => -1,
            (VK_RIGHT, false) | (VK_DOWN, true) => 1,
            (VK_UP, false) | (VK_LEFT, true) => -per,
            (VK_DOWN, false) | (VK_RIGHT, true) => per,
            _ => 0,
        }
    }

    /// How far an arrow key moves the cursor from cell `i`: between groups, to the cell above or below, not that many
    /// cells on (a group's last line may be short).
    pub fn step_from(&self, vk: VIRTUAL_KEY, i: usize) -> isize {
        let d = self.step(vk);
        if d.unsigned_abs() < 2 && self.per > 1 || self.parts.len() < 2 {
            return d;
        }
        if d == 0 || matches!((vk, self.across), (VK_LEFT | VK_RIGHT, false) | (VK_UP | VK_DOWN, true)) {
            return d;
        }
        let (k, line, pos) = self.place(i);
        let p = self.parts[k];
        let to = if d > 0 {
            if line + 1 < self.lines(p) {
                (i + self.per).min(p.end - 1)
            } else {
                self.parts[k + 1..].iter().find(|n| n.end > n.start).map_or(i, |n| (n.start + pos).min(n.end - 1))
            }
        } else if line > 0 {
            i - self.per
        } else {
            self.parts[..k].iter().rev().find(|q| q.end > q.start).map_or(i, |&q| (q.start + (self.lines(q) - 1) * self.per + pos).min(q.end - 1))
        };
        to as isize - i as isize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(across: bool, starts: &[usize], n: usize) -> Grid {
        Grid { list: rect(0.0, 0.0, 300.0, 200.0), cw: 100.0, ch: 50.0, per: 3, across, head: 20.0, parts: [].into(), len: 0.0 }.with_parts(starts, n, None)
    }

    fn cell(g: &Grid, i: usize) -> D2D_RECT_F {
        let p = g.parts[g.place(i).0];
        g.cell(p, i - p.start, 0.0)
    }

    #[test]
    fn collapsed_groups() {
        // The second of three is collapsed, then the last too.
        let g = grid(false, &[0, 4, 4], 7);
        assert_eq!((g.len, cell(&g, 4).top), (3.0 * 20.0 + 3.0 * 50.0, 160.0));
        assert_eq!([g.step_from(VK_DOWN, 3), g.step_from(VK_UP, 4)], [1, -1]);
        let g = grid(false, &[0, 4, 4], 4);
        assert_eq!((g.len, g.step_from(VK_DOWN, 3), g.place(3).0), (160.0, 0, 0));
        assert!(g.cells_in(0.0, 125.0, 299.0, 160.0).is_empty());
        assert_eq!(g.in_sight(g.parts[1], 0.0, 500.0), 0..0);
        // Sideways, a collapsed one keeps a column for its heading.
        assert_eq!(grid(true, &[0, 4, 4], 7).parts.iter().map(|p| p.at).collect::<Vec<_>>(), [0.0, 200.0, 300.0]);
        // Half way: the ones after it are half way too.
        let g = Grid { parts: [].into(), ..g }.with_parts(&[0, 4, 4], 7, Some((1, 6, 0.5)));
        assert_eq!((g.parts[1].len, g.parts[2].at), (50.0, 210.0));
    }

    #[test]
    fn plain_cells_run_on() {
        let g = grid(false, &[], 8);
        assert_eq!((g.len, cell(&g, 4)), (150.0, rect(100.0, 50.0, 100.0, 50.0)));
        assert_eq!((g.in_sight(g.parts[0], 0.0, 60.0), g.in_sight(g.parts[0], 55.0, 60.0)), (0..8, 3..8));
        assert_eq!(g.cells_in(50.0, 10.0, 150.0, 60.0), [0, 1, 3, 4]);
        assert_eq!(g.step_from(VK_DOWN, 1), 3);
    }

    #[test]
    fn groups_start_new_lines() {
        // Four, one, three.
        let g = grid(false, &[0, 4, 5], 8);
        assert_eq!(g.len, 3.0 * 20.0 + 4.0 * 50.0);
        let tops: Vec<f32> = [0, 3, 4, 5].iter().map(|&i| cell(&g, i).top).collect();
        assert_eq!(tops, [20.0, 70.0, 140.0, 210.0]);
        assert_eq!(g.cells_in(0.0, 75.0, 299.0, 150.0), [3, 4]);
        assert!(g.cells_in(0.0, 0.0, 299.0, 15.0).iter().all(|&i| i < 3));
        assert_eq!([g.step_from(VK_DOWN, 1), g.step_from(VK_DOWN, 3), g.step_from(VK_DOWN, 4), g.step_from(VK_DOWN, 6)], [2, 1, 1, 0]);
        assert_eq!([g.step_from(VK_UP, 6), g.step_from(VK_UP, 4), g.step_from(VK_UP, 0), g.step_from(VK_RIGHT, 3)], [-2, -1, 0, 1]);
        assert_eq!((g.in_sight(g.parts[0], 130.0, 160.0), g.in_sight(g.parts[2], 130.0, 160.0)), (0..0, 0..3));
        // Sideways: the headings are along the top, a group to a column.
        let g = grid(true, &[0, 4, 5], 8);
        assert_eq!((g.len, cell(&g, 4)), (400.0, rect(200.0, 20.0, 100.0, 50.0)));
    }
}

impl App {
    /// Ctrl+wheel over the explorer: the next view bigger (`up`) or smaller, Details' heights among them (as
    /// Explorer's, with Looker's taller rows). Column view steps its rows' height only.
    /// The wheel with Ctrl over the files: a step per notch (a touchpad's travel adds up to one), zoomed about the
    /// pointer at (x, y).
    pub(super) fn explorer_zoom_wheel(&mut self, delta: f32, x: f32, y: f32) {
        let e = &mut self.explorer;
        if e.zoom_wheel != 0.0 && e.zoom_wheel.signum() != delta.signum() {
            e.zoom_wheel = 0.0;
        }
        e.zoom_wheel += delta;
        while self.explorer.zoom_wheel.abs() >= 120.0 {
            let up = self.explorer.zoom_wheel > 0.0;
            self.explorer.zoom_wheel -= 120.0f32.copysign(self.explorer.zoom_wheel);
            self.explorer_zoom(up, Some((x, y)));
        }
    }

    /// The next view bigger or smaller; `at`, the pointer, which the change zooms about (and whose row stays under
    /// it).
    pub(super) fn explorer_zoom(&mut self, up: bool, at: Option<(f32, f32)>) {
        let look = &self.explorer.look;
        // Columns' rows don't grow any more (they stepped through the heights until 3.1.75.0).
        if look.layout == Layout::Columns {
            return;
        }
        let now = if look.layout == Layout::List { Zoom::Details(1) } else { Zoom::View(look.layout) };
        let pos = at;
        let at = explorer::ZOOM.iter().position(|z| *z == now).unwrap_or(2);
        let to = if up { (at + 1).min(explorer::ZOOM.len() - 1) } else { at.saturating_sub(1) };
        if to == at {
            return;
        }
        // What's drawn now, to fade out under the new view (from where a step still easing has got to).
        let (from, from_h) = (self.explorer.look.layout, self.explorer.look.height);
        let (from_scroll, _) = self.explorer.scroll_now();
        let (s0, a0) = match self.explorer.zoom_fade {
            Some(z) if z.k() < 1.0 => z.incoming(),
            _ => (1.0, 1.0),
        };
        let under = pos.and_then(|(x, y)| match self.hits.at(x, y) {
            Some(Hit::ExplorerRow(vi) | Hit::RowArrow(vi) | Hit::RowSize(vi)) => Some((vi, x, y)),
            _ => None,
        });
        let under_path = under.and_then(|(vi, ..)| self.explorer.row(vi)).map(|r| r.path.clone());
        match explorer::ZOOM[to] {
            Zoom::Details(h) => {
                self.set_layout(Layout::List);
                self.set_row_height(h);
            }
            Zoom::View(l) => self.set_layout(l),
        }
        // (Its place now: folders open in Details close for the other views. One that was in such a folder is gone.)
        let under = under.and_then(|(_, x, y)| Some((self.explorer.index_of(under_path.as_deref()?)?, x, y)));
        // The row under the pointer stays under it; else the cursor's row stays in sight in its new shape.
        self.explorer.zoom_anchor = under;
        self.explorer.reveal = if under.is_some() { None } else { self.explorer.cursor.as_deref().and_then(|c| self.explorer.index_of(c)) };
        self.explorer.zoom_fade = (motion::enabled() && !self.columns_on()).then(|| {
            let at = pos.unwrap_or_else(|| {
                let l = self.explorer.list_geom.map_or(D2D_RECT_F::default(), |(l, _, _)| l);
                ((l.left + l.right) / 2.0, (l.top + l.bottom) / 2.0)
            });
            ZoomFade { from, from_h, from_scroll, up, at, start: Instant::now(), s0, a0 }
        });
        self.invalidate();
    }

    /// The files in the view's layout: the columns, a grid view or Details.
    fn draw_files(&mut self, g: &Gfx, body: D2D_RECT_F) -> bool {
        self.fit_groups();
        if self.columns_on() {
            self.draw_columns(g, body)
        } else if self.explorer.look.layout.is_grid() {
            self.draw_grid(g, body)
        } else {
            self.draw_list(g, body)
        }
    }

    /// `draw_files`, with a Ctrl+wheel change easing in: the view left drawn first (its own layout, height and
    /// scroll; its hits dropped) fading out as it zooms away from the pointer, the new one over it zooming in to
    /// its place, both inside the list's area; the filter and count under them drawn once, still.
    pub(super) fn draw_files_zooming(&mut self, g: &Gfx, body: D2D_RECT_F) -> bool {
        let z = match self.explorer.zoom_fade {
            Some(z) if z.k() < 1.0 && !self.columns_on() => z,
            _ => {
                self.explorer.zoom_fade = None;
                return self.draw_files(g, body);
            }
        };
        let footer_top = body.bottom - self.footer_room();
        let area = D2D_RECT_F { bottom: footer_top, ..body };
        let (ax, ay) = z.at;
        let (s_out, a_out) = z.outgoing();
        let (s_in, a_in) = z.incoming();
        // The view left, in its own shape for a moment.
        let e = &mut self.explorer;
        let kept = (e.look.layout, e.look.height, e.scroll, e.anim.take(), e.reveal.take(), e.zoom_anchor.take(), e.max_scroll);
        e.look.layout = z.from;
        e.look.height = z.from_h;
        e.scroll = z.from_scroll;
        let mark = self.hits.len();
        if a_out > 0.004 {
            g.push_clip(area);
            g.push_fade(a_out, s_out, ax, ay);
            self.draw_files(g, body);
            g.pop_fade();
            g.pop_clip();
        }
        self.hits.truncate(mark);
        let e = &mut self.explorer;
        (e.look.layout, e.look.height, e.scroll, e.anim, e.reveal, e.zoom_anchor, e.max_scroll) = kept;
        e.grid = None;
        // The new one, pressed and hovered as drawn when it's settled.
        g.push_clip(area);
        g.push_fade(a_in, s_in, ax, ay);
        self.draw_files(g, body);
        g.pop_fade();
        g.pop_clip();
        self.draw_footer(g, body, footer_top, body.right - body.left >= 420.0);
        true
    }

    /// An arrow key in the explorer: in a grid, along or across its lines; in Details, Up and Down a row. False when
    /// it does nothing here (Left and Right in Details).
    pub(super) fn explorer_arrow(&mut self, vk: VIRTUAL_KEY) -> bool {
        let d = match &self.explorer.grid {
            // (0 at the first or last line of all: nowhere to go, but the key is still the list's.)
            Some(g) if self.explorer.sections.len() > 1 && g.step(vk) != 0 => match self.explorer.cursor.as_deref().and_then(|c| self.explorer.index_of(c)) {
                Some(i) if g.step_from(vk, i) == 0 => return true,
                Some(i) => g.step_from(vk, i),
                None => g.step(vk),
            },
            Some(g) => g.step(vk),
            None => match vk {
                VK_UP => -1,
                VK_DOWN => 1,
                _ => 0,
            },
        };
        if d == 0 {
            return false;
        }
        self.explorer_move(d);
        true
    }

    /// The grid's selection rectangle: pressed (in content coordinates, scroll included).
    pub(super) fn grid_marquee_press(&mut self, g: Grid, x: f32, y: f32) {
        let (scroll, _) = self.explorer.scroll_now();
        let add = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let before = if add { self.explorer.selected.clone() } else { Default::default() };
        self.explorer.marquee = Some(super::explorer::Marquee { start: g.content_point(x, y, scroll), pointer: (x, y), active: false, before, rows: None });
    }

    /// The grid's selection rectangle moved: the cells it crosses are selected (the grid scrolling when it's dragged
    /// past the edge its lines run to).
    pub(super) fn grid_marquee_move(&mut self, g: Grid, x: f32, y: f32) {
        let (scroll, _) = self.explorer.scroll_now();
        let Some(m) = &mut self.explorer.marquee else { return };
        m.pointer = (x, y);
        let (sx, sy) = m.start;
        if !m.active {
            let (px, py) = g.content_point(x, y, scroll);
            if (px - sx).abs() + (py - sy).abs() <= 5.0 {
                return;
            }
            m.active = true;
        }
        let out = if g.across {
            if x < g.list.left { x - g.list.left } else if x > g.list.right { x - g.list.right } else { 0.0 }
        } else if y < g.list.top {
            y - g.list.top
        } else if y > g.list.bottom {
            y - g.list.bottom
        } else {
            0.0
        };
        if out != 0.0 {
            let e = &mut self.explorer;
            let (now, _) = e.scroll_now();
            e.anim = None;
            e.scroll = (now + out * 0.5).clamp(0.0, e.max_scroll.max(0.0));
        }
        let (scroll, _) = self.explorer.scroll_now();
        let (px, py) = g.content_point(x.clamp(g.list.left, g.list.right), y.clamp(g.list.top, g.list.bottom), scroll);
        let hits = g.cells_in(sx.min(px), sy.min(py), sx.max(px), sy.max(py));
        let cursor = hits.last().copied();
        self.marquee_select(hits, cursor);
    }

    /// The grid views: cells laid out for the view, the same row states as the list (pressed, selected, several
    /// selected, hovered, the cursor), the filter and count under it. True while anything moves.
    pub(super) fn draw_grid(&mut self, g: &Gfx, body: D2D_RECT_F) -> bool {
        let t = theme::t();
        let layout = self.explorer.look.layout;
        let wide_footer = body.right - body.left >= 420.0;
        let footer_h = self.footer_room();
        // The cells run on under the floating bar, but for Explorer's List, which scrolls sideways
        // and so stops above it; scrolling counts only what's above it (`under`).
        let compact = layout == Layout::Compact;
        let list = D2D_RECT_F { left: body.left + BAR_MARGIN, top: body.top + 6.0, right: body.right - BAR_MARGIN - ui::SCROLL_W - 2.0, bottom: if compact { body.bottom - footer_h - 10.0 } else { body.bottom } };
        let under = if compact { 0.0 } else { footer_h };
        let (lw, lh) = ((list.right - list.left).max(1.0), (list.bottom - list.top).max(1.0));
        self.hits.add(Hit::ExplorerList, D2D_RECT_F { left: body.left, right: body.right, top: list.top, bottom: list.bottom });
        self.explorer.drop_area = Some(D2D_RECT_F { bottom: (list.bottom - under).max(list.top), ..list });
        self.explorer.cell_tips.clear();
        // Each view's cell: Explorer's List a fixed width down the height; the rest spread to fill the width.
        let rh = row_h();
        let (cw, ch, across) = match layout {
            Layout::Compact => (240.0, rh, true),
            Layout::SmallIcons => (220.0, rh, false),
            Layout::Tiles => (280.0, 72.0, false),
            Layout::Icons(s) => (s.px() + 28.0, s.px() + 52.0, false),
            _ => (220.0, rh, false),
        };
        let starts: Vec<usize> = self.explorer.sections.iter().map(|s| s.start).collect();
        let head = if starts.is_empty() { 0.0 } else { super::explorer_groups::head_h() };
        let (per, cw) = if across {
            ((((lh - head) / ch).floor() as usize).max(1), cw)
        } else {
            let per = ((lw / cw).floor() as usize).max(1);
            (per, lw / per as f32)
        };
        let n = self.explorer.view.len();
        // A group opening or closing, and arrows turning over (a folder's fold is only Details').
        let fold = self.explorer.fold.take().filter(|f| f.group.is_some()).and_then(|f| f.shown().map(|k| (f, k)));
        let turn = self.explorer.turn.take().and_then(|t| t.shown().map(|k| (t, k)));
        let folding = fold.as_ref().and_then(|(f, k)| Some((f.group?, f.rows, *k)));
        let grid = Grid { list, cw, ch, per, across, head, parts: [].into(), len: 0.0 }.with_parts(&starts, n, folding);
        self.explorer.grid = Some(grid.clone());
        // Details' geometry isn't this frame's (its selection rectangle and press rules go by `grid`).
        self.explorer.list_geom = Some((list, ch, (list.left, list.right)));
        let content = grid.len;
        let drawn = grid.view_len();
        let view = (drawn - under).max(1.0);
        self.explorer.max_scroll = (content - view).max(0.0);
        if let Some((i, ax, ay)) = self.explorer.zoom_anchor.take() {
            // The view changed under the pointer: the cell that was there stays on its line.
            let line = grid.line_at(i);
            let a = if across { ax - list.left } else { ay - list.top };
            self.explorer.reveal = None;
            self.explorer.anim = None;
            self.explorer.scroll = (line + grid.line_len() / 2.0 - a).clamp(0.0, self.explorer.max_scroll);
        }
        if let Some(i) = self.explorer.reveal.take() {
            let line = grid.line_at(i);
            // (A group's first line brings its heading along.)
            let top = if !across && grid.place(i).1 == 0 { line - grid.head } else { line };
            let (cur, _) = self.explorer.scroll_now();
            let to = if top < cur { top } else if line + grid.line_len() > cur + view { line + grid.line_len() - view } else { cur };
            self.explorer.anim = None;
            self.explorer.scroll = to.clamp(0.0, self.explorer.max_scroll);
        }
        let (scroll, moving) = self.explorer.scroll_now();
        let scroll = scroll.clamp(0.0, self.explorer.max_scroll);
        // The groups as drawn: a closing one still has its cells (`Fold::ghosts`), cut off as it folds.
        let parts: Vec<(Part, Option<D2D_RECT_F>, bool)> = grid
            .parts
            .iter()
            .enumerate()
            .map(|(k, &p)| match &fold {
                Some((f, open)) if f.group == Some(k) => {
                    let cut = if across {
                        rect(list.left + p.at - scroll, list.top + head, p.len, per.min(f.rows) as f32 * ch * open)
                    } else {
                        rect(body.left, list.top + p.at - scroll, body.right - body.left, p.len)
                    };
                    (if f.closing { Part { end: p.start + f.ghosts.len(), ..p } } else { p }, Some(cut), f.closing)
                }
                _ => (p, None, false),
            })
            .collect();
        let keys = self.fades.get(Hit::Tab(u8::MAX), self.explorer.focused);
        let target = self.explorer.row_drag.as_ref().filter(|d| d.active).and_then(|d| d.target.clone());
        let hover_tint = ui::hover_tint();
        let mut lazy_wanted = Vec::new();
        let mut synced = Vec::new();

        g.push_clip(D2D_RECT_F { left: body.left, right: body.right, ..list });
        if n == 0 && self.explorer.sections.is_empty() {
            self.draw_empty(g, list);
        }
        // Every other row a shade apart, as Details', in the views whose cells are one line of text:
        // one band under all of a row's cells.
        let stripes = self.settings.explorer_stripes && matches!(layout, Layout::SmallIcons | Layout::Compact);
        let row_of = |j: usize| if across { j % per } else { j / per };
        for &(p, cut, _) in parts.iter().filter(|(p, ..)| stripes && p.end > p.start) {
            let n = p.end - p.start;
            let shown = grid.in_sight(p, scroll, scroll + drawn);
            if shown.is_empty() {
                continue;
            }
            if let Some(cut) = cut {
                g.push_clip(cut);
            }
            let rows = if across { 0..per.min(n) } else { shown.start / per..shown.end.div_ceil(per) };
            for row in rows.filter(|r| r % 2 == 1) {
                // The first and last cells in it.
                let (a, b) = if across { (row, row + (n - 1 - row) / per * per) } else { (row * per, ((row + 1) * per).min(n) - 1) };
                let (a, b) = (grid.cell(p, a, scroll), grid.cell(p, b, scroll));
                let (left, right) = ((a.left + 2.0).max(body.left - 20.0), (b.right - 2.0).min(body.right + 20.0));
                if right > left {
                    ui::surface(g, rect(left, g.snap(a.top) + 1.0, right - left, ch - 2.0), ui::CONTROL_R, rgb(t.stripe), theme::glass_card());
                }
            }
            if cut.is_some() {
                g.pop_clip();
            }
        }
        for (k, p) in grid.parts.iter().enumerate().take(starts.len()) {
            // Over its first line, or along the top of its columns.
            let r = if across {
                rect(list.left + p.at - scroll, list.top, p.len - 12.0, grid.head)
            } else {
                rect(list.left, g.snap(list.top + p.at - grid.head - scroll), lw, grid.head)
            };
            if r.right > body.left && r.left < body.right && r.bottom > list.top && r.top < list.bottom {
                self.draw_group_head(g, r, k, list, turn.as_ref());
            }
        }
        let mut burst = None;
        let cells = parts.iter().flat_map(|&(p, cut, ghosts)| grid.in_sight(p, scroll, scroll + drawn).map(move |j| (p, j, cut, ghosts)));
        for (p, j, cut, ghost) in cells {
            // (No row has this number: a closing group's cells take no hover or press.)
            let vi = if ghost { usize::MAX } else { p.start + j };
            let r = if ghost { fold.as_ref().and_then(|(f, _)| f.ghosts.get(j)).map(|g| g.0.clone()) } else { self.explorer.row(vi).cloned() };
            let Some(r) = r else { continue };
            let cell = grid.cell(p, j, scroll);
            let cell = rect(g.snap(cell.left), g.snap(cell.top), cell.right - cell.left, cell.bottom - cell.top);
            let shape = D2D_RECT_F { left: cell.left + 2.0, top: cell.top + 1.0, right: cell.right - 2.0, bottom: cell.bottom - 1.0 };
            if self.launching(&r.path) {
                burst = Some(shape);
            }
            let edge = cut.unwrap_or(list);
            let visible = D2D_RECT_F {
                left: shape.left.max(list.left),
                top: shape.top.max(list.top),
                right: shape.right.min(list.right).min(edge.right),
                bottom: shape.bottom.min(list.bottom).min(edge.bottom),
            };
            if cut.is_some() && (visible.bottom <= visible.top || visible.right <= visible.left) {
                continue;
            }
            if let Some(cut) = cut {
                g.push_clip(cut);
            }
            if !ghost && visible.bottom > visible.top && visible.right > visible.left {
                self.hits.add(Hit::ExplorerRow(vi), visible);
            }
            let selected = self.explorer.is_selected(&r.path);
            let cursor = self.explorer.cursor.as_deref().is_some_and(|c| explorer::same_path(c, &r.path));
            let hovered = self.hover == Some(Hit::ExplorerRow(vi)) && target.is_none();
            let hover = self.fades.hover(Hit::ExplorerRow(vi), hovered);
            let pressed = hovered && self.pressed == Some(Hit::ExplorerRow(vi)) && !self.explorer.row_drag.as_ref().is_some_and(|d| d.active);
            let is_target = target.as_deref().is_some_and(|p| explorer::same_path(p, &r.path));
            let renaming = self.explorer.rename.as_ref().is_some_and(|(p, _)| explorer::same_path(p, &r.path));
            if selected || is_target {
                ui::surface(g, shape, ui::CONTROL_R, if is_target { rgb(theme::dim(t.selected, theme::glass_dim())) } else if renaming { ui::renaming_fill() } else { ui::selected_fill(keys, hover) }, theme::glass_card());
            } else if hover > 0.0 {
                ui::surface_over(g, shape, ui::CONTROL_R, if stripes && row_of(j) % 2 == 1 { t.stripe } else { t.sidebar }, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..hover_tint }, theme::glass_card());
            }
            if pressed {
                g.fill_round(shape, ui::CONTROL_R, ui::pressed_fill());
            }
            let at_cursor = if cursor { keys } else { 0.0 };
            if is_target {
                ui::stroke(g, shape, ui::CONTROL_R, rgb(t.accent));
            } else {
                ui::row_line(g, shape, ui::CONTROL_R, at_cursor);
            }
            let faded = if r.hidden || self.explorer.is_cut(&r.path) { ui::FADED } else { 1.0 };
            let ink = |c: u32| gfx::rgba(if selected && !renaming { ui::picked_ink(c) } else { c }, faded);
            let meta = explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).cloned());
            if r.shell.is_none() && crate::syncstatus::synced(&r.path) {
                synced.push(r.path.clone());
            }
            let status = sync_status(&r).filter(|_| self.settings.cloud_icons);
            // Where the picture and the name go in this view.
            let (ib, name_r, more) = match layout {
                Layout::Icons(s) => {
                    let px = s.px();
                    let ib = rect(cell.left + (cell.right - cell.left - px) / 2.0, cell.top + 6.0, px, px);
                    (ib, rect(cell.left + 6.0, ib.bottom + 4.0, cell.right - cell.left - 12.0, 36.0), false)
                }
                Layout::Tiles => {
                    let ib = rect(cell.left + 10.0, cell.top + (ch - 52.0) / 2.0, 52.0, 52.0);
                    (ib, rect(ib.right + 10.0, cell.top + 10.0, cell.right - ib.right - 18.0, 18.0), true)
                }
                _ => {
                    let ib = rect(cell.left + 8.0, cell.top + (ch - 18.0) / 2.0, 22.0, 18.0);
                    (ib, rect(ib.right + 8.0, cell.top, cell.right - ib.right - 14.0, ch), false)
                }
            };
            let icon_h = ib.bottom - ib.top;
            let RowLook { badge, is_audio, is_text, .. } = row_look(&r, icon_h);
            if r.kind == Kind::Image && !is_audio {
                if !is_text {
                    // The cell's own pixels (Extra large is 256 DIPs: 384 px at 150 %), in steps of 64.
                    let want = (((ib.right - ib.left) * self.scale() / 64.0).ceil() as u32 * 64).clamp(64, 512);
                    self.thumbs.want(&r.path, r.stamp, want, r.cloud, selected);
                }
                if badge {
                    lazy_wanted.push((r.path.clone(), r.stamp, r.cloud));
                }
            }
            let cap = if matches!(layout, Layout::Icons(_) | Layout::Tiles) { 256.0 } else { 48.0 };
            self.draw_row_icon_sized(g, &r, ib, false, faded, meta.as_deref(), cap);
            if renaming {
                // Beside an icon (not under one) its text starts where the name was.
                let pad = if matches!(layout, Layout::Icons(_)) { 2.0 } else { crate::ui::FIELD_PAD };
                let fr = rect(name_r.left - pad, name_r.top + if matches!(layout, Layout::Icons(_)) { 0.0 } else { (name_r.bottom - name_r.top - 22.0) / 2.0 }, name_r.right - name_r.left + pad + 2.0, 22.0);
                // Under an icon the name stays centred as it's typed, starting where it was (while it fits).
                let fr = match (layout, self.explorer.rename.as_ref()) {
                    (Layout::Icons(_), Some((_, f))) => {
                        let w = g.measure(f.edit.units(), &g.fonts.body);
                        let left = g.snap((name_r.left + name_r.right - w) / 2.0) - crate::ui::FIELD_PAD;
                        D2D_RECT_F { left: left.max(fr.left), ..fr }
                    }
                    _ => fr,
                };
                self.hits.add(Hit::ExplorerRename, fr);
                let focused_field = self.explorer.field == Some(EField::Rename);
                if let Some((_, f)) = self.explorer.rename.as_mut() {
                    // No box: the name's own row or cell, with the selection and caret in it.
                    let caret = f.draw_text(g, fr, theme::t(), focused_field, None);
                    if focused_field {
                        self.caret_rect = caret;
                    }
                }
            } else {
                match layout {
                    // Under the picture, centred, two lines at most.
                    Layout::Icons(_) => g.text(&wide(&r.name), &g.fonts.body_wrap, name_r, ink(t.text), Align::Center),
                    // (Short of its status and tags, where they're beside it.)
                    _ => {
                        let tag = self.explorer.tags.get(&r.path);
                        let marks = if more { 0.0 } else { status.map_or(0.0, |_| SYNC_W) + if tag.favourite { 18.0 } else { 0.0 } + if tag.colour.is_some() { 14.0 } else { 0.0 } };
                        g.text(&wide(&r.name), &g.fonts.body, D2D_RECT_F { right: (name_r.right - marks).max(name_r.left), ..name_r }, ink(t.text), Align::Left);
                    }
                }
            }
            // Tiles: the type, then the size (a file) or the date (a folder), dimmer.
            if more {
                let second = r.type_name();
                let third = if r.is_folder() { super::explorer_view::cell_text(&r, explorer::ColKind::Modified, meta.as_deref()) } else { format_bytes(r.size) };
                g.text(&wide(&second), &g.fonts.body, rect(name_r.left, name_r.bottom + 1.0, name_r.right - name_r.left, 18.0), ink(t.placeholder), Align::Left);
                g.text_tabular(&wide(&third), &g.fonts.body, rect(name_r.left, name_r.bottom + 19.0, name_r.right - name_r.left, 18.0), ink(t.placeholder), Align::Left);
            }
            // Its tags, at the cell's top right.
            let tag = self.explorer.tags.get(&r.path);
            let mut tx = cell.right - 8.0;
            if let Some(s) = status {
                let sr = rect(tx - 14.0, cell.top + 4.0, 14.0, 14.0);
                draw_sync_status(g, sr, s, faded);
                if hovered {
                    self.explorer.cell_tips.push((sr, s.label().into()));
                }
                tx -= SYNC_W;
            }
            if tag.favourite {
                g.text(&[0xE735], &g.fonts.small_icons, rect(tx - 14.0, cell.top + 4.0, 14.0, 14.0), rgb(0xF2C94C), Align::Center);
                tx -= 18.0;
            }
            if let Some(ci) = tag.colour {
                g.fill_round(rect(tx - 9.0, cell.top + 7.0, 8.0, 8.0), 4.0, rgb(explorer::COLOURS[ci as usize].1));
            }
            if hovered {
                self.explorer.cell_tips.push((shape, r.name.clone()));
            }
            if cut.is_some() {
                g.pop_clip();
            }
        }
        let folding = fold.is_some() || turn.is_some();
        self.explorer.fold = fold.map(|(f, _)| f);
        self.explorer.turn = turn.map(|(t, _)| t);
        let bursting = self.draw_burst(g, burst, 5.0);
        g.pop_clip();
        crate::syncstatus::show(self.hwnd.0 as isize, self.explorer.pane_key(), synced);
        self.sync_icons_drawn();
        if !lazy_wanted.is_empty() {
            self.want_meta(&lazy_wanted);
        }
        // The selection rectangle, from its press (in the grid's content) to the pointer.
        let live = self.explorer.marquee.as_ref().filter(|m| m.active).map(|m| {
            let (x0, y0) = if across { (m.start.0 - scroll + list.left, m.start.1 + list.top) } else { (m.start.0 + list.left, m.start.1 - scroll + list.top) };
            let (x1, y1) = m.pointer;
            D2D_RECT_F { left: x0.min(x1).max(list.left), top: y0.min(y1).max(list.top), right: x0.max(x1).min(list.right), bottom: y0.max(y1).min(list.bottom) }
        });
        self.draw_marquee(g, live);
        // The scrollbar: down the right (dragged as the list's), or along the bottom for List (shown only).
        if self.explorer.max_scroll > 0.0 {
            if across {
                let thumb_w = (view * view / content).max(28.0);
                let tx = list.left + (view - thumb_w) * scroll / self.explorer.max_scroll;
                ui::scroll_thumb(g, rect(tx, list.bottom + 4.0, thumb_w, ui::SCROLL_W), 0.0);
            } else {
                let track = rect(body.right - BAR_MARGIN - ui::SCROLL_W - 2.0, list.top, BAR_MARGIN + ui::SCROLL_W + 2.0, view);
                self.hits.add(Hit::ExplorerThumb, track);
                let thumb_h = (view * view / content).max(28.0);
                let ty = list.top + (view - thumb_h) * scroll / self.explorer.max_scroll;
                let held = self.explorer.thumb_drag.is_some();
                let lit = self.fades.hover(Hit::ExplorerThumb, held || self.hover == Some(Hit::ExplorerThumb));
                ui::scroll_thumb(g, rect(body.right - BAR_MARGIN - ui::SCROLL_W, ty, ui::SCROLL_W, thumb_h), lit);
            }
        }
        self.draw_footer(g, body, body.bottom - footer_h, wide_footer);
        moving || bursting || folding
    }
}
