//! A slide's chart laid out into what Direct2D draws: filled outlines (bars, areas, slices, markers), lines
//! (series, gridlines, axes) and labels (title, legend, axis and data labels, as text the slide's selection and
//! find see), all in slide coordinates, from the values the chart part caches (nothing is recalculated). Office's
//! look: the value axis's scale picked as Excel picks it (round steps, zero in it unless the values sit far
//! from it), the first category of a bar chart at the bottom, slices from twelve o'clock clockwise. A chart has a pair of axes,
//! or two (`Pair`): the second is usually another value scale at the right.

use super::model::{Axis, ChartGroup, ChartKind, ChartText, LabelsAt, LegendAt, Stack};
use super::*;

pub(super) enum Item {
    Fill(Outline, Color),
    Stroke(Outline, Line),
}

pub(super) struct LaidChart {
    pub items: Vec<Item>,
    /// Its labels: the level ones, then those of each turn.
    pub text: Vec<LaidText>,
    pub fill: Fill,
    pub border: Option<Line>,
    pub frame: D2D_RECT_F,
}

fn fmt(v: f64, code: &str) -> String {
    crate::xlsx::numfmt::format(v, code, false).text
}

fn rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> Outline {
    let (l, r, t, b) = (x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1));
    Outline { cmds: vec![Cmd::Move(l, t), Cmd::Line(r, t), Cmd::Line(r, b), Cmd::Line(l, b), Cmd::Close], fill: true, stroke: true, shade: 0.0 }
}

fn line_path(pts: &[(f32, f32)]) -> Outline {
    Outline { cmds: pts.iter().enumerate().map(|(i, &(x, y))| if i == 0 { Cmd::Move(x, y) } else { Cmd::Line(x, y) }).collect(), fill: false, stroke: true, shade: 0.0 }
}

fn circle(x: f32, y: f32, r: f32) -> Outline {
    let mut cmds = vec![Cmd::Move(x + r, y)];
    model::arc(&mut cmds, x, y, r, r, 0.0, 360.0);
    cmds.push(Cmd::Close);
    Outline { cmds, fill: true, stroke: true, shade: 0.0 }
}

/// A value scale Excel would pick, given the ends and step the file sets: (low, high, step).
pub(super) fn nice_scale(lo: f64, hi: f64, min: Option<f64>, max: Option<f64>, step: Option<f64>, zero: bool) -> (f64, f64, f64) {
    let (mut lo, mut hi) = (lo.min(hi), lo.max(hi));
    if zero {
        // Zero is in the scale unless the values keep well away from it.
        if lo > 0.0 && (hi - lo) >= hi * (1.0 / 6.0) {
            lo = 0.0;
        }
        if hi < 0.0 && (hi - lo) >= -lo * (1.0 / 6.0) {
            hi = 0.0;
        }
    }
    let lo = min.unwrap_or(lo);
    let hi = max.unwrap_or(hi);
    let (lo, hi) = if hi - lo <= f64::EPSILON * hi.abs().max(1.0) { if hi == 0.0 { (0.0, 1.0) } else { (lo.min(0.0), hi.max(0.0) + hi.abs() * 0.1) } } else { (lo, hi) };
    // A little room past the furthest values, as Excel leaves.
    let span = hi - lo;
    let hi = if max.is_none() && hi > 0.0 { hi + span * 0.05 } else { hi };
    let lo = if min.is_none() && lo < 0.0 { lo - span * 0.05 } else { lo };
    let raw = (hi - lo) / 8.0;
    let mag = 10f64.powf(raw.log10().floor());
    let step = step.filter(|s| *s > 0.0 && (hi - lo) / s <= MOST_TICKS);
    let step = step.unwrap_or_else(|| [1.0, 2.0, 5.0, 10.0].iter().map(|k| k * mag).find(|s| *s >= raw * 0.999).unwrap_or(10.0 * mag));
    let l = min.unwrap_or((lo / step).floor() * step);
    let mut h = max.unwrap_or((hi / step).ceil() * step);
    if h <= l {
        h = l + step;
    }
    (l, h, step)
}

impl Engine {
    /// A one-off label: its text in `t`'s style, wrapped at `wrap` when given (centred then).
    fn label(&mut self, text: &str, t: &ChartText, wrap: Option<f32>) -> Result<LaidPara, String> {
        let f = self.format(&t.font, t.size, t.bold, false)?;
        let chars: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = f.SetWordWrapping(if wrap.is_some() { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            let l = self.dw.CreateTextLayout(&chars, &f, wrap.unwrap_or(INF).max(1.0), INF).map_err(err)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            let _ = l.SetMaxWidth(m.widthIncludingTrailingWhitespace.max(m.width).max(1.0));
            let _ = l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let n = chars.len() as u32;
            Ok(LaidPara { layout: l, x: 0.0, y: 0.0, colors: vec![(0, n, t.color)], highlights: Vec::new(), bullet: None, chars, spaced: false, raised: Vec::new() })
        }
    }
}

fn size_of(p: &LaidPara) -> (f32, f32) {
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe {
        let _ = p.layout.GetMetrics(&mut m);
    }
    (m.width, m.height)
}

/// Puts a label with its point `(ax, ay)` (fractions of its size: 0.5, 0.5 = its middle) at `(x, y)`.
fn place(mut p: LaidPara, x: f32, y: f32, ax: f32, ay: f32) -> LaidPara {
    let (w, h) = size_of(&p);
    p.x = x - w * ax;
    p.y = y - h * ay;
    p
}

/// Turned about the slide's corner.
fn turn(deg: f32) -> Matrix3x2 {
    let (s, c) = deg.to_radians().sin_cos();
    Matrix3x2 { M11: c, M12: s, M21: -s, M22: c, M31: 0.0, M32: 0.0 }
}

struct Builder<'e> {
    e: &'e mut Engine,
    items: Vec<Item>,
    labels: Vec<LaidPara>,
    /// Turned labels, by their angle (degrees).
    turned: Vec<(f32, Vec<LaidPara>)>,
}

impl Builder<'_> {
    fn label(&mut self, text: &str, t: &ChartText, x: f32, y: f32, ax: f32, ay: f32, wrap: Option<f32>) -> Result<(f32, f32), String> {
        if text.is_empty() {
            return Ok((0.0, 0.0));
        }
        let p = self.e.label(text, t, wrap)?;
        let s = size_of(&p);
        self.labels.push(place(p, x, y, ax, ay));
        Ok(s)
    }

    /// A label turned by `deg`, with its point `(ax, ay)` at `(x, y)`.
    #[allow(clippy::too_many_arguments)]
    fn turned(&mut self, text: &str, t: &ChartText, x: f32, y: f32, ax: f32, ay: f32, wrap: Option<f32>, deg: f32) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let p = self.e.label(text, t, wrap)?;
        // All labels of one angle are in one turned frame: the point in it that `(x, y)` is.
        let (x, y) = apply(&turn(-deg), x, y);
        let p = place(p, x, y, ax, ay);
        match self.turned.iter_mut().find(|(d, _)| *d == deg) {
            Some((_, all)) => all.push(p),
            None => self.turned.push((deg, vec![p])),
        }
        Ok(())
    }

    fn measure(&mut self, text: &str, t: &ChartText, wrap: Option<f32>) -> Result<(f32, f32), String> {
        if text.is_empty() {
            return Ok((0.0, 0.0));
        }
        Ok(size_of(&self.e.label(text, t, wrap)?))
    }
}

/// What a group's stacking makes of category `c`'s values: (series index, bottom, top) in axis units.
fn stacked(g: &ChartGroup, c: usize) -> Vec<(usize, f64, f64)> {
    let total: f64 = g.series.iter().filter_map(|s| s.values.get(c).copied().flatten()).map(f64::abs).sum();
    let (mut pos, mut neg) = (0.0f64, 0.0f64);
    let mut out = Vec::new();
    for (i, s) in g.series.iter().enumerate() {
        let Some(v) = s.values.get(c).copied().flatten() else { continue };
        let v = if g.stack == Stack::Percent { if total > 0.0 { v / total } else { 0.0 } } else { v };
        match g.stack {
            Stack::None => out.push((i, 0.0, v)),
            _ if v >= 0.0 => {
                out.push((i, pos, pos + v));
                pos += v;
            }
            _ => {
                out.push((i, neg, neg + v));
                neg += v;
            }
        }
    }
    out
}

pub(super) fn lay_out(e: &mut Engine, c: &model::Chart, xf: &Xf) -> Result<LaidChart, String> {
    let frame = rect(xf.x, xf.y, xf.w, xf.h);
    let mut b = Builder { e, items: Vec::new(), labels: Vec::new(), turned: Vec::new() };
    let pad = 8.0;
    let mut area = D2D_RECT_F { left: frame.left + pad, top: frame.top + pad, right: frame.right - pad, bottom: frame.bottom - pad };

    if let Some((t, style)) = &c.title {
        let (_, h) = b.label(t, style, (area.left + area.right) / 2.0, area.top, 0.5, 0.0, Some(area.right - area.left))?;
        area.top += h + 6.0;
    }

    let pie = c.groups.iter().all(|g| matches!(g.kind, ChartKind::Pie { .. }));
    // Legend entries: series, or a pie's categories.
    let mut entries: Vec<(String, Color, bool)> = Vec::new();
    if pie {
        let s = &c.groups[0].series[0];
        for (i, name) in c.categories.iter().enumerate().take(s.values.len().max(c.categories.len())) {
            let col = s.points.iter().find(|p| p.0 == i).map_or(s.color, |p| p.1);
            entries.push((name.clone(), col, false));
        }
    } else {
        for g in &c.groups {
            for s in &g.series {
                let line = matches!(g.kind, ChartKind::Line) || (g.kind == ChartKind::Scatter && s.line.is_some());
                entries.push((s.name.clone(), s.line.as_ref().filter(|_| line).map_or(s.color, |l| l.color), line));
            }
        }
    }
    if let Some((at, style)) = &c.legend {
        let sizes: Vec<(f32, f32)> = entries.iter().map(|(n, _, _)| b.measure(n, style, None)).collect::<Result<_, _>>()?;
        let row_h = sizes.iter().map(|s| s.1).fold(pt(style.size) * 1.2, f32::max);
        let key = (pt(style.size) * 0.42).clamp(5.0, 14.0);
        let swatch = |line: bool| if line { key * 2.4 } else { key };
        match at {
            LegendAt::Right | LegendAt::Left => {
                let col_w = entries.iter().zip(&sizes).map(|((_, _, l), s)| swatch(*l) + 5.0 + s.0).fold(0.0, f32::max);
                let total = row_h * entries.len() as f32;
                let x = if *at == LegendAt::Right { area.right - col_w } else { area.left };
                let mut y = (area.top + area.bottom) / 2.0 - total / 2.0;
                for (n, col, line) in &entries {
                    let sw = swatch(*line);
                    b.items.push(legend_swatch(x, y + row_h / 2.0, *line, *col, key));
                    b.label(n, style, x + sw + 5.0, y + row_h / 2.0, 0.0, 0.5, None)?;
                    y += row_h;
                }
                if *at == LegendAt::Right {
                    area.right -= col_w + 12.0;
                } else {
                    area.left += col_w + 12.0;
                }
            }
            LegendAt::Bottom | LegendAt::Top => {
                // Rows of entries, centred.
                let width = area.right - area.left;
                let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
                let mut used = 0.0;
                for (i, ((_, _, l), s)) in entries.iter().zip(&sizes).enumerate() {
                    let w = swatch(*l) + 5.0 + s.0 + 14.0;
                    if used + w > width && !rows.last().unwrap().is_empty() {
                        rows.push(Vec::new());
                        used = 0.0;
                    }
                    rows.last_mut().unwrap().push(i);
                    used += w;
                }
                let block = row_h * rows.len() as f32;
                let mut y = if *at == LegendAt::Bottom { area.bottom - block } else { area.top };
                for row in &rows {
                    let w: f32 = row.iter().map(|&i| swatch(entries[i].2) + 5.0 + sizes[i].0 + 14.0).sum::<f32>() - 14.0;
                    let mut x = (area.left + area.right) / 2.0 - w / 2.0;
                    for &i in row {
                        let (n, col, line) = &entries[i];
                        b.items.push(legend_swatch(x, y + row_h / 2.0, *line, *col, key));
                        let sw = swatch(*line);
                        b.label(n, style, x + sw + 5.0, y + row_h / 2.0, 0.0, 0.5, None)?;
                        x += sw + 5.0 + sizes[i].0 + 14.0;
                    }
                    y += row_h;
                }
                if *at == LegendAt::Bottom {
                    area.bottom -= block + 6.0;
                } else {
                    area.top += block + 6.0;
                }
            }
        }
    }

    if area.right - area.left > 4.0 && area.bottom - area.top > 4.0 {
        if pie {
            pies(&mut b, c, area)?;
        } else {
            axes(&mut b, c, area)?;
        }
    }
    let mut text = vec![LaidText { m: Matrix3x2::identity(), paras: b.labels }];
    text.extend(b.turned.into_iter().map(|(deg, paras)| LaidText { m: turn(deg), paras }));
    Ok(LaidChart { items: b.items, text, fill: c.fill.clone(), border: c.border.clone(), frame })
}

fn legend_swatch(x: f32, y: f32, line: bool, col: Color, key: f32) -> Item {
    if line {
        Item::Stroke(line_path(&[(x, y), (x + key * 2.4, y)]), Line { color: col, width: (key / 3.5).max(1.5), dash: model::Dash::Solid, head: model::Arrow::None, tail: model::Arrow::None })
    } else {
        Item::Fill(rect_path(x, y - key / 2.0, x + key, y + key / 2.0), col)
    }
}

fn pies(b: &mut Builder, c: &model::Chart, area: D2D_RECT_F) -> Result<(), String> {
    let g = &c.groups[0];
    let ChartKind::Pie { hole, start } = g.kind else { return Ok(()) };
    let s = &g.series[0];
    let total: f64 = s.values.iter().flatten().filter(|v| **v > 0.0).sum();
    if total <= 0.0 {
        return Ok(());
    }
    let (cx, cy) = ((area.left + area.right) / 2.0, (area.top + area.bottom) / 2.0);
    let r = (area.right - area.left).min(area.bottom - area.top) / 2.0 * 0.92;
    let ri = r * hole;
    let mut a = start - 90.0;
    for (i, v) in s.values.iter().enumerate() {
        let Some(v) = v.filter(|v| *v > 0.0) else { continue };
        let sweep = (v / total * 360.0) as f32;
        let col = s.points.iter().find(|p| p.0 == i).map_or(s.color, |p| p.1);
        let (a0, a1) = (a.to_radians(), (a + sweep).to_radians());
        let mut cmds;
        if ri > 0.0 {
            cmds = vec![Cmd::Move(cx + r * a0.cos(), cy + r * a0.sin())];
            model::arc(&mut cmds, cx, cy, r, r, a, sweep);
            cmds.push(Cmd::Line(cx + ri * a1.cos(), cy + ri * a1.sin()));
            model::arc(&mut cmds, cx, cy, ri, ri, a + sweep, -sweep);
        } else {
            cmds = vec![Cmd::Move(cx, cy), Cmd::Line(cx + r * a0.cos(), cy + r * a0.sin())];
            model::arc(&mut cmds, cx, cy, r, r, a, sweep);
        }
        cmds.push(Cmd::Close);
        let path = Outline { cmds, fill: true, stroke: true, shade: 0.0 };
        b.items.push(Item::Fill(path.clone(), col));
        if let Some(l) = &s.line {
            b.items.push(Item::Stroke(path, l.clone()));
        }
        let l = s.labels_at(i);
        if l.value || l.percent || l.category {
            let mut parts = Vec::new();
            if l.category {
                parts.push(c.categories.get(i).cloned().unwrap_or_default());
            }
            if l.value {
                parts.push(fmt(v, &s.format));
            }
            if l.percent {
                parts.push(fmt(v / total, "0%"));
            }
            let mid = (a + sweep / 2.0).to_radians();
            let k = if ri > 0.0 { (r + ri) / 2.0 } else { r * 0.62 };
            b.label(&parts.join("\n"), &c.labels_text, cx + k * mid.cos(), cy + k * mid.sin(), 0.5, 0.5, None)?;
        }
        a += sweep;
    }
    Ok(())
}

/// A value axis's scale: its ends, its ticks, and where a value sits on it.
struct Scale {
    lo: f64,
    hi: f64,
    ticks: Vec<f64>,
    log: bool,
    reverse: bool,
}

impl Scale {
    /// For values from `lo` to `hi` (`least`: the smallest above zero, where a log scale begins).
    fn new(a: &Axis, (lo, hi): (f64, f64), least: f64, zero: bool, ends: (Option<f64>, Option<f64>)) -> Scale {
        let linear = |lo: f64, hi: f64, step: f64| {
            let steps = ((hi - lo) / step + 1e-6).floor().clamp(0.0, MOST_TICKS) as usize;
            (0..=steps).map(|i| lo + step * i as f64).map(|t| if t.abs() < step * 1e-9 { 0.0 } else { t }).collect::<Vec<_>>()
        };
        let sound = |lo: f64, hi: f64| lo.is_finite() && hi.is_finite() && lo < hi;
        if let Some(base) = a.log.filter(|_| least < f64::MAX) {
            let power = |v: f64| v.ln() / base.ln();
            let from = ends.0.filter(|v| *v > 0.0).unwrap_or_else(|| base.powf((power(least) + 1e-9).floor()));
            let mut to = ends.1.filter(|v| *v > 0.0).unwrap_or_else(|| base.powf((power(hi.max(least)) - 1e-9).ceil()));
            if to <= from {
                to = from * base;
            }
            if sound(from, to) && from > 0.0 {
                let mut ticks = vec![from];
                while ticks.len() < MOST_TICKS as usize && ticks[ticks.len() - 1] * base <= to * (1.0 + 1e-9) {
                    ticks.push(ticks[ticks.len() - 1] * base);
                }
                return Scale { lo: from, hi: to, ticks, log: true, reverse: a.reverse };
            }
        }
        let (lo, hi, step) = nice_scale(lo, hi, ends.0, ends.1, a.step, zero);
        if !sound(lo, hi) {
            return Scale { lo: 0.0, hi: 1.0, ticks: linear(0.0, 1.0, 0.2), log: false, reverse: a.reverse };
        }
        Scale { lo, hi, ticks: linear(lo, hi, step), log: false, reverse: a.reverse }
    }

    /// How far along the axis a value is (0..1), from the left or the bottom.
    fn at(&self, v: f64) -> f32 {
        let v = v.clamp(self.lo, self.hi);
        let k = if self.log { (v / self.lo).ln() / (self.hi / self.lo).ln() } else { (v - self.lo) / (self.hi - self.lo) } as f32;
        if self.reverse { 1.0 - k } else { k }
    }
}

/// An axis has at most this many ticks, whatever step its file asks for.
const MOST_TICKS: f64 = 200.0;

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

impl Side {
    fn upright(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
    /// Room between the plot and what's written beside it.
    fn gap(self) -> f32 {
        if self.upright() { 6.0 } else { 4.0 }
    }
    /// The point `out` away from the plot's side and `along` it, and which point of a label goes there.
    fn beside(self, plot: &D2D_RECT_F, along: f32, out: f32) -> (f32, f32, f32, f32) {
        match self {
            Side::Left => (plot.left - out, along, 1.0, 0.5),
            Side::Right => (plot.right + out, along, 0.0, 0.5),
            Side::Top => (along, plot.top - out, 0.5, 1.0),
            Side::Bottom => (along, plot.bottom + out, 0.5, 0.0),
        }
    }
}

/// How the categories are named along an axis: every so many of them, turned (degrees), at most so wide.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Names {
    every: usize,
    turn: f32,
    wrap: Option<f32>,
    /// How far they reach from the plot.
    room: f32,
}

impl Builder<'_> {
    /// The width of the widest of these, taking the ones with the most characters for it.
    fn widest<'t>(&mut self, all: impl Iterator<Item = &'t str>, t: &ChartText) -> Result<f32, String> {
        let mut long: Vec<(usize, &str)> = all.map(|s| (s.chars().count(), s)).collect();
        long.sort_unstable_by(|a, b| b.cmp(a));
        long.dedup();
        long.iter().take(32).try_fold(0.0f32, |w, (_, s)| Ok(w.max(self.measure(s, t, None)?.0)))
    }

    /// As much of `text` as goes in `width`.
    fn shortened(&mut self, text: &str, t: &ChartText, width: f32) -> Result<String, String> {
        let w = self.measure(text, t, None)?.0;
        if w <= width {
            return Ok(text.to_string());
        }
        let n = text.chars().count();
        let keep = ((n as f32 * width / w) as usize).saturating_sub(2).max(1);
        Ok(text.chars().take(keep).chain(['…']).collect())
    }

    /// Names along the foot (or top) of a plot, `band` apart: level while each fits in its own room, else turned halfway,
    /// else upright, and then only as many as don't touch.
    fn names(&mut self, c: &[String], a: &Axis, band: f32, most: f32) -> Result<Names, String> {
        let t = &a.text;
        let line = self.measure("0", t, None)?.1.max(1.0);
        let every = a.skip.unwrap_or(1).max(1);
        let wide = (band * every as f32).max(1.0);
        if a.turn.is_none_or(|t| t == 0.0) {
            if self.widest(c.iter().flat_map(|s| s.split_whitespace()), t)? <= wide {
                let mut room = 0.0f32;
                for s in c.iter().step_by(every) {
                    room = room.max(self.measure(s, t, Some(wide))?.1);
                    if room > most && a.turn.is_none() {
                        break;
                    }
                }
                if room <= most || a.turn.is_some() {
                    return Ok(Names { every, turn: 0.0, wrap: Some(wide), room });
                }
            }
        }
        let widest = self.widest(c.iter().map(String::as_str), t)?.min(most);
        let turn = a.turn.unwrap_or(if wide >= line * 1.5 { -45.0 } else { -90.0 });
        let (sin, cos) = (turn.to_radians().sin().abs(), turn.to_radians().cos().abs());
        // Side by side they are a line apart across, or (nearly level) a whole name along.
        let apart = if sin > 0.17 { (line / sin).min((widest + 6.0) / cos.max(0.01)) } else { widest + 6.0 };
        Ok(Names { every: every.max((apart / band.max(0.01)).ceil() as usize), turn, wrap: None, room: (widest * sin + line * cos).max(line) })
    }
}

/// A pair of axes worked out: the groups measured on it, its scales and what is written on them.
struct Pair<'c> {
    axes: &'c model::Axes,
    groups: Vec<&'c ChartGroup>,
    v: Scale,
    vtexts: Vec<String>,
    /// A scatter group's x scale.
    x: Option<Scale>,
    xtexts: Vec<String>,
    /// Where the value and the category axis are written, how far out, and their titles'.
    v_side: Side,
    c_side: Side,
    v_out: f32,
    c_out: f32,
    vt_out: f32,
    ct_out: f32,
    names: Names,
}

impl<'c> Pair<'c> {
    fn new(c: &'c model::Chart, at: usize, n: usize, horizontal: bool) -> Option<Pair<'c>> {
        let axes = &c.axes[at];
        let groups: Vec<&ChartGroup> = c.groups.iter().filter(|g| g.axes == at).collect();
        let first = groups.first()?;
        let (mut lo, mut hi, mut least) = (f64::MAX, f64::MIN, f64::MAX);
        let mut zero = false;
        let percent = groups.iter().any(|g| g.stack == Stack::Percent);
        // Lines and scatter by themselves: only their values count, then Excel's zero rule. Anything else starts at zero.
        let free = !matches!(first.kind, ChartKind::Bar { .. } | ChartKind::Area) && groups.iter().all(|g| g.stack == Stack::None);
        for g in &groups {
            zero |= matches!(g.kind, ChartKind::Bar { .. } | ChartKind::Area);
            for cat in 0..n {
                for (_, bottom, top) in stacked(g, cat) {
                    lo = lo.min(if free { top } else { bottom.min(top) });
                    hi = hi.max(if free { top } else { bottom.max(top) });
                    if top > 0.0 {
                        least = least.min(top);
                    }
                }
            }
        }
        if lo > hi {
            (lo, hi) = (0.0, 1.0);
        }
        // A 100 % chart runs to 100 % exactly.
        let mut ends = (axes.val.min, axes.val.max);
        if percent {
            ends = (ends.0.or(Some(if lo < 0.0 { -1.0 } else { 0.0 })), ends.1.or(Some(if hi > 0.0 { 1.0 } else { 0.0 })));
        }
        let v = Scale::new(&axes.val, (lo, hi), least, zero | free, ends);
        let format = if percent { "0%".to_string() } else { axes.val.format.clone().or_else(|| first.series.first().map(|s| s.format.clone())).unwrap_or_else(|| "General".into()) };
        let vtexts = v.ticks.iter().map(|t| fmt(*t, &format)).collect();
        let x = groups.iter().all(|g| g.kind == ChartKind::Scatter).then(|| {
            let xs = groups.iter().flat_map(|g| g.series.iter().flat_map(|s| s.xs.iter().flatten().copied()));
            let (mut lo, mut hi, mut least) = (f64::MAX, f64::MIN, f64::MAX);
            for v in xs {
                (lo, hi) = (lo.min(v), hi.max(v));
                if v > 0.0 {
                    least = least.min(v);
                }
            }
            if lo > hi {
                (lo, hi) = (0.0, n as f64);
            }
            Scale::new(&axes.cat, (lo, hi), least, true, (axes.cat.min, axes.cat.max))
        });
        let xformat = axes.cat.format.clone().unwrap_or_else(|| "General".into());
        let xtexts = x.iter().flat_map(|x| &x.ticks).map(|t| fmt(*t, &xformat)).collect();
        // An axis is written where it crosses the other one: at its start, wherever that is, unless told otherwise.
        let far = |a: &Axis, other: &Axis| match a.labels {
            LabelsAt::Next => a.crosses_max != other.reverse,
            LabelsAt::Low => other.reverse,
            LabelsAt::High => !other.reverse,
        };
        let (v_far, c_far) = (far(&axes.val, &axes.cat), far(&axes.cat, &axes.val));
        let up = |far| if far { Side::Right } else { Side::Left };
        let across = |far| if far { Side::Top } else { Side::Bottom };
        let (v_side, c_side) = if horizontal { (across(v_far), up(c_far)) } else { (up(v_far), across(c_far)) };
        Some(Pair { axes, groups, v, vtexts, x, xtexts, v_side, c_side, v_out: 0.0, c_out: 0.0, vt_out: 0.0, ct_out: 0.0, names: Names { every: 1, turn: 0.0, wrap: None, room: 0.0 } })
    }
}

/// Room for an axis's title past what's written on it, on `side`.
fn title_room(b: &mut Builder, a: &Axis, side: Side, area: &D2D_RECT_F) -> Result<f32, String> {
    let Some(t) = &a.title else { return Ok(0.0) };
    let level = !side.upright() || t.turn == Some(0.0);
    let wrap = if side.upright() && !level { area.bottom - area.top } else if side.upright() { (area.right - area.left) * 0.25 } else { area.right - area.left };
    let (w, h) = b.measure(&t.text, &t.style, Some(wrap))?;
    Ok(side.gap() + if side.upright() && level { w } else { h })
}

/// An axis's title, `out` from the plot.
fn axis_title(b: &mut Builder, a: &Axis, side: Side, plot: &D2D_RECT_F, area: &D2D_RECT_F, out: f32) -> Result<(), String> {
    let Some(t) = &a.title else { return Ok(()) };
    if !side.upright() {
        let (x, y, ax, ay) = side.beside(plot, (plot.left + plot.right) / 2.0, out + side.gap());
        b.label(&t.text, &t.style, x, y, ax, ay, Some(area.right - area.left))?;
        return Ok(());
    }
    let (_, y, ..) = side.beside(plot, (plot.top + plot.bottom) / 2.0, 0.0);
    let turn = t.turn.unwrap_or(-90.0);
    let wrap = if turn == 0.0 { (area.right - area.left) * 0.25 } else { area.bottom - area.top };
    let (w, h) = b.measure(&t.text, &t.style, Some(wrap))?;
    let (x, ..) = side.beside(plot, y, out + side.gap() + if turn == 0.0 { w } else { h } / 2.0);
    b.turned(&t.text, &t.style, x, y, 0.5, 0.5, Some(wrap), turn)
}

fn axes(b: &mut Builder, c: &model::Chart, area: D2D_RECT_F) -> Result<(), String> {
    let horizontal = c.groups.iter().any(|g| matches!(g.kind, ChartKind::Bar { horizontal: true }));
    let n = c.categories.len().max(c.groups.iter().flat_map(|g| g.series.iter().map(|s| s.values.len())).max().unwrap_or(0)).max(1);
    let mut pairs: Vec<Pair> = (0..c.axes.len()).filter_map(|i| Pair::new(c, i, n, horizontal)).collect();

    // Room round the plot: the values' labels and titles first (what they leave is the categories').
    let mut out = [0.0f32; 4];
    let mut half = (0.0f32, 0.0f32);
    for p in &mut pairs {
        let a = &p.axes.val;
        if !a.shown {
            continue;
        }
        if a.labelled {
            let (mut w, mut h) = (0.0f32, 0.0f32);
            for t in &p.vtexts {
                let s = b.measure(t, &a.text, None)?;
                (w, h) = (w.max(s.0), h.max(s.1));
            }
            half = (half.0.max(w / 2.0), half.1.max(h / 2.0));
            p.v_out = out[p.v_side as usize];
            out[p.v_side as usize] += p.v_side.gap() + if p.v_side.upright() { w } else { h };
        }
        p.vt_out = out[p.v_side as usize];
        out[p.v_side as usize] += title_room(b, a, p.v_side, &area)?;
    }
    let edges = !c.between && !c.groups.iter().any(|g| matches!(g.kind, ChartKind::Bar { .. })) && n > 1;
    let bands = if edges { n - 1 } else { n } as f32;
    for p in &mut pairs {
        let a = &p.axes.cat;
        if !a.shown {
            continue;
        }
        let side = p.c_side as usize;
        p.c_out = out[side];
        if !a.labelled {
        } else if p.x.is_some() {
            out[side] += p.c_side.gap() + b.measure("0", &a.text, None)?.1;
        } else if c.categories.is_empty() {
        } else if horizontal {
            out[side] += p.c_side.gap() + b.widest(c.categories.iter().map(String::as_str), &a.text)?.min((area.right - area.left) * 0.35);
        } else {
            let band = ((area.right - area.left - out[0] - out[2]) / bands).max(0.0);
            p.names = b.names(&c.categories, a, band, (area.bottom - area.top) * 0.35)?;
            out[side] += p.c_side.gap() + p.names.room;
            if p.names.turn < 0.0 && p.c_side == Side::Bottom {
                // A slanting name reaches back past the plot's start.
                let first = b.measure(&c.categories[if a.reverse { c.categories.len() - 1 } else { 0 }], &a.text, None)?.0.min((area.bottom - area.top) * 0.35);
                out[0] = out[0].max(first * p.names.turn.to_radians().cos() - if edges { 0.0 } else { band / 2.0 });
            }
        }
        p.ct_out = out[side];
        out[side] += title_room(b, a, p.c_side, &area)?;
    }
    if horizontal {
        // The last value's label is centred on the plot's end.
        out[2] = out[2].max(half.0 - 8.0);
    }
    let plot = D2D_RECT_F { left: area.left + out[0], top: area.top + out[1] + half.1, right: area.right - out[2], bottom: area.bottom - out[3] };
    if plot.right - plot.left < 4.0 || plot.bottom - plot.top < 4.0 {
        return Ok(());
    }
    let (pw, ph) = (plot.right - plot.left, plot.bottom - plot.top);
    let band = if horizontal { ph / n as f32 } else { pw / n as f32 };

    // Gridlines, then what's written on the axes.
    for p in pairs.iter().filter(|p| p.axes.val.grid) {
        for t in &p.v.ticks {
            let k = p.v.at(*t);
            let path = if horizontal {
                let x = plot.left + k * pw;
                line_path(&[(x, plot.top), (x, plot.bottom)])
            } else {
                let y = plot.bottom - k * ph;
                line_path(&[(plot.left, y), (plot.right, y)])
            };
            b.items.push(Item::Stroke(path, c.grid_line.clone()));
        }
    }
    for p in &pairs {
        let (va, ca) = (&p.axes.val, &p.axes.cat);
        if va.shown {
            if va.labelled {
                for (t, label) in p.v.ticks.iter().zip(&p.vtexts) {
                    let along = if horizontal { plot.left + p.v.at(*t) * pw } else { plot.bottom - p.v.at(*t) * ph };
                    let (x, y, ax, ay) = p.v_side.beside(&plot, along, p.v_out + p.v_side.gap());
                    b.label(label, &va.text, x, y, ax, ay, None)?;
                }
            }
            axis_title(b, va, p.v_side, &plot, &area, p.vt_out)?;
        }
        if let Some(xs) = &p.x {
            for (t, label) in xs.ticks.iter().zip(&p.xtexts) {
                let along = plot.left + xs.at(*t) * pw;
                if ca.grid {
                    b.items.push(Item::Stroke(line_path(&[(along, plot.top), (along, plot.bottom)]), c.grid_line.clone()));
                }
                if ca.shown && ca.labelled {
                    let (x, y, ax, ay) = p.c_side.beside(&plot, along, p.c_out + p.c_side.gap());
                    b.label(label, &ca.text, x, y, ax, ay, None)?;
                }
            }
        } else if ca.shown && ca.labelled {
            let line = b.measure("0", &ca.text, None)?.1;
            let every = if horizontal { ca.skip.unwrap_or(1).max((line * 0.95 / band.max(0.01)).ceil() as usize).max(1) } else { p.names.every };
            for (i, t) in c.categories.iter().enumerate().take(n).step_by(every) {
                let along = p.category(&plot, horizontal, if edges && !horizontal { i as f32 / bands } else { (i as f32 + 0.5) / n as f32 });
                let (x, y, ax, ay) = p.c_side.beside(&plot, along, p.c_out + p.c_side.gap());
                if horizontal {
                    let wrap = (area.right - area.left) * 0.35;
                    if band * every as f32 >= line * 2.0 {
                        b.label(t, &ca.text, x, y, ax, ay, Some(wrap))?;
                    } else {
                        let t = b.shortened(t, &ca.text, wrap)?;
                        b.label(&t, &ca.text, x, y, ax, ay, None)?;
                    }
                } else if p.names.turn == 0.0 {
                    b.label(t, &ca.text, x, y, ax, ay, p.names.wrap)?;
                } else {
                    // The end nearer the plot is its last when it climbs to the right, below the plot.
                    let t = b.shortened(t, &ca.text, (area.bottom - area.top) * 0.35)?;
                    let end = if (p.names.turn < 0.0) == (p.c_side == Side::Bottom) { 1.0 } else { 0.0 };
                    let half = line / 2.0 * p.names.turn.to_radians().cos();
                    b.turned(&t, &ca.text, x, if p.c_side == Side::Bottom { y + half } else { y - half }, end, 0.5, None, p.names.turn)?;
                }
            }
        }
        if ca.shown {
            axis_title(b, ca, p.c_side, &plot, &area, p.ct_out)?;
        }
    }

    // Bars and areas first, lines and points over them.
    let mut order: Vec<(&Pair, &ChartGroup)> = pairs.iter().flat_map(|p| p.groups.iter().map(move |g| (p, *g))).collect();
    order.sort_by_key(|(_, g)| match g.kind {
        ChartKind::Area => 0,
        ChartKind::Bar { .. } => 1,
        _ => 2,
    });
    let lt = &c.labels_text;
    for (p, g) in order {
        let vpos = |v: f64| if horizontal { plot.left + p.v.at(v) * pw } else { plot.bottom - p.v.at(v) * ph };
        // Where a line's or area's point for category `i` goes across: its band's middle, or (`midCat`) evenly from
        // edge to edge.
        let point_at = |i: usize| p.category(&plot, horizontal, if edges { i as f32 / bands } else { (i as f32 + 0.5) / n as f32 });
        match g.kind {
            ChartKind::Bar { .. } => {
                let k = if g.stack == Stack::None { g.series.len() as f32 } else { 1.0 };
                let overlap = if g.stack == Stack::None { g.overlap } else { 1.0 };
                let bar = band / ((k - (k - 1.0) * overlap) + g.gap).max(0.1);
                let cluster = bar * (k - (k - 1.0) * overlap);
                // Series follow each other the way the categories do: up from the foot, or across.
                let back = horizontal != p.axes.cat.reverse;
                for cat in 0..n {
                    let start = p.category(&plot, horizontal, (cat as f32 + 0.5) / n as f32) - cluster / 2.0;
                    for (i, bottom, top) in stacked(g, cat) {
                        let s = &g.series[i];
                        let slot = if g.stack == Stack::None { i as f32 } else { 0.0 } * bar * (1.0 - overlap);
                        let a = if back { start + cluster - bar - slot } else { start + slot };
                        let (p0, p1) = (vpos(bottom), vpos(top));
                        let path = if horizontal { rect_path(p0, a, p1, a + bar) } else { rect_path(a, p0, a + bar, p1) };
                        let col = s.points.iter().find(|p| p.0 == cat).map_or(s.color, |p| p.1);
                        b.items.push(Item::Fill(path.clone(), col));
                        if let Some(l) = &s.line {
                            b.items.push(Item::Stroke(path, l.clone()));
                        }
                        if s.labels_at(cat).value {
                            let v = s.values[cat].unwrap_or(0.0);
                            let text = fmt(v, &s.format);
                            let inside = g.stack != Stack::None;
                            if horizontal {
                                let on = p1 > p0 || (p1 == p0 && !p.v.reverse);
                                let x = if inside { (p0 + p1) / 2.0 } else { p1 + if on { 4.0 } else { -4.0 } };
                                b.label(&text, lt, x, a + bar / 2.0, if inside { 0.5 } else if on { 0.0 } else { 1.0 }, 0.5, None)?;
                            } else {
                                let on = p1 < p0 || (p1 == p0 && !p.v.reverse);
                                let y = if inside { (p0 + p1) / 2.0 } else { p1 + if on { -3.0 } else { 3.0 } };
                                b.label(&text, lt, a + bar / 2.0, y, 0.5, if inside { 0.5 } else if on { 1.0 } else { 0.0 }, None)?;
                            }
                        }
                    }
                }
            }
            ChartKind::Area => {
                let mut below = vec![0.0f64; n];
                for (i, s) in g.series.iter().enumerate() {
                    let mut top = Vec::new();
                    let mut bottom = Vec::new();
                    for cat in 0..n {
                        let sv = stacked(g, cat);
                        let (b0, t0) = sv.iter().find(|x| x.0 == i).map_or((below[cat], below[cat]), |x| (x.1, x.2));
                        let x = point_at(cat);
                        top.push((x, vpos(t0)));
                        bottom.push((x, vpos(if g.stack == Stack::None { 0.0 } else { b0 })));
                        below[cat] = t0;
                    }
                    let mut pts = top.clone();
                    pts.extend(bottom.iter().rev());
                    let mut path = line_path(&pts);
                    path.cmds.push(Cmd::Close);
                    path.fill = true;
                    b.items.push(Item::Fill(path, s.color));
                    if let Some(l) = &s.line {
                        b.items.push(Item::Stroke(line_path(&top), l.clone()));
                    }
                }
            }
            ChartKind::Line | ChartKind::Scatter => {
                for (i, s) in g.series.iter().enumerate() {
                    let mut runs: Vec<Vec<(f32, f32)>> = vec![Vec::new()];
                    let mut points = Vec::new();
                    for cat in 0..s.values.len() {
                        let v = match g.kind {
                            ChartKind::Scatter => s.values[cat],
                            _ => stacked(g, cat).iter().find(|x| x.0 == i).map(|x| x.2),
                        };
                        // A log scale has no place for zero or less.
                        let v = v.filter(|v| !p.v.log || *v > 0.0);
                        let x = match &p.x {
                            Some(xs) => plot.left + xs.at(s.xs.get(cat).copied().flatten().unwrap_or(cat as f64 + 1.0)) * pw,
                            None => point_at(cat),
                        };
                        match v {
                            Some(v) => {
                                let p = (x, vpos(v));
                                runs.last_mut().unwrap().push(p);
                                points.push((cat, p, v));
                            }
                            None => runs.push(Vec::new()),
                        }
                    }
                    if let Some(l) = &s.line {
                        for r in runs.iter().filter(|r| r.len() > 1) {
                            b.items.push(Item::Stroke(line_path(r), l.clone()));
                        }
                    }
                    for (cat, p, v) in &points {
                        if s.markers {
                            b.items.push(Item::Fill(circle(p.0, p.1, 3.5), s.color));
                        }
                        if s.labels_at(*cat).value {
                            b.label(&fmt(*v, &s.format), lt, p.0, p.1 - 5.0, 0.5, 1.0, None)?;
                        }
                    }
                }
            }
            ChartKind::Pie { .. } => {}
        }
    }
    // The category axes' lines, where the values cross zero.
    for p in pairs.iter().filter(|p| p.axes.cat.shown || p.x.is_some()) {
        let k = p.v.at(0.0);
        let path = if horizontal {
            let x = plot.left + k * pw;
            line_path(&[(x, plot.top), (x, plot.bottom)])
        } else {
            let y = plot.bottom - k * ph;
            line_path(&[(plot.left, y), (plot.right, y)])
        };
        if c.axis_line.color.a > 0.0 {
            b.items.push(Item::Stroke(path, c.axis_line.clone()));
        }
    }
    Ok(())
}

impl Pair<'_> {
    /// Where a share (0..1) of the way through the categories is on the slide: from the left, or for bars from the foot,
    /// or the other way when the axis is reversed.
    fn category(&self, plot: &D2D_RECT_F, horizontal: bool, k: f32) -> f32 {
        let k = if self.axes.cat.reverse != horizontal { 1.0 - k } else { k };
        if horizontal { plot.top + k * (plot.bottom - plot.top) } else { plot.left + k * (plot.right - plot.left) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_round_and_hold_zero() {
        assert_eq!(nice_scale(1.5, 3.0, None, None, None, true), (0.0, 3.5, 0.5));
        assert_eq!(nice_scale(12.0, 87.0, None, None, None, true), (0.0, 100.0, 20.0));
        // Values far from zero keep their own range.
        assert_eq!(nice_scale(1000.0, 1050.0, None, None, None, true), (1000.0, 1060.0, 10.0));
        assert_eq!(nice_scale(-20.0, 30.0, None, None, None, true), (-30.0, 40.0, 10.0));
        assert_eq!(nice_scale(0.0, 10.0, Some(2.0), Some(8.0), None, true).0, 2.0);
    }

    fn axis() -> Axis {
        let text = ChartText { font: "Segoe UI".into(), size: 12.0, color: Color::BLACK, bold: false };
        Axis { shown: true, labelled: true, labels: LabelsAt::Next, grid: false, min: None, max: None, step: None, log: None, reverse: false, crosses_max: false, skip: None, turn: None, title: None, format: None, text }
    }

    #[test]
    fn scales_keep_to_the_axis() {
        let scale = |a: &Axis, lo, hi, least| Scale::new(a, (lo, hi), least, true, (a.min, a.max));
        assert_eq!(scale(&Axis { step: Some(25.0), ..axis() }, 10.0, 45.0, 10.0).ticks, [0.0, 25.0, 50.0]);
        // A step far too small for the values isn't followed.
        assert!(scale(&Axis { step: Some(0.001), ..axis() }, 0.0, 5e6, 1.0).ticks.len() < 20);
        let log = scale(&Axis { log: Some(10.0), ..axis() }, 0.0, 5000.0, 20.0);
        assert_eq!(log.ticks.iter().map(|t| t.round()).collect::<Vec<_>>(), [10.0, 100.0, 1000.0, 10000.0]);
        assert!((log.at(100.0) - 1.0 / 3.0).abs() < 1e-5 && log.at(0.0) == 0.0);
        let back = scale(&Axis { reverse: true, ..axis() }, 0.0, 95.0, 5.0);
        assert!(back.at(0.0) == 1.0 && back.at(100.0) == 0.0);
        // Ends a damaged file gives.
        let odd = scale(&Axis { min: Some(1e308), max: Some(-1e308), ..axis() }, 0.0, 1.0, 1.0);
        assert!(odd.lo < odd.hi && !odd.ticks.is_empty());
    }

    #[test]
    fn category_names_never_touch() {
        let mut e = Engine::new().unwrap();
        let mut b = Builder { e: &mut e, items: Vec::new(), labels: Vec::new(), turned: Vec::new() };
        let days: Vec<String> = (0..250).map(|i| format!("2026-01-{i:03}")).collect();
        let mut names = |c: &[String], a: &Axis, band: f32| b.names(c, a, band, 200.0).unwrap();
        let few = names(&days[..4], &axis(), 200.0);
        assert_eq!((few.every, few.turn), (1, 0.0));
        let some = names(&days[..20], &axis(), 45.0);
        assert_eq!((some.every, some.turn), (1, -45.0));
        let many = names(&days, &axis(), 4.0);
        assert!(many.turn == -90.0 && many.every as f32 * 4.0 >= 20.0 && many.every < 10, "{many:?}");
        // Level when the file says so: fewer of them.
        let level = names(&days, &Axis { turn: Some(0.0), ..axis() }, 4.0);
        assert!(level.turn == 0.0 && level.every as f32 * 4.0 > 70.0, "{level:?}");
        assert_eq!(names(&days, &Axis { skip: Some(50), ..axis() }, 4.0).every, 50);
    }
}
