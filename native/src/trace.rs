//! Startup timeline: milliseconds since process creation for each phase, buffered in memory and
//! appended to `%TEMP%\looker-native-startup.log` in one write (the native twin of `Helpers/StartupTrace.cs`).

use std::io::Write;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

static START: OnceLock<u64> = OnceLock::new();
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn ticks(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// Milliseconds since the OS created this process (includes loader time before `main`).
pub fn now_ms() -> f64 {
    let start = *START.get_or_init(|| unsafe {
        let (mut c, mut e, mut k, mut u) = Default::default();
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        ticks(c)
    });
    let now = unsafe { ticks(GetSystemTimePreciseAsFileTime()) };
    now.saturating_sub(start) as f64 / 10_000.0
}

pub fn mark(what: impl AsRef<str>) {
    let t = now_ms();
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    if let Ok(mut lines) = LINES.lock() {
        lines.push(format!("{t:8.1} ms  [{name}] {}", what.as_ref()));
    }
}

/// A mark made only in the process's first 3 s: what a launch goes through frame by frame (activation, the backdrop,
/// swap chains, each frame's state), so a flicker as Looker opens can be read from a real launch's log (2026-11-21).
pub fn early(what: impl FnOnce() -> String) {
    if now_ms() < 3000.0 {
        mark(what());
    }
}

/// Everything marked so far, taken out of the buffer (a decode host sends its lines to Looker: decodehost.rs).
pub fn take() -> Vec<String> {
    LINES.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
}

/// Lines another process marked (`take`), into this one's buffer under `from`.
pub fn adopt(from: &str, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    if let Ok(mut l) = LINES.lock() {
        l.extend(lines.into_iter().map(|line| format!("{line}  ({from})")));
    }
}

/// Appends everything marked so far to the log file and clears the buffer.
pub fn flush(reason: &str) {
    let lines = match LINES.lock() {
        Ok(mut l) => std::mem::take(&mut *l),
        Err(_) => return,
    };
    if lines.is_empty() {
        return;
    }
    let path = std::env::temp_dir().join("looker-native-startup.log");
    // Past 4 MB it starts again, the old one kept beside it (it grew past 15 MB, appended every launch).
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 4 << 20) {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    static HEADER: std::sync::Once = std::sync::Once::new();
    let mut out = String::new();
    HEADER.call_once(|| {
        // (`args` panics on a name that isn't valid Unicode.)
        let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
        out.push_str(&format!("\n=== pid {}  args {:?} ===\n", std::process::id(), args));
    });
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    out.push_str(&format!("-- flushed: {reason}\n"));
    let _ = f.write_all(out.as_bytes());
}

/// Performance log for checking the explorer and friends against big or slow folders: with
/// `LOOKER_PERF_LOG=<file>` set, `perf` lines go straight to that file (ms since process start, the thread, what),
/// and the window procedure logs every message that kept the UI thread longer than 30 ms. Off otherwise.
static PERF: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();

fn perf_file() -> Option<&'static Mutex<std::fs::File>> {
    PERF.get_or_init(|| {
        let path = std::env::var_os("LOOKER_PERF_LOG")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new)
    })
    .as_ref()
}

pub fn perf_on() -> bool {
    perf_file().is_some() || watching()
}

pub fn perf(what: impl AsRef<str>) {
    let watched = watching();
    let file = perf_file();
    if file.is_none() && !watched {
        return;
    }
    let t = now_ms();
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?").to_string();
    let line = format!("{t:9.1}  [{name}] {}", what.as_ref());
    if let Some(Ok(mut f)) = file.map(|f| f.lock()) {
        let _ = writeln!(f, "{line}");
    }
    if watched {
        if let Ok(mut w) = WATCH.lock() {
            if let Some((_, lines)) = w.as_mut() {
                lines.push(line);
            }
        }
    }
}

/// A row's burst watched (it stood still on one PC as its Looker View window opened, never in
/// a test): for `WATCH_SECS` after a burst starts every `perf` line is kept, plus every frame and every message over
/// a few ms, then written over `%TEMP%\looker-burst.log` (the last burst's). Nothing is kept otherwise.
static WATCH: Mutex<Option<(std::time::Instant, Vec<String>)>> = Mutex::new(None);
const WATCH_SECS: f32 = 1.5;

/// A burst starts: watched from now (a watch still open is written first).
pub fn watch_burst() {
    flush_watch(true);
    if let Ok(mut w) = WATCH.lock() {
        *w = Some((std::time::Instant::now(), vec![format!("{:9.1}  burst starts", now_ms())]));
    }
}

/// Being watched (and, past its time, written out now).
pub fn watching() -> bool {
    let over = WATCH.lock().ok().and_then(|w| w.as_ref().map(|(at, _)| at.elapsed().as_secs_f32() >= WATCH_SECS));
    match over {
        Some(true) => {
            flush_watch(true);
            false
        }
        Some(false) => true,
        None => false,
    }
}

fn flush_watch(force: bool) {
    let taken = WATCH.lock().ok().and_then(|mut w| if force { w.take() } else { None });
    let Some((_, lines)) = taken else { return };
    let path = std::env::temp_dir().join("looker-burst.log");
    let _ = std::fs::write(path, lines.join("\n") + "\n");
}
