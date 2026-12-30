//! What image is current, what is on screen, and which decodes run: the progressive loading of
//! `ImageViewport.ShowAsync` / `DecodeStagesAsync` and the preload scheduler, minus the async.
//!
//! - Navigation never waits for a decode. The previous image stays up until the new one's first frame lands, or
//!   its thumbnail (`App::decoding_stand_in`) as soon as there is one.
//! - Two tiers: a placeholder (`engine::low_for`: half the sharp box, at most `LOW_DIM` long), then the viewport's
//!   sharp bucket swapped in over it (same native size, so no zoom jump). When the sharp bucket is no bigger than
//!   the placeholder, or the format decodes whole for a small box too (`engine::low_tier_pays`), there is one tier.
//! - Burst coalescing: a navigation within 200 ms of the previous one (held key, wheel run) waits 50 ms before
//!   its placeholder decode and 120 ms before its sharp one, so a run only pays for the images it stops on.
//!   Cached frames still show at every step, and preloads are scheduled at once.
//! - A queued preload of the image that just became current is promoted rather than decoded again.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer};

use crate::decode::{Decoded, Job, Pool, Priority};
use crate::engine::{self, FULL, Key, LOW_DIM, Lru, Tier};
use crate::folder::Listing;
use crate::format::Format;
use crate::gfx::Gfx;
use crate::imaging::{MAX_EDGE, VECTOR_MAX_EDGE};
use crate::pages::Layout;

pub const TIMER_SETTLE: usize = 4;
pub const TIMER_ANIM: usize = 3;
/// The previous file's picture, kept up while the next one decodes, goes after `STALE_MS` (each viewer its own).
pub const TIMER_STALE: usize = 21;
/// The timers of every other preview's viewer (`Viewer::own_timers`): three each from here up, never used twice.
pub const OWN_TIMERS: usize = 0x10000;
const STALE_MS: u32 = 400;
/// A file that couldn't be read is tried again this long after, when it's opened again or its folder changes.
const TRY_AGAIN: Duration = Duration::from_secs(2);
const BURST_WINDOW: Duration = Duration::from_millis(200);
const LOW_SETTLE: Duration = Duration::from_millis(50);
const SHARP_SETTLE: Duration = Duration::from_millis(120);
/// GPU upload time one WM_DECODED spends on preloads before handing the rest to the next message.
const UPLOAD_BUDGET: Duration = Duration::from_millis(4);
pub const DEFAULT_BUDGET: usize = 512 << 20;

/// One decoded image on the GPU.
pub struct Entry {
    pub key: Key,
    /// One bitmap for a still image; every frame of an animation, with its delay.
    pub frames: RefCell<Vec<(ID2D1Bitmap1, u32)>>,
    pub width: u32,
    pub height: u32,
    pub native_w: u32,
    pub native_h: u32,
    pub format: Format,
    pub taken: Option<FILETIME>,
    pub pages: u32,
    pub vector: bool,
    pub histogram: Option<Rc<crate::metadata::Histogram>>,
    /// A document's page strip (PDF); `None` for an image.
    pub layout: Option<Rc<Layout>>,
    /// Render pixels per page pixel for every page of this decode (`frames[0]` is page 1).
    pub page_scale: f64,
    /// Pages after the first rendered so far (slot 0 stays empty: page 1 is `frames[0]`).
    pages_resident: RefCell<Vec<Option<ID2D1Bitmap1>>>,
    /// The decoded pixels, kept only while drawing on WARP so the bitmaps can be re-made on the GPU.
    pixels: RefCell<Option<Vec<Vec<u8>>>>,
    /// The pixels' colour space (the GPU converts them under scRGB, see gfx.rs).
    colour: crate::imaging::Colour,
    /// GPU bytes per pixel: 8 for the half-float bitmaps of scRGB, else 4.
    bpp: usize,
    /// The colour generation (colour.rs) the bitmaps were made for.
    generation: u32,
    /// A full-size decode past the GPU's biggest bitmap: its tiles, which the viewer draws (`frames` holds a small
    /// overview for everything else, `Gfx::photo_overview`).
    pub tiles: Option<Rc<crate::gfx::Tiles>>,
}

impl Entry {
    pub fn animated(&self) -> bool {
        self.frames.borrow().len() > 1
    }

    /// How sharp a decode is, for picking the best of a file's: its pixel count (a document's first page).
    fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// Its colours lie between black and SDR white (see `Gfx::draw_photo`): sRGB, or already in the monitor's
    /// profile.
    pub fn sdr(&self) -> bool {
        matches!(self.colour, crate::imaging::Colour::Srgb | crate::imaging::Colour::Display)
    }
    fn bytes(&self) -> usize {
        match &self.layout {
            // Budgeted at what its pages can grow to, like the C# page set.
            Some(l) => self.page_bytes() * l.pages.len().min(self.resident_limit()),
            None => self.width as usize * self.height as usize * self.bpp * self.frames.borrow().len(),
        }
    }

    pub fn page_count(&self) -> usize {
        self.layout.as_ref().map_or(0, |l| l.pages.len())
    }

    /// The bitmap size page `i` renders to in this decode.
    pub fn page_pixels(&self, i: usize) -> (u32, u32) {
        let Some(r) = self.layout.as_ref().and_then(|l| l.pages.get(i)) else { return (self.width, self.height) };
        crate::imaging::pdf::page_pixels((r.w as f32, r.h as f32), self.page_scale)
    }

    fn page_bytes(&self) -> usize {
        self.layout.as_ref().map_or(0, |l| {
            let (w, h) = crate::imaging::pdf::page_pixels((l.max_w as f32, l.max_h as f32), self.page_scale);
            w as usize * h as usize * 4
        })
    }

    fn resident_limit(&self) -> usize {
        crate::pages::resident_limit(self.page_bytes())
    }

    /// Page `i` when it has rendered (page 1 always has).
    pub fn page_bitmap(&self, i: usize) -> Option<ID2D1Bitmap1> {
        if i == 0 {
            return self.frames.borrow().first().map(|f| f.0.clone());
        }
        self.pages_resident.borrow().get(i).cloned().flatten()
    }

    /// A page rendered: keep it, first dropping the page furthest from `near` when at the limit.
    pub fn store_page(&self, i: usize, bmp: ID2D1Bitmap1, near: usize) {
        let mut slots = self.pages_resident.borrow_mut();
        if i == 0 || i >= slots.len() {
            return;
        }
        let resident: Vec<usize> = (1..slots.len()).filter(|&p| slots[p].is_some()).collect();
        if let Some(v) = crate::pages::victim(&resident, near, self.resident_limit()) {
            slots[v] = None;
        }
        slots[i] = Some(bmp);
    }

    /// The long edge a decode bucket measures, as decoded and at full size: the image's, or a document's
    /// longest page edge.
    fn unit(&self) -> (u32, u32) {
        match &self.layout {
            Some(l) => ((l.max_edge() * self.page_scale).round() as u32, l.max_edge().round() as u32),
            None => (self.width.max(self.height), self.native_w.max(self.native_h)),
        }
    }

    /// The bitmap holds the image's own pixels: a raster decoded at full size (not a fit decode, not a vector or
    /// a document rendered at some scale), so magnified it may be drawn as hard pixels.
    pub fn full_size(&self) -> bool {
        !self.vector && self.layout.is_none() && self.width.max(self.height) >= self.native_w.max(self.native_h)
    }

    /// The same decode under another key (the file was renamed). Bitmaps are shared, not copied.
    fn rekeyed(&self, key: Key) -> Entry {
        Entry {
            key,
            frames: RefCell::new(self.frames.borrow().clone()),
            width: self.width,
            height: self.height,
            native_w: self.native_w,
            native_h: self.native_h,
            format: self.format,
            taken: self.taken,
            pages: self.pages,
            vector: self.vector,
            histogram: self.histogram.clone(),
            layout: self.layout.clone(),
            page_scale: self.page_scale,
            pages_resident: RefCell::new(self.pages_resident.borrow().clone()),
            pixels: RefCell::new(self.pixels.borrow_mut().take()),
            colour: self.colour.clone(),
            bpp: self.bpp,
            generation: self.generation,
            tiles: self.tiles.clone(),
        }
    }
}

/// What the window must do after a viewer call.
#[derive(Default)]
pub struct Outcome {
    /// A new image is on screen: reset the zoom to fit this native size.
    pub reset_view: Option<(u32, u32)>,
    pub redraw: bool,
    /// The picture was replaced at the zoom it has: it may need a sharper decode.
    pub sharpen: bool,
}

impl Outcome {
    fn merge(&mut self, o: Outcome) {
        if o.reset_view.is_some() {
            self.reset_view = o.reset_view;
        }
        self.redraw |= o.redraw;
        self.sharpen |= o.sharpen;
    }
}

/// What deleting a file did to the view.
pub enum Removed {
    /// Not the current image: only the folder changed.
    Other,
    /// The current image went; the next one is being shown.
    Current(Outcome),
    /// It was the folder's last image.
    Emptied,
}

/// An online-only cloud file (OneDrive, Dropbox) being downloaded so it can be shown.
struct Fetch {
    state: AtomicU32,
    percent: AtomicU32,
}

const FETCHING: u32 = 0;
const FETCHED: u32 = 1;
const FETCH_FAILED: u32 = 2;
/// Read off a video, sound or archive's start and end before it opens; the rest comes down as it's played or read.
const FETCH_ENDS: u64 = 4 << 20;

impl Fetch {
    /// Reads `path`, which has its cloud app download it, after `wait`; stops when nobody's waiting for it any more.
    /// Says how it's going with WM_DECODED.
    fn start(path: PathBuf, hwnd: HWND, wait: Duration) -> Arc<Fetch> {
        let fetch = Arc::new(Fetch { state: AtomicU32::new(FETCHING), percent: AtomicU32::new(0) });
        let (f, h) = (fetch.clone(), hwnd.0 as isize);
        let spawned = std::thread::Builder::new().name("cloud-fetch".into()).spawn(move || {
            std::thread::sleep(wait);
            let say = || unsafe {
                let _ = PostMessageW(Some(HWND(h as _)), crate::decode::WM_DECODED, WPARAM(0), LPARAM(0));
            };
            let wanted = || Arc::strong_count(&f) > 1;
            let ok = Self::read(&path, &wanted, &|p| {
                if f.percent.swap(p, Ordering::AcqRel) != p {
                    say();
                }
            });
            f.state.store(if ok { FETCHED } else { FETCH_FAILED }, Ordering::Release);
            if wanted() {
                say();
            }
        });
        if spawned.is_err() {
            fetch.state.store(FETCH_FAILED, Ordering::Release);
        }
        fetch
    }

    fn read(path: &Path, wanted: &dyn Fn() -> bool, percent: &dyn Fn(u32)) -> bool {
        use crate::format::Format;
        use std::io::{Read, Seek, SeekFrom};
        if !wanted() {
            return true;
        }
        let Ok(mut file) = std::fs::File::open(path) else { return false };
        let size = file.metadata().map_or(0, |m| m.len());
        let ends = matches!(crate::format::of_path(path), Format::Video | Format::Audio | Format::Archive) && size > 2 * FETCH_ENDS;
        let mut buf = vec![0u8; 256 << 10];
        let mut at = 0u64;
        while at < size && wanted() {
            if ends && at >= FETCH_ENDS && at < size - FETCH_ENDS {
                at = size - FETCH_ENDS;
                if file.seek(SeekFrom::Start(at)).is_err() {
                    return false;
                }
            }
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => at += n as u64,
                Err(_) => return false,
            }
            if !ends {
                percent((at * 100 / size) as u32);
            }
        }
        true
    }
}

pub struct Viewer {
    hwnd: HWND,
    pub pool: Arc<Pool>,
    cache: Lru<Key, Rc<Entry>>,
    /// Submitted and not yet back (queued or running).
    pending: HashSet<Key>,
    /// Big decodes uploading a band per WM_DECODED (their keys stay in `pending` meanwhile).
    staging: Vec<Staging>,
    /// Current-image requests waiting out a burst.
    deferred: Vec<(Key, Instant)>,
    /// The preload window last scheduled, for deciding whether a finished preload is still wanted.
    window: HashSet<Key>,
    failed: HashMap<(PathBuf, u64), Failure>,
    /// Photos with a picture up whose sharper decode failed: they stay as sharp as they got until opened again.
    stuck: HashSet<(PathBuf, u64)>,
    /// The current file was rewritten (`recheck`): its new picture takes the old one's place, at the zoom it has.
    in_place: bool,
    /// The current file's size as the last listing had it.
    size_was: Option<u64>,
    /// Photos whose tiled full-size upload failed (out of GPU memory): zoom stops at the biggest single bitmap.
    untiled: HashSet<(PathBuf, u64)>,
    pub listing: Option<Listing>,
    pub index: Option<usize>,
    /// The image the user is on (path, last-write stamp).
    pub current: Option<(PathBuf, u64)>,
    /// The current image is an online-only cloud file on its way down (`Fetch`): nothing opens it until it's here.
    fetch: Option<Arc<Fetch>>,
    /// What is drawn: the current image, or the previous one until the current one's first frame lands.
    pub shown: Option<Rc<Entry>>,
    pub error: Option<String>,
    pub anim_frame: usize,
    /// Its animation timer's id: each preview's viewer has its own.
    pub anim_timer: usize,
    /// Its stale-picture timer's id, and its settle timer's.
    pub stale_timer: usize,
    pub settle_timer: usize,
    /// Space stopped the animation on its current frame.
    anim_paused: bool,
    forward: bool,
    last_nav: Option<Instant>,
    /// The sharp bucket for the current viewport.
    sharp: i32,
    /// The viewport in device pixels.
    fit_box: (u32, u32),
}

impl Viewer {
    pub fn new(hwnd: HWND, pool: Arc<Pool>) -> Viewer {
        Viewer {
            hwnd,
            pool,
            cache: Lru::new(DEFAULT_BUDGET),
            pending: HashSet::new(),
            staging: Vec::new(),
            untiled: HashSet::new(),
            deferred: Vec::new(),
            window: HashSet::new(),
            failed: HashMap::new(),
            stuck: HashSet::new(),
            in_place: false,
            size_was: None,
            listing: None,
            index: None,
            current: None,
            fetch: None,
            shown: None,
            error: None,
            anim_frame: 0,
            anim_timer: TIMER_ANIM,
            stale_timer: TIMER_STALE,
            settle_timer: TIMER_SETTLE,
            anim_paused: false,
            forward: true,
            last_nav: None,
            sharp: engine::bucket_for(LOW_DIM),
            fit_box: (LOW_DIM, LOW_DIM),
        }
    }

    /// Timers of its own, for a preview beside the window's first one (sharing them, two of these stopped each other's).
    pub fn own_timers(&mut self) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(OWN_TIMERS);
        let n = NEXT.fetch_add(3, Ordering::Relaxed);
        (self.anim_timer, self.stale_timer, self.settle_timer) = (n, n + 1, n + 2);
    }

    /// Decodes submitted before the viewer existed (the launch image, from `main`).
    pub fn adopt_pending(&mut self, keys: impl IntoIterator<Item = Key>) {
        self.pending.extend(keys);
    }

    /// The viewport changed size or DPI: the sharp tier follows it.
    pub fn set_fit_box(&mut self, w: u32, h: u32) {
        self.fit_box = (w, h);
        self.sharp = engine::bucket_box(w, h);
    }

    /// The sharp bucket for a fit box, as `main` predicts it before the window exists.
    pub fn sharp_bucket_for(w: u32, h: u32) -> i32 {
        engine::bucket_box(w, h)
    }

    /// Whether a placeholder tier is worth decoding: only when the sharp one is bigger than it.
    pub fn uses_low_tier(sharp: i32) -> bool {
        let (w, h) = engine::box_for(sharp);
        w.max(h) > LOW_DIM
    }

    /// The shown entry when it is the current image (not the previous one still on screen).
    pub fn current_entry(&self) -> Option<&Rc<Entry>> {
        let (p, s) = self.current.as_ref()?;
        self.shown.as_ref().filter(|e| &e.key.path == p && e.key.stamp == *s)
    }

    /// The decode a rendered page belongs to, if it is still around.
    pub fn entry_for(&self, key: &Key) -> Option<Rc<Entry>> {
        if let Some(s) = self.shown.as_ref().filter(|s| s.key == *key) {
            return Some(s.clone());
        }
        self.cache.values().find(|e| e.key == *key).cloned()
    }

    /// Page `i` of a file from any of its decodes: another tier stands in, stretched, while this one's
    /// render is on its way (a zoom upgrade doesn't flash white pages).
    pub fn page_stand_in(&self, path: &Path, stamp: u64, i: usize) -> Option<ID2D1Bitmap1> {
        let mut tiers: Vec<&Rc<Entry>> = self.cache.values().filter(|e| e.key.path == path && e.key.stamp == stamp).collect();
        tiers.sort_by(|a, b| b.page_scale.total_cmp(&a.page_scale));
        tiers.into_iter().find_map(|e| e.page_bitmap(i))
    }

    pub fn image_count(&self) -> usize {
        self.listing.as_ref().map_or(0, |l| l.images.len())
    }

    // --- Navigation ---------------------------------------------------------------------------------

    pub fn show_index(&mut self, i: usize, gfx: Option<&Gfx>) -> Outcome {
        let Some(l) = &self.listing else { return Outcome::default() };
        let Some(e) = l.images.get(i) else { return Outcome::default() };
        let (path, stamp) = (e.path.clone(), e.stamp);
        if let Some(cur) = self.index {
            self.forward = i >= cur;
        }
        self.index = Some(i);
        self.show(path, stamp, gfx)
    }

    /// One step through the folder, wrapping at the ends like the C# app.
    pub fn step(&mut self, delta: isize, gfx: Option<&Gfx>) -> Outcome {
        let (n, Some(i)) = (self.image_count(), self.index) else { return Outcome::default() };
        if n < 2 {
            return Outcome::default();
        }
        let j = ((i as isize + delta) % n as isize + n as isize) % n as isize;
        let out = self.show_index(j as usize, gfx);
        self.forward = delta > 0;
        out
    }

    pub fn show(&mut self, path: PathBuf, stamp: u64, _gfx: Option<&Gfx>) -> Outcome {
        let now = Instant::now();
        let burst = self.last_nav.is_some_and(|t| now - t < BURST_WINDOW);
        self.last_nav = Some(now);
        self.current = Some((path.clone(), stamp));
        self.fetch = None;
        let id = (path.clone(), stamp);
        self.stuck.remove(&id);
        self.in_place = false;
        if self.failed.get(&id).is_some_and(Failure::may_pass) {
            self.failed.remove(&id); // locked by another app, still being copied: it may open now
        }
        self.error = self.failed.get(&id).map(|f| f.why.clone());
        if self.error.is_some() {
            self.shown = None; // "Can't display", not the previous photo
        }
        self.deferred.clear();
        self.restart_animation();
        let mut out = Outcome { redraw: true, ..Default::default() };

        if let Some(best) = self.best_cached(&path, stamp) {
            if self.shown.as_ref().is_none_or(|s| !Rc::ptr_eq(s, &best)) {
                out.reset_view = Some((best.native_w, best.native_h));
                self.shown = Some(best.clone());
                self.restart_animation();
            }
            if !self.covers(&best) && !(best.animated() && !engine::is_low(best.key.bucket)) {
                self.request(Key::new(&path, stamp, self.sharp), if burst { SHARP_SETTLE } else { Duration::ZERO });
            }
        } else if self.error.is_none() && self.online_only(&path) {
            // Not on this PC yet: the last file goes at once, and it's downloaded first, on a thread of its own
            // (the last file stayed up as if nothing had happened, and a text file held the window up).
            self.shown = None;
            self.fetch = Some(Fetch::start(path.clone(), self.hwnd, if burst { SHARP_SETTLE } else { Duration::ZERO }));
        } else if self.error.is_none() {
            if Self::uses_low_tier(self.sharp) && engine::low_tier_pays(&path) {
                self.request(Key::new(&path, stamp, engine::low_for(self.sharp)), if burst { LOW_SETTLE } else { Duration::ZERO });
            }
            self.request(Key::new(&path, stamp, self.sharp), if burst { SHARP_SETTLE } else { Duration::ZERO });
        }
        self.schedule_preloads();
        // The last file's picture stays up while this one decodes (no flash between photos), but not for long: under
        // this file's name it would pass for it (a slow file, a network share).
        unsafe {
            if self.current_entry().is_none() && self.error.is_none() && self.shown.is_some() {
                SetTimer(Some(self.hwnd), self.stale_timer, STALE_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), self.stale_timer);
            }
        }
        out
    }

    /// `STALE_MS` after a `show`: the last file's picture, still up, goes (the page and "Loading…" instead).
    /// True when that changed what's drawn.
    pub fn on_stale_timer(&mut self) -> bool {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.stale_timer);
        }
        if self.current.is_some() && self.current_entry().is_none() && self.error.is_none() && self.shown.is_some() {
            self.shown = None;
            return true;
        }
        false
    }

    /// Whether `path` is an online-only cloud file: as the folder's listing has it, looked at again when that says so (it
    /// may have come down since).
    fn online_only(&self, path: &Path) -> bool {
        let listed = self.listing.as_ref().zip(self.index).and_then(|(l, i)| l.images.get(i)).filter(|e| e.path == path);
        listed.is_none_or(|e| e.cloud) && crate::reach::ask(path, crate::folder::online_only).unwrap_or(false)
    }

    /// The current file isn't on this PC yet (or couldn't be downloaded): nothing may open it.
    pub fn held(&self) -> bool {
        self.fetch.is_some()
    }

    /// How much of the current file has been downloaded, in percent, while it's on its way.
    pub fn downloading(&self) -> Option<u32> {
        self.fetch.as_ref().filter(|f| f.state.load(Ordering::Acquire) == FETCHING).map(|f| f.percent.load(Ordering::Acquire))
    }

    /// The current file is still decoding, nothing of it up yet ("Loading…").
    pub fn loading(&self) -> bool {
        self.current.is_some() && self.shown.is_none() && self.error.is_none()
    }

    /// Nothing of the current file is up yet, though the one before may be.
    pub fn behind(&self) -> bool {
        self.current.as_ref().is_some_and(|(p, _)| self.shown.as_ref().is_none_or(|e| e.key.path != *p)) && self.error.is_none()
    }

    pub fn close(&mut self) {
        self.listing = None;
        self.index = None;
        self.current = None;
        self.fetch = None;
        self.shown = None;
        self.error = None;
        self.deferred.clear();
        self.window.clear();
        self.cache.clear();
        for k in self.pool.retain(|_| false) {
            self.pending.remove(&k);
        }
        self.restart_animation();
    }

    /// A folder listing arrived (or changed): find the current image in it and preload around it.
    pub fn set_listing(&mut self, listing: Listing) -> bool {
        let Some((cur, _)) = &self.current else { return false };
        if Some(listing.folder.as_path()) != cur.parent() {
            return false;
        }
        self.size_was = self.listing.as_ref().zip(self.index).and_then(|(l, i)| l.images.get(i)).filter(|e| &e.path == cur).map(|e| e.size);
        self.index = listing.index_of(cur);
        self.listing = Some(listing);
        self.schedule_preloads();
        true
    }

    /// After a new listing: the current file is decoded again if it was rewritten since it was read (saved in another
    /// app, or only half copied then), or if it couldn't be read. The picture up stays until the new one lands. Whether
    /// the file was rewritten.
    pub fn recheck(&mut self) -> bool {
        let was = self.size_was.take();
        let (Some((cur, stamp)), Some(l), Some(i)) = (self.current.clone(), self.listing.as_mut(), self.index) else { return false };
        let Some(e) = l.images.get(i).filter(|e| !e.cloud && self.fetch.is_none()) else { return false };
        let (path, mut now, mut size) = (e.path.clone(), e.stamp, e.size);
        if now != stamp || was.is_some_and(|w| w != size) {
            // (A folder's own record of a file can be behind the file's.)
            now = l.refresh(&path).unwrap_or(now);
            size = l.images.get(i).map_or(size, |e| e.size);
        }
        let rewritten = now != stamp || was.is_some_and(|w| w != size);
        let again = self.failed.get(&(cur.clone(), stamp)).is_some_and(Failure::may_pass);
        if !rewritten && !again {
            return false;
        }
        self.forget(&cur);
        self.deferred.clear();
        if let Some(s) = self.shown.clone().filter(|s| now == stamp && s.key.path == cur) {
            // The same write time over other contents: what's up is an old one all the same.
            self.shown = Some(Rc::new(s.rekeyed(Key::new(&cur, !now, s.key.bucket))));
        }
        self.current = Some((cur.clone(), now));
        self.in_place = true;
        self.request(Key::new(&cur, now, self.sharp), Duration::ZERO);
        rewritten
    }

    /// The current file was rewritten with the same picture in it (its details were saved): the decodes stand.
    pub fn same_picture(&mut self, path: &Path, stamp: u64) {
        self.rekey(path, path, Some(stamp));
        if let Some((_, s)) = self.current.as_mut().filter(|(p, _)| p == path) {
            *s = stamp;
        }
    }

    /// The decode cache's memory budget (Settings).
    pub fn set_budget(&mut self, bytes: usize) {
        self.cache.budget = bytes.max(64 << 20);
    }

    /// Forgets every cached decode (Reset Looker); what is on screen stays until the next navigation.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.failed.clear();
        self.stuck.clear();
    }

    /// The colour space changed (colour.rs): every decode is for the old one. Decodes the current image again;
    /// what is on screen stays until it lands.
    pub fn colour_changed(&mut self) {
        self.cache.clear();
        if let Some((p, s)) = self.current.clone() {
            self.request(Key::new(&p, s, self.sharp), Duration::ZERO);
        }
        self.schedule_preloads();
    }

    /// The theme changed: text files are drawn in its colours (`imaging/text.rs`), and so is the floor under a 3D model's
    /// still, so theirs are drawn again.
    pub fn theme_changed(&mut self) {
        let themed = |p: &Path| matches!(crate::format::of_path(p), Format::Text | Format::Model);
        let keys: Vec<Key> = self.cache.keys().filter(|k| themed(&k.path)).cloned().collect();
        for k in keys {
            self.cache.remove(&k);
        }
        if let Some((p, s)) = self.current.clone().filter(|(p, _)| themed(p)) {
            self.request(Key::new(&p, s, self.sharp), Duration::ZERO);
        }
    }

    /// Drops every cached decode and remembered failure of a file (it was rewritten or deleted).
    pub fn forget(&mut self, path: &Path) {
        let keys: Vec<Key> = self.cache.keys().filter(|k| k.path == path).cloned().collect();
        for k in keys {
            self.cache.remove(&k);
        }
        self.failed.retain(|(p, _), _| p != path);
        self.stuck.retain(|(p, _)| p != path);
    }

    /// The file crashed its decode host after its first picture was up (a document's later page): it's "Can't display" from
    /// now on, its decodes dropped. Whether it's the current one.
    pub fn set_aside(&mut self, path: &Path, stamp: u64, why: &str) -> bool {
        self.forget(path);
        self.failed.insert((path.to_path_buf(), stamp), Failure { why: why.to_string(), at: Instant::now(), crashed: true });
        let current = self.current.as_ref().is_some_and(|(p, s)| p == path && *s == stamp);
        if current {
            self.shown = None;
            self.error = Some(why.to_string());
        }
        current
    }

    /// A file was renamed: its decodes move to the new name, so the pixels on screen stay put and nothing is
    /// decoded again, and the folder re-sorts with the current image still current.
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        self.rekey(from, to, None);
        let failed: Vec<_> = self.failed.keys().filter(|(p, _)| p == from).cloned().collect();
        for (p, stamp) in failed {
            if let Some(e) = self.failed.remove(&(p, stamp)) {
                self.failed.insert((to.to_path_buf(), stamp), e);
            }
        }
        // (Still decoding under its old name: that one no longer counts, so it's asked for again.)
        let undecoded = self.current_entry().is_none() && self.error.is_none();
        let mut again = None;
        if let Some((p, s)) = &mut self.current {
            if p == from {
                *p = to.to_path_buf();
                again = Some(*s).filter(|_| undecoded && self.fetch.is_none());
            }
        }
        if let Some(s) = again {
            self.request(Key::new(to, s, self.sharp), Duration::ZERO);
        }
        if let Some(l) = &mut self.listing {
            l.rename(from, to);
            let cur = self.current.as_ref().map(|(p, _)| p.clone());
            self.index = cur.and_then(|c| l.index_of(&c));
        }
        self.schedule_preloads();
    }

    /// The decodes of `from` go by `to`'s name now, and by another write time if given.
    fn rekey(&mut self, from: &Path, to: &Path, stamp: Option<u64>) {
        let mut moved: Vec<(Rc<Entry>, Rc<Entry>)> = Vec::new();
        let keys: Vec<Key> = self.cache.keys().filter(|k| k.path == from).cloned().collect();
        for k in keys {
            let Some(old) = self.cache.remove(&k) else { continue };
            let key = Key::new(to, stamp.unwrap_or(k.stamp), k.bucket);
            let new = Rc::new(old.rekeyed(key.clone()));
            self.cache.insert(key, new.clone(), new.bytes());
            moved.push((old, new));
        }
        if let Some(s) = self.shown.clone().filter(|s| s.key.path == from) {
            let new = moved
                .iter()
                .find(|(o, _)| Rc::ptr_eq(o, &s))
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| Rc::new(s.rekeyed(Key::new(to, stamp.unwrap_or(s.key.stamp), s.key.bucket))));
            self.shown = Some(new);
        }
    }

    /// A decode didn't work out (or its picture couldn't go to the graphics card). A photo with some picture keeps that;
    /// one without is "Can't display". True when that changed what's drawn.
    fn decode_failed(&mut self, key: Key, why: String) -> bool {
        let id = (key.path, key.stamp);
        let up = self.current_entry().is_some_and(|e| e.key.path == id.0 && e.key.stamp == id.1);
        if up || self.cache.values().any(|c| c.key.path == id.0 && c.key.stamp == id.1) {
            self.stuck.insert(id);
            return false;
        }
        let shows = self.current.as_ref() == Some(&id) && !self.has_pending_for_current();
        if shows {
            self.error = Some(why.clone());
            self.shown = None;
        }
        self.failed.insert(id, Failure { why, at: Instant::now(), crashed: false });
        shows
    }

    /// A file was deleted. When it was the current image, whatever slid into its place is shown (the
    /// previous one when it was last), or nothing when the folder has no images left. `next`: the one to show instead (a
    /// filter leaves out some).
    pub fn remove(&mut self, path: &Path, next: Option<&Path>, gfx: Option<&Gfx>) -> Removed {
        self.forget(path);
        let was_current = self.current.as_ref().is_some_and(|(p, _)| p == path);
        let Some(l) = &mut self.listing else { return if was_current { Removed::Emptied } else { Removed::Other } };
        let old = l.images.iter().position(|e| e.path == path);
        l.remove(path);
        if !was_current {
            let cur = self.current.as_ref().map(|(p, _)| p.clone());
            self.index = cur.and_then(|c| l.index_of(&c));
            self.schedule_preloads();
            return Removed::Other;
        }
        if l.images.is_empty() {
            return Removed::Emptied;
        }
        let j = next.and_then(|p| l.index_of(p)).unwrap_or(old.unwrap_or(0).min(l.images.len() - 1));
        self.index = None;
        self.forward = true;
        Removed::Current(self.show_index(j, gfx))
    }

    /// Whether a sharp decode is already enough for this viewport. A bucket's box is the viewport's rounded up to
    /// 256 px steps (or a square, after a zoom), so once the native size is known the real fit size decides: a
    /// 3:2 photo in a 2560 x 1355 viewport fits at 2033 px wide, so a 2048 x 2048 decode already covers it.
    fn covers(&self, e: &Entry) -> bool {
        if engine::is_low(e.key.bucket) && Self::uses_low_tier(self.sharp) {
            return false;
        }
        if engine::holds(e.key.bucket, self.sharp) {
            return true;
        }
        let (bw, bh) = self.fit_box;
        let (nw, nh) = (e.native_w.max(1) as f64, e.native_h.max(1) as f64);
        let scale = (bw as f64 / nw).min(bh as f64 / nh).min(1.0);
        let needed = (nw.max(nh) * scale).ceil() as u32;
        e.width.max(e.height) + 1 >= needed
    }

    /// Re-sorts the open folder in place; the current image stays current.
    pub fn set_sort(&mut self, sort: crate::folder::Sort) {
        let Some(l) = &mut self.listing else { return };
        l.resort(sort);
        let cur = self.current.as_ref().map(|(p, _)| p.clone());
        self.index = cur.and_then(|c| l.index_of(&c));
        self.schedule_preloads();
    }

    /// The largest cached decode of this file (any tier).
    fn best_cached(&mut self, path: &Path, stamp: u64) -> Option<Rc<Entry>> {
        let best = self
            .cache
            .values()
            .filter(|e| e.key.path == path && e.key.stamp == stamp)
            .max_by_key(|e| e.pixels())
            .map(|e| e.key.clone())?;
        self.cache.get(&best).cloned()
    }

    // --- Requests -----------------------------------------------------------------------------------

    fn request(&mut self, key: Key, settle: Duration) {
        if self.held() && self.current.as_ref().is_some_and(|(p, _)| *p == key.path) {
            return; // asked for once it's downloaded
        }
        if self.cache.contains(&key) {
            return;
        }
        if self.pending.contains(&key) {
            self.pool.promote(&key); // a queued preload of this image: move it up instead of decoding twice
            return;
        }
        if settle.is_zero() {
            self.pending.insert(key.clone());
            self.pool.submit(Job::new(key, Priority::Current));
        } else {
            self.deferred.push((key, Instant::now() + settle));
            self.arm_settle();
        }
    }

    fn arm_settle(&self) {
        if let Some(due) = self.deferred.iter().map(|d| d.1).min() {
            let ms = due.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd), self.settle_timer, ms, None);
            }
        }
    }

    /// The burst settled on this image: submit what was held back.
    pub fn on_settle_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.settle_timer);
        }
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.deferred).into_iter().partition(|d| d.1 <= now);
        self.deferred = later;
        for (key, _) in due {
            if self.current.as_ref().is_some_and(|(p, s)| *p == key.path && *s == key.stamp) {
                self.request(key, Duration::ZERO);
            }
        }
        self.arm_settle();
    }

    /// The preload window around the current image; drops queued work for images that left it.
    fn schedule_preloads(&mut self) {
        let mut desired: Vec<Key> = Vec::new();
        if let (Some(l), Some(i)) = (&self.listing, self.index) {
            let low_tier = Self::uses_low_tier(self.sharp);
            for (j, tier) in engine::preload_window(l.images.len(), i, self.forward) {
                let e = &l.images[j];
                if e.cloud || self.failed.contains_key(&(e.path.clone(), e.stamp)) {
                    continue; // reading even the header of an online-only file downloads it
                }
                if engine::large(&e.path, e.size) {
                    continue; // gigabytes to decode: only once it's opened
                }
                let bucket = if tier == Tier::Low && low_tier && engine::low_tier_pays(&e.path) { engine::low_for(self.sharp) } else { self.sharp };
                let k = Key::new(&e.path, e.stamp, bucket);
                if !desired.contains(&k) {
                    desired.push(k);
                }
            }
        }
        let cur = self.current.clone();
        let set: HashSet<Key> = desired.iter().cloned().collect();
        let dropped = self.pool.retain(|j| {
            set.contains(&j.key) || cur.as_ref().is_some_and(|(p, s)| j.priority == Priority::Current && *p == j.key.path && *s == j.key.stamp)
        });
        for k in dropped {
            self.pending.remove(&k);
        }
        for k in &desired {
            // A sharp decode already cached covers the placeholder too.
            let covered = self
                .cache
                .values()
                .any(|c| c.key.path == k.path && c.key.stamp == k.stamp && (engine::holds(c.key.bucket, k.bucket) || (!engine::is_low(k.bucket) && self.covers(c))));
            if !covered && !self.pending.contains(k) {
                self.pending.insert(k.clone());
                self.pool.submit(Job::new(k.clone(), Priority::Preload));
            }
        }
        self.window = set;
    }

    /// Zoomed or resized past what is on screen: decode sharper. `needed` is the drawn long edge in device px
    /// (of the image, or of a document's longest page). A photo with an edge past `max_bitmap` and at most
    /// `tile_cap` pixels goes up in tiles at full size (`Gfx::tile_grid`); bigger, it stops at `max_bitmap`.
    pub fn upgrade(&mut self, needed: u32, max_bitmap: u32, tile_cap: u64) -> Outcome {
        let Some(e) = self.current_entry().cloned() else { return Outcome::default() };
        if e.animated() {
            return Outcome::default(); // full resolution x N frames explodes memory
        }
        let max = max_bitmap.min(MAX_EDGE);
        let (have, native) = e.unit();
        let tiled = !e.vector
            && e.layout.is_none()
            && native > max
            && e.native_w as u64 * e.native_h as u64 <= tile_cap
            && !self.untiled.contains(&(e.key.path.clone(), e.key.stamp));
        let cap = if e.vector { VECTOR_MAX_EDGE } else { native };
        let needed = needed.min(cap).min(if tiled { native } else { max });
        if have + 1 >= needed {
            // Zoomed back out from a much bigger decode (full size after a look at actual pixels): the smallest
            // cached one that still covers the view draws instead, a quarter of the pixels or less to scale down
            // every frame. The big one stays cached for the next zoom in.
            if have >= needed.max(1) * 2 {
                let smaller = self
                    .cache
                    .values()
                    .filter(|c| c.key.path == e.key.path && c.key.stamp == e.key.stamp && !engine::is_low(c.key.bucket) && !c.animated())
                    .filter(|c| c.unit().0 + 1 >= needed && c.unit().0 < have)
                    .min_by_key(|c| c.unit().0)
                    .cloned();
                if let Some(s) = smaller {
                    self.shown = Some(s);
                    return Outcome { redraw: true, ..Default::default() };
                }
            }
            return Outcome::default();
        }
        // Past the biggest bitmap a tiled photo goes straight to full size (a box between can't be one bitmap).
        let bucket = if !e.vector && ((needed * 10 >= native * 7 && (native <= max || tiled)) || (tiled && needed > max)) { FULL } else { engine::bucket_for(needed) };
        if engine::holds(e.key.bucket, bucket) {
            return Outcome::default();
        }
        let key = Key::new(&e.key.path, e.key.stamp, bucket);
        if let Some(better) = self.cache.get(&key).cloned() {
            self.shown = Some(better);
            return Outcome { redraw: true, ..Default::default() };
        }
        if !self.stuck.contains(&(key.path.clone(), key.stamp)) {
            self.request(key, Duration::ZERO);
        }
        Outcome::default()
    }

    // --- Results ------------------------------------------------------------------------------------

    pub fn on_results(&mut self, gfx: Option<&Gfx>) -> Outcome {
        let mut out = Outcome { redraw: self.held(), ..Default::default() };
        match self.fetch.as_ref().map(|f| f.state.load(Ordering::Acquire)) {
            Some(FETCHED) => {
                self.fetch = None;
                if let Some((path, stamp)) = self.current.clone() {
                    self.request(Key::new(&path, stamp, self.sharp), Duration::ZERO);
                }
            }
            Some(FETCH_FAILED) if self.error.is_none() => self.error = Some("Couldn't download this file".into()),
            _ => {}
        }
        // The current photo's results first; preloads only within `UPLOAD_BUDGET` per message, the rest go back for
        // the next one (eight preloads landing together were one 20 ms frame).
        let current = |d: &crate::decode::Done| self.current.as_ref().is_some_and(|(p, s)| *p == d.key.path && *s == d.key.stamp);
        let mut results = self.pool.take_results();
        results.sort_by_key(|d| !current(d));
        let started = Instant::now();
        let mut results = results.into_iter();
        while let Some(done) = results.next() {
            let is_current = self.current.as_ref().is_some_and(|(p, s)| *p == done.key.path && *s == done.key.stamp);
            if !is_current && started.elapsed() >= UPLOAD_BUDGET {
                self.pool.put_back(std::iter::once(done).chain(results).collect());
                break;
            }
            self.pending.remove(&done.key);
            match done.result {
                // Decoded for the colour space before the last change: again, if it's still wanted.
                Ok(img) if img.generation != self.pool.output().generation => {
                    if is_current {
                        self.request(done.key, Duration::ZERO);
                    }
                }
                Ok(img) => {
                    if !is_current && !self.window.contains(&done.key) {
                        continue; // left the window while decoding: not worth a GPU upload
                    }
                    let Some(g) = gfx else { continue };
                    if img.frames.len() == 1 && (img.frames[0].pixels.len() > STAGE_ABOVE || img.width.max(img.height) > g.max_bitmap_size()) && img.page_sizes.is_empty() {
                        self.pending.insert(done.key.clone());
                        self.staging.push(Staging { key: done.key, img, tiles: None, row: 0, bands: 0, slowest: 0.0 });
                        continue;
                    }
                    let t = crate::trace::perf_on().then(Instant::now);
                    let (w, h, n) = (img.width, img.height, img.frames.len());
                    let Some(entry) = upload(g, done.key.clone(), img) else {
                        out.redraw |= self.decode_failed(done.key, NOT_UPLOADED.into());
                        continue;
                    };
                    if let Some(t) = t {
                        let ms = t.elapsed().as_secs_f64() * 1e3;
                        crate::trace::perf(format!("upload {w}x{h}x{n} {} in {ms:.1} ms", if is_current { "current" } else { "preload" }));
                    }
                    let entry = Rc::new(entry);
                    self.failed.remove(&(done.key.path.clone(), done.key.stamp));
                    self.cache.insert(done.key.clone(), entry.clone(), entry.bytes());
                    if is_current {
                        out.merge(self.consider(entry));
                    }
                }
                Err(e) => out.redraw |= self.decode_failed(done.key, e),
            }
        }
        if let Some(g) = gfx {
            out.merge(self.step_staging(g));
        }
        if !self.staging.is_empty() {
            self.pool.put_back(Vec::new()); // another WM_DECODED for the next band
        }
        out
    }

    /// Uploads the next band of the first big decode waiting (`Staging`); once it's all up, it goes in the cache
    /// and, when it's the current photo's, on screen.
    fn step_staging(&mut self, g: &Gfx) -> Outcome {
        let generation = self.pool.output().generation;
        let current = self.current.clone();
        let is_current = |k: &Key| current.as_ref().is_some_and(|(p, s)| *p == k.path && *s == k.stamp);
        // What's no longer wanted (moved away from, or for the colour space before the last change) stops here.
        let (window, pending) = (&self.window, &mut self.pending);
        let mut again = Vec::new();
        self.staging.retain(|s| {
            let keep = s.img.generation == generation && (is_current(&s.key) || window.contains(&s.key));
            if !keep {
                pending.remove(&s.key);
                if is_current(&s.key) {
                    again.push(s.key.clone());
                }
            }
            keep
        });
        for k in again {
            self.request(k, Duration::ZERO);
        }
        let Some(s) = self.staging.first_mut() else { return Outcome::default() };
        let (w, h) = (s.img.width, s.img.height);
        let t = Instant::now();
        if s.tiles.is_none() {
            let colour = &s.img.colour;
            s.tiles = crate::gfx::tile_grid(w, h, g.max_bitmap_size())
                .into_iter()
                .map(|(x, y, tw, th, cell)| g.photo_source(tw, th, None, colour).ok().map(|bmp| crate::gfx::Tile { x, y, w: tw, h: th, cell, bmp }))
                .collect();
        }
        let rows = (STAGE_BAND / (w as usize * Gfx::photo_bpp(&s.img.colour) as usize)).max(1) as u32;
        let bottom = (s.row + rows).min(h);
        let ok = s.tiles.as_ref().is_some_and(|ts| ts.iter().all(|tile| g.photo_band(tile, w, &s.img.frames[0].pixels, s.row, bottom, &s.img.colour).is_ok()));
        s.row = bottom;
        s.bands += 1;
        s.slowest = s.slowest.max(t.elapsed().as_secs_f64() * 1e3);
        if ok && bottom < h {
            return Outcome::default();
        }
        let s = self.staging.remove(0);
        self.pending.remove(&s.key);
        let colour = s.img.colour.clone();
        let finished: Option<Vec<crate::gfx::Tile>> = s
            .tiles
            .filter(|_| ok)
            .and_then(|ts| ts.into_iter().map(|tile| g.photo_finish(tile.bmp.clone(), tile.w, tile.h, &colour).ok().map(|bmp| crate::gfx::Tile { bmp, ..tile })).collect());
        let (frame, tiles) = match finished {
            Some(mut ts) if ts.len() == 1 => (Some(ts.remove(0).bmp), None),
            Some(ts) => {
                let tiles = crate::gfx::Tiles { width: w, height: h, tiles: ts };
                match g.photo_overview(&tiles) {
                    Ok(o) => (Some(o), Some(Rc::new(tiles))),
                    Err(_) => (None, None),
                }
            }
            None => (None, None),
        };
        let Some(frame) = frame else {
            if w.max(h) > g.max_bitmap_size() {
                // Too big for the GPU's memory in tiles: the biggest single bitmap stays the sharpest it gets.
                crate::trace::perf(format!("tiled upload {w}x{h} failed"));
                self.untiled.insert((s.key.path.clone(), s.key.stamp));
            }
            return Outcome { redraw: self.decode_failed(s.key, NOT_UPLOADED.into()), ..Default::default() };
        };
        if crate::trace::perf_on() {
            let n = tiles.as_ref().map_or(1, |t| t.tiles.len());
            crate::trace::perf(format!("upload {w}x{h}x1 {} in {} bands ({n} tiles), slowest {:.1} ms", if is_current(&s.key) { "current" } else { "preload" }, s.bands, s.slowest));
        }
        let delay = s.img.frames[0].delay_ms;
        let mut entry = entry_of(g, s.key.clone(), s.img, vec![(frame, delay)]);
        if tiles.is_some() {
            // Its pixels aren't kept on WARP: a device switch decodes it again.
            *entry.pixels.borrow_mut() = None;
            entry.tiles = tiles;
        }
        let entry = Rc::new(entry);
        self.cache.insert(s.key.clone(), entry.clone(), entry.bytes());
        if is_current(&s.key) { self.consider(entry) } else { Outcome::default() }
    }

    fn has_pending_for_current(&self) -> bool {
        let Some((p, s)) = &self.current else { return false };
        self.pending.iter().any(|k| &k.path == p && k.stamp == *s) || self.deferred.iter().any(|d| &d.0.path == p && d.0.stamp == *s)
    }

    /// A decode of the current image landed: show it if it beats what is up.
    fn consider(&mut self, entry: Rc<Entry>) -> Outcome {
        let mut out = Outcome { redraw: true, ..Default::default() };
        match self.current_entry() {
            None => {
                // The file rewritten, the same size: at the zoom and place it was.
                let same = std::mem::take(&mut self.in_place)
                    && self.shown.as_ref().is_some_and(|s| s.key.path == entry.key.path && (s.native_w, s.native_h, s.pages) == (entry.native_w, entry.native_h, entry.pages));
                if same {
                    out.sharpen = true;
                } else {
                    out.reset_view = Some((entry.native_w, entry.native_h));
                }
                self.error = None;
                self.shown = Some(entry);
                self.restart_animation();
            }
            // A decode for the colour space the window moved to replaces the one up at any size: the old one's
            // bitmaps are in the previous space (scRGB values on an 8-bit target clip the light tones).
            Some(s) if entry.pixels() > s.pixels() || entry.generation != s.generation || (entry.animated() && !s.animated()) => {
                let became_animated = entry.animated() && !s.animated();
                self.shown = Some(entry);
                if became_animated {
                    self.restart_animation();
                }
            }
            _ => out.redraw = false,
        }
        out
    }

    // --- Animation ----------------------------------------------------------------------------------

    /// Space: freezes the current image's animation on its frame, or lets it run on. False for a still image.
    pub fn toggle_animation_pause(&mut self) -> bool {
        if !self.current_entry().is_some_and(|e| e.animated()) {
            return false;
        }
        self.anim_paused = !self.anim_paused;
        if self.anim_paused {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), self.anim_timer);
            }
        } else {
            self.arm_animation();
        }
        true
    }

    fn restart_animation(&mut self) {
        self.anim_frame = 0;
        self.anim_paused = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.anim_timer);
        }
        self.arm_animation();
    }

    fn arm_animation(&self) {
        if self.anim_paused {
            return;
        }
        let Some(e) = self.current_entry() else { return };
        let frames = e.frames.borrow();
        if frames.len() > 1 {
            let delay = frames[self.anim_frame % frames.len()].1.max(10);
            unsafe {
                SetTimer(Some(self.hwnd), self.anim_timer, delay, None);
            }
        }
    }

    pub fn next_frame(&mut self) -> bool {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.anim_timer);
        }
        let Some(n) = self.current_entry().map(|e| e.frames.borrow().len()) else { return false };
        if n < 2 {
            return false;
        }
        self.anim_frame = (self.anim_frame + 1) % n;
        self.arm_animation();
        true
    }

    // --- Device switch ------------------------------------------------------------------------------

    /// Re-makes every bitmap on the new device (WARP to hardware). Entries that can't be are dropped and the
    /// current image is requested again.
    pub fn reupload(&mut self, gfx: &Gfx) {
        // What couldn't go on the old device is tried again on this one.
        self.failed.retain(|_, f| f.why != NOT_UPLOADED);
        self.stuck.clear();
        if self.error.as_deref() == Some(NOT_UPLOADED) {
            self.error = None;
        }
        self.untiled.clear();
        for s in &mut self.staging {
            s.tiles = None;
            s.row = 0;
        }
        let mut lost = Vec::new();
        let mut entries: Vec<Rc<Entry>> = self.cache.values().cloned().collect();
        if let Some(s) = &self.shown {
            entries.push(s.clone());
        }
        let mut done: HashSet<*const Entry> = HashSet::new();
        for e in entries {
            // The one on screen is in the cache too.
            if !done.insert(Rc::as_ptr(&e)) {
                continue;
            }
            // Rendered pages belong to the old device; the next draw asks for them again.
            for slot in e.pages_resident.borrow_mut().iter_mut() {
                *slot = None;
            }
            if e.tiles.is_some() {
                lost.push(e.key.clone());
                continue;
            }
            // Pixels are kept only while drawing on WARP: after the hardware device is lost, it's decoded again.
            let Some(all) = e.pixels.borrow_mut().take() else {
                lost.push(e.key.clone());
                continue;
            };
            let remade: Option<Vec<ID2D1Bitmap1>> = all.iter().map(|px| gfx.photo_bitmap(e.width, e.height, px, &e.colour).ok()).collect();
            match remade {
                Some(bmps) => {
                    for (slot, bmp) in e.frames.borrow_mut().iter_mut().zip(bmps) {
                        slot.0 = bmp;
                    }
                }
                None => lost.push(e.key.clone()),
            }
        }
        for k in lost {
            self.cache.remove(&k);
            if self.shown.as_ref().is_some_and(|s| s.key == k) {
                self.shown = None;
            }
        }
        if let Some((p, s)) = self.current.clone() {
            if self.current_entry().is_none() {
                self.request(Key::new(&p, s, self.sharp), Duration::ZERO);
            }
        }
    }
}

/// A big still decode on its way to the GPU a band at a time (`Viewer::step_staging`): one `CreateBitmap` of a
/// 24 MP photo at full size held the UI thread 25-35 ms, a 45 MP one twice that.
struct Staging {
    key: Key,
    img: Decoded,
    /// Made at the first band (one, or a grid past the biggest bitmap: `Gfx::tile_grid`); None again after a
    /// device loss (and `row` back to 0).
    tiles: Option<Vec<crate::gfx::Tile>>,
    row: u32,
    bands: u32,
    slowest: f64,
}

/// Why a file can't be shown, and since when.
struct Failure {
    why: String,
    at: Instant,
    /// It crashed what read it: never tried again.
    crashed: bool,
}

impl Failure {
    /// Long enough ago to be worth another try.
    fn may_pass(&self) -> bool {
        !self.crashed && self.at.elapsed() >= TRY_AGAIN
    }
}

/// Why a photo isn't shown when the graphics device wouldn't take it.
const NOT_UPLOADED: &str = "Couldn't upload the picture";

/// Decodes bigger than this upload in bands.
const STAGE_ABOVE: usize = 32 << 20;
/// One band: ~2-3 ms of upload.
const STAGE_BAND: usize = 8 << 20;

fn upload(g: &Gfx, key: Key, img: Decoded) -> Option<Entry> {
    let mut frames = Vec::with_capacity(img.frames.len());
    for f in &img.frames {
        frames.push((g.photo_bitmap(img.width, img.height, &f.pixels, &img.colour).ok()?, f.delay_ms));
    }
    Some(entry_of(g, key, img, frames))
}

/// The cache entry for a decode whose frames are on the GPU.
fn entry_of(g: &Gfx, key: Key, img: Decoded, frames: Vec<(ID2D1Bitmap1, u32)>) -> Entry {
    let pixels = g.is_warp().then(|| img.frames.into_iter().map(|f| f.pixels).collect());
    let layout = (!img.page_sizes.is_empty()).then(|| Rc::new(Layout::compute(&img.page_sizes)));
    let slots = img.page_sizes.len();
    Entry {
        key,
        frames: RefCell::new(frames),
        width: img.width,
        height: img.height,
        native_w: img.native_width,
        native_h: img.native_height,
        format: img.format,
        taken: img.taken,
        pages: img.pages,
        vector: img.vector,
        histogram: img.histogram.map(Rc::from),
        layout,
        page_scale: img.page_scale,
        pages_resident: RefCell::new(vec![None; slots]),
        pixels: RefCell::new(pixels),
        colour: img.colour,
        bpp: if g.space().is_scrgb() { 8 } else { 4 },
        generation: img.generation,
        tiles: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::{self, Sort};

    /// A viewer with no window or workers of note, on `file` of a folder of its own.
    fn on(name: &str, files: &[&str]) -> (PathBuf, Viewer) {
        let dir = std::env::temp_dir().join(format!("looker-viewer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in files {
            std::fs::write(dir.join(f), "not a picture").unwrap();
        }
        let pool = Pool::start(1);
        pool.stop();
        let mut v = Viewer::new(HWND::default(), pool);
        let file = dir.join(files[0]);
        v.show(file.clone(), engine::stamp(&file), None);
        v.set_listing(folder::list(&dir, Sort::default(), None));
        (dir, v)
    }

    /// A decode of the current file, as if it had landed.
    fn picture(v: &Viewer, w: u32, h: u32) -> Rc<Entry> {
        let (path, stamp) = v.current.clone().unwrap();
        Rc::new(Entry {
            key: Key::new(&path, stamp, v.sharp),
            frames: RefCell::new(Vec::new()),
            width: w,
            height: h,
            native_w: w,
            native_h: h,
            format: Format::Jpeg,
            taken: None,
            pages: 0,
            vector: false,
            histogram: None,
            layout: None,
            page_scale: 1.0,
            pages_resident: RefCell::new(Vec::new()),
            pixels: RefCell::new(None),
            colour: crate::imaging::Colour::Srgb,
            bpp: 4,
            generation: 0,
            tiles: None,
        })
    }

    #[test]
    fn a_rewritten_file_is_decoded_again_in_place() {
        let (dir, mut v) = on("rewritten", &["a.jpg"]);
        let list = || folder::list(&dir, Sort::default(), None);
        assert!(v.consider(picture(&v, 40, 30)).reset_view.is_some());
        v.set_listing(list());
        assert!(!v.recheck(), "nothing changed");
        // Saved by another app: the old picture stays up until the new one lands, at the zoom it had.
        let before = v.current.clone().unwrap();
        std::fs::write(dir.join("a.jpg"), "another picture").unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(10);
        std::fs::File::options().write(true).open(dir.join("a.jpg")).unwrap().set_modified(later).unwrap();
        v.set_listing(list());
        assert!(v.recheck());
        assert_ne!(v.current.clone().unwrap().1, before.1);
        assert!(v.current_entry().is_none() && v.shown.is_some());
        let out = v.consider(picture(&v, 40, 30));
        assert!(out.reset_view.is_none() && out.redraw && out.sharpen);
        // The same write time, more of it (a copy that was half done).
        std::fs::write(dir.join("a.jpg"), "another picture, all of it").unwrap();
        std::fs::File::options().write(true).open(dir.join("a.jpg")).unwrap().set_modified(later).unwrap();
        v.set_listing(list());
        assert!(v.recheck());
        assert!(v.current_entry().is_none() && v.shown.is_some());
        assert!(v.consider(picture(&v, 80, 60)).reset_view.is_some(), "another size is fitted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_read_is_tried_again() {
        let (dir, mut v) = on("failed", &["a.jpg", "b.jpg"]);
        let (a, stamp) = v.current.clone().unwrap();
        v.pending.clear();
        let key = Key::new(&a, stamp, v.sharp);
        assert!(v.decode_failed(key.clone(), "locked".into()));
        assert_eq!(v.error.as_deref(), Some("locked"));
        v.show(a.clone(), stamp, None);
        assert!(v.error.is_some(), "not at once");
        v.failed.get_mut(&(a.clone(), stamp)).unwrap().at = Instant::now() - TRY_AGAIN;
        v.show(a.clone(), stamp, None);
        assert!(v.error.is_none() && v.has_pending_for_current());
        // One whose reader crashed isn't.
        v.set_aside(&a, stamp, "crashed");
        v.failed.get_mut(&(a.clone(), stamp)).unwrap().at = Instant::now() - TRY_AGAIN;
        v.show(a.clone(), stamp, None);
        assert_eq!(v.error.as_deref(), Some("crashed"));
        // A sharper decode that fails leaves the picture up.
        v.failed.clear();
        v.show(a.clone(), stamp, None);
        v.consider(picture(&v, 40, 30));
        assert!(!v.decode_failed(key, "no memory".into()));
        assert!(v.error.is_none() && v.shown.is_some() && v.failed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_photo_gives_way_to_the_one_asked_for() {
        let (dir, mut v) = on("deleted", &["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
        assert!(matches!(v.remove(&dir.join("a.jpg"), Some(&dir.join("d.jpg")), None), Removed::Current(_)));
        assert_eq!(v.current.as_ref().unwrap().0, dir.join("d.jpg"));
        assert!(matches!(v.remove(&dir.join("d.jpg"), None, None), Removed::Current(_)));
        assert_eq!(v.current.as_ref().unwrap().0, dir.join("c.jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_photo_renamed_while_decoding_is_asked_for_by_its_new_name() {
        let (dir, mut v) = on("renamed", &["a.jpg"]);
        v.renamed(&dir.join("a.jpg"), &dir.join("z.jpg"));
        assert_eq!(v.current.as_ref().unwrap().0, dir.join("z.jpg"));
        assert!(v.has_pending_for_current());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_preview_has_timers_of_its_own() {
        let mut ids = Vec::new();
        for _ in 0..3 {
            let mut v = Viewer::new(HWND::default(), Pool::start(1));
            ids.extend([v.anim_timer, v.stale_timer, v.settle_timer]);
            v.own_timers();
            ids.extend([v.anim_timer, v.stale_timer, v.settle_timer]);
            v.pool.stop();
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3 + 9);
    }
}
