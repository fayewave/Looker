//! A folder's details in the Inspector: how many folders and files are in it, everything under it
//! counted, its size and when it was made. Read on a thread of its own, stopped when the Inspector moves on; the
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
    /// `all` is being worked out.
    counting: bool,
}

/// The facts as they come in, and the thread's stop flag (set as this goes).
pub(super) struct Watching {
    facts: Arc<Mutex<Facts>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Starts reading what's in `path`. Everything under it is counted only on the kinds of drive folder sizes are for
/// (Settings > Explorer), and never a whole drive.
pub(super) fn look_into(hwnd: HWND, path: &Path) -> Watching {
    let counting = path.parent().is_some() && foldersize::walks(path);
    let facts = Arc::new(Mutex::new(Facts { counting, ..Facts::default() }));
    let stop = Arc::new(AtomicBool::new(false));
    let raw = hwnd.0 as isize;
    let (f, s, p) = (facts.clone(), stop.clone(), path.to_path_buf());
    crate::fileops::spawn(hwnd, false, move || {
        use std::os::windows::fs::MetadataExt;
        let put = |change: &dyn Fn(&mut Facts)| change(&mut f.lock().unwrap_or_else(|e| e.into_inner()));
        if let Ok(m) = std::fs::metadata(&p) {
            let t = m.creation_time();
            put(&|f| f.created = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 });
        }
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
        }
        if counting {
            // The counts so far show while the rest is read.
            crate::fileops::spawn(HWND(raw as _), false, || crate::fileops::Done::FolderFacts);
            let all = foldersize::tally(&p, &s);
            put(&|f| {
                f.all = all;
                f.counting = false;
            });
        }
        crate::fileops::Done::FolderFacts
    });
    Watching { facts, stop }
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
        let mut out = Vec::new();
        if let Some((folders, files)) = f.own {
            out.push(("Contains", contents(folders, files)));
            if folders > 0 && let Some(t) = f.all {
                out.push(("With subfolders", contents(t.folders, t.files)));
            }
        }
        match f.all {
            Some(t) => out.push(("Size", if exact { super::info::size_text(t.bytes) } else { format_bytes(t.bytes) })),
            None if f.counting => out.push(("Size", "Calculating\u{2026}".into())),
            None => {}
        }
        if super::info::ft_set(f.created) {
            out.push(("Created", format_time(f.created)));
        }
        out
    }

    /// The rows under the folder's name on its card.
    pub(super) fn folder_card_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = self.folder_rows(false);
        if let Some(p) = self.placeholder.as_ref().filter(|p| p.folder) {
            if let Some(t) = p.modified {
                rows.push(("Modified", format_time(t)));
            }
            if let Some(dir) = p.path.parent() {
                rows.push(("Location", dir.to_string_lossy().into_owned()));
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
