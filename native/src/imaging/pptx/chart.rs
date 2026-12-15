//! A slide's chart laid out into what Direct2D draws: filled outlines (bars, areas, slices, markers), lines
//! (series, gridlines, axes) and labels (title, legend, axis and data labels, as text the slide's selection and
//! find see), all in slide coordinates, from the values the chart part caches (nothing is recalculated). Office's
//! look: the value axis's scale picked as Excel picks it (round steps, zero in it unless the values sit far
//! from it), the first category of a bar chart at the bottom, slices from twelve o'clock clockwise.

use super::model::{ChartGroup, ChartKind, ChartText, LegendAt, Stack};
use super::*;

pub(super) enum Item {
    Fill(Outline, Color),
    Stroke(Outline, Line),
}

pub(super) struct LaidChart {
    pub items: Vec<Item>,
    pub text: LaidText,
    pub fill: Fill,
    pub border: Option<Line>,
    pub frame: D2D_RECT_F,
}

fn fmt(v: f64, code: &str) -> String {
    crate::xlsx::numfmt::format(v, code, false).text
}

fn rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> Outline {
    let (l, r, t, b) = (x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1));
    Outline { cmds: vec![Cmd::Move(l, t), Cmd::Line(r, t), Cmd::Line(r, b), Cmd::Line(l, b), Cmd::Close], fill: true, stroke: true }
}

fn line_path(pts: &[(f32, f32)]) -> Outline {
    Outline { cmds: pts.iter().enumerate().map(|(i, &(x, y))| if i == 0 { Cmd::Move(x, y) } else { Cmd::Line(x, y) }).collect(), fill: false, stroke: true }
}

fn circle(x: f32, y: f32, r: f32) -> Outline {
    let mut cmds = vec![Cmd::Move(x + r, y)];
    model::arc(&mut cmds, x, y, r, r, 0.0, 360.0);
    cmds.push(Cmd::Close);
    Outline { cmds, fill: true, stroke: true }
}

/// A value scale Excel would pick: (low, high, step).
pub(super) fn nice_scale(lo: f64, hi: f64, min: Option<f64>, max: Option<f64>, zero: bool) -> (f64, f64, f64) {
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
    let step = [1.0, 2.0, 5.0, 10.0].iter().map(|k| k * mag).find(|s| *s >= raw * 0.999).unwrap_or(10.0 * mag);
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
            Ok(LaidPara { layout: l, x: 0.0, y: 0.0, colors: vec![(0, n, t.color)], highlights: Vec::new(), bullet: None, chars, spaced: false })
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

struct Builder<'e> {
    e: &'e mut Engine,
    items: Vec<Item>,
    labels: Vec<LaidPara>,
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
    let mut b = Builder { e, items: Vec::new(), labels: Vec::new() };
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
    let text = LaidText { m: Matrix3x2::identity(), paras: std::mem::take(&mut b.labels) };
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
        let path = Outline { cmds, fill: true, stroke: true };
        b.items.push(Item::Fill(path.clone(), col));
        if let Some(l) = &s.line {
            b.items.push(Item::Stroke(path, l.clone()));
        }
        let l = &g.labels;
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

fn axes(b: &mut Builder, c: &model::Chart, area: D2D_RECT_F) -> Result<(), String> {
    let scatter = c.groups.iter().all(|g| g.kind == ChartKind::Scatter);
    let horizontal = c.groups.iter().any(|g| matches!(g.kind, ChartKind::Bar { horizontal: true }));
    let n = c.categories.len().max(c.groups.iter().flat_map(|g| g.series.iter().map(|s| s.values.len())).max().unwrap_or(0)).max(1);
    // The values' extent.
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    let mut zero = false;
    let mut percent = false;
    for g in &c.groups {
        zero |= matches!(g.kind, ChartKind::Bar { .. } | ChartKind::Area);
        percent |= g.stack == Stack::Percent;
        for cat in 0..n {
            for (_, bottom, top) in stacked(g, cat) {
                lo = lo.min(bottom.min(top));
                hi = hi.max(bottom.max(top));
                if g.stack == Stack::None && g.kind != ChartKind::Scatter {
                    // Bars start at zero, but a line's values alone set its extent.
                    if !matches!(g.kind, ChartKind::Bar { .. } | ChartKind::Area) {
                        lo = lo.min(top);
                    }
                }
            }
        }
    }
    if lo > hi {
        (lo, hi) = (0.0, 1.0);
    }
    if !matches!(c.groups.iter().map(|g| g.kind).next(), Some(ChartKind::Bar { .. } | ChartKind::Area)) && c.groups.iter().all(|g| g.stack == Stack::None) {
        // Lines and scatter: only the values, then Excel's zero rule.
        let vals: Vec<f64> = c.groups.iter().flat_map(|g| g.series.iter().flat_map(|s| s.values.iter().flatten().copied())).collect();
        if let (Some(a), Some(z)) = (vals.iter().copied().reduce(f64::min), vals.iter().copied().reduce(f64::max)) {
            (lo, hi) = (a, z);
        }
        zero = true;
    }
    // A 100 % chart runs to 100 % exactly.
    let (vmin, vmax) = if percent { (c.val_axis.min.or(Some(if lo < 0.0 { -1.0 } else { 0.0 })), c.val_axis.max.or(Some(if hi > 0.0 { 1.0 } else { 0.0 }))) } else { (c.val_axis.min, c.val_axis.max) };
    let (vlo, vhi, vstep) = nice_scale(lo, hi, vmin, vmax, zero);
    let vformat = if percent { "0%".to_string() } else { c.val_axis.format.clone().or_else(|| c.groups.first().and_then(|g| g.series.first()).map(|s| s.format.clone())).unwrap_or_else(|| "General".into()) };
    let ticks: Vec<f64> = (0..=((vhi - vlo) / vstep).round() as usize).map(|i| vlo + vstep * i as f64).collect();
    let vtexts: Vec<String> = ticks.iter().map(|t| fmt(if t.abs() < vstep * 1e-9 { 0.0 } else { *t }, &vformat)).collect();
    // Scatter's x scale.
    let xs: Vec<f64> = c.groups.iter().flat_map(|g| g.series.iter().flat_map(|s| s.xs.iter().flatten().copied())).collect();
    let (xlo, xhi, xstep) = match (xs.iter().copied().reduce(f64::min), xs.iter().copied().reduce(f64::max)) {
        (Some(a), Some(z)) => nice_scale(a, z, c.x_axis.min, c.x_axis.max, true),
        _ => (0.0, n as f64, 1.0),
    };
    let xformat = c.x_axis.format.clone().unwrap_or_else(|| "General".into());
    let xticks: Vec<f64> = (0..=((xhi - xlo) / xstep).round() as usize).map(|i| xlo + xstep * i as f64).collect();

    // Room for the axis labels.
    let vt = &c.val_axis.text;
    let ct = &c.cat_axis.text;
    let vsize: Vec<(f32, f32)> = if c.val_axis.shown { vtexts.iter().map(|t| b.measure(t, vt, None)).collect::<Result<_, _>>()? } else { Vec::new() };
    let vw = vsize.iter().map(|s| s.0).fold(0.0, f32::max);
    let vh = vsize.iter().map(|s| s.1).fold(0.0, f32::max);
    let mut plot = area;
    let (cat_w, cat_shown) = (if horizontal { (area.bottom - area.top) / n as f32 } else { (area.right - area.left - vw - 6.0) / n as f32 }, c.cat_axis.shown && !c.categories.is_empty());
    if scatter {
        let xh = if c.x_axis.shown { b.measure("0", &c.x_axis.text, None)?.1 } else { 0.0 };
        plot.left += if c.val_axis.shown { vw + 6.0 } else { 0.0 };
        plot.bottom -= if c.x_axis.shown { xh + 4.0 } else { 0.0 };
    } else if horizontal {
        let cw = if cat_shown { c.categories.iter().map(|t| b.measure(t, ct, Some((area.right - area.left) * 0.35))).collect::<Result<Vec<_>, _>>()?.iter().map(|s| s.0).fold(0.0, f32::max) } else { 0.0 };
        plot.left += cw + if cat_shown { 6.0 } else { 0.0 };
        plot.bottom -= if c.val_axis.shown { vh + 4.0 } else { 0.0 };
    } else {
        let ch = if cat_shown { c.categories.iter().map(|t| b.measure(t, ct, Some(cat_w.max(8.0)))).collect::<Result<Vec<_>, _>>()?.iter().map(|s| s.1).fold(0.0, f32::max) } else { 0.0 };
        plot.left += if c.val_axis.shown { vw + 6.0 } else { 0.0 };
        plot.bottom -= ch + if cat_shown { 4.0 } else { 0.0 };
    }
    plot.top += vh / 2.0;
    if plot.right - plot.left < 4.0 || plot.bottom - plot.top < 4.0 {
        return Ok(());
    }
    let (pw, ph) = (plot.right - plot.left, plot.bottom - plot.top);
    // Value to screen along the value axis, and the category bands.
    let vpos = |v: f64| -> f32 {
        let k = ((v - vlo) / (vhi - vlo)) as f32;
        if horizontal { plot.left + k * pw } else { plot.bottom - k * ph }
    };
    let xpos = |v: f64| -> f32 { plot.left + ((v - xlo) / (xhi - xlo)) as f32 * pw };
    let band = if horizontal { ph / n as f32 } else { pw / n as f32 };
    // A category's band start (the first category at the left, or at the bottom for bars).
    let band_at = |i: usize| -> f32 { if horizontal { plot.bottom - band * (i + 1) as f32 } else { plot.left + band * i as f32 } };
    // Where a line's or area's point for category `i` goes across: its band's middle, or (`midCat`) evenly from
    // edge to edge.
    let edges = !c.between && !c.groups.iter().any(|g| matches!(g.kind, ChartKind::Bar { .. })) && n > 1;
    let point_at = |i: usize| -> f32 { if edges { plot.left + pw * i as f32 / (n - 1) as f32 } else { band_at(i) + band / 2.0 } };

    // Gridlines and the value labels.
    for (t, label) in ticks.iter().zip(&vtexts) {
        let p = vpos(*t);
        if c.val_axis.grid {
            let path = if horizontal { line_path(&[(p, plot.top), (p, plot.bottom)]) } else { line_path(&[(plot.left, p), (plot.right, p)]) };
            b.items.push(Item::Stroke(path, c.grid_line.clone()));
        }
        if c.val_axis.shown {
            if horizontal {
                b.label(label, vt, p, plot.bottom + 4.0, 0.5, 0.0, None)?;
            } else {
                b.label(label, vt, plot.left - 6.0, p, 1.0, 0.5, None)?;
            }
        }
    }
    if scatter {
        for t in &xticks {
            let p = xpos(*t);
            if c.x_axis.grid {
                b.items.push(Item::Stroke(line_path(&[(p, plot.top), (p, plot.bottom)]), c.grid_line.clone()));
            }
            if c.x_axis.shown {
                b.label(&fmt(*t, &xformat), &c.x_axis.text, p, plot.bottom + 4.0, 0.5, 0.0, None)?;
            }
        }
    } else if cat_shown {
        for (i, t) in c.categories.iter().enumerate().take(n) {
            let mid = if horizontal { band_at(i) + band / 2.0 } else { point_at(i) };
            if horizontal {
                b.label(t, ct, plot.left - 6.0, mid, 1.0, 0.5, Some((area.right - area.left) * 0.35))?;
            } else {
                b.label(t, ct, mid, plot.bottom + 4.0, 0.5, 0.0, Some(band.max(8.0)))?;
            }
        }
    }

    // Bars and areas first, lines and points over them.
    let mut order: Vec<&ChartGroup> = c.groups.iter().collect();
    order.sort_by_key(|g| match g.kind {
        ChartKind::Area => 0,
        ChartKind::Bar { .. } => 1,
        _ => 2,
    });
    let base = vpos(0f64.clamp(vlo, vhi));
    let lt = &c.labels_text;
    for g in order {
        match g.kind {
            ChartKind::Bar { .. } => {
                let k = if g.stack == Stack::None { g.series.len() as f32 } else { 1.0 };
                let overlap = if g.stack == Stack::None { g.overlap } else { 1.0 };
                let bar = band / ((k - (k - 1.0) * overlap) + g.gap).max(0.1);
                let cluster = bar * (k - (k - 1.0) * overlap);
                for cat in 0..n {
                    let start = band_at(cat) + (band - cluster) / 2.0;
                    for (i, bottom, top) in stacked(g, cat) {
                        let s = &g.series[i];
                        let slot = if g.stack == Stack::None { i as f32 } else { 0.0 };
                        let a = if horizontal { start + cluster - bar - slot * bar * (1.0 - overlap) } else { start + slot * bar * (1.0 - overlap) };
                        let (p0, p1) = (vpos(bottom.clamp(vlo, vhi)), vpos(top.clamp(vlo, vhi)));
                        let path = if horizontal { rect_path(p0, a, p1, a + bar) } else { rect_path(a, p0, a + bar, p1) };
                        let col = s.points.iter().find(|p| p.0 == cat).map_or(s.color, |p| p.1);
                        b.items.push(Item::Fill(path.clone(), col));
                        if let Some(l) = &s.line {
                            b.items.push(Item::Stroke(path, l.clone()));
                        }
                        if g.labels.value {
                            let v = s.values[cat].unwrap_or(0.0);
                            let text = fmt(v, &s.format);
                            let inside = g.stack != Stack::None;
                            if horizontal {
                                let x = if inside { (p0 + p1) / 2.0 } else { p1 + if top >= bottom { 4.0 } else { -4.0 } };
                                b.label(&text, lt, x, a + bar / 2.0, if inside { 0.5 } else if top >= bottom { 0.0 } else { 1.0 }, 0.5, None)?;
                            } else {
                                let y = if inside { (p0 + p1) / 2.0 } else { p1 + if top >= bottom { -3.0 } else { 3.0 } };
                                b.label(&text, lt, a + bar / 2.0, y, 0.5, if inside { 0.5 } else if top >= bottom { 1.0 } else { 0.0 }, None)?;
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
                        top.push((x, vpos(t0.clamp(vlo, vhi))));
                        bottom.push((x, if g.stack == Stack::None { base } else { vpos(b0.clamp(vlo, vhi)) }));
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
                        let x = match g.kind {
                            ChartKind::Scatter => s.xs.get(cat).copied().flatten().map(xpos).or(Some(xpos(cat as f64 + 1.0))),
                            _ => Some(point_at(cat)),
                        };
                        match (v, x) {
                            (Some(v), Some(x)) => {
                                let p = (x, vpos(v.clamp(vlo, vhi)));
                                runs.last_mut().unwrap().push(p);
                                points.push((p, v));
                            }
                            _ => runs.push(Vec::new()),
                        }
                    }
                    if let Some(l) = &s.line {
                        for r in runs.iter().filter(|r| r.len() > 1) {
                            b.items.push(Item::Stroke(line_path(r), l.clone()));
                        }
                    }
                    for (p, v) in &points {
                        if s.markers {
                            b.items.push(Item::Fill(circle(p.0, p.1, 3.5), s.color));
                        }
                        if g.labels.value {
                            b.label(&fmt(*v, &s.format), lt, p.0, p.1 - 5.0, 0.5, 1.0, None)?;
                        }
                    }
                }
            }
            ChartKind::Pie { .. } => {}
        }
    }
    // The category axis's line, where the values cross zero.
    if c.cat_axis.shown || scatter {
        let path = if horizontal { line_path(&[(base, plot.top), (base, plot.bottom)]) } else { line_path(&[(plot.left, base), (plot.right, base)]) };
        if c.axis_line.color.a > 0.0 {
            b.items.push(Item::Stroke(path, c.axis_line.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_round_and_hold_zero() {
        assert_eq!(nice_scale(1.5, 3.0, None, None, true), (0.0, 3.5, 0.5));
        assert_eq!(nice_scale(12.0, 87.0, None, None, true), (0.0, 100.0, 20.0));
        // Values far from zero keep their own range.
        assert_eq!(nice_scale(1000.0, 1050.0, None, None, true), (1000.0, 1060.0, 10.0));
        assert_eq!(nice_scale(-20.0, 30.0, None, None, true), (-30.0, 40.0, 10.0));
        assert_eq!(nice_scale(0.0, 10.0, Some(2.0), Some(8.0), true).0, 2.0);
    }
}
