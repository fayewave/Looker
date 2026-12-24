//! EXIF in the files `kamadak-exif` doesn't open: camera RAW with a signature or a wrapper of its maker's own (Panasonic,
//! Leica, Olympus, Fujifilm, Minolta, Canon) and JPEG XL. Nearly all hold an ordinary EXIF block somewhere.

use exif::Exif as Block;

fn be32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn tiff(b: &[u8]) -> Option<Block> {
    let mut b = b.to_vec();
    // Panasonic, Leica and Olympus have a TIFF whose magic number is their own.
    let magic: [u8; 2] = if b.starts_with(b"MM") { [0, 0x2A] } else { [0x2A, 0] };
    b.get_mut(2..4)?.copy_from_slice(&magic);
    exif::Reader::new().read_raw(b).ok()
}

/// The EXIF of the first JPEG in the file that has one.
fn in_jpeg(b: &[u8]) -> Option<Block> {
    let at = b.windows(10).position(|w| w.starts_with(&[0xFF, 0xE1]) && w.ends_with(b"Exif\0\0"))?;
    let len = u16::from_be_bytes([b[at + 2], b[at + 3]]) as usize;
    tiff(b.get(at + 10..(at + 2 + len).min(b.len()))?)
}

/// What the ISO-BMFF box `kind` holds, wherever it is (`from` on).
fn boxed<'a>(b: &'a [u8], kind: &[u8; 4], from: usize) -> Option<&'a [u8]> {
    let at = from + b.get(from..)?.windows(4).position(|w| w == kind)?;
    b.get(at + 4..(at.checked_sub(4)? + be32(b, at - 4)?).min(b.len()))
}

/// The file's EXIF from its start `b`: the main block and, where they're apart, the exposure's and the place's.
pub fn read(b: &[u8]) -> (Option<Block>, Option<Block>, Option<Block>) {
    let one = |e| (e, None, None);
    if b.starts_with(b"IIU\0") {
        // The preview's block has everything; the RAW's own directory not always.
        return one(in_jpeg(b).or_else(|| tiff(b)));
    }
    if b.starts_with(b"IIRO") || b.starts_with(b"IIRS") || b.starts_with(b"MMOR") {
        return one(tiff(b));
    }
    if b.starts_with(b"FUJIFILMCCD-RAW") {
        return one(in_jpeg(b));
    }
    if b.starts_with(b"\0MRM") {
        let end = be32(b, 4).unwrap_or(0).saturating_add(8).min(b.len());
        let mut at = 8;
        while at + 8 <= end {
            let len = be32(b, at + 4).unwrap_or(0);
            if b[at..].starts_with(b"\0TTW") {
                return one(b.get(at + 8..(at + 8 + len).min(b.len())).and_then(tiff));
            }
            at += 8 + len;
        }
        return one(None);
    }
    if b.get(4..12) == Some(b"ftypcrx ") {
        let part = |k| boxed(b, k, 0).and_then(tiff);
        return (part(b"CMT1"), part(b"CMT2"), part(b"CMT4"));
    }
    if b.get(4..8) == Some(b"JXL ") {
        // Its boxes one by one (the name can turn up in the picture's data); the block after a 4-byte offset.
        let mut at = 0;
        while let Some(size) = be32(b, at) {
            let (head, size) = if size == 1 { (16, be32(b, at + 12).unwrap_or(0)) } else { (8, size) };
            let end = if size == 0 { b.len() } else { at.saturating_add(size).min(b.len()) };
            let body = b.get(at + head..end).unwrap_or(&[]);
            let block = |b: &[u8]| tiff(b.get(be32(b, 0)?.saturating_add(4)..)?);
            match b.get(at + 4..at + 8) {
                Some(b"Exif") => return one(block(body)),
                // The same squeezed with Brotli, as cjxl writes it unless told not to.
                Some(b"brob") if body.starts_with(b"Exif") => {
                    let mut out = Vec::new();
                    let _ = std::io::Read::read_to_end(&mut std::io::Read::take(brotli_decompressor::Decompressor::new(&body[4..], 4096), 16 << 20), &mut out);
                    return one(block(&out));
                }
                _ => {}
            }
            if size < 8 {
                break;
            }
            at += size;
        }
    }
    one(None)
}

/// Canon's CRW (CIFF, before they used EXIF): directories at the end of each heap, the whole file being the first.
pub fn crw(b: &[u8], e: &mut super::Exif) {
    let Some(start) = b.get(2..6).map(|v| u32::from_le_bytes(v.try_into().unwrap()) as usize) else { return };
    heap(b, start, b.len(), 0, e);
}

fn heap(b: &[u8], start: usize, end: usize, depth: u32, e: &mut super::Exif) -> Option<()> {
    let u16_ = |at: usize| b.get(at..at + 2).map(|v| u16::from_le_bytes([v[0], v[1]]));
    let u32_ = |at: usize| b.get(at..at + 4).map(|v| u32::from_le_bytes(v.try_into().unwrap()));
    let dir = start.checked_add(u32_(end.checked_sub(4)?)? as usize)?;
    for i in 0..u16_(dir)? as usize {
        let at = dir + 2 + i * 10;
        let tag = u16_(at)?;
        // Small values lie in the entry itself.
        let (from, len) = if tag & 0xC000 == 0x4000 { (at + 2, 8) } else { (start.checked_add(u32_(at + 6)? as usize)?, u32_(at + 2)? as usize) };
        let Some(v) = b.get(from..from.saturating_add(len)) else { continue };
        let short = |i: usize| v.get(i * 2..i * 2 + 2).map(|s| i16::from_le_bytes([s[0], s[1]]));
        match tag & 0x3FFF {
            0x080A => {
                let mut s = v.split(|c| *c == 0).map(|s| String::from_utf8_lossy(s).trim().to_string()).filter(|s| !s.is_empty());
                (e.make, e.model) = (s.next(), s.next());
            }
            // Seconds since 1970, of the camera's own clock.
            0x180E if len >= 4 => e.taken = super::unix_time(u32_(from)?),
            0x1029 => e.focal = short(1).filter(|f| *f > 0).map(|f| format!("{} mm", super::trim(f as f64 / 32.0, 1))),
            0x102A => {
                let step = |i: usize| short(i).map(|v| v as f64 / 32.0);
                e.iso = step(1).zip(step(2)).filter(|(_, base)| *base > 0.0).map(|(auto, base)| ((auto.exp2() * base.exp2() * 100.0 / 32.0).round() as u32).to_string());
                e.aperture = short(21).filter(|v| *v > 0).map(|v| format!("f/{}", super::trim((stops(v) / 2.0).exp2(), 1)));
                // (Whole numbers past 1/10, as exact powers of two aren't what the camera showed.)
                e.exposure = short(22).filter(|v| *v != 0).map(|v| stops(v).exp2()).map(|x| super::exposure_time(1.0 / if x > 10.0 { x.round() } else { x }));
            }
            t if matches!(t & 0x3800, 0x2800 | 0x3000) && depth < 4 => {
                heap(b, from, from + len, depth + 1, e);
            }
            _ => {}
        }
    }
    Some(())
}

/// Canon's stops: 32 to one, thirds written as 12 and 20.
fn stops(v: i16) -> f64 {
    let a = (v as i32).abs();
    let f = match a & 31 {
        12 => 32.0 / 3.0,
        20 => 64.0 / 3.0,
        f => f as f64,
    };
    ((a & !31) as f64 + f) / 32.0 * (v as f64).signum()
}
