//! Decoders in processes of their own (2026-11-17, "crash-proof previews").
//!
//! Every file the viewer, the previews, the strip and the explorer's thumbnails read goes through code Looker
//! doesn't control: Windows' codecs and whatever WIC codecs or thumbnail handlers are installed, FFmpeg, libheif,
//! dav1d, LibRaw, libarchive, PDF and 3D parsers. A crash in any of them (and, with `panic = "abort"`, a panic in
//! any Rust decoder) used to take Looker down with every explorer tab. So they run in `looker.exe --decode-host
//! mta|sta` (`host_main`): one job at a time per host, over its stdin/stdout (`wire`: a u32 length, then the
//! fields); pixels come back in a shared section (`share`/`unshare`), not the pipe.
//!
//! Looker's side keeps two sets of hosts (`Set`): MTA ones for the decode pools (decode.rs) and the archive view's
//! listing, STA ones for thumbnails (thumbs.rs; shell thumbnail providers expect an apartment). A worker takes an
//! idle host or starts one (up to the set's `max`; past that it waits for one to come free), sends its job and
//! blocks on the answer. If the host dies mid-job (`Fail::Crashed`) or takes over `HUNG` and is killed by the
//! watchdog (`Fail::Hung`), the file is remembered (`crashed`) and fails at once from then on; nothing else is
//! touched. The watchdog also lets idle hosts go after `IDLE_KEEP`, keeping one per set. Hosts sit in a job
//! object that kills them when Looker goes, and dies on their unhandled exceptions without Windows' error reporting.
//!
//! Files Looker opens in its own process after their still (a player, the 3D mesh) wait until the host has read
//! them (`App::host_vouches`): the host's read is the canary.
//!
//! Should hosts fail to start (three in a row), everything decodes in Looker as before (`active` is false). Unit
//! tests run in Looker unless `LOOKER_DECODE_HOST_EXE` names a looker.exe; `LOOKER_DECODE_INPROC=1` forces it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile};
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::core::PCWSTR;

use crate::colour::{Output, Space};
use crate::format::Format;
use crate::imaging::{Colour, Decoded, Frame};

/// How long one job may take before its host is taken for hung and killed. Generous: a huge PSD, a RAW or a video
/// on a slow network share can take seconds.
const HUNG: Duration = Duration::from_secs(30);
/// Idle hosts past the first in a set go after this long.
const IDLE_KEEP: Duration = Duration::from_secs(60);

/// What the viewer says when the host crashed on a file (draw_cant_display) or hung on it.
pub const CRASHED: &str = "Its decoder crashed. Looker set the file aside and kept going.";
pub const HUNG_TEXT: &str = "Its decoder stopped responding. Looker set the file aside and kept going.";

/// This process is a host.
static HOST: AtomicBool = AtomicBool::new(false);
/// Hosts can't be started here: everything decodes in Looker.
static OFF: AtomicBool = AtomicBool::new(false);
/// Hosts in a row that didn't start.
static SPAWN_FAILS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Multithreaded apartment: decodes, archive listings.
    Mta,
    /// Single-threaded apartment: thumbnails.
    Sta,
}

struct Host {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    idle_since: Instant,
}

struct Hosts {
    idle: Vec<Host>,
    /// Idle plus busy plus starting.
    alive: usize,
}

struct Set {
    kind: Kind,
    max: usize,
    hosts: Mutex<Hosts>,
    freed: Condvar,
}

fn set(kind: Kind) -> &'static Set {
    static MTA: OnceLock<Set> = OnceLock::new();
    static STA: OnceLock<Set> = OnceLock::new();
    let (cell, max) = match kind {
        // As many as the first window's decode pool has workers, and one for a second preview or window.
        Kind::Mta => (&MTA, std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(2, 4)) + 1),
        Kind::Sta => (&STA, 3),
    };
    cell.get_or_init(|| Set { kind, max, hosts: Mutex::new(Hosts { idle: Vec::new(), alive: 0 }), freed: Condvar::new() })
}

/// Decodes go through hosts (they started, or haven't been tried).
pub fn active() -> bool {
    if HOST.load(Ordering::Relaxed) || OFF.load(Ordering::Relaxed) {
        return false;
    }
    static ENV: OnceLock<bool> = OnceLock::new();
    *ENV.get_or_init(|| {
        if std::env::var_os("LOOKER_DECODE_INPROC").is_some() {
            return false;
        }
        !cfg!(test) || std::env::var_os("LOOKER_DECODE_HOST_EXE").is_some()
    })
}

// --- Files that crashed a host ---------------------------------------------------------------------------------

fn crashes() -> &'static Mutex<HashMap<(PathBuf, u64), &'static str>> {
    static C: OnceLock<Mutex<HashMap<(PathBuf, u64), &'static str>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Why the file at `path` (as of `stamp`) can't be read: its decoder crashed or hung in a host. None if it hasn't.
pub fn crashed(path: &Path, stamp: u64) -> Option<&'static str> {
    crashes().lock().unwrap().get(&(path.to_path_buf(), stamp)).copied()
}

fn remember(path: &Path, stamp: u64, why: &'static str) {
    crate::trace::mark(format!("decode host: {} on {}", if why == CRASHED { "crashed" } else { "hung" }, path.display()));
    crashes().lock().unwrap().insert((path.to_path_buf(), stamp), why);
}

// --- Looker's side --------------------------------------------------------------------------------------------

enum Fail {
    /// No host could be had: do it in Looker.
    NoHost,
    Crashed,
    Hung,
}

/// Runs one job in a host of `kind`: `req` is the request's frame, `read` turns the answer (and the host's
/// process, for its shared sections) into the result.
fn run<T>(kind: Kind, req: &[u8], read: impl FnOnce(&[u8], &Child) -> Option<T>) -> Result<T, Fail> {
    let set = set(kind);
    // A host found dead when written to (it went while idle) is replaced once; that's not this file's doing.
    for _ in 0..2 {
        let Some(mut host) = checkout(set) else { return Err(Fail::NoHost) };
        if wire::write_frame(&mut host.stdin, req).is_err() {
            discard(set, host);
            continue;
        }
        let id = busy_start(&host.child);
        let started = Instant::now();
        let answer = wire::read_frame(&mut host.stdout);
        busy_end(id);
        let Some(answer) = answer else {
            let hung = started.elapsed() >= HUNG;
            discard(set, host);
            return Err(if hung { Fail::Hung } else { Fail::Crashed });
        };
        let out = read(&answer, &host.child);
        match out {
            Some(t) => {
                checkin(set, host);
                return Ok(t);
            }
            // Garbled: something's wrong with that host.
            None => {
                discard(set, host);
                return Err(Fail::Crashed);
            }
        }
    }
    Err(Fail::NoHost)
}

/// The decode pool's job in a host: None when no host can be had (decode in Looker), else what the host made, or
/// why it couldn't (an error, or that it crashed: the file is remembered and fails at once from then on).
pub fn decode(path: &Path, stamp: u64, box_w: u32, box_h: u32, still: bool, out: &Output) -> Option<Result<Decoded, String>> {
    if !active() {
        return None;
    }
    if let Some(why) = crashed(path, stamp) {
        return Some(Err(why.to_string()));
    }
    let mut w = wire::W::default();
    w.u8(wire::DECODE);
    w.path(path);
    w.u32(box_w);
    w.u32(box_h);
    w.u8(still as u8);
    w.space(&out.space);
    w.u32(out.generation);
    match run(Kind::Mta, &w.0, wire::read_decoded) {
        Ok(r) => Some(r),
        Err(Fail::NoHost) => None,
        Err(Fail::Crashed) => {
            remember(path, stamp, CRASHED);
            Some(Err(CRASHED.to_string()))
        }
        Err(Fail::Hung) => {
            remember(path, stamp, HUNG_TEXT);
            Some(Err(HUNG_TEXT.to_string()))
        }
    }
}

/// thumbs.rs's job in a host: None when no host can be had, else the thumbnail (None when nothing could make one,
/// or its maker crashed).
pub fn thumb(job: &crate::thumbs::Job) -> Option<Option<(u32, u32, Vec<u8>)>> {
    if !active() {
        return None;
    }
    if crashed(&job.path, job.stamp).is_some() {
        return Some(None);
    }
    let mut w = wire::W::default();
    w.u8(wire::THUMB);
    w.path(&job.path);
    w.u32(job.size);
    w.u8(job.cloud as u8);
    match run(Kind::Sta, &w.0, wire::read_thumb) {
        Ok(t) => Some(t),
        Err(Fail::NoHost) => None,
        Err(Fail::Crashed) => {
            remember(&job.path, job.stamp, CRASHED);
            Some(None)
        }
        Err(Fail::Hung) => {
            remember(&job.path, job.stamp, HUNG_TEXT);
            Some(None)
        }
    }
}

/// An archive's listing (imaging/archive.rs `list`) read in a host; in Looker when no host can be had.
pub fn list_archive(path: &Path) -> Result<Vec<crate::imaging::archive::Entry>, String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        let mut w = wire::W::default();
        w.u8(wire::LIST);
        w.path(path);
        match run(Kind::Mta, &w.0, |b, _| wire::read_list(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(Fail::Crashed) => {
                remember(path, stamp, CRASHED);
                return Err(CRASHED.to_string());
            }
            Err(Fail::Hung) => {
                remember(path, stamp, HUNG_TEXT);
                return Err(HUNG_TEXT.to_string());
            }
        }
    }
    crate::imaging::archive::list(path)
}

fn checkout(set: &'static Set) -> Option<Host> {
    let mut h = set.hosts.lock().unwrap();
    loop {
        while let Some(mut host) = h.idle.pop() {
            if host.child.try_wait().is_ok_and(|s| s.is_none()) {
                return Some(host);
            }
            h.alive -= 1;
        }
        if OFF.load(Ordering::Relaxed) {
            return None;
        }
        if h.alive < set.max {
            h.alive += 1;
            drop(h);
            let host = spawn(set.kind);
            if host.is_none() {
                let mut h = set.hosts.lock().unwrap();
                h.alive -= 1;
                set.freed.notify_one();
            }
            return host;
        }
        h = set.freed.wait(h).unwrap();
    }
}

fn checkin(set: &Set, mut host: Host) {
    host.idle_since = Instant::now();
    set.hosts.lock().unwrap().idle.push(host);
    set.freed.notify_one();
}

fn discard(set: &Set, mut host: Host) {
    let _ = host.child.kill();
    let _ = host.child.wait();
    set.hosts.lock().unwrap().alive -= 1;
    set.freed.notify_one();
}

fn spawn(kind: Kind) -> Option<Host> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::var_os("LOOKER_DECODE_HOST_EXE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())?;
    let t = Instant::now();
    let spawned = std::process::Command::new(exe)
        .arg("--decode-host")
        .arg(if kind == Kind::Sta { "sta" } else { "mta" })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
    let Ok(mut child) = spawned else {
        if SPAWN_FAILS.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
            crate::trace::mark("decode hosts don't start: decoding in Looker");
            OFF.store(true, Ordering::Relaxed);
        }
        return None;
    };
    SPAWN_FAILS.store(0, Ordering::Relaxed);
    if let Some(job) = job() {
        unsafe {
            let _ = windows::Win32::System::JobObjects::AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
        }
    }
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return None;
    };
    crate::trace::mark(format!("decode host started ({}) in {:.1} ms", if kind == Kind::Sta { "sta" } else { "mta" }, t.elapsed().as_secs_f64() * 1000.0));
    static WATCHDOG: std::sync::Once = std::sync::Once::new();
    WATCHDOG.call_once(|| {
        let _ = std::thread::Builder::new().name("decode-watchdog".into()).spawn(watchdog);
    });
    Some(Host { child, stdin, stdout, idle_since: Instant::now() })
}

/// The job object hosts go in: they die with Looker, and on an unhandled exception at once (no error report to
/// wait for, which held the crash up by seconds).
fn job() -> Option<HANDLE> {
    use windows::Win32::System::JobObjects::*;
    static JOB: OnceLock<Option<isize>> = OnceLock::new();
    JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32).ok()?;
        Some(job.0 as isize)
    })
    .map(|h| HANDLE(h as _))
}

/// Hosts working on a job: (ticket, process handle, since).
static BUSY: Mutex<Vec<(u64, isize, Instant)>> = Mutex::new(Vec::new());

fn busy_start(child: &Child) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    BUSY.lock().unwrap().push((id, child.as_raw_handle() as isize, Instant::now()));
    id
}

fn busy_end(id: u64) {
    BUSY.lock().unwrap().retain(|b| b.0 != id);
}

/// Kills a host whose job has run past `HUNG` (its reader then sees the pipe end), and lets idle hosts go.
fn watchdog() {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        for b in BUSY.lock().unwrap().iter().filter(|b| b.2.elapsed() > HUNG) {
            unsafe {
                let _ = TerminateProcess(HANDLE(b.1 as _), 1);
            }
        }
        for kind in [Kind::Mta, Kind::Sta] {
            let set = set(kind);
            let mut h = set.hosts.lock().unwrap();
            // Oldest idle first (checkin pushes, checkout pops the newest).
            while h.idle.len() > 1 && h.idle[0].idle_since.elapsed() > IDLE_KEEP {
                let mut host = h.idle.remove(0);
                h.alive -= 1;
                let _ = host.child.kill();
                let _ = host.child.wait();
            }
        }
    }
}

/// Copies the pixels out of a host's shared section (`share`) and closes it.
fn unshare(child: &Child, handle: u64, lens: &[usize]) -> Option<Vec<Vec<u8>>> {
    let total: usize = lens.iter().sum();
    if total == 0 {
        return Some(lens.iter().map(|_| Vec::new()).collect());
    }
    unsafe {
        let mut local = HANDLE::default();
        DuplicateHandle(HANDLE(child.as_raw_handle()), HANDLE(handle as _), GetCurrentProcess(), &mut local, 0, false, DUPLICATE_SAME_ACCESS).ok()?;
        let view = MapViewOfFile(local, FILE_MAP_READ, 0, 0, total);
        if view.Value.is_null() {
            let _ = CloseHandle(local);
            return None;
        }
        let base = view.Value as *const u8;
        let mut out = Vec::with_capacity(lens.len());
        let mut at = 0;
        for &n in lens {
            let mut v = Vec::<u8>::with_capacity(n);
            std::ptr::copy_nonoverlapping(base.add(at), v.as_mut_ptr(), n);
            v.set_len(n);
            out.push(v);
            at += n;
        }
        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(local);
        Some(out)
    }
}

// --- The host -------------------------------------------------------------------------------------------------

/// `looker.exe --decode-host mta|sta`: decodes jobs from stdin until Looker closes it.
pub fn host_main(sta: bool) {
    use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode};
    HOST.store(true, Ordering::Relaxed);
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        let _ = CoInitializeEx(None, if sta { COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE } else { COINIT_MULTITHREADED });
    }
    let wic: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok() };
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    // The last answer's shared section, open until Looker has taken it (it asks again only after).
    let mut shared: Option<HANDLE> = None;
    while let Some(frame) = wire::read_frame(&mut input) {
        if let Some(h) = shared.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        let mut w = wire::W::default();
        let mut r = wire::R(&frame);
        match r.u8() {
            Some(wire::DECODE) => {
                let (Some(path), Some(bw), Some(bh), Some(still), Some(space), Some(generation)) = (r.path(), r.u32(), r.u32(), r.u8(), r.space(), r.u32()) else { break };
                test_hooks(&path);
                let out = Output { space, generation };
                let result = match &wic {
                    Some(f) => crate::imaging::decode_for_screen(f, &path, bw, bh, still != 0, &out),
                    None => Err("WIC is unavailable".into()),
                }
                .map(|mut d| {
                    if d.histogram.is_none() && !matches!(d.colour, Colour::Linear { .. }) {
                        d.histogram = d.frames.first().map(|f| Box::new(crate::metadata::Histogram::of(&f.pixels)));
                    }
                    d
                });
                shared = w.decoded(&result);
            }
            Some(wire::THUMB) => {
                let (Some(path), Some(size), Some(cloud)) = (r.path(), r.u32(), r.u8()) else { break };
                test_hooks(&path);
                let job = crate::thumbs::Job { path, stamp: 0, size, cloud: cloud != 0 };
                let t = crate::thumbs::load(wic.as_ref(), &job);
                shared = w.thumb(&t);
            }
            Some(wire::LIST) => {
                let Some(path) = r.path() else { break };
                test_hooks(&path);
                w.list(&crate::imaging::archive::list(&path));
            }
            _ => break,
        }
        if wire::write_frame(&mut output, &w.0).is_err() {
            break;
        }
    }
    std::process::exit(0);
}

/// Test hooks, for checking the crash and hang paths headlessly: a file whose name contains
/// `LOOKER_TEST_CRASH`'s text crashes the host as a C decoder would (an access violation), `LOOKER_TEST_PANIC`'s
/// panics (an abort, as a Rust decoder's would), `LOOKER_TEST_HANG`'s never answers.
fn test_hooks(path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let hit = |var: &str| std::env::var(var).ok().filter(|v| !v.is_empty()).is_some_and(|v| name.contains(&v.to_lowercase()));
    if hit("LOOKER_TEST_CRASH") {
        unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
    }
    if hit("LOOKER_TEST_PANIC") {
        panic!("LOOKER_TEST_PANIC");
    }
    if hit("LOOKER_TEST_HANG") {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}

/// Puts `chunks` one after another in a new shared section; its handle (0 for nothing), left open for Looker to
/// duplicate.
fn share(chunks: &[&[u8]]) -> Option<HANDLE> {
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    if total == 0 {
        return None;
    }
    unsafe {
        let h = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, (total as u64 >> 32) as u32, total as u32, PCWSTR::null()).ok()?;
        let view: MEMORY_MAPPED_VIEW_ADDRESS = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, total);
        if view.Value.is_null() {
            let _ = CloseHandle(h);
            return None;
        }
        let mut at = 0;
        for c in chunks {
            std::ptr::copy_nonoverlapping(c.as_ptr(), (view.Value as *mut u8).add(at), c.len());
            at += c.len();
        }
        let _ = UnmapViewOfFile(view);
        Some(h)
    }
}

/// Every format by its number (`Format as u8`), for the wire.
const FORMATS: [Format; 33] = [
    Format::Unknown,
    Format::Jpeg,
    Format::Png,
    Format::Bmp,
    Format::Gif,
    Format::Tiff,
    Format::Webp,
    Format::Ico,
    Format::Heif,
    Format::Avif,
    Format::Svg,
    Format::Psd,
    Format::JpegXl,
    Format::Tga,
    Format::Dds,
    Format::Raw,
    Format::JpegXr,
    Format::Jpeg2000,
    Format::Cur,
    Format::Pcx,
    Format::Pnm,
    Format::Xcf,
    Format::Qoi,
    Format::Exr,
    Format::Radiance,
    Format::Pdf,
    Format::Mtl,
    Format::Text,
    Format::Vtf,
    Format::Model,
    Format::Video,
    Format::Audio,
    Format::Archive,
];

/// The pipe's format: frames of a u32 length and that many bytes; fields little-endian, strings UTF-16 with a u32
/// count. Requests start with their kind; answers with the host's trace lines since the last.
mod wire {
    use super::*;

    pub const DECODE: u8 = 1;
    pub const THUMB: u8 = 2;
    pub const LIST: u8 = 3;

    const MAX: usize = 256 << 20;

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
    pub struct W(pub Vec<u8>);

    impl W {
        pub fn u8(&mut self, v: u8) {
            self.0.push(v);
        }
        pub fn u32(&mut self, v: u32) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn u64(&mut self, v: u64) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn i64(&mut self, v: i64) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn f32(&mut self, v: f32) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn f64(&mut self, v: f64) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn bytes(&mut self, b: &[u8]) {
            self.u32(b.len() as u32);
            self.0.extend_from_slice(b);
        }
        pub fn str(&mut self, s: &str) {
            self.bytes(s.as_bytes());
        }
        pub fn path(&mut self, p: &Path) {
            use std::os::windows::ffi::OsStrExt;
            let w: Vec<u16> = p.as_os_str().encode_wide().collect();
            self.u32(w.len() as u32);
            for c in w {
                self.0.extend_from_slice(&c.to_le_bytes());
            }
        }
        pub fn space(&mut self, s: &Space) {
            match s {
                Space::Srgb => self.u8(0),
                Space::Icc(b) => {
                    self.u8(1);
                    self.bytes(b);
                }
                Space::Scrgb { white_nits, hdr } => {
                    self.u8(2);
                    self.f32(*white_nits);
                    self.u8(*hdr as u8);
                }
            }
        }
        fn colour(&mut self, c: &Colour) {
            match c {
                Colour::Srgb => self.u8(0),
                Colour::Icc(b) => {
                    self.u8(1);
                    self.bytes(b);
                }
                Colour::AdobeRgb => self.u8(2),
                Colour::Display => self.u8(3),
                Colour::Linear { absolute, peak } => {
                    self.u8(4);
                    self.u8(*absolute as u8);
                    self.f32(*peak);
                }
            }
        }
        /// The host's trace since the last answer, carried to Looker's (trace.rs).
        fn trace(&mut self) {
            let lines = crate::trace::take();
            self.u32(lines.len() as u32);
            for l in &lines {
                self.str(l);
            }
        }

        /// A decode's answer; the shared section its pixels are in.
        pub fn decoded(&mut self, r: &Result<Decoded, String>) -> Option<HANDLE> {
            self.trace();
            let d = match r {
                Ok(d) => d,
                Err(e) => {
                    self.u8(1);
                    self.str(e);
                    return None;
                }
            };
            self.u8(0);
            for v in [d.width, d.height, d.native_width, d.native_height] {
                self.u32(v);
            }
            self.u8(d.format as u8);
            match d.taken {
                Some(t) => {
                    self.u8(1);
                    self.u32(t.dwLowDateTime);
                    self.u32(t.dwHighDateTime);
                }
                None => self.u8(0),
            }
            self.u8(d.vector as u8);
            self.u32(d.pages);
            self.u32(d.page_sizes.len() as u32);
            for (w, h) in &d.page_sizes {
                self.f32(*w);
                self.f32(*h);
            }
            self.f64(d.page_scale);
            match &d.histogram {
                Some(h) => {
                    self.u8(1);
                    for a in [&h.red, &h.green, &h.blue, &h.luma] {
                        for v in a.iter() {
                            self.u32(*v);
                        }
                    }
                    self.u32(h.max);
                }
                None => self.u8(0),
            }
            self.colour(&d.colour);
            self.u32(d.generation);
            self.u32(d.frames.len() as u32);
            for f in &d.frames {
                self.u32(f.delay_ms);
                self.u64(f.pixels.len() as u64);
            }
            let chunks: Vec<&[u8]> = d.frames.iter().map(|f| f.pixels.as_slice()).collect();
            let h = share(&chunks);
            self.u64(h.map_or(0, |h| h.0 as u64));
            h
        }

        pub fn thumb(&mut self, t: &Option<(u32, u32, Vec<u8>)>) -> Option<HANDLE> {
            self.trace();
            let Some((w, h, px)) = t else {
                self.u8(1);
                return None;
            };
            self.u8(0);
            self.u32(*w);
            self.u32(*h);
            self.u64(px.len() as u64);
            let s = share(&[px]);
            self.u64(s.map_or(0, |h| h.0 as u64));
            s
        }

        pub fn list(&mut self, r: &Result<Vec<crate::imaging::archive::Entry>, String>) {
            self.trace();
            match r {
                Ok(list) => {
                    self.u8(0);
                    self.u32(list.len() as u32);
                    for e in list {
                        self.str(&e.path);
                        self.i64(e.size);
                        self.i64(e.mtime);
                        self.u8(e.dir as u8 | (e.encrypted as u8) << 1);
                    }
                }
                Err(e) => {
                    self.u8(1);
                    self.str(e);
                }
            }
        }
    }

    pub struct R<'a>(pub &'a [u8]);

    impl R<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            if self.0.len() < n {
                return None;
            }
            let (a, b) = self.0.split_at(n);
            self.0 = b;
            Some(a)
        }
        pub fn u8(&mut self) -> Option<u8> {
            self.take(1).map(|b| b[0])
        }
        pub fn u32(&mut self) -> Option<u32> {
            self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn u64(&mut self) -> Option<u64> {
            self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn i64(&mut self) -> Option<i64> {
            self.take(8).map(|b| i64::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn f32(&mut self) -> Option<f32> {
            self.take(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn f64(&mut self) -> Option<f64> {
            self.take(8).map(|b| f64::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn bytes(&mut self) -> Option<Vec<u8>> {
            let n = self.u32()? as usize;
            self.take(n).map(|b| b.to_vec())
        }
        pub fn str(&mut self) -> Option<String> {
            String::from_utf8(self.bytes()?).ok()
        }
        pub fn path(&mut self) -> Option<PathBuf> {
            use std::os::windows::ffi::OsStringExt;
            let n = self.u32()? as usize;
            let b = self.take(n * 2)?;
            let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some(PathBuf::from(std::ffi::OsString::from_wide(&w)))
        }
        pub fn space(&mut self) -> Option<Space> {
            Some(match self.u8()? {
                0 => Space::Srgb,
                1 => Space::Icc(std::sync::Arc::new(self.bytes()?)),
                2 => Space::Scrgb { white_nits: self.f32()?, hdr: self.u8()? != 0 },
                _ => return None,
            })
        }
        fn colour(&mut self) -> Option<Colour> {
            Some(match self.u8()? {
                0 => Colour::Srgb,
                1 => Colour::Icc(std::sync::Arc::new(self.bytes()?)),
                2 => Colour::AdobeRgb,
                3 => Colour::Display,
                4 => Colour::Linear { absolute: self.u8()? != 0, peak: self.f32()? },
                _ => return None,
            })
        }
        /// The host's trace lines, into Looker's.
        fn trace(&mut self) -> Option<()> {
            let n = self.u32()?;
            let mut lines = Vec::with_capacity(n as usize);
            for _ in 0..n {
                lines.push(self.str()?);
            }
            crate::trace::adopt("host", lines);
            Some(())
        }
    }

    pub fn read_decoded(b: &[u8], child: &Child) -> Option<Result<Decoded, String>> {
        let mut r = R(b);
        r.trace()?;
        if r.u8()? != 0 {
            return Some(Err(r.str()?));
        }
        let (width, height, native_width, native_height) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        let format = *FORMATS.get(r.u8()? as usize)?;
        let taken = match r.u8()? {
            0 => None,
            _ => Some(windows::Win32::Foundation::FILETIME { dwLowDateTime: r.u32()?, dwHighDateTime: r.u32()? }),
        };
        let vector = r.u8()? != 0;
        let pages = r.u32()?;
        let n = r.u32()? as usize;
        let mut page_sizes = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            page_sizes.push((r.f32()?, r.f32()?));
        }
        let page_scale = r.f64()?;
        let histogram = match r.u8()? {
            0 => None,
            _ => {
                let mut h = crate::metadata::Histogram { red: [0; 256], green: [0; 256], blue: [0; 256], luma: [0; 256], max: 1 };
                for a in [&mut h.red, &mut h.green, &mut h.blue, &mut h.luma] {
                    for v in a.iter_mut() {
                        *v = r.u32()?;
                    }
                }
                h.max = r.u32()?;
                Some(Box::new(h))
            }
        };
        let colour = r.colour()?;
        let generation = r.u32()?;
        let count = r.u32()? as usize;
        let mut delays = Vec::with_capacity(count.min(1 << 16));
        let mut lens = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            delays.push(r.u32()?);
            lens.push(r.u64()? as usize);
        }
        let handle = r.u64()?;
        let pixels = unshare(child, handle, &lens)?;
        let frames = pixels.into_iter().zip(delays).map(|(pixels, delay_ms)| Frame { pixels, delay_ms }).collect();
        Some(Ok(Decoded { width, height, frames, native_width, native_height, format, taken, vector, pages, page_sizes, page_scale, histogram, colour, generation }))
    }

    pub fn read_thumb(b: &[u8], child: &Child) -> Option<Option<(u32, u32, Vec<u8>)>> {
        let mut r = R(b);
        r.trace()?;
        if r.u8()? != 0 {
            return Some(None);
        }
        let (w, h, len, handle) = (r.u32()?, r.u32()?, r.u64()? as usize, r.u64()?);
        let px = unshare(child, handle, &[len])?.pop()?;
        Some(Some((w, h, px)))
    }

    pub fn read_list(b: &[u8]) -> Option<Result<Vec<crate::imaging::archive::Entry>, String>> {
        let mut r = R(b);
        r.trace()?;
        if r.u8()? != 0 {
            return Some(Err(r.str()?));
        }
        let n = r.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            let (path, size, mtime, flags) = (r.str()?, r.i64()?, r.i64()?, r.u8()?);
            out.push(crate::imaging::archive::Entry { path, size, mtime, dir: flags & 1 != 0, encrypted: flags & 2 != 0 });
        }
        Some(Ok(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The format table matches the enum's numbering.
    #[test]
    fn formats_by_number() {
        for (i, f) in FORMATS.iter().enumerate() {
            assert_eq!(*f as usize, i, "{f:?}");
        }
        assert_eq!(Format::Archive as usize, 32);
    }

    #[test]
    fn spaces_round_trip() {
        for s in [Space::Srgb, Space::Icc(std::sync::Arc::new(vec![1, 2, 3])), Space::Scrgb { white_nits: 180.0, hdr: true }] {
            let mut w = wire::W::default();
            w.space(&s);
            assert!(wire::R(&w.0).space() == Some(s));
        }
    }
}
