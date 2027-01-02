//! A file in an archive, opened with a double-click (Enter, the menu's Open): a copy of it goes to a temporary folder
//! and shows in a window of its own. The copy is only looked at (`tempfiles::is_opened`): what would be changed in it
//! wouldn't be in the archive.

use super::super::*;
use super::*;
use crate::format::{self, Format};

/// A file whose name says nothing is taken out to be looked into up to this size.
const LOOK_INTO: i64 = 64 << 20;
/// What a model needs beside it comes along up to this size.
const ALONG: u64 = 512 << 20;

fn ext(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Whether Looker may be able to show `e`, before it's taken out.
fn may_show(e: &Entry) -> bool {
    format::from_extension(Some(&ext(&e.path))) != Format::Unknown || (0..=LOOK_INTO).contains(&e.size)
}

/// `e`, and what it needs beside it: a 3D model's materials and textures, a video's subtitles.
fn with_its_files(list: &[Entry], e: &Entry) -> Vec<String> {
    let dir = parent(&e.path);
    let under = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let stem = e.name().rsplit_once('.').map_or(e.name(), |(s, _)| s).to_lowercase();
    let others = list.iter().filter(|o| !o.dir && o.path != e.path && o.path.starts_with(&under));
    let along: Vec<&Entry> = match format::from_extension(Some(&ext(&e.path))) {
        Format::Model => others
            .filter(|o| matches!(ext(&o.path).as_str(), "mtl" | "bin" | "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tga" | "dds" | "tif" | "tiff"))
            .collect(),
        Format::Video => others
            .filter(|o| parent(&o.path) == dir && matches!(ext(&o.path).as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub" | "idx"))
            .filter(|o| o.name().to_lowercase().strip_prefix(&stem).is_some_and(|r| r.starts_with('.')))
            .collect(),
        _ => Vec::new(),
    };
    let mut all = vec![e.path.clone()];
    if along.iter().map(|o| o.size.max(0) as u64).sum::<u64>() <= ALONG {
        all.extend(along.iter().map(|o| o.path.clone()));
    }
    all
}

impl App {
    /// A double-click on row `r`, or Enter: into a folder; a file opens.
    pub(super) fn archive_open_row(&mut self, r: usize) {
        let Some(a) = self.archive.as_mut() else { return };
        let Some(e) = a.entry(r).cloned() else { return };
        if e.dir {
            a.go(e.path);
            return self.invalidate();
        }
        if !may_show(&e) {
            return self.cant_show(e.name());
        }
        let entries = a.list().map(|l| with_its_files(l, &e)).unwrap_or_default();
        let (archive, locked) = (a.path.clone(), a.locks(Some(&entries)).0 > 0);
        let total = self.archive_size(&entries);
        if self.extracting.is_some() {
            return self.show_toast("Another archive is still being worked on", false);
        }
        if locked {
            return self.ask_password(Locked { archive, then: Then::Open { entries, total }, wrong: false, partly: false });
        }
        self.archive_open_out(archive, entries, total, false);
    }

    fn cant_show(&mut self, name: &str) {
        self.show_toast(format!("Looker can't open \u{201c}{name}\u{201d}. Extract it to open it in another app."), false);
    }

    /// Takes the first of `entries` out, the rest beside it, and opens it. `locked`: with the archive's password.
    pub(in crate::app) fn archive_open_out(&mut self, archive: PathBuf, entries: Vec<String>, total: u64, locked: bool) {
        if self.extracting.is_some() {
            return self.show_toast("Another archive is still being worked on", false);
        }
        let Some(entry) = entries.first().cloned() else { return };
        let name = entry.rsplit('/').next().unwrap_or_default().to_string();
        let ex = Extracting::new(Slot::Files, "Opening", name.clone(), total, None);
        let w = ex.clone();
        let run = move || {
            let dest = crate::tempfiles::fresh(crate::tempfiles::OPENED);
            let strip = parent(&entry).to_string();
            crate::tempfiles::note_opened(&dest, &archive, &strip, locked);
            let r = crate::decodehost::archive_extract(&archive, &dest, &strip, Some(&entries), &mut |written, _| {
                w.set_done(written);
                w.go_on()
            });
            let here = arc::safe_target(&dest, &entry, &strip).filter(|p| p.is_file());
            let result = match (r, here) {
                _ if w.stopping() => Err("cancelled".to_string()),
                (Err(e), _) => Err(e),
                (Ok(x), _) if x.skipped_encrypted > 0 => Err("it's locked with a password".into()),
                // (Alone, the trouble is the file's own; else it's missing when it is.)
                (Ok(arc::Extracted { why: Some(e), .. } | arc::Extracted { ended: Some(e), .. }), here) if entries.len() == 1 || here.is_none() => Err(e),
                (Ok(_), None) => Err("it couldn't be extracted".into()),
                (Ok(_), Some(p)) => Ok((format::sniff_file(&p) != Format::Unknown).then_some(p)),
            };
            if !matches!(result, Ok(Some(_))) {
                let _ = std::fs::remove_dir_all(&dest);
            }
            Done::ArchiveOpened { name, result }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(in crate::app) fn on_archive_opened(&mut self, name: String, result: Result<Option<PathBuf>, String>) {
        let own_window = self.job_over(Slot::Files);
        match result {
            Ok(Some(p)) => self.open_from_archive(p),
            Ok(None) => self.cant_show(&name),
            Err(e) if e == "cancelled" => {}
            Err(_) if own_window => {}
            Err(e) => self.show_toast(format!("Couldn't open \u{201c}{name}\u{201d}: {e}"), false),
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: i64) -> Entry {
        Entry { path: path.into(), size, mtime: 0, dir: false, encrypted: false }
    }

    #[test]
    fn what_a_file_needs_comes_along() {
        let list = [file("a/chair.obj", 9), file("a/chair.mtl", 9), file("a/tex/wood.png", 9), file("a/notes.txt", 9), file("b/other.png", 9), file("a/Trip.mkv", 9), file("a/trip.en.srt", 9), file("a/trips.srt", 9), file("top.obj", 9)];
        assert_eq!(with_its_files(&list, &list[0]), ["a/chair.obj", "a/chair.mtl", "a/tex/wood.png"]);
        assert_eq!(with_its_files(&list, &list[5]), ["a/Trip.mkv", "a/trip.en.srt"]);
        assert_eq!(with_its_files(&list, &list[3]), ["a/notes.txt"]);
        let big = [file("x.obj", 9), file("x.png", ALONG as i64 + 1)];
        assert_eq!(with_its_files(&big, &big[0]), ["x.obj"]);
    }

    #[test]
    fn says_no_before_taking_out_what_it_cant_show() {
        assert!(may_show(&file("a/big.mkv", 9 << 30)) && may_show(&file("README", 900)) && may_show(&file("photo", 5 << 20)));
        assert!(!may_show(&file("setup.exe", 200 << 20)));
    }
}
