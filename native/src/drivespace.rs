//! How full each drive is, for the space bars under the sidebar's Storage drives.
//!
//! Read on a thread (`GetDiskFreeSpaceExW` is quick on a fixed disk but a sleeping one or a card reader can take a
//! while), process-wide so every window shares one reading, and read again `FRESH` after the last one when a frame
//! asks: copying files fills a drive while the sidebar shows. Windows that asked are repainted when a figure changes.
//! Optical and network drives aren't read (a disc is always full; a share can hang on a host that's gone).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW};
use windows::core::HSTRING;

/// How long a reading stands before a frame asking for it reads the drives again.
const FRESH: Duration = Duration::from_secs(10);

const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

#[derive(Default)]
struct State {
    /// Each drive root's (free, total) bytes; None: not read (optical, network, not ready).
    space: HashMap<PathBuf, Option<(u64, u64)>>,
    /// The drives asked for since the last reading.
    wanted: Vec<PathBuf>,
    read_at: Option<Instant>,
    reading: bool,
    /// Windows to repaint when a figure changes.
    windows: Vec<isize>,
    /// Whether each drive root gets a bar (by its type: not optical or network).
    kinds: HashMap<PathBuf, bool>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// A drive's (free, total) bytes as last read, asking for a fresh reading when that's old. `hwnd` is repainted when
/// it comes in different.
pub fn get(root: &Path, hwnd: HWND) -> Option<(u64, u64)> {
    let mut guard = STATE.lock().ok()?;
    let st = guard.get_or_insert_with(State::default);
    let h = hwnd.0 as isize;
    if !st.windows.contains(&h) {
        st.windows.push(h);
    }
    if !st.wanted.iter().any(|w| w == root) {
        st.wanted.push(root.to_path_buf());
    }
    let known = st.space.get(root).copied();
    let stale = known.is_none() || st.read_at.is_none_or(|t| t.elapsed() >= FRESH);
    if stale && !st.reading {
        st.reading = true;
        let roots = st.wanted.clone();
        if std::thread::Builder::new().name("drive-space".into()).spawn(move || read(roots)).is_err() {
            st.reading = false;
        }
    }
    known.flatten()
}

/// Whether a drive gets a space bar: not an optical or network drive (`GetDriveTypeW` asks the mount manager, not
/// the disk; remembered per root). The row is laid out taller for it before its figures are in, so nothing moves.
pub fn has_bar(root: &Path) -> bool {
    let Ok(mut guard) = STATE.lock() else { return false };
    let st = guard.get_or_insert_with(State::default);
    *st.kinds.entry(root.to_path_buf()).or_insert_with(|| {
        let kind = unsafe { GetDriveTypeW(&HSTRING::from(root.as_os_str())) };
        kind != DRIVE_REMOTE && kind != DRIVE_CDROM
    })
}

/// The drives' figures read again now (F5): the next frame asking starts a reading.
pub fn refresh() {
    if let Ok(mut g) = STATE.lock()
        && let Some(st) = g.as_mut()
    {
        st.read_at = None;
        st.kinds.clear();
    }
}

/// A window closing: no more repaints for it.
pub fn forget(hwnd: HWND) {
    if let Ok(mut g) = STATE.lock()
        && let Some(st) = g.as_mut()
    {
        st.windows.retain(|&w| w != hwnd.0 as isize);
    }
}

fn read(roots: Vec<PathBuf>) {
    let got: Vec<(PathBuf, Option<(u64, u64)>)> = roots.into_iter().map(|r| {
        let s = space_of(&r);
        (r, s)
    }).collect();
    let Ok(mut g) = STATE.lock() else { return };
    let Some(st) = g.as_mut() else { return };
    let mut changed = false;
    for (r, s) in got {
        if st.space.get(&r) != Some(&s) {
            changed = true;
        }
        st.space.insert(r, s);
    }
    st.read_at = Some(Instant::now());
    st.reading = false;
    st.wanted.clear();
    if changed {
        for &w in &st.windows {
            unsafe {
                let _ = InvalidateRect(Some(HWND(w as _)), None, false);
            }
        }
    }
}

fn space_of(root: &Path) -> Option<(u64, u64)> {
    let h = HSTRING::from(root.as_os_str());
    let kind = unsafe { GetDriveTypeW(&h) };
    if kind == DRIVE_REMOTE || kind == DRIVE_CDROM {
        return None;
    }
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(&h, Some(&mut free), Some(&mut total), None) }.ok()?;
    (total > 0).then_some((free.min(total), total))
}

/// The bytes free where folder `dir` is.
pub fn free_at(dir: &Path) -> Option<u64> {
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// How full a drive is, as the bar's colour says it (blue, then yellow when there's not much left,
/// red when there's barely any): by the share left free, as Explorer's bar turns red under 10 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Fine,
    Low,
    Critical,
}

/// Under this share free the bar turns yellow.
const LOW: f64 = 0.20;
/// Under this share free, red.
const CRITICAL: f64 = 0.10;

pub fn level(free: u64, total: u64) -> Level {
    if total == 0 {
        return Level::Fine;
    }
    let left = free as f64 / total as f64;
    if left < CRITICAL {
        Level::Critical
    } else if left < LOW {
        Level::Low
    } else {
        Level::Fine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_by_share_left() {
        assert_eq!(level(500, 1000), Level::Fine);
        assert_eq!(level(200, 1000), Level::Fine);
        assert_eq!(level(199, 1000), Level::Low);
        assert_eq!(level(100, 1000), Level::Low);
        assert_eq!(level(99, 1000), Level::Critical);
        assert_eq!(level(0, 1000), Level::Critical);
        assert_eq!(level(0, 0), Level::Fine);
    }

    #[test]
    fn reads_the_system_drive() {
        let root = PathBuf::from(std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\");
        let (free, total) = space_of(&root).expect("system drive space");
        assert!(total > 0 && free <= total);
    }
}
