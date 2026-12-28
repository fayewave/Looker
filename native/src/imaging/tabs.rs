//! Tab stops, for Word documents and slides. DirectWrite only has evenly spaced ones, so each tab is an inline object
//! in the layout, and how wide it is is worked out here.

use windows::Win32::Graphics::DirectWrite::*;

/// A paragraph that wraps with more tabs than this keeps DirectWrite's (each takes a layout of its own to place).
const MAX_WRAPPED_TABS: usize = 40;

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

/// A paragraph's stops, measured from the edge its indents are measured from.
pub struct Stops<'a> {
    /// The ones it sets, in order.
    pub set: &'a [Tab],
    /// How far apart they are past those.
    pub default: f32,
    /// Where its lines start, and whether its first starts before them (their edge is a stop then).
    pub left: f32,
    pub hanging: bool,
}

impl Stops<'_> {
    /// The paragraph's own stop after `here`: one it sets, or a hanging indent's edge.
    fn after(&self, here: f32) -> Option<Tab> {
        let set = self.set.iter().find(|s| s.kind != TabKind::Clear && s.pos > here + 0.5).copied();
        let hung = self.hanging && here < self.left - 0.5 && set.is_none_or(|s| s.pos > self.left);
        if hung { Some(Tab { pos: self.left, kind: TabKind::Left, dots: false }) } else { set }
    }

    /// How wide a tab at `here` is with `seg` of text after it, and whether dots fill it.
    fn width(&self, here: f32, seg: f32) -> (f32, bool) {
        let def = self.default.max(6.0);
        let (to, dots) = match self.after(here) {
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
}

/// How wide each of the tabs `at` these places is in a paragraph laid out at `width`, and whether dots fill it: worked out
/// on a one-line layout, or line by line when the paragraph wraps or `breaks` lines. None: too many, plain tabs then.
/// `lay` lays it out left aligned at a width (None: on one endless line) with the tabs this wide.
pub fn widths(at: &[usize], breaks: bool, width: f32, stops: &Stops, lay: &mut dyn FnMut(Option<f32>, &[(f32, bool)]) -> Result<IDWriteTextLayout, String>) -> Result<Option<Vec<(f32, bool)>>, String> {
    let left = stops.left;
    let mut widths = vec![(0.0, false); at.len()];
    if !breaks {
        // Where each tab starts with no room taken yet.
        let l = lay(None, &widths)?;
        let mut end = DWRITE_TEXT_METRICS::default();
        unsafe { l.GetMetrics(&mut end).map_err(|e| e.message().to_string())? };
        let end = end.widthIncludingTrailingWhitespace;
        // `shift`: how far the tabs so far have moved what follows them.
        let mut shift = 0.0;
        for (i, &pos) in at.iter().enumerate() {
            let x = x_at(&l, pos, false);
            let next = at.get(i + 1).map_or(end, |&n| x_at(&l, n, false));
            widths[i] = stops.width(x + shift + left, (next - x).max(0.0));
            shift += widths[i].0;
        }
        if end + shift <= width + 1.0 {
            return Ok(Some(widths));
        }
        widths.fill((0.0, false));
    }
    if at.len() > MAX_WRAPPED_TABS {
        return Ok(None);
    }
    // Each in turn, on the line it's on once those before it have their widths.
    for (i, &pos) in at.iter().enumerate() {
        let l = lay(Some(width), &widths)?;
        let mut line_end = 0;
        for m in line_metrics(&l) {
            line_end += m.length as usize;
            if line_end > pos {
                break;
            }
        }
        let x = x_at(&l, pos, false);
        let next = match at.get(i + 1) {
            Some(&n) if n < line_end => x_at(&l, n, false),
            _ => x_at(&l, line_end.max(pos + 1) - 1, true),
        };
        let seg = (next - x).max(0.0);
        let (w, dots) = stops.width(x + left, seg);
        // (One past the edge ends its line; before a right-hand stop the text after it still has to fit.)
        let room = if stops.after(x + left).is_some_and(|s| s.kind != TabKind::Left) { width - x - seg } else { width - x };
        widths[i] = (w.min(room - 0.05).max(0.0), dots);
    }
    Ok(Some(widths))
}

/// Where a character starts (or ends) across.
pub fn x_at(l: &IDWriteTextLayout, pos: usize, trailing: bool) -> f32 {
    let (mut x, mut y) = (0.0, 0.0);
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    unsafe {
        let _ = l.HitTestTextPosition(pos as u32, trailing, &mut x, &mut y, &mut m);
    }
    x
}

pub fn line_metrics(l: &IDWriteTextLayout) -> Vec<DWRITE_LINE_METRICS> {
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
