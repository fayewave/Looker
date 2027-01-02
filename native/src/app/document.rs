//! Multi-page documents in the window: which page the bar points at, turning pages (the bar's buttons and
//! Page Up / Page Down; the arrow keys keep stepping through the folder, so a PDF in a photo folder never
//! interrupts browsing) and drawing the page strip with the pages rendered so far; the toolbar's page box is
//! chrome.rs's (`Tool::Page`).

use std::rc::Rc;
use std::time::{Duration, Instant};

use super::*;
use crate::pages::Request;
use crate::view::Rect;
use crate::viewer::Entry;

/// A page not rendered yet: a blank sheet.
const PAPER: u32 = 0xFFFFFF;
/// How many times a page that can't be drawn is asked for while the file stays open.
const PAGE_TRIES: u8 = 15;
/// How long after one try the next comes: another program may hold the file for a while, or its drive be gone.
const PAGE_WAIT: Duration = Duration::from_secs(2);
pub(super) const TIMER_PAGES: usize = 64;

/// The pages that couldn't be drawn: how many times each was tried, and when last.
#[derive(Default)]
pub(super) struct FailedPages(std::collections::HashMap<(Key, usize), (u8, Instant)>);

impl FailedPages {
    /// A page couldn't be drawn. True when it's to be asked for again, once `PAGE_WAIT` is over.
    fn add(&mut self, key: Key, page: usize, now: Instant) -> bool {
        let f = self.0.entry((key, page)).or_insert((0, now));
        *f = (f.0 + 1, now);
        f.0 < PAGE_TRIES
    }

    /// Whether the page isn't to be asked for, now or ever.
    fn holds(&self, key: &Key, page: usize, now: Instant) -> bool {
        self.0.get(&(key.clone(), page)).is_some_and(|&(n, at)| n >= PAGE_TRIES || now.duration_since(at) < PAGE_WAIT)
    }

    /// The file is being opened: what failed before may not now.
    pub(super) fn forget(&mut self, path: &std::path::Path) {
        self.0.retain(|(k, _), _| k.path != path);
    }
}

/// The toolbar's page count while a page number is being typed in it.
pub(super) struct PageEntry {
    pub(super) field: crate::ui::TextField,
    /// Where its text is drawn (set as the toolbar draws), for placing the caret under a press.
    pub(super) rect: D2D_RECT_F,
}

impl App {
    /// The current image when it is a document (any page count).
    pub(super) fn current_doc(&self) -> Option<Rc<Entry>> {
        self.viewer.current_entry().filter(|e| e.layout.is_some()).cloned()
    }

    /// Pages of the current document; 0 for an image (or nothing up yet).
    pub(super) fn page_count(&self) -> usize {
        self.viewer.current_entry().map_or(0, |e| e.page_count())
    }

    /// The fit reference for a document that just came up: its first page.
    pub(super) fn first_page_focus(e: &Entry) -> Option<Rect> {
        e.layout.as_ref().and_then(|l| l.pages.first().copied())
    }

    /// What "the current image" measures: the page on the bar for a document, else the image.
    pub(super) fn current_dims(&self) -> Option<(u32, u32)> {
        let e = self.viewer.current_entry()?;
        match e.layout.as_ref().and_then(|l| l.pages.get(self.pdf_page.min(l.pages.len().saturating_sub(1)))) {
            Some(r) => Some((r.w.round() as u32, r.h.round() as u32)),
            None => Some((e.native_w, e.native_h)),
        }
    }

    /// The page copy and wallpaper take: the one on the bar (0 for an image).
    pub(super) fn pdf_page_of_current(&self) -> usize {
        if self.current_doc().is_some() { self.pdf_page } else { 0 }
    }

    /// Points the view at page `i` (clamped): fits it in Fit mode, else keeps the zoom and centres on it.
    pub(super) fn go_to_page(&mut self, i: usize) {
        let Some(e) = self.current_doc() else { return };
        let l = e.layout.as_ref().unwrap();
        let i = i.min(l.pages.len() - 1);
        if i == self.pdf_page {
            return;
        }
        self.pdf_page = i;
        self.view.set_focus(Some(l.pages[i]), true);
        self.schedule_upgrade(); // a differently sized page fits at another scale
        self.invalidate();
    }

    pub(super) fn turn_page(&mut self, delta: isize) {
        if self.page_count() > 1 {
            self.go_to_page(self.pdf_page.saturating_add_signed(delta));
        }
    }

    /// After a pan or zoom: the page nearest the middle of the view becomes the current one (bar text, fit
    /// reference) without moving the view, so a drag across the strip shows in the bar and Next goes on
    /// from there.
    pub(super) fn sync_page_to_view(&mut self) {
        let Some(e) = self.current_doc() else { return };
        let l = e.layout.as_ref().unwrap();
        let i = l.page_at(self.view.center_content_y());
        if i != self.pdf_page {
            self.pdf_page = i;
            self.view.set_focus(Some(l.pages[i]), false);
        }
    }

    /// Whether page `i` of the file failed, and isn't to be asked for (yet).
    pub(super) fn page_held(&self, key: &Key, i: usize) -> bool {
        self.page_failed.holds(key, i, Instant::now())
    }

    pub(super) fn on_pages_rendered(&mut self) {
        let Some(g) = self.gfx.as_ref() else { return };
        let mut redraw = false;
        let mut again = false;
        let mut crashed = None;
        for r in self.renderer.take() {
            // Its decode host crashed or hung on it: the viewer says so, rather than leave blank sheets that look like the
            // document's own.
            if let Err(e) = &r.result {
                if crate::decodehost::is_crash(e) {
                    crashed = Some((r.key.clone(), e.clone()));
                }
            }
            if r.thumb {
                match &r.result {
                    Ok(px) => {
                        if let Ok(bmp) = g.photo_bitmap(r.w, r.h, px, &crate::imaging::Colour::Srgb) {
                            self.page_map.rendered(&r.key, r.page, r.w, bmp);
                            redraw = true;
                        }
                    }
                    Err(_) => again |= self.page_failed.add(r.key, r.page, Instant::now()),
                }
                continue;
            }
            let Some(e) = self.viewer.entry_for(&r.key) else { continue };
            match r.result {
                Ok(px) => {
                    if let Ok(bmp) = g.photo_bitmap(r.w, r.h, &px, &crate::imaging::Colour::Srgb) {
                        e.store_page(r.page, bmp, self.pdf_page);
                        redraw = true;
                    }
                }
                // Not asked for again by every frame; a later visit to the file starts over (`current_changed`).
                Err(_) => again |= self.page_failed.add(r.key, r.page, Instant::now()),
            }
        }
        if again {
            // (One timer for every pane: each wait is as long, so the last one's end is the end of them all.)
            unsafe { SetTimer(Some(self.hwnd), TIMER_PAGES, PAGE_WAIT.as_millis() as u32 + 50, None) };
        }
        if let Some((key, why)) = crashed {
            redraw |= self.viewer.set_aside(&key.path, key.stamp, &why);
        }
        if redraw {
            self.invalidate();
        }
    }

    /// Draws every page of `e` that meets the viewport into the strip at `dest`; pages not rendered yet are
    /// blank sheets (or another tier's render, stretched) and get asked for, the current page first.
    pub(super) fn draw_pages(&mut self, g: &Gfx, e: &Rc<Entry>, dest: D2D_RECT_F, clip: D2D_RECT_F) {
        let l = e.layout.as_ref().unwrap();
        let s = (dest.right - dest.left) as f64 / l.width;
        let mut wanted = Vec::new();
        for (i, p) in l.pages.iter().enumerate() {
            let r = D2D_RECT_F {
                left: dest.left + (p.x * s) as f32,
                top: dest.top + (p.y * s) as f32,
                right: dest.left + ((p.x + p.w) * s) as f32,
                bottom: dest.top + ((p.y + p.h) * s) as f32,
            };
            if r.right < clip.left || r.left > clip.right || r.bottom < clip.top || r.top > clip.bottom {
                continue;
            }
            match e.page_bitmap(i) {
                Some(b) => {
                    g.draw_photo(&b, r, 1.0, true);
                    if i == self.pdf_page {
                        self.last_drawn = Some((b, r, true));
                    }
                }
                None => {
                    match self.viewer.page_stand_in(&e.key.path, e.key.stamp, i) {
                        Some(b) => g.draw_photo(&b, r, 1.0, true),
                        None => g.fill(r, g.photo_rgb(PAPER)),
                    }
                    if !self.page_held(&e.key, i) {
                        let (w, h) = e.page_pixels(i);
                        wanted.push(Request { key: e.key.clone(), page: i, w, h, thumb: false });
                    }
                }
            }
            // Its text (for selecting) and the selection on it.
            self.doc_page_drawn(e, i, dest);
            self.draw_doc_selection(g, e, i, r, s as f32);
            self.draw_find_matches(g, e, i, r, s as f32);
        }
        wanted.sort_by_key(|r| r.page.abs_diff(self.pdf_page));
        // Then the page map's small renders.
        wanted.extend(self.page_map.wanted.iter().filter(|r| r.key == e.key).cloned());
        self.want_pages(wanted);
    }

    /// The scrollbar down the right of a document taller than the view: its track, the thumb's top and height,
    /// and the scroll range in DIPs (content height less the view's). `None` for a photo or a document that fits.
    fn doc_scroll_geometry(&self) -> Option<(D2D_RECT_F, f32, f32, f64, f64)> {
        let shown = self.viewer.shown.as_ref()?;
        if shown.layout.is_none() || self.turns != 0 || self.edit.is_some() || self.placeholder.is_some() {
            return None;
        }
        let (y, h, vh) = self.view.v_scroll()?;
        let a = self.image_area();
        let right = a.right - if self.chrome() { 0.0 } else { 4.0 };
        let track = D2D_RECT_F { left: right - crate::ui::SCROLL_W, top: if self.chrome() { a.top } else { a.top + 4.0 }, right, bottom: if self.chrome() { a.bottom } else { a.bottom - 4.0 } };
        let len = track.bottom - track.top;
        if len < 40.0 {
            return None;
        }
        let range = h - vh;
        let thumb = (len * (vh / h) as f32).max(28.0);
        let at = (-y / range).clamp(0.0, 1.0) as f32;
        Some((track, track.top + (len - thumb) * at, thumb, range, h))
    }

    /// Draws a document's scrollbar (over the pages, under the find bar).
    pub(super) fn draw_doc_scroll(&mut self, g: &Gfx) {
        let Some((track, top, thumb, _, _)) = self.doc_scroll_geometry() else {
            self.doc_thumb = None;
            return;
        };
        self.hits.add(Hit::DocScroll, D2D_RECT_F { left: track.left - 4.0, right: track.right + 2.0, ..track });
        let held = self.doc_thumb.is_some();
        let lit = self.fades.hover(Hit::DocScroll, held || self.hover == Some(Hit::DocScroll));
        crate::ui::scroll_thumb(g, rect(track.left, top, crate::ui::SCROLL_W, thumb), lit);
    }

    /// A press on the scrollbar: on the thumb it's held where it was taken; elsewhere its middle jumps there.
    pub(super) fn doc_scroll_press(&mut self, y: f32) {
        let Some((_, top, thumb, _, _)) = self.doc_scroll_geometry() else { return };
        self.doc_thumb = Some(if y >= top && y <= top + thumb { y - top } else { thumb / 2.0 });
        self.doc_scroll_drag(y);
    }

    /// The thumb follows the pointer: the track less the thumb maps onto the scroll range.
    pub(super) fn doc_scroll_drag(&mut self, y: f32) {
        let Some(grab) = self.doc_thumb else { return };
        let Some((track, _, thumb, range, _)) = self.doc_scroll_geometry() else { return };
        let room = (track.bottom - track.top - thumb).max(1.0);
        let k = ((y - grab - track.top) / room).clamp(0.0, 1.0) as f64;
        self.view.set_y(-k * range);
        self.sync_page_to_view();
        self.invalidate();
    }

    pub(super) fn doc_scroll_release(&mut self) {
        if self.doc_thumb.take().is_some() {
            self.invalidate();
        }
    }

    /// A click on the toolbar's page count: it becomes a box to type a page number in, the current one selected.
    /// Enter goes there, Escape or a press anywhere else leaves it.
    pub(super) fn begin_page_entry(&mut self) {
        if self.page_entry.is_some() || self.page_count() < 2 {
            return;
        }
        if let Some(f) = self.doc_find.as_mut() {
            f.focused = false;
        }
        let mut edit = crate::textedit::TextEdit::new(&(self.pdf_page + 1).to_string());
        edit.select_all();
        self.page_entry = Some(PageEntry { field: crate::ui::TextField::new(edit), rect: D2D_RECT_F::default() });
        self.restart_caret();
    }

    /// A typed character: digits only.
    pub(super) fn page_entry_char(&mut self, unit: u16) {
        let Some(p) = self.page_entry.as_mut() else { return };
        if (b'0' as u16..=b'9' as u16).contains(&unit) {
            p.field.edit.type_unit(unit);
            self.restart_caret();
        }
    }

    pub(super) fn page_entry_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        match vk {
            VK_RETURN => {
                let typed = self.page_entry.take().and_then(|p| p.field.edit.text().trim().parse::<usize>().ok());
                if let Some(n) = typed {
                    // Past the last page goes to the last; 0 to the first.
                    self.go_to_page(n.max(1) - 1);
                }
                self.invalidate();
            }
            VK_ESCAPE => self.cancel_page_entry(),
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
    }

    pub(super) fn cancel_page_entry(&mut self) {
        if self.page_entry.take().is_some() {
            self.invalidate();
        }
    }

    /// Hands the render thread its new wish list (only when there is one, or one to cancel).
    pub(super) fn want_pages(&mut self, wanted: Vec<Request>) {
        if wanted.is_empty() && !self.pages_wanted {
            return;
        }
        self.pages_wanted = !wanted.is_empty();
        self.renderer.want(wanted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_page_is_tried_again_after_a_wait() {
        let mut f = FailedPages::default();
        let key = Key::new(std::path::Path::new(r"C:\a.pdf"), 1, 0);
        let mut now = Instant::now();
        assert!(!f.holds(&key, 3, now));
        for n in 1..=PAGE_TRIES {
            assert_eq!(f.add(key.clone(), 3, now), n < PAGE_TRIES);
            assert!(f.holds(&key, 3, now + PAGE_WAIT / 2) && !f.holds(&key, 4, now));
            now += PAGE_WAIT;
            assert_eq!(f.holds(&key, 3, now), n == PAGE_TRIES);
        }
        f.forget(std::path::Path::new(r"C:\a.pdf"));
        assert!(!f.holds(&key, 3, now));
    }
}
