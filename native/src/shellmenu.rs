//! Windows' own right-click items, the shell context menu (Send to, Pin to Start, 7-Zip, Git, Defender,
//! Dropbox...), read into Looker's menus in Looker's style (merged in after Looker's own items,
//! not Windows' classic menu behind "Show more options").
//!
//! The shell builds its menu into an HMENU (`IContextMenu::QueryContextMenu`); Looker walks that menu (labels,
//! enabled and checked state, icons, submenus) into `Node`s and keeps the `ShellMenu` until the next one, so a pick
//! goes back to the same object by command id (`invoke`). Submenus that fill themselves when opened (Send to, New,
//! Open with) are sent the `WM_INITMENUPOPUP` they'd get from a real menu first. Icons come from each item's bitmap
//! (`hbmpItem`, or the checkmark bitmaps older extensions such as 7-Zip use); owner-drawn ones (`HBMMENU_CALLBACK`)
//! are drawn by the extension into a bitmap of Looker's, once on black and once on white, which gives their alpha.
//!
//! Asking the shell is slow (its extensions: Dropbox's took 280 ms warm, 1.3 s cold, and the New submenu 400 ms),
//! so it all runs on a thread of its own, a single-threaded apartment with a message loop as the extensions expect,
//! which keeps the latest menu and runs picks on it: `request` posts the rows back as `WM_SHELL_MENU`, `invoke`
//! runs one. Looker's own items show at once and these join them when they arrive (`app/shellitems.rs`). That
//! thread runs in a process of its own (see "Where the extensions run" below), so an extension that crashes or
//! hangs costs a menu's rows, not Looker.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODA_DRAWENTIRE, ODS_FLAGS, ODT_MENU};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILCreateFromPathW, ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHGetDesktopFolder,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, DispatchMessageW, GetMenuItemCount, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, PostMessageW, QS_ALLINPUT, TranslateMessage, WM_APP, GetMenuItemInfoW, HBMMENU_CALLBACK, HMENU, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR,
    MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_DATA, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM,
};
use windows::core::{Interface, PCSTR, PCWSTR, PSTR, PWSTR};

use crate::shell_icons::Icon;

/// The command ids the shell may use (Looker's own actions never meet them: a pick carries the id).
const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;
/// `CMIC_MASK_UNICODE`: the W fields are filled.
const CMIC_MASK_UNICODE: u32 = 0x4000;
/// How deep submenus are read (Windows' own go two levels at most; extensions rarely three).
const DEPTH: u32 = 4;

/// The rows asked for are ready: lparam is a `Box<Built>`.
pub const WM_SHELL_MENU: u32 = WM_APP + 42;

/// What a menu is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Files, folders or drives, with more verbs to leave out (Edit, Print when Looker shows its own).
    Items(Vec<PathBuf>, Vec<String>),
    /// A folder's background (the list away from any row).
    Background(PathBuf),
}

/// The rows for request `req` (none when the shell had no menu, or its host process died or hung).
pub struct Built {
    pub req: u64,
    pub nodes: Vec<Node>,
}

#[derive(Debug, PartialEq)]
enum Job {
    Build { req: u64, target: Target, extended: bool, hwnd: isize },
    Invoke { req: u64, id: u16, at: (i32, i32), ctrl: bool, shift: bool, hwnd: isize },
}

// --- Where the extensions run ---------------------------------------------------------------------------------
//
// Other apps' code (Dropbox's, Git's, 7-Zip's...) is loaded to build these menus, as Explorer loads it. A crash in
// one would take Looker down with every explorer tab, so it runs in a process of its own: `looker.exe
// --shell-menu-host` (`host_main`), started on the first menu and kept, which does what the menu thread did
// (`worker`) and talks over its stdin/stdout (`wire`). Looker's side (`client_send`) starts it again after it dies,
// and kills it when a menu takes over 10 s (a hung extension). Should it not start, the menus run in Looker as before.
//
// What a picked row does (Send to > Compressed folder) goes on in that process after the pick. So one that has run a row
// isn't killed: it's let go (its stdin closes, as when Looker closes) and ends by itself once it's quiet (`linger`).

/// This process is the menu host: `post` writes to stdout instead of posting to the window.
static HOST: AtomicBool = AtomicBool::new(false);
/// In the host: rows picked and not done with yet, whether any was picked at all, and a menu being built.
static INVOKING: AtomicUsize = AtomicUsize::new(0);
static INVOKED: AtomicBool = AtomicBool::new(false);
static BUILDING: AtomicBool = AtomicBool::new(false);
/// The host couldn't be started (or `LOOKER_SHELL_INPROC` is set): menus run in Looker's own thread.
static IN_PROCESS: AtomicBool = AtomicBool::new(false);
/// How long a menu may take before its host is taken for hung and killed.
const HUNG: std::time::Duration = std::time::Duration::from_secs(10);

struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    /// Auto-reset: set when a job is queued.
    event: isize,
}

static QUEUE: OnceLock<Queue> = OnceLock::new();

fn queue() -> &'static Queue {
    QUEUE.get_or_init(|| {
        let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.map(|h| h.0 as isize).unwrap_or(0);
        let _ = std::thread::Builder::new().name("shell-menu".into()).spawn(worker);
        Queue { jobs: Mutex::new(VecDeque::new()), event }
    })
}

/// To this process's own menu thread.
fn push_local(job: Job) {
    let q = queue();
    {
        let mut jobs = q.jobs.lock().unwrap();
        // Only the newest menu matters: one still waiting is dropped.
        if matches!(job, Job::Build { .. }) {
            jobs.retain(|j| matches!(j, Job::Invoke { .. }));
        }
        jobs.push_back(job);
    }
    unsafe {
        let _ = windows::Win32::System::Threading::SetEvent(HANDLE(q.event as _));
    }
}

fn push(job: Job) {
    if HOST.load(Ordering::Relaxed) || IN_PROCESS.load(Ordering::Relaxed) || std::env::var_os("LOOKER_SHELL_INPROC").is_some() {
        push_local(job);
        return;
    }
    if let Err(job) = client_send(job) {
        crate::trace::mark("shell menu host didn't start: menus run in Looker");
        IN_PROCESS.store(true, Ordering::Relaxed);
        push_local(job);
    }
}

/// A number for a menu, one for all of this process's windows: they share the host, and it's what tells whose rows are
/// whose.
pub fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Asks for the shell's rows for `target`; they come back to `hwnd` as `WM_SHELL_MENU` with the same `req`.
/// `extended` is Shift held (Windows' extended verbs: Copy as path, Open PowerShell window here...).
pub fn request(hwnd: HWND, req: u64, target: Target, extended: bool) {
    push(Job::Build { req, target, extended, hwnd: hwnd.0 as isize });
}

/// Runs row `id` of request `req`'s menu (if it's still the latest). `at` is the screen point the menu opened at.
pub fn invoke(hwnd: HWND, req: u64, id: u16, at: POINT) {
    let (ctrl, shift) = unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
        (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0)
    };
    push(Job::Invoke { req, id, at: (at.x, at.y), ctrl, shift, hwnd: hwnd.0 as isize });
}

fn worker() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        // Extensions copy to the clipboard and drag (Copy Dropbox link...): OLE, not just COM.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let q = queue();
    let mut current: Option<(u64, ShellMenu)> = None;
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let job = q.jobs.lock().unwrap().pop_front();
        let Some(job) = job else {
            unsafe {
                MsgWaitForMultipleObjectsEx(Some(&[HANDLE(q.event as _)]), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            continue;
        };
        match job {
            Job::Build { req, target, extended, hwnd } => {
                BUILDING.store(true, Ordering::Relaxed);
                current = None; // the old menu goes first (its extensions let go)
                let hwnd = HWND(hwnd as _);
                let built = match &target {
                    Target::Items(paths, skip) => {
                        let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
                        for_items(hwnd, paths, extended, &skip)
                    }
                    Target::Background(folder) => for_background(hwnd, folder, extended),
                };
                let nodes = match built {
                    Some((menu, nodes)) => {
                        current = Some((req, menu));
                        nodes
                    }
                    None => Vec::new(),
                };
                post(hwnd, Built { req, nodes });
                BUILDING.store(false, Ordering::Relaxed);
            }
            Job::Invoke { req, id, at, ctrl, shift, hwnd } => {
                if let Some((r, menu)) = &current {
                    if *r == req {
                        let _ = menu.invoke(HWND(hwnd as _), id, POINT { x: at.0, y: at.1 }, ctrl, shift);
                    }
                }
                let _ = INVOKING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
            }
        }
    }
}

/// The rows to the window (in Looker), or down the pipe to Looker (in the host).
fn post(hwnd: HWND, built: Built) {
    if HOST.load(Ordering::Relaxed) {
        static OUT: Mutex<()> = Mutex::new(());
        let _g = OUT.lock();
        let mut out = std::io::stdout().lock();
        // (Should it fail, Looker is gone or has let this host go: `host_main` ends it.)
        let _ = wire::write_frame(&mut out, &wire::built(&built));
        return;
    }
    post_to_window(hwnd, built);
}

fn post_to_window(hwnd: HWND, built: Built) {
    #[cfg(test)]
    if let Some(tx) = TEST_SINK.lock().unwrap().as_ref() {
        let _ = tx.send(built);
        return;
    }
    let b = Box::into_raw(Box::new(built));
    unsafe {
        if PostMessageW(Some(hwnd), WM_SHELL_MENU, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    }
}

#[cfg(test)]
static TEST_SINK: Mutex<Option<std::sync::mpsc::Sender<Built>>> = Mutex::new(None);

/// `looker.exe --shell-menu-host`: the menu thread in a process of its own, fed from stdin until Looker closes it.
pub fn host_main() {
    HOST.store(true, Ordering::Relaxed);
    let _ = queue();
    let mut input = std::io::stdin().lock();
    while let Some(frame) = wire::read_frame(&mut input) {
        if let Some(job) = wire::job_from(&frame) {
            if matches!(job, Job::Invoke { .. }) {
                INVOKED.store(true, Ordering::Relaxed);
                INVOKING.fetch_add(1, Ordering::Relaxed);
            }
            push_local(job);
        }
    }
    if INVOKED.load(Ordering::Relaxed) {
        linger();
    }
    std::process::exit(0);
}

/// How long the host has to be quiet before it ends, once Looker is done with it: after its picked rows have returned,
/// and while one hasn't (it can be waiting for something).
const QUIET: std::time::Duration = std::time::Duration::from_secs(5);
const STUCK: std::time::Duration = std::time::Duration::from_secs(600);

/// Waits for what the picked rows started: Windows' zipping, a window of an extension's. Nothing says when that's done, so
/// it's taken to be once this process shows no window and does next to nothing for a while.
fn linger() {
    let from = std::time::Instant::now();
    let mut busy = from;
    let mut last = work_done();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let now = work_done();
        // 64 KB read or written, or 50 ms of processor time: an extension that only looks in on something now and then
        // does less.
        if now.0.saturating_sub(last.0) > 64 << 10 || now.1.saturating_sub(last.1) > 500_000 {
            (busy, last) = (std::time::Instant::now(), now);
        }
        if shows_a_window() {
            busy = std::time::Instant::now();
        } else if BUILDING.load(Ordering::Relaxed) && from.elapsed() > STUCK {
            return; // the hung menu it was let go for, going round and round
        }
        let quiet = if INVOKING.load(Ordering::Relaxed) > 0 { STUCK } else { QUIET };
        if busy.elapsed() > quiet {
            return;
        }
    }
}

/// The bytes this process has read and written, and its processor time in 100 ns.
fn work_done() -> (u64, u64) {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS};
    let mut io = IO_COUNTERS::default();
    let (mut made, mut ended, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessIoCounters(GetCurrentProcess(), &mut io);
        let _ = GetProcessTimes(GetCurrentProcess(), &mut made, &mut ended, &mut kernel, &mut user);
    }
    let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    (io.ReadTransferCount + io.WriteTransferCount, ticks(kernel) + ticks(user))
}

fn shows_a_window() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> windows::core::BOOL {
        unsafe {
            let (mut pid, mut r) = (0, RECT::default());
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() && r.right > r.left && r.bottom > r.top {
                *(found.0 as *mut bool) = true;
                return false.into();
            }
            true.into()
        }
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut bool as isize));
    }
    found
}

/// Looker's side of the host: the process, its stdin, which start of it this is, and the menu it's working on
/// (request, window, since when).
struct Client {
    child: Option<std::process::Child>,
    stdin: Option<std::process::ChildStdin>,
    life: u64,
    pending: Option<(u64, isize, std::time::Instant)>,
    /// The menu being built, to build here instead should hosts keep failing.
    last: Option<Job>,
    /// This host has answered a menu; hosts in a row that ended without answering any.
    answered: bool,
    dud: u32,
    /// This host has run a row, which may still be at work.
    invoked: bool,
}

static CLIENT: Mutex<Client> = Mutex::new(Client { child: None, stdin: None, life: 0, pending: None, last: None, answered: false, dud: 0, invoked: false });

/// Starts the host (and its reader), unless it's running.
fn ensure_host(c: &mut Client) -> bool {
    if c.child.as_mut().is_some_and(|ch| ch.try_wait().is_ok_and(|s| s.is_none())) && c.stdin.is_some() {
        return true;
    }
    use std::os::windows::process::CommandExt;
    // (Tests run from the test binary: they name Looker's exe.)
    let Some(exe) = std::env::var_os("LOOKER_SHELL_HOST_EXE").map(PathBuf::from).or_else(|| std::env::current_exe().ok()) else { return false };
    let spawned = std::process::Command::new(exe)
        .arg("--shell-menu-host")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
    let Ok(mut child) = spawned else { return false };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return false;
    };
    c.life += 1;
    c.answered = false;
    c.invoked = false;
    let life = c.life;
    c.child = Some(child);
    c.stdin = Some(stdin);
    let _ = std::thread::Builder::new().name("shell-menu-host".into()).spawn(move || read_host(life, stdout));
    static WATCHDOG: std::sync::Once = std::sync::Once::new();
    WATCHDOG.call_once(|| {
        let _ = std::thread::Builder::new().name("shell-menu-watchdog".into()).spawn(watchdog);
    });
    true
}

/// Starts the host ahead of the first menu (the explorer is showing), so that menu waits only for the extensions.
pub fn warm() {
    if IN_PROCESS.load(Ordering::Relaxed) || std::env::var_os("LOOKER_SHELL_INPROC").is_some() {
        return;
    }
    if let Ok(mut c) = CLIENT.try_lock() {
        if c.child.is_none() && !ensure_host(&mut c) {
            IN_PROCESS.store(true, Ordering::Relaxed);
        }
    }
}

/// Hands `job` to the host; Err(job) when it can't be started.
fn client_send(job: Job) -> Result<(), Job> {
    let mut c = CLIENT.lock().unwrap();
    for _ in 0..2 {
        if !ensure_host(&mut c) {
            return Err(job);
        }
        let frame = wire::job(&job);
        let ok = c.stdin.as_mut().is_some_and(|s| wire::write_frame(s, &frame).is_ok());
        if ok {
            match &job {
                Job::Build { req, hwnd, .. } => c.pending = Some((*req, *hwnd, std::time::Instant::now())),
                Job::Invoke { .. } => {
                    c.invoked = true;
                    // A verb that opens a window (Properties, an editor) may bring it to the front.
                    if let Some(pid) = c.child.as_ref().map(|ch| ch.id()) {
                        unsafe {
                            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
                        }
                    }
                }
            }
            if matches!(job, Job::Build { .. }) {
                c.last = Some(job);
            }
            return Ok(());
        }
        // Its pipe broke (it died): start it again and try once more.
        if let Some(mut ch) = c.child.take() {
            let _ = ch.kill();
        }
        c.stdin = None;
    }
    Err(job)
}

/// The host's answers, to the window that asked. When it ends (crashed, killed as hung), the menu it was building
/// gets no shell rows, and the next one starts it again.
fn read_host(life: u64, mut out: std::process::ChildStdout) {
    while let Some(frame) = wire::read_frame(&mut out) {
        let Some(built) = wire::built_from(&frame) else { continue };
        let hwnd = {
            let mut c = CLIENT.lock().unwrap();
            if c.life != life {
                return;
            }
            // (One asked for before the newest, by this window or another, has no menu any more.)
            let hwnd = c.pending.take_if(|p| p.0 == built.req).map(|p| p.1);
            c.answered = true;
            c.dud = 0;
            hwnd
        };
        if let Some(h) = hwnd {
            post_to_window(HWND(h as _), built);
        }
    }
    let (pending, last, give_up) = {
        let mut c = CLIENT.lock().unwrap();
        if c.life != life {
            return;
        }
        if let Some(mut ch) = c.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        c.stdin = None;
        if !c.answered {
            c.dud += 1;
        }
        (c.pending.take(), c.last.take(), c.dud >= 2)
    };
    crate::trace::mark("shell menu host ended");
    if give_up {
        // Hosts that end before answering anything (they can't start here): the menus are built in Looker, this
        // one too.
        crate::trace::mark("shell menu hosts keep failing: menus run in Looker");
        IN_PROCESS.store(true, Ordering::Relaxed);
        if let (Some(_), Some(job)) = (pending, last) {
            push_local(job);
        }
        return;
    }
    if let Some((req, hwnd, _)) = pending {
        post_to_window(HWND(hwnd as _), Built { req, nodes: Vec::new() });
    }
}

/// A menu the host hasn't answered in `HUNG`: an extension hangs, so the host goes (`read_host` then answers it
/// with no rows). One that has run a row is only let go.
fn watchdog() {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut c = CLIENT.lock().unwrap();
        if !c.pending.is_some_and(|p| p.2.elapsed() > HUNG) {
            continue;
        }
        if !c.invoked {
            crate::trace::mark("shell menu host hung: killed");
            if let Some(ch) = c.child.as_mut() {
                let _ = ch.kill();
            }
            continue;
        }
        crate::trace::mark("shell menu host hung: let go");
        let unanswered = let_go(&mut c);
        drop(c);
        if let Some((req, hwnd, _)) = unanswered {
            post_to_window(HWND(hwnd as _), Built { req, nodes: Vec::new() });
        }
    }
}

/// Leaves the host to end by itself (`linger`); the next menu starts another. Returns the menu it hadn't answered.
fn let_go(c: &mut Client) -> Option<(u64, isize, std::time::Instant)> {
    c.life += 1; // its `read_host` stops listening
    (c.child, c.stdin, c.last) = (None, None, None);
    c.pending.take()
}

/// The pipe's format: frames of a u32 length and that many bytes; jobs and menus in little-endian fields, strings
/// as UTF-16 with a u32 count.
mod wire {
    use super::{Built, Job, Node, Target};
    use crate::shell_icons::Icon;
    use std::io::{Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    const MAX: usize = 64 << 20;

    pub fn write_frame(w: &mut impl Write, body: &[u8]) -> std::io::Result<()> {
        w.write_all(&(body.len() as u32).to_le_bytes())?;
        w.write_all(body)?;
        w.flush()
    }

    pub fn read_frame(r: &mut impl Read) -> Option<Vec<u8>> {
        let mut len = [0u8; 4];
        r.read_exact(&mut len).ok()?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX {
            return None;
        }
        let mut body = vec![0u8; len];
        r.read_exact(&mut body).ok()?;
        Some(body)
    }

    #[derive(Default)]
    struct W(Vec<u8>);

    impl W {
        fn u8(&mut self, v: u8) {
            self.0.push(v);
        }
        fn u16(&mut self, v: u16) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn u32(&mut self, v: u32) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn u64(&mut self, v: u64) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn i64(&mut self, v: i64) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn wide(&mut self, s: &[u16]) {
            self.u32(s.len() as u32);
            for c in s {
                self.u16(*c);
            }
        }
        fn str(&mut self, s: &str) {
            self.wide(&s.encode_utf16().collect::<Vec<_>>());
        }
        fn path(&mut self, p: &std::path::Path) {
            self.wide(&p.as_os_str().encode_wide().collect::<Vec<_>>());
        }
        fn bytes(&mut self, b: &[u8]) {
            self.u32(b.len() as u32);
            self.0.extend_from_slice(b);
        }
    }

    struct R<'a>(&'a [u8]);

    impl R<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            if self.0.len() < n {
                return None;
            }
            let (a, b) = self.0.split_at(n);
            self.0 = b;
            Some(a)
        }
        fn u8(&mut self) -> Option<u8> {
            Some(self.take(1)?[0])
        }
        fn u16(&mut self) -> Option<u16> {
            Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
        }
        fn u32(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn u64(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn i64(&mut self) -> Option<i64> {
            Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn wide(&mut self) -> Option<Vec<u16>> {
            let n = self.u32()? as usize;
            let b = self.take(n.checked_mul(2)?)?;
            Some(b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
        }
        fn str(&mut self) -> Option<String> {
            Some(String::from_utf16_lossy(&self.wide()?))
        }
        fn path(&mut self) -> Option<PathBuf> {
            Some(PathBuf::from(std::ffi::OsString::from_wide(&self.wide()?)))
        }
        fn bytes(&mut self) -> Option<Vec<u8>> {
            let n = self.u32()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }

    pub fn job(j: &Job) -> Vec<u8> {
        let mut w = W::default();
        match j {
            Job::Build { req, target, extended, hwnd } => {
                w.u8(0);
                w.u64(*req);
                w.u8(*extended as u8);
                w.i64(*hwnd as i64);
                match target {
                    Target::Items(paths, skip) => {
                        w.u8(0);
                        w.u32(paths.len() as u32);
                        for p in paths {
                            w.path(p);
                        }
                        w.u32(skip.len() as u32);
                        for s in skip {
                            w.str(s);
                        }
                    }
                    Target::Background(folder) => {
                        w.u8(1);
                        w.path(folder);
                    }
                }
            }
            Job::Invoke { req, id, at, ctrl, shift, hwnd } => {
                w.u8(1);
                w.u64(*req);
                w.u16(*id);
                w.u32(at.0 as u32);
                w.u32(at.1 as u32);
                w.u8(*ctrl as u8);
                w.u8(*shift as u8);
                w.i64(*hwnd as i64);
            }
        }
        w.0
    }

    pub fn job_from(b: &[u8]) -> Option<Job> {
        let mut r = R(b);
        match r.u8()? {
            0 => {
                let req = r.u64()?;
                let extended = r.u8()? != 0;
                let hwnd = r.i64()? as isize;
                let target = match r.u8()? {
                    0 => {
                        let n = r.u32()? as usize;
                        let paths = (0..n).map(|_| r.path()).collect::<Option<Vec<_>>>()?;
                        let n = r.u32()? as usize;
                        let skip = (0..n).map(|_| r.str()).collect::<Option<Vec<_>>>()?;
                        Target::Items(paths, skip)
                    }
                    _ => Target::Background(r.path()?),
                };
                Some(Job::Build { req, target, extended, hwnd })
            }
            _ => {
                let req = r.u64()?;
                let id = r.u16()?;
                let at = (r.u32()? as i32, r.u32()? as i32);
                let ctrl = r.u8()? != 0;
                let shift = r.u8()? != 0;
                let hwnd = r.i64()? as isize;
                Some(Job::Invoke { req, id, at, ctrl, shift, hwnd })
            }
        }
    }

    fn nodes(w: &mut W, nodes: &[Node]) {
        w.u32(nodes.len() as u32);
        for n in nodes {
            match n {
                Node::Separator => w.u8(0),
                Node::Item { id, verb, label, enabled, checked, icon } => {
                    w.u8(1);
                    w.u16(*id);
                    w.str(verb);
                    w.str(label);
                    w.u8(*enabled as u8);
                    w.u8(*checked as u8);
                    match icon {
                        Some(i) => {
                            w.u8(1);
                            w.u32(i.w);
                            w.u32(i.h);
                            w.bytes(&i.bgra);
                        }
                        None => w.u8(0),
                    }
                }
                Node::Sub { label, children } => {
                    w.u8(2);
                    w.str(label);
                    self::nodes(w, children);
                }
            }
        }
    }

    fn nodes_from(r: &mut R, depth: u32) -> Option<Vec<Node>> {
        if depth > 16 {
            return None;
        }
        let n = r.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(match r.u8()? {
                0 => Node::Separator,
                1 => {
                    let id = r.u16()?;
                    let verb = r.str()?;
                    let label = r.str()?;
                    let enabled = r.u8()? != 0;
                    let checked = r.u8()? != 0;
                    let icon = match r.u8()? {
                        0 => None,
                        _ => Some(Icon { w: r.u32()?, h: r.u32()?, bgra: r.bytes()? }),
                    };
                    Node::Item { id, verb, label, enabled, checked, icon }
                }
                _ => Node::Sub { label: r.str()?, children: nodes_from(r, depth + 1)? },
            });
        }
        Some(out)
    }

    pub fn built(b: &Built) -> Vec<u8> {
        let mut w = W::default();
        w.u64(b.req);
        nodes(&mut w, &b.nodes);
        w.0
    }

    pub fn built_from(b: &[u8]) -> Option<Built> {
        let mut r = R(b);
        let req = r.u64()?;
        Some(Built { req, nodes: nodes_from(&mut r, 0)? })
    }
}

#[cfg(test)]
fn count_icons(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            Node::Item { icon, .. } => icon.is_some() as usize,
            Node::Sub { children, .. } => count_icons(children),
            Node::Separator => 0,
        })
        .sum()
}

/// One row of the shell's menu.
pub enum Node {
    Separator,
    Item { id: u16, verb: String, label: String, enabled: bool, checked: bool, icon: Option<Icon> },
    Sub { label: String, children: Vec<Node> },
}

/// The shell's menu, kept alive while Looker's menu shows its items (and until the next one: an item picked may
/// still be running on the object when `invoke` returns).
pub struct ShellMenu {
    cm: IContextMenu,
    hmenu: HMENU,
    /// The folder, for a list background's menu (New, Open in Terminal...).
    dir: Option<Vec<u16>>,
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

/// Verbs Looker's own menu already has (its own versions, which go on its undo stack, open in Looker, or are
/// styled as Looker's): left out of the shell's rows.
const OWN_VERBS: &[&str] = &[
    "looker", // "Open folders in Looker"'s own verb: no use inside Looker
    "open", "opennewwindow", "opennewprocess", "opennewtab", "explore", "openas", "cut", "copy", "paste", "delete", "rename", "properties",
    "copyaspath", "windows.modernshare", "windows.share", "refresh", "undo", "redo",
    // Explorer's Home favourites, beside Looker's own "Add to favourites" (a different list).
    "pintohomefile",
];
/// The package's row (as `shellext` names it) in File Explorer's menu (`shellext`): no use inside Looker.
const OWN_LABELS: &[&str] = &["Open in Looker", "Open folder in Looker", "Open folders in Looker"];
/// Submenus Looker has its own of, by label (a submenu has no verb).
const OWN_SUBS: &[&str] = &["open with", "share"];

/// The same in Windows' language, from where Windows takes them (Open with, Share).
fn own_subs() -> &'static [String] {
    static SUBS: OnceLock<Vec<String>> = OnceLock::new();
    SUBS.get_or_init(|| {
        let theirs = [("shell32.dll", &[5376u32, 5377, 9016, 33011, 33016][..]), ("ntshrui.dll", &[107, 5151, 5168])];
        let mut out: Vec<String> = OWN_SUBS.iter().map(|s| s.to_string()).collect();
        for (dll, ids) in theirs {
            out.extend(strings_of(dll, ids).iter().map(|s| sub_label(s)).filter(|s| !s.is_empty()));
        }
        out
    })
}

fn sub_label(raw: &str) -> String {
    clean_label(raw).trim_end_matches(['.', '\u{2026}']).trim_end().to_lowercase()
}

/// Texts of one of Windows' own DLLs, by number, in the user's language.
fn strings_of(dll: &str, ids: &[u32]) -> Vec<String> {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    unsafe {
        let Ok(m) = LoadLibraryExW(&windows::core::HSTRING::from(dll), None, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE | LOAD_LIBRARY_SEARCH_SYSTEM32) else { return Vec::new() };
        let out = ids
            .iter()
            .filter_map(|&id| {
                let mut buf = [0u16; 256];
                let n = windows::Win32::UI::WindowsAndMessaging::LoadStringW(Some(m.into()), id, PWSTR(buf.as_mut_ptr()), buf.len() as i32);
                (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
            })
            .collect();
        let _ = windows::Win32::Foundation::FreeLibrary(m);
        out
    }
}

/// The shell's menu for files, folders or drives (one parent each, or any mix: then under the desktop by full
/// path, as Explorer's search results do). `extended` is Shift held (Windows' extended verbs: Copy as path,
/// Open PowerShell window here...). `skip` names more verbs to leave out (Edit, Print when Looker shows its own).
pub fn for_items(hwnd: HWND, paths: &[PathBuf], extended: bool, skip: &[&str]) -> Option<(ShellMenu, Vec<Node>)> {
    if paths.is_empty() {
        return None;
    }
    let cm = unsafe { items_menu(hwnd, paths)? };
    build(cm, None, extended, skip)
}

/// The shell's menu for a folder's background (the list away from any row): New, Paste shortcut, Open in
/// Terminal, Git Bash Here...
pub fn for_background(hwnd: HWND, folder: &Path, extended: bool) -> Option<(ShellMenu, Vec<Node>)> {
    let cm = unsafe {
        let pidl = Pidl::new(folder)?;
        let desktop = SHGetDesktopFolder().ok()?;
        let sf: IShellFolder = desktop.BindToObject(pidl.0, None).ok()?;
        sf.CreateViewObject::<IContextMenu>(hwnd).ok()?
    };
    let dir: Vec<u16> = folder.as_os_str().encode_wide_nul();
    build(cm, Some(dir), extended, &[])
}

fn build(cm: IContextMenu, dir: Option<Vec<u16>>, extended: bool, skip: &[&str]) -> Option<(ShellMenu, Vec<Node>)> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
        let menu = ShellMenu { cm, hmenu, dir };
        if menu.cm.QueryContextMenu(hmenu, 0, FIRST, LAST, flags).is_err() {
            return None;
        }
        let cm3 = menu.cm.cast::<IContextMenu3>().ok();
        let cm2 = menu.cm.cast::<IContextMenu2>().ok();
        let w = Walker { cm: &menu.cm, cm3, cm2, skip };
        let nodes = tidy(w.walk(hmenu, 0));
        Some((menu, nodes))
    }
}

impl ShellMenu {

    /// Runs the item picked. `at` is the screen point the menu was opened at (some verbs place a window there).
    fn invoke(&self, hwnd: HWND, id: u16, at: POINT, ctrl: bool, shift: bool) -> windows::core::Result<()> {
        let offset = (id as u32).saturating_sub(FIRST) as usize;
        let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
        if ctrl {
            mask |= CMIC_MASK_CONTROL_DOWN;
        }
        if shift {
            mask |= CMIC_MASK_SHIFT_DOWN;
        }
        let dir = self.dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: mask,
            hwnd,
            // The id as an offset from FIRST, passed where the verb's name would go (MAKEINTRESOURCE).
            lpVerb: PCSTR(offset as *const u8),
            lpVerbW: PCWSTR(offset as *const u16),
            lpDirectoryW: dir,
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: at,
            ..Default::default()
        };
        unsafe { self.cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO) }
    }
}

struct Walker<'a> {
    cm: &'a IContextMenu,
    cm3: Option<IContextMenu3>,
    cm2: Option<IContextMenu2>,
    skip: &'a [&'a str],
}

impl Walker<'_> {
    /// Passes a menu message to the extensions, as a real menu's owner window would.
    unsafe fn send(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        unsafe {
            if let Some(c) = &self.cm3 {
                let mut r = Default::default();
                return c.HandleMenuMsg2(msg, wp, lp, Some(&mut r)).is_ok();
            }
            if let Some(c) = &self.cm2 {
                return c.HandleMenuMsg(msg, wp, lp).is_ok();
            }
            false
        }
    }

    unsafe fn walk(&self, menu: HMENU, depth: u32) -> Vec<Node> {
        let mut out = Vec::new();
        unsafe {
            let n = GetMenuItemCount(Some(menu)).max(0) as u32;
            for i in 0..n {
                let mut mii = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_CHECKMARKS | MIIM_DATA,
                    ..Default::default()
                };
                if GetMenuItemInfoW(menu, i, true, &mut mii).is_err() {
                    continue;
                }
                if mii.fType.0 & MFT_SEPARATOR.0 != 0 {
                    out.push(Node::Separator);
                    continue;
                }
                // The label: asked for again with a buffer the length the first call gave.
                let mut buf = vec![0u16; mii.cch as usize + 1];
                mii.fMask = MIIM_STRING;
                mii.dwTypeData = PWSTR(buf.as_mut_ptr());
                mii.cch = buf.len() as u32;
                let _ = GetMenuItemInfoW(menu, i, true, &mut mii);
                let raw = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
                let label = clean_label(&raw);
                // The rest again (the string call's mask dropped them).
                mii.fMask = MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_BITMAP | MIIM_CHECKMARKS | MIIM_DATA;
                mii.dwTypeData = PWSTR::null();
                mii.cch = 0;
                let _ = GetMenuItemInfoW(menu, i, true, &mut mii);
                if label.is_empty() {
                    continue; // owner-drawn text: nothing Looker can show
                }
                let enabled = mii.fState.0 & MFS_DISABLED.0 == 0;
                if !mii.hSubMenu.is_invalid() {
                    if own_subs().contains(&sub_label(&raw)) || depth >= DEPTH {
                        continue;
                    }
                    // Filled when opened: Send to, New, Open with...
                    self.send(WM_INITMENUPOPUP, WPARAM(mii.hSubMenu.0 as usize), LPARAM(i as isize));
                    let children = tidy(self.walk(mii.hSubMenu, depth + 1));
                    if !children.is_empty() {
                        out.push(Node::Sub { label, children });
                    }
                    continue;
                }
                if mii.wID < FIRST || mii.wID > LAST {
                    continue;
                }
                let verb = self.verb(mii.wID - FIRST);
                let icon = self.icon(&mii);
                let lower = verb.to_lowercase();
                if OWN_VERBS.contains(&lower.as_str()) || OWN_LABELS.contains(&label.replace('&', "").as_str()) || self.skip.iter().any(|s| s.eq_ignore_ascii_case(&lower)) {
                    continue;
                }
                // The same item registered twice (PowerToys' File Locksmith, old and new style): once.
                if out.iter().any(|n| matches!(n, Node::Item { label: l, .. } if *l == label)) {
                    continue;
                }
                out.push(Node::Item { id: mii.wID as u16, verb, label, enabled, checked: mii.fState.0 & MFS_CHECKED.0 != 0, icon });
            }
        }
        out
    }

    /// The item's language-independent verb ("open", "properties", "pintohome"), empty when it has none.
    unsafe fn verb(&self, offset: u32) -> String {
        let mut buf = [0u16; 128];
        unsafe {
            match self.cm.GetCommandString(offset as usize, GCS_VERBW, None, PSTR(buf.as_mut_ptr() as *mut u8), buf.len() as u32) {
                Ok(()) => String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]),
                Err(_) => String::new(),
            }
        }
    }

    unsafe fn icon(&self, mii: &MENUITEMINFOW) -> Option<Icon> {
        unsafe {
            // A bitmap of its own: not none, not HBMMENU_CALLBACK (-1), not one of the HBMMENU_* system ones (1..=11).
            // (Handles can have the top bit set: as a pointer that's negative.)
            let real = |h: HBITMAP| {
                let v = h.0 as isize;
                v != 0 && v != -1 && !(1..=11).contains(&v)
            };
            if mii.hbmpItem == HBMMENU_CALLBACK {
                return self.drawn_icon(mii);
            }
            if real(mii.hbmpItem) {
                return bitmap_icon(mii.hbmpItem);
            }
            if real(mii.hbmpUnchecked) {
                return bitmap_icon(mii.hbmpUnchecked);
            }
            None
        }
    }

    /// An owner-drawn item's icon: the extension draws it into a bitmap of ours, on black and then on white; the
    /// difference is its alpha (GDI drawing keeps none of its own).
    unsafe fn drawn_icon(&self, mii: &MENUITEMINFOW) -> Option<Icon> {
        unsafe {
            let mut mis = MEASUREITEMSTRUCT { CtlType: ODT_MENU, itemID: mii.wID, itemData: mii.dwItemData, ..Default::default() };
            self.send(WM_MEASUREITEM, WPARAM(0), LPARAM(&mut mis as *mut _ as isize));
            let side = mis.itemWidth.max(mis.itemHeight).clamp(16, 64) as i32;
            let draw = |fill: u8| -> Option<Vec<u8>> {
                let dc = CreateCompatibleDC(None);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: side,
                        biHeight: -side,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    let _ = DeleteDC(dc);
                    return None;
                };
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (side * side * 4) as usize);
                px.fill(fill);
                let old = SelectObject(dc, HGDIOBJ(dib.0));
                let mut dis = DRAWITEMSTRUCT {
                    CtlType: ODT_MENU,
                    itemID: mii.wID,
                    itemAction: ODA_DRAWENTIRE,
                    itemState: ODS_FLAGS(0),
                    hwndItem: HWND(std::ptr::null_mut()),
                    hDC: dc,
                    rcItem: RECT { left: 0, top: 0, right: side, bottom: side },
                    itemData: mii.dwItemData,
                    ..Default::default()
                };
                let ok = self.send(WM_DRAWITEM, WPARAM(0), LPARAM(&mut dis as *mut _ as isize));
                let out = ok.then(|| px.to_vec());
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(dc);
                out
            };
            let (black, white) = (draw(0)?, draw(255)?);
            let mut bgra = vec![0u8; black.len()];
            let mut any = false;
            for ((o, b), w) in bgra.chunks_exact_mut(4).zip(black.chunks_exact(4)).zip(white.chunks_exact(4)) {
                // On black a pixel is c*a; on white c*a + 255*(1-a): alpha from the difference, colour premultiplied.
                let a = 255 - (w[1] as i32 - b[1] as i32).clamp(0, 255);
                if a > 0 {
                    any = true;
                }
                o[0] = (b[0] as i32).min(a) as u8;
                o[1] = (b[1] as i32).min(a) as u8;
                o[2] = (b[2] as i32).min(a) as u8;
                o[3] = a as u8;
            }
            any.then_some(Icon { w: side as u32, h: side as u32, bgra })
        }
    }
}

/// A menu bitmap's pixels: 32-bit ones carry premultiplied alpha (as menus draw them); those without any alpha
/// (older 24-bit ones) are opaque.
unsafe fn bitmap_icon(hbm: HBITMAP) -> Option<Icon> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbm.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 256 || h > 256 {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h as u32, Some(bgra.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines != h {
            return None;
        }
        let alpha = bm.bmBitsPixel == 32 && bgra.chunks_exact(4).any(|p| p[3] != 0);
        for p in bgra.chunks_exact_mut(4) {
            if alpha {
                let a = p[3];
                p[0] = p[0].min(a);
                p[1] = p[1].min(a);
                p[2] = p[2].min(a);
            } else {
                p[3] = 255;
            }
        }
        Some(Icon { w: w as u32, h: h as u32, bgra })
    }
}

/// "Open in &Terminal\tCtrl+T" → "Open in Terminal" ("&&" is a literal ampersand).
fn clean_label(s: &str) -> String {
    let s = s.split('\t').next().unwrap_or("");
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// No separator first, last or twice in a row (left behind by the rows taken out).
fn tidy(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes {
        if matches!(n, Node::Separator) && out.last().is_none_or(|l| matches!(l, Node::Separator)) {
            continue;
        }
        out.push(n);
    }
    while out.last().is_some_and(|l| matches!(l, Node::Separator)) {
        out.pop();
    }
    out
}

/// An absolute ID list for a path, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn new(p: &Path) -> Option<Pidl> {
        let pidl = unsafe { ILCreateFromPathW(&windows::core::HSTRING::from(p.as_os_str())) };
        (!pidl.is_null()).then_some(Pidl(pidl))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

unsafe fn items_menu(hwnd: HWND, paths: &[PathBuf]) -> Option<IContextMenu> {
    unsafe {
        let pidls: Vec<Pidl> = paths.iter().filter_map(|p| Pidl::new(p)).collect();
        if pidls.len() != paths.len() {
            return None;
        }
        let parent = |p: &PathBuf| p.parent().map(|q| q.to_string_lossy().to_lowercase());
        let same = paths.iter().all(|p| parent(p) == parent(&paths[0]));
        if same {
            // One folder: its own IShellFolder, the items by their last ID (as Explorer asks).
            let folder: IShellFolder = SHBindToParent(pidls[0].0, None).ok()?;
            let kids: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| ILFindLastID(p.0) as *const _).collect();
            folder.GetUIObjectOf::<IContextMenu>(hwnd, &kids, None).ok()
        } else {
            let desktop = SHGetDesktopFolder().ok()?;
            let full: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
            desktop.GetUIObjectOf::<IContextMenu>(hwnd, &full, None).ok()
        }
    }
}

trait WideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl WideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(Some(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_and_menus_cross_the_pipe() {
        let jobs = [
            Job::Build { req: 7, target: Target::Items(vec![PathBuf::from(r"C:\a b\é.jpg"), PathBuf::from(r"D:\x")], vec!["edit".into()]), extended: true, hwnd: 0x1234 },
            Job::Build { req: 8, target: Target::Background(PathBuf::from(r"C:\Users")), extended: false, hwnd: -5 },
            Job::Invoke { req: 9, id: 42, at: (-100, 2000), ctrl: true, shift: false, hwnd: 77 },
        ];
        for j in jobs {
            assert_eq!(wire::job_from(&wire::job(&j)), Some(j));
        }
        let built = Built {
            req: 3,
            nodes: vec![
                Node::Item { id: 5, verb: "sendto".into(), label: "Tom & Jerry".into(), enabled: true, checked: false, icon: Some(Icon { w: 1, h: 1, bgra: vec![1, 2, 3, 4] }) },
                Node::Separator,
                Node::Sub { label: "New".into(), children: vec![Node::Item { id: 6, verb: String::new(), label: "Folder".into(), enabled: false, checked: true, icon: None }] },
            ],
        };
        let back = wire::built_from(&wire::built(&built)).unwrap();
        assert_eq!(back.req, 3);
        assert_eq!(count_icons(&back.nodes), 1);
        assert!(matches!(&back.nodes[2], Node::Sub { label, children } if label == "New" && matches!(&children[0], Node::Item { id: 6, enabled: false, checked: true, .. })));
        let mut buf = Vec::new();
        wire::write_frame(&mut buf, b"abc").unwrap();
        assert_eq!(wire::read_frame(&mut buf.as_slice()).as_deref(), Some(&b"abc"[..]));
        assert!(wire::built_from(&[1, 2]).is_none());
    }

    /// Menus built in the host process (`LOOKER_SHELL_HOST_EXE`, else the built looker.exe): one arrives, the host
    /// is killed (as a crashing extension would end it), and the next menu still arrives from a new one. Run:
    /// `cargo test --release -- --ignored --nocapture menus_survive_the_host`.
    #[test]
    #[ignore]
    fn menus_survive_the_host() {
        if std::env::var_os("LOOKER_SHELL_HOST_EXE").is_none() {
            let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("looker.exe");
            unsafe { std::env::set_var("LOOKER_SHELL_HOST_EXE", exe) };
        }
        let (tx, rx) = std::sync::mpsc::channel();
        *TEST_SINK.lock().unwrap() = Some(tx);
        let file = std::env::current_dir().unwrap().join("src").join("shellmenu.rs");
        let ask = |req: u64| {
            let t = std::time::Instant::now();
            request(HWND::default(), req, Target::Items(vec![file.clone()], Vec::new()), false);
            let b = rx.recv_timeout(std::time::Duration::from_secs(15)).expect("an answer");
            println!("menu {req}: {} rows in {:.0} ms", b.nodes.len(), t.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(b.req, req);
            b
        };
        assert!(!ask(1).nodes.is_empty());
        assert!(!ask(2).nodes.is_empty());
        let pid = CLIENT.lock().unwrap().child.as_ref().map(|c| c.id()).unwrap();
        CLIENT.lock().unwrap().child.as_mut().unwrap().kill().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!ask(3).nodes.is_empty());
        let pid2 = CLIENT.lock().unwrap().child.as_ref().map(|c| c.id()).unwrap();
        assert_ne!(pid, pid2, "a new host");
        assert!(!IN_PROCESS.load(Ordering::Relaxed));
    }

    #[test]
    fn numbers_are_one_windows_each() {
        let (a, b) = (next_request(), next_request());
        assert!(a != 0 && b > a);
    }

    /// Windows' own names for the submenus Looker has itself (whatever language this runs in, there are some).
    #[test]
    fn windows_own_submenu_names_are_found() {
        assert!(own_subs().len() > OWN_SUBS.len(), "{:?}", own_subs());
        assert_eq!(sub_label("Open &with..."), "open with");
        assert_eq!(sub_label("Sen&d to"), "send to");
    }

    /// Send to > Compressed folder goes on after Looker lets the host go, and the host ends once it's done. (English
    /// Windows; makes its zip in a scratch folder.) Run: `cargo test -- --ignored picked_rows_outlive_looker`.
    #[test]
    #[ignore]
    fn picked_rows_outlive_looker() {
        if std::env::var_os("LOOKER_SHELL_HOST_EXE").is_none() {
            let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("looker.exe");
            unsafe { std::env::set_var("LOOKER_SHELL_HOST_EXE", exe) };
        }
        let (tx, rx) = std::sync::mpsc::channel();
        *TEST_SINK.lock().unwrap() = Some(tx);
        let dir = std::env::temp_dir().join(format!("looker-sendto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("noise.bin");
        // Noise: it doesn't compress, so the zip is as big and takes a moment.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let noise: Vec<u8> = (0..(24usize << 20) / 8)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .collect();
        std::fs::write(&file, &noise).unwrap();
        let req = next_request();
        request(HWND::default(), req, Target::Items(vec![file], Vec::new()), false);
        let b = rx.recv_timeout(std::time::Duration::from_secs(15)).expect("an answer");
        fn find(nodes: &[Node]) -> Option<u16> {
            nodes.iter().find_map(|n| match n {
                Node::Item { id, label, .. } if label.to_lowercase().starts_with("compressed") => Some(*id),
                Node::Sub { children, .. } => find(children),
                _ => None,
            })
        }
        let id = find(&b.nodes).expect("Send to > Compressed folder");
        invoke(HWND::default(), req, id, POINT::default());
        let mut host = {
            let mut c = CLIENT.lock().unwrap();
            let host = c.child.take().unwrap();
            let_go(&mut c);
            host
        };
        let t = std::time::Instant::now();
        let status = loop {
            if let Some(s) = host.try_wait().unwrap() {
                break s;
            }
            assert!(t.elapsed() < std::time::Duration::from_secs(60), "the host never ended");
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        println!("the host ended after {:.1} s", t.elapsed().as_secs_f64());
        assert!(status.success());
        let zip = std::fs::metadata(dir.join("noise.zip")).expect("the zip");
        assert!(zip.len() as usize >= noise.len(), "whole: {} of {}", zip.len(), noise.len());
    }

    #[test]
    fn labels_lose_accelerators() {
        assert_eq!(clean_label("Open in &Terminal"), "Open in Terminal");
        assert_eq!(clean_label("Tom && Jerry\tCtrl+J"), "Tom & Jerry");
    }

    /// Reads a real menu (Windows' and whatever extensions are installed) for this source file and the folder
    /// it's in, and prints it with how long it took. Run: `cargo test --release -- --ignored --nocapture
    /// reads_shell_menus`.
    #[test]
    #[ignore]
    fn reads_shell_menus() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        fn show(nodes: &[Node], depth: usize) {
            for n in nodes {
                let pad = "  ".repeat(depth);
                match n {
                    Node::Separator => println!("{pad}----"),
                    Node::Item { id, verb, label, enabled, icon, .. } => {
                        println!("{pad}{label}  [{verb}] id {id}{}{}", if *enabled { "" } else { " (disabled)" }, icon.as_ref().map_or(String::new(), |i| format!(" icon {}x{}", i.w, i.h)))
                    }
                    Node::Sub { label, children } => {
                        println!("{pad}{label} >");
                        show(children, depth + 1);
                    }
                }
            }
        }
        let file = PathBuf::from(file!()).canonicalize().unwrap_or_else(|_| std::env::current_dir().unwrap().join("src").join("shellmenu.rs"));
        let file = PathBuf::from(file.to_string_lossy().trim_start_matches(r"\\?\"));
        for round in 0..2 {
            let t = std::time::Instant::now();
            let (_m, nodes) = for_items(HWND::default(), std::slice::from_ref(&file), false, &[]).expect("menu");
            println!("--- file menu, round {round}: {:.1} ms, {} icons", t.elapsed().as_secs_f64() * 1000.0, count_icons(&nodes));
            show(&nodes, 0);
        }
        let dir = file.parent().unwrap().to_path_buf();
        let t = std::time::Instant::now();
        let (_m, nodes) = for_background(HWND::default(), &dir, false).expect("background menu");
        println!("--- background menu: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        show(&nodes, 0);
        let t = std::time::Instant::now();
        let (_m, nodes) = for_items(HWND::default(), &[dir.clone(), file.clone()], false, &[]).expect("mixed menu");
        println!("--- folder + file: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        show(&nodes, 0);
    }
}
