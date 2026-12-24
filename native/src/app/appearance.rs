//! Settings' Appearance (2026-12-24, layout A of the mockups: "a bit cluttered"): one set of controls for both kinds
//! of window. A segment says whose theme it is (explorer or viewer windows), a small window under it shows that theme
//! as it is now, and a row of circles picks another. The rest follow in two columns. In a search the same settings are
//! plain rows, both kinds of window's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use super::page::{CHIPS_ANY, CHIPS_DARK, CHIPS_LIGHT, CHIPS_VIEWER, ROW_H, Rows, Section, Setting, right_part};
use super::revert::{REVERT_ROOM, Revert};
use super::welcomemock::{COAST, ROCKS, TREE};
use super::*;
use crate::gfx::{row, tsr};
use crate::theme::{self, Theme, ThemeId};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

/// The preview's corners.
const PREVIEW_R: f32 = 12.0;
/// The circles, the widest first: their size and the gap between them. The first that leaves room for the theme's name
/// is used.
const CIRCLES: [(f32, f32); 3] = [(30.0, 10.0), (26.0, 8.0), (24.0, 7.0)];
/// The settings in the left column, then the right one's (`look_row`).
const LOOK_ROWS: usize = 8;
/// The least width two columns fit in.
const TWO_COLUMNS: f32 = 540.0;

/// Whose theme a set of circles picks.
fn whose(viewer: bool) -> &'static str {
    if viewer { "Viewer windows" } else { "Explorer windows" }
}

/// How wide the circles are on one line: the dark ones, a line, the light ones.
fn circles_width((d, gap): (f32, f32)) -> f32 {
    let n = ThemeId::PICKER.len() as f32;
    n * d + (n - 2.0) * gap + separator(gap)
}

/// The room between the dark circles and the light ones, the line in its middle.
fn separator(gap: f32) -> f32 {
    gap * 2.0 + 9.0
}

/// The part of a bitmap that fills `dest` without stretching it.
fn cover(bmp: &ID2D1Bitmap1, dest: D2D_RECT_F) -> D2D_RECT_F {
    let size = unsafe { bmp.GetPixelSize() };
    let (iw, ih) = (size.width as f32, size.height as f32);
    let k = ((dest.right - dest.left) / iw).max((dest.bottom - dest.top) / ih);
    let (w, h) = ((dest.right - dest.left) / k, (dest.bottom - dest.top) / k);
    rect((iw - w) / 2.0, (ih - h) / 2.0, w, h)
}

/// The preview's photos (the welcome's), decoded once on a thread when the page first shows.
static PHOTOS: OnceLock<Mutex<[Option<crate::imaging::Decoded>; 3]>> = OnceLock::new();
/// They're all decoded, or never will be.
static PHOTOS_DONE: AtomicBool = AtomicBool::new(false);

fn load_photos() {
    if PHOTOS.set(Mutex::new([None, None, None])).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("theme-photos".into()).spawn(|| {
        use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Ok(f) = unsafe { CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) } {
            for (i, bytes) in super::welcome::PHOTOS.into_iter().enumerate() {
                // The coast is the one shown large.
                let w = if i == COAST { 1000 } else { 160 };
                match crate::imaging::decode_memory_srgb(&f, bytes, w, w * 3 / 4) {
                    Ok(d) => {
                        if let Some(Ok(mut o)) = PHOTOS.get().map(|m| m.lock()) {
                            o[i] = Some(d);
                        }
                    }
                    Err(e) => crate::trace::mark(format!("theme preview photo {i}: {e}")),
                }
            }
        }
        PHOTOS_DONE.store(true, Ordering::Release);
    });
    if spawned.is_err() {
        PHOTOS_DONE.store(true, Ordering::Release);
    }
}

/// The page's bitmaps of them (made on its device once decoded), and whether they're all there is to come.
#[derive(Default)]
pub(super) struct Photos {
    bitmaps: [Option<ID2D1Bitmap1>; 3],
    done: bool,
}

impl App {
    fn appearance_shown(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.shows(Section::Appearance))
    }

    /// Before the frame begins: the preview's photos onto the device, once decoded.
    pub(super) fn prepare_theme_photos(&mut self, g: &Gfx) {
        if !self.appearance_shown() {
            return;
        }
        load_photos();
        let Some(photos) = self.page.as_mut().map(|p| &mut p.theme_photos).filter(|p| !p.done) else { return };
        // Asked before they're looked at: one decoded in between is still taken next frame.
        let done = PHOTOS_DONE.load(Ordering::Acquire);
        if let Some(Ok(d)) = PHOTOS.get().map(|m| m.lock()) {
            for (bmp, px) in photos.bitmaps.iter_mut().zip(d.iter()) {
                if let (None, Some(px)) = (&bmp, px) {
                    *bmp = g.bitmap(px.width, px.height, &px.frames[0].pixels).ok();
                }
            }
        }
        photos.done = done;
    }

    /// The preview's photos are still decoding: the frames keep coming until they're in.
    pub(super) fn theme_photos_due(&self) -> bool {
        self.appearance_shown() && self.page.as_ref().is_some_and(|p| !p.theme_photos.done)
    }

    // --- The page ----------------------------------------------------------------------------------

    pub(super) fn page_appearance(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, open: bool) {
        if rows.searching() {
            for viewer in [false, true] {
                self.theme_found(g, rows, viewer, open);
            }
            for i in 0..LOOK_ROWS {
                self.look_row(g, rows, i, open);
            }
            return;
        }
        let viewer = self.page.as_ref().is_some_and(|p| p.theme_viewer);
        self.theme_head(g, rows, viewer, open);
        // As tall as leaves the rest in sight.
        let under = if self.circles_beside(g, rows.w, viewer).is_none() { CIRCLES[0].0 + 8.0 } else { 0.0 };
        let rest = tsr(32.0) + 14.0 + 78.0 + under + tsr(ROW_H) * (LOOK_ROWS / 2) as f32 + 30.0;
        let h = (view.bottom - view.top - rest).clamp(160.0, tsr(236.0));
        let r = rect(rows.x, g.snap(rows.y), rows.w, g.snap(h));
        self.theme_preview(g, r, viewer);
        rows.y = r.bottom + 18.0;
        self.theme_picks(g, rows, viewer, open);
        rows.y += 20.0;
        // The rest, in two columns where they fit.
        let (x, w) = (rows.x, rows.w);
        if w < TWO_COLUMNS * crate::gfx::ts().max(1.0) {
            for i in 0..LOOK_ROWS {
                self.look_row(g, rows, i, open);
            }
            return;
        }
        let gap = (w * 0.07).round().clamp(32.0, 56.0);
        let col = ((w - gap) / 2.0).floor();
        for i in 0..LOOK_ROWS / 2 {
            let y = rows.y;
            (rows.x, rows.w) = (x, col);
            self.look_row(g, rows, i, open);
            let left = rows.y;
            (rows.x, rows.y) = (x + w - col, y);
            self.look_row(g, rows, i + LOOK_ROWS / 2, open);
            rows.y = rows.y.max(left);
        }
        (rows.x, rows.w) = (x, w);
    }

    /// One of the settings under the theme's.
    fn look_row(&mut self, g: &Gfx, rows: &mut Rows, i: usize, open: bool) {
        const STEPPER: f32 = 144.0 + REVERT_ROOM;
        match i {
            0 => {
                rows.keys("font bigger smaller larger zoom scale");
                let r = rows.row_room(g, "Text size", "", STEPPER, 0.0);
                self.text_size_stepper(g, right_part(r, 120.0, 30.0), open);
            }
            1 => {
                rows.keys("bigger smaller larger zoom scale dpi");
                let r = rows.row_room(g, "Interface size", "", STEPPER, 0.0);
                self.ui_scale_stepper(g, right_part(r, 120.0, 30.0), open);
            }
            2 => {
                rows.keys("row height padding density compact comfortable line gap room between rows lists menus sidebar");
                let r = rows.row_room(g, "Spacing", "", STEPPER, 0.0);
                self.spacing_stepper(g, right_part(r, 120.0, 30.0), open);
            }
            // A switch since 3.1.41.0: Acrylic was the drop-down's only choice besides Off.
            3 => {
                rows.keys("transparency transparent blur backdrop mica");
                let on = self.settings.backdrop == settings::Backdrop::Acrylic;
                self.switch_setting(g, rows, "Acrylic background", "", Setting::Backdrop, on, open);
            }
            4 => {
                rows.keys("alternating row colours stripes rows colors zebra files and folders details");
                self.switch_setting(g, rows, "Striped file list", "", Setting::Stripes, self.settings.explorer_stripes, open);
            }
            5 => {
                rows.keys("alternating row colours stripes rows colors zebra browse pane");
                self.switch_setting(g, rows, "Striped sidebar", "", Setting::SidebarStripes, self.settings.sidebar_stripes, open);
            }
            6 => {
                rows.keys("window drag move grab top tabs empty bar above");
                self.switch_setting(g, rows, "Separate title bar", "", Setting::TitleBar, self.settings.title_bar, open);
            }
            // Off by default: the icon alone at an explorer window's top left.
            _ => {
                rows.keys("wordmark logo show");
                self.switch_setting(g, rows, "Looker name in the title bar", "", Setting::TitleWordmark, self.settings.title_wordmark, open);
            }
        }
    }

    /// A search's rows for one kind of window's theme: each says which windows it's for.
    fn theme_found(&mut self, g: &Gfx, rows: &mut Rows, viewer: bool, open: bool) {
        let (which, setting, on) = self.theme_follow(viewer);
        rows.keys("theme dark mode light mode folders photo");
        self.switch_setting(g, rows, "Match Windows", which, setting, on, open);
        rows.keys("theme dark light midnight grey gray darkroom paper plum ultraviolet lagoon slate mist sage lilac blossom purple violet blue teal green pink colours colors");
        let size = CIRCLES.into_iter().find(|s| circles_width(*s) <= rows.w).unwrap_or(CIRCLES[2]);
        let lines = (circles_width(size) / rows.w).ceil();
        let r = rows.row_with(g, &format!("{which}' theme"), "", lines * size.0 + (lines - 1.0) * size.1);
        self.theme_circles(g, r.left, r.bottom, rows.w, size, viewer, open);
        self.theme_revert(g, right_part(r, 28.0, 28.0), viewer, open);
    }

    /// Whose theme it is, the setting that matches it to Windows, and whether it's on.
    fn theme_follow(&self, viewer: bool) -> (&'static str, Setting, bool) {
        let s = &self.settings;
        if viewer { (whose(true), Setting::ViewerThemeFollow, s.viewer_theme.follow) } else { (whose(false), Setting::ThemeFollow, s.theme_follow) }
    }

    /// The line over the preview: whose theme it is, and Match Windows.
    fn theme_head(&mut self, g: &Gfx, rows: &mut Rows, viewer: bool, open: bool) {
        const INSET: f32 = 3.0;
        let t = theme::raised();
        let h = tsr(32.0);
        let tile = |w: bool| (g.measure(&wide(whose(w)), &g.fonts.body) + 24.0).ceil();
        let widths = [tile(false), tile(true)];
        // Narrower than their names in a very small window.
        let k = ((rows.w - INSET * 2.0) / (widths[0] + widths[1])).min(1.0);
        let track = rect(rows.x, g.snap(rows.y), (widths[0] + widths[1]) * k + INSET * 2.0, h);
        g.fill_round(track, ui::CONTROL_R + 1.0, ui::control_fill_at(t, 0.0));
        let mut x = track.left + INSET;
        for (i, w) in widths.into_iter().enumerate() {
            let b = rect(x, track.top + INSET, w * k, h - INSET * 2.0);
            x = b.right;
            let id = Hit::ThemeWindows(i as u8);
            let on = viewer == (i == 1);
            if open {
                self.hits.add(id, b);
            }
            self.a11y_mark(id, super::a11y::Mark::Selected(on));
            let st = self.state(id, open);
            if on {
                g.fill_round(b, ui::R_SMALL, ui::current_fill(t));
            }
            let ink = if on { rgb(t.text) } else { theme::mix(t.label, t.text, st.hover) };
            ui::label(g, whose(i == 1), &g.fonts.body, rect(b.left + 6.0, b.top, (w * k - 12.0).max(0.0), b.bottom - b.top), ink, Align::Center);
        }
        let label = wide("Match Windows");
        let lw = g.measure(&label, &g.fonts.body).ceil() + 1.0;
        let mw = lw + 10.0 + ui::SWITCH_W;
        rows.y = track.bottom;
        let mut line = rect(rows.x + rows.w - mw, track.top, mw, h);
        if line.left - REVERT_ROOM < track.right + 8.0 {
            // No room beside it: a line of its own.
            line = rect(rows.x, track.bottom + 6.0, rows.w, h);
            rows.y = line.bottom;
        }
        rows.y += 14.0;
        g.text(&label, &g.fonts.body, rect(line.left, line.top, lw, h), rgb(t.text), Align::Left);
        let (_, setting, on) = self.theme_follow(viewer);
        self.switch_only(g, line, setting, on, open);
    }

    /// Shows the other kind of window's theme.
    pub(super) fn show_theme_windows(&mut self, viewer: bool) {
        if self.page.as_ref().is_none_or(|p| p.theme_viewer == viewer) {
            return;
        }
        self.begin_switch_fade();
        if let Some(p) = &mut self.page {
            p.theme_viewer = viewer;
            p.theme_seen = None;
        }
        self.invalidate();
    }

    /// The themes picked for one kind of window: one, or (matching Windows) its dark one and its light one.
    fn themes_picked(&self, viewer: bool) -> Vec<ThemeId> {
        let (s, vt) = (&self.settings, &self.settings.viewer_theme);
        match (viewer, if viewer { vt.follow } else { s.theme_follow }) {
            (false, false) => vec![s.theme],
            (false, true) => vec![s.theme_dark, s.theme_light],
            (true, false) => vec![vt.theme],
            (true, true) => vec![vt.dark, vt.light],
        }
    }

    /// The size of the circles beside the theme's name in `w`, with room for the longest name so they stay put as one is
    /// picked. None: they go under it.
    fn circles_beside(&self, g: &Gfx, w: f32, viewer: bool) -> Option<(f32, f32)> {
        let fmt = &g.fonts.page_title;
        let longest = |dark: Option<bool>| {
            let of = ThemeId::PICKER.into_iter().filter(|id| dark.is_none_or(|d| id.theme().dark == d));
            of.map(|id| g.measure(&wide(id.label()), fmt)).fold(0.0, f32::max)
        };
        let need = if self.theme_follow(viewer).2 { longest(Some(true)) + longest(Some(false)) + g.measure(&wide(" and "), fmt) + 8.0 } else { longest(None) };
        let need = need.ceil() + REVERT_ROOM + 16.0;
        CIRCLES.into_iter().find(|s| circles_width(*s) + need <= w)
    }

    /// The picked theme's name and the circles on one line, or the circles under it where they don't fit.
    fn theme_picks(&mut self, g: &Gfx, rows: &mut Rows, viewer: bool, open: bool) {
        let t = theme::raised();
        let fmt = &g.fonts.page_title;
        let picked = self.themes_picked(viewer);
        let name = picked.iter().map(|id| id.label()).collect::<Vec<_>>().join(" and ");
        let beside = self.circles_beside(g, rows.w, viewer);
        let line = rect(rows.x, rows.y, rows.w, tsr(40.0));
        let w = (g.measure(&wide(&name), fmt).ceil() + 1.0).min(rows.w - REVERT_ROOM);
        g.text(&wide(&name), fmt, rect(line.left, line.top, w, line.bottom - line.top), rgb(t.text), Align::Left);
        self.theme_revert(g, rect(line.left + w + 6.0, (line.top + line.bottom) / 2.0 - 14.0, 28.0, 28.0), viewer, open);
        rows.y = match beside {
            Some(size) => {
                let cw = circles_width(size);
                self.theme_circles(g, rows.x + rows.w - cw, (line.top + line.bottom - size.0) / 2.0, cw, size, viewer, open);
                line.bottom
            }
            None => {
                let size = CIRCLES.into_iter().find(|s| circles_width(*s) <= rows.w).unwrap_or(CIRCLES[2]);
                self.theme_circles(g, rows.x, line.bottom + 2.0, rows.w, size, viewer, open) + 6.0
            }
        };
    }

    /// The button back to the default theme at `b`, for the first of its themes that isn't at its own.
    fn theme_revert(&mut self, g: &Gfx, b: D2D_RECT_F, viewer: bool, open: bool) {
        let kind = if viewer { CHIPS_VIEWER } else { 0 };
        let side = if !self.theme_follow(viewer).2 {
            CHIPS_ANY
        } else if self.can_revert(Revert::Theme(kind | CHIPS_DARK)) {
            CHIPS_DARK
        } else {
            CHIPS_LIGHT
        };
        self.revert_at(g, b, Revert::Theme(kind | side), open);
    }

    /// The themes as circles, half the list's colour and half the accent: the dark ones, a line, the light ones, on as
    /// many lines as they need in `w`. The picked ones are ringed. Returns the last line's bottom.
    #[allow(clippy::too_many_arguments)]
    fn theme_circles(&mut self, g: &Gfx, left: f32, top: f32, w: f32, (d, gap): (f32, f32), viewer: bool, open: bool) -> f32 {
        let card = theme::raised();
        let kind = if viewer { CHIPS_VIEWER } else { 0 };
        let follow = self.theme_follow(viewer).2;
        let picked = self.themes_picked(viewer);
        let (mut x, mut y) = (left, top);
        let mut last_dark = None;
        for (i, id) in ThemeId::PICKER.into_iter().enumerate() {
            let own = id.theme();
            if let Some(was) = last_dark {
                let room = if was == own.dark { gap } else { separator(gap) };
                if x + room + d > left + w + 0.5 {
                    (x, y) = (left, y + d + gap);
                } else {
                    if was != own.dark {
                        g.fill(rect(g.snap(x + room / 2.0), g.snap(y + (d - 22.0) / 2.0), g.px(), 22.0), rgb(card.divider));
                    }
                    x += room;
                }
            }
            last_dark = Some(own.dark);
            let c = rect(g.snap(x), g.snap(y), d, d);
            x += d;
            let side = match (follow, own.dark) {
                (false, _) => CHIPS_ANY,
                (true, true) => CHIPS_DARK,
                (true, false) => CHIPS_LIGHT,
            };
            let hit = Hit::ThemeChip(kind | side | i as u8);
            let on = picked.contains(&id);
            if open {
                // Half the gaps too, so there's no dead space between them.
                self.hits.add(hit, rect(c.left - gap / 2.0, c.top - gap / 2.0, d + gap, d + gap));
            }
            self.a11y_mark(hit, super::a11y::Mark::Selected(on));
            let st = self.state(hit, open);
            let (cx, cy, r) = (c.left + d / 2.0, c.top + d / 2.0, d / 2.0);
            g.fill_round(c, r, rgb(own.sidebar));
            // The accent's half: the bottom right.
            let half: Vec<(f32, f32)> = (0..=32).map(|k| (-45.0 + 180.0 * k as f32 / 32.0_f32).to_radians()).map(|a| (cx + r * a.cos(), cy + r * a.sin())).collect();
            g.fill_polygon(&half, rgb(own.accent));
            ui::stroke(g, c, r, crate::gfx::rgba(card.ink, 0.22));
            let grown = |by: f32| rect(c.left - by, c.top - by, d + by * 2.0, d + by * 2.0);
            if on {
                g.outline_round(grown(4.0), r + 4.0, rgb(card.accent), 2.0);
            } else if st.hover > 0.0 {
                g.outline_round(grown(3.5), r + 3.5, crate::gfx::rgba(card.ink, 0.4 * st.hover), 1.5);
            }
        }
        y + d
    }

    // --- The preview -------------------------------------------------------------------------------

    /// The window in miniature, in the theme picked for it (matching Windows: the one just picked, else the one in use).
    fn theme_preview(&mut self, g: &Gfx, r: D2D_RECT_F, viewer: bool) {
        let seen = self.page.as_ref().and_then(|p| p.theme_seen).filter(|id| self.themes_picked(viewer).contains(id));
        let own = seen.unwrap_or(self.settings.window_theme(viewer)).theme();
        let photos = self.page.as_ref().map(|p| p.theme_photos.bitmaps.clone()).unwrap_or_default();
        // A picture, not a list: its words aren't a screen reader's.
        let texts = g.texts.take();
        g.with_round_clip(r, PREVIEW_R, || {
            if viewer {
                viewer_preview(g, r, own, &photos, self.settings.checkerboard);
            } else {
                explorer_preview(g, r, own, &photos, self.settings.explorer_stripes, self.settings.sidebar_stripes);
            }
        });
        *g.texts.borrow_mut() = texts;
        ui::stroke(g, r, PREVIEW_R, rgb(theme::raised().divider));
    }
}

/// An explorer window: the sidebar, a list with one photo picked, and that photo beside it. A narrow one leaves the photo
/// out, then the sidebar.
fn explorer_preview(g: &Gfx, r: D2D_RECT_F, own: &Theme, photos: &[Option<ID2D1Bitmap1>; 3], stripes: bool, side_stripes: bool) {
    const PICKED: &str = "Coast at dusk.jpeg";
    let w = r.right - r.left;
    let picked = theme::picked_in(own);
    let line = row(28.0);
    let side_w = if w >= 380.0 { (w * 0.215).round().clamp(112.0, 170.0) } else { 0.0 };
    let photo_w = if w >= 500.0 { (w * 0.345).round().clamp(170.0, 280.0) } else { 0.0 };
    g.fill(r, rgb(own.sidebar));
    // The sidebar.
    if side_w > 0.0 {
        g.fill(D2D_RECT_F { right: r.left + side_w, ..r }, rgb(own.pane));
        for (i, name) in ["Pictures", "Holiday", "Projects", "Downloads", "Documents", "Music", "Videos"].into_iter().enumerate() {
            let b = rect(r.left + 10.0, r.top + 14.0 + i as f32 * line, side_w - 20.0, line);
            if i == 1 {
                g.fill_round(b, ui::R_SMALL, rgb(picked));
            } else if side_stripes && i % 2 == 1 {
                g.fill_round(b, ui::R_SMALL, rgb(theme::pane_stripe_of(own)));
            }
            g.text(&[0xE8B7], &g.fonts.body_icons, rect(b.left + 6.0, b.top, 22.0, line), rgb(if i == 1 { theme::reading(own.accent, own.text, &[picked]) } else { own.accent }), Align::Center);
            ui::label(g, name, &g.fonts.body, rect(b.left + 34.0, b.top, (b.right - b.left - 38.0).max(0.0), line), rgb(own.text), Align::Left);
        }
        g.fill(rect(r.left + side_w, r.top, g.px(), r.bottom - r.top), rgb(own.divider));
    }
    // The list.
    let list = rect(r.left + side_w + 10.0, r.top + 10.0, w - side_w - photo_w - 20.0, r.bottom - r.top);
    let (left, right) = (list.left + 10.0, list.right - 10.0);
    let head = tsr(26.0);
    g.text(&wide("Name"), &g.fonts.caption, rect(left, list.top, right - left, head), rgb(own.label), Align::Left);
    g.text(&wide("Size"), &g.fonts.caption, rect(left, list.top, right - left, head), rgb(own.label), Align::Right);
    let files = [("Edits", None, ""), ("Autumn tree.jpeg", Some(TREE), "13.6 MB"), (PICKED, Some(COAST), "8.1 MB"), ("Red rocks.jpeg", Some(ROCKS), "7.9 MB"), ("Notes.txt", None, "2 KB")];
    for (i, (name, photo, size)) in files.into_iter().enumerate() {
        let b = rect(list.left, list.top + head + 2.0 + i as f32 * line, list.right - list.left, line);
        let on = name == PICKED;
        if on {
            g.fill_round(b, ui::R_SMALL, rgb(picked));
        } else if stripes && i % 2 == 1 {
            g.fill_round(b, ui::R_SMALL, rgb(own.stripe));
        }
        let icon = rect(left, (b.top + b.bottom) / 2.0 - 9.0, 24.0, 18.0);
        match photo.map(|p| &photos[p]) {
            Some(Some(bmp)) => g.with_round_clip(icon, 3.0, || g.draw_bitmap_part(bmp, icon, cover(bmp, icon), 1.0)),
            Some(None) => g.fill_round(icon, 3.0, rgb(own.track)),
            None if size.is_empty() => g.text(&[0xE8B7], &g.fonts.body_icons, icon, rgb(own.accent), Align::Center),
            None => g.text(&[0xE8A5], &g.fonts.body_icons, icon, rgb(own.icon), Align::Center),
        }
        let ink = if on { theme::reading(own.label, own.text, &[picked]) } else { own.label };
        let sw = g.measure(&wide(size), &g.fonts.caption).ceil() + 1.0;
        g.text(&wide(size), &g.fonts.caption, rect(right - sw, b.top, sw, line), rgb(ink), Align::Right);
        let nx = icon.right + 10.0;
        ui::label(g, name, &g.fonts.body, rect(nx, b.top, (right - sw - 10.0 - nx).max(0.0), line), rgb(own.text), Align::Left);
    }
    // The photo.
    if photo_w > 0.0 {
        let pane = D2D_RECT_F { left: r.right - photo_w, ..r };
        g.fill(pane, rgb(own.content));
        g.fill(rect(pane.left, r.top, g.px(), r.bottom - r.top), rgb(own.divider));
        let foot = tsr(20.0);
        let at = D2D_RECT_F { left: pane.left + 14.0, top: r.top + 14.0, right: r.right - 14.0, bottom: r.bottom - 18.0 - foot };
        match &photos[COAST] {
            Some(bmp) => g.with_round_clip(at, 6.0, || g.draw_bitmap_part(bmp, at, cover(bmp, at), 1.0)),
            None => g.fill_round(at, 6.0, rgb(own.track)),
        }
        ui::label(g, PICKED, &g.fonts.caption, rect(at.left, at.bottom + 8.0, at.right - at.left, foot), rgb(own.label), Align::Left);
    }
}

/// A viewer window: the file's name along the top and the photo on the theme's checkerboard (or its plain colour).
fn viewer_preview(g: &Gfx, r: D2D_RECT_F, own: &Theme, photos: &[Option<ID2D1Bitmap1>; 3], checkerboard: bool) {
    const SQUARE: f32 = 8.0;
    let bar = D2D_RECT_F { bottom: r.top + tsr(28.0), ..r };
    let page = D2D_RECT_F { top: bar.bottom, ..r };
    let (pw, ph) = (page.right - page.left, page.bottom - page.top);
    let h = ph - 28.0;
    let w = (h * 4.0 / 3.0).min(pw - 28.0);
    let photo = rect(g.snap(page.left + (pw - w) / 2.0), g.snap(page.top + 14.0), w.round(), h.round());
    g.fill(page, rgb(own.checker[0]));
    if checkerboard {
        for y in 0..(ph / SQUARE).ceil() as i32 {
            for x in (y % 2..(pw / SQUARE).ceil() as i32).step_by(2) {
                let s = rect(page.left + x as f32 * SQUARE, page.top + y as f32 * SQUARE, SQUARE, SQUARE);
                let hidden = s.left >= photo.left && s.right <= photo.right && s.top >= photo.top && s.bottom <= photo.bottom;
                if !hidden {
                    g.fill(s, rgb(own.checker[1]));
                }
            }
        }
    }
    g.fill(bar, rgb(own.content));
    g.text(&wide("Coast at dusk.jpeg"), &g.fonts.caption, bar, rgb(own.text), Align::Center);
    match &photos[COAST] {
        Some(bmp) => g.draw_bitmap_part(bmp, photo, cover(bmp, photo), 1.0),
        None => g.fill(photo, rgb(own.track)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dark themes come first and the light ones after, so one line between them parts them.
    #[test]
    fn dark_circles_then_light() {
        let dark: Vec<bool> = ThemeId::PICKER.into_iter().map(|id| id.theme().dark).collect();
        assert_eq!(dark.windows(2).filter(|w| w[0] != w[1]).count(), 1);
        assert!(dark[0]);
    }

    /// The narrowest Settings card on a window of the default size fits the circles on one line.
    #[test]
    fn circles_fit() {
        assert!(circles_width(CIRCLES[2]) < TWO_COLUMNS);
        assert!(CIRCLES.windows(2).all(|c| circles_width(c[0]) > circles_width(c[1])));
    }
}
