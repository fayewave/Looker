//! The page map down a document's left: every page of a PDF, Word document or presentation as a
//! small picture with its number beside it, the one on the toolbar's page box ringed in the accent. A click goes to
//! that page; the wheel scrolls the map; it follows the page the view is on. Its room comes off `image_area`'s left,
//! so the pages centre in what's left. Small renders come from the page thread (`pages::Request::thumb`), kept here
//! apart from the view's own pages; until one is in, the view's render of that page (or a blank sheet) stands in.
//! Off with the right-click menu's "Page thumbnails" (`Settings::page_map`).

use std::collections::HashMap;
use std::path::PathBuf;

use super::*;
use crate::gfx::rgba;
use crate::motion::Glide;
use crate::pages::{Layout, Request};

/// The pictures' width, DIPs.
const THUMB_W: f32 = 88.0;
/// A digit's room in the page numbers' column, left of the pictures: it's as wide as the last page's number.
const DIGIT_W: f32 = 8.0;
const NUM_GAP: f32 = 8.0;
/// Between one picture and the next.
const ROW_GAP: f32 = 14.0;
/// Room round each picture for its ring.
const RING: f32 = 4.0;
/// The map's width less its numbers, and what it takes off the photo's area with the gap after it.
const MAP_W: f32 = NUM_GAP + THUMB_W + RING + BAR_GAP + ui::SCROLL_W;
/// Between the pictures and the map's own scrollbar at its right.
const BAR_GAP: f32 = 8.0;
const MAP_GAP: f32 = 12.0;
/// How far the map fades out at an end it's scrolled past.
const FADE: f32 = 48.0;
/// Small renders kept at most (the ones furthest from the page on show go first).
const KEEP: usize = 300;

#[derive(Default)]
pub(super) struct PageMap {
    /// The document the renders are of, and the pixel width they were made at.
    file: Option<(PathBuf, u64)>,
    px_w: u32,
    bmps: HashMap<usize, ID2D1Bitmap1>,
    scroll: f32,
    glide: Option<Glide>,
    /// The page last scrolled into view (a new page on the box scrolls the map to it).
    followed: Option<usize>,
    /// Small renders still wanted (the page thread gets them after the view's own pages).
    pub(super) wanted: Vec<Request>,
    /// Its scrollbar as last drawn: the track, the thumb's height and the scroll range (`None`: it all fits).
    bar: Option<(D2D_RECT_F, f32, f32)>,
    /// The scrollbar's thumb held: where on it it was taken.
    grab: Option<f32>,
}

impl PageMap {
    pub(super) fn device_lost(&mut self) {
        self.bmps.clear();
    }
}

/// Each page's picture: its top in the map and its height.
fn rows(l: &Layout) -> Vec<(f32, f32)> {
    let mut y = RING;
    l.pages
        .iter()
        .map(|p| {
            let h = (THUMB_W as f64 * p.h / p.w.max(1.0)).clamp(THUMB_W as f64 * 0.3, THUMB_W as f64 * 1.6) as f32;
            let r = (y, h);
            y += h + ROW_GAP;
            r
        })
        .collect()
}

fn total(rows: &[(f32, f32)]) -> f32 {
    rows.last().map_or(0.0, |&(t, h)| t + h + RING)
}

impl App {
    /// The map is up: a document showing (one page or more, fullscreen too), not edited or turned, with it switched on.
    pub(super) fn page_map_wanted(&self) -> bool {
        // Fullscreen and one-page documents keep it too.
        self.settings.page_map
            && self.edit.is_none()
            && self.placeholder.is_none()
            && self.turns == 0
            && self.viewer.current.is_some()
            && self.viewer.shown.as_ref().is_some_and(|e| e.page_count() >= 1)
    }

    /// What the map takes off the photo's area `w` wide (none when that would leave the pages too little).
    pub(super) fn page_map_room(&self, w: f32) -> f32 {
        let map = MAP_W + self.page_num_w() + MAP_GAP;
        if self.page_map_wanted() && w - map >= 360.0 { map } else { 0.0 }
    }

    /// The numbers' column: as wide as the last one.
    fn page_num_w(&self) -> f32 {
        self.viewer.shown.as_ref().map_or(1, |e| e.page_count().max(1).to_string().len()) as f32 * DIGIT_W
    }

    /// Where the map sits: left of the photo's area, the full height of it.
    fn page_map_rect(&self) -> Option<D2D_RECT_F> {
        let a = self.image_area_full();
        // Fullscreen's area runs to the screen's edges: the map keeps the cards' gap off them.
        let v = if self.chrome() { 0.0 } else { MAP_GAP };
        (self.page_map_room(a.right - a.left) > 0.0)
            // (The first picture's top is the page's, its ring over it; the numbers start at the area's edge.)
            .then(|| D2D_RECT_F { left: a.left + v, right: a.left + v + MAP_W + self.page_num_w(), top: a.top + v - RING, bottom: a.bottom - v })
    }

    pub(super) fn draw_page_map(&mut self, g: &Gfx) {
        let shown = self.viewer.shown.clone().filter(|e| e.layout.is_some());
        let (Some(r), Some(e)) = (self.page_map_rect(), shown) else {
            self.page_map.wanted.clear();
            return;
        };
        let l = e.layout.as_ref().unwrap();
        let file = (e.key.path.clone(), e.key.stamp);
        let px_w = (THUMB_W * self.scale()).round().max(1.0) as u32;
        let m = &mut self.page_map;
        if m.file.as_ref() != Some(&file) || m.px_w != px_w {
            let same_file = m.file.as_ref() == Some(&file);
            m.file = Some(file);
            m.px_w = px_w;
            m.bmps.clear();
            if !same_file {
                m.scroll = 0.0;
                m.glide = None;
                m.followed = None;
            }
        }
        let rows = rows(l);
        let view_h = r.bottom - r.top;
        let max = (total(&rows) - view_h).max(0.0);
        let cur = self.pdf_page.min(rows.len() - 1);
        // A new page on the box: the map brings it into view when it's off it.
        if m.followed != Some(cur) {
            let first = m.followed.is_none();
            m.followed = Some(cur);
            let (t, h) = rows[cur];
            let at = m.glide.map_or(m.scroll, |gl| gl.to);
            if t - RING < at || t + h + RING > at + view_h {
                let to = (t + h / 2.0 - view_h / 2.0).clamp(0.0, max);
                if first {
                    m.scroll = to;
                    m.glide = None;
                } else {
                    crate::motion::glide_by(&mut m.glide, &mut m.scroll, to - at, max);
                }
            }
        }
        let moving = crate::motion::glide_step(&mut m.glide, &mut m.scroll);
        m.scroll = m.scroll.clamp(0.0, max);
        let scroll = m.scroll;
        if moving {
            self.invalidate();
        }

        let t = theme::t();
        self.hits.add(Hit::PageMap, r);
        let num_w = self.page_num_w();
        let clip = D2D_RECT_F { left: r.left - RING, right: r.right + RING, ..r };
        g.push_clip(clip);
        // Pages scrolled past an end fade out there, the fade growing in over the first `FADE`
        // of scroll so it doesn't pop on.
        g.push_vfade_layer(clip, scroll.min(FADE), (max - scroll).clamp(0.0, FADE));
        let mut wanted = Vec::new();
        for (i, &(top, h)) in rows.iter().enumerate() {
            let y = r.top + top - scroll;
            if y + h < r.top - RING || y > r.bottom + RING {
                continue;
            }
            let tr = D2D_RECT_F { left: r.left + num_w + NUM_GAP, top: y, right: r.left + num_w + NUM_GAP + THUMB_W, bottom: y + h };
            let current = i == cur;
            let num = rect(r.left, y, num_w, 16.0);
            // Subtle drop shadows under the numbers and pages, so they lift off the checkerboard:
            // the number's a dark copy 1 DIP down (fainter on the light themes, under dark text); the page's the
            // panels' soft shadow, lighter.
            let label = wide(&(i + 1).to_string());
            let under = D2D_RECT_F { top: num.top + 1.0, bottom: num.bottom + 1.0, ..num };
            g.text_tabular(&label, &g.fonts.caption, under, rgba(0x000000, if t.dark { 0.6 } else { 0.12 }), Align::Right);
            g.text_tabular(&label, &g.fonts.caption, num, rgb(if current { t.ink } else { t.label }), Align::Right);
            ui::shadow_faded(g, tr, 0.0, 0.7);
            let own = self.page_map.bmps.get(&i).cloned();
            match own.clone().or_else(|| e.page_bitmap(i)).or_else(|| self.viewer.page_stand_in(&e.key.path, e.key.stamp, i)) {
                // Photo-layer bitmaps (linear FP16 under scRGB) on the UI layer: brought down to SDR white first,
                // or the pages glare (2026-12-18, on an HDR monitor).
                Some(b) => g.draw_photo_ui(&b, tr, true),
                None => g.fill(tr, rgb(0xFFFFFF)),
            }
            if own.is_none() && !self.page_held(&e.key, i) {
                let ph = (px_w as f64 * l.pages[i].h / l.pages[i].w.max(1.0)).round().max(1.0) as u32;
                wanted.push(Request { key: e.key.clone(), page: i, w: px_w, h: ph, thumb: true });
            }
            let id = Hit::PageMapPage(i as u32);
            self.hits.add(id, ui::grow(tr, RING));
            let lit = self.fades.hover(id, self.hover == Some(id));
            if current {
                g.outline_round(ui::grow(tr, 3.0), 4.0, rgb(t.accent), 2.0);
            } else if lit > 0.0 {
                g.outline_round(ui::grow(tr, 3.0), 4.0, rgba(t.ink, 0.35 * lit), 2.0);
            }
        }
        g.pop_layer();
        g.pop_clip();
        // Its own scrollbar down its right, while the pages don't all fit (the document's style and behaviour).
        self.page_map.bar = None;
        if max > 0.0 && view_h > 40.0 {
            let track = D2D_RECT_F { left: r.right - ui::SCROLL_W, top: r.top + RING, right: r.right, bottom: r.bottom };
            let view_h = track.bottom - track.top;
            let thumb = (view_h * view_h / (view_h + max)).max(28.0);
            self.page_map.bar = Some((track, thumb, max));
            let ty = track.top + (view_h - thumb) * scroll / max;
            self.hits.add(Hit::PageMapScroll, D2D_RECT_F { left: track.left - 4.0, right: track.right + 2.0, ..track });
            let held = self.page_map.grab.is_some();
            let lit = self.fades.hover(Hit::PageMapScroll, held || self.hover == Some(Hit::PageMapScroll));
            ui::scroll_thumb(g, rect(track.left, ty, ui::SCROLL_W, thumb), lit);
        }
        // The nearest to the page on show first.
        wanted.sort_by_key(|q| q.page.abs_diff(cur));
        if wanted != self.page_map.wanted {
            self.page_map.wanted = wanted;
            self.invalidate();
        }
    }

    /// The wheel over the map scrolls it.
    pub(super) fn page_map_wheel(&mut self, delta: f32) {
        let Some(r) = self.page_map_rect() else { return };
        let Some(e) = self.viewer.shown.clone().filter(|e| e.layout.is_some()) else { return };
        let max = (total(&rows(e.layout.as_ref().unwrap())) - (r.bottom - r.top)).max(0.0);
        let m = &mut self.page_map;
        crate::motion::glide_by(&mut m.glide, &mut m.scroll, -delta / 120.0 * (THUMB_W * 1.3 + ROW_GAP), max);
        self.invalidate();
    }

    /// A press on the map's scrollbar: on the thumb it's held where it was taken; elsewhere its middle jumps there.
    pub(super) fn page_map_scroll_press(&mut self, y: f32) {
        let Some((track, thumb, max)) = self.page_map.bar else { return };
        let m = &mut self.page_map;
        let top = track.top + (track.bottom - track.top - thumb) * m.scroll / max;
        m.grab = Some(if y >= top && y <= top + thumb { y - top } else { thumb / 2.0 });
        self.page_map_scroll_drag(y);
    }

    /// The thumb follows the pointer: the track less the thumb maps onto the scroll range.
    pub(super) fn page_map_scroll_drag(&mut self, y: f32) {
        let m = &mut self.page_map;
        let (Some(grab), Some((track, thumb, max))) = (m.grab, m.bar) else { return };
        let room = (track.bottom - track.top - thumb).max(1.0);
        m.glide = None;
        m.scroll = ((y - grab - track.top) / room).clamp(0.0, 1.0) * max;
        self.invalidate();
    }

    pub(super) fn page_map_scroll_release(&mut self) {
        if self.page_map.grab.take().is_some() {
            self.invalidate();
        }
    }

    /// The menu's "Page thumbnails": on or off, the pages refitting to the room.
    pub(super) fn toggle_page_map(&mut self) {
        self.settings.page_map = !self.settings.page_map;
        settings::save(&self.settings);
        self.layout_changed();
    }
}

impl PageMap {
    /// A small render came back: kept when it's of the document the map shows, at the size it draws at.
    pub(super) fn rendered(&mut self, key: &crate::engine::Key, page: usize, w: u32, bmp: ID2D1Bitmap1) {
        let m = self;
        if m.file.as_ref().is_none_or(|(p, s)| *p != key.path || *s != key.stamp) || w != m.px_w {
            return;
        }
        m.bmps.insert(page, bmp);
        if m.bmps.len() > KEEP {
            let near = m.followed.unwrap_or(0);
            if let Some(&far) = m.bmps.keys().max_by_key(|&&p| p.abs_diff(near)) {
                m.bmps.remove(&far);
            }
        }
    }
}
