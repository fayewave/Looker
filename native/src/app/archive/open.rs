//! A file in an archive, opened with a double-click (Enter, the menu's Open): a copy of it goes to a temporary folder
//! and shows in a window of its own; one Looker can't show opens with Windows' default app. The copy is only looked at
//! (`tempfiles::is_opened`): what would be changed in it wouldn't be in the archive. A photo's folder in the archive
//! follows it, so the arrows go through its photos.

use super::super::*;
use super::*;
use crate::format::{self, Format};

/// What a model or a program needs beside it comes along up to this size.
const ALONG: u64 = 512 << 20;
/// The photos that follow one opened, at most (less on a disk that's nearly full): those nearest to it by name.
const PHOTOS: u64 = 2 << 30;

fn ext(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Something that runs: it may want the files around it.
fn is_program(path: &str) -> bool {
    matches!(ext(path).as_str(), "exe" | "com" | "scr" | "msi" | "msix" | "bat" | "cmd" | "ps1" | "vbs" | "vbe" | "js" | "jse" | "wsf" | "hta" | "jar" | "lnk")
}

fn photo(path: &str) -> bool {
    format::is_photo(format::from_extension(Some(&ext(path))))
}

/// The other photos in the folder of photo `at`, as many as come to `room` bytes: those nearest to it by name. And how
/// many that leaves.
fn photos_around(list: &[Entry], at: &str, room: u64) -> (Vec<String>, usize) {
    let dir = parent(at);
    let mut all: Vec<&Entry> = list.iter().filter(|e| !e.dir && parent(&e.path) == dir && (e.path == at || photo(&e.path))).collect();
    all.sort_by(|a, b| crate::explorer::natural(a.name(), b.name()));
    let Some(i) = all.iter().position(|e| e.path == at) else { return (Vec::new(), 0) };
    let (before, after) = (all[..i].iter().rev(), all[i + 1..].iter());
    let mut near: Vec<(usize, &&Entry)> = before.enumerate().chain(after.enumerate()).collect();
    near.sort_by_key(|(far, _)| *far);
    let mut sum = 0u64;
    let fit = near.iter().take_while(|(_, e)| {
        sum += e.size.max(0) as u64;
        sum <= room
    });
    let out: Vec<String> = fit.map(|(_, e)| e.path.clone()).collect();
    let left = near.len() - out.len();
    (out, left)
}

/// Takes `photos` out of `archive` into `dest`, one by one, until the windows showing some are closed. Each is written
/// beside the folder and moved in whole: the folder is being watched.
fn bring_photos(archive: PathBuf, dest: PathBuf, strip: String, photos: Vec<String>) {
    let photos: Vec<String> = photos.into_iter().filter(|p| arc::safe_target(&dest, p, &strip).is_some_and(|t| !t.exists())).collect();
    if photos.is_empty() || !crate::tempfiles::start_bringing(&dest) {
        return;
    }
    let _ = std::thread::Builder::new().name("archive-photos".into()).spawn(move || {
        let part = crate::tempfiles::part_of(&dest);
        let settle = |name: &str| {
            if let (Some(from), Some(to)) = (arc::safe_target(&part, name, ""), arc::safe_target(&dest, name, "")) {
                if from.is_file() && !to.exists() {
                    let _ = std::fs::rename(from, to);
                }
            }
        };
        let mut writing = String::new();
        let _ = crate::decodehost::archive_extract(&archive, &part, &strip, Some(&photos), &mut |_, name| {
            if name != writing {
                settle(&std::mem::replace(&mut writing, name.to_string()));
            }
            crate::tempfiles::in_use(&dest)
        });
        // (One that was being scanned, or the last: now. None of what's here is cut off.)
        for p in &photos {
            settle(p.rsplit('/').next().unwrap_or(p));
        }
        let _ = std::fs::remove_dir_all(&part);
        crate::tempfiles::done_bringing(&dest);
    });
}

/// `e`, and what it needs beside it: a 3D model's materials and textures, a video's subtitles, a program's folder.
fn with_its_files(list: &[Entry], e: &Entry) -> Vec<String> {
    let dir = parent(&e.path);
    let under = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let stem = e.name().rsplit_once('.').map_or(e.name(), |(s, _)| s).to_lowercase();
    let others = list.iter().filter(|o| !o.dir && o.path != e.path && o.path.starts_with(&under));
    let along: Vec<&Entry> = match format::from_extension(Some(&ext(&e.path))) {
        Format::Unknown if is_program(&e.path) => others.collect(),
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
        let entries = a.list().map(|l| with_its_files(l, &e)).unwrap_or_default();
        let (archive, locked) = (a.path.clone(), a.locks(Some(&entries)).0 > 0);
        let total = self.archive_size(&entries);
        if self.extracting.is_some() {
            return self.show_toast("Another archive is still being worked on", false);
        }
        // Its folder is out already, from before.
        if let Some(p) = crate::tempfiles::again(&archive, parent(&e.path), &e.path) {
            return self.on_archive_opened(archive, e.path.clone(), Ok(p));
        }
        if locked {
            return self.ask_password(Locked { archive, then: Then::Open { entries, total }, wrong: false, partly: false });
        }
        self.archive_open_out(archive, entries, total, false);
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
                (Ok(_), Some(p)) => Ok(p),
            };
            if result.is_err() {
                let _ = std::fs::remove_dir_all(&dest);
            }
            Done::ArchiveOpened { archive, entry, result }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(in crate::app) fn on_archive_opened(&mut self, archive: PathBuf, entry: String, result: Result<PathBuf, String>) {
        let own_window = self.job_over(Slot::Files);
        let name = entry.rsplit('/').next().unwrap_or_default();
        match result {
            Ok(p) if format::sniff_file(&p) != Format::Unknown => {
                let dest = p.parent().map(Path::to_path_buf).unwrap_or_default();
                crate::tempfiles::took(&dest);
                self.open_from_archive(p);
                let list = self.archive.as_ref().filter(|a| a.path == archive && photo(&entry)).and_then(|a| a.list());
                if let Some(list) = list {
                    let room = crate::drivespace::free_at(&dest).map_or(PHOTOS, |f| PHOTOS.min(f / 2));
                    let (photos, left) = photos_around(list, &entry, room);
                    bring_photos(archive, dest, parent(&entry).to_string(), photos);
                    if left > 0 {
                        self.show_toast(format!("This folder is large, so {left} of its photos can't be reached with the arrow keys"), false);
                    }
                }
            }
            Ok(p) => {
                // (Not to be edited by mistake: the archive wouldn't have it.)
                if !is_program(name) {
                    if let Ok(m) = std::fs::metadata(&p) {
                        let mut q = m.permissions();
                        q.set_readonly(true);
                        let _ = std::fs::set_permissions(&p, q);
                    }
                }
                crate::shellverbs::open_default(self.hwnd, &p);
            }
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
    fn a_program_has_its_folder_with_it() {
        let list = [file("app/setup.exe", 9), file("app/data/one.cab", 9), file("app/readme.txt", 9), file("other/x.dll", 9), file("app/plan.dwg", 9)];
        assert_eq!(with_its_files(&list, &list[0]), ["app/setup.exe", "app/data/one.cab", "app/readme.txt", "app/plan.dwg"]);
        assert_eq!(with_its_files(&list, &list[4]), ["app/plan.dwg"]);
    }

    #[test]
    fn the_nearest_photos_follow() {
        let list = [file("p/10.jpg", 4), file("p/1.jpg", 4), file("p/2.png", 4), file("p/3.jpg", 4), file("p/notes.txt", 4), file("p/sub/4.jpg", 4), file("q/5.jpg", 4), file("p/4.jpg", 4)];
        assert_eq!(photos_around(&list, "p/3.jpg", 99), (["p/2.png", "p/4.jpg", "p/1.jpg", "p/10.jpg"].map(String::from).to_vec(), 0));
        assert_eq!(photos_around(&list, "p/3.jpg", 9), (["p/2.png", "p/4.jpg"].map(String::from).to_vec(), 2));
        assert_eq!(photos_around(&list, "q/5.jpg", 99), (vec![], 0));
    }
}
