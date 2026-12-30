//! glTF 2.0, as JSON (`.gltf`, buffers and images beside it or in data URIs) or binary (`.glb`: the JSON and
//! one buffer in a single file). The default scene's node tree is walked with its transforms; each triangle
//! primitive becomes a part, skinned ones placed by their skeleton at rest and morphed by their default weights.
//! Accessors of any component type are read, sparse ones too (quantized meshes); Draco and meshopt compression aren't. PBR materials are approximated for the Blinn-Phong shader: base colour (and
//! map) as diffuse, metallic and roughness as the highlight's colour and tightness, emission, and the alpha
//! modes (MASK cuts out, BLEND blends). Metres, Y-up, as Looker shows everything.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use super::{AS_IS, Image, MOST_CORNERS, Material, Mesh, Origin, Part, Placing, Vertex, finished, go_on, normalized, soup, texture};

/// Column-major 4x4, as glTF writes it. (In `f64`: a scene in map coordinates has translations of millions.)
type Mat4 = [f64; 16];
const IDENTITY: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    std::array::from_fn(|i| {
        let (col, row) = (i / 4, i % 4);
        (0..4).map(|k| a[k * 4 + row] * b[col * 4 + k]).sum()
    })
}

fn doubles(v: &Value) -> Vec<f64> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default()
}

fn floats(v: &Value) -> Vec<f32> {
    doubles(v).into_iter().map(|x| x as f32).collect()
}

/// The places in a list of them.
fn places(v: &Value) -> impl Iterator<Item = usize> + '_ {
    v.as_array().into_iter().flatten().filter_map(|n| n.as_u64()).map(|n| n as usize)
}

/// A node's own transform: `matrix`, else translation x rotation x scale.
fn local(node: &Value) -> Mat4 {
    if let Ok(m) = <[f64; 16]>::try_from(doubles(&node["matrix"])) {
        return m;
    }
    let t = <[f64; 3]>::try_from(doubles(&node["translation"])).unwrap_or([0.0; 3]);
    let [x, y, z, w] = <[f64; 4]>::try_from(doubles(&node["rotation"])).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = <[f64; 3]>::try_from(doubles(&node["scale"])).unwrap_or([1.0; 3]);
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ];
    let mut m = IDENTITY;
    for col in 0..3 {
        for row in 0..3 {
            m[col * 4 + row] = r[row][col] * s[col];
        }
    }
    m[12..15].copy_from_slice(&t);
    m
}

fn point(m: &Mat4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

/// The cofactor of `m`'s turning part.
fn cofactor(m: &Mat4, r: usize, c: usize) -> f64 {
    let l = |r: usize, c: usize| m[c * 4 + r];
    let (r1, r2) = ((r + 1) % 3, (r + 2) % 3);
    let (c1, c2) = ((c + 1) % 3, (c + 2) % 3);
    l(r1, c1) * l(r2, c2) - l(r1, c2) * l(r2, c1)
}

/// Whether `m` mirrors: its triangles then go round the other way.
fn mirrors(m: &Mat4) -> bool {
    (0..3).map(|c| m[c * 4] * cofactor(m, 0, c)).sum::<f64>() < 0.0
}

/// Normals transform by the inverse transpose; the cofactor matrix is that times the determinant, which the
/// normalising divides out, all but its sign.
fn normal(m: &Mat4, n: [f64; 3]) -> [f32; 3] {
    let sign = if mirrors(m) { -1.0 } else { 1.0 };
    normalized(std::array::from_fn(|r| ((0..3).map(|c| cofactor(m, r, c) * n[c]).sum::<f64>() * sign) as f32))
}

fn base64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for v in s.bytes().filter_map(val) {
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // (By its bytes: what follows a stray % may be half of a letter.)
        let hex = |k: usize| b.get(k).and_then(|&c| (c as char).to_digit(16));
        if let (b'%', Some(hi), Some(lo)) = (b[i], hex(i + 1), hex(i + 2)) {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

enum Source {
    Bytes(Vec<u8>),
    File(std::path::PathBuf),
}

fn uri(dir: &Path, uri: &str) -> Source {
    match uri.strip_prefix("data:") {
        Some(data) => Source::Bytes(base64(data.split_once(',').map_or("", |(_, d)| d))),
        None => Source::File(dir.join(percent_decoded(uri))),
    }
}

/// The JSON chunk and the binary chunk of a .glb. What's after the length its header gives isn't the model's, and
/// something that isn't a chunk after the JSON doesn't matter.
fn glb(b: &[u8]) -> Result<(&[u8], Option<&[u8]>), String> {
    let said = b.get(8..12).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    let b = if said > 20 { &b[..said.min(b.len())] } else { b };
    let u = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    let mut at = 12;
    let (mut json, mut bin) = (None, None);
    while let (Some(len), Some(kind)) = (u(at), u(at + 4)) {
        let Some(chunk) = b.get(at + 8..at + 8 + len) else {
            // (The data cut short: what's there may do for some of the model.)
            if json.is_some() && bin.is_none() && kind == 0x004E_4942 {
                bin = b.get(at + 8..);
            }
            break;
        };
        match kind {
            0x4E4F_534A => json = json.or(Some(chunk)),
            0x004E_4942 => bin = bin.or(Some(chunk)),
            _ => {}
        }
        at += 8 + len;
    }
    Ok((json.ok_or("GLB without JSON")?, bin))
}

struct Gltf<'a> {
    doc: &'a Value,
    buffers: Vec<Cow<'a, [u8]>>,
}

/// An accessor's values, read one at a time: many primitives may share one of millions and use a few each.
struct Accessor<'a> {
    /// Its bytes and the step from one element to the next; None: all zeros.
    data: Option<(&'a [u8], usize)>,
    count: usize,
    comps: usize,
    ty: u64,
    norm: bool,
    /// Elements that differ from `data`: their places in order, each with its place in the bytes beside.
    sparse: Option<(Vec<(u32, u32)>, &'a [u8])>,
}

fn size_of(ty: u64) -> Result<usize, String> {
    match ty {
        5120 | 5121 => Ok(1),
        5122 | 5123 => Ok(2),
        5125 | 5126 => Ok(4),
        _ => Err(format!("component type {ty}")),
    }
}

/// `count` elements of `size` bytes, `stride` apart, from `base` on.
fn span(bytes: &[u8], base: usize, count: usize, stride: usize, size: usize) -> Result<&[u8], String> {
    if count == 0 {
        return Ok(&[]);
    }
    let end = (count - 1).checked_mul(stride).and_then(|n| n.checked_add(size)).and_then(|n| n.checked_add(base));
    end.and_then(|end| bytes.get(base..end)).ok_or_else(|| "accessor out of range".into())
}

/// The most elements of an accessor without data (all zeros), whose count nothing else bounds.
const MOST_ZEROS: usize = 1 << 24;

impl Accessor<'_> {
    /// Component `c` of element `i`: a number, a normalised integer scaled to 0..1 or -1..1.
    fn get(&self, i: usize, c: usize) -> f64 {
        let size = size_of(self.ty).unwrap_or(1);
        let changed = self.sparse.as_ref().and_then(|(at, values)| {
            let k = at.binary_search_by_key(&(i as u32), |a| a.0).ok()?;
            Some(&values[at[k].1 as usize * self.comps * size..])
        });
        let b = match (changed, self.data) {
            (Some(b), _) => &b[c * size..],
            (None, Some((bytes, stride))) => &bytes[i * stride + c * size..],
            (None, None) => return 0.0,
        };
        let (v, most) = match self.ty {
            5120 => (b[0] as i8 as f64, 127.0),
            5121 => (b[0] as f64, 255.0),
            5122 => (i16::from_le_bytes([b[0], b[1]]) as f64, 32767.0),
            5123 => (u16::from_le_bytes([b[0], b[1]]) as f64, 65535.0),
            5125 => return u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            _ => return f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        };
        if self.norm { (v / most).max(-1.0) } else { v }
    }

    fn three(&self, i: usize) -> [f64; 3] {
        std::array::from_fn(|c| self.get(i, c))
    }
}

impl<'a> Gltf<'a> {
    /// The bytes of buffer view `i`, and its stride (0: none given).
    fn view(&self, i: u64) -> Result<(&[u8], usize), String> {
        let v = &self.doc["bufferViews"][i as usize];
        let buf = self.buffers.get(v["buffer"].as_u64().unwrap_or(0) as usize).ok_or("missing buffer")?;
        let off = v["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = v["byteLength"].as_u64().unwrap_or(0) as usize;
        let bytes = off.checked_add(len).and_then(|end| buf.get(off..end)).ok_or("buffer view out of range")?;
        Ok((bytes, v["byteStride"].as_u64().unwrap_or(0) as usize))
    }

    fn accessor(&self, i: u64) -> Result<Accessor<'_>, String> {
        let a = &self.doc["accessors"][i as usize];
        let count = a["count"].as_u64().unwrap_or(0) as usize;
        let comps = match a["type"].as_str().unwrap_or("") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            t => return Err(format!("accessor type {t}")),
        };
        let ty = a["componentType"].as_u64().unwrap_or(0);
        let size = size_of(ty)?;
        let offset = |v: &Value| v["byteOffset"].as_u64().unwrap_or(0) as usize;
        let data = match a["bufferView"].as_u64() {
            Some(view) => {
                let (bytes, stride) = self.view(view)?;
                let stride = if stride == 0 { comps * size } else { stride };
                Some((span(bytes, offset(a), count, stride, comps * size)?, stride))
            }
            None if count > MOST_ZEROS => return Err("accessor without data".into()),
            None => None,
        };
        let s = &a["sparse"];
        let sparse = if s.is_object() {
            let n = s["count"].as_u64().unwrap_or(0) as usize;
            let (at, values) = (&s["indices"], &s["values"]);
            let ty = at["componentType"].as_u64().unwrap_or(0);
            let width = size_of(ty)?;
            let bytes = |v: &Value, size: usize| span(self.view(v["bufferView"].as_u64().unwrap_or(u64::MAX))?.0, offset(v), n, size, size);
            let places = Accessor { data: Some((bytes(at, width)?, width)), count: n, comps: 1, ty, norm: false, sparse: None };
            let mut list: Vec<(u32, u32)> = (0..n).map(|k| (places.get(k, 0) as u32, k as u32)).collect();
            list.sort_unstable();
            Some((list, bytes(values, comps * size)?))
        } else {
            None
        };
        Ok(Accessor { data, count, comps, ty, norm: a["normalized"].as_bool().unwrap_or(false), sparse })
    }

    /// The attribute `name` of a primitive or morph target, if it's there, right for `count` vertices and has a number of
    /// components that `fits`. (One that isn't is left out, not the mesh.)
    fn attribute(&self, of: &Value, name: &str, count: usize, fits: std::ops::RangeInclusive<usize>) -> Option<Accessor<'_>> {
        let a = self.accessor(of[name].as_u64()?).map_err(|e| crate::trace::mark(format!("glTF: {name} skipped: {e}"))).ok()?;
        (a.count >= count && fits.contains(&a.comps)).then_some(a)
    }

    /// The nodes to draw, in order, and every node's transform to the world (joints may be outside the scene). Each node
    /// is visited once, as in a tree: one that's its own grandchild, or two parents' each at every level, had no end.
    fn world(&self) -> (Vec<usize>, Vec<Mat4>) {
        let nodes = self.doc["nodes"].as_array().map_or(&[][..], |v| v.as_slice());
        let children: HashSet<usize> = nodes.iter().flat_map(|n| places(&n["children"])).collect();
        let orphans: Vec<usize> = (0..nodes.len()).filter(|i| !children.contains(i)).collect();
        let scene = self.doc["scene"].as_u64().unwrap_or(0) as usize;
        let mut roots: Vec<usize> = places(&self.doc["scenes"][scene]["nodes"]).collect();
        if roots.is_empty() {
            roots = orphans.clone();
        }
        let mut world = vec![IDENTITY; nodes.len()];
        let mut seen = vec![false; nodes.len()];
        let mut walk = |roots: Vec<usize>| {
            let mut order = Vec::new();
            let mut stack: Vec<(usize, Mat4)> = roots.into_iter().map(|n| (n, IDENTITY)).collect();
            while let Some((n, parent)) = stack.pop() {
                if n >= nodes.len() || std::mem::replace(&mut seen[n], true) {
                    continue;
                }
                world[n] = mul(&parent, &local(&nodes[n]));
                stack.extend(places(&nodes[n]["children"]).map(|c| (c, world[n])));
                order.push(n);
            }
            order
        };
        let drawn = walk(roots);
        walk(orphans);
        (drawn, world)
    }

    /// The matrices a skin's joints place its vertices with.
    fn joints(&self, skin: u64, world: &[Mat4]) -> Vec<Mat4> {
        let skin = &self.doc["skins"][skin as usize];
        let list: Vec<usize> = places(&skin["joints"]).collect();
        let inverse = self.attribute(skin, "inverseBindMatrices", list.len(), 16..=16);
        let bind = |k: usize| inverse.as_ref().map_or(IDENTITY, |a| std::array::from_fn(|c| a.get(k, c)));
        list.iter().enumerate().map(|(k, &n)| world.get(n).map_or(IDENTITY, |w| mul(w, &bind(k)))).collect()
    }
}

/// A material, and which of the vertices' sets of texture coordinates its two maps use.
struct Look {
    material: Material,
    set_kd: u64,
    set_ke: u64,
}

pub fn parse(f: &IWICImagingFactory, path: &Path, bytes: &[u8]) -> Result<Mesh, String> {
    let (json, bin) = if bytes.starts_with(b"glTF") { glb(bytes)? } else { (bytes, None) };
    let doc: Value = serde_json::from_slice(json).map_err(|e| format!("glTF: {e}"))?;
    for e in doc["extensionsRequired"].as_array().into_iter().flatten().filter_map(|e| e.as_str()) {
        if matches!(e, "KHR_draco_mesh_compression" | "EXT_meshopt_compression") {
            return Err(format!("compressed glTF ({e}) isn't supported"));
        }
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut buffers = Vec::new();
    for b in doc["buffers"].as_array().into_iter().flatten() {
        buffers.push(match b["uri"].as_str() {
            Some(u) => match uri(dir, u) {
                Source::Bytes(b) => Cow::Owned(b),
                Source::File(p) => {
                    super::uses(&p);
                    Cow::Owned(std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?)
                }
            },
            None => Cow::Borrowed(bin.ok_or("buffer without data")?),
        });
        super::step();
    }
    let g = Gltf { doc: &doc, buffers };

    // Textures, decoded once per image.
    let mut images: HashMap<usize, Option<Arc<Image>>> = HashMap::new();
    let mut texture = |info: &Value| -> Option<Arc<Image>> {
        let t = &doc["textures"][info["index"].as_u64()? as usize];
        let src = t["source"].as_u64().or_else(|| t["extensions"]["EXT_texture_webp"]["source"].as_u64())? as usize;
        images
            .entry(src)
            .or_insert_with(|| {
                let img = &doc["images"][src];
                let decoded = match (img["uri"].as_str(), img["bufferView"].as_u64()) {
                    (Some(u), _) => match uri(dir, u) {
                        Source::Bytes(b) => texture::memory(f, &b),
                        Source::File(p) => texture::file(f, &p),
                    },
                    (None, Some(v)) => g.view(v).and_then(|(b, _)| texture::memory(f, b)),
                    _ => Err("image without data".into()),
                };
                decoded.map(Arc::new).map_err(|e| crate::trace::mark(format!("glTF: image {src} failed: {e}"))).ok()
            })
            .clone()
    };
    let mut looks: Vec<Look> = doc["materials"].as_array().into_iter().flatten().map(|m| look(m, &mut texture)).collect();
    let default_material = looks.len();
    looks.push(Look { material: Material { one_sided: true, ..Material::fallback(false) }, set_kd: 0, set_ke: 0 });

    let (drawn, world) = g.world();
    let mut skins: HashMap<u64, Vec<Mat4>> = HashMap::new();
    let mut origin = Origin::default();
    let mut vertices: Vec<Vertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut parts: Vec<Part> = Vec::new();
    // The emission maps' own coordinates, once a material needs them.
    let mut uv_ke: Vec<[f32; 2]> = Vec::new();
    'nodes: for (at, n) in drawn.into_iter().enumerate() {
        if !go_on(at) {
            break;
        }
        let node = &doc["nodes"][n];
        let Some(mesh) = node["mesh"].as_u64() else { continue };
        let mesh = &doc["meshes"][mesh as usize];
        let joints: &[Mat4] = node["skin"].as_u64().map_or(&[], |s| skins.entry(s).or_insert_with(|| g.joints(s, &world)));
        let morph = if node["weights"].is_array() { &node["weights"] } else { &mesh["weights"] };
        let pose = Pose { world: &world[n], joints, morph: doubles(morph) };
        for prim in mesh["primitives"].as_array().into_iter().flatten() {
            let material = prim["material"].as_u64().map_or(default_material, |i| (i as usize).min(default_material));
            match primitive(&g, prim, &pose, &looks[material], &mut origin) {
                Ok(Some(p)) => {
                    // The same mesh under many nodes: a small file can ask for any amount.
                    if indices.len() + p.indices.len() > MOST_CORNERS {
                        crate::trace::mark("glTF: too many triangles, the rest left out");
                        break 'nodes;
                    }
                    if !p.uv_ke.is_empty() || !uv_ke.is_empty() {
                        uv_ke.extend(vertices[uv_ke.len()..].iter().map(|v| v.uv));
                        uv_ke.extend(if p.uv_ke.is_empty() { p.vertices.iter().map(|v| v.uv).collect() } else { p.uv_ke });
                    }
                    let base = vertices.len() as u32;
                    parts.push(Part { start: indices.len() as u32, count: p.indices.len() as u32, material });
                    indices.extend(p.indices.iter().map(|i| i + base));
                    vertices.extend(p.vertices);
                }
                Ok(None) => {}
                Err(e) => crate::trace::mark(format!("glTF: primitive skipped: {e}")),
            }
        }
    }
    let mut mesh = finished(vertices, indices, parts, looks.into_iter().map(|l| l.material).collect(), origin.at());
    mesh.uv_ke = uv_ke;
    Ok(mesh)
}

/// How a node holds its mesh.
struct Pose<'a> {
    world: &'a Mat4,
    /// Its skeleton's, which place a skinned mesh whatever its node says; empty without one.
    joints: &'a [Mat4],
    /// How much of each morph target.
    morph: Vec<f64>,
}

struct Primitive {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    /// One for each vertex if the emission map's aren't the diffuse map's.
    uv_ke: Vec<[f32; 2]>,
}

/// One primitive's triangles in world space (from `origin`), or None for points and lines.
fn primitive(g: &Gltf, prim: &Value, pose: &Pose, look: &Look, origin: &mut Origin) -> Result<Option<Primitive>, String> {
    let mode = prim["mode"].as_u64().unwrap_or(4);
    if !matches!(mode, 4..=6) {
        return Ok(None);
    }
    let attributes = &prim["attributes"];
    let pos = g.accessor(attributes["POSITION"].as_u64().ok_or("no positions")?)?;
    if pos.comps != 3 {
        return Err("positions that aren't points".into());
    }
    let count = pos.count;
    let list: Vec<u32> = match prim["indices"].as_u64() {
        Some(i) => {
            let a = g.accessor(i)?;
            (0..a.count).take_while(|&k| go_on(k)).map(|k| a.get(k, 0) as u32).collect()
        }
        None => (0..count as u32).collect(),
    };
    if list.iter().any(|&i| i as usize >= count) {
        return Err("index out of range".into());
    }
    let mut tris: Vec<u32> = match mode {
        5 => (2..list.len()).flat_map(|k| if k % 2 == 0 { [list[k - 2], list[k - 1], list[k]] } else { [list[k - 1], list[k - 2], list[k]] }).collect(),
        6 => (2..list.len()).flat_map(|k| [list[0], list[k - 1], list[k]]).collect(),
        _ => list[..list.len() / 3 * 3].to_vec(),
    };
    if tris.is_empty() {
        return Ok(None);
    }

    let normals = g.attribute(attributes, "NORMAL", count, 3..=3);
    let uv_of = |set: u64| g.attribute(attributes, &format!("TEXCOORD_{set}"), count, 2..=2);
    let (kd, ke) = (look.material.map_kd.is_some(), look.material.map_ke.is_some());
    let uvs = uv_of(if kd || !ke { look.set_kd } else { look.set_ke });
    let uvs_ke = if kd && ke && look.set_kd != look.set_ke { Some(uv_of(look.set_ke)) } else { None };
    let colours = g.attribute(attributes, "COLOR_0", count, 3..=4);
    let targets: Vec<(f64, Option<Accessor>, Option<Accessor>)> = (prim["targets"].as_array().into_iter().flatten())
        .zip(&pose.morph)
        .filter(|(_, w)| **w != 0.0)
        .map(|(t, &w)| (w, g.attribute(t, "POSITION", count, 3..=3), g.attribute(t, "NORMAL", count, 3..=3)))
        .collect();
    let bones: Vec<(Accessor, Accessor)> = if pose.joints.is_empty() {
        Vec::new()
    } else {
        // (Four joints a set; a vertex with more than sixteen is unheard of.)
        let set = |n| Some((g.attribute(attributes, &format!("JOINTS_{n}"), count, 4..=4)?, g.attribute(attributes, &format!("WEIGHTS_{n}"), count, 4..=4)?));
        (0..4).map_while(set).collect()
    };
    // Where vertex `i` is put: its joints' matrices by weight, or its node's.
    let placed = |i: usize| -> Mat4 {
        let mut m = [0.0; 16];
        let mut sum = 0.0;
        for (joints, weights) in &bones {
            for k in 0..4 {
                let w = weights.get(i, k);
                if let Some(j) = pose.joints.get(joints.get(i, k) as usize).filter(|_| w != 0.0) {
                    sum += w;
                    m = std::array::from_fn(|c| m[c] + j[c] * w);
                }
            }
        }
        if sum > 0.0 { m.map(|c| c / sum) } else { *pose.world }
    };
    if mirrors(&placed(tris[0] as usize)) {
        tris.chunks_exact_mut(3).for_each(|t| t.swap(1, 2));
    }

    // Only the vertices it uses: files share one accessor among all their primitives.
    let used = compact(&mut tris, count);
    let mut verts = Vec::with_capacity(used.len());
    let mut own_ke = Vec::new();
    // glTF's v runs down the image; the shader flips OBJ's, which runs up.
    let flipped = |a: &Option<Accessor>, i: usize| a.as_ref().map_or([0.0; 2], |t| [t.get(i, 0) as f32, 1.0 - t.get(i, 1) as f32]);
    for (at, &i) in used.iter().enumerate() {
        if !go_on(at) {
            break;
        }
        let i = i as usize;
        let mut p = pos.three(i);
        let mut n = normals.as_ref().map(|n| n.three(i));
        for (w, by, turn) in &targets {
            for (v, d) in [(Some(&mut p), by), (n.as_mut(), turn)] {
                if let (Some(v), Some(d)) = (v, d) {
                    *v = std::array::from_fn(|k| v[k] + d.get(i, k) * w);
                }
            }
        }
        let skinned;
        let m = if bones.is_empty() {
            pose.world
        } else {
            skinned = placed(i);
            &skinned
        };
        let mut v = Vertex { pos: origin.from(point(m, p)), uv: flipped(&uvs, i), colour: [1.0; 3], ..Default::default() };
        if let Some(n) = n {
            v.normal = normal(m, n);
        }
        if let Some(c) = &colours {
            v.colour = c.three(i).map(|c| c as f32);
            v.clear = if c.comps == 4 { 1.0 - (c.get(i, 3) as f32).clamp(0.0, 1.0) } else { 0.0 };
        }
        verts.push(v);
        if let Some(a) = &uvs_ke {
            own_ke.push(flipped(a, i));
        }
    }
    if verts.len() < used.len() {
        return Ok(None);
    }
    if normals.is_none() {
        let corners = tris.iter().map(|&i| verts[i as usize]).collect();
        let uv_ke = if own_ke.is_empty() { own_ke } else { tris.iter().map(|&i| own_ke[i as usize]).collect() };
        let (vertices, indices) = soup(corners);
        return Ok(Some(Primitive { vertices, indices, uv_ke }));
    }
    Ok(Some(Primitive { vertices: verts, indices: tris, uv_ke: own_ke }))
}

/// Renumbers `tris`, places among `count`, as places in the list of those they use, which it returns.
fn compact(tris: &mut [u32], count: usize) -> Vec<u32> {
    if count / 8 > tris.len() {
        // A few of very many: without a table of them all.
        let mut used = tris.to_vec();
        used.sort_unstable();
        used.dedup();
        tris.iter_mut().for_each(|i| *i = used.binary_search(i).unwrap_or(0) as u32);
        return used;
    }
    let mut place = vec![u32::MAX; count];
    tris.iter().for_each(|&i| place[i as usize] = 0);
    let mut used = Vec::with_capacity(count);
    for (i, p) in place.iter_mut().enumerate().filter(|(_, p)| **p == 0) {
        *p = used.len() as u32;
        used.push(i as u32);
    }
    tris.iter_mut().for_each(|i| *i = place[*i as usize]);
    used
}

/// Where a texture's coordinates come from: which of the vertices' sets, and how KHR_texture_transform moves them.
fn placing(info: &Value) -> (u64, Placing) {
    let t = &info["extensions"]["KHR_texture_transform"];
    let set = t["texCoord"].as_u64().or(info["texCoord"].as_u64()).unwrap_or(0);
    if !t.is_object() {
        return (set, AS_IS);
    }
    let [ox, oy] = <[f32; 2]>::try_from(floats(&t["offset"])).unwrap_or([0.0; 2]);
    let [sx, sy] = <[f32; 2]>::try_from(floats(&t["scale"])).unwrap_or([1.0; 2]);
    let (s, c) = (t["rotation"].as_f64().unwrap_or(0.0) as f32).sin_cos();
    // (Which way it turns is as the sample renderer has it: the extension's own example turns the other way than its text.)
    (set, [c * sx, s * sy, ox, -s * sx, c * sy, oy])
}

/// A PBR material approximated for the Blinn-Phong shader.
fn look(m: &Value, texture: &mut impl FnMut(&Value) -> Option<Arc<Image>>) -> Look {
    let pbr = &m["pbrMetallicRoughness"];
    let sg = &m["extensions"]["KHR_materials_pbrSpecularGlossiness"];
    let (base, base_map, metal, rough) = if sg.is_object() {
        let base = <[f32; 4]>::try_from(floats(&sg["diffuseFactor"])).unwrap_or([1.0; 4]);
        (base, &sg["diffuseTexture"], 0.0, 1.0 - sg["glossinessFactor"].as_f64().unwrap_or(1.0) as f32)
    } else {
        let base = <[f32; 4]>::try_from(floats(&pbr["baseColorFactor"])).unwrap_or([1.0; 4]);
        let metal = pbr["metallicFactor"].as_f64().unwrap_or(1.0) as f32;
        let rough = pbr["roughnessFactor"].as_f64().unwrap_or(1.0) as f32;
        // The metallic-roughness map isn't read: where there is one, the factor is mostly a ceiling, and
        // taking it at face value turns whole models into dark mirrors.
        let metal = if pbr["metallicRoughnessTexture"].is_object() { metal * 0.25 } else { metal };
        (base, &pbr["baseColorTexture"], metal, rough)
    };
    let shine = (1.0 - rough).clamp(0.0, 1.0).powi(2);
    let mode = m["alphaMode"].as_str().unwrap_or("OPAQUE");
    let ke = <[f32; 3]>::try_from(floats(&m["emissiveFactor"])).unwrap_or([0.0; 3]);
    let (set_kd, place_kd) = placing(base_map);
    let (set_ke, place_ke) = placing(&m["emissiveTexture"]);
    let cutoff = m["alphaCutoff"].as_f64().unwrap_or(0.5) as f32;
    let material = Material {
        kd: std::array::from_fn(|i| base[i] * (1.0 - 0.7 * metal)),
        d: if mode == "BLEND" { base[3] } else { 1.0 },
        ks: std::array::from_fn(|i| ((0.04 + (base[i] - 0.04) * metal) * (0.2 + 1.6 * shine)).min(1.0)),
        ns: (2.0 / rough.powi(4).max(2e-3) - 2.0).clamp(2.0, 512.0),
        ke,
        map_ke: texture(&m["emissiveTexture"]),
        place_kd,
        place_ke,
        // The map's and the vertices' alpha against the cutoff, so the factor's goes into that. (Nothing is under 0.)
        cutout: mode == "MASK" && cutoff > 0.0,
        cutoff: (cutoff / base[3].max(1e-6)).min(2.0),
        blend: mode == "BLEND",
        map_kd: texture(base_map),
        one_sided: !m["doubleSided"].as_bool().unwrap_or(false),
    };
    Look { material, set_kd, set_ke }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::tests::{area, wic};

    /// A triangle in a data-URI buffer (three float positions, three u16 indices), under a node that moves it.
    fn triangle_gltf() -> String {
        let mut b = Vec::new();
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            b.extend(v.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            b.extend(i.to_le_bytes());
        }
        b.extend([0, 0]);
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut enc = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..=c.len() {
                enc.push(A[(n >> (18 - 6 * k) & 63) as usize] as char);
            }
        }
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"translation":[5,0,0],"children":[1]}},{{"mesh":0,"scale":[2,2,2]}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}],
            "buffers":[{{"byteLength":44,"uri":"data:application/octet-stream;base64,{enc}"}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}]}}"#
        )
    }

    #[test]
    fn walks_nodes_with_their_transforms() {
        let m = parse(&wic(), Path::new("x.gltf"), triangle_gltf().as_bytes()).unwrap();
        assert_eq!(m.triangles(), 1);
        let xs: Vec<f32> = m.vertices.iter().map(|v| v.pos[0]).collect();
        assert_eq!(xs, vec![5.0, 7.0, 5.0]);
        assert_eq!(m.max, [7.0, 2.0, 0.0]);
        // No normals in the file: from the winding.
        assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn glb_chunks_and_rotations() {
        let json = br#"{"asset":{"version":"2.0"}}"#;
        let mut b = b"glTF".to_vec();
        b.extend(2u32.to_le_bytes());
        b.extend(((12 + 8 + json.len()) as u32).to_le_bytes());
        b.extend((json.len() as u32).to_le_bytes());
        b.extend(0x4E4F_534Au32.to_le_bytes());
        b.extend(json);
        assert_eq!(glb(&b).unwrap().0, json);
        // A quarter turn about +Y takes +X to -Z.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let r = local(&serde_json::json!({"rotation": [0.0, s, 0.0, s]}));
        let p = point(&r, [1.0, 0.0, 0.0]);
        assert!((p[0]).abs() < 1e-6 && (p[2] + 1.0).abs() < 1e-6, "{p:?}");
        assert_eq!(base64("aGVsbG8="), b"hello");
        assert_eq!(percent_decoded("my%20model.bin"), "my model.bin");
    }

    /// A glTF put together in a test: its accessors' numbers go into one buffer.
    #[derive(Default)]
    pub(crate) struct Build {
        bin: Vec<u8>,
        views: Vec<Value>,
        accessors: Vec<Value>,
    }

    impl Build {
        fn view(&mut self, bytes: &[u8]) -> usize {
            self.views.push(serde_json::json!({"buffer": 0, "byteOffset": self.bin.len(), "byteLength": bytes.len()}));
            self.bin.extend(bytes);
            self.bin.resize(self.bin.len().next_multiple_of(4), 0);
            self.views.len() - 1
        }

        /// Floats, as many to an element as `ty` says.
        pub(crate) fn floats(&mut self, ty: &str, v: &[f32]) -> usize {
            let n = match ty {
                "SCALAR" => 1,
                "VEC2" => 2,
                "VEC3" => 3,
                "VEC4" => 4,
                _ => 16,
            };
            let view = self.view(&v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>());
            self.accessors.push(serde_json::json!({"bufferView": view, "componentType": 5126, "count": v.len() / n, "type": ty}));
            self.accessors.len() - 1
        }

        fn shorts(&mut self, ty: &str, n: usize, v: &[u16]) -> usize {
            let view = self.view(&v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>());
            self.accessors.push(serde_json::json!({"bufferView": view, "componentType": 5123, "count": v.len() / n, "type": ty}));
            self.accessors.len() - 1
        }

        /// The whole as a .glb; `doc` has the rest of the JSON.
        pub(crate) fn glb(&self, mut doc: Value) -> Vec<u8> {
            doc["asset"] = serde_json::json!({"version": "2.0"});
            doc["buffers"] = serde_json::json!([{"byteLength": self.bin.len()}]);
            doc["bufferViews"] = self.views.clone().into();
            doc["accessors"] = self.accessors.clone().into();
            let mut json = doc.to_string().into_bytes();
            json.resize(json.len().next_multiple_of(4), b' ');
            let mut b = b"glTF".to_vec();
            b.extend(2u32.to_le_bytes());
            b.extend(((12 + 8 + json.len() + 8 + self.bin.len()) as u32).to_le_bytes());
            for (kind, chunk) in [(0x4E4F_534Au32, &json), (0x004E_4942, &self.bin)] {
                b.extend((chunk.len() as u32).to_le_bytes());
                b.extend(kind.to_le_bytes());
                b.extend(chunk);
            }
            b
        }
    }

    const TRIANGLE: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const UP: [f32; 9] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0];

    fn read(b: &Build, doc: Value) -> Result<Mesh, String> {
        parse(&wic(), Path::new("x.glb"), &b.glb(doc))
    }

    /// One node with one primitive.
    fn one(b: &Build, primitive: Value) -> Mesh {
        read(b, serde_json::json!({"nodes": [{"mesh": 0}], "meshes": [{"primitives": [primitive]}]})).unwrap()
    }

    fn positions(m: &Mesh) -> Vec<[f32; 3]> {
        m.vertices.iter().map(|v| v.pos).collect()
    }

    #[test]
    fn sparse_accessors_and_morph_targets() {
        let mut b = Build::default();
        let (pos, up) = (b.floats("VEC3", &TRIANGLE), b.floats("VEC3", &UP));
        let at = b.view(&[1, 0]);
        let to = b.view(&[5f32, 0.0, 0.0].iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>());
        let sparse = serde_json::json!({"count": 1, "indices": {"bufferView": at, "componentType": 5123}, "values": {"bufferView": to}});
        b.accessors[pos]["sparse"] = sparse.clone();
        let m = one(&b, serde_json::json!({"attributes": {"POSITION": pos, "NORMAL": up}}));
        assert_eq!(positions(&m), [[0.0; 3], [5.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        // As a morph target: zeros but for that one, half of it by the mesh's own weight, all by the node's.
        b.accessors.push(serde_json::json!({"componentType": 5126, "count": 3, "type": "VEC3", "sparse": sparse}));
        b.accessors[pos].as_object_mut().unwrap().remove("sparse");
        let mesh = serde_json::json!([{"weights": [0.5], "primitives": [{"attributes": {"POSITION": pos, "NORMAL": up}, "targets": [{"POSITION": 2}]}]}]);
        for (node, x) in [(serde_json::json!({"mesh": 0}), 3.5), (serde_json::json!({"mesh": 0, "weights": [1.0]}), 6.0)] {
            assert_eq!(positions(&read(&b, serde_json::json!({"nodes": [node], "meshes": mesh})).unwrap())[1][0], x);
        }
    }

    #[test]
    fn a_skin_places_its_mesh_by_the_joints() {
        let mut b = Build::default();
        let (pos, up) = (b.floats("VEC3", &TRIANGLE), b.floats("VEC3", &UP));
        let joints = b.shorts("VEC4", 4, &[0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0]);
        let weights = b.floats("VEC4", &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0]);
        let mut bind = [IDENTITY, IDENTITY].concat().iter().map(|&c| c as f32).collect::<Vec<_>>();
        bind[16 + 12] = -1.0; // the second joint was bound at x 1
        let bind = b.floats("MAT4", &bind);
        let doc = serde_json::json!({
            "scenes": [{"nodes": [0, 1]}],
            "nodes": [{"mesh": 0, "skin": 0, "translation": [100, 0, 0]}, {"translation": [0, 10, 0], "children": [2]}, {"translation": [3, 0, 0]}],
            "skins": [{"joints": [1, 2], "inverseBindMatrices": bind}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": pos, "NORMAL": up, "JOINTS_0": joints, "WEIGHTS_0": weights}}]}]
        });
        // The first corner by joint 0 (up 10), the second by joint 1 (and 3 - 1 across), the third halfway; not by the node's 100.
        assert_eq!(positions(&read(&b, doc).unwrap()), [[0.0, 10.0, 0.0], [3.0, 10.0, 0.0], [1.0, 11.0, 0.0]]);
    }

    #[test]
    fn texture_transforms_and_the_second_set_of_coordinates() {
        let (set, p) = placing(&serde_json::json!({"index": 0, "texCoord": 0, "extensions": {"KHR_texture_transform": {"offset": [0.5, 0.25], "scale": [2, 4], "rotation": std::f64::consts::FRAC_PI_2, "texCoord": 1}}}));
        assert_eq!(set, 1);
        // Scaled, turned a quarter, moved.
        for (p, want) in p.iter().zip([0.0, 4.0, 0.5, -2.0, 0.0, 0.25]) {
            assert!((p - want).abs() < 1e-6, "{p} {want}");
        }
        let mut png = std::io::Cursor::new(Vec::new());
        image::write_buffer_with_format(&mut png, &[255u8, 0, 0], 1, 1, image::ExtendedColorType::Rgb8, image::ImageFormat::Png).unwrap();
        let mut b = Build::default();
        let (pos, up) = (b.floats("VEC3", &TRIANGLE), b.floats("VEC3", &UP));
        let (first, second) = (b.floats("VEC2", &[0.0; 6]), b.floats("VEC2", &[0.25; 6]));
        let view = b.view(&png.into_inner());
        let doc = |material: Value| {
            serde_json::json!({"nodes": [{"mesh": 0}], "images": [{"bufferView": view, "mimeType": "image/png"}], "textures": [{"source": 0}], "materials": [material],
                "meshes": [{"primitives": [{"material": 0, "attributes": {"POSITION": pos, "NORMAL": up, "TEXCOORD_0": first, "TEXCOORD_1": second}}]}]})
        };
        let m = read(&b, doc(serde_json::json!({"pbrMetallicRoughness": {"baseColorTexture": {"index": 0, "texCoord": 1}}}))).unwrap();
        assert_eq!((m.vertices[0].uv, m.uv_ke.len()), ([0.25, 0.75], 0));
        let m = read(&b, doc(serde_json::json!({"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}, "emissiveTexture": {"index": 0, "texCoord": 1}}))).unwrap();
        assert_eq!((m.vertices[0].uv, m.uv_ke), ([0.0, 1.0], vec![[0.25, 0.75]; 3]));
        assert_eq!(m.materials[0].ke, [0.0; 3], "no glow without a factor");
    }

    #[test]
    fn a_mirrored_part_keeps_its_front() {
        let mut b = Build::default();
        let (pos, up) = (b.floats("VEC3", &TRIANGLE), b.floats("VEC3", &UP));
        for attributes in [serde_json::json!({"POSITION": pos, "NORMAL": up}), serde_json::json!({"POSITION": pos})] {
            let m = read(&b, serde_json::json!({"nodes": [{"mesh": 0, "scale": [-1, 1, 1]}], "meshes": [{"primitives": [{"attributes": attributes}]}]})).unwrap();
            let p: Vec<[f64; 3]> = m.indices.iter().map(|&i| m.vertices[i as usize].pos.map(|c| c as f64)).collect();
            assert_eq!(crate::model::polygon::normal(&p), [0.0, 0.0, 1.0]);
            assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
        }
    }

    #[test]
    fn many_parts_of_one_accessor_take_only_their_own() {
        let mut b = Build::default();
        let n = 3000;
        let pos = b.floats("VEC3", &(0..n * 3).flat_map(|i| [(i / 3) as f32, (i % 3 == 1) as u8 as f32, (i % 3 == 2) as u8 as f32]).collect::<Vec<_>>());
        let prims: Vec<Value> = (0..n)
            .map(|i| {
                let i = i as u16 * 3;
                serde_json::json!({"attributes": {"POSITION": pos, "NORMAL": pos}, "indices": b.shorts("SCALAR", 1, &[i, i + 1, i + 2])})
            })
            .collect();
        let m = read(&b, serde_json::json!({"nodes": [{"mesh": 0}], "meshes": [{"primitives": prims}]})).unwrap();
        assert_eq!((m.vertices.len(), m.triangles()), (n * 3, n));
        assert_eq!(m.max, [n as f32 - 1.0, 1.0, 1.0]);
    }

    #[test]
    fn attributes_that_dont_fit_are_left_out() {
        let mut b = Build::default();
        let pos = b.floats("VEC3", &TRIANGLE);
        let (short, pairs) = (b.floats("VEC3", &[0.0; 6]), b.floats("VEC2", &[0.0; 6]));
        let m = one(&b, serde_json::json!({"attributes": {"POSITION": pos, "NORMAL": short, "TEXCOORD_0": short, "COLOR_0": pairs}}));
        assert_eq!((m.triangles(), m.vertices[0].normal, m.vertices[0].colour), (1, [0.0, 0.0, 1.0], [1.0; 3]));
        // Sums that overflow, and more elements than there are bytes.
        let huge = u64::MAX;
        for (view, key, v) in [(false, "count", huge), (false, "byteOffset", huge), (true, "byteOffset", huge), (true, "byteStride", huge), (true, "byteLength", huge)] {
            let mut b = Build { bin: b.bin.clone(), views: b.views.clone(), accessors: b.accessors.clone() };
            if view { b.views[0][key] = v.into() } else { b.accessors[0][key] = v.into() }
            assert_eq!(one(&b, serde_json::json!({"attributes": {"POSITION": pos}})).triangles(), 0, "{key}");
        }
        b.accessors[pos] = serde_json::json!({"componentType": 5126, "count": huge, "type": "VEC3"});
        assert_eq!(one(&b, serde_json::json!({"attributes": {"POSITION": pos}})).triangles(), 0);
    }

    #[test]
    fn nodes_that_hold_themselves_are_drawn_once() {
        let mut b = Build::default();
        let pos = b.floats("VEC3", &TRIANGLE);
        // Each node twice in the one before it, 60 deep, and the last holds the first.
        let nodes: Vec<Value> = (0..60).map(|i| serde_json::json!({"mesh": 0, "children": [(i + 1) % 60, (i + 1) % 60]})).collect();
        let m = read(&b, serde_json::json!({"scenes": [{"nodes": [0]}], "nodes": nodes, "meshes": [{"primitives": [{"attributes": {"POSITION": pos}}]}]})).unwrap();
        assert_eq!(m.triangles(), 60);
    }

    #[test]
    fn a_far_scene_keeps_its_shape() {
        let mut b = Build::default();
        let pos = b.floats("VEC3", &TRIANGLE.map(|c| c * 0.1));
        let m = read(&b, serde_json::json!({"nodes": [{"translation": [500000, 0, 4500000], "children": [1]}, {"mesh": 0}], "meshes": [{"primitives": [{"attributes": {"POSITION": pos}}]}]})).unwrap();
        assert!((area(&m) - 0.005).abs() < 1e-7 && m.max[2].abs() < 1.0, "{} {:?}", area(&m), m.max);
    }

    #[test]
    fn a_glb_with_something_after_it_and_names_with_a_percent() {
        let mut b = Build::default();
        let pos = b.floats("VEC3", &TRIANGLE);
        let doc = serde_json::json!({"nodes": [{"mesh": 0}], "meshes": [{"primitives": [{"attributes": {"POSITION": pos}}]}]});
        let good = b.glb(doc);
        for tail in [&b"\0"[..], b"\n\n\n\n\n\n\n\n\n", &[0xFF; 40]] {
            let mut b = [&good, tail].concat();
            assert_eq!(parse(&wic(), Path::new("x.glb"), &b).unwrap().triangles(), 1);
            // Counted in the header too.
            let n = b.len() as u32;
            b[8..12].copy_from_slice(&n.to_le_bytes());
            assert_eq!(parse(&wic(), Path::new("x.glb"), &b).unwrap().triangles(), 1);
        }
        assert_eq!(percent_decoded("100%\u{20AC}.png"), "100%\u{20AC}.png");
        assert_eq!(percent_decoded("100%"), "100%");
        assert_eq!(percent_decoded("%E2%82%AC"), "\u{20AC}");
    }
}
