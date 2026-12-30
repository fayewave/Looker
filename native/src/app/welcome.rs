//! The welcome: full-window pages over everything, shown once (2026-12-22):
//! one of three photos behind each page, crossfading and slowly settling, under a dark
//! scrim; Looker's Black theme in its Blue accent whatever the theme is; the pages slide up and fade, their parts
//! rising in one after another on the ease-out curve. The Looker windows on them are drawn (welcomemock.rs). It fills
//! the Looker window, not the screen, with Windows' buttons and a draggable title row of its own
//! (`welcome_chrome`, `WM_NCHITTEST`).
//!
//! When (`flow_for`): a new user sees all five pages in their first window. Someone who had the free viewer from
//! before Looker's explorer was everyone's sees the explorer's three once, in their first explorer window, with "Open
//! folders with Looker" as they have it. Someone who had Looker Pro sees nothing. Marked seen the moment it shows. Test
//! runs (`LOOKER_NEW_INSTANCE`) never show it unless `LOOKER_WELCOME=new|existing` asks (and nothing is saved then).
//!
//! It takes every pointer and key message first (`welcome_message`), as edit mode does, and while it covers the
//! window `render` draws nothing else (`render_welcome`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::rgba;

use super::wave::{Layer, Then};
use super::welcomemock::{self as mock, COAST, FEATURES, Mock, ROCKS, TREE};
use super::*;
use crate::motion;

pub(super) const TIMER_WELCOME: usize = 41;
/// The slow motion's frames (the photo settling, the switch's pulse, page 2's picture between its moves): about 60 a
/// second; transitions draw every frame.
const TICK_MS: u32 = 16;

/// `Settings::welcome_seen`'s bits.
/// The free viewer's, from before 2026-12-22 (the explorer was Looker Pro, sold apart).
pub(crate) const SEEN_VIEWER: u8 = 1;
pub(crate) const SEEN_EXPLORER: u8 = 2;
/// With neither: shown again because someone asked (Settings > About, or Reset Looker). The folders switch then
/// starts as they have it.
pub(crate) const AGAIN: u8 = 4;
/// A new user's first window was a photo's: their first explorer window is still to come (`first_panes`).
const NEW_PANES: u8 = 8;

/// A new user's first explorer window has two panes side by side, This PC on the left and Pictures on the right.
/// Never over tabs someone already has. True when it set them.
pub(crate) fn first_panes(s: &mut Settings) -> bool {
    if !panes_due(s) {
        return false;
    }
    use crate::explorer::{Place, known_places, place_key};
    let Some(pictures) = known_places().into_iter().find(|(n, _, _)| n == "Pictures").map(|(_, p, _)| p) else { return false };
    s.welcome_seen &= !NEW_PANES;
    s.tabs = vec![place_key(&Place::Computer)];
    s.tab_active = 0;
    s.tabs2 = vec![place_key(&Place::Folder(pictures))];
    s.tab_active2 = 0;
    s.pane_tree = "H0.500(*,*)".into();
    s.split = 1;
    s.split_share = 0.5;
    s.pane_focus = 0;
    true
}

fn panes_due(s: &Settings) -> bool {
    let new = s.welcome_seen & (SEEN_VIEWER | SEEN_EXPLORER) == 0 || s.welcome_seen & NEW_PANES != 0;
    new && s.tabs.is_empty() && s.tabs2.is_empty()
}

/// The welcome has shown since Looker started: only one window has it.
static SHOWN: AtomicBool = AtomicBool::new(false);

// The mockup's colours: Looker's Black theme in its Blue accent, every grey leaning to it (theme.rs).
const BG: u32 = 0x02030A;
const CARD: u32 = 0x090910;
const BUTTON: u32 = 0x111319;
const HOVER: u32 = 0x1D1E24;
const LINE: u32 = 0x232532;
const TRACK: u32 = 0x2D2D34;
/// The dots of the pages before this one, and a hovered card's edge.
const ACCENT_LINE: u32 = 0x2B3A8C;
const TEXT: u32 = 0xE4E5E9;
const LABEL: u32 = 0xAEB0B5;
const DIM: u32 = 0x85868D;
const ACCENT: u32 = 0x3252FF;
/// The chosen feature's bar (page 3).
const PICK_BAR: u32 = 0x5B76FF;
const OK: u32 = 0x41D69B;
/// "Open folders with Looker" switched on: success green in place of the accent: the card's fill, its
/// edge, the switch's track.
const OK_FILL: u32 = 0x0F2A1F;
/// How long a page's own motion runs after it comes on (its elements rising in).
const PAGE_MOTION_SECS: f32 = 2.4;
const OK_LINE: u32 = 0x2E9E6E;
const OK_TRACK: u32 = 0x23A26C;
/// The switch card's icon tile while off, grey (it was the accent's fill, with a yellow folder).
const TILE: u32 = 0x24252C;
const WASH: u32 = 0xF3F5FF;

/// What the welcome's hits are (`Hit::Welcome`).
pub(super) mod code {
    pub const NEXT: u8 = 0;
    pub const BACK: u8 = 1;
    pub const SKIP: u8 = 2;
    pub const TOGGLE: u8 = 3;
    /// A feature's name on page 3: `PICK + i`.
    pub const PICK: u8 = 4;
    /// A page's dot: `DOT + i`.
    pub const DOT: u8 = 10;
}

// The page frame: room kept for the top row and the bar, as the mockup's padding.
const SAFE_TOP: f32 = 88.0;
const SAFE_BOTTOM: f32 = 116.0;
const SAFE_SIDE: f32 = 32.0;
/// Seconds: a page leaving, the whole welcome going.
const LEAVE: f32 = 0.8;
const CLOSE: f32 = 0.7;
/// Page 3's descriptions opening and closing, and its pictures crossfading.
const PICK_FADE: f32 = 0.32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Flow {
    New,
    /// Someone who had the free viewer.
    Existing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Hello,
    Opens,
    Explorer,
    Folders,
    Ready,
}

impl Flow {
    fn pages(self) -> &'static [Page] {
        match self {
            Flow::New => &[Page::Hello, Page::Opens, Page::Explorer, Page::Folders, Page::Ready],
            Flow::Existing => &[Page::Explorer, Page::Folders, Page::Ready],
        }
    }
}

/// The welcome for someone who has seen `seen`, in a window that is (`viewer`) or isn't a Looker View one.
fn flow_for(seen: u8, viewer: bool) -> Option<Flow> {
    if seen & (SEEN_VIEWER | SEEN_EXPLORER) == 0 {
        Some(Flow::New)
    } else if seen & SEEN_EXPLORER == 0 && !viewer {
        Some(Flow::Existing)
    } else {
        None
    }
}

/// Which welcome this window shows, if any (`hidden`: it's made ahead and shown later).
pub(super) fn wanted(s: &Settings, viewer: bool, hidden: bool) -> Option<Flow> {
    if hidden {
        return None;
    }
    let seen = match std::env::var("LOOKER_WELCOME").as_deref() {
        Ok("new") => 0,
        Ok("existing") => SEEN_VIEWER,
        _ if multi::test_run() => return None,
        _ => s.welcome_seen,
    };
    let flow = flow_for(seen, viewer)?;
    (!SHOWN.swap(true, Ordering::SeqCst)).then_some(flow)
}

// --- State -------------------------------------------------------------------------------------------

pub(super) struct Welcome {
    flow: Flow,
    at: usize,
    /// When page `at` came on.
    since: Instant,
    /// The page before, and whether the move was forwards: drawn leaving for `LEAVE` after `since`.
    last: Option<(usize, bool)>,
    folders_on: bool,
    folders_since: Instant,
    /// The switch really changes Windows' folder handler (the installed package, not a test run).
    folders_real: bool,
    /// The switch's state has gone to Windows, or came from it. For a new user it starts on, so it's
    /// put in place once its page shows it, not before.
    folders_set: bool,
    closing: Option<Instant>,
    /// Page 3's chosen feature, the one before it, and when it was chosen (they crossfade).
    pick: (usize, usize, Instant),
    /// How far open each feature's description is, 0..1.
    open: motion::Ease<{ FEATURES.len() }>,
    /// Waiting for its wave to bring it in (the bare page until then: app/wave.rs).
    opening: bool,
    /// The photo behind the page (index into `photos`, since), and the one it's crossfading from.
    wp: (usize, Instant),
    wp_prev: Option<(usize, Instant)>,
    deep: motion::Ease<1>,
    born: Instant,
    decoded: Arc<Mutex<Vec<Option<crate::imaging::Decoded>>>>,
    photos: Vec<Option<ID2D1Bitmap1>>,
    art: HashMap<String, Option<ID2D1Bitmap1>>,
    art_dpi: f32,
    ticking: bool,
    /// How wide the photos are decoded, and the room a page has between the top row and the bar.
    box_w: u32,
    room: f32,
}

impl Welcome {
    fn new(flow: Flow, box_w: u32, folders_on: bool, folders_real: bool, folders_set: bool) -> Welcome {
        let now = Instant::now();
        Welcome {
            flow,
            at: 0,
            since: now,
            last: None,
            folders_on,
            folders_since: now - std::time::Duration::from_secs(5),
            folders_real,
            folders_set,
            closing: None,
            pick: (0, 0, now - std::time::Duration::from_secs(5)),
            open: motion::Ease::at(only(0)).over(PICK_FADE),
            opening: motion::enabled(),
            wp: (flow.pages()[0].photo(), now),
            wp_prev: None,
            deep: motion::Ease::at([flow.pages()[0].inner()]).over(1.2),
            born: now,
            decoded: decode_photos(box_w),
            photos: vec![None, None, None],
            art: HashMap::new(),
            art_dpi: 0.0,
            ticking: false,
            box_w,
            room: 1000.0,
        }
    }

    /// Bitmaps made on the WARP device are no good on the hardware one (gfx.rs).
    pub(super) fn device_lost(&mut self) {
        self.art.clear();
        self.photos = vec![None, None, None];
        // (Their pixels were let go once they were up.)
        if !self.photos_coming() {
            self.decoded = decode_photos(self.box_w);
        }
    }

    /// Photos on their way: still being decoded (that thread has `decoded` too), or not up yet.
    fn photos_coming(&self) -> bool {
        Arc::strong_count(&self.decoded) > 1 || self.decoded.lock().is_ok_and(|d| d.iter().zip(&self.photos).any(|(d, p)| d.is_some() && p.is_none()))
    }

    fn page(&self) -> Page {
        self.flow.pages()[self.at]
    }

    fn last_page(&self) -> bool {
        self.at + 1 == self.flow.pages().len()
    }

    /// Covers the window: nothing under it needs drawing.
    pub(super) fn covers(&self) -> bool {
        self.closing.is_none()
    }

    fn go(&mut self, n: usize) {
        if n >= self.flow.pages().len() || n == self.at || self.closing.is_some() {
            return;
        }
        let now = Instant::now();
        self.last = Some((self.at, n > self.at));
        self.at = n;
        self.since = now;
        let k = self.page().photo();
        if k != self.wp.0 {
            self.wp_prev = Some(self.wp);
            self.wp = (k, now);
        }
        let inner = self.page().inner();
        self.deep.set([inner], now);
    }

    /// Chooses feature `i` on page 3.
    fn choose(&mut self, i: usize) {
        if i < FEATURES.len() && i != self.pick.0 {
            let now = Instant::now();
            self.pick = (i, self.pick.0, now);
            self.open.set(only(i), now);
        }
    }

    fn next_label(&self) -> &'static str {
        match self.page() {
            Page::Hello => "Get started",
            Page::Folders if !self.folders_on => "Not now",
            Page::Opens | Page::Explorer | Page::Folders => "Continue",
            // The same whichever way the switch is.
            Page::Ready => "Start using Looker",
        }
    }

    /// Seconds into page 2's animation (None with Windows' animation effects off: a still).
    fn demo_secs(&self) -> Option<f32> {
        motion::enabled().then(|| (secs(self.since) - 0.5).max(0.0))
    }

    /// Something is moving that wants every frame (a page coming or going, the switch, page 2's windows, the closing
    /// fade), not just the slow 60 a second.
    fn fast(&self) -> bool {
        // (Also with nothing else moving: a photo that's late still comes on.)
        if self.photos_coming() {
            return true;
        }
        motion::enabled()
            && (secs(self.since) < PAGE_MOTION_SECS - 0.3
                || secs(self.folders_since) < 1.4
                || secs(self.pick.2) < PICK_FADE
                || self.closing.is_some()
                || (self.page() == Page::Opens && self.demo_secs().is_some_and(mock::demo_moving)))
    }

    /// Something keeps moving slowly: the photo settling, page 2's picture, the switch's pulse.
    fn ambient(&self) -> bool {
        motion::enabled() && (secs(self.wp.1) < 14.5 || self.page() == Page::Opens || (self.page() == Page::Folders && !self.folders_on))
    }
}

impl Page {
    /// The photo behind it.
    fn photo(self) -> usize {
        match self {
            Page::Hello | Page::Folders => COAST,
            Page::Opens | Page::Ready => ROCKS,
            Page::Explorer => TREE,
        }
    }

    /// Every page but the first: its photo is dimmed.
    fn inner(self) -> f32 {
        if self == Page::Hello { 0.0 } else { 1.0 }
    }
}

/// The three photos, decoded on a thread of their own `box_w` pixels wide (at most their own 2400).
fn decode_photos(box_w: u32) -> Arc<Mutex<Vec<Option<crate::imaging::Decoded>>>> {
    static P1: &[u8] = include_bytes!("../../assets/Welcome/photo1.jpg");
    static P2: &[u8] = include_bytes!("../../assets/Welcome/photo2.jpg");
    static P3: &[u8] = include_bytes!("../../assets/Welcome/photo3.jpg");
    let out = Arc::new(Mutex::new(vec![None, None, None]));
    let to = out.clone();
    let w = box_w.clamp(800, 2400);
    let _ = std::thread::Builder::new().name("welcome-photos".into()).spawn(move || {
        use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let Ok(f) = (unsafe { CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }) else { return };
        // As `COAST`, `ROCKS` and `TREE` count them.
        for (i, bytes) in [P1, P2, P3].into_iter().enumerate() {
            match crate::imaging::decode_memory_srgb(&f, bytes, w, w * 3 / 4) {
                Ok(d) => {
                    if let Ok(mut o) = to.lock() {
                        o[i] = Some(d);
                    }
                }
                Err(e) => crate::trace::mark(format!("welcome photo {i}: {e}")),
            }
        }
    });
    out
}

// --- Motion helpers ----------------------------------------------------------------------------------

/// Seconds since `t` (a long time when Windows' animation effects are off: everything at its end).
fn secs(t: Instant) -> f32 {
    if motion::enabled() { t.elapsed().as_secs_f32() } else { 1e6 }
}

/// 1 for feature `i`, 0 for the others.
fn only(i: usize) -> [f32; FEATURES.len()] {
    std::array::from_fn(|n| if n == i { 1.0 } else { 0.0 })
}

/// How far (eased) something `dur` long, starting `delay` after `t`, has come.
fn prog(t: Instant, delay: f32, dur: f32) -> f32 {
    motion::ease_out((secs(t) - delay) / dur)
}

fn clampf(lo: f32, v: f32, hi: f32) -> f32 {
    v.max(lo).min(hi)
}

fn xf(g: &Gfx) -> Matrix3x2 {
    let mut m = Matrix3x2::identity();
    unsafe { g.dev.dc.GetTransform(&mut m) };
    m
}

fn set_xf(g: &Gfx, m: &Matrix3x2) {
    unsafe { g.dev.dc.SetTransform(m) };
}

/// Opens an element drawn at opacity `a`, moved down `dy`: returns what `pop_el` puts back.
fn push_el(g: &Gfx, a: f32, dy: f32) -> Matrix3x2 {
    let prev = xf(g);
    g.push_fade(a, 1.0, 0.0, 0.0);
    if dy != 0.0 {
        set_xf(g, &(Matrix3x2::translation(0.0, dy) * xf(g)));
    }
    prev
}

fn pop_el(g: &Gfx, prev: Matrix3x2) {
    g.pop_fade();
    set_xf(g, &prev);
}

/// A part rising in (`.rise`): 0.9 s from 16 DIPs below, `delay` after the page came on; None: settled.
fn rise(since: Option<Instant>, delay: f32) -> (f32, f32) {
    match since {
        Some(t) => {
            let k = prog(t, delay, 0.9);
            (k, 16.0 * (1.0 - k))
        }
        None => (1.0, 0.0),
    }
}

/// Where a page's content is drawn: scaled by `k` about (cx, cy) after moving down `dy` (the page's own
/// transform), so hits can be put where the drawing lands.
#[derive(Clone, Copy)]
struct Place {
    k: f32,
    cx: f32,
    cy: f32,
    dy: f32,
}

impl Place {
    fn map(&self, r: D2D_RECT_F) -> D2D_RECT_F {
        let x = |v: f32| self.cx + (v - self.cx) * self.k;
        let y = |v: f32| self.cy + (v + self.dy - self.cy) * self.k;
        D2D_RECT_F { left: x(r.left), top: y(r.top), right: x(r.right), bottom: y(r.bottom) }
    }
}

// --- Fonts -------------------------------------------------------------------------------------------

type Format = windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;

/// Inter at `weight` and `size`, wrapping, its lines `line` times the size apart (0: the font's own). Made once
/// per size and kept: a format's address keys `Gfx`'s layout cache.
fn font(g: &Gfx, weight: u16, size: f32, line: f32) -> Option<Format> {
    use windows::Win32::Graphics::DirectWrite::DWRITE_LINE_SPACING_METHOD_UNIFORM;
    thread_local! {
        static FONTS: std::cell::RefCell<HashMap<(u16, u32, u32), Option<Format>>> = std::cell::RefCell::new(HashMap::new());
    }
    let key = (weight, (size * 8.0).round() as u32, (line * 100.0).round() as u32);
    FONTS.with(|f| {
        f.borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let f = g.text.subtitle_format_in(crate::substyle::INTER, weight, false, size).ok()?;
                if line > 0.0 {
                    unsafe { f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, size * line, size * line * 0.8).ok()? };
                } else {
                    // One line, centred up and down in its box (labels, buttons, caps).
                    use windows::Win32::Graphics::DirectWrite::{DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP};
                    unsafe {
                        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
                        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
                    }
                }
                Some(f)
            })
            .clone()
    })
}

fn text(g: &Gfx, s: &str, f: &Option<Format>, r: D2D_RECT_F, c: u32, a: f32, align: Align) {
    if let Some(f) = f {
        g.text(&wide(s), f, r, rgba(c, a), align);
    }
}

fn height(g: &Gfx, s: &str, f: &Option<Format>, w: f32) -> f32 {
    f.as_ref().map_or(0.0, |f| g.measure_height(&wide(s), f, w).ceil())
}

fn width(g: &Gfx, s: &str, f: &Option<Format>) -> f32 {
    f.as_ref().map_or(0.0, |f| g.measure(&wide(s), f).ceil())
}

// --- Rasters -----------------------------------------------------------------------------------------

impl Welcome {
    fn check_dpi(&mut self, g: &Gfx) {
        if self.art_dpi != g.dpi {
            self.art_dpi = g.dpi;
            self.art.clear();
        }
    }

    /// One of Lucide's icons (`lucide::markup`), `dips` square, stroked in `colour`.
    fn icon(&mut self, g: &Gfx, name: &str, dips: f32, stroke: f32, colour: u32) -> Option<ID2D1Bitmap1> {
        self.check_dpi(g);
        let n = (dips * g.dpi / 96.0).round().max(1.0) as u32;
        let key = format!("i:{name}:{n}:{stroke}:{colour:06X}");
        self.art
            .entry(key)
            .or_insert_with(|| {
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#{colour:06X}\" stroke-width=\"{stroke}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{}</svg>",
                    crate::lucide::markup(name)
                );
                svg_raster(g, &svg, n, n)
            })
            .clone()
    }

    /// The mark (`side`: 0 whole, 1 left crescent, 2 right), `h` DIPs tall.
    fn mark(&mut self, g: &Gfx, h: f32, colour: u32, side: u8) -> Option<ID2D1Bitmap1> {
        self.check_dpi(g);
        let n = (h * g.dpi / 96.0).round().max(1.0) as u32;
        self.art.entry(format!("m:{n}:{colour:06X}:{side}")).or_insert_with(|| landing::mark_bitmap(g, n, colour, side)).clone()
    }

    fn wordmark(&mut self, g: &Gfx, h: f32) -> Option<ID2D1Bitmap1> {
        self.check_dpi(g);
        let n = (h * g.dpi / 96.0).round().max(1.0) as u32;
        self.art.entry(format!("w:{n}")).or_insert_with(|| landing::wordmark_sized(g, n, TEXT)).clone()
    }

    /// The decoded photos onto the GPU once they're there (on the hardware device; on WARP only if it's
    /// still that after a while), and their pixels let go.
    fn upload_photos(&mut self, g: &Gfx) {
        if g.is_warp() && secs(self.born) < 1.5 {
            return;
        }
        let Ok(mut d) = self.decoded.lock() else { return };
        for i in 0..3 {
            if self.photos[i].is_none() {
                if let Some(p) = d[i].as_ref() {
                    self.photos[i] = g.bitmap(p.width, p.height, &p.frames[0].pixels).ok();
                    if self.photos[i].is_some() && !g.is_warp() {
                        d[i] = None;
                    }
                }
            }
        }
    }
}

fn svg_raster(g: &Gfx, svg: &str, w: u32, h: u32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
    let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok()? };
    let d = crate::imaging::svg::render(&f, svg.as_bytes(), w, h).ok()?;
    g.bitmap(d.width, d.height, &d.frames[0].pixels).ok()
}

/// A raster drawn 1:1 with its top left at (x, y) in DIPs.
fn blit(g: &Gfx, bmp: &ID2D1Bitmap1, x: f32, y: f32, a: f32) -> D2D_RECT_F {
    let s = unsafe { bmp.GetPixelSize() };
    let k = 96.0 / g.dpi;
    let r = rect(x, y, s.width as f32 * k, s.height as f32 * k);
    g.draw_bitmap(bmp, r, a);
    r
}

fn raster_size(g: &Gfx, bmp: &ID2D1Bitmap1) -> (f32, f32) {
    let s = unsafe { bmp.GetPixelSize() };
    (s.width as f32 * 96.0 / g.dpi, s.height as f32 * 96.0 / g.dpi)
}

// --- Drawing -----------------------------------------------------------------------------------------

/// `yellow_folder`'s shape in greys (the folders switch, off).
fn grey_folder(g: &Gfx, cx: f32, cy: f32, s: f32, a: f32) {
    let (w, h) = (16.0 * s, 13.0 * s);
    let (x, y) = (cx - w / 2.0, cy - h / 2.0);
    g.fill_round(rect(x, y - 2.0 * s, 7.0 * s, 4.0 * s), 2.0 * s, rgba(0x7E8088, a));
    g.fill_gradient_round(rect(x, y, w, h), 2.5 * s, false, &[(0.0, rgba(0xA9ABB2, a)), (1.0, rgba(0x8C8E95, a))]);
}

/// File Explorer's yellow folder, `s` times its 16 x 13 DIPs, its middle at (cx, cy).
pub(super) fn yellow_folder(g: &Gfx, cx: f32, cy: f32, s: f32, a: f32) {
    let (w, h) = (16.0 * s, 13.0 * s);
    let (x, y) = (cx - w / 2.0, cy - h / 2.0);
    g.fill_round(rect(x, y - 2.0 * s, 7.0 * s, 4.0 * s), 2.0 * s, rgba(0xD99F32, a));
    g.fill_gradient_round(rect(x, y, w, h), 2.5 * s, false, &[(0.0, rgba(0xF5CD62, a)), (1.0, rgba(0xE3AB3B, a))]);
}

impl App {
    /// The welcome is up: whether it covers the window (then `render` draws it alone).
    pub(super) fn welcome_covers(&self) -> bool {
        self.welcome.as_ref().is_some_and(Welcome::covers)
    }

    /// Starts the welcome in this window (before its first frame).
    pub(super) fn start_welcome(&mut self, flow: Flow) {
        let real = crate::store::packaged() && !multi::test_run();
        // For a new user Open folders with Looker starts on: `settle_welcome_folders` turns it on in
        // Windows once its page comes on, and the switch there turns it off. Anyone else keeps what they have.
        let first = flow == Flow::New && self.settings.welcome_seen & AGAIN == 0;
        let on = if real { first || self.open_folders_on() } else { flow == Flow::New };
        let box_w = unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            (mi.rcMonitor.right - mi.rcMonitor.left) as u32
        };
        self.welcome = Some(Welcome::new(flow, (box_w as f32 * 1.1) as u32, on, real, !first));
        // Once: seen as soon as it shows, so Looker closed half way through doesn't bring it back.
        let panes_later = first && self.view_only;
        self.settings.welcome_seen = SEEN_VIEWER | SEEN_EXPLORER | if panes_later { NEW_PANES } else { 0 };
        if std::env::var_os("LOOKER_WELCOME").is_none() {
            settings::save(&self.settings);
        }
        self.menu = None;
        self.invalidate();
    }

    /// The welcome is done: the wave carries it into Looker from its last button (app/wave.rs), or it fades out.
    fn finish_welcome(&mut self) {
        if self.wave_pending(Then::LeaveWelcome) {
            return;
        }
        let Some(wl) = &mut self.welcome else { return };
        if wl.closing.is_some() {
            return;
        }
        self.settle_welcome_folders(true);
        // The button's place is read again from the frame that copies the welcome.
        let hit = Hit::Welcome(code::NEXT);
        let source = self.hits.rect_of(hit).unwrap_or_else(|| {
            let (w, h) = self.size_dip();
            rect(w - 200.0, h - 64.0, 172.0, 36.0)
        });
        if !self.start_wave(crate::wave::Kind::Vertical, Layer::Welcome, source, Some(hit), Some(Then::LeaveWelcome))
            && let Some(wl) = &mut self.welcome
        {
            wl.closing = Some(Instant::now());
        }
        self.invalidate();
    }

    /// The wave copied the welcome: it goes at once (the wave carries it off).
    pub(super) fn drop_welcome(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_WELCOME);
        }
        self.welcome = None;
        self.hover = None;
        self.pressed = None;
        self.invalidate();
    }

    /// The wave bringing the welcome in has copied the bare page: its first page comes on now, its parts rising in
    /// and its photo settling under the wave.
    pub(super) fn welcome_shown(&mut self) {
        if let Some(wl) = &mut self.welcome {
            let now = Instant::now();
            wl.opening = false;
            wl.since = now;
            wl.born = now;
            wl.wp.1 = now;
        }
        self.invalidate();
    }

    fn welcome_act(&mut self, c: u8) {
        if self.wave_pending(Then::LeaveWelcome) {
            return;
        }
        let Some(wl) = &mut self.welcome else { return };
        match c {
            code::NEXT => {
                if wl.last_page() {
                    self.finish_welcome();
                } else {
                    let n = wl.at + 1;
                    wl.go(n);
                }
            }
            code::BACK if wl.at > 0 => {
                let n = wl.at - 1;
                wl.go(n);
            }
            code::SKIP => {
                let n = wl.flow.pages().len() - 1;
                wl.go(n);
            }
            code::TOGGLE => {
                let on = !wl.folders_on;
                wl.folders_on = on;
                wl.folders_since = Instant::now();
                wl.folders_set = true;
                if wl.folders_real && self.open_folders_on() != on {
                    self.toggle_open_folders();
                }
            }
            c if (code::PICK..code::PICK + FEATURES.len() as u8).contains(&c) => wl.choose((c - code::PICK) as usize),
            c if c >= code::DOT => {
                wl.go((c - code::DOT) as usize);
            }
            _ => {}
        }
        self.settle_welcome_folders(false);
        self.invalidate();
    }

    /// Puts the Folders page's switch in place in Windows the first time that page, or one after it, comes on (or
    /// the welcome closes, `finishing`), so the switch that starts on is true from when it shows.
    fn settle_welcome_folders(&mut self, finishing: bool) {
        let Some(wl) = &mut self.welcome else { return };
        if wl.folders_set {
            return;
        }
        let reached = finishing || wl.flow.pages().iter().position(|&p| p == Page::Folders).is_some_and(|i| wl.at >= i);
        if !reached {
            return;
        }
        wl.folders_set = true;
        let (real, on) = (wl.folders_real, wl.folders_on);
        if real && on && !self.open_folders_on() {
            self.toggle_open_folders();
        }
    }

    /// The folder handler's answer while the welcome shows: its own line says so (no toast); a refusal puts the
    /// switch back. True when the welcome took it.
    pub(super) fn welcome_folders_set(&mut self, ok: bool) -> bool {
        // (As Windows has it: it may have refused to turn it off.)
        let now = self.open_folders_on();
        let Some(wl) = &mut self.welcome else { return false };
        if !ok && wl.folders_on != now {
            wl.folders_on = now;
            wl.folders_since = Instant::now();
        }
        self.invalidate();
        true
    }

    /// Every pointer and key message while the welcome shows.
    pub(super) fn welcome_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        self.welcome.as_ref()?;
        match msg {
            WM_TIMER if wp.0 == TIMER_WELCOME => {
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_NCHITTEST if self.fullscreen.is_none() => {
                // In the window (not full screen): its edges resize, Windows' buttons work (the
                // non-client messages go on to `handle`'s), the title row's empty space drags the window, and the
                // rest is the welcome's.
                let r = unsafe { DefWindowProcW(self.hwnd, msg, wp, lp) };
                if r.0 as u32 != HTCLIENT {
                    return Some(r);
                }
                let (x, y) = self.screen_to_dip(lp);
                let (w, _) = self.size_dip();
                let border = super::frame_px(self.dpi).1 as f32 / self.scale();
                let zoomed = unsafe { IsZoomed(self.hwnd).as_bool() };
                if !zoomed && y < border {
                    return Some(LRESULT(if x < border * 2.0 { HTTOPLEFT } else if x > w - border * 2.0 { HTTOPRIGHT } else { HTTOP } as isize));
                }
                for (c, ht) in [(Caption::Close, HTCLOSE), (Caption::Max, HTMAXBUTTON), (Caption::Min, HTMINBUTTON)] {
                    if contains(&self.caption_rect(c), x, y) {
                        return Some(LRESULT(ht as isize));
                    }
                }
                if y < TITLE_H && matches!(self.hit(x, y), None | Some(Hit::WelcomeSurface)) {
                    return Some(LRESULT(HTCAPTION as isize));
                }
                Some(LRESULT(HTCLIENT as isize))
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                let hand = matches!(self.hover, Some(Hit::Welcome(_)));
                unsafe {
                    SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
                }
                Some(LRESULT(1))
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.dip_from_lparam(lp);
                self.mouse = (x, y);
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking = true;
                }
                let h = self.hit(x, y).filter(|h| matches!(h, Hit::Welcome(_)));
                self.set_hover(h);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                self.set_hover(None);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = self.dip_from_lparam(lp);
                let h = self.hit(x, y).filter(|h| matches!(h, Hit::Welcome(_)));
                self.pressed = h;
                if h.is_some() {
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = self.dip_from_lparam(lp);
                let was = self.pressed.take();
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(Hit::Welcome(c)) = was {
                    if self.hit(x, y) == was {
                        self.welcome_act(c);
                    }
                }
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let last = self.welcome.as_ref().is_some_and(Welcome::last_page);
                match vk {
                    VK_RIGHT | VK_RETURN => self.welcome_act(code::NEXT),
                    VK_LEFT => self.welcome_act(code::BACK),
                    VK_UP | VK_DOWN => {
                        if let Some(wl) = self.welcome.as_mut().filter(|w| w.page() == Page::Explorer) {
                            let i = wl.pick.0;
                            wl.choose(if vk == VK_UP { i.wrapping_sub(1) } else { i + 1 });
                            self.invalidate();
                        }
                    }
                    VK_ESCAPE if last => self.finish_welcome(),
                    VK_ESCAPE => self.welcome_act(code::SKIP),
                    VK_SPACE if self.welcome.as_ref().is_some_and(|w| w.page() == Page::Folders) => self.welcome_act(code::TOGGLE),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYUP | WM_CHAR | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_CONTEXTMENU => Some(LRESULT(0)),
            // Nothing under it hears of Alt's commands or the mouse's Back; Alt+F4 still closes the window.
            WM_SYSKEYDOWN if VIRTUAL_KEY(wp.0 as u16) != VK_F4 => Some(LRESULT(0)),
            WM_SYSCHAR | WM_XBUTTONDOWN | WM_XBUTTONUP => Some(LRESULT(0)),
            _ => None,
        }
    }

    fn welcome_timer(&mut self, on: bool) {
        let Some(wl) = &mut self.welcome else { return };
        if wl.ticking == on {
            return;
        }
        wl.ticking = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd), TIMER_WELCOME, TICK_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_WELCOME);
            }
        }
    }

    /// A frame of the welcome alone (it covers the window).
    pub(super) fn render_welcome(&mut self, mut g: Gfx) {
        crate::motion::ensure_read();
        self.hits.clear();
        self.a11y_marks.clear();
        *g.texts.borrow_mut() = self.a11y_recording().then(Vec::new);
        self.fades.begin();
        theme::set_glass(false, self.active, g.space().is_scrgb());
        g.begin(BG, 1.0, None, &[]);
        g.begin_ui(Some(BG));
        // Its wave brings it in: the bare page until the wave can start (the hardware device, the photos up), then
        // the wave copies it and the first page comes on.
        let moving = if self.welcome.as_ref().is_some_and(|w| w.opening) { self.welcome_open_wave(&g) } else { self.draw_welcome(&g) };
        let moving = moving | self.draw_wave(&g, Layer::Welcome);
        if let Err(e) = g.end() {
            crate::trace::mark(format!("present failed: {e}"));
        }
        let texts = g.texts.borrow_mut().take();
        self.gfx = Some(g);
        if let Some(t) = texts {
            self.a11y_publish(t, 0, 0);
        }
        if moving || self.fades.moving {
            self.invalidate();
        }
    }

    /// The bare page while the welcome waits for its wave; the wave started (a ring from the page's middle) once it
    /// can, or the welcome shown at once if it can't (no wave, or still no hardware device or photos after a while).
    fn welcome_open_wave(&mut self, g: &Gfx) -> bool {
        self.draw_captions(g, TEXT, DIM, 0xFFFFFF);
        let Some(wl) = &mut self.welcome else { return false };
        wl.upload_photos(g);
        let ready =!g.is_warp() && wl.photos.iter().all(Option::is_some);
        let late = secs(wl.born) > 2.5;
        if !ready && !late {
            return true;
        }
        let (w, h) = self.size_dip();
        let side = 96.0;
        let source = rect((w - side) / 2.0, h * 0.42 - side / 2.0, side, side);
        if !(ready && self.wave_ok(g) && self.start_wave(crate::wave::Kind::Center, Layer::Welcome, source, None, Some(Then::ShowWelcome))) {
            self.welcome_shown();
            return self.draw_welcome(g);
        }
        true
    }

    /// Draws the welcome over the window; true while it wants every frame. Gone once its closing fade ends.
    pub(super) fn draw_welcome(&mut self, g: &Gfx) -> bool {
        let Some(mut wl) = self.welcome.take() else { return false };
        if let Some(c) = wl.closing {
            if secs(c) >= CLOSE {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_WELCOME);
                }
                self.hover = None;
                self.invalidate();
                return false;
            }
        }
        let (w, h) = self.size_dip();
        let out = wl.closing.map_or(0.0, |c| prog(c, 0.0, CLOSE));
        g.push_fade(1.0 - out, 1.0 + 0.04 * out, w / 2.0, h / 2.0);
        self.hits.add(Hit::WelcomeSurface, rect(0.0, 0.0, w, h));
        wl.upload_photos(g);
        draw_background(g, &wl, w, h);
        let live = wl.closing.is_none();
        if let Some((p, fwd)) = wl.last {
            if secs(wl.since) < LEAVE {
                let a = 1.0 - prog(wl.since, 0.0, 0.5);
                let m = prog(wl.since, 0.0, 0.8);
                let (dy, s) = if fwd { (-30.0 * m, 1.0 + 0.015 * m) } else { (30.0 * m, 1.0 - 0.015 * m) };
                let page = wl.flow.pages()[p];
                self.welcome_page(g, &mut wl, page, w, h, a, dy, s, None, false);
            }
        }
        let fwd = wl.last.is_none_or(|(_, f)| f);
        let a = prog(wl.since, 0.1, 0.7);
        let m = prog(wl.since, 0.1, 0.9);
        let (dy, s) = if fwd { (30.0 * (1.0 - m), 0.985 + 0.015 * m) } else { (-30.0 * (1.0 - m), 1.0) };
        let page = wl.page();
        let since = (secs(wl.since) < PAGE_MOTION_SECS).then_some(wl.since);
        self.welcome_page(g, &mut wl, page, w, h, a, dy, s, since, live);
        self.welcome_chrome(g, &mut wl, w, h, live);
        g.pop_fade();
        let fast = wl.fast();
        let ambient = wl.ambient();
        self.welcome = Some(wl);
        self.welcome_timer(!fast && ambient);
        fast
    }

    /// The top row (Windows' buttons) and the bar (count, dots, Back and the page's button).
    fn welcome_chrome(&mut self, g: &Gfx, wl: &mut Welcome, w: f32, h: f32, live: bool) {
        // In the window's title row (it isn't full screen): Windows' buttons at the right, and no
        // logo at the left.
        self.draw_captions(g, TEXT, DIM, 0xFFFFFF);
        // (No Skip button since 3.1.35.0, 2026-11-21: Esc still skips.)

        // The bar.
        let top = h - 92.0;
        g.fill_vgradient(rect(0.0, top, w, 92.0), &[(0.0, rgba(BG, 0.0)), (1.0, rgba(BG, 0.55))]);
        let n = wl.flow.pages().len();
        let f = font(g, 400, 12.5, 0.0);
        text(g, &format!("{} of {n}", wl.at + 1), &f, rect(28.0, top, 120.0, 92.0), DIM, 1.0, Align::Left);
        // Dots: the page's long and accent, those before it dimmer.
        let k = prog(wl.since, 0.0, 0.45);
        let on_of = |i: usize| -> f32 {
            if i == wl.at {
                k
            } else if wl.last.is_some_and(|(p, _)| p == i) {
                1.0 - k
            } else {
                0.0
            }
        };
        let widths: Vec<f32> = (0..n).map(|i| 8.0 + 20.0 * on_of(i)).collect();
        let total = widths.iter().sum::<f32>() + 8.0 * (n - 1) as f32;
        // The page's button and Back, measured first: in a narrow window the dots stay clear of them.
        let bf = font(g, 500, 14.0, 0.0);
        let label = wl.next_label();
        let nw = width(g, label, &bf) + 32.0;
        let bw = width(g, "Back", &bf) + 32.0;
        let buttons = w - 28.0 - nw - 10.0 - bw;
        let mut x = ((w - total) / 2.0).min(buttons - 8.0 - total);
        let cy = top + 46.0;
        for (i, dw) in widths.iter().enumerate() {
            let r = rect(x, cy - 4.0, *dw, 8.0);
            let base = if i < wl.at { ACCENT_LINE } else { TRACK };
            let c = theme::mix(base, ACCENT, on_of(i));
            g.fill_round(r, 4.0, c);
            if live {
                self.hits.add(Hit::Welcome(code::DOT + i as u8), ui::grow(r, 6.0));
            }
            x += dw + 8.0;
        }
        // The page's button, Back before it.
        let nr = rect(g.snap(w - 28.0 - nw), g.snap(cy - 18.0), nw, 36.0);
        let id = Hit::Welcome(code::NEXT);
        if live {
            self.hits.add(id, nr);
        }
        let st = self.state(id, live);
        let asking = wl.page() == Page::Folders && !wl.folders_on;
        if asking {
            g.fill_round(nr, ui::CONTROL_R, theme::mix(BUTTON, HOVER, st.hover));
            g.outline_round(nr, ui::CONTROL_R, theme::mix(LINE, ACCENT_LINE, st.hover), 1.0);
        } else {
            g.fill_round(nr, ui::CONTROL_R, rgb(ACCENT));
        }
        let fg = if asking { TEXT } else { 0xFFFFFF };
        text(g, label, &bf, nr, fg, 1.0, Align::Center);
        if wl.at > 0 {
            let br = rect(g.snap(nr.left - 10.0 - bw), nr.top, bw, 36.0);
            let id = Hit::Welcome(code::BACK);
            if live {
                self.hits.add(id, br);
            }
            let st = self.state(id, live);
            if st.hover > 0.0 {
                g.fill_round(br, ui::CONTROL_R, rgba(WASH, 0.12 * st.hover));
            }
            text(g, "Back", &bf, br, TEXT, 1.0, Align::Center);
        }
    }

    /// One page: drawn at opacity `a`, moved down `dy` and scaled `s` about the window's middle (its coming or going),
    /// its parts rising in from `since` (None: settled). `live`: its controls take clicks.
    #[allow(clippy::too_many_arguments)]
    fn welcome_page(&mut self, g: &Gfx, wl: &mut Welcome, page: Page, w: f32, h: f32, a: f32, dy: f32, s: f32, since: Option<Instant>, live: bool) {
        if a <= 0.0 {
            return;
        }
        // Laid out at its natural size, then scaled down to fit a short window.
        let cw = (w - 2.0 * SAFE_SIDE).min(match page {
            Page::Hello => 720.0,
            Page::Opens | Page::Explorer => 980.0,
            Page::Folders => 780.0,
            Page::Ready => 720.0,
        });
        let room = (h - SAFE_TOP - SAFE_BOTTOM).max(100.0);
        wl.room = room;
        let natural = self.welcome_layout(g, wl, page, cw, w, 0.0, None, false, None);
        let k = (room / natural).min(1.0).max(0.55);
        let y0 = SAFE_TOP + (room - natural * k).max(0.0) / 2.0;
        // Laid out from y0 at full size, then scaled by k about (w/2, y0) so its top stays at y0.
        let place = Place { k: k * s, cx: w / 2.0, cy: y0, dy };
        let prev = xf(g);
        g.push_fade(a, k * s, w / 2.0, y0);
        set_xf(g, &(Matrix3x2::translation(0.0, dy) * xf(g)));
        self.welcome_layout(g, wl, page, cw, w, y0, since, true, Some((place, live)));
        g.pop_fade();
        set_xf(g, &prev);
    }

    /// Lays a page out from `y0` (centred in a window `w` wide, `cw` wide), drawing it when `draw`; its height.
    #[allow(clippy::too_many_arguments)]
    fn welcome_layout(&mut self, g: &Gfx, wl: &mut Welcome, page: Page, cw: f32, w: f32, y0: f32, since: Option<Instant>, draw: bool, place: Option<(Place, bool)>) -> f32 {
        let x0 = ((w - cw) / 2.0).round();
        match page {
            Page::Hello => self.welcome_hero(g, wl, w, y0, since, draw),
            Page::Opens => self.welcome_opens(g, wl, x0, cw, y0, since, draw),
            Page::Explorer => self.welcome_explorer(g, wl, x0, cw, w, y0, since, draw, place),
            Page::Folders => self.welcome_folders(g, wl, x0, cw, y0, since, draw, place),
            Page::Ready => self.welcome_ready(g, wl, x0, cw, y0, since, draw),
        }
    }

    /// Looker's logo alone.
    fn welcome_hero(&mut self, g: &Gfx, wl: &mut Welcome, w: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let (logo_w, logo_h) = (126.0, 73.0);
        let wm_h = 49.0;
        let total = logo_h + 27.0 + wm_h;
        if !draw {
            return total;
        }
        let cx = w / 2.0;
        let mut y = y0;
        // The crescents fly in from either side, turning upright.
        let t = since.map_or(1.0, |s| prog(s, 0.15, 1.15));
        let logo = rect(cx - logo_w / 2.0, y, logo_w, logo_h);
        for side in [1u8, 2] {
            if let Some(m) = wl.mark(g, logo_h, TEXT, side) {
                let sign = if side == 1 { -1.0 } else { 1.0 };
                let prev = xf(g);
                let centre = Vector2 { X: cx, Y: y + logo_h / 2.0 };
                let mm = Matrix3x2::rotation_around(sign * 30.0 * (1.0 - t), centre) * Matrix3x2::translation(sign * 80.0 * (1.0 - t), 0.0) * prev;
                set_xf(g, &mm);
                let (mw, mh) = raster_size(g, &m);
                g.draw_bitmap(&m, rect(cx - mw / 2.0, logo.top + (logo_h - mh) / 2.0, mw, mh), t);
                set_xf(g, &prev);
            }
        }
        y += logo_h + 27.0;
        // The wordmark wipes in from the left.
        if let Some(wm) = wl.wordmark(g, wm_h) {
            let t = since.map_or(1.0, |s| prog(s, 0.75, 1.1));
            let (ww, _) = raster_size(g, &wm);
            let x = g.snap(cx - ww / 2.0);
            g.push_clip(rect(x, y - 2.0, ww * t, wm_h + 4.0));
            blit(g, &wm, x, g.snap(y), 0.4 + 0.6 * t);
            g.pop_clip();
        }
        total
    }

    /// Browse and open: a pointer opening files from an explorer window, each in a window of its own.
    #[allow(clippy::too_many_arguments)]
    fn welcome_opens(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let h2 = font(g, 600, clampf(26.0, cw * 0.041, 40.0), 1.12);
        let head = "Browse and view your files in one app.";
        let hh = height(g, head, &h2, cw);
        // Smaller than the page, but no smaller than its words can take in a narrow window.
        let dw = (cw * 0.8).max(cw.min(600.0)).round();
        let dh = dw / mock::DEMO_ASPECT;
        const GAP: f32 = 56.0;
        let total = hh + GAP + dh;
        if !draw {
            return total;
        }
        let (ra, rdy) = rise(since, 0.16);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y0, cw, hh + 4.0), TEXT, 1.0, Align::Center);
        pop_el(g, prev);
        let (ra, rdy) = rise(since, 0.28);
        let prev = push_el(g, ra, rdy);
        let (mark, word) = (wl.mark(g, 18.0, TEXT, 0), wl.wordmark(g, 18.0));
        Mock { g, em: 0.0, photos: &wl.photos, mark, word }.demo(rect((x0 + (cw - dw) / 2.0).round(), y0 + hh + GAP, dw, dh), wl.demo_secs());
        pop_el(g, prev);
        total
    }

    /// The explorer: the features' names in a list, and one large Looker window showing the chosen one.
    /// Nothing moves until a name is clicked.
    #[allow(clippy::too_many_arguments)]
    fn welcome_explorer(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, w: f32, y0: f32, since: Option<Instant>, draw: bool, place: Option<(Place, bool)>) -> f32 {
        // Side by side, or the names over the window in a narrow one.
        let two = cw >= 760.0;
        let gap = if two { 40.0 } else { 28.0 };
        // The pictures are a little smaller than the page has room for, and the list and picture
        // together are centred.
        const SMALLER: f32 = 0.92;
        let (lw, pw) = if two {
            let lw = ((cw - gap) * 0.3).floor();
            (lw, ((cw - gap - lw) * SMALLER).round())
        } else {
            let pw = (cw * SMALLER).round();
            (pw, pw)
        };
        let x0 = (x0 + (cw - if two { lw + gap + pw } else { pw }) / 2.0).round();
        let mut em = clampf(13.0, w * 0.016 * SMALLER, 20.0 * SMALLER);
        let mut ph = (mock::PICTURE_H * em).round();
        let name_f = font(g, 600, clampf(17.0, w * 0.0185, 22.0), 1.25);
        let what_f = font(g, 400, 15.0, 1.45);
        const PAD: f32 = 13.0;
        const INDENT: f32 = 20.0;
        let tw = lw - INDENT;
        let names: Vec<f32> = FEATURES.iter().map(|(n, _)| height(g, n, &name_f, tw)).collect();
        // Room for the longest description, so the list stays put whichever is chosen.
        let whats: Vec<f32> = FEATURES.iter().map(|(_, d)| height(g, d, &what_f, tw) + 5.0).collect();
        let list_h = names.iter().sum::<f32>() + 2.0 * PAD * names.len() as f32 + whats.iter().copied().fold(0.0, f32::max);
        // Under the names the picture gets what a short window leaves, smaller or, with too little, not at all (it lay
        // under the buttons).
        let list_w = lw;
        let (mut gap, mut pw) = (gap, pw);
        if !two {
            let fit = ((wl.room / 0.75 - list_h - gap) / ph).min(1.0);
            if fit < 0.45 {
                (ph, gap) = (0.0, 0.0);
            } else {
                em *= fit;
                ph = (ph * fit).round();
                pw = (pw * fit).round();
            }
        }
        let total = if two { ph.max(list_h) } else { list_h + gap + ph };
        if !draw {
            return total;
        }
        let k = prog(wl.pick.2, 0.0, PICK_FADE);
        let (ra, rdy) = rise(since, 0.16);
        let prev = push_el(g, ra, rdy);
        let mut y = if two { y0 + (total - list_h) / 2.0 } else { y0 };
        // The description of the one left closes as the chosen one's opens.
        let open = wl.open.value(Instant::now());
        for (i, (name, what)) in FEATURES.iter().enumerate() {
            let on = open[i];
            let h = names[i] + 2.0 * PAD + whats[i] * on;
            let r = rect(x0, y, lw, h);
            let id = Hit::Welcome(code::PICK + i as u8);
            let live = place.is_some_and(|(_, l)| l);
            if let Some((pl, true)) = place {
                self.hits.add(id, pl.map(r));
            }
            let st = self.state(id, live);
            g.fill(rect(g.snap(x0), y, 3.0, h), rgba(0xFFFFFF, 0.15 * (1.0 - on)));
            g.fill(rect(g.snap(x0), y, 3.0, h), rgba(PICK_BAR, on));
            let c = theme::mix(LABEL, TEXT, st.hover);
            let c = D2D1_COLOR_F { r: c.r + (1.0 - c.r) * on, g: c.g + (1.0 - c.g) * on, b: c.b + (1.0 - c.b) * on, a: 1.0 };
            if let Some(f) = &name_f {
                g.text(&wide(name), f, rect(x0 + INDENT, y + PAD, tw, names[i] + 4.0), c, Align::Left);
            }
            if on > 0.0 {
                let top = y + PAD + names[i];
                if on < 1.0 {
                    g.push_clip(rect(x0 + INDENT, top, tw, whats[i] * on));
                }
                text(g, what, &what_f, rect(x0 + INDENT, top + 5.0, tw, whats[i] + 4.0), 0xC6C8CE, on, Align::Left);
                if on < 1.0 {
                    g.pop_clip();
                }
            }
            y += h;
        }
        pop_el(g, prev);
        if ph <= 0.0 {
            return total;
        }
        // It ends as far from the window's right edge as the list starts from its left.
        let left = if two { x0 + lw + gap } else { (x0 + (list_w - pw) / 2.0).round() };
        let r = rect(left, if two { y0 + (total - ph) / 2.0 } else { y0 + list_h + gap }, pw, ph);
        let (ra, rdy) = rise(since, 0.28);
        let prev = push_el(g, ra, rdy);
        let (mark, word) = (wl.mark(g, 18.0, TEXT, 0), None);
        let m = Mock { g, em, photos: &wl.photos, mark, word };
        if k < 1.0 {
            m.feature(r, wl.pick.1);
        }
        g.push_fade(k, 1.0, 0.0, 0.0);
        m.feature(r, wl.pick.0);
        g.pop_fade();
        pop_el(g, prev);
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_folders(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool, place: Option<(Place, bool)>) -> f32 {
        let h2 = font(g, 600, clampf(28.0, cw * 0.054, 42.0), 1.12);
        let t_f = font(g, 600, 16.0, 1.3);
        let d_f = font(g, 400, 13.0, 1.45);
        let head = "Make Looker your File Explorer?";
        let hh = height(g, head, &h2, cw);
        let tw = cw.min(580.0);
        let t_inner = tw - 40.0 - 46.0 - 16.0 - 16.0 - 48.0;
        let tt = "Open folders with Looker";
        let td = "You can change this any time in Settings > Explorer.";
        let toggle_h = 18.0 + (height(g, tt, &t_f, t_inner) + 3.0 + height(g, td, &d_f, t_inner)).max(46.0) + 18.0;
        let total = hh + 30.0 + toggle_h;
        if !draw {
            return total;
        }
        let cx = x0 + cw / 2.0;
        let mut y = y0;
        let (ra, rdy) = rise(since, 0.25);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y, cw, hh + 4.0), TEXT, 1.0, Align::Center);
        pop_el(g, prev);
        y += hh + 30.0;

        // The switch, in a card the whole of which flips it.
        let on = if wl.folders_on { prog(wl.folders_since, 0.0, 0.45) } else { 1.0 - prog(wl.folders_since, 0.0, 0.45) };
        let (ra, rdy) = rise(since, 0.42);
        let prev = push_el(g, ra, rdy);
        let tr = rect(g.snap(cx - tw / 2.0), y, tw, toggle_h);
        let id = Hit::Welcome(code::TOGGLE);
        let live = place.is_some_and(|(_, l)| l);
        if let Some((pl, true)) = place {
            self.hits.add(id, pl.map(tr));
        }
        let st = self.state(id, live);
        ui::shadow(g, tr, 10.0);
        g.fill_round(tr, 10.0, theme::mix(CARD, OK_FILL, on));
        let edge = theme::mix(LINE, ACCENT_LINE, st.hover);
        let edge_on = rgb(OK_LINE);
        g.outline_round(tr, 10.0, D2D1_COLOR_F { r: edge.r + (edge_on.r - edge.r) * on, g: edge.g + (edge_on.g - edge.g) * on, b: edge.b + (edge_on.b - edge.b) * on, a: 1.0 }, 1.0);
        let ic = rect(tr.left + 20.0, g.snap(tr.top + (toggle_h - 46.0) / 2.0), 46.0, 46.0);
        g.fill_round(ic, 8.0, theme::mix(TILE, OK_FILL, on));
        // The folder turns away as the mark turns in.
        let (icx, icy) = (ic.left + 23.0, ic.top + 23.0);
        if on < 1.0 {
            let prev = xf(g);
            set_xf(g, &(Matrix3x2::rotation_around(20.0 * on, Vector2 { X: icx, Y: icy }) * prev));
            grey_folder(g, icx, icy, 1.35 * (1.0 - 0.4 * on), 1.0 - on);
            set_xf(g, &prev);
        }
        if on > 0.0 {
            if let Some(m) = wl.mark(g, 15.0, OK, 0) {
                let prev = xf(g);
                let sc = 0.6 + 0.4 * on;
                set_xf(g, &(Matrix3x2::scale_around(sc, sc, Vector2 { X: icx, Y: icy }) * Matrix3x2::rotation_around(-20.0 * (1.0 - on), Vector2 { X: icx, Y: icy }) * prev));
                let (mw, mh) = raster_size(g, &m);
                g.draw_bitmap(&m, rect(icx - mw / 2.0, icy - mh / 2.0, mw, mh), on);
                set_xf(g, &prev);
            }
        }
        let tx = ic.right + 16.0;
        let th1 = height(g, tt, &t_f, t_inner);
        let th2 = height(g, td, &d_f, t_inner);
        let ty = tr.top + (toggle_h - th1 - 3.0 - th2) / 2.0;
        text(g, tt, &t_f, rect(tx, ty, t_inner, th1 + 4.0), TEXT, 1.0, Align::Left);
        text(g, td, &d_f, rect(tx, ty + th1 + 3.0, t_inner, th2 + 4.0), LABEL, 1.0, Align::Left);
        let sw = rect(tr.right - 20.0 - 48.0, g.snap(tr.top + (toggle_h - 26.0) / 2.0), 48.0, 26.0);
        // Off, the switch pulses now and then to say it's there to press.
        if !wl.folders_on && on <= 0.0 {
            if let Some(t) = since.or(Some(wl.since)) {
                let ph = ((secs(t) - 1.6).max(0.0) % 2.0) / 2.0;
                if secs(t) > 1.6 && ph < 0.6 {
                    let e = motion::ease_out(ph / 0.6);
                    // White, and further out than its first 9 DIPs.
                    let spread = 16.0 * e;
                    g.outline_round(ui::grow(sw, spread / 2.0), 13.0 + spread / 2.0, rgba(0xFFFFFF, 0.5 * (1.0 - e)), spread.max(0.01));
                }
            }
        }
        g.fill_round(sw, 13.0, theme::mix(TRACK, OK_TRACK, on));
        let knob = rect(sw.left + 3.0 + 22.0 * on, sw.top + 4.0, 18.0, 18.0);
        g.fill_round(knob, 9.0, theme::mix(TEXT, 0xFFFFFF, on));
        pop_el(g, prev);
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_ready(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let h2 = font(g, 600, clampf(30.0, cw * 0.064, 46.0), 1.12);
        let li = font(g, 400, 15.0, 1.45);
        let li_b = font(g, 600, 15.0, 1.45);
        let head = "You're ready.";
        let checks: [(bool, &str, &str); 3] = [
            (true, "Search index", " builds in the background, at low priority"),
            if wl.folders_on {
                (true, "Folders and Win+E", " open in Looker")
            } else {
                (false, "Folders and Win+E", " still open File Explorer. Turn on Open folders in Looker in Settings > Explorer whenever you like")
            },
            (true, "Settings", " has themes, text size, keybinds and more"),
        ];
        let hh = height(g, head, &h2, cw);
        // The lines as one block, its middle the page's.
        let max = cw.min(520.0) - 28.0;
        let bw = checks.iter().map(|(_, b, r)| width(g, &format!("{b}{r}"), &li_b)).fold(0.0, f32::max).min(max);
        let lines: Vec<f32> = checks.iter().map(|(_, b, r)| height(g, &format!("{b}{r}"), &li_b, bw)).collect();
        let total = hh + 26.0 + lines.iter().sum::<f32>() + 12.0 * (lines.len() - 1) as f32;
        if !draw {
            return total;
        }
        let (ra, rdy) = rise(since, 0.2);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y0, cw, hh + 4.0), TEXT, 1.0, Align::Center);
        pop_el(g, prev);
        let mut y = y0 + hh + 26.0;
        let x = x0 + (cw - bw - 28.0) / 2.0;
        let (ra, rdy) = rise(since, 0.35);
        let prev = push_el(g, ra, rdy);
        for ((yes, bold, rest), lh) in checks.iter().zip(&lines) {
            // A solid disc in the folders switch's green, the tick large in it.
            let disc = rect(g.snap(x), g.snap(y + 1.0), 20.0, 20.0);
            if *yes {
                g.fill_round(disc, 10.0, rgb(OK_TRACK));
                if let Some(ic) = wl.icon(g, "check", 14.0, 3.2, 0xFFFFFF) {
                    blit(g, &ic, disc.left + 3.0, disc.top + 3.0, 1.0);
                }
            } else if let Some(ic) = wl.icon(g, "circle-alert", 20.0, 1.8, DIM) {
                blit(g, &ic, disc.left, disc.top, 1.0);
            }
            rich_line(g, bold, rest, &li_b, &li, rect(x + 28.0, y, bw + 2.0, lh + 4.0));
            y += lh + 12.0;
        }
        pop_el(g, prev);
        total
    }
}

/// How much of the page's colour lies over the photo on every page after the first.
const DEEP_DIM: f32 = 0.6;

/// The photo behind the page (crossfading from the one before, each settling from 108 % over 14 s), a step darker
/// past the first page, under the scrim that keeps the words readable.
fn draw_background(g: &Gfx, wl: &Welcome, w: f32, h: f32) {
    g.fill(rect(0.0, 0.0, w, h), rgb(BG));
    let layer = |g: &Gfx, (i, since): (usize, Instant), a: f32| {
        let Some(bmp) = wl.photos.get(i).and_then(Option::as_ref) else { return };
        if a <= 0.0 {
            return;
        }
        let s = unsafe { bmp.GetPixelSize() };
        let (iw, ih) = (s.width as f32, s.height as f32);
        // Cover the window (2 % past each edge, as the mockup's), then the slow settle.
        let cover = ((w * 1.04) / iw).max((h * 1.04) / ih);
        let settle = 1.08 - 0.08 * (secs(since) / 14.0).min(1.0);
        let k = cover * settle;
        let (dw, dh) = (iw * k, ih * k);
        g.draw_bitmap(bmp, rect((w - dw) / 2.0, (h - dh) / 2.0, dw, dh), a);
    };
    let fade = |since: Instant| prog(since, 0.0, 1.4);
    if let Some(p) = wl.wp_prev {
        if secs(wl.wp.1) < 1.4 {
            layer(g, p, 1.0);
        }
    }
    layer(g, wl.wp, fade(wl.wp.1));
    // After the first page the photo dims further (more than the mockup's 0.32).
    let deep = wl.deep.value(Instant::now())[0];
    if deep > 0.0 {
        g.fill(rect(0.0, 0.0, w, h), rgba(BG, DEEP_DIM * deep));
    }
    // The scrim: darker in the middle where the words are, darker still at the top and bottom.
    radial_scrim(g, w, h);
    g.fill_vgradient(rect(0.0, 0.0, w, h), &[(0.0, rgba(BG, 0.6)), (0.22, rgba(BG, 0.32)), (0.7, rgba(BG, 0.36)), (1.0, rgba(BG, 0.82))]);
}

fn radial_scrim(g: &Gfx, w: f32, h: f32) {
    use windows::Win32::Graphics::Direct2D::Common::D2D1_GRADIENT_STOP;
    use windows::Win32::Graphics::Direct2D::{D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES};
    unsafe {
        let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgba(BG, 0.42) }, D2D1_GRADIENT_STOP { position: 0.7, color: rgba(BG, 0.22) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgba(BG, 0.22) }];
        let Some(coll) = g.gradient(&stops) else { return };
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 { X: w / 2.0, Y: h * 0.48 },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: w * 0.7,
            radiusY: h * 0.6,
        };
        if let Ok(b) = g.dev.dc.CreateRadialGradientBrush(&props, None, &coll) {
            g.dev.dc.FillRectangle(&rect(0.0, 0.0, w, h), &b);
        }
    }
}

/// "**bold** rest" wrapped in `r`: the bold run in the text's colour, the rest in the label's.
fn rich_line(g: &Gfx, bold: &str, rest: &str, fb: &Option<Format>, f: &Option<Format>, r: D2D_RECT_F) {
    use windows::Win32::Graphics::DirectWrite::{DWRITE_FONT_WEIGHT, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_RANGE};
    let (Some(fb), Some(_)) = (fb, f) else { return };
    let all = wide(&format!("{bold}{rest}"));
    let nb = wide(bold).len() as u32;
    unsafe {
        let Ok(l) = g.text.dwrite.CreateTextLayout(&all, fb, r.right - r.left, r.bottom - r.top) else { return };
        let _ = l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let range = DWRITE_TEXT_RANGE { startPosition: nb, length: all.len() as u32 - nb };
        let normal = DWRITE_FONT_WEIGHT(400);
        let _ = l.SetFontFamilyName(g.text.family(normal), range);
        let _ = l.SetFontWeight(normal, range);
        if let Ok(b) = g.dev.dc.CreateSolidColorBrush(&rgb(LABEL), None) {
            let _ = l.SetDrawingEffect(&b, range);
        }
        g.draw_layout(&l, r.left, r.top, rgb(TEXT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// New users see all of it in any window; the free viewer's users the explorer's pages, in an explorer window only;
    /// Looker Pro's users nothing.
    #[test]
    fn who_starts_with_two_panes() {
        let s = |seen: u8, tabs: &[&str]| Settings { welcome_seen: seen, tabs: tabs.iter().map(|t| t.to_string()).collect(), ..Settings::default() };
        assert!(panes_due(&s(0, &[])));
        // Their first window was a photo's; Reset Looker.
        assert!(panes_due(&s(SEEN_VIEWER | SEEN_EXPLORER | NEW_PANES, &[])));
        assert!(panes_due(&s(AGAIN, &[])));
        // Someone with tabs, whatever they've seen; people who had Looker before.
        assert!(!panes_due(&s(0, &["C:"])));
        assert!(!panes_due(&s(AGAIN, &["C:"])));
        assert!(!panes_due(&s(SEEN_VIEWER, &[])));
        assert!(!panes_due(&s(SEEN_VIEWER | SEEN_EXPLORER, &[])));
    }

    #[test]
    fn who_sees_which_pages() {
        for viewer in [false, true] {
            assert_eq!(flow_for(0, viewer), Some(Flow::New));
            assert_eq!(flow_for(AGAIN, viewer), Some(Flow::New));
            assert_eq!(flow_for(SEEN_EXPLORER, viewer), None);
            assert_eq!(flow_for(SEEN_VIEWER | SEEN_EXPLORER, viewer), None);
        }
        assert_eq!(flow_for(SEEN_VIEWER, false), Some(Flow::Existing));
        assert_eq!(flow_for(SEEN_VIEWER, true), None);
    }
}
