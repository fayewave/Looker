//! Excel workbooks (.xlsx, .xlsm, .xltx, .xltm) read into what the spreadsheet view draws (`app/sheetview.rs`):
//! each sheet's cells with the text Excel would show (values through their number formats; formulas show their
//! saved results, nothing is recalculated), the cell styles (font, fill, borders, alignment), column widths, row
//! heights, merged cells and frozen panes. Pure Rust (zip, roxmltree for the small parts, `xml::Pull` for
//! worksheets and shared strings, which can be very large).

pub mod numfmt;
mod xml;

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;

use roxmltree::Document as Xml;
use xml::{Ev, Pull, attr};

/// Past this many cells in all the rest is left off (a sheet of millions of cells would take gigabytes).
pub const MAX_CELLS: usize = 3_000_000;
const MAX_PART: u64 = 1 << 30;
/// Excel's maximum digit width for Calibri/Aptos 11 at 96 dpi: column widths are counted in these.
const MDW: f32 = 7.0;
pub const MAX_ROWS: u32 = 1_048_576;
pub const MAX_COLS: u32 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HAlign {
    /// Numbers right, text left, booleans and errors centred.
    #[default]
    General,
    Left,
    Center,
    Right,
    Fill,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VAlign {
    Top,
    Center,
    #[default]
    Bottom,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Font {
    pub name: String,
    /// Points.
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Option<u32>,
}

/// Excel's own, for a workbook that doesn't say (some writers leave the styles out).
impl Default for Font {
    fn default() -> Font {
        Font { name: "Calibri".into(), size: 11.0, bold: false, italic: false, underline: false, strike: false, color: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Line {
    /// DIPs.
    pub width: f32,
    pub color: u32,
    pub double: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Borders {
    pub left: Option<Line>,
    pub right: Option<Line>,
    pub top: Option<Line>,
    pub bottom: Option<Line>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Style {
    pub font: Font,
    pub fill: Option<u32>,
    pub borders: Borders,
    pub h: HAlign,
    pub v: VAlign,
    pub wrap: bool,
    pub indent: u8,
    /// The number format's code (for the formula bar's "what is this" and re-formatting).
    pub numfmt: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Number,
    Text,
    Bool,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub col: u32,
    /// As Excel shows it.
    pub text: String,
    /// The value as stored (a number's full precision, for the formula bar and copying).
    pub raw: String,
    pub kind: Kind,
    pub style: u32,
    pub formula: Option<String>,
    /// A colour the number format asks for (`[Red]`).
    pub color: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Row {
    pub row: u32,
    /// DIPs, when the row has its own height.
    pub height: Option<f32>,
    pub hidden: bool,
    /// The whole row's own style (it goes before a column's).
    pub style: Option<u32>,
    /// By column.
    pub cells: Vec<Cell>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub r0: u32,
    pub c0: u32,
    pub r1: u32,
    pub c1: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColWidth {
    pub min: u32,
    pub max: u32,
    pub width: f32,
    pub hidden: bool,
    /// The whole column's style.
    pub style: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub hidden: bool,
    /// By row; only rows that have cells or a height of their own.
    pub rows: Vec<Row>,
    pub cols: Vec<ColWidth>,
    pub default_w: f32,
    pub default_h: f32,
    /// Merged ranges, by first row once read (`index_merges`).
    pub merges: Vec<Range>,
    /// For each merge, the furthest row it or any before it reaches (`merge_at` stops looking back there).
    pub merge_reach: Vec<u32>,
    pub freeze_rows: u32,
    pub freeze_cols: u32,
    pub gridlines: bool,
    /// The last row and column with anything in them (0-based).
    pub last_row: u32,
    pub last_col: u32,
    /// A chart sheet or dialog sheet: nothing to show as cells.
    pub chart: bool,
    /// Rows without a height of their own are as tall as what's in them (`imaging::sheet::fit_rows`), as Excel sizes
    /// them. False when the sheet sets every row's height.
    pub fit: bool,
    /// Some whole row or column has a fill or borders, which cells that aren't stored show too (`blanks`).
    pub styled_blanks: bool,
}

impl Default for Sheet {
    fn default() -> Self {
        Sheet {
            name: String::new(),
            hidden: false,
            rows: Vec::new(),
            cols: Vec::new(),
            // Excel's default: 8.43 characters shown, 9.140625 stored with the padding, 64 px.
            default_w: 64.0,
            default_h: 20.0,
            merges: Vec::new(),
            merge_reach: Vec::new(),
            freeze_rows: 0,
            freeze_cols: 0,
            gridlines: true,
            last_row: 0,
            last_col: 0,
            chart: false,
            fit: true,
            styled_blanks: false,
        }
    }
}

impl Sheet {
    pub fn row(&self, r: u32) -> Option<&Row> {
        self.rows.binary_search_by_key(&r, |x| x.row).ok().map(|i| &self.rows[i])
    }
    pub fn cell(&self, r: u32, c: u32) -> Option<&Cell> {
        let row = self.row(r)?;
        row.cells.binary_search_by_key(&c, |x| x.col).ok().map(|i| &row.cells[i])
    }
    pub fn col_width(&self, c: u32) -> f32 {
        let c1 = c + 1;
        match self.cols.iter().find(|w| w.min <= c1 && c1 <= w.max) {
            Some(w) if w.hidden => 0.0,
            Some(w) => w.width,
            None => self.default_w,
        }
    }
    /// The style a cell that isn't stored has: its row's, else its column's.
    pub fn blank_style(&self, r: u32, c: u32) -> Option<u32> {
        self.row(r).and_then(|x| x.style).or_else(|| self.col_style(c))
    }
    fn col_style(&self, c: u32) -> Option<u32> {
        self.cols.iter().find(|w| w.min <= c + 1 && c < w.max)?.style
    }
    /// The cells in rows `ra..rb` and columns `ca..cb` that aren't stored but show their row's or column's style.
    pub fn blanks(&self, (ra, rb): (u32, u32), (ca, cb): (u32, u32)) -> Vec<(u32, u32, u32)> {
        let mut out = Vec::new();
        if !self.styled_blanks {
            return out;
        }
        for r in ra..rb {
            for c in ca..cb {
                if let Some(s) = self.blank_style(r, c).filter(|_| self.cell(r, c).is_none() && self.merge_at(r, c).is_none()) {
                    out.push((r, c, s));
                }
            }
        }
        out
    }
    pub fn row_height(&self, r: u32) -> f32 {
        match self.row(r) {
            Some(row) if row.hidden => 0.0,
            Some(Row { height: Some(h), .. }) => *h,
            _ => self.default_h,
        }
    }
    /// The merged range starting at (r, c), or the one covering it. Asked several times per cell drawn: it looks
    /// back only through the merges that start at or above the row and could reach it.
    pub fn merge_at(&self, r: u32, c: u32) -> Option<Range> {
        let covers = |m: &Range| m.r0 <= r && r <= m.r1 && m.c0 <= c && c <= m.c1;
        if self.merge_reach.len() != self.merges.len() {
            return self.merges.iter().copied().find(covers);
        }
        let end = self.merges.partition_point(|m| m.r0 <= r);
        (0..end).rev().take_while(|&i| self.merge_reach[i] >= r).map(|i| self.merges[i]).find(covers)
    }

    /// Sorts the merges by first row and works out `merge_reach`.
    pub fn index_merges(&mut self) {
        self.merges.sort_by_key(|m| (m.r0, m.c0));
        let mut reach = 0;
        self.merge_reach = self.merges.iter().map(|m| {
            reach = reach.max(m.r1);
            reach
        }).collect();
    }
}

#[derive(Debug, Default)]
pub struct Workbook {
    pub sheets: Vec<Sheet>,
    pub styles: Vec<Style>,
    /// Cells left off past `MAX_CELLS`.
    pub truncated: bool,
}

impl Workbook {
    pub fn style(&self, i: u32) -> &Style {
        static DEFAULT: std::sync::OnceLock<Style> = std::sync::OnceLock::new();
        self.styles.get(i as usize).unwrap_or_else(|| DEFAULT.get_or_init(Style::default))
    }
}

/// Excel's column width (in characters of the maximum digit width, padding included) in DIPs.
pub fn width_px(chars: f32) -> f32 {
    (((256.0 * chars + (128.0 / MDW).trunc()) / 256.0) * MDW).trunc().max(0.0)
}

/// "A", "Z", "AA"... for a 0-based column.
pub fn col_name(c: u32) -> String {
    let mut n = c + 1;
    let mut s = Vec::new();
    while n > 0 {
        let r = (n - 1) % 26;
        s.push(b'A' + r as u8);
        n = (n - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// "B12" -> (row 11, column 1).
pub fn parse_ref(r: &str) -> Option<(u32, u32)> {
    let r = r.trim().trim_start_matches('$');
    let letters = r.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if letters == 0 || letters > 3 {
        return None;
    }
    let mut c = 0u32;
    for b in r[..letters].bytes() {
        c = c * 26 + (b.to_ascii_uppercase() - b'A' + 1) as u32;
    }
    let row: u32 = r[letters..].trim_start_matches('$').parse().ok()?;
    (row >= 1 && c >= 1).then(|| (row - 1, c - 1))
}

/// A shared formula as it reads `dr` rows down and `dc` columns across from the cell it's stored in: its relative
/// references move along (`$` ones, names, functions and text don't).
fn moved_formula(f: &str, dr: i64, dc: i64) -> String {
    if dr == 0 && dc == 0 {
        return f.to_string();
    }
    let word = |c: char| c.is_alphanumeric() || matches!(c, '$' | '_' | '.' | '\\' | '?');
    // "$AB" or "AB", moved. None when it isn't a column.
    let col = |s: &str| -> Option<String> {
        let name = s.strip_prefix('$').unwrap_or(s);
        if !(1..=3).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        let c = parse_ref(&format!("{name}1"))?.1 as i64;
        if c >= MAX_COLS as i64 {
            return None;
        }
        if name.len() < s.len() {
            return Some(s.to_string());
        }
        Some(if (0..MAX_COLS as i64).contains(&(c + dc)) { col_name((c + dc) as u32) } else { "#REF!".into() })
    };
    let row = |s: &str| -> Option<String> {
        let digits = s.strip_prefix('$').unwrap_or(s);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let r = digits.parse::<i64>().ok().filter(|r| (1..=MAX_ROWS as i64).contains(r))?;
        if digits.len() < s.len() {
            return Some(s.to_string());
        }
        Some(if (1..=MAX_ROWS as i64).contains(&(r + dr)) { (r + dr).to_string() } else { "#REF!".into() })
    };
    let cell = |s: &str| -> Option<String> {
        let letters = s.char_indices().skip(1).find(|(_, c)| *c == '$' || c.is_ascii_digit()).map(|(i, _)| i)?;
        let (c, r) = (col(&s[..letters])?, row(&s[letters..])?);
        Some(if c == "#REF!" || r == "#REF!" { "#REF!".into() } else { c + &r })
    };
    let mut out = String::with_capacity(f.len() + 8);
    let mut rest = f;
    while let Some(c) = rest.chars().next() {
        let n = match c {
            // Text, and a sheet's name in quotes (a quote inside is written twice: two pieces, both kept).
            '"' | '\'' => rest[1..].find(c).map_or(rest.len(), |i| i + 2),
            // A table's column.
            '[' => {
                let mut depth = 0;
                rest.char_indices()
                    .find(|(_, c)| {
                        depth += (*c == '[') as i32 - (*c == ']') as i32;
                        depth == 0
                    })
                    .map_or(rest.len(), |(i, _)| i + 1)
            }
            c if word(c) => {
                let n = rest.find(|c| !word(c)).unwrap_or(rest.len());
                let (w, next) = (&rest[..n], rest[n..].chars().next());
                let ranged = next == Some(':') || out.ends_with(':');
                let moved = match next {
                    Some('(' | '!' | '[') => None, // a function, a sheet, a table
                    _ => cell(w).or_else(|| if ranged { col(w).or_else(|| row(w)) } else { None }),
                };
                match moved {
                    Some(m) => out.push_str(&m),
                    None => out.push_str(w),
                }
                rest = &rest[n..];
                continue;
            }
            c => c.len_utf8(),
        };
        out.push_str(&rest[..n]);
        rest = &rest[n..];
    }
    out
}

fn parse_range(s: &str) -> Option<Range> {
    let (a, b) = s.split_once(':').unwrap_or((s, s));
    let (r0, c0) = parse_ref(a)?;
    let (r1, c1) = parse_ref(b)?;
    Some(Range { r0: r0.min(r1), c0: c0.min(c1), r1: r0.max(r1), c1: c0.max(c1) })
}

// --- Colours --------------------------------------------------------------------------------------------------

/// Excel's legacy indexed colours (0-63).
const INDEXED: [u32; 64] = [
    0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, 0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF,
    0x800000, 0x008000, 0x000080, 0x808000, 0x800080, 0x008080, 0xC0C0C0, 0x808080, 0x9999FF, 0x993366, 0xFFFFCC, 0xCCFFFF, 0x660066, 0xFF8080, 0x0066CC, 0xCCCCFF,
    0x000080, 0xFF00FF, 0xFFFF00, 0x00FFFF, 0x800080, 0x800000, 0x008080, 0x0000FF, 0x00CCFF, 0xCCFFFF, 0xCCFFCC, 0xFFFF99, 0x99CCFF, 0xFF99CC, 0xCC99FF, 0xFFCC99,
    0x3366FF, 0x33CCCC, 0x99CC00, 0xFFCC00, 0xFF9900, 0xFF6600, 0x666699, 0x969696, 0x003366, 0x339966, 0x003300, 0x333300, 0x993300, 0x993366, 0x333399, 0x333333,
];

/// The theme's colours in Excel's index order: lt1, dk1, lt2, dk2, accent1-6, hlink, folHlink.
fn theme_colors(s: &str) -> Vec<u32> {
    let mut by = HashMap::new();
    if let Ok(x) = Xml::parse(s) {
        if let Some(scheme) = x.descendants().find(|n| n.tag_name().name() == "clrScheme") {
            for c in scheme.children().filter(|n| n.is_element()) {
                let v = c
                    .descendants()
                    .find_map(|n| match n.tag_name().name() {
                        "srgbClr" => n.attribute("val").and_then(|v| u32::from_str_radix(v, 16).ok()),
                        "sysClr" => n.attribute("lastClr").and_then(|v| u32::from_str_radix(v, 16).ok()),
                        _ => None,
                    })
                    .unwrap_or(0);
                by.insert(c.tag_name().name().to_string(), v);
            }
        }
    }
    let defaults = [0xFFFFFF, 0x000000, 0xE7E6E6, 0x44546A, 0x4472C4, 0xED7D31, 0xA5A5A5, 0xFFC000, 0x5B9BD5, 0x70AD47, 0x0563C1, 0x954F72];
    ["lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"]
        .iter()
        .zip(defaults)
        .map(|(k, d)| by.get(*k).copied().unwrap_or(d))
        .collect()
}

/// Excel's tint: lighter (positive) or darker (negative) in HSL lightness.
fn tint(c: u32, t: f64) -> u32 {
    if t == 0.0 {
        return c;
    }
    let (r, g, b) = ((c >> 16 & 255) as f64 / 255.0, (c >> 8 & 255) as f64 / 255.0, (c & 255) as f64 / 255.0);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let mut l = (mx + mn) / 2.0;
    let d = mx - mn;
    let (h, s) = if d == 0.0 {
        (0.0, 0.0)
    } else {
        let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
        let h = if mx == r { ((g - b) / d).rem_euclid(6.0) } else if mx == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
        (h / 6.0, s)
    };
    l = if t < 0.0 { l * (1.0 + t) } else { l * (1.0 - t) + t };
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f64| {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let (r, g, b) = if s == 0.0 { (l, l, l) } else { (hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0)) };
    let to = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u32;
    to(r) << 16 | to(g) << 8 | to(b)
}

fn color_of(n: roxmltree::Node, theme: &[u32]) -> Option<u32> {
    if n.attribute("auto").is_some_and(|v| v == "1" || v == "true") {
        return None;
    }
    let base = if let Some(rgb) = n.attribute("rgb") {
        let v = u32::from_str_radix(rgb, 16).ok()?;
        v & 0xFFFFFF
    } else if let Some(t) = n.attribute("theme").and_then(|v| v.parse::<usize>().ok()) {
        *theme.get(t)?
    } else if let Some(i) = n.attribute("indexed").and_then(|v| v.parse::<usize>().ok()) {
        // 64 is the system foreground, 65 the background.
        match i {
            64 => return None,
            65 => 0xFFFFFF,
            _ => *INDEXED.get(i)?,
        }
    } else {
        return None;
    };
    Some(tint(base, n.attribute("tint").and_then(|v| v.parse().ok()).unwrap_or(0.0)))
}

// --- Styles ---------------------------------------------------------------------------------------------------

fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children().find(|c| c.tag_name().name() == name)
}

fn on(n: Option<roxmltree::Node>) -> bool {
    n.is_some_and(|n| !matches!(n.attribute("val"), Some("0" | "false" | "none")))
}

fn read_styles(s: &str, theme: &[u32], short_date: &str) -> Vec<Style> {
    let Ok(x) = Xml::parse(s) else { return Vec::new() };
    let root = x.root_element();
    let mut custom: HashMap<u32, String> = HashMap::new();
    if let Some(n) = child(root, "numFmts") {
        for f in n.children().filter(|c| c.tag_name().name() == "numFmt") {
            if let (Some(id), Some(code)) = (f.attribute("numFmtId").and_then(|v| v.parse().ok()), f.attribute("formatCode")) {
                custom.insert(id, code.to_string());
            }
        }
    }
    let fonts: Vec<Font> = child(root, "fonts")
        .map(|n| {
            n.children()
                .filter(|c| c.tag_name().name() == "font")
                .map(|f| Font {
                    name: child(f, "name").and_then(|n| n.attribute("val")).unwrap_or("Calibri").to_string(),
                    size: child(f, "sz").and_then(|n| n.attribute("val")).and_then(|v| v.parse().ok()).unwrap_or(11.0),
                    bold: on(child(f, "b")),
                    italic: on(child(f, "i")),
                    underline: on(child(f, "u")),
                    strike: on(child(f, "strike")),
                    color: child(f, "color").and_then(|c| color_of(c, theme)),
                })
                .collect()
        })
        .unwrap_or_default();
    let fills: Vec<Option<u32>> = child(root, "fills")
        .map(|n| {
            n.children()
                .filter(|c| c.tag_name().name() == "fill")
                .map(|f| {
                    let p = child(f, "patternFill")?;
                    match p.attribute("patternType") {
                        None | Some("none") => None,
                        // Patterns other than solid draw as their foreground, which is close enough at a glance.
                        _ => child(p, "fgColor").and_then(|c| color_of(c, theme)).or_else(|| child(p, "bgColor").and_then(|c| color_of(c, theme))),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let line = |b: roxmltree::Node, side: &str| -> Option<Line> {
        let n = child(b, side)?;
        let style = n.attribute("style")?;
        let width = match style {
            "none" => return None,
            "medium" | "mediumDashed" | "mediumDashDot" | "mediumDashDotDot" | "slantDashDot" => 2.0,
            "thick" => 3.0,
            "double" => 3.0,
            "hair" => 0.5,
            _ => 1.0,
        };
        Some(Line { width, color: child(n, "color").and_then(|c| color_of(c, theme)).unwrap_or(0), double: style == "double" })
    };
    let borders: Vec<Borders> = child(root, "borders")
        .map(|n| {
            n.children()
                .filter(|c| c.tag_name().name() == "border")
                .map(|b| Borders { left: line(b, "left").or_else(|| line(b, "start")), right: line(b, "right").or_else(|| line(b, "end")), top: line(b, "top"), bottom: line(b, "bottom") })
                .collect()
        })
        .unwrap_or_default();
    let Some(xfs) = child(root, "cellXfs") else { return Vec::new() };
    xfs.children()
        .filter(|c| c.tag_name().name() == "xf")
        .map(|xf| {
            let idx = |a: &str| xf.attribute(a).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            let id = idx("numFmtId") as u32;
            let numfmt = match (custom.get(&id), id) {
                (Some(c), _) => c.clone(),
                (None, 14) => short_date.to_string(),
                (None, 22) => format!("{short_date} h:mm"),
                (None, id) => numfmt::builtin(id).unwrap_or("General").to_string(),
            };
            let al = child(xf, "alignment");
            let h = match al.and_then(|a| a.attribute("horizontal")) {
                Some("left") => HAlign::Left,
                Some("center" | "centerContinuous" | "distributed") => HAlign::Center,
                Some("right") => HAlign::Right,
                Some("fill") => HAlign::Fill,
                Some("justify") => HAlign::Justify,
                _ => HAlign::General,
            };
            let v = match al.and_then(|a| a.attribute("vertical")) {
                Some("top") => VAlign::Top,
                Some("center" | "distributed" | "justify") => VAlign::Center,
                _ => VAlign::Bottom,
            };
            Style {
                font: fonts.get(idx("fontId")).cloned().unwrap_or_default(),
                fill: fills.get(idx("fillId")).copied().flatten(),
                borders: borders.get(idx("borderId")).copied().unwrap_or_default(),
                h,
                v,
                wrap: al.and_then(|a| a.attribute("wrapText")).is_some_and(|v| v == "1" || v == "true"),
                indent: al.and_then(|a| a.attribute("indent")).and_then(|v| v.parse().ok()).unwrap_or(0),
                numfmt,
            }
        })
        .collect()
}

// --- Shared strings and sheets --------------------------------------------------------------------------------

/// Text as it reads: characters XML can't hold are written "_x000B_" (and an underscore that would read as one,
/// "_x005F_"). A carriage return shows as nothing, as in Excel (line breaks are line feeds).
fn plain_text(s: String) -> String {
    if !s.contains("_x") && !s.contains('\r') {
        return s;
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(p) = rest.find("_x") {
        let code = rest.get(p + 2..p + 6).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()) && rest[p + 6..].starts_with('_'));
        let c = code.and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
        out.push_str(&rest[..p]);
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[p + 7..];
            }
            None => {
                out.push_str("_x");
                rest = &rest[p + 2..];
            }
        }
    }
    out.push_str(rest);
    out.retain(|c| c != '\r');
    out
}

/// A date as strict workbooks store them ("2026-01-15T09:30:00") as Excel's day count, and whether it has a time.
fn iso_serial(s: &str, date1904: bool) -> Option<(f64, bool)> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = match s.split_once('T') {
        Some((d, t)) => (Some(d), Some(t)),
        None if s.contains(':') => (None, Some(s)),
        None => (Some(s), None),
    };
    let mut v = 0.0;
    if let Some(d) = date {
        let mut p = d.split('-').map(|x| x.parse::<u32>().ok());
        let (y, m, d) = (p.next()??, p.next()??, p.next()??);
        v = numfmt::date_serial(y as i64, m, d, date1904)?;
    }
    let mut secs = 0.0;
    if let Some(t) = time {
        for (part, k) in t.split(':').zip([3600.0, 60.0, 1.0]) {
            secs += part.parse::<f64>().ok()? * k;
        }
    }
    Some((v + secs / 86400.0, secs != 0.0 || date.is_none()))
}

/// How far the workbook being read has got (rows and strings so far): a decode host that's still counting isn't hung.
pub static PROGRESS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn step() {
    PROGRESS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn read_shared(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let (mut in_t, mut in_ph) = (false, 0);
    for ev in Pull::new(s) {
        match ev {
            Ev::Start { name: "si", empty, .. } => {
                if empty {
                    out.push(String::new());
                } else {
                    cur = Some(String::new());
                }
            }
            Ev::End("si") => {
                step();
                out.push(plain_text(cur.take().unwrap_or_default()));
            }
            // Phonetic guides (Japanese readings) aren't part of the text.
            Ev::Start { name: "rPh", empty: false, .. } => in_ph += 1,
            Ev::End("rPh") => in_ph -= 1,
            Ev::Start { name: "t", empty: false, .. } => in_t = true,
            Ev::End("t") => in_t = false,
            Ev::Text(t) if in_t && in_ph == 0 => {
                if let Some(c) = cur.as_mut() {
                    c.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
}

struct SheetCtx<'a> {
    shared: &'a [String],
    styles: &'a [Style],
    date1904: bool,
}

/// What a cell shows: its value through its style's number format.
fn shown(kind: Kind, raw: &str, style: Option<&Style>, date1904: bool) -> (String, Option<u32>) {
    let code = style.map_or("General", |s| s.numfmt.as_str());
    match kind {
        Kind::Number => match raw.trim().parse::<f64>() {
            Ok(v) => {
                let s = numfmt::format(v, code, date1904);
                (s.text, s.color)
            }
            Err(_) => (raw.to_string(), None),
        },
        Kind::Bool => ((if raw.trim() == "1" || raw.eq_ignore_ascii_case("true") { "TRUE" } else { "FALSE" }).into(), None),
        Kind::Text => (numfmt::format_text(raw, code), None),
        Kind::Error => (raw.to_string(), None),
    }
}

fn read_sheet(s: &str, ctx: &SheetCtx, cells_left: &mut usize, sheet: &mut Sheet) -> bool {
    let mut truncated = false;
    let mut row: Option<Row> = None;
    let mut next_row = 0u32;
    let mut next_col = 0u32;
    // The cell being read: (column, style, type), its formula, value and inline text.
    let mut cell: Option<(u32, u32, String)> = None;
    let (mut f, mut v, mut is) = (None::<String>, None::<String>, String::new());
    let mut text_into: u8 = 0; // 1 = <f>, 2 = <v>, 3 = <is><t>
    // (Each shared formula, and the cell it's stored in.)
    let mut shared_formulas: HashMap<String, (String, u32, u32)> = HashMap::new();
    let mut at = (0u32, 0u32);
    let mut f_si: Option<String> = None;
    let finish = |sheet: &mut Sheet, row: &mut Option<Row>, last_col: &mut u32| {
        if let Some(r) = row.take() {
            if !r.cells.is_empty() || r.height.is_some() || r.hidden || r.style.is_some() {
                if let Some(c) = r.cells.last() {
                    *last_col = (*last_col).max(c.col);
                }
                if !r.cells.is_empty() {
                    sheet.last_row = sheet.last_row.max(r.row);
                }
                sheet.rows.push(r);
            }
        }
    };
    let mut last_col = 0u32;
    let shows = |style: Option<u32>| style.and_then(|s| ctx.styles.get(s as usize)).is_some_and(|s| s.fill.is_some() || s.borders != Borders::default());
    // An empty cell is kept when its style shows, or when it hides its row's or column's.
    let keeps = |sheet: &Sheet, row: &Option<Row>, col: u32, style: u32| {
        shows(Some(style)) || (sheet.styled_blanks && shows(row.as_ref().and_then(|r| r.style).or_else(|| sheet.col_style(col))))
    };
    for ev in Pull::new(s) {
        match ev {
            Ev::Start { name: "sheetFormatPr", attrs, .. } => {
                if let Some(w) = attr(attrs, "defaultColWidth").and_then(|v| v.parse::<f32>().ok()) {
                    sheet.default_w = width_px(w);
                } else if let Some(b) = attr(attrs, "baseColWidth").and_then(|v| v.parse::<f32>().ok()) {
                    // baseColWidth counts characters without the padding (5 px).
                    sheet.default_w = (b * MDW + 5.0).round();
                }
                if let Some(h) = attr(attrs, "defaultRowHeight").and_then(|v| v.parse::<f32>().ok()) {
                    sheet.default_h = (h * 96.0 / 72.0).round().max(1.0);
                }
                sheet.fit = !attr(attrs, "customHeight").is_some_and(|v| v == "1" || v == "true");
            }
            Ev::Start { name: "col", attrs, .. } => {
                let (Some(min), Some(max)) = (attr(attrs, "min").and_then(|v| v.parse::<u32>().ok()), attr(attrs, "max").and_then(|v| v.parse::<u32>().ok())) else { continue };
                let width = attr(attrs, "width").and_then(|v| v.parse::<f32>().ok()).map(width_px).unwrap_or(sheet.default_w);
                let hidden = attr(attrs, "hidden").is_some_and(|v| v == "1" || v == "true");
                let style = attr(attrs, "style").and_then(|v| v.parse::<u32>().ok());
                sheet.styled_blanks |= shows(style);
                sheet.cols.push(ColWidth { min, max: max.min(MAX_COLS), width, hidden, style });
            }
            Ev::Start { name: "sheetView", attrs, .. } => {
                if attr(attrs, "showGridLines").is_some_and(|v| v == "0" || v == "false") {
                    sheet.gridlines = false;
                }
            }
            Ev::Start { name: "pane", attrs, .. } => {
                if matches!(attr(attrs, "state").as_deref(), Some("frozen" | "frozenSplit")) {
                    sheet.freeze_cols = attr(attrs, "xSplit").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0) as u32;
                    sheet.freeze_rows = attr(attrs, "ySplit").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0) as u32;
                }
            }
            Ev::Start { name: "row", attrs, empty } => {
                finish(sheet, &mut row, &mut last_col);
                step();
                let r = attr(attrs, "r").and_then(|v| v.parse::<u32>().ok()).map(|r| r.saturating_sub(1)).unwrap_or(next_row);
                next_row = r + 1;
                next_col = 0;
                let height = attr(attrs, "ht").and_then(|v| v.parse::<f32>().ok()).map(|h| (h * 96.0 / 72.0).round());
                let hidden = attr(attrs, "hidden").is_some_and(|v| v == "1" || v == "true");
                let style = attr(attrs, "s").and_then(|v| v.parse::<u32>().ok()).filter(|_| attr(attrs, "customFormat").is_some_and(|v| v == "1" || v == "true"));
                sheet.styled_blanks |= shows(style);
                row = Some(Row { row: r, height, hidden, style, cells: Vec::new() });
                if empty {
                    finish(sheet, &mut row, &mut last_col);
                }
            }
            Ev::End("row") => finish(sheet, &mut row, &mut last_col),
            Ev::Start { name: "c", attrs, empty } => {
                let col = attr(attrs, "r").and_then(|r| parse_ref(&r)).map(|(_, c)| c).unwrap_or(next_col);
                next_col = col + 1;
                at = (row.as_ref().map_or(0, |r| r.row), col);
                let style = attr(attrs, "s").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                let t = attr(attrs, "t").map(|t| t.into_owned()).unwrap_or_else(|| "n".into());
                cell = Some((col, style, t));
                f = None;
                v = None;
                is.clear();
                f_si = None;
                if empty {
                    cell = None;
                    if keeps(sheet, &row, col, style) {
                        if let Some(r) = row.as_mut() {
                            r.cells.push(Cell { col, text: String::new(), raw: String::new(), kind: Kind::Text, style, formula: None, color: None });
                        }
                    }
                }
            }
            Ev::Start { name: "f", attrs, empty } => {
                f_si = attr(attrs, "si").map(|s| s.into_owned()).filter(|_| attr(attrs, "t").as_deref() == Some("shared"));
                if !empty {
                    text_into = 1;
                } else if let Some(si) = &f_si {
                    f = shared_formulas.get(si).map(|(ff, r, c)| moved_formula(ff, at.0 as i64 - *r as i64, at.1 as i64 - *c as i64));
                }
            }
            Ev::End("f") => {
                text_into = 0;
                if let (Some(si), Some(ff)) = (&f_si, &f) {
                    shared_formulas.entry(si.clone()).or_insert_with(|| (ff.clone(), at.0, at.1));
                }
            }
            Ev::Start { name: "v", empty: false, .. } => text_into = 2,
            Ev::End("v") => text_into = 0,
            Ev::Start { name: "t", empty: false, .. } if cell.is_some() => text_into = 3,
            Ev::End("t") => text_into = 0,
            Ev::Start { name: "rPh", empty: false, .. } => text_into = 9,
            Ev::End("rPh") => text_into = 0,
            Ev::Text(t) => match text_into {
                1 => f.get_or_insert_with(String::new).push_str(&t),
                2 => v.get_or_insert_with(String::new).push_str(&t),
                3 => is.push_str(&t),
                _ => {}
            },
            Ev::End("c") => {
                let Some((col, style, t)) = cell.take() else { continue };
                // A date stored as one, and whether it has a time.
                let mut timed = None;
                let (kind, raw) = match t.as_str() {
                    "s" => (Kind::Text, v.as_deref().and_then(|i| i.trim().parse::<usize>().ok()).and_then(|i| ctx.shared.get(i)).cloned().unwrap_or_default()),
                    "inlineStr" => (Kind::Text, plain_text(std::mem::take(&mut is))),
                    "str" => (Kind::Text, plain_text(v.take().unwrap_or_default())),
                    "b" => (Kind::Bool, v.take().unwrap_or_default()),
                    "e" => (Kind::Error, v.take().unwrap_or_default()),
                    "d" => {
                        let t = v.take().unwrap_or_default();
                        match iso_serial(&t, ctx.date1904) {
                            Some((n, time)) => {
                                timed = Some(time);
                                (Kind::Number, n.to_string())
                            }
                            None => (Kind::Text, t),
                        }
                    }
                    _ => (Kind::Number, v.take().unwrap_or_default()),
                };
                if raw.is_empty() && f.is_none() && !keeps(sheet, &row, col, style) {
                    continue;
                }
                if *cells_left == 0 {
                    truncated = true;
                    continue;
                }
                *cells_left -= 1;
                let st = ctx.styles.get(style as usize);
                let (text, color) = match timed.filter(|_| st.is_none_or(|s| s.numfmt.eq_ignore_ascii_case("general"))) {
                    _ if raw.is_empty() => (String::new(), None),
                    // No format of its own: still a date, not a day count.
                    Some(time) => (raw.parse().map_or(raw.clone(), |v| numfmt::format(v, if time { "yyyy-mm-dd hh:mm:ss" } else { "yyyy-mm-dd" }, ctx.date1904).text), None),
                    None => shown(kind, &raw, st, ctx.date1904),
                };
                if let Some(r) = row.as_mut() {
                    r.cells.push(Cell { col, text, raw, kind, style, formula: f.take(), color });
                }
            }
            Ev::Start { name: "mergeCell", attrs, .. } => {
                if let Some(m) = attr(attrs, "ref").and_then(|r| parse_range(&r)) {
                    sheet.merges.push(m);
                }
            }
            _ => {}
        }
    }
    finish(sheet, &mut row, &mut last_col);
    sheet.rows.sort_by_key(|r| r.row);
    sheet.rows.dedup_by_key(|r| r.row);
    for r in &mut sheet.rows {
        r.cells.sort_by_key(|c| c.col);
        r.cells.dedup_by_key(|c| c.col);
    }
    sheet.last_col = last_col.max(sheet.merges.iter().map(|m| m.c1).max().unwrap_or(0));
    sheet.last_row = sheet.last_row.max(sheet.merges.iter().map(|m| m.r1).max().unwrap_or(0));
    sheet.index_merges();
    truncated
}

// --- The package ----------------------------------------------------------------------------------------------

struct Package {
    zip: zip::ZipArchive<Cursor<Vec<u8>>>,
}

impl Package {
    fn part(&mut self, name: &str) -> Option<String> {
        let f = self.zip.by_name(name.trim_start_matches('/')).ok()?;
        if f.size() > MAX_PART {
            return None;
        }
        let mut s = String::with_capacity(f.size() as usize);
        f.take(MAX_PART).read_to_string(&mut s).ok()?;
        Some(s)
    }
    fn rels(&mut self, part: &str) -> HashMap<String, String> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let path = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
        let Some(s) = self.part(&path) else { return HashMap::new() };
        let Ok(x) = Xml::parse(&s) else { return HashMap::new() };
        x.descendants()
            .filter(|n| n.has_tag_name("Relationship") && n.attribute("TargetMode") != Some("External"))
            .filter_map(|n| Some((n.attribute("Id")?.to_string(), resolve(dir, n.attribute("Target")?))))
            .collect()
    }
}

fn resolve(dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = if dir.is_empty() { Vec::new() } else { dir.split('/').collect() };
    for p in target.split('/') {
        match p {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// The locale's short date (Windows' setting), as a number format code (built-in format 14).
pub fn locale_short_date() -> String {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SSHORTDATE};
    let mut buf = [0u16; 80];
    let n = unsafe { GetLocaleInfoEx(windows::core::PCWSTR::null(), LOCALE_SSHORTDATE, Some(&mut buf)) };
    if n <= 1 {
        return "m/d/yyyy".into();
    }
    numfmt::short_date_code(&String::from_utf16_lossy(&buf[..n as usize - 1]))
}

pub fn open(path: &Path) -> Result<Workbook, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    read(bytes, &locale_short_date())
}

pub fn read(bytes: Vec<u8>, short_date: &str) -> Result<Workbook, String> {
    let zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "not an Excel workbook (it isn't a zip package)".to_string())?;
    let mut pkg = Package { zip };
    let main = pkg
        .part("_rels/.rels")
        .and_then(|s| {
            let x = Xml::parse(&s).ok()?;
            x.descendants().filter(|n| n.has_tag_name("Relationship")).find(|n| n.attribute("Type").is_some_and(|t| t.ends_with("/officeDocument"))).and_then(|n| n.attribute("Target")).map(|t| resolve("", t))
        })
        .unwrap_or_else(|| "xl/workbook.xml".into());
    let wb_xml = pkg.part(&main).ok_or("the workbook has no xl/workbook.xml")?;
    let rels = pkg.rels(&main);
    let find = |rels: &HashMap<String, String>, kind: &str| rels.values().find(|t| t.rsplit('/').next().is_some_and(|f| f.starts_with(kind))).cloned();
    let theme = find(&rels, "theme").and_then(|p| pkg.part(&p)).map(|s| theme_colors(&s)).unwrap_or_else(|| theme_colors(""));
    let styles = find(&rels, "styles").and_then(|p| pkg.part(&p)).map(|s| read_styles(&s, &theme, short_date)).unwrap_or_default();
    let shared = find(&rels, "sharedStrings").and_then(|p| pkg.part(&p)).map(|s| read_shared(&s)).unwrap_or_default();
    let x = Xml::parse(&wb_xml).map_err(|e| format!("the workbook's XML is broken ({e})"))?;
    let date1904 = x.descendants().find(|n| n.tag_name().name() == "workbookPr").and_then(|n| n.attribute("date1904")).is_some_and(|v| v == "1" || v == "true");
    let ctx = SheetCtx { shared: &shared, styles: &styles, date1904 };
    let mut sheets = Vec::new();
    let mut cells_left = MAX_CELLS;
    let mut truncated = false;
    for s in x.descendants().filter(|n| n.tag_name().name() == "sheet") {
        let name = s.attribute("name").unwrap_or("Sheet").to_string();
        let hidden = matches!(s.attribute("state"), Some("hidden" | "veryHidden"));
        let rid = s.attributes().find(|a| a.name() == "id").map(|a| a.value().to_string());
        let part = rid.and_then(|r| rels.get(&r).cloned());
        let mut sheet = Sheet { name, hidden, ..Default::default() };
        match part {
            Some(p) if p.contains("worksheets/") => {
                if let Some(xml) = pkg.part(&p) {
                    truncated |= read_sheet(&xml, &ctx, &mut cells_left, &mut sheet);
                }
            }
            _ => sheet.chart = true,
        }
        sheets.push(sheet);
    }
    if sheets.is_empty() {
        return Err("the workbook has no sheets".into());
    }
    Ok(Workbook { sheets, styles, truncated })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn package(parts: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for (n, b) in parts {
                z.start_file(*n, o).unwrap();
                z.write_all(b.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    const NS: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

    pub(crate) fn sample() -> Vec<u8> {
        let wb = format!(r#"<workbook {NS}><workbookPr/><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/><sheet name="Notes" sheetId="2" r:id="rId2" state="hidden"/></sheets></workbook>"#);
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
            <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
            <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
            <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#;
        let styles = format!(
            r#"<styleSheet {NS}><numFmts count="1"><numFmt numFmtId="164" formatCode="&quot;$&quot;#,##0.00"/></numFmts>
            <fonts><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="14"/><color rgb="FFFF0000"/><name val="Calibri"/></font></fonts>
            <fills><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor theme="4" tint="0.79998"/></patternFill></fill></fills>
            <borders><border/><border><left style="thin"><color auto="1"/></left><bottom style="medium"><color rgb="FF0000FF"/></bottom></border></borders>
            <cellXfs><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/><xf numFmtId="164" fontId="1" fillId="2" borderId="1" applyNumberFormat="1"><alignment horizontal="center" wrapText="1"/></xf><xf numFmtId="14" fontId="0" fillId="0" borderId="0"/><xf numFmtId="10"/></cellXfs></styleSheet>"#
        );
        let shared = format!(r#"<sst {NS}><si><t>Item</t></si><si><r><t>Total </t></r><r><rPr><b/></rPr><t>cost</t></r></si></sst>"#);
        let sheet1 = format!(
            r#"<worksheet {NS}><sheetViews><sheetView><pane ySplit="1" topLeftCell="A2" state="frozen"/></sheetView></sheetViews>
            <sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="20" customWidth="1"/><col min="3" max="4" width="2" hidden="1"/></cols>
            <sheetData><row r="1" ht="24" customHeight="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s" s="1"><v>1</v></c></row>
            <row r="3"><c r="A3"><v>1234.5</v></c><c r="B3" s="1"><f>A3*2</f><v>2469</v></c><c r="C3" s="2"><v>45000</v></c><c r="E3" s="3"><v>0.125</v></c>
            <c r="F3" t="b"><v>1</v></c><c r="G3" t="e"><v>#DIV/0!</v></c><c r="H3" t="inlineStr"><is><t>inline</t></is></c><c r="I3" t="str"><f>"a"&amp;"b"</f><v>ab</v></c></row></sheetData>
            <mergeCells><mergeCell ref="A5:C6"/></mergeCells></worksheet>"#
        );
        let sheet2 = format!(r#"<worksheet {NS}><sheetData/></worksheet>"#);
        let root = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        package(&[
            ("_rels/.rels", root),
            ("xl/workbook.xml", &wb),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/styles.xml", &styles),
            ("xl/sharedStrings.xml", &shared),
            ("xl/worksheets/sheet1.xml", &sheet1),
            ("xl/worksheets/sheet2.xml", &sheet2),
        ])
    }

    #[test]
    fn reads_cells_styles_and_layout() {
        let wb = read(sample(), "d/mm/yyyy").unwrap();
        assert_eq!(wb.sheets.len(), 2);
        let s = &wb.sheets[0];
        assert_eq!(s.name, "Budget");
        assert!(wb.sheets[1].hidden);
        assert_eq!((s.freeze_rows, s.freeze_cols), (1, 0));
        assert_eq!(s.cell(0, 0).unwrap().text, "Item");
        assert_eq!(s.cell(0, 1).unwrap().text, "Total cost");
        assert_eq!(s.cell(2, 0).unwrap().text, "1234.5");
        let b3 = s.cell(2, 1).unwrap();
        assert_eq!((b3.text.as_str(), b3.formula.as_deref()), ("$2,469.00", Some("A3*2")));
        assert_eq!(s.cell(2, 2).unwrap().text, "15/03/2023");
        assert_eq!(s.cell(2, 4).unwrap().text, "12.50%");
        assert_eq!(s.cell(2, 5).unwrap().text, "TRUE");
        assert_eq!(s.cell(2, 6).unwrap().text, "#DIV/0!");
        assert_eq!(s.cell(2, 7).unwrap().text, "inline");
        assert_eq!(s.cell(2, 8).unwrap().text, "ab");
        assert_eq!(s.col_width(0), width_px(20.0));
        assert_eq!(s.col_width(2), 0.0);
        assert_eq!(s.col_width(1), s.default_w);
        assert_eq!(s.row_height(0), 32.0);
        assert_eq!(s.row_height(1), 20.0);
        assert_eq!(s.merge_at(5, 1), Some(Range { r0: 4, c0: 0, r1: 5, c1: 2 }));
        assert_eq!((s.last_row, s.last_col), (5, 8));
        let st = wb.style(1);
        assert!(st.font.bold && st.wrap);
        assert_eq!(st.font.color, Some(0xFF0000));
        assert_eq!(st.h, HAlign::Center);
        assert_eq!(st.borders.bottom.unwrap(), Line { width: 2.0, color: 0x0000FF, double: false });
        assert_eq!(st.borders.left.unwrap().color, 0);
        // accent1 (#4472C4) at tint 0.8: a pale blue.
        let fill = st.fill.unwrap();
        assert!(fill >> 16 > 0xC0 && fill & 0xFF > 0xE0, "{fill:06X}");
    }

    /// A formula filled down or across is stored once: each cell shows its own.
    #[test]
    fn shared_formulas_move_with_their_cells() {
        let xml = format!(
            r#"<worksheet {NS}><sheetData>
            <row r="2"><c r="C2"><f t="shared" ref="C2:D4" si="0">A2*$B$1+SUM(A$1:A2)+LOG10(A2)+'My A1 sheet'!A2+Tax1!B2&amp;"A2"</f><v>1</v></c><c r="D2"><f t="shared" si="0"/><v>1</v></c></row>
            <row r="3"><c r="C3"><f t="shared" si="0"/><v>1</v></c></row>
            <row r="4"><c r="A4"><f t="shared" ref="A4:A9" si="1">B$2:B4+SUM(D:D)+SUM(4:$5)+Rate_A1+T1[A1]+B1.5</f><v>1</v></c></row>
            <row r="5"><c r="B5"><f t="shared" si="1"/><v>1</v></c></row>
            </sheetData></worksheet>"#
        );
        let ctx = SheetCtx { shared: &[], styles: &[], date1904: false };
        let mut s = Sheet::default();
        read_sheet(&xml, &ctx, &mut 1000, &mut s);
        let f = |r: u32, c: u32| s.cell(r, c).unwrap().formula.clone().unwrap();
        assert_eq!(f(1, 2), "A2*$B$1+SUM(A$1:A2)+LOG10(A2)+'My A1 sheet'!A2+Tax1!B2&\"A2\"");
        assert_eq!(f(2, 2), "A3*$B$1+SUM(A$1:A3)+LOG10(A3)+'My A1 sheet'!A3+Tax1!B3&\"A2\"");
        assert_eq!(f(1, 3), "B2*$B$1+SUM(B$1:B2)+LOG10(B2)+'My A1 sheet'!B2+Tax1!C2&\"A2\"");
        assert_eq!(f(4, 1), "C$2:C5+SUM(E:E)+SUM(5:$5)+Rate_A1+T1[A1]+B1.5");
    }

    fn styled(fills: usize) -> Vec<Style> {
        (0..=fills).map(|i| Style { fill: (i > 0).then_some(i as u32), numfmt: "General".into(), ..Default::default() }).collect()
    }

    /// A colour set on a whole row or column shows where no cell is stored; a stored cell without one hides it.
    #[test]
    fn cells_without_styles_are_in_excels_font() {
        let s = Style::default();
        assert_eq!((s.font.name.as_str(), s.font.size), ("Calibri", 11.0));
    }

    #[test]
    fn whole_rows_and_columns_have_styles() {
        let xml = format!(
            r#"<worksheet {NS}><cols><col min="2" max="3" width="9" style="1"/></cols><sheetData>
            <row r="2" s="2" customFormat="1"><c r="A2" s="2"><v>1</v></c></row>
            <row r="3" s="2"><c r="B3"/><c r="C3" s="1"/></row></sheetData></worksheet>"#
        );
        let styles = styled(2);
        let ctx = SheetCtx { shared: &[], styles: &styles, date1904: false };
        let mut s = Sheet::default();
        read_sheet(&xml, &ctx, &mut 1000, &mut s);
        assert_eq!(s.blank_style(0, 1), Some(1));
        assert_eq!(s.blank_style(0, 0), None);
        assert_eq!(s.blank_style(1, 1), Some(2), "a row's goes before a column's");
        assert_eq!(s.blank_style(900, 2), Some(1));
        assert_eq!(s.blanks((0, 3), (0, 3)), vec![(0, 1, 1), (0, 2, 1), (1, 1, 2), (1, 2, 2)]);
        assert_eq!(s.cell(2, 1).unwrap().style, 0);
    }

    #[test]
    fn escapes_and_iso_dates() {
        let sh = read_shared(&format!(r#"<sst {NS}><si><t>one_x000D_&#10;two_x005F_x000D_ a_xb_x00e9_</t></si></sst>"#));
        assert_eq!(sh[0], "one\ntwo_x000D_ a_xbé");
        let xml = format!(
            r#"<worksheet {NS}><sheetData><row r="1"><c r="A1" t="d"><v>2026-01-15T00:00:00</v></c><c r="B1" t="d"><v>2026-01-15T09:30:00Z</v></c>
            <c r="C1" s="1" t="d"><v>2026-01-15</v></c><c r="D1" t="d"><v>soon</v></c></row></sheetData></worksheet>"#
        );
        let mut styles = styled(1);
        styles[1].numfmt = "d mmm yyyy".into();
        let mut s = Sheet::default();
        read_sheet(&xml, &SheetCtx { shared: &[], styles: &styles, date1904: false }, &mut 1000, &mut s);
        let t = |c: u32| s.cell(0, c).unwrap().text.clone();
        assert_eq!((t(0).as_str(), t(1).as_str(), t(2).as_str(), t(3).as_str()), ("2026-01-15", "2026-01-15 09:30:00", "15 Jan 2026", "soon"));
        assert_eq!(s.cell(0, 0).unwrap().raw, "46037");
        assert_eq!(iso_serial("1900-01-01", false), Some((1.0, false)));
        assert_eq!(iso_serial("1904-01-02", true), Some((1.0, false)));
        assert_eq!(iso_serial("12:00:00", false), Some((0.5, true)));
    }

    #[test]
    fn names_and_refs() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(16383), "XFD");
        assert_eq!(parse_ref("B12"), Some((11, 1)));
        assert_eq!(parse_ref("$AA$3"), Some((2, 26)));
        assert_eq!(parse_ref("12"), None);
        assert_eq!(width_px(9.140625), 64.0);
        assert_eq!(tint(0x4472C4, 0.0), 0x4472C4);
        assert_eq!(tint(0x000000, 0.5), 0x808080);
    }

    /// `LOOKER_XLSX=<file> cargo test -- --ignored --nocapture dumps_a_workbook`: each sheet's first rows as shown.
    #[test]
    #[ignore]
    fn dumps_a_workbook() {
        let p = std::env::var("LOOKER_XLSX").expect("LOOKER_XLSX");
        let t = std::time::Instant::now();
        let wb = open(Path::new(&p)).unwrap();
        println!("read in {:?}, {} styles, truncated {}", t.elapsed(), wb.styles.len(), wb.truncated);
        for s in &wb.sheets {
            println!("== {} (hidden {}, freeze {}x{}, last {}x{}, merges {:?})", s.name, s.hidden, s.freeze_rows, s.freeze_cols, s.last_row, s.last_col, s.merges);
            for r in s.rows.iter().take(18) {
                let cells: Vec<String> = r.cells.iter().map(|c| format!("{}{}={:?}{}", col_name(c.col), r.row + 1, c.text, c.formula.as_ref().map_or(String::new(), |f| format!(" [={f}]")))).collect();
                println!("  {}", cells.join("  "));
            }
        }
    }

    #[test]
    fn refuses_what_isnt_a_workbook() {
        assert!(read(b"nope".to_vec(), "d/mm/yyyy").is_err());
    }

    /// The indexed lookup finds what a plain search through every merge finds, everywhere.
    #[test]
    fn merge_lookup_matches_a_plain_search() {
        let mut s = Sheet::default();
        let rg = |r0, c0, r1, c1| Range { r0, c0, r1, c1 };
        s.merges = vec![rg(10, 0, 40, 1), rg(2, 3, 2, 6), rg(12, 2, 13, 2), rg(0, 0, 0, 8), rg(41, 0, 41, 0), rg(5, 5, 60, 5)];
        let plain = s.clone();
        s.index_merges();
        for r in 0..70 {
            for c in 0..10 {
                assert_eq!(s.merge_at(r, c), plain.merge_at(r, c), "({r}, {c})");
            }
        }
    }
}
