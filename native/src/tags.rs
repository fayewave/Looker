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
}

thread_local! {
    /// The one set of tags (all windows are on the UI thread).
    static SHARED: Rc<RefCell<Inner>> = {
        let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Tags::parse(&text).inner
    };
}

fn file() -> Option<PathBuf> {
    // Tests never touch the real one.
    if cfg!(test) { None } else { crate::settings::data_dir().map(|d| d.join("tags.txt")) }
}

impl Tags {
    pub fn load() -> Tags {
        Tags { inner: SHARED.with(Rc::clone) }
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
            if let Err(e) = crate::fileops::write_whole(&f, self.format().as_bytes()) {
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
