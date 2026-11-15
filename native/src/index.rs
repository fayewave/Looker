//! Looker's own index of every file name on the local drives, for instant search when the search app isn't running
//! (`search.rs` asks the search app, then this, then walks). No administrator rights: the master file table that
//! the search app reads needs a raw volume handle, which only admins get, so this is built by walking each drive once in
//! the background (threads in background mode: low CPU and I/O priority, so a game doesn't notice), then kept
//! current from Windows' change notifications on each drive (`ReadDirectoryChangesW` on its root, whole tree), which
//! any app may ask for. A notification buffer that overflows (a huge burst) re-walks that drive.
//!
//! Per item: its parent, its name in one shared UTF-8 arena, and a few flags (folder, hidden, system, gone): about
//! 12 bytes plus the name. Sizes and dates aren't kept: a search reads them for its matches only.

use std::collections::{HashMap, VecDeque};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDriveTypeW, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::core::HSTRING;

use crate::search::{CAP, Query};

const DIR: u16 = 1;
const HIDDEN: u16 = 2;
const SYSTEM: u16 = 4;
const GONE: u16 = 8;

#[derive(Clone, Copy)]
struct Entry {
    parent: u32,
    name: u32,
    len: u16,
    flags: u16,
}

/// One drive's items. Entry 0 is the drive's root (no name).
pub struct Volume {
    pub root: PathBuf,
    entries: Vec<Entry>,
    names: Vec<u8>,
    /// Each folder's items, for finding a path's entry (notifications name paths).
    children: HashMap<u32, Vec<u32>>,
    /// Built (a search may use it).
    ready: bool,
    /// The index was switched off: its watcher stops at the next change.
    dead: bool,
}

impl Volume {
    fn new(root: PathBuf) -> Volume {
        Volume { root, entries: vec![Entry { parent: 0, name: 0, len: 0, flags: DIR }], names: Vec::new(), children: HashMap::new(), ready: false, dead: false }
    }

    fn name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        std::str::from_utf8(&self.names[e.name as usize..e.name as usize + e.len as usize]).unwrap_or("")
    }

    fn add(&mut self, parent: u32, name: &str, flags: u16) -> u32 {
        let id = self.entries.len() as u32;
        let len = name.len().min(u16::MAX as usize);
        let off = self.names.len() as u32;
        self.names.extend_from_slice(&name.as_bytes()[..len]);
        self.entries.push(Entry { parent, name: off, len: len as u16, flags });
        self.children.entry(parent).or_default().push(id);
        id
    }

    /// The live child of folder `dir` named `name` (case doesn't matter, as on Windows).
    fn child(&self, dir: u32, name: &str) -> Option<u32> {
        self.children.get(&dir)?.iter().copied().find(|&c| self.entries[c as usize].flags & GONE == 0 && self.name(c).eq_ignore_ascii_case(name) || {
            let n = self.name(c);
            !n.is_ascii() && n.to_lowercase() == name.to_lowercase() && self.entries[c as usize].flags & GONE == 0
        })
    }

    /// The entry for a path relative to the root (`a\b\c`).
    fn find(&self, rel: &str) -> Option<u32> {
        let mut at = 0u32;
        for part in rel.split('\\').filter(|p| !p.is_empty()) {
            at = self.child(at, part)?;
        }
        Some(at)
    }

    fn path(&self, mut i: u32) -> PathBuf {
        let mut parts = Vec::new();
        while i != 0 {
            parts.push(self.name(i));
            i = self.entries[i as usize].parent;
        }
        let mut p = self.root.clone();
        for part in parts.iter().rev() {
            p.push(part);
        }
        p
    }

    /// Item `i` and every folder above it are still there, and (with Hidden files off) none is hidden.
    fn shown(&self, mut i: u32, root_of_search: u32) -> Option<bool> {
        let mut under = root_of_search == 0;
        loop {
            let e = &self.entries[i as usize];
            if e.flags & GONE != 0 {
                return None;
            }
            let attrs = if e.flags & HIDDEN != 0 { 2 } else { 0 } | if e.flags & SYSTEM != 0 { 4 } else { 0 };
            if i != 0 && crate::explorer::left_out(attrs) {
                return None;
            }
            if i == root_of_search {
                under = true;
            }
            if i == 0 {
                return Some(under);
            }
            i = e.parent;
        }
    }

    fn mark_gone(&mut self, i: u32) {
        if i != 0 {
            self.entries[i as usize].flags |= GONE;
        }
    }

    fn rename(&mut self, i: u32, parent: u32, name: &str) {
        let old_parent = self.entries[i as usize].parent;
        if let Some(c) = self.children.get_mut(&old_parent) {
            c.retain(|&x| x != i);
        }
        let len = name.len().min(u16::MAX as usize);
        let off = self.names.len() as u32;
        self.names.extend_from_slice(&name.as_bytes()[..len]);
        let e = &mut self.entries[i as usize];
        e.parent = parent;
        e.name = off;
        e.len = len as u16;
        self.children.entry(parent).or_default().push(i);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Bytes held (entries, names, the folders' item lists).
    pub fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + self.names.capacity() + self.children.values().map(|v| v.capacity() * 4 + 48).sum::<usize>()
    }
}

/// Every indexed drive.
static VOLUMES: OnceLock<RwLock<Vec<Arc<RwLock<Volume>>>>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
/// Settings > General > Search index.
static ENABLED: AtomicBool = AtomicBool::new(true);

/// The Search index setting: off drops the index now (its memory goes; searches walk), on lets it be built again.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        let vols: Vec<_> = volumes().write().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
        for v in vols {
            if let Ok(mut v) = v.write() {
                let root = v.root.clone();
                *v = Volume::new(root);
                v.dead = true;
            }
        }
        STARTED.store(false, Ordering::Relaxed);
    }
}

/// Bytes the index holds now.
pub fn bytes() -> usize {
    volumes().read().map(|v| v.iter().map(|v| v.read().map_or(0, |v| v.bytes())).sum()).unwrap_or(0)
}

fn volumes() -> &'static RwLock<Vec<Arc<RwLock<Volume>>>> {
    VOLUMES.get_or_init(|| RwLock::new(Vec::new()))
}

fn background() {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// The local fixed drives (not removable, optical or network ones).
fn local_drives() -> Vec<PathBuf> {
    crate::explorer::drives_labelled(false)
        .into_iter()
        .map(|d| d.path)
        .filter(|p| unsafe { GetDriveTypeW(&HSTRING::from(p.as_os_str())) } == 3 // DRIVE_FIXED
        )
        .collect()
}

/// Starts indexing every local drive (once per run), each watched for changes from before its walk starts.
pub fn ensure_started() {
    if !ENABLED.load(Ordering::Relaxed) || std::env::var_os("LOOKER_NO_INDEX").is_some() || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("index".into()).spawn(|| {
        background();
        // Every drive listed first (so progress counts them all), each watched from before its walk.
        let vols: Vec<_> = local_drives().into_iter().map(|root| Arc::new(RwLock::new(Volume::new(root)))).collect();
        volumes().write().unwrap().extend(vols.iter().cloned());
        for vol in vols {
            let w = vol.clone();
            let _ = std::thread::Builder::new().name("index-watch".into()).spawn(move || watch(&w));
            build(&vol);
            if !ENABLED.load(Ordering::Relaxed) {
                break;
            }
        }
    });
}

/// Walks `vol`'s drive into it, on a few background-mode threads, and marks it ready. A rebuild walks into a fresh
/// volume and swaps it in.
fn build(vol: &Arc<RwLock<Volume>>) {
    let t = std::time::Instant::now();
    let root = vol.read().unwrap().root.clone();
    let fresh = Arc::new(Mutex::new(Volume::new(root.clone())));
    let queue: Mutex<VecDeque<(u32, PathBuf)>> = Mutex::new([(0u32, root.clone())].into_iter().collect());
    let wake = Condvar::new();
    let busy = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 6);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                background();
                loop {
                    let (id, dir) = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if let Some(job) = q.pop_front() {
                                busy.fetch_add(1, Ordering::Relaxed);
                                break job;
                            }
                            if busy.load(Ordering::Relaxed) == 0 {
                                wake.notify_all();
                                return;
                            }
                            q = wake.wait_timeout(q, std::time::Duration::from_millis(50)).unwrap().0;
                        }
                    };
                    let mut items = Vec::new();
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for e in rd.flatten() {
                            let Ok(md) = e.metadata() else { continue };
                            let a = md.file_attributes();
                            let link = e.file_type().is_ok_and(|t| t.is_symlink());
                            let flags = if md.is_dir() { DIR } else { 0 } | if a & 2 != 0 { HIDDEN } else { 0 } | if a & 4 != 0 { SYSTEM } else { 0 };
                            items.push((e.file_name().to_string_lossy().into_owned(), flags, md.is_dir() && !link, e.path()));
                        }
                    }
                    let mut subdirs = Vec::new();
                    {
                        let mut v = fresh.lock().unwrap();
                        for (name, flags, walk, path) in items {
                            let child = v.add(id, &name, flags);
                            if walk {
                                subdirs.push((child, path));
                            }
                        }
                    }
                    {
                        let mut q = queue.lock().unwrap();
                        q.extend(subdirs);
                        busy.fetch_sub(1, Ordering::Relaxed);
                    }
                    wake.notify_all();
                }
            });
        }
    });
    if vol.read().is_ok_and(|v| v.dead) {
        return; // switched off meanwhile
    }
    let mut built = Arc::try_unwrap(fresh).ok().map(|m| m.into_inner().unwrap()).unwrap_or_else(|| Volume::new(root.clone()));
    // No room to spare: the index lives as long as Looker.
    built.entries.shrink_to_fit();
    built.names.shrink_to_fit();
    built.children.shrink_to_fit();
    for c in built.children.values_mut() {
        c.shrink_to_fit();
    }
    built.ready = true;
    crate::trace::mark(format!("index {}: {} items, {} MB, {:.1} s", root.display(), built.len(), built.bytes() >> 20, t.elapsed().as_secs_f64()));
    *vol.write().unwrap() = built;
}

/// Keeps `vol` current from its drive's change notifications; an overflowed buffer re-walks it.
fn watch(vol: &Arc<RwLock<Volume>>) {
    background();
    let root = vol.read().unwrap().root.clone();
    let h = unsafe {
        CreateFileW(
            &HSTRING::from(root.as_os_str()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(h) = h else { return };
    let mut buf = vec![0u64; 64 * 1024 / 8]; // 64 KB: the most a network-safe buffer may be; fine locally too
    let mut renamed_from: Option<u32> = None;
    loop {
        let mut got = 0u32;
        let ok = unsafe {
            ReadDirectoryChangesW(
                h,
                buf.as_mut_ptr() as *mut _,
                (buf.len() * 8) as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                Some(&mut got),
                None,
                None,
            )
        };
        if ok.is_err() {
            break;
        }
        if got == 0 {
            // Too much at once: the buffer overflowed. Walk the drive again.
            if vol.read().unwrap().ready {
                build(vol);
            }
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize) };
        let mut at = 0usize;
        let mut changes = Vec::new();
        loop {
            let next = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let action = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
            let name: Vec<u16> = bytes[at + 12..at + 12 + len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            changes.push((action, String::from_utf16_lossy(&name)));
            if next == 0 {
                break;
            }
            at += next;
        }
        let mut v = vol.write().unwrap();
        if v.dead {
            break;
        }
        if !v.ready {
            continue; // the walk will see the result
        }
        for (action, rel) in changes {
            apply(&mut v, &root, action, &rel, &mut renamed_from);
        }
    }
    unsafe {
        let _ = CloseHandle(HANDLE(h.0));
    }
}

fn split(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('\\') {
        Some((dir, name)) => (dir, name),
        None => ("", rel),
    }
}

/// One change, by path relative to the root.
fn apply(v: &mut Volume, root: &Path, action: u32, rel: &str, renamed_from: &mut Option<u32>) {
    let (dir, name) = split(rel);
    match windows::Win32::Storage::FileSystem::FILE_ACTION(action) {
        FILE_ACTION_ADDED => {
            let Some(parent) = v.find(dir) else { return };
            if v.child(parent, name).is_some() {
                return;
            }
            let path = root.join(rel);
            let Ok(md) = std::fs::symlink_metadata(&path) else { return };
            let a = md.file_attributes();
            let is_dir = md.is_dir();
            let flags = if is_dir { DIR } else { 0 } | if a & 2 != 0 { HIDDEN } else { 0 } | if a & 4 != 0 { SYSTEM } else { 0 };
            let id = v.add(parent, name, flags);
            // A folder moved in from elsewhere arrives full: its contents too.
            if is_dir && a & 0x400 == 0 {
                walk_into(v, id, &path);
            }
        }
        FILE_ACTION_REMOVED => {
            if let Some(i) = v.find(rel) {
                v.mark_gone(i);
            }
        }
        FILE_ACTION_RENAMED_OLD_NAME => *renamed_from = v.find(rel),
        FILE_ACTION_RENAMED_NEW_NAME => {
            if let (Some(i), Some(parent)) = (renamed_from.take(), v.find(dir)) {
                v.rename(i, parent, name);
            } else {
                apply(v, root, FILE_ACTION_ADDED.0, rel, renamed_from);
            }
        }
        _ => {}
    }
}

/// Indexes a folder that arrived with things in it (small: done under the lock, depth-first).
fn walk_into(v: &mut Volume, id: u32, dir: &Path) {
    let mut stack = vec![(id, dir.to_path_buf())];
    let mut n = 0usize;
    while let Some((id, dir)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let a = md.file_attributes();
            let flags = if md.is_dir() { DIR } else { 0 } | if a & 2 != 0 { HIDDEN } else { 0 } | if a & 4 != 0 { SYSTEM } else { 0 };
            let c = v.add(id, &e.file_name().to_string_lossy(), flags);
            if md.is_dir() && !e.file_type().is_ok_and(|t| t.is_symlink()) {
                stack.push((c, e.path()));
            }
            n += 1;
            if n > 200_000 {
                return;
            }
        }
    }
}

/// A word in a name, case aside (ASCII names without making a lower-case copy).
fn contains(name: &str, word: &str) -> bool {
    if name.is_ascii() {
        let (h, n) = (name.as_bytes(), word.as_bytes());
        n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
    } else {
        name.to_lowercase().contains(word)
    }
}

fn matches(q: &Query, name: &str, dir: bool) -> bool {
    if !q.words.iter().all(|w| contains(name, w)) {
        return false;
    }
    if q.exts.is_empty() {
        return true;
    }
    if dir {
        return false;
    }
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    q.exts.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// The matches under `roots` (one folder, or every drive), with their sizes and dates read now; None when a drive
/// asked for isn't indexed (yet), so the caller walks instead.
pub fn search(roots: &[PathBuf], q: &Query) -> Option<Vec<Row>> {
    let vols = volumes().read().ok()?.clone();
    // Which drives, and where in each a folder search starts.
    let mut plan: Vec<(Arc<RwLock<Volume>>, u32)> = Vec::new();
    if roots.len() == 1 {
        let r = &roots[0];
        let vol = vols.iter().find(|v| v.read().is_ok_and(|v| v.ready && crate::explorer::within(r, &v.root)))?.clone();
        let start = {
            let v = vol.read().ok()?;
            let rel = r.strip_prefix(&v.root).ok()?.to_string_lossy().into_owned();
            v.find(&rel)?
        };
        plan.push((vol, start));
    } else {
        if vols.is_empty() || vols.iter().any(|v| !v.read().is_ok_and(|v| v.ready)) {
            return None;
        }
        plan.extend(vols.iter().map(|v| (v.clone(), 0)));
    }
    let mut paths: Vec<(PathBuf, bool)> = Vec::new();
    for (vol, start) in plan {
        let v = vol.read().ok()?;
        let n = v.entries.len();
        let threads = std::thread::available_parallelism().map_or(4, |t| t.get()).clamp(1, 8);
        let chunk = n.div_ceil(threads).max(1);
        let hits: Vec<u32> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let v = &*v;
                    s.spawn(move || {
                        let mut out = Vec::new();
                        for i in (t * chunk + 1).max(1)..((t + 1) * chunk + 1).min(n) {
                            let e = &v.entries[i];
                            if e.flags & GONE == 0 && matches(q, v.name(i as u32), e.flags & DIR != 0) {
                                out.push(i as u32);
                            }
                        }
                        out
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        for i in hits {
            if v.shown(i, start) == Some(true) && i != start {
                paths.push((v.path(i), v.entries[i as usize].flags & DIR != 0));
                if paths.len() >= CAP {
                    break;
                }
            }
        }
    }
    // Sizes and dates, read for the matches alone, on a few threads (a file gone since is dropped).
    let threads = std::thread::available_parallelism().map_or(4, |t| t.get()).clamp(1, 8);
    let chunk = paths.len().div_ceil(threads).max(1);
    let rows = std::thread::scope(|s| {
        let handles: Vec<_> = paths
            .chunks(chunk)
            .map(|part| s.spawn(move || part.iter().filter_map(|(p, _)| std::fs::symlink_metadata(p).ok().map(|md| crate::explorer::row_for(p.clone(), &md))).collect::<Vec<_>>()))
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    Some(rows)
}

use crate::explorer::Row;

/// How far indexing has got: drives ready, drives in all, items indexed.
pub fn progress() -> (usize, usize, usize) {
    let vols = volumes().read().map(|v| v.clone()).unwrap_or_default();
    let ready = vols.iter().filter(|v| v.read().is_ok_and(|v| v.ready)).count();
    let items = vols.iter().map(|v| v.read().map_or(0, |v| v.len())).sum();
    (ready, vols.len(), items)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch tree indexed, searched, then changed on disk and searched again (the watcher keeping up).
    #[test]
    fn indexes_and_keeps_up() {
        let root = std::env::temp_dir().join(format!("looker-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("b").join("Holiday photo.jpg"), b"x").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        build(&vol);
        let v = vol.read().unwrap();
        assert!(v.ready && v.len() == 5, "{}", v.len());
        let hit = v.find(r"a\b\holiday PHOTO.jpg").expect("found by path, any case");
        assert_eq!(v.path(hit), root.join("a").join("b").join("Holiday photo.jpg"));
        drop(v);
        // Changes, applied as notifications would name them.
        let mut from = None;
        std::fs::write(root.join("a").join("new photo.png"), b"x").unwrap();
        let mut v = vol.write().unwrap();
        apply(&mut v, &root, FILE_ACTION_ADDED.0, r"a\new photo.png", &mut from);
        apply(&mut v, &root, FILE_ACTION_RENAMED_OLD_NAME.0, r"a\b", &mut from);
        apply(&mut v, &root, FILE_ACTION_RENAMED_NEW_NAME.0, r"a\trip", &mut from);
        apply(&mut v, &root, FILE_ACTION_REMOVED.0, "notes.txt", &mut from);
        assert!(v.find(r"a\trip\Holiday photo.jpg").is_some() && v.find(r"a\b").is_none());
        assert!(v.find("notes.txt").is_none());
        let q = Query::parse("photo");
        let names: Vec<String> = (1..v.len() as u32).filter(|&i| v.entries[i as usize].flags & GONE == 0 && matches(&q, v.name(i), false)).map(|i| v.name(i).to_string()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Indexes one real drive (`LOOKER_INDEX_ROOT`, default F:\) and times a search on it. Run: `cargo test --release
    /// -- --ignored --nocapture times_the_index`.
    #[test]
    #[ignore]
    fn times_the_index() {
        let root = std::env::var_os("LOOKER_INDEX_ROOT").map_or(PathBuf::from("F:\\"), PathBuf::from);
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        let t = std::time::Instant::now();
        build(&vol);
        let v = vol.read().unwrap();
        println!("{}: {} items, {} MB, built in {:.1} s", root.display(), v.len(), v.bytes() >> 20, t.elapsed().as_secs_f64());
        drop(v);
        volumes().write().unwrap().push(vol);
        for (q, r) in [("explorer-plan", PathBuf::from(r"F:\Dev\looker")), ("readme", root.clone())] {
            let t = std::time::Instant::now();
            let rows = search(std::slice::from_ref(&r), &Query::parse(q)).expect("indexed");
            println!("'{q}' under {}: {} rows in {:.1} ms", r.display(), rows.len(), t.elapsed().as_secs_f64() * 1000.0);
        }
    }
}
