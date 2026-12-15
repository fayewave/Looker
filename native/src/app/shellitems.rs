//! Windows' own right-click items in the explorer's menus (`crate::shellmenu` reads them on a thread of its own):
//! a row's menu, the list's and a sidebar folder's show Looker's items at once, and Windows' (Send to, New, Git,
//! Dropbox, 7-Zip...) join them at the end when they arrive, so nothing Looker's moves under the pointer
//! (merged into Looker's menu, in its style). The rows last shown for the same kind of item in the same
//! folder show straight away from a cache and are swapped for the fresh ones (usually the same) when they come; a
//! row picked before then runs once they do, matched by its labels and verb.
//!
//! Otherwise their room is kept from the start (the menu grew when they came): as many rows and
//! separators as Windows gave the same kind of item last time (anywhere), as wide, drawn as spinner rows
//! (`Entry::Loading`) that the real rows replace in place. Those shapes are saved (`menu-shapes.txt` in the data
//! folder) so the first menu after a launch is the right size too.

use std::collections::HashMap;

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
    /// Its cache key (`cache_key`), and its kind of item's (`kind_key`).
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
    /// Where the menu opened, on screen (some verbs place a window there).
    at: POINT,
    /// The rows last seen per cache key.
    cache: HashMap<String, Vec<Row>>,
    /// The open menu shows spinner rows for Windows' (none cached for this folder yet).
    loading: bool,
    /// Per kind of item (`kind_key`), the shape Windows' rows had last time ('i' a row, '-' a separator) and the
    /// whole menu's width; read from the data folder on first use.
    shapes: Option<HashMap<String, (String, f32)>>,
}

/// Before any is known: six rows, Looker's own width; for files more (Windows gives them many: "Edit with...",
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

/// The shape and width the spinner rows take for `kind_key`: its own, else any file's, else a guess.
fn shape_for(shapes: &HashMap<String, (String, f32)>, kind_key: &str) -> (String, f32) {
    if let Some(v) = shapes.get(kind_key) {
        return v.clone();
    }
    match generic_key(kind_key) {
        // As wide as the widest file menu of any type (so a type met for the first time doesn't widen).
        Some(g) => {
            let shape = shapes.get(&g).map_or(FILE_GUESS.to_string(), |v| v.0.clone());
            let width = shapes.iter().filter(|(k, _)| generic_key(k).as_deref() == Some(g.as_str())).map(|(_, v)| v.1).fold(0.0, f32::max);
            (shape, width)
        }
        None => (SHAPE_GUESS.to_string(), 0.0),
    }
}

fn shapes_file() -> Option<std::path::PathBuf> {
    crate::settings::data_dir().map(|d| d.join("menu-shapes.txt"))
}

fn read_shapes() -> HashMap<String, (String, f32)> {
    let Some(text) = shapes_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return HashMap::new() };
    text.lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            let (k, shape, w) = (p.next()?, p.next()?, p.next()?.parse().ok()?);
            shape.chars().all(|c| c == 'i' || c == '-').then(|| (k.to_string(), (shape.to_string(), w)))
        })
        .collect()
}

fn write_shapes(shapes: &HashMap<String, (String, f32)>) {
    let Some(f) = shapes_file() else { return };
    let mut keys: Vec<&String> = shapes.keys().collect();
    keys.sort();
    let text: String = keys.into_iter().map(|k| format!("{k}\t{}\t{:.0}\n", shapes[k].0, shapes[k].1)).collect();
    let _ = std::fs::write(f, text);
}

/// The shape of a list of rows: 'i' each row (a submenu is one), '-' each separator.
fn shape_of(rows: &[Row]) -> String {
    rows.iter().map(|r| if matches!(r, Row::Separator) { '-' } else { 'i' }).collect()
}


/// Rows and their ids from the shell's nodes; each item keyed by the labels of its submenus, its own, and its verb.
fn rows(nodes: Vec<Node>, prefix: &str, ids: &mut HashMap<String, u16>) -> Vec<Row> {
    nodes
        .into_iter()
        .map(|n| match n {
            Node::Separator => Row::Separator,
            Node::Item { id, verb, label, enabled, checked, icon } => {
                let key = format!("{prefix}{label}\u{1f}{verb}");
                ids.insert(key.clone(), id);
                Row::Item { key, label, enabled, checked, icon: icon.map(crate::shell_icons::give) }
            }
            Node::Sub { label, children } => {
                let children = rows(children, &format!("{prefix}{label}\u{1e}"), ids);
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
                Entry::Item(MenuItem { locked: false, action, glyph: None, label: label.clone(), accel: None, check: checked.then_some(true), enabled: *enabled, current: false, tint: None, icon: icon.clone() })
            }
            Row::Sub { label, children } => Entry::Sub(None, label.clone(), entries(children, keys)),
        })
        .collect()
}

/// The kind of item alone (`cache_key` without the folder): what the spinner rows' shape is filed under.
fn kind_key(target: &Target) -> String {
    match target {
        Target::Background(_) => "bg".into(),
        _ => cache_key(target).splitn(2, '|').nth(1).unwrap_or_default().to_string(),
    }
}

/// What the cached rows are filed under: the folder, and the kind of item (a file type, folder, drive, a mix),
/// since extensions add rows by both (Dropbox's only inside Dropbox, 7-Zip's for archives).
fn cache_key(target: &Target) -> String {
    match target {
        Target::Background(f) => format!("bg|{}", f.to_string_lossy().to_lowercase()),
        Target::Items(paths, _) => {
            let parent = paths.first().and_then(|p| p.parent()).map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
            let mut kinds: Vec<String> = paths
                .iter()
                .map(|p| {
                    if p.parent().is_none() {
                        "<drive>".into()
                    } else if p.is_dir() {
                        "<folder>".into()
                    } else {
                        p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
                    }
                })
                .collect();
            kinds.sort();
            kinds.dedup();
            format!("{parent}|{}|{}", kinds.join(","), if paths.len() == 1 { "one" } else { "many" })
        }
    }
}

impl App {
    /// Shows one of the explorer's menus with Windows' rows for `target` at its end: from the cache now if this
    /// kind of item in this folder was asked before, else when they arrive.
    pub(super) fn show_menu_with_shell(&mut self, kind: MenuKind, own: Vec<Entry<Action>>, x: f32, y: f32, target: Target) {
        // Windows' own items are Looker Pro's: free Looker shows its own only, as Pro does with Settings > Explorer's
        // switch off.
        if !crate::licence::pro() || !self.settings.shell_menu_items {
            self.show_menu(kind, own, x, y);
            return;
        }
        let extended = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let s = &mut self.shell;
        s.req += 1;
        s.key = cache_key(&target);
        let kind_key = kind_key(&target);
        s.ids = None;
        s.pending = None;
        s.at = unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        };
        s.shown = s.cache.get(&s.key).cloned().unwrap_or_default();
        s.own = own.clone();
        // None cached for this folder: spinner rows in the shape this kind of item had (anywhere), as wide.
        s.loading = !s.cache.contains_key(&s.key);
        s.kind_key = kind_key;
        let width = if s.loading { shape_for(s.shapes.get_or_insert_with(read_shapes), &s.kind_key).1 } else { 0.0 };
        let entries = self.shell_entries();
        self.show_menu(kind.clone(), entries, x, y);
        let (w, h) = self.size_dip();
        if let Some((_, m)) = self.menu.as_mut() {
            m.widen(width, rect(0.0, 0.0, w, h));
        }
        self.shell.showing = Some((self.shell.req, kind));
        shellmenu::request(self.hwnd, self.shell.req, target, extended);
    }

    /// The open menu's entries: Looker's own, then the shell's rows after a separator.
    fn shell_entries(&mut self) -> Vec<Entry<Action>> {
        let s = &mut self.shell;
        let mut e = s.own.clone();
        s.keys.clear();
        if s.loading {
            let shape = shape_for(s.shapes.get_or_insert_with(read_shapes), &s.kind_key).0;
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
        let fresh = rows(b.nodes, "", &mut ids);
        self.shell.cache.insert(self.shell.key.clone(), fresh.clone());
        self.shell.ids = Some(ids);
        if let Some(key) = self.shell.pending.take() {
            self.shell_run(&key);
            return;
        }
        let open = self.menu.as_ref().map(|(k, _)| k);
        let showing = self.shell.showing.as_ref().is_some_and(|(r, k)| *r == b.req && open == Some(k));
        let was_loading = std::mem::take(&mut self.shell.loading);
        // This kind of item's shape and the whole menu's width, for the next one's spinner rows.
        let shape = shape_of(&fresh);
        let mut all = self.shell.own.clone();
        if !fresh.is_empty() {
            all.push(Entry::Separator);
            all.extend(entries(&fresh, &mut Vec::new()));
        }
        if let Some(g) = &self.gfx {
            let width = ui::Menu::natural_width(g, &all);
            let kind_key = self.shell.kind_key.clone();
            let shapes = self.shell.shapes.get_or_insert_with(read_shapes);
            let mut changed = false;
            // The width only grows (it still popped wider): the widest this kind's menu has been,
            // anywhere (some folders add longer rows), and for any file the widest of every type's.
            for k in std::iter::once(kind_key.clone()).chain(generic_key(&kind_key)) {
                let width = shapes.get(&k).map_or(width, |v| v.1.max(width));
                if shapes.get(&k).is_none_or(|(s, w)| *s != shape || (w - width).abs() > 0.5) {
                    shapes.insert(k, (shape.clone(), width));
                    changed = true;
                }
            }
            if changed {
                write_shapes(shapes);
            }
        }
        if !showing || (self.shell.shown == fresh && !was_loading) {
            return;
        }
        self.shell.shown = fresh;
        let entries = self.shell_entries();
        let bounds = self.menu_bounds();
        if let (Some(g), Some((_, m))) = (&self.gfx, self.menu.as_mut()) {
            m.regrow(g, entries, bounds);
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
        if let Some(&id) = self.shell.ids.as_ref().and_then(|m| m.get(key)) {
            shellmenu::invoke(self.hwnd, self.shell.req, id, self.shell.at);
        }
    }
}
