//! The welcome: full-window pages over everything, shown once to a new user (Looker: three pages) and when Looker
//! Pro comes on (four pages, the folders question among them). The design is the mockup the author approved on
//! 2026-11-20 (brand/mockups/welcome, `welcome.src.html`): one of their three photos behind each page, crossfading and
//! slowly settling, under a dark scrim; Looker's Black theme in its Blue accent whatever the theme is; the pages
//! slide up and fade, their parts rising in one after another on the ease-out curve; Pro's letters lit by Settings'
//! beam (beam.rs). It fills the Looker window, not the screen (2026-11-20; it went full screen until
//! 3.1.21.0), with Windows' buttons and a draggable title row of its own (`welcome_chrome`, `WM_NCHITTEST`).
//!
//! When: once for everyone, new users and those who had Looker before it (a settings file without
//! a `welcome=` line has seen nothing): Looker's pages, or Pro's for someone with Pro; marked seen the moment it
//! shows. Pro's also show on the launch its activation reopens (`pro::welcome_layout` calls `pro_came_on`). Test
//! runs (`LOOKER_NEW_INSTANCE`) never show it unless `LOOKER_WELCOME=free|pro` asks (and nothing is saved then).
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

use super::beam::Beam;
use super::wave::{Layer, Then};
use super::*;
use crate::motion;

pub(super) const TIMER_WELCOME: usize = 41;
/// The ambient motion's frames (the strip of file types, the photo settling, the beams): about 60 a second, as the
/// beam's; transitions draw every frame.
const TICK_MS: u32 = 16;

/// `Settings::welcome_seen`'s bits.
pub(crate) const SEEN_FREE: u8 = 1;
pub(crate) const SEEN_PRO: u8 = 2;
/// With `SEEN_FREE` clear: the next launch shows Looker's pages even with Pro (Settings > Advanced, for testing).
pub(crate) const NEXT_FREE: u8 = 4;

static PRO_PENDING: AtomicBool = AtomicBool::new(false);
/// This launch's Pro welcome is its activation's (Looker opened on This PC beside the Desktop).
static PRO_FRESH: AtomicBool = AtomicBool::new(false);

/// Looker Pro just came on (the launch its activation reopened): its welcome shows.
pub(crate) fn pro_came_on() {
    PRO_PENDING.store(true, Ordering::SeqCst);
}

// The mockup's colours: Looker's Black theme in its Blue accent, every grey leaning to it (theme.rs).
const BG: u32 = 0x02030A;
const CARD: u32 = 0x090910;
const CARD_ALPHA: f32 = 0.84;
const BUTTON: u32 = 0x111319;
const HOVER: u32 = 0x1D1E24;
const LINE: u32 = 0x232532;
/// "You're ready"'s card, a step brighter than `CARD`/`LINE` (`ready_card`).
const READY_FILL: u32 = 0x12131D;
const READY_LINE: u32 = 0x3A3D52;
const TRACK: u32 = 0x2D2D34;
const TEXT: u32 = 0xE4E5E9;
const LABEL: u32 = 0xAEB0B5;
const DIM: u32 = 0x85868D;
const ACCENT: u32 = 0x3252FF;
const SIGNAL: u32 = 0x466EFF;
/// The feature cards' icons, a tad brighter than `SIGNAL`; their badge stays `ACCENT_FILL`.
const CARD_ICON: u32 = 0x6A8BFF;
/// The badge strips stop this far in from their card's edges, fading out over 28 DIPs there.
const STRIP_INSET: f32 = 20.0;
const ACCENT_FILL: u32 = 0x1E2A4E;
const SELECTED: u32 = 0x162244;
const ACCENT_LINE: u32 = 0x2B3A8C;
const OK: u32 = 0x41D69B;
/// "Open folders in Looker" switched on (the Pro welcome's page 3): success green in place of the accent:
///  the card's and pills' fill, their edge, the switch's track.
const OK_FILL: u32 = 0x0F2A1F;
/// How long a page's own motion runs after it comes on (its elements rising in, the feature cards unlocking): 3 s
/// until the slower unlocks.
const PAGE_MOTION_SECS: f32 = 3.6;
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
    pub const SEE_PRO: u8 = 4;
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Flow {
    Free,
    Pro,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Hello,
    Opens,
    Ready,
    ProHello,
    Powers,
    Folders,
    Home,
}

impl Flow {
    fn pages(self) -> &'static [Page] {
        match self {
            Flow::Free => &[Page::Hello, Page::Opens, Page::Ready],
            Flow::Pro => &[Page::ProHello, Page::Powers, Page::Folders, Page::Home],
        }
    }
}

/// Which welcome this launch shows, if any.
pub(super) fn wanted(s: &Settings) -> Option<Flow> {
    if let Ok(v) = std::env::var("LOOKER_WELCOME") {
        return match v.as_str() {
            "free" => Some(Flow::Free),
            "pro" => Some(Flow::Pro),
            _ => None,
        };
    }
    if multi::test_run() {
        return None;
    }
    let pro = crate::licence::pro();
    if PRO_PENDING.swap(false, Ordering::SeqCst) && pro {
        PRO_FRESH.store(true, Ordering::SeqCst);
        return Some(Flow::Pro);
    }
    if s.welcome_seen & SEEN_FREE == 0 {
        return Some(if pro && s.welcome_seen & NEXT_FREE == 0 { Flow::Pro } else { Flow::Free });
    }
    None
}

// --- Words -------------------------------------------------------------------------------------------

struct Card {
    icon: &'static str,
    title: &'static str,
    body: &'static str,
    /// A strip of every extension of a kind, sliding past (0 photos, 1 video and audio).
    strip: Option<usize>,
    chips: &'static [&'static str],
}

const FREE_CARDS: [Card; 8] = [
    Card { icon: "photo", title: "Photos and camera RAW", body: "Looker reads every common format and matches the colours to your screen.", strip: Some(0), chips: &[] },
    Card { icon: "video", title: "Video and music", body: "Plays nearly any video or audio file, with chapters, subtitles you can restyle and a waveform.", strip: Some(1), chips: &[] },
    Card { icon: "hdr", title: "HDR photos and video", body: "They play at full brightness on an HDR screen and are toned down to fit any other.", strip: None, chips: &[] },
    Card { icon: "sliders", title: "Quick edits", body: "Crop, straighten and adjust light, colour and curves, then copy the edit onto other photos.", strip: None, chips: &[] },
    Card { icon: "cube", title: "3D models", body: "Opens OBJ, STL, glTF and 3MF files. Drag to turn the model and scroll to zoom.", strip: None, chips: &[] },
    Card { icon: "doc", title: "Documents and code", body: "Read PDFs and Office files, and edit code with its syntax coloured and mistakes underlined.", strip: None, chips: &[] },
    Card { icon: "archive", title: "Inside archives", body: "Look through ZIP, 7z and RAR without unpacking them first.", strip: None, chips: &[] },
    Card { icon: "bolt", title: "Fast to open", body: "Looker is native code that draws on your graphics card, so photos open as you double-click.", strip: None, chips: &[] },
];

const PRO_CARDS: [Card; 8] = [
    Card { icon: "", title: "Split view", body: "Drag a tab to any edge to split the window, or out into a window of its own.", strip: None, chips: &[] },
    Card { icon: "", title: "Your folders open here", body: "Folders, drives and Win+E open in Looker. So does \u{201C}Show in folder\u{201D} from other apps.", strip: None, chips: &[] },
    Card { icon: "", title: "Search every drive", body: "Looker keeps its own index: a folder search takes about 12 ms.", strip: None, chips: &["size:", "modified:", "kind:"] },
    Card { icon: "", title: "Recycle Bin, phones, cameras", body: "Browse them like any folder, restore what you deleted and copy photos off your phone.", strip: None, chips: &[] },
    Card { icon: "", title: "Windows' right-click items", body: "Items your other apps add to the right-click menu show up in Looker's menus too.", strip: None, chips: &[] },
    Card { icon: "", title: "Batch rename", body: "Rename many files at once with find and replace, numbering or dates, and see every new name first.", strip: None, chips: &[] },
    Card { icon: "", title: "Compress and folder sizes", body: "Make a ZIP or 7z from a file's right-click menu. The Size column shows how big each folder is.", strip: None, chips: &[] },
    Card { icon: "", title: "File Explorer's views", body: "Details, List, Tiles, Icons and Columns are all here. Hold Ctrl and turn the wheel to switch.", strip: None, chips: &[] },
];

/// The free done page's keys: the caps, then what they do.
const KEYS: [(&[&str], &str); 5] = [
    (&["\u{2190}", "\u{2192}"], "Previous and next file"),
    (&["E"], "Edit: crop, straighten, light and colour"),
    (&["Ctrl", "I"], "Details: camera, size, place"),
    (&["F11"], "Full screen"),
    (&["Ctrl", ","], "Settings"),
];

const UPSELL: [&str; 4] = [
    "Folders, drives and Win+E open in Looker",
    "Up to twelve panes, each with its own preview",
    "Search every drive in milliseconds",
    "Recycle Bin, phones, cameras and batch rename",
];

/// Pro's done page: icon, title, line, keys (the last key's text after a "+" is a word, not a cap).
const SHORTCUTS: [(&str, &str, &str, &[&str]); 5] = [
    ("panes", "Next pane", "Switch to the pane beside this one", &["Tab"]),
    ("search", "Search", "Type, then Enter to search every subfolder", &["Ctrl", "F"]),
    ("grid", "Change the view", "From Details to extra large icons", &["Ctrl", "+ wheel"]),
    ("tabs", "New tab", "Drag it to an edge to split", &["Ctrl", "T"]),
    ("photo", "Preview", "Show or hide the file under the pointer", &["Space"]),
];

const CHANGES: [(&str, &str, &str, &str); 3] = [
    ("Double-click a folder", "On the desktop, inside a zip or anywhere else in Windows.", "Opens in", "Looker"),
    ("Press Win+E", "From anywhere, even over a game or a full-screen app.", "Opens", "Looker at This PC"),
    ("Show in folder", "From your browser's downloads and other apps.", "Lands in", "Looker, file picked"),
];

/// The mockup's icons (24-unit SVG paths, stroked 1.6).
fn icon_path(name: &str) -> &'static str {
    match name {
        "photo" => "M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z M21 15l-5-5-9 9 M9 8.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3z",
        "video" => "M4 5h16a1 1 0 0 1 1 1v12a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z M10 9l5 3-5 3z",
        "hdr" => "M12 8a4 4 0 1 0 0 8a4 4 0 1 0 0-8z M12 2v2 M12 20v2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M2 12h2 M20 12h2 M4.9 19.1l1.4-1.4 M17.7 6.3l1.4-1.4",
        "sliders" => "M4 6h9 M17 6h3 M15 4v4 M4 12h3 M11 12h9 M9 10v4 M4 18h11 M19 18h1 M17 16v4",
        "doc" => "M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z M14 3v5h5 M9 13h6 M9 17h6",
        "cube" => "M12 3l8 4.5v9L12 21l-8-4.5v-9z M12 12l8-4.5 M12 12v9 M12 12L4 7.5",
        "archive" => "M4 8h16v11a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1z M3 4h18v4H3z M10 12h4",
        "bolt" => "M13 3L5 14h6l-1 7 8-11h-6z",
        "folder" => "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z",
        "panes" => "M4 5h16a1 1 0 0 1 1 1v12a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z M12 5v14",
        "search" => "M11 4a7 7 0 1 0 0 14a7 7 0 1 0 0-14z M20 20l-4-4",
        "grid" => "M4 4h6v6H4z M14 4h6v6h-6z M4 14h6v6H4z M14 14h6v6h-6z",
        "tabs" => "M3 9h18v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z M3 9V6a1 1 0 0 1 1-1h6l2 4",
        "check" => "M5 12.5l4.5 4.5L19 7",
        "yes" => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18z M8 12.5l3 3 5-6",
        "no" => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18z M12 8v5 M12 16v.5",
        "shackle" => "M8 11V7.5a4 4 0 0 1 8 0V9",
        _ => "",
    }
}

// --- State -------------------------------------------------------------------------------------------

pub(super) struct Welcome {
    flow: Flow,
    /// Pro just came on (Looker opened on This PC beside the Desktop), not someone who had it already.
    fresh: bool,
    at: usize,
    /// When page `at` came on.
    since: Instant,
    /// The page before, and whether the move was forwards: drawn leaving for `LEAVE` after `since`.
    last: Option<(usize, bool)>,
    folders_on: bool,
    folders_since: Instant,
    /// The switch really changes Windows' folder handler (the installed package, not a test run).
    folders_real: bool,
    closing: Option<Instant>,
    /// Waiting for its wave to bring it in (the bare page until then: app/wave.rs).
    opening: bool,
    /// The photo behind the page (index into `photos`, since), and the one it's crossfading from.
    wp: (usize, Instant),
    wp_prev: Option<(usize, Instant)>,
    deep: motion::Ease<1>,
    brand: motion::Ease<1>,
    born: Instant,
    decoded: Arc<Mutex<Vec<Option<crate::imaging::Decoded>>>>,
    photos: Vec<Option<ID2D1Bitmap1>>,
    art: HashMap<String, Option<ID2D1Bitmap1>>,
    art_dpi: f32,
    pro_art: HashMap<u32, Option<(ID2D1Bitmap1, [f32; 4])>>,
    /// The Looker Pro wordmark by ink height in pixels (`landing::pro_wordmark_sized`).
    pro_mark: HashMap<u32, Option<landing::ProMark>>,
    /// The two strips' badges (text, width), measured once.
    strips: Option<[Vec<(Vec<u16>, f32)>; 2]>,
    card_beam: Beam,
    button_beam: Beam,
    text_beam: Beam,
    ticking: bool,
}

impl Welcome {
    fn new(flow: Flow, box_w: u32, folders_on: bool, folders_real: bool) -> Welcome {
        let now = Instant::now();
        Welcome {
            flow,
            fresh: PRO_FRESH.load(Ordering::SeqCst),
            at: 0,
            since: now,
            last: None,
            folders_on,
            folders_since: now - std::time::Duration::from_secs(5),
            folders_real,
            closing: None,
            opening: motion::enabled(),
            wp: (wallpaper_for(flow, 0), now),
            wp_prev: None,
            deep: motion::Ease::at([0.0]).over(1.2),
            brand: motion::Ease::at([0.0]).over(0.5),
            born: now,
            decoded: decode_photos(box_w),
            photos: vec![None, None, None],
            art: HashMap::new(),
            art_dpi: 0.0,
            pro_art: HashMap::new(),
            pro_mark: HashMap::new(),
            strips: None,
            card_beam: Beam::new(),
            button_beam: Beam::new(),
            text_beam: Beam::new(),
            ticking: false,
        }
    }

    /// Bitmaps made on the WARP device are no good on the hardware one (gfx.rs).
    pub(super) fn device_lost(&mut self) {
        self.art.clear();
        self.pro_art.clear();
        self.pro_mark.clear();
        self.photos = vec![None, None, None];
        self.card_beam.device_lost();
        self.button_beam.device_lost();
        self.text_beam.device_lost();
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
        let k = wallpaper_for(self.flow, n);
        if k != self.wp.0 {
            self.wp_prev = Some(self.wp);
            self.wp = (k, now);
        }
        self.deep.set([if n > 0 { 1.0 } else { 0.0 }], now);
        self.brand.set([if n > 0 { 1.0 } else { 0.0 }], now);
    }

    fn next_label(&self) -> &'static str {
        match (self.page(), self.folders_on) {
            (Page::Hello, _) => "Get started",
            (Page::Opens | Page::Powers, _) => "Continue",
            (Page::Ready, _) => "Start using Looker",
            (Page::ProHello, _) => "See what's new",
            (Page::Folders, false) => "Not now",
            (Page::Folders, true) => "Continue",
            (Page::Home, _) if self.fresh => "Open This PC",
            (Page::Home, _) => "Start using Looker Pro",
        }
    }

    /// Something is moving that wants every frame (a page coming or going, the switch, the closing fade), not just
    /// the ambient 60 a second.
    fn fast(&self) -> bool {
        motion::enabled() && (secs(self.since) < PAGE_MOTION_SECS - 0.3 || secs(self.folders_since) < 1.4 || self.closing.is_some() || self.photos.iter().any(Option::is_none))
    }

    /// Something keeps moving slowly: the photo settling, the strips, the beams, the switch's pulse.
    fn ambient(&self) -> bool {
        if !motion::enabled() {
            return false;
        }
        secs(self.wp.1) < 14.5
            || self.flow == Flow::Pro
            || matches!(self.page(), Page::Opens | Page::Ready)
    }
}

/// The photo behind page `i`: the mockup's (Looker's pages from the first, Pro's from the third).
fn wallpaper_for(flow: Flow, i: usize) -> usize {
    match flow {
        Flow::Free => i % 3,
        Flow::Pro => (i + 2) % 3,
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
        // The mockup's order: Photo (2), (1), (3).
        for (i, bytes) in [P2, P1, P3].into_iter().enumerate() {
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
            self.pro_art.clear();
            self.pro_mark.clear();
        }
    }

    /// One of the icons (`icon_path`), `dips` square, stroked in `colour`.
    fn icon(&mut self, g: &Gfx, name: &str, dips: f32, colour: u32) -> Option<ID2D1Bitmap1> {
        self.check_dpi(g);
        let n = (dips * g.dpi / 96.0).round().max(1.0) as u32;
        let key = format!("i:{name}:{n}:{colour:06X}");
        self.art
            .entry(key)
            .or_insert_with(|| {
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\"><path d=\"{}\" fill=\"none\" stroke=\"#{colour:06X}\" stroke-width=\"1.6\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></svg>",
                    icon_path(name)
                );
                svg_raster(g, &svg, n, n)
            })
            .clone()
    }

    /// The padlock's body (the shackle is `icon("shackle")`, drawn apart so it can open).
    /// In `body`, its keyhole in `hole` (the badge's fill showing through).
    fn lock_body(&mut self, g: &Gfx, dips: f32, body: u32, hole: u32) -> Option<ID2D1Bitmap1> {
        self.check_dpi(g);
        let n = (dips * g.dpi / 96.0).round().max(1.0) as u32;
        self.art
            .entry(format!("lock:{n}:{body:06X}:{hole:06X}"))
            .or_insert_with(|| {
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\"><rect x=\"5\" y=\"11\" width=\"14\" height=\"10\" rx=\"2.2\" fill=\"#{body:06X}\"/><circle cx=\"12\" cy=\"16\" r=\"1.6\" fill=\"#{hole:06X}\"/></svg>"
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

    /// The PRO letters, their ink `h` DIPs tall, and their box in the raster.
    fn pro_letters(&mut self, g: &Gfx, h: f32) -> Option<(ID2D1Bitmap1, [f32; 4])> {
        self.check_dpi(g);
        let n = (h * g.dpi / 96.0).round().max(1.0) as u32;
        self.pro_art.entry(n).or_insert_with(|| landing::pro_letters_sized(g, n, 0.45)).clone()
    }

    /// The Looker Pro wordmark, its ink `h` DIPs tall, with its PRO letters' mask (`landing::pro_wordmark_sized`).
    fn pro_mark(&mut self, g: &Gfx, h: f32) -> Option<landing::ProMark> {
        self.check_dpi(g);
        let n = (h * g.dpi / 96.0).round().max(1.0) as u32;
        self.pro_mark.entry(n).or_insert_with(|| landing::pro_wordmark_sized(g, n, 0.45, TEXT)).clone()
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

/// A keycap: its width for `label`.
fn cap_w(g: &Gfx, label: &str, f: &Option<Format>) -> f32 {
    (width(g, label, f) + 14.0).max(24.0)
}

fn draw_cap(g: &Gfx, x: f32, y: f32, label: &str, f: &Option<Format>, h: f32) -> f32 {
    let w = cap_w(g, label, f);
    let r = rect(x, y, w, h);
    g.fill_round(r, 5.0, rgb(BUTTON));
    g.outline_round(r, 5.0, rgb(LINE), 1.0);
    text(g, label, f, r, TEXT, 1.0, Align::Center);
    w
}

/// A run of caps (and a trailing "+ word" as plain text), `h` tall; its width.
fn caps_w(g: &Gfx, keys: &[&str], f: &Option<Format>, word: &Option<Format>) -> f32 {
    let mut w = 0.0;
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            w += 5.0;
        }
        w += if k.starts_with('+') { width(g, k, word) } else { cap_w(g, k, f) };
    }
    w
}

fn draw_caps(g: &Gfx, x: f32, y: f32, keys: &[&str], f: &Option<Format>, word: &Option<Format>, h: f32) {
    let mut x = x;
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            x += 5.0;
        }
        if k.starts_with('+') {
            let w = width(g, k, word);
            text(g, k, word, rect(x, y, w + 2.0, h), DIM, 1.0, Align::Left);
            x += w;
        } else {
            x += draw_cap(g, x, y, k, f, h);
        }
    }
}

/// A card's surface (`.card`): the shadow, the fill at the glass opacity, the hairline, and the pointer's light over
/// it (`ui::pointer_glow`).
fn card(g: &Gfx, r: D2D_RECT_F, radius: f32, mouse: (f32, f32)) {
    ui::shadow(g, r, radius);
    g.fill_round(r, radius, rgba(CARD, CARD_ALPHA));
    g.outline_round(r, radius, rgb(LINE), 1.0);
    ui::pointer_glow(g, r, radius, mouse, CARD_ICON, 1.0);
}

/// "You're ready"'s card: brighter than the rest, fill and edge, so it reads first.
fn ready_card(g: &Gfx, r: D2D_RECT_F, radius: f32, mouse: (f32, f32)) {
    ui::shadow(g, r, radius);
    g.fill_round(r, radius, rgba(READY_FILL, CARD_ALPHA));
    g.outline_round(r, radius, rgb(READY_LINE), 1.0);
    ui::pointer_glow(g, r, radius, mouse, CARD_ICON, 1.0);
}

/// A ring drawn round to `k` of its turn from the top (the done pages' tick's circle).
fn arc(g: &Gfx, cx: f32, cy: f32, r: f32, k: f32, c: u32, w: f32) {
    if k <= 0.0 {
        return;
    }
    let n = (64.0 * k).ceil().max(2.0) as usize;
    let pts: Vec<(f32, f32)> = (0..=n)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * k * i as f32 / n as f32;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    g.polyline(&pts, rgb(c), w);
}

/// A polyline drawn along to `k` of its length.
fn partial_line(g: &Gfx, pts: &[(f32, f32)], k: f32, c: u32, w: f32) {
    if k <= 0.0 || pts.len() < 2 {
        return;
    }
    let lens: Vec<f32> = pts.windows(2).map(|p| ((p[1].0 - p[0].0).powi(2) + (p[1].1 - p[0].1).powi(2)).sqrt()).collect();
    let mut left = lens.iter().sum::<f32>() * k;
    let mut out = vec![pts[0]];
    for (i, l) in lens.iter().enumerate() {
        if left >= *l {
            out.push(pts[i + 1]);
            left -= l;
        } else {
            let t = left / l;
            out.push((pts[i].0 + (pts[i + 1].0 - pts[i].0) * t, pts[i].1 + (pts[i + 1].1 - pts[i].1) * t));
            break;
        }
    }
    g.polyline(&out, rgb(c), w);
}

/// The done pages' tick: its ring drawing round, then the tick, 64 DIPs square at (x, y).
fn done_ring(g: &Gfx, x: f32, y: f32, since: Option<Instant>) {
    let (a, b) = match since {
        Some(t) => (prog(t, 0.3, 1.0), prog(t, 1.0, 0.6)),
        None => (1.0, 1.0),
    };
    arc(g, x + 32.0, y + 32.0, 29.0, a, OK, 2.5);
    partial_line(g, &[(x + 21.0, y + 33.0), (x + 28.5, y + 40.5), (x + 44.0, y + 25.0)], b, OK, 3.0);
}

/// File Explorer's yellow folder, `s` times its 16 x 13 DIPs, its middle at (cx, cy).
/// `yellow_folder`'s shape in greys (the Pro welcome's switch, off).
fn grey_folder(g: &Gfx, cx: f32, cy: f32, s: f32, a: f32) {
    let (w, h) = (16.0 * s, 13.0 * s);
    let (x, y) = (cx - w / 2.0, cy - h / 2.0);
    g.fill_round(rect(x, y - 2.0 * s, 7.0 * s, 4.0 * s), 2.0 * s, rgba(0x7E8088, a));
    g.fill_gradient_round(rect(x, y, w, h), 2.5 * s, false, &[(0.0, rgba(0xA9ABB2, a)), (1.0, rgba(0x8C8E95, a))]);
}

#[allow(dead_code)]
fn yellow_folder(g: &Gfx, cx: f32, cy: f32, s: f32, a: f32) {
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
        let on = flow == Flow::Pro && real && self.open_folders_on();
        let box_w = unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            (mi.rcMonitor.right - mi.rcMonitor.left) as u32
        };
        self.welcome = Some(Welcome::new(flow, (box_w as f32 * 1.1) as u32, on, real));
        // Once: seen as soon as it shows, so Looker closed half way through doesn't bring it back.
        self.settings.welcome_seen &= !NEXT_FREE;
        self.settings.welcome_seen |=if flow == Flow::Pro { SEEN_FREE | SEEN_PRO } else { SEEN_FREE };
        if std::env::var_os("LOOKER_WELCOME").is_none() {
            settings::save(&self.settings);
        }
        self.menu = None;
        self.invalidate();
    }

    /// The welcome is done: what it showed is marked seen and the window comes out of full screen, then the wave
    /// carries it into Looker from its last button (app/wave.rs), or it fades out.
    fn finish_welcome(&mut self) {
        self.finish_welcome_from(code::NEXT);
    }

    /// `finish_welcome`, the wave leaving from button `from`.
    fn finish_welcome_from(&mut self, from: u8) {
        if self.wave_pending(Then::LeaveWelcome) {
            return;
        }
        let Some(wl) = &mut self.welcome else { return };
        if wl.closing.is_some() {
            return;
        }
        let flow = wl.flow;
        // Free Looker's first look after it is a clean slate: the home page with the file list put
        // away. A file the launch opened stays open.
        if flow != Flow::Pro && self.view_only && self.viewer.current.is_none() && self.settings.explorer_visible {
            self.toggle_explorer();
        }
        self.settings.welcome_seen |= if flow == Flow::Pro { SEEN_FREE | SEEN_PRO } else { SEEN_FREE };
        if !multi::test_run() || std::env::var_os("LOOKER_WELCOME").is_none() {
            settings::save(&self.settings);
        }
        // The button's place is read again from the frame that copies the welcome.
        let hit = Hit::Welcome(from);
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
                if wl.folders_real && self.open_folders_on() != on {
                    self.toggle_open_folders();
                }
            }
            code::SEE_PRO => {
                // (The welcome's wave carries it into Settings; Looker Pro's own doesn't play too.)
                self.finish_welcome_from(code::SEE_PRO);
                self.open_page_at(page::Section::Pro);
            }
            c if c >= code::DOT => {
                wl.go((c - code::DOT) as usize);
            }
            _ => {}
        }
        self.invalidate();
    }

    /// The folder handler's answer while the welcome shows: its own line says so (no toast); a refusal puts the
    /// switch back. True when the welcome took it.
    pub(super) fn welcome_folders_set(&mut self, ok: bool) -> bool {
        let Some(wl) = &mut self.welcome else { return false };
        if !ok {
            wl.folders_on = false;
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
                    VK_ESCAPE if last => self.finish_welcome(),
                    VK_ESCAPE => self.welcome_act(code::SKIP),
                    VK_SPACE if self.welcome.as_ref().is_some_and(|w| w.page() == Page::Folders) => self.welcome_act(code::TOGGLE),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYUP | WM_CHAR | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_CONTEXTMENU => Some(LRESULT(0)),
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
        crate::motion::refresh();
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

    /// The top row (the brand) and the bar (count, dots, Back and the page's button).
    fn welcome_chrome(&mut self, g: &Gfx, wl: &mut Welcome, w: f32, h: f32, live: bool) {
        let now = Instant::now();
        // In the window's title row (it isn't full screen): Windows' buttons at the right, the
        // brand in the row beside them.
        let row = TITLE_H / 2.0;
        self.draw_captions(g, TEXT, DIM, 0xFFFFFF);
        // The brand, from the second page.
        let b = wl.brand.value(now)[0];
        if b > 0.0 {
            let prev = push_el(g, b, -6.0 * (1.0 - b));
            let mut x = 16.0;
            if let Some(m) = wl.mark(g, 13.0, TEXT, 0) {
                let (mw, _) = raster_size(g, &m);
                blit(g, &m, g.snap(x), g.snap(row - 6.5), 1.0);
                x += mw + 9.0;
            }
            if let Some(wm) = wl.wordmark(g, 11.0) {
                let (ww, _) = raster_size(g, &wm);
                blit(g, &wm, g.snap(x), g.snap(row - 5.5), 1.0);
                x += ww + 9.0;
            }
            if wl.flow == Flow::Pro {
                let f = font(g, 600, 10.0, 0.0);
                let tw = width(g, "PRO", &f) + 12.0;
                let r = rect(g.snap(x), g.snap(row - 9.0), tw, 18.0);
                g.fill_round(r, 5.0, rgb(SELECTED));
                g.outline_round(r, 5.0, rgb(ACCENT), 1.0);
                text(g, "PRO", &f, r, TEXT, 1.0, Align::Center);
            }
            pop_el(g, prev);
        }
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
        let mut x = (w - total) / 2.0;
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
        let bf = font(g, 500, 14.0, 0.0);
        let label = wl.next_label();
        let nw = width(g, label, &bf) + 32.0;
        let nr = rect(g.snap(w - 28.0 - nw), g.snap(cy - 18.0), nw, 36.0);
        let id = Hit::Welcome(code::NEXT);
        if live {
            self.hits.add(id, nr);
        }
        let st = self.state(id, live);
        let asking = wl.page() == Page::Folders && !wl.folders_on;
        if asking {
            g.fill_round(nr, 5.0, theme::mix(BUTTON, HOVER, st.hover));
            g.outline_round(nr, 5.0, theme::mix(LINE, ACCENT_LINE, st.hover), 1.0);
        } else {
            g.fill_round(nr, 5.0, rgb(ACCENT));
        }
        // Not "Not now": the beam is for going on.
        if wl.flow == Flow::Pro && !asking {
            wl.button_beam.draw(g, nr, 5.0, true);
        }
        let fg = if asking { TEXT } else { 0xFFFFFF };
        text(g, label, &bf, nr, fg, 1.0, Align::Center);
        if wl.at > 0 {
            let bw = width(g, "Back", &bf) + 32.0;
            let br = rect(g.snap(nr.left - 10.0 - bw), nr.top, bw, 36.0);
            let id = Hit::Welcome(code::BACK);
            if live {
                self.hits.add(id, br);
            }
            let st = self.state(id, live);
            if st.hover > 0.0 {
                g.fill_round(br, 5.0, rgba(WASH, 0.12 * st.hover));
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
            Page::Hello | Page::ProHello => 720.0,
            Page::Opens | Page::Powers => 1100.0,
            Page::Ready | Page::Home => 980.0,
            Page::Folders => 780.0,
        });
        let natural = self.welcome_layout(g, wl, page, cw, w, 0.0, None, false, None);
        let room = (h - SAFE_TOP - SAFE_BOTTOM).max(100.0);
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
            Page::Hello | Page::ProHello => self.welcome_hero(g, wl, page == Page::ProHello, x0, cw, w, y0, since, draw),
            Page::Opens | Page::Powers => self.welcome_bento(g, wl, page == Page::Powers, x0, cw, y0, since, draw),
            Page::Ready => self.welcome_ready(g, wl, x0, cw, y0, since, draw, place),
            Page::Folders => self.welcome_folders(g, wl, x0, cw, y0, since, draw, place),
            Page::Home => self.welcome_home(g, wl, x0, cw, y0, since, draw),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_hero(&mut self, g: &Gfx, wl: &mut Welcome, pro: bool, x0: f32, cw: f32, w: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let h1 = font(g, 600, clampf(30.0, w * 0.046, 54.0), 1.08);
        let lede = font(g, 400, clampf(15.0, w * 0.015, 17.5), 1.55);
        let title = if pro { "Looker Pro is on." } else { "Looker opens nearly every file you have." };
        let body = if pro {
            "Looker now opens your folders as well as your files. Its explorer windows are as quick as the viewer, show the same preview and give you tabs and panes to work in."
        } else {
            "It's a viewer for Windows\u{A0}11. Photos, videos, music, documents, 3D models and archives open as soon as you double-click them, with their colours shown accurately."
        };
        let lede_w = cw.min(560.0);
        // Two lines of about the same length when it doesn't fit on one ("files." alone on the
        // second read badly).
        let balanced;
        let title = if height(g, title, &h1, cw) > height(g, "Looker", &h1, cw) * 1.5 {
            balanced = balance_lines(title);
            balanced.as_str()
        } else {
            title
        };
        let th = height(g, title, &h1, cw);
        let bh = height(g, body, &lede, lede_w);
        let (logo_w, logo_h) = (112.0, 65.0);
        let (wm_h, wm_gap) = (43.0, if pro { 32.0 } else { 42.0 });
        let pro_h = if pro { 86.0 } else { 0.0 };
        let total = logo_h + 24.0 + wm_h + wm_gap + pro_h + th + 16.0 + bh;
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
        y += logo_h + 24.0;
        // The wordmark wipes in from the left.
        if let Some(wm) = wl.wordmark(g, wm_h) {
            let t = since.map_or(1.0, |s| prog(s, 0.75, 1.1));
            let (ww, _) = raster_size(g, &wm);
            let x = g.snap(cx - ww / 2.0);
            g.push_clip(rect(x, y - 2.0, ww * t, wm_h + 4.0));
            blit(g, &wm, x, g.snap(y), 0.4 + 0.6 * t);
            g.pop_clip();
        }
        y += wm_h + wm_gap;
        if pro {
            // PRO, lit by the beam (Settings > Looker Pro's light), coming in from a little smaller.
            let ink = 58.0;
            if let Some((mask, share)) = wl.pro_letters(g, ink) {
                let t = since.map_or(1.0, |s| prog(s, 0.7, 1.2));
                let (mw, mh) = raster_size(g, &mask);
                let r = rect(g.snap(cx - mw / 2.0), g.snap(y + (pro_h - 26.0 - mh * (share[3] - share[1])) / 2.0 - mh * share[1]), mw, mh);
                let ccy = (r.top + r.bottom) / 2.0;
                g.push_fade(t, 0.86 + 0.14 * t, cx, ccy);
                wl.text_beam.text_glow(g, r, &mask, share, true);
                g.draw_bitmap(&mask, r, 1.0);
                wl.text_beam.text_light(g, r, &mask, share, true);
                g.pop_fade();
            }
            y += pro_h;
        }
        let (ra, rdy) = rise(since, if pro { 1.5 } else { 1.25 });
        let prev = push_el(g, ra, rdy);
        text(g, title, &h1, rect(x0, y, cw, th + 4.0), TEXT, 1.0, Align::Center);
        pop_el(g, prev);
        y += th + 16.0;
        let (ra, rdy) = rise(since, if pro { 1.65 } else { 1.4 });
        let prev = push_el(g, ra, rdy);
        text(g, body, &lede, rect(cx - lede_w / 2.0, y, lede_w, bh + 4.0), LABEL, 1.0, Align::Center);
        pop_el(g, prev);
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_bento(&mut self, g: &Gfx, wl: &mut Welcome, pro: bool, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let h2 = font(g, 600, clampf(26.0, cw * 0.036, 40.0), 1.12);
        let sub = font(g, 400, 15.0, 1.55);
        let h3 = font(g, 600, 15.0, 1.3);
        let p = font(g, 400, 13.5, 1.5);
        let chip_f = font(g, 600, 10.5, 0.0);
        let (title, line) = if pro {
            ("Here's what Looker Pro adds.", "All of it is already switched on.")
        } else {
            // No line under the title.
            ("Here's what Looker can do.", "")
        };
        let th = height(g, title, &h2, cw);
        let lw = cw.min(560.0);
        // An empty line takes no room, nor the gap above it.
        let lh = if line.is_empty() { -8.0 } else { height(g, line, &sub, lw) };
        let cols = if cw >= 900.0 { 4 } else { 2 };
        let gap = 14.0;
        let card_w = ((cw - gap * (cols - 1) as f32) / cols as f32).floor();
        let cards: &[Card] = if pro { &PRO_CARDS } else { &FREE_CARDS };
        const CHIP_H: f32 = 22.0;
        let inner = card_w - 40.0;
        let card_h = cards
            .iter()
            .map(|c| 20.0 + 33.0 + 14.0 + height(g, c.title, &h3, inner) + 4.0 + height(g, c.body, &p, inner) + if c.strip.is_some() || !c.chips.is_empty() { 12.0 + CHIP_H } else { 0.0 } + 18.0)
            .fold(0.0, f32::max)
            .ceil();
        let rows = cards.len().div_ceil(cols);
        let grid_h = rows as f32 * card_h + (rows - 1) as f32 * gap;
        let total = th + 8.0 + lh + 24.0 + grid_h;
        if !draw {
            return total;
        }
        if wl.strips.is_none() {
            wl.strips = Some(make_strips(g, &chip_f));
        }
        let mut y = y0;
        let (ra, rdy) = rise(since, 0.16);
        let prev = push_el(g, ra, rdy);
        text(g, title, &h2, rect(x0, y, cw, th + 4.0), TEXT, 1.0, Align::Left);
        pop_el(g, prev);
        y += th + 8.0;
        if !line.is_empty() {
            let (ra, rdy) = rise(since, 0.22);
            let prev = push_el(g, ra, rdy);
            text(g, line, &sub, rect(x0, y, lw, lh + 4.0), LABEL, 1.0, Align::Left);
            pop_el(g, prev);
        }
        y += lh + 24.0;
        for (i, c) in cards.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let r = rect(x0 + col as f32 * (card_w + gap), y + row as f32 * (card_h + gap), card_w, card_h);
            let (ca, cdy) = match since {
                Some(t) => {
                    let k = prog(t, i as f32 * 0.055 + 0.18, 0.8);
                    (k, 16.0 * (1.0 - k))
                }
                None => (1.0, 0.0),
            };
            if ca <= 0.0 {
                continue;
            }
            let prev = push_el(g, ca, cdy);
            card(g, r, 10.0, self.mouse);
            let ic = rect(r.left + 20.0, r.top + 20.0, 33.0, 33.0);
            // The padlock opening, a ring popping off it as it does (Looker Pro's page).
            let (open, pop) = match since {
                // Slower again (2026-11-22; 0.075 s apart, 0.7 s each on 2026-11-21): further apart, each lock
                // taking longer to open. The last card's pop still ends inside the page's `PAGE_MOTION_SECS` of
                // motion (`since`), the grid being 8 at most: 7 x 0.12 + 0.85 + 1.2 = 2.89 s.
                Some(t) if pro => {
                    let at = i as f32 * 0.12 + 0.85;
                    (prog(t, at, 0.8), prog(t, at, 1.2))
                }
                _ => (1.0, 1.0),
            };
            // Its words dimmed until it unlocks (2026-11-21; 0.4 at first, a bit dimmer since).
            let words = 0.28 + 0.72 * open;
            if pro {
                if pop < 1.0 {
                    // Larger than it was (10 DIPs out), so the pop reads.
                    let e = motion::ease_out(pop);
                    let spread = 22.0 * e;
                    g.outline_round(ui::grow(ic, spread / 2.0), 7.0 + spread / 2.0, rgba(SIGNAL, 0.7 * (1.0 - pop)), (spread * 0.55).max(0.01));
                }
                // Grey while locked, taking the accent's tint as it opens: the blue drawn over the
                // grey by how open it is.
                g.fill_round(ic, 7.0, theme::mix(TILE, ACCENT_FILL, open));
                let lift = 2.6 * 21.0 / 24.0 * (1.0 - open);
                for (body, hole, a) in [(DIM, TILE, 1.0), (CARD_ICON, ACCENT_FILL, open)] {
                    if a <= 0.0 {
                        continue;
                    }
                    if let Some(b) = wl.lock_body(g, 21.0, body, hole) {
                        blit(g, &b, g.snap(ic.left + 6.0), g.snap(ic.top + 6.0), a);
                    }
                    if let Some(s) = wl.icon(g, "shackle", 21.0, body) {
                        blit(g, &s, g.snap(ic.left + 6.0), ic.top + 6.0 + lift, a);
                    }
                }
            } else {
                g.fill_round(ic, 7.0, rgb(ACCENT_FILL));
                if let Some(b) = wl.icon(g, c.icon, 21.0, CARD_ICON) {
                    blit(g, &b, g.snap(ic.left + 6.0), g.snap(ic.top + 6.0), 1.0);
                }
            }
            let mut ty = r.top + 20.0 + 33.0 + 14.0;
            let hh = height(g, c.title, &h3, inner);
            text(g, c.title, &h3, rect(r.left + 20.0, ty, inner, hh + 4.0), TEXT, words, Align::Left);
            ty += hh + 4.0;
            let ph = height(g, c.body, &p, inner);
            text(g, c.body, &p, rect(r.left + 20.0, ty, inner, ph + 4.0), LABEL, words, Align::Left);
            ty += ph + 12.0;
            // The badges dimmed with the words until the card unlocks.
            g.push_fade(words, 1.0, 0.0, 0.0);
            if let Some(k) = c.strip {
                let band = rect(r.left + STRIP_INSET, ty, card_w - 2.0 * STRIP_INSET, CHIP_H);
                let strips = wl.strips.as_ref().unwrap();
                draw_strip(g, &strips[k], &chip_f, band, secs(wl.born));
            } else if !c.chips.is_empty() {
                let mut x = r.left + 20.0;
                for chip in c.chips {
                    let cw = width(g, chip, &chip_f) + 14.0;
                    draw_chip(g, chip, &chip_f, rect(x, ty, cw, CHIP_H));
                    x += cw + 6.0;
                }
            }
            g.pop_fade();
            pop_el(g, prev);
        }
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_ready(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool, place: Option<(Place, bool)>) -> f32 {
        let two = cw >= 900.0;
        let gap = 44.0;
        let (lw, rw) = if two { (((cw - gap) * 1.1 / 2.1).floor(), ((cw - gap) / 2.1).floor()) } else { (cw, cw.min(520.0)) };
        let h2 = font(g, 600, clampf(30.0, cw * 0.047, 46.0), 1.12);
        let lede = font(g, 400, 15.0, 1.55);
        let key_f = font(g, 600, 11.5, 0.0);
        let row_f = font(g, 400, 13.0, 0.0);
        let head = "You're ready.";
        let body = "Open a file from anywhere in Windows, or drop one onto this window. Here are a few keys you'll use every day.";
        // "You're ready" in a card of its own beside the Looker Pro card, `PAD` inside, as that one.
        const PAD: f32 = 26.0;
        let lin = lw - 2.0 * PAD;
        let lede_w = lin.min(430.0);
        let hh = height(g, head, &h2, lin);
        let bh = height(g, body, &lede, lede_w);
        let keys_h = KEYS.len() as f32 * 24.0 + (KEYS.len() - 1) as f32 * 10.0;
        let left_h = 64.0 + 22.0 + hh + 8.0 + bh + 26.0 + keys_h;
        // The card: PRO, a title, a line, the list, the button, the small print.
        let h3 = font(g, 600, 17.0, 1.3);
        let p = font(g, 400, 13.5, 1.5);
        let small = font(g, 400, 12.0, 1.4);
        let btn_f = font(g, 500, 14.0, 0.0);
        let inner = rw - 52.0;
        let t1 = "Want Looker to replace File Explorer?";
        let t2 = "Looker Pro turns it into a full file manager, with the same speed and the same preview.";
        let t3 = "You pay once, from Settings > Looker Pro whenever you like.";
        let (h3h, ph, sh) = (height(g, t1, &h3, inner), height(g, t2, &p, inner), height(g, t3, &small, inner));
        let items: Vec<f32> = UPSELL.iter().map(|s| height(g, s, &p, inner - 26.0)).collect();
        let list_h = items.iter().sum::<f32>() + 9.0 * (items.len() - 1) as f32;
        let pro_block = 40.0;
        let card_h = 26.0 + pro_block + h3h + 6.0 + ph + 16.0 + list_h + 20.0 + 36.0 + 12.0 + sh + 26.0;
        let left_card = left_h + 2.0 * PAD;
        // Side by side, the two cards are as tall as each other.
        let (left_card, card_h) = if two { (left_card.max(card_h), left_card.max(card_h)) } else { (left_card, card_h) };
        let total = if two { card_h } else { left_card + gap + card_h };
        if !draw {
            return total;
        }
        let (ly, ry, rx) = if two { (y0, y0, x0 + lw + gap) } else { (y0, y0 + left_card + gap, x0) };
        let (ra, rdy) = rise(since, 0.15);
        let prev = push_el(g, ra, rdy);
        ready_card(g, rect(x0, ly, lw, left_card), 10.0, self.mouse);
        pop_el(g, prev);
        let (x0, lw) = (x0 + PAD, lin);
        let mut y = ly + PAD;
        done_ring(g, x0, y, since);
        y += 64.0 + 22.0;
        let (ra, rdy) = rise(since, 0.3);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y, lw, hh + 4.0), TEXT, 1.0, Align::Left);
        pop_el(g, prev);
        y += hh + 8.0;
        let (ra, rdy) = rise(since, 0.4);
        let prev = push_el(g, ra, rdy);
        text(g, body, &lede, rect(x0, y, lede_w, bh + 4.0), LABEL, 1.0, Align::Left);
        pop_el(g, prev);
        y += bh + 26.0;
        let (ra, rdy) = rise(since, 0.52);
        let prev = push_el(g, ra, rdy);
        let caps_col = KEYS.iter().map(|(k, _)| caps_w(g, k, &key_f, &row_f)).fold(0.0, f32::max);
        for (keys, what) in KEYS {
            draw_caps(g, x0, y, keys, &key_f, &row_f, 24.0);
            text(g, what, &row_f, rect(x0 + caps_col + 16.0, y, lw - caps_col - 16.0, 24.0), LABEL, 1.0, Align::Left);
            y += 34.0;
        }
        pop_el(g, prev);

        // The Looker Pro card, its edge lit by the beam.
        let (ra, rdy) = rise(since, 0.65);
        let prev = push_el(g, ra, rdy);
        let cr = rect(rx, ry, rw, card_h);
        card(g, cr, 10.0, self.mouse);
        wl.card_beam.draw(g, cr, 10.0, true);
        let (x, mut y) = (rx + 26.0, ry + 26.0);
        // The Looker Pro wordmark (it was PRO alone), its PRO lit by the beam as in Settings.
        const MARK_H: f32 = 24.0;
        if let Some((bmp, mask, share, ink)) = wl.pro_mark(g, MARK_H) {
            let (mw, mh) = raster_size(g, &bmp);
            let r = rect(g.snap(x - mw * ink[0]), g.snap(y + (pro_block - 8.0 - MARK_H) / 2.0 - mh * ink[1]), mw, mh);
            wl.text_beam.text_glow(g, r, &mask, share, true);
            g.draw_bitmap(&bmp, r, 1.0);
            wl.text_beam.text_light(g, r, &mask, share, true);
        }
        y += pro_block;
        text(g, t1, &h3, rect(x, y, inner, h3h + 4.0), TEXT, 1.0, Align::Left);
        y += h3h + 6.0;
        text(g, t2, &p, rect(x, y, inner, ph + 4.0), LABEL, 1.0, Align::Left);
        y += ph + 16.0;
        for (s, ih) in UPSELL.iter().zip(&items) {
            if let Some(c) = wl.icon(g, "check", 16.0, SIGNAL) {
                blit(g, &c, g.snap(x), g.snap(y + 2.0), 1.0);
            }
            text(g, s, &p, rect(x + 26.0, y, inner - 26.0, ih + 4.0), LABEL, 1.0, Align::Left);
            y += ih + 9.0;
        }
        y += 20.0 - 9.0;
        let label = "See Looker Pro";
        let bw = width(g, label, &btn_f) + 32.0;
        let br = rect(g.snap(x), g.snap(y), bw, 36.0);
        let id = Hit::Welcome(code::SEE_PRO);
        let live = place.is_some_and(|(_, l)| l) && ra >= 1.0;
        if let Some((pl, true)) = place {
            if live {
                self.hits.add(id, pl.map(br));
            }
        }
        let st = self.state(id, live);
        g.fill_round(br, 5.0, theme::mix(BUTTON, HOVER, st.hover));
        g.outline_round(br, 5.0, theme::mix(LINE, ACCENT_LINE, st.hover), 1.0);
        wl.button_beam.draw(g, br, 5.0, true);
        text(g, label, &btn_f, br, TEXT, 1.0, Align::Center);
        y += 36.0 + 12.0;
        text(g, t3, &small, rect(x, y, inner, sh + 4.0), DIM, 1.0, Align::Left);
        pop_el(g, prev);
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_folders(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool, place: Option<(Place, bool)>) -> f32 {
        let h2 = font(g, 600, clampf(28.0, cw * 0.054, 42.0), 1.12);
        let sub = font(g, 400, 15.0, 1.55);
        let t_f = font(g, 600, 16.0, 1.3);
        let d_f = font(g, 400, 13.0, 1.45);
        let st_f = font(g, 400, 13.0, 0.0);
        let h4 = font(g, 600, 13.5, 1.3);
        let p = font(g, 400, 12.5, 1.45);
        let dest_f = font(g, 400, 12.0, 0.0);
        let head = "Make Looker your File Explorer?";
        let line = "Folders, drives and Win+E open here instead, with your tabs, panes and preview. File Explorer is still there whenever you want it.";
        let lw = cw.min(540.0);
        let hh = height(g, head, &h2, cw);
        let lh = height(g, line, &sub, lw);
        let tw = cw.min(580.0);
        let t_inner = tw - 40.0 - 46.0 - 16.0 - 16.0 - 48.0;
        let tt = "Open folders in Looker";
        let td = "You can change this any time in Settings > Explorer.";
        let toggle_h = 18.0 + (height(g, tt, &t_f, t_inner) + 3.0 + height(g, td, &d_f, t_inner)).max(46.0) + 18.0;
        let three = cw >= 760.0;
        let cg = 12.0;
        let ccw = if three { ((cw - 2.0 * cg) / 3.0).floor() } else { cw };
        let inner = ccw - 32.0;
        let card_h = CHANGES.iter().map(|(t, d, _, _)| 16.0 + height(g, t, &h4, inner) + 4.0 + height(g, d, &p, inner) + 10.0 + 24.0 + 14.0).fold(0.0, f32::max);
        let grid_h = if three { card_h } else { 3.0 * card_h + 2.0 * cg };
        let total = hh + 8.0 + lh + 30.0 + toggle_h + 14.0 + 22.0 + 30.0 + grid_h;
        if !draw {
            return total;
        }
        let cx = x0 + cw / 2.0;
        let mut y = y0;
        let (ra, rdy) = rise(since, 0.25);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y, cw, hh + 4.0), TEXT, 1.0, Align::Center);
        pop_el(g, prev);
        y += hh + 8.0;
        let (ra, rdy) = rise(since, 0.33);
        let prev = push_el(g, ra, rdy);
        text(g, line, &sub, rect(cx - lw / 2.0, y, lw, lh + 4.0), LABEL, 1.0, Align::Center);
        pop_el(g, prev);
        y += lh + 30.0;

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
        y += toggle_h + 14.0;

        // Switched on, what it means (the line keeps its room off, empty: 2026-11-21 dropped "Off for now").
        let (ra, rdy) = rise(since, 0.48);
        let prev = push_el(g, ra, rdy);
        let yes_t = "Done. Press Win+E to try it.";
        if on > 0.0 {
            let ww = width(g, yes_t, &st_f);
            let yy = y + 6.0 * (1.0 - on);
            let x = g.snap(cx - (ww + 23.0) / 2.0);
            if let Some(c) = wl.icon(g, "check", 16.0, OK) {
                blit(g, &c, x, g.snap(yy + 3.0), on);
            }
            text(g, yes_t, &st_f, rect(x + 23.0, yy, ww + 4.0, 22.0), OK, on, Align::Left);
        }
        pop_el(g, prev);
        y += 22.0 + 30.0;

        // The three places it changes, each one's "File Explorer" flipping to Looker. Hidden until the switch is
        // on: they rise in one after another as it turns on (their room kept, so nothing above
        // moves), and fade out together as it turns off.
        for (i, (t, d, opens, to)) in CHANGES.iter().enumerate() {
            let (cx0, cy0) = if three { (x0 + i as f32 * (ccw + cg), y) } else { (x0, y + i as f32 * (card_h + cg)) };
            let r = rect(cx0, cy0, ccw, card_h);
            let (ca, cdy) = match since {
                Some(s) => {
                    let k = prog(s, i as f32 * 0.07 + 0.45, 0.8);
                    (k, 16.0 * (1.0 - k))
                }
                None => (1.0, 0.0),
            };
            let shown = if wl.folders_on { prog(wl.folders_since, 0.15 + i as f32 * 0.08, 0.6) } else { 1.0 - prog(wl.folders_since, 0.0, 0.3) };
            let (ca, cdy) = (ca * shown, cdy + 16.0 * (1.0 - shown));
            if ca <= 0.0 {
                continue;
            }
            let prev = push_el(g, ca, cdy);
            card(g, r, 10.0, self.mouse);
            let mut ty = r.top + 16.0;
            let hh = height(g, t, &h4, inner);
            text(g, t, &h4, rect(r.left + 16.0, ty, inner, hh + 4.0), TEXT, 1.0, Align::Left);
            ty += hh + 4.0;
            let ph = height(g, d, &p, inner);
            text(g, d, &p, rect(r.left + 16.0, ty, inner, ph + 4.0), LABEL, 1.0, Align::Left);
            let dy = r.bottom - 14.0 - 24.0;
            let ow = width(g, opens, &dest_f);
            text(g, opens, &dest_f, rect(r.left + 16.0, dy, ow + 4.0, 24.0), DIM, 1.0, Align::Left);
            // The flip once the card is up.
            let fl = if wl.folders_on { prog(wl.folders_since, 0.55 + i as f32 * 0.09, 0.6) } else { 1.0 - prog(wl.folders_since, i as f32 * 0.09, 0.6) };
            let px = r.left + 16.0 + ow + 8.0;
            let pill = |g: &Gfx, wl: &mut Welcome, looker: bool, sy: f32| {
                let label = if looker { *to } else { "File Explorer" };
                let lw = width(g, label, &dest_f);
                let iw = if looker { 17.0 } else { 13.0 };
                let pr = rect(px, dy, 9.0 + iw + 6.0 + lw + 9.0, 24.0);
                let prev = xf(g);
                set_xf(g, &(Matrix3x2::scale_around(1.0, sy.max(0.001), Vector2 { X: px, Y: dy + 12.0 }) * prev));
                if looker {
                    g.fill_round(pr, 5.0, rgb(OK_FILL));
                    g.outline_round(pr, 5.0, rgb(OK_LINE), 1.0);
                    if let Some(m) = wl.mark(g, 10.0, OK, 0) {
                        blit(g, &m, g.snap(px + 9.0), g.snap(dy + 7.0), 1.0);
                    }
                    text(g, label, &dest_f, rect(px + 9.0 + iw + 6.0, dy, lw + 4.0, 24.0), TEXT, 1.0, Align::Left);
                } else {
                    g.fill_round(pr, 5.0, rgb(BUTTON));
                    g.outline_round(pr, 5.0, rgb(LINE), 1.0);
                    if let Some(f) = wl.icon(g, "folder", 13.0, LABEL) {
                        blit(g, &f, g.snap(px + 9.0), g.snap(dy + 5.5), 1.0);
                    }
                    text(g, label, &dest_f, rect(px + 9.0 + iw + 6.0, dy, lw + 4.0, 24.0), LABEL, 1.0, Align::Left);
                }
                set_xf(g, &prev);
            };
            if fl < 0.5 {
                pill(g, wl, false, 1.0 - 2.0 * fl);
            } else {
                pill(g, wl, true, 2.0 * fl - 1.0);
            }
            pop_el(g, prev);
        }
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_home(&mut self, g: &Gfx, wl: &mut Welcome, x0: f32, cw: f32, y0: f32, since: Option<Instant>, draw: bool) -> f32 {
        let two = cw >= 900.0;
        let gap = 44.0;
        let (lw, rw) = if two { (((cw - gap) * 1.1 / 2.1).floor(), ((cw - gap) / 2.1).floor()) } else { (cw, cw.min(520.0)) };
        let h2 = font(g, 600, clampf(30.0, cw * 0.047, 46.0), 1.12);
        let lede = font(g, 400, 15.0, 1.55);
        let li = font(g, 400, 14.0, 1.45);
        let li_b = font(g, 600, 14.0, 1.45);
        let h4 = font(g, 600, 14.0, 0.0);
        let sp = font(g, 400, 12.5, 0.0);
        let key_f = font(g, 600, 11.5, 0.0);
        let head = "You're ready.";
        let body = if wl.fresh {
            "Looker opens with This PC beside your Desktop, so you can start moving things straight away."
        } else {
            "Your explorer windows are set up, so you can start moving things straight away."
        };
        let checks: [(bool, &str, &str); 3] = [
            (true, "Looker Pro is active", " on this PC"),
            (true, "Search index", " builds in the background, at low priority"),
            if wl.folders_on {
                (true, "Folders and Win+E", " open in Looker")
            } else {
                (false, "Folders and Win+E", " still open File Explorer. Turn on Open folders in Looker in Settings > Explorer whenever you like")
            },
        ];
        // In a card of its own, `PAD` inside, as Looker's "You're ready".
        const PAD: f32 = 26.0;
        let lin = lw - 2.0 * PAD;
        let lede_w = lin.min(430.0);
        let hh = height(g, head, &h2, lin);
        let bh = height(g, body, &lede, lede_w);
        let cl_w = lin - 28.0;
        let lines: Vec<f32> = checks.iter().map(|(_, b, r)| height(g, &format!("{b}{r}"), &li_b, cl_w)).collect();
        let checks_h = lines.iter().sum::<f32>() + 10.0 * (lines.len() - 1) as f32;
        let left_h = 64.0 + 22.0 + hh + 8.0 + bh + 26.0 + checks_h + 2.0 * PAD;
        const SC_H: f32 = 63.0;
        let right_h = SHORTCUTS.len() as f32 * SC_H + (SHORTCUTS.len() - 1) as f32 * 10.0;
        let total = if two { left_h.max(right_h) } else { left_h + gap + right_h };
        if !draw {
            return total;
        }
        let (ly, ry, rx) = if two { (y0 + (total - left_h) / 2.0, y0 + (total - right_h) / 2.0, x0 + lw + gap) } else { (y0, y0 + left_h + gap, x0) };
        let (ra, rdy) = rise(since, 0.15);
        let prev = push_el(g, ra, rdy);
        ready_card(g, rect(x0, ly, lw, left_h), 10.0, self.mouse);
        pop_el(g, prev);
        let (x0, lw) = (x0 + PAD, lin);
        let mut y = ly + PAD;
        done_ring(g, x0, y, since);
        y += 64.0 + 22.0;
        let (ra, rdy) = rise(since, 0.3);
        let prev = push_el(g, ra, rdy);
        text(g, head, &h2, rect(x0, y, lw, hh + 4.0), TEXT, 1.0, Align::Left);
        pop_el(g, prev);
        y += hh + 8.0;
        let (ra, rdy) = rise(since, 0.4);
        let prev = push_el(g, ra, rdy);
        text(g, body, &lede, rect(x0, y, lede_w, bh + 4.0), LABEL, 1.0, Align::Left);
        pop_el(g, prev);
        y += bh + 26.0;
        let (ra, rdy) = rise(since, 0.52);
        let prev = push_el(g, ra, rdy);
        for ((yes, bold, rest), lh) in checks.iter().zip(&lines) {
            if let Some(ic) = wl.icon(g, if *yes { "yes" } else { "no" }, 18.0, if *yes { OK } else { DIM }) {
                blit(g, &ic, g.snap(x0), g.snap(y + 1.0), 1.0);
            }
            rich_line(g, bold, rest, &li_b, &li, rect(x0 + 28.0, y, cl_w, lh + 4.0));
            y += lh + 10.0;
        }
        pop_el(g, prev);
        // The shortcuts, each a card.
        for (i, (icon, title, line, keys)) in SHORTCUTS.iter().enumerate() {
            let r = rect(rx, ry + i as f32 * (SC_H + 10.0), rw, SC_H);
            let (ca, cdy) = match since {
                Some(s) => {
                    let k = prog(s, i as f32 * 0.08 + 0.4, 0.8);
                    (k, 16.0 * (1.0 - k))
                }
                None => (1.0, 0.0),
            };
            if ca <= 0.0 {
                continue;
            }
            let prev = push_el(g, ca, cdy);
            card(g, r, 10.0, self.mouse);
            let ic = rect(r.left + 16.0, g.snap(r.top + 15.0), 33.0, 33.0);
            g.fill_round(ic, 7.0, rgb(ACCENT_FILL));
            if let Some(b) = wl.icon(g, icon, 18.0, SIGNAL) {
                blit(g, &b, g.snap(ic.left + 7.5), g.snap(ic.top + 7.5), 1.0);
            }
            let kw = caps_w(g, keys, &key_f, &sp);
            let tx = ic.right + 14.0;
            let tw = (r.right - 16.0 - kw - 12.0 - tx).max(40.0);
            text(g, title, &h4, rect(tx, r.top + 13.0, tw, 20.0), TEXT, 1.0, Align::Left);
            text(g, line, &sp, rect(tx, r.top + 33.0, tw, 18.0), LABEL, 1.0, Align::Left);
            draw_caps(g, r.right - 16.0 - kw, g.snap(r.top + (SC_H - 24.0) / 2.0), keys, &key_f, &sp, 24.0);
            pop_el(g, prev);
        }
        total
    }
}

/// The photo behind the page (crossfading from the one before, each settling from 108 % over 14 s), a step darker
/// past the first page, under the scrim that keeps the words readable.
/// How much of the page's colour lies over the photo on every page after the first.
const DEEP_DIM: f32 = 0.6;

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
    use windows::Win32::Graphics::Direct2D::{D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, ID2D1RenderTarget};
    unsafe {
        let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgba(BG, 0.42) }, D2D1_GRADIENT_STOP { position: 0.7, color: rgba(BG, 0.22) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgba(BG, 0.22) }];
        let rt: &ID2D1RenderTarget = &g.dev.dc;
        let Ok(coll) = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else { return };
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

/// The strips' badges: every extension Looker opens of a kind, upper case, in format.rs's order.
fn make_strips(g: &Gfx, f: &Option<Format>) -> [Vec<(Vec<u16>, f32)>; 2] {
    use crate::format::{Format as F, from_extension, is_photo};
    let mut photos = Vec::new();
    let mut media = Vec::new();
    for e in crate::format::EXTENSIONS {
        let kind = from_extension(Some(e));
        let label = e.to_ascii_uppercase();
        let item = || (wide(&label), width(g, &label, f) + 14.0);
        if matches!(kind, F::Video | F::Audio) {
            media.push(item());
        } else if is_photo(kind) && kind != F::Unknown {
            photos.push(item());
        }
    }
    [photos, media]
}

fn draw_chip(g: &Gfx, label: &str, f: &Option<Format>, r: D2D_RECT_F) {
    g.fill_round(r, 5.0, rgb(BUTTON));
    g.outline_round(r, 5.0, rgb(LINE), 1.0);
    text(g, label, f, r, LABEL, 1.0, Align::Center);
}

/// `s` broken at the space nearest its middle, so its two lines are about as long as each other.
fn balance_lines(s: &str) -> String {
    let mid = s.chars().count() / 2;
    let best = s.char_indices().filter(|(_, c)| *c == ' ').min_by_key(|(i, _)| s[..*i].chars().count().abs_diff(mid));
    match best {
        Some((i, _)) => format!("{}\n{}", &s[..i], &s[i + 1..]),
        None => s.to_string(),
    }
}

/// A strip of badges sliding left for ever, 30 DIPs a second, faded at the card's edges.
fn draw_strip(g: &Gfx, items: &[(Vec<u16>, f32)], f: &Option<Format>, band: D2D_RECT_F, t: f32) {
    const GAP: f32 = 6.0;
    let Some(fmt) = f else { return };
    let loop_w: f32 = items.iter().map(|(_, w)| w + GAP).sum();
    if loop_w <= 0.0 {
        return;
    }
    let off = (t * 30.0) % loop_w;
    g.push_hfade_layer(band, 28.0, 1.0, 1.0);
    g.push_clip(band);
    let mut x = band.left - off;
    let mut i = 0;
    while x < band.right {
        let (label, w) = &items[i % items.len()];
        if x + w > band.left {
            let r = rect(x, band.top, *w, band.bottom - band.top);
            g.fill_round(r, 5.0, rgb(BUTTON));
            g.outline_round(r, 5.0, rgb(LINE), 1.0);
            g.text(label, fmt, r, rgb(LABEL), Align::Center);
        }
        x += w + GAP;
        i += 1;
    }
    g.pop_clip();
    g.pop_layer();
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
