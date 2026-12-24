//! Continuous corners, as Apple draws them (every corner in the app): each eases out of the straight
//! edge over 1.53 x its radius instead of starting a circle's quarter turn abruptly. A side with less room than that
//! goes back towards round by as much as it's short, so pills and circles stay round.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::core::{Interface, Result};

/// How far along the edge a corner starts, in radii.
pub const REACH: f32 = 1.528_664_8;

/// Corners under this radius are drawn round: a bar's or a line's end, where nobody could see the difference.
const SMALLEST: f32 = 2.0;

/// The published iOS 7 `UIBezierPath` corner, three cubics in units of the radius: how far back along the edge coming
/// in, and how far in from it.
const APPLE: [(f32, f32); 10] = [
    (REACH, 0.0),
    (1.088_493, 0.0),
    (0.868_406_9, 0.0),
    (0.669_934_3, 0.065_496),
    (0.372_828_3, 0.187_617),
    (0.187_617, 0.372_828_3),
    (0.065_496, 0.669_934_3),
    (0.0, 0.868_406_9),
    (0.0, 1.088_493),
    (0.0, REACH),
];

/// A circle's quarter turn cut into the same three pieces.
const ROUND: [(f32, f32); 10] = [
    (1.0, 0.0),
    (0.886_57, 0.0),
    (0.773_97, 0.019_31),
    (0.667_01, 0.057_08),
    (0.381_95, 0.157_74),
    (0.157_74, 0.381_95),
    (0.057_08, 0.667_01),
    (0.019_31, 0.773_97),
    (0.0, 0.886_57),
    (0.0, 1.0),
];

/// The radius `r`'s corners get (never more than half its shorter side) and how continuous they are: 1 Apple's, 0
/// round, where there's no room.
pub fn fit(r: &D2D_RECT_F, radius: f32) -> (f32, f32) {
    let half = (r.right - r.left).min(r.bottom - r.top) / 2.0;
    let radius = radius.min(half).max(0.0);
    if radius <= 0.0 {
        return (0.0, 0.0);
    }
    (radius, ((half / radius - 1.0) / (REACH - 1.0)).clamp(0.0, 1.0))
}

/// One corner's curve for `fit`'s answer.
pub fn corner(radius: f32, k: f32) -> [(f32, f32); 10] {
    std::array::from_fn(|i| {
        let (a, b) = (ROUND[i], APPLE[i]);
        ((a.0 + (b.0 - a.0) * k) * radius, (a.1 + (b.1 - a.1) * k) * radius)
    })
}

fn at(x: f32, y: f32) -> windows_numerics::Vector2 {
    windows_numerics::Vector2 { X: x, Y: y }
}

/// Adds one corner to a path that's at its start: `to` places a point of it (back along the edge, in from it).
pub fn add(sink: &ID2D1GeometrySink, curve: &[(f32, f32); 10], to: impl Fn(f32, f32) -> (f32, f32)) {
    let p = |i: usize| {
        let (x, y) = to(curve[i].0, curve[i].1);
        at(x, y)
    };
    for s in [1, 4, 7] {
        unsafe { sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: p(s), point2: p(s + 1), point3: p(s + 2) }) };
    }
}

/// `r` with continuous corners.
pub fn path(factory: &ID2D1Factory, r: &D2D_RECT_F, radius: f32) -> Result<ID2D1PathGeometry> {
    let (radius, k) = fit(r, radius);
    let c = corner(radius, k);
    let e = c[0].0;
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(at(r.right - e, r.top), D2D1_FIGURE_BEGIN_FILLED);
        add(&sink, &c, |a, b| (r.right - a, r.top + b));
        sink.AddLine(at(r.right, r.bottom - e));
        add(&sink, &c, |a, b| (r.right - b, r.bottom - a));
        sink.AddLine(at(r.left + e, r.bottom));
        add(&sink, &c, |a, b| (r.left + a, r.bottom - b));
        sink.AddLine(at(r.left, r.top + e));
        add(&sink, &c, |a, b| (r.left + b, r.top + a));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geo)
    }
}

/// What `path` leaves out of `r`'s bottom left corner (or its right one), and `over` more past the curve so no trace of its
/// edge shows: filled, the corner is square. Nothing further in is touched, so what's drawn there stays.
pub fn outside_bottom(factory: &ID2D1Factory, r: &D2D_RECT_F, radius: f32, over: f32, right: bool) -> Result<ID2D1PathGeometry> {
    let (radius, k) = fit(r, radius);
    let c = corner(radius, k);
    let e = c[0].0 + over;
    let x = |v: f32| if right { r.right - v } else { r.left + v };
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(at(x(e), r.bottom - over), D2D1_FIGURE_BEGIN_FILLED);
        add(&sink, &c, |a, b| (x(a + over), r.bottom - b - over));
        sink.AddLine(at(x(0.0), r.bottom - e));
        sink.AddLine(at(x(0.0), r.bottom));
        sink.AddLine(at(x(e), r.bottom));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geo)
    }
}

/// A box with this app's corners, ready to fill or stroke: Direct2D's own rounded rectangle where they're round (or too
/// small to tell), a path where they're continuous. A path costs a microsecond more, made and drawn: no need to keep it.
pub enum Shape {
    Round(D2D1_ROUNDED_RECT),
    Path(ID2D1PathGeometry),
}

impl Shape {
    pub fn new(dc: &ID2D1DeviceContext, r: D2D_RECT_F, radius: f32) -> Self {
        let factory = || unsafe { dc.GetFactory() };
        if radius >= SMALLEST && fit(&r, radius).1 > 0.0
            && let Ok(p) = factory().and_then(|f| path(&f, &r, radius))
        {
            return Self::Path(p);
        }
        Self::Round(D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius })
    }

    pub fn fill(&self, dc: &ID2D1DeviceContext, brush: &ID2D1Brush) {
        unsafe {
            match self {
                Self::Round(r) => dc.FillRoundedRectangle(r, brush),
                Self::Path(p) => dc.FillGeometry(p, brush, None),
            }
        }
    }

    /// A line `width` wide along the shape's edge, half of it either side.
    pub fn stroke(&self, dc: &ID2D1DeviceContext, brush: &ID2D1Brush, width: f32) {
        unsafe {
            match self {
                Self::Round(r) => dc.DrawRoundedRectangle(r, brush, width, None),
                Self::Path(p) => dc.DrawGeometry(p, brush, width, None),
            }
        }
    }

    /// As a geometry, for a clip or a group.
    pub fn geometry(&self, dc: &ID2D1DeviceContext) -> Result<ID2D1Geometry> {
        match self {
            Self::Round(r) => unsafe { dc.GetFactory()?.CreateRoundedRectangleGeometry(r)?.cast() },
            Self::Path(p) => p.cast(),
        }
    }
}

/// The distance to the outline of a `w` x `h` box at (x, y) in it, negative inside (`lens.hlsl`'s `outline`, for what's
/// worked out a pixel at a time).
#[cfg(test)]
pub fn distance(x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let (r, k) = fit(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, radius);
    distance_at(x, y, w, h, r, k)
}

/// [`distance`] with `fit`'s answer given (the corners of a bigger box than this one).
pub fn distance_at(x: f32, y: f32, w: f32, h: f32, r: f32, k: f32) -> f32 {
    let e = r * (1.0 + (REACH - 1.0) * k);
    let (ax, ay) = ((x - w / 2.0).abs() - w / 2.0 + e, (y - h / 2.0).abs() - h / 2.0 + e);
    if e <= 0.0 || ax.max(ay) < 0.0 {
        return ax.max(ay) - e;
    }
    let n = 2.0 + 1.26 * k;
    let (cx, cy) = (ax.max(1e-4) / e, ay.max(1e-4) / e);
    let l = (cx.powf(n) + cy.powf(n)).powf(1.0 / n);
    let slope = ((cx / l).powf(n - 1.0)).hypot((cy / l).powf(n - 1.0));
    (l - 1.0) * e / slope
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(w: f32, h: f32) -> D2D_RECT_F {
        D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }
    }

    /// Circles and pills are round, a shape with room has Apple's corners, and no corner reaches past the middle of
    /// a side.
    #[test]
    fn corners_fit_their_shape() {
        assert_eq!(fit(&rect(16.0, 16.0), 8.0), (8.0, 0.0));
        assert_eq!(fit(&rect(90.0, 20.0), 99.0), (10.0, 0.0));
        assert_eq!(fit(&rect(90.0, 32.0), 6.0), (6.0, 1.0));
        assert_eq!(fit(&rect(90.0, 32.0), 0.0), (0.0, 0.0));
        for h in 1..60 {
            let (r, k) = fit(&rect(90.0, h as f32), 10.0);
            assert!(corner(r, k)[0].0 <= h as f32 / 2.0 + 1e-3, "{h}");
        }
        // Round really is: every joint a radius from the centre.
        for (x, y) in [ROUND[0], ROUND[3], ROUND[6], ROUND[9]] {
            assert!(((1.0 - x).hypot(1.0 - y) - 1.0).abs() < 1e-3);
        }
    }

    /// The per-pixel outline runs along the drawn one.
    #[test]
    fn distance_matches_the_path() {
        for (w, h) in [(80.0, 60.0), (80.0, 26.0), (80.0, 20.0)] {
            let (r, k) = fit(&rect(w, h), 10.0);
            let c = corner(r, k);
            for i in [0, 3, 6, 9] {
                let d = distance(c[i].0, c[i].1, w, h, 10.0);
                assert!(d.abs() < 0.2, "{w}x{h} joint {i}: {d}");
            }
            assert!(distance(w / 2.0, h / 2.0, w, h, 10.0) < -9.0);
            assert!(distance(0.0, 0.0, w, h, 10.0) > 1.0);
        }
    }
}
