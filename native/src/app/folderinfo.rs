//! A folder's details in the Inspector: how many folders and files are in it, everything under it
//! counted, its size and when it was made. The rows are the same for every folder on a drive that's counted, empty until
//! their value is in, so nothing moves from one folder to the next. Read on a thread of its own, stopped when the Inspector moves on; the
//! counts of what's directly in it show at once, the rest as it's finished.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::foldersize::{self, Tally};

#[derive(Clone, Copy, Default)]
struct Facts {
    created: FILETIME,
    /// Directly in it: (folders, files). None: not read yet.
    own: Option<(u64, u64)>,
    /// Everything under it.
    all: Option<Tally>,
    /// Everything under it is counted, on this kind of drive.
    counts: bool,
    /// `all` is being worked out.
    counting: bool,
    /// It can't be read (no permission, or gone).
    unreadable: bool,
}

/// The facts as they come in, and the thread's stop flag (set as this goes).
pub(super) struct Watching {
    facts: Arc<Mutex<Facts>>,
    stop: Arc<AtomicBool>,
    since: std::time::Instant,
}

/// Counting says so only once it has taken this long: most folders are done sooner, and the word flashed by.
const PATIENCE: std::time::Duration = std::time::Duration::from_millis(400);

impl Drop for Watching {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Starts reading what's in `path`. Everything under it is counted, but never a disc or a whole drive.
pub(super) fn look_into(hwnd: HWND, path: &Path, created: FILETIME) -> Watching {
    let counting = path.parent().is_some() && foldersize::walks(path);
    let facts = Arc::new(Mutex::new(Facts { created, counts: counting, counting, ..Facts::default() }));
    let stop = Arc::new(AtomicBool::new(false));
    let raw = hwnd.0 as isize;
    let (f, s, p) = (facts.clone(), stop.clone(), path.to_path_buf());
    crate::fileops::spawn_reading(hwnd, false, move || {
        use std::os::windows::fs::MetadataExt;
        let put = |change: &dyn Fn(&mut Facts)| change(&mut f.lock().unwrap_or_else(|e| e.into_inner()));
        if let Ok(dir) = std::fs::read_dir(&p) {
            let mut own = (0, 0);
            for e in dir.flatten() {
                if s.load(Ordering::Relaxed) {
                    return crate::fileops::Done::FolderFacts;
                }
                if e.metadata().is_ok_and(|m| m.file_attributes() & 0x10 != 0) {
                    own.0 += 1;
                } else {
                    own.1 += 1;
                }
            }
            put(&|f| f.own = Some(own));
        } else {
            put(&|f| {
                f.unreadable = true;
                f.counts = false;
                f.counting = false;
            });
            return crate::fileops::Done::FolderFacts;
        }
        if counting {
            // The counts so far show while the rest is read.
            crate::fileops::spawn_reading(HWND(raw as _), false, || crate::fileops::Done::FolderFacts);
            let all = foldersize::tally(&p, &s);
            put(&|f| {
                f.all = all;
                f.counting = false;
            });
        }
        crate::fileops::Done::FolderFacts
    });
    if counting {
        // Drawn again when it's time to say it's counting, if it still is.
        crate::fileops::spawn_reading(hwnd, false, || {
            std::thread::sleep(PATIENCE);
            crate::fileops::Done::FolderFacts
        });
    }
    Watching { facts, stop, since: std::time::Instant::now() }
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", super::info::grouped(n), if n == 1 { one } else { many })
}

fn contents(folders: u64, files: u64) -> String {
    match (folders, files) {
        (0, 0) => "Nothing".into(),
        (0, f) => count(f, "file", "files"),
        (d, 0) => count(d, "folder", "folders"),
        (d, f) => format!("{}, {}", count(d, "folder", "folders"), count(f, "file", "files")),
    }
}

impl App {
    /// What's known about the folder the Inspector shows, as (label, value); `exact`: its size in bytes too.
    pub(super) fn folder_rows(&self, exact: bool) -> Vec<(&'static str, String)> {
        let Some(w) = self.placeholder.as_ref().and_then(|p| p.facts.as_ref()) else { return Vec::new() };
        let f = *w.facts.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = || if w.since.elapsed() >= PATIENCE { "Calculating\u{2026}".to_string() } else { String::new() };
        let mut out = vec![("Contains", if f.unreadable { "Can't be read".into() } else { f.own.map_or_else(String::new, |(folders, files)| contents(folders, files)) })];
        if f.counts {
            let of = |say: &dyn Fn(Tally) -> String| match f.all {
                Some(t) => say(t),
                None if f.counting => waiting(),
                None => "\u{2013}".into(),
            };
            out.push(("With subfolders", of(&|t| contents(t.folders, t.files))));
            out.push(("Size", of(&|t| if exact { super::info::size_text(t.bytes) } else { format_bytes(t.bytes) })));
        }
        if super::info::ft_set(f.created) {
            out.push(("Created", format_time(f.created)));
        }
        out
    }

    /// The Inspector shows a folder, not a file.
    pub(super) fn folder_inspected(&self) -> bool {
        self.placeholder.as_ref().is_some_and(|p| p.folder)
    }

    /// The wheel over a folder's details scrolls them. False when they all fit (or it isn't over them).
    pub(super) fn folder_wheel(&mut self, delta: f32) -> bool {
        let Some(p) = self.placeholder.as_mut().filter(|p| p.folder && p.max_scroll > 0.0) else { return false };
        crate::motion::glide_by(&mut p.glide, &mut p.scroll, -delta / 120.0 * super::info::SCROLL_STEP, p.max_scroll);
        self.invalidate();
        true
    }

    /// The rows under the folder's name on its card.
    pub(super) fn folder_card_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = self.folder_rows(true);
        if let Some(p) = self.placeholder.as_ref().filter(|p| p.folder) {
            if let Some(t) = p.modified {
                rows.push(("Modified", format_time(t)));
            }
            if !p.location.is_empty() {
                let moved = !p.device && p.path.parent().is_some_and(|d| !crate::explorer::same_path(d, Path::new(&p.location)));
                rows.push((if moved { "Original location" } else { "Location" }, p.location.clone()));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_folder_contains() {
        assert_eq!(contents(0, 0), "Nothing");
        assert_eq!(contents(1, 0), "1 folder");
        assert_eq!(contents(0, 1200), "1,200 files");
        assert_eq!(contents(2, 1), "2 folders, 1 file");
    }
}
