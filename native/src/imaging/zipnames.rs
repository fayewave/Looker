//! Names in archives that don't say how they're written. libarchive hands those over a byte to a character ("cafÃ©",
//! "caf\u{82}"). Bytes that read as UTF-8 are UTF-8 (a tar's, a zip's from a Mac or Linux). A zip's others are in
//! the DOS code page of the PC that wrote it: the zip's own directory says which names those are (no UTF-8 flag),
//! and all of them together tell a Japanese or Chinese one from a western one.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use windows::Win32::Globalization::{GetOEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};

/// The bytes behind a name handed over a byte to a character. None when it wasn't, or is plain ASCII.
fn bytes(name: &str) -> Option<Vec<u8>> {
    if name.is_ascii() {
        return None;
    }
    name.chars().map(|c| u8::try_from(c as u32).ok()).collect()
}

/// A zip's names in an old code page: as libarchive gives them (`/` for `\`), and as they read.
pub struct Names(HashMap<String, String>);

impl Names {
    /// The names in the zip at `path` that lack the UTF-8 flag and aren't ASCII or UTF-8. Empty for a zip whose
    /// directory can't be read.
    pub fn of(path: &Path) -> Names {
        let raw: Vec<Vec<u8>> = unflagged(path).unwrap_or_default().into_iter().filter(|n| std::str::from_utf8(n).is_err()).collect();
        let cp = guess(&raw, unsafe { GetOEMCP() });
        let key = |n: &[u8]| n.iter().map(|&b| b as char).collect::<String>().replace('\\', "/");
        Names(raw.iter().filter_map(|n| Some((key(n), decode(cp, n)?))).collect())
    }
}

/// `name` as it should read, when it's one libarchive couldn't: `zip` gives a zip's own names (asked for only then).
pub fn mend(name: &str, zip: impl FnOnce() -> Option<Names>, known: &mut Option<Names>) -> Option<String> {
    let b = bytes(name)?;
    if let Ok(s) = std::str::from_utf8(&b) {
        return Some(s.to_string());
    }
    if known.is_none() {
        *known = zip();
    }
    known.as_ref()?.0.get(&name.replace('\\', "/")).cloned()
}

fn decode(cp: u32, b: &[u8]) -> Option<String> {
    let mut w = vec![0u16; b.len() + 1];
    let n = unsafe { MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, b, Some(&mut w)) };
    if n > 0 { Some(String::from_utf16_lossy(&w[..n as usize])) } else { None }
}

/// Whether everything in `s` past ASCII is letters, most of them beside another such letter.
fn words(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    let own = |i: usize| c.get(i).is_some_and(|c| !c.is_ascii());
    // (Thai's vowels and tones over a letter aren't letters to Unicode.)
    let letter = |c: char| c.is_alphabetic() || matches!(c, '\u{0E00}'..='\u{0E7F}');
    let all = (0..c.len()).filter(|&i| own(i)).count();
    let joined = (0..c.len()).filter(|&i| own(i) && (own(i + 1) || i > 0 && own(i - 1))).count();
    c.iter().all(|&c| c.is_ascii() || letter(c)) && joined * 2 >= all
}

/// The code page `names` are in. `oem`: this PC's own, which it is unless they plainly are Chinese or Japanese.
fn guess(names: &[Vec<u8>], oem: u32) -> u32 {
    let oem = if oem == 65001 { 437 } else { oem };
    // A PC set to Japanese, Chinese or Korean, or one where no name fits that: its own is right.
    if matches!(oem, 932 | 936 | 949 | 950) && names.iter().all(|n| decode(oem, n).is_some()) {
        return oem;
    }
    // A PC whose own letters aren't Latin (Russian, Greek, Hebrew, Arabic, Thai): names that read as words of them are
    // that, though two bytes at a time they can pass for Chinese.
    if matches!(oem, 720 | 737 | 855 | 862 | 864 | 866 | 869 | 874 | 1251) && names.iter().all(|n| decode(oem, n).is_some_and(|s| words(&s))) {
        return oem;
    }
    // Two characters in a row, each two bytes from 0xA1 on: GB2312. (Western letters there stand alone.)
    let pairs = |n: &[u8]| {
        let (mut run, mut most, mut i) = (0, 0, 0);
        while i < n.len() {
            if n[i] >= 0x80 {
                if n[i] < 0xA1 || n[i] > 0xF7 || !n.get(i + 1).is_some_and(|&b| b >= 0xA1) {
                    return None;
                }
                run += 1;
                most = most.max(run);
                i += 2;
            } else {
                run = 0;
                i += 1;
            }
        }
        Some(most)
    };
    let runs: Vec<Option<usize>> = names.iter().map(|n| pairs(n)).collect();
    if runs.iter().all(Option::is_some) && runs.iter().flatten().any(|&m| m >= 2) {
        return 936;
    }
    // Shift-JIS: all of them read as it, with kana, or two full characters in a row.
    let mut japanese = false;
    for n in names {
        let Some(s) = decode(932, n) else { return if oem == 932 { 437 } else { oem } };
        let full = |c: char| matches!(c as u32, 0x3041..=0x30FE | 0x4E00..=0x9FFF | 0x3005..=0x3007);
        let c: Vec<char> = s.chars().collect();
        japanese |= c.iter().any(|&c| matches!(c as u32, 0x3041..=0x30FE)) || c.windows(2).any(|w| full(w[0]) && full(w[1]));
    }
    if japanese { 932 } else { oem }
}

/// The names in a zip's directory without the UTF-8 flag, as their bytes.
fn unflagged(path: &Path) -> Option<Vec<Vec<u8>>> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // The end record: 22 bytes and a comment of up to 64 KB, with a zip64's locator before it.
    let take = len.min(22 + 65535 + 20);
    let mut tail = vec![0; take as usize];
    f.seek(SeekFrom::Start(len - take)).ok()?;
    f.read_exact(&mut tail).ok()?;
    let u16_at = |b: &[u8], i: usize| b.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let u64_at = |b: &[u8], i: usize| b.get(i..i + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let end = (0..tail.len().checked_sub(21)?).rev().find(|&i| tail[i..].starts_with(b"PK\x05\x06"))?;
    let mut size = u32_at(&tail, end + 12)? as u64;
    let mut to = len - take + end as u64;
    if size == u32::MAX as u64 || u32_at(&tail, end + 16)? == u32::MAX {
        let at = end.checked_sub(20).filter(|&l| tail[l..].starts_with(b"PK\x06\x07"))?;
        let at = u64_at(&tail, at + 8)?;
        let mut rec = [0; 56];
        f.seek(SeekFrom::Start(at)).ok()?;
        f.read_exact(&mut rec).ok()?;
        if !rec.starts_with(b"PK\x06\x06") {
            return None;
        }
        size = u64_at(&rec, 40)?;
        to = at;
    }
    // (It ends where the end record starts, whatever is in front of the zip.)
    if size > 256 << 20 {
        return None;
    }
    let mut dir = vec![0; size as usize];
    f.seek(SeekFrom::Start(to.checked_sub(size)?)).ok()?;
    f.read_exact(&mut dir).ok()?;
    let mut out = Vec::new();
    let mut i = 0;
    while dir.get(i..i + 4) == Some(b"PK\x01\x02") {
        let (flags, name) = (u16_at(&dir, i + 8)?, u16_at(&dir, i + 28)? as usize);
        let n = dir.get(i + 46..i + 46 + name)?;
        if flags & 0x800 == 0 && !n.is_ascii() {
            out.push(n.to_vec());
        }
        i += 46 + name + u16_at(&dir, i + 30)? as usize + u16_at(&dir, i + 32)? as usize;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(b: &[u8]) -> String {
        b.iter().map(|&b| b as char).collect()
    }

    #[test]
    fn utf8_is_seen_without_a_flag() {
        let mut known = None;
        assert_eq!(mend(&raw("caf\u{e9}/\u{5199}\u{771f}.txt".as_bytes()), || None, &mut known).as_deref(), Some("caf\u{e9}/\u{5199}\u{771f}.txt"));
        assert_eq!(mend("plain.txt", || panic!("not asked"), &mut known), None);
        assert_eq!(mend("caf\u{e9}.txt", || None, &mut known), None, "one that's right already stays");
        assert_eq!(mend("\u{5199}\u{771f}.txt", || panic!("not asked"), &mut known), None);
    }

    #[test]
    fn code_pages_are_told_apart() {
        let g = |n: &[&[u8]], oem| guess(&n.iter().map(|b| b.to_vec()).collect::<Vec<_>>(), oem);
        // Western names (code page 437 and 850): caf\u{e9}, sch\u{f6}n, gr\u{f6}\u{df}e, ni\u{f1}\u{f3}, \u{fc}ben.
        assert_eq!(g(&[b"caf\x82.txt", b"sch\x94n.txt", b"gr\x94\xE1e", b"ni\xA4\xA2", b"\x81ben", b"caf\x82s"], 850), 850);
        assert_eq!(g(&[b"caf\x82.txt"], 65001), 437);
        // Japanese: a photo, a form with kana, on a western PC and a Japanese one.
        assert_eq!(g(&[b"\x8E\xCA\x90^.txt"], 850), 932);
        assert_eq!(g(&[b"\x83\x65\x83\x58\x83\x67"], 437), 932);
        assert_eq!(g(&[b"\x8E\xCA\x90^.txt"], 932), 932);
        // Chinese: "\u{7167}\u{7247}" (photo) in GB2312.
        assert_eq!(g(&[b"\xD5\xD5\xC6\xAC.txt"], 437), 936);
        // Russian on a Russian PC (866): "\u{442}\u{435}\u{441}\u{442}" and "\u{444}\u{43E}\u{442}\u{43E}" pass for Chinese by their bytes.
        assert_eq!(g(&[b"\xE2\xA5\xE1\xE2.txt", b"\xE4\xAE\xE2\xAE"], 866), 866);
        // Chinese and Japanese there still are.
        assert_eq!(g(&[b"\xD5\xD5\xC6\xAC.txt"], 866), 936);
        assert_eq!(g(&[b"\x83\x65\x83\x58\x83\x67"], 866), 932);
        assert_eq!(decode(932, b"\x8E\xCA\x90^").as_deref(), Some("\u{5199}\u{771f}"));
        assert_eq!(decode(936, b"\xD5\xD5\xC6\xAC").as_deref(), Some("\u{7167}\u{7247}"));
    }
}
