//! Folder sizes for the explorer's Size column (Looker Pro, 3.1.14.0): each folder listed is walked on a
//! background thread (low CPU and I/O priority) and its files' sizes added up, everything inside included, hidden
//! and system files too (what the folder takes); junctions and symbolic links aren't followed (cloud folders are
//! reparse points too, and are walked: only names and sizes are read, nothing downloads). Local drives only: a
//! network folder would mean minutes of SMB round trips.
//!
//! Results are kept for a while (`FRESH`), so going back to a folder shows them at once, and handed to the window
//! that asked in batches (`WM_FOLDER_SIZES`, then `take`). A window asking again (another listing) drops what it
//! asked for before and wasn't started, and stops a walk it no longer wants.

use std::collections::{HashMap, VecDeque};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::PCWSTR;

/// Posted to a window when sizes it asked for are ready: it calls `take`.
pub const WM_FOLDER_SIZES: u32 = WM_APP + 48;

/// How long a size is shown without walking the folder again.
const FRESH: Duration = Duration::from_secs(120);
const WORKERS: usize = 2;

struct Job {
    hwnd: isize,
    path: PathBuf,
    key: String,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    cache: HashMap<String, (u64, Instant)>,
    /// Walks under way: the window, the folder's key, and its stop flag.
    running: Vec<(isize, String, Arc<AtomicBool>)>,
    workers: usize,
    /// Finished sizes per window, not yet taken, and whether a message is on its way.
    ready: HashMap<isize, (Vec<(PathBuf, u64)>, bool)>,
    /// Drive roots' types ("C:" -> local or not), looked up once.
    local: HashMap<String, bool>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// The size worked out for `folder`, if there is one (fresh or not: an old one still beats a blank cell while
/// it's walked again).
pub fn cached(folder: &Path) -> Option<u64> {
    with(|s| s.cache.get(&key(folder)).map(|(n, _)| *n))
}

/// Whether `folder` is on a local drive (fixed or removable), the only kind walked.
fn is_local(s: &mut State, folder: &Path) -> bool {
    let text = folder.to_string_lossy();
    let b = text.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return false; // \\server\share, \\?\..., shell names
    }
    let root = text[..2].to_ascii_uppercase();
    *s.local.entry(root.clone()).or_insert_with(|| {
        let w: Vec<u16> = format!("{root}\\").encode_utf16().chain([0]).collect();
        let t = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        t == 2 || t == 3 // DRIVE_REMOVABLE, DRIVE_FIXED
    })
}

/// `hwnd` wants these folders' sizes (a listing's folders, in order): those not known fresh are queued, replacing
/// what it asked for before; walks it no longer wants stop.
pub fn request(hwnd: isize, folders: Vec<PathBuf>) {
    with(|s| {
        s.queue.retain(|j| j.hwnd != hwnd);
        let wanted: std::collections::HashSet<String> = folders.iter().map(|f| key(f)).collect();
        for (h, k, stop) in &s.running {
            if *h == hwnd && !wanted.contains(k) {
                stop.store(true, Ordering::Relaxed);
            }
        }
        for f in folders {
            let k = key(&f);
            let fresh = s.cache.get(&k).is_some_and(|(_, at)| at.elapsed() < FRESH);
            let walking = s.running.iter().any(|(h, rk, _)| *h == hwnd && *rk == k);
            if fresh || walking || !is_local(s, &f) {
                continue;
            }
            s.queue.push_back(Job { hwnd, path: f, key: k });
        }
        while s.workers < WORKERS && !s.queue.is_empty() {
            s.workers += 1;
            let _ = std::thread::Builder::new().name("folder-size".into()).spawn(worker);
        }
    });
    WAKE.notify_all();
}

/// F5: the sizes under `folder` (and it) are walked again next time.
pub fn forget_under(folder: &Path) {
    let k = key(folder);
    with(|s| s.cache.retain(|c, _| !(c == &k || c.starts_with(&format!("{k}\\")))));
}

/// The sizes ready for `hwnd` since it last took them.
pub fn take(hwnd: isize) -> Vec<(PathBuf, u64)> {
    with(|s| s.ready.remove(&hwnd).map(|(v, _)| v).unwrap_or_default())
}

/// A window closing: nothing more for it.
pub fn forget_window(hwnd: isize) {
    with(|s| {
        s.queue.retain(|j| j.hwnd != hwnd);
        s.ready.remove(&hwnd);
        for (h, _, stop) in &s.running {
            if *h == hwnd {
                stop.store(true, Ordering::Relaxed);
            }
        }
    });
}

fn worker() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    loop {
        let job = {
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let s = g.get_or_insert_with(State::default);
                if let Some(j) = s.queue.pop_front() {
                    let stop = Arc::new(AtomicBool::new(false));
                    s.running.push((j.hwnd, j.key.clone(), stop.clone()));
                    break Some((j, stop));
                }
                let now = Instant::now();
                if now >= deadline {
                    s.workers -= 1;
                    break None;
                }
                g = WAKE.wait_timeout(g, deadline - now).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
            }
        };
        let Some((job, stop)) = job else { return };
        let size = walk(&job.path, &stop);
        let post = with(|s| {
            s.running.retain(|(h, k, st)| !(*h == job.hwnd && *k == job.key && Arc::ptr_eq(st, &stop)));
            let Some(n) = size else { return false };
            s.cache.insert(job.key.clone(), (n, Instant::now()));
            let r = s.ready.entry(job.hwnd).or_default();
            r.0.push((job.path.clone(), n));
            !std::mem::replace(&mut r.1, true)
        });
        if post {
            // A short wait so a run of small folders arrives as one batch.
            std::thread::sleep(Duration::from_millis(60));
            with(|s| {
                if let Some(r) = s.ready.get_mut(&job.hwnd) {
                    r.1 = false;
                }
            });
            unsafe {
                let _ = PostMessageW(Some(HWND(job.hwnd as _)), WM_FOLDER_SIZES, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// The bytes in `root` and everything under it, links not followed; None if stopped.
pub fn walk(root: &Path, stop: &AtomicBool) -> Option<u64> {
    const MOUNT_POINT: u32 = 0xA000_0003;
    const SYMLINK: u32 = 0xA000_000C;
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let pattern: Vec<u16> = dir.join("*").as_os_str().encode_wide().chain([0]).collect();
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = (unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut fd as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) }) else {
            continue;
        };
        loop {
            let name_len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            let name = &fd.cFileName[..name_len];
            let dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !dot {
                let attrs = fd.dwFileAttributes;
                let link = attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && matches!(fd.dwReserved0, MOUNT_POINT | SYMLINK);
                if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                    if !link {
                        stack.push(dir.join(String::from_utf16_lossy(name)));
                    }
                } else if !link {
                    total += ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64;
                }
            }
            if unsafe { FindNextFileW(h, &mut fd) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = FindClose(h);
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_a_tree() {
        let dir = std::env::temp_dir().join(format!("looker-foldersize-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::write(dir.join("one.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("a").join("two.bin"), vec![0u8; 234]).unwrap();
        std::fs::write(dir.join("a").join("b").join("three.bin"), vec![0u8; 5]).unwrap();
        assert_eq!(walk(&dir, &AtomicBool::new(false)), Some(1239));
        assert_eq!(walk(&dir.join("a"), &AtomicBool::new(false)), Some(239));
        assert_eq!(walk(&dir, &AtomicBool::new(true)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
