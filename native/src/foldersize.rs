//! Folder sizes for the explorer's Size column (3.1.14.0): each folder listed is walked on a
//! background thread (low CPU and I/O priority) and its files' sizes added up, everything inside included, hidden
//! and system files too (what the folder takes); junctions and symbolic links aren't followed (cloud folders are
//! reparse points too, and are walked: only names and sizes are read, nothing downloads). Every
//! drive but a disc is walked (one switch, Show folder sizes in Settings > Search index); a big folder on a hard drive
//! or a share can take minutes.
//!
//! Results are kept for a while (`FRESH`), so going back to a folder shows them at once, and handed to the window
//! that asked in batches (`WM_FOLDER_SIZES`, then `take`). An explorer pane asking again (another listing) drops
//! what it asked for before and wasn't started, and stops a walk it no longer wants.
//!
//! Kept current (3.1.61.0): each pane's listed folder is watched, whole tree (`ReadDirectoryChangesW`, one
//! `watch` thread per pane, up to `MAX_PARENTS` folders when a listing's folders sit in several), and a change
//! anywhere under one of the folders listed marks its size stale (and any size known for the folders above it)
//! and walks it again once the changes settle (`QUIET`, or `MAX_WAIT` into a steady stream), never sooner after
//! its last walk than `MIN_GAP` or `GAP_FACTOR` times that walk's length: a folder that takes 20 s to walk and
//! never stops changing (C:\Windows) is walked again every few minutes, not over and over.
//!
//! A click on a size (`recount`, 4.0.107.0) walks its folder at once: on a thread of its own, at normal priority, not behind
//! what's queued.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, ResetEvent, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, WaitForMultipleObjects,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{HSTRING, PCWSTR};

/// Posted to a window when sizes it asked for are ready: it calls `take`.
pub const WM_FOLDER_SIZES: u32 = WM_APP + 48;

/// How long a size is shown without walking the folder again (when nothing said it changed).
const FRESH: Duration = Duration::from_secs(120);
const WORKERS: usize = 2;
/// A changed folder is walked again once it's had no change for this long...
const QUIET: Duration = Duration::from_millis(600);
/// ...or this long into a stream of changes (a long copy shows its size growing).
const MAX_WAIT: Duration = Duration::from_secs(3);
/// And never sooner after its last walk than this, or `GAP_FACTOR` times as long as that walk took.
const MIN_GAP: Duration = Duration::from_millis(1500);
const GAP_FACTOR: u32 = 10;
/// The most folders one pane's listing has watched (a listing's folders sit in one, as a rule; a search's in
/// hundreds, which aren't watched).
const MAX_PARENTS: usize = 8;
/// How often a watch thread looks at what's due, with no change arriving.
const TICK_MS: u32 = 200;
const WATCH_BUFFER: usize = 64 * 1024;

/// Who asked: an explorer pane of a window (panes list on their own: one pane's listing mustn't drop another's).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Owner {
    pub hwnd: isize,
    pub pane: u64,
}

struct Job {
    owner: Owner,
    path: PathBuf,
    key: String,
}

struct Size {
    bytes: u64,
    /// When the walk finished, and how long it took.
    at: Instant,
    took: Duration,
    /// Something inside changed since.
    stale: bool,
}

/// A folder something changed inside, waiting to be walked again.
struct Dirty {
    owner: Owner,
    path: PathBuf,
    first: Instant,
    last: Instant,
}

/// A pane's watch: the folders its listed folders sit in, watched whole tree, and the listed folders by key.
struct Watch {
    owner: Owner,
    parents: Vec<String>,
    children: HashMap<String, PathBuf>,
    stop: Arc<AtomicBool>,
    /// It sees changes from now on. (Its folders are walked once it does: a change between a walk and that was missed.)
    armed: bool,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    cache: HashMap<String, Size>,
    /// Walks under way: who asked, the folder's key, its stop flag, and whether it was clicked (`recount`).
    running: Vec<(Owner, String, Arc<AtomicBool>, bool)>,
    workers: usize,
    /// Finished sizes per window, not yet taken, and whether a message is on its way.
    ready: HashMap<isize, (Vec<(PathBuf, u64)>, bool)>,
    /// Whether each drive's folders are walked, by letter ("C:"; a disc's aren't), looked up once (`forget_drives`).
    drives: HashMap<String, bool>,
    watches: Vec<Watch>,
    dirty: HashMap<String, Dirty>,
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
    with(|s| s.cache.get(&key(folder)).map(|c| c.bytes))
}

/// Whether `folder` is somewhere that's walked: any drive or share, but not a disc, `\\?\...` or a shell name.
fn walked(s: &mut State, folder: &Path) -> bool {
    let text = folder.to_string_lossy();
    if text.starts_with(r"\\") {
        return !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\");
    }
    let b = text.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return false;
    }
    let root = text[..2].to_ascii_uppercase();
    // Removable, fixed and network drives.
    *s.drives.entry(root.clone()).or_insert_with(|| matches!(unsafe { GetDriveTypeW(&HSTRING::from(format!("{root}\\"))) }, 2..=4))
}

/// Whether fixed drive `root` ("C:") is a spinning one: it has a seek penalty, or, when it doesn't say, takes no TRIM. One that
/// won't say either (some USB enclosures, virtual drives) counts as one.
pub fn spins(root: &str) -> bool {
    // No access asked for: enough for these queries, and needs no administrator.
    let h = unsafe { CreateFileW(&HSTRING::from(format!(r"\\.\{root}")), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) };
    let Ok(h) = h else { return true };
    let mut seek = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut trim = DEVICE_TRIM_DESCRIPTOR::default();
    let spins = if query(h, StorageDeviceSeekPenaltyProperty, &mut seek) {
        seek.IncursSeekPenalty
    } else {
        !(query(h, StorageDeviceTrimProperty, &mut trim) && trim.TrimEnabled)
    };
    unsafe {
        let _ = CloseHandle(h);
    }
    spins
}

/// Asks the drive behind `h` for property `id`, into `out` (its descriptor); false if it doesn't say.
fn query<T>(h: HANDLE, id: STORAGE_PROPERTY_ID, out: &mut T) -> bool {
    let q = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, ..Default::default() };
    let (size, mut got) = (size_of::<T>() as u32, 0u32);
    let ok = unsafe { DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q as *const _ as _), size_of_val(&q) as u32, Some(out as *mut T as _), size, Some(&mut got), None) };
    ok.is_ok() && got >= size
}

/// `owner` wants these folders' sizes (a listing's folders, in order): those not known fresh are queued, replacing
/// what it asked for before; walks it no longer wants stop; the folders they sit in are watched from now on (none:
/// its watch stops).
pub fn request(owner: Owner, folders: Vec<PathBuf>) {
    with(|s| {
        s.queue.retain(|j| j.owner != owner);
        let folders: Vec<PathBuf> = folders.into_iter().filter(|f| walked(s, f)).collect();
        let wanted: HashSet<String> = folders.iter().map(|f| key(f)).collect();
        for (o, k, stop, _) in &s.running {
            if *o == owner && !wanted.contains(k) {
                stop.store(true, Ordering::Relaxed);
            }
        }
        set_watch(s, owner, &folders);
        for f in folders {
            let k = key(&f);
            let fresh = s.cache.get(&k).is_some_and(|c| !c.stale && c.at.elapsed() < FRESH);
            // (Not one told to stop: gone from the folder and back before it noticed, nothing would walk it.)
            let walking = s.running.iter().any(|(o, rk, stop, _)| *o == owner && *rk == k && !stop.load(Ordering::Relaxed));
            if fresh || walking {
                continue;
            }
            s.dirty.remove(&k); // walked now
            s.queue.push_back(Job { owner, path: f, key: k });
        }
        spawn_workers(s);
    });
    WAKE.notify_all();
}

/// `owner`'s watch made to cover `folders`: kept as it is when they sit in the same folders as before (a re-list),
/// else stopped and a new one started.
fn set_watch(s: &mut State, owner: Owner, folders: &[PathBuf]) {
    let children: HashMap<String, PathBuf> = folders.iter().map(|f| (key(f), f.clone())).collect();
    let mut parents: Vec<(String, PathBuf)> = folders.iter().filter_map(|f| f.parent()).map(|p| (key(p), p.to_path_buf())).collect();
    parents.sort_by(|a, b| a.0.cmp(&b.0));
    parents.dedup_by(|a, b| a.0 == b.0);
    let watchable = !children.is_empty() && parents.len() <= MAX_PARENTS;
    let keys: Vec<String> = parents.iter().map(|p| p.0.clone()).collect();
    if let Some(w) = s.watches.iter_mut().find(|w| w.owner == owner)
        && watchable
        && w.parents == keys
    {
        w.children = children;
    } else {
        stop_watch(s, owner);
        if watchable {
            let stop = Arc::new(AtomicBool::new(false));
            let paths: Vec<PathBuf> = parents.into_iter().map(|p| p.1).collect();
            let st = stop.clone();
            if std::thread::Builder::new().name("folder-size-watch".into()).spawn(move || watch(owner, paths, st)).is_ok() {
                s.watches.push(Watch { owner, parents: keys, children, stop, armed: false });
            }
        }
    }
    // Changes waiting in folders no longer listed: their sizes stay stale (walked when next asked for).
    let listed: HashSet<&String> = s.watches.iter().flat_map(|w| w.children.keys()).collect();
    s.dirty.retain(|k, _| listed.contains(k));
}

fn stop_watch(s: &mut State, owner: Owner) {
    s.watches.retain(|w| {
        if w.owner == owner {
            w.stop.store(true, Ordering::Relaxed);
        }
        w.owner != owner
    });
}

fn spawn_workers(s: &mut State) {
    while s.workers < WORKERS && !s.queue.is_empty() {
        s.workers += 1;
        let _ = std::thread::Builder::new().name("folder-size".into()).spawn(worker);
    }
}

/// F5: the sizes under `folder` (and it) are walked again next time. They're kept meanwhile (stale), so the
/// Size column shows the old figures while they're added up again, not blanks.
pub fn refresh_under(folder: &Path) {
    let k = key(folder);
    let under = format!("{k}\\");
    with(|s| {
        for (c, size) in s.cache.iter_mut() {
            if c == &k || c.starts_with(&under) {
                size.stale = true;
            }
        }
    });
}

/// `folder`'s size was clicked in `owner`: it's walked again now, whatever is queued, and a slower walk of it already under way
/// stops. False when it isn't somewhere that's walked, or a click is seeing to it already.
pub fn recount(owner: Owner, folder: &Path) -> bool {
    let k = key(folder);
    let stop = Arc::new(AtomicBool::new(false));
    let start = with(|s| {
        if !walked(s, folder) {
            return false;
        }
        let mine = |o: &Owner, rk: &String| o.hwnd == owner.hwnd && *rk == k;
        if s.running.iter().any(|(o, rk, st, clicked)| *clicked && mine(o, rk) && !st.load(Ordering::Relaxed)) {
            return false;
        }
        for (_, _, st, _) in s.running.iter().filter(|r| mine(&r.0, &r.1)) {
            st.store(true, Ordering::Relaxed);
        }
        s.queue.retain(|j| !mine(&j.owner, &j.key));
        s.dirty.remove(&k);
        if let Some(c) = s.cache.get_mut(&k) {
            c.stale = true; // until it's done
        }
        s.running.push((owner, k.clone(), stop.clone(), true));
        true
    });
    if !start {
        return false;
    }
    let (job, st) = (Job { owner, path: folder.to_path_buf(), key: k }, stop.clone());
    let ok = std::thread::Builder::new().name("folder-size-now".into()).spawn(move || run(job, st)).is_ok();
    if !ok {
        with(|s| s.running.retain(|r| !Arc::ptr_eq(&r.2, &stop)));
    }
    ok
}

/// The folders with a size shown that are being added up again for `hwnd`, or queued to be (by `key_of`): the
/// Size column shines on them.
pub fn busy(hwnd: isize) -> HashSet<String> {
    with(|s| {
        let queued = s.queue.iter().filter(|j| j.owner.hwnd == hwnd).map(|j| &j.key);
        let walking = s.running.iter().filter(|r| r.0.hwnd == hwnd).map(|r| &r.1);
        queued.chain(walking).filter(|k| s.cache.contains_key(*k)).cloned().collect()
    })
}

/// Whether `folder`'s size would be worked out if asked for (it isn't on a disc).
pub fn walks(folder: &Path) -> bool {
    with(|s| walked(s, folder))
}

/// A drive came or went: a letter may be another drive's now.
pub fn forget_drives() {
    with(|s| s.drives.clear());
}

/// A folder as `busy` names it.
pub fn key_of(p: &Path) -> String {
    key(p)
}

/// The sizes ready for `hwnd` since it last took them.
pub fn take(hwnd: isize) -> Vec<(PathBuf, u64)> {
    with(|s| s.ready.remove(&hwnd).map(|(v, _)| v).unwrap_or_default())
}

/// A window closing, or Folder sizes turned off: nothing more for it, nothing of it watched.
pub fn forget_window(hwnd: isize) {
    with(|s| {
        s.queue.retain(|j| j.owner.hwnd != hwnd);
        s.ready.remove(&hwnd);
        for (o, _, stop, _) in &s.running {
            if o.hwnd == hwnd {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let owners: Vec<Owner> = s.watches.iter().map(|w| w.owner).filter(|o| o.hwnd == hwnd).collect();
        for o in owners {
            stop_watch(s, o);
        }
        s.dirty.retain(|_, d| d.owner.hwnd != hwnd);
    });
}

/// Something changed under `parent`'s `name` (the first part of the changed path), seen by `owner`'s watch: if
/// that's a folder it listed, its size (and any known above it) goes stale and it waits to be walked again.
fn note(s: &mut State, owner: Owner, parent: &Path, name: &str) {
    let k = key(&parent.join(name));
    let Some(path) = s.watches.iter().find(|w| w.owner == owner).and_then(|w| w.children.get(&k)).cloned() else { return };
    let mut up = Some(path.as_path());
    while let Some(p) = up {
        if let Some(c) = s.cache.get_mut(&key(p)) {
            c.stale = true;
        }
        up = p.parent();
    }
    let now = Instant::now();
    s.dirty.entry(k).and_modify(|d| d.last = now).or_insert(Dirty { owner, path, first: now, last: now });
}

/// Every folder of `owner`'s under `parent` changed (the notification buffer overflowed).
fn note_all(s: &mut State, owner: Owner, parent: &Path) {
    let pk = key(parent);
    let names: Vec<String> = s
        .watches
        .iter()
        .filter(|w| w.owner == owner)
        .flat_map(|w| w.children.values())
        .filter(|c| c.parent().is_some_and(|p| key(p) == pk))
        .filter_map(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    for n in names {
        note(s, owner, parent, &n);
    }
}

/// Whether a changed folder is due to be walked again: its changes settled, its last walk long enough ago, and no
/// walk of it under way (one that is may have read past the change: it's walked again after).
fn due(now: Instant, first: Instant, last: Instant, last_walk: Option<(Instant, Duration)>, running: bool) -> bool {
    if running {
        return false;
    }
    let settled = now.duration_since(last) >= QUIET || now.duration_since(first) >= MAX_WAIT;
    settled && last_walk.is_none_or(|(at, took)| now.duration_since(at) >= MIN_GAP.max(took * GAP_FACTOR))
}

/// Changed folders that are due go on the queue.
fn schedule(s: &mut State) {
    let now = Instant::now();
    let ready: Vec<String> = s
        .dirty
        .iter()
        .filter(|(k, d)| {
            let running = s.running.iter().any(|(_, rk, ..)| rk == *k);
            due(now, d.first, d.last, s.cache.get(*k).map(|c| (c.at, c.took)), running)
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in ready {
        let Some(d) = s.dirty.remove(&k) else { continue };
        if !s.queue.iter().any(|j| j.key == k) {
            s.queue.push_back(Job { owner: d.owner, path: d.path, key: k });
        }
    }
    spawn_workers(s);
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
                let next = s.queue.iter().position(|j| s.watches.iter().all(|w| w.owner != j.owner || w.armed));
                if let Some(j) = next.and_then(|i| s.queue.remove(i)) {
                    let stop = Arc::new(AtomicBool::new(false));
                    s.running.push((j.owner, j.key.clone(), stop.clone(), false));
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
        run(job, stop);
    }
}

/// Walks `job`'s folder, keeps its size, and tells the window.
fn run(job: Job, stop: Arc<AtomicBool>) {
    let started = Instant::now();
    let size = walk(&job.path, &stop);
    let hwnd = job.owner.hwnd;
    let post = with(|s| {
        s.running.retain(|(o, k, st, _)| !(*o == job.owner && *k == job.key && Arc::ptr_eq(st, &stop)));
        let Some(n) = size else { return false };
        // A change seen while it walked: still stale (walked again once due).
        let stale = s.dirty.contains_key(&job.key);
        s.cache.insert(job.key.clone(), Size { bytes: n, at: Instant::now(), took: started.elapsed(), stale });
        let r = s.ready.entry(hwnd).or_default();
        r.0.push((job.path.clone(), n));
        !std::mem::replace(&mut r.1, true)
    });
    if post {
        // A short wait so a run of small folders arrives as one batch.
        std::thread::sleep(Duration::from_millis(60));
        with(|s| {
            if let Some(r) = s.ready.get_mut(&hwnd) {
                r.1 = false;
            }
        });
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), WM_FOLDER_SIZES, WPARAM(0), LPARAM(0));
        }
    }
}

/// One watched folder: its handle, the event its read signals, and the read's buffer (the read writes into it
/// until it completes or is cancelled, so neither moves: both boxed).
struct WatchedDir {
    path: PathBuf,
    h: HANDLE,
    ov: Box<OVERLAPPED>,
    buf: Box<[u64]>,
    reading: bool,
}

impl WatchedDir {
    fn read(&mut self) -> bool {
        unsafe {
            let _ = ResetEvent(self.ov.hEvent);
            self.reading = ReadDirectoryChangesW(
                self.h,
                self.buf.as_mut_ptr() as *mut _,
                (self.buf.len() * 8) as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE,
                None,
                Some(&mut *self.ov),
                None,
            )
            .is_ok();
        }
        self.reading
    }
}

/// `owner`'s watch thread: notes changes under `parents` and queues the folders that are due, until stopped.
fn watch(owner: Owner, parents: Vec<PathBuf>, stop: Arc<AtomicBool>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    let mut dirs: Vec<WatchedDir> = Vec::new();
    for path in parents {
        let h = unsafe {
            CreateFileW(
                &HSTRING::from(path.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        let Ok(h) = h else { continue };
        let Ok(ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            unsafe {
                let _ = CloseHandle(h);
            }
            continue;
        };
        let mut d = WatchedDir { path, h, ov: Box::new(OVERLAPPED { hEvent: ev, ..Default::default() }), buf: vec![0u64; WATCH_BUFFER / 8].into_boxed_slice(), reading: false };
        d.read();
        dirs.push(d);
    }
    with(|s| {
        if let Some(w) = s.watches.iter_mut().find(|w| Arc::ptr_eq(&w.stop, &stop)) {
            w.armed = true;
        }
        spawn_workers(s);
    });
    WAKE.notify_all();
    while !stop.load(Ordering::Relaxed) {
        let live: Vec<usize> = (0..dirs.len()).filter(|&i| dirs[i].reading).collect();
        if live.is_empty() {
            break;
        }
        let events: Vec<HANDLE> = live.iter().map(|&i| dirs[i].ov.hEvent).collect();
        let r = unsafe { WaitForMultipleObjects(&events, false, TICK_MS) }.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if r < live.len() {
            let d = &mut dirs[live[r]];
            let mut got = 0u32;
            if unsafe { GetOverlappedResult(d.h, &*d.ov, &mut got, false) }.is_err() {
                d.reading = false; // the folder went, or the drive did
            } else {
                let names = if got == 0 { None } else { Some(changed_names(&d.buf, got as usize)) };
                let parent = d.path.clone();
                d.read();
                with(|s| match names {
                    None => note_all(s, owner, &parent),
                    Some(names) => {
                        for n in names {
                            note(s, owner, &parent, &n);
                        }
                    }
                });
            }
        }
        with(schedule);
        WAKE.notify_all();
    }
    for d in &mut dirs {
        unsafe {
            if d.reading {
                let _ = CancelIoEx(d.h, Some(&*d.ov));
                let mut got = 0u32;
                let _ = GetOverlappedResult(d.h, &*d.ov, &mut got, true);
            }
            let _ = CloseHandle(d.h);
            let _ = CloseHandle(d.ov.hEvent);
        }
    }
}

/// The first part of each path in a filled notification buffer (`FILE_NOTIFY_INFORMATION`s), each once.
fn changed_names(buf: &[u64], got: usize) -> Vec<String> {
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got.min(buf.len() * 8)) };
    let mut names: Vec<String> = Vec::new();
    let mut at = 0usize;
    while at + 12 <= bytes.len() {
        let next = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
        let Some(raw) = bytes.get(at + 12..at + 12 + len) else { break };
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let end = units.iter().position(|&c| c == b'\\' as u16).unwrap_or(units.len());
        let first = String::from_utf16_lossy(&units[..end]);
        if !first.is_empty() && !names.contains(&first) {
            names.push(first);
        }
        if next == 0 {
            break;
        }
        at += next;
    }
    names
}

/// What's in a folder, everything under it included.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Tally {
    pub bytes: u64,
    pub files: u64,
    pub folders: u64,
}

/// The bytes in `root` and everything under it, links not followed; None if stopped.
pub fn walk(root: &Path, stop: &AtomicBool) -> Option<u64> {
    tally(root, stop).map(|t| t.bytes)
}

/// `walk`, counting the files and folders too.
pub fn tally(root: &Path, stop: &AtomicBool) -> Option<Tally> {
    const MOUNT_POINT: u32 = 0xA000_0003;
    const SYMLINK: u32 = 0xA000_000C;
    let mut total = Tally::default();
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
                    total.folders += 1;
                    if !link {
                        stack.push(dir.join(String::from_utf16_lossy(name)));
                    }
                } else {
                    total.files += 1;
                    // (A link's target isn't in this folder.)
                    if !link {
                        total.bytes += ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64;
                    }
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
        assert_eq!(tally(&dir, &AtomicBool::new(false)), Some(Tally { bytes: 1239, files: 3, folders: 2 }));
        assert_eq!(walk(&dir, &AtomicBool::new(true)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn walks_all_but_discs() {
        let mut s = State::default();
        s.drives.insert("Q:".into(), true);
        s.drives.insert("T:".into(), false);
        let mut walks = |p: &str| walked(&mut s, Path::new(p));
        assert!(walks(r"q:\a") && walks(r"\\nas\films"));
        assert!(!walks(r"T:\") && !walks(r"\\?\C:\a") && !walks("shell:Downloads"));
    }

    #[test]
    fn waits_for_changes_to_settle() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // Never walked: due once quiet, or MAX_WAIT into a stream.
        assert!(!due(ms(300), ms(0), ms(0), None, false));
        assert!(due(ms(600), ms(0), ms(0), None, false));
        assert!(!due(ms(2900), ms(0), ms(2800), None, false));
        assert!(due(ms(3000), ms(0), ms(2900), None, false));
        // Not while it's walked.
        assert!(!due(ms(5000), ms(0), ms(0), None, true));
        // Walked at 1000 in 50 ms: MIN_GAP (1.5 s) holds it till 2500.
        let quick = Some((ms(1000), Duration::from_millis(50)));
        assert!(!due(ms(2400), ms(1200), ms(1200), quick, false));
        assert!(due(ms(2500), ms(1200), ms(1200), quick, false));
        // Walked at 1000 in 2 s: ten times that, till 21000.
        let slow = Some((ms(1000), Duration::from_secs(2)));
        assert!(!due(ms(20_000), ms(1200), ms(1200), slow, false));
        assert!(due(ms(21_000), ms(1200), ms(1200), slow, false));
    }

    #[test]
    fn reads_notification_names() {
        // Two records: "a\x.txt" then "b", each once; "a\y" again adds nothing.
        let mut bytes: Vec<u8> = Vec::new();
        let records = ["a\\x.txt", "b", "a\\y"];
        for (i, name) in records.iter().enumerate() {
            let units: Vec<u16> = name.encode_utf16().collect();
            let len = units.len() * 2;
            let size = (12 + len).next_multiple_of(4);
            let next = if i + 1 == records.len() { 0 } else { size as u32 };
            bytes.extend(next.to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend((len as u32).to_le_bytes());
            bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
            bytes.resize(bytes.len().next_multiple_of(4), 0);
        }
        let got = bytes.len();
        let mut buf = vec![0u64; got.div_ceil(8)];
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_mut_ptr() as *mut u8, got) };
        assert_eq!(changed_names(&buf, got), vec!["a".to_string(), "b".to_string()]);
    }

    /// A clicked size is walked again though it's fresh, and nothing told of the change; a click too many does nothing.
    #[test]
    fn a_clicked_size_is_counted_again() {
        let dir = std::env::temp_dir().join(format!("looker-foldersize-click-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a").join("one.bin"), vec![0u8; 100]).unwrap();
        let owner = Owner { hwnd: 0, pane: 0xC1_1C_4D };
        let k = key(&dir);
        with(|s| s.cache.insert(k.clone(), Size { bytes: 7, at: Instant::now(), took: Duration::from_secs(60), stale: false }));
        assert!(recount(owner, &dir));
        let until = Instant::now() + Duration::from_secs(10);
        while cached(&dir) != Some(100) || with(|s| s.running.iter().any(|r| r.1 == k)) {
            assert!(Instant::now() < until, "stayed {:?}", cached(&dir));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(with(|s| !s.cache[&k].stale));
        // One under way from a click: left to it. One the listing asked for: stopped, and this one instead.
        let (slow, clicked) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        with(|s| s.running.push((owner, k.clone(), clicked.clone(), true)));
        assert!(!recount(owner, &dir) && !clicked.load(Ordering::Relaxed));
        with(|s| {
            s.running.retain(|r| r.1 != k);
            s.running.push((owner, k.clone(), slow.clone(), false));
        });
        assert!(recount(owner, &dir) && slow.load(Ordering::Relaxed));
        assert!(!recount(owner, Path::new("shell:Downloads")));
        with(|s| s.running.retain(|r| !Arc::ptr_eq(&r.2, &slow)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End to end: a folder's size known, a file written deep inside it, and the size follows by itself.
    #[test]
    fn follows_changes_inside() {
        let dir = std::env::temp_dir().join(format!("looker-foldersize-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::create_dir_all(dir.join("c")).unwrap();
        std::fs::write(dir.join("a").join("one.bin"), vec![0u8; 100]).unwrap();
        let owner = Owner { hwnd: 0, pane: 0xF0_1D_E5 };
        let (a, c) = (dir.join("a"), dir.join("c"));
        request(owner, vec![a.clone(), c.clone()]);
        let wait_for = |p: &Path, n: u64| {
            let until = Instant::now() + Duration::from_secs(10);
            while cached(p) != Some(n) {
                assert!(Instant::now() < until, "{} stayed {:?}, not {n}", p.display(), cached(p));
                std::thread::sleep(Duration::from_millis(25));
            }
        };
        wait_for(&a, 100);
        wait_for(&c, 0);
        std::fs::write(dir.join("a").join("b").join("two.bin"), vec![0u8; 23]).unwrap();
        wait_for(&a, 123);
        assert_eq!(cached(&c), Some(0));
        // A re-list asking for the same folders keeps the watch.
        request(owner, vec![a.clone(), c.clone()]);
        std::thread::sleep(MIN_GAP);
        std::fs::remove_file(dir.join("a").join("one.bin")).unwrap();
        wait_for(&a, 23);
        request(owner, Vec::new());
        assert!(with(|s| !s.watches.iter().any(|w| w.owner == owner)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
