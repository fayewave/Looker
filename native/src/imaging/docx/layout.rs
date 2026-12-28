//! A read document laid out into pages: each paragraph is one DirectWrite text layout at its column's width
//! (indents, alignment, line spacing, runs' fonts), split between pages at line boundaries with Word's widow
//! and keep-with-next rules; tables row by row (a row that doesn't fit is split between its lines, unless it says
//! not to; header rows repeat); headers and footers per page with their page numbers. The result is a list of things to draw per page (`Item`), drawn by
//! `super::render`.
//!
//! What DirectWrite has no word for is done with inline objects (`Spacer`): a first-line indent, the space a
//! list label or a tab takes, pictures in the line, and super/subscript (a smaller layout drawn raised).

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{BOOL, HSTRING, IUnknown, Interface, Ref, Result as WinResult, implement, w};

use super::model::*;

/// Past this the rest of the document is left off (a runaway layout, or a document no one reads in a viewer).
const MAX_PAGES: usize = 3000;
const INF: f32 = 1.0e7;
/// The object replacement character: where an inline object sits in a layout's text.
const OBJ: u16 = 0xFFFC;

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn range(start: usize, len: usize) -> DWRITE_TEXT_RANGE {
    DWRITE_TEXT_RANGE { startPosition: start as u32, length: len as u32 }
}

// --- What a page draws ------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Item {
    /// Text `at` (an index into `Laid::texts`) with its layout's top left at (x, y); clipped to a band of
    /// the page when the paragraph is split between pages.
    Text { at: usize, x: f32, y: f32, clip: Option<(f32, f32)> },
    Fill { x: f32, y: f32, w: f32, h: f32, color: u32 },
    Line { x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: u32 },
    Image { pic: Pic, behind: bool },
    /// A tab's dot leader along a baseline.
    Dots { x0: f32, x1: f32, y: f32, size: f32, color: u32 },
}

impl Item {
    fn moved(&self, dx: f32, dy: f32) -> Item {
        match self.clone() {
            Item::Text { at, x, y, clip } => Item::Text { at, x: x + dx, y: y + dy, clip: clip.map(|(a, b)| (a + dy, b + dy)) },
            Item::Fill { x, y, w, h, color } => Item::Fill { x: x + dx, y: y + dy, w, h, color },
            Item::Line { x0, y0, x1, y1, width, color } => Item::Line { x0: x0 + dx, y0: y0 + dy, x1: x1 + dx, y1: y1 + dy, width, color },
            Item::Image { pic, behind } => Item::Image { pic: pic.moved(dx, dy, 1.0), behind },
            Item::Dots { x0, x1, y, size, color } => Item::Dots { x0: x0 + dx, x1: x1 + dx, y: y + dy, size, color },
        }
    }
    /// The y an item is sorted into a line by (relative items of a paragraph).
    fn y(&self) -> f32 {
        match self {
            Item::Text { y, .. } | Item::Fill { y, .. } | Item::Dots { y, .. } => *y,
            Item::Image { pic, .. } => pic.y,
            Item::Line { y0, .. } => *y0,
        }
    }
}

pub struct Page {
    pub w: f32,
    pub h: f32,
    pub items: Vec<Item>,
}

/// A layout and the colours its ranges are drawn in (brushes belong to a render target, so they're set
/// when a page is drawn).
pub struct Text {
    pub layout: IDWriteTextLayout,
    /// (start, length, 0xRRGGBB): ranges not drawn in black.
    pub colors: Vec<(u32, u32, u32)>,
    /// Superscripts' and subscripts' own layouts (drawn by their inline objects) and their colours.
    pub nested: Vec<(IDWriteTextLayout, u32)>,
    /// The layout's characters (for selecting and copying), and what each inline object stands for in them: a
    /// tab, a superscript's text, nothing for an indent or a picture.
    pub chars: Vec<u16>,
    pub objects: Vec<(usize, String)>,
    /// A list label (its text runs on into the paragraph's, with no line end between).
    pub label: bool,
}

fn object_texts(b: &Building) -> Vec<(usize, String)> {
    b.objects
        .iter()
        .map(|(at, o)| {
            let s = match o {
                Obj::Tab { .. } => "\t".to_string(),
                Obj::Raised(t, _) => t.clone(),
                Obj::Space(_) | Obj::Image(_) => String::new(),
            };
            (*at, s)
        })
        .collect()
}

pub struct Laid {
    pub pages: Vec<Page>,
    pub texts: Vec<Text>,
}

// --- Inline objects ---------------------------------------------------------------------------------

#[implement(IDWriteInlineObject)]
struct Spacer {
    w: f32,
    h: f32,
    base: f32,
    nested: Option<IDWriteTextLayout>,
    /// Never a line break either side (a superscript belongs to its word, a hanging indent to the first).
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

fn spacer(w: f32, h: f32, base: f32) -> IDWriteInlineObject {
    // (A hanging indent's belongs to the first word, however long that is.)
    Spacer { w, h, base, nested: None, glue: w < 0.0 }.into()
}

/// A paragraph that wraps with more tabs than this keeps DirectWrite's (each takes a layout of its own to place).
const MAX_WRAPPED_TABS: usize = 40;

// --- Building a paragraph ---------------------------------------------------------------------------

enum Obj {
    /// Fixed room (a first-line indent, the room a label takes); less than none for a hanging indent, which DirectWrite
    /// has no other word for: the first line's text starts before the layout's edge, and has that much more room.
    Space(f32),
    /// A tab: its width is worked out from the stops.
    Tab { props: RunProps },
    Image(Image),
    /// Super/subscript text, drawn by its own layout.
    Raised(String, RunProps),
}

struct Building {
    text: Vec<u16>,
    runs: Vec<(usize, usize, RunProps)>,
    objects: Vec<(usize, Obj)>,
    has_break: bool,
}

/// A paragraph laid out at its column's width, its pieces relative to its layout's top left.
pub(super) struct Built {
    text: usize,
    /// (top, height, baseline) per line.
    lines: Vec<(f32, f32, f32)>,
    height: f32,
    /// Pictures, highlights and dot leaders, relative to the layout.
    extras: Vec<Item>,
    /// The list label's text and its position relative to the layout.
    label: Option<(usize, f32, f32)>,
    floats: Vec<Image>,
    /// The layout's left edge in the column, and how far its right one is from the column's.
    left: f32,
    right: f32,
}

pub(super) struct Engine<'d> {
    dw: IDWriteFactory,
    fonts: Option<IDWriteFontCollection>,
    families: HashMap<String, HSTRING>,
    doc: &'d Document,
    texts: Vec<Text>,
    /// The page a header or footer is laid out for: its number, the section's way of writing it, and how many there are.
    page_no: Option<(i64, String, usize)>,
    /// The shading of the table cell being laid out.
    paper: Option<u32>,
    /// The text column's height on the current page: pictures taller than it are shrunk.
    column_h: f32,
    /// The section's document grid pitch.
    grid: Option<f32>,
}

impl<'d> Engine<'d> {
    pub fn new(doc: &'d Document) -> Result<Self, String> {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)? };
        let mut fonts = None;
        unsafe {
            let _ = dw.GetSystemFontCollection(&mut fonts, false);
        }
        Ok(Engine { dw, fonts, families: HashMap::new(), doc, texts: Vec::new(), page_no: None, paper: None, column_h: 900.0, grid: None })
    }

    /// The family to ask DirectWrite for: the document's, or a stand-in when it isn't installed (Aptos and
    /// other cloud fonts Office downloads on demand).
    fn family(&mut self, name: Option<&str>) -> HSTRING {
        let name = name.unwrap_or("Calibri").trim();
        if let Some(h) = self.families.get(name) {
            return h.clone();
        }
        let installed = |n: &str| -> bool {
            let Some(c) = &self.fonts else { return true };
            let (mut i, mut exists) = (0u32, BOOL(0));
            unsafe { c.FindFamilyName(&HSTRING::from(n), &mut i, &mut exists).is_ok() && exists.as_bool() }
        };
        let lower = name.to_ascii_lowercase();
        let pick = if installed(name) {
            name.to_string()
        } else if lower.contains("mono") || lower.contains("courier") || lower.contains("consol") || lower.contains("code") {
            "Consolas".into()
        } else if lower.contains("serif") && !lower.contains("sans") || ["times", "garamond", "georgia", "cambria", "book", "minion", "palatino"].iter().any(|s| lower.contains(s)) {
            "Cambria".into()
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

    fn format(&mut self, r: &RunProps) -> Result<IDWriteTextFormat, String> {
        let fam = self.family(r.font.as_deref());
        unsafe {
            self.dw
                .CreateTextFormat(
                    &fam,
                    None,
                    if r.bold == Some(true) { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    if r.italic == Some(true) { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
                    DWRITE_FONT_STRETCH_NORMAL,
                    r.size_px().max(1.0),
                    w!("en-us"),
                )
                .map_err(err)
        }
    }

    /// Formats a range of a layout as a run says.
    fn style_range(&mut self, l: &IDWriteTextLayout, start: usize, len: usize, r: &RunProps) -> Result<(), String> {
        let rg = range(start, len);
        let fam = self.family(r.font.as_deref());
        unsafe {
            l.SetFontFamilyName(&fam, rg).map_err(err)?;
            l.SetFontSize(r.size_px().max(1.0), rg).map_err(err)?;
            l.SetFontWeight(if r.bold == Some(true) { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL }, rg).map_err(err)?;
            l.SetFontStyle(if r.italic == Some(true) { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL }, rg).map_err(err)?;
            l.SetUnderline(r.underline == Some(true), rg).map_err(err)?;
            l.SetStrikethrough(r.struck(), rg).map_err(err)?;
        }
        Ok(())
    }

    fn field_text(&self, f: Field) -> String {
        let Some((page, fmt, pages)) = &self.page_no else { return "1".into() };
        match f {
            Field::Page(own) => format_number(*page, own.unwrap_or(fmt)),
            Field::Pages => pages.to_string(),
        }
    }

    /// The colour a run is drawn in: its own, else black, or white on something dark.
    fn ink(&self, r: &RunProps, p: &ParaProps) -> u32 {
        r.color.flatten().unwrap_or_else(|| {
            let back = r.back().or(p.shading.flatten()).or(self.paper).unwrap_or(0xFFFFFF);
            let light = ((back >> 16 & 255) * 76 + (back >> 8 & 255) * 151 + (back & 255) * 29) >> 8;
            if light <= 62 { 0xFFFFFF } else { 0 }
        })
    }

    fn colors_of(&self, b: &Building, p: &ParaProps) -> Vec<(u32, u32, u32)> {
        b.runs.iter().map(|(s, n, r)| (*s as u32, *n as u32, self.ink(r, p))).filter(|c| c.2 != 0).collect()
    }

    fn assemble(&self, p: &Para, lead: f32) -> Building {
        let mut b = Building { text: Vec::new(), runs: Vec::new(), objects: Vec::new(), has_break: false };
        if lead.abs() > 0.5 {
            b.objects.push((0, Obj::Space(lead)));
            b.text.push(OBJ);
        }
        for i in &p.inlines {
            match i {
                Inline::Text(_, r) | Inline::Field(_, r) if r.vert.flatten().is_some() => {
                    let t = match i {
                        Inline::Field(f, _) => self.field_text(*f),
                        Inline::Text(t, _) => t.clone(),
                        _ => String::new(),
                    };
                    b.objects.push((b.text.len(), Obj::Raised(t, r.clone())));
                    b.runs.push((b.text.len(), 1, r.clone()));
                    b.text.push(OBJ);
                }
                Inline::Text(t, r) => {
                    let start = b.text.len();
                    b.text.extend(t.encode_utf16().map(|c| if c == 9 { 32 } else { c }));
                    b.runs.push((start, b.text.len() - start, r.clone()));
                }
                Inline::Field(f, r) => {
                    let start = b.text.len();
                    b.text.extend(self.field_text(*f).encode_utf16());
                    b.runs.push((start, b.text.len() - start, r.clone()));
                }
                Inline::Tab(r) => {
                    b.objects.push((b.text.len(), Obj::Tab { props: r.clone() }));
                    b.runs.push((b.text.len(), 1, r.clone()));
                    b.text.push(OBJ);
                }
                Inline::LineBreak(r) => {
                    b.runs.push((b.text.len(), 1, r.clone()));
                    b.text.push(0x2028);
                    b.has_break = true;
                }
                Inline::Image(img) => {
                    if !matches!(img.place, Place::Absolute { .. }) {
                        b.objects.push((b.text.len(), Obj::Image(img.clone())));
                        b.text.push(OBJ);
                    }
                }
            }
        }
        b
    }

    /// One layout of a built paragraph; `tabs` = each tab's width (None: tabs as plain tab characters).
    fn layout_of(&mut self, p: &Para, b: &Building, width: f32, tabs: Option<&[(f32, bool)]>) -> Result<(IDWriteTextLayout, Vec<(IDWriteTextLayout, u32)>), String> {
        let fmt = self.format(&p.mark)?;
        let mut text = b.text.clone();
        let mut tab_i = 0;
        for (at, o) in &b.objects {
            if matches!(o, Obj::Tab { .. }) && tabs.is_none() {
                text[*at] = 9;
            }
        }
        unsafe {
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK).map_err(err)?;
            fmt.SetIncrementalTabStop(self.doc.default_tab).map_err(err)?;
        }
        let l = unsafe { self.dw.CreateTextLayout(&text, &fmt, width.max(4.0), INF).map_err(err)? };
        for (s, n, r) in &b.runs {
            self.style_range(&l, *s, *n, r)?;
        }
        let mut nested = Vec::new();
        for (at, o) in &b.objects {
            let obj = match o {
                Obj::Space(w) => spacer(*w, 0.0, 0.0),
                Obj::Tab { props } => {
                    let Some(widths) = tabs else { continue };
                    let w = widths.get(tab_i).map_or(0.0, |t| t.0);
                    tab_i += 1;
                    let s = props.size_px();
                    spacer(w, s * 0.3, s * 0.3)
                }
                Obj::Image(img) => {
                    let k = (width / img.w).min(self.column_h.max(50.0) / img.h).min(1.0);
                    spacer(img.w * k, img.h * k, img.h * k)
                }
                Obj::Raised(t, r) => {
                    let main = pt(r.size.unwrap_or(11.0));
                    let rf = self.format(r)?;
                    let u: Vec<u16> = t.encode_utf16().collect();
                    let sl = unsafe { self.dw.CreateTextLayout(&u, &rf, INF, INF).map_err(err)? };
                    self.style_range(&sl, 0, u.len(), r)?;
                    let mut m = DWRITE_TEXT_METRICS::default();
                    unsafe { sl.GetMetrics(&mut m).map_err(err)? };
                    let base = first_baseline(&sl).unwrap_or(m.height * 0.8);
                    let (h, b2) = match r.vert.flatten() {
                        Some(Vert::Super) => (m.height + main * 0.33, base + main * 0.33),
                        _ => (m.height, (base - main * 0.14).max(1.0)),
                    };
                    nested.push((sl.clone(), self.ink(r, &p.props)));
                    Spacer { w: m.widthIncludingTrailingWhitespace, h, base: b2, nested: Some(sl), glue: true }.into()
                }
            };
            unsafe { l.SetInlineObject(&obj, range(*at, 1)).map_err(err)? };
        }
        let align = match p.props.align.unwrap_or_default() {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            Align::Justify => DWRITE_TEXT_ALIGNMENT_JUSTIFIED,
        };
        unsafe {
            l.SetTextAlignment(align).map_err(err)?;
            // (Leading is then the right.)
            if p.props.rtl == Some(true) {
                l.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT).map_err(err)?;
            }
        }
        self.line_spacing(&l, p.props.line)?;
        if let Some(pitch) = self.grid.filter(|_| p.props.snap != Some(false) && !matches!(p.props.line, Some(LineRule::Exact(_)))) {
            snap_to_grid(&l, pitch)?;
        }
        Ok((l, nested))
    }

    fn line_spacing(&self, l: &IDWriteTextLayout, rule: Option<LineRule>) -> Result<(), String> {
        let Some(rule) = rule else { return Ok(()) };
        let l3: IDWriteTextLayout3 = match l.cast() {
            Ok(l3) => l3,
            Err(_) => return Ok(()),
        };
        let spacing = match rule {
            LineRule::Auto(k) if (k - 1.0).abs() < 0.01 => return Ok(()),
            LineRule::Auto(k) => DWRITE_LINE_SPACING { method: DWRITE_LINE_SPACING_METHOD_PROPORTIONAL, height: k, baseline: k, leadingBefore: 0.0, fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT },
            LineRule::Exact(h) => DWRITE_LINE_SPACING { method: DWRITE_LINE_SPACING_METHOD_UNIFORM, height: h.max(1.0), baseline: h.max(1.0) * 0.8, leadingBefore: 0.0, fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT },
            LineRule::AtLeast(h) => {
                // DirectWrite has no "at least": lines shorter than it are made that tall, the rest left.
                let lines = line_metrics(l);
                let tallest = lines.iter().map(|m| m.height).fold(0.0, f32::max);
                if tallest >= h {
                    return Ok(());
                }
                let descent = lines.first().map_or(h * 0.2, |m| m.height - m.baseline);
                DWRITE_LINE_SPACING { method: DWRITE_LINE_SPACING_METHOD_UNIFORM, height: h, baseline: h - descent, leadingBefore: 0.0, fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT }
            }
        };
        unsafe { l3.SetLineSpacing(&spacing).map_err(err) }
    }

    /// Each tab's width from the paragraph's stops (Word's measure: from the column's left edge), and whether dots fill it,
    /// worked out on a one-line layout, or line by line when the paragraph wraps or breaks lines. None: plain tabs then.
    fn tab_widths(&mut self, p: &Para, b: &Building, left: f32, width: f32) -> Result<Option<Vec<(f32, bool)>>, String> {
        let tabs: Vec<usize> = b.objects.iter().filter(|(_, o)| matches!(o, Obj::Tab { .. })).map(|(at, _)| *at).collect();
        if tabs.is_empty() || p.props.rtl == Some(true) {
            return Ok(None);
        }
        // Measured left aligned.
        let unaligned = Para { props: ParaProps { align: Some(Align::Left), ..p.props.clone() }, mark: p.mark.clone(), ..Default::default() };
        if !b.has_break {
            // On one endless line: where each tab starts with no room taken yet.
            let (l, _) = self.layout_of(&unaligned, b, INF, Some(&vec![(0.0, false); tabs.len()]))?;
            let mut end_m = DWRITE_TEXT_METRICS::default();
            unsafe { l.GetMetrics(&mut end_m).map_err(err)? };
            let end = end_m.widthIncludingTrailingWhitespace;
            let mut widths = Vec::with_capacity(tabs.len());
            // `shift`: how far the tabs so far have moved what follows them.
            let mut shift = 0.0;
            for (i, &at) in tabs.iter().enumerate() {
                let x = x_at(&l, at, false);
                let next = tabs.get(i + 1).map_or(end, |&n| x_at(&l, n, false));
                let t = self.tab_to_stop(&p.props, left, x + shift + left, (next - x).max(0.0));
                shift += t.0;
                widths.push(t);
            }
            if end + shift <= width + 1.0 {
                return Ok(Some(widths));
            }
        }
        if tabs.len() > MAX_WRAPPED_TABS {
            return Ok(None);
        }
        // Each in turn, on the line it's on once those before it have their widths.
        let mut widths = vec![(0.0, false); tabs.len()];
        for (i, &at) in tabs.iter().enumerate() {
            let (l, _) = self.layout_of(&unaligned, b, width, Some(&widths))?;
            let mut line_end = 0;
            for m in line_metrics(&l) {
                line_end += m.length as usize;
                if line_end > at {
                    break;
                }
            }
            let x = x_at(&l, at, false);
            let next = match tabs.get(i + 1) {
                Some(&n) if n < line_end => x_at(&l, n, false),
                _ => x_at(&l, line_end.max(at + 1) - 1, true),
            };
            let seg = (next - x).max(0.0);
            let (w, dots) = self.tab_to_stop(&p.props, left, x + left, seg);
            // (One past the edge ends its line; before a right-hand stop the text after it still has to fit.)
            let room = if self.stop_after(&p.props, left, x + left).is_some_and(|s| s.kind != TabKind::Left) { width - x - seg } else { width - x };
            widths[i] = (w.min(room - 0.05).max(0.0), dots);
        }
        Ok(Some(widths))
    }

    /// The paragraph's own stop after `here`: one it sets, or a hanging indent's edge.
    fn stop_after(&self, pr: &ParaProps, left: f32, here: f32) -> Option<Tab> {
        let set = pr.tabs.iter().flatten().find(|s| s.kind != TabKind::Clear && s.pos > here + 0.5).cloned();
        let hung = pr.first.unwrap_or(0.0) < 0.0 && here < left - 0.5 && set.as_ref().is_none_or(|s| s.pos > left);
        if hung { Some(Tab { pos: left, kind: TabKind::Left, dots: false }) } else { set }
    }

    /// How wide a tab at `here` is with `seg` of text after it, and whether dots fill it.
    fn tab_to_stop(&self, pr: &ParaProps, left: f32, here: f32, seg: f32) -> (f32, bool) {
        let def = self.doc.default_tab.max(6.0);
        let (to, dots) = match self.stop_after(pr, left, here) {
            Some(s) => (
                match s.kind {
                    TabKind::Right => s.pos - seg,
                    TabKind::Center => s.pos - seg / 2.0,
                    _ => s.pos,
                },
                s.dots,
            ),
            None => (((here / def).floor() + 1.0) * def, false),
        };
        ((to - here).max(0.0), dots)
    }

    /// Lays a paragraph out in a column `column` wide.
    pub fn build(&mut self, p: &Para, column: f32) -> Result<Built, String> {
        let pr = &p.props;
        let left = pr.left.unwrap_or(0.0).max(-column / 2.0);
        let right = pr.right.unwrap_or(0.0).max(-column / 2.0);
        let first = pr.first.unwrap_or(0.0);
        let width = (column - left - right).max(12.0);
        // The label sits at the first line's start; the text after it starts at the next tab stop (the
        // hanging indent's edge when it's past the label), or right after it with a space suffix.
        let rtl = pr.rtl == Some(true);
        let mut label = None;
        // (A hanging indent: the first line starts that far before the others.)
        let mut lead = if p.inlines.is_empty() { first.max(0.0) } else { first };
        if let Some((t, r)) = &p.label {
            let lp = Para { mark: r.clone(), inlines: vec![Inline::Text(t.clone(), r.clone())], props: ParaProps { shading: pr.shading, ..Default::default() }, ..Default::default() };
            let b = self.assemble(&lp, 0.0);
            let (ll, nested) = self.layout_of(&lp, &b, INF, None)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe { ll.GetMetrics(&mut m).map_err(err)? };
            let lx = first; // relative to the text's left edge
            let label_end = lx + m.widthIncludingTrailingWhitespace;
            let start = if t.ends_with(' ') {
                label_end
            } else if label_end <= 0.5 && first < 0.0 {
                0.0
            } else {
                let def = self.doc.default_tab.max(6.0);
                let abs = left + label_end;
                let stop = pr.tabs.iter().flatten().find(|s| s.kind != TabKind::Clear && s.pos > abs + 0.5).map(|s| s.pos);
                stop.unwrap_or(((abs / def).floor() + 1.0) * def) - left
            };
            lead = start.max(0.0);
            let base = first_baseline(&ll).unwrap_or(0.0);
            let lx = if rtl { width - label_end } else { lx };
            self.texts.push(Text { layout: ll, colors: self.colors_of(&b, &lp.props), nested, chars: b.text.clone(), objects: object_texts(&b), label: true });
            label = Some((self.texts.len() - 1, lx, base));
        }
        let b = self.assemble(p, lead);
        let tabs = self.tab_widths(p, &b, left, width)?;
        let (l, nested) = self.layout_of(p, &b, width, tabs.as_deref())?;
        let metrics = line_metrics(&l);
        let mut lines = Vec::with_capacity(metrics.len());
        let mut top = 0.0;
        for m in &metrics {
            lines.push((top, m.height, m.baseline));
            top += m.height;
        }
        if lines.is_empty() {
            let h = pt(p.mark.size.unwrap_or(11.0)) * 1.2;
            lines.push((0.0, h, h * 0.8));
            top = h;
        }
        // Where each line starts in the text, to find the line an object is on.
        let mut starts = Vec::with_capacity(metrics.len());
        let mut at = 0usize;
        for m in &metrics {
            starts.push(at);
            at += m.length as usize;
        }
        let line_of = |pos: usize| starts.iter().rposition(|&s| s <= pos).unwrap_or(0);
        let hit = |pos: usize| -> f32 {
            let (mut x, mut y) = (0.0, 0.0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                let _ = l.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut m);
            }
            m.left
        };
        let mut extras = Vec::new();
        // Highlights first, so they draw under the pictures (and the text, drawn after all extras).
        for (s, n, r) in &b.runs {
            let Some(color) = r.back() else { continue };
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); 64];
            let mut count = 0u32;
            unsafe {
                if l.HitTestTextRange(*s as u32, *n as u32, 0.0, 0.0, Some(&mut hits), &mut count).is_err() {
                    // (More lines than there was room for: it says how many.)
                    hits.resize((count as usize).clamp(64, 100_000), DWRITE_HIT_TEST_METRICS::default());
                    if l.HitTestTextRange(*s as u32, *n as u32, 0.0, 0.0, Some(&mut hits), &mut count).is_err() {
                        continue;
                    }
                }
            }
            for h in hits.iter().take(count as usize) {
                extras.push(Item::Fill { x: h.left, y: h.top, w: h.width, h: h.height, color });
            }
        }
        let mut tab_i = 0;
        for (at, o) in &b.objects {
            match o {
                Obj::Image(img) => {
                    let k = (width / img.w).min(self.column_h.max(50.0) / img.h).min(1.0);
                    let li = line_of(*at);
                    let (lt, _, lb) = lines[li];
                    let (x, y) = (hit(*at), lt + lb - img.h * k);
                    extras.extend(img.pics.iter().map(|p| Item::Image { pic: p.moved(x, y, k), behind: false }));
                }
                Obj::Tab { props } => {
                    let (w, dots) = tabs.as_ref().and_then(|t| t.get(tab_i)).copied().unwrap_or_default();
                    tab_i += 1;
                    if dots && w > 8.0 {
                        let li = line_of(*at);
                        let (lt, _, lb) = lines[li];
                        let x = hit(*at);
                        let size = (props.size_px() * 0.09).max(0.8);
                        extras.push(Item::Dots { x0: x + 3.0, x1: x + w - 3.0, y: lt + lb - size, size, color: self.ink(props, pr) });
                    }
                }
                _ => {}
            }
        }
        let floats = p.inlines.iter().filter_map(|i| if let Inline::Image(img) = i { matches!(img.place, Place::Absolute { .. }).then(|| img.clone()) } else { None }).collect();
        self.texts.push(Text { layout: l, colors: self.colors_of(&b, pr), nested, chars: b.text.clone(), objects: object_texts(&b), label: false });
        let label = label.map(|(t, x, base)| (t, x, lines[0].2 - base));
        Ok(Built { text: self.texts.len() - 1, lines, height: top, extras, label, floats, left: if rtl { right } else { left }, right: if rtl { left } else { right } })
    }
}

/// A document grid: each line takes a whole number of grid lines (14 pt text on a 15.6 pt grid takes two), its
/// text centred in them, as Word draws East Asian documents.
fn snap_to_grid(l: &IDWriteTextLayout, pitch: f32) -> Result<(), String> {
    let Ok(l3) = l.cast::<IDWriteTextLayout3>() else { return Ok(()) };
    let lines = line_metrics(l);
    let Some(tallest) = lines.iter().max_by(|a, b| a.height.total_cmp(&b.height)) else { return Ok(()) };
    let h = ((tallest.height / pitch) - 0.02).ceil().max(1.0) * pitch;
    if (h - tallest.height).abs() < 0.5 {
        return Ok(());
    }
    let spacing = DWRITE_LINE_SPACING {
        method: DWRITE_LINE_SPACING_METHOD_UNIFORM,
        height: h,
        baseline: tallest.baseline + (h - tallest.height) / 2.0,
        leadingBefore: 0.0,
        fontLineGapUsage: DWRITE_FONT_LINE_GAP_USAGE_DEFAULT,
    };
    unsafe { l3.SetLineSpacing(&spacing).map_err(err) }
}

/// Where a character starts (or ends) across.
fn x_at(l: &IDWriteTextLayout, pos: usize, trailing: bool) -> f32 {
    let (mut x, mut y) = (0.0, 0.0);
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    unsafe {
        let _ = l.HitTestTextPosition(pos as u32, trailing, &mut x, &mut y, &mut m);
    }
    x
}

fn line_metrics(l: &IDWriteTextLayout) -> Vec<DWRITE_LINE_METRICS> {
    let mut n = 0u32;
    unsafe {
        let _ = l.GetLineMetrics(None, &mut n);
        let mut v = vec![DWRITE_LINE_METRICS::default(); n as usize];
        if l.GetLineMetrics(Some(&mut v), &mut n).is_err() {
            return Vec::new();
        }
        v.truncate(n as usize);
        v
    }
}

fn first_baseline(l: &IDWriteTextLayout) -> Option<f32> {
    line_metrics(l).first().map(|m| m.baseline)
}

// --- Flowing blocks down a column -------------------------------------------------------------------

struct Flow {
    paged: bool,
    pages: Vec<Page>,
    sections_of: Vec<usize>,
    items: Vec<Item>,
    y: f32,
    top: f32,
    bottom: f32,
    x: f32,
    width: f32,
    page_w: f32,
    page_h: f32,
    margin: Sides<f32>,
    /// Where this flow's (0, 0) is on the page, when it's known (a header's): pictures placed from the page
    /// or the margin are placed from there.
    origin: Option<(f32, f32)>,
    section: usize,
    /// Nothing placed on this page (or in this cell) yet.
    fresh: bool,
    /// This page began because the last one was full: space before the first paragraph is dropped.
    soft: bool,
    /// The last paragraph's space after, added when something follows it.
    after: f32,
    last_style: Option<String>,
    /// Off a page: the top and bottom of everything that mustn't be cut through (lines, the last two of a paragraph as
    /// one), for a table row that has to be split.
    bands: Vec<(f32, f32)>,
}

impl Flow {
    fn free(x: f32, y: f32, width: f32) -> Flow {
        Flow {
            paged: false,
            pages: Vec::new(),
            sections_of: Vec::new(),
            items: Vec::new(),
            y,
            top: y,
            bottom: INF,
            x,
            width,
            page_w: width,
            page_h: INF,
            margin: Sides::default(),
            origin: None,
            section: 0,
            fresh: true,
            soft: false,
            after: 0.0,
            last_style: None,
            bands: Vec::new(),
        }
    }

    fn new_page(&mut self, soft: bool) {
        if !self.paged {
            return;
        }
        self.pages.push(Page { w: self.page_w, h: self.page_h, items: std::mem::take(&mut self.items) });
        self.sections_of.push(self.section);
        self.y = self.top;
        self.fresh = true;
        self.soft = soft;
        self.after = 0.0;
        self.last_style = None;
    }

    fn full(&self) -> bool {
        self.pages.len() >= MAX_PAGES
    }
}

/// What's in a table cell, or a header: its items from (0, 0), the height they take, and what can't be cut through.
#[derive(Default)]
struct Content {
    items: Vec<Item>,
    h: f32,
    bands: Vec<(f32, f32)>,
}

impl Content {
    /// How far down it can be shown from `from` within `room`: the last place no line crosses. None: nowhere.
    fn cut(&self, from: f32, room: f32) -> Option<f32> {
        let limit = from + room + 0.01;
        if self.h <= limit {
            return Some(self.h);
        }
        let crossed = |y: f32| self.bands.iter().any(|b| b.0 < y - 0.05 && b.1 > y + 0.05);
        self.bands.iter().map(|b| b.1).filter(|&y| y > from + 0.05 && y <= limit && !crossed(y)).max_by(f32::total_cmp)
    }
    /// The first place it can be cut after `from`, however far down.
    fn first_cut(&self, from: f32) -> f32 {
        self.bands
            .iter()
            .map(|b| b.1)
            .filter(|&y| y > from + 0.05 && !self.bands.iter().any(|b| b.0 < y - 0.05 && b.1 > y + 0.05))
            .min_by(f32::total_cmp)
            .unwrap_or(self.h)
    }
    /// Where the rest starts after a cut (the space between two paragraphs is dropped).
    fn after(&self, cut: f32) -> f32 {
        if cut >= self.h {
            return self.h;
        }
        self.bands.iter().map(|b| b.0).filter(|&y| y >= cut - 0.05).min_by(f32::total_cmp).unwrap_or(self.h)
    }
}

/// A table cell laid out: its box across, the rows it covers, what's in it.
struct CellBox {
    x: f32,
    w: f32,
    m: Sides<f32>,
    content: Content,
    shade: Option<u32>,
    valign: VAlign,
    rows: (usize, usize),
    /// Which of its row's cells it is.
    order: usize,
    /// The line drawn where a page ends inside it.
    edge: Option<Border>,
}

impl CellBox {
    fn pad(&self) -> f32 {
        self.m.top + self.m.bottom
    }
}

struct RowBox {
    /// Each of its cells' left, width and borders.
    edges: Vec<(f32, f32, Sides<Option<Border>>)>,
    height: Option<(f32, bool)>,
    whole: bool,
    header: bool,
}

/// A cell being placed: how much of it earlier pages showed, and where it starts on this one.
struct OpenCell {
    cell: usize,
    from: f32,
    y: f32,
}

/// What a table draws on one page: the shading goes under everything, the lines over it.
#[derive(Default)]
struct TablePage {
    fills: Vec<Item>,
    /// By row, then cell: a merged cell is finished after the rows beside it, and is read before them.
    texts: Vec<((usize, usize), Vec<Item>)>,
    lines: Vec<Item>,
}

impl TablePage {
    fn flush(&mut self, out: &mut Vec<Item>) {
        out.append(&mut self.fills);
        self.texts.sort_by_key(|t| t.0);
        out.extend(self.texts.drain(..).flat_map(|t| t.1));
        out.append(&mut self.lines);
    }
    fn row(&mut self, r: &RowBox, x: f32, y0: f32, y1: f32) {
        for (cx, cw, b) in &r.edges {
            let (x0, x1) = (x + cx, x + cx + cw);
            let mut line = |b: Option<Border>, x0: f32, y0: f32, x1: f32, y1: f32| {
                if let Some(b) = b {
                    self.lines.push(Item::Line { x0, y0, x1, y1, width: b.width, color: b.color });
                }
            };
            line(b.top, x0, y0, x1, y0);
            line(b.bottom, x0, y1, x1, y1);
            line(b.left, x0, y0, x0, y1);
            line(b.right, x1, y0, x1, y1);
        }
    }
}

impl Engine<'_> {
    fn flow_blocks(&mut self, f: &mut Flow, blocks: &[Block]) -> Result<(), String> {
        let mut next_built: Option<(usize, Built)> = None;
        for (i, block) in blocks.iter().enumerate() {
            if f.full() {
                return Ok(());
            }
            match block {
                Block::PageBreak => {
                    if !f.fresh {
                        f.new_page(false);
                    }
                }
                Block::Table(t) => {
                    f.y += f.after;
                    f.after = 0.0;
                    self.place_table(f, t)?;
                    f.last_style = None;
                }
                Block::Para(p) => {
                    let built = match next_built.take() {
                        Some((j, b)) if j == i => b,
                        _ => self.build(p, f.width)?,
                    };
                    let mut keep = 0.0;
                    if p.props.keep_next == Some(true) && f.paged {
                        let n = built.lines.len();
                        let own = if n <= 3 { built.height } else { built.lines[n - 2..].iter().map(|l| l.1).sum() };
                        let next = match blocks.get(i + 1) {
                            Some(Block::Para(q)) => {
                                let b = self.build(q, f.width)?;
                                let h = b.lines.first().map_or(0.0, |l| l.1) + q.props.before.unwrap_or(0.0);
                                next_built = Some((i + 1, b));
                                h
                            }
                            Some(Block::Table(_)) => 24.0,
                            _ => 0.0,
                        };
                        keep = own + next + p.props.after.unwrap_or(0.0);
                    }
                    self.place_para(f, p, &built, keep);
                }
            }
        }
        Ok(())
    }

    fn place_para(&mut self, f: &mut Flow, p: &Para, b: &Built, keep: f32) {
        let pr = &p.props;
        if pr.break_before == Some(true) && !f.fresh {
            f.new_page(false);
        }
        let gap = |f: &Flow| {
            let mut before = pr.before.unwrap_or(0.0);
            if f.paged && f.fresh && f.soft {
                before = 0.0;
            }
            let mut after = f.after;
            if pr.contextual == Some(true) && f.last_style.as_deref() == Some(p.style.as_str()) {
                before = 0.0;
                after = 0.0;
            }
            // The larger of the two, not their sum (what LibreOffice's Word import does, matching Word).
            after.max(before)
        };
        if f.paged && !f.fresh && keep > 0.0 && f.y + gap(f) + keep > f.bottom && keep < f.bottom - f.top {
            f.new_page(true);
        }
        let mut g = gap(f);
        // Space before a paragraph that won't fit anyway is dropped with the page break.
        if f.paged && !f.fresh && f.y + g + b.lines[0].1 > f.bottom {
            f.new_page(true);
            g = gap(f);
        }
        f.y += g;
        let whole_top = f.y;
        let (col_x, col_w) = (f.x, f.width);
        // (A hanging label sticks out at the side the paragraph starts from.)
        let hang = pr.first.unwrap_or(0.0).min(0.0);
        let (hang_l, hang_r) = if pr.rtl == Some(true) { (0.0, hang) } else { (hang, 0.0) };
        let shade_x = col_x + (b.left + hang_l).max(0.0);
        let shade_w = (col_w - (shade_x - col_x) - (b.right + hang_r).max(b.right.min(0.0))).max(0.0);
        if let Some(Some(bt)) = pr.border_top {
            f.items.push(Item::Line { x0: shade_x, y0: f.y + bt.width / 2.0, x1: shade_x + shade_w, y1: f.y + bt.width / 2.0, width: bt.width, color: bt.color });
            f.y += bt.width + bt.space;
        }
        let para_top = f.y;
        for img in &b.floats {
            let Place::Absolute { x, y, x_margin, y_from, align_x } = img.place else { continue };
            // From the page or margin: in the body the flow is in page coordinates; in a header it's moved
            // to `origin` after; in a table cell the page isn't known, so from the paragraph.
            let (ox, oy, page) = match (f.paged, f.origin) {
                (true, _) => (0.0, 0.0, true),
                (false, Some((x, y))) => (x, y, true),
                (false, None) => (0.0, 0.0, false),
            };
            let (bx, bw) = match (page, x_margin) {
                (true, true) => (f.margin.left - ox, f.width),
                (true, false) => (-ox, f.page_w),
                (false, _) => (f.x, f.width),
            };
            let ix = match align_x {
                Some(Align::Center) => bx + (bw - img.w) / 2.0,
                Some(Align::Right) => bx + bw - img.w,
                Some(_) => bx,
                None => bx + x,
            };
            let iy = match y_from {
                YFrom::Page if page => y - oy,
                YFrom::Margin if page => f.margin.top + y - oy,
                _ => para_top + y,
            };
            for (i, p) in img.pics.iter().enumerate() {
                let item = Item::Image { pic: p.moved(ix, iy, 1.0), behind: img.behind };
                if img.behind { f.items.insert(i, item) } else { f.items.push(item) }
            }
        }
        let n = b.lines.len();
        let widow = pr.widow != Some(false);
        let mut i = 0;
        while i < n {
            let mut k = n - i;
            if f.paged {
                let room = f.bottom - f.y;
                let mut used = 0.0;
                let mut fit = 0;
                for l in &b.lines[i..] {
                    if used + l.1 > room + 0.01 {
                        break;
                    }
                    used += l.1;
                    fit += 1;
                }
                if fit < k {
                    if widow && i == 0 && fit == 1 && n > 1 {
                        fit = 0;
                    } else if widow && n - i - fit == 1 && fit >= 2 {
                        fit -= 1;
                    }
                    if fit == 0 {
                        if !f.fresh {
                            f.new_page(true);
                            if f.full() {
                                return;
                            }
                            continue;
                        }
                        fit = 1; // a line taller than the page: it goes on regardless
                    }
                    k = fit;
                }
            }
            let (t0, _, _) = b.lines[i];
            let (tl, hl, _) = b.lines[i + k - 1];
            let band = tl + hl - t0;
            let ox = col_x + b.left;
            let oy = f.y - t0;
            if let Some(Some(c)) = pr.shading {
                f.items.push(Item::Fill { x: shade_x, y: f.y, w: shade_w, h: band, color: c });
            }
            for e in &b.extras {
                let y = e.y();
                if (i == 0 || y >= t0 - 0.5) && (i + k == n || y < tl + hl - 0.5) {
                    f.items.push(e.moved(ox, oy));
                }
            }
            if i == 0 {
                if let Some((t, lx, dy)) = b.label {
                    f.items.push(Item::Text { at: t, x: ox + lx, y: oy + dy, clip: None });
                }
            }
            let whole = i == 0 && k == n;
            f.items.push(Item::Text { at: b.text, x: ox, y: oy, clip: (!whole).then_some((f.y - 0.5, f.y + band + 0.5)) });
            f.y += band;
            f.fresh = false;
            i += k;
            if i < n {
                f.new_page(true);
                if f.full() {
                    return;
                }
            }
        }
        if let Some(Some(bb)) = pr.border_bottom {
            f.y += bb.space;
            f.items.push(Item::Line { x0: shade_x, y0: f.y + bb.width / 2.0, x1: shade_x + shade_w, y1: f.y + bb.width / 2.0, width: bb.width, color: bb.color });
            f.y += bb.width;
        }
        if !f.paged {
            // The first two lines stay together, and the last two, as on a page.
            let ends = |i: usize| para_top + b.lines[i].0 + b.lines[i].1;
            let first = if widow { 1.min(n - 1) } else { 0 };
            let mut top = whole_top;
            for i in first..n {
                if i + 1 == n {
                    f.bands.push((top, f.y));
                } else if !(widow && i + 2 == n) {
                    f.bands.push((top, ends(i)));
                    top = ends(i);
                }
            }
        }
        f.after = pr.after.unwrap_or(0.0);
        f.last_style = Some(p.style.clone());
    }

    /// Lays blocks out in a column of their own (a table cell, a header): items relative to (0, 0), and
    /// the height they take.
    fn free(&mut self, blocks: &[Block], width: f32) -> Result<Content, String> {
        let mut f = Flow::free(0.0, 0.0, width);
        self.flow_blocks(&mut f, blocks)?;
        Ok(Content { h: f.y + f.after, items: f.items, bands: f.bands })
    }

    /// A header or footer: laid out like `free`, to be moved to `origin` on a page of section `s`.
    fn free_on_page(&mut self, blocks: &[Block], s: &Section, origin: (f32, f32)) -> Result<Vec<Item>, String> {
        let width = (s.page_w - s.margin.left - s.margin.right).max(48.0);
        let mut f = Flow::free(0.0, 0.0, width);
        f.origin = Some(origin);
        f.margin = s.margin;
        f.page_w = s.page_w;
        f.page_h = s.page_h;
        self.flow_blocks(&mut f, blocks)?;
        Ok(f.items)
    }

    fn table_columns(&self, t: &Table, avail: f32) -> Vec<f32> {
        let widest = t.rows.iter().map(|r| r.before + r.cells.iter().map(|c| c.span).sum::<usize>()).max().unwrap_or(1).max(1);
        let mut cols = t.cols.clone();
        if cols.iter().sum::<f32>() < 1.0 || cols.len() < widest {
            // No grid (or a short one): the first row's cell widths, else equal shares.
            let from_cells: Vec<f32> = t.rows.first().map(|r| r.cells.iter().flat_map(|c| {
                let w = c.width.unwrap_or(0.0) / c.span as f32;
                std::iter::repeat_n(w, c.span)
            }).collect()).unwrap_or_default();
            cols = if from_cells.len() >= widest && from_cells.iter().all(|&w| w > 1.0) { from_cells } else { vec![avail / widest as f32; widest] };
        }
        let total: f32 = cols.iter().sum();
        let target = match t.pct {
            Some(p) => Some(avail * p.clamp(0.05, 1.5)),
            None if total > avail * 1.25 => Some(avail),
            None => None,
        };
        if let Some(target) = target {
            let k = target / total.max(1.0);
            cols.iter_mut().for_each(|c| *c *= k);
        }
        cols
    }

    fn table_boxes(&mut self, t: &Table, cols: &[f32]) -> Result<(Vec<RowBox>, Vec<CellBox>), String> {
        let total: f32 = cols.iter().sum();
        let nrows = t.rows.len();
        // Each row's cells by their first grid column, for vertical merges.
        let grids: Vec<HashMap<usize, VMerge>> = t
            .rows
            .iter()
            .map(|r| {
                let mut g = r.before;
                r.cells
                    .iter()
                    .map(|c| {
                        let at = g;
                        g += c.span;
                        (at, c.vmerge)
                    })
                    .collect()
            })
            .collect();
        let goes_on = |row: usize, g: usize| grids.get(row).and_then(|n| n.get(&g)) == Some(&VMerge::Continue);
        let headers = t.rows.iter().take_while(|r| r.header).count();
        let mut rows = Vec::with_capacity(nrows);
        let mut boxes = Vec::new();
        for (ri, row) in t.rows.iter().enumerate() {
            let mut g = row.before;
            let mut edges = Vec::new();
            let ncells = row.cells.len();
            for (ci, c) in row.cells.iter().enumerate() {
                let x: f32 = cols.iter().take(g).sum();
                let cw: f32 = cols.iter().skip(g).take(c.span).sum::<f32>().max(4.0);
                let m = Sides {
                    top: c.margins.top.unwrap_or(t.margins.top),
                    left: c.margins.left.unwrap_or(t.margins.left),
                    bottom: c.margins.bottom.unwrap_or(t.margins.bottom),
                    right: c.margins.right.unwrap_or(t.margins.right),
                };
                // (One that carries on a merge from above, unless there's nothing above.)
                let carries = c.vmerge == VMerge::Continue && ri > 0 && grids[ri - 1].get(&g).is_some_and(|v| *v != VMerge::No);
                let first_col = g == 0;
                let last_col = (g + c.span >= cols.len()) || ci + 1 == ncells && x + cw >= total - 0.5;
                let edge = |own: Option<Option<Border>>, table: Option<Border>| own.unwrap_or(table);
                let borders = Sides {
                    top: if carries { None } else { edge(c.borders.top, if ri == 0 { t.borders.top } else { t.borders.inside_h }) },
                    bottom: if goes_on(ri + 1, g) && c.vmerge != VMerge::No { None } else { edge(c.borders.bottom, if ri + 1 == nrows { t.borders.bottom } else { t.borders.inside_h }) },
                    left: edge(c.borders.left, if first_col { t.borders.left } else { t.borders.inside_v }),
                    right: edge(c.borders.right, if last_col { t.borders.right } else { t.borders.inside_v }),
                };
                edges.push((x, cw, borders));
                if !carries {
                    let mut end = ri;
                    while c.vmerge != VMerge::No && goes_on(end + 1, g) {
                        end += 1;
                    }
                    // A header is repeated without the rows under it.
                    if ri < headers {
                        end = end.min(headers - 1);
                    }
                    let shade = c.shading.or(t.shading);
                    let was = self.paper;
                    self.paper = shade.or(was);
                    let content = self.free(&c.blocks, (cw - m.left - m.right).max(4.0));
                    self.paper = was;
                    boxes.push(CellBox { x, w: cw, m, content: content?, shade, valign: c.valign, rows: (ri, end), order: ci, edge: borders.top });
                }
                g += c.span;
            }
            rows.push(RowBox { edges, height: row.height, whole: row.whole, header: row.header });
        }
        Ok((rows, boxes))
    }

    /// The part of a cell's content from `from` to `to`, `(dx, dy)` from where it was laid out.
    fn slice(&self, items: &[Item], (from, to): (f32, f32), all: bool, dx: f32, dy: f32) -> Vec<Item> {
        if all {
            return items.iter().map(|i| i.moved(dx, dy)).collect();
        }
        let mut out = Vec::new();
        for i in items {
            let mut i = i.clone();
            match &mut i {
                Item::Text { at, y, clip, .. } => {
                    let mut m = DWRITE_TEXT_METRICS::default();
                    let h = unsafe { self.texts[*at].layout.GetMetrics(&mut m) }.map_or(0.0, |_| m.height);
                    let (a, b) = clip.unwrap_or((*y, *y + h));
                    if b <= from + 0.6 || a >= to - 0.6 {
                        continue;
                    }
                    if a < from - 0.6 || b > to + 0.6 {
                        *clip = Some((a.max(from - 0.5), b.min(to + 0.5)));
                    }
                }
                Item::Fill { y, h, .. } => {
                    let (a, b) = (y.max(from), (*y + *h).min(to));
                    if b - a < 0.05 {
                        continue;
                    }
                    (*y, *h) = (a, b - a);
                }
                Item::Line { y0, y1, .. } if (*y1 - *y0).abs() > 0.01 => {
                    let (a, b) = (y0.min(*y1).max(from), y0.max(*y1).min(to));
                    if b - a < 0.05 {
                        continue;
                    }
                    (*y0, *y1) = (a, b);
                }
                // Anything else is on the page its top is on.
                i => {
                    let y = i.y();
                    if y < from - 0.5 && from > 0.0 || y > to + 0.5 {
                        continue;
                    }
                }
            }
            out.push(i.moved(dx, dy));
        }
        out
    }

    /// Draws a cell on this page down to `end`, showing its content to `cut` (`None`: all that's left).
    fn place_cell(&self, f: &mut Flow, page: &mut TablePage, c: &CellBox, o: &OpenCell, x: f32, end: f32, cut: Option<f32>, exact: bool) {
        if let Some(color) = c.shade {
            page.fills.push(Item::Fill { x: x + c.x, y: o.y, w: c.w, h: end - o.y, color });
        }
        let to = cut.unwrap_or(c.content.h);
        let whole = o.from <= 0.0 && to >= c.content.h;
        let room = end - o.y - c.pad() - (to - o.from);
        let dy = match c.valign {
            _ if !whole => 0.0,
            VAlign::Top => 0.0,
            VAlign::Center => (room / 2.0).max(0.0),
            VAlign::Bottom => room.max(0.0),
        };
        let (dx, dy) = (x + c.x + c.m.left, o.y + c.m.top + dy - o.from);
        let mut items = self.slice(&c.content.items, (o.from, to), whole, dx, dy);
        if exact {
            // An exact row height cuts off what doesn't fit, as Word does.
            for i in &mut items {
                if let Item::Text { clip, .. } = i {
                    *clip = Some((o.y, end));
                }
            }
        }
        page.texts.push(((c.rows.0, c.order), items));
        if !f.paged {
            f.bands.extend(c.content.bands.iter().map(|b| (b.0 + dy, b.1 + dy)));
        }
    }

    fn place_table(&mut self, f: &mut Flow, t: &Table) -> Result<(), String> {
        let cols = self.table_columns(t, f.width - t.indent.max(0.0));
        let total: f32 = cols.iter().sum();
        let x = f.x
            + match t.align {
                Align::Center => (f.width - total) / 2.0,
                Align::Right => f.width - total,
                // Before Word 2013 a table's text lined up with the margin, its edge out in the margin.
                _ if self.doc.compat < 15 => t.indent - t.rows.first().and_then(|r| r.cells.first()).and_then(|c| c.margins.left).unwrap_or(t.margins.left),
                _ => t.indent,
            };
        let (rows, boxes) = self.table_boxes(t, &cols)?;
        let headers = rows.iter().take_while(|r| r.header).count();
        // The header rows on their own, to draw again on every page the table goes on to.
        let mut again = Flow::free(0.0, 0.0, f.width);
        if f.paged && headers > 0 && headers < rows.len() {
            self.place_rows(&mut again, 0.0, &rows, &boxes, 0..headers, None);
        }
        let repeat = (again.y > 0.0 && again.y < (f.bottom - f.top) / 2.0).then_some((again.items, again.y));
        self.place_rows(f, x, &rows, &boxes, 0..rows.len(), repeat.as_ref().map(|(i, h)| (i.as_slice(), *h, headers)));
        Ok(())
    }

    /// Places a table's rows down the flow, over as many pages as they take. `repeat`: the header rows' items, their
    /// height and how many they are.
    fn place_rows(&self, f: &mut Flow, x: f32, rows: &[RowBox], boxes: &[CellBox], which: std::ops::Range<usize>, repeat: Option<(&[Item], f32, usize)>) {
        let mut open: Vec<OpenCell> = Vec::new();
        let mut page = TablePage::default();
        let mut next_box = 0;
        // Nothing but repeated headers on this page yet.
        let mut empty = f.fresh;
        for ri in which {
            let r = &rows[ri];
            while next_box < boxes.len() && boxes[next_box].rows.0 <= ri {
                open.push(OpenCell { cell: next_box, from: 0.0, y: f.y });
                next_box += 1;
            }
            let mut least = r.height.map_or(2.0, |h| h.0).max(2.0);
            let exact = matches!(r.height, Some((_, true)));
            loop {
                let ends = |o: &OpenCell| boxes[o.cell].rows.1 <= ri;
                // What the row needs: its own cells' content, and what's left of the merged ones that end in it.
                let need = if exact {
                    least
                } else {
                    open.iter().filter(|o| ends(o)).map(|o| {
                        let c = &boxes[o.cell];
                        c.content.h - o.from + c.pad() - (f.y - o.y)
                    }).fold(least, f32::max)
                };
                let room = f.bottom - f.y;
                if !f.paged || need <= room + 0.01 {
                    let end = f.y + need;
                    page.row(r, x, f.y, end);
                    for o in open.iter().filter(|o| ends(o)) {
                        let c = &boxes[o.cell];
                        self.place_cell(f, &mut page, c, o, x, end, None, exact && c.rows.0 == ri);
                    }
                    open.retain(|o| !ends(o));
                    f.y = end;
                    f.fresh = false;
                    empty = false;
                    break;
                }
                // It doesn't fit. A row that may be split is, when every cell has room for a line of what it has left.
                let cut_of = |o: &OpenCell, to: f32| {
                    let c = &boxes[o.cell];
                    c.content.cut(o.from, to - o.y - c.pad())
                };
                let mut cuts: Option<Vec<f32>> = if exact || (r.whole && !empty) {
                    None
                } else {
                    open.iter().map(|o| if ends(o) { cut_of(o, f.bottom) } else { Some(cut_of(o, f.bottom).unwrap_or(o.from)) }).collect()
                };
                // (Nothing in its cells but the height it asks for: it moves on whole.)
                if !empty && open.iter().filter(|o| ends(o)).all(|o| boxes[o.cell].content.h - o.from + boxes[o.cell].pad() <= f.bottom - o.y) {
                    cuts = None;
                }
                let end = match (&cuts, empty) {
                    (Some(cuts), _) => {
                        let used = open.iter().zip(cuts).filter(|(o, _)| ends(o)).map(|(o, cut)| o.y + boxes[o.cell].pad() + cut - o.from).fold(f.y, f32::max);
                        if used > f.y { used.min(f.bottom) } else { f.bottom }
                    }
                    (None, false) => f.y,
                    // A page of its own isn't enough for a line of it (or the height is fixed): as much as there is goes on it.
                    (None, true) => {
                        cuts = Some(open.iter().map(|o| boxes[o.cell].content.cut(o.from, room).unwrap_or_else(|| boxes[o.cell].content.first_cut(o.from))).collect());
                        f.bottom
                    }
                };
                let split = cuts.is_some();
                if split {
                    page.row(r, x, f.y, end);
                    least = (least - (end - f.y)).max(2.0);
                }
                for (i, o) in open.iter_mut().enumerate() {
                    let c = &boxes[o.cell];
                    // Moving the row on whole: its own cells go with it, a merged one from above stays as far as it fits.
                    if !split && c.rows.0 == ri {
                        continue;
                    }
                    let cut = match &cuts {
                        Some(cuts) => cuts[i],
                        None => c.content.cut(o.from, end - o.y - c.pad()).unwrap_or(o.from),
                    };
                    self.place_cell(f, &mut page, c, o, x, end, Some(cut), exact);
                    if let Some(b) = c.edge.filter(|_| !split || c.rows.1 > ri) {
                        page.lines.push(Item::Line { x0: x + c.x, y0: end, x1: x + c.x + c.w, y1: end, width: b.width, color: b.color });
                    }
                    o.from = c.content.after(cut);
                }
                page.flush(&mut f.items);
                f.fresh = false;
                f.new_page(true);
                if f.full() {
                    return;
                }
                if let Some((items, h, n)) = repeat {
                    if ri >= n {
                        f.items.extend(items.iter().map(|i| i.moved(x, f.y)));
                        f.y += h;
                    }
                }
                for o in &mut open {
                    o.y = f.y;
                    let c = &boxes[o.cell];
                    if let Some(b) = c.edge.filter(|_| c.rows.0 < ri && !split) {
                        page.lines.push(Item::Line { x0: x + c.x, y0: f.y, x1: x + c.x + c.w, y1: f.y, width: b.width, color: b.color });
                    }
                }
                empty = true;
                // An exact height, or one with nothing left to show, is done with.
                if split && (exact || open.iter().filter(|o| ends(o)).all(|o| o.from >= boxes[o.cell].content.h)) && open.iter().any(|o| ends(o)) {
                    open.retain(|o| !ends(o));
                    break;
                }
            }
        }
        page.flush(&mut f.items);
    }

    fn header_for<'a>(&self, hf: &'a HeaderFooter, first_of_section: bool, page_no: i64, title: bool) -> Option<&'a Vec<Block>> {
        if first_of_section && title {
            return hf.first.as_ref();
        }
        if self.doc.even_odd_headers && page_no % 2 == 0 {
            return hf.even.as_ref().or(hf.default.as_ref());
        }
        hf.default.as_ref()
    }
}

/// Lays the whole document out.
pub fn lay_out(doc: &Document) -> Result<Laid, String> {
    let mut e = Engine::new(doc)?;
    if doc.sections.is_empty() {
        return Err("no sections".into());
    }
    let mut f = Flow::free(0.0, 0.0, 0.0);
    f.paged = true;
    let mut section_start = Vec::with_capacity(doc.sections.len());
    let mut started = false;
    for (si, s) in doc.sections.iter().enumerate() {
        let width = (s.page_w - s.margin.left - s.margin.right).max(48.0);
        e.grid = s.grid;
        // A header taller than the top margin pushes the text down, as a tall footer pushes it up.
        e.page_no = Some((1, s.page_fmt.clone(), 1));
        let hh = match e.header_for(&s.headers, false, 1, false) {
            Some(b) => e.free(b, width)?.h,
            None => 0.0,
        };
        let fh = match e.header_for(&s.footers, false, 1, false) {
            Some(b) => e.free(b, width)?.h,
            None => 0.0,
        };
        e.page_no = None;
        let top = s.margin.top.max(s.header_dist + hh);
        let bottom = (s.page_h - s.margin.bottom).min(s.page_h - s.footer_dist - fh).max(top + 48.0);
        let same_size = (s.page_w - f.page_w).abs() < 1.0 && (s.page_h - f.page_h).abs() < 1.0;
        if started && !(s.continuous && same_size) {
            f.new_page(false);
        }
        f.page_w = s.page_w;
        f.page_h = s.page_h;
        f.margin = s.margin;
        f.x = s.margin.left;
        f.width = width;
        f.top = top;
        f.bottom = bottom;
        f.section = si;
        e.column_h = bottom - top;
        if !started || !(s.continuous && same_size) {
            f.y = top;
            f.fresh = true;
            f.soft = false;
        }
        // (Where it starts, and whether with a page of its own: one that goes on down a page counts on from it.)
        section_start.push((f.pages.len(), !started || !(s.continuous && same_size)));
        started = true;
        e.flow_blocks(&mut f, &s.blocks)?;
        if f.full() {
            break;
        }
    }
    f.pages.push(Page { w: f.page_w, h: f.page_h, items: std::mem::take(&mut f.items) });
    f.sections_of.push(f.section);
    let total = f.pages.len();
    let mut number = 0;
    for i in 0..total {
        let si = f.sections_of[i];
        let s = &doc.sections[si];
        let width = (s.page_w - s.margin.left - s.margin.right).max(48.0);
        let first_of = section_start.get(si).is_some_and(|p| p.0 == i);
        e.grid = s.grid;
        let start = doc.sections.iter().zip(&section_start).filter(|(_, at)| **at == (i, true)).find_map(|(s, _)| s.page_start);
        number = start.unwrap_or(number + 1);
        e.page_no = Some((number, s.page_fmt.clone(), total));
        if let Some(b) = e.header_for(&s.headers, first_of, number, s.title_page) {
            let items = e.free_on_page(b, s, (s.margin.left, s.header_dist))?;
            f.pages[i].items.extend(items.iter().map(|it| it.moved(s.margin.left, s.header_dist)));
        }
        if let Some(b) = e.header_for(&s.footers, first_of, number, s.title_page) {
            let h = e.free(b, width)?.h;
            let y = s.page_h - s.footer_dist - h;
            let items = e.free_on_page(b, s, (s.margin.left, y))?;
            f.pages[i].items.extend(items.iter().map(|it| it.moved(s.margin.left, y)));
        }
    }
    Ok(Laid { pages: f.pages, texts: e.texts })
}

#[cfg(test)]
mod tests {
    use super::super::model::tests::{doc, package};
    use super::*;

    fn laid(body: &str) -> Laid {
        lay_out(&read(package(&doc(body), None, None)).unwrap()).unwrap()
    }

    fn p(t: &str) -> String {
        format!(r#"<w:p><w:r><w:t>{t}</w:t></w:r></w:p>"#)
    }
    fn cell(props: &str, body: &str) -> String {
        format!(r#"<w:tc><w:tcPr>{props}</w:tcPr>{body}</w:tc>"#)
    }
    fn table(rows: &str) -> String {
        format!(r#"<w:tbl><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/><w:insideH w:val="single" w:sz="4"/></w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>{rows}</w:tbl>"#)
    }

    /// Each text drawn on each page: what it says and where its lines are (clipped to what shows).
    fn texts(l: &Laid) -> Vec<Vec<(String, f32, f32)>> {
        l.pages
            .iter()
            .map(|pg| {
                pg.items
                    .iter()
                    .filter_map(|i| {
                        let Item::Text { at, y, clip, .. } = i else { return None };
                        let t = &l.texts[*at];
                        let mut m = DWRITE_TEXT_METRICS::default();
                        unsafe { t.layout.GetMetrics(&mut m).unwrap() };
                        let (a, b) = clip.unwrap_or((*y, y + m.height));
                        Some((String::from_utf16_lossy(&t.chars), a, b))
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_row_taller_than_a_page_goes_on_to_the_next() {
        let lines: String = (0..120).map(|i| p(&format!("line{i}."))).collect();
        let l = laid(&table(&format!("<w:tr>{}{}</w:tr>", cell("", &lines), cell("", &p("side")))));
        let pages = texts(&l);
        assert!(pages.len() >= 2);
        for i in 0..120 {
            let n: usize = pages.iter().flatten().filter(|t| t.0 == format!("line{i}.")).count();
            assert_eq!(n, 1, "line {i}");
        }
        for (pg, t) in l.pages.iter().zip(&pages) {
            assert!(t.iter().all(|t| t.1 >= 95.0 && t.2 <= pg.h - 95.0), "inside the margins");
        }
    }

    #[test]
    fn one_long_paragraph_in_a_cell_is_split_between_its_lines() {
        let l = laid(&table(&format!("<w:tr>{}{}</w:tr>", cell("", &p(&"many words in it ".repeat(500))), cell("", &p("side")))));
        let pages = texts(&l);
        assert!(pages.len() >= 2);
        // Each page shows a band of the same layout, and together they're all of it.
        let long: Vec<(f32, f32)> = pages.iter().flatten().filter(|t| t.0.starts_with("many")).map(|t| (t.1, t.2)).collect();
        assert_eq!(long.len(), pages.len());
        let Item::Text { at, .. } = l.pages[0].items.iter().find(|i| matches!(i, Item::Text { at, .. } if l.texts[*at].chars.len() > 100)).unwrap() else { panic!() };
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe { l.texts[*at].layout.GetMetrics(&mut m).unwrap() };
        let shown: f32 = long.iter().map(|b| b.1 - b.0).sum();
        assert!((shown - m.height).abs() < 1.5 * long.len() as f32, "{shown} of {}", m.height);
    }

    #[test]
    fn a_row_that_says_so_moves_on_whole() {
        let three = p("a") + &p("b") + &p("c");
        let fill: String = (0..46).map(|_| p("x")).collect();
        let split = laid(&(fill.clone() + &table(&format!("<w:tr>{}</w:tr>", cell("", &three.repeat(4))))));
        let whole = laid(&(fill + &table(&format!("<w:tr><w:trPr><w:cantSplit/></w:trPr>{}</w:tr>", cell("", &three.repeat(4))))));
        let on_first = |l: &Laid| texts(l)[0].iter().filter(|t| t.0 != "x").count();
        assert!(on_first(&split) > 0, "split where the page ends");
        assert_eq!(on_first(&whole), 0);
        assert_eq!(texts(&whole)[1].iter().filter(|t| t.0 != "x").count(), 12);
    }

    #[test]
    fn a_merged_cell_takes_the_room_of_all_its_rows() {
        let restart = r#"<w:vMerge w:val="restart"/><w:vAlign w:val="center"/>"#;
        let l = laid(&table(&format!(
            "<w:tr>{}{}</w:tr><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr>",
            cell(restart, &p("merged")),
            cell("", &p("one")),
            cell("<w:vMerge/>", &p("")),
            cell("", &p("two")),
            cell("<w:vMerge/>", &p("")),
            cell("", &p("three")),
        )));
        let t = &texts(&l)[0];
        let mid = |s: &str| t.iter().find(|t| t.0 == s).map(|t| (t.1 + t.2) / 2.0).unwrap();
        assert!((mid("merged") - mid("two")).abs() < 1.0, "in the middle of the three rows");
        assert_eq!(t.iter().map(|t| t.0.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>(), ["merged", "one", "two", "three"], "read in this order");
        // One that needs more than its rows have: the last row grows, not the first.
        let l = laid(&table(&format!(
            "<w:tr>{}{}</w:tr><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr>",
            cell(r#"<w:vMerge w:val="restart"/>"#, &p("tall").repeat(6)),
            cell("", &p("one")),
            cell("<w:vMerge/>", &p("")),
            cell("", &p("two")),
            cell("", &p("after")),
            cell("", &p("three")),
        )));
        let t = &texts(&l)[0];
        let top = |s: &str| t.iter().find(|t| t.0 == s).unwrap().1;
        let line = top("two") - top("one");
        assert!(line < 30.0, "the first row is a line high: {line}");
        assert!((top("three") - top("one")) > line * 5.0, "{} {line}", top("three") - top("one"));
    }

    #[test]
    fn right_to_left_paragraphs_start_at_the_right() {
        let l = laid(r#"<w:p><w:pPr><w:bidi/><w:ind w:left="720"/></w:pPr><w:r><w:t>&#x5E9;&#x5DC;&#x5D5;&#x5DD;</w:t></w:r></w:p>"#);
        let Item::Text { at, x, .. } = &l.pages[0].items[0] else { panic!() };
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe { l.texts[*at].layout.GetMetrics(&mut m).unwrap() };
        // The right margin (816 - 96), less the indent.
        assert!((x + m.left + m.width - (720.0 - 48.0)).abs() < 1.0, "{} {} {}", x, m.left, m.width);
    }

    /// Where each line's first letter is across, on the page.
    fn line_starts(l: &Laid, says: &str) -> Vec<f32> {
        let (t, x) = l.pages[0].items.iter().find_map(|i| if let Item::Text { at, x, .. } = i { Some((&l.texts[*at], *x)).filter(|(t, _)| String::from_utf16_lossy(&t.chars).contains(says)) } else { None }).unwrap();
        let mut at = 0;
        line_metrics(&t.layout)
            .iter()
            .map(|m| {
                let first = (at..).find(|&i| t.chars[i] != OBJ).unwrap();
                at += m.length as usize;
                x + x_at(&t.layout, first, false)
            })
            .collect()
    }

    fn para(props: &str, runs: &str) -> String {
        format!("<w:p><w:pPr>{props}</w:pPr>{runs}</w:p>")
    }

    #[test]
    fn a_hanging_indent_starts_the_first_line_before_the_others() {
        let words = format!("<w:r><w:t>{}</w:t></w:r>", "hanging words ".repeat(40));
        // The margin is at 96; 1440 = 96, 720 = 48.
        let l = laid(&para(r#"<w:ind w:left="1440" w:hanging="720"/>"#, &words));
        let at = line_starts(&l, "hanging");
        assert!(at.len() > 3);
        assert!((at[0] - 144.0).abs() < 1.0, "{at:?}");
        assert!(at[1..].iter().all(|x| (x - 192.0).abs() < 1.0), "{at:?}");
        // The first line has the room it gains: as many words as with no indent but the first line's.
        let count = |l: &Laid| line_metrics(&l.texts.iter().find(|t| t.chars.len() > 100).unwrap().layout)[0].length;
        assert_eq!(count(&l), count(&laid(&para(r#"<w:ind w:left="720"/>"#, &words))) + 1);
        // Out into the margin.
        let at = line_starts(&laid(&para(r#"<w:ind w:left="0" w:hanging="720"/>"#, &words)), "hanging");
        assert!((at[0] - 48.0).abs() < 1.0 && (at[1] - 96.0).abs() < 1.0, "{at:?}");
        // A first word longer than the line starts there too.
        let at = line_starts(&laid(&para(r#"<w:ind w:left="1440" w:hanging="720"/>"#, &format!("<w:r><w:t>{}</w:t></w:r>", "A".repeat(300)))), "AAA");
        assert!((at[0] - 144.0).abs() < 1.0 && (at[1] - 192.0).abs() < 1.0, "{at:?}");
        // An empty paragraph is as tall as any other.
        let height = |props: &str| {
            let l = laid(&(para(props, "") + &p("after")));
            texts(&l)[0].iter().find(|t| t.0 == "after").unwrap().1
        };
        assert_eq!(height(r#"<w:ind w:left="720" w:hanging="720"/>"#), height(""));
    }

    #[test]
    fn a_tab_goes_to_the_hanging_indents_edge() {
        let term = |t: &str, n: usize| format!("<w:r><w:t>{t}</w:t><w:tab/><w:t>{}</w:t></w:r>", "meaning ".repeat(n));
        // Short or wrapped, and past a stop of its own before the edge.
        for n in [2, 60] {
            for (props, to) in [("", 240.0), (r#"<w:tabs><w:tab w:val="left" w:pos="900"/></w:tabs>"#, 156.0), (r#"<w:tabs><w:tab w:val="left" w:pos="4000"/></w:tabs>"#, 240.0)] {
                let l = laid(&para(&format!(r#"{props}<w:ind w:left="2160" w:hanging="2160"/>"#), &term("Term", n)));
                let at = line_starts(&l, "Term");
                assert!((at[0] - 96.0).abs() < 1.0, "{at:?}");
                assert!(at[1..].iter().all(|x| (x - 240.0).abs() < 1.0), "{at:?}");
                let t = l.texts.iter().find(|t| t.chars.starts_with(&[OBJ, b'T' as u16])).unwrap();
                let m = t.chars.iter().position(|&c| c == b'm' as u16 && t.chars[0] == OBJ).unwrap();
                let m = t.chars[m + 1..].iter().position(|&c| c == b'm' as u16).map_or(m, |k| if t.chars[m - 1] == OBJ { m } else { m + 1 + k });
                let x = 240.0 + x_at(&t.layout, m, false);
                assert!((x - to).abs() < 1.0, "{n} {props}: {x}, not {to}");
            }
        }
    }

    #[test]
    fn automatic_text_is_white_on_dark_shading() {
        let dark = r#"<w:shd w:val="clear" w:fill="1F3864"/>"#;
        let run = |pr: &str, t: &str| format!(r#"<w:r><w:rPr>{pr}</w:rPr><w:t>{t}</w:t></w:r>"#);
        let l = laid(&format!(
            "<w:p>{}{}{}</w:p><w:p><w:pPr>{dark}</w:pPr>{}</w:p>{}",
            run("", "plain"),
            run(dark, "shaded"),
            run(&format!(r#"{dark}<w:color w:val="FF0000"/>"#), "red"),
            run(r#"<w:color w:val="auto"/>"#, "paragraph"),
            table(&format!("<w:tr>{}{}</w:tr>", cell(dark, &p("cell")), cell("", &p("light")))),
        ));
        let colors = |s: &str| l.texts.iter().find(|t| String::from_utf16_lossy(&t.chars) == s).unwrap().colors.clone();
        assert_eq!(colors("plainshadedred"), [(5, 6, 0xFFFFFF), (11, 3, 0xFF0000)]);
        assert_eq!(colors("paragraph"), [(0, 9, 0xFFFFFF)]);
        assert_eq!(colors("cell"), [(0, 4, 0xFFFFFF)]);
        assert_eq!(colors("light"), []);
    }

    #[test]
    fn page_numbers_start_and_look_as_the_section_says() {
        let footer = |name: &str| Some(vec![Block::Para(Para { inlines: vec![Inline::Text(name.into(), RunProps::default()), Inline::Field(Field::Page(None), RunProps::default())], ..Default::default() })]);
        let mut d = read(package(&doc("<w:p/>"), None, None)).unwrap();
        let page = |start, fmt: &str| {
            let mut s = Section { page_start: start, page_fmt: fmt.into(), blocks: vec![Block::Para(Para::default()), Block::PageBreak, Block::Para(Para::default())], ..Default::default() };
            s.footers.default = footer("p");
            s
        };
        d.sections = vec![page(None, "lowerRoman"), page(Some(5), "decimal"), page(None, "upperLetter")];
        let l = lay_out(&d).unwrap();
        let said: Vec<String> = texts(&l).iter().map(|t| t.last().unwrap().0.clone()).collect();
        assert_eq!(said, ["pi", "pii", "p5", "p6", "pG", "pH"]);
    }
}
