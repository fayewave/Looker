//! GIMP's own format, every version up to GIMP 3: RGB, greyscale and indexed, 8 bits to double floats, all three ways its
//! tiles are packed. The visible layers are laid over each other bottom to top ("normal" mode) with their opacity, offsets
//! and masks, a group's included. Other blend modes draw as normal; that's close enough for a viewer.
//!
//! The layout is GIMP's devel-docs/xcf.txt. Nothing in the file is trusted: every read is checked, and a tile that can't be
//! read stays empty.

use std::collections::HashMap;
use std::io::Read;

use crate::colour::srgb_encode;

const TILE: usize = 64;
/// As many pixels as a PCX may have (raster.rs): four floats each while the layers are put together.
const MOST_PIXELS: u64 = 1 << 28;

/// How one colour value is stored.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Precision {
    bytes: usize,
    float: bool,
    /// Linear light; else it has sRGB's curve.
    linear: bool,
}

impl Precision {
    fn new(version: u32, n: u32) -> Option<Precision> {
        let p = |bytes, float, linear| Some(Precision { bytes, float, linear });
        if version == 4 {
            return match n {
                0 => p(1, false, false),
                1 => p(2, false, false),
                2 => p(4, false, true),
                3 => p(2, true, true),
                4 => p(4, true, true),
                _ => None,
            };
        }
        // Hundreds say the type, 0 linear, 50 sRGB's curve, 75 "perceptual" (the same curve). Floats moved in version 7.
        let linear = match n % 100 {
            0 => true,
            50 | 75 => false,
            _ => return None,
        };
        match (n / 100, version >= 7) {
            (1, _) => p(1, false, linear),
            (2, _) => p(2, false, linear),
            (3, _) => p(4, false, linear),
            (4, false) | (5, true) => p(2, true, linear),
            (5, false) | (6, true) => p(4, true, linear),
            (7, true) => p(8, true, linear),
            _ => None,
        }
    }

    /// The value `v` (big-endian) as 0..1.
    fn value(self, v: &[u8]) -> f32 {
        let f = match (v, self.float) {
            (&[a], _) => a as f32 / 255.0,
            (&[a, b], false) => u16::from_be_bytes([a, b]) as f32 / 65535.0,
            (&[a, b], true) => half(u16::from_be_bytes([a, b])),
            (&[a, b, c, d], false) => (u32::from_be_bytes([a, b, c, d]) as f64 / u32::MAX as f64) as f32,
            (&[a, b, c, d], true) => f32::from_be_bytes([a, b, c, d]),
            (v, _) => v.try_into().map_or(0.0, |v| f64::from_be_bytes(v) as f32),
        };
        if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) }
    }

    /// The same for a colour, with sRGB's curve.
    fn colour(self, v: &[u8]) -> f32 {
        let f = self.value(v);
        if self.linear { srgb_encode(f) } else { f }
    }
}

fn half(v: u16) -> f32 {
    let (exp, frac) = ((v >> 10 & 31) as i32, (v & 1023) as f32);
    let f = match exp {
        0 => frac * 2f32.powi(-24),
        31 => if frac == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    };
    if v >> 15 == 1 { -f } else { f }
}

/// A place in the file.
#[derive(Clone, Copy)]
struct At<'a> {
    b: &'a [u8],
    at: usize,
    /// Places in the file take 8 bytes (version 11 on), not 4.
    wide: bool,
}

impl<'a> At<'a> {
    fn to(self, at: usize) -> At<'a> {
        At { at, ..self }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(be)
    }

    fn place(&mut self) -> Option<usize> {
        let high = if self.wide { self.u32()? as u64 } else { 0 };
        usize::try_from(high << 32 | self.u32()? as u64).ok()
    }

    /// Hands each property's kind and contents to `f`, up to the end of the list.
    fn properties(&mut self, mut f: impl FnMut(u32, &'a [u8])) -> Option<()> {
        loop {
            let (kind, len) = (self.u32()?, self.u32()? as usize);
            match kind {
                0 => return Some(()),
                // Older GIMPs wrote a wrong length for the colour map: go by its count.
                1 => {
                    let n = self.u32()? as usize;
                    f(1, self.take(n.checked_mul(3)?)?);
                }
                _ => f(kind, self.take(len)?),
            }
        }
    }
}

fn be(b: &[u8]) -> u32 {
    b.iter().take(4).fold(0, |n, &v| n << 8 | v as u32)
}

struct Layer {
    w: usize,
    h: usize,
    /// 0 RGB, 2 greyscale, 4 indexed; 1 more with alpha.
    kind: u32,
    x: i64,
    y: i64,
    visible: bool,
    opacity: f32,
    group: bool,
    /// Where it is among the layers: its groups' places, then its own.
    path: Vec<u32>,
    pixels: usize,
    /// 0: none, or one that's switched off.
    mask: usize,
}

fn layer(mut r: At, tops: &mut u32) -> Option<Layer> {
    let (w, h, kind) = (r.u32()? as usize, r.u32()? as usize, r.u32()?);
    let name = r.u32()? as usize;
    r.take(name)?;
    let mut l = Layer { w, h, kind, x: 0, y: 0, visible: true, opacity: 1.0, group: false, path: Vec::new(), pixels: 0, mask: 0 };
    let mut masked = true;
    r.properties(|kind, v| match kind {
        6 if v.len() >= 4 => l.opacity = be(v).min(255) as f32 / 255.0,
        33 if v.len() >= 4 => l.opacity = Some(f32::from_bits(be(v))).filter(|o| !o.is_nan()).map_or(1.0, |o| o.clamp(0.0, 1.0)),
        8 => l.visible = be(v) != 0,
        11 => masked = be(v) != 0,
        15 if v.len() >= 8 => (l.x, l.y) = (be(v) as i32 as i64, be(&v[4..]) as i32 as i64),
        29 => l.group = true,
        30 => l.path = v.chunks_exact(4).map(be).collect(),
        _ => {}
    })?;
    // Only layers in a group say where they are.
    if l.path.is_empty() {
        l.path = vec![*tops];
        *tops += 1;
    }
    l.pixels = r.place()?;
    l.mask = r.place().filter(|_| masked).unwrap_or(0);
    Some(l)
}

/// One picture in the file, cut in tiles: a layer's pixels, or its mask's.
struct Tiles<'a> {
    r: At<'a>,
    w: usize,
    h: usize,
    /// Bytes per pixel, and per value.
    bpp: usize,
    each: usize,
    packed: u8,
    /// Values of several bytes are little-endian (before version 12).
    little: bool,
}

impl Tiles<'_> {
    /// How big the tile in this column and row is, and its bytes: pixel by pixel, values big-endian.
    fn tile(&self, tx: usize, ty: usize) -> Option<Vec<u8>> {
        let n = (self.w - tx * TILE).min(TILE) * (self.h - ty * TILE).min(TILE);
        let size = n * self.bpp;
        let index = (ty.checked_mul(self.w.div_ceil(TILE))?.checked_add(tx)?).checked_mul(if self.r.wide { 8 } else { 4 })?;
        let at = self.r.to(self.r.at.checked_add(index)?).place().filter(|&at| at != 0)?;
        let mut r = self.r.to(at);
        let mut out = match self.packed {
            0 => r.take(size)?.to_vec(),
            1 => {
                // A plane per byte of a pixel, each in runs.
                let mut out = vec![0u8; size];
                for plane in 0..self.bpp {
                    let mut i = 0;
                    while i < n {
                        let op = r.take(1)?[0] as usize;
                        let literal = op >= 128;
                        let mut run = if literal { 256 - op } else { op + 1 };
                        if run == 128 {
                            run = (be(r.take(2)?)) as usize;
                        }
                        if run == 0 || run > n - i {
                            return None;
                        }
                        let from = r.take(if literal { run } else { 1 })?;
                        for k in 0..run {
                            out[(i + k) * self.bpp + plane] = from[if literal { k } else { 0 }];
                        }
                        i += run;
                    }
                }
                out
            }
            2 => {
                let mut out = vec![0u8; size];
                flate2::read::ZlibDecoder::new(self.r.b.get(at..)?).read_exact(&mut out).ok()?;
                out
            }
            _ => return None,
        };
        if self.little && self.each > 1 {
            out.chunks_exact_mut(self.each).for_each(<[u8]>::reverse);
        }
        Some(out)
    }
}

/// Straight RGBA, 8 bits, and its size.
pub fn read(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let bad = || "not a GIMP image, or a damaged one".to_string();
    let version = match b.get(..14) {
        Some([b'g', b'i', b'm', b'p', b' ', b'x', b'c', b'f', b' ', v @ .., 0]) => match v {
            b"file" => 0,
            [b'v', n @ ..] => std::str::from_utf8(n).ok().and_then(|n| n.parse().ok()).ok_or_else(bad)?,
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    };
    picture(At { b, at: 14, wide: version >= 11 }, version).ok_or_else(bad)?
}

/// None: the file ends too soon.
fn picture(mut r: At, version: u32) -> Option<Result<(u32, u32, Vec<u8>), String>> {
    let (w, h, _) = (r.u32()?, r.u32()?, r.u32()?);
    if w == 0 || h == 0 || w as u64 * h as u64 > MOST_PIXELS {
        return Some(Err(format!("a GIMP image of {w} x {h} can't be shown")));
    }
    let precision = if version >= 4 { r.u32()? } else { 0 };
    let Some(precision) = (if version >= 4 { Precision::new(version, precision) } else { Precision::new(4, 0) }) else {
        return Some(Err("a kind of GIMP image Looker doesn't know".into()));
    };
    let (mut map, mut packed): (&[u8], u8) = (&[], 0);
    r.properties(|kind, v| match kind {
        1 => map = v,
        17 => packed = v.first().copied().unwrap_or(0),
        _ => {}
    })?;
    // The first version's colour maps were written wrong: GIMP shows greys for them too.
    let greys: Vec<u8> = (0..=255u8).flat_map(|v| [v; 3]).collect();
    if version == 0 || map.is_empty() {
        map = &greys;
    }

    let (mut layers, mut tops) = (Vec::new(), 0);
    loop {
        match r.place()? {
            0 => break,
            at => layers.push(layer(r.to(at), &mut tops)?),
        }
    }
    let groups: HashMap<&[u32], (bool, f32)> = layers.iter().filter(|l| l.group).map(|l| (&l.path[..], (l.visible, l.opacity))).collect();

    let (cw, ch) = (w as usize, h as usize);
    let mut canvas = vec![[0f32; 4]; cw * ch]; // premultiplied
    let (mut read, mut failed) = (0usize, 0usize);
    // The topmost is first. A group's own pixels are its layers put together: they're drawn instead.
    for l in layers.iter().rev().filter(|l| !l.group) {
        let (mut visible, mut opacity) = (l.visible, l.opacity);
        for n in 1..l.path.len() {
            let (v, o) = groups.get(&l.path[..n]).copied().unwrap_or((true, 1.0));
            visible &= v;
            opacity *= o;
        }
        if !visible || opacity == 0.0 || l.w == 0 || l.h == 0 {
            continue;
        }
        let (colours, alpha, indexed) = (if l.kind < 2 { 3 } else { 1 }, l.kind % 2 == 1, l.kind / 2 == 2);
        let p = if indexed { Precision { bytes: 1, float: false, linear: false } } else { precision };
        let tiles = |at: usize, values: usize| {
            let mut r = r.to(at);
            let (w, h, bpp, level) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize, r.place()?);
            let mut r = r.to(level);
            let same = (r.u32()? as usize, r.u32()? as usize) == (w, h) && (w, h) == (l.w, l.h) && bpp == values * p.bytes;
            same.then_some(Tiles { r, w, h, bpp, each: p.bytes, packed, little: version < 12 })
        };
        let Some(pixels) = tiles(l.pixels, colours + alpha as usize).filter(|_| l.kind < 6) else {
            failed += 1;
            continue;
        };
        // A mask is a channel: its size, its name, its properties, then its pixels.
        let mask = (l.mask != 0).then(|| {
            let mut r = r.to(l.mask);
            r.take(8)?;
            let name = r.u32()? as usize;
            r.take(name)?;
            r.properties(|_, _| {})?;
            tiles(r.place()?, 1)
        });
        let mask = match mask {
            Some(None) => {
                failed += 1;
                None
            }
            m => m.flatten(),
        };
        // The part of the layer that's on the canvas.
        let span = |offset: i64, size: usize, canvas: usize| {
            let (from, to) = ((-offset).clamp(0, size as i64) as usize, (canvas as i64 - offset).clamp(0, size as i64) as usize);
            (from, to, from / TILE..if from < to { to.div_ceil(TILE) } else { 0 })
        };
        let ((x0, x1, columns), (y0, y1, rows)) = (span(l.x, l.w, cw), span(l.y, l.h, ch));
        for ty in rows {
            for tx in columns.clone() {
                let Some(px) = pixels.tile(tx, ty) else {
                    failed += 1;
                    continue;
                };
                read += 1;
                let cover = mask.as_ref().and_then(|m| m.tile(tx, ty));
                let (left, top) = (tx * TILE, ty * TILE);
                let across = (l.w - left).min(TILE);
                for y in top.max(y0)..(top + TILE).min(y1) {
                    for x in left.max(x0)..(left + across).min(x1) {
                        let i = (y - top) * across + x - left;
                        let s = &px[i * pixels.bpp..][..pixels.bpp];
                        let value = |n: usize| &s[n * p.bytes..][..p.bytes];
                        let mut a = if alpha { p.value(value(colours)) * opacity } else { opacity };
                        if let Some(c) = &cover {
                            a *= p.value(&c[i * p.bytes..][..p.bytes]);
                        }
                        if a == 0.0 {
                            continue;
                        }
                        let rgb = if indexed {
                            let at = s[0] as usize * 3;
                            map.get(at..at + 3).map_or([0.0; 3], |c| [c[0], c[1], c[2]].map(|v| v as f32 / 255.0))
                        } else if colours == 3 {
                            [0, 1, 2].map(|n| p.colour(value(n)))
                        } else {
                            [p.colour(value(0)); 3]
                        };
                        let d = &mut canvas[(y as i64 + l.y) as usize * cw + (x as i64 + l.x) as usize];
                        for (d, c) in d.iter_mut().zip(rgb) {
                            *d = c * a + *d * (1.0 - a);
                        }
                        d[3] = a + d[3] * (1.0 - a);
                    }
                }
            }
        }
    }
    if read == 0 && failed > 0 {
        return None;
    }
    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let rgba = canvas.iter().flat_map(|&[r, g, b, a]| if a > 0.0 { [byte(r / a), byte(g / a), byte(b / a), byte(a)] } else { [0; 4] }).collect();
    Some(Ok((w, h, rgba)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layer to write: its kind, size, place, each pixel's bytes, and the rest of its properties.
    struct L<'a> {
        kind: u32,
        w: usize,
        h: usize,
        at: (i32, i32),
        px: &'a dyn Fn(usize, usize) -> Vec<u8>,
        props: Vec<(u32, Vec<u8>)>,
        mask: Option<&'a dyn Fn(usize, usize) -> Vec<u8>>,
    }

    fn plain<'a>(kind: u32, w: usize, h: usize, px: &'a dyn Fn(usize, usize) -> Vec<u8>) -> L<'a> {
        L { kind, w, h, at: (0, 0), px, props: Vec::new(), mask: None }
    }

    struct File {
        b: Vec<u8>,
        version: u32,
        packed: u8,
    }

    impl File {
        fn n(&mut self, v: u32) {
            self.b.extend(v.to_be_bytes());
        }

        /// Room for a place in the file, filled in by `here`.
        fn place(&mut self) -> usize {
            self.b.extend(if self.version >= 11 { vec![0; 8] } else { vec![0; 4] });
            self.b.len() - 4
        }

        fn here(&mut self, place: usize) {
            let at = self.b.len() as u32;
            self.b[place..place + 4].copy_from_slice(&at.to_be_bytes());
        }

        fn prop(&mut self, kind: u32, v: &[u8]) {
            self.n(kind);
            self.n(v.len() as u32);
            self.b.extend(v);
        }

        fn pixels(&mut self, w: usize, h: usize, px: &dyn Fn(usize, usize) -> Vec<u8>) {
            let bpp = px(0, 0).len();
            [w, h, bpp].into_iter().for_each(|v| self.n(v as u32));
            let level = self.place();
            self.place();
            self.here(level);
            [w, h].into_iter().for_each(|v| self.n(v as u32));
            let tiles: Vec<(usize, usize, usize)> = (0..h.div_ceil(64)).flat_map(|y| (0..w.div_ceil(64)).map(move |x| (x, y))).map(|(x, y)| (x, y, self.place())).collect();
            self.place();
            for (tx, ty, place) in tiles {
                self.here(place);
                let all: Vec<Vec<u8>> = (ty * 64..h.min(ty * 64 + 64)).flat_map(|y| (tx * 64..w.min(tx * 64 + 64)).map(move |x| px(x, y))).collect();
                match self.packed {
                    0 => self.b.extend(all.concat()),
                    1 => {
                        for plane in 0..bpp {
                            let v: Vec<u8> = all.iter().map(|p| p[plane]).collect();
                            if v.iter().all(|&x| x == v[0]) {
                                // One run, in the long form.
                                self.b.push(127);
                                self.b.extend((v.len() as u16).to_be_bytes());
                                self.b.push(v[0]);
                            } else {
                                for c in v.chunks(100) {
                                    self.b.push((256 - c.len()) as u8);
                                    self.b.extend(c);
                                }
                            }
                        }
                    }
                    _ => {
                        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                        std::io::Write::write_all(&mut z, &all.concat()).unwrap();
                        self.b.extend(z.finish().unwrap());
                    }
                }
            }
        }
    }

    fn file(version: u32, precision: u32, packed: u8, size: (u32, u32), map: &[u8], layers: &[L]) -> Vec<u8> {
        let name = if version == 0 { "file".into() } else { format!("v{version:03}") };
        let mut f = File { b: format!("gimp xcf {name}\0").into_bytes(), version, packed };
        f.n(size.0);
        f.n(size.1);
        f.n(layers[0].kind / 2);
        if version >= 4 {
            f.n(precision);
        }
        if !map.is_empty() {
            f.n(1);
            f.n(map.len() as u32 + 8); // (the wrong length of older GIMPs)
            f.n(map.len() as u32 / 3);
            f.b.extend(map);
        }
        f.prop(17, &[packed]);
        f.prop(0, &[]);
        let places: Vec<usize> = layers.iter().map(|_| f.place()).collect();
        f.place();
        f.place();
        for (l, place) in layers.iter().zip(places) {
            f.here(place);
            [l.w as u32, l.h as u32, l.kind, 2].into_iter().for_each(|v| f.n(v));
            f.b.extend(b"a\0");
            f.prop(15, &[l.at.0.to_be_bytes(), l.at.1.to_be_bytes()].concat());
            l.props.iter().for_each(|(k, v)| f.prop(*k, v));
            f.prop(0, &[]);
            let (pixels, mask) = (f.place(), f.place());
            f.here(pixels);
            f.pixels(l.w, l.h, l.px);
            if let Some(m) = l.mask {
                f.here(mask);
                [l.w as u32, l.h as u32, 0].into_iter().for_each(|v| f.n(v));
                f.prop(0, &[]);
                let pixels = f.place();
                f.here(pixels);
                f.pixels(l.w, l.h, m);
            }
        }
        f.b
    }

    fn at(r: &(u32, u32, Vec<u8>), x: usize, y: usize) -> [u8; 4] {
        r.2[(y * r.0 as usize + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn reads_indexed_and_grey() {
        let map = [10, 20, 30, 40, 50, 60, 70, 80, 90];
        for version in [1, 3, 11, 14] {
            for packed in 0..3 {
                // More than one tile each way; index 3 isn't in the map.
                let r = read(&file(version, 150, packed, (70, 66), &map, &[plain(4, 70, 66, &|x, y| vec![((x + y) % 4) as u8])])).unwrap();
                assert_eq!((r.0, r.1), (70, 66));
                assert_eq!([at(&r, 0, 0), at(&r, 69, 0), at(&r, 1, 65), at(&r, 3, 0)], [[10, 20, 30, 255], [40, 50, 60, 255], [70, 80, 90, 255], [0, 0, 0, 255]], "{version} {packed}");
                let r = read(&file(version, 150, packed, (2, 1), &map, &[plain(5, 2, 1, &|x, _| vec![1, x as u8 * 255])])).unwrap();
                assert_eq!([at(&r, 0, 0), at(&r, 1, 0)], [[0; 4], [40, 50, 60, 255]]);
                let r = read(&file(version, 150, packed, (70, 1), &[], &[plain(3, 70, 1, &|x, _| vec![x as u8, 128])])).unwrap();
                assert_eq!([at(&r, 9, 0), at(&r, 69, 0)], [[9, 9, 9, 128], [69, 69, 69, 128]]);
            }
        }
        // The first version's map isn't to be trusted.
        assert_eq!(at(&read(&file(0, 0, 1, (1, 1), &map, &[plain(4, 1, 1, &|_, _| vec![7])])).unwrap(), 0, 0), [7, 7, 7, 255]);
    }

    #[test]
    fn reads_every_precision() {
        // Half of linear light is 188; half on sRGB's curve is 128.
        let h = |v: f64| v.to_be_bytes().to_vec();
        for (version, n, half, want) in [
            (4, 1, vec![128, 0], 128),
            (4, 3, vec![0x38, 0], 188),
            (5, 400, vec![0x38, 0], 188),
            (6, 550, 0.5f32.to_be_bytes().to_vec(), 128),
            (7, 100, vec![128], 188),
            (12, 175, vec![128], 128),
            (12, 200, vec![128, 0], 188),
            (12, 375, vec![128, 0, 0, 0], 128),
            (12, 550, vec![0x38, 0], 128),
            (12, 600, 0.5f32.to_be_bytes().to_vec(), 188),
            (22, 750, h(0.5), 128),
        ] {
            let px = |_: usize, _: usize| {
                let mut v = half.clone();
                if version < 12 {
                    v.reverse();
                }
                v.repeat(3)
            };
            for packed in 0..3 {
                let r = read(&file(version, n, packed, (3, 3), &[], &[plain(0, 3, 3, &px)])).unwrap();
                assert_eq!(at(&r, 2, 2), [want, want, want, 255], "{version} {n} {packed}");
            }
        }
        assert!(read(&file(12, 999, 0, (1, 1), &[], &[plain(0, 1, 1, &|_, _| vec![0; 3])])).is_err());
        assert_eq!([half(0x3C00), half(0xC000), half(1)], [1.0, -2.0, 2f32.powi(-24)]);
        assert!(half(0x7E00).is_nan());
    }

    #[test]
    fn puts_layers_together() {
        let (red, blue, green) = (|_: usize, _: usize| vec![255, 0, 0], |_: usize, _: usize| vec![0, 0, 255], |_: usize, _: usize| vec![0, 255, 0]);
        let n = |v: u32| v.to_be_bytes().to_vec();
        let base = || plain(0, 100, 100, &blue);
        // Partly off the canvas, and half see-through.
        let r = read(&file(3, 0, 1, (100, 100), &[], &[L { at: (-70, 90), props: vec![(6, n(51))], ..plain(0, 80, 80, &red) }, base()])).unwrap();
        assert_eq!([at(&r, 9, 90), at(&r, 10, 90), at(&r, 9, 89)], [[51, 0, 204, 255], [0, 0, 255, 255], [0, 0, 255, 255]]);
        // Hidden; then a mask, on and off.
        let r = read(&file(3, 0, 1, (100, 100), &[], &[L { props: vec![(8, n(0))], ..plain(0, 80, 80, &red) }, base()])).unwrap();
        assert_eq!(at(&r, 5, 5), [0, 0, 255, 255]);
        for (on, want) in [(1, [0, 0, 255, 255]), (0, [255, 0, 0, 255])] {
            let r = read(&file(3, 0, 1, (100, 100), &[], &[L { props: vec![(11, n(on))], mask: Some(&|x, _| vec![(x >= 70) as u8 * 255]), ..plain(0, 80, 80, &red) }, base()])).unwrap();
            assert_eq!([at(&r, 5, 5), at(&r, 75, 5)], [want, [255, 0, 0, 255]]);
        }
        // A group's own pixels aren't drawn; its layers go by its opacity and whether it's shown.
        for (shown, want) in [(1, [51, 0, 204, 255]), (0, [0, 0, 255, 255])] {
            let group = L { props: vec![(29, vec![]), (6, n(51)), (8, n(shown))], ..plain(0, 100, 100, &green) };
            let child = L { props: vec![(30, [n(0), n(0)].concat())], ..plain(0, 100, 100, &red) };
            let r = read(&file(3, 0, 1, (100, 100), &[], &[group, child, base()])).unwrap();
            assert_eq!(at(&r, 5, 5), want);
        }
    }

    /// `LOOKER_FILES`: a list of .xcf files, each written to `LOOKER_SCRATCH` as a PNG to look at.
    #[test]
    #[ignore]
    fn writes_them_as_png() {
        let dir = std::path::PathBuf::from(std::env::var("LOOKER_SCRATCH").unwrap());
        for p in std::fs::read_to_string(std::env::var("LOOKER_FILES").unwrap()).unwrap().lines().map(std::path::Path::new) {
            let (b, t) = (std::fs::read(p).unwrap(), std::time::Instant::now());
            let r = read(&b);
            println!("{} {:?} {:?}", p.display(), t.elapsed(), r.as_ref().map(|r| (r.0, r.1)));
            if let Ok((w, h, px)) = r {
                image::save_buffer(dir.join(p.file_name().unwrap()).with_extension("png"), &px, w, h, image::ExtendedColorType::Rgba8).unwrap();
            }
        }
    }

    /// Cut short anywhere, or with any byte changed, it's an error or a picture, never a panic.
    #[test]
    fn survives_damage() {
        let b = file(11, 150, 1, (70, 3), &[1, 2, 3, 4, 5, 6], &[
            L { at: (3, -1), mask: Some(&|x, _| vec![x as u8]), ..plain(5, 66, 3, &|x, y| vec![(x * y) as u8, 200]) },
            plain(4, 70, 3, &|x, _| vec![x as u8 % 2]),
        ]);
        assert!(read(&b).is_ok());
        for n in 0..b.len() {
            let _ = read(&b[..n]);
            for v in [0, 1, 127, 128, 255] {
                let mut d = b.clone();
                // (A canvas of hundreds of megapixels is right to ask for, and slow.)
                if (14..22).contains(&n) && v > 1 {
                    continue;
                }
                d[n] = v;
                let _ = read(&d);
            }
        }
        // Sizes at their most.
        let mut d = b.clone();
        d[14..22].fill(255);
        assert!(read(&d).is_err());
    }
}
