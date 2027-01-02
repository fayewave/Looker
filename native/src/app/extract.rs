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
//! Convert to, DVD rips (rip.rs) and Paste edits (batchedit.rs) share the state here (`Extracting`) and the window. A
//! pill at the explorer window's bottom left stands in for a window that couldn't be made (`draw_job_pills`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::fileops::{self, Done};
use crate::imaging::archive as arc;
use crate::ui::{Entry, MenuItem};
use super::menus::Action;
use super::unlock::{Locked, Then};

/// Draws the pills' progress.
pub(super) const TIMER_JOB_PILLS: usize = 15;

/// Which of an explorer window's jobs it is: one of each at a time.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Slot {
    Rip,
    /// Zipping, unzipping and Convert to.
    Files,
    Paste,
}

/// A job under way, shared by its thread and the windows: how far it is, Pause and Cancel.
#[derive(Clone)]
pub(super) struct Extracting {
    pub(super) slot: Slot,
    /// "Extracting", "Compressing", "Converting to AVIF"...
    pub(super) verb: String,
    /// What's counted, when it isn't bytes: "pictures".
    pub(super) items: Option<&'static str>,
    /// The file being read ("photos.zip", "photos.zip (2 of 3)"), or written.
    label: Arc<Mutex<String>>,
    /// Not 0: stop. (The rip's C code reads it as an int.)
    cancel: Arc<AtomicI32>,
    pause: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    /// It has a window of its own (app/jobwindow.rs): no pill in this one.
    pub(super) windowed: bool,
}

impl Extracting {
    /// `total` in bytes, or in `items`; 0 until it's known.
    pub(super) fn new(slot: Slot, verb: impl Into<String>, label: String, total: u64, items: Option<&'static str>) -> Extracting {
        Extracting {
            slot,
            verb: verb.into(),
            items,
            label: Arc::new(Mutex::new(label)),
            cancel: Arc::new(AtomicI32::new(0)),
            pause: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(total)),
            windowed: false,
        }
    }

    /// How far it is, 0 to 1.
    pub(super) fn frac(&self) -> f64 {
        let (done, total) = self.amounts();
        if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 1.0) }
    }

    pub(super) fn percent(&self) -> u32 {
        (self.frac() * 100.0).floor() as u32
    }

    /// One picture: nothing to say about how far it is, or to pause.
    pub(super) fn single(&self) -> bool {
        self.items.is_some() && self.amounts().1 == 1
    }

    pub(super) fn label(&self) -> String {
        self.label.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// The file it's at now.
    pub(super) fn set_label(&self, name: String) {
        if let Ok(mut l) = self.label.lock() {
            *l = name;
        }
    }

    pub(super) fn stop(&self) {
        self.cancel.store(1, Ordering::Relaxed);
    }

    pub(super) fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) != 0
    }

    pub(super) fn paused(&self) -> bool {
        self.pause.load(Ordering::Relaxed)
    }

    pub(super) fn set_paused(&self, on: bool) {
        self.pause.store(on, Ordering::Relaxed);
    }

    /// What's done, and in all (0 until that's known): bytes, or `items`.
    pub(super) fn amounts(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    pub(super) fn set_total(&self, n: u64) {
        self.total.store(n, Ordering::Relaxed);
    }

    pub(super) fn set_done(&self, n: u64) {
        self.done.store(n, Ordering::Relaxed);
    }

    /// The atomics the rip's reader and C code use themselves: Cancel, and the bytes done.
    pub(super) fn raw(&self) -> (&AtomicI32, &AtomicU64) {
        (&self.cancel, &self.done)
    }

    /// Holds the work's thread while it's paused; whether to go on after (false: stopped).
    pub(super) fn go_on(&self) -> bool {
        while self.paused() && !self.stopping() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        !self.stopping()
    }
}

/// The files that failed and why, a line each, for the work's window.
fn failures(failed: &[(PathBuf, String)]) -> String {
    first_few(&failed.iter().map(|(p, e)| format!("{}: {e}", file_name(p))).collect::<Vec<_>>())
}

/// What an extraction did, over all its archives.
#[derive(Default)]
pub struct Extraction {
    pub files: usize,
    pub encrypted: usize,
    /// Archives left alone, as all in them is locked (only when `skip`).
    pub shut: usize,
    /// "Skip locked files" was picked: leaving them out is no problem.
    pub skip: bool,
    pub failed: usize,
    /// What went wrong and with which archive, a line each: "photos.zip: the disk is full".
    pub notes: Vec<String>,
}

impl Extraction {
    /// One archive's: its counts, and what it says went wrong.
    pub(super) fn add(&mut self, archive: &Path, x: &arc::Extracted) {
        self.files += x.files;
        self.encrypted += x.skipped_encrypted;
        self.failed += x.failed;
        for why in x.why.iter().chain(&x.ended) {
            let rest = if x.full && x.ended.as_ref() == Some(why) { ", so the other files weren't extracted" } else { "" };
            self.notes.push(format!("{}: {why}{rest}", file_name(archive)));
        }
    }

    /// Archives left alone because the disk was full already. (One that can't be read has its line.)
    fn not_reached<'a>(&mut self, archives: impl Iterator<Item = &'a Path>) {
        self.notes.extend(archives.map(|a| format!("{}: not extracted", file_name(a))));
    }

    fn whole(&self) -> bool {
        (self.skip || self.encrypted == 0) && self.failed == 0 && self.notes.is_empty()
    }
}

/// A finished extraction: the folders written into, and what it did; or why not.
pub struct ExtractResult {
    pub dests: Vec<PathBuf>,
    pub result: Result<Extraction, String>,
}

impl ExtractResult {
    /// What was extracted, and where to: "Extracted 3 files to “photos”, 1 couldn't be extracted".
    fn says(&self, x: &Extraction) -> String {
        if x.skip && self.dests.is_empty() && x.shut > 0 && x.notes.is_empty() {
            return "Nothing was extracted, because all the files are locked".into();
        }
        let to = match self.dests.as_slice() {
            [one] => format!("\u{201c}{}\u{201d}", file_name(one)),
            more => format!("{} folders", more.len()),
        };
        let mut msg = format!("Extracted {} file{} to {to}", x.files, if x.files == 1 { "" } else { "s" });
        if x.encrypted > 0 {
            msg.push_str(&format!(", {} locked file{} left out", x.encrypted, if x.encrypted == 1 { "" } else { "s" }));
        }
        if x.shut > 0 {
            msg.push_str(&format!(", {} locked archive{} left out", x.shut, if x.shut == 1 { "" } else { "s" }));
        }
        if x.failed > 0 {
            msg.push_str(&format!(", {} couldn't be extracted", x.failed));
        }
        msg
    }
}

/// A list of what went wrong, cut to what a window or a message has room for.
fn first_few(lines: &[String]) -> String {
    const MOST: usize = 5;
    let mut out: Vec<String> = lines.iter().take(MOST).cloned().collect();
    if lines.len() > MOST {
        out.push(format!("and {} more", lines.len() - MOST));
    }
    out.join("\n")
}

/// What the work's own window stays open to say: a title and the details, when it failed or left files out.
pub(super) fn problem(done: &Done) -> Option<(&'static str, String)> {
    match done {
        Done::Extracted(r) => match &r.result {
            Ok(x) if x.whole() => None,
            Ok(x) if x.files + x.encrypted == 0 && !x.notes.is_empty() => Some(("Couldn't extract", first_few(&x.notes))),
            Ok(x) => Some(("Some files weren't extracted", format!("{}.\n{}", r.says(x), first_few(&x.notes)).trim_end().to_string())),
            Err(e) if e == "cancelled" => None,
            Err(e) => Some(("Couldn't extract", e.clone())),
        },
        Done::Compressed { result: Ok((_, left)), .. } if !left.is_empty() => Some(("Some files weren't compressed", failures(left))),
        Done::Compressed { dest, result: Err(e) } if e != "cancelled" => Some(("Couldn't compress", format!("{}: {e}", file_name(dest)))),
        Done::ArchiveAdded { archive, result: Err(e), .. } if e != "cancelled" => Some(("Couldn't add the files", format!("{}: {e}", file_name(archive)))),
        Done::ArchiveOpened { entry, result: Err(e), .. } if e != "cancelled" => Some(("Couldn't open the file", format!("{}: {e}", entry.rsplit('/').next().unwrap_or(entry)))),
        Done::ArchiveCopied { result: Err(e) } if e != "cancelled" => Some(("Couldn't copy from the archive", e.clone())),
        Done::Converted { written, failed, cancelled: false, .. } if !failed.is_empty() => {
            Some((if written.is_empty() { "Couldn't convert" } else { "Some pictures weren't converted" }, failures(failed)))
        }
        Done::EditsPasted(r) if !r.cancelled && !r.failed.is_empty() => {
            Some((if r.written.is_empty() { "Couldn't paste the edits" } else { "Some photos weren't edited" }, failures(&r.failed)))
        }
        Done::Ripped { out, result: Ok(n) } if *n > 0 => Some(("The DVD has damaged spots", super::rip::damaged(out, *n))),
        Done::Ripped { result: Err(e), .. } if e != "Cancelled" => Some(("Couldn't rip the DVD", e.clone())),
        _ => None,
    }
}

/// Whether every path is an archive (the row menu's Extract items).
pub(super) fn all_archives(paths: &[PathBuf]) -> bool {
    !paths.is_empty() && paths.iter().all(|p| p.is_file() && format::of_path(p) == format::Format::Archive)
}

/// Whether the archive has files that need a password Looker hasn't got.
fn locked(list: &Result<arc::Listing, String>) -> bool {
    match list {
        Ok(l) => l.entries.iter().any(|e| e.encrypted),
        Err(e) => e == arc::LOCKED,
    }
}

/// Whether every file in the archive is locked, so nothing can come out of it.
fn shut(list: &Result<arc::Listing, String>) -> bool {
    locked(list) && list.as_ref().map_or(true, |l| l.entries.iter().all(|e| e.dir || e.encrypted))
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
        self.extract_jobs(jobs, false);
    }

    /// Each archive into its folder. One that's locked is asked about first (`skip`: what's locked is left out instead).
    pub(super) fn extract_jobs(&mut self, jobs: Vec<(PathBuf, PathBuf)>, skip: bool) {
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        let ex = Extracting::new(Slot::Files, "Extracting", jobs.first().map(|(a, _)| file_name(a)).unwrap_or_default(), 0, None);
        let w = ex.clone();
        let run = move || {
            let n = jobs.len();
            let mut dests: Vec<PathBuf> = Vec::new();
            let mut all = Extraction { skip, ..Default::default() };
            let unpacked = |l: &arc::Listing| l.entries.iter().filter(|e| !e.dir).map(|e| e.size.max(0) as u64).sum::<u64>();
            // Listed first: the total for the bar, and whether each is all in one folder of its own name. (One that can't
            // be read doesn't keep the others from being extracted.)
            let mut lists = Vec::new();
            for (a, _) in &jobs {
                w.set_label(file_name(a));
                let mut list = crate::decodehost::list_archive(a);
                if !skip && locked(&list) {
                    // (Archives extracted together often have the same password.)
                    let same = arc::last_password().filter(|_| arc::password(a).is_none()).filter(|pw| crate::decodehost::archive_try(a, pw) == Ok(true));
                    if same.is_none() {
                        let partly = n > 1 || list.as_ref().is_ok_and(|l| l.entries.iter().any(|e| !e.dir && !e.encrypted));
                        let archive = a.clone();
                        return Done::ArchiveLocked(Box::new(Locked { archive, then: Then::Rows(jobs), wrong: false, partly }));
                    }
                    arc::remember(a, same);
                    list = crate::decodehost::list_archive(a);
                }
                if skip && shut(&list) {
                    all.shut += 1;
                    lists.push(None);
                    continue;
                }
                match &list {
                    Ok(l) => w.total.fetch_add(unpacked(l), Ordering::Relaxed),
                    Err(e) => {
                        all.notes.push(format!("{}: {e}", file_name(a)));
                        0
                    }
                };
                lists.push(list.ok());
                if w.stopping() {
                    return Done::Extracted(ExtractResult { dests, result: Err("cancelled".into()) });
                }
            }
            let mut base = 0u64;
            for (i, ((a, d), list)) in jobs.iter().zip(&lists).enumerate() {
                let Some(list) = list else { continue };
                w.set_label(if n > 1 { format!("{} ({} of {n})", file_name(a), i + 1) } else { file_name(a) });
                let strip = own_folder(&list.entries, &archive::base_name(a));
                let r = crate::decodehost::archive_extract(a, d, &strip, None, &mut |written, _| {
                    w.set_done(base + written);
                    w.go_on()
                });
                base += unpacked(list);
                let mut full = false;
                match r {
                    Ok(x) => {
                        all.add(a, &x);
                        full = x.full;
                        dests.push(d.clone());
                    }
                    Err(e) => all.notes.push(format!("{}: {e}", file_name(a))),
                }
                if w.stopping() {
                    return Done::Extracted(ExtractResult { dests, result: Err("cancelled".into()) });
                }
                if full {
                    all.not_reached(jobs[i + 1..].iter().zip(&lists[i + 1..]).filter(|(_, l)| l.is_some()).map(|((a, _), _)| a.as_path()));
                    break;
                }
            }
            Done::Extracted(ExtractResult { dests, result: Ok(all) })
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_extracted(&mut self, r: ExtractResult) {
        let own_window = self.job_over(Slot::Files);
        match &r.result {
            Ok(x) if own_window && !x.whole() => {}
            Ok(x) if x.files == 0 && !x.notes.is_empty() => self.show_tab_toast(format!("Couldn't extract: {}", x.notes[0]), false),
            Ok(x) => {
                let why = x.notes.first().map_or(String::new(), |n| format!(". {n}"));
                self.show_tab_toast(format!("{}{why}", r.says(x)), false);
            }
            Err(e) if e == "cancelled" => self.show_tab_toast("Extraction cancelled", false),
            Err(_) if own_window => {}
            Err(e) => self.show_tab_toast(format!("Couldn't extract: {e}"), false),
        }
        self.invalidate();
    }

    /// The row menu's Compress to: `paths` into a new archive of `kind` in their folder, locked with `pw` if there's one.
    pub(super) fn compress(&mut self, paths: Vec<PathBuf>, kind: arc::NewKind, pw: Option<String>) {
        // (A file in a folder that's picked too goes in with the folder.)
        let paths = crate::explorer::outermost(paths.into_iter().filter(|p| !fileops::is_shell_name(p)).collect());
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
        let ex = Extracting::new(Slot::Files, "Compressing", file_name(&dest), 0, None);
        let w = ex.clone();
        let run = move || {
            let r = arc::create(&dest, &paths, kind, pw.as_deref(), &mut |t| w.total.store(t, Ordering::Relaxed), &mut |n, _| {
                w.set_done(n);
                w.go_on()
            });
            if r.is_ok() && pw.is_some() {
                arc::remember(&dest, pw);
            }
            Done::Compressed { dest, result: r }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn job_slot(&mut self, slot: Slot) -> &mut Option<Extracting> {
        match slot {
            Slot::Rip => &mut self.ripping,
            Slot::Files => &mut self.extracting,
            Slot::Paste => &mut self.pasting,
        }
    }

    /// The work is over: whether its own window says what went wrong (else a toast or a message here does).
    pub(super) fn job_over(&mut self, slot: Slot) -> bool {
        let windowed = self.job_slot(slot).take().is_some_and(|x| x.windowed);
        if [&self.ripping, &self.extracting, &self.pasting].into_iter().flatten().all(|x| x.windowed) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_JOB_PILLS);
            }
        }
        windowed
    }

    pub(super) fn on_compressed(&mut self, dest: PathBuf, result: Result<(usize, Vec<(PathBuf, String)>), String>) {
        let own_window = self.job_over(Slot::Files);
        match result {
            Ok((n, left)) => {
                let out = if left.is_empty() { String::new() } else { format!(", {} left out", left.len()) };
                self.show_tab_toast(format!("Compressed {n} file{} into \u{201c}{}\u{201d}{out}", if n == 1 { "" } else { "s" }, file_name(&dest)), false);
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

    /// Convert to: each picture written again as `t` beside itself, on a file-op thread.
    pub(super) fn convert_files(&mut self, paths: Vec<PathBuf>, t: crate::convert::Target) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| crate::convert::Target::of_path(p) != Some(t)).collect();
        if self.extracting.is_some() || paths.is_empty() {
            return;
        }
        let ex = Extracting::new(Slot::Files, format!("Converting to {}", t.label()), file_name(&paths[0]), paths.len() as u64, Some("pictures"));
        let w = ex.clone();
        let run = move || {
            let mut written = Vec::new();
            let mut failed = Vec::new();
            let mut cancelled = false;
            for (i, p) in paths.iter().enumerate() {
                if !w.go_on() {
                    cancelled = true;
                    break;
                }
                w.set_label(file_name(p));
                match crate::convert::convert(p, t) {
                    Ok(out) => written.push(out),
                    Err(e) => {
                        crate::trace::mark(format!("convert {}: {e}", p.display()));
                        failed.push((p.clone(), e));
                    }
                }
                w.set_done(i as u64 + 1);
            }
            Done::Converted { target: t, written, failed, cancelled }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_converted(&mut self, target: crate::convert::Target, written: Vec<PathBuf>, failed: Vec<(PathBuf, String)>, cancelled: bool) {
        let said = self.job_over(Slot::Files) && !failed.is_empty() && !cancelled;
        let n = written.len();
        let msg = match (n, failed.len()) {
            (1, 0) => format!("Saved \u{201c}{}\u{201d}", file_name(&written[0])),
            (n, 0) => format!("Converted {n} pictures to {}", target.label()),
            (0, 1) => format!("Couldn't convert \u{201c}{}\u{201d}: {}", file_name(&failed[0].0), failed[0].1),
            (0, f) => format!("Couldn't convert {f} pictures"),
            (n, f) => format!("Converted {n} pictures to {}, {f} couldn't be read", target.label()),
        };
        let msg = if cancelled { format!("Converting stopped. {msg}") } else { msg };
        if !said {
            self.show_tab_toast(msg, false);
        }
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

    /// A pill's Cancel.
    pub(super) fn cancel_job(&mut self, slot: Slot) {
        if let Some(x) = self.job_slot(slot) {
            x.stop();
        }
        self.invalidate();
    }

    /// The window is closing: work under a pill stops (what's half written stays, as a cancel leaves it). Work with a
    /// window of its own goes on.
    pub(super) fn stop_jobs_for_close(&mut self) {
        for x in [&self.ripping, &self.extracting, &self.pasting].into_iter().flatten().filter(|x| !x.windowed) {
            x.stop();
        }
    }

    /// The pills of work whose window couldn't be made, one above the other.
    pub(super) fn draw_job_pills(&mut self, g: &Gfx) {
        let mut bottom = self.size_dip().1 - status_h() - 12.0;
        for (slot, pill, cancel) in [(Slot::Rip, Hit::RipPill, Hit::RipCancel), (Slot::Files, Hit::ExtractPill, Hit::ExtractCancel), (Slot::Paste, Hit::PastePill, Hit::PasteCancel)] {
            let Some(x) = self.job_slot(slot).as_ref().filter(|x| !x.windowed) else { continue };
            let (frac, stopping) = (x.frac(), x.stopping());
            let text = if stopping { "Stopping\u{2026}".to_string() } else { format!("{} \u{00B7} {} \u{00B7} {}%", x.verb, x.label(), x.percent()) };
            self.draw_progress_pill(g, bottom, &text, frac, pill, cancel, stopping);
            bottom -= super::rip::PILL_H + 8.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extracted(result: Result<(usize, usize, usize), String>, notes: &[&str]) -> Done {
        let result = result.map(|(files, encrypted, failed)| Extraction { files, encrypted, failed, shut: 0, skip: false, notes: notes.iter().map(|n| n.to_string()).collect() });
        Done::Extracted(ExtractResult { dests: vec![PathBuf::from("C:\\a\\photos")], result })
    }

    /// Paused work waits, and a cancel ends the wait.
    #[test]
    fn pause_waits() {
        let ex = Extracting::new(Slot::Files, "Compressing", "a.zip".into(), 0, None);
        assert!(ex.go_on());
        for stop in [false, true] {
            ex.set_paused(true);
            let w = ex.clone();
            let t = std::thread::spawn(move || w.go_on());
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(!t.is_finished());
            if stop { ex.stop() } else { ex.set_paused(false) }
            assert_eq!(t.join().unwrap(), !stop);
        }
    }

    /// The work's window stays open for what failed or was left out, and closes for the rest.
    #[test]
    fn stays_for_problems_only() {
        assert_eq!(problem(&extracted(Ok((3, 0, 0)), &[])), None);
        assert_eq!(problem(&extracted(Err("cancelled".into()), &[])), None);
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Err("cancelled".into()) }), None);
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Ok((2, Vec::new())) }), None);
        let left = Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Ok((2, vec![("C:\\a\\locked".into(), "Access is denied.".into())])) };
        assert_eq!(problem(&left), Some(("Some files weren't compressed", "locked: Access is denied.".into())));
        let (title, says) = problem(&extracted(Ok((1, 2, 1)), &["p.zip: the disk is full"])).unwrap();
        assert_eq!((title, says.as_str()), ("Some files weren't extracted", "Extracted 1 file to \u{201c}photos\u{201d}, 2 locked files left out, 1 couldn't be extracted.\np.zip: the disk is full"));
        assert_eq!(problem(&extracted(Ok((1, 2, 0)), &[])).unwrap().1, "Extracted 1 file to \u{201c}photos\u{201d}, 2 locked files left out.");
        // "Skip locked files" was picked: no window for those, but still for what failed.
        let skipped = |files, encrypted, shut, failed| {
            let dests = if files > 0 { vec!["C:\\a\\photos".into()] } else { Vec::new() };
            ExtractResult { dests, result: Ok(Extraction { files, encrypted, shut, failed, skip: true, notes: Vec::new() }) }
        };
        let r = skipped(1, 2, 1, 0);
        assert_eq!(r.says(r.result.as_ref().unwrap()), "Extracted 1 file to \u{201c}photos\u{201d}, 2 locked files left out, 1 locked archive left out");
        assert_eq!(problem(&Done::Extracted(r)), None);
        let r = skipped(0, 0, 2, 0);
        assert_eq!(r.says(r.result.as_ref().unwrap()), "Nothing was extracted, because all the files are locked");
        assert!(problem(&Done::Extracted(skipped(1, 2, 0, 1))).is_some());
        // The disk filled up in the first of three: the others are named too.
        let mut x = Extraction::default();
        x.add(Path::new("C:\\a\\p.zip"), &arc::Extracted { files: 4, ended: Some("the disk is full".into()), full: true, ..Default::default() });
        x.not_reached([Path::new("C:\\a\\q.zip"), Path::new("C:\\a\\r.zip")].into_iter());
        let r = Done::Extracted(ExtractResult { dests: vec!["C:\\a\\p".into()], result: Ok(x) });
        assert_eq!(problem(&r).unwrap().1, "Extracted 4 files to \u{201c}p\u{201d}.\np.zip: the disk is full, so the other files weren't extracted\nq.zip: not extracted\nr.zip: not extracted");
        // Of several archives, one can't be read: said, though the others went well.
        assert_eq!(problem(&extracted(Ok((5, 0, 0)), &["b.zip: damaged"])).unwrap().0, "Some files weren't extracted");
        assert_eq!(problem(&extracted(Ok((0, 0, 0)), &["a.zip: damaged"])), Some(("Couldn't extract", "a.zip: damaged".into())));
        assert_eq!(problem(&extracted(Err("a.zip: damaged".into()), &[])), Some(("Couldn't extract", "a.zip: damaged".into())));
        assert_eq!(problem(&Done::Compressed { dest: "C:\\a\\b.zip".into(), result: Err("disk full".into()) }), Some(("Couldn't compress", "b.zip: disk full".into())));
        let converted = |good: usize, bad: usize, cancelled| Done::Converted {
            target: crate::convert::Target::MAIN[0],
            written: vec!["C:\\a\\x.png".into(); good],
            failed: vec![("C:\\a\\y.jpg".into(), "damaged".into()); bad],
            cancelled,
        };
        assert_eq!(problem(&converted(2, 0, false)), None);
        assert_eq!(problem(&converted(2, 1, true)), None);
        assert_eq!(problem(&converted(0, 1, false)), Some(("Couldn't convert", "y.jpg: damaged".into())));
        assert!(problem(&converted(1, 7, false)).unwrap().1.ends_with("y.jpg: damaged\nand 2 more"));
        let ripped = |result| Done::Ripped { out: "C:\\v\\film.mkv".into(), result };
        assert_eq!(problem(&ripped(Ok(0))), None);
        assert_eq!(problem(&ripped(Err("Cancelled".into()))), None);
        assert_eq!(problem(&ripped(Err("disk full".into()))), Some(("Couldn't rip the DVD", "disk full".into())));
        assert!(problem(&ripped(Ok(2))).unwrap().1.contains("2 spots"));
    }
}
