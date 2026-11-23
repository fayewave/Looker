//! The command palette (Ctrl+Shift+P, or Looker's menu; 3.1.105.0, EXPLORER-PLAN step 4): a card near the window's
//! top with a box to type in and every command that can run now, best match first (`crate::palette::score`).
//!
//! Its commands are the menus' own, read from them as they'd open now (the viewer's right-click menu, the
//! explorer's for the picked rows, the list's, the Layout and Folders and files menus, the front tab's, Sort,
//! Looker's menu), so names, icons, keys, ticks and Looker Pro's locks always agree with the menus, and a pick runs
//! exactly what the same pick in its menu does (`dispatch_action`). Greyed-out items aren't listed. A few that only
//! have keys or toolbar buttons are added (`Extra`). Picked commands come first next time (this session).

use std::sync::Mutex;
use std::time::Instant;

use super::*;
use super::menus::{Action, MenuKind};
use crate::textedit::TextEdit;
use crate::ui::{Entry, TextField};

const MAX_W: f32 = 640.0;
const PAD: f32 = 10.0;
const ROW_H: f32 = 34.0;
const MAX_ROWS: usize = 10;
const PLACEHOLDER: &str = "Type a command";

/// Commands without a menu item: a key or a toolbar button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Extra {
    Tool(Tool),
    Back,
    Forward,
    Up,
    GoTo,
    Find,
    Browse,
    Slideshow,
    OpenFile,
    OpenFolder,
}

#[derive(Clone, Debug)]
enum Run {
    Menu(MenuKind, Action),
    Extra(Extra),
}

#[derive(Clone)]
struct Command {
    label: String,
    /// Where it comes from ("Selection", "View"…), shown beside it and matched too.
    group: &'static str,
    glyph: Option<u16>,
    /// A colour label's colour, drawn in place of a glyph.
    swatch: Option<u32>,
    accel: Option<String>,
    check: Option<bool>,
    locked: bool,
    run: Run,
}

impl Command {
    fn key(&self) -> String {
        format!("{}\u{1F}{}", self.group, self.label)
    }
}

pub(super) struct Palette {
    pub(super) field: TextField,
    commands: Vec<Command>,
    /// `commands` matching what's typed, best first.
    shown: Vec<usize>,
    cursor: usize,
    scroll: f32,
    opened: Instant,
    /// The row the pointer was last over: moving onto another moves the cursor there.
    last_hover: Option<usize>,
}

/// Commands picked this session, latest first (by `Command::key`).
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl Palette {
    fn refilter(&mut self) {
        let q = self.field.edit.text();
        let recent = RECENT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let rank = |c: &Command| recent.iter().position(|k| *k == c.key());
        if q.trim().is_empty() {
            let mut order: Vec<usize> = (0..self.commands.len()).collect();
            // Recent first, the rest as the menus have them.
            order.sort_by_key(|&i| rank(&self.commands[i]).unwrap_or(usize::MAX));
            self.shown = order;
        } else {
            let mut scored: Vec<(i32, usize)> = self
                .commands
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    let own = crate::palette::score(&q, &c.label).map(|(s, _)| s);
                    let with_group = crate::palette::score(&q, &format!("{} {}", c.group, c.label)).map(|(s, _)| s - 6);
                    let s = own.max(with_group)?;
                    Some((s + rank(c).map_or(0, |r| 10 - r.min(8) as i32), i))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            // Letters scattered through a long name match nearly anything: past a couple typed, only names that
            // match at least half as well as the best are listed.
            let best = scored.first().map_or(0, |s| s.0);
            if q.chars().filter(|c| !c.is_whitespace()).count() >= 3 && best > 0 {
                scored.retain(|s| s.0 * 2 >= best);
            }
            self.shown = scored.into_iter().map(|(_, i)| i).collect();
        }
        self.cursor = 0;
        self.scroll = 0.0;
    }

    fn rows(&self) -> usize {
        self.shown.len().clamp(1, MAX_ROWS)
    }

    fn layout(&self, g: &Gfx, window: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let ww = window.right - window.left;
        let wh = window.bottom - window.top;
        let w = MAX_W.min(ww - 32.0).max(280.0);
        let rows = self.rows().min((((wh - 120.0) / ROW_H).floor() as usize).max(3));
        let list_h = rows as f32 * ROW_H;
        let h = PAD + ui::FIELD_H + 8.0 + list_h + PAD;
        let x = g.snap(window.left + (ww - w) / 2.0);
        let y = g.snap(window.top + (wh * 0.12).clamp(48.0, 120.0));
        let card = rect(x, y, w, h);
        let field = rect(x + PAD, y + PAD, w - PAD * 2.0, ui::FIELD_H);
        let list = rect(x + PAD - 4.0, field.bottom + 8.0, w - (PAD - 4.0) * 2.0, list_h);
        (card, field, list)
    }

    fn max_scroll(&self, list: D2D_RECT_F) -> f32 {
        (self.shown.len() as f32 * ROW_H - (list.bottom - list.top)).max(0.0)
    }
}

impl App {
    /// Ctrl+Shift+P, or Looker's menu: the palette, its commands read from the menus as they stand now.
    pub(super) fn open_palette(&mut self) {
        if self.gfx.is_none() || self.page_open() || self.dialog.is_some() || self.batch.is_some() {
            return;
        }
        self.close_menu();
        self.hide_tooltip();
        let commands = self.palette_commands();
        let mut p = Palette { field: TextField::new(TextEdit::new("")), commands, shown: Vec::new(), cursor: 0, scroll: 0.0, opened: Instant::now(), last_hover: None };
        p.refilter();
        self.palette = Some(p);
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
    }

    pub(super) fn close_palette(&mut self) {
        if self.palette.take().is_some() {
            self.text_drag = None;
            self.caret_rect = None;
            self.set_ime(false);
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
            self.invalidate();
        }
    }

    /// Every command that can run now, menu by menu.
    fn palette_commands(&self) -> Vec<Command> {
        let mut out: Vec<Command> = Vec::new();
        let file = self.viewer.current.is_some() || self.placeholder.is_some();
        let explorer = self.explorer_shown();
        // The explorer's first when it's what has the keys, else the viewer's.
        let explorer_first = explorer && (self.explorer.focused || !file);
        let viewer = |out: &mut Vec<Command>| {
            if file {
                flatten(out, self.context_entries(), &MenuKind::Context, "File");
                flatten(out, self.sort_entries(), &MenuKind::Sort, "Sort");
            }
        };
        if !explorer_first {
            viewer(&mut out);
        }
        if explorer {
            let paths = self.explorer.targets();
            let row = self.explorer.cursor.as_ref().filter(|c| paths.iter().any(|p| crate::explorer::same_path(p, c))).or(paths.first()).and_then(|p| self.explorer.index_of(p)).and_then(|vi| self.explorer.row(vi)).cloned();
            if let Some(r) = row {
                let (e, _) = self.row_entries(&r, &paths);
                flatten(&mut out, e, &MenuKind::Rows(paths), "Selection");
            }
            flatten(&mut out, self.bg_entries(), &MenuKind::ExplorerBg, "Folder");
            let i = self.explorer.active_tab;
            flatten(&mut out, self.tab_entries(i), &MenuKind::Tab(i), "Tab");
            flatten(&mut out, self.layout_entries(), &MenuKind::Layout, "View");
            flatten(&mut out, self.group_entries(), &MenuKind::Group, "View");
        }
        if explorer_first {
            viewer(&mut out);
        }
        self.palette_extras(&mut out, file, explorer);
        let logo: Vec<Entry<Action>> = self.logo_entries();
        flatten(&mut out, logo, &MenuKind::Logo, "Looker");
        // The palette itself, and the same command twice (Copy path in File and Selection is kept: they differ).
        out.retain(|c| !matches!(c.run, Run::Menu(_, Action::CommandPalette)));
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(c.key()));
        out
    }

    /// The commands only keys and buttons have.
    fn palette_extras(&self, out: &mut Vec<Command>, file: bool, explorer: bool) {
        let mut add = |label: &str, group: &'static str, glyph: u16, accel: Option<&str>, run: Extra| {
            out.push(Command { label: label.into(), group, glyph: Some(glyph), swatch: None, accel: accel.map(String::from), check: None, locked: false, run: Run::Extra(run) });
        };
        if explorer {
            if self.explorer.history.can_back() {
                add("Back", "Go", 0xE72B, Some("Alt+\u{2190}"), Extra::Back);
            }
            if self.explorer.history.can_forward() {
                add("Forward", "Go", 0xE72A, Some("Alt+\u{2192}"), Extra::Forward);
            }
            add("Up a folder", "Go", 0xE74A, Some("Backspace"), Extra::Up);
            add("Go to a folder\u{2026}", "Go", 0xE8DA, Some("Ctrl+L"), Extra::GoTo);
            add("Find in this folder", "Go", 0xE721, Some("Ctrl+F"), Extra::Find);
            if !self.view_only && file {
                add("Browse mode", "View", 0xE8A9, Some("Ctrl+B"), Extra::Browse);
            }
        }
        let tools: [(Tool, &str, u16, Option<&str>); 7] = [
            (Tool::Previous, "Previous file", 0xE76B, Some("\u{2190}")),
            (Tool::Next, "Next file", 0xE76C, Some("\u{2192}")),
            (Tool::ZoomIn, "Zoom in", 0xE8A3, Some("Ctrl++")),
            (Tool::ZoomOut, "Zoom out", 0xE71F, Some("Ctrl+\u{2212}")),
            (Tool::Fit, "Fit to window", 0xE9A6, Some("Ctrl+0")),
            (Tool::Fullscreen, "Full screen", 0xE740, Some("F11")),
            (Tool::ClosePreview, "Close the preview", 0xE90D, Some("Alt+P")),
        ];
        for (t, label, glyph, accel) in tools {
            if file && self.tool_enabled(t) && (t != Tool::ClosePreview || self.preview_below()) {
                add(label, "Viewer", glyph, accel, Extra::Tool(t));
            }
        }
        if file {
            add("Slideshow", "Viewer", 0xE786, Some("F5"), Extra::Slideshow);
        }
        add("Open a file\u{2026}", "Looker", 0xE8E5, Some("Ctrl+O"), Extra::OpenFile);
        add("Open a folder\u{2026}", "Looker", 0xE838, Some("Ctrl+Shift+O"), Extra::OpenFolder);
    }

    pub(super) fn palette_field(&mut self) -> Option<&mut TextField> {
        self.palette.as_mut().map(|p| &mut p.field)
    }

    /// Typed text changed: the list again, best first.
    pub(super) fn palette_changed(&mut self) {
        if let Some(p) = &mut self.palette {
            p.refilter();
        }
    }

    pub(super) fn palette_char(&mut self, unit: u16) {
        let Some(p) = &mut self.palette else { return };
        // Enter, Escape, Tab and the other control characters are the keys' (`palette_key`).
        if unit < 32 || unit == 127 {
            return;
        }
        p.field.edit.type_unit(unit);
        p.refilter();
        self.restart_caret();
    }

    pub(super) fn palette_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let n = self.palette.as_ref().map_or(0, |p| p.shown.len());
        let step = |p: &mut Palette, by: isize| {
            if n > 0 {
                p.cursor = (p.cursor as isize + by).rem_euclid(n as isize) as usize;
            }
        };
        match vk {
            VK_ESCAPE => self.close_palette(),
            VK_RETURN => {
                let i = self.palette.as_ref().map_or(0, |p| p.cursor);
                self.palette_run(i);
            }
            VK_UP | VK_DOWN => {
                if let Some(p) = &mut self.palette {
                    step(p, if vk == VK_UP { -1 } else { 1 });
                }
            }
            VK_PRIOR | VK_NEXT if n > 0 => {
                if let Some(p) = &mut self.palette {
                    let by = MAX_ROWS as isize - 1;
                    p.cursor = (p.cursor as isize + if vk == VK_PRIOR { -by } else { by }).clamp(0, n as isize - 1) as usize;
                }
            }
            VK_P if ctrl && shift => self.close_palette(),
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
        self.invalidate();
    }

    /// Runs the command at row `i` (of those shown): the palette goes first, then it runs as its menu pick would.
    pub(super) fn palette_run(&mut self, i: usize) {
        let Some(c) = self.palette.as_ref().and_then(|p| p.shown.get(i).and_then(|&k| p.commands.get(k))).cloned() else { return };
        self.close_palette();
        {
            let mut r = RECENT.lock().unwrap_or_else(|e| e.into_inner());
            let k = c.key();
            r.retain(|x| *x != k);
            r.insert(0, k);
            r.truncate(12);
        }
        match c.run {
            Run::Menu(kind, action) => self.dispatch_action(Some(kind), action),
            Run::Extra(e) => match e {
                Extra::Tool(t) => self.act(t),
                Extra::Back => self.explorer_back(),
                Extra::Forward => self.explorer_forward(),
                Extra::Up => self.explorer_up(),
                Extra::GoTo => self.explorer_edit_path(),
                Extra::Find => self.explorer_find(),
                Extra::Browse => self.toggle_browse(),
                Extra::Slideshow => self.toggle_slideshow(),
                Extra::OpenFile => self.open_dialog(),
                Extra::OpenFolder => self.open_folder_dialog(),
            },
        }
        self.invalidate();
    }

    pub(super) fn palette_scroll(&mut self, by: f32) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = self.size_dip();
        let Some(p) = &self.palette else { return };
        let (_, _, list) = p.layout(g, rect(0.0, 0.0, w, h));
        let max = p.max_scroll(list);
        if let Some(p) = &mut self.palette {
            p.scroll = (p.scroll + by).clamp(0.0, max);
        }
        self.invalidate();
    }

    /// For screen readers (app/a11y.rs): the box's text, a row's command.
    pub(super) fn palette_a11y(&self, h: Hit) -> Option<String> {
        let p = self.palette.as_ref()?;
        match h {
            Hit::PaletteField => Some(p.field.edit.text()),
            Hit::PaletteRow(i) => p.shown.get(i as usize).and_then(|&k| p.commands.get(k)).map(|c| format!("{}, {}", c.label, c.group)),
            _ => None,
        }
    }

    /// Draws the palette (from `draw_overlays`). Returns whether it's still moving.
    pub(super) fn draw_palette(&mut self, g: &Gfx) -> bool {
        let Some(p) = &self.palette else { return false };
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        let (card, field, list) = p.layout(g, window);
        let max = p.max_scroll(list);
        self.hits.add(Hit::PaletteSurface, window);
        self.hits.add(Hit::PaletteCard, card);
        self.hits.add(Hit::PaletteField, field);
        let field_hover = self.state(Hit::PaletteField, true).hover;
        let hover_row = match self.hover {
            Some(Hit::PaletteRow(i)) => Some(i as usize),
            _ => None,
        };
        let Some(p) = &mut self.palette else { return false };
        // The pointer moving onto a row takes the cursor there; the keys move it on from wherever it is.
        if hover_row != p.last_hover {
            if let Some(i) = hover_row.filter(|&i| i < p.shown.len()) {
                p.cursor = i;
            }
            p.last_hover = hover_row;
        }
        // The cursor's row in view.
        let view = list.bottom - list.top;
        let top = p.cursor as f32 * ROW_H;
        if top < p.scroll {
            p.scroll = top;
        } else if top + ROW_H > p.scroll + view {
            p.scroll = top + ROW_H - view;
        }
        p.scroll = p.scroll.clamp(0.0, max);
        let e = crate::motion::progress(p.opened);
        let raised = theme::raised();
        // A light smoke: the window stays readable round it.
        g.fill(window, gfx::rgba(0x000000, 0.28 * e));
        g.push_fade(e, 0.97 + 0.03 * e, (card.left + card.right) / 2.0, card.top);
        ui::shadow(g, card, 10.0);
        g.fill_round(card, 10.0, rgb(raised.popup));
        ui::stroke(g, card, 10.0, rgb(raised.divider));
        let caret = p.field.draw(g, field, raised, true, field_hover, None);
        if p.field.edit.units().is_empty() {
            let tr = rect(field.left + 10.0, field.top, field.right - field.left - 20.0, field.bottom - field.top);
            ui::label(g, PLACEHOLDER, &g.fonts.body, tr, rgb(raised.placeholder), Align::Left);
        }
        g.push_clip(list);
        if p.shown.is_empty() {
            ui::label(g, "No command matches", &g.fonts.body, rect(list.left + 12.0, list.top, list.right - list.left - 24.0, ROW_H), rgb(raised.label), Align::Left);
        }
        let first = (p.scroll / ROW_H).floor() as usize;
        let count = (view / ROW_H).ceil() as usize + 1;
        let mut rows = Vec::new();
        for vi in first..(first + count).min(p.shown.len()) {
            let c = &p.commands[p.shown[vi]];
            let y = list.top + vi as f32 * ROW_H - p.scroll;
            let row = rect(list.left, y, list.right - list.left, ROW_H);
            rows.push((vi, row));
            let hot = vi == p.cursor;
            if hot {
                g.fill_round(row, 6.0, rgb(if c.locked { raised.hover_fill } else { raised.accent }));
            }
            let on_accent = hot && !c.locked;
            if c.locked {
                g.push_fade(if hot { 0.8 } else { 0.6 }, 1.0, 0.0, 0.0);
            }
            let fg = if on_accent { rgb(raised.on_accent) } else { rgb(raised.text) };
            let soft = if on_accent { gfx::rgba(raised.on_accent, 0.8) } else { rgb(raised.label) };
            let icon = rect(row.left + 10.0, y, 18.0, ROW_H);
            if let Some(colour) = c.swatch {
                g.fill_round(rect(icon.left + 2.0, y + (ROW_H - 14.0) / 2.0, 14.0, 14.0), 7.0, rgb(colour));
            } else if let Some(glyph) = c.glyph {
                g.text(&[glyph], &g.fonts.body_icons, icon, if on_accent { fg } else { rgb(raised.icon) }, Align::Center);
            }
            // Right: the key, then a tick for what's on; the group beside the name.
            let mut right = row.right - 12.0;
            if let Some(on) = c.check {
                let b = rect(right - 16.0, y + (ROW_H - 16.0) / 2.0, 16.0, 16.0);
                if on {
                    g.fill_round(b, 4.0, if on_accent { rgb(raised.on_accent) } else { rgb(raised.accent) });
                    let tick = if on_accent { rgb(raised.accent) } else { rgb(raised.on_accent) };
                    g.polyline(&[(b.left + 4.2, b.top + 8.3), (b.left + 6.9, b.top + 11.0), (b.left + 11.9, b.top + 5.6)], tick, 1.9);
                } else {
                    ui::stroke(g, b, 4.0, if on_accent { rgb(raised.on_accent) } else { rgb(raised.divider) });
                }
                right = b.left - 10.0;
            }
            if c.locked {
                let star = theme::pro_star(raised.dark);
                g.text(&[0xE735], &g.fonts.small_icons, rect(right - 14.0, y, 14.0, ROW_H), rgb(star), Align::Center);
                right -= 24.0;
            }
            if let Some(a) = &c.accel {
                let aw = g.measure(&wide(a), &g.fonts.caption).ceil();
                ui::label(g, a, &g.fonts.caption, rect(right - aw, y, aw, ROW_H), soft, Align::Right);
                right -= aw + 14.0;
            }
            let lx = icon.right + 10.0;
            let lw = g.measure(&wide(&c.label), &g.fonts.body).ceil().min((right - lx).max(0.0));
            ui::label(g, &c.label, &g.fonts.body, rect(lx, y, lw, ROW_H), fg, Align::Left);
            let gx = lx + lw + 10.0;
            if right - gx > 30.0 {
                ui::label(g, c.group, &g.fonts.caption, rect(gx, y, right - gx, ROW_H), soft, Align::Left);
            }
            if c.locked {
                g.pop_fade();
            }
        }
        g.pop_clip();
        if max > 0.0 {
            let th = (view * view / (p.shown.len() as f32 * ROW_H)).max(24.0);
            let ty = list.top + p.scroll / max * (view - th);
            ui::scroll_thumb(g, rect(card.right - 4.0 - ui::SCROLL_W, ty, ui::SCROLL_W, th), 0.0);
        }
        g.pop_fade();
        for (vi, r) in rows {
            let clipped = rect(r.left, r.top.max(list.top), r.right - r.left, (r.bottom.min(list.bottom) - r.top.max(list.top)).max(0.0));
            self.hits.add(Hit::PaletteRow(vi as u16), clipped);
        }
        self.caret_rect = caret;
        e < 1.0
    }
}

/// A menu's entries as commands: enabled items, submenus' rows named after their submenu ("Compress to: ZIP
/// file"), items under a heading after it ("View: Details") until the next separator, colour swatches by name.
fn flatten(out: &mut Vec<Command>, entries: Vec<Entry<Action>>, kind: &MenuKind, group: &'static str) {
    flatten_in(out, entries, kind, group, None, None);
}

fn flatten_in(out: &mut Vec<Command>, entries: Vec<Entry<Action>>, kind: &MenuKind, group: &'static str, prefix: Option<&str>, glyph: Option<u16>) {
    let mut heading: Option<String> = None;
    for e in entries {
        match e {
            Entry::Item(m) if m.enabled => {
                let under = prefix.map(String::from).or_else(|| heading.clone());
                out.push(Command {
                    label: under.map_or(m.label.clone(), |h| format!("{h}: {}", m.label)),
                    group,
                    glyph: m.glyph.or(glyph),
                    swatch: None,
                    accel: m.accel.map(String::from),
                    check: m.check,
                    locked: m.locked,
                    run: Run::Menu(kind.clone(), m.action),
                });
            }
            Entry::Sub(g, label, rows) => flatten_in(out, rows, kind, group, Some(&label), g),
            Entry::Swatches(v) => {
                for (i, (action, colour, on)) in v.into_iter().enumerate() {
                    let name = crate::explorer::COLOURS.get(i).map_or("Colour", |c| c.0);
                    out.push(Command {
                        label: format!("Colour label: {name}"),
                        group,
                        glyph: None,
                        swatch: Some(colour),
                        accel: None,
                        check: Some(on),
                        locked: false,
                        run: Run::Menu(kind.clone(), action),
                    });
                }
            }
            Entry::Heading(h) => heading = Some(h),
            Entry::Separator => heading = None,
            _ => {}
        }
    }
}
