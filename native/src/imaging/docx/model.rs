//! A Word document read into what Looker draws: sections of paragraphs and tables, each paragraph's runs with
//! their formatting resolved through the styles (document defaults, table style, paragraph style, numbering,
//! character style, direct formatting, in Word's order), list labels counted in document order, and the
//! pictures' bytes. Pure Rust (zip + roxmltree): no Word, no Windows API, so it is unit tested here.
//!
//! Units: everything is in 96-dpi pixels (DIPs) once read: twips / 15, half points × 2/3, EMU / 9525.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use roxmltree::{Document as Xml, Node};

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const WP: &str = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
const MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
const VML: &str = "urn:schemas-microsoft-com:vml";

/// Past this a part isn't read (a zip bomb, or not a document Looker can lay out in reasonable time).
const MAX_PART: u64 = 64 << 20;
/// Pictures past this many bytes in all are left as grey boxes.
const MAX_MEDIA: u64 = 256 << 20;
/// Tables inside tables inside tables...: past this depth the rest is left out.
const MAX_DEPTH: usize = 12;

pub fn twips(v: f32) -> f32 {
    v / 15.0
}
fn emu(v: f32) -> f32 {
    v / 9525.0
}
/// Points to pixels.
pub fn pt(v: f32) -> f32 {
    v * 96.0 / 72.0
}

// --- The model --------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vert {
    Super,
    Sub,
}

/// Run formatting; `None` = not said at this level (the level under it shows through).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunProps {
    pub font: Option<String>,
    /// Points.
    pub size: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strike: Option<bool>,
    /// A double line through (drawn as one): turning one of the two off leaves the other.
    pub dstrike: Option<bool>,
    /// 0xRRGGBB; `Some(None)` = "auto" (black on the white page).
    pub color: Option<Option<u32>>,
    pub highlight: Option<Option<u32>>,
    /// The shading behind the run, which its highlight goes over.
    pub shade: Option<Option<u32>>,
    pub caps: Option<bool>,
    pub small_caps: Option<bool>,
    pub vert: Option<Option<Vert>>,
    pub hidden: Option<bool>,
}

impl RunProps {
    pub fn over(&mut self, o: &RunProps) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(font, size, bold, italic, underline, strike, dstrike, color, highlight, shade, caps, small_caps, vert, hidden);
    }
    pub fn struck(&self) -> bool {
        self.strike == Some(true) || self.dstrike == Some(true)
    }
    /// What's behind the run: its highlight, else its shading.
    pub fn back(&self) -> Option<u32> {
        self.highlight.flatten().or(self.shade.flatten())
    }
    pub fn size_px(&self) -> f32 {
        let s = pt(self.size.unwrap_or(11.0));
        if self.vert.flatten().is_some() { s * 0.65 } else if self.small_caps == Some(true) { s * 0.8 } else { s }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineRule {
    /// A multiple of single spacing (1.0, 1.15...).
    Auto(f32),
    Exact(f32),
    AtLeast(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Border {
    pub width: f32,
    pub color: u32,
    /// Pixels between the border and what it borders.
    pub space: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParaProps {
    pub align: Option<Align>,
    pub left: Option<f32>,
    pub right: Option<f32>,
    /// Positive = first-line indent, negative = hanging.
    pub first: Option<f32>,
    pub before: Option<f32>,
    pub after: Option<f32>,
    pub line: Option<LineRule>,
    pub keep_next: Option<bool>,
    pub break_before: Option<bool>,
    pub widow: Option<bool>,
    pub contextual: Option<bool>,
    pub shading: Option<Option<u32>>,
    pub border_top: Option<Option<Border>>,
    pub border_bottom: Option<Option<Border>>,
    /// (numId, level); numId 0 = numbering turned off.
    pub num: Option<(u32, usize)>,
    /// Custom tab stops: (position, right aligned?, leader dots?).
    pub tabs: Option<Vec<Tab>>,
    /// Lines snap to the section's document grid (on unless a paragraph says otherwise).
    pub snap: Option<bool>,
    /// Right to left: it starts at the right, and its left indent is from there.
    pub rtl: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tab {
    pub pos: f32,
    pub kind: TabKind,
    pub dots: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Left,
    Center,
    Right,
    Clear,
}

impl ParaProps {
    pub fn over(&mut self, o: &ParaProps) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(align, left, right, first, before, after, line, keep_next, break_before, widow, contextual, shading, border_top, border_bottom, num, snap, rtl);
        // Tab stops add up through the levels; a "clear" removes one from under it.
        if let Some(t) = &o.tabs {
            let mut all = self.tabs.take().unwrap_or_default();
            for s in t {
                all.retain(|x| (x.pos - s.pos).abs() > 0.5);
                if s.kind != TabKind::Clear {
                    all.push(*s);
                }
            }
            all.sort_by(|a, b| a.pos.total_cmp(&b.pos));
            self.tabs = Some(all);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    /// The page's number, in a format of the field's own (`PAGE \* roman`) or the section's.
    Page(Option<&'static str>),
    Pages,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text(String, RunProps),
    Tab(RunProps),
    LineBreak(RunProps),
    Image(Image),
    /// Replaced per page (headers and footers only; the body shows Word's cached result).
    Field(Field, RunProps),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// In the line, like a big character.
    Inline,
    /// On a line of its own (square/tight/top-and-bottom wrapping: the text isn't wrapped round it).
    Block,
    /// Over or under the text at a fixed spot, taking no room: x from the page or margin, y from the page,
    /// margin or paragraph (`from_para`).
    Absolute { x: f32, y: f32, x_margin: bool, y_from: YFrom, align_x: Option<Align> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YFrom {
    Page,
    Margin,
    Paragraph,
}

/// A picture as it's drawn: which part of it (`crop`), turned and mirrored about its middle.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Pic {
    /// The picture's part in the package ("word/media/image1.png"); empty = none could be found.
    pub part: String,
    /// Its place before it's turned: in its `Image`'s box, on the page once laid out.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// How much is cut off its left, top, right and bottom, as shares of it (less than nothing = room added).
    pub crop: [f32; 4],
    /// Degrees clockwise.
    pub turn: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Pic {
    pub fn moved(&self, dx: f32, dy: f32, k: f32) -> Pic {
        Pic { x: self.x * k + dx, y: self.y * k + dy, w: self.w * k, h: self.h * k, ..self.clone() }
    }
    /// The room it takes once turned.
    fn room(&self) -> (f32, f32) {
        let (s, c) = self.turn.to_radians().sin_cos();
        ((self.w * c).abs() + (self.h * s).abs(), (self.w * s).abs() + (self.h * c).abs())
    }
}

/// A picture, or a group of them, in the text.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub pics: Vec<Pic>,
    pub w: f32,
    pub h: f32,
    pub place: Place,
    pub behind: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Para {
    pub props: ParaProps,
    /// The paragraph mark's formatting (an empty paragraph's line height comes from it).
    pub mark: RunProps,
    pub inlines: Vec<Inline>,
    /// The list label ("1.", "•") and its formatting.
    pub label: Option<(String, RunProps)>,
    pub style: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Para(Para),
    Table(Table),
    /// A page break (`w:br w:type="page"`, between the two halves of the paragraph it was in).
    PageBreak,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sides<T> {
    pub top: T,
    pub left: T,
    pub bottom: T,
    pub right: T,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TableBorders {
    pub top: Option<Border>,
    pub left: Option<Border>,
    pub bottom: Option<Border>,
    pub right: Option<Border>,
    pub inside_h: Option<Border>,
    pub inside_v: Option<Border>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VMerge {
    #[default]
    No,
    Restart,
    Continue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VAlign {
    #[default]
    Top,
    Center,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Cell {
    pub span: usize,
    pub width: Option<f32>,
    pub vmerge: VMerge,
    pub valign: VAlign,
    pub shading: Option<u32>,
    /// Per side: `Some(None)` = the cell says no border there.
    pub borders: Sides<Option<Option<Border>>>,
    pub margins: Sides<Option<f32>>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// (height, exact?).
    pub height: Option<(f32, bool)>,
    pub header: bool,
    /// Kept on one page when it fits one (`cantSplit`).
    pub whole: bool,
    /// Grid columns skipped before the first cell.
    pub before: usize,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Table {
    pub cols: Vec<f32>,
    /// A share of the text column (tblW type="pct"), else None.
    pub pct: Option<f32>,
    pub rows: Vec<Row>,
    pub borders: TableBorders,
    pub indent: f32,
    pub align: Align,
    pub margins: Sides<f32>,
    pub shading: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct HeaderFooter {
    pub default: Option<Vec<Block>>,
    pub first: Option<Vec<Block>>,
    pub even: Option<Vec<Block>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub page_w: f32,
    pub page_h: f32,
    pub margin: Sides<f32>,
    pub header_dist: f32,
    pub footer_dist: f32,
    pub headers: HeaderFooter,
    pub footers: HeaderFooter,
    pub title_page: bool,
    /// Starts on the page the last section ended on.
    pub continuous: bool,
    /// An East Asian document grid's line pitch: every line takes a whole number of these.
    pub grid: Option<f32>,
    /// The number its first page has (else it goes on from the page before), and how page numbers are written.
    pub page_start: Option<i64>,
    pub page_fmt: String,
    pub blocks: Vec<Block>,
}

impl Default for Section {
    fn default() -> Self {
        // Letter with Word's one-inch margins.
        Section {
            page_w: 816.0,
            page_h: 1056.0,
            margin: Sides { top: 96.0, left: 96.0, bottom: 96.0, right: 96.0 },
            header_dist: 48.0,
            footer_dist: 48.0,
            headers: HeaderFooter::default(),
            footers: HeaderFooter::default(),
            title_page: false,
            continuous: false,
            grid: None,
            page_start: None,
            page_fmt: "decimal".into(),
            blocks: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Document {
    pub sections: Vec<Section>,
    /// Picture bytes by part name.
    pub media: HashMap<String, Vec<u8>>,
    pub default_tab: f32,
    pub even_odd_headers: bool,
    /// Word's compatibility mode (15 = Word 2013 and later; older files lay some things out differently).
    pub compat: u32,
}

// --- The package ------------------------------------------------------------------------------------

struct Package {
    zip: zip::ZipArchive<Cursor<Vec<u8>>>,
    media_bytes: u64,
}

impl Package {
    fn part(&mut self, name: &str) -> Option<String> {
        let name = name.trim_start_matches('/');
        let f = self.zip.by_name(name).ok()?;
        if f.size() > MAX_PART {
            return None;
        }
        let mut s = String::new();
        f.take(MAX_PART).read_to_string(&mut s).ok()?;
        Some(if s.contains(STRICT) { transitional(s) } else { s })
    }

    fn bytes(&mut self, name: &str) -> Option<Vec<u8>> {
        let f = self.zip.by_name(name.trim_start_matches('/')).ok()?;
        if f.size() > MAX_PART || self.media_bytes + f.size() > MAX_MEDIA {
            return None;
        }
        let mut v = Vec::with_capacity(f.size() as usize);
        f.take(MAX_PART).read_to_end(&mut v).ok()?;
        self.media_bytes += v.len() as u64;
        Some(v)
    }

    /// A part's relationships: id -> target part (resolved against the part's folder).
    fn rels(&mut self, part: &str) -> HashMap<String, String> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let path = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
        let Some(s) = self.part(&path) else { return HashMap::new() };
        let Ok(x) = Xml::parse(&s) else { return HashMap::new() };
        x.descendants()
            .filter(|n| n.has_tag_name("Relationship"))
            .filter(|n| n.attribute("TargetMode") != Some("External"))
            .filter_map(|n| Some((n.attribute("Id")?.to_string(), resolve(dir, n.attribute("Target")?))))
            .collect()
    }
}

/// "Strict Open XML" documents say the same things in namespaces of their own.
const STRICT: &str = "http://purl.oclc.org/ooxml/";

/// A strict part with the usual namespaces.
fn transitional(s: String) -> String {
    [
        ("wordprocessingml/main", W),
        ("officeDocument/relationships", R),
        ("drawingml/main", A),
        ("drawingml/wordprocessingDrawing", WP),
        ("drawingml/picture", "http://schemas.openxmlformats.org/drawingml/2006/picture"),
    ]
    .iter()
    .fold(s, |s, (from, to)| s.replace(&format!("{STRICT}{from}"), to))
}

/// "media/image1.png" from "word" -> "word/media/image1.png"; "../x" climbs; "/word/x" is absolute.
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

// --- XML helpers ------------------------------------------------------------------------------------

fn is(n: &Node, ns: &str, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name && n.tag_name().namespace() == Some(ns)
}
fn w<'a, 'i>(n: &Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| is(c, W, name))
}
fn wattr<'a>(n: &Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attribute((W, name)).or_else(|| n.attributes().find(|a| a.name() == name).map(|a| a.value()))
}
fn wval<'a>(n: &Node<'a, '_>) -> Option<&'a str> {
    wattr(n, "val")
}
fn num(s: Option<&str>) -> Option<f32> {
    let s = s?.trim();
    // Some writers put units on measures ("12pt", "1.5in"); twips are bare.
    if let Some(v) = s.strip_suffix("pt") {
        return v.parse::<f32>().ok().map(|v| v * 20.0);
    }
    if let Some(v) = s.strip_suffix("in") {
        return v.parse::<f32>().ok().map(|v| v * 1440.0);
    }
    if let Some(v) = s.strip_suffix("cm") {
        return v.parse::<f32>().ok().map(|v| v * 567.0);
    }
    if let Some(v) = s.strip_suffix("mm") {
        return v.parse::<f32>().ok().map(|v| v * 56.7);
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}
fn tw(n: &Node, name: &str) -> Option<f32> {
    num(wattr(n, name)).map(twips)
}
/// A toggle (`<w:b/>`, `<w:b w:val="0"/>`).
fn on(n: &Node) -> bool {
    !matches!(wval(n), Some("0" | "false" | "off" | "none"))
}
fn hex(s: &str) -> Option<u32> {
    if s.len() == 6 { u32::from_str_radix(s, 16).ok() } else { None }
}

fn highlight(name: &str) -> Option<u32> {
    Some(match name {
        "yellow" => 0xFFFF00,
        "green" => 0x00FF00,
        "cyan" => 0x00FFFF,
        "magenta" => 0xFF00FF,
        "blue" => 0x0000FF,
        "red" => 0xFF0000,
        "darkBlue" => 0x000080,
        "darkCyan" => 0x008080,
        "darkGreen" => 0x008000,
        "darkMagenta" => 0x800080,
        "darkRed" => 0x800000,
        "darkYellow" => 0x808000,
        "darkGray" => 0x808080,
        "lightGray" => 0xC0C0C0,
        "black" => 0x000000,
        "white" => 0xFFFFFF,
        _ => return None,
    })
}

fn border(n: &Node) -> Option<Border> {
    match wval(n) {
        None | Some("nil" | "none") => return None,
        _ => {}
    }
    // Eighths of a point; Word draws even a size-0 single border as a hairline.
    let sz = num(wattr(n, "sz")).unwrap_or(4.0).max(2.0);
    let double = wval(n) == Some("double");
    let color = wattr(n, "color").and_then(hex).unwrap_or(0);
    Some(Border { width: pt(sz / 8.0) * if double { 2.5 } else { 1.0 }, color, space: pt(num(wattr(n, "space")).unwrap_or(0.0)) })
}

/// What a shading fills with; Some(None) = nothing. A pattern is its two colours mixed.
fn shading(n: &Node) -> Option<Option<u32>> {
    let fill = wattr(n, "fill").and_then(hex);
    let share = match wval(n) {
        Some("solid") => 1.0,
        Some(v) => v.strip_prefix("pct").and_then(|p| p.parse::<f32>().ok()).map_or(0.0, |p| (p / 100.0).min(1.0)),
        None => 0.0,
    };
    if share <= 0.0 {
        return wattr(n, "fill").map(|_| fill);
    }
    let (ink, paper) = (wattr(n, "color").and_then(hex).unwrap_or(0), fill.unwrap_or(0xFFFFFF));
    let mix = |s: u32| ((ink >> s & 255) as f32 * share + (paper >> s & 255) as f32 * (1.0 - share)).round() as u32;
    Some(Some(mix(16) << 16 | mix(8) << 8 | mix(0)))
}

/// A font size in points: half points, or a measure with its unit (strict documents).
fn font_size(s: Option<&str>) -> Option<f32> {
    let v = num(s)?;
    let unit = s.is_some_and(|s| s.trim().ends_with(|c: char| c.is_ascii_alphabetic()));
    Some(if unit { v / 20.0 } else { v / 2.0 }).filter(|&v| v > 0.0)
}

// --- Styles -----------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Style {
    based_on: Option<String>,
    para: ParaProps,
    run: RunProps,
    table: TableLook,
}

#[derive(Default, Clone)]
struct TableLook {
    borders: Option<TableBorders>,
    margins: Option<Sides<Option<f32>>>,
    /// How parts of the table look ("firstRow", "band1Horz"...), and every cell ("wholeTable").
    parts: HashMap<String, PartLook>,
    /// Rows and columns in a band.
    row_band: Option<usize>,
    col_band: Option<usize>,
}

/// A table style's look for some of its cells.
#[derive(Default, Clone)]
struct PartLook {
    para: ParaProps,
    run: RunProps,
    shading: Option<Option<u32>>,
    /// Round the part's outside, and between its cells.
    sides: Sides<Option<Option<Border>>>,
    inside_h: Option<Option<Border>>,
    inside_v: Option<Option<Border>>,
    valign: Option<VAlign>,
}

impl PartLook {
    fn over(&mut self, o: &PartLook) {
        self.para.over(&o.para);
        self.run.over(&o.run);
        macro_rules! take {
            ($($($f:ident).+),*) => { $( if o.$($f).+.is_some() { self.$($f).+ = o.$($f).+; } )* };
        }
        take!(shading, sides.top, sides.left, sides.bottom, sides.right, inside_h, inside_v, valign);
    }
}

/// Which of a table's styled parts are on (`tblLook`).
struct TableParts {
    first_row: bool,
    last_row: bool,
    first_col: bool,
    last_col: bool,
    row_bands: bool,
    col_bands: bool,
}

impl TableParts {
    fn read(n: Option<Node>) -> TableParts {
        let bits = n.and_then(|n| wval(&n)).and_then(|v| u32::from_str_radix(v, 16).ok()).unwrap_or(0x04A0);
        let has = |name: &str, bit: u32| n.and_then(|n| wattr(&n, name)).map_or(bits & bit != 0, |v| v == "1" || v == "true" || v == "on");
        TableParts {
            first_row: has("firstRow", 0x20),
            last_row: has("lastRow", 0x40),
            first_col: has("firstColumn", 0x80),
            last_col: has("lastColumn", 0x100),
            row_bands: !has("noHBand", 0x200),
            col_bands: !has("noVBand", 0x400),
        }
    }
}

impl TableLook {
    /// How the cell at row `r` of `rows`, columns `c..c + span` of `cols`, looks: the parts it's in, one over another in
    /// Word's order. Its `sides` are its own.
    fn cell(&self, on: &TableParts, (r, rows): (usize, usize), (c, span, cols): (usize, usize, usize)) -> PartLook {
        let mut out = PartLook::default();
        let c1 = c + span.max(1);
        let mut part = |name: &str, rs: (usize, usize), cs: (usize, usize)| {
            let Some(p) = self.parts.get(name) else { return };
            // Its edges are the part's where it's at the part's edge, else those between the part's cells.
            let own = PartLook {
                sides: Sides {
                    top: if r == rs.0 { p.sides.top } else { p.inside_h },
                    bottom: if r + 1 >= rs.1 { p.sides.bottom } else { p.inside_h },
                    left: if c == cs.0 { p.sides.left } else { p.inside_v },
                    right: if c1 >= cs.1 { p.sides.right } else { p.inside_v },
                },
                ..p.clone()
            };
            out.over(&own);
        };
        part("wholeTable", (0, rows), (0, cols));
        let (top, left) = (on.first_row as usize, on.first_col as usize);
        let (bottom, right) = (rows - (on.last_row as usize).min(rows), cols - (on.last_col as usize).min(cols));
        if on.col_bands && c >= left && c < right {
            let n = self.col_band.unwrap_or(1).max(1);
            let k = (c - left) / n;
            let from = left + k * n;
            part(if k % 2 == 0 { "band1Vert" } else { "band2Vert" }, (top, bottom), (from, (from + n).min(right)));
        }
        if on.row_bands && r >= top && r < bottom {
            let n = self.row_band.unwrap_or(1).max(1);
            let k = (r - top) / n;
            let from = top + k * n;
            part(if k % 2 == 0 { "band1Horz" } else { "band2Horz" }, (from, (from + n).min(bottom)), (0, cols));
        }
        let (is_top, is_bottom) = (on.first_row && r == 0, on.last_row && r + 1 == rows);
        let (is_left, is_right) = (on.first_col && c == 0, on.last_col && c1 >= cols);
        if is_top {
            part("firstRow", (0, 1), (0, cols));
        }
        if is_bottom {
            part("lastRow", (rows - 1, rows), (0, cols));
        }
        if is_left {
            part("firstCol", (0, rows), (0, 1));
        }
        if is_right {
            part("lastCol", (0, rows), (cols - 1, cols));
        }
        for (here, name) in [(is_top && is_left, "nwCell"), (is_top && is_right, "neCell"), (is_bottom && is_left, "swCell"), (is_bottom && is_right, "seCell")] {
            if here {
                part(name, (r, r + 1), (c, c1));
            }
        }
        out
    }
}

#[derive(Default)]
struct Styles {
    by_id: HashMap<String, Style>,
    default_para: Option<String>,
    default_table: Option<String>,
    doc_para: ParaProps,
    doc_run: RunProps,
}

#[derive(Default, Clone)]
struct Theme {
    major: Option<String>,
    minor: Option<String>,
}

impl Styles {
    /// A style's chain from the root down (so later entries win).
    fn chain(&self, id: &str) -> Vec<&Style> {
        let mut out = Vec::new();
        let mut at = Some(id.to_string());
        while let Some(id) = at {
            let Some(s) = self.by_id.get(&id) else { break };
            if out.len() > 32 {
                break; // a basedOn loop
            }
            out.push(s);
            at = s.based_on.clone();
        }
        out.reverse();
        out
    }
    fn para_of(&self, id: &str) -> (ParaProps, RunProps) {
        let (mut p, mut r) = (ParaProps::default(), RunProps::default());
        for s in self.chain(id) {
            p.over(&s.para);
            r.over(&s.run);
        }
        (p, r)
    }
    fn run_of(&self, id: &str) -> RunProps {
        let mut r = RunProps::default();
        for s in self.chain(id) {
            r.over(&s.run);
        }
        r
    }
    fn table_of(&self, id: &str) -> (TableLook, ParaProps, RunProps) {
        let (mut t, mut p, mut r) = (TableLook::default(), ParaProps::default(), RunProps::default());
        for s in self.chain(id) {
            if s.table.borders.is_some() {
                t.borders = s.table.borders;
            }
            if s.table.margins.is_some() {
                t.margins = s.table.margins;
            }
            t.row_band = s.table.row_band.or(t.row_band);
            t.col_band = s.table.col_band.or(t.col_band);
            for (name, p) in &s.table.parts {
                t.parts.entry(name.clone()).or_default().over(p);
            }
            p.over(&s.para);
            r.over(&s.run);
        }
        (t, p, r)
    }
}

fn read_run_props(n: &Node, theme: &Theme) -> RunProps {
    let mut r = RunProps::default();
    for c in n.children().filter(|c| c.is_element() && c.tag_name().namespace() == Some(W)) {
        match c.tag_name().name() {
            "rFonts" => {
                let themed = |a: &str| {
                    wattr(&c, a).and_then(|t| if t.starts_with("major") { theme.major.clone() } else { theme.minor.clone() })
                };
                r.font = themed("asciiTheme")
                    .or_else(|| wattr(&c, "ascii").map(str::to_string))
                    .or_else(|| themed("hAnsiTheme"))
                    .or_else(|| wattr(&c, "hAnsi").map(str::to_string))
                    .or(r.font);
            }
            "sz" => r.size = font_size(wval(&c)).or(r.size),
            "b" => r.bold = Some(on(&c)),
            "i" => r.italic = Some(on(&c)),
            "strike" => r.strike = Some(on(&c)),
            "dstrike" => r.dstrike = Some(on(&c)),
            "u" => r.underline = Some(on(&c)),
            "caps" => r.caps = Some(on(&c)),
            "smallCaps" => r.small_caps = Some(on(&c)),
            "vanish" | "specVanish" => r.hidden = Some(on(&c)),
            "color" => r.color = Some(wval(&c).and_then(hex)),
            "highlight" => r.highlight = Some(wval(&c).and_then(highlight)),
            "shd" => {
                if let Some(s) = shading(&c) {
                    r.shade = Some(s);
                }
            }
            "vertAlign" => {
                r.vert = Some(match wval(&c) {
                    Some("superscript") => Some(Vert::Super),
                    Some("subscript") => Some(Vert::Sub),
                    _ => None,
                })
            }
            _ => {}
        }
    }
    r
}

fn read_para_props(n: &Node) -> ParaProps {
    let mut p = ParaProps::default();
    for c in n.children().filter(|c| c.is_element() && c.tag_name().namespace() == Some(W)) {
        match c.tag_name().name() {
            "jc" => {
                p.align = Some(match wval(&c) {
                    Some("center") => Align::Center,
                    Some("right" | "end") => Align::Right,
                    Some("both" | "distribute" | "lowKashida" | "mediumKashida" | "highKashida" | "thaiDistribute") => Align::Justify,
                    _ => Align::Left,
                })
            }
            "ind" => {
                p.left = tw(&c, "left").or_else(|| tw(&c, "start")).or(p.left);
                p.right = tw(&c, "right").or_else(|| tw(&c, "end")).or(p.right);
                if let Some(h) = tw(&c, "hanging") {
                    p.first = Some(-h);
                } else if let Some(f) = tw(&c, "firstLine") {
                    p.first = Some(f);
                }
            }
            "spacing" => {
                p.before = tw(&c, "before").or(p.before);
                p.after = tw(&c, "after").or(p.after);
                // HTML-style automatic spacing (pasted web pages): Word uses 14 pt.
                if wattr(&c, "beforeAutospacing").is_some_and(|v| v == "1" || v == "true") {
                    p.before = Some(pt(14.0));
                }
                if wattr(&c, "afterAutospacing").is_some_and(|v| v == "1" || v == "true") {
                    p.after = Some(pt(14.0));
                }
                if let Some(line) = num(wattr(&c, "line")) {
                    p.line = Some(match wattr(&c, "lineRule") {
                        Some("exact") => LineRule::Exact(twips(line.abs())),
                        Some("atLeast") => LineRule::AtLeast(twips(line)),
                        _ => LineRule::Auto((line / 240.0).clamp(0.25, 10.0)),
                    });
                }
            }
            "keepNext" => p.keep_next = Some(on(&c)),
            "pageBreakBefore" => p.break_before = Some(on(&c)),
            "widowControl" => p.widow = Some(on(&c)),
            "contextualSpacing" => p.contextual = Some(on(&c)),
            "snapToGrid" => p.snap = Some(on(&c)),
            "bidi" => p.rtl = Some(on(&c)),
            "shd" => p.shading = shading(&c).or(p.shading),
            "pBdr" => {
                if let Some(b) = w(&c, "top") {
                    p.border_top = Some(border(&b));
                }
                if let Some(b) = w(&c, "bottom") {
                    p.border_bottom = Some(border(&b));
                }
            }
            "numPr" => {
                let id = w(&c, "numId").and_then(|n| num(wval(&n))).map(|v| v as u32);
                let lvl = w(&c, "ilvl").and_then(|n| num(wval(&n))).map(|v| (v as usize).min(8));
                if let Some(id) = id {
                    p.num = Some((id, lvl.unwrap_or(0)));
                } else if let (Some(l), Some((id, _))) = (lvl, p.num) {
                    p.num = Some((id, l));
                }
            }
            "tabs" => {
                let tabs = c
                    .children()
                    .filter(|t| is(t, W, "tab"))
                    .filter_map(|t| {
                        let pos = tw(&t, "pos")?;
                        let kind = match wval(&t) {
                            Some("right" | "end" | "decimal") => TabKind::Right,
                            Some("center") => TabKind::Center,
                            Some("clear") => TabKind::Clear,
                            _ => TabKind::Left,
                        };
                        let dots = matches!(wattr(&t, "leader"), Some("dot" | "middleDot" | "underscore" | "hyphen" | "heavy"));
                        Some(Tab { pos, kind, dots })
                    })
                    .collect();
                p.tabs = Some(tabs);
            }
            _ => {}
        }
    }
    p
}

fn read_table_borders(n: &Node) -> TableBorders {
    let b = |name: &str| w(n, name).and_then(|c| border(&c));
    TableBorders {
        top: b("top"),
        left: b("left").or_else(|| b("start")),
        bottom: b("bottom"),
        right: b("right").or_else(|| b("end")),
        inside_h: b("insideH"),
        inside_v: b("insideV"),
    }
}

fn read_margins(n: &Node) -> Sides<Option<f32>> {
    let m = |name: &str| w(n, name).and_then(|c| tw(&c, "w"));
    Sides { top: m("top"), left: m("left").or_else(|| m("start")), bottom: m("bottom"), right: m("right").or_else(|| m("end")) }
}

/// The look a table style gives its cells (`n` = the style itself) or some of them (`tblStylePr`).
fn read_part_look(n: &Node, theme: &Theme) -> PartLook {
    let mut p = PartLook::default();
    if let Some(b) = w(n, "tblPr").and_then(|t| w(&t, "tblBorders")) {
        read_part_borders(&b, &mut p);
    }
    if let Some(tc) = w(n, "tcPr") {
        if let Some(b) = w(&tc, "tcBorders") {
            read_part_borders(&b, &mut p);
        }
        p.shading = w(&tc, "shd").and_then(|s| shading(&s));
        p.valign = w(&tc, "vAlign").map(|v| read_valign(&v));
    }
    p.para = w(n, "pPr").map(|n| read_para_props(&n)).unwrap_or_default();
    p.run = w(n, "rPr").map(|n| read_run_props(&n, theme)).unwrap_or_default();
    p
}

fn read_part_borders(b: &Node, p: &mut PartLook) {
    let side = |n: &str| w(b, n).map(|c| border(&c));
    p.sides = Sides { top: side("top"), left: side("left").or_else(|| side("start")), bottom: side("bottom"), right: side("right").or_else(|| side("end")) };
    p.inside_h = side("insideH");
    p.inside_v = side("insideV");
}

fn read_valign(n: &Node) -> VAlign {
    match wval(n) {
        Some("center") => VAlign::Center,
        Some("bottom") => VAlign::Bottom,
        _ => VAlign::Top,
    }
}

fn read_styles(s: &str, theme: &Theme) -> Styles {
    let mut out = Styles::default();
    let Ok(x) = Xml::parse(s) else { return out };
    let root = x.root_element();
    if let Some(d) = w(&root, "docDefaults") {
        if let Some(rp) = w(&d, "rPrDefault").and_then(|n| w(&n, "rPr")) {
            out.doc_run = read_run_props(&rp, theme);
        }
        if let Some(pp) = w(&d, "pPrDefault").and_then(|n| w(&n, "pPr")) {
            out.doc_para = read_para_props(&pp);
        }
    }
    for st in root.children().filter(|c| is(c, W, "style")) {
        let Some(id) = wattr(&st, "styleId") else { continue };
        let kind = wattr(&st, "type").unwrap_or("paragraph");
        let default = matches!(wattr(&st, "default"), Some("1" | "true"));
        if default && kind == "paragraph" {
            out.default_para = Some(id.to_string());
        }
        if default && kind == "table" {
            out.default_table = Some(id.to_string());
        }
        let mut s = Style { based_on: w(&st, "basedOn").and_then(|b| wval(&b)).map(str::to_string), ..Default::default() };
        if let Some(pp) = w(&st, "pPr") {
            s.para = read_para_props(&pp);
        }
        if let Some(rp) = w(&st, "rPr") {
            s.run = read_run_props(&rp, theme);
        }
        if let Some(tp) = w(&st, "tblPr") {
            s.table.borders = w(&tp, "tblBorders").map(|b| read_table_borders(&b));
            s.table.margins = w(&tp, "tblCellMar").map(|m| read_margins(&m));
            let band = |n: &str| w(&tp, n).and_then(|b| num(wval(&b))).map(|v| v as usize);
            s.table.row_band = band("tblStyleRowBandSize");
            s.table.col_band = band("tblStyleColBandSize");
        }
        if kind == "table" {
            // (Its borders, paragraphs and runs are read above.)
            let own = read_part_look(&st, theme);
            if own.shading.is_some() || own.valign.is_some() {
                s.table.parts.insert("wholeTable".into(), PartLook { shading: own.shading, valign: own.valign, ..Default::default() });
            }
            for p in st.children().filter(|c| is(c, W, "tblStylePr")) {
                if let Some(name) = wattr(&p, "type") {
                    s.table.parts.entry(name.to_string()).or_default().over(&read_part_look(&p, theme));
                }
            }
        }
        out.by_id.insert(id.to_string(), s);
    }
    out
}

fn read_theme(s: &str) -> Theme {
    let Ok(x) = Xml::parse(s) else { return Theme::default() };
    let font = |which: &str| {
        x.descendants()
            .find(|n| is(n, A, which))
            .and_then(|n| n.children().find(|c| is(c, A, "latin")))
            .and_then(|l| l.attribute("typeface"))
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    Theme { major: font("majorFont"), minor: font("minorFont") }
}

// --- Numbering --------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Level {
    start: i64,
    fmt: String,
    text: String,
    para: ParaProps,
    run: RunProps,
    /// What follows the label: a tab (default), a space or nothing.
    suffix: String,
    /// Counts from its start again after a level above this one (1 = the first); 0 = never. Else after any above it.
    restart: Option<usize>,
    /// Every number in its label is written 1, 2, 3 (`isLgl`).
    legal: bool,
}

/// A list a paragraph can be in: Word counts by the definition it's made from, so two lists of one definition go on from
/// each other unless one says where it starts.
#[derive(Clone, Default)]
struct List {
    definition: String,
    levels: Vec<Level>,
    starts: HashMap<usize, i64>,
}

#[derive(Default)]
struct Numbering {
    nums: HashMap<u32, List>,
    /// Where each definition's levels have got to.
    counters: HashMap<String, [Option<i64>; 9]>,
    /// (Lists' levels whose own start has been used.)
    started: HashSet<(u32, usize)>,
}

fn read_level(l: &Node, theme: &Theme) -> Level {
    let text = |name: &str| w(l, name).and_then(|n| wval(&n));
    Level {
        start: num(text("start")).unwrap_or(1.0) as i64,
        fmt: text("numFmt").unwrap_or("decimal").to_string(),
        text: text("lvlText").unwrap_or("").to_string(),
        para: w(l, "pPr").map(|n| read_para_props(&n)).unwrap_or_default(),
        run: w(l, "rPr").map(|n| read_run_props(&n, theme)).unwrap_or_default(),
        suffix: text("suff").unwrap_or("tab").to_string(),
        restart: num(text("lvlRestart")).map(|v| v as usize),
        legal: w(l, "isLgl").is_some_and(|n| on(&n)),
    }
}

fn read_numbering(s: &str, theme: &Theme, styles: &Styles) -> Numbering {
    let mut out = Numbering::default();
    let Ok(x) = Xml::parse(s) else { return out };
    let root = x.root_element();
    let level_at = |l: &Node| num(wattr(l, "ilvl")).unwrap_or(0.0) as usize;
    let mut abstracts: HashMap<String, Vec<Level>> = HashMap::new();
    // A definition can stand for a list style's: which style, and which definition is that style's own.
    let (mut links, mut owners) = (HashMap::new(), HashMap::new());
    for a in root.children().filter(|c| is(c, W, "abstractNum")) {
        let Some(id) = wattr(&a, "abstractNumId") else { continue };
        let mut levels = vec![Level::default(); 9];
        for l in a.children().filter(|c| is(c, W, "lvl")) {
            if let Some(at) = levels.get_mut(level_at(&l)) {
                *at = read_level(&l, theme);
            }
        }
        if let Some(s) = w(&a, "numStyleLink").and_then(|n| wval(&n)) {
            links.insert(id.to_string(), s.to_string());
        }
        if let Some(s) = w(&a, "styleLink").and_then(|n| wval(&n)) {
            owners.insert(s.to_string(), id.to_string());
        }
        abstracts.insert(id.to_string(), levels);
    }
    let nums: Vec<(u32, String, Node)> = root
        .children()
        .filter(|c| is(c, W, "num"))
        .filter_map(|n| Some((num(wattr(&n, "numId"))? as u32, w(&n, "abstractNumId").and_then(|a| wval(&a))?.to_string(), n)))
        .collect();
    for (id, definition, n) in &nums {
        let mut definition = definition.clone();
        if let Some(style) = links.get(&definition) {
            let by_style = || {
                let of = styles.chain(style).iter().rev().find_map(|s| s.para.num)?.0;
                nums.iter().find(|(i, ..)| *i == of).map(|(_, d, _)| d.clone())
            };
            if let Some(d) = owners.get(style).cloned().or_else(by_style) {
                definition = d;
            }
        }
        let Some(levels) = abstracts.get(&definition) else { continue };
        let mut list = List { definition, levels: levels.clone(), starts: HashMap::new() };
        for o in n.children().filter(|c| is(c, W, "lvlOverride")) {
            let i = level_at(&o);
            let Some(at) = list.levels.get_mut(i) else { continue };
            if let Some(l) = w(&o, "lvl") {
                *at = read_level(&l, theme);
                list.starts.insert(i, at.start);
            }
            if let Some(s) = w(&o, "startOverride").and_then(|s| num(wval(&s))) {
                list.starts.insert(i, s as i64);
            }
        }
        out.nums.insert(*id, list);
    }
    out
}

fn roman(mut n: i64) -> String {
    const T: [(i64, &str); 13] =
        [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

fn letters(n: i64) -> String {
    // a..z, then aa..zz (Word repeats the letter).
    let n = n.max(1) - 1;
    let ch = (b'a' + (n % 26) as u8) as char;
    std::iter::repeat_n(ch, (n / 26 + 1) as usize).collect()
}

pub fn format_number(n: i64, fmt: &str) -> String {
    match fmt {
        // (Letters and Roman numerals have no zero.)
        "lowerLetter" | "upperLetter" | "lowerRoman" | "upperRoman" if !(1..=9999).contains(&n) => n.to_string(),
        "lowerLetter" => letters(n),
        "upperLetter" => letters(n).to_uppercase(),
        "lowerRoman" => roman(n),
        "upperRoman" => roman(n).to_uppercase(),
        "decimalZero" => format!("{n:02}"),
        "ordinal" => {
            let s = match (n % 10, n % 100) {
                (_, 11..=13) => "th",
                (1, _) => "st",
                (2, _) => "nd",
                (3, _) => "rd",
                _ => "th",
            };
            format!("{n}{s}")
        }
        "none" => String::new(),
        "numberInDash" => format!("- {n} -"),
        "chicago" => {
            let k = (n.max(1) - 1) as usize;
            ["*", "\u{2020}", "\u{2021}", "\u{A7}"][k % 4].repeat((k / 4 + 1).min(8))
        }
        _ => n.to_string(),
    }
}

/// Private-use symbol-font characters Word's bullets use, as the Unicode characters they draw.
fn symbol_char(c: char) -> char {
    match c as u32 {
        0xF0B7 | 0xF09F => '\u{2022}',
        0xF0A7 | 0xF06E | 0xF0A8 => '\u{25AA}',
        0xF0D8 | 0xF0E8 => '\u{27A2}',
        0xF0FC => '\u{2713}',
        0xF076 => '\u{2756}',
        0xF071 => '\u{25A1}',
        0xF0A1 => '\u{25CB}',
        0xF02D => '\u{2013}',
        0xF020..=0xF07E => char::from_u32(c as u32 - 0xF000).unwrap_or(c),
        _ => c,
    }
}

fn is_symbol_font(f: &str) -> bool {
    let f = f.to_ascii_lowercase();
    f == "symbol" || f.starts_with("wingdings") || f.starts_with("webdings")
}

impl Numbering {
    /// The label of a numbered paragraph at (num, level), counting it.
    fn next(&mut self, id: u32, lvl: usize) -> Option<(String, ParaProps, RunProps, String)> {
        let list = self.nums.get(&id)?;
        let levels = &list.levels;
        let level = levels.get(lvl)?.clone();
        let starts: Vec<i64> = (0..9).map(|i| list.starts.get(&i).copied().unwrap_or(levels[i].start)).collect();
        let c = self.counters.entry(list.definition.clone()).or_insert([None; 9]);
        // A list with a start of its own begins there; any other goes on from the last of its definition.
        if list.starts.contains_key(&lvl) && self.started.insert((id, lvl)) {
            c[lvl] = None;
        }
        c[lvl] = Some(c[lvl].map_or(starts[lvl], |v| v + 1));
        for (d, v) in c.iter_mut().enumerate().skip(lvl + 1) {
            if levels[d].restart.is_none_or(|r| lvl < r) {
                *v = None;
            }
        }
        let c = *c;
        let mut text = String::new();
        let mut chars = level.text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '%' && chars.peek().is_some_and(|d| d.is_ascii_digit()) {
                let k = chars.next().unwrap().to_digit(10).unwrap() as usize;
                if (1..=9).contains(&k) {
                    let i = k - 1;
                    let v = c[i].unwrap_or(starts[i]);
                    let fmt = if level.legal { "decimal" } else { levels[i].fmt.as_str() };
                    text.push_str(&format_number(v, fmt));
                }
                continue;
            }
            text.push(ch);
        }
        let mut run = level.run.clone();
        if level.fmt == "bullet" || run.font.as_deref().is_some_and(is_symbol_font) {
            text = text.chars().map(symbol_char).collect();
            if run.font.as_deref().is_some_and(is_symbol_font) {
                run.font = None;
            }
        }
        Some((text, level.para, run, level.suffix))
    }
}

// --- The body ---------------------------------------------------------------------------------------

struct Reader<'p> {
    pkg: &'p mut Package,
    styles: Styles,
    numbering: Numbering,
    theme: Theme,
    media: HashMap<String, Vec<u8>>,
    /// The part being read and its relationships (pictures are named through them).
    rels: HashMap<String, String>,
    /// Headers/footers: PAGE and NUMPAGES fields are drawn per page.
    in_header: bool,
    depth: usize,
    footnotes: Notes,
    endnotes: Notes,
}

/// Footnotes or endnotes, numbered as their marks come.
struct Notes {
    next: i64,
    fmt: String,
}

impl Notes {
    /// `kind`: "footnotePr" or "endnotePr", in the document's settings or a section's.
    fn new(kind: &str, fmt: &str, from: [Option<Node>; 2]) -> Notes {
        let said = |name: &str| from.iter().flatten().find_map(|n| w(n, kind).and_then(|p| w(&p, name)).and_then(|v| wval(&v)));
        Notes { next: num(said("numStart")).map_or(1, |v| v as i64), fmt: said("numFmt").unwrap_or(fmt).to_string() }
    }
}

/// The layers under a paragraph's own: the table style's, when inside a table.
#[derive(Clone, Default)]
struct Context {
    table_para: ParaProps,
    table_run: RunProps,
}

/// State while reading a paragraph's runs: complex fields span runs.
#[derive(Default)]
struct Runs {
    out: Vec<Inline>,
    /// Open complex fields: (instruction so far, past `separate`?, replaced?).
    fields: Vec<(String, bool, bool)>,
    /// Blocks met inside the paragraph (text boxes), placed after it.
    after: Vec<Block>,
    /// A page break inside the paragraph: the inlines before it end a paragraph of their own.
    splits: Vec<usize>,
}

impl Runs {
    /// Text, joined onto the run before it when that has the same formatting (and no page break between).
    fn text(&mut self, s: &str, p: &RunProps) {
        let merge = self.splits.last() != Some(&self.out.len());
        push_text(&mut self.out, s, p, merge);
    }

    /// Inside a field's instruction, or a result Looker replaces: not shown.
    fn hidden(&self) -> bool {
        self.fields.iter().any(|(_, sep, replaced)| !*sep || *replaced)
    }
}

impl Reader<'_> {
    fn blocks(&mut self, parent: Node, ctx: &Context, out: &mut Vec<Block>) {
        if self.depth > MAX_DEPTH {
            return;
        }
        for c in parent.children().filter(|c| c.is_element()) {
            self.block(c, ctx, out);
        }
    }

    /// One body child (paragraph, table, or a content control or revision holding more) into blocks.
    fn block(&mut self, c: Node, ctx: &Context, out: &mut Vec<Block>) {
        if is(&c, W, "p") {
            self.paragraph(c, ctx, out);
        } else if is(&c, W, "tbl") {
            self.depth += 1;
            let t = self.table(c);
            self.depth -= 1;
            out.push(Block::Table(t));
        } else if is(&c, W, "sdt") {
            if let Some(content) = w(&c, "sdtContent") {
                self.blocks(content, ctx, out);
            }
        } else if is(&c, W, "customXml") || is(&c, W, "ins") || is(&c, W, "moveTo") {
            self.blocks(c, ctx, out);
        } else if is(&c, MC, "AlternateContent") {
            if let Some(ch) = c.children().find(|x| is(x, MC, "Choice")).or_else(|| c.children().find(|x| is(x, MC, "Fallback"))) {
                self.blocks(ch, ctx, out);
            }
        }
    }

    fn paragraph(&mut self, p: Node, ctx: &Context, out: &mut Vec<Block>) {
        let ppr = w(&p, "pPr");
        let style = ppr.and_then(|n| w(&n, "pStyle")).and_then(|n| wval(&n)).map(str::to_string).or_else(|| self.styles.default_para.clone()).unwrap_or_default();
        let (sp, sr) = self.styles.para_of(&style);
        let direct = ppr.map(|n| read_para_props(&n)).unwrap_or_default();
        let mut props = self.styles.doc_para.clone();
        props.over(&ctx.table_para);
        props.over(&sp);
        let num = direct.num.or(sp.num);
        let mut label = None;
        let mut run_base = self.styles.doc_run.clone();
        run_base.over(&ctx.table_run);
        run_base.over(&sr);
        if let Some((id, lvl)) = num.filter(|(id, _)| *id != 0) {
            if let Some((text, lp, lr, suffix)) = self.numbering.next(id, lvl) {
                props.over(&lp);
                let mut r = run_base.clone();
                // The label takes the paragraph mark's formatting, then its level's.
                if let Some(rp) = ppr.and_then(|n| w(&n, "rPr")) {
                    r.over(&read_run_props(&rp, &self.theme));
                }
                r.over(&lr);
                r.underline = lr.underline;
                r.strike = lr.strike;
                let text = match suffix.as_str() {
                    "space" => format!("{text} "),
                    _ => text,
                };
                if !text.trim().is_empty() || suffix == "tab" {
                    label = Some((text, r));
                }
            }
        }
        props.over(&direct);
        let mut mark = run_base.clone();
        if let Some(rp) = ppr.and_then(|n| w(&n, "rPr")) {
            mark.over(&read_run_props(&rp, &self.theme));
        }
        let mut runs = Runs::default();
        self.inlines(p, &run_base, &mut runs);

        // Split at page breaks: the first part keeps the label and space before, the rest the space after.
        let mut parts: Vec<Vec<Inline>> = Vec::new();
        let mut rest = runs.out;
        for &at in runs.splits.iter().rev() {
            let tail = rest.split_off(at.min(rest.len()));
            parts.push(tail);
        }
        parts.push(rest);
        parts.reverse();
        let n = parts.len();
        for (i, inlines) in parts.into_iter().enumerate() {
            let mut pr = props.clone();
            if i > 0 {
                pr.before = Some(0.0);
                pr.break_before = Some(false);
                out.push(Block::PageBreak);
            }
            if i + 1 < n {
                pr.after = Some(0.0);
            }
            // A part that was only the break (Word's habit: a page break alone in its paragraph) draws nothing.
            if i > 0 && inlines.is_empty() && i + 1 == n {
                break;
            }
            out.push(Block::Para(Para {
                props: pr,
                mark: mark.clone(),
                inlines,
                label: if i == 0 { label.take() } else { None },
                style: style.clone(),
            }));
        }
        out.append(&mut runs.after);
    }

    fn inlines(&mut self, parent: Node, base: &RunProps, runs: &mut Runs) {
        for c in parent.children().filter(|c| c.is_element()) {
            if is(&c, W, "r") {
                self.run(c, base, runs);
            } else if is(&c, W, "hyperlink") || is(&c, W, "smartTag") || is(&c, W, "customXml") || is(&c, W, "ins") || is(&c, W, "moveTo") || is(&c, W, "bdo") || is(&c, W, "dir") {
                self.inlines(c, base, runs);
            } else if is(&c, W, "sdt") {
                if let Some(content) = w(&c, "sdtContent") {
                    self.inlines(content, base, runs);
                }
            } else if is(&c, W, "fldSimple") {
                match field_kind(wattr(&c, "instr").unwrap_or("")).filter(|_| self.in_header) {
                    Some(f) => {
                        let rp = c.descendants().find(|n| is(n, W, "rPr")).map(|n| self.run_props(base, n)).unwrap_or_else(|| base.clone());
                        runs.out.push(Inline::Field(f, rp));
                    }
                    None => self.inlines(c, base, runs),
                }
            } else if is(&c, MC, "AlternateContent") {
                if let Some(ch) = c.children().find(|x| is(x, MC, "Choice")).or_else(|| c.children().find(|x| is(x, MC, "Fallback"))) {
                    self.inlines(ch, base, runs);
                }
            }
        }
    }

    fn run_props(&self, base: &RunProps, rpr: Node) -> RunProps {
        let mut r = base.clone();
        if let Some(s) = w(&rpr, "rStyle").and_then(|n| wval(&n)) {
            r.over(&self.styles.run_of(s));
        }
        r.over(&read_run_props(&rpr, &self.theme));
        r
    }

    fn run(&mut self, r: Node, base: &RunProps, runs: &mut Runs) {
        let props = match w(&r, "rPr") {
            Some(rpr) => self.run_props(base, rpr),
            None => base.clone(),
        };
        let shown = props.hidden != Some(true);
        for c in r.children().filter(|c| c.is_element()) {
            let name = c.tag_name().name();
            if c.tag_name().namespace() == Some(MC) && name == "AlternateContent" {
                if let Some(ch) = c.children().find(|x| is(x, MC, "Choice")).or_else(|| c.children().find(|x| is(x, MC, "Fallback"))) {
                    for d in ch.children().filter(|d| is(d, W, "drawing")) {
                        self.drawing(d, runs);
                    }
                    for d in ch.children().filter(|d| is(d, W, "pict")) {
                        self.pict(d, runs);
                    }
                }
                continue;
            }
            if c.tag_name().namespace() != Some(W) {
                continue;
            }
            match name {
                "fldChar" => match wattr(&c, "fldCharType") {
                    Some("begin") => runs.fields.push((String::new(), false, false)),
                    Some("separate") => {
                        let in_header = self.in_header;
                        let mut emit = None;
                        if let Some(f) = runs.fields.last_mut() {
                            f.1 = true;
                            if let Some(k) = field_kind(&f.0).filter(|_| in_header) {
                                f.2 = true;
                                emit = Some(k);
                            }
                        }
                        if let (Some(k), false) = (emit, runs.fields.len() > 1 && runs.fields[..runs.fields.len() - 1].iter().any(|(_, s, r)| !*s || *r)) {
                            runs.out.push(Inline::Field(k, props.clone()));
                        }
                    }
                    Some("end") => {
                        // A field with no stored result (python-docx writes them so): the page numbers still are.
                        if let Some((instr, false, _)) = runs.fields.pop() {
                            if let Some(k) = field_kind(&instr).filter(|_| self.in_header && !runs.hidden()) {
                                runs.out.push(Inline::Field(k, props.clone()));
                            }
                        }
                    }
                    _ => {}
                },
                "instrText" => {
                    if let Some(f) = runs.fields.last_mut().filter(|f| !f.1) {
                        f.0.push_str(c.text().unwrap_or(""));
                    }
                }
                _ if runs.hidden() || !shown => {}
                "t" => runs.text(c.text().unwrap_or(""), &props),
                "tab" | "ptab" => runs.out.push(Inline::Tab(props.clone())),
                "br" | "cr" => match wattr(&c, "type") {
                    Some("page") => runs.splits.push(runs.out.len()),
                    // A column break: no columns here, so it's a new line.
                    _ => runs.out.push(Inline::LineBreak(props.clone())),
                },
                "noBreakHyphen" => runs.text("\u{2011}", &props),
                "softHyphen" => runs.text("\u{00AD}", &props),
                "sym" => {
                    let ch = wattr(&c, "char").and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
                    if let Some(ch) = ch {
                        let mut p = props.clone();
                        let font = wattr(&c, "font").unwrap_or("");
                        let ch = if is_symbol_font(font) || (ch as u32) >= 0xF000 { symbol_char(ch) } else { ch };
                        if !is_symbol_font(font) && !font.is_empty() {
                            p.font = Some(font.to_string());
                        }
                        runs.text(&ch.to_string(), &p);
                    }
                }
                "drawing" => self.drawing(c, runs),
                "pict" | "object" => self.pict(c, runs),
                "footnoteReference" | "endnoteReference" => {
                    // (A mark of the writer's own follows as text, and isn't counted.)
                    if wattr(&c, "customMarkFollows").is_some_and(|v| v == "1" || v == "true" || v == "on") {
                        continue;
                    }
                    let notes = if name == "footnoteReference" { &mut self.footnotes } else { &mut self.endnotes };
                    let mark = format_number(notes.next, &notes.fmt);
                    notes.next += 1;
                    let mut p = props.clone();
                    p.vert = Some(Some(Vert::Super));
                    runs.text(&mark, &p);
                }
                _ => {}
            }
        }
    }

    fn image_part(&mut self, rid: Option<&str>) -> String {
        let Some(part) = rid.and_then(|r| self.rels.get(r)).cloned() else { return String::new() };
        if !self.media.contains_key(&part) {
            match self.pkg.bytes(&part) {
                Some(b) => {
                    self.media.insert(part.clone(), b);
                }
                None => return String::new(),
            }
        }
        part
    }

    fn drawing(&mut self, d: Node, runs: &mut Runs) {
        let Some(frame) = d.children().find(|c| is(c, WP, "inline") || is(c, WP, "anchor")) else { return };
        let ext = frame.children().find(|c| is(c, WP, "extent"));
        let (w, h) = (
            emu(ext.and_then(|e| num(e.attribute("cx"))).unwrap_or(0.0)),
            emu(ext.and_then(|e| num(e.attribute("cy"))).unwrap_or(0.0)),
        );
        // Text boxes: their paragraphs follow the one they're anchored in.
        let boxes: Vec<Node> = frame.descendants().filter(|n| is(n, W, "txbxContent")).collect();
        for b in &boxes {
            let mut blocks = Vec::new();
            self.depth += 1;
            self.blocks(*b, &Context::default(), &mut blocks);
            self.depth -= 1;
            runs.after.extend(blocks);
        }
        if !(w > 0.5 && h > 0.5) {
            return;
        }
        let Some(content) = frame.descendants().find(|n| is(n, A, "graphicData")) else { return };
        let mut pics = Vec::new();
        let (mut box_w, mut box_h) = (w, h);
        if let Some(p) = content.children().find(|c| c.tag_name().name() == "pic") {
            // One picture: the box is it, or the room it takes turned.
            let mut p = self.pic(p);
            (p.w, p.h) = (w, h);
            if is(&frame, WP, "inline") {
                (box_w, box_h) = p.room();
            }
            (p.x, p.y) = ((box_w - w) / 2.0, (box_h - h) / 2.0);
            pics.push(p);
        } else {
            for g in content.children().filter(|c| matches!(c.tag_name().name(), "wgp" | "wpc" | "wsp")) {
                self.group(g, Some((w, h)), (0.0, 0.0, 1.0, 1.0), &mut pics);
            }
        }
        if pics.is_empty() {
            return;
        }
        let mut place = Place::Inline;
        let mut behind = false;
        if is(&frame, WP, "anchor") {
            behind = matches!(frame.attribute("behindDoc"), Some("1" | "true"));
            let wrap_none = frame.children().any(|c| is(&c, WP, "wrapNone"));
            if wrap_none || behind {
                let ph = frame.children().find(|c| is(c, WP, "positionH"));
                let pv = frame.children().find(|c| is(c, WP, "positionV"));
                let off = |p: Option<Node>| p.and_then(|p| p.children().find(|c| is(c, WP, "posOffset"))).and_then(|o| num(o.text())).map(emu).unwrap_or(0.0);
                let align_x = ph.and_then(|p| p.children().find(|c| is(c, WP, "align"))).and_then(|a| a.text()).map(|t| match t {
                    "center" => Align::Center,
                    "right" | "outside" => Align::Right,
                    _ => Align::Left,
                });
                let x_margin = !matches!(ph.and_then(|p| p.attribute("relativeFrom")), Some("page"));
                let y_from = match pv.and_then(|p| p.attribute("relativeFrom")) {
                    Some("page") => YFrom::Page,
                    Some("margin" | "topMargin") => YFrom::Margin,
                    _ => YFrom::Paragraph,
                };
                place = Place::Absolute { x: off(ph), y: off(pv), x_margin, y_from, align_x };
            } else {
                place = Place::Block;
            }
        }
        runs.out.push(Inline::Image(Image { pics, w: box_w, h: box_h, place, behind }));
    }

    /// A `pic:pic`, or a shape filled with a picture: the picture, how it's cropped, turned and mirrored, and where it
    /// says it is (EMU).
    fn pic(&mut self, n: Node) -> Pic {
        let child = |n: &Node<'_, '_>, name: &str| -> Option<roxmltree::NodeId> { n.children().find(|c| c.tag_name().name() == name).map(|c| c.id()) };
        let doc = n.document();
        let get = |n: &Node, name: &str| child(n, name).and_then(|id| doc.get_node(id));
        let shape = get(&n, "spPr");
        let fill = get(&n, "blipFill").or_else(|| shape.and_then(|s| get(&s, "blipFill")));
        let blip = fill.and_then(|f| get(&f, "blip"));
        let part = self.image_part(blip.and_then(|b| b.attribute((R, "embed")).or_else(|| b.attribute((R, "link")))));
        let mut p = Pic { part, ..Default::default() };
        if let Some(r) = fill.and_then(|f| get(&f, "srcRect")) {
            let side = |a: &str| r.attribute(a).and_then(|v| match v.strip_suffix('%') {
                Some(v) => v.parse::<f32>().ok().map(|v| v / 100.0),
                None => v.parse::<f32>().ok().map(|v| v / 100_000.0),
            });
            let c = ["l", "t", "r", "b"].map(|a| side(a).filter(|v| v.is_finite()).unwrap_or(0.0).max(-4.0));
            if c[0] + c[2] < 0.999 && c[1] + c[3] < 0.999 {
                p.crop = c;
            }
        }
        if let Some(x) = shape.and_then(|s| get(&s, "xfrm")) {
            let flag = |a: &str| matches!(x.attribute(a), Some("1" | "true"));
            (p.flip_h, p.flip_v) = (flag("flipH"), flag("flipV"));
            p.turn = num(x.attribute("rot")).unwrap_or(0.0) / 60_000.0;
            let at = |n: &str, a: &str, b: &str| get(&x, n).map_or((0.0, 0.0), |o| (num(o.attribute(a)).unwrap_or(0.0), num(o.attribute(b)).unwrap_or(0.0)));
            ((p.x, p.y), (p.w, p.h)) = (at("off", "x", "y"), at("ext", "cx", "cy"));
        }
        p
    }

    /// The pictures in a group, where the group puts them. `whole`: the outermost group's size on the page; `map`: how the
    /// coordinates it's in become the box's pixels (from x, from y, scale across, scale down).
    fn group(&mut self, g: Node, whole: Option<(f32, f32)>, map: (f32, f32, f32, f32), out: &mut Vec<Pic>) {
        self.depth += 1;
        if self.depth <= MAX_DEPTH {
            let xfrm = g.children().find(|c| matches!(c.tag_name().name(), "grpSpPr")).and_then(|p| p.children().find(|c| c.tag_name().name() == "xfrm"));
            let at = |n: &str, a: &str, b: &str| {
                let o = xfrm.and_then(|x| x.children().find(|c| c.tag_name().name() == n))?;
                Some((num(o.attribute(a))?, num(o.attribute(b))?))
            };
            // Its own place, and the coordinates its children are in.
            let (off, ext) = (at("off", "x", "y").unwrap_or((0.0, 0.0)), at("ext", "cx", "cy"));
            let (from, size) = (at("chOff", "x", "y").unwrap_or(off), at("chExt", "cx", "cy").or(ext));
            let (x, y, w, h) = match (whole, ext) {
                (Some((w, h)), _) => (0.0, 0.0, w, h),
                (None, Some((w, h))) => ((off.0 - map.0) * map.2, (off.1 - map.1) * map.3, w * map.2, h * map.3),
                (None, None) => (0.0, 0.0, 0.0, 0.0),
            };
            let shape = g.tag_name().name() == "wsp";
            let size = size.filter(|s| s.0 > 0.0 && s.1 > 0.0).unwrap_or((w * 9525.0, h * 9525.0));
            let (sx, sy) = (w / size.0.max(1.0), h / size.1.max(1.0));
            // (`from` shifted by where the group itself is, so a child is one subtraction and one scaling away.)
            let inner = (from.0 - x / sx.max(1e-9), from.1 - y / sy.max(1e-9), sx, sy);
            let members: Vec<Node> = if shape { vec![g] } else { g.children().filter(|c| c.is_element()).collect() };
            for c in members {
                match c.tag_name().name() {
                    "pic" | "wsp" => {
                        let mut p = self.pic(c);
                        // A plain shape isn't drawn; one alone in its frame fills it.
                        if c.tag_name().name() == "wsp" && p.part.is_empty() {
                            continue;
                        }
                        if shape {
                            (p.x, p.y, p.w, p.h) = (0.0, 0.0, w, h);
                        } else {
                            (p.x, p.y, p.w, p.h) = ((p.x - inner.0) * sx, (p.y - inner.1) * sy, p.w * sx, p.h * sy);
                        }
                        if p.w > 0.5 && p.h > 0.5 {
                            out.push(p);
                        }
                    }
                    "grpSp" => self.group(c, None, inner, out),
                    _ => {}
                }
            }
        }
        self.depth -= 1;
    }

    /// VML (older documents, and Word's fallback for shapes): `v:imagedata` pictures and text boxes.
    fn pict(&mut self, p: Node, runs: &mut Runs) {
        for b in p.descendants().filter(|n| is(n, W, "txbxContent")) {
            let mut blocks = Vec::new();
            self.depth += 1;
            self.blocks(b, &Context::default(), &mut blocks);
            self.depth -= 1;
            runs.after.extend(blocks);
        }
        for shape in p.descendants().filter(|n| n.tag_name().namespace() == Some(VML) && matches!(n.tag_name().name(), "shape" | "rect")) {
            let Some(data) = shape.children().find(|c| c.tag_name().namespace() == Some(VML) && c.tag_name().name() == "imagedata") else { continue };
            let style = shape.attribute("style").unwrap_or("");
            let measure = |key: &str| {
                style.split(';').find_map(|kv| {
                    let (k, v) = kv.split_once(':')?;
                    (k.trim() == key).then(|| num(Some(v.trim()))).flatten().map(twips)
                })
            };
            let (Some(w), Some(h)) = (measure("width"), measure("height")) else { continue };
            let part = self.image_part(data.attribute((R, "id")));
            runs.out.push(Inline::Image(Image { pics: vec![Pic { part, w, h, ..Default::default() }], w, h, place: Place::Inline, behind: false }));
        }
    }

    fn table(&mut self, t: Node) -> Table {
        let tpr = w(&t, "tblPr");
        let style = tpr.and_then(|n| w(&n, "tblStyle")).and_then(|n| wval(&n)).map(str::to_string).or_else(|| self.styles.default_table.clone());
        let (look, tpara, trun) = style.as_deref().map(|s| self.styles.table_of(s)).unwrap_or_default();
        let parts = TableParts::read(tpr.and_then(|n| w(&n, "tblLook")));
        // The borders the table names itself win over the parts of its style.
        let named = tpr.and_then(|n| w(&n, "tblBorders"));
        let own = |a: &str, b: &str| named.is_some_and(|n| w(&n, a).is_some() || !b.is_empty() && w(&n, b).is_some());
        let own = [own("top", ""), own("left", "start"), own("bottom", ""), own("right", "end"), own("insideH", ""), own("insideV", "")];
        let mut table = Table {
            borders: look.borders.unwrap_or_default(),
            margins: Sides { top: 0.0, left: twips(108.0), bottom: 0.0, right: twips(108.0) },
            ..Default::default()
        };
        let apply_margins = |m: Sides<Option<f32>>, table: &mut Table| {
            table.margins = Sides {
                top: m.top.unwrap_or(table.margins.top),
                left: m.left.unwrap_or(table.margins.left),
                bottom: m.bottom.unwrap_or(table.margins.bottom),
                right: m.right.unwrap_or(table.margins.right),
            };
        };
        if let Some(m) = look.margins {
            apply_margins(m, &mut table);
        }
        if let Some(tpr) = tpr {
            if let Some(b) = w(&tpr, "tblBorders") {
                let d = read_table_borders(&b);
                // Each side the table names replaces the style's.
                let has = |n: &str| w(&b, n).is_some();
                let mut t2 = table.borders;
                if has("top") { t2.top = d.top; }
                if has("left") || has("start") { t2.left = d.left; }
                if has("bottom") { t2.bottom = d.bottom; }
                if has("right") || has("end") { t2.right = d.right; }
                if has("insideH") { t2.inside_h = d.inside_h; }
                if has("insideV") { t2.inside_v = d.inside_v; }
                table.borders = t2;
            }
            if let Some(m) = w(&tpr, "tblCellMar") {
                apply_margins(read_margins(&m), &mut table);
            }
            table.indent = w(&tpr, "tblInd").and_then(|n| tw(&n, "w")).unwrap_or(0.0);
            table.align = match w(&tpr, "jc").and_then(|n| wval(&n)) {
                Some("center") => Align::Center,
                Some("right" | "end") => Align::Right,
                _ => Align::Left,
            };
            if let Some(tw_) = w(&tpr, "tblW") {
                if wattr(&tw_, "type") == Some("pct") {
                    let v = wattr(&tw_, "w").unwrap_or("0");
                    table.pct = if let Some(p) = v.strip_suffix('%') { p.parse::<f32>().ok().map(|p| p / 100.0) } else { num(Some(v)).map(|v| v / 5000.0) };
                }
            }
            table.shading = w(&tpr, "shd").and_then(|s| shading(&s)).flatten();
        }
        if let Some(g) = w(&t, "tblGrid") {
            table.cols = g.children().filter(|c| is(c, W, "gridCol")).map(|c| tw(&c, "w").unwrap_or(0.0)).collect();
        }
        let rows: Vec<Node> = t.children().filter(|c| is(c, W, "tr")).collect();
        for (ri, tr) in rows.iter().enumerate() {
            let mut row = Row::default();
            if let Some(trpr) = w(&tr, "trPr") {
                if let Some(h) = w(&trpr, "trHeight") {
                    row.height = tw(&h, "val").map(|v| (v, wattr(&h, "hRule") == Some("exact")));
                }
                row.header = w(&trpr, "tblHeader").is_some_and(|n| on(&n));
                row.whole = w(&trpr, "cantSplit").is_some_and(|n| on(&n));
                row.before = w(&trpr, "gridBefore").and_then(|n| num(wval(&n))).unwrap_or(0.0) as usize;
            }
            let mut tcs: Vec<Node> = Vec::new();
            for c in tr.children().filter(|c| c.is_element()) {
                if is(&c, W, "tc") {
                    tcs.push(c);
                } else if is(&c, W, "sdt") {
                    if let Some(content) = w(&c, "sdtContent") {
                        tcs.extend(content.children().filter(|x| is(x, W, "tc")));
                    }
                }
            }
            let span_of = |tc: &Node| w(tc, "tcPr").and_then(|p| w(&p, "gridSpan")).and_then(|n| num(wval(&n))).map_or(1, |v| (v as usize).clamp(1, 64));
            let ends: usize = row.before + tcs.iter().map(span_of).sum::<usize>();
            let mut col = row.before;
            for tc in tcs {
                let ncols = ends.max(table.cols.len());
                let mut look = look.cell(&parts, (ri, rows.len()), (col, span_of(&tc), ncols));
                let s = &mut look.sides;
                for (side, named) in [
                    (&mut s.top, if ri == 0 { own[0] } else { own[4] }),
                    (&mut s.bottom, if ri + 1 == rows.len() { own[2] } else { own[4] }),
                    (&mut s.left, if col == 0 { own[1] } else { own[5] }),
                    (&mut s.right, if col + span_of(&tc) >= ncols { own[3] } else { own[5] }),
                ] {
                    if named {
                        *side = None;
                    }
                }
                let mut cell = Cell { span: span_of(&tc), shading: look.shading.flatten(), borders: look.sides, valign: look.valign.unwrap_or_default(), ..Default::default() };
                col += cell.span;
                if let Some(tcpr) = w(&tc, "tcPr") {
                    cell.width = w(&tcpr, "tcW").filter(|n| wattr(n, "type").is_none_or(|t| t == "dxa")).and_then(|n| tw(&n, "w"));
                    cell.vmerge = match w(&tcpr, "vMerge") {
                        Some(v) if wval(&v) == Some("restart") => VMerge::Restart,
                        Some(_) => VMerge::Continue,
                        None => VMerge::No,
                    };
                    if let Some(v) = w(&tcpr, "vAlign") {
                        cell.valign = read_valign(&v);
                    }
                    if let Some(s) = w(&tcpr, "shd").and_then(|s| shading(&s)) {
                        cell.shading = s;
                    }
                    if let Some(b) = w(&tcpr, "tcBorders") {
                        let side = |n: &str| w(&b, n).map(|c| border(&c));
                        cell.borders = Sides {
                            top: side("top").or(cell.borders.top),
                            left: side("left").or_else(|| side("start")).or(cell.borders.left),
                            bottom: side("bottom").or(cell.borders.bottom),
                            right: side("right").or_else(|| side("end")).or(cell.borders.right),
                        };
                    }
                    if let Some(m) = w(&tcpr, "tcMar") {
                        cell.margins = read_margins(&m);
                    }
                }
                let mut ctx = Context { table_para: tpara.clone(), table_run: trun.clone() };
                ctx.table_para.over(&look.para);
                ctx.table_run.over(&look.run);
                self.blocks(tc, &ctx, &mut cell.blocks);
                row.cells.push(cell);
            }
            table.rows.push(row);
        }
        table
    }

    fn section_props(&mut self, s: Node, sec: &mut Section) {
        if let Some(sz) = w(&s, "pgSz") {
            sec.page_w = tw(&sz, "w").filter(|v| *v >= 48.0).unwrap_or(sec.page_w).min(20_000.0);
            sec.page_h = tw(&sz, "h").filter(|v| *v >= 48.0).unwrap_or(sec.page_h).min(20_000.0);
        }
        if let Some(m) = w(&s, "pgMar") {
            let g = |n: &str, d: f32| tw(&m, n).unwrap_or(d);
            sec.margin = Sides {
                top: g("top", 96.0).abs(),
                left: g("left", 96.0).max(0.0),
                bottom: g("bottom", 96.0).abs(),
                right: g("right", 96.0).max(0.0),
            };
            sec.header_dist = g("header", 48.0).max(0.0);
            sec.footer_dist = g("footer", 48.0).max(0.0);
            // Margins that leave no room for text: Word won't save them, a hand-made file might.
            if sec.margin.left + sec.margin.right > sec.page_w - 48.0 {
                sec.margin.left = 48.0;
                sec.margin.right = 48.0;
            }
            if sec.margin.top + sec.margin.bottom > sec.page_h - 48.0 {
                sec.margin.top = 48.0;
                sec.margin.bottom = 48.0;
            }
        }
        if let Some(n) = w(&s, "pgNumType") {
            sec.page_start = num(wattr(&n, "start")).map(|v| v as i64);
            sec.page_fmt = wattr(&n, "fmt").unwrap_or("decimal").to_string();
        }
        sec.title_page = w(&s, "titlePg").is_some_and(|n| on(&n));
        sec.grid = w(&s, "docGrid")
            .filter(|g| matches!(wattr(g, "type"), Some("lines" | "linesAndChars" | "snapToChars")))
            .and_then(|g| tw(&g, "linePitch"))
            .filter(|&p| p >= 4.0);
        sec.continuous = w(&s, "type").and_then(|n| wval(&n)) == Some("continuous");
        for (tag, is_header) in [("headerReference", true), ("footerReference", false)] {
            for r in s.children().filter(|c| is(c, W, tag)) {
                let Some(part) = r.attribute((R, "id")).and_then(|id| self.rels.get(id)).cloned() else { continue };
                let blocks = self.header_part(&part);
                let hf = if is_header { &mut sec.headers } else { &mut sec.footers };
                match wattr(&r, "type") {
                    Some("first") => hf.first = Some(blocks),
                    Some("even") => hf.even = Some(blocks),
                    _ => hf.default = Some(blocks),
                }
            }
        }
    }

    fn header_part(&mut self, part: &str) -> Vec<Block> {
        let Some(s) = self.pkg.part(part) else { return Vec::new() };
        let Ok(x) = Xml::parse_with_options(&s, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 4_000_000, ..Default::default() }) else { return Vec::new() };
        let saved = std::mem::replace(&mut self.rels, self.pkg.rels(part));
        let was = std::mem::replace(&mut self.in_header, true);
        let mut out = Vec::new();
        self.blocks(x.root_element(), &Context::default(), &mut out);
        self.in_header = was;
        self.rels = saved;
        out
    }
}

fn field_kind(instr: &str) -> Option<Field> {
    let mut words = instr.split_whitespace();
    match words.next()?.to_ascii_uppercase().as_str() {
        "PAGE" => {
            // A format of its own: "PAGE \\* roman" (its case says which).
            let fmt = words.skip_while(|w| *w != "\\*").nth(1).and_then(|f| match f {
                "Arabic" | "ARABIC" | "arabic" => Some("decimal"),
                "roman" => Some("lowerRoman"),
                "ROMAN" | "Roman" => Some("upperRoman"),
                "alphabetic" => Some("lowerLetter"),
                "ALPHABETIC" | "Alphabetic" => Some("upperLetter"),
                "Ordinal" | "ordinal" => Some("ordinal"),
                _ => None,
            });
            Some(Field::Page(fmt))
        }
        "NUMPAGES" | "SECTIONPAGES" => Some(Field::Pages),
        _ => None,
    }
}

fn push_text(out: &mut Vec<Inline>, s: &str, p: &RunProps, merge: bool) {
    if s.is_empty() {
        return;
    }
    let s: String = if p.caps == Some(true) || p.small_caps == Some(true) { s.to_uppercase() } else { s.to_string() };
    // Runs split only by bookmarks or proofing marks join up (fewer ranges to format).
    if let Some(Inline::Text(t, q)) = out.last_mut().filter(|_| merge) {
        if q == p {
            t.push_str(&s);
            return;
        }
    }
    out.push(Inline::Text(s, p.clone()));
}

/// The document part the package's root relationships name (`word/document.xml` nearly always).
fn main_part(pkg: &mut Package) -> String {
    const OFFICE_DOC: &str = "/officeDocument";
    pkg.part("_rels/.rels")
        .and_then(|s| {
            let x = Xml::parse(&s).ok()?;
            x.descendants()
                .filter(|n| n.has_tag_name("Relationship"))
                .find(|n| n.attribute("Type").is_some_and(|t| t.ends_with(OFFICE_DOC)))
                .and_then(|n| n.attribute("Target"))
                .map(|t| resolve("", t))
        })
        .unwrap_or_else(|| "word/document.xml".to_string())
}

pub fn read(bytes: Vec<u8>) -> Result<Document, String> {
    let zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "not a Word document (it isn't a zip package)".to_string())?;
    let mut pkg = Package { zip, media_bytes: 0 };
    let main = main_part(&mut pkg);
    let body_xml = pkg.part(&main).ok_or("the document has no body (word/document.xml)")?;
    let rels = pkg.rels(&main);
    let part_of = |kind: &str| rels.iter().find(|(_, t)| t.ends_with(kind)).map(|(_, t)| t.clone());
    let dir = main.rsplit_once('/').map_or("", |(d, _)| d).to_string();
    let named = |rels: &HashMap<String, String>, file: &str| {
        rels.values().find(|t| t.rsplit('/').next().is_some_and(|f| f.eq_ignore_ascii_case(file))).cloned().unwrap_or_else(|| resolve(&dir, file))
    };
    let theme = part_of("theme1.xml").or_else(|| rels.values().find(|t| t.contains("theme/")).cloned()).and_then(|p| pkg.part(&p)).map(|s| read_theme(&s)).unwrap_or_default();
    let styles = pkg.part(&named(&rels, "styles.xml")).map(|s| read_styles(&s, &theme)).unwrap_or_default();
    let numbering = pkg.part(&named(&rels, "numbering.xml")).map(|s| read_numbering(&s, &theme, &styles)).unwrap_or_default();
    let settings = pkg.part(&named(&rels, "settings.xml"));
    let (mut default_tab, mut even_odd, mut compat) = (48.0, false, 12);
    let settings = settings.as_deref().and_then(|s| Xml::parse(s).ok());
    if let Some(s) = &settings {
        let root = s.root_element();
        if let Some(t) = w(&root, "defaultTabStop").and_then(|n| num(wval(&n))) {
            default_tab = twips(t).max(6.0);
        }
        even_odd = w(&root, "evenAndOddHeaders").is_some_and(|n| on(&n));
        if let Some(m) = s.descendants().find(|n| is(n, W, "compatSetting") && wattr(n, "name") == Some("compatibilityMode")).and_then(|n| num(wattr(&n, "val"))) {
            compat = m as u32;
        }
    }
    let x = Xml::parse_with_options(&body_xml, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 16_000_000, ..Default::default() }).map_err(|e| format!("the document's XML is broken ({e})"))?;
    let body = x.root_element().children().find(|c| is(c, W, "body")).ok_or("the document has no body")?;

    let said = [body.children().find(|c| is(c, W, "sectPr")), settings.as_ref().map(|s| s.root_element())];
    let (footnotes, endnotes) = (Notes::new("footnotePr", "decimal", said), Notes::new("endnotePr", "lowerRoman", said));
    let mut r = Reader { pkg: &mut pkg, styles, numbering, theme, media: HashMap::new(), rels, in_header: false, depth: 0, footnotes, endnotes };
    let mut sections = Vec::new();
    let mut cur = Section::default();
    let ctx = Context::default();
    for c in body.children().filter(|c| c.is_element()) {
        if is(&c, W, "sectPr") {
            continue; // the last section's, read below
        }
        // A paragraph whose properties end a section: its blocks belong to the section that ends.
        let ends = is(&c, W, "p").then(|| w(&c, "pPr").and_then(|p| w(&p, "sectPr"))).flatten();
        r.block(c, &ctx, &mut cur.blocks);
        if let Some(s) = ends {
            r.section_props(s, &mut cur);
            sections.push(std::mem::take(&mut cur));
        }
    }
    if let Some(s) = body.children().find(|c| is(c, W, "sectPr")) {
        r.section_props(s, &mut cur);
    }
    sections.push(cur);
    // Every section's page settings come from its own sectPr; one without headers inherits the last ones.
    for i in 1..sections.len() {
        let (a, b) = sections.split_at_mut(i);
        let prev = &a[i - 1];
        let s = &mut b[0];
        for (mine, theirs) in [(&mut s.headers, &prev.headers), (&mut s.footers, &prev.footers)] {
            if mine.default.is_none() {
                mine.default = theirs.default.clone();
            }
            if mine.even.is_none() {
                mine.even = theirs.even.clone();
            }
            if mine.first.is_none() && s.title_page {
                mine.first = theirs.first.clone();
            }
        }
    }
    let media = std::mem::take(&mut r.media);
    Ok(Document { sections, media, default_tab, even_odd_headers: even_odd, compat })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal package: document.xml (and optional styles/numbering) in a zip in memory.
    pub(crate) fn package(document: &str, styles: Option<&str>, numbering: Option<&str>) -> Vec<u8> {
        package_of(document, &[("styles", styles), ("numbering", numbering)], &[])
    }

    /// With any other parts ("styles", "settings"...) and pictures (rId "media/name").
    pub(crate) fn package_of(document: &str, parts: &[(&str, Option<&str>)], media: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let mut rels = String::from(r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
            let mut put = |name: &str, body: &[u8]| {
                z.start_file(format!("word/{name}"), o).unwrap();
                z.write_all(body).unwrap();
            };
            put("document.xml", document.as_bytes());
            for (name, body) in parts {
                if let Some(b) = body {
                    rels.push_str(&format!(r#"<Relationship Id="r-{name}" Type="{R}/{name}" Target="{name}.xml"/>"#));
                    put(&format!("{name}.xml"), b.as_bytes());
                }
            }
            for (name, body) in media {
                rels.push_str(&format!(r#"<Relationship Id="{name}" Type="{R}/image" Target="media/{name}"/>"#));
                put(&format!("media/{name}"), body);
            }
            rels.push_str("</Relationships>");
            put("_rels/document.xml.rels", rels.as_bytes());
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    pub(crate) fn doc(body: &str) -> String {
        format!(r#"<?xml version="1.0"?><w:document xmlns:w="{W}" xmlns:r="{R}"><w:body>{body}</w:body></w:document>"#)
    }

    fn paras(d: &Document) -> Vec<&Para> {
        d.sections.iter().flat_map(|s| &s.blocks).filter_map(|b| if let Block::Para(p) = b { Some(p) } else { None }).collect()
    }

    #[test]
    fn reads_runs_and_their_formatting() {
        let d = read(package(
            &doc(r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:r><w:rPr><w:b/><w:color w:val="FF0000"/><w:sz w:val="28"/></w:rPr><w:t>world</w:t></w:r></w:p>"#),
            None,
            None,
        ))
        .unwrap();
        let p = paras(&d)[0];
        assert_eq!(p.props.align, Some(Align::Center));
        let Inline::Text(t, r) = &p.inlines[1] else { panic!() };
        assert_eq!(t, "world");
        assert_eq!(r.bold, Some(true));
        assert_eq!(r.color, Some(Some(0xFF0000)));
        assert_eq!(r.size, Some(14.0));
        assert!(matches!(&p.inlines[0], Inline::Text(t, _) if t == "Hello "));
    }

    #[test]
    fn styles_cascade_and_direct_formatting_wins() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W}"><w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="259" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>
            <w:style w:type="paragraph" w:default="1" w:styleId="Normal"/>
            <w:style w:type="paragraph" w:styleId="Heading1"><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:spacing w:before="240" w:after="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>
            <w:style w:type="character" w:styleId="Strong"><w:rPr><w:i/></w:rPr></w:style></w:styles>"#
        );
        let d = read(package(
            &doc(r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:rPr><w:rStyle w:val="Strong"/><w:b w:val="0"/></w:rPr><w:t>Title</w:t></w:r></w:p><w:p><w:r><w:t>Body</w:t></w:r></w:p>"#),
            Some(&styles),
            None,
        ))
        .unwrap();
        let ps = paras(&d);
        assert_eq!(ps[0].props.keep_next, Some(true));
        assert_eq!(ps[0].props.before, Some(16.0));
        assert_eq!(ps[0].props.after, Some(0.0));
        let Inline::Text(_, r) = &ps[0].inlines[0] else { panic!() };
        assert_eq!((r.bold, r.italic, r.size), (Some(false), Some(true), Some(16.0)));
        assert!(matches!(ps[0].props.line, Some(LineRule::Auto(k)) if (k - 1.079).abs() < 0.01));
        let Inline::Text(_, r) = &ps[1].inlines[0] else { panic!() };
        assert_eq!(r.size, Some(11.0));
        assert_eq!(ps[1].props.after, Some(160.0 / 15.0));
    }

    #[test]
    fn numbers_lists_by_level() {
        let numbering = format!(
            r#"<w:numbering xmlns:w="{W}"><w:abstractNum w:abstractNumId="0">
            <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
            <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl></w:abstractNum>
            <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="&#xF0B7;"/><w:rPr><w:rFonts w:ascii="Symbol" w:hAnsi="Symbol"/></w:rPr></w:lvl></w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num></w:numbering>"#
        );
        let item = |id: u32, lvl: u32| format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{lvl}"/><w:numId w:val="{id}"/></w:numPr></w:pPr><w:r><w:t>x</w:t></w:r></w:p>"#);
        let body = [item(1, 0), item(1, 1), item(1, 1), item(1, 0), item(1, 1), item(2, 0)].concat();
        let d = read(package(&doc(&body), None, Some(&numbering))).unwrap();
        let labels: Vec<String> = paras(&d).iter().map(|p| p.label.as_ref().unwrap().0.clone()).collect();
        assert_eq!(labels, ["1.", "1.a)", "1.b)", "2.", "2.a)", "\u{2022}"]);
        let p = paras(&d)[0];
        assert_eq!((p.props.left, p.props.first), (Some(48.0), Some(-24.0)));
        assert_eq!(paras(&d)[5].label.as_ref().unwrap().1.font, None);
    }

    fn labels(numbering: &str, items: &[(u32, u32)]) -> Vec<String> {
        let body: String = items.iter().map(|(id, lvl)| format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{lvl}"/><w:numId w:val="{id}"/></w:numPr></w:pPr><w:r><w:t>x</w:t></w:r></w:p>"#)).collect();
        let numbering = format!(r#"<w:numbering xmlns:w="{W}">{numbering}</w:numbering>"#);
        let d = read(package(&doc(&body), None, Some(&numbering))).unwrap();
        paras(&d).iter().map(|p| p.label.as_ref().map_or(String::new(), |l| l.0.clone())).collect()
    }

    #[test]
    fn lists_of_one_definition_go_on_from_each_other() {
        let lvl = |i: u32, text: &str| format!(r#"<w:lvl w:ilvl="{i}"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="{text}"/></w:lvl>"#);
        let list = format!(
            r#"<w:abstractNum w:abstractNumId="0">{}{}</w:abstractNum>
            <w:abstractNum w:abstractNumId="1"><w:numStyleLink w:val="Outline"/></w:abstractNum>
            <w:abstractNum w:abstractNumId="2"><w:styleLink w:val="Outline"/>{}</w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="0"/></w:num>
            <w:num w:numId="3"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>
            <w:num w:numId="4"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:lvl w:ilvl="0"><w:start w:val="3"/><w:numFmt w:val="upperLetter"/><w:lvlText w:val="(%1)"/></w:lvl></w:lvlOverride></w:num>
            <w:num w:numId="5"><w:abstractNumId w:val="1"/></w:num>"#,
            lvl(0, "%1."),
            lvl(1, "%1.%2"),
            lvl(0, "Part %1"),
        );
        assert_eq!(labels(&list, &[(1, 0), (1, 1), (2, 0), (2, 1), (3, 0), (3, 0)]), ["1.", "1.1", "2.", "2.1", "1.", "2."]);
        assert_eq!(labels(&list, &[(1, 0), (4, 0), (4, 0)]), ["1.", "(C)", "(D)"]);
        assert_eq!(labels(&list, &[(5, 0), (5, 0)]), ["Part 1", "Part 2"]);
    }

    #[test]
    fn shading_and_strikes_dont_undo_each_other() {
        let run = |pr: &str| {
            let d = read(package(&doc(&format!(r#"<w:p><w:r><w:rPr>{pr}</w:rPr><w:t>x</w:t></w:r></w:p>"#)), None, None)).unwrap();
            let Inline::Text(_, r) = &paras(&d)[0].inlines[0] else { panic!() };
            (r.back(), r.struck())
        };
        assert_eq!(run(r#"<w:highlight w:val="yellow"/><w:shd w:val="clear" w:color="auto" w:fill="auto"/>"#).0, Some(0xFFFF00));
        assert_eq!(run(r#"<w:shd w:val="clear" w:fill="00FF00"/>"#).0, Some(0x00FF00));
        assert_eq!(run(r#"<w:shd w:val="pct50" w:color="000000" w:fill="FFFFFF"/>"#).0, Some(0x808080));
        assert!(run(r#"<w:strike/><w:dstrike w:val="0"/>"#).1);
        assert!(!run(r#"<w:strike w:val="0"/>"#).1);
    }

    #[test]
    fn notes_are_numbered_in_the_order_they_come() {
        let note = |k: &str, id: u32| format!(r#"<w:r><w:{k}Reference w:id="{id}"/></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r>"#);
        let body = format!("<w:p>{}{}{}{}</w:p>", note("footnote", 2), note("footnote", 3), note("endnote", 7), note("endnote", 9));
        let marks = |bytes: Vec<u8>| -> String {
            let d = read(bytes).unwrap();
            paras(&d)[0].inlines.iter().filter_map(|i| if let Inline::Text(t, _) = i { Some(t.as_str()) } else { None }).collect::<String>().trim().to_string()
        };
        assert_eq!(marks(package(&doc(&body), None, None)), "1 2 i ii");
        let settings = format!(r#"<w:settings xmlns:w="{W}"><w:footnotePr><w:numFmt w:val="upperLetter"/><w:numStart w:val="3"/></w:footnotePr></w:settings>"#);
        assert_eq!(marks(package_of(&doc(&body), &[("settings", Some(&settings))], &[])), "C D i ii");
    }

    #[test]
    fn page_fields_without_a_stored_result_are_still_page_numbers() {
        let field = |instr: &str, rest: &str| format!(r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> {instr} </w:instrText></w:r>{rest}<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#);
        let footer = format!(r#"<w:ftr xmlns:w="{W}">{}{}</w:ftr>"#, field("PAGE", ""), field(r"PAGE \* roman", r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>i</w:t></w:r>"#));
        let body = r#"<w:p/><w:sectPr><w:footerReference w:type="default" r:id="r-footer"/><w:pgNumType w:fmt="upperRoman" w:start="4"/></w:sectPr>"#;
        let d = read(package_of(&doc(body), &[("footer", Some(&footer))], &[])).unwrap();
        let s = &d.sections[0];
        assert_eq!((s.page_start, s.page_fmt.as_str()), (Some(4), "upperRoman"));
        let fields: Vec<Field> = s.footers.default.as_ref().unwrap().iter().filter_map(|b| if let Block::Para(p) = b { p.inlines.iter().find_map(|i| if let Inline::Field(f, _) = i { Some(*f) } else { None }) } else { None }).collect();
        assert_eq!(fields, [Field::Page(None), Field::Page(Some("lowerRoman"))]);
    }

    #[test]
    fn strict_documents_open() {
        let strict = doc(r#"<w:p><w:r><w:rPr><w:sz w:val="14pt"/></w:rPr><w:t>Strict</w:t></w:r></w:p>"#).replace(W, &format!("{STRICT}wordprocessingml/main")).replace(R, &format!("{STRICT}officeDocument/relationships"));
        let d = read(package(&strict, None, None)).unwrap();
        let Inline::Text(t, r) = &paras(&d)[0].inlines[0] else { panic!() };
        assert_eq!((t.as_str(), r.size), ("Strict", Some(14.0)));
    }

    #[test]
    fn table_styles_dress_their_parts() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W}"><w:style w:type="table" w:styleId="Grid"><w:tblPr><w:tblStyleRowBandSize w:val="1"/></w:tblPr>
            <w:tblStylePr w:type="firstRow"><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:tcPr><w:tcBorders><w:bottom w:val="single" w:sz="12"/></w:tcBorders><w:shd w:val="clear" w:fill="4472C4"/></w:tcPr></w:tblStylePr>
            <w:tblStylePr w:type="firstCol"><w:rPr><w:i/></w:rPr></w:tblStylePr>
            <w:tblStylePr w:type="band1Horz"><w:tcPr><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr></w:tblStylePr></w:style></w:styles>"#
        );
        let row = r#"<w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr>"#.repeat(4);
        let table = |look: &str| {
            let d = read(package(&doc(&format!(r#"<w:tbl><w:tblPr><w:tblStyle w:val="Grid"/>{look}</w:tblPr>{row}</w:tbl>"#)), Some(&styles), None)).unwrap();
            let Block::Table(t) = d.sections[0].blocks[0].clone() else { panic!() };
            t
        };
        let shades = |t: &Table| t.rows.iter().map(|r| r.cells[1].shading).collect::<Vec<_>>();
        let run = |t: &Table, r: usize, c: usize| {
            let Block::Para(p) = &t.rows[r].cells[c].blocks[0] else { panic!() };
            let Inline::Text(_, r) = &p.inlines[0] else { panic!() };
            (r.bold == Some(true), r.italic == Some(true))
        };
        let t = table(r#"<w:tblLook w:val="04A0" w:firstRow="1" w:lastRow="0" w:firstColumn="1" w:lastColumn="0" w:noHBand="0" w:noVBand="1"/>"#);
        assert_eq!(shades(&t), [Some(0x4472C4), Some(0xD9E2F3), None, Some(0xD9E2F3)]);
        assert_eq!((run(&t, 0, 1), run(&t, 1, 0), run(&t, 1, 1)), ((true, false), (false, true), (false, false)));
        assert!(t.rows[0].cells[0].borders.bottom.is_some_and(|b| b.is_some()) && t.rows[1].cells[0].borders.bottom.is_none());
        // Everything turned off.
        assert_eq!(shades(&table(r#"<w:tblLook w:val="0600"/>"#)), [None; 4]);
    }

    #[test]
    fn pictures_keep_their_crop_turn_and_group_places() {
        let a = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="p" xmlns:wpg="g""#;
        let pic = |id: &str, crop: &str, xfrm: &str, off: (i32, i32), ext: (i32, i32)| {
            format!(r#"<pic:pic><pic:blipFill><a:blip r:embed="{id}"/>{crop}</pic:blipFill><pic:spPr><a:xfrm {xfrm}><a:off x="{}" y="{}"/><a:ext cx="{}" cy="{}"/></a:xfrm></pic:spPr></pic:pic>"#, off.0, off.1, ext.0, ext.1)
        };
        let draw = |inner: &str| format!(r#"<w:p><w:r><w:drawing><wp:inline xmlns:wp="{WP}" {a}><wp:extent cx="1905000" cy="952500"/><a:graphic><a:graphicData>{inner}</a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#);
        let image = |inner: &str| {
            let d = read(package_of(&doc(&draw(inner)), &[], &[("one.png", b"1"), ("two.png", b"2")])).unwrap();
            let Inline::Image(i) = &paras(&d)[0].inlines[0] else { panic!() };
            i.clone()
        };
        let i = image(&pic("one.png", r#"<a:srcRect l="25000" b="50000"/>"#, r#"rot="5400000" flipH="1""#, (0, 0), (1905000, 952500)));
        let p = &i.pics[0];
        assert_eq!((p.crop, p.turn, p.flip_h, p.flip_v), ([0.25, 0.0, 0.0, 0.5], 90.0, true, false));
        assert!((i.w - 100.0).abs() < 0.1 && (i.h - 200.0).abs() < 0.1, "turned, it takes the room it takes: {} x {}", i.w, i.h);
        assert!((p.x + 50.0).abs() < 0.1 && (p.y - 50.0).abs() < 0.1 && (p.w - 200.0).abs() < 0.1);
        // A group: each picture where the group puts it, in the group's own coordinates.
        let group = format!(
            r#"<wpg:wgp><wpg:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1905000" cy="952500"/><a:chOff x="1000" y="1000"/><a:chExt cx="2000" cy="1000"/></a:xfrm></wpg:grpSpPr>{}{}</wpg:wgp>"#,
            pic("one.png", "", "", (1000, 1000), (500, 1000)),
            pic("two.png", "", "", (2000, 1500), (1000, 500)),
        );
        let i = image(&group);
        let at: Vec<_> = i.pics.iter().map(|p| (p.part.rsplit('/').next().unwrap(), p.x.round(), p.y.round(), p.w.round(), p.h.round())).collect();
        assert_eq!(at, [("one.png", 0.0, 0.0, 50.0, 100.0), ("two.png", 100.0, 50.0, 100.0, 50.0)]);
    }

    #[test]
    fn page_breaks_split_paragraphs_and_fields_show_their_result() {
        let d = read(package(
            &doc(r#"<w:p><w:r><w:t>before</w:t><w:br w:type="page"/><w:t>after</w:t></w:r></w:p>
            <w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>7</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#),
            None,
            None,
        ))
        .unwrap();
        let b = &d.sections[0].blocks;
        assert!(matches!(&b[0], Block::Para(p) if matches!(&p.inlines[..], [Inline::Text(t, _)] if t == "before")));
        assert!(matches!(b[1], Block::PageBreak));
        assert!(matches!(&b[2], Block::Para(p) if matches!(&p.inlines[..], [Inline::Text(t, _)] if t == "after")));
        // In the body a PAGE field shows Word's cached result.
        assert!(matches!(&b[3], Block::Para(p) if matches!(&p.inlines[..], [Inline::Text(t, _)] if t == "7")));
    }

    #[test]
    fn reads_tables_and_sections() {
        let d = read(package(
            &doc(r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="16838" w:h="11906"/><w:pgMar w:top="720" w:left="720" w:bottom="720" w:right="720"/></w:sectPr></w:pPr></w:p>
            <w:tbl><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="8"/><w:insideV w:val="single" w:sz="4" w:color="FF0000"/></w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="1500"/><w:gridCol w:w="3000"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:shd w:fill="DDDDDD"/></w:tcPr><w:p><w:r><w:t>wide</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#),
            None,
            None,
        ))
        .unwrap();
        assert_eq!(d.sections.len(), 2);
        assert_eq!((d.sections[0].page_w.round(), d.sections[0].page_h.round()), (1123.0, 794.0));
        assert_eq!(d.sections[0].margin.left, 48.0);
        assert_eq!((d.sections[1].page_w, d.sections[1].page_h), (816.0, 1056.0));
        let Block::Table(t) = &d.sections[1].blocks[0] else { panic!() };
        assert_eq!(t.cols, [100.0, 200.0]);
        assert!(t.rows[0].header);
        assert_eq!((t.rows[0].cells[0].span, t.rows[0].cells[0].shading), (2, Some(0xDDDDDD)));
        assert_eq!(t.borders.inside_v.unwrap().color, 0xFF0000);
        assert!(t.borders.bottom.is_none());
        assert_eq!(t.rows[1].cells.len(), 2);
    }

    #[test]
    fn number_formats() {
        assert_eq!(format_number(4, "upperRoman"), "IV");
        assert_eq!(format_number(1994, "lowerRoman"), "mcmxciv");
        assert_eq!(format_number(28, "lowerLetter"), "bb");
        assert_eq!(format_number(12, "ordinal"), "12th");
        assert_eq!(format_number(22, "ordinal"), "22nd");
        assert_eq!(resolve("word", "../customXml/item.xml"), "customXml/item.xml");
        assert_eq!(resolve("word", "media/a.png"), "word/media/a.png");
        assert_eq!(resolve("word", "/word/media/a.png"), "word/media/a.png");
    }

    #[test]
    fn refuses_what_isnt_a_package() {
        assert!(read(b"not a zip".to_vec()).is_err());
        assert!(read(package("<x/>", None, None)).is_err());
    }
}
