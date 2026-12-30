//! A page's drawing as bytes: recorded in one process and drawn again in another, still as vectors.
//!
//! Printing draws a document's page into a command list on the print device. The document is
//! read in a decode host (dochost.rs), so the host draws the page into a command list of its own and reads that back
//! call by call (`Recorder`: Direct2D streams a list to any `ID2D1CommandSink`), and Looker makes the same calls on its
//! own device (`replay`). Text crosses as glyph runs with their font's file and the characters behind them, so it prints
//! as text and stays searchable in a PDF.
//!
//! What `docx::draw_page`, `pptx::draw_page` and Windows' PDF renderer use is carried: the last nests lists in lists and
//! brushes, brings a PDF's own fonts along, and blends and masks with Direct2D's effects. Anything else fails the
//! recording (dochost.rs then sends the page as a picture).
//!
//! The bytes: how long the first part is (u64), then what the calls need (fonts, brushes, images...), then the calls.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, HMODULE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, Result as WinResult, implement};
use windows_numerics::{Matrix3x2, Matrix4x4, Vector2};

use crate::decodehost::wire::{R, W};

// What's needed by the calls after it, each kind numbered in the order it comes.
const FONT: u8 = 1;
const BRUSH: u8 = 2;
const BITMAP: u8 = 3;
const STYLE: u8 = 4;
// The calls.
const TRANSFORM: u8 = 10;
const ANTIALIAS: u8 = 11;
const TEXT_ANTIALIAS: u8 = 12;
const BLEND: u8 = 13;
const CLEAR: u8 = 14;
const GLYPHS: u8 = 15;
const LINE: u8 = 16;
const STROKE: u8 = 17;
const STROKE_RECT: u8 = 18;
const DRAW_BITMAP: u8 = 19;
const FILL: u8 = 20;
const FILL_RECT: u8 = 21;
const PUSH_CLIP: u8 = 22;
const POP_CLIP: u8 = 23;
const PUSH_LAYER: u8 = 24;
const POP_LAYER: u8 = 25;
const DRAW_IMAGE: u8 = 26;
const FILL_MASK: u8 = 27;
const BLEND_IMAGE: u8 = 28;
const GRADIENT_MESH: u8 = 29;
// More of what's needed: these two are images, numbered along with the bitmaps.
const LIST: u8 = 5;
const EFFECT: u8 = 6;

// A geometry's parts.
const FIGURE: u8 = 1;
const LINES: u8 = 2;
const CURVES: u8 = 3;
const FLAGS: u8 = 4;
const END_FIGURE: u8 = 5;
const END: u8 = 0;

/// No brush, style or image.
const NONE: u32 = u32::MAX;

/// How deep lists and effects may nest.
const DEEPEST: u32 = 40;

/// A bitmap format's bytes per pixel (None: it isn't carried).
fn pixel_size(f: DXGI_FORMAT) -> Option<usize> {
    match f {
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Some(4),
        DXGI_FORMAT_A8_UNORM => Some(1),
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_UNORM => Some(8),
        _ => None,
    }
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// A call that isn't carried. (Named in the log: a page that isn't printed has to be traced back to one.)
fn unsupported(what: &str) -> windows::core::Error {
    crate::trace::mark(format!("page drawing: {what} isn't carried"));
    windows::core::Error::new(E_NOTIMPL, what)
}

fn point(w: &mut W, p: &Vector2) {
    w.f32(p.X);
    w.f32(p.Y);
}

fn rect(w: &mut W, r: &D2D_RECT_F) {
    for v in [r.left, r.top, r.right, r.bottom] {
        w.f32(v);
    }
}

fn matrix(w: &mut W, m: &Matrix3x2) {
    for v in [m.M11, m.M12, m.M21, m.M22, m.M31, m.M32] {
        w.f32(v);
    }
}

fn colour(w: &mut W, c: &D2D1_COLOR_F) {
    for v in [c.r, c.g, c.b, c.a] {
        w.f32(v);
    }
}

fn opt_rect(w: &mut W, r: *const D2D_RECT_F) {
    match unsafe { r.as_ref() } {
        Some(r) => {
            w.u8(1);
            rect(w, r);
        }
        None => w.u8(0),
    }
}

// --- Recording ----------------------------------------------------------------------------------------

/// Records pages, on a software device of its own.
pub struct Recorder {
    d3d: ID3D11Device,
    dc: ID2D1DeviceContext,
    /// Knows Direct2D's own effects and nobody else's (the recording one gets whatever a renderer registers).
    plain: ID2D1Factory1,
}

impl Recorder {
    pub fn new() -> Result<Recorder, String> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).map_err(err)?;
            let d3d = d3d.ok_or("no device")?;
            let dxgi: IDXGIDevice = d3d.cast().map_err(err)?;
            if let Ok(mt) = d3d.GetImmediateContext().and_then(|c| c.cast::<ID3D11Multithread>()) {
                let _ = mt.SetMultithreadProtected(true); // (Windows' PDF renderer)
            }
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).map_err(err)?;
            let dc = factory.CreateDevice(&dxgi).and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)).map_err(err)?;
            let plain = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(err)?;
            Ok(Recorder { d3d, dc, plain })
        }
    }

    /// What `draw` draws, for `replay`.
    pub fn record(&self, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>) -> Result<Vec<u8>, String> {
        self.record_as(draw, false)
    }

    /// `outlines`: every glyph as a shape, as one is whose font can't be read.
    fn record_as(&self, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>, outlines: bool) -> Result<Vec<u8>, String> {
        unsafe {
            let list = self.dc.CreateCommandList().map_err(err)?;
            self.dc.SetTarget(&list);
            self.dc.BeginDraw();
            let drawn = draw(&self.dc);
            let ended = self.dc.EndDraw(None, None).map_err(err);
            self.dc.SetTarget(None);
            drawn?;
            ended?;
            list.Close().map_err(err)?;
            let mut out = Out::new(&self.dc, &self.plain);
            out.outlines = outlines;
            out.res.u64(0); // (its length, once it's known)
            let out = Rc::new(RefCell::new(out));
            let sink: ID2D1CommandSink5 = Sink { out: out.clone() }.into();
            let streamed = list.Stream(&sink).map_err(err);
            let bytes = {
                let mut o = out.borrow_mut();
                let mut all = std::mem::take(&mut o.res.0);
                let len = all.len() as u64 - 8;
                all[..8].copy_from_slice(&len.to_le_bytes());
                all.append(&mut o.w.0);
                all
            };
            drop((sink, out, list));
            // (Direct3D lets nothing go until its context is flushed.)
            if let Ok(c) = self.d3d.GetImmediateContext() {
                c.Flush();
            }
            streamed.map(|()| bytes)
        }
    }
}

/// A brush's point. The `windows` crate declares these getters as returning theirs in a register, but Direct2D writes it
/// where a hidden second argument says (calling them as declared crashes).
unsafe fn a_point<I: Interface>(brush: &I, get: unsafe extern "system" fn(*mut std::ffi::c_void) -> Vector2) -> Vector2 {
    let mut p = Vector2::default();
    unsafe {
        let get: unsafe extern "system" fn(*mut std::ffi::c_void, *mut Vector2) -> *mut Vector2 = std::mem::transmute(get);
        get(brush.as_raw(), &mut p);
    }
    p
}

/// The bytes so far, and what's been sent already, by its bytes: Direct2D reads a list back through one brush whose
/// colour it changes between calls, so the same object isn't the same brush. (Fonts don't change, and are kept.)
struct Out {
    dc: ID2D1DeviceContext,
    plain: ID2D1Factory1,
    /// What the calls need.
    res: W,
    /// The calls (of the list being read).
    w: W,
    fonts: Vec<(IDWriteFontFace, Option<u32>)>,
    sent_fonts: HashMap<Vec<u8>, u32>,
    brushes: HashMap<Vec<u8>, u32>,
    /// How many images there are: bitmaps, lists and effects.
    images: u32,
    /// Where each one's bytes are, and its number.
    bitmaps: Vec<(std::ops::Range<usize>, u32)>,
    /// (Closed ones never change, and are kept.)
    lists: Vec<(ID2D1CommandList, u32)>,
    styles: HashMap<Vec<u8>, u32>,
    outlines: bool,
    depth: u32,
}

impl Out {
    fn new(dc: &ID2D1DeviceContext, plain: &ID2D1Factory1) -> Out {
        Out {
            dc: dc.clone(),
            plain: plain.clone(),
            res: W::default(),
            w: W::default(),
            fonts: Vec::new(),
            sent_fonts: HashMap::new(),
            brushes: HashMap::new(),
            images: 0,
            bitmaps: Vec::new(),
            lists: Vec::new(),
            styles: HashMap::new(),
            outlines: false,
            depth: 0,
        }
    }

    fn next_image(&mut self) -> u32 {
        self.images += 1;
        self.images - 1
    }

    fn image(&mut self, i: &ID2D1Image) -> WinResult<u32> {
        if self.depth >= DEEPEST {
            return Err(unsupported("nesting this deep"));
        }
        if let Ok(b) = i.cast::<ID2D1Bitmap>() {
            self.bitmap(&b)
        } else if let Ok(l) = i.cast::<ID2D1CommandList>() {
            self.list(&l)
        } else if let Ok(e) = i.cast::<ID2D1Effect>() {
            self.depth += 1;
            let sent = self.effect(&e);
            self.depth -= 1;
            sent
        } else {
            Err(unsupported("image"))
        }
    }

    /// A list within the page: read with a sink of its own, which takes this over meanwhile.
    fn list(&mut self, l: &ID2D1CommandList) -> WinResult<u32> {
        if let Some((_, i)) = self.lists.iter().find(|(o, _)| o == l) {
            return Ok(*i);
        }
        let outer = std::mem::take(&mut self.w);
        let blank = || Out::new(&self.dc, &self.plain);
        let (stand_in, after) = (blank(), blank());
        let shared = Rc::new(RefCell::new(std::mem::replace(self, stand_in)));
        shared.borrow_mut().depth += 1;
        let sink: ID2D1CommandSink5 = Sink { out: shared.clone() }.into();
        let streamed = unsafe { l.Stream(&sink) };
        drop(sink);
        *self = shared.replace(after);
        self.depth -= 1;
        let calls = std::mem::replace(&mut self.w, outer);
        streamed?;
        self.res.u8(LIST);
        self.res.u32(calls.0.len() as u32);
        self.res.0.extend_from_slice(&calls.0);
        let i = self.next_image();
        self.lists.push((l.clone(), i));
        Ok(i)
    }

    /// One of Direct2D's own effects: which, its settings, and the images it works on.
    fn effect(&mut self, e: &ID2D1Effect) -> WinResult<u32> {
        let mut w = W::default();
        w.u8(EFFECT);
        unsafe {
            let mut id = [0u8; 16];
            e.GetValue(D2D1_PROPERTY_CLSID.0 as u32, D2D1_PROPERTY_TYPE_CLSID, &mut id)?;
            let guid: GUID = std::ptr::read_unaligned(id.as_ptr() as _);
            if self.plain.GetEffectProperties(&guid).is_err() {
                return Err(unsupported(&format!("effect {guid:?}")));
            }
            w.0.extend_from_slice(&id);
            let mut settings = Vec::new();
            for i in 0..e.GetPropertyCount() {
                let kind = e.GetType(i);
                let mut v = vec![0u8; e.GetValueSize(i) as usize];
                if kind == D2D1_PROPERTY_TYPE_IUNKNOWN || kind == D2D1_PROPERTY_TYPE_COLOR_CONTEXT {
                    let mut p = [0u8; size_of::<usize>()];
                    e.GetValue(i, kind, &mut p)?;
                    if let Some(object) = std::mem::transmute::<[u8; size_of::<usize>()], Option<IUnknown>>(p) {
                        drop(object);
                        return Err(unsupported(&format!("a setting of effect {guid:?}")));
                    }
                    continue;
                }
                if !v.is_empty() {
                    e.GetValue(i, kind, &mut v)?;
                }
                settings.push((i, kind, v));
            }
            w.u32(settings.len() as u32);
            for (i, kind, v) in settings {
                w.u32(i);
                w.i32(kind.0);
                w.u32(v.len() as u32);
                w.0.extend_from_slice(&v);
            }
            let n = e.GetInputCount();
            w.u32(n);
            for i in 0..n {
                let input = match e.GetInput(i) {
                    Ok(image) => self.image(&image)?,
                    Err(_) => NONE,
                };
                w.u32(input);
            }
        }
        self.res.0.append(&mut w.0);
        Ok(self.next_image())
    }

    fn brush(&mut self, b: &ID2D1Brush) -> WinResult<u32> {
        let mut w = W::default();
        w.u8(BRUSH);
        unsafe {
            let stops = |w: &mut W, c: &ID2D1GradientStopCollection| {
                let mut all = vec![D2D1_GRADIENT_STOP::default(); c.GetGradientStopCount() as usize];
                c.GetGradientStops(&mut all);
                w.i32(c.GetColorInterpolationGamma().0);
                w.i32(c.GetExtendMode().0);
                w.u32(all.len() as u32);
                for s in &all {
                    w.f32(s.position);
                    colour(w, &s.color);
                }
            };
            if let Ok(s) = b.cast::<ID2D1SolidColorBrush>() {
                w.u8(0);
                colour(&mut w, &s.GetColor());
            } else if let Ok(l) = b.cast::<ID2D1LinearGradientBrush>() {
                w.u8(1);
                point(&mut w, &a_point(&l, l.vtable().GetStartPoint));
                point(&mut w, &a_point(&l, l.vtable().GetEndPoint));
                stops(&mut w, &l.GetGradientStopCollection()?);
            } else if let Ok(r) = b.cast::<ID2D1RadialGradientBrush>() {
                w.u8(2);
                point(&mut w, &a_point(&r, r.vtable().GetCenter));
                point(&mut w, &a_point(&r, r.vtable().GetGradientOriginOffset));
                w.f32(r.GetRadiusX());
                w.f32(r.GetRadiusY());
                stops(&mut w, &r.GetGradientStopCollection()?);
            } else if let Ok(i) = b.cast::<ID2D1ImageBrush>() {
                let image = match i.GetImage() {
                    Ok(image) => self.image(&image)?,
                    Err(_) => NONE,
                };
                w.u8(3);
                w.u32(image);
                rect(&mut w, &i.GetSourceRectangle());
                for v in [i.GetExtendModeX().0, i.GetExtendModeY().0, i.GetInterpolationMode().0] {
                    w.i32(v);
                }
            } else if let Ok(i) = b.cast::<ID2D1BitmapBrush1>() {
                let image = self.bitmap(&i.GetBitmap()?)?;
                w.u8(4);
                w.u32(image);
                for v in [i.GetExtendModeX().0, i.GetExtendModeY().0, i.GetInterpolationMode1().0] {
                    w.i32(v);
                }
            } else {
                return Err(unsupported("brush"));
            }
            w.f32(b.GetOpacity());
            let mut m = Matrix3x2::identity();
            b.GetTransform(&mut m);
            matrix(&mut w, &m);
        }
        Ok(once(&mut self.brushes, &mut self.res, w))
    }

    fn opt_brush(&mut self, b: Option<&ID2D1Brush>) -> WinResult<u32> {
        b.map_or(Ok(NONE), |b| self.brush(b))
    }

    fn style(&mut self, s: Option<&ID2D1StrokeStyle>) -> WinResult<u32> {
        let Some(s) = s else { return Ok(NONE) };
        let mut w = W::default();
        w.u8(STYLE);
        unsafe {
            for v in [s.GetStartCap().0, s.GetEndCap().0, s.GetDashCap().0, s.GetLineJoin().0, s.GetDashStyle().0] {
                w.i32(v);
            }
            w.f32(s.GetMiterLimit());
            w.f32(s.GetDashOffset());
            let mut dashes = vec![0f32; if s.GetDashStyle() == D2D1_DASH_STYLE_CUSTOM { s.GetDashesCount() as usize } else { 0 }];
            if !dashes.is_empty() {
                s.GetDashes(&mut dashes);
            }
            w.u32(dashes.len() as u32);
            for d in dashes {
                w.f32(d);
            }
            // (A line as wide whatever the transform, or as thin as can be.)
            w.i32(s.cast::<ID2D1StrokeStyle1>().map_or(D2D1_STROKE_TRANSFORM_TYPE_NORMAL, |s| s.GetStrokeTransformType()).0);
        }
        Ok(once(&mut self.styles, &mut self.res, w))
    }

    fn bitmap(&mut self, b: &ID2D1Bitmap) -> WinResult<u32> {
        let start = self.res.0.len();
        unsafe {
            let (size, format) = (b.GetPixelSize(), b.GetPixelFormat());
            let Some(each) = pixel_size(format.format) else { return Err(unsupported("bitmap")) };
            let (mut dx, mut dy) = (96.0, 96.0);
            b.GetDpi(&mut dx, &mut dy);
            let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: dx, dpiY: dy, bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, colorContext: std::mem::ManuallyDrop::new(None) };
            let copy = self.dc.CreateBitmap(size, None, 0, &props)?;
            copy.CopyFromBitmap(None, b, None)?;
            let map = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = size.width as usize * each;
            let w = &mut self.res;
            w.u8(BITMAP);
            w.i32(format.format.0);
            w.i32(format.alphaMode.0);
            w.u32(size.width);
            w.u32(size.height);
            w.f32(dx);
            w.f32(dy);
            w.0.reserve(row * size.height as usize);
            for y in 0..size.height as usize {
                w.0.extend_from_slice(std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), row));
            }
            copy.Unmap()?;
        }
        let all = &self.res.0;
        if let Some((_, i)) = self.bitmaps.iter().find(|(b, _)| all[b.clone()] == all[start..]) {
            let i = *i;
            self.res.0.truncate(start);
            return Ok(i);
        }
        let end = all.len();
        let i = self.next_image();
        self.bitmaps.push((start..end, i));
        Ok(i)
    }

    /// The font, by its file when it's one on this computer, else (a PDF's own) with its bytes. None when it can't be had.
    fn font(&mut self, face: &IDWriteFontFace) -> Option<u32> {
        if self.outlines {
            return None;
        }
        if let Some((_, i)) = self.fonts.iter().find(|(o, _)| o == face) {
            return *i;
        }
        let mut w = W::default();
        w.u8(FONT);
        let known = match font_file(face) {
            Some(FontFile::Path(path)) => {
                w.u8(0);
                w.u32(path.len() as u32);
                for u in path {
                    w.u16(u);
                }
                true
            }
            Some(FontFile::Bytes(bytes)) => {
                w.u8(1);
                w.i32(unsafe { face.GetType() }.0);
                w.u32(bytes.len() as u32);
                w.0.extend_from_slice(&bytes);
                true
            }
            None => false,
        };
        let sent = known.then(|| {
            unsafe {
                w.u32(face.GetIndex());
                w.i32(face.GetSimulations().0);
                let axes = face.cast::<IDWriteFontFace5>().ok().filter(|f| f.HasVariations().as_bool()).and_then(|f| {
                    let mut v = vec![DWRITE_FONT_AXIS_VALUE::default(); f.GetFontAxisValueCount() as usize];
                    f.GetFontAxisValues(&mut v).ok().map(|()| v)
                });
                let axes = axes.unwrap_or_default();
                w.u32(axes.len() as u32);
                for a in axes {
                    w.u32(a.axisTag.0);
                    w.f32(a.value);
                }
            }
            once(&mut self.sent_fonts, &mut self.res, w)
        });
        self.fonts.push((face.clone(), sent));
        sent
    }

    fn geometry(&mut self, g: &ID2D1Geometry, world: Option<&Matrix3x2>) -> WinResult<()> {
        let parts = Rc::new(RefCell::new(W::default()));
        let sink: ID2D1SimplifiedGeometrySink = Figures { w: parts.clone() }.into();
        unsafe { g.Simplify(D2D1_GEOMETRY_SIMPLIFICATION_OPTION_CUBICS_AND_LINES, world.map(|m| m as *const _), 0.01, &sink)? };
        self.w.0.append(&mut parts.borrow_mut().0);
        self.w.u8(END);
        Ok(())
    }
}

/// Entry `w`'s number among `sent`, sending it the first time.
fn once(sent: &mut HashMap<Vec<u8>, u32>, out: &mut W, w: W) -> u32 {
    if let Some(&i) = sent.get(&w.0) {
        return i;
    }
    out.0.extend_from_slice(&w.0);
    let i = sent.len() as u32;
    sent.insert(w.0, i);
    i
}

enum FontFile {
    Path(Vec<u16>),
    Bytes(Vec<u8>),
}

/// The font's file (None when it's in several, or can't be read).
fn font_file(face: &IDWriteFontFace) -> Option<FontFile> {
    unsafe {
        let mut n = 0u32;
        face.GetFiles(&mut n, None).ok()?;
        if n != 1 {
            return None;
        }
        let mut file: Option<IDWriteFontFile> = None;
        face.GetFiles(&mut n, Some(&mut file)).ok()?;
        let file = file?;
        let loader = file.GetLoader().ok()?;
        let (mut key, mut size) = (std::ptr::null_mut(), 0u32);
        file.GetReferenceKey(&mut key, &mut size).ok()?;
        if let Ok(local) = loader.cast::<IDWriteLocalFontFileLoader>() {
            let len = local.GetFilePathLengthFromKey(key, size).ok()?;
            let mut path = vec![0u16; len as usize + 1];
            local.GetFilePathFromKey(key, size, &mut path).ok()?;
            path.truncate(len as usize);
            return Some(FontFile::Path(path));
        }
        let stream = loader.CreateStreamFromKey(key, size).ok()?;
        let len = stream.GetFileSize().ok()?;
        if len == 0 || len > 256 << 20 {
            return None;
        }
        let (mut start, mut held) = (std::ptr::null_mut(), std::ptr::null_mut());
        stream.ReadFileFragment(&mut start, 0, len, &mut held).ok()?;
        let bytes = std::slice::from_raw_parts(start as *const u8, len as usize).to_vec();
        stream.ReleaseFileFragment(held);
        Some(FontFile::Bytes(bytes))
    }
}

/// Takes a geometry's figures.
#[implement(ID2D1SimplifiedGeometrySink)]
struct Figures {
    w: Rc<RefCell<W>>,
}

impl ID2D1SimplifiedGeometrySink_Impl for Figures_Impl {
    fn SetFillMode(&self, mode: D2D1_FILL_MODE) {
        // (Before any figure: FLAGS and this are told apart by the high bit.)
        let mut w = self.w.borrow_mut();
        w.u8(FLAGS);
        w.u32(0x8000_0000 | mode.0 as u32);
    }

    fn SetSegmentFlags(&self, flags: D2D1_PATH_SEGMENT) {
        let mut w = self.w.borrow_mut();
        w.u8(FLAGS);
        w.u32(flags.0 as u32);
    }

    fn BeginFigure(&self, start: &Vector2, begin: D2D1_FIGURE_BEGIN) {
        let mut w = self.w.borrow_mut();
        w.u8(FIGURE);
        point(&mut w, start);
        w.i32(begin.0);
    }

    fn AddLines(&self, points: *const Vector2, n: u32) {
        let mut w = self.w.borrow_mut();
        w.u8(LINES);
        w.u32(n);
        for i in 0..n as usize {
            point(&mut w, unsafe { &*points.add(i) });
        }
    }

    fn AddBeziers(&self, curves: *const D2D1_BEZIER_SEGMENT, n: u32) {
        let mut w = self.w.borrow_mut();
        w.u8(CURVES);
        w.u32(n);
        for i in 0..n as usize {
            let c = unsafe { &*curves.add(i) };
            for p in [&c.point1, &c.point2, &c.point3] {
                point(&mut w, p);
            }
        }
    }

    fn EndFigure(&self, end: D2D1_FIGURE_END) {
        let mut w = self.w.borrow_mut();
        w.u8(END_FIGURE);
        w.i32(end.0);
    }

    fn Close(&self) -> WinResult<()> {
        Ok(())
    }
}

/// Takes a command list's calls. (Every version of it: Direct2D draws something plainer, or nothing, for a sink that
/// hasn't got the call: a blend as if it were none.)
#[implement(ID2D1CommandSink5)]
struct Sink {
    out: Rc<RefCell<Out>>,
}

impl ID2D1CommandSink_Impl for Sink_Impl {
    fn BeginDraw(&self) -> WinResult<()> {
        Ok(())
    }

    fn EndDraw(&self) -> WinResult<()> {
        Ok(())
    }

    fn SetAntialiasMode(&self, mode: D2D1_ANTIALIAS_MODE) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(ANTIALIAS);
        w.i32(mode.0);
        Ok(())
    }

    fn SetTags(&self, _a: u64, _b: u64) -> WinResult<()> {
        Ok(())
    }

    fn SetTextAntialiasMode(&self, mode: D2D1_TEXT_ANTIALIAS_MODE) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(TEXT_ANTIALIAS);
        w.i32(mode.0);
        Ok(())
    }

    fn SetTextRenderingParams(&self, _params: Ref<IDWriteRenderingParams>) -> WinResult<()> {
        Ok(()) // the drawing never sets any: Looker's own device has the same defaults
    }

    fn SetTransform(&self, m: *const Matrix3x2) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(TRANSFORM);
        matrix(w, unsafe { &*m });
        Ok(())
    }

    fn SetPrimitiveBlend(&self, blend: D2D1_PRIMITIVE_BLEND) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(BLEND);
        w.i32(blend.0);
        Ok(())
    }

    fn SetUnitMode(&self, mode: D2D1_UNIT_MODE) -> WinResult<()> {
        if mode == D2D1_UNIT_MODE_DIPS { Ok(()) } else { Err(unsupported("SetUnitMode")) }
    }

    fn Clear(&self, c: *const D2D1_COLOR_F) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(CLEAR);
        colour(w, &unsafe { c.as_ref() }.copied().unwrap_or_default());
        Ok(())
    }

    fn DrawGlyphRun(&self, origin: &Vector2, run: *const DWRITE_GLYPH_RUN, description: *const DWRITE_GLYPH_RUN_DESCRIPTION, brush: Ref<ID2D1Brush>, measuring: DWRITE_MEASURING_MODE) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let b = o.brush(brush.ok()?)?;
        unsafe {
            let run = &*run;
            let Some(face) = run.fontFace.as_ref() else { return Ok(()) };
            let n = run.glyphCount as usize;
            if n == 0 || run.glyphIndices.is_null() {
                return Ok(());
            }
            let Some(font) = o.font(face) else {
                // Its shape, then: filled where the glyphs would be.
                let factory = o.dc.GetFactory()?;
                let path = factory.CreatePathGeometry()?;
                let sink = path.Open()?;
                let advances = (!run.glyphAdvances.is_null()).then_some(run.glyphAdvances);
                let offsets = (!run.glyphOffsets.is_null()).then_some(run.glyphOffsets);
                face.GetGlyphRunOutline(run.fontEmSize, run.glyphIndices, advances, offsets, run.glyphCount, run.isSideways.as_bool(), run.bidiLevel & 1 == 1, &sink)?;
                sink.Close()?;
                o.w.u8(FILL);
                o.w.u32(b);
                o.w.u32(NONE);
                return o.geometry(&path.cast()?, Some(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: origin.X, M32: origin.Y }));
            };
            let w = &mut o.w;
            w.u8(GLYPHS);
            w.u32(font);
            w.u32(b);
            point(w, origin);
            w.i32(measuring.0);
            w.f32(run.fontEmSize);
            w.u8(run.isSideways.as_bool() as u8);
            w.u32(run.bidiLevel);
            w.u32(n as u32);
            for i in 0..n {
                w.u16(*run.glyphIndices.add(i));
            }
            w.u8(!run.glyphAdvances.is_null() as u8);
            if !run.glyphAdvances.is_null() {
                for i in 0..n {
                    w.f32(*run.glyphAdvances.add(i));
                }
            }
            w.u8(!run.glyphOffsets.is_null() as u8);
            if !run.glyphOffsets.is_null() {
                for i in 0..n {
                    let g = &*run.glyphOffsets.add(i);
                    w.f32(g.advanceOffset);
                    w.f32(g.ascenderOffset);
                }
            }
            // The characters it stands for, for copying and finding in a printed PDF.
            match description.as_ref().filter(|d| !d.string.is_null() && !d.clusterMap.is_null()) {
                Some(d) => {
                    w.u8(1);
                    w.str(&if d.localeName.is_null() { String::new() } else { d.localeName.to_string().unwrap_or_default() });
                    w.u32(d.textPosition);
                    w.u32(d.stringLength);
                    for i in 0..d.stringLength as usize {
                        w.u16(*d.string.0.add(i));
                        w.u16(*d.clusterMap.add(i));
                    }
                }
                None => w.u8(0),
            }
        }
        Ok(())
    }

    fn DrawLine(&self, a: &Vector2, b: &Vector2, brush: Ref<ID2D1Brush>, width: f32, style: Ref<ID2D1StrokeStyle>) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let (br, st) = (o.brush(brush.ok()?)?, o.style(style.as_ref())?);
        o.w.u8(LINE);
        o.w.u32(br);
        o.w.u32(st);
        o.w.f32(width);
        point(&mut o.w, a);
        point(&mut o.w, b);
        Ok(())
    }

    fn DrawGeometry(&self, g: Ref<ID2D1Geometry>, brush: Ref<ID2D1Brush>, width: f32, style: Ref<ID2D1StrokeStyle>) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let (br, st) = (o.brush(brush.ok()?)?, o.style(style.as_ref())?);
        o.w.u8(STROKE);
        o.w.u32(br);
        o.w.u32(st);
        o.w.f32(width);
        o.geometry(g.ok()?, None)
    }

    fn DrawRectangle(&self, r: *const D2D_RECT_F, brush: Ref<ID2D1Brush>, width: f32, style: Ref<ID2D1StrokeStyle>) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let (br, st) = (o.brush(brush.ok()?)?, o.style(style.as_ref())?);
        o.w.u8(STROKE_RECT);
        o.w.u32(br);
        o.w.u32(st);
        o.w.f32(width);
        rect(&mut o.w, unsafe { &*r });
        Ok(())
    }

    fn DrawBitmap(&self, bitmap: Ref<ID2D1Bitmap>, dest: *const D2D_RECT_F, opacity: f32, mode: D2D1_INTERPOLATION_MODE, source: *const D2D_RECT_F, perspective: *const Matrix4x4) -> WinResult<()> {
        if !perspective.is_null() {
            return Err(unsupported("DrawBitmap"));
        }
        let o = &mut *self.out.borrow_mut();
        let b = o.bitmap(bitmap.ok()?)?;
        o.w.u8(DRAW_BITMAP);
        o.w.u32(b);
        o.w.f32(opacity);
        o.w.i32(mode.0);
        opt_rect(&mut o.w, dest);
        opt_rect(&mut o.w, source);
        Ok(())
    }

    /// An emoji (its picture, a bitmap), or a list or an effect of the PDF renderer's.
    fn DrawImage(&self, image: Ref<ID2D1Image>, offset: *const Vector2, part: *const D2D_RECT_F, mode: D2D1_INTERPOLATION_MODE, composite: D2D1_COMPOSITE_MODE) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let i = o.image(image.ok()?)?;
        o.w.u8(DRAW_IMAGE);
        o.w.u32(i);
        o.w.i32(mode.0);
        o.w.i32(composite.0);
        point(&mut o.w, &unsafe { offset.as_ref() }.copied().unwrap_or_default());
        opt_rect(&mut o.w, part);
        Ok(())
    }

    fn DrawGdiMetafile(&self, _file: Ref<ID2D1GdiMetafile>, _offset: *const Vector2) -> WinResult<()> {
        Err(unsupported("DrawGdiMetafile"))
    }

    fn FillMesh(&self, _mesh: Ref<ID2D1Mesh>, _brush: Ref<ID2D1Brush>) -> WinResult<()> {
        Err(unsupported("FillMesh"))
    }

    fn FillOpacityMask(&self, mask: Ref<ID2D1Bitmap>, brush: Ref<ID2D1Brush>, dest: *const D2D_RECT_F, source: *const D2D_RECT_F) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let (m, b) = (o.bitmap(mask.ok()?)?, o.brush(brush.ok()?)?);
        o.w.u8(FILL_MASK);
        o.w.u32(m);
        o.w.u32(b);
        opt_rect(&mut o.w, dest);
        opt_rect(&mut o.w, source);
        Ok(())
    }

    fn FillGeometry(&self, g: Ref<ID2D1Geometry>, brush: Ref<ID2D1Brush>, opacity: Ref<ID2D1Brush>) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let (b, faded) = (o.brush(brush.ok()?)?, o.opt_brush(opacity.as_ref())?);
        o.w.u8(FILL);
        o.w.u32(b);
        o.w.u32(faded);
        o.geometry(g.ok()?, None)
    }

    fn FillRectangle(&self, r: *const D2D_RECT_F, brush: Ref<ID2D1Brush>) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let b = o.brush(brush.ok()?)?;
        o.w.u8(FILL_RECT);
        o.w.u32(b);
        rect(&mut o.w, unsafe { &*r });
        Ok(())
    }

    fn PushAxisAlignedClip(&self, r: *const D2D_RECT_F, mode: D2D1_ANTIALIAS_MODE) -> WinResult<()> {
        let w = &mut self.out.borrow_mut().w;
        w.u8(PUSH_CLIP);
        rect(w, unsafe { &*r });
        w.i32(mode.0);
        Ok(())
    }

    fn PushLayer(&self, params: *const D2D1_LAYER_PARAMETERS1, _layer: Ref<ID2D1Layer>) -> WinResult<()> {
        let p = unsafe { &*params };
        let o = &mut *self.out.borrow_mut();
        let b = o.opt_brush(p.opacityBrush.as_ref())?;
        o.w.u8(PUSH_LAYER);
        o.w.u32(b);
        rect(&mut o.w, &p.contentBounds);
        o.w.i32(p.maskAntialiasMode.0);
        matrix(&mut o.w, &p.maskTransform);
        o.w.f32(p.opacity);
        o.w.i32(p.layerOptions.0);
        match p.geometricMask.as_ref() {
            Some(g) => {
                o.w.u8(1);
                o.geometry(g, None)
            }
            None => {
                o.w.u8(0);
                Ok(())
            }
        }
    }

    fn PopAxisAlignedClip(&self) -> WinResult<()> {
        self.out.borrow_mut().w.u8(POP_CLIP);
        Ok(())
    }

    fn PopLayer(&self) -> WinResult<()> {
        self.out.borrow_mut().w.u8(POP_LAYER);
        Ok(())
    }
}

impl ID2D1CommandSink1_Impl for Sink_Impl {
    fn SetPrimitiveBlend1(&self, blend: D2D1_PRIMITIVE_BLEND) -> WinResult<()> {
        self.SetPrimitiveBlend(blend)
    }
}

impl ID2D1CommandSink2_Impl for Sink_Impl {
    fn DrawInk(&self, _ink: Ref<ID2D1Ink>, _brush: Ref<ID2D1Brush>, _style: Ref<ID2D1InkStyle>) -> WinResult<()> {
        Err(unsupported("DrawInk"))
    }

    fn DrawGradientMesh(&self, mesh: Ref<ID2D1GradientMesh>) -> WinResult<()> {
        let mesh = mesh.ok()?;
        unsafe {
            let mut patches = vec![D2D1_GRADIENT_MESH_PATCH::default(); mesh.GetPatchCount() as usize];
            if patches.is_empty() {
                return Ok(());
            }
            mesh.GetPatches(0, &mut patches)?;
            let w = &mut self.out.borrow_mut().w;
            w.u8(GRADIENT_MESH);
            w.u32(patches.len() as u32);
            // (Numbers only, no padding.)
            w.0.extend_from_slice(std::slice::from_raw_parts(patches.as_ptr() as *const u8, size_of_val(&patches[..])));
        }
        Ok(())
    }

    fn DrawGdiMetafile(&self, _file: Ref<ID2D1GdiMetafile>, _dest: *const D2D_RECT_F, _source: *const D2D_RECT_F) -> WinResult<()> {
        Err(unsupported("DrawGdiMetafile"))
    }
}

impl ID2D1CommandSink3_Impl for Sink_Impl {
    fn DrawSpriteBatch(&self, _sprites: Ref<ID2D1SpriteBatch>, _start: u32, _count: u32, _bitmap: Ref<ID2D1Bitmap>, _mode: D2D1_BITMAP_INTERPOLATION_MODE, _options: D2D1_SPRITE_OPTIONS) -> WinResult<()> {
        Err(unsupported("DrawSpriteBatch"))
    }
}

impl ID2D1CommandSink4_Impl for Sink_Impl {
    fn SetPrimitiveBlend2(&self, blend: D2D1_PRIMITIVE_BLEND) -> WinResult<()> {
        self.SetPrimitiveBlend(blend)
    }
}

impl ID2D1CommandSink5_Impl for Sink_Impl {
    fn BlendImage(&self, image: Ref<ID2D1Image>, blend: D2D1_BLEND_MODE, offset: *const Vector2, part: *const D2D_RECT_F, mode: D2D1_INTERPOLATION_MODE) -> WinResult<()> {
        let o = &mut *self.out.borrow_mut();
        let i = o.image(image.ok()?)?;
        o.w.u8(BLEND_IMAGE);
        o.w.u32(i);
        o.w.i32(blend.0);
        o.w.i32(mode.0);
        point(&mut o.w, &unsafe { offset.as_ref() }.copied().unwrap_or_default());
        opt_rect(&mut o.w, part);
        Ok(())
    }
}

// --- Drawing it again ---------------------------------------------------------------------------------

fn r_point(r: &mut R) -> Option<Vector2> {
    Some(Vector2 { X: r.f32()?, Y: r.f32()? })
}

fn r_rect(r: &mut R) -> Option<D2D_RECT_F> {
    Some(D2D_RECT_F { left: r.f32()?, top: r.f32()?, right: r.f32()?, bottom: r.f32()? })
}

fn r_matrix(r: &mut R) -> Option<Matrix3x2> {
    Some(Matrix3x2 { M11: r.f32()?, M12: r.f32()?, M21: r.f32()?, M22: r.f32()?, M31: r.f32()?, M32: r.f32()? })
}

fn r_colour(r: &mut R) -> Option<D2D1_COLOR_F> {
    Some(D2D1_COLOR_F { r: r.f32()?, g: r.f32()?, b: r.f32()?, a: r.f32()? })
}

/// A count of things at least `each` bytes long: None when the rest couldn't hold them.
fn r_count(r: &mut R, each: usize) -> Option<usize> {
    let n = r.u32()? as usize;
    (n.checked_mul(each)? <= r.0.len()).then_some(n)
}

/// A document's own fonts, kept from page to page: each is made once, and a print job holds it once.
#[derive(Default)]
pub struct Fonts(Vec<(Vec<u8>, IDWriteFontFace)>);

/// Holds fonts made from bytes. (One for good: DirectWrite wants it registered for as long as any of them lives.)
fn font_loader(write: &IDWriteFactory6) -> WinResult<IDWriteInMemoryFontFileLoader> {
    struct Held(IDWriteInMemoryFontFileLoader);
    // SAFETY: DirectWrite's objects are free-threaded.
    unsafe impl Send for Held {}
    unsafe impl Sync for Held {}
    static HELD: std::sync::Mutex<Option<Held>> = std::sync::Mutex::new(None);
    let mut held = HELD.lock().unwrap();
    if let Some(h) = &*held {
        return Ok(h.0.clone());
    }
    unsafe {
        let loader = write.CreateInMemoryFontFileLoader()?;
        write.RegisterFontFileLoader(&loader)?;
        *held = Some(Held(loader.clone()));
        Ok(loader)
    }
}

/// Draws a `record`ed page into `dc` (between its BeginDraw and EndDraw). The transform and the modes are left as they
/// were.
pub fn replay(dc: &ID2D1DeviceContext, bytes: &[u8], fonts: &mut Fonts) -> Result<(), String> {
    unsafe {
        let mut before = Matrix3x2::identity();
        dc.GetTransform(&mut before);
        let modes = (dc.GetAntialiasMode(), dc.GetTextAntialiasMode(), dc.GetPrimitiveBlend());
        let mut p = Player { factory: dc.GetFactory().and_then(|f| f.cast()).map_err(err)?, write: None, own: fonts, fonts: Vec::new(), brushes: Vec::new(), images: Vec::new(), styles: Vec::new(), depth: 0 };
        let mut r = R(bytes);
        let done = match r.u64().and_then(|n| r.0.split_at_checked(n as usize)) {
            Some((needed, calls)) => p.run(dc, needed).and_then(|()| p.run(dc, calls)),
            None => Err(GARBLED.to_string()),
        };
        dc.SetTransform(&before);
        dc.SetAntialiasMode(modes.0);
        dc.SetTextAntialiasMode(modes.1);
        dc.SetPrimitiveBlend(modes.2);
        done
    }
}

const GARBLED: &str = "the page's drawing was garbled";

struct Player<'a> {
    factory: ID2D1Factory1,
    write: Option<IDWriteFactory6>,
    /// The document's own.
    own: &'a mut Fonts,
    fonts: Vec<IDWriteFontFace>,
    brushes: Vec<ID2D1Brush>,
    images: Vec<ID2D1Image>,
    styles: Vec<ID2D1StrokeStyle>,
    depth: u32,
}

impl Player<'_> {
    /// Every entry of `bytes`, drawn into `dc`.
    unsafe fn run(&mut self, dc: &ID2D1DeviceContext, bytes: &[u8]) -> Result<(), String> {
        let mut r = R(bytes);
        // The clips (false) and layers (true) pushed.
        let mut open = Vec::new();
        let mut done = Ok(());
        while !r.0.is_empty() {
            done = match unsafe { self.step(dc, &mut open, &mut r) } {
                Some(Ok(())) => continue,
                Some(Err(e)) => Err(err(e)),
                None => Err(GARBLED.to_string()),
            };
            break;
        }
        // (Whatever a broken one left open, else the whole print job fails.)
        for layer in open.drain(..).rev() {
            unsafe { if layer { dc.PopLayer() } else { dc.PopAxisAlignedClip() } }
        }
        done
    }

    /// One entry: None when it's garbled.
    unsafe fn step(&mut self, dc: &ID2D1DeviceContext, open: &mut Vec<bool>, r: &mut R) -> Option<WinResult<()>> {
        macro_rules! ok {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            };
        }
        unsafe {
            match r.u8()? {
                FONT => {
                    let whole = r.0;
                    let from_path = r.u8()? == 0;
                    let kind = if from_path { DWRITE_FONT_FACE_TYPE_UNKNOWN } else { DWRITE_FONT_FACE_TYPE(r.i32()?) };
                    let n = r_count(r, if from_path { 2 } else { 1 })?;
                    let path: Vec<u16> = if from_path { (0..n).map(|_| r.u16()).chain([Some(0)]).collect::<Option<_>>()? } else { Vec::new() };
                    let bytes = if from_path { &[][..] } else { r.0.get(..n)? };
                    r.0 = &r.0[bytes.len()..];
                    let (index, simulations) = (r.u32()?, DWRITE_FONT_SIMULATIONS(r.i32()?));
                    let n = r_count(r, 8)?;
                    let axes: Vec<DWRITE_FONT_AXIS_VALUE> = (0..n).map(|_| Some(DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG(r.u32()?), value: r.f32()? })).collect::<Option<_>>()?;
                    if self.write.is_none() {
                        self.write = Some(ok!(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)));
                    }
                    let write = self.write.as_ref()?;
                    let entry = &whole[..whole.len() - r.0.len()];
                    let face = if from_path {
                        let file = ok!(write.CreateFontFileReference(PCWSTR(path.as_ptr()), None));
                        ok!(write.CreateFontFaceReference(&file, index, simulations, &axes).and_then(|f| f.CreateFontFace()).and_then(|f| f.cast()))
                    } else if let Some((_, f)) = self.own.0.iter().find(|(b, _)| b == entry) {
                        f.clone()
                    } else {
                        let file = ok!(font_loader(write).and_then(|l| l.CreateInMemoryFontFileReference(write, bytes.as_ptr() as _, bytes.len() as u32, None)));
                        let f = ok!(write.CreateFontFace(kind, &[Some(file)], index, simulations));
                        self.own.0.push((entry.to_vec(), f.clone()));
                        f
                    };
                    self.fonts.push(face);
                }
                BRUSH => {
                    let rt: &ID2D1RenderTarget = dc;
                    let stops = |r: &mut R| -> Option<WinResult<ID2D1GradientStopCollection>> {
                        let (gamma, extend) = (D2D1_GAMMA(r.i32()?), D2D1_EXTEND_MODE(r.i32()?));
                        let n = r_count(r, 20)?;
                        let all: Vec<D2D1_GRADIENT_STOP> = (0..n).map(|_| Some(D2D1_GRADIENT_STOP { position: r.f32()?, color: r_colour(r)? })).collect::<Option<_>>()?;
                        Some(rt.CreateGradientStopCollection(&all, gamma, extend))
                    };
                    let b: ID2D1Brush = match r.u8()? {
                        0 => ok!(dc.CreateSolidColorBrush(&r_colour(r)?, None).and_then(|b| b.cast())),
                        1 => {
                            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: r_point(r)?, endPoint: r_point(r)? };
                            let s = ok!(stops(r)?);
                            ok!(dc.CreateLinearGradientBrush(&props, None, &s).and_then(|b| b.cast()))
                        }
                        2 => {
                            let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: r_point(r)?, gradientOriginOffset: r_point(r)?, radiusX: r.f32()?, radiusY: r.f32()? };
                            let s = ok!(stops(r)?);
                            ok!(dc.CreateRadialGradientBrush(&props, None, &s).and_then(|b| b.cast()))
                        }
                        3 => {
                            let image = match r.u32()? {
                                NONE => None,
                                i => Some(self.images.get(i as usize)?),
                            };
                            let props = D2D1_IMAGE_BRUSH_PROPERTIES { sourceRectangle: r_rect(r)?, extendModeX: D2D1_EXTEND_MODE(r.i32()?), extendModeY: D2D1_EXTEND_MODE(r.i32()?), interpolationMode: D2D1_INTERPOLATION_MODE(r.i32()?) };
                            ok!(dc.CreateImageBrush(image, &props, None).and_then(|b| b.cast()))
                        }
                        4 => {
                            let image = ok!(self.images.get(r.u32()? as usize)?.cast::<ID2D1Bitmap>());
                            let props = D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE(r.i32()?), extendModeY: D2D1_EXTEND_MODE(r.i32()?), interpolationMode: D2D1_INTERPOLATION_MODE(r.i32()?) };
                            ok!(dc.CreateBitmapBrush(&image, Some(&props), None).and_then(|b| b.cast()))
                        }
                        _ => return None,
                    };
                    b.SetOpacity(r.f32()?);
                    b.SetTransform(&r_matrix(r)?);
                    self.brushes.push(b);
                }
                BITMAP => {
                    let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT(r.i32()?), alphaMode: D2D1_ALPHA_MODE(r.i32()?) };
                    let each = pixel_size(format.format)?;
                    let (width, height, dx, dy) = (r.u32()?, r.u32()?, r.f32()?, r.f32()?);
                    let len = (width as usize).checked_mul(each)?.checked_mul(height as usize)?;
                    let px = r.0.get(..len)?;
                    let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: dx, dpiY: dy, ..Default::default() };
                    let b = ok!(dc.CreateBitmap(D2D_SIZE_U { width, height }, Some(px.as_ptr() as _), width * each as u32, &props));
                    self.images.push(ok!(b.cast()));
                    r.0 = &r.0[len..];
                }
                LIST => {
                    let n = r_count(r, 1)?;
                    let (calls, rest) = r.0.split_at(n);
                    r.0 = rest;
                    if self.depth >= DEEPEST {
                        return None;
                    }
                    // (On a context of its own: `dc` may have clips open.)
                    let on = ok!(dc.GetDevice().and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)));
                    let list = ok!(on.CreateCommandList());
                    on.SetTarget(&list);
                    on.BeginDraw();
                    self.depth += 1;
                    let drawn = self.run(&on, calls);
                    self.depth -= 1;
                    let ended = on.EndDraw(None, None);
                    on.SetTarget(None);
                    if let Err(e) = drawn {
                        return Some(Err(windows::core::Error::new(E_FAIL, e)));
                    }
                    ok!(ended);
                    ok!(list.Close());
                    self.images.push(ok!(list.cast()));
                }
                EFFECT => {
                    let (id, rest) = r.0.split_at_checked(16)?;
                    let id: GUID = std::ptr::read_unaligned(id.as_ptr() as _);
                    r.0 = rest;
                    let e = ok!(dc.CreateEffect(&id));
                    for _ in 0..r_count(r, 12)? {
                        let (i, kind) = (r.u32()?, D2D1_PROPERTY_TYPE(r.i32()?));
                        if kind == D2D1_PROPERTY_TYPE_IUNKNOWN || kind == D2D1_PROPERTY_TYPE_COLOR_CONTEXT {
                            return None; // (a pointer)
                        }
                        let n = r_count(r, 1)?;
                        let (v, rest) = r.0.split_at(n);
                        r.0 = rest;
                        // Only what isn't so already: some can't be set.
                        let mut now = vec![0u8; e.GetValueSize(i) as usize];
                        let same = now.len() == v.len() && (v.is_empty() || e.GetValue(i, kind, &mut now).is_ok() && now == v);
                        if !same {
                            ok!(e.SetValue(i, kind, v));
                        }
                    }
                    let n = r_count(r, 4)?;
                    if n != e.GetInputCount() as usize {
                        ok!(e.SetInputCount(n as u32));
                    }
                    for i in 0..n {
                        match r.u32()? {
                            NONE => {}
                            input => e.SetInput(i as u32, self.images.get(input as usize)?, true),
                        }
                    }
                    self.images.push(ok!(e.GetOutput()));
                }
                STYLE => {
                    let mut props = D2D1_STROKE_STYLE_PROPERTIES1 {
                        startCap: D2D1_CAP_STYLE(r.i32()?),
                        endCap: D2D1_CAP_STYLE(r.i32()?),
                        dashCap: D2D1_CAP_STYLE(r.i32()?),
                        lineJoin: D2D1_LINE_JOIN(r.i32()?),
                        dashStyle: D2D1_DASH_STYLE(r.i32()?),
                        miterLimit: r.f32()?,
                        dashOffset: r.f32()?,
                        ..Default::default()
                    };
                    let n = r_count(r, 4)?;
                    let dashes: Vec<f32> = (0..n).map(|_| r.f32()).collect::<Option<_>>()?;
                    props.transformType = D2D1_STROKE_TRANSFORM_TYPE(r.i32()?);
                    self.styles.push(ok!(self.factory.CreateStrokeStyle(&props, (!dashes.is_empty()).then_some(&dashes[..])).and_then(|s| s.cast())));
                }
                TRANSFORM => dc.SetTransform(&r_matrix(r)?),
                ANTIALIAS => dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE(r.i32()?)),
                TEXT_ANTIALIAS => dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE(r.i32()?)),
                BLEND => dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND(r.i32()?)),
                CLEAR => dc.Clear(Some(&r_colour(r)?)),
                GLYPHS => return self.glyphs(dc, r),
                LINE => {
                    let (b, s, width) = (self.brush(r)?, self.style(r)?, r.f32()?);
                    dc.DrawLine(r_point(r)?, r_point(r)?, &b, width, s.as_ref());
                }
                STROKE => {
                    let (b, s, width) = (self.brush(r)?, self.style(r)?, r.f32()?);
                    let g = ok!(self.geometry(r)?);
                    dc.DrawGeometry(&g, &b, width, s.as_ref());
                }
                STROKE_RECT => {
                    let (b, s, width) = (self.brush(r)?, self.style(r)?, r.f32()?);
                    dc.DrawRectangle(&r_rect(r)?, &b, width, s.as_ref());
                }
                DRAW_BITMAP => {
                    let b = &ok!(self.images.get(r.u32()? as usize)?.cast::<ID2D1Bitmap>());
                    let (opacity, mode) = (r.f32()?, D2D1_INTERPOLATION_MODE(r.i32()?));
                    let dest = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    let source = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    dc.DrawBitmap(b, dest.as_ref().map(|d| d as *const _), opacity, mode, source.as_ref().map(|s| s as *const _), None);
                }
                DRAW_IMAGE => {
                    let b = self.images.get(r.u32()? as usize)?;
                    let (mode, composite, offset) = (D2D1_INTERPOLATION_MODE(r.i32()?), D2D1_COMPOSITE_MODE(r.i32()?), r_point(r)?);
                    let part = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    dc.DrawImage(b, Some(&offset), part.as_ref().map(|p| p as *const _), mode, composite);
                }
                BLEND_IMAGE => {
                    let i = self.images.get(r.u32()? as usize)?;
                    let (blend, mode, offset) = (D2D1_BLEND_MODE(r.i32()?), D2D1_INTERPOLATION_MODE(r.i32()?), r_point(r)?);
                    let part = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    ok!(dc.cast::<ID2D1DeviceContext6>()).BlendImage(i, blend, Some(&offset), part.as_ref().map(|p| p as *const _), mode);
                }
                GRADIENT_MESH => {
                    const EACH: usize = size_of::<D2D1_GRADIENT_MESH_PATCH>();
                    let n = r_count(r, EACH)?;
                    let (bytes, rest) = r.0.split_at(n * EACH);
                    r.0 = rest;
                    let patches: Vec<D2D1_GRADIENT_MESH_PATCH> = bytes.chunks_exact(EACH).map(|b| std::ptr::read_unaligned(b.as_ptr() as _)).collect();
                    let on = ok!(dc.cast::<ID2D1DeviceContext2>());
                    let mesh = ok!(on.CreateGradientMesh(&patches));
                    on.DrawGradientMesh(&mesh);
                }
                FILL => {
                    let (b, faded) = (self.brush(r)?, self.opt_brush(r)?);
                    let g = ok!(self.geometry(r)?);
                    dc.FillGeometry(&g, &b, faded.as_ref());
                }
                FILL_MASK => {
                    let mask = &ok!(self.images.get(r.u32()? as usize)?.cast::<ID2D1Bitmap>());
                    let b = self.brush(r)?;
                    let dest = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    let source = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    dc.FillOpacityMask(mask, &b, dest.as_ref().map(|d| d as *const _), source.as_ref().map(|s| s as *const _));
                }
                FILL_RECT => {
                    let b = self.brush(r)?;
                    dc.FillRectangle(&r_rect(r)?, &b);
                }
                PUSH_CLIP => {
                    let (rc, mode) = (r_rect(r)?, D2D1_ANTIALIAS_MODE(r.i32()?));
                    dc.PushAxisAlignedClip(&rc, mode);
                    open.push(false);
                }
                POP_CLIP => {
                    if open.pop()? {
                        open.push(true);
                        return None;
                    }
                    dc.PopAxisAlignedClip();
                }
                PUSH_LAYER => {
                    let brush = self.opt_brush(r)?;
                    let (bounds, mask_mode, mask, opacity, options) = (r_rect(r)?, D2D1_ANTIALIAS_MODE(r.i32()?), r_matrix(r)?, r.f32()?, D2D1_LAYER_OPTIONS1(r.i32()?));
                    let shape = if r.u8()? != 0 { Some(ok!(self.geometry(r)?)) } else { None };
                    let params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: bounds,
                        geometricMask: std::mem::ManuallyDrop::new(shape),
                        maskAntialiasMode: mask_mode,
                        maskTransform: mask,
                        opacity,
                        opacityBrush: std::mem::ManuallyDrop::new(brush),
                        layerOptions: options,
                    };
                    dc.PushLayer(&params, None);
                    drop((std::mem::ManuallyDrop::into_inner(params.geometricMask), std::mem::ManuallyDrop::into_inner(params.opacityBrush)));
                    open.push(true);
                }
                POP_LAYER => {
                    if !open.pop()? {
                        open.push(false);
                        return None;
                    }
                    dc.PopLayer();
                }
                _ => return None,
            }
        }
        Some(Ok(()))
    }

    fn brush(&self, r: &mut R) -> Option<ID2D1Brush> {
        self.brushes.get(r.u32()? as usize).cloned()
    }

    fn opt_brush(&self, r: &mut R) -> Option<Option<ID2D1Brush>> {
        match r.u32()? {
            NONE => Some(None),
            i => Some(Some(self.brushes.get(i as usize)?.clone())),
        }
    }

    fn style(&self, r: &mut R) -> Option<Option<ID2D1StrokeStyle>> {
        match r.u32()? {
            NONE => Some(None),
            i => Some(Some(self.styles.get(i as usize)?.clone())),
        }
    }

    unsafe fn geometry(&self, r: &mut R) -> Option<WinResult<ID2D1Geometry>> {
        unsafe {
            let made = self.factory.CreatePathGeometry().and_then(|g| Ok((g.Open()?, g)));
            let (sink, geo) = match made {
                Ok(m) => m,
                Err(e) => return Some(Err(e)),
            };
            loop {
                match r.u8()? {
                    END => break,
                    FLAGS => match r.u32()? {
                        v if v & 0x8000_0000 != 0 => sink.SetFillMode(D2D1_FILL_MODE((v & 0x7FFF_FFFF) as i32)),
                        v => sink.SetSegmentFlags(D2D1_PATH_SEGMENT(v as i32)),
                    },
                    FIGURE => sink.BeginFigure(r_point(r)?, D2D1_FIGURE_BEGIN(r.i32()?)),
                    LINES => {
                        let n = r_count(r, 8)?;
                        let all: Vec<Vector2> = (0..n).map(|_| r_point(r)).collect::<Option<_>>()?;
                        sink.AddLines(&all);
                    }
                    CURVES => {
                        let n = r_count(r, 24)?;
                        let all: Vec<D2D1_BEZIER_SEGMENT> = (0..n).map(|_| Some(D2D1_BEZIER_SEGMENT { point1: r_point(r)?, point2: r_point(r)?, point3: r_point(r)? })).collect::<Option<_>>()?;
                        sink.AddBeziers(&all);
                    }
                    END_FIGURE => sink.EndFigure(D2D1_FIGURE_END(r.i32()?)),
                    _ => return None,
                }
            }
            Some(sink.Close().and_then(|()| geo.cast()))
        }
    }

    unsafe fn glyphs(&self, dc: &ID2D1DeviceContext, r: &mut R) -> Option<WinResult<()>> {
        let face = self.fonts.get(r.u32()? as usize)?;
        let brush = self.brush(r)?;
        let (origin, measuring) = (r_point(r)?, DWRITE_MEASURING_MODE(r.i32()?));
        let (size, sideways, bidi) = (r.f32()?, r.u8()? != 0, r.u32()?);
        let n = r_count(r, 2)?;
        let indices: Vec<u16> = (0..n).map(|_| r.u16()).collect::<Option<_>>()?;
        if unsafe { face.GetGlyphCount() } as usize <= indices.iter().copied().max().unwrap_or(0) as usize {
            return Some(Err(E_FAIL.into())); // the font changed since
        }
        let advances: Option<Vec<f32>> = if r.u8()? != 0 { Some((0..n).map(|_| r.f32()).collect::<Option<_>>()?) } else { None };
        let offsets: Option<Vec<DWRITE_GLYPH_OFFSET>> = if r.u8()? != 0 { Some((0..n).map(|_| Some(DWRITE_GLYPH_OFFSET { advanceOffset: r.f32()?, ascenderOffset: r.f32()? })).collect::<Option<_>>()?) } else { None };
        let run = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(face.clone())),
            fontEmSize: size,
            glyphCount: n as u32,
            glyphIndices: indices.as_ptr(),
            glyphAdvances: advances.as_ref().map_or(std::ptr::null(), |a| a.as_ptr()),
            glyphOffsets: offsets.as_ref().map_or(std::ptr::null(), |o| o.as_ptr()),
            isSideways: sideways.into(),
            bidiLevel: bidi,
        };
        let drawn = (|| {
            let (mut locale, mut text, mut clusters, mut at) = (HSTRING::new(), Vec::new(), Vec::new(), 0);
            let described = r.u8()? != 0;
            if described {
                locale = HSTRING::from(r.str()?);
                at = r.u32()?;
                for _ in 0..r_count(r, 4)? {
                    text.push(r.u16()?);
                    clusters.push(r.u16()?);
                }
                if clusters.iter().any(|&c| c as usize >= n.max(1)) {
                    return None;
                }
            }
            let description = DWRITE_GLYPH_RUN_DESCRIPTION { localeName: PCWSTR(locale.as_ptr()), string: PCWSTR(text.as_ptr()), stringLength: text.len() as u32, clusterMap: clusters.as_ptr(), textPosition: at };
            unsafe { dc.DrawGlyphRun(origin, &run, described.then_some(&description as *const _), &brush, measuring) };
            Some(Ok(()))
        })();
        drop(std::mem::ManuallyDrop::into_inner(run.fontFace));
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Imaging::*;

    const W0: u32 = 420;
    const H0: u32 = 300;

    /// `draw` on a software bitmap: its pixels.
    fn pixels(f: &IWICImagingFactory, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>) -> Vec<u8> {
        unsafe {
            let bmp = f.CreateBitmap(W0, H0, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let dc: ID2D1DeviceContext = factory.CreateWicBitmapRenderTarget(&bmp, &props).unwrap().cast().unwrap();
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));
            draw(&dc).unwrap();
            dc.EndDraw(None, None).unwrap();
            let mut px = vec![0u8; (W0 * H0 * 4) as usize];
            bmp.CopyPixels(std::ptr::null(), W0 * 4, &mut px).unwrap();
            px
        }
    }

    /// Everything a page is drawn with: text (a variable font and an emoji among it), dashed lines, a gradient, a
    /// clipped picture and a turned frame.
    fn scene(dc: &ID2D1DeviceContext) -> Result<(), String> {
        unsafe {
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)?;
            let solid = |r, g, b| dc.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a: 1.0 }, None).map_err(err);
            let (ink, red) = (solid(0.1, 0.1, 0.2)?, solid(0.8, 0.1, 0.1)?);
            dc.SetTransform(&Matrix3x2::identity());
            for (i, (font, text)) in [("Times New Roman", "Office files, affine ligatures"), ("Bahnschrift", "Bahnschrift, a variable font"), ("Segoe UI", "Emoji \u{1F600} and \u{2764}\u{FE0F}"), ("Arial", "\u{5E9}\u{5DC}\u{5D5}\u{5DD} right to left")].iter().enumerate() {
                let fmt = write.CreateTextFormat(&HSTRING::from(*font), None, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_STRETCH_NORMAL, 20.0, &HSTRING::from("en-us")).map_err(err)?;
                let t: Vec<u16> = text.encode_utf16().collect();
                let l = write.CreateTextLayout(&t, &fmt, 400.0, 40.0).map_err(err)?;
                dc.DrawTextLayout(Vector2 { X: 10.0, Y: 8.0 + 30.0 * i as f32 }, &l, &ink, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            }
            let factory = dc.GetFactory().map_err(err)?;
            let dash = factory.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { dashCap: D2D1_CAP_STYLE_ROUND, dashStyle: D2D1_DASH_STYLE_DOT, miterLimit: 8.0, ..Default::default() }, None).map_err(err)?;
            dc.DrawLine(Vector2 { X: 10.0, Y: 140.0 }, Vector2 { X: 400.0, Y: 150.0 }, &red, 3.0, &dash);
            dc.DrawRectangle(&D2D_RECT_F { left: 10.0, top: 160.0, right: 90.0, bottom: 200.0 }, &ink, 1.5, None);
            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: 140.0, Y: 180.0 }, radiusX: 30.0, radiusY: 18.0 }, &red);
            let rt: &ID2D1RenderTarget = dc;
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: D2D1_COLOR_F { r: 0.0, g: 0.5, b: 1.0, a: 1.0 } }, D2D1_GRADIENT_STOP { position: 1.0, color: D2D1_COLOR_F { r: 1.0, g: 0.9, b: 0.0, a: 0.5 } }];
            let stops = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).map_err(err)?;
            let across = dc.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: Vector2 { X: 80.0, Y: 40.0 } }, None, &stops).map_err(err)?;
            let round = dc.CreateRadialGradientBrush(&D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: Vector2 { X: 40.0, Y: 20.0 }, gradientOriginOffset: Vector2::default(), radiusX: 50.0, radiusY: 30.0 }, None, &stops).map_err(err)?;
            // A star with a hole, turned.
            let star = factory.CreatePathGeometry().map_err(err)?;
            let s = star.Open().map_err(err)?;
            s.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
            s.BeginFigure(Vector2 { X: 0.0, Y: 0.0 }, D2D1_FIGURE_BEGIN_FILLED);
            s.AddLine(Vector2 { X: 80.0, Y: 0.0 });
            s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: Vector2 { X: 100.0, Y: 20.0 }, point2: Vector2 { X: 60.0, Y: 30.0 }, point3: Vector2 { X: 80.0, Y: 40.0 } });
            s.AddLine(Vector2 { X: 0.0, Y: 40.0 });
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
            s.BeginFigure(Vector2 { X: 20.0, Y: 10.0 }, D2D1_FIGURE_BEGIN_FILLED);
            s.AddLine(Vector2 { X: 50.0, Y: 10.0 });
            s.AddLine(Vector2 { X: 35.0, Y: 30.0 });
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
            s.Close().map_err(err)?;
            let star: ID2D1Geometry = star.cast().map_err(err)?;
            dc.SetTransform(&Matrix3x2 { M11: 0.95, M12: 0.2, M21: -0.2, M22: 0.95, M31: 200.0, M32: 160.0 });
            dc.FillGeometry(&star, &across, None);
            dc.DrawGeometry(&star, &ink, 1.0, None);
            // A picture kept to that shape.
            dc.SetTransform(&Matrix3x2 { M11: 1.5, M12: 0.0, M21: 0.0, M22: 1.5, M31: 20.0, M32: 215.0 });
            let px: Vec<u8> = (0..32 * 32u32).flat_map(|i| [(i % 32 * 8) as u8, (i / 32 * 8) as u8, 120, 255]).collect();
            let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, ..Default::default() };
            let picture = dc.CreateBitmap(D2D_SIZE_U { width: 32, height: 32 }, Some(px.as_ptr() as _), 32 * 4, &props).map_err(err)?;
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F { left: -1.0, top: -1.0, right: 100.0, bottom: 50.0 },
                geometricMask: std::mem::ManuallyDrop::new(Some(star.clone())),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            dc.PushLayer(&params, None);
            drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
            dc.DrawBitmap(&picture, Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: 80.0, bottom: 40.0 }), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&D2D_RECT_F { left: 4.0, top: 4.0, right: 30.0, bottom: 28.0 }), None);
            dc.PopLayer();
            dc.SetTransform(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 220.0, M32: 230.0 });
            dc.PushAxisAlignedClip(&D2D_RECT_F { left: 0.0, top: 0.0, right: 70.0, bottom: 35.0 }, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.FillRectangle(&D2D_RECT_F { left: 5.0, top: 5.0, right: 90.0, bottom: 60.0 }, &round);
            dc.PopAxisAlignedClip();
        }
        Ok(())
    }

    /// What Windows' PDF renderer adds to that: a tile and a fade as lists in brushes, a mask, a group of its own, a blend,
    /// a patch of colours, an effect on a list, and a hairline.
    fn nested(dc: &ID2D1DeviceContext) -> Result<(), String> {
        unsafe {
            let solid = |r, g, b| dc.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a: 1.0 }, None).map_err(err);
            let (ink, red) = (solid(0.1, 0.1, 0.2)?, solid(0.8, 0.1, 0.1)?);
            let area = |left, top, right, bottom| D2D_RECT_F { left, top, right, bottom };
            let at = |x, y| Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: x, M32: y };
            let list = |draw: &dyn Fn(&ID2D1DeviceContext) -> Result<(), String>| -> Result<ID2D1CommandList, String> {
                let on = dc.GetDevice().and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)).map_err(err)?;
                let l = on.CreateCommandList().map_err(err)?;
                on.SetTarget(&l);
                on.BeginDraw();
                draw(&on)?;
                on.EndDraw(None, None).map_err(err)?;
                on.SetTarget(None);
                l.Close().map_err(err)?;
                Ok(l)
            };
            let tile = list(&|on| {
                on.FillRectangle(&area(0.0, 0.0, 6.0, 6.0), &red);
                on.FillRectangle(&area(6.0, 6.0, 12.0, 12.0), &ink);
                Ok(())
            })?;
            let props = D2D1_IMAGE_BRUSH_PROPERTIES { sourceRectangle: area(0.0, 0.0, 12.0, 12.0), extendModeX: D2D1_EXTEND_MODE_WRAP, extendModeY: D2D1_EXTEND_MODE_WRAP, interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR };
            let tiled = dc.CreateImageBrush(&tile, &props, None).map_err(err)?;
            dc.FillRectangle(&area(10.0, 10.0, 110.0, 80.0), &tiled);
            let format = |format| D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, ..Default::default() };
            let grey: Vec<u8> = (0..32 * 32u32).map(|i| (i % 32 * 8) as u8).collect();
            let mask = dc.CreateBitmap(D2D_SIZE_U { width: 32, height: 32 }, Some(grey.as_ptr() as _), 32, &format(DXGI_FORMAT_A8_UNORM)).map_err(err)?;
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            dc.FillOpacityMask(&mask, &red, Some(&area(120.0, 10.0, 190.0, 80.0)), None);
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let px: Vec<u8> = (0..16 * 16u32).flat_map(|i| [(i % 16 * 16) as u8, (i / 16 * 16) as u8, 200, 255]).collect();
            let picture = dc.CreateBitmap(D2D_SIZE_U { width: 16, height: 16 }, Some(px.as_ptr() as _), 64, &format(DXGI_FORMAT_R8G8B8A8_UNORM)).map_err(err)?;
            let props = D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE_MIRROR, extendModeY: D2D1_EXTEND_MODE_WRAP, interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR };
            let papered = dc.CreateBitmapBrush(&picture, Some(&props), None).map_err(err)?;
            dc.FillRectangle(&area(200.0, 10.0, 290.0, 80.0), &papered);
            // Lists in a list, and one blended with what's under it.
            let group = list(&|on| {
                on.DrawImage(&tile, Some(&Vector2 { X: 4.0, Y: 4.0 }), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                on.FillRectangle(&area(20.0, 0.0, 70.0, 50.0), &papered);
                Ok(())
            })?;
            dc.PushAxisAlignedClip(&area(0.0, 100.0, 400.0, 190.0), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTransform(&at(10.0, 100.0));
            dc.DrawImage(&group, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.SetTransform(&at(100.0, 100.0));
            dc.FillRectangle(&area(0.0, 0.0, 50.0, 40.0), &red);
            dc.cast::<ID2D1DeviceContext6>().map_err(err)?.BlendImage(&group, D2D1_BLEND_MODE_MULTIPLY, None, None, D2D1_INTERPOLATION_MODE_LINEAR);
            dc.PopAxisAlignedClip();
            let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur).map_err(err)?;
            blur.SetInput(0, &group, true);
            blur.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &4f32.to_le_bytes()).map_err(err)?;
            dc.SetTransform(&at(200.0, 100.0));
            dc.DrawImage(&blur.GetOutput().map_err(err)?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            // A patch of colours, bent.
            let p = |x: f32, y: f32| Vector2 { X: 300.0 + x * 30.0, Y: 100.0 + y * 30.0 + (x * 2.0).sin() * 6.0 };
            let c = |r, g, b| D2D1_COLOR_F { r, g, b, a: 1.0 };
            let patch = D2D1_GRADIENT_MESH_PATCH {
                point00: p(0.0, 0.0), point01: p(1.0, 0.0), point02: p(2.0, 0.0), point03: p(3.0, 0.0),
                point10: p(0.0, 1.0), point11: p(1.0, 1.0), point12: p(2.0, 1.0), point13: p(3.0, 1.0),
                point20: p(0.0, 2.0), point21: p(1.0, 2.0), point22: p(2.0, 2.0), point23: p(3.0, 2.0),
                point30: p(0.0, 3.0), point31: p(1.0, 3.0), point32: p(2.0, 3.0), point33: p(3.0, 3.0),
                color00: c(1.0, 0.0, 0.0), color03: c(0.0, 1.0, 0.0), color30: c(1.0, 1.0, 0.0), color33: c(0.0, 0.0, 1.0),
                topEdgeMode: D2D1_PATCH_EDGE_MODE_ANTIALIASED, leftEdgeMode: D2D1_PATCH_EDGE_MODE_ANTIALIASED, bottomEdgeMode: D2D1_PATCH_EDGE_MODE_ANTIALIASED, rightEdgeMode: D2D1_PATCH_EDGE_MODE_ANTIALIASED,
            };
            dc.SetTransform(&Matrix3x2::identity());
            let on = dc.cast::<ID2D1DeviceContext2>().map_err(err)?;
            on.DrawGradientMesh(&on.CreateGradientMesh(&[patch]).map_err(err)?);
            // Faded by a list in a brush, as a soft mask is.
            let fade = list(&|on| {
                on.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                on.FillOpacityMask(&mask, &ink, Some(&area(10.0, 210.0, 110.0, 280.0)), None);
                Ok(())
            })?;
            let props = D2D1_IMAGE_BRUSH_PROPERTIES { sourceRectangle: area(0.0, 0.0, 420.0, 300.0), extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR };
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: area(0.0, 200.0, 420.0, 300.0),
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(Some(dc.CreateImageBrush(&fade, &props, None).and_then(|b| b.cast()).map_err(err)?)),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            dc.PushLayer(&params, None);
            drop(std::mem::ManuallyDrop::into_inner(params.opacityBrush));
            dc.FillRectangle(&area(0.0, 200.0, 200.0, 300.0), &tiled);
            dc.PopLayer();
            let hair: ID2D1Factory1 = dc.GetFactory().and_then(|f| f.cast()).map_err(err)?;
            let hair = hair.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES1 { miterLimit: 10.0, transformType: D2D1_STROKE_TRANSFORM_TYPE_HAIRLINE, ..Default::default() }, None).map_err(err)?;
            dc.SetTransform(&Matrix3x2 { M11: 8.0, M12: 0.0, M21: 0.0, M22: 8.0, M31: 0.0, M32: 0.0 });
            dc.DrawLine(Vector2 { X: 28.0, Y: 27.0 }, Vector2 { X: 50.0, Y: 34.0 }, &ink, 3.0, &hair);
            dc.SetTransform(&Matrix3x2::identity());
        }
        Ok(())
    }

    fn wic() -> IWICImagingFactory {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    /// How many pixels differ by more than `by` in any channel.
    fn differing(a: &[u8], b: &[u8], by: u8) -> usize {
        a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > by)).count()
    }

    #[test]
    fn a_recorded_drawing_draws_the_same() {
        same("page", scene);
    }

    #[test]
    fn lists_blends_masks_and_effects_draw_the_same() {
        same("nested", nested);
    }

    fn same(name: &str, scene: fn(&ID2D1DeviceContext) -> Result<(), String>) {
        let f = wic();
        let direct = pixels(&f, scene);
        let bytes = Recorder::new().unwrap().record(scene).unwrap();
        let again = pixels(&f, |dc| replay(dc, &bytes, &mut Fonts::default()));
        if let Ok(dir) = std::env::var("LOOKER_DRAWING_OUT") {
            for (n, px) in [("direct", &direct), ("again", &again)] {
                crate::imaging::wic::save_png(&f, &std::path::Path::new(&dir).join(format!("{name}-{n}.png")), W0, H0, px).unwrap();
            }
        }
        assert!(direct.chunks_exact(4).filter(|p| p[..3] != [255, 255, 255]).count() > 8000, "the scene is drawn");
        assert_eq!(differing(&direct, &again, 2), 0);
    }

    #[test]
    fn glyphs_of_a_font_without_a_file_go_as_shapes() {
        let f = wic();
        let text = |dc: &ID2D1DeviceContext| unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)?;
            let fmt = write.CreateTextFormat(&HSTRING::from("Arial"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 60.0, &HSTRING::from("en-us")).map_err(err)?;
            let t: Vec<u16> = "Shapes".encode_utf16().collect();
            let l = write.CreateTextLayout(&t, &fmt, 400.0, 100.0).map_err(err)?;
            let b = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, None).map_err(err)?;
            dc.DrawTextLayout(Vector2 { X: 20.0, Y: 30.0 }, &l, &b, D2D1_DRAW_TEXT_OPTIONS_NONE);
            Ok(())
        };
        let direct = pixels(&f, text);
        let bytes = Recorder::new().unwrap().record_as(text, true).unwrap();
        let again = pixels(&f, |dc| replay(dc, &bytes, &mut Fonts::default()));
        // Smoothed differently at the edges, but in the same place.
        let inked = direct.chunks_exact(4).filter(|p| p[0] < 128).count();
        assert!(inked > 1000);
        if let Ok(dir) = std::env::var("LOOKER_DRAWING_OUT") {
            for (n, px) in [("text", &direct), ("shapes", &again)] {
                crate::imaging::wic::save_png(&f, &std::path::Path::new(&dir).join(format!("{n}.png")), W0, H0, px).unwrap();
            }
        }
        let off = differing(&direct, &again, 160);
        assert!(off < inked / 20, "{off} of {inked} pixels");
    }

    #[test]
    fn a_broken_drawing_fails_without_harm() {
        let f = wic();
        for scene in [scene, nested] {
            let bytes = Recorder::new().unwrap().record(scene).unwrap();
            for cut in [1, bytes.len() / 3, bytes.len() / 2, bytes.len() - 60, bytes.len() - 2] {
                // (`pixels` checks that EndDraw still succeeds: nothing is left pushed.)
                pixels(&f, |dc| {
                    let _ = replay(dc, &bytes[..cut], &mut Fonts::default());
                    Ok(())
                });
            }
        }
        pixels(&f, |dc| {
            assert!(replay(dc, &[200, 1, 2], &mut Fonts::default()).is_err());
            Ok(())
        });
    }
}
