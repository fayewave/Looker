//! What the HDR decoders share: transfer functions, primaries, and the half-float pixels they hand on.
//!
//! An HDR decode ([`super::Colour::Linear`]) is premultiplied RGBA in IEEE half floats, linear, with Rec. 709
//! primaries (scRGB's), 8 bytes a pixel. Under `relative` 1.0 is SDR white (the GPU lifts it to the display's
//! SDR white level, like any SDR photo); otherwise 1.0 is 80 nits (scRGB as it is, a Windows HDR screenshot).
//! They are made only for an HDR display (`super::target`). Everywhere else [`decoded`] rolls the highlights off
//! into SDR white (video's curve, `yuv::tone`, with a knee from the image's own peak) and hands on 8-bit sRGB
//! (or tone-mapped half floats under Auto Color Management, keeping the gamut). A gain-map JPEG isn't one of
//! these: off an HDR display it shows its base, the SDR rendition its maker chose.

use super::Decoded;
use crate::colour::{Space, f16, srgb_to_linear};

/// BT.2408 reference white: where PQ and HLG put SDR white (a sheet of paper), in nits.
pub const REFERENCE_WHITE: f32 = 203.0;

/// An HDR decode's linear Rec. 709 pixels (straight, `alpha` None when opaque; `w x h`, the file's size) fitted
/// to the box and made ready for the screen the thread decodes for: HDR half floats on an HDR display (`absolute`:
/// 1.0 is 80 nits, as JPEG XR's scRGB, else SDR white), else tone-mapped to SDR. `what` names it in the trace.
#[allow(clippy::too_many_arguments)]
pub fn decoded(rgb: Vec<[f32; 3]>, alpha: Option<Vec<f32>>, w: u32, h: u32, box_w: u32, box_h: u32, absolute: bool, what: &str) -> Decoded {
    let (dw, dh, mut rgb, alpha) = fit(rgb, alpha, w, h, box_w, box_h);
    let target = super::target();
    if matches!(target, Space::Scrgb { hdr: true, .. }) {
        let peak = peak(&rgb);
        crate::trace::mark(format!("{what}: peak {peak:.2}x {}", if absolute { "80 nits" } else { "SDR white" }));
        let mut d = Decoded::still(dw, dh, to_half(&rgb, alpha.as_deref()), w, h, None);
        d.histogram = Some(Box::new(crate::metadata::Histogram::of(&sdr_bgra(&rgb))));
        d.colour = super::Colour::Linear { absolute, peak };
        return d;
    }
    // scRGB's 80-nit unit to SDR white: where the desktop's white sat when the screenshot was taken is unknown,
    // so BT.2408's reference white.
    if absolute {
        let k = 80.0 / REFERENCE_WHITE;
        rgb.iter_mut().for_each(|c| *c = c.map(|v| v * k));
    }
    let peak = peak(&rgb);
    tone_to_sdr(&mut rgb, peak);
    crate::trace::mark(format!("{what}: peak {peak:.2}x SDR white, tone-mapped to SDR"));
    if target.is_scrgb() {
        // Auto Color Management: the swap chain is scRGB but SDR white is the top; half floats keep the gamut.
        let mut d = Decoded::still(dw, dh, to_half(&rgb, alpha.as_deref()), w, h, None);
        d.histogram = Some(Box::new(crate::metadata::Histogram::of(&sdr_bgra(&rgb))));
        d.colour = super::Colour::Linear { absolute: false, peak: peak.min(1.0) };
        return d;
    }
    Decoded::still(dw, dh, to_bgra(&rgb, alpha.as_deref()), w, h, None)
}

/// Where the rolloff starts for an image whose brightest channel is `peak` SDR whites: video's knee from twice
/// SDR white up, easing to none as the peak comes down to SDR white (so a float file of SDR content is shown as
/// it is, and nothing jumps between the two).
fn knee(peak: f32) -> f32 {
    1.0 - (1.0 - crate::yuv::KNEE) * (peak - 1.0).clamp(0.0, 1.0)
}

/// The luminance of linear Rec. 709 RGB.
fn luma(c: &[f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The luminance the highlights are graded up to: the 99.9th percentile, so a few specular pixels don't squash
/// everything else into the top few code values (those few clip, as they would on a dimmer HDR panel).
fn bright_point(rgb: &[[f32; 3]]) -> f32 {
    let step = (rgb.len() / 250_000).max(1);
    let mut y: Vec<f32> = rgb.iter().step_by(step).map(luma).collect();
    if y.is_empty() {
        return 1.0;
    }
    let i = ((y.len() - 1) as f64 * 0.999) as usize;
    *y.select_nth_unstable_by(i, f32::total_cmp).1
}

/// Rolls highlights off into SDR white: luminance below the knee as it is, above it a log curve that leaves the
/// knee at slope 1 (no kink) and reaches 1.0 at the image's bright point, so the highlights keep their gradation
/// (video's curve, `yuv::tone`, knows no peak and flattened everything over twice SDR white); the colour scaled
/// with it. A colour with a channel still past 1.0 is then fitted, the brighter the more by pulling it towards grey
/// of its luminance, so the brightest light goes to white (keeping the hue instead turned a white sun orange).
pub fn tone_to_sdr(rgb: &mut [[f32; 3]], peak: f32) {
    if peak <= 1.0 {
        return;
    }
    let top = bright_point(rgb).min(peak).max(1.0 + 1e-3);
    let k = knee(top);
    let room = 1.0 - k;
    // In units of the room above the knee: the bright point is `u_top` (4 or more, see `knee`), and `a` makes
    // ln(1 + a u) / ln(1 + a u_top) leave the knee at slope 1 (a = ln(1 + a u_top), found by iterating).
    let u_top = (top - k) / room;
    let mut a = u_top;
    for _ in 0..40 {
        a = (1.0 + a * u_top).ln();
    }
    let scale = 1.0 / (1.0 + a * u_top).ln();
    for c in rgb {
        let mut y = luma(c);
        if y > k {
            let t = (k + room * ((1.0 + a * (y - k) / room).ln() * scale)).min(1.0);
            *c = c.map(|v| v * t / y);
            y = t;
        }
        let m = c[0].max(c[1]).max(c[2]);
        if m > 1.0 {
            // Two ways to fit: scaled down (hue and saturation kept, darker) or pulled towards grey (brightness
            // kept, paler). The brighter the colour the more of the second, so light near SDR white goes white
            // while a saturated colour below it stays saturated.
            let y = y.clamp(0.0, 1.0);
            let s = (1.0 - y) / (m - y);
            let w = (y * y) * (y * y);
            *c = c.map(|v| (y + (v - y) * s) * w + v / m * (1.0 - w));
        }
    }
}

/// Linear RGB (0..1, out of gamut clipped) to premultiplied, sRGB-encoded BGRA, as WIC's decodes come.
fn to_bgra(rgb: &[[f32; 3]], alpha: Option<&[f32]>) -> Vec<u8> {
    const N: usize = 16384;
    let table: Vec<f32> = (0..=N).map(|i| crate::colour::srgb_encode(i as f32 / N as f32)).collect();
    let enc = |v: f32| table[(v.clamp(0.0, 1.0) * N as f32).round() as usize];
    let mut out = Vec::with_capacity(rgb.len() * 4);
    for (i, c) in rgb.iter().enumerate() {
        let a = alpha.map_or(1.0, |a| a[i].clamp(0.0, 1.0));
        let q = |v: f32| (enc(v) * a * 255.0).round() as u8;
        out.extend_from_slice(&[q(c[2]), q(c[1]), q(c[0]), (a * 255.0).round() as u8]);
    }
    out
}

/// Linear RGB (straight, any range) to the premultiplied half-float pixels of an HDR decode.
pub fn to_half(rgb: &[[f32; 3]], alpha: Option<&[f32]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() * 8);
    for (i, c) in rgb.iter().enumerate() {
        let a = alpha.map_or(1.0, |a| a[i]);
        for v in [c[0] * a, c[1] * a, c[2] * a, a] {
            out.extend_from_slice(&f16(v).to_le_bytes());
        }
    }
    out
}

/// `rgb` clipped to SDR and sRGB-encoded as opaque BGRA (the info card's histogram of an HDR decode).
pub fn sdr_bgra(rgb: &[[f32; 3]]) -> Vec<u8> {
    let enc = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        let e = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (e * 255.0).round() as u8
    };
    rgb.iter().flat_map(|c| [enc(c[2]), enc(c[1]), enc(c[0]), 255]).collect()
}

/// The brightest channel value of `rgb`.
pub fn peak(rgb: &[[f32; 3]]) -> f32 {
    rgb.iter().fold(0.0f32, |m, c| m.max(c[0]).max(c[1]).max(c[2]))
}

/// SMPTE ST 2084 (PQ): a 0..1 signal to nits.
pub fn pq_to_nits(e: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let p = e.clamp(0.0, 1.0).powf(1.0 / M2);
    10000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

/// BT.2100 HLG: a 0..1 signal to scene light 0..1 (the inverse OETF).
pub fn hlg_to_scene(e: f32) -> f32 {
    const A: f32 = 0.178_832_77;
    const B: f32 = 0.284_668_92;
    const C: f32 = 0.559_910_7;
    let e = e.clamp(0.0, 1.0);
    if e <= 0.5 { e * e / 3.0 } else { (((e - C) / A).exp() + B) / 12.0 }
}

/// HLG scene light (Rec. 2020 RGB) to display nits on BT.2100's nominal 1000-nit display (system gamma 1.2).
pub fn hlg_to_nits(rgb: [f32; 3]) -> [f32; 3] {
    let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
    let k = 1000.0 * y.max(0.0).powf(0.2);
    [rgb[0] * k, rgb[1] * k, rgb[2] * k]
}

pub type Matrix = [[f32; 3]; 3];

pub const IDENTITY: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Linear Rec. 2020 to linear Rec. 709 (both D65).
pub const BT2020_TO_709: Matrix = [[1.6605, -0.5876, -0.0728], [-0.1246, 1.1329, -0.0083], [-0.0182, -0.1006, 1.1187]];

/// Linear Display P3 to linear Rec. 709 (both D65).
pub const P3_TO_709: Matrix = [[1.2249, -0.2247, 0.0], [-0.0420, 1.0419, 0.0], [-0.0197, -0.0786, 1.0979]];

pub fn apply(m: &Matrix, c: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
        m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
        m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
    ]
}

fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn invert(m: &Matrix) -> Option<Matrix> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-9 {
        return None;
    }
    let d = 1.0 / det;
    Some([
        [(m[1][1] * m[2][2] - m[1][2] * m[2][1]) * d, (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * d, (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * d],
        [(m[1][2] * m[2][0] - m[1][0] * m[2][2]) * d, (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * d, (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * d],
        [(m[1][0] * m[2][1] - m[1][1] * m[2][0]) * d, (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * d, (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * d],
    ])
}

/// sRGB's colorants as an ICC profile states them (D50-adapted), columns R, G, B.
const SRGB_D50: Matrix = [[0.436_074_7, 0.385_064_9, 0.143_080_4], [0.222_504_5, 0.716_878_6, 0.060_616_9], [0.013_932_2, 0.097_104_5, 0.714_173_3]];

/// Linear RGB in an RGB ICC profile's primaries to linear Rec. 709, from its `rXYZ`/`gXYZ`/`bXYZ` colorants
/// (a matrix/TRC profile; anything else gets `None`). The profile's transfer curve is not read: gain-map
/// bases are sRGB-encoded whatever their primaries.
pub fn icc_to_709(icc: &[u8]) -> Option<Matrix> {
    let be32 = |i: usize| icc.get(i..i + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let count = be32(128)? as usize;
    let mut cols = [[0.0f32; 3]; 3];
    let mut found = 0;
    for t in 0..count.min(64) {
        let at = 132 + t * 12;
        let sig = icc.get(at..at + 4)?;
        let col = match sig {
            b"rXYZ" => 0,
            b"gXYZ" => 1,
            b"bXYZ" => 2,
            _ => continue,
        };
        let off = be32(at + 4)? as usize;
        if icc.get(off..off + 4)? != b"XYZ " {
            return None;
        }
        for (k, v) in cols[col].iter_mut().enumerate() {
            *v = be32(off + 8 + k * 4)? as i32 as f32 / 65536.0;
        }
        found += 1;
    }
    if found != 3 {
        return None;
    }
    let base = [[cols[0][0], cols[1][0], cols[2][0]], [cols[0][1], cols[1][1], cols[2][1]], [cols[0][2], cols[1][2], cols[2][2]]];
    Some(mul(&invert(&SRGB_D50)?, &base))
}

/// Whether an ICC profile is sRGB in all but name: an RGB matrix/TRC profile with sRGB's colorants and its tone
/// curve on all three channels (a table or a parametric curve), and no lookup tables. Converting from it to sRGB
/// changes nothing, but cost WIC's colour transform 40 ms on a 24 MP JPEG fitted to the screen and 220 ms whole.
pub fn icc_is_srgb(icc: &[u8]) -> bool {
    let be32 = |i: usize| icc.get(i..i + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if icc.get(16..20) != Some(b"RGB ") {
        return false;
    }
    let Some(m) = icc_to_709(icc) else { return false };
    if m.iter().flatten().zip(IDENTITY.iter().flatten()).any(|(a, b)| (a - b).abs() > 0.003) {
        return false;
    }
    let Some(count) = be32(128) else { return false };
    let mut curves = 0;
    for t in 0..count.min(64) as usize {
        let at = 132 + t * 12;
        let Some(sig) = icc.get(at..at + 4) else { return false };
        match sig {
            b"A2B0" | b"A2B1" | b"A2B2" | b"B2A0" | b"B2A1" | b"B2A2" => return false,
            b"rTRC" | b"gTRC" | b"bTRC" => {
                let (Some(off), Some(size)) = (be32(at + 4), be32(at + 8)) else { return false };
                let Some(tag) = icc.get(off as usize..(off as usize).saturating_add(size as usize)) else { return false };
                if !curve_is_srgb(tag) {
                    return false;
                }
                curves += 1;
            }
            _ => {}
        }
    }
    curves == 3
}

/// An ICC `curv` or `para` tag that follows the sRGB curve to within ~half an 8-bit step.
fn curve_is_srgb(tag: &[u8]) -> bool {
    let be16 = |i: usize| tag.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let s15 = |i: usize| tag.get(i..i + 4).map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65536.0);
    let eval: Box<dyn Fn(f32) -> f32> = match tag.get(..4) {
        Some(b"curv") => {
            let Some(n) = tag.get(8..12).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize) else { return false };
            if n < 2 {
                return false; // linear, or a plain gamma: not sRGB's curve
            }
            let Some(table) = (0..n).map(|i| be16(12 + i * 2).map(|v| v as f32 / 65535.0)).collect::<Option<Vec<f32>>>() else { return false };
            Box::new(move |x| {
                let p = x * (table.len() - 1) as f32;
                let i = (p as usize).min(table.len() - 2);
                table[i] + (table[i + 1] - table[i]) * (p - i as f32)
            })
        }
        Some(b"para") => {
            let Some(kind) = be16(8) else { return false };
            let n = match kind {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => return false,
            };
            let Some(p) = (0..n).map(|i| s15(12 + i * 4)).collect::<Option<Vec<f32>>>() else { return false };
            Box::new(move |x| {
                let pow = |v: f32| v.max(0.0).powf(p[0]);
                match kind {
                    0 => pow(x),
                    1 => if x >= -p[2] / p[1] { pow(p[1] * x + p[2]) } else { 0.0 },
                    2 => if x >= -p[2] / p[1] { pow(p[1] * x + p[2]) + p[3] } else { p[3] },
                    3 => if x >= p[4] { pow(p[1] * x + p[2]) } else { p[3] * x },
                    _ => if x >= p[4] { pow(p[1] * x + p[2]) + p[5] } else { p[3] * x + p[6] },
                }
            })
        }
        _ => return false,
    };
    (0..=32).all(|i| {
        let x = i as f32 / 32.0;
        let want = srgb_to_linear(x);
        (eval(x) - want).abs() <= 0.001 + 0.01 * want
    })
}

/// The sRGB transfer curve as a table over 8-bit values.
pub fn srgb_table() -> [f32; 256] {
    std::array::from_fn(|i| srgb_to_linear(i as f32 / 255.0))
}

/// Area-average downscale of straight RGB (+ alpha) from `w x h` to fit `box_w x box_h` (no upscaling; `(0, 0)`
/// keeps the size). Returns the new size.
pub fn fit(rgb: Vec<[f32; 3]>, alpha: Option<Vec<f32>>, w: u32, h: u32, box_w: u32, box_h: u32) -> (u32, u32, Vec<[f32; 3]>, Option<Vec<f32>>) {
    let s = super::wic::fit_scale(w, h, box_w, box_h);
    if s >= 1.0 {
        return (w, h, rgb, alpha);
    }
    let dw = ((w as f64 * s).round() as u32).max(1);
    let dh = ((h as f64 * s).round() as u32).max(1);
    let mut out = vec![[0.0f32; 3]; (dw * dh) as usize];
    let mut out_a = alpha.as_ref().map(|_| vec![0.0f32; (dw * dh) as usize]);
    let (fx, fy) = (w as f64 / dw as f64, h as f64 / dh as f64);
    for oy in 0..dh {
        let (y0, y1) = ((oy as f64 * fy) as u32, (((oy + 1) as f64 * fy).ceil() as u32).min(h));
        for ox in 0..dw {
            let (x0, x1) = ((ox as f64 * fx) as u32, (((ox + 1) as f64 * fx).ceil() as u32).min(w));
            let mut acc = [0.0f32; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) as usize;
                    // Weighted by alpha, so transparent pixels don't darken the edges.
                    let a = alpha.as_ref().map_or(1.0, |a| a[i]);
                    acc[0] += rgb[i][0] * a;
                    acc[1] += rgb[i][1] * a;
                    acc[2] += rgb[i][2] * a;
                    acc[3] += a;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as f32;
            let o = (oy * dw + ox) as usize;
            if acc[3] > 0.0 {
                out[o] = [acc[0] / acc[3], acc[1] / acc[3], acc[2] / acc[3]];
            }
            if let Some(a) = &mut out_a {
                a[o] = acc[3] / n;
            }
        }
    }
    (dw, dh, out, out_a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_srgb_profile_is_srgb_and_a_changed_one_is_not() {
        let path = std::path::Path::new(&std::env::var("WINDIR").unwrap()).join(r"System32\spool\drivers\color\sRGB Color Space Profile.icm");
        let Ok(icc) = std::fs::read(path) else { return };
        assert!(icc_is_srgb(&icc));
        // Its tone curves made a plain 2.2 gamma: not sRGB.
        let mut gamma = icc.clone();
        let be32 = |p: &[u8], i: usize| u32::from_be_bytes(p[i..i + 4].try_into().unwrap()) as usize;
        for t in 0..be32(&icc, 128) {
            let at = 132 + t * 12;
            if matches!(&icc[at..at + 4], b"rTRC" | b"gTRC" | b"bTRC") {
                let off = be32(&icc, at + 4);
                gamma[off + 8..off + 12].copy_from_slice(&1u32.to_be_bytes());
                gamma[off + 12..off + 14].copy_from_slice(&0x0233u16.to_be_bytes());
            }
        }
        assert!(!icc_is_srgb(&gamma));
        // Its red colorant moved: not sRGB.
        let mut moved = icc.clone();
        for t in 0..be32(&icc, 128) {
            let at = 132 + t * 12;
            if &icc[at..at + 4] == b"rXYZ" {
                let off = be32(&icc, at + 4);
                moved[off + 8..off + 12].copy_from_slice(&((0.46 * 65536.0) as i32).to_be_bytes());
            }
        }
        assert!(!icc_is_srgb(&moved));
    }

    #[test]
    fn pq_reference_points() {
        assert!(pq_to_nits(0.0) < 0.001);
        assert!((pq_to_nits(1.0) - 10000.0).abs() < 1.0);
        // 0.58 of the PQ signal is ~203 nits (BT.2408's reference white).
        assert!((pq_to_nits(0.5807) - 203.0).abs() < 2.0);
    }

    #[test]
    fn hlg_reference_points() {
        assert!((hlg_to_scene(0.5) - 1.0 / 12.0).abs() < 1e-5);
        assert!((hlg_to_scene(1.0) - 1.0).abs() < 1e-3);
        // HLG 75 % is BT.2408's reference white: ~203 nits on the 1000-nit display.
        let e = hlg_to_scene(0.75);
        assert!((hlg_to_nits([e, e, e])[0] - 203.0).abs() < 3.0);
    }

    #[test]
    fn srgb_profile_colorants_are_identity() {
        let icc = std::fs::read(r"C:\Windows\System32\spool\drivers\color\sRGB Color Space Profile.icm").unwrap();
        let m = icc_to_709(&icc).unwrap();
        for i in 0..3 {
            for j in 0..3 {
                assert!((m[i][j] - IDENTITY[i][j]).abs() < 0.01, "{m:?}");
            }
        }
    }

    #[test]
    fn white_stays_white_through_the_matrices() {
        for m in [BT2020_TO_709, P3_TO_709] {
            let w = apply(&m, [1.0, 1.0, 1.0]);
            assert!(w.iter().all(|v| (v - 1.0).abs() < 0.01), "{w:?}");
        }
    }

    #[test]
    fn tone_to_sdr_rolls_off_highlights() {
        // SDR content in a float file is left as it is.
        let mut sdr = vec![[0.2, 0.5, 1.0]];
        tone_to_sdr(&mut sdr, 1.0);
        assert_eq!(sdr[0], [0.2, 0.5, 1.0]);
        // A grey ramp up to each peak: luminance under the knee as it is, never past SDR white, never darker
        // for brighter, the peak itself at SDR white (the gradation reaches it), SDR white below it.
        for peak in [1.05f32, 1.5, 2.0, 4.93, 49.0] {
            let k = knee(peak);
            let mut v: Vec<[f32; 3]> = (0..=400).map(|i| i as f32 / 400.0 * peak).map(|m| [m, m, m]).collect();
            let before = v.clone();
            tone_to_sdr(&mut v, peak);
            let mut last = -1.0;
            for (a, b) in before.iter().zip(&v) {
                if a[0] <= k {
                    assert_eq!(a, b);
                }
                assert!(b[0] <= 1.0 && b[0] > last - 1e-6, "peak {peak}: {a:?} -> {b:?}");
                last = b[0];
            }
            assert!(last > 0.999, "peak {peak}: {last}");
            let white = v[(400.0 / peak) as usize][0];
            assert!(white < 1.0 && white > 0.8, "peak {peak}: SDR white -> {white}");
        }
        // A saturated colour brighter than SDR white turns towards white rather than clipping a channel.
        let mut c = vec![[3.0, 1.0, 0.2], [0.0, 0.0, 0.0], [4.0, 4.0, 4.0]];
        tone_to_sdr(&mut c, 4.0);
        assert!(c[0][0] <= 1.0 && c[0][1] > 1.0 / 3.0 && c[0][2] > 0.2 / 3.0, "{:?}", c[0]);
        // Video's knee from twice SDR white up.
        assert_eq!(knee(3.0), crate::yuv::KNEE);
        assert_eq!(knee(1.0), 1.0);
    }

    #[test]
    fn decoded_follows_the_screen() {
        use super::super::{Colour, TARGET};
        // Bright white light (the peak), a bright orange, a shadow.
        let rgb = || [[[4.0, 4.0, 4.0]; 8].as_slice(), &[[1.5, 0.75, 0.19], [0.25, 0.25, 0.25]]].concat();
        let with = |s: Space, absolute: bool| {
            TARGET.with(|t| *t.borrow_mut() = s);
            let d = decoded(rgb(), None, 10, 1, 0, 0, absolute, "test");
            TARGET.with(|t| *t.borrow_mut() = Space::Srgb);
            d
        };
        let hdr = with(Space::Scrgb { white_nits: 200.0, hdr: true }, false);
        assert!(matches!(hdr.colour, Colour::Linear { absolute: false, peak } if peak == 4.0));
        assert_eq!(hdr.frames[0].pixels.len(), 80);
        let acm = with(Space::Scrgb { white_nits: 80.0, hdr: false }, false);
        assert!(matches!(acm.colour, Colour::Linear { peak, .. } if peak <= 1.0));
        let sdr = with(Space::Srgb, false);
        assert_eq!(sdr.colour, Colour::Srgb);
        let px = &sdr.frames[0].pixels;
        assert_eq!(px.len(), 40);
        // BGRA: the peak white, the orange at the top and still orange (neither clipped to yellow nor washed out
        // to cream), the shadow as it was (0.25 -> 137).
        assert_eq!(&px[..4], &[255, 255, 255, 255]);
        let o = &px[32..36];
        assert!(o[2] == 255 && o[1] < 225 && o[0] < 180 && o[0] < o[1], "{o:?}");
        assert_eq!(&px[36..40], &[137, 137, 137, 255]);
        // Absolute scRGB (80 nits = 1.0) comes down to SDR white = 203 nits first.
        let abs = with(Space::Srgb, true);
        assert!(abs.frames[0].pixels[36] < 100);
    }

    /// Each of `LOOKER_HDR_FILES` (`|`-separated) decoded for an SDR screen, written beside `LOOKER_HDR_OUT` as
    /// `<name>-sdr.png`, with `<name>-clipped.png` (the HDR decode cut at SDR white, as Looker showed float files
    /// before) to compare. `cargo test --release -- --ignored --nocapture sdr_renditions`
    #[test]
    #[ignore]
    fn sdr_renditions() {
        use super::super::{Colour, TARGET, decode};
        use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        let files = std::env::var("LOOKER_HDR_FILES").expect("set LOOKER_HDR_FILES");
        let out = std::path::PathBuf::from(std::env::var("LOOKER_HDR_OUT").expect("set LOOKER_HDR_OUT"));
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let half = |h: u16| {
            let (s, e, m) = ((h >> 15) as u32, ((h >> 10) & 31) as i32, (h & 1023) as f32);
            let v = if e == 0 { m / 1024.0 * 2f32.powi(-14) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
            if s == 1 { -v } else { v }
        };
        let save = |name: String, w: u32, h: u32, rgba: Vec<u8>| image::RgbaImage::from_raw(w, h, rgba).unwrap().save(out.join(name)).unwrap();
        for p in files.split('|').map(std::path::PathBuf::from) {
            let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
            let t = std::time::Instant::now();
            let d = decode(&f, &p, 1600, 1600, true).unwrap();
            println!("{stem}: {}x{} {:?} in {:.0} ms", d.width, d.height, d.colour, t.elapsed().as_secs_f64() * 1000.0);
            let rgba = d.frames[0].pixels.chunks_exact(4).flat_map(|b| [b[2], b[1], b[0], b[3]]).collect();
            save(format!("{stem}-sdr.png"), d.width, d.height, rgba);
            TARGET.with(|t| *t.borrow_mut() = Space::Scrgb { white_nits: 80.0, hdr: true });
            let d = decode(&f, &p, 1600, 1600, true).unwrap();
            TARGET.with(|t| *t.borrow_mut() = Space::Srgb);
            let Colour::Linear { absolute, .. } = d.colour else { continue };
            let k = if absolute { 80.0 / REFERENCE_WHITE } else { 1.0 };
            let lin: Vec<[f32; 3]> = d.frames[0].pixels.chunks_exact(8).map(|b| {
                let c = |i: usize| half(u16::from_le_bytes([b[i], b[i + 1]]));
                let a = c(6).max(1e-6);
                [c(0) / a * k, c(2) / a * k, c(4) / a * k]
            }).collect();
            let rgba = sdr_bgra(&lin).chunks_exact(4).flat_map(|b| [b[2], b[1], b[0], 255]).collect();
            save(format!("{stem}-clipped.png"), d.width, d.height, rgba);
        }
    }

    #[test]
    fn fit_averages_and_keeps_size_when_small() {
        let rgb = vec![[0.0, 0.0, 0.0], [2.0, 2.0, 2.0], [0.0, 0.0, 0.0], [2.0, 2.0, 2.0]];
        let (w, h, out, _) = fit(rgb.clone(), None, 2, 2, 1, 1);
        assert_eq!((w, h), (1, 1));
        assert!((out[0][0] - 1.0).abs() < 1e-6);
        let (w, h, _, _) = fit(rgb, None, 2, 2, 0, 0);
        assert_eq!((w, h), (2, 2));
    }
}
