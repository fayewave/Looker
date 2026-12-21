//! A border beam (2026-11-18, after border-beam's `md` preset, libraries.dev/beam): a soft rainbow light
//! that rides round a button's edge. Drawn on Settings' Looker Pro button.
//!
//! What border-beam's CSS does, done per pixel here: a window that turns about the button's middle once every
//! 4 s (border-beam's 1.96 s, slowed; a conic gradient: nothing at 0-30 %, rising to full over 30-52 %, full to 80 %, gone by 95 %) shows
//! two layers. The edge, a 1 DIP ring coloured by fixed rainbow spots (radial ellipses placed round the box)
//! under a white glint that turns with the window (opacity 0.26 dark, 0.12 light); and a glow inside, fainter
//! spots plus an inset white shadow (9 px blur, 1 px spread), only within 28 DIPs of the edges (0.42 / 0.26).
//! Both go through hue-rotate (swinging ±30° over 12 s, ease-in-out), brightness 1.3 and saturate (1.2 dark, 1.5
//! light); everything is clipped to the button's rounded box. (Its blurred bloom, ~1 % opaque inside the box,
//! is left out.) On light themes the glint and the shadow are black.
//!
//! What doesn't move (each pixel's angle, ring coverage and the spots) is worked out once per size; a frame only
//! turns the window, applies the colour matrix and copies ~50 KB into a bitmap. It redraws on its own timer
//! (`TIMER_BEAM`, ~60 a second: the Settings card at the monitor's 360 would cost far more than the beam).

use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_U, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Image};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use super::*;

pub(super) const TIMER_BEAM: usize = 23;
/// About 60 frames a second (Windows' timers round to ~15.6 ms anyway).
pub(super) const BEAM_TICK_MS: u32 = 16;

/// One turn of the window, in seconds (border-beam's default is 1.96: the author wanted it slower, 2026-11-18).
const TURN_SECS: f32 = 4.0;
/// The hue's swing there and back, in seconds, and how far it goes each way.
const HUE_SECS: f32 = 12.0;
const HUE_RANGE: f32 = 30.0;
const BRIGHTNESS: f32 = 1.3;

/// The window both layers are seen through: (position round the turn, opacity).
const WINDOW: [(f32, f32); 9] = [(0.0, 0.0), (0.30, 0.0), (0.36, 0.1), (0.44, 0.35), (0.52, 1.0), (0.80, 1.0), (0.86, 0.35), (0.92, 0.1), (0.95, 0.0)];
/// The glint over the edge's colours (dark themes' opacities; light ones take 0.73 of them, in black).
const GLINT: [(f32, f32); 11] = [(0.0, 0.0), (0.54, 0.0), (0.57, 0.1), (0.60, 0.3), (0.63, 0.6), (0.66, 0.75), (0.69, 0.6), (0.72, 0.3), (0.75, 0.1), (0.78, 0.0), (1.0, 0.0)];

/// border-beam's "colorful" spots: colour, centre (share of the box's width, height), radii in DIPs.
const SPOTS: [(u32, [f32; 2], [f32; 2]); 9] = [
    (0xFF3264, [0.33, -0.074], [70.0, 40.0]),
    (0x288CFF, [0.12, -0.05], [60.0, 35.0]),
    (0x32C850, [0.021, 0.683], [40.0, 70.0]),
    (0x1EB9AA, [0.021, 0.683], [20.0, 35.0]),
    (0x6446FF, [0.744, 1.0], [180.0, 32.0]),
    (0x288CFF, [0.55, 1.0], [85.0, 26.0]),
    (0xFF7828, [0.939, 0.0], [74.0, 32.0]),
    (0xF032B4, [1.0, 0.271], [26.0, 42.0]),
    (0xB428F0, [1.0, 0.271], [52.0, 48.0]),
];

struct Look {
    stroke: f32,
    inner: f32,
    saturation: f32,
    /// The glint's and the inset shadow's colour (white or black), the glint's scale and the shadow's opacity.
    ink: f32,
    glint: f32,
    shadow: f32,
}

const DARK: Look = Look { stroke: 0.26, inner: 0.42, saturation: 1.2, ink: 1.0, glint: 1.0, shadow: 0.27 };
const LIGHT: Look = Look { stroke: 0.12, inner: 0.26, saturation: 1.5, ink: 0.0, glint: 0.733, shadow: 0.14 };

/// One pixel's fixed part.
#[derive(Clone, Copy, Default)]
struct Px {
    /// Its angle about the box's middle, a share of a turn clockwise from straight up.
    turn: f32,
    /// How much of it the 1 DIP edge covers.
    ring: f32,
    /// The edge's spots, premultiplied.
    edge: [f32; 4],
    /// The glow's (spots under the inset shadow, times the 28 DIP edge mask and the box's clip), premultiplied.
    glow: [f32; 4],
}

struct Cache {
    key: (u32, u32, u32, bool),
    w: u32,
    h: u32,
    px: Vec<Px>,
    out: Vec<u8>,
    bmp: Option<ID2D1Bitmap1>,
}

pub(super) struct Beam {
    start: Instant,
    cache: Option<Cache>,
    /// The Looker Pro page's PRO letters, lit by the same light (`text_glow`, `text_light`).
    text: Option<TextCache>,
    /// Lit as a small icon (`for_icons`).
    icon: bool,
}

/// The light over the PRO letters: a frame the size of the wordmark's raster (96 dpi, as the wordmark), only the
/// letters' box filled in.
struct TextCache {
    key: (u32, u32, [u32; 4], bool),
    w: u32,
    /// The letters' box in the raster's pixels (left, top, right, bottom).
    bx: [u32; 4],
    /// Each box pixel's angle about the box's middle (a share of a turn), its rainbow colour, and how near the word's
    /// edge it is (0 in the middle, 1 at the edge).
    px: Vec<(f32, [f32; 3], f32)>,
    out: Vec<u8>,
    bmp: Option<ID2D1Bitmap1>,
    /// The turn and hue `out` was made for.
    made: Option<(u32, u32)>,
}

/// How strongly the light colours the letters at the window's fullest (dark themes, light ones), and the glow's
/// opacity and blur (DIPs).
const TEXT_STRENGTH: [f32; 2] = [0.95, 0.85];
const TEXT_GLOW: [f32; 2] = [0.7, 0.4];
const TEXT_GLOW_BLUR: f32 = 6.0;
/// Where the light fades out going in from the word's edge: none inside this share of the way to the middle (the
/// box squashed square), full from `TEXT_EDGE_FULL` out.
const TEXT_EDGE_NONE: f32 = 0.25;
const TEXT_EDGE_FULL: f32 = 0.8;

impl Beam {
    pub fn new() -> Beam {
        Beam { start: Instant::now(), cache: None, text: None, icon: false }
    }

    /// For small outline icons (Settings' Looker Pro stars): the light runs the whole shape (no
    /// fade towards the middle, which on a 16 DIP star left only its points lit) and the glow is tight and strong.
    pub fn for_icons() -> Beam {
        Beam { icon: true, ..Beam::new() }
    }

    /// The beam's colours for a Looker Pro switch's track, left to right: its violet, turning a
    /// little bluer across the track, so it reads as one colour (the pink-to-blue rainbow first tried was far too
    /// loud), through the edge's saturation. Still: with Pro on the button has no beam and its timer stops.
    pub fn switch_stops(dark: bool) -> [u32; 2] {
        let look = if dark { &DARK } else { &LIGHT };
        let m = colour_matrix(0.0, 1.1, look.saturation);
        [0x8A44F0, 0x6450FF].map(|c| {
            let v = [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0];
            let q = |k: usize| ((m[k][0] * v[0] + m[k][1] * v[1] + m[k][2] * v[2]).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            (q(0) << 16) | (q(1) << 8) | q(2)
        })
    }

    pub fn device_lost(&mut self) {
        if let Some(c) = &mut self.cache {
            c.bmp = None;
        }
        if let Some(c) = &mut self.text {
            c.bmp = None;
        }
    }

    /// The light's frame for the letters in `mask` (the wordmark's raster), their box `share` of it: made once a
    /// frame (the glow and the light share it).
    fn text_frame(&mut self, g: &Gfx, mask: &ID2D1Bitmap1, share: [f32; 4], dark: bool) -> Option<ID2D1Bitmap1> {
        let size = unsafe { mask.GetPixelSize() };
        let (w, h) = (size.width, size.height);
        if w == 0 || h == 0 {
            return None;
        }
        let clampx = |v: f32, n: u32| ((v * n as f32).round().max(0.0) as u32).min(n);
        let bx = [clampx(share[0], w).saturating_sub(2), clampx(share[1], h).saturating_sub(2), (clampx(share[2], w) + 2).min(w), (clampx(share[3], h) + 2).min(h)];
        if bx[2] <= bx[0] || bx[3] <= bx[1] {
            return None;
        }
        let key = (w, h, bx, dark);
        if self.text.as_ref().is_none_or(|c| c.key != key) {
            let (bw, bh) = ((bx[2] - bx[0]) as f32, (bx[3] - bx[1]) as f32);
            let mut px = Vec::with_capacity(((bx[2] - bx[0]) * (bx[3] - bx[1])) as usize);
            for j in bx[1]..bx[3] {
                for i in bx[0]..bx[2] {
                    let (u, v) = ((i - bx[0]) as f32 / bw, (j - bx[1]) as f32 / bh);
                    // Measured over the box squashed square, so the window sweeps the wide word evenly.
                    let turn = ((u - 0.5).atan2(-(v - 0.5)) / std::f32::consts::TAU).rem_euclid(1.0);
                    // border-beam's colours run pink, orange, magenta, purple, blue, green round the box: here across
                    // the letters, pink at the left through to blue at the right, a touch of tilt.
                    let hue = (340.0 - (u * 0.85 + v * 0.15) * 230.0).rem_euclid(360.0);
                    // The light rides round the word's edge, as the button's beam rides its border (lit
                    // all through, the turning window met in a point inside the R): it fades out towards the middle.
                    let rho = (2.0 * u - 1.0).abs().max((2.0 * v - 1.0).abs());
                    let e = if self.icon { 1.0 } else { ((rho - TEXT_EDGE_NONE) / (TEXT_EDGE_FULL - TEXT_EDGE_NONE)).clamp(0.0, 1.0) };
                    px.push((turn, hsv(hue, 0.85, 1.0), e * e * (3.0 - 2.0 * e)));
                }
            }
            self.text = Some(TextCache { key, w, bx, px, out: vec![0; (w * h * 4) as usize], bmp: None, made: None });
        }
        let c = self.text.as_mut()?;
        let look = if dark { &DARK } else { &LIGHT };
        let animate = crate::motion::enabled();
        let secs = self.start.elapsed().as_secs_f32();
        let (spin, hue) = if animate { ((secs / TURN_SECS).fract(), hue_at(secs)) } else { (0.85, 0.0) };
        if c.made != Some((spin.to_bits(), hue.to_bits())) {
            c.made = Some((spin.to_bits(), hue.to_bits()));
            let m = colour_matrix(hue, BRIGHTNESS, look.saturation);
            let strength = TEXT_STRENGTH[!dark as usize];
            let bw = (c.bx[2] - c.bx[0]) as usize;
            for (n, &(turn, rgb, edge)) in c.px.iter().enumerate() {
                let (i, j) = (c.bx[0] as usize + n % bw, c.bx[1] as usize + n / bw);
                let o = (j * c.w as usize + i) * 4;
                let t = (turn - spin).rem_euclid(1.0);
                let a = curve(&WINDOW, t) * strength * edge;
                if a <= 0.0 {
                    c.out[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let gl = curve(&GLINT, t) * look.glint;
                let mix = [0, 1, 2].map(|k| gl * look.ink + (1.0 - gl) * rgb[k]);
                let col = [0, 1, 2].map(|k| (m[k][0] * mix[0] + m[k][1] * mix[1] + m[k][2] * mix[2]).clamp(0.0, 1.0) * a);
                let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                c.out[o..o + 4].copy_from_slice(&[q(col[2]), q(col[1]), q(col[0]), q(a)]);
            }
            if c.bmp.is_none() {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                c.bmp = unsafe { g.dev.dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).ok() };
            }
            let bmp = c.bmp.as_ref()?;
            let b: &ID2D1Bitmap = bmp;
            unsafe {
                let _ = b.CopyFromMemory(None, c.out.as_ptr() as _, c.w * 4);
            }
        }
        c.bmp.clone()
    }

    /// The light cut to the letters, in the raster's pixels, and the transform that puts the raster over `r`.
    fn text_image(&mut self, g: &Gfx, r: D2D_RECT_F, mask: &ID2D1Bitmap1, share: [f32; 4], dark: bool) -> Option<(ID2D1Image, windows_numerics::Matrix3x2)> {
        let frame = self.text_frame(g, mask, share, dark)?;
        unsafe {
            let am = g.dev.dc.CreateEffect(&windows::Win32::Graphics::Direct2D::CLSID_D2D1AlphaMask).ok()?;
            am.SetInput(0, &frame, true);
            am.SetInput(1, mask, true);
            let mut prev = windows_numerics::Matrix3x2::identity();
            g.dev.dc.GetTransform(&mut prev);
            let k = 96.0 / g.dpi;
            let m = windows_numerics::Matrix3x2::scale(k, k) * windows_numerics::Matrix3x2::translation(r.left, r.top) * prev;
            Some((am.GetOutput().ok()?, m))
        }
    }

    fn blurred(g: &Gfx, img: &ID2D1Image, dips: f32) -> Option<ID2D1Image> {
        use windows::Win32::Graphics::Direct2D::*;
        unsafe {
            let blur = g.dev.dc.CreateEffect(&CLSID_D2D1GaussianBlur).ok()?;
            blur.SetInput(0, img, true);
            // In the raster's pixels (the image is drawn scaled to DIPs); soft edges, so it spreads past the raster.
            let _ = crate::gfx::set_f32(&blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, dips * g.dpi / 96.0);
            let _ = crate::gfx::set_u32(&blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, Common::D2D1_BORDER_MODE_SOFT.0 as u32);
            blur.GetOutput().ok()
        }
    }

    fn draw_at(g: &Gfx, img: &ID2D1Image, m: &windows_numerics::Matrix3x2) {
        unsafe {
            let mut prev = windows_numerics::Matrix3x2::identity();
            g.dev.dc.GetTransform(&mut prev);
            g.dev.dc.SetTransform(m);
            g.dev.dc.DrawImage(img, None, None, windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR, windows::Win32::Graphics::Direct2D::Common::D2D1_COMPOSITE_MODE_SOURCE_OVER);
            g.dev.dc.SetTransform(&prev);
        }
    }

    /// The glow round the PRO letters (drawn before the wordmark): the light, blurred.
    pub fn text_glow(&mut self, g: &Gfx, r: D2D_RECT_F, mask: &ID2D1Bitmap1, share: [f32; 4], dark: bool) {
        let Some((img, m)) = self.text_image(g, r, mask, share, dark) else { return };
        if self.icon {
            // A wide soft halo, then a tight bright one hugging the stroke.
            for (blur, k) in [(5.0, 0.9), (1.6, 1.0)] {
                let Some(glow) = Self::blurred(g, &img, blur) else { return };
                g.push_fade(k * TEXT_GLOW[!dark as usize] / TEXT_GLOW[0], 1.0, 0.0, 0.0);
                Self::draw_at(g, &glow, &m);
                Self::draw_at(g, &glow, &m);
                g.pop_fade();
            }
            return;
        }
        let Some(glow) = Self::blurred(g, &img, TEXT_GLOW_BLUR) else { return };
        g.push_fade(TEXT_GLOW[!dark as usize], 1.0, 0.0, 0.0);
        Self::draw_at(g, &glow, &m);
        g.pop_fade();
    }

    /// The light over the PRO letters (drawn after the wordmark).
    pub fn text_light(&mut self, g: &Gfx, r: D2D_RECT_F, mask: &ID2D1Bitmap1, share: [f32; 4], dark: bool) {
        let Some((img, m)) = self.text_image(g, r, mask, share, dark) else { return };
        Self::draw_at(g, &img, &m);
    }

    /// Draws the beam over `r` (a box with corners of `radius`), its current frame. True if it animates (so the
    /// caller keeps `TIMER_BEAM` running).
    pub fn draw(&mut self, g: &Gfx, r: D2D_RECT_F, radius: f32, dark: bool) -> bool {
        let s = g.dpi / 96.0;
        let (bw, bh) = (r.right - r.left, r.bottom - r.top);
        let (pw, ph) = ((bw * s).round().max(1.0) as u32, (bh * s).round().max(1.0) as u32);
        let key = (pw, ph, g.dpi.to_bits(), dark);
        if self.cache.as_ref().is_none_or(|c| c.key != key) {
            self.cache = Some(Cache { key, w: pw, h: ph, px: fixed(pw, ph, s, radius, if dark { &DARK } else { &LIGHT }), out: vec![0; (pw * ph * 4) as usize], bmp: None });
        }
        let Some(c) = &mut self.cache else { return false };
        let look = if dark { &DARK } else { &LIGHT };
        let animate = crate::motion::enabled();
        let secs = self.start.elapsed().as_secs_f32();
        // Still (Windows' animation effects off): the window parked over the top right, no hue swing.
        let (spin, hue) = if animate { ((secs / TURN_SECS).fract(), hue_at(secs)) } else { (0.85, 0.0) };
        frame(c, look, spin, colour_matrix(hue, BRIGHTNESS, look.saturation));
        if c.bmp.is_none() {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: g.dpi,
                dpiY: g.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            c.bmp = unsafe { g.dev.dc.CreateBitmap(D2D_SIZE_U { width: c.w, height: c.h }, None, 0, &props).ok() };
        }
        let Some(bmp) = &c.bmp else { return false };
        let b: &ID2D1Bitmap = bmp;
        let dst = D2D_RECT_U { left: 0, top: 0, right: c.w, bottom: c.h };
        unsafe {
            let _ = b.CopyFromMemory(Some(&dst), c.out.as_ptr() as _, c.w * 4);
        }
        let (x, y) = (g.snap(r.left), g.snap(r.top));
        g.draw_bitmap(bmp, rect(x, y, c.w as f32 / s, c.h as f32 / s), 1.0);
        animate
    }
}

/// A colour from hue (degrees), saturation and value.
fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// The hue's offset in degrees `secs` in: -30 to +30 and back over 12 s, each half eased in and out.
fn hue_at(secs: f32) -> f32 {
    let half = HUE_SECS / 2.0;
    let p = (secs % HUE_SECS) / half;
    let (from, to, t) = if p < 1.0 { (-HUE_RANGE, HUE_RANGE, p) } else { (HUE_RANGE, -HUE_RANGE, p - 1.0) };
    let e = t * t * (3.0 - 2.0 * t);
    from + (to - from) * e
}

/// CSS's hue-rotate, then brightness, then saturate, as one matrix (rows: R, G, B).
fn colour_matrix(hue_deg: f32, brightness: f32, sat: f32) -> [[f32; 3]; 3] {
    let (sn, cs) = hue_deg.to_radians().sin_cos();
    let h = [
        [0.213 + cs * 0.787 - sn * 0.213, 0.715 - cs * 0.715 - sn * 0.715, 0.072 - cs * 0.072 + sn * 0.928],
        [0.213 - cs * 0.213 + sn * 0.143, 0.715 + cs * 0.285 + sn * 0.140, 0.072 - cs * 0.072 - sn * 0.283],
        [0.213 - cs * 0.213 - sn * 0.787, 0.715 - cs * 0.715 + sn * 0.715, 0.072 + cs * 0.928 + sn * 0.072],
    ];
    let s = [
        [0.213 + 0.787 * sat, 0.715 - 0.715 * sat, 0.072 - 0.072 * sat],
        [0.213 - 0.213 * sat, 0.715 + 0.285 * sat, 0.072 - 0.072 * sat],
        [0.213 - 0.213 * sat, 0.715 - 0.715 * sat, 0.072 + 0.928 * sat],
    ];
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| s[i][k] * h[k][j]).sum::<f32>() * brightness;
        }
    }
    m
}

/// A piecewise linear curve at `t`.
fn curve(points: &[(f32, f32)], t: f32) -> f32 {
    for w in points.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if t <= t1 {
            return if t <= t0 || t1 <= t0 { v0 } else { v0 + (v1 - v0) * (t - t0) / (t1 - t0) };
        }
    }
    points.last().map_or(0.0, |p| p.1)
}

/// The rounded box's signed distance (negative inside) at (x, y).
fn rounded_sdf(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let qx = (x - w / 2.0).abs() - (w / 2.0 - r);
    let qy = (y - h / 2.0).abs() - (h / 2.0 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// The error function (Abramowitz and Stegun 7.1.26, within 1.5e-7).
fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let y = 1.0 - (((((1.061_405_4 * t - 1.453_152_0) * t) + 1.421_413_7) * t - 0.284_496_74) * t + 0.254_829_6) * t * (-x * x).exp();
    y.copysign(x)
}

/// The share of a Gaussian blur (sigma `sd`) of the span `a..b` at `x`.
fn blurred_span(x: f32, a: f32, b: f32, sd: f32) -> f32 {
    let k = 1.0 / (sd * std::f32::consts::SQRT_2);
    0.5 * (erf((b - x) * k) - erf((a - x) * k))
}

/// CSS's `linear-gradient(white, transparent 28px, transparent calc(100% - 28px), white)` along a side `len` long.
fn edge_ramp(v: f32, len: f32) -> f32 {
    const FADE: f32 = 28.0;
    let far = (len - FADE).max(FADE);
    if v < FADE {
        1.0 - v / FADE
    } else if v > far && len > far {
        (v - far) / (len - far)
    } else {
        0.0
    }
}

/// The spots at (x, y) in a `w` x `h` box, premultiplied, the first on top (as CSS stacks backgrounds), with each
/// colour at `alpha` and its radii times `size`.
fn spots(x: f32, y: f32, w: f32, h: f32, alpha: f32, size: f32) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for &(c, [px, py], [rx, ry]) in SPOTS.iter().rev() {
        let (rx, ry) = ((rx * size).round().max(1.0), (ry * size).round().max(1.0));
        let (dx, dy) = ((x - px * w) / rx, (y - py * h) / ry);
        let a = (1.0 - (dx * dx + dy * dy).sqrt()).max(0.0) * alpha;
        if a <= 0.0 {
            continue;
        }
        let rgb = [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0];
        for i in 0..3 {
            out[i] = rgb[i] * a + out[i] * (1.0 - a);
        }
        out[3] = a + out[3] * (1.0 - a);
    }
    out
}

/// Every pixel's fixed part for a `pw` x `ph` pixel box at `s` pixels a DIP.
fn fixed(pw: u32, ph: u32, s: f32, radius: f32, look: &Look) -> Vec<Px> {
    let (w, h) = (pw as f32 / s, ph as f32 / s);
    let aa = 1.0 / s;
    let cover = |d: f32| (0.5 - d / aa).clamp(0.0, 1.0);
    let mut px = Vec::with_capacity((pw * ph) as usize);
    for j in 0..ph {
        for i in 0..pw {
            let (x, y) = ((i as f32 + 0.5) / s, (j as f32 + 0.5) / s);
            let d = rounded_sdf(x, y, w, h, radius);
            let clip = cover(d);
            let ring = (clip - cover(d + 1.0)).max(0.0);
            let turn = ((x - w / 2.0).atan2(-(y - h / 2.0)) / std::f32::consts::TAU).rem_euclid(1.0);
            let edge = if ring > 0.0 { spots(x, y, w, h, 1.0, 1.0) } else { [0.0; 4] };
            // The inset shadow: what a 9 px blur (sigma 4.5) leaves outside the box shrunk by its 1 px spread.
            let shadow = look.shadow * (1.0 - blurred_span(x, 1.0, w - 1.0, 4.5) * blurred_span(y, 1.0, h - 1.0, 4.5));
            let under = spots(x, y, w, h, 0.45, 0.9);
            let mut glow = [0.0f32; 4];
            for k in 0..3 {
                glow[k] = look.ink * shadow + under[k] * (1.0 - shadow);
            }
            glow[3] = shadow + under[3] * (1.0 - shadow);
            let mask = (edge_ramp(y, h) + edge_ramp(x, w)).min(1.0) * clip;
            for v in &mut glow {
                *v *= mask;
            }
            px.push(Px { turn, ring, edge, glow });
        }
    }
    px
}

/// One frame into `c.out` (BGRA, premultiplied): the window turned `spin` of a turn, colours through `m`.
fn frame(c: &mut Cache, look: &Look, spin: f32, m: [[f32; 3]; 3]) {
    let apply = |rgb: [f32; 3], a: f32| -> [f32; 3] {
        let mut o = [0.0; 3];
        for (i, v) in o.iter_mut().enumerate() {
            *v = (m[i][0] * rgb[0] + m[i][1] * rgb[1] + m[i][2] * rgb[2]).clamp(0.0, a);
        }
        o
    };
    for (p, out) in c.px.iter().zip(c.out.chunks_exact_mut(4)) {
        let t = (p.turn - spin).rem_euclid(1.0);
        let win = curve(&WINDOW, t);
        if win <= 0.0 {
            out.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let mut col = [0.0f32; 3];
        let mut alpha = 0.0f32;
        if p.ring > 0.0 {
            let gl = curve(&GLINT, t) * look.glint;
            let rgb = [0, 1, 2].map(|k| gl * look.ink + (1.0 - gl) * p.edge[k]);
            let a = gl + (1.0 - gl) * p.edge[3];
            let k = p.ring * win * look.stroke;
            let rgb = apply(rgb, a);
            col = rgb.map(|v| v * k);
            alpha = a * k;
        }
        if p.glow[3] > 0.0 {
            let k = win * look.inner * (1.0 - alpha);
            let rgb = apply([p.glow[0], p.glow[1], p.glow[2]], p.glow[3]);
            for i in 0..3 {
                col[i] += rgb[i] * k;
            }
            alpha += p.glow[3] * k;
        }
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        out.copy_from_slice(&[q(col[2]), q(col[1]), q(col[0]), q(alpha)]);
    }
}

impl App {
    /// After a beam frame: keeps its timer running while it animates, stops it when not.
    pub(super) fn beam_timer(&mut self, animate: bool) {
        if animate == self.beam_ticking {
            return;
        }
        self.beam_ticking = animate;
        unsafe {
            if animate {
                SetTimer(Some(self.hwnd), TIMER_BEAM, BEAM_TICK_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_BEAM);
            }
        }
    }

    /// `TIMER_BEAM`: the next frame while Settings shows, else the timer stops.
    pub(super) fn on_beam_timer(&mut self) {
        if self.page.is_some() {
            self.beam_frame.set(true);
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        } else {
            self.beam_timer(false);
        }
    }
}
