//! Dual pane (2026-11-16): the explorer's list side can hold two panes, side by side or one over the other, each a
//! whole explorer of its own (its tabs, path, list in any layout). As VEIL Transient's docking, a tab is
//! dragged to put it there: along its strip it slides as before; over the other pane's strip the tabs there open a
//! gap with an outlined ghost that glides to where it will land; over a pane, drop tiles pop in (left, right, top,
//! bottom to split; the centre to join the other pane), the place it would take is tinted, the tint gliding from one
//! target to the next, and the tab floats under the pointer.
//!
//! The pane with the keys *is* `App::explorer` (every explorer function works on it unchanged); the other one's
//! state waits in `Dual::other` (its preview in `Dual::preview`) and is swapped in field by field (`App::swap_whole`) to draw it, to give it the
//! keys (a press in it, Tab), or to hand it what arrives for it in the background (`with_other`: its listing, its
//! search, its folder changing, recognised by `Explorer::pane_key`, the top bits of its serials). It draws with
//! fades of its own; its hits fold into one `Hit::OtherPane` (its hover is `Dual::other_hover`, looked up in its own
//! hits as last drawn: 2026-11-16, it had none).
//!
//! A new pane slides in from its side while the other narrows (`Dual::open`); a pane whose last tab leaves folds
//! away the same way. The splitter between them resizes them (double-click: halves). Saved with the tabs
//! (`tab2=` lines, `split`, `split_share`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use super::explorer::{EDGE_SECS, Explorer, TabState};
use super::tabstrip::{STRIP_H, TabIcon};
use super::*;
use std::time::Instant;
use crate::motion::Ease;

/// The narrowest a pane is let go (across), and the lowest (stacked), while the room allows.
const PANE_MIN_W: f32 = 260.0;
const PANE_MIN_H: f32 = 170.0;
/// VEIL Transient's drop tiles: the long side, the short side, and the gap between the centre's neighbours.
const TILE: f32 = 76.0;
const TILE_S: f32 = 58.0;
const GAP_T: f32 = 10.0;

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
    /// Into a strip (the first pane's or the second's) at this slot.
    Strip { first: bool, slot: usize },
    /// A new pane on this side of the one there is.
    Split(Side),
    /// Onto the other pane (its strip's end).
    Join { first: bool },
}

/// What a drop tile is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tile {
    Side(Side),
    Centre,
}

pub(super) struct Dual {
    /// The pane without the keys.
    pub other: Box<Explorer>,
    /// Its hover and switch fades (kept apart: the same hits are drawn in both panes).
    fades: ui::Fades<Hit>,
    /// The pane with the keys is the first (left, or top).
    pub live_first: bool,
    /// Side by side; else one over the other.
    pub across: bool,
    /// The first pane's share of the room.
    pub share: f32,
    /// The share easing back to half (the splitter double-clicked): from the share as it showed.
    share_settle: Option<crate::motion::Settle>,
    /// 0..1: the split opening (a pane sliding in) or, closing, folding away.
    open: Ease<1>,
    /// Which pane slides: the first.
    grow_first: bool,
    /// The other pane lost its last tab: it folds away, then goes.
    closing: bool,
    /// The splitter held: the pointer's position along the split then, and the share then.
    splitter: Option<(f32, f32)>,
    /// Last drawn: each pane's rect (first, second) and the room they share.
    pub rects: [D2D_RECT_F; 2],
    room: D2D_RECT_F,
    /// The other pane's own hits, last drawn (folded into `Hit::OtherPane` for presses): the title bar's row asks
    /// them whether a press there is on its strip's empty space, which drags the window at once.
    other_hits: Vec<(Hit, D2D_RECT_F)>,
    /// The other pane's preview's own hits (its toolbar, bars, info card...), last drawn: they light on hover and
    /// take the hand cursor as the front preview's do, though a press still focuses that pane first.
    pub other_band_hits: Vec<(Hit, D2D_RECT_F)>,
    /// What the pointer is over in the other pane (lit while it draws).
    pub other_hover: Option<Hit>,
    /// The other pane's preview (app/previews.rs): each of two panes side by side has its own.
    pub preview: Box<super::previews::Preview>,
    /// The other pane's preview is closed (`Settings::preview_closed` is the pane with the keys').
    pub other_closed: bool,
    /// The other pane's preview's height, info card and strip (`Settings`' own fields are the pane with the keys'),
    /// and how far its card and strip are slid in.
    pub other_panels: crate::settings::Panels,
    pub other_slides: (ui::Slide, ui::Slide),
}

/// A dragged tab's targets, tint and floating card, kept between frames.
pub(super) struct TabDropUi {
    pub target: Option<Drop>,
    /// The room the panes share, last drawn (for the targets of one pane alone).
    main: D2D_RECT_F,
    /// The pane the tiles are for (first?) and their popping in.
    tiles_for: Option<bool>,
    tiles_in: Ease<1>,
    hot: HashMap<Tile, Ease<1>>,
    /// The tinted place: its rect gliding, its strength.
    tint: Option<Ease<4>>,
    shade: Ease<1>,
    /// When the floating card appeared (it fades and grows in).
    card_since: Option<Instant>,
}

impl Default for TabDropUi {
    fn default() -> Self {
        TabDropUi {
            target: None,
            main: D2D_RECT_F::default(),
            tiles_for: None,
            tiles_in: Ease::at([0.0]),
            hot: HashMap::new(),
            tint: None,
            shade: Ease::at([0.0]),
            card_since: None,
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
    /// The other pane lost its last tab and is folding away.
    pub fn closing_now(&self) -> bool {
        self.closing
    }

    /// The other pane's hover and switch fades.
    pub fn fades_mut(&mut self) -> &mut ui::Fades<Hit> {
        &mut self.fades
    }
}

impl App {
    /// The pane being drawn (the one with the keys, or the other while `drawing_other`) shows its preview's band:
    /// each pane its own side by side; stacked, only the pane with the keys'.
    pub(super) fn band_under_drawing_pane(&self) -> bool {
        !self.drawing_other || self.dual.as_ref().is_some_and(|d| d.across)
    }

    // --- Panes: focus, the other one's work -----------------------------------------------------------------

    /// Two panes showing (not one folding away).
    pub(super) fn dual_on(&self) -> bool {
        self.dual.as_ref().is_some_and(|d| !d.closing)
    }

    /// The other pane gets the keys (a press in it, Tab).
    pub(super) fn focus_other(&mut self) {
        if self.dual.as_ref().is_none_or(|d| d.closing) {
            return;
        }
        // Media plays in one preview at a time: the one losing the keys pauses (unless both panes share it).
        let shared = self.shared_preview();
        if let Some(p) = self.player().filter(|p| p.playing() && !shared) {
            p.set_playing(false);
        }
        let Some(mut d) = self.dual.take() else { return };
        self.swap_whole(&mut d);
        std::mem::swap(&mut self.fades, &mut d.fades);
        d.live_first = !d.live_first;
        self.dual = Some(d);
        self.explorer.focused = true;
        // Saved at once: `preview_closed` now speaks for this pane (`save_tabs` notes which).
        self.save_tabs();
        self.invalidate();
    }

    /// Runs `f` with the other pane in `self.explorer` (what arrives for it in the background), then puts it back.
    pub(super) fn with_other<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if self.dual.as_ref().is_none_or(|d| d.closing) {
            return None;
        }
        let mut d = self.dual.take()?;
        self.swap_whole(&mut d);
        d.live_first = !d.live_first;
        self.dual = Some(d);
        let was = std::mem::replace(&mut self.other_band, true);
        let out = f(self);
        self.other_band = was;
        if let Some(mut d) = self.dual.take() {
            self.swap_whole(&mut d);
            d.live_first = !d.live_first;
            self.dual = Some(d);
        }
        self.invalidate();
        Some(out)
    }

    /// A serial (a listing's, a search's) or a watcher's pane key belongs to the other pane.
    pub(super) fn is_other_pane(&self, key: u64) -> bool {
        self.dual.as_ref().is_some_and(|d| !d.closing && d.other.pane_key() == key) && self.explorer.pane_key() != key
    }

    /// What the other pane has at (x, y), as it was drawn (None: nothing of its own there).
    pub(super) fn other_pane_hit(&self, x: f32, y: f32) -> Option<Hit> {
        let d = self.dual.as_ref()?;
        // Its preview is drawn over its list, so its hits come first.
        let find = |hits: &[(Hit, D2D_RECT_F)]| hits.iter().rev().find(|(_, r)| contains(r, x, y)).map(|&(h, _)| h);
        find(&d.other_band_hits).or_else(|| find(&d.other_hits))
    }

    /// The pointer moved: what it's over in the other pane, redrawn when that changes.
    pub(super) fn other_pane_hover(&mut self, x: f32, y: f32) {
        let h = if self.hover == Some(Hit::OtherPane) && self.menu.is_none() { self.other_pane_hit(x, y) } else { None };
        let Some(d) = self.dual.as_mut() else { return };
        if d.other_hover != h {
            d.other_hover = h;
            self.invalidate();
        }
    }

    /// A press over the other pane: it takes the keys, and the press goes on to what's under it there.
    pub(super) fn pane_press_focus(&mut self, x: f32, y: f32) {
        if self.menu.is_some() || self.dialog.is_some() || self.page_open() || self.hit(x, y) != Some(Hit::OtherPane) {
            return;
        }
        self.focus_other();
        self.render(); // its hits, now the live ones
    }

    // --- Layout ---------------------------------------------------------------------------------------------

    /// The two panes in `room`: (laid out at, shown in) for the first and the second, and the splitter. A sliding
    /// pane is laid out at its full size against the splitter and cut to what's showing of it.
    fn pane_rects(&mut self, room: D2D_RECT_F) -> Option<([(D2D_RECT_F, D2D_RECT_F); 2], D2D_RECT_F)> {
        let d = self.dual.as_mut()?;
        let now = Instant::now();
        let k = d.open.value(now)[0];
        let across = d.across;
        let total = if across { r_w(&room) } else { r_h(&room) } - 1.0;
        let min = if across { PANE_MIN_W } else { PANE_MIN_H };
        let target = match d.share_settle {
            Some(s) if s.moving() => s.value(d.share),
            _ => d.share,
        };
        let share = if total > 2.0 * min { target.clamp(min / total, 1.0 - min / total) } else { 0.5 };
        let full_first = (total * share).round();
        let full_second = total - full_first;
        let first = if d.grow_first { (full_first * k).round() } else { total - (full_second * k).round() };
        let start = if across { room.left } else { room.top };
        let mk = |a: f32, b: f32| if across { D2D_RECT_F { left: a, right: b, ..room } } else { D2D_RECT_F { top: a, bottom: b, ..room } };
        let shown_first = mk(start, start + first);
        let shown_second = mk(start + first + 1.0, start + total + 1.0);
        let split = mk(start + first, start + first + 1.0);
        // The sliding pane at its full size, its inner edge on the splitter.
        let lay_first = if d.grow_first { mk(start + first - full_first, start + first) } else { shown_first };
        let lay_second = if d.grow_first { shown_second } else { mk(start + first + 1.0, start + first + 1.0 + full_second) };
        d.rects = [shown_first, shown_second];
        d.room = room;
        Some(([(lay_first, shown_first), (lay_second, shown_second)], split))
    }

    /// Two panes side by side: each one's left and right in `main` (the list side), the pane with the keys' first,
    /// for the preview's band under each (app/previews.rs). None with one pane, or stacked.
    pub(super) fn pane_spans(&mut self, main: D2D_RECT_F) -> Option<((f32, f32), (f32, f32))> {
        let d = self.dual.as_ref()?;
        if !d.across {
            return None;
        }
        let live_first = d.live_first;
        let (rects, _) = self.pane_rects(main)?;
        let (live, other) = if live_first { (rects[0].1, rects[1].1) } else { (rects[1].1, rects[0].1) };
        Some(((live.left, live.right), (other.left, other.right)))
    }

    /// The list side of the explorer card: one pane, or two. `band_cut`: where the pane with the keys stops over its
    /// preview's band (stacked, both panes do); `other_cut` the other's over its own, side by side.
    pub(super) fn draw_panes(&mut self, g: &Gfx, main: D2D_RECT_F, frame_inner: D2D_RECT_F, band_cut: Option<f32>, other_cut: Option<f32>) -> bool {
        self.tab_drop.main = main;
        // The pane with the keys has no tab coming in (it may have been the other pane last frame).
        self.explorer.strip.incoming = None;
        let across = self.dual.as_ref().is_some_and(|d| d.across);
        let cut = |r: D2D_RECT_F| match band_cut {
            Some(b) => D2D_RECT_F { bottom: b.max(r.top), ..r },
            None => r,
        };
        let room = if across { main } else { cut(main) };
        let Some((mut rects, split)) = self.pane_rects(room) else {
            return self.draw_pane(g, cut(main), frame_inner);
        };
        if across {
            let live_i = if self.dual.as_ref().is_some_and(|d| d.live_first) { 0 } else { 1 };
            rects[live_i] = (cut(rects[live_i].0), cut(rects[live_i].1));
            if let Some(b) = other_cut {
                let o = &mut rects[1 - live_i];
                *o = (D2D_RECT_F { bottom: b.max(o.0.top), ..o.0 }, D2D_RECT_F { bottom: b.max(o.1.top), ..o.1 });
            }
        }
        let now = Instant::now();
        let (live_first, closing, k) = {
            let d = self.dual.as_ref().unwrap();
            (d.live_first, d.closing, d.open.value(now)[0])
        };
        let (live, other) = if live_first { (rects[0], rects[1]) } else { (rects[1], rects[0]) };
        let mut moving = self.dual.as_mut().is_some_and(|d| d.open.moving(now) | d.open.settle(now) | d.share_settle.take_if(|s| !s.moving()).is_some() | d.share_settle.is_some());
        // The sliding pane fades in (or out) as it slides.
        let other_slides = self.dual.as_ref().is_some_and(|d| d.grow_first != d.live_first);
        if !closing {
            moving |= self.draw_other_pane(g, other.0, other.1, frame_inner, if other_slides { k } else { 1.0 });
        }
        g.push_clip(live.1);
        let fade = if !other_slides && !closing { k } else { 1.0 };
        g.push_fade(fade, 1.0, 0.0, 0.0);
        moving |= self.draw_pane(g, live.0, frame_inner);
        g.pop_fade();
        g.pop_clip();
        // The splitter: a line, and a grip either side of it.
        let t = theme::t();
        crate::ui::hairline(g, split, t.divider);
        let across = self.dual.as_ref().is_some_and(|d| d.across);
        let grip = if across {
            D2D_RECT_F { left: split.left - 3.0, right: split.right + 3.0, top: split.top + STRIP_H, ..split }
        } else {
            D2D_RECT_F { top: split.top - 3.0, bottom: split.bottom + 3.0, ..split }
        };
        if !closing {
            self.hits.add(Hit::PaneSplitter, grip);
            let held = self.dual.as_ref().is_some_and(|d| d.splitter.is_some());
            let h = self.fades.hover(Hit::PaneSplitter, self.hover == Some(Hit::PaneSplitter) || held);
            if h > 0.0 {
                let line = if across { D2D_RECT_F { left: split.left - 0.5, right: split.right + 0.5, ..grip } } else { D2D_RECT_F { top: split.top - 0.5, bottom: split.bottom + 0.5, ..grip } };
                g.fill(line, gfx::rgba(if held { t.accent } else { t.ink }, h * if held { 1.0 } else { 0.35 }));
            }
        }
        // Folded away: it goes.
        if closing && k <= 0.0 && !moving {
            self.dual = None;
            self.save_tabs();
        }
        moving
    }

    /// The other pane, swapped in to draw (its own hover and fades, not lit), its hits folded into one.
    fn draw_other_pane(&mut self, g: &Gfx, lay: D2D_RECT_F, shown: D2D_RECT_F, frame_inner: D2D_RECT_F, fade: f32) -> bool {
        // A tab dragged in the pane with the keys: this pane's strip opens a slot for it while it's over it.
        let incoming = self.tab_drag_pointer();
        let Some(mut d) = self.dual.take() else { return false };
        self.swap_whole(&mut d);
        self.explorer.strip.incoming = incoming;
        std::mem::swap(&mut self.fades, &mut d.fades);
        self.fades.begin();
        self.fades.instant_out = true;
        self.dual = Some(d);
        let (hover, pressed, focused, menu) = (self.hover.take(), self.pressed.take(), self.explorer.focused, self.menu.take());
        self.hover = if hover == Some(Hit::OtherPane) { self.dual.as_ref().and_then(|d| d.other_hover) } else { None };
        self.explorer.focused = false;
        let n = self.hits.len();
        g.push_clip(shown);
        g.push_fade(fade, 1.0, 0.0, 0.0);
        self.drawing_other = true;
        let mut moving = self.draw_pane(g, lay, frame_inner);
        self.drawing_other = false;
        g.pop_fade();
        g.pop_clip();
        let own = self.hits.items()[n..].to_vec();
        self.hits.truncate(n);
        self.hits.add(Hit::OtherPane, shown);
        self.hover = hover;
        self.pressed = pressed;
        self.explorer.focused = focused;
        self.menu = menu;
        let mut d = self.dual.take().unwrap();
        d.other_hits = own;
        moving |= self.fades.moving;
        std::mem::swap(&mut self.fades, &mut d.fades);
        self.swap_whole(&mut d);
        self.dual = Some(d);
        moving
    }

    // --- Making and closing panes ---------------------------------------------------------------------------

    /// Tab `from` of the pane with the keys becomes a pane of its own on `side` (the pane there was keeps the rest),
    /// sliding in; a pane's only tab is copied instead (the menu's Split with one tab). The new pane gets the keys.
    pub(super) fn split_with(&mut self, from: usize, side: Side) {
        if self.dual.is_some() || from >= self.explorer.tabs.len() {
            return;
        }
        let t = if self.explorer.tabs.len() > 1 {
            if from == self.explorer.active_tab {
                self.park_tab();
            }
            self.take_tab(from)
        } else {
            TabState { place: self.tab_place(from), layout: self.explorer.look.layout, ..TabState::default() }
        };
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let mut other = Box::new(Explorer::new_pane(key));
        // The new pane's preview starts closed.
        other.full = Ease::at([1.0]).over(EDGE_SECS);
        other.tabs = vec![TabState { id: 0, ..t }];
        other.set_next_tab_id(1);
        let first = side.first();
        let mut open = Ease::at([0.0]).over(EDGE_SECS);
        open.set([1.0], Instant::now());
        self.dual = Some(Dual {
            other,
            fades: ui::Fades::new(),
            live_first: !first,
            across: side.across(),
            share: 0.5,
            share_settle: None,
            open,
            grow_first: first,
            closing: false,
            splitter: None,
            rects: [D2D_RECT_F::default(); 2],
            room: D2D_RECT_F::default(),
            other_hits: Vec::new(),
            other_band_hits: Vec::new(),
            other_hover: None,
            preview: super::previews::Preview::new(self),
            other_closed: true,
            other_panels: crate::settings::Panels::of(&self.settings),
            other_slides: (ui::Slide::new(self.settings.info_visible), ui::Slide::new(self.settings.strip_visible)),
        });
        self.focus_other();
        self.unpark_tab(0);
        self.explorer.strip.animate();
        self.save_tabs();
    }

    /// Tab `from` of the pane with the keys goes to the other pane, at `slot` (its end: None), and the other pane takes
    /// the keys with it in front. A pane left with no tabs folds away.
    pub(super) fn move_to_other(&mut self, from: usize, slot: Option<usize>) {
        if !self.dual_on() || from >= self.explorer.tabs.len() {
            return;
        }
        // The tab in front takes its state (place, history, selection) with it.
        if from == self.explorer.active_tab {
            self.park_tab();
        }
        let alone = self.explorer.tabs.len() == 1;
        let t = if alone {
            self.explorer.watcher = None;
            self.explorer.active_tab = 0;
            self.explorer.tabs.remove(0)
        } else {
            self.take_tab(from)
        };
        self.focus_other();
        if alone {
            self.fold_other();
        }
        self.park_tab();
        let id = self.explorer.take_tab_id();
        let at = slot.unwrap_or(self.explorer.tabs.len()).min(self.explorer.tabs.len());
        self.explorer.tabs.insert(at, TabState { id, ..t });
        self.explorer.strip.animate();
        self.unpark_tab(at);
    }

    /// The pane with the keys closes (its last tab closed): the other takes the window's list side.
    pub(super) fn close_live_pane(&mut self) {
        if !self.dual_on() {
            return;
        }
        self.explorer.watcher = None;
        self.explorer.tabs.clear();
        self.focus_other();
        self.fold_other();
        self.save_tabs();
    }

    /// The other pane (empty now) folds away, the one with the keys sliding over its room.
    fn fold_other(&mut self) {
        let Some(d) = self.dual.as_mut() else { return };
        let now = Instant::now();
        // It folds from however far it had slid in (all the way, unless it was still sliding in).
        let other_sliding = d.grow_first == !d.live_first;
        let from = if other_sliding { d.open.value(now)[0] } else { 1.0 };
        d.grow_first = !d.live_first;
        d.open = Ease::at([from]).over(EDGE_SECS);
        d.open.set([0.0], now);
        d.closing = true;
        self.invalidate();
    }

    /// The panes as saved: the first pane's tabs are the settings' `tabs` (loaded as ever), the second's `tabs2`.
    pub(super) fn restore_dual(&mut self) {
        if self.dual.is_some() || self.settings.split == 0 || self.settings.tabs2.is_empty() {
            return;
        }
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let mut other = Box::new(Explorer::new_pane(key));
        let layouts = &self.settings.tab_layouts2;
        other.tabs = self
            .settings
            .tabs2
            .iter()
            .enumerate()
            .map(|(i, k)| TabState { id: i as u64, place: crate::explorer::place_from_key(k), layout: layouts.get(i).copied().unwrap_or(self.settings.explorer_layout), ..TabState::default() })
            .collect();
        other.set_next_tab_id(other.tabs.len() as u64);
        let active = self.settings.tab_active2.min(other.tabs.len() - 1);
        // Saved with the second pane's keys: `preview_closed` was the second's, so the first (with the keys for now)
        // takes `preview_closed2`, and the second pane gets the keys back below.
        let second_had_keys = self.settings.pane_focus == 1;
        if second_had_keys {
            let s = &mut self.settings;
            std::mem::swap(&mut s.preview_closed, &mut s.preview_closed2);
            let mut p = s.panels2;
            p.swap_with(s);
            s.panels2 = p;
            self.explorer.full = Ease::at([if s.preview_closed { 1.0 } else { 0.0 }]).over(EDGE_SECS);
        }
        other.full = Ease::at([if self.settings.preview_closed2 { 1.0 } else { 0.0 }]).over(EDGE_SECS);
        self.dual = Some(Dual {
            other,
            fades: ui::Fades::new(),
            live_first: true,
            across: self.settings.split == 1,
            share: self.settings.split_share.clamp(0.1, 0.9),
            share_settle: None,
            open: Ease::at([1.0]).over(EDGE_SECS),
            grow_first: false,
            closing: false,
            splitter: None,
            rects: [D2D_RECT_F::default(); 2],
            room: D2D_RECT_F::default(),
            other_hits: Vec::new(),
            other_band_hits: Vec::new(),
            other_hover: None,
            preview: super::previews::Preview::new(self),
            other_closed: self.settings.preview_closed2,
            other_panels: self.settings.panels2,
            other_slides: (ui::Slide::new(self.settings.panels2.info_visible), ui::Slide::new(self.settings.panels2.strip_visible)),
        });
        self.with_other(|a| a.unpark_tab(active));
        self.focus_second = second_had_keys;
    }

    /// The settings' view of the panes, for `save_tabs`: (first pane's tabs, active, layouts) for the second pane, and
    /// whether the pane with the keys is the first. None with one pane.
    pub(super) fn other_tabs_for_save(&self) -> Option<((Vec<String>, usize, Vec<crate::explorer::Layout>), bool, bool, f32)> {
        let d = self.dual.as_ref().filter(|d| !d.closing)?;
        Some((d.other.tab_keys(), d.live_first, d.across, d.share))
    }

    // --- The splitter ---------------------------------------------------------------------------------------

    pub(super) fn splitter_press(&mut self, x: f32, y: f32) {
        if let Some(d) = self.dual.as_mut() {
            d.share_settle = None;
            d.splitter = Some((if d.across { x } else { y }, d.share));
        }
    }

    pub(super) fn splitter_drag(&mut self, x: f32, y: f32) {
        let Some(d) = self.dual.as_mut() else { return };
        let Some((p0, s0)) = d.splitter else { return };
        let total = if d.across { r_w(&d.room) } else { r_h(&d.room) }.max(1.0);
        let p = if d.across { x } else { y };
        d.share = (s0 + (p - p0) / total).clamp(0.05, 0.95);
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

    /// Double-click on the splitter: the panes back to halves.
    pub(super) fn splitter_reset(&mut self) {
        if let Some(d) = self.dual.as_mut() {
            // It eases from the split as it shows to the middle.
            let (a, room) = (d.rects[0], d.room);
            let total = if d.across { room.right - room.left } else { room.bottom - room.top } - 1.0;
            let first = if d.across { a.right - a.left } else { a.bottom - a.top };
            let shown = if total > 0.0 { (first / total).clamp(0.0, 1.0) } else { d.share };
            d.share_settle = Some(crate::motion::Settle::over(shown, EDGE_SECS));
            d.share = 0.5;
            self.save_tabs();
            self.invalidate();
        }
    }

    pub(super) fn splitter_across(&self) -> bool {
        self.dual.as_ref().is_none_or(|d| d.across)
    }

    // --- A tab dragged --------------------------------------------------------------------------------------

    /// Each frame the panes draw: the other pane's strip is told where the dragged tab is (so its tabs can open a
    /// gap for it).
    pub(super) fn tab_drag_pointer(&self) -> Option<(f32, f32, f32)> {
        self.explorer.strip.drag.as_ref().filter(|d| d.active).map(|d| (d.x, d.y, d.grab))
    }

    /// The drop tiles of the pane under the pointer, if any: (tile, rect, drop).
    fn drop_tiles(&self, m: (f32, f32)) -> (Option<(bool, D2D_RECT_F)>, Vec<(Tile, D2D_RECT_F, Drop)>) {
        let mut tiles = Vec::new();
        let body_of = |r: D2D_RECT_F| D2D_RECT_F { top: r.top + STRIP_H, ..r };
        // The pane under the pointer (below its strip): (first?, its body).
        let under = match self.dual.as_ref().filter(|d| !d.closing) {
            Some(d) => (0..2).map(|i| (i == 0, body_of(d.rects[i]))).find(|(_, b)| contains(b, m.0, m.1)),
            None => Some((true, body_of(self.tab_drop.main))).filter(|(_, b)| contains(b, m.0, m.1)),
        };
        let Some((first, mut b)) = under else { return (None, tiles) };
        let live = self.dual.as_ref().is_none_or(|d| d.live_first == first);
        // Over the list only: the preview's band under it isn't the pane's to split (a tile sat on the band).
        if self.preview_below() {
            let band_top = if live { Some(self.preview_band_top()) } else { self.other_band_rect().map(|r| r.top) };
            if let Some(t) = band_top.filter(|t| *t > b.top + 60.0) {
                b.bottom = b.bottom.min(t);
            }
        }
        let s = ((r_h(&b) - 16.0) / (TILE * 2.0 + TILE_S + GAP_T * 2.0)).min((r_w(&b) - 16.0) / (TILE + TILE_S * 2.0 + 40.0)).clamp(0.45, 1.0);
        let (t, ts, gp) = (TILE * s, TILE_S * s, GAP_T * s);
        let (cx, cy) = ((b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0);
        if self.dual.is_none() {
            // One pane: a new pane on any side of it. A lone tab splits too, its new pane on a copy of its folder
            // (`split_with`; 2026-11-17: with one tab no targets showed, so a pane couldn't be split at all).
            tiles.push((Tile::Side(Side::Top), rect(cx - t / 2.0, cy - t / 2.0 - gp - ts, t, ts), Drop::Split(Side::Top)));
            tiles.push((Tile::Side(Side::Bottom), rect(cx - t / 2.0, cy + t / 2.0 + gp, t, ts), Drop::Split(Side::Bottom)));
            tiles.push((Tile::Side(Side::Left), rect(b.left + 8.0, cy - t / 2.0, ts, t), Drop::Split(Side::Left)));
            tiles.push((Tile::Side(Side::Right), rect(b.right - 8.0 - ts, cy - t / 2.0, ts, t), Drop::Split(Side::Right)));
        } else if !live {
            // The other pane: into it.
            tiles.push((Tile::Centre, rect(cx - t / 2.0, cy - t / 2.0, t, t), Drop::Join { first }));
        }
        (Some((first, b)), tiles)
    }

    /// The dragged tab's targets, the tinted place, and the tab itself under the pointer (over everything in the
    /// card). Works out `tab_drop.target`, where a release puts it.
    pub(super) fn draw_tab_drop(&mut self, g: &Gfx) -> bool {
        let now = Instant::now();
        let Some(dr) = self.explorer.strip.drag.as_ref().filter(|d| d.active) else {
            if self.tab_drop.target.is_some() || self.tab_drop.tint.is_some() || self.tab_drop.card_since.is_some() {
                self.tab_drop = TabDropUi::default();
            }
            return false;
        };
        let (m, in_own, own_slot, idx) = ((dr.x, dr.y), dr.in_band, dr.insert, dr.idx);
        let other_slot = self.dual.as_ref().filter(|d| !d.closing).and_then(|d| d.other.strip.incoming_slot);
        let live_first = self.dual.as_ref().is_none_or(|d| d.live_first);
        let (under, tiles) = if in_own || other_slot.is_some() { (None, Vec::new()) } else { self.drop_tiles(m) };
        let over_tile = tiles.iter().find(|(_, r, _)| contains(r, m.0, m.1)).map(|&(k, _, d)| (k, d));
        let target = if in_own {
            Some(Drop::Strip { first: live_first, slot: own_slot })
        } else if let Some(slot) = other_slot {
            Some(Drop::Strip { first: !live_first, slot })
        } else {
            over_tile.map(|(_, d)| d)
        };
        self.tab_drop.target = target;
        let t = theme::t();
        let mut moving = true;

        // The place it would take, tinted (24 % accent); over a pane with targets but none of them, that
        // pane faintly, so it's clear whose targets they are.
        let main = self.tab_drop.main;
        let half = |side: Side| {
            let (w, h) = (r_w(&main), r_h(&main));
            match side {
                Side::Left => D2D_RECT_F { right: main.left + w / 2.0, ..main },
                Side::Right => D2D_RECT_F { left: main.left + w / 2.0, ..main },
                Side::Top => D2D_RECT_F { bottom: main.top + h / 2.0, ..main },
                Side::Bottom => D2D_RECT_F { top: main.top + h / 2.0, ..main },
            }
        };
        let pane_rect = |first: bool| self.dual.as_ref().map(|d| d.rects[if first { 0 } else { 1 }]);
        let tint = match target {
            Some(Drop::Split(side)) => Some((half(side), 1.0)),
            Some(Drop::Join { first }) => pane_rect(first).map(|r| (r, 1.0)),
            Some(Drop::Strip { .. }) => None,
            None => under.filter(|_| !tiles.is_empty()).and_then(|(first, b)| pane_rect(first).or(Some(D2D_RECT_F { top: b.top - STRIP_H, ..b }))).map(|r| (r, 0.35)),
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
            let v = e.value(now);
            let r = D2D_RECT_F { left: v[0], top: v[1], right: v[2], bottom: v[3] };
            g.fill(r, gfx::rgba(t.accent, 0.24 * shade));
            g.outline_round(r, 0.0, gfx::rgba(t.accent, shade), 1.0);
            if shade <= 0.0 && tint.is_none() {
                ui.tint = None;
            }
        }

        // The targets pop in (fading up from a little smaller) as the pointer comes into their pane.
        let for_pane = under.map(|(f, _)| f);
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
            g.push_fade(appear, 0.85 + 0.15 * appear, (r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
            drop_tile(g, r, kind, hot);
            g.pop_fade();
        }

        // The tab itself just below and right of the pointer, fading and growing in, unless it's
        // sliding along its own strip.
        if in_own {
            ui.card_since = None;
        } else {
            let since = *ui.card_since.get_or_insert(now);
            let e = crate::motion::ease_out(((since.elapsed().as_secs_f32() + 1.0 / 60.0) / crate::motion::EASE).min(1.0));
            g.push_fade(e, 0.94 + 0.06 * e, m.0, m.1);
            let fr = rect((m.0 + 4.0).round(), (m.1 + 9.0).round(), 148.0, 28.0);
            ui::shadow(g, fr, 6.0);
            let rt = theme::raised();
            g.fill_round(fr, 6.0, rgb(rt.popup));
            g.outline_round(fr, 6.0, rgb(t.divider), 1.0);
            let spec = self.tab_spec(idx);
            let ir = rect(fr.left + 12.0, fr.top, 16.0, 28.0);
            match &spec.icon {
                TabIcon::Shell(k, glyph, tint) => {
                    if !super::explorer_view::shell_icon(g, k, ir, 1.0, None) {
                        g.text(&[*glyph], &g.fonts.body_icons, ir, rgb(*tint), Align::Center);
                    }
                }
                TabIcon::Glyph(glyph, tint) => g.text(&[*glyph], &g.fonts.small_icons, ir, rgb(*tint), Align::Center),
                TabIcon::Dot(c) => g.fill_round(rect(ir.left + 4.0, ir.top + 10.0, 8.0, 8.0), 4.0, rgb(*c)),
            }
            g.text(&wide(&spec.title), &g.fonts.body, rect(fr.left + 34.0, fr.top, 148.0 - 44.0, 28.0), rgb(t.text), Align::Left);
            g.pop_fade();
        }
        moving |= appear < 1.0;
        moving
    }

    /// Let go of a dragged tab somewhere other than its own strip.
    pub(super) fn drop_tab(&mut self, from: usize, drop: Drop) {
        match drop {
            Drop::Split(side) => self.split_with(from, side),
            Drop::Join { .. } => self.move_to_other(from, None),
            Drop::Strip { slot, .. } => self.move_to_other(from, Some(slot)),
        }
    }
}

/// A drop tile (VEIL Transient's): a raised card with a dashed edge and a small picture of the split it makes, its own
/// part in the accent (solid while the pointer is on it).
fn drop_tile(g: &Gfx, r: D2D_RECT_F, kind: Tile, hot: f32) {
    let t = theme::raised();
    let s = (r_w(&r).min(r_h(&r)) / TILE_S).min(1.0);
    ui::shadow(g, r, 7.0);
    g.fill_round(r, 7.0, rgb(t.popup));
    if theme::t().dark {
        g.fill_round(r, 7.0, gfx::rgba(t.ink, 0.08));
    }
    g.outline_round_dashed(r, 7.0, rgb(t.label), 1.0);
    let p = 6.0 * s;
    let inner = D2D_RECT_F { left: r.left + p, top: r.top + p, right: r.right - p, bottom: r.bottom - p };
    let gap = 6.0 * s;
    let (mine, other) = match kind {
        Tile::Centre => (inner, None),
        Tile::Side(side) if side.across() => {
            let w = (r_w(&inner) - gap) / 2.0;
            let (a, b) = (D2D_RECT_F { right: inner.left + w, ..inner }, D2D_RECT_F { left: inner.left + w + gap, ..inner });
            if side == Side::Left { (a, Some(b)) } else { (b, Some(a)) }
        }
        Tile::Side(side) => {
            let h = (r_h(&inner) - gap) / 2.0;
            let (a, b) = (D2D_RECT_F { bottom: inner.top + h, ..inner }, D2D_RECT_F { top: inner.top + h + gap, ..inner });
            if side == Side::Top { (a, Some(b)) } else { (b, Some(a)) }
        }
    };
    if let Some(o) = other {
        g.outline_round(o, 3.0, rgb(t.label), 1.0);
    }
    let a = theme::t();
    g.fill_round(mine, 3.0, rgb(a.accent_fill));
    g.fill_round(mine, 3.0, gfx::rgba(a.accent, 0.3 + 0.7 * hot));
    g.outline_round(mine, 3.0, rgb(a.accent), 1.0);
}
