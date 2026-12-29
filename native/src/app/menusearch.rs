//! The search box at the top of right-click menus: it has the keys as soon as the menu opens, and what's
//! typed finds the menu's rows, its submenus' and its colours. The box and its keys are the filter menu's
//! (`App::filter_menu_*`, `ui::Entry::Field`); the rows searched are kept in `ui::Menu::all`, so rows that come or change
//! while the menu is open (Windows' own, a tick moved) are searched too.

use super::filetypes_page::kept;
use super::menus::{Action, MenuKind};
use super::App;
use crate::ui::{Entry, Menu, MenuItem};

/// Menus with fewer rows than this have no box: everything in them is already in front of you.
const FROM: usize = 6;

fn worth_searching(entries: &[Entry<Action>]) -> bool {
    entries.iter().filter(|e| matches!(e, Entry::Item(_) | Entry::Sub(..) | Entry::Loading)).count() >= FROM
}

/// A row found: how good a match it is (lower first), and the row.
type Found = ((bool, u8, bool), Entry<Action>);

/// What `q` (lowercase) finds in a row called `label` inside the submenus `path`: 0 the start of the label, 1 the start of
/// a word in it, 2 anywhere. Each of its words has to be in the label or the submenus' names, and one in the label.
fn matches(label: &str, path: &str, q: &str) -> Option<u8> {
    let label = label.to_lowercase();
    let path = path.to_lowercase();
    if !q.split_whitespace().all(|w| label.contains(w) || path.contains(w)) || !q.split_whitespace().any(|w| label.contains(w)) {
        return None;
    }
    let first = q.split_whitespace().find(|w| label.contains(w)).unwrap_or(q);
    Some(if label.starts_with(q) {
        0
    } else if label.split(|c: char| !c.is_alphanumeric()).any(|w| !w.is_empty() && first.starts_with(|c: char| c.is_alphanumeric()) && w.starts_with(first)) {
        1
    } else {
        2
    })
}

/// The rows `q` finds, from submenus too: those say which one at their right, where a shortcut would be, and take its icon
/// when they have none.
fn find(rows: &[Entry<Action>], q: &str, path: &str, from: Option<(&str, Option<u16>)>, out: &mut Vec<Found>) {
    for e in rows {
        match e {
            Entry::Item(it) => {
                if let Some(k) = matches(&it.label, path, q) {
                    let mut it = it.clone();
                    if let Some((name, glyph)) = from {
                        it.accel = Some(kept(name));
                        // Not next to a box of its own: a submenu's icon may be a tick that something in it is on.
                        if it.check.is_none() {
                            it.glyph = it.glyph.or(glyph);
                        }
                    }
                    out.push(((!it.enabled, k, from.is_some()), Entry::Item(it)));
                }
            }
            Entry::Sub(glyph, label, rows) => {
                if let Some(k) = matches(label, path, q) {
                    out.push(((false, k, from.is_some()), e.clone()));
                }
                find(rows, q, &format!("{path} {label}"), Some((label, *glyph)), out);
            }
            Entry::Swatches(v) => {
                for (&(action, colour, on), (name, _)) in v.iter().zip(crate::explorer::COLOURS) {
                    if let Some(k) = matches(name, "colour label", q) {
                        // The colour label's glyph with a tint is drawn as a dot of it.
                        let it = MenuItem { icon: None, tint: Some(colour), action, glyph: Some(0xEA3B), label: name.into(), accel: Some("Colour label"), check: on.then_some(true), enabled: true, current: false };
                        out.push(((false, k, true), Entry::Item(it)));
                    }
                }
            }
            _ => {}
        }
    }
}

/// The menu as shown: its search box, then all its rows, or the ones `typed` finds, best first. While Windows' rows are
/// still coming one spinner row says so.
fn searched(all: &[Entry<Action>], typed: &str) -> Vec<Entry<Action>> {
    let mut e = vec![Entry::Field(typed.into(), "Search this menu".into())];
    let q = typed.trim().to_lowercase();
    if q.is_empty() {
        e.extend(all.iter().cloned());
        return e;
    }
    let mut found = Vec::new();
    find(all, &q, "", None, &mut found);
    found.sort_by_key(|f| f.0);
    e.extend(found.into_iter().map(|f| f.1));
    if all.iter().any(|e| matches!(e, Entry::Loading)) {
        e.push(Entry::Loading);
    } else if e.len() == 1 {
        e.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::FilterTerm(0, u8::MAX), glyph: None, label: "Nothing matches".into(), accel: None, check: None, enabled: false, current: false }));
    }
    e
}

impl App {
    /// A right-click menu at (x, y), with a search box ready to type in when it has enough rows to search.
    pub(super) fn show_menu(&mut self, kind: MenuKind, entries: Vec<Entry<Action>>, x: f32, y: f32) {
        let room = self.menu_bounds_at(crate::gfx::rect(x, y, 0.0, 0.0));
        let mut m = if worth_searching(&entries) {
            self.filter_field = Some(Box::new(crate::ui::TextField::new(crate::textedit::TextEdit::new(""))));
            let mut m = Menu::open(searched(&entries, ""), x, y, room);
            m.all = Some(entries);
            m
        } else {
            Menu::open(entries, x, y, room)
        };
        // It opens under the pointer, which picks nothing out until it moves.
        m.still = Some(self.mouse);
        self.menu = Some((kind, m));
        if self.menu_searchable() {
            self.restart_caret();
        }
        self.hide_tooltip();
        self.invalidate();
    }

    /// The open menu is a right-click menu with a search box.
    pub(super) fn menu_searchable(&self) -> bool {
        self.menu.as_ref().is_some_and(|(_, m)| m.all.is_some())
    }

    /// New rows for the open menu, as it shows them: through its search if it has one.
    pub(super) fn menu_rows(&mut self, entries: Vec<Entry<Action>>) -> Vec<Entry<Action>> {
        if !self.menu_searchable() {
            return entries;
        }
        let shown = searched(&entries, &self.filter_menu_text());
        if let Some((_, m)) = &mut self.menu {
            m.all = Some(entries);
        }
        shown
    }

    /// What's typed in the open menu's search box finds, or None for a menu without one.
    pub(super) fn searched_menu_rows(&self) -> Option<Vec<Entry<Action>>> {
        let (_, m) = self.menu.as_ref()?;
        m.all.as_ref().map(|all| searched(all, &self.filter_menu_text()))
    }

    /// The keys have the menu: the pointer lying on it picks nothing out until it moves.
    pub(super) fn menu_keys_used(&mut self) {
        let at = self.mouse;
        if let Some((_, m)) = &mut self.menu {
            m.still = Some(at);
        }
    }

    /// The pointer moved: it picks rows out again.
    pub(super) fn menu_pointer_moved(&mut self, x: f32, y: f32) {
        if let Some((_, m)) = self.menu.as_mut().filter(|(_, m)| m.still.is_some_and(|s| s != (x, y))) {
            m.still = None;
            self.invalidate();
        }
    }

    pub(super) fn menu_pointer_still(&self) -> bool {
        self.menu.as_ref().is_some_and(|(_, m)| m.still.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::super::menus::item;
    use super::*;

    fn menu() -> Vec<Entry<Action>> {
        vec![
            item(Action::OpenInViewer, 1, "Open", Some("Enter"), true),
            Entry::Sub(Some(2), "Open with".into(), vec![item(Action::OpenWith(0), 3, "Notepad", None, true), item(Action::ChooseApp, 3, "Choose another app", None, true)]),
            Entry::Separator,
            Entry::Sub(Some(4), "Compress to".into(), vec![Entry::Item(MenuItem { icon: None, tint: None, action: Action::Refresh, glyph: None, label: "ZIP file".into(), accel: None, check: None, enabled: true, current: false })]),
            item(Action::Cut, 5, "Cut", None, true),
            item(Action::Paste, 5, "Paste copy", None, false),
            item(Action::CopyFiles, 5, "Copy", None, true),
            item(Action::CopyPath, 5, "Copy path", None, true),
            Entry::Swatches(crate::explorer::COLOURS.iter().enumerate().map(|(i, c)| (Action::Colour(Some(i as u8)), c.1, i == 0)).collect()),
        ]
    }

    fn found(q: &str) -> Vec<String> {
        searched(&menu(), q)
            .into_iter()
            .skip(1)
            .map(|e| match e {
                Entry::Item(i) => i.accel.map_or(i.label.clone(), |a| format!("{} ({a})", i.label)),
                Entry::Sub(_, l, _) => format!("{l} >"),
                Entry::Loading => "...".into(),
                _ => "?".into(),
            })
            .collect()
    }

    #[test]
    fn finds_rows_submenus_and_colours() {
        assert_eq!(found("note"), ["Notepad (Open with)"]);
        assert_eq!(found("open"), ["Open (Enter)", "Open with >"], "a submenu's name alone doesn't bring all its rows");
        assert_eq!(found("open note"), ["Notepad (Open with)"], "the submenu's name counts with a row's");
        assert_eq!(found("red"), ["Red (Colour label)"]);
        assert_eq!(found("xyz"), ["Nothing matches"]);
        // The start of a name first, then the start of a word; what can't be picked last.
        assert_eq!(found("COP"), ["Copy", "Copy path", "Paste copy"]);
        // A row without an icon takes its submenu's.
        assert!(matches!(&searched(&menu(), "zip")[1], Entry::Item(i) if i.glyph == Some(4)));
    }

    #[test]
    fn nothing_typed_is_the_whole_menu() {
        assert_eq!(searched(&menu(), " ").len(), menu().len() + 1);
        assert!(worth_searching(&menu()) && !worth_searching(&menu()[..5]));
    }

    #[test]
    fn says_more_is_coming() {
        let mut m = menu();
        m.extend([Entry::Loading, Entry::Loading]);
        let e = searched(&m, "xyz");
        assert!(e.len() == 2 && matches!(e[1], Entry::Loading));
    }
}
