//! Photos with an HDR gain map. The file is an ordinary SDR photo with a second, small picture whose pixels say how
//! much brighter each part of it is in its HDR rendition. On an HDR display the two are combined into an HDR decode
//! ([`super::hdr`]), boosted only as far as the display can go above SDR white; everywhere else the gain map is
//! skipped and the photo decodes as usual.
//!
//! In a JPEG the map is another JPEG after it, found through the MPF index, and what it means is said by Adobe's XMP
//! (`hdrgm:`; Android's Ultra HDR, Lightroom), by ISO 21496-1's binary segment, or by Apple's XMP with the strength in
//! the photo's maker note (iPhone). An iPhone's HEIC has Apple's as an auxiliary image. (A HEIC or AVIF with ISO's own
//! `tmap` item and nothing else isn't read.)

use std::path::Path;

use windows::Win32::Graphics::Imaging::*;

use super::hdr::{self, Matrix};
use super::{Colour, Decoded, wic};
use crate::colour::Space;

/// How to read a gain map, per channel (one value repeated for a single-channel map). Logs are base 2.
#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    pub gain_min: [f32; 3],
    pub gain_max: [f32; 3],
    pub gamma: [f32; 3],
    pub offset_sdr: [f32; 3],
    pub offset_hdr: [f32; 3],
    pub capacity_min: f32,
    pub capacity_max: f32,
    /// Apple's: the map holds how far the boost goes from none to all of it, in light, under Rec. 709's curve.
    pub apple: bool,
}

impl Params {
    /// How much of the full gain a display with `headroom` (peak / SDR white) gets, 0..1.
    pub fn weight(&self, headroom: f32) -> f32 {
        let h = headroom.max(1.0).log2();
        if self.capacity_max <= self.capacity_min {
            return if h >= self.capacity_max { 1.0 } else { 0.0 };
        }
        ((h - self.capacity_min) / (self.capacity_max - self.capacity_min)).clamp(0.0, 1.0)
    }

    /// The linear boost for each 8-bit gain-map value, per channel, at `weight`.
    fn tables(&self, weight: f32) -> [[f32; 256]; 3] {
        std::array::from_fn(|c| {
            std::array::from_fn(|v| {
                let g = v as f32 / 255.0;
                let log = if self.apple { self.apple_log(g) } else { self.gain_min[c] + (self.gain_max[c] - self.gain_min[c]) * g.powf(1.0 / self.gamma[c]) };
                (log * weight).exp2()
            })
        })
    }

    /// Apple's boost for a map value of 0..1, base 2.
    fn apple_log(&self, v: f32) -> f32 {
        let light = if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) };
        (1.0 + (self.gain_max[0].exp2() - 1.0) * light).log2()
    }

    /// Apple's, of a photo that can be `stops` brighter than SDR white.
    fn of_apple(stops: f32) -> Option<Params> {
        (stops > 0.0 && stops < 16.0).then_some(Params { gain_min: [0.0; 3], gain_max: [stops; 3], gamma: [1.0; 3], offset_sdr: [0.0; 3], offset_hdr: [0.0; 3], capacity_min: 0.0, capacity_max: stops, apple: true })
    }

    /// As Adobe's XMP packet says it (an Apple map's pixels are put into its terms first, `carry`).
    fn xmp(&self) -> String {
        // (Values that are the same for every channel as attributes: some readers look only there.)
        let values = [("GainMapMin", self.gain_min), ("GainMapMax", self.gain_max), ("Gamma", self.gamma), ("OffsetSDR", self.offset_sdr), ("OffsetHDR", self.offset_hdr)];
        let one: String = values.iter().filter(|(_, v)| v[0] == v[1] && v[1] == v[2]).map(|(name, v)| format!(" hdrgm:{name}=\"{}\"", v[0])).collect();
        let three = values.iter().filter(|(_, v)| v[0] != v[1] || v[1] != v[2]).map(|(name, v)| format!("<hdrgm:{name}><rdf:Seq><rdf:li>{}</rdf:li><rdf:li>{}</rdf:li><rdf:li>{}</rdf:li></rdf:Seq></hdrgm:{name}>", v[0], v[1], v[2])).collect::<String>();
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\" hdrgm:BaseRenditionIsHDR=\"False\" hdrgm:HDRCapacityMin=\"{}\" hdrgm:HDRCapacityMax=\"{}\"{one}>{three}</rdf:Description></rdf:RDF></x:xmpmeta>",
            self.capacity_min,
            self.capacity_max
        )
    }
}

/// The JPEG's marker segments before its scan: (marker, payload).
fn segments(jpeg: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    if jpeg.get(..2) != Some(&[0xFF, 0xD8]) {
        return out;
    }
    let mut i = 2;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        let m = jpeg[i + 1];
        if m == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if m == 0xDA || m == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        let Some(payload) = jpeg.get(i + 4..i + 2 + len) else { break };
        out.push((m, payload));
        i += 2 + len;
    }
    out
}

pub(super) const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// How much of a JPEG `decode` reads to find its XMP: EXIF (with its thumbnail), ICC and XMP segments are 64 KB
/// at most each and come before the scan.
const HEAD: usize = 512 << 10;

fn xmp(jpeg: &[u8]) -> Option<String> {
    segments(jpeg).into_iter().find(|(m, p)| *m == 0xE1 && p.starts_with(XMP)).map(|(_, p)| String::from_utf8_lossy(&p[XMP.len()..]).into_owned())
}

/// Byte offset and length of the images after the first in the MPF index (APP2 `MPF\0`).
fn mpf_others(jpeg: &[u8]) -> Vec<(usize, usize)> {
    mpf(jpeg).unwrap_or_default()
}

fn mpf(jpeg: &[u8]) -> Option<Vec<(usize, usize)>> {
    // The offsets in the index count from the TIFF header that follows `MPF\0` (past the EXIF and any
    // extended XMP: ~84 KB into a Pixel's photo).
    let (_, payload) = segments(jpeg).into_iter().find(|(m, p)| *m == 0xE2 && p.starts_with(b"MPF\0"))?;
    let base = payload.as_ptr() as usize - jpeg.as_ptr() as usize + 4;
    let t = jpeg.get(base..)?;
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |i: usize| t.get(i..i + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |i: usize| t.get(i..i + 4).map(|b| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) });
    let ifd = u32_at(4)? as usize;
    let n = u16_at(ifd)? as usize;
    for k in 0..n.min(32) {
        let e = ifd + 2 + k * 12;
        if u16_at(e)? == 0xB002 {
            // MP entries, 16 bytes each: attributes, size, offset, two dependent-image entries.
            let count = u32_at(e + 4)? as usize;
            let at = u32_at(e + 8)? as usize;
            let one = |i: usize| {
                let (size, off) = (u32_at(at + i * 16 + 4)? as usize, u32_at(at + i * 16 + 8)? as usize);
                (off > 0 && size > 0 && jpeg.len() >= base + off + size).then_some((base + off, size))
            };
            return Some((1..(count / 16).min(16)).filter_map(one).collect());
        }
    }
    None
}

/// The values of `hdrgm:<name>`: an attribute, an element, or an element holding an `rdf:Seq` (per channel).
fn values(xmp: &str, name: &str) -> Option<Vec<f32>> {
    let attr = format!("hdrgm:{name}=\"");
    if let Some(i) = xmp.find(&attr) {
        let rest = &xmp[i + attr.len()..];
        return rest[..rest.find('"')?].trim().parse().ok().map(|v| vec![v]);
    }
    let open = format!("<hdrgm:{name}>");
    let i = xmp.find(&open)? + open.len();
    let body = &xmp[i..i + xmp[i..].find(&format!("</hdrgm:{name}>"))?];
    if body.contains("<rdf:li") {
        let v: Vec<f32> = body.split("<rdf:li").skip(1).filter_map(|li| li.split_once('>')?.1.split('<').next()?.trim().parse().ok()).collect();
        return (!v.is_empty()).then_some(v);
    }
    body.trim().parse().ok().map(|v| vec![v])
}

/// The gain map's parameters from its XMP; `None` without them or when the base is the HDR rendition.
pub fn params(xmp: &str) -> Option<Params> {
    if !xmp.contains("hdrgm:") {
        return None;
    }
    let base_is_hdr = xmp.contains("hdrgm:BaseRenditionIsHDR=\"True\"") || xmp.contains("<hdrgm:BaseRenditionIsHDR>True<");
    if base_is_hdr {
        return None;
    }
    let three = |name: &str, default: f32| -> [f32; 3] {
        match values(xmp, name) {
            Some(v) if v.len() >= 3 => [v[0], v[1], v[2]],
            Some(v) if !v.is_empty() => [v[0]; 3],
            _ => [default; 3],
        }
    };
    let gain_max = three("GainMapMax", f32::NAN);
    if gain_max[0].is_nan() {
        return None; // the one value without a default
    }
    let capacity_min = values(xmp, "HDRCapacityMin").map_or(0.0, |v| v[0]);
    let capacity_max = values(xmp, "HDRCapacityMax").map_or(gain_max[0], |v| v[0]);
    let gamma = three("Gamma", 1.0).map(|g| if g > 0.0 { g } else { 1.0 });
    Some(Params {
        gain_min: three("GainMapMin", 0.0),
        gain_max,
        gamma,
        offset_sdr: three("OffsetSDR", 1.0 / 64.0),
        offset_hdr: three("OffsetHDR", 1.0 / 64.0),
        capacity_min,
        capacity_max,
        apple: false,
    })
}

/// How ISO 21496-1's segment starts.
const ISO: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

/// The gain map's parameters from its ISO 21496-1 segment; None when the base is the HDR rendition.
fn iso_params(map: &[u8]) -> Option<Params> {
    let p = segments(map).into_iter().find(|(m, p)| *m == 0xE2 && p.starts_with(ISO))?.1.get(ISO.len()..)?;
    let word = |i: usize| p.get(i..i + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    // The least version that can read it, the writer's, and flags: a map per channel, and one denominator for all.
    if p.get(..2)? != [0, 0] {
        return None;
    }
    let flags = *p.get(4)?;
    let (channels, common) = (if flags & 0x80 != 0 { 3 } else { 1 }, flags & 8 != 0);
    let mut at = 5;
    let denominator = if common {
        at += 4;
        word(5)?
    } else {
        0
    };
    let mut next = |signed: bool| {
        let n = word(at)?;
        at += 4;
        let d = if common {
            denominator
        } else {
            at += 4;
            word(at - 4)?
        };
        (d != 0).then(|| if signed { n as i32 as f64 } else { n as f64 } / d as f64).map(|v| v as f32)
    };
    let (base, other) = (next(false)?, next(false)?);
    if other <= base {
        return None;
    }
    let mut out = Params { gain_min: [0.0; 3], gain_max: [0.0; 3], gamma: [1.0; 3], offset_sdr: [0.0; 3], offset_hdr: [0.0; 3], capacity_min: base, capacity_max: other, apple: false };
    for c in 0..channels {
        let v = [next(true)?, next(true)?, next(false)?, next(true)?, next(true)?];
        for k in if channels == 1 { 0..3 } else { c..c + 1 } {
            (out.gain_min[k], out.gain_max[k], out.gamma[k], out.offset_sdr[k], out.offset_hdr[k]) = (v[0], v[1], if v[2] > 0.0 { v[2] } else { 1.0 }, v[3], v[4]);
        }
    }
    Some(out)
}

/// How many stops above SDR white an iPhone's photo goes: from its maker note, as Apple describes, else as the map's XMP
/// `says`.
fn apple_stops(photo: &[u8], says: &str) -> Option<f32> {
    maker_note(photo).and_then(|n| apple_note(&n)).or_else(|| {
        let after = &says[says.find("HDRGainMapHeadroom")? + "HDRGainMapHeadroom".len()..];
        let v: f32 = after.trim_start_matches(['=', '"', '>']).split(['"', '<']).next()?.trim().parse().ok()?;
        (v > 1.0).then(|| v.log2())
    })
}

fn maker_note(photo: &[u8]) -> Option<Vec<u8>> {
    let e = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(photo)).ok()?;
    match &e.get_field(exif::Tag::MakerNote, exif::In::PRIMARY)?.value {
        exif::Value::Undefined(b, _) => Some(b.clone()),
        _ => None,
    }
}

/// The stops an Apple maker note gives: its tags 33 (HDRHeadroom) and 48 (HDRGain).
fn apple_note(n: &[u8]) -> Option<f32> {
    if !n.starts_with(b"Apple iOS\0") || n.get(12..14) != Some(b"MM") {
        return None;
    }
    let short = |i: usize| n.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let long = |i: usize| n.get(i..i + 4).map(|b| i32::from_be_bytes(b.try_into().unwrap()));
    let tag = |t: u16| {
        (0..short(14)? as usize).map(|k| 16 + k * 12).find(|&e| short(e) == Some(t) && short(e + 2) == Some(10)).and_then(|e| {
            let at = long(e + 8)? as usize;
            let (v, d) = (long(at)?, long(at.checked_add(4)?)?);
            (d != 0).then(|| v as f32 / d as f32)
        })
    };
    let (headroom, gain) = (tag(33)?, tag(48)?);
    let stops = match (headroom < 1.0, gain <= 0.01) {
        (true, true) => -20.0 * gain + 1.8,
        (true, false) => -0.101 * gain + 1.601,
        (false, true) => -70.0 * gain + 3.0,
        (false, false) => -0.303 * gain + 2.303,
    };
    Some(stops.max(0.0))
}

/// A photo's gain map.
struct Map<'a> {
    pixels: Stored<'a>,
    params: Params,
}

enum Stored<'a> {
    /// A JPEG, lying as the photo is stored.
    Jpeg(&'a [u8]),
    /// Straight RGBA, upright.
    Upright(u32, u32, Vec<u8>),
}

fn is_heif(b: &[u8]) -> bool {
    b.get(4..8) == Some(b"ftyp")
}

/// Whether the photo that starts with `head` can have a map: every JPEG and HEIC asks on an HDR display.
fn may_have(head: &[u8]) -> bool {
    if is_heif(head) {
        return head.windows(APPLE.len()).any(|w| w == APPLE);
    }
    let segs = segments(head);
    segs.iter().any(|(m, p)| match m {
        0xE1 if p.starts_with(XMP) => p.windows(5).any(|w| w == b"hdrgm"),
        0xE1 => p.starts_with(b"Exif\0") && p.windows(10).any(|w| w == b"Apple iOS\0") && segs.iter().any(|(m, p)| *m == 0xE2 && p.starts_with(b"MPF\0")),
        0xE2 => p.starts_with(ISO),
        _ => false,
    })
}

/// What Apple calls its map.
const APPLE: &[u8] = b"aux:hdrgainmap";

/// The map in `photo` (a JPEG or HEIC).
fn find(photo: &[u8]) -> Option<Map<'_>> {
    if is_heif(photo) {
        if !may_have(photo) {
            return None;
        }
        // The map's XMP is a plain item of the file.
        let says = photo.windows(18).position(|w| w == b"HDRGainMapHeadroom").map(|i| String::from_utf8_lossy(&photo[i..(i + 64).min(photo.len())]).into_owned()).unwrap_or_default();
        let params = Params::of_apple(apple_stops(photo, &says)?)?;
        let (w, h, rgba, _) = super::heif::gain_map(photo).map_err(|e| crate::trace::mark(format!("gain map: {e}"))).ok()?;
        return Some(Map { pixels: Stored::Upright(w, h, rgba), params });
    }
    let mut others = mpf_others(photo).into_iter().filter_map(|(at, len)| photo.get(at..at + len));
    let first = others.clone().next()?;
    others
        .find_map(|map| {
            let says = xmp(map).unwrap_or_default();
            let apple = || (says.contains("aux:hdrgainmap") || says.contains("HDRGainMapVersion")).then(|| Params::of_apple(apple_stops(photo, &says)?)).flatten();
            let params = params(&says).or_else(|| iso_params(map)).or_else(apple)?;
            Some(Map { pixels: Stored::Jpeg(map), params })
        })
        .or_else(|| Some(Map { pixels: Stored::Jpeg(first), params: params(&xmp(photo)?)? }))
}

/// `Ok(None)` unless the display is HDR and the photo has a gain map Looker can read.
pub fn decode(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<Option<Decoded>, String> {
    let headroom = match super::target() {
        s @ Space::Scrgb { hdr: true, .. } => s.headroom(),
        _ => return Ok(None),
    };
    if headroom <= 1.0 {
        return Ok(None);
    }
    // Only the head first: every JPEG and HEIC asks here on an HDR display, and what says "gain map" sits near its
    // start (a 24 MP JPEG was read whole for nothing).
    let mut head = Vec::new();
    {
        use std::io::Read;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        file.take(HEAD as u64).read_to_end(&mut head).map_err(|e| e.to_string())?;
    }
    if !may_have(&head) {
        return Ok(None);
    }
    let bytes = if head.len() < HEAD { head } else { std::fs::read(path).map_err(|e| e.to_string())? };
    let Some(map) = find(&bytes) else { return Ok(None) };
    let p = &map.params;
    let weight = p.weight(headroom);
    if weight <= 0.0 {
        return Ok(None);
    }

    let e = |e: windows::core::Error| e.message().to_string();
    let source = wic::Source::Memory(&bytes);
    let mut base = match wic::decode(f, source, box_w, box_h) {
        // (Without Windows' HEVC extension.)
        Err(_) if is_heif(&bytes) => super::fallback::heif(f, path, box_w, box_h)?,
        r => r.map_err(e)?,
    };
    let (w, h) = (base.width, base.height);
    let orientation = wic::orientation_of(f, &wic::Source::Memory(&bytes));
    let gain = gain_pixels(f, &map.pixels, w, h, orientation).map_err(e)?;

    let to_709: Matrix = match &base.colour {
        Colour::Icc(icc) => hdr::icc_to_709(icc).unwrap_or(hdr::IDENTITY),
        _ => hdr::IDENTITY,
    };
    let lin = hdr::srgb_table();
    let boost = p.tables(weight);
    let px = &base.frames[0].pixels;
    let rgb: Vec<[f32; 3]> = px
        .chunks_exact(4)
        .zip(gain.chunks_exact(4))
        .map(|(b, g)| {
            // BGRA, opaque: premultiplied is straight.
            let c = [2, 1, 0].map(|k| lin[b[k] as usize]);
            let gm = [g[2], g[1], g[0]];
            let hdr_c: [f32; 3] = std::array::from_fn(|i| (c[i] + p.offset_sdr[i]) * boost[i][gm[i] as usize] - p.offset_hdr[i]);
            hdr::apply(&to_709, hdr_c)
        })
        .collect();
    let peak = hdr::peak(&rgb);
    crate::trace::mark(format!("gain map: weight {weight:.2} for headroom {headroom:.2}, peak {peak:.2}x SDR white"));
    base.histogram = Some(Box::new(crate::metadata::Histogram::of(px)));
    base.frames[0].pixels = hdr::to_half(&rgb, None);
    base.colour = Colour::Linear { absolute: false, peak };
    Ok(Some(base))
}

#[cfg(test)]
pub(super) fn second(jpeg: &[u8]) -> Option<&[u8]> {
    let (at, len) = *mpf_others(jpeg).first()?;
    jpeg.get(at..at + len)
}

/// Where the pictures of a JPEG end: the last one its index names, or its own.
fn pictures_end(b: &[u8]) -> Option<usize> {
    mpf_others(b).into_iter().map(|(at, len)| at + len).chain(super::jpeg::end(b)).max()
}

/// A motion photo's video in `photo`, at `offset`: what to keep, and where the video starts in that. Samsung's own
/// trailer finds it by names and offsets from its end, so that is kept whole.
fn clip(photo: &[u8], offset: usize, len: usize) -> Option<(&[u8], usize)> {
    let end = offset.checked_add(len)?;
    if photo.starts_with(&[0xFF, 0xD8]) && photo.get(..offset)?.ends_with(b"MotionPhoto_Data") {
        if let Some(start) = pictures_end(photo).filter(|&s| s < offset) {
            return Some((&photo[start..], offset - start));
        }
    }
    Some((photo.get(offset..end)?, 0))
}

/// An edited photo's file: `written` (its new picture as a plain JPEG) with `original`'s gain map after it, then its
/// motion video (at `motion`: offset and length) as it was. The map is put through the same edit: `edit` is given it
/// upright (BGRA, its size) and gives it back cropped and turned, `encode` makes a JPEG of that. Whatever kind of map it
/// was, it's written as Ultra HDR. None when the original has neither.
pub fn carry(
    f: &IWICImagingFactory,
    original: &[u8],
    written: &[u8],
    motion: Option<(usize, usize)>,
    edit: impl FnOnce(&[u8], u32, u32) -> (Vec<u8>, u32, u32),
    encode: impl FnOnce(&[u8], u32, u32) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    use super::jpeg;
    let iso = |b: &[u8]| segments(b).into_iter().filter(|(m, p)| *m == 0xE2 && p.starts_with(ISO)).map(|(m, p)| jpeg::segment(m, p)).collect::<Vec<_>>().concat();
    let mut original_iso = Vec::new();
    let map = find(original).and_then(|Map { pixels, params }| {
        let orientation = wic::orientation_of(f, &wic::Source::Memory(original));
        let (mw, mh) = match &pixels {
            Stored::Upright(w, h, _) => (*w, *h),
            Stored::Jpeg(b) => wic::size_of(f, &wic::Source::Memory(b)).map(|(w, h)| if (5..=8).contains(&orientation) { (h, w) } else { (w, h) })?,
        };
        let (mut px, w, h) = edit(&gain_pixels(f, &pixels, mw, mh, orientation).ok()?, mw, mh);
        if params.apple {
            let to: [u8; 256] = std::array::from_fn(|v| (params.apple_log(v as f32 / 255.0) / params.gain_max[0] * 255.0).round() as u8);
            for p in px.chunks_exact_mut(4) {
                p[..3].iter_mut().for_each(|v| *v = to[*v as usize]);
            }
        }
        let plain = encode(&px, w, h)?;
        // What says how to read it: ISO 21496-1's segment in both pictures when it had them, and Adobe's XMP.
        let segment = match &pixels {
            Stored::Jpeg(b) => {
                original_iso = iso(original);
                iso(b)
            }
            Stored::Upright(..) => Vec::new(),
        };
        Some([&plain[..2], &jpeg::segment(0xE1, &[XMP, params.xmp().as_bytes()].concat()), &segment, &plain[2..]].concat())
    });
    let clip = motion.and_then(|(at, len)| clip(original, at, len));
    if map.is_none() && clip.is_none() {
        return None;
    }

    // The picture's XMP lists what follows it and how long each is, beside what it already says.
    let item = |what: &str, mime: &str, len: usize, padding: usize| format!("<rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"{what}\" Item:Mime=\"{mime}\" Item:Length=\"{len}\" Item:Padding=\"{padding}\"/></rdf:li>");
    // What stands between the last picture and the video counts as that picture's padding.
    let padding = clip.map_or(0, |(_, at)| at);
    let mut says = String::new();
    let mut items = item("Primary", "image/jpeg", 0, if map.is_none() { padding } else { 0 });
    if let Some(map) = &map {
        says += " hdrgm:Version=\"1.0\"";
        items += &item("GainMap", "image/jpeg", map.len(), padding);
    }
    if let Some((bytes, at)) = clip {
        let moment = xmp(original).and_then(|x| crate::motionphoto::moment(&x)).unwrap_or(-1);
        says += &format!(" GCamera:MotionPhoto=\"1\" GCamera:MotionPhotoVersion=\"1\" GCamera:MotionPhotoPresentationTimestampUs=\"{moment}\"");
        let mime = if bytes.get(at + 8..at + 12) == Some(b"qt  ") { "video/quicktime" } else { "video/mp4" };
        items += &item("MotionPhoto", mime, bytes.len() - at, 0);
    }
    let entry = format!("<rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" xmlns:GCamera=\"http://ns.google.com/photos/1.0/camera/\" xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\"{says}><Container:Directory><rdf:Seq>{items}</rdf:Seq></Container:Directory></rdf:Description>");
    let packet = match xmp(written) {
        Some(x) => {
            let i = x.rfind("</rdf:RDF>")?;
            format!("{}{entry}{}", &x[..i], &x[i..])
        }
        None => format!("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">{entry}</rdf:RDF></x:xmpmeta>"),
    };
    if packet.len() > 65_000 {
        return None;
    }
    let packet = jpeg::segment(0xE1, &[XMP, packet.as_bytes()].concat());
    let (segs, scan) = jpeg::segments(written)?;
    let mut head = written[..2].to_vec();
    let is_xmp = |m: u8, r: &std::ops::Range<usize>| m == 0xE1 && written[r.start + 4..r.end].starts_with(XMP);
    let lead = segs.iter().take_while(|(m, _)| matches!(m, 0xE0 | 0xE1)).count();
    for (_, r) in segs[..lead].iter().filter(|(m, r)| !is_xmp(*m, r)) {
        head.extend_from_slice(&written[r.clone()]);
    }
    head.extend(packet);
    let rest = [&original_iso[..], &segs[lead..].iter().map(|(_, r)| &written[r.clone()]).collect::<Vec<_>>().concat(), &written[scan..jpeg::end(written)?]].concat();
    let clip = clip.map_or(&[][..], |(b, _)| b);
    Some(match map {
        Some(map) => {
            let first = head.len() + jpeg::MPF_LEN + rest.len();
            [&head[..], &jpeg::mpf_segment(head.len(), first, map.len()), &rest, &map, clip].concat()
        }
        None => [&head[..], &rest, clip].concat(),
    })
}

/// The gain map at the base's decoded size `w x h` and orientation, as BGRA (a grey map in all three).
fn gain_pixels(f: &IWICImagingFactory, map: &Stored, w: u32, h: u32, orientation: u16) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let (frame, orientation): (IWICBitmapSource, u16) = match map {
            Stored::Jpeg(jpeg) => {
                let stream = f.CreateStream()?;
                stream.InitializeFromMemory(jpeg)?;
                let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
                (dec.GetFrame(0)?.into(), orientation)
            }
            Stored::Upright(mw, mh, rgba) => (f.CreateBitmapFromMemory(*mw, *mh, &GUID_WICPixelFormat32bppRGBA, mw * 4, rgba)?.into(), 1),
        };
        let (transform, swaps) = wic::orientation_transform(orientation);
        let (sw, sh) = if swaps { (h, w) } else { (w, h) };
        let scaler = f.CreateBitmapScaler()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeHighQualityCubic)?;
        let mut src: IWICBitmapSource = f.CreateBitmapFromSource(&scaler, WICBitmapCacheOnLoad)?.into();
        if transform != WICBitmapTransformRotate0 {
            let rot = f.CreateBitmapFlipRotator()?;
            rot.Initialize(&src, transform)?;
            src = rot.into();
        }
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(&src, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_attribute_and_sequence_forms() {
        let attrs = r#"<rdf:Description hdrgm:Version="1.0" hdrgm:GainMapMin="-0.5" hdrgm:GainMapMax="2.5" hdrgm:Gamma="1" hdrgm:HDRCapacityMax="2.5"/>"#;
        let p = params(attrs).unwrap();
        assert_eq!(p.gain_min, [-0.5; 3]);
        assert_eq!(p.gain_max, [2.5; 3]);
        assert_eq!(p.offset_sdr, [1.0 / 64.0; 3]);
        assert_eq!((p.capacity_min, p.capacity_max), (0.0, 2.5));
        let seq = "<hdrgm:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></hdrgm:GainMapMax>";
        assert_eq!(params(seq).unwrap().gain_max, [1.0, 2.0, 3.0]);
        assert!(params(r#"hdrgm:GainMapMax="2" hdrgm:BaseRenditionIsHDR="True""#).is_none());
        assert!(params("no gain map here").is_none());
    }

    #[test]
    fn weight_follows_the_display() {
        let p = params(r#"hdrgm:GainMapMax="3" hdrgm:HDRCapacityMin="0" hdrgm:HDRCapacityMax="2""#).unwrap();
        assert_eq!(p.weight(1.0), 0.0);
        assert!((p.weight(2.0) - 0.5).abs() < 1e-6);
        assert_eq!(p.weight(4.0), 1.0);
        assert_eq!(p.weight(16.0), 1.0);
    }

    #[test]
    fn tables_span_min_to_max() {
        let p = params(r#"hdrgm:GainMapMin="0" hdrgm:GainMapMax="2""#).unwrap();
        let t = p.tables(1.0);
        assert!((t[0][0] - 1.0).abs() < 1e-6);
        assert!((t[0][255] - 4.0).abs() < 1e-4);
        assert!((p.tables(0.5)[0][255] - 2.0).abs() < 1e-4);
    }

    /// `LOOKER_DECODE=<gain-map JPEG> cargo test --release -- --ignored --nocapture gain_map_file`
    #[test]
    #[ignore]
    fn gain_map_file() {
        let bytes = std::fs::read(std::env::var("LOOKER_DECODE").unwrap()).unwrap();
        println!("primary XMP has hdrgm: {}", xmp(&bytes).is_some_and(|x| x.contains("hdrgm")));
        println!("found in the head `decode` reads: {}", xmp(&bytes[..bytes.len().min(HEAD)]).is_some_and(|x| x.contains("hdrgm")));
        println!("found from the head: {}", may_have(&bytes[..bytes.len().min(HEAD)]));
        println!("other pictures: {:?}", mpf_others(&bytes));
        println!("{:?}", find(&bytes).map(|m| m.params));
    }

    /// How long `LOOKER_PROBE`'s photos take on an HDR screen and on another, fitted to one.
    #[test]
    #[ignore]
    fn times_hdr_photos() {
        let f = wic::tests::factory();
        for p in std::env::var("LOOKER_PROBE").unwrap().split(';').map(Path::new) {
            let [hdr, sdr] = [Space::Scrgb { white_nits: 80.0, hdr: true }, Space::Srgb].map(|s| {
                super::super::TARGET.with(|t| *t.borrow_mut() = s);
                (0..4).map(|_| {
                    let t = std::time::Instant::now();
                    super::super::decode(&f, p, 2560, 1440, false).unwrap();
                    t.elapsed().as_millis()
                }).min().unwrap()
            });
            println!("{}: HDR {hdr} ms, else {sdr} ms", p.file_name().unwrap().to_string_lossy());
        }
    }

    /// ISO 21496-1's segment as libultrahdr writes it, both ways.
    fn iso_segment(common: bool, base: i32, other: i32) -> Vec<u8> {
        let mut p = [ISO, &[0, 0, 0, 0, if common { 8 } else { 0 }]].concat();
        if common {
            p.extend(100u32.to_be_bytes());
        }
        for v in [base, other, -50, 250, 200, 1, 2] {
            p.extend(v.to_be_bytes());
            if !common {
                p.extend(100u32.to_be_bytes());
            }
        }
        super::super::jpeg::segment(0xE2, &p)
    }

    #[test]
    fn reads_iso_metadata() {
        for common in [true, false] {
            let map = [&[0xFF, 0xD8][..], &iso_segment(common, 0, 250), &[0xFF, 0xDA]].concat();
            let p = iso_params(&map).unwrap();
            assert_eq!((p.gain_min, p.gain_max, p.gamma), ([-0.5; 3], [2.5; 3], [2.0; 3]));
            assert_eq!((p.offset_sdr[0], p.offset_hdr[2], p.capacity_min, p.capacity_max), (0.01, 0.02, 0.0, 2.5));
            // As Adobe's XMP it says the same.
            assert_eq!(params(&p.xmp()), Some(p.clone()));
            let per_channel = Params { gain_max: [1.0, 2.0, 3.5], ..p };
            assert_eq!(params(&per_channel.xmp()), Some(per_channel));
            // The HDR rendition as the base, or cut short: not read.
            assert!(iso_params(&[&[0xFF, 0xD8][..], &iso_segment(common, 250, 0), &[0xFF, 0xDA]].concat()).is_none());
        }
        let cut = super::super::jpeg::segment(0xE2, &[ISO, &[0, 0, 0, 0, 0, 1]].concat());
        assert!(iso_params(&[&[0xFF, 0xD8][..], &cut].concat()).is_none());
    }

    /// Apple's maker note, with the values of four real iPhone photos and the headroom their maps' XMP gives.
    #[test]
    fn reads_apples_headroom() {
        for (headroom, gain, want) in [(1.01, 3.104394, 2.570956f32), (1.01, 2.789456, 2.746779), (1.01, 2.49209, 2.923814), (0.784437, 0.0, 1.8f32.exp2())] {
            let mut n = b"Apple iOS\0\0\x01MM\0\x02".to_vec();
            for (t, at) in [(33u16, 44u32), (48, 52)] {
                n.extend(t.to_be_bytes());
                n.extend([0, 10, 0, 0, 0, 1]);
                n.extend(at.to_be_bytes());
            }
            n.resize(44, 0);
            for v in [headroom, gain] {
                n.extend(((v * 1e6f64) as i32).to_be_bytes());
                n.extend(1_000_000i32.to_be_bytes());
            }
            assert!((apple_note(&n).unwrap().exp2() - want).abs() < 0.001, "{headroom} {gain}");
            assert!(apple_note(&n[..50]).is_none());
        }
        assert_eq!(apple_stops(b"", "HDRGainMapHeadroom>4.0</HDRGainMap:"), Some(2.0));
        let p = Params::of_apple(2.0).unwrap();
        let t = p.tables(1.0);
        assert!((t[0][0] - 1.0).abs() < 1e-5 && (t[0][255] - 4.0).abs() < 1e-3);
    }
}
