//! Extracting archives from the explorer (its row menu), without opening them: "Extract to “photos”" unpacks
//! each archive picked into a new folder beside it named after it (one click), "Extract to…" into a folder picked
//! (several archives: each into its own folder there). It runs on a file-op thread while a window of its own
//! (app/jobwindow.rs) shows how far, with Cancel. An archive holding just one folder of its
//! own name is unpacked without it, so "photos.zip" doesn't become "photos\photos".
//!
//! Compress to ▸ ZIP file / 7z file (3.1.14.0) is the other way: the rows picked into a new archive
//! beside them (one item: named after it; several: after their folder), written on a file-op thread in Looker
//! itself (it only reads the user's own files, nothing to parse: no decode host) in the same window, then picked
//! with its name ready to type, as Explorer's "Compress to" does.
//!
//! Convert to shares the state here, but shows a pill at the window's bottom left (rip.rs's, stacked above a rip's).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::fileops::{self, Done};
use crate::imaging::archive as arc;
use crate::ui::{Entry, MenuItem};
use super::menus::Action;

pub(super) const TIMER_EXTRACT: usize = 15;

#[derive(Clone)]
pub(super) struct Extracting {
    /// "Extracting", "Compressing" or "Converting".
    pub(super) verb: &'static str,
    /// The archive being read ("photos.zip", "photos.zip (2 of 3)"), or written.
    label: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    /// It has a window of its own (app/jobwindow.rs): no pill in this one.
    pub(super) windowed: bool,
}

impl Extracting {
    fn new(verb: &'static str, label: String, total: u64) -> Extracting {
        Extracting {
            verb,
            label: Arc::new(Mutex::new(label)),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(total)),
            windowed: false,
        }
    }

    /// How far it is, 0 to 1.
    pub(super) fn frac(&self) -> f64 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 { 0.0 } else { (self.done.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) }
    }

    pub(super) fn percent(&self) -> u32 {
        (self.frac() * 100.0).floor() as u32
    }

    pub(super) fn label(&self) -> String {
        self.label.lock().map(|l| l.clone()).unwrap_or_default()
    }

    pub(super) fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(super) fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(super) fn paused(&self) -> bool {
        self.pause.load(Ordering::Relaxed)
    }

    pub(super) fn set_paused(&self, on: bool) {
        self.pause.store(on, Ordering::Relaxed);
    }

    /// The bytes done, and in all (0 until that's known).
    pub(super) fn bytes(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// Holds the work's thread while it's paused; whether to go on after (false: stopped).
fn go_on(cancel: &AtomicBool, pause: &AtomicBool) -> bool {
    while pause.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    !cancel.load(Ordering::Relaxed)
}

/// What a finished extraction did: the folders written into, files, encrypted left out, failed; or why not.
pub struct ExtractResult {
    pub dests: Vec<PathBuf>,
    pub result: Result<(usize, usize, usize), String>,
}

impl ExtractResult {
    /// What was extracted, and where to: "Extracted 3 files to “photos”, 1 couldn't be written".
    fn says(&self, files: usize, enc: usize, failed: usize) -> String {
        let to = match self.dests.as_slice() {
            [one] => format!("\u{201c}{}\u{201d}", file_name(one)),
            more => format!("{} folders", more.len()),
        };
        let mut msg = format!("Extracted {files} file{} to {to}", if files == 1 { "" } else { "s" });
        if enc > 0 {
            msg.push_str(&format!(", {enc} encrypted left out"));
        }
        if failed > 0 {
            msg.push_str(&format!(", {failed} couldn't be written"));
        }
        msg
    }
}

/// What the work's own window stays open to say: a title and the details, when it failed or left files out.
pub(super) fn problem(done: &Done) -> Option<(&'static str, String)> {
    match done {
        Done::Extracted(r) => match &r.result {
            Ok((files, enc, failed)) if enc + failed > 0 => Some(("Some files weren't extracted", format!("{}.", r.says(*files, *enc, *failed)))),
            Ok(_) => None,
            Err(e) if e == "cancelled" => None,
            Err(e) => Some(("Couldn't extract", e.clone())),
        },
        Done::Compressed { dest, result: Err(e) } if e != "cancelled" => Some(("Couldn't compress", format!("{}: {e}", file_name(dest)))),
        _ => None,
    }
}

/// Whether every path is an archive (the row menu's Extract items).
pub(super) fn all_archives(paths: &[PathBuf]) -> bool {
    !paths.is_empty() && paths.iter().all(|p| p.is_file() && format::of_path(p) == format::Format::Archive)
}

/// The prefix to take off an archive's paths when all of it is in one folder named `name` (the folder it's
/// unpacked into already has that name), else "".
fn own_folder(list: &[arc::Entry], name: &str) -> String {
    let top = |p: &str| p.trim_start_matches('/').split('/').next().unwrap_or("").to_string();
    let Some(first) = list.first().map(|e| top(&e.path)) else { return String::new() };
    let one = list.iter().all(|e| top(&e.path) == first) && list.iter().any(|e| e.path.trim_start_matches('/').contains('/'));
    if one && first.eq_ignore_ascii_case(name) { first } else { String::new() }
}

/// "name.zip" in `dir`, or "name (2).zip", "name (3).zip"... when it's taken.
fn compress_target(dir: &Path, base: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{base}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{base} ({n}).{ext}"))).find(|p| !p.exists()).unwrap()
}

impl App {
    /// The row menu's Extract: beside each archive into a folder named after it, or (`pick`) into a folder picked.
    pub(super) fn extract_archives(&mut self, archives: Vec<PathBuf>, pick: bool) {
        if self.extracting.is_some() || archives.is_empty() {
            return;
        }
        let jobs: Vec<(PathBuf, PathBuf)> = if pick {
            let Some(start) = archives[0].parent().map(Path::to_path_buf) else { return };
            let Some(dest) = (unsafe { self.pick_folder(&start) }) else { return };
            if archives.len() == 1 {
                vec![(archives[0].clone(), dest)]
            } else {
                // Each its own folder there; names taken by an earlier one of these count as taken.
                let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
                for a in archives {
                    let name = archive::base_name(&a);
                    let mut d = archive::unique_folder(&dest, &name);
                    let mut n = 2;
                    while out.iter().any(|(_, o)| o == &d) {
                        d = dest.join(format!("{name} ({n})"));
                        n += 1;
                    }
                    out.push((a, d));
                }
                out
            }
        } else {
            let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
            for a in archives {
                let Some(parent) = a.parent() else { continue };
                let name = archive::base_name(&a);
                let mut d = archive::unique_folder(parent, &name);
                let mut n = 2;
                while out.iter().any(|(_, o)| o == &d) {
                    d = parent.join(format!("{name} ({n})"));
                    n += 1;
                }
                out.push((a, d));
            }
            out
        };
        let ex = Extracting::new("Extracting", jobs.first().map(|(a, _)| file_name(a)).unwrap_or_default(), 0);
        let (label, cancel, pause, done, total) = (ex.label.clone(), ex.cancel.clone(), ex.pause.clone(), ex.done.clone(), ex.total.clone());
        let run = move || {
            let n = jobs.len();
            let dests: Vec<PathBuf> = jobs.iter().map(|(_, d)| d.clone()).collect();
            // Listed first: the total for the bar, and whether each is all in one folder of its own name.
            let mut lists = Vec::new();
            for (a, _) in &jobs {
                if let Ok(mut l) = label.lock() {
                    *l = file_name(a);
                }
                match crate::decodehost::list_archive(a) {
                    Ok(list) => {
                        total.fetch_add(list.iter().filter(|e| !e.dir).map(|e| e.size.max(0) as u64).sum(), Ordering::Relaxed);
                        lists.push(list);
                    }
                    Err(e) => return Done::Extracted(ExtractResult { dests, result: Err(format!("{}: {e}", file_name(a))) }),
                }
            }
            let (mut files, mut enc, mut failed) = (0, 0, 0);
            let mut base = 0u64;
            for (i, ((a, d), list)) in jobs.iter().zip(&lists).enumerate() {
                if let Ok(mut l) = label.lock() {
                    *l = if n > 1 { format!("{} ({} of {n})", file_name(a), i + 1) } else { file_name(a) };
                }
                let strip = own_folder(list, &archive::base_name(a));
                let r = crate::decodehost::archive_extract(a, d, &strip, None, &mut |written, _| {
                    done.store(base + written, Ordering::Relaxed);
                    go_on(&cancel, &pause)
                });
                base += list.iter().filter(|e| !e.dir).map(|e| e.size.max(0) as u64).sum::<u64>();
                match r {
                    Ok(x) => {
                        files += x.files;
                        enc += x.skipped_encrypted;
                        failed += x.failed;
                    }
                    Err(e) => return Done::Extracted(ExtractResult { dests, result: Err(format!("{}: {e}", file_name(a))) }),
                }
                if cancel.load(Ordering::Relaxed) {
                    return Done::Extracted(ExtractResult { dests, result: Err("cancelled".into()) });
                }
            }
            Done::Extracted(ExtractResult { dests, result: Ok((files, enc, failed)) })
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_extracted(&mut self, r: ExtractResult) {
        let own_window = self.extract_over();
        match &r.result {
            Ok((_, enc, failed)) if own_window && enc + failed > 0 => {}
            Ok((files, enc, failed)) => self.show_tab_toast(r.says(*files, *enc, *failed), false),
            Err(e) if e == "cancelled" => self.show_tab_toast("Extraction cancelled", false),
            Err(_) if own_window => {}
            Err(e) => self.show_tab_toast(format!("Couldn't extract: {e}"), false),
        }
        self.invalidate();
    }

    /// The row menu's Compress to: `paths` into a new archive of `kind` in their folder.
    pub(super) fn compress(&mut self, paths: Vec<PathBuf>, kind: arc::NewKind) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !fileops::is_shell_name(p)).collect();
        if self.extracting.is_some() || paths.is_empty() {
            return;
        }
        let Some(dir) = paths[0].parent().map(Path::to_path_buf) else { return };
        let base = match paths.as_slice() {
            [one] if one.is_dir() => file_name(one),
            [one] => one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| file_name(one)),
            _ => crate::explorer::folder_name(&dir),
        };
        let base = if base.trim().is_empty() { "Archive".to_string() } else { base };
        let dest = compress_target(&dir, &base, kind.ext());
        let ex = Extracting::new("Compressing", file_name(&dest), 0);
        let (cancel, pause, done, total) = (ex.cancel.clone(), ex.pause.clone(), ex.done.clone(), ex.total.clone());
        let run = move || {
            let r = arc::create(&dest, &paths, kind, &mut |t| total.store(t, Ordering::Relaxed), &mut |n, _| {
                done.store(n, Ordering::Relaxed);
                go_on(&cancel, &pause)
            });
            Done::Compressed { dest, result: r }
        };
        self.start_in_window(ex, Box::new(run));
    }

    /// The work is over: whether its own window says what went wrong (else a toast here does).
    fn extract_over(&mut self) -> bool {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_EXTRACT);
        }
        self.extracting.take().is_some_and(|x| x.windowed)
    }

    pub(super) fn on_compressed(&mut self, dest: PathBuf, result: Result<usize, String>) {
        let own_window = self.extract_over();
        match result {
            Ok(n) => {
                self.show_tab_toast(format!("Compressed {n} file{} into \u{201c}{}\u{201d}", if n == 1 { "" } else { "s" }, file_name(&dest)), false);
                // Picked with its name ready to type once it's listed, as a new folder is.
                if self.explorer.folder().is_some_and(|f| dest.parent().is_some_and(|p| crate::explorer::same_path(p, &f))) {
                    self.explorer.pending_rename = Some(dest);
                }
                self.explorer_refresh();
            }
            Err(e) if e == "cancelled" => self.show_tab_toast("Compressing cancelled", false),
            Err(_) if own_window => {}
            Err(e) => self.show_tab_toast(format!("Couldn't compress: {e}"), false),
        }
        self.invalidate();
    }

    /// The row and viewer menus' Convert to ▸ for `paths`: None unless every one is a still picture on a disk.
    /// A format every one of them already is isn't offered.
    pub(super) fn convert_entry(&self, paths: &[PathBuf]) -> Option<Entry<Action>> {
        use crate::convert::Target;
        if paths.is_empty() || !paths.iter().all(|p| !fileops::is_shell_name(p) && p.is_file() && super::edit::editable_format(p)) {
            return None;
        }
        let free = self.extracting.is_none();
        let row = |t: Target| {
            Entry::Item(MenuItem {
                icon: None,
                tint: None,
                action: Action::Convert(t),
                glyph: None,
                label: t.label().into(),
                accel: None,
                check: None,
                enabled: free,
                current: false,
            })
        };
        let offered = |t: &Target| !paths.iter().all(|p| Target::of_path(p) == Some(*t));
        let mut rows: Vec<Entry<Action>> = Target::MAIN.iter().filter(|t| offered(t)).map(|&t| row(t)).collect();
        rows.push(Entry::Separator);
        rows.extend(Target::MORE.iter().filter(|t| offered(t)).map(|&t| row(t)));
        Some(Entry::Sub(Some(0xEE71), "Convert to".into(), rows))
    }

    /// Convert to: each picture written again as `t` beside itself, on a file-op thread under the pill.
    pub(super) fn convert_files(&mut self, paths: Vec<PathBuf>, t: crate::convert::Target) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| crate::convert::Target::of_path(p) != Some(t)).collect();
        if self.extracting.is_some() || paths.is_empty() {
            return;
        }
        let ex = Extracting::new("Converting", format!("to {}", t.label()), paths.len() as u64);
        let (cancel, done) = (ex.cancel.clone(), ex.done.clone());
        fileops::spawn(self.hwnd, false, move || {
            let mut written = Vec::new();
            let mut failed = Vec::new();
            let mut cancelled = false;
            for (i, p) in paths.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                match crate::convert::convert(p, t) {
                    Ok(out) => written.push(out),
                    Err(e) => {
                        crate::trace::mark(format!("convert {}: {e}", p.display()));
                        failed.push((p.clone(), e));
                    }
                }
                done.store(i as u64 + 1, Ordering::Relaxed);
            }
            Done::Converted { target: t, written, failed, cancelled }
        });
        self.extracting = Some(ex);
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_EXTRACT, 250, None);
        }
        self.invalidate();
    }

    pub(super) fn on_converted(&mut self, target: crate::convert::Target, written: Vec<PathBuf>, failed: Vec<(PathBuf, String)>, cancelled: bool) {
        self.extract_over();
        let n = written.len();
        let msg = match (n, failed.len()) {
            (1, 0) => format!("Saved \u{201c}{}\u{201d}", file_name(&written[0])),
            (n, 0) => format!("Converted {n} pictures to {}", target.label()),
            (0, 1) => format!("Couldn't convert \u{201c}{}\u{201d}: {}", file_name(&failed[0].0), failed[0].1),
            (0, f) => format!("Couldn't convert {f} pictures"),
            (n, f) => format!("Converted {n} pictures to {}, {f} couldn't be read", target.label()),
        };
        let msg = if cancelled { format!("Converting stopped. {msg}") } else { msg };
        self.show_tab_toast(msg, false);
        // One picture written into the folder showing: picked once it's listed.
        if let [one] = written.as_slice() {
            if self.explorer.folder().is_some_and(|f| one.parent().is_some_and(|p| crate::explorer::same_path(p, &f))) {
                self.explorer.reveal_next = Some(one.clone());
            }
        }
        if n > 0 {
            self.explorer_refresh();
        }
        self.invalidate();
    }

    pub(super) fn cancel_extract(&mut self) {
        if let Some(x) = &self.extracting {
            x.stop();
            self.invalidate();
        }
    }

    /// The window is closing: stop (what's half written stays, as a cancel leaves it). Work with a window of its own
    /// goes on.
    pub(super) fn stop_extract_for_close(&mut self) {
        if let Some(x) = self.extracting.as_ref().filter(|x| !x.windowed) {
            x.stop();
        }
    }

    pub(super) fn draw_extract(&mut self, g: &Gfx) {
        let Some(x) = self.extracting.as_ref().filter(|x| !x.windowed) else { return };
        let (frac, stopping) = (x.frac(), x.stopping());
        let text = if stopping { "Stopping\u{2026}".to_string() } else { format!("{} {} \u{00B7} {}%", x.verb, x.label(), x.percent()) };
        let bottom = self.pill_stack_bottom();
        self.draw_progress_pill(g, bottom, &text, frac, Hit::ExtractPill, Hit::ExtractCancel, stopping);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extracted(result: Result<(usize, usize, usize), String>) -> Done {
        Done::Extracted(ExtractResult { dests: vec![PathBuf::from("C:\\a\\photos")], result })
    }

    /// Paused work waits, and a cancel ends the wait.
    #[test]
    fn pause_waits() {
        let ex = Extracting::new("Compressing", "a.zip".into(), 0);
        assert!(go_on(&ex.cancel, &ex.pause));
        for stop in [false, true] {
            ex.set_paused(true);
            let (cancel, pause) = (ex.cancel.clone(), ex.pause.clone());
            let t = std::thread::spawn(move || go_on(&cancel, &pause));
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(!t.is_finished());
            if stop { ex.stop() } else { ex.set_paused(false) }
            assert_eq!(t.join().unwrap(), !stop);
        }
    }

    /// The work's window stays open for what failed or was left out, and closes for the rest.
    #[test]
    fn stays_for_problems_only() {
        assert_eq!(problem(&extracted(Ok((3, 0, 0)))), None);
        assert_eq!(problem(&extracted(Err("cancelled".into()))), None);
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Err("cancelled".into()) }), None);
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Ok(2) }), None);
        let (title, says) = problem(&extracted(Ok((1, 2, 1)))).unwrap();
        assert_eq!((title, says.as_str()), ("Some files weren't extracted", "Extracted 1 file to \u{201c}photos\u{201d}, 2 encrypted left out, 1 couldn't be written."));
        assert_eq!(problem(&extracted(Err("a.zip: damaged".into()))), Some(("Couldn't extract", "a.zip: damaged".into())));
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Err("disk full".into()) }), Some(("Couldn't compress", "b.zip: disk full".into())));
    }
}
