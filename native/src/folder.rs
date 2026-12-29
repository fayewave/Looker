//! The open photo's folder: every visible file under the toolbar sort, and the subset Looker can show.
//! The position counter counts every file, not only images (as the C# app does since Sept 2026).

use std::cmp::Ordering;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::core::HSTRING;

use crate::explorer::same_path;
use crate::format::is_supported;

const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x40000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x400000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortField {
    /// Explorer's natural order ("img9" before "img10").
    Name,
    /// Date modified.
    Date,
    /// Date created.
    Created,
    Size,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sort {
    pub field: SortField,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { field: SortField::Name, descending: false }
    }
}

impl Sort {
    pub fn parse(s: &str) -> Option<Sort> {
        let mut it = s.split_whitespace();
        let field = match it.next()? {
            "name" => SortField::Name,
            "date" => SortField::Date,
            "created" => SortField::Created,
            "size" => SortField::Size,
            _ => return None,
        };
        let descending = it.next() == Some("desc");
        Some(Sort { field, descending })
    }

    pub fn to_setting(self) -> String {
        let f = match self.field {
            SortField::Name => "name",
            SortField::Date => "date",
            SortField::Created => "created",
            SortField::Size => "size",
        };
        format!("{f} {}", if self.descending { "desc" } else { "asc" })
    }
}

pub struct File {
    pub path: PathBuf,
    name: HSTRING,
    pub stamp: u64,
    pub size: u64,
    /// Creation and last-access times (FILETIME ticks), from the same directory read.
    pub created: u64,
    pub accessed: u64,
    pub supported: bool,
    pub cloud: bool,
}

pub struct Entry {
    pub path: PathBuf,
    /// Last-write time, part of the cache key.
    pub stamp: u64,
    /// Size and times as the listing read them: the status row and info card show these after a step, no stat of
    /// the file on the UI thread (a network share paid a round trip per photo).
    pub size: u64,
    pub created: u64,
    pub accessed: u64,
    /// Online-only cloud file (Dropbox/OneDrive placeholder): reading even its header downloads it, so it
    /// is never preloaded.
    pub cloud: bool,
}

/// Whether `path` is an online-only cloud file (OneDrive, Dropbox): reading any of it downloads it.
pub fn online_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0)
}

pub struct Listing {
    pub folder: PathBuf,
    /// The folder couldn't be read, or not all of it.
    pub broken: bool,
    /// Every visible file, sorted.
    files: Vec<File>,
    /// Images Looker can show, in order.
    pub images: Vec<Entry>,
    /// Rank of each image among *all* visible files, for the "3 / 128" counter.
    pub rank: Vec<usize>,
    pub total_files: usize,
    /// Another number each time the files or their order change (what's worked out from them is then out of date).
    pub order: u64,
    pub sort: Sort,
}

fn natural(a: &HSTRING, b: &HSTRING) -> Ordering {
    crate::order::compare(a, b)
}

fn compare(a: &File, b: &File, sort: Sort) -> Ordering {
    let o = match sort.field {
        SortField::Name => natural(&a.name, &b.name),
        SortField::Date => a.stamp.cmp(&b.stamp).then_with(|| natural(&a.name, &b.name)),
        SortField::Created => a.created.cmp(&b.created).then_with(|| natural(&a.name, &b.name)),
        SortField::Size => a.size.cmp(&b.size).then_with(|| natural(&a.name, &b.name)),
    };
    if sort.descending { o.reverse() } else { o }
}

impl Listing {
    pub fn resort(&mut self, sort: Sort) {
        self.sort = sort;
        crate::order::sort_by(&mut self.files, |a, b| compare(a, b, sort));
        self.reindex();
    }

    /// A file was deleted: drop it (the order of the rest stands). Returns whether it was listed.
    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.files.len();
        self.files.retain(|f| !same_path(&f.path, path));
        let removed = self.files.len() != before;
        if removed {
            self.reindex();
        }
        removed
    }

    /// A file was renamed: it moves to its sorted place under the new name. Returns whether it was listed.
    pub fn rename(&mut self, from: &Path, to: &Path) -> bool {
        let Some(f) = self.files.iter_mut().find(|f| same_path(&f.path, from)) else { return false };
        f.path = to.to_path_buf();
        f.name = sort_name(to);
        f.supported = is_supported(to);
        self.resort(self.sort);
        true
    }

    /// A file was rewritten (rotation saved): take its new write time and size, in place. Deliberately no
    /// re-sort, so a date sort doesn't send the photo the user is looking at to the end of the folder.
    pub fn refresh(&mut self, path: &Path) -> Option<u64> {
        let md = std::fs::metadata(path).ok()?;
        let f = self.files.iter_mut().find(|f| same_path(&f.path, path))?;
        f.stamp = md.last_write_time();
        f.size = md.len();
        let stamp = f.stamp;
        if let Some(e) = self.images.iter_mut().find(|e| same_path(&e.path, path)) {
            (e.stamp, e.size) = (stamp, md.len());
        }
        Some(stamp)
    }

    /// Every visible file, in order (the strip's cells when it shows other files too).
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// The image index of the file at `rank` among all files, when it is one.
    pub fn image_at_rank(&self, rank: usize) -> Option<usize> {
        self.rank.binary_search(&rank).ok()
    }

    /// Where any visible file, image or not, ranks among all of them (the counter for a file the explorer
    /// landed on).
    pub fn rank_of(&self, path: &Path) -> Option<usize> {
        self.files.iter().position(|f| same_path(&f.path, path))
    }

    /// The image index of `path`, however its capitals were typed.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.images.iter().position(|e| e.path == path).or_else(|| self.images.iter().position(|e| same_path(&e.path, path)))
    }

    fn reindex(&mut self) {
        self.images.clear();
        self.rank.clear();
        for (i, f) in self.files.iter().enumerate() {
            if f.supported {
                self.images.push(Entry { path: f.path.clone(), stamp: f.stamp, size: f.size, created: f.created, accessed: f.accessed, cloud: f.cloud });
                self.rank.push(i);
            }
        }
        self.total_files = self.files.len();
        static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.order = ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn sort_name(path: &Path) -> HSTRING {
    crate::order::folded(&path.file_name().unwrap_or_default().to_string_lossy())
}

fn file_of(path: PathBuf, md: &std::fs::Metadata) -> File {
    File {
        name: sort_name(&path),
        supported: is_supported(&path),
        cloud: md.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0,
        stamp: md.last_write_time(),
        size: md.len(),
        created: md.creation_time(),
        accessed: md.last_access_time(),
        path,
    }
}

/// `showing`: the photo on screen, which is listed even when it's hidden, or the folder can't be read (it's in the
/// folder all the same, and leaving it out closed it).
pub fn list(folder: &Path, sort: Sort, showing: Option<&Path>) -> Listing {
    let mut files: Vec<File> = Vec::new();
    let mut broken = false;
    let bin = crate::explorer::is_recycled(folder);
    match std::fs::read_dir(folder) {
        Ok(rd) => {
            for e in rd {
                let Ok(e) = e else {
                    broken = true;
                    break;
                };
                let Ok(mut md) = e.metadata() else { continue };
                if crate::explorer::left_out(md.file_attributes()) || crate::explorer::is_folder(&md) {
                    continue;
                }
                // The Recycle Bin's own notes, one beside each file ("$I…" for "$R…").
                if bin && e.file_name().to_string_lossy().starts_with("$I") {
                    continue;
                }
                // A link to a file has the file's size and date.
                if md.is_symlink() {
                    let Ok(to) = std::fs::metadata(e.path()) else { continue };
                    md = to;
                }
                files.push(file_of(e.path(), &md));
            }
        }
        Err(_) => broken = true,
    }
    if let Some(p) = showing.filter(|p| p.parent().is_some_and(|d| same_path(d, folder)) && !files.iter().any(|f| same_path(&f.path, p))) {
        if let Ok(md) = std::fs::metadata(p) {
            files.push(file_of(p.to_path_buf(), &md));
        }
    }
    let mut l = Listing { folder: folder.to_path_buf(), broken, files, images: Vec::new(), rank: Vec::new(), total_files: 0, order: 0, sort };
    l.resort(sort);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What's worked out from the order (the strip's filter) is known to be out of date, the number of files the same.
    #[test]
    fn another_order_has_another_number() {
        let mut l = listing(Sort::default());
        let mut seen = vec![l.order];
        l.resort(Sort { field: SortField::Size, descending: true });
        seen.push(l.order);
        l.rename(Path::new("img9.jpg"), Path::new("img2.jpg"));
        seen.push(l.order);
        l.remove(Path::new("img1.jpg"));
        seen.push(l.order);
        assert!(seen.windows(2).all(|w| w[0] != w[1]), "{seen:?}");
    }

    fn file(name: &str, stamp: u64, size: u64) -> File {
        File { path: PathBuf::from(name), name: HSTRING::from(name), stamp, size, created: 0, accessed: 0, supported: !name.ends_with(".txt"), cloud: false }
    }

    fn listing(sort: Sort) -> Listing {
        let mut l = Listing {
            folder: PathBuf::new(),
            broken: false,
            files: vec![file("img10.jpg", 1, 30), file("img9.jpg", 3, 10), file("notes.txt", 2, 20), file("img1.jpg", 2, 10)],
            images: Vec::new(),
            rank: Vec::new(),
            total_files: 0,
            order: 0,
            sort,
        };
        l.resort(sort);
        l
    }

    fn names(l: &Listing) -> Vec<String> {
        l.images.iter().map(|e| e.path.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn natural_name_order_and_counter_ranks() {
        let l = listing(Sort::default());
        assert_eq!(names(&l), ["img1.jpg", "img9.jpg", "img10.jpg"]);
        // notes.txt sorts last by name, so the images rank 0, 1, 2 among all 4 files.
        assert_eq!(l.rank, [0, 1, 2]);
        assert_eq!(l.total_files, 4);
    }

    #[test]
    fn date_and_size_sorts_break_ties_by_name() {
        let by_date = listing(Sort { field: SortField::Date, descending: false });
        assert_eq!(names(&by_date), ["img10.jpg", "img1.jpg", "img9.jpg"]);
        let by_size_desc = listing(Sort { field: SortField::Size, descending: true });
        assert_eq!(names(&by_size_desc), ["img10.jpg", "img9.jpg", "img1.jpg"]);
    }

    #[test]
    fn removing_keeps_the_order_and_the_counter() {
        let mut l = listing(Sort::default());
        assert!(l.remove(Path::new("img9.jpg")));
        assert_eq!(names(&l), ["img1.jpg", "img10.jpg"]);
        assert_eq!(l.rank, [0, 1]);
        assert_eq!(l.total_files, 3);
        assert!(!l.remove(Path::new("img9.jpg")));
    }

    #[test]
    fn a_hidden_photo_is_listed_while_it_shows() {
        let d = std::env::temp_dir().join(format!("looker-folder-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("Cover.JPG");
        std::fs::write(&p, [0u8; 50]).unwrap();
        assert!(std::process::Command::new("attrib").arg("+h").arg(&p).status().unwrap().success());
        assert_eq!(list(&d, Sort::default(), None).images.len(), 0);
        let mut l = list(&d, Sort::default(), Some(&d.join("cover.jpg")));
        assert_eq!(l.index_of(&p), Some(0));
        // Saved over: its new size, whatever the path's capitals.
        assert!(std::process::Command::new("attrib").arg("-h").arg(&p).status().unwrap().success());
        std::fs::write(&p, [0u8; 9]).unwrap();
        l.refresh(&p);
        assert_eq!(l.images[0].size, 9);
        assert!(!l.broken && list(&d.join("nowhere"), Sort::default(), None).broken);
        assert!(l.remove(&d.join("COVER.jpg")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sort_setting_round_trips() {
        for s in [Sort::default(), Sort { field: SortField::Size, descending: true }, Sort { field: SortField::Created, descending: true }] {
            assert_eq!(Sort::parse(&s.to_setting()), Some(s));
        }
    }
}
