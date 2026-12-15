//! A read document laid out into pages: each paragraph is one DirectWrite text layout at its column's width
//! (indents, alignment, line spacing, runs' fonts), split between pages at line boundaries with Word's widow
//! and keep-with-next rules; tables row by row (a row never splits; header rows repeat); headers and footers
//! per page with their page numbers. The result is a list of things to draw per page (`Item`), drawn by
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
    Image { part: String, x: f32, y: f32, w: f32, h: f32, behind: bool },
    /// A tab's dot leader along a baseline.
    Dots { x0: f32, x1: f32, y: f32, size: f32, color: u32 },
}

impl Item {
    fn moved(&self, dx: f32, dy: f32) -> Item {
        match self.clone() {
            Item::Text { at, x, y, clip } => Item::Text { at, x: x + dx, y: y + dy, clip: clip.map(|(a, b)| (a + dy, b + dy)) },
            Item::Fill { x, y, w, h, color } => Item::Fill { x: x + dx, y: y + dy, w, h, color },
            Item::Line { x0, y0, x1, y1, width, color } => Item::Line { x0: x0 + dx, y0: y0 + dy, x1: x1 + dx, y1: y1 + dy, width, color },
            Item::Image { part, x, y, w, h, behind } => Item::Image { part, x: x + dx, y: y + dy, w, h, behind },
            Item::Dots { x0, x1, y, size, color } => Item::Dots { x0: x0 + dx, x1: x1 + dx, y: y + dy, size, color },
        }
    }
    /// The y an item is sorted into a line by (relative items of a paragraph).
    fn y(&self) -> f32 {
        match self {
            Item::Text { y, .. } | Item::Fill { y, .. } | Item::Image { y, .. } | Item::Dots { y, .. } => *y,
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
    /// Never a line break either side (a superscript belongs to its word).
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
    Spacer { w: w.max(0.0), h, base, nested: None, glue: false }.into()
}

// --- Building a paragraph ---------------------------------------------------------------------------

enum Obj {
    /// Fixed room (a first-line indent, the room a label takes).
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
    /// The layout's left edge in the column.
    left: f32,
}

pub(super) struct Engine<'d> {
    dw: IDWriteFactory,
    fonts: Option<IDWriteFontCollection>,
    families: HashMap<String, HSTRING>,
    doc: &'d Document,
    texts: Vec<Text>,
    /// (page, pages) while a header or footer is laid out.
    page_no: Option<(usize, usize)>,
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
        Ok(Engine { dw, fonts, families: HashMap::new(), doc, texts: Vec::new(), page_no: None, column_h: 900.0, grid: None })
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
            l.SetStrikethrough(r.strike == Some(true), rg).map_err(err)?;
        }
        Ok(())
    }

    fn field_text(&self, f: Field) -> String {
        let (p, n) = self.page_no.unwrap_or((1, 1));
        match f {
            Field::Page => p.to_string(),
            Field::Pages => n.to_string(),
        }
    }

    fn assemble(&self, p: &Para, lead: f32) -> Building {
        let mut b = Building { text: Vec::new(), runs: Vec::new(), objects: Vec::new(), has_break: false };
        if lead > 0.5 {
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
    fn layout_of(&mut self, p: &Para, b: &Building, width: f32, tabs: Option<&[f32]>) -> Result<(IDWriteTextLayout, Vec<(IDWriteTextLayout, u32)>), String> {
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
                    let w = widths.get(tab_i).copied().unwrap_or(0.0);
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
                    nested.push((sl.clone(), r.color.flatten().unwrap_or(0)));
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
        unsafe { l.SetTextAlignment(align).map_err(err)? };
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

    /// Each tab's width from the paragraph's stops (Word's measure: from the column's left edge), worked out
    /// on a one-line layout; None when the paragraph wraps or breaks lines (tabs are then plain tabs).
    fn tab_widths(&mut self, p: &Para, b: &Building, left: f32, column: f32) -> Result<Option<Vec<f32>>, String> {
        let tabs: Vec<usize> = b.objects.iter().filter(|(_, o)| matches!(o, Obj::Tab { .. })).map(|(at, _)| *at).collect();
        if tabs.is_empty() || b.has_break {
            return Ok(None);
        }
        let zero = vec![0.0; tabs.len()];
        // Measured left aligned on one endless line: where each tab starts with no room taken yet.
        let unaligned = Para { props: ParaProps { align: Some(Align::Left), ..p.props.clone() }, mark: p.mark.clone(), ..Default::default() };
        let (l, _) = self.layout_of(&unaligned, b, INF, Some(&zero))?;
        let x_at = |pos: usize| -> f32 {
            let (mut x, mut y) = (0.0, 0.0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                let _ = l.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut m);
            }
            m.left
        };
        let mut end_m = DWRITE_TEXT_METRICS::default();
        unsafe { l.GetMetrics(&mut end_m).map_err(err)? };
        let end = end_m.widthIncludingTrailingWhitespace;
        let stops = p.props.tabs.clone().unwrap_or_default();
        let def = self.doc.default_tab.max(6.0);
        let mut widths = Vec::with_capacity(tabs.len());
        // `shift`: how far the tabs so far have moved what follows them.
        let mut shift = 0.0;
        for (i, &at) in tabs.iter().enumerate() {
            let here = x_at(at) + shift + left;
            let next = tabs.get(i + 1).map_or(end, |&n| x_at(n));
            let seg = (next - x_at(at)).max(0.0);
            let stop = stops.iter().find(|s| s.kind != TabKind::Clear && s.pos > here + 0.5);
            let w = match stop {
                Some(s) => match s.kind {
                    TabKind::Right => s.pos - seg - here,
                    TabKind::Center => s.pos - seg / 2.0 - here,
                    _ => s.pos - here,
                },
                None => ((here / def).floor() + 1.0) * def - here,
            }
            .max(0.0);
            widths.push(w);
            shift += w;
        }
        if end + shift + left > column + 1.0 && stops.iter().all(|s| s.kind == TabKind::Left) {
            return Ok(None); // it wraps: DirectWrite's own tabs then
        }
        Ok(Some(widths))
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
        let mut label = None;
        let mut lead = first.max(0.0);
        if let Some((t, r)) = &p.label {
            let lp = Para { mark: r.clone(), inlines: vec![Inline::Text(t.clone(), r.clone())], props: ParaProps::default(), ..Default::default() };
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
            self.texts.push(Text { layout: ll, colors: colors_of(&b), nested, chars: b.text.clone(), objects: object_texts(&b), label: true });
            label = Some((self.texts.len() - 1, lx, base));
        }
        let b = self.assemble(p, lead);
        let tabs = self.tab_widths(p, &b, left, column)?;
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
            let Some(Some(color)) = r.highlight else { continue };
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); 64];
            let mut count = 0u32;
            unsafe {
                if l.HitTestTextRange(*s as u32, *n as u32, 0.0, 0.0, Some(&mut hits), &mut count).is_err() {
                    continue;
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
                    extras.push(Item::Image { part: img.part.clone(), x: hit(*at), y: lt + lb - img.h * k, w: img.w * k, h: img.h * k, behind: false });
                }
                Obj::Tab { props } => {
                    let w = tabs.as_ref().and_then(|t| t.get(tab_i)).copied().unwrap_or(0.0);
                    tab_i += 1;
                    let stop_dots = p.props.tabs.iter().flatten().any(|s| s.dots);
                    if stop_dots && w > 8.0 && tabs.is_some() {
                        let li = line_of(*at);
                        let (lt, _, lb) = lines[li];
                        let x = hit(*at);
                        let size = (props.size_px() * 0.09).max(0.8);
                        extras.push(Item::Dots { x0: x + 3.0, x1: x + w - 3.0, y: lt + lb - size, size, color: props.color.flatten().unwrap_or(0) });
                    }
                }
                _ => {}
            }
        }
        let floats = p.inlines.iter().filter_map(|i| if let Inline::Image(img) = i { matches!(img.place, Place::Absolute { .. }).then(|| img.clone()) } else { None }).collect();
        self.texts.push(Text { layout: l, colors: colors_of(&b), nested, chars: b.text.clone(), objects: object_texts(&b), label: false });
        let label = label.map(|(t, x, base)| (t, x, lines[0].2 - base));
        Ok(Built { text: self.texts.len() - 1, lines, height: top, extras, label, floats, left })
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

fn colors_of(b: &Building) -> Vec<(u32, u32, u32)> {
    b.runs.iter().filter_map(|(s, n, r)| r.color.flatten().filter(|&c| c != 0).map(|c| (*s as u32, *n as u32, c))).collect()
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

/// A table's laid-out rows: each row's items relative to its top, and its height.
struct RowBox {
    items: Vec<Item>,
    h: f32,
    header: bool,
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
        let (col_x, col_w) = (f.x, f.width);
        let shade_x = col_x + b.left.min(b.left + pr.first.unwrap_or(0.0)).max(0.0);
        let shade_w = (col_w - (shade_x - col_x) - pr.right.unwrap_or(0.0)).max(0.0);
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
            let item = Item::Image { part: img.part.clone(), x: ix, y: iy, w: img.w, h: img.h, behind: img.behind };
            if img.behind { f.items.insert(0, item) } else { f.items.push(item) }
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
        f.after = pr.after.unwrap_or(0.0);
        f.last_style = Some(p.style.clone());
    }

    /// Lays blocks out in a column of their own (a table cell, a header): items relative to (0, 0), and
    /// the height they take.
    fn free(&mut self, blocks: &[Block], width: f32) -> Result<(Vec<Item>, f32), String> {
        let mut f = Flow::free(0.0, 0.0, width);
        self.flow_blocks(&mut f, blocks)?;
        Ok((f.items, f.y + f.after))
    }

    /// A header or footer: laid out like `free`, to be moved to `origin` on a page of section `s`.
    fn free_on_page(&mut self, blocks: &[Block], s: &Section, origin: (f32, f32)) -> Result<(Vec<Item>, f32), String> {
        let width = (s.page_w - s.margin.left - s.margin.right).max(48.0);
        let mut f = Flow::free(0.0, 0.0, width);
        f.origin = Some(origin);
        f.margin = s.margin;
        f.page_w = s.page_w;
        f.page_h = s.page_h;
        self.flow_blocks(&mut f, blocks)?;
        Ok((f.items, f.y + f.after))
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

    fn table_rows(&mut self, t: &Table, cols: &[f32]) -> Result<Vec<RowBox>, String> {
        let total: f32 = cols.iter().sum();
        let mut out = Vec::with_capacity(t.rows.len());
        let nrows = t.rows.len();
        // Each row's cells by their first grid column, for vertical merges.
        let grid_of = |r: &Row| -> Vec<(usize, VMerge)> {
            let mut g = r.before;
            r.cells.iter().map(|c| {
                let at = g;
                g += c.span;
                (at, c.vmerge)
            }).collect()
        };
        let grids: Vec<Vec<(usize, VMerge)>> = t.rows.iter().map(grid_of).collect();
        for (ri, row) in t.rows.iter().enumerate() {
            let mut g = row.before;
            let mut cells = Vec::new();
            let mut row_h: f32 = 0.0;
            let ncells = row.cells.len();
            for (ci, c) in row.cells.iter().enumerate() {
                let cx: f32 = cols.iter().take(g).sum();
                let cw: f32 = cols.iter().skip(g).take(c.span).sum::<f32>().max(4.0);
                let m = Sides {
                    top: c.margins.top.unwrap_or(t.margins.top),
                    left: c.margins.left.unwrap_or(t.margins.left),
                    bottom: c.margins.bottom.unwrap_or(t.margins.bottom),
                    right: c.margins.right.unwrap_or(t.margins.right),
                };
                let (items, h) = if c.vmerge == VMerge::Continue { (Vec::new(), 0.0) } else { self.free(&c.blocks, (cw - m.left - m.right).max(4.0))? };
                row_h = row_h.max(h + m.top + m.bottom);
                let first_col = g == 0;
                let last_col = (g + c.span >= cols.len()) || ci + 1 == ncells && cx + cw >= total - 0.5;
                let merged_below = grids.get(ri + 1).is_some_and(|n| n.iter().any(|&(at, v)| at == g && v == VMerge::Continue));
                let edge = |own: Option<Option<Border>>, table: Option<Border>| own.unwrap_or(table);
                let borders = Sides {
                    top: if c.vmerge == VMerge::Continue { None } else { edge(c.borders.top, if ri == 0 { t.borders.top } else { t.borders.inside_h }) },
                    bottom: if merged_below { None } else { edge(c.borders.bottom, if ri + 1 == nrows { t.borders.bottom } else { t.borders.inside_h }) },
                    left: edge(c.borders.left, if first_col { t.borders.left } else { t.borders.inside_v }),
                    right: edge(c.borders.right, if last_col { t.borders.right } else { t.borders.inside_v }),
                };
                cells.push((cx, cw, m, items, h, borders, c.shading.or(t.shading), c.valign));
                g += c.span;
            }
            match row.height {
                Some((h, true)) => row_h = h,
                Some((h, false)) => row_h = row_h.max(h),
                None => {}
            }
            row_h = row_h.max(2.0);
            let mut items = Vec::new();
            for (cx, cw, _, _, _, _, shade, _) in &cells {
                if let Some(c) = shade {
                    items.push(Item::Fill { x: *cx, y: 0.0, w: *cw, h: row_h, color: *c });
                }
            }
            for (cx, _, m, content, h, _, _, va) in &cells {
                let dy = match va {
                    VAlign::Top => 0.0,
                    VAlign::Center => ((row_h - m.top - m.bottom - h) / 2.0).max(0.0),
                    VAlign::Bottom => (row_h - m.top - m.bottom - h).max(0.0),
                };
                for it in content {
                    let mut it = it.moved(cx + m.left, m.top + dy);
                    // An exact row height cuts off what doesn't fit, as Word does.
                    if let (Some((_, true)), Item::Text { clip, .. }) = (row.height, &mut it) {
                        *clip = Some((0.0, row_h));
                    }
                    items.push(it);
                }
            }
            for (cx, cw, _, _, _, b, _, _) in &cells {
                let (x0, x1) = (*cx, cx + cw);
                if let Some(b) = b.top {
                    items.push(Item::Line { x0, y0: 0.0, x1, y1: 0.0, width: b.width, color: b.color });
                }
                if let Some(b) = b.bottom {
                    items.push(Item::Line { x0, y0: row_h, x1, y1: row_h, width: b.width, color: b.color });
                }
                if let Some(b) = b.left {
                    items.push(Item::Line { x0, y0: 0.0, x1: x0, y1: row_h, width: b.width, color: b.color });
                }
                if let Some(b) = b.right {
                    items.push(Item::Line { x0: x1, y0: 0.0, x1, y1: row_h, width: b.width, color: b.color });
                }
            }
            out.push(RowBox { items, h: row_h, header: row.header });
        }
        Ok(out)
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
        let rows = self.table_rows(t, &cols)?;
        let headers: Vec<usize> = rows.iter().take_while(|r| r.header).enumerate().map(|(i, _)| i).collect();
        for (i, r) in rows.iter().enumerate() {
            if f.paged && !f.fresh && f.y + r.h > f.bottom {
                f.new_page(true);
                if f.full() {
                    return Ok(());
                }
                if i >= headers.len() {
                    for &h in &headers {
                        let hr = &rows[h];
                        f.items.extend(hr.items.iter().map(|it| it.moved(x, f.y)));
                        f.y += hr.h;
                    }
                }
            }
            f.items.extend(r.items.iter().map(|it| it.moved(x, f.y)));
            f.y += r.h;
            f.fresh = false;
        }
        Ok(())
    }

    fn header_for<'a>(&self, hf: &'a HeaderFooter, first_of_section: bool, page_no: usize, title: bool) -> Option<&'a Vec<Block>> {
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
        e.page_no = Some((1, 1));
        let hh = match e.header_for(&s.headers, false, 1, false) {
            Some(b) => e.free(b, width)?.1,
            None => 0.0,
        };
        let fh = match e.header_for(&s.footers, false, 1, false) {
            Some(b) => e.free(b, width)?.1,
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
        section_start.push(f.pages.len());
        started = true;
        e.flow_blocks(&mut f, &s.blocks)?;
        if f.full() {
            break;
        }
    }
    f.pages.push(Page { w: f.page_w, h: f.page_h, items: std::mem::take(&mut f.items) });
    f.sections_of.push(f.section);
    let total = f.pages.len();
    for i in 0..total {
        let si = f.sections_of[i];
        let s = &doc.sections[si];
        let width = (s.page_w - s.margin.left - s.margin.right).max(48.0);
        let first_of = section_start.get(si) == Some(&i);
        e.grid = s.grid;
        e.page_no = Some((i + 1, total));
        if let Some(b) = e.header_for(&s.headers, first_of, i + 1, s.title_page) {
            let (items, _) = e.free_on_page(b, s, (s.margin.left, s.header_dist))?;
            f.pages[i].items.extend(items.iter().map(|it| it.moved(s.margin.left, s.header_dist)));
        }
        if let Some(b) = e.header_for(&s.footers, first_of, i + 1, s.title_page) {
            let h = e.free(b, width)?.1;
            let y = s.page_h - s.footer_dist - h;
            let (items, _) = e.free_on_page(b, s, (s.margin.left, y))?;
            f.pages[i].items.extend(items.iter().map(|it| it.moved(s.margin.left, y)));
        }
    }
    Ok(Laid { pages: f.pages, texts: e.texts })
}
