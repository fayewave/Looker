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
//!
//! Held in memory only around searches (3.0.90.0: as little RAM as possible): `PARK_AFTER` after the last
//! search a drive's items are let go ("parked": ~180 MB for four drives), leaving the saved file and the
//! folders changes were seen in since it was written (`dirty`). The next search loads the file again (~25 ms a
//! drive) and reads those folders again. Parked, the watcher only notes folders.
//! A drive whose file may be behind (`stale`: changes made while Looker was closed, too many notes, or the
//! watcher's buffer overflowing) is caught up from Windows' own log of changes (`usn.rs`, `follow`): the folders it names
//! since the file and notes were right (`as_of`, saved beside the file in a `.usn`) are noted, a minute after Looker
//! starts or as a search asks, before it answers. When too many changed for that, or the log doesn't go back that far (or
//! the drive has none), `refresh` reads the folders themselves: in the background when a search asks (which answers from
//! what's loaded meanwhile), or gently once the PC isn't being used (`keep_up`). Checking every folder's date at each
//! start took too long (C: alone 467,000, ~100 s). An overflow used to walk the
//! whole drive again on the watcher's own thread, which then missed changes for minutes and overflowed again: C:
//! was walked over and over (40-180 s each, two copies of it in memory meanwhile).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICECUSTOMEVENT, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0,
    CM_NOTIFY_FILTER_0_1, CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE, CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDriveTypeW, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

use crate::explorer::Row;
use crate::search::{CAP, Query};

/// Windows' word to a drive's open folders that it's about to be locked (to eject it, format it or check it).
const GUID_IO_VOLUME_LOCK: windows::core::GUID = windows::core::GUID::from_u128(0x50708874_c9af_11d1_8fef_00a0c9a06d32);

const DIR: u16 = 1;
const HIDDEN: u16 = 2;
const SYSTEM: u16 = 4;
const GONE: u16 = 8;
/// No next item / no first item.
const NONE: u32 = u32::MAX;
/// The saved file's layout; another number is ignored (the drive is walked again).
/// The file's header.
const FILE_HEADER: ([u8; 4], u32) = (*b"LKIX", 2);
/// How long the items stay in memory after the last search.
const PARK_AFTER: std::time::Duration = std::time::Duration::from_secs(90);
/// How often the parker looks.
const PARK_TICK: std::time::Duration = std::time::Duration::from_secs(15);
/// A park saves the file first when more folders than this changed since it was written (else a load reads them).
const DIRTY_SAVE: usize = 256;
/// Past this many changed folders the drive is `stale` instead (caught up by the folders' dates, not read one by one
/// as a search waits).
const DIRTY_MAX: usize = 1024;
/// The most items read at once, under the lock, of a folder that arrives with things in it; a catch-up reads the rest.
const ARRIVES_MAX: usize = 200_000;
/// Items deleted since are left out of the file once there are this many, and one in twenty.
const DEAD_MAX: usize = 10_000;
/// Past this many changes during a drive's first walk it's `stale` instead.
const PENDING_MAX: usize = 50_000;
/// The change notifications' buffer per drive (64 KB overflowed on C:).
const WATCH_BUFFER: usize = 256 * 1024;
/// The most a network drive takes.
const REMOTE_BUFFER: usize = 64 * 1024;
/// How long after the index starts it's caught up by itself, how often that's looked at, and how often a drive with changes
/// has its place in Windows' log moved on, in looks.
const KEEP_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
const KEEP_UP_TICK: std::time::Duration = std::time::Duration::from_secs(15);
const FOLLOW_TICKS: usize = 20;
/// A gentle catch-up starts when the PC hasn't been used for `QUIET_START`, waits while it's used (`QUIET_GO`), gives up after
/// `GIVE_UP` of that (its items are in memory), and is tried again after `TRY_AGAIN`.
const QUIET_START: std::time::Duration = std::time::Duration::from_secs(60);
const QUIET_GO: std::time::Duration = std::time::Duration::from_secs(10);
const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(120);
const TRY_AGAIN: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// How long until a network drive that isn't answering is tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// Changes made on the server itself may never be told of: a search this long after the last catch-up starts another.
const REMOTE_CHECK: std::time::Duration = std::time::Duration::from_secs(15 * 60);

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
    /// Where it's saved (`file_for`); None for a folder that isn't a drive's root (tests' scratch trees).
    file: Option<PathBuf>,
    /// Its items are let go (the saved file plus `dirty` hold them); a search loads them again (`unpark`).
    parked: bool,
    /// Items, as last held (`len` while parked).
    count: usize,
    /// Folders (relative to the root, `a\b`, "" the root) changes were seen in since the file was written.
    dirty: HashSet<Box<str>>,
    /// The saved file and the notes may miss changes (made while Looker was closed, more than `DIRTY_MAX`, or an
    /// overflow): the next search that loads it catches it up from the folders' dates (`refresh`).
    stale: bool,
    /// A catch-up is reading it: not parked meanwhile.
    busy: bool,
    /// Changes told of while it's walked the first time, put in once it has been (a folder may have been read already).
    pending: Vec<(u32, String)>,
    /// How far a walk or a catch-up of it has got (Settings > Search index).
    work: Arc<Work>,
    /// On a network drive. Nothing is read from it while its `Volume` is locked: it may take long to answer.
    remote: bool,
    /// A network drive that isn't answering (or hasn't yet): searches do without its index, and it isn't walked.
    offline: bool,
    /// A network drive's last catch-up (or its walk).
    checked: Option<std::time::Instant>,
    /// Where Windows' log of the drive was when the saved file was right, and when the file and `dirty` together were (the
    /// items too, when they're loaded). None: not known, or it has no log.
    base: Option<crate::usn::Mark>,
    as_of: Option<crate::usn::Mark>,
    /// Told of changes since `as_of` last moved on.
    heard: bool,
    /// When a gentle catch-up was last tried.
    tried: Option<std::time::Instant>,
    /// What a rename told of first was called before.
    renamed_from: Option<u32>,
    /// The names in the folder a change was last told of in: files arriving by the thousand each looked through the ones
    /// before.
    names_in: Option<NamesIn>,
}

/// One folder's live items by name, in lower case. Filled at the second look in a row (`names` is None until then).
struct NamesIn {
    dir: u32,
    names: Option<HashMap<String, u32>>,
}

/// What a drive's walk or catch-up is doing, for whoever shows it.
#[derive(Default)]
struct Work {
    /// 0 nothing, 1 walking the drive, 2 catching up.
    doing: AtomicUsize,
    /// How much of a catch-up is done, in millionths.
    done: AtomicUsize,
    /// Found so far, while walking.
    files: AtomicUsize,
    folders: AtomicUsize,
    /// Bytes held by the walk, which its drive's `Volume` only gets at the end.
    bytes: AtomicUsize,
    /// Set once its `Volume` is finished with (switched off, unplugged, about to be ejected): walks and the watcher stop.
    stop: Stop,
}

/// A flag to set once, and to wait on.
struct Stop(HANDLE);

unsafe impl Send for Stop {}
unsafe impl Sync for Stop {}

impl Default for Stop {
    fn default() -> Stop {
        Stop(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap_or_default())
    }
}

impl Stop {
    fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    fn is_set(&self) -> bool {
        self.wait(std::time::Duration::ZERO)
    }

    /// Waits up to `t` for it; true once it's set.
    fn wait(&self, t: std::time::Duration) -> bool {
        unsafe { WaitForSingleObject(self.0, t.as_millis() as u32) == WAIT_OBJECT_0 }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

const WALKING: usize = 1;
const CATCHING_UP: usize = 2;
const WHOLE: f64 = 1_000_000.0;

impl Work {
    fn begin(&self, what: usize) {
        for n in [&self.done, &self.files, &self.folders, &self.bytes] {
            n.store(0, Ordering::Relaxed);
        }
        self.doing.store(what, Ordering::Relaxed);
    }

    fn end(&self) {
        self.bytes.store(0, Ordering::Relaxed);
        self.doing.store(0, Ordering::Relaxed);
    }
}

fn flags_of(md: &std::fs::Metadata) -> u16 {
    let a = md.file_attributes();
    (if crate::explorer::is_folder(md) { DIR } else { 0 }) | (if a & 2 != 0 { HIDDEN } else { 0 }) | (if a & 4 != 0 { SYSTEM } else { 0 })
}

impl Volume {
    fn new(root: PathBuf) -> Volume {
        Volume {
            entries: vec![Entry { parent: 0, name: 0, next: NONE, len: 0, flags: DIR }],
            names: Vec::new(),
            first: HashMap::new(),
            mtimes: Vec::new(),
            intern: None,
            ready: false,
            dead: false,
            file: None,
            parked: false,
            count: 0,
            dirty: HashSet::new(),
            stale: false,
            busy: false,
            pending: Vec::new(),
            work: Arc::default(),
            remote: false,
            offline: false,
            checked: None,
            base: None,
            as_of: None,
            heard: false,
            tried: None,
            renamed_from: None,
            names_in: None,
            root,
        }
    }

    /// A drive's, saved in `file`. With a saved index it's ready (searchable: a search loads it, and catches it up) at once,
    /// parked and stale (changed while Looker was closed); else it waits to be walked.
    fn saved_or_new(root: PathBuf, file: Option<PathBuf>) -> Volume {
        let mut v = Volume { file, ..Volume::new(root) };
        let Some(f) = v.file.clone() else { return v };
        if !f.exists() {
            let _ = std::fs::rename(old_file(&f), &f);
        }
        if let Some(n) = Volume::saved_count(&f, &v.root) {
            v.ready = true;
            v.parked = true;
            v.stale = true;
            v.count = n;
            v.entries = Vec::new();
            v.read_notes();
        }
        v
    }

    /// `base`, `as_of` and `dirty` as last written beside the file. An older set is right for a newer file too: it only has
    /// more read again.
    fn read_notes(&mut self) {
        let Some(text) = self.file.as_deref().and_then(|f| std::fs::read_to_string(notes_file(f)).ok()) else { return };
        let mut lines = text.lines();
        let mut mark = || {
            let (journal, at) = lines.next()?.split_once(' ')?;
            Some(crate::usn::Mark { journal: journal.parse().ok()?, at: at.parse().ok()? })
        };
        if let (Some(base), Some(as_of)) = (mark(), mark()) {
            (self.base, self.as_of) = (Some(base), Some(as_of));
            self.dirty = lines.map(Into::into).collect();
        }
    }

    fn write_notes(&self) {
        let (Some(f), Some(base), Some(as_of)) = (self.file.as_deref(), self.base, self.as_of) else { return };
        if self.dead || self.stale {
            return;
        }
        let mut text = format!("{} {}\n{} {}\n", base.journal, base.at, as_of.journal, as_of.at);
        for d in &self.dirty {
            text.push_str(d);
            text.push('\n');
        }
        let (to, new) = (notes_file(f), f.with_extension("usn-new"));
        let _ = std::fs::write(&new, text).and_then(|_| std::fs::rename(&new, to));
    }

    fn name(&self, i: u32) -> &str {
        let Some(e) = self.entries.get(i as usize) else { return "" };
        self.names.get(e.name as usize..e.name as usize + e.len as usize).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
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
        self.name_known(parent, name, id);
        id
    }

    /// `names_in` kept right: folder `dir` has item `i`, called `name`.
    fn name_known(&mut self, dir: u32, name: &str, i: u32) {
        if let Some(names) = self.names_in.as_mut().filter(|n| n.dir == dir).and_then(|n| n.names.as_mut()) {
            names.insert(name.to_lowercase(), i);
        }
    }

    /// Item `i` is about to go or be called something else.
    fn name_forgotten(&mut self, i: u32) {
        let dir = self.entries[i as usize].parent;
        if self.names_in.as_ref().is_some_and(|n| n.dir == dir && n.names.is_some()) {
            let lower = self.name(i).to_lowercase();
            if let Some(names) = self.names_in.as_mut().and_then(|n| n.names.as_mut()) {
                if names.get(&lower) == Some(&i) {
                    names.remove(&lower);
                }
            }
        }
    }

    /// `child`, for changes told of one after another in the same folder.
    fn child_again(&mut self, dir: u32, name: &str) -> Option<u32> {
        match &mut self.names_in {
            Some(n) if n.dir == dir => {
                if n.names.is_none() {
                    // (The first of two alike, as `child` finds it.)
                    let mut names = HashMap::new();
                    for c in self.kids(dir).filter(|&c| self.entries[c as usize].flags & GONE == 0) {
                        names.entry(self.name(c).to_lowercase()).or_insert(c);
                    }
                    self.names_in = Some(NamesIn { dir, names: Some(names) });
                }
                self.names_in.as_ref()?.names.as_ref()?.get(&name.to_lowercase()).copied()
            }
            _ => {
                self.names_in = Some(NamesIn { dir, names: None });
                self.child(dir, name)
            }
        }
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
        while let Some(e) = self.entries.get(i as usize).filter(|_| i != 0) {
            parts.push(self.name(i));
            i = e.parent;
        }
        let mut p = self.root.clone();
        if i != 0 {
            return p; // not an item (the index was switched off meanwhile)
        }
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
            self.name_forgotten(i);
            self.entries[i as usize].flags |= GONE;
        }
    }

    /// Item `i`'s flags as they are now (hidden, or shown again).
    fn set_flags(&mut self, i: u32, flags: u16) {
        let e = &mut self.entries[i as usize];
        e.flags = flags | e.flags & GONE;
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
        self.name_forgotten(i);
        let (off, len) = self.store(name);
        if self.entries[i as usize].parent != parent {
            self.unlink(i);
            let next = self.first.insert(parent, i).unwrap_or(NONE);
            let e = &mut self.entries[i as usize];
            e.parent = parent;
            e.next = next;
        }
        let e = &mut self.entries[i as usize];
        e.name = off;
        e.len = len;
        self.name_known(parent, name, i);
    }

    fn mtime(&self, dir: u32) -> Option<u64> {
        self.mtimes.binary_search_by_key(&dir, |m| m.0).ok().map(|k| self.mtimes[k].1)
    }

    /// Folder `dir`'s modified date as read (`t`), or 0: changed since, read again on the next start.
    fn set_mtime(&mut self, dir: u32, t: u64) {
        match self.mtimes.binary_search_by_key(&dir, |m| m.0) {
            Ok(k) => self.mtimes[k].1 = t,
            Err(k) => self.mtimes.insert(k, (dir, t)),
        }
    }

    pub fn len(&self) -> usize {
        if self.parked { self.count } else { self.entries.len() }
    }

    /// Notes a change at `rel` (a path relative to the root): its folder is read again after a load.
    fn note(&mut self, rel: &str) {
        self.note_folder(split(rel).0);
    }

    /// Notes folder `dir` itself, to be read again.
    fn note_folder(&mut self, dir: &str) {
        if self.stale {
            return;
        }
        if self.dirty.len() >= DIRTY_MAX {
            self.mark_stale();
        } else if !self.dirty.contains(dir) {
            self.dirty.insert(dir.into());
        }
    }

    /// The file and notes can't be trusted to hold every change: the notes go (a catch-up covers them).
    fn mark_stale(&mut self) {
        self.stale = true;
        self.dirty = HashSet::new();
        self.as_of = self.base;
    }

    /// Lets go of the items: the saved file holds them (written first when many changes piled up since, or
    /// there's none), the folders changed since are in `dirty` (or it's `stale`). False when it can't (no file, or
    /// a catch-up is reading it).
    fn park(&mut self) -> bool {
        if self.parked {
            return true;
        }
        if !self.ready || self.busy || self.dead {
            return false;
        }
        let Some(f) = self.file.clone() else { return false };
        // Stale, writing it wouldn't help: the catch-up after the next load finds what it lacks by date.
        if !self.stale {
            let dead = self.entries.iter().filter(|e| e.flags & GONE != 0).count();
            let compact = dead >= DEAD_MAX && dead >= self.entries.len() / 20;
            if compact {
                self.compact();
            }
            if (compact || self.dirty.len() > DIRTY_SAVE || !f.exists()) && !self.save_clean() {
                return false;
            }
        }
        if !f.exists() {
            return false;
        }
        self.count = self.entries.len();
        self.entries = Vec::new();
        self.names = Vec::new();
        self.first = HashMap::new();
        self.mtimes = Vec::new();
        (self.renamed_from, self.names_in) = (None, None);
        self.parked = true;
        true
    }

    /// Leaves out the items that are gone (and what was in them), and the names nothing has any more. Every id changes:
    /// only while nobody holds any (not `busy`).
    fn compact(&mut self) {
        let t = std::time::Instant::now();
        let before = self.entries.len();
        let mut ids = vec![NONE; before];
        let mut n = 0u32;
        for i in 0..before as u32 {
            if self.shown_live(i) {
                ids[i as usize] = n;
                n += 1;
            }
        }
        let mut names: Vec<u8> = Vec::with_capacity(self.names.len());
        // Names used many times are stored once: kept so.
        let mut moved: HashMap<(u32, u16), u32> = HashMap::new();
        let mut entries: Vec<Entry> = Vec::with_capacity(n as usize);
        let mut first: HashMap<u32, u32> = HashMap::with_capacity(self.first.len());
        for (i, e) in self.entries.iter().enumerate().filter(|(i, _)| ids[*i] != NONE) {
            let at = e.name as usize..e.name as usize + e.len as usize;
            let name = *moved.entry((e.name, e.len)).or_insert_with(|| {
                let off = names.len() as u32;
                names.extend_from_slice(self.names.get(at).unwrap_or_default());
                off
            });
            let parent = ids[e.parent as usize];
            let next = if i == 0 { NONE } else { first.insert(parent, ids[i]).unwrap_or(NONE) };
            entries.push(Entry { parent, name, next, ..*e });
        }
        self.mtimes = self.mtimes.iter().filter(|(id, _)| ids.get(*id as usize).is_some_and(|&new| new != NONE)).map(|&(id, t)| (ids[id as usize], t)).collect();
        (self.entries, self.names, self.first) = (entries, names, first);
        (self.renamed_from, self.names_in) = (None, None);
        crate::trace::mark(format!("index {}: {} of {before} items were gone, left out in {:.0} ms", self.root.display(), before - n as usize, t.elapsed().as_secs_f64() * 1000.0));
    }

    /// Loads a parked volume's items again: the saved file, then the folders changed since it was written read
    /// again (parents first). They stay in `dirty` (the file still lacks them). False when the file won't load.
    fn unpark(&mut self) -> bool {
        if !self.parked {
            return true;
        }
        let t = std::time::Instant::now();
        let Some(loaded) = self.file.as_deref().and_then(|f| Volume::load(f, &self.root)) else { return false };
        self.entries = loaded.entries;
        self.names = loaded.names;
        self.first = loaded.first;
        self.mtimes = loaded.mtimes;
        self.parked = false;
        self.count = self.entries.len();
        (self.renamed_from, self.names_in) = (None, None);
        // (A network drive's are read by the catch-up, out of the lock.)
        let mut dirs: Vec<Box<str>> = if self.remote { Vec::new() } else { self.dirty.iter().cloned().collect() };
        dirs.sort_by_key(|d| d.matches('\\').count());
        let mut read: HashSet<u32> = HashSet::new();
        for rel in &dirs {
            let Some(id) = self.find(rel) else { continue };
            if self.entries[id as usize].flags & DIR == 0 {
                continue;
            }
            // And the folders in it that aren't what they were (another took its name).
            let mut todo = vec![(id, self.root.join(&**rel))];
            while let Some((id, path)) = todo.pop() {
                if !read.insert(id) {
                    continue;
                }
                match std::fs::metadata(&path) {
                    Ok(md) => {
                        let Some(items) = read_folder(&path) else { continue };
                        for f in self.reread(id, &path, &items, md.last_write_time()) {
                            if f.new {
                                walk_into(self, f.id, &f.path, ARRIVES_MAX);
                            } else {
                                todo.push((f.id, f.path));
                            }
                        }
                    }
                    Err(_) => self.mark_gone(id),
                }
            }
        }
        crate::trace::mark(format!("index {} loaded again: {} items, {} folders read again, {:.0} ms", self.root.display(), self.count, dirs.len(), t.elapsed().as_secs_f64() * 1000.0));
        true
    }

    /// Writes the file; written, nothing is dirty any more (`stale` is a catch-up's to clear).
    fn save_clean(&mut self) -> bool {
        if self.parked || !save(self) {
            return false;
        }
        self.dirty = HashSet::new();
        self.base = self.as_of;
        self.write_notes();
        true
    }

    /// Folder `id` read again as `items` (its date now `m`): new items added, the ones gone marked, the hidden and shown
    /// ones too. Returns the folders in it for the caller to read: the new ones, and those with another date than when they
    /// were read.
    fn reread(&mut self, id: u32, path: &Path, items: &[(String, u16, u64, bool)], m: u64) -> Vec<Reread> {
        let mut out = Vec::new();
        let live: HashMap<String, u32> = self.kids(id).filter(|&c| self.entries[c as usize].flags & GONE == 0).map(|c| (self.name(c).to_lowercase(), c)).collect();
        let mut seen: HashSet<String> = HashSet::with_capacity(items.len());
        for (name, flags, mtime, walk) in items {
            let lower = name.to_lowercase();
            // (A file where a folder was, or the other way round, is another item.)
            let known = live.get(&lower).copied().filter(|&c| self.entries[c as usize].flags & DIR == flags & DIR);
            let c = match known {
                Some(c) => {
                    self.set_flags(c, *flags);
                    c
                }
                None => self.add(id, name, *flags),
            };
            if flags & DIR != 0 {
                if *walk && known.is_none_or(|_| self.mtime(c) != Some(*mtime)) {
                    out.push(Reread { id: c, path: path.join(name), date: *mtime, new: known.is_none() });
                }
                if known.is_none() {
                    // (0 until it's been read, for one that will be.)
                    self.set_mtime(c, if *walk { 0 } else { *mtime });
                }
            }
            if live.contains_key(&lower) && known.is_none() {
                continue; // not `seen`: the one that was there goes
            }
            seen.insert(lower);
        }
        for (lower, c) in live {
            if !seen.contains(&lower) {
                self.mark_gone(c);
            }
        }
        self.set_mtime(id, m);
        out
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
        let (magic, version) = FILE_HEADER;
        {
            let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
            w.write_all(&magic)?;
            w.write_all(&version.to_le_bytes())?;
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

    /// The saved file's header: its item count, when it's this drive's (the startup reads only this, then parks).
    fn saved_count(from: &Path, root: &Path) -> Option<usize> {
        let mut r = std::io::BufReader::with_capacity(4096, std::fs::File::open(from).ok()?);
        Some(read_header(&mut r, root)?.0)
    }

    /// Read in pieces as it goes (not the whole file first: that held it twice over while loading).
    fn load(from: &Path, root: &Path) -> Option<Volume> {
        let file = std::fs::File::open(from).ok()?;
        let size = file.metadata().ok()?.len() as usize;
        let mut r = std::io::BufReader::with_capacity(1 << 16, file);
        let (n, header) = read_header(&mut r, root)?;
        // Counts the file can't hold mean it isn't trusted (and nothing huge is reserved for them).
        let mut left = size.checked_sub(header)?;
        let mut room = |bytes: usize| -> Option<()> {
            left = left.checked_sub(bytes)?;
            Some(())
        };
        room(n.checked_mul(16)?)?;
        let mut entries: Vec<Entry> = Vec::with_capacity(n);
        let mut buf = vec![0u8; 16 * 4096];
        while entries.len() < n {
            let k = (n - entries.len()).min(4096);
            r.read_exact(&mut buf[..k * 16]).ok()?;
            entries.extend(buf[..k * 16].chunks_exact(16).map(|c| Entry {
                parent: le32(&c[0..4]),
                name: le32(&c[4..8]),
                next: le32(&c[8..12]),
                len: u16::from_le_bytes([c[12], c[13]]),
                flags: u16::from_le_bytes([c[14], c[15]]),
            }));
        }
        let nl = read_u32(&mut r)? as usize;
        room(4 + nl)?;
        let mut names = vec![0u8; nl];
        r.read_exact(&mut names).ok()?;
        let nf = read_u32(&mut r)? as usize;
        room(4 + nf.checked_mul(8)?)?;
        let mut first = HashMap::with_capacity(nf);
        let mut pair = [0u8; 8];
        for _ in 0..nf {
            r.read_exact(&mut pair).ok()?;
            first.insert(le32(&pair[0..4]), le32(&pair[4..8]));
        }
        let nm = read_u32(&mut r)? as usize;
        room(4 + nm.checked_mul(12)?)?;
        let mut mtimes: Vec<(u32, u64)> = Vec::with_capacity(nm);
        let mut row = [0u8; 12];
        for _ in 0..nm {
            r.read_exact(&mut row).ok()?;
            mtimes.push((le32(&row[0..4]), u64::from_le_bytes(row[4..12].try_into().unwrap())));
        }
        // A file that doesn't add up (cut short, hand-edited) isn't trusted.
        let ok = entries.iter().all(|e| (e.parent as usize) < n && (e.name as usize + e.len as usize) <= names.len() && (e.next == NONE || (e.next as usize) < n));
        if !ok || entries.is_empty() {
            return None;
        }
        let mut v = Volume::new(root.to_path_buf());
        v.file = Some(from.to_path_buf());
        v.count = entries.len();
        v.entries = entries;
        v.names = names;
        v.first = first;
        v.mtimes = mtimes;
        v.ready = true;
        Some(v)
    }
}

/// A folder to read, found by `reread`.
struct Reread {
    id: u32,
    path: PathBuf,
    /// Its date now.
    date: u64,
    /// Not there before: nothing in it is known.
    new: bool,
}

fn le32(s: &[u8]) -> u32 {
    u32::from_le_bytes(s.try_into().unwrap())
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

/// A saved file's header up to its item count, checked against `root`: (items, header bytes).
fn read_header(r: &mut impl Read, root: &Path) -> Option<(usize, usize)> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).ok()?;
    let (want, version) = FILE_HEADER;
    if magic != want || read_u32(r)? != version {
        return None;
    }
    let rl = read_u32(r)? as usize;
    if rl > 4096 {
        return None;
    }
    let mut rb = vec![0u8; rl];
    r.read_exact(&mut rb).ok()?;
    let saved_root = String::from_utf8(rb).ok()?;
    if !crate::explorer::same_path(Path::new(&saved_root), root) {
        return None;
    }
    let n = read_u32(r)? as usize;
    Some((n, 16 + rl))
}

/// Every indexed drive.
static VOLUMES: OnceLock<RwLock<Vec<Arc<RwLock<Volume>>>>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
/// Settings > Search index.
static ENABLED: AtomicBool = AtomicBool::new(true);
/// Bumped when the index is switched off: that run's parker stops.
static GENERATION: AtomicUsize = AtomicUsize::new(0);
/// When a search last used the index (None: not yet this run).
static LAST_USED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

fn touch() {
    *LAST_USED.lock().unwrap() = Some(std::time::Instant::now());
}

fn idle() -> bool {
    LAST_USED.lock().unwrap().is_none_or(|t| t.elapsed() >= PARK_AFTER)
}

/// `vol`'s items in memory, loaded again if parked; `busy` marks it for a catch-up (`refresh`'s own call). Else,
/// for a search, a stale drive starts catching up in the background (the search answers from what's loaded). False
/// when it isn't ready, or its file wouldn't load: then it's walked again (started here, once) and searches walk
/// meanwhile.
fn ensure_loaded(vol: &Arc<RwLock<Volume>>, busy: bool) -> bool {
    if !busy && vol.read().is_ok_and(|v| v.stale) {
        follow(vol);
    }
    let Ok(mut v) = vol.write() else { return false };
    if v.dead || !v.ready || v.offline {
        return false;
    }
    if !v.unpark() {
        crate::trace::mark(format!("index {}: saved file won't load, walking again", v.root.display()));
        *v = Volume { file: v.file.clone(), work: v.work.clone(), remote: v.remote, ..Volume::new(v.root.clone()) };
        drop(v);
        build_waiting();
        return false;
    }
    if busy {
        v.busy = true;
    } else if (v.stale || v.remote && (!v.dirty.is_empty() || v.checked.is_none_or(|t| t.elapsed() > REMOTE_CHECK))) && !v.busy {
        if v.dirty.is_empty() {
            v.mark_stale(); // the time's up
        }
        v.busy = true; // refresh's own `ensure_loaded` keeps it so; parking waits for it
        let vol = vol.clone();
        if std::thread::Builder::new().name("index-catch-up".into()).spawn(move || refresh(&vol, false)).is_err() {
            v.busy = false;
        }
    }
    true
}

/// Notes the folders Windows' log says changed in parked `vol` since its notes were right: it isn't behind any more, with
/// nothing loaded. False when it can't: not parked, no log that goes back that far, or too many for a search to read.
fn follow(vol: &Arc<RwLock<Volume>>) -> bool {
    let Some((root, as_of)) = vol.read().ok().filter(|v| v.parked && v.ready && !v.dead && !v.remote && !v.busy).and_then(|v| Some((v.root.clone(), v.as_of?))) else { return false };
    let t = std::time::Instant::now();
    let Some((dirs, now)) = crate::usn::changed(&root, as_of) else { return false };
    let Ok(mut v) = vol.write() else { return false };
    // (Notes made meanwhile stay: one too many does no harm.)
    if !v.parked || v.dead || v.busy || v.as_of != Some(as_of) || v.dirty.len() + dirs.len() > DIRTY_MAX {
        return false;
    }
    crate::trace::mark(format!("index {} followed: {} folders, {:.0} ms", root.display(), dirs.len(), t.elapsed().as_secs_f64() * 1000.0));
    v.dirty.extend(dirs.into_iter().map(Into::into));
    v.as_of = Some(now);
    v.stale = false;
    v.heard = false;
    v.write_notes();
    true
}

/// Catches the drives up by themselves: from Windows' log, or, for what that can't do, gently while the PC isn't used. Runs
/// until the index is switched off.
fn keep_up(generation: usize) {
    background();
    let started = std::time::Instant::now();
    let test = std::env::var_os("LOOKER_TEST_QUIET").is_some();
    let mut looks = 0usize;
    loop {
        std::thread::sleep(if test { KEEP_UP_TICK / 15 } else { KEEP_UP_TICK });
        if !ENABLED.load(Ordering::Relaxed) || GENERATION.load(Ordering::Relaxed) != generation {
            return;
        }
        if started.elapsed() < if test { KEEP_UP_AFTER / 10 } else { KEEP_UP_AFTER } {
            continue;
        }
        looks += 1;
        for vol in volumes().read().map(|v| v.clone()).unwrap_or_default() {
            let Some((stale, heard, tried)) = vol.read().ok().filter(|v| v.ready && !v.dead && !v.remote && !v.busy).map(|v| (v.stale, v.heard, v.tried)) else { continue };
            // (A drive with no changes is left asleep.)
            if !stale && !(heard && looks.is_multiple_of(FOLLOW_TICKS)) || follow(&vol) || !stale {
                continue;
            }
            if tried.is_some_and(|t| t.elapsed() < TRY_AGAIN) || !crate::quiet::quiet(QUIET_START) {
                continue;
            }
            {
                let Ok(mut v) = vol.write() else { continue };
                if v.busy || v.dead {
                    continue;
                }
                v.busy = true; // as a search's
                v.tried = Some(std::time::Instant::now());
            }
            refresh(&vol, true);
            if idle() {
                let _ = vol.write().map(|mut v| v.park());
            }
        }
    }
}

/// For a gentle catch-up: waits while the PC is used, unless a search wants the index. False to give up.
fn give_way(work: &Work) -> bool {
    let t = std::time::Instant::now();
    while idle() && !crate::quiet::quiet(QUIET_GO) {
        if t.elapsed() > GIVE_UP || work.stop.wait(std::time::Duration::from_secs(1)) {
            return false;
        }
    }
    !work.stop.is_set()
}

/// For a gentle catch-up: a break as long as the work since `from` took, so it keeps the drive and the processor busy half the
/// time at most. None once a search wants the index.
fn rest(work: &Work, from: &mut std::time::Instant) {
    if idle() {
        work.stop.wait(from.elapsed().min(std::time::Duration::from_millis(500)));
    }
    *from = std::time::Instant::now();
}

/// Clears `busy` when a catch-up ends, however it ends.
struct Busy<'a>(&'a Arc<RwLock<Volume>>);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        if let Ok(mut v) = self.0.write() {
            v.work.end();
            v.busy = false;
        }
    }
}

/// The Search index setting: off drops the index now (its memory goes, its saved files too; searches walk), on lets
/// it be built again.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        GENERATION.fetch_add(1, Ordering::Relaxed);
        let vols: Vec<_> = volumes()
            .write()
            .map(|mut v| {
                *known() = Vec::new();
                std::mem::take(&mut *v)
            })
            .unwrap_or_default();
        for v in vols {
            retire(&v, false);
        }
        if let Some(dir) = index_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
        STARTED.store(false, Ordering::Relaxed);
    }
}

fn volumes() -> &'static RwLock<Vec<Arc<RwLock<Volume>>>> {
    VOLUMES.get_or_init(|| RwLock::new(Vec::new()))
}

fn index_dir() -> Option<PathBuf> {
    crate::settings::data_dir().map(|d| d.join("index"))
}

/// Where a drive's index is saved: `index\C-1A2B3C4D.lkix`, by letter and the volume's serial number, so another drive
/// that gets the letter has its own.
fn file_for(root: &Path, id: &str) -> Option<PathBuf> {
    let letter = root.to_string_lossy().chars().next().filter(|c| c.is_ascii_alphabetic())?;
    Some(index_dir()?.join(format!("{}-{id}.lkix", letter.to_ascii_uppercase())))
}

/// Where `file` was until 4.0.103.0, by the drive's letter alone: `index\C.lkix`.
fn old_file(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!("{}.lkix", name.split('-').next().unwrap_or_default()))
}

/// Where `file`'s `base`, `as_of` and `dirty` are written.
fn notes_file(file: &Path) -> PathBuf {
    file.with_extension("usn")
}

fn remove_saved(file: &Path) {
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_file(notes_file(file));
}

fn save(v: &Volume) -> bool {
    let Some(f) = v.file.as_deref() else { return false };
    let t = std::time::Instant::now();
    let r = f.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| v.save(f));
    crate::trace::mark(format!("index {} saved: {:?}, {:.0} ms", v.root.display(), r.as_ref().err(), t.elapsed().as_secs_f64() * 1000.0));
    r.is_ok()
}

fn background() {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// What a drive is, for whether it's indexed unless the user says otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    Ssd,
    Hdd,
    /// USB sticks and memory cards.
    Removable,
    /// Shares with a letter.
    Network,
}

/// The kinds of drive that are indexed unless one is switched off by itself (Settings > Search index). USB drives aren't,
/// unless one is switched on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Kinds {
    pub ssd: bool,
    pub hdd: bool,
    pub network: bool,
}

impl Kinds {
    pub const DEFAULT: Kinds = Kinds { ssd: true, hdd: false, network: false };

    pub fn has(self, kind: DriveKind) -> bool {
        match kind {
            DriveKind::Ssd => self.ssd,
            DriveKind::Hdd => self.hdd,
            DriveKind::Network => self.network,
            DriveKind::Removable => false,
        }
    }
}

/// A drive the index could hold. Discs aren't.
#[derive(Clone, PartialEq, Debug)]
struct Drive {
    root: PathBuf,
    /// The volume's serial number (a share's name, hashed): what the user's choice for it is kept by, since its letter can
    /// change.
    id: String,
    /// "Games (D:)", or "Local Disk (D:)" for a drive with no name.
    name: String,
    kind: DriveKind,
    /// Roughly how many items it holds (`records`).
    expected: usize,
}

/// Which drives are indexed (Settings > Search index).
#[derive(Clone, PartialEq, Debug)]
struct Choices {
    kinds: Kinds,
    /// Drives switched on or off by themselves, by `Drive::id`.
    drives: Vec<(String, bool)>,
}

static CHOICES: Mutex<Choices> = Mutex::new(Choices { kinds: Kinds::DEFAULT, drives: Vec::new() });
/// The drives there are now, by letter, whether they're indexed or not (`sync`).
static KNOWN: Mutex<Vec<Drive>> = Mutex::new(Vec::new());

fn known() -> std::sync::MutexGuard<'static, Vec<Drive>> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether drive `id` is indexed: as the user set it, else by its kind.
pub fn indexed(id: &str, kind: DriveKind, kinds: Kinds, chosen: &[(String, bool)]) -> bool {
    chosen.iter().find(|c| c.0 == id).map_or_else(|| kinds.has(kind), |c| c.1)
}

/// The drives to index (settings loaded or saved). The index follows at once if it's running.
pub fn set_drives(kinds: Kinds, drives: &[(String, bool)]) {
    let changed = CHOICES.lock().is_ok_and(|mut c| {
        let new = Choices { kinds, drives: drives.to_vec() };
        let changed = *c != new;
        *c = new;
        changed
    });
    if changed {
        drives_changed();
    }
}

/// A drive came or went, or which are indexed changed: the index follows, on a thread.
pub fn drives_changed() {
    if STARTED.load(Ordering::Relaxed) {
        let _ = std::thread::Builder::new().name("index-drives".into()).spawn(sync);
    }
}

/// The drives there are: fixed and removable ones with something in them, and shares with a letter (which aren't asked
/// anything here: one that's gone takes long to say so). `before` saves asking about the same ones again.
fn find_drives(before: &[Drive]) -> Vec<Drive> {
    let mut out = Vec::new();
    for d in crate::explorer::drives_labelled(false) {
        let root = d.path;
        if let Some(share) = crate::explorer::share_of(&root) {
            out.push(Drive { root, id: share_id(&share), name: d.name, kind: DriveKind::Network, expected: REMOTE_GUESS });
            continue;
        }
        let wide = HSTRING::from(root.as_os_str());
        let removable = match unsafe { GetDriveTypeW(&wide) } {
            2 => true,  // DRIVE_REMOVABLE
            3 => false, // DRIVE_FIXED
            _ => continue,
        };
        let (mut label, mut serial) = ([0u16; 261], 0u32);
        if unsafe { windows::Win32::Storage::FileSystem::GetVolumeInformationW(&wide, Some(&mut label), Some(&mut serial), None, None, None) }.is_err() {
            continue; // an empty card reader, a locked drive
        }
        let label = String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]);
        let text = root.to_string_lossy();
        let letter = text.trim_end_matches('\\');
        let name = format!("{} ({letter})", if !label.is_empty() { &label } else if removable { "Removable Disk" } else { "Local Disk" });
        let id = format!("{serial:08X}");
        let (kind, expected) = match before.iter().find(|d| d.root == root && d.id == id) {
            Some(d) => (d.kind, d.expected),
            None => {
                let kind = if removable {
                    DriveKind::Removable
                } else if std::env::var("LOOKER_TEST_HDD").map_or_else(|_| crate::foldersize::spins(letter), |hdds| hdds.contains(&letter[..1])) {
                    DriveKind::Hdd
                } else {
                    DriveKind::Ssd
                };
                (kind, records(&root))
            }
        };
        out.push(Drive { root, id, name, kind, expected });
    }
    out
}

/// How many items a share is taken to hold: there's no asking.
const REMOTE_GUESS: usize = 200_000;

/// A share's id, from its name: a hash (FNV-1a), so the settings and the saved file's name don't spell it out.
fn share_id(share: &str) -> String {
    let h = share.to_lowercase().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016X}")
}

/// Brings the index in line with the drives there are and the user's choice of them: drives to index are added (from
/// their saved file, or walked), the others let go. A drive switched off loses its saved file; one unplugged keeps it, and is
/// caught up when it's back.
fn sync() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let generation = GENERATION.load(Ordering::Relaxed);
    let before = known().clone();
    let drives = find_drives(&before);
    let choices = CHOICES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let wanted: Vec<(&Drive, Option<PathBuf>)> =
        drives.iter().filter(|d| indexed(&d.id, d.kind, choices.kinds, &choices.drives)).map(|d| (d, file_for(&d.root, &d.id))).collect();
    // Looked at without holding the list: a drive being saved holds its own lock a while.
    let held: Vec<(Arc<RwLock<Volume>>, PathBuf, Option<PathBuf>, bool)> = volumes()
        .read()
        .map(|v| v.clone())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|vol| {
            let (root, file, stopped) = vol.read().ok().map(|v| (v.root.clone(), v.file.clone(), v.work.stop.is_set()))?;
            Some((vol, root, file, stopped))
        })
        .collect();
    let (keep, gone): (Vec<_>, Vec<_>) = held.into_iter().partition(|(_, root, file, stopped)| !stopped && wanted.iter().any(|(d, f)| d.root == *root && f == file));
    let added: Vec<Arc<RwLock<Volume>>> = wanted
        .iter()
        .filter(|(d, _)| !keep.iter().any(|k| k.1 == d.root))
        .map(|(d, file)| {
            let remote = d.kind == DriveKind::Network;
            // Until `watch` has it answering, a network drive is taken not to be.
            Arc::new(RwLock::new(Volume { remote, offline: remote, ..Volume::saved_or_new(d.root.clone(), file.clone()) }))
        })
        .collect();
    {
        let mut vols = volumes().write().unwrap();
        if !ENABLED.load(Ordering::Relaxed) || GENERATION.load(Ordering::Relaxed) != generation {
            return; // switched off meanwhile
        }
        vols.retain(|v| !gone.iter().any(|g| Arc::ptr_eq(&g.0, v)));
        vols.extend(added.iter().cloned());
        *known() = drives.clone();
    }
    for (vol, root, file, _) in &gone {
        let off = drives.iter().any(|d| d.root == *root && file_for(&d.root, &d.id) == *file) && !wanted.iter().any(|w| w.1 == *file);
        retire(vol, off);
    }
    // Switched off while it wasn't plugged in, or before its file was looked for.
    for d in drives.iter().filter(|d| !wanted.iter().any(|w| w.0.root == d.root)) {
        if let Some(f) = file_for(&d.root, &d.id) {
            let _ = std::fs::remove_file(old_file(&f));
            remove_saved(&f);
        }
    }
    for vol in added {
        let _ = std::thread::Builder::new().name("index-watch".into()).spawn(move || watch(&vol));
    }
    build_waiting();
}

/// `vol` is finished with: its threads stop and its items go, and with `delete` its saved file.
fn retire(vol: &Arc<RwLock<Volume>>, delete: bool) {
    if let Ok(v) = vol.read() {
        v.work.stop.set();
    }
    if let Ok(mut v) = vol.write() {
        let file = v.file.take();
        *v = Volume { dead: true, work: v.work.clone(), ..Volume::new(v.root.clone()) };
        if let Some(f) = file.filter(|_| delete) {
            remove_saved(&f);
        }
    }
}

/// Walks the drives waiting for their first walk, one at a time, on one thread for them all. Network drives go last.
fn build_waiting() {
    static BUILDING: Mutex<bool> = Mutex::new(false);
    let mut building = BUILDING.lock().unwrap();
    if *building {
        return;
    }
    let next = || {
        let vols = volumes().read().map(|v| v.clone()).unwrap_or_default();
        let waiting = |v: &Volume| !v.ready && !v.dead && !v.offline && !v.work.stop.is_set();
        let mut remote = None;
        for vol in vols {
            match vol.read().ok().filter(|v| waiting(v)).map(|v| v.remote) {
                Some(false) => return Some(vol),
                Some(true) if remote.is_none() => remote = Some(vol),
                _ => {}
            }
        }
        remote
    };
    let walk = move || {
        background();
        loop {
            // Looked for under the lock, so a drive added as this ends isn't missed.
            let vol = {
                let mut building = BUILDING.lock().unwrap();
                let Some(vol) = next() else {
                    *building = false;
                    return;
                };
                vol
            };
            build(&vol);
            // One drive in memory at a time while walking (unless a search wants it).
            if idle() {
                let _ = vol.write().map(|mut v| v.park());
            }
        }
    };
    *building = std::thread::Builder::new().name("index".into()).spawn(walk).is_ok();
}

/// Starts the index (once per run): each drive to index is loaded from its saved file and brought up to date, or walked,
/// and watched for changes from before either begins.
pub fn ensure_started() {
    if !ENABLED.load(Ordering::Relaxed) || std::env::var_os("LOOKER_NO_INDEX").is_some() || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let generation = GENERATION.load(Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("index-park".into()).spawn(move || {
        sync();
        let _ = std::thread::Builder::new().name("index-keep-up".into()).spawn(move || keep_up(generation));
        park_when_idle(generation);
    });
}

/// Lets each drive's items go once no search has used them for `PARK_AFTER` (and no catch-up is reading them).
/// Runs until the index is switched off.
fn park_when_idle(generation: usize) {
    loop {
        std::thread::sleep(PARK_TICK);
        if !ENABLED.load(Ordering::Relaxed) || GENERATION.load(Ordering::Relaxed) != generation {
            return;
        }
        if !idle() {
            continue;
        }
        for vol in volumes().read().map(|v| v.clone()).unwrap_or_default() {
            if vol.read().is_ok_and(|v| !v.parked && v.ready && !v.busy) {
                let _ = vol.write().map(|mut v| v.park());
            }
        }
    }
}

/// Walks `vol`'s drive into a fresh volume, swaps it in ready, and saves it.
fn build(vol: &Arc<RwLock<Volume>>) {
    let (root, work, remote) = {
        let v = vol.read().unwrap();
        (v.root.clone(), v.work.clone(), v.remote)
    };
    work.begin(WALKING);
    let mark = if remote { None } else { crate::usn::mark(&root) };
    let mut built = walk_drive(&root, &work);
    (built.base, built.as_of) = (mark, mark);
    if remote && !work.stop.is_set() && std::fs::metadata(&root).is_err() {
        // It went partway: walked again once it's back (`watch`).
        if let Ok(mut v) = vol.write() {
            v.offline = true;
        }
        work.end();
        return;
    }
    built.file = vol.read().unwrap().file.clone();
    finish_build(vol, built);
    work.end();
}

/// The drive at `root`, walked on a few background-mode threads. Stops short when `work` is told to.
fn walk_drive(root: &Path, work: &Work) -> Volume {
    let t = std::time::Instant::now();
    let root = root.to_path_buf();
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
                    if work.stop.is_set() {
                        return;
                    }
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
                    let read = read_folder(&dir);
                    if read.is_none() {
                        let mut v = fresh.lock().unwrap();
                        v.set_mtime(id, 0);
                        let inside = dir.strip_prefix(&root).unwrap_or(&dir).to_string_lossy().into_owned();
                        v.note_folder(&inside);
                    }
                    let items = read.unwrap_or_default();
                    let mut subdirs = Vec::new();
                    let folders = items.iter().filter(|i| i.1 & DIR != 0).count();
                    work.folders.fetch_add(folders, Ordering::Relaxed);
                    work.files.fetch_add(items.len() - folders, Ordering::Relaxed);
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
                        // The names already seen are held twice while it's walked.
                        let names = v.intern.as_ref().map_or(0, |m| m.capacity() * size_of::<(Box<str>, u32)>()) + v.names.len();
                        work.bytes.store(v.bytes() + names, Ordering::Relaxed);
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
    let mut built = fresh.into_inner().unwrap();
    built.shrink();
    built.ready = true;
    crate::trace::mark(format!("index {}: {} items, {} MB, {:.1} s", root.display(), built.len(), built.bytes() >> 20, t.elapsed().as_secs_f64()));
    built
}

/// `built` takes `vol`'s place.
fn finish_build(vol: &Arc<RwLock<Volume>>, built: Volume) {
    if vol.read().is_ok_and(|v| v.dead) {
        return; // switched off meanwhile
    }
    save(&built);
    let mut v = vol.write().unwrap();
    if v.dead {
        // Switched off as it was saved.
        if let Some(f) = &built.file {
            remove_saved(f);
        }
        return;
    }
    let (root, pending, stale) = (v.root.clone(), std::mem::take(&mut v.pending), v.stale);
    *v = Volume { work: v.work.clone(), remote: v.remote, offline: v.offline, checked: Some(std::time::Instant::now()), ..built };
    if stale {
        v.mark_stale(); // more changed meanwhile than was kept: the next search catches it up
    }
    take(&mut v, &root, pending);
    v.write_notes();
}

/// A folder's items: name, flags, modified date (folders), and whether to go into it (a folder, not a link). None when
/// the drive failed to say (a network drive that's gone); a folder that's gone or not ours to read has none.
fn read_folder(dir: &Path) -> Option<Vec<(String, u16, u64, bool)>> {
    let known = |e: &std::io::Error| matches!(e.raw_os_error(), Some(2 | 3 | 5));
    let mut items = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            for e in rd {
                let Ok(e) = e else { return None };
                let Ok(md) = e.metadata() else { continue };
                let link = e.file_type().is_ok_and(|t| t.is_symlink());
                items.push((e.file_name().to_string_lossy().into_owned(), flags_of(&md), md.last_write_time(), md.is_dir() && !link));
            }
        }
        Err(e) if known(&e) => {}
        Err(_) => return None,
    }
    Some(items)
}

/// Brings a loaded volume up to date: every folder whose modified date differs from the saved one is read again (its
/// new items added, folders among them walked whole; the ones gone marked), a folder gone is marked. Saved after if
/// anything changed. A network drive that isn't stale has only the folders it told of read, and one whose changes Windows'
/// log has, those. A `gentle` one looks at a folder at a time and waits while the PC is used.
fn refresh(vol: &Arc<RwLock<Volume>>, gentle: bool) {
    let t = std::time::Instant::now();
    let _busy = Busy(vol);
    if !ensure_loaded(vol, true) {
        return;
    }
    // Whatever goes stale from here (an overflow) needs another catch-up.
    let mut told: Option<Vec<Box<str>>> = None;
    let mut remote = false;
    let mut mark = None;
    if let Some((root, as_of)) = vol.read().ok().filter(|v| !v.remote).map(|v| (v.root.clone(), v.as_of)) {
        match as_of.and_then(|m| crate::usn::changed(&root, m)) {
            Some((dirs, now)) => (told, mark) = (Some(dirs.into_iter().map(Into::into).collect()), Some(now)),
            None => mark = crate::usn::mark(&root),
        }
    }
    if let Ok(mut v) = vol.write() {
        remote = v.remote;
        if remote {
            let dirty = std::mem::take(&mut v.dirty);
            told = (!v.stale).then(|| dirty.into_iter().collect());
        }
        v.stale = false;
    }
    // Ids and dates only: a path per folder (700,000 of them on one PC's drives) held at once cost ~80 MB.
    let (root, dirs, work) = {
        let v = vol.read().unwrap();
        let dirs: Vec<(u32, u64)> = match told {
            Some(told) => told.iter().filter_map(|d| v.find(d)).filter(|&id| v.shown_live(id)).map(|id| (id, 0)).collect(),
            None => v.mtimes.iter().filter(|(id, _)| v.shown_live(*id)).copied().collect(),
        };
        (v.root.clone(), dirs, v.work.clone())
    };
    work.begin(CATCHING_UP);
    let (looked, all) = (&AtomicUsize::new(0), dirs.len().max(1));
    // The folders' dates now, on a few background threads; paths made a batch at a time.
    let threads = if gentle { 1 } else { std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 6) };
    let chunk = dirs.len().div_ceil(threads).max(1);
    let gave_up = &AtomicBool::new(false);
    let changed: Vec<(u32, Option<u64>)> = std::thread::scope(|s| {
        let hs: Vec<_> = dirs
            .chunks(chunk)
            .map(|part| {
                let work = &work;
                s.spawn(move || {
                    background();
                    let mut out = Vec::new();
                    let mut from = std::time::Instant::now();
                    for batch in part.chunks(if gentle { 256 } else { 1024 }) {
                        if gentle {
                            rest(work, &mut from);
                        }
                        if gentle && !give_way(work) {
                            gave_up.store(true, Ordering::Relaxed);
                            break;
                        }
                        let paths: Vec<PathBuf> = match vol.read() {
                            Ok(v) if !v.dead && !v.parked && !v.work.stop.is_set() => batch.iter().map(|&(id, _)| v.path(id)).collect(),
                            _ => break,
                        };
                        for (&(id, saved), p) in batch.iter().zip(&paths) {
                            match std::fs::metadata(p) {
                                Ok(md) if md.last_write_time() == saved => {}
                                Ok(md) => out.push((id, Some(md.last_write_time()))),
                                Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) || !remote => out.push((id, None)),
                                Err(_) => {}
                            }
                        }
                        let n = looked.fetch_add(batch.len(), Ordering::Relaxed) + batch.len();
                        work.done.store((n as f64 / all as f64 * WHOLE) as usize, Ordering::Relaxed);
                    }
                    out
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    if work.stop.is_set() {
        return;
    }
    // A network drive that went meanwhile looks like one with everything deleted.
    let there = || !remote || std::fs::metadata(&root).is_ok();
    if !there() || gave_up.load(Ordering::Relaxed) {
        let _ = vol.write().map(|mut v| v.mark_stale());
        return;
    }
    let n = changed.len();
    let mut missed = false;
    let mut unread: Vec<PathBuf> = Vec::new();
    let mut done = 0usize;
    let mut from = std::time::Instant::now();
    let mut todo: VecDeque<(u32, Option<u64>)> = changed.into();
    let mut read: HashSet<u32> = HashSet::new();
    while let Some((id, now)) = todo.pop_front() {
        if work.stop.is_set() {
            return;
        }
        // (One that changed is found by its own date, and by its parent's reading.)
        if !read.insert(id) {
            continue;
        }
        done += 1;
        if gentle && done.is_multiple_of(64) {
            rest(&work, &mut from);
            if !give_way(&work) {
                let _ = vol.write().map(|mut v| v.mark_stale());
                return;
            }
        }
        let path = vol.read().unwrap().path(id);
        let items = if now.is_some() { read_folder(&path) } else { Some(Vec::new()) };
        let mut v = vol.write().unwrap();
        if v.dead || v.parked {
            return;
        }
        match (now, items) {
            (None, _) => v.mark_gone(id),
            (Some(m), Some(items)) => {
                // New folders are read in their turn; dated 0 until they have been.
                for f in v.reread(id, &path, &items, m) {
                    v.set_mtime(f.id, 0);
                    todo.push_back((f.id, Some(f.date)));
                }
            }
            (Some(_), None) => {
                v.set_mtime(id, 0);
                missed = true;
                unread.push(path);
            }
        }
    }
    crate::trace::mark(format!("index {} refreshed: {} of {} folders changed, {:.1} s", root.display(), n, dirs.len(), t.elapsed().as_secs_f64()));
    let there = !missed || there();
    let mut v = vol.write().unwrap();
    if v.dead {
        return;
    }
    if remote {
        // What it told of meanwhile isn't in yet: kept for the next.
        let late = std::mem::take(&mut v.dirty);
        if missed && !there || n > 0 && !v.save_clean() {
            v.mark_stale();
        } else {
            v.dirty = late;
            v.checked = Some(std::time::Instant::now());
        }
        return;
    }
    if v.stale {
        return; // more than it could be told of, meanwhile
    }
    v.as_of = mark;
    if n == 0 && v.dirty.is_empty() {
        v.base = mark;
    } else if !v.save_clean() && v.file.is_some() {
        v.mark_stale();
        return;
    }
    for p in unread {
        let inside = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().into_owned();
        v.note_folder(&inside);
    }
    v.write_notes();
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

/// Keeps `vol` current from its drive's change notifications, until it's told to stop or the drive goes. A network drive is
/// tried again until it's back.
fn watch(vol: &Arc<RwLock<Volume>>) {
    background();
    let Ok((work, remote)) = vol.read().map(|v| (v.work.clone(), v.remote)) else { return };
    loop {
        let t = std::time::Instant::now();
        watch_once(vol);
        // Lost after a while of working, it may be back at once; else it's left alone a little.
        let wait = if t.elapsed() > RETRY { std::time::Duration::from_secs(1) } else { RETRY };
        if !remote || work.stop.wait(wait) {
            return;
        }
        if let Ok(mut v) = vol.write() {
            v.mark_stale(); // what changed meanwhile went untold
        }
    }
}

/// `watch`, until the drive goes. An overflowed buffer marks `vol` stale.
fn watch_once(vol: &Arc<RwLock<Volume>>) {
    let (root, work, remote) = {
        let v = vol.read().unwrap();
        (v.root.clone(), v.work.clone(), v.remote)
    };
    let h = unsafe {
        CreateFileW(
            &HSTRING::from(root.as_os_str()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    if remote {
        if let Ok(mut v) = vol.write() {
            v.offline = h.is_err();
        }
        if h.is_ok() {
            build_waiting();
        }
    }
    let Ok(h) = h else { return };
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        unsafe {
            let _ = CloseHandle(h);
        }
        return;
    };
    let eject = if remote { None } else { Eject::new(h, work.clone()) };
    let mut ov = Box::new(OVERLAPPED { hEvent: ev, ..Default::default() });
    let mut buf = vec![0u64; if remote { REMOTE_BUFFER } else { WATCH_BUFFER } / 8];
    loop {
        let mut got = 0u32;
        // (Attributes: a file hidden, or shown again.)
        let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES;
        let ok = unsafe { ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, true, what, None, Some(&mut *ov), None) };
        if ok.is_err() {
            break;
        }
        let stopped = loop {
            let r = unsafe { WaitForMultipleObjects(&[work.stop.0, ev], false, if remote { RETRY.as_millis() as u32 } else { INFINITE }) };
            if r != WAIT_TIMEOUT {
                break r == WAIT_OBJECT_0;
            }
            // Its walk found it gone: opened afresh.
            if vol.read().is_ok_and(|v| v.offline) {
                break true;
            }
        };
        if stopped {
            unsafe {
                let _ = CancelIoEx(h, Some(&*ov));
                let _ = GetOverlappedResult(h, &*ov, &mut got, true);
            }
            break;
        }
        if unsafe { GetOverlappedResult(h, &*ov, &mut got, false) }.is_err() {
            break; // the drive went
        }
        if got == 0 {
            // Too much at once: the buffer overflowed. Stale: the next search catches it up from the folders' dates
            // in the background. Never walked here: this thread must keep reading (a walk on it missed minutes of
            // changes, so the buffer overflowed again and C: was walked over and over).
            let mut v = vol.write().unwrap();
            v.mark_stale();
            v.renamed_from = None;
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
        take(&mut v, &root, changes);
    }
    unsafe {
        let _ = CloseHandle(h);
        let _ = CloseHandle(ev);
    }
    if let Some(e) = eject {
        e.released();
    }
}

/// Lets a drive be ejected: Windows won't while anything has a folder of it open, as `watch` does. Windows asks before it
/// ejects (or locks) a drive, and the drive's `Volume` is stopped then, before the answer. If the drive is still there a
/// little later, it's taken up again.
struct Eject {
    asked: Box<Asked>,
    registration: HCMNOTIFICATION,
}

struct Asked {
    work: Arc<Work>,
    /// Set once the folder is closed.
    closed: Stop,
}

/// How long the drive is left alone after it asked.
const EJECT_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

impl Eject {
    fn new(h: HANDLE, work: Arc<Work>) -> Option<Eject> {
        let asked = Box::new(Asked { work, closed: Stop::default() });
        let filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
            u: CM_NOTIFY_FILTER_0 { DeviceHandle: CM_NOTIFY_FILTER_0_1 { hTarget: h } },
            ..Default::default()
        };
        let mut registration = HCMNOTIFICATION::default();
        let r = unsafe { CM_Register_Notification(&filter, Some(&*asked as *const Asked as *const _), Some(on_eject), &mut registration) };
        if r != CR_SUCCESS {
            crate::trace::mark(format!("index: a drive's eject isn't told of ({})", r.0));
            return None;
        }
        Some(Eject { asked, registration })
    }

    /// The folder is closed: Windows gets its answer, and `Asked` goes once nothing is using it.
    fn released(self) {
        self.asked.closed.set();
        unsafe {
            let _ = CM_Unregister_Notification(self.registration); // waits for `on_eject` to end
        }
    }
}

unsafe extern "system" fn on_eject(_: HCMNOTIFICATION, context: *const core::ffi::c_void, action: CM_NOTIFY_ACTION, data: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
    let asked = unsafe { &*(context as *const Asked) };
    let locks = action == CM_NOTIFY_ACTION_DEVICECUSTOMEVENT && !data.is_null() && unsafe { (*data).u.DeviceHandle.EventGuid } == GUID_IO_VOLUME_LOCK;
    if action == CM_NOTIFY_ACTION_DEVICEQUERYREMOVE || locks {
        asked.work.stop.set();
        unsafe {
            WaitForSingleObject(asked.closed.0, 2000);
        }
        let _ = std::thread::Builder::new().name("index-drives".into()).spawn(|| {
            std::thread::sleep(EJECT_WAIT);
            drives_changed();
        });
    }
    0
}

/// Changes the drive told of, into `v`.
fn take(v: &mut Volume, root: &Path, changes: Vec<(u32, String)>) {
    v.heard = true;
    if !v.ready {
        if v.pending.len() + changes.len() > PENDING_MAX {
            v.pending = Vec::new();
            v.mark_stale();
        } else if !v.stale {
            v.pending.extend(changes);
        }
        return;
    }
    for (action, rel) in changes {
        if v.parked || v.remote {
            v.note(&rel);
            v.renamed_from = None;
        } else if apply(v, root, action, &rel) {
            v.note(&rel);
        }
    }
}

fn split(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('\\') {
        Some((dir, name)) => (dir, name),
        None => ("", rel),
    }
}

/// One change, by path relative to the root. The folders it touches are dated 0 (read again on the next start: the
/// saved file isn't rewritten for each change). False when it's nothing the index holds (some other attribute).
fn apply(v: &mut Volume, root: &Path, action: u32, rel: &str) -> bool {
    let (dir, name) = split(rel);
    match windows::Win32::Storage::FileSystem::FILE_ACTION(action) {
        FILE_ACTION_ADDED => {
            let Some(parent) = v.find(dir) else { return true };
            v.set_mtime(parent, 0);
            if v.child_again(parent, name).is_some() {
                return true;
            }
            let path = root.join(rel);
            let Ok(md) = std::fs::symlink_metadata(&path) else { return true };
            let id = v.add(parent, name, flags_of(&md));
            // A folder moved in from elsewhere arrives full: its contents too.
            if md.is_dir() {
                v.set_mtime(id, 0);
                if md.file_attributes() & 0x400 == 0 {
                    walk_into(v, id, &path, ARRIVES_MAX);
                }
            }
        }
        FILE_ACTION_MODIFIED => {
            let Some(i) = v.find(dir).and_then(|d| v.child_again(d, name)) else { return false };
            let Ok(md) = std::fs::symlink_metadata(root.join(rel)) else { return false };
            let (was, now) = (v.entries[i as usize].flags, flags_of(&md));
            if was == now {
                return false;
            }
            v.set_flags(i, now);
        }
        FILE_ACTION_REMOVED => {
            if let Some(i) = v.find(dir).and_then(|d| v.child_again(d, name)) {
                let p = v.entries[i as usize].parent;
                v.mark_gone(i);
                v.set_mtime(p, 0);
            }
        }
        FILE_ACTION_RENAMED_OLD_NAME => v.renamed_from = v.find(dir).and_then(|d| v.child_again(d, name)),
        FILE_ACTION_RENAMED_NEW_NAME => {
            if let (Some(i), Some(parent)) = (v.renamed_from.take(), v.find(dir)) {
                let old = v.entries[i as usize].parent;
                v.set_mtime(old, 0);
                v.set_mtime(parent, 0);
                // Moved during the first walk, it can have been seen in both places.
                if v.child_again(parent, name).is_some_and(|c| c != i) {
                    v.mark_gone(i);
                } else {
                    v.rename(i, parent, name);
                }
            } else {
                apply(v, root, FILE_ACTION_ADDED.0, rel);
            }
        }
        _ => {}
    }
    true
}

/// Indexes a folder that arrived with things in it (small: done under the lock, depth-first). Of a big one, the first
/// `most` items: the drive is `stale` then, and the catch-up reads the folders left, dated 0 with those they're in so it
/// finds them.
fn walk_into(v: &mut Volume, id: u32, dir: &Path, most: usize) {
    let top = id;
    let mut stack = vec![(id, dir.to_path_buf(), v.mtime(id).unwrap_or(0))];
    let mut n = 0usize;
    while let Some((id, dir, date)) = stack.pop() {
        if n >= most {
            for id in stack.iter().map(|s| s.0).chain([id]) {
                let mut at = id;
                loop {
                    v.set_mtime(at, 0);
                    if at == top || at == 0 {
                        break;
                    }
                    at = v.entries[at as usize].parent;
                }
            }
            v.mark_stale();
            return;
        }
        for (name, flags, mtime, walk) in read_folder(&dir).unwrap_or_default() {
            let c = v.add(id, &name, flags);
            if flags & DIR != 0 {
                v.set_mtime(c, mtime);
            }
            if walk {
                stack.push((c, dir.join(&name), mtime));
            }
            n += 1;
        }
        v.set_mtime(id, date);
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
    // As `Query::matches`: kind:folder and other kinds together is a folder or one of those files.
    if dir {
        return q.folders || q.exts.is_empty();
    }
    if q.exts.is_empty() {
        return !q.folders;
    }
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    q.exts.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// The matches under `roots` (one folder, or every drive), with their sizes and dates read now, and the roots that
/// aren't indexed (a USB stick, a drive still being walked), which the caller walks. None when none is.
pub fn search(roots: &[PathBuf], q: &Query) -> Option<(Vec<Row>, Vec<PathBuf>)> {
    touch();
    let vols = volumes().read().ok()?.clone();
    // Which drives, and where in each a folder search starts.
    let mut plan: Vec<(Arc<RwLock<Volume>>, u32)> = Vec::new();
    let mut left: Vec<PathBuf> = Vec::new();
    for r in roots {
        let found = (|| {
            let vol = vols.iter().find(|v| v.read().is_ok_and(|v| v.ready && crate::explorer::within(r, &v.root)))?.clone();
            if !ensure_loaded(&vol, false) {
                return None;
            }
            let start = {
                let v = vol.read().ok()?;
                let rel = r.strip_prefix(&v.root).ok()?.to_string_lossy().into_owned();
                v.find(&rel)?
            };
            Some((vol, start))
        })();
        match found {
            Some(f) => plan.push(f),
            None => left.push(r.clone()),
        }
    }
    if plan.is_empty() {
        return None;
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
    Some((rows, left))
}

/// What the command palette's search of the whole computer found (`quick_find`).
#[derive(Default, Debug)]
pub struct Found {
    /// The best matches, best first: path and whether it's a folder.
    pub hits: Vec<(PathBuf, bool)>,
    /// Every match on the drives searched.
    pub total: usize,
    /// Drives searched, and drives the index covers (the others are still being walked the first time).
    pub ready: usize,
    pub drives: usize,
}

impl Volume {
    /// The `keep` best matches here by `rank` (higher first; each item's name, whether it's a folder and how deep it
    /// is), and how many match. `path_words` must each be in the item's whole path (lower case, `\`). None when
    /// `cancelled` says so partway.
    fn best(&self, q: &Query, path_words: &[String], keep: usize, rank: &(dyn Fn(&str, bool, u32) -> u32 + Sync), cancelled: &(dyn Fn() -> bool + Sync)) -> Option<(Vec<(u32, u32)>, usize)> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        let n = self.entries.len();
        let threads = std::thread::available_parallelism().map_or(4, |t| t.get()).clamp(1, 8);
        let chunk = n.div_ceil(threads).max(1);
        let parts: Vec<Option<(BinaryHeap<Reverse<(u32, Reverse<u32>)>>, usize)>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    s.spawn(move || {
                        let mut heap: BinaryHeap<Reverse<(u32, Reverse<u32>)>> = BinaryHeap::with_capacity(keep + 1);
                        let mut total = 0usize;
                        for i in (t * chunk).max(1)..((t + 1) * chunk).min(n) {
                            if i % 65_536 == 0 && cancelled() {
                                return None;
                            }
                            let e = &self.entries[i];
                            let dir = e.flags & DIR != 0;
                            if e.flags & GONE != 0 || !matches(q, self.name(i as u32), dir) {
                                continue;
                            }
                            // Still there, not hidden away, and how deep.
                            let Some(depth) = self.depth_shown(i as u32) else { continue };
                            if !path_words.is_empty() {
                                let p = self.path(i as u32).to_string_lossy().to_lowercase();
                                if !path_words.iter().all(|w| p.contains(w.as_str())) {
                                    continue;
                                }
                            }
                            total += 1;
                            let r = rank(self.name(i as u32), dir, depth);
                            if heap.len() < keep {
                                heap.push(Reverse((r, Reverse(i as u32))));
                            } else if heap.peek().is_some_and(|Reverse((low, _))| r > *low) {
                                heap.pop();
                                heap.push(Reverse((r, Reverse(i as u32))));
                            }
                        }
                        Some((heap, total))
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        let mut all: Vec<(u32, u32)> = Vec::new();
        let mut total = 0;
        for p in parts {
            let (heap, t) = p?;
            total += t;
            all.extend(heap.into_iter().map(|Reverse((r, Reverse(i)))| (r, i)));
        }
        all.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        all.truncate(keep);
        Some((all, total))
    }

    /// How many folders down item `i` is, if it and every folder above it are still there and (with Hidden files
    /// off) none is hidden.
    fn depth_shown(&self, mut i: u32) -> Option<u32> {
        let mut depth = 0;
        loop {
            let e = &self.entries[i as usize];
            if e.flags & GONE != 0 {
                return None;
            }
            if i == 0 {
                return Some(depth);
            }
            let attrs = if e.flags & HIDDEN != 0 { 2 } else { 0 } | if e.flags & SYSTEM != 0 { 4 } else { 0 };
            if crate::explorer::left_out(attrs) {
                return None;
            }
            depth += 1;
            i = e.parent;
        }
    }
}

/// The command palette's search of every indexed drive (`quickfind.rs`): the `keep` best matches by
/// `rank`, from what's loaded now (a drive still being walked the first time is left out; one parked is loaded).
/// Nothing is read from disk but parked drives' index files. None when cancelled, or the index is off.
pub fn quick_find(q: &Query, path_words: &[String], keep: usize, rank: &(dyn Fn(&str, bool, u32) -> u32 + Sync), cancelled: &(dyn Fn() -> bool + Sync)) -> Option<Found> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    touch();
    let vols = volumes().read().ok()?.clone();
    let mut found = Found { drives: vols.iter().filter(|v| v.read().is_ok_and(|v| !v.offline)).count(), ..Found::default() };
    let mut ranked: Vec<(u32, PathBuf, bool)> = Vec::new();
    for vol in vols {
        if cancelled() {
            return None;
        }
        if !ensure_loaded(&vol, false) {
            continue;
        }
        let Ok(v) = vol.read() else { continue };
        if !v.ready || v.parked {
            continue;
        }
        found.ready += 1;
        let (best, total) = v.best(q, path_words, keep, rank, cancelled)?;
        found.total += total;
        ranked.extend(best.into_iter().map(|(r, i)| (r, v.path(i), v.entries[i as usize].flags & DIR != 0)));
    }
    // Drives in turn, best first across them (shorter paths among equals).
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.as_os_str().len().cmp(&b.1.as_os_str().len())));
    ranked.truncate(keep);
    found.hits = ranked.into_iter().map(|(_, p, d)| (p, d)).collect();
    Some(found)
}

/// Loads every indexed drive in the background (the palette opened: its first search answers without waiting for
/// the files), and starts the index if it isn't yet.
pub fn warm() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    ensure_started();
    touch();
    let _ = std::thread::Builder::new().name("index-warm".into()).spawn(|| {
        for vol in volumes().read().map(|v| v.clone()).unwrap_or_default() {
            ensure_loaded(&vol, false);
        }
    });
}

/// Whether searching This PC includes network drive `root`: its index is ready, so it needn't be walked.
pub fn holds(root: &Path) -> bool {
    let vols = volumes().try_read().map(|v| v.clone()).unwrap_or_default();
    vols.iter().any(|v| v.try_read().is_ok_and(|v| v.root == root && v.ready && !v.offline))
}

/// How far indexing has got: drives ready, drives in all, items indexed.
pub fn progress() -> (usize, usize, usize) {
    let mut vols = volumes().read().map(|v| v.clone()).unwrap_or_default();
    vols.retain(|v| v.read().is_ok_and(|v| !v.offline));
    let ready = vols.iter().filter(|v| v.read().is_ok_and(|v| v.ready)).count();
    let items = vols.iter().map(|v| v.read().map_or(0, |v| v.len())).sum();
    (ready, vols.len(), items)
}

// --- What Settings > Search index shows ---------------------------------------------------------------------------

/// The kinds of file counted, in the order they're shown.
pub const KINDS: [&str; 7] = ["Pictures", "Videos", "Audio", "Documents", "Text and code", "Archives", "Other"];

/// What's in a drive's saved index.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Tally {
    pub files: usize,
    pub folders: usize,
    pub kinds: [usize; KINDS.len()],
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DriveState {
    /// Its first walk hasn't started: the drives go one at a time.
    Waiting,
    /// Walked for the first time, how far (0..1).
    Indexing(f32),
    /// Its folders' dates being checked for changes, how far (0..1).
    Checking(f32),
    Ready,
    /// Ready, but it may lack changes made while Looker was closed: the next search checks.
    Behind,
    /// A network drive that isn't answering.
    Offline,
    /// Not indexed: switched off, or its kind isn't unless it's switched on.
    Off,
}

#[derive(Clone, PartialEq, Debug)]
pub struct DriveStat {
    pub root: PathBuf,
    /// "Local Disk (C:)".
    pub name: String,
    pub id: String,
    pub kind: DriveKind,
    pub state: DriveState,
    /// Counted from the saved index, or while it's first walked, what has been found so far (no kinds then).
    pub tally: Tally,
    /// It has been counted (an empty drive's tally is all zeros too).
    pub counted: bool,
    /// The saved file's size and when it was written.
    pub disk: u64,
    pub saved: Option<std::time::SystemTime>,
    pub memory: usize,
    /// Roughly how many items it holds, known before it's walked (`records`).
    pub expected: usize,
}

#[derive(Clone, Default, Debug)]
pub struct Overview {
    pub drives: Vec<DriveStat>,
    /// Goes up each time the drives' figures change; 0 before the first look.
    pub version: u64,
}

static OVERVIEW: Mutex<Option<Overview>> = Mutex::new(None);
static LOOKING: AtomicBool = AtomicBool::new(false);
type Tallies = HashMap<PathBuf, (std::time::SystemTime, Tally)>;
/// Each drive's counts, and the date of the saved file they're from.
static TALLIES: Mutex<Option<Tallies>> = Mutex::new(None);

/// The figures as last looked at (`look_again`).
pub fn overview() -> Overview {
    OVERVIEW.lock().ok().and_then(|o| o.clone()).unwrap_or_default()
}

/// Looks at the drives again on a thread (a drive being loaded or saved holds its lock a while), and repaints `hwnd` if
/// what it shows (`seen`, an `Overview::version`) has changed.
pub fn look_again(hwnd: windows::Win32::Foundation::HWND, seen: u64) {
    if LOOKING.swap(true, Ordering::Relaxed) {
        return;
    }
    let hwnd = hwnd.0 as isize;
    let look = move || {
        let repaint = || unsafe {
            if overview().version != seen {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(windows::Win32::Foundation::HWND(hwnd as _)), None, false);
            }
        };
        // At once, then again with each drive counted (a second or so for millions of files).
        let uncounted = gather();
        repaint();
        for (root, file, date) in uncounted {
            let tally = Volume::load(&file, &root).map(|v| v.tally()).unwrap_or_default();
            if let Ok(mut t) = TALLIES.lock() {
                t.get_or_insert_default().insert(root, (date, tally));
            }
            gather();
            repaint();
        }
        LOOKING.store(false, Ordering::Relaxed);
    };
    if std::thread::Builder::new().name("index-stats".into()).spawn(look).is_err() {
        LOOKING.store(false, Ordering::Relaxed);
    }
}

/// Every drive's figures into `OVERVIEW`. Returns the drives whose saved file hasn't been counted since it was written.
fn gather() -> Vec<(PathBuf, PathBuf, std::time::SystemTime)> {
    let before = overview();
    let vols: HashMap<PathBuf, Arc<RwLock<Volume>>> =
        volumes().read().map(|v| v.clone()).unwrap_or_default().into_iter().filter_map(|vol| vol.read().ok().map(|v| v.root.clone()).map(|r| (r, vol))).collect();
    let mut uncounted = Vec::new();
    let mut drives = Vec::new();
    let there = known().clone();
    for Drive { root, id, name, kind, expected } in there {
        let v = match vols.get(&root).map(|v| v.read()) {
            Some(Ok(v)) => v,
            _ => {
                drives.push(DriveStat { root, name, id, kind, state: DriveState::Off, tally: Tally::default(), counted: false, disk: 0, saved: None, memory: 0, expected });
                continue;
            }
        };
        let found = Tally { files: v.work.files.load(Ordering::Relaxed), folders: v.work.folders.load(Ordering::Relaxed), ..Default::default() };
        let state = match v.work.doing.load(Ordering::Relaxed) {
            WALKING => DriveState::Indexing(walked(found.files + found.folders, expected)),
            CATCHING_UP => DriveState::Checking((v.work.done.load(Ordering::Relaxed) as f64 / WHOLE).min(1.0) as f32),
            _ if v.offline => DriveState::Offline,
            _ if !v.ready => DriveState::Waiting,
            _ if v.stale || v.remote && !v.dirty.is_empty() => DriveState::Behind,
            _ => DriveState::Ready,
        };
        let (file, memory, ready) = (v.file.clone(), v.bytes() + v.work.bytes.load(Ordering::Relaxed), v.ready);
        drop(v);
        let md = file.as_deref().filter(|_| ready).and_then(|f| std::fs::metadata(f).ok());
        let saved = md.as_ref().and_then(|m| m.modified().ok());
        let mut tally = found;
        let mut counted = found != Tally::default();
        if ready {
            let known = TALLIES.lock().ok().and_then(|t| t.as_ref()?.get(&root).copied());
            // The counts of an older file stand until the new one's are in.
            tally = known.map_or(found, |k| k.1);
            counted |= known.is_some();
            if let (Some(date), Some(f)) = (saved, file)
                && known.is_none_or(|k| k.0 != date)
            {
                uncounted.push((root.clone(), f, date));
            }
        }
        drives.push(DriveStat { root, name, id, kind, state, tally, counted, disk: md.map_or(0, |m| m.len()), saved, memory, expected });
    }
    if let Ok(mut o) = OVERVIEW.lock()
        && (before.version == 0 || before.drives != drives)
    {
        *o = Some(Overview { drives, version: before.version + 1 });
    }
    uncounted
}

/// Roughly how many items a drive holds: its file table's records, which Windows tells anyone who asks through the root
/// folder (the volume itself wants an administrator). Some are free or Windows' own: drives measured had 62-90 % as many
/// items. A guess for a drive that isn't NTFS.
fn records(root: &Path) -> usize {
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};
    const GUESS: usize = 1_000_000;
    unsafe {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let Ok(h) = CreateFileW(&HSTRING::from(root.as_os_str()), 0, share, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) else { return GUESS };
        let mut d = NTFS_VOLUME_DATA_BUFFER::default();
        let mut got = 0u32;
        let ok = DeviceIoControl(h, FSCTL_GET_NTFS_VOLUME_DATA, None, 0, Some(&mut d as *mut _ as *mut _), size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32, Some(&mut got), None);
        let _ = CloseHandle(h);
        if ok.is_err() || d.BytesPerFileRecordSegment == 0 {
            return GUESS;
        }
        ((d.MftValidDataLength as u64 / d.BytesPerFileRecordSegment as u64) as usize).max(1)
    }
}

/// How far a walk that has found `n` items is (0..1), for a drive with `records`. Even up to 80 %, then slower and
/// slower short of the end, since the drive may hold more than reckoned.
fn walked(n: usize, records: usize) -> f32 {
    let x = n as f64 / (records.max(1) as f64 * 0.85);
    let v = if x < 0.8 { x } else { 0.8 + 0.19 * (1.0 - (-(x - 0.8) / 0.19).exp()) };
    v as f32
}

/// A file's place in `KINDS`, by its extension.
fn kind_of(ext: &str) -> usize {
    use crate::filetypes::Kind;
    match Kind::of(ext) {
        Some(Kind::Images | Kind::Raw) => 0,
        Some(Kind::Videos) => 1,
        Some(Kind::Audio) => 2,
        Some(Kind::Pdf | Kind::Office) => 3,
        Some(Kind::Text) => 4,
        Some(Kind::Archives) => 5,
        Some(Kind::Models) | None => 6,
    }
}

impl Volume {
    /// Its live items counted (the drive itself isn't one).
    fn tally(&self) -> Tally {
        let mut t = Tally::default();
        // Whether each item and every folder above it are still there: 0 not known yet, 1 yes, 2 no.
        let mut live = vec![0u8; self.entries.len()];
        live[0] = 1;
        let mut kinds: HashMap<&str, usize> = HashMap::new();
        let mut chain = Vec::new();
        for i in 1..self.entries.len() {
            let mut at = i;
            while live[at] == 0 {
                if self.entries[at].flags & GONE != 0 {
                    live[at] = 2;
                    break;
                }
                chain.push(at);
                live[at] = 2; // a loop in a damaged file ends here
                at = self.entries[at].parent as usize;
            }
            let is = live[at];
            for c in chain.drain(..) {
                live[c] = is;
            }
            if is != 1 {
                continue;
            }
            if self.entries[i].flags & DIR != 0 {
                t.folders += 1;
                continue;
            }
            t.files += 1;
            let ext = self.name(i as u32).rsplit_once('.').map_or("", |(_, e)| e);
            t.kinds[*kinds.entry(ext).or_insert_with(|| kind_of(ext))] += 1;
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives_go_by_kind_unless_set() {
        use DriveKind::*;
        let set = [("AA".to_string(), true), ("BB".to_string(), false)];
        let hdds = |hdd| Kinds { hdd, ..Kinds::DEFAULT };
        // A hard drive switched on by itself is indexed with HDDs off, and one switched off isn't with HDDs on.
        assert_eq!([Ssd, Hdd, Network, Removable].map(|k| indexed("CC", k, hdds(false), &set)), [true, false, false, false]);
        assert_eq!([Ssd, Hdd, Network, Removable].map(|k| indexed("CC", k, hdds(true), &set)), [true, true, false, false]);
        assert!(indexed("AA", Hdd, hdds(false), &set) && indexed("AA", Removable, hdds(false), &set));
        assert!(!indexed("BB", Hdd, hdds(true), &set) && !indexed("BB", Ssd, hdds(true), &set));
    }

    /// A network drive's changes are only noted under the lock, and its catch-up reads just those folders (new ones whole).
    /// While it isn't answering, searches do without its index and nothing in it is taken for deleted.
    #[test]
    fn network_drives_catch_up_from_what_they_told() {
        let root = std::env::temp_dir().join(format!("looker-index-remote-{}", std::process::id()));
        let away = root.with_extension("away");
        // (Another run's, whose process number came round again: the rename below ran into it.)
        let _ = std::fs::remove_dir_all(&away);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a").join("gone.txt"), b"x").unwrap();
        let file = std::env::temp_dir().join(format!("looker-index-remote-{}.lkix", std::process::id()));
        let vol = Arc::new(RwLock::new(Volume { remote: true, file: Some(file), ..Volume::new(root.clone()) }));
        build(&vol);
        std::fs::remove_file(root.join("a").join("gone.txt")).unwrap();
        std::fs::create_dir_all(root.join("a").join("new").join("deep")).unwrap();
        std::fs::write(root.join("a").join("new").join("deep").join("added.txt"), b"x").unwrap();
        take(&mut vol.write().unwrap(), &root, vec![(FILE_ACTION_ADDED.0, "a\\new".into()), (FILE_ACTION_REMOVED.0, "a\\gone.txt".into())]);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["gone.txt"]);
        refresh(&vol, false);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["added.txt"]);
        assert!(vol.read().unwrap().dirty.is_empty() && !vol.read().unwrap().stale);

        std::fs::rename(&root, &away).unwrap();
        vol.write().unwrap().mark_stale();
        refresh(&vol, false);
        assert!(vol.read().unwrap().stale);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["added.txt"]);
        watch_once(&vol);
        assert!(vol.read().unwrap().offline && !ensure_loaded(&vol, false));
        let _ = std::fs::remove_dir_all(&away);
    }

    /// Changed while Looker was closed: Windows' log names the folders, the parked drive notes them without loading, and
    /// they're in when it's next loaded. The place in the log and the notes outlive a restart.
    #[test]
    fn follows_the_log_after_a_restart() {
        let root = std::env::temp_dir().join(format!("looker-index-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("gone.txt"), b"x").unwrap();
        let file = std::env::temp_dir().join(format!("looker-index-follow-{}.lkix", std::process::id()));
        remove_saved(&file);
        if crate::usn::mark(&root).is_none() {
            return; // not NTFS
        }
        let start = || Arc::new(RwLock::new(Volume::saved_or_new(root.clone(), Some(file.clone()))));
        let vol = start();
        build(&vol);
        std::fs::remove_file(root.join("a").join("gone.txt")).unwrap();
        std::fs::create_dir_all(root.join("a").join("b").join("new")).unwrap();
        std::fs::write(root.join("a").join("b").join("new").join("added.txt"), b"x").unwrap();
        let vol = start();
        assert!(vol.read().unwrap().stale && follow(&vol));
        {
            let v = vol.read().unwrap();
            assert!(v.parked && !v.stale && v.dirty.contains("a") && v.dirty.contains(r"a\b"));
        }
        // Closed again before anything read them.
        std::fs::write(root.join("later.txt"), b"x").unwrap();
        let vol = start();
        assert!(ensure_loaded(&vol, false) && !vol.read().unwrap().stale);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["added.txt", "later.txt"]);
        // An overflow forgets the notes: back to where the file was right.
        std::fs::remove_file(root.join("later.txt")).unwrap();
        vol.write().unwrap().mark_stale();
        refresh(&vol, true);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["added.txt"]);
        // A log that's been made afresh is no use: the folders' dates are.
        std::fs::write(root.join("last.txt"), b"x").unwrap();
        {
            let mut v = vol.write().unwrap();
            v.base = Some(crate::usn::Mark { journal: 1, at: 0 });
            v.mark_stale();
        }
        assert!(!follow(&vol));
        refresh(&vol, false);
        let v = vol.read().unwrap();
        assert_eq!(live_names(&v, "txt"), ["added.txt", "last.txt"]);
        assert!(!v.stale && v.base == v.as_of && v.base.is_some_and(|b| b.journal != 1));
    }

    #[test]
    fn shares_go_by_name_whatever_the_case() {
        assert_eq!(share_id(r"\\NAS\Films"), share_id(r"\\nas\films"));
        assert_ne!(share_id(r"\\nas\films"), share_id(r"\\nas\music"));
    }

    /// The watcher hears of changes, can be told of an eject, and lets go of its folder when it's stopped.
    #[test]
    fn watches_until_stopped() {
        let root = std::env::temp_dir().join(format!("looker-index-watch-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        build(&vol);
        let w = vol.clone();
        let h = std::thread::spawn(move || watch(&w));
        let heard = (0..100).any(|i| {
            std::fs::write(root.join(format!("new {i}.txt")), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
            !live_names(&vol.read().unwrap(), "new").is_empty()
        });
        assert!(heard);
        let stop = vol.read().unwrap().work.clone();
        stop.stop.set();
        h.join().unwrap();
    }

    #[test]
    fn retired_drives_let_go_of_everything() {
        let root = std::env::temp_dir().join(format!("looker-index-retire-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"x").unwrap();
        let file = std::env::temp_dir().join(format!("looker-index-retire-{}.lkix", std::process::id()));
        for delete in [false, true] {
            let vol = Arc::new(RwLock::new(Volume { file: Some(file.clone()), ..Volume::new(root.clone()) }));
            build(&vol);
            assert!(file.exists());
            retire(&vol, delete);
            assert_eq!(file.exists(), !delete);
            // A walk that ends after it changes nothing.
            build(&vol);
            assert!(vol.read().unwrap().dead && !vol.read().unwrap().ready);
            assert_eq!(file.exists(), !delete);
        }
    }

    #[test]
    fn counts_what_is_there() {
        let mut v = Volume::new(PathBuf::from("Q:\\"));
        let a = v.add(0, "a", DIR);
        let b = v.add(a, "b", DIR);
        v.add(b, "photo.JPG", 0);
        v.add(b, "clip.mp4", 0);
        let gone = v.add(0, "gone", DIR);
        let inner = v.add(gone, "inner", DIR);
        v.add(inner, "song.mp3", 0);
        v.add(0, "readme", 0);
        v.mark_gone(gone);
        let t = v.tally();
        assert_eq!((t.files, t.folders), (3, 2));
        assert_eq!(t.kinds, [1, 1, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn walk_progress_never_reaches_the_end() {
        let at: Vec<f32> = (0..=40).map(|k| walked(k * 100, 1000)).collect();
        assert!(at.windows(2).all(|w| w[0] <= w[1]));
        assert!((walked(425, 1000) - 0.5).abs() < 0.001);
        assert!(at[0] == 0.0 && at[40] < 1.0);
    }

    /// How evenly the first walk's progress climbs: each tenth of the time, and what it said then.
    /// Run: `cargo test --profile fast -- --ignored --nocapture walk_progress`.
    #[test]
    #[ignore]
    fn walk_progress() {
        let root = std::env::var_os("LOOKER_INDEX_ROOT").map_or(PathBuf::from("C:\\"), PathBuf::from);
        let (work, all) = (Work::default(), records(&root));
        let mut seen = Vec::new();
        std::thread::scope(|s| {
            let h = s.spawn(|| walk_drive(&root, &work).len());
            while !h.is_finished() {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let n = work.files.load(Ordering::Relaxed) + work.folders.load(Ordering::Relaxed);
                seen.push(((walked(n, all) * 100.0) as usize, n));
            }
        });
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
        println!("{}: {:.1} s", root.display(), seen.len() as f32 * 0.05);
        for k in 1..=10 {
            let (pc, n) = seen[(seen.len() * k / 10).saturating_sub(1)];
            println!("  {k}0 % of the time: {pc} %, {n} items");
        }
    }

    fn live_names(v: &Volume, q: &str) -> Vec<String> {
        let q = Query::parse(q);
        let mut n: Vec<String> = (1..v.len() as u32).filter(|&i| v.shown_live(i) && matches(&q, v.name(i), false)).map(|i| v.name(i).to_string()).collect();
        n.sort();
        n
    }

    /// The palette's lookup: the best matches by rank, a count of all, and path words.
    #[test]
    fn finds_the_best_matches() {
        let root = std::env::temp_dir().join(format!("looker-quickfind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("deep").join("er").join("looker")).unwrap();
        std::fs::create_dir_all(root.join("looker")).unwrap();
        std::fs::write(root.join("looker").join("my looker notes.txt"), b"x").unwrap();
        std::fs::write(root.join("deep").join("Looker.exe"), b"x").unwrap();
        std::fs::write(root.join("other.txt"), b"x").unwrap();
        let mut start = Volume::new(root.clone());
        start.intern = Some(HashMap::new());
        let vol = Arc::new(RwLock::new(start));
        build(&vol);
        let v = vol.read().unwrap();
        let (q, path_words) = crate::quickfind::parse("looker");
        let whole = q.words.join(" ");
        let rank = |n: &str, d: bool, depth: u32| crate::quickfind::rank(n, &q.words, &whole, d, depth);
        let (best, total) = v.best(&q, &path_words, 3, &rank, &|| false).unwrap();
        assert_eq!(total, 4);
        let paths: Vec<PathBuf> = best.iter().map(|&(_, i)| v.path(i)).collect();
        // The name typed first; a folder down beats the same name further down.
        assert_eq!(paths, vec![root.join("looker"), root.join("deep").join("Looker.exe"), root.join("deep").join("er").join("looker")]);
        let (q, path_words) = crate::quickfind::parse("deep\\er\\ looker");
        let (best, total) = v.best(&q, &path_words, 10, &rank, &|| false).unwrap();
        assert_eq!(total, 1);
        assert_eq!(v.path(best[0].1), root.join("deep").join("er").join("looker"));
        assert!(v.best(&q, &path_words, 10, &rank, &|| true).is_none_or(|(_, t)| t <= 1));
        drop(v);
        let _ = std::fs::remove_dir_all(&root);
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
        std::fs::write(root.join("a").join("new photo.png"), b"x").unwrap();
        std::fs::rename(root.join("a").join("b"), root.join("a").join("trip")).unwrap();
        std::fs::remove_file(root.join("notes.txt")).unwrap();
        {
            let mut v = vol.write().unwrap();
            apply(&mut v, &root, FILE_ACTION_ADDED.0, r"a\new photo.png");
            apply(&mut v, &root, FILE_ACTION_RENAMED_OLD_NAME.0, r"a\b");
            apply(&mut v, &root, FILE_ACTION_RENAMED_NEW_NAME.0, r"a\trip");
            apply(&mut v, &root, FILE_ACTION_REMOVED.0, "notes.txt");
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
        refresh(&loaded, false);
        let v = loaded.read().unwrap();
        assert_eq!(live_names(&v, "photo"), ["Holiday photo.jpg", "deep photo.gif", "later photo.jpg"]);
        assert!(Volume::load(&file, Path::new(r"Q:\")).is_none(), "another drive's file isn't taken");
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Parked (items let go, the file kept), changed as notifications name changes, then loaded again: the changed
    /// folders are read again; past `DIRTY_SAVE` changes a park writes the file first.
    #[test]
    fn parks_and_loads_again() {
        let root = std::env::temp_dir().join(format!("looker-park-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("old photo.jpg"), b"x").unwrap();
        std::fs::write(root.join("a").join("b").join("gone photo.jpg"), b"x").unwrap();
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        build(&vol);
        let file = root.with_extension("lkix");
        let mut v = vol.write().unwrap();
        v.file = Some(file.clone());
        assert!(v.park() && v.parked && v.entries.is_empty() && v.len() == 5, "parked, the count kept");
        assert!(file.exists(), "no file yet: written before parking");
        // Changes while parked: only their folders are noted.
        std::fs::write(root.join("a").join("new photo.jpg"), b"x").unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("c").join("deep photo.jpg"), b"x").unwrap();
        std::fs::remove_dir_all(root.join("a").join("b")).unwrap();
        for rel in [r"a\new photo.jpg", "c", r"a\b"] {
            v.note(rel);
        }
        assert!(v.unpark() && !v.parked);
        assert_eq!(live_names(&v, "photo"), ["deep photo.jpg", "new photo.jpg", "old photo.jpg"]);
        assert_eq!(v.dirty.len(), 2, "kept: the file still lacks them");
        // Many changes: the park writes the file, and nothing is dirty after.
        for i in 0..=DIRTY_SAVE {
            v.note(&format!(r"x{i}\y"));
        }
        assert!(v.park() && v.dirty.is_empty());
        assert!(v.unpark());
        assert_eq!(live_names(&v, "photo"), ["deep photo.jpg", "new photo.jpg", "old photo.jpg"]);
        drop(v);
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Indexes one real drive (`LOOKER_INDEX_ROOT`, default C:\), times searches, saving, loading and catching up.
    /// Run: `cargo test --release -- --ignored --nocapture times_the_index`.
    #[test]
    #[ignore]
    fn times_the_index() {
        let root = std::env::var_os("LOOKER_INDEX_ROOT").map_or(PathBuf::from("C:\\"), PathBuf::from);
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
        for (q, r) in [("changelog", PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")), ("readme", root.clone())] {
            let t = std::time::Instant::now();
            let rows = search(std::slice::from_ref(&r), &Query::parse(q)).expect("indexed");
            println!("'{q}' under {}: {} rows in {:.1} ms", r.display(), rows.0.len(), t.elapsed().as_secs_f64() * 1000.0);
        }
        let file = std::env::temp_dir().join("looker-times-the-index.lkix");
        let t = std::time::Instant::now();
        vol.read().unwrap().save(&file).unwrap();
        println!("saved {} MB in {:.0} ms", std::fs::metadata(&file).unwrap().len() >> 20, t.elapsed().as_secs_f64() * 1000.0);
        let t = std::time::Instant::now();
        let loaded = Arc::new(RwLock::new(Volume::load(&file, &root).unwrap()));
        println!("loaded in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        let t = std::time::Instant::now();
        refresh(&loaded, false);
        println!("caught up in {:.1} s", t.elapsed().as_secs_f64());
        let _ = std::fs::remove_file(&file);
    }

    /// A change in a folder the first walk has read already: it's in the index all the same.
    #[test]
    fn changes_during_the_first_walk_are_kept() {
        let root = std::env::temp_dir().join(format!("looker-index-during-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root); // an earlier run's, with the same process id
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a").join("old name.txt"), b"x").unwrap();
        std::fs::write(root.join("a").join("deleted.txt"), b"x").unwrap();
        let vol = Arc::new(RwLock::new(Volume::new(root.clone())));
        let built = walk_drive(&root, &Work::default());
        std::fs::write(root.join("a").join("added.txt"), b"x").unwrap();
        std::fs::rename(root.join("a").join("old name.txt"), root.join("a").join("new name.txt")).unwrap();
        std::fs::remove_file(root.join("a").join("deleted.txt")).unwrap();
        let c = |a: windows::Win32::Storage::FileSystem::FILE_ACTION, p: &str| (a.0, p.to_string());
        take(
            &mut vol.write().unwrap(),
            &root,
            vec![c(FILE_ACTION_ADDED, "a\\added.txt"), c(FILE_ACTION_RENAMED_OLD_NAME, "a\\old name.txt"), c(FILE_ACTION_RENAMED_NEW_NAME, "a\\new name.txt"), c(FILE_ACTION_REMOVED, "a\\deleted.txt")],
        );
        finish_build(&vol, built);
        assert_eq!(live_names(&vol.read().unwrap(), "txt"), ["added.txt", "new name.txt"]);
        // Moved between two folders, the first read before and the second after: once, not twice.
        let mut v = vol.write().unwrap();
        let (a, top) = (v.find("a").unwrap(), v.find("").unwrap());
        assert!(v.child(a, "added.txt").is_some());
        v.add(top, "added.txt", 0);
        take(&mut v, &root, vec![c(FILE_ACTION_RENAMED_OLD_NAME, "a\\added.txt"), c(FILE_ACTION_RENAMED_NEW_NAME, "added.txt")]);
        assert_eq!(live_names(&v, "txt"), ["added.txt", "new name.txt"]);
    }

    fn scratch(name: &str) -> (PathBuf, Arc<RwLock<Volume>>) {
        let root = std::env::temp_dir().join(format!("looker-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.with_extension("lkix");
        remove_saved(&file);
        let vol = Arc::new(RwLock::new(Volume { file: Some(file), ..Volume::new(root.clone()) }));
        (root, vol)
    }

    /// An updater puts a new folder in the old one's place while the drive is parked: its files are found, the old ones
    /// aren't. The same when Windows' log names the folder it's in, and by the folders' dates.
    #[test]
    fn a_folder_put_in_anothers_place_is_read() {
        let (root, vol) = scratch("swap");
        let app = |dir: &str, file: &str| {
            std::fs::create_dir_all(root.join(dir).join("bin")).unwrap();
            std::fs::write(root.join(dir).join("bin").join(file), b"x").unwrap();
        };
        app("app", "one.txt");
        build(&vol);
        assert!(vol.write().unwrap().park());
        let mut last = "one.txt".to_string();
        for (round, now) in ["two.txt", "three.txt", "four.txt"].into_iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(30));
            app("new", now);
            std::fs::rename(root.join("app"), root.join(format!("old{round}"))).unwrap();
            std::fs::rename(root.join("new"), root.join("app")).unwrap();
            match round {
                0 => {
                    let mut v = vol.write().unwrap();
                    v.note("app");
                    assert!(v.unpark());
                }
                1 => {
                    vol.write().unwrap().dirty.insert("".into());
                    vol.write().unwrap().as_of = None;
                    refresh(&vol, false);
                }
                _ => {
                    // By Windows' log, or the dates where there's none.
                    vol.write().unwrap().mark_stale();
                    refresh(&vol, false);
                }
            }
            let v = vol.read().unwrap();
            assert!(v.find(&format!(r"app\bin\{now}")).is_some(), "round {round}");
            assert!(v.find(&format!(r"app\bin\{last}")).is_none(), "round {round}");
            assert!(v.find(&format!(r"old{round}\bin\{last}")).is_some(), "round {round}");
            last = now.into();
        }
    }

    /// A file hidden and shown again, told of as it happens, and while parked.
    #[test]
    fn hiding_and_showing_are_noticed() {
        let (root, vol) = scratch("hide");
        let f = root.join("secret.txt");
        std::fs::write(&f, b"x").unwrap();
        build(&vol);
        let hide = |on: bool| {
            let a = if on { windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN } else { windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL };
            unsafe { windows::Win32::Storage::FileSystem::SetFileAttributesW(&HSTRING::from(f.as_os_str()), a) }.unwrap();
        };
        let hidden = |v: &Volume| v.entries[v.find("secret.txt").unwrap() as usize].flags & HIDDEN != 0;
        let told = |v: &mut Volume| take(v, &root, vec![(FILE_ACTION_MODIFIED.0, "secret.txt".into())]);
        let mut v = vol.write().unwrap();
        hide(true);
        told(&mut v);
        assert!(hidden(&v) && v.dirty.contains(""));
        assert!(v.save_clean());
        told(&mut v);
        assert!(v.dirty.is_empty(), "nothing the index holds changed");
        assert!(v.park());
        hide(false);
        told(&mut v);
        assert!(v.unpark() && !hidden(&v));
        drop(v);
        if crate::usn::mark(&root).is_some() {
            // Hidden while Looker was closed.
            let now = crate::usn::mark(&root);
            {
                let mut v = vol.write().unwrap();
                v.as_of = now;
                assert!(v.save_clean() && v.park());
                hide(true);
            }
            assert!(follow(&vol));
            let mut v = vol.write().unwrap();
            assert!(v.unpark() && hidden(&v));
        }
    }

    /// Thousands of files arriving in one folder, renamed and deleted there: right, and not slower with each.
    #[test]
    fn a_flood_into_one_folder() {
        let (root, vol) = scratch("flood");
        std::fs::create_dir_all(root.join("in")).unwrap();
        build(&vol);
        let mut v = vol.write().unwrap();
        const N: usize = 3000;
        for i in 0..N {
            std::fs::write(root.join("in").join(format!("{i}.txt")), b"").unwrap();
        }
        let t = std::time::Instant::now();
        take(&mut v, &root, (0..N).map(|i| (FILE_ACTION_ADDED.0, format!(r"in\{i}.txt"))).collect());
        println!("{N} added: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        // Told of twice: still once.
        take(&mut v, &root, vec![(FILE_ACTION_ADDED.0, r"in\7.TXT".into())]);
        let change = |a: windows::Win32::Storage::FileSystem::FILE_ACTION, n: &str| (a.0, format!(r"in\{n}"));
        take(&mut v, &root, vec![change(FILE_ACTION_RENAMED_OLD_NAME, "8.txt"), change(FILE_ACTION_RENAMED_NEW_NAME, "eight.txt"), change(FILE_ACTION_REMOVED, "9.txt")]);
        assert_eq!(live_names(&v, "txt").len(), N - 1);
        let dir = v.find("in").unwrap();
        assert!(v.child(dir, "eight.txt").is_some() && v.child(dir, "8.txt").is_none() && v.child(dir, "9.txt").is_none());
        // Back again under a name that went.
        take(&mut v, &root, vec![change(FILE_ACTION_ADDED, "9.txt"), change(FILE_ACTION_RENAMED_OLD_NAME, "eight.txt"), change(FILE_ACTION_RENAMED_NEW_NAME, "8.txt")]);
        assert_eq!(live_names(&v, "txt").len(), N);
        assert_eq!(v.kids(dir).filter(|&c| v.entries[c as usize].flags & GONE == 0).count(), N);
    }

    /// A folder too big to read at once arrives: the drive is behind, and the catch-up reads what's left.
    #[test]
    fn a_big_arrival_is_completed() {
        let (root, vol) = scratch("arrival");
        build(&vol);
        for a in 0..6 {
            for b in 0..4 {
                let d = root.join("big").join(a.to_string()).join(b.to_string());
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("f.txt"), b"x").unwrap();
            }
        }
        {
            let mut v = vol.write().unwrap();
            let top = v.add(0, "big", DIR);
            v.set_mtime(top, 0);
            walk_into(&mut v, top, &root.join("big"), 15);
            assert!(v.stale && live_names(&v, "txt").len() < 24);
        }
        refresh(&vol, false);
        let v = vol.read().unwrap();
        assert!(!v.stale);
        assert_eq!(live_names(&v, "txt").len(), 24);
    }

    /// What's gone is left out of the file, with the rest as it was.
    #[test]
    fn gone_items_are_left_out() {
        let (root, vol) = scratch("compact");
        for d in ["a", "b", r"gone\deep"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("same.txt"), b"x").unwrap();
        }
        std::fs::write(root.join("a").join("only.txt"), b"x").unwrap();
        build(&vol);
        let mut v = vol.write().unwrap();
        // Into a folder with a higher number than its own, as a move can leave it.
        let late = v.add(0, "late", DIR);
        v.set_mtime(late, 5);
        let (a, gone) = (v.find("a").unwrap(), v.find("gone").unwrap());
        let date = v.mtime(v.find("b").unwrap());
        v.rename(a, late, "a2");
        v.mark_gone(gone);
        let mut before = live_names(&v, "");
        before.retain(|n| n != "deep");
        let had = v.entries.len();
        v.compact();
        assert_eq!(v.entries.len(), had - 3, "the folder, the one in it and its file");
        assert_eq!(live_names(&v, "").len(), v.entries.len() - 1);
        assert!(v.find(r"late\a2\only.txt").is_some() && v.find(r"b\same.txt").is_some() && v.find("gone").is_none());
        assert_eq!(v.mtime(v.find("b").unwrap()), date);
        assert_eq!(v.mtime(v.find("late").unwrap()), Some(5));
        assert_eq!(v.path(v.find(r"late\a2\only.txt").unwrap()), root.join("late").join("a2").join("only.txt"));
        assert!(v.save_clean());
        let again = Volume::load(v.file.as_deref().unwrap(), &root).unwrap();
        assert_eq!(live_names(&again, ""), live_names(&v, ""));
    }

    /// This PC with a drive the index doesn't cover (a USB stick): that one is searched too.
    #[test]
    fn drives_without_an_index_are_searched_too() {
        let root = std::env::temp_dir().join(format!("looker-index-usb-{}", std::process::id()));
        let (c, usb) = (root.join("c"), root.join("usb"));
        for d in [&c, &usb] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("holiday snap.jpg"), b"x").unwrap();
        }
        let vol = Arc::new(RwLock::new(Volume::new(c.clone())));
        build(&vol);
        volumes().write().unwrap().push(vol);
        let (rows, left) = search(&[c.clone(), usb.clone()], &Query::parse("holiday snap")).unwrap();
        assert_eq!(rows.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), [c.join("holiday snap.jpg")]);
        assert_eq!(left, [usb.clone()]);
        assert!(search(&[usb], &Query::parse("holiday snap")).is_none());
    }
}
