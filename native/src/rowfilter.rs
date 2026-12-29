//! The filter words read from a row itself, no file details needed (2026-11-20, the explorer's search filters):
//! `size:` (`>10mb`, `<500kb`, `1mb..1gb`, or Windows' buckets: empty, tiny, small, medium, large, huge, gigantic),
//! `modified:` (`today`, `yesterday`, `thisweek`, `lastweek`, `thismonth`, `lastmonth`, `thisyear`, `lastyear`, a
//! year `2026`, a month `2026-11`, a day `2026-11-20`, each with `>` `<` `>=` `<=` or as `a..b`), and `kind:`
//! (picture, video, music, document, archive, model, program, folder). A bare size means at least that much.

use std::path::Path;

/// Windows' size buckets, in bytes: (name, from, to exclusive).
pub const SIZES: &[(&str, &str, u64, u64)] = &[
    ("empty", "Empty (0 KB)", 0, 1),
    ("tiny", "Tiny (0 \u{2013} 16 KB)", 1, 16 << 10),
    ("small", "Small (16 KB \u{2013} 1 MB)", 16 << 10, 1 << 20),
    ("medium", "Medium (1 \u{2013} 128 MB)", 1 << 20, 128 << 20),
    ("large", "Large (128 MB \u{2013} 1 GB)", 128 << 20, 1 << 30),
    ("huge", "Huge (1 \u{2013} 4 GB)", 1 << 30, 4 << 30),
    ("gigantic", "Gigantic (over 4 GB)", 4 << 30, u64::MAX),
];

/// The date words the filter menu offers: (word, label).
pub const DATES: &[(&str, &str)] = &[
    ("today", "Today"),
    ("yesterday", "Yesterday"),
    ("thisweek", "This week"),
    ("lastweek", "Last week"),
    ("thismonth", "This month"),
    ("lastmonth", "Last month"),
    ("thisyear", "This year"),
    ("lastyear", "Last year"),
];

/// The kinds `kind:` understands: (word, label, glyph). The filter menu offered them until its Type list took
/// their place (3.1.179.0); typed, they still work.
#[allow(dead_code)]
pub const KINDS: &[(&str, &str, u16)] = &[
    ("picture", "Pictures", 0xEB9F),
    ("video", "Videos", 0xE714),
    ("music", "Music", 0xE8D6),
    ("document", "Documents", 0xE8A5),
    ("archive", "Archives", 0xF012),
    ("model", "3D models", 0xF158),
    ("program", "Programs", 0xECAA),
    ("folder", "Folders", 0xE8B7),
];

const DOCUMENTS: &[&str] = &[
    "pdf", "txt", "md", "rtf", "doc", "docx", "odt", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "pages", "numbers", "key", "epub", "tex", "log",
];
const PROGRAMS: &[&str] = &["exe", "msi", "msix", "appx", "bat", "cmd", "ps1", "com", "lnk", "appinstaller", "msixbundle"];

fn kind_word(want: &str) -> Option<&'static str> {
    Some(match want.trim_end_matches('s') {
        "picture" | "photo" | "image" | "pic" => "picture",
        "video" | "movie" | "film" => "video",
        "music" | "audio" | "song" | "sound" => "music",
        "document" | "doc" | "text" => "document",
        "archive" | "zip" | "compressed" => "archive",
        "model" | "3d" => "model",
        "program" | "app" | "application" => "program",
        "folder" | "dir" | "directory" => "folder",
        _ => return None,
    })
}

/// A file's kind (one of `KINDS`' words), from its extension; None for anything else.
pub fn kind_of(path: &Path, is_dir: bool) -> Option<&'static str> {
    use crate::format::Format;
    if is_dir {
        return Some("folder");
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if DOCUMENTS.contains(&ext.as_str()) {
        return Some("document");
    }
    if PROGRAMS.contains(&ext.as_str()) {
        return Some("program");
    }
    Some(match crate::format::from_extension(Some(&ext)) {
        Format::Unknown | Format::Mtl => return None,
        Format::Video => "video",
        Format::Audio => "music",
        Format::Archive => "archive",
        Format::Model => "model",
        Format::Pdf | Format::Docx | Format::Slides | Format::Sheet | Format::Text => "document",
        _ => "picture",
    })
}

pub fn kind_matches(path: &Path, is_dir: bool, want: &str) -> bool {
    match kind_word(want) {
        Some(k) => kind_of(path, is_dir) == Some(k),
        None => false,
    }
}

/// The extensions of a kind (what a search asks the index for); None for an unknown word or folders.
pub fn kind_exts(want: &str) -> Option<Vec<String>> {
    let k = kind_word(want)?;
    if k == "folder" {
        return None;
    }
    let mut out: Vec<String> = crate::format::EXTENSIONS
        .iter()
        .chain(crate::format::UNREGISTERED)
        .filter(|e| kind_of(Path::new(&format!("x.{e}")), false) == Some(k))
        .map(|e| e.to_string())
        .collect();
    let extra: &[&str] = match k {
        "document" => DOCUMENTS,
        "program" => PROGRAMS,
        _ => &[],
    };
    for e in extra {
        if !out.iter().any(|o| o == e) {
            out.push(e.to_string());
        }
    }
    Some(out)
}

/// Whether the word names folders (kind:folder).
pub fn is_folder_kind(want: &str) -> bool {
    kind_word(want) == Some("folder")
}

// --- Sizes ----------------------------------------------------------------------------------------

fn parse_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// Whether `size` bytes satisfy a `size:` value.
pub fn size_matches(size: u64, want: &str) -> bool {
    let w = want.trim();
    if let Some(&(_, _, a, b)) = SIZES.iter().find(|(k, ..)| *k == w) {
        return size >= a && size < b;
    }
    if let Some((a, b)) = w.split_once("..") {
        let lo = if a.is_empty() { Some(0) } else { parse_bytes(a) };
        let hi = if b.is_empty() { Some(u64::MAX) } else { parse_bytes(b) };
        return matches!((lo, hi), (Some(lo), Some(hi)) if size >= lo && size <= hi);
    }
    let (op, rest) = split_op(w);
    let Some(n) = parse_bytes(rest) else { return false };
    match op {
        ">" => size > n,
        "<" => size < n,
        "<=" => size <= n,
        "=" => size == n,
        _ => size >= n,
    }
}

fn split_op(w: &str) -> (&str, &str) {
    for op in [">=", "<=", ">", "<", "="] {
        if let Some(rest) = w.strip_prefix(op) {
            return (op, rest);
        }
    }
    ("", w)
}

// --- Dates ----------------------------------------------------------------------------------------

/// Days from 1970-01-01 of a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn month_days(y: i32, m: u32) -> u32 {
    let next = if m == 12 { days_from_civil(y + 1, 1, 1) } else { days_from_civil(y, m + 1, 1) };
    (next - days_from_civil(y, m, 1)) as u32
}

/// The days (first, last) a date word or value covers, given today's date.
fn period(w: &str, today: (i32, u32, u32)) -> Option<(i64, i64)> {
    let (y, m, d) = today;
    let t = days_from_civil(y, m, d);
    // Monday-based weeks: 1970-01-01 was a Thursday.
    let monday = t - (t + 3).rem_euclid(7);
    // 2026-1-5 as 2026-01-05 (put together as it was, 2026-1-1 read as November).
    let parts: Vec<&str> = w.split('-').map(str::trim).collect();
    let w = match parts[..] {
        [y, ref rest @ ..] if !rest.is_empty() && y.len() == 4 && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) && rest.iter().all(|p| (1..=2).contains(&p.len())) => {
            rest.iter().fold(y.to_string(), |s, p| format!("{s}{p:0>2}"))
        }
        _ => w.replace([' ', '-'], ""),
    };
    let named = match w.as_str() {
        "today" => Some((t, t)),
        "yesterday" => Some((t - 1, t - 1)),
        "thisweek" => Some((monday, monday + 6)),
        "lastweek" => Some((monday - 7, monday - 1)),
        "thismonth" => Some((days_from_civil(y, m, 1), days_from_civil(y, m, month_days(y, m)))),
        "lastmonth" => {
            let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
            Some((days_from_civil(py, pm, 1), days_from_civil(py, pm, month_days(py, pm))))
        }
        "thisyear" => Some((days_from_civil(y, 1, 1), days_from_civil(y, 12, 31))),
        "lastyear" => Some((days_from_civil(y - 1, 1, 1), days_from_civil(y - 1, 12, 31))),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    // 2026, 202611 / 2026-11, 20261120 / 2026-11-20 (the dashes were taken out above).
    if !w.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let year: i32 = w.get(..4)?.parse().ok()?;
    match w.len() {
        4 => Some((days_from_civil(year, 1, 1), days_from_civil(year, 12, 31))),
        6 => {
            let mo: u32 = w[4..6].parse().ok().filter(|m| (1..=12).contains(m))?;
            Some((days_from_civil(year, mo, 1), days_from_civil(year, mo, month_days(year, mo))))
        }
        8 => {
            let mo: u32 = w[4..6].parse().ok().filter(|m| (1..=12).contains(m))?;
            let da: u32 = w[6..8].parse().ok().filter(|d| (1..=month_days(year, mo)).contains(d))?;
            let n = days_from_civil(year, mo, da);
            Some((n, n))
        }
        _ => None,
    }
}

/// Whether a local date `days` (from 1970-01-01) satisfies a `modified:` value, today being `today`.
pub fn date_matches_at(days: i64, want: &str, today: (i32, u32, u32)) -> bool {
    let w = want.trim();
    if let Some((a, b)) = w.split_once("..") {
        let lo = if a.is_empty() { Some(i64::MIN) } else { period(a, today).map(|p| p.0) };
        let hi = if b.is_empty() { Some(i64::MAX) } else { period(b, today).map(|p| p.1) };
        return matches!((lo, hi), (Some(lo), Some(hi)) if days >= lo && days <= hi);
    }
    let (op, rest) = split_op(w);
    let Some((a, b)) = period(rest, today) else { return false };
    match op {
        ">" => days > b,
        ">=" => days >= a,
        "<" => days < a,
        "<=" => days <= b,
        _ => days >= a && days <= b,
    }
}

/// A FILETIME's local date as days from 1970-01-01, and today's local date.
pub fn local_days(stamp: u64) -> Option<i64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if stamp == 0 {
        return None;
    }
    let ft = FILETIME { dwLowDateTime: stamp as u32, dwHighDateTime: (stamp >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        if SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            local = utc;
        }
    }
    Some(days_from_civil(local.wYear as i32, local.wMonth as u32, local.wDay as u32))
}

pub fn today() -> (i32, u32, u32) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear as i32, t.wMonth as u32, t.wDay as u32)
}

pub fn date_matches(stamp: u64, want: &str) -> bool {
    local_days(stamp).is_some_and(|d| date_matches_at(d, want, today()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert!(size_matches(11 << 20, ">10mb"));
        assert!(!size_matches(9 << 20, ">10mb"));
        assert!(size_matches(10 << 20, "10mb"));
        assert!(size_matches(500, "<1kb"));
        assert!(size_matches(2 << 20, "1mb..3mb"));
        assert!(!size_matches(4 << 20, "1mb..3mb"));
        assert!(size_matches(0, "empty") && !size_matches(1, "empty"));
        assert!(size_matches(200 << 20, "large"));
        assert!(size_matches(1536 << 20, ">1.4gb"));
        assert!(!size_matches(5, "lots"));
    }

    #[test]
    fn dates() {
        let today = (2026, 11, 20); // a Friday
        let d = |y, m, dd| days_from_civil(y, m, dd);
        assert_eq!(d(1970, 1, 1), 0);
        assert!(date_matches_at(d(2026, 11, 20), "today", today));
        assert!(date_matches_at(d(2026, 11, 19), "yesterday", today));
        // Without the zeros too (2026-1-1 found all of November).
        assert!(date_matches_at(d(2026, 1, 1), "2026-1-1", today) && !date_matches_at(d(2026, 11, 3), "2026-1-1", today));
        assert!(date_matches_at(d(2026, 1, 5), "2026-1-5", today) && date_matches_at(d(2026, 1, 31), "2026-1", today));
        assert!(date_matches_at(d(2026, 2, 3), "2026-1-30..2026-2-4", today) && !date_matches_at(d(2026, 3, 3), "2026-2-31", today));
        assert!(date_matches_at(d(2026, 11, 16), "thisweek", today)); // Monday
        assert!(!date_matches_at(d(2026, 11, 15), "thisweek", today));
        assert!(date_matches_at(d(2026, 11, 15), "lastweek", today));
        assert!(date_matches_at(d(2026, 10, 31), "lastmonth", today));
        assert!(date_matches_at(d(2026, 1, 1), "2026", today));
        assert!(date_matches_at(d(2026, 11, 3), "2026-11", today));
        assert!(date_matches_at(d(2026, 11, 3), "2026-11-03", today));
        assert!(date_matches_at(d(2027, 1, 1), ">2026", today));
        assert!(!date_matches_at(d(2026, 6, 1), ">2026", today));
        assert!(date_matches_at(d(2025, 12, 31), "<2026", today));
        assert!(date_matches_at(d(2025, 3, 1), "2024..2025", today));
        assert!(date_matches_at(d(2026, 11, 20), "this week", today));
        assert!(!date_matches_at(d(2026, 11, 20), "someday", today));
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of(Path::new("a.JPG"), false), Some("picture"));
        assert_eq!(kind_of(Path::new("a.mp4"), false), Some("video"));
        assert_eq!(kind_of(Path::new("a.docx"), false), Some("document"));
        assert_eq!(kind_of(Path::new("a"), true), Some("folder"));
        assert!(kind_matches(Path::new("a.flac"), false, "music"));
        assert!(kind_matches(Path::new("a.png"), false, "photos"));
        assert!(kind_exts("picture").unwrap().contains(&"jpg".to_string()));
        assert!(kind_exts("document").unwrap().contains(&"docx".to_string()));
        assert!(kind_exts("folder").is_none());
    }
}
