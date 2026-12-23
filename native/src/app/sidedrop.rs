//! Folders dropped into the sidebar's sections: onto a heading (or its icon in the folded strip) they
//! go in at the section's end, between two of its rows they go in there. Only folders, from the list or another app;
//! the middle of a row is still that folder, to move or copy into.
//!
//! Bookmarks are `Settings::bookmarks`; Cloud, Places, Storage and Network show Looker's own rows, so a folder added
//! there is kept in `Settings::sidebar_added` (its row's menu has Remove from sidebar, and the heading's Reset to
//! default takes it out) and its place in the section's order. Favourites, the colours and History
//! aren't lists of folders to add to.

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::explorer::{SideItem, SideTarget, sec_name};
use super::*;
use crate::explorer::{self, Place, SideSection};

/// How near a gap between two rows the pointer has to be to drop there (the rest of a row is the row).
const GAP_REACH: f32 = 7.0;
/// The line showing where the folders would go.
const LINE_H: f32 = 3.0;

/// Where a drop of folders would add them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct SideDrop {
    pub sec: SideSection,
    /// Before this one of the section's entries; None on its heading: at the end.
    pub at: Option<usize>,
    /// The section has them all: between rows they move there, on the heading there's nothing to do.
    pub known: bool,
}

impl SideDrop {
    /// Whether letting go does anything.
    pub fn acts(&self) -> bool {
        self.at.is_some() || !self.known
    }

    /// What the drag's card says.
    pub fn label(&self) -> String {
        let name = sec_name(self.sec).to_lowercase();
        match (self.known, self.at) {
            (false, _) => format!("Add to {name}"),
            (true, Some(_)) => format!("Move within {name}"),
            (true, None) => format!("Already in {name}"),
        }
    }
}

/// Puts `items` into `list` before its `at`th entry, in their order, once each: one already in it moves there.
fn place_at<T: Clone>(list: &mut Vec<T>, items: &[T], at: usize, same: impl Fn(&T, &T) -> bool) {
    let at = at.min(list.len());
    let moving = |x: &T| items.iter().any(|i| same(x, i));
    let at = at - list[..at].iter().filter(|x| moving(x)).count();
    list.retain(|x| !moving(x));
    let mut new: Vec<T> = Vec::new();
    for i in items {
        if !new.iter().any(|n| same(n, i)) {
            new.push(i.clone());
        }
    }
    list.splice(at..at, new);
}

fn same_key(a: &String, b: &String) -> bool {
    explorer::same_path(Path::new(a), Path::new(b))
}

impl App {
    /// Where a drop of the folders being dragged would add them to the sidebar, and what to light there.
    pub(super) fn side_drop_at(&mut self, x: f32, y: f32) -> Option<(SideDrop, D2D_RECT_F)> {
        let hit = self.hit(x, y)?;
        if !matches!(hit, Hit::SideHeader(_) | Hit::RailIcon(_) | Hit::SideRow(_) | Hit::SideChevron(_) | Hit::Sidebar) || !self.dragging_folders() {
            return None;
        }
        let (sec, at, r) = match hit {
            Hit::SideHeader(sec) | Hit::RailIcon(sec) if sec.takes_folders() => (sec, None, self.hits.rect_of(hit)?),
            Hit::SideHeader(_) | Hit::RailIcon(_) => return None,
            _ => self.side_gap_at(y).map(|(sec, n, r)| (sec, Some(n), r))?,
        };
        let paths = self.explorer.row_drag.as_ref().map(|d| d.paths.clone()).unwrap_or_default();
        let known = match sec {
            SideSection::Bookmarks => paths.iter().all(|p| self.settings.is_bookmarked(p)),
            _ => {
                let keys = self.section_keys(sec);
                paths.iter().all(|p| keys.iter().any(|k| explorer::same_path(Path::new(k), p)))
            }
        };
        Some((SideDrop { sec, at, known }, r))
    }

    /// Whether everything dragged is a folder on disk (looked up once a drag).
    pub(super) fn dragging_folders(&mut self) -> bool {
        let Some(d) = self.explorer.row_drag.as_mut() else { return false };
        if d.archive.is_some() || d.external.is_some_and(|e| e.virtual_files) {
            return false;
        }
        let paths = &d.paths;
        *d.folders.get_or_insert_with(|| !paths.is_empty() && paths.iter().all(|p| p.is_dir()))
    }

    /// The gap between a section's rows at `y`, as they were last drawn: the section, the entry it's before, and
    /// the line to draw in it. An entry's open tree belongs to it, so the gap after it is under the tree.
    fn side_gap_at(&mut self, y: f32) -> Option<(SideSection, usize, D2D_RECT_F)> {
        let items = self.sidebar_items();
        let line = |r: D2D_RECT_F, at: f32| rect(r.left, at - LINE_H / 2.0, r.right - r.left, LINE_H);
        let mut i = 0;
        while i < items.len() {
            let SideTarget::Header(sec) = items[i].target else {
                i += 1;
                continue;
            };
            let end = items[i + 1..].iter().position(|it| matches!(it.target, SideTarget::Header(_))).map_or(items.len(), |n| i + 1 + n);
            if sec.takes_folders() {
                if let Some((n, r, at)) = self.section_gap_at(&items, i, end, y) {
                    return Some((sec, n, line(r, at)));
                }
            }
            i = end;
        }
        None
    }

    /// `side_gap_at` in the section of `items[head..end]`: the entry, a row's rect for the line's width, its y.
    fn section_gap_at(&self, items: &[SideItem], head: usize, end: usize, y: f32) -> Option<(usize, D2D_RECT_F, f32)> {
        // Rows scrolled half out of view are cut there: their edges aren't gaps.
        let whole = |i: usize| self.hits.rect_of(Hit::SideRow(i)).filter(|r| r.bottom - r.top >= super::explorer_view::row_h() - 0.5);
        let mut n = 0;
        let mut last = None;
        for i in head + 1..end {
            if !matches!(items[i].target, SideTarget::Place(_)) {
                continue; // a hint
            }
            let r = whole(i);
            if items[i].depth == 1 {
                if let Some(r) = r.filter(|r| (y - r.top).abs() <= GAP_REACH) {
                    return Some((n, r, r.top));
                }
                n += 1;
            }
            last = r;
        }
        if n == 0 {
            // Nothing in it but a hint ("Pin folders with..."): the room under the heading.
            let h = self.hits.rect_of(Hit::SideHeader(match items[head].target {
                SideTarget::Header(s) => s,
                _ => return None,
            }))?;
            let open = items.get(head + 1).is_some_and(|it| it.target == SideTarget::Hint) && head + 1 < end;
            return (open && y >= h.bottom && y <= h.bottom + super::explorer_view::row_h()).then_some((0, h, h.bottom + LINE_H / 2.0));
        }
        last.filter(|r| (y - r.bottom).abs() <= GAP_REACH).map(|r| (n, r, r.bottom))
    }

    /// Folders let go over a section: into it, where the line was.
    pub(super) fn drop_into_section(&mut self, d: SideDrop, paths: Vec<PathBuf>) {
        if !d.acts() || paths.is_empty() {
            return;
        }
        if d.sec == SideSection::Bookmarks {
            match d.at {
                Some(at) => place_at(&mut self.settings.bookmarks, &paths, at, |a, b| explorer::same_path(a, b)),
                None => {
                    self.settings.import_bookmarks(&paths, &[]);
                }
            }
        } else {
            let mut order = self.section_keys(d.sec);
            let keys: Vec<String> = paths.iter().map(|p| explorer::place_key(&Place::Folder(p.clone()))).collect();
            // One of the section's own rows that was hidden comes back; any other folder is added.
            let hidden: Vec<String> = keys.iter().map(|k| format!("{}{k}", d.sec.hidden_prefix())).collect();
            self.settings.sidebar_hidden.retain(|h| !hidden.iter().any(|k| h.eq_ignore_ascii_case(k)));
            let there = self.section_keys(d.sec);
            for (k, full) in keys.iter().zip(hidden) {
                if !there.iter().any(|t| same_key(t, k)) && !self.settings.sidebar_added.iter().any(|a| a.eq_ignore_ascii_case(&full)) {
                    self.settings.sidebar_added.push(full);
                }
            }
            match d.at {
                Some(at) => place_at(&mut order, &keys, at, same_key),
                None => {
                    let new: Vec<String> = keys.into_iter().filter(|k| !order.iter().any(|o| same_key(o, k))).collect();
                    let end = order.len();
                    place_at(&mut order, &new, end, same_key);
                }
            }
            if let Some(o) = self.settings.section_order(d.sec) {
                *o = order;
            }
        }
        // Dropped on a folded section's heading: it opens, so they're seen going in.
        self.settings.sidebar_closed.retain(|s| *s != d.sec);
        crate::settings::save(&self.settings);
        if !d.known {
            let what = if paths.len() == 1 { explorer::folder_name(&paths[0]) } else { format!("{} folders", paths.len()) };
            self.show_toast(format!("Added {what} to {}", sec_name(d.sec).to_lowercase()), false);
        }
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    /// The folders added to `sec`, for its rows (its own, already in `out[from..]`, aren't repeated).
    pub(super) fn push_added(&mut self, out: &mut Vec<SideItem>, from: usize, sec: SideSection, tree: &str) {
        let prefix = sec.hidden_prefix();
        let added: Vec<PathBuf> = self.settings.sidebar_added.iter().filter_map(|a| a.strip_prefix(prefix.as_str())).map(PathBuf::from).collect();
        for p in added {
            let there = out[from..].iter().any(|it| it.depth == 1 && matches!(&it.target, SideTarget::Place(Place::Folder(q)) if explorer::same_path(q, &p)));
            if !there {
                self.push_tree(out, tree, &p, explorer::folder_name(&p), 0xE8B7, 1);
            }
        }
    }

    /// Whether `p` is in `sec` because it was dropped there.
    pub(super) fn side_row_added(&self, sec: SideSection, p: &Place) -> bool {
        let key = sec.hidden_key(p);
        self.settings.sidebar_added.iter().any(|a| a.eq_ignore_ascii_case(&key))
    }

    /// "Remove from sidebar" on a folder dropped into a section.
    pub(super) fn remove_side_row(&mut self, sec: SideSection, p: &Place) {
        let key = sec.hidden_key(p);
        self.settings.sidebar_added.retain(|a| !a.eq_ignore_ascii_case(&key));
        crate::settings::save(&self.settings);
        self.show_toast(format!("Removed {} from {}", p.name(), sec_name(sec).to_lowercase()), false);
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(list: &str, items: &str, at: usize) -> String {
        let mut l: Vec<char> = list.chars().collect();
        place_at(&mut l, &items.chars().collect::<Vec<_>>(), at, |a, b| a == b);
        l.into_iter().collect()
    }

    #[test]
    fn places_between_entries() {
        assert_eq!(placed("abc", "x", 0), "xabc");
        assert_eq!(placed("abc", "x", 2), "abxc");
        assert_eq!(placed("abc", "xy", 3), "abcxy");
        assert_eq!(placed("", "x", 5), "x");
        // One already there moves: either side of itself it stays.
        assert_eq!(placed("abc", "a", 0), "abc");
        assert_eq!(placed("abc", "a", 1), "abc");
        assert_eq!(placed("abc", "a", 2), "bac");
        assert_eq!(placed("abc", "c", 0), "cab");
        // Some there, some new, one given twice.
        assert_eq!(placed("abcd", "xbx", 3), "acxbd");
    }

    #[test]
    fn says_what_a_drop_does() {
        let d = |at, known| SideDrop { sec: SideSection::Bookmarks, at, known };
        assert_eq!(d(None, false).label(), "Add to bookmarks");
        assert_eq!(d(Some(1), false).label(), "Add to bookmarks");
        assert_eq!(d(Some(1), true).label(), "Move within bookmarks");
        assert!(d(Some(1), true).acts() && d(None, false).acts() && !d(None, true).acts());
    }
}
