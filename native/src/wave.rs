//! The distortion wave: a colourful wave that carries one screen into the next, after
//! libraries.dev's `distortion-waves` (Jakub Antalik, MIT; libraries.dev/waves). The screen pulls towards where the
//! wave starts, then the wave leaves it: a swell bends what's under its front (with a little chromatic aberration),
//! a progressive blur rides with it, a band of colour flows along it, the area's edges light up as it reaches them
//! and fade after, and sparks fly off it. Ahead of the front is the screen left (a copy taken when it started),
//! behind it the screen arriving (copied off the frame as drawn, every frame).
//!
//! The maths is the package's (its `waveFront`, `rimLumps` and particles here, its fragment shader in `SHADER`),
//! with its own numbers. Drawn in the middle of a Direct2D frame: what's drawn under the wave's area so far is
//! copied off the target, blurred twice by Direct2D, run through the shader on the window's D3D11 device into a
//! texture of the area's size, and put back replacing what was there (alpha and all, so glass stays glass).

use std::f32::consts::PI;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::core::{Interface, PCSTR, s};

use crate::gfx::{Gfx, set_f32, set_u32};

// --- The look ---

/// Where the wave goes: up from a button (`Vertical`), sideways from an edge (`Horizontal`) or out as a ring
/// (`Center`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Vertical,
    Horizontal,
    Center,
}

/// The package's palettes (sRGB 0-255): the colours flowing along the front, and the ones just ahead of and behind it.
pub struct Palette {
    pub colours: &'static [[f32; 3]],
    pub ahead: [f32; 3],
    pub behind: [f32; 3],
}

pub static COLOURFUL: Palette = Palette {
    colours: &[[255.0, 201.0, 21.0], [126.0, 196.0, 255.0], [180.0, 40.0, 230.0], [235.0, 100.0, 160.0], [255.0, 176.0, 122.0], [154.0, 160.0, 255.0], [127.0, 217.0, 238.0]],
    ahead: [255.0, 122.0, 182.0],
    behind: [90.0, 190.0, 255.0],
};

/// The package's wave style (DIPs and seconds).
#[derive(Clone)]
pub struct Style {
    pub kind: Kind,
    pub anticipation: f32,
    pub travel: f32,
    pub launch_gap: f32,
    pub linger: f32,
    pub rim_fade: f32,
    pub pull: f32,
    pub inhale: f32,
    pub gather_glow: f32,
    pub gather_dots: f32,
    pub amplitude: f32,
    pub lens_width: f32,
    pub aberration: f32,
    pub swell: f32,
    pub blur: f32,
    pub blur_ahead: f32,
    pub blur_behind: f32,
    pub lead: f32,
    pub tail: f32,
    pub strength: f32,
    pub rim_width: f32,
    pub rim_unevenness: f32,
    pub rim_strength: f32,
    pub rim_softness: f32,
    pub rim_pulse: f32,
    pub hairline_width: f32,
    pub hairline_opacity: f32,
    pub hairline_white: f32,
    pub hairline_linger: f32,
    pub hairline_fade: f32,
    pub particle_count: usize,
    pub particle_size: f32,
    pub particle_reach: f32,
    pub particle_flight: f32,
    pub particle_gap: f32,
    pub particle_life: f32,
    pub particle_spread: f32,
    pub palette: &'static Palette,
}

impl Style {
    /// The package's defaults for `kind` (its `defaultWaveStyle`), in the colourful palette.
    pub fn new(kind: Kind) -> Style {
        let s = Style {
            kind,
            anticipation: 0.5,
            travel: 2.28,
            launch_gap: 0.0,
            linger: -0.35,
            rim_fade: 3.03,
            pull: 24.0,
            inhale: 56.0,
            gather_glow: 0.33,
            gather_dots: 1.0,
            amplitude: 34.0,
            lens_width: 150.0,
            aberration: 0.78,
            swell: 22.0,
            blur: 18.0,
            blur_ahead: 90.0,
            blur_behind: 240.0,
            lead: 130.0,
            tail: 300.0,
            strength: 0.92,
            rim_width: 14.0,
            rim_unevenness: 1.0,
            rim_strength: 0.82,
            rim_softness: 343.0,
            rim_pulse: 0.6,
            hairline_width: 1.5,
            hairline_opacity: 0.9,
            hairline_white: 0.95,
            hairline_linger: 0.47,
            hairline_fade: 3.0,
            particle_count: 64,
            particle_size: 1.8,
            particle_reach: 150.0,
            particle_flight: 30.0,
            particle_gap: 24.0,
            particle_life: 2.19,
            particle_spread: 1.0,
            palette: &COLOURFUL,
        };
        if kind != Kind::Center {
            return s;
        }
        Style {
            anticipation: 0.25,
            travel: 3.43,
            rim_fade: 2.51,
            hairline_linger: 0.96,
            strength: 0.6,
            rim_strength: 0.6,
            aberration: 0.0,
            gather_glow: 0.0,
            gather_dots: 0.0,
            particle_count: 89,
            particle_life: 3.93,
            particle_spread: 0.64,
            pull: 14.4,
            inhale: 33.6,
            amplitude: 20.4,
            lens_width: 90.0,
            swell: 13.2,
            blur: 10.8,
            blur_ahead: 54.0,
            blur_behind: 144.0,
            lead: 78.0,
            tail: 180.0,
            rim_softness: 205.8,
            particle_reach: 90.0,
            particle_flight: 18.0,
            particle_gap: 11.0,
            ..s
        }
    }

    /// The whole run in seconds (`waveDuration`): the gather, then the longest of the front, the edges' light, the
    /// hairline and the sparks.
    pub fn total(&self) -> f32 {
        self.anticipation
            + (self.travel * 0.6)
                .max(self.linger + self.rim_fade)
                .max(self.linger + self.hairline_linger + self.hairline_fade)
                .max(self.particle_life)
    }
}

// --- The front, per frame ---

fn ss(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// CSS's cubic-bezier(x1, y1, x2, y2) at `t`.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let r = |n: f32, o: f32, l: f32| {
        let a = 1.0 - n;
        3.0 * a * a * n * o + 3.0 * a * n * n * l + n * n * n
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        let h = (lo + hi) / 2.0;
        if r(h, x1, x2) < t {
            lo = h;
        } else {
            hi = h;
        }
    }
    r((lo + hi) / 2.0, y1, y2)
}

/// A rectangle as the package keeps them: corner and size.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Where the front is and what it's doing (the package's `WaveFront`), in the area's DIPs.
#[derive(Clone, Copy, Default, Debug)]
pub struct Front {
    pub ox: f32,
    pub oy: f32,
    pub tilt: f32,
    pub spine: f32,
    pub radius: f32,
    pub moved: f32,
    pub squash: f32,
    pub time: f32,
    pub energy: f32,
    pub swell: f32,
    pub gravity: f32,
    pub glow: f32,
    pub clear_radius: f32,
    pub hair_clear_radius: f32,
    pub rim: f32,
    pub sparkle: f32,
    pub flying: f32,
    pub launched: bool,
    pub cleared: bool,
    pub ring: bool,
    pub sideways: bool,
    pub hold: f32,
}

/// Room left past the farthest corner before the screen left counts as gone.
const COVER: f32 = 60.0;

/// The front at `p` (0 to 1 of `style.total()`), from `src` in an area `w` x `h` (the package's `waveFront`, with no
/// lean towards a pointer).
pub fn front(p: f32, src: Area, w: f32, h: f32, st: &Style) -> Front {
    let total = st.total();
    let a = p.clamp(0.0, 1.0) * total;
    let flown = a - st.anticipation;
    let u = ss(0.0, st.anticipation.max(0.001), a);
    let c = (flown / st.travel).clamp(0.0, 1.0);
    let d = bezier(0.22, 1.0, 0.36, 1.0, c);
    let ring = st.kind == Kind::Center;
    let sideways = st.kind == Kind::Horizontal;
    let m = if ring { 1.0 } else { 1.4 };
    let (cx, cy) = (src.x + src.w / 2.0, src.y + src.h / 2.0);
    let k = src.w.min(src.h) / 2.0;
    let long = if sideways { src.h } else { src.w };
    let spine = if ring { 0.0 } else { (long / 2.0 - k).max(0.0) };
    let tilt = if sideways { PI / 2.0 } else { 0.0 };
    let (n, i) = (tilt.cos(), tilt.sin());
    let mut far = 0f32;
    for corner in 0..4 {
        let x = if corner & 1 != 0 { w } else { 0.0 } - cx;
        let y = if corner & 2 != 0 { h } else { 0.0 } - cy;
        far = far.max(((n * x + i * y) * m).hypot(-i * x + n * y));
    }
    let past = far + (st.swell + COVER) * m;
    let fading = 1.0 - ss(0.2, 0.55, c);
    let start = k + st.launch_gap.max(0.0);
    let radius = if flown < 0.0 { start + st.inhale * (1.0 - u) } else { start + (past + 100.0 - start) * d };
    let gather = (0.5 * st.gather_glow.max(0.0)).min(1.0);
    let s0 = k - st.rim_softness;
    let z = far + (st.rim_softness + st.swell) * m;
    let in_out = |t: f32| bezier(0.42, 0.0, 0.58, 1.0, t);
    Front {
        ox: cx,
        oy: cy,
        tilt,
        spine: spine * (1.0 - ss(0.0, 0.45, d)),
        radius,
        moved: d,
        squash: 1.0 + (m - 1.0) * ss(0.0, 0.5, d),
        time: a,
        energy: ss(0.0, 0.05, c) * fading,
        swell: st.swell * ss(0.0, 0.3, d),
        gravity: st.pull * u * (1.0 - ss(0.0, 0.22, flown)),
        glow: if flown < 0.0 { gather * u } else { (gather + (1.0 - gather) * ss(0.0, 0.07, c)) * fading },
        clear_radius: s0 + (z - s0) * in_out((flown - st.linger) / st.rim_fade.max(0.01)),
        hair_clear_radius: s0 + (z - s0) * in_out((flown - st.linger - st.hairline_linger) / st.hairline_fade.max(0.01)),
        rim: st.rim_strength * ss(0.0, 0.1, c) * (1.0 - ss(0.9, 1.0, a / total)),
        sparkle: ss(0.0, st.anticipation.max(0.001) * 0.35, a),
        flying: flown.max(0.0),
        launched: flown > 0.0,
        cleared: radius > past,
        ring,
        sideways,
        hold: if ring { k } else { 0.0 },
    }
}

fn hash(i: f64, e: f64, t: f64) -> f32 {
    let s = (i * e + t).sin() * 43758.5453;
    (s - s.floor()) as f32
}

/// The edges' light is lumpy: seven lumps round the perimeter (position, width, height), drifting (`rimLumps`).
pub fn lumps(time: f32, w: f32, h: f32, radius: f32, pulse: f32) -> [[f32; 3]; 7] {
    let n = (w / 2.0 - radius).max(0.0);
    let o = (h / 2.0 - radius).max(0.0);
    let perimeter = 4.0 * (n + o + 0.5 * PI * radius);
    let mut out = [[0f32; 3]; 7];
    for (k, lump) in out.iter_mut().enumerate() {
        let i = k as f64;
        let (u, c, d) = (hash(i, 12.9898, 1.3), hash(i, 78.233, 4.1), hash(i, 39.425, 2.7));
        let at = perimeter * (k as f32 + 0.35 * u) / 7.0 + time * (-22.0 + 44.0 * c) * (1.0 + 2.0 * pulse);
        let width = perimeter / 7.0 * (0.2 + 0.25 * d);
        let m = (0.25 + 0.3 * pulse) * (time * (1.1 + 1.2 * u) * (1.0 + pulse) + k as f32 * 2.4).sin();
        *lump = [at, width, (0.2 + 2.6 * c) * (1.0 + m)];
    }
    out
}

/// A spark (the package's particle).
#[derive(Clone, Copy)]
pub struct Spark {
    index: f32,
    column: f32,
    heading: f32,
    pace: f32,
    drift: f32,
    sway: f32,
    sway_rate: f32,
    twinkle_rate: f32,
    phase: f32,
    life: f32,
    pub size: f32,
    brightness: f32,
    hop: f32,
    hop_offset: f32,
}

pub fn sparks(st: &Style) -> Vec<Spark> {
    (0..st.particle_count)
        .map(|t| {
            let s = (t + 1) as f64;
            let r = |o: f64| ((s * o) % 1.0) as f32;
            let n = r(0.5497004779);
            Spark {
                index: s as f32,
                column: (r(0.7548776662) * 2.0 - 1.0) * 0.92,
                heading: r(0.7548776662) * 2.0 * PI,
                pace: 0.35 + 0.72 * r(0.8191725134).sqrt(),
                drift: 15.0 + 50.0 * r(0.6710436067),
                sway: 3.0 + 11.0 * r(0.4142135624),
                sway_rate: 2.5 + 3.5 * r(0.7320508076),
                twinkle_rate: 8.0 + 12.0 * r(0.2360679775),
                phase: r(0.6180339887) * 2.0 * PI,
                life: st.particle_life * (0.4 + 0.6 * r(0.6457513111)),
                size: st.particle_size * (0.55 + 0.45 * n * n),
                brightness: 0.3 + 0.7 * r(0.6055512755),
                hop: 0.16 + 0.14 * r(0.1231056256),
                hop_offset: r(0.472135955),
            }
        })
        .collect()
}

fn spark_hash(i: f32, e: f32, t: f32) -> f32 {
    let s = ((i as f64) * 12.9898 + (e as f64) * 78.233 + (t as f64) * 37.719).sin() * 43758.5453;
    (s - s.floor()) as f32
}

/// Where spark `i` is and how bright (`particleAt`): hopping round the source while the wave gathers, then flying
/// off with the front, swaying, fading out.
pub fn spark_at(i: &Spark, e: &Front, t: Area, st: &Style) -> (f32, f32, f32) {
    let n = 0.5 + 0.5 * (e.time * i.twinkle_rate + i.phase).sin();
    let o = i.brightness * (0.7 + 0.3 * n);
    let spread = st.particle_spread.clamp(0.0, 1.0);
    let (cx, cy) = (t.x + t.w / 2.0, t.y + t.h / 2.0);
    if !e.launched {
        let k = e.time / i.hop + i.hop_offset;
        let b = k.floor();
        let g = k - b;
        let up = ss(0.0, 0.25, g) * (1.0 - ss(0.55, 1.0, g));
        let ending = 1.0 - ss(st.anticipation * 0.75, st.anticipation, e.time);
        let a = e.sparkle * up * ending * o * st.gather_dots;
        if e.ring {
            let z = spark_hash(i.index, b, 1.0) * 2.0 * PI;
            let near = t.w.min(t.h) / 2.0 + st.particle_gap + st.particle_flight;
            let r = near + (st.particle_reach - near).max(0.0) * spark_hash(i.index, b, 2.0) - st.particle_flight * g * g;
            return (cx + z.cos() * r, cy + z.sin() * r, a);
        }
        let half = (if e.sideways { t.h } else { t.w }) / 2.0;
        let depth = (if e.sideways { t.w } else { t.h }) / 2.0;
        let j = (spark_hash(i.index, b, 1.0) * 2.0 - 1.0) * (half + 24.0);
        let d0 = st.particle_gap + st.particle_flight;
        let reach = d0 + (st.particle_reach - d0).max(0.0) * spark_hash(i.index, b, 2.0);
        let k = t.w.min(t.h) / 2.0;
        let out = depth + reach;
        let along = j.max(-half + k).min(half - k);
        let (px, py) = if e.sideways { (cx + out, cy + j) } else { (cx + j, cy - out) };
        let dx = (if e.sideways { cx + depth } else { cx + along }) - px;
        let dy = (if e.sideways { cy + along } else { cy - depth }) - py;
        let len = dx.hypot(dy).max(1.0);
        let fall = st.particle_flight * g * g;
        return (px + dx / len * fall, py + dy / len * fall, a);
    }
    let a = (1.0 - ss(i.life * 0.55, i.life, e.flying)) * o;
    let sway = i.sway * (i.sway_rate * e.flying + i.phase).sin() * (e.flying / 0.25).min(1.0);
    if e.ring {
        let k = t.w.min(t.h) / 2.0;
        let r = k + ((e.radius - k) * i.pace + i.drift * e.flying) * spread;
        let (g, s) = (i.heading.cos(), i.heading.sin());
        return (e.ox + g * r - s * sway, e.oy + s * r + g * sway, a);
    }
    let d = t.w.min(t.h) / 2.0;
    let widen = 1.0 + 0.22 * e.moved * i.pace * spread;
    let x = i.column * (if e.sideways { t.h } else { t.w }) / 2.0 * widen + sway;
    let m = (d + (e.radius - d) * i.pace * spread) * (1.0 - 0.3 * i.column * i.column) + i.drift * e.flying * spread;
    let (y, w) = (e.tilt.cos(), e.tilt.sin());
    (e.ox + y * x + w * m, e.oy + w * x - y * m, a)
}

/// sRGB 0-255 to OKLab.
fn oklab(c: [f32; 3]) -> [f32; 3] {
    let lin = |v: f32| {
        let h = v / 255.0;
        if h <= 0.04045 { h / 12.92 } else { ((h + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(c[0]), lin(c[1]), lin(c[2]));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    ]
}

// --- The GPU pass ---

/// The blur of the near copy (DIPs): the progressive blur mixes sharp, near and far.
const NEAR: f32 = 7.0;

const SHADER: &str = r#"
cbuffer C : register(b0) {
    float4 size;   // the area: DIPs (xy), pixels (zw)
    float4 f0;     // ox, oy, spine, radius
    float4 f1;     // squash, time, energy, swell
    float4 f2;     // gravity, glow, clearRadius, rim
    float4 f3;     // tilt, ring, hold, launched
    float4 f4;     // hairClearRadius, content shown, revealed shown, lens
    float4 f5;     // same screen, amplitude, lensWidth, aberration
    float4 f6;     // blur, blurAhead, blurBehind, near blur
    float4 f7;     // lead, tail, strength, rimWidth
    float4 f8;     // rimSoftness, corner radius, unevenness, pulse
    float4 f9;     // hairline width, opacity, whiteness, palette count
    float4 ahead;  // OKLab
    float4 behind;
    float4 pal[9];
    float4 lumps[7];
}
Texture2D c0 : register(t0);
Texture2D c1 : register(t1);
Texture2D c2 : register(t2);
Texture2D r0 : register(t3);
Texture2D r1 : register(t4);
Texture2D r2 : register(t5);
SamplerState smp : register(s0);
struct VO { float4 pos : SV_Position; };
VO vs(uint id : SV_VertexID) {
    VO o;
    float2 t = float2((id << 1) & 2, id & 2);
    o.pos = float4(t * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

static const float COVER = 60.0;
static const float PI = 3.14159265;

float sq(float x) { return x * x; }

struct Field { float d; float2 n; float2 q; float2 raw; float g; };

float heldAt(float2 p) {
    if (f3.z <= 0.0) return 1.0;
    return smoothstep(f3.z * 0.9, f3.z * 1.8, length(p - f0.xy));
}

Field fieldAt(float2 p) {
    float2 raw = p - f0.xy;
    float cs = cos(f3.x), sn = sin(f3.x);
    float2 q = float2(cs * raw.x + sn * raw.y, -sn * raw.x + cs * raw.y);
    float spine = f0.z, radius = f0.w, squash = f1.x, time = f1.y, swell = f1.w;
    float mx = q.x * squash;
    float2 v = float2(max(abs(mx) - spine, 0.0), q.y);
    float l = max(length(v), 1e-3);
    float2 grad = float2(v.x * sign(q.x) * squash, v.y) / l;
    float g = max(length(grad), 1e-3);
    float bend;
    if (f3.y > 0.5) {
        float a = atan2(q.y, q.x);
        bend = 0.62 * sin(2.0 * a + time * 1.1) + 0.38 * sin(3.0 * a - time * 1.5 + 1.7);
    } else {
        float s = mx * 0.0058;
        bend = 0.62 * sin(s + time * 1.1) + 0.38 * sin(s * 2.1 - time * 1.5 + 1.7);
    }
    float2 n = grad / g;
    Field o;
    o.d = (l - radius) / g + swell * bend;
    o.n = float2(cs * n.x - sn * n.y, sn * n.x + cs * n.y);
    o.q = q;
    o.raw = raw;
    o.g = g;
    return o;
}

// The progressive blur: near over sharp, far over that. Every read names its level (inside branches).
float4 sideC(float2 s, float tn, float tf) {
    float2 uv = clamp(s, 0.5, size.xy - 0.5) / size.xy;
    float4 col = c0.SampleLevel(smp, uv, 0);
    if (tn > 0.0) col = lerp(col, c1.SampleLevel(smp, uv, 0), tn);
    if (tf > 0.0) col = lerp(col, c2.SampleLevel(smp, uv, 0), tf);
    return col;
}
float4 sideR(float2 s, float tn, float tf) {
    float2 uv = clamp(s, 0.5, size.xy - 0.5) / size.xy;
    float4 col = r0.SampleLevel(smp, uv, 0);
    if (tn > 0.0) col = lerp(col, r1.SampleLevel(smp, uv, 0), tn);
    if (tf > 0.0) col = lerp(col, r2.SampleLevel(smp, uv, 0), tf);
    return col;
}

static const float3 spectrum[5] = {
    float3(0.571, 0.0, 0.0), float3(0.343, 0.206, 0.0), float3(0.086, 0.588, 0.086), float3(0.0, 0.206, 0.343), float3(0.0, 0.0, 0.571)
};

float4 lensed(int which, float2 s, float2 split, float tn, float tf) {
    if (dot(split, split) < 0.0625) {
        if (which == 0) return sideC(s, tn, tf);
        return sideR(s, tn, tf);
    }
    float4 o = 0;
    for (int i = 0; i < 5; i++) {
        float along = float(i) / 4.0 * 2.0 - 1.0;
        float4 c;
        if (which == 0) c = sideC(s + split * along, tn, tf);
        else c = sideR(s + split * along, tn, tf);
        o.rgb += c.rgb * spectrum[i];
        o.a += c.a * 0.2;
    }
    return o;
}

float edgeSDF(float2 p, float2 halfSize, float radius) {
    // Continuous corners (squircle.rs's distance).
    float m = min(halfSize.x, halfSize.y), r = min(radius, m);
    float k = saturate((m / max(r, 1e-3) - 1.0) / 0.5287), e = max(r * (1.0 + 0.5287 * k), 1e-3), n = 2.0 + 1.26 * k;
    float2 a = abs(p) - halfSize + e;
    if (max(a.x, a.y) < 0.0) return max(a.x, a.y) - e;
    float2 c = max(a, 1e-4) / e;
    float l = pow(pow(c.x, n) + pow(c.y, n), 1.0 / n);
    return (l - 1.0) * e / length(pow(c / l, n - 1.0));
}

float2 perimeterAt(float2 p, float2 halfSize, float r) {
    float ex = max(halfSize.x - r, 0.0);
    float ey = max(halfSize.y - r, 0.0);
    float arc = 0.5 * PI * r;
    float P = 4.0 * (ex + ey + arc);
    float ax = abs(p.x), ay = abs(p.y);
    if (ax > ex && ay > ey) {
        float2 v = p - float2(sign(p.x) * ex, sign(p.y) * ey);
        float a, base;
        if (p.x >= 0.0 && p.y < 0.0) { a = atan2(v.x, -v.y); base = ex; }
        else if (p.x >= 0.0) { a = atan2(v.y, v.x); base = ex + arc + 2.0 * ey; }
        else if (p.y >= 0.0) { a = atan2(-v.x, v.y); base = 3.0 * ex + 2.0 * arc + 2.0 * ey; }
        else { a = atan2(-v.y, -v.x); base = 3.0 * ex + 3.0 * arc + 4.0 * ey; }
        return float2(base + r * clamp(a, 0.0, 0.5 * PI), P);
    }
    bool sideHit = ax > ex ? true : (ay > ey ? false : (halfSize.x - ax) < (halfSize.y - ay));
    if (sideHit) return float2(p.x >= 0.0 ? ex + arc + (p.y + ey) : 3.0 * ex + 3.0 * arc + 2.0 * ey + (ey - p.y), P);
    return float2(p.y < 0.0 ? (p.x >= 0.0 ? p.x : P + p.x) : ex + 2.0 * arc + 2.0 * ey + (ex - p.x), P);
}

float rimThickness(float s, float P) {
    float t = 0.08;
    for (int i = 0; i < 7; i++) {
        float ds = s - lumps[i].x;
        ds -= P * floor(ds / P + 0.5);
        float k = ds / lumps[i].y;
        t += lumps[i].z * exp(-k * k);
    }
    return t / 1.0498;
}

float dither(float2 p) { return frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715)))) - 0.5; }

float3 paletteAt(float u) {
    int count = int(f9.w);
    float x = frac(u) * f9.w;
    int i = min(int(x), count - 1);
    int j = i + 1 == count ? 0 : i + 1;
    float m = frac(x);
    m = m * m * (3.0 - 2.0 * m);
    return lerp(pal[i].xyz, pal[j].xyz, m);
}

float3 oklabToSRGB(float3 c) {
    float l = c.x + 0.3963377774 * c.y + 0.2158037573 * c.z;
    float m = c.x - 0.1055613458 * c.y - 0.0638541728 * c.z;
    float s = c.x - 0.0894841775 * c.y - 1.2914855480 * c.z;
    l = l * l * l; m = m * m * m; s = s * s * s;
    float3 lin = saturate(float3(
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s));
    float3 hi = 1.055 * pow(max(lin, 1e-7), 1.0 / 2.4) - 0.055;
    return lerp(12.92 * lin, hi, step(0.0031308, lin));
}

float4 ps(VO i) : SV_Target {
    float2 p = i.pos.xy * (size.x / size.z);
    Field w = fieldAt(p);
    float energy = f1.z, gravity = f2.x;
    float held = heldAt(p);

    // The two screens, through the swell.
    float2 s = p;
    float2 split = 0;
    if (f4.w > 0.5) {
        float u = w.d / (f5.z * (w.d > 0.0 ? 0.85 : 1.5));
        float lift = exp(-u * u);
        float r = max(length(w.raw), 1.0);
        float2 swollen = w.n * energy * f5.y * lift * held;
        float2 inward = w.raw / r;
        s = p - swollen + inward * gravity * exp(-r / 900.0) * held;
        split = (swollen - inward * gravity * exp(-r / 240.0) * held) * f5.w;
    }
    float bu = w.d / (w.d > 0.0 ? f6.y : f6.z);
    float radius = energy * f6.x * exp(-bu * bu) * held;
    float tn = saturate(radius / max(f6.w, 1e-3));
    tn = tn * tn * (3.0 - 2.0 * tn);
    float tf = saturate((radius - f6.w) / max(f6.x - f6.w, 1e-3));
    tf = tf * tf * (3.0 - 2.0 * tf);

    float cover = 1.0;
    if (f4.y > 0.5 && f3.w > 0.5) cover = smoothstep(-COVER, COVER, w.d);
    if (f4.y < 0.5) cover = 0.0;

    float4 col = 0;
    if (f5.x > 0.5) {
        col = lensed(0, s, split, tn, tf);
    } else {
        bool showRevealed = f4.z > 0.5 && w.d <= COVER + 6.0 && cover < 1.0;
        if (showRevealed) col = lensed(1, s, split, tn, tf);
        if (cover > 0.0) col = lerp(col, lensed(0, s, split, tn, tf), cover);
    }

    // The colour.
    float d = w.d, time = f1.y, glow = f2.y, rim = f2.w;
    float2 c = p - size.xy * 0.5;
    float inset = max(-edgeSDF(c, size.xy * 0.5, f8.y), 0.0);
    bool nearEdge = rim > 0.0 && inset < max(f7.w * 2.2 * (1.0 + 1.9 * f8.z), f9.x * 0.5 + 0.75);
    float dith = dither(i.pos.xy);
    if (glow <= 0.0 && !nearEdge) return float4(col.rgb + dith / 255.0 * col.a, col.a);
    bool ring = f3.y > 0.5;
    float turn = atan2(w.q.y, w.q.x);
    float along = w.q.x * 0.0068;
    float lobes = ring
        ? 0.5 + 0.5 * sin(2.0 * turn + time * 1.4) * cos(turn - time * 0.7 + 1.2)
        : 0.5 + 0.5 * sin(along * 1.3 + time * 1.4) * cos(along * 0.6 - time * 0.7 + 1.2);
    float bandA = 0.0;
    if (glow > 0.0 && d < f7.x) {
        if (d >= 0.0) {
            float k = 1.0 - d / f7.x;
            bandA = k * k * k * (k * (k * 6.0 - 15.0) + 10.0);
        } else {
            bandA = pow(1.0 - saturate(-d / (f7.y * lerp(0.6, 1.3, lobes))), 2.3);
        }
        bandA *= glow * f7.z * lerp(0.6, 1.0, exp(-inset / 140.0)) * held;
    }
    float aroundA = atan2(c.y / size.y, c.x / size.x);
    float rimA = 0.0;
    float hairA = 0.0;
    float shimmer = 0.5;
    if (nearEdge) {
        float2 edge = perimeterAt(c, size.xy * 0.5, f8.y);
        float thickness = 1.0;
        if (f8.z > 0.0) thickness = max(1.0 + (rimThickness(edge.x, edge.y) - 1.0) * f8.z, 0.04);
        float hk = inset / (f7.w * thickness);
        float hug = exp(-hk * hk);
        float reached = 1.0 - smoothstep(-f7.x * 0.7, f7.x * 0.5, d);
        float kept = smoothstep(-f8.x, f8.x, d + (f0.w - f2.z) / w.g);
        shimmer = 0.5 + 0.5 * sin(time * 3.4 - edge.x / edge.y * 4.0 * PI);
        rimA = hug * reached * kept * rim * lerp(1.0, 0.7 + 0.3 * shimmer, f8.w);
        if (f9.x > 0.0) {
            float edgeLine = 1.0 - smoothstep(f9.x * 0.5, f9.x * 0.5 + 0.75, inset);
            float hairKept = smoothstep(-f8.x, f8.x, d + (f0.w - f4.x) / w.g);
            hairA = edgeLine * reached * hairKept * rim * f9.y
                * lerp(0.5, 1.0, smoothstep(0.1, 1.5, thickness))
                * lerp(1.0, 0.55 + 0.45 * shimmer, f8.w);
        }
    }
    float a = 1.0 - (1.0 - bandA) * (1.0 - rimA);
    float total = 1.0 - (1.0 - a) * (1.0 - hairA);
    if (total <= 0.0005) return float4(col.rgb + dith / 255.0 * col.a, col.a);
    float flow = 0.62 + (ring ? turn / (2.0 * PI) : along * 0.2) + time * 0.13 + d * 0.0015 + (ring ? 0.0 : 0.05 * sin(w.q.y * 0.009 + time));
    float3 lab = paletteAt(flow);
    lab = lerp(lab, ahead.xyz, 0.5 * exp(-sq((d - 30.0) / 50.0)));
    lab = lerp(lab, behind.xyz, 0.5 * exp(-sq((d + 84.0) / 72.0)));
    lab.yz *= 1.22;
    lab = lerp(lab, float3(0.99, 0.0, 0.0), 0.7 * exp(-sq((d + 8.0) / 26.0)));
    float3 rimLab = paletteAt(aroundA / (2.0 * PI) + time * (0.12 + 0.25 * f8.w) + inset * 0.0012);
    rimLab.yz *= 1.1;
    lab = lerp(lab, rimLab, rimA / (rimA + bandA + 1e-4));
    float3 rgb = oklabToSRGB(lab);
    if (hairA > 0.0) {
        float3 hair = lerp(oklabToSRGB(rimLab), 1.0, f9.z * (0.5 + 0.5 * shimmer));
        rgb = (rgb * a * (1.0 - hairA) + hair * hairA) / total;
    }
    float noise = dith * 2.0 / 255.0;
    // The colour over the screens (premultiplied: what's under keeps its alpha where the colour doesn't cover it).
    float over = saturate(total + noise);
    return col * (1.0 - over) + float4(saturate(rgb + noise), 1.0) * over;
}
"#;

/// The constant buffer: 13 + 9 + 7 float4s (the size, ten of the front and style's, ahead, behind; the palette; the lumps).
const CB_FLOATS: usize = (13 + 9 + 7) * 4;

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>, String> {
    unsafe {
        let mut code = None;
        let mut errors = None;
        let r = D3DCompile(SHADER.as_ptr() as _, SHADER.len(), s!("wave.hlsl"), None, None, entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, Some(&mut errors));
        let bytes = |b: &ID3DBlob| std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec();
        if let Err(e) = r {
            let detail = errors.as_ref().map(|b| String::from_utf8_lossy(&bytes(b)).into_owned()).unwrap_or_default();
            return Err(format!("wave shader: {} {detail}", e.message()));
        }
        code.map(|c| bytes(&c)).ok_or_else(|| "wave shader: no code".to_string())
    }
}

fn bytecode() -> Result<&'static (Vec<u8>, Vec<u8>), String> {
    static CODE: OnceLock<Result<(Vec<u8>, Vec<u8>), String>> = OnceLock::new();
    CODE.get_or_init(|| Ok((compile(s!("vs"), s!("vs_5_0"))?, compile(s!("ps"), s!("ps_5_0"))?))).as_ref().map_err(|e| e.clone())
}

/// A texture the shader reads and Direct2D draws into (`target`) or from.
struct Tex {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    rtv: Option<ID3D11RenderTargetView>,
    bmp: ID2D1Bitmap1,
    w: u32,
    h: u32,
}

/// A screen: its pixels as copied, and two blurred copies (smaller: a blur needs fewer pixels).
struct Screen {
    sharp: Tex,
    near: Tex,
    far: Tex,
    format: DXGI_FORMAT,
}

/// Which screen a copy is of.
#[derive(Clone, Copy, PartialEq)]
pub enum Which {
    /// The one the wave leaves (copied once, when it starts).
    Left,
    /// The one it brings (copied every frame).
    Arriving,
}

pub struct Gpu {
    device: usize,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    left: Option<Screen>,
    arriving: Option<Screen>,
    out: Option<Tex>,
}

fn make_tex(g: &Gfx, w: u32, h: u32, format: DXGI_FORMAT, target: bool) -> Result<Tex, String> {
    let d3d = g.d3d();
    unsafe {
        let bind = if target { D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0 } else { D3D11_BIND_SHADER_RESOURCE.0 };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w.max(1),
            Height: h.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        d3d.CreateTexture2D(&desc, None, Some(&mut t)).map_err(err)?;
        let tex = t.ok_or("no texture")?;
        let mut v = None;
        d3d.CreateShaderResourceView(&tex, None, Some(&mut v)).map_err(err)?;
        let srv = v.ok_or("no view")?;
        let rtv = if target {
            let mut r = None;
            d3d.CreateRenderTargetView(&tex, None, Some(&mut r)).map_err(err)?;
            r
        } else {
            None
        };
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: g.dpi,
            dpiY: g.dpi,
            bitmapOptions: if target { D2D1_BITMAP_OPTIONS_TARGET } else { D2D1_BITMAP_OPTIONS_NONE },
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let surface: IDXGISurface = tex.cast().map_err(err)?;
        let bmp = g.dev.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props)).map_err(err)?;
        Ok(Tex { tex, srv, rtv, bmp, w: w.max(1), h: h.max(1) })
    }
}

/// How much smaller a copy blurred by `sigma` device pixels is kept (the package's: a fifth of the blur).
fn shrink(sigma_px: f32) -> u32 {
    ((sigma_px / 5.0).round() as u32).max(1)
}

/// The shader's constants for `front` over an area of `px` device pixels at `s` pixels a DIP.
fn constants(front: &Front, st: &Style, same: bool, radius: f32, px: (u32, u32), s: f32) -> [f32; CB_FLOATS] {
    let (w, h) = px;
    let (wd, hd) = (w as f32 / s, h as f32 / s);
    let lens = front.energy > 0.0 || front.gravity > 0.0;
    let mut cb = [0f32; CB_FLOATS];
    let mut put = |i: usize, v: [f32; 4]| cb[i * 4..i * 4 + 4].copy_from_slice(&v);
    put(0, [wd, hd, w as f32, h as f32]);
    put(1, [front.ox, front.oy, front.spine, front.radius]);
    put(2, [front.squash, front.time, front.energy, front.swell]);
    put(3, [front.gravity, front.glow, front.clear_radius, front.rim]);
    put(4, [front.tilt, if front.ring { 1.0 } else { 0.0 }, front.hold, if front.launched { 1.0 } else { 0.0 }]);
    put(5, [front.hair_clear_radius, if front.cleared { 0.0 } else { 1.0 }, if front.launched { 1.0 } else { 0.0 }, if lens { 1.0 } else { 0.0 }]);
    put(6, [if same { 1.0 } else { 0.0 }, st.amplitude, st.lens_width, st.aberration]);
    put(7, [if front.energy > 0.0 { st.blur.max(NEAR) } else { 0.0 }, st.blur_ahead, st.blur_behind, NEAR]);
    put(8, [st.lead, st.tail, st.strength, st.rim_width]);
    put(9, [st.rim_softness, radius, st.rim_unevenness, st.rim_pulse]);
    let n = st.palette.colours.len().min(9);
    put(10, [st.hairline_width, st.hairline_opacity, st.hairline_white, n as f32]);
    let a = oklab(st.palette.ahead);
    put(11, [a[0], a[1], a[2], 0.0]);
    let b = oklab(st.palette.behind);
    put(12, [b[0], b[1], b[2], 0.0]);
    for (k, c) in st.palette.colours.iter().take(9).enumerate() {
        let l = oklab(*c);
        put(13 + k, [l[0], l[1], l[2], 0.0]);
    }
    for (k, l) in lumps(front.time, wd, hd, radius, st.rim_pulse).iter().enumerate() {
        put(22 + k, [l[0], l[1], l[2], 0.0]);
    }

    cb
}

impl Gpu {
    pub fn new(g: &Gfx) -> Result<Gpu, String> {
        let (vs_code, ps_code) = bytecode()?;
        let d3d = g.d3d();
        unsafe {
            let mut vs = None;
            d3d.CreateVertexShader(vs_code, None, Some(&mut vs)).map_err(err)?;
            let mut ps = None;
            d3d.CreatePixelShader(ps_code, None, Some(&mut ps)).map_err(err)?;
            let desc = D3D11_BUFFER_DESC { ByteWidth: (CB_FLOATS * 4) as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut cb = None;
            d3d.CreateBuffer(&desc, None, Some(&mut cb)).map_err(err)?;
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            d3d.CreateSamplerState(&sd, Some(&mut sampler)).map_err(err)?;
            let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
            let mut raster = None;
            d3d.CreateRasterizerState(&rd, Some(&mut raster)).map_err(err)?;
            Ok(Gpu {
                device: d3d.as_raw() as usize,
                vs: vs.ok_or("no vertex shader")?,
                ps: ps.ok_or("no pixel shader")?,
                cb: cb.ok_or("no buffer")?,
                sampler: sampler.ok_or("no sampler")?,
                raster: raster.ok_or("no raster state")?,
                left: None,
                arriving: None,
                out: None,
            })
        }
    }

    /// Made on `g`'s device (not the WARP one the first frames drew on, nor one since lost).
    pub fn owned_by(&self, g: &Gfx) -> bool {
        self.device == g.d3d().as_raw() as usize
    }

    /// The screen left is gone (the wave ended).
    pub fn forget(&mut self) {
        self.left = None;
    }

    /// `px` (device pixels: left, top, right, bottom) of what's been drawn so far, copied as screen `which`, and
    /// its blurred copies (near and far, `far` DIPs). In a frame, with no clip or layer pushed.
    pub fn capture(&mut self, g: &Gfx, px: [u32; 4], which: Which, far: f32) -> Result<(), String> {
        let dc = &g.dev.dc;
        let s = g.dpi / 96.0;
        let (w, h) = (px[2] - px[0], px[3] - px[1]);
        unsafe {
            let target = dc.GetTarget().map_err(err)?;
            let target: ID2D1Bitmap1 = target.cast().map_err(err)?;
            let surface = target.GetSurface().map_err(err)?;
            let src: ID3D11Resource = surface.cast().map_err(err)?;
            let src_tex: ID3D11Texture2D = surface.cast().map_err(err)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut desc);
            let slot = match which {
                Which::Left => &mut self.left,
                Which::Arriving => &mut self.arriving,
            };
            let (ns, fs) = (shrink(NEAR * s), shrink(far.max(NEAR) * s));
            let fits = slot.as_ref().is_some_and(|sc| sc.format == desc.Format && sc.sharp.w == w && sc.sharp.h == h);
            if !fits {
                *slot = Some(Screen {
                    sharp: make_tex(g, w, h, desc.Format, false)?,
                    near: make_tex(g, w.div_ceil(ns), h.div_ceil(ns), DXGI_FORMAT_B8G8R8A8_UNORM, true)?,
                    far: make_tex(g, w.div_ceil(fs), h.div_ceil(fs), DXGI_FORMAT_B8G8R8A8_UNORM, true)?,
                    format: desc.Format,
                });
            }
            let Some(sc) = slot.as_ref() else { return Err("no screen".into()) };
            dc.Flush(None, None).map_err(err)?;
            let bx = D3D11_BOX { left: px[0], top: px[1], front: 0, right: px[2], bottom: px[3], back: 1 };
            g.d3d().GetImmediateContext().map_err(err)?.CopySubresourceRegion(&sc.sharp.tex, 0, 0, 0, 0, &src, 0, Some(&bx));
            // The blurred copies, drawn by Direct2D into their smaller targets.
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            for (t, sigma, k) in [(&sc.near, NEAR, ns), (&sc.far, far.max(NEAR), fs)] {
                dc.SetTarget(&t.bmp);
                dc.SetTransform(&windows_numerics::Matrix3x2::scale(1.0 / k as f32, 1.0 / k as f32));
                dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur).map_err(err)?;
                blur.SetInput(0, &sc.sharp.bmp, true);
                set_f32(&blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, sigma).map_err(err)?;
                set_u32(&blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32).map_err(err)?;
                dc.DrawImage(&blur.GetOutput().map_err(err)?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_COPY);
            }
            dc.SetTarget(&target);
            dc.SetTransform(&prev);
        }
        Ok(())
    }

    /// Runs the wave over `px` (device pixels, as captured) for `front`, and puts the result back on the target in
    /// place of what was there, inside corners of `radius` DIPs. `same`: there's no screen left, the one arriving
    /// swells and lights alone.
    pub fn draw(&mut self, g: &Gfx, px: [u32; 4], radius: f32, front: &Front, st: &Style, same: bool) -> Result<(), String> {
        let dc = &g.dev.dc;
        let s = g.dpi / 96.0;
        let (w, h) = (px[2] - px[0], px[3] - px[1]);
        let (wd, hd) = (w as f32 / s, h as f32 / s);
        if self.out.as_ref().is_none_or(|o| (o.w, o.h) != (w, h)) {
            self.out = Some(make_tex(g, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, true)?);
        }
        let Some(arriving) = &self.arriving else { return Err("nothing copied".into()) };
        let same = same || self.left.is_none();
        let left = if same { arriving } else { self.left.as_ref().unwrap_or(arriving) };
        let Some(out) = &self.out else { return Err("no output".into()) };

        let cb = constants(front, st, same, radius, (w, h), s);

        unsafe {
            dc.Flush(None, None).map_err(err)?;
            let ctx = g.d3d().GetImmediateContext().map_err(err)?;
            ctx.UpdateSubresource(&self.cb, 0, None, cb.as_ptr() as _, 0, 0);
            ctx.OMSetRenderTargets(Some(&[out.rtv.clone()]), None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.RSSetState(&self.raster);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            let views = [
                Some(left.sharp.srv.clone()),
                Some(left.near.srv.clone()),
                Some(left.far.srv.clone()),
                Some(arriving.sharp.srv.clone()),
                Some(arriving.near.srv.clone()),
                Some(arriving.far.srv.clone()),
            ];
            ctx.PSSetShaderResources(0, Some(&views));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None, None, None, None, None, None]));
            ctx.OMSetRenderTargets(None, None);

            // Back onto the target, replacing what's there (it's in the result already).
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            let (x, y) = (px[0] as f32 / s, px[1] as f32 / s);
            let dest = D2D_RECT_F { left: x, top: y, right: x + wd, bottom: y + hd };
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            if radius > 0.0 {
                let bp = D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR };
                let props = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: windows_numerics::Matrix3x2::translation(x, y) };
                if let Ok(brush) = dc.CreateBitmapBrush(&out.bmp, Some(&bp), Some(&props)) {
                    crate::squircle::Shape::new(dc, dest, radius).fill(dc, &brush);
                }
            } else {
                dc.DrawBitmap(&out.bmp, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            }
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            dc.SetTransform(&prev);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_constants() {
        let st = Style::new(Kind::Vertical);
        let f = front(0.3, Area { x: 300.0, y: 560.0, w: 200.0, h: 40.0 }, 800.0, 600.0, &st);
        let cb = constants(&f, &st, false, 10.0, (1200, 900), 1.5);
        assert_eq!(cb[0..4], [800.0, 600.0, 1200.0, 900.0]);
        assert!(cb.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn shader_compiles() {
        bytecode().unwrap();
    }

    #[test]
    fn lasts_as_the_package_says() {
        // Its playground: 3.62 s vertical; the ring's 0.25 + 3.93.
        assert!((Style::new(Kind::Vertical).total() - 3.62).abs() < 0.01);
        assert!((Style::new(Kind::Center).total() - 4.18).abs() < 0.01);
    }

    #[test]
    fn the_front_leaves_and_clears() {
        let st = Style::new(Kind::Vertical);
        let src = Area { x: 300.0, y: 560.0, w: 200.0, h: 40.0 };
        let gather = front(0.05, src, 800.0, 600.0, &st);
        assert!(!gather.launched && gather.gravity > 0.0 && gather.energy == 0.0);
        let mid = front(0.3, src, 800.0, 600.0, &st);
        assert!(mid.launched && !mid.cleared && mid.energy > 0.0 && mid.glow > 0.0);
        let end = front(0.99, src, 800.0, 600.0, &st);
        assert!(end.cleared && end.energy == 0.0 && end.glow == 0.0);
        // The edges' light is out by the end.
        assert!(front(1.0, src, 800.0, 600.0, &st).rim == 0.0);
    }

    #[test]
    fn sparks_stay_near_the_wave() {
        let st = Style::new(Kind::Vertical);
        let src = Area { x: 300.0, y: 560.0, w: 200.0, h: 40.0 };
        let all = sparks(&st);
        assert_eq!(all.len(), 64);
        for p in [0.05, 0.2, 0.5] {
            let f = front(p, src, 800.0, 600.0, &st);
            for s in &all {
                let (x, y, a) = spark_at(s, &f, src, &st);
                assert!(x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&a));
            }
        }
    }
}
