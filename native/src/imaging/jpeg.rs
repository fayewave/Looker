//! A JPEG file's parts: its marker segments, where its picture ends, and what follows that end. Phones append things
//! there: a motion photo's video, an Ultra HDR photo's gain map (found through the MPF index). Windows' encoder writes
//! only the picture, so whatever Looker writes a JPEG with puts these back (`with_metadata`, `gainmap::carry`).

use std::ops::Range;

/// The segments before the first scan (marker, and where the whole segment is, its marker included), and where that
/// scan's own marker is. None when it isn't a JPEG with a scan.
pub fn segments(b: &[u8]) -> Option<(Vec<(u8, Range<usize>)>, usize)> {
    if b.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 2;
    loop {
        // Stray bytes between the segments (some cameras' and editors') are passed over, as every reader does.
        i += b.get(i..)?.iter().position(|&c| c == 0xFF)?;
        let m = *b.get(i + 1)?;
        match m {
            0xFF => i += 1, // fill byte
            0 | 0x01 | 0xD0..=0xD7 => i += 2,
            0xDA => return Some((out, i)),
            0xD8 | 0xD9 => return None,
            _ => {
                let end = i + 2 + u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]) as usize;
                b.get(i..end)?;
                out.push((m, i..end));
                i = end;
            }
        }
    }
}

/// Where the picture ends: just past its end marker. (The EXIF thumbnail's own lies inside a segment, skipped whole.)
pub fn end(b: &[u8]) -> Option<usize> {
    let mut i = segments(b)?.1;
    loop {
        // At a marker (or stray bytes before one).
        i += b.get(i..)?.iter().position(|&c| c == 0xFF)?;
        let m = *b.get(i + 1)?;
        match m {
            0xFF => {
                i += 1;
                continue;
            }
            0xD9 => return Some(i + 2),
            0 | 0x01 | 0xD0..=0xD7 => i += 2,
            _ => i += 2 + u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]) as usize,
        }
        if m == 0xDA {
            // The scan's data: up to the next marker that is neither a stuffed zero nor a restart.
            loop {
                i += b.get(i..)?.iter().position(|&c| c == 0xFF)?;
                match *b.get(i + 1)? {
                    0 | 0xD0..=0xD7 => i += 2,
                    _ => break,
                }
            }
        }
    }
}

/// Whether something follows the picture (more than padding).
pub fn has_tail(b: &[u8]) -> bool {
    end(b).is_some_and(|e| b[e..].iter().any(|&c| c != 0 && c != 0xFF))
}

/// The metadata segments Windows writes: EXIF, XMP and Photoshop's (IPTC).
fn metadata_kind(b: &[u8], m: u8, r: &Range<usize>) -> Option<u8> {
    let p = &b[r.start + 4..r.end];
    match m {
        0xE1 if p.starts_with(b"Exif\0") => Some(1),
        0xE1 if p.starts_with(super::gainmap::XMP) => Some(2),
        0xED if p.starts_with(b"Photoshop 3.0\0") => Some(3),
        _ => None,
    }
}

/// `original` with the metadata of `written` (the same picture as Windows wrote it with new properties): every other
/// byte of it stays, the picture's and what follows it included, and the MPF index points at where things are now.
pub fn with_metadata(original: &[u8], written: &[u8]) -> Option<Vec<u8>> {
    let (old, scan) = segments(original)?;
    let (new, _) = segments(written)?;
    let new: Vec<_> = new.into_iter().filter_map(|(m, r)| metadata_kind(written, m, &r).map(|k| (k, r))).collect();
    let lead = old.iter().take_while(|(m, _)| *m == 0xE0).count();
    let mut out = original[..2].to_vec();
    for (_, r) in &old[..lead] {
        out.extend_from_slice(&original[r.clone()]);
    }
    for (_, r) in &new {
        out.extend_from_slice(&written[r.clone()]);
    }
    for (m, r) in &old[lead..] {
        if metadata_kind(original, *m, r).is_none_or(|k| new.iter().all(|(n, _)| *n != k)) {
            out.extend_from_slice(&original[r.clone()]);
        }
    }
    out.extend_from_slice(&original[scan..]);
    if let (Some(was), Some(at)) = (end(original), mpf(original)) {
        let now = out.len() - (original.len() - was);
        move_mpf(&mut out, at, was, now);
    }
    Some(out)
}

/// Where the MPF index's own TIFF header is: the offsets in it count from there.
fn mpf(b: &[u8]) -> Option<usize> {
    let (segs, _) = segments(b)?;
    segs.iter().find(|(m, r)| *m == 0xE2 && b[r.start + 4..r.end].starts_with(b"MPF\0")).map(|(_, r)| r.start + 8)
}

/// Sets the index's entries right after the first picture's end moved from `was` to `now` (the header was at `base`).
fn move_mpf(b: &mut [u8], base: usize, was: usize, now: usize) -> Option<()> {
    let at = mpf(b)?;
    let t = b.get_mut(at..)?;
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let get = |t: &[u8], i: usize| t.get(i..i + 4).map(|v| if le { u32::from_le_bytes(v.try_into().unwrap()) } else { u32::from_be_bytes(v.try_into().unwrap()) } as usize);
    let put = |t: &mut [u8], i: usize, v: usize| t[i..i + 4].copy_from_slice(&if le { (v as u32).to_le_bytes() } else { (v as u32).to_be_bytes() });
    let ifd = get(t, 4)?;
    let n = t.get(ifd..ifd + 2).map(|v| if le { u16::from_le_bytes([v[0], v[1]]) } else { u16::from_be_bytes([v[0], v[1]]) })?;
    for k in 0..n.min(32) as usize {
        let e = ifd + 2 + k * 12;
        let tag = t.get(e..e + 2)?;
        if tag != if le { [0x02, 0xB0] } else { [0xB0, 0x02] } {
            continue;
        }
        let (size, entries) = (get(t, e + 4)?, get(t, e + 8)?);
        t.get(entries..entries.checked_add(size)?)?;
        for i in 0..size / 16 {
            let e = entries + i * 16;
            let off = get(t, e + 8)?;
            if off == 0 {
                put(t, e + 4, now);
            } else if base + off >= was && base + off - was + now >= at {
                put(t, e + 8, base + off - was + now - at);
            }
        }
    }
    Some(())
}

/// An MPF segment for a file whose picture is `first` bytes long, this segment included, with one more picture of
/// `second` bytes right after it; the segment goes in at `at`.
pub fn mpf_segment(at: usize, first: usize, second: usize) -> Vec<u8> {
    let mut t = b"MM\0*\0\0\0\x08\0\x03".to_vec();
    for (tag, kind, n, v) in [(0xB000u16, 7u16, 4u32, *b"0100"), (0xB001, 4, 1, 2u32.to_be_bytes()), (0xB002, 7, 32, 50u32.to_be_bytes())] {
        t.extend(tag.to_be_bytes());
        t.extend(kind.to_be_bytes());
        t.extend(n.to_be_bytes());
        t.extend(v);
    }
    t.extend([0; 4]);
    for v in [0x030000u32, first as u32, 0, 0, 0, second as u32, (first - (at + 8)) as u32, 0] {
        t.extend(v.to_be_bytes());
    }
    segment(0xE2, &[b"MPF\0", &t[..]].concat())
}

/// How long `mpf_segment` is.
pub const MPF_LEN: usize = 4 + 4 + 50 + 32;

pub fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend(((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `picture` (a JPEG) as a phone writes an Ultra HDR photo: hdrgm in its XMP, an MPF index, and `gain` after it.
    pub(crate) fn ultra_hdr(picture: &[u8], gain: &[u8]) -> Vec<u8> {
        let xmp = |s: &str| segment(0xE1, &[super::super::gainmap::XMP, format!("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" {s}/></rdf:RDF></x:xmpmeta>").as_bytes()].concat());
        let gain = [&gain[..2], &xmp("hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"0\" hdrgm:GainMapMax=\"2\" hdrgm:HDRCapacityMin=\"0\" hdrgm:HDRCapacityMax=\"1\""), &gain[2..]].concat();
        let head = [&picture[..2], &xmp("hdrgm:Version=\"1.0\"")].concat();
        let first = head.len() + MPF_LEN + picture.len() - 2;
        [&head[..], &mpf_segment(head.len(), first, gain.len()), &picture[2..], &gain].concat()
    }

    /// Bytes between the segments that belong to none: the parts are still found, and what follows the picture.
    #[test]
    fn stray_bytes_between_segments_are_passed_over() {
        let segs = [segment(0xE1, b"Exif\0\0one"), vec![0, 7, 0xFF, 0], segment(0xDB, b"two"), vec![0x41]].concat();
        let rest = [0xFF, 0xDA, 0, 2, 1, 2, 3, 0xFF, 0xD9];
        let photo = [&[0xFF, 0xD8][..], &segs, &rest].concat();
        assert_eq!(segments(&photo).map(|(s, _)| s.iter().map(|s| s.0).collect::<Vec<_>>()), Some(vec![0xE1, 0xDB]));
        assert_eq!(end(&photo), Some(photo.len()));
        assert!(!has_tail(&photo) && has_tail(&[&photo[..], b"video"].concat()));
    }

    #[test]
    fn the_end_is_found_past_a_thumbnail_and_restarts() {
        let mut b = vec![0xFF, 0xD8];
        b.extend(segment(0xE1, b"Exif\0\0\xFF\xD8\xFF\xD9"));
        b.extend(segment(0xDA, &[1, 2]));
        b.extend([5, 0xFF, 0, 6, 0xFF, 0xD0, 7]);
        b.extend(segment(0xC4, &[0; 5]));
        b.extend(segment(0xDA, &[1, 2]));
        b.extend([9, 0xFF, 0xD9]);
        assert_eq!(end(&b), Some(b.len()));
        assert!(!has_tail(&b));
        b.extend([0, 0]);
        assert!(!has_tail(&b));
        b.extend(b"ftyp");
        assert!(has_tail(&b));
        assert_eq!(end(&b[..12]), None);
        assert_eq!(MPF_LEN, mpf_segment(2, 500, 10).len());
    }
}
