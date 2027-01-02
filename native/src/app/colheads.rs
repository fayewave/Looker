//! A list's column headers, one system for the explorer's list and an archive's: a click sorts, a drag moves the column
//! (its cells come along, the others ease aside), an edge drags it wider or narrower, and a right-click has the menu
//! that picks which show. `Heads` is a list's own state; which columns it has and how wide is its owner's.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::*;
use crate::explorer::ColKind;
use crate::motion::Ease;

/// The headers' row.
pub(super) const HEADER: f32 = 26.0;
/// Name's narrowest while there's room: past it every column shrinks together, and an edge drag stops there too (it
/// let Name go to 120, so a drag past 160 made the last column vanish).
pub(super) const NAME_MIN: f32 = 160.0;
/// A press on a header moved this far is a drag, not a click.
const DRAG_START: f32 = 5.0;

/// Columns in order, each with its width (Name's is what the others leave).
pub(super) type Cols = Vec<(ColKind, f32)>;

/// A column header dragged along the headers (its cells come with it).
pub(super) struct HeaderDrag {
    idx: usize,
    start_x: f32,
    x: f32,
    /// Where in the header the pointer took hold of it.
    grab: f32,
    pub active: bool,
    /// Where it would land: before the other shown column at this position (worked out as it's drawn).
    insert: usize,
}

/// A column edge being dragged: which column's right edge (its place among the shown ones), where the
/// press was, and every shown column's index and width then.
pub(super) struct ColResize {
    pos: usize,
    x0: f32,
    widths: Vec<(usize, ColKind, f32)>,
    /// The squeeze at the press (`Heads::scale`): `widths` are unsqueezed, the pointer's travel divided by it.
    scale: f32,
}

/// A column as drawn this frame (eased, or following the pointer while it's dragged).
#[derive(Clone, Copy)]
pub(super) struct ColDraw {
    pub idx: usize,
    pub kind: ColKind,
    pub x: f32,
    pub w: f32,
    pub dragged: bool,
}

pub(super) struct Heads {
    /// A column header being dragged to a new place.
    pub drag: Option<HeaderDrag>,
    pub resize: Option<ColResize>,
    /// Where each column is drawn, eased while columns move (a drag, a menu's Shift or fit).
    pub pos: HashMap<ColKind, Ease<2>>,
    anim_until: Instant,
    /// The shown columns as last laid out, in order: index, kind, width.
    pub shown: Vec<(usize, ColKind, f32)>,
    /// How far the columns are squeezed below their own widths to fit (1 = not at all), as last laid out.
    scale: f32,
}

impl Default for Heads {
    fn default() -> Heads {
        Heads { drag: None, resize: None, pos: HashMap::new(), anim_until: Instant::now(), shown: Vec::new(), scale: 1.0 }
    }
}

impl Heads {
    /// Every column, in the user's order, Name taking what the others leave. Once that would leave Name under
    /// `NAME_MIN`, all of them (Name at `NAME_MIN`) scale down together to fit `avail`, however narrow: none is
    /// hidden (2026-11-17; they used to drop off the end). The scale is kept for edge drags.
    /// While a header is dragged it follows the pointer and the others close round the slot it would land in;
    /// columns ease to their places while they're moving. Returns them (the dragged one last), its slot, and
    /// whether any is still moving.
    pub fn layout(&mut self, cols: &Cols, left: f32, avail: f32) -> (Vec<ColDraw>, Option<(f32, f32)>, bool) {
        let shown: Vec<usize> = (0..cols.len()).collect();
        let others: f32 = cols.iter().filter(|c| c.0 != ColKind::Name).map(|c| c.1).sum();
        let has_name = cols.iter().any(|c| c.0 == ColKind::Name);
        let natural = others + if has_name { NAME_MIN } else { 0.0 };
        let scale = if natural > avail && natural > 0.0 { (avail.max(0.0) / natural).min(1.0) } else { 1.0 };
        self.scale = scale;
        let name_w = if scale < 1.0 { NAME_MIN * scale } else { avail - others };
        let width = |i: usize| if cols[i].0 == ColKind::Name { name_w } else { cols[i].1 * scale };
        self.shown = shown.iter().map(|&i| (i, cols[i].0, width(i))).collect();

        // A dragged header: the others in order, and where its middle falls among them.
        let drag = self.drag.as_ref().filter(|d| d.active && shown.contains(&d.idx)).map(|d| (d.idx, d.x - d.grab));
        let mut order = shown.clone();
        if let Some((di, fx)) = drag {
            let rest: Vec<usize> = shown.iter().copied().filter(|&i| i != di).collect();
            let centre = fx + width(di) / 2.0;
            let mut x = left;
            let mut insert = 0;
            for &i in &rest {
                if x + width(i) / 2.0 < centre {
                    insert += 1;
                }
                x += width(i);
            }
            if let Some(d) = &mut self.drag {
                d.insert = insert;
            }
            order = rest;
            order.insert(insert.min(order.len()), di);
        }

        let now = Instant::now();
        let animate = crate::motion::enabled() && now < self.anim_until;
        let mut out = Vec::new();
        let mut dragged = None;
        let mut slot = None;
        let mut moving = false;
        let mut x = left;
        for i in order {
            let (k, w) = (cols[i].0, width(i));
            if let Some((di, fx)) = drag.filter(|&(di, _)| di == i) {
                slot = Some((x, w));
                // From here it eases into its slot when it's let go.
                self.pos.insert(k, Ease::at([fx, w]));
                dragged = Some(ColDraw { idx: di, kind: k, x: fx, w, dragged: true });
            } else {
                let e = self.pos.entry(k).or_insert_with(|| Ease::at([x, w]));
                if animate {
                    e.set([x, w], now);
                } else {
                    *e = Ease::at([x, w]);
                }
                moving |= e.moving(now);
                let v = e.value(now);
                out.push(ColDraw { idx: i, kind: k, x: v[0], w: v[1], dragged: false });
            }
            x += w;
        }
        out.extend(dragged);
        (out, slot, moving || drag.is_some())
    }

    /// Columns ease to where they're going for a moment (a move, a fit, one shown or closed).
    pub fn animate(&mut self) {
        self.anim_until = Instant::now() + Duration::from_millis(400);
    }

    /// Where column `k` is, in a list from `left`, as last laid out.
    pub fn span(&self, k: ColKind, left: f32) -> Option<(f32, f32)> {
        let mut x = left;
        for &(_, c, w) in &self.shown {
            if c == k {
                return Some((x, x + w));
            }
            x += w;
        }
        None
    }

    /// A press on the header of column `idx`, whose left edge is at `left`.
    pub fn press(&mut self, idx: usize, x: f32, left: f32) {
        self.drag = Some(HeaderDrag { idx, start_x: x, x, grab: x - left, active: false, insert: 0 });
    }

    /// Dragging a header: past a few DIPs it lifts and follows the pointer with its cells; the others ease
    /// aside round the slot it would land in (worked out as the headers are drawn). True as it lifts.
    pub fn drag_to(&mut self, x: f32) -> bool {
        let Some(d) = &mut self.drag else { return false };
        d.x = x;
        let lifts = !d.active && (x - d.start_x).abs() > DRAG_START;
        d.active |= lifts;
        self.animate();
        lifts
    }

    /// The button came up on a header: a drag drops the column into its slot, easing there from where it was
    /// let go. True when it was a drag (not a click, which sorts).
    pub fn release(&mut self, cols: &mut Cols) -> bool {
        let Some(d) = self.drag.take().filter(|d| d.active) else { return false };
        // The others, as shown, in order; the column goes before the one at `insert`, else after the last.
        let others: Vec<usize> = self.shown.iter().map(|&(i, _, _)| i).filter(|&i| i != d.idx).collect();
        if d.idx < cols.len() {
            let before = others.get(d.insert).and_then(|&i| cols.get(i)).map(|c| c.0);
            let after = others.last().and_then(|&i| cols.get(i)).map(|c| c.0);
            let c = cols.remove(d.idx);
            let at = match (before, after) {
                (Some(b), _) => cols.iter().position(|(k, _)| *k == b).unwrap_or(0),
                (None, Some(a)) => cols.iter().position(|(k, _)| *k == a).map_or(cols.len(), |p| p + 1),
                (None, None) => 0,
            };
            cols.insert(at.min(cols.len()), c);
        }
        self.animate();
        true
    }

    /// A press on the edge right of column `idx`.
    pub fn edge_press(&mut self, idx: usize, x: f32) {
        let scale = self.scale.max(0.01);
        let widths: Vec<(usize, ColKind, f32)> = self.shown.iter().map(|&(i, k, w)| (i, k, w / scale)).collect();
        if let Some(pos) = widths.iter().position(|&(i, _, _)| i == idx) {
            self.resize = Some(ColResize { pos, x0: x, widths, scale });
        }
    }

    /// Dragging an edge, as VEIL Transient does: the column left of it takes the change, and every column to
    /// its right shares it at the same time (2026-11-10, after VEIL Transient's `kit/list.rs`), so one drag re-fits
    /// the lot and the edge stays under the pointer. Widening, the ones on the right give up room in proportion to
    /// how much each has above its narrowest; narrowing, they grow in proportion to their widths. Name fills what
    /// the others leave, so its share is taken or given implicitly. All from the widths at the press, so a drag
    /// never compounds.
    pub fn edge_drag(&mut self, cols: &mut Cols, x: f32) {
        let Some(r) = &self.resize else { return };
        let min = |c: ColKind| if c == ColKind::Name { NAME_MIN } else { 40.0 };
        let mut w: Vec<f32> = r.widths.iter().map(|&(_, _, w)| w).collect();
        let p = r.pos;
        if p + 1 >= w.len() {
            return;
        }
        let d = (x - r.x0) / r.scale;
        let right = p + 1..w.len();
        if d > 0.0 {
            let slack: f32 = right.clone().map(|k| (w[k] - min(r.widths[k].1)).max(0.0)).sum();
            let take = d.min(slack);
            if take > 0.0 {
                for k in right {
                    w[k] -= take * (r.widths[k].2 - min(r.widths[k].1)).max(0.0) / slack;
                }
                w[p] += take;
            }
        } else {
            let give = (-d).min((w[p] - min(r.widths[p].1)).max(0.0));
            let total: f32 = right.clone().map(|k| w[k]).sum();
            if give > 0.0 && total > 0.0 {
                for k in right {
                    w[k] += give * r.widths[k].2 / total;
                }
                w[p] -= give;
            }
        }
        // Name's own width is what the others leave, so only theirs are kept.
        for (&(i, c, _), &nw) in r.widths.iter().zip(&w) {
            if c != ColKind::Name {
                if let Some(col) = cols.get_mut(i) {
                    col.1 = nw.round().clamp(40.0, 1200.0);
                }
            }
        }
        self.anim_until = Instant::now();
    }

    /// Something else took the mouse, or the button came up: true when an edge was held.
    pub fn edge_release(&mut self) -> bool {
        self.resize.take().is_some()
    }

    /// The column whose edge is held.
    fn resizing(&self) -> Option<usize> {
        self.resize.as_ref().and_then(|r| r.widths.get(r.pos)).map(|&(i, _, _)| i)
    }
}

/// How wide column `c` is to fit `cells` (and its title). A date column fits its format as set now (two-digit year, time
/// or not…), whatever the folder holds.
pub(super) fn fit_width(g: &Gfx, c: ColKind, cells: impl Iterator<Item = String>) -> f32 {
    let mut w = g.measure(&wide(c.label()), &g.fonts.body) + 34.0;
    if c.is_date() {
        w = w.max(super::explorer::date_sample_w(g));
    }
    // Measured as the cells draw (tabular figures: proportional ones measured digits too narrow).
    w = w.max(super::explorer::widest(cells, |s| g.measure_tabular(&wide(s), &g.fonts.body)) + 22.0);
    w.ceil().clamp(40.0, 600.0)
}

/// Where a cell's text goes in its column (not Name's): numbers to the right, the rest under their title.
pub(super) fn cell_rect(c: &ColDraw, top: f32, rh: f32) -> D2D_RECT_F {
    if c.kind.right_aligned() { rect(c.x, top, (c.w - 10.0).max(0.0), rh) } else { rect(c.x + 8.0, top, (c.w - 12.0).max(0.0), rh) }
}

/// What `draw_heads` needs to know of a list.
pub(super) struct HeadRow<'a> {
    /// An archive's list, else the explorer's.
    pub archive: bool,
    /// The headers' top, and where the list ends (a dragged column's slot is outlined down to there).
    pub y: f32,
    pub bottom: f32,
    pub slot: Option<(f32, f32)>,
    /// Where Name's title starts.
    pub name_x: &'a dyn Fn(&ColDraw) -> f32,
    /// Whether the list is sorted by a column, and if so whether descending.
    pub sorted: &'a dyn Fn(ColKind) -> Option<bool>,
    pub label: &'a dyn Fn(ColKind) -> &'static str,
}

impl App {
    /// The headers: click sorts, drag moves (the others ease aside), an edge resizes, right-click customises.
    /// Each header as VEIL Transient's: a box stopping 4 DIPs short of the edges either side; hovered, the hover
    /// tint with an accent outline; pressed (or its menu open), solid accent with white text. Titles all sit
    /// left, the sort arrow at the column's right edge.
    pub(super) fn draw_heads(&mut self, g: &Gfx, cols: &[ColDraw], l: &HeadRow) {
        let t = theme::t();
        let hy = l.y;
        let heads = match (l.archive, &self.archive) {
            (true, Some(a)) => &a.heads,
            (true, None) => return,
            _ => &self.explorer.heads,
        };
        let (resizing, header_dragging) = (heads.resizing(), heads.drag.as_ref().is_some_and(|d| d.active));
        let (head, edge_of): (fn(u8) -> Hit, fn(u8) -> Hit) = if l.archive { (Hit::ArchiveCol, Hit::ArchiveColEdge) } else { (Hit::ColHeader, Hit::ColEdge) };
        let last_idx = cols.iter().filter(|c| !c.dragged).max_by(|a, b| a.x.total_cmp(&b.x)).map(|c| c.idx);
        if let Some((sx, sw)) = l.slot {
            let ghost = rect(sx + 1.0, hy + 1.0, sw - 2.0, l.bottom - hy - 2.0);
            ui::stroke(g, ghost, ui::R_SMALL, rgb(t.accent));
        }
        let hover_tint = ui::hover_tint();
        for c in cols {
            let r = rect(c.x, hy, c.w, HEADER);
            let id = head(c.idx as u8);
            if !c.dragged {
                self.hits.add(id, r);
            }
            let title_x = if c.kind == ColKind::Name { (l.name_x)(c) } else { c.x + 8.0 };
            let hb = D2D_RECT_F { left: title_x - 4.0, right: r.right - 4.0, top: r.top + 3.0, bottom: r.bottom - 3.0 };
            let lit = match self.menu {
                Some((menus::MenuKind::Columns(k), _)) => !l.archive && k == c.kind,
                Some((menus::MenuKind::ArchiveColumns(k), _)) => l.archive && k == c.kind,
                _ => false,
            };
            let hovered = !c.dragged && !header_dragging && self.hover == Some(id);
            let pressed = !c.dragged && !header_dragging && ((self.pressed == Some(id) && hovered) || lit);
            if c.dragged {
                ui::shadow(g, hb, ui::R_SMALL);
                g.fill_round(hb, ui::R_SMALL, hover_tint);
                ui::stroke(g, hb, ui::R_SMALL, rgb(t.accent));
            } else if pressed {
                ui::surface(g, hb, ui::R_SMALL, hover_tint, theme::glass_card());
                g.fill_round(hb, ui::R_SMALL, ui::pressed_fill());
            } else if hovered {
                ui::surface(g, hb, ui::R_SMALL, hover_tint, theme::glass_card());
            }
            let sorted = (l.sorted)(c.kind);
            let colour = rgb(if pressed || hovered || c.dragged {
                t.text
            } else if sorted.is_some() {
                t.label
            } else {
                t.placeholder
            });
            let arrow = if sorted.is_some() { 14.0 } else { 0.0 };
            let lr = rect(title_x, hy, (c.x + c.w - 4.0 - arrow - title_x).max(0.0), HEADER);
            g.text(&wide((l.label)(c.kind)), &g.fonts.body, lr, colour, Align::Left);
            if let Some(desc) = sorted {
                g.text(&[if desc { 0xE74B } else { 0xE74A }], &g.fonts.small_icons, rect(hb.right - 14.0, hy, 12.0, HEADER), colour, Align::Center);
            }
        }
        // The edges between columns, a generous 12 DIPs to grab (over the headers): every one but the last
        // column's, Name's too.
        if l.slot.is_none() {
            for c in cols.iter().filter(|c| Some(c.idx) != last_idx) {
                let edge = rect(c.x + c.w - ui::GRIP / 2.0, hy, ui::GRIP, HEADER);
                let id = edge_of(c.idx as u8);
                self.hits.add(id, edge);
                let hot = self.hover == Some(id) || resizing == Some(c.idx);
                let r = rect(c.x + c.w - if hot { 1.0 } else { 0.5 }, hy + 6.0, if hot { 2.0 } else { g.px() }, HEADER - 12.0);
                if hot { g.fill(r, rgb(t.accent)) } else { ui::hairline(g, r, t.divider) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Cols {
        vec![(ColKind::Name, 0.0), (ColKind::Type, 100.0), (ColKind::Size, 80.0), (ColKind::Modified, 120.0)]
    }

    fn order(c: &Cols) -> Vec<ColKind> {
        c.iter().map(|c| c.0).collect()
    }

    #[test]
    fn name_takes_the_rest_and_all_shrink_together() {
        let mut h = Heads::default();
        h.layout(&cols(), 10.0, 600.0);
        assert_eq!(h.span(ColKind::Name, 10.0), Some((10.0, 310.0)));
        assert_eq!(h.span(ColKind::Size, 10.0), Some((410.0, 490.0)));
        h.layout(&cols(), 0.0, 230.0);
        assert_eq!(h.span(ColKind::Name, 0.0), Some((0.0, 80.0)));
        assert_eq!(h.span(ColKind::Path, 0.0), None);
    }

    #[test]
    fn a_header_lands_where_its_dropped() {
        let (mut h, mut c) = (Heads::default(), cols());
        h.layout(&c, 0.0, 600.0);
        // A click, or a press that hardly moved, isn't a drag.
        h.press(1, 320.0, 300.0);
        assert!(!h.drag_to(322.0) && !h.release(&mut c));
        // Type past Date modified.
        h.press(1, 320.0, 300.0);
        assert!(h.drag_to(590.0));
        h.layout(&c, 0.0, 600.0);
        assert!(h.release(&mut c));
        assert_eq!(order(&c), [ColKind::Name, ColKind::Size, ColKind::Modified, ColKind::Type]);
        // And before Name.
        h.layout(&c, 0.0, 600.0);
        h.press(3, 520.0, 500.0);
        h.drag_to(5.0);
        h.layout(&c, 0.0, 600.0);
        assert!(h.release(&mut c));
        assert_eq!(order(&c), [ColKind::Type, ColKind::Name, ColKind::Size, ColKind::Modified]);
    }

    #[test]
    fn an_edge_takes_room_from_the_right() {
        let (mut h, mut c) = (Heads::default(), cols());
        h.layout(&c, 0.0, 600.0);
        h.edge_press(1, 400.0);
        h.edge_drag(&mut c, 430.0);
        assert_eq!(c[1].1, 130.0);
        assert_eq!(c[2].1 + c[3].1, 170.0);
        // As far as they go, and no further.
        h.edge_drag(&mut c, 900.0);
        assert_eq!((c[1].1, c[2].1, c[3].1), (220.0, 40.0, 40.0));
        assert!(h.edge_release() && !h.edge_release());
    }
}
