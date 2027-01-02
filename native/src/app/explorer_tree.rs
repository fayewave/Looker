//! Folders opened in Details by the arrow beside them: what's in one is listed right under it, a
//! step further in, and a folder in there opens the same way.
//!
//! The rows are the list's own: `Explorer::rows` holds an open folder's right after it, `Row::depth` saying how far
//! in, so selecting, dragging, renaming, thumbnails and folder sizes work on them as on any other. Sorting keeps each
//! folder's rows together (`explorer::sort_nested`); the filter goes through all of them. `Explorer::open` is the
//! folders open, by path: the tab's, kept as it goes from folder to folder, and a re-list reads them all again
//! (`explorer::with_open`). Opening one reads only that folder (`list_branch`, `Listed::branch`).
//!
//! Only where every row is a folder's own: Details, in a folder, without Include subfolders (which lists the files
//! under it already). Search results, collections, the Recycle Bin, phones and This PC have no arrows.

use std::collections::HashSet;
use std::time::Instant;

use super::explorer::Listed;
use super::*;
use crate::explorer::{self, Kind, Layout, Place, Row, Watcher};

/// How much further in what's in a folder is than the folder itself.
pub(super) const INDENT: f32 = 16.0;
/// The room the arrows take before the first icon.
pub(super) const ARROW_ROOM: f32 = 18.0;
/// From an arrow's middle to the icon after it, in the list and the sidebar.
pub(super) const ARROW_GAP: f32 = 13.0;
/// Rows of a closing folder kept to draw as it folds away: more than any window shows.
const GHOSTS: usize = 300;

/// A folder opening or closing in the list: the rows under it uncovered, or covered, from the top while those below
/// slide.
pub(super) struct Fold {
    /// The folder's view row, and how many rows were under it.
    pub at: usize,
    /// A group's instead (its place among them), its heading clicked.
    pub group: Option<usize>,
    pub rows: usize,
    /// Closing: its rows, gone from the list already, and how far in each was.
    pub ghosts: Vec<(Row, u8)>,
    pub closing: bool,
    pub start: Instant,
}

impl Fold {
    /// How much of it shows now, 0 to 1; None once it has settled.
    pub fn shown(&self) -> Option<f32> {
        opened(self.start, self.closing)
    }
}

/// How open a folder is, 0 to 1, that began opening or closing at `start`; None once it has settled.
fn opened(start: Instant, closing: bool) -> Option<f32> {
    let t = start.elapsed().as_secs_f32() / crate::motion::EASE;
    if t >= 1.0 || !crate::motion::enabled() {
        return None;
    }
    let k = crate::motion::ease_out(t);
    Some(if closing { 1.0 - k } else { k })
}

/// An arrow turning over, from the press (what's in its folder may come a little later, once it's read). `key` is the
/// folder's `explorer::norm` in the list, its node in the sidebar.
pub(super) struct Turn {
    pub key: String,
    closing: bool,
    start: Instant,
}

impl Turn {
    pub(super) fn new(key: String, closing: bool) -> Turn {
        Turn { key, closing, start: Instant::now() }
    }

    pub(super) fn closing(&self) -> bool {
        self.closing
    }

    /// How far over it is: 0 closed, 1 open.
    pub fn shown(&self) -> Option<f32> {
        opened(self.start, self.closing)
    }
}

/// `Fold` for a folder of the sidebar's trees.
pub(super) struct SideFold {
    pub key: String,
    /// Closing: the items under it, gone from the sidebar already, and how far in the folder was.
    pub ghosts: Vec<super::explorer::SideItem>,
    pub depth: u8,
    pub closing: bool,
    start: Instant,
}

impl SideFold {
    pub fn shown(&self) -> Option<f32> {
        opened(self.start, self.closing)
    }
}

/// How many of `items` right after `at` are in it.
pub(super) fn side_under(items: &[super::explorer::SideItem], at: usize) -> usize {
    items[at + 1..].iter().take_while(|it| it.depth > items[at].depth).count()
}

/// Where a drop on a row goes, when it isn't the row itself.
pub(super) enum TreeDrop {
    /// The folder the list shows.
    List,
    /// The folder open in the list that the row is in, and that folder's view row.
    Into(PathBuf, Option<usize>),
    /// On a folder that can't take it (its own files, itself).
    Nowhere,
}

/// Folders renamed or moved (`from` to `to`) stay open, and those in them.
pub(super) fn rebase_open(open: &mut HashSet<String>, from: &Path, to: &Path) {
    if open.is_empty() {
        return;
    }
    let (from, to) = (explorer::norm(from), explorer::norm(to));
    let moved: Vec<String> = open.iter().filter(|k| explorer::within(Path::new(k), Path::new(&from))).cloned().collect();
    for k in moved {
        open.remove(&k);
        if let Some(p) = explorer::rebase(Path::new(&k), Path::new(&from), Path::new(&to)) {
            open.insert(explorer::norm(&p));
        }
    }
}

impl explorer::Row {
    /// A folder the list can open in place.
    pub(super) fn opens_in_place(&self) -> bool {
        self.kind == Kind::Folder && self.shell.is_none()
    }
}

impl super::explorer::Explorer {
    /// Whether the list showing has arrows on its folders.
    pub(super) fn tree_on(&self) -> bool {
        self.look.layout == Layout::List && !self.look.subfolders && matches!(self.place, Some(Place::Folder(_)))
    }

    /// Whether the folder at `path` is open in the list.
    pub(super) fn is_open(&self, path: &Path) -> bool {
        !self.open.is_empty() && explorer::with_norm(path, |k| self.open.contains(k))
    }

    /// The step in for view row `vi`.
    pub(super) fn depth_at(&self, vi: usize) -> u8 {
        self.depths.get(vi).copied().unwrap_or(0)
    }

    /// Takes out the rows of folders that aren't open (all that are nested, where the list has no arrows).
    pub(super) fn drop_closed(&mut self) {
        if self.rows.iter().all(|r| r.depth == 0) {
            return;
        }
        let tree = self.tree_on();
        let mut rows = std::mem::take(&mut self.rows);
        // The depth of the closed folder being skipped.
        let mut shut: Option<u8> = None;
        rows.retain(|r| {
            if shut.is_some_and(|d| r.depth > d) {
                return false;
            }
            shut = (r.is_folder() && !(tree && self.is_open(&r.path))).then_some(r.depth);
            true
        });
        self.rows = rows;
    }

    /// The view row of the folder that view row `vi` is in, if it's one open in the list.
    pub(super) fn parent_row(&self, vi: usize) -> Option<usize> {
        let i = *self.view.get(vi)?;
        if self.rows[i].depth == 0 {
            return None;
        }
        self.index_of(self.rows[i].path.parent()?)
    }

    /// Where a drop on view row `vi` goes, once the row itself has turned it down.
    pub(super) fn tree_drop(&self, vi: usize) -> TreeDrop {
        match self.row(vi) {
            Some(r) if r.is_folder() && self.tree_on() => TreeDrop::Nowhere,
            Some(r) if r.depth > 0 => r.path.parent().map_or(TreeDrop::List, |p| TreeDrop::Into(p.to_path_buf(), self.parent_row(vi))),
            _ => TreeDrop::List,
        }
    }

    /// The selection and the cursor let go of rows that went with a folder closing; the cursor goes to `folder`.
    fn leave_closed(&mut self, folder: Option<&Path>) {
        let gone = |e: &Self, p: &Path| !e.rows.iter().any(|r| explorer::same_path(&r.path, p));
        if self.selected.len() + self.rows.len() > 64 {
            let present: HashSet<String> = self.rows.iter().map(|r| explorer::norm(&r.path)).collect();
            self.selected.retain(|k| present.contains(k));
        } else {
            let rows = &self.rows;
            self.selected.retain(|k| rows.iter().any(|r| explorer::same_path(&r.path, Path::new(k))));
        }
        if self.cursor.as_deref().is_some_and(|c| gone(self, c)) {
            self.cursor = folder.map(Path::to_path_buf);
            if let Some(f) = folder.filter(|_| self.selected.is_empty()) {
                self.selected.insert(explorer::norm(f));
            }
        }
        if self.anchor.as_deref().is_some_and(|a| gone(self, a)) {
            self.anchor = self.cursor.clone();
        }
    }
}

impl App {
    /// The arrow of view row `vi`: its folder opens in the list, or closes.
    pub(super) fn toggle_folder(&mut self, vi: usize) {
        self.explorer.focused = true;
        self.explorer_commit_fields();
        let Some(r) = self.explorer.row(vi).filter(|r| r.opens_in_place()) else { return };
        let path = r.path.clone();
        if self.explorer.is_open(&path) { self.close_folder(vi) } else { self.open_in_list(&path) }
    }

    /// The arrow of a folder in the sidebar's trees: it opens, or closes, as the list's do.
    pub(super) fn toggle_node(&mut self, key: String) {
        let items = self.sidebar_items();
        let e = &mut self.explorer;
        let closing = e.expanded.remove(&key);
        e.side_fold = None;
        e.side_opening = None;
        if closing {
            if let Some(at) = items.iter().position(|it| it.node.as_deref() == Some(&key)) {
                let under = side_under(&items, at);
                if under > 0 {
                    let ghosts = items[at + 1..=at + under].to_vec();
                    e.side_fold = Some(SideFold { key: key.clone(), ghosts, depth: items[at].depth, closing: true, start: Instant::now() });
                }
            }
        } else {
            e.expanded.insert(key.clone());
            e.side_opening = Some(key.clone());
            // (Else once it's read: `on_subfolders`.)
            if e.children.contains_key(&key) || (key.starts_with(super::explorer::COLOUR_NODE) && !key.contains(':')) {
                self.side_opened(&key);
            }
        }
        let e = &mut self.explorer;
        e.side_turn = Some(Turn::new(key, closing));
        e.side_gen += 1;
        self.invalidate();
    }

    /// What's in a folder of the sidebar just opened is known: it's uncovered. (Not when its folders are only read
    /// again.)
    pub(super) fn side_opened(&mut self, key: &str) {
        let e = &mut self.explorer;
        if e.side_opening.as_deref() == Some(key) {
            e.side_opening = None;
            e.side_fold = Some(SideFold { key: key.into(), ghosts: Vec::new(), depth: 0, closing: false, start: Instant::now() });
        }
    }

    /// Opens a folder in the list: read off this thread, its rows come in with `on_branch_listed`.
    fn open_in_list(&mut self, path: &Path) {
        if !self.explorer.tree_on() {
            return;
        }
        self.explorer.open.insert(explorer::norm(path));
        self.explorer.turn = Some(Turn::new(explorer::norm(path), false));
        self.list_branch(path.to_path_buf());
        self.invalidate();
    }

    fn close_folder(&mut self, vi: usize) {
        let e = &mut self.explorer;
        let Some(&at) = e.view.get(vi) else { return };
        let path = e.rows[at].path.clone();
        e.open.remove(&explorer::norm(&path));
        e.turn = Some(Turn::new(explorer::norm(&path), true));
        // Its rows as they're drawn, to fold away.
        let end = explorer::under_end(&e.rows, at);
        let under = e.view[vi + 1..].iter().take_while(|&&i| i > at && i < end).count();
        let ghosts = (vi + 1..vi + 1 + under.min(GHOSTS)).filter_map(|v| Some((e.row(v)?.clone(), e.depth_at(v)))).collect();
        e.rows.drain(at + 1..end);
        e.leave_closed(Some(&path));
        e.filter_view();
        if under > 0 {
            e.fold = Some(Fold { at: vi, group: None, rows: under, ghosts, closing: true, start: Instant::now() });
        }
        self.tree_watch();
        // (Sizes being added up for its folders aren't wanted any more.)
        self.request_folder_sizes();
        self.refresh_filter_menu();
        self.invalidate();
    }

    /// Reads what's in `dir`, a folder open in the list, and in the folders open in it.
    fn list_branch(&mut self, dir: PathBuf) {
        let e = &self.explorer;
        let (serial, open) = (e.serial, e.open.clone());
        let (sort, group) = (e.look.sort, e.look.group);
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("explorer-branch".into())
            .spawn(move || {
                let place = Place::Folder(dir);
                let (rows, error) = explorer::list_checked(&place, sort, group, &[], false);
                let rows = explorer::with_open(rows, &open, sort, group);
                let ptr = Box::into_raw(Box::new(Listed { serial, place, rows, refresh: true, order: (sort, group), stamp: None, pane: None, error, branch: true, open }));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_EXPLORER_LISTED, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    /// What's in a folder opened in the list: its rows go in under it. (Whichever listing asked: the folder may have
    /// closed or left the list since, and then they aren't wanted.)
    pub(super) fn on_branch_listed(&mut self, l: Listed) {
        let Place::Folder(dir) = &l.place else { return };
        let other_files = self.explorer.look.other_files;
        let e = &mut self.explorer;
        if !e.tree_on() || !e.is_open(dir) {
            return;
        }
        let Some(at) = e.rows.iter().position(|r| r.opens_in_place() && explorer::same_path(&r.path, dir)) else { return };
        if let Some(why) = l.error {
            // (No permission, gone, offline: it stays closed.)
            e.open.remove(&explorer::norm(dir));
            e.turn = Some(Turn::new(explorer::norm(dir), true));
            self.show_tab_toast(why, false);
            self.invalidate();
            return;
        }
        let depth = e.rows[at].depth;
        let mut rows = l.rows;
        rows.retain(|r| other_files || r.kind != Kind::Other);
        for r in &mut rows {
            r.depth = r.depth.saturating_add(depth).saturating_add(1);
        }
        crate::mediahost::want_for(rows.iter().filter(|r| r.kind == Kind::Image).map(|r| r.path.as_path()));
        let fresh = explorer::under_end(&e.rows, at) == at + 1;
        let end = explorer::under_end(&e.rows, at);
        e.rows.splice(at + 1..end, rows);
        // Folders in it that closed while it was read.
        e.drop_closed();
        if e.look.xsort.is_some() || l.order != (e.look.sort, e.look.group) {
            let (sort, group) = (e.look.sort, e.look.group);
            e.sort_only(sort, group);
        }
        // Its folders' sizes too (by size, they take their places).
        self.request_folder_sizes();
        let e = &mut self.explorer;
        e.filter_view();
        e.search_meta = e.search_fields;
        // The list stays where it is: only what's under the folder moves.
        e.reveal = None;
        if let Some(vi) = e.index_of(dir).filter(|_| fresh) {
            let at = e.view[vi];
            let end = explorer::under_end(&e.rows, at);
            let under = e.view[vi + 1..].iter().take_while(|&&i| i > at && i < end).count();
            if under > 0 {
                e.fold = Some(Fold { at: vi, group: None, rows: under, ghosts: Vec::new(), closing: false, start: Instant::now() });
            }
        }
        self.tree_missing(&l.open);
        self.tree_watch();
        self.refresh_filter_menu();
        self.invalidate();
    }

    /// The whole list was read, with what's in the folders `had`: one opened meanwhile is read now.
    pub(super) fn tree_listed(&mut self, had: &HashSet<String>) {
        if self.explorer.tree_on() && !self.explorer.open.is_empty() {
            self.tree_missing(had);
            self.tree_watch();
        }
    }

    /// Reads the folders open in the list that weren't when it was read (`had`: those that were).
    fn tree_missing(&mut self, had: &HashSet<String>) {
        let e = &self.explorer;
        if e.open.iter().all(|k| had.contains(k)) {
            return;
        }
        let missing: Vec<PathBuf> =
            e.rows.iter().filter(|r| r.opens_in_place() && explorer::with_norm(&r.path, |k| e.open.contains(k) && !had.contains(k))).map(|r| r.path.clone()).collect();
        for dir in missing {
            self.list_branch(dir);
        }
    }

    /// The list's watcher follows the folders open in it.
    fn tree_watch(&mut self) {
        let e = &mut self.explorer;
        let (Some(root), true) = (e.folder(), e.tree_on()) else { return };
        let mut scope: HashSet<String> = e.rows.iter().filter(|r| r.opens_in_place() && e.is_open(&r.path)).map(|r| explorer::norm(&r.path)).collect();
        let any = !scope.is_empty();
        scope.insert(explorer::norm(&root));
        if let Some(s) = e.watcher.as_ref().and_then(|w| w.scope.as_ref()) {
            *s.lock().unwrap_or_else(|e| e.into_inner()) = scope;
        } else if any {
            // (Kept as it was when that isn't possible: some network drives.)
            if let Some(w) = Watcher::start_tree(&root, scope, self.hwnd, explorer::WM_EXPLORER_CHANGED, e.pane_key() as usize) {
                e.watcher = Some(w);
            }
        }
    }

    /// The view changed: folders open in the list close where it has no arrows, and open again where it does.
    pub(super) fn tree_refit(&mut self) {
        let e = &mut self.explorer;
        if e.open.is_empty() {
            return;
        }
        if !e.tree_on() {
            e.drop_closed();
            e.leave_closed(None);
            e.filter_view();
            return;
        }
        let shut = e.rows.iter().enumerate().any(|(i, r)| r.opens_in_place() && e.is_open(&r.path) && explorer::under_end(&e.rows, i) == i + 1);
        if shut {
            if let Some(p) = self.explorer.place.clone() {
                self.explorer_list(p, true);
            }
        }
    }

    /// Right and Left in Details with the cursor on a folder: Right opens it, then goes to its first row; Left closes
    /// it, else goes to the folder it's in. False when they do nothing here (a file: they step through the photos).
    pub(super) fn tree_key(&mut self, right: bool) -> bool {
        let e = &self.explorer;
        if !e.tree_on() {
            return false;
        }
        let Some(vi) = e.cursor.as_deref().and_then(|c| e.index_of(c)) else { return false };
        let Some(r) = e.row(vi).filter(|r| r.opens_in_place()) else { return false };
        let (path, depth, open) = (r.path.clone(), r.depth, e.is_open(&r.path));
        match (right, open) {
            (true, false) => self.open_in_list(&path),
            (true, true) => {
                if e.row(vi + 1).is_some_and(|n| n.depth > depth) {
                    self.explorer_pick(vi + 1);
                }
            }
            (false, true) => self.close_folder(vi),
            (false, false) => {
                if let Some(p) = e.parent_row(vi) {
                    self.explorer_pick(p);
                }
            }
        }
        true
    }
}
