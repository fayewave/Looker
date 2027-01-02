//! The explorer changing view (Ctrl+wheel, the View menu): every file moves from its place in the view left to its
//! place in the new one, its picture growing or shrinking on the way and its name going with it, while what only one of
//! the views has (Details' columns and headers, Tiles' second and third lines, the stripes) fades.
//!
//! Each file is on a spring of its own (`Mover`), which keeps its speed when the view changes again under way, so a run
//! of wheel steps is one movement. The new view is drawn every frame as if it had settled, clipped to nothing: it says
//! where everything goes (`Geo`) and takes the clicks. `Morph` then draws the files on their way there.
//!
//! The file under the pointer stays under it (`Anchor`), through a run of steps too.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use super::colheads::{ColDraw, HEADER, cell_rect};
use super::explorer::Explorer;
use super::explorer_grid::{Grid, band_rects, cell_parts};
use super::explorer_tree::{ARROW_GAP, ARROW_ROOM, INDENT};
use super::explorer_view::{BAR_MARGIN, ICON_H, ICON_W, SHELL_ICON, SYNC_W, cell_text, draw_sync_status, sync_status};
use super::*;
use crate::explorer::{self, ColKind, Layout, Row};
use crate::listgroups::Spots;
use crate::motion;

/// The springs' stiffness: nine tenths of the way in 0.2 s, there in about 0.35.
const STIFF: f32 = 19.0;
/// A file this near its place (DIPs) is there.
const THERE: f32 = 0.3;
/// The longest step a spring takes in a frame: one that took longer to draw doesn't make the files jump.
const LONGEST: f32 = 1.0 / 30.0;
/// How much faster what's left of a change goes once the list is scrolled.
const HURRY: f32 = 2.5;
/// A run of wheel steps with the pointer still keeps the file it began on, this long (seconds) between steps.
const HOLD: f32 = 1.5;

/// Critically damped: `now` on its way to `to`, its speed kept in `vel`, `dt` seconds on.
fn spring(now: &mut f32, vel: &mut f32, to: f32, dt: f32) {
    let d = *now - to;
    let c = *vel + STIFF * d;
    let e = (-STIFF * dt).exp();
    *now = to + (d + c * dt) * e;
    *vel = (*vel - STIFF * c * dt) * e;
}

/// How the files are laid out in a view as it was last drawn.
pub(super) struct Geo {
    pub list: D2D_RECT_F,
    pub scroll: f32,
    pub shape: Shape,
    /// The scrollbar's thumb: where it starts and how long it is, along the way the view scrolls.
    pub thumb: Option<(f32, f32)>,
}

pub(super) enum Shape {
    Cells { grid: Grid, layout: Layout },
    Rows { spots: Spots, cols: Rc<[ColDraw]>, tree: bool, deepest: u8 },
}

/// How a name is set: on one line, or wrapped and centred, and how wide.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    Line(f32),
    Wrap(f32),
}

impl Look {
    fn width(self) -> f32 {
        match self {
            Look::Line(w) | Look::Wrap(w) => w,
        }
    }

    /// A name `text_w` wide can go from this look to `to` as it moves (else it fades out of one and into the other: from
    /// under its picture to beside it, or wrapped to another width).
    fn runs_on(self, to: Look, text_w: f32) -> bool {
        match (self, to) {
            (Look::Line(_), Look::Line(_)) => true,
            (Look::Wrap(a), Look::Wrap(b)) => (a - b).abs() < 0.5 || text_w <= a.min(b) - 0.5,
            _ => false,
        }
    }
}

// What a file's numbers are: its shape's edges, its picture's, its icon's size, where its name starts and its first line's
// middle (from its picture's right edge and middle beside it, its middle and bottom under it), where its tags end and
// their middle, its corners, how wide its name can be.
const PICTURE: usize = 4;
const ICON: usize = 8;
const NAME: usize = 9;
const TAGS: usize = 11;
const CORNERS: usize = 13;
const WIDTH: usize = 14;
const N: usize = 15;

/// Where a file is in a view.
struct Spot {
    at: [f32; N],
    look: Look,
}

/// A file on its way.
struct Mover {
    path: PathBuf,
    now: [f32; N],
    vel: [f32; N],
    /// Where it was going last frame.
    aim: [f32; N],
    /// Its icon's size in the view left.
    icon: f32,
    /// Its name as it's set now, and how much of it shows.
    look: Look,
    name: f32,
    /// Where its picture's middle was when the view changed.
    from: (f32, f32),
}

impl Mover {
    fn still(path: PathBuf, s: &Spot) -> Mover {
        Mover { path, now: s.at, vel: [0.0; N], aim: s.at, icon: s.at[ICON], look: s.look, name: 1.0, from: middle(&s.at) }
    }

    /// The view scrolled (or changed size) since the last frame: the file goes with it at once, as far from its place as it
    /// was. Chasing its place instead, it dragged behind the wheel, and never got there while the wheel turned.
    fn carry(&mut self, to: &Spot) {
        for i in 0..N {
            if self.look == to.look || ![NAME, NAME + 1, WIDTH].contains(&i) {
                self.now[i] += to.at[i] - self.aim[i];
            }
        }
    }

    /// A frame on, `dt` seconds, towards `to`.
    fn step(&mut self, to: &Spot, text_w: f32, dt: f32) {
        /// A name's fade out of one look, and into another.
        const OUT: f32 = 0.07;
        const IN: f32 = 0.12;
        self.aim = to.at;
        if self.look.runs_on(to.look, text_w) {
            self.look = to.look;
            self.name = (self.name + dt / IN).min(1.0);
        } else {
            self.name -= dt / OUT;
            if self.name <= 0.0 {
                (self.look, self.name) = (to.look, 0.0);
                for i in [NAME, NAME + 1, WIDTH] {
                    (self.now[i], self.vel[i]) = (to.at[i], 0.0);
                }
            }
        }
        for i in 0..N {
            // (Going, a name stays with its picture as it was.)
            if self.look == to.look || ![NAME, NAME + 1, WIDTH].contains(&i) {
                spring(&mut self.now[i], &mut self.vel[i], to.at[i], dt);
            }
        }
    }
}

/// A file as it's drawn this frame.
struct Drawn {
    vi: usize,
    row: Row,
    at: [f32; N],
    icons: (f32, f32),
    look: Look,
    name: f32,
    text_w: f32,
    /// How far it goes in all, and how much of it shows: less where it passes behind another.
    way: f32,
    shows: f32,
}

/// The middle of a file's picture.
fn middle(at: &[f32; N]) -> (f32, f32) {
    ((at[PICTURE] + at[PICTURE + 2]) / 2.0, (at[PICTURE + 1] + at[PICTURE + 3]) / 2.0)
}

/// Files crossing on their way pass behind one another, those going furthest at the back: one behind another fades as
/// it goes under it, and comes back on the other side, so they never pile up. `files` in the order they're drawn then.
fn pass_behind(files: &mut [Drawn]) {
    files.sort_by(|a, b| b.way.total_cmp(&a.way).then(b.vi.cmp(&a.vi)));
    let inks: Vec<D2D_RECT_F> = files.iter().map(Drawn::ink).collect();
    for i in 0..files.len() {
        let a = inks[i];
        let size = ((a.right - a.left) * (a.bottom - a.top)).max(1.0);
        let under: f32 = inks[i + 1..]
            .iter()
            .filter(|b| !apart(a, **b))
            .map(|b| (a.right.min(b.right) - a.left.max(b.left)) * (a.bottom.min(b.bottom) - a.top.max(b.top)))
            .sum();
        files[i].shows = 1.0 - motion::smooth(under / size / 0.3);
    }
}

impl Drawn {
    fn shape(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.at[0], top: self.at[1], right: self.at[2], bottom: self.at[3] }
    }

    /// What of it is drawn: its picture and its name.
    fn ink(&self) -> D2D_RECT_F {
        let (p, (x, y)) = (self.picture(), self.name_at());
        let w = self.text_w.min(self.at[WIDTH]);
        // (Its name counts as far as it shows.)
        let out = |edge: f32, to: f32| edge + (to - edge) * self.name;
        D2D_RECT_F { left: out(p.left, p.left.min(x)), top: out(p.top, p.top.min(y - 7.0)), right: out(p.right, p.right.max(x + w)), bottom: out(p.bottom, p.bottom.max(y + 7.0)) }
    }

    /// Where its name starts, and its first line's middle.
    fn name_at(&self) -> (f32, f32) {
        let (p, (x, y)) = (self.picture(), middle(&self.at));
        match self.look {
            Look::Line(_) => (p.right + self.at[NAME], y + self.at[NAME + 1]),
            Look::Wrap(_) => (x + self.at[NAME], p.bottom + self.at[NAME + 1]),
        }
    }

    fn picture(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.at[PICTURE], top: self.at[PICTURE + 1], right: self.at[PICTURE + 2], bottom: self.at[PICTURE + 3] }
    }
}

// What isn't a file's: how much of Details, of Tiles and of the new view's stripes shows, how far the names are from one
// look to the other, where the list starts, and the scrollbars (down the side, then along the bottom: where the thumb
// starts, how long it is, how much of it shows).
const DETAILS: usize = 0;
const TILES: usize = 1;
const TURNED: usize = 2;
const TOP: usize = 3;
const SIDE_BAR: usize = 4;
const FOOT_BAR: usize = 7;
const M: usize = 10;

pub(super) struct Morph {
    /// The view left, and which files were in sight in it (their places in it, and how far in they were).
    old: Rc<Geo>,
    left: Vec<(usize, PathBuf, u8)>,
    /// Not drawn since the view changed: `left` isn't in `movers` yet.
    fresh: bool,
    /// How much of the view left's stripes showed when it was left.
    banded: f32,
    movers: HashMap<usize, Mover>,
    /// The headings, and the rest: where they are, their speed, and where they were going last frame.
    heads: HashMap<usize, ([f32; 4], [f32; 4], [f32; 4])>,
    rest: Option<([f32; M], [f32; M], [f32; M])>,
    began: Instant,
    last: Option<Instant>,
    /// The scroll last frame, and whether it has moved since the view changed: what's left is then over sooner.
    scroll: f32,
    hurry: bool,
}

/// The file the view changes about: the point it's under, and how far across and down it that is.
#[derive(Clone, Debug)]
pub(super) struct Anchor {
    path: PathBuf,
    at: (f32, f32),
    frac: (f32, f32),
    when: Instant,
    /// The scroll that kept it there (None until drawn): scrolled since, the run is over.
    pub(super) scroll: Option<f32>,
}

/// What `morph_leave` found in the view being left, for `morph_enter`.
pub(super) struct Leaving {
    geo: Option<Rc<Geo>>,
    left: Vec<(usize, PathBuf, u8)>,
    anchor: Option<Anchor>,
    pointed: bool,
}

/// How much of something only one view has shows, its view `k` of the way in: in the later half coming, gone by the
/// middle going, so it isn't drawn across files still on their way.
fn late(k: f32) -> f32 {
    motion::smooth((k - 0.45) / 0.5)
}

/// Past the list's edges a place is drawn nearer, the further the more: files a long way off come in and go out at much
/// the pace of those beside them.
fn reel(s: &mut Spot, list: D2D_RECT_F) {
    let pull = |gap: f32, room: f32| gap - room * gap / (gap + room);
    let (w, h) = ((list.right - list.left).max(1.0), (list.bottom - list.top).max(1.0));
    let (l, t, r, b) = (s.at[0], s.at[1], s.at[2], s.at[3]);
    let dx = if l > list.right { -pull(l - list.right, w) } else if r < list.left { pull(list.left - r, w) } else { 0.0 };
    let dy = if t > list.bottom { -pull(t - list.bottom, h) } else if b < list.top { pull(list.top - b, h) } else { 0.0 };
    for i in [0, 2, PICTURE, PICTURE + 2, TAGS] {
        s.at[i] += dx;
    }
    for i in [1, 3, PICTURE + 1, PICTURE + 3, TAGS + 1] {
        s.at[i] += dy;
    }
}

fn apart(a: D2D_RECT_F, b: D2D_RECT_F) -> bool {
    a.left >= b.right || a.right <= b.left || a.top >= b.bottom || a.bottom <= b.top
}

impl Geo {
    fn across(&self) -> bool {
        matches!(&self.shape, Shape::Cells { grid, .. } if grid.across)
    }

    fn layout(&self) -> Layout {
        match &self.shape {
            Shape::Cells { layout, .. } => *layout,
            Shape::Rows { .. } => Layout::List,
        }
    }

    /// File `i`'s cell or row.
    fn cell(&self, i: usize) -> D2D_RECT_F {
        match &self.shape {
            Shape::Cells { grid, .. } => {
                let (k, ..) = grid.place(i);
                grid.parts.get(k).map_or(self.list, |&p| grid.cell(p, i - p.start.min(i), self.scroll))
            }
            Shape::Rows { spots, .. } => rect(self.list.left, self.list.top + spots.y(i) - self.scroll, self.list.right - self.list.left, spots.rh),
        }
    }

    /// Heading `k`.
    fn head(&self, k: usize) -> D2D_RECT_F {
        match &self.shape {
            Shape::Cells { grid, .. } => {
                let p = grid.parts[k.min(grid.parts.len() - 1)];
                if grid.across {
                    rect(self.list.left + p.at - self.scroll, self.list.top, p.len - 12.0, grid.head)
                } else {
                    rect(self.list.left, self.list.top + p.at - grid.head - self.scroll, self.list.right - self.list.left, grid.head)
                }
            }
            Shape::Rows { spots, .. } => rect(self.list.left, self.list.top + spots.head_y(k) - self.scroll, self.list.right - self.list.left, spots.head),
        }
    }

    /// The files in sight, of `n`.
    fn in_sight(&self, n: usize) -> Vec<usize> {
        match &self.shape {
            Shape::Cells { grid, .. } => {
                let end = self.scroll + if grid.across { self.list.right - self.list.left } else { self.list.bottom - self.list.top };
                grid.parts.iter().flat_map(|&p| grid.in_sight(p, self.scroll, end).map(move |j| p.start + j)).filter(|&i| i < n).collect()
            }
            Shape::Rows { spots, .. } => {
                let last = spots.at(self.scroll + self.list.bottom - self.list.top) + 2;
                (spots.at(self.scroll)..last.min(n)).collect()
            }
        }
    }

    /// Where everything of file `i` is: `text_w`, its name's width on one line; `marks`, the room its tags take beside it.
    fn spot(&self, g: &Gfx, i: usize, depth: u8, text_w: f32, marks: f32) -> Spot {
        let c = self.cell(i);
        let (left, top) = (g.snap(c.left), g.snap(c.top));
        let c = rect(left, top, c.right - c.left, c.bottom - c.top);
        match &self.shape {
            Shape::Cells { grid, layout } => {
                let (ib, name, more) = cell_parts(*layout, c, grid.ch);
                let shape = D2D_RECT_F { left: c.left + 2.0, top: c.top + 1.0, right: c.right - 2.0, bottom: c.bottom - 1.0 };
                let w = (name.right - name.left).max(0.0);
                let (look, x, y) = match layout {
                    Layout::Icons(_) => (Look::Wrap(w), (name.left + name.right - text_w.min(w)) / 2.0, name.top + 9.0),
                    _ => (Look::Line((w - if more { 0.0 } else { marks }).max(0.0)), name.left, (name.top + name.bottom) / 2.0),
                };
                Spot::new(shape, ib, (x, y), (c.right - 8.0, c.top + 11.0), ui::CONTROL_R, look)
            }
            Shape::Rows { cols, tree, deepest, .. } => {
                let (x, w) = cols.iter().find(|c| c.kind == ColKind::Name).map_or((c.left, c.right - c.left), |c| (c.x, c.w));
                let room = (w - ICON_W - 50.0).max(0.0);
                let level = ((room - ARROW_ROOM) / (*deepest).max(1) as f32).clamp(5.0, INDENT);
                let step = if *tree { (ARROW_ROOM + depth as f32 * level).min(room) } else { 0.0 };
                let mid = (c.top + c.bottom) / 2.0;
                let tx = x + step + ICON_W + 14.0;
                Spot::new(c, rect(x + 6.0 + step, mid - ICON_H / 2.0, ICON_W, ICON_H), (tx, mid), (x + w - 6.0, mid), ui::R_SMALL, Look::Line((x + w - 6.0 - marks - tx).max(0.0)))
            }
        }
    }
}

impl Spot {
    fn new(shape: D2D_RECT_F, ib: D2D_RECT_F, name: (f32, f32), tags: (f32, f32), corners: f32, look: Look) -> Spot {
        let icon = if ib.bottom - ib.top >= 32.0 { ib.bottom - ib.top } else { SHELL_ICON };
        let (x, y) = match look {
            Look::Line(_) => (name.0 - ib.right, name.1 - (ib.top + ib.bottom) / 2.0),
            Look::Wrap(_) => (name.0 - (ib.left + ib.right) / 2.0, name.1 - ib.bottom),
        };
        Spot { at: [shape.left, shape.top, shape.right, shape.bottom, ib.left, ib.top, ib.right, ib.bottom, icon, x, y, tags.0, tags.1, corners, look.width()], look }
    }
}

impl Explorer {
    /// The scroll that keeps the anchor where it is, in a view where its line starts at `line` and is `len` long, `from`
    /// the list's start along the way it scrolls; None without one.
    pub(super) fn take_anchor(&mut self, across: bool, from: f32, line: impl Fn(usize) -> f32, len: f32) -> Option<f32> {
        let a = self.zoom_anchor.take()?;
        let i = self.index_of(&a.path)?;
        let (at, frac) = if across { (a.at.0, a.frac.0) } else { (a.at.1, a.frac.1) };
        Some(line(i) + len * frac - (at - from))
    }
}

impl App {
    /// The view about to be left, `at` the pointer if it's a Ctrl+wheel step: what's in sight, and the file to change about
    /// (the one at the pointer or nearest it; without one the cursor's if it's in sight, else the first).
    pub(super) fn morph_leave(&mut self, at: Option<(f32, f32)>) -> Leaving {
        let e = &self.explorer;
        let Some(geo) = e.geo.clone().filter(|_| !e.view.is_empty() && e.rename.is_none()) else {
            return Leaving { geo: None, left: Vec::new(), anchor: None, pointed: false };
        };
        let mut seen = geo.in_sight(e.view.len());
        let held = e.zoom_hold.as_ref().zip(at).filter(|(h, (x, y))| {
            h.scroll.is_none_or(|s| (s - geo.scroll).abs() < 0.5) && h.when.elapsed().as_secs_f32() < HOLD && (h.at.0 - x).abs() + (h.at.1 - y).abs() < 6.0 && e.index_of(&h.path).is_some()
        });
        let anchor = match (held, at) {
            (Some((h, _)), _) => Some(Anchor { when: Instant::now(), scroll: None, ..h.clone() }),
            (None, Some((x, y))) => {
                let off = |c: D2D_RECT_F| (c.left - x).max(x - c.right).max(0.0).hypot((c.top - y).max(y - c.bottom).max(0.0));
                seen.iter().copied().min_by(|&a, &b| off(geo.cell(a)).total_cmp(&off(geo.cell(b)))).and_then(|i| {
                    let c = geo.cell(i);
                    let frac = (((x - c.left) / (c.right - c.left)).clamp(0.0, 1.0), ((y - c.top) / (c.bottom - c.top)).clamp(0.0, 1.0));
                    Some(Anchor { path: e.row(i)?.path.clone(), at: (x, y), frac, when: Instant::now(), scroll: None })
                })
            }
            (None, None) => {
                let cursor = e.cursor.as_deref().and_then(|c| e.index_of(c)).filter(|i| seen.contains(i));
                cursor.or(seen.first().copied()).and_then(|i| {
                    let c = geo.cell(i);
                    let f = if cursor.is_some() { 0.5 } else { 0.0 };
                    let at = (c.left + (c.right - c.left) * f, c.top + (c.bottom - c.top) * f);
                    Some(Anchor { path: e.row(i)?.path.clone(), at, frac: (f, f), when: Instant::now(), scroll: None })
                })
            }
        };
        if let Some(m) = &e.morph {
            seen.extend(m.movers.keys().filter(|i| seen.binary_search(i).is_err()).copied().collect::<Vec<_>>());
        }
        let left = seen.iter().filter_map(|&i| Some((i, e.row(i)?.path.clone(), e.depth_at(i)))).collect();
        Leaving { geo: Some(geo), left, anchor, pointed: at.is_some() }
    }

    /// The view has changed: its files set off from where they are.
    pub(super) fn morph_enter(&mut self, l: Leaving) {
        let e = &mut self.explorer;
        let cursor = e.cursor.as_deref().and_then(|c| e.index_of(c));
        // (A file in a folder open in Details goes when that closes: the cursor's then.)
        let anchor = l.anchor.filter(|a| e.index_of(&a.path).is_some());
        e.reveal = match &anchor {
            Some(a) if l.pointed || cursor != e.index_of(&a.path) => None,
            _ => cursor,
        };
        e.zoom_hold = anchor.clone().filter(|_| l.pointed);
        e.zoom_anchor = anchor;
        (e.fold, e.turn) = (None, None);
        let Some(geo) = l.geo.filter(|_| motion::enabled()) else {
            e.morph = None;
            return;
        };
        match &mut e.morph {
            // Two steps before a frame was drawn: still from the view that was.
            Some(m) if m.fresh => {}
            Some(m) => {
                (m.old, m.left, m.fresh, m.began) = (geo, l.left, true, Instant::now());
            }
            None => {
                e.morph = Some(Morph { old: geo, left: l.left, fresh: true, banded: 1.0, movers: HashMap::new(), heads: HashMap::new(), rest: None, began: Instant::now(), last: None, scroll: 0.0, hurry: false });
            }
        }
        self.invalidate();
    }

    /// The view menu's pick: the files go to their places in it.
    pub(super) fn change_layout(&mut self, layout: Layout) {
        if layout == Layout::Columns || self.columns_on() || layout == self.explorer.look.layout {
            return self.set_layout(layout);
        }
        let l = self.morph_leave(None);
        self.set_layout(layout);
        self.morph_enter(l);
    }

    /// The room file `r`'s status and tags take beside its name.
    fn marks_w(&self, r: &Row, status_col: bool) -> f32 {
        let tag = self.explorer.tags.get(&r.path);
        let status = !status_col && self.settings.cloud_icons && sync_status(r).is_some();
        [(status, SYNC_W), (tag.favourite, 18.0), (tag.colour.is_some(), 14.0)].iter().filter(|m| m.0).map(|m| m.1).sum()
    }

    fn spot_of(&self, g: &Gfx, geo: &Geo, i: usize, r: &Row, depth: u8) -> (Spot, f32) {
        let text_w = g.measure(&wide(&r.name), &g.fonts.body);
        let status_col = matches!(&geo.shape, Shape::Rows { cols, .. } if cols.iter().any(|c| c.kind == ColKind::Status));
        let mut s = geo.spot(g, i, depth, text_w, self.marks_w(r, status_col));
        reel(&mut s, geo.list);
        (s, text_w)
    }

    /// The files in `body`, on their way to the view's places for them after it changed. True while anything moves.
    pub(super) fn draw_files_moving(&mut self, g: &Gfx, body: D2D_RECT_F) -> bool {
        self.fit_groups();
        let Some(mut m) = self.explorer.morph.take().filter(|m| motion::enabled() && !self.columns_on() && self.explorer.rename.is_none() && self.morph_holds(m)) else {
            return self.draw_files(g, body);
        };
        // The new view, drawn out of sight: its places, its hits.
        self.explorer.out_of_sight = true;
        g.push_clip(rect(body.left, body.top, 0.0, 0.0));
        g.blank.set(true);
        self.draw_files(g, body);
        g.blank.set(false);
        g.pop_clip();
        self.explorer.out_of_sight = false;
        let Some(geo) = self.explorer.geo.clone() else { return self.draw_files(g, body) };
        let mark = self.hits.len();
        let waiting = self.draw_morph(g, body, &geo, &mut m);
        self.hits.truncate(mark);
        self.draw_footer(g, body, body.bottom - self.footer_room(), body.right - body.left >= 420.0);
        // (An icon still being fetched at its new size: the settled view would show nothing there till it's in.)
        let held = waiting && m.began.elapsed().as_secs_f32() < 1.5;
        if held || !m.settled(&geo) {
            self.explorer.morph = Some(m);
        }
        true
    }

    /// Whether the list is still the one the files set off in.
    fn morph_holds(&self, m: &Morph) -> bool {
        m.fresh || m.movers.iter().all(|(&i, v)| self.explorer.row(i).is_some_and(|r| r.path == v.path))
    }

    /// Moves everything on a frame and draws it. True while an icon isn't in yet.
    fn draw_morph(&mut self, g: &Gfx, body: D2D_RECT_F, geo: &Rc<Geo>, m: &mut Morph) -> bool {
        let t = theme::t();
        let now = Instant::now();
        let mut dt = m.last.map_or(1.0 / 60.0, |l| (now - l).as_secs_f32().min(LONGEST));
        if let Some(slow) = test_slowed() {
            dt = m.last.map_or(1.0 / 60.0, |l| (now - l).as_secs_f32()) / slow;
        }
        m.last = Some(now);
        m.hurry = !m.fresh && (m.hurry || (geo.scroll - m.scroll).abs() > 0.5);
        m.scroll = geo.scroll;
        if m.hurry {
            dt *= HURRY;
        }
        let n = self.explorer.view.len();
        let heads = self.explorer.sections.len();

        // The files that were in sight, at their places in this list, from where they were drawn last.
        let fresh = std::mem::take(&mut m.fresh);
        if fresh {
            let mut was = std::mem::take(&mut m.movers);
            let old = m.old.clone();
            // (Left before it had come: its files' icons are still between the view before it and it.)
            let turned = m.rest.as_ref().map_or(1.0, |(v, ..)| v[TURNED]);
            m.banded = late(turned);
            for (i, path, depth) in std::mem::take(&mut m.left) {
                let to = if self.explorer.row(i).is_some_and(|r| r.path == path) { Some(i) } else { self.explorer.index_of(&path) };
                let Some((to, r)) = to.and_then(|to| Some((to, self.explorer.row(to)?.clone()))) else { continue };
                let (s, _) = self.spot_of(g, &old, i, &r, depth);
                let v = match was.remove(&i) {
                    Some(v) => Mover { path, icon: if turned < 0.35 { v.icon } else { s.at[ICON] }, from: middle(&v.now), ..v },
                    None => Mover::still(path, &s),
                };
                m.movers.insert(to, v);
            }
            if let Some((v, vel, _)) = &mut m.rest {
                (v[TURNED], vel[TURNED]) = (0.0, 0.0);
            }
        }
        let mut ids = geo.in_sight(n);
        ids.extend(m.movers.keys().copied());
        ids.sort_unstable();
        ids.dedup();
        let held = self.explorer.zoom_hold.as_ref().map(|h| h.path.clone());
        let mut files = Vec::with_capacity(ids.len());
        for vi in ids {
            let Some(row) = self.explorer.row(vi).cloned() else { continue };
            let depth = self.explorer.depth_at(vi);
            let (to, text_w) = self.spot_of(g, geo, vi, &row, depth);
            if !m.movers.contains_key(&vi) {
                // Out of sight in the view left; or scrolled into sight since, in its place.
                let s = if fresh { self.spot_of(g, &m.old, vi, &row, depth).0 } else { Spot { at: to.at, look: to.look } };
                m.movers.insert(vi, Mover::still(row.path.clone(), &s));
            }
            let Some(v) = m.movers.get_mut(&vi) else { continue };
            if !fresh {
                v.carry(&to);
            }
            v.step(&to, text_w, dt);
            let (x, y) = middle(&to.at);
            // (The one the view changes about is never behind another.)
            let way = if held.as_deref() == Some(&*v.path) { -1.0 } else { (x - v.from.0).hypot(y - v.from.1) };
            files.push(Drawn { vi, row, at: v.now, icons: (v.icon, to.at[ICON]), look: v.look, name: v.name, text_w, way, shows: 1.0 });
        }

        let rest_to = Morph::rest_of(geo);
        let (rest, vel, aim) = m.rest.get_or_insert_with(|| {
            let mut was = Morph::rest_of(&m.old);
            was[TURNED] = 0.0;
            (was, [0.0; M], rest_to)
        });
        if !fresh {
            for i in [TOP, SIDE_BAR, SIDE_BAR + 1, FOOT_BAR, FOOT_BAR + 1] {
                rest[i] += rest_to[i] - aim[i];
            }
        }
        *aim = rest_to;
        for bar in [SIDE_BAR, FOOT_BAR] {
            // One coming on comes on where it goes; one going stays where it was.
            if rest[bar + 2] < 0.01 {
                (rest[bar], rest[bar + 1]) = (rest_to[bar], rest_to[bar + 1]);
            }
        }
        for i in 0..M {
            let gone = [SIDE_BAR, FOOT_BAR].iter().any(|&b| (i == b || i == b + 1) && rest_to[b + 2] == 0.0);
            let to = if gone { rest[i] } else { rest_to[i] };
            spring(&mut rest[i], &mut vel[i], to, dt);
        }
        let rest = *rest;
        let (details, tiles, turned) = (late(rest[DETAILS]), late(rest[TILES]), rest[TURNED].clamp(0.0, 1.0));
        let list = D2D_RECT_F { left: body.left, top: rest[TOP], right: body.right, bottom: body.bottom };

        g.push_clip(list);
        // The fills first: they replace what's under them, so a file crossing another would cut through its name.
        let bands = |geo: &Geo, k: f32| {
            let Shape::Cells { grid, layout: Layout::SmallIcons | Layout::Compact } = &geo.shape else { return };
            if !self.settings.explorer_stripes || k < 0.01 {
                return;
            }
            for &p in grid.parts.iter() {
                for r in band_rects(g, grid, p, geo.scroll, body) {
                    ui::surface(g, r, ui::CONTROL_R, rgb(theme::mix_u32(t.sidebar, t.stripe, k)), theme::glass_card());
                }
            }
        };
        bands(&m.old, m.banded * (1.0 - motion::smooth(turned / 0.5)));
        bands(geo, late(turned));
        let rows = [&**geo, &*m.old].into_iter().find_map(|g| match &g.shape {
            Shape::Rows { spots, cols, tree, .. } => Some((spots, cols.clone(), *tree)),
            _ => None,
        });
        files.retain(|f| !apart(f.shape(), list));
        pass_behind(&mut files);
        let keys = self.fades.get(Hit::Tab(u8::MAX), self.explorer.focused);
        for f in &files {
            let (shape, corners) = (f.shape(), f.at[CORNERS]);
            let striped = details > 0.01 && self.settings.explorer_stripes && rows.as_ref().is_some_and(|(s, ..)| (f.vi - s.start_of(f.vi).min(f.vi)) % 2 == 1);
            let base = if striped { theme::mix_u32(t.sidebar, t.stripe, details) } else { t.sidebar };
            if striped {
                ui::surface(g, shape, corners, rgb(base), theme::glass_card());
            }
            let id = Hit::ExplorerRow(f.vi);
            let hover = self.fades.hover(id, self.hover == Some(id)) * f.shows;
            if self.explorer.is_selected(&f.row.path) {
                let fill = ui::selected_fill(keys, hover);
                if f.shows > 0.995 {
                    ui::surface(g, shape, corners, fill, theme::glass_card());
                } else {
                    ui::surface_over(g, shape, corners, base, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: f.shows, ..fill }, theme::glass_card());
                }
            } else if hover > 0.0 {
                ui::surface_over(g, shape, corners, base, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..ui::hover_tint() }, theme::glass_card());
            }
            if self.explorer.cursor.as_deref().is_some_and(|c| explorer::same_path(c, &f.row.path)) {
                ui::row_line(g, shape, corners, keys * f.shows);
            }
        }
        for k in 0..heads {
            let to = geo.head(k);
            let to = [to.left, g.snap(to.top), to.right, to.bottom];
            let from = m.old.head(k);
            let (at, vel, aim) = m.heads.entry(k).or_insert(([from.left, from.top, from.right, from.bottom], [0.0; 4], to));
            for i in 0..4 {
                if !fresh {
                    at[i] += to[i] - aim[i];
                }
                aim[i] = to[i];
                spring(&mut at[i], &mut vel[i], to[i], dt);
            }
            let r = D2D_RECT_F { left: at[0], top: at[1], right: at[2], bottom: at[3] };
            if !apart(r, list) {
                self.draw_group_head(g, r, k, list, None);
            }
        }
        let mut waiting = false;
        for f in &files {
            if f.shows < 0.01 {
                continue;
            }
            // (Clipped to what it draws: a layer as big as the list for each would be slow.)
            let behind = f.shows < 0.995;
            if behind {
                let r = f.ink();
                g.push_clip(D2D_RECT_F { left: r.left - 24.0, top: r.top - 4.0, right: r.right.max(f.at[2]) + 4.0, bottom: r.bottom.max(f.at[3]) + 4.0 });
                g.push_fade(f.shows, 1.0, 0.0, 0.0);
            }
            waiting |= self.draw_moving_file(g, f);
            if details > 0.01 {
                if let Some((spots, cols, tree)) = &rows {
                    self.draw_moving_columns(g, f, spots.rh, cols, *tree, details);
                }
            }
            if tiles > 0.01 && matches!(f.look, Look::Line(_)) {
                self.draw_moving_lines(g, f, tiles.min(motion::smooth(f.name)));
            }
            if behind {
                g.pop_fade();
                g.pop_clip();
            }
        }
        g.pop_clip();

        // Details' headers, where its rows make room for them.
        if details > 0.01 {
            if let Some((_, cols, _)) = &rows {
                g.push_clip(D2D_RECT_F { bottom: body.top + 4.0 + HEADER, ..body });
                g.push_fade(details, 1.0, 0.0, 0.0);
                self.draw_list_heads(g, body, cols, None);
                g.pop_fade();
                g.pop_clip();
            }
        }
        for (bar, side) in [(SIDE_BAR, true), (FOOT_BAR, false)] {
            let (at, len, k) = (rest[bar], rest[bar + 1], rest[bar + 2].clamp(0.0, 1.0));
            if k > 0.01 && len > 0.0 {
                let foot = [&**geo, &*m.old].into_iter().find(|g| g.across()).map_or(body.bottom, |g| g.list.bottom) + 4.0;
                let r = if side { rect(body.right - BAR_MARGIN - ui::SCROLL_W, at, ui::SCROLL_W, len) } else { rect(at, foot, len, ui::SCROLL_W) };
                g.push_clip(body);
                g.push_fade(k, 1.0, 0.0, 0.0);
                ui::scroll_thumb(g, r, 0.0);
                g.pop_fade();
                g.pop_clip();
            }
        }
        waiting
    }

    /// A file's picture, name and tags on their way. True while its icon isn't in yet.
    fn draw_moving_file(&mut self, g: &Gfx, f: &Drawn) -> bool {
        let t = theme::t();
        let r = &f.row;
        let picked = self.explorer.is_selected(&r.path);
        let faded = if r.hidden || self.explorer.is_cut(&r.path) { ui::FADED } else { 1.0 };
        let ink = |k: f32| gfx::rgba(if picked { ui::picked_ink(t.text) } else { t.text }, faded * k);
        let meta = explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).cloned());
        let waiting = self.draw_row_icon_moving(g, r, f.picture(), faded, meta.as_deref(), (f.at[ICON], f.icons.0, f.icons.1));

        let name = wide(&r.name);
        let (x, y) = f.name_at();
        let k = motion::smooth(f.name);
        match f.look {
            _ if k < 0.01 => {}
            Look::Wrap(w) if f.text_w > w - 0.5 => g.text_glide(&name, &g.fonts.body_wrap, rect(x, y - 9.0, w, 36.0), ink(k), Align::Center, false),
            // (Cut off, the cut moves a few DIPs at a time: each width is laid out once.)
            _ => {
                let w = f.at[WIDTH];
                let w = if f.text_w <= w - 0.5 { f.text_w.ceil() + 2.0 } else if (w - f.look.width()).abs() < 1.0 { f.look.width() } else { (w / 6.0).round() * 6.0 };
                g.text_glide(&name, &g.fonts.body, rect(x, y - 12.0, w, 24.0), ink(k), Align::Left, false);
            }
        }

        let tag = self.explorer.tags.get(&r.path);
        let (mut tx, ty) = (f.at[TAGS], f.at[TAGS + 1]);
        if let Some(s) = sync_status(r).filter(|_| self.settings.cloud_icons) {
            draw_sync_status(g, rect(tx - 14.0, ty - 7.0, 14.0, 14.0), s, faded);
            tx -= SYNC_W;
        }
        if tag.favourite {
            g.text(&[0xE735], &g.fonts.small_icons, rect(tx - 14.0, ty - 7.0, 14.0, 14.0), rgb(0xF2C94C), Align::Center);
            tx -= 18.0;
        }
        if let Some(ci) = tag.colour {
            g.fill_round(rect(tx - 9.0, ty - 4.0, 8.0, 8.0), 4.0, rgb(explorer::COLOURS[ci as usize].1));
        }
        waiting
    }

    /// Details' other columns beside a file on its way, and a folder's arrow, `k` of them showing.
    fn draw_moving_columns(&mut self, g: &Gfx, f: &Drawn, rh: f32, cols: &[ColDraw], tree: bool, k: f32) {
        let t = theme::t();
        let r = &f.row;
        let picked = self.explorer.is_selected(&r.path);
        let faded = if r.hidden || self.explorer.is_cut(&r.path) { ui::FADED } else { 1.0 };
        let ink = gfx::rgba(if picked { ui::picked_ink(t.placeholder) } else { t.placeholder }, faded * k);
        let s = f.shape();
        let top = (s.top + s.bottom - rh) / 2.0;
        let meta = explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).cloned());
        for c in cols.iter().filter(|c| c.kind != ColKind::Name) {
            if c.kind == ColKind::Status {
                if let Some(s) = sync_status(r) {
                    draw_sync_status(g, rect(c.x + 8.0, top, 14.0f32.min((c.w - 8.0).max(0.0)), rh), s, faded * k);
                }
                continue;
            }
            let text = cell_text(r, c.kind, meta.as_deref());
            if !text.is_empty() {
                g.text_glide(&wide(&text), &g.fonts.body, cell_rect(c, top, rh), ink, if c.kind.right_aligned() { Align::Right } else { Align::Left }, true);
            }
        }
        if tree && r.opens_in_place() {
            let p = f.picture();
            let mid = (p.left + p.right - SHELL_ICON) / 2.0 - ARROW_GAP;
            let glyph = if self.explorer.is_open(&r.path) { 0xE70D } else { 0xE76C };
            g.text_glide(&[glyph], &g.fonts.small_icons, rect(mid - 9.0, top + 0.5, 18.0, rh), ink, Align::Center, false);
        }
    }

    /// Tiles' type and size (a folder's date) under a file's name on its way, `k` of them showing.
    fn draw_moving_lines(&mut self, g: &Gfx, f: &Drawn, k: f32) {
        let t = theme::t();
        let r = &f.row;
        let picked = self.explorer.is_selected(&r.path);
        let faded = if r.hidden || self.explorer.is_cut(&r.path) { ui::FADED } else { 1.0 };
        let ink = gfx::rgba(if picked { ui::picked_ink(t.placeholder) } else { t.placeholder }, faded * k);
        let meta = explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).cloned());
        let (second, third) = super::explorer_grid::tile_lines(r, meta.as_deref());
        let ((x, y), w) = (f.name_at(), f.at[WIDTH]);
        g.text_glide(&wide(&second), &g.fonts.body, rect(x, y + 10.0, w, 18.0), ink, Align::Left, false);
        g.text_glide(&wide(&third), &g.fonts.body, rect(x, y + 28.0, w, 18.0), ink, Align::Left, true);
    }
}

impl Morph {
    /// What isn't a file's, in a view that has settled.
    fn rest_of(geo: &Geo) -> [f32; M] {
        let bar = |on: bool| geo.thumb.filter(|_| on).map_or([0.0; 3], |(at, len)| [at, len, 1.0]);
        let (side, foot) = (bar(!geo.across()), bar(geo.across()));
        let of = |on: bool| if on { 1.0 } else { 0.0 };
        [of(geo.layout() == Layout::List), of(geo.layout() == Layout::Tiles), 1.0, geo.list.top, side[0], side[1], side[2], foot[0], foot[1], foot[2]]
    }

    fn settled(&self, geo: &Geo) -> bool {
        let to = Morph::rest_of(geo);
        let rest = self.rest.as_ref().is_some_and(|(v, ..)| (0..3).all(|i| (v[i] - to[i]).abs() < 0.02) && (v[TOP] - to[TOP]).abs() < THERE);
        rest && !self.fresh && self.movers.values().all(|v| v.name >= 1.0 && v.vel.iter().all(|s| s.abs() < THERE * STIFF * 0.5))
    }
}

/// `LOOKER_TEST_SLOW=<n>` in a test run: everything `n` times slower, to look at frame by frame.
fn test_slowed() -> Option<f32> {
    static SLOW: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *SLOW.get_or_init(|| std::env::var("LOOKER_TEST_SLOW").ok().filter(|_| super::multi::test_run())?.parse().ok().filter(|s| *s > 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_arrive_without_overshoot() {
        let (mut v, mut s) = (0.0, 0.0);
        let mut last = 0.0;
        for _ in 0..60 {
            spring(&mut v, &mut s, 100.0, 1.0 / 120.0);
            assert!(v >= last && v <= 100.0);
            last = v;
        }
        assert!(v > 99.7);
        // The same however the time is cut up.
        let (mut a, mut b) = ((0.0, 0.0), (0.0, 0.0));
        spring(&mut a.0, &mut a.1, 50.0, 0.1);
        for _ in 0..10 {
            spring(&mut b.0, &mut b.1, 50.0, 0.01);
        }
        assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.1);
    }

    #[test]
    fn far_files_are_reeled_in_in_order() {
        let list = rect(0.0, 0.0, 400.0, 300.0);
        let at = |top: f32| {
            let mut s = Spot::new(rect(0.0, top, 400.0, 26.0), rect(6.0, top + 4.0, 24.0, 18.0), (44.0, top + 13.0), (390.0, top + 13.0), 6.0, Look::Line(100.0));
            reel(&mut s, list);
            s.at
        };
        // In sight, even partly: where they are.
        assert_eq!((at(0.0)[1], at(299.0)[1], at(-25.0)[1]), (0.0, 299.0, -25.0));
        let far: Vec<f32> = [310.0, 400.0, 900.0, 9000.0].iter().map(|&t| at(t)[1]).collect();
        assert!(far.windows(2).all(|w| w[0] < w[1]) && far[0] > 300.0 && far[3] < 600.0);
        // All of a file together.
        let a = at(900.0);
        assert!((a[PICTURE + 1] - a[1] - 4.0).abs() < 0.01 && (a[3] - a[1] - 26.0).abs() < 0.01);
    }

    #[test]
    fn scrolling_carries_files_on_their_way() {
        let spot = |x: f32, top: f32| Spot::new(rect(x, top, 400.0, 26.0), rect(x + 6.0, top + 4.0, 24.0, 18.0), (x + 44.0, top + 13.0), (390.0, top + 13.0), 6.0, Look::Line(100.0));
        let (mut a, mut b) = (Mover::still(PathBuf::new(), &spot(0.0, 50.0)), Mover::still(PathBuf::new(), &spot(0.0, 50.0)));
        for i in 0..40 {
            // The same change of view, the second one's list scrolled 30 a frame under it.
            let by = 30.0 * i as f32;
            for (m, to) in [(&mut a, spot(200.0, 150.0)), (&mut b, spot(200.0, 150.0 - by))] {
                if i > 0 {
                    m.carry(&to);
                }
                m.step(&to, 80.0, 1.0 / 60.0);
            }
            assert!((a.now[1] - by - b.now[1]).abs() < 0.05 && (a.now[0] - b.now[0]).abs() < 0.01);
        }
        // And it's over (as `settled` has it) with the wheel still turning.
        assert!(b.vel.iter().all(|v| v.abs() < THERE * STIFF * 0.5));
    }

    #[test]
    fn names_change_sides_out_of_sight() {
        let under = Spot::new(rect(0.0, 0.0, 120.0, 140.0), rect(12.0, 6.0, 96.0, 96.0), (20.0, 115.0), (110.0, 11.0), 6.0, Look::Wrap(108.0));
        let beside = Spot::new(rect(0.0, 0.0, 280.0, 72.0), rect(10.0, 10.0, 52.0, 52.0), (72.0, 19.0), (270.0, 11.0), 6.0, Look::Line(200.0));
        let mut m = Mover::still(PathBuf::new(), &under);
        let mut last = m.name;
        for _ in 0..120 {
            let was = m.look;
            m.step(&beside, 80.0, 1.0 / 120.0);
            // It changes only when nothing of it shows, and never jumps.
            assert!(m.look == was || m.name == 0.0);
            assert!((m.name - last).abs() < 0.13);
            last = m.name;
        }
        assert!(m.look == beside.look && m.name == 1.0 && m.now.iter().zip(&beside.at).all(|(a, b)| (a - b).abs() < 0.1));
        // One line under it in two sizes, or beside it in two widths: it stays in sight all the way.
        assert!(Look::Wrap(108.0).runs_on(Look::Wrap(172.0), 80.0) && Look::Line(50.0).runs_on(Look::Line(90.0), 400.0));
        assert!(!Look::Wrap(108.0).runs_on(Look::Wrap(172.0), 150.0));
    }
}
