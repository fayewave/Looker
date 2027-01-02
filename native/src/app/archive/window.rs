//! An archive's own window (the default for archives; `Settings::archive_own_window`): a Looker View window that shows one
//! archive and nothing else. A row of tools with their names, the way through its folders with the path and a search, the
//! folders down the left, and the list the viewer has (archive.rs). It straightens up to the same edges as every other
//! window: 12 in from the sides, 12 between rows, the bottoms on the status row.
//! The search finds names anywhere in the archive. The folders can be hidden and resized, kept in the settings
//! (`ArchiveSide`) apart from the viewer windows'.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::*;
use super::{COLS_H, ROW_BASE, natural, parent};
use crate::imaging::archive::Entry;
use crate::settings::TREE_WIDTHS;
use crate::textedit::TextEdit;
use crate::ui::TextField;

/// Between the tools, the path and what's under them.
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
    Settings,
}

const TOOLS: [(Do, u16, &str); 8] = [
    (Do::Extract, 0xF829, "Extract all"),
    (Do::ExtractTo, 0xE8DE, "Extract to\u{2026}"),
    (Do::Add, 0xE710, "Add"),
    (Do::Copy, 0xE8C8, "Copy"),
    (Do::Reveal, 0xEC50, "Reveal in Explorer"),
    (Do::New, 0xF012, "New archive"),
    (Do::Folders, 0xF81A, "Folders"),
    (Do::Settings, 0xE713, "Settings"),
];
/// How many of them are on the left; the rest are at the other end.
const LEFT: usize = 5;
/// Add's place in them: it has a drop-down.
pub(in crate::app) const ADD: u8 = 2;
/// A tool: from its edge to its icon (and from its name to the other), the icon, from that to the name.
const TOOL_PAD: f32 = 12.0;
const TOOL_ICON: f32 = 16.0;
const TOOL_GAP: f32 = 8.0;
/// One without its name.
const TOOL_BARE: f32 = 36.0;
/// The chevron after Add's name, and the room before it.
const CHEVRON: f32 = 14.0;
/// Extract's name while something's selected.
const EXTRACT_PICKED: &str = "Extract selected";

/// A folder in the tree: its path ("" the archive itself), how far down it is, whether it has folders in it.
struct Branch {
    path: String,
    depth: usize,
    more: bool,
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
    /// The folder that was showing when the tree was last laid out: another one is opened down to and scrolled to.
    shown: Option<String>,
    pub tree_scroll: f32,
    pub tree_glide: Option<crate::motion::Glide>,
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
            shown: None,
            tree_scroll: 0.0,
            tree_glide: None,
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
        if !self.open.remove(&path) {
            self.open.insert(path);
        }
        self.lay_out();
    }

    /// `dir` is showing: the folders above it open. Its row, when that's news.
    pub fn show(&mut self, dir: &str) -> Option<usize> {
        if self.shown.as_deref() == Some(dir) {
            return None;
        }
        self.shown = Some(dir.to_string());
        if !dir.is_empty() {
            self.open.insert(String::new());
            self.open.extend(super::above(dir).map(str::to_string));
            self.lay_out();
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
    tools: D2D_RECT_F,
    nav: D2D_RECT_F,
    /// The folders' panel: their rows are `PANEL_PAD` inside it.
    tree: Option<D2D_RECT_F>,
    list: D2D_RECT_F,
    /// How many of the tools have room for their names: all, the left ones, none.
    named: usize,
}

impl App {
    fn archive_parts(&self) -> Parts {
        let (w, _) = self.size_dip();
        let (left, right) = (GAP, (w - GAP).max(GAP + 1.0));
        let named = match right - left {
            w if w >= crate::gfx::tsr(920.0) => TOOLS.len(),
            w if w >= crate::gfx::tsr(740.0) => LEFT,
            _ => 0,
        };
        let top = self.toolbar_y();
        let tools = D2D_RECT_F { left, top, right, bottom: top + BUTTON_H };
        let nav = D2D_RECT_F { left, top: tools.bottom + GAP, right, bottom: tools.bottom + GAP + BUTTON_H };
        let body = D2D_RECT_F { left, top: nav.bottom + GAP, right, bottom: self.cards_bottom().max(nav.bottom + GAP + 1.0) };
        let tree = (self.settings.archive.tree && self.archive_tree_fits(right - left)).then(|| {
            let wide = self.settings.archive.tree_width.clamp(TREE_WIDTHS.0, TREE_WIDTHS.1).min((right - left) / 2.0).round();
            D2D_RECT_F { right: left + wide, ..body }
        });
        let list = D2D_RECT_F { left: tree.map_or(left, |t| t.right + GAP), ..body };
        Parts { tools, nav, tree, list, named }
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
        self.draw_archive_tools(g, &p);
        self.draw_archive_nav(g, p.nav);
        self.draw_archive_tree(g);
    }

    fn draw_archive_tools(&mut self, g: &Gfx, p: &Parts) {
        let Some(a) = self.archive.as_ref() else { return };
        let idle = self.extracting.is_none();
        let ready = a.list().is_some_and(|l| !l.is_empty()) && idle;
        let picked = !a.selected.is_empty();
        let add = idle && self.archive_can_add(false) == Some(Ok(()));
        let adding = matches!(self.menu, Some((menus::MenuKind::ArchiveAdd, _)));
        // (Off while there's nothing it could show: an archive that's locked or can't be read, a narrow window.)
        let (folders, room) = (p.tree.is_some(), p.tree.is_some() || self.archive_tree_fits(p.tools.right - p.tools.left));
        // An icon and a name, side by side.
        let inner = |what: Do, label: &str| TOOL_ICON + TOOL_GAP + g.measure(&wide(label), &g.fonts.body).ceil() + if what == Do::Add { CHEVRON } else { 0.0 };
        // (As wide for either of its names, so the others stay put.)
        let width = |i: usize, what: Do, label: &str| match what {
            _ if i >= p.named => TOOL_BARE,
            Do::Extract => inner(what, label).max(inner(what, EXTRACT_PICKED)) + TOOL_PAD * 2.0,
            _ => inner(what, label) + TOOL_PAD * 2.0,
        };
        let mut left = p.tools.left;
        let mut right = p.tools.right - TOOLS.iter().enumerate().skip(LEFT).map(|(i, t)| width(i, t.0, t.2) + BAR_GAP).sum::<f32>() + BAR_GAP;
        for (i, &(what, glyph, label)) in TOOLS.iter().enumerate() {
            let x = if i < LEFT { &mut left } else { &mut right };
            let w = width(i, what, label);
            let r = D2D_RECT_F { left: *x, right: *x + w, ..p.tools };
            *x += w + BAR_GAP;
            let on = match what {
                Do::Extract | Do::ExtractTo => ready,
                Do::Copy => ready && picked,
                Do::Add => add,
                Do::Folders => room,
                _ => true,
            };
            let id = Hit::ArchiveTool(i as u8);
            // (Add keeps its tooltip when it's off: that says why.)
            if on || what == Do::Add {
                self.hits.add(id, r);
            }
            let st = self.state(id, on);
            let fg = match what {
                Do::Extract => ui::button_frame(g, r, ui::Kind::Accent, &st),
                Do::Folders => ui::quiet_frame(g, r, ui::Kind::Toggle(folders), &st),
                Do::Add => ui::quiet_frame(g, r, ui::Kind::Toggle(adding), &st),
                _ => ui::quiet_frame(g, r, ui::Kind::Standard, &st),
            };
            if i >= p.named {
                g.text(&[glyph], &g.fonts.icons, r, fg, Align::Center);
                continue;
            }
            let label = if what == Do::Extract && picked { EXTRACT_PICKED } else { label };
            let x = g.snap((r.left + r.right - inner(what, label)) / 2.0);
            g.text(&[glyph], &g.fonts.icons, D2D_RECT_F { left: x, right: x + TOOL_ICON, ..r }, fg, Align::Center);
            g.text(&wide(label), &g.fonts.body, D2D_RECT_F { left: x + TOOL_ICON + TOOL_GAP, ..r }, fg, Align::Left);
            if what == Do::Add {
                let end = x + inner(what, label);
                g.text(&[0xE70D], &g.fonts.caption_icons, D2D_RECT_F { left: end - 10.0, right: end, ..r }, fg, Align::Center);
            }
        }
    }

    /// Back, Forward and Up, the path, a partly locked one's button, the search.
    fn draw_archive_nav(&mut self, g: &Gfx, r: D2D_RECT_F) {
        let t = theme::t();
        let Some(a) = self.archive.as_ref() else { return };
        let searching = a.searching();
        let (back, fwd, up) = (!a.back.is_empty() || searching, !a.forward.is_empty() && !searching, !a.dir.is_empty());
        let locked = !a.shut() && a.locks(None).0 > 0;
        let b = D2D_RECT_F { right: r.left + BUTTON_W * 3.0 + CAPSULE_PAD * 2.0, ..r };
        ui::group_frame(g, b, &[], back || fwd || up, false);
        for (i, (id, glyph, on)) in [(Hit::ArchiveBack, 0xE72Bu16, back), (Hit::ArchiveForward, 0xE72A, fwd), (Hit::ArchiveUp, 0xE74A, up)].into_iter().enumerate() {
            let s = D2D_RECT_F { left: b.left + CAPSULE_PAD + BUTTON_W * i as f32, right: b.left + CAPSULE_PAD + BUTTON_W * (i + 1) as f32, ..b };
            if on {
                self.hits.add(id, s);
            }
            let st = self.state(id, on);
            let fg = ui::segment(g, b, s, false, &st, false);
            g.text(&[glyph], &g.fonts.icons, s, fg, Align::Center);
        }
        let find = D2D_RECT_F { left: r.right - ((r.right - r.left) * 0.3).clamp(140.0, 264.0), ..r };
        let mut path = D2D_RECT_F { left: b.right + 8.0, right: find.left - 8.0, ..r };
        if locked {
            let w = self.archive_unlock_w(g);
            if path.right - path.left > w + 120.0 {
                let u = D2D_RECT_F { left: path.right - w, ..path };
                self.draw_archive_unlock(g, u);
                path.right = u.left - 8.0;
            }
        }
        g.fill_round(path, ui::CONTROL_R, ui::field_fill(t, 0.0));
        g.push_clip(path);
        self.draw_archive_crumbs(g, path.left + 4.0, path.right - 4.0, path.top, path.bottom - path.top);
        g.pop_clip();
        self.draw_archive_find(g, find);
    }

    fn draw_archive_find(&mut self, g: &Gfx, r: D2D_RECT_F) {
        let t = theme::t();
        let focused = self.archive_find_focused();
        self.hits.add(Hit::ArchiveFind, r);
        let empty = self.archive.as_ref().is_none_or(|a| a.side.field.edit.units().is_empty());
        // The text starts past the magnifier.
        let text = D2D_RECT_F { left: r.left + 25.0, ..r };
        let clear = (!empty).then(|| {
            let c = TextField::clear_rect(text);
            self.hits.add(Hit::ArchiveFindClear, c);
            (c, self.state(Hit::ArchiveFindClear, true))
        });
        let hover = self.state(Hit::ArchiveFind, true).hover;
        let Some(a) = self.archive.as_mut() else { return };
        a.side.field_rect = text;
        a.side.field.draw_box(g, r, ui::CONTROL_R, t, focused, hover);
        g.text(&[0xE721], &g.fonts.body_icons, rect(r.left + 10.0, r.top, 16.0, r.bottom - r.top), rgb(t.label), Align::Center);
        let caret = a.side.field.draw_text(g, text, t, focused, clear);
        if empty {
            g.text(&wide("Search this archive"), &g.fonts.body, D2D_RECT_F { left: text.left + ui::FIELD_PAD, right: text.right - 6.0, ..text }, rgb(t.label), Align::Left);
        }
        if let Some(c) = caret {
            self.caret_rect = Some(c);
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
            a.side.tree_scroll = a.side.tree_scroll.min(y).max(y + rh - view);
        }
        let gliding = crate::motion::glide_step(&mut a.side.tree_glide, &mut a.side.tree_scroll);
        let total = a.side.branches.len() as f32 * rh;
        let max = (total - view).max(0.0);
        a.side.tree_scroll = a.side.tree_scroll.clamp(0.0, max);
        let (scroll, searching, name) = (a.side.tree_scroll, a.searching(), file_name(&a.path));
        let icon = super::super::explorer_view::file_icon_of(&a.path, true);
        if gliding {
            self.invalidate();
        }
        let rows_right = r.right - if max > 0.0 { ui::SCROLL_W + 4.0 } else { 0.0 };
        self.hits.add(Hit::ArchiveTree, panel);
        let drop = self.explorer.row_drag.as_ref().filter(|d| d.active).map(|d| d.into.clone());
        g.push_vfade_layer(r, scroll.min(super::super::textview::FADE_TOP), (max - scroll).clamp(0.0, super::super::textview::FADE_BOTTOM));
        g.push_clip(r);
        let first = (scroll / rh).floor() as usize;
        let last = (((scroll + view) / rh).ceil() as usize).min((total / rh).round() as usize);
        for i in first..last {
            let row = D2D_RECT_F { left: r.left, right: rows_right, top: g.snap(r.top + i as f32 * rh - scroll), bottom: g.snap(r.top + i as f32 * rh - scroll) + rh };
            let seen = D2D_RECT_F { top: row.top.max(r.top), bottom: row.bottom.min(r.bottom), ..row };
            if seen.bottom <= seen.top {
                continue;
            }
            let Some((path, depth, more, open)) = self.archive.as_ref().and_then(|a| a.side.branches.get(i).map(|b| (b.path.clone(), b.depth, b.more, a.side.open.contains(&b.path)))) else { break };
            self.hits.add(Hit::ArchiveBranch(i as u32), seen);
            let current = path == dir && !searching;
            self.a11y_mark(Hit::ArchiveBranch(i as u32), super::super::a11y::Mark::Selected(current));
            let chevron = rect(row.left + 4.0 + depth as f32 * INDENT, row.top, 16.0, rh);
            let on_chevron = more && self.hover == Some(Hit::ArchiveChevron(i as u32));
            let hover = self.fades.hover(Hit::ArchiveBranch(i as u32), drop.is_none() && (on_chevron || self.hover == Some(Hit::ArchiveBranch(i as u32))));
            // (A row's own inset, so two picked ones don't touch.)
            let pill = D2D_RECT_F { top: row.top + 1.0, bottom: row.bottom - 1.0, ..row };
            let target = drop.as_ref().is_some_and(|d| d.as_deref() == Some(path.as_str())) && self.hover == Some(Hit::ArchiveBranch(i as u32));
            if current || target {
                g.fill_round(pill, ui::R_SMALL, if target { rgb(t.selected) } else { ui::selected_fill(1.0, hover) });
            } else if hover > 0.0 {
                g.fill_round(pill, ui::R_SMALL, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..ui::hover_tint() });
            }
            if self.pressed == Some(Hit::ArchiveBranch(i as u32)) && self.hover == self.pressed {
                g.fill_round(pill, ui::R_SMALL, ui::pressed_fill());
            }
            if target {
                ui::stroke(g, pill, ui::R_SMALL, rgb(t.accent));
            }
            if more {
                // (Out to the row's edge, as the explorer's sidebar.)
                self.hits.add(Hit::ArchiveChevron(i as u32), D2D_RECT_F { right: chevron.right + 1.0, ..seen });
                g.text(&[if open { 0xE70D } else { 0xE76C }], &g.fonts.small_icons, chevron, rgb(if on_chevron { t.text } else { t.placeholder }), Align::Center);
            }
            let ib = rect(chevron.right + 3.0, row.top + (rh - 18.0) / 2.0, 20.0, 18.0);
            let kind = if path.is_empty() { &icon } else { &crate::shell_icons::Kind::Folder };
            super::super::explorer_view::shell_icon(g, kind, ib, 1.0, None);
            let label = if path.is_empty() { name.as_str() } else { path.rsplit('/').next().unwrap_or("") };
            g.text(&wide(label), &g.fonts.body, D2D_RECT_F { left: ib.right + 6.0, right: row.right - 6.0, ..row }, rgb(if current { ui::picked_ink(t.text) } else { t.text }), Align::Left);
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
        i as usize >= self.archive_parts().named
    }

    pub(in crate::app) fn archive_tool(&mut self, i: u8) {
        let Some(&(what, ..)) = TOOLS.get(i as usize) else { return };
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
            Do::Settings => self.open_page(),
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
        self.settings.archive.tree_width = (x - from - p.tools.left).clamp(TREE_WIDTHS.0, TREE_WIDTHS.1).min((p.tools.right - p.tools.left) / 2.0).round();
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
    fn archive_reread(&mut self) {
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
