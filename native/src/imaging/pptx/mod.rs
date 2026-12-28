//! PowerPoint presentations (.pptx, .pptm, .ppsx, .ppsm, .potx, .potm), shown as pages the way a PDF or a Word
//! document is (`crate::pages`): one page per slide, read by `model` (the package's XML, no PowerPoint needed),
//! the text laid out here with DirectWrite and everything drawn with Direct2D, into a WIC bitmap at the size a
//! page is asked for, or into any device context (printing draws through `draw_page`, so a printed slide is
//! vectors). Read-only: Looker shows a presentation, it doesn't edit one.
//!
//! Charts are drawn from the values their parts cache (`chart`): bars and columns, lines, areas, pies and
//! doughnuts, scatter, with titles, legends, axes (a second value axis too) and data labels.
//!
//! Shapes are Office's own (`model::preset` and `presets`), or drawn from the outline and guides the file gives.
//!
//! Not drawn: radar, bubble and 3-D charts' depth (drawn flat), effects (shadows, glow, 3-D, reflections),
//! WordArt transforms, text columns, animations and transitions, speaker notes, EMF/WMF pictures (grey boxes).

mod chart;
mod model;
mod presets;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::core::{BOOL, HSTRING, IUnknown, Interface, Ref, Result as WinResult, implement, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::pictures::Pictures;
use super::{Decoded, VECTOR_MAX_EDGE, tabs};
use model::{Align, Anchor, Arrow, Body, Cmd, Color, Dash, Fill, Kind, Line, Path as Outline, Spacing, Xf};

/// The object replacement character: where the first line's indent, or raised text, sits in a layout's text.
const OBJ: u16 = 0xFFFC;
const INF: f32 = 1.0e6;

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn pt(v: f32) -> f32 {
    v * 96.0 / 72.0
}

fn range(start: usize, len: usize) -> DWRITE_TEXT_RANGE {
    DWRITE_TEXT_RANGE { startPosition: start as u32, length: len as u32 }
}

// --- Matrices (row vectors, as Direct2D: p' = p × M; `mul(a, b)` applies a, then b) -----------------

fn mul(a: &Matrix3x2, b: &Matrix3x2) -> Matrix3x2 {
    Matrix3x2 {
        M11: a.M11 * b.M11 + a.M12 * b.M21,
        M12: a.M11 * b.M12 + a.M12 * b.M22,
        M21: a.M21 * b.M11 + a.M22 * b.M21,
        M22: a.M21 * b.M12 + a.M22 * b.M22,
        M31: a.M31 * b.M11 + a.M32 * b.M21 + b.M31,
        M32: a.M31 * b.M12 + a.M32 * b.M22 + b.M32,
    }
}
fn translate(x: f32, y: f32) -> Matrix3x2 {
    Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: x, M32: y }
}
fn apply(m: &Matrix3x2, x: f32, y: f32) -> (f32, f32) {
    (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
}

/// A shape's own box (0..w, 0..h) onto the slide: mirrored and turned about its middle. `text` leaves the
/// mirroring out (PowerPoint never mirrors text; a shape flipped upside down turns its text round).
fn shape_matrix(xf: &Xf, text: bool) -> Matrix3x2 {
    let (cx, cy) = (xf.x + xf.w / 2.0, xf.y + xf.h / 2.0);
    let (fx, fy) = if text { (1.0, 1.0) } else { (if xf.flip_h { -1.0 } else { 1.0 }, if xf.flip_v { -1.0 } else { 1.0 }) };
    let rot = xf.rot + if text && xf.flip_v { 180.0 } else { 0.0 };
    let r = rot.to_radians();
    let (c, s) = (r.cos(), r.sin());
    let scale_rot = Matrix3x2 { M11: fx * c, M12: fx * s, M21: -fy * s, M22: fy * c, M31: 0.0, M32: 0.0 };
    mul(&mul(&translate(-xf.w / 2.0, -xf.h / 2.0), &scale_rot), &translate(cx, cy))
}

// --- Inline objects: room before a paragraph's first line, tabs, and raised or lowered text ---------------

#[implement(IDWriteInlineObject)]
struct Spacer {
    w: f32,
    h: f32,
    base: f32,
    nested: Option<IDWriteTextLayout>,
    /// Never a line break either side (all but a tab).
    glue: bool,
}

impl IDWriteInlineObject_Impl for Spacer_Impl {
    fn Draw(&self, ctx: *const c_void, renderer: Ref<IDWriteTextRenderer>, x: f32, y: f32, _sideways: BOOL, _rtl: BOOL, _effect: Ref<IUnknown>) -> WinResult<()> {
        match (&self.nested, renderer.ok()) {
            (Some(l), Ok(r)) => unsafe { l.Draw(Some(ctx), r, x, y) },
            _ => Ok(()),
        }
    }
    fn GetMetrics(&self) -> WinResult<DWRITE_INLINE_OBJECT_METRICS> {
        Ok(DWRITE_INLINE_OBJECT_METRICS { width: self.w, height: self.h, baseline: self.base, supportsSideways: false.into() })
    }
    fn GetOverhangMetrics(&self) -> WinResult<DWRITE_OVERHANG_METRICS> {
        Ok(DWRITE_OVERHANG_METRICS::default())
    }
    fn GetBreakConditions(&self, before: *mut DWRITE_BREAK_CONDITION, after: *mut DWRITE_BREAK_CONDITION) -> WinResult<()> {
        let c = if self.glue { DWRITE_BREAK_CONDITION_MAY_NOT_BREAK } else { DWRITE_BREAK_CONDITION_NEUTRAL };
        unsafe {
            if !before.is_null() {
                *before = c;
            }
            if !after.is_null() {
                *after = c;
            }
        }
        Ok(())
    }
}

// --- Laid-out text ----------------------------------------------------------------------------------

/// Super- or subscript text: a character of its paragraph's layout, with a layout of its own.
struct Raised {
    at: usize,
    layout: IDWriteTextLayout,
    chars: Vec<u16>,
    color: Color,
}

/// A paragraph's layout as `Engine::para_layout` makes it.
struct ParaLayout {
    layout: IDWriteTextLayout,
    chars: Vec<u16>,
    colors: Vec<(u32, u32, Color)>,
    highlights: Vec<(u32, u32, Color)>,
    raised: Vec<Raised>,
}

struct LaidPara {
    layout: IDWriteTextLayout,
    x: f32,
    y: f32,
    /// (start, length, colour) in the layout's text.
    colors: Vec<(u32, u32, Color)>,
    highlights: Vec<(u32, u32, Color)>,
    bullet: Option<(IDWriteTextLayout, f32, f32, Color)>,
    /// The layout's text (UTF-16), the spacer's character first when `spaced`.
    chars: Vec<u16>,
    spaced: bool,
    raised: Vec<Raised>,
}

/// A text box laid out: its paragraphs in its own frame, which `m` puts on the slide.
struct LaidText {
    m: Matrix3x2,
    paras: Vec<LaidPara>,
}

struct LaidCell {
    rect: D2D_RECT_F,
    fill: Fill,
    borders: [Option<Line>; 4],
    text: Option<LaidText>,
}

enum Laid {
    None,
    Text(LaidText),
    /// Cells in slide coordinates (tables don't turn).
    Table(Vec<LaidCell>),
    Chart(chart::LaidChart),
}

struct Engine {
    dw: IDWriteFactory,
    fonts: Option<IDWriteFontCollection>,
    families: HashMap<String, HSTRING>,
}

impl Engine {
    fn new() -> Result<Engine, String> {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)? };
        let mut fonts = None;
        unsafe {
            let _ = dw.GetSystemFontCollection(&mut fonts, false);
        }
        Ok(Engine { dw, fonts, families: HashMap::new() })
    }

    /// The family to ask DirectWrite for: the presentation's, or a stand-in when it isn't installed (Aptos and
    /// the other fonts Office downloads on demand).
    fn family(&mut self, name: &str) -> HSTRING {
        let name = name.trim();
        if let Some(h) = self.families.get(name) {
            return h.clone();
        }
        let installed = |n: &str| -> bool {
            let Some(c) = &self.fonts else { return true };
            let (mut i, mut exists) = (0u32, BOOL(0));
            unsafe { c.FindFamilyName(&HSTRING::from(n), &mut i, &mut exists).is_ok() && exists.as_bool() }
        };
        let lower = name.to_ascii_lowercase();
        let pick = if !name.is_empty() && installed(name) {
            name.to_string()
        } else if lower.contains("mono") || lower.contains("courier") || lower.contains("consol") || lower.contains("code") {
            "Consolas".into()
        } else if lower.contains("serif") && !lower.contains("sans") || ["times", "garamond", "georgia", "cambria", "book", "minion", "palatino"].iter().any(|s| lower.contains(s)) {
            "Cambria".into()
        } else if lower.contains("light") && installed("Segoe UI Light") {
            "Segoe UI Light".into()
        } else if lower.starts_with("aptos") || lower.contains("segoe") {
            "Segoe UI".into()
        } else if installed("Calibri") {
            "Calibri".into()
        } else {
            "Segoe UI".into()
        };
        let h = HSTRING::from(pick);
        self.families.insert(name.to_string(), h.clone());
        h
    }

    fn format(&mut self, font: &str, size_pt: f32, bold: bool, italic: bool) -> Result<IDWriteTextFormat, String> {
        let fam = self.family(font);
        unsafe {
            self.dw
                .CreateTextFormat(
                    &fam,
                    None,
                    if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    if italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
                    DWRITE_FONT_STRETCH_NORMAL,
                    pt(size_pt).max(1.0),
                    w!("en-us"),
                )
                .map_err(err)
        }
    }

    /// Gives characters of a layout a run's font.
    fn style(&mut self, l: &IDWriteTextLayout, rg: DWRITE_TEXT_RANGE, r: &model::Run) {
        let fam = self.family(&r.font);
        unsafe {
            let _ = l.SetFontFamilyName(&fam, rg);
            let _ = l.SetFontSize(pt(r.size).max(1.0), rg);
            let _ = l.SetFontWeight(if r.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL }, rg);
            let _ = l.SetFontStyle(if r.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL }, rg);
            if r.underline {
                let _ = l.SetUnderline(true, rg);
            }
            if r.strike {
                let _ = l.SetStrikethrough(true, rg);
            }
            if r.spacing.abs() > 0.01 {
                if let Ok(l1) = l.cast::<IDWriteTextLayout1>() {
                    let _ = l1.SetCharacterSpacing(0.0, pt(r.spacing), 0.0, rg);
                }
            }
        }
    }

    /// One paragraph at `width`, its first line pushed `spacer` further in (or that far out, for a hanging indent).
    fn para_layout(&mut self, p: &model::Para, width: f32, wrap: bool, spacer: f32) -> Result<ParaLayout, String> {
        let mut at = Vec::new();
        let mut n = usize::from(spacer != 0.0);
        let mut breaks = false;
        for r in &p.runs {
            if is_raised(r) {
                n += 1;
                continue;
            }
            for c in r.text.encode_utf16() {
                if c == 9 {
                    at.push(n);
                }
                breaks |= c == 0x2028;
                n += 1;
            }
        }
        if at.is_empty() {
            return self.layout_with(p, width, wrap, spacer, None);
        }
        let stops = tabs::Stops { set: &p.tabs, default: p.default_tab, left: p.mar_l, hanging: p.indent < 0.0 };
        let unaligned = model::Para { align: Align::Left, ..p.clone() };
        let room = if wrap { width } else { INF };
        let widths = tabs::widths(&at, breaks, room, &stops, &mut |w, tabs| Ok(self.layout_with(&unaligned, w.unwrap_or(INF), wrap, spacer, Some((&at, tabs)))?.layout))?;
        self.layout_with(p, width, wrap, spacer, widths.as_ref().map(|w| (&at[..], &w[..])))
    }

    /// `para_layout` with the tabs at these places this wide (None: as DirectWrite has them).
    fn layout_with(&mut self, p: &model::Para, width: f32, wrap: bool, spacer: f32, tabs: Option<(&[usize], &[(f32, bool)])>) -> Result<ParaLayout, String> {
        let first = p.runs.first().unwrap_or(&p.end);
        let format = self.format(&first.font, first.size, first.bold, first.italic)?;
        let mut text: Vec<u16> = Vec::new();
        if spacer != 0.0 {
            text.push(OBJ);
        }
        let mut spans = Vec::new();
        for r in &p.runs {
            let s = text.len();
            if is_raised(r) {
                text.push(OBJ);
            } else {
                text.extend(r.text.encode_utf16());
            }
            spans.push((s, text.len() - s, r));
        }
        unsafe {
            let _ = format.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            let _ = format.SetTextAlignment(match p.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                Align::Justify => DWRITE_TEXT_ALIGNMENT_JUSTIFIED,
            });
            let _ = format.SetIncrementalTabStop(p.default_tab.max(6.0));
            // (`text` keeps its tabs: it's what's copied.)
            let mut shown = text.clone();
            for &at in tabs.iter().flat_map(|t| t.0) {
                shown[at] = OBJ;
            }
            let l = self.dw.CreateTextLayout(&shown, &format, width.max(1.0), INF).map_err(err)?;
            if spacer != 0.0 {
                let obj: IDWriteInlineObject = Spacer { w: spacer, h: 0.0, base: 0.0, nested: None, glue: true }.into();
                let _ = l.SetInlineObject(&obj, range(0, 1));
            }
            for (&at, &(w, _)) in tabs.iter().flat_map(|t| t.0.iter().zip(t.1)) {
                let obj: IDWriteInlineObject = Spacer { w, h: 1.0, base: 1.0, nested: None, glue: false }.into();
                let _ = l.SetInlineObject(&obj, range(at, 1));
            }
            let mut raised = Vec::new();
            let mut colors = Vec::new();
            let mut highlights = Vec::new();
            for (s, n, r) in spans {
                if n == 0 {
                    continue;
                }
                let rg = range(s, n);
                self.style(&l, rg, r);
                if is_raised(r) {
                    let chars: Vec<u16> = r.text.encode_utf16().collect();
                    let f = self.format(&r.font, r.size, r.bold, r.italic)?;
                    let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                    let own = self.dw.CreateTextLayout(&chars, &f, INF, INF).map_err(err)?;
                    self.style(&own, range(0, chars.len()), r);
                    let mut m = DWRITE_TEXT_METRICS::default();
                    own.GetMetrics(&mut m).map_err(err)?;
                    let up = pt(r.raise);
                    let base = first_baseline(&own).unwrap_or(m.height * 0.8) + up;
                    let obj: IDWriteInlineObject = Spacer { w: m.widthIncludingTrailingWhitespace, h: m.height + up.max(0.0), base: base.max(1.0), nested: Some(own.clone()), glue: true }.into();
                    let _ = l.SetInlineObject(&obj, rg);
                    raised.push(Raised { at: s, layout: own, chars, color: r.color });
                }
                colors.push((s as u32, n as u32, r.color));
                if let Some(h) = r.highlight {
                    highlights.push((s as u32, n as u32, h));
                }
            }
            // An empty paragraph is as tall as its mark's font.
            if p.runs.iter().all(|r| r.text.is_empty()) {
                let _ = l.SetFontSize(pt(p.end.size).max(1.0), range(0, text.len().max(1)));
            }
            if let Ok(l3) = l.cast::<IDWriteTextLayout3>() {
                let spacing = match p.line {
                    Spacing::Pct(k) if (k - 1.0).abs() < 0.01 => None,
                    Spacing::Pct(k) => Some(DWRITE_LINE_SPACING { method: DWRITE_LINE_SPACING_METHOD_PROPORTIONAL, height: k, baseline: k, leadingBefore: 0.0, fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT }),
                    Spacing::Pts(v) => {
                        let h = pt(v).max(1.0);
                        Some(DWRITE_LINE_SPACING { method: DWRITE_LINE_SPACING_METHOD_UNIFORM, height: h, baseline: h * 0.8, leadingBefore: 0.0, fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT })
                    }
                };
                if let Some(s) = spacing {
                    let _ = l3.SetLineSpacing(&s);
                }
            }
            Ok(ParaLayout { layout: l, chars: text, colors, highlights, raised })
        }
    }

    /// A text body in a `w × h` box (its own frame), each paragraph placed.
    fn body(&mut self, b: &Body, w: f32, h: f32) -> Result<Vec<LaidPara>, String> {
        let [li, ti, ri, bi] = b.insets;
        let avail = (w - li - ri).max(1.0);
        let mut out = Vec::new();
        let mut y = 0.0f32;
        for (i, p) in b.paras.iter().enumerate() {
            let first = p.runs.first().unwrap_or(&p.end);
            let gap = |s: Spacing| match s {
                Spacing::Pts(v) => pt(v),
                Spacing::Pct(k) => k * pt(first.size) * 1.2,
            };
            // PowerPoint leaves out the first paragraph's space before.
            if i > 0 {
                y += gap(p.before);
            }
            let bullet = match &p.bullet {
                Some(bu) => {
                    let f = self.format(&bu.font, bu.size, false, false)?;
                    unsafe {
                        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                    }
                    let t: Vec<u16> = bu.text.encode_utf16().collect();
                    let l = unsafe { self.dw.CreateTextLayout(&t, &f, INF, INF).map_err(err)? };
                    let mut m = DWRITE_TEXT_METRICS::default();
                    unsafe {
                        let _ = l.GetMetrics(&mut m);
                    }
                    Some((l, m.widthIncludingTrailingWhitespace, bu.color))
                }
                None => None,
            };
            // The first line starts after the bullet, or out by a hanging indent; an empty one has nothing to put out.
            let first_x = match &bullet {
                Some((_, bw, _)) => (p.indent + bw).max(0.0),
                None if p.runs.iter().all(|r| r.text.is_empty()) => p.indent.max(0.0),
                None => p.indent,
            };
            let laid = self.para_layout(p, avail - p.mar_l, b.wrap, first_x)?;
            let ParaLayout { layout, chars, colors, highlights, raised } = laid;
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe {
                let _ = layout.GetMetrics(&mut m);
            }
            let spaced = chars.first() == Some(&OBJ) && raised.first().is_none_or(|r| r.at > 0);
            let bullet = bullet.map(|(l, _, c)| {
                let base = first_baseline(&layout).unwrap_or(0.0) - first_baseline(&l).unwrap_or(0.0);
                (l, li + p.mar_l + p.indent, y + base, c)
            });
            out.push(LaidPara { layout, x: li + p.mar_l, y, colors, highlights, bullet, chars, spaced, raised });
            y += m.height + gap(p.after);
            if i + 1 == b.paras.len() {
                y -= gap(p.after);
            }
        }
        let room = h - ti - bi;
        let top = ti + match b.anchor {
            Anchor::Top => 0.0,
            Anchor::Middle => (room - y) / 2.0,
            Anchor::Bottom => room - y,
        };
        for p in &mut out {
            p.y += top;
            if let Some(b) = &mut p.bullet {
                b.2 += top;
            }
        }
        Ok(out)
    }

    /// The height a body needs at width `w` (a table cell's).
    fn body_height(&mut self, b: &Body, w: f32) -> Result<f32, String> {
        let mut c = b.clone();
        c.anchor = Anchor::Top;
        let paras = self.body(&c, w, 0.0)?;
        let mut bottom = b.insets[1];
        for p in &paras {
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe {
                let _ = p.layout.GetMetrics(&mut m);
            }
            bottom = bottom.max(p.y + m.height);
        }
        Ok(bottom + b.insets[3])
    }

    /// A shape's text in its text box (`tb`: left, top, right, bottom in its own box), turned in it for
    /// vertical text.
    fn text(&mut self, b: &Body, xf: &Xf, tb: [f32; 4]) -> Result<LaidText, String> {
        let base = mul(&translate(tb[0], tb[1]), &shape_matrix(xf, true));
        let (w, h) = ((tb[2] - tb[0]).max(1.0), (tb[3] - tb[1]).max(1.0));
        let (fw, fh, frame) = match b.vert {
            90 => (h, w, Matrix3x2 { M11: 0.0, M12: 1.0, M21: -1.0, M22: 0.0, M31: w, M32: 0.0 }),
            270 => (h, w, Matrix3x2 { M11: 0.0, M12: -1.0, M21: 1.0, M22: 0.0, M31: 0.0, M32: h }),
            _ => (w, h, Matrix3x2::identity()),
        };
        Ok(LaidText { m: mul(&frame, &base), paras: self.body(b, fw, fh)? })
    }

    fn table(&mut self, t: &model::Table, xf: &Xf) -> Result<Vec<LaidCell>, String> {
        let nc = t.cols.len();
        let mut xs = vec![0.0f32];
        for c in &t.cols {
            xs.push(xs.last().unwrap() + c);
        }
        let width = |c: usize, span: usize| xs[(c + span).min(nc)] - xs[c];
        let mut hs: Vec<f32> = t.rows.iter().map(|(h, _)| *h).collect();
        for (r, (_, cells)) in t.rows.iter().enumerate() {
            for (c, cell) in cells.iter().enumerate() {
                if cell.covered || cell.span.1 > 1 {
                    continue;
                }
                hs[r] = hs[r].max(self.body_height(&cell.body, width(c, cell.span.0))?);
            }
        }
        // Cells over several rows: the last of them grows if they need more.
        for (r, (_, cells)) in t.rows.iter().enumerate() {
            for (c, cell) in cells.iter().enumerate() {
                if cell.covered || cell.span.1 <= 1 {
                    continue;
                }
                let end = (r + cell.span.1).min(hs.len());
                let have: f32 = hs[r..end].iter().sum();
                let need = self.body_height(&cell.body, width(c, cell.span.0))?;
                if need > have {
                    hs[end - 1] += need - have;
                }
            }
        }
        let mut ys = vec![0.0f32];
        for h in &hs {
            ys.push(ys.last().unwrap() + h);
        }
        let mut out = Vec::new();
        for (r, (_, cells)) in t.rows.iter().enumerate() {
            for (c, cell) in cells.iter().enumerate() {
                if cell.covered {
                    continue;
                }
                let (cw, ch) = (width(c, cell.span.0), ys[(r + cell.span.1).min(hs.len())] - ys[r]);
                let (x, y) = (xf.x + xs[c], xf.y + ys[r]);
                let text = if cell.body.paras.is_empty() { None } else { Some(LaidText { m: translate(x, y), paras: self.body(&cell.body, cw, ch)? }) };
                out.push(LaidCell { rect: D2D_RECT_F { left: x, top: y, right: x + cw, bottom: y + ch }, fill: cell.fill.clone(), borders: cell.borders.clone(), text });
            }
        }
        Ok(out)
    }
}

/// Set above or below the line (a line break has nowhere to go).
fn is_raised(r: &model::Run) -> bool {
    r.raise != 0.0 && !r.text.is_empty() && !r.text.contains('\u{2028}')
}

fn first_baseline(l: &IDWriteTextLayout) -> Option<f32> {
    tabs::line_metrics(l).first().map(|m| m.baseline)
}

// --- The presentation -------------------------------------------------------------------------------

pub struct Presentation {
    deck: model::Deck,
    /// Per slide, per shape.
    laid: Vec<Vec<Laid>>,
    pictures: Pictures,
}

/// Reads and lays out a presentation (from a copy in memory: the file isn't held open).
pub fn open(path: &Path) -> Result<Presentation, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    open_bytes(bytes)
}

pub fn open_bytes(bytes: Vec<u8>) -> Result<Presentation, String> {
    let mut deck = model::read(bytes)?;
    let mut e = Engine::new()?;
    let mut laid = Vec::with_capacity(deck.slides.len());
    for s in &deck.slides {
        let mut items = Vec::with_capacity(s.shapes.len());
        for sh in &s.shapes {
            items.push(match (&sh.kind, &sh.text) {
                (Kind::Table(t), _) => Laid::Table(e.table(t, &sh.xf)?),
                (Kind::Chart(c), _) => Laid::Chart(chart::lay_out(&mut e, c, &sh.xf)?),
                (_, Some(b)) => Laid::Text(e.text(b, &sh.xf, sh.text_box)?),
                _ => Laid::None,
            });
        }
        laid.push(items);
    }
    let pictures = Pictures::new(std::mem::take(&mut deck.media));
    Ok(Presentation { deck, laid, pictures })
}

impl Presentation {
    /// Every slide's size in 96-dpi pixels, as `pdf::page_sizes` gives them.
    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        let s = (self.deck.w.round().max(1.0), self.deck.h.round().max(1.0));
        if self.deck.slides.is_empty() { vec![s] } else { vec![s; self.deck.slides.len()] }
    }
}

fn d2d_color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: (c.rgb >> 16 & 0xFF) as f32 / 255.0, g: (c.rgb >> 8 & 0xFF) as f32 / 255.0, b: (c.rgb & 0xFF) as f32 / 255.0, a: c.a }
}

/// A fill lighter (or, below 0, darker) by a share.
fn shaded(f: &Fill, k: f32) -> Fill {
    let one = |c: Color| {
        let part = |s: u32| {
            let v = (c.rgb >> s & 0xFF) as f32;
            (if k > 0.0 { v + (255.0 - v) * k } else { v * (1.0 + k) }).round() as u32
        };
        Color { rgb: part(16) << 16 | part(8) << 8 | part(0), a: c.a }
    };
    match f {
        Fill::Solid(c) => Fill::Solid(one(*c)),
        Fill::Grad { stops, angle, path } => Fill::Grad { stops: stops.iter().map(|(p, c)| (*p, one(*c))).collect(), angle: *angle, path: *path },
        f => f.clone(),
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// Slide `index` at exactly `w × h`, premultiplied BGRA.
pub fn render(f: &IWICImagingFactory, doc: &Presentation, index: usize, w: u32, h: u32) -> Result<Vec<u8>, String> {
    unsafe {
        let bmp = f.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).map_err(err)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = super::svg::factory()?.CreateWicBitmapRenderTarget(&bmp, &props).map_err(err)?;
        let dc: ID2D1DeviceContext = rt.cast().map_err(err)?;
        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        dc.BeginDraw();
        dc.Clear(Some(&d2d_color(Color::rgb(0xFFFFFF))));
        let (sx, sy) = (w as f32 / doc.deck.w, h as f32 / doc.deck.h);
        let drawn = draw_page(&dc, f, doc, index, &Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: 0.0, M32: 0.0 });
        dc.EndDraw(None, None).map_err(err)?;
        drawn?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        bmp.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        Ok(px)
    }
}

struct Painter<'d> {
    dc: &'d ID2D1DeviceContext,
    factory: ID2D1Factory,
    wic: &'d IWICImagingFactory,
    doc: &'d Presentation,
    base: Matrix3x2,
    /// Device pixels per slide pixel, for lines that must stay visible however small the slide draws.
    k: f32,
    brushes: HashMap<(u32, u32), ID2D1SolidColorBrush>,
}

impl Painter<'_> {
    fn brush(&mut self, c: Color) -> Result<ID2D1SolidColorBrush, String> {
        let key = (c.rgb, (c.a * 1000.0) as u32);
        if let Some(b) = self.brushes.get(&key) {
            return Ok(b.clone());
        }
        let b = unsafe { self.dc.CreateSolidColorBrush(&d2d_color(c), None).map_err(err)? };
        self.brushes.insert(key, b.clone());
        Ok(b)
    }

    /// The outlines' figures as one geometry: the filled ones, or every one (`all`, for the line).
    fn geometry(&self, paths: &[Outline], filled: bool) -> Result<Option<ID2D1PathGeometry>, String> {
        let chosen: Vec<&Outline> = paths.iter().filter(|p| if filled { p.fill } else { p.stroke }).collect();
        if chosen.is_empty() {
            return Ok(None);
        }
        unsafe {
            let geo = self.factory.CreatePathGeometry().map_err(err)?;
            let sink = geo.Open().map_err(err)?;
            sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
            let p = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let begin = if filled { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
            for path in chosen {
                let mut open = false;
                for c in &path.cmds {
                    match *c {
                        Cmd::Move(x, y) => {
                            if open {
                                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            }
                            sink.BeginFigure(p(x, y), begin);
                            open = true;
                        }
                        Cmd::Line(x, y) if open => sink.AddLine(p(x, y)),
                        Cmd::Cubic(a, b, c, d, e, f) if open => sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: p(a, b), point2: p(c, d), point3: p(e, f) }),
                        Cmd::Close if open => {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                        _ => {}
                    }
                }
                if open {
                    sink.EndFigure(if filled { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
                }
            }
            sink.Close().map_err(err)?;
            Ok(Some(geo))
        }
    }

    fn bitmap(&self, part: &str) -> Result<Option<(ID2D1Bitmap1, u32, u32)>, String> {
        let Some(p) = self.doc.pictures.get(self.wic, part) else { return Ok(None) };
        let (pw, ph, px) = (p.w, p.h, &p.px);
        let bp = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let b = unsafe { self.dc.CreateBitmap(D2D_SIZE_U { width: pw, height: ph }, Some(px.as_ptr() as _), pw * 4, &bp).map_err(err)? };
        Ok(Some((b, pw, ph)))
    }

    /// A picture cropped (fractions in from each side; negative = room round it) into `w × h` at the origin.
    fn picture(&mut self, part: Option<&str>, crop: [f32; 4], w: f32, h: f32) -> Result<(), String> {
        let bmp = match part {
            Some(p) => self.bitmap(p)?,
            None => None,
        };
        unsafe {
            match bmp {
                Some((b, pw, ph)) => {
                    let (x0, y0, x1, y1) = (crop[0], crop[1], 1.0 - crop[2], 1.0 - crop[3]);
                    if x1 - x0 <= 0.0 || y1 - y0 <= 0.0 {
                        return Ok(());
                    }
                    let (vx0, vy0, vx1, vy1) = (x0.max(0.0), y0.max(0.0), x1.min(1.0), y1.min(1.0));
                    let dest = D2D_RECT_F { left: (vx0 - x0) / (x1 - x0) * w, top: (vy0 - y0) / (y1 - y0) * h, right: (vx1 - x0) / (x1 - x0) * w, bottom: (vy1 - y0) / (y1 - y0) * h };
                    let src = D2D_RECT_F { left: vx0 * pw as f32, top: vy0 * ph as f32, right: vx1 * pw as f32, bottom: vy1 * ph as f32 };
                    self.dc.DrawBitmap(&b, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&src), None);
                }
                None => {
                    let r = rect(0.0, 0.0, w, h);
                    let (fill, edge) = (self.brush(Color::rgb(0xEEEEEE))?, self.brush(Color::rgb(0xBBBBBB))?);
                    self.dc.FillRectangle(&r, &fill);
                    self.dc.DrawRectangle(&r, &edge, (1.0 / self.k).max(0.5), None);
                }
            }
        }
        Ok(())
    }

    /// Fills `geo` (in the current frame, over the box `w × h`).
    fn fill(&mut self, geo: &ID2D1Geometry, fill: &Fill, w: f32, h: f32) -> Result<(), String> {
        unsafe {
            match fill {
                Fill::None => {}
                Fill::Solid(c) => {
                    if c.a > 0.0 {
                        let b = self.brush(*c)?;
                        self.dc.FillGeometry(geo, &b, None);
                    }
                }
                Fill::Grad { stops, angle, path } => {
                    let st: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: d2d_color(*c) }).collect();
                    let rt: &ID2D1RenderTarget = self.dc;
                    let coll = rt.CreateGradientStopCollection(&st, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).map_err(err)?;
                    let (cx, cy) = (w / 2.0, h / 2.0);
                    if *path {
                        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                            center: Vector2 { X: cx, Y: cy },
                            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                            radiusX: w / 2.0 * std::f32::consts::SQRT_2,
                            radiusY: h / 2.0 * std::f32::consts::SQRT_2,
                        };
                        let b = self.dc.CreateRadialGradientBrush(&props, None, &coll).map_err(err)?;
                        self.dc.FillGeometry(geo, &b, None);
                    } else {
                        let a = angle.to_radians();
                        let (dx, dy) = (a.cos(), a.sin());
                        let half = (w * dx.abs() + h * dy.abs()) / 2.0;
                        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: cx - dx * half, Y: cy - dy * half }, endPoint: Vector2 { X: cx + dx * half, Y: cy + dy * half } };
                        let b = self.dc.CreateLinearGradientBrush(&props, None, &coll).map_err(err)?;
                        self.dc.FillGeometry(geo, &b, None);
                    }
                }
                Fill::Picture { part, crop } => {
                    self.with_clip(geo, w, h, |p| p.picture(Some(part), *crop, w, h))?;
                }
            }
        }
        Ok(())
    }

    fn with_clip(&mut self, geo: &ID2D1Geometry, w: f32, h: f32, draw: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        unsafe {
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1.0, -1.0, w + 2.0, h + 2.0),
                geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone())),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);
            drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
            let r = draw(self);
            self.dc.PopLayer();
            r
        }
    }

    fn stroke_style(&self, l: &Line) -> Result<ID2D1StrokeStyle, String> {
        // (A sharp point, such as a brace's tip, ends there: Direct2D's own way draws a spike past it.)
        let dash = match l.dash {
            Dash::Solid => D2D1_DASH_STYLE_SOLID,
            Dash::Dash => D2D1_DASH_STYLE_DASH,
            Dash::Dot => D2D1_DASH_STYLE_DOT,
            Dash::DashDot => D2D1_DASH_STYLE_DASH_DOT,
            Dash::LongDash => D2D1_DASH_STYLE_DASH,
        };
        let props = D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_FLAT, endCap: D2D1_CAP_STYLE_FLAT, dashCap: if l.dash == Dash::Dot { D2D1_CAP_STYLE_ROUND } else { D2D1_CAP_STYLE_FLAT }, lineJoin: D2D1_LINE_JOIN_MITER_OR_BEVEL, miterLimit: 8.0, dashStyle: dash, dashOffset: 0.0 };
        unsafe { self.factory.CreateStrokeStyle(&props, None).map_err(err) }
    }

    fn stroke(&mut self, geo: &ID2D1Geometry, l: &Line, paths: &[Outline]) -> Result<(), String> {
        let width = l.width.max(1.0 / self.k);
        let style = self.stroke_style(l)?;
        let b = self.brush(l.color)?;
        unsafe {
            self.dc.DrawGeometry(geo, &b, width, &style);
        }
        // Arrowheads on the first stroked path's ends.
        if let Some(p) = paths.iter().find(|p| p.stroke) {
            let pts = ends(&p.cmds);
            if let Some(((a, b2), (c, d))) = pts {
                if l.head != Arrow::None {
                    self.arrow(a, b2, l.head, width, l.color)?;
                }
                if l.tail != Arrow::None {
                    self.arrow(c, d, l.tail, width, l.color)?;
                }
            }
        }
        Ok(())
    }

    /// An arrowhead with its tip at `tip`, pointing away from `from`.
    fn arrow(&mut self, tip: (f32, f32), from: (f32, f32), kind: Arrow, width: f32, color: Color) -> Result<(), String> {
        let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-3 {
            return Ok(());
        }
        let (ux, uy) = (dx / len, dy / len);
        let size = (width * 3.0).max(6.0);
        let back = (tip.0 - ux * size, tip.1 - uy * size);
        let (nx, ny) = (-uy * size / 2.0, ux * size / 2.0);
        let b = self.brush(color)?;
        unsafe {
            match kind {
                Arrow::Oval => self.dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: tip.0, Y: tip.1 }, radiusX: size / 2.0, radiusY: size / 2.0 }, &b),
                _ => {
                    let pts: Vec<(f32, f32)> = match kind {
                        Arrow::Diamond => vec![(tip.0 + ux * size / 2.0, tip.1 + uy * size / 2.0), (tip.0 + nx, tip.1 + ny), (tip.0 - ux * size / 2.0, tip.1 - uy * size / 2.0), (tip.0 - nx, tip.1 - ny)],
                        _ => vec![tip, (back.0 + nx, back.1 + ny), (back.0 - nx, back.1 - ny)],
                    };
                    let path = Outline { cmds: pts.iter().enumerate().map(|(i, &(x, y))| if i == 0 { Cmd::Move(x, y) } else { Cmd::Line(x, y) }).chain([Cmd::Close]).collect(), fill: true, stroke: true, shade: 0.0 };
                    if let Some(g) = self.geometry(std::slice::from_ref(&path), true)? {
                        if kind == Arrow::Open {
                            let g2 = self.geometry(&[Outline { cmds: vec![Cmd::Move(back.0 + nx, back.1 + ny), Cmd::Line(tip.0, tip.1), Cmd::Line(back.0 - nx, back.1 - ny)], fill: false, stroke: true, shade: 0.0 }], false)?;
                            if let Some(g2) = g2 {
                                self.dc.DrawGeometry(&g2, &b, width, None);
                            }
                        } else {
                            self.dc.FillGeometry(&g, &b, None);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn text(&mut self, t: &LaidText) -> Result<(), String> {
        unsafe {
            self.dc.SetTransform(&mul(&t.m, &self.base));
            for p in &t.paras {
                for (s, n, c) in &p.highlights {
                    let mut count = 0u32;
                    let _ = p.layout.HitTestTextRange(*s, *n, 0.0, 0.0, None, &mut count);
                    let mut ms = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
                    if p.layout.HitTestTextRange(*s, *n, 0.0, 0.0, Some(&mut ms), &mut count).is_ok() {
                        let b = self.brush(*c)?;
                        for m in &ms {
                            self.dc.FillRectangle(&rect(p.x + m.left, p.y + m.top, m.width, m.height), &b);
                        }
                    }
                }
                for (s, n, c) in &p.colors {
                    let b: IUnknown = self.brush(*c)?.cast().map_err(err)?;
                    let _ = p.layout.SetDrawingEffect(&b, DWRITE_TEXT_RANGE { startPosition: *s, length: *n });
                }
                for r in &p.raised {
                    let b: IUnknown = self.brush(r.color)?.cast().map_err(err)?;
                    let _ = r.layout.SetDrawingEffect(&b, range(0, r.chars.len()));
                }
                let black = self.brush(Color::BLACK)?;
                self.dc.DrawTextLayout(Vector2 { X: p.x, Y: p.y }, &p.layout, &black, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                if let Some((l, x, y, c)) = &p.bullet {
                    let b = self.brush(*c)?;
                    self.dc.DrawTextLayout(Vector2 { X: *x, Y: *y }, l, &b, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                }
            }
            self.dc.SetTransform(&self.base);
        }
        Ok(())
    }

    fn line_segment(&mut self, a: (f32, f32), b: (f32, f32), l: &Line) -> Result<(), String> {
        let style = self.stroke_style(l)?;
        let br = self.brush(l.color)?;
        unsafe {
            self.dc.DrawLine(Vector2 { X: a.0, Y: a.1 }, Vector2 { X: b.0, Y: b.1 }, &br, l.width.max(1.0 / self.k), &style);
        }
        Ok(())
    }
}

/// A path's two ends with the points they come from: ((start, toward start), (end, toward end)).
fn ends(cmds: &[Cmd]) -> Option<(((f32, f32), (f32, f32)), ((f32, f32), (f32, f32)))> {
    let mut pts: Vec<(f32, f32)> = Vec::new();
    // Each command's (control-ish point it leaves from, its end point).
    let mut legs: Vec<((f32, f32), (f32, f32))> = Vec::new();
    for c in cmds {
        match *c {
            Cmd::Move(x, y) => {
                if !legs.is_empty() {
                    break;
                }
                pts.clear();
                pts.push((x, y));
            }
            Cmd::Line(x, y) => {
                if let Some(&p) = pts.last() {
                    legs.push((p, (x, y)));
                }
                pts.push((x, y));
            }
            Cmd::Cubic(a, b, c, d, e, f) => {
                if let Some(&p) = pts.last() {
                    legs.push(((p.0, p.1), (a, b)));
                    legs.push(((c, d), (e, f)));
                }
                pts.push((e, f));
            }
            Cmd::Close => return None,
        }
    }
    let first = legs.first()?;
    let last = legs.last()?;
    Some(((first.0, first.1), (last.1, last.0)))
}

/// Draws slide `index` into `dc` (between its BeginDraw and EndDraw), slide coordinates (DIPs from its top left)
/// mapped by `base`. Text stays text and lines stay lines (printing draws through this into a command list).
/// Leaves the transform at `base`.
pub fn draw_page(dc: &ID2D1DeviceContext, f: &IWICImagingFactory, doc: &Presentation, index: usize, base: &Matrix3x2) -> Result<(), String> {
    let (w, h) = (doc.deck.w, doc.deck.h);
    let factory = unsafe { dc.GetFactory().map_err(err)? };
    let k = (base.M11 * base.M11 + base.M12 * base.M12).sqrt().max(0.01);
    let mut p = Painter { dc, factory, wic: f, doc, base: *base, k, brushes: HashMap::new() };
    unsafe {
        dc.SetTransform(base);
        let white = p.brush(Color::rgb(0xFFFFFF))?;
        dc.FillRectangle(&rect(0.0, 0.0, w, h), &white);
    }
    let (Some(slide), Some(laid)) = (doc.deck.slides.get(index), doc.laid.get(index)) else { return Ok(()) };
    unsafe {
        let page = p.factory.CreateRectangleGeometry(&rect(0.0, 0.0, w, h)).map_err(err)?;
        let page: ID2D1Geometry = page.cast().map_err(err)?;
        dc.PushAxisAlignedClip(&rect(0.0, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
        let drawn = (|| -> Result<(), String> {
            p.fill(&page, &slide.bg, w, h)?;
            for (sh, l) in slide.shapes.iter().zip(laid) {
                let m = mul(&shape_matrix(&sh.xf, false), base);
                match &sh.kind {
                    Kind::Shape { paths, fill, line } => {
                        dc.SetTransform(&m);
                        // One after another, each filled and then drawn round: where two overlap, the later is on top.
                        let mut arrows = true;
                        for path in paths.iter().map(std::slice::from_ref) {
                            if !matches!(fill, Fill::None) {
                                if let Some(g) = p.geometry(path, true)? {
                                    p.fill(&g.cast().map_err(err)?, &shaded(fill, path[0].shade), sh.xf.w, sh.xf.h)?;
                                }
                            }
                            if let Some(line) = line {
                                if let Some(g) = p.geometry(path, false)? {
                                    p.stroke(&g.cast().map_err(err)?, line, if std::mem::take(&mut arrows) { path } else { &[] })?;
                                }
                            }
                        }
                        dc.SetTransform(base);
                    }
                    Kind::Picture { part, crop, clip, line } => {
                        dc.SetTransform(&m);
                        let (pw, ph) = (sh.xf.w, sh.xf.h);
                        match p.geometry(clip, true)? {
                            Some(g) => {
                                let g: ID2D1Geometry = g.cast().map_err(err)?;
                                p.with_clip(&g, pw, ph, |p| p.picture(part.as_deref(), *crop, pw, ph))?;
                                if let Some(line) = line {
                                    p.stroke(&g, line, &[])?;
                                }
                            }
                            None => {
                                p.picture(part.as_deref(), *crop, pw, ph)?;
                                if let Some(line) = line {
                                    let g: ID2D1Geometry = p.factory.CreateRectangleGeometry(&rect(0.0, 0.0, pw, ph)).map_err(err)?.cast().map_err(err)?;
                                    p.stroke(&g, line, &[])?;
                                }
                            }
                        }
                        dc.SetTransform(base);
                    }
                    Kind::Chart(_) => {
                        let Laid::Chart(c) = l else { continue };
                        let frame: ID2D1Geometry = p.factory.CreateRectangleGeometry(&c.frame).map_err(err)?.cast().map_err(err)?;
                        dc.SetTransform(&mul(&translate(c.frame.left, c.frame.top), base));
                        let local: ID2D1Geometry = p.factory.CreateRectangleGeometry(&rect(0.0, 0.0, c.frame.right - c.frame.left, c.frame.bottom - c.frame.top)).map_err(err)?.cast().map_err(err)?;
                        p.fill(&local, &c.fill, c.frame.right - c.frame.left, c.frame.bottom - c.frame.top)?;
                        dc.SetTransform(base);
                        for item in &c.items {
                            match item {
                                chart::Item::Fill(path, col) => {
                                    if let Some(g) = p.geometry(std::slice::from_ref(path), true)? {
                                        let b = p.brush(*col)?;
                                        dc.FillGeometry(&g, &b, None);
                                    }
                                }
                                chart::Item::Stroke(path, line) => {
                                    if let Some(g) = p.geometry(std::slice::from_ref(path), false)? {
                                        let style = p.stroke_style(line)?;
                                        let b = p.brush(line.color)?;
                                        dc.DrawGeometry(&g, &b, line.width.max(1.0 / p.k), &style);
                                    }
                                }
                            }
                        }
                        if let Some(line) = &c.border {
                            p.stroke(&frame, line, &[])?;
                        }
                        for t in &c.text {
                            p.text(t)?;
                        }
                    }
                    Kind::Table(_) => {
                        let Laid::Table(cells) = l else { continue };
                        for c in cells {
                            if !matches!(c.fill, Fill::None) {
                                let g: ID2D1Geometry = p.factory.CreateRectangleGeometry(&c.rect).map_err(err)?.cast().map_err(err)?;
                                p.fill(&g, &c.fill, c.rect.right - c.rect.left, c.rect.bottom - c.rect.top)?;
                            }
                        }
                        for c in cells {
                            let r = c.rect;
                            let sides = [((r.left, r.top), (r.left, r.bottom)), ((r.left, r.top), (r.right, r.top)), ((r.right, r.top), (r.right, r.bottom)), ((r.left, r.bottom), (r.right, r.bottom))];
                            for (b, (a, z)) in c.borders.iter().zip(sides) {
                                if let Some(b) = b {
                                    p.line_segment(a, z, b)?;
                                }
                            }
                        }
                        for c in cells {
                            if let Some(t) = &c.text {
                                p.text(t)?;
                            }
                        }
                    }
                }
                if let Laid::Text(t) = l {
                    p.text(t)?;
                }
            }
            Ok(())
        })();
        dc.SetTransform(base);
        dc.PopAxisAlignedClip();
        drawn
    }
}

/// UTF-16 text's characters, with where each starts.
fn characters(t: &[u16]) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut at = 0;
    char::decode_utf16(t.iter().copied()).map(move |c| {
        let i = at;
        let c = c.unwrap_or('\u{FFFD}');
        at += c.len_utf16();
        (i, c)
    })
}

/// A slide's characters and their boxes (`crate::doctext`), shape by shape in the order the slide draws them: a
/// paragraph's characters, then a line end.
pub fn page_text(doc: &Presentation, index: usize) -> Result<crate::doctext::PageText, String> {
    use crate::doctext::Ch;
    let laid = doc.laid.get(index).ok_or("no such slide")?;
    let mut chars = Vec::new();
    let gap = |c: char| Ch { c, l: 0.0, t: 0.0, r: 0.0, b: 0.0 };
    let mut texts: Vec<&LaidText> = Vec::new();
    for l in laid {
        match l {
            Laid::Text(t) => texts.push(t),
            Laid::Table(cells) => texts.extend(cells.iter().filter_map(|c| c.text.as_ref())),
            Laid::Chart(c) => texts.extend(&c.text),
            Laid::None => {}
        }
    }
    for t in texts {
        for p in &t.paras {
            let before = chars.len();
            let place = |l: &IDWriteTextLayout, i: usize| {
                let (mut px, mut py) = (0.0f32, 0.0f32);
                let mut m = DWRITE_HIT_TEST_METRICS::default();
                unsafe {
                    let _ = l.HitTestTextPosition(i as u32, false, &mut px, &mut py, &mut m);
                }
                m
            };
            let mut push = |c: char, l: f32, top: f32, w: f32, h: f32| {
                let (r, b) = (l + w.max(0.5), top + h);
                let corners = [apply(&t.m, l, top), apply(&t.m, r, top), apply(&t.m, l, b), apply(&t.m, r, b)];
                let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for (x, y) in corners {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                }
                match c {
                    '\u{2028}' => {
                        chars.push(gap('\r'));
                        chars.push(gap('\n'));
                    }
                    c => chars.push(Ch { c, l: x0, t: y0, r: x1, b: y1 }),
                }
            };
            for (i, c) in characters(&p.chars).skip_while(|(i, _)| p.spaced && *i == 0) {
                let m = place(&p.layout, i);
                match p.raised.iter().find(|r| r.at == i) {
                    // Raised text is one character here: its own are in it, as tall as the line.
                    Some(r) => {
                        for (j, c) in characters(&r.chars) {
                            let own = place(&r.layout, j);
                            push(c, p.x + m.left + own.left, p.y + m.top, own.width, m.height);
                        }
                    }
                    None => push(c, p.x + m.left, p.y + m.top, m.width, m.height),
                }
            }
            if chars.len() > before {
                chars.push(gap('\r'));
                chars.push(gap('\n'));
            }
        }
    }
    Ok(crate::doctext::PageText { chars })
}

thread_local! {
    /// The presentation whose text was asked for last: its slides are usually asked for one after another.
    static TEXT_DOC: RefCell<Option<((std::path::PathBuf, u64), Presentation)>> = const { RefCell::new(None) };
}

/// `page_text` of a file, keeping the presentation laid out for the next slide's.
pub fn page_text_of(path: &Path, index: usize) -> Result<crate::doctext::PageText, String> {
    let file = (path.to_path_buf(), crate::engine::stamp(path));
    TEXT_DOC.with(|d| {
        let mut d = d.borrow_mut();
        if d.as_ref().is_none_or(|(f, _)| *f != file) {
            *d = Some((file, open(path)?));
        }
        page_text(&d.as_ref().unwrap().1, index)
    })
}

pub fn decode(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<Decoded, String> {
    let doc = open(path)?;
    let sizes = doc.page_sizes();
    let first = sizes[0];
    let scale = super::pdf::scale_for(&sizes, box_w, box_h);
    let (w, h) = super::pdf::page_pixels(first, scale);
    let px = render(f, &doc, 0, w, h)?;
    let mut d = Decoded::still(w, h, px, first.0 as u32, first.1 as u32, None);
    d.vector = true;
    d.pages = sizes.len() as u32;
    d.page_sizes = sizes;
    d.page_scale = scale;
    Ok(d)
}

/// One slide as large as a page renders (copy image and the wallpaper take the slide on the bar).
pub fn render_page_of(f: &IWICImagingFactory, path: &Path, index: usize) -> Result<(u32, u32, Vec<u8>), String> {
    let doc = open(path)?;
    let sizes = doc.page_sizes();
    let size = *sizes.get(index).ok_or("no such slide")?;
    let (w, h) = super::pdf::page_pixels(size, VECTOR_MAX_EDGE as f64 / size.0.max(size.1) as f64);
    Ok((w, h, render(f, &doc, index, w, h)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wic() -> IWICImagingFactory {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    fn deck() -> Presentation {
        let s1 = model::tests::slide(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Hello slides</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:nvSpPr><p:cNvPr id="5" name="S"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="952500" y="3810000"/><a:ext cx="1905000" cy="952500"/></a:xfrm><a:prstGeom prst="roundRect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></p:spPr></p:sp>"#,
        );
        let s2 = model::tests::slide(r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Point one</a:t></a:r></a:p><a:p><a:r><a:t>Point two</a:t></a:r></a:p></p:txBody></p:sp>"#);
        open_bytes(model::tests::package(&[s1, s2], &[])).unwrap()
    }

    #[test]
    fn draws_slides_with_their_shapes_and_text() {
        let d = deck();
        assert_eq!(d.page_sizes(), vec![(1280.0, 720.0); 2]);
        let px = render(&wic(), &d, 0, 320, 180).unwrap();
        let at = |x: usize, y: usize| &px[(y * 320 + x) * 4..(y * 320 + x) * 4 + 4];
        // The red rounded box (BGRA), the master's accent band along the foot, dark title text, white elsewhere.
        assert_eq!(at(50, 112), [0, 0, 255, 255]);
        assert_eq!(at(160, 176)[..3], [0xC4, 0x72, 0x44]);
        assert!(px.chunks_exact(4).take(320 * 60).any(|p| p[0] < 80));
        assert_eq!(at(300, 100), [255, 255, 255, 255]);
    }

    #[test]
    fn raised_text_stands_off_the_line_and_is_copied_in_place() {
        let s = model::tests::slide(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="5" name="S"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="9525000" cy="952500"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr baseline="30000"/><a:t>a</a:t></a:r><a:r><a:t>mc</a:t></a:r><a:r><a:rPr baseline="30000"/><a:t>12</a:t></a:r><a:r><a:t>, H</a:t></a:r><a:r><a:rPr baseline="-25000"/><a:t>2</a:t></a:r><a:r><a:t>O</a:t></a:r></a:p></p:txBody></p:sp>"#,
        );
        let d = open_bytes(model::tests::package(&[s], &[])).unwrap();
        let t = page_text(&d, 0).unwrap();
        assert_eq!(t.text(0, t.len()), "amc12, H2O\r\n");
        assert!(t.chars[..10].windows(2).all(|w| w[0].l < w[1].l + 0.01 && w[0].r <= w[1].l + 1.0), "one after another");
        let Laid::Text(l) = d.laid[0].last().unwrap() else { panic!() };
        let p = &l.paras[0];
        let line = first_baseline(&p.layout).unwrap();
        let mut shift = Vec::new();
        for r in &p.raised {
            let mut obj = None;
            unsafe { p.layout.GetInlineObject(r.at as u32, &mut obj, None).unwrap() };
            let m = unsafe { obj.unwrap().GetMetrics().unwrap() };
            shift.push(m.baseline - first_baseline(&r.layout).unwrap());
        }
        assert!(shift[0] > 5.0 && shift[1] > 5.0 && shift[2] < -4.0, "{shift:?} on {line}");
    }

    /// A text box 700 wide at the slide's corner with no insets, holding these paragraphs: each one's line starts (first
    /// letters) across, and the box's text.
    fn starts(paras: &str) -> (Vec<Vec<f32>>, String) {
        let s = model::tests::slide(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="5" name="S"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="6667500" cy="952500"/></a:xfrm></p:spPr><p:txBody><a:bodyPr lIns="0" tIns="0" rIns="0" bIns="0"/><a:lstStyle/>{paras}</p:txBody></p:sp>"#
        ));
        let d = open_bytes(model::tests::package(&[s], &[])).unwrap();
        let Laid::Text(l) = d.laid[0].last().unwrap() else { panic!() };
        let at = l.paras.iter().map(|p| {
            let mut from = 0;
            tabs::line_metrics(&p.layout)
                .iter()
                .map(|m| {
                    let first = from + usize::from(from == 0 && p.spaced);
                    from += m.length as usize;
                    p.x + tabs::x_at(&p.layout, first, false)
                })
                .collect()
        });
        let t = page_text(&d, 0).unwrap();
        (at.collect(), t.text(0, t.len()))
    }

    #[test]
    fn a_hanging_indent_starts_the_first_line_before_the_others() {
        // 914400 = 96, 457200 = 48.
        let para = |props: &str, t: &str| format!(r#"<a:p><a:pPr {props}><a:buNone/></a:pPr><a:r><a:t>{t}</a:t></a:r></a:p>"#);
        let words = "hanging words ".repeat(20);
        let (at, text) = starts(&(para(r#"marL="914400" indent="-457200""#, &words) + &para(r#"marL="914400" indent="-457200""#, &"A".repeat(200)) + &para(r#"marL="914400" indent="457200""#, &words) + &para(r#"marL="914400" indent="-457200""#, "short")));
        for (p, first) in at.iter().zip([48.0, 48.0, 144.0, 48.0]) {
            assert!((p[0] - first).abs() < 1.0, "{at:?}");
            assert!(p[1..].iter().all(|x| (x - 96.0).abs() < 1.0), "{at:?}");
        }
        assert!(at[..3].iter().all(|p| p.len() > 2) && at[3].len() == 1, "{at:?}");
        assert!(text.starts_with("hanging words hanging"));
    }

    #[test]
    fn tabs_go_to_the_stops_a_paragraph_sets_and_its_indents_edge() {
        let para = |props: &str, stops: &str, t: &str| format!(r#"<a:p><a:pPr {props}><a:buNone/>{stops}</a:pPr><a:r><a:t>{t}</a:t></a:r></a:p>"#);
        let x = |props: &str, stops: &str, n: usize| {
            let s = model::tests::slide(&format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="5" name="S"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="6667500" cy="952500"/></a:xfrm></p:spPr><p:txBody><a:bodyPr lIns="0" tIns="0" rIns="0" bIns="0"/><a:lstStyle/>{}</p:txBody></p:sp>"#,
                para(props, stops, &format!("[1]\t{}", "meaning ".repeat(n)))
            ));
            let t = page_text(&open_bytes(model::tests::package(&[s], &[])).unwrap(), 0).unwrap();
            assert!(t.text(0, t.len()).starts_with("[1]\tmeaning"));
            t.chars[4].l
        };
        let hang = r#"marL="1371600" indent="-1371600""#;
        for n in [1, 40] {
            for (props, stops, to) in [
                (hang, "", 144.0),
                (hang, r#"<a:tabLst><a:tab pos="914400" algn="l"/></a:tabLst>"#, 96.0),
                (hang, r#"<a:tabLst><a:tab pos="2743200" algn="l"/></a:tabLst>"#, 144.0),
                ("", r#"<a:tabLst><a:tab pos="2743200" algn="l"/></a:tabLst>"#, 288.0),
                ("", "", 96.0),
                (r#"defTabSz="1828800""#, "", 192.0),
            ] {
                let at = x(props, stops, n);
                assert!((at - to).abs() < 1.0, "{n} {props} {stops}: {at}, not {to}");
            }
        }
    }

    #[test]
    fn hidden_shapes_empty_fallbacks_and_inherited_pictures() {
        let mc = r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;
        let sp = |extra: &str, name: &str| format!(r#"<p:sp><p:nvSpPr><p:cNvPr id="5" name="S" {extra}/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="952500"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{name}</a:t></a:r></a:p></p:txBody></p:sp>"#);
        let s = model::tests::slide(&format!(r#"{}<mc:AlternateContent {mc}><mc:Choice Requires="p14">{}</mc:Choice><mc:Fallback/></mc:AlternateContent>"#, sp(r#"hidden="1""#, "HIDDEN"), sp("", "CHOICE")));
        let d = open_bytes(model::tests::package(&[s], &[])).unwrap();
        let t = page_text(&d, 0).unwrap();
        assert_eq!(t.text(0, t.len()).trim(), "CHOICE");
    }

    #[test]
    fn slides_give_their_text_in_order_with_boxes() {
        let d = deck();
        let t = page_text(&d, 1).unwrap();
        assert_eq!(t.text(0, t.len()), "Point one\r\nPoint two\r\n");
        let p = t.chars.iter().find(|c| c.c == 'P').unwrap();
        // Body placeholder at x 88 + 24 margin (bullet hangs in it) + 9.6 inset.
        assert!((p.l - 121.6).abs() < 2.0, "{}", p.l);
        let t0 = page_text(&d, 0).unwrap();
        assert!(t0.text(0, t0.len()).starts_with("Hello slides"));
    }

    #[test]
    fn arrowheads_find_their_ends() {
        let e = ends(&[Cmd::Move(0.0, 0.0), Cmd::Line(10.0, 0.0), Cmd::Line(10.0, 5.0)]).unwrap();
        assert_eq!(e, (((0.0, 0.0), (10.0, 0.0)), ((10.0, 5.0), (10.0, 0.0))));
        assert!(ends(&[Cmd::Move(0.0, 0.0), Cmd::Line(1.0, 1.0), Cmd::Close]).is_none());
    }

    /// `LOOKER_PPTX=<a.pptx>|<b.pptx> LOOKER_PPTX_OUT=<dir> cargo test -- --ignored --nocapture renders_powerpoint_files`:
    /// every slide of each as a PNG.
    #[test]
    #[ignore]
    fn renders_powerpoint_files() {
        let files = std::env::var("LOOKER_PPTX").expect("LOOKER_PPTX");
        let out = std::path::PathBuf::from(std::env::var("LOOKER_PPTX_OUT").unwrap_or_else(|_| std::env::temp_dir().display().to_string()));
        let f = wic();
        for file in files.split('|') {
            let t = std::time::Instant::now();
            let doc = match open(Path::new(file)) {
                Ok(d) => d,
                Err(e) => {
                    println!("{file}: {e}");
                    continue;
                }
            };
            let sizes = doc.page_sizes();
            println!("{file}: {} slides, read and laid out in {:?}", sizes.len(), t.elapsed());
            let stem = Path::new(file).file_stem().unwrap().to_string_lossy().to_string();
            for (i, s) in sizes.iter().enumerate().take(60) {
                let (w, h) = (s.0 as u32, s.1 as u32);
                let px = render(&f, &doc, i, w, h).unwrap();
                let img = image::RgbaImage::from_fn(w, h, |x, y| {
                    let o = ((y * w + x) * 4) as usize;
                    image::Rgba([px[o + 2], px[o + 1], px[o], 255])
                });
                img.save(out.join(format!("{stem}-s{}.png", i + 1))).unwrap();
            }
        }
    }
}
