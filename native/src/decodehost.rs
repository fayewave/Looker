//! Decoders in processes of their own (2026-11-17, "crash-proof previews").
//!
//! Every file the viewer, the previews, the strip and the explorer read goes through code Looker doesn't control:
//! Windows' codecs and whatever WIC codecs, thumbnail and icon handlers are installed, FFmpeg, libheif, dav1d,
//! LibRaw, libarchive, PDF and 3D parsers, EXIF and XMP readers. A crash in any of them (and, with `panic =
//! "abort"`, a panic in any Rust decoder) used to take Looker down with every explorer tab. So they run in
//! `looker.exe --decode-host mta|sta` (`host_main`): one job at a time per host, over its stdin/stdout (`wire`: a
//! u32 length, then the fields); big pixels come back in a shared section (`share`/`unshare`), not the pipe.
//!
//! What runs there: the decode pools (decode.rs), thumbnails (thumbs.rs), Windows' icons (shell_icons.rs), the
//! archive view's listing, thumbnails, extraction and adding files (app/archive.rs, app/extract.rs), the info
//! card's and the explorer's metadata (metadata.rs, the explorer's columns), video and audio probes, an audio
//! file's cover, a motion photo's video (vetted before its player opens it), playback and subtitles (sessions:
//! mediahost.rs, subshost.rs), an open document's pages (dochost.rs), the full-size pictures user actions work from and the 3D viewer's mesh (jobs.rs).
//!
//! Looker's side keeps three sets of hosts (`Set`): MTA ones for decodes, archives and metadata, STA ones for
//! thumbnails (shell thumbnail providers expect an apartment), and one STA host for icons (so icons never wait
//! behind thumbnails). A worker takes an idle host or starts one (up to the set's `max`; past that it waits for one
//! to come free), sends its job and blocks on the answer; long jobs send progress frames before it (`run`'s
//! `progress`, which can ask the host to stop through an event duplicated into it: `Cancel`). If the host dies
//! mid-job (`Fail::Crashed`) or goes `HUNG` without a word and is killed by the watchdog (`Fail::Hung`), the file is
//! remembered (`crashed`) and fails at once from then on; nothing else is touched. (Metadata that crashes a host is
//! remembered apart, `meta_crashed`: the file still shows, without its details.) The watchdog also lets idle hosts
//! go after `IDLE_KEEP`, keeping one per set. Hosts sit in a job object that kills them when Looker goes, and dies
//! on their unhandled exceptions without Windows' error reporting.
//!
//! What still reads a file's contents in Looker: Windows' own PDF renderer (pages.rs, print.rs). (`App::host_vouches` still keeps a file
//! that crashed a host from opening again).
//!
//! Should hosts fail to start (three in a row), everything runs in Looker as before (`active` is false). Unit
//! tests run in Looker unless `LOOKER_DECODE_HOST_EXE` names a looker.exe; `LOOKER_DECODE_INPROC=1` forces it.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, INFINITE, ResetEvent, SetEvent, TerminateProcess, WaitForSingleObject};
use windows::core::PCWSTR;

use crate::colour::{Output, Space};
use crate::format::Format;
use crate::imaging::archive::{Entry, Extracted, Listing};
use crate::imaging::{Colour, Decoded, Frame};
use crate::metadata::{Exif, ExifTime};

mod jobs;
pub use jobs::{full_image, full_image_own_space, load_mesh, page_text, pdf_page, workbook};

/// How long a job may go without a word (an answer or progress) before its host is taken for hung and killed.
/// Generous: a huge PSD, a RAW or a video on a slow network share can take seconds.
const HUNG: Duration = Duration::from_secs(30);
/// Idle hosts past the first in a set go after this long.
const IDLE_KEEP: Duration = Duration::from_secs(60);

/// What the viewer says when the host crashed on a file (draw_cant_display) or hung on it.
pub const CRASHED: &str = "Its decoder crashed. Looker set the file aside and kept going.";
pub const HUNG_TEXT: &str = "Its decoder stopped responding. Looker set the file aside and kept going.";

/// This process is a host.
static HOST: AtomicBool = AtomicBool::new(false);
/// Hosts can't be started here: everything runs in Looker.
static OFF: AtomicBool = AtomicBool::new(false);
/// Hosts in a row that didn't start.
static SPAWN_FAILS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Multithreaded apartment: decodes, archives, metadata, probes.
    Mta,
    /// Single-threaded apartment: thumbnails.
    Sta,
    /// Single-threaded apartment, one host: Windows' icons.
    Icons,
    /// Multithreaded apartment: playback's sessions (mediahost.rs) and open documents (dochost.rs), one host each for
    /// as long as it's open.
    Media,
}

struct Host {
    child: Child,
    born: Instant,
    stdin: ChildStdin,
    stdout: ChildStdout,
    idle_since: Instant,
    /// It has drawn a PDF: Windows' renderer takes ~200 ms to start in a process, then ~10 a page.
    pdf: bool,
}

/// Which host a job would rather have.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    /// Any, though not one that has drawn a PDF while there's another.
    Any,
    /// One that has drawn a PDF, else any.
    Pdf,
    /// One that has drawn a PDF and is free, or none.
    PdfNow,
}

struct Hosts {
    idle: Vec<Host>,
    /// Idle plus busy plus starting.
    alive: usize,
    /// Urgent checkouts waiting for a host (`URGENT`).
    urgent_waiting: usize,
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
    static ICONS: OnceLock<Set> = OnceLock::new();
    static MEDIA: OnceLock<Set> = OnceLock::new();
    let (cell, max) = match kind {
        // As many as the first window's decode pool has workers, and one for a second preview or window.
        Kind::Mta => (&MTA, std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(2, 4)) + 1),
        Kind::Sta => (&STA, 3),
        Kind::Icons => (&ICONS, 1),
        // Each is held for as long as its file is open (a video, its subtitles and its seek bar's previews are three),
        // so nobody waits for one: past this many, files open in Looker itself (`checkout`).
        Kind::Media => (&MEDIA, 32),
    };
    cell.get_or_init(|| Set { kind, max, hosts: Mutex::new(Hosts { idle: Vec::new(), alive: 0, urgent_waiting: 0 }), freed: Condvar::new() })
}

/// Jobs go through hosts (they started, or haven't been tried).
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

/// Whether an error is a host's crash or hang (`CRASHED`, `HUNG_TEXT`).
pub fn is_crash(e: &str) -> bool {
    e == CRASHED || e == HUNG_TEXT
}

fn remember(path: &Path, stamp: u64, why: &'static str) {
    crate::trace::mark(format!("decode host: {} on {}", if why == CRASHED { "crashed" } else { "hung" }, path.display()));
    crashes().lock().unwrap().insert((path.to_path_buf(), stamp), why);
}

/// `remember` for a failure, and the message for it.
fn failed(path: &Path, stamp: u64, f: &Fail) -> String {
    let why = if matches!(f, Fail::Hung) { HUNG_TEXT } else { CRASHED };
    remember(path, stamp, why);
    why.to_string()
}

/// A failure's message without setting the file aside.
fn quiet(f: &Fail) -> String {
    crate::trace::mark(format!("decode host: a session {}", if matches!(f, Fail::Hung) { "hung" } else { "crashed" }));
    (if matches!(f, Fail::Hung) { HUNG_TEXT } else { CRASHED }).to_string()
}

/// Files whose metadata (or probe) crashed a host: read without it from then on. The file itself may still show.
fn meta_crashes() -> &'static Mutex<HashSet<PathBuf>> {
    static C: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn meta_crashed(path: &Path) -> bool {
    meta_crashes().lock().unwrap().contains(path)
}

fn meta_failed(path: &Path) {
    crate::trace::mark(format!("decode host: metadata crashed on {}", path.display()));
    meta_crashes().lock().unwrap().insert(path.to_path_buf());
}

// --- Looker's side --------------------------------------------------------------------------------------------

enum Fail {
    /// No host could be had: do it in Looker.
    NoHost,
    Crashed,
    Hung,
}

/// An event a long job's host checks to stop early (a session's: interrupts its read), duplicated into it
/// (`remote`, its handle there).
pub(crate) struct Cancel {
    event: isize,
    remote: u64,
}

// SAFETY: an event handle; setting it from any thread is what it's for.
unsafe impl Send for Cancel {}
unsafe impl Sync for Cancel {}

impl Cancel {
    fn new(child: &Child) -> Option<Cancel> {
        unsafe {
            let event = CreateEventW(None, true, false, PCWSTR::null()).ok()?;
            let mut remote = HANDLE::default();
            if DuplicateHandle(GetCurrentProcess(), event, HANDLE(child.as_raw_handle()), &mut remote, 0, false, DUPLICATE_SAME_ACCESS).is_err() {
                let _ = CloseHandle(event);
                return None;
            }
            Some(Cancel { event: event.0 as isize, remote: remote.0 as u64 })
        }
    }

    pub(crate) fn set(&self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.event as _));
        }
    }

    fn reset(&self) {
        unsafe {
            let _ = ResetEvent(HANDLE(self.event as _));
        }
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(HANDLE(self.event as _));
        }
    }
}

/// A host of the media set held for one decoder or reader for as long as it's open (mediahost.rs): calls go one at
/// a time; a crash or hang ends it (the file is set aside); closing hands the host back.
pub(crate) struct Session {
    host: Option<Host>,
    cancel: Option<std::sync::Arc<Cancel>>,
    path: PathBuf,
    stamp: u64,
    /// A crash or hang sets the file aside (not for subtitles: the video they're in still plays).
    remember: bool,
}

impl Session {
    /// Opens a session of kind `req` on `path` (`fields` after it): itself and the host's answer (after its tag).
    /// Err(None): no host can be had (open it in Looker); Err(Some(why)): it crashed or hung opening.
    pub(crate) fn open(req: u8, path: &Path, fields: &dyn Fn(&mut wire::W)) -> Result<(Session, Vec<u8>), Option<String>> {
        Session::open_as(req, path, fields, true)
    }

    /// `open` for a session whose crash or hang doesn't set `path` aside (a video's subtitles).
    pub(crate) fn open_quiet(req: u8, path: &Path, fields: &dyn Fn(&mut wire::W)) -> Result<(Session, Vec<u8>), Option<String>> {
        Session::open_as(req, path, fields, false)
    }

    fn open_as(req: u8, path: &Path, fields: &dyn Fn(&mut wire::W), remember: bool) -> Result<(Session, Vec<u8>), Option<String>> {
        let fail = |path: &Path, stamp: u64, f: &Fail| if remember { failed(path, stamp, f) } else { quiet(f) };
        if !active() {
            return Err(None);
        }
        let stamp = if path.as_os_str().is_empty() { 0 } else { crate::engine::stamp(path) };
        if let Some(why) = crashed(path, stamp) {
            return Err(Some(why.to_string()));
        }
        let set = set(Kind::Media);
        for _ in 0..2 {
            let pdf = req == crate::dochost::SESSION_DOCUMENT && crate::format::of_path(path) == Format::Pdf;
            let Some(mut host) = checkout(set, if pdf { Pick::Pdf } else { Pick::Any }) else { return Err(None) };
            host.pdf |= pdf;
            let cancel = Cancel::new(&host.child).map(std::sync::Arc::new);
            let frame = request(req, cancel.as_ref().map_or(0, |c| c.remote), &|w| {
                w.path(path);
                fields(w);
            });
            if wire::write_frame(&mut host.stdin, &frame).is_err() {
                discard(set, host);
                continue;
            }
            let id = busy_start(&host.child);
            let answer = wire::read_frame(&mut host.stdout);
            let hung = busy_end(id);
            return match answer {
                Some(a) if a.first() == Some(&0) => Ok((Session { host: Some(host), cancel, path: path.to_path_buf(), stamp, remember }, a[1..].to_vec())),
                Some(_) => {
                    discard(set, host);
                    Err(Some(fail(path, stamp, &Fail::Crashed)))
                }
                None => {
                    discard(set, host);
                    Err(Some(fail(path, stamp, if hung { &Fail::Hung } else { &Fail::Crashed })))
                }
            };
        }
        Err(None)
    }

    /// One call: the answer after its tag, or why the session is over.
    pub(crate) fn call(&mut self, frame: &[u8]) -> Result<Vec<u8>, String> {
        let Some(host) = self.host.as_mut() else { return Err(CRASHED.into()) };
        if wire::write_frame(&mut host.stdin, frame).is_err() {
            return Err(self.die(Fail::Crashed));
        }
        let id = busy_start(&host.child);
        let answer = wire::read_frame(&mut host.stdout);
        let hung = busy_end(id);
        match answer {
            Some(a) if a.first() == Some(&0) => Ok(a[1..].to_vec()),
            Some(_) => Err(self.die(Fail::Crashed)),
            None => Err(self.die(if hung { Fail::Hung } else { Fail::Crashed })),
        }
    }

    fn die(&mut self, f: Fail) -> String {
        if let Some(h) = self.host.take() {
            discard(set(Kind::Media), h);
        }
        if self.remember { failed(&self.path, self.stamp, &f) } else { quiet(&f) }
    }

    /// The host's process (for its shared textures and sections).
    pub(crate) fn child(&self) -> Option<&Child> {
        self.host.as_ref().map(|h| &h.child)
    }

    /// Its interrupt event.
    pub(crate) fn cancel(&self) -> Option<std::sync::Arc<Cancel>> {
        self.cancel.clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(mut h) = self.host.take() {
            let set = set(Kind::Media);
            if wire::write_frame(&mut h.stdin, &[crate::mediahost::CLOSE]).is_ok() {
                checkin(set, h);
            } else {
                discard(set, h);
            }
        }
    }
}

/// A request: its kind, the cancel event's handle in the host (0: none), then `fields`.
fn request(kind: u8, cancel: u64, fields: &dyn Fn(&mut wire::W)) -> Vec<u8> {
    let mut w = wire::W::default();
    w.u8(kind);
    w.u64(cancel);
    fields(&mut w);
    w.0
}

/// Runs one job in a host of `kind`: `fields` writes the request's own fields, `progress` takes each progress frame
/// (false: ask the host to stop), `read` turns the answer (and the host's process, for its shared sections) into
/// the result.
fn run<T>(
    kind: Kind,
    req: u8,
    fields: &dyn Fn(&mut wire::W),
    progress: &mut dyn FnMut(&[u8]) -> bool,
    cancellable: bool,
    pick: Pick,
    read: impl FnOnce(&[u8], &Child) -> Option<T>,
) -> Result<T, Fail> {
    let set = set(kind);
    // A host found dead when written to (it went while idle) is replaced once; that's not this file's doing.
    for _ in 0..2 {
        let Some(mut host) = checkout(set, pick) else { return Err(Fail::NoHost) };
        host.pdf |= pick != Pick::Any;
        let cancel = if cancellable { Cancel::new(&host.child) } else { None };
        // Set while an extraction may go on. Its host would write on for as long as the pipe takes its progress
        // (hundreds of MB), so it waits for this after each frame.
        let go = if req == wire::ARC_EXTRACT { Cancel::new(&host.child) } else { None };
        if let Some(g) = &go {
            g.set();
        }
        let frame = request(req, cancel.as_ref().map_or(0, |c| c.remote), &|w| {
            fields(w);
            if req == wire::ARC_EXTRACT {
                w.u64(go.as_ref().map_or(0, |g| g.remote));
            }
        });
        if wire::write_frame(&mut host.stdin, &frame).is_err() {
            discard(set, host);
            continue;
        }
        let id = busy_start(&host.child);
        loop {
            let Some(answer) = wire::read_frame(&mut host.stdout) else {
                let hung = busy_end(id);
                discard(set, host);
                return Err(if hung { Fail::Hung } else { Fail::Crashed });
            };
            match answer.first() {
                Some(1) => {
                    busy_touch(id);
                    // (An empty one only says it's still going: `Beat`.)
                    if answer.len() > 1 {
                        // (It can take its time over it, as paused work does: the host, waiting to be read, isn't hung.)
                        busy_hold(id, true);
                        if let Some(g) = &go {
                            g.reset();
                        }
                        let go_on = progress(&answer[1..]);
                        busy_hold(id, false);
                        if let Some(c) = cancel.as_ref().filter(|_| !go_on) {
                            c.set();
                        }
                        if let Some(g) = &go {
                            g.set();
                        }
                    }
                }
                Some(0) => {
                    busy_end(id);
                    return match read(&answer[1..], &host.child) {
                        Some(t) => {
                            // Its pixels are copied out: the host lets their section go now, not at its next job.
                            if wire::write_frame(&mut host.stdin, &request(wire::RELEASE, 0, &|_| {})).is_ok() {
                                checkin(set, host);
                            } else {
                                discard(set, host);
                            }
                            Ok(t)
                        }
                        // Garbled: something's wrong with that host.
                        None => {
                            discard(set, host);
                            Err(Fail::Crashed)
                        }
                    };
                }
                _ => {
                    busy_end(id);
                    discard(set, host);
                    return Err(Fail::Crashed);
                }
            }
        }
    }
    Err(Fail::NoHost)
}

/// `run` for a job without progress.
fn ask<T>(kind: Kind, req: u8, fields: &dyn Fn(&mut wire::W), read: impl FnOnce(&[u8], &Child) -> Option<T>) -> Result<T, Fail> {
    run(kind, req, fields, &mut |_| true, false, Pick::Any, read)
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
    let fields = |w: &mut wire::W| {
        w.path(path);
        w.u32(box_w);
        w.u32(box_h);
        w.u8(still as u8);
        w.space(&out.space);
        w.u32(out.generation);
        w.u8(crate::theme::id() as u8);
    };
    let pick = if crate::format::of_path(path) == Format::Pdf { Pick::Pdf } else { Pick::Any };
    match run(Kind::Mta, wire::DECODE, &fields, &mut |_| true, false, pick, wire::read_decoded) {
        Ok(r) => Some(r),
        Err(Fail::NoHost) => None,
        Err(f) => Some(Err(failed(path, stamp, &f))),
    }
}

/// Whether a file Looker is about to open in its own process (a motion photo's video) reads in a host without
/// crashing it: a small still of it is decoded there first. True when hosts aren't in use.
pub fn vets(path: &Path) -> bool {
    if !active() {
        return true;
    }
    let stamp = crate::engine::stamp(path);
    let out = Output { space: Space::Srgb, generation: 0 };
    !matches!(decode(path, stamp, 64, 64, true, &out), Some(Err(e)) if e == CRASHED || e == HUNG_TEXT)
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
    let fields = |w: &mut wire::W| {
        w.path(&job.path);
        w.u32(job.size);
        w.u8(job.cloud as u8);
    };
    match ask(Kind::Sta, wire::THUMB, &fields, wire::read_thumb) {
        Ok(t) => Some(t),
        Err(Fail::NoHost) => None,
        Err(f) => {
            failed(&job.path, job.stamp, &f);
            Some(None)
        }
    }
}

/// Windows' icon (shell_icons.rs) fetched in the icon host: None when no host can be had, else the icon (None:
/// Windows has none, or its handler crashed).
pub fn icon(kind: &crate::shell_icons::Kind, px: u32) -> Option<Option<crate::shell_icons::Icon>> {
    if !active() {
        return None;
    }
    let fields = |w: &mut wire::W| {
        w.icon_kind(kind);
        w.u32(px);
    };
    match ask(Kind::Icons, wire::ICON, &fields, |b, _| wire::read_icon(b)) {
        Ok(i) => Some(i),
        Err(Fail::NoHost) => None,
        Err(_) => {
            crate::trace::mark(format!("decode host: icon crashed on {kind:?}"));
            Some(None)
        }
    }
}

/// An archive's listing (imaging/archive.rs `list`) read in a host; in Looker when no host can be had.
pub fn list_archive(path: &Path) -> Result<Listing, String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        match ask(Kind::Mta, wire::LIST, &|w| w.archive(path), |b, _| wire::read_list(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(f) => return Err(failed(path, stamp, &f)),
        }
    }
    crate::imaging::archive::list(path)
}

/// Whether `pw` is the archive's password (imaging/archive.rs `try_password`), tried in a host.
pub fn archive_try(path: &Path, pw: &str) -> Result<bool, String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        let fields = |w: &mut wire::W| {
            w.path(path);
            w.str(pw);
        };
        match ask(Kind::Mta, wire::ARC_TRY, &fields, |b, _| wire::read_added(b)) {
            Ok(r) => return r.map(|n| n > 0),
            Err(Fail::NoHost) => {}
            Err(f) => return Err(failed(path, stamp, &f)),
        }
    }
    crate::imaging::archive::try_password(path, pw)
}

/// Whether files can be added to the archive (imaging/archive.rs `can_add`), asked in a host.
pub fn archive_can_add(path: &Path) -> Result<(), String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        match ask(Kind::Mta, wire::ARC_CAN_ADD, &|w| w.path(path), |b, _| wire::read_unit(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(f) => return Err(failed(path, stamp, &f)),
        }
    }
    crate::imaging::archive::can_add(path)
}

/// Tells whether an entry is one of `chosen` (an entry's path, or a folder's with all inside): an extraction's pick.
pub fn picker(chosen: &[String]) -> impl Fn(&Entry) -> bool + '_ {
    let chosen: HashSet<&str> = chosen.iter().map(String::as_str).collect();
    // Its own path, then each folder it's in.
    move |e| std::iter::successors(Some(e.path.as_str()), |p| p.rsplit_once('/').map(|(up, _)| up)).any(|p| chosen.contains(p))
}

/// The archive's pictures among `want` (at most `max` bytes each), each decoded `size` across and handed to `got`
/// as it's read (false: stop). In a host; in Looker when none can be had.
pub fn archive_thumbs(path: &Path, want: &[String], max: i64, size: u32, got: &mut dyn FnMut(String, u32, u32, Vec<u8>) -> bool) {
    if active() {
        let stamp = crate::engine::stamp(path);
        if crashed(path, stamp).is_some() {
            return;
        }
        let fields = |w: &mut wire::W| {
            w.archive(path);
            w.i64(max);
            w.u32(size);
            w.strs(want);
        };
        let mut progress = |b: &[u8]| {
            let mut r = wire::R(b);
            match (r.str(), r.u32(), r.u32(), r.bytes()) {
                (Some(name), Some(w), Some(h), Some(px)) => got(name, w, h, px),
                _ => false,
            }
        };
        match run(Kind::Mta, wire::ARC_THUMBS, &fields, &mut progress, true, Pick::Any, |b, _| wire::read_unit(b)) {
            Ok(_) => return,
            Err(Fail::NoHost) => {}
            Err(f) => {
                failed(path, stamp, &f);
                return;
            }
        }
    }
    archive_thumbs_here(path, want, max, size, got);
}

/// `archive_thumbs`' work, wherever it runs.
fn archive_thumbs_here(path: &Path, want: &[String], max: i64, size: u32, got: &mut dyn FnMut(String, u32, u32, Vec<u8>) -> bool) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(f) = (unsafe { CoCreateInstance::<_, windows::Win32::Graphics::Imaging::IWICImagingFactory>(&windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }) else {
        return;
    };
    let want: HashSet<&str> = want.iter().map(String::as_str).collect();
    let _ = crate::imaging::archive::read_files(path, max, &|e| want.contains(e.path.as_str()), &mut |e, bytes| {
        match crate::imaging::wic::decode(&f, crate::imaging::wic::Source::Memory(&bytes), size, size) {
            Ok(d) => match d.frames.into_iter().next() {
                Some(fr) => got(e.path.clone(), d.width, d.height, fr.pixels),
                None => true,
            },
            Err(_) => true,
        }
    });
}

/// Extracts `pick` (None: everything) from the archive into `dest` (imaging/archive.rs `extract`), in a host;
/// `progress` hears the bytes written and each name, and stops it by returning false.
pub fn archive_extract(path: &Path, dest: &Path, strip: &str, pick: Option<&[String]>, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<Extracted, String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        let fields = |w: &mut wire::W| {
            w.archive(path);
            w.path(dest);
            w.str(strip);
            match pick {
                Some(p) => {
                    w.u8(1);
                    w.strs(p);
                }
                None => w.u8(0),
            }
        };
        let mut on = |b: &[u8]| {
            let mut r = wire::R(b);
            match (r.u64(), r.str()) {
                (Some(n), Some(name)) => progress(n, &name),
                _ => true,
            }
        };
        match run(Kind::Mta, wire::ARC_EXTRACT, &fields, &mut on, true, Pick::Any, |b, _| wire::read_extracted(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(f) => return Err(failed(path, stamp, &f)),
        }
    }
    let all = |_: &Entry| true;
    match pick {
        Some(p) => crate::imaging::archive::extract(path, dest, strip, &picker(p), progress),
        None => crate::imaging::archive::extract(path, dest, strip, &all, progress),
    }
}

/// Adds `files` to the archive in folder `dir` (imaging/archive.rs `add`), in a host; `progress` as for
/// `archive_extract`.
pub fn archive_add(path: &Path, files: &[PathBuf], dir: &str, pw: Option<&str>, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<usize, String> {
    if active() {
        let stamp = crate::engine::stamp(path);
        if let Some(why) = crashed(path, stamp) {
            return Err(why.to_string());
        }
        let fields = |w: &mut wire::W| {
            w.path(path);
            w.u32(files.len() as u32);
            for f in files {
                w.path(f);
            }
            w.str(dir);
            w.opt_str(&pw.map(str::to_string));
        };
        let mut on = |b: &[u8]| {
            let mut r = wire::R(b);
            match (r.u64(), r.str()) {
                (Some(n), Some(name)) => progress(n, &name),
                _ => true,
            }
        };
        match run(Kind::Mta, wire::ARC_ADD, &fields, &mut on, true, Pick::Any, |b, _| wire::read_added(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(f) => {
                // The half-written new one it left.
                let _ = std::fs::remove_file(crate::imaging::archive::unfinished(path));
                return Err(failed(path, stamp, &f));
            }
        }
    }
    crate::imaging::archive::add(path, files, dir, pw, progress)
}

/// The file's metadata (metadata.rs `read`), read in a host. A crash there leaves the file without it.
pub fn metadata(path: &Path) -> Option<Exif> {
    if active() {
        if meta_crashed(path) {
            return None;
        }
        match ask(Kind::Mta, wire::META, &|w| w.path(path), |b, _| wire::read_meta(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(_) => {
                meta_failed(path);
                return None;
            }
        }
    }
    crate::metadata::read(path)
}

/// A video's facts (imaging/video.rs `probe`), read in a host.
pub fn probe_video(path: &Path) -> Result<crate::imaging::video::Info, String> {
    if active() {
        if meta_crashed(path) {
            return Err(CRASHED.into());
        }
        match ask(Kind::Mta, wire::PROBE_VIDEO, &|w| w.path(path), |b, _| wire::read_pod_result(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(_) => {
                meta_failed(path);
                return Err(CRASHED.into());
            }
        }
    }
    crate::imaging::video::probe(path)
}

/// An audio file's facts and tags (imaging/audio.rs `probe`), read in a host.
pub fn probe_audio(path: &Path) -> Result<(crate::imaging::audio::Facts, crate::imaging::audio::Tags), String> {
    if active() {
        if meta_crashed(path) {
            return Err(CRASHED.into());
        }
        match ask(Kind::Mta, wire::PROBE_AUDIO, &|w| w.path(path), |b, _| wire::read_audio_probe(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(_) => {
                meta_failed(path);
                return Err(CRASHED.into());
            }
        }
    }
    crate::imaging::audio::probe(path)
}

/// A picture's size as WIC reads it (explorer.rs `dimensions`), in a host; `here` reads it in Looker when no host
/// can be had.
pub fn dims(path: &Path, here: impl FnOnce() -> Option<(u32, u32)>) -> Option<(u32, u32)> {
    if active() {
        if meta_crashed(path) {
            return None;
        }
        match ask(Kind::Mta, wire::DIMS, &|w| w.path(path), |b, _| wire::read_dims(b)) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(_) => {
                meta_failed(path);
                return None;
            }
        }
    }
    here()
}

/// An audio file's embedded cover decoded at most 1600 across (imaging/audio.rs `decode_cover`), in a host.
pub fn cover(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if active() {
        let fields = |w: &mut wire::W| {
            // (A request's path first: a cover has none.)
            w.path(Path::new(""));
            w.bytes(bytes);
        };
        match ask(Kind::Mta, wire::COVER, &fields, wire::read_cover) {
            Ok(r) => return r,
            Err(Fail::NoHost) => {}
            Err(_) => return Err(CRASHED.into()),
        }
    }
    cover_here(bytes)
}

fn cover_here(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let f: windows::Win32::Graphics::Imaging::IWICImagingFactory =
        unsafe { CoCreateInstance(&windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.message().to_string())?;
    let d = crate::imaging::audio::decode_cover(&f, bytes, 1600, 1600)?;
    let px = d.frames.into_iter().next().ok_or("no picture")?.pixels;
    Ok((d.width, d.height, px))
}

thread_local! {
    /// This thread is decoding the image on screen (`decode` with `urgent`): it gets the next free host first.
    static URGENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The calling thread's host jobs are for the image on screen from now on (or not): decode.rs, per job.
pub fn set_urgent(on: bool) {
    URGENT.with(|u| u.set(on));
}

/// Whether a PDF opened in a session now would have a host that has drawn one before.
pub(crate) fn pdf_session_free() -> bool {
    set(Kind::Media).hosts.lock().unwrap().idle.iter().any(|h| h.pdf)
}

/// A host that has just drawn a PDF is left for the PDF's next page this long, when another can be started (~4 ms) for a
/// job that needs no PDF: reading the file's details got there first, and page 2 waited for a new renderer.
const FOR_NEXT_PAGE: Duration = Duration::from_secs(2);

/// Which of the idle hosts (by whether each has drawn a PDF, the newest last) goes to a job. `keep`: not one that has
/// drawn a PDF, to a job that needs none.
fn choose(idle: &[bool], pick: Pick, keep: bool) -> Option<usize> {
    let wanted = idle.iter().rposition(|&pdf| pdf == (pick != Pick::Any));
    let only = pick == Pick::PdfNow || (pick == Pick::Any && keep);
    if only { wanted } else { wanted.or(idle.len().checked_sub(1)) }
}

fn checkout(set: &'static Set, pick: Pick) -> Option<Host> {
    let urgent = URGENT.with(|u| u.get());
    let mut h = set.hosts.lock().unwrap();
    loop {
        // While the image on screen waits for a host, preloads, metadata and thumbnails wait behind it.
        if !urgent && h.urgent_waiting > 0 {
            h = set.freed.wait(h).unwrap();
            continue;
        }
        let keep = h.alive < set.max && !OFF.load(Ordering::Relaxed) && h.idle.iter().any(|x| x.pdf && x.idle_since.elapsed() < FOR_NEXT_PAGE);
        while let Some(i) = choose(&h.idle.iter().map(|x| x.pdf).collect::<Vec<_>>(), pick, keep) {
            let mut host = h.idle.remove(i);
            if host.child.try_wait().is_ok_and(|s| s.is_none()) {
                return Some(host);
            }
            h.alive -= 1;
        }
        if OFF.load(Ordering::Relaxed) || pick == Pick::PdfNow {
            return None;
        }
        if h.alive < set.max {
            h.alive += 1;
            drop(h);
            let host = spawn(set.kind);
            if host.is_none() {
                let mut h = set.hosts.lock().unwrap();
                h.alive -= 1;
                set.freed.notify_all();
            }
            return host;
        }
        if set.kind == Kind::Media {
            return None;
        }
        if urgent {
            h.urgent_waiting += 1;
            h = set.freed.wait(h).unwrap();
            h.urgent_waiting -= 1;
            if h.urgent_waiting == 0 {
                set.freed.notify_all(); // the others may go again
            }
        } else {
            h = set.freed.wait(h).unwrap();
        }
    }
}

/// When Windows' icons last changed: an icon host from before that has the old ones.
static ICONS_CHANGED: Mutex<Option<Instant>> = Mutex::new(None);

fn outdated(kind: Kind, host: &Host) -> bool {
    kind == Kind::Icons && ICONS_CHANGED.lock().unwrap().is_some_and(|at| host.born <= at)
}

/// Icons may have changed: the next is fetched in a new host (Windows keeps those it has read, a folder's own for as long as
/// the process lives).
pub fn icons_changed() {
    *ICONS_CHANGED.lock().unwrap() = Some(Instant::now());
    let set = set(Kind::Icons);
    let old: Vec<Host> = std::mem::take(&mut set.hosts.lock().unwrap().idle);
    for h in old {
        discard(set, h);
    }
}

fn checkin(set: &Set, mut host: Host) {
    if outdated(set.kind, &host) {
        discard(set, host);
        return;
    }
    host.idle_since = Instant::now();
    set.hosts.lock().unwrap().idle.push(host);
    set.freed.notify_all();
}

fn discard(set: &Set, mut host: Host) {
    let _ = host.child.kill();
    let _ = host.child.wait();
    set.hosts.lock().unwrap().alive -= 1;
    set.freed.notify_all();
}

fn spawn(kind: Kind) -> Option<Host> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::var_os("LOOKER_DECODE_HOST_EXE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())?;
    let t = Instant::now();
    let apartment = if matches!(kind, Kind::Mta | Kind::Media) { "mta" } else { "sta" };
    let spawned = std::process::Command::new(exe)
        .arg("--decode-host")
        .arg(apartment)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
    let Ok(mut child) = spawned else {
        if SPAWN_FAILS.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
            crate::trace::mark("decode hosts don't start: running in Looker");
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
    crate::trace::mark(format!("decode host started ({apartment}) in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0));
    static WATCHDOG: std::sync::Once = std::sync::Once::new();
    WATCHDOG.call_once(|| {
        let _ = std::thread::Builder::new().name("decode-watchdog".into()).spawn(watchdog);
    });
    Some(Host { child, born: t, stdin, stdout, idle_since: Instant::now(), pdf: false })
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

/// Hosts working on a job: its ticket, the process, when it last said anything, and whether the watchdog killed it.
struct Busy {
    id: u64,
    process: isize,
    heard: Instant,
    /// Looker isn't reading from it just now: silence means nothing.
    held: bool,
    killed: bool,
}

static BUSY: Mutex<Vec<Busy>> = Mutex::new(Vec::new());

fn busy_start(child: &Child) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    BUSY.lock().unwrap().push(Busy { id, process: child.as_raw_handle() as isize, heard: Instant::now(), held: false, killed: false });
    id
}

/// It said something (a progress frame): the hang clock starts again.
fn busy_touch(id: u64) {
    if let Some(b) = BUSY.lock().unwrap().iter_mut().find(|b| b.id == id) {
        b.heard = Instant::now();
    }
}

/// Stops the hang clock, or starts it again.
fn busy_hold(id: u64, held: bool) {
    if let Some(b) = BUSY.lock().unwrap().iter_mut().find(|b| b.id == id) {
        b.held = held;
        b.heard = Instant::now();
    }
}

/// The job is over; whether the watchdog had killed its host.
fn busy_end(id: u64) -> bool {
    let mut busy = BUSY.lock().unwrap();
    let killed = busy.iter().find(|b| b.id == id).is_some_and(|b| b.killed);
    busy.retain(|b| b.id != id);
    killed
}

/// Kills a host that has said nothing for `HUNG` (its reader then sees the pipe end), and lets idle hosts go.
fn watchdog() {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        for b in BUSY.lock().unwrap().iter_mut().filter(|b| !b.killed && !b.held && b.heard.elapsed() > HUNG) {
            b.killed = true;
            unsafe {
                let _ = TerminateProcess(HANDLE(b.process as _), 1);
            }
        }
        for kind in [Kind::Mta, Kind::Sta, Kind::Icons, Kind::Media] {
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

thread_local! {
    /// The running job's cancel event (`Cancel`), 0 for none.
    static JOB_CANCEL: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// In a host: Looker asked the running job to stop.
fn cancelled() -> bool {
    let h = JOB_CANCEL.with(|c| c.get());
    h != 0 && unsafe { WaitForSingleObject(HANDLE(h as _), 0) } == WAIT_OBJECT_0
}

/// In a host: a progress frame for the running job.
fn send_progress(fields: impl FnOnce(&mut wire::W)) {
    let mut w = wire::W(vec![1]);
    fields(&mut w);
    let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
}

/// In a host, during an archive, workbook or 3D model job: an empty progress frame every few seconds for as long as the file is being read, so
/// the watchdog doesn't take a large archive for a hung one. libarchive says nothing while it reads past an entry, and a
/// solid 7z or a .tar.bz2 has to be unpacked to do it; one that's truly stuck reads nothing.
struct Beat {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Beat {
    /// `mesh`: a model's mesh is being read, with this cancel event (0: none). Looker is then told more often, by a frame
    /// with something in it, so that it can say the mesh isn't wanted any more: the parser hears of it from here.
    fn start(mesh: Option<u64>) -> Beat {
        let every = Duration::from_millis(if mesh.is_some() { 250 } else { 4000 });
        crate::model::STOP.store(false, Ordering::Relaxed);
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let read = || unsafe {
            let mut c = windows::Win32::System::Threading::IO_COUNTERS::default();
            let _ = windows::Win32::System::Threading::GetProcessIoCounters(GetCurrentProcess(), &mut c);
            // (A workbook and a model are read into memory first: they count as they go.)
            c.ReadTransferCount + crate::xlsx::PROGRESS.load(Ordering::Relaxed) + crate::model::PROGRESS.load(Ordering::Relaxed)
        };
        let thread = std::thread::Builder::new()
            .name("archive-beat".into())
            .spawn(move || {
                let mut last = read();
                while stopped.recv_timeout(every) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    let now = read();
                    if now != last {
                        last = now;
                        send_progress(|w| {
                            if mesh.is_some() {
                                w.u8(0);
                            }
                        });
                    }
                    if mesh.is_some_and(|h| h != 0 && unsafe { WaitForSingleObject(HANDLE(h as _), 0) } == WAIT_OBJECT_0) {
                        crate::model::STOP.store(true, Ordering::Relaxed);
                    }
                }
            })
            .ok();
        Beat { stop, thread }
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        crate::model::STOP.store(false, Ordering::Relaxed);
    }
}

/// `looker.exe --decode-host mta|sta`: runs jobs from stdin until Looker closes it.
pub fn host_main(sta: bool) {
    use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode};
    HOST.store(true, Ordering::Relaxed);
    crate::lockdown::lock();
    // (main's own mark stays here: Looker's trace has its own.)
    let _ = crate::trace::take();
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        let _ = CoInitializeEx(None, if sta { COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE } else { COINIT_MULTITHREADED });
    }
    let wic: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok() };
    let mut input = std::io::stdin().lock();
    // The last answer's shared section, open until Looker has taken it (it asks again only after).
    let mut shared: Option<HANDLE> = None;
    while let Some(frame) = wire::read_frame(&mut input) {
        if let Some(h) = shared.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        let mut r = wire::R(&frame);
        let (Some(kind), Some(cancel)) = (r.u8(), r.u64()) else { break };
        if kind == wire::RELEASE {
            continue; // (the section went above)
        }
        // Playback's sessions (mediahost.rs) and an open document's (dochost.rs) answer call by call until closed.
        if kind == crate::mediahost::SESSION_VIDEO || kind == crate::mediahost::SESSION_AUDIO || kind == crate::mediahost::SESSION_WARM || kind == crate::subshost::SESSION_SUBS || kind == crate::dochost::SESSION_DOCUMENT {
            if kind == crate::subshost::SESSION_SUBS {
                crate::subshost::serve(&mut r, &mut input, cancel);
            } else if kind == crate::dochost::SESSION_DOCUMENT {
                crate::dochost::serve(&mut r, &mut input);
            } else if kind == crate::mediahost::SESSION_VIDEO {
                crate::mediahost::serve_video(&mut r, &mut input, cancel);
            } else if kind == crate::mediahost::SESSION_AUDIO {
                crate::mediahost::serve_audio(&mut r, &mut input, cancel);
            } else {
                crate::mediahost::serve_warm(&mut r);
                // Looker closes it at once.
                let _ = wire::read_frame(&mut input);
            }
            if cancel != 0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(cancel as _));
                }
            }
            continue;
        }
        JOB_CANCEL.with(|c| c.set(cancel as isize));
        let mut w = wire::W(vec![0]);
        let beat = matches!(kind, wire::LIST | wire::ARC_TRY | wire::ARC_EXTRACT | wire::ARC_ADD | wire::ARC_THUMBS | wire::ARC_CAN_ADD | jobs::WORKBOOK | jobs::MESH).then(|| Beat::start((kind == jobs::MESH).then_some(cancel)));
        let ok = run_job(kind, &mut r, &mut w, wic.as_ref(), &mut shared);
        drop(beat); // (its last frame goes before the answer)
        if cancel != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(cancel as _));
            }
            JOB_CANCEL.with(|c| c.set(0));
        }
        if !ok {
            break;
        }
        if wire::write_frame(&mut std::io::stdout().lock(), &w.0).is_err() {
            break;
        }
    }
    std::process::exit(0);
}

/// In a host: the password of the archive being read, forgotten after.
struct Unlocked(PathBuf);

impl Unlocked {
    fn with(path: &Path, pw: Option<String>) -> Unlocked {
        crate::imaging::archive::remember(path, pw);
        Unlocked(path.to_path_buf())
    }
}

impl Drop for Unlocked {
    fn drop(&mut self) {
        crate::imaging::archive::remember(&self.0, None);
    }
}

/// One job in the host: reads its fields from `r`, writes its answer to `w`. False when the request is garbled.
fn run_job(kind: u8, r: &mut wire::R, w: &mut wire::W, wic: Option<&windows::Win32::Graphics::Imaging::IWICImagingFactory>, shared: &mut Option<HANDLE>) -> bool {
    let Some(path) = r.path() else { return false };
    if kind != wire::ICON && kind != wire::COVER {
        test_hooks(&path);
    }
    // A model's still or thumbnail takes as long as its mesh does to read. (Gone before the answer is written.)
    let _beat = (matches!(kind, wire::DECODE | wire::THUMB) && crate::format::of_path(&path) == Format::Model).then(|| Beat::start(None));
    // An archive's password, when it has one and it's known: for this job alone.
    let _locked = if matches!(kind, wire::LIST | wire::ARC_THUMBS | wire::ARC_EXTRACT) {
        let Some(pw) = r.opt_str() else { return false };
        Some(Unlocked::with(&path, pw))
    } else {
        None
    };
    match kind {
        wire::DECODE => {
            let (Some(bw), Some(bh), Some(still), Some(space), Some(generation), Some(theme)) = (r.u32(), r.u32(), r.u8(), r.space(), r.u32(), r.u8()) else { return false };
            let out = Output { space, generation };
            // (A model's still has the floor's lines, which are the theme's: white ones on a light page until the live view came.)
            crate::theme::set_thread(Some(crate::theme::ThemeId::from_u8(theme)));
            let result = match wic {
                Some(f) => crate::imaging::decode_for_screen(f, &path, bw, bh, still != 0, &out),
                None => Err("WIC is unavailable".into()),
            }
            .map(|mut d| {
                if d.histogram.is_none() && !matches!(d.colour, Colour::Linear { .. }) {
                    d.histogram = d.frames.first().map(|f| Box::new(crate::metadata::Histogram::of(&f.pixels)));
                }
                d
            });
            *shared = w.decoded(&result);
        }
        wire::THUMB => {
            let (Some(size), Some(cloud)) = (r.u32(), r.u8()) else { return false };
            let job = crate::thumbs::Job { path, stamp: 0, size, cloud: cloud != 0 };
            let t = crate::thumbs::load(wic, &job);
            *shared = w.thumb(&t);
        }
        wire::LIST => w.list(&crate::imaging::archive::list(&path)),
        wire::ARC_TRY => {
            let Some(pw) = r.str() else { return false };
            w.added(&crate::imaging::archive::try_password(&path, &pw).map(usize::from));
        }
        wire::ARC_CAN_ADD => w.unit(&crate::imaging::archive::can_add(&path)),
        wire::ARC_THUMBS => {
            let (Some(max), Some(size), Some(want)) = (r.i64(), r.u32(), r.strs()) else { return false };
            archive_thumbs_here(&path, &want, max, size, &mut |name, tw, th, px| {
                send_progress(|p| {
                    p.str(&name);
                    p.u32(tw);
                    p.u32(th);
                    p.bytes(&px);
                });
                !cancelled()
            });
            w.unit(&Ok(()));
        }
        wire::ARC_EXTRACT => {
            let (Some(dest), Some(strip), Some(some)) = (r.path(), r.str(), r.u8()) else { return false };
            let pick = if some != 0 {
                match r.strs() {
                    Some(p) => Some(p),
                    None => return false,
                }
            } else {
                None
            };
            let Some(go) = r.u64() else { return false };
            let mut progress = |n: u64, name: &str| {
                send_progress(|p| {
                    p.u64(n);
                    p.str(name);
                });
                if go != 0 {
                    unsafe { WaitForSingleObject(HANDLE(go as _), INFINITE) };
                }
                !cancelled()
            };
            let all = |_: &Entry| true;
            let res = match &pick {
                Some(p) => crate::imaging::archive::extract(&path, &dest, &strip, &picker(p), &mut progress),
                None => crate::imaging::archive::extract(&path, &dest, &strip, &all, &mut progress),
            };
            if go != 0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(go as _));
                }
            }
            w.extracted(&res);
        }
        wire::ARC_ADD => {
            let Some(n) = r.u32() else { return false };
            let mut files = Vec::new();
            for _ in 0..n {
                match r.path() {
                    Some(p) => files.push(p),
                    None => return false,
                }
            }
            let (Some(dir), Some(pw)) = (r.str(), r.opt_str()) else { return false };
            let res = crate::imaging::archive::add(&path, &files, &dir, pw.as_deref(), &mut |n, name| {
                send_progress(|p| {
                    p.u64(n);
                    p.str(name);
                });
                !cancelled()
            });
            w.added(&res);
        }
        wire::META => w.meta(&crate::metadata::read(&path)),
        wire::PROBE_VIDEO => w.pod_result(&crate::imaging::video::probe(&path)),
        wire::PROBE_AUDIO => w.audio_probe(&crate::imaging::audio::probe(&path)),
        wire::DIMS => w.dims(wic.and_then(|f| crate::explorer::dimensions(f, &path))),
        wire::ICON => {
            // The path field is unused (an icon's kind follows).
            let (Some(k), Some(px)) = (r.icon_kind(), r.u32()) else { return false };
            w.icon(&crate::shell_icons::fetch_here(&k, px));
        }
        jobs::FULL | jobs::FULL_OWN | jobs::MESH | jobs::PAGE_TEXT | jobs::PDF_PAGE | jobs::WORKBOOK => return jobs::serve(kind, &path, r, w, shared),
        wire::COVER => {
            let Some(bytes) = r.bytes() else { return false };
            let res = cover_here(&bytes);
            *shared = w.cover(&res);
        }
        _ => return false,
    }
    true
}

/// Test hooks, for checking the crash and hang paths headlessly: a file whose name contains
/// `LOOKER_TEST_CRASH`'s text crashes the host as a C decoder would (an access violation), `LOOKER_TEST_PANIC`'s
/// panics (an abort, as a Rust decoder's would), `LOOKER_TEST_HANG`'s never answers.
fn test_hooks(path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.is_empty() {
        return;
    }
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

/// `unshare`, for dochost.rs: one run of `len` bytes.
pub(crate) fn unshare_pub(child: &Child, handle: u64, len: usize) -> Option<Vec<u8>> {
    unshare(child, handle, &[len])?.pop()
}

/// `share`, for mediahost.rs and dochost.rs.
pub(crate) fn share_pub(chunks: &[&[u8]]) -> Option<HANDLE> {
    share(chunks)
}

/// Puts `chunks` one after another in a new shared section; its handle (None for nothing), left open for Looker to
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
const FORMATS: [Format; 36] = [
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
    Format::Docx,
    Format::Slides,
    Format::Sheet,
    Format::Mtl,
    Format::Text,
    Format::Vtf,
    Format::Model,
    Format::Video,
    Format::Audio,
    Format::Archive,
];

/// Labels of metadata rows come back as text; each distinct one is kept once (there are a few dozen).
fn intern(s: String) -> &'static str {
    static SEEN: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    let set = seen.get_or_insert_with(HashSet::new);
    if let Some(&k) = set.get(s.as_str()) {
        return k;
    }
    let k: &'static str = Box::leak(s.into_boxed_str());
    set.insert(k);
    k
}

/// The pipe's format: frames of a u32 length and that many bytes; fields little-endian, strings UTF-8 with a u32
/// count, paths UTF-16. Requests: kind, the cancel event's handle (or 0), the path, the kind's fields. Answers:
/// 0 (1 for a progress frame), the host's trace lines since the last, the result.
pub(crate) mod wire {
    use super::*;

    /// An answer's start: its tag (0) and the host's trace lines.
    pub fn answer() -> W {
        let mut w = W(vec![0]);
        w.trace();
        w
    }

    /// A plain C struct's bytes.
    pub fn pod_bytes<T>(v: &T) -> &[u8] {
        unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) }
    }

    pub const DECODE: u8 = 1;
    pub const THUMB: u8 = 2;
    pub const LIST: u8 = 3;
    pub const ARC_THUMBS: u8 = 4;
    pub const ARC_EXTRACT: u8 = 5;
    pub const ARC_ADD: u8 = 6;
    pub const ARC_CAN_ADD: u8 = 7;
    pub const META: u8 = 8;
    pub const PROBE_VIDEO: u8 = 9;
    pub const PROBE_AUDIO: u8 = 10;
    pub const DIMS: u8 = 11;
    pub const ICON: u8 = 12;
    pub const COVER: u8 = 13;
    pub const ARC_TRY: u8 = 27;
    /// No answer: Looker has copied the last answer's pixels, so the host closes their section now rather than at
    /// its next job (an idle host held its last decode, up to ~1 GB after a full-size one).
    pub const RELEASE: u8 = 22;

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
        pub fn u16(&mut self, v: u16) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn u32(&mut self, v: u32) {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        pub fn i32(&mut self, v: i32) {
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
        pub fn strs(&mut self, v: &[String]) {
            self.u32(v.len() as u32);
            for s in v {
                self.str(s);
            }
        }
        /// An archive's path, and its password when it's known.
        pub fn archive(&mut self, p: &Path) {
            self.path(p);
            self.opt_str(&crate::imaging::archive::password(p));
        }
        pub fn opt_str(&mut self, s: &Option<String>) {
            match s {
                Some(s) => {
                    self.u8(1);
                    self.str(s);
                }
                None => self.u8(0),
            }
        }
        fn opt_f64(&mut self, v: Option<f64>) {
            match v {
                Some(v) => {
                    self.u8(1);
                    self.f64(v);
                }
                None => self.u8(0),
            }
        }
        fn opt_time(&mut self, t: &Option<ExifTime>) {
            match t {
                Some(t) => {
                    self.u8(1);
                    for v in [t.year, t.month, t.day, t.hour, t.minute, t.second] {
                        self.u16(v);
                    }
                }
                None => self.u8(0),
            }
        }
        fn rows(&mut self, rows: &[(&'static str, String)]) {
            self.u32(rows.len() as u32);
            for (k, v) in rows {
                self.str(k);
                self.str(v);
            }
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
        pub fn icon_kind(&mut self, k: &crate::shell_icons::Kind) {
            use crate::shell_icons::Kind as K;
            // A request's path comes first (empty: an icon has none of its own there).
            self.path(Path::new(""));
            match k {
                K::Folder => self.u8(0),
                K::Path(p) => {
                    self.u8(1);
                    self.path(p);
                }
                K::Computer => self.u8(2),
                K::Shell(s) => {
                    self.u8(3);
                    self.str(s);
                }
                K::Extension(e) => {
                    self.u8(4);
                    self.str(e);
                }
                K::Location(f, i) => {
                    self.u8(5);
                    self.str(f);
                    self.i32(*i);
                }
                K::Picture(p) => {
                    self.u8(6);
                    self.path(p);
                }
                // Never asked of the host.
                K::Given(_) | K::LookerType(_) | K::AppType(_) => self.u8(7),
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
        fn err(&mut self, e: &str) {
            self.u8(1);
            self.str(e);
        }
        /// `trace` and `err` for the jobs in jobs.rs.
        pub(in crate::decodehost) fn trace_pub(&mut self) {
            self.trace();
        }
        pub(in crate::decodehost) fn err_pub(&mut self, e: &str) {
            self.err(e);
        }

        /// A decode's answer; the shared section its pixels are in.
        pub fn decoded(&mut self, r: &Result<Decoded, String>) -> Option<HANDLE> {
            self.trace();
            let d = match r {
                Ok(d) => d,
                Err(e) => {
                    self.err(e);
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

        pub fn cover(&mut self, r: &Result<(u32, u32, Vec<u8>), String>) -> Option<HANDLE> {
            self.trace();
            match r {
                Ok((w, h, px)) => {
                    self.u8(0);
                    self.u32(*w);
                    self.u32(*h);
                    self.u64(px.len() as u64);
                    let s = share(&[px]);
                    self.u64(s.map_or(0, |h| h.0 as u64));
                    s
                }
                Err(e) => {
                    self.err(e);
                    None
                }
            }
        }

        pub fn list(&mut self, r: &Result<Listing, String>) {
            self.trace();
            match r {
                Ok(list) => {
                    self.u8(0);
                    self.u32(list.entries.len() as u32);
                    for e in &list.entries {
                        self.str(&e.path);
                        self.i64(e.size);
                        self.i64(e.mtime);
                        self.u8(e.dir as u8 | (e.encrypted as u8) << 1);
                    }
                    self.opt_str(&list.damaged);
                }
                Err(e) => self.err(e),
            }
        }

        pub fn unit(&mut self, r: &Result<(), String>) {
            self.trace();
            match r {
                Ok(()) => self.u8(0),
                Err(e) => self.err(e),
            }
        }

        pub fn extracted(&mut self, r: &Result<Extracted, String>) {
            self.trace();
            match r {
                Ok(x) => {
                    self.u8(0);
                    self.u64(x.files as u64);
                    self.u64(x.skipped_encrypted as u64);
                    self.u64(x.failed as u64);
                    self.opt_str(&x.why);
                    self.opt_str(&x.ended);
                    self.u8(x.full as u8);
                }
                Err(e) => self.err(e),
            }
        }

        pub fn added(&mut self, r: &Result<usize, String>) {
            self.trace();
            match r {
                Ok(n) => {
                    self.u8(0);
                    self.u64(*n as u64);
                }
                Err(e) => self.err(e),
            }
        }

        pub fn meta(&mut self, m: &Option<Exif>) {
            self.trace();
            let Some(e) = m else {
                self.u8(1);
                return;
            };
            self.u8(0);
            for s in [&e.make, &e.model, &e.lens, &e.exposure, &e.aperture, &e.iso, &e.focal, &e.bias, &e.metering, &e.flash, &e.white_balance] {
                self.opt_str(s);
            }
            self.opt_time(&e.taken);
            self.opt_time(&e.digitized);
            self.opt_f64(e.latitude);
            self.opt_f64(e.longitude);
            self.opt_str(&e.altitude);
            for rows in [&e.video, &e.audio, &e.tags, &e.image, &e.words, &e.place] {
                self.rows(rows);
            }
            match e.dims {
                Some((w, h)) => {
                    self.u8(1);
                    self.u32(w);
                    self.u32(h);
                }
                None => self.u8(0),
            }
        }

        /// A plain C struct (a probe's facts) as its bytes.
        pub fn pod_result<T>(&mut self, r: &Result<T, String>) {
            self.trace();
            match r {
                Ok(v) => {
                    self.u8(0);
                    let b = unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) };
                    self.bytes(b);
                }
                Err(e) => self.err(e),
            }
        }

        pub fn audio_probe(&mut self, r: &Result<(crate::imaging::audio::Facts, crate::imaging::audio::Tags), String>) {
            self.trace();
            match r {
                Ok((f, t)) => {
                    self.u8(0);
                    let b = unsafe { std::slice::from_raw_parts(f as *const _ as *const u8, size_of::<crate::imaging::audio::Facts>()) };
                    self.bytes(b);
                    for s in [&t.title, &t.artist, &t.album, &t.album_artist, &t.date, &t.genre, &t.track, &t.disc, &t.composer, &t.comment, &t.bpm, &t.key] {
                        self.str(s);
                    }
                }
                Err(e) => self.err(e),
            }
        }

        pub fn dims(&mut self, d: Option<(u32, u32)>) {
            self.trace();
            match d {
                Some((w, h)) => {
                    self.u8(0);
                    self.u32(w);
                    self.u32(h);
                }
                None => self.u8(1),
            }
        }

        pub fn icon(&mut self, i: &Option<crate::shell_icons::Icon>) {
            self.trace();
            match i {
                Some(i) => {
                    self.u8(0);
                    self.u32(i.w);
                    self.u32(i.h);
                    self.bytes(&i.bgra);
                }
                None => self.u8(1),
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
        pub fn u16(&mut self) -> Option<u16> {
            self.take(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn u32(&mut self) -> Option<u32> {
            self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        }
        pub fn i32(&mut self) -> Option<i32> {
            self.take(4).map(|b| i32::from_le_bytes(b.try_into().unwrap()))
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
        pub fn strs(&mut self) -> Option<Vec<String>> {
            let n = self.u32()? as usize;
            let mut v = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                v.push(self.str()?);
            }
            Some(v)
        }
        pub fn opt_str(&mut self) -> Option<Option<String>> {
            Some(match self.u8()? {
                0 => None,
                _ => Some(self.str()?),
            })
        }
        fn opt_f64(&mut self) -> Option<Option<f64>> {
            Some(match self.u8()? {
                0 => None,
                _ => Some(self.f64()?),
            })
        }
        fn opt_time(&mut self) -> Option<Option<ExifTime>> {
            Some(match self.u8()? {
                0 => None,
                _ => Some(ExifTime { year: self.u16()?, month: self.u16()?, day: self.u16()?, hour: self.u16()?, minute: self.u16()?, second: self.u16()? }),
            })
        }
        fn rows(&mut self) -> Option<Vec<(&'static str, String)>> {
            let n = self.u32()? as usize;
            let mut v = Vec::with_capacity(n.min(1 << 12));
            for _ in 0..n {
                v.push((intern(self.str()?), self.str()?));
            }
            Some(v)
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
        pub fn icon_kind(&mut self) -> Option<crate::shell_icons::Kind> {
            use crate::shell_icons::Kind as K;
            Some(match self.u8()? {
                0 => K::Folder,
                1 => K::Path(self.path()?),
                2 => K::Computer,
                3 => K::Shell(self.str()?),
                4 => K::Extension(self.str()?),
                5 => K::Location(self.str()?, self.i32()?),
                6 => K::Picture(self.path()?),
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
            let mut lines = Vec::with_capacity(n.min(4096) as usize);
            for _ in 0..n {
                lines.push(self.str()?);
            }
            crate::trace::adopt("host", lines);
            Some(())
        }
        /// After the trace: Ok(()) for a result, Err(its message) for a failure.
        pub fn status(&mut self) -> Option<Result<(), String>> {
            self.trace()?;
            Some(match self.u8()? {
                0 => Ok(()),
                _ => Err(self.str()?),
            })
        }
    }

    pub fn read_decoded(b: &[u8], child: &Child) -> Option<Result<Decoded, String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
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

    pub fn read_cover(b: &[u8], child: &Child) -> Option<Result<(u32, u32, Vec<u8>), String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        let (w, h, len, handle) = (r.u32()?, r.u32()?, r.u64()? as usize, r.u64()?);
        let px = unshare(child, handle, &[len])?.pop()?;
        Some(Ok((w, h, px)))
    }

    pub fn read_list(b: &[u8]) -> Option<Result<Listing, String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        let n = r.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            let (path, size, mtime, flags) = (r.str()?, r.i64()?, r.i64()?, r.u8()?);
            out.push(Entry { path, size, mtime, dir: flags & 1 != 0, encrypted: flags & 2 != 0 });
        }
        Some(Ok(Listing { entries: out, damaged: r.opt_str()? }))
    }

    pub fn read_unit(b: &[u8]) -> Option<Result<(), String>> {
        R(b).status()
    }

    pub fn read_extracted(b: &[u8]) -> Option<Result<Extracted, String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        Some(Ok(Extracted {
            files: r.u64()? as usize,
            skipped_encrypted: r.u64()? as usize,
            failed: r.u64()? as usize,
            why: r.opt_str()?,
            ended: r.opt_str()?,
            full: r.u8()? != 0,
        }))
    }

    pub fn read_added(b: &[u8]) -> Option<Result<usize, String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        Some(Ok(r.u64()? as usize))
    }

    pub fn read_meta(b: &[u8]) -> Option<Option<Exif>> {
        let mut r = R(b);
        r.trace()?;
        if r.u8()? != 0 {
            return Some(None);
        }
        let mut s = Vec::with_capacity(11);
        for _ in 0..11 {
            s.push(r.opt_str()?);
        }
        let mut s = s.into_iter();
        let mut e = Exif {
            make: s.next()?,
            model: s.next()?,
            lens: s.next()?,
            exposure: s.next()?,
            aperture: s.next()?,
            iso: s.next()?,
            focal: s.next()?,
            bias: s.next()?,
            metering: s.next()?,
            flash: s.next()?,
            white_balance: s.next()?,
            ..Default::default()
        };
        e.taken = r.opt_time()?;
        e.digitized = r.opt_time()?;
        e.latitude = r.opt_f64()?;
        e.longitude = r.opt_f64()?;
        e.altitude = r.opt_str()?;
        e.video = r.rows()?;
        e.audio = r.rows()?;
        e.tags = r.rows()?;
        e.image = r.rows()?;
        e.words = r.rows()?;
        e.place = r.rows()?;
        e.dims = match r.u8()? {
            0 => None,
            _ => Some((r.u32()?, r.u32()?)),
        };
        Some(Some(e))
    }

    /// A plain C struct back from its bytes (`W::pod_result`).
    pub fn read_pod_result<T>(b: &[u8]) -> Option<Result<T, String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        Some(Ok(pod(&r.bytes()?)?))
    }

    pub fn pod<T>(bytes: &[u8]) -> Option<T> {
        if bytes.len() != size_of::<T>() {
            return None;
        }
        let mut v = std::mem::MaybeUninit::<T>::uninit();
        // SAFETY: T is a plain C struct (ints and char arrays) the same build wrote; any bytes are a valid value.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), v.as_mut_ptr() as *mut u8, bytes.len());
            Some(v.assume_init())
        }
    }

    pub fn read_audio_probe(b: &[u8]) -> Option<Result<(crate::imaging::audio::Facts, crate::imaging::audio::Tags), String>> {
        let mut r = R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        let facts = pod(&r.bytes()?)?;
        let t = crate::imaging::audio::Tags {
            title: r.str()?,
            artist: r.str()?,
            album: r.str()?,
            album_artist: r.str()?,
            date: r.str()?,
            genre: r.str()?,
            track: r.str()?,
            disc: r.str()?,
            composer: r.str()?,
            comment: r.str()?,
            bpm: r.str()?,
            key: r.str()?,
        };
        Some(Ok((facts, t)))
    }

    pub fn read_dims(b: &[u8]) -> Option<Option<(u32, u32)>> {
        let mut r = R(b);
        r.trace()?;
        Some(match r.u8()? {
            0 => Some((r.u32()?, r.u32()?)),
            _ => None,
        })
    }

    pub fn read_icon(b: &[u8]) -> Option<Option<crate::shell_icons::Icon>> {
        let mut r = R(b);
        r.trace()?;
        Some(match r.u8()? {
            0 => Some(crate::shell_icons::Icon { w: r.u32()?, h: r.u32()?, bgra: r.bytes()? }),
            _ => None,
        })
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
        assert_eq!(Format::Archive as usize, 35);
    }

    /// PDFs go to a host that has drawn one, and everything else leaves it free for them.
    #[test]
    fn pdfs_go_where_the_renderer_is_running() {
        assert_eq!(choose(&[true, false, true, false], Pick::Pdf, false), Some(2));
        assert_eq!(choose(&[true, false, true, false], Pick::Any, false), Some(3));
        assert_eq!(choose(&[false, true], Pick::Any, false), Some(0));
        assert_eq!(choose(&[true], Pick::Any, false), Some(0));
        assert_eq!(choose(&[false, false], Pick::Pdf, false), Some(1));
        assert_eq!(choose(&[false, false], Pick::PdfNow, false), None);
        assert_eq!(choose(&[], Pick::Pdf, false), None);
        // Just drawn: another is started instead, though not for a PDF.
        assert_eq!(choose(&[true], Pick::Any, true), None);
        assert_eq!(choose(&[true, false], Pick::Any, true), Some(1));
        assert_eq!(choose(&[true], Pick::PdfNow, true), Some(0));
        assert_eq!(choose(&[false], Pick::Pdf, true), Some(0));
    }

    #[test]
    fn spaces_round_trip() {
        for s in [Space::Srgb, Space::Icc(std::sync::Arc::new(vec![1, 2, 3])), Space::Scrgb { white_nits: 180.0, hdr: true }] {
            let mut w = wire::W::default();
            w.space(&s);
            assert!(wire::R(&w.0).space() == Some(s));
        }
    }

    #[test]
    fn metadata_round_trips() {
        let e = Exif {
            make: Some("Canon".into()),
            lens: Some("RF 24-70".into()),
            taken: Some(ExifTime { year: 2026, month: 11, day: 17, hour: 9, minute: 30, second: 5 }),
            latitude: Some(-34.9),
            image: vec![("Pixel format", "8-bit RGB".into())],
            words: vec![("Title", "Beach".into()), ("Rating", "4".into())],
            dims: Some((6000, 4000)),
            ..Default::default()
        };
        let mut w = wire::W::default();
        w.meta(&Some(e));
        let back = wire::read_meta(&w.0).unwrap().unwrap();
        assert_eq!(back.make.as_deref(), Some("Canon"));
        assert_eq!(back.lens.as_deref(), Some("RF 24-70"));
        assert_eq!(back.taken.map(|t| (t.year, t.second)), Some((2026, 5)));
        assert_eq!(back.latitude, Some(-34.9));
        assert_eq!(back.words, vec![("Title", "Beach".to_string()), ("Rating", "4".to_string())]);
        assert_eq!(back.dims, Some((6000, 4000)));
    }

    #[test]
    fn icon_kinds_round_trip() {
        use crate::shell_icons::Kind as K;
        for k in [K::Folder, K::Path("C:\\x".into()), K::Computer, K::Shell("::{1}".into()), K::Extension("jpg".into()), K::Location("a.exe".into(), -3), K::Picture("p.png".into())] {
            let mut w = wire::W::default();
            w.icon_kind(&k);
            let mut r = wire::R(&w.0);
            assert!(r.path().is_some());
            assert_eq!(r.icon_kind(), Some(k));
        }
    }
}
