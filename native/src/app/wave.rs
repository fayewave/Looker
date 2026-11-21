//! Where the distortion wave (crate::wave) plays: the welcome coming on (a ring from its middle),
//! the welcome's last button leaving it for Looker (up from the button), and Settings' Looker Pro page appearing
//! (across the card from its row, or over the page alone when Settings opens straight onto it).
//!
//! A wave that changes the screen asks for the change (`Then`) instead of making it: the next frame draws the old
//! screen as usual, the wave copies it at its place in the frame (`draw_wave`, its `Layer`) and only then makes the
//! change, so the frames after draw the new screen with the old one ahead of the front. Nothing waves while Windows'
//! animation effects are off, on the WARP device, or once the GPU pass has failed (the change is just made).

use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE;

use super::*;
use crate::motion;
use crate::wave::{self, Area, Kind, Spark, Style, Which};

/// What a wave makes happen once it has copied the screen it leaves.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Then {
    /// The welcome's first page comes on (it was the bare page until now).
    ShowWelcome,
    /// The welcome goes, Looker under it.
    LeaveWelcome,
    /// Settings shows Looker Pro.
    ProSection,
}

/// Where in the frame a wave is drawn, and over what.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Layer {
    /// Over the welcome (the window, while it covers it).
    Welcome,
    /// Over the Settings card, under the title bar.
    Card,
    /// Over the whole window, under the menus.
    Window,
}

pub(super) struct Wave {
    style: Style,
    layer: Layer,
    /// Where it starts (window DIPs), kept up from `source_hit`'s rectangle while that's drawn.
    source: D2D_RECT_F,
    source_hit: Option<Hit>,
    then: Option<Then>,
    /// No screen left: the one showing swells and lights alone.
    same: bool,
    start: Option<Instant>,
    /// The area's size in device pixels when the screen left was copied (a resize ends the wave).
    size: Option<(u32, u32)>,
    sparks: Vec<Spark>,
}

impl App {
    /// A wave can run in this window.
    pub(super) fn wave_ok(&self, g: &Gfx) -> bool {
        motion::enabled() && !self.wave_failed && !g.is_warp() && self.wave.is_none()
    }

    /// Starts a wave from `source` (window DIPs; `hit`'s rectangle instead once it's drawn), making `then` happen
    /// once the screen it leaves is copied (None: over the screen as it is). False when no wave can run: the caller
    /// makes the change itself.
    /// A wave that changes the screen takes over from one still running that doesn't (the welcome
    /// clicked through within the ~3 s its opening ring lingers faded out instead): the old one is drawn once more
    /// in the frame this one copies, so it leaves with the rest.
    pub(super) fn start_wave(&mut self, kind: Kind, layer: Layer, source: D2D_RECT_F, hit: Option<Hit>, then: Option<Then>) -> bool {
        // In a frame (the welcome's first page) `gfx` is out: `render_welcome` checked the device.
        let device = self.gfx.as_ref().is_none_or(|g| !g.is_warp());
        let free = self.wave.as_ref().is_none_or(|w| then.is_some() && w.then.is_none());
        if !(motion::enabled() && !self.wave_failed && device && free) {
            return false;
        }
        if let Some(old) = self.wave.take() {
            self.wave_prev = (old.layer == layer && old.start.is_some()).then_some(old);
        }
        let style = Style::new(kind);
        let sparks = wave::sparks(&style);
        self.wave = Some(Wave { style, layer, source, source_hit: hit, then, same: then.is_none(), start: None, size: None, sparks });
        self.invalidate();
        true
    }

    /// A wave is waiting to copy the screen it leaves before `then` (the change it asked for hasn't happened yet).
    pub(super) fn wave_pending(&self, then: Then) -> bool {
        self.wave.as_ref().is_some_and(|w| w.then == Some(then))
    }

    /// The area a wave over `layer` covers this frame (window DIPs) and its corners' radius; None when it's gone.
    fn wave_area(&self, layer: Layer) -> Option<(D2D_RECT_F, f32)> {
        let (w, h) = self.size_dip();
        match layer {
            Layer::Welcome | Layer::Window => Some((rect(0.0, 0.0, w, h), 0.0)),
            Layer::Card => self.hits.rect_of(Hit::PageCard).map(|r| (r, 10.0)),
        }
    }

    /// At `layer`'s place in the frame (nothing pushed): the screen left copied and the change made, or the wave
    /// drawn over what's been drawn so far. True while it runs (keep the frames coming).
    pub(super) fn draw_wave(&mut self, g: &Gfx, layer: Layer) -> bool {
        if self.wave.as_ref().is_none_or(|w| w.layer != layer) {
            return false;
        }
        if g.is_warp() {
            return self.wave_give_up(None);
        }
        if self.wave_gpu.as_ref().is_none_or(|w| !w.owned_by(g)) {
            match wave::Gpu::new(g) {
                Ok(w) => self.wave_gpu = Some(w),
                Err(e) => return self.wave_give_up(Some(e)),
            }
        }
        let Some((area, radius)) = self.wave_area(layer) else {
            self.wave_end();
            return false;
        };
        // Settings opened straight onto Looker Pro: the page swells once the card is in.
        if layer == Layer::Card && self.wave.as_ref().is_some_and(|w| w.start.is_none() && w.then.is_none()) && !self.page_settled() {
            return true;
        }
        let s = g.dpi / 96.0;
        let (pw, ph) = self.gfx_px_size(g);
        let px = [
            (area.left * s).round().clamp(0.0, pw) as u32,
            (area.top * s).round().clamp(0.0, ph) as u32,
            (area.right * s).round().clamp(0.0, pw) as u32,
            (area.bottom * s).round().clamp(0.0, ph) as u32,
        ];
        if px[2] <= px[0] + 1 || px[3] <= px[1] + 1 {
            self.wave_end();
            return false;
        }
        let size = (px[2] - px[0], px[3] - px[1]);
        let Some(mut wv) = self.wave.take() else { return false };
        if let Some(r) = wv.source_hit.and_then(|h| self.hits.rect_of(h)) {
            wv.source = r;
        }
        let Some(gpu) = self.wave_gpu.as_mut() else { return false };
        if let Some(then) = wv.then.take() {
            // The wave this one took over, its last frame, so the copy has it.
            if let Some(old) = self.wave_prev.take() {
                let _ = paint(g, gpu, &old, px, size, radius);
            }
            // The screen it leaves, as drawn this frame; then the change.
            let copied = gpu.capture(g, px, Which::Left, wv.style.blur);
            if let Err(e) = copied {
                self.wave_then(then, &mut wv);
                return self.wave_give_up(Some(e));
            }
            wv.size = Some(size);
            self.wave_then(then, &mut wv);
            wv.start = Some(Instant::now());
            self.wave = Some(wv);
            self.invalidate();
            return true;
        }
        wv.start.get_or_insert_with(Instant::now);
        match paint(g, gpu, &wv, px, size, radius) {
            Ok(true) => {
                self.wave = Some(wv);
                true
            }
            Ok(false) => {
                self.wave_end();
                false
            }
            Err(e) => self.wave_give_up(Some(e)),
        }
    }

    /// The frame's size in device pixels.
    fn gfx_px_size(&self, g: &Gfx) -> (f32, f32) {
        let (w, h) = self.size_dip();
        let s = g.dpi / 96.0;
        ((w * s).round(), (h * s).round())
    }

    /// The change a wave asked for, now its screen is copied.
    fn wave_then(&mut self, then: Then, wv: &mut Wave) {
        match then {
            Then::ShowWelcome => self.welcome_shown(),
            Then::LeaveWelcome => {
                self.drop_welcome();
                wv.layer = Layer::Window;
            }
            Then::ProSection => self.switch_section_now(super::page::Section::Pro),
        }
    }

    fn wave_end(&mut self) {
        self.wave = None;
        self.wave_prev = None;
        if let Some(gpu) = &mut self.wave_gpu {
            gpu.forget();
        }
    }

    /// The GPU pass failed (said once in the trace): no more waves in this window, and any change still asked for
    /// is made now.
    fn wave_give_up(&mut self, e: Option<String>) -> bool {
        if let Some(e) = e {
            crate::trace::mark(format!("wave failed: {e}"));
            self.wave_failed = true;
        }
        if let Some(mut wv) = self.wave.take()
            && let Some(then) = wv.then.take()
        {
            self.wave_then(then, &mut wv);
        }
        self.wave_end();
        self.invalidate();
        false
    }
}

/// Draws `wv`'s frame now over `px` (device pixels, `size` across) of what's been drawn: the arriving screen copied,
/// the pass, its sparks. False once it's over (or the area changed size since it copied the screen it leaves).
fn paint(g: &Gfx, gpu: &mut wave::Gpu, wv: &Wave, px: [u32; 4], size: (u32, u32), radius: f32) -> Result<bool, String> {
    if wv.size.is_some_and(|z| z != size) {
        return Ok(false);
    }
    let Some(start) = wv.start else { return Ok(false) };
    let t = start.elapsed().as_secs_f32() / wv.style.total();
    if t >= 1.0 {
        return Ok(false);
    }
    let s = g.dpi / 96.0;
    let (aw, ah) = (size.0 as f32 / s, size.1 as f32 / s);
    let (ax, ay) = (px[0] as f32 / s, px[1] as f32 / s);
    let src = Area { x: wv.source.left - ax, y: wv.source.top - ay, w: wv.source.right - wv.source.left, h: wv.source.bottom - wv.source.top };
    let f = wave::front(t, src, aw, ah, &wv.style);
    gpu.capture(g, px, Which::Arriving, wv.style.blur)?;
    gpu.draw(g, px, radius, &f, &wv.style, wv.same)?;
    // The sparks, white, over it.
    if f.time > 0.0 {
        let clip = rect(ax, ay, aw, ah);
        g.push_clip(clip);
        for sp in &wv.sparks {
            let (x, y, a) = wave::spark_at(sp, &f, src, &wv.style);
            if a > 0.002 {
                let e = D2D1_ELLIPSE { point: windows_numerics::Vector2 { X: ax + x, Y: ay + y }, radiusX: sp.size / 2.0, radiusY: sp.size / 2.0 };
                unsafe {
                    g.brush.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: a.min(1.0) });
                    g.dev.dc.FillEllipse(&e, &g.brush);
                }
            }
        }
        g.pop_clip();
    }
    Ok(true)
}
