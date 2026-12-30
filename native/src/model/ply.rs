//! PLY (Stanford): a header naming elements and their typed properties, then the data as text or binary
//! (either byte order). Vertices give position and optionally normal, colour (`red green blue`, whole numbers
//! of any size or floats) and texture coordinates (`s t`, `u v`, `texture_u texture_v`); faces give index lists, cut into
//! triangles, and optionally a colour and their corners' own texture coordinates (`texcoord`); `tristrips` give strips of
//! triangles. MeshLab names the texture in a `comment TextureFile` line. Elements we don't use are read past.

use std::path::Path;
use std::sync::Arc;

use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use super::{Material, Mesh, Origin, Vertex, go_on, linear, normalized, polygon, soup, texture};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ty {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Ty {
    fn parse(s: &str) -> Option<Ty> {
        Some(match s {
            "char" | "int8" => Ty::I8,
            "uchar" | "uint8" => Ty::U8,
            "short" | "int16" => Ty::I16,
            "ushort" | "uint16" => Ty::U16,
            "int" | "int32" => Ty::I32,
            "uint" | "uint32" => Ty::U32,
            "float" | "float32" => Ty::F32,
            "double" | "float64" => Ty::F64,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Ty::I8 | Ty::U8 => 1,
            Ty::I16 | Ty::U16 => 2,
            Ty::I32 | Ty::U32 | Ty::F32 => 4,
            Ty::F64 => 8,
        }
    }

    /// What a colour of this type has at its brightest, `most` being the biggest in the file: programs write 0..255
    /// into an `int` as well as the whole range.
    fn full(self, most: f32) -> f32 {
        match self {
            Ty::I8 => 127.0,
            Ty::U8 => 255.0,
            Ty::I16 => 32767.0,
            Ty::U16 => 65535.0,
            Ty::I32 | Ty::U32 if most <= 255.0 => 255.0,
            Ty::I32 | Ty::U32 if most <= 65535.0 => 65535.0,
            Ty::I32 => i32::MAX as f32,
            Ty::U32 => u32::MAX as f32,
            Ty::F32 | Ty::F64 => 1.0,
        }
    }
}

/// Colours as the file has them, of type `ty`, in linear light.
fn lit<'a>(ty: Ty, colours: impl Iterator<Item = &'a mut [f32; 3]>) {
    let colours: Vec<&mut [f32; 3]> = colours.collect();
    let full = ty.full(colours.iter().flat_map(|c| c.iter()).fold(0.0, |a, &b| a.max(b)));
    for c in colours {
        *c = c.map(|v| linear((v / full).clamp(0.0, 1.0)));
    }
}

struct Prop {
    name: String,
    ty: Ty,
    /// A list property: the count's type.
    list: Option<Ty>,
}

struct Element {
    name: String,
    count: usize,
    props: Vec<Prop>,
}

#[derive(Clone, Copy, PartialEq)]
enum Encoding {
    Ascii,
    Little,
    Big,
}

/// Values in the order the data has them, as text words or binary.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    enc: Encoding,
    words: Option<std::str::SplitAsciiWhitespace<'a>>,
}

impl<'a> Reader<'a> {
    fn value(&mut self, ty: Ty) -> Result<f64, String> {
        if let Some(w) = &mut self.words {
            return w.next().and_then(|s| s.parse().ok()).ok_or_else(|| "truncated".to_string());
        }
        let n = ty.size();
        let b = self.data.get(self.at..self.at + n).ok_or("truncated")?;
        self.at += n;
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(b);
        if self.enc == Encoding::Big {
            a[..n].reverse();
        }
        Ok(match ty {
            Ty::I8 => a[0] as i8 as f64,
            Ty::U8 => a[0] as f64,
            Ty::I16 => i16::from_le_bytes([a[0], a[1]]) as f64,
            Ty::U16 => u16::from_le_bytes([a[0], a[1]]) as f64,
            Ty::I32 => i32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Ty::U32 => u32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Ty::F32 => f32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Ty::F64 => f64::from_le_bytes(a),
        })
    }
}

pub fn parse(f: &IWICImagingFactory, path: &Path, bytes: &[u8]) -> Result<Mesh, String> {
    if !bytes.starts_with(b"ply") {
        return Err("not a PLY file".into());
    }
    let end = bytes.windows(10).position(|w| w == b"end_header").ok_or("no end_header")?;
    let header = String::from_utf8_lossy(&bytes[..end]);
    let mut data_at = end + 10;
    // The header's last line ends in \n (or \r\n).
    while data_at < bytes.len() && bytes[data_at] != b'\n' {
        data_at += 1;
    }
    data_at += 1;
    let mut enc = Encoding::Ascii;
    let mut elements: Vec<Element> = Vec::new();
    let mut picture: Option<String> = None;
    for line in header.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["format", "ascii", ..] => enc = Encoding::Ascii,
            ["format", "binary_little_endian", ..] => enc = Encoding::Little,
            ["format", "binary_big_endian", ..] => enc = Encoding::Big,
            ["element", name, count] => elements.push(Element { name: name.to_string(), count: count.parse().map_err(|_| "bad count")?, props: Vec::new() }),
            ["property", "list", count_ty, ty, name] => {
                let p = Prop { name: name.to_string(), ty: Ty::parse(ty).ok_or("bad type")?, list: Some(Ty::parse(count_ty).ok_or("bad type")?) };
                elements.last_mut().ok_or("property before element")?.props.push(p);
            }
            ["property", ty, name] => {
                let p = Prop { name: name.to_string(), ty: Ty::parse(ty).ok_or("bad type")?, list: None };
                elements.last_mut().ok_or("property before element")?.props.push(p);
            }
            ["comment", "TextureFile", rest @ ..] => picture = Some(rest.join(" ")),
            _ => {}
        }
    }
    let body = &bytes[data_at.min(bytes.len())..];
    let text;
    let mut r = Reader { data: body, at: 0, enc, words: None };
    if enc == Encoding::Ascii {
        text = String::from_utf8_lossy(body);
        r.words = Some(text.split_ascii_whitespace());
    }

    let mut verts: Vec<Vertex> = Vec::new();
    let mut origin = Origin::default();
    let mut has_normals = false;
    // The colours' type, if the vertices have them, and if the faces do.
    let mut colours: Option<Ty> = None;
    let mut face_colours: Option<Ty> = None;
    let mut has_uv = false;
    let mut faces: Vec<u32> = Vec::new();
    // Each triangle's colour, and each of its corners' texture coordinates, when the faces give them.
    let mut tints: Vec<[f32; 3]> = Vec::new();
    let mut corner_uvs: Vec<[f32; 2]> = Vec::new();
    let (mut outline, mut triangles): (Vec<[f64; 3]>, Vec<[usize; 3]>) = (Vec::new(), Vec::new());
    for el in elements.iter().filter(|e| !e.props.is_empty()) {
        let idx = |names: &[&str]| el.props.iter().position(|p| names.contains(&p.name.as_str()));
        let (x, y, z) = (idx(&["x"]), idx(&["y"]), idx(&["z"]));
        let (nx, ny, nz) = (idx(&["nx"]), idx(&["ny"]), idx(&["nz"]));
        let (cr, cg, cb) = (idx(&["red", "r", "diffuse_red"]), idx(&["green", "g", "diffuse_green"]), idx(&["blue", "b", "diffuse_blue"]));
        let (tu, tv) = (idx(&["s", "u", "texture_u", "texture_s"]), idx(&["t", "v", "texture_v", "texture_t"]));
        let face_list = idx(&["vertex_indices", "vertex_index"]);
        let uv_list = idx(&["texcoord"]);
        let is_vertex = el.name == "vertex";
        let is_face = el.name == "face";
        let is_strips = el.name == "tristrips";
        let coloured = cr.filter(|_| cg.is_some() && cb.is_some()).map(|i| el.props[i].ty);
        if is_vertex {
            has_normals = nx.is_some() && ny.is_some() && nz.is_some();
            colours = coloured;
            has_uv = tu.is_some() && tv.is_some();
            // (The file says how many, but there can't be more than its bytes allow.)
            let least: usize = if enc == Encoding::Ascii { el.props.len() * 2 } else { el.props.iter().map(|p| p.list.unwrap_or(p.ty).size()).sum() };
            verts.reserve(el.count.min(body.len() / least + 1));
        } else if is_face {
            face_colours = coloured;
        }
        let mut vals = vec![0f64; el.props.len()];
        let mut lists: Vec<Vec<f64>> = vec![Vec::new(); el.props.len()];
        for row in 0..el.count {
            if !go_on(row) {
                break;
            }
            for (i, p) in el.props.iter().enumerate() {
                match p.list {
                    Some(count_ty) => {
                        let n = r.value(count_ty)? as usize;
                        lists[i].clear();
                        for _ in 0..n {
                            lists[i].push(r.value(p.ty)?);
                        }
                    }
                    None => vals[i] = r.value(p.ty)?,
                }
            }
            let g = |i: Option<usize>| i.map_or(0.0, |i| vals[i] as f32);
            if is_vertex {
                let d = |i: Option<usize>| i.map_or(0.0, |i| vals[i]);
                verts.push(Vertex {
                    pos: origin.from([d(x), d(y), d(z)]),
                    normal: if has_normals { normalized([g(nx), g(ny), g(nz)]) } else { [0.0; 3] },
                    uv: [g(tu), g(tv)],
                    // (Brought to 0..1 by `lit` once the brightest is known.)
                    colour: if colours.is_some() { [g(cr), g(cg), g(cb)] } else { [1.0; 3] },
                    clear: 0.0,
                });
            } else if let Some(list) = face_list.map(|i| &lists[i]).filter(|_| is_face || is_strips) {
                if is_face {
                    outline.clear();
                    outline.extend(list.iter().map_while(|&i| verts.get(i as usize)).map(|v| v.pos.map(|c| c as f64)));
                    // (Fanned when a corner isn't there, which is refused below.)
                    outline.resize(list.len(), [0.0; 3]);
                    polygon::triangles(&outline, polygon::normal(&outline), &mut triangles);
                } else {
                    strips(list, &mut triangles);
                }
                if triangles.iter().flatten().any(|&k| list[k] < 0.0) {
                    return Err("a face names a vertex that isn't there".into());
                }
                faces.extend(triangles.iter().flatten().map(|&k| list[k] as u32));
                if let Some(uv) = uv_list.map(|i| &lists[i]) {
                    let at = |k: usize| uv.get(k).map_or(0.0, |&v| v as f32);
                    corner_uvs.resize(faces.len() - triangles.len() * 3, [0.0; 2]);
                    corner_uvs.extend(triangles.iter().flatten().map(|&k| [at(k * 2), at(k * 2 + 1)]));
                }
                if coloured.is_some() && is_face {
                    tints.resize(faces.len() / 3 - triangles.len(), [1.0; 3]);
                    tints.resize(faces.len() / 3, [g(cr), g(cg), g(cb)]);
                }
            }
        }
    }
    if faces.iter().any(|&i| i as usize >= verts.len()) {
        return Err("a face names a vertex that isn't there".into());
    }
    if let Some(ty) = colours {
        lit(ty, verts.iter_mut().map(|v| &mut v.colour));
        face_colours = None; // the vertices' say more
    }
    if let Some(ty) = face_colours {
        lit(ty, tints.iter_mut());
    }
    let map_kd = picture.filter(|_| has_uv || !corner_uvs.is_empty()).and_then(|t| {
        let dir = path.parent()?;
        let Some(p) = crate::imaging::mtl::resolve(dir, &t) else {
            super::uses(&dir.join(t));
            return None;
        };
        texture::file(f, &p).ok().map(Arc::new)
    });
    let mut material = Material::fallback(colours.is_some() || face_colours.is_some() || map_kd.is_some());
    material.map_kd = map_kd;
    let own = face_colours.is_some() || !corner_uvs.is_empty();
    let (vertices, indices) = if has_normals && !own {
        (verts, faces)
    } else {
        // Each corner a vertex of its own, with its face's colour and its own place in the texture.
        let corner = |(k, &i): (usize, &u32)| {
            let mut v = verts[i as usize];
            if let Some(&uv) = corner_uvs.get(k) {
                v.uv = uv;
            }
            if let Some(&c) = tints.get(k / 3).filter(|_| face_colours.is_some()) {
                v.colour = c;
            }
            v
        };
        let corners: Vec<Vertex> = faces.iter().enumerate().map(corner).collect();
        let n = corners.len() as u32;
        if has_normals { (corners, (0..n).collect()) } else { soup(corners) }
    };
    Ok(Mesh::single(vertices, indices, material, origin.at()))
}

/// The triangles of strips one after another in a list, -1 between them, every other one wound the other way.
fn strips(list: &[f64], out: &mut Vec<[usize; 3]>) {
    out.clear();
    let mut start = 0;
    for (k, &v) in list.iter().enumerate() {
        // (-1 in an unsigned list is its biggest number.)
        if v < 0.0 || v >= u32::MAX as f64 {
            start = k + 1;
        } else if k >= start + 2 && list[k - 2] != list[k - 1] && list[k - 1] != v && list[k - 2] != v {
            out.push(if (k - start) % 2 == 0 { [k - 2, k - 1, k] } else { [k - 1, k - 2, k] });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{area, folder, wic};

    /// A text PLY: the vertices' own properties past x, y, z, the elements after them, and the data.
    fn text(vertex: &str, count: usize, rest: &str, data: &str) -> Mesh {
        let t = format!("ply\nformat ascii 1.0\nelement vertex {count}\nproperty float x\nproperty float y\nproperty double z\n{vertex}{rest}end_header\n{data}");
        parse(&wic(), Path::new("x.ply"), t.as_bytes()).unwrap()
    }

    const FACE: &str = "element face 1\nproperty list uchar int vertex_indices\n";

    #[test]
    fn colours_of_every_type() {
        let colours = |ty: &str| format!("property {ty} red\nproperty {ty} green\nproperty {ty} blue\n");
        for (ty, v) in [("ushort", "32768"), ("int", "128"), ("int", "32768"), ("uint", "2147483648"), ("float", "0.5"), ("uchar", "128")] {
            let m = text(&colours(ty), 3, FACE, &format!("0 0 0 {v} 0 0\n1 0 0 {v} 0 0\n0 1 0 {v} 0 0\n3 0 1 2\n"));
            let c = m.vertices[0].colour;
            assert!((c[0] - 0.215).abs() < 0.002 && c[1] == 0.0, "{ty} {v}: {c:?}");
        }
        // A face's own.
        let m = text("", 3, &format!("{FACE}{}", colours("uchar")), "0 0 0\n1 0 0\n0 1 0\n3 0 1 2 255 0 0\n");
        assert_eq!((m.vertices[2].colour, m.materials[0].kd), ([1.0, 0.0, 0.0], [1.0; 3]));
    }

    #[test]
    fn faces_with_their_own_texture_coordinates() {
        let dir = folder("ply");
        image::save_buffer(dir.join("t.png"), &[255u8, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8).unwrap();
        let t = "ply\nformat ascii 1.0\ncomment TextureFile t.png\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
                 element face 1\nproperty list uchar int vertex_indices\nproperty list uchar float texcoord\nend_header\n\
                 0 0 0\n1 0 0\n1 1 0\n0 1 0\n4 0 1 2 3 8 0 0 0.5 0 0.5 1 0 1\n";
        let m = parse(&wic(), &dir.join("x.ply"), t.as_bytes()).unwrap();
        assert!(m.materials[0].map_kd.is_some());
        assert!(m.vertices.iter().all(|v| v.uv == [v.pos[0] / 2.0, v.pos[1]]), "{:?}", m.vertices);
    }

    #[test]
    fn strips_dents_far_points_and_strays() {
        // Two strips, the second wound the other way by its order: 2 + 1 triangles, all facing up.
        let data = "0 0 0\n1 0 0\n0 1 0\n1 1 0\n8 0 1 2 3 -1 2 1 3\n";
        let m = text("", 4, "element tristrips 1\nproperty list int int vertex_indices\n", data);
        assert_eq!(m.triangles(), 3);
        assert_eq!(m.vertices[3].normal, [0.0, 0.0, 1.0]);
        // An L, and a point no face uses.
        let m = text("", 7, FACE, "2 1 0\n1 1 0\n1 2 0\n0 2 0\n0 0 0\n2 0 0\n99 99 99\n6 0 1 2 3 4 5\n");
        assert!((area(&m) - 3.0).abs() < 1e-5);
        assert_eq!(m.max, [2.0, 2.0, 0.0]);
        // Heights in a double, far up.
        let m = text("", 3, FACE, "0 0 4500000.1\n1 0 4500000.1\n0 0 4500000.2\n3 0 1 2\n");
        assert!((m.max[2] - m.min[2] - 0.1).abs() < 1e-5 && (area(&m) - 0.05).abs() < 1e-5);
    }

    #[test]
    fn a_count_that_cant_be_is_refused() {
        for head in ["element vertex 99999999999999\nproperty float x\n", "element nothing 99999999999999\nelement vertex 9999999999\nproperty list uint float x\n"] {
            let t = format!("ply\nformat binary_little_endian 1.0\n{head}end_header\n\u{1}\u{1}\u{1}\u{1}");
            assert!(parse(&wic(), Path::new("x.ply"), t.as_bytes()).is_err());
        }
    }

    #[test]
    fn ascii_quad_with_colours() {
        let ply = "ply\nformat ascii 1.0\ncomment made by hand\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
                   property uchar red\nproperty uchar green\nproperty uchar blue\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n\
                   0 0 0 255 0 0\n1 0 0 0 255 0\n1 1 0 0 0 255\n0 1 0 255 255 255\n4 0 1 2 3\n";
        let m = parse(&wic(), Path::new("x.ply"), ply.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 2);
        assert_eq!(m.vertices[0].colour, [1.0, 0.0, 0.0]);
        assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn binary_big_endian_skips_other_elements() {
        let mut b = b"ply\r\nformat binary_big_endian 1.0\r\nelement vertex 3\r\nproperty float x\r\nproperty float y\r\nproperty float z\r\n\
                      element face 1\r\nproperty list uchar uint vertex_indices\r\nelement edge 1\r\nproperty int a\r\nproperty int b\r\nend_header\r\n"
            .to_vec();
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            b.extend(v.to_be_bytes());
        }
        b.push(3);
        for i in [0u32, 1, 2] {
            b.extend(i.to_be_bytes());
        }
        b.extend([0u8; 8]);
        let m = parse(&wic(), Path::new("x.ply"), &b).unwrap();
        assert_eq!(m.triangles(), 1);
        assert_eq!(m.vertices[1].pos, [1.0, 0.0, 0.0]);
    }
}
