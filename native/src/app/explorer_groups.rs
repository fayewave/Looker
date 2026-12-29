//! View, Sort by and Group by, as File Explorer has them: the submenus at the top of the list's own
//! right-click menu, the command bar's Sort button (there in every layout: only Details has column headers to click), and
//! the headings a grouped list has. The splitting and where rows land is `listgroups.rs`.

use super::explorer_view::row_h;
use super::menus::{Action, MenuKind};
use super::*;
use crate::explorer::{self, ColKind, Layout, Place};
use crate::listgroups::{self, By, GroupBy, Spots};
use crate::ui::{Entry, MenuItem};
use super::explorer_tree::{Fold, Turn};
use std::collections::HashSet;
use std::time::Instant;

/// The sort's columns every layout offers; Details' headers have the rest.
const SORTS: [ColKind; 5] = [ColKind::Name, ColKind::Modified, ColKind::Created, ColKind::Type, ColKind::Size];

/// Rows of a collapsing group kept to draw as it folds away: more than any window's icons.
const GHOSTS: usize = 1200;

/// A group's `Turn::key`.
fn turn_key(label: &str) -> String {
    format!("group|{label}")
}

/// A group's heading, with the room over it.
pub(super) fn head_h() -> f32 {
    row_h() + 8.0
}

/// A menu row with a box, ticked when it's the one picked.
fn ticked(action: Action, label: &str, on: bool, enabled: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label: label.into(), accel: None, check: Some(on), enabled, current: false })
}

/// A Sort menu's row: `ticked` with its icon.
fn sorting(action: Action, glyph: u16, label: &str, on: bool, enabled: bool) -> Entry<Action> {
    let mut e = ticked(action, label, on, enabled);
    if let Entry::Item(i) = &mut e {
        i.glyph = Some(glyph);
    }
    e
}

/// A column's icon in the Sort menus.
pub(super) fn sort_glyph(c: ColKind) -> u16 {
    match c {
        ColKind::Name => 0xF80E,
        ColKind::Modified => 0xE787,
        ColKind::Created => 0xF80F,
        ColKind::Type => 0xF810,
        ColKind::Size => 0xE9D9,
        _ => 0xE8CB,
    }
}

impl super::explorer::Explorer {
    /// What the list is grouped by as it shows: column view lists each folder plain.
    pub(super) fn by_shown(&self) -> By {
        self.look.by.filter(|_| self.look.layout != Layout::Columns)
    }

    /// Where Details' rows are, each `rh` tall.
    pub(super) fn spots(&self, rh: f32) -> Spots {
        Spots { starts: self.sections.iter().map(|s| s.start).collect(), rh, head: head_h() }
    }

    /// The view's rows (in the sort's order) put in their groups (`filter_view`).
    pub(super) fn arrange_groups(&mut self) {
        self.grouped = self.by_shown();
        self.sections.clear();
        self.grouped_on = self.grouped.filter(|g| g.0 == GroupBy::Modified).map(|_| crate::rowfilter::today());
        let Some((by, desc)) = self.grouped else { return };
        let shut = |label: &str| !self.shut_groups.is_empty() && self.group_key(by, label).is_some_and(|k| self.shut_groups.contains(&k));
        let (view, depths, sections) = listgroups::arrange(&self.rows, &self.view, &self.depths, by, desc, self.look.group, shut);
        (self.view, self.depths, self.sections) = (view, depths, sections);
        // What's in a collapsed group isn't selected: Delete, Copy and the rest only take what can be seen.
        if self.sections.iter().all(|s| s.tucked.is_empty()) || (self.selected.is_empty() && self.cursor.is_none() && self.anchor.is_none()) {
            return;
        }
        let hidden: HashSet<String> = self.sections.iter().flat_map(|s| &s.tucked).map(|&i| explorer::norm(&self.rows[i].path)).collect();
        self.selected.retain(|k| !hidden.contains(k));
        for at in [&mut self.cursor, &mut self.anchor] {
            if at.as_deref().is_some_and(|p| explorer::with_norm(p, |k| hidden.contains(k))) {
                *at = None;
            }
        }
    }

    /// What `shut_groups` has a group of the place showing by.
    fn group_key(&self, by: GroupBy, label: &str) -> Option<String> {
        Some(format!("{}|{}|{label}", explorer::norm(&explorer::view_key(self.place.as_ref()?)), by.label()))
    }

    /// The rows the filter lets through (indexes of `rows`): the view's, and those in collapsed groups.
    pub(super) fn found(&self) -> impl Iterator<Item = usize> + '_ {
        self.view.iter().chain(self.sections.iter().flat_map(|s| &s.tucked)).copied()
    }

    pub(super) fn found_len(&self) -> usize {
        self.view.len() + self.sections.iter().map(|s| s.tucked.len()).sum::<usize>()
    }

    /// Expands the group `path` is in, if that's collapsed: it's about to be shown.
    pub(super) fn uncover(&mut self, path: &Path) {
        let Some(s) = self.sections.iter().find(|s| s.tucked.iter().any(|&i| explorer::same_path(&self.rows[i].path, path))) else { return };
        if let Some(k) = self.grouped.and_then(|(by, _)| self.group_key(by, &s.label)) {
            self.shut_groups.remove(&k);
            self.filter_view();
        }
    }

    /// The column the list is sorted by, and whether it's descending.
    fn sorted_by(&self) -> (ColKind, bool) {
        self.look.xsort.unwrap_or_else(|| {
            let s = self.look.sort;
            (ColKind::ALL.into_iter().find(|c| c.shared_sort() == Some(s.field)).unwrap_or(ColKind::Name), s.descending)
        })
    }
}

impl App {
    /// A column's name here: the Recycle Bin's dates are when each item was deleted.
    fn sort_name(&self, c: ColKind) -> &'static str {
        if c == ColKind::Modified && self.explorer.place == Some(Place::RecycleBin) { "Date deleted" } else { c.label() }
    }

    /// The Sort button's label, short as the viewer's toolbar has it.
    pub(super) fn list_sort_label(&self) -> &'static str {
        match self.explorer.sorted_by().0 {
            ColKind::Modified => "Date",
            ColKind::Created => "Created",
            c => c.label(),
        }
    }

    pub(super) fn list_sort_tooltip(&self) -> String {
        match self.explorer.look.xsort {
            None => super::chrome::sort_words(self.explorer.look.sort),
            Some((c, desc)) => format!("Sorted by {}, {}", c.label().to_lowercase(), if desc { "descending" } else { "ascending" }),
        }
    }

    /// Sort by's rows: the submenu's and the Sort button's.
    pub(super) fn list_sort_entries(&self) -> Vec<Entry<Action>> {
        let (now, desc) = self.explorer.sorted_by();
        let mut e: Vec<Entry<Action>> = SORTS.iter().map(|&c| sorting(Action::ListSort(c), sort_glyph(c), self.sort_name(c), c == now, true)).collect();
        // Sorted by another column's header: that one too, so what's ticked is what it's sorted by.
        if !SORTS.contains(&now) {
            e.push(sorting(Action::ListSort(now), sort_glyph(now), now.label(), true, true));
        }
        e.push(Entry::Separator);
        e.push(sorting(Action::ListSortDesc(false), 0xE74A, "Ascending", !desc, true));
        e.push(sorting(Action::ListSortDesc(true), 0xE74B, "Descending", desc, true));
        // Where the folders go among the files (the Folders and files button's until 4.0.28.0).
        e.push(Entry::Separator);
        let group = self.explorer.look.group;
        e.extend(explorer::Group::ALL.map(|g| {
            let glyph = match g {
                explorer::Group::FoldersFirst => 0xE8B7,
                explorer::Group::FilesFirst => 0xE7C3,
                explorer::Group::Mixed => 0xF809,
            };
            sorting(Action::Group(g), glyph, g.label(), g == group, true)
        }));
        e
    }

    /// The Sort button's menu: the order, then the headings.
    pub(super) fn sort_menu_entries(&self) -> Vec<Entry<Action>> {
        let mut e = self.list_sort_entries();
        // Column view lists each folder plain.
        if self.explorer.look.layout != Layout::Columns {
            e.push(Entry::Separator);
            e.push(Entry::Sub(Some(0xF818), "Group by".into(), self.group_by_entries()));
        }
        e
    }

    fn group_by_entries(&self) -> Vec<Entry<Action>> {
        let by = self.explorer.look.by;
        let mut e = vec![ticked(Action::GroupBy(None), "None", by.is_none(), true)];
        for g in GroupBy::ALL {
            let label = if g == GroupBy::Modified { self.sort_name(ColKind::Modified) } else { g.label() };
            let glyph = sort_glyph(match g {
                GroupBy::Name => ColKind::Name,
                GroupBy::Modified => ColKind::Modified,
                GroupBy::Type => ColKind::Type,
                GroupBy::Size => ColKind::Size,
            });
            e.push(sorting(Action::GroupBy(Some(g)), glyph, label, by.is_some_and(|b| b.0 == g), true));
        }
        e.push(Entry::Separator);
        e.push(sorting(Action::GroupByDesc(false), 0xE74A, "Ascending", by.is_some_and(|b| !b.1), by.is_some()));
        e.push(sorting(Action::GroupByDesc(true), 0xE74B, "Descending", by.is_some_and(|b| b.1), by.is_some()));
        e
    }

    /// The top of the list's own menu, as File Explorer's (the command palette lists them too).
    pub(super) fn arrange_entries(&self) -> Vec<Entry<Action>> {
        // The View button's, without its heading.
        let mut views = self.layout_entries();
        views.remove(0);
        let mut e = vec![
            Entry::Sub(Some(self.explorer.look.layout.label().1), "View".into(), views),
            Entry::Sub(Some(0xE8CB), "Sort by".into(), self.list_sort_entries()),
        ];
        // Column view lists each folder plain.
        if self.explorer.look.layout != Layout::Columns {
            e.push(Entry::Sub(Some(0xF818), "Group by".into(), self.group_by_entries()));
        }
        e
    }

    /// The command bar's Sort button.
    pub(super) fn explorer_sort_menu(&mut self, anchor: D2D_RECT_F) {
        let e = self.sort_menu_entries();
        self.show_menu_below(MenuKind::ListSort, e, anchor);
    }

    /// Sorted by `c`: name, date and size the viewer's way too (it follows when it shows this folder), type the list's
    /// alone. Kept in the place's view, as a header's click is.
    pub(super) fn set_list_sort(&mut self, c: ColKind, descending: bool) {
        if self.explorer.sorted_by() == (c, descending) {
            return;
        }
        let look = &mut self.explorer.look;
        match c.shared_sort() {
            Some(field) => {
                look.sort = crate::folder::Sort { field, descending };
                look.xsort = None;
            }
            None => look.xsort = Some((c, descending)),
        }
        self.store_view();
        self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
        self.columns_refresh();
        self.show_tab_toast(format!("Sort: {} {}", self.sort_name(c), if descending { "\u{2193}" } else { "\u{2191}" }), false);
        self.invalidate();
    }

    pub(super) fn list_sort_action(&mut self, action: Action) {
        let (c, desc) = self.explorer.sorted_by();
        match action {
            Action::ListSort(to) => self.set_list_sort(to, desc),
            Action::ListSortDesc(d) => self.set_list_sort(c, d),
            Action::GroupBy(g) => {
                let now = self.explorer.look.by;
                self.set_group_by(g.map(|g| now.filter(|n| n.0 == g).unwrap_or((g, g.starts_descending()))));
            }
            Action::GroupByDesc(d) => self.set_group_by(self.explorer.look.by.map(|(g, _)| (g, d))),
            _ => {}
        }
    }

    fn set_group_by(&mut self, by: By) {
        if self.explorer.look.by == by {
            return;
        }
        self.explorer.look.by = by;
        self.store_view();
        self.explorer.refilter();
        self.invalidate();
    }

    /// A group's heading clicked (its place among them): it collapses, or expands again. Kept until Looker closes, for
    /// this place grouped this way.
    pub(super) fn toggle_group(&mut self, k: usize) {
        let Some(label) = self.explorer.sections.get(k).map(|s| s.label.clone()) else { return };
        self.explorer.focused = true;
        self.explorer_commit_fields();
        let e = &mut self.explorer;
        let Some(k) = e.sections.iter().position(|s| s.label == label) else { return };
        let Some(key) = e.grouped.and_then(|(by, _)| e.group_key(by, &label)) else { return };
        let under = |e: &super::explorer::Explorer| e.sections[k].start..e.sections.get(k + 1).map_or(e.view.len(), |s| s.start);
        let closing = !e.sections[k].shut;
        let mut rows = under(e).len();
        let mut ghosts = Vec::new();
        if closing {
            ghosts = under(e).take(GHOSTS).filter_map(|v| Some((e.row(v)?.clone(), e.depth_at(v)))).collect();
            e.shut_groups.insert(key);
        } else {
            e.shut_groups.remove(&key);
        }
        e.filter_view();
        if !closing {
            rows = under(e).len();
        }
        e.reveal = None;
        e.turn = Some(Turn::new(turn_key(&label), closing));
        if rows > 0 {
            e.fold = Some(Fold { at: e.sections[k].start, group: Some(k), rows, ghosts, closing, start: Instant::now() });
        }
        self.invalidate();
    }

    /// Group `k`'s heading in `r`, as much of it as `list` shows: an arrow as the list's folders have, its name, how many
    /// items it has, and a line on to the end. A click anywhere on it collapses or expands the group. `turn`: arrows
    /// turning over now.
    pub(super) fn draw_group_head(&mut self, g: &Gfx, r: D2D_RECT_F, k: usize, list: D2D_RECT_F, turn: Option<&(Turn, f32)>) {
        let t = theme::t();
        let Some((label, count, shut)) = self.explorer.sections.get(k).map(|s| (s.label.clone(), s.count, s.shut)) else { return };
        // A row's height, under the room over it.
        let row = D2D_RECT_F { top: r.top + 7.0, bottom: r.bottom - 1.0, ..r };
        let id = Hit::GroupHead(k);
        let visible = D2D_RECT_F { left: row.left.max(list.left), top: row.top.max(list.top), right: row.right.min(list.right), bottom: row.bottom.min(list.bottom) };
        if visible.right > visible.left && visible.bottom > visible.top {
            self.hits.add(id, visible);
        }
        let dragging = self.explorer.row_drag.as_ref().is_some_and(|d| d.active);
        let hovered = self.hover == Some(id) && !dragging;
        let hover = self.fades.hover(id, hovered);
        if hover > 0.0 {
            let tint = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..ui::hover_tint() };
            ui::surface_over(g, row, ui::R_SMALL, t.sidebar, tint, theme::glass_card());
        }
        if hovered && self.pressed == Some(id) {
            g.fill_round(row, ui::R_SMALL, ui::pressed_fill());
        }
        // In line with the arrows of the folders in Details, and the name with their icons.
        let ab = rect(r.left + 6.0, row.top + 0.5, 18.0, row.bottom - row.top);
        let ink = rgb(if hovered { t.text } else { t.placeholder });
        match turn.filter(|(t, _)| t.key == turn_key(&label)) {
            Some((_, k)) => g.turned(90.0 * k, (ab.left + ab.right) / 2.0, (ab.top + ab.bottom) / 2.0, || g.text(&[0xE76C], &g.fonts.small_icons, ab, ink, Align::Center)),
            None => g.text(&[if shut { 0xE76C } else { 0xE70D }], &g.fonts.small_icons, ab, ink, Align::Center),
        }
        let line = D2D_RECT_F { left: r.left + 28.0, right: r.right - 8.0, ..row };
        let room = (line.right - line.left).max(0.0);
        let name = wide(&label);
        let name_w = g.measure(&name, &g.fonts.body).ceil().min(room);
        g.text(&name, &g.fonts.body, D2D_RECT_F { right: line.left + name_w, ..line }, rgb(if hovered { t.text } else { t.label }), Align::Left);
        let count = wide(&count.to_string());
        let count_w = g.measure(&count, &g.fonts.body).ceil();
        let mut x = line.left + name_w + 8.0;
        if x + count_w <= line.right {
            g.text(&count, &g.fonts.body, rect(x, line.top, count_w, line.bottom - line.top), rgb(t.placeholder), Align::Left);
            x += count_w + 10.0;
        }
        if x < line.right {
            ui::hairline_h(g, x, g.snap((line.top + line.bottom) / 2.0), line.right - x, t.divider);
        }
    }

    /// Restores or drops the headings for a layout that changed since the rows were put in order, and makes them again
    /// when the day has changed ("Today").
    pub(super) fn fit_groups(&mut self) {
        let e = &self.explorer;
        if e.grouped != e.by_shown() || e.grouped_on.is_some_and(|d| d != crate::rowfilter::today()) {
            self.explorer.filter_view();
        }
    }
}
