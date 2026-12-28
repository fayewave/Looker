//! A PowerPoint presentation read into what Looker draws: each slide's background and shapes (its master's and
//! layout's own shapes behind it), every shape's place on the slide, outline, fill, line, text and picture
//! resolved through PowerPoint's inheritance (theme, master, layout placeholder, slide), so drawing needs no
//! XML. Pure Rust (zip + roxmltree): no PowerPoint, no Windows API, so it is unit tested here.
//!
//! Units: 96-dpi pixels (DIPs) once read (EMU / 9525), angles in degrees, font sizes in points.
//!
//! Inheritance, PowerPoint's order: a placeholder on a slide takes its place, outline, fill, line, text box
//! settings and list styles from the layout's placeholder it matches (by index, else by type), which takes
//! them from the master's (by type); text styles start at the master's title, body or other style (a shape
//! that isn't a placeholder starts at the presentation's default text style). Colours go through the
//! master's colour map (and a layout's or slide's override) to the theme. Shapes' `p:style` references pick
//! the theme's fill and line styles when the shape doesn't say.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use roxmltree::{Document as Xml, Node};

use super::presets::{self, Guides, Pen};

use crate::imaging::tabs::{Tab, TabKind};

/// Past this a part isn't read (a zip bomb, or not a presentation Looker can draw in reasonable time).
const MAX_PART: u64 = 64 << 20;
/// Pictures past this many bytes in all are left as grey boxes.
const MAX_MEDIA: u64 = 512 << 20;
const MAX_SLIDES: usize = 3000;
/// Groups in groups in groups...: past this depth the rest is left out.
const MAX_DEPTH: usize = 16;
const MAX_SHAPES: usize = 20_000;

pub fn emu(v: f32) -> f32 {
    v / 9525.0
}

// --- The model --------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub rgb: u32,
    pub a: f32,
}

impl Color {
    pub const BLACK: Color = Color { rgb: 0, a: 1.0 };
    pub fn rgb(rgb: u32) -> Color {
        Color { rgb, a: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fill {
    None,
    Solid(Color),
    /// Stops at 0..1; `angle` in degrees clockwise from left to right; `path` = from the middle out.
    Grad { stops: Vec<(f32, Color)>, angle: f32, path: bool },
    /// A picture part, stretched over the shape (crop: left, top, right, bottom as fractions).
    Picture { part: String, crop: [f32; 4] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Dash {
    #[default]
    Solid,
    Dash,
    Dot,
    DashDot,
    LongDash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Arrow {
    #[default]
    None,
    Triangle,
    Open,
    Oval,
    Diamond,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub color: Color,
    pub width: f32,
    pub dash: Dash,
    pub head: Arrow,
    pub tail: Arrow,
}

/// Where a shape sits on the slide: its box, turned `rot` degrees clockwise about its middle, then mirrored.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Xf {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub rot: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

/// An outline in the shape's own box (0..w, 0..h).
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub cmds: Vec<Cmd>,
    pub fill: bool,
    pub stroke: bool,
    /// How much lighter than the shape's fill this part is (below 0: darker), as a cube's sides are.
    pub shade: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Anchor {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub font: String,
    /// Points.
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Color,
    pub highlight: Option<Color>,
    /// Extra room between characters, points.
    pub spacing: f32,
    /// How far above the line it stands, points (below 0: under it).
    pub raise: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bullet {
    pub text: String,
    pub font: String,
    pub color: Color,
    /// Points.
    pub size: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spacing {
    /// A share of a single line (1.0 = single).
    Pct(f32),
    /// Points.
    Pts(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Para {
    pub align: Align,
    /// Where the text starts, from the text box's left inset.
    pub mar_l: f32,
    /// The first line's start relative to `mar_l` (negative: a hanging bullet, or a hanging indent).
    pub indent: f32,
    /// Its tab stops, from the text box's left inset, and how far apart they are past those.
    pub tabs: Vec<Tab>,
    pub default_tab: f32,
    pub bullet: Option<Bullet>,
    pub line: Spacing,
    pub before: Spacing,
    pub after: Spacing,
    pub runs: Vec<Run>,
    /// The paragraph mark's formatting: an empty paragraph is this tall.
    pub end: Run,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    /// Left, top, right, bottom.
    pub insets: [f32; 4],
    pub anchor: Anchor,
    pub wrap: bool,
    /// Text turned 90 or 270 degrees in its box (0: across).
    pub vert: i32,
    pub paras: Vec<Para>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub body: Body,
    pub fill: Fill,
    /// Left, top, right, bottom.
    pub borders: [Option<Line>; 4],
    pub span: (usize, usize),
    /// Covered by a merged cell to its left or above.
    pub covered: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub cols: Vec<f32>,
    /// Each row's least height and its cells.
    pub rows: Vec<(f32, Vec<Cell>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChartKind {
    /// Columns, or bars across when `horizontal`.
    Bar { horizontal: bool },
    Line,
    Area,
    /// A pie, or a doughnut with a hole (a share of the radius); the first slice starts `start` degrees
    /// clockwise from twelve o'clock.
    Pie { hole: f32, start: f32 },
    Scatter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stack {
    None,
    Stacked,
    Percent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub values: Vec<Option<f64>>,
    /// A scatter series' x values.
    pub xs: Vec<Option<f64>>,
    pub color: Color,
    pub line: Option<Line>,
    /// Points coloured on their own (a pie's slices, a highlighted bar).
    pub points: Vec<(usize, Color)>,
    pub markers: bool,
    /// The values' number format (Excel's).
    pub format: String,
    pub labels: Labels,
    /// Points labelled another way than the rest.
    pub own_labels: Vec<(usize, Labels)>,
}

impl Series {
    /// What's written at point `i`.
    pub fn labels_at(&self, i: usize) -> Labels {
        self.own_labels.iter().find(|l| l.0 == i).map_or(self.labels, |l| l.1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Labels {
    pub value: bool,
    pub percent: bool,
    pub category: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChartGroup {
    pub kind: ChartKind,
    pub stack: Stack,
    pub series: Vec<Series>,
    /// Room between bar clusters, a share of a bar's width.
    pub gap: f32,
    /// How far a cluster's bars overlap (-1..1).
    pub overlap: f32,
    /// Which of the chart's pairs of axes it's measured on.
    pub axes: usize,
    /// Every point its own colour (pies).
    pub vary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChartText {
    pub font: String,
    /// Points.
    pub size: f32,
    pub color: Color,
    pub bold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegendAt {
    Right,
    Left,
    Top,
    Bottom,
}

/// Where an axis's labels go: beside the axis, or at the other one's low or high end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelsAt {
    Next,
    Low,
    High,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AxisTitle {
    pub text: String,
    pub style: ChartText,
    /// Degrees, when the file says.
    pub turn: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    pub shown: bool,
    /// Its values or categories are written on it.
    pub labelled: bool,
    pub labels: LabelsAt,
    pub grid: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// From one gridline to the next.
    pub step: Option<f64>,
    /// A logarithmic scale's base.
    pub log: Option<f64>,
    /// From high to low (or last to first).
    pub reverse: bool,
    /// It crosses the other axis at that one's end, not its start.
    pub crosses_max: bool,
    /// One category in so many is named.
    pub skip: Option<usize>,
    /// The labels' angle, degrees, when the file sets one.
    pub turn: Option<f32>,
    pub title: Option<AxisTitle>,
    /// Its own number format (else the first series').
    pub format: Option<String>,
    pub text: ChartText,
}

/// The two axes a group of series is measured on.
#[derive(Clone, Debug, PartialEq)]
pub struct Axes {
    /// The categories', or a scatter chart's x.
    pub cat: Axis,
    pub val: Axis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub title: Option<(String, ChartText)>,
    pub groups: Vec<ChartGroup>,
    pub categories: Vec<String>,
    pub legend: Option<(LegendAt, ChartText)>,
    /// The first pair, and the second when some series have their own scale.
    pub axes: Vec<Axes>,
    pub labels_text: ChartText,
    pub fill: Fill,
    pub border: Option<Line>,
    pub grid_line: Line,
    pub axis_line: Line,
    /// Points sit in the middle of their category's band (`crossBetween="between"`), else on its edges.
    pub between: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Shape { paths: Vec<Path>, fill: Fill, line: Option<Line> },
    Chart(Box<Chart>),
    /// `clip`: the outline it's cut to (empty: its box).
    Picture { part: Option<String>, crop: [f32; 4], clip: Vec<Path>, line: Option<Line> },
    Table(Table),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub xf: Xf,
    pub kind: Kind,
    pub text: Option<Body>,
    /// Where its text goes in its box: left, top, right, bottom (a triangle's is its lower middle).
    pub text_box: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slide {
    pub bg: Fill,
    pub shapes: Vec<Shape>,
}

pub struct Deck {
    pub w: f32,
    pub h: f32,
    pub slides: Vec<Slide>,
    pub media: HashMap<String, Vec<u8>>,
}

// --- The package ------------------------------------------------------------------------------------

struct Package {
    zip: zip::ZipArchive<Cursor<Vec<u8>>>,
    media_bytes: u64,
    texts: HashMap<String, Option<std::rc::Rc<String>>>,
}

impl Package {
    fn part(&mut self, name: &str) -> Option<std::rc::Rc<String>> {
        let name = name.trim_start_matches('/').to_string();
        if let Some(t) = self.texts.get(&name) {
            return t.clone();
        }
        let read = (|| {
            let f = self.zip.by_name(&name).ok()?;
            if f.size() > MAX_PART {
                return None;
            }
            let mut s = String::new();
            f.take(MAX_PART).read_to_string(&mut s).ok()?;
            Some(std::rc::Rc::new(s))
        })();
        self.texts.insert(name, read.clone());
        read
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

    /// A part's relationships: id -> (type's last word, target part resolved against the part's folder).
    fn rels(&mut self, part: &str) -> HashMap<String, (String, String)> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let path = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
        let Some(s) = self.part(&path) else { return HashMap::new() };
        let Ok(x) = Xml::parse(&s) else { return HashMap::new() };
        x.descendants()
            .filter(|n| n.has_tag_name("Relationship"))
            .filter(|n| n.attribute("TargetMode") != Some("External"))
            .filter_map(|n| {
                let kind = n.attribute("Type")?.rsplit('/').next()?.to_string();
                Some((n.attribute("Id")?.to_string(), (kind, resolve(dir, n.attribute("Target")?))))
            })
            .collect()
    }
}

/// "media/image1.png" from "ppt/slides" -> "ppt/slides/media/image1.png"; "../x" climbs; "/ppt/x" is absolute.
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

fn rel_of<'r>(rels: &'r HashMap<String, (String, String)>, kind: &str) -> Option<&'r String> {
    rels.values().find(|(k, _)| k == kind).map(|(_, t)| t)
}

fn parse(s: &str) -> Option<Xml<'_>> {
    Xml::parse_with_options(s, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 16_000_000, ..Default::default() }).ok()
}

// --- XML helpers (by local name: p:, a:, dsp: and the rest share their element names) -------------

fn ch<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}
fn kids<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(|c| c.is_element())
}
fn path<'a, 'i>(n: Node<'a, 'i>, names: &[&str]) -> Option<Node<'a, 'i>> {
    names.iter().try_fold(n, |n, name| ch(n, name))
}
fn attr<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}
fn fnum(n: Node, name: &str) -> Option<f32> {
    attr(n, name)?.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}
fn flag(n: Node, name: &str) -> Option<bool> {
    attr(n, name).map(|v| matches!(v, "1" | "true" | "on"))
}
fn hex(s: &str) -> Option<u32> {
    if s.len() == 6 { u32::from_str_radix(s, 16).ok() } else { None }
}

/// The content an `mc:AlternateContent` stands for: its fallback (what any reader draws), else, with none or nothing in
/// it, its first choice.
fn alternate<'a, 'i>(n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    ch(n, "Fallback").filter(|f| kids(*f).next().is_some()).or_else(|| ch(n, "Choice"))
}

// --- Colours ----------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Base {
    Rgb(u32),
    Scheme(String),
    /// The placeholder colour a theme style or a reference fills in.
    Ph,
}

#[derive(Clone, Debug, PartialEq)]
struct ColorSpec {
    base: Base,
    mods: Vec<(String, f32)>,
}

const PRESET: &[(&str, u32)] = &[
    ("black", 0x000000),
    ("white", 0xFFFFFF),
    ("red", 0xFF0000),
    ("green", 0x008000),
    ("lime", 0x00FF00),
    ("blue", 0x0000FF),
    ("yellow", 0xFFFF00),
    ("cyan", 0x00FFFF),
    ("magenta", 0xFF00FF),
    ("gray", 0x808080),
    ("grey", 0x808080),
    ("ltGray", 0xD3D3D3),
    ("dkGray", 0xA9A9A9),
    ("orange", 0xFFA500),
    ("navy", 0x000080),
    ("purple", 0x800080),
    ("silver", 0xC0C0C0),
    ("maroon", 0x800000),
    ("teal", 0x008080),
    ("olive", 0x808000),
];

/// The colour element inside `n` (srgbClr, schemeClr, sysClr, prstClr, scrgbClr, hslClr), unresolved.
fn color_spec(n: Node) -> Option<ColorSpec> {
    for c in kids(n) {
        let base = match c.tag_name().name() {
            "srgbClr" => Base::Rgb(attr(c, "val").and_then(hex).unwrap_or(0)),
            "schemeClr" => match attr(c, "val") {
                Some("phClr") => Base::Ph,
                Some(v) => Base::Scheme(v.to_string()),
                None => continue,
            },
            "sysClr" => Base::Rgb(attr(c, "lastClr").and_then(hex).unwrap_or(match attr(c, "val") {
                Some("window") => 0xFFFFFF,
                _ => 0,
            })),
            "prstClr" => Base::Rgb(PRESET.iter().find(|(k, _)| Some(*k) == attr(c, "val")).map_or(0, |p| p.1)),
            "scrgbClr" => {
                let ch = |k| (fnum(c, k).unwrap_or(0.0) / 100_000.0).clamp(0.0, 1.0);
                let (r, g, b) = (to_srgb(ch("r")), to_srgb(ch("g")), to_srgb(ch("b")));
                Base::Rgb(pack(r, g, b))
            }
            "hslClr" => {
                let (h, s, l) = (fnum(c, "hue").unwrap_or(0.0) / 60_000.0, fnum(c, "sat").unwrap_or(0.0) / 100_000.0, fnum(c, "lum").unwrap_or(0.0) / 100_000.0);
                let (r, g, b) = from_hsl(h, s, l);
                Base::Rgb(pack(r, g, b))
            }
            _ => continue,
        };
        let mods = kids(c).filter_map(|m| Some((m.tag_name().name().to_string(), fnum(m, "val")? / 100_000.0))).collect();
        return Some(ColorSpec { base, mods });
    }
    None
}

fn unpack(v: u32) -> (f32, f32, f32) {
    ((v >> 16 & 0xFF) as f32 / 255.0, (v >> 8 & 0xFF) as f32 / 255.0, (v & 0xFF) as f32 / 255.0)
}
fn pack(r: f32, g: f32, b: f32) -> u32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    c(r) << 16 | c(g) << 8 | c(b)
}
fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}
fn to_srgb(v: f32) -> f32 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}
fn to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let l = (mx + mn) / 2.0;
    if mx - mn < 1e-6 {
        return (0.0, 0.0, l);
    }
    let d = mx - mn;
    let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
    let h = if mx == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}
fn from_hsl(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s <= 0.0 {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| {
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
    let h = h / 360.0;
    (hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0))
}

/// A colour with its modifiers applied (Office's: tint and shade in linear light, luminance and saturation in HSL).
fn apply(rgb: u32, mods: &[(String, f32)]) -> Color {
    let (mut r, mut g, mut b) = unpack(rgb);
    let mut a = 1.0f32;
    for (m, v) in mods {
        let v = *v;
        match m.as_str() {
            "tint" => {
                let t = |c: f32| to_srgb(to_linear(c) * v + (1.0 - v));
                (r, g, b) = (t(r), t(g), t(b));
            }
            "shade" => {
                let t = |c: f32| to_srgb(to_linear(c) * v);
                (r, g, b) = (t(r), t(g), t(b));
            }
            "lumMod" | "lumOff" | "satMod" | "satOff" | "hueOff" | "hueMod" | "lum" | "sat" | "hue" => {
                let (mut h, mut s, mut l) = to_hsl(r, g, b);
                match m.as_str() {
                    "lumMod" => l *= v,
                    "lumOff" => l += v,
                    "lum" => l = v,
                    "satMod" => s *= v,
                    "satOff" => s += v,
                    "sat" => s = v,
                    // Hue values are 60,000ths of a degree: /100,000 already taken, so ×100,000/60,000.
                    "hueOff" => h += v * 100_000.0 / 60_000.0,
                    "hueMod" => h *= v,
                    _ => h = v * 100_000.0 / 60_000.0,
                }
                (r, g, b) = from_hsl(h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
            }
            "alpha" => a = v,
            "alphaMod" => a *= v,
            "alphaOff" => a += v,
            "gray" => {
                let y = 0.3 * r + 0.59 * g + 0.11 * b;
                (r, g, b) = (y, y, y);
            }
            "inv" => (r, g, b) = (1.0 - r, 1.0 - g, 1.0 - b),
            "comp" => {
                let (h, s, l) = to_hsl(r, g, b);
                (r, g, b) = from_hsl((h + 180.0).rem_euclid(360.0), s, l);
            }
            _ => {}
        }
    }
    Color { rgb: pack(r, g, b), a: a.clamp(0.0, 1.0) }
}

// --- Fills and lines, as written (colours unresolved) ----------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum FillSpec {
    None,
    Solid(ColorSpec),
    Grad { stops: Vec<(f32, ColorSpec)>, angle: f32, path: bool },
    Picture { part: String, crop: [f32; 4] },
    /// The group's fill (`grpFill`).
    Group,
}

#[derive(Clone, Debug, PartialEq, Default)]
struct LineSpec {
    fill: Option<FillSpec>,
    width: Option<f32>,
    dash: Option<Dash>,
    head: Option<Arrow>,
    tail: Option<Arrow>,
}

impl LineSpec {
    fn over(&mut self, o: &LineSpec) {
        if o.fill.is_some() {
            self.fill = o.fill.clone();
        }
        self.width = o.width.or(self.width);
        self.dash = o.dash.or(self.dash);
        self.head = o.head.or(self.head);
        self.tail = o.tail.or(self.tail);
    }
}

fn crop_of(n: Node) -> [f32; 4] {
    let Some(r) = ch(n, "srcRect") else { return [0.0; 4] };
    ["l", "t", "r", "b"].map(|k| fnum(r, k).unwrap_or(0.0) / 100_000.0)
}

/// The fill element among `n`'s children, if any. `rels` resolve a picture's id to its part.
fn fill_spec(n: Node, rels: &HashMap<String, (String, String)>) -> Option<FillSpec> {
    kids(n).find_map(|c| fill_spec_from(c, rels))
}

fn arrow(n: Option<Node>) -> Option<Arrow> {
    Some(match attr(n?, "type")? {
        "none" => Arrow::None,
        "triangle" | "stealth" => Arrow::Triangle,
        "arrow" => Arrow::Open,
        "oval" => Arrow::Oval,
        "diamond" => Arrow::Diamond,
        _ => Arrow::Triangle,
    })
}

fn line_spec(ln: Node, rels: &HashMap<String, (String, String)>) -> LineSpec {
    LineSpec {
        fill: fill_spec(ln, rels),
        width: fnum(ln, "w").map(emu),
        dash: ch(ln, "prstDash").and_then(|d| attr(d, "val")).map(|v| match v {
            "solid" => Dash::Solid,
            "dot" | "sysDot" => Dash::Dot,
            "dash" | "sysDash" => Dash::Dash,
            "lgDash" => Dash::LongDash,
            _ => Dash::DashDot,
        }),
        head: arrow(ch(ln, "headEnd")),
        tail: arrow(ch(ln, "tailEnd")),
    }
}

// --- The theme --------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Theme {
    colors: HashMap<String, u32>,
    major: String,
    minor: String,
    fills: Vec<FillSpec>,
    lines: Vec<LineSpec>,
    bg_fills: Vec<FillSpec>,
}

fn read_theme(s: &str, rels: &HashMap<String, (String, String)>) -> Theme {
    let mut t = Theme { major: "Calibri Light".into(), minor: "Calibri".into(), ..Default::default() };
    let Some(x) = parse(s) else { return t };
    let root = x.root_element();
    let Some(el) = ch(root, "themeElements") else { return t };
    if let Some(cs) = ch(el, "clrScheme") {
        for c in kids(cs) {
            let v = kids(c).find_map(|k| match k.tag_name().name() {
                "srgbClr" => attr(k, "val").and_then(hex),
                "sysClr" => attr(k, "lastClr").and_then(hex),
                _ => None,
            });
            if let Some(v) = v {
                t.colors.insert(c.tag_name().name().to_string(), v);
            }
        }
    }
    if let Some(fs) = ch(el, "fontScheme") {
        if let Some(f) = path(fs, &["majorFont", "latin"]).and_then(|l| attr(l, "typeface")) {
            t.major = f.to_string();
        }
        if let Some(f) = path(fs, &["minorFont", "latin"]).and_then(|l| attr(l, "typeface")) {
            t.minor = f.to_string();
        }
    }
    if let Some(fm) = ch(el, "fmtScheme") {
        let fills = |name: &str| -> Vec<FillSpec> {
            ch(fm, name).map(|l| kids(l).filter_map(|f| fill_spec_from(f, rels)).collect()).unwrap_or_default()
        };
        t.fills = fills("fillStyleLst");
        t.bg_fills = fills("bgFillStyleLst");
        t.lines = ch(fm, "lnStyleLst").map(|l| kids(l).map(|ln| line_spec(ln, rels)).collect()).unwrap_or_default();
    }
    t
}

/// `c` itself as a fill element (`solidFill`, `gradFill`...), or None if it isn't one.
fn fill_spec_from(c: Node, rels: &HashMap<String, (String, String)>) -> Option<FillSpec> {
    Some(match c.tag_name().name() {
        "noFill" => FillSpec::None,
        "solidFill" => FillSpec::Solid(color_spec(c)?),
        "gradFill" => {
            let mut stops: Vec<(f32, ColorSpec)> = ch(c, "gsLst").map(|l| kids(l).filter_map(|g| Some((fnum(g, "pos").unwrap_or(0.0) / 100_000.0, color_spec(g)?))).collect()).unwrap_or_default();
            stops.sort_by(|a, b| a.0.total_cmp(&b.0));
            if stops.is_empty() {
                return None;
            }
            let angle = ch(c, "lin").and_then(|l| fnum(l, "ang")).map_or(90.0, |a| a / 60_000.0);
            FillSpec::Grad { stops, angle, path: ch(c, "path").is_some() }
        }
        "blipFill" => {
            let id = ch(c, "blip").and_then(|b| attr(b, "embed"))?;
            FillSpec::Picture { part: rels.get(id)?.1.clone(), crop: crop_of(c) }
        }
        "pattFill" => FillSpec::Solid(ch(c, "fgClr").and_then(color_spec)?),
        "grpFill" => FillSpec::Group,
        _ => return None,
    })
}

// --- Text styles ------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
enum BuKind {
    #[default]
    Unsaid,
    None,
    Char(String),
    Auto(String, i32),
}

#[derive(Clone, Debug, Default)]
struct RProps {
    font: Option<String>,
    size: Option<f32>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    color: Option<FillSpec>,
    highlight: Option<ColorSpec>,
    spacing: Option<f32>,
    baseline: Option<f32>,
    caps: Option<bool>,
    link: bool,
}

impl RProps {
    fn over(&mut self, o: &RProps) {
        if o.font.is_some() {
            self.font = o.font.clone();
        }
        self.size = o.size.or(self.size);
        self.bold = o.bold.or(self.bold);
        self.italic = o.italic.or(self.italic);
        self.underline = o.underline.or(self.underline);
        self.strike = o.strike.or(self.strike);
        if o.color.is_some() {
            self.color = o.color.clone();
        }
        if o.highlight.is_some() {
            self.highlight = o.highlight.clone();
        }
        self.spacing = o.spacing.or(self.spacing);
        self.baseline = o.baseline.or(self.baseline);
        self.caps = o.caps.or(self.caps);
        self.link |= o.link;
    }
}

#[derive(Clone, Debug, Default)]
struct PProps {
    align: Option<Align>,
    mar_l: Option<f32>,
    indent: Option<f32>,
    tabs: Option<Vec<Tab>>,
    default_tab: Option<f32>,
    line: Option<Spacing>,
    before: Option<Spacing>,
    after: Option<Spacing>,
    bullet: BuKind,
    bu_font: Option<Option<String>>,
    bu_color: Option<Option<ColorSpec>>,
    /// A share of the text's size (Some(None) = follow the text), or points.
    bu_size: Option<Option<Spacing>>,
    run: RProps,
}

impl PProps {
    fn over(&mut self, o: &PProps) {
        self.align = o.align.or(self.align);
        self.mar_l = o.mar_l.or(self.mar_l);
        self.indent = o.indent.or(self.indent);
        self.default_tab = o.default_tab.or(self.default_tab);
        if o.tabs.is_some() {
            self.tabs = o.tabs.clone();
        }
        self.line = o.line.or(self.line);
        self.before = o.before.or(self.before);
        self.after = o.after.or(self.after);
        if o.bullet != BuKind::Unsaid {
            self.bullet = o.bullet.clone();
        }
        if o.bu_font.is_some() {
            self.bu_font = o.bu_font.clone();
        }
        if o.bu_color.is_some() {
            self.bu_color = o.bu_color.clone();
        }
        if o.bu_size.is_some() {
            self.bu_size = o.bu_size;
        }
        self.run.over(&o.run);
    }
}

type Levels = Vec<PProps>;

fn empty_levels() -> Levels {
    vec![PProps::default(); 9]
}

fn spacing(n: Option<Node>) -> Option<Spacing> {
    let n = n?;
    if let Some(p) = ch(n, "spcPct") {
        return Some(Spacing::Pct(fnum(p, "val")? / 100_000.0));
    }
    ch(n, "spcPts").and_then(|p| fnum(p, "val")).map(|v| Spacing::Pts(v / 100.0))
}

fn read_rprops(n: Node, rels: &HashMap<String, (String, String)>) -> RProps {
    let mut r = RProps {
        size: fnum(n, "sz").map(|v| v / 100.0),
        bold: flag(n, "b"),
        italic: flag(n, "i"),
        underline: attr(n, "u").map(|v| v != "none"),
        strike: attr(n, "strike").map(|v| v != "noStrike"),
        spacing: fnum(n, "spc").map(|v| v / 100.0),
        baseline: fnum(n, "baseline").map(|v| v / 100_000.0),
        caps: attr(n, "cap").map(|v| v != "none"),
        ..Default::default()
    };
    for c in kids(n) {
        match c.tag_name().name() {
            "solidFill" | "noFill" | "gradFill" => r.color = fill_spec_from(c, rels),
            "latin" => r.font = attr(c, "typeface").filter(|f| !f.is_empty()).map(str::to_string),
            "highlight" => r.highlight = color_spec(c),
            "hlinkClick" => r.link = attr(c, "id").is_some_and(|i| !i.is_empty()),
            _ => {}
        }
    }
    r
}

fn read_pprops(n: Node, rels: &HashMap<String, (String, String)>) -> PProps {
    let mut p = PProps {
        align: attr(n, "algn").map(|a| match a {
            "ctr" => Align::Center,
            "r" => Align::Right,
            "just" | "dist" | "justLow" | "thaiDist" => Align::Justify,
            _ => Align::Left,
        }),
        mar_l: fnum(n, "marL").map(emu),
        indent: fnum(n, "indent").map(emu),
        default_tab: fnum(n, "defTabSz").map(emu),
        tabs: ch(n, "tabLst").map(|l| {
            let mut tabs: Vec<Tab> = kids(l)
                .filter_map(|t| {
                    let kind = match attr(t, "algn") {
                        Some("ctr") => TabKind::Center,
                        Some("r" | "dec") => TabKind::Right,
                        _ => TabKind::Left,
                    };
                    Some(Tab { pos: emu(fnum(t, "pos")?), kind, dots: false })
                })
                .collect();
            tabs.sort_by(|a, b| a.pos.total_cmp(&b.pos));
            tabs
        }),
        line: spacing(ch(n, "lnSpc")),
        before: spacing(ch(n, "spcBef")),
        after: spacing(ch(n, "spcAft")),
        ..Default::default()
    };
    for c in kids(n) {
        match c.tag_name().name() {
            "buNone" => p.bullet = BuKind::None,
            "buChar" => p.bullet = BuKind::Char(attr(c, "char").unwrap_or("•").to_string()),
            "buAutoNum" => p.bullet = BuKind::Auto(attr(c, "type").unwrap_or("arabicPeriod").to_string(), fnum(c, "startAt").map_or(1, |v| v as i32)),
            "buBlip" => p.bullet = BuKind::Char("•".into()),
            "buFont" => p.bu_font = Some(attr(c, "typeface").map(str::to_string)),
            "buFontTx" => p.bu_font = Some(None),
            "buClr" => p.bu_color = Some(color_spec(c)),
            "buClrTx" => p.bu_color = Some(None),
            "buSzPct" => p.bu_size = Some(fnum(c, "val").map(|v| Spacing::Pct(v / 100_000.0))),
            "buSzPts" => p.bu_size = Some(fnum(c, "val").map(|v| Spacing::Pts(v / 100.0))),
            "buSzTx" => p.bu_size = Some(None),
            "defRPr" => p.run = read_rprops(c, rels),
            _ => {}
        }
    }
    p
}

/// A list style (`lstStyle`, `titleStyle`, `defaultTextStyle`...): levels 1-9 (and `defPPr` under them all).
fn read_levels(n: Option<Node>, rels: &HashMap<String, (String, String)>) -> Levels {
    let mut levels = empty_levels();
    let Some(n) = n else { return levels };
    let base = ch(n, "defPPr").map(|d| read_pprops(d, rels));
    for (i, l) in levels.iter_mut().enumerate() {
        if let Some(b) = &base {
            l.over(b);
        }
        if let Some(x) = ch(n, &format!("lvl{}pPr", i + 1)) {
            l.over(&read_pprops(x, rels));
        }
    }
    levels
}

fn levels_over(a: &mut Levels, b: &Levels) {
    for (x, y) in a.iter_mut().zip(b) {
        x.over(y);
    }
}

#[derive(Clone, Debug, Default)]
struct BodyProps {
    insets: [Option<f32>; 4],
    anchor: Option<Anchor>,
    wrap: Option<bool>,
    vert: Option<i32>,
    font_scale: Option<f32>,
    line_cut: Option<f32>,
}

impl BodyProps {
    fn over(&mut self, o: &BodyProps) {
        for i in 0..4 {
            self.insets[i] = o.insets[i].or(self.insets[i]);
        }
        self.anchor = o.anchor.or(self.anchor);
        self.wrap = o.wrap.or(self.wrap);
        self.vert = o.vert.or(self.vert);
        self.font_scale = o.font_scale.or(self.font_scale);
        self.line_cut = o.line_cut.or(self.line_cut);
    }
}

fn read_body_props(n: Option<Node>) -> BodyProps {
    let Some(n) = n else { return BodyProps::default() };
    let auto = ch(n, "normAutofit");
    BodyProps {
        insets: ["lIns", "tIns", "rIns", "bIns"].map(|k| fnum(n, k).map(emu)),
        anchor: attr(n, "anchor").map(|a| match a {
            "ctr" => Anchor::Middle,
            "b" => Anchor::Bottom,
            _ => Anchor::Top,
        }),
        wrap: attr(n, "wrap").map(|w| w != "none"),
        vert: attr(n, "vert").map(|v| match v {
            "vert" | "eaVert" | "wordArtVert" | "mongolianVert" => 90,
            "vert270" | "wordArtVertRtl" => 270,
            _ => 0,
        }),
        font_scale: auto.and_then(|a| fnum(a, "fontScale")).map(|v| v / 100_000.0),
        line_cut: auto.and_then(|a| fnum(a, "lnSpcReduction")).map(|v| v / 100_000.0),
    }
}

// --- Numbering --------------------------------------------------------------------------------------

fn roman(mut n: i32) -> String {
    let mut s = String::new();
    for (v, r) in [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

fn letters(n: i32) -> String {
    let n = (n.max(1) - 1) as u32;
    let c = char::from(b'a' + (n % 26) as u8);
    std::iter::repeat_n(c, (n / 26 + 1) as usize).collect()
}

/// An automatic number in PowerPoint's scheme (`arabicPeriod`, `romanUcParenR`, `alphaLcParenBoth`...).
pub fn auto_number(scheme: &str, n: i32) -> String {
    let core = if scheme.starts_with("roman") {
        roman(n)
    } else if scheme.starts_with("alpha") {
        letters(n)
    } else {
        n.to_string()
    };
    let core = if scheme.contains("Uc") { core.to_uppercase() } else { core };
    if scheme.ends_with("ParenBoth") {
        format!("({core})")
    } else if scheme.ends_with("ParenR") {
        format!("{core})")
    } else if scheme.ends_with("Period") {
        format!("{core}.")
    } else if scheme.ends_with("Minus") {
        format!("- {core} -")
    } else {
        core
    }
}

/// A bullet character in a symbol font, as the Unicode character it looks like.
fn symbol_bullet(c: &str, font: &str) -> Option<String> {
    let f = font.to_ascii_lowercase();
    let ch = c.chars().next()?;
    let ch = if (0xF000..=0xF0FF).contains(&(ch as u32)) { char::from_u32(ch as u32 - 0xF000)? } else { ch };
    let out = if f.starts_with("wingdings") {
        match ch {
            'l' => '●',
            'n' => '■',
            'q' | 'o' => '❑',
            'u' => '◆',
            'v' => '❖',
            '§' => '▪',
            'Ø' | 'à' | 'è' => '➢',
            'ü' => '✓',
            'þ' => '☑',
            'ª' => '•',
            'Ÿ' => '•',
            _ => '•',
        }
    } else if f == "symbol" {
        match ch {
            '·' => '•',
            '-' => '–',
            _ => ch,
        }
    } else {
        return None;
    };
    Some(out.to_string())
}

// --- Geometry ---------------------------------------------------------------------------------------

/// Points on an ellipse arc as cubic Béziers: centre (cx, cy), radii, from `start` sweeping `sweep` degrees
/// (clockwise on screen). The path's pen must already be at the arc's start.
pub(super) fn arc(out: &mut Vec<Cmd>, cx: f32, cy: f32, rx: f32, ry: f32, start: f32, sweep: f32) {
    let n = (sweep.abs() / 90.0).ceil().max(1.0) as usize;
    let step = sweep / n as f32;
    let mut a = start.to_radians();
    for _ in 0..n {
        let b = a + step.to_radians();
        let k = 4.0 / 3.0 * ((b - a) / 4.0).tan();
        let (c0, s0, c1, s1) = (a.cos(), a.sin(), b.cos(), b.sin());
        out.push(Cmd::Cubic(cx + rx * (c0 - k * s0), cy + ry * (s0 + k * c0), cx + rx * (c1 + k * s1), cy + ry * (s1 - k * c1), cx + rx * c1, cy + ry * s1));
        a = b;
    }
}

fn poly(pts: &[(f32, f32)]) -> Vec<Cmd> {
    let mut v: Vec<Cmd> = pts.iter().enumerate().map(|(i, &(x, y))| if i == 0 { Cmd::Move(x, y) } else { Cmd::Line(x, y) }).collect();
    v.push(Cmd::Close);
    v
}

fn shape(cmds: Vec<Cmd>) -> Vec<Path> {
    vec![Path { cmds, fill: true, stroke: true, shade: 0.0 }]
}

fn rounded_rect(w: f32, h: f32, r: [f32; 4]) -> Vec<Cmd> {
    // Corners: top left, top right, bottom right, bottom left.
    let mut v = vec![Cmd::Move(r[0], 0.0), Cmd::Line(w - r[1], 0.0)];
    if r[1] > 0.0 {
        arc(&mut v, w - r[1], r[1], r[1], r[1], -90.0, 90.0);
    }
    v.push(Cmd::Line(w, h - r[2]));
    if r[2] > 0.0 {
        arc(&mut v, w - r[2], h - r[2], r[2], r[2], 0.0, 90.0);
    }
    v.push(Cmd::Line(r[3], h));
    if r[3] > 0.0 {
        arc(&mut v, r[3], h - r[3], r[3], r[3], 90.0, 90.0);
    }
    v.push(Cmd::Line(0.0, r[0]));
    if r[0] > 0.0 {
        arc(&mut v, r[0], r[0], r[0], r[0], 180.0, 90.0);
    }
    v.push(Cmd::Close);
    v
}

fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<Cmd> {
    let mut v = vec![Cmd::Move(cx + rx, cy)];
    arc(&mut v, cx, cy, rx, ry, 0.0, 360.0);
    v.push(Cmd::Close);
    v
}

fn star(w: f32, h: f32, points: usize, inner: f32) -> Vec<Cmd> {
    let (cx, cy) = (w / 2.0, h / 2.0);
    let pts: Vec<(f32, f32)> = (0..points * 2)
        .map(|i| {
            let a = (-90.0 + i as f32 * 180.0 / points as f32).to_radians();
            let k = if i % 2 == 0 { 1.0 } else { inner };
            (cx + cx * k * a.cos(), cy + cy * k * a.sin())
        })
        .collect();
    poly(&pts)
}

/// A preset shape's outline in a w × h box, with its adjust values (`adj`, `adj1`... as 100,000ths): the ones simple
/// enough to work out here (`presets` has the rest). One nobody knows is its box.
pub fn preset(name: &str, w: f32, h: f32, adj: &HashMap<String, f32>) -> Vec<Path> {
    let ss = w.min(h);
    let a = |k: &str, d: f32| adj.get(k).copied().unwrap_or(d) / 100_000.0;
    let line = |cmds| vec![Path { cmds, fill: false, stroke: true, shade: 0.0 }];
    match name {
        "line" | "straightConnector1" => line(vec![Cmd::Move(0.0, 0.0), Cmd::Line(w, h)]),
        "bentConnector2" => line(vec![Cmd::Move(0.0, 0.0), Cmd::Line(w, 0.0), Cmd::Line(w, h)]),
        "bentConnector3" => {
            let x = w * a("adj1", 50_000.0);
            line(vec![Cmd::Move(0.0, 0.0), Cmd::Line(x, 0.0), Cmd::Line(x, h), Cmd::Line(w, h)])
        }
        "curvedConnector2" => line(vec![Cmd::Move(0.0, 0.0), Cmd::Cubic(w / 2.0, 0.0, w, h / 2.0, w, h)]),
        "ellipse" | "flowChartConnector" => shape(ellipse(w / 2.0, h / 2.0, w / 2.0, h / 2.0)),
        "roundRect" | "flowChartAlternateProcess" => {
            let r = (ss * a("adj", 16_667.0)).min(ss / 2.0);
            shape(rounded_rect(w, h, [r; 4]))
        }
        "round1Rect" => {
            let r = (ss * a("adj", 16_667.0)).min(ss / 2.0);
            shape(rounded_rect(w, h, [0.0, r, 0.0, 0.0]))
        }
        "round2SameRect" => {
            let (r1, r2) = ((ss * a("adj1", 16_667.0)).min(ss / 2.0), (ss * a("adj2", 0.0)).min(ss / 2.0));
            shape(rounded_rect(w, h, [r1, r1, r2, r2]))
        }
        "round2DiagRect" => {
            let (r1, r2) = ((ss * a("adj1", 16_667.0)).min(ss / 2.0), (ss * a("adj2", 0.0)).min(ss / 2.0));
            shape(rounded_rect(w, h, [r1, r2, r1, r2]))
        }
        "flowChartTerminator" => shape(rounded_rect(w, h, [ss / 2.0; 4])),
        "snip1Rect" => {
            let s = ss * a("adj", 16_667.0);
            shape(poly(&[(0.0, 0.0), (w - s, 0.0), (w, s), (w, h), (0.0, h)]))
        }
        "snip2SameRect" => {
            let s = ss * a("adj1", 16_667.0);
            shape(poly(&[(s, 0.0), (w - s, 0.0), (w, s), (w, h), (0.0, h), (0.0, s)]))
        }
        "triangle" | "flowChartExtract" => {
            let x = w * a("adj", 50_000.0);
            shape(poly(&[(x, 0.0), (w, h), (0.0, h)]))
        }
        "flowChartMerge" => shape(poly(&[(0.0, 0.0), (w, 0.0), (w / 2.0, h)])),
        "rtTriangle" => shape(poly(&[(0.0, 0.0), (w, h), (0.0, h)])),
        "diamond" | "flowChartDecision" => shape(poly(&[(w / 2.0, 0.0), (w, h / 2.0), (w / 2.0, h), (0.0, h / 2.0)])),
        "parallelogram" | "flowChartInputOutput" => {
            let x = if name == "parallelogram" { (ss * a("adj", 25_000.0)).min(w) } else { w / 5.0 };
            shape(poly(&[(x, 0.0), (w, 0.0), (w - x, h), (0.0, h)]))
        }
        "trapezoid" | "flowChartManualOperation" => {
            let x = if name == "trapezoid" { (ss * a("adj", 25_000.0)).min(w / 2.0) } else { w / 5.0 };
            shape(poly(&[(x, 0.0), (w - x, 0.0), (w, h), (0.0, h)]))
        }
        "homePlate" => {
            let x = (ss * a("adj", 50_000.0)).min(w);
            shape(poly(&[(0.0, 0.0), (w - x, 0.0), (w, h / 2.0), (w - x, h), (0.0, h)]))
        }
        "chevron" => {
            let x = (ss * a("adj", 50_000.0)).min(w);
            shape(poly(&[(0.0, 0.0), (w - x, 0.0), (w, h / 2.0), (w - x, h), (0.0, h), (x, h / 2.0)]))
        }
        "pentagon" => shape(poly(&[(w / 2.0, 0.0), (w, h * 0.382), (w * 0.81, h), (w * 0.19, h), (0.0, h * 0.382)])),
        "hexagon" | "flowChartPreparation" => {
            let x = if name == "hexagon" { (ss * a("adj", 25_000.0)).min(w / 2.0) } else { w / 5.0 };
            shape(poly(&[(x, 0.0), (w - x, 0.0), (w, h / 2.0), (w - x, h), (x, h), (0.0, h / 2.0)]))
        }
        "heptagon" => shape(poly(&(0..7).map(|i| {
            let t = (-90.0 + i as f32 * 360.0 / 7.0).to_radians();
            (w / 2.0 + w / 2.0 * t.cos(), h / 2.0 + h / 2.0 * t.sin())
        }).collect::<Vec<_>>())),
        "octagon" => {
            let s = ss * a("adj", 29_289.0);
            shape(poly(&[(s, 0.0), (w - s, 0.0), (w, s), (w, h - s), (w - s, h), (s, h), (0.0, h - s), (0.0, s)]))
        }
        "decagon" | "dodecagon" => {
            let n = if name == "decagon" { 10 } else { 12 };
            shape(poly(&(0..n).map(|i| {
                let t = (i as f32 * 360.0 / n as f32).to_radians();
                (w / 2.0 + w / 2.0 * t.cos(), h / 2.0 + h / 2.0 * t.sin())
            }).collect::<Vec<_>>()))
        }
        "plus" => {
            let s = ss * a("adj", 25_000.0);
            shape(poly(&[(s, 0.0), (w - s, 0.0), (w - s, s), (w, s), (w, h - s), (w - s, h - s), (w - s, h), (s, h), (s, h - s), (0.0, h - s), (0.0, s), (s, s)]))
        }
        "star4" => shape(star(w, h, 4, a("adj", 12_500.0) * 2.0)),
        "star5" => shape(star(w, h, 5, a("adj", 19_098.0) * 2.0)),
        "star6" => shape(star(w, h, 6, a("adj", 28_868.0) * 2.0)),
        "star7" | "star8" | "star10" | "star12" | "star16" | "star24" | "star32" => {
            let n: usize = name[4..].parse().unwrap_or(8);
            shape(star(w, h, n, a("adj", match n { 7 => 34_601.0, 10 => 42_533.0, _ => 37_500.0 }) * 2.0))
        }
        "rightArrow" | "leftArrow" | "upArrow" | "downArrow" => {
            let horizontal = name == "rightArrow" || name == "leftArrow";
            let (len, thick) = if horizontal { (w, h) } else { (h, w) };
            let shaft = thick * a("adj1", 50_000.0);
            let head = (ss * a("adj2", 50_000.0)).min(len);
            let (t0, t1) = ((thick - shaft) / 2.0, (thick + shaft) / 2.0);
            // Pointing to +len along the first axis.
            let pts = [(0.0, t0), (len - head, t0), (len - head, 0.0), (len, thick / 2.0), (len - head, thick), (len - head, t1), (0.0, t1)];
            let pts: Vec<(f32, f32)> = pts
                .iter()
                .map(|&(u, v)| match name {
                    "rightArrow" => (u, v),
                    "leftArrow" => (w - u, v),
                    "downArrow" => (v, u),
                    _ => (v, h - u),
                })
                .collect();
            shape(poly(&pts))
        }
        "leftRightArrow" => {
            let shaft = h * a("adj1", 50_000.0);
            let head = (ss * a("adj2", 50_000.0)).min(w / 2.0);
            let (t0, t1) = ((h - shaft) / 2.0, (h + shaft) / 2.0);
            shape(poly(&[(0.0, h / 2.0), (head, 0.0), (head, t0), (w - head, t0), (w - head, 0.0), (w, h / 2.0), (w - head, h), (w - head, t1), (head, t1), (head, h)]))
        }
        "donut" => {
            let t = ss * a("adj", 25_000.0);
            let mut v = ellipse(w / 2.0, h / 2.0, w / 2.0, h / 2.0);
            v.extend(ellipse(w / 2.0, h / 2.0, (w / 2.0 - t).max(0.0), (h / 2.0 - t).max(0.0)));
            shape(v)
        }
        "frame" => {
            let t = ss * a("adj1", 12_500.0);
            let mut v = poly(&[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]);
            v.extend(poly(&[(t, t), (t, h - t), (w - t, h - t), (w - t, t)]));
            shape(v)
        }
        "heart" => {
            // Office's own definition.
            let (hc, dx1, dx2, y1) = (w / 2.0, w * 49.0 / 48.0, w * 10.0 / 48.0, -h / 3.0);
            let v = vec![
                Cmd::Move(hc, h / 4.0),
                Cmd::Cubic(hc + dx2, y1, hc + dx1, h / 4.0, hc, h),
                Cmd::Cubic(hc - dx1, h / 4.0, hc - dx2, y1, hc, h / 4.0),
                Cmd::Close,
            ];
            shape(v)
        }
        "flowChartPredefinedProcess" => {
            let mut v = shape(poly(&[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]));
            v.push(Path { cmds: vec![Cmd::Move(w / 8.0, 0.0), Cmd::Line(w / 8.0, h), Cmd::Move(w * 7.0 / 8.0, 0.0), Cmd::Line(w * 7.0 / 8.0, h)], fill: false, stroke: true, shade: 0.0 });
            v
        }
        _ => shape(poly(&[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)])),
    }
}

/// Where a preset shape's text goes (left, top, right, bottom in its box), after Office's shape definitions.
pub fn text_box(name: &str, w: f32, h: f32, adj: &HashMap<String, f32>) -> [f32; 4] {
    let ss = w.min(h);
    let a = |k: &str, d: f32| adj.get(k).copied().unwrap_or(d) / 100_000.0;
    let inset = |x: f32, y: f32| [x, y, w - x, h - y];
    match name {
        "ellipse" | "flowChartConnector" | "donut" => inset(w * 0.1464, h * 0.1464),
        "roundRect" | "flowChartAlternateProcess" => {
            let i = (ss * a("adj", 16_667.0)).min(ss / 2.0) * 0.2929;
            inset(i, i)
        }
        "flowChartTerminator" => inset(ss / 2.0 * 0.2929, ss / 2.0 * 0.2929),
        "triangle" | "flowChartExtract" => {
            let x1 = w * a("adj", 50_000.0) / 2.0;
            [x1, h / 2.0, x1 + w / 2.0, h]
        }
        "rtTriangle" => [w / 12.0, h * 7.0 / 12.0, w * 7.0 / 12.0, h * 11.0 / 12.0],
        "diamond" | "flowChartDecision" => inset(w / 4.0, h / 4.0),
        "parallelogram" | "trapezoid" => inset((ss * a("adj", 25_000.0)).min(w / 2.0) / 2.0, 0.0),
        "hexagon" | "octagon" | "flowChartPreparation" => inset((ss * a("adj", 25_000.0)).min(w / 2.0) / 2.0, h * 0.1),
        "pentagon" => [w * 0.19, h * 0.33, w * 0.81, h],
        "homePlate" => [0.0, 0.0, w - (ss * a("adj", 50_000.0)).min(w) / 2.0, h],
        "chevron" => {
            let x = (ss * a("adj", 50_000.0)).min(w);
            [x, 0.0, w - x, h]
        }
        "star4" => inset(w * 0.3, h * 0.3),
        "star5" => [w * 0.31, h * 0.38, w * 0.69, h * 0.73],
        "star6" | "star7" | "star8" | "star10" | "star12" | "star16" | "star24" | "star32" => inset(w * 0.2, h * 0.2),
        "heart" => [w * 0.2, h * 0.17, w * 0.8, h * 0.72],
        "plus" => {
            let s = ss * a("adj", 25_000.0);
            [0.0, s, w, h - s]
        }
        "rightArrow" | "leftArrow" => {
            let shaft = h * a("adj1", 50_000.0);
            let head = (ss * a("adj2", 50_000.0)).min(w);
            let (t, b) = ((h - shaft) / 2.0, (h + shaft) / 2.0);
            let cut = head * t / (h / 2.0).max(1e-3);
            if name == "rightArrow" { [0.0, t, w - cut, b] } else { [cut, t, w, b] }
        }
        "upArrow" | "downArrow" => {
            let shaft = w * a("adj1", 50_000.0);
            [(w - shaft) / 2.0, 0.0, (w + shaft) / 2.0, h]
        }
        "frame" => {
            let t = ss * a("adj1", 12_500.0);
            inset(t, t)
        }
        _ => [0.0, 0.0, w, h],
    }
}

/// A custom shape's paths (`custGeom`), scaled from each path's own w × h to the shape's box, and its text's box. Its points
/// are numbers or its guides' names.
fn custom(geom: Node, w: f32, h: f32) -> (Vec<Path>, [f32; 4]) {
    const EMU: f64 = 9525.0;
    let mut g = Guides::new(w as f64 * EMU, h as f64 * EMU);
    for list in ["avLst", "gdLst"] {
        for gd in ch(geom, list).into_iter().flat_map(kids) {
            if let (Some(name), Some(f)) = (attr(gd, "name"), attr(gd, "fmla")) {
                let v = g.formula(f);
                g.set(name, v);
            }
        }
    }
    let of = |n: Node, name: &str| attr(n, name).map_or(0.0, |v| g.get(v));
    let mut out = Vec::new();
    for p in ch(geom, "pathLst").into_iter().flat_map(kids).filter(|p| p.tag_name().name() == "path") {
        let (pw, ph) = (of(p, "w"), of(p, "h"));
        let mut pen = Pen::new(if pw > 0.0 { w as f64 / pw } else { 1.0 / EMU }, if ph > 0.0 { h as f64 / ph } else { 1.0 / EMU });
        for c in kids(p) {
            let pts: Vec<(f64, f64)> = kids(c).filter(|k| k.tag_name().name() == "pt").map(|n| (of(n, "x"), of(n, "y"))).collect();
            match (c.tag_name().name(), pts.as_slice()) {
                ("moveTo", [a, ..]) => pen.go(*a),
                ("lnTo", [a, ..]) => pen.line(*a),
                ("cubicBezTo", [a, b, c, ..]) => pen.cubic(*a, *b, *c),
                ("quadBezTo", [a, b, ..]) => pen.quad(*a, *b),
                ("arcTo", _) => pen.arc(of(c, "wR"), of(c, "hR"), of(c, "stAng"), of(c, "swAng")),
                ("close", _) => pen.close(),
                _ => {}
            }
        }
        if !pen.cmds.is_empty() {
            let shade = match attr(p, "fill") {
                Some("lighten") => 0.4,
                Some("lightenLess") => 0.2,
                Some("darken") => -0.4,
                Some("darkenLess") => -0.2,
                _ => 0.0,
            };
            out.push(Path { cmds: pen.cmds, fill: attr(p, "fill") != Some("none"), stroke: flag(p, "stroke").unwrap_or(true), shade });
        }
    }
    let text = ch(geom, "rect").map(|r| ["l", "t", "r", "b"].map(|k| (of(r, k) / EMU) as f32)).filter(|t| t[2] > t[0] && t[3] > t[1]);
    (out, text.unwrap_or([0.0, 0.0, w, h]))
}

fn geometry(sppr: Option<Node>, w: f32, h: f32) -> Option<Vec<Path>> {
    geometry_and_box(sppr, w, h).map(|g| g.0)
}

fn geometry_and_box(sppr: Option<Node>, w: f32, h: f32) -> Option<(Vec<Path>, [f32; 4])> {
    let sppr = sppr?;
    if let Some(g) = ch(sppr, "prstGeom") {
        let adj = ch(g, "avLst")
            .map(|l| {
                kids(l)
                    .filter_map(|gd| {
                        let f = attr(gd, "fmla")?;
                        Some((attr(gd, "name")?.to_string(), f.strip_prefix("val ")?.trim().parse::<f32>().ok()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let name = attr(g, "prst").unwrap_or("rect");
        return Some(presets::outline(name, w, h, &adj).unwrap_or_else(|| (preset(name, w, h, &adj), text_box(name, w, h, &adj))));
    }
    ch(sppr, "custGeom").map(|g| custom(g, w, h))
}

fn read_xf(n: Option<Node>) -> Option<Xf> {
    let n = n?;
    let off = ch(n, "off")?;
    let ext = ch(n, "ext")?;
    Some(Xf {
        x: emu(fnum(off, "x").unwrap_or(0.0)),
        y: emu(fnum(off, "y").unwrap_or(0.0)),
        w: emu(fnum(ext, "cx").unwrap_or(0.0)),
        h: emu(fnum(ext, "cy").unwrap_or(0.0)),
        rot: fnum(n, "rot").unwrap_or(0.0) / 60_000.0,
        flip_h: flag(n, "flipH").unwrap_or(false),
        flip_v: flag(n, "flipV").unwrap_or(false),
    })
}

// --- Reading slides ---------------------------------------------------------------------------------

/// A group's mapping of its children's coordinates onto its parent's.
#[derive(Clone, Copy)]
struct Group {
    ch: (f32, f32, f32, f32),
    to: Xf,
}

impl Group {
    fn scale(&self) -> (f32, f32) {
        (if self.ch.2 > 0.0 { self.to.w / self.ch.2 } else { 1.0 }, if self.ch.3 > 0.0 { self.to.h / self.ch.3 } else { 1.0 })
    }

    /// A child's box in the parent's coordinates.
    fn place(&self, xf: Xf) -> Xf {
        let (sx, sy) = self.scale();
        let (w, h) = (xf.w * sx, xf.h * sy);
        let mut c = (self.to.x + (xf.x + xf.w / 2.0 - self.ch.0) * sx, self.to.y + (xf.y + xf.h / 2.0 - self.ch.1) * sy);
        let gc = (self.to.x + self.to.w / 2.0, self.to.y + self.to.h / 2.0);
        if self.to.flip_h {
            c.0 = 2.0 * gc.0 - c.0;
        }
        if self.to.flip_v {
            c.1 = 2.0 * gc.1 - c.1;
        }
        let r = self.to.rot.to_radians();
        let (dx, dy) = (c.0 - gc.0, c.1 - gc.1);
        c = (gc.0 + dx * r.cos() - dy * r.sin(), gc.1 + dx * r.sin() + dy * r.cos());
        let mirrored = self.to.flip_h != self.to.flip_v;
        Xf {
            x: c.0 - w / 2.0,
            y: c.1 - h / 2.0,
            w,
            h,
            rot: if mirrored { -xf.rot } else { xf.rot } + self.to.rot,
            flip_h: xf.flip_h != self.to.flip_h,
            flip_v: xf.flip_v != self.to.flip_v,
        }
    }
}

/// A placeholder on a layout or master, by what it's matched with.
struct Ph<'a, 'i> {
    kind: String,
    idx: Option<u32>,
    node: Node<'a, 'i>,
}

fn ph_of(sp: Node) -> Option<(String, Option<u32>)> {
    let nv = kids(sp).find(|c| c.tag_name().name().starts_with("nv"))?;
    let ph = path(nv, &["nvPr", "ph"])?;
    Some((attr(ph, "type").unwrap_or("body").to_string(), attr(ph, "idx").and_then(|i| i.parse().ok())))
}

fn placeholders<'a, 'i>(tree: Option<Node<'a, 'i>>) -> Vec<Ph<'a, 'i>> {
    let Some(tree) = tree else { return Vec::new() };
    tree.descendants()
        .filter(|n| n.is_element() && matches!(n.tag_name().name(), "sp" | "pic" | "graphicFrame"))
        .filter_map(|n| ph_of(n).map(|(kind, idx)| Ph { kind, idx, node: n }))
        .collect()
}

/// What a master's placeholder of this type is called.
fn master_kind(kind: &str) -> &str {
    match kind {
        "ctrTitle" | "title" => "title",
        "dt" | "ftr" | "sldNum" | "hdr" => kind,
        _ => "body",
    }
}

fn find_layout_ph<'p, 'a, 'i>(list: &'p [Ph<'a, 'i>], kind: &str, idx: Option<u32>) -> Option<&'p Ph<'a, 'i>> {
    let title = |k: &str| matches!(k, "title" | "ctrTitle");
    if let Some(i) = idx.filter(|_| !title(kind)) {
        if let Some(p) = list.iter().find(|p| p.idx == Some(i)) {
            return Some(p);
        }
    }
    list.iter().find(|p| p.kind == kind || (title(kind) && title(&p.kind))).or_else(|| {
        // An object placeholder fits a body one and the other way round.
        matches!(kind, "body" | "obj").then(|| list.iter().find(|p| matches!(p.kind.as_str(), "body" | "obj"))).flatten()
    })
}

fn find_master_ph<'p, 'a, 'i>(list: &'p [Ph<'a, 'i>], kind: &str) -> Option<&'p Ph<'a, 'i>> {
    let k = master_kind(kind);
    list.iter().find(|p| master_kind(&p.kind) == k)
}

#[derive(Clone, Copy, PartialEq)]
enum Category {
    Title,
    Body,
    Other,
    /// Not a placeholder: the presentation's default text style.
    Plain,
}

struct Ctx<'t> {
    theme: &'t Theme,
    map: HashMap<String, String>,
    slide_no: usize,
}

impl Ctx<'_> {
    fn color(&self, c: &ColorSpec, ph: Option<Color>) -> Color {
        let base = match &c.base {
            Base::Rgb(v) => *v,
            Base::Ph => {
                let ph = ph.unwrap_or(Color::BLACK);
                let mut out = apply(ph.rgb, &c.mods);
                out.a *= ph.a;
                return out;
            }
            Base::Scheme(name) => {
                let mapped = self.map.get(name).map(String::as_str).unwrap_or(match name.as_str() {
                    "bg1" => "lt1",
                    "tx1" => "dk1",
                    "bg2" => "lt2",
                    "tx2" => "dk2",
                    n => n,
                });
                self.theme.colors.get(mapped).copied().unwrap_or(if mapped.starts_with("lt") { 0xFFFFFF } else { 0 })
            }
        };
        apply(base, &c.mods)
    }

    fn fill(&self, f: &FillSpec, ph: Option<Color>, group: &Fill) -> Fill {
        match f {
            FillSpec::None => Fill::None,
            FillSpec::Solid(c) => Fill::Solid(self.color(c, ph)),
            FillSpec::Grad { stops, angle, path } => Fill::Grad { stops: stops.iter().map(|(p, c)| (*p, self.color(c, ph))).collect(), angle: *angle, path: *path },
            FillSpec::Picture { part, crop } => Fill::Picture { part: part.clone(), crop: *crop },
            FillSpec::Group => group.clone(),
        }
    }

    fn line(&self, l: &LineSpec, ph: Option<Color>) -> Option<Line> {
        let color = match l.fill.as_ref()? {
            FillSpec::None | FillSpec::Picture { .. } | FillSpec::Group => return None,
            FillSpec::Solid(c) => self.color(c, ph),
            FillSpec::Grad { stops, .. } => self.color(&stops[0].1, ph),
        };
        if color.a <= 0.0 {
            return None;
        }
        Some(Line { color, width: l.width.unwrap_or(1.0).max(0.0), dash: l.dash.unwrap_or_default(), head: l.head.unwrap_or_default(), tail: l.tail.unwrap_or_default() })
    }

    fn font(&self, f: &str) -> String {
        match f {
            "+mj-lt" | "+mj-ea" | "+mj-cs" => self.theme.major.clone(),
            "+mn-lt" | "+mn-ea" | "+mn-cs" => self.theme.minor.clone(),
            f => f.to_string(),
        }
    }
}

/// The text styles a slide's shapes start from.
struct Styles {
    title: Levels,
    body: Levels,
    other: Levels,
    plain: Levels,
}

/// One part's shapes (master, layout or slide) being read.
struct Part<'p, 'a, 'i> {
    rels: &'p HashMap<String, (String, String)>,
    /// The layout's and the master's own: a placeholder's picture there is an id in these.
    layout_rels: &'p HashMap<String, (String, String)>,
    master_rels: &'p HashMap<String, (String, String)>,
    layout_ph: &'p [Ph<'a, 'i>],
    master_ph: &'p [Ph<'a, 'i>],
    /// Placeholders on this part are drawn (only a slide's are).
    draw_ph: bool,
    /// Chart parts' XML by relationship id.
    charts: &'p HashMap<String, std::rc::Rc<String>>,
}

struct Reader<'r, 't> {
    ctx: &'r Ctx<'t>,
    styles: &'r Styles,
    table_styles: &'r HashMap<String, TableStyle>,
    media: &'r mut Vec<String>,
    out: Vec<Shape>,
}

/// The theme style a `p:style` reference (`lnRef`, `fillRef`, `fontRef`) picks, and its colour.
fn style_ref<'a, 'i>(sp: Node<'a, 'i>, name: &str) -> Option<(Node<'a, 'i>, u32)> {
    let r = path(sp, &["style", name])?;
    Some((r, fnum(r, "idx").map_or(0, |v| v as u32)))
}

impl Reader<'_, '_> {
    fn tree(&mut self, tree: Node, part: &Part, groups: &mut Vec<Group>, group_fill: &Fill, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for c in kids(tree) {
            if self.out.len() >= MAX_SHAPES {
                return;
            }
            let c = if c.tag_name().name() == "AlternateContent" {
                match alternate(c).and_then(|a| kids(a).next()) {
                    Some(n) => n,
                    None => continue,
                }
            } else {
                c
            };
            if kids(c).find(|n| n.tag_name().name().starts_with("nv")).and_then(|n| ch(n, "cNvPr")).and_then(|n| flag(n, "hidden")) == Some(true) {
                continue;
            }
            match c.tag_name().name() {
                "sp" | "cxnSp" => self.shape(c, part, groups, group_fill),
                "pic" => self.picture(c, part, groups),
                "graphicFrame" => self.frame(c, part, groups),
                "grpSp" => {
                    let gp = ch(c, "grpSpPr");
                    let x = gp.and_then(|g| ch(g, "xfrm"));
                    let Some(to) = read_xf(x) else {
                        self.tree(c, part, groups, group_fill, depth + 1);
                        continue;
                    };
                    let x = x.unwrap();
                    let (co, ce) = (ch(x, "chOff"), ch(x, "chExt"));
                    let chb = (
                        co.and_then(|o| fnum(o, "x")).map_or(to.x, emu),
                        co.and_then(|o| fnum(o, "y")).map_or(to.y, emu),
                        ce.and_then(|e| fnum(e, "cx")).map_or(to.w, emu),
                        ce.and_then(|e| fnum(e, "cy")).map_or(to.h, emu),
                    );
                    let fill = gp.and_then(|g| fill_spec(g, part.rels)).map(|f| self.ctx.fill(&f, None, group_fill)).unwrap_or_else(|| group_fill.clone());
                    groups.push(Group { ch: chb, to });
                    self.tree(c, part, groups, &fill, depth + 1);
                    groups.pop();
                }
                _ => {}
            }
        }
    }

    fn placed(&self, xf: Xf, groups: &[Group]) -> Xf {
        groups.iter().rev().fold(xf, |xf, g| g.place(xf))
    }

    /// The layout's and master's placeholders this shape matches.
    fn matched<'p, 'a, 'i>(&self, n: Node, part: &'p Part<'p, 'a, 'i>) -> (Option<(String, Option<u32>)>, Option<Node<'a, 'i>>, Option<Node<'a, 'i>>) {
        let Some((kind, idx)) = ph_of(n) else { return (None, None, None) };
        let l = find_layout_ph(part.layout_ph, &kind, idx).map(|p| p.node);
        let lkind = l.and_then(ph_of).map(|(k, _)| k).unwrap_or_else(|| kind.clone());
        let m = find_master_ph(part.master_ph, &lkind).map(|p| p.node);
        (Some((kind, idx)), l, m)
    }

    fn shape(&mut self, sp: Node, part: &Part, groups: &[Group], group_fill: &Fill) {
        let (ph, lph, mph) = self.matched(sp, part);
        if ph.is_some() && !part.draw_ph {
            return;
        }
        let sppr = ch(sp, "spPr");
        // The placeholders' own properties, the layout's first, each with its part's relationships.
        let inherited: Vec<_> = [(lph, part.layout_rels), (mph, part.master_rels)].into_iter().filter_map(|(n, rels)| Some((ch(n?, "spPr")?, rels))).collect();
        let xf = read_xf(sppr.and_then(|s| ch(s, "xfrm"))).or_else(|| inherited.iter().find_map(|(s, _)| read_xf(ch(*s, "xfrm"))));
        let Some(xf) = xf else { return };
        let xf = self.placed(xf, groups);
        let (paths, text_box) = geometry_and_box(sppr, xf.w, xf.h)
            .or_else(|| inherited.iter().find_map(|(s, _)| geometry_and_box(Some(*s), xf.w, xf.h)))
            .unwrap_or_else(|| (preset("rect", xf.w, xf.h, &HashMap::new()), [0.0, 0.0, xf.w, xf.h]));
        // Fill: the shape's, a placeholder's, then its style's.
        let fill_ref = style_ref(sp, "fillRef");
        let ref_color = |r: Option<(Node, u32)>| r.and_then(|(n, _)| color_spec(n)).map(|c| self.ctx.color(&c, None));
        let fill = sppr
            .and_then(|s| fill_spec(s, part.rels))
            .or_else(|| inherited.iter().find_map(|(s, rels)| fill_spec(*s, rels)))
            .map(|f| self.ctx.fill(&f, ref_color(fill_ref), group_fill))
            .or_else(|| {
                let (_, idx) = fill_ref?;
                let theme = self.ctx.theme;
                let f = match idx {
                    0 => return Some(Fill::None),
                    1..=999 => theme.fills.get(idx as usize - 1),
                    _ => theme.bg_fills.get(idx as usize - 1001),
                }?;
                Some(self.ctx.fill(f, ref_color(fill_ref), group_fill))
            })
            .unwrap_or(Fill::None);
        // Line: the style's, under a placeholder's, under the shape's (each says only some of it).
        let ln_ref = style_ref(sp, "lnRef");
        let mut spec = LineSpec::default();
        if let Some((_, idx)) = ln_ref.filter(|r| r.1 > 0) {
            if let Some(l) = self.ctx.theme.lines.get(idx as usize - 1) {
                spec.over(l);
            }
        }
        for (s, rels) in inherited.iter().rev() {
            if let Some(ln) = ch(*s, "ln") {
                spec.over(&line_spec(ln, rels));
            }
        }
        if let Some(ln) = sppr.and_then(|s| ch(s, "ln")) {
            spec.over(&line_spec(ln, part.rels));
        }
        let line = self.ctx.line(&spec, ref_color(ln_ref));
        let text = self.text(sp, part, ph.as_ref().map(|p| p.0.as_str()), lph, mph);
        self.out.push(Shape { xf, kind: Kind::Shape { paths, fill, line }, text, text_box });
    }

    fn picture(&mut self, pic: Node, part: &Part, groups: &[Group]) {
        let (ph, lph, mph) = self.matched(pic, part);
        if ph.is_some() && !part.draw_ph {
            return;
        }
        let sppr = ch(pic, "spPr");
        let xf = read_xf(sppr.and_then(|s| ch(s, "xfrm"))).or_else(|| [lph, mph].iter().flatten().find_map(|n| read_xf(ch(*n, "spPr").and_then(|s| ch(s, "xfrm")))));
        let Some(xf) = xf else { return };
        let xf = self.placed(xf, groups);
        let blip = ch(pic, "blipFill");
        let part_name = blip.and_then(|b| ch(b, "blip")).and_then(|b| attr(b, "embed")).and_then(|id| part.rels.get(id)).map(|(_, t)| t.clone());
        if let Some(p) = &part_name {
            self.media.push(p.clone());
        }
        let crop = blip.map(crop_of).unwrap_or([0.0; 4]);
        // Cut to its outline unless that's its box.
        let plain = sppr.and_then(|s| ch(s, "prstGeom")).is_none_or(|g| attr(g, "prst").is_none_or(|p| p == "rect"));
        let clip = if plain { Vec::new() } else { geometry(sppr, xf.w, xf.h).unwrap_or_default() };
        let mut spec = LineSpec::default();
        if let Some(ln) = sppr.and_then(|s| ch(s, "ln")) {
            spec.over(&line_spec(ln, part.rels));
        }
        let line = self.ctx.line(&spec, None);
        self.out.push(Shape { xf, kind: Kind::Picture { part: part_name, crop, clip, line }, text: None, text_box: [0.0, 0.0, xf.w, xf.h] });
    }

    fn frame(&mut self, f: Node, part: &Part, groups: &[Group]) {
        let (ph, _, _) = self.matched(f, part);
        if ph.is_some() && !part.draw_ph {
            return;
        }
        let Some(xf) = read_xf(ch(f, "xfrm")) else { return };
        let xf = self.placed(xf, groups);
        let Some(data) = path(f, &["graphic", "graphicData"]) else { return };
        if let Some(tbl) = ch(data, "tbl") {
            if let Some(t) = self.table(tbl, part) {
                self.out.push(Shape { xf, kind: Kind::Table(t), text: None, text_box: [0.0, 0.0, xf.w, xf.h] });
            }
            return;
        }
        if let Some(c) = ch(data, "chart") {
            let id = c.attributes().find(|a| a.name() == "id").map(|a| a.value());
            if let Some(chart) = id.and_then(|id| part.charts.get(id)).and_then(|x| read_chart(x, self.ctx)) {
                self.out.push(Shape { xf, kind: Kind::Chart(Box::new(chart)), text: None, text_box: [0.0, 0.0, xf.w, xf.h] });
                return;
            }
        }
        // An embedded object or chart with a picture of itself: draw the picture.
        let pic = data.descendants().find(|n| n.is_element() && n.tag_name().name() == "pic");
        if let Some(p) = pic {
            let before = self.out.len();
            self.picture(p, part, &[]);
            if let Some(s) = self.out.get_mut(before) {
                s.xf = xf;
                if let Kind::Picture { clip, .. } = &mut s.kind {
                    clip.clear();
                }
            }
        }
    }

    fn text(&mut self, sp: Node, part: &Part, ph: Option<&str>, lph: Option<Node>, mph: Option<Node>) -> Option<Body> {
        let tx = ch(sp, "txBody");
        let category = match ph {
            None => Category::Plain,
            Some("title" | "ctrTitle") => Category::Title,
            Some("dt" | "ftr" | "sldNum" | "hdr") => Category::Other,
            Some(_) => Category::Body,
        };
        let mut levels = match category {
            Category::Title => self.styles.title.clone(),
            Category::Body => self.styles.body.clone(),
            Category::Other => self.styles.other.clone(),
            Category::Plain => self.styles.plain.clone(),
        };
        // A shape style's font colour and face (fontRef), under everything the text says.
        if let Some((r, _)) = style_ref(sp, "fontRef") {
            let mut base = PProps::default();
            if let Some(c) = color_spec(r) {
                base.run.color = Some(FillSpec::Solid(c));
            }
            match attr(r, "idx") {
                Some("major") => base.run.font = Some("+mj-lt".into()),
                Some("minor") => base.run.font = Some("+mn-lt".into()),
                _ => {}
            }
            for l in levels.iter_mut() {
                l.over(&base);
            }
        }
        let mut bp = BodyProps::default();
        for (n, rels) in [(mph, part.master_rels), (lph, part.layout_rels)] {
            if let Some(t) = n.and_then(|n| ch(n, "txBody")) {
                bp.over(&read_body_props(ch(t, "bodyPr")));
                levels_over(&mut levels, &read_levels(ch(t, "lstStyle"), rels));
            }
        }
        let tx = tx?;
        bp.over(&read_body_props(ch(tx, "bodyPr")));
        levels_over(&mut levels, &read_levels(ch(tx, "lstStyle"), part.rels));
        let body = self.paras(tx, &levels, &bp, part.rels);
        if body.paras.iter().all(|p| p.runs.iter().all(|r| r.text.trim().is_empty())) {
            return None;
        }
        Some(body)
    }

    fn paras(&mut self, tx: Node, levels: &Levels, bp: &BodyProps, rels: &HashMap<String, (String, String)>) -> Body {
        let scale = bp.font_scale.unwrap_or(1.0).clamp(0.05, 1.0);
        let cut = bp.line_cut.unwrap_or(0.0).clamp(0.0, 0.9);
        let mut paras = Vec::new();
        let mut counters = [0i32; 9];
        for p in kids(tx).filter(|c| c.tag_name().name() == "p") {
            let ppr = ch(p, "pPr");
            let lvl = ppr.and_then(|n| fnum(n, "lvl")).map_or(0, |v| (v as usize).min(8));
            let mut pp = levels[lvl].clone();
            if let Some(n) = ppr {
                pp.over(&read_pprops(n, rels));
            }
            let mut runs = Vec::new();
            for r in kids(p) {
                let name = r.tag_name().name();
                if !matches!(name, "r" | "fld" | "br") {
                    continue;
                }
                let mut rp = pp.run.clone();
                if let Some(n) = ch(r, "rPr") {
                    rp.over(&read_rprops(n, rels));
                }
                let text = match name {
                    "br" => "\u{2028}".to_string(),
                    "fld" if attr(r, "type") == Some("slidenum") => self.ctx.slide_no.to_string(),
                    _ => ch(r, "t").and_then(|t| t.text()).unwrap_or("").to_string(),
                };
                runs.push(self.run(text, &rp, scale));
            }
            let mut end_props = pp.run.clone();
            if let Some(n) = ch(p, "endParaRPr") {
                end_props.over(&read_rprops(n, rels));
            }
            let end = self.run(String::new(), &end_props, scale);
            let has_text = runs.iter().any(|r| !r.text.is_empty());
            let first = runs.first().unwrap_or(&end).clone();
            let bullet = match (&pp.bullet, has_text) {
                (BuKind::Char(c), true) => {
                    counters[lvl] = 0;
                    let font = match &pp.bu_font {
                        Some(Some(f)) => self.ctx.font(f),
                        _ => first.font.clone(),
                    };
                    Some(match symbol_bullet(c, &font) {
                        Some(t) => (t, "Segoe UI Symbol".to_string()),
                        None => (c.clone(), font),
                    })
                }
                (BuKind::Auto(scheme, start), true) => {
                    counters[lvl] = if counters[lvl] == 0 { *start } else { counters[lvl] + 1 };
                    Some((auto_number(scheme, counters[lvl]), first.font.clone()))
                }
                _ => {
                    if has_text {
                        counters[lvl] = 0;
                    }
                    None
                }
            };
            for c in counters.iter_mut().skip(lvl + 1) {
                *c = 0;
            }
            let bullet = bullet.map(|(text, font)| Bullet {
                text,
                font,
                color: match &pp.bu_color {
                    Some(Some(c)) => self.ctx.color(c, None),
                    _ => first.color,
                },
                size: match pp.bu_size {
                    Some(Some(Spacing::Pct(k))) => first.size * k,
                    Some(Some(Spacing::Pts(v))) => v * scale,
                    _ => first.size,
                },
            });
            let line = match pp.line.unwrap_or(Spacing::Pct(1.0)) {
                Spacing::Pct(k) => Spacing::Pct((k - cut).max(0.1)),
                Spacing::Pts(v) => Spacing::Pts(v * (1.0 - cut)),
            };
            paras.push(Para {
                align: pp.align.unwrap_or_default(),
                mar_l: pp.mar_l.unwrap_or(0.0),
                indent: pp.indent.unwrap_or(0.0),
                tabs: pp.tabs.clone().unwrap_or_default(),
                default_tab: pp.default_tab.unwrap_or(emu(914400.0)),
                bullet,
                line,
                before: pp.before.unwrap_or(Spacing::Pts(0.0)),
                after: pp.after.unwrap_or(Spacing::Pts(0.0)),
                runs,
                end,
            });
        }
        let d = [91440.0, 45720.0, 91440.0, 45720.0].map(emu);
        Body {
            insets: [0, 1, 2, 3].map(|i| bp.insets[i].unwrap_or(d[i])),
            anchor: bp.anchor.unwrap_or_default(),
            wrap: bp.wrap.unwrap_or(true),
            vert: bp.vert.unwrap_or(0),
            paras,
        }
    }

    fn run(&self, text: String, rp: &RProps, scale: f32) -> Run {
        let mut color = match &rp.color {
            Some(f) => match self.ctx.fill(f, None, &Fill::None) {
                Fill::Solid(c) => c,
                Fill::Grad { stops, .. } => stops[0].1,
                Fill::None => Color { rgb: 0, a: 0.0 },
                Fill::Picture { .. } => Color::BLACK,
            },
            None => self.ctx.color(&ColorSpec { base: Base::Scheme("tx1".into()), mods: Vec::new() }, None),
        };
        let mut underline = rp.underline.unwrap_or(false);
        if rp.link {
            color = self.ctx.color(&ColorSpec { base: Base::Scheme("hlink".into()), mods: Vec::new() }, None);
            underline = true;
        }
        let mut size = rp.size.unwrap_or(18.0) * scale;
        let raise = rp.baseline.unwrap_or(0.0) * size;
        if raise != 0.0 {
            size *= 2.0 / 3.0;
        }
        let text = if rp.caps.unwrap_or(false) { text.to_uppercase() } else { text };
        Run {
            text,
            font: self.ctx.font(rp.font.as_deref().unwrap_or("+mn-lt")),
            size: size.max(1.0),
            bold: rp.bold.unwrap_or(false),
            italic: rp.italic.unwrap_or(false),
            underline,
            strike: rp.strike.unwrap_or(false),
            color,
            highlight: rp.highlight.as_ref().map(|h| self.ctx.color(h, None)),
            spacing: rp.spacing.unwrap_or(0.0),
            raise,
        }
    }
}

// --- Tables -----------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct CellStyle {
    fill: Option<FillSpec>,
    text: Option<ColorSpec>,
    bold: Option<bool>,
    /// left, right, top, bottom, insideH, insideV.
    borders: [Option<LineSpec>; 6],
}

#[derive(Clone, Debug, Default)]
struct TableStyle {
    parts: HashMap<String, CellStyle>,
}

fn read_cell_style(n: Node, theme: &Theme) -> CellStyle {
    let mut s = CellStyle::default();
    let empty = HashMap::new();
    if let Some(tx) = ch(n, "tcTxStyle") {
        s.text = color_spec(tx).or_else(|| ch(tx, "fontRef").and_then(color_spec));
        s.bold = attr(tx, "b").map(|b| b == "on");
    }
    if let Some(tc) = ch(n, "tcStyle") {
        if let Some(f) = ch(tc, "fill") {
            s.fill = fill_spec(f, &empty);
        }
        if let Some(fr) = ch(tc, "fillRef") {
            let idx = fnum(fr, "idx").unwrap_or(0.0) as usize;
            s.fill = match (idx, color_spec(fr)) {
                (0, _) => Some(FillSpec::None),
                (_, Some(c)) => Some(FillSpec::Solid(c)),
                _ => theme.fills.get(idx - 1).cloned(),
            };
        }
        if let Some(b) = ch(tc, "tcBdr") {
            for (i, side) in ["left", "right", "top", "bottom", "insideH", "insideV"].iter().enumerate() {
                let Some(e) = ch(b, side) else { continue };
                if let Some(ln) = ch(e, "ln") {
                    s.borders[i] = Some(line_spec(ln, &empty));
                } else if let Some(r) = ch(e, "lnRef") {
                    let idx = fnum(r, "idx").unwrap_or(0.0) as usize;
                    let mut l = theme.lines.get(idx.max(1) - 1).cloned().unwrap_or_default();
                    if let Some(c) = color_spec(r) {
                        l.fill = Some(FillSpec::Solid(c));
                    }
                    s.borders[i] = Some(l);
                }
            }
        }
    }
    s
}

fn read_table_styles(s: &str, theme: &Theme) -> HashMap<String, TableStyle> {
    let mut out = HashMap::new();
    let Some(x) = parse(s) else { return out };
    for st in kids(x.root_element()).filter(|n| n.tag_name().name() == "tblStyle") {
        let Some(id) = attr(st, "styleId") else { continue };
        let parts = kids(st).map(|p| (p.tag_name().name().to_string(), read_cell_style(p, theme))).collect();
        out.insert(id.to_string(), TableStyle { parts });
    }
    out
}

/// Office's default table style (Medium Style 2, Accent 1), for decks that name it without defining it.
fn medium_style_2(accent: &str) -> TableStyle {
    let c = |base: &str, mods: &[(&str, f32)]| ColorSpec { base: Base::Scheme(base.into()), mods: mods.iter().map(|(k, v)| (k.to_string(), *v)).collect() };
    let white = |w: f32| LineSpec { fill: Some(FillSpec::Solid(c("lt1", &[]))), width: Some(w), ..Default::default() };
    let mut parts = HashMap::new();
    parts.insert(
        "wholeTbl".into(),
        CellStyle {
            fill: Some(FillSpec::Solid(c(accent, &[("tint", 0.2)]))),
            text: Some(c("dk1", &[])),
            bold: None,
            borders: [Some(white(1.0)), Some(white(1.0)), Some(white(1.0)), Some(white(1.0)), Some(white(1.0)), Some(white(1.0))],
        },
    );
    parts.insert("band1H".into(), CellStyle { fill: Some(FillSpec::Solid(c(accent, &[("tint", 0.4)]))), ..Default::default() });
    parts.insert("band1V".into(), CellStyle { fill: Some(FillSpec::Solid(c(accent, &[("tint", 0.4)]))), ..Default::default() });
    let strong = CellStyle { fill: Some(FillSpec::Solid(c(accent, &[]))), text: Some(c("lt1", &[])), bold: Some(true), ..Default::default() };
    for k in ["lastCol", "firstCol"] {
        parts.insert(k.into(), strong.clone());
    }
    let mut last = strong.clone();
    last.borders[2] = Some(white(4.0));
    parts.insert("lastRow".into(), last);
    let mut first = strong;
    first.borders[3] = Some(white(4.0));
    parts.insert("firstRow".into(), first);
    TableStyle { parts }
}

impl Reader<'_, '_> {
    fn table(&mut self, tbl: Node, part: &Part) -> Option<Table> {
        let pr = ch(tbl, "tblPr");
        let on = |k: &str| pr.and_then(|p| flag(p, k)).unwrap_or(false);
        let (first_row, last_row, first_col, last_col, band_row, band_col) = (on("firstRow"), on("lastRow"), on("firstCol"), on("lastCol"), on("bandRow"), on("bandCol"));
        let style_id = pr.and_then(|p| ch(p, "tableStyleId")).and_then(|n| n.text()).map(|s| s.trim().to_string());
        let builtin;
        let style = match style_id.as_deref() {
            None => None,
            Some(id) => match self.table_styles.get(id) {
                Some(s) => Some(s),
                None => {
                    builtin = medium_style_2("accent1");
                    Some(&builtin)
                }
            },
        };
        let cols: Vec<f32> = ch(tbl, "tblGrid").map(|g| kids(g).map(|c| emu(fnum(c, "w").unwrap_or(0.0))).collect()).unwrap_or_default();
        let trs: Vec<Node> = kids(tbl).filter(|n| n.tag_name().name() == "tr").collect();
        let (nr, nc) = (trs.len(), cols.len());
        if nr == 0 || nc == 0 {
            return None;
        }
        let mut rows = Vec::new();
        for (ri, tr) in trs.iter().enumerate() {
            let h = emu(fnum(*tr, "h").unwrap_or(0.0));
            let mut cells = Vec::new();
            for (ci, tc) in kids(*tr).filter(|n| n.tag_name().name() == "tc").enumerate().take(nc) {
                // The style's parts that apply here, weakest first.
                let mut cs = CellStyle::default();
                let mut names = vec!["wholeTbl"];
                let data_row = ri as i32 - first_row as i32;
                if band_row && data_row >= 0 && data_row % 2 == 0 && !(last_row && ri + 1 == nr) {
                    names.push("band1H");
                } else if band_row && data_row >= 0 && !(last_row && ri + 1 == nr) {
                    names.push("band2H");
                }
                let data_col = ci as i32 - first_col as i32;
                if band_col && data_col >= 0 && data_col % 2 == 0 {
                    names.push("band1V");
                }
                if first_col && ci == 0 {
                    names.push("firstCol");
                }
                if last_col && ci + 1 == nc {
                    names.push("lastCol");
                }
                if last_row && ri + 1 == nr {
                    names.push("lastRow");
                }
                if first_row && ri == 0 {
                    names.push("firstRow");
                }
                let mut borders: [Option<LineSpec>; 4] = Default::default();
                if let Some(st) = style {
                    for n in &names {
                        let Some(p) = st.parts.get(*n) else { continue };
                        if p.fill.is_some() {
                            cs.fill = p.fill.clone();
                        }
                        if p.text.is_some() {
                            cs.text = p.text.clone();
                        }
                        cs.bold = p.bold.or(cs.bold);
                        // Outer edges take the part's own sides, inner ones its inside lines.
                        let whole = *n == "wholeTbl";
                        let pick = |outer: usize, inner: usize, is_outer: bool| if is_outer || !whole { p.borders[outer].clone() } else { p.borders[inner].clone() };
                        let sides = [pick(0, 5, ci == 0), pick(2, 4, ri == 0), pick(1, 5, ci + 1 == nc), pick(3, 4, ri + 1 == nr)];
                        for (b, s) in borders.iter_mut().zip(sides) {
                            if s.is_some() {
                                *b = s;
                            }
                        }
                    }
                }
                let tcpr = ch(tc, "tcPr");
                let fill = tcpr.and_then(|p| fill_spec(p, part.rels)).or(cs.fill.clone()).map(|f| self.ctx.fill(&f, None, &Fill::None)).unwrap_or(Fill::None);
                if let Some(p) = tcpr {
                    for (i, k) in ["lnL", "lnT", "lnR", "lnB"].iter().enumerate() {
                        if let Some(ln) = ch(p, k) {
                            let mut l = borders[i].clone().unwrap_or_default();
                            l.over(&line_spec(ln, part.rels));
                            borders[i] = Some(l);
                        }
                    }
                }
                let borders = borders.map(|b| b.and_then(|b| self.ctx.line(&b, None)));
                let mut levels = self.styles.plain.clone();
                let mut base = PProps::default();
                if let Some(c) = &cs.text {
                    base.run.color = Some(FillSpec::Solid(c.clone()));
                }
                base.run.bold = cs.bold;
                for l in levels.iter_mut() {
                    l.over(&base);
                }
                let m = |k: &str, d: f32| tcpr.and_then(|p| fnum(p, k)).map_or(emu(d), emu);
                let bp = BodyProps {
                    insets: [Some(m("marL", 91440.0)), Some(m("marT", 45720.0)), Some(m("marR", 91440.0)), Some(m("marB", 45720.0))],
                    anchor: tcpr.and_then(|p| attr(p, "anchor")).map(|a| match a {
                        "ctr" => Anchor::Middle,
                        "b" => Anchor::Bottom,
                        _ => Anchor::Top,
                    }),
                    ..Default::default()
                };
                let body = match ch(tc, "txBody") {
                    Some(tx) => {
                        let mut lv = levels.clone();
                        levels_over(&mut lv, &read_levels(ch(tx, "lstStyle"), part.rels));
                        self.paras(tx, &lv, &bp, part.rels)
                    }
                    None => Body { insets: [0.0; 4], anchor: Anchor::Top, wrap: true, vert: 0, paras: Vec::new() },
                };
                let span = (fnum(tc, "gridSpan").map_or(1, |v| v.max(1.0) as usize), fnum(tc, "rowSpan").map_or(1, |v| v.max(1.0) as usize));
                let covered = flag(tc, "hMerge").unwrap_or(false) || flag(tc, "vMerge").unwrap_or(false);
                cells.push(Cell { body, fill, borders, span, covered });
            }
            rows.push((h, cells));
        }
        Some(Table { cols, rows })
    }
}

// --- Charts -----------------------------------------------------------------------------------------

/// A cache's points (`c:strCache`/`c:numCache` or the reference holding one) by index, as text.
fn cache_points(n: Option<Node>) -> Vec<Option<String>> {
    let Some(n) = n else { return Vec::new() };
    let cache = n.descendants().find(|d| d.is_element() && matches!(d.tag_name().name(), "strCache" | "numCache" | "strLit" | "numLit" | "lvl"));
    let Some(cache) = cache else { return Vec::new() };
    let count = ch(cache, "ptCount").and_then(|c| fnum(c, "val")).map_or(0, |v| v as usize).min(100_000);
    let mut out = vec![None; count];
    for pt in kids(cache).filter(|k| k.tag_name().name() == "pt") {
        let idx = fnum(pt, "idx").map_or(0, |v| v as usize);
        if idx >= 100_000 {
            continue;
        }
        if idx >= out.len() {
            out.resize(idx + 1, None);
        }
        out[idx] = ch(pt, "v").and_then(|v| v.text()).map(str::to_string);
    }
    out
}

fn cache_format(n: Option<Node>) -> Option<String> {
    n?.descendants().find(|d| d.is_element() && d.tag_name().name() == "formatCode").and_then(|f| f.text()).map(str::to_string)
}

fn val(n: Node, name: &str) -> Option<String> {
    ch(n, name).and_then(|c| attr(c, "val")).map(str::to_string)
}

fn on_val(n: Node, name: &str) -> Option<bool> {
    ch(n, name).map(|c| !matches!(attr(c, "val"), Some("0" | "false")))
}

impl Ctx<'_> {
    fn scheme(&self, name: &str, mods: &[(&str, f32)]) -> Color {
        self.color(&ColorSpec { base: Base::Scheme(name.into()), mods: mods.iter().map(|(k, v)| (k.to_string(), *v)).collect() }, None)
    }

    /// A chart's text settings (`c:txPr`'s default run), over `base`.
    fn chart_text(&self, n: Option<Node>, base: &ChartText) -> ChartText {
        let mut t = base.clone();
        let Some(r) = n.and_then(|n| n.descendants().find(|d| d.is_element() && matches!(d.tag_name().name(), "defRPr" | "rPr"))) else { return t };
        let empty = HashMap::new();
        let rp = read_rprops(r, &empty);
        if let Some(sz) = rp.size {
            t.size = sz;
        }
        if let Some(b) = rp.bold {
            t.bold = b;
        }
        if let Some(f) = &rp.font {
            t.font = self.font(f);
        }
        if let Some(Fill::Solid(c)) = rp.color.as_ref().map(|f| self.fill(f, None, &Fill::None)) {
            t.color = c;
        }
        t
    }
}

/// The text of a chart title (`c:tx` > `c:rich` paragraphs, or a reference's cache).
fn rich_text(tx: Node) -> Option<String> {
    if let Some(rich) = ch(tx, "rich") {
        let lines: Vec<String> = kids(rich).filter(|p| p.tag_name().name() == "p").map(|p| p.descendants().filter(|d| d.is_element() && d.tag_name().name() == "t").filter_map(|t| t.text()).collect::<String>()).collect();
        let s = lines.join("\n");
        return (!s.trim().is_empty()).then_some(s);
    }
    if let Some(v) = ch(tx, "v").and_then(|v| v.text()) {
        return Some(v.to_string());
    }
    cache_points(Some(tx)).into_iter().flatten().next()
}

/// Office's series colours: the accents, then darker and lighter turns of them.
fn auto_color(ctx: &Ctx, i: usize) -> Color {
    let accent = format!("accent{}", i % 6 + 1);
    match i / 6 {
        0 => ctx.scheme(&accent, &[]),
        1 => ctx.scheme(&accent, &[("lumMod", 0.6)]),
        2 => ctx.scheme(&accent, &[("lumMod", 0.8), ("lumOff", 0.2)]),
        _ => ctx.scheme(&accent, &[("lumMod", 0.8)]),
    }
}

/// An axis as the file has it (none: one that isn't shown).
fn read_axis(ctx: &Ctx, a: Option<Node>, base: &ChartText) -> Axis {
    let scaling = a.and_then(|a| ch(a, "scaling"));
    let number = |n: Option<Node>, name: &str| n.and_then(|n| val(n, name)).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
    // A turn of -1000 degrees is Office's "work it out".
    let turn = |n: Option<Node>| n.and_then(|n| ch(n, "bodyPr")).and_then(|b| fnum(b, "rot")).map(|r| r / 60_000.0).filter(|r| r.abs() <= 90.0);
    let labels = a.and_then(|a| val(a, "tickLblPos"));
    let title = a.and_then(|a| ch(a, "title")).map(|t| {
        let rich = ch(t, "tx").and_then(|x| ch(x, "rich"));
        let props = ch(t, "txPr").or(rich);
        AxisTitle { text: ch(t, "tx").and_then(rich_text).unwrap_or_else(|| "Axis Title".into()), style: ctx.chart_text(props, base), turn: turn(props) }
    });
    Axis {
        shown: a.is_some_and(|a| !on_val(a, "delete").unwrap_or(false)),
        labelled: labels.as_deref() != Some("none"),
        labels: match labels.as_deref() {
            Some("low") => LabelsAt::Low,
            Some("high") => LabelsAt::High,
            _ => LabelsAt::Next,
        },
        grid: a.is_some_and(|a| ch(a, "majorGridlines").is_some()),
        min: number(scaling, "min"),
        max: number(scaling, "max"),
        step: number(a, "majorUnit"),
        log: number(scaling, "logBase").filter(|b| (2.0..=1000.0).contains(b)),
        reverse: scaling.and_then(|s| val(s, "orientation")).as_deref() == Some("maxMin"),
        crosses_max: a.and_then(|a| val(a, "crosses")).as_deref() == Some("max"),
        skip: number(a, "tickLblSkip").filter(|s| *s >= 1.0).map(|s| s as usize),
        turn: turn(a.and_then(|a| ch(a, "txPr"))),
        title,
        format: a.and_then(|a| ch(a, "numFmt")).filter(|f| !matches!(attr(*f, "sourceLinked"), Some("1" | "true"))).and_then(|f| attr(f, "formatCode")).map(str::to_string),
        text: ctx.chart_text(a.and_then(|a| ch(a, "txPr")), base),
    }
}

fn read_chart(xml: &str, ctx: &Ctx) -> Option<Chart> {
    let x = parse(xml)?;
    let space = x.root_element();
    let chart = ch(space, "chart")?;
    let plot = ch(chart, "plotArea")?;
    let empty = HashMap::new();
    // Office 2016's defaults: dark grey text, 12 pt (titles 18.6), light grey gridlines.
    let base = ctx.chart_text(ch(space, "txPr"), &ChartText { font: ctx.theme.minor.clone(), size: 12.0, color: ctx.scheme("tx1", &[("lumMod", 0.65), ("lumOff", 0.35)]), bold: false });
    let grid_color = ctx.scheme("tx1", &[("lumMod", 0.15), ("lumOff", 0.85)]);
    let thin = |c: Color| Line { color: c, width: 1.0, dash: Dash::Solid, head: Arrow::None, tail: Arrow::None };

    let axis = |a: Option<Node>| read_axis(ctx, a, &base);
    // The pairs of axes, each named by its value axis, in the order the groups use them.
    let is_axis = |n: &Node| matches!(n.tag_name().name(), "catAx" | "dateAx" | "valAx");
    let mut axes: Vec<(Option<String>, Axes)> = Vec::new();
    let mut axes_of = |g: Node, kind: ChartKind| -> usize {
        let ids: Vec<&str> = kids(g).filter(|k| k.tag_name().name() == "axId").filter_map(|k| attr(k, "val")).collect();
        let mut own: Vec<Node> = kids(plot).filter(is_axis).filter(|a| val(*a, "axId").is_some_and(|i| ids.contains(&i.as_str()))).collect();
        if own.is_empty() {
            own = kids(plot).filter(is_axis).collect();
        }
        let values: Vec<Node> = own.iter().copied().filter(|a| a.tag_name().name() == "valAx").collect();
        let (cat, value) = if kind == ChartKind::Scatter {
            // Both are value axes: the one at the side is y's.
            let y = values.iter().position(|a| matches!(val(*a, "axPos").as_deref(), Some("l" | "r"))).unwrap_or(1.min(values.len().saturating_sub(1)));
            (values.get(if y == 0 { 1 } else { 0 }).copied(), values.get(y).copied())
        } else {
            (own.iter().copied().find(|a| a.tag_name().name() != "valAx"), values.first().copied())
        };
        let id = value.and_then(|v| val(v, "axId"));
        axes.iter().position(|a| a.0 == id).unwrap_or_else(|| {
            axes.push((id, Axes { cat: axis(cat), val: axis(value) }));
            axes.len() - 1
        })
    };

    let mut groups = Vec::new();
    let mut categories: Vec<String> = Vec::new();
    let mut n_series = 0usize;
    for g in kids(plot) {
        let name = g.tag_name().name();
        let kind = match name {
            "barChart" | "bar3DChart" => ChartKind::Bar { horizontal: val(g, "barDir").as_deref() == Some("bar") },
            "lineChart" | "line3DChart" | "stockChart" | "radarChart" => ChartKind::Line,
            "areaChart" | "area3DChart" => ChartKind::Area,
            "pieChart" | "pie3DChart" | "ofPieChart" => ChartKind::Pie { hole: 0.0, start: ch(g, "firstSliceAng").and_then(|f| fnum(f, "val")).unwrap_or(0.0) },
            "doughnutChart" => ChartKind::Pie { hole: ch(g, "holeSize").and_then(|f| fnum(f, "val")).unwrap_or(50.0).clamp(10.0, 90.0) / 100.0, start: ch(g, "firstSliceAng").and_then(|f| fnum(f, "val")).unwrap_or(0.0) },
            "scatterChart" | "bubbleChart" => ChartKind::Scatter,
            _ => continue,
        };
        let stack = match val(g, "grouping").as_deref() {
            Some("stacked") => Stack::Stacked,
            Some("percentStacked") => Stack::Percent,
            _ => Stack::None,
        };
        let labels_of = |n: Option<Node>, into: &mut Labels| {
            let Some(d) = n else { return };
            if on_val(d, "delete") == Some(true) {
                *into = Labels::default();
                return;
            }
            if let Some(v) = on_val(d, "showVal") {
                into.value = v;
            }
            if let Some(v) = on_val(d, "showPercent") {
                into.percent = v;
            }
            if let Some(v) = on_val(d, "showCatName") {
                into.category = v;
            }
        };
        let mut labels = Labels::default();
        labels_of(ch(g, "dLbls"), &mut labels);
        let group_markers = on_val(g, "marker").unwrap_or(true);
        let vary = on_val(g, "varyColors").unwrap_or(false) && matches!(kind, ChartKind::Pie { .. });
        let mut series = Vec::new();
        for ser in kids(g).filter(|k| k.tag_name().name() == "ser") {
            let i = ch(ser, "idx").and_then(|c| fnum(c, "val")).map_or(n_series, |v| v as usize);
            n_series += 1;
            let name = ch(ser, "tx").and_then(rich_text).unwrap_or_else(|| format!("Series {}", i + 1));
            let (vals_node, cats_node) = match kind {
                ChartKind::Scatter => (ch(ser, "yVal"), ch(ser, "xVal")),
                _ => (ch(ser, "val"), ch(ser, "cat")),
            };
            let values: Vec<Option<f64>> = cache_points(vals_node).into_iter().map(|v| v.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())).collect();
            let cats = cache_points(cats_node);
            let xs = if kind == ChartKind::Scatter { cats.iter().map(|v| v.as_ref().and_then(|v| v.trim().parse::<f64>().ok())).collect() } else { Vec::new() };
            if kind != ChartKind::Scatter && categories.len() < cats.len() {
                let fmt = cache_format(cats_node);
                categories = cats
                    .iter()
                    .map(|c| match (c, &fmt) {
                        (Some(v), Some(f)) => v.trim().parse::<f64>().map(|n| crate::xlsx::numfmt::format(n, f, false).text).unwrap_or_else(|_| v.clone()),
                        (Some(v), None) => v.clone(),
                        (None, _) => String::new(),
                    })
                    .collect();
            }
            let sppr = ch(ser, "spPr");
            let fill = sppr.and_then(|s| fill_spec(s, &empty)).map(|f| ctx.fill(&f, None, &Fill::None));
            let auto = auto_color(ctx, i);
            let color = match &fill {
                Some(Fill::Solid(c)) => *c,
                Some(Fill::Grad { stops, .. }) => stops[stops.len() / 2].1,
                Some(Fill::None) => Color { rgb: auto.rgb, a: 0.0 },
                _ => auto,
            };
            let mut ls = LineSpec::default();
            if let Some(ln) = sppr.and_then(|s| ch(s, "ln")) {
                ls = line_spec(ln, &empty);
            }
            let line = match kind {
                ChartKind::Line | ChartKind::Scatter => {
                    let mut l = LineSpec { fill: Some(FillSpec::Solid(ColorSpec { base: Base::Rgb(auto.rgb), mods: Vec::new() })), width: Some(emu(28575.0)), ..Default::default() };
                    l.over(&ls);
                    ctx.line(&l, None)
                }
                ChartKind::Pie { .. } => {
                    let mut l = LineSpec { fill: Some(FillSpec::Solid(ColorSpec { base: Base::Scheme("bg1".into()), mods: Vec::new() })), width: Some(emu(19050.0)), ..Default::default() };
                    l.over(&ls);
                    ctx.line(&l, None)
                }
                _ => ls.fill.is_some().then(|| ctx.line(&ls, None)).flatten(),
            };
            let line_color = line.as_ref().map(|l| l.color);
            let color = if matches!(kind, ChartKind::Line | ChartKind::Scatter) && fill.is_none() { line_color.unwrap_or(color) } else { color };
            let markers = match ch(ser, "marker").and_then(|m| val(m, "symbol")) {
                Some(s) => s != "none",
                None => match kind {
                    ChartKind::Scatter => val(g, "scatterStyle").as_deref().is_none_or(|s| s.contains("arker")),
                    ChartKind::Line => group_markers,
                    _ => false,
                },
            };
            let points = kids(ser)
                .filter(|k| k.tag_name().name() == "dPt")
                .filter_map(|d| {
                    let idx = ch(d, "idx").and_then(|c| fnum(c, "val"))? as usize;
                    match ch(d, "spPr").and_then(|s| fill_spec(s, &empty)).map(|f| ctx.fill(&f, None, &Fill::None)) {
                        Some(Fill::Solid(c)) => Some((idx, c)),
                        Some(Fill::Grad { stops, .. }) => Some((idx, stops[0].1)),
                        _ => None,
                    }
                })
                .collect();
            let own = ch(ser, "dLbls");
            let mut l = labels;
            labels_of(own, &mut l);
            let own_labels = own
                .into_iter()
                .flat_map(kids)
                .filter(|k| k.tag_name().name() == "dLbl")
                .filter_map(|d| {
                    let mut one = l;
                    labels_of(Some(d), &mut one);
                    Some((ch(d, "idx").and_then(|c| fnum(c, "val"))? as usize, one))
                })
                .collect();
            let mut points: Vec<(usize, Color)> = points;
            if vary {
                for idx in 0..values.len() {
                    if !points.iter().any(|p| p.0 == idx) {
                        points.push((idx, auto_color(ctx, idx)));
                    }
                }
            }
            series.push(Series { name, values, xs, color, line, points, markers, format: cache_format(vals_node).unwrap_or_else(|| "General".into()), labels: l, own_labels });
        }
        if series.is_empty() {
            continue;
        }
        let (gap, overlap) = (ch(g, "gapWidth").and_then(|c| fnum(c, "val")).unwrap_or(150.0) / 100.0, ch(g, "overlap").and_then(|c| fnum(c, "val")).unwrap_or(if stack == Stack::None { 0.0 } else { 100.0 }) / 100.0);
        groups.push(ChartGroup { kind, stack, series, gap, overlap: overlap.clamp(-1.0, 1.0), axes: axes_of(g, kind), vary });
    }
    if groups.is_empty() {
        return None;
    }

    let axes = axes.into_iter().map(|a| a.1).collect();

    // The title: its own text, else (one series) the series' name.
    let deleted = on_val(chart, "autoTitleDeleted").unwrap_or(false);
    let title = match ch(chart, "title") {
        Some(t) => {
            let text = ch(t, "tx").and_then(rich_text).or_else(|| (groups.iter().map(|g| g.series.len()).sum::<usize>() == 1).then(|| groups[0].series[0].name.clone())).unwrap_or_else(|| "Chart Title".into());
            // Office's title is 18.6 pt over its 12 pt text, or a fifth bigger than the chart's own text size.
            let sized = ch(space, "txPr").is_some_and(|t| t.descendants().any(|d| d.tag_name().name() == "defRPr" && attr(d, "sz").is_some()));
            let style = ChartText { size: if sized { base.size * 1.2 } else { 18.6 }, ..base.clone() };
            let rich_run = ch(t, "tx").and_then(|x| ch(x, "rich"));
            let style = ctx.chart_text(ch(t, "txPr").or(rich_run), &style);
            Some((text, style))
        }
        None if !deleted && groups.iter().map(|g| g.series.len()).sum::<usize>() == 1 && matches!(groups[0].kind, ChartKind::Pie { .. }) => Some((groups[0].series[0].name.clone(), ChartText { size: 18.6, ..base.clone() })),
        None => None,
    };
    let legend = ch(chart, "legend").map(|l| {
        let at = match val(l, "legendPos").as_deref() {
            Some("b") => LegendAt::Bottom,
            Some("t") => LegendAt::Top,
            Some("l") => LegendAt::Left,
            _ => LegendAt::Right,
        };
        (at, ctx.chart_text(ch(l, "txPr"), &base))
    });
    let sp = ch(space, "spPr");
    let fill = sp.and_then(|s| fill_spec(s, &empty)).map(|f| ctx.fill(&f, None, &Fill::None)).unwrap_or(Fill::None);
    let border = sp.and_then(|s| ch(s, "ln")).and_then(|ln| ctx.line(&line_spec(ln, &empty), None));
    let grid_line = kids(plot)
        .filter_map(|a| path(a, &["majorGridlines", "spPr", "ln"]))
        .next()
        .and_then(|ln| {
            let mut l = LineSpec { fill: Some(FillSpec::Solid(ColorSpec { base: Base::Rgb(grid_color.rgb), mods: Vec::new() })), width: Some(1.0), ..Default::default() };
            l.over(&line_spec(ln, &empty));
            ctx.line(&l, None)
        })
        .unwrap_or(thin(grid_color));
    let axis_line = kids(plot)
        .filter(|a| a.tag_name().name() == "catAx")
        .filter_map(|a| path(a, &["spPr", "ln"]))
        .next()
        .map(|ln| {
            let mut l = LineSpec { fill: Some(FillSpec::Solid(ColorSpec { base: Base::Rgb(grid_color.rgb), mods: Vec::new() })), width: Some(1.0), ..Default::default() };
            l.over(&line_spec(ln, &empty));
            ctx.line(&l, None).unwrap_or(Line { color: Color { rgb: 0, a: 0.0 }, ..thin(grid_color) })
        })
        .unwrap_or(thin(grid_color));
    let labels_text = ctx.chart_text(kids(plot).find_map(|g| path(g, &["dLbls", "txPr"])), &ChartText { size: base.size * 0.9, ..base.clone() });
    let between = kids(plot).find(|k| k.tag_name().name() == "valAx").and_then(|v| val(v, "crossBetween")).is_none_or(|v| v != "midCat");
    Some(Chart { title, groups, categories, legend, axes, labels_text, fill, border, grid_line, axis_line, between })
}

// --- The presentation -------------------------------------------------------------------------------

fn color_map(n: Option<Node>, into: &mut HashMap<String, String>) {
    let Some(n) = n else { return };
    for a in n.attributes() {
        into.insert(a.name().to_string(), a.value().to_string());
    }
}

/// A slide's (or layout's, or master's) background, as written.
fn background(root: Node, rels: &HashMap<String, (String, String)>) -> Option<(FillSpec, Option<ColorSpec>, u32)> {
    let bg = path(root, &["cSld", "bg"])?;
    if let Some(pr) = ch(bg, "bgPr") {
        return Some((fill_spec(pr, rels)?, None, 0));
    }
    let r = ch(bg, "bgRef")?;
    let idx = fnum(r, "idx").unwrap_or(0.0) as u32;
    Some((FillSpec::Solid(ColorSpec { base: Base::Ph, mods: Vec::new() }), color_spec(r), idx))
}

pub fn read(bytes: Vec<u8>) -> Result<Deck, String> {
    let zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "not a PowerPoint presentation (it isn't a zip package)".to_string())?;
    let mut pkg = Package { zip, media_bytes: 0, texts: HashMap::new() };
    let main = pkg
        .part("_rels/.rels")
        .and_then(|s| {
            let x = Xml::parse(&s).ok()?;
            x.descendants()
                .filter(|n| n.has_tag_name("Relationship"))
                .find(|n| n.attribute("Type").is_some_and(|t| t.ends_with("/officeDocument")))
                .and_then(|n| n.attribute("Target"))
                .map(|t| resolve("", t))
        })
        .unwrap_or_else(|| "ppt/presentation.xml".to_string());
    let pres_xml = pkg.part(&main).ok_or("the presentation has no ppt/presentation.xml")?;
    let pres = parse(&pres_xml).ok_or("the presentation's XML is broken")?;
    let root = pres.root_element();
    let rels = pkg.rels(&main);
    let size = ch(root, "sldSz");
    let (w, h) = (emu(size.and_then(|s| fnum(s, "cx")).unwrap_or(12_192_000.0)), emu(size.and_then(|s| fnum(s, "cy")).unwrap_or(6_858_000.0)));
    let default_style = ch(root, "defaultTextStyle");
    let slide_parts: Vec<String> = ch(root, "sldIdLst")
        .map(|l| {
            kids(l)
                .filter(|s| s.tag_name().name() == "sldId")
                .filter_map(|s| s.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).and_then(|a| rels.get(a.value())).map(|(_, t)| t.clone()))
                .collect()
        })
        .unwrap_or_default();
    let table_styles_part = rel_of(&rels, "tableStyles").cloned();

    let mut themes: HashMap<String, std::rc::Rc<Theme>> = HashMap::new();
    let mut media_parts: Vec<String> = Vec::new();
    let mut slides = Vec::new();
    for (i, sp) in slide_parts.iter().enumerate().take(MAX_SLIDES) {
        let Some(sxml) = pkg.part(sp) else { continue };
        let Some(sdoc) = parse(&sxml) else { continue };
        let srels = pkg.rels(sp);
        let layout = rel_of(&srels, "slideLayout").cloned();
        let lxml = layout.as_ref().and_then(|l| pkg.part(l));
        let lrels = layout.as_ref().map(|l| pkg.rels(l)).unwrap_or_default();
        let master = rel_of(&lrels, "slideMaster").cloned();
        let mxml = master.as_ref().and_then(|m| pkg.part(m));
        let mrels = master.as_ref().map(|m| pkg.rels(m)).unwrap_or_default();
        let theme_part = rel_of(&mrels, "theme").cloned().unwrap_or_default();
        let theme = match themes.get(&theme_part) {
            Some(t) => t.clone(),
            None => {
                let trels = pkg.rels(&theme_part);
                let t = std::rc::Rc::new(pkg.part(&theme_part).map(|s| read_theme(&s, &trels)).unwrap_or_else(|| read_theme("", &trels)));
                themes.insert(theme_part.clone(), t.clone());
                t
            }
        };
        let ldoc = lxml.as_deref().and_then(|s| parse(s));
        let mdoc = mxml.as_deref().and_then(|s| parse(s));
        let (sroot, lroot, mroot) = (sdoc.root_element(), ldoc.as_ref().map(|d| d.root_element()), mdoc.as_ref().map(|d| d.root_element()));

        let mut map = HashMap::new();
        color_map(mroot.and_then(|m| ch(m, "clrMap")), &mut map);
        for r in [lroot, Some(sroot)].into_iter().flatten() {
            color_map(path(r, &["clrMapOvr", "overrideClrMapping"]), &mut map);
        }
        let ctx = Ctx { theme: &theme, map, slide_no: i + 1 };
        let tx_styles = mroot.and_then(|m| ch(m, "txStyles"));
        let styles = Styles {
            title: read_levels(tx_styles.and_then(|t| ch(t, "titleStyle")), &mrels),
            body: read_levels(tx_styles.and_then(|t| ch(t, "bodyStyle")), &mrels),
            other: read_levels(tx_styles.and_then(|t| ch(t, "otherStyle")), &mrels),
            plain: if default_style.is_some() { read_levels(default_style, &rels) } else { read_levels(tx_styles.and_then(|t| ch(t, "otherStyle")), &mrels) },
        };
        let table_styles = table_styles_part.as_ref().and_then(|p| pkg.part(p)).map(|s| read_table_styles(&s, &theme)).unwrap_or_default();

        // The background: the slide's, else its layout's, else its master's.
        let bg = [(Some(sroot), &srels), (lroot, &lrels), (mroot, &mrels)].into_iter().find_map(|(r, rels)| background(r?, rels));
        let bg = match bg {
            Some((FillSpec::Solid(ColorSpec { base: Base::Ph, .. }), c, idx)) => {
                let ph = c.map(|c| ctx.color(&c, None));
                let f = if idx >= 1001 { theme.bg_fills.get(idx as usize - 1001) } else { theme.fills.get((idx as usize).max(1) - 1) };
                match f {
                    Some(f) => ctx.fill(f, ph, &Fill::None),
                    None => ph.map_or(Fill::None, Fill::Solid),
                }
            }
            Some((f, _, _)) => ctx.fill(&f, None, &Fill::None),
            None => Fill::Solid(ctx.color(&ColorSpec { base: Base::Scheme("bg1".into()), mods: Vec::new() }, None)),
        };
        if let Fill::Picture { part, .. } = &bg {
            media_parts.push(part.clone());
        }

        let mtree = mroot.and_then(|m| path(m, &["cSld", "spTree"]));
        let ltree = lroot.and_then(|l| path(l, &["cSld", "spTree"]));
        let stree = path(sroot, &["cSld", "spTree"]);
        let (master_ph, layout_ph) = (placeholders(mtree), placeholders(ltree));
        let shows = |r: Option<Node>| r.and_then(|r| flag(r, "showMasterSp")).unwrap_or(true);
        let no_charts = HashMap::new();
        let charts: HashMap<String, std::rc::Rc<String>> = srels.iter().filter(|(_, (k, _))| k == "chart").filter_map(|(id, (_, t))| Some((id.clone(), pkg.part(t)?))).collect();
        let mut reader = Reader { ctx: &ctx, styles: &styles, table_styles: &table_styles, media: &mut media_parts, out: Vec::new() };
        let mut groups = Vec::new();
        if shows(Some(sroot)) {
            if shows(lroot) {
                if let Some(t) = mtree {
                    reader.tree(t, &Part { rels: &mrels, layout_rels: &lrels, master_rels: &mrels, layout_ph: &[], master_ph: &[], draw_ph: false, charts: &no_charts }, &mut groups, &Fill::None, 0);
                }
            }
            if let Some(t) = ltree {
                reader.tree(t, &Part { rels: &lrels, layout_rels: &lrels, master_rels: &mrels, layout_ph: &[], master_ph: &master_ph, draw_ph: false, charts: &no_charts }, &mut groups, &Fill::None, 0);
            }
        }
        if let Some(t) = stree {
            reader.tree(t, &Part { rels: &srels, layout_rels: &lrels, master_rels: &mrels, layout_ph: &layout_ph, master_ph: &master_ph, draw_ph: true, charts: &charts }, &mut groups, &Fill::None, 0);
        }
        // SmartArt keeps a drawing of itself: its shapes go where the diagram's frame is.
        for (kind, target) in srels.values() {
            if kind != "diagramDrawing" {
                continue;
            }
            let Some(dxml) = pkg.part(target) else { continue };
            let Some(ddoc) = parse(&dxml) else { continue };
            let drels = pkg.rels(target);
            let frame = stree.and_then(|t| {
                t.descendants().find(|n| {
                    n.is_element() && n.tag_name().name() == "graphicFrame" && n.descendants().any(|d| d.tag_name().name() == "relIds" && d.attributes().any(|a| srels.get(a.value()).is_some_and(|(k, _)| k == "diagramData")))
                })
            });
            let Some(dtree) = ddoc.descendants().find(|n| n.is_element() && n.tag_name().name() == "spTree") else { continue };
            let mut g = Vec::new();
            if let Some(xf) = frame.and_then(|f| read_xf(ch(f, "xfrm"))) {
                // The drawing's coordinates are the frame's, from its top left.
                g.push(Group { ch: (0.0, 0.0, xf.w, xf.h), to: xf });
            }
            reader.tree(dtree, &Part { rels: &drels, layout_rels: &lrels, master_rels: &mrels, layout_ph: &[], master_ph: &[], draw_ph: true, charts: &no_charts }, &mut g, &Fill::None, 0);
        }
        let shapes = std::mem::take(&mut reader.out);
        for s in &shapes {
            if let Kind::Shape { fill: Fill::Picture { part, .. }, .. } = &s.kind {
                media_parts.push(part.clone());
            }
        }
        slides.push(Slide { bg, shapes });
    }
    if slides.is_empty() && !slide_parts.is_empty() {
        return Err("none of the presentation's slides could be read".into());
    }
    let mut media = HashMap::new();
    for p in media_parts {
        if !media.contains_key(&p) {
            if let Some(b) = pkg.bytes(&p) {
                media.insert(p, b);
            }
        }
    }
    Ok(Deck { w: w.max(1.0), h: h.max(1.0), slides, media })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;

    fn rels(items: &[(&str, &str, &str)]) -> String {
        let mut s = String::from(r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
        for (id, kind, target) in items {
            s.push_str(&format!(r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{target}"/>"#));
        }
        s.push_str("</Relationships>");
        s
    }

    pub fn theme() -> String {
        format!(
            r#"<a:theme {NS} name="T"><a:themeElements><a:clrScheme name="c"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="44546A"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2><a:accent1><a:srgbClr val="4472C4"/></a:accent1><a:accent2><a:srgbClr val="ED7D31"/></a:accent2><a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4><a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6><a:hlink><a:srgbClr val="0563C1"/></a:hlink><a:folHlink><a:srgbClr val="954F72"/></a:folHlink></a:clrScheme><a:fontScheme name="f"><a:majorFont><a:latin typeface="Calibri Light"/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/></a:minorFont></a:fontScheme><a:fmtScheme name="m"><a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:tint val="50000"/></a:schemeClr></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst><a:lnStyleLst><a:ln w="6350"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="12700"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst><a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>"#
        )
    }

    pub fn master() -> String {
        format!(
            r#"<p:sldMaster {NS}><p:cSld><p:bg><p:bgRef idx="1001"><a:schemeClr val="bg1"/></p:bgRef></p:bg><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>
            <p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="838200" y="365125"/><a:ext cx="10515600" cy="1325563"/></a:xfrm></p:spPr><p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/><a:p><a:r><a:t>Title</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:nvSpPr><p:cNvPr id="3" name="Body"/><p:cNvSpPr/><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="838200" y="1825625"/><a:ext cx="10515600" cy="4351338"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Body</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:nvSpPr><p:cNvPr id="4" name="Band"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="6477000"/><a:ext cx="12192000" cy="381000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:schemeClr val="accent1"/></a:solidFill></p:spPr></p:sp>
            </p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
            <p:txStyles><p:titleStyle><a:lvl1pPr algn="l"><a:defRPr sz="4400"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mj-lt"/></a:defRPr></a:lvl1pPr></p:titleStyle>
            <p:bodyStyle><a:lvl1pPr marL="228600" indent="-228600"><a:spcBef><a:spcPts val="1000"/></a:spcBef><a:buFont typeface="Arial"/><a:buChar char="•"/><a:defRPr sz="2800"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mn-lt"/></a:defRPr></a:lvl1pPr><a:lvl2pPr marL="685800" indent="-228600"><a:buFont typeface="Arial"/><a:buChar char="•"/><a:defRPr sz="2400"/></a:lvl2pPr></p:bodyStyle>
            <p:otherStyle><a:lvl1pPr><a:defRPr sz="1800"/></a:lvl1pPr></p:otherStyle></p:txStyles></p:sldMaster>"#
        )
    }

    pub fn layout() -> String {
        format!(r#"<p:sldLayout {NS}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="C"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#)
    }

    pub fn slide(shapes: &str) -> String {
        format!(r#"<p:sld {NS}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#)
    }

    /// A presentation with these slides (one layout, one master, a theme), and media parts.
    pub fn package(slides: &[String], media: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        let mut put = |name: &str, data: &[u8]| {
            z.start_file(name, o).unwrap();
            z.write_all(data).unwrap();
        };
        put("_rels/.rels", rels(&[("rId1", "officeDocument", "ppt/presentation.xml")]).as_bytes());
        let ids: String = (0..slides.len()).map(|i| format!(r#"<p:sldId id="{}" r:id="rIdS{i}"/>"#, 256 + i)).collect();
        put("ppt/presentation.xml", format!(r#"<p:presentation {NS}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rIdM"/></p:sldMasterIdLst><p:sldIdLst>{ids}</p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:defaultTextStyle><a:lvl1pPr><a:defRPr sz="1800"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mn-lt"/></a:defRPr></a:lvl1pPr></p:defaultTextStyle></p:presentation>"#).as_bytes());
        let mut prels: Vec<(String, &str, String)> = vec![("rIdM".into(), "slideMaster", "slideMasters/slideMaster1.xml".into())];
        for i in 0..slides.len() {
            prels.push((format!("rIdS{i}"), "slide", format!("slides/slide{}.xml", i + 1)));
        }
        let prels: Vec<(&str, &str, &str)> = prels.iter().map(|(a, b, c)| (a.as_str(), *b, c.as_str())).collect();
        put("ppt/_rels/presentation.xml.rels", rels(&prels).as_bytes());
        put("ppt/slideMasters/slideMaster1.xml", master().as_bytes());
        put("ppt/slideMasters/_rels/slideMaster1.xml.rels", rels(&[("rId1", "theme", "../theme/theme1.xml")]).as_bytes());
        put("ppt/theme/theme1.xml", theme().as_bytes());
        put("ppt/slideLayouts/slideLayout1.xml", layout().as_bytes());
        put("ppt/slideLayouts/_rels/slideLayout1.xml.rels", rels(&[("rId1", "slideMaster", "../slideMasters/slideMaster1.xml")]).as_bytes());
        for (i, s) in slides.iter().enumerate() {
            put(&format!("ppt/slides/slide{}.xml", i + 1), s.as_bytes());
            put(&format!("ppt/slides/_rels/slide{}.xml.rels", i + 1), rels(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"), ("rId2", "image", "../media/image1.png")]).as_bytes());
        }
        for (name, data) in media {
            put(name, data);
        }
        z.finish().unwrap().into_inner()
    }

    fn title_and_body() -> String {
        slide(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-GB"/><a:t>Hello</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:nvSpPr><p:cNvPr id="3" name="C"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>One</a:t></a:r></a:p><a:p><a:pPr lvl="1"/><a:r><a:t>Two</a:t></a:r></a:p><a:p><a:pPr><a:buFont typeface="+mj-lt"/><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:t>Three</a:t></a:r></a:p><a:p><a:pPr><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:rPr b="1" sz="2000"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:rPr><a:t>Four</a:t></a:r></a:p></p:txBody></p:sp>"#,
        )
    }

    #[test]
    fn placeholders_inherit_place_and_text_styles() {
        let deck = read(package(&[title_and_body()], &[])).unwrap();
        assert_eq!((deck.w, deck.h), (1280.0, 720.0));
        let s = &deck.slides[0];
        assert_eq!(s.bg, Fill::Solid(Color::rgb(0xFFFFFF)));
        // The master's band first (it isn't a placeholder), then the slide's two.
        assert_eq!(s.shapes.len(), 3);
        assert!(matches!(&s.shapes[0].kind, Kind::Shape { fill: Fill::Solid(c), .. } if c.rgb == 0x4472C4));
        let title = &s.shapes[1];
        assert!((title.xf.x - 88.0).abs() < 0.01 && (title.xf.w - 1104.0).abs() < 0.01, "{:?}", title.xf);
        let t = title.text.as_ref().unwrap();
        assert_eq!(t.anchor, Anchor::Middle);
        let r = &t.paras[0].runs[0];
        assert_eq!((r.text.as_str(), r.size, r.font.as_str()), ("Hello", 44.0, "Calibri Light"));
        let body = s.shapes[2].text.as_ref().unwrap();
        let p = &body.paras;
        assert_eq!(p[0].bullet.as_ref().unwrap().text, "•");
        assert_eq!(p[0].runs[0].size, 28.0);
        assert!((p[0].mar_l - 24.0).abs() < 0.01 && (p[0].indent + 24.0).abs() < 0.01);
        assert_eq!(p[0].before, Spacing::Pts(10.0));
        assert_eq!(p[1].runs[0].size, 24.0);
        assert!((p[1].mar_l - 72.0).abs() < 0.01);
        assert_eq!(p[2].bullet.as_ref().unwrap().text, "1.");
        assert_eq!(p[3].bullet.as_ref().unwrap().text, "2.");
        let four = &p[3].runs[0];
        assert!(four.bold && four.size == 20.0 && four.color.rgb == 0xFF0000);
    }

    #[test]
    fn shapes_take_style_fills_lines_and_groups() {
        let shapes = r#"<p:sp><p:nvSpPr><p:cNvPr id="5" name="S"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm rot="5400000"><a:off x="952500" y="952500"/><a:ext cx="1905000" cy="952500"/></a:xfrm><a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom></p:spPr><p:style><a:lnRef idx="2"><a:schemeClr val="accent1"><a:shade val="50000"/></a:schemeClr></a:lnRef><a:fillRef idx="1"><a:schemeClr val="accent2"/></a:fillRef><a:effectRef idx="0"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style><p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/><a:p><a:pPr algn="ctr"/><a:r><a:t>In</a:t></a:r></a:p></p:txBody></p:sp>
        <p:grpSp><p:nvGrpSpPr><p:cNvPr id="6" name="G"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1905000" cy="1905000"/><a:chOff x="0" y="0"/><a:chExt cx="952500" cy="952500"/></a:xfrm></p:grpSpPr>
        <p:cxnSp><p:nvCxnSpPr><p:cNvPr id="7" name="L"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr><a:xfrm><a:off x="95250" y="95250"/><a:ext cx="190500" cy="0"/></a:xfrm><a:prstGeom prst="straightConnector1"><a:avLst/></a:prstGeom><a:ln w="28575"><a:solidFill><a:srgbClr val="00FF00"/></a:solidFill><a:tailEnd type="triangle"/></a:ln></p:spPr></p:cxnSp></p:grpSp>"#;
        let deck = read(package(&[slide(shapes)], &[])).unwrap();
        let s = &deck.slides[0].shapes;
        assert_eq!(s.len(), 3);
        let e = &s[1];
        assert_eq!(e.xf.rot, 90.0);
        match &e.kind {
            Kind::Shape { fill: Fill::Solid(f), line: Some(l), paths } => {
                assert_eq!(f.rgb, 0xED7D31);
                assert!((l.width - 4.0 / 3.0).abs() < 0.01);
                assert!(l.color.rgb != 0x4472C4 && l.color.rgb >> 16 < 0x44, "a darker accent 1: {:06X}", l.color.rgb);
                assert!(matches!(paths[0].cmds[1], Cmd::Cubic(..)));
            }
            k => panic!("{k:?}"),
        }
        assert_eq!(e.text.as_ref().unwrap().paras[0].runs[0].color.rgb, 0xFFFFFF);
        let l = &s[2];
        assert!((l.xf.x - 20.0).abs() < 0.01 && (l.xf.y - 20.0).abs() < 0.01 && (l.xf.w - 40.0).abs() < 0.01, "{:?}", l.xf);
        match &l.kind {
            Kind::Shape { line: Some(ln), paths, .. } => {
                assert_eq!(ln.tail, Arrow::Triangle);
                assert_eq!(ln.color.rgb, 0x00FF00);
                assert!(!paths[0].fill);
            }
            k => panic!("{k:?}"),
        }
    }

    #[test]
    fn tables_take_their_style() {
        let tbl = r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Table"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="952500" y="952500"/><a:ext cx="3810000" cy="740000"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}</a:tableStyleId></a:tblPr><a:tblGrid><a:gridCol w="1905000"/><a:gridCol w="1905000"/></a:tblGrid>
        <a:tr h="370000"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc></a:tr>
        <a:tr h="370000"><a:tc gridSpan="2"><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>C</a:t></a:r></a:p></a:txBody><a:tcPr><a:solidFill><a:srgbClr val="123456"/></a:solidFill></a:tcPr></a:tc><a:tc hMerge="1"><a:txBody><a:bodyPr/><a:lstStyle/><a:p/></a:txBody><a:tcPr/></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#;
        let deck = read(package(&[slide(tbl)], &[])).unwrap();
        let Kind::Table(t) = &deck.slides[0].shapes[1].kind else { panic!() };
        assert_eq!(t.cols, vec![200.0, 200.0]);
        let head = &t.rows[0].1[0];
        assert_eq!(head.fill, Fill::Solid(Color::rgb(0x4472C4)));
        let r = &head.body.paras[0].runs[0];
        assert!(r.bold && r.color.rgb == 0xFFFFFF);
        let c = &t.rows[1].1;
        assert_eq!(c[0].fill, Fill::Solid(Color::rgb(0x123456)));
        assert_eq!(c[0].span, (2, 1));
        assert!(c[1].covered);
    }

    #[test]
    fn charts_read_their_series_and_categories() {
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:autoTitleDeleted val="0"/><c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>
        <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:strRef><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Sales</c:v></c:pt></c:strCache></c:strRef></c:tx>
        <c:cat><c:strRef><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt><c:pt idx="2"><c:v>C</c:v></c:pt></c:strCache></c:strRef></c:cat>
        <c:val><c:numRef><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>1.5</c:v></c:pt><c:pt idx="2"><c:v>3</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
        <c:ser><c:idx val="1"/><c:tx><c:v>Costs</c:v></c:tx><c:spPr><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></c:spPr><c:val><c:numLit><c:ptCount val="3"/><c:pt idx="0"><c:v>2</c:v></c:pt></c:numLit></c:val></c:ser>
        <c:gapWidth val="219"/><c:axId val="1"/><c:axId val="2"/></c:barChart><c:catAx><c:axId val="1"/><c:delete val="0"/></c:catAx><c:valAx><c:axId val="2"/><c:delete val="0"/><c:majorGridlines/></c:valAx></c:plotArea><c:legend><c:legendPos val="b"/></c:legend></c:chart></c:chartSpace>"#;
        let theme = read_theme(&theme(), &HashMap::new());
        let ctx = Ctx { theme: &theme, map: HashMap::new(), slide_no: 1 };
        let c = read_chart(xml, &ctx).unwrap();
        assert_eq!(c.categories, vec!["A", "B", "C"]);
        let g = &c.groups[0];
        assert_eq!(g.kind, ChartKind::Bar { horizontal: false });
        assert!((g.gap - 2.19).abs() < 1e-6);
        assert_eq!(g.series[0].name, "Sales");
        assert_eq!(g.series[0].values, vec![Some(1.5), None, Some(3.0)]);
        assert_eq!(g.series[0].color.rgb, 0x4472C4);
        assert_eq!(g.series[1].name, "Costs");
        assert_eq!(g.series[1].color.rgb, 0xFF0000);
        assert!(c.axes.len() == 1 && c.axes[0].val.shown && c.axes[0].val.grid && c.axes[0].cat.shown);
        assert_eq!(c.legend.as_ref().unwrap().0, LegendAt::Bottom);
        assert!(c.title.is_none());
    }

    #[test]
    fn colours_take_their_modifiers() {
        assert_eq!(apply(0x4472C4, &[("lumMod".into(), 0.75)]).rgb, 0x2F5597);
        assert_eq!(apply(0x4472C4, &[("lumMod".into(), 0.2), ("lumOff".into(), 0.8)]).rgb, 0xDAE3F3);
        assert_eq!(apply(0xFFFFFF, &[("lumMod".into(), 0.85)]).rgb, 0xD9D9D9);
        let a = apply(0x000000, &[("alpha".into(), 0.5)]);
        assert!((a.a - 0.5).abs() < 1e-6);
        assert_eq!(auto_number("romanUcPeriod", 4), "IV.");
        assert_eq!(auto_number("alphaLcParenR", 28), "bb)");
        assert_eq!(auto_number("arabicParenBoth", 3), "(3)");
    }

    fn chart(xml: &str) -> Chart {
        let xml = format!(r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:plotArea>{xml}</c:plotArea></c:chart></c:chartSpace>"#);
        let theme = read_theme(&theme(), &HashMap::new());
        read_chart(&xml, &Ctx { theme: &theme, map: HashMap::new(), slide_no: 1 }).unwrap()
    }

    #[test]
    fn chart_series_have_their_own_axes_and_labels() {
        let ser = |i: usize, extra: &str| format!(r#"<c:ser><c:idx val="{i}"/>{extra}<c:val><c:numLit><c:ptCount val="1"/><c:pt idx="0"><c:v>2</c:v></c:pt></c:numLit></c:val></c:ser>"#);
        let c = chart(&format!(
            r#"<c:barChart>{}{}<c:axId val="1"/><c:axId val="2"/></c:barChart><c:lineChart>{}<c:axId val="3"/><c:axId val="4"/></c:lineChart>
            <c:catAx><c:axId val="1"/><c:scaling><c:orientation val="maxMin"/></c:scaling><c:title><c:tx><c:rich><a:p><a:r><a:t>Quarter</a:t></a:r></a:p></c:rich></c:tx></c:title><c:tickLblSkip val="3"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling><c:logBase val="10"/></c:scaling><c:majorUnit val="25"/></c:valAx>
            <c:catAx><c:axId val="3"/><c:delete val="1"/></c:catAx><c:valAx><c:axId val="4"/><c:crosses val="max"/></c:valAx>"#,
            ser(0, r#"<c:dLbls><c:dLbl><c:idx val="4"/><c:delete val="1"/></c:dLbl><c:showVal val="1"/></c:dLbls>"#),
            ser(1, ""),
            ser(2, ""),
        ));
        assert_eq!(c.groups.iter().map(|g| g.axes).collect::<Vec<_>>(), [0, 1]);
        let (a, b) = (&c.axes[0], &c.axes[1]);
        assert!(a.cat.reverse && a.cat.skip == Some(3) && a.cat.title.as_ref().unwrap().text == "Quarter");
        assert!(a.val.log == Some(10.0) && a.val.step == Some(25.0) && !a.val.crosses_max);
        assert!(!b.cat.shown && b.val.shown && b.val.crosses_max);
        let s = &c.groups[0].series;
        assert!(s[0].labels_at(0).value && !s[0].labels_at(4).value && !s[1].labels_at(0).value);
    }

    #[test]
    fn custom_paths_follow_their_guides() {
        let x = Xml::parse(r#"<custGeom><avLst><gd name="adj" fmla="val 25000"/></avLst><gdLst><gd name="mid" fmla="*/ w adj 100000"/></gdLst><rect l="mid" t="t" r="r" b="vc"/><pathLst><path fill="darken" stroke="0"><moveTo><pt x="mid" y="t"/></moveTo><lnTo><pt x="r" y="b"/></lnTo><lnTo><pt x="l" y="b"/></lnTo><close/></path></pathLst></custGeom>"#).unwrap();
        let (p, text) = custom(x.root_element(), 200.0, 100.0);
        assert_eq!(p[0].cmds[..3], [Cmd::Move(50.0, 0.0), Cmd::Line(200.0, 100.0), Cmd::Line(0.0, 100.0)]);
        assert_eq!((text, p[0].stroke, p[0].shade), ([50.0, 0.0, 200.0, 50.0], false, -0.4));
    }

    #[test]
    fn custom_paths_scale_to_the_box() {
        let x = Xml::parse(r#"<custGeom><pathLst><path w="100" h="100"><moveTo><pt x="0" y="0"/></moveTo><lnTo><pt x="100" y="0"/></lnTo><arcTo wR="50" hR="50" stAng="0" swAng="5400000"/><close/></path></pathLst></custGeom>"#).unwrap();
        let (p, _) = custom(x.root_element(), 200.0, 100.0);
        assert_eq!(p[0].cmds[1], Cmd::Line(200.0, 0.0));
        let Cmd::Cubic(.., ex, ey) = p[0].cmds[2] else { panic!() };
        assert!((ex - 100.0).abs() < 0.01 && (ey - 50.0).abs() < 0.01, "{ex},{ey}");
    }
}
