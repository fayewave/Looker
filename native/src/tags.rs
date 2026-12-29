//! Favourites and colour tags for files and folders, as VEIL Transient keeps them: in Looker's own data folder
//! (`tags.txt`), never written into the files. A line per tagged path: `<fav 0|1> <colour 0-7> <path>`,
//! colour 0 meaning none and 1-7 the colours in `explorer::COLOURS`. Moving or renaming through Looker
//! carries a path's tags along (`moved`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::path::{Path, PathBuf};

use crate::explorer::{self, Collection};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Tag {
    pub favourite: bool,
    /// An index into `explorer::COLOURS`.
    pub colour: Option<u8>,
}

impl Tag {
    fn is_empty(&self) -> bool {
        !self.favourite && self.colour.is_none()
    }
}

/// Every window's: what one tags the others show, and none writes the file without the others' changes.
#[derive(Default)]
pub struct Tags {
    inner: Rc<RefCell<Inner>>,
}

#[derive(Default)]
struct Inner {
    /// Keyed by `explorer::norm`; the path as it was tagged alongside.
    map: HashMap<String, (PathBuf, Tag)>,
    /// Bumped on every change, so lists showing a collection know to list again.
    version: u64,
    /// `tags.txt` is there but couldn't be read (another app had it locked): it's read before it's next written, else
    /// that would lose everything in it.
    unread: bool,
}

thread_local! {
    /// The one set of tags (all windows are on the UI thread).
    static SHARED: Rc<RefCell<Inner>> = {
        let text = file().map_or(Ok(String::new()), |f| read(&f));
        let t = Tags::parse(text.as_deref().unwrap_or_default());
        t.inner.borrow_mut().unread = text.is_err();
        t.inner
    };
}

/// The tags' file as text ("" when there's none yet). An error when it can't be read, tried a few times: a backup or
/// sync app has it for a moment. (Bytes that aren't text cost only their own line.)
fn read(f: &Path) -> std::io::Result<String> {
    let mut tries = 0;
    loop {
        match std::fs::read(f) {
            Ok(b) => return Ok(String::from_utf8_lossy(&b).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(e) if tries == 4 => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
        tries += 1;
    }
}

fn file() -> Option<PathBuf> {
    // Tests never touch the real one.
    if cfg!(test) { None } else { crate::settings::data_dir().map(|d| d.join("tags.txt")) }
}

impl Tags {
    pub fn load() -> Tags {
        let mut t = Tags { inner: SHARED.with(Rc::clone) };
        if let Some(f) = file() {
            t.catch_up(&f);
        }
        t
    }

    /// Reads the file if it couldn't be before. What's been tagged since stays, over what the file says of the same
    /// path. Whether all of it is known now.
    fn catch_up(&mut self, f: &Path) -> bool {
        if !self.inner.borrow().unread {
            return true;
        }
        let Ok(text) = read(f) else { return false };
        let old = std::mem::take(&mut Tags::parse(&text).inner.borrow_mut().map);
        let mut t = self.inner.borrow_mut();
        for (k, (p, tag)) in old {
            let now = t.map.entry(k).or_insert((p, tag));
            now.1 = Tag { favourite: now.1.favourite || tag.favourite, colour: now.1.colour.or(tag.colour) };
        }
        t.unread = false;
        t.version += 1;
        true
    }

    /// Goes up with every change, whichever window made it.
    pub fn version(&self) -> u64 {
        self.inner.borrow().version
    }

    fn parse(text: &str) -> Tags {
        let mut t = Inner::default();
        for line in text.lines() {
            let mut it = line.splitn(3, ' ');
            let (Some(f), Some(c), Some(p)) = (it.next(), it.next(), it.next()) else { continue };
            let colour = c.parse::<u8>().ok().filter(|&c| (1..=explorer::COLOURS.len() as u8).contains(&c)).map(|c| c - 1);
            let tag = Tag { favourite: f == "1", colour };
            if !tag.is_empty() && !p.is_empty() {
                let path = PathBuf::from(p);
                t.map.insert(explorer::norm(&path), (path, tag));
            }
        }
        Tags { inner: Rc::new(RefCell::new(t)) }
    }

    fn format(&self) -> String {
        let mut lines: Vec<String> = self
            .inner
            .borrow()
            .map
            .values()
            .map(|(p, t)| format!("{} {} {}", t.favourite as u8, t.colour.map_or(0, |c| c + 1), p.display()))
            .collect();
        lines.sort();
        lines.join("\n")
    }

    fn save(&mut self) {
        self.inner.borrow_mut().version += 1;
        if let Some(f) = file() {
            if !self.catch_up(&f) {
                crate::trace::mark("tags not saved: tags.txt can't be read");
            } else if let Err(e) = crate::fileops::write_whole(&f, self.format().as_bytes()) {
                crate::trace::mark(format!("tags not saved: {e}"));
            }
        }
        crate::app::multi::post_all(crate::app::multi::WM_TAGS_CHANGED);
    }

    pub fn get(&self, path: &Path) -> Tag {
        explorer::with_norm(path, |k| self.inner.borrow().map.get(k).map(|(_, t)| *t)).unwrap_or_default()
    }

    fn set(&mut self, path: &Path, tag: Tag) {
        let key = explorer::norm(path);
        let map = &mut self.inner.borrow_mut().map;
        if tag.is_empty() {
            map.remove(&key);
        } else {
            map.insert(key, (path.to_path_buf(), tag));
        }
    }

    /// Stars or unstars all of `paths`: stars them unless every one is starred already (Ctrl+D on a mixed
    /// selection stars the rest). Returns whether they're starred now.
    pub fn toggle_favourite(&mut self, paths: &[PathBuf]) -> bool {
        let on = !paths.iter().all(|p| self.get(p).favourite);
        for p in paths {
            let t = self.get(p);
            self.set(p, Tag { favourite: on, ..t });
        }
        self.save();
        on
    }

    /// Gives `paths` colour `c` (None clears it); a colour they all have already is taken off instead.
    pub fn set_colour(&mut self, paths: &[PathBuf], c: Option<u8>) {
        let c = if c.is_some() && paths.iter().all(|p| self.get(p).colour == c) { None } else { c };
        for p in paths {
            let t = self.get(p);
            self.set(p, Tag { colour: c, ..t });
        }
        self.save();
    }

    /// The paths in a collection, in no particular order (the list sorts them).
    pub fn in_collection(&self, c: Collection) -> Vec<PathBuf> {
        self.inner
            .borrow()
            .map
            .values()
            .filter(|(_, t)| match c {
                Collection::Favourites => t.favourite,
                Collection::Colour(i) => t.colour == Some(i),
            })
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// Every tagged path.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.inner.borrow().map.values().map(|(p, _)| p.clone()).collect()
    }

    /// `from` (a file, or a folder and everything in it) is now at `to`: its tags follow.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        let hits: Vec<(String, PathBuf, Tag)> = self
            .inner
            .borrow()
            .map
            .iter()
            .filter_map(|(k, (p, t))| explorer::rebase(p, from, to).map(|n| (k.clone(), n, *t)))
            .collect();
        if hits.is_empty() {
            return;
        }
        for (k, n, t) in hits {
            let map = &mut self.inner.borrow_mut().map;
            map.remove(&k);
            map.insert(explorer::norm(&n), (n, t));
        }
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_follows_moves() {
        let mut t = Tags::parse("1 0 C:\\a\\one.jpg\n0 3 C:\\a\\sub\nbogus\n0 0 C:\\none.jpg");
        assert!(t.get(Path::new(r"c:\A\ONE.jpg")).favourite);
        assert_eq!(t.get(Path::new(r"C:\a\sub")).colour, Some(2));
        assert_eq!(t.get(Path::new(r"C:\none.jpg")), Tag::default());
        let again = Tags::parse(&t.format());
        assert_eq!(again.paths().len(), 2);
        // Moving the folder carries what's in it (the save writes nowhere in tests without a data dir mismatch).
        t.set(Path::new(r"C:\a\sub\x.png"), Tag { favourite: true, colour: None });
        let hits: Vec<_> = t.paths().iter().filter_map(|p| explorer::rebase(p, Path::new(r"C:\a\sub"), Path::new(r"D:\b"))).collect();
        assert!(hits.contains(&PathBuf::from(r"D:\b\x.png")));
        assert_eq!(t.paths().len(), 3);
        assert_eq!(t.in_collection(Collection::Favourites).len(), 2);
    }

    /// A batch rename shifting names along: each tag stays with its own file.
    #[test]
    fn tags_follow_names_that_shift_along() {
        let p = |n: u32| PathBuf::from(format!(r"C:\a\IMG_{n}.jpg"));
        let mut t = Tags::default();
        t.set(&p(1), Tag { favourite: true, colour: None });
        t.set(&p(2), Tag { favourite: false, colour: Some(3) });
        for (f, to) in explorer::in_order(&[(p(1), p(2)), (p(2), p(3))]) {
            t.moved(&f, &to);
        }
        assert_eq!(t.get(&p(2)), Tag { favourite: true, colour: None });
        assert_eq!(t.get(&p(3)), Tag { favourite: false, colour: Some(3) });
        // And back, then the two swapped.
        for (f, to) in explorer::in_order(&[(p(2), p(1)), (p(3), p(2))]) {
            t.moved(&f, &to);
        }
        assert_eq!((t.get(&p(1)).favourite, t.get(&p(2)).colour, t.paths().len()), (true, Some(3), 2));
        for (f, to) in explorer::in_order(&[(p(1), p(2)), (p(2), p(1))]) {
            t.moved(&f, &to);
        }
        assert_eq!((t.get(&p(2)).favourite, t.get(&p(1)).colour, t.paths().len()), (true, Some(3), 2));
        // A change of case only is no circle.
        assert_eq!(explorer::in_order(&[(p(1), PathBuf::from(r"C:\a\img_1.JPG"))]).len(), 1);
    }

    /// A tags.txt another app has locked isn't taken for an empty one: it's read once it can be, under what was tagged
    /// meanwhile.
    #[test]
    fn a_locked_file_keeps_its_tags() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::env::temp_dir().join(format!("looker-tags-{}.txt", std::process::id()));
        std::fs::write(&f, b"1 0 C:\\a.jpg\n0 3 C:\\b.jpg\n0 1 C:\\bad\xff.jpg").unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        assert!(read(&f).is_err());
        let mut t = Tags::default();
        t.inner.borrow_mut().unread = true;
        t.set(Path::new(r"C:\b.jpg"), Tag { favourite: true, colour: None });
        t.set(Path::new(r"C:\c.jpg"), Tag { favourite: false, colour: Some(5) });
        assert!(!t.catch_up(&f), "still locked: nothing may be written");
        drop(lock);
        assert!(t.catch_up(&f));
        assert_eq!(t.paths().len(), 4);
        assert!(t.get(Path::new(r"C:\a.jpg")).favourite);
        assert_eq!(t.get(Path::new(r"C:\b.jpg")), Tag { favourite: true, colour: Some(2) });
        assert_eq!(read(&f.with_extension("none")).unwrap(), "");
        let _ = std::fs::remove_file(&f);
    }

    /// Two windows: what one tags the other has, and keeps when it tags something itself.
    #[test]
    fn windows_share_their_tags() {
        let (mut a, mut b) = (Tags::load(), Tags::load());
        let (x, y) = (PathBuf::from(r"C:\share\x.jpg"), PathBuf::from(r"C:\share\y.jpg"));
        a.set_colour(std::slice::from_ref(&x), Some(2));
        b.toggle_favourite(std::slice::from_ref(&y));
        assert_eq!(b.get(&x).colour, Some(2), "b would write tags.txt without a's tag");
        assert!(a.get(&y).favourite);
    }
}
