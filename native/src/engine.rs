//! The decode bookkeeping that needs no window or GPU: cache keys and size buckets, a byte-budgeted LRU,
//! and which neighbours to preload (ports of `ImageCache.cs`, `PreloadPlan` and `MainViewModel.BuildPreloadWindow`).

use std::collections::HashMap;
use std::hash::Hash;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The low-res placeholder tier's mark: a placeholder bucket is a box (`low_for`) with this bit set, so it can
/// never collide with a sharp one. First frame only.
const LOW_FLAG: i32 = 1 << 30;
/// Full resolution (zoomed past 70% of native).
pub const FULL: i32 = i32::MAX;
/// The placeholder box's longest edge, device pixels.
pub const LOW_DIM: u32 = 1280;

/// Whether a bucket is a placeholder's.
pub fn is_low(bucket: i32) -> bool {
    bucket != FULL && bucket & LOW_FLAG != 0
}

/// The placeholder bucket that goes with a sharp one: half its box each way (a quarter of the pixels), at most
/// `LOW_DIM` long. Was a fixed 1280 square, which could come out bigger than the sharp decode (a square photo in a
/// 1792 x 1024 viewport: 1280 x 1280 against 1024 x 1024).
pub fn low_for(sharp: i32) -> i32 {
    let (w, h) = box_for(sharp);
    let (w, h) = if (w, h) == (0, 0) { (LOW_DIM, LOW_DIM) } else { (w, h) };
    let k = (0.5f64).min(LOW_DIM as f64 / w.max(h).max(1) as f64);
    bucket_box((w as f64 * k).round() as u32, (h as f64 * k).round() as u32) | LOW_FLAG
}

/// A sharp bucket is a decode box with each edge quantized up to 256 px steps (so small window resizes reuse
/// the same decode), packed as `(w / 256) << 12 | h / 256`. The box has the viewport's shape: a portrait photo
/// on a landscape screen decodes to the screen's height, not to a square of its width (2.8x the pixels).
const STEP: u32 = 256;
const SHIFT: u32 = 12;

fn steps(edge: u32) -> u32 {
    edge.div_ceil(STEP).clamp(1, (1 << SHIFT) - 1)
}

/// The bucket for a `w x h` fit box.
pub fn bucket_box(w: u32, h: u32) -> i32 {
    (steps(w) << SHIFT | steps(h)) as i32
}

/// A square bucket: a zoom asks for a long edge whatever the image's shape.
pub fn bucket_for(max_dim: u32) -> i32 {
    bucket_box(max_dim, max_dim)
}

/// The decode box for a bucket: `(0, 0)` means full resolution.
pub fn box_for(bucket: i32) -> (u32, u32) {
    if bucket == FULL {
        return (0, 0);
    }
    let b = (bucket & !LOW_FLAG) as u32;
    (((b >> SHIFT) & ((1 << SHIFT) - 1)) * STEP, (b & ((1 << SHIFT) - 1)) * STEP)
}

/// Whether the placeholder tier is worth decoding for this file: only where a small still decodes faster than the
/// sharp one (JPEG's DCT scaling, a RAW's embedded preview, HEIF's tiles, the first frame of a GIF, WebP, APNG or
/// AVIF sequence). PNG, TIFF, JPEG XL, AVIF, PSD, JPEG 2000 and the rest decode whole either way (a 1280
/// placeholder took as long as the 2560 x 1536 decode, 2026-12-15), so they get the sharp decode only, and the
/// preload ring decodes them sharp too.
pub fn low_tier_pays(path: &Path) -> bool {
    use crate::format::Format::*;
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("apng" | "avifs")) {
        return true;
    }
    !matches!(
        crate::format::from_extension(ext.as_deref()),
        Png | Bmp | Tiff | Avif | Psd | JpegXl | Tga | Dds | JpegXr | Jpeg2000 | Pcx | Pnm | Xcf | Qoi | Exr | Radiance | Ico | Cur
    )
}

/// A picture file this big is `large`.
const LARGE: u64 = 200 << 20;

/// Whether a picture's file is so big that its decode takes gigabytes: most of these decoders hold the whole file and
/// the picture unpacked, several times over (a 700 MB PSD took over 1 GB). They decode one at a time, and never ahead
/// of being shown. Videos, documents and archives aren't: only a little of theirs is read.
pub fn large(path: &Path, size: u64) -> bool {
    use crate::format::Format::*;
    size >= LARGE
        && (!low_tier_pays(path) || matches!(crate::format::from_extension(path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref()), Jpeg | Gif | Webp | Heif | Raw))
}

/// `large` for a file whose size isn't at hand.
pub fn large_file(path: &Path) -> bool {
    large(path, u64::MAX) && std::fs::metadata(path).is_ok_and(|m| large(path, m.len()))
}

/// Whether a decode for bucket `a` is at least as big as one for `b` whatever the image's shape: its box holds
/// `b`'s. Full resolution holds everything; anything holds the placeholder.
pub fn holds(a: i32, b: i32) -> bool {
    match (a, b) {
        (FULL, _) => true,
        _ if is_low(b) => true,
        (_, FULL) => false,
        _ if is_low(a) => false,
        _ => {
            let ((aw, ah), (bw, bh)) = (box_for(a), box_for(b));
            aw >= bw && ah >= bh
        }
    }
}

/// A file's last-write time: part of every cache key, so an edited file never shows its stale decode.
pub fn stamp(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.last_write_time()).unwrap_or(0)
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub path: PathBuf,
    pub stamp: u64,
    pub bucket: i32,
}

impl Key {
    pub fn new(path: &Path, stamp: u64, bucket: i32) -> Key {
        Key { path: path.to_path_buf(), stamp, bucket }
    }
}

/// Least-recently-used map with a byte budget. Small (tens of entries), so eviction just scans.
pub struct Lru<K, V> {
    map: HashMap<K, (V, usize, u64)>,
    bytes: usize,
    pub budget: usize,
    tick: u64,
}

impl<K: Eq + Hash + Clone, V> Lru<K, V> {
    pub fn new(budget: usize) -> Self {
        Lru { map: HashMap::new(), bytes: 0, budget, tick: 0 }
    }

    pub fn get(&mut self, k: &K) -> Option<&V> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| {
            e.2 = t;
            &e.0
        })
    }

    pub fn contains(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Inserts (replacing), then evicts least-recently-used entries until within budget, never the new one.
    pub fn insert(&mut self, k: K, v: V, bytes: usize) {
        self.tick += 1;
        if let Some((_, old, _)) = self.map.insert(k.clone(), (v, bytes, self.tick)) {
            self.bytes -= old;
        }
        self.bytes += bytes;
        while self.bytes > self.budget && self.map.len() > 1 {
            let Some(oldest) = self.map.iter().filter(|(key, _)| **key != k).min_by_key(|(_, e)| e.2).map(|(key, _)| key.clone()) else {
                break;
            };
            self.remove(&oldest);
        }
    }

    pub fn remove(&mut self, k: &K) -> Option<V> {
        self.map.remove(k).map(|(v, b, _)| {
            self.bytes -= b;
            v
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.map.values().map(|e| &e.0)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tier {
    /// Decoded at the viewport's bucket: shows sharp the moment you arrive.
    Sharp,
    /// The cheap placeholder, a wider ring running ahead of a held key.
    Low,
}

const SHARP_FORWARD: [isize; 3] = [1, 2, -1];
const SHARP_BACKWARD: [isize; 3] = [-1, -2, 1];
const LOW_FORWARD: [isize; 8] = [1, 2, 3, 4, 5, -1, -2, -3];
const LOW_BACKWARD: [isize; 8] = [-1, -2, -3, -4, -5, 1, 2, 3];

/// Neighbours of `current` among `n` images to preload, in priority order: the next image sharp, its
/// placeholder, the other sharp neighbours, then the wide placeholder ring, biased in the direction of travel.
/// Wraps around the folder ends (as navigation does); never lists the current image or a duplicate per tier.
pub fn preload_window(n: usize, current: usize, forward: bool) -> Vec<(usize, Tier)> {
    if n <= 1 || current >= n {
        return Vec::new();
    }
    let (sharp, low) = if forward { (&SHARP_FORWARD, &LOW_FORWARD[..]) } else { (&SHARP_BACKWARD, &LOW_BACKWARD[..]) };
    let wrap = |d: isize| (((current as isize + d) % n as isize + n as isize) % n as isize) as usize;
    let mut out: Vec<(usize, Tier)> = Vec::new();
    let mut add = |d: isize, tier: Tier| {
        let i = wrap(d);
        if i != current && !out.contains(&(i, tier)) {
            out.push((i, tier));
        }
    };
    add(sharp[0], Tier::Sharp);
    add(low[0], Tier::Low);
    for &d in &sharp[1..] {
        add(d, Tier::Sharp);
    }
    for &d in &low[1..] {
        add(d, Tier::Low);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_quantize_up_to_256() {
        assert_eq!(box_for(bucket_for(1)), (256, 256));
        assert_eq!(box_for(bucket_for(256)), (256, 256));
        assert_eq!(box_for(bucket_for(257)), (512, 512));
        assert_eq!(box_for(bucket_for(1200)), (1280, 1280));
        assert_eq!(box_for(bucket_box(2560, 1355)), (2560, 1536));
        assert_eq!(box_for(bucket_box(7680, 4320)), (7680, 4352));
        assert_eq!(box_for(FULL), (0, 0));
        assert!(bucket_box(65536, 65536) > 0 && bucket_box(65536, 65536) != FULL && !is_low(bucket_box(65536, 65536)));
    }

    #[test]
    fn placeholder_is_half_the_sharp_box() {
        let low = low_for(bucket_box(2560, 1355));
        assert!(is_low(low) && !is_low(FULL) && !is_low(bucket_box(2560, 1536)));
        assert_eq!(box_for(low), (1280, 768));
        assert_eq!(box_for(low_for(bucket_box(1792, 1024))), (1024, 512));
        assert_eq!(box_for(low_for(bucket_box(3840, 2160))), (1280, 768)); // at most LOW_DIM long
        assert_eq!(box_for(low_for(FULL)), (768, 768));
        assert_ne!(low_for(bucket_box(2560, 1536)), bucket_box(1280, 768));
    }

    #[test]
    fn holds_compares_both_edges() {
        let wide = bucket_box(2560, 1536);
        let low = low_for(wide);
        assert!(holds(wide, bucket_box(2304, 1536)));
        assert!(!holds(wide, bucket_for(2048))); // taller than it
        assert!(!holds(bucket_for(2048), wide)); // narrower
        assert!(holds(FULL, wide) && !holds(wide, FULL));
        assert!(holds(wide, low) && holds(bucket_for(256), low) && !holds(low, wide));
        assert!(holds(low, low) && holds(FULL, FULL) && holds(FULL, low));
    }

    #[test]
    fn lru_evicts_oldest_but_never_the_newest() {
        let mut c: Lru<&str, u8> = Lru::new(100);
        c.insert("a", 1, 40);
        c.insert("b", 2, 40);
        c.get(&"a"); // a is now more recent than b
        c.insert("c", 3, 40);
        assert!(c.contains(&"a") && c.contains(&"c") && !c.contains(&"b"));
        assert_eq!(c.bytes(), 80);
        c.insert("huge", 4, 500); // over budget alone: kept, everything else goes
        assert!(c.contains(&"huge") && !c.contains(&"a"));
        assert_eq!(c.bytes(), 500);
    }

    #[test]
    fn lru_replace_updates_size() {
        let mut c: Lru<&str, u8> = Lru::new(100);
        c.insert("a", 1, 40);
        c.insert("a", 2, 10);
        assert_eq!(c.bytes(), 10);
        assert_eq!(c.get(&"a"), Some(&2));
    }

    #[test]
    fn preload_order_matches_the_csharp_window() {
        let w = preload_window(100, 50, true);
        assert_eq!(w[0], (51, Tier::Sharp));
        assert_eq!(w[1], (51, Tier::Low));
        assert_eq!(w[2], (52, Tier::Sharp));
        assert_eq!(w[3], (49, Tier::Sharp));
        let lows: Vec<usize> = w.iter().filter(|e| e.1 == Tier::Low).map(|e| e.0).collect();
        assert_eq!(lows, [51, 52, 53, 54, 55, 49, 48, 47]);
        let back = preload_window(100, 50, false);
        assert_eq!(back[0], (49, Tier::Sharp));
    }

    #[test]
    fn preload_wraps_and_skips_current_and_duplicates() {
        let w = preload_window(3, 0, true);
        assert!(w.iter().all(|e| e.0 != 0));
        assert!(w.contains(&(2, Tier::Sharp))); // -1 wraps to the end
        let sharps = w.iter().filter(|e| e.1 == Tier::Sharp).count();
        assert_eq!(sharps, 2); // only two other images exist
        assert!(preload_window(1, 0, true).is_empty());
    }
}
