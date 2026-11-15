//! Windows' own right-click items in the explorer's menus (`crate::shellmenu` reads them on a thread of its own):
//! a row's menu, the list's and a sidebar folder's show Looker's items at once, and Windows' (Send to, New, Git,
//! Dropbox, 7-Zip...) join them at the end when they arrive, so nothing Looker's moves under the pointer
//! (merged into Looker's menu, in its style). The rows last shown for the same kind of item in the same
//! folder show straight away from a cache and are swapped for the fresh ones (usually the same) when they come; a
//! row picked before then runs once they do, matched by its labels and verb.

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
    /// Its cache key (`cache_key`).
    key: String,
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
                Entry::Item(MenuItem { action, glyph: None, label: label.clone(), accel: None, check: checked.then_some(true), enabled: *enabled, current: false, tint: None, icon: icon.clone() })
            }
            Row::Sub { label, children } => Entry::Sub(None, label.clone(), entries(children, keys)),
        })
        .collect()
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
        let extended = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let s = &mut self.shell;
        s.req += 1;
        s.key = cache_key(&target);
        s.ids = None;
        s.pending = None;
        s.at = unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        };
        s.shown = s.cache.get(&s.key).cloned().unwrap_or_default();
        s.own = own.clone();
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
        if !s.shown.is_empty() {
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
        if self.shell.showing.as_ref().is_none_or(|(r, k)| *r != b.req || open != Some(k)) || self.shell.shown == fresh {
            return;
        }
        self.shell.shown = fresh;
        let entries = self.shell_entries();
        let (w, h) = self.size_dip();
        if let (Some(g), Some((_, m))) = (&self.gfx, self.menu.as_mut()) {
            m.regrow(g, entries, rect(0.0, 0.0, w, h));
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
