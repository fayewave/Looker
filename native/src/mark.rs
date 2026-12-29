//! Windows' mark on files that came from another computer (the `Zone.Identifier` stream): SmartScreen and Office's
//! Protected View go by it. A file taken out of a marked archive, or dropped in from a browser, gets it too, as
//! Explorer gives it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// `URLZONE_INTERNET`: this zone and the one above (untrusted) are marked.
pub const INTERNET: u32 = 3;

fn stream(p: &Path) -> PathBuf {
    let mut s: OsString = p.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    PathBuf::from(s)
}

/// The zone in a mark's text.
fn zone_in(text: &str) -> Option<u32> {
    text.lines().find_map(|l| l.trim().strip_prefix("ZoneId=")?.trim().parse().ok())
}

/// The zone `p` came from, when that's the internet or worse. None: not marked, or the disk keeps no marks.
pub fn of(p: &Path) -> Option<u32> {
    let bytes = std::fs::read(stream(p)).ok()?;
    zone_in(&String::from_utf8_lossy(&bytes)).filter(|&z| z >= INTERNET)
}

/// Marks `p` as from `zone`. (It changes the file's date: that's set after. A FAT disk has nowhere for it.)
pub fn set(p: &Path, zone: u32) {
    let _ = std::fs::write(stream(p), format!("[ZoneTransfer]\r\nZoneId={zone}\r\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_reads() {
        assert_eq!(zone_in("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n"), Some(3));
        assert_eq!(zone_in("nothing"), None);
        let p = std::env::temp_dir().join(format!("looker-mark-{}.txt", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(of(&p), None);
        set(&p, 1);
        assert_eq!(of(&p), None, "the intranet isn't marked on");
        set(&p, INTERNET);
        assert_eq!(of(&p), Some(3));
        assert_eq!(std::fs::read(&p).unwrap(), b"x");
        let _ = std::fs::remove_file(&p);
    }
}
