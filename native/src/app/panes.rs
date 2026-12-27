//! Split panes (2026-11-16; up to twelve, any pane split again, since 2026-11-17, for four quadrants): the
//! explorer's list side holds a tree of panes, each a whole explorer of its own (its tabs, path, list in any
//! layout), split side by side or one over the other. As VEIL Transient's docking, a tab is dragged to put
//! it there: along its strip it slides as before; over another pane's strip the tabs there open a gap with an
//! outlined ghost that glides to where it will land; over any pane, drop tiles pop in (left, right, top, bottom to
//! split that pane; the centre to join it; on the line between two panes, a new one there, those in the row all made the
//! same size), the place it would take is tinted, the tint gliding from one target to
//! the next, and the tab floats under the pointer.
//!
//! The pane with the keys *is* `App::explorer` (every explorer function works on it unchanged); the others wait in
//! `Dual::parked` and are swapped in field by field (`App::swap_in_pane`) to draw them, to give one the keys (a press in
//! it, Tab), or to hand one what arrives for it in the background (`with_pane`: its listing, its search, its folder
//! changing, recognised by `Explorer::pane_key`, the top bits of its serials). Each draws with fades of its own; its
//! hits fold into one `Hit::OtherPane(i)` (its hover is `Dual::hover`, looked up in its own hits as last drawn).
//!
//! Each pane has a preview of its own (app/previews.rs), its band cut out of the pane's own bottom.
//! `App`'s own fields are the pane with the keys'; the others' wait in `Dual::bands`, keyed by their
//! pane's key, and swap in with it. (The code still says "column" for whose preview a pane shows: `col_of` is the
//! pane itself, but for a Looker View window's panes, which all show the window's one photo.)
//!
//! A new pane slides in from its side while the one it split narrows (`Split::open`); a pane whose last tab leaves
//! folds away the same way, a picture of it as it was pushed out by the pane beside it (`picture_pane`,
//! 2026-12-23: it emptied at once). A tab let go of comes up in its place as its card fades
//! out under the pointer (`Landed`). Each split's line resizes it (double-click: halves). Saved with the tabs (`tab2=`,
//! `tab3=`... lines, `pane_tree`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use super::explorer::{EDGE_SECS, Explorer, TabState};
use super::tabstrip::{LIFTED, STRIP_H, TabSpec, tab_face};
use super::*;
use std::time::Instant;
use crate::motion::{Ease, PANE_SPRING, Spring};

/// The narrowest a pane is let go (across), and the lowest (stacked), while the room allows.
const PANE_MIN_W: f32 = 260.0;
const PANE_MIN_H: f32 = 170.0;
/// The most panes the list side splits into (twelve).
pub(super) const MAX_PANES: usize = 12;
/// The drop tiles: the long side, the short side, and how far in from the pane's edges they sit.
/// (A tad larger since 3.1.77.0, 2026-11-22: 76 x 58.)
const TILE: f32 = 88.0;
const TILE_S: f32 = 68.0;
const EDGE_T: f32 = 14.0;
/// The room round a tile on the line between two panes.
const LINE_GAP: f32 = 10.0;
/// How long a tab let go of takes to come up in its place.
const LAND_SECS: f32 = 0.16;
/// A Looker View window's panes all show its one photo: one column.
const ONE_COLUMN: u64 = u64::MAX;

/// Each pane made gets a key of its own: its serials (listings, searches, columns) count up from `key << 40`.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(super) enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn across(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
    fn first(self) -> bool {
        matches!(self, Side::Left | Side::Top)
    }
}

/// Where a dragged tab lands if let go now.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Drop {
    /// Into a pane's strip at this slot.
    Strip { pane: u64, slot: usize },
    /// A new pane on this side of that one.
    Split { pane: u64, side: Side },
    /// A new pane on the line between these two (a pane from either side of it), as big as the others in that row.
    Between { before: u64, after: u64 },
    /// Onto that pane (its strip's end).
    Join { pane: u64 },
}

/// What a drop tile is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tile {
    Side(Side),
    Centre,
    /// On the line at this edge of the pane.
    Between(Side),
}

/// Where the panes are: a pane, or a split of two parts.
enum Node {
    Leaf(u64),
    Split(Box<Split>),
}

struct Split {
    /// Side by side; else one over the other.
    across: bool,
    /// The first part's share of the room.
    share: f32,
    /// The line on its way to where its share puts it: back to half (double-clicked), or the row made even.
    settle: Option<Glide>,
    /// 0..1: a new pane sliding in, or (`closing`) an emptied one folding away. Either is always a pane.
    open: Spring,
    /// Which part slides: the first.
    slide_first: bool,
    closing: bool,
    /// The sliding pane has others on both sides: it comes out of the line it's put on, and goes back into one, both ways.
    centred: bool,
    /// Each part's size, as last laid out (at the end of any slide).
    full: [f32; 2],
    a: Node,
    b: Node,
    /// Last laid out: the line between the parts, and the room they share.
    line: D2D_RECT_F,
    room: D2D_RECT_F,
}

/// A split's line moving to its place.
struct Glide {
    /// Where it was.
    from: f32,
    /// How far it has come, 0 to 1.
    by: By,
}

enum By {
    Time(crate::motion::Settle),
    /// At the pace of the pane sliding in or out beside it, so its two edges set off, and get there, together.
    Slide(Spring),
}

impl By {
    fn slide(now: Instant) -> By {
        let mut k = Spring::at(0.0, PANE_SPRING);
        k.set(1.0, now);
        By::Slide(k)
    }

    fn value(&self, now: Instant) -> f32 {
        match self {
            By::Time(t) => t.value(1.0),
            By::Slide(k) => k.value(now),
        }
    }

    fn moving(&self, now: Instant) -> bool {
        match self {
            By::Time(t) => t.moving(),
            By::Slide(k) => k.moving(now),
        }
    }
}

impl Split {
    /// The part that stays while the other folds away.
    fn kept(&self) -> &Node {
        if self.slide_first { &self.b } else { &self.a }
    }

    fn kept_mut(&mut self) -> &mut Node {
        if self.slide_first { &mut self.b } else { &mut self.a }
    }

    /// The first part's share becomes `share`, the line easing from where it shows.
    fn ease_to(&mut self, share: f32, by: By, now: Instant) {
        // (Not drawn yet, or still sliding open: its line isn't at its share.)
        let at_rest = r_w(&self.room) > 0.0 && !self.open.moving(now);
        self.settle = at_rest.then(|| Glide { from: if self.across { self.line.left } else { self.line.top }, by });
        self.share = share;
    }
}

/// The line between two panes, and the row (or stack) of parts it's in.
struct Between {
    /// The row's room.
    room: D2D_RECT_F,
    /// Side by side; else one over the other.
    across: bool,
    /// The row's parts before the line and after it: a pane, or None for several one over the other.
    before: Vec<Option<u64>>,
    after: Vec<Option<u64>>,
}

impl Between {
    /// Pane `k` is right beside the line, on its own there.
    fn beside(&self, k: u64) -> bool {
        self.before.last() == Some(&Some(k)) || self.after.first() == Some(&Some(k))
    }

    /// The room a new pane on the line ends up with. `leaving`: a pane that goes as it comes.
    fn place(&self, leaving: Option<u64>) -> D2D_RECT_F {
        let staying = |v: &[Option<u64>]| v.iter().filter(|c| c.is_none() || **c != leaving).count() as f32;
        let (i, n) = (staying(&self.before), staying(&self.before) + staying(&self.after) + 1.0);
        let r = self.room;
        let each = |len: f32| (len - (n - 1.0)) / n;
        if self.across {
            let w = each(r_w(&r));
            rect(r.left + i * (w + 1.0), r.top, w, r_h(&r))
        } else {
            let h = each(r_h(&r));
            rect(r.left, r.top + i * (h + 1.0), r_w(&r), h)
        }
    }
}

impl Node {
    /// The panes still there (none folding away), in reading order.
    fn live_leaves(&self, out: &mut Vec<u64>) {
        match self {
            Node::Leaf(k) => out.push(*k),
            Node::Split(s) if s.closing => s.kept().live_leaves(out),
            Node::Split(s) => {
                s.a.live_leaves(out);
                s.b.live_leaves(out);
            }
        }
    }

    /// Pane `target` splits: `new` on `side` of it, sliding in.
    fn split_leaf(&mut self, target: u64, new: u64, side: Side) -> bool {
        match self {
            Node::Leaf(k) if *k == target => {
                let mut open = Spring::at(0.0, PANE_SPRING);
                open.set(1.0, Instant::now());
                let (a, b) = if side.first() { (Node::Leaf(new), Node::Leaf(target)) } else { (Node::Leaf(target), Node::Leaf(new)) };
                *self = Node::Split(Box::new(Split {
                    across: side.across(),
                    share: 0.5,
                    settle: None,
                    open,
                    slide_first: side.first(),
                    closing: false,
                    a,
                    b,
                    full: [0.0; 2],
                    centred: false,
                    line: D2D_RECT_F::default(),
                    room: D2D_RECT_F::default(),
                }));
                true
            }
            Node::Leaf(_) => false,
            Node::Split(s) => s.a.split_leaf(target, new, side) || s.b.split_leaf(target, new, side),
        }
    }

    fn holds(&self, k: u64) -> bool {
        match self {
            Node::Leaf(x) => *x == k,
            Node::Split(s) => s.a.holds(k) || s.b.holds(k),
        }
    }

    /// The parts of the row (`across`) or stack this is, in order: a pane, or None for one split the other way.
    fn cells(&self, across: bool, out: &mut Vec<Option<u64>>) {
        match self {
            Node::Leaf(k) => out.push(Some(*k)),
            Node::Split(s) if s.closing => s.kept().cells(across, out),
            Node::Split(s) if s.across == across => {
                s.a.cells(across, out);
                s.b.cells(across, out);
            }
            Node::Split(_) => out.push(None),
        }
    }

    /// The line between panes `before` and `after`.
    fn between(&self, before: u64, after: u64) -> Option<Between> {
        let mut at = self;
        let mut row: Option<(&Split, Vec<Option<u64>>)> = None;
        loop {
            let Node::Split(s) = at else { return None };
            if s.closing {
                at = s.kept();
                continue;
            }
            if row.as_ref().is_none_or(|(top, _)| top.across != s.across) {
                row = Some((s, Vec::new()));
            }
            let (top, passed) = row.as_mut()?;
            if s.a.holds(before) && s.a.holds(after) {
                at = &s.a;
                continue;
            }
            if s.a.holds(before) && !s.b.holds(after) {
                return None;
            }
            s.a.cells(s.across, passed);
            if s.a.holds(before) {
                let (room, across) = (top.room, top.across);
                let mut all = Vec::new();
                top.a.cells(across, &mut all);
                top.b.cells(across, &mut all);
                let (_, before) = row?;
                let after = all.split_off(before.len());
                return Some(Between { room, across, before, after });
            }
            at = &s.b;
        }
    }

    /// Pane `new` on the line between `before` and `after`, sliding out from it. (`even` sizes it.)
    fn split_between(&mut self, before: u64, after: u64, new: u64, now: Instant) -> bool {
        let Node::Split(s) = self else { return false };
        if !(s.a.holds(before) && s.b.holds(after)) {
            return s.a.split_between(before, after, new, now) || s.b.split_between(before, after, new, now);
        }
        let mut open = Spring::at(0.0, PANE_SPRING);
        open.set(1.0, now);
        let b = std::mem::replace(&mut s.b, Node::Leaf(new));
        s.b = Node::Split(Box::new(Split {
            across: s.across,
            share: 0.5,
            settle: None,
            open,
            slide_first: true,
            closing: false,
            a: Node::Leaf(new),
            b,
            full: [0.0; 2],
            centred: true,
            line: D2D_RECT_F::default(),
            room: D2D_RECT_F::default(),
        }));
        true
    }

    /// The pane's edges that are a line between it and others: the edge, and a pane from each side of the line. (Its top
    /// isn't told: the tabs are there, and the pane above has the same line at its bottom.)
    fn lines_of(&self, k: u64) -> Vec<(Side, u64, u64)> {
        fn first(n: &Node) -> Option<u64> {
            let mut v = Vec::new();
            n.live_leaves(&mut v);
            v.first().copied()
        }
        let mut out: Vec<(Side, u64, u64)> = Vec::new();
        let mut at = self;
        while let Node::Split(s) = at {
            if s.closing {
                at = s.kept();
                continue;
            }
            let in_a = s.a.holds(k);
            let (part, other) = if in_a { (&s.a, &s.b) } else { (&s.b, &s.a) };
            let side = match (s.across, in_a) {
                (true, true) => Some(Side::Right),
                (true, false) => Some(Side::Left),
                (false, true) => Some(Side::Bottom),
                (false, false) => None,
            };
            if let (Some(side), Some(o)) = (side, first(other)) {
                // The innermost line on a side is the one at the pane's edge.
                out.retain(|l| l.0 != side);
                out.push(if in_a { (side, k, o) } else { (side, o, k) });
            }
            at = part;
        }
        out
    }

    /// The row (or stack) pane `k` is a part of.
    fn row_mut(&mut self, k: u64, across: bool) -> Option<&mut Node> {
        fn part(n: &Node, k: u64, across: bool) -> bool {
            match n {
                Node::Leaf(x) => *x == k,
                Node::Split(s) => s.across == across && (part(&s.a, k, across) || part(&s.b, k, across)),
            }
        }
        if part(self, k, across) {
            return Some(self);
        }
        let Node::Split(s) = self else { return None };
        if s.a.holds(k) { s.a.row_mut(k, across) } else { s.b.row_mut(k, across) }
    }

    /// The first part's share that gives every part of the row the same size.
    fn even_share(s: &Split) -> f32 {
        let count = |n: &Node| {
            let mut v = Vec::new();
            n.cells(s.across, &mut v);
            v.len() as f32
        };
        let (a, b) = (count(&s.a), count(&s.b));
        a / (a + b)
    }

    fn is_even(&self, across: bool) -> bool {
        match self {
            Node::Split(s) if s.closing => s.kept().is_even(across),
            Node::Split(s) if s.across == across => (s.share - Self::even_share(s)).abs() < 0.005 && s.a.is_even(across) && s.b.is_even(across),
            _ => true,
        }
    }

    /// Every part of this row made the same size, at the pace of a pane that sets off sliding at `now`.
    fn even(&mut self, across: bool, now: Instant) {
        let Node::Split(s) = self else { return };
        if s.closing {
            return s.kept_mut().even(across, now);
        }
        if s.across == across {
            s.ease_to(Self::even_share(s), By::slide(now), now);
            s.a.even(across, now);
            s.b.even(across, now);
        }
    }

    /// The split pane `k` is a part of, and whether it's the first part.
    fn parent_mut(&mut self, k: u64) -> Option<(&mut Split, bool)> {
        let Node::Split(s) = self else { return None };
        let which = if matches!(s.a, Node::Leaf(x) if x == k) {
            Some(true)
        } else if matches!(s.b, Node::Leaf(x) if x == k) {
            Some(false)
        } else {
            None
        };
        if let Some(first) = which {
            return Some((s.as_mut(), first));
        }
        if let Some(p) = s.a.parent_mut(k) {
            return Some(p);
        }
        s.b.parent_mut(k)
    }

    fn parent(&self, k: u64) -> Option<(&Split, bool)> {
        let Node::Split(s) = self else { return None };
        if matches!(s.a, Node::Leaf(x) if x == k) {
            return Some((s, true));
        }
        if matches!(s.b, Node::Leaf(x) if x == k) {
            return Some((s, false));
        }
        s.a.parent(k).or_else(|| s.b.parent(k))
    }

    /// The pane folding away beside pane `k`, into its room.
    fn folding_beside(&self, k: u64) -> Option<u64> {
        let (s, first) = self.parent(k)?;
        if !s.closing || s.slide_first == first {
            return None;
        }
        match if first { &s.b } else { &s.a } {
            Node::Leaf(gone) => Some(*gone),
            Node::Split(_) => None,
        }
    }

    /// Pane `k` starts to fold away. True if it does.
    fn fold_leaf(&mut self, k: u64, now: Instant) -> bool {
        let Some((s, first)) = self.parent_mut(k) else { return false };
        // It folds from however far it had slid in (all the way, unless it was still sliding in).
        let from = if s.slide_first == first && !s.closing { s.open.value(now) } else { 1.0 };
        s.slide_first = first;
        s.open = Spring::at(from, PANE_SPRING);
        s.open.set(0.0, now);
        s.closing = true;
        s.centred = false;
        true
    }

    /// Pane `k` starts to fold away. A row of panes all the same size stays one: the others share its room, and one from
    /// among them closes up from both sides.
    fn fold_even(&mut self, k: u64, now: Instant) {
        let Some(across) = self.parent(k).map(|(s, _)| s.across) else { return };
        let mut row = Vec::new();
        if let Some(n) = self.row_mut(k, across).filter(|n| n.is_even(across)) {
            n.cells(across, &mut row);
        }
        self.fold_leaf(k, now);
        let Some(at) = row.iter().position(|c| *c == Some(k)) else { return };
        if let Some(n) = self.row_mut(k, across) {
            n.even(across, now);
        }
        if at > 0 && at + 1 < row.len()
            && let Some((s, _)) = self.parent_mut(k)
        {
            s.centred = true;
        }
    }

    /// Pane `k` taken out: its split gives way to its other part.
    fn remove_leaf(&mut self, k: u64) -> bool {
        let Node::Split(s) = self else { return false };
        let which = if matches!(s.a, Node::Leaf(x) if x == k) {
            Some(true)
        } else if matches!(s.b, Node::Leaf(x) if x == k) {
            Some(false)
        } else {
            None
        };
        if let Some(first) = which {
            let Node::Split(s) = std::mem::replace(self, Node::Leaf(0)) else { return false };
            let s = *s;
            *self = if first { s.b } else { s.a };
            return true;
        }
        s.a.remove_leaf(k) || s.b.remove_leaf(k)
    }

    /// The `n`th split, counted as `lay_out` counts them (each before its parts).
    fn nth_split(&mut self, n: &mut usize) -> Option<&mut Split> {
        let Node::Split(s) = self else { return None };
        if *n == 0 {
            return Some(s.as_mut());
        }
        *n -= 1;
        if let Some(x) = s.a.nth_split(n) {
            return Some(x);
        }
        s.b.nth_split(n)
    }

    /// Panes whose folding away has run its course.
    fn folded(&self, now: Instant, out: &mut Vec<u64>) {
        if let Node::Split(s) = self {
            if s.closing && !s.open.moving(now) {
                if let Node::Leaf(k) = if s.slide_first { &s.a } else { &s.b } {
                    out.push(*k);
                }
            }
            s.a.folded(now, out);
            s.b.folded(now, out);
        }
    }

    /// Anything sliding or settling (a settled share's ease is dropped).
    fn animating(&mut self, now: Instant) -> bool {
        let Node::Split(s) = self else { return false };
        let m = s.open.moving(now) | s.settle.take_if(|x| !x.by.moving(now)).is_some() | s.settle.is_some();
        m | s.a.animating(now) | s.b.animating(now)
    }

    /// A frame begins at `now`: a late one doesn't lose the slide its time.
    fn step(&mut self, now: Instant) {
        if let Node::Split(s) = self {
            s.open.step(now);
            if let Some(Glide { by: By::Slide(k), .. }) = s.settle.as_mut() {
                k.step(now);
            }
            s.a.step(now);
            s.b.step(now);
        }
    }

    /// Saved as `pane_tree`: `*` a pane (in reading order), `H<share>(a,b)` side by side, `V<share>(a,b)` stacked.
    fn spec(&self, out: &mut String) {
        match self {
            Node::Leaf(_) => out.push('*'),
            Node::Split(s) if s.closing => s.kept().spec(out),
            Node::Split(s) => {
                out.push_str(&format!("{}{:.3}(", if s.across { 'H' } else { 'V' }, s.share));
                s.a.spec(out);
                out.push(',');
                s.b.spec(out);
                out.push(')');
            }
        }
    }

    /// A saved `pane_tree`, its panes given keys in reading order.
    fn parse(spec: &str, keys: &mut impl Iterator<Item = u64>) -> Option<Node> {
        fn go(s: &[u8], i: &mut usize, keys: &mut dyn Iterator<Item = u64>) -> Option<Node> {
            match *s.get(*i)? {
                b'*' => {
                    *i += 1;
                    Some(Node::Leaf(keys.next()?))
                }
                c @ (b'H' | b'V') => {
                    *i += 1;
                    let start = *i;
                    while s.get(*i).is_some_and(|c| *c != b'(') {
                        *i += 1;
                    }
                    let share: f32 = std::str::from_utf8(&s[start..*i]).ok()?.parse().ok()?;
                    *i += 1;
                    let a = go(s, i, keys)?;
                    (*s.get(*i)? == b',').then_some(())?;
                    *i += 1;
                    let b = go(s, i, keys)?;
                    (*s.get(*i)? == b')').then_some(())?;
                    *i += 1;
                    Some(Node::Split(Box::new(Split {
                        across: c == b'H',
                        share: share.clamp(0.1, 0.9),
                        settle: None,
                        open: Spring::at(1.0, PANE_SPRING),
                        slide_first: false,
                        closing: false,
                        a,
                        b,
                        full: [0.0; 2],
                        centred: false,
                        line: D2D_RECT_F::default(),
                        room: D2D_RECT_F::default(),
                    })))
                }
                _ => None,
            }
        }
        let mut i = 0;
        let n = go(spec.as_bytes(), &mut i, keys)?;
        (i == spec.len()).then_some(n)
    }
}

/// Where a pane is drawn this frame: laid out at (a sliding one at its full size), shown in. One opening isn't
/// faded: in a layer its glass piles up and its bars lose their blur until it's over.
struct Lay {
    key: u64,
    lay: D2D_RECT_F,
    shown: D2D_RECT_F,
}

/// A split's line this frame.
struct Line {
    idx: usize,
    r: D2D_RECT_F,
    across: bool,
    closing: bool,
}

/// A pane folding away: its whole room, sliding, and the part of it still showing.
struct Fold {
    key: u64,
    at: D2D_RECT_F,
    shown: D2D_RECT_F,
    /// How much of it shows through: it fades as it goes.
    fade: f32,
}

/// Lays `node` out in `r`. `cut(pane)`: how far down that pane's list may go (its preview's band under it). `now`: None
/// for where everything ends up.
#[allow(clippy::too_many_arguments)]
fn lay_out(node: &mut Node, r: D2D_RECT_F, cut: &dyn Fn(u64) -> f32, now: Option<Instant>, idx: &mut usize, lays: &mut Vec<Lay>, lines: &mut Vec<Line>, folds: &mut Vec<Fold>) {
    lay_in(node, Room { r, exact: r, end: r }, cut, now, idx, lays, lines, folds)
}

/// A part of the window being laid out.
#[derive(Clone, Copy)]
struct Room {
    /// Where it is, in whole pixels.
    r: D2D_RECT_F,
    /// The same before rounding: an edge worked out from a rounded one jitters by a pixel as it slows down.
    exact: D2D_RECT_F,
    /// Where it ends up.
    end: D2D_RECT_F,
}

#[allow(clippy::too_many_arguments)]
fn lay_in(node: &mut Node, Room { r, exact, end }: Room, cut: &dyn Fn(u64) -> f32, now: Option<Instant>, idx: &mut usize, lays: &mut Vec<Lay>, lines: &mut Vec<Line>, folds: &mut Vec<Fold>) {
    let cut_r = |k: u64, r: D2D_RECT_F| D2D_RECT_F { bottom: cut(k).min(r.bottom).max(r.top), ..r };
    match node {
        Node::Leaf(k) => {
            let s = cut_r(*k, r);
            lays.push(Lay { key: *k, lay: s, shown: s });
        }
        Node::Split(s) => {
            let me = *idx;
            *idx += 1;
            let across = s.across;
            let along = |r: &D2D_RECT_F| if across { (r.left, r_w(r) - 1.0) } else { (r.top, r_h(r) - 1.0) };
            let ((start, total), (exact_start, exact_total), (end_start, end_total)) = (along(&r), along(&exact), along(&end));
            let min = if across { PANE_MIN_W } else { PANE_MIN_H };
            let first_of = |total: f32| (total * if total > 2.0 * min { s.share.clamp(min / total, 1.0 - min / total) } else { 0.5 }).round();
            let end_first = first_of(end_total);
            let k = now.map_or(s.open.target(), |n| s.open.value(n)).clamp(0.0, 1.0);
            let sliding = k < 1.0 || s.closing;
            // The sliding pane's full size: what it ends up with, or folding away, what it had. (Of the room as it is this
            // frame, that changed under it, and its edge ran ahead or behind.)
            let slider = !s.slide_first as usize;
            let full = if s.closing && s.full[slider] > 0.0 { s.full[slider] } else { [end_first, end_total - end_first][slider] };
            let exact_first = if sliding {
                if s.slide_first { full * k } else { exact_total - full * k }
            } else if let (Some(glide), Some(n)) = (s.settle.as_ref(), now) {
                let to = end_start + end_first;
                glide.from + (to - glide.from) * glide.by.value(n) - exact_start
            } else {
                first_of(total) + start - exact_start
            };
            let first = (exact_start + exact_first - start).round().clamp(0.0, total.max(0.0));
            let mk_in = |r: D2D_RECT_F, a: f32, b: f32| if across { D2D_RECT_F { left: a, right: b, ..r } } else { D2D_RECT_F { top: a, bottom: b, ..r } };
            let mk = |a: f32, b: f32| mk_in(r, a, b);
            let shown = [mk(start, start + first), mk(start + first + 1.0, start + total + 1.0)];
            let ends = if s.closing { [end, end] } else { [mk_in(end, end_start, end_start + end_first), mk_in(end, end_start + end_first + 1.0, end_start + end_total + 1.0)] };
            let exacts = [mk_in(exact, exact_start, exact_start + exact_first), mk_in(exact, exact_start + exact_first + 1.0, exact_start + exact_total + 1.0)];
            // The sliding pane at its full size, its inner edge on the line; between two others, its middle in the middle
            // of the part showing, so it's uncovered from there out.
            let whole = if s.centred {
                let (from, len) = along(&shown[slider]);
                let from = (from + (len + 1.0 - full) / 2.0).round();
                mk(from, from + full)
            } else if s.slide_first {
                mk(start + first - full, start + first)
            } else {
                mk(start + first + 1.0, start + first + 1.0 + full)
            };
            let line = mk(start + first, start + first + 1.0);
            if now.is_some() {
                s.line = line;
                s.room = r;
                if !s.closing {
                    s.full = [end_first, end_total - end_first];
                }
            }
            lines.push(Line { idx: me, r: line, across, closing: s.closing });
            let closing = s.closing;
            for (i, child) in [&mut s.a, &mut s.b].into_iter().enumerate() {
                if sliding && i == slider {
                    if closing {
                        // Emptied, folding away: the picture of it as it was.
                        if let Node::Leaf(key) = child {
                            folds.push(Fold { key: *key, at: whole, shown: shown[i], fade: k });
                        }
                        continue;
                    }
                    if let Node::Leaf(key) = child {
                        lays.push(Lay { key: *key, lay: cut_r(*key, whole), shown: cut_r(*key, shown[i]) });
                        continue;
                    }
                }
                lay_in(child, Room { r: shown[i], exact: exacts[i], end: ends[i] }, cut, now, idx, lays, lines, folds);
            }
        }
    }
}

pub(super) struct Dual {
    /// The panes without the keys (`Explorer::pane_key` says which is which).
    pub parked: Vec<Parked>,
    /// The previews of the columns the pane with the keys isn't in (app/previews.rs).
    pub bands: Vec<super::previews::Band>,
    tree: Node,
    /// The column of the pane with the keys (its bottom pane's key): whose preview `App`'s own fields hold.
    pub live_col: u64,
    /// A Looker View window: every pane shows the window's one photo.
    one_column: bool,
    /// Last laid out: each pane's shown rect.
    pub rects: Vec<(u64, D2D_RECT_F)>,
    /// A split's line held: which, the pointer along it then, and the share then.
    splitter: Option<(usize, f32, f32)>,
    /// What the pointer is over in a parked pane (its index): lit while it draws.
    pub hover: Option<(usize, Hit)>,
    /// The parked pane drawing now has a band of its own under it (its preview button lights).
    drawn_lit: bool,
}

/// A pane without the keys: its explorer, its fades, its hits as last drawn (its list's, and its band's when it's
/// a column's bottom pane).
pub(super) struct Parked {
    pub ex: Box<Explorer>,
    fades: ui::Fades<Hit>,
    hits: Vec<(Hit, D2D_RECT_F)>,
    band_hits: Vec<(Hit, D2D_RECT_F)>,
}

impl Parked {
    fn new(ex: Box<Explorer>) -> Parked {
        Parked { ex, fades: ui::Fades::new(), hits: Vec::new(), band_hits: Vec::new() }
    }

    pub fn fades_mut(&mut self) -> &mut ui::Fades<Hit> {
        &mut self.fades
    }

    pub fn set_band_hits(&mut self, hits: Vec<(Hit, D2D_RECT_F)>) {
        self.band_hits = hits;
    }
}

/// A dragged tab's targets, tint and floating card, kept between frames.
pub(super) struct TabDropUi {
    pub target: Option<Drop>,
    /// The list side, last drawn (one pane: the pane).
    main: D2D_RECT_F,
    /// The pane with the keys sliding open: the part of it showing (its room, `band_room`, is its full size).
    opening: Option<D2D_RECT_F>,
    /// The pane the tiles are for and their popping in.
    tiles_for: Option<u64>,
    tiles_in: Ease<1>,
    hot: HashMap<Tile, Ease<1>>,
    /// The tinted place: its rect gliding, its strength.
    tint: Option<Ease<4>>,
    shade: Ease<1>,
    /// The tab lifted off its strip: from where it was there to under the pointer.
    lift: Option<(D2D_RECT_F, Spring)>,
    /// The floating tab, as last drawn.
    pub card: Option<D2D_RECT_F>,
    /// Its size, as what it says comes and goes.
    card_size: Option<Ease<2>>,
    /// A tab just let go of.
    landed: Option<Landed>,
    /// The place a dropped tab took: its tint fades out over the pane as that comes in.
    fading: Option<(Ease<4>, Spring)>,
    /// The pane a tab was just dropped on, and when.
    pop: Option<(u64, Instant)>,
    /// The last frame drawn since (`paced`).
    pop_seen: Option<Instant>,
    /// That pane as it was, its room then: a picture (`Gfx::keep_frame`, as `UNDER`) the tab fades in over.
    under: Option<(u64, D2D_RECT_F)>,
    /// The list side, whole, as last laid out.
    side: D2D_RECT_F,
    /// Where each pane's room ends up, while any opens or closes.
    pub settled: Vec<(u64, D2D_RECT_F)>,
    /// Panes folding away: the room each had, as its picture shows it (`Gfx::keep_frame`).
    pictures: Vec<(u64, D2D_RECT_F)>,
    /// The frame being drawn is such a picture, of a pane whose tab has been taken.
    taken: bool,
    /// When the frame being drawn began: its panes are all laid out for then.
    clock: Option<Instant>,
}

/// How long a pane takes to fill its place after a tab is dropped on it.
const POP_SECS: f32 = 0.35;

/// How long a dropped tab takes to fade in over what its pane showed, and that picture's key.
const UNDER_SECS: f32 = 0.2;
const UNDER: u64 = u64::MAX;

/// When a drop that started at `start` counts from in a frame drawn `now`, the one before it drawn at `seen`: from its first
/// frame, and a slow frame counts as a 30th of a second. The tab's folder and photo load as it's dropped, and that took
/// most of the time the old tab had to fade out in: it just vanished.
fn paced(start: Instant, seen: Option<Instant>, now: Instant) -> Instant {
    const MOST: std::time::Duration = std::time::Duration::from_millis(33);
    match seen {
        Some(s) => start + now.saturating_duration_since(s).saturating_sub(MOST),
        None => now,
    }
}

/// The scale of a pane a tab was dropped on `t` seconds ago: it comes up a little smaller than its place and grows to
/// fill it, setting off gently and never past its size (from above it, it snapped). It isn't faded itself: that
/// takes a layer, and its acrylic only came in once that was over. What was there fades out over it (`lay_under`).
fn popped(t: f32) -> f32 {
    let w = 19.0 * t;
    1.0 - 0.06 * (1.0 + w) * (-w).exp()
}

/// The pane with the keys as it settles under a tab just dropped on it: its scale and about where.
#[derive(Clone, Copy)]
pub(super) struct Pop {
    scale: f32,
    about: (f32, f32),
    room: D2D_RECT_F,
}

impl Pop {
    /// Draws what follows as the pane is, inside it. Pair with `end`.
    pub fn begin(&self, g: &Gfx) {
        g.push_clip(self.room);
        g.push_fade(1.0, self.scale, self.about.0, self.about.1);
    }

    pub fn end(&self, g: &Gfx) {
        g.pop_fade();
        g.pop_clip();
    }
}

/// A tab just let go of: its card fading out, and it coming up on a pane's strip.
struct Landed {
    card: D2D_RECT_F,
    spec: TabSpec,
    pane: u64,
    id: u64,
    k: Ease<1>,
}

impl Default for TabDropUi {
    fn default() -> Self {
        TabDropUi {
            target: None,
            main: D2D_RECT_F::default(),
            opening: None,
            tiles_for: None,
            tiles_in: Ease::at([0.0]),
            hot: HashMap::new(),
            tint: None,
            shade: Ease::at([0.0]),
            lift: None,
            card: None,
            card_size: None,
            landed: None,
            fading: None,
            pop: None,
            pop_seen: None,
            under: None,
            side: D2D_RECT_F::default(),
            settled: Vec::new(),
            pictures: Vec::new(),
            taken: false,
            clock: None,
        }
    }
}

fn r_w(r: &D2D_RECT_F) -> f32 {
    r.right - r.left
}
fn r_h(r: &D2D_RECT_F) -> f32 {
    r.bottom - r.top
}

impl Dual {
    pub fn index_of(&self, key: u64) -> Option<usize> {
        self.parked.iter().position(|p| p.ex.pane_key() == key)
    }

    /// The panes still there, in reading order.
    pub fn order(&self) -> Vec<u64> {
        let mut v = Vec::new();
        self.tree.live_leaves(&mut v);
        v
    }

    /// Pane `key` is there (not folding away).
    pub fn has(&self, key: u64) -> bool {
        self.order().contains(&key)
    }

    /// Whose preview pane `key` shows: its own (any pane opens one of its own); a pane folding
    /// away, the live one's; a Looker View window's panes, the window's one.
    pub fn col_of(&self, key: u64) -> u64 {
        if self.one_column {
            return ONE_COLUMN;
        }
        if self.has(key) { key } else { self.live_col }
    }

    /// Each preview there is (its pane's key).
    pub fn columns(&self) -> Vec<u64> {
        if self.one_column {
            return vec![ONE_COLUMN];
        }
        self.order()
    }

    /// The band (index in `bands`) of column `col`.
    pub fn band_of(&self, col: u64) -> Option<usize> {
        self.bands.iter().position(|b| b.col == col)
    }

    /// The parked pane that carries band `j` (its column's bottom pane).
    pub fn band_pane(&self, j: usize) -> Option<usize> {
        self.index_of(self.bands.get(j)?.col)
    }

    pub fn drawn_lit(&self) -> bool {
        self.drawn_lit
    }
}

impl App {
    // --- Panes: focus, the others' work ---------------------------------------------------------------------

    /// More than one pane showing (not counting one folding away).
    pub(super) fn dual_on(&self) -> bool {
        self.dual.as_ref().is_some_and(|d| d.order().len() > 1)
    }

    fn pane_count(&self) -> usize {
        self.dual.as_ref().map_or(1, |d| d.order().len())
    }

    /// Parked pane `i` trades places with the pane with the keys (`App::explorer`), and its column's preview with
    /// `App`'s when it's in another column. Doing it again undoes it.
    pub(super) fn swap_in_pane(&mut self, d: &mut Dual, i: usize) {
        let col = d.col_of(d.parked[i].ex.pane_key());
        super::explorer::swap_pane(&mut self.explorer, &mut d.parked[i].ex);
        if col != d.live_col {
            if let Some(j) = d.band_of(col) {
                d.bands[j].swap(self);
                d.bands[j].col = d.live_col;
                d.live_col = col;
            }
        }
    }

    /// The pane being drawn (the one with the keys, or a parked one while `drawing_other`) shows its preview's
    /// band: a column's bottom pane does, unless the pane with the keys is in its column (the band is that one's).
    pub(super) fn band_under_drawing_pane(&self) -> bool {
        !self.drawing_other || self.dual.as_ref().is_some_and(|d| d.drawn_lit())
    }

    /// Parked pane `i` gets the keys (a press in it, Tab).
    pub(super) fn focus_pane(&mut self, i: usize) {
        // A pane given the keys on purpose (a press, Tab, "Show in folder") outranks the one restored at launch,
        // which waited for the first listing and took the keys back after a "Show in folder" had moved them.
        self.focus_second = None;
        let Some(d) = self.dual.as_ref() else { return };
        let Some(key) = d.parked.get(i).map(|p| p.ex.pane_key()) else { return };
        if !d.has(key) {
            return;
        }
        // Media plays in one preview at a time: the one losing the keys pauses (unless both panes share it).
        let same = d.col_of(key) == d.live_col;
        if let Some(p) = self.player().filter(|p| p.playing() && !same) {
            p.set_playing(false);
        }
        // The pane losing the keys lets its search box go: it stayed lit (and kept the caret) while another pane
        // had the keys. Its text, and so the filter, stays.
        if self.explorer.field == Some(super::explorer::EField::Filter) {
            self.remember_filter();
            self.explorer.field = None;
        }
        // What was said over the other Inspector isn't about this one.
        if self.toast.as_ref().is_some_and(|t| t.inspector) {
            self.toast = None;
        }
        let Some(mut d) = self.dual.take() else { return };
        self.swap_in_pane(&mut d, i);
        std::mem::swap(&mut self.fades, &mut d.parked[i].fades);
        d.hover = None;
        self.dual = Some(d);
        self.explorer.focused = true;
        // Saved at once: `preview_closed` now speaks for this pane's column (`save_tabs` notes which).
        self.save_tabs();
        self.invalidate();
    }

    /// Pane `key` gets the keys.
    pub(super) fn focus_key(&mut self, key: u64) {
        if let Some(i) = self.dual.as_ref().and_then(|d| d.index_of(key)) {
            self.focus_pane(i);
        }
    }

    /// The next pane in reading order (Tab, the tab menu's Move to other pane).
    fn next_pane(&self) -> Option<u64> {
        let order = self.dual.as_ref()?.order();
        let me = self.explorer.pane_key();
        let at = order.iter().position(|k| *k == me)?;
        (order.len() > 1).then(|| order[(at + 1) % order.len()])
    }

    /// The next pane takes the keys (Tab).
    pub(super) fn focus_other(&mut self) {
        if let Some(k) = self.next_pane() {
            self.focus_key(k);
        }
    }

    /// Runs `f` with parked pane `i` (and its column's preview) as the pane with the keys, then puts it back.
    pub(super) fn with_parked<R>(&mut self, i: usize, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let mut d = self.dual.take()?;
        if i >= d.parked.len() {
            self.dual = Some(d);
            return None;
        }
        self.swap_in_pane(&mut d, i);
        self.dual = Some(d);
        let was = std::mem::replace(&mut self.other_band, true);
        let out = f(self);
        self.other_band = was;
        if let Some(mut d) = self.dual.take() {
            if i < d.parked.len() {
                self.swap_in_pane(&mut d, i);
            }
            self.dual = Some(d);
        }
        self.invalidate();
        Some(out)
    }

    /// `with_parked` for the pane whose key is `key` (what arrives for it in the background).
    pub(super) fn with_pane<R>(&mut self, key: u64, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let i = self.dual.as_ref()?.index_of(key)?;
        self.with_parked(i, f)
    }

    /// A serial (a listing's, a search's) or a watcher's pane key belongs to a parked pane.
    pub(super) fn is_other_pane(&self, key: u64) -> bool {
        self.explorer.pane_key() != key && self.dual.as_ref().is_some_and(|d| d.index_of(key).is_some())
    }

    /// Runs `f` for each other column's preview (swapped in with its bottom pane).
    pub(super) fn for_bands(&mut self, mut f: impl FnMut(&mut App)) {
        let n = self.dual.as_ref().map_or(0, |d| d.bands.len());
        for j in 0..n {
            if let Some(i) = self.dual.as_ref().and_then(|d| d.band_pane(j)) {
                self.with_parked(i, &mut f);
            }
        }
    }

    /// The first other column's preview for which `f` says something.
    pub(super) fn find_band<R>(&mut self, mut f: impl FnMut(&mut App) -> Option<R>) -> Option<R> {
        let n = self.dual.as_ref().map_or(0, |d| d.bands.len());
        for j in 0..n {
            if let Some(i) = self.dual.as_ref().and_then(|d| d.band_pane(j)) {
                if let Some(r) = self.with_parked(i, &mut f).flatten() {
                    return Some(r);
                }
            }
        }
        None
    }

    /// What a parked pane has at (x, y), as it was drawn (None: nothing of its own there).
    pub(super) fn other_pane_hit(&self, x: f32, y: f32) -> Option<Hit> {
        let Some(Hit::OtherPane(i)) = self.hit(x, y) else { return None };
        let p = self.dual.as_ref()?.parked.get(i as usize)?;
        // Its preview is drawn over its list, so its hits come first.
        let find = |hits: &[(Hit, D2D_RECT_F)]| hits.iter().rev().find(|(_, r)| contains(r, x, y)).map(|&(h, _)| h);
        find(&p.band_hits).or_else(|| find(&p.hits))
    }

    /// Where a drag over parked pane `i` at (x, y) would drop, and the shape to outline: a folder row, a column's
    /// folder, a crumb or a tab of that pane as it was drawn; else the pane's own folder (a drop
    /// over another pane's folder went into the folder that pane showed, a drop on its other tab into its front one).
    pub(super) fn other_pane_target(&self, i: usize, x: f32, y: f32) -> Option<(PathBuf, D2D_RECT_F)> {
        let p = self.dual.as_ref()?.parked.get(i)?;
        let ex = &p.ex;
        let rect = |h: Hit| p.hits.iter().rev().find(|(id, r)| *id == h && contains(r, x, y)).map(|&(_, r)| r);
        let folder = |r: &crate::explorer::Row| r.is_folder().then(|| r.path.clone());
        let inner = self.other_pane_hit(x, y);
        let found = match inner {
            Some(Hit::ExplorerRow(vi) | Hit::RowArrow(vi) | Hit::RowSize(vi)) => match ex.row(vi).and_then(folder) {
                Some(f) => Some((f, Hit::ExplorerRow(vi))),
                // A file in a folder open in that list: the folder.
                None => match ex.tree_drop(vi) {
                    super::explorer_tree::TreeDrop::Into(dir, _) => Some((dir, Hit::ExplorerRow(vi))),
                    _ => None,
                },
            },
            Some(h @ Hit::ColumnRow(c, j)) => ex.cols.panes.get(c as usize).and_then(|c| c.rows.get(j)).and_then(folder).map(|f| (f, h)),
            Some(h @ Hit::Crumb(j)) => {
                ex.place.as_ref().and_then(|pl| crate::explorer::crumbs(pl).get(j).and_then(|c| c.folder()).map(|f| (f.to_path_buf(), h)))
            }
            Some(Hit::Tab(j) | Hit::TabClose(j)) => {
                let place = if j as usize == ex.active_tab { ex.place.clone() } else { ex.tabs.get(j as usize).and_then(|t| t.place.clone()) };
                match place {
                    Some(crate::explorer::Place::Folder(f)) => Some((f, Hit::Tab(j))),
                    _ => return None,
                }
            }
            _ => None,
        };
        if let Some((f, h)) = found {
            return Some((f, rect(h)?));
        }
        // Over its list (a file's row, the empty space, the card round it): its folder, the list lit whole, as in
        // the pane with the keys (it outlined the whole pane, tabs and buttons too).
        if !matches!(inner, Some(Hit::ExplorerList | Hit::ExplorerCard | Hit::ExplorerRow(_) | Hit::GroupHead(_))) {
            return None;
        }
        match ex.place.clone()? {
            crate::explorer::Place::Folder(f) => Some((f, ex.drop_area?)),
            _ => None,
        }
    }

    /// The pointer moved: what it's over in a parked pane, redrawn when that changes.
    pub(super) fn other_pane_hover(&mut self, x: f32, y: f32) {
        let h = match self.hover {
            Some(Hit::OtherPane(i)) if self.menu.is_none() => self.other_pane_hit(x, y).map(|h| (i as usize, h)),
            _ => None,
        };
        let Some(d) = self.dual.as_mut() else { return };
        if d.hover != h {
            d.hover = h;
            self.invalidate();
        }
    }

    /// A press over a parked pane: it takes the keys, and the press goes on to what's under it there.
    pub(super) fn pane_press_focus(&mut self, x: f32, y: f32) {
        if self.menu.is_some() || self.dialog.is_some() || self.page_open() {
            return;
        }
        let Some(Hit::OtherPane(i)) = self.hit(x, y) else { return };
        // What the press is on there, in that pane's own terms (the same once it's swapped in).
        let inner = self.other_pane_hit(x, y);
        self.focus_pane(i as usize);
        // On a row that isn't selected (no Ctrl or Shift): it's picked now, not when the button comes up, so the
        // pane's old selection doesn't light up with the keys for as long as the button is held.
        if let Some(Hit::ExplorerRow(vi)) = inner {
            let (ctrl, shift) = unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) };
            let unselected = self.explorer.row(vi).is_some_and(|r| !self.explorer.is_selected(&r.path));
            if !ctrl && !shift && unselected && !self.marquee_starts_at(x, true) {
                self.explorer_pick(vi);
            }
        }
        self.render(); // its hits, now the live ones
    }

    // --- Layout ---------------------------------------------------------------------------------------------

    /// Each pane's rect in `main` (before its band is cut out of it); one pane: the whole of it.
    pub(super) fn pane_rooms(&mut self, main: D2D_RECT_F) -> Vec<(u64, D2D_RECT_F)> {
        let live = self.explorer.pane_key();
        self.tab_drop.side = main;
        self.settle_rooms();
        let now = self.tab_drop.clock.unwrap_or_else(Instant::now);
        self.tab_drop.opening = None;
        let Some(d) = self.dual.as_mut() else { return vec![(live, main)] };
        d.tree.step(now);
        let mut lays = Vec::new();
        lay_out(&mut d.tree, main, &|_| f32::INFINITY, Some(now), &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        // One sliding open has its whole room from the start, so its Inspector slides in with its list (squeezed into the
        // part showing, its buttons ran into each other).
        let wide = |l: &Lay| l.key == live && (r_w(&l.lay) > r_w(&l.shown) + 0.5 || r_h(&l.lay) > r_h(&l.shown) + 0.5);
        self.tab_drop.opening = lays.iter().find(|l| wide(l)).map(|l| l.shown);
        lays.iter().map(|l| (l.key, if wide(l) { l.lay } else { l.shown })).collect()
    }

    /// The Inspector's band of the pane with the keys, as much of it as shows while that slides open.
    pub(super) fn band_showing(&self) -> D2D_RECT_F {
        let b = self.band();
        self.tab_drop.opening.map_or(b, |s| {
            let (left, top) = (b.left.max(s.left), b.top.max(s.top));
            D2D_RECT_F { left, top, right: b.right.min(s.right + 1.0).max(left), bottom: b.bottom.min(s.bottom + 1.0).max(top) }
        })
    }

    /// A frame begins: while panes open or close, each Inspector's room is this frame's before its photo is drawn (that
    /// comes before the panes do; a frame behind, it left a gap beside the line).
    pub(super) fn advance_panes(&mut self) {
        let now = Instant::now();
        self.tab_drop.clock = Some(now);
        let ui = &mut self.tab_drop;
        if let Some(p) = ui.pop.as_mut().filter(|p| now.saturating_duration_since(p.1).as_secs_f32() < POP_SECS || ui.pop_seen.is_none() || ui.under.is_some()) {
            p.1 = paced(p.1, ui.pop_seen, now);
            ui.pop_seen = Some(now);
        }
        let side = self.tab_drop.side;
        let Some(d) = self.dual.as_mut().filter(|_| r_w(&side) > 0.0) else { return };
        if !d.tree.animating(now) {
            return;
        }
        let live = self.explorer.pane_key();
        for (k, r) in self.pane_rooms(side) {
            // At the list side's right edge it runs on to the card's, as `draw_explorer` has it.
            let r = Some(D2D_RECT_F { right: if (r.right - side.right).abs() <= 0.5 { side.right + 1.0 } else { r.right }, ..r });
            if k == live {
                self.explorer.band_room = r;
            } else if let Some(d) = self.dual.as_mut()
                && let Some(j) = d.band_of(k)
            {
                d.bands[j].band_room = r;
            }
        }
    }

    /// Works out where the panes' rooms end up, while any opens or closes.
    fn settle_rooms(&mut self) {
        self.tab_drop.settled.clear();
        let side = self.tab_drop.side;
        let Some(d) = self.dual.as_mut().filter(|_| r_w(&side) > 0.0) else { return };
        if !d.tree.animating(Instant::now()) {
            return;
        }
        let mut lays = Vec::new();
        lay_out(&mut d.tree, side, &|_| f32::INFINITY, None, &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        self.tab_drop.settled = lays.into_iter().map(|l| (l.key, l.shown)).collect();
    }

    /// The room pane `key` ends up with, while any pane opens or closes.
    pub(super) fn settled_room(&self, key: u64) -> Option<D2D_RECT_F> {
        self.tab_drop.settled.iter().find(|s| s.0 == key).map(|s| s.1)
    }

    /// Keeps a picture of pane `key`, about to lose its last tab: it's what folds away. `taken`: the tab went elsewhere, so
    /// the picture hasn't got it.
    fn picture_pane(&mut self, key: u64, taken: bool) {
        let side = self.tab_drop.side;
        if !crate::motion::enabled() || r_w(&side) <= 0.0 || unsafe { IsIconic(self.hwnd).as_bool() } {
            return;
        }
        let Some(d) = self.dual.as_mut() else { return };
        let mut lays = Vec::new();
        lay_out(&mut d.tree, side, &|_| f32::INFINITY, Some(Instant::now()), &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        let Some(room) = lays.iter().find(|l| l.key == key).map(|l| l.shown) else { return };
        let Some(g) = self.gfx.as_ref() else { return };
        g.keep_frame(key);
        self.tab_drop.taken = taken;
        self.render();
        self.tab_drop.taken = false;
        self.tab_drop.pictures.retain(|p| p.0 != key);
        self.tab_drop.pictures.push((key, room));
    }

    /// Pictures pane `key` just before a tab is let go over it, highlight and all: the tab fades in over that.
    pub(super) fn picture_under(&mut self, key: u64) {
        self.tab_drop.under = None;
        if !crate::motion::enabled() || r_w(&self.tab_drop.side) <= 0.0 {
            return;
        }
        let side = self.tab_drop.side;
        let mut lays = Vec::new();
        if let Some(d) = self.dual.as_mut() {
            lay_out(&mut d.tree, side, &|_| f32::INFINITY, Some(Instant::now()), &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        }
        // (The only pane: all of it.)
        let Some(room) = lays.iter().find(|l| l.key == key).map(|l| l.shown).or(self.dual.is_none().then_some(side)) else { return };
        let Some(g) = self.gfx.as_ref() else { return };
        g.keep_frame(UNDER);
        self.render();
        self.tab_drop.under = Some((key, room));
    }

    /// Pane `key`'s whole room as it shows this frame, its Inspector's band in it.
    fn pane_whole(&mut self, key: u64) -> Option<D2D_RECT_F> {
        let (side, now) = (self.tab_drop.side, self.tab_drop.clock.unwrap_or_else(Instant::now));
        let d = self.dual.as_mut()?;
        let mut lays = Vec::new();
        lay_out(&mut d.tree, side, &|_| f32::INFINITY, Some(now), &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        lays.iter().find(|l| l.key == key).map(|l| l.shown)
    }

    /// Lays `picture_under`'s picture over the frame, less of it each time, its pane at `shown` now. True while there's
    /// some left.
    fn lay_under(&mut self, g: &Gfx, now: Instant, shown: D2D_RECT_F) -> bool {
        let Some((key, room)) = self.tab_drop.under else { return false };
        let t = self.tab_drop.pop.filter(|p| p.0 == key).map_or(0.0, |p| now.saturating_duration_since(p.1).as_secs_f32());
        if t >= UNDER_SECS {
            self.tab_drop.under = None;
            return false;
        }
        let fade = 1.0 - crate::motion::smooth(t / UNDER_SECS);
        self.lay_picture(g, UNDER, room, room, room, fade);
        // The pane grows as the one the tab came from closes: over what it gains goes a line of the picture's ground from
        // just inside that edge, drawn out, or the tab showed there at full strength at once. Inside the highlight's
        // outline, and on the right between the scrollbar and the drop tile.
        let (inset, past_bar) = (7.0, 12.0);
        let (l, r) = (rect(room.left + inset, room.top, 1.0, r_h(&room)), rect(room.right - past_bar - 1.0, room.top, 1.0, r_h(&room)));
        let (u, d) = (rect(room.left, room.top + inset, r_w(&room), 1.0), rect(room.left, room.bottom - inset - 1.0, r_w(&room), 1.0));
        for (from, to) in [
            (l, D2D_RECT_F { left: shown.left, right: room.left, ..room }),
            (r, D2D_RECT_F { left: room.right, right: shown.right, ..room }),
            (u, D2D_RECT_F { top: shown.top, bottom: room.top, ..room }),
            (d, D2D_RECT_F { top: room.bottom, bottom: shown.bottom, ..room }),
        ] {
            if r_w(&to) > 0.5 && r_h(&to) > 0.5 {
                self.lay_picture(g, UNDER, from, to, to, fade);
            }
        }
        true
    }

    /// `Gfx::lay_kept`, but for Windows' buttons.
    fn lay_picture(&self, g: &Gfx, key: u64, from: D2D_RECT_F, to: D2D_RECT_F, shown: D2D_RECT_F, fade: f32) {
        let caps = self.size_dip().0 - 3.0 * CAPTION_W - 8.0;
        if self.chrome() && shown.top < TITLE_H && shown.right > caps {
            let row = TITLE_H.min(shown.bottom);
            g.lay_kept(key, from, to, D2D_RECT_F { bottom: row, right: caps, ..shown }, fade);
            g.lay_kept(key, from, to, D2D_RECT_F { top: row, ..shown }, fade);
        } else {
            g.lay_kept(key, from, to, shown, fade);
        }
    }

    /// The pane with the keys settling under a dropped tab. Its Inspector goes with it, so both grow from the edge
    /// between them: that stays put, and no gap opens there.
    pub(super) fn pop(&self) -> Option<Pop> {
        let now = self.tab_drop.clock.unwrap_or_else(Instant::now);
        let t = self.tab_drop.pop.filter(|p| p.0 == self.explorer.pane_key()).map(|p| now.saturating_duration_since(p.1).as_secs_f32()).filter(|t| *t < POP_SECS);
        if t.is_none() && self.tab_drop.opening.is_none() {
            return None;
        }
        let scale = t.map_or(1.0, popped);
        let room = self.explorer.band_room?;
        let mut about = ((room.left + room.right) / 2.0, (room.top + room.bottom) / 2.0);
        let b = self.band();
        if self.preview_below() && b.right > b.left && b.bottom > b.top {
            match self.inspector_side() {
                crate::settings::InspectorSide::Auto | crate::settings::InspectorSide::Bottom => about.1 = b.top,
                crate::settings::InspectorSide::Top => about.1 = b.bottom,
                crate::settings::InspectorSide::Left => about.0 = b.right,
                crate::settings::InspectorSide::Right => about.0 = b.left,
            }
        }
        Some(Pop { scale, about, room: self.tab_drop.opening.unwrap_or(room) })
    }

    /// The list side of the explorer card: one pane, or several, each stopping above its own band (`cuts`: the
    /// band's top, by pane).
    pub(super) fn draw_panes(&mut self, g: &Gfx, main: D2D_RECT_F, frame_inner: D2D_RECT_F, cuts: &[(u64, f32)]) -> bool {
        // The pane with the keys has no tab coming in (it may have been a parked pane last frame), but from another window.
        self.explorer.strip.incoming = self.tab_guest.filter(|t| !self.on_line_tile((t.0, t.1)));
        let on_tile = self.explorer.strip.drag.as_ref().is_some_and(|d| d.active && self.on_line_tile((d.x, d.y)));
        if let Some(d) = self.explorer.strip.drag.as_mut() {
            d.on_tile = on_tile;
        }
        self.aim_landing();
        let cut = |k: u64| cuts.iter().find(|(p, _)| *p == k).map_or(f32::INFINITY, |(_, t)| t - 1.0);
        let now = self.tab_drop.clock.unwrap_or_else(Instant::now);
        let Some(mut d) = self.dual.take() else {
            let fading = self.lay_under(g, now, self.tab_drop.side);
            let r = D2D_RECT_F { bottom: cuts.first().map_or(f32::INFINITY, |(_, t)| t - 1.0).min(main.bottom).max(main.top), ..main };
            self.tab_drop.main = r;
            self.tab_drop.pictures.clear();
            return self.draw_pane(g, r, frame_inner) | fading;
        };
        self.tab_drop.main = main;
        let (mut lays, mut lines, mut folds) = (Vec::new(), Vec::new(), Vec::new());
        lay_out(&mut d.tree, main, &cut, Some(now), &mut 0, &mut lays, &mut lines, &mut folds);
        d.rects = lays.iter().map(|l| (l.key, l.shown)).collect();
        let mut moving = d.tree.animating(now);
        self.dual = Some(d);
        if let Some((key, room)) = self.tab_drop.under {
            let shown = lays.iter().find(|l| l.key == key).map_or(room, |l| l.shown);
            // (Its Inspector's band too, cut off `lays`.)
            let shown = self.pane_whole(key).unwrap_or(shown);
            moving |= self.lay_under(g, now, shown);
        }
        // The panes folding away, pushed out by the ones beside them (not over Windows' buttons).
        self.tab_drop.pictures.retain(|p| folds.iter().any(|f| f.key == p.0));
        for f in &folds {
            let Some(room) = self.tab_drop.pictures.iter().find(|p| p.0 == f.key).map(|p| p.1) else { continue };
            self.lay_picture(g, f.key, room, rect(f.at.left, f.at.top, r_w(&room), r_h(&room)), f.shown, f.fade);
        }
        let live_key = self.explorer.pane_key();
        // A tab dragged in the pane with the keys: the others' strips open a slot for it while it's over them.
        let incoming = self.tab_drag_pointer();
        for l in lays.iter().filter(|l| l.key != live_key) {
            if let Some(i) = self.dual.as_ref().and_then(|d| d.index_of(l.key)) {
                moving |= self.draw_parked(g, i, l, frame_inner, incoming);
            }
        }
        if let Some(l) = lays.iter().find(|l| l.key == live_key) {
            let pop = self.tab_drop.pop.filter(|p| p.0 == live_key).map(|p| now.saturating_duration_since(p.1).as_secs_f32());
            moving |= pop.is_some_and(|t| t < POP_SECS);
            let (scale, (x, y)) = self.pop().map_or((1.0, (0.0, 0.0)), |p| (p.scale, p.about));
            g.push_clip(l.shown);
            g.push_fade(1.0, scale, x, y);
            moving |= self.draw_pane(g, l.lay, frame_inner);
            g.pop_fade();
            g.pop_clip();
        }
        // Each split's line, a grip either side of it.
        let t = theme::t();
        let held = self.dual.as_ref().and_then(|d| d.splitter.map(|s| s.0));
        for ln in &lines {
            // Up to a title bar of its own, it fades out beside the tabs as the sidebar's does.
            if ln.across && ln.r.top == main.top && self.title_bar_h() > 0.0 {
                super::explorer_view::line_under_title(g, ln.r);
            } else {
                crate::ui::hairline(g, ln.r, t.divider);
            }
            if ln.closing {
                continue;
            }
            let grip = if ln.across {
                D2D_RECT_F { left: ln.r.left - 3.0, right: ln.r.right + 3.0, top: ln.r.top + STRIP_H, ..ln.r }
            } else {
                D2D_RECT_F { top: ln.r.top - 3.0, bottom: ln.r.bottom + 3.0, ..ln.r }
            };
            let hit = Hit::PaneSplitter(ln.idx as u8);
            self.hits.add(hit, grip);
            let is_held = held == Some(ln.idx);
            let h = self.fades.hover(hit, self.hover == Some(hit) || is_held);
            if h > 0.0 {
                let line = if ln.across { D2D_RECT_F { left: ln.r.left - 0.5, right: ln.r.right + 0.5, ..grip } } else { D2D_RECT_F { top: ln.r.top - 0.5, bottom: ln.r.bottom + 0.5, ..grip } };
                g.fill(line, gfx::rgba(if is_held { t.accent } else { t.ink }, h * if is_held { 1.0 } else { 0.35 }));
            }
        }
        // Folded away: they go.
        let mut done = Vec::new();
        if let Some(d) = self.dual.as_ref() {
            d.tree.folded(now, &mut done);
        }
        if !done.is_empty() {
            self.change_tree(|d| {
                for k in &done {
                    d.tree.remove_leaf(*k);
                }
                d.parked.retain(|p| !done.contains(&p.ex.pane_key()));
            });
            if self.dual.as_ref().is_some_and(|d| d.parked.is_empty()) {
                self.dual = None;
            }
            self.save_tabs();
            moving = true;
        }
        moving
    }

    /// Parked pane `i`, swapped in to draw (its own hover and fades, not lit), its hits folded into one.
    fn draw_parked(&mut self, g: &Gfx, i: usize, l: &Lay, frame_inner: D2D_RECT_F, incoming: Option<(f32, f32, f32)>) -> bool {
        let Some(mut d) = self.dual.take() else { return false };
        let key = d.parked[i].ex.pane_key();
        let col = d.col_of(key);
        d.drawn_lit = col == key && col != d.live_col;
        let hover_i = d.hover.filter(|(j, _)| *j == i).map(|(_, h)| h);
        self.swap_in_pane(&mut d, i);
        self.explorer.strip.incoming = incoming;
        std::mem::swap(&mut self.fades, &mut d.parked[i].fades);
        self.fades.begin();
        self.fades.instant_out = true;
        self.dual = Some(d);
        let (hover, pressed, focused, menu) = (self.hover.take(), self.pressed.take(), self.explorer.focused, self.menu.take());
        self.hover = if hover == Some(Hit::OtherPane(i as u8)) { hover_i } else { None };
        self.explorer.focused = false;
        let n = self.hits.len();
        g.push_clip(l.shown);
        self.drawing_other = true;
        let mut moving = self.draw_pane(g, l.lay, frame_inner);
        self.drawing_other = false;
        g.pop_clip();
        let own = self.hits.items()[n..].to_vec();
        self.hits.truncate(n);
        self.hits.add(Hit::OtherPane(i as u8), l.shown);
        self.hover = hover;
        self.pressed = pressed;
        self.explorer.focused = focused;
        self.menu = menu;
        let Some(mut d) = self.dual.take() else { return moving };
        d.parked[i].hits = own;
        moving |= self.fades.moving;
        std::mem::swap(&mut self.fades, &mut d.parked[i].fades);
        self.swap_in_pane(&mut d, i);
        d.drawn_lit = false;
        self.dual = Some(d);
        moving
    }

    // --- Making and closing panes ---------------------------------------------------------------------------

    /// Changes the tree (`f`), then gives each column a preview: one keeps following a pane of its column that's
    /// still there, a column that lost all its panes loses its preview, a new column gets a new (closed) one.
    fn change_tree(&mut self, f: impl FnOnce(&mut Dual)) {
        let Some(mut d) = self.dual.take() else { return };
        let live = self.explorer.pane_key();
        let mut keys = vec![live];
        keys.extend(d.parked.iter().map(|p| p.ex.pane_key()));
        let old: Vec<(u64, u64)> = keys.iter().map(|&k| (k, d.col_of(k))).collect();
        f(&mut d);
        let leaves = d.order();
        let now_col = |d: &Dual, c: u64| old.iter().filter(|(k, oc)| *oc == c && leaves.contains(k)).map(|(k, _)| d.col_of(*k)).next();
        d.live_col = d.col_of(live);
        let mut taken = vec![d.live_col];
        let bands = std::mem::take(&mut d.bands);
        for mut b in bands {
            match now_col(&d, b.col) {
                Some(c) if !taken.contains(&c) => {
                    b.col = c;
                    taken.push(c);
                    d.bands.push(b);
                }
                // Closed with a long video in its preview: that remembers where it was.
                _ => {
                    if let Some(v) = b.preview.video_mut().filter(|_| self.settings.video_resume) {
                        v.keep_place(&v.path);
                    }
                }
            }
        }
        for c in d.columns() {
            if !taken.contains(&c) {
                d.bands.push(super::previews::Band::new(self, c));
                taken.push(c);
            }
        }
        self.dual = Some(d);
    }

    /// One pane so far: the tree starts as it.
    fn ensure_dual(&mut self) {
        if self.dual.is_some() {
            return;
        }
        let key = self.explorer.pane_key();
        let one_column = self.view_only;
        self.dual = Some(Dual {
            parked: Vec::new(),
            bands: Vec::new(),
            tree: Node::Leaf(key),
            live_col: if one_column { ONE_COLUMN } else { key },
            one_column,
            rects: Vec::new(),
            splitter: None,
            hover: None,
            drawn_lit: false,
        });
    }

    /// Tab `from` of the pane with the keys becomes a pane of its own on `side` of pane `target`, sliding in; a
    /// pane's only tab split from itself is copied instead (the menu's Split with one tab). The new pane gets the
    /// keys; a pane its only tab left folds away.
    pub(super) fn split_with(&mut self, target: u64, from: usize, side: Side) {
        if target == self.explorer.pane_key() || self.dual.as_ref().is_some_and(|d| d.has(target)) {
            self.split_to(from, Drop::Split { pane: target, side });
        }
    }

    /// A pane's only tab dropped at `at` stays, and a copy of it goes there: split from itself, or put on a line right
    /// beside its own pane (moved there, the pane would only fold away beside it).
    fn copies(&self, at: Drop) -> bool {
        let live = self.explorer.pane_key();
        self.explorer.tabs.len() == 1
            && match at {
                Drop::Split { pane, .. } => pane == live,
                Drop::Between { before, after } => self.dual.as_ref().and_then(|d| d.tree.between(before, after)).is_some_and(|b| b.beside(live)),
                _ => false,
            }
    }

    /// Tab `from` of the pane with the keys becomes a pane of its own at `at` (a side of a pane, or a line).
    fn split_to(&mut self, from: usize, at: Drop) {
        let live = self.explorer.pane_key();
        let lone = self.explorer.tabs.len() == 1;
        let copied = self.copies(at);
        // (A pane's only tab leaving it doesn't add a pane: that one folds away.)
        if (self.pane_count() >= MAX_PANES && (!lone || copied)) || from >= self.explorer.tabs.len() {
            return;
        }
        let emptied = lone && !copied;
        if emptied {
            self.picture_pane(live, true);
        }
        let inspected = self.inspected(from);
        let t = if !lone {
            if from == self.explorer.active_tab {
                self.park_tab();
            }
            let t = self.take_tab(from);
            if inspected.is_some() {
                self.leave_inspector();
            }
            t
        } else if copied {
            TabState { place: self.tab_place(from), layout: self.explorer.look.layout, ..TabState::default() }
        } else {
            // The tab in front takes its state (place, history, selection) with it.
            self.park_tab();
            self.explorer.watcher = None;
            self.explorer.active_tab = 0;
            self.explorer.tabs.remove(0)
        };
        // (All of it sets off at once.)
        let now = Instant::now();
        self.add_pane(at, t, now);
        // Its Inspector goes with it: the same one when the pane it left goes, else another of the same file.
        let whole = inspected.is_some() && emptied;
        if whole
            && let Some(mut d) = self.dual.take()
        {
            if let Some(j) = d.band_of(live) {
                d.bands[j].preview.swap(self);
            }
            self.dual = Some(d);
        }
        if emptied {
            self.fold_pane(live, now);
            // (The row without the pane that left.)
            self.even_row(at, now);
        }
        self.unpark_tab(0);
        if let Some(i) = inspected {
            self.inspect_again(i, whole);
        }
        self.settle_rooms();
        self.save_tabs();
    }

    /// The panes in the row (or stack) of the one with the keys, just made on a line, all take the same size.
    fn even_row(&mut self, at: Drop, now: Instant) {
        let key = self.explorer.pane_key();
        if matches!(at, Drop::Between { .. })
            && let Some(d) = self.dual.as_mut()
            && let Some(across) = d.tree.parent(key).map(|(s, _)| s.across)
            && let Some(row) = d.tree.row_mut(key, across)
        {
            row.even(across, now);
        }
    }

    /// A new pane with tab `t` at `at`, sliding in, with the keys.
    fn add_pane(&mut self, at: Drop, t: TabState, now: Instant) {
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let mut other = Box::new(Explorer::new_pane(key));
        other.tabs = vec![TabState { id: 0, ..t }];
        other.set_next_tab_id(1);
        self.ensure_dual();
        self.change_tree(|d| {
            match at {
                Drop::Split { pane, side } => d.tree.split_leaf(pane, key, side),
                Drop::Between { before, after } => d.tree.split_between(before, after, key, now),
                Drop::Join { .. } | Drop::Strip { .. } => false,
            };
            d.parked.push(Parked::new(other));
        });
        self.focus_key(key);
        self.even_row(at, now);
    }

    /// A tab from another window, at `place`, in a new pane at `at` (a side of a pane, or a line).
    pub(super) fn split_new(&mut self, at: Drop, place: crate::explorer::Place) {
        self.load_tabs();
        self.add_pane(at, TabState { place: Some(place), layout: self.settings.explorer_layout, ..TabState::default() }, Instant::now());
        self.unpark_tab(0);
        self.settle_rooms();
        self.save_tabs();
    }

    /// Tab `from` of the pane with the keys goes to pane `key`, at `slot` (its end: None), and that pane takes the
    /// keys with it in front. A pane left with no tabs folds away.
    pub(super) fn move_to_pane(&mut self, key: u64, from: usize, slot: Option<usize>) {
        if !self.dual.as_ref().is_some_and(|d| d.has(key)) || key == self.explorer.pane_key() || from >= self.explorer.tabs.len() {
            return;
        }
        let alone = self.explorer.tabs.len() == 1;
        let old = self.explorer.pane_key();
        // Pictured before its rows go with the tab.
        if alone {
            self.picture_pane(old, true);
        }
        // The tab in front takes its state (place, history, selection) with it.
        if from == self.explorer.active_tab {
            self.park_tab();
        }
        let inspected = self.inspected(from);
        let t = if alone {
            self.explorer.watcher = None;
            self.explorer.active_tab = 0;
            self.explorer.tabs.remove(0)
        } else {
            let t = self.take_tab(from);
            if inspected.is_some() {
                self.leave_inspector();
            }
            t
        };
        self.focus_key(key);
        if alone {
            self.fold_pane(old, Instant::now());
        }
        self.park_tab();
        let id = self.explorer.take_tab_id();
        let at = slot.unwrap_or(self.explorer.tabs.len()).min(self.explorer.tabs.len());
        self.explorer.tabs.insert(at, TabState { id, ..t });
        self.explorer.strip.animate();
        self.unpark_tab(at);
        if let Some(i) = inspected {
            self.inspect_again(i, false);
        }
    }

    /// The tab menu's Move to other pane: the next one.
    pub(super) fn move_to_other(&mut self, from: usize) {
        if let Some(k) = self.next_pane().filter(|_| from < self.explorer.tabs.len()) {
            self.move_to_pane(k, from, None);
        }
    }

    /// The pane with the keys closes (its last tab closed): the pane beside it takes the keys and its room.
    pub(super) fn close_live_pane(&mut self) {
        if !self.dual_on() {
            return;
        }
        let me = self.explorer.pane_key();
        self.finish_fold_beside(me);
        let heir = self.dual.as_ref().and_then(|d| {
            let (s, first) = d.tree.parent(me)?;
            let mut v = Vec::new();
            (if first { &s.b } else { &s.a }).live_leaves(&mut v);
            v.first().copied()
        });
        let Some(heir) = heir.or_else(|| self.next_pane()) else { return };
        self.picture_pane(me, false);
        self.explorer.watcher = None;
        crate::foldersize::request(crate::foldersize::Owner { hwnd: self.hwnd.0 as isize, pane: me }, Vec::new());
        self.size_fx.forget_pane(me);
        crate::syncstatus::show(self.hwnd.0 as isize, me, Vec::new());
        self.explorer.tabs.clear();
        self.focus_key(heir);
        self.fold_pane(me, Instant::now());
        self.save_tabs();
    }

    /// A pane still folding away beside pane `key` goes at once, before `key` folds too: a split folds one part only, so
    /// the emptied pane came back, with no tab.
    fn finish_fold_beside(&mut self, key: u64) {
        let Some(gone) = self.dual.as_ref().and_then(|d| d.tree.folding_beside(key)) else { return };
        self.change_tree(|d| {
            d.tree.remove_leaf(gone);
            d.parked.retain(|p| p.ex.pane_key() != gone);
            // (It goes by where its pane is in `parked`.)
            d.hover = None;
        });
        self.tab_drop.pictures.retain(|p| p.0 != gone);
    }

    /// Pane `key` (parked, empty now) folds away, the pane beside it sliding over its room.
    fn fold_pane(&mut self, key: u64, now: Instant) {
        // (Through `change_tree`: a pane folding away is out of the columns at once, so a column it was the bottom
        // of is the pane above it's now.)
        self.finish_fold_beside(key);
        self.change_tree(|d| {
            d.tree.fold_even(key, now);
        });
        self.settle_rooms();
        self.invalidate();
    }

    /// The panes as saved: the first pane's tabs are the settings' `tabs` (loaded as ever), the others' `tabs2`,
    /// `tabs_more`; where they are, `pane_tree` (or before it, `split`).
    pub(super) fn restore_dual(&mut self) {
        if self.dual.is_some() {
            return;
        }
        let s = &self.settings;
        let lists: Vec<(Vec<String>, usize, Vec<crate::explorer::Layout>)> =
            std::iter::once((s.tabs2.clone(), s.tab_active2, s.tab_layouts2.clone())).chain(s.tabs_more.iter().cloned()).collect();
        let live = self.explorer.pane_key();
        let mut keys = vec![live];
        let spec = if s.pane_tree.is_empty() {
            match s.split {
                1 => format!("H{:.3}(*,*)", s.split_share),
                2 => format!("V{:.3}(*,*)", s.split_share),
                _ => return,
            }
        } else {
            s.pane_tree.clone()
        };
        let n = spec.bytes().filter(|c| *c == b'*').count();
        if n < 2 || n > MAX_PANES || lists.len() < n - 1 || lists[..n - 1].iter().any(|l| l.0.is_empty()) {
            return;
        }
        for _ in 1..n {
            keys.push(NEXT_KEY.fetch_add(1, Ordering::Relaxed));
        }
        let Some(tree) = Node::parse(&spec, &mut keys.clone().into_iter()) else { return };
        let mut parked = Vec::new();
        for (i, &key) in keys.iter().enumerate().skip(1) {
            let (tabs, active, layouts) = &lists[i - 1];
            let mut other = Box::new(Explorer::new_pane(key));
            other.tabs = tabs
                .iter()
                .enumerate()
                .map(|(j, k)| TabState { id: j as u64, place: crate::explorer::place_from_key(k), layout: layouts.get(j).copied().unwrap_or(self.settings.explorer_layout), ..TabState::default() })
                .collect();
            other.set_next_tab_id(other.tabs.len() as u64);
            let a = (*active).min(other.tabs.len() - 1);
            parked.push((Parked::new(other), a));
        }
        let one_column = self.view_only;
        let actives: Vec<usize> = parked.iter().map(|(_, a)| *a).collect();
        self.dual = Some(Dual {
            parked: parked.into_iter().map(|(p, _)| p).collect(),
            bands: Vec::new(),
            tree,
            live_col: if one_column { ONE_COLUMN } else { live },
            one_column,
            rects: Vec::new(),
            splitter: None,
            hover: None,
            drawn_lit: false,
        });
        // Each column's preview: the settings' own fields are the column of the pane that had the keys; the others'
        // are `pane_preview` lines by their bottom pane (`preview_closed2`/`panels2` before them).
        let focus = (self.settings.pane_focus as usize).min(n - 1);
        let d = self.dual.as_mut().unwrap();
        d.live_col = d.col_of(live);
        let focus_col = d.col_of(keys[focus]);
        let saved = |s: &crate::settings::Settings, col: u64| -> (bool, crate::settings::Panels) {
            if col == focus_col {
                return (s.preview_closed, crate::settings::Panels::of(s));
            }
            let idx = keys.iter().position(|k| *k == col).unwrap_or(0) as u8;
            s.pane_previews.iter().find(|p| p.0 == idx).map_or((s.preview_closed2, s.panels2), |p| (p.1, p.2))
        };
        let live_col = d.live_col;
        let cols = d.columns();
        let mine = saved(&self.settings, live_col);
        let others: Vec<(u64, bool, crate::settings::Panels)> = cols.iter().filter(|c| **c != live_col).map(|&c| {
            let (closed, p) = saved(&self.settings, c);
            (c, closed, p)
        }).collect();
        // The live column's into the settings' own fields.
        if live_col != focus_col {
            let s = &mut self.settings;
            s.preview_closed = mine.0;
            let mut p = mine.1;
            p.swap_with(s);
        }
        self.explorer.full = Ease::at([if self.settings.preview_closed { 1.0 } else { 0.0 }]).over(EDGE_SECS);
        for (c, closed, panels) in others {
            let mut b = super::previews::Band::new(self, c);
            b.set_saved(closed, panels);
            if let Some(d) = self.dual.as_mut() {
                d.bands.push(b);
            }
        }
        for (i, a) in actives.into_iter().enumerate() {
            self.with_parked(i, |app| app.unpark_tab(a));
        }
        self.focus_second = (focus != 0).then(|| keys[focus]);
        // Every pane's tabs in the shell's list of folder windows, now that they're all here.
        self.update_shell_window();
    }

    /// The settings' view of the panes, for `save_tabs`: each pane's (tabs, active, layouts) in reading order, the
    /// tree, which one has the keys, and each other column's preview (by its bottom pane's place in that order).
    pub(super) fn panes_for_save(&self) -> Option<crate::settings::PanesSaved> {
        let d = self.dual.as_ref()?;
        let order = d.order();
        if order.len() < 2 {
            return None;
        }
        let me = self.explorer.pane_key();
        let tabs = order
            .iter()
            .map(|&k| if k == me { self.explorer.tab_keys() } else { d.index_of(k).map(|i| d.parked[i].ex.tab_keys()).unwrap_or_default() })
            .collect();
        let mut tree = String::new();
        d.tree.spec(&mut tree);
        let focus = order.iter().position(|k| *k == me).unwrap_or(0) as u8;
        let previews = d.bands.iter().filter_map(|b| order.iter().position(|k| *k == b.col).map(|i| (i as u8, b.closed, b.panels))).collect();
        let (split, share) = match &d.tree {
            Node::Split(s) if order.len() == 2 => (if s.across { 1 } else { 2 }, s.share),
            _ => (0, self.settings.split_share),
        };
        Some(crate::settings::PanesSaved { tabs, tree, focus, previews, split, share })
    }

    // --- The splitters --------------------------------------------------------------------------------------

    pub(super) fn splitter_press(&mut self, idx: u8, x: f32, y: f32) {
        let Some(d) = self.dual.as_mut() else { return };
        let Some(s) = d.tree.nth_split(&mut (idx as usize)) else { return };
        s.settle = None;
        let at = if s.across { x } else { y };
        let share = s.share;
        d.splitter = Some((idx as usize, at, share));
    }

    pub(super) fn splitter_drag(&mut self, x: f32, y: f32) {
        let Some(d) = self.dual.as_mut() else { return };
        let Some((idx, p0, s0)) = d.splitter else { return };
        let Some(s) = d.tree.nth_split(&mut { idx }) else { return };
        let total = if s.across { r_w(&s.room) } else { r_h(&s.room) }.max(1.0);
        let p = if s.across { x } else { y };
        s.share = (s0 + (p - p0) / total).clamp(0.05, 0.95);
        self.invalidate();
    }

    pub(super) fn splitter_release(&mut self) {
        if self.dual.as_mut().and_then(|d| d.splitter.take()).is_some() {
            self.save_tabs();
            self.invalidate();
        }
    }

    pub(super) fn splitter_held(&self) -> bool {
        self.dual.as_ref().is_some_and(|d| d.splitter.is_some())
    }

    /// Double-click on a split's line: its parts back to halves.
    pub(super) fn splitter_reset(&mut self, idx: u8) {
        let Some(d) = self.dual.as_mut() else { return };
        let Some(s) = d.tree.nth_split(&mut (idx as usize)) else { return };
        s.ease_to(0.5, By::Time(crate::motion::Settle::over(0.0, 0.4)), Instant::now());
        self.save_tabs();
        self.invalidate();
    }

    /// The split's line runs down (its parts side by side): its cursor.
    pub(super) fn splitter_across(&mut self, idx: u8) -> bool {
        self.dual.as_mut().and_then(|d| d.tree.nth_split(&mut (idx as usize)).map(|s| s.across)).unwrap_or(true)
    }

    // --- A tab dragged --------------------------------------------------------------------------------------

    /// Each frame the panes draw: the other panes' strips are told where the dragged tab is (so their tabs can open
    /// a gap for it).
    pub(super) fn tab_drag_pointer(&self) -> Option<(f32, f32, f32)> {
        self.explorer.strip.drag.as_ref().filter(|d| d.active).map(|d| (d.x, d.y, d.grab)).or(self.tab_guest).filter(|p| !self.on_line_tile((p.0, p.1)))
    }

    /// Over a tile on a line that's showing: it may lie over the tabs of the pane across the line, which leave the dragged
    /// tab to it.
    fn on_line_tile(&self, m: (f32, f32)) -> bool {
        self.tab_drop.tiles_for.is_some_and(|k| self.line_tile_at(k, m))
    }

    fn line_tile_at(&self, pane: u64, m: (f32, f32)) -> bool {
        self.pane_rects()
            .into_iter()
            .find(|(k, _)| *k == pane)
            .is_some_and(|(k, r)| self.tiles_of(k, D2D_RECT_F { top: r.top + STRIP_H, ..r }).iter().any(|(t, r, _)| matches!(t, Tile::Between(_)) && contains(r, m.0, m.1)))
    }

    /// Each pane's rect as last drawn (one pane: the list side), its Inspector's with it: a tab dropped there splits or
    /// joins the whole of it (the highlight stopped above the Inspector).
    fn pane_rects(&self) -> Vec<(u64, D2D_RECT_F)> {
        let live = self.explorer.pane_key();
        let mut rects = match self.dual.as_ref() {
            Some(d) => d.rects.clone(),
            None => vec![(live, self.tab_drop.main)],
        };
        let mut bands: Vec<(u64, D2D_RECT_F)> = Vec::new();
        if self.preview_below() {
            bands.push((live, self.band()));
        }
        if let Some(d) = self.dual.as_ref() {
            for j in 0..d.bands.len() {
                if let (Some(i), Some(b)) = (d.band_pane(j), self.band_rect(j)) {
                    bands.push((d.parked[i].ex.pane_key(), b));
                }
            }
        }
        for (k, r) in &mut rects {
            for (_, b) in bands.iter().filter(|(p, b)| p == k && b.right > b.left && b.bottom > b.top) {
                *r = D2D_RECT_F { left: r.left.min(b.left), top: r.top.min(b.top), right: r.right.max(b.right), bottom: r.bottom.max(b.bottom) };
            }
        }
        rects
    }

    /// The drop tiles of the pane under the pointer, if any: (that pane and its body, its tiles).
    fn drop_tiles(&self, m: (f32, f32)) -> (Option<(u64, D2D_RECT_F)>, Vec<(Tile, D2D_RECT_F, Drop)>) {
        // The pane under the pointer, below its strip. Over a tile on one of its lines the pointer may be past the line: still
        // that pane.
        let kept = self.tab_drop.tiles_for.filter(|&k| self.line_tile_at(k, m));
        let under = self.pane_rects().into_iter().map(|(k, r)| (k, D2D_RECT_F { top: r.top + STRIP_H, ..r })).find(|(k, b)| kept.map_or(contains(b, m.0, m.1), |p| p == *k));
        let Some((pane, body)) = under else { return (None, Vec::new()) };
        (Some((pane, body)), self.tiles_of(pane, body))
    }

    /// The drop tiles of `pane`, its body `b`.
    fn tiles_of(&self, pane: u64, b: D2D_RECT_F) -> Vec<(Tile, D2D_RECT_F, Drop)> {
        let mut tiles = Vec::new();
        // (A tab from another window comes from none of these panes.)
        let guest = self.tab_guest.is_some();
        let live = pane == self.explorer.pane_key() && !guest;
        // More panes while there are fewer than four: any pane splits (four quadrants). From its
        // own pane a tab splits it if it isn't the only tab there, or if this is the only pane (a copy: with one
        // tab no targets showed, so a pane couldn't be split at all).
        // At four, a pane's only tab still goes anywhere: its pane folds away, so there are still four
        // (with four showing, only the centre tile came up).
        let lone = self.explorer.tabs.len() == 1 && !guest;
        let room = self.pane_count() < MAX_PANES || (lone && !live && self.dual_on());
        let sides = room && (!live || !lone || !self.dual_on());
        // Each side's tile as far in from that edge of the pane (its top: under the tabs; 2026-12-23, it sat under
        // the command bar), the centre's in the middle; smaller when the pane is too small for them to stay clear of
        // each other.
        // On its lines with other panes, a tile for a new pane there; that side's own tile sits further in.
        let mut lines: Vec<(Side, Drop)> = self.dual.as_ref().map_or(Vec::new(), |d| d.tree.lines_of(pane)).into_iter().map(|(side, before, after)| (side, Drop::Between { before, after })).collect();
        lines.retain(|&(_, at)| self.pane_count() < MAX_PANES || (lone && !self.copies(at)));
        let on = |side: Side| lines.iter().any(|l| l.0 == side);
        let inset = |side: Side| match side {
            Side::Left | Side::Right if on(side) => TILE / 2.0 + LINE_GAP,
            Side::Bottom if on(side) => TILE + LINE_GAP * 2.0,
            _ => EDGE_T,
        };
        // From the middle to each edge: half the centre's tile, a gap, the side's tile (and the line's, which shrinks too).
        let fits = |side: Side| {
            let half = if side.across() { r_w(&b) } else { r_h(&b) } / 2.0;
            let need = TILE / 2.0 + TILE_S + 12.0;
            if on(side) { half / (need + inset(side)) } else { (half - EDGE_T) / need }
        };
        let s = [Side::Left, Side::Right, Side::Top, Side::Bottom].into_iter().map(fits).fold(1.0, f32::min).max(0.45);
        let (t, ts) = (TILE * s, TILE_S * s);
        let edge = |side: Side| inset(side) * if on(side) { s } else { s.max(0.6) };
        let (cx, cy) = ((b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0);
        for &(side, at) in &lines {
            // Beside a pane it lies across the line; under one, just above it, clear of the tabs below.
            let r = match side {
                Side::Left => rect(b.left - 0.5 - t / 2.0, cy - t / 2.0, t, t),
                Side::Right => rect(b.right + 0.5 - t / 2.0, cy - t / 2.0, t, t),
                Side::Bottom => rect(cx - t / 2.0, b.bottom - LINE_GAP * s - t, t, t),
                Side::Top => continue,
            };
            tiles.push((Tile::Between(side), r, at));
        }
        if sides {
            tiles.push((Tile::Side(Side::Top), rect(cx - t / 2.0, b.top + edge(Side::Top), t, ts), Drop::Split { pane, side: Side::Top }));
            tiles.push((Tile::Side(Side::Bottom), rect(cx - t / 2.0, b.bottom - edge(Side::Bottom) - ts, t, ts), Drop::Split { pane, side: Side::Bottom }));
            tiles.push((Tile::Side(Side::Left), rect(b.left + edge(Side::Left), cy - t / 2.0, ts, t), Drop::Split { pane, side: Side::Left }));
            tiles.push((Tile::Side(Side::Right), rect(b.right - edge(Side::Right) - ts, cy - t / 2.0, ts, t), Drop::Split { pane, side: Side::Right }));
        }
        if !live {
            // Another pane: into it.
            tiles.push((Tile::Centre, rect(cx - t / 2.0, cy - t / 2.0, t, t), Drop::Join { pane }));
        }
        tiles
    }

    /// The dragged tab's targets, the tinted place, and the tab itself under the pointer (over everything in the
    /// card). Works out `tab_drop.target`, where a release puts it.
    pub(super) fn draw_tab_drop(&mut self, g: &Gfx) -> bool {
        let now = Instant::now();
        let own = self.explorer.strip.drag.as_ref().filter(|d| d.active).map(|d| ((d.x, d.y), d.in_band, d.insert, Some(d.idx)));
        if own.is_none() {
            self.tab_out_forget();
            self.hide_ghost();
        }
        // Its own tab, or one another window's drag holds over this one (its card is that window's).
        let Some((m, in_own, own_slot, idx)) = own.or(self.tab_guest.map(|t| ((t.0, t.1), false, 0, None))) else {
            let ui = &mut self.tab_drop;
            if ui.target.is_some() || ui.tint.is_some() || ui.lift.is_some() {
                let was = std::mem::take(ui);
                *ui = TabDropUi { main: was.main, side: was.side, settled: was.settled, pictures: was.pictures, taken: was.taken, opening: was.opening, clock: was.clock, landed: was.landed, fading: was.fading, pop: was.pop, pop_seen: was.pop_seen, under: was.under, ..TabDropUi::default() };
            }
            return self.draw_landing(g);
        };
        let live = self.explorer.pane_key();
        let other_slot = self.dual.as_ref().and_then(|d| d.parked.iter().filter(|p| d.has(p.ex.pane_key())).find_map(|p| p.ex.strip.incoming_slot.map(|s| (p.ex.pane_key(), s))));
        let other_slot = other_slot.or(self.explorer.strip.incoming_slot.filter(|_| idx.is_none()).map(|s| (live, s)));
        let (under, tiles) = if in_own || other_slot.is_some() { (None, Vec::new()) } else { self.drop_tiles(m) };
        let over_tile = tiles.iter().find(|(_, r, _)| contains(r, m.0, m.1)).map(|&(k, _, d)| (k, d));
        // From another window it goes into the pane wherever it's let go.
        let over_tile = over_tile.or(under.filter(|_| idx.is_none()).map(|(pane, _)| (Tile::Centre, Drop::Join { pane })));
        let target = if in_own {
            Some(Drop::Strip { pane: live, slot: own_slot })
        } else if let Some((pane, slot)) = other_slot {
            Some(Drop::Strip { pane, slot })
        } else {
            over_tile.map(|(_, d)| d)
        };
        self.tab_drop.target = target;
        if idx.is_none() {
            super::tabmove::guest_splits(matches!(target, Some(Drop::Split { .. } | Drop::Between { .. })));
        }
        let mut moving = true;

        // The place it would take, tinted (24 % accent); over a pane with targets but none of them, that
        // pane faintly, so it's clear whose targets they are.
        let rects = self.pane_rects();
        let pane_rect = |k: u64| rects.iter().find(|(p, _)| *p == k).map(|(_, r)| *r);
        let half = |r: D2D_RECT_F, side: Side| {
            let (w, h) = (r_w(&r), r_h(&r));
            match side {
                Side::Left => D2D_RECT_F { right: r.left + w / 2.0, ..r },
                Side::Right => D2D_RECT_F { left: r.left + w / 2.0, ..r },
                Side::Top => D2D_RECT_F { bottom: r.top + h / 2.0, ..r },
                Side::Bottom => D2D_RECT_F { top: r.top + h / 2.0, ..r },
            }
        };
        let tint = match target {
            Some(Drop::Split { pane, side }) => pane_rect(pane).map(|r| (half(r, side), 1.0)),
            Some(at @ Drop::Between { before, after }) => {
                let leaving = (idx.is_some() && self.explorer.tabs.len() == 1 && !self.copies(at)).then_some(live);
                self.dual.as_ref().and_then(|d| d.tree.between(before, after)).map(|b| (b.place(leaving), 1.0))
            }
            Some(Drop::Join { pane }) => pane_rect(pane).map(|r| (r, 1.0)),
            Some(Drop::Strip { .. }) => None,
            None => under.filter(|_| !tiles.is_empty()).and_then(|(k, b)| pane_rect(k).or(Some(D2D_RECT_F { top: b.top - STRIP_H, ..b }))).map(|r| (r, 0.35)),
        };
        let ui = &mut self.tab_drop;
        ui.shade.set([tint.map_or(0.0, |(_, s)| s)], now);
        let shade = ui.shade.value(now)[0];
        if let Some((r, _)) = tint {
            // It pops in from a little smaller, and glides from one target's place to the next.
            if ui.tint.is_none() || shade < 0.05 {
                let (dw, dh) = (r_w(&r) * 0.04, r_h(&r) * 0.04);
                ui.tint = Some(Ease::at([r.left + dw, r.top + dh, r.right - dw, r.bottom - dh]).over(crate::motion::EASE));
            }
            if let Some(e) = ui.tint.as_mut() {
                e.set([r.left, r.top, r.right, r.bottom], now);
            }
        }
        if let Some(e) = ui.tint.as_ref() {
            draw_tint(g, e.value(now), shade);
            if shade <= 0.0 && tint.is_none() {
                ui.tint = None;
            }
        }

        // The targets pop in (fading up from a little smaller) as the pointer comes into their pane.
        let for_pane = under.map(|(k, _)| k);
        if for_pane != ui.tiles_for {
            ui.tiles_for = for_pane;
            ui.tiles_in = Ease::at([0.0]).over(crate::motion::EASE);
            ui.tiles_in.set([1.0], now);
        }
        let appear = ui.tiles_in.value(now)[0];
        for &(kind, r, _) in &tiles {
            let hot_on = over_tile.is_some_and(|(k, _)| k == kind);
            let h = ui.hot.entry(kind).or_insert_with(|| Ease::at([0.0]).over(crate::motion::EASE));
            h.set([hot_on as u8 as f32], now);
            let hot = h.value(now)[0];
            g.push_fade(appear, (0.85 + 0.15 * appear) * (1.0 + 0.06 * hot), (r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
            drop_tile(g, r, kind, hot);
            g.pop_fade();
        }

        // The tab itself just below and right of the pointer, fading and growing in, unless it's
        // sliding along its own strip.
        let Some(idx) = idx.filter(|_| !in_own) else {
            ui.lift = None;
            ui.card = None;
            ui.card_size = None;
            self.hide_ghost();
            return moving | (appear < 1.0);
        };
        // Lifted off its strip: from its place there to the pointer (it faded in there).
        let under = card_at(m);
        let (from, k) = ui.lift.get_or_insert_with(|| {
            let mut k = Spring::at(0.0, 28.0);
            k.set(1.0, now);
            (self.explorer.strip.drag_rect.unwrap_or(under), k)
        });
        k.step(now);
        let fr = between(*from, under, k.value(now));
        ui.card = Some(fr);
        let spec = self.tab_spec(idx);
        // Past the window's edge it says what letting go does, as a card of files does.
        let says = self.outside(m.0, m.1).then(|| self.tab_out_says());
        let want = says.map_or([r_w(&fr), r_h(&fr)], |a| {
            let text = g.measure(&wide(a), &g.fonts.body).max(g.measure(&wide(&spec.title), &g.fonts.body));
            [(text + 46.0).clamp(148.0, 340.0).ceil(), 46.0]
        });
        let size = self.tab_drop.card_size.get_or_insert_with(|| Ease::at(want));
        size.set(want, now);
        let v = size.value(now);
        let card = rect(fr.left, fr.top, v[0], v[1]);
        let (w, h) = self.size_dip();
        // In a window of its own once any of it is past this one's edge.
        let past = card.left < 0.0 || card.top < 0.0 || card.right > w || card.bottom > h;
        if !past || !self.draw_ghost(g, card, |r| draw_card(g, r, &spec, says, 1.0)) {
            draw_card(g, card, &spec, says, 1.0);
        }
        if !past {
            self.hide_ghost();
        }
        moving |= appear < 1.0;
        moving
    }

    /// Tab `id` of the pane with the keys was let go of: its card fades out where it was (`card`) as the tab comes up in
    /// its place (the card flew there, and shouldn't).
    pub(super) fn land_tab(&mut self, card: Option<D2D_RECT_F>, spec: TabSpec, id: u64) {
        let Some(card) = card.filter(|_| crate::motion::enabled()) else { return };
        let mut k = Ease::at([0.0]).over(LAND_SECS);
        k.set([1.0], Instant::now());
        self.tab_drop.landed = Some(Landed { card, spec, pane: self.explorer.pane_key(), id, k });
        self.invalidate();
    }

    /// Before the strips draw: how much of a tab just let go of shows in its place.
    fn aim_landing(&mut self) {
        let now = Instant::now();
        self.tab_drop.landed.take_if(|l| !l.k.moving(now));
        let aim = self.tab_drop.landed.as_ref().map(|l| (l.pane, (l.id, LIFTED + (1.0 - LIFTED) * l.k.value(now)[0])));
        let live = self.explorer.pane_key();
        let aim = if self.tab_drop.taken { self.explorer.tabs.first().map(|t| (live, (t.id, 0.0))) } else { aim };
        self.explorer.strip.landing = aim.filter(|a| a.0 == live).map(|a| a.1);
        for p in self.dual.iter_mut().flat_map(|d| d.parked.iter_mut()) {
            p.ex.strip.landing = aim.filter(|a| a.0 == p.ex.pane_key()).map(|a| a.1);
        }
    }

    /// The card of a tab let go of and the tint of the place it took, fading out. True while either does.
    fn draw_landing(&mut self, g: &Gfx) -> bool {
        let now = Instant::now();
        let mut moving = false;
        if let Some((at, shade)) = self.tab_drop.fading.as_mut() {
            shade.step(now);
            draw_tint(g, at.value(now), shade.value(now));
            moving = shade.moving(now);
            if !moving {
                self.tab_drop.fading = None;
            }
        }
        if let Some(l) = self.tab_drop.landed.as_ref() {
            // Dropped on a pane, it goes down onto it.
            let k = l.k.value(now)[0];
            let onto = self.tab_drop.pop.is_some_and(|p| p.0 == l.pane && now.saturating_duration_since(p.1).as_secs_f32() < POP_SECS);
            g.push_fade(1.0, if onto { 1.0 - 0.18 * k } else { 1.0 }, (l.card.left + l.card.right) / 2.0, (l.card.top + l.card.bottom) / 2.0);
            draw_card(g, l.card, &l.spec, None, 1.0 - k);
            g.pop_fade();
            moving = true;
        }
        moving
    }

    /// Esc during a tab drag: the tab goes back to its place and the drop targets go.
    /// False when none was being dragged.
    pub(super) fn cancel_tab_drag(&mut self) -> bool {
        let (card, in_own) = (self.tab_drop.card.take(), self.explorer.strip.drag.as_ref().is_some_and(|d| d.in_band));
        let explorer = self.strip_release();
        if explorer.is_none() {
            return false;
        }
        if let Some((from, _)) = explorer {
            self.tab_out_forget();
            self.hide_ghost();
            self.tab_drop.target = None;
            self.fade_tint();
            if !in_own {
                let spec = self.tab_spec(from);
                let id = spec.id;
                self.land_tab(card, spec, id);
            }
        }
        // Letting the button go after it is no click.
        self.pressed = None;
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        self.invalidate();
        true
    }

    /// The tab isn't going there: the tint of the place it was over fades out.
    pub(super) fn fade_tint(&mut self) {
        let now = Instant::now();
        if let Some(at) = self.tab_drop.tint.take() {
            let mut shade = Spring::at(self.tab_drop.shade.value(now)[0], PANE_SPRING);
            shade.set(0.0, now);
            self.tab_drop.fading = Some((at, shade));
        }
    }

    /// Let go of a dragged tab somewhere other than its own strip.
    pub(super) fn drop_tab(&mut self, from: usize, drop: Drop, card: Option<D2D_RECT_F>) {
        let spec = self.tab_spec(from);
        let was = self.explorer.pane_key();
        let to_strip = matches!(drop, Drop::Strip { .. });
        let copied = self.copies(drop);
        let panes = self.pane_count();
        match drop {
            Drop::Split { .. } | Drop::Between { .. } => self.split_to(from, drop),
            Drop::Join { pane } => self.move_to_pane(pane, from, None),
            Drop::Strip { pane, slot } => self.move_to_pane(pane, from, Some(slot)),
        }
        // Wherever it went, that pane has the keys now, and the tab is in front there (a copy split off into a pane too,
        // but for a pane that couldn't be made).
        if !copied || self.pane_count() > panes {
            let id = self.explorer.tabs.get(self.explorer.active_tab).map_or(0, |t| t.id);
            self.land_tab(card, spec, id);
        }
        self.settle_drop(!to_strip || self.explorer.pane_key() != was);
    }

    /// A tab has just been dropped on the pane with the keys, or its tabs: the pane settles under it (`pop`).
    pub(super) fn settle_drop(&mut self, pop: bool) {
        if pop && crate::motion::enabled() {
            self.tab_drop.pop = Some((self.explorer.pane_key(), Instant::now()));
            self.tab_drop.pop_seen = None;
        }
        // The place's tint goes with it, to where the pane ends up.
        if let Some(mut at) = self.tab_drop.tint.take() {
            let now = Instant::now();
            if let Some(r) = self.settled_room(self.explorer.pane_key()) {
                at = Ease::at(at.value(now)).over(0.28);
                at.set([r.left, r.top, r.right, r.bottom], now);
            }
            let mut shade = Spring::at(1.0, PANE_SPRING);
            shade.set(0.0, now);
            self.tab_drop.fading = Some((at, shade));
        }
        self.invalidate();
    }
}

/// The floating tab under the pointer at `m`: just below and right of it.
pub(super) fn card_at(m: (f32, f32)) -> D2D_RECT_F {
    rect((m.0 + 4.0).round(), (m.1 + 9.0).round(), 148.0, 28.0)
}

fn between(a: D2D_RECT_F, b: D2D_RECT_F, k: f32) -> D2D_RECT_F {
    let mix = |a: f32, b: f32| a + (b - a) * k;
    D2D_RECT_F { left: mix(a.left, b.left), top: mix(a.top, b.top), right: mix(a.right, b.right), bottom: mix(a.bottom, b.bottom) }
}

/// A tab off its strip, in `r`; under its name, what letting go does (`says`).
fn draw_card(g: &Gfx, r: D2D_RECT_F, spec: &TabSpec, says: Option<&str>, opacity: f32) {
    if opacity <= 0.0 {
        return;
    }
    g.push_fade(opacity, 1.0, 0.0, 0.0);
    ui::drag_card(g, r);
    g.push_clip(r);
    let raised = theme::raised();
    tab_face(g, spec, D2D_RECT_F { bottom: r.top + 28.0, ..r }, false, raised.text);
    if let Some(a) = says {
        g.text(&wide(a), &g.fonts.body, rect(r.left + 34.0, r.top + 24.0, r_w(&r) - 44.0, 15.0), rgb(raised.signal), Align::Left);
    }
    g.pop_clip();
    g.pop_fade();
}

/// The place a dropped tab would take, tinted.
fn draw_tint(g: &Gfx, v: [f32; 4], shade: f32) {
    let t = theme::t();
    let r = D2D_RECT_F { left: v[0] + 4.0, top: v[1] + 4.0, right: v[2] - 4.0, bottom: v[3] - 4.0 };
    g.fill_round(r, 8.0, gfx::rgba(t.accent, 0.16 * shade));
    g.outline_round(r, 8.0, gfx::rgba(t.accent, 0.9 * shade), 1.5);
}

/// A drop tile: a raised card holding a small picture of the pane after the drop: the part the tab would take in the
/// accent, with a chevron pointing its way (the centre's: the whole pane, a tab on its strip; a line's: a plus, between two
/// others), the parts that stay faint outlines. On it, the card's edge takes the accent and the part fills in.
fn drop_tile(g: &Gfx, r: D2D_RECT_F, kind: Tile, hot: f32) {
    let t = theme::raised();
    let a = theme::t();
    let s = (r_w(&r).min(r_h(&r)) / TILE_S).min(1.0);
    let radius = 10.0 * s.max(0.7);
    // Brighter than the popup grey, with a clear edge, so the tiles stand off the list behind them
    // (they were too faint).
    ui::shadow(g, r, radius);
    ui::shadow(g, r, radius);
    g.fill_round(r, radius, theme::mix(t.popup, t.ink, if t.dark { 0.10 } else { 0.0 }));
    g.fill_round(r, radius, gfx::rgba(a.accent, 0.16 * hot));
    g.outline_round(r, radius, theme::mix(theme::mix_u32(t.divider, t.ink, 0.35), a.accent, hot), 1.5 + 0.5 * hot);
    let p = 8.0 * s;
    let inner = D2D_RECT_F { left: r.left + p, top: r.top + p, right: r.right - p, bottom: r.bottom - p };
    let gap = 4.0 * s;
    let (mine, others) = match kind {
        Tile::Centre => (inner, [None, None]),
        Tile::Between(side) => {
            let across = side.across();
            let each = ((if across { r_w(&inner) } else { r_h(&inner) }) - gap * 2.0) / 3.0;
            let nth = |i: f32| if across { rect(inner.left + i * (each + gap), inner.top, each, r_h(&inner)) } else { rect(inner.left, inner.top + i * (each + gap), r_w(&inner), each) };
            (nth(1.0), [Some(nth(0.0)), Some(nth(2.0))])
        }
        Tile::Side(side) if side.across() => {
            let w = (r_w(&inner) - gap) / 2.0;
            let (x, y) = (D2D_RECT_F { right: inner.left + w, ..inner }, D2D_RECT_F { left: inner.left + w + gap, ..inner });
            if side == Side::Left { (x, [Some(y), None]) } else { (y, [Some(x), None]) }
        }
        Tile::Side(side) => {
            let h = (r_h(&inner) - gap) / 2.0;
            let (x, y) = (D2D_RECT_F { bottom: inner.top + h, ..inner }, D2D_RECT_F { top: inner.top + h + gap, ..inner });
            if side == Side::Top { (x, [Some(y), None]) } else { (y, [Some(x), None]) }
        }
    };
    let small = 4.0 * s.max(0.7);
    for o in others.into_iter().flatten() {
        g.fill_round(o, small, gfx::rgba(t.ink, 0.12));
        g.outline_round(o, small, gfx::rgba(t.ink, 0.45), 1.0);
    }
    g.fill_round(mine, small, gfx::rgba(a.accent, 0.8 + 0.2 * hot));
    g.outline_round(mine, small, rgb(a.accent), 1.0);
    let glyph = match kind {
        Tile::Centre => 0xE8A0, // a tab
        Tile::Between(_) => 0xE710,
        Tile::Side(Side::Left) => 0xE76B,
        Tile::Side(Side::Right) => 0xE76C,
        Tile::Side(Side::Top) => 0xE70E,
        Tile::Side(Side::Bottom) => 0xE70D,
    };
    g.text(&[glyph], &g.fonts.small_icons, mine, rgb(a.on_accent), Align::Center);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(n: &Node) -> Vec<u64> {
        let mut v = Vec::new();
        n.live_leaves(&mut v);
        v
    }

    /// Two panes beside each other closed in quick succession both go, whichever is first.
    #[test]
    fn a_pane_folding_away_stays_gone_when_its_neighbour_closes() {
        for (first, second) in [(2, 3), (3, 2)] {
            let mut tree = Node::Leaf(1);
            assert!(tree.split_leaf(1, 2, Side::Bottom));
            assert!(tree.split_leaf(2, 3, Side::Right));
            let now = Instant::now();
            assert!(tree.fold_leaf(first, now));
            assert_eq!(live(&tree), [1, second]);
            assert_eq!(tree.folding_beside(second), Some(first));
            assert_eq!(tree.folding_beside(first), None);
            assert_eq!(tree.folding_beside(1), None);
            // As `finish_fold_beside`, then `fold_pane`.
            assert!(tree.remove_leaf(first));
            assert!(tree.fold_leaf(second, now));
            assert_eq!(live(&tree), [1]);
        }
    }

    fn shares(n: &Node, out: &mut Vec<f32>) {
        if let Node::Split(s) = n {
            out.push(s.share);
            shares(&s.a, out);
            shares(&s.b, out);
        }
    }

    fn widths(tree: &mut Node, w: f32) -> Vec<(u64, f32)> {
        let mut lays = Vec::new();
        lay_out(tree, rect(0.0, 0.0, w, 1000.0), &|_| f32::INFINITY, None, &mut 0, &mut lays, &mut Vec::new(), &mut Vec::new());
        lays.iter().map(|l| (l.key, r_w(&l.shown))).collect()
    }

    fn put_between(tree: &mut Node, before: u64, after: u64, new: u64) {
        let now = Instant::now();
        assert!(tree.split_between(before, after, new, now));
        let across = tree.parent(new).unwrap().0.across;
        tree.row_mut(new, across).unwrap().even(across, now);
    }

    /// Panes put on the lines of a row, whichever line, are all as wide as the others.
    #[test]
    fn panes_put_between_others_share_the_row() {
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        put_between(&mut tree, 1, 2, 3);
        assert_eq!(live(&tree), [1, 3, 2]);
        assert_eq!(widths(&mut tree, 1202.0), [(1, 400.0), (3, 400.0), (2, 400.0)]);
        put_between(&mut tree, 1, 3, 4);
        put_between(&mut tree, 3, 2, 5);
        assert_eq!(live(&tree), [1, 4, 3, 5, 2]);
        assert!(widths(&mut tree, 2004.0).iter().all(|w| (w.1 - 400.0).abs() <= 1.0));
    }

    /// Beside panes one over the other, the row counts them as one, and their own split keeps its share.
    #[test]
    fn a_stack_is_one_part_of_the_row() {
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        tree.split_leaf(2, 3, Side::Bottom);
        tree.nth_split(&mut 1).unwrap().share = 0.3;
        // From the lower pane of the stack: the same line.
        assert_eq!(tree.lines_of(3), [(Side::Left, 1, 3)]);
        assert_eq!(tree.lines_of(2), [(Side::Left, 1, 2), (Side::Bottom, 2, 3)]);
        assert_eq!(tree.lines_of(1), [(Side::Right, 1, 2)]);
        let b = tree.between(1, 3).unwrap();
        assert!(b.across && b.beside(1) && !b.beside(3) && !b.beside(2));
        assert_eq!((b.before, b.after), (vec![Some(1)], vec![None]));
        put_between(&mut tree, 1, 3, 4);
        assert_eq!(live(&tree), [1, 4, 2, 3]);
        let mut v = Vec::new();
        shares(&tree, &mut v);
        assert_eq!(v, [1.0 / 3.0, 0.5, 0.3]);
        // And on the line inside the stack.
        put_between(&mut tree, 2, 3, 5);
        assert_eq!(live(&tree), [1, 4, 2, 5, 3]);
        assert_eq!(tree.between(1, 4).unwrap().after, [Some(4), None]);
        assert!(tree.between(4, 1).is_none());
    }

    /// The place shown for a drop is the one the pane gets, also when a pane of the row goes as it comes.
    #[test]
    fn the_place_on_a_line_is_where_the_pane_ends_up() {
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        put_between(&mut tree, 1, 2, 3);
        let room = rect(0.0, 0.0, 1202.0, 1000.0);
        lay_out(&mut tree, room, &|_| f32::INFINITY, Some(Instant::now()), &mut 0, &mut Vec::new(), &mut Vec::new(), &mut Vec::new());
        let b = tree.between(1, 3).unwrap();
        let at = b.place(Some(2));
        assert_eq!((at.left, at.right), (401.0, 801.0));
        assert_eq!(b.place(None).left.round(), 301.0);
    }

    /// One pane of an even row closed, the others are even again; a row sized by hand is left alone.
    #[test]
    fn an_even_row_is_told_from_one_sized_by_hand() {
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        put_between(&mut tree, 1, 2, 3);
        assert!(tree.row_mut(3, true).unwrap().is_even(true));
        tree.fold_even(3, Instant::now());
        assert!(tree.remove_leaf(3));
        assert_eq!(widths(&mut tree, 1201.0), [(1, 600.0), (2, 600.0)]);
        tree.nth_split(&mut 0).unwrap().share = 0.6;
        assert!(!tree.row_mut(1, true).unwrap().is_even(true));
    }

    /// Each pane's edges as they show at `now` (one folding away too), left to right.
    fn edges(tree: &mut Node, w: f32, now: Instant) -> Vec<(u64, f32, f32)> {
        let (mut lays, mut folds) = (Vec::new(), Vec::new());
        lay_out(tree, rect(0.0, 0.0, w, 1000.0), &|_| f32::INFINITY, Some(now), &mut 0, &mut lays, &mut Vec::new(), &mut folds);
        let mut v: Vec<_> = lays.iter().map(|l| (l.key, l.shown.left, l.shown.right)).chain(folds.iter().map(|f| (f.key, f.shown.left, f.shown.right))).collect();
        v.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)));
        v
    }

    /// A pane put between two opens out from the line, as far to the left as to the right all the way, and closes back to
    /// the same place.
    #[test]
    fn a_pane_between_two_opens_and_closes_about_its_line() {
        let ms = std::time::Duration::from_millis;
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        let rest = Instant::now() + ms(5000);
        assert_eq!(edges(&mut tree, 1201.0, rest), [(1, 0.0, 600.0), (2, 601.0, 1201.0)]);
        let mut widest = 0.0;
        for closing in [false, true] {
            let t0 = rest + ms(if closing { 10000 } else { 0 });
            if closing {
                edges(&mut tree, 1201.0, t0);
                tree.fold_even(3, t0);
            } else {
                assert!(tree.split_between(1, 2, 3, t0));
                tree.row_mut(3, true).unwrap().even(true, t0);
            }
            let mut was: Option<(f32, f32)> = None;
            for t in (0..700).step_by(5) {
                let v = edges(&mut tree, 1201.0, t0 + ms(t));
                let (_, left, right) = *v.iter().find(|e| e.0 == 3).unwrap();
                assert!((600.5 - left - (right - 600.5)).abs() <= 2.5, "closing {closing}, {t} ms: {left} to {right}");
                // Never a pixel back the way it came.
                if let Some((l, r)) = was {
                    assert!(if closing { left >= l && right <= r } else { left <= l && right >= r }, "closing {closing}, {t} ms: {l} to {r}, then {left} to {right}");
                }
                was = Some((left, right));
                widest = f32::max(widest, right - left);
            }
        }
        assert!((widest - 400.0).abs() <= 1.0);
    }

    /// In a longer row every edge sets off at once, straight for its place.
    #[test]
    fn a_rows_edges_move_together() {
        let ms = std::time::Duration::from_millis;
        let mut tree = Node::Leaf(1);
        tree.split_leaf(1, 2, Side::Right);
        put_between(&mut tree, 1, 2, 3);
        let t0 = Instant::now() + ms(5000);
        // (At rest: 1, 3, 2.)
        let from = edges(&mut tree, 1203.0, t0);
        assert!(tree.split_between(3, 2, 4, t0));
        tree.row_mut(4, true).unwrap().even(true, t0);
        let to = edges(&mut tree, 1203.0, t0 + ms(3000));
        let line = from[1].2;
        let at = |v: &[(u64, f32, f32)], k: u64| v.iter().find(|e| e.0 == k).map(|e| (e.1, e.2));
        for t in (0..700).step_by(20) {
            let mut k = Spring::at(0.0, PANE_SPRING);
            k.set(1.0, t0);
            let k = k.value(t0 + ms(t));
            for (key, l, r) in edges(&mut tree, 1203.0, t0 + ms(t)) {
                let (l0, r0) = at(&from, key).unwrap_or((line + 1.0, line));
                let (l1, r1) = at(&to, key).unwrap();
                assert!((l - (l0 + (l1 - l0) * k)).abs() <= 2.5 && (r - (r0 + (r1 - r0) * k)).abs() <= 2.5, "pane {key} at {t} ms: {l} to {r}");
            }
        }
    }

    /// A drop counts from its first frame, and a slow frame takes no more of it than a 30th of a second.
    #[test]
    fn a_slow_frame_takes_little_of_a_drop() {
        let ms = std::time::Duration::from_millis;
        let t0 = Instant::now();
        let first = t0 + ms(400);
        assert_eq!(paced(t0, None, first), first);
        assert_eq!(paced(first, Some(first), first + ms(10)), first);
        assert_eq!(paced(first, Some(first), first + ms(233)), first + ms(200));
    }
}
