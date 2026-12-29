//! Fit / zoom / pan state for one image, ported from `Rendering/ZoomPanController.cs`, plus a short eased
//! animation between the settled ("target") view and what is drawn.
//!
//! Units: viewport coordinates are DIPs; content is the oriented native image in pixels; `scale` is DIPs per
//! image pixel, so 100% (one image pixel per display pixel) is `1 / rasterization`.

use std::time::Instant;

/// How far out and in the zoom goes: a tenth of the smaller of fit and 100 %, and in to 32 times fit or 256 times
/// 100 % (25 600 %: one image pixel 256 screen pixels across), whichever is further (it was half
/// and 8 times; 2026-11-11: 3200 % on a big photo wasn't enough for pixel peeping).
const MIN_SCALE_FACTOR: f64 = 0.1;
const MAX_SCALE_FACTOR: f64 = 32.0;
const MAX_ACTUAL_FACTOR: f64 = 256.0;
const MIN_VISIBLE_FRACTION: f64 = 0.2;
const ANIM_MS: f64 = 160.0;
/// A wheel scroll's glide: the explorer list's (app/explorer.rs SCROLL_MS) and its curve, `motion::ease_out`.
const GLIDE_MS: f64 = crate::motion::SCROLL_MS as f64;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Fit,
    Actual,
    Free,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Pose {
    scale: f64,
    x: f64,
    y: f64,
}

pub struct View {
    vw: f64,
    vh: f64,
    cw: f64,
    ch: f64,
    raster: f64,
    pub mode: Mode,
    target: Pose,
    from: Pose,
    anim_start: Option<Instant>,
    /// The animation running is a wheel scroll's glide (`glide`), not a zoom or fit.
    gliding: bool,
    /// The part of the content that fit and centre refer to instead of all of it: a PDF is one wide strip of
    /// pages, and fitting means fitting the current page. Pan and clamp still use the whole content, so the
    /// neighbouring pages stay reachable. `None` = the whole content (every image).
    focus: Option<Rect>,
    /// Fit enlarges past 100 % too: a video fills its area (and the screen in fullscreen), as a player does.
    pub upscale: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo { lo } else if v > hi { hi } else { v }
}

fn nearly(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * 1f64.max(a.abs().max(b.abs()))
}

fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

impl View {
    pub fn new() -> View {
        View {
            vw: 0.0,
            vh: 0.0,
            cw: 0.0,
            ch: 0.0,
            raster: 1.0,
            mode: Mode::Fit,
            target: Pose { scale: 1.0, x: 0.0, y: 0.0 },
            from: Pose::default(),
            anim_start: None,
            gliding: false,
            focus: None, upscale: false,
        }
    }

    pub fn has_content(&self) -> bool {
        self.cw > 0.0 && self.ch > 0.0 && self.vw > 0.0 && self.vh > 0.0
    }

    fn focus_rect(&self) -> Rect {
        match self.focus {
            Some(f) if f.w > 0.0 && f.h > 0.0 => f,
            _ => Rect { x: 0.0, y: 0.0, w: self.cw, h: self.ch },
        }
    }

    /// Fits the focus (one page), else the whole image.
    pub fn fit_scale(&self) -> f64 {
        let f = self.focus_rect();
        if self.has_content() { (self.vw / f.w).min(self.vh / f.h) } else { 1.0 }
    }
    pub fn actual_scale(&self) -> f64 {
        1.0 / self.raster
    }
    /// Shrink to fit, but never blow a small image up past 100% (a video, `upscale`, fills the area).
    pub fn default_scale(&self) -> f64 {
        if self.upscale { self.fit_scale() } else { self.fit_scale().min(self.actual_scale()) }
    }
    fn min_scale(&self) -> f64 {
        self.fit_scale().min(self.actual_scale()) * MIN_SCALE_FACTOR
    }
    fn max_scale(&self) -> f64 {
        (self.fit_scale() * MAX_SCALE_FACTOR).max(self.actual_scale() * MAX_ACTUAL_FACTOR)
    }

    pub fn zoom_percent(&self) -> f64 {
        self.target.scale / self.actual_scale() * 100.0
    }

    /// New image: fit, centred on `focus` (`None` = all of it), no animation.
    pub fn reset(&mut self, vw: f64, vh: f64, cw: f64, ch: f64, raster: f64, focus: Option<Rect>) {
        self.vw = vw;
        self.vh = vh;
        self.cw = cw;
        self.ch = ch;
        self.raster = if raster > 0.0 { raster } else { 1.0 };
        self.focus = focus;
        self.apply_fit();
        self.anim_start = None;
    }

    /// Moves the focus (another PDF page). With `recenter`, Fit mode fits the new focus and any other zoom keeps
    /// its scale and centres on it, so a reader zoomed into the text stays zoomed while turning pages; it
    /// glides there. Without, only the fit and clamp reference moves (the user panned there themselves).
    pub fn set_focus(&mut self, focus: Option<Rect>, recenter: bool) {
        self.focus = focus;
        if !self.has_content() || !recenter {
            return;
        }
        self.begin_anim();
        if self.mode == Mode::Fit {
            self.apply_fit();
        } else {
            let (x, y) = self.centered(self.target.scale);
            self.target.x = x;
            self.target.y = y;
            self.clamp_offset();
        }
    }

    /// Brings content rect `r` into view, gliding: on each axis it's partly outside, centred on it there (a find's
    /// match). Nothing moves when it's already in view.
    pub fn show(&mut self, r: Rect) {
        if !self.has_content() {
            return;
        }
        let s = self.target.scale;
        let (x0, y0) = (self.target.x + r.x * s, self.target.y + r.y * s);
        let out_x = x0 < 0.0 || x0 + r.w * s > self.vw;
        let out_y = y0 < 0.0 || y0 + r.h * s > self.vh;
        if !out_x && !out_y {
            return;
        }
        self.begin_anim();
        if out_x {
            self.target.x = self.vw / 2.0 - (r.x + r.w / 2.0) * s;
        }
        if out_y {
            self.target.y = self.vh / 2.0 - (r.y + r.h / 2.0) * s;
        }
        self.clamp_offset_by(true);
    }

    /// The content y under the middle of the view, once settled (which page of a document the view is on).
    pub fn center_content_y(&self) -> f64 {
        (self.vh / 2.0 - self.target.y) / self.target.scale
    }

    /// What a document's scrollbar shows, once the content is taller than the view: where the content's top is
    /// on screen now (mid-glide too), its height, and the view's height.
    pub fn v_scroll(&self) -> Option<(f64, f64, f64)> {
        if !self.has_content() {
            return None;
        }
        let p = self.current_pose();
        let h = self.ch * p.scale;
        (h > self.vh + 0.5).then_some((p.y, h, self.vh))
    }

    /// The scrollbar dragged: the content's top goes to `y` at once, keeping the zoom and the sideways place.
    pub fn set_y(&mut self, y: f64) {
        if !self.has_content() {
            return;
        }
        self.target = self.current_pose();
        self.anim_start = None;
        self.gliding = false;
        self.target.y = y;
        self.clamp_offset_by(true);
    }

    pub fn clear(&mut self) {
        self.cw = 0.0;
        self.ch = 0.0;
        self.anim_start = None;
    }

    /// Viewport resized or DPI changed: refit in Fit mode, else keep the zoom and re-clamp. No animation.
    pub fn set_viewport(&mut self, vw: f64, vh: f64, raster: f64) {
        let (old, had) = ((self.vw, self.vh, self.raster), self.has_content());
        self.vw = vw;
        self.vh = vh;
        self.raster = if raster > 0.0 { raster } else { 1.0 };
        if had && self.mode != Mode::Fit && !nearly(old.2, self.raster) {
            // Another monitor, or another size of the interface: 100 % stays 100 %, about the middle of the view.
            let k = old.2 / self.raster;
            self.target.scale *= k;
            self.target.x = vw / 2.0 - (old.0 / 2.0 - self.target.x) * k;
            self.target.y = vh / 2.0 - (old.1 / 2.0 - self.target.y) * k;
        }
        if self.mode == Mode::Fit {
            self.apply_fit();
        } else {
            self.clamp_offset();
        }
        self.anim_start = None;
    }

    /// The viewport it was last given is this one.
    pub fn laid_out_for(&self, vw: f64, vh: f64, raster: f64) -> bool {
        (self.vw - vw).abs() < 0.01 && (self.vh - vh).abs() < 0.01 && (self.raster - raster).abs() < 1e-6
    }

    fn begin_anim(&mut self) {
        self.from = self.current_pose();
        self.anim_start = Some(Instant::now());
        self.gliding = false;
    }

    /// A wheel scroll: moves by (dx, dy) gliding there as the app's lists do. A notch mid-glide adds to where the
    /// glide is going, so a fast spin runs on smoothly.
    pub fn glide(&mut self, dx: f64, dy: f64) {
        if !self.has_content() {
            return;
        }
        let now = self.current_pose();
        let mut to = if self.anim_start.is_some() && self.gliding { self.target } else { now };
        to.x += dx;
        to.y += dy;
        self.from = now;
        self.target = to;
        self.clamp_offset_by(true);
        if crate::motion::enabled() {
            self.anim_start = Some(Instant::now());
            self.gliding = true;
        } else {
            self.anim_start = None;
        }
    }

    fn anim_ms(&self) -> f64 {
        if self.gliding { GLIDE_MS } else { ANIM_MS }
    }

    pub fn fit(&mut self) {
        if !self.has_content() {
            return;
        }
        self.begin_anim();
        self.apply_fit();
    }

    pub fn actual_size_at(&mut self, ax: f64, ay: f64) {
        if !self.has_content() {
            return;
        }
        self.begin_anim();
        self.set_scale_at(self.actual_scale(), ax, ay);
        self.mode = Mode::Actual;
    }

    pub fn zoom_at(&mut self, factor: f64, ax: f64, ay: f64) {
        if !self.has_content() {
            return;
        }
        self.begin_anim();
        self.set_scale_at(self.target.scale * factor, ax, ay);
        let s = self.target.scale;
        self.mode = if nearly(s, self.default_scale()) {
            Mode::Fit
        } else if nearly(s, self.actual_scale()) {
            Mode::Actual
        } else {
            Mode::Free
        };
    }

    pub fn zoom_center(&mut self, factor: f64) {
        self.zoom_at(factor, self.vw / 2.0, self.vh / 2.0);
    }

    pub fn toggle_fit_actual(&mut self, ax: f64, ay: f64) {
        if self.at_fit_position() { self.actual_size_at(ax, ay) } else { self.fit() }
    }

    /// Drag: moves immediately (an animation would make the image lag the pointer).
    pub fn pan(&mut self, dx: f64, dy: f64) {
        if !self.has_content() {
            return;
        }
        self.target = self.current_pose();
        self.anim_start = None;
        self.target.x += dx;
        self.target.y += dy;
        // A drag moves the image even where it fits the view (at fit, or zoomed out): 2026-11-11. Zoom,
        // fit and resizes still centre an image smaller than the view.
        self.clamp_offset_by(true);
    }

    pub fn at_fit_position(&self) -> bool {
        if !self.has_content() || !nearly(self.target.scale, self.default_scale()) {
            return false;
        }
        let (x, y) = self.centered(self.target.scale);
        (self.target.x - x).abs() < 0.5 && (self.target.y - y).abs() < 0.5
    }

    pub fn animating(&self) -> bool {
        self.anim_start.is_some()
    }

    /// What to draw this frame. Ends the animation once it has run its course.
    pub fn frame(&mut self) -> Rect {
        let now = self.rect_now();
        if let Some(t0) = self.anim_start {
            if t0.elapsed().as_secs_f64() * 1000.0 >= self.anim_ms() {
                self.anim_start = None;
                self.gliding = false;
            }
        }
        now
    }

    /// Where `frame` puts it now, without moving anything on.
    pub fn rect_now(&self) -> Rect {
        let p = self.current_pose();
        Rect { x: p.x, y: p.y, w: self.cw * p.scale, h: self.ch * p.scale }
    }

    /// The settled rect (for deciding which resolution to decode).
    pub fn target_rect(&self) -> Rect {
        let p = self.target;
        Rect { x: p.x, y: p.y, w: self.cw * p.scale, h: self.ch * p.scale }
    }

    fn current_pose(&self) -> Pose {
        let Some(t0) = self.anim_start else { return self.target };
        let t = (t0.elapsed().as_secs_f64() * 1000.0 / self.anim_ms()).min(1.0);
        let k = if self.gliding { crate::motion::scroll_ease(t as f32) as f64 } else { ease_out_cubic(t) };
        // Interpolate the scale geometrically and the offsets so the anchored point stays put mid-flight.
        let (a, b) = (self.from, self.target);
        let scale = a.scale * (b.scale / a.scale).powf(k);
        let u = if (b.scale - a.scale).abs() > 1e-9 { (scale - a.scale) / (b.scale - a.scale) } else { k };
        Pose { scale, x: a.x + (b.x - a.x) * u, y: a.y + (b.y - a.y) * u }
    }

    fn apply_fit(&mut self) {
        self.mode = Mode::Fit;
        let s = if self.has_content() { self.default_scale() } else { 1.0 };
        let (x, y) = self.centered(s);
        self.target = Pose { scale: s, x, y };
    }

    fn centered(&self, s: f64) -> (f64, f64) {
        let f = self.focus_rect();
        ((self.vw - f.w * s) / 2.0 - f.x * s, (self.vh - f.h * s) / 2.0 - f.y * s)
    }

    fn set_scale_at(&mut self, new_scale: f64, ax: f64, ay: f64) {
        let new_scale = clamp(new_scale, self.min_scale(), self.max_scale());
        let t = self.target;
        let ix = (ax - t.x) / t.scale;
        let iy = (ay - t.y) / t.scale;
        self.target = Pose { scale: new_scale, x: ax - ix * new_scale, y: ay - iy * new_scale };
        self.clamp_offset();
    }

    fn clamp_offset(&mut self) {
        self.clamp_offset_by(false);
    }

    /// `free`: content smaller than the view may move too (a drag), else it is centred.
    fn clamp_offset_by(&mut self, free: bool) {
        let s = self.target.scale;
        // "Keep 20% on screen" is measured against the focus (one page): against a 100-page strip it would be
        // 20 pages, which forbids the very fit-to-page positions a document opens at.
        let f = self.focus_rect();
        self.target.x = clamp_axis(self.target.x, self.cw * s, self.vw, self.cw.min(f.w) * s, free);
        self.target.y = clamp_axis(self.target.y, self.ch * s, self.vh, self.ch.min(f.h) * s, free);
    }
}

fn clamp_axis(offset: f64, content: f64, viewport: f64, keep_extent: f64, free: bool) -> f64 {
    if content <= viewport && !free {
        return (viewport - content) / 2.0;
    }
    // At most half the view: zoomed in far, 20 % of the image is wider than the view and kept its edges off
    // screen altogether (panning stopped before an edge could reach the middle).
    let keep = (keep_extent * MIN_VISIBLE_FRACTION).min(viewport / 2.0);
    clamp(offset, keep - content, viewport - keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_size_stays_actual_on_another_monitor() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 4000.0, 3000.0, 1.0, None);
        v.actual_size_at(500.0, 400.0);
        assert_eq!((v.target.scale, v.target.x, v.target.y), (1.0, -1500.0, -1100.0));
        // The same window at 200 %: half the DIPs, one image pixel still one screen pixel, the same middle.
        v.set_viewport(500.0, 400.0, 2.0);
        assert_eq!((v.target.scale, v.target.x, v.target.y), (0.5, -750.0, -550.0));
        // Fitted, it's fitted again.
        v.fit();
        v.set_viewport(1000.0, 800.0, 1.0);
        assert_eq!(v.target.scale, v.default_scale());
    }


    #[test]
    fn zoomed_in_far_an_edge_still_reaches_the_middle() {
        // 10 000 wide in a 1 000 view: the left edge may come to the middle (offset 500), no further.
        assert_eq!(clamp_axis(900.0, 10_000.0, 1_000.0, 10_000.0, false), 500.0);
        assert_eq!(clamp_axis(-9_900.0, 10_000.0, 1_000.0, 10_000.0, false), -9_500.0);
        // Barely bigger than the view: 20 % of it stays, as before.
        assert_eq!(clamp_axis(900.0, 1_200.0, 1_000.0, 1_200.0, false), 760.0);
    }

    #[test]
    fn a_fitted_image_pans_and_zoom_out_recentres() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 4000.0, 2000.0, 1.0, None);
        v.pan(-300.0, 100.0);
        let r = v.target_rect();
        assert_eq!((r.x, r.y), (-300.0, 250.0));
        // No further than 20 % of the image left on screen.
        v.pan(-10_000.0, 0.0);
        assert_eq!(v.target_rect().x, 200.0 - 1000.0);
        v.fit();
        assert!(v.at_fit_position());
    }

    #[test]
    fn small_image_opens_at_actual_size() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 200.0, 100.0, 1.5, None);
        assert!((v.target_rect().w - 200.0 / 1.5).abs() < 1e-9);
        assert!(v.at_fit_position());
    }

    #[test]
    fn large_image_fits_and_centres() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 4000.0, 2000.0, 1.0, None);
        let r = v.target_rect();
        assert!((r.w - 1000.0).abs() < 1e-9 && (r.h - 500.0).abs() < 1e-9);
        assert!((r.y - 150.0).abs() < 1e-9);
    }

    #[test]
    fn zoom_keeps_anchor_fixed() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 4000.0, 2000.0, 1.0, None);
        let before = v.target_rect();
        let (ax, ay) = (600.0, 400.0);
        let ix = (ax - before.x) / before.w;
        v.zoom_at(2.0, ax, ay);
        let after = v.target_rect();
        assert!(((ax - after.x) / after.w - ix).abs() < 1e-9);
        assert_eq!(v.mode, Mode::Free);
    }

    #[test]
    fn a_page_strip_fits_and_turns_by_its_focus() {
        // Three Letter pages top to bottom; the view fits page 1 (at 100%: the viewport is big enough).
        let l = crate::pages::Layout::compute(&[(816.0, 1056.0); 3]);
        let mut v = View::new();
        v.reset(1600.0, 1200.0, l.width, l.height, 1.0, Some(l.pages[0]));
        let r = v.target_rect();
        assert!((r.y - (1200.0 - 1056.0) / 2.0).abs() < 1e-9, "page 1 centred, not the strip");
        assert!(v.at_fit_position());
        assert_eq!(l.page_at(v.center_content_y()), 0);
        v.set_focus(Some(l.pages[2]), true);
        assert_eq!(l.page_at(v.center_content_y()), 2);
        assert!(v.at_fit_position());
        // Panned onto page 2 by hand: the focus follows without moving the view, and the next double-click
        // fits that page instead of jumping to 100%. (The page turn glides; a pan starts from where the
        // glide is, so let it land first.)
        v.anim_start = None;
        v.pan(0.0, 1088.0);
        let y = v.target_rect().y;
        assert_eq!(l.page_at(v.center_content_y()), 1);
        v.set_focus(Some(l.pages[1]), false);
        assert_eq!(v.target_rect().y, y);
        assert!(v.at_fit_position());
    }

    #[test]
    fn wheel_glides_add_up() {
        let l = crate::pages::Layout::compute(&[(816.0, 1056.0); 3]);
        let mut v = View::new();
        v.reset(1600.0, 1200.0, l.width, l.height, 1.0, Some(l.pages[0]));
        v.anim_start = None;
        let y0 = v.target_rect().y;
        v.glide(0.0, -60.0);
        v.glide(0.0, -60.0); // a second notch mid-glide goes on from where the first was heading
        assert_eq!(v.target_rect().y, y0 - 120.0);
        if crate::motion::enabled() {
            assert!(v.animating());
            assert!(v.frame().y > y0 - 120.0, "not there at once");
        }
        v.anim_start = None;
        assert_eq!(v.frame().y, y0 - 120.0);
    }

    #[test]
    fn a_document_scrolls_by_its_bar() {
        let l = crate::pages::Layout::compute(&[(816.0, 1056.0); 3]);
        let mut v = View::new();
        v.reset(1600.0, 1200.0, l.width, l.height, 1.0, Some(l.pages[0]));
        let (_, h, vh) = v.v_scroll().expect("three pages overflow the view");
        v.set_y(vh - h); // the thumb at the bottom: the last page's foot at the view's
        assert_eq!(v.v_scroll().unwrap().0, vh - h);
        assert_eq!(l.page_at(v.center_content_y()), 2);
        // One page at fit doesn't overflow: no bar.
        let one = crate::pages::Layout::compute(&[(816.0, 1056.0)]);
        v.reset(1600.0, 1200.0, one.width, one.height, 1.0, Some(one.pages[0]));
        assert!(v.v_scroll().is_none());
    }

    #[test]
    fn double_click_toggles() {
        let mut v = View::new();
        v.reset(1000.0, 800.0, 4000.0, 2000.0, 1.0, None);
        v.toggle_fit_actual(500.0, 400.0);
        assert_eq!(v.mode, Mode::Actual);
        v.toggle_fit_actual(500.0, 400.0);
        assert!(v.at_fit_position());
    }
}
