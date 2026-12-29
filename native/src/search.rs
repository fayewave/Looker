//! Search across a folder and everything under it, or every drive (This PC). Looker's own index of names answers at
//! once (`index.rs`); until it's built, and on drives it doesn't cover (removable, network), a plain walk of the
//! folder tree on a few threads, results streaming to the window as they're found (`WM_SEARCH`, a `Batch` every
//! ~120 ms). Looker is standalone: no other app is asked. Names match every word of the query
//! (case-insensitive), `ext:` is matched here too; other field words (camera, taken…) are left to the list's filter,
//! which reads the files' details. Hidden files follow the Hidden files setting (`explorer::left_out`); links aren't
//! followed. A newer search (or leaving the results) stops the old one.

use std::collections::VecDeque;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::explorer::{Row, SearchField, Term};

/// A batch of results: boxed `Batch` in the LPARAM.
pub const WM_SEARCH: u32 = WM_APP + 27;
/// At most this many results (the list stays quick; the count says it stopped).
pub const CAP: usize = 50_000;

/// Results for search `serial`: new rows, folders read so far, whether it's finished, and whether it hit `CAP`.
pub struct Batch {
    pub serial: u64,
    pub rows: Vec<Row>,
    pub scanned: u64,
    pub done: bool,
    pub capped: bool,
    /// Who answered: Looker's index, or the walk.
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Walk,
    Index,
}


/// The searches running: each window's panes have one of their own (`serial >> 40` is the pane's key: app/panes.rs), and
/// what stops it.
static RUNNING: Mutex<Vec<((isize, u64), Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Stops the search running (its last batch never comes) for one explorer pane of one window: another's goes on.
pub fn stop_pane(hwnd: HWND, key: u64) {
    let owner = (hwnd.0 as isize, key);
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|(o, stop)| {
            if *o == owner {
                stop.store(true, Ordering::Relaxed);
            }
            *o != owner
        });
    }
}

/// The window has closed: its panes' searches stop.
pub fn stop_window(hwnd: HWND) {
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|((w, _), stop)| {
            if *w == hwnd.0 as isize {
                stop.store(true, Ordering::Relaxed);
            }
            *w != hwnd.0 as isize
        });
    }
}

/// A new search for a pane, its last one stopped: what will stop this one.
fn begin(hwnd: HWND, key: u64) -> Arc<AtomicBool> {
    stop_pane(hwnd, key);
    let stop = Arc::new(AtomicBool::new(false));
    if let Ok(mut r) = RUNNING.lock() {
        r.push(((hwnd.0 as isize, key), stop.clone()));
    }
    stop
}

fn ended(stop: &Arc<AtomicBool>) {
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|(_, s)| !Arc::ptr_eq(s, stop));
    }
}

/// A batch to the window; false when the window is gone.
fn post(hwnd: isize, b: Batch) -> bool {
    let ptr = Box::into_raw(Box::new(b));
    unsafe {
        let sent = PostMessageW(Some(HWND(hwnd as _)), WM_SEARCH, WPARAM(0), LPARAM(ptr as isize)).is_ok();
        if !sent {
            drop(Box::from_raw(ptr));
        }
        sent
    }
}

/// What a name must have: every word, and the `ext:` words' extensions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub(crate) words: Vec<String>,
    pub(crate) exts: Vec<String>,
    /// kind:folder: folders only.
    pub(crate) folders: bool,
}

impl Query {
    pub fn parse(text: &str) -> Query {
        let mut q = Query::default();
        for t in crate::explorer::filter_terms(text) {
            match t {
                Term::Name(w) => q.words.push(w),
                Term::Field(SearchField::Ext, v) if v == "folder" => q.folders = true,
                Term::Field(SearchField::Ext, v) => q.exts.push(v.trim_start_matches('.').to_string()),
                // A kind is its extensions (or folders); size and date modified filter the results (the box keeps them).
                Term::Field(SearchField::Kind, v) if crate::rowfilter::is_folder_kind(&v) => q.folders = true,
                Term::Field(SearchField::Kind, v) => q.exts.extend(crate::rowfilter::kind_exts(&v).unwrap_or_default()),
                Term::Field(..) => {}
            }
        }
        q
    }

    /// Nothing to look for (no words, no extensions): a search would list everything.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.exts.is_empty() && !self.folders
    }

    pub fn matches(&self, name: &str, dir: bool) -> bool {
        let lower = name.to_lowercase();
        if !self.words.iter().all(|w| lower.contains(w.as_str())) {
            return false;
        }
        // kind:folder and other kinds together: a folder or one of those files.
        if dir {
            return self.folders || self.exts.is_empty();
        }
        if self.exts.is_empty() {
            return !self.folders;
        }
        let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
        self.exts.iter().any(|e| ext == e)
    }
}

struct Shared {
    queue: Mutex<VecDeque<PathBuf>>,
    wake: Condvar,
    /// Workers reading a folder now (the walk is over when the queue is empty and none are).
    busy: AtomicUsize,
    found: Mutex<Vec<Row>>,
    total: AtomicUsize,
    scanned: AtomicU64,
    finished: AtomicBool,
}

/// Starts search `serial` for `query` under each of `roots`; batches go to `hwnd` as `WM_SEARCH`. Looker's own index
/// answers at once when it's built (`index.rs`, started now if it isn't); the drives it doesn't cover are walked.
pub fn start(hwnd: HWND, serial: u64, roots: Vec<PathBuf>, query: Query) {
    let stop = begin(hwnd, serial >> 40);
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("search-start".into()).spawn(move || {
        crate::index::ensure_started();
        if let Some((rows, left)) = crate::index::search(&roots, &query) {
            let found = rows.len();
            let done = left.is_empty() || found >= CAP;
            if !stop.load(Ordering::Relaxed) {
                post(hwnd, Batch { serial, rows, scanned: 0, done, capped: found >= CAP, source: Source::Index });
            }
            if done {
                ended(&stop);
            } else {
                walk_all(hwnd, serial, stop, left, query, found);
            }
            return;
        }
        walk_all(hwnd, serial, stop, roots, query, 0);
    });
}

/// The plain walk (no index, or none yet), `found` matches being listed already. `stop` ends it.
fn walk_all(hwnd: isize, serial: u64, stop: Arc<AtomicBool>, roots: Vec<PathBuf>, query: Query, found: usize) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(roots.into_iter().collect()),
        wake: Condvar::new(),
        busy: AtomicUsize::new(0),
        found: Mutex::new(Vec::new()),
        total: AtomicUsize::new(found),
        scanned: AtomicU64::new(0),
        finished: AtomicBool::new(false),
    });
    let query = Arc::new(query);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let (s, q, stop) = (shared.clone(), query.clone(), stop.clone());
        if let Ok(h) = std::thread::Builder::new().name("search".into()).spawn(move || walk(&stop, &s, &q)) {
            handles.push(h);
        }
    }
    let _ = std::thread::Builder::new().name("search-post".into()).spawn(move || {
        let send = |rows: Vec<Row>, done: bool| {
            let b = Batch {
                serial,
                rows,
                scanned: shared.scanned.load(Ordering::Relaxed),
                done,
                capped: shared.total.load(Ordering::Relaxed) >= CAP,
                source: Source::Walk,
            };
            // (Nobody is left to walk for once the window has closed.)
            if !post(hwnd, b) {
                stop.store(true, Ordering::Relaxed);
            }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_millis(120));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let done = shared.finished.load(Ordering::Relaxed);
            let rows = std::mem::take(&mut *shared.found.lock().unwrap());
            send(rows, done);
            if done {
                break;
            }
        }
        ended(&stop);
        for h in handles {
            let _ = h.join();
        }
    });
}

fn walk(stop: &AtomicBool, s: &Shared, q: &Query) {
    loop {
        let dir = {
            let mut queue = s.queue.lock().unwrap();
            loop {
                if stop.load(Ordering::Relaxed) || s.total.load(Ordering::Relaxed) >= CAP {
                    s.finished.store(true, Ordering::Relaxed);
                    s.wake.notify_all();
                    return;
                }
                if let Some(d) = queue.pop_front() {
                    s.busy.fetch_add(1, Ordering::Relaxed);
                    break d;
                }
                if s.busy.load(Ordering::Relaxed) == 0 {
                    s.finished.store(true, Ordering::Relaxed);
                    s.wake.notify_all();
                    return;
                }
                queue = s.wake.wait_timeout(queue, std::time::Duration::from_millis(50)).unwrap().0;
            }
        };
        let mut subdirs = Vec::new();
        let mut hits = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                let attrs = md.file_attributes();
                if crate::explorer::left_out(attrs) {
                    continue;
                }
                let is_dir = crate::explorer::is_folder(&md);
                let name = e.file_name();
                let name = name.to_string_lossy();
                // Not through links (junctions, symlinks: they can loop); cloud folders (Dropbox, OneDrive) are reparse
                // points too, but not links, and are walked (their entries are read, nothing is downloaded).
                if is_dir && !e.file_type().is_ok_and(|t| t.is_symlink()) {
                    subdirs.push(e.path());
                }
                if q.matches(&name, is_dir) {
                    hits.push(crate::explorer::row_for(e.path(), &md));
                }
            }
        }
        s.scanned.fetch_add(1, Ordering::Relaxed);
        if !hits.is_empty() {
            let room = CAP.saturating_sub(s.total.load(Ordering::Relaxed));
            hits.truncate(room);
            s.total.fetch_add(hits.len(), Ordering::Relaxed);
            s.found.lock().unwrap().extend(hits);
        }
        {
            let mut queue = s.queue.lock().unwrap();
            queue.extend(subdirs);
            s.busy.fetch_sub(1, Ordering::Relaxed);
        }
        s.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_match_every_word_and_extension() {
        let q = Query::parse("beach 2026 ext:jpg");
        assert!(q.matches("Beach trip 2026.JPG", false));
        assert!(!q.matches("Beach trip 2025.jpg", false));
        assert!(!q.matches("beach 2026", true));
        assert!(Query::parse("camera:canon").is_empty());
        assert!(Query::parse("Notes").matches("my notes", true));
    }

    #[test]
    fn kinds_add_up() {
        let q = Query::parse("kind:video kind:picture");
        assert!(q.matches("a.mp4", false) && q.matches("b.jpg", false));
        assert!(!q.matches("c.txt", false) && !q.matches("d", true));
        let f = Query::parse("kind:folder kind:picture");
        assert!(f.matches("d", true) && f.matches("b.jpg", false) && !f.matches("a.mp4", false));
        let only = Query::parse("kind:folder");
        assert!(only.matches("d", true) && !only.matches("b.jpg", false));
    }

    /// Two windows and two panes search at once; only a new search in the same pane (or leaving it) stops one.
    #[test]
    fn searches_stop_only_their_own() {
        let w = |n: isize| HWND(n as _);
        let on = |s: &Arc<AtomicBool>| !s.load(Ordering::Relaxed);
        let (a, b, pane) = (begin(w(-71), 0), begin(w(-72), 0), begin(w(-71), 1));
        assert!(on(&a) && on(&b) && on(&pane));
        let again = begin(w(-71), 0);
        assert!(!on(&a) && on(&again) && on(&b) && on(&pane));
        stop_pane(w(-72), 0);
        assert!(!on(&b) && on(&again) && on(&pane));
        ended(&again);
        stop_pane(w(-71), 0);
        assert!(on(&again), "one that ended isn't kept");
        stop_pane(w(-71), 1);
    }

    /// The walk on a scratch tree: every match at every depth, hidden ones left out, through `WM_SEARCH`'s batches
    /// (read here off the shared state instead of a window).
    #[test]
    fn walks_a_tree() {
        let root = std::env::temp_dir().join(format!("looker-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let deep = root.join("a").join("b").join("c");
        std::fs::create_dir_all(&deep).unwrap();
        for p in [root.join("x photo.jpg"), root.join("a").join("photo 2.jpg"), deep.join("PHOTO.png"), deep.join("other.txt")] {
            std::fs::write(p, b"x").unwrap();
        }
        std::fs::create_dir_all(root.join("a").join("photos")).unwrap();
        let s = Shared {
            queue: Mutex::new([root.clone()].into_iter().collect()),
            wake: Condvar::new(),
            busy: AtomicUsize::new(0),
            found: Mutex::new(Vec::new()),
            total: AtomicUsize::new(0),
            scanned: AtomicU64::new(0),
            finished: AtomicBool::new(false),
        };
        let stop = AtomicBool::new(false);
        std::thread::scope(|sc| {
            for _ in 0..3 {
                sc.spawn(|| walk(&stop, &s, &Query::parse("photo")));
            }
        });
        let mut names: Vec<String> = s.found.lock().unwrap().iter().map(|r| r.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["PHOTO.png", "photo 2.jpg", "photos", "x photo.jpg"]);
        assert_eq!(s.scanned.load(Ordering::Relaxed), 5);
        assert!(s.finished.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How fast a whole drive walks: `LOOKER_SEARCH_ROOT` (default C:\) for `LOOKER_SEARCH_FOR` (default
    /// "readme"). Run: `cargo test --release -- --ignored --nocapture times_a_drive`.
    #[test]
    #[ignore]
    fn times_a_drive() {
        let root = std::env::var_os("LOOKER_SEARCH_ROOT").map_or(PathBuf::from("C:\\"), PathBuf::from);
        let what = std::env::var("LOOKER_SEARCH_FOR").unwrap_or_else(|_| "readme".into());
        let s = Shared {
            queue: Mutex::new([root.clone()].into_iter().collect()),
            wake: Condvar::new(),
            busy: AtomicUsize::new(0),
            found: Mutex::new(Vec::new()),
            total: AtomicUsize::new(0),
            scanned: AtomicU64::new(0),
            finished: AtomicBool::new(false),
        };
        let stop = AtomicBool::new(false);
        let t = std::time::Instant::now();
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        std::thread::scope(|sc| {
            for _ in 0..workers {
                sc.spawn(|| walk(&stop, &s, &Query::parse(&what)));
            }
        });
        let found = s.found.lock().unwrap();
        println!("{}: {} folders, {} found in {:.1} s ({workers} threads)", root.display(), s.scanned.load(Ordering::Relaxed), found.len(), t.elapsed().as_secs_f64());
        for r in found.iter().take(5) {
            println!("  {}", r.path.display());
        }
    }
}
