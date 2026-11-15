//! Looker's own index of every file name on the local drives, for instant search (`search.rs` asks this, then walks).
//! No administrator rights: reading the master file table directly needs a raw volume handle, which only admins get,
//! so this is built by walking each drive once in the background (threads in background mode: low CPU and I/O
//! priority, so a game doesn't notice), then kept current from Windows' change notifications on each drive
//! (`ReadDirectoryChangesW` on its root, whole tree), which any app may ask for. A notification buffer that
//! overflows (a huge burst) re-walks that drive.
//!
//! Saved to disk (`index\<drive>.lkix` in the data folder) after a walk, and loaded at the next start, ready at
//! once. What changed while Looker was closed is found from the folders' modified dates (Windows updates a folder's
//! whenever something inside it is added, removed or renamed): only the folders whose date differs are read again.
//!
//! Per item 16 bytes (parent, name, next item in its folder, name length, flags), names in one UTF-8 arena where a
//! name used many times (`index.js`, `README.md`) is stored once, and each folder's first item and modified date.
//! Sizes and dates of files aren't kept: a search reads them for its matches only.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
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

use crate::explorer::Row;
use crate::search::{CAP, Query};

const DIR: u16 = 1;
const HIDDEN: u16 = 2;
const SYSTEM: u16 = 4;
const GONE: u16 = 8;
/// No next item / no first item.
const NONE: u32 = u32::MAX;
/// The saved file's layout; another number is ignored (the drive is walked again).
const FILE_VERSION: u32 = 2;

#[derive(Clone, Copy)]
struct Entry {
    parent: u32,
    name: u32,
    /// The next item in the same folder (`NONE` for the last).
    next: u32,
    len: u16,
    flags: u16,
}

/// One drive's items. Entry 0 is the drive's root (no name).
pub struct Volume {
    pub root: PathBuf,
    entries: Vec<Entry>,
    names: Vec<u8>,
    /// Each folder's first item (its others follow by `next`).
    first: HashMap<u32, u32>,
    /// Each folder's modified date when it was read (0: changed since, read it again on the next start), by id.
    mtimes: Vec<(u32, u64)>,
    /// While walking: where each name already is in `names` (dropped once built).
    intern: Option<HashMap<Box<str>, u32>>,
    /// Built (a search may use it).
    ready: bool,
    /// The index was switched off: its watcher stops at the next change.
    dead: bool,
}

fn flags_of(md: &std::fs::Metadata) -> u16 {
    let a = md.file_attributes();
    (if md.is_dir() { DIR } else { 0 }) | (if a & 2 != 0 { HIDDEN } else { 0 }) | (if a & 4 != 0 { SYSTEM } else { 0 })
}

impl Volume {
    fn new(root: PathBuf) -> Volume {
        Volume {
            root,
            entries: vec![Entry { parent: 0, name: 0, next: NONE, len: 0, flags: DIR }],
            names: Vec::new(),
            first: HashMap::new(),
            mtimes: Vec::new(),
            intern: None,
            ready: false,
            dead: false,
        }
    }

    fn name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        std::str::from_utf8(&self.names[e.name as usize..e.name as usize + e.len as usize]).unwrap_or("")
    }

    /// `name` in the arena: where it already is (while walking), else appended.
    fn store(&mut self, name: &str) -> (u32, u16) {
        let len = name.len().min(u16::MAX as usize);
        let name = &name[..name.floor_char_boundary(len)];
        if let Some(at) = self.intern.as_ref().and_then(|m| m.get(name)) {
            return (*at, name.len() as u16);
        }
        let off = self.names.len() as u32;
        self.names.extend_from_slice(name.as_bytes());
        if let Some(m) = self.intern.as_mut() {
            m.insert(name.into(), off);
        }
        (off, name.len() as u16)
    }

    fn add(&mut self, parent: u32, name: &str, flags: u16) -> u32 {
        let id = self.entries.len() as u32;
        let (off, len) = self.store(name);
        let next = self.first.insert(parent, id).unwrap_or(NONE);
        self.entries.push(Entry { parent, name: off, next, len, flags });
        id
    }

    /// Folder `dir`'s items, still there or not.
    fn kids(&self, dir: u32) -> impl Iterator<Item = u32> + '_ {
        let mut at = self.first.get(&dir).copied().unwrap_or(NONE);
        std::iter::from_fn(move || {
            (at != NONE).then(|| {
                let i = at;
                at = self.entries[i as usize].next;
                i
            })
        })
    }

    /// The live child of folder `dir` named `name` (case doesn't matter, as on Windows).
    fn child(&self, dir: u32, name: &str) -> Option<u32> {
        let lower = (!name.is_ascii()).then(|| name.to_lowercase());
        self.kids(dir).find(|&c| {
            if self.entries[c as usize].flags & GONE != 0 {
                return false;
            }
            let n = self.name(c);
            match &lower {
                None => n.eq_ignore_ascii_case(name),
                Some(l) => n.to_lowercase() == *l,
            }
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

    /// Item `i` and every folder above it are still there, and (with Hidden files off) none is hidden; and whether
    /// it's under folder `root_of_search`.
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

    /// Takes item `i` out of its folder's chain.
    fn unlink(&mut self, i: u32) {
        let parent = self.entries[i as usize].parent;
        let next = self.entries[i as usize].next;
        if self.first.get(&parent) == Some(&i) {
            if next == NONE {
                self.first.remove(&parent);
            } else {
                self.first.insert(parent, next);
            }
            return;
        }
        let mut at = self.first.get(&parent).copied().unwrap_or(NONE);
        while at != NONE {
            if self.entries[at as usize].next == i {
                self.entries[at as usize].next = next;
                return;
            }
            at = self.entries[at as usize].next;
        }
    }

    fn rename(&mut self, i: u32, parent: u32, name: &str) {
        self.unlink(i);
        let (off, len) = self.store(name);
        let next = self.first.insert(parent, i).unwrap_or(NONE);
        let e = &mut self.entries[i as usize];
        e.parent = parent;
        e.name = off;
        e.len = len;
        e.next = next;
    }

    /// Folder `dir`'s modified date as read (`t`), or 0: changed since, read again on the next start.
    fn set_mtime(&mut self, dir: u32, t: u64) {
        match self.mtimes.binary_search_by_key(&dir, |m| m.0) {
            Ok(k) => self.mtimes[k].1 = t,
            Err(k) => self.mtimes.insert(k, (dir, t)),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Bytes held.
    pub fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + self.names.capacity() + self.first.capacity() * 9 + self.mtimes.capacity() * size_of::<(u32, u64)>()
    }

    fn shrink(&mut self) {
        self.intern = None;
        self.entries.shrink_to_fit();
        self.names.shrink_to_fit();
        self.first.shrink_to_fit();
        self.mtimes.shrink_to_fit();
    }

    // --- On disk ---------------------------------------------------------------------------------------------

    fn save(&self, to: &Path) -> std::io::Result<()> {
        let tmp = to.with_extension("tmp");
        {
            let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
            w.write_all(b"LKIX")?;
            w.write_all(&FILE_VERSION.to_le_bytes())?;
            let root = self.root.to_string_lossy();
            w.write_all(&(root.len() as u32).to_le_bytes())?;
            w.write_all(root.as_bytes())?;
            w.write_all(&(self.entries.len() as u32).to_le_bytes())?;
            for e in &self.entries {
                w.write_all(&e.parent.to_le_bytes())?;
                w.write_all(&e.name.to_le_bytes())?;
                w.write_all(&e.next.to_le_bytes())?;
                w.write_all(&e.len.to_le_bytes())?;
                w.write_all(&e.flags.to_le_bytes())?;
            }
            w.write_all(&(self.names.len() as u32).to_le_bytes())?;
            w.write_all(&self.names)?;
            w.write_all(&(self.first.len() as u32).to_le_bytes())?;
            for (k, v) in &self.first {
                w.write_all(&k.to_le_bytes())?;
                w.write_all(&v.to_le_bytes())?;
            }
            w.write_all(&(self.mtimes.len() as u32).to_le_bytes())?;
            for (k, t) in &self.mtimes {
                w.write_all(&k.to_le_bytes())?;
                w.write_all(&t.to_le_bytes())?;
            }
            w.flush()?;
        }
        std::fs::rename(&tmp, to)
    }

    fn load(from: &Path, root: &Path) -> Option<Volume> {
        let mut b = Vec::new();
        std::fs::File::open(from).ok()?.read_to_end(&mut b).ok()?;
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = b.get(at..at + n)?;
            at += n;
            Some(s)
        };
        let u32_ = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
        if take(4)? != b"LKIX" || u32_(take(4)?) != FILE_VERSION {
            return None;
        }
        let rl = u32_(take(4)?) as usize;
        let saved_root = String::from_utf8(take(rl)?.to_vec()).ok()?;
        if !crate::explorer::same_path(Path::new(&saved_root), root) {
            return None;
        }
        let n = u32_(take(4)?) as usize;
        let raw = take(n.checked_mul(16)?)?;
        let entries: Vec<Entry> = raw
            .chunks_exact(16)
            .map(|c| Entry {
                parent: u32_(&c[0..4]),
                name: u32_(&c[4..8]),
                next: u32_(&c[8..12]),
                len: u16::from_le_bytes([c[12], c[13]]),
                flags: u16::from_le_bytes([c[14], c[15]]),
            })
            .collect();
        let nl = u32_(take(4)?) as usize;
        let names = take(nl)?.to_vec();
        let nf = u32_(take(4)?) as usize;
        let mut first = HashMap::with_capacity(nf);
        for c in take(nf.checked_mul(8)?)?.chunks_exact(8) {
            first.insert(u32_(&c[0..4]), u32_(&c[4..8]));
        }
        let nm = u32_(take(4)?) as usize;
        let mtimes: Vec<(u32, u64)> = take(nm.checked_mul(12)?)?.chunks_exact(12).map(|c| (u32_(&c[0..4]), u64::from_le_bytes(c[4..12].try_into().unwrap()))).collect();
        // A file that doesn't add up (cut short, hand-edited) isn't trusted.
        let ok = entries.iter().all(|e| (e.parent as usize) < n && (e.name as usize + e.len as usize) <= names.len() && (e.next == NONE || (e.next as usize) < n));
        if !ok || entries.is_empty() {
            return None;
        }
        Some(Volume { root: root.to_path_buf(), entries, names, first, mtimes, intern: None, ready: true, dead: false })
    }
}

/// Every indexed drive.
static VOLUMES: OnceLock<RwLock<Vec<Arc<RwLock<Volume>>>>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
/// Settings > General > Search index.
static ENABLED: AtomicBool = AtomicBool::new(true);

/// The Search index setting: off drops the index now (its memory goes, its saved files too; searches walk), on lets
/// it be built again.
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
        if let Some(dir) = index_dir() {
            let _ = std::fs::remove_dir_all(dir);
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

fn index_dir() -> Option<PathBuf> {
    crate::settings::data_dir().map(|d| d.join("index"))
}

/// Where a drive's index is saved: `index\C.lkix`.
fn file_for(root: &Path) -> Option<PathBuf> {
    let letter = root.to_string_lossy().chars().next().filter(|c| c.is_ascii_alphabetic())?;
    Some(index_dir()?.join(format!("{}.lkix", letter.to_ascii_uppercase())))
}

fn save(v: &Volume) {
    let Some(f) = file_for(&v.root) else { return };
    let t = std::time::Instant::now();
    let r = std::fs::create_dir_all(f.parent().unwrap()).and_then(|_| v.save(&f));
    crate::trace::mark(format!("index {} saved: {:?}, {:.0} ms", v.root.display(), r.err(), t.elapsed().as_secs_f64() * 1000.0));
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
        .filter(|p| unsafe { GetDriveTypeW(&HSTRING::from(p.as_os_str())) } == 3) // DRIVE_FIXED
        .collect()
}

/// Starts the index (once per run): each local drive loaded from its saved file and brought up to date, or walked,
/// and watched for changes from before either begins.
pub fn ensure_started() {
    if !ENABLED.load(Ordering::Relaxed) || std::env::var_os("LOOKER_NO_INDEX").is_some() || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("index".into()).spawn(|| {
        background();
        let roots = local_drives();
        // Saved indexes first: ready (searchable) at once.
        let vols: Vec<(Arc<RwLock<Volume>>, bool)> = roots
            .into_iter()
            .map(|root| {
                let t = std::time::Instant::now();
                let loaded = file_for(&root).and_then(|f| Volume::load(&f, &root));
                if let Some(v) = &loaded {
                    crate::trace::mark(format!("index {} loaded: {} items, {:.0} ms", root.display(), v.len(), t.elapsed().as_secs_f64() * 1000.0));
                }
                let was = loaded.is_some();
                (Arc::new(RwLock::new(loaded.unwrap_or_else(|| Volume::new(root)))), was)
            })
            .collect();
        volumes().write().unwrap().extend(vols.iter().map(|(v, _)| v.clone()));
        for (vol, loaded) in vols {
            let w = vol.clone();
            let _ = std::thread::Builder::new().name("index-watch".into()).spawn(move || watch(&w));
            if loaded {
                refresh(&vol);
            } else {
                build(&vol);
            }
            if !ENABLED.load(Ordering::Relaxed) {
                break;
            }
        }
    });
}

/// Walks `vol`'s drive into a fresh volume on a few background-mode threads, swaps it in ready, and saves it.
fn build(vol: &Arc<RwLock<Volume>>) {
    let t = std::time::Instant::now();
    let root = vol.read().unwrap().root.clone();
    let mut start = Volume::new(root.clone());
    start.intern = Some(HashMap::new());
    if let Ok(md) = std::fs::metadata(&root) {
        start.set_mtime(0, md.last_write_time());
    }
    let fresh = Mutex::new(start);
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
                    let items = read_folder(&dir);
                    let mut subdirs = Vec::new();
                    {
                        let mut v = fresh.lock().unwrap();
                        for (name, flags, mtime, walk) in items {
                            let child = v.add(id, &name, flags);
                            if flags & DIR != 0 {
                                v.mtimes.push((child, mtime)); // ids only grow: stays sorted
                            }
                            if walk {
                                subdirs.push((child, dir.join(&name)));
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
    let mut built = fresh.into_inner().unwrap();
    built.shrink();
    built.ready = true;
    crate::trace::mark(format!("index {}: {} items, {} MB, {:.1} s", root.display(), built.len(), built.bytes() >> 20, t.elapsed().as_secs_f64()));
    save(&built);
    *vol.write().unwrap() = built;
}

/// A folder's items: name, flags, modified date (folders), and whether to go into it (a folder, not a link).
fn read_folder(dir: &Path) -> Vec<(String, u16, u64, bool)> {
    let mut items = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let link = e.file_type().is_ok_and(|t| t.is_symlink());
            items.push((e.file_name().to_string_lossy().into_owned(), flags_of(&md), md.last_write_time(), md.is_dir() && !link));
        }
    }
    items
}

/// Brings a loaded volume up to date: every folder whose modified date differs from the saved one is read again (its
/// new items added, folders among them walked whole; the ones gone marked), a folder gone is marked. Saved after if
/// anything changed.
fn refresh(vol: &Arc<RwLock<Volume>>) {
    let t = std::time::Instant::now();
    let (root, dirs) = {
        let v = vol.read().unwrap();
        let dirs: Vec<(u32, u64, PathBuf)> = v.mtimes.iter().filter(|(id, _)| v.shown_live(*id)).map(|&(id, m)| (id, m, v.path(id))).collect();
        (v.root.clone(), dirs)
    };
    // The folders' dates now, on a few background threads.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 6);
    let chunk = dirs.len().div_ceil(threads).max(1);
    let changed: Vec<(u32, Option<u64>)> = std::thread::scope(|s| {
        let hs: Vec<_> = dirs
            .chunks(chunk)
            .map(|part| {
                s.spawn(move || {
                    background();
                    part.iter()
                        .filter_map(|(id, saved, p)| match std::fs::metadata(p) {
                            Ok(md) if md.last_write_time() == *saved => None,
                            Ok(md) => Some((*id, Some(md.last_write_time()))),
                            Err(_) => Some((*id, None)),
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    let n = changed.len();
    for (id, now) in changed {
        let path = vol.read().unwrap().path(id);
        let items = if now.is_some() { read_folder(&path) } else { Vec::new() };
        let mut v = vol.write().unwrap();
        if v.dead {
            return;
        }
        match now {
            None => v.mark_gone(id),
            Some(m) => {
                let mut seen: HashMap<String, ()> = HashMap::new();
                for (name, flags, mtime, walk) in &items {
                    seen.insert(name.to_lowercase(), ());
                    if v.child(id, name).is_none() {
                        let c = v.add(id, name, *flags);
                        if flags & DIR != 0 {
                            v.set_mtime(c, *mtime);
                            if *walk {
                                walk_into(&mut v, c, &path.join(name));
                            }
                        }
                    }
                }
                let kids: Vec<u32> = v.kids(id).filter(|&c| v.entries[c as usize].flags & GONE == 0).collect();
                for c in kids {
                    if !seen.contains_key(&v.name(c).to_lowercase()) {
                        v.mark_gone(c);
                    }
                }
                v.set_mtime(id, m);
            }
        }
    }
    crate::trace::mark(format!("index {} refreshed: {} of {} folders changed, {:.1} s", root.display(), n, dirs.len(), t.elapsed().as_secs_f64()));
    if n > 0 {
        let v = vol.read().unwrap();
        save(&v);
    }
}

impl Volume {
    /// Item `i` and every folder above it are still there.
    fn shown_live(&self, mut i: u32) -> bool {
        loop {
            if self.entries[i as usize].flags & GONE != 0 {
                return false;
            }
            if i == 0 {
                return true;
            }
            i = self.entries[i as usize].parent;
        }
    }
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
    let mut buf = vec![0u64; 64 * 1024 / 8];
    let mut renamed_from: Option<u32> = None;
    loop {
        let mut got = 0u32;
        let ok = unsafe {
            ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, true, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME, Some(&mut got), None, None)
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

/// One change, by path relative to the root. The folders it touches are dated 0 (read again on the next start: the
/// saved file isn't rewritten for each change).
fn apply(v: &mut Volume, root: &Path, action: u32, rel: &str, renamed_from: &mut Option<u32>) {
    let (dir, name) = split(rel);
    match windows::Win32::Storage::FileSystem::FILE_ACTION(action) {
        FILE_ACTION_ADDED => {
            let Some(parent) = v.find(dir) else { return };
            v.set_mtime(parent, 0);
            if v.child(parent, name).is_some() {
                return;
            }
            let path = root.join(rel);
            let Ok(md) = std::fs::symlink_metadata(&path) else { return };
            let id = v.add(parent, name, flags_of(&md));
            // A folder moved in from elsewhere arrives full: its contents too.
            if md.is_dir() {
                v.set_mtime(id, 0);
                if md.file_attributes() & 0x400 == 0 {
                    walk_into(v, id, &path);
                }
            }
        }
        FILE_ACTION_REMOVED => {
            if let Some(i) = v.find(rel) {
                let p = v.entries[i as usize].parent;
                v.mark_gone(i);
                v.set_mtime(p, 0);
            }
        }
        FILE_ACTION_RENAMED_OLD_NAME => *renamed_from = v.find(rel),
        FILE_ACTION_RENAMED_NEW_NAME => {
            if let (Some(i), Some(parent)) = (renamed_from.take(), v.find(dir)) {
                let old = v.entries[i as usize].parent;
                v.set_mtime(old, 0);
                v.set_mtime(parent, 0);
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
        for (name, flags, mtime, walk) in read_folder(&dir) {
            let c = v.add(id, &name, flags);
            if flags & DIR != 0 {
                v.set_mtime(c, mtime);
            }
            if walk {
                stack.push((c, dir.join(&name)));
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
    let mut paths: Vec<PathBuf> = Vec::new();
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
                paths.push(v.path(i));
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
            .map(|part| s.spawn(move || part.iter().filter_map(|p| std::fs::symlink_metadata(p).ok().map(|md| crate::explorer::row_for(p.clone(), &md))).collect::<Vec<_>>()))
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    Some(rows)
}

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

    fn live_names(v: &Volume, q: &str) -> Vec<String> {
        let q = Query::parse(q);
        let mut n: Vec<String> = (1..v.len() as u32).filter(|&i| v.shown_live(i) && matches(&q, v.name(i), false)).map(|i| v.name(i).to_string()).collect();
        n.sort();
        n
    }

    /// A scratch tree indexed, changed (as notifications name changes), saved, loaded and brought up to date from
    /// the folders' dates after more changes "while closed".
    #[test]
    fn indexes_saves_and_catches_up() {
        let root = std::env::temp_dir().join(format!("looker-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("b").join("Holiday photo.jpg"), b"x").unwrap();
        std::fs::write(root.join("a").join("index.js"), b"x").unwrap();
        std::fs::write(root.join("a").join("b").join("index.js"), b"x").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        let mut start = Volume::new(root.clone());
        start.intern = Some(HashMap::new());
        let vol = Arc::new(RwLock::new(start));
        build(&vol);
        {
            let v = vol.read().unwrap();
            assert!(v.ready && v.len() == 7, "{}", v.len());
            // "index.js" twice, stored once.
            assert_eq!(v.names.windows(8).filter(|w| w == b"index.js").count(), 1);
            let hit = v.find(r"a\b\holiday PHOTO.jpg").expect("found by path, any case");
            assert_eq!(v.path(hit), root.join("a").join("b").join("Holiday photo.jpg"));
        }
        // Changes, applied as notifications would name them.
        let mut from = None;
        std::fs::write(root.join("a").join("new photo.png"), b"x").unwrap();
        std::fs::rename(root.join("a").join("b"), root.join("a").join("trip")).unwrap();
        std::fs::remove_file(root.join("notes.txt")).unwrap();
        {
            let mut v = vol.write().unwrap();
            apply(&mut v, &root, FILE_ACTION_ADDED.0, r"a\new photo.png", &mut from);
            apply(&mut v, &root, FILE_ACTION_RENAMED_OLD_NAME.0, r"a\b", &mut from);
            apply(&mut v, &root, FILE_ACTION_RENAMED_NEW_NAME.0, r"a\trip", &mut from);
            apply(&mut v, &root, FILE_ACTION_REMOVED.0, "notes.txt", &mut from);
            assert!(v.find(r"a\trip\Holiday photo.jpg").is_some() && v.find(r"a\b").is_none() && v.find("notes.txt").is_none());
            assert_eq!(live_names(&v, "photo"), ["Holiday photo.jpg", "new photo.png"]);
        }
        // Saved, then changed "while Looker was closed", then loaded and caught up.
        let file = root.with_extension("lkix");
        vol.read().unwrap().save(&file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(root.join("a").join("trip").join("later photo.jpg"), b"x").unwrap();
        std::fs::remove_file(root.join("a").join("new photo.png")).unwrap();
        std::fs::create_dir_all(root.join("c").join("d")).unwrap();
        std::fs::write(root.join("c").join("d").join("deep photo.gif"), b"x").unwrap();
        let loaded = Arc::new(RwLock::new(Volume::load(&file, &root).expect("loads")));
        refresh(&loaded);
        let v = loaded.read().unwrap();
        assert_eq!(live_names(&v, "photo"), ["Holiday photo.jpg", "deep photo.gif", "later photo.jpg"]);
        assert!(Volume::load(&file, Path::new(r"Q:\")).is_none(), "another drive's file isn't taken");
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Indexes one real drive (`LOOKER_INDEX_ROOT`, default F:\), times searches, saving, loading and catching up.
    /// Run: `cargo test --release -- --ignored --nocapture times_the_index`.
    #[test]
    #[ignore]
    fn times_the_index() {
        let root = std::env::var_os("LOOKER_INDEX_ROOT").map_or(PathBuf::from("F:\\"), PathBuf::from);
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        let t = std::time::Instant::now();
        build(&vol);
        {
            let v = vol.read().unwrap();
            let dirs = v.mtimes.len();
            println!("{}: {} items ({dirs} folders), {} MB, built in {:.1} s", root.display(), v.len(), v.bytes() >> 20, t.elapsed().as_secs_f64());
            println!("  entries {} MB, names {} MB, first {} MB, dates {} MB", v.entries.capacity() * 16 >> 20, v.names.capacity() >> 20, v.first.capacity() * 9 >> 20, v.mtimes.capacity() * 16 >> 20);
        }
        volumes().write().unwrap().push(vol.clone());
        for (q, r) in [("explorer-plan", PathBuf::from(r"F:\Dev\looker")), ("readme", root.clone())] {
            let t = std::time::Instant::now();
            let rows = search(std::slice::from_ref(&r), &Query::parse(q)).expect("indexed");
            println!("'{q}' under {}: {} rows in {:.1} ms", r.display(), rows.len(), t.elapsed().as_secs_f64() * 1000.0);
        }
        let file = std::env::temp_dir().join("looker-times-the-index.lkix");
        let t = std::time::Instant::now();
        vol.read().unwrap().save(&file).unwrap();
        println!("saved {} MB in {:.0} ms", std::fs::metadata(&file).unwrap().len() >> 20, t.elapsed().as_secs_f64() * 1000.0);
        let t = std::time::Instant::now();
        let loaded = Arc::new(RwLock::new(Volume::load(&file, &root).unwrap()));
        println!("loaded in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        let t = std::time::Instant::now();
        refresh(&loaded);
        println!("caught up in {:.1} s", t.elapsed().as_secs_f64());
        let _ = std::fs::remove_file(&file);
    }
}
