//! GPU drawing: a D3D11 device, a flip-model swap chain hosted in DirectComposition, a Direct2D device
//! context and DirectWrite with Inter loaded from memory.
//!
//! Two devices, on purpose. Creating the hardware D3D11 device loads the GPU vendor's user-mode driver
//! (NVIDIA: ~120 ms on every launch, holding the loader lock the whole time). So the first frames are drawn
//! on a WARP (CPU) device, which is ready in a few ms, and the hardware device is built once the window is up
//! and swapped in under the same DirectComposition visual. Text formats are device-independent and survive
//! the switch; bitmaps and brushes are re-created.

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCWSTR, Result, w};

use crate::colour::{self, Space};

/// Inter's 24 pt optical size, Medium and SemiBold, as VEIL Transient sets its UI (Medium for all
/// text, SemiBold where it stands out; Regular read thin on the dark themes). The variable font's default 14 pt
/// cut set the type looser and heavier at Looker's small sizes.
static INTER_MEDIUM: &[u8] = include_bytes!("../assets/Fonts/Inter_24pt-Medium.ttf");
static INTER_SEMIBOLD: &[u8] = include_bytes!("../assets/Fonts/Inter_24pt-SemiBold.ttf");
/// Looker's icons: Lucide's (lucide.dev; 2026-12-13, Windows' Segoe Fluent Icons before),
/// one font per size they're drawn at, in DIPs, so the line keeps its weight (`scripts/icons/Build-IconFonts.py`,
/// what each code point is in `icons.tsv`).
static ICON_FONTS: [(u32, &[u8]); 6] = [
    (10, include_bytes!("../assets/Fonts/LookerIcons10.ttf")),
    (12, include_bytes!("../assets/Fonts/LookerIcons12.ttf")),
    (14, include_bytes!("../assets/Fonts/LookerIcons14.ttf")),
    (16, include_bytes!("../assets/Fonts/LookerIcons16.ttf")),
    (18, include_bytes!("../assets/Fonts/LookerIcons18.ttf")),
    (96, include_bytes!("../assets/Fonts/LookerIcons96.ttf")),
];

pub struct Device {
    d3d: ID3D11Device,
    pub dc: ID2D1DeviceContext,
    pub warp: bool,
}

/// COM pointers made on an init thread, handed to the UI thread (used by one thread at a time).
pub struct Sendable<T>(pub T);
unsafe impl<T> Send for Sendable<T> {}

pub fn create_device(warp: bool) -> Result<Device> {
    unsafe {
        let create = |flags: D3D11_CREATE_DEVICE_FLAG| {
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                if warp { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE },
                HMODULE::default(),
                flags,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0]),
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )
            .map(|_| d3d.unwrap())
        };
        // The hardware device also decodes video (FFmpeg's D3D11VA, see imaging/video.rs), straight into
        // textures Direct2D draws.
        let d3d: ID3D11Device = if warp {
            create(D3D11_CREATE_DEVICE_BGRA_SUPPORT)?
        } else {
            create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).or_else(|_| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))?
        };
        // The video decode thread (FFmpeg) uses the immediate context too: every call on it takes the device's
        // lock. FFmpeg turns this on only for devices it makes itself; without it, decoding beside Direct2D
        // crashed in avcodec.
        if !warp {
            if let Ok(mt) = d3d.GetImmediateContext().and_then(|c| c.cast::<ID3D11Multithread>()) {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        crate::trace::mark(if warp { "gfx: D3D11 device (WARP)" } else { "gfx: D3D11 device (hardware)" });
        let dxgi: IDXGIDevice1 = d3d.cast()?;
        let _ = dxgi.SetMaximumFrameLatency(1);
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dev = factory.CreateDevice(&dxgi)?;
        let dc = dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        crate::trace::mark("gfx: D2D device context");
        Ok(Device { d3d, dc, warp })
    }
}

/// Tells a window (`msg`) when Windows takes its graphics device away, so one that isn't drawing recovers too.
pub struct LostWatch {
    device: ID3D11Device4,
    cookie: u32,
    event: windows::Win32::Foundation::HANDLE,
    wait: windows::Win32::Foundation::HANDLE,
    /// The window and message, for the callback; freed once no callback can run.
    to: *mut (isize, u32),
}

unsafe extern "system" fn device_gone(to: *mut core::ffi::c_void, _: bool) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    unsafe {
        let (hwnd, msg) = *(to as *const (isize, u32));
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0));
    }
}

impl LostWatch {
    pub fn new(dev: &ID3D11Device, hwnd: HWND, msg: u32) -> Option<LostWatch> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, RegisterWaitForSingleObject, WT_EXECUTEONLYONCE};
        unsafe {
            let device: ID3D11Device4 = dev.cast().ok()?;
            let event = CreateEventW(None, true, false, None).ok()?;
            let to = Box::into_raw(Box::new((hwnd.0 as isize, msg)));
            let mut wait = HANDLE::default();
            if RegisterWaitForSingleObject(&mut wait, event, Some(device_gone), Some(to as *const _), INFINITE, WT_EXECUTEONLYONCE).is_err() {
                drop(Box::from_raw(to));
                let _ = CloseHandle(event);
                return None;
            }
            let mut watch = LostWatch { device, cookie: 0, event, wait, to };
            watch.cookie = watch.device.RegisterDeviceRemovedEvent(event).ok()?;
            Some(watch)
        }
    }
}

impl Drop for LostWatch {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        unsafe {
            if self.cookie != 0 {
                self.device.UnregisterDeviceRemoved(self.cookie);
            }
            // Waits for a callback that's running (it only posts a message).
            let _ = windows::Win32::System::Threading::UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            let _ = CloseHandle(self.event);
            drop(Box::from_raw(self.to));
        }
    }
}

/// DirectWrite with Inter registered from memory: device-independent.
pub struct Text {
    pub dwrite: IDWriteFactory5,
    inter: IDWriteFontCollection1,
    /// NUL-terminated family names as DirectWrite reports them: Medium's, and SemiBold's (the two cuts can
    /// come out as separate families, as in VEIL Transient).
    inter_family: Vec<u16>,
    inter_strong: Vec<u16>,
    /// Looker's icons (`ICON_FONTS`).
    icons: IDWriteFontCollection1,
}

/// The font Windows draws its own window buttons with: Segoe Fluent Icons on Windows 11, Segoe MDL2 Assets on
/// Windows 10 (the same code points). `LOOKER_WIN10_CAPTIONS=1` shows Windows 10's on Windows 11.
fn window_button_font(dw: &IDWriteFactory5) -> windows::core::PCWSTR {
    let fluent = std::env::var_os("LOOKER_WIN10_CAPTIONS").is_none()
        && unsafe {
            let mut col: Option<IDWriteFontCollection1> = None;
            let (mut i, mut exists) = (0u32, windows::core::BOOL(0));
            let found = dw.GetSystemFontCollection(false, &mut col, false).is_ok()
                && col.is_some_and(|c| c.FindFamilyName(w!("Segoe Fluent Icons"), &mut i, &mut exists).is_ok());
            found && exists.as_bool()
        };
    if fluent { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") }
}

pub fn init_text() -> Result<Text> {
    unsafe {
        let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let loader = dwrite.CreateInMemoryFontFileLoader()?;
        dwrite.RegisterFontFileLoader(&loader)?;
        let builder = dwrite.CreateFontSetBuilder()?;
        for bytes in [INTER_MEDIUM, INTER_SEMIBOLD] {
            let file = loader.CreateInMemoryFontFileReference(&dwrite, bytes.as_ptr() as _, bytes.len() as u32, None)?;
            builder.AddFontFile(&file)?;
        }
        let set = builder.CreateFontSet()?;
        let inter = dwrite.CreateFontCollectionFromFontSet(&set)?;
        let (mut inter_family, mut inter_strong) = (Vec::new(), Vec::new());
        for i in 0..inter.GetFontFamilyCount() {
            let names = inter.GetFontFamily(i)?.GetFamilyNames()?;
            let len = names.GetStringLength(0)? as usize;
            let mut name = vec![0u16; len + 1];
            names.GetString(0, &mut name)?;
            if String::from_utf16_lossy(&name[..len]).contains("SemiBold") {
                inter_strong = name;
            } else {
                inter_family = name;
            }
        }
        if inter_family.is_empty() {
            inter_family = inter_strong.clone();
        }
        if inter_strong.is_empty() {
            inter_strong = inter_family.clone();
        }
        crate::trace::mark("gfx: Inter loaded");
        let builder = dwrite.CreateFontSetBuilder()?;
        for (_, bytes) in ICON_FONTS {
            let file = loader.CreateInMemoryFontFileReference(&dwrite, bytes.as_ptr() as _, bytes.len() as u32, None)?;
            builder.AddFontFile(&file)?;
        }
        let icons = dwrite.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
        crate::trace::mark("gfx: icon fonts loaded");
        Ok(Text { dwrite, inter, inter_family, inter_strong, icons })
    }
}

impl Text {
    /// The same DirectWrite factory and fonts for another window (device-independent, and every window is on the
    /// UI thread).
    pub fn share(&self) -> Text {
        Text {
            dwrite: self.dwrite.clone(),
            inter: self.inter.clone(),
            inter_family: self.inter_family.clone(),
            inter_strong: self.inter_strong.clone(),
            icons: self.icons.clone(),
        }
    }

    /// The family holding `weight`: SemiBold's from 600 up, else Medium's.
    pub fn family(&self, weight: DWRITE_FONT_WEIGHT) -> PCWSTR {
        PCWSTR(if weight.0 >= DWRITE_FONT_WEIGHT_SEMI_BOLD.0 { self.inter_strong.as_ptr() } else { self.inter_family.as_ptr() })
    }

    /// Subtitles' text in `font` (Inter: Looker's own) at `weight`, italic or not, `size` DIPs, wrapping at words;
    /// what the font lacks falls back to Windows' fonts.
    pub fn subtitle_format_in(&self, font: &str, weight: u16, italic: bool, size: f32) -> Result<IDWriteTextFormat> {
        unsafe {
            let w = DWRITE_FONT_WEIGHT(weight as i32);
            let style = if italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
            let f = if font == crate::substyle::INTER {
                self.dwrite.CreateTextFormat(self.family(w), &self.inter, w, style, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?
            } else {
                self.dwrite.CreateTextFormat(&windows::core::HSTRING::from(font), None, w, style, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?
            };
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            Ok(f)
        }
    }

    /// Looker's icons at any size, centred (the welcome's drawn windows): the 18 DIP cut, scaled.
    pub fn icons_at(&self, size: f32) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(w!("Looker Icons 18"), &self.icons, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            prep(&f)?;
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            Ok(f)
        }
    }

    /// A one-line Inter format, ellipsis-trimmed, vertically centred (for drawing outside the UI, e.g. mtl.rs).
    pub fn inter(&self, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                self.family(weight),
                &self.inter,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )?;
            prep(&f)?;
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&f)?;
            f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign)?;
            Ok(f)
        }
    }
}

/// How `Gfx::styled_text` draws a subtitle (sizes in DIPs, alphas 0 to 1): from a `substyle::SubStyle`.
#[derive(Clone, Copy, Debug)]
pub struct TextLook {
    /// The font size: the boxes' margins follow it.
    pub size: f32,
    pub colour: u32,
    pub outline: f32,
    pub outline_colour: u32,
    pub shadow: f32,
    pub shadow_colour: u32,
    pub shadow_distance: f32,
    pub shadow_blur: f32,
    /// 0 none, 1 a box behind each line, 2 one box behind all.
    pub backdrop: u8,
    pub backdrop_colour: u32,
    pub backdrop_alpha: f32,
    /// The corners' radius, a share of a box's height (0.5: round ends).
    pub backdrop_round: f32,
}

pub struct Fonts {
    /// 12 px: the status row, hints, menu shortcuts, tooltips (the same size as `body`, kept apart for its uses).
    pub caption: IDWriteTextFormat,
    /// 12 px: labels, buttons, menu rows, the title bar.
    pub body: IDWriteTextFormat,
    /// 12 px, wrapping, top-aligned, 18 px lines: dialog text.
    pub body_wrap: IDWriteTextFormat,
    /// `title` on several lines, 22 each (a dialog's long title).
    pub title_wrap: IDWriteTextFormat,
    /// 16 px semibold: dialog titles.
    pub title: IDWriteTextFormat,
    /// 12 px, wrapping, top-aligned, 17 px lines: info card rows, setting notes.
    pub caption_wrap: IDWriteTextFormat,
    /// 12 px semibold: UPPERCASE section headings.
    pub overline: IDWriteTextFormat,
    /// 14 px semibold: the Settings card's headings.
    pub page_title: IDWriteTextFormat,
    /// A Settings section's title (20).
    pub section_title: IDWriteTextFormat,
    /// 30 px semibold: the Search index page's count.
    pub figure: IDWriteTextFormat,
    /// 14 px medium, one line: the video's toasts.
    pub body_large: IDWriteTextFormat,
    /// 16 px regular, one line: the command palette's search (larger than other boxes).
    pub search: IDWriteTextFormat,
    /// Looker's icons (`ICON_FONTS`), 16 px (toolbar) and 10 px (caption buttons, chevrons).
    pub icons: IDWriteTextFormat,
    pub caption_icons: IDWriteTextFormat,
    /// Windows' own Minimise, Maximise, Restore and Close, 10 px (`window_button_font`): 2026-12-13.
    pub window_buttons: IDWriteTextFormat,
    /// 12 px icons: a text box's clear button, the Settings card's section icons.
    pub small_icons: IDWriteTextFormat,
    /// 14 px icons: menu rows, glyphs on text buttons.
    pub body_icons: IDWriteTextFormat,
    /// 18 px icons: the video bar's speaker (its glyphs sit small in their box).
    pub large_icons: IDWriteTextFormat,
    /// 96 px icons: the file glyph standing in for a file Looker can't show.
    pub hero_icons: IDWriteTextFormat,
    /// 14 px, wrapping, centred, top-aligned: that file's name.
    pub subtitle_wrap: IDWriteTextFormat,
    /// 14 px semibold, wrapping, top-aligned, 19 px lines: the info card's file name.
    pub heading_wrap: IDWriteTextFormat,
    /// Inter's tabular figures (`tnum`): every digit the same width, so the status row's numbers don't
    /// shuffle as they change (`Gfx::text_tabular`).
    pub tabular: IDWriteTypography,
    _ellipsis: Vec<IDWriteInlineObject>,
}

/// What a cached text layout is for: drawn (plain or with tabular figures), or measured.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LayoutKind {
    Plain,
    Tabular,
    /// A text box's line (`layout`): vertically centred, for its caret and hit-testing.
    Field,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LayoutKey {
    /// The text's hash; the text itself is kept in the entry and compared on every hit.
    hash: u64,
    format: usize,
    /// The box, as f32 bits.
    w: u32,
    h: u32,
    align: i32,
    kind: LayoutKind,
}

struct LayoutEntry {
    text: Box<[u16]>,
    layout: IDWriteTextLayout,
    /// Its ink reaches outside its box: drawn clipped. Clipping costs (D2D1_DRAW_TEXT_OPTIONS_CLIP was ~30 µs a
    /// call: the explorer's 32 cells took 1 ms a frame), so text that fits is drawn without.
    spills: bool,
    /// The frame it was last used in.
    used: u64,
}

/// Entries unused for this many frames are let go (checked every `LAYOUT_SWEEP` frames), and past `LAYOUT_CAP`
/// the cache starts over (scrolling through a huge folder).
const LAYOUT_KEEP: u64 = 600;
const LAYOUT_SWEEP: u64 = 120;
const LAYOUT_CAP: usize = 20_000;

/// `Gfx::frost`'s copy of what's under a floating bar, with the crop and blur effects that read it and the brush
/// they paint with: made with the copy and only set again per bar (the explorer's three bars a frame each made two
/// effects and a brush). Each bar's brush is drawn before the next bar's `frost` (its Flush) changes them.
struct FrostCopy {
    tex: ID3D11Texture2D,
    /// Width and height grown to the largest bar asked for, and the format.
    size: (u32, u32, i32),
    crop: ID2D1Effect,
    blur: ID2D1Effect,
    brush: ID2D1ImageBrush,
}

/// Shell icons kept on the GPU (`draw_icon`): about 250 jumbo icons, thousands of small ones.
const ICONS_KEPT: usize = 64 << 20;

pub struct Gfx {
    hwnd: HWND,
    pub dev: Device,
    pub text: Text,
    swap: IDXGISwapChain1,
    comp: IDCompositionDevice,
    /// None only while `recover` makes a new one (a window takes one at a time).
    _target: Option<IDCompositionTarget>,
    visual: IDCompositionVisual,
    size: (u32, u32),
    target: Option<ID2D1Bitmap1>,
    pub brush: ID2D1SolidColorBrush,
    pub fonts: Fonts,
    pub dpi: f32,
    /// The checkerboard's brush, for the DPI and the squares (a key of the theme's colours) it was made for.
    checker: Option<(ID2D1BitmapBrush1, f32, u32)>,
    /// The space the swap chain is in (see colour.rs). Under scRGB the swap chain is 16-bit float and holds
    /// only the photo layer; everything else draws into `ui` (8-bit sRGB, the same pixels as an SDR frame),
    /// laid over it at the end of the frame.
    space: Space,
    ui: Option<Overlay>,
    /// Mica (Settings > Appearance): the swap chain carries alpha and Windows' backdrop shows where the frame is
    /// see-through (`theme::glass`).
    glass: bool,
    /// This frame's page is see-through (`begin` with an alpha under 1): under scRGB the photo layer holds the
    /// page, so the UI layer starts empty whatever `begin_ui` is asked for.
    glass_frame: std::cell::Cell<bool>,
    /// Under scRGB with alpha (glass): the UI layer is being drawn, so fills that replace what's under them are
    /// recorded (`copies`) to be cut out of the photo layer too (`flatten_ui`).
    marking: std::cell::Cell<bool>,
    /// Those fills: their shape, the transform and the clip they were drawn under.
    copies: std::cell::RefCell<Vec<CopyMark>>,
    /// The axis-aligned clips pushed (`push_clip`), in untransformed DIPs, each the intersection with the one below.
    clip_stack: std::cell::RefCell<Vec<D2D_RECT_F>>,
    /// One per `push_fade`: the transform to put back, if it pushed a layer.
    fade_stack: std::cell::RefCell<Vec<Option<(windows_numerics::Matrix3x2, bool)>>>,
    /// Where a format's first baseline sits in a box of a given height (by format and height): text is
    /// placed so it lands on a whole device pixel (`snap_text`).
    baselines: std::cell::RefCell<std::collections::HashMap<(usize, u32), f32>>,
    /// Text layouts kept from frame to frame (`cached_layout`): laying text out was most of what drawing the UI
    /// cost, and nearly all of it is the same every frame (the explorer's rows took ~2 ms a frame laid out
    /// afresh, which at 360 Hz is most of a vsync).
    layouts: std::cell::RefCell<std::collections::HashMap<LayoutKey, LayoutEntry>>,
    /// Frames begun, for the layouts' ages.
    frame: std::cell::Cell<u64>,
    /// Nothing is drawn for now (text, pictures and rounded fills): a view laid out only for where it puts things.
    pub blank: std::cell::Cell<bool>,
    backdrop_failed: bool,
    /// A theme change's crossfade: the next `end` keeps a copy of the frame as drawn
    /// (`snapshot_next`), and frames after lay it over themselves at `crossfade` (1 down to 0).
    snap_request: std::cell::Cell<bool>,
    snapshot: std::cell::RefCell<Option<(ID3D11Texture2D, ID2D1Bitmap1, (u32, u32, i32, u32))>>,
    crossfade: std::cell::Cell<f32>,
    /// Where this frame lays the kept copy over (`set_crossfade_clip`, in untransformed DIPs; taken each frame):
    /// a page switch fades out only the page's column. None: the whole frame.
    crossfade_clip: std::cell::Cell<Option<D2D_RECT_F>>,
    /// Pictures of whole frames kept for panes closing (`keep_frame`), by the pane's key; the one asked for, and where
    /// this frame lays them (`lay_kept`).
    kept: std::cell::RefCell<Vec<(u64, (ID3D11Texture2D, ID2D1Bitmap1, (u32, u32, i32, u32)))>>,
    keep_request: std::cell::Cell<Option<u64>>,
    laid: std::cell::RefCell<Vec<(u64, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, f32)>>,
    /// `frost`'s copy of what's under a floating bar (grown as larger ones are asked for), and whether it failed.
    /// One for each format drawn on: with HDR the photo layer's and the UI layer's take turns in a frame.
    frost_copy: std::cell::RefCell<Vec<FrostCopy>>,
    frost_failed: std::cell::Cell<bool>,
    /// Layers open now (fades, masks): what's drawn inside one isn't on the target yet, so `frost` waits.
    layers: std::cell::Cell<u32>,
    /// The text size `fonts` are made at.
    font_scale: f32,
    /// Shell icons on the GPU, by icon (its address; the Arc keeps it alive) and tint, with the frame each was last
    /// drawn in: past `ICONS_KEPT` bytes the longest undrawn go (`draw_icon`; it grew with every .exe, .lnk and .ico
    /// ever shown, up to 256 KB each).
    icons: std::cell::RefCell<std::collections::HashMap<(usize, Option<u32>), (std::sync::Arc<crate::shell_icons::Icon>, ID2D1Bitmap1, u64)>>,
    icon_bytes: std::cell::Cell<usize>,
    /// The soft shadow's blurred rounded square (`soft_shadow`), by corner radius (quarter DIPs), how continuous it is
    /// (eighths), DPI and blur (hundredths of a DIP).
    shadows: std::cell::RefCell<std::collections::HashMap<(u32, u32, u32, u32), (ID2D1Bitmap1, u32)>>,
    /// Gradient stop collections by their stops (GAMMA_2_2, CLAMP; `gradient`): made again every frame before.
    gradients: std::cell::RefCell<std::collections::HashMap<Vec<u32>, ID2D1GradientStopCollection>>,
    /// The corners of thin outlines (`outline_round`), by what they're worked out from.
    line_corners: std::cell::RefCell<std::collections::HashMap<LineCorners, (ID2D1Bitmap1, u32)>>,
    /// Tab shapes by their box, corners, flare and outline (`tab_path`): each tab's were made again every frame.
    tab_paths: std::cell::RefCell<std::collections::HashMap<[u32; 8], ID2D1PathGeometry>>,
    /// While a screen reader listens: every text drawn this frame and its box, which name what the hits are
    /// (app/a11y.rs).
    pub texts: std::cell::RefCell<Option<Vec<(D2D_RECT_F, String)>>>,
}

/// The UI layer under scRGB, a copy of the photo layer to blend it with and the effects that lay it over the
/// photo layer (`ui_over`).
#[derive(Clone)]
struct Overlay {
    bitmap: ID2D1Bitmap1,
    photo: (ID3D11Texture2D, ID2D1Bitmap1),
    out: ID2D1Effect,
    /// With Mica: where the UI draws, erased from the photo layer before `out` goes on (`out` is see-through
    /// there, so laid over it would show the page twice).
    erase: Option<ID2D1Effect>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// The checkerboard's darker square for the theme in use (`Theme::checker`: neutral greys a hair apart, so they
/// read as texture, not a pattern): also the plain viewport fill when the checkerboard is off.
pub fn checker_plain() -> u32 {
    crate::theme::t().checker[0]
}

pub fn rgb(hex: u32) -> D2D1_COLOR_F {
    rgba(hex, 1.0)
}

pub fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// Another window's drawing surface on this `Gfx`'s device: the menus' popup (app/menupopup.rs), so a menu can reach
/// past the window's edges. 8-bit sRGB with alpha (DWM puts it at SDR white on an HDR screen, as Looker's UI is).
pub struct Surface {
    swap: IDXGISwapChain1,
    _comp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    size: (u32, u32),
    bitmap: Option<ID2D1Bitmap1>,
    /// The device it was made on (a surface outlives a WARP-to-hardware switch only to be made again).
    device: usize,
    /// The part `draw_on` drew (pixels), which `present_surface` hands DWM as the only part that changed. None:
    /// all of it (the first present after the buffers were made).
    dirty: Option<windows::Win32::Foundation::RECT>,
    fresh: bool,
}

impl Gfx {
    /// A surface for `hwnd` (a popup of this window's), `width` x `height` pixels.
    pub fn surface(&self, hwnd: HWND, width: u32, height: u32) -> Result<Surface> {
        unsafe {
            let swap = swap_chain(&self.dev, width, height, false, true)?;
            let dxgi: IDXGIDevice = self.dev.d3d.cast()?;
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = comp.CreateTargetForHwnd(hwnd, true)?;
            let visual = comp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            comp.Commit()?;
            Ok(Surface { swap, _comp: comp, _target: target, _visual: visual, size: (width.max(1), height.max(1)), bitmap: None, device: self.dev.d3d.as_raw() as usize, dirty: None, fresh: true })
        }
    }

    /// The surface was made on this device (not the WARP one the first frames drew on).
    pub fn owns(&self, s: &Surface) -> bool {
        s.device == self.dev.d3d.as_raw() as usize
    }

    /// Resizes `s`'s buffers (call outside `draw_on`).
    pub fn resize_surface(&self, s: &mut Surface, width: u32, height: u32) -> Result<()> {
        let (w, h) = (width.max(1), height.max(1));
        if s.size == (w, h) {
            return Ok(());
        }
        s.bitmap = None;
        unsafe { s.swap.ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))? };
        s.size = (w, h);
        s.fresh = true;
        Ok(())
    }

    /// Draws what `draw` paints onto `s` instead, cleared first, the world moved by -`origin` (DIPs: `s`'s top-left
    /// in this window's coordinates), then back to whatever this frame was drawing on. Within this frame's
    /// BeginDraw; `present_surface` after `end`. `part` (pixels): only that is cleared, drawn and presented, the
    /// rest left as it is (the menu popup covers the work area and shows only its menus' region: clearing and
    /// presenting all of it was a 2560 x 1400 surface a frame for a menu).
    pub fn draw_on(&self, s: &mut Surface, origin: (f32, f32), part: Option<windows::Win32::Foundation::RECT>, draw: impl FnOnce()) -> Result<()> {
        let part = part.map(|r| windows::Win32::Foundation::RECT { left: r.left.max(0), top: r.top.max(0), right: r.right.min(s.size.0 as i32), bottom: r.bottom.min(s.size.1 as i32) }).filter(|r| r.right > r.left && r.bottom > r.top);
        s.dirty = part;
        let k = 96.0 / self.dpi;
        let clip = part.map(|r| D2D_RECT_F { left: r.left as f32 * k, top: r.top as f32 * k, right: r.right as f32 * k, bottom: r.bottom as f32 * k });
        unsafe {
            let dc = &self.dev.dc;
            if s.bitmap.is_none() {
                let surface: IDXGISurface = s.swap.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                s.bitmap = Some(dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
            }
            let prev_target = dc.GetTarget().ok();
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            if let Some(b) = &s.bitmap {
                dc.SetTarget(b);
            }
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            if let Some(c) = &clip {
                dc.PushAxisAlignedClip(c, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            dc.SetTransform(&windows_numerics::Matrix3x2::translation(-origin.0, -origin.1));
            draw();
            if clip.is_some() {
                dc.PopAxisAlignedClip();
            }
            match &prev_target {
                Some(t) => dc.SetTarget(t),
                None => dc.SetTarget(None),
            }
            dc.SetTransform(&prev);
            Ok(())
        }
    }

    /// Shows what `draw_on` drew (after this frame's `end`).
    pub fn present_surface(&self, s: &mut Surface) -> Result<()> {
        let fresh = std::mem::replace(&mut s.fresh, false);
        unsafe {
            match s.dirty.filter(|_| !fresh) {
                Some(mut r) => {
                    let p = DXGI_PRESENT_PARAMETERS { DirtyRectsCount: 1, pDirtyRects: &mut r, pScrollRect: std::ptr::null_mut(), pScrollOffset: std::ptr::null_mut() };
                    s.swap.Present1(0, DXGI_PRESENT(0), &p).ok()
                }
                None => s.swap.Present(0, DXGI_PRESENT(0)).ok(),
            }
        }
    }

    /// This window's hardware device, with a device context of its own, and its fonts, for a new window
    /// (a window made with a device of its own spent ~90 ms on its first frame, compiling effects and
    /// caching glyphs again, while a row's burst stood still). None on WARP (that one's swapped out soon).
    pub fn share_device(&self) -> Option<(Device, Text)> {
        if self.dev.warp || self.lost() {
            return None;
        }
        unsafe {
            let d2d = self.dev.dc.GetDevice().ok()?;
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).ok()?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Some((Device { d3d: self.dev.d3d.clone(), dc, warp: false }, self.text.share()))
        }
    }

    pub fn attach(dev: Device, text: Text, hwnd: HWND, width: u32, height: u32, dpi: f32, space: Space, glass: bool) -> Result<Gfx> {
        unsafe {
            let swap = swap_chain(&dev, width, height, space.is_scrgb(), glass)?;
            let dxgi: IDXGIDevice = dev.d3d.cast()?;
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = comp.CreateTargetForHwnd(hwnd, true)?;
            let visual = comp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            comp.Commit()?;
            crate::trace::mark("gfx: swap chain + DirectComposition");
            let brush = dev.dc.CreateSolidColorBrush(&rgb(0xFFFFFF), None)?;
            let fonts = make_fonts(&text, ts())?;
            let mut g = Gfx {
                hwnd,
                dev,
                text,
                swap,
                comp,
                _target: Some(target),
                visual,
                size: (width, height),
                target: None,
                brush,
                fonts,
                dpi,
                checker: None,
                space,
                ui: None,
                glass,
                glass_frame: Default::default(),
                marking: Default::default(),
                copies: Default::default(),
                clip_stack: Default::default(),
                fade_stack: Default::default(),
                baselines: Default::default(),
                layouts: Default::default(),
                frame: Default::default(),
                blank: Default::default(),
                backdrop_failed: false,
                snap_request: std::cell::Cell::new(false),
                snapshot: std::cell::RefCell::new(None),
                crossfade: std::cell::Cell::new(0.0),
                crossfade_clip: std::cell::Cell::new(None),
                kept: Default::default(),
                keep_request: Default::default(),
                laid: Default::default(),
                font_scale: ts(),
                frost_copy: Default::default(),
                frost_failed: Default::default(),
                layers: Default::default(),
                icons: Default::default(),
                icon_bytes: Default::default(),
                shadows: Default::default(),
                gradients: Default::default(),
                line_corners: Default::default(),
                tab_paths: Default::default(),
                texts: Default::default(),
            };
            g.make_target()?;
            Ok(g)
        }
    }

    /// Remakes the text fonts at `scale` times their sizes (icons keep theirs). Laid-out text and baselines are
    /// dropped with the old fonts: their caches are keyed by a format's address, which a new one can reuse.
    /// (`ts` is every window's; which fonts this one has is its own.)
    pub fn set_text_scale(&mut self, scale: f32) {
        if (scale - self.font_scale).abs() < 1e-4 {
            preset_text_scale(self.font_scale);
            return;
        }
        if let Ok(f) = make_fonts(&self.text, scale) {
            self.fonts = f;
            self.font_scale = scale;
            preset_text_scale(scale);
            self.layouts.borrow_mut().clear();
            self.baselines.borrow_mut().clear();
        }
    }

    /// Moves drawing to another device (WARP to hardware). Every bitmap made on the old device is invalid
    /// afterwards; the caller re-uploads its own. Call `end()` after drawing so the new swap chain has a frame
    /// before the visual shows it.
    pub fn switch_device(&mut self, dev: Device) -> Result<()> {
        unsafe {
            let swap = swap_chain(&dev, self.size.0, self.size.1, self.space.is_scrgb(), self.glass)?;
            let brush = dev.dc.CreateSolidColorBrush(&rgb(0xFFFFFF), None)?;
            self.dev.dc.SetTarget(None);
            self.target = None;
            self.checker = None;
            self.ui = None;
            *self.snapshot.get_mut() = None;
            self.frost_copy.get_mut().clear();
            self.icons.borrow_mut().clear();
            self.icon_bytes.set(0);
            self.shadows.borrow_mut().clear();
            self.gradients.borrow_mut().clear();
            self.line_corners.borrow_mut().clear();
            self.tab_paths.borrow_mut().clear();
            self.kept.borrow_mut().clear();
            self.laid.borrow_mut().clear();
            self.frost_failed.set(false);
            self.swap = swap;
            self.brush = brush;
            self.dev = dev;
            self.make_target()
        }
    }

    /// Windows took the graphics device away (a driver reset or update, a game that crashed the GPU): nothing draws on
    /// it again, and nothing can be put on it.
    pub fn lost(&self) -> bool {
        unsafe { self.dev.d3d.GetDeviceRemovedReason().is_err() }
    }

    /// Moves drawing to `dev` after the device was lost. As `switch_device`, but what puts the frame on the window
    /// (DirectComposition) was made on the lost device too, so it's made again.
    pub fn recover(&mut self, dev: Device) -> Result<()> {
        self.switch_device(dev)?;
        unsafe {
            // The old one goes first: a window can't have two.
            if let Some(old) = self._target.take() {
                let _ = old.SetRoot(None);
                let _ = self.comp.Commit();
            }
            let dxgi: IDXGIDevice = self.dev.d3d.cast()?;
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = comp.CreateTargetForHwnd(self.hwnd, true)?;
            let visual = comp.CreateVisual()?;
            visual.SetContent(&self.swap)?;
            target.SetRoot(&visual)?;
            comp.Commit()?;
            self.comp = comp;
            self._target = Some(target);
            self.visual = visual;
        }
        Ok(())
    }

    /// Moves to another colour space (see colour.rs). Photo bitmaps made for the old one are wrong
    /// afterwards; the caller re-makes its own. When the swap chain's format changes, draw a frame and then
    /// `commit_swap`, as after `switch_device`.
    pub fn set_space(&mut self, space: Space) -> Result<bool> {
        let new_chain = space.is_scrgb() != self.space.is_scrgb();
        self.space = space;
        self.checker = None;
        self.ui = None;
        *self.snapshot.get_mut() = None;
        self.frost_copy.get_mut().clear();
        if new_chain {
            unsafe {
                let swap = swap_chain(&self.dev, self.size.0, self.size.1, self.space.is_scrgb(), self.glass)?;
                self.dev.dc.SetTarget(None);
                self.target = None;
                self.swap = swap;
            }
        }
        self.make_target()?;
        Ok(new_chain)
    }

    /// Mica on or off: a swap chain with alpha, or opaque as before (opaque lets Windows skip blending the
    /// window). True when the chain changed: draw a frame and then `commit_swap`, as after `switch_device`.
    pub fn set_glass(&mut self, glass: bool) -> Result<bool> {
        if glass == self.glass {
            return Ok(false);
        }
        self.glass = glass;
        self.ui = None;
        *self.snapshot.get_mut() = None;
        self.frost_copy.get_mut().clear();
        unsafe {
            let swap = swap_chain(&self.dev, self.size.0, self.size.1, self.space.is_scrgb(), glass)?;
            self.dev.dc.SetTarget(None);
            self.target = None;
            self.swap = swap;
        }
        self.make_target()?;
        Ok(true)
    }

    /// The swap chain carries alpha (Mica).
    pub fn glass(&self) -> bool {
        self.glass
    }

    pub fn space(&self) -> &Space {
        &self.space
    }

    /// Shows the current swap chain (after `switch_device`, `set_space` or `set_glass` and a first frame on it)
    /// without a frame of nothing between: the new chain goes in a visual *under* the old one, Windows composes a
    /// few frames so it has taken the new chain's frame, and only then does the old one go. Pointing the visual
    /// straight at the new chain sometimes left one composed frame with no content, the window just its backdrop:
    /// a bright flash on the HDR monitor as Looker opened (the WARP-to-hardware switch; a 120 fps recording,
    /// 2026-11-21).
    pub fn commit_swap(&mut self) -> Result<()> {
        unsafe {
            let old = self.visual.clone();
            let new = self.comp.CreateVisual()?;
            new.SetContent(&self.swap)?;
            if let Some(t) = &self._target {
                t.SetRoot(&new)?;
            }
            new.AddVisual(&old, true, None)?;
            self.comp.Commit()?;
            for _ in 0..3 {
                let _ = windows::Win32::Graphics::Dwm::DwmFlush();
            }
            new.RemoveVisual(&old)?;
            self.comp.Commit()?;
            self.visual = new;
        }
        crate::trace::early(|| "launch: the window shows the new swap chain".into());
        Ok(())
    }

    pub fn is_warp(&self) -> bool {
        self.dev.warp
    }

    /// The QPC time of the vblank the swap chain's last frame was shown at (on the monitor the window is on), when
    /// DXGI keeps statistics for it.
    pub fn last_vblank_qpc(&self) -> Option<i64> {
        let mut st = DXGI_FRAME_STATISTICS::default();
        unsafe { self.swap.GetFrameStatistics(&mut st) }.ok()?;
        (st.SyncQPCTime > 0).then_some(st.SyncQPCTime)
    }

    /// The D3D11 device under Direct2D (the 3D model view draws on it, see model/render.rs).
    pub fn d3d(&self) -> &ID3D11Device {
        &self.dev.d3d
    }

    /// A texture of this device (premultiplied, in the photo layer's format) as a bitmap to draw.
    pub fn texture_bitmap(&self, texture: &ID3D11Texture2D, format: DXGI_FORMAT) -> Result<ID2D1Bitmap1> {
        unsafe {
            let surface: IDXGISurface = texture.cast()?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            self.dev.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))
        }
    }

    fn make_target(&mut self) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let format = if self.space.is_scrgb() { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM };
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: self.alpha_mode() },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let bmp = self.dev.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.dev.dc.SetTarget(&bmp);
            self.dev.dc.SetDpi(self.dpi, self.dpi);
            // Effects and layers keep values outside 0..1 (wide-gamut colours are negative in scRGB).
            let precision = if self.space.is_scrgb() { D2D1_BUFFER_PRECISION_16BPC_FLOAT } else { D2D1_BUFFER_PRECISION_UNKNOWN };
            self.dev.dc.SetRenderingControls(&D2D1_RENDERING_CONTROLS { bufferPrecision: precision, tileSize: D2D_SIZE_U { width: 0, height: 0 } });
            self.target = Some(bmp);
            Ok(())
        }
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: f32) -> Result<()> {
        self.size = (width, height);
        unsafe {
            self.dev.dc.SetTarget(None);
            self.target = None;
            self.ui = None;
            *self.snapshot.get_mut() = None;
            self.frost_copy.get_mut().clear();
            if dpi != self.dpi {
                self.checker = None;
            }
            self.dpi = dpi;
            self.swap.ResizeBuffers(0, width.max(1), height.max(1), DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            self.make_target()
        }
    }

    /// How the swap chain's pixels (and copies of them) hold alpha.
    fn alpha_mode(&self) -> D2D1_ALPHA_MODE {
        if self.glass { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE }
    }

    /// Starts a frame with the photo layer: `bg` fills the window, at `alpha` with Mica (Windows' backdrop shows
    /// through), and `hole` is left clear (the explorer's card, whose own see-through fill goes there, so the
    /// page doesn't show through it twice), with its corners rounded as the card's (a Looker View window's card
    /// floats, rounded all round: cleared square, its corners showed sharp while glass was on), but for `keep`
    /// (the previews' bands cut out of the card). Under scRGB, `begin_ui` must follow once the photo layer is drawn.
    pub fn begin(&self, bg: u32, alpha: f32, hole: Option<(D2D_RECT_F, f32)>, keep: &[D2D_RECT_F]) {
        let alpha = if self.glass { alpha.clamp(0.0, 1.0) } else { 1.0 };
        self.glass_frame.set(alpha < 1.0);
        let frame = self.frame.get() + 1;
        self.frame.set(frame);
        if frame % LAYOUT_SWEEP == 0 {
            let mut l = self.layouts.borrow_mut();
            if l.len() > LAYOUT_CAP {
                l.clear();
            } else {
                l.retain(|_, e| frame - e.used <= LAYOUT_KEEP);
            }
        }
        unsafe {
            self.dev.dc.BeginDraw();
            let page = D2D1_COLOR_F { a: alpha, ..self.photo_rgb(bg) };
            self.dev.dc.Clear(Some(&page));
            if let (true, Some((h, radius))) = (alpha < 1.0, hole) {
                self.dev.dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                self.fill_round_copy(h, radius, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
                for k in keep {
                    self.fill_copy(*k, page);
                }
            }
        }
    }

    /// Fills `r` replacing what's there, alpha and all (a see-through surface over Mica doesn't pile onto the
    /// one under it).
    pub fn fill_copy(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        self.mark_copy(CopyShape::Rect(r));
        unsafe {
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.fill(r, color);
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }

    /// `fill_round`, replacing what's there (`fill_copy`).
    pub fn fill_round_copy(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        if self.blank.get() {
            return;
        }
        self.mark_copy(CopyShape::Round(r, radius));
        unsafe {
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.fill_round(r, radius, color);
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }

    /// Whatever `f` draws replaces what's under it, alpha and all (`fill_copy` for any primitive: a see-through
    /// line on a see-through surface stays as see-through as the surface).
    pub fn copy_blend<R>(&self, f: impl FnOnce() -> R) -> R {
        unsafe { self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY) };
        let r = f();
        unsafe { self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER) };
        r
    }

    /// In-window acrylic (the explorer's floating bars over the rows scrolled under them): what's
    /// been drawn under `area` (DIPs) so far is copied off the target, blurred by `sigma` DIPs and handed back as a
    /// brush to fill shapes inside `area` with (`fill_round_brush_copy`). One small GPU copy and blur. None when it
    /// can't be: a layer is open (what's drawn in it isn't on the target yet), a rotated transform, or it failed once;
    /// the caller draws its surface as before.
    pub fn frost(&self, area: D2D_RECT_F, sigma: f32) -> Option<ID2D1Brush> {
        if self.layers.get() > 0 || self.frost_failed.get() || sigma <= 0.0 {
            return None;
        }
        match unsafe { self.try_frost(area, sigma) } {
            Ok(b) => b,
            Err(e) => {
                self.frost_failed.set(true);
                crate::trace::mark(format!("frost failed: {e}"));
                None
            }
        }
    }

    unsafe fn try_frost(&self, area: D2D_RECT_F, sigma: f32) -> Result<Option<ID2D1Brush>> {
        unsafe {
            let dc = &self.dev.dc;
            let mut m = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut m);
            if m.M12 != 0.0 || m.M21 != 0.0 || m.M11 <= 0.0 || m.M22 <= 0.0 {
                return Ok(None);
            }
            let Ok(target) = dc.GetTarget() else { return Ok(None) };
            let target: ID2D1Bitmap1 = target.cast()?;
            let size = target.GetPixelSize();
            let s = self.dpi / 96.0;
            let pad = sigma * 3.0;
            let dev = |v: f32, k: f32, t: f32| (v * k + t) * s;
            let x0 = dev(area.left - pad, m.M11, m.M31).floor().max(0.0) as u32;
            let y0 = dev(area.top - pad, m.M22, m.M32).floor().max(0.0) as u32;
            let x1 = (dev(area.right + pad, m.M11, m.M31).ceil() as i64).clamp(0, size.width as i64) as u32;
            let y1 = (dev(area.bottom + pad, m.M22, m.M32).ceil() as i64).clamp(0, size.height as i64) as u32;
            if x1 <= x0 + 1 || y1 <= y0 + 1 {
                return Ok(None);
            }
            let (w, h) = (x1 - x0, y1 - y0);
            let surface = target.GetSurface()?;
            let src: ID3D11Resource = surface.cast()?;
            let src_tex: ID3D11Texture2D = surface.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut desc);
            let mut cache = self.frost_copy.borrow_mut();
            let at = cache.iter().position(|c| c.size.2 == desc.Format.0);
            let fits = at.is_some_and(|i| cache[i].size.0 >= w && cache[i].size.1 >= h);
            if !fits {
                let (cw, ch) = at.map_or((w, h), |i| (cache[i].size.0.max(w), cache[i].size.1.max(h)));
                let copy = D3D11_TEXTURE2D_DESC {
                    Width: cw,
                    Height: ch,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex = None;
                self.dev.d3d.CreateTexture2D(&copy, None, Some(&mut tex))?;
                let tex = tex.ok_or(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: target.GetPixelFormat(),
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let bmp = dc.CreateBitmapFromDxgiSurface(&tex.cast::<IDXGISurface>()?, Some(&props))?;
                let crop = dc.CreateEffect(&CLSID_D2D1Crop)?;
                crop.SetInput(0, &bmp, true);
                let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                blur.SetInput(0, &crop.GetOutput()?, true);
                set_u32(&blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32)?;
                let props = D2D1_IMAGE_BRUSH_PROPERTIES {
                    sourceRectangle: D2D_RECT_F::default(),
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
                };
                let brush = dc.CreateImageBrush(&blur.GetOutput()?, &props, None)?;
                cache.retain(|c| c.size.2 != desc.Format.0);
                cache.push(FrostCopy { tex, size: (cw, ch, desc.Format.0), crop, blur, brush });
            }
            let Some(c) = cache.iter().find(|c| c.size.2 == desc.Format.0) else { return Ok(None) };
            let tex = &c.tex;
            // What's queued so far onto the target, then the strip under the bars off it.
            dc.Flush(None, None)?;
            let bx = D3D11_BOX { left: x0, top: y0, front: 0, right: x1, bottom: y1, back: 1 };
            self.dev.d3d.GetImmediateContext()?.CopySubresourceRegion(tex, 0, 0, 0, 0, &src, 0, Some(&bx));
            // The copy's own DIPs: the strip is its top-left (w, h) device pixels; the rest is stale.
            let (wd, hd) = (w as f32 / s, h as f32 / s);
            let mut v = Vec::with_capacity(16);
            for f in [0.0f32, 0.0, wd, hd] {
                v.extend_from_slice(&f.to_le_bytes());
            }
            c.crop.SetValue(D2D1_CROP_PROP_RECT.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &v)?;
            set_f32(&c.blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, sigma)?;
            // Brush space is the copy's DIPs: device pixel (x0 + u s) is world ((x0 / s + u) - M31) / M11.
            let bt = windows_numerics::Matrix3x2 {
                M11: 1.0 / m.M11,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0 / m.M22,
                M31: (x0 as f32 / s - m.M31) / m.M11,
                M32: (y0 as f32 / s - m.M32) / m.M22,
            };
            c.brush.SetSourceRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: wd, bottom: hd });
            c.brush.SetTransform(&bt);
            c.brush.SetOpacity(1.0);
            Ok(Some(c.brush.cast()?))
        }
    }

    /// `r` rounded, filled with `brush` (a `frost`), replacing what's there.
    pub fn fill_round_brush_copy(&self, r: D2D_RECT_F, radius: f32, brush: &ID2D1Brush) {
        self.mark_copy(CopyShape::Round(r, radius));
        unsafe {
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.shape(r, radius).fill(&self.dev.dc, brush);
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }

    /// `r` rounded, filled with `brush` (a `frost`) at `opacity`, over what's there (the photo toolbar's acrylic,
    /// drawn into the photo layer: nothing to replace there, and a fade blends it with the sharp photo).
    pub fn fill_round_brush(&self, r: D2D_RECT_F, radius: f32, brush: &ID2D1Brush, opacity: f32) {
        unsafe {
            brush.SetOpacity(opacity.clamp(0.0, 1.0));
            self.shape(r, radius).fill(&self.dev.dc, brush);
        }
    }

    /// `fill_tab`, replacing what's there (`fill_copy`).
    pub fn fill_tab_copy(&self, r: D2D_RECT_F, top: f32, flare: f32, color: D2D1_COLOR_F) {
        self.mark_copy(CopyShape::Tab(r, top, flare));
        unsafe {
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.fill_tab(r, top, flare, color);
            self.dev.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }

    /// From here on the frame draws the UI. Under scRGB that's the 8-bit layer laid over the photos in `end`;
    /// `backdrop` makes it opaque in that colour (no photo shows: the landing page), so it blends exactly as on
    /// SDR.
    pub fn begin_ui(&mut self, backdrop: Option<u32>) {
        if !self.space.is_scrgb() {
            return;
        }
        if self.ui.is_none() {
            self.ui = self.make_overlay().map_err(|e| crate::trace::mark(format!("UI layer failed: {e}"))).ok();
        }
        // A see-through page is in the photo layer already (`begin`).
        let backdrop = backdrop.filter(|_| !self.glass_frame.get());
        if let Some(o) = &self.ui {
            unsafe {
                self.dev.dc.SetTarget(&o.bitmap);
                self.dev.dc.Clear(Some(&backdrop.map_or(D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }, rgb)));
            }
            self.copies.borrow_mut().clear();
            self.marking.set(self.glass);
        }
    }

    fn make_overlay(&self) -> Result<Overlay> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let (w, h) = (self.size.0.max(1), self.size.1.max(1));
            let bitmap = self.dev.dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props)?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            self.dev.d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.ok_or(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            let copy_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_R16G16B16A16_FLOAT, alphaMode: self.alpha_mode() },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let copy = self.dev.dc.CreateBitmapFromDxgiSurface(&tex.cast::<IDXGISurface>()?, Some(&copy_props))?;
            let (out, mask) = ui_over(&self.dev.dc, &copy, &bitmap, self.space.white_scale(), self.glass)?;
            Ok(Overlay { bitmap, photo: (tex, copy), out, erase: self.glass.then_some(mask) })
        }
    }

    /// Lays the UI layer over the photo layer in the swap chain (scRGB only).
    unsafe fn flatten_ui(&self, o: &Overlay, target: &ID2D1Bitmap1) -> Result<()> {
        unsafe {
            let dc = &self.dev.dc;
            dc.SetTarget(target);
            self.marking.set(false);
            self.dump_ui(&o.bitmap);
            // The UI's replacing fills replace the photo layer under them too (`mark_copy`).
            let copies = std::mem::take(&mut *self.copies.borrow_mut());
            if !copies.is_empty() {
                let clear = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                for m in &copies {
                    dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                    if let Some(c) = m.clip {
                        dc.PushAxisAlignedClip(&c, D2D1_ANTIALIAS_MODE_ALIASED);
                    }
                    dc.SetTransform(&m.transform);
                    self.brush.SetColor(&clear);
                    match m.shape {
                        CopyShape::Rect(r) => dc.FillRectangle(&r, &self.brush),
                        CopyShape::Round(r, radius) => self.shape(r, radius).fill(dc, &self.brush),
                        CopyShape::Tab(r, top, flare) => {
                            if let Some(geo) = self.tab_path(self.snap_rect(r), top, flare, true, 0.0) {
                                dc.FillGeometry(&geo, &self.brush, None);
                            }
                        }
                    }
                    if m.clip.is_some() {
                        dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                        dc.PopAxisAlignedClip();
                    }
                }
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            }
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            // `ui_over` reads the photo layer as drawn so far.
            dc.Flush(None, None)?;
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            self.dev.d3d.GetImmediateContext()?.CopyResource(&o.photo.0, &back);
            if let Some(erase) = &o.erase {
                dc.DrawImage(&erase.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_DESTINATION_OUT);
            }
            dc.DrawImage(&o.out.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            Ok(())
        }
    }

    pub fn end(&self) -> Result<()> {
        unsafe {
            if let (true, Some(o), Some(t)) = (self.space.is_scrgb(), &self.ui, &self.target)
                && let Err(e) = self.flatten_ui(o, t)
            {
                crate::trace::mark(format!("UI layer not laid over: {e}"));
            }
            if let Some(key) = self.keep_request.take() {
                // Only for its picture: never presented.
                self.laid.borrow_mut().clear();
                match self.copy_frame() {
                    Ok(c) => {
                        let mut kept = self.kept.borrow_mut();
                        kept.retain(|k| k.0 != key);
                        kept.push((key, c));
                    }
                    Err(e) => crate::trace::mark(format!("no picture of a closing pane: {e}")),
                }
                return self.dev.dc.EndDraw(None, None);
            }
            self.lay_kept_frames();
            if let Err(e) = self.crossfade_frame() {
                crate::trace::mark(format!("theme crossfade failed: {e}"));
                *self.snapshot.borrow_mut() = None;
            }
            self.dev.dc.EndDraw(None, None)?;
            self.dump_frame();
            self.dump_every_frame();
            self.swap.Present(1, DXGI_PRESENT(0)).ok()
        }
    }

    /// The next frame is drawn only to keep a picture of it, as `key`: it isn't presented. The picture stays for as long
    /// as each frame after lays it (`lay_kept`).
    pub fn keep_frame(&self, key: u64) {
        self.keep_request.set(Some(key));
    }

    /// This frame shows `from` of picture `key` at `to` (drawn out if that's bigger), inside `clip` only, in place of what's there: all of it
    /// at `fade` 1, less and less of it down to 0.
    pub fn lay_kept(&self, key: u64, from: D2D_RECT_F, to: D2D_RECT_F, clip: D2D_RECT_F, fade: f32) {
        self.laid.borrow_mut().push((key, from, to, clip, fade));
    }

    /// At the end of a frame, once it's all in the swap chain's buffer.
    unsafe fn lay_kept_frames(&self) {
        let laid = std::mem::take(&mut *self.laid.borrow_mut());
        let mut kept = self.kept.borrow_mut();
        kept.retain(|k| laid.iter().any(|l| l.0 == k.0));
        let Some(target) = self.target.as_ref().filter(|_| !kept.is_empty()) else { return };
        unsafe {
            let dc = &self.dev.dc;
            dc.SetTarget(target);
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            for (key, from, to, clip, fade) in &laid {
                let Some((_, (_, bmp, dims))) = kept.iter().find(|k| k.0 == *key) else { continue };
                if (dims.0, dims.1, dims.3) != (self.size.0, self.size.1, self.dpi.to_bits()) || clip.right <= clip.left || clip.bottom <= clip.top {
                    continue;
                }
                let at = windows_numerics::Vector2 { X: self.snap(to.left), Y: self.snap(to.top) };
                let (w, h) = (to.right - to.left, to.bottom - to.top);
                let same = (w - (from.right - from.left)).abs() < 0.01 && (h - (from.bottom - from.top)).abs() < 0.01;
                dc.PushAxisAlignedClip(clip, D2D1_ANTIALIAS_MODE_ALIASED);
                // Replacing: it has the frame's own see-through in it. Part faded: that share of what's there taken away,
                // see-through and all, and the same share of it added.
                let thin = (*fade < 1.0 || !same).then(|| {
                    let flood = dc.CreateEffect(&CLSID_D2D1Flood)?;
                    let v: Vec<u8> = [0.0, 0.0, 0.0, fade.max(0.0)].iter().flat_map(|f: &f32| f.to_le_bytes()).collect();
                    flood.SetValue(D2D1_FLOOD_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &v)?;
                    flood.GetOutput()
                });
                if let Some(Ok(thin)) = thin {
                    dc.DrawImage(&thin, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_DESTINATION_OUT);
                    let dest = D2D_RECT_F { left: at.X, top: at.Y, right: at.X + w, bottom: at.Y + h };
                    dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
                    dc.DrawBitmap(bmp, Some(&dest), fade.max(0.0), D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, Some(from), None);
                    dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                } else {
                    dc.DrawImage(bmp, Some(&at), Some(from), D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_BOUNDED_SOURCE_COPY);
                }
                dc.PopAxisAlignedClip();
            }
            dc.SetTransform(&prev);
        }
    }

    /// A copy of the frame in the swap chain's buffer (the UI laid over it by now).
    unsafe fn copy_frame(&self) -> Result<(ID3D11Texture2D, ID2D1Bitmap1, (u32, u32, i32, u32))> {
        unsafe {
            let dc = &self.dev.dc;
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            dc.Flush(None, None)?;
            let copy = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            self.dev.d3d.CreateTexture2D(&copy, None, Some(&mut tex))?;
            let tex = tex.ok_or(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: desc.Format, alphaMode: self.alpha_mode() },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let bmp = dc.CreateBitmapFromDxgiSurface(&tex.cast::<IDXGISurface>()?, Some(&props))?;
            self.dev.d3d.GetImmediateContext()?.CopyResource(&tex, &back);
            Ok((tex, bmp, (desc.Width, desc.Height, desc.Format.0, self.dpi.to_bits())))
        }
    }

    /// The next frame is kept when it ends (the old theme's last frame), for `set_crossfade` to fade out over the
    /// frames after.
    pub fn snapshot_next(&self) {
        self.snap_request.set(true);
    }

    /// How much of the kept frame lies over this one (0: none, and it's let go).
    pub fn set_crossfade(&self, k: f32) {
        self.crossfade.set(k.clamp(0.0, 1.0));
        if k <= 0.0 {
            *self.snapshot.borrow_mut() = None;
        }
    }

    /// This frame lays the kept copy over `r` only (as drawn under the current transform, which must only scale
    /// and move), or over the whole frame. Asked for each frame: `end` lets it go.
    pub fn set_crossfade_clip(&self, r: Option<D2D_RECT_F>) {
        let r = r.map(|r| unsafe {
            let mut m = windows_numerics::Matrix3x2::identity();
            self.dev.dc.GetTransform(&mut m);
            D2D_RECT_F {
                left: r.left * m.M11 + m.M31,
                top: r.top * m.M22 + m.M32,
                right: r.right * m.M11 + m.M31,
                bottom: r.bottom * m.M22 + m.M32,
            }
        });
        self.crossfade_clip.set(r);
    }

    /// A clip was asked for this frame (a page's column drew while switching).
    pub fn crossfade_clipped(&self) -> bool {
        self.crossfade_clip.get().is_some()
    }

    /// At the end of a frame, with the whole frame in the swap chain's buffer (under scRGB the UI is laid over by
    /// now): keeps a copy if asked, or lays the kept one over at `crossfade`. A copy of another size (the window
    /// resized meanwhile) is dropped.
    unsafe fn crossfade_frame(&self) -> Result<()> {
        let take = self.snap_request.replace(false);
        let k = self.crossfade.get();
        let clip = self.crossfade_clip.take();
        if !take && (k <= 0.0 || self.snapshot.borrow().is_none()) {
            return Ok(());
        }
        unsafe {
            let dc = &self.dev.dc;
            let Some(target) = self.target.clone() else { return Ok(()) };
            dc.SetTarget(&target);
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            let key = (desc.Width, desc.Height, desc.Format.0, self.dpi.to_bits());
            if take {
                *self.snapshot.borrow_mut() = Some(self.copy_frame()?);
            } else {
                let fits = self.snapshot.borrow().as_ref().is_some_and(|s| s.2 == key);
                if !fits {
                    *self.snapshot.borrow_mut() = None;
                } else if let Some((_, bmp, _)) = self.snapshot.borrow().as_ref() {
                    if let Some(c) = clip {
                        dc.PushAxisAlignedClip(&c, D2D1_ANTIALIAS_MODE_ALIASED);
                    }
                    dc.DrawBitmap(bmp, None, k, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
                    if clip.is_some() {
                        dc.PopAxisAlignedClip();
                    }
                }
            }
            dc.SetTransform(&prev);
            Ok(())
        }
    }

    /// Test hook: `LOOKER_TEST_FRAMES=<folder>` writes each of the first 150 frames as presented, as an RGBA PNG
    /// named by frame number and ms since the process started (scRGB divided by SDR white and sRGB-encoded, so the UI
    /// reads as it does on screen; alpha = how solid over the backdrop), for flicker hunts (2026-11-21). While the folder
    /// holds a file named `wait`, none are written or counted.
    fn dump_every_frame(&self) {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows::Win32::Graphics::Direct3D11::{D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING};
        static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        static N: AtomicU32 = AtomicU32::new(0);
        let Some(dir) = DIR.get_or_init(|| std::env::var_os("LOOKER_TEST_FRAMES").map(std::path::PathBuf::from)) else { return };
        if dir.join("wait").exists() {
            return;
        }
        let n = N.fetch_add(1, Ordering::Relaxed);
        if n >= 150 {
            return;
        }
        let ms = crate::trace::now_ms();
        let white = self.space.white_scale();
        let warp = self.dev.warp;
        let r = (|| -> Result<()> {
            unsafe {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                back.GetDesc(&mut desc);
                let sd = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
                let mut staging = None;
                self.dev.d3d.CreateTexture2D(&sd, None, Some(&mut staging))?;
                let staging = staging.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                let ctx = self.dev.d3d.GetImmediateContext()?;
                ctx.CopyResource(&staging, &back);
                let mut map = Default::default();
                ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let (w, h) = (desc.Width as usize, desc.Height as usize);
                let fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
                let mut rgba = vec![0u8; w * h * 4];
                let enc = |v: f32| {
                    let v = v.clamp(0.0, 1.0);
                    let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                    (s * 255.0).round() as u8
                };
                for y in 0..h {
                    let row = (map.pData as *const u8).add(y * map.RowPitch as usize);
                    for x in 0..w {
                        let o = (y * w + x) * 4;
                        if fp16 {
                            let p = row.add(x * 8) as *const u16;
                            let a = half_to_f32(*p.add(3));
                            // Premultiplied: un-premultiply to show the colour, alpha kept.
                            let k = if a > 0.0 { 1.0 / (a * white) } else { 0.0 };
                            rgba[o] = enc(half_to_f32(*p) * k);
                            rgba[o + 1] = enc(half_to_f32(*p.add(1)) * k);
                            rgba[o + 2] = enc(half_to_f32(*p.add(2)) * k);
                            rgba[o + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
                        } else {
                            let p = row.add(x * 4);
                            let a = *p.add(3) as f32 / 255.0;
                            let un = |v: u8| if a > 0.0 { ((v as f32 / a).min(255.0)) as u8 } else { 0 };
                            rgba[o] = un(*p.add(2));
                            rgba[o + 1] = un(*p.add(1));
                            rgba[o + 2] = un(*p);
                            rgba[o + 3] = *p.add(3);
                        }
                    }
                }
                ctx.Unmap(&staging, 0);
                let out = dir.join(format!("{n:03}_{ms:06.0}{}.png", if warp { "_warp" } else { "" }));
                std::thread::spawn(move || {
                    let _ = image::RgbaImage::from_raw(w as u32, h as u32, rgba).map(|i| i.save(out));
                });
                Ok(())
            }
        })();
        if let Err(e) = r {
            crate::trace::mark(format!("frame dump failed: {e}"));
        }
    }

    /// Test hook beside `dump_frame`: the HDR path's 8-bit UI layer's alpha, as `<file>-ui.png`.
    fn dump_ui(&self, ui: &ID2D1Bitmap1) {
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(path) = std::env::var_os("LOOKER_TEST_FRAME_DUMP").map(std::path::PathBuf::from) else { return };
        {
            let mut last = LAST.lock().unwrap();
            if last.is_some_and(|t| t.elapsed().as_millis() < 500) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        unsafe {
            let size = ui.GetPixelSize();
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let Ok(cpu) = self.dev.dc.CreateBitmap(size, None, 0, &props) else { return };
            if cpu.CopyFromBitmap(None, ui, None).is_err() {
                return;
            }
            let Ok(map) = cpu.Map(D2D1_MAP_OPTIONS_READ) else { return };
            let (w, h) = (size.width as usize, size.height as usize);
            let mut grey = vec![0u8; w * h];
            for y in 0..h {
                let row = map.bits.add(y * map.pitch as usize);
                for x in 0..w {
                    grey[y * w + x] = *row.add(x * 4 + 3);
                }
            }
            let _ = cpu.Unmap();
            let out = path.with_file_name(format!("{}-ui.png", path.file_stem().unwrap_or_default().to_string_lossy()));
            let _ = image::GrayImage::from_raw(w as u32, h as u32, grey).map(|i| i.save(out));
        }
    }

    /// Test hook: `LOOKER_TEST_FRAME_DUMP=<file.png>` writes the frame as presented, its alpha as grey (how much
    /// of Windows' backdrop shows through: white solid, black clear), at most twice a second. Captures can't show
    /// it (the backdrop is DWM's).
    fn dump_frame(&self) {
        use std::sync::OnceLock;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING};
        static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(path) = PATH.get_or_init(|| std::env::var_os("LOOKER_TEST_FRAME_DUMP").map(std::path::PathBuf::from)) else { return };
        {
            let mut last = LAST.lock().unwrap();
            if last.is_some_and(|t| t.elapsed().as_millis() < 500) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let r = (|| -> Result<()> {
            unsafe {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                back.GetDesc(&mut desc);
                let sd = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
                let mut staging = None;
                self.dev.d3d.CreateTexture2D(&sd, None, Some(&mut staging))?;
                let staging = staging.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                let ctx = self.dev.d3d.GetImmediateContext()?;
                ctx.CopyResource(&staging, &back);
                let mut map = Default::default();
                ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let (w, h) = (desc.Width as usize, desc.Height as usize);
                let fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
                let mut grey = vec![0u8; w * h];
                for y in 0..h {
                    let row = map.pData as *const u8;
                    let row = row.add(y * map.RowPitch as usize);
                    for x in 0..w {
                        grey[y * w + x] = if fp16 {
                            let a = *(row.add(x * 8 + 6) as *const u16);
                            (half_to_f32(a).clamp(0.0, 1.0) * 255.0).round() as u8
                        } else {
                            *row.add(x * 4 + 3)
                        };
                    }
                }
                ctx.Unmap(&staging, 0);
                let _ = image::GrayImage::from_raw(w as u32, h as u32, grey).map(|i| i.save(path));
                Ok(())
            }
        })();
        if let Err(e) = r {
            crate::trace::mark(format!("frame dump failed: {e}"));
        }
    }

    /// A subtitle's text as a picture, made outside a frame (Direct2D isn't mid-draw): `layout` (DIPs; in
    /// `look.colour` where it has no colour of its own) drawn as `look` says: an outline round its letters, a
    /// soft shadow below, a box behind each line or all of them. Premultiplied BGRA at the display's DPI; returns
    /// it with its size in DIPs and where the layout's origin sits in it (the margin the outline, shadow and box
    /// take).
    pub fn styled_text(&self, layout: &IDWriteTextLayout, look: &TextLook) -> Result<(ID2D1Bitmap1, f32, f32, f32)> {
        unsafe {
            let dc = &self.dev.dc;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let outline = look.outline.max(0.0);
            let shadowed = look.shadow > 0.004;
            let (sx, sy) = (look.shadow_distance * 0.33, look.shadow_distance);
            let blur = look.shadow_blur.max(0.0);
            let boxed = look.backdrop != 0 && look.backdrop_alpha > 0.004;
            let (bx, by) = (look.size * 0.3, if look.backdrop == 2 { look.size * 0.22 } else { look.size * 0.06 });
            let mut pad = outline + 2.0;
            if shadowed {
                pad = pad.max(outline + blur * 3.0 + sx.max(sy) + 2.0);
            }
            if boxed {
                pad = pad.max(bx.max(by) + 2.0);
            }
            let pad = pad.ceil();
            // The layout's whole width (its text is aligned within it), and its lines' height.
            let (w, h) = (m.layoutWidth + 2.0 * pad, m.height + 2.0 * pad);
            let k = self.dpi / 96.0;
            let (pw, ph) = (((w * k).ceil() as u32).clamp(1, self.max_bitmap_size()), ((h * k).ceil() as u32).clamp(1, self.max_bitmap_size()));
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let out = dc.CreateBitmap(D2D_SIZE_U { width: pw, height: ph }, None, 0, &props)?;
            let prev = dc.GetTarget().ok();
            let (mut dx, mut dy) = (0.0f32, 0.0f32);
            dc.GetDpi(&mut dx, &mut dy);
            let mut world = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut world);
            let ink = dc.CreateSolidColorBrush(&rgb(look.colour), None)?;
            let at = windows_numerics::Vector2 { X: pad, Y: pad };
            // The boxes: each line's ink (hit-tested, so a centred line's box is its own width), or all of them.
            let mut boxes: Vec<D2D_RECT_F> = Vec::new();
            if boxed {
                let mut n = 0u32;
                let _ = layout.GetLineMetrics(None, &mut n);
                let mut lines = vec![DWRITE_LINE_METRICS::default(); n as usize];
                if n > 0 {
                    layout.GetLineMetrics(Some(&mut lines), &mut n)?;
                }
                let mut start = 0u32;
                let mut y = 0.0f32;
                for l in &lines {
                    let len = l.length - l.trailingWhitespaceLength;
                    if len > 0 {
                        let mut count = 0u32;
                        let _ = layout.HitTestTextRange(start, len, 0.0, 0.0, None, &mut count);
                        let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); count.max(1) as usize];
                        if layout.HitTestTextRange(start, len, 0.0, 0.0, Some(&mut hits), &mut count).is_ok() && count > 0 {
                            let left = hits[..count as usize].iter().map(|r| r.left).fold(f32::MAX, f32::min);
                            let right = hits[..count as usize].iter().map(|r| r.left + r.width).fold(f32::MIN, f32::max);
                            boxes.push(D2D_RECT_F { left: pad + left - bx, top: pad + y - by, right: pad + right + bx, bottom: pad + y + l.height + by });
                        }
                    }
                    start += l.length;
                    y += l.height;
                }
                if look.backdrop == 2 && !boxes.is_empty() {
                    let all = boxes.iter().fold(boxes[0], |a, b| D2D_RECT_F { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) });
                    boxes = vec![all];
                }
            }
            // The text's shape alone, for the outline and shadow to grow from.
            let shape = dc.CreateCommandList()?;
            dc.SetTarget(&shape);
            dc.SetDpi(self.dpi, self.dpi);
            dc.BeginDraw();
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            dc.DrawTextLayout(at, layout, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
            let drew = dc.EndDraw(None, None);
            let closed = shape.Close();
            let r = drew.and(closed).and_then(|_| {
                dc.SetTarget(&out);
                dc.SetDpi(self.dpi, self.dpi);
                dc.BeginDraw();
                dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                if !boxes.is_empty() {
                    // One geometry, filled once: where lines' boxes overlap they don't darken.
                    let factory = dc.GetFactory()?;
                    let mut parts: Vec<Option<ID2D1Geometry>> = Vec::new();
                    for b in &boxes {
                        let radius = look.backdrop_round * (b.bottom - b.top);
                        parts.push(Some(crate::squircle::Shape::new(dc, *b, radius).geometry(dc)?));
                    }
                    let group = factory.CreateGeometryGroup(D2D1_FILL_MODE_WINDING, &parts)?;
                    let fill = dc.CreateSolidColorBrush(&rgba(look.backdrop_colour, look.backdrop_alpha), None)?;
                    dc.FillGeometry(&group, &fill, None);
                }
                // The outline: the shape grown, its edge softened a little; the shadow: from that, blurred, lower.
                let grown: ID2D1Image = if outline > 0.01 {
                    let grow = dc.CreateEffect(&CLSID_D2D1Morphology)?;
                    grow.SetInput(0, &shape, true);
                    set_u32(&grow, D2D1_MORPHOLOGY_PROP_MODE.0 as u32, D2D1_MORPHOLOGY_MODE_DILATE.0 as u32)?;
                    let kernel = ((2.0 * outline * k).round() as u32 + 1).clamp(1, 99);
                    e_u32(&grow, D2D1_MORPHOLOGY_PROP_WIDTH.0 as u32, kernel)?;
                    e_u32(&grow, D2D1_MORPHOLOGY_PROP_HEIGHT.0 as u32, kernel)?;
                    grow.GetOutput()?
                } else {
                    shape.cast()?
                };
                if shadowed {
                    let drop = shadow_in(dc, &grown, blur.max(0.01), look.shadow_colour, look.shadow)?;
                    let below = windows_numerics::Vector2 { X: sx, Y: sy };
                    dc.DrawImage(&drop.GetOutput()?, Some(&below), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                }
                if outline > 0.01 {
                    let edge = shadow_in(dc, &grown, (0.45 * k).max(0.5), look.outline_colour, 0.92)?;
                    dc.DrawImage(&edge.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                }
                dc.DrawTextLayout(at, layout, &ink, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                dc.EndDraw(None, None).map(|_| ())
            });
            dc.SetTarget(prev.as_ref());
            dc.SetDpi(dx, dy);
            dc.SetTransform(&world);
            r.map(|_| (out, pw as f32 / k, ph as f32 / k, pad))
        }
    }

    pub fn max_bitmap_size(&self) -> u32 {
        unsafe { self.dev.dc.GetMaximumBitmapSize() }
    }

    /// Premultiplied BGRA pixels → GPU bitmap (96 dpi; always drawn into an explicit rect).
    pub fn bitmap(&self, width: u32, height: u32, pixels: &[u8]) -> Result<ID2D1Bitmap1> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            self.dev.dc.CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pixels.as_ptr() as _),
                width * 4,
                &props,
            )
        }
    }

    /// A bitmap for the photo layer: as `bitmap` when the pixels are already in the display's space (SDR, where
    /// the decoder converted them), else converted from `colour` into scRGB once, here, on the GPU.
    pub fn photo_bitmap(&self, width: u32, height: u32, pixels: &[u8], colour: &crate::imaging::Colour) -> Result<ID2D1Bitmap1> {
        let src = self.photo_source(width, height, Some(pixels), colour)?;
        self.photo_finish(src, width, height, colour)
    }

    /// Bytes per pixel of a decode in `colour`: half floats for HDR, else BGRA.
    pub fn photo_bpp(colour: &crate::imaging::Colour) -> u32 {
        if matches!(colour, crate::imaging::Colour::Linear { .. }) { 8 } else { 4 }
    }

    /// The decode's pixels as a bitmap in their own format, or an empty one for `photo_band` to fill.
    pub fn photo_source(&self, width: u32, height: u32, pixels: Option<&[u8]>, colour: &crate::imaging::Colour) -> Result<ID2D1Bitmap1> {
        let bpp = Self::photo_bpp(colour);
        let format = if bpp == 8 { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM };
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            self.dev.dc.CreateBitmap(D2D_SIZE_U { width, height }, pixels.map(|p| p.as_ptr() as _), width * bpp, &props)
        }
    }

    /// Copies what rows `top..bottom` of `pixels` (the whole decode, `width` wide) have of `t` into its
    /// `photo_source` bitmap.
    pub fn photo_band(&self, t: &Tile, width: u32, pixels: &[u8], top: u32, bottom: u32, colour: &crate::imaging::Colour) -> Result<()> {
        let (r0, r1) = (top.max(t.y), bottom.min(t.y + t.h));
        if r0 >= r1 {
            return Ok(());
        }
        let bpp = Self::photo_bpp(colour) as usize;
        let stride = width as usize * bpp;
        let r = D2D_RECT_U { left: 0, top: r0 - t.y, right: t.w, bottom: r1 - t.y };
        unsafe { t.bmp.CopyFromMemory(Some(&r), pixels[r0 as usize * stride + t.x as usize * bpp..].as_ptr() as _, stride as u32) }
    }

    /// A small copy of a tiled photo (`TILES_OVERVIEW` long at most) for everything that draws it but the viewer's
    /// own photo: previews, transitions, edit mode. Made on the GPU from the finished tiles, in their format.
    pub fn photo_overview(&self, t: &Tiles) -> Result<ID2D1Bitmap1> {
        let k = (TILES_OVERVIEW as f32 / t.width.max(t.height) as f32).min(1.0);
        let (ow, oh) = (((t.width as f32 * k).round() as u32).max(1), ((t.height as f32 * k).round() as u32).max(1));
        unsafe {
            let dc = &self.dev.dc;
            let format = t.tiles[0].bmp.GetPixelFormat().format;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let out = dc.CreateBitmap(D2D_SIZE_U { width: ow, height: oh }, None, 0, &props)?;
            let prev = dc.GetTarget().ok();
            dc.SetTarget(&out);
            dc.SetDpi(96.0, 96.0);
            dc.BeginDraw();
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let aa = dc.GetAntialiasMode();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let (sx, sy) = (ow as f32 / t.width as f32, oh as f32 / t.height as f32);
            for tile in &t.tiles {
                let c = tile.cell;
                let dest = D2D_RECT_F { left: c.left as f32 * sx, top: c.top as f32 * sy, right: c.right as f32 * sx, bottom: c.bottom as f32 * sy };
                dc.DrawBitmap(&tile.bmp, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&tile.source()), None);
            }
            dc.SetAntialiasMode(aa);
            let r = dc.EndDraw(None, None);
            dc.SetTarget(prev.as_ref());
            dc.SetDpi(self.dpi, self.dpi);
            r.map(|_| out)
        }
    }

    /// A tiled photo (one too big for a single bitmap) at `dest`, as [`draw_photo_px`](Self::draw_photo_px) with
    /// `pixels` draws a full-size one: only the tiles that land inside `visible` (DIPs, no transform), each its own
    /// cell (the apron only feeds the filter at the seams), edges aliased so neighbours meet without a hairline.
    /// Under scRGB an SDR photo isn't clamped at SDR white below 100 % (`draw_clamped`): the cubic filter's
    /// ringing over a huge photo zoomed out is far below what PDF text showed.
    pub fn draw_photo_tiles(&self, t: &Tiles, dest: D2D_RECT_F, visible: D2D_RECT_F, opacity: f32) {
        unsafe {
            let dc = &self.dev.dc;
            let mut world = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut world);
            let (sx, sy) = ((dest.right - dest.left) / t.width as f32, (dest.bottom - dest.top) / t.height as f32);
            let world_scale = (world.M11 * world.M11 + world.M12 * world.M12).sqrt();
            let mode = if sx * world_scale * self.dpi / 96.0 >= PIXELS_FROM { D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR } else { D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC };
            let aa = dc.GetAntialiasMode();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            for tile in &t.tiles {
                let c = tile.cell;
                let r = D2D_RECT_F { left: dest.left + c.left as f32 * sx, top: dest.top + c.top as f32 * sy, right: dest.left + c.right as f32 * sx, bottom: dest.top + c.bottom as f32 * sy };
                // Its bounds on screen (the transform turns quarter turns at most), skipped when off it.
                let (mut l, mut tp, mut rt, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for (x, y) in [(r.left, r.top), (r.right, r.top), (r.left, r.bottom), (r.right, r.bottom)] {
                    let (px, py) = (x * world.M11 + y * world.M21 + world.M31, x * world.M12 + y * world.M22 + world.M32);
                    (l, tp, rt, b) = (l.min(px), tp.min(py), rt.max(px), b.max(py));
                }
                if rt < visible.left || l > visible.right || b < visible.top || tp > visible.bottom {
                    continue;
                }
                dc.DrawBitmap(&tile.bmp, Some(&r), opacity, mode, Some(&tile.source()), None);
            }
            dc.SetAntialiasMode(aa);
        }
    }

    /// A `photo_source` bitmap made ready for the photo layer (`photo_bitmap`).
    pub fn photo_finish(&self, src: ID2D1Bitmap1, width: u32, height: u32, colour: &crate::imaging::Colour) -> Result<ID2D1Bitmap1> {
        if let crate::imaging::Colour::Linear { absolute, peak } = *colour {
            return self.hdr_bitmap(src, width, height, absolute, peak);
        }
        if matches!(colour, crate::imaging::Colour::Display) {
            return Ok(src);
        }
        if let Space::Icc(monitor) = &self.space {
            // An SDR monitor with a profile: converted to it here, once, on the GPU (it was WIC's transform on the
            // CPU in every decode: +16-39 ms for a screen-size one). A profile Direct2D won't take leaves the pixels
            // as they are, as a failed CPU conversion did.
            unsafe {
                let dc = &self.dev.dc;
                let Ok(to) = dc.CreateColorContext(D2D1_COLOR_SPACE_CUSTOM, Some(monitor)) else { return Ok(src) };
                let fx = colour_manage(dc, &src.cast()?, &colour_context(dc, colour)?, &to, true)?;
                let out = bake_as(dc, &fx.GetOutput()?, width, height, DXGI_FORMAT_B8G8R8A8_UNORM);
                dc.SetDpi(self.dpi, self.dpi);
                return out;
            }
        }
        if !self.space.is_scrgb() {
            return Ok(src);
        }
        unsafe {
            let dc = &self.dev.dc;
            let fx = to_scrgb(dc, &src.cast()?, &colour_context(dc, colour)?, self.space.white_scale(), true)?;
            let out = bake(dc, &fx.GetOutput()?, width, height);
            dc.SetDpi(self.dpi, self.dpi);
            out
        }
    }

    /// An HDR decode (half floats, see imaging/hdr.rs) on the photo layer: SDR white lifted to the display's
    /// (unless the pixels are `absolute` scRGB), and tone-mapped down to the panel's peak when they go past it.
    fn hdr_bitmap(&self, src: ID2D1Bitmap1, width: u32, height: u32, absolute: bool, peak: f32) -> Result<ID2D1Bitmap1> {
        unsafe {
            let dc = &self.dev.dc;
            if !self.space.is_scrgb() {
                return Ok(src);
            }
            let k = if absolute { 1.0 } else { self.space.white_scale() };
            let mut out: ID2D1Image = scale_rgb(dc, &src.cast()?, k)?.GetOutput()?;
            let content_nits = peak * k * 80.0;
            let panel_nits = colour::peak_nits();
            if content_nits > panel_nits * 1.02 {
                let tm = dc.CreateEffect(&CLSID_D2D1HdrToneMap)?;
                tm.SetInput(0, &out, true);
                set_f32(&tm, D2D1_HDRTONEMAP_PROP_INPUT_MAX_LUMINANCE.0 as u32, content_nits)?;
                set_f32(&tm, D2D1_HDRTONEMAP_PROP_OUTPUT_MAX_LUMINANCE.0 as u32, panel_nits)?;
                set_u32(&tm, D2D1_HDRTONEMAP_PROP_DISPLAY_MODE.0 as u32, D2D1_HDRTONEMAP_DISPLAY_MODE_HDR.0 as u32)?;
                out = tm.GetOutput()?;
            }
            let baked = bake(dc, &out, width, height);
            dc.SetDpi(self.dpi, self.dpi);
            baked
        }
    }

    /// A colour of the photo layer (the viewport's fill, a PDF's paper) from sRGB: as is under SDR, linear and
    /// at SDR white's level under scRGB.
    pub fn photo_rgb(&self, hex: u32) -> D2D1_COLOR_F {
        let c = rgb(hex);
        if !self.space.is_scrgb() {
            return c;
        }
        let k = self.space.white_scale();
        D2D1_COLOR_F { r: colour::srgb_to_linear(c.r) * k, g: colour::srgb_to_linear(c.g) * k, b: colour::srgb_to_linear(c.b) * k, a: c.a }
    }
    /// A Windows shell icon `dip` DIPs across, centred in `r` and pixel-snapped so it stays crisp: at its own
    /// size when that's no bigger than needed (drawn 1:1), else scaled down to `dip`. In its own colours, or
    /// recoloured in `tint`. Made a GPU bitmap on first use.
    pub fn draw_icon(&self, icon: &std::sync::Arc<crate::shell_icons::Icon>, r: D2D_RECT_F, dip: f32, opacity: f32, tint: Option<u32>) {
        let Some(bmp) = self.icon_bitmap(icon, tint) else { return };
        let scale = self.dpi / 96.0;
        let need = dip * scale;
        let (w, h) = if icon.w as f32 <= need + 0.5 { (icon.w as f32, icon.h as f32) } else { (need, need * icon.h as f32 / icon.w as f32) };
        let (w, h) = (w / scale, h / scale);
        let x = self.snap(r.left + (r.right - r.left - w) / 2.0);
        let y = self.snap(r.top + (r.bottom - r.top - h) / 2.0);
        self.draw_bitmap(&bmp, rect(x, y, w, h), opacity);
    }

    /// An icon `w` DIPs across about `at`, whatever its own size: one on the move, between two sizes.
    pub fn draw_icon_scaled(&self, icon: &std::sync::Arc<crate::shell_icons::Icon>, at: (f32, f32), w: f32, opacity: f32) {
        let Some(bmp) = self.icon_bitmap(icon, None) else { return };
        let h = w * icon.h as f32 / icon.w.max(1) as f32;
        self.draw_bitmap(&bmp, rect(at.0 - w / 2.0, at.1 - h / 2.0, w, h), opacity);
    }

    /// An icon's GPU bitmap (in `tint`), made on first use.
    fn icon_bitmap(&self, icon: &std::sync::Arc<crate::shell_icons::Icon>, tint: Option<u32>) -> Option<ID2D1Bitmap1> {
        let key = (std::sync::Arc::as_ptr(icon) as usize, tint);
        let frame = self.frame.get();
        let mut cache = self.icons.borrow_mut();
        if !cache.contains_key(&key) {
            let px = match tint {
                Some(t) => crate::shell_icons::tinted(icon, t),
                None => icon.bgra.clone(),
            };
            let bmp = self.bitmap(icon.w, icon.h, &px).ok()?;
            let bytes = self.icon_bytes.get() + px.len();
            self.icon_bytes.set(bytes);
            if bytes > ICONS_KEPT {
                // The longest undrawn go, down to three quarters (never this frame's).
                let mut ages: Vec<(u64, (usize, Option<u32>), usize)> = cache.iter().filter(|(_, v)| v.2 < frame).map(|(k, v)| (v.2, *k, v.0.bgra.len())).collect();
                ages.sort_unstable_by_key(|a| a.0);
                let mut left = bytes;
                for (_, k, n) in ages {
                    if left <= ICONS_KEPT * 3 / 4 {
                        break;
                    }
                    cache.remove(&k);
                    left -= n;
                }
                self.icon_bytes.set(left);
            }
            cache.insert(key, (icon.clone(), bmp, frame));
        }
        let (_, bmp, used) = cache.get_mut(&key)?;
        *used = frame;
        Some(bmp.clone())
    }

    /// The soft drop shadow under a floating surface `r` with corner `radius`: a real Gaussian
    /// blur of its shape, a touch below it, so it fades out evenly all round and lighter round the corners, as a
    /// blurred shape does (stacked rounded rings were as dark into the corners as along the edges, which read as
    /// heavy corners on the light themes). The blurred corner is worked out once per radius and DPI on the CPU and
    /// drawn in nine pieces, the edges and middle stretched.
    /// False when the surface is too small for it (the caller draws the plain stepped shadow instead).
    pub fn soft_shadow(&self, r: D2D_RECT_F, radius: f32, opacity: f32) -> bool {
        self.cast_shadow(r, radius, opacity, SOFT)
    }

    /// The deep shadow under Settings, dialogs and the command palette (stronger): wide, dark and
    /// lower, under the soft one.
    pub fn deep_shadow(&self, r: D2D_RECT_F, radius: f32, opacity: f32) {
        self.cast_shadow(r, radius, opacity, DEEP);
    }

    /// The shadow under a text box rising (`ui::lift`), `k` of the way: it drops as the box goes up.
    pub fn lift_shadow(&self, r: D2D_RECT_F, radius: f32, opacity: f32, k: f32) {
        let up = LIFT.drop * (1.0 - k);
        self.cast_shadow(D2D_RECT_F { top: r.top - up, bottom: r.bottom - up, ..r }, radius, opacity, LIFT);
    }

    fn cast_shadow(&self, r: D2D_RECT_F, radius: f32, opacity: f32, cast: Cast) -> bool {
        if opacity <= 0.0 {
            return true;
        }
        // Its pixels a DIP. A wide blur has nothing fine in it: made small and stretched, or it'd take a tenth of a
        // second to work out at 200 %.
        let s = (self.dpi / 96.0).min(MAX_SIGMA_PX / cast.sigma);
        // The corners as drawn, how continuous they are in eighths.
        let (radius, round) = crate::squircle::fit(&r, radius);
        let round = (round * 8.0).round();
        let key = ((radius * 4.0).round() as u32, round as u32, self.dpi.round() as u32, (cast.sigma * 100.0).round() as u32);
        let mut cache = self.shadows.borrow_mut();
        if !cache.contains_key(&key) {
            let Some(made) = shadow_square(radius * s, round / 8.0, cast.sigma * s, cast.dark).and_then(|(px, n, pad)| self.bitmap(n, n, &px).ok().map(|b| (b, pad))) else { return false };
            cache.insert(key, made);
        }
        let Some((bmp, pad)) = cache.get(&key) else { return false };
        let pad = *pad as f32;
        let n = unsafe { bmp.GetPixelSize() }.width as f32;
        // The square: the shape `pad` in from each side; a corner piece reaches `pad` past the end of the curve,
        // so the 2 pixels in the middle are pure edge, stretched along the sides.
        let c = (n - 2.0) / 2.0;
        let grow = pad / s;
        let out = D2D_RECT_F { left: self.snap(r.left - grow), top: self.snap(r.top - grow + cast.drop), right: self.snap(r.right + grow), bottom: self.snap(r.bottom + grow + cast.drop) };
        // A surface smaller than two corners' reach: none, or the deep one's corners cut where they meet (the palette
        // with one result, a short dialog), far enough in to be as dark as it gets.
        let half = ((out.right - out.left) / 2.0, (out.bottom - out.top) / 2.0);
        if !cast.cut && (c / s > half.0 || c / s > half.1) {
            return false;
        }
        let (cx, cy) = ((c / s).min(half.0), (c / s).min(half.1));
        let (xs, ys) = ([out.left, out.left + cx, out.right - cx, out.right], [out.top, out.top + cy, out.bottom - cy, out.bottom]);
        let (sxs, sys) = ([0.0, cx * s, n - cx * s, n], [0.0, cy * s, n - cy * s, n]);
        unsafe {
            for row in 0..3 {
                for col in 0..3 {
                    let d = D2D_RECT_F { left: xs[col], top: ys[row], right: xs[col + 1], bottom: ys[row + 1] };
                    if d.right - d.left <= 0.0 || d.bottom - d.top <= 0.0 {
                        continue;
                    }
                    let sr = D2D_RECT_F { left: sxs[col], top: sys[row], right: sxs[col + 1], bottom: sys[row + 1] };
                    self.dev.dc.DrawBitmap(bmp, Some(&d), opacity, D2D1_INTERPOLATION_MODE_LINEAR, Some(&sr), None);
                }
            }
        }
        true
    }

    pub fn draw_bitmap(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32) {
        if self.blank.get() {
            return;
        }
        unsafe {
            self.dev.dc.DrawBitmap(bmp, Some(&dest), opacity, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }

    /// `src` (in the bitmap's pixels) of a bitmap, scaled into `dest`.
    pub fn draw_bitmap_part(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, src: D2D_RECT_F, opacity: f32) {
        unsafe {
            self.dev.dc.DrawBitmap(bmp, Some(&dest), opacity, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&src), None);
        }
    }

    /// A photo-layer bitmap at `dest`. `sdr`: its colours lie between black and SDR white (an sRGB or
    /// monitor-profile decode, a PDF page). Under scRGB those are clamped there after scaling, as an 8-bit target
    /// does: the cubic filter rings at hard edges, and unclamped every letter of a PDF had a halo brighter than
    /// the paper (up to 115 % of SDR white) and a fringe below black. HDR and wide-gamut pixels go past both
    /// legitimately and are drawn as they are.
    pub fn draw_photo(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32, sdr: bool) {
        self.draw_photo_px(bmp, dest, opacity, sdr, false);
    }

    /// [`draw_photo`](Self::draw_photo), and `pixels`: the bitmap is the image's own pixels (a full-size decode),
    /// so at 100 % and above each one is drawn as a hard square (nearest neighbour), pin sharp for pixel
    /// peeping, instead of the cubic filter's blur. Nearest neighbour never rings, so it
    /// needs no clamp under scRGB either. Below 100 % it stays the high-quality cubic.
    /// Where an image `w` x `h` pixels drawn at `dest` (DIPs, no transform) goes when its pixels are drawn as hard
    /// squares: its corner on a whole device pixel and, at a whole zoom (100 %, 200 %, …, give or take a hair of
    /// float), exactly that many device pixels per image pixel. Nearest neighbour from half a pixel off, or at a
    /// scale of 0.9999, drops and doubles rows and columns: lines through the picture that came and went with the
    /// window's size. None below 100 % (drawn smooth, nothing to line up).
    pub fn pixel_rect(&self, dest: D2D_RECT_F, w: u32, h: u32) -> Option<D2D_RECT_F> {
        pixel_rect_at(dest, w, h, self.dpi / 96.0)
    }

    /// A photo layer's bitmap (a video picture) drawn on the UI layer, as a small preview inside a card. Under scRGB
    /// those bitmaps are linear FP16 at SDR white's level, which the 8-bit layer would take as sRGB values (far too
    /// contrasty, highlights blown out): brought down to SDR white, HDR highlights rolled off into it, and encoded.
    pub fn draw_photo_ui(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, sdr: bool) {
        if !self.space.is_scrgb() || unsafe { self.try_photo_ui(bmp, dest, sdr) }.is_err() {
            self.draw_photo(bmp, dest, 1.0, sdr);
        }
    }

    unsafe fn try_photo_ui(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, sdr: bool) -> Result<()> {
        unsafe {
            let dc = &self.dev.dc;
            let size = bmp.GetSize();
            if size.width <= 0.0 || size.height <= 0.0 {
                return Ok(());
            }
            let mut out: ID2D1Image = scale_rgb(dc, &bmp.cast()?, 1.0 / self.space.white_scale())?.GetOutput()?;
            let headroom = if sdr { 1.0 } else { self.space.headroom() };
            if headroom > 1.01 {
                // scRGB 1.0 is 80 nits: SDR white is there now.
                let tm = dc.CreateEffect(&CLSID_D2D1HdrToneMap)?;
                tm.SetInput(0, &out, true);
                set_f32(&tm, D2D1_HDRTONEMAP_PROP_INPUT_MAX_LUMINANCE.0 as u32, headroom * 80.0)?;
                set_f32(&tm, D2D1_HDRTONEMAP_PROP_OUTPUT_MAX_LUMINANCE.0 as u32, 80.0)?;
                set_u32(&tm, D2D1_HDRTONEMAP_PROP_DISPLAY_MODE.0 as u32, D2D1_HDRTONEMAP_DISPLAY_MODE_SDR.0 as u32)?;
                out = tm.GetOutput()?;
            }
            let enc = dc.CreateEffect(&CLSID_D2D1ColorManagement)?;
            enc.SetInput(0, &out, true);
            set_interface(&enc, D2D1_COLORMANAGEMENT_PROP_SOURCE_COLOR_CONTEXT.0 as u32, &dc.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?)?;
            set_interface(&enc, D2D1_COLORMANAGEMENT_PROP_DESTINATION_COLOR_CONTEXT.0 as u32, &dc.CreateColorContext(D2D1_COLOR_SPACE_SRGB, None)?)?;
            let clamped = color_matrix(dc, &enc.GetOutput()?, 1.0, 1.0, true)?;
            let mut world = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut world);
            let place = windows_numerics::Matrix3x2 {
                M11: (dest.right - dest.left) / size.width,
                M12: 0.0,
                M21: 0.0,
                M22: (dest.bottom - dest.top) / size.height,
                M31: dest.left,
                M32: dest.top,
            };
            dc.SetTransform(&(place * world));
            dc.DrawImage(&clamped.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.SetTransform(&world);
            Ok(())
        }
    }

    pub fn draw_photo_px(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32, sdr: bool, pixels: bool) {
        if pixels && self.device_scale(bmp, dest) >= PIXELS_FROM {
            unsafe {
                self.dev.dc.DrawBitmap(bmp, Some(&dest), opacity, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            }
            return;
        }
        if !sdr || !self.space.is_scrgb() || self.draw_clamped(bmp, dest, opacity).is_err() {
            self.draw_bitmap(bmp, dest, opacity);
        }
    }
}

/// `Gfx::pixel_rect` at `s` device pixels per DIP.
fn pixel_rect_at(dest: D2D_RECT_F, w: u32, h: u32, s: f32) -> Option<D2D_RECT_F> {
    if w == 0 || h == 0 {
        return None;
    }
    let k = (dest.right - dest.left) * s / w as f32;
    if k < PIXELS_FROM {
        return None;
    }
    // A whole zoom only when the float hair moves the far edge less than half a device pixel. A wider tolerance
    // (it was 1 %) snapped a 6000-pixel photo mid-animation from 99.1 % to 100 %, 57 pixels bigger out of its
    // corner, so zooming to and from 100 % jolted for a few frames.
    let near = k.round().max(1.0);
    let k = if (k - near).abs() * (w.max(h) as f32) < 0.5 { near } else { k };
    let left = (dest.left * s).round() / s;
    let top = (dest.top * s).round() / s;
    Some(D2D_RECT_F { left, top, right: left + w as f32 * k / s, bottom: top + h as f32 * k / s })
}

impl Gfx {
    /// Device pixels per bitmap pixel when `bmp` is drawn into `dest` under the current transform.
    fn device_scale(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F) -> f32 {
        unsafe {
            let size = bmp.GetSize();
            if size.width <= 0.0 {
                return 0.0;
            }
            let mut world = windows_numerics::Matrix3x2::identity();
            self.dev.dc.GetTransform(&mut world);
            let world_scale = (world.M11 * world.M11 + world.M12 * world.M12).sqrt();
            (dest.right - dest.left) / size.width * world_scale * self.dpi / 96.0
        }
    }

    /// A photo being edited (app/edit.rs): `bmp` drawn into `dest`, mirrored left to right first (`flip`), turned
    /// `angle` degrees clockwise about its middle, through `p`'s tone and colour, clipped at SDR white: as
    /// `photoedit::apply` will write it (its curves as a table transfer on sRGB values, its saturation as a colour
    /// matrix; on scRGB the values go down to 0..1 and through the sRGB curve on the way in, back on the way out).
    /// Resampled inside the effect graph, as `draw_clamped` does.
    pub fn draw_photo_edit(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, angle: f32, flip: bool, p: &crate::photoedit::Params) -> Result<()> {
        unsafe {
            let dc = &self.dev.dc;
            let size = bmp.GetSize();
            if size.width <= 0.0 || size.height <= 0.0 {
                return Ok(());
            }
            let mut world = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut world);
            let sx = (dest.right - dest.left) / size.width;
            let place = windows_numerics::Matrix3x2 {
                M11: if flip { -sx } else { sx },
                M12: 0.0,
                M21: 0.0,
                M22: (dest.bottom - dest.top) / size.height,
                M31: if flip { dest.right } else { dest.left },
                M32: dest.top,
            };
            let (cx, cy) = ((dest.left + dest.right) / 2.0, (dest.top + dest.bottom) / 2.0);
            let (s, c) = angle.to_radians().sin_cos();
            let turn = windows_numerics::Matrix3x2 { M11: c, M12: s, M21: -s, M22: c, M31: cx - cx * c + cy * s, M32: cy - cx * s - cy * c };
            let px = self.dpi / 96.0;
            let to_device = place * turn * world * windows_numerics::Matrix3x2 { M11: px, M12: 0.0, M21: 0.0, M22: px, M31: 0.0, M32: 0.0 };
            let affine = dc.CreateEffect(&CLSID_D2D12DAffineTransform)?;
            affine.SetInput(0, bmp, true);
            let m = [to_device.M11, to_device.M12, to_device.M21, to_device.M22, to_device.M31, to_device.M32];
            let bytes: Vec<u8> = m.iter().flat_map(|v| v.to_le_bytes()).collect();
            affine.SetValue(D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &bytes)?;
            set_u32(&affine, D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0 as u32, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC.0 as u32)?;
            use crate::photoedit as pe;
            let wb = pe::wb_gains(p);
            // The curves over sRGB values, `n` steps from 0 to 1 (`f` maps a step's input first).
            let curves = |n: usize, f: &dyn Fn(f32) -> f32| -> [Vec<f32>; 3] { std::array::from_fn(|c| (0..n).map(|i| pe::tone(p, &wb, c, f(i as f32 / (n - 1) as f32))).collect()) };
            // Saturation, then vibrance (round 3): HSV saturation through its curve, hue and value kept.
            let saturate = |src: &ID2D1Image| -> Result<ID2D1Effect> {
                let sat = saturation(dc, src, &pe::saturation_matrix(p))?;
                if p.vibrance.abs() < 0.005 {
                    return Ok(sat);
                }
                let curve: Vec<f32> = (0..1024).map(|i| pe::vibrance_curve(p.vibrance, i as f32 / 1023.0)).collect();
                vibrance(dc, &sat.GetOutput()?, curve)
            };
            let out = if self.space.is_scrgb() {
                // Linear: down to SDR white = 1 (clamped), into sRGB values with the curves on top (a fine table: linear
                // steps are coarse in the shadows), the saturation, back to linear and up again.
                let k = self.space.white_scale();
                let down = color_matrix(dc, &affine.GetOutput()?, 1.0 / k, 1.0, true)?;
                // The table can't be indexed by linear values directly (it'd need thousands of steps for the
                // shadows, and a table that long is refused: E_INVALIDARG, the preview fell back to the plain photo
                // under HDR): a 1/2.2 gamma first, the table indexed by that.
                let encode = |v: f32| if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                let decode = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
                let gamma = gamma_transfer(dc, &down.GetOutput()?, 1.0 / 2.2)?;
                let toned = table_transfer(dc, &gamma.GetOutput()?, &curves(1024, &|g: f32| encode(g.powf(2.2))))?;
                let sat = saturate(&toned.GetOutput()?)?;
                let back: Vec<f32> = (0..1024).map(|i| decode(i as f32 / 1023.0)).collect();
                let lin = table_transfer(dc, &sat.GetOutput()?, &[back.clone(), back.clone(), back])?;
                color_matrix(dc, &lin.GetOutput()?, k, 1.0, false)?
            } else {
                let toned = table_transfer(dc, &affine.GetOutput()?, &curves(1024, &|v| v))?;
                saturate(&toned.GetOutput()?)?
            };
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            dc.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
            dc.DrawImage(&out.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            dc.SetTransform(&world);
            Ok(())
        }
    }

    fn draw_clamped(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32) -> Result<()> {
        unsafe {
            let dc = &self.dev.dc;
            let size = bmp.GetSize();
            if size.width <= 0.0 || size.height <= 0.0 {
                return Ok(());
            }
            // D2D runs an effect graph at its inputs' resolution and resamples the result, so a clamp on the
            // bitmap would come before the overshoot. The resampling is done inside the graph instead (bitmap to
            // device pixels, high-quality cubic), then the clamp: down to SDR white = 1, clamped, back up (with
            // the opacity), drawn 1:1 in pixels.
            let mut world = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut world);
            let place = windows_numerics::Matrix3x2 {
                M11: (dest.right - dest.left) / size.width,
                M12: 0.0,
                M21: 0.0,
                M22: (dest.bottom - dest.top) / size.height,
                M31: dest.left,
                M32: dest.top,
            };
            let px = self.dpi / 96.0;
            let to_device = place * world * windows_numerics::Matrix3x2 { M11: px, M12: 0.0, M21: 0.0, M22: px, M31: 0.0, M32: 0.0 };
            let affine = dc.CreateEffect(&CLSID_D2D12DAffineTransform)?;
            affine.SetInput(0, bmp, true);
            let m = [to_device.M11, to_device.M12, to_device.M21, to_device.M22, to_device.M31, to_device.M32];
            let bytes: Vec<u8> = m.iter().flat_map(|v| v.to_le_bytes()).collect();
            affine.SetValue(D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &bytes)?;
            set_u32(&affine, D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0 as u32, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC.0 as u32)?;
            let k = self.space.white_scale();
            let down = color_matrix(dc, &affine.GetOutput()?, 1.0 / k, 1.0, true)?;
            let up = color_matrix(dc, &down.GetOutput()?, k, opacity, false)?;
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            dc.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
            dc.DrawImage(&up.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            dc.SetTransform(&world);
            Ok(())
        }
    }

    /// The preview-area checkerboard: two greys a hair apart (near-black, or near-white in the light theme) in
    /// 8-DIP squares, rendered at the display's DPI so the squares stay crisp and whole-pixel, anchored at the
    /// viewport's top-left.
    pub fn checkerboard(&mut self, r: D2D_RECT_F) {
        let squares = crate::theme::t().checker;
        let key = squares[0] ^ (squares[1] << 1);
        #[allow(non_snake_case)]
        let (DARK, LIGHT) = (squares[0], squares[1]);
        let scale = self.dpi / 96.0;
        if self.checker.as_ref().is_none_or(|(_, d, k)| *d != self.dpi || *k != key) {
            let cell = (8.0 * scale).round().max(1.0) as u32;
            let n = cell * 2;
            // Under scRGB the tile is half floats at the photo layer's level (`photo_rgb`).
            let scrgb = self.space.is_scrgb();
            let bpp = if scrgb { 8 } else { 4 };
            let mut px = vec![0u8; (n * n * bpp) as usize];
            for y in 0..n {
                for x in 0..n {
                    let c = if (x < cell) == (y < cell) { LIGHT } else { DARK };
                    let i = ((y * n + x) * bpp) as usize;
                    if scrgb {
                        let l = self.photo_rgb(c);
                        for (k, v) in [l.r, l.g, l.b, 1.0].into_iter().enumerate() {
                            px[i + k * 2..i + k * 2 + 2].copy_from_slice(&colour::f16(v).to_le_bytes());
                        }
                    } else {
                        px[i] = (c & 0xFF) as u8;
                        px[i + 1] = ((c >> 8) & 0xFF) as u8;
                        px[i + 2] = ((c >> 16) & 0xFF) as u8;
                        px[i + 3] = 0xFF;
                    }
                }
            }
            unsafe {
                let format = if scrgb { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM };
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let Ok(tile) = self.dev.dc.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr() as _), n * bpp, &props) else {
                    return;
                };
                let bp = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_WRAP,
                    extendModeY: D2D1_EXTEND_MODE_WRAP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                };
                let Ok(brush) = self.dev.dc.CreateBitmapBrush(&tile, Some(&bp), None) else { return };
                self.checker = Some((brush, self.dpi, key));
            }
        }
        if let Some((brush, _, _)) = &self.checker {
            unsafe {
                brush.SetTransform(&windows_numerics::Matrix3x2::translation(r.left, r.top));
                self.dev.dc.FillRectangle(&r, brush);
            }
        }
    }

    pub fn fill(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dev.dc.FillRectangle(&r, &self.brush);
        }
    }

    /// Paints with the shared brush in `color`.
    fn paint(&self, color: D2D1_COLOR_F, draw: impl Fn(&ID2D1SolidColorBrush)) {
        unsafe { self.brush.SetColor(&color) };
        draw(&self.brush);
    }

    /// A gradient stop collection for `stops` (gamma 2.2, clamped), kept by its stops: they come from a theme's
    /// colours and fixed fades, so a handful cover a session (dropped past 256, when an animation fades one).
    pub fn gradient(&self, stops: &[D2D1_GRADIENT_STOP]) -> Option<ID2D1GradientStopCollection> {
        let key: Vec<u32> = stops.iter().flat_map(|s| [s.position, s.color.r, s.color.g, s.color.b, s.color.a]).map(f32::to_bits).collect();
        if let Some(c) = self.gradients.borrow().get(&key) {
            return Some(c.clone());
        }
        let rt: &ID2D1RenderTarget = &self.dev.dc;
        let coll = unsafe { rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()? };
        let mut cache = self.gradients.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, coll.clone());
        Some(coll)
    }

    /// `r` filled left to right from `c` at opacity `a0` to `c` at `a1` (the caret's typing streak, `ui::caret_fx`).
    pub fn fill_hgradient(&self, r: D2D_RECT_F, c: u32, a0: f32, a1: f32) {
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgba(c, a0) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgba(c, a1) }];
            let Some(coll) = self.gradient(&stops) else { return };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top },
                endPoint: windows_numerics::Vector2 { X: r.right, Y: r.top },
            };
            let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            self.dev.dc.FillRectangle(&r, &b);
        }
    }

    /// `r` with the app's corners (`squircle.rs`): continuous, or round where there's no room (circles, pills).
    /// Everything rounded is drawn with it, never with Direct2D's rounded rectangle.
    pub fn shape(&self, r: D2D_RECT_F, radius: f32) -> crate::squircle::Shape {
        crate::squircle::Shape::new(&self.dev.dc, r, radius)
    }

    pub fn fill_round(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        if self.blank.get() {
            return;
        }
        let shape = self.shape(r, radius);
        self.paint(color, |b| shape.fill(&self.dev.dc, b));
    }

    /// A circle.
    pub fn fill_circle(&self, x: f32, y: f32, radius: f32, color: D2D1_COLOR_F) {
        let e = D2D1_ELLIPSE { point: windows_numerics::Vector2 { X: x, Y: y }, radiusX: radius, radiusY: radius };
        unsafe {
            self.brush.SetColor(&color);
            self.dev.dc.FillEllipse(&e, &self.brush);
        }
    }

    /// How far the middle of `s`'s ink is under the middle of a line of `fmt`: what to raise it by to centre what shows.
    pub fn ink_drop(&self, s: &[u16], fmt: &IDWriteTextFormat) -> f32 {
        let Some((l, _)) = self.cached_layout(s, fmt, 100.0, 100.0, DWRITE_TEXT_ALIGNMENT_LEADING, LayoutKind::Plain) else { return 0.0 };
        unsafe { l.GetOverhangMetrics() }.map_or(0.0, |o| (o.bottom - o.top) / 2.0)
    }

    /// Where `s`'s ink starts and ends on a line of `fmt`, from where the line starts: an icon or a letter stands in from
    /// the edges of its cell, each by its own amount.
    pub fn ink(&self, s: &[u16], fmt: &IDWriteTextFormat) -> (f32, f32) {
        const W: f32 = 10_000.0;
        let Some((l, _)) = self.cached_layout(s, fmt, W, 100.0, DWRITE_TEXT_ALIGNMENT_LEADING, LayoutKind::Plain) else { return (0.0, 0.0) };
        unsafe { l.GetOverhangMetrics() }.map_or((0.0, 0.0), |o| (-o.left, W + o.right))
    }

    /// A line `width` wide just inside `r`'s rounded edge. Its corners are concentric with the fill's
    /// (`radius` less half the width along the inset centre line): at the full radius the line's corners came out
    /// squarer than the fill's, which showed past them in a faint rim on each diagonal.
    pub fn outline_round(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        let h = width / 2.0;
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        let rad = (radius - h).max(0.0);
        if self.line_round(r, rad, color, width).is_none() {
            let shape = self.shape(r, rad);
            self.paint(color, |b| shape.stroke(&self.dev.dc, b, width));
        }
    }

    /// `outline_round`'s line (`r` and `radius` its middle's) with its edges blended in linear light. Direct2D blends a
    /// partly covered pixel in sRGB values, where a light line half over a dark ground keeps a quarter of its light, so a
    /// thin line steps and thins round its corners; it takes no sRGB target to blend properly in. So the corners' pixels
    /// are worked out here, once (`corner_pixels`), and drawn as a mask, the straights as rectangles. None, and nothing
    /// drawn, where the pixels wouldn't line up: an edge off the pixel grid, a scaled or turned transform, a shape with no
    /// room between its corners, or a blend that replaces what's under it.
    fn line_round(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) -> Option<()> {
        let dc = &self.dev.dc;
        let mut m = windows_numerics::Matrix3x2::identity();
        unsafe { dc.GetTransform(&mut m) };
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        if radius <= 0.0 || width <= 0.0 || !near(m.M11, 1.0) || !near(m.M22, 1.0) || !near(m.M12, 0.0) || !near(m.M21, 0.0) || unsafe { dc.GetPrimitiveBlend() } != D2D1_PRIMITIVE_BLEND_SOURCE_OVER {
            return None;
        }
        let (s, h) = (self.dpi / 96.0, width / 2.0);
        // The outside edge, in pixels.
        let edge = |v: f32, by: f32| {
            let at = (v + by) * s;
            ((at - at.round()).abs() < 0.02).then(|| at.round())
        };
        let (l, t) = (edge(r.left - h, m.M31)?, edge(r.top - h, m.M32)?);
        let (rt, b) = (edge(r.right + h, m.M31)?, edge(r.bottom + h, m.M32)?);
        let (rad, k) = crate::squircle::fit(&r, radius);
        let ground = luma(rgb(crate::theme::t().content));
        // A see-through line only goes that far from the ground.
        let line = ground + (luma(color) - ground) * color.a;
        let level = |v: f32| (v.clamp(0.0, 1.0) * 32.0).round() as u32;
        let key = LineCorners { radius: (rad * s * 64.0).round() as u32, even: (k * 64.0).round() as u32, width: (width * s * 64.0).round() as u32, line: level(line), ground: level(ground) };
        let (mask, n) = self.line_corner_mask(key)?;
        let (nf, w) = (n as f32, width * s);
        if nf * 2.0 > (rt - l).min(b - t) {
            return None;
        }
        // Pixels back to DIPs under the transform.
        let place = |x0: f32, y0: f32, x1: f32, y1: f32| D2D_RECT_F { left: x0 / s - m.M31, top: y0 / s - m.M32, right: x1 / s - m.M31, bottom: y1 / s - m.M32 };
        unsafe {
            let aa = dc.GetAntialiasMode();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            for i in 0..w.ceil() as u32 {
                let i = i as f32;
                let share = key.share((w - i).min(1.0));
                self.brush.SetColor(&D2D1_COLOR_F { a: color.a * share, ..color });
                dc.FillRectangle(&place(l + nf, t + i, rt - nf, t + i + 1.0), &self.brush);
                dc.FillRectangle(&place(l + nf, b - i - 1.0, rt - nf, b - i), &self.brush);
                dc.FillRectangle(&place(l + i, t + nf, l + i + 1.0, b - nf), &self.brush);
                dc.FillRectangle(&place(rt - i - 1.0, t + nf, rt - i, b - nf), &self.brush);
            }
            self.brush.SetColor(&color);
            for (x, y, sx, sy) in [(l, t, 0.0, 0.0), (rt - nf, t, nf, 0.0), (l, b - nf, 0.0, nf), (rt - nf, b - nf, nf, nf)] {
                let from = D2D_RECT_F { left: sx, top: sy, right: sx + nf, bottom: sy + nf };
                let _ = dc.FillOpacityMask(&mask, &self.brush, Some(&place(x, y, x + nf, y + nf)), Some(&from));
            }
            dc.SetAntialiasMode(aa);
        }
        Some(())
    }

    /// The four corners `key` describes, as one mask, and the side of each in pixels.
    fn line_corner_mask(&self, key: LineCorners) -> Option<(ID2D1Bitmap1, u32)> {
        if let Some(c) = self.line_corners.borrow().get(&key) {
            return Some(c.clone());
        }
        let (px, n) = key.corner_pixels();
        let side = n as usize * 2;
        let mut all = vec![0u8; side * side];
        for (i, a) in all.iter_mut().enumerate() {
            let (x, y) = (i % side, i / side);
            *a = px[y.min(side - 1 - y) * n as usize + x.min(side - 1 - x)];
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let size = D2D_SIZE_U { width: n * 2, height: n * 2 };
        let bmp = unsafe { self.dev.dc.CreateBitmap(size, Some(all.as_ptr() as _), n * 2, &props).ok()? };
        let mut cache = self.line_corners.borrow_mut();
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, (bmp.clone(), n));
        Some((bmp, n))
    }

    /// `outline_round` going from `top` to `rest` within the corners' height (a lit top edge).
    pub fn outline_round_down(&self, r: D2D_RECT_F, radius: f32, top: D2D1_COLOR_F, rest: D2D1_COLOR_F, width: f32) {
        let h = width / 2.0;
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: top }, D2D1_GRADIENT_STOP { position: 1.0, color: rest }];
        let Some(coll) = self.gradient(&stops) else { return };
        let at = |y: f32| windows_numerics::Vector2 { X: r.left, Y: y };
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: at(r.top), endPoint: at(r.top + radius.max(1.0)) };
        if let Ok(b) = unsafe { self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) } {
            self.shape(r, (radius - h).max(0.0)).stroke(&self.dev.dc, &b, width);
        }
    }

    /// One device pixel, in DIPs: for hairlines that stay crisp at any scale.
    pub fn px(&self) -> f32 {
        96.0 / self.dpi
    }

    /// A one-device-pixel horizontal hairline.
    pub fn hline(&self, x: f32, y: f32, w: f32, color: D2D1_COLOR_F) {
        self.fill(rect(x, y, w, self.px()), color);
    }

    /// Rounds a DIP coordinate to the nearest device pixel.
    pub fn snap(&self, v: f32) -> f32 {
        let s = self.dpi / 96.0;
        (v * s).round() / s
    }

    /// `r` nudged (by under a pixel) so the text's baseline lands on a whole device pixel. Unscaled, DirectWrite
    /// snaps the baseline there itself; under a fade's scale it doesn't, so a menu's icons and labels used to
    /// sit up to a pixel off while it grew in and then jump into place. Placed here already, they don't move.
    fn snap_text(&self, fmt: &IDWriteTextFormat, r: D2D_RECT_F) -> D2D_RECT_F {
        let h = r.bottom - r.top;
        if !(h > 0.0 && h < 10_000.0) {
            return r;
        }
        let key = (fmt.as_raw() as usize, h.to_bits());
        let cached = self.baselines.borrow().get(&key).copied();
        let base = match cached {
            Some(b) => b,
            None => {
                let b = unsafe {
                    self.text.dwrite.CreateTextLayout(&[b'X' as u16], fmt, 1000.0, h).ok().and_then(|l| {
                        let mut m = DWRITE_TEXT_METRICS::default();
                        l.GetMetrics(&mut m).ok()?;
                        let mut lines = [DWRITE_LINE_METRICS::default(); 1];
                        let mut n = 0u32;
                        let _ = l.GetLineMetrics(Some(&mut lines), &mut n);
                        Some(m.top + lines[0].baseline)
                    })
                }
                .unwrap_or(0.0);
                self.baselines.borrow_mut().insert(key, b);
                b
            }
        };
        let k = self.dpi / 96.0;
        let y = (r.top + base) * k;
        let dy = (y.round() - y) / k;
        D2D_RECT_F { top: r.top + dy, bottom: r.bottom + dy, ..r }
    }

    /// A layout of `s` in `fmt`, `w` x `h`, aligned `align` (with tabular figures for `LayoutKind::Tabular`):
    /// the one made for the same text, format, box and alignment in an earlier frame, else a new one kept for
    /// the next. Formats are never changed after they're made (but for their alignment, which `text` no longer
    /// touches), so a format's address names its settings.
    fn cached_layout(&self, s: &[u16], fmt: &IDWriteTextFormat, w: f32, h: f32, align: DWRITE_TEXT_ALIGNMENT, kind: LayoutKind) -> Option<(IDWriteTextLayout, bool)> {
        use std::hash::{Hash, Hasher};
        let (w, h) = (w.max(1.0), h.max(1.0));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut hasher);
        let key = LayoutKey { hash: hasher.finish(), format: fmt.as_raw() as usize, w: w.to_bits(), h: h.to_bits(), align: align.0, kind };
        let frame = self.frame.get();
        if let Some(e) = self.layouts.borrow_mut().get_mut(&key) {
            if *e.text == *s {
                e.used = frame;
                return Some((e.layout.clone(), e.spills));
            }
        }
        let layout = unsafe {
            let l = self.text.dwrite.CreateTextLayout(s, fmt, w, h).ok()?;
            l.SetTextAlignment(align).ok()?;
            if kind == LayoutKind::Tabular {
                l.SetTypography(&self.fonts.tabular, DWRITE_TEXT_RANGE { startPosition: 0, length: s.len() as u32 }).ok()?;
            }
            if kind == LayoutKind::Field {
                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
            }
            l
        };
        // Overhangs are how far the ink reaches past each edge of the box (negative inside it); a quarter DIP
        // is antialiasing.
        let spills = unsafe { layout.GetOverhangMetrics() }.map_or(true, |o| o.left.max(o.top).max(o.right).max(o.bottom) > 0.25);
        self.layouts.borrow_mut().insert(key, LayoutEntry { text: s.into(), layout: layout.clone(), spills, used: frame });
        Some((layout, spills))
    }

    /// A cached layout of `s` placed in `r` (snapped to the pixel grid), with the options to draw it with.
    fn place_cached(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, align: Align, kind: LayoutKind) -> Option<(IDWriteTextLayout, windows_numerics::Vector2, D2D1_DRAW_TEXT_OPTIONS)> {
        if let Some(t) = self.texts.borrow_mut().as_mut() {
            t.push((r, String::from_utf16_lossy(s)));
        }
        let r = self.snap_text(fmt, r);
        if !(r.right > r.left && r.bottom > r.top) {
            return None;
        }
        let align = match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
        };
        let (l, spills) = self.cached_layout(s, fmt, r.right - r.left, r.bottom - r.top, align, kind)?;
        let opt = if spills { D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT } else { D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT };
        Some((l, windows_numerics::Vector2 { X: r.left, Y: r.top }, opt))
    }

    fn draw_cached(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F, align: Align, kind: LayoutKind) {
        if self.blank.get() {
            return;
        }
        let Some((l, at, opt)) = self.place_cached(s, fmt, r, align, kind) else { return };
        unsafe {
            self.brush.SetColor(&color);
            self.dev.dc.DrawTextLayout(at, &l, &self.brush, opt);
        }
    }

    /// `text_tabular` lit by a band of `shine` `half` DIPs either side of x = `centre`, fading to `color` at its
    /// edges (the Size column's folders being added up again).
    pub fn text_tabular_shine(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F, shine: D2D1_COLOR_F, centre: f32, half: f32, align: Align) {
        let Some((l, at, opt)) = self.place_cached(s, fmt, r, align, LayoutKind::Tabular) else { return };
        let Some(b) = self.shine_brush(color, shine, centre, half) else { return };
        unsafe { self.dev.dc.DrawTextLayout(at, &l, &b, opt) };
    }

    /// `fill_round` lit by the same band (the Size column's folders with no size yet).
    pub fn fill_round_shine(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, shine: D2D1_COLOR_F, centre: f32, half: f32) {
        let Some(b) = self.shine_brush(color, shine, centre, half) else { return };
        self.shape(r, radius).fill(&self.dev.dc, &b);
    }

    /// An icon, one half of it `colours.0` and the other fading to `colours.1`, that split turned `turn` of the way round
    /// (the drawing itself stays put, so it's as crisp as ever). `radius`: the icon's.
    #[allow(clippy::too_many_arguments)]
    pub fn text_half_faded(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, colours: (D2D1_COLOR_F, D2D1_COLOR_F), turn: f32, radius: f32, opacity: f32) {
        let Some((l, at, opt)) = self.place_cached(s, fmt, r, Align::Center, LayoutKind::Plain) else { return };
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.5, color: colours.0 }, D2D1_GRADIENT_STOP { position: 1.0, color: colours.1 }];
            let Some(coll) = self.gradient(&stops) else { return };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: cx - cos * radius, Y: cy - sin * radius },
                endPoint: windows_numerics::Vector2 { X: cx + cos * radius, Y: cy + sin * radius },
            };
            let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            b.SetOpacity(opacity.clamp(0.0, 1.0));
            self.dev.dc.DrawTextLayout(at, &l, &b, opt);
        }
    }

    /// `color` with a band of `shine` at x = `centre`, gone `half` DIPs either side of it.
    fn shine_brush(&self, color: D2D1_COLOR_F, shine: D2D1_COLOR_F, centre: f32, half: f32) -> Option<ID2D1LinearGradientBrush> {
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color },
                D2D1_GRADIENT_STOP { position: 0.5, color: shine },
                D2D1_GRADIENT_STOP { position: 1.0, color },
            ];
            let coll = self.gradient(&stops)?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: centre - half, Y: 0.0 },
                endPoint: windows_numerics::Vector2 { X: centre + half, Y: 0.0 },
            };
            self.dev.dc.CreateLinearGradientBrush(&props, None, &coll).ok()
        }
    }

    pub fn text(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F, align: Align) {
        self.draw_cached(s, fmt, r, color, align, LayoutKind::Plain);
    }

    /// `text` on the move: exactly at `r`, not on the pixel grid, so it glides with what it goes with (a file on its way
    /// to another view). `tabular`: with tabular figures.
    #[allow(clippy::too_many_arguments)]
    pub fn text_glide(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F, align: Align, tabular: bool) {
        // (Its box in whole DIPs: the same layout every frame.)
        let (w, h) = ((r.right - r.left).round(), (r.bottom - r.top).round());
        if w < 1.0 || h < 1.0 {
            return;
        }
        let align = match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
        };
        let kind = if tabular { LayoutKind::Tabular } else { LayoutKind::Plain };
        let Some((l, spills)) = self.cached_layout(s, fmt, w, h, align, kind) else { return };
        let mut opt = D2D1_DRAW_TEXT_OPTIONS_NO_SNAP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
        if spills {
            opt |= D2D1_DRAW_TEXT_OPTIONS_CLIP;
        }
        unsafe {
            self.brush.SetColor(&color);
            self.dev.dc.DrawTextLayout(windows_numerics::Vector2 { X: r.left, Y: r.top }, &l, &self.brush, opt);
        }
    }

    /// `text` with tabular figures (the status row).
    pub fn text_tabular(&self, s: &[u16], fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F, align: Align) {
        self.draw_cached(s, fmt, r, color, align, LayoutKind::Tabular);
    }

    /// The metrics of `s` laid out left-aligned in a `w` x `h` box (measured left-aligned: right-aligned in a
    /// 10,000 DIP box a width came out a hair short and the text drawn into it was trimmed).
    fn metrics(&self, s: &[u16], fmt: &IDWriteTextFormat, w: f32, h: f32, kind: LayoutKind) -> Option<DWRITE_TEXT_METRICS> {
        let (l, _) = self.cached_layout(s, fmt, w, h, DWRITE_TEXT_ALIGNMENT_LEADING, kind)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe { l.GetMetrics(&mut m) }.ok()?;
        Some(m)
    }

    /// `measure` with tabular figures.
    pub fn measure_tabular(&self, s: &[u16], fmt: &IDWriteTextFormat) -> f32 {
        self.metrics(s, fmt, 10_000.0, 100.0, LayoutKind::Tabular).map_or(0.0, |m| m.widthIncludingTrailingWhitespace)
    }

    /// `measure_height` with tabular figures.
    pub fn measure_height_tabular(&self, s: &[u16], fmt: &IDWriteTextFormat, width: f32) -> f32 {
        self.metrics(s, fmt, width, 10_000.0, LayoutKind::Tabular).map_or(0.0, |m| m.height)
    }

    /// Width of a single line of text, in DIPs.
    pub fn measure(&self, s: &[u16], fmt: &IDWriteTextFormat) -> f32 {
        self.metrics(s, fmt, 10_000.0, 100.0, LayoutKind::Plain).map_or(0.0, |m| m.widthIncludingTrailingWhitespace)
    }

    /// Height of text wrapped at `width` (with a wrapping format), in DIPs.
    pub fn measure_height(&self, s: &[u16], fmt: &IDWriteTextFormat, width: f32) -> f32 {
        self.metrics(s, fmt, width, 10_000.0, LayoutKind::Plain).map_or(0.0, |m| m.height)
    }

    /// `measure_height` without keeping the layout: for measuring many texts once (Settings > What's New), which
    /// would fill the layout cache with ones never drawn.
    pub fn measure_height_once(&self, s: &[u16], fmt: &IDWriteTextFormat, width: f32) -> f32 {
        unsafe {
            let Ok(l) = self.text.dwrite.CreateTextLayout(s, fmt, width.max(1.0), 10_000.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            if l.GetMetrics(&mut m).is_err() {
                return 0.0;
            }
            m.height
        }
    }

    /// A single-line, left-aligned layout of `s`, `height` tall (text vertically centred): for text boxes,
    /// which need caret positions and hit-testing.
    /// Cached like drawn text (a focused box laid its text out again two or three times a frame).
    pub fn layout(&self, s: &[u16], fmt: &IDWriteTextFormat, height: f32) -> Option<IDWriteTextLayout> {
        self.cached_layout(s, fmt, 100_000.0, height, DWRITE_TEXT_ALIGNMENT_LEADING, LayoutKind::Field).map(|(l, _)| l)
    }

    pub fn draw_layout(&self, l: &IDWriteTextLayout, x: f32, y: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dev.dc.DrawTextLayout(windows_numerics::Vector2 { X: x, Y: y }, l, &self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
    }

    /// Where the caret sits before UTF-16 position `pos`: (x, line top, line height), layout-relative.
    pub fn caret_at(&self, l: &IDWriteTextLayout, pos: usize) -> (f32, f32, f32) {
        unsafe {
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            if l.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut m).is_ok() { (x, m.top, m.height) } else { (0.0, 0.0, 0.0) }
        }
    }

    /// Where the text from `a` to `b` is on a one-line layout: (left, right) of each stretch, left to right (several when
    /// it runs both ways, as a Hebrew name with its extension).
    pub fn spans(&self, l: &IDWriteTextLayout, a: usize, b: usize) -> Vec<(f32, f32)> {
        let mut out: Vec<(f32, f32)> = Vec::new();
        if b <= a {
            return out;
        }
        unsafe {
            let mut n = 0u32;
            let _ = l.HitTestTextRange(a as u32, (b - a) as u32, 0.0, 0.0, None, &mut n);
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); n as usize];
            if n == 0 || l.HitTestTextRange(a as u32, (b - a) as u32, 0.0, 0.0, Some(&mut hits), &mut n).is_err() {
                return out;
            }
            hits.sort_by(|p, q| p.left.total_cmp(&q.left));
            for h in &hits {
                match out.last_mut() {
                    Some(o) if h.left <= o.1 + 0.5 => o.1 = o.1.max(h.left + h.width),
                    _ => out.push((h.left, h.left + h.width)),
                }
            }
        }
        out
    }

    /// The UTF-16 position nearest to layout-relative `x` (the side of a character the point is on).
    pub fn position_at(&self, l: &IDWriteTextLayout, x: f32) -> usize {
        unsafe {
            let mut trailing = windows::core::BOOL(0);
            let mut inside = windows::core::BOOL(0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            if l.HitTestPoint(x, 1.0, &mut trailing, &mut inside, &mut m).is_err() {
                return 0;
            }
            (m.textPosition + if trailing.as_bool() { m.length } else { 0 }) as usize
        }
    }

    pub fn layout_width(&self, l: &IDWriteTextLayout) -> f32 {
        unsafe {
            let mut m = DWRITE_TEXT_METRICS::default();
            if l.GetMetrics(&mut m).is_ok() { m.widthIncludingTrailingWhitespace } else { 0.0 }
        }
    }

    /// VEIL Transient's tab: rounded top corners, the bottom corners flaring out in concave curves
    /// into the line it sits on (`r`'s bottom), so the tab flows into the panel below.
    /// `inset` is the outline's half width: its top corners are then concentric with the fill's.
    fn tab_path(&self, r: D2D_RECT_F, top: f32, flare: f32, closed: bool, inset: f32) -> Option<ID2D1PathGeometry> {
        let key = [r.left, r.top, r.right, r.bottom, top, flare, inset, if closed { 1.0 } else { 0.0 }].map(f32::to_bits);
        if let Some(g) = self.tab_paths.borrow().get(&key) {
            return Some(g.clone());
        }
        let geo = self.make_tab_path(r, top, flare, closed, inset)?;
        let mut cache = self.tab_paths.borrow_mut();
        // A tab dragged or resizing makes a new one each frame: start over now and then.
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, geo.clone());
        Some(geo)
    }

    fn make_tab_path(&self, r: D2D_RECT_F, top: f32, flare: f32, closed: bool, inset: f32) -> Option<ID2D1PathGeometry> {
        let top = (top - inset).max(0.0);
        unsafe {
            let geo = self.dev.dc.GetFactory().ok()?.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            let p = |x: f32, y: f32| windows_numerics::Vector2 { X: x, Y: y };
            let (l, t, rt, b) = (r.left, r.top, r.right, r.bottom);
            // The top corners, continuous: with no flares they have the tab's whole height.
            let (top, k) = crate::squircle::fit(&D2D_RECT_F { bottom: if flare > 0.0 { b } else { t + 2.0 * (b - t) }, ..r }, top);
            let curve = crate::squircle::corner(top, k);
            let e = curve[0].0;
            // The flares into the card, the same curve turned over (they were small and round).
            let foot = flare_curve(&r, flare, inset);
            let fe = foot[0].0;
            sink.BeginFigure(p(l - fe, b), if closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            if flare > 0.0 {
                crate::squircle::add(&sink, &foot, |a, d| (l - a, b - d));
            }
            sink.AddLine(p(l, t + e));
            crate::squircle::add(&sink, &curve, |a, d| (l + d, t + a));
            sink.AddLine(p(rt - e, t));
            crate::squircle::add(&sink, &curve, |a, d| (rt - a, t + d));
            sink.AddLine(p(rt, b - fe));
            if flare > 0.0 {
                crate::squircle::add(&sink, &foot, |a, d| (rt + d, b - a));
            }
            sink.EndFigure(if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            sink.Close().ok()?;
            Some(geo)
        }
    }

    /// `r` with its edges on whole device pixels.
    fn snap_rect(&self, r: D2D_RECT_F) -> D2D_RECT_F {
        D2D_RECT_F { left: self.snap(r.left), top: self.snap(r.top), right: self.snap(r.right), bottom: self.snap(r.bottom) }
    }

    /// A tab's shape (see `tab_path`), its edges snapped to device pixels as `stroke_tab`'s are.
    /// `fill_tab` with a top-to-bottom gradient: `from` at the tab's top to `to` at its bottom.
    pub fn fill_tab_vgradient(&self, r: D2D_RECT_F, top: f32, flare: f32, from: D2D1_COLOR_F, to: D2D1_COLOR_F) {
        let r = self.snap_rect(r);
        let Some(geo) = self.tab_path(r, top, flare, true, 0.0) else { return };
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: from }, D2D1_GRADIENT_STOP { position: 1.0, color: to }];
            let Some(coll) = self.gradient(&stops) else { return };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top },
                endPoint: windows_numerics::Vector2 { X: r.left, Y: r.bottom },
            };
            if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                self.dev.dc.FillGeometry(&geo, &b, None);
            }
        }
    }

    pub fn fill_tab(&self, r: D2D_RECT_F, top: f32, flare: f32, color: D2D1_COLOR_F) {
        let Some(geo) = self.tab_path(self.snap_rect(r), top, flare, true, 0.0) else { return };
        self.paint(color, |b| unsafe { self.dev.dc.FillGeometry(&geo, b, None) });
    }

    /// The front tab's outline (`stroke_tab`): `color`, turning into `line`, the line it sits on, along its flares (`room`: how far they may run
    /// out either side before the strip's end).
    pub fn stroke_tab_into(&self, r: D2D_RECT_F, top: f32, flare: f32, color: D2D1_COLOR_F, line: D2D1_COLOR_F, room: (f32, f32)) {
        let h = self.px() / 2.0;
        let r = self.snap_rect(r);
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        let Some(geo) = self.tab_path(r, top, flare, false, h) else { return };
        let reach = flare_curve(&r, flare, h)[0].0;
        let (from, to) = (r.left - reach.min(room.0), r.right + reach.min(room.1));
        let at = |x: f32| ((x - from) / (to - from).max(1.0)).clamp(0.0, 1.0);
        let stops = [(0.0, line), (at(r.left), color), (at(r.right), color), (1.0, line)].map(|(position, color)| D2D1_GRADIENT_STOP { position, color });
        unsafe {
            let Some(coll) = self.gradient(&stops) else { return };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: windows_numerics::Vector2 { X: from, Y: r.top }, endPoint: windows_numerics::Vector2 { X: to, Y: r.top } };
            if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                self.dev.dc.DrawGeometry(&geo, &b, self.px(), None);
            }
        }
    }

    /// The tab's outline (sides, top and flares; open along the bottom), a hairline. The tab's edges are snapped
    /// to device pixels first: tabs sit at half pixels and slide by fractions, and a hairline on a pixel edge
    /// spreads over two columns at half strength, so the sides came out a dim two pixels under a crisp one-pixel
    /// top, and the shoulder between them looked jagged.
    pub fn stroke_tab(&self, r: D2D_RECT_F, top: f32, flare: f32, color: D2D1_COLOR_F) {
        let h = self.px() / 2.0;
        let r = self.snap_rect(r);
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        let Some(geo) = self.tab_path(r, top, flare, false, h) else { return };
        let w = self.px();
        self.paint(color, |b| unsafe { self.dev.dc.DrawGeometry(&geo, b, w, None) });
    }

    /// The tab in front's accent (it stopped short of the flares; it now goes round the corner
    /// into the card): `color` over the top, easing down the sides to `mid` of its strength where the flares start,
    /// then round each flare and `tail` DIPs out along the bottom, fading to nothing, by the strip's end (`room` off) at
    /// the latest: the first tab's was cut off lit at the sidebar.
    pub fn stroke_tab_accent(&self, r: D2D_RECT_F, top: f32, flare: f32, color: D2D1_COLOR_F, solid: f32, mid: f32, tail: f32, room: (f32, f32)) {
        let h = self.px() / 2.0;
        let r = self.snap_rect(r);
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        let w = self.px();
        let ease = |u: f32| u * u * (3.0 - 2.0 * u);
        let p = |x: f32, y: f32| windows_numerics::Vector2 { X: x, Y: y };
        unsafe {
            let Ok(factory) = self.dev.dc.GetFactory() else { return };
            let stroke = |geo: &ID2D1PathGeometry, from: windows_numerics::Vector2, to: windows_numerics::Vector2, stops: &[D2D1_GRADIENT_STOP]| {
                let Some(coll) = self.gradient(stops) else { return };
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: from, endPoint: to };
                if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                    self.dev.dc.DrawGeometry(geo, &b, w, None);
                }
            };
            let fade = |a0: f32, a1: f32, p0: f32, p1: f32| -> Vec<D2D1_GRADIENT_STOP> {
                (0..=12)
                    .map(|i| {
                        let u = i as f32 / 12.0;
                        D2D1_GRADIENT_STOP { position: p0 + (p1 - p0) * u, color: D2D1_COLOR_F { a: color.a * (a0 + (a1 - a0) * ease(u)), ..color } }
                    })
                    .collect()
            };
            // The top and the sides, down to where the flares start.
            let foot = flare_curve(&r, flare, h);
            let fe = foot[0].0;
            let Some(body) = self.tab_path(D2D_RECT_F { bottom: r.bottom - fe, ..r }, top, 0.0, false, h) else { return };
            let solid = solid.clamp(0.0, 0.99);
            stroke(&body, p(r.left, r.top), p(r.left, r.bottom - fe), &fade(1.0, mid, solid, 1.0));
            // Each flare and its tail, fading outwards: the same concave curves as `tab_path`'s, traced from the side
            // outwards (swept the other way, they bulged across the flare's pocket and drew a little
            // loop at each bottom corner of the lit tab, plainest in the light theme).
            for (edge, dir, room) in [(r.left, -1.0f32, room.0), (r.right, 1.0, room.1)] {
                let Ok(geo) = factory.CreatePathGeometry() else { return };
                let Ok(sink) = geo.Open() else { return };
                sink.BeginFigure(p(edge, r.bottom - fe), D2D1_FIGURE_BEGIN_HOLLOW);
                if flare > 0.0 {
                    crate::squircle::add(&sink, &foot, |a, d| (edge + dir * d, r.bottom - a));
                }
                sink.AddLine(p(edge + dir * (fe + tail), r.bottom));
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                if sink.Close().is_err() {
                    return;
                }
                stroke(&geo, p(edge, r.bottom), p(edge + dir * (fe + tail).min(room.max(1.0)), r.bottom), &fade(mid, 0.0, 0.0, 1.0));
            }
        }
    }

    /// A card's left (`right` false) or right edge stroked `width` wide in `color`: down the side, round both
    /// corners (`radius`, the card's) and `tail` DIPs along the top and bottom, as the accent on the tab in front
    /// fades: solid in the middle, fading from `lead` DIPs short of each corner on the side, through the corner,
    /// gone at the tail's end.
    pub fn stroke_edge(&self, r: D2D_RECT_F, radius: f32, right: bool, tail: f32, lead: f32, width: f32, color: D2D1_COLOR_F) {
        let x = if right { r.right } else { r.left };
        // Inwards from the edge: towards the card's middle.
        let dir = if right { -1.0 } else { 1.0 };
        let v = |x: f32, y: f32| windows_numerics::Vector2 { X: x, Y: y };
        let geo = unsafe {
            let Ok(geo) = self.dev.dc.GetFactory().and_then(|f| f.CreatePathGeometry()) else { return };
            let Ok(sink) = geo.Open() else { return };
            let (round, k) = crate::squircle::fit(&r, radius);
            let curve = crate::squircle::corner(round, k);
            let e = curve[0].0;
            // Top tail, the top corner, down the side, the bottom corner, the bottom tail.
            sink.BeginFigure(v(x + dir * (radius + tail), r.top), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLine(v(x + dir * e, r.top));
            crate::squircle::add(&sink, &curve, |a, d| (x + dir * a, r.top + d));
            sink.AddLine(v(x, r.bottom - e));
            crate::squircle::add(&sink, &curve, |a, d| (x + dir * d, r.bottom - a));
            sink.AddLine(v(x + dir * (radius + tail), r.bottom));
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_err() {
                return;
            }
            geo
        };
        // Each half has its own gradient, on a diagonal from where the fade starts on the side to the tail's end:
        // every step along the line (side, corner, tail) moves along it, so the line fades as it goes. The halves
        // are clipped at the middle, on a pixel, so they meet without a seam or an overlap.
        let lead = lead.min(((r.bottom - r.top) / 2.0 - radius).max(0.0));
        let stops: Vec<D2D1_GRADIENT_STOP> = (0..=12)
            .map(|i| {
                let u = i as f32 / 12.0;
                let k = u * u * (3.0 - 2.0 * u);
                D2D1_GRADIENT_STOP { position: u, color: D2D1_COLOR_F { a: color.a * k, ..color } }
            })
            .collect();
        let mid = self.snap((r.top + r.bottom) / 2.0);
        let pad = width + radius + tail + 2.0;
        let (lo, hi) = (x.min(x + dir * pad) - width, x.max(x + dir * pad) + width);
        unsafe {
            let Some(coll) = self.gradient(&stops) else { return };
            for (end_y, solid_y, clip) in [
                (r.top, r.top + radius + lead, D2D_RECT_F { left: lo, top: r.top - width - 1.0, right: hi, bottom: mid }),
                (r.bottom, r.bottom - radius - lead, D2D_RECT_F { left: lo, top: mid, right: hi, bottom: r.bottom + width + 1.0 }),
            ] {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v(x + dir * (radius + tail), end_y), endPoint: v(x, solid_y) };
                if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                    self.push_clip(clip);
                    self.dev.dc.DrawGeometry(&geo, &b, width, None);
                    self.pop_clip();
                }
            }
        }
    }

    /// Part of a card's outline lit, with a soft glow round it, by `amount` (0 to 1): its left (`side` 0), right (1) or
    /// bottom (2) edge, fading away round the corners, or its bottom left (3) or right (4) corner, fading along both edges.
    pub fn glow_edge(&self, r: D2D_RECT_F, radius: f32, side: u8, color: u32, amount: f32) {
        let v = |x: f32, y: f32| windows_numerics::Vector2 { X: x, Y: y };
        let stops: Vec<D2D1_GRADIENT_STOP> = (0..=12)
            .map(|i| {
                let u = i as f32 / 12.0;
                D2D1_GRADIENT_STOP { position: u, color: rgba(color, 1.0 - u * u * (3.0 - 2.0 * u)) }
            })
            .collect();
        let Some(coll) = self.gradient(&stops) else { return };
        let reach = radius + 24.0;
        let brush: Result<ID2D1Brush> = unsafe {
            if side >= 3 {
                let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: v(if side == 3 { r.left } else { r.right }, r.bottom),
                    gradientOriginOffset: v(0.0, 0.0),
                    radiusX: 120.0,
                    radiusY: 120.0,
                };
                self.dev.dc.CreateRadialGradientBrush(&props, None, &coll).and_then(|b| b.cast())
            } else {
                let (start, end) = match side {
                    0 => (v(r.left, 0.0), v(r.left + reach, 0.0)),
                    1 => (v(r.right, 0.0), v(r.right - reach, 0.0)),
                    _ => (v(0.0, r.bottom), v(0.0, r.bottom - reach)),
                };
                self.dev.dc.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: start, endPoint: end }, None, &coll).and_then(|b| b.cast())
            }
        };
        let Ok(brush) = brush else { return };
        // All of it through one fading mask: a fade in each faint stroke stepped at the same places in all of them.
        let out = 12.0;
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: D2D_RECT_F { left: r.left - out, top: r.top - out, right: r.right + out, bottom: r.bottom + out },
            geometricMask: std::mem::ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: windows_numerics::Matrix3x2::identity(),
            opacity: amount,
            opacityBrush: std::mem::ManuallyDrop::new(Some(brush)),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.dev.dc.PushLayer(&params, None);
            std::mem::ManuallyDrop::drop(&mut params.opacityBrush);
        }
        self.layers.set(self.layers.get() + 1);
        // The glow, 5 DIPs either way and faint (twice that was too large and strong): strokes ever wider
        // over each other, brightest on the edge. Then the edge itself.
        let shape = self.shape(r, radius);
        for i in 1..=5 {
            self.paint(rgba(color, 0.03), |b| shape.stroke(&self.dev.dc, b, i as f32 * 2.0));
        }
        self.outline_round(r, radius, rgb(color), 1.5);
        self.pop_layer();
    }

    /// A line along the straight of a card's top or bottom edge, fading away before its corners.
    pub fn edge_line(&self, r: D2D_RECT_F, radius: f32, top: bool, color: u32, amount: f32) {
        let y = if top { r.top } else { r.bottom };
        let inset = radius * crate::squircle::REACH;
        let (left, w) = (r.left + inset, r.right - r.left - inset * 2.0);
        if w <= 0.0 {
            return;
        }
        self.push_hfade_layer(rect(left, y - 2.0, w, 4.0), 32.0, 1.0, 1.0);
        self.fill(rect(left, y - 0.75, w, 1.5), rgba(color, amount));
        self.pop_layer();
    }

    fn path(&self, points: &[(f32, f32)], closed: bool) -> Option<ID2D1PathGeometry> {
        let (&first, rest) = points.split_first()?;
        unsafe {
            let geo = self.dev.dc.GetFactory().ok()?.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            let pt = |(x, y): (f32, f32)| windows_numerics::Vector2 { X: x, Y: y };
            sink.BeginFigure(pt(first), if closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            let rest: Vec<_> = rest.iter().map(|&p| pt(p)).collect();
            sink.AddLines(&rest);
            sink.EndFigure(if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            sink.Close().ok()?;
            Some(geo)
        }
    }

    /// What `draw` paints, inside `r` with its corners rounded by `radius`.
    pub fn with_round_clip(&self, r: D2D_RECT_F, radius: f32, draw: impl FnOnce()) {
        let clipped = self.push_round_clip(r, radius);
        draw();
        if clipped {
            self.pop_layer();
        }
    }

    /// Starts a layer that keeps what follows inside `r` with its corners rounded by `radius`. Ends with `pop_layer`
    /// when true.
    pub fn push_round_clip(&self, r: D2D_RECT_F, radius: f32) -> bool {
        let Ok(mask) = self.shape(r, radius).geometry(&self.dev.dc) else { return false };
        unsafe {
            let mut params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: r,
                geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dev.dc.PushLayer(&params, None);
            self.layers.set(self.layers.get() + 1);
            std::mem::ManuallyDrop::drop(&mut params.geometricMask);
        }
        true
    }

    /// A filled polygon with its corners rounded: each corner starts and ends `radius` along its edges, curved
    /// through the corner (a quadratic Bézier): the play triangle, filled.
    pub fn fill_rounded_polygon(&self, points: &[(f32, f32)], radius: f32, color: D2D1_COLOR_F) {
        let n = points.len();
        if n < 3 {
            return;
        }
        let pt = |(x, y): (f32, f32)| windows_numerics::Vector2 { X: x, Y: y };
        // The point `d` along from a towards b.
        let along = |a: (f32, f32), b: (f32, f32), d: f32| {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt().max(1e-3);
            let d = d.min(len / 2.0);
            (a.0 + dx / len * d, a.1 + dy / len * d)
        };
        let geo = unsafe {
            (|| -> Option<ID2D1PathGeometry> {
                let geo = self.dev.dc.GetFactory().ok()?.CreatePathGeometry().ok()?;
                let sink = geo.Open().ok()?;
                for i in 0..n {
                    let (prev, cur, next) = (points[(i + n - 1) % n], points[i], points[(i + 1) % n]);
                    let (a, b) = (along(cur, prev, radius), along(cur, next, radius));
                    if i == 0 {
                        sink.BeginFigure(pt(a), D2D1_FIGURE_BEGIN_FILLED);
                    } else {
                        sink.AddLine(pt(a));
                    }
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: pt(cur), point2: pt(b) });
                }
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close().ok()?;
                Some(geo)
            })()
        };
        if let Some(geo) = geo {
            self.paint(color, |b| unsafe { self.dev.dc.FillGeometry(&geo, b, None) });
        }
    }

    pub fn fill_polygon(&self, points: &[(f32, f32)], color: D2D1_COLOR_F) {
        if let Some(geo) = self.path(points, true) {
            unsafe {
                self.brush.SetColor(&color);
                self.dev.dc.FillGeometry(&geo, &self.brush, None);
            }
        }
    }

    pub fn polyline(&self, points: &[(f32, f32)], color: D2D1_COLOR_F, width: f32) {
        if let Some(geo) = self.path(points, false) {
            self.paint(color, |b| unsafe { self.dev.dc.DrawGeometry(&geo, b, width, None) });
        }
    }

    /// A top-to-bottom gradient across `r` through `stops` (position 0..1, colour): the scrims behind the
    /// window's top and bottom bars.
    pub fn fill_vgradient(&self, r: D2D_RECT_F, stops: &[(f32, D2D1_COLOR_F)]) {
        unsafe {
            let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
            let Some(coll) = self.gradient(&stops) else { return };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top },
                endPoint: windows_numerics::Vector2 { X: r.left, Y: r.bottom },
            };
            if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                self.dev.dc.FillRectangle(&r, &b);
            }
        }
    }

    /// `r` rounded by `radius`, filled with a gradient across it (`horizontal`) or down it: the colour picker's
    /// square and hue strip.
    pub fn fill_gradient_round(&self, r: D2D_RECT_F, radius: f32, horizontal: bool, stops: &[(f32, D2D1_COLOR_F)]) {
        unsafe {
            let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
            let Some(coll) = self.gradient(&stops) else { return };
            let end = if horizontal { windows_numerics::Vector2 { X: r.right, Y: r.top } } else { windows_numerics::Vector2 { X: r.left, Y: r.bottom } };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top }, endPoint: end };
            if let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) {
                self.shape(r, radius).fill(&self.dev.dc, &b);
            }
        }
    }

    /// Starts a layer over `r` whose content fades out over `w` at each end, by `left` and `right` (0..1),
    /// so it fades into whatever is beneath (the strip's edge fades). Ends with `pop_layer`.
    pub fn push_hfade_layer(&self, r: D2D_RECT_F, w: f32, left: f32, right: f32) {
        self.push_fade_layer(r, (w, w), left, right, false);
    }

    /// A layer over `r` whose content fades out to nothing over `top` DIPs at its top and `bottom` at its bottom.
    /// Ends with `pop_layer`.
    pub fn push_vfade_layer(&self, r: D2D_RECT_F, top: f32, bottom: f32) {
        self.push_fade_layer(r, (top, bottom), 1.0, 1.0, true);
    }

    fn push_fade_layer(&self, r: D2D_RECT_F, (w0, w1): (f32, f32), start: f32, end: f32, vertical: bool) {
        unsafe {
            let span = if vertical { r.bottom - r.top } else { r.right - r.left }.max(1.0);
            let (e0, e1) = ((w0 / span).min(0.5), (w1 / span).min(0.5));
            let stop = |position: f32, a: f32| D2D1_GRADIENT_STOP { position, color: D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a } };
            let stops = [stop(0.0, 1.0 - start), stop(e0, 1.0), stop(1.0 - e1, 1.0), stop(1.0, 1.0 - end)];
            let brush = self.gradient(&stops).and_then(|coll| {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top },
                    endPoint: if vertical { windows_numerics::Vector2 { X: r.left, Y: r.bottom } } else { windows_numerics::Vector2 { X: r.right, Y: r.top } },
                };
                self.dev.dc.CreateLinearGradientBrush(&props, None, &coll).ok()
            });
            let mut params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: r,
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(brush.map(|b| b.cast().unwrap())),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dev.dc.PushLayer(&params, None);
            self.layers.set(self.layers.get() + 1);
            std::mem::ManuallyDrop::drop(&mut params.opacityBrush);
        }
    }

    pub fn pop_layer(&self) {
        unsafe { self.dev.dc.PopLayer() };
        self.layers.set(self.layers.get().saturating_sub(1));
    }

    pub fn push_clip(&self, r: D2D_RECT_F) {
        let mut stack = self.clip_stack.borrow_mut();
        let mut c = bounds(&self.transform(), r);
        if let Some(below) = stack.last() {
            c = D2D_RECT_F { left: c.left.max(below.left), top: c.top.max(below.top), right: c.right.min(below.right), bottom: c.bottom.min(below.bottom) };
        }
        stack.push(c);
        unsafe { self.dev.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED) }
    }

    pub fn pop_clip(&self) {
        self.clip_stack.borrow_mut().pop();
        unsafe { self.dev.dc.PopAxisAlignedClip() }
    }

    fn transform(&self) -> windows_numerics::Matrix3x2 {
        let mut m = windows_numerics::Matrix3x2::identity();
        unsafe { self.dev.dc.GetTransform(&mut m) };
        m
    }

    /// A fill that replaces what's under it, drawn into the UI layer under scRGB with glass: recorded so the photo
    /// layer is cleared there too (`flatten_ui`). In one target (SDR) the fill itself replaces the page or photo
    /// under it; laid over the photo layer in `flatten_ui`, it was laid *over* them, opaque (2026-11-17: under HDR
    /// the explorer's glass let no backdrop through, found with `wgc-shot --hdr`).
    fn mark_copy(&self, shape: CopyShape) {
        if self.marking.get() {
            let clip = self.clip_stack.borrow().last().copied();
            self.copies.borrow_mut().push(CopyMark { shape, transform: self.transform(), clip });
        }
    }

    /// What `draw` draws, turned `deg` degrees clockwise about (cx, cy).
    pub fn turned(&self, deg: f32, cx: f32, cy: f32, draw: impl FnOnce()) {
        let p = self.transform();
        let (s, c) = deg.to_radians().sin_cos();
        let (tx, ty) = (cx - cx * c + cy * s, cy - cx * s - cy * c);
        let m = windows_numerics::Matrix3x2 {
            M11: c * p.M11 + s * p.M21,
            M12: c * p.M12 + s * p.M22,
            M21: -s * p.M11 + c * p.M21,
            M22: -s * p.M12 + c * p.M22,
            M31: tx * p.M11 + ty * p.M21 + p.M31,
            M32: tx * p.M12 + ty * p.M22 + p.M32,
        };
        unsafe { self.dev.dc.SetTransform(&m) };
        draw();
        unsafe { self.dev.dc.SetTransform(&p) };
    }

    /// Draws what follows at `opacity`, scaled by `scale` about (ox, oy) in DIPs: a menu, dialog or card
    /// opening (VEIL's screenshot app's fade-and-grow). Pair with `pop_fade`. Fully shown no layer is pushed, only scaled: in a layer
    /// see-through surfaces pile onto what's under them and `frost` can't blur.
    pub fn push_fade(&self, opacity: f32, scale: f32, ox: f32, oy: f32) {
        self.push_posed(opacity, scale, ox * (1.0 - scale), oy * (1.0 - scale));
    }

    /// A list dropping down from the box it belongs to, open by `k`: it fades in sliding straight down into place
    /// (growing from its corner, it came in diagonally). Pair with `pop_fade`.
    pub fn push_drop(&self, k: f32) {
        const DROP: f32 = 10.0;
        self.push_posed(k, 1.0, 0.0, -DROP * (1.0 - k));
    }

    /// What comes up out of the control under it, in by `k`: it fades in rising into place. Pair with `pop_fade`.
    pub fn push_rise(&self, k: f32) {
        const RISE: f32 = 8.0;
        self.push_posed(k, 1.0, 0.0, RISE * (1.0 - k));
    }

    /// Draws what follows scaled about (ox, oy) and `dy` lower, with no layer (a toast, which fades its colours itself: in
    /// a layer `frost` can't blur). Pair with `pop_fade`.
    pub fn push_moved(&self, scale: f32, ox: f32, oy: f32, dy: f32) {
        self.push_posed(1.0, scale, ox * (1.0 - scale), oy * (1.0 - scale) + dy);
    }

    fn push_posed(&self, opacity: f32, scale: f32, tx: f32, ty: f32) {
        let mut stack = self.fade_stack.borrow_mut();
        if opacity >= 1.0 && scale == 1.0 && tx == 0.0 && ty == 0.0 {
            stack.push(None);
            return;
        }
        unsafe {
            let dc = &self.dev.dc;
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            let layer = opacity < 1.0;
            stack.push(Some((prev, layer)));
            if layer {
                let params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 },
                    geometricMask: std::mem::ManuallyDrop::new(None),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: windows_numerics::Matrix3x2::identity(),
                    opacity: opacity.clamp(0.0, 1.0),
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                };
                dc.PushLayer(&params, None);
                self.layers.set(self.layers.get() + 1);
            }
            // Then by whatever an outer fade is doing.
            let p = prev;
            dc.SetTransform(&windows_numerics::Matrix3x2 {
                M11: scale * p.M11,
                M12: scale * p.M12,
                M21: scale * p.M21,
                M22: scale * p.M22,
                M31: tx * p.M11 + ty * p.M21 + p.M31,
                M32: tx * p.M12 + ty * p.M22 + p.M32,
            });
        }
    }

    /// Draws what follows fading in from nothing at `r`'s top to all there `h` down. Pair with `pop_top_fade` when true.
    pub fn push_top_fade(&self, r: D2D_RECT_F, h: f32) -> bool {
        unsafe {
            let stops: Vec<D2D1_GRADIENT_STOP> = [0.0f32, 0.25, 0.5, 0.75, 1.0].iter().map(|&k| D2D1_GRADIENT_STOP { position: k, color: rgba(0, k * k * (3.0 - 2.0 * k)) }).collect();
            let Some(coll) = self.gradient(&stops) else { return false };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { X: r.left, Y: r.top },
                endPoint: windows_numerics::Vector2 { X: r.left, Y: r.top + h },
            };
            let Ok(b) = self.dev.dc.CreateLinearGradientBrush(&props, None, &coll) else { return false };
            let Ok(b) = b.cast::<ID2D1Brush>() else { return false };
            let mut params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: r,
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(Some(b)),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dev.dc.PushLayer(&params, None);
            std::mem::ManuallyDrop::drop(&mut params.opacityBrush);
            self.layers.set(self.layers.get() + 1);
        }
        true
    }

    pub fn pop_top_fade(&self) {
        unsafe { self.dev.dc.PopLayer() };
        self.layers.set(self.layers.get().saturating_sub(1));
    }

    pub fn pop_fade(&self) {
        let Some(Some((prev, layer))) = self.fade_stack.borrow_mut().pop() else { return };
        unsafe {
            self.dev.dc.SetTransform(&prev);
            if layer {
                self.dev.dc.PopLayer();
                self.layers.set(self.layers.get().saturating_sub(1));
            }
        }
    }

    /// The swap chain's buffer this frame is drawn into (under scRGB, the photo layer).
    pub fn back_buffer(&self) -> Result<ID3D11Texture2D> {
        unsafe { self.swap.GetBuffer(0) }
    }

    /// Under scRGB, lays the UI drawn so far this frame on the photo layer and starts the UI layer again empty, so the
    /// frame is all in `back_buffer`. Otherwise it's there already.
    pub fn settle(&self) -> Result<()> {
        let (true, Some(o), Some(target)) = (self.space.is_scrgb(), &self.ui, &self.target) else { return Ok(()) };
        unsafe {
            let dc = &self.dev.dc;
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            let done = self.flatten_ui(o, target);
            dc.SetTarget(&o.bitmap);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            dc.SetTransform(&prev);
            done
        }
    }

    /// Settles what's drawn so far this frame as what's behind the Settings card, for the dim and the card to go
    /// over (it was blurred here until 3.1.267.0). Under scRGB the UI drawn so far is laid on the photo
    /// layer and the UI layer starts again empty.
    pub fn lay_backdrop(&mut self) {
        if let Err(e) = unsafe { self.try_lay_backdrop() } {
            if !self.backdrop_failed {
                self.backdrop_failed = true;
                crate::trace::mark(format!("Settings backdrop failed: {e}"));
            }
        }
    }

    unsafe fn try_lay_backdrop(&mut self) -> Result<()> {
        unsafe {
            let Some(o) = self.ui.clone().filter(|_| self.space.is_scrgb()) else { return Ok(()) };
            let dc = self.dev.dc.clone();
            let Some(target) = self.target.clone() else { return Err(windows::Win32::Foundation::E_FAIL.into()) };
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            self.flatten_ui(&o, &target)?;
            dc.SetTarget(&o.bitmap);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            dc.SetTransform(&prev);
            Ok(())
        }
    }

    /// Draws with a transform (DIPs) applied, inside whatever one is set (a pane settling as a tab lands on it).
    pub fn with_transform(&self, m: &windows_numerics::Matrix3x2, draw: impl FnOnce()) {
        unsafe {
            let mut prev = windows_numerics::Matrix3x2::identity();
            self.dev.dc.GetTransform(&mut prev);
            self.dev.dc.SetTransform(&(*m * prev));
            draw();
            self.dev.dc.SetTransform(&prev);
        }
    }
}

/// The text size (Settings > Appearance), as a scale of the default, as the fonts are made now (easing to a new
/// setting): laid-out heights that hold text grow with it (`ts`, `tsr`). Icons keep their size (VEIL Transient's).
static TEXT_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0

pub fn ts() -> f32 {
    f32::from_bits(TEXT_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

/// The text size the first fonts are made at (the setting, before any `Gfx`).
pub fn preset_text_scale(scale: f32) {
    TEXT_SCALE.store(scale.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// `v` DIPs grown with the text size, to a whole DIP.
pub fn tsr(v: f32) -> f32 {
    (v * ts()).round()
}

/// The spacing (Settings > Appearance), as a scale of the default, easing to a new setting as the text size does.
static SPACING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0
/// The room round a row's text that the spacing scales, at the default text size (DIPs).
pub const ROW_AIR: f32 = 10.0;

pub fn set_spacing(k: f32) {
    SPACING.store(k.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// What the spacing adds to every row of text (less than nothing under 100 %), in DIPs.
pub fn row_extra() -> f32 {
    ROW_AIR * (f32::from_bits(SPACING.load(std::sync::atomic::Ordering::Relaxed)) - 1.0)
}

/// The height of a row of text that's `v` DIPs at the default text size and spacing, to a whole DIP.
pub fn row(v: f32) -> f32 {
    ((v + row_extra()) * ts()).round()
}

fn make_fonts(core: &Text, scale: f32) -> Result<Fonts> {
    unsafe {
        let dw = &core.dwrite;
        let mut ellipsis = Vec::new();
        let mut inter = |size: f32, weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
            let size = size * scale;
            let f = dw.CreateTextFormat(core.family(weight), &core.inter, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            prep(&f)?;
            let sign = dw.CreateEllipsisTrimmingSign(&f)?;
            f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign)?;
            ellipsis.push(sign);
            Ok(f)
        };
        // VEIL's screenshot app's ramp (VEIL Transient's), but nothing under 12: its 11 px small text and
        // section headings are 12 here, beside 12 body, 14 titles and 16 headers.
        let caption = inter(12.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let body = inter(12.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let title = inter(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let title_wrap = inter(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        title_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        title_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        title_wrap.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 22.0 * scale, 16.5 * scale)?;
        let body_wrap = inter(12.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        body_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        body_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        body_wrap.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 18.0 * scale, 13.5 * scale)?;
        let caption_wrap = inter(12.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        caption_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        caption_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        caption_wrap.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 17.0 * scale, 13.0 * scale)?;
        let overline = inter(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let page_title = inter(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let section_title = inter(20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let figure = inter(30.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let body_large = inter(14.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let search = inter(16.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let subtitle_wrap = inter(14.0, DWRITE_FONT_WEIGHT_MEDIUM)?;
        subtitle_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        subtitle_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        let heading_wrap = inter(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        heading_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        heading_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        heading_wrap.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 19.0 * scale, 14.0 * scale)?;
        // Looker's icons: the font made for each size (`ICON_FONTS`).
        let window_buttons = dw.CreateTextFormat(
            window_button_font(dw),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            10.0,
            w!("en-us"),
        )?;
        prep(&window_buttons)?;
        window_buttons.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let icon = |size: f32| -> Result<IDWriteTextFormat> {
            debug_assert!(ICON_FONTS.iter().any(|(n, _)| *n == size as u32));
            let f = dw.CreateTextFormat(
                &windows::core::HSTRING::from(format!("Looker Icons {size}")),
                &core.icons,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )?;
            prep(&f)?;
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            Ok(f)
        };
        let tabular = dw.CreateTypography()?;
        tabular.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 })?;
        Ok(Fonts { caption, body, body_wrap, title_wrap, title, caption_wrap, overline, page_title, section_title, figure, body_large, search, icons: icon(16.0)?, caption_icons: icon(10.0)?, window_buttons, small_icons: icon(12.0)?, body_icons: icon(14.0)?, large_icons: icon(18.0)?, hero_icons: icon(96.0)?, subtitle_wrap, heading_wrap, tabular, _ellipsis: ellipsis })
    }
}

/// The Direct2D colour context of a decode's [`crate::imaging::Colour`].
fn colour_context(dc: &ID2D1DeviceContext, colour: &crate::imaging::Colour) -> Result<ID2D1ColorContext> {
    use crate::imaging::Colour;
    unsafe {
        match colour {
            Colour::Icc(p) => dc.CreateColorContext(D2D1_COLOR_SPACE_CUSTOM, Some(p)).or_else(|_| dc.CreateColorContext(D2D1_COLOR_SPACE_SRGB, None)),
            Colour::AdobeRgb => {
                let wic: windows::Win32::Graphics::Imaging::IWICImagingFactory = windows::Win32::System::Com::CoCreateInstance(
                    &windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2,
                    None,
                    windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
                )?;
                let c = wic.CreateColorContext()?;
                c.InitializeFromExifColorSpace(2)?;
                dc.CreateColorContextFromWicColorContext(&c)
            }
            _ => dc.CreateColorContext(D2D1_COLOR_SPACE_SRGB, None),
        }
    }
}

/// `src` (premultiplied, in `from`) converted to `to`, at the best precision the GPU has. `premultiplied`: convert
/// the colour under the alpha (photos); otherwise the values as they are (opaque images).
fn colour_manage(dc: &ID2D1DeviceContext, src: &ID2D1Image, from: &ID2D1ColorContext, to: &ID2D1ColorContext, premultiplied: bool) -> Result<ID2D1Effect> {
    unsafe {
        let cm = dc.CreateEffect(&CLSID_D2D1ColorManagement)?;
        cm.SetInput(0, src, true);
        set_interface(&cm, D2D1_COLORMANAGEMENT_PROP_SOURCE_COLOR_CONTEXT.0 as u32, from)?;
        set_interface(&cm, D2D1_COLORMANAGEMENT_PROP_DESTINATION_COLOR_CONTEXT.0 as u32, to)?;
        let alpha = if premultiplied { D2D1_COLORMANAGEMENT_ALPHA_MODE_PREMULTIPLIED } else { D2D1_COLORMANAGEMENT_ALPHA_MODE_STRAIGHT };
        set_u32(&cm, D2D1_COLORMANAGEMENT_PROP_ALPHA_MODE.0 as u32, alpha.0 as u32)?;
        let best = dc.IsBufferPrecisionSupported(D2D1_BUFFER_PRECISION_32BPC_FLOAT).as_bool();
        let quality = if best { D2D1_COLORMANAGEMENT_QUALITY_BEST } else { D2D1_COLORMANAGEMENT_QUALITY_NORMAL };
        set_u32(&cm, D2D1_COLORMANAGEMENT_PROP_QUALITY.0 as u32, quality.0 as u32)?;
        Ok(cm)
    }
}

/// `src` (premultiplied, in `ctx`) into scRGB, SDR white at `white_scale` x scRGB 1.0. `premultiplied`: as
/// `colour_manage`'s.
fn to_scrgb(dc: &ID2D1DeviceContext, src: &ID2D1Image, ctx: &ID2D1ColorContext, white_scale: f32, premultiplied: bool) -> Result<ID2D1Effect> {
    unsafe {
        let cm = colour_manage(dc, src, ctx, &dc.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?, premultiplied)?;
        // SDR white up to the display's level. (The White Level Adjustment effect came out dividing where it
        // should multiply: everything sat at a quarter of its brightness at 160 nits.)
        scale_rgb(dc, &cm.GetOutput()?, white_scale)
    }
}

/// The UI layer `ui` (8-bit, premultiplied sRGB) laid over `photo` (a copy of the photo layer, scRGB with SDR white
/// at `white_scale`) as an SDR frame would blend it: in sRGB values, the photo layer brought back to them first.
/// Converting the layer's premultiplied values alone (as until 2026-11-12) is that blend only over black: over
/// the light themes' page every partly covered pixel came out darker than a whole one (a card's hairline darker
/// at its rounded corners than along its sides). The result covers only what the UI draws on; elsewhere the
/// photo layer stays as it is (the round trip through sRGB would clip wide-gamut and HDR colours).
///
/// With Mica (`glass`) the photo layer is see-through where the page is, so the result is too: it's kept
/// premultiplied, and returned with the mask of where the UI draws, which `flatten_ui` erases first.
fn ui_over(dc: &ID2D1DeviceContext, photo: &ID2D1Bitmap1, ui: &ID2D1Bitmap1, white_scale: f32, glass: bool) -> Result<(ID2D1Effect, ID2D1Effect)> {
    unsafe {
        let srgb = dc.CreateColorContext(D2D1_COLOR_SPACE_SRGB, None)?;
        let best = dc.IsBufferPrecisionSupported(D2D1_BUFFER_PRECISION_32BPC_FLOAT).as_bool();
        let quality = if best { D2D1_COLORMANAGEMENT_QUALITY_BEST } else { D2D1_COLORMANAGEMENT_QUALITY_NORMAL };
        let down = scale_rgb(dc, &photo.cast()?, 1.0 / white_scale)?;
        let enc = dc.CreateEffect(&CLSID_D2D1ColorManagement)?;
        enc.SetInput(0, &down.GetOutput()?, true);
        set_interface(&enc, D2D1_COLORMANAGEMENT_PROP_SOURCE_COLOR_CONTEXT.0 as u32, &dc.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?)?;
        set_interface(&enc, D2D1_COLORMANAGEMENT_PROP_DESTINATION_COLOR_CONTEXT.0 as u32, &srgb)?;
        set_u32(&enc, D2D1_COLORMANAGEMENT_PROP_QUALITY.0 as u32, quality.0 as u32)?;
        let over = dc.CreateEffect(&CLSID_D2D1Composite)?;
        over.SetInput(0, &enc.GetOutput()?, true);
        over.SetInput(1, ui, true);
        // Opaque now (without Mica): straight and premultiplied are the same.
        let lin = to_scrgb(dc, &over.GetOutput()?, &srgb, white_scale, glass)?;
        // Where the UI draws anything at all.
        let mask = color_matrix(dc, &ui.cast()?, 0.0, 255.0, true)?;
        let cut = dc.CreateEffect(&CLSID_D2D1Composite)?;
        cut.SetInput(0, &lin.GetOutput()?, true);
        cut.SetInput(1, &mask.GetOutput()?, true);
        set_u32(&cut, D2D1_COMPOSITE_PROP_MODE.0 as u32, D2D1_COMPOSITE_MODE_DESTINATION_IN.0 as u32)?;
        Ok((cut, mask))
    }
}

/// `src` (premultiplied) with its colour times `k`.
fn scale_rgb(dc: &ID2D1DeviceContext, src: &ID2D1Image, k: f32) -> Result<ID2D1Effect> {
    color_matrix(dc, src, k, 1.0, false)
}

/// `src` through a table per channel (R, G, B; evenly spaced over 0..1, interpolated), alpha left alone, clamped.
fn table_transfer(dc: &ID2D1DeviceContext, src: &ID2D1Image, t: &[Vec<f32>; 3]) -> Result<ID2D1Effect> {
    unsafe {
        let fx = dc.CreateEffect(&CLSID_D2D1TableTransfer)?;
        fx.SetInput(0, src, true);
        for (prop, table) in [(D2D1_TABLETRANSFER_PROP_RED_TABLE, &t[0]), (D2D1_TABLETRANSFER_PROP_GREEN_TABLE, &t[1]), (D2D1_TABLETRANSFER_PROP_BLUE_TABLE, &t[2])] {
            let bytes: Vec<u8> = table.iter().flat_map(|v| v.to_le_bytes()).collect();
            fx.SetValue(prop.0 as u32, D2D1_PROPERTY_TYPE_UNKNOWN, &bytes)?;
        }
        fx.SetValue(D2D1_TABLETRANSFER_PROP_ALPHA_DISABLE.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        fx.SetValue(D2D1_TABLETRANSFER_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        Ok(fx)
    }
}

/// `src`'s colour raised to `exponent` per channel (alpha left alone), clamped.
fn gamma_transfer(dc: &ID2D1DeviceContext, src: &ID2D1Image, exponent: f32) -> Result<ID2D1Effect> {
    unsafe {
        let fx = dc.CreateEffect(&CLSID_D2D1GammaTransfer)?;
        fx.SetInput(0, src, true);
        for prop in [D2D1_GAMMATRANSFER_PROP_RED_EXPONENT, D2D1_GAMMATRANSFER_PROP_GREEN_EXPONENT, D2D1_GAMMATRANSFER_PROP_BLUE_EXPONENT] {
            set_f32(&fx, prop.0 as u32, exponent)?;
        }
        fx.SetValue(D2D1_GAMMATRANSFER_PROP_ALPHA_DISABLE.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        fx.SetValue(D2D1_GAMMATRANSFER_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        Ok(fx)
    }
}

/// `src` with its HSV saturation through `curve` (evenly spaced over 0..1): RGB to hue, a table on the
/// saturation alone, back to RGB, each in half floats (8 bits would band the hue).
fn vibrance(dc: &ID2D1DeviceContext, src: &ID2D1Image, curve: Vec<f32>) -> Result<ID2D1Effect> {
    unsafe {
        let precise = |fx: &ID2D1Effect| set_u32(fx, D2D1_PROPERTY_PRECISION.0 as u32, D2D1_BUFFER_PRECISION_16BPC_FLOAT.0 as u32);
        let to_hsv = dc.CreateEffect(&CLSID_D2D1RgbToHue)?;
        to_hsv.SetInput(0, src, true);
        set_u32(&to_hsv, D2D1_RGBTOHUE_PROP_OUTPUT_COLOR_SPACE.0 as u32, D2D1_RGBTOHUE_OUTPUT_COLOR_SPACE_HUE_SATURATION_VALUE.0 as u32)?;
        precise(&to_hsv)?;
        let table = table_transfer(dc, &to_hsv.GetOutput()?, &[vec![0.0, 1.0], curve, vec![0.0, 1.0]])?;
        precise(&table)?;
        let back = dc.CreateEffect(&CLSID_D2D1HueToRgb)?;
        back.SetInput(0, &table.GetOutput()?, true);
        set_u32(&back, D2D1_HUETORGB_PROP_INPUT_COLOR_SPACE.0 as u32, D2D1_HUETORGB_INPUT_COLOR_SPACE_HUE_SATURATION_VALUE.0 as u32)?;
        precise(&back)?;
        Ok(back)
    }
}

/// `src` through saturation matrix `m` (`m[i][j]`: input i's share of output j, R G B), clamped.
fn saturation(dc: &ID2D1DeviceContext, src: &ID2D1Image, m: &[[f32; 3]; 3]) -> Result<ID2D1Effect> {
    unsafe {
        let fx = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
        fx.SetInput(0, src, true);
        #[rustfmt::skip]
        let mm: [f32; 20] = [
            m[0][0], m[0][1], m[0][2], 0.0,
            m[1][0], m[1][1], m[1][2], 0.0,
            m[2][0], m[2][1], m[2][2], 0.0,
            0.0, 0.0, 0.0, 1.0,
            0.0, 0.0, 0.0, 0.0,
        ];
        let bytes: Vec<u8> = mm.iter().flat_map(|v| v.to_le_bytes()).collect();
        fx.SetValue(D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &bytes)?;
        set_u32(&fx, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, 1)?; // premultiplied
        fx.SetValue(D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        Ok(fx)
    }
}

/// `src` (premultiplied) with its colour times `k` and its alpha times `a`; `clamp` then limits the colour to 0..1.
fn color_matrix(dc: &ID2D1DeviceContext, src: &ID2D1Image, k: f32, a: f32, clamp: bool) -> Result<ID2D1Effect> {
    unsafe {
        let fx = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
        fx.SetInput(0, src, true);
        #[rustfmt::skip]
        let m: [f32; 20] = [
            k, 0.0, 0.0, 0.0,
            0.0, k, 0.0, 0.0,
            0.0, 0.0, k, 0.0,
            0.0, 0.0, 0.0, a,
            0.0, 0.0, 0.0, 0.0,
        ];
        let bytes: Vec<u8> = m.iter().flat_map(|v| v.to_le_bytes()).collect();
        fx.SetValue(D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &bytes)?;
        set_u32(&fx, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, 1)?; // premultiplied
        if clamp {
            fx.SetValue(D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        }
        Ok(fx)
    }
}

/// Renders `image` (pixel units, at the origin) into a new 16-bit float bitmap of `width x height`. Leaves the
/// context at 96 dpi: the caller puts its own back.
/// Device pixels per image pixel from which a full-size photo is drawn as hard pixels (`Gfx::pixel_rect` makes
/// a scale this close to 1 exactly 1).
const PIXELS_FROM: f32 = 0.99;

/// A tile's cell edge: a photo with an edge past the GPU's biggest bitmap goes up as a grid of these (4096 fits
/// every device, WARP included).
pub const TILE: u32 = 4096;
/// Pixels of the neighbouring cells each tile also holds, so the cubic filter at a seam reads the real ones.
const TILE_APRON: u32 = 2;
/// A tiled photo's overview (`Gfx::photo_overview`) is at most this long.
const TILES_OVERVIEW: u32 = 4096;

/// A piece of a tiled photo on the GPU: its bitmap holds image pixels `x..x + w`, `y..y + h` (its cell and the
/// apron around it), and draws `cell`.
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub cell: D2D_RECT_U,
    pub bmp: ID2D1Bitmap1,
}

impl Tile {
    /// Its cell in its bitmap's own pixels.
    fn source(&self) -> D2D_RECT_F {
        let c = self.cell;
        D2D_RECT_F { left: (c.left - self.x) as f32, top: (c.top - self.y) as f32, right: (c.right - self.x) as f32, bottom: (c.bottom - self.y) as f32 }
    }
}

/// A photo too big for one bitmap, as tiles (viewer.rs uploads them; the viewer's own photo draws them).
pub struct Tiles {
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
}

/// The tiles of a `width` x `height` photo: (bitmap x, y, w, h, cell). One, the whole photo with no apron, when it
/// fits in `max` (a bitmap's biggest edge).
pub fn tile_grid(width: u32, height: u32, max: u32) -> Vec<(u32, u32, u32, u32, D2D_RECT_U)> {
    if width <= max && height <= max {
        return vec![(0, 0, width, height, D2D_RECT_U { left: 0, top: 0, right: width, bottom: height })];
    }
    let mut out = Vec::new();
    for top in (0..height).step_by(TILE as usize) {
        for left in (0..width).step_by(TILE as usize) {
            let cell = D2D_RECT_U { left, top, right: (left + TILE).min(width), bottom: (top + TILE).min(height) };
            let (x, y) = (left.saturating_sub(TILE_APRON), top.saturating_sub(TILE_APRON));
            let (r, b) = ((cell.right + TILE_APRON).min(width), (cell.bottom + TILE_APRON).min(height));
            out.push((x, y, r - x, b - y, cell));
        }
    }
    out
}

/// A drop shadow: its blur (standard deviation) and drop in DIPs, how dark it gets, and whether a surface too small for
/// its corners has them cut.
#[derive(Clone, Copy)]
struct Cast {
    sigma: f32,
    drop: f32,
    dark: f32,
    cut: bool,
}
/// Everything that floats.
const SOFT: Cast = Cast { sigma: 2.6, drop: 2.0, dark: 0.30, cut: false };
/// The popups over a dimmed window.
const DEEP: Cast = Cast { sigma: 24.0, drop: 12.0, dark: 1.0, cut: true };
/// A text box with the keys.
const LIFT: Cast = Cast { sigma: 5.0, drop: 3.0, dark: 0.45, cut: true };
/// The most pixels a shadow's blur is worked out at (above the soft one's at 300 %).
const MAX_SIGMA_PX: f32 = 8.0;

/// The soft shadow's source: a rounded square (corner `radius` px, `k` of the way to continuous) `pad` px in from each side of an `n`-pixel
/// image, Gaussian-blurred (`sigma` px) to at most `dark` alpha, premultiplied black. A corner piece is `2 pad +
/// radius` across, so the two middle pixels are a straight edge's profile. Returns (pixels, n, pad).
fn shadow_square(radius: f32, k: f32, sigma: f32, dark: f32) -> Option<(Vec<u8>, u32, u32)> {
    let pad = (3.0 * sigma).ceil().max(1.0) as usize;
    let r = radius.max(0.0);
    let c = 2 * pad + r.ceil() as usize;
    let n = 2 * c + 2;
    if n > 1024 {
        return None;
    }
    // How much of each pixel the shape covers. A continuous corner reaches past `c`, but is straight there to within
    // a hundredth of its radius.
    let side = (n - 2 * pad) as f32;
    let mut a = vec![0f32; n * n];
    for y in pad..n - pad {
        for x in pad..n - pad {
            let (px, py) = ((x - pad) as f32 + 0.5, (y - pad) as f32 + 0.5);
            a[y * n + x] = (0.5 - crate::squircle::distance_at(px, py, side, side, r, k)).clamp(0.0, 1.0);
        }
    }
    // Separable Gaussian, out to `pad` either way.
    let kernel: Vec<f32> = (0..=2 * pad).map(|i| (-((i as f32 - pad as f32).powi(2)) / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|k| k / sum).collect();
    let blur = |src: &[f32], horizontal: bool| -> Vec<f32> {
        let mut out = vec![0f32; n * n];
        for y in 0..n {
            for x in 0..n {
                let mut v = 0.0;
                for (i, k) in kernel.iter().enumerate() {
                    let o = i as isize - pad as isize;
                    let (sx, sy) = if horizontal { (x as isize + o, y as isize) } else { (x as isize, y as isize + o) };
                    if sx >= 0 && sy >= 0 && (sx as usize) < n && (sy as usize) < n {
                        v += k * src[sy as usize * n + sx as usize];
                    }
                }
                out[y * n + x] = v;
            }
        }
        out
    };
    let a = blur(&blur(&a, true), false);
    let px = a.iter().flat_map(|&v| [0, 0, 0, (v * dark * 255.0).round().clamp(0.0, 255.0) as u8]).collect();
    Some((px, n as u32, pad as u32))
}

fn bake(dc: &ID2D1DeviceContext, image: &ID2D1Image, width: u32, height: u32) -> Result<ID2D1Bitmap1> {
    bake_as(dc, image, width, height, DXGI_FORMAT_R16G16B16A16_FLOAT)
}

/// `bake` into a bitmap of `format`.
fn bake_as(dc: &ID2D1DeviceContext, image: &ID2D1Image, width: u32, height: u32, format: DXGI_FORMAT) -> Result<ID2D1Bitmap1> {
    unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let out = dc.CreateBitmap(D2D_SIZE_U { width, height }, None, 0, &props)?;
        let prev = dc.GetTarget().ok();
        dc.SetTarget(&out);
        dc.SetDpi(96.0, 96.0);
        dc.BeginDraw();
        dc.SetTransform(&windows_numerics::Matrix3x2::identity());
        dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        dc.DrawImage(image, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_COPY);
        let r = dc.EndDraw(None, None);
        dc.SetTarget(prev.as_ref());
        r.map(|_| out)
    }
}

/// A shadow of `src`'s alpha: black at `alpha`, blurred by `deviation` DIPs.
/// `src`'s alpha blurred by `deviation`, in `colour` at `alpha`.
fn shadow_in(dc: &ID2D1DeviceContext, src: &ID2D1Image, deviation: f32, colour: u32, alpha: f32) -> Result<ID2D1Effect> {
    unsafe {
        let fx = dc.CreateEffect(&CLSID_D2D1Shadow)?;
        fx.SetInput(0, src, true);
        set_f32(&fx, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, deviation)?;
        let ch = |shift: u32| ((colour >> shift) & 0xFF) as f32 / 255.0;
        let c: [f32; 4] = [ch(16), ch(8), ch(0), alpha];
        let bytes: Vec<u8> = c.iter().flat_map(|v| v.to_le_bytes()).collect();
        fx.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &bytes)?;
        Ok(fx)
    }
}

/// An effect's UINT32 property (`set_u32` is for enums).
fn e_u32(e: &ID2D1Effect, index: u32, v: u32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_UINT32, &v.to_le_bytes()) }
}

pub(crate) fn set_u32(e: &ID2D1Effect, index: u32, v: u32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_ENUM, &v.to_le_bytes()) }
}

pub(crate) fn set_f32(e: &ID2D1Effect, index: u32, v: f32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_FLOAT, &v.to_le_bytes()) }
}

fn set_interface<T: Interface>(e: &ID2D1Effect, index: u32, v: &T) -> Result<()> {
    let raw = v.as_raw() as usize;
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_COLOR_CONTEXT, &raw.to_le_bytes()) }
}

/// An 8-bit swap chain for SDR, or a 16-bit float one in scRGB (linear, 1.0 = 80 nits).
/// With `glass` it carries premultiplied alpha, for Mica behind it.
fn swap_chain(dev: &Device, width: u32, height: u32, scrgb: bool, glass: bool) -> Result<IDXGISwapChain1> {
    unsafe {
        let dxgi: IDXGIDevice = dev.d3d.cast()?;
        let adapter = dxgi.GetAdapter()?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: if scrgb { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: if glass { DXGI_ALPHA_MODE_PREMULTIPLIED } else { DXGI_ALPHA_MODE_IGNORE },
            ..Default::default()
        };
        let swap = factory.CreateSwapChainForComposition(&dev.d3d, &desc, None)?;
        if scrgb {
            swap.cast::<IDXGISwapChain3>()?.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
        }
        Ok(swap)
    }
}

fn prep(f: &IDWriteTextFormat) -> Result<()> {
    unsafe {
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// The tiles' cells cover a photo once each, every bitmap stays inside it and under the GPU's limit, and a
    /// photo that fits is one tile with no apron.
    #[test]
    fn tile_grid_covers_the_photo_once() {
        assert_eq!(super::tile_grid(16384, 900, 16384).len(), 1);
        for (w, h) in [(24000, 6000), (16385, 3), (40000, 40000), (4097, 20000)] {
            let grid = super::tile_grid(w, h, 16384);
            let mut area = 0u64;
            for (x, y, tw, th, c) in &grid {
                assert!(c.left >= *x && c.top >= *y && c.right <= x + tw && c.bottom <= y + th, "{w}x{h}");
                assert!(x + tw <= w && y + th <= h && *tw <= super::TILE + 4 && *th <= super::TILE + 4);
                area += (c.right - c.left) as u64 * (c.bottom - c.top) as u64;
            }
            assert_eq!(area, w as u64 * h as u64, "{w}x{h}");
        }
    }

    /// Every icon the code draws is in icons.tsv and in each of the fonts, and icons.tsv has none nobody draws: one
    /// that's missing shows as a box (three did on Windows 10 until 2026-12-13).
    #[test]
    fn every_icon_is_in_the_fonts() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let table: std::collections::BTreeSet<u32> = std::fs::read_to_string(root.join("../scripts/icons/icons.tsv"))
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with('#') && !l.starts_with("svg"))
            .filter_map(|l| u32::from_str_radix(l.split('\t').next()?, 16).ok())
            .collect();
        let mut files: Vec<_> = std::fs::read_dir(root.join("src/app")).unwrap().map(|f| f.unwrap().path()).collect();
        // (A module in several files has a folder of its own.)
        let inside: Vec<_> = files.iter().filter(|f| f.is_dir()).flat_map(|d| std::fs::read_dir(d).unwrap().map(|f| f.unwrap().path())).collect();
        files.extend(inside);
        files.extend(["ui.rs", "explorer.rs", "rowfilter.rs", "settings.rs"].map(|f| root.join("src").join(f)));
        let mut drawn = std::collections::BTreeSet::new();
        for f in files.iter().filter(|f| f.extension().is_some_and(|e| e == "rs")) {
            let text = std::fs::read_to_string(f).unwrap();
            for part in text.split("0x").skip(1) {
                let hex: String = part.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
                let code = if hex.len() == 4 { u32::from_str_radix(&hex, 16).unwrap() } else { 0 };
                // 0xF100: a system command's, not an icon. Windows' own font draws the window buttons.
                if (0xE700..=0xF8FF).contains(&code) && code != 0xF100 && !(0xE921..=0xE923).contains(&code) {
                    assert!(table.contains(&code), "{code:04X} in {} isn't in icons.tsv", f.display());
                    drawn.insert(code);
                }
            }
        }
        let idle: Vec<String> = table.difference(&drawn).map(|c| format!("{c:04X}")).collect();
        assert!(idle.is_empty(), "icons.tsv has icons nothing draws: {idle:?}");
        let text = super::init_text().unwrap();
        for (size, _) in super::ICON_FONTS {
            unsafe {
                let (mut i, mut exists) = (0, windows::core::BOOL(0));
                text.icons.FindFamilyName(&windows::core::HSTRING::from(format!("Looker Icons {size}")), &mut i, &mut exists).unwrap();
                assert!(exists.as_bool(), "no font for {size}");
                let font: super::IDWriteFont = windows::core::Interface::cast(&text.icons.GetFontFamily(i).unwrap().GetFont(0).unwrap()).unwrap();
                for c in &table {
                    assert!(font.HasCharacter(*c).unwrap().as_bool(), "{c:04X} isn't in the {size} font");
                }
            }
        }
    }

    use super::*;

    fn half(h: u16) -> f32 {
        let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
        let e = ((h >> 10) & 0x1F) as i32;
        let m = (h & 0x3FF) as f32;
        s * if e == 0 { m / 1024.0 * 2f32.powi(-14) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) }
    }

    /// Reads a 16-bit float bitmap back as RGBA floats.
    fn read_f16(dc: &ID2D1DeviceContext, bmp: &ID2D1Bitmap1, w: u32, h: u32) -> Vec<[f32; 4]> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_R16G16B16A16_FLOAT, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let cpu = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).unwrap();
            cpu.CopyFromBitmap(None, bmp, None).unwrap();
            let m = cpu.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut out = Vec::new();
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(m.bits.add(y * m.pitch as usize) as *const u16, w as usize * 4);
                for p in row.chunks_exact(4) {
                    out.push([half(p[0]), half(p[1]), half(p[2]), half(p[3])]);
                }
            }
            cpu.Unmap().unwrap();
            out
        }
    }

    fn to_half(v: f32) -> u16 {
        let s = if v < 0.0 { 0x8000 } else { 0 };
        let v = v.abs();
        if v < 2f32.powi(-14) {
            return s | (v / 2f32.powi(-24)).round() as u16;
        }
        let e = v.log2().floor() as i32;
        let m = ((v / 2f32.powi(e) - 1.0) * 1024.0).round() as u16;
        s | (((e + 15) as u16) << 10) + m
    }

    /// Under scRGB the UI layer lands on the photo layer as an SDR frame blends it: a hairline's half-covered
    /// pixel on a light page comes out between the two (not darker than the hairline, as at the light themes'
    /// rounded corners until 2026-11-12), an opaque one as the hairline, and where the UI draws nothing the photo
    /// layer is left alone (a wide-gamut, HDR colour too).
    #[test]
    fn ui_blends_as_sdr() {
        let dev = create_device(true).unwrap();
        let dc = &dev.dc;
        let white = 2.25;
        let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        unsafe {
            dc.SetRenderingControls(&D2D1_RENDERING_CONTROLS { bufferPrecision: D2D1_BUFFER_PRECISION_16BPC_FLOAT, tileSize: D2D_SIZE_U { width: 0, height: 0 } });
            let page = lin(0.9) * white;
            let photo_px: Vec<u16> = [[page, page, page], [page, page, page], [-0.1, 3.0, 0.5]]
                .iter()
                .flat_map(|c| [to_half(c[0]), to_half(c[1]), to_half(c[2]), to_half(1.0)])
                .collect();
            let fprops = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_R16G16B16A16_FLOAT, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let photo = dc.CreateBitmap(D2D_SIZE_U { width: 3, height: 1 }, Some(photo_px.as_ptr() as _), 24, &fprops).unwrap();
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                ..fprops
            };
            // BGRA premultiplied: 0.8 grey at half coverage, the same grey whole, nothing.
            let ui_px = [102u8, 102, 102, 128, 204, 204, 204, 255, 0, 0, 0, 0];
            let ui = dc.CreateBitmap(D2D_SIZE_U { width: 3, height: 1 }, Some(ui_px.as_ptr() as _), 12, &props).unwrap();
            let (fx, _) = ui_over(dc, &photo, &ui, white, false).unwrap();
            let out = read_f16(dc, &bake(dc, &fx.GetOutput().unwrap(), 3, 1).unwrap(), 3, 1);
            println!("{out:?}");
            let half = lin(102.0 / 255.0 + (1.0 - 128.0 / 255.0) * 0.9) * white;
            assert!((out[0][1] - half).abs() < 0.01 && (out[0][3] - 1.0).abs() < 0.01, "half covered {:?}, want {half}", out[0]);
            // Never darker than the hairline itself.
            assert!(out[0][1] > lin(0.8) * white);
            assert!((out[1][1] - lin(0.8) * white).abs() < 0.01, "whole {:?}", out[1]);
            assert!(out[2][3].abs() < 0.001, "untouched {:?}", out[2]);
        }
    }

    /// What the colour-management effect's alpha modes do with a translucent pixel (6 % white, premultiplied).
    #[test]
    #[ignore]
    fn alpha_modes() {
        let dev = create_device(true).unwrap();
        let dc = &dev.dc;
        unsafe {
            dc.SetRenderingControls(&D2D1_RENDERING_CONTROLS { bufferPrecision: D2D1_BUFFER_PRECISION_16BPC_FLOAT, tileSize: D2D_SIZE_U { width: 0, height: 0 } });
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let px = [15u8, 15, 15, 15, 128, 128, 128, 255];
            let src = dc.CreateBitmap(D2D_SIZE_U { width: 2, height: 1 }, Some(px.as_ptr() as _), 8, &props).unwrap();
            for mode in [D2D1_COLORMANAGEMENT_ALPHA_MODE_PREMULTIPLIED, D2D1_COLORMANAGEMENT_ALPHA_MODE_STRAIGHT] {
                let cm = dc.CreateEffect(&CLSID_D2D1ColorManagement).unwrap();
                cm.SetInput(0, &src, true);
                set_interface(&cm, D2D1_COLORMANAGEMENT_PROP_SOURCE_COLOR_CONTEXT.0 as u32, &dc.CreateColorContext(D2D1_COLOR_SPACE_SRGB, None).unwrap()).unwrap();
                set_interface(&cm, D2D1_COLORMANAGEMENT_PROP_DESTINATION_COLOR_CONTEXT.0 as u32, &dc.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None).unwrap()).unwrap();
                set_u32(&cm, D2D1_COLORMANAGEMENT_PROP_ALPHA_MODE.0 as u32, mode.0 as u32).unwrap();
                let out = bake(dc, &cm.GetOutput().unwrap(), 2, 1).unwrap();
                println!("mode {}: {:?}", mode.0, read_f16(dc, &out, 2, 1));
            }
        }
    }

    /// 100 % from half a pixel off lands on whole pixels, exactly one per image pixel; a scale a hair under 1 is 1.
    #[test]
    fn hard_pixels_line_up() {
        let r = pixel_rect_at(D2D_RECT_F { left: 194.5, top: 192.25, right: 1194.5, bottom: 754.25 }, 1000, 562, 1.0).unwrap();
        assert_eq!((r.left, r.top, r.right - r.left, r.bottom - r.top), (195.0, 192.0, 1000.0, 562.0));
        let r = pixel_rect_at(D2D_RECT_F { left: 10.3, top: 0.0, right: 10.3 + 666.6, bottom: 374.0 }, 1000, 562, 1.5).unwrap();
        assert!((r.left * 1.5 - (r.left * 1.5).round()).abs() < 1e-3);
        assert!(((r.right - r.left) * 1.5 - 1000.0).abs() < 1e-2);
        assert!(pixel_rect_at(D2D_RECT_F { left: 0.0, top: 0.0, right: 500.0, bottom: 281.0 }, 1000, 562, 1.0).is_none());
    }

    /// Mid-way through a zoom to 100 % (99.05 % of a 6000-pixel photo) the drawn box is the view's own, not
    /// snapped to 100 % out of its corner (which jolted the picture for a few frames).
    #[test]
    fn hard_pixels_follow_a_zoom_near_100() {
        let dest = D2D_RECT_F { left: -2105.0, top: -1599.0, right: -2105.0 + 5942.76, bottom: -1599.0 + 3961.84 };
        let r = pixel_rect_at(dest, 6000, 4000, 1.0).unwrap();
        assert!((r.right - dest.right).abs() < 0.6 && (r.bottom - dest.bottom).abs() < 0.6, "{r:?}");
        // A hair under 100 % still lands on exactly 6000 pixels.
        let r = pixel_rect_at(D2D_RECT_F { right: -2105.0 + 5999.95, ..dest }, 6000, 4000, 1.0).unwrap();
        assert_eq!(r.right - r.left, 6000.0);
    }

    /// A light line's corner gives off the light its cover should, a dark one's keeps its cover; both meet the straights
    /// whole and are the same down as across.
    #[test]
    fn line_corners_are_even() {
        for (line, ground) in [(24, 3), (6, 30)] {
            let key = LineCorners { radius: 352, even: 64, width: 64, line, ground };
            let (px, n) = key.corner_pixels();
            let (px, n) = (&px, n as usize);
            assert_eq!(n, 9);
            assert!(px[n - 1] > 250 && px[2 * n - 1] < 5, "{px:?}");
            for i in 0..n * n {
                assert!(px[i].abs_diff(px[(i % n) * n + i / n]) <= 6, "{i}: {px:?}");
            }
            let lin = |v: f32| colour::srgb_to_linear(v);
            let (l, g) = (line as f32 / 32.0, ground as f32 / 32.0);
            let half = g + (l - g) * key.share(0.5);
            if l > g {
                assert!((lin(half) - (lin(l) + lin(g)) / 2.0).abs() < 1e-3);
            } else {
                assert_eq!(key.share(0.5), 0.5);
            }
            assert_eq!((key.share(0.0), key.share(1.0)), (0.0, 1.0));
        }
    }

    /// What a frame's worth of rounded shapes costs each way Direct2D can draw them.
    /// `cargo test --profile fast rounded_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn rounded_speed() {
        let dev = create_device(true).unwrap();
        let dc = &dev.dc;
        let dc1: ID2D1DeviceContext1 = dc.cast().unwrap();
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = dc.CreateBitmap(D2D_SIZE_U { width: 2560, height: 1440 }, None, 0, &props).unwrap();
            dc.SetTarget(&target);
            let brush = dc.CreateSolidColorBrush(&rgba(0xFFFFFF, 0.5), None).unwrap();
            let factory = dc.GetFactory().unwrap();
            let zero = D2D_RECT_F { left: 0.0, top: 0.0, right: 240.0, bottom: 30.0 };
            let kept = crate::squircle::path(&factory, &zero, 6.0).unwrap();
            let mesh = dc1.CreateFilledGeometryRealization(&kept, 0.1).unwrap();
            const N: usize = 300;
            for (name, way) in [("rounded rectangle", 0), ("path made each time", 1), ("kept path, moved", 2), ("mesh, moved", 3), ("rounded rectangle", 0)] {
                let mut best = [f64::MAX; 2];
                for frame in 0..60 {
                    let t = std::time::Instant::now();
                    dc.BeginDraw();
                    for i in 0..N {
                        let (x, y) = ((i % 10) as f32 * 250.0, (i / 10) as f32 * 40.0 + frame as f32);
                        let r = D2D_RECT_F { left: x, top: y, right: x + 240.0, bottom: y + 30.0 };
                        match way {
                            0 => dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0, radiusY: 6.0 }, &brush),
                            1 => dc.FillGeometry(&crate::squircle::path(&factory, &r, 6.0).unwrap(), &brush, None),
                            _ => {
                                let mut was = windows_numerics::Matrix3x2::identity();
                                dc.GetTransform(&mut was);
                                dc.SetTransform(&(windows_numerics::Matrix3x2::translation(x, y) * was));
                                if way == 2 {
                                    dc.FillGeometry(&kept, &brush, None);
                                } else {
                                    dc1.DrawGeometryRealization(&mesh, &brush);
                                }
                                dc.SetTransform(&was);
                            }
                        }
                    }
                    dc.EndDraw(None, None).unwrap();
                    let cpu = t.elapsed().as_secs_f64() * 1000.0;
                    // Until the GPU's done: read a pixel back.
                    let cpu_props = D2D1_BITMAP_PROPERTIES1 { bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, colorContext: std::mem::ManuallyDrop::new(None), ..props };
                    let back = dc.CreateBitmap(D2D_SIZE_U { width: 1, height: 1 }, None, 0, &cpu_props).unwrap();
                    back.CopyFromBitmap(None, &target, Some(&D2D_RECT_U { left: 0, top: 0, right: 1, bottom: 1 })).unwrap();
                    back.Map(D2D1_MAP_OPTIONS_READ).unwrap();
                    back.Unmap().unwrap();
                    let all = t.elapsed().as_secs_f64() * 1000.0;
                    best = [best[0].min(cpu), best[1].min(all)];
                }
                println!("{N} x {name}: {:.2} ms to send, {:.2} ms with the GPU", best[0], best[1]);
            }
        }
    }

    /// A card's shadow, fill and hairline on a light page, at 2x, written to `%TEMP%\looker-card-corner.png` to
    /// look at the corners. `cargo test --release card_corner -- --ignored`
    #[test]
    #[ignore]
    fn card_corner() {
        let dev = create_device(true).unwrap();
        let dc = &dev.dc;
        let (w, h) = (240u32, 160u32);
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 192.0,
                dpiY: 192.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).unwrap();
            dc.SetTarget(&target);
            dc.SetDpi(192.0, 192.0);
            dc.BeginDraw();
            dc.Clear(Some(&rgb(0xEDE7DC)));
            let brush = dc.CreateSolidColorBrush(&rgb(0), None).unwrap();
            let r = D2D_RECT_F { left: 20.0, top: 20.0, right: 100.0, bottom: 60.0 };
            // `soft_shadow`'s nine pieces, at 2x.
            let (px, n, pad) = shadow_square(20.0, 1.0, 2.6 * 2.0, 0.30).unwrap();
            let bprops = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: props.pixelFormat,
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let bmp = dc.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr() as _), n * 4, &bprops).unwrap();
            let (nf, c, grow) = (n as f32, (n as f32 - 2.0) / 2.0, pad as f32 / 2.0);
            let out = D2D_RECT_F { left: r.left - grow, top: r.top - grow + 2.0, right: r.right + grow, bottom: r.bottom + grow + 2.0 };
            let cd = c / 2.0;
            let (xs, ys) = ([out.left, out.left + cd, out.right - cd, out.right], [out.top, out.top + cd, out.bottom - cd, out.bottom]);
            let src = [0.0, c, c + 2.0, nf];
            for row in 0..3 {
                for col in 0..3 {
                    let d = D2D_RECT_F { left: xs[col], top: ys[row], right: xs[col + 1], bottom: ys[row + 1] };
                    let sr = D2D_RECT_F { left: src[col], top: src[row], right: src[col + 1], bottom: src[row + 1] };
                    dc.DrawBitmap(&bmp, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&sr), None);
                }
            }
            brush.SetColor(&rgb(0xF6F1E8));
            crate::squircle::Shape::new(dc, r, 10.0).fill(dc, &brush);
            brush.SetColor(&rgb(0xD9D1C3));
            let hp = 0.25;
            let s = D2D_RECT_F { left: r.left + hp, top: r.top + hp, right: r.right - hp, bottom: r.bottom - hp };
            crate::squircle::Shape::new(dc, s, 10.0 - hp).stroke(dc, &brush, 0.5);
            dc.EndDraw(None, None).unwrap();
            let cpu_props = D2D1_BITMAP_PROPERTIES1 { bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, ..props };
            let cpu = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &cpu_props).unwrap();
            cpu.CopyFromBitmap(None, &target, None).unwrap();
            let m = cpu.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut px = Vec::new();
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(m.bits.add(y * m.pitch as usize), w as usize * 4);
                px.extend(row.chunks_exact(4).flat_map(|c| [c[2], c[1], c[0], 255]));
            }
            cpu.Unmap().unwrap();
            let out = std::env::temp_dir().join("looker-card-corner.png");
            image::save_buffer(&out, &px, w, h, image::ExtendedColorType::Rgba8).unwrap();
            println!("{}", out.display());
        }
    }

    /// sRGB white lands at the white scale; a Display P3 red lands outside sRGB (red above white, negative
    /// green and blue), and two P3 reds that sRGB would clip to one stay apart.
    /// `LOOKER_P3_ICC=<a Display P3 profile> cargo test --release photos_reach_scrgb -- --nocapture`
    #[test]
    fn photos_reach_scrgb() {
        let dev = create_device(true).unwrap();
        let dc = &dev.dc;
        unsafe {
            dc.SetRenderingControls(&D2D1_RENDERING_CONTROLS { bufferPrecision: D2D1_BUFFER_PRECISION_16BPC_FLOAT, tileSize: D2D_SIZE_U { width: 0, height: 0 } });
        }
        let convert = |px: &[u8], colour: &crate::imaging::Colour| unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let src = dc.CreateBitmap(D2D_SIZE_U { width: 2, height: 1 }, Some(px.as_ptr() as _), 8, &props).unwrap();
            let fx = to_scrgb(dc, &src.cast().unwrap(), &colour_context(dc, colour).unwrap(), 2.0, true).unwrap();
            let out = bake(dc, &fx.GetOutput().unwrap(), 2, 1).unwrap();
            read_f16(dc, &out, 2, 1)
        };
        // BGRA: white, then mid grey.
        let s = convert(&[255, 255, 255, 255, 128, 128, 128, 255], &crate::imaging::Colour::Srgb);
        println!("sRGB white {:?}, grey {:?}", s[0], s[1]);
        assert!((s[0][0] - 2.0).abs() < 0.01 && (s[0][3] - 1.0).abs() < 0.01);
        assert!((s[1][0] - 2.0 * 0.2158).abs() < 0.01);
        let Some(p3) = std::env::var("LOOKER_P3_ICC").ok().and_then(|p| std::fs::read(p).ok()) else {
            println!("LOOKER_P3_ICC not set: skipped the wide-gamut half");
            return;
        };
        let p = convert(&[0, 0, 255, 255, 0, 0, 240, 255], &crate::imaging::Colour::Icc(std::sync::Arc::new(p3)));
        println!("P3 red {:?}, darker P3 red {:?}", p[0], p[1]);
        assert!(p[0][0] > 2.0 && p[0][1] < 0.0 && p[0][2] < 0.0);
        assert!(p[0][0] - p[1][0] > 0.1);
    }
}

/// How light a colour is, in sRGB values.
fn luma(c: D2D1_COLOR_F) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// What a thin outline's corners are worked out from (`Gfx::line_round`): its middle's radius and its width in 64ths of
/// a pixel, how continuous the corner is in 64ths, and how light the line and its ground are in 32nds.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LineCorners {
    radius: u32,
    even: u32,
    width: u32,
    line: u32,
    ground: u32,
}

impl LineCorners {
    /// How far from the ground's sRGB value to the line's a pixel `cover` covered goes, for the light it should give off.
    /// A line darker than its ground keeps its plain cover: it looks even so, and thin round the corners in linear light.
    fn share(&self, cover: f32) -> f32 {
        let (l, g) = (self.line as f32 / 32.0, self.ground as f32 / 32.0);
        if self.line <= self.ground || cover <= 0.0 || cover >= 1.0 {
            return cover.clamp(0.0, 1.0);
        }
        let (a, b) = (colour::srgb_to_linear(g), colour::srgb_to_linear(l));
        let v = a + (b - a) * cover;
        let v = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        ((v - g) / (l - g)).clamp(0.0, 1.0)
    }

    /// The top left corner's pixels (alpha) and how many a side: past them the line is straight.
    fn corner_pixels(&self) -> (Vec<u8>, u32) {
        const SUB: usize = 8;
        let (h, curve) = (self.width as f32 / 128.0, crate::squircle::corner(self.radius as f32 / 64.0, self.even as f32 / 64.0));
        let n = (curve[0].0 + h).ceil().max(1.0) as usize;
        // The line's middle, from the top edge round to the left one.
        let far = n as f32 + 2.0;
        let mut line = vec![(far, h)];
        for c in [0, 3, 6] {
            for i in 0..=16 {
                let (u, v) = (i as f32 / 16.0, 1.0 - i as f32 / 16.0);
                let f = [v * v * v, 3.0 * v * v * u, 3.0 * v * u * u, u * u * u];
                line.push((0..4).fold((h, h), |p, j| (p.0 + f[j] * curve[c + j].0, p.1 + f[j] * curve[c + j].1)));
            }
        }
        line.push((h, far));
        let distance = |x: f32, y: f32| {
            line.windows(2).fold(f32::MAX, |least, s| {
                let (dx, dy) = (s[1].0 - s[0].0, s[1].1 - s[0].1);
                let along = (((x - s[0].0) * dx + (y - s[0].1) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
                least.min((x - s[0].0 - along * dx).hypot(y - s[0].1 - along * dy))
            })
        };
        let mut px = Vec::with_capacity(n * n);
        for y in 0..n {
            for x in 0..n {
                let (x, y) = (x as f32, y as f32);
                let middle = distance(x + 0.5, y + 0.5);
                // (Half a pixel's diagonal: whole in or whole out.)
                let cover = if middle > h + 0.71 {
                    0.0
                } else if middle + 0.71 < h {
                    1.0
                } else {
                    let at = |i: usize| (i as f32 + 0.5) / SUB as f32;
                    (0..SUB * SUB).filter(|i| distance(x + at(i % SUB), y + at(i / SUB)) <= h).count() as f32 / (SUB * SUB) as f32
                };
                px.push((self.share(cover) * 255.0).round() as u8);
            }
        }
        (px, n as u32)
    }
}

/// The curve of a tab's flares into the line it sits on (`Gfx::tab_path`), for the tab `r`: `inset` is its outline's
/// half width, which runs inside the fill's edge and so round a little more here.
fn flare_curve(r: &D2D_RECT_F, flare: f32, inset: f32) -> [(f32, f32); 10] {
    let (radius, k) = crate::squircle::fit(r, if flare > 0.0 { flare + inset } else { 0.0 });
    crate::squircle::corner(radius, k)
}

/// A fill that replaced what was under it in the UI layer (`Gfx::mark_copy`).
#[derive(Clone, Copy)]
enum CopyShape {
    Rect(D2D_RECT_F),
    Round(D2D_RECT_F, f32),
    Tab(D2D_RECT_F, f32, f32),
}

#[derive(Clone, Copy)]
struct CopyMark {
    shape: CopyShape,
    transform: windows_numerics::Matrix3x2,
    /// The clip it was drawn under, in untransformed DIPs.
    clip: Option<D2D_RECT_F>,
}

/// `r` through `m` (no rotation in Looker's transforms): its bounding box.
fn bounds(m: &windows_numerics::Matrix3x2, r: D2D_RECT_F) -> D2D_RECT_F {
    let p = |x: f32, y: f32| (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32);
    let (a, b) = (p(r.left, r.top), p(r.right, r.bottom));
    D2D_RECT_F { left: a.0.min(b.0), top: a.1.min(b.1), right: a.0.max(b.0), bottom: a.1.max(b.1) }
}

/// An IEEE half float's value (the scRGB swap chain's channels).
fn half_to_f32(h: u16) -> f32 {
    let (sign, exp, frac) = ((h >> 15) as u32, ((h >> 10) & 0x1F) as i32, (h & 0x3FF) as f32);
    let v = match exp {
        0 => frac / 1024.0 * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + frac / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}
