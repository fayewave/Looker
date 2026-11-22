//! The explorer's side of folder sizes (`foldersize.rs`, Looker Pro): a listing's folders take any size already
//! known and ask for the rest, while the Size column shows (Details with Size among its columns) or the list is
//! sorted by size; sizes coming back fill every pane's rows and, sorted by size, take their places.

use super::*;
use crate::explorer::{ColKind, Layout, Row};

impl App {
    /// Whether the explorer showing would show folder sizes now.
    fn wants_folder_sizes(&self) -> bool {
        let look = &self.explorer.look;
        self.settings.explorer_folder_sizes
            && crate::licence::pro()
            && (look.layout == Layout::List && look.columns.iter().any(|(c, _)| *c == ColKind::Size) || by_size(look))
    }

    /// This pane, as the folder sizes' worker knows it (each pane asks, and is watched, on its own).
    fn size_owner(&self) -> crate::foldersize::Owner {
        crate::foldersize::Owner { hwnd: self.hwnd.0 as isize, pane: self.explorer.pane_key() }
    }

    /// A listing's rows: each folder's size if known, the rest asked for (and the folder they're in watched, so
    /// sizes follow changes inside). Returns whether any was filled in.
    pub(super) fn fill_folder_sizes(&mut self, rows: &mut [Row]) -> bool {
        if !self.wants_folder_sizes() {
            // Nothing wanted here: what this pane asked for before stops, and isn't watched.
            crate::foldersize::request(self.size_owner(), Vec::new());
            return false;
        }
        let mut filled = false;
        let mut ask = Vec::new();
        for r in rows.iter_mut().filter(|r| r.kind == crate::explorer::Kind::Folder && r.shell.is_none()) {
            r.dir_size = crate::foldersize::cached(&r.path);
            filled |= r.dir_size.is_some();
            ask.push(r.path.clone());
        }
        crate::foldersize::request(self.size_owner(), ask);
        filled
    }

    /// Folder sizes on or off (the view menu's, Settings > Explorer's; Looker Pro's: callers offer Pro first).
    pub(super) fn toggle_folder_sizes(&mut self) {
        self.settings.explorer_folder_sizes = !self.settings.explorer_folder_sizes;
        crate::settings::save(&self.settings);
        if self.settings.explorer_folder_sizes {
            self.request_folder_sizes();
        } else {
            crate::foldersize::forget_window(self.hwnd.0 as isize);
            self.clear_folder_sizes();
        }
        self.invalidate();
    }

    /// Asks for the sizes of the folders listed now (Folder sizes turned on, the Size column shown, F5).
    pub(super) fn request_folder_sizes(&mut self) {
        let mut rows = std::mem::take(&mut self.explorer.rows);
        let filled = self.fill_folder_sizes(&mut rows);
        self.explorer.rows = rows;
        if filled {
            self.resort_if_by_size();
        }
        self.invalidate();
    }

    /// Folder sizes turned off: the column's folders go blank.
    pub(super) fn clear_folder_sizes(&mut self) {
        for r in self.explorer.rows.iter_mut() {
            r.dir_size = None;
        }
        if let Some(d) = &mut self.dual {
            for p in d.parked.iter_mut() {
                for r in p.ex.rows.iter_mut() {
                    r.dir_size = None;
                }
            }
        }
    }

    /// `WM_FOLDER_SIZES`: sizes ready, into every pane's rows that show those folders.
    pub(super) fn on_folder_sizes(&mut self) {
        let got = crate::foldersize::take(self.hwnd.0 as isize);
        if got.is_empty() || !self.settings.explorer_folder_sizes {
            return;
        }
        let sizes: std::collections::HashMap<String, u64> = got.into_iter().map(|(p, n)| (crate::explorer::norm(&p), n)).collect();
        let apply = |rows: &mut [Row]| {
            let mut any = false;
            for r in rows.iter_mut().filter(|r| r.is_folder()) {
                if let Some(&n) = sizes.get(&crate::explorer::norm(&r.path)) {
                    any |= r.dir_size != Some(n);
                    r.dir_size = Some(n);
                }
            }
            any
        };
        if apply(&mut self.explorer.rows) {
            self.resort_if_by_size();
        }
        if let Some(d) = &mut self.dual {
            for p in d.parked.iter_mut() {
                if apply(&mut p.ex.rows) && by_size(&p.ex.look) {
                    let (sort, group) = (p.ex.look.sort, p.ex.look.group);
                    p.ex.resort(sort, group);
                }
            }
        }
        self.invalidate();
    }

    fn resort_if_by_size(&mut self) {
        let e = &mut self.explorer;
        if by_size(&e.look) {
            let (sort, group) = (e.look.sort, e.look.group);
            e.resort(sort, group);
        }
    }
}

fn by_size(look: &crate::explorer::View) -> bool {
    look.sort.field == crate::folder::SortField::Size && look.xsort.is_none() || look.xsort.is_some_and(|(c, _)| c == ColKind::Size)
}
