//! Several windows (2026-11-16): a file manager opens as many as you want. They all live in this one process, on
//! its UI thread, each with an `App` of its own in its window's user data, so they share the search index, the
//! shell-menu host, the icon caches and the settings, and a new one opens in a few milliseconds.
//!
//! - Ctrl+N and Looker's menu open one at the folder showing, the explorer's menus open a folder in one, a tab's
//!   menu moves the tab to one; a launch while Looker runs with nothing to open (Start, the taskbar's middle-click)
//!   and Win+E open one too, as Explorer does. A file opened from Windows goes to the window in front.
//! - A window asks for another by posting itself [`WM_NEW_WINDOW`]; `wndproc` opens it before borrowing its App, as
//!   creating and showing a window sends messages back to the one that asked.
//! - Each window has its own decode pool (it takes the results it asked for) and so its own colour space, for the
//!   monitor it is on. A window that closes while others stay drops its App and stops its workers; the last one
//!   ends the process as before.
//! - Settings are one file: after any window saves, the others take the shared part (`Settings::adopt_shared`),
//!   keeping their own placement, tabs and panels, so a later save from them doesn't put old values back. The
//!   placement and tabs on disk are the last saved, so the window closed last is what the next launch restores.
//! - Looker View windows: a file double-clicked in the explorer, or opened from Windows, opens in
//!   a window of its own, a new one each time, that is only the viewer (as the Store's Looker: the explorer card
//!   beside the photo, no browse mode, no tabs). Their placement and panels are their own (`settings::ViewerSide`,
//!   `viewer_*` lines): `settings::save` asks [`saving_from_viewer`] which kind is saving.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use super::*;
use crate::explorer::Place;

/// Posted by a window to itself with a boxed [`NewWindow`] in lparam.
pub(super) const WM_NEW_WINDOW: u32 = WM_APP + 45;
/// Posted to the other windows after one saved the settings: take the shared ones.
pub(super) const WM_SETTINGS_SYNC: u32 = WM_APP + 46;
/// The settings couldn't be read or written (`settings_trouble`).
pub(super) const WM_SETTINGS_TROUBLE: u32 = WM_APP + 64;

/// Posted to every window when a file's tags changed in one (tags.rs): lists showing them are drawn again.
pub(crate) const WM_TAGS_CHANGED: u32 = WM_APP + 60;

/// Sent to the other windows about files this one is changing: `App::on_path_news` has what.
pub(super) const WM_PATH_NEWS: u32 = WM_APP + 62;

/// What the settings' writer couldn't do (`WM_SETTINGS_TROUBLE`'s wParam): the file couldn't be read as Looker started, or
/// can't be written.
pub(crate) const UNREAD: usize = 0;
pub(crate) const UNSAVED: usize = 1;

/// Says so in a window, once a run.
pub(crate) fn settings_trouble(what: usize) {
    static SAID: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let Some(h) = WINDOWS.lock().ok().and_then(|w| w.last().copied()) else { return };
    if !SAID[what].swap(true, std::sync::atomic::Ordering::Relaxed) {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_SETTINGS_TROUBLE, WPARAM(what), LPARAM(0));
        }
    }
}

/// What `tell_others` says.
#[derive(Clone)]
pub(super) enum PathNews {
    /// These are about to be renamed, moved or deleted: watches on folders inside them end.
    Release(Vec<PathBuf>),
    /// One was renamed or moved.
    Moved(PathBuf, PathBuf),
    /// It's done, or failed: folders let go of are watched again.
    Settled,
}

/// Every open Looker window, as integers.
static WINDOWS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// The ones of them that are Looker View windows, oldest first.
static VIEWERS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// The archive windows (app/archive/window.rs) and the archive each shows, oldest first.
static ARCHIVERS: Mutex<Vec<(isize, PathBuf)>> = Mutex::new(Vec::new());
/// The batch rename windows and the explorer window each belongs to (app/batchrename.rs).
static RENAMERS: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());
/// The progress windows of file work (app/jobwindow.rs).
static JOBS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// The settings as last saved, for the other windows to take.
static SAVED: Mutex<Option<Settings>> = Mutex::new(None);

/// The last window once closed, hidden while files are still being changed (`App::finish_first`); 0 for none.
static LEAVING: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// The window whose message is being handled (it saved the settings itself, so it isn't sent them back).
    static HANDLING: Cell<isize> = const { Cell::new(0) };
}

thread_local! {
    /// What's being told (every window is on this thread).
    static NEWS: std::cell::RefCell<Option<PathNews>> = const { std::cell::RefCell::new(None) };
    /// A window let go of a folder and hasn't been told it's over.
    static LET_GO: Cell<bool> = const { Cell::new(false) };
}

/// The news being told.
pub(super) fn path_news() -> Option<PathNews> {
    NEWS.with(|n| n.borrow().clone())
}

pub(super) fn note_let_go() {
    LET_GO.set(true);
}

/// Every other window hears `news` before this returns. The caller sets its theme again (`App::tell_others`).
fn tell(me: HWND, news: PathNews) {
    if matches!(news, PathNews::Settled) && !LET_GO.replace(false) {
        return;
    }
    let others: Vec<isize> = WINDOWS.lock().unwrap().iter().copied().filter(|&h| h != me.0 as isize).collect();
    let before = NEWS.with(|n| n.replace(Some(news)));
    for h in others {
        unsafe {
            SendMessageW(HWND(h as _), WM_PATH_NEWS, None, None);
        }
    }
    NEWS.with(|n| *n.borrow_mut() = before);
}

thread_local! {
    /// `paint_others` is drawing the other windows (their own paints don't pass the turn on again).
    static PASSING: Cell<bool> = const { Cell::new(false) };
}

/// After `hwnd` drew: every other window with something to draw draws now. Windows hands WM_PAINT to the window on
/// top first, so while one animated (a Looker View window opening over the explorer) the others never got a frame:
/// the explorer's row burst stood still for ~250 ms, then vanished (seen in a recording, 2026-11-22). Each window's
/// `Present` waits for a vsync, so windows animating together share the refresh rate.
pub(super) fn paint_others(hwnd: HWND) {
    // (`LOOKER_NO_PAINT_TURNS`: off, for checking the starving it fixes.)
    if PASSING.with(Cell::get) || std::env::var_os("LOOKER_NO_PAINT_TURNS").is_some() {
        return;
    }
    let others: Vec<isize> = WINDOWS.lock().unwrap().iter().copied().filter(|&h| h != hwnd.0 as isize).collect();
    if others.is_empty() {
        return;
    }
    PASSING.with(|p| p.set(true));
    for h in others {
        let h = HWND(h as _);
        unsafe {
            if GetUpdateRect(h, None, false).as_bool() {
                let _ = UpdateWindow(h);
            }
        }
    }
    PASSING.with(|p| p.set(false));
}

/// Every Looker View window draws again.
pub(super) fn redraw_viewers() {
    for h in VIEWERS.lock().unwrap().clone() {
        unsafe {
            let _ = InvalidateRect(Some(HWND(h as _)), None, false);
        }
    }
}

pub(super) fn add(hwnd: HWND, view_only: bool) {
    WINDOWS.lock().unwrap().push(hwnd.0 as isize);
    if view_only {
        VIEWERS.lock().unwrap().push(hwnd.0 as isize);
    }
}

/// Whether `path` opens in an archive window (Looker Archive Viewer), once it's Looker that opens it: unless a Viewer window
/// was chosen for its type.
pub(crate) fn for_archive_window(s: &Settings, path: &Path) -> bool {
    let ext = || path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    format::of_path(path) == format::Format::Archive && *s.open_with.of(&ext()) != crate::filetypes::Opener::Looker
}

/// `hwnd` is an archive window on `path` (again when the archive was renamed).
pub(super) fn set_archiver(hwnd: HWND, path: &Path) {
    let mut a = ARCHIVERS.lock().unwrap();
    match a.iter_mut().find(|(h, _)| *h == hwnd.0 as isize) {
        Some(e) => e.1 = path.to_path_buf(),
        None => a.push((hwnd.0 as isize, path.to_path_buf())),
    }
}

fn is_archiver(h: isize) -> bool {
    ARCHIVERS.lock().unwrap().iter().any(|(a, _)| *a == h)
}

/// The archive window already open on `path`.
fn archiver_on(path: &Path) -> Option<HWND> {
    let gone = LEAVING.load(Ordering::Relaxed);
    ARCHIVERS.lock().unwrap().iter().find(|(h, p)| *h != gone && crate::explorer::same_path(p, path)).map(|(h, _)| HWND(*h as _))
}

/// The settings being saved are an archive window's.
pub(crate) fn saving_from_archive() -> bool {
    let h = HANDLING.get();
    h != 0 && is_archiver(h)
}

/// `hwnd` comes to the front, as it was left (not in a test run).
fn bring_forward(hwnd: HWND) {
    if test_run() {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// `hwnd` is `owner`'s batch rename window.
pub(super) fn add_renamer(hwnd: HWND, owner: HWND) {
    RENAMERS.lock().unwrap().push((hwnd.0 as isize, owner.0 as isize));
}

/// `owner`'s batch rename window, if it has one open.
pub(super) fn renamer_of(owner: HWND) -> Option<HWND> {
    let r = RENAMERS.lock().unwrap();
    r.iter().find(|(_, o)| *o == owner.0 as isize).map(|(h, _)| HWND(*h as _))
}

fn is_renamer(h: isize) -> bool {
    RENAMERS.lock().unwrap().iter().any(|(r, _)| *r == h)
}

/// `hwnd` is a zip or unzip's own window.
pub(super) fn add_job(hwnd: HWND) {
    JOBS.lock().unwrap().push(hwnd.0 as isize);
}

fn is_job(h: isize) -> bool {
    JOBS.lock().unwrap().contains(&h)
}

/// The window saving settings is a zip or unzip's: it has none of its own.
pub(crate) fn saving_from_job() -> bool {
    let h = HANDLING.get();
    h != 0 && is_job(h)
}

/// `hwnd` is a Looker window still open (not hidden and waiting to go).
pub(super) fn is_open(hwnd: HWND) -> bool {
    let h = hwnd.0 as isize;
    LEAVING.load(Ordering::Relaxed) != h && WINDOWS.lock().unwrap().contains(&h)
}

/// Files are still being changed, or a zip or unzip's window still shows: the last other window waits (`finish_first`).
pub(super) fn work_left() -> bool {
    crate::fileops::working() || !JOBS.lock().unwrap().is_empty()
}

/// The settings being saved are a batch rename window's (only its own settings are written: settings.rs).
pub(crate) fn saving_from_rename() -> bool {
    let h = HANDLING.get();
    h != 0 && is_renamer(h)
}

/// `owner` is closing: its batch rename window closes first, so it remembers how it was left (as an owned window
/// it would otherwise go with no WM_CLOSE). Sent, with no App of the rename window's borrowed.
pub(super) fn close_renamer_of(owner: HWND) {
    if let Some(h) = renamer_of(owner) {
        unsafe {
            let _ = SendMessageW(h, WM_CLOSE, None, None);
        }
    }
}

/// The window is going; how many stay.
pub(super) fn remove(hwnd: HWND) -> usize {
    RENAMERS.lock().unwrap().retain(|&(h, o)| h != hwnd.0 as isize && o != hwnd.0 as isize);
    VIEWERS.lock().unwrap().retain(|&h| h != hwnd.0 as isize);
    ARCHIVERS.lock().unwrap().retain(|(h, _)| *h != hwnd.0 as isize);
    JOBS.lock().unwrap().retain(|&h| h != hwnd.0 as isize);
    let mut w = WINDOWS.lock().unwrap();
    w.retain(|&h| h != hwnd.0 as isize);
    w.len()
}

/// Posts `msg` to every Looker window (from any thread).
pub(crate) fn post_all(msg: u32) {
    let all: Vec<isize> = WINDOWS.lock().unwrap().clone();
    for h in all {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// The explorer windows (every window but the Looker View, archive, batch rename and zip or unzip ones).
pub(super) fn explorer_windows() -> Vec<isize> {
    let viewers = VIEWERS.lock().unwrap().clone();
    WINDOWS.lock().unwrap().iter().copied().filter(|h| !viewers.contains(h) && !is_archiver(*h) && !is_renamer(*h) && !is_job(*h)).collect()
}

pub(super) fn count() -> usize {
    WINDOWS.lock().unwrap().len()
}

/// Marks `hwnd` as the window handling a message; returns the one before (messages nest).
pub(super) fn enter(hwnd: HWND) -> isize {
    HANDLING.replace(hwnd.0 as isize)
}

pub(super) fn leave(before: isize) {
    HANDLING.set(before);
}

/// The settings being saved are a Looker View window's (the window handling the message is one).
pub(crate) fn saving_from_viewer() -> bool {
    let h = HANDLING.get();
    h != 0 && VIEWERS.lock().unwrap().contains(&h)
}

fn viewer_count() -> usize {
    VIEWERS.lock().unwrap().len()
}

/// Posts `msg` to every window but `me`.
pub(super) fn tell_others(me: HWND, msg: u32, wp: WPARAM) {
    let others: Vec<isize> = WINDOWS.lock().unwrap().iter().copied().filter(|&h| h != me.0 as isize).collect();
    for h in others {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), msg, wp, LPARAM(0));
        }
    }
}

/// `settings::save` wrote the file: the other windows take the shared settings.
pub(crate) fn saved(s: &Settings) {
    let me = HANDLING.get();
    let others: Vec<isize> = WINDOWS.lock().unwrap().iter().copied().filter(|&h| h != me).collect();
    if others.is_empty() {
        return;
    }
    *SAVED.lock().unwrap() = Some(s.clone());
    for h in others {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_SETTINGS_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}

/// A window to open: an explorer window at `place`, or a Looker View window showing `file`.
pub(super) struct NewWindow {
    settings: Settings,
    placement: Placement,
    place: Option<Place>,
    file: Option<PathBuf>,
    /// It may go to a Looker View window already open (Settings > Viewer, `viewer_one_window`).
    reuse: bool,
    /// A Looker View window even with no file.
    viewer: bool,
    /// An archive window (app/archive/window.rs), for `file`.
    archive: bool,
    /// What it does once made (an explorer window handing it the viewer's work).
    after: After,
    /// A batch rename window for the explorer window that asked, with the items picked there.
    rename: Option<(HWND, Vec<crate::renamer::Item>)>,
    /// File work's progress window (app/jobwindow.rs).
    job: Option<super::jobwindow::JobRequest>,
}

/// What a new Looker View window does once it's made: an explorer window's Edit and Open in the viewer go to one.
#[derive(Default)]
pub(super) enum After {
    #[default]
    Nothing,
    /// Edit mode on its file, once it's decoded (`edit_when_up`); `paste`: with the copied edit pasted.
    Edit { paste: bool },
    /// The folder's photos (`open_folder`).
    OpenFolder(PathBuf),
    /// The Inspector a tab moved to it had open.
    Inspect(super::tabmove::Inspected),
}

/// Posted by a window to itself: show the Looker View window made hidden for its row (`show_prepared`).
pub(super) const WM_SHOW_PREPARED: u32 = WM_APP + 51;

/// A Looker View window made hidden the moment its row is double-clicked, before the row's burst draws its first
/// frame, and shown `VIEWER_OPEN_MS` later (2026-11-22, a 120 fps recording: the burst stood still for ~40 ms
/// when the window was made mid-burst, all windows sharing the UI thread). The file, the window once made, and
/// whether it's due to show (it shows as soon as it's made, if it isn't yet).
struct Prepared {
    file: PathBuf,
    hwnd: Option<HWND>,
    maximized: bool,
    due: bool,
}

thread_local! {
    static PREPARED: std::cell::RefCell<Vec<Prepared>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Shows the prepared windows that are due and made (`WM_SHOW_PREPARED`, with no App borrowed: showing one activates
/// it, which sends the window that asked messages).
pub(super) fn show_prepared() {
    let ready: Vec<Prepared> = PREPARED.with(|p| {
        let mut p = p.borrow_mut();
        let (go, stay): (Vec<_>, Vec<_>) = p.drain(..).partition(|w| w.due && w.hwnd.is_some());
        *p = stay;
        go
    });
    for w in ready {
        show_one(&w);
    }
}

/// One prepared window: a fresh frame first (its photo has landed meanwhile), then in front.
fn show_one(p: &Prepared) {
    let Some(hwnd) = p.hwnd else { return };
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if !app.is_null() {
            (*app).render();
        }
        crate::trace::perf("  prepared window drawn");
        if test_run() {
            // A test's second window opens behind everything, never in front of the user.
            let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(hwnd, if p.maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
            crate::trace::perf("  prepared window ShowWindow done");
            let _ = SetForegroundWindow(hwnd);
            crate::trace::perf("  prepared window SetForegroundWindow done");
        }
    }
    crate::trace::mark("prepared viewer window shown");
}

fn new_pool(placement: &Placement) -> Arc<Pool> {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(2, 4));
    let pool = Pool::start(workers);
    let monitor = unsafe { MonitorFromRect(&placement.rect, MONITOR_DEFAULTTONEAREST) };
    pool.set_space(crate::colour::query(monitor));
    pool
}

/// The new window's device: the asking window's, shared (warm: no effects to compile or glyphs to cache again, and
/// no second device's memory), else one made now (the asker on WARP, or gone).
fn device_from(asker: HWND) -> super::GfxSource {
    let app = unsafe { GetWindowLongPtrW(asker, GWLP_USERDATA) as *mut App };
    let shared = (!app.is_null()).then(|| unsafe { (*app).gfx.as_ref().and_then(|g| g.share_device()) }).flatten();
    match shared {
        Some((dev, text)) => super::GfxSource::Shared(dev, text),
        None => super::GfxSource::Now,
    }
}

/// Another window's hardware device, if one of them has a working one: a window whose device was lost shares it
/// (each made one of its own otherwise).
pub(super) fn working_device(me: HWND) -> Option<gfx::Device> {
    let others: Vec<isize> = WINDOWS.lock().unwrap().iter().copied().filter(|&h| h != me.0 as isize).collect();
    others.into_iter().find_map(|h| {
        let app = unsafe { GetWindowLongPtrW(HWND(h as _), GWLP_USERDATA) as *mut App };
        (!app.is_null()).then(|| unsafe { (*app).gfx.as_ref().and_then(|g| g.share_device()) }).flatten().map(|(dev, _)| dev)
    })
}

/// The Looker View window a file goes to with `viewer_one_window` on: the one in front of the others, or the newest
/// while none has shown yet.
fn viewer_to_reuse() -> Option<HWND> {
    let mut viewers = VIEWERS.lock().unwrap().clone();
    viewers.retain(|&h| h != LEAVING.load(Ordering::Relaxed));
    let mut h = unsafe { GetTopWindow(None) };
    while let Ok(w) = h {
        if viewers.contains(&(w.0 as isize)) && unsafe { IsWindowVisible(w).as_bool() } {
            return Some(w);
        }
        h = unsafe { GetWindow(w, GW_HWNDNEXT) };
    }
    viewers.last().map(|&h| HWND(h as _))
}

/// Opens `file` (or `after`'s folder) in the Looker View window already open and brings it forward. False when there
/// is none, or it's in edit mode or asking something: the file gets a window of its own then.
fn hand_to_viewer(file: Option<&Path>, after: &After) -> bool {
    let Some(hwnd) = viewer_to_reuse() else { return false };
    let app = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App };
    if app.is_null() {
        return false;
    }
    // No App is borrowed here (`open`). What it saves is a viewer window's.
    let before = enter(hwnd);
    let taken = unsafe { (*app).take_file(file, after) };
    leave(before);
    if taken {
        bring_forward(hwnd);
    }
    taken
}

/// Opens the window `asker` asked for (`wndproc`, with no App borrowed). True when it was a row's window, made hidden
/// and waiting to show (the asker's burst then starts its clock again: `restart_launch_clock`).
pub(super) fn open(req: Box<NewWindow>, asker: HWND) -> bool {
    let NewWindow { settings, placement, place, file, reuse, viewer, archive, after, rename, job } = *req;
    if let Some(job) = job {
        open_job(settings, placement, job, asker);
        return false;
    }
    let edit_file = file.clone();
    // Asked for by a row's double-click (`prepare_viewer_window`): made hidden, shown by `show_prepared`.
    let for_file = file.clone();
    let mine = move |p: &Prepared| p.hwnd.is_none() && for_file.as_deref().is_some_and(|f| crate::explorer::same_path(f, &p.file));
    let hidden = PREPARED.with(|p| p.borrow().iter().any(&mine));
    // The same archive opened again: its window comes forward.
    if let Some(h) = file.as_deref().filter(|_| archive && !hidden).and_then(archiver_on) {
        bring_forward(h);
        return false;
    }
    if reuse && !archive && !hidden && settings.viewer_one_window && hand_to_viewer(file.as_deref(), &after) {
        return false;
    }
    // (A batch rename window decodes nothing: one worker.)
    let pool = if rename.is_some() { Pool::start(1) } else { new_pool(&placement) };
    // The file's first decodes start now, while the window is made (as at launch: main.rs).
    let launch_keys = file.as_deref().map(|p| super::submit_launch(&pool, &settings, &placement, p)).unwrap_or_default();
    let opening = super::Opening {
        view_only: file.is_some() || viewer,
        archive,
        path: file.clone(),
        launch: crate::instance::Launch::File(file),
        launch_keys,
        settings,
        placement,
        pool,
        gfx: device_from(asker),
        place,
        first: false,
        hidden,
        rename,
        job: None,
    };
    let made = super::open_window(opening);
    if let Some(a) = made {
        // No App is borrowed here (`wndproc` opens windows before borrowing one).
        unsafe {
            match after {
                After::Nothing => {}
                After::Edit { paste } => (*a).edit_pending = edit_file.map(|file| super::edit::EditPending { file, asked: std::time::Instant::now(), paste }),
                After::OpenFolder(f) => (*a).open_folder(f),
                After::Inspect(i) => (*a).inspect_again(i, false),
            }
        }
    }
    if hidden {
        // Its place in the queue gets the window; one that failed is dropped; one already due shows now.
        let due = PREPARED.with(|p| {
            let mut p = p.borrow_mut();
            let i = p.iter().position(&mine)?;
            match made {
                Some(a) => {
                    p[i].hwnd = Some(unsafe { (*a).hwnd });
                    Some(p[i].due)
                }
                None => {
                    p.remove(i);
                    None
                }
            }
        });
        if due == Some(true) {
            show_prepared();
        }
        return due == Some(false);
    }
    match made {
        Some(app) if !test_run() => unsafe {
            let _ = SetForegroundWindow((*app).hwnd);
        },
        Some(_) => {}
        None => crate::trace::mark("new window: CreateWindowExW failed"),
    }
    false
}

/// File work's progress window, made hidden: the work starts with it, or under a pill in `asker` if it can't be made.
fn open_job(settings: Settings, placement: Placement, job: super::jobwindow::JobRequest, asker: HWND) {
    // (It decodes nothing: one worker.)
    let opening = super::Opening {
        path: None,
        launch: crate::instance::Launch::File(None),
        launch_keys: Vec::new(),
        settings,
        placement,
        pool: Pool::start(1),
        gfx: device_from(asker),
        place: None,
        first: false,
        view_only: false,
        archive: false,
        hidden: true,
        rename: None,
        job: Some((asker, job.ex.clone())),
    };
    // No App is borrowed here (`wndproc` opens windows before borrowing one).
    match super::open_window(opening) {
        Some(a) => unsafe { (*a).begin_job(job.run) },
        None => {
            crate::trace::mark("job window: CreateWindowExW failed");
            let app = unsafe { GetWindowLongPtrW(asker, GWLP_USERDATA) as *mut App };
            if !app.is_null() {
                unsafe { (*app).job_in_pill(job) };
            }
        }
    }
}

/// `p` moved `steps` title bars' heights down and right, starting again from the work area's top left when it would
/// run off it.
fn cascaded(p: Placement, steps: i32) -> Placement {
    if steps <= 0 || p.maximized {
        return p;
    }
    let step = (TITLE_H * p.dpi as f32 / 96.0).round() as i32;
    let (w, h) = ((p.rect.right - p.rect.left).min(p.work.right - p.work.left), (p.rect.bottom - p.rect.top).min(p.work.bottom - p.work.top));
    let (mut left, mut top) = (p.rect.left, p.rect.top);
    for _ in 0..steps {
        left += step;
        top += step;
        if left + w > p.work.right || top + h > p.work.bottom {
            left = p.work.left;
            top = p.work.top;
        }
    }
    Placement { rect: RECT { left, top, right: left + w, bottom: top + h }, ..p }
}

/// A test run (`LOOKER_NEW_INSTANCE`, which the test driver sets): new windows open behind everything.
pub(super) fn test_run() -> bool {
    std::env::var_os("LOOKER_NEW_INSTANCE").is_some()
}

impl App {
    /// A new window with the explorer at `place`; by default where this one's explorer is (as Explorer's Ctrl+N),
    /// else the photo's folder, else This PC.
    pub(super) fn new_window(&mut self, place: Option<Place>) {
        self.new_window_with(place, None);
    }

    /// `new_window`, with the Inspector a tab moved to it had open.
    fn new_window_with(&mut self, place: Option<Place>, inspected: Option<super::tabmove::Inspected>) {
        // Looker started with only a photo's window open, for the first time: the two panes a new user starts with.
        if place.is_none() && self.view_only {
            let mut settings = self.explorer_settings();
            if super::first_panes(&mut settings) {
                self.settings.welcome_seen = settings.welcome_seen;
                let placement = self.cascade();
                let r = placement.rect;
                settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: placement.maximized });
                return self.ask_window(NewWindow { settings, placement, place: None, file: None, reuse: false, viewer: false, archive: false, after: After::Nothing, rename: None, job: None });
            }
        }
        let place = place
            .or_else(|| self.explorer.place.clone())
            .or_else(|| self.current_path().and_then(Path::parent).map(|f| Place::Folder(f.to_path_buf())))
            .unwrap_or(Place::Computer);
        let placement = self.cascade();
        let mut settings = self.explorer_settings();
        // It starts with one tab, at the place.
        settings.tabs.clear();
        settings.tab_active = 0;
        settings.tab_layouts.clear();
        settings.tabs2.clear();
        settings.split = 0;
        let r = placement.rect;
        settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: placement.maximized });
        self.ask_window(NewWindow { settings, placement, place: Some(place), file: None, reuse: false, viewer: false, archive: false, after: inspected.map_or(After::Nothing, After::Inspect), rename: None, job: None });
    }

    /// A new explorer window at `place` with its top left at screen point `at` (a tab dragged out to there), this
    /// window's size, kept on the monitor's work area.
    pub(super) fn new_window_at(&mut self, place: Place, at: POINT, inspected: Option<super::tabmove::Inspected>) {
        let mut placement = self.cascade();
        unsafe {
            let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            placement.work = mi.rcWork;
        }
        let work = placement.work;
        let (w, h) = ((placement.rect.right - placement.rect.left).min(work.right - work.left), (placement.rect.bottom - placement.rect.top).min(work.bottom - work.top));
        let left = at.x.clamp(work.left, (work.right - w).max(work.left));
        let top = at.y.clamp(work.top, (work.bottom - h).max(work.top));
        placement.rect = RECT { left, top, right: left + w, bottom: top + h };
        placement.maximized = false;
        let mut settings = self.explorer_settings();
        settings.tabs.clear();
        settings.tab_active = 0;
        settings.tab_layouts.clear();
        settings.tabs2.clear();
        settings.split = 0;
        settings.window = Some(SavedWindow { left, top, right: left + w, bottom: top + h, maximized: false });
        settings.preview_closed = inspected.is_none();
        self.ask_window(NewWindow { settings, placement, place: Some(place), file: None, reuse: false, viewer: false, archive: false, after: inspected.map_or(After::Nothing, After::Inspect), rename: None, job: None });
    }

    /// The settings an explorer window opened from this one starts with: a viewer window's own placement and panels
    /// are left behind for the explorer windows' as last saved.
    fn explorer_settings(&self) -> Settings {
        let mut s = self.settings.clone();
        if self.view_only {
            if let Some(disk) = settings::last_saved() {
                s.window_fields_from(&disk);
                s.sidebar_width = disk.sidebar_width;
                s.sidebar_rail = disk.sidebar_rail;
            }
        }
        s
    }

    /// A Looker View window at its home page (Looker's menu, "New Viewer window"), placed as `open_viewer_window`'s.
    pub(super) fn new_viewer_window(&mut self) {
        let mut base = self.settings.clone();
        if let Some(disk) = settings::last_saved() {
            base.viewer = disk.viewer;
        }
        let mut settings = base.as_viewer();
        let placement = cascaded(super::initial_placement(&settings), viewer_count() as i32);
        let r = placement.rect;
        settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: placement.maximized });
        self.ask_window(NewWindow { settings, placement, place: None, file: None, reuse: false, viewer: true, archive: false, after: After::Nothing, rename: None, job: None });
    }

    /// A Looker View window showing `file`, a new one each time: where viewer windows were last
    /// left, each one open already moving it a title bar's height down and right.
    pub(super) fn open_viewer_window(&mut self, file: PathBuf) {
        // Made hidden already at the double-click: only shown now (posted: showing it activates it).
        let ready = PREPARED.with(|p| {
            let mut p = p.borrow_mut();
            let w = p.iter_mut().find(|w| !w.due && crate::explorer::same_path(&w.file, &file));
            w.map(|w| w.due = true).is_some()
        });
        if ready {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_SHOW_PREPARED, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let req = self.viewer_window_request(file);
        self.ask_window(req);
    }

    /// The archive on screen in a window of its own, whatever the setting says (the viewer's button).
    pub(super) fn open_in_archive_window(&mut self) {
        let Some(file) = self.archive_path().map(Path::to_path_buf) else { return };
        let req = self.file_window_request(file, true);
        self.ask_window(req);
    }

    /// One just made, to be filled: in an archive window, or a Viewer window when that's what opens its type.
    pub(super) fn open_new_archive(&mut self, file: PathBuf) {
        let own = for_archive_window(&self.settings, &file);
        let req = self.file_window_request(file, own);
        self.ask_window(req);
    }

    /// A copy just taken out of the archive showing here: in a window of its own, never over the archive.
    pub(super) fn open_from_archive(&mut self, file: PathBuf) {
        let mut req = self.viewer_window_request(file);
        req.reuse = self.archive_only || !self.view_only;
        self.ask_window(req);
    }

    /// A file (or a folder's photos) for this Looker View window, from `hand_to_viewer`. False if it can't take it now.
    fn take_file(&mut self, file: Option<&Path>, after: &After) -> bool {
        if self.edit.is_some() || self.dialog.is_some() {
            return false;
        }
        self.make_way();
        match (after, file) {
            (After::OpenFolder(f), _) => self.open_folder(f.clone()),
            (After::Edit { paste }, Some(f)) => self.edit_file(f.to_path_buf(), *paste),
            (_, Some(f)) => self.open_file(f.to_path_buf()),
            _ => return false,
        }
        self.invalidate();
        true
    }

    fn viewer_window_request(&self, file: PathBuf) -> NewWindow {
        let archive = for_archive_window(&self.settings, &file);
        self.file_window_request(file, archive)
    }

    fn file_window_request(&self, file: PathBuf, archive: bool) -> NewWindow {
        let mut base = self.settings.clone();
        if let Some(disk) = settings::last_saved() {
            base.viewer = disk.viewer;
            base.archive = disk.archive;
        }
        let mut settings = if archive { base.as_archive() } else { base.as_viewer() };
        let placement = super::initial_placement(&settings);
        let steps = if archive { ARCHIVERS.lock().unwrap().len() } else { viewer_count() };
        let placement = cascaded(placement, steps as i32);
        let r = placement.rect;
        settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: placement.maximized });
        NewWindow { settings, placement, place: None, file: Some(file), reuse: true, viewer: true, archive, after: After::Nothing, rename: None, job: None }
    }

    /// A row's double-click will open `file` in a Looker View window once its burst has shown a moment: its decodes
    /// and its device start now, off the UI thread, so the window opens without holding the burst up.
    pub(super) fn prepare_viewer_window(&mut self, file: &Path) {
        // Going to the one already open: nothing to make.
        let archive = for_archive_window(&self.settings, file);
        if if archive { archiver_on(file).is_some() } else { self.settings.viewer_one_window && viewer_to_reuse().is_some() } {
            return;
        }
        let req = self.viewer_window_request(file.to_path_buf());
        let maximized = req.placement.maximized;
        PREPARED.with(|p| p.borrow_mut().push(Prepared { file: file.to_path_buf(), hwnd: None, maximized, due: false }));
        // Posted, so it's made before the burst's first frame (WM_PAINT waits for posted messages).
        self.ask_window(req);
    }

    /// Edit from an explorer window: `file` opens in a Looker View window, in edit mode once it's up (`paste`: with
    /// the copied edit pasted).
    pub(super) fn edit_in_viewer_window(&mut self, file: PathBuf, paste: bool) {
        let mut req = self.viewer_window_request(file);
        req.after = After::Edit { paste };
        self.ask_window(req);
    }

    /// Open in the viewer from an explorer window: a Looker View window on the folder's photos.
    pub(super) fn open_folder_in_viewer_window(&mut self, folder: PathBuf) {
        let mut base = self.settings.clone();
        if let Some(disk) = settings::last_saved() {
            base.viewer = disk.viewer;
        }
        let mut settings = base.as_viewer();
        let placement = cascaded(super::initial_placement(&settings), viewer_count() as i32);
        let r = placement.rect;
        settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized: placement.maximized });
        self.ask_window(NewWindow { settings, placement, place: Some(Place::Folder(folder.clone())), file: None, reuse: true, viewer: true, archive: false, after: After::OpenFolder(folder), rename: None, job: None });
    }

    /// This explorer window's batch rename window, with `items` to start with: where it was last left (on a monitor
    /// still there), else centred over this window.
    pub(super) fn open_rename_window(&mut self, items: Vec<crate::renamer::Item>) {
        let base = self.cascade();
        let scale = base.dpi as f32 / 96.0 * self.settings.ui_scale;
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        let rect = match self.settings.rename_window {
            Some(w) if super::can_reach(&RECT { left: w.left, top: w.top, right: w.right, bottom: w.bottom }) => {
                RECT { left: w.left, top: w.top, right: w.right, bottom: w.bottom }
            }
            _ => {
                let work = base.work;
                let w = ((1000.0 * scale) as i32).min(work.right - work.left);
                let h = ((720.0 * scale) as i32).min(work.bottom - work.top);
                let left = ((r.left + r.right) / 2 - w / 2).clamp(work.left, (work.right - w).max(work.left));
                let top = ((r.top + r.bottom) / 2 - h / 2).clamp(work.top, (work.bottom - h).max(work.top));
                RECT { left, top, right: left + w, bottom: top + h }
            }
        };
        let placement = Placement { rect, maximized: false, ..base };
        let mut settings = self.settings.clone();
        settings.window = Some(SavedWindow { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, maximized: false });
        self.ask_window(NewWindow { settings, placement, place: None, file: None, reuse: false, viewer: false, archive: false, after: After::Nothing, rename: Some((self.hwnd, items)), job: None });
    }

    /// A window for a zip or unzip, centred over this one, each already open moving it a title bar's height down and
    /// right.
    pub(super) fn open_job_window(&mut self, job: super::jobwindow::JobRequest) {
        let base = self.cascade();
        let (w, h) = super::jobwindow::first_size(&job.ex, base.dpi as f32 / 96.0 * self.settings.ui_scale);
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        let work = base.work;
        let left = ((r.left + r.right) / 2 - w / 2).clamp(work.left, (work.right - w).max(work.left));
        let top = ((r.top + r.bottom) / 2 - h / 2).clamp(work.top, (work.bottom - h).max(work.top));
        let steps = JOBS.lock().unwrap().len() as i32;
        let placement = cascaded(Placement { rect: RECT { left, top, right: left + w, bottom: top + h }, maximized: false, ..base }, steps);
        let settings = self.settings.clone();
        self.ask_window(NewWindow { settings, placement, place: None, file: None, reuse: false, viewer: false, archive: false, after: After::Nothing, rename: None, job: Some(job) });
    }

    fn ask_window(&self, req: NewWindow) {
        let req = Box::into_raw(Box::new(req));
        unsafe {
            if PostMessageW(Some(self.hwnd), WM_NEW_WINDOW, WPARAM(0), LPARAM(req as isize)).is_err() {
                drop(Box::from_raw(req));
            }
        }
    }

    /// Where a new window opens: this one's size, a title bar's height down and right (back to the work area's
    /// top left when that runs off it), maximized if this one is.
    fn cascade(&self) -> Placement {
        unsafe {
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            let work = mi.rcWork;
            let maximized = self.fullscreen.is_none() && IsZoomed(self.hwnd).as_bool();
            let mut r = self.normal_rect;
            let step = (TITLE_H * self.dpi as f32 / 96.0).round() as i32;
            r.left += step;
            r.top += step;
            r.right += step;
            r.bottom += step;
            if r.right > work.right || r.bottom > work.bottom {
                let (w, h) = ((r.right - r.left).min(work.right - work.left), (r.bottom - r.top).min(work.bottom - work.top));
                r = RECT { left: work.left, top: work.top, right: work.left + w, bottom: work.top + h };
            }
            Placement { rect: r, dpi: self.dpi, maximized, work, ui: self.settings.ui_scale }
        }
    }

    /// A new window's first moments: browse mode at the place, already there (no slide in).
    pub(super) fn open_window_at(&mut self, place: Place) {
        self.explorer_go(place, true);
        self.open_as_explorer(None, false);
        // A Looker View window: the card beside the viewer, no browse mode to jump to.
        if self.view_only {
            return;
        }
        self.explorer.browse.jump([1.0]);
        let full = self.explorer.full.target();
        self.explorer.full.jump(full);
        let shown = self.explorer_shown();
        self.slides.explorer.snap(shown);
    }

    /// Tab `i` leaves for a window of its own.
    pub(super) fn move_tab_to_window(&mut self, i: usize) {
        if self.explorer.tabs.len() < 2 {
            return;
        }
        let place = self.tab_place(i);
        let inspected = self.inspected(i);
        self.give_unsaved(inspected.as_ref());
        self.leave_tab(i);
        if inspected.is_some() {
            self.leave_inspector();
        }
        self.new_window_with(Some(place.unwrap_or(Place::Computer)), inspected);
    }

    /// The last window, closed while files are still being copied, moved or written: it hides now and goes when they're
    /// done, as the process ends with it. False when it can go at once. (What only reads isn't waited for.)
    pub(super) fn finish_first(&mut self) -> bool {
        let others = count() - JOBS.lock().unwrap().len();
        if others != 1 || !work_left() {
            return false;
        }
        crate::trace::mark("closed: finishing file work first");
        self.leaving = true;
        LEAVING.store(self.hwnd.0 as isize, Ordering::Relaxed);
        self.explorer.shell_windows.clear();
        self.keep_places();
        self.close_video();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            SetTimer(Some(self.hwnd), super::TIMER_LEAVING, 100, None);
        }
        true
    }

    /// The hidden window looks whether the work is done, and goes.
    pub(super) fn on_leaving_timer(&mut self) {
        if work_left() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), super::TIMER_LEAVING);
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    pub(super) fn tell_others(&mut self, news: PathNews) {
        tell(self.hwnd, news);
        // (Each window sets its own as it handles a message.)
        theme::set(self.theme_now);
    }

    /// Another window is changing files.
    pub(super) fn on_path_news(&mut self) {
        match path_news() {
            Some(PathNews::Release(paths)) => {
                if self.let_go(&paths) {
                    self.let_go = true;
                    note_let_go();
                }
            }
            Some(PathNews::Moved(from, to)) => {
                self.explorer.history.moved(&from, &to);
                if self.follow_moved(&from, &to) {
                    self.relist();
                    self.columns_refresh();
                }
            }
            Some(PathNews::Settled) => {
                if std::mem::take(&mut self.let_go) {
                    self.refresh_let_go();
                }
            }
            None => {}
        }
    }

    /// Another window saved the settings: the shared ones are taken, and what they change is put in use here.
    pub(super) fn on_settings_sync(&mut self) {
        let Some(s) = SAVED.lock().unwrap().clone() else { return };
        let old = self.settings.clone();
        let (style_dirty, rename_dirty) = (self.style_dirty(), self.rename_dirty());
        self.settings.adopt_shared(&s);
        self.presets_synced(&old, style_dirty, rename_dirty);
        if self.view_only {
            self.settings.viewer_sidebar();
        }
        // Each archive window's folders stay as they are in it.
        if self.archive_only {
            self.settings.archive = old.archive;
        }
        if self.settings == old {
            return;
        }
        self.settings_changed(&old);
    }

    /// Shows what's in the settings now, `old` being what they were: another window's changes, or a reset.
    pub(super) fn settings_changed(&mut self, old: &Settings) {
        // A subtitle style renamed there: videos here in it keep it.
        let names = |s: &Settings| s.subtitle_styles.iter().map(|st| st.name.clone()).collect::<Vec<_>>();
        let (was, now) = (names(old), names(&self.settings));
        if was.len() == now.len() {
            for (a, b) in was.iter().zip(&now).filter(|(a, _)| !now.contains(a)) {
                self.video_style_renamed(a, b);
            }
        }
        let new = &self.settings;
        let mica = old.backdrop != new.backdrop;
        let v = self.view_only;
        let recents = old.recents != new.recents;
        let map = old.page_map != new.page_map;
        let sizes = old.explorer_folder_sizes != new.explorer_folder_sizes;
        let (theme, colours, hidden, cache) = (
            old.window_theme(v) != new.window_theme(v),
            (old.window_theme(v), old.accent, old.accent_custom) != (new.window_theme(v), new.accent, new.accent_custom),
            old.explorer_hidden != new.explorer_hidden,
            old.cache_mb != new.cache_mb,
        );
        if theme {
            self.viewer.theme_changed();
        }
        if colours {
            self.apply_theme();
        }
        if recents {
            self.home.stale();
        }
        if hidden {
            self.hidden_changed();
        }
        if sizes {
            self.folder_sizes_changed();
        }
        if cache {
            self.viewer.set_budget((self.settings.cache_mb as usize) << 20);
        }
        if mica {
            self.apply_mica();
        }
        // Page thumbnails beside a document take room from its page.
        if map {
            self.layout_changed();
        }
        if old.ui_scale != self.settings.ui_scale {
            self.scale_changed();
        }
        self.invalidate();
    }
}
