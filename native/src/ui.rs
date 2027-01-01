//! The custom-drawn widget toolkit, immediate mode: each frame draws widgets straight from app state and
//! records where each one is ([`Hits`]); input messages hit-test against the last frame's list, so a fast
//! press-and-release between two frames is never lost. A little state is retained per widget id: hover fades
//! ([`Fades`]) and the tooltip timer.
//!
//! Looks and moves like VEIL's screenshot app (and VEIL Transient before it), in Looker's red (theme.rs):
//! - Buttons are boxes: a neutral grey fill with a divider hairline at rest; on hover the hover fill and the
//!   outline warming to the accent; solid accent while pressed; a toggle that's on is an accent-tinted fill with an accent
//!   outline. Radii: 2.5 rows, 4 menu highlights, 5 buttons, fields and tooltips, 8 menus, 10 cards and dialogs.
//! - One motion rule (motion.rs): hover washes come on at once and fade out; switches, panels, menus (fade and
//!   grow from 94 % about the corner they hang from), dialogs and cards (from 96 %) ease over 250 ms (`motion::POPUP`).

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;

use crate::gfx::{Align, Gfx, rect, rgb, rgba};
use crate::motion::{self, EASE, Ease};
use crate::textedit::TextEdit;
use crate::theme::{self, Theme, mix};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn contains(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// `c` at `a` times its own opacity.
/// How much of a menu row that can't be used shows.
const DISABLED_INK: f32 = 0.4;

fn faded(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

/// A rect grown by `d` on every side.
pub fn grow(r: D2D_RECT_F, d: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left - d, top: r.top - d, right: r.right + d, bottom: r.bottom + d }
}

// --- Panels ------------------------------------------------------------------------------------------

/// A panel sliding in or out (the cards, the strip): 0 = hidden, 1 = shown, on the one curve.
/// Looker View's panels' slide (`Slide::gentle`), against the app's 190 ms.
pub const GENTLE_SECS: f32 = 0.32;

pub struct Slide {
    e: Ease<1>,
    /// The frame it was last drawn for, while it moves (`step`): everything in a frame sees it in one place, however
    /// long the frame takes to draw.
    at: Option<Instant>,
}

impl Slide {
    pub fn new(shown: bool) -> Slide {
        Slide { e: Ease::at([shown as u8 as f32]), at: None }
    }

    fn now(&self) -> Instant {
        self.at.unwrap_or_else(Instant::now)
    }

    /// A frame is about to be drawn: the panel moves on to where it is in it. After a frame that took too long it
    /// carries on from where it was seen (`Ease::frame`).
    pub fn step(&mut self) {
        let now = Instant::now();
        self.e.frame(self.at, now);
        self.at = Some(now);
    }

    /// How far in the panel is, as last drawn.
    pub fn value(&self) -> f32 {
        self.e.value(self.now())[0]
    }

    /// Where it is going.
    pub fn shown(&self) -> bool {
        self.e.target()[0] > 0.5
    }

    pub fn moving(&self) -> bool {
        self.e.moving(self.now())
    }

    /// Slides from wherever it is now (a toggle mid-slide turns it round).
    pub fn animate(&mut self, shown: bool) {
        self.e.set([shown as u8 as f32], self.now());
    }

    /// Jumps there (the launch, the landing page), keeping its pace.
    pub fn snap(&mut self, shown: bool) {
        self.e.jump([shown as u8 as f32]);
    }

    /// Slower and softer: Looker View's panels ("a tad slower and less snappy").
    pub fn gentle(&mut self) {
        let shown = self.e.target();
        self.e = Ease::at(shown).over(GENTLE_SECS).soft();
    }

    /// True once, on the first call after the slide has run its course.
    pub fn settle(&mut self) -> bool {
        let landed = self.e.settle(self.now());
        if !self.e.moving(self.now()) {
            self.at = None; // at rest: the next slide starts when it's asked for
        }
        landed
    }
}

// --- Hit regions -------------------------------------------------------------------------------------

/// Where each interactive thing was drawn last frame, in draw order (later = on top).
pub struct Hits<T> {
    items: Vec<(T, D2D_RECT_F)>,
}

impl<T: Copy + PartialEq> Hits<T> {
    pub fn new() -> Self {
        Hits { items: Vec::new() }
    }
    pub fn clear(&mut self) {
        self.items.clear();
    }
    pub fn add(&mut self, id: T, r: D2D_RECT_F) {
        self.items.push((id, r));
    }
    pub fn at(&self, x: f32, y: f32) -> Option<T> {
        self.items.iter().rev().find(|(_, r)| contains(r, x, y)).map(|(id, _)| *id)
    }
    /// Everything drawn, bottom first.
    pub fn items(&self) -> &[(T, D2D_RECT_F)] {
        &self.items
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    /// Drops the hits added since there were `n` (something drawn that can't be pressed: a view fading out).
    /// Adds `id` under everything added since there were `at` (so those win where they overlap).
    pub fn insert(&mut self, at: usize, id: T, r: D2D_RECT_F) {
        self.items.insert(at.min(self.items.len()), (id, r));
    }
    pub fn truncate(&mut self, n: usize) {
        self.items.truncate(n);
    }
    /// The hits added since there were `start` cut to `r` (a scrolled region's view): what scrolled out of it
    /// can't be pressed over what's beside it.
    pub fn clip_since(&mut self, start: usize, r: D2D_RECT_F) {
        let start = start.min(self.items.len());
        let mut kept = self.items.split_off(start);
        kept.retain_mut(|(_, h)| {
            *h = D2D_RECT_F { left: h.left.max(r.left), top: h.top.max(r.top), right: h.right.min(r.right), bottom: h.bottom.min(r.bottom) };
            h.right > h.left && h.bottom > h.top
        });
        self.items.extend(kept);
    }
    pub fn rect_of(&self, id: T) -> Option<D2D_RECT_F> {
        self.items.iter().rev().find(|(i, _)| *i == id).map(|(_, r)| *r)
    }
    /// Renames the hits drawn (what was drawn changed meaning before the next frame: a column took the keys).
    pub fn remap(&mut self, f: impl Fn(T) -> T) {
        for (id, _) in &mut self.items {
            *id = f(*id);
        }
    }
}

// --- Fades -------------------------------------------------------------------------------------------

/// Per-id 0..1 values eased toward a target, and whether any is still moving.
pub struct Fades<T> {
    map: HashMap<T, Ease<1>>,
    pub moving: bool,
    /// While set, `hover` drops to 0 at once instead of fading out (the explorer's highlights).
    pub instant_out: bool,
}

impl<T: Copy + Eq + Hash> Fades<T> {
    pub fn new() -> Self {
        Fades { map: HashMap::new(), moving: false, instant_out: false }
    }

    /// Call once per frame before drawing.
    pub fn begin(&mut self) {
        self.moving = false;
    }

    /// Eased both ways (a switch's knob, an edge fade). A new id starts at its target.
    pub fn get(&mut self, id: T, on: bool) -> f32 {
        self.get_over(id, on, crate::motion::EASE)
    }

    /// The same over `secs` (the sidebar sliding with browse mode, at the explorer edge's pace).
    pub fn get_over(&mut self, id: T, on: bool, secs: f32) -> f32 {
        let target = on as u8 as f32;
        let now = Instant::now();
        let e = self.map.entry(id).or_insert_with(|| Ease::at([target]).over(secs));
        e.set([target], now);
        if e.moving(now) {
            self.moving = true;
        }
        e.value(now)[0]
    }

    /// On at once, easing out once it isn't (whatever `instant_out` says).
    pub fn instant_in(&mut self, id: T, on: bool) -> f32 {
        if on {
            self.map.insert(id, Ease::at([1.0]));
            return 1.0;
        }
        self.get(id, false)
    }

    /// A hover highlight: on at once, fading back out once it isn't.
    pub fn hover(&mut self, id: T, on: bool) -> f32 {
        if on || self.instant_out {
            self.map.insert(id, Ease::at([on as u8 as f32]));
            return on as u8 as f32;
        }
        self.get(id, false)
    }
}

// --- Buttons -----------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Tonal: a light fill of the text's colour, no outline (the controls audit).
    Standard,
    /// Primary: solid accent, white content: the one thing to press (Save, a dialog's action).
    Accent,
    /// The primary button where it deletes something or can't be taken back: solid red (`theme::danger`).
    Danger,
    /// A toggle: tonal while off, the accent tint (`on_fill`) while on.
    Toggle(bool),
    /// Ghost: no fill until hovered (icon buttons, a card's close button, the command row).
    Subtle,
}

#[derive(Clone, Copy)]
pub struct State {
    pub hover: f32,
    pub pressed: bool,
    pub enabled: bool,
}

impl State {
    pub const IDLE: State = State { hover: 0.0, pressed: false, enabled: true };
}

// Every control's colours (the controls audit): no outlines. A control is the text's colour (the
// theme's `ink`; Midnight a mid blue, so its fills stay navy) laid over whatever it sits on, a step stronger for
// hover and again for pressed; "on" is the accent tint; outlines are left for the keyboard's focus and cursor.

/// The ink controls are made of.
pub fn control_ink(t: &Theme) -> u32 {
    if t.dark && theme::id() == theme::ThemeId::Midnight { MIDNIGHT_INK } else { t.ink }
}
const MIDNIGHT_INK: u32 = 0x96AFFF;

/// A tonal control's ink at rest, hovered and pressed (dark themes, light themes, Midnight's blue).
const CONTROL_DARK: [f32; 3] = [0.11, 0.17, 0.23];
const CONTROL_LIGHT: [f32; 3] = [0.09, 0.14, 0.19];
const CONTROL_MIDNIGHT: [f32; 3] = [0.14, 0.21, 0.28];
/// A text box at rest: the ink over what it sits on, flat, and what hover adds (2026-12-24, "Lift": picked from
/// mockups; it was a black well with an accent ring). Clicked into, it rises: `lift`.
const FIELD_REST: f32 = 0.07;
const FIELD_MIDNIGHT: f32 = 0.10;
const FIELD_HOVER: f32 = 0.04;
/// A lifted box's fill on the dark themes: the popups' grey with this much ink (the light ones': white).
const LIFT_FILL: f32 = 0.075;
/// Its edge, and its lit top edge on the dark themes.
const LIFT_EDGE: f32 = 0.12;
const LIFT_TOP: f32 = 0.24;
/// A selection's corners in a text box (5 was too round).
pub const SELECT_R: f32 = 2.5;
/// A switch's or slider's track while off.
const TRACK_DARK: f32 = 0.30;
const TRACK_LIGHT: f32 = 0.32;
const TRACK_MIDNIGHT: f32 = 0.42;
/// "On": the accent at this opacity (dark, light).
pub const ON_DARK: f32 = 0.40;
pub const ON_LIGHT: f32 = 0.20;
/// A disabled control's content, and its fill as a share of the resting one.
const DISABLED_TEXT: f32 = 0.4;
const DISABLED_FILL: f32 = 0.6;

fn control_steps(t: &Theme) -> [f32; 3] {
    if !t.dark {
        CONTROL_LIGHT
    } else if control_ink(t) == MIDNIGHT_INK {
        CONTROL_MIDNIGHT
    } else {
        CONTROL_DARK
    }
}

/// A tonal control's fill at `step`: 0 at rest, 1 hovered, 2 pressed (eased between).
pub fn control_fill_at(t: &Theme, step: f32) -> D2D1_COLOR_F {
    let c = control_steps(t);
    let a = if step <= 1.0 { c[0] + (c[1] - c[0]) * step.max(0.0) } else { c[1] + (c[2] - c[1]) * (step - 1.0).min(1.0) };
    rgba(control_ink(t), a)
}

/// The wash a ghost control or a row gets over what's under it: `step` as `control_fill_at`'s, 0 = nothing.
pub fn ghost_fill(t: &Theme, step: f32) -> D2D1_COLOR_F {
    let c = control_steps(t);
    let a = if step <= 1.0 { c[1] * step.max(0.0) } else { c[1] + (c[2] - c[1]) * (step - 1.0).min(1.0) };
    rgba(control_ink(t), a)
}

/// The accent tint of something that's on (a toggle, a group's button, a menu's current item).
pub fn on_fill(t: &Theme) -> D2D1_COLOR_F {
    rgba(t.accent, if t.dark { ON_DARK } else { ON_LIGHT })
}

/// Where you are in a list of pages (Settings' sections, a preset, a segment of two): the ink, firmer than a hover, so
/// the accent is left for what's switched on.
pub fn current_fill(t: &Theme) -> D2D1_COLOR_F {
    rgba(control_ink(t), if t.dark { 0.17 } else { 0.13 })
}

/// The text and icons on `on_fill`: the accent, lighter on the dark themes, deeper on the light ones.
pub fn on_ink(t: &Theme) -> D2D1_COLOR_F {
    rgb(on_ink_u32(t))
}

pub fn on_ink_u32(t: &Theme) -> u32 {
    let (k, to, on) = if t.dark { (0.6, 0xFFFFFF, ON_DARK) } else { (0.35, 0x000000, ON_LIGHT) };
    theme::reading(theme::mix_u32(t.accent, to, k), to, &[t.popup, t.sidebar, t.content].map(|bg| theme::mix_u32(bg, t.accent, on)))
}

/// A text box's fill at rest, `hover` 0..1.
pub fn field_fill(t: &Theme, hover: f32) -> D2D1_COLOR_F {
    let rest = if control_ink(t) == MIDNIGHT_INK { FIELD_MIDNIGHT } else { FIELD_REST };
    rgba(control_ink(t), rest + FIELD_HOVER * hover)
}

/// A text box with the keys, `k` of the way up (0: nothing): lighter than everything round it, a thin edge lit along the
/// top, and a shadow that grows and drops as it rises. It never changes size, so its text stays sharp.
pub fn lift(g: &Gfx, r: D2D_RECT_F, radius: f32, t: &Theme, k: f32) {
    let k = k.clamp(0.0, 1.0);
    if k <= 0.0 {
        return;
    }
    // Behind the fill by the square, or the box would darken before it lightens.
    g.lift_shadow(r, radius, k * k * if t.dark { 1.0 } else { 0.4 }, k);
    let fill = if t.dark { mix(t.popup, control_ink(t), LIFT_FILL) } else { rgb(0xFFFFFF) };
    g.fill_round(r, radius, faded(fill, k));
    let top = if t.dark { LIFT_TOP } else { LIFT_EDGE };
    g.outline_round_down(r, radius, rgba(t.ink, top * k), rgba(t.ink, LIFT_EDGE * k), g.px());
}

/// The caret in a text box: the accent, light enough to see on the dark themes.
fn caret_ink(t: &Theme, alpha: f32) -> D2D1_COLOR_F {
    faded(if t.dark { mix(t.accent, 0xFFFFFF, 0.5) } else { rgb(t.accent) }, alpha)
}

thread_local! {
    /// When the last box to start rising or settling is done (`TextField::draw_box`).
    static LIFTING: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// A text box is rising or settling: the window keeps drawing frames.
pub fn lift_moving() -> bool {
    LIFTING.with(|l| l.get()).is_some_and(|until| Instant::now() < until)
}

/// A switch's or slider's track while off, `hover` 0..1.
pub fn track_fill(t: &Theme, hover: f32) -> D2D1_COLOR_F {
    let a = if !t.dark { TRACK_LIGHT } else if control_ink(t) == MIDNIGHT_INK { TRACK_MIDNIGHT } else { TRACK_DARK };
    rgba(control_ink(t), a + 0.1 * hover)
}

/// A disabled control's content colour.
pub fn disabled_text(t: &Theme) -> D2D1_COLOR_F {
    rgba(t.text, DISABLED_TEXT)
}

/// The accent round a box: a keybind waiting for its key, the explorer's search while it filters without the keys.
pub fn field_ring(g: &Gfx, r: D2D_RECT_F, radius: f32, k: f32) {
    if k > 0.0 {
        let w = 1.5;
        let inner = rect(r.left + w / 2.0, r.top + w / 2.0, r.right - r.left - w, r.bottom - r.top - w);
        g.outline_round(inner, radius - w / 2.0, rgba(theme::t().accent, k), w);
    }
}

/// Every control's corner radius: buttons, groups, the focus ring round a button, text boxes (the explorer's filter
/// and path too), drop-downs, steppers and the welcome's buttons. Was 5 (6; 2026-12-21: 8, and
/// `R_SMALL` 6, so their continuous corners show). The others: `R_SMALL`
/// for rows and what sits inside a control, `R_SURFACE` for what floats (cards, menus, dialogs, toasts).
pub const CONTROL_R: f32 = 8.0;
pub const R_SMALL: f32 = 6.0;
/// A 16 DIP square's: tick boxes and swatches (any more and they'd be circles).
pub const R_TICK: f32 = 4.0;
pub const R_SURFACE: f32 = 10.0;

/// Draws a button's frame in `r` and returns its content colour.
pub fn button_frame(g: &Gfx, r: D2D_RECT_F, kind: Kind, s: &State) -> D2D1_COLOR_F {
    frame(g, r, CONTROL_R, kind, s)
}

/// `button_frame` for a button inside a bar of its own: a corner of `R_SMALL`, and the bar's is that plus the room round
/// its buttons, so the two curves run side by side.
pub fn bar_button(g: &Gfx, r: D2D_RECT_F, kind: Kind, s: &State) -> D2D1_COLOR_F {
    frame(g, r, R_SMALL, kind, s)
}

/// `r` on whole device pixels, so a control's edge stays crisp (a switch at a half pixel blurred over two).
fn snapped(g: &Gfx, r: D2D_RECT_F) -> D2D_RECT_F {
    let (l, t) = (g.snap(r.left), g.snap(r.top));
    rect(l, t, r.right - r.left, r.bottom - r.top)
}

/// Settings' buttons: the same tonal button as everywhere (it had a fill of its own until the controls audit).
pub fn field_button_frame(g: &Gfx, r: D2D_RECT_F, kind: Kind, s: &State) -> D2D1_COLOR_F {
    button_frame(g, r, kind, s)
}

/// How opaque a button's fill is over in-window acrylic (the photo toolbar's), and the blur
/// under it in DIPs (the explorer's floating bars' 6).
pub const ACRYLIC_FILL: f32 = 0.7;

/// The fill and line colours of a button over in-window acrylic: brighter than a button in
/// every theme, and more opaque (`ACRYLIC_FILL`), so they stand off the photo; the line a little darker (the
/// capsules' edge).
pub fn acrylic_colours(t: &theme::Theme) -> (u32, u32) {
    if t.dark {
        let fill = theme::mix_u32(t.button, 0xFFFFFF, 0.16);
        (fill, theme::mix_u32(fill, 0x000000, 0.4))
    } else {
        (theme::mix_u32(t.button, 0xFFFFFF, 0.9), t.divider)
    }
}
pub const ACRYLIC_BLUR: f32 = 6.0;

/// `button_frame` over in-window acrylic (`Gfx::frost` already drawn under it): a tonal button or a toggle that's
/// off fills see-through (`ACRYLIC_FILL`), so the blur shows, with the ghost wash over it as the pointer comes.
pub fn acrylic_frame(g: &Gfx, r: D2D_RECT_F, kind: Kind, s: &State) -> D2D1_COLOR_F {
    if !matches!(kind, Kind::Standard | Kind::Toggle(false)) {
        return button_frame(g, r, kind, s);
    }
    let t = theme::t();
    let k = if s.enabled { 1.0 } else { 0.45 };
    acrylic_fill(g, r, faded(rgb(acrylic_colours(t).0), ACRYLIC_FILL * k));
    button_frame(g, r, Kind::Subtle, s)
}

/// A box's fill over in-window acrylic.
pub fn acrylic_fill(g: &Gfx, r: D2D_RECT_F, c: D2D1_COLOR_F) {
    g.fill_round(r, CONTROL_R, c);
}

/// A tonal button or toggle that's off with no fill until the pointer is on it: the ghost button (the video bar's).
pub fn quiet_frame(g: &Gfx, r: D2D_RECT_F, kind: Kind, s: &State) -> D2D1_COLOR_F {
    let kind = if matches!(kind, Kind::Standard | Kind::Toggle(false)) { Kind::Subtle } else { kind };
    button_frame(g, r, kind, s)
}

/// `button_frame` with a radius of its own (the theme chips).
pub fn frame(g: &Gfx, r: D2D_RECT_F, radius: f32, kind: Kind, s: &State) -> D2D1_COLOR_F {
    let t = theme::t();
    if !s.enabled {
        // Disabled: a faint tonal box (a primary one too: a faded accent went muddy) and dim content.
        if kind != Kind::Subtle {
            let c = control_fill_at(t, 0.0);
            g.fill_round(r, radius, D2D1_COLOR_F { a: c.a * DISABLED_FILL, ..c });
        }
        return disabled_text(t);
    }
    let step = if s.pressed { 2.0 } else { s.hover };
    match kind {
        Kind::Accent | Kind::Danger => {
            let (fill, ink) = if kind == Kind::Danger { theme::danger() } else { (t.accent, t.on_accent) };
            let c = if s.pressed { mix(fill, 0x000000, 0.16) } else { mix(fill, 0xFFFFFF, 0.14 * s.hover) };
            g.fill_round(r, radius, c);
            rgb(ink)
        }
        Kind::Subtle => {
            if step > 0.0 {
                g.fill_round(r, radius, ghost_fill(t, step));
            }
            rgb(t.text)
        }
        Kind::Toggle(true) => {
            g.fill_round(r, radius, on_fill(t));
            if step > 0.0 {
                g.fill_round(r, radius, rgba(control_ink(t), 0.07 * step));
            }
            on_ink(t)
        }
        Kind::Standard | Kind::Toggle(false) => {
            g.fill_round(r, radius, control_fill_at(t, step));
            rgb(t.text)
        }
    }
}

// A row of buttons joined into one box (the toolbar's zoom control, the edit panel's aspects): `group_frame` fills
// the track, `segment` draws each button's hover, pressed or on state inside it (clipped to the button, so only
// the box's ends are round). No outlines or hairlines between them (the controls audit).

/// `acrylic`: over in-window acrylic (`Gfx::frost`), the fill see-through (`ACRYLIC_FILL`). `segs` is unused now
/// (the hairlines between the buttons are gone) but kept for the callers' layout.
pub fn group_frame(g: &Gfx, b: D2D_RECT_F, _segs: &[(D2D_RECT_F, bool)], enabled: bool, acrylic: bool) {
    let t = theme::t();
    let k = if enabled { 1.0 } else { DISABLED_FILL };
    if acrylic {
        acrylic_fill(g, b, faded(rgb(acrylic_colours(t).0), ACRYLIC_FILL * k));
    } else {
        let c = control_fill_at(t, 0.0);
        g.fill_round(b, CONTROL_R, D2D1_COLOR_F { a: c.a * k, ..c });
    }
}

/// How far a joined box's buttons' fills sit in from its top and bottom (its ends leave the same room round them:
/// the toolbar's `CAPSULE_PAD`).
const SEGMENT_INSET: f32 = 3.0;

/// One button of a joined box `b`; returns its content colour. Its hover, pressed and on fills are a rounded box of
/// their own, the button's whole width and `SEGMENT_INSET` in from the box's top and bottom: bare buttons inside one
/// capsule, each icon centred in its fill.
pub fn segment(g: &Gfx, b: D2D_RECT_F, r: D2D_RECT_F, on: bool, s: &State, _acrylic: bool) -> D2D1_COLOR_F {
    let t = theme::t();
    if !s.enabled {
        return disabled_text(t);
    }
    let step = if s.pressed { 2.0 } else { s.hover };
    let i = SEGMENT_INSET;
    let f = D2D_RECT_F { left: r.left, top: b.top + i, right: r.right, bottom: b.bottom - i };
    // The box's corner less the room round the button, so the two curves run side by side.
    let radius = CONTROL_R - SEGMENT_INSET;
    if on {
        g.fill_round(f, radius, on_fill(t));
    }
    if step > 0.0 {
        g.fill_round(f, radius, rgba(control_ink(t), if on { 0.07 * step } else { ghost_fill(t, step).a * 0.8 }));
    }
    if on { on_ink(t) } else { rgb(t.text) }
}

/// Was the joined box's outline and hairlines: nothing now (kept so its callers needn't change).
pub fn group_edges(_g: &Gfx, _b: D2D_RECT_F, _segs: &[(D2D_RECT_F, bool, f32)], _enabled: bool, _acrylic: bool) {}

/// A stepper's − and + buttons in its box `b` (square, 2 in from its ends).
pub fn stepper_buttons(b: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
    let s = b.bottom - b.top - 4.0;
    (rect(b.left + 2.0, b.top + 2.0, s, s), rect(b.right - 2.0 - s, b.top + 2.0, s, s))
}

/// A stepper (VEIL Transient's, without its box since 2026-12-24): − at the left, + at the right and `value` between them. `on` says
/// which buttons can be pressed (the other greyed), `hot` each one's hover wash (0..1).
pub fn stepper(g: &Gfx, b: D2D_RECT_F, value: &str, on: [bool; 2], hot: [f32; 2]) {
    let t = theme::t();
    let (minus, plus) = stepper_buttons(b);
    for (k, r, glyph) in [(0, minus, 0xE738u16), (1, plus, 0xE710)] {
        if on[k] && hot[k] > 0.0 {
            g.fill_round(r, R_SMALL, ghost_fill(t, hot[k]));
        }
        g.text(&[glyph], &g.fonts.caption_icons, r, if on[k] { rgb(t.text) } else { disabled_text(t) }, Align::Center);
    }
    g.text_tabular(&wide(value), &g.fonts.body, rect(minus.right, b.top, plus.left - minus.right, b.bottom - b.top), rgb(t.text), Align::Center);
}

/// A hairline just inside `r`.
pub fn stroke(g: &Gfx, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F) {
    g.outline_round(r, radius, c, g.px());
}

/// The wash behind a text link (a breadcrumb, a path): the ghost button's.
pub fn link_fill(g: &Gfx, r: D2D_RECT_F, hover: f32, pressed: bool) {
    let step = if pressed { 2.0 } else { hover };
    if step > 0.0 {
        g.fill_round(r, R_SMALL, ghost_fill(theme::t(), step));
    }
}

/// The breadcrumb row's empty space hovered (`h`): a click there edits the path, so the whole row lights, fainter
/// than a crumb's hover. The last crumb lights with it, drawn over this.
pub fn crumb_area_frame(g: &Gfx, r: D2D_RECT_F, h: f32) {
    if h > 0.0 {
        g.fill_round(r, CONTROL_R, ghost_fill(theme::t(), 0.5 * h));
    }
}

/// A crumb's states: pressed and hovered, the ghost button's; `on` (its popup is open), the accent tint. Returns
/// the text colour.
pub fn crumb_frame(g: &Gfx, r: D2D_RECT_F, s: &State, on: bool, idle_text: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let t = theme::t();
    // (A chevron's is small: at the crumbs' radius it was a circle.)
    let radius = if r.right - r.left <= 16.0 { R_SMALL } else { CONTROL_R };
    if on {
        g.fill_round(r, radius, on_fill(t));
        return on_ink(t);
    }
    let step = if s.pressed { 2.0 } else { s.hover };
    if step > 0.0 {
        g.fill_round(r, radius, ghost_fill(t, step));
    }
    let k = s.hover.max(if s.pressed { 1.0 } else { 0.0 });
    let to = rgb(t.text);
    D2D1_COLOR_F { r: idle_text.r + (to.r - idle_text.r) * k, g: idle_text.g + (to.g - idle_text.g) * k, b: idle_text.b + (to.b - idle_text.b) * k, a: 1.0 }
}

/// A link's text colour: the label colour, warming to the text colour with the hover.
pub fn link_color(hover: f32) -> D2D1_COLOR_F {
    let t = theme::t();
    mix(t.label, t.text, hover)
}

pub fn label(g: &Gfx, text: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, fg: D2D1_COLOR_F, align: Align) {
    g.text(&wide(text), fmt, r, fg, align);
}

/// An UPPERCASE section heading, in the label colour.
pub fn section(g: &Gfx, text: &str, r: D2D_RECT_F) {
    g.text(&wide(&text.to_uppercase()), &g.fonts.overline, r, rgb(theme::t().label), Align::Left);
}

/// The one soft shadow under everything that floats: menus, dialogs, toasts, the video bar and every panel
/// (the panels too, and a touch blurrier: five steps out to 5 DIPs, was three to 3, as dark in all).
pub fn shadow(g: &Gfx, r: D2D_RECT_F, radius: f32) {
    shadow_faded(g, r, radius, 1.0);
}

/// [`shadow`] at an opacity, for surfaces that fade in and out: a real blur of the shape (`Gfx::soft_shadow`;
/// 2026-11-11, the stepped rings were as dark into the corners as along the edges), or on a surface too small for
/// its corners, the stepped rings.
pub fn shadow_faded(g: &Gfx, r: D2D_RECT_F, radius: f32, opacity: f32) {
    if g.soft_shadow(r, radius, opacity) {
        return;
    }
    for (d, a) in [(5.0, 0.02), (4.0, 0.03), (3.0, 0.04), (2.0, 0.05), (1.0, 0.06)] {
        let s = D2D_RECT_F { left: r.left - d, top: r.top - d + 2.0, right: r.right + d, bottom: r.bottom + d + 2.0 };
        g.fill_round(s, radius + d, rgba(0x000000, a * opacity));
    }
}

/// The shadow of the popups that dim the window (Settings, dialogs, the command palette): [`shadow`] with a deep one
/// under it (stronger), lighter on the light themes, where all of it shows.
pub fn modal_shadow(g: &Gfx, r: D2D_RECT_F, radius: f32) {
    modal_shadow_faded(g, r, radius, 1.0);
}

/// [`modal_shadow`] at an opacity.
pub fn modal_shadow_faded(g: &Gfx, r: D2D_RECT_F, radius: f32, opacity: f32) {
    g.deep_shadow(r, radius, opacity * if theme::t().dark { 1.0 } else { 0.45 });
    shadow_faded(g, r, radius, opacity);
}

/// The corners of the popups that dim the window: continuous, as Apple's (`squircle.rs`; the command palette's
/// first, then all of them).
pub const MODAL_R: f32 = 16.0;

/// One of those popups' card: its shadow, its fill and a hairline inside its edge.
pub fn modal_card(g: &Gfx, r: D2D_RECT_F, fill: u32, edge: u32) {
    modal_shadow(g, r, MODAL_R);
    modal_face(g, r, fill, edge);
}

/// [`modal_card`] without the shadow.
pub fn modal_face(g: &Gfx, r: D2D_RECT_F, fill: u32, edge: u32) {
    g.fill_round(r, MODAL_R, rgb(edge));
    g.fill_round(grow(r, -g.px()), MODAL_R - g.px(), rgb(fill));
}

/// The keyboard focus: a 1.5 DIP ring in the signal colour just outside the control.
pub fn focus_ring(g: &Gfx, r: D2D_RECT_F, radius: f32) {
    // 1.5 DIPs, 2 out (was 2 and 3: large and thick).
    g.outline_round(grow(r, 2.0), radius + 2.0, rgb(theme::t().signal), 1.5);
}

/// Every scrollbar's width: what the explorer's grew to on hover, now always.
pub const SCROLL_W: f32 = 8.0;

/// A scroll region's thumb (`r` is its full size), lit by `lit` (0 to 1): brighter while the pointer is over its
/// scrollbar or it's held, as a button's hover. `Fades::hover` eases it out.
pub fn scroll_thumb(g: &Gfx, r: D2D_RECT_F, lit: f32) {
    let t = theme::t();
    // Ink, so it reads the same on the cards, the page and the Settings card (brighter).
    let c = rgba(t.ink, 0.3 + 0.25 * lit.clamp(0.0, 1.0));
    g.fill_round(r, (r.right - r.left).min(r.bottom - r.top) / 2.0, c);
}

/// How wide every resize edge is to grab (was 8 to 12, too fiddly). A card's edge keeps 4 of it
/// inside the card (clear of its scrollbar) and the rest out in the gap beside it; an edge between two panes is
/// centred on it.
pub const GRIP: f32 = 16.0;
/// A card's edge grip: `GRIP` wide, 4 DIPs inside the card at `x` and the rest outside, `out` = +1 to the right.
pub fn card_grip(x: f32, top: f32, bottom: f32, out: f32) -> D2D_RECT_F {
    let left = if out > 0.0 { x - 4.0 } else { x + 4.0 - GRIP };
    D2D_RECT_F { left, top, right: left + GRIP, bottom }
}

/// A card's resize edge: an ink line on hover, the accent while it's dragged.
pub fn grip_line(g: &Gfx, r: D2D_RECT_F, hover: f32, dragging: bool) {
    let t = theme::t();
    let c = if dragging { rgb(t.accent) } else { rgba(t.ink, 0.45 * hover) };
    if c.a > 0.0 {
        g.fill_round(r, 1.0, c);
    }
}

/// A card's resize edge (its left or right side): as `grip_line`, but along the card's border, round its corners
/// and a little way along the top and bottom, fading from before each corner to the ends as the tab in front's
/// accent does.
pub fn card_edge(g: &Gfx, card: D2D_RECT_F, right: bool, hover: f32, dragging: bool) {
    let t = theme::t();
    let c = if dragging { rgb(t.accent) } else { rgba(t.ink, 0.45 * hover) };
    if c.a > 0.0 {
        g.stroke_edge(card, 10.0, right, 22.0, 36.0, 2.0, c);
    }
}

/// A card floating over the photo: the shared shadow, the lighter fill, a divider hairline, radius 10.
pub fn card(g: &Gfx, r: D2D_RECT_F) {
    let t = theme::t();
    shadow(g, r, 10.0);
    g.fill_round(r, 10.0, rgb(t.sidebar));
    stroke(g, r, 10.0, rgb(t.divider));
}

/// What follows the pointer in a drag (a tab off its strip, files): a right-click menu's surface, small.
pub fn drag_card(g: &Gfx, r: D2D_RECT_F) {
    let raised = theme::raised();
    shadow(g, r, CONTROL_R);
    g.fill_round(r, CONTROL_R, rgb(raised.popup));
    stroke(g, r, CONTROL_R, rgb(raised.divider));
}

/// The explorer's card: `card`, or with Mica see-through (`theme::glass_card()`) over Windows' backdrop.
pub fn glass_card(g: &Gfx, r: D2D_RECT_F) {
    if !theme::glass() {
        return card(g, r);
    }
    let t = theme::t();
    shadow(g, r, 10.0);
    g.fill_round_copy(r, 10.0, rgba(t.sidebar, theme::glass_card()));
    g.copy_blend(|| stroke(g, r, 10.0, glass_line(t.divider)));
}

/// A line's colour on one of the explorer's surfaces: `c`, or over Acrylic at the card's opacity, so the blur
/// shows through it as it does through the surface (the dividers stayed solid grey). Draw it
/// replacing what's under it (`hairline`, `Gfx::copy_blend`), or it piles onto the surface into something solid.
pub fn glass_line(c: u32) -> D2D1_COLOR_F {
    if theme::glass() { rgba(c, theme::glass_card()) } else { rgb(c) }
}

/// A hairline (a divider, a splitter: any rectangle) in `c` on one of the explorer's surfaces, see-through over
/// Acrylic as the surface is (`glass_line`).
pub fn hairline(g: &Gfx, r: D2D_RECT_F, c: u32) {
    if theme::glass() {
        g.fill_copy(r, glass_line(c));
    } else {
        g.fill(r, rgb(c));
    }
}

/// `hairline` one device pixel tall, across `w` from (x, y): `Gfx::hline`'s.
pub fn hairline_h(g: &Gfx, x: f32, y: f32, w: f32, c: u32) {
    hairline(g, D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + g.px() }, c);
}

/// One of the explorer's surfaces (the sidebar, the tab strip, a stripe, a row's fill) in `c`, opaque: as it is,
/// or with Mica at `alpha` (`theme::glass_card()` or `glass_pane()`), replacing what's under it, so surfaces never
/// pile up into something more solid.
pub fn surface(g: &Gfx, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F, alpha: f32) {
    if theme::glass() {
        g.fill_round_copy(r, radius, D2D1_COLOR_F { a: alpha, ..c });
    } else {
        g.fill_round(r, radius, c);
    }
}

/// A fill fading in over one of the explorer's surfaces (`base`, drawn already; a hover coming on): `c` at its
/// own alpha over it, or with Mica the two mixed by that alpha at `alpha`, in place of the base (laid over a
/// see-through base, it would read more solid than the rows round it).
pub fn surface_over(g: &Gfx, r: D2D_RECT_F, radius: f32, base: u32, c: D2D1_COLOR_F, alpha: f32) {
    if theme::glass() {
        let (b, k) = (rgb(base), c.a.clamp(0.0, 1.0));
        let m = D2D1_COLOR_F { r: b.r + (c.r - b.r) * k, g: b.g + (c.g - b.g) * k, b: b.b + (c.b - b.b) * k, a: alpha };
        g.fill_round_copy(r, radius, m);
    } else {
        g.fill_round(r, radius, c);
    }
}

/// How strong the accent on the tab in front of a card with the keyboard is (half the full accent).
pub const FOCUS_STRENGTH: f32 = 0.5;

/// The panel with the keyboard (the explorer, the text editor, an archive) isn't outlined, and
/// none is dimmed without it (2026-11-13 to -15): the others' selection is grey and their cursor hidden. `k` is the
/// panel's keyboard fade, 1 with it.

/// The row or cell whose name is being typed (darker, more contrast): the selected tint nearly black on the
/// dark themes, nearly white on the light ones, so the name and its highlight stand out. At once, no fade.
pub fn renaming_fill() -> D2D1_COLOR_F {
    let t = theme::t();
    rgb(theme::mix_u32(theme::dim(t.selected, theme::glass_dim()), if t.dark { 0x000000 } else { 0xFFFFFF }, 0.8))
}

/// A selected row's fill: the accent tint while its panel has the keyboard; without, the accent at the brightness of
/// the 26 % ink grey it was until 3.1.167.0 (2026-12-13; 26 % since 3.1.9.0, so another pane's selection still
/// reads; `theme::unfocused_select`, the same brightness with Acrylic off as on since 3.1.74.0).
/// `hover` lifts it a little toward the accent.
pub fn selected_fill(k: f32, hover: f32) -> D2D1_COLOR_F {
    let c = theme::mix(theme::unfocused_select(), theme::picked(), k);
    let (h, l) = (rgb(theme::t().accent), SELECTED_LIFT * hover.clamp(0.0, 1.0));
    D2D1_COLOR_F { r: c.r + (h.r - c.r) * l, g: c.g + (h.g - c.g) * l, b: c.b + (h.b - c.b) * l, a: 1.0 }
}

/// A colour of a row's text as it's drawn on a picked row: the dates and sizes come up until they read there, hovered or
/// not, with the keyboard or without.
pub fn picked_ink(c: u32) -> u32 {
    let (t, picked, idle) = (theme::t(), theme::picked(), theme::unfocused_select());
    theme::reading(c, t.text, &[picked, idle, theme::mix_u32(picked, t.accent, SELECTED_LIFT), theme::mix_u32(idle, t.accent, SELECTED_LIFT)])
}

/// How far a picked row under the pointer goes toward the accent.
pub const SELECTED_LIFT: f32 = 0.12;

/// The wash over a pressed row, picked or not.
pub fn pressed_fill() -> D2D1_COLOR_F {
    let t = theme::t();
    rgba(control_ink(t), if t.dark { 0.09 * theme::glass_dim().max(0.6) } else { 0.07 })
}

/// A row's outline: the keyboard's cursor, `cursor` its fade on the row it's at, else 0. Hovered rows have none
/// (the controls audit).
pub fn row_line(g: &Gfx, r: D2D_RECT_F, radius: f32, cursor: f32) {
    if cursor > 0.0 {
        stroke(g, r, radius, rgba(theme::t().accent, cursor));
    }
}

/// How much of a cut or hidden file shows.
pub const FADED: f32 = 0.45;

/// The hover of rows and headers (the explorer's list, grids, columns, headers, sidebar, an archive's list): a
/// neutral lift of the card (the controls audit, 2026-12-14: no accent outline or wash; blue means picked).
pub fn hover_tint() -> D2D1_COLOR_F {
    rgb(theme::hover_tone())
}

// --- Dialogs -----------------------------------------------------------------------------------------

const DIALOG_PAD: f32 = 20.0;
/// 320 to 360 since 3.1.289.0 (2026-12-21; it was 400 to 520): the text wraps, a long title too.
const DIALOG_MIN_W: f32 = 320.0;
const DIALOG_MAX_W: f32 = 360.0;
/// With lists of options, whose rows are one line each and would be cut off (Rip DVD's formats).
const DIALOG_LISTS_MAX_W: f32 = 600.0;
const DIALOG_TITLE_LINE: f32 = 22.0;
const DIALOG_BUTTON_H: f32 = 30.0;
const DIALOG_BUTTON_GAP: f32 = 8.0;

pub struct DialogButton<A> {
    pub label: String,
    pub action: A,
    /// A disabled button can't be clicked or focused (Rename with an empty name).
    pub enabled: bool,
    /// Red (`Kind::Danger`), where it's the dialog's action.
    pub serious: bool,
}

impl<A> DialogButton<A> {
    pub fn new(label: &str, action: A) -> DialogButton<A> {
        DialogButton { label: label.into(), action, enabled: true, serious: false }
    }

    /// The action of a dialog that deletes something or can't be taken back: red.
    pub fn serious(label: &str, action: A) -> DialogButton<A> {
        DialogButton { serious: true, ..DialogButton::new(label, action) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Field,
    Button(usize),
    /// One of the dialog's lists of options (arrow keys move its pick).
    Choices(usize),
}

/// A list of options in a dialog, one of them picked (Rip DVD's titles and formats): a heading, then a row per
/// option with its name and a line of detail, the pick shown as a toggle that's on.
pub struct Choices {
    pub label: String,
    /// Each option's name and detail ("" for none).
    pub rows: Vec<(String, String)>,
    pub selected: usize,
}

const CHOICE_HEAD: f32 = 26.0;
const CHOICE_ROW_GAP: f32 = 4.0;

impl Choices {
    fn row_h(&self) -> f32 {
        if self.rows.iter().any(|r| !r.1.is_empty()) { 44.0 } else { 30.0 }
    }

    fn height(&self) -> f32 {
        CHOICE_HEAD + self.rows.len() as f32 * (self.row_h() + CHOICE_ROW_GAP) - CHOICE_ROW_GAP
    }
}

/// A modal card, as VEIL's screenshot app asks "Delete this capture?": the window dimmed, a card with a title, text and/or a
/// text box, and its buttons along the bottom: the first (the action) solid accent (red if `serious`) at the right, the others
/// boxed from the left. Enter presses the default button, which has the keyboard focus to start with unless
/// there is a text box (Enter in it presses the default button too). Opens fading in and growing from 96 %.
pub struct Dialog<A> {
    pub title: String,
    pub body: String,
    pub field: Option<TextField>,
    /// Lists of options between the text and the text box.
    pub choices: Vec<Choices>,
    /// A heading over the text box, as the lists have.
    pub field_label: Option<String>,
    pub buttons: Vec<DialogButton<A>>,
    pub default: usize,
    pub focus: Focus,
    /// Show the focus ring (Tab or an arrow moved the focus).
    pub focus_visible: bool,
    opened: Instant,
    /// Answered: when, and how open it was then (it plays its opening backwards, as a menu).
    closing: Option<(Instant, f32)>,
    /// How far what's between its title and its buttons is scrolled, in a window too low for all of it (`DialogLayout::view`),
    /// and that the pick or the focus just moved there: the next layout brings it into view.
    scroll: std::cell::Cell<f32>,
    reveal: std::cell::Cell<bool>,
}

pub struct DialogLayout {
    /// Where its middle shows when that scrolls, and how far it does.
    pub view: Option<(D2D_RECT_F, f32)>,
    pub card: D2D_RECT_F,
    pub buttons: Vec<D2D_RECT_F>,
    pub field: Option<D2D_RECT_F>,
    /// The text box's clear button, while it shows.
    pub field_clear: Option<D2D_RECT_F>,
    /// Each option's row: (list, option, rect); and each list's heading.
    pub choice_rows: Vec<(usize, usize, D2D_RECT_F)>,
    choice_heads: Vec<D2D_RECT_F>,
    field_head: Option<D2D_RECT_F>,
    title: D2D_RECT_F,
    body: D2D_RECT_F,
}

impl<A: Copy> Dialog<A> {
    /// `_from_keyboard`: no longer shows the focus ring at once (Delete's dialog opened with a thick
    /// ring round Delete); like a browser's focus-visible, it shows once Tab or an arrow moves the focus.
    pub fn new(title: String, body: String, buttons: Vec<DialogButton<A>>, default: usize, _from_keyboard: bool) -> Dialog<A> {
        Dialog { title, body, field: None, choices: Vec::new(), field_label: None, buttons, default, focus: Focus::Button(default), focus_visible: false, opened: Instant::now(), closing: None, scroll: Default::default(), reveal: std::cell::Cell::new(true) }
    }

    /// Adds lists of options; the first takes the keyboard focus (unless there is a text box).
    pub fn with_choices(mut self, choices: Vec<Choices>) -> Dialog<A> {
        if !choices.is_empty() && self.field.is_none() {
            self.focus = Focus::Choices(0);
        }
        self.choices = choices;
        self
    }

    /// The pick in list `list`.
    pub fn picked(&self, list: usize) -> usize {
        self.choices.get(list).map_or(0, |c| c.selected)
    }

    /// Picks option `row` of list `list` (a click), which takes the focus.
    pub fn pick(&mut self, list: usize, row: usize) {
        if let Some(c) = self.choices.get_mut(list) {
            if row < c.rows.len() {
                c.selected = row;
                self.focus = Focus::Choices(list);
            }
        }
    }

    /// Up/Down in the focused list: the pick moves. Returns false if no list has the focus.
    pub fn step_choice(&mut self, down: bool) -> bool {
        let Focus::Choices(i) = self.focus else { return false };
        let Some(c) = self.choices.get_mut(i) else { return false };
        let n = c.rows.len();
        if n > 0 {
            c.selected = if down { (c.selected + 1).min(n - 1) } else { c.selected.saturating_sub(1) };
        }
        self.focus_visible = true;
        self.reveal.set(true);
        true
    }

    /// The wheel over it (`dy` down), when its middle scrolls.
    pub fn scroll_by(&mut self, dy: f32) {
        self.scroll.set(self.scroll.get() + dy);
    }

    /// Adds a text box, which takes the keyboard focus.
    pub fn with_field(mut self, field: TextField) -> Dialog<A> {
        self.field = Some(field);
        self.focus = Focus::Field;
        self
    }

    pub fn field_focused(&self) -> bool {
        self.focus == Focus::Field && self.field.is_some()
    }

    /// Still opening: draw again next frame.
    pub fn moving(&self) -> bool {
        motion::popup(self.opened) < 1.0
    }

    /// Starts closing: the caller keeps drawing it (no longer hit-tested) until `gone`.
    pub fn close(&mut self) {
        if self.closing.is_none() {
            self.closing = Some((Instant::now(), motion::popup(self.opened)));
        }
    }

    /// Done closing: nothing left to draw.
    pub fn gone(&self) -> bool {
        self.closing.is_some_and(|(at, _)| motion::popup(at) >= 1.0)
    }

    fn button_w(g: &Gfx, label: &str) -> f32 {
        (g.measure(&wide(label), &g.fonts.body) + 32.0).ceil().max(80.0)
    }

    pub fn layout(&self, g: &Gfx, bounds: D2D_RECT_F) -> DialogLayout {
        let mut natural = g.measure(&wide(&self.title), &g.fonts.title).max(g.measure(&wide(&self.body), &g.fonts.body_wrap));
        if self.field.is_some() {
            natural = natural.max(FIELD_MIN_W);
        }
        for c in &self.choices {
            for (name, detail) in &c.rows {
                natural = natural.max(g.measure(&wide(name), &g.fonts.body).max(g.measure(&wide(detail), &g.fonts.caption)) + 28.0);
            }
        }
        let max_w = if self.choices.is_empty() { DIALOG_MAX_W } else { DIALOG_LISTS_MAX_W };
        // The buttons always fit side by side.
        let buttons_w = self.buttons.iter().map(|b| Self::button_w(g, &b.label) + DIALOG_BUTTON_GAP).sum::<f32>() - DIALOG_BUTTON_GAP;
        let w = (natural.ceil() + DIALOG_PAD * 2.0).clamp(DIALOG_MIN_W, max_w).max(buttons_w + DIALOG_PAD * 2.0).min(bounds.right - bounds.left - 32.0);
        let inner = w - DIALOG_PAD * 2.0;
        let body_h = if self.body.is_empty() { 0.0 } else { g.measure_height(&wide(&self.body), &g.fonts.body_wrap, inner).ceil() };
        let lists_h: f32 = self.choices.iter().map(|c| c.height() + 12.0).sum();
        let choices_h = if body_h > 0.0 || lists_h == 0.0 { lists_h } else { lists_h - 12.0 };
        let head_h = if self.field_label.is_some() { CHOICE_HEAD } else { 0.0 };
        let field_h = if self.field.is_some() { FIELD_H + head_h + if body_h + choices_h > 0.0 { 12.0 } else { 0.0 } } else { 0.0 };
        let content_h = body_h + choices_h + field_h;
        let title_h = if g.measure(&wide(&self.title), &g.fonts.title) <= inner { DIALOG_TITLE_LINE } else { g.measure_height(&wide(&self.title), &g.fonts.title_wrap, inner).ceil() };
        let head = 18.0 + title_h + 8.0;
        // In a window too low for all of it the middle scrolls, between the title and the buttons.
        let around = head + 24.0 + DIALOG_BUTTON_H + 18.0;
        let shown_h = content_h.min((bounds.bottom - bounds.top - 16.0 - around).max(48.0));
        let over = content_h - shown_h;
        let h = around + shown_h;
        let x = g.snap((bounds.left + bounds.right - w) / 2.0);
        let y = g.snap((bounds.top + bounds.bottom - h) / 2.0);
        let card = rect(x, y, w, h);
        let by = y + h - 18.0 - DIALOG_BUTTON_H;
        // The action at the right; the others (Cancel) from the left.
        let mut left = x + DIALOG_PAD;
        let buttons = self
            .buttons
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let bw = Self::button_w(g, &b.label);
                if i == 0 {
                    rect(x + w - DIALOG_PAD - bw, by, bw, DIALOG_BUTTON_H)
                } else {
                    let r = rect(left, by, bw, DIALOG_BUTTON_H);
                    left += bw + DIALOG_BUTTON_GAP;
                    r
                }
            })
            .collect();
        let view = rect(x, y + head, w, shown_h);
        let view = (over > 0.5).then_some((view, over));
        // What has the focus (a list's pick), from the middle's top.
        if self.reveal.take() && view.is_some() {
            let mut at = body_h + if body_h > 0.0 { 12.0 } else { 0.0 };
            for (i, c) in self.choices.iter().enumerate() {
                let step = c.row_h() + CHOICE_ROW_GAP;
                if self.focus == Focus::Choices(i) {
                    let top = at + CHOICE_HEAD + c.selected as f32 * step;
                    // (The first option brings its heading.)
                    let from = if c.selected == 0 { at } else { top };
                    // Clear of the fades at the middle's ends (24, as drawn below).
                    self.scroll.set(self.scroll.get().max(top + step - shown_h + 24.0).min((from - 24.0).max(0.0)));
                }
                at += c.height() + 12.0;
            }
            if self.focus == Focus::Field {
                self.scroll.set(over);
            }
        }
        self.scroll.set(self.scroll.get().clamp(0.0, over.max(0.0)));
        let body_top = y + head - self.scroll.get();
        let field = self.field.as_ref().map(|_| rect(x + DIALOG_PAD, body_top + content_h - FIELD_H, inner, FIELD_H));
        let field_clear = match (&self.field, field) {
            (Some(f), Some(r)) if self.focus == Focus::Field && !f.edit.units().is_empty() => Some(TextField::clear_rect(r)),
            _ => None,
        };
        let mut choice_rows = Vec::new();
        let mut choice_heads = Vec::new();
        let mut cy = body_top + body_h + if body_h > 0.0 { 12.0 } else { 0.0 };
        for (i, c) in self.choices.iter().enumerate() {
            choice_heads.push(rect(x + DIALOG_PAD, cy, inner, CHOICE_HEAD - 8.0));
            cy += CHOICE_HEAD;
            let rh = c.row_h();
            for j in 0..c.rows.len() {
                choice_rows.push((i, j, rect(x + DIALOG_PAD, cy, inner, rh)));
                cy += rh + CHOICE_ROW_GAP;
            }
            cy += 12.0 - CHOICE_ROW_GAP;
        }
        DialogLayout {
            view,
            card,
            buttons,
            field,
            field_clear,
            choice_rows,
            choice_heads,
            field_head: field.filter(|_| self.field_label.is_some()).map(|f| rect(f.left, f.top - CHOICE_HEAD, f.right - f.left, CHOICE_HEAD - 8.0)),
            title: rect(x + DIALOG_PAD, y + 18.0, inner, title_h),
            body: rect(x + DIALOG_PAD, body_top, inner, body_h),
        }
    }

    /// Tab / arrow keys: the next or previous focusable thing (the text box, then enabled buttons), wrapping.
    pub fn move_focus(&mut self, forward: bool) {
        let mut order: Vec<Focus> = Vec::new();
        order.extend((0..self.choices.len()).map(Focus::Choices));
        if self.field.is_some() {
            order.push(Focus::Field);
        }
        order.extend(self.buttons.iter().enumerate().filter(|(_, b)| b.enabled).map(|(i, _)| Focus::Button(i)));
        if order.is_empty() {
            return;
        }
        let n = order.len();
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        self.focus = order[if forward { (at + 1) % n } else { (at + n - 1) % n }];
        self.focus_visible = true;
        self.reveal.set(true);
    }

    /// What Enter does: the focused button, or the default one from the text box.
    pub fn enter_action(&self) -> Option<A> {
        let i = match self.focus {
            Focus::Field | Focus::Choices(_) => self.default,
            Focus::Button(i) => i,
        };
        self.buttons.get(i).filter(|b| b.enabled).map(|b| b.action)
    }

    /// Draws the dialog's card (the dim behind it is `App::draw_dim`'s). Returns the caret rect while the text box has
    /// focus (for placing the IME window).
    pub fn draw(&mut self, g: &Gfx, l: &DialogLayout, buttons: &[State], field_hover: f32, clear: State, choices: &[State]) -> Option<D2D_RECT_F> {
        let e = match self.closing {
            Some((at, from)) => from * (1.0 - motion::popup(at)),
            None => motion::popup(self.opened),
        };
        let raised = theme::raised();
        let c = l.card;
        g.push_fade(e, 0.96 + 0.04 * e, (c.left + c.right) / 2.0, (c.top + c.bottom) / 2.0);
        modal_card(g, c, raised.popup, raised.divider);
        let one_line = l.title.bottom - l.title.top <= DIALOG_TITLE_LINE + 1.0;
        label(g, &self.title, if one_line { &g.fonts.title } else { &g.fonts.title_wrap }, l.title, rgb(raised.text), Align::Left);
        if let Some((v, over)) = l.view {
            let at = self.scroll.get();
            g.push_clip(v);
            g.push_vfade_layer(v, at.clamp(0.0, 24.0), (over - at).clamp(0.0, 24.0));
        }
        if !self.body.is_empty() {
            label(g, &self.body, &g.fonts.body_wrap, l.body, rgb(raised.label), Align::Left);
        }
        if let (Some(t), Some(r)) = (&self.field_label, l.field_head) {
            g.text(&wide(&t.to_uppercase()), &g.fonts.overline, r, rgb(raised.label), Align::Left);
        }
        for (c, r) in self.choices.iter().zip(&l.choice_heads) {
            g.text(&wide(&c.label.to_uppercase()), &g.fonts.overline, *r, rgb(raised.label), Align::Left);
        }
        for (k, &(i, j, r)) in l.choice_rows.iter().enumerate() {
            let c = &self.choices[i];
            let on = c.selected == j;
            let st = choices.get(k).copied().unwrap_or(State::IDLE);
            let fg = button_frame(g, r, Kind::Toggle(on), &State { pressed: false, ..st });
            let (name, detail) = &c.rows[j];
            if detail.is_empty() {
                label(g, name, &g.fonts.body, D2D_RECT_F { left: r.left + 12.0, right: r.right - 12.0, ..r }, fg, Align::Left);
            } else {
                label(g, name, &g.fonts.body, rect(r.left + 12.0, r.top + 6.0, r.right - r.left - 24.0, 16.0), fg, Align::Left);
                label(g, detail, &g.fonts.caption, rect(r.left + 12.0, r.top + 23.0, r.right - r.left - 24.0, 15.0), if on { fg } else { rgb(raised.label) }, Align::Left);
            }
            if on && self.focus_visible && self.focus == Focus::Choices(i) {
                focus_ring(g, r, CONTROL_R);
            }
        }
        let focused = self.focus == Focus::Field && self.closing.is_none();
        let caret = match (&mut self.field, l.field) {
            (Some(f), Some(r)) => f.draw(g, r, raised, focused, field_hover, l.field_clear.map(|cr| (cr, clear))),
            _ => None,
        };
        if let Some((v, over)) = l.view {
            g.pop_layer();
            g.pop_clip();
            let view_h = v.bottom - v.top;
            let thumb = (view_h * view_h / (view_h + over)).max(28.0).min(view_h);
            scroll_thumb(g, rect(v.right - 12.0, v.top + (view_h - thumb) * self.scroll.get() / over, SCROLL_W, thumb), 0.0);
        }
        for (i, (b, r)) in self.buttons.iter().zip(&l.buttons).enumerate() {
            let kind = if i > 0 { Kind::Standard } else if b.serious { Kind::Danger } else { Kind::Accent };
            let st = State { enabled: b.enabled, ..buttons.get(i).copied().unwrap_or(State::IDLE) };
            let fg = button_frame(g, *r, kind, &st);
            label(g, &b.label, &g.fonts.body, *r, fg, Align::Center);
            if self.focus_visible && self.focus == Focus::Button(i) {
                focus_ring(g, *r, CONTROL_R);
            }
        }
        g.pop_fade();
        caret
    }
}

// --- Text box ----------------------------------------------------------------------------------------

pub const FIELD_H: f32 = 30.0;
/// A dialog's text box is at least this wide (the rename box).
const FIELD_MIN_W: f32 = 320.0;
pub const FIELD_PAD: f32 = 9.0;
const FIELD_CLEAR_W: f32 = 26.0;

// --- The caret: VEIL's launcher's typing streak and fade --------------------------------------
//
// Typing leaves a blue streak behind the caret: its tail stays where the caret was and chases it (an exponential
// with `TRAIL_MS` for its time constant), so each character's streak shrinks into the caret. Any other move
// (arrows, a click, deleting) drops it. The caret stays solid for `CARET_SOLID` after each keystroke or move, then
// fades slowly out and in (`CARET_FADE` a cycle) instead of snapping on and off. One caret has the keys at a time,
// so its state is kept here, keyed by the box it's in.

/// The streak's colour (the launcher's blue), and its opacity at the caret (clear at its tail).
const TRAIL_RGB: u32 = 0x3884FF;
const TRAIL_ALPHA: f32 = 0.8;
/// How quickly the tail catches up: a keystroke's streak is gone in about three of these.
const TRAIL_MS: f32 = 90.0;
const CARET_SOLID: f32 = 0.5;
const CARET_FADE: f32 = 1.1;
/// A caret not drawn for this long was in a box without the keys: drawn again, it starts solid (a
/// box clicked back into went on from wherever the fade was, sometimes fading in).
const CARET_AWAY: f32 = 0.25;

struct CaretFx {
    key: usize,
    y: f32,
    head: f32,
    tail: f32,
    last: std::time::Instant,
    moved: std::time::Instant,
}

/// Windows' "caret timeout" (`SPI_GETCARETTIMEOUT`, 5 s by default) in ms, read on first use and at each activation
/// (`caret_wake`); 0 until read.
static CARET_TIMEOUT_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Seconds after a keystroke or move at which the caret stops fading and holds solid: the first full fade cycle's
/// end (opaque, so it doesn't jump) at or after Windows' caret timeout, as Windows' own carets stop blinking.
fn caret_hold_after() -> f32 {
    use std::sync::atomic::Ordering;
    let mut ms = CARET_TIMEOUT_MS.load(Ordering::Relaxed);
    if ms == 0 {
        ms = read_caret_timeout();
    }
    let timeout = ms as f32 / 1000.0;
    CARET_SOLID + ((timeout - CARET_SOLID).max(0.0) / CARET_FADE).ceil() * CARET_FADE
}

fn read_caret_timeout() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCARETTIMEOUT, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut ms = 0u32;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCARETTIMEOUT, 0, Some(&mut ms as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok();
    let ms = if ok && ms > 0 { ms } else { 5000 };
    CARET_TIMEOUT_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
    ms
}

/// The frame being drawn is for a window in the background: its caret holds solid (no fade, so no ticks).
/// Also starts the frame's count of drawn carets (`caret_needs_ticks`).
pub fn set_caret_still(still: bool) {
    CARET_STILL.with(|s| s.set(still));
    CARET_DRAWN.with(|d| d.set(false));
}

/// The window came forward: its caret fades again from solid, and Windows' caret timeout is read again.
pub fn caret_wake() {
    read_caret_timeout();
    caret_restart();
}

/// Its caret shows solid and starts fading again.
fn caret_restart() {
    CARET_FX.with(|c| {
        if let Some(f) = c.borrow_mut().as_mut() {
            f.moved = std::time::Instant::now();
        }
    });
}

/// The caret has held still past the timeout (or none was drawn): its ticks can stop.
pub fn caret_idle() -> bool {
    CARET_FX.with(|c| c.borrow().as_ref().is_none_or(|f| f.moved.elapsed().as_secs_f32() >= caret_hold_after()))
}

/// The frame just drawn showed a fading caret: the window ticks (`TIMER_CARET`) to draw its next step.
pub fn caret_needs_ticks() -> bool {
    let blinks = !matches!(unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() }, 0 | u32::MAX);
    blinks && CARET_DRAWN.with(|d| d.get()) && !CARET_STILL.with(|s| s.get()) && !caret_idle()
}

thread_local! {
    /// Set per frame (`set_caret_still`): the window drawing is in the background.
    static CARET_STILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A caret was drawn in the frame being drawn.
    static CARET_DRAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static CARET_FX: std::cell::RefCell<Option<CaretFx>> = const { std::cell::RefCell::new(None) };
    /// Text was just inserted (a keystroke, a paste): the next caret move streaks.
    static TYPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Text was inserted into a box (`TextEdit`): the caret's next move draws a streak.
pub fn caret_typed() {
    TYPED.with(|t| t.set(true));
}

/// A caret with the keys at `x` (in its text's own coordinates, scrolling left out) on the line at `y`, in the box
/// `key` (anything that stays the same while the box does): where the streak's tail is (None: no streak) and the
/// caret's opacity now.
pub fn caret_fx(key: usize, x: f32, y: f32) -> (Option<f32>, f32) {
    let now = std::time::Instant::now();
    let typed = TYPED.with(|t| t.replace(false));
    CARET_FX.with(|c| {
        let mut c = c.borrow_mut();
        let fresh = || CaretFx { key, y, head: x, tail: x, last: now, moved: now };
        let f = c.get_or_insert_with(fresh);
        // Held solid past the timeout, so not drawn for a while (no ticks): still the same caret, not one come back.
        let same = f.key == key && (f.y - y).abs() <= 0.5;
        let held = same && (f.last - f.moved).as_secs_f32() >= caret_hold_after();
        if !same || ((now - f.last).as_secs_f32() > CARET_AWAY && !held) {
            *f = fresh();
        } else if (x - f.head).abs() > 0.01 {
            if typed && x > f.head && motion::enabled() {
                // Start from where the caret was (a streak still shrinking keeps its tail).
                if f.tail >= f.head {
                    f.tail = f.head;
                }
            } else {
                f.tail = x;
            }
            f.head = x;
            f.moved = now;
        } else if typed {
            f.moved = now;
        }
        let dt = (now - f.last).as_secs_f32().min(0.05) * 1000.0;
        f.last = now;
        f.tail += (f.head - f.tail) * (1.0 - (-dt / TRAIL_MS).exp());
        let tail = (f.head - f.tail >= 0.5).then_some(f.tail);
        let blinks = !matches!(unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() }, 0 | u32::MAX);
        let t = (now - f.moved).as_secs_f32();
        CARET_DRAWN.with(|d| d.set(true));
        let still = CARET_STILL.with(|s| s.get()) || t >= caret_hold_after();
        let a = if !blinks || t < CARET_SOLID || still { 1.0 } else { 0.5 + 0.5 * (std::f32::consts::TAU * ((t - CARET_SOLID) / CARET_FADE).fract()).cos() };
        (tail, a)
    })
}

/// A streak is still shrinking (the window keeps drawing frames until it's gone). Only while its caret is being drawn:
/// a box closed mid-streak (a name typed, then Enter at once) never shrinks it, and every window drew flat out from
/// then on, until another box had the keys (found 2026-12-07, hours into a session).
pub fn caret_trail_moving() -> bool {
    CARET_FX.with(|c| c.borrow().as_ref().is_some_and(|f| f.head - f.tail >= 0.5 && f.last.elapsed().as_secs_f32() < CARET_AWAY))
}

/// Draws the streak from `tail` to `head` (screen DIPs) at the caret's height: under the text, as the launcher's.
pub fn draw_caret_trail(g: &Gfx, tail: f32, head: f32, top: f32, h: f32) {
    g.fill_hgradient(rect(tail, top, (head - tail).max(0.0) + 1.0, h), TRAIL_RGB, 0.0, TRAIL_ALPHA);
}

/// A single-line text box: the [`TextEdit`] model plus its horizontal scroll and caret blink.
pub struct TextField {
    pub edit: TextEdit,
    scroll: f32,
    /// The caret's blink phase (reset to visible on every edit or move).
    pub caret_on: bool,
    /// In `Fonts::search` rather than `body` (the command palette's).
    pub large: bool,
    /// A password: dots in place of what's typed, which can't be copied.
    pub hidden: bool,
    /// How far the box has risen (`lift`).
    lift: motion::Ease<1>,
}

impl TextField {
    pub fn new(edit: TextEdit) -> TextField {
        TextField { edit, scroll: 0.0, caret_on: true, large: false, hidden: false, lift: motion::Ease::at([0.0]) }
    }

    fn font<'a>(&self, g: &'a Gfx) -> &'a IDWriteTextFormat {
        if self.large { &g.fonts.search } else { &g.fonts.body }
    }

    /// What's drawn: the text, or a dot for each character of a password.
    fn shown(&self) -> std::borrow::Cow<'_, [u16]> {
        if self.hidden { vec![0x2022; self.edit.units().len()].into() } else { self.edit.units().into() }
    }

    pub fn clear_rect(r: D2D_RECT_F) -> D2D_RECT_F {
        rect(r.right - FIELD_CLEAR_W - 2.0, r.top + 3.0, FIELD_CLEAR_W, r.bottom - r.top - 6.0)
    }

    fn text_rect(r: D2D_RECT_F, with_clear: bool) -> D2D_RECT_F {
        let right = if with_clear { r.right - FIELD_CLEAR_W - 2.0 } else { r.right - FIELD_PAD };
        D2D_RECT_F { left: r.left + FIELD_PAD, right, ..r }
    }

    /// The caret position under DIP `x` (mouse press or drag), for a box drawn at `r`.
    pub fn position_at(&self, g: &Gfx, r: D2D_RECT_F, with_clear: bool, x: f32) -> usize {
        let tr = Self::text_rect(r, with_clear);
        match g.layout(&self.shown(), self.font(g), r.bottom - r.top) {
            Some(l) => g.position_at(&l, x - tr.left + self.scroll),
            None => 0,
        }
    }

    /// Draws the box in theme `t`'s colours; `clear` is the clear button's rect and state while it shows.
    /// Returns the caret rect when focused.
    pub fn draw(&mut self, g: &Gfx, r: D2D_RECT_F, t: &Theme, focused: bool, hover: f32, clear: Option<(D2D_RECT_F, State)>) -> Option<D2D_RECT_F> {
        self.draw_box(g, r, CONTROL_R, t, focused, hover);
        self.draw_text(g, r, t, focused, clear)
    }

    /// Just the box: flat at rest, rising while it has the keys (`lift`).
    pub fn draw_box(&mut self, g: &Gfx, r: D2D_RECT_F, radius: f32, t: &Theme, focused: bool, hover: f32) {
        let now = Instant::now();
        self.lift.set([if focused { 1.0 } else { 0.0 }], now);
        if self.lift.moving(now) {
            LIFTING.with(|l| l.set(Some(now + std::time::Duration::from_secs_f32(motion::EASE))));
        }
        let [k] = self.lift.value(now);
        if k < 1.0 {
            g.fill_round(r, radius, field_fill(t, hover));
        }
        lift(g, r, radius, t, k);
    }

    /// Scrolls so the caret is in view in `tr`, and never further than the text needs. Returns the caret's x in the text.
    fn keep_caret_in(&mut self, g: &Gfx, layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout, tr: D2D_RECT_F) -> f32 {
        let width = tr.right - tr.left;
        let (cx, _, _) = g.caret_at(layout, self.edit.caret());
        if cx - self.scroll > width - 2.0 {
            self.scroll = cx - width + 2.0;
        }
        if cx - self.scroll < 0.0 {
            self.scroll = cx;
        }
        self.scroll = self.scroll.min((g.layout_width(layout) - width + 2.0).max(0.0)).max(0.0);
        cx
    }

    /// Where the text would start if it were drawn in `r`, and the room it's clipped to (the breadcrumbs glide there).
    pub fn place_text(&mut self, g: &Gfx, r: D2D_RECT_F, with_clear: bool) -> (f32, D2D_RECT_F) {
        let tr = Self::text_rect(r, with_clear);
        if let Some(layout) = g.layout(&self.shown(), self.font(g), r.bottom - r.top) {
            self.keep_caret_in(g, &layout, tr);
        }
        (tr.left - self.scroll, tr)
    }

    /// The text, selection, caret and clear button without the box (for a box drawn by the caller, with an
    /// icon in it, say). Returns the caret rect when focused.
    pub fn draw_text(&mut self, g: &Gfx, r: D2D_RECT_F, t: &Theme, focused: bool, clear: Option<(D2D_RECT_F, State)>) -> Option<D2D_RECT_F> {
        let tr = Self::text_rect(r, clear.is_some());
        let layout = g.layout(&self.shown(), self.font(g), r.bottom - r.top)?;
        let cx = self.keep_caret_in(g, &layout, tr);

        g.push_clip(tr);
        let x0 = tr.left - self.scroll;
        let (a, b) = self.edit.selection();
        if focused && a != b {
            // From just inside the box's edge to just inside the other.
            for (xa, xb) in g.spans(&layout, a, b) {
                g.fill_round(rect(x0 + xa, r.top + 3.0, xb - xa, r.bottom - r.top - 6.0), SELECT_R, rgb(theme::select_fill(t)));
            }
        }
        let caret = rect(g.snap(x0 + cx), r.top + 6.0, g.px().max(1.0), r.bottom - r.top - 12.0);
        // The launcher's streak (under the text) and fading caret; a selection shows no caret.
        let fx = (focused && a == b).then(|| caret_fx(self as *const TextField as usize, cx, r.top));
        if let Some((Some(tail), _)) = fx {
            draw_caret_trail(g, x0 + tail, caret.left, caret.top, caret.bottom - caret.top);
        }
        g.draw_layout(&layout, x0, r.top, rgb(t.text));
        if let Some((_, alpha)) = fx {
            g.fill(caret, caret_ink(t, alpha));
        }
        g.pop_clip();

        if let Some((cr, st)) = clear {
            let fg = button_frame(g, cr, Kind::Subtle, &st);
            g.text(&[0xE894], &g.fonts.small_icons, cr, if st.hover > 0.0 { fg } else { rgb(t.label) }, Align::Center);
        }
        focused.then_some(caret)
    }
}

// --- Toasts ------------------------------------------------------------------------------------------

/// The OSD toast (2026-12-24; it was an accent pill): a frosted pill, with an Undo button where it can be undone. It
/// rises into place with a slight settle, holds, and sinks away. Showing another while one is up eases the pill to the
/// new width and slides the new text in, and restarts the hold. A player's readouts (volume, speed...) only fade in,
/// and change in place.
pub struct Toast {
    pub text: String,
    start: Instant,
    /// How shown it was when this one took over from another.
    from: f32,
    /// The pill's width then, when it was in sight and said something else.
    from_w: Option<f32>,
    /// Its width as last drawn.
    drawn_w: std::cell::Cell<f32>,
    pub(crate) hold_ms: f32,
    /// A player's readout (volume, speed, loop...): over the seek bar, not at the top of the window.
    pub seek: bool,
    /// About the Inspector: at its top middle, not the window's.
    pub inspector: bool,
    /// About a tab: the pane it's in, at the bottom middle of its files.
    pub pane: Option<u64>,
    /// It has an Undo button, for the undo list as it was then (`Explorer::undo_at`).
    pub undo: Option<u64>,
}

/// How long a video toast takes to fade in, and the others to rise.
const VIDEO_TOAST_IN_MS: f32 = 120.0;
const TOAST_IN_MS: f32 = 280.0;
/// How long another toast's width and text take to replace the last one's.
const TOAST_SWAP_MS: f32 = 250.0;
/// How long a toast (and a video readout) is shown fully, one that can be undone, and how long any takes to go.
pub const TOAST_HOLD_MS: f32 = 1500.0;
const TOAST_UNDO_HOLD_MS: f32 = 4000.0;
const TOAST_OUT_MS: f32 = 200.0;
/// How far a toast rises as it comes and sinks as it goes.
const TOAST_RISE: f32 = 16.0;
const TOAST_SINK: f32 = 8.0;

const TOAST_PAD: f32 = 18.0;
/// The Undo button: its height, the room either side of its word, and before it.
const TOAST_UNDO_H: f32 = 26.0;
const TOAST_UNDO_PAD: f32 = 10.0;
const TOAST_UNDO_GAP: f32 = 14.0;

pub enum ToastPhase {
    /// Moving: draw it and keep redrawing.
    Moving,
    /// Fully shown; nothing changes for this many ms.
    Holding(u32),
    Done,
}

/// Ease-out that goes a little past its end and settles back.
fn settle(t: f32) -> f32 {
    const PAST: f32 = 1.2;
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + (PAST + 1.0) * u * u * u + PAST * u * u
}

impl Toast {
    /// `quick`: a continuous readout (zoom %) that is only interesting while it changes.
    pub fn new(text: String, quick: bool, previous: Option<&Toast>) -> Toast {
        let from = previous.map_or(0.0, |p| p.opacity());
        // Shown fully this long once faded in (1.5 s, quick 0.5 s).
        let hold_ms = if quick { 500.0 } else { TOAST_HOLD_MS };
        let from_w = previous.filter(|p| from > 0.0 && p.text != text).map(|p| p.drawn_w.get()).filter(|w| *w > 0.0);
        Toast { text, start: Instant::now(), from, from_w, drawn_w: Default::default(), hold_ms, seek: false, inspector: false, pane: None, undo: None }
    }

    /// The same, shown fully for `hold_ms` at the top middle (the video's readouts: 2026-11-10, and up top).
    pub fn video(mut self, hold_ms: f32) -> Toast {
        self.hold_ms = hold_ms;
        self.seek = true;
        // They change with every notch of the wheel: in place.
        self.from_w = None;
        self
    }

    /// With an Undo button, for the undo list as it is `at`; up long enough to reach it.
    pub fn with_undo(&mut self, at: u64) {
        self.undo = Some(at);
        self.hold_ms = TOAST_UNDO_HOLD_MS;
    }

    fn ms(&self) -> f32 {
        self.start.elapsed().as_secs_f32() * 1000.0
    }

    /// How long until it's in place and everything in it is still.
    fn in_ms(&self) -> f32 {
        if !motion::enabled() || (self.from >= 1.0 && (self.from_w.is_none() || self.seek)) {
            0.0
        } else if self.seek {
            VIDEO_TOAST_IN_MS
        } else {
            TOAST_IN_MS
        }
    }

    pub fn phase(&self) -> ToastPhase {
        let t = self.ms();
        // The hold counts from fully shown.
        let held_until = self.in_ms() + self.hold_ms;
        if t < self.in_ms() {
            ToastPhase::Moving
        } else if t < held_until {
            ToastPhase::Holding((held_until - t).ceil().max(1.0) as u32)
        } else if t < held_until + TOAST_OUT_MS && motion::enabled() {
            ToastPhase::Moving
        } else {
            ToastPhase::Done
        }
    }

    /// How far gone it is, on its way out (0..1).
    fn going(&self) -> f32 {
        motion::ease_out((self.ms() - self.in_ms() - self.hold_ms) / TOAST_OUT_MS)
    }

    pub fn leaving(&self) -> bool {
        self.ms() > self.in_ms() + self.hold_ms
    }

    /// The pointer is on its button: it stays up, its time starting again. `due`: its time is just up (its timer), a
    /// frame having seen the pointer there.
    pub fn hold(&mut self, due: bool) {
        let t = self.ms();
        if t > self.in_ms() && (due || !self.leaving()) {
            let back = std::time::Duration::from_secs_f32(self.in_ms() / 1000.0);
            self.start = Instant::now().checked_sub(back).unwrap_or(self.start);
        }
    }

    fn opacity(&self) -> f32 {
        if self.leaving() {
            return 1.0 - self.going();
        }
        let over = if self.seek { VIDEO_TOAST_IN_MS } else { EASE * 1000.0 };
        let k = if motion::enabled() { motion::ease_out(self.ms() / over) } else { 1.0 };
        self.from + (1.0 - self.from) * k
    }

    /// How tall it draws.
    pub const H: f32 = 38.0;

    fn undo_w(&self, g: &Gfx) -> f32 {
        if self.undo.is_none() { 0.0 } else { (g.measure(&wide("Undo"), &g.fonts.body) + 2.0 * TOAST_UNDO_PAD).ceil() }
    }

    pub fn width(&self, g: &Gfx) -> f32 {
        let end = if self.undo.is_some() { TOAST_UNDO_GAP + self.undo_w(g) + (Self::H - TOAST_UNDO_H) / 2.0 } else { TOAST_PAD };
        (TOAST_PAD + g.measure(&wide(&self.text), &g.fonts.body_large).ceil() + end).ceil()
    }

    /// Centred on `cx` with its top at `top`, moved in where it would run past the window's sides (`across` wide).
    /// `undo`: its button's state. Returns where that button is.
    pub fn draw(&self, g: &Gfx, cx: f32, top: f32, across: f32, undo: Option<&State>) -> Option<D2D_RECT_F> {
        let t = theme::raised();
        let ms = self.ms();
        let still = !motion::enabled() || ms >= self.in_ms();
        let o = self.opacity();
        let full = self.width(g).min(across - 16.0);
        // Another toast's place taken: the pill eases from its width to this one's.
        let swap = if still || self.seek { None } else { self.from_w };
        let w = swap.map_or(full, |was| g.snap(was + (full - was) * motion::ease_out(ms / TOAST_SWAP_MS)));
        self.drawn_w.set(w);
        let left = (cx - w / 2.0).min(across - w - 8.0).max(8.0);
        let r = rect(g.snap(left), g.snap(top), w, Self::H);
        let (mx, my) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        // Up into place, just past it and back; down a little as it goes.
        let (scale, dy) = if self.leaving() {
            let k = self.going();
            (1.0 - 0.02 * k, TOAST_SINK * k)
        } else if still || self.seek {
            (1.0, 0.0)
        } else {
            let k = (1.0 - self.from) * (1.0 - settle(ms / TOAST_IN_MS));
            (1.0 - 0.04 * k, TOAST_RISE * k)
        };
        g.push_moved(scale, mx, my, dy);
        let faded = |c: D2D1_COLOR_F| D2D1_COLOR_F { a: c.a * o, ..c };
        // No layer round it (the frost needs what's under it), so each colour fades itself.
        let frost = g.frost(r, TOAST_BLUR);
        shadow_faded(g, r, R_SURFACE, o);
        match &frost {
            Some(b) => {
                g.fill_round_brush(r, R_SURFACE, b, o);
                g.fill_round(r, R_SURFACE, faded(rgba(t.popup, TOAST_TINT)));
            }
            None => g.fill_round(r, R_SURFACE, faded(rgb(t.popup))),
        }
        stroke(g, r, R_SURFACE, faded(rgb(t.divider)));
        g.push_clip(r);
        // The middle of the text's capitals on the pill's middle, whatever room the font leaves over and under them.
        let row = |s: &[u16], f: &IDWriteTextFormat, x: f32, w: f32| rect(x, r.top - g.snap(g.ink_drop(s, f)), w, Self::H);
        let button_w = self.undo_w(g);
        let button = self.undo.map(|_| {
            let edge = (Self::H - TOAST_UNDO_H) / 2.0;
            rect(r.right - edge - button_w, r.top + edge, button_w, TOAST_UNDO_H)
        });
        // The new text slides up into the last one's place.
        let (text_o, text_dy) = if swap.is_some() { let k = motion::ease_out(ms / TOAST_SWAP_MS); (k, 10.0 * (1.0 - k)) } else { (1.0, 0.0) };
        let tx = r.left + TOAST_PAD;
        let end = button.map_or(r.left + full - TOAST_PAD + 4.0, |b| r.left + full - (r.right - b.left) - TOAST_UNDO_GAP);
        let tr = row(&wide("H"), &g.fonts.body_large, tx, (end - tx).max(1.0) + 2.0);
        g.push_moved(1.0, 0.0, 0.0, text_dy);
        label(g, &self.text, &g.fonts.body_large, tr, faded(D2D1_COLOR_F { a: text_o, ..rgb(t.text) }), Align::Left);
        g.pop_fade();
        if let (Some(b), Some(st)) = (button, undo) {
            let step = if st.pressed { 1.6 } else { st.hover };
            let live = if st.enabled { 1.0 } else { 0.45 };
            g.fill_round(b, R_SMALL, faded(rgba(t.accent, (0.16 + 0.1 * step) * text_o * live)));
            let br = D2D_RECT_F { left: b.left, right: b.right, ..row(&wide("U"), &g.fonts.body, b.left, button_w) };
            label(g, "Undo", &g.fonts.body, br, faded(D2D1_COLOR_F { a: text_o * live, ..mix(t.accent, t.text, 0.6) }), Align::Center);
        }
        g.pop_clip();
        g.pop_fade();
        button
    }
}

/// The blur under a toast and how much of its own colour is over it: firmer than the floating bars', as it can land on
/// text.
const TOAST_BLUR: f32 = 10.0;
const TOAST_TINT: f32 = 0.86;

#[cfg(test)]
mod toast_tests {
    use super::*;

    /// Settles past its end, and ends on it.
    #[test]
    fn settles() {
        assert!(settle(0.0).abs() < 1e-5 && (settle(1.0) - 1.0).abs() < 1e-5);
        let top = (0..=100).map(|i| settle(i as f32 / 100.0)).fold(0.0, f32::max);
        assert!(top > 1.01 && top < 1.08, "{top}");
    }
}

// --- Menus -------------------------------------------------------------------------------------------

pub fn menu_row() -> f32 { crate::gfx::row(25.0) }
const MENU_SEP: f32 = 11.0;
const MENU_PAD_TOP: f32 = 4.0;
const MENU_PAD_BOTTOM: f32 = 6.0;
const MENU_INSET: f32 = 6.0;
/// The narrowest a drop-down or a submenu is.
const MENU_MIN_W: f32 = 200.0;
/// How wide right-click menus are, and the widest any menu gets: a longer label ends in an ellipsis.
fn menu_w() -> f32 { crate::gfx::tsr(260.0) }
/// How tall menus get before they scroll, until one's bottom edge is dragged; and the shortest that makes them.
fn menu_h() -> f32 { menu_row() * 26.0 }
fn menu_least() -> f32 { menu_row() * 6.0 }
/// How much of a menu's top and bottom edges drags inside it (its padding, clear of the rows), and outside.
const MENU_EDGE_IN: [f32; 2] = [MENU_PAD_TOP, MENU_PAD_BOTTOM];
const MENU_EDGE_OUT: f32 = 8.0;
/// Where labels start, without and with an icon column; and where the icons start.
const MENU_LABEL_X: f32 = 14.0;
const MENU_LABEL_X_ICONS: f32 = 35.0;
const MENU_ICON_X: f32 = 12.0;

#[derive(Clone)]
pub struct MenuItem<A> {
    pub action: A,
    /// An icon (icons.tsv) in the icon column.
    pub glyph: Option<u16>,
    pub label: String,
    /// A shortcut, set small at the right.
    pub accel: Option<&'static str>,
    /// A tickbox at the right: ticked, or empty.
    pub check: Option<bool>,
    pub enabled: bool,
    /// Where you are now (the History drop-down's current place): the selected fill, outlined in the accent.
    pub current: bool,
    /// The glyph's own colour (a folder's yellow); with the colour-tag glyph, a dot in it (a colour collection).
    pub tint: Option<u32>,
    /// Windows' own icon in place of the glyph (a folder's, a drive's, This PC's), as the sidebar draws them; the
    /// glyph stands in while Windows has none.
    pub icon: Option<crate::shell_icons::Kind>,
}

/// A value with a minus and a plus (VEIL Transient's "Height  [-  1 row  +]"): each button an action, None when
/// it's at its limit. Pressing one leaves the menu open.
#[derive(Clone)]
pub struct Stepper<A> {
    pub label: String,
    pub value: String,
    pub dec: Option<A>,
    pub inc: Option<A>,
}

const STEPPER_W: f32 = 104.0;
const STEPPER_H: f32 = 21.0;

#[derive(Clone)]
pub enum Entry<A> {
    Item(MenuItem<A>),
    Separator,
    /// A row of colour swatches (VEIL Transient's colour tags): each an action, its colour, and whether it's on.
    Swatches(Vec<(A, u32, bool)>),
    /// A group's heading, not clickable (the column menu's File, Date and time, Image).
    Heading(String),
    /// A − value + row (the view menu's Height was the last one, until 3.1.74.0; kept for the next).
    #[allow(dead_code)]
    Stepper(Stepper<A>),
    /// A row with a chevron that opens a menu of its own beside it (the video's Audio track): its glyph, label
    /// and entries.
    Sub(Option<u16>, String, Vec<Entry<A>>),
    /// A row still on its way (Windows' own items, `shellitems.rs`): a spinner and a faint bar where its icon and
    /// label will be, holding its room so the menu doesn't grow when it comes.
    Loading,
    /// A search box at the menu's top (the filter menu's): the text typed so far and what it says
    /// while empty. It has the keys while the menu is open (the menu's owner types into it); a caret after the text.
    Field(String, String),
}

/// A menu's search box row (`Entry::Field`): taller than a row, the menu's own top padding with it.
const MENU_FIELD_H: f32 = 36.0;

/// A submenu's rows are hit as `Hit::MenuItem(MENU_SUB + i)`, its menu's entry `i`; its own submenu's at twice that.
pub const MENU_SUB: usize = 1000;

const MENU_SWATCHES: f32 = 30.0;
const SWATCH_CELL: f32 = 24.0;

fn entry_h<A>(e: &Entry<A>) -> f32 {
    match e {
        Entry::Item(_) | Entry::Sub(..) => menu_row(),
        Entry::Separator => MENU_SEP,
        Entry::Swatches(_) => MENU_SWATCHES,
        Entry::Heading(_) | Entry::Stepper(_) | Entry::Loading => menu_row(),
        Entry::Field(..) => MENU_FIELD_H,
    }
}

/// A menu, as VEIL's screenshot app draws its own: rows 25 tall, the hovered row a solid accent bar, a hairline border, radius
/// 8, a soft three-step shadow. If any item has an icon, icons sit in a column 12 px in and labels move 35 px
/// in; ticks are boxes at the right. It opens with a fade, growing from 94 % about the corner it hangs from, and
/// closes instantly.
pub struct Menu<A> {
    pub entries: Vec<Entry<A>>,
    /// Top-left in DIPs, already placed inside the window.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    /// Keyboard cursor (index into entries).
    pub cursor: Option<usize>,
    /// The corner it grows from.
    origin: (f32, f32),
    opened: Instant,
    /// A submenu open beside it: the entry it hangs off, and its menu.
    pub sub: Option<(usize, Box<Menu<A>>)>,
    /// Closing: when, and how far open it was then (it shrinks back from there, the opening played backwards).
    closing: Option<(Instant, f32)>,
    /// Submenus closing, drawn while they fade out (several when the pointer runs down rows that have them).
    sub_out: Vec<Box<Menu<A>>>,
    /// Its rows don't all fit: how tall it's drawn, its rows scrolling (the wheel, its scrollbar, the keyboard's
    /// cursor). Windows' own rows (`shellmenu`) made the explorer's menus that long.
    max_h: Option<f32>,
    /// The tallest it may be however tall the screen is (`MenuRoom::most`).
    most: f32,
    /// Its top (true) or bottom edge held: which, where on it the press was, and `most` then.
    resize: Option<(bool, f32, f32)>,
    /// When and where one of those was last pressed: a second press there soon after is a double-click (the menus'
    /// own window gets two presses, never a WM_LBUTTONDBLCLK).
    edge_at: Option<(Instant, f32)>,
    /// Its height easing back to the default (its top (true) or bottom edge double-clicked, the other staying put).
    settle: Option<(bool, motion::Settle)>,
    /// Its loading rows' real ones just came: when, and the first of them. They fade in over the placeholders.
    arrived: Option<(Instant, usize)>,
    /// While it's resized or settling, the top and bottom it may reach: its window keeps that room, so its region holds
    /// still.
    span: (f32, f32),
    /// Its top and bottom edges drag: a right-click menu and its submenus, never a drop-down.
    sizable: bool,
    /// Hung by its right edge (`below_end`): it grows to the left.
    leftward: bool,
    /// Which of them does: the one away from where the menu was opened, its top (true) when it goes up from there, else its
    /// bottom.
    top_drags: bool,
    /// How lit its bottom and top edges are drawn (`Fades::hover`'s, from the owner; by `top as usize`).
    pub edge_lit: [f32; 2],
    /// All its rows, for a right-click menu with a search box (app/menusearch.rs): `entries` are the box and what it finds.
    pub all: Option<Vec<Entry<A>>>,
    /// Where the pointer was when the menu opened under it or the keys were used: it picks nothing out until it moves.
    pub still: Option<(f32, f32)>,
    /// Where its rows are scrolled to; drawn easing there from `scroll_from` since `scroll_at` (the one curve).
    pub scroll: f32,
    scroll_from: f32,
    scroll_at: Option<Instant>,
    /// Its scrollbar's thumb held: where on it the press was; and how lit it's drawn (`Fades::hover`'s, from the owner).
    grab: Option<f32>,
    pub bar_lit: f32,
}

/// What a scrollbar takes off a scrolling menu's rows, and how far those fade out at an end they run past (the
/// explorer's sidebar's shade: 36, coming in over the first 24 of scroll).
const MENU_BAR: f32 = 10.0;
pub const MENU_SHADE: f32 = 36.0;

/// A scrolled menu moves as the explorer's lists do (3 rows a notch over the one curve with a
/// frame's head start felt jumpy): this far a wheel notch, easing over this long, from the frame the wheel turned.
pub const MENU_SCROLL_STEP: f32 = 100.0; // four rows
const MENU_SCROLL_MS: f32 = motion::SCROLL_MS;

/// Where menus may go, and the tallest they get there before they scroll.
#[derive(Clone, Copy)]
pub struct MenuRoom {
    pub bounds: D2D_RECT_F,
    most: f32,
}

impl MenuRoom {
    /// `height`: what a menu's bottom edge was last dragged to (`Settings::menu_height`, 0 = the default).
    pub fn new(bounds: D2D_RECT_F, height: f32) -> MenuRoom {
        MenuRoom { bounds, most: if height > 0.0 { height.max(menu_least()) } else { menu_h() } }
    }

    /// The same place at the default height: a drop-down's, which the height right-click menus were dragged to isn't for.
    fn plain(self) -> MenuRoom {
        MenuRoom { most: menu_h(), ..self }
    }

    fn height(&self) -> f32 {
        (self.bounds.bottom - self.bounds.top - 8.0).max(menu_row() * 4.0).min(self.most)
    }
}

/// Whether a menu's labels start after an icon column: any row with a glyph or Windows' own icon (a submenu of
/// Windows' rows alone, Send to's, has only icons: without them counted the labels ran over them, 3.1.7.0). With a search
/// box always: its magnifier is in it, and what it finds mustn't move the labels.
fn icon_column<A>(entries: &[Entry<A>]) -> bool {
    entries.iter().any(|e| matches!(e, Entry::Field(..)) || matches!(e, Entry::Item(i) if i.glyph.is_some() || i.icon.is_some()) || matches!(e, Entry::Sub(Some(_), ..)))
}

impl<A: Copy> Menu<A> {
    /// As wide as its rows need, their scrollbar too when they're taller than `room`, up to `menu_w`.
    fn natural_width(g: &Gfx, entries: &[Entry<A>], room: f32) -> f32 {
        let icons = icon_column(entries);
        let checks = entries.iter().any(|e| matches!(e, Entry::Item(i) if i.check.is_some()));
        let label_x = if icons { MENU_LABEL_X_ICONS } else { MENU_LABEL_X };
        let mut w = MENU_MIN_W;
        for e in entries {
            if let Entry::Item(i) = e {
                let hint = i.accel.map_or(0.0, |a| g.measure(&wide(a), &g.fonts.caption) + 24.0);
                let check = if checks { 32.0 } else { 0.0 };
                w = w.max(label_x + g.measure(&wide(&i.label), &g.fonts.body) + hint + check + 18.0);
            }
            if let Entry::Stepper(s) = e {
                w = w.max(label_x + g.measure(&wide(&s.label), &g.fonts.body) + 16.0 + STEPPER_W + 11.0);
            }
            if let Entry::Sub(_, l, _) = e {
                w = w.max(label_x + g.measure(&wide(l), &g.fonts.body) + 40.0);
            }
            if let Entry::Field(..) = e {
                w = w.max(menu_w());
            }
        }
        let bar = if Self::height_of(entries) > room { MENU_BAR } else { 0.0 };
        (w.ceil() + bar).min(menu_w())
    }

    fn make(entries: Vec<Entry<A>>, x: f32, y: f32, width: f32, origin: (f32, f32)) -> Menu<A> {
        Menu { entries, x, y, width, cursor: None, origin, opened: Instant::now(), sub: None, closing: None, sub_out: Vec::new(), max_h: None, most: f32::INFINITY, resize: None, edge_at: None, settle: None, arrived: None, span: (0.0, 0.0), sizable: true, leftward: false, top_drags: false, edge_lit: [0.0; 2], all: None, still: None, scroll: 0.0, scroll_from: 0.0, scroll_at: None, grab: None, bar_lit: 0.0 }
    }

    /// Caps it at `room` (scrolling the rest).
    fn capped(mut self, room: MenuRoom) -> Self {
        self.most = room.most;
        self.max_h = (Self::height_of(&self.entries) > room.height()).then_some(room.height());
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        self.pick_edge();
        self
    }

    fn pick_edge(&mut self) {
        self.top_drags = self.origin.1 - self.y > self.full_bottom() - self.origin.1;
    }

    fn max_scroll(&self) -> f32 {
        (Self::height_of(&self.entries) - self.height()).max(0.0)
    }

    /// Scrolls its rows by `dy` DIPs (down for positive), easing there from where they're drawn (wheel notches in a
    /// row add up to one glide); false when it can't go that way (or doesn't scroll).
    pub fn scroll_by(&mut self, dy: f32) -> bool {
        let s = (self.scroll + dy).clamp(0.0, self.max_scroll());
        let moved = (s - self.scroll).abs() > 0.01;
        if moved {
            self.ease_scroll(s);
        }
        moved
    }

    /// Glides its rows to `to` from where they're drawn now.
    fn ease_scroll(&mut self, to: f32) {
        if motion::enabled() {
            self.scroll_from = self.scroll_now();
            self.scroll_at = Some(Instant::now());
        }
        self.scroll = to;
    }

    /// How far its rows are scrolled as drawn this frame.
    fn scroll_now(&self) -> f32 {
        match self.scroll_at {
            Some(at) if motion::enabled() => {
                let t = at.elapsed().as_secs_f32() * 1000.0 / MENU_SCROLL_MS;
                if t >= 1.0 { self.scroll } else { self.scroll_from + (self.scroll - self.scroll_from) * motion::scroll_ease(t) }
            }
            _ => self.scroll,
        }
    }

    fn scroll_moving(&self) -> bool {
        self.scroll_at.is_some_and(|at| motion::enabled() && at.elapsed().as_secs_f32() * 1000.0 < MENU_SCROLL_MS)
    }

    /// Its rows don't all fit: it has a scrollbar and fades out at its ends as the lists do, its search box staying
    /// put (2026-12-22 for the list of apps, 2026-12-23 for every menu; they had chevrons).
    fn barred(&self) -> bool {
        self.max_h.is_some()
    }

    /// The search box's height at the top of a barred menu, which its rows scroll under.
    fn head(&self) -> f32 {
        if self.barred() && matches!(self.entries.first(), Some(Entry::Field(..))) { MENU_FIELD_H } else { 0.0 }
    }

    /// A barred menu's scrollbar: its track, and its thumb's top and height.
    fn bar(&self) -> Option<(D2D_RECT_F, f32, f32)> {
        let max = self.max_scroll();
        if !self.barred() || max <= 0.0 {
            return None;
        }
        let b = self.bounds();
        let track = D2D_RECT_F { left: b.right - 4.0 - SCROLL_W, top: b.top + self.head() + 4.0, right: b.right - 4.0, bottom: b.bottom - 4.0 };
        let view = track.bottom - track.top;
        let h = (view * view / (view + max)).max(24.0).min(view);
        Some((track, track.top + self.scroll_now().min(max) / max * (view - h), h))
    }

    /// Where the scrollbar takes the pointer.
    pub fn bar_rect(&self) -> Option<D2D_RECT_F> {
        self.bar().map(|(t, _, _)| D2D_RECT_F { left: t.left - 2.0, right: t.right + 4.0, ..t })
    }

    pub fn bar_held(&self) -> bool {
        self.grab.is_some()
    }

    /// Its scrollbar or an edge of it is held, or its submenu's.
    pub fn held(&self) -> bool {
        self.bar_held() || self.edge_held() || self.sub.as_ref().is_some_and(|(_, s)| s.held())
    }

    /// Where its top or bottom edge takes the pointer, to be dragged; None for a drop-down, the edge by where it was
    /// opened, or a menu too short to be made shorter.
    pub fn edge_rect(&self, top: bool) -> Option<D2D_RECT_F> {
        let b = self.bounds();
        (self.sizable && top == self.top_drags && Self::height_of(&self.entries) > menu_least()).then_some(if top {
            D2D_RECT_F { top: b.top - MENU_EDGE_OUT, bottom: b.top + MENU_EDGE_IN[0], ..b }
        } else {
            D2D_RECT_F { top: b.bottom - MENU_EDGE_IN[1], bottom: b.bottom + MENU_EDGE_OUT, ..b }
        })
    }

    pub fn edge_held(&self) -> bool {
        self.resize.is_some()
    }

    /// The edge held: its top (true) or its bottom.
    pub fn held_edge(&self) -> Option<bool> {
        self.resize.map(|r| r.0)
    }

    /// Its bottom, or where it's gliding to.
    fn full_bottom(&self) -> f32 {
        self.y + self.full_height()
    }

    /// The tallest it can be made from its top or bottom edge: all its rows, or as far as the screen goes that way.
    fn tallest(&self, top: bool, bounds: D2D_RECT_F) -> f32 {
        let room = if top { self.full_bottom() - bounds.top - 4.0 } else { bounds.bottom - 4.0 - self.y };
        Self::height_of(&self.entries).min(room.max(menu_least()))
    }

    /// The top and bottom of it made `h` tall from its top or bottom edge.
    fn reach(&self, top: bool, h: f32) -> (f32, f32) {
        if top { (self.full_bottom() - h, self.full_bottom()) } else { (self.y, self.y + h) }
    }

    /// Makes it `h` tall by moving its top or bottom edge, the other staying put.
    fn set_edge(&mut self, top: bool, h: f32) {
        let at = self.reach(top, h).0;
        self.set_height(h);
        self.y = at;
    }

    /// A press on its top or bottom edge, which then follows the pointer (`edge_move`); true, and not held, when it's the
    /// second of a double-click.
    pub fn edge_press(&mut self, top: bool, y: f32, bounds: D2D_RECT_F) -> bool {
        let soon = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as u128;
        if self.edge_at.take().is_some_and(|(at, was)| at.elapsed().as_millis() < soon && (y - was).abs() < 4.0) {
            return true;
        }
        self.edge_at = Some((Instant::now(), y));
        self.close_sub();
        // Caught while it glides: it's where it's drawn.
        let b = self.bounds();
        self.settle = None;
        self.set_height(b.bottom - b.top);
        self.y = b.top;
        self.resize = Some((top, y - if top { b.top } else { b.bottom }, self.most));
        self.span = self.reach(top, self.tallest(top, bounds));
        false
    }

    /// The held edge follows the pointer; false when it isn't held. Showing all there is of a short menu says nothing
    /// about longer ones, so that never makes them shorter than they were.
    pub fn edge_move(&mut self, y: f32, bounds: D2D_RECT_F) -> bool {
        let Some((top, grab, before)) = self.resize else { return false };
        let tallest = self.tallest(top, bounds);
        let want = if top { self.full_bottom() - (y - grab) } else { y - grab - self.y };
        let h = want.clamp(menu_least().min(tallest), tallest);
        if (h - self.full_height()).abs() > 0.01 {
            self.most = if h >= tallest { before.max(h) } else { h };
            self.set_edge(top, h);
        }
        true
    }

    /// The edge let go: how tall menus may be from now on, if that changed.
    pub fn edge_release(&mut self) -> Option<f32> {
        let (_, _, before) = self.resize.take()?;
        ((self.most - before).abs() >= 0.5).then_some(self.most)
    }

    /// Eases to the height it has in `room` (the default again, its top or bottom edge double-clicked).
    pub fn edge_reset(&mut self, top: bool, room: MenuRoom) {
        let from = self.height();
        self.resize = None;
        self.settle = None;
        self.most = room.most;
        let to = self.tallest(top, room.bounds).min(room.most);
        self.span = self.reach(top, from.max(to));
        self.set_edge(top, to);
        self.settle = Some((top, motion::Settle::from(from)));
    }

    /// Makes it `h` tall, scrolling what doesn't fit.
    fn set_height(&mut self, h: f32) {
        self.max_h = (h < Self::height_of(&self.entries)).then_some(h);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        self.scroll_at = None;
    }

    /// How far its late rows have faded in, and the first of them; None once they're all there.
    fn arriving(&self) -> Option<(usize, f32)> {
        self.arrived.map(|(at, i)| (i, motion::progress(at))).filter(|(_, k)| *k < 1.0)
    }

    fn settling(&self) -> bool {
        self.settle.is_some_and(|(_, s)| s.moving())
    }

    /// A press on the scrollbar: the thumb is held where it was taken; elsewhere its middle jumps there.
    pub fn bar_press(&mut self, y: f32) {
        let Some((_, top, h)) = self.bar() else { return };
        self.close_sub();
        self.grab = Some(if y >= top && y < top + h { y - top } else { h / 2.0 });
        self.bar_move(y);
    }

    /// The held thumb follows the pointer; false when it isn't held.
    pub fn bar_move(&mut self, y: f32) -> bool {
        let (Some(held), Some((track, _, h))) = (self.grab, self.bar()) else { return false };
        self.scroll = ((y - held - track.top) / (track.bottom - track.top - h).max(1.0)).clamp(0.0, 1.0) * self.max_scroll();
        self.scroll_at = None;
        true
    }

    pub fn bar_release(&mut self) -> bool {
        self.grab.take().is_some()
    }

    /// How wide its rows are.
    fn row_w(&self) -> f32 {
        self.width - MENU_INSET * 2.0 - if self.barred() { MENU_BAR } else { 0.0 }
    }

    /// Where rows show, top and bottom: the panel less a search box that stays put.
    fn view(&self) -> (f32, f32) {
        let b = self.bounds();
        (b.top + self.head(), b.bottom)
    }

    /// A row's rect cut to the part that shows; None when hardly any of it does.
    fn shown(&self, r: D2D_RECT_F) -> Option<D2D_RECT_F> {
        let (top, bottom) = self.view();
        let r = D2D_RECT_F { top: r.top.max(top), bottom: r.bottom.min(bottom), ..r };
        (r.bottom - r.top > 4.0).then_some(r)
    }

    /// Scrolls so entry `i` shows whole.
    pub fn reveal(&mut self, i: usize) {
        if self.max_h.is_none() {
            return;
        }
        let y: f32 = MENU_PAD_TOP + self.entries.iter().take(i).map(entry_h).sum::<f32>();
        let h = self.entries.get(i).map_or(0.0, entry_h);
        let mut to = self.scroll;
        // Clear of the search box and the fades.
        let (above, below) = (self.head() + MENU_SHADE, MENU_SHADE);
        if y - above < to {
            to = y - above;
        } else if y + h + below > to + self.height() {
            to = y + h + below - self.height();
        }
        let to = to.clamp(0.0, self.max_scroll());
        if (to - self.scroll).abs() > 0.01 {
            self.ease_scroll(to);
        }
    }

    /// The first row the keys can pick.
    pub fn first_pick(&self) -> Option<usize> {
        self.entries.iter().position(|e| matches!(e, Entry::Item(it) if it.enabled) || matches!(e, Entry::Sub(..)))
    }

    /// Entry `i` opens a submenu.
    pub fn is_sub(&self, i: usize) -> bool {
        matches!(self.entries.get(i), Some(Entry::Sub(..)))
    }

    /// `room` as this menu goes by it.
    fn room(&self, room: MenuRoom) -> MenuRoom {
        if self.sizable { room } else { room.plain() }
    }

    /// Opens entry `i`'s submenu beside its row (to the right, else the left), inside `room`.
    pub fn open_sub(&mut self, g: &Gfx, i: usize, room: MenuRoom) {
        let room = self.room(room);
        let bounds = room.bounds;
        let Some(Entry::Sub(_, _, entries)) = self.entries.get(i) else { return };
        let Some((_, row)) = self.item_rects().into_iter().find(|(k, _)| *k == i) else { return };
        let entries = entries.clone();
        let width = Self::natural_width(g, &entries, room.height());
        let h = Self::height_of(&entries).min(room.height());
        let panel = self.bounds();
        let (mut x, mut ox) = (panel.right - 2.0, panel.right - 2.0);
        // To the right wherever there's room, a menu hung by its right edge's too.
        if x + width > bounds.right - 4.0 {
            x = (panel.left + 2.0 - width).max(bounds.left + 4.0);
            ox = x + width;
        }
        let y = (row.top - MENU_PAD_TOP).min(bounds.bottom - 4.0 - h).max(bounds.top + 4.0);
        let oy = (row.top - MENU_PAD_TOP).clamp(y, y + h);
        self.close_sub();
        let mut sub = Self::make(entries, x, y, width, (ox, oy)).capped(room);
        sub.sizable = self.sizable;
        self.sub = Some((i, Box::new(sub)));
    }

    /// The menu `n` submenus in from this one (0 is this one).
    pub fn level(&self, n: usize) -> Option<&Menu<A>> {
        if n == 0 { Some(self) } else { self.sub.as_ref()?.1.level(n - 1) }
    }

    pub fn level_mut(&mut self, n: usize) -> Option<&mut Menu<A>> {
        if n == 0 { Some(self) } else { self.sub.as_mut()?.1.level_mut(n - 1) }
    }

    /// How many submenus are out, one from another.
    pub fn depth(&self) -> usize {
        self.sub.as_ref().map_or(0, |(_, s)| 1 + s.depth())
    }

    /// The level the keys are on: the innermost submenu with a row picked.
    pub fn key_level(&self) -> usize {
        self.sub.as_ref().filter(|(_, s)| s.cursor.is_some()).map_or(0, |(_, s)| 1 + s.key_level())
    }

    /// Closes the submenu, which then plays its opening backwards.
    pub fn close_sub(&mut self) {
        if let Some((_, mut s)) = self.sub.take() {
            s.close();
            self.sub_out.retain(|o| !o.gone());
            self.sub_out.push(s);
        }
    }

    /// Starts closing: the caller keeps drawing it (no longer hit-tested) until `gone`.
    pub fn close(&mut self) {
        if self.closing.is_none() {
            self.closing = Some((Instant::now(), motion::popup(self.opened)));
        }
        self.close_sub();
    }

    /// New entries for the open menu (rows that arrived late: Windows' own items, `shellmenu`), the menu kept
    /// where it is, as wide as the widest of old and new, and nudged up if it now runs off the bottom. An open
    /// submenu closes (its entry may have moved).
    pub fn regrow(&mut self, g: &Gfx, entries: Vec<Entry<A>>, room: MenuRoom) {
        if self.closing.is_some() {
            return;
        }
        let room = self.room(room);
        let bounds = room.bounds;
        self.close_sub();
        let width = Self::natural_width(g, &entries, room.height()).max(self.width);
        if self.leftward {
            self.x = (self.x + self.width - width).max(bounds.left + 4.0);
        }
        if self.x + width > bounds.right - 4.0 {
            self.x = (bounds.right - 4.0 - width).max(bounds.left + 4.0);
        }
        self.width = width;
        let loading = |rows: &[Entry<A>]| rows.iter().position(|e| matches!(e, Entry::Loading));
        self.arrived = loading(&self.entries).filter(|_| loading(&entries).is_none()).map(|i| (Instant::now(), i));
        self.entries = entries;
        // Held by an edge, it's as tall as it's being made.
        if !self.edge_held() {
            self.most = room.most;
        }
        // Gliding from its top, it's where it's drawn.
        self.y = self.top();
        self.settle = None;
        // Where it is, if there's room below for ten rows or all of it: the new rows run on down and scroll, and
        // nothing already there moves from under the pointer. Else nudged up, as tall as it may be.
        let want = Self::height_of(&self.entries).min(room.height()).min(self.most);
        let below = bounds.bottom - 4.0 - self.y;
        if below >= want.min(menu_row() * 10.0) {
            self.set_height(want.min(below));
        } else {
            self.set_height(want);
            self.y = (bounds.bottom - 4.0 - want).max(bounds.top + 4.0);
        }
        if !self.edge_held() {
            self.pick_edge();
        }
        self.cursor = self.cursor.filter(|&c| c < self.entries.len());
    }

    /// Done closing: nothing left to draw.
    pub fn gone(&self) -> bool {
        self.closing.is_some_and(|(at, _)| motion::popup(at) >= 1.0) && self.sub_out.iter().all(|s| s.gone())
    }

    /// How open it is, 0 to 1: opening, or closing back down.
    fn openness(&self) -> f32 {
        match self.closing {
            Some((at, from)) => from * (1.0 - motion::popup(at)),
            None => motion::popup(self.opened),
        }
    }

    /// A right-click menu with its top-left at (x, y) (the pointer), flipped to stay inside `room`. They're all as wide.
    pub fn open(entries: Vec<Entry<A>>, x: f32, y: f32, room: MenuRoom) -> Menu<A> {
        let bounds = room.bounds;
        let width = menu_w();
        let h = Self::height_of(&entries).min(room.height());
        let (mut mx, mut my) = (x, y);
        if mx + width > bounds.right - 4.0 {
            mx = (x - width).max(bounds.left + 4.0);
        }
        if my + h > bounds.bottom - 4.0 {
            my = (y - h).max(bounds.top + 4.0);
        }
        // (A press past the work area: on what a full screen window shows where the taskbar is.)
        mx = mx.min(bounds.right - 4.0 - width).max(bounds.left + 4.0);
        my = my.min(bounds.bottom - 4.0 - h).max(bounds.top + 4.0);
        // It grows from the pointer, wherever that is on it: a long menu pushed against the screen's
        // top, fitting neither below nor above the pointer, grew from its far corner before, nowhere near the click.
        let origin = (x.clamp(mx, mx + width), y.clamp(my, my + h));
        Self::make(entries, mx, my, width, origin).capped(room)
    }

    /// A menu hanging 4 DIPs below `anchor` (a drop-down, the sort button), at least as wide as it; above it
    /// when there's no room below.
    pub fn below(g: &Gfx, entries: Vec<Entry<A>>, anchor: D2D_RECT_F, room: MenuRoom) -> Menu<A> {
        Self::hung(g, entries, anchor, room, false)
    }

    /// `below`, its right edge at the anchor's: it comes out to the left.
    pub fn below_end(g: &Gfx, entries: Vec<Entry<A>>, anchor: D2D_RECT_F, room: MenuRoom) -> Menu<A> {
        Self::hung(g, entries, anchor, room, true)
    }

    fn hung(g: &Gfx, entries: Vec<Entry<A>>, anchor: D2D_RECT_F, room: MenuRoom, end: bool) -> Menu<A> {
        let room = room.plain();
        let bounds = room.bounds;
        let width = Self::natural_width(g, &entries, room.height()).max((anchor.right - anchor.left).ceil());
        let h = Self::height_of(&entries).min(room.height());
        let (mut x, mut ox) = (anchor.left, anchor.left);
        if end || x + width > bounds.right - 4.0 {
            x = (anchor.right - width).max(bounds.left + 4.0);
            ox = x + width;
        }
        let (y, oy) = if anchor.bottom + 4.0 + h > bounds.bottom - 4.0 && anchor.top - 4.0 - h >= bounds.top {
            (anchor.top - 4.0 - h, anchor.top - 4.0)
        } else {
            (anchor.bottom + 4.0, anchor.bottom + 4.0)
        };
        let y = y.min(bounds.bottom - 4.0 - h).max(bounds.top + 4.0);
        let mut m = Self::make(entries, x, y, width, (ox, oy.clamp(y, y + h))).capped(room);
        m.sizable = false;
        m.leftward = end;
        m
    }

    fn height_of(entries: &[Entry<A>]) -> f32 {
        MENU_PAD_TOP + MENU_PAD_BOTTOM + entries.iter().map(entry_h).sum::<f32>()
    }

    /// How tall it is, or is gliding to.
    fn full_height(&self) -> f32 {
        let h = Self::height_of(&self.entries);
        self.max_h.map_or(h, |m| m.min(h))
    }

    pub fn height(&self) -> f32 {
        let to = self.full_height();
        self.settle.map_or(to, |(_, s)| s.value(to))
    }

    /// Its top as drawn: gliding from its top edge, its bottom stays put.
    fn top(&self) -> f32 {
        self.top_at(self.height())
    }

    fn top_at(&self, height: f32) -> f32 {
        match self.settle {
            Some((true, _)) => self.y + self.full_height() - height,
            _ => self.y,
        }
    }

    pub fn bounds(&self) -> D2D_RECT_F {
        // (Read once: a moment later it's another height while it glides, and the edge that stays put moved.)
        let h = self.height();
        rect(self.x, self.top_at(h), self.width, h)
    }

    /// Everything of it that's drawn: the menu (with the room it's being resized in), its open submenu and those still
    /// fading out.
    pub fn drawn_bounds(&self) -> D2D_RECT_F {
        let mut own = self.bounds();
        if self.edge_held() || self.settling() {
            own.top = own.top.min(self.span.0);
            own.bottom = own.bottom.max(self.span.1);
        }
        let subs = self.sub.iter().map(|(_, s)| s).chain(self.sub_out.iter().filter(|s| !s.gone()));
        subs.map(|s| s.drawn_bounds()).fold(own, |a, b| D2D_RECT_F {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        })
    }

    /// Still opening or closing (or a submenu is): draw again next frame.
    pub fn moving(&self) -> bool {
        let own = match self.closing {
            Some((at, _)) => motion::popup(at) < 1.0,
            None => motion::popup(self.opened) < 1.0,
        };
        own || self.scroll_moving() || self.settling() || self.arriving().is_some() || self.entries.iter().any(|e| matches!(e, Entry::Loading)) || self.sub.as_ref().is_some_and(|(_, s)| s.moving()) || self.sub_out.iter().any(|s| s.moving())
    }

    /// Item rects, by entry index.
    pub fn item_rects(&self) -> Vec<(usize, D2D_RECT_F)> {
        let mut y = self.top() + MENU_PAD_TOP - self.scroll_now();
        let mut out = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            match e {
                Entry::Item(_) | Entry::Sub(..) => {
                    if let Some(r) = self.shown(rect(self.x + MENU_INSET, y, self.row_w(), menu_row())) {
                        out.push((i, r));
                    }
                    y += menu_row();
                }
                e => y += entry_h(e),
            }
        }
        out
    }

    /// Each swatch's rect: (entry, swatch, rect). A stepper's minus and plus count as its swatches 0 and 1.
    pub fn swatch_rects(&self) -> Vec<(usize, usize, D2D_RECT_F)> {
        let mut y = self.top() + MENU_PAD_TOP - self.scroll_now();
        let mut out = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            if let Entry::Swatches(s) = e {
                for k in 0..s.len() {
                    let cell = rect(self.x + MENU_INSET + 4.0 + k as f32 * SWATCH_CELL, y + (MENU_SWATCHES - SWATCH_CELL) / 2.0, SWATCH_CELL, SWATCH_CELL);
                    out.extend(self.shown(cell).map(|r| (i, k, r)));
                }
            }
            if let Entry::Stepper(s) = e {
                let (minus, plus) = self.stepper_buttons(y);
                if s.dec.is_some() {
                    out.extend(self.shown(minus).map(|r| (i, 0, r)));
                }
                if s.inc.is_some() {
                    out.extend(self.shown(plus).map(|r| (i, 1, r)));
                }
            }
            y += entry_h(e);
        }
        out
    }

    /// A stepper's box on the row at `y`, and its minus and plus buttons.
    fn stepper_box(&self, y: f32) -> D2D_RECT_F {
        rect(self.x + MENU_INSET + self.row_w() - 5.0 - STEPPER_W, y + (menu_row() - STEPPER_H) / 2.0, STEPPER_W, STEPPER_H)
    }

    fn stepper_buttons(&self, y: f32) -> (D2D_RECT_F, D2D_RECT_F) {
        stepper_buttons(self.stepper_box(y))
    }

    pub fn swatch_action(&self, i: usize, k: usize) -> Option<A> {
        match self.entries.get(i) {
            Some(Entry::Swatches(s)) => s.get(k).map(|(a, _, _)| *a),
            Some(Entry::Stepper(s)) => if k == 0 { s.dec } else { s.inc },
            _ => None,
        }
    }

    /// Entry `i` is a stepper (its buttons leave the menu open).
    pub fn is_stepper(&self, i: usize) -> bool {
        matches!(self.entries.get(i), Some(Entry::Stepper(_)))
    }

    /// The action of entry `index`, or of the open submenu's entry `index - MENU_SUB`.
    pub fn action_at(&self, index: usize) -> Option<A> {
        if index >= MENU_SUB {
            return self.sub.as_ref()?.1.action_at(index - MENU_SUB);
        }
        match self.entries.get(index) {
            Some(Entry::Item(i)) if i.enabled => Some(i.action),
            _ => None,
        }
    }

    /// Moves the keyboard cursor to the next enabled item in a direction.
    pub fn move_cursor(&mut self, down: bool) {
        let items: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (matches!(e, Entry::Item(it) if it.enabled) || matches!(e, Entry::Sub(..))).then_some(i))
            .collect();
        if items.is_empty() {
            return;
        }
        let pos = self.cursor.and_then(|c| items.iter().position(|&i| i == c));
        let next = match (pos, down) {
            (None, true) => 0,
            (None, false) => items.len() - 1,
            (Some(p), true) => (p + 1) % items.len(),
            (Some(p), false) => (p + items.len() - 1) % items.len(),
        };
        self.cursor = Some(items[next]);
        self.reveal(items[next]);
    }

    /// Draws the menu. `hover` is the entry under the pointer, `swatch` the swatch.
    pub fn draw(&self, g: &Gfx, hover: Option<usize>, swatch: Option<(usize, usize)>) {
        self.draw_with(g, hover, swatch, &|_, _| {});
    }

    /// The search box row's box (`Entry::Field` at entry `i`, its row at `y`): from the menu's top edge when it's the
    /// first entry, down to the menu's top padding above the next row.
    fn field_box_at(panel: D2D_RECT_F, i: usize, y: f32, width: f32) -> D2D_RECT_F {
        let top = if i == 0 { panel.top } else { y };
        rect(panel.left, top, width, y + MENU_FIELD_H - MENU_PAD_TOP - top)
    }

    /// Where its `TextField` goes (its text starts `FIELD_PAD` in, where the rows' labels start): 30 tall, centred.
    fn field_text_at(b: D2D_RECT_F, icons: bool) -> D2D_RECT_F {
        let tx = b.left + if icons { MENU_LABEL_X_ICONS } else { MENU_LABEL_X } - FIELD_PAD;
        let cy = (b.top + b.bottom) / 2.0;
        rect(tx, cy - 15.0, (b.right - 4.0 - tx).max(0.0), 30.0)
    }

    /// The search box row's box and its text box's rect, where they're drawn now (hits, presses and drags).
    pub fn field_rects(&self) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
        let panel = self.bounds();
        let icons = icon_column(&self.entries);
        let mut y = panel.top + MENU_PAD_TOP - self.scroll_now();
        for (i, e) in self.entries.iter().enumerate() {
            if let Entry::Field(..) = e {
                let y = if self.barred() && i == 0 { panel.top + MENU_PAD_TOP } else { y };
                let b = Self::field_box_at(panel, i, y, self.width);
                return Some((b, Self::field_text_at(b, icons)));
            }
            y += entry_h(e);
        }
        None
    }

    /// `draw`, with `field` drawing a search box row's text (its rect given), inside the menu's fade.
    pub fn draw_with(&self, g: &Gfx, hover: Option<usize>, swatch: Option<(usize, usize)>, field: &dyn Fn(&Gfx, D2D_RECT_F)) {
        for s in self.sub_out.iter().filter(|s| !s.gone()) {
            s.draw(g, None, None);
        }
        let e = self.openness();
        if e <= 0.0 && self.closing.is_some() {
            return;
        }
        let raised = theme::raised();
        g.push_fade(e, 0.94 + 0.06 * e, self.origin.0, self.origin.1);
        let panel = self.bounds();
        shadow(g, panel, R_SURFACE);
        g.fill_round(panel, R_SURFACE, rgb(raised.popup));
        stroke(g, panel, R_SURFACE, rgb(raised.divider));
        let icons = icon_column(&self.entries);
        let checks = self.entries.iter().any(|e| matches!(e, Entry::Item(i) if i.check.is_some()));
        let label_x = if icons { MENU_LABEL_X_ICONS } else { MENU_LABEL_X };
        let mut y = panel.top + MENU_PAD_TOP - self.scroll_now();
        let (view_top, view_bottom) = self.view();
        let view = rect(panel.left, view_top, panel.right - panel.left, view_bottom - view_top);
        let barred = self.barred();
        let open_view = || {
            g.push_clip(view);
            if barred {
                let (above, below) = (self.scroll_now(), self.max_scroll() - self.scroll_now());
                let shade = |past: f32| (past / 24.0).clamp(0.0, 1.0) * MENU_SHADE;
                g.push_vfade_layer(view, shade(above), shade(below));
            }
        };
        let close_view = || {
            if barred {
                g.pop_layer();
            }
            g.pop_clip();
        };
        // A row still loading: a turning arc in the icon's place, and a bar of a label's length (varied by row), as
        // faint as each other.
        let placeholder = |i: usize, y: f32, k: f32| {
            let faint = faded(rgb(raised.placeholder), 0.28 * k);
            let (cx, cy) = (panel.left + MENU_ICON_X + 8.0, y + menu_row() / 2.0);
            // (Still, with Windows' animation effects off.)
            let turn = if !motion::enabled() { 0.0 } else { 1.0 } * self.opened.elapsed().as_secs_f32() * std::f32::consts::TAU * 1.1;
            let pts: Vec<(f32, f32)> = (0..=18).map(|k| {
                let a = turn + k as f32 / 18.0 * std::f32::consts::PI * 1.5;
                (cx + 5.0 * a.cos(), cy + 5.0 * a.sin())
            }).collect();
            g.polyline(&pts, faint, 1.6);
            let share = [0.55, 0.4, 0.65, 0.45, 0.5, 0.35][i % 6];
            let bw = ((self.row_w() - label_x - 8.0) * share).max(24.0);
            g.fill_round(rect(panel.left + label_x, cy - 4.0, bw, 8.0), 4.0, faint);
        };
        // From side to side, or up to the scrollbar.
        let divider = |y: f32| {
            let w = if barred { MENU_INSET + self.row_w() } else { self.width - 1.0 } - 1.0;
            g.hline(panel.left + 1.0, g.snap((y + MENU_SEP / 2.0).floor()), w, rgb(raised.divider));
        };
        open_view();
        let arriving = self.arriving();
        let mut fading = false;
        for (i, en) in self.entries.iter().enumerate() {
            if let Some((_, k)) = arriving.filter(|a| a.0 == i) {
                // The late rows fade in together while the placeholders they replace fade out; the dividers stay.
                let mut y = y;
                for (i, e) in self.entries.iter().enumerate().skip(i) {
                    if matches!(e, Entry::Separator) {
                        divider(y);
                    } else {
                        placeholder(i, y, 1.0 - k);
                    }
                    y += entry_h(e);
                }
                g.push_fade(k, 1.0, 0.0, 0.0);
                fading = true;
            }
            let it = match en {
                Entry::Sub(glyph, text, _) => {
                    // Lit while the pointer's on it or its submenu is open; a chevron at the right.
                    let row = rect(panel.left + MENU_INSET, y, self.row_w(), menu_row());
                    let open = self.sub.as_ref().is_some_and(|(k, _)| *k == i);
                    let hot = hover == Some(i) || open || (hover.is_none() && self.cursor == Some(i));
                    if hot {
                        g.fill_round(row, R_SMALL, ghost_fill(raised, 1.0));
                    }
                    let fg = rgb(raised.text);
                    if let Some(glyph) = glyph {
                        g.text(&[*glyph], &g.fonts.body_icons, rect(panel.left + MENU_ICON_X, y, 16.0, menu_row()), rgb(raised.icon), Align::Center);
                    }
                    label(g, text, &g.fonts.body, rect(panel.left + label_x, y, row.right - 24.0 - panel.left - label_x, menu_row()), fg, Align::Left);
                    g.text(&[0xE76C], &g.fonts.small_icons, rect(row.right - 21.0, y, 16.0, menu_row()), fg, Align::Center);
                    y += menu_row();
                    continue;
                }
                Entry::Separator => {
                    divider(y);
                    y += MENU_SEP;
                    continue;
                }
                Entry::Heading(text) => {
                    label(g, text, &g.fonts.body, rect(panel.left + MENU_LABEL_X, y + 2.0, self.width - MENU_LABEL_X - 14.0, menu_row()), rgb(raised.placeholder), Align::Left);
                    y += menu_row();
                    continue;
                }
                Entry::Field(text, placeholder) => {
                    // The menu's whole top is the box (no box inside the menu's box): a magnifier
                    // where the rows' icons are, the text where their labels start, drawn by the owner's real
                    // `TextField` (`field`: caret, selection, the streak), the divider under.
                    // Filled a step darker than the menu (the text boxes' own colour), its top
                    // corners the menu's, a divider along its foot, then the menu's top padding to the first row.
                    let pinned = barred && i == 0;
                    if pinned {
                        close_view();
                    }
                    let b = Self::field_box_at(panel, i, if pinned { panel.top + MENU_PAD_TOP } else { y }, self.width);
                    g.push_clip(b);
                    g.fill_round(rect(b.left, b.top, b.right - b.left, b.bottom - b.top + 16.0), R_SURFACE, rgb(raised.field));
                    // The menu's outline again over it (the fill covered its top and sides).
                    stroke(g, panel, R_SURFACE, rgb(raised.divider));
                    g.pop_clip();
                    g.hline(panel.left + 1.0, g.snap(b.bottom) - g.px(), self.width - 2.0, rgb(raised.divider));
                    g.text(&[0xE721], &g.fonts.body_icons, rect(panel.left + MENU_ICON_X, b.top, 16.0, b.bottom - b.top), rgb(raised.icon), Align::Center);
                    let tr = Self::field_text_at(b, icons);
                    if text.is_empty() {
                        label(g, placeholder, &g.fonts.body, D2D_RECT_F { left: tr.left + FIELD_PAD, ..tr }, rgb(raised.placeholder), Align::Left);
                    }
                    field(g, tr);
                    if pinned {
                        open_view();
                    }
                    y += MENU_FIELD_H;
                    continue;
                }
                Entry::Loading => {
                    placeholder(i, y, 1.0);
                    y += menu_row();
                    continue;
                }
                Entry::Swatches(s) => {
                    for (k, &(_, colour, on)) in s.iter().enumerate() {
                        let cell = rect(panel.left + MENU_INSET + 4.0 + k as f32 * SWATCH_CELL, y + (MENU_SWATCHES - SWATCH_CELL) / 2.0, SWATCH_CELL, SWATCH_CELL);
                        let (cx, cy) = ((cell.left + cell.right) / 2.0, (cell.top + cell.bottom) / 2.0);
                        let hot = swatch == Some((i, k));
                        let d = if hot { 16.0 } else { 14.0 };
                        g.fill_round(rect(cx - d / 2.0, cy - d / 2.0, d, d), d / 2.0, rgb(colour));
                        if on {
                            g.outline_round(rect(cx - 10.0, cy - 10.0, 20.0, 20.0), 10.0, rgb(raised.text), 1.5);
                        }
                    }
                    y += MENU_SWATCHES;
                    continue;
                }
                Entry::Stepper(s) => {
                    label(g, &s.label, &g.fonts.body, rect(panel.left + label_x, y, self.stepper_box(y).left - 8.0 - panel.left - label_x, menu_row()), rgb(raised.text), Align::Left);
                    let hot = [0, 1].map(|k| if swatch == Some((i, k)) { 1.0 } else { 0.0 });
                    stepper(g, self.stepper_box(y), &s.value, [s.dec.is_some(), s.inc.is_some()], hot);
                    y += menu_row();
                    continue;
                }
                Entry::Item(it) => it,
            };
            let row = rect(panel.left + MENU_INSET, y, self.row_w(), menu_row());
            let hot = it.enabled && (hover == Some(i) || (hover.is_none() && self.cursor == Some(i)));
            // The row under the pointer or the keys: the ghost wash; the current choice: the accent tint (the
            // controls audit, 2026-12-14: no solid accent rows).
            if it.current {
                g.fill_round(row, R_SMALL, on_fill(raised));
            }
            if hot {
                g.fill_round(row, R_SMALL, ghost_fill(raised, 1.0));
            }
            let fg = if it.current && it.enabled {
                on_ink(raised)
            } else if it.enabled {
                rgb(raised.text)
            } else {
                // The icon, the name and the shortcut alike (the name alone looked dimmed).
                faded(rgb(raised.text), DISABLED_INK)
            };
            let ir = rect(panel.left + MENU_ICON_X, y, 16.0, menu_row());
            let shell = it.icon.as_ref().map(|k| crate::shell_icons::get(k, (16.0 * g.dpi / 96.0).round() as u32));
            if let (Some(crate::shell_icons::Lookup::Ready(icon)), Some(kind)) = (&shell, &it.icon) {
                g.draw_icon(icon, ir, 16.0, if it.enabled { 1.0 } else { DISABLED_INK } * crate::shell_icons::fade(kind), it.tint);
            } else if matches!(shell, Some(crate::shell_icons::Lookup::Pending)) {
                // Loading: nothing yet (it redraws when it arrives).
            } else if let Some(glyph) = it.glyph {
                let ic = if !it.enabled || it.current { fg } else { it.tint.map_or(rgb(raised.icon), rgb) };
                if glyph == 0xEA3B && it.tint.is_some() {
                    let c = it.tint.map_or(fg, rgb);
                    g.fill_round(rect(panel.left + MENU_ICON_X + 3.0, y + (menu_row() - 10.0) / 2.0, 10.0, 10.0), 5.0, c);
                } else {
                    g.text(&[glyph], &g.fonts.body_icons, rect(panel.left + MENU_ICON_X, y, 16.0, menu_row()), ic, Align::Center);
                }
            }
            let mut right = row.right - 7.0;
            if checks {
                let b = rect(row.right - 5.0 - 16.0, y + (menu_row() - 16.0) / 2.0, 16.0, 16.0);
                match it.check {
                    Some(true) => {
                        g.fill_round(b, R_TICK, faded(rgb(raised.accent), if it.enabled { 1.0 } else { 0.45 }));
                        let tick = rgb(raised.on_accent);
                        // Drawn, not the font's tick: a heavier stroke.
                        let (x, y) = (b.left, b.top);
                        g.polyline(&[(x + 4.2, y + 8.3), (x + 6.9, y + 11.0), (x + 11.9, y + 5.6)], tick, 1.9);
                    }
                    Some(false) => g.fill_round(b, R_TICK, track_fill(raised, if hot { 0.5 } else { 0.0 })),
                    None => {}
                }
                // A row without a box gives up the room kept for one when its label would be cut short for it.
                let needs = it.accel.map_or(0.0, |a| g.measure(&wide(a), &g.fonts.caption) + 10.0) + g.measure(&wide(&it.label), &g.fonts.body);
                if it.check.is_some() || panel.left + label_x + needs <= b.left - 8.0 {
                    right = b.left - 8.0;
                }
            }
            if let Some(a) = it.accel {
                let hc = if it.enabled { rgb(raised.label) } else { fg };
                label(g, a, &g.fonts.caption, rect(right - 200.0, y, 200.0, menu_row()), hc, Align::Right);
                right -= g.measure(&wide(a), &g.fonts.caption) + 10.0;
            }
            // Up to its box and shortcut, an ellipsis where it's longer.
            label(g, &it.label, &g.fonts.body, rect(panel.left + label_x, y, (right - panel.left - label_x).max(0.0), menu_row()), fg, Align::Left);
            y += menu_row();
        }
        if fading {
            g.pop_fade();
        }
        close_view();
        if let Some((track, top, h)) = self.bar() {
            scroll_thumb(g, rect(track.left, top, SCROLL_W, h), self.bar_lit);
        }
        // The edge under the pointer lights, to show it drags, in the accent while it's held: a line along the straight of
        // it, short of the corners, with no glow round it.
        for top in [false, true] {
            let lit = self.edge_lit[top as usize];
            if lit > 0.0 {
                let (c, a) = if self.held_edge() == Some(top) { (raised.accent, 0.9) } else { (raised.ink, 0.5) };
                g.edge_line(panel, R_SURFACE, top, c, a * lit);
            }
        }
        g.pop_fade();
    }
}

// --- Drop-down, switch, theme chip -------------------------------------------------------------------

/// A closed drop-down: the value and a chevron in a tonal box, a step stronger while hovered or its menu is open.
pub fn dropdown(g: &Gfx, r: D2D_RECT_F, value: &str, s: &State, open: bool) {
    let step = if s.pressed { 2.0 } else if open { 1.0 } else { s.hover };
    if step > 0.0 {
        g.fill_round(r, CONTROL_R, ghost_fill(theme::t(), step));
    }
    dropdown_value(g, r, value);
}

/// The same with its box always showing, for one beside others that do (Appearance's themes).
pub fn dropdown_filled(g: &Gfx, r: D2D_RECT_F, value: &str, s: &State, open: bool) {
    g.fill_round(r, CONTROL_R, control_fill_at(theme::t(), if s.pressed { 2.0 } else if open { 1.0 } else { s.hover }));
    dropdown_value(g, r, value);
}

fn dropdown_value(g: &Gfx, r: D2D_RECT_F, value: &str) {
    let t = theme::t();
    label(g, value, &g.fonts.body, rect(r.left + 10.0, r.top, (r.right - r.left - DROPDOWN_ROOM).max(0.0), r.bottom - r.top), rgb(t.text), Align::Left);
    g.text(&[0xE70D], &g.fonts.caption_icons, rect(r.right - 24.0, r.top, 20.0, r.bottom - r.top), rgb(t.text), Align::Center);
}

/// What a drop-down has beside its value: its padding and the chevron.
const DROPDOWN_ROOM: f32 = 36.0;

/// How wide a drop-down is with `value` in it.
pub fn dropdown_width(g: &Gfx, value: &str) -> f32 {
    (g.measure(&wide(value), &g.fonts.body) + 1.0 + DROPDOWN_ROOM).ceil()
}

pub const SWITCH_W: f32 = 36.0;
pub const SWITCH_H: f32 = 20.0;

/// A switch's knob: 14 DIPs, 3 in from the track's ends, `on` 0..1 along it; pressed, it stretches 4 DIPs toward
/// where it will go, `press` 0..1 easing it there (it was all at once, so the press looked like a
/// slide caught a few frames in).
fn switch_knob(g: &Gfx, r: D2D_RECT_F, on: f32, press: f32, c: D2D1_COLOR_F) {
    let w = 14.0 + 4.0 * press;
    let x = r.left + 3.0 + (SWITCH_W - 6.0 - w) * on;
    g.fill_round(rect(x, r.top + 3.0, w, 14.0), 7.0, c);
}

/// The knob's colour on a track that's off: the text's on the dark themes, white on the light ones.
fn knob_off(t: &Theme) -> u32 {
    if t.dark { t.text } else { 0xFFFFFF }
}

/// The track of a switch: off, `track_fill`; on, the accent (a touch lighter hovered, deeper pressed), `on` 0..1.
fn switch_track(g: &Gfx, r: D2D_RECT_F, on: f32, s: &State, press: f32, t: &Theme) {
    let off = track_fill(t, s.hover + (2.0 - s.hover) * press);
    if on < 1.0 {
        g.fill_round(r, 10.0, off);
    }
    if on > 0.0 {
        let up = mix(t.accent, 0xFFFFFF, 0.14 * s.hover);
        let down = mix(t.accent, 0x000000, 0.16);
        let acc = D2D1_COLOR_F { r: up.r + (down.r - up.r) * press, g: up.g + (down.g - up.g) * press, b: up.b + (down.b - up.b) * press, a: on };
        g.fill_round(r, 10.0, acc);
    }
}

/// A switch's track and knob in `r` (36 x 20), `on` eased 0..1 so the knob slides and the track fills: off, the
/// track ink; on, the accent. No outline either way (the controls audit). `press` 0..1: the press
/// eased in (`switch_knob`).
pub fn toggle_switch(g: &Gfx, r: D2D_RECT_F, on: f32, s: &State, press: f32) {
    let t = theme::t();
    let r = snapped(g, r);
    switch_track(g, r, on, s, press, t);
    let off = rgb(knob_off(t));
    let onc = rgb(t.on_accent);
    let c = D2D1_COLOR_F { r: off.r + (onc.r - off.r) * on, g: off.g + (onc.g - off.g) * on, b: off.b + (onc.b - off.b) * on, a: 1.0 };
    switch_knob(g, r, on, press, c);
}

/// A boxed button with a glyph before its label, both centred (an empty label: just the glyph).
pub fn icon_label_button(g: &Gfx, r: D2D_RECT_F, glyph: u16, text: &str, kind: Kind, s: &State) {
    let fg = button_frame(g, r, kind, s);
    let tw = if text.is_empty() { 0.0 } else { 8.0 + g.measure(&wide(text), &g.fonts.body).ceil() };
    let x = g.snap(r.left + (r.right - r.left - 16.0 - tw) / 2.0);
    g.text(&[glyph], &g.fonts.icons, rect(x, r.top, 16.0, r.bottom - r.top), fg, Align::Center);
    if !text.is_empty() {
        // Centred in the box as it is: Inter's capitals then centre within half a pixel of the icon. (VEIL's screenshot app
        // nudges its labels a pixel up; here that sat the text visibly high beside the icon.)
        label(g, text, &g.fonts.body, rect(x + 24.0, r.top, tw, r.bottom - r.top), fg, Align::Left);
    }
}

/// How wide `icon_label_button` needs to be for `text`.
pub fn icon_label_width(g: &Gfx, text: &str) -> f32 {
    let tw = if text.is_empty() { 0.0 } else { 8.0 + g.measure(&wide(text), &g.fonts.body).ceil() };
    (16.0 + tw + 28.0).max(32.0)
}

// --- Tooltips ----------------------------------------------------------------------------------------

pub const TOOLTIP_DELAY_MS: u32 = 550;

/// The widest a tooltip's text runs before it goes on to another line.
const TOOLTIP_MAX_W: f32 = 520.0;

/// `line` in as many lines as fit in `room`: broken after a space, or a file name's or a path's punctuation, where there's one
/// in the last third of a line, else anywhere.
fn broken(g: &Gfx, line: &str, room: f32) -> Vec<String> {
    let fits = |s: &[char]| g.measure(&wide(&s.iter().collect::<String>()), &g.fonts.caption) <= room;
    let mut left: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    while !fits(&left) && left.len() > 1 {
        // The most characters that fit.
        let (mut lo, mut hi) = (1, left.len());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if fits(&left[..mid]) { lo = mid } else { hi = mid }
        }
        let at = (lo * 2 / 3..lo).rev().find(|&i| matches!(left[i], ' ' | '-' | '_' | '.' | '\\' | '/' | ',')).map_or(lo, |i| i + 1);
        out.push(left[..at].iter().collect::<String>().trim_end().to_string());
        left.drain(..at);
    }
    out.push(left.into_iter().collect());
    out
}

/// A tooltip under (or above, near the bottom edge) an anchor rect, clamped into `bounds`.
pub fn tooltip(g: &Gfx, text: &str, anchor: D2D_RECT_F, bounds: D2D_RECT_F) {
    let raised = theme::raised();
    // One line per `\n` (a drive's path, then its space), each centred, the box as wide as the widest; a line too long
    // for the window, or for reading, goes on under itself.
    let room = (bounds.right - bounds.left - 24.0).clamp(80.0, TOOLTIP_MAX_W);
    let firsts = text.split('\n').next().map_or(0, |l| broken(g, l, room).len());
    let lines: Vec<String> = text.split('\n').flat_map(|l| broken(g, l, room)).collect();
    let widest = lines.iter().map(|l| g.measure(&wide(l), &g.fonts.caption)).fold(0.0f32, f32::max);
    let w = (widest + 16.0).ceil();
    const LINE_H: f32 = 17.0;
    let h = 26.0 + LINE_H * (lines.len() - 1) as f32;
    let mut x = (anchor.left + anchor.right) / 2.0 - w / 2.0;
    let mut y = anchor.bottom + 6.0;
    if y + h > bounds.bottom - 4.0 {
        y = (anchor.top - 6.0 - h).max(bounds.top + 4.0);
    }
    x = x.clamp(bounds.left + 4.0, (bounds.right - w - 4.0).max(bounds.left + 4.0));
    let r = rect(g.snap(x), g.snap(y), w, h);
    g.fill_round(r, CONTROL_R, rgb(raised.popup));
    stroke(g, r, CONTROL_R, rgb(raised.divider));
    for (i, l) in lines.iter().enumerate() {
        let top = r.top + 4.0 + LINE_H * i as f32;
        let fg = if i < firsts { raised.text } else { raised.label };
        label(g, l, &g.fonts.caption, rect(r.left, top, w, h - 8.0 - LINE_H * (lines.len() - 1) as f32), rgb(fg), Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caret_back_in_its_box_starts_solid() {
        let blinks = !matches!(unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() }, 0 | u32::MAX);
        assert_eq!(caret_fx(7, 10.0, 0.0).1, 1.0);
        // Drawn every frame, it goes on fading: 0.9 s in, it's part-way through.
        let mut a = 1.0;
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            a = caret_fx(7, 10.0, 0.0).1;
        }
        if blinks {
            assert!(a < 1.0, "fading by now: {a}");
        }
        // Not drawn for a while (the box lost the keys), then drawn again: solid.
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(caret_fx(7, 10.0, 0.0).1, 1.0);
    }

    #[test]
    fn a_streak_ends_with_its_box() {
        caret_fx(8, 10.0, 0.0);
        caret_typed();
        caret_fx(8, 40.0, 0.0);
        assert!(caret_trail_moving(), "typing leaves a streak");
        // The box closes: its caret isn't drawn again, and no more frames are asked for.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!caret_trail_moving());
    }

    fn menu_of(rows: usize, height: f32) -> (Menu<u8>, MenuRoom) {
        let room = MenuRoom::new(rect(0.0, 0.0, 1000.0, 1000.0), height);
        let item = |i| Entry::Item(MenuItem { action: i as u8, glyph: None, label: "Row".into(), accel: None, check: None, enabled: true, current: false, tint: None, icon: None });
        (Menu::open((0..rows).map(item).collect(), 10.0, 10.0, room), room)
    }

    #[test]
    fn menus_stop_at_their_height_and_scroll() {
        let (m, _) = menu_of(5, 0.0);
        assert!(!m.barred() && m.height() < menu_h());
        let (mut m, _) = menu_of(60, 0.0);
        assert_eq!(m.height(), menu_h());
        assert!(m.barred() && m.scroll_by(100.0));
        // As wide as each other, however long their rows.
        assert_eq!(m.width, menu_of(1, 0.0).0.width);
        // The last row can be brought clear of the fade.
        m.reveal(59);
        assert_eq!(m.scroll, m.max_scroll());
    }

    #[test]
    fn a_menus_bottom_edge_drags() {
        let (mut m, room) = menu_of(60, 0.0);
        let b = m.bounds().bottom;
        m.edge_press(false, b + 2.0, room.bounds);
        assert_eq!(m.edge_release(), None, "a click changes nothing");
        assert!(m.edge_press(false, b + 3.0, room.bounds) && !m.edge_held(), "a second one is a double-click");
        assert!(!m.edge_press(false, b + 2.0, room.bounds), "a third starts again");
        m.edge_move(b - 98.0, room.bounds);
        assert_eq!(m.height(), menu_h() - 100.0);
        assert_eq!(m.edge_release(), Some(menu_h() - 100.0));
        // No shorter than a few rows, and no further than the screen.
        assert!(!m.edge_press(false, m.bounds().bottom, room.bounds), "pressed again where it was dragged to: held");
        m.edge_move(-500.0, room.bounds);
        assert_eq!(m.height(), menu_least());
        m.edge_move(5000.0, room.bounds);
        assert_eq!(m.bounds().bottom, 996.0);
        m.edge_release();
        // The next one opens at what was kept.
        assert_eq!(menu_of(60, 300.0).0.height(), 300.0);
    }

    #[test]
    fn a_menus_top_edge_drags() {
        let room = MenuRoom::new(rect(0.0, 0.0, 1000.0, 1000.0), 0.0);
        let item = |i| Entry::Item(MenuItem { action: i as u8, glyph: None, label: "Row".into(), accel: None, check: None, enabled: true, current: false, tint: None, icon: None });
        let mut m = Menu::open((0..60).map(item).collect(), 10.0, 300.0, room);
        let (top, bottom) = (m.bounds().top, m.bounds().bottom);
        m.edge_press(true, top - 3.0, room.bounds);
        m.edge_move(top + 97.0, room.bounds);
        assert_eq!((m.bounds().top, m.bounds().bottom), (top + 100.0, bottom), "the bottom stays put");
        assert_eq!(m.edge_release(), Some(menu_h() - 100.0));
        // Up to the top of the screen, and no shorter than a few rows.
        m.edge_press(true, m.bounds().top, room.bounds);
        m.edge_move(-500.0, room.bounds);
        assert_eq!((m.bounds().top, m.bounds().bottom), (4.0, bottom));
        m.edge_move(5000.0, room.bounds);
        assert_eq!((m.height(), m.bounds().bottom), (menu_least(), bottom));
        // Back to the default from the top: the bottom still doesn't move, all the way there.
        m.edge_release();
        m.edge_reset(true, room);
        assert!((m.bounds().bottom - bottom).abs() < 0.01);
        std::thread::sleep(std::time::Duration::from_millis(260));
        assert!((m.bounds().bottom - bottom).abs() < 0.01 && (m.height() - menu_h()).abs() < 0.01);
    }

    #[test]
    fn a_short_menu_shown_whole_leaves_the_height() {
        let (mut m, room) = menu_of(10, 0.0);
        let b = m.bounds().bottom;
        m.edge_press(false, b, room.bounds);
        m.edge_move(b - 50.0, room.bounds);
        m.edge_move(b + 200.0, room.bounds);
        assert_eq!(m.bounds().bottom, b);
        assert_eq!(m.edge_release(), None);
        assert!(menu_of(3, 0.0).0.edge_rect(false).is_none(), "too short to be made shorter");
        // A drop-down has no edges to drag, and isn't as tall as the right-click menus were made.
        let (mut m, room) = menu_of(60, 300.0);
        assert!(m.edge_rect(false).is_some() && m.room(room).height() == 300.0);
        assert!(m.edge_rect(true).is_none(), "it goes down from the click: only its bottom drags");
        let rows = (0..60).map(|i| Entry::Item(MenuItem { action: i as u8, glyph: None, label: "Row".into(), accel: None, check: None, enabled: true, current: false, tint: None, icon: None })).collect();
        let up = Menu::open(rows, 10.0, 990.0, room);
        assert!(up.edge_rect(true).is_some() && up.edge_rect(false).is_none(), "and up from it, only its top");
        m.sizable = false;
        assert!(m.edge_rect(false).is_none() && m.edge_rect(true).is_none() && m.room(room).height() == menu_h());
    }

    #[test]
    fn hits_prefer_the_topmost() {
        let mut h: Hits<u8> = Hits::new();
        h.add(1, rect(0.0, 0.0, 100.0, 100.0));
        h.add(2, rect(10.0, 10.0, 10.0, 10.0));
        assert_eq!(h.at(15.0, 15.0), Some(2));
        assert_eq!(h.at(50.0, 50.0), Some(1));
        assert_eq!(h.at(150.0, 50.0), None);
    }

    #[test]
    fn fades_reach_their_target() {
        let mut f: Fades<u8> = Fades::new();
        assert_eq!(f.get(1, true), 1.0); // a new id starts settled
        std::thread::sleep(std::time::Duration::from_millis(250));
        f.get(1, false);
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert_eq!(f.get(1, false), 0.0);
        assert_eq!(f.hover(2, true), 1.0);
    }
}
