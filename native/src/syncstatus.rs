//! Whether a cloud folder's files are on this PC (Dropbox, OneDrive, iCloud Drive...), as File Explorer's Status column
//! says: Windows keeps it as shell properties for every folder an app syncs through its Cloud Files API ("sync roots").
//! Reading them never downloads a file, but asks the disk, so a thread does it: the rows on screen first, and again every
//! `TICK` while Looker is in front (a file finishing its upload changes nothing Looker's folder watch sees).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DELAYCREATION, IPropertyStore};
use windows::Win32::UI::Shell::{IShellItem, IShellItem2, SHCreateItemFromParsingName, SHCreateItemFromRelativeName};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, PostMessageW, WM_APP};
use windows::core::{GUID, HSTRING, Interface};

use crate::explorer::{norm, with_norm};

/// Posted to every window that shows statuses when any of them changed.
pub const WM_SYNC_STATUS: u32 = WM_APP + 59;

const TICK: Duration = Duration::from_secs(3);
/// How long the list of synced folders is used before it's read again (an app installed, a folder moved).
const ROOTS_FRESH: Duration = Duration::from_secs(60);
/// The most statuses kept; past it they start over.
const KEEP: usize = 100_000;

/// System.StorageProviderState.
const PKEY_STATE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xe77e90df_6271_4f5b_834f_2dd1f245dda4), pid: 3 };

/// In the order the Status column sorts them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Status {
    Error,
    Warning,
    Syncing,
    Pending,
    /// Downloads when it's opened.
    Online,
    Local,
    /// Told to stay on this PC.
    Kept,
    /// The sync app leaves it alone.
    Excluded,
    /// Not read yet: a grey ring holds the icon's place.
    Loading,
}

impl Status {
    /// `STORAGE_PROVIDER_STATE_*` (propkey.h).
    fn from_state(n: u32) -> Option<Status> {
        Some(match n {
            1 => Status::Online,
            2 => Status::Local,
            3 => Status::Kept,
            4 | 5 | 10 => Status::Pending,
            6 => Status::Syncing,
            7 => Status::Error,
            8 => Status::Warning,
            9 => Status::Excluded,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Error => "Sync error",
            Status::Warning => "Sync warning",
            Status::Syncing => "Syncing",
            Status::Pending => "Waiting to sync",
            Status::Online => "Available when online",
            Status::Local => "Available on this device",
            Status::Kept => "Always available on this device",
            Status::Excluded => "Not synced",
            Status::Loading => "Checking sync status",
        }
    }
}

/// An item's status as its row draws it.
#[derive(Clone, Copy)]
pub struct Shown {
    pub status: Status,
    /// When it was first read, taking the loading ring's place (None: the ring wasn't what showed before). A later
    /// change of status keeps this, so only the ring fades into an icon.
    pub since: Option<Instant>,
}

impl Shown {
    pub fn label(&self) -> &'static str {
        self.status.label()
    }
}

/// The folders apps sync, normalised, and when they were read.
fn roots<R>(f: impl FnOnce(&[String]) -> R) -> R {
    static ROOTS: RwLock<Option<(Instant, Vec<String>)>> = RwLock::new(None);
    if let Ok(r) = ROOTS.read() {
        if let Some((_, v)) = r.as_ref().filter(|(at, _)| at.elapsed() < ROOTS_FRESH) {
            return f(v);
        }
    }
    let v = read_roots();
    let out = f(&v);
    if let Ok(mut w) = ROOTS.write() {
        *w = Some((Instant::now(), v));
    }
    out
}

/// `HKLM\...\SyncRootManager\<app!user!account>\UserSyncRoots`: a value per user, the folder's path.
fn read_roots() -> Vec<String> {
    use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW};
    use windows::core::PWSTR;
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(KEY), Some(0), KEY_READ, &mut key).is_err() {
            return out;
        }
        for i in 0.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let id = String::from_utf16_lossy(&buf[..len as usize]);
            let mut users = HKEY::default();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(format!(r"{KEY}\{id}\UserSyncRoots")), Some(0), KEY_READ, &mut users).is_err() {
                continue;
            }
            for j in 0.. {
                let mut name = [0u16; 256];
                let mut name_len = name.len() as u32;
                let mut data = [0u16; 1024];
                let mut size = (data.len() * 2) as u32;
                if RegEnumValueW(users, j, Some(PWSTR(name.as_mut_ptr())), &mut name_len, None, None, Some(data.as_mut_ptr() as *mut u8), Some(&mut size)).is_err() {
                    break;
                }
                let data = &data[..(size as usize / 2).min(data.len())];
                let path = String::from_utf16_lossy(&data[..data.iter().position(|&c| c == 0).unwrap_or(data.len())]);
                if !path.is_empty() {
                    out.push(norm(Path::new(&path)));
                }
            }
            let _ = RegCloseKey(users);
        }
        let _ = RegCloseKey(key);
    }
    out.sort();
    out.dedup();
    out
}

/// `key` (normalised) is `root` or inside it.
fn inside(key: &str, root: &str) -> bool {
    key.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with(['\\', '/']))
}

/// In a folder an app syncs (or that folder itself): its items have a status.
pub fn synced(p: &Path) -> bool {
    with_norm(p, |k| roots(|r| r.iter().any(|root| inside(k, root))))
}

/// Any app syncs a folder on this PC.
pub fn any() -> bool {
    roots(|r| !r.is_empty())
}

#[derive(Default)]
struct Shared {
    /// And when each was first read. None: asked, and it has none.
    known: HashMap<String, (Option<Status>, Instant)>,
    /// The rows on screen, by window and pane.
    shown: HashMap<(isize, u64), Vec<PathBuf>>,
    /// The rows a sort by status needs, each read once.
    rest: VecDeque<PathBuf>,
    /// Something new to read: don't wait for the tick.
    kick: bool,
}

fn shared() -> &'static (Mutex<Shared>, Condvar) {
    static S: OnceLock<(Mutex<Shared>, Condvar)> = OnceLock::new();
    S.get_or_init(|| {
        std::thread::Builder::new().name("sync-status".into()).spawn(work).ok();
        Default::default()
    })
}

/// What's known of an item now (`Loading` until it's read); `cloud`: its attributes already say it's online only.
pub fn of(p: &Path, cloud: bool) -> Option<Shown> {
    let s = shared().0.lock().ok()?;
    match with_norm(p, |k| s.known.get(k).copied()) {
        Some((status, since)) => status.map(|status| Shown { status, since: (!cloud).then_some(since) }),
        None => Some(Shown { status: if cloud { Status::Online } else { Status::Loading }, since: None }),
    }
}

/// The items a pane shows now, whose statuses are read and kept up to date (none: it stops).
pub fn show(hwnd: isize, pane: u64, rows: Vec<PathBuf>) {
    let (m, cv) = shared();
    let Ok(mut s) = m.lock() else { return };
    if rows.is_empty() {
        s.shown.remove(&(hwnd, pane));
    } else if s.shown.get(&(hwnd, pane)) != Some(&rows) {
        s.shown.insert((hwnd, pane), rows);
        s.kick = true;
        cv.notify_one();
    }
}

/// Reads the statuses nobody has yet, for a sort by them.
pub fn ask(rows: impl Iterator<Item = PathBuf>) {
    let (m, cv) = shared();
    let Ok(mut s) = m.lock() else { return };
    let queued: HashSet<PathBuf> = s.rest.iter().cloned().collect();
    let new: Vec<PathBuf> = rows.filter(|p| !queued.contains(p) && with_norm(p, |k| !s.known.contains_key(k))).collect();
    if !new.is_empty() {
        s.rest.extend(new);
        s.kick = true;
        cv.notify_one();
    }
}

/// Windows still open and not minimised, with one of them in front.
fn watched(s: &mut Shared) -> bool {
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    s.shown.retain(|(h, _), _| unsafe { IsWindow(Some(HWND(*h as _))) }.as_bool());
    s.shown.keys().any(|(h, _)| *h == front)
}

fn work() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let (m, cv) = shared();
    let mut folders = Folders::new();
    loop {
        let batch: Vec<PathBuf> = {
            let Ok(mut s) = m.lock() else { return };
            while !s.kick && s.rest.is_empty() {
                // Nothing shown: asleep until something is.
                if s.shown.is_empty() {
                    let Ok(g) = cv.wait(s) else { return };
                    s = g;
                    continue;
                }
                let Ok((g, out)) = cv.wait_timeout(s, TICK) else { return };
                s = g;
                if out.timed_out() && watched(&mut s) {
                    break;
                }
            }
            s.kick = false;
            if s.known.len() > KEEP {
                s.known.clear();
            }
            let visible = |h: isize| unsafe { IsWindowVisible(HWND(h as _)).as_bool() && !IsIconic(HWND(h as _)).as_bool() };
            let mut batch: Vec<PathBuf> = s.shown.iter().filter(|((h, _), _)| visible(*h)).flat_map(|(_, v)| v.iter().cloned()).collect();
            // Those with nothing known first; then some of a sort's.
            batch.sort_by_key(|p| with_norm(p, |k| s.known.contains_key(k)));
            let n = s.rest.len().min(200);
            batch.extend(s.rest.drain(..n));
            batch
        };
        for chunk in batch.chunks(50) {
            let got: Vec<(String, Option<Status>)> = chunk.iter().map(|p| (norm(p), read(&mut folders, p))).collect();
            let Ok(mut s) = m.lock() else { return };
            let (mut changed, now) = (false, Instant::now());
            for (k, v) in got {
                let at = s.known.get(&k).map_or(now, |old| old.1);
                changed |= s.known.insert(k, (v, at)).is_none_or(|old| old.0 != v);
            }
            if changed {
                let windows: HashSet<isize> = s.shown.keys().map(|k| k.0).collect();
                drop(s);
                for h in windows {
                    unsafe {
                        let _ = PostMessageW(Some(HWND(h as _)), WM_SYNC_STATUS, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
    }
}

/// The folders read from last, as the shell knows them: an item is found within its folder ~15 times faster than by its path.
type Folders = HashMap<PathBuf, IShellItem>;

fn read(folders: &mut Folders, p: &Path) -> Option<Status> {
    let whole = |p: &Path| unsafe { SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None) };
    let within = |folders: &mut Folders| -> Option<IShellItem2> {
        let (dir, name) = (p.parent()?, p.file_name()?);
        if !folders.contains_key(dir) {
            if folders.len() >= 32 {
                folders.clear();
            }
            folders.insert(dir.to_path_buf(), whole(dir).ok()?);
        }
        unsafe { SHCreateItemFromRelativeName(&folders[dir], &HSTRING::from(name), None) }.ok()
    };
    let item = match within(folders) {
        Some(i) => i,
        // Moved or renamed since, or a sync folder itself.
        None => {
            p.parent().map(|d| folders.remove(d));
            whole(p).ok()?.cast::<IShellItem2>().ok()?
        }
    };
    unsafe {
        // The file itself stays shut (opening it would download it): the state comes from the sync app's side.
        let store: IPropertyStore = item.GetPropertyStore(GPS_DELAYCREATION).ok()?;
        let v = store.GetValue(&PKEY_STATE).ok()?;
        Status::from_state(u32::try_from(&v).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_a_root_not_beside_it() {
        assert!(inside(r"f:\my dropbox", r"f:\my dropbox"));
        assert!(inside(r"f:\my dropbox\a\b.jpg", r"f:\my dropbox"));
        assert!(!inside(r"f:\my dropbox 2\b.jpg", r"f:\my dropbox"));
        assert!(!inside(r"f:\", r"f:\my dropbox"));
    }

    /// `LOOKER_SYNC_DIR`: a synced folder; prints what's read of its items (and that none was downloaded).
    #[test]
    #[ignore]
    fn reads_a_synced_folder() {
        use std::os::windows::fs::MetadataExt;
        let dir = PathBuf::from(std::env::var("LOOKER_SYNC_DIR").unwrap());
        assert!(synced(&dir), "{:?}", read_roots());
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let mut n: HashMap<Option<Status>, usize> = HashMap::new();
        let files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).take(200).collect();
        let attrs = |p: &PathBuf| std::fs::symlink_metadata(p).unwrap().file_attributes();
        let before: Vec<u32> = files.iter().map(attrs).collect();
        let mut folders = Folders::new();
        let t = Instant::now();
        for p in &files {
            *n.entry(read(&mut folders, p)).or_default() += 1;
        }
        println!("{} items in {:?}: {n:?}", files.len(), t.elapsed());
        assert_eq!(before, files.iter().map(attrs).collect::<Vec<_>>());
    }
}
