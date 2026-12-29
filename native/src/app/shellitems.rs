//! Windows' own right-click items in the explorer's menus (`crate::shellmenu` reads them on a thread of its own):
//! a row's menu, the list's and a sidebar folder's show Looker's items at once, and Windows' (Send to, New, Git,
//! Dropbox, 7-Zip...) join them at the end when they arrive, so nothing Looker's moves under the pointer
//! (merged into Looker's menu, in its style). The rows last shown for the same kind of item in the same
//! folder show straight away from a cache and are swapped for the fresh ones (usually the same) when they come; a
//! row picked before then runs once they do, matched by its labels and verb.
//!
//! Otherwise their room is kept from the start (the menu grew when they came): as many rows and
//! separators as Windows gave the same kind of item last time (anywhere), drawn as spinner rows
//! (`Entry::Loading`) that the real rows replace in place. Those shapes are saved (`menu-shapes.txt` in the data
//! folder) so the first menu after a launch is the right size too.

use std::collections::{HashMap, HashSet};

use super::menus::{Action, MenuKind};
use super::*;
use crate::shellmenu::{self, Built, Node, Target};
use crate::ui::{Entry, MenuItem};

/// A shell row as Looker shows it: no command id (those belong to one build of the menu: `ShellRows::ids`).
#[derive(Clone, PartialEq)]
enum Row {
    Separator,
    Item { key: String, label: String, enabled: bool, checked: bool, icon: Option<crate::shell_icons::Kind> },
    Sub { label: String, children: Vec<Row> },
}

#[derive(Default)]
pub(super) struct ShellRows {
    /// The newest request.
    req: u64,
    /// Its cache key, and its kind of item's (`cache_key`).
    key: String,
    kind_key: String,
    /// The open menu shows rows for this request, and is this kind (cleared when the menu goes).
    showing: Option<(u64, MenuKind)>,
    /// Looker's own entries of the open menu, for putting it together again when the rows arrive.
    own: Vec<Entry<Action>>,
    /// The rows the open menu shows, and the key of each item in order (`Action::Shell(i)` is `keys[i]`).
    shown: Vec<Row>,
    keys: Vec<String>,
    /// The newest request's command ids by key, once its rows have arrived.
    ids: Option<HashMap<String, u16>>,
    /// A row picked before its request's rows arrived.
    pending: Option<String>,
    /// The name of the one item the menu is for (rows can have it in them: "Add to photo.zip").
    name: String,
    /// Where the menu opened, on screen (some verbs place a window there).
    at: POINT,
    /// The rows last seen per cache key.
    cache: HashMap<String, Vec<Row>>,
    /// The open menu shows spinner rows for Windows' (none cached for this folder yet).
    loading: bool,
    /// Per kind of item (`kind_key`), the shape Windows' rows had last time ('i' a row, '-' a separator); read
    /// from the data folder on first use.
    shapes: Option<HashMap<String, String>>,
}

/// Before any is known: six rows; for files more (Windows gives them many: "Edit with...",
/// "Open with", "Send to"...).
const SHAPE_GUESS: &str = "iiiiii";
const FILE_GUESS: &str = "iiiiiiiiii-iiii-iii";

/// Files of a type not met yet borrow the shape of any file's menu (each new type showed the
/// six-row guess, then grew): `kind_key` "jpg|one" files under "<file>|one" too. None for folders, drives and the
/// background (theirs are already one kind).
fn generic_key(kind_key: &str) -> Option<String> {
    if kind_key == "bg" || kind_key.starts_with("<folder>|") || kind_key.starts_with("<drive>|") {
        return None;
    }
    let count = kind_key.rsplit('|').next().unwrap_or("one");
    Some(format!("<file>|{count}"))
}

/// The shape the spinner rows take for `kind_key`: its own, else any file's, else a guess.
fn shape_for(shapes: &HashMap<String, String>, kind_key: &str) -> String {
    let generic = generic_key(kind_key);
    let guess = if generic.is_some() { FILE_GUESS } else { SHAPE_GUESS };
    shapes.get(kind_key).or_else(|| shapes.get(&generic?)).map_or(guess, |s| s).to_string()
}

fn shapes_file() -> Option<std::path::PathBuf> {
    crate::settings::data_dir().map(|d| d.join("menu-shapes.txt"))
}

fn read_shapes() -> HashMap<String, String> {
    let Some(text) = shapes_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return HashMap::new() };
    text.lines()
        .filter_map(|l| {
            // Before 4.0.20.0 a third field had the menu's width: menus are all as wide now.
            let mut p = l.split('\t');
            let (k, shape) = (p.next()?, p.next()?);
            shape.chars().all(|c| c == 'i' || c == '-').then(|| (k.to_string(), shape.to_string()))
        })
        .collect()
}

fn write_shapes(shapes: &HashMap<String, String>) {
    let Some(f) = shapes_file() else { return };
    let mut keys: Vec<&String> = shapes.keys().collect();
    keys.sort();
    let text: String = keys.into_iter().map(|k| format!("{k}\t{}\n", shapes[k])).collect();
    let _ = std::fs::write(f, text);
}

/// The shape of a list of rows: 'i' each row (a submenu is one), '-' each separator.
fn shape_of(rows: &[Row]) -> String {
    rows.iter().map(|r| if matches!(r, Row::Separator) { '-' } else { 'i' }).collect()
}


/// `label` with the item's name (`name`, or without its extension) taken out, so the row has the same key for each file.
fn nameless(label: &str, name: &str) -> String {
    let stem = std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = label.to_string();
    for n in [name, &stem] {
        if n.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(at) = out[from..].find(n).map(|i| i + from) {
            let end = at + n.len();
            // Whole words: a file called "a" isn't in "Scan".
            let inside = out[..at].chars().next_back().is_some_and(char::is_alphanumeric) || out[end..].chars().next().is_some_and(char::is_alphanumeric);
            if inside {
                from = end;
            } else {
                out.replace_range(at..end, "\u{1d}");
                from = at + 1;
            }
        }
    }
    out
}

/// The command id for a row's `key`; should its label have changed, the one row in the same submenu with its verb.
fn id_for(ids: &HashMap<String, u16>, key: &str) -> Option<u16> {
    if let Some(&id) = ids.get(key) {
        return Some(id);
    }
    let parts = |k: &str| {
        let (label, verb) = k.rsplit_once('\u{1f}')?;
        let sub = label.rfind('\u{1e}').map_or("", |i| &label[..i]);
        (!verb.is_empty()).then(|| (sub.to_string(), verb.to_string()))
    };
    let want = parts(key)?;
    let mut same = ids.iter().filter(|(k, _)| parts(k).as_ref() == Some(&want));
    let first = same.next()?;
    same.next().is_none().then_some(*first.1)
}

/// Rows and their ids from the shell's nodes; each item keyed by the labels of its submenus, its own (without the item's
/// name, `name`), and its verb.
fn rows(nodes: Vec<Node>, prefix: &str, name: &str, ids: &mut HashMap<String, u16>) -> Vec<Row> {
    nodes
        .into_iter()
        .map(|n| match n {
            Node::Separator => Row::Separator,
            Node::Item { id, verb, label, enabled, checked, icon } => {
                let key = format!("{prefix}{}\u{1f}{verb}", nameless(&label, name));
                ids.insert(key.clone(), id);
                Row::Item { key, label, enabled, checked, icon: icon.map(crate::shell_icons::give) }
            }
            Node::Sub { label, children } => {
                let children = rows(children, &format!("{prefix}{}\u{1e}", nameless(&label, name)), name, ids);
                Row::Sub { label, children }
            }
        })
        .collect()
}

fn entries(rows: &[Row], keys: &mut Vec<String>) -> Vec<Entry<Action>> {
    rows.iter()
        .map(|r| match r {
            Row::Separator => Entry::Separator,
            Row::Item { key, label, enabled, checked, icon } => {
                let action = Action::Shell(keys.len().min(u16::MAX as usize) as u16);
                keys.push(key.clone());
                Entry::Item(MenuItem { action, glyph: None, label: label.clone(), accel: None, check: checked.then_some(true), enabled: *enabled, current: false, tint: None, icon: icon.clone() })
            }
            Row::Sub { label, children } => Entry::Sub(None, label.clone(), entries(children, keys)),
        })
        .collect()
}

/// What the cached rows are filed under: the folder, and the kind of item (a file type, folder, drive, a mix),
/// since extensions add rows by both (Dropbox's only inside Dropbox, 7-Zip's for archives). And the kind alone, which the
/// spinner rows' shape is filed under. `files`: which of the items are files (the list knows; the disk isn't asked).
fn cache_key(target: &Target, files: &HashSet<PathBuf>) -> (String, String) {
    match target {
        Target::Background(f) => (format!("bg|{}", f.to_string_lossy().to_lowercase()), "bg".into()),
        Target::Items(paths, _) => {
            let parent = paths.first().and_then(|p| p.parent()).map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
            let mut kinds: Vec<String> = paths
                .iter()
                .map(|p| {
                    if p.parent().is_none() {
                        "<drive>".into()
                    } else if !files.contains(p) {
                        "<folder>".into()
                    } else {
                        p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
                    }
                })
                .collect();
            kinds.sort();
            kinds.dedup();
            let kind = format!("{}|{}", kinds.join(","), if paths.len() == 1 { "one" } else { "many" });
            (format!("{parent}|{kind}"), kind)
        }
    }
}

impl App {
    /// Shows one of the explorer's menus with Windows' rows for `target` at its end: from the cache now if this
    /// kind of item in this folder was asked before, else when they arrive.
    pub(super) fn show_menu_with_shell(&mut self, kind: MenuKind, own: Vec<Entry<Action>>, x: f32, y: f32, target: Target) {
        if !self.settings.shell_menu_items {
            self.show_menu(kind, own, x, y);
            return;
        }
        let extended = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let (files, name) = match &target {
            Target::Items(paths, _) => {
                let name = if paths.len() == 1 { crate::explorer::folder_name(&paths[0]) } else { String::new() };
                (self.explorer.files_among(paths).into_iter().collect(), name)
            }
            Target::Background(_) => Default::default(),
        };
        let s = &mut self.shell;
        s.req = shellmenu::next_request();
        s.name = name;
        let (key, kind_key) = cache_key(&target, &files);
        s.key = key;
        s.ids = None;
        s.pending = None;
        s.at = unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        };
        s.shown = s.cache.get(&s.key).cloned().unwrap_or_default();
        s.own = own.clone();
        // None cached for this folder: spinner rows in the shape this kind of item had (anywhere).
        s.loading = !s.cache.contains_key(&s.key);
        s.kind_key = kind_key;
        let entries = self.shell_entries();
        self.show_menu(kind.clone(), entries, x, y);
        self.shell.showing = Some((self.shell.req, kind));
        shellmenu::request(self.hwnd, self.shell.req, target, extended);
    }

    /// The open menu's entries: Looker's own, then the shell's rows after a separator.
    fn shell_entries(&mut self) -> Vec<Entry<Action>> {
        let s = &mut self.shell;
        let mut e = s.own.clone();
        s.keys.clear();
        if s.loading {
            let shape = shape_for(s.shapes.get_or_insert_with(read_shapes), &s.kind_key);
            if !shape.is_empty() {
                e.push(Entry::Separator);
                e.extend(shape.chars().map(|c| if c == '-' { Entry::Separator } else { Entry::Loading }));
            }
        } else if !s.shown.is_empty() {
            e.push(Entry::Separator);
            e.extend(entries(&s.shown, &mut s.keys));
        }
        e
    }

    /// The menu went: rows arriving now belong to no menu (a pick waiting for them still runs).
    pub(super) fn shell_menu_closed(&mut self) {
        self.shell.showing = None;
    }

    /// The shell's rows arrived (`WM_SHELL_MENU`).
    pub(super) fn on_shell_menu(&mut self, b: Built) {
        if b.req != self.shell.req {
            return;
        }
        let mut ids = HashMap::new();
        let fresh = rows(b.nodes, "", &self.shell.name, &mut ids);
        self.shell.cache.insert(self.shell.key.clone(), fresh.clone());
        self.shell.ids = Some(ids);
        if let Some(key) = self.shell.pending.take() {
            self.shell_run(&key);
            return;
        }
        let open = self.menu.as_ref().map(|(k, _)| k);
        let showing = self.shell.showing.as_ref().is_some_and(|(r, k)| *r == b.req && open == Some(k));
        let was_loading = std::mem::take(&mut self.shell.loading);
        // This kind of item's shape (and any file's), for the next one's spinner rows.
        let shape = shape_of(&fresh);
        let kind_key = self.shell.kind_key.clone();
        let shapes = self.shell.shapes.get_or_insert_with(read_shapes);
        let mut changed = false;
        for k in std::iter::once(kind_key.clone()).chain(generic_key(&kind_key)) {
            if shapes.get(&k) != Some(&shape) {
                shapes.insert(k, shape.clone());
                changed = true;
            }
        }
        if changed {
            write_shapes(shapes);
        }
        if !showing || (self.shell.shown == fresh && !was_loading) {
            return;
        }
        self.shell.shown = fresh;
        let entries = self.shell_entries();
        let entries = self.menu_rows(entries);
        let bounds = self.menu_bounds();
        let typed = self.menu_searchable() && !self.filter_menu_text().trim().is_empty();
        if let (Some(g), Some((_, m))) = (&self.gfx, self.menu.as_mut()) {
            m.regrow(g, entries, bounds);
            // What was typed found nothing until now.
            if typed && m.cursor.is_none() {
                m.cursor = m.first_pick();
            }
        }
        self.invalidate();
    }

    /// A shell row picked (`Action::Shell(i)`): run now, or as soon as its request's rows arrive.
    pub(super) fn shell_pick(&mut self, i: u16) {
        let Some(key) = self.shell.keys.get(i as usize).cloned() else { return };
        if self.shell.ids.is_some() {
            self.shell_run(&key);
        } else {
            self.shell.pending = Some(key);
        }
    }

    fn shell_run(&mut self, key: &str) {
        match self.shell.ids.as_ref().and_then(|m| id_for(m, key)) {
            Some(id) => shellmenu::invoke(self.hwnd, self.shell.req, id, self.shell.at),
            None => self.show_tab_toast("Windows doesn't offer that for this item", false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row kept from another file's menu runs this file's: its name in the label, or a label that's cut short.
    #[test]
    fn rows_are_the_same_for_each_file() {
        let menu = |name: &str, zip: &str| {
            let item = |id: u16, verb: &str, label: String| Node::Item { id, verb: verb.into(), label, enabled: true, checked: false, icon: None };
            let nodes = vec![
                item(3, "", "Scan".into()),
                Node::Sub { label: "7-Zip".into(), children: vec![item(4, "", format!("Add to \"{zip}\"")), item(5, "test", "Test".into()), item(6, "long", format!("Extract to {}\u{2026}", &name[..1]))] },
            ];
            let mut ids = HashMap::new();
            let r = rows(nodes, "", name, &mut ids);
            let mut keys = Vec::new();
            entries(&r, &mut keys);
            (keys, ids)
        };
        let (old, _) = menu("photo.jpg", "photo.zip");
        let (_, ids) = menu("a.jpg", "a.zip");
        assert_eq!(old.iter().map(|k| id_for(&ids, k)).collect::<Vec<_>>(), [Some(3), Some(4), Some(5), Some(6)]);
        assert_eq!(id_for(&ids, "Gone\u{1f}"), None);
        // The verb alone isn't enough in another submenu.
        assert_eq!(id_for(&ids, "Test it\u{1f}test"), None);
        assert_eq!(nameless("Add to \"a.7z\"", "a.jpg"), "Add to \"\u{1d}.7z\"");
        assert_eq!(nameless("Scan a", "a"), "Scan \u{1d}");
    }

    #[test]
    fn kinds_come_from_the_list() {
        let (f, d) = (PathBuf::from(r"C:\p\x.JPG"), PathBuf::from(r"C:\p\sub.dir"));
        let files: HashSet<PathBuf> = [f.clone()].into();
        let key = |p: &[&PathBuf]| cache_key(&Target::Items(p.iter().map(|p| p.to_path_buf()).collect(), Vec::new()), &files);
        assert_eq!(key(&[&f]), (r"c:\p|jpg|one".into(), "jpg|one".into()));
        assert_eq!(key(&[&f, &d]).1, "<folder>,jpg|many");
        assert_eq!(key(&[&PathBuf::from("C:\\")]).1, "<drive>|one");
        assert_eq!(cache_key(&Target::Background(PathBuf::from(r"C:\P")), &files), (r"bg|c:\p".into(), "bg".into()));
    }
}
