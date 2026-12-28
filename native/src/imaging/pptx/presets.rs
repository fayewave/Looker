//! PowerPoint's shapes as outlines. A shape is a list of guides (numbers worked out from its size and its yellow handles'
//! values with Office's small formula language: `*/`, `+-`, `pin`, `at2`...) and paths whose points name them. A custom
//! shape brings its own in the file (`super::model::custom`); the presets `super::model::preset` doesn't draw by hand are
//! written out here, in a short form of the same.

use std::collections::HashMap;

use super::model::{Cmd, Path, arc};

/// Office's angles: 60,000ths of a degree.
const DEGREE: f64 = 60_000.0;

/// The guides worked out so far, over the names every shape has.
pub struct Guides {
    w: f64,
    h: f64,
    named: HashMap<String, f64>,
}

impl Guides {
    pub fn new(w: f64, h: f64) -> Guides {
        Guides { w, h, named: HashMap::new() }
    }

    pub fn set(&mut self, name: &str, v: f64) {
        self.named.insert(name.to_string(), if v.is_finite() { v } else { 0.0 });
    }

    /// A number, or what a name stands for.
    pub fn get(&self, s: &str) -> f64 {
        if let Some(v) = self.named.get(s) {
            return *v;
        }
        if let Ok(v) = s.parse::<f64>() {
            return if v.is_finite() { v } else { 0.0 };
        }
        let ss = self.w.min(self.h);
        match s {
            "w" | "r" => self.w,
            "h" | "b" => self.h,
            "l" | "t" => 0.0,
            "hc" => self.w / 2.0,
            "vc" => self.h / 2.0,
            "ss" => ss,
            "ls" => self.w.max(self.h),
            "cd2" => 180.0 * DEGREE,
            "cd4" => 90.0 * DEGREE,
            "cd8" => 45.0 * DEGREE,
            "3cd4" => 270.0 * DEGREE,
            "3cd8" => 135.0 * DEGREE,
            "5cd8" => 225.0 * DEGREE,
            "7cd8" => 315.0 * DEGREE,
            // "wd2", "hd10", "ssd32": a share of a side.
            _ => {
                let share = |p: &str| s.strip_prefix(p).and_then(|n| n.parse::<f64>().ok()).filter(|n| *n > 0.0);
                share("ssd").map(|n| ss / n).or_else(|| share("wd").map(|n| self.w / n)).or_else(|| share("hd").map(|n| self.h / n)).unwrap_or(0.0)
            }
        }
    }

    /// What a formula comes to ("*/ w 1 2").
    pub fn formula(&self, f: &str) -> f64 {
        let mut parts = f.split_whitespace();
        let op = parts.next().unwrap_or("");
        let a: Vec<f64> = parts.map(|p| self.get(p)).collect();
        let v = |i: usize| a.get(i).copied().unwrap_or(0.0);
        let (x, y, z) = (v(0), v(1), v(2));
        let rad = |a: f64| (a / DEGREE).to_radians();
        let out = match op {
            "val" => x,
            "*/" => x * y / z,
            "+-" => x + y - z,
            "+/" => (x + y) / z,
            "?:" => if x > 0.0 { y } else { z },
            "abs" => x.abs(),
            "at2" => y.atan2(x).to_degrees() * DEGREE,
            "cat2" => x * z.atan2(y).cos(),
            "sat2" => x * z.atan2(y).sin(),
            "cos" => x * rad(y).cos(),
            "sin" => x * rad(y).sin(),
            "tan" => x * rad(y).tan(),
            "max" => x.max(y),
            "min" => x.min(y),
            "mod" => (x * x + y * y + z * z).sqrt(),
            "pin" => if y < x { x } else if y > z { z } else { y },
            "sqrt" => x.max(0.0).sqrt(),
            _ => 0.0,
        };
        if out.is_finite() { out } else { 0.0 }
    }
}

/// An angle as seen on an ellipse, as the angle its points are worked out from (they differ away from the axes).
fn turn_on(rx: f64, ry: f64, deg: f64) -> f64 {
    if rx <= 0.0 || ry <= 0.0 || (rx - ry).abs() < 1e-9 {
        return deg;
    }
    let a = deg.to_radians();
    let t = (rx * a.sin()).atan2(ry * a.cos()).to_degrees();
    t + 360.0 * ((deg - t) / 360.0).round()
}

/// Draws a path as its commands come, in the guides' units; `sx`, `sy` make them the box's.
pub struct Pen {
    sx: f64,
    sy: f64,
    at: (f64, f64),
    pub cmds: Vec<Cmd>,
}

impl Pen {
    pub fn new(sx: f64, sy: f64) -> Pen {
        Pen { sx, sy, at: (0.0, 0.0), cmds: Vec::new() }
    }
    fn xy(&self, p: (f64, f64)) -> (f32, f32) {
        ((p.0 * self.sx) as f32, (p.1 * self.sy) as f32)
    }
    pub fn go(&mut self, p: (f64, f64)) {
        let (x, y) = self.xy(p);
        self.cmds.push(Cmd::Move(x, y));
        self.at = p;
    }
    pub fn line(&mut self, p: (f64, f64)) {
        let (x, y) = self.xy(p);
        self.cmds.push(Cmd::Line(x, y));
        self.at = p;
    }
    pub fn cubic(&mut self, a: (f64, f64), b: (f64, f64), c: (f64, f64)) {
        let ((ax, ay), (bx, by), (cx, cy)) = (self.xy(a), self.xy(b), self.xy(c));
        self.cmds.push(Cmd::Cubic(ax, ay, bx, by, cx, cy));
        self.at = c;
    }
    pub fn quad(&mut self, c: (f64, f64), e: (f64, f64)) {
        let s = self.at;
        let k = 2.0 / 3.0;
        self.cubic((s.0 + k * (c.0 - s.0), s.1 + k * (c.1 - s.1)), (e.0 + k * (c.0 - e.0), e.1 + k * (c.1 - e.1)), e);
    }
    /// An arc of an ellipse, from where the pen is: `st` is where on the ellipse that is.
    pub fn arc(&mut self, rx: f64, ry: f64, st: f64, sw: f64) {
        let (st, sw) = (st / DEGREE, (sw / DEGREE).clamp(-360.0, 360.0));
        let (a, b) = (turn_on(rx, ry, st), turn_on(rx, ry, st + sw));
        let (cx, cy) = (self.at.0 - rx * a.to_radians().cos(), self.at.1 - ry * a.to_radians().sin());
        let ((x, y), (kx, ky)) = (self.xy((cx, cy)), self.xy((rx, ry)));
        arc(&mut self.cmds, x, y, kx, ky, a as f32, (b - a) as f32);
        self.at = (cx + rx * b.to_radians().cos(), cy + ry * b.to_radians().sin());
    }
    pub fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
}

/// Turns an outline drawn one way into its other ways round.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    AsDrawn,
    /// Left for right.
    MirrorX,
    /// Top for bottom.
    MirrorY,
    /// Across for down (drawn in a box `h × w`).
    Swap,
    SwapMirrorY,
}

impl Way {
    fn swaps(self) -> bool {
        matches!(self, Way::Swap | Way::SwapMirrorY)
    }
    fn point(self, (x, y): (f32, f32), w: f32, h: f32) -> (f32, f32) {
        match self {
            Way::AsDrawn => (x, y),
            Way::MirrorX => (w - x, y),
            Way::MirrorY => (x, h - y),
            Way::Swap => (y, x),
            Way::SwapMirrorY => (y, h - x),
        }
    }
    fn cmd(self, c: Cmd, w: f32, h: f32) -> Cmd {
        let p = |x, y| self.point((x, y), w, h);
        match c {
            Cmd::Move(x, y) => {
                let (x, y) = p(x, y);
                Cmd::Move(x, y)
            }
            Cmd::Line(x, y) => {
                let (x, y) = p(x, y);
                Cmd::Line(x, y)
            }
            Cmd::Cubic(a, b, c, d, e, f) => {
                let ((a, b), (c, d), (e, f)) = (p(a, b), p(c, d), p(e, f));
                Cmd::Cubic(a, b, c, d, e, f)
            }
            Cmd::Close => Cmd::Close,
        }
    }
}

/// One preset's outlines in a `w × h` box, and where its text goes (left, top, right, bottom). None: not one of these.
///
/// In a definition, `name = formula` is a guide (a handle's value keeps the one the file gives), `path` starts a path
/// (`fill` or `line` alone when it isn't both; a number is how much lighter, or darker, its fill is), `M L C
/// Q A Z` draw it (`A`: two radii, the angle it starts at and the one it sweeps), `text` is the text's box and `in w h` says
/// the size the following points are written for.
pub fn outline(name: &str, w: f32, h: f32, adj: &HashMap<String, f32>) -> Option<(Vec<Path>, [f32; 4])> {
    let (name, way) = match name {
        "curvedLeftArrow" => ("curvedRightArrow", Way::MirrorX),
        "curvedDownArrow" => ("curvedRightArrow", Way::Swap),
        "curvedUpArrow" => ("curvedRightArrow", Way::SwapMirrorY),
        "rightBrace" => ("leftBrace", Way::MirrorX),
        "rightBracket" => ("leftBracket", Way::MirrorX),
        "ribbon2" => ("ribbon", Way::MirrorY),
        "leftArrowCallout" => ("rightArrowCallout", Way::MirrorX),
        "downArrowCallout" => ("rightArrowCallout", Way::Swap),
        "upArrowCallout" => ("rightArrowCallout", Way::SwapMirrorY),
        n => (n, Way::AsDrawn),
    };
    let def = DEFS.iter().find(|d| d.0 == name)?.1;
    let (dw, dh) = if way.swaps() { (h, w) } else { (w, h) };
    let mut g = Guides::new(dw as f64, dh as f64);
    let mut paths: Vec<Path> = Vec::new();
    let mut text = [0.0, 0.0, dw, dh];
    let mut scale = (1.0, 1.0);
    let mut pen = Pen::new(1.0, 1.0);
    let mut look: Option<Path> = None;
    let mut finish = |pen: &mut Pen, look: &mut Option<Path>| {
        if let Some(mut p) = look.take() {
            p.cmds = std::mem::take(&mut pen.cmds).into_iter().map(|c| way.cmd(c, w, h)).collect();
            paths.push(p);
        }
    };
    for line in def.lines().flat_map(|l| l.split(';')).map(str::trim).filter(|l| !l.is_empty()) {
        if let Some((name, f)) = line.split_once('=') {
            let name = name.trim();
            // A handle's value: the file's, else the usual one.
            let given = f.trim().parse::<f64>().ok().map(|usual| adj.get(name).map_or(usual, |v| *v as f64));
            let v = given.unwrap_or_else(|| g.formula(f.trim()));
            g.set(name, v);
            continue;
        }
        let mut words = line.split_whitespace();
        let what = words.next().unwrap_or("");
        if what == "path" {
            finish(&mut pen, &mut look);
            let mut p = Path { cmds: Vec::new(), fill: true, stroke: true, shade: 0.0 };
            for w in words {
                match w {
                    "fill" => p.stroke = false,
                    "line" => p.fill = false,
                    n => p.shade = n.parse().unwrap_or(0.0),
                }
            }
            pen = Pen::new(scale.0, scale.1);
            look = Some(p);
            continue;
        }
        let v: Vec<f64> = words.map(|w| g.get(w)).collect();
        let pts: Vec<(f64, f64)> = v.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        match (what, pts.len()) {
            ("in", 1) => {
                finish(&mut pen, &mut look);
                scale = (dw as f64 / pts[0].0, dh as f64 / pts[0].1);
                pen = Pen::new(scale.0, scale.1);
            }
            ("text", 2) => text = [pts[0].0 as f32, pts[0].1 as f32, pts[1].0 as f32, pts[1].1 as f32],
            ("M", 1) => pen.go(pts[0]),
            ("L", _) => pts.iter().for_each(|p| pen.line(*p)),
            ("C", 3) => pen.cubic(pts[0], pts[1], pts[2]),
            ("Q", 2) => pen.quad(pts[0], pts[1]),
            ("A", 2) => pen.arc(v[0], v[1], v[2], v[3]),
            ("Z", _) => pen.close(),
            _ => debug_assert!(false, "{name}: {line}"),
        }
    }
    finish(&mut pen, &mut look);
    let (a, b) = (way.point((text[0], text[1]), w, h), way.point((text[2], text[3]), w, h));
    Some((paths, [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]))
}

/// Where a callout's tail leaves its sides: shared by the two rectangles.
macro_rules! wedge {
    ($rest:literal) => {
        concat!(
            "adj1 = -20833; adj2 = 62500
            dx = */ w adj1 100000; dy = */ h adj2 100000; px = +- hc dx 0; py = +- vc dy 0
            dq = */ dx h w; ady = abs dy; adq = abs dq; dz = +- ady 0 adq
            xg1 = ?: dx 7 2; xg2 = ?: dx 10 5; x1 = */ w xg1 12; x2 = */ w xg2 12
            yg1 = ?: dy 7 2; yg2 = ?: dy 10 5; y1 = */ h yg1 12; y2 = */ h yg2 12
            t1 = ?: dx l px; xl = ?: dz l t1; t2 = ?: dy x1 px; xt = ?: dz t2 x1
            t3 = ?: dx px r; xr = ?: dz r t3; t4 = ?: dy px x1; xb = ?: dz t4 x1
            t5 = ?: dx y1 py; yl = ?: dz y1 t5; t6 = ?: dy t py; yt = ?: dz t6 t
            t7 = ?: dx py y1; yr = ?: dz y1 t7; t8 = ?: dy py b; yb = ?: dz t8 b\n",
            $rest
        )
    };
}

/// The cloud's outline, then the bumps' inner edges.
macro_rules! cloud {
    () => {
        "in 43200 43200
        path; M 3900 14370; A 6753 9190 -11429249 7426832; A 5333 7267 -8646143 5396714; A 4365 5945 -8748475 5983381
        A 4857 6595 -7859164 7034504; A 5333 7273 -4722533 6541615; A 6775 9220 -2776035 7816140; A 5785 7867 37501 6842000
        A 6752 9215 1347096 6910353; A 7720 10543 3974558 4542661; A 4360 5918 -16496525 8804134; A 4345 5945 -14809710 9151131; Z
        path line; M 4693 26177; A 4345 5945 5204520 1585770; M 6928 34899; A 4360 5918 4416628 686848
        M 16478 39090; A 6752 9215 8257449 844866; M 28827 34751; A 6752 9215 387196 959901
        M 34129 22954; A 5785 7867 -4217541 4255042; M 41798 15354; A 5333 7273 1819082 1665090
        M 38324 5426; A 4857 6595 -824660 891534; M 29078 3952; A 4857 6595 -8950887 1091722
        M 22141 4720; A 4365 5945 -9809656 1061181; M 14000 5192; A 6753 9190 -4002417 739161; M 4127 15789; A 6753 9190 9459261 711490"
    };
}
const DEFS: &[(&str, &str)] = &[
    // Braces and brackets.
    (
        "leftBrace",
        "adj1 = 8333; adj2 = 50000
        a2 = pin 0 adj2 100000; q1 = +- 100000 0 a2; q2 = min q1 a2; q3 = */ q2 1 2; m1 = */ q3 h ss; a1 = pin 0 adj1 m1
        y1 = */ ss a1 100000; y3 = */ h a2 100000; y2 = +- y3 0 y1; y4 = +- y3 y1 0; y5 = +- b 0 y1; ccw = +- 0 0 cd4
        path fill; M r b; A wd2 y1 cd4 cd4; L hc y4; A wd2 y1 0 ccw; A wd2 y1 cd4 ccw; L hc y1; A wd2 y1 cd2 cd4; Z
        path line; M r b; A wd2 y1 cd4 cd4; L hc y4; A wd2 y1 0 ccw; A wd2 y1 cd4 ccw; L hc y1; A wd2 y1 cd2 cd4",
    ),
    (
        "bracePair",
        "adj = 8333; a = pin 0 adj 25000; x1 = */ ss a 100000; x2 = */ ss a 50000; x3 = +- r 0 x2; x4 = +- r 0 x1
        y2 = +- vc 0 x1; y3 = +- vc x1 0; y4 = +- b 0 x1; ccw = +- 0 0 cd4
        path fill; M x2 b; A x1 x1 cd4 cd4; L x1 y3; A x1 x1 0 ccw; A x1 x1 cd4 ccw; L x1 x1; A x1 x1 cd2 cd4
        L x3 t; A x1 x1 3cd4 cd4; L x4 y2; A x1 x1 cd2 ccw; A x1 x1 3cd4 ccw; L x4 y4; A x1 x1 0 cd4; Z
        path line; M x2 b; A x1 x1 cd4 cd4; L x1 y3; A x1 x1 0 ccw; A x1 x1 cd4 ccw; L x1 x1; A x1 x1 cd2 cd4
        M x3 t; A x1 x1 3cd4 cd4; L x4 y2; A x1 x1 cd2 ccw; A x1 x1 3cd4 ccw; L x4 y4; A x1 x1 0 cd4
        i1 = */ x1 29289 100000; ir = +- r 0 x1; ib = +- b 0 i1; text x1 i1 ir ib",
    ),
    (
        "leftBracket",
        "adj = 8333; m = */ 50000 h ss; a = pin 0 adj m; y1 = */ ss a 100000; y2 = +- b 0 y1
        path fill; M r b; A w y1 cd4 cd4; L l y1; A w y1 cd2 cd4; Z
        path line; M r b; A w y1 cd4 cd4; L l y1; A w y1 cd2 cd4",
    ),
    (
        "bracketPair",
        "adj = 16667; a = pin 0 adj 50000; x1 = */ ss a 100000; x2 = +- r 0 x1; y2 = +- b 0 x1
        path fill; M l x1; A x1 x1 cd2 cd4; L x2 t; A x1 x1 3cd4 cd4; L r y2; A x1 x1 0 cd4; L x1 b; A x1 x1 cd4 cd4; Z
        path line; M x1 b; A x1 x1 cd4 cd4; L l x1; A x1 x1 cd2 cd4; M x2 t; A x1 x1 3cd4 cd4; L r y2; A x1 x1 0 cd4
        i = */ x1 29289 100000; ir = +- r 0 i; ib = +- b 0 i; text i i ir ib",
    ),
    // Arrows.
    (
        "upDownArrow",
        "adj1 = 50000; adj2 = 50000; m2 = */ 50000 h ss; a1 = pin 0 adj1 100000; a2 = pin 0 adj2 m2
        y2 = */ ss a2 100000; y3 = +- b 0 y2; d = */ w a1 200000; x1 = +- hc 0 d; x2 = +- hc d 0
        path; M l y2; L hc t r y2 x2 y2 x2 y3 r y3 hc b l y3 x1 y3 x1 y2; Z
        text x1 t x2 b",
    ),
    (
        "bentArrow",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; adj4 = 43750
        a2 = pin 0 adj2 50000; m1 = */ a2 2 1; a1 = pin 0 adj1 m1; a3 = pin 0 adj3 50000
        th = */ ss a1 100000; aw2 = */ ss a2 100000; th2 = */ th 1 2; dh2 = +- aw2 0 th2; ah = */ ss a3 100000
        bw = +- r 0 ah; bh = +- b 0 dh2; bs = min bw bh; m4 = */ 100000 bs ss; a4 = pin 0 adj4 m4
        bd = */ ss a4 100000; bd3 = +- bd 0 th; bd2 = max bd3 0; x3 = +- th bd2 0; x4 = +- r 0 ah
        y3 = +- dh2 th 0; y4 = +- y3 dh2 0; y5 = +- dh2 bd 0; ccw = +- 0 0 cd4
        path; M l b; L l y5; A bd bd cd2 cd4; L x4 dh2 x4 t r aw2 x4 y4 x4 y3 x3 y3; A bd2 bd2 3cd4 ccw; L th b; Z",
    ),
    (
        "uturnArrow",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; adj4 = 43750; adj5 = 75000
        a2 = pin 0 adj2 25000; m1 = */ a2 2 1; a1 = pin 0 adj1 m1; q2 = */ a1 ss h; q3 = +- 100000 0 q2; m3 = */ q3 h ss
        a3 = pin 0 adj3 m3; q1 = +- a3 a1 0; n5 = */ q1 ss h; a5 = pin n5 adj5 100000
        th = */ ss a1 100000; aw2 = */ ss a2 100000; th2 = */ th 1 2; dh2 = +- aw2 0 th2; y5 = */ h a5 100000
        ah = */ ss a3 100000; y4 = +- y5 0 ah; x9 = +- r 0 dh2; bw = */ x9 1 2; bs = min bw y4; m4 = */ bs 100000 ss
        a4 = pin 0 adj4 m4; bd = */ ss a4 100000; bd3 = +- bd 0 th; bd2 = max bd3 0; x3 = +- th bd2 0
        x8 = +- r 0 aw2; x6 = +- x8 0 aw2; x7 = +- x6 dh2 0; x4 = +- x9 0 bd; x5 = +- x7 0 bd2; ccw = +- 0 0 cd4
        path; M l b; L l bd; A bd bd cd2 cd4; L x4 t; A bd bd 3cd4 cd4; L x9 y4 r y4 x8 y5 x6 y4 x7 y4 x7 x3
        A bd2 bd2 0 ccw; L x3 th; A bd2 bd2 3cd4 ccw; L th b; Z",
    ),
    (
        "bentUpArrow",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; a1 = pin 0 adj1 50000; a2 = pin 0 adj2 50000; a3 = pin 0 adj3 50000
        y1 = */ ss a3 100000; d1 = */ ss a2 50000; x1 = +- r 0 d1; d3 = */ ss a2 100000; x3 = +- r 0 d3
        d2 = */ ss a1 200000; x2 = +- x3 0 d2; x4 = +- x3 d2 0; e = */ ss a1 100000; y2 = +- b 0 e
        path; M l y2; L x2 y2 x2 y1 x1 y1 x3 t r y1 x4 y1 x4 b l b; Z
        text l y2 x4 b",
    ),
    (
        "leftUpArrow",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; a2 = pin 0 adj2 50000; m1 = */ a2 2 1; a1 = pin 0 adj1 m1
        m3 = +- 100000 0 m1; a3 = pin 0 adj3 m3; x1 = */ ss a3 100000; d2 = */ ss a2 50000; x2 = +- r 0 d2; y2 = +- b 0 d2
        d4 = */ ss a2 100000; x4 = +- r 0 d4; y4 = +- b 0 d4; d3 = */ ss a1 200000; x3 = +- x4 0 d3; x5 = +- x4 d3 0
        y3 = +- y4 0 d3; y5 = +- y4 d3 0
        path; M l y4; L x1 y2 x1 y3 x3 y3 x3 x1 x2 x1 x4 t r x1 x5 x1 x5 y5 x1 y5 x1 b; Z",
    ),
    (
        "leftRightUpArrow",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; a2 = pin 0 adj2 50000; m1 = */ a2 2 1; a1 = pin 0 adj1 m1
        q1 = +- 100000 0 m1; m3 = */ q1 1 2; a3 = pin 0 adj3 m3; x1 = */ ss a3 100000; d2 = */ ss a2 100000
        x2 = +- hc 0 d2; x5 = +- hc d2 0; d3 = */ ss a1 200000; x3 = +- hc 0 d3; x4 = +- hc d3 0; x6 = +- r 0 x1
        e2 = */ ss a2 50000; y2 = +- b 0 e2; y4 = +- b 0 d2; y3 = +- y4 0 d3; y5 = +- y4 d3 0
        path; M l y4; L x1 y2 x1 y3 x3 y3 x3 x1 x2 x1 hc t x5 x1 x4 x1 x4 y3 x6 y3 x6 y2 r y4 x6 b x6 y5 x1 y5 x1 b; Z",
    ),
    (
        "quadArrow",
        "adj1 = 22500; adj2 = 22500; adj3 = 22500; a2 = pin 0 adj2 50000; m1 = */ a2 2 1; a1 = pin 0 adj1 m1
        q1 = +- 100000 0 m1; m3 = */ q1 1 2; a3 = pin 0 adj3 m3; x1 = */ ss a3 100000; d2 = */ ss a2 100000
        x2 = +- hc 0 d2; x5 = +- hc d2 0; d3 = */ ss a1 200000; x3 = +- hc 0 d3; x4 = +- hc d3 0; x6 = +- r 0 x1
        y2 = +- vc 0 d2; y5 = +- vc d2 0; y3 = +- vc 0 d3; y4 = +- vc d3 0; y6 = +- b 0 x1
        path; M l vc; L x1 y2 x1 y3 x3 y3 x3 x1 x2 x1 hc t x5 x1 x4 x1 x4 y3 x6 y3 x6 y2 r vc x6 y5 x6 y4 x4 y4 x4 y6 x5 y6 hc b
        L x2 y6 x3 y6 x3 y4 x1 y4 x1 y5; Z",
    ),
    (
        "stripedRightArrow",
        "adj1 = 50000; adj2 = 50000; m2 = */ 84375 w ss; a1 = pin 0 adj1 100000; a2 = pin 0 adj2 m2
        x4 = */ ss 5 32; d5 = */ ss a2 100000; x5 = +- r 0 d5; d = */ h a1 200000; y1 = +- vc 0 d; y2 = +- vc d 0
        path; M l y1; L ssd32 y1 ssd32 y2 l y2; Z; M ssd16 y1; L ssd8 y1 ssd8 y2 ssd16 y2; Z
        M x4 y1; L x5 y1 x5 t r vc x5 b x5 y2 x4 y2; Z
        text x4 y1 r y2",
    ),
    (
        "notchedRightArrow",
        "adj1 = 50000; adj2 = 50000; m2 = */ 100000 w ss; a1 = pin 0 adj1 100000; a2 = pin 0 adj2 m2
        d2 = */ ss a2 100000; x2 = +- r 0 d2; d = */ h a1 200000; y1 = +- vc 0 d; y2 = +- vc d 0; x1 = */ d d2 hd2
        path; M l y1; L x2 y1 x2 t r vc x2 b x2 y2 l y2 x1 vc; Z
        text x1 y1 r y2",
    ),
    // A band bent round: its far half is the near one a little further down.
    (
        "curvedRightArrow",
        "adj1 = 25000; adj2 = 50000; adj3 = 25000; m2 = */ 50000 h ss; a2 = pin 0 adj2 m2; a1 = pin 0 adj1 a2
        th = */ ss a1 100000; aw = */ ss a2 100000; q1 = +/ th aw 4; hR = +- hd2 0 q1
        q7 = */ hR 2 1; q8 = */ q7 q7 1; q9 = */ th th 1; q10 = +- q8 0 q9; q11 = sqrt q10; in = */ q11 w q7
        m3 = */ 100000 in ss; a3 = pin 0 adj3 m3; ah = */ ss a3 100000; y3 = +- hR th 0
        q2 = */ w w 1; q3 = */ ah ah 1; q4 = +- q2 0 q3; q5 = sqrt q4; dy = */ q5 hR w; y5 = +- hR dy 0; y7 = +- y3 dy 0
        q6 = +- aw 0 th; dh = */ q6 1 2; y4 = +- y5 0 dh; y8 = +- y7 dh 0; aw2 = */ aw 1 2; y6 = +- b 0 aw2; x1 = +- r 0 ah
        sw = at2 ah dy; msw = +- 0 0 sw; st = +- cd2 0 sw; th2 = */ th 1 2; up = at2 in th2; from = +- cd2 up 0; back = +- cd4 0 up
        x = +- r 0 in; y = +/ hR y3 2; mup = +- 0 0 up
        path -0.2 fill; M x y; A w hR from back; L r t; A w hR 3cd4 -5400000; L l y3; A w hR cd2 up; Z
        path fill 0; M l hR; A w hR cd2 msw; L x1 y4 r y6 x1 y8 x1 y7; A w hR st sw; Z
        path line; M l hR; A w hR cd2 msw; L x1 y4 r y6 x1 y8 x1 y7; A w hR st sw; L l hR; A w hR cd2 cd4; L r th
        behind = +- up 0 cd4; A w hR 3cd4 behind",
    ),
    (
        "rightArrowCallout",
        "adj1 = 25000; adj2 = 25000; adj3 = 25000; adj4 = 64977; m2 = */ 50000 h ss; a2 = pin 0 adj2 m2; m1 = */ a2 2 1
        a1 = pin 0 adj1 m1; m3 = */ 100000 w ss; a3 = pin 0 adj3 m3; q2 = */ a3 ss w; m4 = +- 100000 0 q2; a4 = pin 0 adj4 m4
        d1 = */ ss a2 100000; d2 = */ ss a1 200000; y1 = +- vc 0 d1; y2 = +- vc 0 d2; y3 = +- vc d2 0; y4 = +- vc d1 0
        d3 = */ ss a3 100000; x3 = +- r 0 d3; x2 = */ w a4 100000
        path; M l t; L x2 t x2 y2 x3 y2 x3 y1 r vc x3 y4 x3 y3 x2 y3 x2 b l b; Z
        text l t x2 b",
    ),
    // Solids.
    (
        "cube",
        "adj = 25000; a = pin 0 adj 100000; y1 = */ ss a 100000; y4 = +- b 0 y1; x4 = +- r 0 y1
        path fill 0; M l y1; L x4 y1 x4 b l b; Z
        path fill -0.2; M x4 y1; L r t r y4 x4 b; Z
        path fill 0.2; M l y1; L y1 t r t x4 y1; Z
        path line; M l y1; L y1 t r t r y4 x4 b l b; Z; M l y1; L x4 y1 r t; M x4 y1; L x4 b
        text l y1 x4 b",
    ),
    (
        "can",
        "adj = 25000; m = */ 50000 h ss; a = pin 0 adj m; y1 = */ ss a 200000; y2 = +- y1 y1 0; y3 = +- b 0 y1
        path fill 0; M l y1; A wd2 y1 cd2 -10800000; L r y3; A wd2 y1 0 cd2; Z
        path fill 0.4; M l y1; A wd2 y1 cd2 21600000; Z
        path line; M r y1; A wd2 y1 0 cd2; A wd2 y1 cd2 cd2; L r y3; A wd2 y1 0 cd2; L l y1
        text l y2 r y3",
    ),
    (
        "bevel",
        "adj = 12500; a = pin 0 adj 50000; x1 = */ ss a 100000; x2 = +- r 0 x1; y2 = +- b 0 x1
        path fill 0; M x1 x1; L x2 x1 x2 y2 x1 y2; Z
        path fill 0.2; M l t; L r t x2 x1 x1 x1; Z
        path fill -0.2; M l b; L x1 y2 x2 y2 r b; Z
        path fill 0.4; M l t; L x1 x1 x1 y2 l b; Z
        path fill -0.4; M r t; L r b x2 y2 x2 x1; Z
        path line; M l t; L r t r b l b; Z; M x1 x1; L x2 x1 x2 y2 x1 y2; Z
        M l t; L x1 x1; M l b; L x1 y2; M r t; L x2 x1; M r b; L x2 y2
        text x1 x1 x2 y2",
    ),
    (
        "foldedCorner",
        "adj = 16667; a = pin 0 adj 50000; d2 = */ ss a 100000; d1 = */ d2 1 5; x1 = +- r 0 d2; x2 = +- x1 d1 0
        y2 = +- b 0 d2; y1 = +- y2 d1 0
        path fill 0; M l t; L r t r y2 x1 b l b; Z
        path fill -0.2; M x1 b; L x2 y1 r y2; Z
        path line; M x1 b; L x2 y1 r y2 x1 b l b l t r t r y2
        text l t r y2",
    ),
    // Symbols.
    (
        "sun",
        // Eight rays round a circle; every length is a share of the box.
        "adj = 25000; a = pin 12500 adj 46875; g0 = +- 50000 0 a; g1 = */ g0 30274 32768; g2 = */ g0 12540 32768
        g5 = +- 50000 0 g1; g6 = +- 50000 0 g2; g7 = */ g0 23170 32768; g8 = +- 50000 g7 0; g9 = +- 50000 0 g7
        g10 = */ g5 3 4; g11 = */ g6 3 4; g12 = +- g10 3662 0; g13 = +- g11 3662 0; g14 = +- g11 12500 0
        g15 = +- 100000 0 g10; g16 = +- 100000 0 g12; g17 = +- 100000 0 g13; g18 = +- 100000 0 g14
        tl = */ w g9 100000; tt = */ h g9 100000; tr = */ w g8 100000; tb = */ h g8 100000; text tl tt tr tb
        p1 = */ 18436 100000 21600; p2 = */ 3163 100000 21600
        in 100000 100000
        path; M 100000 50000; L g15 g18 g15 g14; Z; M p1 p2; L g16 g13 g17 g12; Z; M 50000 0; L g18 g10 g14 g10; Z
        M p2 p2; L g13 g12 g12 g13; Z; M 0 50000; L g10 g14 g10 g18; Z; M p2 p1; L g12 g17 g13 g16; Z
        M 50000 100000; L g14 g15 g18 g15; Z; M p1 p1; L g17 g16 g16 g17; Z; M a 50000; A g0 g0 cd2 21600000; Z",
    ),
    (
        "moon",
        // The inner edge is the circle through both tips and the point the handle sets.
        "adj = 50000; a = pin 0 adj 87500; aa = */ a a 100000; n = +- 200000 0 aa; q = */ a 2 1; d = +- 200000 0 q
        c = */ 100000 n d; rho = +- c 0 a; rx = */ w rho 100000; ry = */ hd2 rho 100000
        ex = */ w c 100000; dx = +- r 0 ex; mh = +- 0 0 hd2; st = at2 dx mh; en = at2 dx hd2; s2 = +- en 0 st; full = +- s2 0 21600000
        sw = ?: s2 full s2
        path; M r b; A w hd2 cd4 cd2; A rx ry st sw; Z
        x = */ w a 100000; tl = */ w 12500 100000; tt = */ h 25000 100000; tb = */ h 75000 100000; text tl tt x tb",
    ),
    (
        "smileyFace",
        "adj = 4653; a = pin -4653 adj 4653; x1 = */ w 4969 21699; x2 = */ w 6215 21600; x3 = */ w 13135 21600
        x4 = */ w 16640 21600; y1 = */ h 7570 21600; y3 = */ h 16515 21600; d2 = */ h a 100000; y2 = +- y3 0 d2; y4 = +- y3 d2 0
        d3 = */ h a 50000; y5 = +- y4 d3 0; wR = */ w 1125 21600; hR = */ h 1125 21600
        path fill 0; M l vc; A wd2 hd2 cd2 21600000; Z
        path -0.2; M x2 y1; A wR hR cd2 21600000; Z; M x3 y1; A wR hR cd2 21600000; Z
        path line; M x1 y2; Q hc y5 x4 y2
        path line; M l vc; A wd2 hd2 cd2 21600000; Z
        il = */ w 14645 100000; it = */ h 14645 100000; ir = +- r 0 il; ib = +- b 0 it; text il it ir ib",
    ),
    (
        "noSmoking",
        "adj = 18750; a = pin 0 adj 50000; dr = */ ss a 100000; iw = +- wd2 0 dr; ih = +- hd2 0 dr; ang = at2 w h
        ct = cos ih ang; st = sin iw ang; m = mod ct st 0; n = */ iw ih m; dr2 = */ dr 1 2; da = at2 n dr2; da2 = */ da 2 1
        sw = +- -10800000 da2 0; s1 = +- ang 0 da; s2 = +- s1 0 cd2; c1 = cos ih s1; t1 = sin iw s1; m1 = mod c1 t1 0; n1 = */ iw ih m1
        dx = cos n1 s1; dy = sin n1 s1; x1 = +- hc dx 0; y1 = +- vc dy 0; x2 = +- hc 0 dx; y2 = +- vc 0 dy
        path; M l vc; A wd2 hd2 cd2 21600000; Z; M x1 y1; A iw ih s1 sw; Z; M x2 y2; A iw ih s2 sw; Z
        il = */ w 14645 100000; it = */ h 14645 100000; ir = +- r 0 il; ib = +- b 0 it; text il it ir ib",
    ),
    (
        "lightningBolt",
        "il = */ w 8757 21600; it = */ h 7437 21600; ir = */ w 13917 21600; ib = */ h 14277 21600; text il it ir ib
        in 21600 21600
        path; M 8472 0; L 12860 6080 11050 6797 16577 12007 14767 12877 21600 21600 10012 14915 12222 13987 5022 9705 7602 8382 0 3890; Z",
    ),
    (
        "plaque",
        "adj = 16667; a = pin 0 adj 50000; x1 = */ ss a 100000; x2 = +- r 0 x1; y2 = +- b 0 x1; ccw = +- 0 0 cd4
        path; M l x1; A x1 x1 cd4 ccw; L x2 t; A x1 x1 cd2 ccw; L r y2; A x1 x1 3cd4 ccw; L x1 b; A x1 x1 0 ccw; Z
        i = */ x1 70711 100000; ir = +- r 0 i; ib = +- b 0 i; text i i ir ib",
    ),
    (
        "teardrop",
        "adj = 100000; a = pin 0 adj 200000; tw = */ wd2 141421 100000; th = */ hd2 141421 100000; sw = */ tw a 100000; sh = */ th a 100000
        dx = cos sw 2700000; dy = sin sh 2700000; x1 = +- hc dx 0; y1 = +- vc 0 dy; x2 = +/ hc x1 2; y2 = +/ vc y1 2
        path; M l vc; A wd2 hd2 cd2 cd4; Q x2 t x1 y1; Q r y2 r vc; A wd2 hd2 0 cd4; A wd2 hd2 cd4 cd4; Z
        il = */ w 14645 100000; it = */ h 14645 100000; ir = +- r 0 il; ib = +- b 0 it; text il it ir ib",
    ),
    (
        "halfFrame",
        "adj1 = 33333; adj2 = 33333; m2 = */ 100000 w ss; a2 = pin 0 adj2 m2; x1 = */ ss a2 100000; g1 = */ h x1 w; g2 = +- h 0 g1
        m1 = */ 100000 g2 ss; a1 = pin 0 adj1 m1; y1 = */ ss a1 100000; d2 = */ y1 w h; x2 = +- r 0 d2; e2 = */ x1 h w; y2 = +- b 0 e2
        path; M l t; L r t x2 y1 x1 y1 x1 y2 l b; Z",
    ),
    (
        "corner",
        "adj1 = 50000; adj2 = 50000; m1 = */ 100000 h ss; m2 = */ 100000 w ss; a1 = pin 0 adj1 m1; a2 = pin 0 adj2 m2
        x1 = */ ss a2 100000; d = */ ss a1 100000; y1 = +- b 0 d
        path; M l t; L x1 t x1 y1 r y1 r b l b; Z",
    ),
    ("diagStripe", "adj = 50000; a = pin 0 adj 100000; x2 = */ w a 100000; y2 = */ h a 100000; path; M l y2; L x2 t r t l b; Z"),
    (
        "wave",
        "adj1 = 12500; adj2 = 0; a1 = pin 0 adj1 20000; a2 = pin -10000 adj2 10000; y1 = */ h a1 100000; d2 = */ y1 10 3
        y2 = +- y1 0 d2; y3 = +- y1 d2 0; y4 = +- b 0 y1; y5 = +- y4 0 d2; y6 = +- y4 d2 0; of = */ w a2 50000
        e2 = ?: of 0 of; x2 = +- l 0 e2; e5 = ?: of of 0; x5 = +- r 0 e5; d3 = +/ e2 x5 3; x3 = +- x2 d3 0; x4 = +/ x3 x5 2
        x6 = +- l e5 0; x10 = +- r e2 0; x7 = +- x6 d3 0; x8 = +/ x7 x10 2
        path; M x2 y1; C x3 y2 x4 y3 x5 y1; L x10 y4; C x8 y6 x7 y5 x6 y4; Z
        it = */ y1 2 1; ib = +- b 0 it; text l it r ib",
    ),
    (
        "doubleWave",
        "adj1 = 6250; adj2 = 0; a1 = pin 0 adj1 12500; a2 = pin -10000 adj2 10000; y1 = */ h a1 100000; d2 = */ y1 10 3
        y2 = +- y1 0 d2; y3 = +- y1 d2 0; y4 = +- b 0 y1; y5 = +- y4 0 d2; y6 = +- y4 d2 0; of = */ w a2 50000
        e2 = ?: of 0 of; x2 = +- l 0 e2; e8 = ?: of of 0; x8 = +- r 0 e8; d3 = +/ e2 x8 6; x3 = +- x2 d3 0; x4 = +- x3 d3 0
        x5 = +/ x2 x8 2; x6 = +- x5 d3 0; x7 = +/ x6 x8 2; x9 = +- l e8 0; x15 = +- r e2 0; x10 = +- x9 d3 0; x11 = +- x10 d3 0
        x12 = +/ x9 x15 2; x13 = +- x12 d3 0; x14 = +/ x13 x15 2
        path; M x2 y1; C x3 y2 x4 y3 x5 y1; C x6 y2 x7 y3 x8 y1; L x15 y4; C x14 y6 x13 y5 x12 y4; C x11 y6 x10 y5 x9 y4; Z",
    ),
    (
        "ribbon",
        "adj1 = 16667; adj2 = 50000; a1 = pin 0 adj1 33333; a2 = pin 25000 adj2 75000; x10 = +- r 0 wd8; d2 = */ w a2 200000
        x2 = +- hc 0 d2; x9 = +- hc d2 0; x3 = +- x2 wd32 0; x8 = +- x9 0 wd32; x5 = +- x2 wd8 0; x6 = +- x9 0 wd8
        x4 = +- x5 0 wd32; x7 = +- x6 wd32 0; y1 = */ h a1 200000; y2 = */ h a1 100000; y4 = +- b 0 y2; y3 = */ y4 1 2
        hR = */ h a1 400000; y5 = +- b 0 hR; y6 = +- y2 0 hR; ccw = +- 0 0 cd4
        path fill 0; M l t; L x4 t; A wd32 hR 3cd4 cd2; L x3 y1; A wd32 hR 3cd4 -10800000; L x8 y2; A wd32 hR cd4 -10800000
        L x7 y1; A wd32 hR cd4 cd2; L r t x10 y3 r y4 x9 y4 x9 y5; A wd32 hR 0 cd4; L x3 b; A wd32 hR cd4 cd4; L x2 y4 l y4 wd8 y3; Z
        path fill -0.2; M x5 hR; A wd32 hR 0 cd4; L x3 y1; A wd32 hR 3cd4 -10800000; L x5 y2; Z
        M x6 hR; A wd32 hR cd2 ccw; L x8 y1; A wd32 hR 3cd4 cd2; L x6 y2; Z
        path line; M l t; L x4 t; A wd32 hR 3cd4 cd2; L x3 y1; A wd32 hR 3cd4 -10800000; L x8 y2; A wd32 hR cd4 -10800000
        L x7 y1; A wd32 hR cd4 cd2; L r t x10 y3 r y4 x9 y4 x9 y5; A wd32 hR 0 cd4; L x3 b; A wd32 hR cd4 cd4; L x2 y4 l y4 wd8 y3; Z
        M x5 hR; L x5 y2; M x6 y2; L x6 hR; M x2 y4; L x2 y6; M x9 y6; L x9 y4
        text x2 y2 x9 b",
    ),
    // Equation shapes.
    (
        "mathPlus",
        "adj1 = 23520; a1 = pin 0 adj1 73490; d1 = */ w 73490 200000; e1 = */ h 73490 200000; d2 = */ ss a1 200000
        x1 = +- hc 0 d1; x2 = +- hc 0 d2; x3 = +- hc d2 0; x4 = +- hc d1 0; y1 = +- vc 0 e1; y2 = +- vc 0 d2; y3 = +- vc d2 0; y4 = +- vc e1 0
        path; M x1 y2; L x2 y2 x2 y1 x3 y1 x3 y2 x4 y2 x4 y3 x3 y3 x3 y4 x2 y4 x2 y3 x1 y3; Z
        text x1 y2 x4 y3",
    ),
    (
        "mathMinus",
        "adj1 = 23520; a1 = pin 0 adj1 100000; d = */ h a1 200000; e = */ w 73490 200000
        y1 = +- vc 0 d; y2 = +- vc d 0; x1 = +- hc 0 e; x2 = +- hc e 0
        path; M x1 y1; L x2 y1 x2 y2 x1 y2; Z
        text x1 y1 x2 y2",
    ),
    (
        "mathMultiply",
        "adj1 = 23520; a1 = pin 0 adj1 51965; th = */ ss a1 100000; a = at2 w h; sa = sin 1 a; ca = cos 1 a; ta = tan 1 a
        dl = mod w h 0; rw = */ dl 51965 100000; lM = +- dl 0 rw; xM = */ ca lM 2; yM = */ sa lM 2; dx = */ sa th 2; dy = */ ca th 2
        xA = +- xM 0 dx; yA = +- yM dy 0; xB = +- xM dx 0; yB = +- yM 0 dy; q = +- hc 0 xB; p = */ q ta 1; yC = +- p yB 0
        xD = +- r 0 xB; xE = +- r 0 xA; f = +- vc 0 yA; g = */ f 1 ta; xF = +- xE 0 g; xL = +- xA g 0
        yG = +- b 0 yA; yH = +- b 0 yB; yI = +- b 0 yC
        path; M xA yA; L xB yB hc yC xD yB xE yA xF vc xE yG xD yH hc yI xB yH xA yG xL vc; Z",
    ),
    (
        "mathDivide",
        "adj1 = 23520; adj2 = 5880; adj3 = 11760; a1 = pin 1000 adj1 36745; m = +- 0 0 a1; mh = +/ 73490 m 4; mw = */ 36745 w h
        m3 = min mh mw; a3 = pin 1000 adj3 m3; q = */ -4 a3 1; m2 = +- 73490 q a1; a2 = pin 0 adj2 m2
        d1 = */ h a1 200000; yg = */ h a2 100000; rad = */ h a3 100000; dx = */ w 73490 200000
        y3 = +- vc 0 d1; y4 = +- vc d1 0; o = +- yg rad 0; y2 = +- y3 0 o; y5 = +- b 0 y2; x1 = +- hc 0 dx; x3 = +- hc dx 0; x2 = +- hc 0 rad
        path; M x2 y2; A rad rad cd2 21600000; Z; M x2 y5; A rad rad cd2 21600000; Z; M x1 y3; L x3 y3 x3 y4 x1 y4; Z",
    ),
    (
        "mathEqual",
        "adj1 = 23520; adj2 = 11760; a1 = pin 0 adj1 36745; q = */ a1 2 1; m2 = +- 100000 0 q; a2 = pin 0 adj2 m2
        d1 = */ h a1 100000; d2 = */ h a2 200000; dx = */ w 73490 200000; y2 = +- vc 0 d2; y3 = +- vc d2 0; y1 = +- y2 0 d1; y4 = +- y3 d1 0
        x1 = +- hc 0 dx; x2 = +- hc dx 0
        path; M x1 y1; L x2 y1 x2 y2 x1 y2; Z; M x1 y3; L x2 y3 x2 y4 x1 y4; Z",
    ),
    // Slices of an ellipse.
    (
        "arc",
        "adj1 = 16200000; adj2 = 0; st = pin 0 adj1 21599999; en = pin 0 adj2 21599999; s1 = +- en 0 st; s2 = +- s1 21600000 0; sw = ?: s1 s1 s2
        wt = sin wd2 st; ht = cos hd2 st; dx = cat2 wd2 ht wt; dy = sat2 hd2 ht wt; x1 = +- hc dx 0; y1 = +- vc dy 0
        path fill; M x1 y1; A wd2 hd2 st sw; L hc vc; Z
        path line; M x1 y1; A wd2 hd2 st sw",
    ),
    (
        "pie",
        "adj1 = 0; adj2 = 16200000; st = pin 0 adj1 21599999; en = pin 0 adj2 21599999; s1 = +- en 0 st; s2 = +- s1 21600000 0; sw = ?: s1 s1 s2
        wt = sin wd2 st; ht = cos hd2 st; dx = cat2 wd2 ht wt; dy = sat2 hd2 ht wt; x1 = +- hc dx 0; y1 = +- vc dy 0
        path; M x1 y1; A wd2 hd2 st sw; L hc vc; Z",
    ),
    (
        "chord",
        "adj1 = 2700000; adj2 = 16200000; st = pin 0 adj1 21599999; en = pin 0 adj2 21599999; s1 = +- en 0 st; s2 = +- s1 21600000 0
        sw = ?: s1 s1 s2; wt = sin wd2 st; ht = cos hd2 st; dx = cat2 wd2 ht wt; dy = sat2 hd2 ht wt; x1 = +- hc dx 0; y1 = +- vc dy 0
        path; M x1 y1; A wd2 hd2 st sw; Z",
    ),
    (
        "blockArc",
        "adj1 = 10800000; adj2 = 0; adj3 = 25000; st = pin 0 adj1 21599999; en = pin 0 adj2 21599999; a3 = pin 0 adj3 50000
        s1 = +- en 0 st; s2 = +- s1 21600000 0; sw = ?: s1 s1 s2; is = +- 0 0 sw
        wt = sin wd2 st; ht = cos hd2 st; dx = cat2 wd2 ht wt; dy = sat2 hd2 ht wt; x1 = +- hc dx 0; y1 = +- vc dy 0
        dr = */ ss a3 100000; iw = +- wd2 0 dr; ih = +- hd2 0 dr
        ut = sin iw en; vt = cos ih en; ex = cat2 iw vt ut; ey = sat2 ih vt ut; x2 = +- hc ex 0; y2 = +- vc ey 0
        path; M x1 y1; A wd2 hd2 st sw; L x2 y2; A iw ih en is; Z",
    ),
    // Callouts.
    ("wedgeRectCallout", wedge!("path; M l t; L x1 t xt yt x2 t r t r y1 xr yr r y2 r b x2 b xb yb x1 b l b l y2 xl yl l y1; Z")),
    (
        "wedgeRoundRectCallout",
        wedge!(
            "adj3 = 16667; u1 = */ ss adj3 100000; u2 = +- r 0 u1; v2 = +- b 0 u1
            path; M l u1; A u1 u1 cd2 cd4; L x1 t xt yt x2 t u2 t; A u1 u1 3cd4 cd4; L r y1 xr yr r y2 r v2; A u1 u1 0 cd4
            L x2 b xb yb x1 b u1 b; A u1 u1 cd4 cd4; L l y2 xl yl l y1; Z
            i = */ u1 29289 100000; ir = +- r 0 i; ib = +- b 0 i; text i i ir ib"
        ),
    ),
    (
        "wedgeEllipseCallout",
        "adj1 = -20833; adj2 = 62500; dx = */ w adj1 100000; dy = */ h adj2 100000; px = +- hc dx 0; py = +- vc dy 0
        sx = */ dx h 1; sy = */ dy w 1; pa = at2 sx sy; st = +- pa 660000 0; en = +- pa 0 660000
        x = cos wd2 st; y = sin hd2 st; x1 = +- hc x 0; y1 = +- vc y 0; u = cos wd2 en; v = sin hd2 en
        s1 = at2 x y; e1 = at2 u v; w1 = +- e1 0 s1; w2 = +- w1 21600000 0; sw = ?: w1 w1 w2
        path; M px py; L x1 y1; A wd2 hd2 s1 sw; Z
        il = */ w 14645 100000; it = */ h 14645 100000; ir = +- r 0 il; ib = +- b 0 it; text il it ir ib",
    ),
    ("cloud", concat!("il = */ w 2977 21600; it = */ h 3262 21600; ir = */ w 17087 21600; ib = */ h 17337 21600; text il it ir ib\n", cloud!())),
    (
        "cloudCallout",
        concat!(
            "adj1 = -20833; adj2 = 62500; dx = */ w adj1 100000; dy = */ h adj2 100000; px = +- hc dx 0; py = +- vc dy 0
            ht = cat2 hd2 dx dy; wt = sat2 wd2 dx dy; g2 = cat2 wd2 ht wt; g3 = sat2 hd2 ht wt; g4 = +- hc g2 0; g5 = +- vc g3 0
            g6 = +- g4 0 px; g7 = +- g5 0 py; g8 = mod g6 g7 0; g9 = */ ss 6600 21600; g10 = +- g8 0 g9; g11 = */ g10 1 3
            g12 = */ ss 1800 21600; g13 = +- g11 g12 0; g14 = */ g13 g6 g8; g15 = */ g13 g7 g8; g16 = +- g14 px 0; g17 = +- g15 py 0
            g18 = */ ss 4800 21600; g19 = */ g11 2 1; g20 = +- g18 g19 0; g21 = */ g20 g6 g8; g22 = */ g20 g7 g8
            g23 = +- g21 px 0; g24 = +- g22 py 0; g25 = */ ss 1200 21600; g26 = */ ss 600 21600
            q1 = +- px 0 g26; q2 = +- g16 0 g25; q3 = +- g23 0 g12
            il = */ w 2977 21600; it = */ h 3262 21600; ir = */ w 17087 21600; ib = */ h 17337 21600; text il it ir ib\n",
            cloud!(),
            "\nin w h; path; M q3 g24; A g12 g12 cd2 21600000; Z; path; M q2 g17; A g25 g25 cd2 21600000; Z
            path; M q1 py; A g26 g26 cd2 21600000; Z"
        ),
    ),
    // Connectors.
    (
        "bentConnector4",
        "adj1 = 50000; adj2 = 50000; x1 = */ w adj1 100000; y2 = */ h adj2 100000
        path line; M l t; L x1 t x1 y2 r y2 r b",
    ),
    (
        "bentConnector5",
        "adj1 = 50000; adj2 = 50000; adj3 = 50000; x1 = */ w adj1 100000; x3 = */ w adj3 100000; y2 = */ h adj2 100000
        path line; M l t; L x1 t x1 y2 x3 y2 x3 b r b",
    ),
    (
        "curvedConnector3",
        "adj1 = 50000; x2 = */ w adj1 100000; x1 = +/ l x2 2; x3 = +/ r x2 2; y3 = */ h 3 4
        path line; M l t; C x1 t x2 hd4 x2 vc; C x2 y3 x3 b r b",
    ),
    (
        "curvedConnector4",
        "adj1 = 50000; adj2 = 50000; x2 = */ w adj1 100000; x1 = +/ l x2 2; x3 = +/ r x2 2; x4 = +/ x2 x3 2; x5 = +/ x3 r 2
        y4 = */ h adj2 100000; y1 = +/ t y4 2; y2 = +/ t y1 2; y3 = +/ y1 y4 2; y5 = +/ b y4 2
        path line; M l t; C x1 t x2 y2 x2 y1; C x2 y3 x4 y4 x3 y4; C x5 y4 r y5 r b",
    ),
    (
        "curvedConnector5",
        "adj1 = 50000; adj2 = 50000; adj3 = 50000; x3 = */ w adj1 100000; x6 = */ w adj3 100000; x1 = +/ x3 x6 2; x2 = +/ l x3 2
        x4 = +/ x3 x1 2; x5 = +/ x6 x1 2; x7 = +/ x6 r 2; y4 = */ h adj2 100000; y1 = +/ t y4 2; y2 = +/ t y1 2; y3 = +/ y1 y4 2
        y5 = +/ b y4 2; y6 = +/ y5 y4 2; y7 = +/ y5 b 2
        path line; M l t; C x2 t x3 y2 x3 y1; C x3 y3 x4 y4 x1 y4; C x5 y4 x6 y6 x6 y5; C x6 y7 x7 b r b",
    ),
    // Flowchart shapes.
    ("flowChartManualInput", "y = */ h 1 5; path; M l y; L r t r b l b; Z; text l y r b"),
    ("flowChartOffpageConnector", "y = */ h 4 5; path; M l t; L r t r y hc b l y; Z; text l t r y"),
    ("flowChartPunchedCard", "x = */ w 1 5; y = */ h 1 5; path; M l y; L x t r t r b l b; Z; text l y r b"),
    (
        "flowChartPunchedTape",
        "y1 = */ h 1 5; y4 = */ h 4 5; text l y1 r y4
        in 20 20; path; M 0 2; A 5 2 cd2 -10800000; A 5 2 cd2 cd2; L 20 18; A 5 2 0 -10800000; A 5 2 0 cd2; Z",
    ),
    (
        "flowChartSummingJunction",
        "dx = cos wd2 2700000; dy = sin hd2 2700000; il = +- hc 0 dx; ir = +- hc dx 0; it = +- vc 0 dy; ib = +- vc dy 0
        path; M l vc; A wd2 hd2 cd2 21600000; Z; path line; M il it; L ir ib; M ir it; L il ib; text il it ir ib",
    ),
    (
        "flowChartOr",
        "dx = cos wd2 2700000; dy = sin hd2 2700000; il = +- hc 0 dx; ir = +- hc dx 0; it = +- vc 0 dy; ib = +- vc dy 0
        path; M l vc; A wd2 hd2 cd2 21600000; Z; path line; M hc t; L hc b; M l vc; L r vc; text il it ir ib",
    ),
    ("flowChartCollate", "path; M l t; L r t hc vc r b l b hc vc; Z"),
    ("flowChartSort", "path; M l vc; L hc t r vc hc b; Z; path line; M l vc; L r vc"),
    ("flowChartDelay", "path; M l t; L hc t; A wd2 hd2 3cd4 cd2; L l b; Z"),
    ("flowChartDisplay", "in 6 6; path; M 0 3; L 1 0 5 0; A 1 3 3cd4 cd2; L 1 6; Z"),
    ("flowChartOnlineStorage", "in 6 6; path; M 1 0; L 6 0; A 1 3 3cd4 -10800000; L 1 6; A 1 3 cd4 cd2; Z"),
    (
        "flowChartDocument",
        "y = */ h 17322 21600; text l t r y
        in 21600 21600; path; M 0 0; L 21600 0 21600 17322; C 10800 17322 10800 23922 0 20172; Z",
    ),
    (
        "flowChartMagneticDisk",
        "y1 = */ h 1 3; y2 = */ h 5 6; text l y1 r y2
        in 6 6; path; M 0 1; A 3 1 cd2 cd2; L 6 5; A 3 1 0 cd2; Z; path line; M 6 1; A 3 1 0 cd2",
    ),
    ("flowChartMagneticDrum", "in 6 6; path; M 1 0; L 5 0; A 1 3 3cd4 cd2; L 1 6; A 1 3 cd4 cd2; Z; path line; M 5 6; A 1 3 cd4 cd2"),
    ("flowChartInternalStorage", "path; M l t; L r t r b l b; Z; path line; M wd8 t; L wd8 b; M l hd8; L r hd8; text wd8 hd8 r b"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every point of an outline (a curve's own handles aside).
    fn points(paths: &[Path]) -> Vec<(f32, f32)> {
        paths
            .iter()
            .flat_map(|p| &p.cmds)
            .filter_map(|c| match *c {
                Cmd::Move(x, y) | Cmd::Line(x, y) | Cmd::Cubic(.., x, y) => Some((x, y)),
                Cmd::Close => None,
            })
            .collect()
    }

    #[test]
    fn every_shape_is_drawn_and_stays_in_its_box() {
        let other = ["curvedLeftArrow", "curvedDownArrow", "curvedUpArrow", "rightBrace", "rightBracket", "ribbon2", "leftArrowCallout", "downArrowCallout", "upArrowCallout"];
        for name in DEFS.iter().map(|d| d.0).chain(other) {
            for (w, h) in [(200.0, 100.0), (100.0, 200.0), (120.0, 120.0)] {
                let (paths, text) = outline(name, w, h, &HashMap::new()).unwrap();
                let pts = points(&paths);
                assert!(pts.len() > 2, "{name}");
                assert!(pts.iter().all(|p| p.0.is_finite() && p.1.is_finite()), "{name}");
                assert!(text[0] <= text[2] && text[1] <= text[3], "{name}: {text:?}");
                // (A callout's tail sticks out of its box.)
                if !name.to_lowercase().contains("callout") || name.contains("Arrow") {
                    let off = pts.iter().find(|p| p.0 < -1.0 || p.1 < -1.0 || p.0 > w + 1.0 || p.1 > h + 1.0);
                    assert!(off.is_none(), "{name} at {w}x{h}: {off:?}");
                }
            }
        }
    }

    #[test]
    fn outlines_end_where_they_began() {
        // Arcs only give their angles: a wrong one leaves the pen somewhere else.
        for name in ["cloud", "chord", "leftBrace", "bracePair", "uturnArrow", "bentArrow", "moon", "plaque", "teardrop", "noSmoking"] {
            let (paths, _) = outline(name, 200.0, 120.0, &HashMap::new()).unwrap();
            let p = points(&paths[..1]);
            let (a, z) = (p[0], *p.last().unwrap());
            let far = (a.0 - z.0).abs().max((a.1 - z.1).abs());
            let closes = match name {
                "cloud" | "moon" | "teardrop" => far < 2.0,
                // These close with a straight side.
                _ => (a.0 - z.0).abs() < 2.0 || (a.1 - z.1).abs() < 2.0 || name == "chord" || name == "noSmoking",
            };
            assert!(closes, "{name}: {a:?} {z:?}");
        }
    }

    #[test]
    fn handles_move_what_they_move() {
        let adj = HashMap::from([("adj1".to_string(), 50_000.0), ("adj2".to_string(), -100_000.0)]);
        // A tail above and to the right of the box.
        for name in ["wedgeRectCallout", "wedgeRoundRectCallout", "wedgeEllipseCallout"] {
            let (paths, _) = outline(name, 200.0, 100.0, &adj).unwrap();
            assert!(points(&paths).iter().any(|p| (p.0 - 200.0).abs() < 0.01 && (p.1 + 50.0).abs() < 0.01), "{name}");
        }
    }

    #[test]
    fn formulas_are_offices() {
        let mut g = Guides::new(200.0, 100.0);
        g.set("mid", g.formula("*/ w 1 2"));
        assert_eq!((g.get("mid"), g.get("ssd4"), g.get("hd2"), g.get("3cd4")), (100.0, 25.0, 50.0, 16_200_000.0));
        assert_eq!(g.formula("pin 0 150 mid"), 100.0);
        assert_eq!(g.formula("?: -1 5 6"), 6.0);
        assert_eq!(g.formula("+- mid 5 r"), -95.0);
        assert!((g.formula("at2 1 1") - 2_700_000.0).abs() < 1.0);
        assert!((g.formula("sin 100 5400000") - 100.0).abs() < 1e-6);
        assert_eq!(g.formula("*/ 1 1 0"), 0.0);
    }
}
