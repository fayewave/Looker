//! The Looker windows drawn on the welcome's pages (welcome.rs): the explorer whose files a pointer double-clicks
//! open (page 2), and the features' pictures (page 3). Drawn, not screenshots, so they're sharp at any size, with a
//! larger interface than Looker's own so they read at a glance. Every length is in `em`s, the
//! interface's text size, as in the mockup they come from (brand/mockups/welcome-editor).

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::{DWRITE_FONT_WEIGHT, IDWriteTextFormat};

use super::*;
use crate::gfx::rgba;
use crate::motion;

const WIN: u32 = 0x08080D;
const SIDE: u32 = 0x05050A;
const EDGE: u32 = 0x34374A;
const TAB: u32 = 0x131A3C;
const TEXT: u32 = 0xE4E5E9;
const LABEL: u32 = 0xAEB0B5;
const DIM: u32 = 0x94959D;
const ACCENT: u32 = 0x3252FF;
const PICKED: u32 = 0x14214E;

// Lucide's icons in Looker's icon font (scripts/icons/icons.tsv).
const BACK: u16 = 0xE72B;
const FORWARD: u16 = 0xE72A;
const UP: u16 = 0xE74A;
const CHEVRON_LEFT: u16 = 0xE76B;
const CHEVRON_RIGHT: u16 = 0xE76C;
const PENCIL: u16 = 0xE70F;
const TRASH: u16 = 0xE74D;
const MONITOR: u16 = 0xE7F4;
const SEARCH: u16 = 0xE721;

/// The welcome's photos, as `Welcome::photos` holds them.
pub(super) const COAST: usize = 0;
pub(super) const ROCKS: usize = 1;
pub(super) const TREE: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Photo(usize),
    Video(usize),
    Folder,
    /// A badge with these letters.
    Badge(&'static str, u32),
}

const PDF: Kind = Kind::Badge("PDF", 0xC93A35);
const DOC: Kind = Kind::Badge("DOC", 0x2B62C4);
const XLS: Kind = Kind::Badge("XLS", 0x1F8A50);
const RAW: Kind = Kind::Badge("RAW", 0x7A4FC9);
const MODEL: Kind = Kind::Badge("3D", 0xB8691D);

/// Page 2's files: name, size, kind, whether the pointer opens it.
const FILES: [(&str, &str, Kind, bool); 5] = [
    ("Autumn tree.jpeg", "13.6 MB", Kind::Photo(TREE), true),
    ("Coast at dusk.jpeg", "8.1 MB", Kind::Photo(COAST), false),
    ("Red rocks.mp4", "41.5 MB", Kind::Video(ROCKS), true),
    ("House plans.pdf", "2.4 MB", PDF, true),
    ("Budget.xlsx", "86 KB", XLS, false),
];

/// Page 3's features, in order: the name, what it does.
pub(super) const FEATURES: [(&str, &str); 4] = [
    ("Search everything", "Looker keeps its own index, so results appear as you type."),
    ("Quick preview", "Press Space to look at a photo, video or document without opening it."),
    ("Split view", "Drag a tab to any edge to split the window, or out into a window of its own."),
    ("Open everything", "Photos, videos, PDFs, Office files and 3D models open in a fast viewer as soon as you double-click them."),
];

/// Page 2's picture is this many times as wide as it's tall.
pub(super) const DEMO_ASPECT: f32 = 980.0 / 520.0;
/// A feature's picture is this many ems tall.
pub(super) const PICTURE_H: f32 = 21.3;
/// How tall the row with the arrows and the folder is, in ems.
const CRUMBS: f32 = 2.8;

// The pointer's round, in seconds from its start: over the row, pressed, the window opening, the pointer away, the
// window closing, the end.
const OVER: f32 = 0.7;
const PRESS: f32 = 1.15;
const OPEN: f32 = 1.48;
const AWAY: f32 = 1.88;
const SHUT: f32 = 4.78;
const ROUND: f32 = 5.23;
/// Before the first round.
const LEAD: f32 = 0.9;

/// Where page 2's animation is at `t` seconds: the file it's on, seconds into its round, whether this is the first.
fn round_at(t: f32) -> Option<(usize, f32)> {
    let t = t - LEAD;
    if t < 0.0 {
        return None;
    }
    let opens: Vec<usize> = (0..FILES.len()).filter(|&i| FILES[i].3).collect();
    Some((opens[(t / ROUND) as usize % opens.len()], t % ROUND))
}

/// Something on page 2's picture is moving at `t` (it rests while a file is open).
pub(super) fn demo_moving(t: f32) -> bool {
    round_at(t).is_none_or(|(_, u)| u < AWAY + 0.9 || u >= SHUT)
}

fn text_format(g: &Gfx, size: f32, strong: bool) -> Option<IDWriteTextFormat> {
    thread_local! {
        static FONTS: std::cell::RefCell<HashMap<(u32, bool), Option<IDWriteTextFormat>>> = std::cell::RefCell::new(HashMap::new());
    }
    FONTS.with(|f| f.borrow_mut().entry(((size * 8.0).round() as u32, strong)).or_insert_with(|| g.text.inter(size, DWRITE_FONT_WEIGHT(if strong { 600 } else { 500 })).ok()).clone())
}

fn icon_format(g: &Gfx, size: f32) -> Option<IDWriteTextFormat> {
    thread_local! {
        static ICONS: std::cell::RefCell<HashMap<u32, Option<IDWriteTextFormat>>> = std::cell::RefCell::new(HashMap::new());
    }
    ICONS.with(|f| f.borrow_mut().entry((size * 8.0).round() as u32).or_insert_with(|| g.text.icons_at(size).ok()).clone())
}

/// `bmp` filling `r`, its middle kept.
fn cover(g: &Gfx, bmp: &ID2D1Bitmap1, r: D2D_RECT_F) {
    let s = unsafe { bmp.GetPixelSize() };
    let (iw, ih) = (s.width as f32, s.height as f32);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let k = (iw / w).min(ih / h);
    let (sw, sh) = (w * k, h * k);
    g.draw_bitmap_part(bmp, r, rect((iw - sw) / 2.0, (ih - sh) / 2.0, sw, sh), 1.0);
}

/// Draws a mock window's parts at one text size.
pub(super) struct Mock<'a> {
    pub g: &'a Gfx,
    pub em: f32,
    pub photos: &'a [Option<ID2D1Bitmap1>],
    /// Looker's mark and wordmark.
    pub mark: Option<ID2D1Bitmap1>,
    pub word: Option<ID2D1Bitmap1>,
}

impl Mock<'_> {
    fn at(&self, em: f32) -> Mock<'_> {
        Mock { g: self.g, em, photos: self.photos, mark: self.mark.clone(), word: self.word.clone() }
    }

    fn text(&self, s: &str, size: f32, strong: bool, r: D2D_RECT_F, c: u32, align: Align) {
        if let Some(f) = text_format(self.g, size * self.em, strong) {
            self.g.text(&wide(s), &f, r, rgb(c), align);
        }
    }

    fn text_w(&self, s: &str, strong: bool) -> f32 {
        text_format(self.g, self.em, strong).map_or(0.0, |f| self.g.measure(&wide(s), &f).ceil() + 1.0)
    }

    /// Icon `glyph`, `size` ems square, its middle at (cx, cy).
    fn icon(&self, glyph: u16, size: f32, cx: f32, cy: f32, c: u32) {
        let s = size * self.em;
        if let Some(f) = icon_format(self.g, s) {
            self.g.text(&[glyph], &f, rect(cx - s, cy - s, 2.0 * s, 2.0 * s), rgb(c), Align::Center);
        }
    }

    fn logo(&self, bmp: &Option<ID2D1Bitmap1>, x: f32, cy: f32, h: f32) {
        if let Some(b) = bmp {
            let s = unsafe { b.GetPixelSize() };
            let w = h * s.width as f32 / s.height as f32;
            self.g.draw_bitmap(b, rect(x, cy - h / 2.0, w, h), 1.0);
        }
    }

    fn photo(&self, i: usize, r: D2D_RECT_F) {
        match self.photos.get(i).and_then(Option::as_ref) {
            Some(b) => cover(self.g, b, r),
            None => self.g.fill(r, rgb(0x14151F)),
        }
    }

    /// A file's picture, `w` x `h` ems, its middle at (cx, cy).
    fn thumb(&self, kind: Kind, cx: f32, cy: f32, w: f32, h: f32) {
        let e = self.em;
        let r = rect(cx - w * e / 2.0, cy - h * e / 2.0, w * e, h * e);
        match kind {
            Kind::Photo(i) | Kind::Video(i) => {
                self.g.with_round_clip(r, 0.3 * e, || self.photo(i, r));
                if matches!(kind, Kind::Video(_)) {
                    let (pw, ph) = (0.65 * e, 0.8 * e);
                    for (d, c) in [(0.06 * e, rgba(0, 0.45)), (0.0, rgb(0xFFFFFF))] {
                        self.g.fill_polygon(&[(cx - pw / 2.0 + d, cy - ph / 2.0 + d), (cx + pw / 2.0 + d, cy + d), (cx - pw / 2.0 + d, cy + ph / 2.0 + d)], c);
                    }
                }
            }
            Kind::Folder => welcome::yellow_folder(self.g, cx, cy, 1.25 * e / 16.0, 1.0),
            Kind::Badge(label, c) => {
                let (bw, bh) = ((0.75 * label.len() as f32 + 0.35).max(2.0) * 0.8 * e, 1.75 * e);
                let b = rect(cx - bw / 2.0, cy - bh / 2.0, bw, bh);
                self.g.fill_round(b, 0.25 * e, rgb(c));
                self.text(label, 0.65, true, b, 0xFFFFFF, Align::Center);
            }
        }
    }

    /// The strip of tabs, `w` wide, with `name`'s in it, and the tab's colour fading out over the `glow` below it; the
    /// strip's height. The fade starts a little up behind the strip and the tab's foot ends a little down in it, both in
    /// the tab's own colour: meeting edge to edge between two pixels, they showed a line there.
    fn tabs(&self, x: f32, y: f32, w: f32, name: &str, glow: f32) -> f32 {
        let (e, h) = (self.em, 2.9 * self.em);
        const LAP: f32 = 2.0;
        let fade = rect(x, y + h - LAP, w, glow + LAP);
        self.g.fill_vgradient(fade, &[(0.0, rgb(TAB)), (2.0 * LAP / (glow + LAP), rgb(TAB)), (1.0, rgb(WIN))]);
        self.g.fill(rect(x, y, w, h), rgb(SIDE));
        let tw = (self.text_w(name, false) + (0.9 + 1.25 + 0.6 + 2.4) * e).min(w * 0.85);
        let tab = rect(x + 0.6 * e, y + 0.5 * e, tw, 2.4 * e);
        // Rounded at the top only: its foot runs under the clip.
        self.g.push_clip(rect(tab.left, tab.top, tw, 2.4 * e + LAP));
        self.g.fill_round(rect(tab.left, tab.top, tw, 5.0 * e), 0.6 * e, rgb(TAB));
        self.g.pop_clip();
        let cy = (tab.top + tab.bottom) / 2.0;
        self.thumb(Kind::Folder, tab.left + (0.9 + 0.625) * e, cy, 1.25, 1.0);
        let tx = tab.left + (0.9 + 1.25 + 0.6) * e;
        self.text(name, 1.0, false, rect(tx, tab.top, tab.right - 0.6 * e - tx, 2.4 * e), TEXT, Align::Left);
        h
    }

    /// The arrows and the folder shown (`above` before it); its height.
    fn crumbs(&self, x: f32, y: f32, w: f32, above: &str, name: &str) -> f32 {
        let (e, h) = (self.em, CRUMBS * self.em);
        let cy = y + h / 2.0;
        let mut cx = x + 1.0 * e;
        for glyph in [BACK, FORWARD, UP] {
            self.icon(glyph, 1.15, cx + 0.575 * e, cy, LABEL);
            cx += 1.85 * e;
        }
        if !above.is_empty() {
            let tw = self.text_w(above, false);
            self.text(above, 1.0, false, rect(cx, y, tw, h), LABEL, Align::Left);
            cx += tw + 0.7 * e;
            self.icon(CHEVRON_RIGHT, 1.0, cx + 0.5 * e, cy, LABEL);
            cx += 1.7 * e;
        }
        self.text(name, 1.0, false, rect(cx, y, (x + w - cx).max(0.0), h), TEXT, Align::Left);
        h
    }

    /// One file, in `r`; `end` at its right.
    fn row(&self, r: D2D_RECT_F, kind: Kind, name: &str, end: &str, picked: bool) {
        let e = self.em;
        if picked {
            self.g.fill_round(r, 0.5 * e, rgb(PICKED));
            self.g.outline_round(r, 0.5 * e, rgb(ACCENT), 1.0);
        }
        let cy = (r.top + r.bottom) / 2.0;
        self.thumb(kind, r.left + (0.55 + 1.6) * e, cy, 3.2, 2.2);
        let ew = if end.is_empty() { 0.0 } else { self.text_w(end, false) };
        let right = r.right - 0.6 * e;
        let x = r.left + (0.55 + 3.2 + 0.9) * e;
        self.text(name, 1.0, false, rect(x, r.top, (right - ew - 0.6 * e - x).max(0.0), r.bottom - r.top), TEXT, Align::Left);
        if ew > 0.0 {
            self.text(end, 1.0, false, rect(right - ew, r.top, ew, r.bottom - r.top), DIM, Align::Left);
        }
    }

    /// Files down from `y`, the first one picked if `pick`.
    fn rows(&self, x: f32, y: f32, w: f32, files: &[(Kind, &str, &str)], pick: bool) {
        let e = self.em;
        for (i, (kind, name, end)) in files.iter().enumerate() {
            self.row(rect(x + 0.7 * e, y + (0.3 + 3.05 * i as f32) * e, w - 1.4 * e, 3.05 * e), *kind, name, end, pick && i == 0);
        }
    }

    /// Windows' three buttons, from the right.
    fn window_buttons(&self, right: f32, y: f32) {
        let f = &self.g.fonts.window_buttons;
        for (i, glyph) in [0xE8BBu16, 0xE922, 0xE921].into_iter().enumerate() {
            self.g.text(&[glyph], f, rect(right - (2.3 * i as f32 + 2.4) * self.em, y, 2.0 * self.em, 2.4 * self.em), rgb(LABEL), Align::Center);
        }
    }

    /// Page 2's explorer window in `r`, row `on` picked and `over` under the pointer.
    fn explorer(&self, r: D2D_RECT_F, on: Option<usize>, over: Option<usize>) {
        let (g, e) = (self.g, self.em);
        ui::shadow(g, r, 0.7 * e);
        g.with_round_clip(r, 0.7 * e, || {
            g.fill(r, rgb(WIN));
            let side = 12.0 * e;
            g.fill(rect(r.left, r.top, side, r.bottom - r.top), rgb(SIDE));
            self.logo(&self.word, r.left + 1.1 * e, r.top + 1.45 * e, 0.96 * e);
            for (i, name) in ["This PC", "Holiday", "Downloads"].into_iter().enumerate() {
                let n = rect(r.left + 0.6 * e, r.top + (3.2 + 2.3 * i as f32) * e, side - 1.2 * e, 2.26 * e);
                if name == "Holiday" {
                    g.fill_round(n, 0.5 * e, rgb(0x0F1A3F));
                }
                let (cx, cy) = (n.left + 1.15 * e, (n.top + n.bottom) / 2.0);
                if i == 0 {
                    self.icon(MONITOR, 1.2, cx, cy, LABEL);
                } else {
                    self.thumb(Kind::Folder, cx, cy, 1.25, 1.0);
                }
                self.text(name, 1.0, false, rect(n.left + 2.4 * e, n.top, n.right - n.left - 2.4 * e, 2.26 * e), TEXT, Align::Left);
            }
            let (x, w) = (r.left + side, r.right - r.left - side);
            let mut y = r.top + self.tabs(x, r.top, w, "Holiday", CRUMBS * e);
            y += self.crumbs(x, y, w, "Pictures", "Holiday");
            g.fill(rect(x, r.top, 1.0, r.bottom - r.top), rgb(0x2A2C38));
            self.window_buttons(r.right, r.top + 0.2 * e);
            for (i, (name, size, kind, _)) in FILES.into_iter().enumerate() {
                let row = file_row(rect(x, y, w, 0.0), e, i);
                if over == Some(i) && on != Some(i) {
                    g.fill_round(row, 0.5 * e, rgba(0xFFFFFF, 0.08));
                }
                self.row(row, kind, name, size, on == Some(i));
            }
        });
        g.outline_round(r, 0.7 * e, rgb(0x2A2C38), 1.0);
    }

    /// A viewer window in `r` with file `i` open.
    fn viewer(&self, r: D2D_RECT_F, i: usize) {
        let (g, e) = (self.g, self.em);
        let (name, _, kind, _) = FILES[i];
        ui::shadow(g, r, 0.7 * e);
        g.with_round_clip(r, 0.7 * e, || {
            match kind {
                Kind::Photo(p) | Kind::Video(p) => self.photo(p, r),
                _ => self.page(r, name.rsplit_once('.').map_or(name, |(n, _)| n)),
            }
            self.title(r, name);
            self.window_buttons(r.right, r.top);
            for (n, glyph) in [CHEVRON_LEFT, CHEVRON_RIGHT, PENCIL, TRASH].into_iter().enumerate() {
                let b = rect(r.left + (1.0 + 2.95 * n as f32) * e, r.top + 3.1 * e, 2.5 * e, 2.5 * e);
                g.fill_round(b, 0.5 * e, rgba(0x0B0B10, 0.9));
                self.icon(glyph, 1.15, (b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0, TEXT);
            }
            if let Kind::Video(_) = kind {
                let b = rect(r.left + e, r.bottom - 3.9 * e, r.right - r.left - 2.0 * e, 2.9 * e);
                g.fill_round(b, 0.7 * e, rgba(0x0B0B10, 0.9));
                let cy = (b.top + b.bottom) / 2.0;
                let px = b.left + e;
                g.fill_polygon(&[(px, cy - 0.45 * e), (px + 0.75 * e, cy), (px, cy + 0.45 * e)], rgb(0xFFFFFF));
                self.text("0:13", 1.0, false, rect(b.right - 3.2 * e, b.top, 2.4 * e, 2.9 * e), TEXT, Align::Right);
                let bar = rect(px + 1.75 * e, cy - 0.2 * e, b.right - 4.2 * e - px - 1.75 * e, 0.4 * e);
                g.fill_round(bar, 0.2 * e, rgb(0x444650));
                g.fill_round(rect(bar.left, bar.top, (bar.right - bar.left) * 0.35, 0.4 * e), 0.2 * e, rgb(0x4F6BFF));
            }
        });
        g.outline_round(r, 0.7 * e, rgb(0x2A2C38), 1.0);
    }

    /// A viewer window's title: the mark and the file's name, over a shade.
    fn title(&self, r: D2D_RECT_F, name: &str) {
        let e = self.em;
        self.g.fill_vgradient(rect(r.left, r.top, r.right - r.left, 4.0 * e), &[(0.0, rgba(0, 0.8)), (1.0, rgba(0, 0.0))]);
        self.logo(&self.mark, r.left + e, r.top + 1.4 * e, 0.95 * e);
        self.text(name, 1.0, false, rect(r.left + 3.3 * e, r.top, r.right - r.left - 11.0 * e, 2.8 * e), TEXT, Align::Left);
    }

    /// A document's page, `head` at its top.
    fn page(&self, r: D2D_RECT_F, head: &str) {
        let (g, e) = (self.g, self.em);
        g.fill(r, rgb(0x1B1C22));
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let p = rect(r.left + w * 0.22, r.top + h * 0.19, w * 0.56, h);
        g.fill(p, rgb(0xFFFFFF));
        let (x, pw) = (p.left + 1.6 * e, p.right - p.left - 3.2 * e);
        self.text(head, 1.3, true, rect(x, p.top + 1.4 * e, pw, 2.0 * e), 0x1C1D22, Align::Left);
        for i in 0..12 {
            let k = if i % 3 == 2 { 0.62 } else { 1.0 };
            g.fill_round(rect(x, p.top + (4.3 + 1.15 * i as f32) * e, pw * k, 0.5 * e), 0.25 * e, rgb(0xD5D7DE));
        }
    }

    /// Page 2's picture in `r`, `t` seconds in (None: a still with both windows open).
    pub fn demo(&self, r: D2D_RECT_F, t: Option<f32>) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let back = self.at(w * 0.019);
        let front = self.at(w * 0.017);
        let er = rect(r.left, r.top, w * 0.75, h * 0.83);
        let vr = rect(r.left + w * 0.43, r.top + h * 0.21, w * 0.57, h * 0.79);
        let Some(t) = t else {
            back.explorer(er, Some(0), None);
            front.viewer(vr, 0);
            return;
        };
        let now = round_at(t);
        // A file stays picked until the pointer reaches the next.
        let before = if t > LEAD + ROUND { round_at(t - ROUND).map(|(i, _)| i) } else { None };
        let on = now.map_or(None, |(i, u)| if u >= PRESS { Some(i) } else if u < OVER { before } else { None });
        let over = now.and_then(|(i, u)| (u >= OVER && u < AWAY).then_some(i));
        back.explorer(er, on, over);
        let rest = (r.left + w * 0.34, r.top + h * 0.9);
        let target = |i: usize| {
            let e = back.em;
            let row = file_row(rect(er.left + 12.0 * e, er.top + 5.7 * e, er.right - er.left - 12.0 * e, 0.0), e, i);
            (row.left + (row.right - row.left) * 0.42, (row.top + row.bottom) / 2.0)
        };
        let mut pointer = rest;
        let mut press = 1.0;
        if let Some((i, u)) = now {
            let to = target(i);
            if u >= OPEN {
                let (grow, a) = if u < SHUT { (motion::ease_out((u - OPEN) / 0.5), ((u - OPEN) / 0.25).min(1.0)) } else { (1.0 - motion::ease_out((u - SHUT) / 0.45), 1.0 - ((u - SHUT) / 0.25).min(1.0)) };
                if a > 0.0 {
                    self.g.push_fade(a, 0.25 + 0.75 * grow, to.0, to.1);
                    front.viewer(vr, i);
                    self.g.pop_fade();
                }
            }
            let k = if u < AWAY { glide(u / 0.85) } else { 1.0 - glide((u - AWAY) / 0.85) };
            pointer = (rest.0 + (to.0 - rest.0) * k, rest.1 + (to.1 - rest.1) * k);
            if (PRESS..PRESS + 0.36).contains(&u) {
                press = 1.0 - 0.2 * ((u - PRESS) / 0.36 * std::f32::consts::TAU).sin().abs();
            }
        }
        self.pointer(pointer, w * 0.027 / 24.0 * press);
    }

    /// The mouse pointer with its tip at `p`, `k` times its 24 x 30 box.
    fn pointer(&self, p: (f32, f32), k: f32) {
        let pts: Vec<(f32, f32)> = [(3.0, 2.0), (3.0, 24.0), (8.6, 18.8), (12.2, 27.0), (16.2, 25.2), (12.6, 17.2), (20.0, 17.2)].iter().map(|(x, y)| (p.0 + (x - 3.0) * k, p.1 + (y - 2.0) * k)).collect();
        let mut line = pts.clone();
        line.extend([pts[0], pts[1]]);
        self.g.polyline(&line, rgba(0x111111, 1.0), 3.0 * k);
        self.g.fill_polygon(&pts, rgb(0xFFFFFF));
    }

    /// Feature `i`'s picture (`FEATURES`): one large window filling `r`.
    pub fn feature(&self, r: D2D_RECT_F, i: usize) {
        let (g, e) = (self.g, self.em);
        let win = r;
        let (x, y, w, h) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let photo = |i| Kind::Photo(i);
        ui::shadow(g, win, 0.7 * e);
        g.with_round_clip(win, 0.7 * e, || {
            g.fill(win, rgb(WIN));
            match i {
                0 => {
                    // The fade runs on past the search box.
                    let y = y + self.tabs(x, y, w, "This PC", 4.6 * e);
                    let q = rect(x + 0.7 * e, y + 0.8 * e, w - 1.4 * e, 2.7 * e);
                    g.fill_round(q, 0.6 * e, rgb(0x15161F));
                    g.outline_round(q, 0.6 * e, rgb(0x3A3E55), 1.0);
                    self.icon(SEARCH, 1.2, q.left + 1.5 * e, (q.top + q.bottom) / 2.0, LABEL);
                    self.text("coast", 1.0, false, rect(q.left + 2.8 * e, q.top, q.right - q.left - 3.4 * e, 2.7 * e), TEXT, Align::Left);
                    self.rows(x, q.bottom + 0.3 * e, w, &[(photo(COAST), "Coast at dusk.jpeg", "Holiday"), (DOC, "Coast trip.docx", "Documents"), (photo(ROCKS), "Coast path.jpeg", "Pictures"), (Kind::Folder, "Coast 2025", "Videos")], true);
                }
                1 => {
                    let half = (w / 2.0).round();
                    let y = y + self.tabs(x, y, half, "Holiday", CRUMBS * e);
                    let y = y + self.crumbs(x, y, half, "", "Holiday");
                    self.rows(x, y, half, &[(photo(TREE), "Autumn tree.jpeg", ""), (photo(COAST), "Coast at dusk.jpeg", ""), (PDF, "House plans.pdf", ""), (photo(ROCKS), "Red rocks.jpeg", "")], true);
                    self.photo(TREE, rect(x + half, r.top, w - half, h));
                    g.fill_vgradient(rect(x + half, r.top, w - half, 4.0 * e), &[(0.0, rgba(0, 0.8)), (1.0, rgba(0, 0.0))]);
                    g.fill(rect(x + half, r.top, 1.0, h), rgb(EDGE));
                }
                2 => {
                    let half = (w / 2.0).round();
                    let left: &[(Kind, &str, &str)] = &[(photo(TREE), "Autumn tree.jpeg", ""), (photo(COAST), "Coast at dusk.jpeg", ""), (photo(ROCKS), "Red rocks.jpeg", ""), (PDF, "House plans.pdf", "")];
                    let right: &[(Kind, &str, &str)] = &[(Kind::Folder, "2025", ""), (Kind::Folder, "2026", ""), (Kind::Folder, "Videos", ""), (Kind::Folder, "Documents", "")];
                    for (x, w, name, files) in [(x, half, "Holiday", left), (x + half, w - half, "Backup", right)] {
                        let y = y + self.tabs(x, y, w, name, CRUMBS * e);
                        let y = y + self.crumbs(x, y, w, "", name);
                        self.rows(x, y, w, files, false);
                    }
                    // As thick as the window's edge.
                    g.fill(rect(x + half, r.top, 1.0, h), rgb(EDGE));
                }
                _ => {
                    let strip = 5.8 * e;
                    self.photo(COAST, r);
                    self.title(r, "Coast at dusk.jpeg");
                    let s = rect(x, r.bottom - strip, w, strip);
                    g.fill(s, rgba(WIN, 0.9));
                    g.fill(rect(s.left, s.top, w, 1.0), rgb(EDGE));
                    let kinds = [(photo(COAST), "Photo"), (RAW, "Camera RAW"), (Kind::Video(ROCKS), "Video"), (PDF, "PDF"), (DOC, "Word"), (MODEL, "3D model")];
                    let cell = (w - 1.4 * e - 0.2 * e * 5.0) / 6.0;
                    for (n, (kind, name)) in kinds.into_iter().enumerate() {
                        let c = rect(x + 0.7 * e + n as f32 * (cell + 0.2 * e), s.top + 0.7 * e, cell, strip - 1.4 * e);
                        if n == 0 {
                            g.fill_round(c, 0.5 * e, rgb(PICKED));
                            g.outline_round(c, 0.5 * e, rgb(ACCENT), 1.0);
                        }
                        self.thumb(kind, (c.left + c.right) / 2.0, c.top + 1.6 * e, 3.6, 2.4);
                        self.text(name, 0.78, false, rect(c.left, c.bottom - 1.5 * e, cell, 1.3 * e), if n == 0 { 0xFFFFFF } else { LABEL }, Align::Center);
                    }
                }
            }
            self.window_buttons(r.right, r.top);
        });
        g.outline_round(win, 0.7 * e, rgb(EDGE), 1.0);
    }
}

/// File `i`'s row in a list starting at `r`'s top, in a window whose text is `e`.
fn file_row(r: D2D_RECT_F, e: f32, i: usize) -> D2D_RECT_F {
    rect(r.left + 0.7 * e, r.top + (0.2 + 3.0 * i as f32) * e, r.right - r.left - 1.4 * e, 3.0 * e)
}

/// The pointer's way across: slow to start and to stop.
fn glide(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pointer opens the files marked, in order, over and over, and the picture rests while one is open.
    #[test]
    fn files_open_in_turn() {
        assert_eq!(round_at(0.5), None);
        let at = |n: f32| round_at(LEAD + ROUND * n + 0.1).unwrap().0;
        assert_eq!([at(0.0), at(1.0), at(2.0), at(3.0)], [0, 2, 3, 0]);
        assert!(demo_moving(LEAD + 0.3) && demo_moving(LEAD + SHUT + 0.1));
        assert!(!demo_moving(LEAD + 3.5));
    }
}
