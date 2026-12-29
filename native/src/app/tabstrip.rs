//! The explorer's tab strip, drawn and dragged. As
//! VEIL Transient's: tabs 155 wide on a 32-tall strip, narrowing together to fit; the one in
//! front in the card's colour, outlined, flowing into the card below (the outline in the accent while its card has
//! the keyboard); the others a faint wash on hover, thin lines between them; a close button on each; a + after
//! them. Tabs move as one row: each starts where the widths of those before it end, so one opening
//! pushes the others along as it grows, and one closing is squeezed away between its neighbours as they close over it
//! (`Item`). A dragged tab follows the pointer and the others move aside around an outlined slot.

use std::time::{Duration, Instant};

use super::*;
use crate::motion::{Spring, TAB_SPRING};
use crate::shell_icons;

/// The tab strip's height (its tabs 4 less: 31 since 3.0.57.0; it was 32, the title bar's).
pub(super) const STRIP_H: f32 = 35.0;
/// A tab's top corners (were 7), and the flares at its foot (were 4).
const TAB_R: f32 = 9.0;
/// The explorer's tab in front: a wash of the accent from its top, fading out down through the buttons and crumbs
/// under it (2026-11-16; 0.10 until 2026-11-17, "a bit brighter", then 0.16 until 3.0.54.0, "a tad brighter"),
/// this strong at the top, gone `WASH_BELOW` DIPs under the strip.
pub(super) const WASH: f32 = 0.20;
pub(super) const WASH_BELOW: f32 = 72.0;
/// A tab's widest (they narrow to fit the strip): 220 since 4.0.109.0 (was 240, and 180 before 4.0.50.0).
const TAB_W: f32 = 220.0;
/// As narrow as they get: an icon, and in front the close button too. More than fit then scroll.
const TAB_MIN: f32 = 64.0;
/// Narrower than this, only the tab in front has a close button (it took most of the others: a click on one closed it).
const CLOSE_FROM: f32 = 100.0;
/// How far the pointer moves from the press, either way, before a press on a tab becomes a drag of it
/// (4 started the drag at the slightest nudge; a tab is pressed far more often than it's moved).
const DRAG_START: f32 = 10.0;

/// A tab dragged along the strip: it follows the pointer, the others ease aside around an outlined slot.
pub(super) struct TabDrag {
    pub idx: usize,
    pub start_x: f32,
    pub x: f32,
    /// The pointer's offset from the tab's left edge when pressed.
    pub grab: f32,
    pub active: bool,
    /// The slot it would land in (worked out as the strip draws).
    pub insert: usize,
    /// The pointer's height, and where it was pressed: dragged off the strip (up or down) it can go to the other
    /// pane or make one (app/panes.rs).
    pub start_y: f32,
    pub y: f32,
    /// The pointer is over its own strip (worked out as the strip draws): it slides there; elsewhere it floats.
    pub in_band: bool,
    /// Over a drop tile that lies across a line between panes (app/panes.rs): that has it, not the strip under it.
    pub on_tile: bool,
}

/// The slot open for a tab coming from another pane (its id in `TabStrip::items`).
const INCOMING: u64 = u64::MAX - 1;

/// One place in the row: a tab, one closing, or the slot of a tab coming in.
struct Item {
    id: u64,
    /// As it last looked, for closing.
    spec: Option<TabSpec>,
    /// How much of it showed then, and whether it was the one in front.
    shown: f32,
    front: bool,
    /// Its width as a share of a tab's: 0 to 1 opening, back to 0 closing.
    w: Spring,
    /// How far it still is from its place in the row (moved to another slot, or let go of).
    off: Spring,
    /// Closed: it goes once its width has.
    gone: bool,
    /// As this frame has it: its left edge in the row, and `w`.
    x: f32,
    share: f32,
}

/// A strip's motion and drag, kept between frames.
pub(super) struct TabStrip {
    /// The row, left to right.
    items: Vec<Item>,
    /// The tabs' width.
    w: Spring,
    pub pitch: f32,
    /// More tabs than fit: how far along they've scrolled, how far they can, and what was last brought into view for
    /// (the tab in front, how many there are, the room, a tab's width).
    scroll: Spring,
    scroll_max: f32,
    seen: Option<(u64, usize, f32, f32)>,
    /// Places and width ease until then (a tab opened, closed or dropped); otherwise they're set at once.
    pub anim_until: Instant,
    pub drag: Option<TabDrag>,
    /// Titles cut off, for tooltips.
    pub tips: Vec<(usize, String)>,
    /// A tab dragged from the other pane: the pointer (x, y) and where on the tab it's held. Over this strip its tabs
    /// open a gap with a ghost where it would land (`incoming_slot`).
    pub incoming: Option<(f32, f32, f32)>,
    pub incoming_slot: Option<usize>,
    incoming_was: bool,
    /// How far the dragged tab has caught up with the pointer (0..1), and where it was held last frame.
    pin: Spring,
    held: Option<(u64, f32)>,
    /// The outline where a dragged tab would land, as last drawn (which, its left edge and share of a tab), and since
    /// when it's fading out: the tab was let go of or taken off the strip.
    ghost: Option<(u64, f32, f32, Option<Instant>)>,
    /// A tab just dropped, and how much of it shows yet (`App::land_tab`).
    pub landing: Option<(u64, f32)>,
    /// The dragged tab as last drawn here (its place, while it's off the strip).
    pub drag_rect: Option<D2D_RECT_F>,
    /// The strip and a tab's width, last drawn.
    area: Option<(D2D_RECT_F, f32)>,
}

impl Default for TabStrip {
    fn default() -> TabStrip {
        TabStrip {
            items: Vec::new(),
            w: Spring::at(0.0, TAB_SPRING),
            pitch: 0.0,
            scroll: Spring::at(0.0, TAB_SPRING),
            scroll_max: 0.0,
            seen: None,
            anim_until: Instant::now(),
            drag: None,
            tips: Vec::new(),
            incoming: None,
            incoming_slot: None,
            incoming_was: false,
            pin: Spring::at(0.0, 30.0),
            held: None,
            ghost: None,
            landing: None,
            drag_rect: None,
            area: None,
        }
    }
}

impl TabStrip {
    /// Tabs opened, closed or reordered: they ease to their new places.
    pub(super) fn animate(&mut self) {
        self.anim_until = Instant::now() + ANIM;
    }

    /// Where the row stands this frame: the tab in front comes into view when it changes, or the room or the row does;
    /// otherwise it stays as scrolled. `edge`: a dragged tab held at the left (-1) or right (1) end of the room.
    fn scroll_row(&mut self, front: (u64, usize), n: usize, room: f32, tw: f32, edge: f32, animate: bool, now: Instant) -> f32 {
        self.scroll.step(now);
        self.scroll_max = (tw * n as f32 - room).max(0.0);
        let key = (front.0, n, room, tw);
        let mut to = self.scroll.target();
        if edge != 0.0 {
            to = self.scroll.value(now) + edge * EDGE_STEP;
        } else if self.seen != Some(key) {
            let left = front.1 as f32 * tw;
            to = to.min(left).max(left + tw - room);
        }
        let to = to.clamp(0.0, self.scroll_max);
        if self.seen.is_none() || edge != 0.0 || !animate {
            self.scroll.jump(to);
        } else if to != self.scroll.target() {
            self.scroll.set(to, now);
        }
        self.seen = Some(key);
        self.scroll.value(now)
    }

    /// The row made to hold `want`, left to right. Those that left stay where they were, closing; those that moved
    /// start from where they are; new ones open. The tab `landing` takes over the slot that was open for it. Without
    /// `animate`, all at once. `tw`: a tab's width now.
    fn arrange(&mut self, want: &[u64], tw: f32, landing: Option<u64>, animate: bool, now: Instant) {
        self.items.retain(|it| !it.gone || it.w.moving(now));
        if self.items.iter().filter(|it| !it.gone).map(|it| it.id).eq(want.iter().copied()) {
            return;
        }
        let places = |items: &mut [Item]| {
            let mut end = 0.0;
            for it in items {
                it.x = end + it.off.value(now);
                end += it.w.value(now).clamp(0.0, 1.0) * tw;
            }
        };
        places(&mut self.items);
        if let Some(id) = landing.filter(|id| want.contains(id) && !want.contains(&INCOMING) && !self.items.iter().any(|it| it.id == *id))
            && let Some(it) = self.items.iter_mut().find(|it| it.id == INCOMING)
        {
            it.id = id;
        }
        let mut old: Vec<Option<Item>> = std::mem::take(&mut self.items).into_iter().map(Some).collect();
        let mut next: Vec<Item> = want
            .iter()
            .map(|&id| {
                if let Some(mut it) = old.iter_mut().find(|o| o.as_ref().is_some_and(|it| it.id == id)).and_then(|o| o.take()) {
                    it.gone = false;
                    it.w.set(1.0, now);
                    return it;
                }
                let mut w = Spring::at(if animate { 0.0 } else { 1.0 }, TAB_SPRING);
                w.set(1.0, now);
                Item { id, spec: None, shown: 1.0, front: false, w, off: Spring::at(0.0, TAB_SPRING), gone: false, x: f32::NAN, share: 0.0 }
            })
            .collect();
        if animate {
            // Each that left goes back in by its left edge: before the first still there to its right.
            for mut it in old.into_iter().flatten() {
                it.gone = true;
                it.w.set(0.0, now);
                if it.w.moving(now) {
                    let at = next.iter().position(|n| n.x > it.x).unwrap_or(next.len());
                    next.insert(at, it);
                }
            }
        }
        let was: Vec<f32> = next.iter().map(|it| it.x).collect();
        places(&mut next);
        for (it, was) in next.iter_mut().zip(was) {
            if animate && !was.is_nan() && (was - it.x).abs() > 0.5 {
                it.off.shift(was - it.x, now);
            } else if !animate {
                it.off.jump(0.0);
            }
        }
        self.items = next;
    }
}

/// How far the row moves each frame under a tab held at the strip's end.
const EDGE_STEP: f32 = 7.0;
/// How long the outline of where a dragged tab would land takes to fade out.
pub(super) const GHOST_SECS: f32 = 0.24;
/// How much of a dragged tab's own place shows while it's off the strip.
pub(super) const LIFTED: f32 = 0.35;
/// How long after a change a strip's tabs move to their places; then they're put there.
const ANIM: Duration = Duration::from_millis(800);

/// A tab's icon and title on its `body` (nothing under them). Returns the title's room.
pub(super) fn tab_face(g: &Gfx, tab: &TabSpec, body: D2D_RECT_F, closable: bool, text: u32) -> f32 {
    let ir = rect(body.left + 12.0, body.top, 16.0, body.bottom - body.top);
    match &tab.icon {
        TabIcon::Shell(k, glyph, tint) => {
            if !super::explorer_view::shell_icon(g, k, ir, 1.0, None) {
                g.text(&[*glyph], &g.fonts.body_icons, ir, rgb(*tint), Align::Center);
            }
        }
        TabIcon::Glyph(glyph, tint) => g.text(&[*glyph], &g.fonts.small_icons, ir, rgb(*tint), Align::Center),
        TabIcon::Dot(c) => g.fill_round(rect(ir.left + 4.0, ir.top + (ir.bottom - ir.top - 8.0) / 2.0, 8.0, 8.0), 4.0, rgb(*c)),
    }
    let tx = body.left + 34.0;
    let room = ((if closable { body.right - 30.0 } else { body.right - 10.0 }) - tx).max(0.0);
    g.text(&wide(&tab.title), &g.fonts.body, rect(tx, body.top, room, body.bottom - body.top), rgb(text), Align::Left);
    room
}

/// The close button of a tab whose right edge is `right`: its middle, and its box.
fn close_box(right: f32, body: D2D_RECT_F) -> (f32, D2D_RECT_F) {
    let (x, y) = (right - 17.0, (body.top + body.bottom) / 2.0);
    (x, rect(x - 11.0, y - 11.0, 22.0, 22.0))
}

#[derive(Clone)]
pub(super) enum TabIcon {
    /// Windows' icon, else a glyph in a tint.
    Shell(shell_icons::Kind, u16, u32),
    Glyph(u16, u32),
    Dot(u32),
}

#[derive(Clone)]
pub(super) struct TabSpec {
    pub id: u64,
    pub title: String,
    pub icon: TabIcon,
}

impl App {
    /// Draws a strip of `tabs` along the top of a card (`inner` is the card, `radius` its corners), the one at
    /// `front` in front. Returns the strip's bottom, and whether the tabs are still moving.
    pub(super) fn draw_tab_strip(&mut self, g: &Gfx, strip: D2D_RECT_F, inner: D2D_RECT_F, radius: f32, tabs: &[TabSpec], front: usize, focused: bool, closable: bool) -> (f32, bool) {
        let mut st = std::mem::take(&mut self.explorer.strip);
        let out = self.draw_tab_strip_with(g, &mut st, strip, inner, radius, tabs, front, focused, closable);
        self.explorer.strip = st;
        out
    }

    /// How much of the front tab's accent wash shows (0..1): only on the pane with the keys, two showing, and only while
    /// the window is active. There at once, easing out.
    pub(super) fn tab_wash(&mut self) -> f32 {
        let on = !self.drawing_other && self.active;
        self.fades.instant_in(Hit::Tab(u8::MAX - 1), on)
    }

    fn draw_tab_strip_with(&mut self, g: &Gfx, st: &mut TabStrip, strip: D2D_RECT_F, inner: D2D_RECT_F, radius: f32, tabs: &[TabSpec], front: usize, focused: bool, closable: bool) -> (f32, bool) {
        let t = theme::t();
        // On whole device pixels: at sizes other than 100 % its foot fell inside one, and the row where the tab's wash
        // meets the pane's under it showed as a line.
        let top = g.snap(strip.top);
        let strip = D2D_RECT_F { top, bottom: g.snap(top + STRIP_H), ..strip };
        let tab_h = strip.bottom - strip.top - 4.0;
        let n = tabs.len();
        let now = Instant::now();
        // There at once, as the wash (the selection's `Tab(u8::MAX)` eases both ways).
        let lit = self.fades.instant_in(Hit::Tab(u8::MAX - 2), focused);
        // The strip behind the tabs is the browse pane's colour, inactive tabs on it; the tab in front keeps the
        // card's, joining what's below. Inside the card's rounded corners.
        // With Mica, only the explorer's strip is see-through (the editor's card stays solid).
        let glassy = theme::glass();
        g.push_clip(strip);
        if glassy {
            g.fill_round_copy(inner, radius, gfx::rgba(t.pane, theme::glass_pane()));
        } else {
            g.fill_round(inner, radius, rgb(t.pane));
        }
        g.pop_clip();
        crate::ui::hairline_h(g, strip.left, strip.bottom - g.px(), strip.right - strip.left, t.divider);
        let plus_w = 34.0;
        st.tips.clear();
        // Over the strip (a little above and below it too): a dragged tab slides along it; off it, its tab sits in its
        // place and it floats under the pointer (app/panes.rs).
        let band = |x: f32, y: f32| x >= strip.left && x < strip.right && y >= strip.top - 4.0 && y < strip.bottom + 8.0;
        if let Some(d) = st.drag.as_mut() {
            let was = d.in_band;
            d.in_band = d.active && !d.on_tile && band(d.x, d.y);
            if was != d.in_band {
                st.anim_until = now + ANIM;
            }
        }
        // A tab from the other pane over this strip: a slot opens for it.
        let incoming = if st.drag.as_ref().is_some_and(|d| d.active) { None } else { st.incoming.filter(|&(x, y, _)| band(x, y)).map(|(x, _, grab)| x - grab) };
        if incoming.is_some() != st.incoming_was {
            st.incoming_was = incoming.is_some();
            st.anim_until = now + ANIM;
        }
        let slots = n + incoming.is_some() as usize;
        let fit = ((strip.right - strip.left - 12.0 - plus_w) / (TAB_W * slots.max(1) as f32)).min(1.0);
        let tw_target = (TAB_W * fit).max(TAB_MIN);
        let (left_end, room) = (strip.left + 6.0, strip.right - strip.left - 12.0 - plus_w);
        // The tabs' width eases with their places when one opens or closes (squeezed into a narrow strip, it
        // changes: it used to snap there); a window resize sets it at once, and so does the strip's
        // first frame (`pitch` still 0: it grew from nothing as a window opened with its tabs restored).
        let first = st.pitch <= 0.0;
        let tab_anim = now < st.anim_until && !first;
        st.w.step(now);
        if tab_anim {
            st.w.set(tw_target, now);
        } else {
            st.w.jump(tw_target);
        }
        // Never wider together than the strip, which narrows under them as a pane opens beside it.
        let shares: f32 = st.items.iter().map(|it| it.w.value(now).clamp(0.0, 1.0)).sum();
        let tw = st.w.value(now).min(room / shares.max(1.0)).max(TAB_MIN);
        st.pitch = tw_target;
        let edge = match st.drag.as_ref().filter(|d| d.active && d.in_band) {
            Some(d) if d.x < left_end + 20.0 => -1.0,
            Some(d) if d.x > left_end + room - 20.0 => 1.0,
            _ => 0.0,
        };
        let held = tabs.get(front).map_or((0, 0), |f| (f.id, front));
        let x0 = left_end - st.scroll_row(held, slots, room, tw_target, edge, !first, now);
        // The tabs in their slots, left to right: a dragged one in the slot it would land in, an incoming one in its.
        let drag = st.drag.as_ref().filter(|d| d.active && d.in_band && d.idx < n).map(|d| (d.idx, d.x - d.grab));
        let mut order: Vec<usize> = (0..n).collect();
        let mut drag_x = 0.0;
        if let Some((di, left)) = drag {
            drag_x = left.clamp(left_end, (strip.right - tw - 6.0 - plus_w).max(left_end));
            let slot = (((drag_x - x0) / tw).round().max(0.0) as usize).min(n - 1);
            order.retain(|&k| k != di);
            order.insert(slot, di);
            if let Some(d) = st.drag.as_mut() {
                d.insert = slot;
            }
        }
        let in_slot = incoming.map(|left| (((left - x0) / tw).round().max(0.0) as usize).min(n));
        st.incoming_slot = in_slot;
        let mut want: Vec<u64> = order.iter().map(|&k| tabs[k].id).collect();
        if let Some(slot) = in_slot {
            want.insert(slot, INCOMING);
        }
        let landing = st.landing;
        st.arrange(&want, tw, landing.map(|l| l.0), !first && (drag.is_some() || incoming.is_some() || now < st.anim_until), now);
        // Where each is: after the widths of those before it, and however far it still has to come from where it was.
        // One closing takes less and less, so the ones after it close over it; one opening pushes them along.
        let dragged_id = drag.map(|(di, _)| tabs[di].id);
        st.pin.step(now);
        if dragged_id.is_some() {
            st.pin.set(1.0, now);
        }
        let pin = st.pin.value(now);
        let was_held = st.held.take();
        let mut moving = drag.is_some() || incoming.is_some() || st.w.moving(now) || st.scroll.moving(now);
        let mut end = 0.0;
        for it in &mut st.items {
            it.w.step(now);
            it.off.step(now);
            if Some(it.id) != dragged_id && let Some((_, x)) = was_held.filter(|h| h.0 == it.id) {
                // Let go of (or taken off the strip): it eases into its slot from where it was held.
                it.off.shift(x - (end + it.off.value(now)), now);
            }
            it.off.set(0.0, now);
            it.x = end + it.off.value(now);
            it.share = it.w.value(now).clamp(0.0, 1.0);
            end += it.share * tw;
            moving |= it.w.moving(now) || it.off.moving(now);
        }
        if dragged_id.is_none() {
            st.pin.jump(0.0);
        }
        let lane = D2D_RECT_F { right: strip.right - plus_w, ..strip };
        g.push_clip(lane);
        let dragging = st.drag.as_ref().is_some_and(|d| d.active);
        // Off the strip, a dragged tab is under the pointer: the one here is only its place, faint.
        let lifted = st.drag.as_ref().filter(|d| d.active && !d.in_band && d.idx < n).map(|d| tabs[d.idx].id);
        let outline = |g: &Gfx, x: f32, share: f32, k: f32| {
            let gb = rect(x0 + x + 3.5, strip.top + 4.0, tw * share - 7.0, tab_h);
            if gb.right > gb.left + 2.0 {
                g.fill_tab(gb, TAB_R, 0.0, gfx::rgba(t.accent, 0.10 * k));
                g.stroke_tab(D2D_RECT_F { bottom: gb.bottom - 1.0, ..gb }, TAB_R, 0.0, gfx::rgba(t.accent, k));
            }
        };
        // Let go of, the outline fades out where it was (it went at once). A slot nothing dropped into
        // closes instead (its item's `gone`).
        let slot_id = dragged_id.or(incoming.map(|_| INCOMING));
        if let Some(it) = slot_id.and_then(|id| st.items.iter().find(|it| it.id == id)) {
            st.ghost = Some((it.id, it.x, it.share, None));
        } else if let Some((id, x, share, since)) = st.ghost {
            let since = since.unwrap_or(now);
            let k = 1.0 - now.duration_since(since).as_secs_f32() / GHOST_SECS;
            let closing = id == INCOMING && st.items.iter().any(|it| it.id == INCOMING);
            st.ghost = (k > 0.0 && !closing && crate::motion::enabled()).then_some((id, x, share, Some(since)));
            if st.ghost.is_some() {
                outline(g, x, share, share * k);
                moving = true;
            }
        }
        // Under the rest: the tabs closing, squeezed away by their neighbours, and the slots a dragged one would take.
        for it in &st.items {
            if it.id == INCOMING || Some(it.id) == dragged_id {
                outline(g, it.x, it.share, it.share);
            } else if it.gone && let Some(spec) = &it.spec {
                let body = rect(x0 + it.x + 3.5, strip.top + 4.0, tw * it.share - 7.0, tab_h);
                if body.right > body.left + 2.0 {
                    // It fades ahead of its width, from how it last looked.
                    let k = it.shown * it.share * it.share;
                    g.push_clip(body);
                    if it.front && glassy {
                        // As see-through as it was, into the strip's own (a faded one piles onto it).
                        let (from, to) = (rgb(t.pane), theme::mix(t.sidebar, t.accent, WASH));
                        let at = |a: f32, b: f32| a + (b - a) * k;
                        g.fill_tab_copy(body, TAB_R, 0.0, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { r: at(from.r, to.r), g: at(from.g, to.g), b: at(from.b, to.b), a: at(theme::glass_pane(), theme::glass_card()) });
                    }
                    g.push_fade(k, 1.0, 0.0, 0.0);
                    if it.front && glassy {
                        g.stroke_tab(body, TAB_R, 0.0, rgb(t.divider));
                    } else if it.front {
                        g.fill_tab(body, TAB_R, 0.0, theme::mix(t.sidebar, t.accent, WASH));
                        g.stroke_tab(body, TAB_R, 0.0, rgb(t.divider));
                    } else {
                        g.fill_tab(D2D_RECT_F { bottom: body.bottom - 1.0, ..body }, TAB_R, 0.0, gfx::rgba(t.ink, 0.05));
                    }
                    let closable = closable && (it.front || tw >= CLOSE_FROM);
                    tab_face(g, spec, D2D_RECT_F { right: body.left + tw - 7.0, ..body }, closable, t.text);
                    if closable {
                        g.text(&[0xE8BB], &g.fonts.small_icons, close_box(body.left + tw - 7.0, body).1, rgb(t.label), Align::Center);
                    }
                    g.pop_fade();
                    g.pop_clip();
                }
            }
        }
        let mut shown: Vec<(usize, f32, f32)> = Vec::new();
        for it in st.items.iter().filter(|it| !it.gone && it.id != INCOMING && Some(it.id) != dragged_id) {
            if let Some(k) = tabs.iter().position(|s| s.id == it.id) {
                shown.push((k, x0 + it.x, it.share));
            }
        }
        if let (Some((di, _)), Some(id)) = (drag, dragged_id)
            && let Some(it) = st.items.iter().find(|it| it.id == id)
        {
            // It follows the pointer exactly once it has caught up with it.
            let x = it.x + (drag_x - x0 - it.x) * pin;
            st.held = Some((id, x));
            shown.push((di, x0 + x, it.share));
        }
        let drawn = self.hits.len();
        for &(k, x, share) in &shown {
            let tab = &tabs[k];
            // (Scrolled out of the strip.)
            if x + tw * share <= strip.left || x >= strip.right - plus_w {
                continue;
            }
            let is_dragged = dragged_id == Some(tab.id);
            let body = rect(x + 3.5, strip.top + 4.0, tw * share - 7.0, tab_h);
            // As it is at its full width: one opening shows more and more of it.
            let full = D2D_RECT_F { right: body.left + tw - 7.0, ..body };
            let mut solid = if lifted == Some(tab.id) { LIFTED } else { share };
            if let Some((_, a)) = landing.filter(|l| l.0 == tab.id) {
                solid = a;
            }
            if is_dragged || lifted == Some(tab.id) {
                st.drag_rect = Some(full);
            }
            if body.right <= body.left + 2.0 {
                continue;
            }
            let on = k == front;
            let closable = closable && (on || tw >= CLOSE_FROM);
            let id = Hit::Tab(k as u8);
            if !is_dragged {
                self.hits.add(id, body);
            }
            // The close button: a 22 DIP box (its hover wash) on a hit 28 wide down the tab's height
            // (it was a 16 DIP target, hard to hit).
            let (ccx, cr) = close_box(full.right, body);
            let close_id = Hit::TabClose(k as u8);
            if closable && ccx + 11.0 <= body.right {
                self.hits.add(close_id, rect(ccx - 14.0, body.top + 1.0, 28.0, body.bottom - body.top - 2.0));
            }
            let close_hot = self.hover == Some(close_id);
            let hot = !dragging && (self.hover == Some(id) || close_hot);
            if on {
                if glassy {
                    g.fill_tab_copy(body, TAB_R, TAB_R, gfx::rgba(t.sidebar, theme::glass_card()));
                } else {
                    g.fill_tab(body, TAB_R, TAB_R, rgb(t.sidebar));
                }
                let wash = WASH * self.tab_wash();
                // The wash's share at the strip's foot: the rest fades out in the rows under it (`draw_pane`).
                let h = (body.bottom - body.top).max(1.0);
                let foot = wash * WASH_BELOW / (h + WASH_BELOW);
                if wash > 0.0 {
                    g.fill_tab_vgradient(body, TAB_R, TAB_R, gfx::rgba(t.accent, wash), gfx::rgba(t.accent, foot));
                }
                // The outline, after the wash, blends over the tab (replacing, as the explorer's other lines do, it
                // wiped the wash off its pixels) and takes the wash's tint at the flares, where it meets the card: the
                // light theme's plain divider is lighter than the tinted tab and card.
                let line = theme::mix(t.divider, t.accent, foot);
                let a = if theme::glass() { theme::glass_card() } else { 1.0 };
                let see = |c| windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a, ..c };
                let room = (body.left - strip.left, strip.right - body.right);
                g.stroke_tab_into(body, TAB_R, TAB_R, see(line), see(rgb(t.divider)), room);
                // Lit, the accent over the top, easing down its sides and round the flares a little way into
                // the card (2026-11-16; it stopped above the flares since 2026-11-12).
                if lit > 0.0 {
                    g.stroke_tab_accent(body, TAB_R, TAB_R, gfx::rgba(t.accent, lit * ui::FOCUS_STRENGTH), 0.2, 0.45, 8.0, room);
                }
            } else if hot || is_dragged {
                if is_dragged {
                    ui::shadow(g, body, TAB_R);
                    // The drag card's colour, so it's the same tab off the strip and on it.
                    g.fill_tab(body, TAB_R, 0.0, rgb(theme::raised().popup));
                } else {
                    g.fill_tab(D2D_RECT_F { bottom: body.bottom - 1.0, ..body }, TAB_R, 0.0, gfx::rgba(t.ink, 0.05));
                }
            }
            // A line between tabs that aren't in front (none beside the one in front, a hovered one or a slot).
            let next = want.iter().position(|w| *w == tab.id).and_then(|p| want.get(p + 1)).copied();
            let beside = next.is_some() && (next == tabs.get(front).map(|f| f.id) || next == dragged_id || next == Some(INCOMING));
            if !is_dragged && !on && !hot && !beside {
                crate::ui::hairline(g, rect(x + tw * share, strip.top + 10.0, g.px(), STRIP_H - 11.0), t.divider);
            }
            // The icon, the title (cut short with an ellipsis before the close button), the close button.
            let part = share < 1.0 || solid < 1.0;
            if part {
                g.push_clip(body);
                g.push_fade(solid, 1.0, 0.0, 0.0);
            }
            let room = tab_face(g, tab, full, closable, t.text);
            // A title cut off: its full text for a tooltip.
            if self.hover == Some(id) && g.measure(&wide(&tab.title), &g.fonts.body) > room + 0.5 {
                st.tips.push((k, tab.title.clone()));
            }
            if closable {
                let st = self.state(close_id, true);
                // The subtle buttons' wash, eased in (the nav and command buttons').
                ui::button_frame(g, cr, ui::Kind::Subtle, &st);
                let fg = theme::mix(t.label, t.text, st.hover);
                g.text(&[0xE8BB], &g.fonts.small_icons, cr, fg, Align::Center);
            }
            if part {
                g.pop_fade();
                g.pop_clip();
            }
        }
        g.pop_clip();
        // (Not over the pane beside it, nor the +.)
        self.hits.clip_since(drawn, lane);
        // How each looked, for when it closes.
        for it in &mut st.items {
            if let Some(k) = tabs.iter().position(|s| s.id == it.id) {
                it.spec = Some(tabs[k].clone());
                it.shown = if lifted == Some(it.id) { LIFTED } else { 1.0 };
                it.front = k == front;
            }
        }
        // The +, after the last tab (easing along as tabs come and go).
        let px = (x0 + end).min(strip.right - plus_w);
        st.area = Some((strip, tw_target));
        self.nav_button(g, rect(px + 4.0, strip.top + 5.0, 26.0, STRIP_H - 9.0), Hit::TabNew, 0xE710, true, false);
        (strip.bottom, moving)
    }

    /// The wheel over the tabs scrolls them when there are more than fit.
    pub(super) fn tabs_wheel(&mut self, delta: f32) {
        let st = &mut self.explorer.strip;
        let to = (st.scroll.target() - delta / 120.0 * st.pitch * 2.0).clamp(0.0, st.scroll_max);
        if to != st.scroll.target() {
            st.scroll.set(to, Instant::now());
            self.invalidate();
        }
    }

    /// A press on a tab at (x, y): moving on drags it.
    pub(super) fn strip_press(&mut self, i: usize, x: f32, y: f32) {
        let r = self.hits.rect_of(Hit::Tab(i as u8));
        let left = r.map_or(x, |r| r.left);
        self.explorer.strip.drag = Some(TabDrag { idx: i, start_x: x, x, grab: x - left, active: false, insert: i, start_y: y, y, in_band: true, on_tile: false });
    }

    /// The explorer's tab dragged anywhere (app/panes.rs): up or down off the strip too.
    pub(super) fn strip_drag_move_xy(&mut self, x: f32, y: f32) {
        let Some(d) = self.explorer.strip.drag.as_mut() else { return };
        d.x = x;
        d.y = y;
        if !d.active && ((x - d.start_x).abs() > DRAG_START || (y - d.start_y).abs() > DRAG_START) {
            d.active = true;
        }
        if d.active {
            self.invalidate();
        }
    }

    /// Let go: a dragged tab's move (from, to), or None when it wasn't a drag.
    pub(super) fn strip_release(&mut self) -> Option<(usize, usize)> {
        let st = &mut self.explorer.strip;
        let d = st.drag.take()?;
        if !d.active {
            return None;
        }
        st.animate();
        self.invalidate();
        Some((d.idx, d.insert))
    }

    pub(super) fn strip_tip(&self, i: usize) -> Option<String> {
        self.explorer.strip.tips.iter().find(|(k, _)| *k == i).map(|(_, t)| t.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(st: &TabStrip) -> Vec<(u64, bool)> {
        st.items.iter().map(|it| (it.id, it.gone)).collect()
    }

    #[test]
    fn a_closed_tab_stays_between_its_neighbours() {
        let now = Instant::now();
        let mut st = TabStrip::default();
        st.arrange(&[1, 2, 3], 100.0, None, false, now);
        st.arrange(&[1, 3], 100.0, None, true, now);
        assert_eq!(ids(&st), [(1, false), (2, true), (3, false)]);
        // Nothing has jumped, and once it's over only the two are left.
        assert_eq!(st.items[2].off.value(now), 0.0);
        let later = now + Duration::from_secs(2);
        st.arrange(&[1, 3], 100.0, None, true, later);
        assert_eq!(ids(&st), [(1, false), (3, false)]);
    }

    #[test]
    fn more_tabs_than_fit_scroll_to_the_one_in_front() {
        let now = Instant::now();
        let mut st = TabStrip::default();
        // Ten 100 wide in 450: the last one's right edge at the end of the room, the first at its start.
        assert_eq!(st.scroll_row((10, 9), 10, 450.0, 100.0, 0.0, false, now), 550.0);
        assert_eq!(st.scroll_row((1, 0), 10, 450.0, 100.0, 0.0, false, now), 0.0);
        // Scrolled away from it by the wheel, it stays there.
        st.scroll.jump(300.0);
        assert_eq!(st.scroll_row((1, 0), 10, 450.0, 100.0, 0.0, false, now), 300.0);
        // One in view already doesn't move the row, and with room for all there's nothing to scroll.
        assert_eq!(st.scroll_row((5, 4), 10, 450.0, 100.0, 0.0, false, now), 300.0);
        assert_eq!(st.scroll_row((5, 4), 4, 450.0, 100.0, 0.0, false, now), 0.0);
    }

    #[test]
    fn a_moved_tab_starts_from_where_it_was() {
        let now = Instant::now();
        let mut st = TabStrip::default();
        st.arrange(&[1, 2, 3], 100.0, None, false, now);
        st.arrange(&[2, 3, 1], 100.0, None, true, now);
        assert_eq!(st.items.iter().map(|it| it.off.value(now)).collect::<Vec<_>>(), [100.0, 100.0, -200.0]);
    }

    #[test]
    fn a_dropped_tab_takes_the_slot_open_for_it() {
        let now = Instant::now();
        let mut st = TabStrip::default();
        st.arrange(&[1, 2], 100.0, None, false, now);
        st.arrange(&[1, INCOMING, 2], 100.0, None, true, now);
        let later = now + Duration::from_millis(150);
        let open = st.items[1].w.value(later);
        st.arrange(&[1, 7, 2], 100.0, Some(7), true, later);
        assert_eq!(ids(&st), [(1, false), (7, false), (2, false)]);
        assert!(open > 0.3 && (st.items[1].w.value(later) - open).abs() < 0.01);
    }
}
