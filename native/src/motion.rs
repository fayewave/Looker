//! The one motion rule, as VEIL's screenshot app has it: ease-out quart over 190 ms, for everything (panels sliding, hover
//! washes fading out, switches); popups (menus, dialogs, Settings) take `POPUP`, a little longer. Retargeting mid-flight starts a new curve from
//! wherever the value is, and a curve begins one frame in, so the first frame drawn already moves. With
//! Windows' "Animation effects" off, everything jumps to its end.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::BOOL;

/// Seconds.
pub const EASE: f32 = 0.19;
/// What opens over the window and goes again, and the dim behind it (2026-12-21; it was `EASE`): Settings, dialogs,
/// the colour picker, menus, the address bar's list, the find bar. The command palette has its own times.
pub const POPUP: f32 = 0.25;
const FRAME: f32 = 1.0 / 60.0;
/// A frame this long after the last one was held up (`Ease::frame`). A steady 25 frames a second isn't.
const LATE: f32 = 0.04;

static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

/// Smoothstep: starts and ends slow.
pub fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A gentler curve than `ease_out` (cubic): less of a jump at the start, a longer glide in.
pub fn ease_out_soft(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// A wheel scroll's glide, everywhere one eases (the explorer's list, sidebar and columns, menus, the palette,
/// documents, workbooks, the cards): `SCROLL_MS` on `scroll_ease`. A notch mid-glide starts a new curve from where
/// the list is, so the curve's start speed is felt on every notch: 150 ms of quart (four times the average speed at
/// the start) felt snappy and harsh; cubic over 190 ms starts at about half that.
pub const SCROLL_MS: f32 = 190.0;

pub fn scroll_ease(t: f32) -> f32 {
    ease_out_soft(t)
}

/// A wheel scroll under way (the text editor's, the archive card's): from where it was drawn to `to`.
#[derive(Clone, Copy, Debug)]
pub struct Glide {
    from: f32,
    pub to: f32,
    at: Instant,
}

/// The wheel moves a scroll by `by`: from where a glide under way is going (or `value`), kept in 0..=`max`. It
/// glides there from `value`, the scroll as drawn; with animation effects off it's there at once.
pub fn glide_by(glide: &mut Option<Glide>, value: &mut f32, by: f32, max: f32) {
    let to = (glide.map_or(*value, |g| g.to) + by).clamp(0.0, max.max(0.0));
    if enabled() {
        *glide = Some(Glide { from: *value, to, at: Instant::now() });
    } else {
        *value = to;
        *glide = None;
    }
}

/// The scroll this frame: `value` set from the glide. True while it's still moving (draw again).
pub fn glide_step(glide: &mut Option<Glide>, value: &mut f32) -> bool {
    let Some(g) = *glide else { return false };
    let t = g.at.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS;
    if t >= 1.0 || !enabled() {
        *value = g.to;
        *glide = None;
        return false;
    }
    *value = g.from + (g.to - g.from) * scroll_ease(t);
    true
}

/// Reads Windows' "Animation effects" once, before the first frame (`refresh` keeps it current after).
pub fn ensure_read() {
    static READ: std::sync::Once = std::sync::Once::new();
    READ.call_once(refresh);
}

/// Reads Windows' "Animation effects": at the start and on WM_SETTINGCHANGE (it was every frame,
/// a SystemParametersInfo call per frame per window).
pub fn refresh() {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    ENABLED.store(on.as_bool(), Ordering::Relaxed);
}

/// False when Windows' "Animation effects" is off.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// A size eased from where it was to wherever it's meant to be now, on the one curve (a card's edge
/// double-clicked back to its default). The target can move while it settles (a window resize).
#[derive(Clone, Copy)]
pub struct Settle {
    from: f32,
    at: Instant,
    secs: f32,
}

impl Settle {
    pub fn from(v: f32) -> Settle {
        Settle { from: v, at: Instant::now(), secs: EASE }
    }

    /// The same, over `secs` (the explorer's edge, which moves with more weight).
    pub fn over(v: f32, secs: f32) -> Settle {
        Settle { from: v, at: Instant::now(), secs }
    }

    /// The size now, on its way to `target`.
    pub fn value(&self, target: f32) -> f32 {
        let t = if enabled() { self.at.elapsed().as_secs_f32() } else { self.secs };
        self.from + (target - self.from) * ease_out(t / self.secs)
    }

    pub fn moving(&self) -> bool {
        enabled() && self.at.elapsed().as_secs_f32() < self.secs
    }
}

/// How far (0..1, eased) something that started at `since` has come.
pub fn progress(since: Instant) -> f32 {
    progress_over(since, EASE)
}

/// The same for a popup that began to open or close at `since`.
pub fn popup(since: Instant) -> f32 {
    progress_over(since, POPUP)
}

fn progress_over(since: Instant, secs: f32) -> f32 {
    if !enabled() {
        return 1.0;
    }
    ease_out((since.elapsed().as_secs_f32() + FRAME) / secs)
}

/// A page switching to another (Settings' sections, the subtitle styles and batch rename presets): the old page's
/// last frame fades out over `SWITCH_OUT` (`switch_out`, laid over by `Gfx::set_crossfade`), then the new page fades
/// in over `SWITCH_IN` (`switch_in`), neither moving (the new page used to rise 10 DIPs as it came).
pub const SWITCH_OUT: f32 = 0.08;
pub const SWITCH_IN: f32 = 0.14;

/// How much of the old page still shows, for a switch made at `since` (1 down to 0).
pub fn switch_out(since: Instant) -> f32 {
    let t = since.elapsed().as_secs_f32() / SWITCH_OUT;
    if !enabled() || t >= 1.0 { 0.0 } else { 1.0 - ease_out_soft(t) }
}

/// How far the new page has faded in, for a switch made at `since` (0 while the old one fades out, then up to 1).
pub fn switch_in(since: Instant) -> f32 {
    if !enabled() {
        return 1.0;
    }
    ease_out_soft((since.elapsed().as_secs_f32() - SWITCH_OUT) / SWITCH_IN)
}

/// An eased group of N values (a rect is 4).
#[derive(Clone, Copy, Debug)]
pub struct Ease<const N: usize> {
    from: [f32; N],
    to: [f32; N],
    start: Option<Instant>,
    secs: f32,
    /// On `ease_out_soft` (`soft`).
    soft: bool,
}

impl<const N: usize> Ease<N> {
    pub fn at(v: [f32; N]) -> Self {
        Ease { from: v, to: v, start: None, secs: EASE, soft: false }
    }

    /// Runs on the gentler curve (`ease_out_soft`).
    pub fn soft(mut self) -> Self {
        self.soft = true;
        self
    }

    /// Runs its curve over `secs` instead of the app's 190 ms.
    pub fn over(mut self, secs: f32) -> Self {
        self.secs = secs;
        self
    }

    /// Jumps to `v` (no easing), keeping its duration.
    pub fn jump(&mut self, v: [f32; N]) {
        *self = Ease { soft: self.soft, ..Ease::at(v).over(self.secs) };
    }

    pub fn value(&self, now: Instant) -> [f32; N] {
        let Some(start) = self.start else { return self.to };
        let t = now.saturating_duration_since(start).as_secs_f32() / self.secs;
        let k = if self.soft { ease_out_soft(t) } else { ease_out(t) };
        std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * k)
    }

    pub fn target(&self) -> [f32; N] {
        self.to
    }

    /// Moves towards `v` from the current value (jumps when animation effects are off).
    pub fn set(&mut self, v: [f32; N], now: Instant) {
        if v == self.to {
            return;
        }
        if !enabled() {
            self.jump(v);
            return;
        }
        self.from = self.value(now);
        self.to = v;
        self.start = Some(now - Duration::from_secs_f32(FRAME));
    }

    /// A frame is being drawn at `now`, the one before it at `last` (None: the first since `set`). One that comes late
    /// moves the curve on by a single frame instead of by all the time lost: a slow first draw of what's sliding in
    /// used up most of the curve, and it seemed to just appear.
    pub fn frame(&mut self, last: Option<Instant>, now: Instant) {
        let Some(start) = self.start else { return };
        let frame = Duration::from_secs_f32(FRAME);
        let gap = now.saturating_duration_since(last.unwrap_or(start + frame));
        if gap.as_secs_f32() > LATE {
            self.start = Some(start + (gap - frame));
        }
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.start.is_some_and(|s| now.saturating_duration_since(s).as_secs_f32() < self.secs)
    }

    /// True once, on the first call after the curve has run its course.
    pub fn settle(&mut self, now: Instant) -> bool {
        if self.start.is_some() && !self.moving(now) {
            self.start = None;
            return true;
        }
        false
    }
}

/// How tabs and panes move: quick springs, no bounce. They start from rest instead of with a jolt, and
/// one sent somewhere else on its way carries on at the speed it had. (Nine tenths of the way in about 3.9 / this
/// seconds.)
pub const TAB_SPRING: f32 = 20.0;
/// Panes, which are larger, take a little longer.
pub const PANE_SPRING: f32 = 16.5;

/// A value on a critically damped spring.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    from: f32,
    to: f32,
    /// Its speed at `start`, a second.
    speed: f32,
    start: Option<Instant>,
    /// The frame before (`step`).
    last: Instant,
    pull: f32,
}

impl Spring {
    pub fn at(v: f32, pull: f32) -> Spring {
        Spring { from: v, to: v, speed: 0.0, start: None, last: Instant::now(), pull }
    }

    fn time(&self, now: Instant) -> Option<f32> {
        let t = now.saturating_duration_since(self.start?).as_secs_f32();
        (t * self.pull < 12.0).then_some(t)
    }

    pub fn value(&self, now: Instant) -> f32 {
        let Some(t) = self.time(now) else { return self.to };
        let d = self.from - self.to;
        self.to + (d + (self.speed + self.pull * d) * t) * (-self.pull * t).exp()
    }

    fn velocity(&self, now: Instant) -> f32 {
        let Some(t) = self.time(now) else { return 0.0 };
        let d = self.from - self.to;
        let b = self.speed + self.pull * d;
        (b - self.pull * (d + b * t)) * (-self.pull * t).exp()
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn jump(&mut self, v: f32) {
        *self = Spring::at(v, self.pull);
    }

    /// Off to `to` from wherever it is, at the speed it has.
    pub fn set(&mut self, to: f32, now: Instant) {
        if to == self.to {
            return;
        }
        if !enabled() {
            return self.jump(to);
        }
        (self.from, self.speed) = (self.value(now), self.velocity(now));
        self.to = to;
        (self.start, self.last) = (Some(now), now);
    }

    /// Put `by` further along, still on its way to the same place.
    pub fn shift(&mut self, by: f32, now: Instant) {
        if !enabled() {
            return;
        }
        (self.from, self.speed) = (self.value(now) + by, self.velocity(now));
        (self.start, self.last) = (Some(now), now);
    }

    /// A frame is being drawn at `now`: one that comes late moves it on by a single frame, as `Ease::frame`.
    pub fn step(&mut self, now: Instant) {
        let Some(start) = self.start else { return };
        let gap = now.saturating_duration_since(self.last);
        if gap.as_secs_f32() > LATE {
            self.start = Some(start + (gap - Duration::from_secs_f32(FRAME)));
        }
        self.last = now;
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.time(now).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_without_a_jump() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut s = Spring::at(0.0, TAB_SPRING);
        s.set(100.0, t0);
        let mut was = 0.0;
        for i in 1..=60 {
            let v = s.value(ms(i * 10));
            assert!(v >= was && v <= 100.0);
            was = v;
        }
        assert!(was > 99.0);
        // Sent back on its way: it goes on from where it was, at the speed it had.
        let (v, dv) = (s.value(ms(100)), s.velocity(ms(100)));
        s.set(0.0, ms(100));
        assert!((s.value(ms(100)) - v).abs() < 0.01 && (s.velocity(ms(100)) - dv).abs() < 0.5);
        assert_eq!(s.value(ms(5000)), 0.0);
        assert!(!s.moving(ms(5000)));
    }

    #[test]
    fn eases_to_its_target() {
        let t0 = Instant::now();
        let mut e = Ease::at([0.0]);
        e.set([1.0], t0);
        let mid = e.value(t0 + Duration::from_millis(60))[0];
        assert!(mid > 0.3 && mid < 1.0, "{mid}");
        assert_eq!(e.value(t0 + Duration::from_millis(400))[0], 1.0);
        assert!(!e.moving(t0 + Duration::from_millis(400)));
    }

    #[test]
    fn a_late_frame_holds_the_curve() {
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        let mut e = Ease::at([0.0]).over(0.32).soft();
        e.set([1.0], t0);
        // Frames on time leave it alone.
        e.frame(None, t0 + ms(3));
        e.frame(Some(t0 + ms(3)), t0 + ms(33));
        let before = e.value(t0 + ms(33))[0];
        // Half a second late: on by one frame, not to its end.
        e.frame(Some(t0 + ms(33)), t0 + ms(533));
        let after = e.value(t0 + ms(533))[0];
        assert!(after > before && after < before + 0.15, "{before} {after}");
        assert!(e.moving(t0 + ms(533)));
        // The first frame itself late: it starts where it would have.
        let mut e = Ease::at([0.0]).over(0.32).soft();
        e.set([1.0], t0);
        e.frame(None, t0 + ms(300));
        assert!(e.value(t0 + ms(300))[0] < 0.3);
        // Done: nothing to hold.
        let mut e = Ease::at([1.0]);
        e.frame(None, t0);
        assert_eq!(e.value(t0), [1.0]);
    }
}
