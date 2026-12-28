//! A page's drawing as bytes: recorded in one process and drawn again in another, still as vectors.
//!
//! Printing draws a Word document's or a presentation's page into a command list on the print device. The document is
//! read in a decode host (officehost.rs), so the host draws the page into a command list of its own and reads that back
//! call by call (`Recorder`: Direct2D streams a list to any `ID2D1CommandSink`), and Looker makes the same calls on its
//! own device (`replay`). Text crosses as glyph runs with their font's file and the characters behind them, so it prints
//! as text and stays searchable in a PDF.
//!
//! Only what `docx::draw_page` and `pptx::draw_page` use is carried. Anything else fails the recording.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, HMODULE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{HSTRING, Interface, PCWSTR, Ref, Result as WinResult, implement};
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

// A geometry's parts.
const FIGURE: u8 = 1;
const LINES: u8 = 2;
const CURVES: u8 = 3;
const FLAGS: u8 = 4;
const END_FIGURE: u8 = 5;
const END: u8 = 0;

/// No brush, style or bitmap.
const NONE: u32 = u32::MAX;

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
}

impl Recorder {
    pub fn new() -> Result<Recorder, String> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).map_err(err)?;
            let d3d = d3d.ok_or("no device")?;
            let dxgi: IDXGIDevice = d3d.cast().map_err(err)?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(err)?;
            let dc = factory.CreateDevice(&dxgi).and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)).map_err(err)?;
            Ok(Recorder { d3d, dc })
        }
    }

    /// What `draw` draws, for `replay`.
    pub fn record(&self, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>) -> Result<Vec<u8>, String> {
        self.record_as(draw, false)
    }

    /// `outlines`: every glyph as a shape, as one is whose font isn't a file.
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
            let out = Rc::new(RefCell::new(Out { dc: self.dc.clone(), w: W::default(), fonts: Vec::new(), brushes: Vec::new(), bitmaps: Vec::new(), styles: Vec::new(), outlines }));
            let sink: ID2D1CommandSink = Sink { out: out.clone() }.into();
            let streamed = list.Stream(&sink).map_err(err);
            let bytes = std::mem::take(&mut out.borrow_mut().w.0);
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
    w: W,
    fonts: Vec<(IDWriteFontFace, Option<u32>)>,
    brushes: Vec<Vec<u8>>,
    /// Where each one's bytes are.
    bitmaps: Vec<std::ops::Range<usize>>,
    styles: Vec<Vec<u8>>,
    outlines: bool,
}

impl Out {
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
            } else {
                return Err(unsupported("brush"));
            }
            w.f32(b.GetOpacity());
            let mut m = Matrix3x2::identity();
            b.GetTransform(&mut m);
            matrix(&mut w, &m);
        }
        Ok(once(&mut self.brushes, &mut self.w, w))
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
        }
        Ok(once(&mut self.styles, &mut self.w, w))
    }

    fn bitmap(&mut self, b: &ID2D1Bitmap) -> WinResult<u32> {
        let start = self.w.0.len();
        unsafe {
            let (size, format) = (b.GetPixelSize(), b.GetPixelFormat());
            if format.format != DXGI_FORMAT_B8G8R8A8_UNORM || format.alphaMode != D2D1_ALPHA_MODE_PREMULTIPLIED {
                return Err(unsupported("bitmap"));
            }
            let (mut dx, mut dy) = (96.0, 96.0);
            b.GetDpi(&mut dx, &mut dy);
            let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: dx, dpiY: dy, bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, colorContext: std::mem::ManuallyDrop::new(None) };
            let copy = self.dc.CreateBitmap(size, None, 0, &props)?;
            copy.CopyFromBitmap(None, b, None)?;
            let map = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = size.width as usize * 4;
            self.w.u8(BITMAP);
            self.w.u32(size.width);
            self.w.u32(size.height);
            self.w.f32(dx);
            self.w.f32(dy);
            self.w.0.reserve(row * size.height as usize);
            for y in 0..size.height as usize {
                self.w.0.extend_from_slice(std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), row));
            }
            copy.Unmap()?;
        }
        let all = &self.w.0;
        if let Some(i) = self.bitmaps.iter().position(|b| all[b.clone()] == all[start..]) {
            self.w.0.truncate(start);
            return Ok(i as u32);
        }
        self.bitmaps.push(start..all.len());
        Ok(self.bitmaps.len() as u32 - 1)
    }

    /// The font by its file; None when it isn't one file on this computer.
    fn font(&mut self, face: &IDWriteFontFace) -> Option<u32> {
        if self.outlines {
            return None;
        }
        if let Some((_, i)) = self.fonts.iter().find(|(o, _)| o == face) {
            return *i;
        }
        let i = self.fonts.iter().filter(|(_, i)| i.is_some()).count() as u32;
        let sent = font_file(face).map(|path| {
            self.w.u8(FONT);
            self.w.u32(path.len() as u32);
            for u in path {
                self.w.u16(u);
            }
            unsafe {
                self.w.u32(face.GetIndex());
                self.w.i32(face.GetSimulations().0);
                let axes = face.cast::<IDWriteFontFace5>().ok().filter(|f| f.HasVariations().as_bool()).and_then(|f| {
                    let mut v = vec![DWRITE_FONT_AXIS_VALUE::default(); f.GetFontAxisValueCount() as usize];
                    f.GetFontAxisValues(&mut v).ok().map(|()| v)
                });
                let axes = axes.unwrap_or_default();
                self.w.u32(axes.len() as u32);
                for a in axes {
                    self.w.u32(a.axisTag.0);
                    self.w.f32(a.value);
                }
            }
            i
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
fn once(sent: &mut Vec<Vec<u8>>, out: &mut W, w: W) -> u32 {
    if let Some(i) = sent.iter().position(|s| *s == w.0) {
        return i as u32;
    }
    out.0.extend_from_slice(&w.0);
    sent.push(w.0);
    sent.len() as u32 - 1
}

/// The font's file, when it's one on this computer.
fn font_file(face: &IDWriteFontFace) -> Option<Vec<u16>> {
    unsafe {
        let mut n = 0u32;
        face.GetFiles(&mut n, None).ok()?;
        if n != 1 {
            return None;
        }
        let mut file: Option<IDWriteFontFile> = None;
        face.GetFiles(&mut n, Some(&mut file)).ok()?;
        let file = file?;
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let (mut key, mut size) = (std::ptr::null_mut(), 0u32);
        file.GetReferenceKey(&mut key, &mut size).ok()?;
        let len = loader.GetFilePathLengthFromKey(key, size).ok()?;
        let mut path = vec![0u16; len as usize + 1];
        loader.GetFilePathFromKey(key, size, &mut path).ok()?;
        path.truncate(len as usize);
        Some(path)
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

/// Takes a command list's calls.
#[implement(ID2D1CommandSink)]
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

    /// An emoji: its picture, as a bitmap.
    fn DrawImage(&self, image: Ref<ID2D1Image>, offset: *const Vector2, part: *const D2D_RECT_F, mode: D2D1_INTERPOLATION_MODE, composite: D2D1_COMPOSITE_MODE) -> WinResult<()> {
        let Ok(bitmap) = image.ok()?.cast::<ID2D1Bitmap>() else { return Err(unsupported("DrawImage")) };
        let o = &mut *self.out.borrow_mut();
        let b = o.bitmap(&bitmap)?;
        o.w.u8(DRAW_IMAGE);
        o.w.u32(b);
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

    fn FillOpacityMask(&self, _mask: Ref<ID2D1Bitmap>, _brush: Ref<ID2D1Brush>, _dest: *const D2D_RECT_F, _source: *const D2D_RECT_F) -> WinResult<()> {
        Err(unsupported("FillOpacityMask"))
    }

    fn FillGeometry(&self, g: Ref<ID2D1Geometry>, brush: Ref<ID2D1Brush>, opacity: Ref<ID2D1Brush>) -> WinResult<()> {
        if opacity.is_some() {
            return Err(unsupported("FillGeometry"));
        }
        let o = &mut *self.out.borrow_mut();
        let b = o.brush(brush.ok()?)?;
        o.w.u8(FILL);
        o.w.u32(b);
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

/// Draws a `record`ed page into `dc` (between its BeginDraw and EndDraw). The transform and the modes are left as they
/// were.
pub fn replay(dc: &ID2D1DeviceContext, bytes: &[u8]) -> Result<(), String> {
    unsafe {
        let mut before = Matrix3x2::identity();
        dc.GetTransform(&mut before);
        let modes = (dc.GetAntialiasMode(), dc.GetTextAntialiasMode(), dc.GetPrimitiveBlend());
        let mut p = Player { dc, factory: dc.GetFactory().map_err(err)?, write: None, fonts: Vec::new(), brushes: Vec::new(), bitmaps: Vec::new(), styles: Vec::new(), open: Vec::new() };
        let mut r = R(bytes);
        let mut done = Ok(());
        while !r.0.is_empty() {
            done = match p.step(&mut r) {
                Some(Ok(())) => continue,
                Some(Err(e)) => Err(err(e)),
                None => Err("the page's drawing was garbled".to_string()),
            };
            break;
        }
        // (Whatever a broken one left open, else the whole print job fails.)
        for layer in p.open.drain(..).rev() {
            if layer { dc.PopLayer() } else { dc.PopAxisAlignedClip() }
        }
        dc.SetTransform(&before);
        dc.SetAntialiasMode(modes.0);
        dc.SetTextAntialiasMode(modes.1);
        dc.SetPrimitiveBlend(modes.2);
        done
    }
}

struct Player<'a> {
    dc: &'a ID2D1DeviceContext,
    factory: ID2D1Factory,
    write: Option<IDWriteFactory6>,
    fonts: Vec<IDWriteFontFace>,
    brushes: Vec<ID2D1Brush>,
    bitmaps: Vec<ID2D1Bitmap1>,
    styles: Vec<ID2D1StrokeStyle>,
    /// The clips (false) and layers (true) pushed.
    open: Vec<bool>,
}

impl Player<'_> {
    /// One entry: None when it's garbled.
    unsafe fn step(&mut self, r: &mut R) -> Option<WinResult<()>> {
        macro_rules! ok {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            };
        }
        let dc = self.dc;
        unsafe {
            match r.u8()? {
                FONT => {
                    let n = r_count(r, 2)?;
                    let path: Vec<u16> = (0..n).map(|_| r.u16()).chain([Some(0)]).collect::<Option<_>>()?;
                    let (index, simulations) = (r.u32()?, DWRITE_FONT_SIMULATIONS(r.i32()?));
                    let n = r_count(r, 8)?;
                    let axes: Vec<DWRITE_FONT_AXIS_VALUE> = (0..n).map(|_| Some(DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG(r.u32()?), value: r.f32()? })).collect::<Option<_>>()?;
                    if self.write.is_none() {
                        self.write = Some(ok!(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)));
                    }
                    let write = self.write.as_ref()?;
                    let file = ok!(write.CreateFontFileReference(PCWSTR(path.as_ptr()), None));
                    let face = ok!(write.CreateFontFaceReference(&file, index, simulations, &axes).and_then(|f| f.CreateFontFace()));
                    self.fonts.push(ok!(face.cast()));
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
                        _ => return None,
                    };
                    b.SetOpacity(r.f32()?);
                    b.SetTransform(&r_matrix(r)?);
                    self.brushes.push(b);
                }
                BITMAP => {
                    let (width, height, dx, dy) = (r.u32()?, r.u32()?, r.f32()?, r.f32()?);
                    let len = (width as usize).checked_mul(4)?.checked_mul(height as usize)?;
                    let px = r.0.get(..len)?;
                    let props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                        dpiX: dx,
                        dpiY: dy,
                        ..Default::default()
                    };
                    self.bitmaps.push(ok!(dc.CreateBitmap(D2D_SIZE_U { width, height }, Some(px.as_ptr() as _), width * 4, &props)));
                    r.0 = &r.0[len..];
                }
                STYLE => {
                    let props = D2D1_STROKE_STYLE_PROPERTIES {
                        startCap: D2D1_CAP_STYLE(r.i32()?),
                        endCap: D2D1_CAP_STYLE(r.i32()?),
                        dashCap: D2D1_CAP_STYLE(r.i32()?),
                        lineJoin: D2D1_LINE_JOIN(r.i32()?),
                        dashStyle: D2D1_DASH_STYLE(r.i32()?),
                        miterLimit: r.f32()?,
                        dashOffset: r.f32()?,
                    };
                    let n = r_count(r, 4)?;
                    let dashes: Vec<f32> = (0..n).map(|_| r.f32()).collect::<Option<_>>()?;
                    self.styles.push(ok!(self.factory.CreateStrokeStyle(&props, (!dashes.is_empty()).then_some(&dashes[..]))));
                }
                TRANSFORM => dc.SetTransform(&r_matrix(r)?),
                ANTIALIAS => dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE(r.i32()?)),
                TEXT_ANTIALIAS => dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE(r.i32()?)),
                BLEND => dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND(r.i32()?)),
                CLEAR => dc.Clear(Some(&r_colour(r)?)),
                GLYPHS => return self.glyphs(r),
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
                    let b = self.bitmaps.get(r.u32()? as usize)?;
                    let (opacity, mode) = (r.f32()?, D2D1_INTERPOLATION_MODE(r.i32()?));
                    let dest = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    let source = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    dc.DrawBitmap(b, dest.as_ref().map(|d| d as *const _), opacity, mode, source.as_ref().map(|s| s as *const _), None);
                }
                DRAW_IMAGE => {
                    let b = self.bitmaps.get(r.u32()? as usize)?;
                    let (mode, composite, offset) = (D2D1_INTERPOLATION_MODE(r.i32()?), D2D1_COMPOSITE_MODE(r.i32()?), r_point(r)?);
                    let part = if r.u8()? != 0 { Some(r_rect(r)?) } else { None };
                    dc.DrawImage(b, Some(&offset), part.as_ref().map(|p| p as *const _), mode, composite);
                }
                FILL => {
                    let b = self.brush(r)?;
                    let g = ok!(self.geometry(r)?);
                    dc.FillGeometry(&g, &b, None);
                }
                FILL_RECT => {
                    let b = self.brush(r)?;
                    dc.FillRectangle(&r_rect(r)?, &b);
                }
                PUSH_CLIP => {
                    let (rc, mode) = (r_rect(r)?, D2D1_ANTIALIAS_MODE(r.i32()?));
                    dc.PushAxisAlignedClip(&rc, mode);
                    self.open.push(false);
                }
                POP_CLIP => {
                    if self.open.pop()? {
                        self.open.push(true);
                        return None;
                    }
                    dc.PopAxisAlignedClip();
                }
                PUSH_LAYER => {
                    let brush = match r.u32()? {
                        NONE => None,
                        i => Some(self.brushes.get(i as usize)?.clone()),
                    };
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
                    self.open.push(true);
                }
                POP_LAYER => {
                    if !self.open.pop()? {
                        self.open.push(false);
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

    unsafe fn glyphs(&self, r: &mut R) -> Option<WinResult<()>> {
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
            unsafe { self.dc.DrawGlyphRun(origin, &run, described.then_some(&description as *const _), &brush, measuring) };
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
        let f = wic();
        let direct = pixels(&f, scene);
        let bytes = Recorder::new().unwrap().record(scene).unwrap();
        let again = pixels(&f, |dc| replay(dc, &bytes));
        if let Ok(dir) = std::env::var("LOOKER_DRAWING_OUT") {
            for (n, px) in [("direct", &direct), ("again", &again)] {
                crate::imaging::wic::save_png(&f, &std::path::Path::new(&dir).join(format!("{n}.png")), W0, H0, px).unwrap();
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
        let again = pixels(&f, |dc| replay(dc, &bytes));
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
        let bytes = Recorder::new().unwrap().record(scene).unwrap();
        for cut in [1, bytes.len() / 3, bytes.len() / 2, bytes.len() - 60, bytes.len() - 2] {
            // (`pixels` checks that EndDraw still succeeds: nothing is left pushed.)
            pixels(&f, |dc| {
                let _ = replay(dc, &bytes[..cut]);
                Ok(())
            });
        }
        pixels(&f, |dc| {
            assert!(replay(dc, &[200, 1, 2]).is_err());
            Ok(())
        });
    }
}
