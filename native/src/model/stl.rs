//! STL: a soup of triangles, binary (80-byte header, count, 50 bytes each) or ASCII (`facet` ... `vertex x y z`).
//! A binary file's header may itself start with "solid", so what the file is made of decides. The facet normals are
//! ignored (often wrong or zero): normals come from the triangles, smoothed by angle (`soup`). Z-up, as slicers are.

use super::{Material, Mesh, Vertex, go_on, soup, z_up};

pub fn parse(bytes: &[u8]) -> Result<Mesh, String> {
    let corners = if is_binary(bytes) { binary(bytes) } else { ascii(&String::from_utf8_lossy(bytes)) };
    if corners.is_empty() {
        return Err("no triangles".into());
    }
    let (vertices, indices) = soup(corners);
    Ok(Mesh::single(vertices, indices, Material::fallback(false), [0.0; 3]))
}

/// How many triangles a binary file says it has, and how many there's room for.
fn counts(b: &[u8]) -> (usize, usize) {
    (u32::from_le_bytes([b[80], b[81], b[82], b[83]]) as usize, (b.len() - 84) / 50)
}

/// Binary: as long as its count says, or with bytes at its start that no text has (exporters that write as they go leave
/// the count 0 or wrong, and some add bytes at the end).
fn is_binary(b: &[u8]) -> bool {
    if b.len() < 84 {
        return false;
    }
    let (said, room) = counts(b);
    if said == room && 84 + 50 * room == b.len() {
        return true;
    }
    let start = &b[..b.len().min(4096)];
    let has = |word: &[u8]| start.windows(word.len()).any(|w| w.eq_ignore_ascii_case(word));
    let text = start.iter().all(|&c| c >= 32 || (9..14).contains(&c)) || (has(b"facet") && has(b"vertex"));
    !text
}

fn corner(p: [f32; 3]) -> Vertex {
    Vertex { pos: z_up(p), colour: [1.0; 3], ..Default::default() }
}

fn binary(b: &[u8]) -> Vec<Vertex> {
    let f = |o: usize| f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    // Fewer than there's room for, with an odd end: that's not triangles. Otherwise all that are there: a count that's 0,
    // or more than the file holds, is wrong or the file was cut off.
    let (said, room) = counts(b);
    let n = if said > 0 && said < room && (b.len() - 84) % 50 != 0 { said } else { room };
    b[84..]
        .chunks_exact(50)
        .take(n)
        .enumerate()
        .take_while(|(i, _)| go_on(*i))
        .flat_map(|(i, _)| {
            let o = 84 + i * 50 + 12; // past the facet normal
            (0..3).map(move |k| corner([f(o + k * 12), f(o + k * 12 + 4), f(o + k * 12 + 8)]))
        })
        .collect()
}

fn ascii(text: &str) -> Vec<Vertex> {
    let mut out = Vec::new();
    // Word by word: some files are all one line.
    let mut words = text.split_ascii_whitespace();
    let mut i = 0;
    while let Some(w) = words.next().filter(|_| go_on(i)) {
        i += 1;
        if w.eq_ignore_ascii_case("vertex") {
            let mut n = || words.next().and_then(|s| s.parse().ok());
            if let (Some(x), Some(y), Some(z)) = (n(), n(), n()) {
                out.push(corner([x, y, z]));
            }
        } else if w.eq_ignore_ascii_case("facet") {
            // A facet that lost a corner doesn't take one of the next's.
            out.truncate(out.len() / 3 * 3);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASCII: &str = "solid t\n facet normal 0 0 1\n  outer loop\n   vertex 0 0 0\n   vertex 1 0 0\n   vertex 0 1 0\n  endloop\n endfacet\nendsolid t\n";

    #[test]
    fn reads_ascii_and_binary_alike() {
        let a = parse(ASCII.as_bytes()).unwrap();
        let mut bin = b"solid but really binary".to_vec();
        bin.resize(80, 0);
        bin.extend(1u32.to_le_bytes());
        for v in [0f32, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend(v.to_le_bytes());
        }
        bin.extend([0, 0]);
        assert!(is_binary(&bin));
        let b = parse(&bin).unwrap();
        assert_eq!(a.triangles(), 1);
        assert_eq!(a.vertices, b.vertices);
        // Z-up turned Y-up: the triangle in the XY plane now lies flat, facing up the screen (-Z -> +Y).
        assert_eq!(a.vertices[2].pos, [0.0, 0.0, -1.0]);
        assert_eq!(a.vertices[0].normal, [0.0, 1.0, 0.0]);
    }

    /// `n` triangles under a header that says `count`, then `extra` bytes.
    fn binary_file(header: &[u8], count: u32, n: usize, extra: usize) -> Vec<u8> {
        let mut b = header.to_vec();
        b.resize(80, b' ');
        b.extend(count.to_le_bytes());
        for i in 0..n {
            for v in [0f32, 0.0, 1.0, i as f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
                b.extend(v.to_le_bytes());
            }
            b.extend([0, 0]);
        }
        b.extend(vec![b'\n'; extra]);
        b
    }

    #[test]
    fn a_wrong_count_or_end_doesnt_refuse_a_binary_file() {
        for header in [&b"solid part"[..], b"made by hand"] {
            for (count, n, extra, want) in [(3, 3, 1, 3), (3, 3, 512, 3), (0, 3, 0, 3), (u32::MAX, 3, 0, 3), (4, 3, 20, 3), (2, 3, 0, 3)] {
                let m = parse(&binary_file(header, count, n, extra)).unwrap();
                assert_eq!(m.triangles(), want, "count {count}, {n} there, {extra} more");
            }
        }
        // One that isn't a number is left out, and the bounds are the others'.
        let mut b = binary_file(b"", 2, 2, 0);
        b[84 + 12..84 + 16].copy_from_slice(&f32::NAN.to_le_bytes());
        let m = parse(&b).unwrap();
        assert_eq!((m.triangles(), m.max[0]), (1, 1.0));
    }

    #[test]
    fn text_is_never_read_as_binary() {
        let long = format!("solid t{}\n", &ASCII[7..].repeat(20));
        for t in [ASCII.to_uppercase(), ASCII.replace('\n', " "), ASCII.replace('\n', "\r"), format!("\u{FEFF}{ASCII}"), ASCII.replace("solid t", "solid t\u{1}")] {
            assert!(!is_binary(t.as_bytes()), "{t}");
            assert_eq!(parse(t.as_bytes()).unwrap().triangles(), 1, "{t}");
        }
        assert!(!is_binary(long.as_bytes()));
        assert_eq!(parse(long.as_bytes()).unwrap().triangles(), 20);
    }
}
