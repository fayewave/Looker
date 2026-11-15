//! Search across a folder and everything under it, or every drive (This PC): a plain walk of the folder tree on a
//! few threads, results streaming to the window as they're found (`WM_SEARCH`, a `Batch` every ~120 ms). No index
//! and no admin: it works on any drive and share, at the disk's speed (an NTFS-table reader or the Windows Search
//! index could come later for speed; this is the fallback they'd need anyway). Names match every word of the query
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
    /// Who answered: the search app, Looker's index, or the walk.
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Walk,
    SearchApp,
    Index,
}

/// The search app is running (its window is there): searches go to it, and Looker needn't index.
pub fn everything_running() -> bool {
    let found = unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowW(windows::core::w!("SEARCH_APP_TASKBAR_NOTIFICATION"), windows::core::PCWSTR::null()).is_ok() };
    found && std::env::var_os("LOOKER_NO_SEARCH_APP").is_none()
}

/// The search running (its serial); 0 when none. Workers stop when it changes.
static CURRENT: AtomicU64 = AtomicU64::new(0);

/// Stops the running search (its last batch never comes).
pub fn stop() {
    CURRENT.store(0, Ordering::Relaxed);
}

/// What a name must have: every word, and the `ext:` words' extensions.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub(crate) words: Vec<String>,
    pub(crate) exts: Vec<String>,
}

impl Query {
    pub fn parse(text: &str) -> Query {
        let mut q = Query::default();
        for t in crate::explorer::filter_terms(text) {
            match t {
                Term::Name(w) => q.words.push(w),
                Term::Field(SearchField::Ext, v) => q.exts.push(v.trim_start_matches('.').to_string()),
                Term::Field(..) => {}
            }
        }
        q
    }

    /// Nothing to look for (no words, no extensions): a search would list everything.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.exts.is_empty()
    }

    pub fn matches(&self, name: &str, dir: bool) -> bool {
        let lower = name.to_lowercase();
        if !self.words.iter().all(|w| lower.contains(w.as_str())) {
            return false;
        }
        if self.exts.is_empty() {
            return true;
        }
        if dir {
            return false;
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

/// Starts search `serial` for `query` under each of `roots`; batches go to `hwnd` as `WM_SEARCH`. Asks the search app
/// first when it's running (`search_app::search`: the whole answer at once, from its live index); walks otherwise.
pub fn start(hwnd: HWND, serial: u64, roots: Vec<PathBuf>, query: Query) {
    CURRENT.store(serial, Ordering::Relaxed);
    let hwnd_raw = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("search-start".into()).spawn(move || {
        let answer = search_app::search(&roots, &query).map(|r| (r, Source::SearchApp)).or_else(|| {
            // Without the search app: Looker's own index once it's built (it starts now if it hasn't), else the walk.
            crate::index::ensure_started();
            crate::index::search(&roots, &query).map(|r| (r, Source::Index))
        });
        if let Some((rows, source)) = answer {
            if CURRENT.load(Ordering::Relaxed) == serial {
                let capped = rows.len() >= CAP;
                let b = Batch { serial, rows, scanned: 0, done: true, capped, source };
                let ptr = Box::into_raw(Box::new(b));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd_raw as _)), WM_SEARCH, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            }
            return;
        }
        walk_all(HWND(hwnd_raw as _), serial, roots, query);
    });
}

/// The plain walk (no search app).
fn walk_all(hwnd: HWND, serial: u64, roots: Vec<PathBuf>, query: Query) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(roots.into_iter().collect()),
        wake: Condvar::new(),
        busy: AtomicUsize::new(0),
        found: Mutex::new(Vec::new()),
        total: AtomicUsize::new(0),
        scanned: AtomicU64::new(0),
        finished: AtomicBool::new(false),
    });
    let query = Arc::new(query);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let (s, q) = (shared.clone(), query.clone());
        if let Ok(h) = std::thread::Builder::new().name("search".into()).spawn(move || walk(serial, &s, &q)) {
            handles.push(h);
        }
    }
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("search-post".into()).spawn(move || {
        let post = |rows: Vec<Row>, done: bool| {
            let b = Batch {
                serial,
                rows,
                scanned: shared.scanned.load(Ordering::Relaxed),
                done,
                capped: shared.total.load(Ordering::Relaxed) >= CAP,
                source: Source::Walk,
            };
            let ptr = Box::into_raw(Box::new(b));
            unsafe {
                if PostMessageW(Some(HWND(hwnd as _)), WM_SEARCH, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                    drop(Box::from_raw(ptr));
                }
            }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_millis(120));
            if CURRENT.load(Ordering::Relaxed) != serial {
                break;
            }
            let done = shared.finished.load(Ordering::Relaxed);
            let rows = std::mem::take(&mut *shared.found.lock().unwrap());
            post(rows, done);
            if done {
                break;
            }
        }
        for h in handles {
            let _ = h.join();
        }
    });
}

fn walk(serial: u64, s: &Shared, q: &Query) {
    loop {
        let dir = {
            let mut queue = s.queue.lock().unwrap();
            loop {
                if CURRENT.load(Ordering::Relaxed) != serial || s.total.load(Ordering::Relaxed) >= CAP {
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
                let is_dir = md.is_dir();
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

/// another search app, when it's running: its own window answers queries over `WM_COPYDATA`
/// (`its header`'s QUERY2 / LIST2), into a message-only window of this thread's. No DLL.
mod search_app {
    use std::path::PathBuf;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE,
        MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
        TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    use super::{CAP, Query};
    use crate::explorer::Row;

    const QUERY2W: usize = 18; // SEARCH_APP_IPC_COPYDATA_QUERY2W
    const REPLY: usize = 0x4C4B_5352; // our reply's copydata id
    const REQUEST_FULL_PATH: u32 = 0x4;
    const REQUEST_SIZE: u32 = 0x10;
    const REQUEST_DATE_CREATED: u32 = 0x20;
    const REQUEST_DATE_MODIFIED: u32 = 0x40;
    const REQUEST_ATTRIBUTES: u32 = 0x100;
    const ITEM_FOLDER: u32 = 0x1;
    const SORT_NAME: u32 = 1;

    thread_local! {
        static ANSWER: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_COPYDATA {
            let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            if cds.dwData == REPLY && !cds.lpData.is_null() {
                let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec();
                ANSWER.with(|a| *a.borrow_mut() = Some(bytes));
                return LRESULT(1);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// The query in the search app's syntax: the folder as a path term (a backslash makes it match paths), each word
    /// quoted (taken literally), the extensions as `ext:`.
    pub fn text(roots: &[PathBuf], q: &Query) -> String {
        let mut parts = Vec::new();
        if roots.len() == 1 {
            let r = roots[0].to_string_lossy();
            let r = if r.ends_with('\\') { r.into_owned() } else { format!("{r}\\") };
            parts.push(format!("\"{r}\""));
        }
        parts.extend(q.words.iter().map(|w| format!("\"{}\"", w.replace('"', ""))));
        if !q.exts.is_empty() {
            parts.push(format!("ext:{}", q.exts.join(";")));
        }
        parts.join(" ")
    }

    /// The matches under `roots` (one root, or every drive), or None when the search app isn't running or doesn't answer.
    pub fn search(roots: &[PathBuf], q: &Query) -> Option<Vec<Row>> {
        if std::env::var_os("LOOKER_NO_SEARCH_APP").is_some() {
            return None;
        }
        unsafe {
            let ev = FindWindowW(w!("SEARCH_APP_TASKBAR_NOTIFICATION"), PCWSTR::null()).ok()?;
            let class = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: w!("LookerSearchAppReply"), ..Default::default() };
            RegisterClassW(&class); // again on a later search: refused, the class is there
            let me = CreateWindowExW(WINDOW_EX_STYLE(0), w!("LookerSearchAppReply"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).ok()?;
            let text: Vec<u16> = text(roots, q).encode_utf16().chain(Some(0)).collect();
            // SEARCH_APP_IPC_QUERY2: reply window, reply id, search flags, offset, max, request flags, sort; then the text.
            let fields = [me.0 as usize as u32, REPLY as u32, 0, 0, CAP as u32, REQUEST_FULL_PATH | REQUEST_SIZE | REQUEST_DATE_CREATED | REQUEST_DATE_MODIFIED | REQUEST_ATTRIBUTES, SORT_NAME];
            let mut buf: Vec<u8> = fields.iter().flat_map(|f| f.to_le_bytes()).collect();
            buf.extend(text.iter().flat_map(|c| c.to_le_bytes()));
            let cds = COPYDATASTRUCT { dwData: QUERY2W, cbData: buf.len() as u32, lpData: buf.as_mut_ptr() as *mut _ };
            ANSWER.with(|a| *a.borrow_mut() = None);
            let mut sent = 0usize;
            let ok = SendMessageTimeoutW(ev, WM_COPYDATA, WPARAM(me.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut sent)).0 != 0 && sent != 0;
            let t = std::time::Instant::now();
            while ok && ANSWER.with(|a| a.borrow().is_none()) && t.elapsed() < std::time::Duration::from_secs(10) {
                MsgWaitForMultipleObjectsEx(None, 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let _ = DestroyWindow(me);
            let answer = ANSWER.with(|a| a.borrow_mut().take())?;
            parse(&answer)
        }
    }

    /// SEARCH_APP_IPC_LIST2: total, count, offset, request flags, sort; then (flags, data offset) per item; each item's
    /// data, in request-flag order: the full path (u32 length, the UTF-16 text, a 0), size (u64), created, modified
    /// (FILETIMEs), attributes (u32).
    pub fn parse(b: &[u8]) -> Option<Vec<Row>> {
        let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
        let u64_at = |o: usize| b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
        let count = u32_at(4)? as usize;
        let flags = u32_at(12)?;
        if flags & REQUEST_FULL_PATH == 0 {
            return None;
        }
        let mut rows = Vec::with_capacity(count.min(CAP));
        // The same file can come twice (a folder the search app indexes as well as its drive).
        let mut seen = std::collections::HashSet::new();
        // Folders left out (hidden, with Hidden files off), as the walk never goes into them: by path, asked once each.
        let mut folder_out: std::collections::HashMap<PathBuf, bool> = std::collections::HashMap::new();
        let mut inside_left_out = |p: &std::path::Path| {
            for dir in p.ancestors().skip(1) {
                if dir.parent().is_none() {
                    break; // the drive root
                }
                let out = *folder_out.entry(dir.to_path_buf()).or_insert_with(|| {
                    let a = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(&windows::core::HSTRING::from(dir.as_os_str())) };
                    a != u32::MAX && crate::explorer::left_out(a)
                });
                if out {
                    return true;
                }
            }
            false
        };
        for i in 0..count.min(CAP) {
            let item = 20 + i * 8;
            let (iflags, mut p) = (u32_at(item)?, u32_at(item + 4)? as usize);
            let len = u32_at(p)? as usize;
            let text = b.get(p + 4..p + 4 + len * 2)?;
            let path: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            p += 4 + (len + 1) * 2;
            let mut size = 0;
            if flags & REQUEST_SIZE != 0 {
                size = u64_at(p)?;
                p += 8;
            }
            let mut created = 0;
            if flags & REQUEST_DATE_CREATED != 0 {
                created = u64_at(p)?;
                p += 8;
            }
            let mut stamp = 0;
            if flags & REQUEST_DATE_MODIFIED != 0 {
                stamp = u64_at(p)?;
                p += 8;
            }
            let attrs = if flags & REQUEST_ATTRIBUTES != 0 { u32_at(p)? } else { 0 };
            if crate::explorer::left_out(attrs) {
                continue;
            }
            let dir = iflags & ITEM_FOLDER != 0;
            if !seen.insert(String::from_utf16_lossy(&path).to_lowercase()) {
                continue;
            }
            let path = PathBuf::from(String::from_utf16_lossy(&path));
            if inside_left_out(&path) {
                continue;
            }
            // the search app's unknown size or date is all ones.
            let clean = |v: u64| if v == u64::MAX { 0 } else { v };
            rows.push(crate::explorer::row_from(path, dir, attrs, clean(size), clean(stamp), clean(created)));
        }
        Some(rows)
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
        CURRENT.store(77, Ordering::Relaxed);
        std::thread::scope(|sc| {
            for _ in 0..3 {
                sc.spawn(|| walk(77, &s, &Query::parse("photo")));
            }
        });
        let mut names: Vec<String> = s.found.lock().unwrap().iter().map(|r| r.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["PHOTO.png", "photo 2.jpg", "photos", "x photo.jpg"]);
        assert_eq!(s.scanned.load(Ordering::Relaxed), 5);
        assert!(s.finished.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How fast a whole drive walks: `LOOKER_SEARCH_ROOT` (default F:\) for `LOOKER_SEARCH_FOR` (default
    /// "explorer-plan"). Run: `cargo test --release -- --ignored --nocapture times_a_drive`.
    #[test]
    #[ignore]
    fn times_a_drive() {
        let root = std::env::var_os("LOOKER_SEARCH_ROOT").map_or(PathBuf::from("F:\\"), PathBuf::from);
        let what = std::env::var("LOOKER_SEARCH_FOR").unwrap_or_else(|_| "explorer-plan".into());
        let s = Shared {
            queue: Mutex::new([root.clone()].into_iter().collect()),
            wake: Condvar::new(),
            busy: AtomicUsize::new(0),
            found: Mutex::new(Vec::new()),
            total: AtomicUsize::new(0),
            scanned: AtomicU64::new(0),
            finished: AtomicBool::new(false),
        };
        CURRENT.store(78, Ordering::Relaxed);
        let t = std::time::Instant::now();
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        std::thread::scope(|sc| {
            for _ in 0..workers {
                sc.spawn(|| walk(78, &s, &Query::parse(&what)));
            }
        });
        let found = s.found.lock().unwrap();
        println!("{}: {} folders, {} found in {:.1} s ({workers} threads)", root.display(), s.scanned.load(Ordering::Relaxed), found.len(), t.elapsed().as_secs_f64());
        for r in found.iter().take(5) {
            println!("  {}", r.path.display());
        }
    }

    /// Asks the running search app (if it is) for this repo's plan file. Run: `cargo test --release -- --ignored
    /// --nocapture asks_the_search_app`.
    #[test]
    #[ignore]
    fn asks_the_search_app() {
        let roots = vec![PathBuf::from(r"F:\Dev\looker")];
        let q = Query::parse("explorer-plan");
        println!("query: {}", search_app::text(&roots, &q));
        let t = std::time::Instant::now();
        let rows = search_app::search(&roots, &q).expect("it answered");
        println!("{} rows in {:.1} ms", rows.len(), t.elapsed().as_secs_f64() * 1000.0);
        for r in rows.iter().take(5) {
            println!("  {} | {} bytes | {:?} | stamp {}", r.path.display(), r.size, r.kind, r.stamp);
        }
        assert_eq!(rows.iter().filter(|r| r.name.eq_ignore_ascii_case("EXPLORER-PLAN.md")).count(), 1);
        let t = std::time::Instant::now();
        let all = search_app::search(&[], &Query::parse("readme ext:md")).expect("it answered");
        println!("whole PC 'readme ext:md': {} rows in {:.1} ms", all.len(), t.elapsed().as_secs_f64() * 1000.0);
    }
}
