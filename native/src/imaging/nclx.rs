//! The colour space a HEIC or AVIF names by number (a `colr` box of type `nclx`) when it carries no ICC profile. Windows'
//! codec converts such a picture to sRGB itself (and calls it that); libheif and libavif leave it, so a photo in Display P3
//! or Rec. 2020 was taken for sRGB. Found here in the file, as an ICC profile the rest of the imaging code understands.

use std::io::{Read, Seek, SeekFrom};

/// Primaries and transfer curve, as ITU-T H.273 numbers them.
type Numbers = (u16, u16);

/// The profile of the picture in `r`, when it names a space wider than sRGB by number and has no ICC profile.
pub fn of(r: impl Read + Seek) -> Option<Vec<u8>> {
    let (primaries, transfer) = numbers(&meta(r)?)?;
    profile(primaries, transfer)
}

/// The boxes in `b`: type and content.
fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let h = b.get(at..at + 8)?;
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        let (head, n) = match n {
            0 => (8, b.len() - at),
            1 => (16, u64::from_be_bytes(b.get(at + 8..at + 16)?.try_into().unwrap()).try_into().ok()?),
            n => (8, n),
        };
        let body = b.get(at + head..at.checked_add(n)?)?;
        at += n;
        Some((&h[4..], body))
    })
}

/// The content of the file's `meta` box, past its version.
fn meta(mut r: impl Read + Seek) -> Option<Vec<u8>> {
    let mut at = 0u64;
    for _ in 0..16 {
        r.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 16];
        r.read_exact(&mut h[..8]).ok()?;
        let mut head = 8;
        let mut n = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        if n == 1 {
            r.read_exact(&mut h[8..]).ok()?;
            n = u64::from_be_bytes(h[8..].try_into().unwrap());
            head = 16;
        }
        if &h[4..8] == b"meta" {
            let len = if n == 0 { u64::MAX } else { n.checked_sub(head)? };
            let mut b = Vec::new();
            r.take(len.min(4 << 20)).read_to_end(&mut b).ok()?;
            return b.get(4..).map(<[u8]>::to_vec);
        }
        if n < head {
            return None;
        }
        at = at.checked_add(n)?;
    }
    None
}

/// The numbers of the primary picture's `nclx` box; None when it has a profile as well (which goes first).
fn numbers(meta: &[u8]) -> Option<Numbers> {
    let of = |b, kind: &[u8; 4]| boxes(b).find(|(k, _)| k == kind).map(|(_, b)| b);
    let pitm = of(meta, b"pitm")?;
    let primary = if *pitm.first()? == 0 { u16::from_be_bytes(pitm.get(4..6)?.try_into().unwrap()) as u32 } else { u32::from_be_bytes(pitm.get(4..8)?.try_into().unwrap()) };
    let iprp = of(meta, b"iprp")?;
    let props: Vec<_> = boxes(of(iprp, b"ipco")?).collect();
    let mut found = None;
    for (_, b) in boxes(iprp).filter(|(k, _)| *k == b"ipma") {
        let (wide_id, wide_index) = (*b.first()? > 0, b.get(3)? & 1 == 1);
        let count = u32::from_be_bytes(b.get(4..8)?.try_into().unwrap());
        let mut i = 8;
        for _ in 0..count {
            let id = if wide_id { u32::from_be_bytes(b.get(i..i + 4)?.try_into().unwrap()) } else { u16::from_be_bytes(b.get(i..i + 2)?.try_into().unwrap()) as u32 };
            i += if wide_id { 4 } else { 2 };
            let n = *b.get(i)? as usize;
            i += 1;
            let size = 1 + wide_index as usize;
            let list = b.get(i..i + n * size)?;
            i += n * size;
            if id != primary {
                continue;
            }
            for e in list.chunks_exact(size) {
                let index = if wide_index { u16::from_be_bytes([e[0], e[1]]) & 0x7FFF } else { (e[0] & 0x7F) as u16 } as usize;
                let Some((b"colr", c)) = index.checked_sub(1).and_then(|k| props.get(k)).map(|(k, c)| (<&[u8; 4]>::try_from(*k).unwrap(), *c)) else { continue };
                match c.get(..4)? {
                    b"prof" | b"rICC" => return None,
                    b"nclx" => found = Some((u16::from_be_bytes(c.get(4..6)?.try_into().unwrap()), u16::from_be_bytes(c.get(6..8)?.try_into().unwrap()))),
                    _ => {}
                }
            }
        }
    }
    found
}

/// A profile for those numbers: Display P3 or Rec. 2020 with sRGB's curve (which the SDR curves are all taken for, as
/// browsers do). None for sRGB's own primaries, and for linear, PQ and HLG, which a profile can't say.
pub fn profile(primaries: u16, transfer: u16) -> Option<Vec<u8>> {
    // Colorants adapted to D50: red, green, blue.
    let (name, colorants) = match primaries {
        12 => ("Display P3", [[0.515_102, 0.241_182, -0.001_049], [0.291_965, 0.692_236, 0.041_882], [0.157_153, 0.066_582, 0.784_378]]),
        9 => ("Rec. 2020", [[0.673_459, 0.279_033, -0.001_931], [0.165_661, 0.675_338, 0.029_979], [0.125_100, 0.045_629, 0.797_162]]),
        _ => return None,
    };
    if matches!(transfer, 8 | 16 | 18) {
        return None;
    }
    let xyz = |v: [f64; 3]| [b"XYZ \0\0\0\0".to_vec(), v.iter().flat_map(|v| ((v * 65536.0).round() as i32).to_be_bytes()).collect()].concat();
    let desc = [b"desc\0\0\0\0", &(name.len() as u32 + 1).to_be_bytes()[..], name.as_bytes(), &[0; 1 + 4 + 4 + 2 + 1 + 67]].concat();
    let curve: Vec<u8> = (0..1024).flat_map(|i| ((crate::colour::srgb_to_linear(i as f32 / 1023.0) * 65535.0).round() as u16).to_be_bytes()).collect();
    let curve = [b"curv\0\0\0\0\0\0\x04\0", &curve[..]].concat();
    let [r, g, b] = colorants;
    let tags = [(b"desc", desc), (b"cprt", b"text\0\0\0\0Public domain\0".to_vec()), (b"wtpt", xyz([0.9642, 1.0, 0.8249])), (b"rXYZ", xyz(r)), (b"gXYZ", xyz(g)), (b"bXYZ", xyz(b)), (b"rTRC", curve)];

    let mut table = (tags.len() as u32 + 2).to_be_bytes().to_vec();
    let start = 128 + 4 + 12 * (tags.len() + 2);
    let mut data = Vec::new();
    for (sig, t) in &tags {
        let entry = [((start + data.len()) as u32).to_be_bytes(), (t.len() as u32).to_be_bytes()].concat();
        // One curve for all three.
        let sigs: &[&[u8; 4]] = if *sig == b"rTRC" { &[b"rTRC", b"gTRC", b"bTRC"] } else { &[sig] };
        for s in sigs {
            table.extend_from_slice(*s);
            table.extend(&entry);
        }
        data.extend(t);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let mut out = vec![0u8; 128];
    out[..4].copy_from_slice(&((start + data.len()) as u32).to_be_bytes());
    out[8..12].copy_from_slice(&[2, 0x10, 0, 0]);
    out[12..24].copy_from_slice(b"mntrRGB XYZ ");
    out[24..36].copy_from_slice(&[7, 0xEA, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
    out[36..40].copy_from_slice(b"acsp");
    out[68..80].copy_from_slice(&xyz([0.9642, 1.0, 0.8249])[8..]);
    Some([out, table, data].concat())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `avif` with its colour numbers changed.
    pub(crate) fn renumbered(avif: &[u8], primaries: u16, transfer: u16) -> Vec<u8> {
        let mut out = avif.to_vec();
        let at = avif.windows(8).position(|w| w == b"colrnclx").expect("no nclx box") + 8;
        out[at..at + 2].copy_from_slice(&primaries.to_be_bytes());
        out[at + 2..at + 4].copy_from_slice(&transfer.to_be_bytes());
        out
    }

    #[test]
    fn profiles_say_their_space() {
        use super::super::hdr;
        for (n, want) in [(12, hdr::P3_TO_709), (9, hdr::BT2020_TO_709)] {
            let p = profile(n, 13).unwrap();
            let m = hdr::icc_to_709(&p).unwrap();
            assert!(m.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (a - b).abs() < 0.005), "{m:?}");
            assert!(!hdr::icc_is_srgb(&p));
        }
        assert!(profile(1, 13).is_none() && profile(12, 16).is_none() && profile(9, 18).is_none());
        assert_eq!(super::super::wic::icc_name(&profile(12, 13).unwrap()).as_deref(), Some("Display P3"));
    }

    /// An AVIF that names Display P3 or Rec. 2020 opens as one that carries the profile would, by either decoder.
    #[test]
    fn a_named_space_is_used() {
        use super::super::{Colour, decode, decode_own_space, fallback, wic};
        if super::super::heif::codecs_dir().is_none_or(|d| !d.join("avif.dll").exists()) {
            return;
        }
        let f = wic::tests::factory();
        let dir = wic::tests::folder("nclx");
        let (w, h) = (64, 64);
        let plain = super::super::avif::encode(&[200, 60, 40, 255].repeat(w as usize * h as usize), w, h, 95).unwrap();
        let at = |p: &[u8]| [p[2], p[1], p[0]];
        for primaries in [1u16, 9, 12] {
            let path = dir.join(format!("{primaries}.avif"));
            std::fs::write(&path, renumbered(&plain, primaries, 13)).unwrap();
            let icc = profile(primaries, 13);
            let stored = [40, 60, 200, 255].repeat(w as usize * h as usize);
            let want = icc.as_ref().map_or(stored.clone(), |icc| wic::to_srgb(&f, stored, w, h, icc));
            for d in [fallback::heif(&f, &path, 0, 0).unwrap(), decode(&f, &path, 0, 0, true).unwrap()] {
                let got = at(&d.frames[0].pixels[(32 * 64 + 32) * 4..]);
                assert!(got.iter().zip(at(&want)).all(|(a, b)| a.abs_diff(b) <= 4), "primaries {primaries}: {got:?}, not {:?}", at(&want));
            }
            assert_eq!(matches!(decode_own_space(&f, &path).unwrap().colour, Colour::Icc(_)), primaries != 1);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn broken_files_name_nothing() {
        let file = |b: &[u8]| of(std::io::Cursor::new(b.to_vec()));
        for b in [&b""[..], b"\0\0\0\x08meta", b"\0\0\0\x01meta\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF", b"\0\0\0\0ftyp", b"\xFF\xFF\xFF\xFFmeta\0\0\0\0\0\0\0\x04pitm"] {
            assert!(file(b).is_none());
        }
    }
}
