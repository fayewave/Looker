//! Splitting a face of more than three corners into triangles (OBJ, PLY; glTF only has triangles). A convex face is
//! a fan from its first corner. One with a dent, such as an L, was fanned too, and the fan covered the
//! dent (found 2026-12-30): it's cut up ear by ear instead.

/// A face with more corners than this is fanned without a look: cutting ears off takes time by the square.
const MOST: usize = 8192;
/// How many corners are looked at per corner of the face before giving up and fanning it.
const LOOKS: usize = 4096;

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// The face's normal by Newell's method, twice its area long: right for any flat polygon, dented or not. Taken from the
/// first corner, so that a face far from the origin keeps its digits.
pub fn normal(p: &[[f64; 3]]) -> [f64; 3] {
    let mut n = [0.0; 3];
    for i in 0..p.len() {
        let (a, b) = (sub(p[i], p[0]), sub(p[(i + 1) % p.len()], p[0]));
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

fn fan(n: usize, out: &mut Vec<[usize; 3]>) {
    out.extend((1..n.saturating_sub(1)).map(|i| [0, i, i + 1]));
}

/// The face's triangles, as places in `p`, wound as the face is. `n` is its `normal`.
pub fn triangles(p: &[[f64; 3]], n: [f64; 3], out: &mut Vec<[usize; 3]>) {
    out.clear();
    // Seen along the axis it faces most, the right way round.
    let k = (0..3).fold(0, |k, i| if n[i].abs() > n[k].abs() { i } else { k });
    if p.len() <= 3 || p.len() > MOST || n[k] == 0.0 || !n[k].is_finite() {
        return fan(p.len(), out);
    }
    let (u, v) = if n[k] > 0.0 { ((k + 1) % 3, (k + 2) % 3) } else { ((k + 2) % 3, (k + 1) % 3) };
    let q: Vec<[f64; 2]> = p.iter().map(|c| sub(*c, p[0])).map(|c| [c[u], c[v]]).collect();
    if (0..q.len()).all(|i| turn(&q, (i + q.len() - 1) % q.len(), i, (i + 1) % q.len()) != Turn::Right) {
        return fan(p.len(), out);
    }
    if !ears(&q, out) {
        out.clear();
        fan(p.len(), out);
    }
}

#[derive(PartialEq)]
enum Turn {
    Left,
    Straight,
    Right,
}

/// Twice the area of a, b, c: positive when they go round to the left.
fn cross(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
}

/// Which way the outline turns at `b`. Next to nothing is straight on: coordinates written with six digits don't
/// line up exactly.
fn turn(q: &[[f64; 2]], a: usize, b: usize, c: usize) -> Turn {
    let len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2);
    let x = cross(q[a], q[b], q[c]);
    if x.abs() <= 1e-6 * (len(q[a], q[b]) + len(q[b], q[c])) {
        Turn::Straight
    } else if x > 0.0 {
        Turn::Left
    } else {
        Turn::Right
    }
}

/// Cuts corners off that hold no other corner until a triangle is left. False when none can be (an outline that
/// crosses itself) or it takes too long.
fn ears(q: &[[f64; 2]], out: &mut Vec<[usize; 3]>) -> bool {
    let n = q.len();
    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    // Only a corner that doesn't turn left can be inside another's triangle first.
    let mut dent: Vec<bool> = (0..n).map(|i| turn(q, prev[i], i, next[i]) != Turn::Left).collect();
    let (mut i, mut left, mut missed, mut looks) = (0, n, 0, LOOKS * n);
    while left > 3 {
        let (a, c) = (prev[i], next[i]);
        let ear = match turn(q, a, i, c) {
            Turn::Straight => true, // nothing to cut off
            Turn::Right => false,
            Turn::Left => {
                let mut j = next[c];
                while j != a && !(dent[j] && holds(q[a], q[i], q[c], q[j])) {
                    j = next[j];
                    looks = looks.saturating_sub(1);
                }
                j == a
            }
        };
        if ear {
            out.push([a, i, c]);
            (next[a], prev[c]) = (c, a);
            left -= 1;
            missed = 0;
            dent[a] = turn(q, prev[a], a, c) != Turn::Left;
            dent[c] = turn(q, a, c, next[c]) != Turn::Left;
            // The next but one: from one corner all the way round, the triangles come out as splinters.
            i = next[c];
        } else {
            i = c;
            missed += 1;
        }
        if missed > left || looks == 0 {
            return false;
        }
    }
    out.push([prev[i], i, next[i]]);
    true
}

/// Whether `p` is inside a, b, c or on its edge, but not one of its corners (an outline with a hole passes the same
/// place twice).
fn holds(a: [f64; 2], b: [f64; 2], c: [f64; 2], p: [f64; 2]) -> bool {
    p != a && p != b && p != c && cross(a, b, p) >= 0.0 && cross(b, c, p) >= 0.0 && cross(c, a, p) >= 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(p: &[[f64; 3]]) -> (Vec<[usize; 3]>, f64) {
        let mut out = Vec::new();
        triangles(p, normal(p), &mut out);
        let area = out.iter().map(|t| normal(&[p[t[0]], p[t[1]], p[t[2]]])).map(|n| (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt() / 2.0).sum();
        (out, area)
    }

    #[test]
    fn a_dented_face_is_covered_once() {
        // An L, both ways round and standing up.
        let l = [[2.0, 1.0], [1.0, 1.0], [1.0, 2.0], [0.0, 2.0], [0.0, 0.0], [2.0, 0.0]];
        let flat: Vec<[f64; 3]> = l.iter().map(|p| [p[0], p[1], 0.0]).collect();
        let up: Vec<[f64; 3]> = l.iter().rev().map(|p| [5.0, p[0], p[1]]).collect();
        for p in [flat, up] {
            let (t, area) = cut(&p);
            assert_eq!(t.len(), 4);
            assert!((area - 3.0).abs() < 1e-9, "{area}");
        }
        // A square with a square hole, joined by a cut from corner to corner.
        let hole = [[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 3.0], [0.0, 0.0], [1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [2.0, 1.0], [1.0, 1.0]].map(|p: [f64; 2]| [p[0], p[1], 0.0]);
        let (_, area) = cut(&hole);
        assert!((area - 8.0).abs() < 1e-9, "{area}");
    }

    #[test]
    fn a_convex_face_is_a_fan_and_a_hopeless_one_ends() {
        let square = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
        assert_eq!(cut(&square).0, [[0, 1, 2], [0, 2, 3]]);
        // No area at all, and a comb with thousands of teeth: a triangle per corner all the same, and soon.
        assert_eq!(cut(&[[1.0; 3]; 9]).0.len(), 7);
        let t = std::time::Instant::now();
        let comb: Vec<[f64; 3]> = (0..100_000).map(|i| [i as f64, if i % 2 == 0 { 0.0 } else { 50.0 }, 0.0]).chain([[1e5, 99.0, 0.0], [0.0, 99.0, 0.0]]).collect();
        assert_eq!(cut(&comb).0.len(), comb.len() - 2);
        assert_eq!(cut(&comb[..8000]).0.len(), 7998);
        assert!(t.elapsed().as_secs() < 5);
    }
}
