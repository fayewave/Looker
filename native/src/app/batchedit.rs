//! Paste edits onto photos (round 3): the tone and colour copied in edit mode (or the last edit
//! saved) put onto each photo picked in the explorer and saved, over it (the original to the Recycle Bin first, as
//! edit mode's Save) or as a copy beside it. It runs on a file-op thread, one photo after another, while a
//! window of its own shows how far (app/jobwindow.rs). The viewer's Paste edits opens edit mode instead,
//! with the edit pasted, to be looked at before saving (`edit::App::edit_paste`).

use std::path::PathBuf;

use super::extract::{Extracting, Slot};
use super::*;
use crate::fileops::Done;
use crate::photoedit::{self, Params};

/// Copy edits' tone and colour (also the last edit saved), for Paste edits. One for every window: it's copied in a
/// Looker View window and pasted in an explorer one.
static COPIED: std::sync::Mutex<Option<Params>> = std::sync::Mutex::new(None);

/// The edit to paste, if one was copied or saved.
pub(super) fn copied() -> Option<Params> {
    *COPIED.lock().unwrap()
}

/// Keeps `p`'s tone and colour to paste, in every window.
pub(super) fn set_copied(p: &Params) {
    *COPIED.lock().unwrap() = Some(p.tone_only());
    // Another photo being edited has its Paste button come on.
    multi::redraw_viewers();
}

/// What a paste did: the files written (each photo and its new file), and those that failed and why.
pub struct PasteResult {
    pub written: Vec<(PathBuf, PathBuf)>,
    pub failed: Vec<(PathBuf, String)>,
    pub copy: bool,
    pub cancelled: bool,
}

/// The photos among `paths` an edit can be pasted onto.
pub(super) fn pasteable(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|p| p.is_file() && super::edit::editable_format(p)).cloned().collect()
}

impl App {
    /// The explorer's Paste edits: the edit copied onto each photo, saved over it or (`copy`) as a copy.
    pub(super) fn paste_edits(&mut self, paths: Vec<PathBuf>, copy: bool) {
        let Some(tone) = copied() else { return };
        let photos = pasteable(&paths);
        if self.pasting.is_some() || photos.is_empty() {
            return;
        }
        // Over the original only where it can be written back; anything else gets a copy.
        let p = Params { crop: [0.0; 4], ..tone.tone_only() };
        let owner = self.hwnd.0 as isize;
        let ex = Extracting::new(Slot::Paste, "Pasting edits", file_name(&photos[0]), photos.len() as u64, Some("photos"));
        let w = ex.clone();
        let run = move || {
            let mut r = PasteResult { written: Vec::new(), failed: Vec::new(), copy, cancelled: false };
            for (i, path) in photos.into_iter().enumerate() {
                if !w.go_on() {
                    r.cancelled = true;
                    break;
                }
                w.set_label(file_name(&path));
                // (The explorer window can be closed meanwhile.)
                let owner = if multi::is_open(HWND(owner as _)) { owner } else { 0 };
                let as_copy = copy || !photoedit::writable(&path);
                match photoedit::save(&path, &p, as_copy, owner) {
                    Ok(out) => r.written.push((path, out)),
                    Err(e) => {
                        crate::trace::mark(format!("paste edits failed on {}: {e}", path.display()));
                        r.failed.push((path, e));
                    }
                }
                w.set_done(i as u64 + 1);
            }
            Done::EditsPasted(r)
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_edits_pasted(&mut self, r: PasteResult) {
        let said = self.job_over(Slot::Paste) && !r.failed.is_empty() && !r.cancelled;
        // The photo showing, if one was written over, shows its new pixels.
        let current = self.current_path().map(Path::to_path_buf);
        for (path, out) in &r.written {
            self.viewer.forget(path);
            if !r.copy && current.as_ref().is_some_and(|c| crate::explorer::same_path(c, path)) && self.edit.is_none() {
                self.turns = 0;
                let stamp = self.viewer.listing.as_mut().and_then(|l| l.refresh(out)).unwrap_or_else(|| crate::engine::stamp(out));
                let shown = self.viewer.show(out.clone(), stamp, self.gfx.as_ref());
                self.apply(shown);
                self.current_changed();
            }
        }
        let n = r.written.len();
        let copies = r.written.iter().filter(|(a, b)| a != b).count();
        let mut msg = if n > 0 && copies == n {
            format!("Pasted edits into {n} cop{}", if n == 1 { "y" } else { "ies" })
        } else {
            format!("Pasted edits onto {n} photo{}", if n == 1 { "" } else { "s" })
        };
        if !r.failed.is_empty() {
            msg.push_str(&format!(", {} couldn't be saved", r.failed.len()));
        }
        if r.cancelled {
            msg.push_str(" (stopped)");
        }
        if !said {
            self.show_toast(msg, false);
        }
        self.invalidate();
    }
}
