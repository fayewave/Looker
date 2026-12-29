//! The thumbnail strip (Controls/ThumbnailStrip): a horizontal filmstrip under the viewport, full window
//! width, above the status row. 4:3 cells letterboxed on a faint fill (or filled, cropped: its right-click menu's
//! Fill thumbnails, `strip_fill`), sitting flush on the bottom edge with
//! an 8 px band above them that is also the resize grip (56–480 DIPs, double-click resets to 96). The
//! current image's cell has the accent border and is glided to the centre on every navigation (jumped to
//! when it is more than a screen away). Clicking a cell opens it; the wheel scrolls the strip. Its right-click
//! menu can list the folder's other files too, greyed out like the explorer card's (clicking one covers the
//! photo with what that file is, as there).
//!
//! Only cells on screen load, and only after staying on screen for 120 ms (cells within two of the current
//! one start at once), so a fling never queues extractions for what it flew past. Thumbnails stay on the GPU
//! in a small LRU; one at a smaller size keeps showing while a sharper one loads.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use super::*;
use crate::engine::Lru;
use crate::settings::{STRIP_HEIGHT, STRIP_MAX, STRIP_MIN};
use crate::thumbs;

const TOP_PAD: f32 = 8.0;
/// The gap between the cells and the status row.
const BOTTOM_PAD: f32 = 8.0;
const SPACING: f32 = 4.0;
const SIDE: f32 = 8.0;
const DEBOUNCE_MS: u128 = 120;
const NEAR: usize = 2;
/// How long a thumbnail the graphics device wouldn't take waits before it's tried again.
const REFUSED_AGAIN: std::time::Duration = std::time::Duration::from_secs(30);
const SCROLL_MS: f32 = 200.0;
const FADE_W: f32 = 56.0;
const THUMB_BUDGET: usize = 96 << 20;
/// The strip never takes more of the window than leaves this much for the chrome and the image.
const MIN_REST_H: f32 = 260.0;

pub(super) struct Thumb {
    size: u32,
    width: u32,
    height: u32,
    bmp: ID2D1Bitmap1,
    /// Its pixels, kept only while drawing is on WARP (the first frames), so the switch to the hardware device can
    /// upload it again at once instead of the thumbnail blinking out until it reloads (as the viewer's photos).
    pixels: Option<Vec<u8>>,
}

type FileKey = (PathBuf, u64);

/// Thumbnails for everything that shows them (the strip, the explorer card's rows): one worker pool, one GPU
/// cache keyed by file (any size at least as big as asked for will do), and the per-frame want list that
/// drives loading. Each frame, whatever is on screen calls [`Thumbs::want`]; [`App::pump_thumbs`] then submits
/// what has been on screen long enough and drops queued work for everything that left.
pub(super) struct Thumbs {
    pool: Option<Arc<thumbs::Pool>>,
    cache: Lru<FileKey, Rc<Thumb>>,
    pending: HashSet<thumbs::Job>,
    failed: HashSet<thumbs::Job>,
    /// Decoded, but the graphics device wouldn't take them (its memory is full): in `failed` too until `REFUSED_AGAIN`
    /// after the last one, so they aren't decoded over and over (2026-12-24: 3.4 cores, for ever).
    refused: Vec<thumbs::Job>,
    refused_at: Option<Instant>,
    /// When each waiting item first came on screen (the load debounce).
    seen: HashMap<FileKey, Instant>,
    wanted: Vec<(thumbs::Job, bool)>,
}

impl Drop for Thumbs {
    /// A window closing (app/multi.rs): its thumbnail workers end.
    fn drop(&mut self) {
        if let Some(p) = &self.pool {
            p.stop();
        }
    }
}

impl Thumbs {
    pub fn new() -> Thumbs {
        Thumbs {
            pool: None,
            cache: Lru::new(THUMB_BUDGET),
            pending: HashSet::new(),
            failed: HashSet::new(),
            refused: Vec::new(),
            refused_at: None,
            seen: HashMap::new(),
            wanted: Vec::new(),
        }
    }

    pub fn get(&mut self, path: &Path, stamp: u64) -> Option<Rc<Thumb>> {
        self.cache.get(&(path.to_path_buf(), stamp)).cloned()
    }

    /// Ask for a thumbnail of at least `size` px this frame (no-op when one that big is cached). `near`: the
    /// user is looking right at it, skip the debounce.
    pub fn want(&mut self, path: &Path, stamp: u64, size: u32, cloud: bool, near: bool) {
        if self.cache.get(&(path.to_path_buf(), stamp)).is_some_and(|t| t.size >= size) {
            return;
        }
        let job = thumbs::Job { path: path.to_path_buf(), stamp, size, cloud };
        if !self.failed.contains(&job) {
            self.wanted.push((job, near));
        }
    }

    fn retry_refused(&mut self) {
        for j in self.refused.drain(..) {
            self.failed.remove(&j);
        }
        self.refused_at = None;
    }

    /// Bitmaps die with their device (WARP to hardware): those made on WARP are uploaded again on `g`'s (they kept
    /// their pixels), anything else reloads.
    pub fn device_lost(&mut self, g: &Gfx) {
        self.retry_refused();
        let keys: Vec<FileKey> = self.cache.keys().cloned().collect();
        for k in keys {
            let Some(t) = self.cache.remove(&k) else { continue };
            let Some(px) = &t.pixels else { continue };
            if let Ok(bmp) = g.bitmap(t.width, t.height, px) {
                let thumb = Thumb { size: t.size, width: t.width, height: t.height, bmp, pixels: None };
                self.cache.insert(k, Rc::new(thumb), (t.width * t.height * 4) as usize);
            }
        }
    }
}

pub(super) struct Strip {
    scroll: f32,
    anim: Option<(f32, f32, Instant)>,
    /// The scroll range: from the first cell centred to the last cell centred, so the current photo is always
    /// in the middle (the ends leave empty strip beside them).
    min_scroll: f32,
    max_scroll: f32,
    /// The (index, image count) the strip last centred on.
    centered: Option<(usize, usize)>,
    /// The strip's width when it was centred (it follows the photo's column, which the cards narrow).
    centered_w: f32,
    /// Following the current photo: the selection frame stays fixed in the middle and the cells slide under
    /// it. Off once the wheel scrolls the strip by hand (the frame then rides on the current photo's cell).
    following: bool,
    /// A grip drag: the pointer y and the height when it started.
    pub drag: Option<(f32, f32)>,
    /// Its height easing back to its default (the grip double-clicked).
    settle: Option<crate::motion::Settle>,
    /// The explorer's filter on over the strip's folder: the folder's cells it lets through (indices into the
    /// unfiltered cells, in order), and what they were worked out from (`sync_strip_filter`).
    map: Option<Vec<usize>>,
    map_key: Option<(String, usize, usize, u64)>,
}

impl Strip {
    pub fn new() -> Strip {
        Strip {
            scroll: 0.0,
            anim: None,
            min_scroll: 0.0,
            max_scroll: 0.0,
            centered: None,
            centered_w: 0.0,
            following: true,
            drag: None,
            settle: None,
            map: None,
            map_key: None,
        }
    }

    fn scroll_now(&mut self) -> (f32, bool) {
        let Some((from, to, t0)) = self.anim else { return (self.scroll, false) };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS).min(1.0);
        if t >= 1.0 {
            self.anim = None;
            self.scroll = to;
            return (to, false);
        }
        let k = 1.0 - (1.0 - t).powi(3);
        (from + (to - from) * k, true)
    }

    fn target(&self) -> f32 {
        self.anim.map_or(self.scroll, |(_, to, _)| to)
    }

    fn scroll_to(&mut self, to: f32, animate: bool) {
        let (now, _) = self.scroll_now();
        if animate {
            self.scroll = now;
            self.anim = Some((now, to, Instant::now()));
        } else {
            self.anim = None;
            self.scroll = to;
        }
    }
}

impl Thumb {
    /// Draws it letterboxed (whole, centred) inside `r`.
    pub fn draw_fit(&self, g: &Gfx, r: D2D_RECT_F) {
        let (iw, ih) = (r.right - r.left, r.bottom - r.top);
        let s = (iw / self.width as f32).min(ih / self.height as f32);
        let (dw, dh) = (self.width as f32 * s, self.height as f32 * s);
        g.draw_bitmap(&self.bmp, rect(r.left + (iw - dw) / 2.0, r.top + (ih - dh) / 2.0, dw, dh), 1.0);
    }

    /// Draws it filling `r`, its middle cropped to `r`'s shape (the strip's Fill thumbnails).
    pub fn draw_fill(&self, g: &Gfx, r: D2D_RECT_F) {
        let (iw, ih) = (r.right - r.left, r.bottom - r.top);
        let (w, h) = (self.width.max(1) as f32, self.height.max(1) as f32);
        let s = (iw / w).max(ih / h);
        let (sw, sh) = (iw / s, ih / s);
        let src = D2D_RECT_F { left: (w - sw) / 2.0, top: (h - sh) / 2.0, right: (w + sw) / 2.0, bottom: (h + sh) / 2.0 };
        g.draw_bitmap_part(&self.bmp, r, src, 1.0);
    }

    /// How much longer than `r`'s width its long edge must be to fill `r` as sharply as a fitted one of `r`'s width
    /// (1 for a picture as wide as `r`'s shape, more for a tall or panoramic one; at most 3).
    pub fn fill_factor(&self, r: D2D_RECT_F) -> f32 {
        let (iw, ih) = ((r.right - r.left).max(1.0), (r.bottom - r.top).max(1.0));
        let (w, h) = (self.width.max(1) as f32, self.height.max(1) as f32);
        let s = (iw / w).max(ih / h);
        (w.max(h) * s / iw).clamp(1.0, 3.0)
    }
}

/// The thumbnail asked for to stand in for a photo still decoding: big enough to look like the photo, small
/// enough to come from Windows' thumbnail cache.
const STAND_IN_PX: u32 = 320;

impl App {
    /// The current photo's thumbnail (from the strip, the explorer, or asked for now) while the photo itself is
    /// still decoding: it stands in for the last photo or "Loading…" until the decode lands.
    pub(super) fn decoding_stand_in(&mut self) -> Option<Rc<Thumb>> {
        if self.viewer.current_entry().is_some() || self.viewer.error.is_some() || self.placeholder.is_some() || self.edit.is_some() {
            return None;
        }
        let (path, stamp) = self.viewer.current.clone()?;
        if !crate::format::is_photo(format::of_path(&path)) {
            return None;
        }
        if let Some(t) = self.thumbs.get(&path, stamp) {
            return Some(t);
        }
        // (Online-only, the one its cloud app has; one not listed yet may be such a file.)
        let listed = self.viewer.listing.as_ref().and_then(|l| self.viewer.index.and_then(|i| l.images.get(i))).filter(|e| e.path == path);
        if let Some(cloud) = listed.map(|e| e.cloud) {
            self.thumbs.want(&path, stamp, STAND_IN_PX, cloud, true);
        }
        None
    }

    /// Draws a stand-in thumbnail where its photo will be: fitted to the view, or at 100 % when the photo is
    /// smaller than the thumbnail asked for (as the photo itself will show).
    pub(super) fn draw_stand_in(&self, g: &Gfx, t: &Thumb) {
        let a = self.image_area();
        let (vw, vh) = self.view_size();
        let (tw, th) = (t.width.max(1) as f32, t.height.max(1) as f32);
        let mut s = (vw as f32 / tw).min(vh as f32 / th);
        if t.width.max(t.height) < t.size {
            s = s.min(96.0 / g.dpi);
        }
        let (dw, dh) = (tw * s, th * s);
        g.draw_bitmap(&t.bmp, rect(a.left + (vw as f32 - dw) / 2.0, a.top + (vh as f32 - dh) / 2.0, dw, dh), 1.0);
    }

    pub(super) fn strip_shown(&self) -> bool {
        self.settings.strip_visible && self.panels_allowed() && !self.folder_inspected()
    }

    /// Its height as it shows: the setting, or on its way there after a double-click.
    fn strip_h(&self) -> f32 {
        let h = self.settings.strip_height;
        match self.strip.settle {
            Some(s) if s.moving() => s.value(h).round(),
            _ => h,
        }
    }

    /// While its height eases back to the default: the cells re-centre each frame. True while it moves, and once
    /// more where it lands.
    pub(super) fn strip_settling(&mut self) -> bool {
        let Some(s) = self.strip.settle else { return false };
        self.strip.centered = None;
        if !s.moving() {
            self.strip.settle = None;
        }
        true
    }

    /// What the strip takes from the bottom of the viewport.
    pub(super) fn bottom_inset(&self) -> f32 {
        self.strip_h() * self.slides.strip.value()
    }

    /// Slid down (under the status row, which clips it) by however much of it is hidden; across the photo's column
    /// only, between the explorer and info cards, as the toolbar is.
    fn strip_rect(&self) -> D2D_RECT_F {
        let (w, _) = self.size_dip();
        let sh = self.strip_h();
        let bottom = self.content_bottom() + sh * (1.0 - self.slides.strip.value());
        let left = self.left_inset().min(w);
        let right = (w - self.right_inset()).max(left);
        D2D_RECT_F { left, top: bottom - sh, right, bottom }
    }

    /// The top of the strip's cells as it stands (sliding included), while any of it shows.
    pub(super) fn strip_cells_top(&self) -> Option<f32> {
        (self.slides.strip.value() > 0.0).then(|| self.strip_rect().bottom - BOTTOM_PAD - self.cell_size().1)
    }

    fn cell_size(&self) -> (f32, f32) {
        let ch = (self.strip_h() - TOP_PAD - BOTTOM_PAD).max(32.0);
        ((ch * 4.0 / 3.0).round(), ch)
    }

    /// The decode size for the cells: the cell width in device pixels, in 64 px steps so a small resize
    /// doesn't reload every thumbnail.
    fn thumb_px(&self) -> u32 {
        let px = self.cell_size().0 * self.scale();
        ((px / 64.0).ceil() as u32 * 64).clamp(96, 1024)
    }

    /// Whether the strip lists every file of the folder (always, with a listing: 2026-12-15 took away the switch
    /// for only the images).
    pub(super) fn strip_lists_all(&self) -> bool {
        self.viewer.listing.is_some()
    }

    /// The explorer's filter, while it has text and the explorer lists the strip's folder, narrows the strip to
    /// the files it lets through; worked out again only when the filter, the listing or the
    /// rows let through change. The cells re-centre when it does.
    pub(super) fn sync_strip_filter(&mut self) {
        let text = self.explorer.filter.edit.text();
        let same_folder = match (&self.viewer.listing, self.explorer.folder()) {
            (Some(l), Some(f)) => crate::explorer::same_path(&l.folder, &f),
            _ => false,
        };
        // Kept with the file list put away too (closing it in a Looker View window dropped the
        // filter from the strip); its rows stay as they were while it's shut.
        let on = !text.trim().is_empty() && same_folder;
        let key = on.then(|| {
            let order = self.viewer.listing.as_ref().map_or(0, |l| l.order);
            (text.clone(), self.explorer.serial, self.explorer.found_len(), order)
        });
        if key == self.strip.map_key {
            return;
        }
        self.strip.map = key.as_ref().and_then(|_| {
            let l = self.viewer.listing.as_ref()?;
            let keep: HashSet<String> = self.explorer.found().filter_map(|i| self.explorer.rows.get(i)).map(|r| crate::explorer::norm(&r.path)).collect();
            Some(l.files().iter().enumerate().filter(|(_, f)| keep.contains(&crate::explorer::norm(&f.path))).map(|(i, _)| i).collect())
        });
        self.strip.map_key = key;
        self.strip.centered = None;
    }

    /// The explorer's filter narrows what the viewer shows (the strip and ←/→ follow it): Looker View's toolbar
    /// Filter is lit.
    pub(super) fn viewer_filtered(&self) -> bool {
        self.strip.map.is_some()
    }

    /// A cell of the unfiltered strip as it shows now (None: the filter leaves it out).
    pub(super) fn strip_cell_of(&self, raw: usize) -> Option<usize> {
        match &self.strip.map {
            Some(m) => m.binary_search(&raw).ok(),
            None => Some(raw),
        }
    }

    /// With the explorer's filter narrowing the strip: the file showing among the files let through, and how
    /// many there are (the status row's counter). None without a filter, or for a file it
    /// leaves out (the folder's count then).
    pub(super) fn strip_filtered_rank(&self) -> Option<(usize, usize)> {
        let m = self.strip.map.as_ref()?;
        let l = self.viewer.listing.as_ref()?;
        let raw = match &self.placeholder {
            Some(p) => l.rank_of(&p.path)?,
            None => *l.rank.get(self.viewer.index?)?,
        };
        Some((m.binary_search(&raw).ok()?, m.len()))
    }

    /// How many cells the strip has.
    pub(super) fn strip_len(&self) -> usize {
        if let Some(m) = &self.strip.map {
            return m.len();
        }
        match &self.viewer.listing {
            Some(l) => l.files().len(),
            _ => self.viewer.image_count(),
        }
    }

    /// Cell `i`: (path, stamp, cloud, the image index when Looker can open it).
    pub(super) fn strip_item(&self, i: usize) -> Option<(PathBuf, u64, bool, Option<usize>)> {
        let i = match &self.strip.map {
            Some(m) => *m.get(i)?,
            None => i,
        };
        let l = self.viewer.listing.as_ref()?;
        let f = l.files().get(i)?;
        Some((f.path.clone(), f.stamp, f.cloud, l.image_at_rank(i)))
    }

    /// With the filter on and `path` going (deleted): the file of the strip's to show next, the one after it, else the one
    /// before (of those `there`). Outer None: no filter, or it leaves `path` out. Inner None: nothing else is let through.
    pub(super) fn filtered_neighbour(&self, path: &Path, there: impl Fn(&Path) -> bool) -> Option<Option<(PathBuf, bool)>> {
        let l = self.viewer.listing.as_ref()?;
        self.strip.map.as_ref()?;
        let i = self.strip_cell_of(l.rank_of(path)?)?;
        let next = (i + 1..self.strip_len()).chain((0..i).rev()).filter_map(|k| self.strip_item(k)).find(|(p, ..)| there(p));
        Some(next.map(|(p, _, _, image)| (p, image.is_some())))
    }

    /// The cell that is current: the photo's, or the other file covering it.
    pub(super) fn strip_selected(&self) -> Option<usize> {
        if !self.strip_lists_all() {
            return self.strip_cell_of(self.viewer.index?);
        }
        let l = self.viewer.listing.as_ref()?;
        let raw = match &self.placeholder {
            Some(p) => l.rank_of(&p.path),
            None => self.viewer.index.and_then(|i| l.rank.get(i).copied()),
        }?;
        self.strip_cell_of(raw)
    }

    /// Cell `i`: its photo, or the file Looker can't open as a cover over the photo (a click, ←/→, Home/End).
    pub(super) fn open_strip_item(&mut self, i: usize) {
        match self.strip_item(i) {
            Some((path, _, _, Some(_))) => self.open_file(path),
            Some((path, ..)) => self.show_placeholder(path),
            None => {}
        }
    }

    pub(super) fn toggle_strip(&mut self) {
        if self.viewer.current.is_none() || self.folder_inspected() {
            return;
        }
        if self.clean_toggle(self.settings.strip_visible) {
            return;
        }
        self.settings.strip_visible = !self.settings.strip_visible;
        self.strip.centered = None;
        settings::save(&self.settings);
        self.slide_panels();
    }

    /// The wheel over the strip moves it a cell per notch.
    pub(super) fn scroll_strip(&mut self, delta: f32) {
        let pitch = self.cell_size().0 + SPACING;
        let s = &mut self.strip;
        let to = (s.target() - delta / 120.0 * pitch).clamp(s.min_scroll, s.max_scroll.max(s.min_scroll));
        s.scroll_to(to, true);
        s.following = false;
        self.invalidate();
    }

    pub(super) fn strip_grip_press(&mut self, y: f32) {
        self.strip.settle = None;
        self.strip.drag = Some((y, self.settings.strip_height));
    }

    pub(super) fn strip_grip_drag(&mut self, y: f32) {
        let Some((y0, h0)) = self.strip.drag else { return };
        let (_, wh) = self.size_dip();
        let cap = STRIP_MAX.min((wh - MIN_REST_H).max(STRIP_MIN));
        // Dragging up makes the strip taller.
        let h = (h0 + (y0 - y)).clamp(STRIP_MIN, cap).round();
        if h != self.settings.strip_height {
            self.settings.strip_height = h;
            self.strip.centered = None;
            self.layout_changed();
        }
    }

    pub(super) fn strip_grip_release(&mut self) {
        if self.strip.drag.take().is_some() {
            settings::save(&self.settings);
            self.invalidate();
        }
    }

    pub(super) fn strip_grip_reset(&mut self) {
        self.strip.drag = None;
        // It eases from where it is to its default, as the cards' edges do.
        self.strip.settle = Some(crate::motion::Settle::from(self.strip_h()));
        self.settings.strip_height = STRIP_HEIGHT;
        self.strip.centered = None;
        settings::save(&self.settings);
        self.layout_changed();
    }

    /// Finished thumbnails: onto the GPU and into the cache.
    pub(super) fn on_thumbs(&mut self) {
        let Some(pool) = self.thumbs.pool.clone() else { return };
        let Some(g) = &self.gfx else { return };
        for done in pool.take_results() {
            self.thumbs.pending.remove(&done.job);
            let Some((w, h, px)) = done.image else {
                self.thumbs.failed.insert(done.job);
                continue;
            };
            let Ok(bmp) = g.bitmap(w, h, &px) else {
                // On a lost device they're all asked for again once it's replaced (`App::gpu_lost`).
                if !g.lost() {
                    self.thumbs.failed.insert(done.job.clone());
                    self.thumbs.refused.push(done.job);
                    self.thumbs.refused_at = Some(Instant::now());
                }
                continue;
            };
            let key = (done.job.path.clone(), done.job.stamp);
            let thumb = Thumb { size: done.job.size, width: w, height: h, bmp, pixels: g.is_warp().then_some(px) };
            self.thumbs.cache.insert(key, Rc::new(thumb), (w * h * 4) as usize);
        }
        self.invalidate();
    }

    /// After a frame: load what has been on screen long enough (or is right by the current image), drop
    /// queued loads for everything that left the screen, and wake again for the ones still waiting.
    pub(super) fn pump_thumbs(&mut self) {
        if self.thumbs.refused_at.is_some_and(|t| t.elapsed() >= REFUSED_AGAIN) {
            self.thumbs.retry_refused();
            self.invalidate();
        }
        let wanted = std::mem::take(&mut self.thumbs.wanted);
        if wanted.is_empty() && self.thumbs.pending.is_empty() {
            self.thumbs.seen.clear();
            return;
        }
        let hwnd = self.hwnd;
        let t = &mut self.thumbs;
        let pool = t.pool.get_or_insert_with(|| thumbs::Pool::start(hwnd)).clone();
        let now = Instant::now();
        let mut waiting = false;
        // Each wanted job's rank: picked or under the cursor first, then outwards from the middle of what's drawn.
        let mid = wanted.len() / 2;
        let mut rank: HashMap<thumbs::Job, usize> = HashMap::with_capacity(wanted.len());
        for (i, (j, near)) in wanted.iter().enumerate() {
            let r = if *near { 0 } else { 1 + i.abs_diff(mid) };
            rank.entry(j.clone()).and_modify(|x| *x = (*x).min(r)).or_insert(r);
        }
        // Thumbnails that couldn't be made are asked for again after a while (it only grew before).
        if t.failed.len() > 4096 {
            t.failed.clear();
        }
        for (job, near) in wanted {
            if t.pending.contains(&job) {
                continue;
            }
            let since = *t.seen.entry((job.path.clone(), job.stamp)).or_insert(now);
            if near || now.duration_since(since).as_millis() >= DEBOUNCE_MS {
                t.pending.insert(job.clone());
                pool.submit(job);
            } else {
                waiting = true;
            }
        }
        for j in pool.retain_ranked(|j| rank.get(j).copied()) {
            t.pending.remove(&j);
        }
        let on_screen: HashSet<FileKey> = rank.keys().map(|j| (j.path.clone(), j.stamp)).collect();
        t.seen.retain(|k, _| on_screen.contains(k));
        if waiting {
            unsafe {
                SetTimer(Some(hwnd), TIMER_THUMBS, DEBOUNCE_MS as u32 + 5, None);
            }
        }
    }

    pub(super) fn strip_tooltip(&self, i: usize) -> Option<String> {
        let (path, _, _, img) = self.strip_item(i)?;
        let name = file_name(&path);
        Some(if img.is_some() { name } else { format!("{name}: not an image Looker can open") })
    }

    /// Draws the strip, loads what it shows, and records its hits. Returns whether it is still animating.
    pub(super) fn draw_strip(&mut self, g: &Gfx) -> bool {
        if self.slides.strip.value() <= 0.0 {
            return false;
        }
        self.sync_strip_filter();
        let r = self.strip_rect();
        // Only what is above the status row shows while it slides.
        let visible = D2D_RECT_F { bottom: r.bottom.min(self.content_bottom()), ..r };
        g.push_clip(visible);
        let (cw, ch) = self.cell_size();
        let pitch = cw + SPACING;
        let n = self.strip_len();
        let view_w = r.right - r.left;
        let content_w = SIDE * 2.0 + n as f32 * pitch - if n > 0 { SPACING } else { 0.0 };
        // The scroll that puts cell i's centre in the middle of the strip.
        let centre_on = |i: usize| SIDE + i as f32 * pitch + cw / 2.0 - view_w / 2.0;
        self.strip.min_scroll = centre_on(0);
        self.strip.max_scroll = centre_on(n.saturating_sub(1));
        self.hits.add(Hit::Strip, visible);

        // Follow the current image: glide to centre it, or jump when it is more than a screen away.
        let sel = self.strip_selected();
        if let Some(i) = sel {
            // The column changed width (a card sliding or resized): still centred, at once.
            let resized = self.strip.following && (self.strip.centered_w - view_w).abs() > 0.5;
            if self.strip.centered != Some((i, n)) || resized {
                let target = centre_on(i);
                let animate = !resized && self.strip.centered.is_some() && (target - self.strip.target()).abs() <= view_w;
                self.strip.scroll_to(target, animate);
                self.strip.centered = Some((i, n));
                self.strip.centered_w = view_w;
                self.strip.following = true;
            }
        }
        let fixed_frame = sel.is_some() && self.strip.following;
        let (mut scroll, moving) = self.strip.scroll_now();
        scroll = scroll.clamp(self.strip.min_scroll, self.strip.max_scroll);

        let want = self.thumb_px();
        let fill = self.settings.strip_fill;
        let top = r.bottom - BOTTOM_PAD - ch;
        let first = (((scroll - SIDE) / pitch).floor().max(0.0)) as usize;
        let last = (((scroll + view_w - SIDE) / pitch).ceil().max(0.0) as usize).min(n);
        // Edge fades where cells run past the edge: they fade out into the photo's background.
        let lf = self.fades.get(Hit::StripFadeLeft, scroll > 0.5);
        let rf = self.fades.get(Hit::StripFadeRight, content_w - view_w - scroll > 0.5);
        g.push_clip(r);
        g.push_hfade_layer(r, FADE_W, lf, rf);
        let mut videos = Vec::new();
        let cells_from = self.hits.len();
        for i in first..last {
            let Some((path, stamp, cloud, img)) = self.strip_item(i) else { break };
            let cell = rect(g.snap(r.left + SIDE + i as f32 * pitch - scroll), top, cw, ch);
            self.hits.add(Hit::StripCell(i), cell);
            let selected = sel == Some(i);
            let hover = self.fades.hover(Hit::StripCell(i), self.hover == Some(Hit::StripCell(i)));
            let pressed = self.pressed == Some(Hit::StripCell(i)) && self.hover == Some(Hit::StripCell(i));
            let th = theme::t();
            g.fill_round(cell, 5.0, rgb(th.field));

            // Thumbnail, letterboxed in the cell inside its 2 px border (or filling it, cropped).
            let mut cell_want = want;
            let inner = D2D_RECT_F { left: cell.left + 2.0, top: cell.top + 2.0, right: cell.right - 2.0, bottom: cell.bottom - 2.0 };
            // An archive shows as an EXE does, its icon and extension, not the first picture inside.
            let archive = img.is_some() && format::of_path(&path) == format::Format::Archive;
            if img.is_none() || archive {
                // A file Looker can't open: Windows' icon for its type (the explorer's file glyph if it has none)
                // and its extension.
                let ext = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                let mid = (inner.top + inner.bottom) / 2.0;
                let side = ((inner.bottom - inner.top) - 32.0).clamp(16.0, 48.0).floor();
                // The icon and the extension under it, centred together in the cell (they sat high).
                let group_top = g.snap(mid - (side + 6.0 + 16.0) / 2.0);
                let label_top = group_top + side + 6.0;
                let icon_r = rect(inner.left, group_top, inner.right - inner.left, side);
                // A program's own icon (as the explorer's rows and the viewer's cover), else its type's.
                let kind = super::explorer_view::file_icon_of(&path, cloud);
                let shown = !ext.is_empty() && super::explorer_view::shell_icon_at(g, &kind, icon_r, side, 1.0, None);
                if !shown {
                    let glyph_y = if ext.is_empty() { mid - 10.0 } else { group_top + side / 2.0 - 10.0 };
                    g.text(&[0xE7C3], &g.fonts.icons, rect(inner.left, glyph_y, inner.right - inner.left, 20.0), gfx::rgba(th.icon, 0.45), Align::Center);
                }
                if !ext.is_empty() {
                    g.text(&wide(&ext), &g.fonts.caption, rect(inner.left + 4.0, label_top, (inner.right - inner.left - 8.0).max(0.0), 16.0), gfx::rgba(th.label, 0.7), Align::Center);
                }
            } else if let Some(t) = self.thumbs.get(&path, stamp) {
                if fill {
                    t.draw_fill(g, inner);
                    // Cropped, it shows bigger: ask for one sharp enough for that.
                    cell_want = ((want as f32 * t.fill_factor(inner) / 64.0).ceil() as u32 * 64).clamp(want, 2048);
                } else {
                    t.draw_fit(g, inner);
                }
                // A video: its length in the corner (asked of the explorer's meta thread).
                if matches!(format::of_path(&path), format::Format::Video | format::Format::Audio) && inner.bottom - inner.top >= video::BADGE_MIN_H {
                    match self.explorer.meta.get(&crate::explorer::norm(&path)).filter(|m| m.stamp == stamp) {
                        Some(m) => {
                            if let Some(d) = m.duration_us {
                                video::draw_duration_badge(g, inner, d);
                            }
                        }
                        None => videos.push((path.clone(), stamp, cloud)),
                    }
                }
            }
            // Looker's red icon for the file's type at the bottom left, on cells tall enough.
            if img.is_some() && !archive && inner.bottom - inner.top >= 40.0 {
                if let Some(e) = path.extension().map(|e| e.to_string_lossy().to_lowercase()) {
                    const ICON: f32 = 16.0;
                    if let Some(icon) = crate::file_icons::icon(&e, (ICON * g.dpi / 96.0).round() as u32) {
                        g.draw_icon(&icon, rect(inner.left + 4.0, inner.bottom - 4.0 - ICON, ICON, ICON), ICON, 1.0, None);
                    }
                }
            }
            // As VEIL's screenshot app's strip: an ink wash and outline on hover, the accent round the current photo.
            if pressed {
                g.fill_round(inner, 3.0, gfx::rgba(th.ink, 0.20));
            } else if hover > 0.0 {
                g.fill_round(inner, 3.0, gfx::rgba(th.ink, 0.10 * hover));
            }
            let border = if selected && !fixed_frame {
                Some(rgb(th.accent))
            } else if pressed {
                Some(rgb(th.accent))
            } else if hover > 0.0 {
                Some(gfx::rgba(th.ink, 0.6 * hover))
            } else {
                None
            };
            if let Some(c) = border {
                g.outline_round(cell, 5.0, c, 2.0);
            }

            // Load it (again, sharper) unless one of the right size is here or on its way.
            if img.is_some() && !archive {
                self.thumbs.want(&path, stamp, cell_want, cloud, sel.is_some_and(|s| s.abs_diff(i) <= NEAR));
            }
        }
        g.pop_layer();
        // A cell half past the strip's end can't be pressed over the card beside it.
        self.hits.clip_since(cells_from, r);
        if !videos.is_empty() {
            self.want_meta(&videos);
        }
        // The selection frame, fixed in the middle: the cells glide under it to the current photo.
        if fixed_frame {
            let frame = rect(g.snap(r.left + view_w / 2.0 - cw / 2.0), top, cw, ch);
            g.outline_round(frame, 5.0, rgb(theme::t().accent), 2.0);
        }
        g.pop_clip();

        // The grip: the top band, a line that shows on hover and turns accent while dragging.
        // Reaching up past the band into the gap above, `ui::GRIP` tall in all.
        let grip = rect(r.left, r.top - (ui::GRIP - TOP_PAD), r.right - r.left, ui::GRIP);
        self.hits.add(Hit::StripGrip, grip);
        let dragging = self.strip.drag.is_some();
        let t = self.fades.hover(Hit::StripGrip, self.hover == Some(Hit::StripGrip) || dragging);
        ui::grip_line(g, rect(r.left + 16.0, r.top, r.right - r.left - 32.0, 2.0), t, dragging);
        g.pop_clip();
        moving
    }
}
