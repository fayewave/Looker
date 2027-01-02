//! An archive list's columns: the explorer's headers (colheads.rs) and menu over what an archive says of its files.
//! Which show and how wide is one choice for every archive (`Settings::archive_columns`). What a search found has the
//! path each file is at as well, until its columns are changed: then they're a choice of their own
//! (`archive_find_columns`).

use super::super::colheads::{self, Cols, Heads};
use super::super::*;
use super::{ArchiveView, parent, type_key};
use crate::explorer::{ARCHIVE_COLUMNS, ColKind};
use crate::imaging::archive::Entry;

/// The columns what a search found has while they're as they came.
fn for_search(cols: &Cols) -> Cols {
    let mut out = cols.clone();
    if out.iter().all(|c| !matches!(c.0, ColKind::Path | ColKind::Parent)) {
        let at = out.iter().position(|c| c.0 == ColKind::Name).map_or(0, |i| i + 1);
        out.insert(at, (ColKind::Path, ColKind::Path.default_width()));
    }
    out
}

/// A cell's text (not Name's, which draws its own way). `top`: the archive's name, which is where the files outside its
/// folders are.
pub(super) fn cell_text(e: &Entry, c: ColKind, top: &str) -> String {
    let at = parent(&e.path);
    match c {
        ColKind::Name => e.name().to_string(),
        ColKind::Extension if !e.dir => std::path::Path::new(e.name()).extension().map(|x| x.to_string_lossy().to_uppercase()).unwrap_or_default(),
        ColKind::Type => crate::shellverbs::type_name(&type_key(e)),
        ColKind::Size if !e.dir => format_bytes(e.size.max(0) as u64),
        ColKind::Parent | ColKind::Path if at.is_empty() => top.to_string(),
        ColKind::Parent => at.rsplit('/').next().unwrap_or(at).to_string(),
        ColKind::Path => at.replace('/', "\\"),
        ColKind::Modified => super::date_text(e.mtime),
        _ => String::new(),
    }
}

impl App {
    fn archive_found(&self) -> bool {
        self.archive.as_ref().is_some_and(ArchiveView::searching)
    }

    /// The columns showing.
    pub(super) fn archive_cols(&self) -> Cols {
        match (self.archive_found(), self.settings.archive_find_columns.is_empty()) {
            (false, _) => self.settings.archive_columns.clone(),
            (true, true) => for_search(&self.settings.archive_columns),
            (true, false) => self.settings.archive_find_columns.clone(),
        }
    }

    /// Changes the columns showing; true when that made a difference.
    fn archive_cols_edit(&mut self, f: impl FnOnce(&mut Heads, &mut Cols)) -> bool {
        let was = self.archive_cols();
        let Some(a) = self.archive.as_mut() else { return false };
        let mut cols = was.clone();
        f(&mut a.heads, &mut cols);
        let changed = cols != was;
        if changed {
            if self.archive_found() {
                self.settings.archive_find_columns = cols;
            } else {
                self.settings.archive_columns = cols;
            }
        }
        self.invalidate();
        changed
    }

    /// The same, eased there and kept.
    fn archive_cols_set(&mut self, f: impl FnOnce(&mut Cols)) {
        let changed = self.archive_cols_edit(|h, c| {
            f(c);
            h.animate();
        });
        if changed {
            settings::save(&self.settings);
        }
    }

    /// A title clicked: sorted by it, or the other way round.
    pub(in crate::app) fn archive_sort(&mut self, idx: u8) {
        let Some(&(c, _)) = self.archive_cols().get(idx as usize) else { return };
        let Some(a) = self.archive.as_mut() else { return };
        let down = a.sort == (c, false);
        a.sort_by((c, down));
        self.invalidate();
    }

    pub(in crate::app) fn archive_head_press(&mut self, idx: u8, x: f32) {
        let left = self.hits.rect_of(Hit::ArchiveCol(idx)).map_or(x, |r| r.left);
        if let Some(a) = self.archive.as_mut() {
            a.heads.press(idx as usize, x, left);
        }
    }

    pub(in crate::app) fn archive_edge_press(&mut self, idx: u8, x: f32) {
        if let Some(a) = self.archive.as_mut() {
            a.heads.edge_press(idx as usize, x);
        }
    }

    /// The pointer moved with a title or an edge held.
    pub(in crate::app) fn archive_heads_move(&mut self, x: f32) {
        let Some(a) = self.archive.as_mut() else { return };
        if a.heads.drag.is_some() {
            if a.heads.drag_to(x) {
                self.hide_tooltip();
            }
            self.invalidate();
        } else if a.heads.resize.is_some() {
            self.archive_cols_edit(|h, c| h.edge_drag(c, x));
        }
    }

    /// The button came up: true when a title was dragged (not clicked, which sorts).
    pub(in crate::app) fn archive_heads_release(&mut self) -> bool {
        let Some(a) = self.archive.as_mut() else { return false };
        let edge = a.heads.edge_release();
        let mut moved = false;
        if a.heads.drag.is_some() {
            self.archive_cols_edit(|h, c| moved = h.release(c));
        }
        if edge || moved {
            settings::save(&self.settings);
        }
        moved
    }

    /// Something else took the mouse.
    pub(in crate::app) fn archive_heads_lost(&mut self) {
        let Some(a) = self.archive.as_mut() else { return };
        a.heads.drag = None;
        if a.heads.edge_release() {
            settings::save(&self.settings);
        }
    }

    /// The widths that fit the rows showing, for the columns `which` picks.
    fn archive_fit(&mut self, which: impl Fn(ColKind) -> bool) {
        let (Some(g), Some(a)) = (self.gfx.as_ref(), self.archive.as_ref()) else { return };
        let top = super::file_name(&a.path);
        let widths: Vec<(ColKind, f32)> = self
            .archive_cols()
            .into_iter()
            .map(|c| c.0)
            .filter(|&c| c != ColKind::Name && which(c))
            .map(|c| (c, colheads::fit_width(g, c, (0..a.rows.len()).filter_map(|r| a.entry(r)).map(|e| cell_text(e, c, &top)))))
            .collect();
        self.archive_cols_set(|cols| {
            for c in cols.iter_mut() {
                if let Some(&(_, w)) = widths.iter().find(|w| w.0 == c.0) {
                    c.1 = w;
                }
            }
        });
    }

    /// The edge right of a column double-clicked.
    pub(in crate::app) fn archive_col_fit(&mut self, idx: u8) {
        if let Some(&(k, _)) = self.archive_cols().get(idx as usize) {
            self.archive_fit(|c| c == k);
        }
    }

    /// How dates read changed.
    pub(in crate::app) fn archive_fit_dates(&mut self) {
        self.archive_fit(ColKind::is_date);
    }

    /// A title middle-clicked. (Name always shows.)
    pub(in crate::app) fn archive_col_close(&mut self, idx: u8) {
        if let Some(&(k, _)) = self.archive_cols().get(idx as usize) {
            self.archive_col_drop(k);
        }
    }

    fn archive_col_drop(&mut self, k: ColKind) {
        if k == ColKind::Name {
            return;
        }
        self.archive_cols_set(|cols| cols.retain(|c| c.0 != k));
        // Nothing would say what the rows were sorted by.
        if let Some(a) = self.archive.as_mut().filter(|a| a.sort.0 == k) {
            a.sort_by((ColKind::Name, false));
        }
    }

    pub(in crate::app) fn archive_column_menu(&mut self, idx: u8, x: f32, y: f32) {
        let Some(&(k, _)) = self.archive_cols().get(idx as usize) else { return };
        self.show_menu(menus::MenuKind::ArchiveColumns(k), self.archive_column_entries(k), x, y);
    }

    /// The explorer's column menu, with the columns an archive can fill.
    pub(in crate::app) fn archive_column_entries(&self, k: ColKind) -> Vec<ui::Entry<menus::Action>> {
        self.column_rows(k, &self.archive_cols(), &ARCHIVE_COLUMNS)
    }

    /// A pick from that menu, on the title of column `k`.
    pub(in crate::app) fn archive_column_action(&mut self, action: menus::Action, k: ColKind) {
        use menus::Action;
        match action {
            Action::ColShift(right) => self.archive_cols_set(|cols| {
                if let Some(i) = cols.iter().position(|c| c.0 == k) {
                    let to = if right { i + 1 } else { i.wrapping_sub(1) };
                    if to < cols.len() {
                        cols.swap(i, to);
                    }
                }
            }),
            Action::ColFit => self.archive_fit(|c| c == k),
            Action::ColFitAll => self.archive_fit(|_| true),
            Action::ColClose => self.archive_col_drop(k),
            Action::ColToggle(c) if self.archive_cols().iter().any(|s| s.0 == c) => self.archive_col_drop(c),
            Action::ColToggle(c) => {
                self.archive_cols_set(|cols| cols.push((c, c.default_width())));
                if c.is_date() {
                    self.archive_fit(|k| k == c);
                }
            }
            Action::ColRestore => {
                if self.archive_found() {
                    self.settings.archive_find_columns.clear();
                } else {
                    self.settings.archive_columns = ColKind::archive_defaults();
                }
                settings::save(&self.settings);
                if let Some(a) = self.archive.as_mut() {
                    a.heads.animate();
                    a.sort_by((ColKind::Name, false));
                }
            }
            // How dates read is the same everywhere.
            a => self.run_explorer_action(a, menus::MenuKind::ArchiveColumns(k)),
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_shows_where_each_file_is() {
        let kinds = |c: &Cols| c.iter().map(|c| c.0).collect::<Vec<_>>();
        let cols = ColKind::archive_defaults();
        assert_eq!(kinds(&for_search(&cols)), [ColKind::Name, ColKind::Path, ColKind::Type, ColKind::Size, ColKind::Modified]);
        // Not twice, nor beside the folder's name.
        let own = vec![(ColKind::Parent, 100.0), (ColKind::Name, 0.0)];
        assert_eq!(for_search(&own), own);
    }

    #[test]
    fn cells_say_what_the_archive_does() {
        let e = Entry { path: "Photos/After/house.JPG".into(), size: 2048, mtime: 0, dir: false, encrypted: false };
        let t = |c| cell_text(&e, c, "a.zip");
        assert_eq!((t(ColKind::Extension).as_str(), t(ColKind::Parent).as_str(), t(ColKind::Path).as_str()), ("JPG", "After", "Photos\\After"));
        assert_eq!(t(ColKind::Modified), "");
        let top = Entry { path: "Photos".into(), size: 0, mtime: 0, dir: true, encrypted: false };
        assert_eq!((cell_text(&top, ColKind::Path, "a.zip").as_str(), cell_text(&top, ColKind::Size, "a.zip").as_str()), ("a.zip", ""));
    }
}
