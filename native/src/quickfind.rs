//! The command palette's search of the whole computer (Looker Pro, 3.1.137.0, 2026-12-03):
//! what's typed is looked up in Looker's own name index (`index.rs`) on every key, off the UI
//! thread, and the best matches come back to the window as rows (`WM_QUICK_FOUND`, a boxed `Answer`).
//!
//! Matching is the index's (every word somewhere in the name, case aside; `ext:` and `kind:` as in the filter); a
//! word with a `\` in it must be in the whole path instead ("code\looker"). The best `KEEP` are ranked by `rank`:
//! a name that is what was typed, then one that starts with it, then words starting where the typed words do, then
//! shorter names and fewer folders down. Only those are read from disk (`symlink_metadata`, never the contents, so
//! cloud files stay online-only). One search at a time: a newer one (the next key) stops the one running.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::explorer::Row;

/// An answer: boxed `Answer` in the LPARAM.
pub const WM_QUICK_FOUND: u32 = WM_APP + 55;
/// Matches kept and sent back.
const KEEP: usize = 60;

/// What a search found, for the text it was asked with.
pub struct Answer {
    pub serial: u64,
    pub text: String,
    /// Best first.
    pub rows: Vec<Row>,
    pub total: usize,
    /// Drives searched / drives indexed.
    pub ready: usize,
    pub drives: usize,
}

/// The newest search asked for; one running stops when it changes.
static LATEST: AtomicU64 = AtomicU64::new(0);
/// The search waiting to run: window, serial, text.
static JOB: Mutex<Option<(isize, u64, String)>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
static STARTED: std::sync::Once = std::sync::Once::new();

/// Looks `text` up for window `hwnd`; its answer is posted there as `WM_QUICK_FOUND` with the serial returned.
pub fn ask(hwnd: HWND, text: &str) -> u64 {
    let serial = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("quick-find".into()).spawn(worker);
    });
    *JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as isize, serial, text.to_string()));
    WAKE.notify_one();
    serial
}

/// Stops the search running, if any (the palette closed, or what's typed got too short).
pub fn cancel() {
    LATEST.fetch_add(1, Ordering::Relaxed);
    *JOB.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn worker() {
    loop {
        let (hwnd, serial, text) = {
            let mut job = JOB.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(j) = job.take() {
                    break j;
                }
                job = WAKE.wait(job).unwrap_or_else(|e| e.into_inner());
            }
        };
        let t = std::time::Instant::now();
        let Some(answer) = find(serial, &text) else { continue };
        if LATEST.load(Ordering::Relaxed) != serial {
            continue;
        }
        crate::trace::mark(format!("quick find {:?}: {} of {} in {:.0} ms", text, answer.rows.len(), answer.total, t.elapsed().as_secs_f64() * 1000.0));
        let ptr = Box::into_raw(Box::new(answer));
        unsafe {
            if PostMessageW(Some(HWND(hwnd as _)), WM_QUICK_FOUND, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

/// What's typed as the index's query, and the words that must be in the whole path (a `\` or `/` in them).
pub fn parse(text: &str) -> (crate::search::Query, Vec<String>) {
    let mut q = crate::search::Query::parse(text);
    let mut path_words = Vec::new();
    q.words.retain(|w| {
        if w.contains(['\\', '/']) {
            path_words.push(w.replace('/', "\\"));
            false
        } else {
            true
        }
    });
    (q, path_words)
}

fn find(serial: u64, text: &str) -> Option<Answer> {
    let (q, path_words) = parse(text);
    if q.words.is_empty() && q.exts.is_empty() && !q.folders && path_words.is_empty() {
        return None;
    }
    let words = q.words.clone();
    let whole = words.join(" ");
    let rank_of = move |name: &str, dir: bool, depth: u32| rank(name, &words, &whole, dir, depth);
    let cancelled = move || LATEST.load(Ordering::Relaxed) != serial;
    let found = crate::index::quick_find(&q, &path_words, KEEP, &rank_of, &cancelled)?;
    // Sizes and dates for the few kept (a file gone since is dropped).
    // A junction or link to a folder is the folder the index says it is (its own metadata calls it a link).
    let rows: Vec<Row> = found
        .hits
        .into_iter()
        .filter_map(|(p, dir)| {
            use std::os::windows::fs::MetadataExt;
            let md = std::fs::symlink_metadata(&p).ok()?;
            Some(crate::explorer::row_from(p, dir, md.file_attributes(), if dir { 0 } else { md.len() }, md.last_write_time(), md.creation_time()))
        })
        .collect();
    Some(Answer { serial, text: text.to_string(), rows, total: found.total, ready: found.ready, drives: found.drives })
}

/// Whether `name` has every word in it (lower case), case aside: what the palette keeps of the last answer while
/// the next one comes.
pub fn name_has(name: &str, words: &[String]) -> bool {
    let lower = name.to_lowercase();
    words.iter().all(|w| lower.contains(w.as_str()))
}

/// How good a match `name` is for `words` (lower case, all in it), higher better.
pub fn rank(name: &str, words: &[String], whole: &str, dir: bool, depth: u32) -> u32 {
    let lower = name.to_lowercase();
    let stem = if dir { lower.as_str() } else { lower.rsplit_once('.').map_or(lower.as_str(), |(s, _)| s) };
    let mut r: i64 = 10_000;
    if !whole.is_empty() {
        if lower == whole || stem == whole {
            r += 2_000;
        } else if lower.starts_with(whole) {
            r += 1_000;
        }
    }
    if let Some(first) = words.first() {
        if lower.starts_with(first.as_str()) {
            r += 400;
        }
    }
    // Each word found where a word of the name starts (after a space, `_`, `-`, `.`, or a lower-to-upper turn).
    let chars: Vec<char> = name.chars().collect();
    for w in words {
        if starts_a_word(&lower, &chars, w) {
            r += 150;
        }
    }
    r -= (lower.chars().count() as i64).min(120) * 2;
    r -= (depth as i64).min(30) * 12;
    r.max(0) as u32
}

fn starts_a_word(lower: &str, chars: &[char], w: &str) -> bool {
    // Positions by char so the case turn can be seen in the original.
    let lc: Vec<char> = lower.chars().collect();
    let wc: Vec<char> = w.chars().collect();
    if wc.is_empty() || lc.len() != chars.len() {
        return lower.starts_with(w);
    }
    (0..lc.len().saturating_sub(wc.len() - 1)).any(|i| {
        lc[i..i + wc.len()] == wc[..] && (i == 0 || !chars[i - 1].is_alphanumeric() || (chars[i].is_uppercase() && chars[i - 1].is_lowercase()))
    })
}

/// Where `path` is, for a row's second line: its folder.
pub fn folder_of(path: &std::path::Path) -> String {
    path.parent().map(|p| p.display().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(q: &str, names: &[(&str, bool, u32)]) -> Vec<String> {
        let (q, _) = parse(q);
        let whole = q.words.join(" ");
        let mut v: Vec<(u32, String)> = names.iter().map(|(n, d, depth)| (rank(n, &q.words, &whole, *d, *depth), n.to_string())).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().map(|(_, n)| n).collect()
    }

    #[test]
    fn the_name_typed_comes_first() {
        let names = [("my looker notes.txt", false, 2), ("looker", true, 2), ("Looker.exe", false, 6), ("lookers", false, 1)];
        let o = order("looker", &names);
        assert_eq!(o[0], "looker");
        assert_eq!(o[1], "Looker.exe");
        assert_eq!(o[3], "my looker notes.txt");
    }

    #[test]
    fn word_starts_and_shallow_paths_win() {
        let o = order("photo", &[("telephoto.jpg", false, 3), ("Holiday photo.jpg", false, 3)]);
        assert_eq!(o[0], "Holiday photo.jpg");
        let o = order("readme", &[("README.md", false, 9), ("README.md ", false, 2)]);
        assert_eq!(o[0], "README.md ");
        let o = order("photo", &[("HolidayPhoto.jpg", false, 3), ("telephoto.jpg", false, 3)]);
        assert_eq!(o[0], "HolidayPhoto.jpg");
    }

    #[test]
    fn path_words_are_kept_apart() {
        let (q, p) = parse("code/looker main.rs");
        assert_eq!(q.words, vec!["main.rs".to_string()]);
        assert_eq!(p, vec!["code\\looker".to_string()]);
        let (q, p) = parse("ext:jpg holiday");
        assert_eq!(q.exts, vec!["jpg".to_string()]);
        assert!(p.is_empty());
    }

    #[test]
    fn names_kept_while_typing() {
        assert!(name_has("Holiday Photo.JPG", &["photo".into(), "holi".into()]));
        assert!(!name_has("Holiday.jpg", &["photo".into()]));
    }
}
