//! A Word document read into what Looker draws: sections of paragraphs and tables, each paragraph's runs with
//! their formatting resolved through the styles (document defaults, table style, paragraph style, numbering,
//! character style, direct formatting, in Word's order), list labels counted in document order, and the
//! pictures' bytes. Pure Rust (zip + roxmltree): no Word, no Windows API, so it is unit tested here.
//!
//! Units: everything is in 96-dpi pixels (DIPs) once read: twips / 15, half points × 2/3, EMU / 9525.

use std::collections::HashMap;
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
    /// 0xRRGGBB; `Some(None)` = "auto" (black on the white page).
    pub color: Option<Option<u32>>,
    pub highlight: Option<Option<u32>>,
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
        take!(font, size, bold, italic, underline, strike, color, highlight, caps, small_caps, vert, hidden);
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
        take!(align, left, right, first, before, after, line, keep_next, break_before, widow, contextual, shading, border_top, border_bottom, num, snap);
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
    Page,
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

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    /// The picture's part in the package ("word/media/image1.png"); empty = none could be found.
    pub part: String,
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
        Some(s)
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

fn shading(n: &Node) -> Option<Option<u32>> {
    let fill = wattr(n, "fill")?;
    Some(if fill == "auto" { None } else { hex(fill) })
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
            "sz" => r.size = num(wval(&c)).map(|v| v / 2.0).filter(|&v| v > 0.0).or(r.size),
            "b" => r.bold = Some(on(&c)),
            "i" => r.italic = Some(on(&c)),
            "strike" | "dstrike" => r.strike = Some(on(&c)),
            "u" => r.underline = Some(on(&c)),
            "caps" => r.caps = Some(on(&c)),
            "smallCaps" => r.small_caps = Some(on(&c)),
            "vanish" | "specVanish" => r.hidden = Some(on(&c)),
            "color" => r.color = Some(wval(&c).and_then(hex)),
            "highlight" => r.highlight = Some(wval(&c).and_then(highlight)),
            "shd" => {
                if let Some(s) = shading(&c) {
                    r.highlight = Some(s);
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
}

#[derive(Default)]
struct Numbering {
    /// numId -> (abstract levels, start overrides per level).
    nums: HashMap<u32, (Vec<Level>, HashMap<usize, i64>)>,
    counters: HashMap<u32, [Option<i64>; 9]>,
}

fn read_numbering(s: &str, theme: &Theme) -> Numbering {
    let mut out = Numbering::default();
    let Ok(x) = Xml::parse(s) else { return out };
    let root = x.root_element();
    let mut abstracts: HashMap<String, Vec<Level>> = HashMap::new();
    for a in root.children().filter(|c| is(c, W, "abstractNum")) {
        let Some(id) = wattr(&a, "abstractNumId") else { continue };
        let mut levels = vec![Level::default(); 9];
        for l in a.children().filter(|c| is(c, W, "lvl")) {
            let i = num(wattr(&l, "ilvl")).unwrap_or(0.0) as usize;
            if i >= 9 {
                continue;
            }
            levels[i] = Level {
                start: w(&l, "start").and_then(|n| num(wval(&n))).unwrap_or(1.0) as i64,
                fmt: w(&l, "numFmt").and_then(|n| wval(&n)).unwrap_or("decimal").to_string(),
                text: w(&l, "lvlText").and_then(|n| wval(&n)).unwrap_or("").to_string(),
                para: w(&l, "pPr").map(|n| read_para_props(&n)).unwrap_or_default(),
                run: w(&l, "rPr").map(|n| read_run_props(&n, theme)).unwrap_or_default(),
                suffix: w(&l, "suff").and_then(|n| wval(&n)).unwrap_or("tab").to_string(),
            };
        }
        abstracts.insert(id.to_string(), levels);
    }
    for n in root.children().filter(|c| is(c, W, "num")) {
        let Some(id) = num(wattr(&n, "numId")).map(|v| v as u32) else { continue };
        let Some(levels) = w(&n, "abstractNumId").and_then(|a| wval(&a)).and_then(|a| abstracts.get(a)) else { continue };
        let mut overrides = HashMap::new();
        for o in n.children().filter(|c| is(c, W, "lvlOverride")) {
            let i = num(wattr(&o, "ilvl")).unwrap_or(0.0) as usize;
            if let Some(s) = w(&o, "startOverride").and_then(|s| num(wval(&s))) {
                overrides.insert(i, s as i64);
            }
        }
        out.nums.insert(id, (levels.clone(), overrides));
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

fn format_number(n: i64, fmt: &str) -> String {
    match fmt {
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
        let (levels, overrides) = self.nums.get(&id)?;
        let level = levels.get(lvl)?.clone();
        let starts: Vec<i64> = (0..9).map(|i| overrides.get(&i).copied().unwrap_or(levels[i].start)).collect();
        let c = self.counters.entry(id).or_insert([None; 9]);
        c[lvl] = Some(c[lvl].map_or(starts[lvl], |v| v + 1));
        for d in c.iter_mut().skip(lvl + 1) {
            *d = None;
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
                    let fmt = if i == lvl { level.fmt.as_str() } else { levels[i].fmt.as_str() };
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
                let instr = wattr(&c, "instr").unwrap_or("").trim().to_ascii_uppercase();
                match field_kind(&instr).filter(|_| self.in_header) {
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
                            if let Some(k) = field_kind(&f.0.trim().to_ascii_uppercase()).filter(|_| in_header) {
                                f.2 = true;
                                emit = Some(k);
                            }
                        }
                        if let (Some(k), false) = (emit, runs.fields.len() > 1 && runs.fields[..runs.fields.len() - 1].iter().any(|(_, s, r)| !*s || *r)) {
                            runs.out.push(Inline::Field(k, props.clone()));
                        }
                    }
                    Some("end") => {
                        runs.fields.pop();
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
                    let id = wattr(&c, "id").unwrap_or("");
                    let mut p = props.clone();
                    p.vert = Some(Some(Vert::Super));
                    runs.text(id, &p);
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
        let blip = frame.descendants().find(|n| is(n, A, "blip"));
        let Some(blip) = blip else { return };
        if !boxes.is_empty() || !(w > 0.5 && h > 0.5) {
            return;
        }
        let part = self.image_part(blip.attribute((R, "embed")).or_else(|| blip.attribute((R, "link"))));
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
        runs.out.push(Inline::Image(Image { part, w, h, place, behind }));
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
            runs.out.push(Inline::Image(Image { part, w, h, place: Place::Inline, behind: false }));
        }
    }

    fn table(&mut self, t: Node) -> Table {
        let tpr = w(&t, "tblPr");
        let style = tpr.and_then(|n| w(&n, "tblStyle")).and_then(|n| wval(&n)).map(str::to_string).or_else(|| self.styles.default_table.clone());
        let (look, tpara, trun) = style.as_deref().map(|s| self.styles.table_of(s)).unwrap_or_default();
        let ctx = Context { table_para: tpara, table_run: trun };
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
        for tr in t.children().filter(|c| is(c, W, "tr")) {
            let mut row = Row::default();
            if let Some(trpr) = w(&tr, "trPr") {
                if let Some(h) = w(&trpr, "trHeight") {
                    row.height = tw(&h, "val").map(|v| (v, wattr(&h, "hRule") == Some("exact")));
                }
                row.header = w(&trpr, "tblHeader").is_some_and(|n| on(&n));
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
            for tc in tcs {
                let mut cell = Cell { span: 1, ..Default::default() };
                if let Some(tcpr) = w(&tc, "tcPr") {
                    cell.span = w(&tcpr, "gridSpan").and_then(|n| num(wval(&n))).map_or(1, |v| (v as usize).clamp(1, 64));
                    cell.width = w(&tcpr, "tcW").filter(|n| wattr(n, "type").is_none_or(|t| t == "dxa")).and_then(|n| tw(&n, "w"));
                    cell.vmerge = match w(&tcpr, "vMerge") {
                        Some(v) if wval(&v) == Some("restart") => VMerge::Restart,
                        Some(_) => VMerge::Continue,
                        None => VMerge::No,
                    };
                    cell.valign = match w(&tcpr, "vAlign").and_then(|n| wval(&n)) {
                        Some("center") => VAlign::Center,
                        Some("bottom") => VAlign::Bottom,
                        _ => VAlign::Top,
                    };
                    cell.shading = w(&tcpr, "shd").and_then(|s| shading(&s)).flatten();
                    if let Some(b) = w(&tcpr, "tcBorders") {
                        let side = |n: &str| w(&b, n).map(|c| border(&c));
                        cell.borders = Sides {
                            top: side("top"),
                            left: side("left").or_else(|| side("start")),
                            bottom: side("bottom"),
                            right: side("right").or_else(|| side("end")),
                        };
                    }
                    if let Some(m) = w(&tcpr, "tcMar") {
                        cell.margins = read_margins(&m);
                    }
                }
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
    let word = instr.split_whitespace().next()?;
    match word {
        "PAGE" => Some(Field::Page),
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
    let numbering = pkg.part(&named(&rels, "numbering.xml")).map(|s| read_numbering(&s, &theme)).unwrap_or_default();
    let settings = pkg.part(&named(&rels, "settings.xml"));
    let (mut default_tab, mut even_odd, mut compat) = (48.0, false, 12);
    if let Some(s) = settings.as_deref().and_then(|s| Xml::parse(s).ok()) {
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

    let mut r = Reader { pkg: &mut pkg, styles, numbering, theme, media: HashMap::new(), rels, in_header: false, depth: 0 };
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
        use std::io::Write;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let mut rels = String::from(r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
            if styles.is_some() {
                rels.push_str(r#"<Relationship Id="rS" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#);
            }
            if numbering.is_some() {
                rels.push_str(r#"<Relationship Id="rN" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>"#);
            }
            rels.push_str("</Relationships>");
            for (name, body) in [("word/document.xml", Some(document)), ("word/styles.xml", styles), ("word/numbering.xml", numbering), ("word/_rels/document.xml.rels", Some(rels.as_str()))] {
                if let Some(b) = body {
                    z.start_file(name, o).unwrap();
                    z.write_all(b.as_bytes()).unwrap();
                }
            }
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
