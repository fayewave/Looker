//! View, Sort by and Group by, as File Explorer has them: the submenus at the top of the list's own
//! right-click menu, the command bar's Sort button (there in every layout: only Details has column headers to click), and
//! the headings a grouped list has. The splitting and where rows land is `listgroups.rs`.

use super::explorer_view::row_h;
use super::menus::{Action, MenuKind};
use super::*;
use crate::explorer::{ColKind, Layout, Place};
use crate::listgroups::{self, By, GroupBy, Section, Spots};
use crate::ui::{Entry, MenuItem};

/// The sort's columns every layout offers; Details' headers have the rest.
const SORTS: [ColKind; 4] = [ColKind::Name, ColKind::Modified, ColKind::Type, ColKind::Size];

/// A group's heading, with the room over it.
pub(super) fn head_h() -> f32 {
    row_h() + 8.0
}

/// A menu row with a box, ticked when it's the one picked.
fn ticked(action: Action, label: &str, on: bool, enabled: bool) -> Entry<Action> {
    Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label: label.into(), accel: None, check: Some(on), enabled, current: false })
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
        if let Some((by, desc)) = self.grouped {
            (self.view, self.depths, self.sections) = listgroups::arrange(&self.rows, &self.view, &self.depths, by, desc, self.look.group);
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
        let mut e: Vec<Entry<Action>> = SORTS.iter().map(|&c| ticked(Action::ListSort(c), self.sort_name(c), c == now, true)).collect();
        // Sorted by another column's header: that one too, so what's ticked is what it's sorted by.
        if !SORTS.contains(&now) {
            e.push(ticked(Action::ListSort(now), now.label(), true, true));
        }
        e.push(Entry::Separator);
        e.push(ticked(Action::ListSortDesc(false), "Ascending", !desc, true));
        e.push(ticked(Action::ListSortDesc(true), "Descending", desc, true));
        e
    }

    fn group_by_entries(&self) -> Vec<Entry<Action>> {
        let by = self.explorer.look.by;
        let mut e = vec![ticked(Action::GroupBy(None), "None", by.is_none(), true)];
        for g in GroupBy::ALL {
            let label = if g == GroupBy::Modified { self.sort_name(ColKind::Modified) } else { g.label() };
            e.push(ticked(Action::GroupBy(Some(g)), label, by.is_some_and(|b| b.0 == g), true));
        }
        e.push(Entry::Separator);
        e.push(ticked(Action::GroupByDesc(false), "Ascending", by.is_some_and(|b| !b.1), by.is_some()));
        e.push(ticked(Action::GroupByDesc(true), "Descending", by.is_some_and(|b| b.1), by.is_some()));
        e
    }

    /// The top of the list's own menu, as File Explorer's (the command palette lists them too).
    pub(super) fn arrange_entries(&self) -> Vec<Entry<Action>> {
        // The Layout button's, without its heading and its hint.
        let mut views = self.layout_entries();
        views.retain(|e| !matches!(e, Entry::Heading(_)) && !matches!(e, Entry::Item(i) if !i.enabled));
        while matches!(views.last(), Some(Entry::Separator)) {
            views.pop();
        }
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
        let e = self.list_sort_entries();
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
        self.show_toast(format!("Sort: {} {}", self.sort_name(c), if descending { "\u{2193}" } else { "\u{2191}" }), false);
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

    /// A group's heading in `r`: its name, how many items it has, and a line on to the end.
    pub(super) fn draw_group_head(&self, g: &Gfx, r: D2D_RECT_F, s: &Section) {
        let t = theme::t();
        let line = D2D_RECT_F { left: r.left + 8.0, right: r.right - 4.0, top: r.top + 6.0, bottom: r.bottom };
        let room = (line.right - line.left).max(0.0);
        let name = wide(&s.label);
        let name_w = g.measure(&name, &g.fonts.body).ceil().min(room);
        g.text(&name, &g.fonts.body, D2D_RECT_F { right: line.left + name_w, ..line }, rgb(t.label), Align::Left);
        let count = wide(&s.count.to_string());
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

    /// Restores or drops the headings for a layout that changed since the rows were put in order.
    pub(super) fn fit_groups(&mut self) {
        if self.explorer.grouped != self.explorer.by_shown() {
            self.explorer.filter_view();
        }
    }
}
