//! Just enough UDF (ECMA-167, as DVD-Video discs carry it) to find where a file's sectors start on the disc, the way
//! libdvdread's dvd_udf.c does: the anchor at sector 256, the volume descriptors (the partition's start, the file
//! set's place), the root directory, then a path one name at a time. For decrypting a copy-protected DVD
//! (`dvdcss.rs`): libdvdcss wants disc sectors, not file offsets. Every field is little-endian.

use std::io;

const SECTOR: usize = 2048;

/// Reads one sector of the disc, by its number.
pub type ReadSector<'a> = dyn FnMut(u32, &mut [u8]) -> io::Result<()> + 'a;

/// A file on the disc: its first sector (from the disc's start) and its length in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub sector: u32,
    pub len: u64,
}

pub struct Volume {
    part_start: u32,
    root: u32,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("UDF: {what}"))
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

fn tag(b: &[u8]) -> u16 {
    u16_at(b, 0)
}

/// A file entry's data: where it lies (partition-relative extents), or the bytes it holds itself.
enum Data {
    Extents(Vec<(u32, u32)>), // (block, length in bytes)
    Embedded(Vec<u8>),
}

struct Entry {
    len: u64,
    data: Data,
}

impl Volume {
    pub fn open(read: &mut ReadSector) -> io::Result<Volume> {
        let mut s = vec![0u8; SECTOR];
        read(256, &mut s)?;
        if tag(&s) != 2 {
            return Err(bad("no anchor at sector 256"));
        }
        let (vds_len, vds_at) = (u32_at(&s, 16), u32_at(&s, 20));
        let (mut part_start, mut fsd) = (None, None);
        for i in 0..(vds_len as usize / SECTOR).clamp(1, 64) as u32 {
            read(vds_at + i, &mut s)?;
            match tag(&s) {
                5 if part_start.is_none() => part_start = Some(u32_at(&s, 188)),
                6 if fsd.is_none() => {
                    if u32_at(&s, 212) as usize != SECTOR {
                        return Err(bad("blocks aren't 2048 bytes"));
                    }
                    fsd = Some(u32_at(&s, 252));
                }
                8 => break,
                _ => {}
            }
        }
        let (Some(part_start), Some(fsd)) = (part_start, fsd) else { return Err(bad("no partition or file set")) };
        read(part_start + fsd, &mut s)?;
        if tag(&s) != 256 {
            return Err(bad("no file set descriptor"));
        }
        Ok(Volume { part_start, root: u32_at(&s, 404) })
    }

    fn entry(&self, read: &mut ReadSector, block: u32) -> io::Result<Entry> {
        let mut s = vec![0u8; SECTOR];
        read(self.part_start + block, &mut s)?;
        let (ea_at, ad_at) = match tag(&s) {
            261 => (168, 176),
            266 => (208, 216),
            _ => return Err(bad("not a file entry")),
        };
        let len = u64_at(&s, 56);
        let ads = ad_at + u32_at(&s, ea_at) as usize;
        let ad_len = u32_at(&s, ea_at + 4) as usize;
        let area = s.get(ads..ads + ad_len).ok_or_else(|| bad("allocation descriptors past the entry"))?;
        let data = match u16_at(&s, 34) & 7 {
            0 => Data::Extents(area.chunks_exact(8).map(|a| (u32_at(a, 4), u32_at(a, 0) & 0x3FFF_FFFF)).filter(|e| e.1 > 0).collect()),
            1 => Data::Extents(area.chunks_exact(16).map(|a| (u32_at(a, 4), u32_at(a, 0) & 0x3FFF_FFFF)).filter(|e| e.1 > 0).collect()),
            3 => Data::Embedded(area.to_vec()),
            _ => return Err(bad("extended allocation descriptors")),
        };
        Ok(Entry { len, data })
    }

    /// A directory's entries: (name, is a folder, its file entry's block).
    fn list(&self, read: &mut ReadSector, dir: &Entry) -> io::Result<Vec<(String, bool, u32)>> {
        let bytes = match &dir.data {
            Data::Embedded(b) => b.clone(),
            Data::Extents(ext) => {
                let mut b = Vec::new();
                let mut s = vec![0u8; SECTOR];
                for &(block, len) in ext {
                    for i in 0..(len as usize).div_ceil(SECTOR).min(4096) as u32 {
                        read(self.part_start + block + i, &mut s)?;
                        b.extend_from_slice(&s);
                    }
                }
                b.truncate(dir.len.min(b.len() as u64) as usize);
                b
            }
        };
        let mut out = Vec::new();
        let mut at = 0;
        while at + 38 <= bytes.len() {
            let f = &bytes[at..];
            if tag(f) != 257 {
                break;
            }
            let chars = f[18];
            let name_len = f[19] as usize;
            let iu = u16_at(f, 36) as usize;
            let size = (38 + iu + name_len + 3) & !3;
            if chars & 8 == 0 && chars & 4 == 0 && name_len > 0 {
                if let Some(name) = f.get(38 + iu..38 + iu + name_len) {
                    out.push((dstring(name), chars & 2 != 0, u32_at(f, 24)));
                }
            }
            at += size;
        }
        Ok(out)
    }

    /// Where `path` ("VIDEO_TS/VTS_01_1.VOB", any case) lies, or None if the disc hasn't got it.
    pub fn find(&self, read: &mut ReadSector, path: &str) -> io::Result<Option<Extent>> {
        let mut entry = self.entry(read, self.root)?;
        let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let Some(&(_, _, block)) = self.list(read, &entry)?.iter().find(|(n, dir, _)| n.eq_ignore_ascii_case(part) && *dir != last) else {
                return Ok(None);
            };
            entry = self.entry(read, block)?;
        }
        match entry.data {
            Data::Extents(ext) if !ext.is_empty() => Ok(Some(Extent { sector: self.part_start + ext[0].0, len: entry.len })),
            _ => Ok(None),
        }
    }
}

/// A d-string's characters: 8 = one byte each, 16 = UTF-16 big-endian.
fn dstring(b: &[u8]) -> String {
    match b.first() {
        Some(16) => String::from_utf16_lossy(&b[1..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        Some(_) => b[1..].iter().map(|&c| c as char).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    #[test]
    fn names() {
        assert_eq!(dstring(b"\x08VIDEO_TS"), "VIDEO_TS");
        assert_eq!(dstring(b"\x10\0V\0T"), "VT");
    }

    /// `LOOKER_DVD=<VIDEO_TS folder> LOOKER_DVD_ISO=<the same disc as a UDF image> cargo test -- --ignored
    /// --nocapture finds_files_in_an_image`: every file of the folder is found in the image, with its bytes.
    #[test]
    #[ignore]
    fn finds_files_in_an_image() {
        let folder = crate::dvd::video_ts(std::path::Path::new(&std::env::var("LOOKER_DVD").expect("LOOKER_DVD"))).unwrap();
        let mut iso = std::fs::File::open(std::env::var("LOOKER_DVD_ISO").expect("LOOKER_DVD_ISO")).unwrap();
        let mut read = |n: u32, b: &mut [u8]| -> io::Result<()> {
            iso.seek(SeekFrom::Start(n as u64 * SECTOR as u64))?;
            iso.read_exact(b)
        };
        let v = Volume::open(&mut read).unwrap();
        for f in std::fs::read_dir(&folder).unwrap() {
            let f = f.unwrap().path();
            let name = f.file_name().unwrap().to_string_lossy().into_owned();
            let e = v.find(&mut read, &format!("video_ts/{name}")).unwrap().expect("found");
            let want = std::fs::read(&f).unwrap();
            assert_eq!(e.len, want.len() as u64, "{name}");
            let mut got = vec![0u8; SECTOR];
            read(e.sector, &mut got).unwrap();
            let n = want.len().min(SECTOR);
            assert_eq!(&got[..n], &want[..n], "{name}");
            println!("{name}: sector {}, {} bytes", e.sector, e.len);
        }
        assert!(v.find(&mut read, "VIDEO_TS/NOPE.VOB").unwrap().is_none());
    }
}
