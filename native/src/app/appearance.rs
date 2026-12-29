//! Settings' Appearance (2026-12-24, layout C of the mockups): plain rows in groups, and a drop-down for each kind of
//! window's theme. Its list is two columns, the dark themes and the light ones; it stays open as themes are tried, and
//! while they match Windows one of each side is ticked.

use std::time::Instant;

use super::page::{CHIPS_ANY, CHIPS_DARK, CHIPS_LIGHT, CHIPS_VIEWER, Rows, Setting, right_part};
use super::revert::{REVERT_ROOM, Revert};
use super::*;
use crate::gfx::tsr;
use crate::motion;
use crate::theme::{self, ThemeId};

/// The circle beside a theme's name: on the drop-down, and in its list.
const DOT: f32 = 16.0;
const LIST_DOT: f32 = 20.0;
/// The list: its padding, a column, the gap between the two, a row, and the columns' names.
const PAD: f32 = 10.0;
const COL_W: f32 = 164.0;
const COL_GAP: f32 = 8.0;
const LIST_ROW: f32 = 34.0;
const LIST_HEAD: f32 = 28.0;

/// The theme list, open under one kind of window's drop-down.
pub(super) struct ThemeList {
    viewer: bool,
    opened: Instant,
    closing: Option<Instant>,
    /// The arrow keys are on a theme: its place in `ThemeId::PICKER`.
    at: Option<usize>,
}

/// The theme `vk` goes to from theme `at`: up and down its column, or across to the other.
fn theme_by_key(at: usize, vk: VIRTUAL_KEY) -> usize {
    let side = |dark: bool| (0..ThemeId::PICKER.len()).filter(|&i| ThemeId::PICKER[i].theme().dark == dark).collect::<Vec<_>>();
    let dark = ThemeId::PICKER[at].theme().dark;
    let (mine, other) = (side(dark), side(!dark));
    let n = mine.iter().position(|&i| i == at).unwrap_or(0);
    match vk {
        VK_UP => mine[n.saturating_sub(1)],
        VK_DOWN => mine[(n + 1).min(mine.len() - 1)],
        VK_LEFT if !dark => other[n.min(other.len() - 1)],
        VK_RIGHT if dark => other[n.min(other.len() - 1)],
        _ => at,
    }
}

/// Whose theme a drop-down picks.
fn whose(viewer: bool) -> &'static str {
    if viewer { "Viewer windows" } else { "Explorer windows" }
}

/// Theme `id` as a circle `d` wide in its colour (`ThemeId::swatch`). No ring on any.
fn theme_dot(g: &Gfx, left: f32, mid: f32, d: f32, id: ThemeId) {
    let r = d / 2.0;
    g.fill_circle(g.snap(left) + r, g.snap(mid - r) + r, r, rgb(id.swatch()));
}

impl App {
    pub(super) fn page_appearance(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        const STEPPER: f32 = 144.0 + REVERT_ROOM;
        rows.heading(g, "Theme");
        rows.keys("theme dark mode light mode follow system match windows");
        self.switch_setting(g, rows, "Sync with Windows theme", "", Setting::ThemeFollow, self.settings.themes_follow(), open);
        self.theme_row(g, rows, false, open);
        self.theme_row(g, rows, true, open);
        rows.keys("taskbar icon logo colour color white black light dark alt tab");
        // A folder's window has the folder's icon while that's on (taskicon.rs).
        let hint = if self.settings.taskbar_folder_icon { "Explorer windows show their folder's icon instead" } else { "" };
        self.combo_row(g, rows, "Taskbar icon", hint, Setting::TaskbarColour, open);

        rows.heading(g, "Size");
        rows.keys("font bigger smaller larger zoom scale");
        let r = rows.row_room(g, "Text size", "", STEPPER);
        self.text_size_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.keys("bigger smaller larger zoom scale dpi");
        let r = rows.row_room(g, "Interface size", "", STEPPER);
        self.ui_scale_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.keys("row height padding density compact comfortable line gap room between rows lists menus sidebar");
        let r = rows.row_room(g, "Spacing", "", STEPPER);
        self.spacing_stepper(g, right_part(r, 120.0, 30.0), open);

        rows.heading(g, "Background");
        // A switch since 3.1.41.0: Acrylic was the drop-down's only choice besides Off.
        rows.keys("transparency transparent blur backdrop mica");
        let on = self.settings.backdrop == settings::Backdrop::Acrylic;
        self.switch_setting(g, rows, "Acrylic background", "", Setting::Backdrop, on, open);
        rows.keys("alternating row colours stripes rows colors zebra files and folders details");
        self.switch_setting(g, rows, "Striped file list", "", Setting::Stripes, self.settings.explorer_stripes, open);
        rows.keys("alternating row colours stripes rows colors zebra browse pane");
        self.switch_setting(g, rows, "Striped sidebar", "", Setting::SidebarStripes, self.settings.sidebar_stripes, open);

        rows.heading(g, "Title bar");
        rows.keys("window drag move grab top tabs empty bar above");
        self.switch_setting(g, rows, "Separate title bar", "", Setting::TitleBar, self.settings.title_bar, open);
        // Off by default: the icon alone at an explorer window's top left.
        rows.keys("wordmark logo show");
        self.switch_setting(g, rows, "Looker name in the title bar", "", Setting::TitleWordmark, self.settings.title_wordmark, open);
    }

    fn theme_follows(&self, viewer: bool) -> bool {
        if viewer { self.settings.viewer_theme.follow } else { self.settings.theme_follow }
    }

    /// The themes picked for one kind of window: one, or (matching Windows) its dark one and its light one.
    fn themes_picked(&self, viewer: bool) -> Vec<ThemeId> {
        let (s, vt) = (&self.settings, &self.settings.viewer_theme);
        match (viewer, self.theme_follows(viewer)) {
            (false, false) => vec![s.theme],
            (false, true) => vec![s.theme_dark, s.theme_light],
            (true, false) => vec![vt.theme],
            (true, true) => vec![vt.dark, vt.light],
        }
    }

    /// One kind of window's row: its themes' circles and names on a drop-down.
    fn theme_row(&mut self, g: &Gfx, rows: &mut Rows, viewer: bool, open: bool) {
        const NAME_GAP: f32 = 7.0;
        const PICK_GAP: f32 = 12.0;
        let picked = self.themes_picked(viewer);
        let names: Vec<f32> = picked.iter().map(|id| g.measure(&wide(id.label()), &g.fonts.body).ceil() + 1.0).collect();
        let w = 10.0 + names.iter().map(|n| DOT + NAME_GAP + n).sum::<f32>() + PICK_GAP * (names.len() - 1) as f32 + 28.0;
        rows.keys("theme dark light midnight grey gray silver darkroom paper plum ultraviolet lagoon slate mist sage lilac blossom purple violet blue teal green pink colours colors");
        // A search has no group's name beside it.
        let label = if rows.searching() { format!("{}' theme", whose(viewer)) } else { whose(viewer).to_string() };
        let r = rows.row_room(g, &label, "", w + REVERT_ROOM + 12.0);
        let w = w.min(r.right - r.left - REVERT_ROOM);
        let b = right_part(r, w, 30.0);
        let b = rect(g.snap(b.left), g.snap(b.top), w, 30.0);
        let id = Hit::ThemeBox(viewer as u8);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        let up = self.page.as_ref().and_then(|p| p.theme_list.as_ref()).is_some_and(|m| m.viewer == viewer && m.closing.is_none());
        let t = theme::t();
        g.fill_round(b, ui::CONTROL_R, ui::control_fill_at(t, if st.pressed { 2.0 } else if up { 1.0 } else { st.hover }));
        let mut x = b.left + 10.0;
        for (id, n) in picked.iter().zip(&names) {
            theme_dot(g, x, (b.top + b.bottom) / 2.0, DOT, *id);
            x += DOT + NAME_GAP;
            g.text(&wide(id.label()), &g.fonts.body, rect(x, b.top, n.min(b.right - 26.0 - x).max(0.0), 30.0), rgb(t.text), Align::Left);
            x += n + PICK_GAP;
        }
        g.text(&[0xE70D], &g.fonts.caption_icons, rect(b.right - 24.0, b.top, 20.0, 30.0), rgb(t.text), Align::Center);
        // Back to the default, for the first of its themes that isn't at its own.
        let kind = if viewer { CHIPS_VIEWER } else { 0 };
        let side = if !self.theme_follows(viewer) {
            CHIPS_ANY
        } else if self.can_revert(Revert::Theme(kind | CHIPS_DARK)) {
            CHIPS_DARK
        } else {
            CHIPS_LIGHT
        };
        self.revert_button(g, b, Revert::Theme(kind | side), open);
        if let Some(p) = &mut self.page {
            p.theme_boxes[viewer as usize] = b;
        }
    }

    // --- The list ----------------------------------------------------------------------------------

    pub(super) fn open_theme_list(&mut self, viewer: bool) {
        self.hide_tooltip();
        if let Some(p) = &mut self.page {
            p.theme_list = Some(ThemeList { viewer, opened: Instant::now(), closing: None, at: None });
        }
        self.invalidate();
    }

    /// The list is open and taking input.
    pub(super) fn theme_list_live(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.open && p.theme_list.as_ref().is_some_and(|m| m.closing.is_none()))
    }

    /// A key while the list is open: the arrows go through the themes, Space uses one, Enter uses it and closes, Escape closes.
    pub(super) fn theme_list_key(&mut self, vk: VIRTUAL_KEY) {
        let Some((viewer, at)) = self.page.as_ref().and_then(|p| p.theme_list.as_ref()).map(|m| (m.viewer, m.at)) else { return };
        match vk {
            VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT => {
                let picked = self.themes_picked(viewer);
                let to = match at {
                    Some(i) => theme_by_key(i, vk),
                    None => ThemeId::PICKER.iter().position(|id| Some(id) == picked.first()).unwrap_or(0),
                };
                if let Some(m) = self.page.as_mut().and_then(|p| p.theme_list.as_mut()) {
                    m.at = Some(to);
                }
                self.invalidate();
            }
            VK_SPACE | VK_RETURN if at.is_some() && !self.key_held => {
                if let Some(h) = self.theme_chip(viewer, at.unwrap_or(0)) {
                    self.pick_theme(h as usize);
                }
                if vk == VK_RETURN {
                    self.close_theme_list();
                }
                self.invalidate();
            }
            VK_ESCAPE | VK_RETURN => self.close_theme_list(),
            _ => {}
        }
    }

    /// `Hit::ThemeChip`'s code for theme `i` in one kind of window's list.
    fn theme_chip(&self, viewer: bool, i: usize) -> Option<u8> {
        let dark = ThemeId::PICKER.get(i)?.theme().dark;
        let side = if !self.theme_follows(viewer) { CHIPS_ANY } else if dark { CHIPS_DARK } else { CHIPS_LIGHT };
        Some(if viewer { CHIPS_VIEWER } else { 0 } | side | i as u8)
    }

    /// The theme in the list the keyboard is on (or the one in use), as its hit.
    pub(super) fn theme_list_focus(&self) -> Option<Hit> {
        let m = self.page.as_ref()?.theme_list.as_ref()?;
        let picked = self.themes_picked(m.viewer);
        let i = m.at.or_else(|| ThemeId::PICKER.iter().position(|id| Some(id) == picked.first()))?;
        self.theme_chip(m.viewer, i).map(Hit::ThemeChip)
    }

    pub(super) fn close_theme_list(&mut self) {
        if let Some(m) = self.page.as_mut().and_then(|p| p.theme_list.as_mut()).filter(|m| m.closing.is_none()) {
            m.closing = Some(Instant::now());
            self.invalidate();
        }
    }

    /// The list over the card, hanging from its drop-down's right edge. True while it moves.
    pub(super) fn draw_theme_list(&mut self, g: &Gfx, card: D2D_RECT_F, open: bool) -> bool {
        let Some(p) = &mut self.page else { return false };
        let Some(m) = &p.theme_list else { return false };
        let (viewer, live, keys_at) = (m.viewer, open && m.closing.is_none(), m.at);
        let at = m.closing.unwrap_or(m.opened);
        let e = if motion::enabled() { motion::ease_out(at.elapsed().as_secs_f32() / motion::POPUP).clamp(0.0, 1.0) } else { 1.0 };
        if m.closing.is_some() && e >= 1.0 {
            p.theme_list = None;
            return false;
        }
        let shown = if m.closing.is_some() { 1.0 - e } else { e };
        let from = p.theme_boxes[viewer as usize];
        let (ww, wh) = self.size_dip();
        let t = theme::raised();
        let (col, line, head) = (tsr(COL_W), g.snap(tsr(LIST_ROW)), tsr(LIST_HEAD));
        let sides = [true, false].map(|dark| ThemeId::PICKER.into_iter().enumerate().filter(|(_, id)| id.theme().dark == dark).collect::<Vec<_>>());
        let longest = sides.iter().map(Vec::len).max().unwrap_or(0);
        let (w, h) = (PAD * 2.0 + col * 2.0 + COL_GAP, PAD * 2.0 + head + line * longest as f32);
        let left = (from.right - w).max(card.left + 8.0);
        let top = (from.bottom + 6.0).min(wh - h - 8.0).max(8.0);
        let panel = rect(g.snap(left), g.snap(top), w, h);
        if live {
            // Everything outside it is the list's: a press there closes it.
            self.hits.add(Hit::PickerOutside, rect(0.0, 0.0, ww, wh));
            self.hits.add(Hit::PickerCard, panel);
        }
        g.push_fade(shown, 0.94 + 0.06 * shown, panel.right, panel.top);
        ui::shadow(g, panel, ui::R_SURFACE);
        g.fill_round(panel, ui::R_SURFACE, rgb(t.popup));
        ui::stroke(g, panel, ui::R_SURFACE, rgb(t.divider));
        let picked = self.themes_picked(viewer);
        let follow = self.theme_follows(viewer);
        let kind = if viewer { CHIPS_VIEWER } else { 0 };
        for (k, side) in sides.into_iter().enumerate() {
            let x = panel.left + PAD + k as f32 * (col + COL_GAP);
            // Synced, a column picks the theme for that mode of Windows.
            let (name, of) = match (k, follow) {
                (0, false) => ("Dark", CHIPS_DARK),
                (0, true) => ("When Windows is dark", CHIPS_DARK),
                (_, false) => ("Light", CHIPS_LIGHT),
                (_, true) => ("When Windows is light", CHIPS_LIGHT),
            };
            g.text(&wide(name), &g.fonts.overline, rect(x + 8.0, panel.top + PAD, col - 16.0, head - 4.0), rgb(t.label), Align::Left);
            for (n, (i, id)) in side.into_iter().enumerate() {
                let r = rect(x, panel.top + PAD + head + n as f32 * line, col, line);
                let hit = Hit::ThemeChip(kind | if follow { of } else { CHIPS_ANY } | i as u8);
                let on = picked.contains(&id);
                if live {
                    self.hits.add(hit, r);
                }
                self.a11y_mark(hit, super::a11y::Mark::Selected(on));
                let st = self.state(hit, live);
                if on {
                    g.fill_round(r, ui::R_SMALL, ui::current_fill(t));
                } else if st.hover > 0.0 {
                    g.fill_round(r, ui::R_SMALL, ui::ghost_fill(t, st.hover));
                }
                if live && keys_at == Some(i) {
                    ui::focus_ring(g, rect(r.left + 2.0, r.top + 2.0, r.right - r.left - 4.0, r.bottom - r.top - 4.0), ui::R_SMALL - 2.0);
                }
                theme_dot(g, r.left + 8.0, (r.top + r.bottom) / 2.0, LIST_DOT, id);
                let nx = r.left + 8.0 + LIST_DOT + 10.0;
                ui::label(g, id.label(), &g.fonts.body, rect(nx, r.top, r.right - 28.0 - nx, line), rgb(t.text), Align::Left);
                if on {
                    g.text(&[0xE73E], &g.fonts.body_icons, rect(r.right - 26.0, r.top, 20.0, line), rgb(theme::reading(t.accent, t.text, &[t.popup])), Align::Center);
                }
            }
        }
        g.pop_fade();
        e < 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both columns of the list have themes in them, and every theme's place fits a chip's code.
    #[test]
    fn every_theme_is_in_a_column() {
        let dark = ThemeId::PICKER.into_iter().filter(|id| id.theme().dark).count();
        assert!(dark > 0 && dark < ThemeId::PICKER.len());
        assert!(ThemeId::PICKER.len() <= 16);
    }

    #[test]
    fn arrow_keys_stay_in_their_column() {
        for i in 0..ThemeId::PICKER.len() {
            let dark = |i: usize| ThemeId::PICKER[i].theme().dark;
            assert_eq!(dark(theme_by_key(i, VK_UP)), dark(i));
            assert_eq!(dark(theme_by_key(i, VK_DOWN)), dark(i));
            assert!(dark(theme_by_key(i, VK_LEFT)));
            assert!(!dark(theme_by_key(i, VK_RIGHT)));
        }
    }
}
