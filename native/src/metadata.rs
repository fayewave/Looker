//! What the info card shows beyond the file basics: the curated EXIF groups of `MetadataService.Read`
//! (Camera, Exposure, Date, Location) and the luma/RGB histogram of the decoded pixels.
//!
//! EXIF comes from `kamadak-exif`, which reads the attribute block straight out of JPEG, TIFF (and the RAW
//! formats built on it), HEIF/AVIF, PNG and WebP without decoding pixels. Formatting is ours and pure, so
//! each row's wording is unit tested.

use std::path::Path;

use exif::{Context, In, Tag, Value};

mod rawexif;

/// An EXIF date/time as written (local wall-clock time, no zone).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExifTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// The fields the card shows, already turned into display text (dates excepted: the window formats those
/// in the user's locale).
#[derive(Default, Debug, PartialEq)]
pub struct Exif {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub exposure: Option<String>,
    pub aperture: Option<String>,
    pub iso: Option<String>,
    pub focal: Option<String>,
    pub bias: Option<String>,
    pub metering: Option<String>,
    pub flash: Option<String>,
    pub white_balance: Option<String>,
    pub taken: Option<ExifTime>,
    pub digitized: Option<ExifTime>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub altitude: Option<String>,
    /// A video's facts (codec, frame rate, duration...), already worded; empty for a photo.
    pub video: Vec<(&'static str, String)>,
    /// An audio file's facts and its tags, already worded; empty otherwise.
    pub audio: Vec<(&'static str, String)>,
    pub tags: Vec<(&'static str, String)>,
    /// A picture's pixel format, colour profile, resolution and frames (WIC), worded.
    pub image: Vec<(&'static str, String)>,
    /// Its title, caption, keywords, rating, author... (XMP, IPTC, EXIF text: describe.rs).
    pub words: Vec<(&'static str, String)>,
    /// Where it was taken by name (place, city, state, country).
    pub place: Vec<(&'static str, String)>,
    /// Its size as shown, from WIC (a selection's summary compares these).
    pub dims: Option<(u32, u32)>,
}

/// Reads the file's EXIF block; None when it has none or the container isn't one EXIF can live in. A video's
/// facts come from its container instead.
pub fn read(path: &Path) -> Option<Exif> {
    if crate::format::sniff_file(path) == crate::format::Format::Audio {
        let (f, t) = crate::imaging::audio::probe(path).ok()?;
        let (audio, tags) = crate::imaging::audio::facts(&f, &t);
        return Some(Exif { audio, tags, ..Default::default() });
    }
    if crate::format::sniff_file(path) == crate::format::Format::Video {
        let info = crate::imaging::video::probe(path).ok()?;
        return Some(Exif { video: crate::imaging::video::facts(&info), taken: local_time(info.created), ..Default::default() });
    }
    let format = crate::format::sniff_file(path);
    let bytes = head_and_tail(path);
    let exif = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(std::fs::File::open(path).ok()?)).ok();
    // (CR3 splits its block in three: the main one, the exposure's and the place's.)
    let (exif, exposure, gps) = match exif {
        Some(e) => (Some(e), None, None),
        None => rawexif::read(&bytes),
    };
    let words = crate::describe::read(&bytes, exif.as_ref());
    // Formats WIC itself reads (camera RAW's inbox decoder would describe only its embedded preview).
    use crate::format::Format as F;
    let (image, dims) = if matches!(format, F::Jpeg | F::Png | F::Bmp | F::Gif | F::Tiff | F::Webp | F::Ico | F::JpegXr | F::Heif | F::Avif) { crate::imaging::wic::facts(path) } else { (Vec::new(), None) };
    let mut e = Exif { image, dims, words: words.rows(), place: words.place_rows(), ..Default::default() };
    if bytes.get(6..14) == Some(b"HEAPCCDR") {
        rawexif::crw(&std::fs::read(path).ok()?, &mut e);
        return Some(e);
    }
    let Some(exif) = exif else {
        return (!e.image.is_empty() || !e.words.is_empty() || !e.place.is_empty()).then_some(e);
    };
    let get = |t: Tag| {
        let part = match t.0 {
            Context::Exif => exposure.as_ref(),
            Context::Gps => gps.as_ref(),
            _ => None,
        };
        // (A part's own directory is all it has, so its tags count as the main one's.)
        exif.get_field(t, In::PRIMARY).or_else(|| part?.get_field(Tag(Context::Tiff, t.1), In::PRIMARY)).map(|f| &f.value)
    };
    e = Exif {
        make: get(Tag::Make).and_then(ascii),
        model: get(Tag::Model).and_then(ascii),
        lens: get(Tag::LensModel).and_then(ascii),
        exposure: get(Tag::ExposureTime).and_then(rational).map(exposure_time),
        aperture: get(Tag::FNumber).and_then(rational).filter(|v| *v > 0.0).map(|v| format!("f/{}", trim(v, 1))),
        iso: get(Tag::PhotographicSensitivity).and_then(|v| v.get_uint(0)).filter(|v| *v > 0).map(|v| v.to_string()),
        focal: get(Tag::FocalLength).and_then(rational).filter(|v| *v > 0.0).map(|v| format!("{} mm", trim(v, 1))),
        bias: get(Tag::ExposureBiasValue).and_then(rational).map(exposure_bias),
        metering: get(Tag::MeteringMode).and_then(|v| v.get_uint(0)).and_then(metering),
        flash: get(Tag::Flash).and_then(|v| v.get_uint(0)).map(flash),
        white_balance: get(Tag::WhiteBalance).and_then(|v| v.get_uint(0)).and_then(|v| match v {
            0 => Some("Auto".to_string()),
            1 => Some("Manual".to_string()),
            _ => None,
        }),
        taken: get(Tag::DateTimeOriginal).and_then(ascii).and_then(|s| parse_time(&s)),
        digitized: get(Tag::DateTimeDigitized).and_then(ascii).and_then(|s| parse_time(&s)),
        ..e
    };
    let lat = get(Tag::GPSLatitude).and_then(dms);
    let lon = get(Tag::GPSLongitude).and_then(dms);
    let lat_ref = get(Tag::GPSLatitudeRef).and_then(ascii);
    let lon_ref = get(Tag::GPSLongitudeRef).and_then(ascii);
    if let (Some(lat), Some(lon)) = (lat, lon) {
        // A zero fix is what cameras write without a GPS lock.
        if lat != 0.0 || lon != 0.0 {
            e.latitude = Some(if lat_ref.as_deref() == Some("S") { -lat } else { lat });
            e.longitude = Some(if lon_ref.as_deref() == Some("W") { -lon } else { lon });
        }
    }
    if let Some(alt) = get(Tag::GPSAltitude).and_then(rational) {
        let below = get(Tag::GPSAltitudeRef).and_then(|v| v.get_uint(0)) == Some(1);
        e.altitude = Some(format!("{} metres", trim(if below { -alt } else { alt }, 1)));
    }
    Some(e)
}

/// The first 8 MB and the last 1 MB of the file: where XMP and IPTC live (a JPEG's or TIFF's start; a PNG's or
/// WebP's chunks can trail the pixels).
fn head_and_tail(path: &Path) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    const HEAD: u64 = 8 << 20;
    const TAIL: u64 = 1 << 20;
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut out = Vec::new();
    let _ = (&mut f).take(HEAD).read_to_end(&mut out);
    if len > HEAD + TAIL && f.seek(SeekFrom::Start(len - TAIL)).is_ok() {
        let _ = f.take(TAIL).read_to_end(&mut out);
    }
    out
}

fn ascii(v: &Value) -> Option<String> {
    let Value::Ascii(parts) = v else { return None };
    let s = String::from_utf8_lossy(parts.first()?).trim().trim_end_matches('\0').trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn rational(v: &Value) -> Option<f64> {
    match v {
        Value::Rational(r) => r.first().filter(|r| r.denom != 0).map(|r| r.num as f64 / r.denom as f64),
        Value::SRational(r) => r.first().filter(|r| r.denom != 0).map(|r| r.num as f64 / r.denom as f64),
        _ => None,
    }
}

/// Degrees, minutes, seconds → decimal degrees.
fn dms(v: &Value) -> Option<f64> {
    let Value::Rational(r) = v else { return None };
    if r.len() < 3 || r.iter().any(|x| x.denom == 0) {
        return None;
    }
    Some(r[0].to_f64() + r[1].to_f64() / 60.0 + r[2].to_f64() / 3600.0)
}

/// A number with at most `decimals` places and no trailing zeros ("2.8", "8", "50").
fn trim(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// The status row's camera: "Sony ILCE-7M4" (the make left off when the model already names it).
pub fn camera_label(e: &Exif) -> Option<String> {
    let model = e.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let make = e.make.as_deref().map(str::trim).filter(|m| !m.is_empty());
    match (make, model) {
        (Some(mk), Some(md)) => {
            let first = mk.split_whitespace().next().unwrap_or(mk);
            Some(if md.to_lowercase().starts_with(&first.to_lowercase()) { md.to_string() } else { format!("{first} {md}") })
        }
        (None, Some(md)) => Some(md.to_string()),
        (Some(mk), None) => Some(mk.to_string()),
        (None, None) => None,
    }
}

/// The status row's exposure: "f/2.8, 1/250 sec, ISO 400, 35 mm" (what the file has of it).
pub fn exposure_label(e: &Exif) -> Option<String> {
    let parts: Vec<String> = [e.aperture.clone(), e.exposure.clone(), e.iso.as_ref().map(|i| format!("ISO {i}")), e.focal.clone()].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn exposure_time(t: f64) -> String {
    if t <= 0.0 {
        "0 sec".into()
    } else if t >= 1.0 {
        format!("{} sec", trim(t, 1))
    } else {
        // 1/250, and 1/2.5 for the in-between stops
        format!("1/{} sec", trim(1.0 / t, 1))
    }
}

fn exposure_bias(ev: f64) -> String {
    if ev.abs() < 0.005 { "0 EV".into() } else { format!("{}{} EV", if ev > 0.0 { "+" } else { "" }, trim(ev, 2)) }
}

fn metering(v: u32) -> Option<String> {
    Some(
        match v {
            1 => "Average",
            2 => "Center weighted average",
            3 => "Spot",
            4 => "Multi-spot",
            5 => "Multi-segment",
            6 => "Partial",
            255 => "Other",
            _ => return None,
        }
        .into(),
    )
}

fn flash(v: u32) -> String {
    if v & 0x20 != 0 {
        return "No flash".into();
    }
    let mut s = if v & 1 != 0 { "Fired".to_string() } else { "Did not fire".to_string() };
    match (v >> 3) & 3 {
        1 => s.push_str(", forced"),
        2 => s.push_str(", off"),
        3 => s.push_str(", auto"),
        _ => {}
    }
    if v & 0x40 != 0 {
        s.push_str(", red-eye reduction");
    }
    s
}

/// "2024:05:01 13:22:10" (EXIF's own layout).
fn parse_time(s: &str) -> Option<ExifTime> {
    let n: Vec<u16> = s.split([':', ' ', '-', 'T']).filter(|p| !p.is_empty()).take(6).map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    if n.len() < 5 || n[0] == 0 || !(1..=12).contains(&n[1]) || !(1..=31).contains(&n[2]) {
        return None;
    }
    Some(ExifTime { year: n[0], month: n[1], day: n[2], hour: n[3], minute: n[4], second: *n.get(5).unwrap_or(&0) })
}

/// Unix seconds (UTC) as local wall-clock time, the way EXIF dates are written.
pub fn local_time(unix: i64) -> Option<ExifTime> {
    clock_time(unix, true)
}

/// The date and time of seconds that count a camera's own clock.
fn unix_time(unix: u32) -> Option<ExifTime> {
    clock_time(unix as i64, false)
}

fn clock_time(unix: i64, zone: bool) -> Option<ExifTime> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if unix <= 0 {
        return None;
    }
    let ticks = (unix as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        if zone {
            SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
        } else {
            local = utc;
        }
    }
    Some(ExifTime { year: local.wYear, month: local.wMonth, day: local.wDay, hour: local.wHour, minute: local.wMinute, second: local.wSecond })
}

/// A titled group of label/value rows.
pub struct Group {
    pub title: &'static str,
    pub rows: Vec<(&'static str, String)>,
}

/// The Camera / Exposure / Date / Location groups, skipping empty ones (`MetadataService.Read`).
pub fn groups(e: &Exif, date: impl Fn(ExifTime) -> String) -> Vec<Group> {
    let mut out = Vec::new();
    let mut push = |title, rows: Vec<(&'static str, Option<String>)>| {
        let rows: Vec<_> = rows.into_iter().filter_map(|(l, v)| v.map(|v| (l, v))).collect();
        if !rows.is_empty() {
            out.push(Group { title, rows });
        }
    };
    push("Image", e.image.iter().map(|(l, v)| (*l, Some(v.clone()))).collect());
    push("Description", e.words.iter().map(|(l, v)| (*l, Some(v.clone()))).collect());
    push("Video", e.video.iter().map(|(l, v)| (*l, Some(v.clone()))).collect());
    push("Audio", e.audio.iter().map(|(l, v)| (*l, Some(v.clone()))).collect());
    push("Tags", e.tags.iter().map(|(l, v)| (*l, Some(v.clone()))).collect());
    push("Camera", vec![("Make", e.make.clone()), ("Model", e.model.clone()), ("Lens", e.lens.clone())]);
    push(
        "Exposure",
        vec![
            ("Exposure", e.exposure.clone()),
            ("Aperture", e.aperture.clone()),
            ("ISO", e.iso.clone()),
            ("Focal length", e.focal.clone()),
            ("Exposure bias", e.bias.clone()),
            ("Metering", e.metering.clone()),
            ("Flash", e.flash.clone()),
            ("White balance", e.white_balance.clone()),
        ],
    );
    push("Date", vec![(if e.video.is_empty() { "Taken" } else { "Recorded" }, e.taken.map(&date)), ("Digitized", e.digitized.map(&date))]);
    // The place by name first, then the coordinates.
    let mut location: Vec<(&'static str, Option<String>)> = e.place.iter().map(|(l, v)| (*l, Some(v.clone()))).collect();
    location.extend([
        ("Latitude", e.latitude.map(|v| format!("{v:.6}"))),
        ("Longitude", e.longitude.map(|v| format!("{v:.6}"))),
        ("Altitude", e.altitude.clone()),
    ]);
    push("Location", location);
    out
}

// --- Histogram ---------------------------------------------------------------------------------------

/// Pixels a histogram looks at, about: bigger decodes are sampled.
const SAMPLES: usize = 1 << 20;

/// 256 bins per channel plus luma, and the tallest interior bin (0 and 255 are left out, so a big clipped or
/// flat area doesn't flatten the rest of the curve).
pub struct Histogram {
    pub red: [u32; 256],
    pub green: [u32; 256],
    pub blue: [u32; 256],
    pub luma: [u32; 256],
    pub max: u32,
}

impl Histogram {
    /// From BGRA pixels (the display decode): every pixel up to ~1 MP, else every nth (the curves are drawn
    /// relative to their peak, so the shape is all that counts; a 24 MP full decode took 20 ms).
    pub fn of(bgra: &[u8]) -> Histogram {
        let mut h = Histogram { red: [0; 256], green: [0; 256], blue: [0; 256], luma: [0; 256], max: 1 };
        let step = (bgra.len() / 4 / SAMPLES).max(1);
        for p in bgra.chunks_exact(4).step_by(step) {
            let (b, g, r) = (p[0] as usize, p[1] as usize, p[2] as usize);
            h.red[r] += 1;
            h.green[g] += 1;
            h.blue[b] += 1;
            // Rec. 709 luma, integer weights summing to 256.
            h.luma[(r * 54 + g * 183 + b * 19) >> 8] += 1;
        }
        for i in 1..255 {
            h.max = h.max.max(h.red[i]).max(h.green[i]).max(h.blue[i]).max(h.luma[i]);
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An EXIF block: Canon, Test, and 1/250 at ISO 200, `le` or big-endian, `magic` for its second word.
    fn block(magic: [u8; 2]) -> Vec<u8> {
        let mut b = [b"II", &magic[..], &8u32.to_le_bytes()].concat();
        let entry = |t: u16, k: u16, n: u32, v: u32| [&t.to_le_bytes()[..], &k.to_le_bytes(), &n.to_le_bytes(), &v.to_le_bytes()].concat();
        b.extend(2u16.to_le_bytes());
        b.extend(entry(0x010F, 2, 4, u32::from_le_bytes(*b"Can\0")));
        b.extend(entry(0x8769, 4, 1, 38));
        b.extend([0; 4]);
        assert_eq!(b.len(), 38);
        b.extend(2u16.to_le_bytes());
        b.extend(entry(0x829A, 5, 1, 68));
        b.extend(entry(0x8827, 3, 1, 200));
        b.extend([0; 4]);
        b.extend(1u32.to_le_bytes());
        b.extend(250u32.to_le_bytes());
        b
    }

    #[test]
    fn reads_what_cameras_wrap_differently() {
        let dir = crate::imaging::wic::tests::folder("rawexif");
        let tiff = block([0x2A, 0]);
        let boxed = |kind: &[u8; 4], data: &[u8]| [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat();
        let jpeg = [&[0xFF, 0xD8][..], &crate::imaging::jpeg::segment(0xE1, &[b"Exif\0\0", &tiff[..]].concat())].concat();
        let mut raf = b"FUJIFILMCCD-RAW ".to_vec();
        raf.resize(148, 0);
        raf[84..88].copy_from_slice(&148u32.to_be_bytes());
        raf.extend(&jpeg);
        // The exposure's part as CR3 has it: its tags in the block's first directory.
        let mut sub = b"II*\0\x08\0\0\0".to_vec();
        sub.extend(&tiff[38..68]);
        sub[10 + 8..10 + 12].copy_from_slice(&38u32.to_le_bytes());
        sub.extend(&tiff[68..]);
        // And its main one, with the make alone.
        let mut main = tiff[..22].to_vec();
        main[8] = 1;
        main.extend([0; 4]);
        // A Brotli stream with its one piece stored as it is: that piece's length less one, then the bytes, then the end.
        let plain = [&[0; 4], &tiff[..]].concat();
        let squeezed = [&(((plain.len() as u32 - 1) << 4) | 1 << 20).to_le_bytes()[..3], &plain, &[3]].concat();
        let cases: [(&str, Vec<u8>); 8] = [
            ("a.orf", block(*b"RO")),
            ("b.rw2", block([0x55, 0])),
            ("c.raf", raf),
            ("d.mrw", [b"\0MRM", &(8 + tiff.len() as u32).to_be_bytes()[..], b"\0TTW", &(tiff.len() as u32).to_be_bytes(), &tiff].concat()),
            ("e.cr3", [boxed(b"ftyp", b"crx \0\0\0\x01"), boxed(b"moov", &[boxed(b"CMT1", &tiff[..]), boxed(b"CMT2", &sub)].concat())].concat()),
            ("f.jxl", [boxed(b"JXL ", &[0x0D, 0x0A, 0x87, 0x0A]), boxed(b"ftyp", b"jxl \0\0\0\0jxl "), boxed(b"Exif", &[&[0; 4], &tiff[..]].concat())].concat()),
            ("h.jxl", [boxed(b"JXL ", &[0x0D, 0x0A, 0x87, 0x0A]), boxed(b"ftyp", b"jxl \0\0\0\0jxl "), boxed(b"brob", &[b"Exif", &squeezed[..]].concat())].concat()),
            ("g.cr3", [boxed(b"ftyp", b"crx \0\0\0\x01"), boxed(b"moov", &[boxed(b"CMT1", &main), boxed(b"CMT2", &sub)].concat())].concat()),
        ];
        for (name, b) in cases {
            let p = dir.join(name);
            std::fs::write(&p, &b).unwrap();
            let e = read(&p).unwrap_or_else(|| panic!("{name}: nothing read"));
            assert_eq!((e.make.as_deref(), e.exposure.as_deref(), e.iso.as_deref()), (Some("Can"), Some("1/250 sec"), Some("200")), "{name}");
        }
        // Damaged ones give nothing, and don't crash.
        for b in [&b"\0MRM\0\0\0\x08\0TTW\xFF\xFF\xFF\xFF"[..], b"II\x1A\0\0\0HEAPCCDR\xFF\xFF\xFF\xFF", b"FUJIFILMCCD-RAW "] {
            rawexif::read(b);
            rawexif::crw(b, &mut Exif::default());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_labels() {
        let e = Exif { make: Some("SONY".into()), model: Some("ILCE-7M4".into()), aperture: Some("f/2.8".into()), exposure: Some("1/250 sec".into()), iso: Some("400".into()), ..Default::default() };
        assert_eq!(camera_label(&e).as_deref(), Some("SONY ILCE-7M4"));
        assert_eq!(exposure_label(&e).as_deref(), Some("f/2.8, 1/250 sec, ISO 400"));
        let c = Exif { make: Some("Canon".into()), model: Some("Canon EOS R5".into()), ..Default::default() };
        assert_eq!(camera_label(&c).as_deref(), Some("Canon EOS R5"));
        let n = Exif { make: Some("NIKON CORPORATION".into()), model: Some("NIKON Z 6".into()), ..Default::default() };
        assert_eq!(camera_label(&n).as_deref(), Some("NIKON Z 6"));
        assert_eq!(exposure_label(&Exif::default()), None);
    }

    #[test]
    fn exposure_wording() {
        assert_eq!(exposure_time(1.0 / 250.0), "1/250 sec");
        assert_eq!(exposure_time(2.0), "2 sec");
        assert_eq!(exposure_time(0.5), "1/2 sec");
        assert_eq!(exposure_time(0.4), "1/2.5 sec");
        assert_eq!(exposure_bias(0.0), "0 EV");
        assert_eq!(exposure_bias(-1.0 / 3.0), "-0.33 EV");
        assert_eq!(exposure_bias(0.7), "+0.7 EV");
        assert_eq!(trim(2.8, 1), "2.8");
        assert_eq!(trim(8.0, 1), "8");
    }

    #[test]
    fn flash_wording() {
        assert_eq!(flash(0x10), "Did not fire, off");
        assert_eq!(flash(0x19), "Fired, auto");
        assert_eq!(flash(0x20), "No flash");
    }

    #[test]
    fn exif_dates_parse() {
        assert_eq!(parse_time("2024:05:01 13:22:10"), Some(ExifTime { year: 2024, month: 5, day: 1, hour: 13, minute: 22, second: 10 }));
        assert_eq!(parse_time("0000:00:00 00:00:00"), None);
        assert_eq!(parse_time("    :  :     :  :  "), None);
    }

    #[test]
    fn empty_groups_are_left_out() {
        let e = Exif { model: Some("X100V".into()), iso: Some("200".into()), ..Default::default() };
        let g = groups(&e, |_| String::new());
        assert_eq!(g.iter().map(|g| g.title).collect::<Vec<_>>(), ["Camera", "Exposure"]);
        assert_eq!(g[0].rows, [("Model", "X100V".to_string())]);
    }

    /// Prints the Image and Description groups of every photo in `Pictures\Looker Test Photos` (or
    /// `LOOKER_PHOTOS`). `cargo test --release -- --ignored --nocapture describes_the_test_photos`
    #[test]
    #[ignore]
    fn describes_the_test_photos() {
        let dir = std::env::var_os("LOOKER_PHOTOS").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Pictures").join("Looker Test Photos"));
        let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| crate::format::is_supported(p)).collect();
        paths.sort();
        for p in &paths {
            let e = read(p);
            let shot = e.as_ref().map(|e| format!("{:?} {:?} {:?} {:?} {:?} {:?} {:?}", e.make, e.model, e.exposure, e.aperture, e.iso, e.focal, e.taken)).unwrap_or_default();
            let rows: Vec<String> = e.iter().flat_map(|e| e.image.iter().chain(&e.words).chain(&e.place)).map(|(l, v)| format!("{l}: {v}")).collect();
            println!("{:<44} {} {shot}", p.file_name().unwrap().to_string_lossy(), rows.join(" | "));
        }
    }

    #[test]
    fn histogram_ignores_the_end_bins_for_its_scale() {
        let mut px = vec![0u8; 4 * 10]; // ten black pixels
        px.extend([128, 128, 128, 255]);
        let h = Histogram::of(&px);
        assert_eq!(h.red[0], 10);
        assert_eq!(h.red[128], 1);
        assert_eq!(h.max, 1);
    }
}
