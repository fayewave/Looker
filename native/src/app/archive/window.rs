//! An archive's own window (Looker Archive Viewer, what opens archives unless Default apps says otherwise): a Looker View window that shows one
//! archive and nothing else. A row of tools with their names, the way through its folders with the path and a search, the
//! folders down the left, and the list the viewer has (archive.rs). It straightens up to the same edges as every other
//! window: 12 in from the sides, 12 between rows, the bottoms on the status row.
//! The search finds names anywhere in the archive. The folders can be hidden and resized, kept in the settings
//! (`ArchiveSide`) apart from the viewer windows'.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::explorer_tree::Turn;
use super::super::explorer_view::{
    BAR_H, BAR_PAD, CRUMB_BOX_GROW, CRUMB_FOOT, DROP_W, FILTER_GAP, FILTER_MIN, FILTER_TEXT_X, FILTER_W, NAV, bar_surface, cmd_w, filter_glyph, filter_hint, filter_surface, plain_w,
};
use super::super::*;
use super::{COLS_H, ROW_BASE, natural, parent};
use crate::imaging::archive::Entry;
use crate::settings::TREE_WIDTHS;
use crate::textedit::TextEdit;
use crate::ui::TextField;

/// Round the window's parts.
const GAP: f32 = explorer::MARGIN;
/// How far in each folder is from the one it's in.
const INDENT: f32 = 16.0;
/// A window narrower than this has no room for the folders.
const TREE_FROM: f32 = 480.0;

#[derive(Clone, Copy, PartialEq)]
enum Do {
    Extract,
    ExtractTo,
    Add,
    Copy,
    Reveal,
    New,
    Folders,
}

const TOOLS: [(Do, u16, &str); 7] = [
    (Do::Extract, 0xF829, "Extract all"),
    (Do::ExtractTo, 0xE8DE, "Extract to\u{2026}"),
    (Do::Add, 0xE710, "Add"),
    (Do::Copy, 0xE8C8, "Copy"),
    (Do::Reveal, 0xEC50, "Reveal in Explorer"),
    (Do::New, 0xF012, "New archive"),
    (Do::Folders, 0xF81A, "Folders"),
];
/// How many of them are in the left bar; the rest are in the one by the search.
const LEFT: usize = 5;
/// Add's place in them: it has a drop-down.
pub(in crate::app) const ADD: u8 = 2;
/// Extract's name while something's selected.
const EXTRACT_PICKED: &str = "Extract selected";
/// The search's narrowest while the tools have their names: its hint still fits.
const FIND_MIN: f32 = 168.0;

/// Which tools have room for their names in a row `room` wide, and how wide the search is: it gives way first, then the
/// names by it go, then the others' but Extract's, then that. `named` and `bare`: each tool's width.
fn fit_tools(room: f32, named: &[f32; TOOLS.len()], bare: &[f32; TOOLS.len()]) -> ([bool; TOOLS.len()], f32) {
    const STAGES: [fn(usize) -> bool; 4] = [|_| true, |i| i < LEFT, |i| i == 0, |_| false];
    let mut best = ([false; TOOLS.len()], FILTER_MIN);
    for stage in STAGES {
        let on: [bool; TOOLS.len()] = std::array::from_fn(stage);
        // (2 between the tools in each of the two bars.)
        let tools = (0..TOOLS.len()).map(|i| if on[i] { named[i] } else { bare[i] }).sum::<f32>() + 2.0 * (TOOLS.len() - 2) as f32;
        let left = room - tools - 4.0 * BAR_PAD - 2.0 * FILTER_GAP;
        best = (on, left.clamp(FILTER_MIN, FILTER_W));
        if left >= FIND_MIN {
            break;
        }
    }
    best
}

/// A folder in the tree: its path ("" the archive itself), how far down it is, whether it has folders in it.
struct Branch {
    path: String,
    depth: usize,
    more: bool,
}

/// A folder of the tree opening or closing, as the explorer's sidebar does (explorer_tree.rs): its arrow turns over and the
/// rows under it are uncovered, or covered, from the top while those below slide.
struct Fold {
    turn: Turn,
    /// Closing: the rows under it, gone from `branches` already.
    ghosts: Vec<Branch>,
}

/// Where the tree's rows are while `under` of them, after row `at`, show only `tall` of their height: a row's top and its
/// bottom, from the first one's top.
#[derive(Clone, Copy)]
struct Covered {
    at: usize,
    under: usize,
    tall: f32,
}

impl Covered {
    fn row(c: Option<Covered>, i: usize, rh: f32) -> (f32, f32) {
        let top = i as f32 * rh;
        match c {
            Some(c) if i > c.at + c.under => {
                let top = top - c.under as f32 * rh + c.tall;
                (top, top + rh)
            }
            Some(c) if i > c.at => (top, (top + rh).min((c.at + 1) as f32 * rh + c.tall)),
            _ => (top, top + rh),
        }
    }
}

/// What an archive's own window keeps beside its list.
pub(super) struct Side {
    own: bool,
    field: TextField,
    focused: bool,
    /// What's searched for, in lower case; "" for no search.
    query: String,
    field_rect: D2D_RECT_F,
    /// Each folder's folders, in order.
    folders: HashMap<String, Vec<String>>,
    open: HashSet<String>,
    branches: Vec<Branch>,
    fold: Option<Fold>,
    /// The folder that was showing when the tree was last laid out: another one is opened down to and scrolled to.
    shown: Option<String>,
    pub tree_scroll: f32,
    pub tree_glide: Option<crate::motion::Glide>,
    /// How many steps of the path its ellipsis stands for.
    pub folded: usize,
    /// Which tools show their names, as last laid out.
    named: [bool; TOOLS.len()],
    /// The tree's edge held: where, from it.
    grip: Option<f32>,
    /// The file's time when it was read.
    pub stamp: Arc<AtomicU64>,
}

impl Side {
    pub fn new(own: bool) -> Side {
        Side {
            own,
            field: TextField::new(TextEdit::new("")),
            focused: false,
            query: String::new(),
            field_rect: D2D_RECT_F::default(),
            folders: HashMap::new(),
            open: [String::new()].into(),
            branches: Vec::new(),
            fold: None,
            shown: None,
            tree_scroll: 0.0,
            tree_glide: None,
            folded: 0,
            named: [true; TOOLS.len()],
            grip: None,
            stamp: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn search(&mut self, text: &str) {
        self.query = text.trim().to_lowercase();
    }

    /// The list goes to a folder: nothing's searched for any more.
    pub fn stop_search(&mut self) {
        if !self.query.is_empty() {
            self.query.clear();
            self.field.edit.clear();
        }
        self.focused = false;
    }

    /// The archive's folders, from its listing.
    pub fn load(&mut self, entries: &[Entry]) {
        self.folders.clear();
        for e in entries.iter().filter(|e| e.dir) {
            self.folders.entry(parent(&e.path).to_string()).or_default().push(e.path.clone());
        }
        for f in self.folders.values_mut() {
            f.sort_by(|a, b| natural(a, b));
        }
        let folders = &self.folders;
        self.open.retain(|p| p.is_empty() || folders.contains_key(p));
        self.shown = None;
        self.fold = None;
        self.lay_out();
        // Their names for the Type column, before the list asks for each as it draws.
        let keys: HashSet<String> = entries.iter().map(super::type_key).collect();
        crate::shellverbs::warm_type_names(keys.into_iter().collect());
    }

    /// The folders in sight, down through the open ones.
    fn lay_out(&mut self) {
        let mut out = Vec::new();
        let mut next = vec![(String::new(), 0)];
        while let Some((path, depth)) = next.pop() {
            let inside = self.folders.get(&path);
            if self.open.contains(&path) {
                next.extend(inside.into_iter().flatten().rev().map(|p| (p.clone(), depth + 1)));
            }
            out.push(Branch { more: inside.is_some(), path, depth });
        }
        self.branches = out;
    }

    pub fn rows(&self) -> usize {
        self.branches.len()
    }

    pub fn branch(&self, i: usize) -> Option<String> {
        self.branches.get(i).map(|b| b.path.clone())
    }

    pub fn toggle(&mut self, i: usize) {
        let Some(path) = self.branch(i) else { return };
        let closing = self.open.remove(&path);
        let ghosts = if closing { self.branches.drain(i + 1..=i + self.under(i)).collect() } else { Vec::new() };
        if !closing {
            self.open.insert(path.clone());
        }
        self.lay_out();
        self.fold = Some(Fold { turn: Turn::new(path, closing), ghosts });
    }

    /// How many of the rows right after row `i` are in its folder.
    fn under(&self, i: usize) -> usize {
        self.branches[i + 1..].iter().take_while(|b| b.depth > self.branches[i].depth).count()
    }

    /// `dir` is showing: the folders above it open. Its row, when that's news.
    pub fn show(&mut self, dir: &str) -> Option<usize> {
        if self.shown.as_deref() == Some(dir) {
            return None;
        }
        let first = self.shown.replace(dir.to_string()).is_none();
        if !dir.is_empty() {
            // The outermost that was closed: what's under it is uncovered together.
            let mut shut = None;
            for p in super::above(dir).chain([""]) {
                if self.open.insert(p.to_string()) {
                    shut = Some(p.to_string());
                }
            }
            self.lay_out();
            if let Some(p) = shut.filter(|_| !first) {
                self.fold = Some(Fold { turn: Turn::new(p, false), ghosts: Vec::new() });
            }
        }
        self.branches.iter().position(|b| b.path == dir)
    }

    #[cfg(test)]
    pub fn paths(&self) -> Vec<&str> {
        self.branches.iter().map(|b| b.path.as_str()).collect()
    }
}

/// How far the folders' rows are inside their panel: its corners less theirs, so the two curves run together.
const PANEL_PAD: f32 = ui::R_SURFACE - ui::R_SMALL;

/// Where the window's parts are.
struct Parts {
    nav: D2D_RECT_F,
    bar: D2D_RECT_F,
    /// The folders' panel: their rows are `PANEL_PAD` inside it.
    tree: Option<D2D_RECT_F>,
    list: D2D_RECT_F,
}

impl App {
    fn archive_parts(&self) -> Parts {
        let (w, _) = self.size_dip();
        let (left, right) = (GAP, (w - GAP).max(GAP + 1.0));
        // Right under the title bar, whose own row is mostly empty: a margin there too left a hole over the path. (The
        // crumbs' highlight reaches over their row.)
        let nav = rect(left, TITLE_H + CRUMB_BOX_GROW, right - left, NAV);
        let bar = rect(left, nav.bottom + CRUMB_FOOT, right - left, BAR_H);
        let body = D2D_RECT_F { left, top: bar.bottom + GAP, right, bottom: self.cards_bottom().max(bar.bottom + GAP + 1.0) };
        let tree = (self.settings.archive.tree && self.archive_tree_fits(right - left)).then(|| {
            let wide = self.settings.archive.tree_width.clamp(TREE_WIDTHS.0, TREE_WIDTHS.1).min((right - left) / 2.0).round();
            D2D_RECT_F { right: left + wide, ..body }
        });
        let list = D2D_RECT_F { left: tree.map_or(left, |t| t.right + GAP), ..body };
        Parts { nav, bar, tree, list }
    }

    pub(super) fn archive_window_geom(&self) -> super::Geom {
        self.archive_list_geom(self.archive_parts().list, 0.0, 0.0, false)
    }

    /// Whether the folders can show: the window is wide enough, and the archive isn't one that's locked or can't be read.
    fn archive_tree_fits(&self, wide: f32) -> bool {
        wide >= TREE_FROM && !self.archive.as_ref().is_some_and(|a| matches!(a.entries, Some(Err(_))))
    }

    /// The folders' rows, and how tall each is.
    pub(super) fn archive_tree_rect(&self) -> Option<(D2D_RECT_F, f32)> {
        let r = self.archive_parts().tree?;
        let r = D2D_RECT_F { left: r.left + PANEL_PAD, top: r.top + PANEL_PAD, right: r.right - PANEL_PAD, bottom: (r.bottom - PANEL_PAD).max(r.top + PANEL_PAD + 1.0) };
        Some((r, crate::gfx::row(ROW_BASE + 2.0)))
    }

    /// Everything round the list.
    pub(super) fn draw_archive_window(&mut self, g: &Gfx) {
        let p = self.archive_parts();
        self.draw_archive_nav(g, p.nav);
        self.draw_archive_bar(g, &p);
        self.draw_archive_tree(g);
    }

    /// The top row, the explorer's: Back, Forward, Up, Refresh and History, then where in the archive this is; a partly
    /// locked one's button at the end.
    fn draw_archive_nav(&mut self, g: &Gfx, r: D2D_RECT_F) {
        let Some(a) = self.archive.as_ref() else { return };
        let searching = a.searching();
        let (back, fwd, up) = (!a.back.is_empty() || searching, !a.forward.is_empty() && !searching, !a.dir.is_empty());
        let history = !a.back.is_empty() || !a.forward.is_empty();
        let locked = !a.shut() && a.locks(None).0 > 0;
        let mut x = r.left;
        for (id, glyph, on) in [(Hit::ArchiveBack, 0xE72Bu16, back), (Hit::ArchiveForward, 0xE72A, fwd), (Hit::ArchiveUp, 0xE74A, up), (Hit::ArchiveRefresh, 0xE72C, true)] {
            self.nav_button(g, rect(x, r.top, NAV, NAV), id, glyph, on, false);
            x += NAV + 2.0;
        }
        let open = matches!(self.menu, Some((menus::MenuKind::ArchiveHistory, _)));
        self.history_button(g, rect(x, r.top, 20.0, NAV), Hit::ArchiveHistory, history, open);
        let mut path = D2D_RECT_F { left: x + 26.0, ..r };
        if locked {
            let w = self.archive_unlock_w(g);
            if path.right - path.left > w + 120.0 {
                let u = D2D_RECT_F { left: path.right - w, ..path };
                self.draw_archive_unlock(g, u);
                path.right = u.left - 8.0;
            }
        }
        self.draw_archive_crumbs(g, path);
    }

    /// The row under it, the explorer's command row: what can be done with the archive in a bar, what the window has in
    /// another by the search.
    fn draw_archive_bar(&mut self, g: &Gfx, p: &Parts) {
        let adding = matches!(self.menu, Some((menus::MenuKind::ArchiveAdd, _)));
        let picked = self.archive.as_ref().is_some_and(|a| !a.selected.is_empty());
        let r = p.bar;
        let mut named: [f32; TOOLS.len()] = std::array::from_fn(|i| match TOOLS[i] {
            (Do::Add, glyph, label) => cmd_w(g, glyph, label),
            (_, glyph, label) => plain_w(g, glyph, label),
        });
        let bare: [f32; TOOLS.len()] = std::array::from_fn(|i| if TOOLS[i].0 == Do::Add { DROP_W } else { NAV });
        // Extract fits the name it has, easing from one to the other. (Which tools have names goes by its longer one, or a
        // click in the list could take them away.)
        let (short, long) = (named[0], plain_w(g, TOOLS[0].1, EXTRACT_PICKED));
        named[0] = long;
        let (names, find_w) = fit_tools(r.right - r.left, &named, &bare);
        let k = self.fades.get(Hit::ArchiveTools, picked);
        named[0] = g.snap(short + (long - short) * k);
        if let Some(a) = self.archive.as_mut() {
            a.side.named = names;
        }
        let width = |i: usize| if names[i] { named[i] } else { bare[i] };
        let wide_of = |of: std::ops::Range<usize>| 2.0 * BAR_PAD - 2.0 + of.map(|i| width(i) + 2.0).sum::<f32>();
        let find = D2D_RECT_F { left: r.right - find_w, ..r };
        let left = D2D_RECT_F { right: r.left + wide_of(0..LEFT), ..r };
        let right = D2D_RECT_F { left: find.left - FILTER_GAP - wide_of(LEFT..TOOLS.len()), right: find.left - FILTER_GAP, ..r };
        for (bar, of) in [(left, 0..LEFT), (right, LEFT..TOOLS.len())] {
            // (A window too narrow for both has the first.)
            if bar.left < left.left || of.start > 0 && bar.left < left.right {
                continue;
            }
            bar_surface(g, bar);
            let mut x = bar.left + BAR_PAD;
            for i in of {
                let (what, glyph, label) = TOOLS[i];
                let (b, id) = (rect(x, bar.top + BAR_PAD, width(i), NAV), Hit::ArchiveTool(i as u8));
                x += width(i) + 2.0;
                let on = self.archive_tool_on(what);
                let label = if what == Do::Extract && picked { EXTRACT_PICKED } else { label };
                let kind = match what {
                    Do::Extract => ui::Kind::Accent,
                    Do::Folders => ui::Kind::Toggle(p.tree.is_some()),
                    _ => ui::Kind::Subtle,
                };
                // (Not lit: a toggle that's off is as the others.)
                let kind = if kind == ui::Kind::Toggle(false) { ui::Kind::Subtle } else { kind };
                match what {
                    Do::Add => {
                        self.drop_button(g, b, id, glyph, if names[i] { label } else { "" }, on, adding);
                    }
                    _ if names[i] => self.named_button(g, b, id, glyph, label, on, kind),
                    _ => {
                        self.hits.add(id, b);
                        let st = self.state(id, on);
                        let fg = ui::bar_button(g, b, kind, &st);
                        g.text(&[glyph], &g.fonts.body_icons, b, fg, Align::Center);
                    }
                }
            }
        }
        self.draw_archive_find(g, find);
    }

    /// Whether a tool has anything to do now.
    fn archive_tool_on(&mut self, what: Do) -> bool {
        let idle = self.extracting.is_none();
        let add = what == Do::Add && idle && self.archive_can_add(false) == Some(Ok(()));
        let Some(a) = self.archive.as_ref() else { return false };
        let ready = a.list().is_some_and(|l| !l.is_empty()) && idle;
        match what {
            Do::Extract | Do::ExtractTo => ready,
            Do::Copy => ready && !a.selected.is_empty(),
            Do::Add => add,
            // (Off while there's nothing it could show: an archive that's locked or can't be read, a narrow window.)
            Do::Folders => {
                let r = self.archive_parts().bar;
                self.archive_tree_fits(r.right - r.left)
            }
            _ => true,
        }
    }

    /// The search, the explorer's box at the end of that row.
    fn draw_archive_find(&mut self, g: &Gfx, r: D2D_RECT_F) {
        let t = theme::t();
        let focused = self.archive_find_focused();
        self.hits.add(Hit::ArchiveFind, r);
        let filled = self.archive_find_filled();
        let text = D2D_RECT_F { left: r.left + FILTER_TEXT_X, top: r.top + BAR_PAD, right: r.right - BAR_PAD, bottom: r.bottom - BAR_PAD };
        let clear = filled.then(|| {
            let c = TextField::clear_rect(text);
            self.hits.add(Hit::ArchiveFindClear, c);
            (c, self.state(Hit::ArchiveFindClear, true))
        });
        let hover = self.state(Hit::ArchiveFind, true).hover;
        let lit = self.fades.get(Hit::ArchiveFind, focused);
        let active = self.fades.get(Hit::ArchiveFindClear, filled && !focused);
        filter_surface(g, r, hover, lit, active);
        filter_glyph(g, r);
        let Some(a) = self.archive.as_mut() else { return };
        a.side.field_rect = text;
        if !filled && !focused {
            let room = text.right - text.left - 12.0;
            let hint = ["Search this archive", "Search"].into_iter().find(|h| g.measure(&wide(h), &g.fonts.body) <= room);
            filter_hint(g, r, room, hint.unwrap_or_default());
            return;
        }
        let caret = a.side.field.draw_text(g, text, t, focused, clear);
        if focused {
            self.caret_rect = caret;
        }
    }

    fn draw_archive_tree(&mut self, g: &Gfx) {
        let (Some(panel), Some((r, rh))) = (self.archive_parts().tree, self.archive_tree_rect()) else { return };
        let t = theme::t();
        // (Before the archive is read too, so it doesn't pop in.)
        g.fill_round(panel, ui::R_SURFACE, ui::field_fill(t, 0.0));
        let view = r.bottom - r.top;
        let Some(a) = self.archive.as_mut() else { return };
        if a.list().is_none() {
            return;
        }
        // Another folder showing: opened down to, and its row brought into sight.
        let dir = a.dir.clone();
        if let Some(i) = a.side.show(&dir) {
            let y = i as f32 * rh;
            a.side.tree_glide = None;
            let to = a.side.tree_scroll.min(y).max(y + rh - view);
            // (Not while the rows jump to another place.)
            if to != a.side.tree_scroll {
                a.side.fold = None;
            }
            a.side.tree_scroll = to;
        }
        let gliding = crate::motion::glide_step(&mut a.side.tree_glide, &mut a.side.tree_scroll);
        // The folder opening or closing: a closing one's rows are still drawn, to be covered.
        let fold = a.side.fold.take().and_then(|f| f.turn.shown().map(|k| (f, k)));
        let covered = fold.as_ref().and_then(|(f, k)| {
            let at = a.side.branches.iter().position(|b| b.path == f.turn.key)?;
            let under = if f.turn.closing() { f.ghosts.len() } else { a.side.under(at) };
            Some(Covered { at, under, tall: g.snap(under as f32 * rh * k) })
        });
        let ghosts = fold.as_ref().filter(|_| covered.is_some()).map_or(0, |(f, _)| f.ghosts.len());
        let rows = a.side.branches.len() + ghosts;
        let total = if rows == 0 { 0.0 } else { Covered::row(covered, rows - 1, rh).1 };
        // (An opening one's whole height at once, or the scroll to a row in it would be cut short.)
        let max = (if ghosts > 0 { total } else { rows as f32 * rh } - view).max(0.0);
        a.side.tree_scroll = a.side.tree_scroll.clamp(0.0, max);
        let (scroll, searching, name) = (a.side.tree_scroll, a.searching(), file_name(&a.path));
        let icon = super::super::explorer_view::file_icon_of(&a.path, true);
        if gliding || fold.is_some() {
            self.invalidate();
        }
        let rows_right = r.right - if max > 0.0 { ui::SCROLL_W + 4.0 } else { 0.0 };
        self.hits.add(Hit::ArchiveTree, panel);
        let drop = self.explorer.row_drag.as_ref().filter(|d| d.active).map(|d| d.into.clone());
        g.push_vfade_layer(r, scroll.min(super::super::textview::FADE_TOP), (max - scroll).clamp(0.0, super::super::textview::FADE_BOTTOM));
        g.push_clip(r);
        let first = (scroll / rh).floor() as usize;
        for v in first..rows {
            let (top, bottom) = Covered::row(covered, v, rh);
            if top >= scroll + view {
                break;
            }
            let row_top = g.snap(r.top + top - scroll);
            let row = D2D_RECT_F { left: r.left, right: rows_right, top: row_top, bottom: row_top + rh };
            let cut = bottom < top + rh;
            let seen = D2D_RECT_F { top: row.top.max(r.top), bottom: (row.top + bottom - top).min(r.bottom), ..row };
            if seen.bottom <= seen.top {
                continue;
            }
            // (A closing folder's rows take no hover or press: they have no place among `branches`.)
            let ghost = covered.filter(|c| ghosts > 0 && v > c.at).map(|c| v - c.at - 1);
            let real = match ghost {
                Some(n) if n < ghosts => None,
                Some(_) => Some(v - ghosts),
                None => Some(v),
            };
            let Some(side) = self.archive.as_ref().map(|a| &a.side) else { break };
            let branch = match real {
                Some(i) => side.branches.get(i),
                None => fold.as_ref().zip(ghost).and_then(|((f, _), n)| f.ghosts.get(n)),
            };
            let Some((path, depth, more, open)) = branch.map(|b| (b.path.clone(), b.depth, b.more, side.open.contains(&b.path))) else { break };
            let id = real.map(|i| Hit::ArchiveBranch(i as u32));
            let current = path == dir && !searching;
            if let Some(id) = id {
                self.hits.add(id, seen);
                self.a11y_mark(id, super::super::a11y::Mark::Selected(current));
            }
            if cut {
                g.push_clip(D2D_RECT_F { top: row.top, ..seen });
            }
            let chevron = rect(row.left + 4.0 + depth as f32 * INDENT, row.top, 16.0, rh);
            let arrow = real.filter(|_| more).map(|i| Hit::ArchiveChevron(i as u32));
            let on_chevron = arrow.is_some() && self.hover == arrow;
            let hover = id.map_or(0.0, |id| self.fades.hover(id, drop.is_none() && (on_chevron || self.hover == Some(id))));
            // (A row's own inset, so two picked ones don't touch.)
            let pill = D2D_RECT_F { top: row.top + 1.0, bottom: row.bottom - 1.0, ..row };
            let target = id.is_some() && self.hover == id && drop.as_ref().is_some_and(|d| d.as_deref() == Some(path.as_str()));
            if current || target {
                g.fill_round(pill, ui::R_SMALL, if target { rgb(t.selected) } else { ui::selected_fill(1.0, hover) });
            } else if hover > 0.0 {
                g.fill_round(pill, ui::R_SMALL, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..ui::hover_tint() });
            }
            if id.is_some() && self.pressed == id && self.hover == self.pressed {
                g.fill_round(pill, ui::R_SMALL, ui::pressed_fill());
            }
            if target {
                ui::stroke(g, pill, ui::R_SMALL, rgb(t.accent));
            }
            if more {
                // (Out to the row's edge, as the explorer's sidebar.)
                if let Some(arrow) = arrow {
                    self.hits.add(arrow, D2D_RECT_F { right: chevron.right + 1.0, ..seen });
                }
                let ink = rgb(if on_chevron { t.text } else { t.placeholder });
                match fold.as_ref().filter(|(f, _)| f.turn.key == path) {
                    Some((_, k)) => {
                        let (cx, cy) = ((chevron.left + chevron.right) / 2.0, (chevron.top + chevron.bottom) / 2.0);
                        g.turned(90.0 * k, cx, cy, || g.text(&[0xE76C], &g.fonts.small_icons, chevron, ink, Align::Center));
                    }
                    None => g.text(&[if open { 0xE70D } else { 0xE76C }], &g.fonts.small_icons, chevron, ink, Align::Center),
                }
            }
            let ib = rect(chevron.right + 3.0, row.top + (rh - 18.0) / 2.0, 20.0, 18.0);
            let kind = if path.is_empty() { &icon } else { &crate::shell_icons::Kind::Folder };
            super::super::explorer_view::shell_icon(g, kind, ib, 1.0, None);
            let label = if path.is_empty() { name.as_str() } else { path.rsplit('/').next().unwrap_or("") };
            g.text(&wide(label), &g.fonts.body, D2D_RECT_F { left: ib.right + 6.0, right: row.right - 6.0, ..row }, rgb(if current { ui::picked_ink(t.text) } else { t.text }), Align::Left);
            if cut {
                g.pop_clip();
            }
        }
        // It goes on until it has settled.
        if let Some(a) = self.archive.as_mut() {
            a.side.fold = fold.map(|(f, _)| f);
        }
        g.pop_clip();
        g.pop_layer();
        self.draw_archive_scrollbar(g, true, D2D_RECT_F { left: r.right - ui::SCROLL_W, ..r }, total, scroll);
        // Its edge, in the gap beside the list.
        let edge = D2D_RECT_F { left: panel.right, right: panel.right + GAP, ..panel };
        self.hits.add(Hit::ArchiveTreeGrip, edge);
        let held = self.archive.as_ref().is_some_and(|a| a.side.grip.is_some());
        let k = self.fades.hover(Hit::ArchiveTreeGrip, held || self.hover == Some(Hit::ArchiveTreeGrip));
        ui::grip_line(g, rect(panel.right + GAP / 2.0 - 1.0, panel.top + COLS_H / 2.0, 2.0, (panel.bottom - panel.top - COLS_H).max(0.0)), k, held);
    }

    // --- What its parts do -------------------------------------------------------------------------------------

    /// A tool's tooltip and name for screen readers.
    pub(in crate::app) fn archive_tool_name(&self, i: u8) -> &'static str {
        match TOOLS.get(i as usize) {
            Some((Do::Extract, ..)) if self.archive.as_ref().is_some_and(|a| !a.selected.is_empty()) => EXTRACT_PICKED,
            Some(t) => t.2,
            None => "",
        }
    }

    /// Whether tool `i` shows without its name (it has a tooltip then).
    pub(in crate::app) fn archive_tool_bare(&self, i: u8) -> bool {
        !self.archive.as_ref().and_then(|a| a.side.named.get(i as usize)).is_some_and(|&on| on)
    }

    pub(in crate::app) fn archive_tool(&mut self, i: u8) {
        // (Add says why it can't.)
        let Some(&(what, ..)) = TOOLS.get(i as usize) else { return };
        if what != Do::Add && !self.archive_tool_on(what) {
            return;
        }
        match what {
            Do::Extract => self.archive_extract_beside(),
            Do::ExtractTo => self.archive_extract_to(),
            Do::Copy => self.archive_copy(),
            Do::Reveal => self.reveal(),
            Do::Add => self.archive_add_menu(Hit::ArchiveTool(i)),
            Do::New => self.new_archive(None),
            Do::Folders => {
                self.settings.archive.tree = !self.settings.archive.tree;
                settings::save(&self.settings);
                self.invalidate();
            }
        }
    }

    // --- The path's menus --------------------------------------------------------------------------------------

    /// Shows a menu of folders in the archive under `button`, the one at `at` marked; or closes it, when it's up.
    fn archive_folder_menu(&mut self, kind: menus::MenuKind, button: Hit, folders: &[String], at: Option<usize>, pick: fn(usize) -> menus::Action) {
        let up = self.menu.as_ref().is_some_and(|m| m.0 == kind);
        self.close_menu();
        let (Some(r), Some(a)) = (self.hits.rect_of(button), self.archive.as_ref()) else { return };
        if up || folders.is_empty() {
            return;
        }
        let top = super::file_name(&a.path);
        let rows = folders.iter().enumerate().map(|(i, p)| {
            // (The archive itself has no folder's icon.)
            let (icon, glyph, name) = if p.is_empty() { (None, 0xF012, top.as_str()) } else { (Some(crate::shell_icons::Kind::Folder), 0xE8B7, super::file_part(p)) };
            ui::Entry::Item(ui::MenuItem { icon, tint: None, action: pick(i), glyph: Some(glyph), label: name.into(), accel: None, check: None, enabled: true, current: at == Some(i) })
        });
        self.show_menu_below(kind, rows.collect(), r);
    }

    /// The folders visited, oldest first, and which of them is showing.
    fn archive_trail(&self) -> (Vec<String>, usize) {
        let Some(a) = self.archive.as_ref() else { return Default::default() };
        let trail = a.back.iter().chain([&a.dir]).chain(a.forward.iter().rev()).cloned().collect();
        (trail, a.back.len())
    }

    pub(in crate::app) fn archive_history_menu(&mut self) {
        let (trail, at) = self.archive_trail();
        if trail.len() > 1 {
            self.archive_folder_menu(menus::MenuKind::ArchiveHistory, Hit::ArchiveHistory, &trail, Some(at), menus::Action::HistoryJump);
        }
    }

    pub(in crate::app) fn archive_history_jump(&mut self, i: usize) {
        let (mut trail, at) = self.archive_trail();
        let Some(a) = self.archive.as_mut().filter(|_| i < trail.len() && i != at) else { return };
        a.forward = trail.split_off(i + 1);
        a.forward.reverse();
        let dir = trail.pop().unwrap_or_default();
        a.back = trail;
        a.show_dir(dir);
        self.invalidate();
    }

    /// The path's ellipsis: the folders it stands for.
    pub(in crate::app) fn archive_crumb_more(&mut self) {
        let Some(a) = self.archive.as_ref() else { return };
        let hidden: Vec<String> = super::steps(&a.dir).take(a.side.folded).collect();
        self.archive_folder_menu(menus::MenuKind::ArchiveCrumbs(Hit::ArchiveCrumbMore, hidden.clone()), Hit::ArchiveCrumbMore, &hidden, None, menus::Action::Crumb);
    }

    /// The chevron after step `i` of the path: the folders in that one.
    pub(in crate::app) fn archive_crumb_chevron(&mut self, i: u32) {
        let Some(a) = self.archive.as_ref() else { return };
        let path: Vec<String> = super::steps(&a.dir).skip(i as usize).take(2).collect();
        let (Some(of), next) = (path.first(), path.get(1)) else { return };
        let inside = a.side.folders.get(of).cloned().unwrap_or_default();
        let at = inside.iter().position(|p| Some(p) == next);
        self.archive_folder_menu(menus::MenuKind::ArchiveCrumbs(Hit::ArchiveCrumbChevron(i), inside.clone()), Hit::ArchiveCrumbChevron(i), &inside, at, menus::Action::Crumb);
    }

    /// A folder picked from one of those.
    pub(in crate::app) fn archive_go(&mut self, dir: String) {
        if let Some(a) = self.archive.as_mut() {
            a.go(dir);
            self.invalidate();
        }
    }

    pub(in crate::app) fn archive_branch_click(&mut self, i: usize) {
        let Some(a) = self.archive.as_mut() else { return };
        let Some(path) = a.side.branch(i) else { return };
        a.focused = true;
        a.go(path);
        self.invalidate();
    }

    pub(in crate::app) fn archive_branch_toggle(&mut self, i: usize) {
        if let Some(a) = self.archive.as_mut() {
            a.side.toggle(i);
            self.invalidate();
        }
    }

    pub(in crate::app) fn archive_tree_wheel(&mut self, delta: f32) {
        let Some((r, rh)) = self.archive_tree_rect() else { return };
        let Some(a) = self.archive.as_mut() else { return };
        let max = (a.side.rows() as f32 * rh - (r.bottom - r.top)).max(0.0);
        crate::motion::glide_by(&mut a.side.tree_glide, &mut a.side.tree_scroll, -delta / 120.0 * rh * explorer::WHEEL_ITEMS, max);
        self.invalidate();
    }

    pub(in crate::app) fn archive_tree_grip_press(&mut self, x: f32) {
        let Some(r) = self.archive_parts().tree else { return };
        if let Some(a) = self.archive.as_mut() {
            a.side.grip = Some(x - r.right);
        }
    }

    pub(super) fn archive_tree_grip_drag(&mut self, x: f32) -> bool {
        let Some(from) = self.archive.as_ref().and_then(|a| a.side.grip) else { return false };
        let p = self.archive_parts();
        self.settings.archive.tree_width = (x - from - p.bar.left).clamp(TREE_WIDTHS.0, TREE_WIDTHS.1).min((p.bar.right - p.bar.left) / 2.0).round();
        self.invalidate();
        true
    }

    pub(super) fn archive_tree_grip_release(&mut self) {
        if self.archive.as_mut().is_some_and(|a| a.side.grip.take().is_some()) {
            settings::save(&self.settings);
            self.invalidate();
        }
    }

    /// A double-click on its edge: as wide as it comes.
    pub(in crate::app) fn archive_tree_grip_reset(&mut self) {
        self.settings.archive.tree_width = settings::TREE_WIDTH;
        settings::save(&self.settings);
        self.invalidate();
    }

    // --- The search --------------------------------------------------------------------------------------------

    pub(in crate::app) fn archive_find_focused(&self) -> bool {
        self.archive_only && !self.page_open() && self.archive.as_ref().is_some_and(|a| a.side.own && a.side.focused)
    }

    pub(in crate::app) fn archive_find_field(&mut self) -> Option<&mut TextField> {
        self.archive.as_mut().map(|a| &mut a.side.field)
    }

    pub(in crate::app) fn archive_find_rect(&self) -> Option<D2D_RECT_F> {
        self.archive.as_ref().map(|a| a.side.field_rect)
    }

    /// Whether the search has anything in it, so its clear button shows.
    pub(in crate::app) fn archive_find_filled(&self) -> bool {
        self.archive.as_ref().is_some_and(|a| !a.side.field.edit.units().is_empty())
    }

    pub(in crate::app) fn archive_find_text(&self) -> String {
        self.archive.as_ref().map(|a| a.side.field.edit.text()).unwrap_or_default()
    }

    /// The keys to the search, or back to the list.
    pub(super) fn archive_find_focus(&mut self, on: bool) {
        let Some(a) = self.archive.as_mut().filter(|a| a.side.focused != on) else { return };
        a.side.focused = on;
        if on {
            a.side.field.edit.select_all();
        } else {
            a.focused = true;
            self.caret_rect = None;
        }
        self.keys_back();
        self.invalidate();
    }

    pub(in crate::app) fn archive_find_press(&mut self, h: Option<Hit>, x: f32, double: bool) {
        match h {
            Some(Hit::ArchiveFind) => {
                self.archive_find_focus(true);
                self.field_press(x, double);
            }
            Some(Hit::ArchiveFindClear) => {}
            _ => self.archive_find_focus(false),
        }
    }

    pub(in crate::app) fn archive_find_changed(&mut self) {
        let Some(a) = self.archive.as_mut() else { return };
        let was = a.side.query.clone();
        let text = a.side.field.edit.text();
        a.side.search(&text);
        if a.side.query == was {
            return;
        }
        a.selected.clear();
        a.anchor = None;
        a.pending = None;
        (a.scroll, a.glide) = (0.0, None);
        a.fill();
        self.invalidate();
    }

    /// Empties it; the list is the folder's again.
    pub(in crate::app) fn archive_find_clear(&mut self) {
        if let Some(a) = self.archive.as_mut() {
            a.side.field.edit.clear();
        }
        self.archive_find_changed();
        self.restart_caret();
    }

    pub(in crate::app) fn archive_find_char(&mut self, unit: u16) {
        if unit < 32 || unit == 127 {
            return;
        }
        if let Some(a) = self.archive.as_mut() {
            a.side.field.edit.type_unit(unit);
        }
        self.archive_find_changed();
        self.restart_caret();
    }

    /// Keys while it has them: Escape empties it, then leaves it; Enter and Down go to what it found.
    pub(in crate::app) fn archive_find_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        match vk {
            VK_ESCAPE if self.archive_find_filled() => self.archive_find_clear(),
            VK_ESCAPE => self.archive_find_focus(false),
            VK_RETURN | VK_DOWN => {
                self.archive_find_focus(false);
                if self.archive.as_ref().is_some_and(|a| !a.rows.is_empty() && a.selected.is_empty()) {
                    self.archive_step_to(0, false);
                }
            }
            _ if Chord::now(vk).is(Cmd::Find) => self.archive_find_focus(true),
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
    }

    // --- Keys and menus ---------------------------------------------------------------------------------------

    /// Keys the list has only in this window.
    pub(super) fn archive_window_key(&mut self, k: Chord, vk: VIRTUAL_KEY) -> bool {
        if k.is(Cmd::Find) {
            self.archive_find_focus(true);
        } else if k.is(Cmd::Back) || k.is(Cmd::Forward) {
            self.archive_history(k.is(Cmd::Back));
        } else if k.is(Cmd::Refresh) {
            self.archive_reread();
        } else if vk == VK_ESCAPE && self.archive.as_ref().is_some_and(|a| a.searching()) {
            self.archive_history(true);
        } else if vk == VK_APPS {
            // The selection's menu, by the row the keys are at.
            let geo = self.archive_geom();
            let Some(a) = self.archive.as_ref() else { return true };
            let row = a.anchor.filter(|r| a.selected.contains(r));
            let y = row.map_or(geo.list.top, |r| (geo.list.top + r as f32 * geo.rh - a.scroll + geo.rh / 2.0).clamp(geo.list.top, geo.list.bottom));
            self.archive_menu(geo.list.left + 40.0, y, row.map_or(Hit::ArchiveList, |r| Hit::ArchiveRow(r as u32)));
        } else {
            return false;
        }
        true
    }

    /// Reads the archive again, in the same folder with the same rows selected.
    pub(in crate::app) fn archive_reread(&mut self) {
        let Some(a) = self.archive.as_mut().filter(|a| a.entries.is_some()) else { return };
        a.keep = a.selected.iter().filter_map(|&r| a.entry(r)).map(|e| e.path.clone()).collect();
        a.thumb_gen.fetch_add(1, Ordering::Relaxed);
        let dir = a.dir.clone();
        a.relist(dir);
        self.read_file_info();
        self.invalidate();
    }

    /// The window's in front again: an archive another app changed meanwhile is read again.
    pub(in crate::app) fn archive_came_back(&mut self) {
        if !self.archive_only || self.extracting.is_some() {
            return;
        }
        let Some((path, was)) = self.archive.as_ref().map(|a| (a.path.clone(), a.side.stamp.load(Ordering::Relaxed))) else { return };
        let now = crate::reach::ask(&path, crate::engine::stamp).unwrap_or(0);
        if now != 0 && was != 0 && now != was {
            self.archive_reread();
        }
    }

    /// The menu for the archive's file itself, and its part of the command palette.
    pub(in crate::app) fn archive_file_entries(&self) -> Vec<ui::Entry<menus::Action>> {
        use menus::{Action, item};
        let mut e = vec![item(Action::CopyPath, 0xE71B, "Copy path", accel(Cmd::CopyPath), true)];
        if let Some(path) = self.current_path().map(Path::to_path_buf) {
            e.extend(self.open_with_entry(std::slice::from_ref(&path)));
        }
        e.push(item(Action::Share, 0xE72D, "Share\u{2026}", None, true));
        e.push(item(Action::Reveal, 0xEC50, "Reveal in Explorer\u{2026}", accel(Cmd::Reveal), true));
        e
    }

    /// What the command palette has of the archive's own actions.
    pub(in crate::app) fn archive_commands(&self) -> Vec<ui::Entry<menus::Action>> {
        use menus::{Action, item};
        let new = item(Action::NewArchive, 0xF012, "New archive\u{2026}", None, true);
        let Some(a) = self.archive.as_ref().filter(|a| a.list().is_some()) else { return vec![new] };
        let (some, idle) = (!a.selected.is_empty(), self.extracting.is_none());
        let full = idle && a.list().is_some_and(|l| !l.is_empty());
        let add = idle && matches!(a.writable.as_ref().and_then(|w| w.get()), Some(Ok(())));
        vec![
            item(Action::ArchiveAddFiles, 0xE710, "Add files\u{2026}", None, add),
            item(Action::ArchiveAddFolder, 0xE8F4, "Add folder\u{2026}", None, add),
            new,
            item(Action::ArchiveExtractHere, 0xF829, if some { EXTRACT_PICKED } else { "Extract all" }, None, full),
            item(Action::ArchiveExtractTo, 0xE8DE, if some { "Extract selected to\u{2026}" } else { "Extract all to\u{2026}" }, None, full),
            item(Action::ArchiveCopy, 0xE8C8, "Copy", accel(Cmd::Copy), some && idle),
            item(Action::ArchiveSelectAll, 0xE8B3, "Select all", accel(Cmd::SelectAll), true),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side() -> Side {
        let mut s = Side::new(true);
        s.folders.insert(String::new(), vec!["A".into(), "B".into()]);
        s.folders.insert("A".into(), vec!["A/1".into(), "A/2".into()]);
        s.folders.insert("A/1".into(), vec!["A/1/x".into()]);
        s.lay_out();
        s.show("");
        s
    }

    /// A folder closing keeps the rows under it to fold away; one opened by its arrow, or on the way to the folder
    /// showing, has none.
    #[test]
    fn folders_fold() {
        let mut s = side();
        assert!(s.fold.is_none());
        s.show("A/1/x");
        assert_eq!(s.paths(), ["", "A", "A/1", "A/1/x", "A/2", "B"]);
        let f = s.fold.take().unwrap();
        assert!(f.turn.key == "A" && !f.turn.closing() && f.ghosts.is_empty());
        s.toggle(1);
        assert_eq!(s.paths(), ["", "A", "B"]);
        let f = s.fold.take().unwrap();
        assert!(f.turn.closing() && f.ghosts.iter().map(|b| b.path.as_str()).eq(["A/1", "A/1/x", "A/2"]));
        s.toggle(1);
        assert!(s.fold.as_ref().is_some_and(|f| !f.turn.closing() && f.ghosts.is_empty()) && s.under(1) == 3);
    }

    /// Rows in a folder part of the way open are cut off where it ends, and those after it start there.
    #[test]
    fn covered_rows() {
        let c = Some(Covered { at: 1, under: 3, tall: 15.0 });
        let rows: Vec<(f32, f32)> = (0..6).map(|i| Covered::row(c, i, 10.0)).collect();
        assert_eq!(rows, [(0.0, 10.0), (10.0, 20.0), (20.0, 30.0), (30.0, 35.0), (40.0, 35.0), (35.0, 45.0)]);
        assert_eq!(Covered::row(None, 4, 10.0), (40.0, 50.0));
    }
}
