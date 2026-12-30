//! 3D models: a Wavefront .obj with its .mtl materials (here), STL, PLY, 3MF or glTF/GLB becomes a [`Mesh`]
//! (triangles, one part per material, textures decoded), drawn by `render.rs` with Direct3D 11. The decode
//! pool renders a still of it (thumbnails, the strip, the first frame), and the window swaps in a live view to
//! orbit once the mesh has loaded (`app/model.rs`). One parse serves both: the last mesh loaded is kept
//! (`load`). Everything is shown Y-up; the 3D-printing formats (STL, 3MF), which are Z-up, are turned.

mod gltf;
mod ply;
mod polygon;
pub mod render;
mod stl;
mod texture;
mod threemf;
mod vmf;

pub use texture::Image;

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use crate::imaging::mtl;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub colour: [f32; 3],
    /// How see-through the corner is (1 less its alpha, so that 0 is solid), for a material that's cut out or blended.
    pub clear: f32,
}

/// Where a map's own coordinates come from: u = a·x + b·y + c and v = d·x + e·y + f, y down the picture.
pub type Placing = [f32; 6];
/// As the corners have them.
pub const AS_IS: Placing = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

pub struct Material {
    /// Linear diffuse colour and opacity.
    pub kd: [f32; 3],
    pub d: f32,
    pub ks: [f32; 3],
    pub ns: f32,
    /// Its own light, times `map_ke` if there is one.
    pub ke: [f32; 3],
    pub map_kd: Option<Arc<Image>>,
    pub map_ke: Option<Arc<Image>>,
    pub place_kd: Placing,
    pub place_ke: Placing,
    /// Cut out where the diffuse map is transparent (foliage, fences) rather than blended...
    pub cutout: bool,
    /// ...below this alpha.
    pub cutoff: f32,
    /// Blended by its alpha (diffuse map included) even at full opacity (glTF's BLEND).
    pub blend: bool,
    /// Only its front shows (glTF, unless it says double-sided).
    pub one_sided: bool,
}

impl Material {
    fn fallback(vertex_colours: bool) -> Material {
        Material {
            kd: if vertex_colours { [1.0; 3] } else { [0.7; 3] },
            d: 1.0,
            ks: [0.15; 3],
            ns: 40.0,
            ke: [0.0; 3],
            map_kd: None,
            map_ke: None,
            place_kd: AS_IS,
            place_ke: AS_IS,
            cutout: false,
            cutoff: 0.5,
            blend: false,
            one_sided: false,
        }
    }

    pub fn transparent(&self) -> bool {
        self.blend || self.d < 0.999
    }
}

/// `indices[start..start + count]` drawn with `materials[material]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub start: u32,
    pub count: u32,
    pub material: usize,
}

pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub parts: Vec<Part>,
    pub materials: Vec<Material>,
    /// The emission maps' coordinates, one for each vertex, when some material's aren't its diffuse map's (glTF's
    /// second set); else empty.
    pub uv_ke: Vec<[f32; 2]>,
    /// The box around what's drawn. (A model far from the origin is moved to it: `finished`.)
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Mesh {
    pub fn triangles(&self) -> usize {
        self.indices.len() / 3
    }

    /// Whether any triangle has an area. An .stl cut off while it was copied can be all zeros: every triangle at one point.
    fn shows(&self) -> bool {
        self.indices.chunks_exact(3).enumerate().take_while(|(i, _)| go_on(*i)).any(|(_, t)| {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| self.vertices[i as usize].pos.map(|p| p as f64));
            let (u, v): ([f64; 3], [f64; 3]) = (std::array::from_fn(|k| b[k] - a[k]), std::array::from_fn(|k| c[k] - a[k]));
            u[1] * v[2] != u[2] * v[1] || u[2] * v[0] != u[0] * v[2] || u[0] * v[1] != u[1] * v[0]
        })
    }

    /// The materials some part is drawn with (a format's fallback may sit unused).
    pub fn used_materials(&self) -> impl Iterator<Item = &Material> {
        let mut used = vec![false; self.materials.len()];
        for p in &self.parts {
            used[p.material] = true;
        }
        self.materials.iter().zip(used).filter(|(_, u)| *u).map(|(m, _)| m)
    }

    pub fn centre(&self) -> [f32; 3] {
        std::array::from_fn(|i| (self.min[i] + self.max[i]) / 2.0)
    }

    /// The bounding sphere's radius (half the box's diagonal).
    pub fn radius(&self) -> f32 {
        let d: f32 = (0..3).map(|i| (self.max[i] - self.min[i]).powi(2)).sum();
        (d.sqrt() / 2.0).max(1e-6)
    }
}

/// Which file a mesh came from, and its version (size and write time).
pub fn stamp(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.last_write_time() ^ m.len().rotate_left(32))
}

/// The mesh loaded last.
struct Kept {
    path: PathBuf,
    stamp: u64,
    /// The other files it was made from (materials, textures, a .bin), as they were.
    files: Vec<(PathBuf, u64)>,
    mesh: Arc<Mesh>,
    asked: Instant,
}

static LAST: Mutex<Option<Kept>> = Mutex::new(None);
/// The last mesh goes when nobody has asked for it for this long: an idle decode host sat on hundreds of MB.
const KEEP: Duration = Duration::from_secs(20);

fn kept(path: &Path, stamp_now: u64) -> Option<Arc<Mesh>> {
    let mut last = LAST.lock().unwrap();
    let k = last.as_mut().filter(|k| k.path == path && k.stamp == stamp_now && k.files.iter().all(|(p, s)| stamp(p) == *s))?;
    k.asked = Instant::now();
    Some(k.mesh.clone())
}

fn keep(k: Kept) {
    /// A thread is waiting to let the mesh go.
    static WAITING: AtomicBool = AtomicBool::new(false);
    *LAST.lock().unwrap() = Some(k);
    if WAITING.swap(true, Ordering::AcqRel) {
        return;
    }
    let wait = || {
        loop {
            std::thread::sleep(KEEP / 4);
            let mut last = LAST.lock().unwrap();
            if last.as_ref().is_none_or(|k| k.asked.elapsed() > KEEP) {
                *last = None;
                WAITING.store(false, Ordering::Release);
                return;
            }
        }
    };
    if std::thread::Builder::new().name("model-keep".into()).spawn(wait).is_err() {
        WAITING.store(false, Ordering::Release);
    }
}

thread_local! {
    /// The other files the model being loaded was made from.
    static USED: RefCell<Vec<(PathBuf, u64)>> = const { RefCell::new(Vec::new()) };
}

/// `path` goes into the model being loaded: it's read again when that file changes, or turns up.
fn uses(path: &Path) {
    let stamp = stamp(path);
    USED.with_borrow_mut(|u| u.push((path.to_path_buf(), stamp)));
}

/// How far the model being read has got: a decode host that's still counting isn't hung (`decodehost::Beat`).
pub static PROGRESS: AtomicU64 = AtomicU64::new(0);
/// In a decode host: nobody wants the model being read any more. The parsers look at it as they count.
pub static STOP: AtomicBool = AtomicBool::new(false);

fn step() {
    PROGRESS.fetch_add(1, Ordering::Relaxed);
}

/// Every so many rounds of a loop, `step`. False to end it (`STOP`): `load` then fails, whatever was read.
fn go_on(i: usize) -> bool {
    if i & 0xFFF != 0 {
        return true;
    }
    step();
    !STOP.load(Ordering::Relaxed)
}

/// The model at `path`, parsed with its materials and textures: the one loaded last when it is the same file
/// (the still and the live view each ask), else from disk.
pub fn load(f: &IWICImagingFactory, path: &Path) -> Result<Arc<Mesh>, String> {
    let st = stamp(path);
    if let Some(m) = kept(path, st) {
        return Ok(m);
    }
    USED.take();
    let t = Instant::now();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mesh = match ext.as_str() {
        "stl" => stl::parse(&bytes)?,
        "ply" => ply::parse(f, path, &bytes)?,
        "3mf" => threemf::parse(f, &bytes)?,
        "gltf" | "glb" => gltf::parse(f, path, &bytes)?,
        "vmf" => vmf::parse(&bytes)?,
        _ => {
            let obj = parse_obj(&String::from_utf8_lossy(&bytes));
            finish(f, path, obj)
        }
    };
    if STOP.load(Ordering::Relaxed) {
        return Err("no longer wanted".into());
    }
    if !mesh.shows() {
        return Err("the file has no faces".into());
    }
    let mesh = Arc::new(mesh);
    crate::trace::mark(format!(
        "model: {} triangles, {} materials in {:.0} ms",
        mesh.triangles(),
        mesh.materials.len(),
        t.elapsed().as_secs_f64() * 1000.0
    ));
    keep(Kept { path: path.to_path_buf(), stamp: st, files: USED.take(), mesh: mesh.clone(), asked: Instant::now() });
    Ok(mesh)
}

/// A parsed .obj: the mesh with placeholder materials, plus what names them.
struct Obj {
    mesh: Mesh,
    libraries: Vec<String>,
    /// Each part's material name (`usemtl`), "" for none.
    names: Vec<String>,
    vertex_colours: bool,
}

fn index(word: &str, count: usize) -> Option<usize> {
    let i: i64 = word.parse().ok()?;
    let i = if i < 0 { count as i64 + i } else { i - 1 };
    (0..count as i64).contains(&i).then_some(i as usize)
}

/// An 8-bit sRGB channel (vertex colours in OBJ, PLY, 3MF) in linear light, as the shader works.
fn linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Z-up (3D printing) to Y-up, keeping the handedness.
fn z_up<T: std::ops::Neg<Output = T> + Copy>(p: [T; 3]) -> [T; 3] {
    [p[0], p[2], -p[1]]
}

/// Whether the file's own up is Z (`z_up` turned it), so its sizes read X, Y, Z as it has them.
pub fn is_z_up(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["stl", "3mf", "vmf"].iter().any(|z| e.eq_ignore_ascii_case(z)))
}

fn bounds(points: impl Iterator<Item = [f32; 3]>) -> ([f32; 3], [f32; 3]) {
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    let mut any = false;
    for p in points {
        any = true;
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    if any { (min, max) } else { ([0.0; 3], [0.0; 3]) }
}

/// Whether a point is a place: not NaN, infinite or so far out that the maths of the view gives up.
fn sane(p: [f32; 3]) -> bool {
    p.iter().all(|c| c.abs() < 1e15)
}

/// Where a file's coordinates are counted from while it's read: its first point. A scan in map coordinates is millions
/// from the origin, and its points told apart by digits an `f32` hasn't got.
#[derive(Default)]
struct Origin(Option<[f64; 3]>);

impl Origin {
    fn from(&mut self, p: [f64; 3]) -> [f32; 3] {
        if !sane(p.map(|c| c as f32)) {
            return [f32::NAN; 3];
        }
        let o = self.0.get_or_insert(p);
        std::array::from_fn(|k| (p[k] - o[k]) as f32)
    }

    fn at(&self) -> [f64; 3] {
        self.0.unwrap_or_default()
    }
}

/// The most corners put together from a file that can place one mesh any number of times (glTF, 3MF).
const MOST_CORNERS: usize = 3 << 24;

/// How many of its own sizes from the origin a model may be before it's moved there.
const FAR: f64 = 16.0;

/// The mesh of what was read, its points counted from `origin`. A triangle with a corner that isn't a place is left out
/// (one made the whole view blank), and the bounds are of what's drawn, not of stray points. A model far from the
/// origin is moved to it, by a round number so that the floor's grid stays on round ones: the renderer hasn't the digits
/// to tell such points apart.
fn finished(mut vertices: Vec<Vertex>, mut indices: Vec<u32>, mut parts: Vec<Part>, materials: Vec<Material>, origin: [f64; 3]) -> Mesh {
    if !vertices.iter().all(|v| sane(v.pos)) {
        let mut good = Vec::with_capacity(indices.len());
        parts.retain_mut(|p| {
            let start = good.len() as u32;
            for t in indices[p.start as usize..(p.start + p.count) as usize].chunks_exact(3) {
                if t.iter().all(|&i| sane(vertices[i as usize].pos)) {
                    good.extend_from_slice(t);
                }
            }
            (p.start, p.count) = (start, good.len() as u32 - start);
            p.count > 0
        });
        indices = good;
    }
    let drawn = |vertices: &[Vertex]| bounds(indices.iter().map(|&i| vertices[i as usize].pos));
    let (mut min, mut max) = drawn(&vertices);
    let size: [f64; 3] = std::array::from_fn(|k| max[k] as f64 - min[k] as f64);
    let longest = size.iter().fold(0.0, |a: f64, &b| a.max(b));
    let round = 10f64.powf((longest.max(1e-6) * 0.2).log10().floor() + 1.0);
    let by: [f64; 3] = std::array::from_fn(|k| {
        let centre = origin[k] + (min[k] as f64 + max[k] as f64) / 2.0;
        origin[k] - if centre.abs() > longest * FAR { (centre / round).round() * round } else { 0.0 }
    });
    if by != [0.0; 3] {
        for v in &mut vertices {
            v.pos = std::array::from_fn(|k| (v.pos[k] as f64 + by[k]) as f32);
        }
        (min, max) = drawn(&vertices);
    }
    Mesh { vertices, indices, parts, materials, uv_ke: Vec::new(), min, max }
}

impl Mesh {
    /// One part, one material.
    fn single(vertices: Vec<Vertex>, indices: Vec<u32>, material: Material, origin: [f64; 3]) -> Mesh {
        let parts = vec![Part { start: 0, count: indices.len() as u32, material: 0 }];
        finished(vertices, indices, parts, vec![material], origin)
    }
}

/// Triangles as their corners (positions, uvs and colours; normals ignored): each corner gets its face's
/// normal, then those meeting at shallow angles around a shared position are smoothed together.
fn soup(mut corners: Vec<Vertex>) -> (Vec<Vertex>, Vec<u32>) {
    corners.truncate(corners.len() / 3 * 3);
    let mut weld: HashMap<[u32; 3], u32> = HashMap::new();
    let mut flat = Vec::with_capacity(corners.len());
    for (t, tri) in corners.chunks_exact_mut(3).enumerate() {
        if !go_on(t) {
            break;
        }
        let (a, b, c) = (tri[0].pos, tri[1].pos, tri[2].pos);
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        // (A triangle with no place, which `finished` leaves out, has no say in its neighbours' either.)
        let n = if n.iter().all(|c| c.is_finite()) { n } else { [0.0; 3] };
        for (k, corner) in tri.iter_mut().enumerate() {
            corner.normal = normalized(n);
            let next = weld.len() as u32;
            // (-0.0 + 0.0 is 0.0: the same place by its bits too.)
            let id = *weld.entry(corner.pos.map(|c| (c + 0.0).to_bits())).or_insert(next);
            flat.push(((t * 3 + k) as u32, id, n));
        }
    }
    smooth_by_angle(&mut corners, &mut flat);
    let n = corners.len() as u32;
    (corners, (0..n).collect())
}

fn normalized(v: [f32; 3]) -> [f32; 3] {
    // By its longest side first: the squares of a very big or small one don't fit an `f32`.
    let m = v.iter().fold(0.0, |m: f32, c| m.max(c.abs()));
    if !(m > 0.0 && m.is_finite()) || v.iter().any(|c| c.is_nan()) {
        return [0.0, 1.0, 0.0];
    }
    let v = v.map(|c| c / m);
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    v.map(|c| c / l)
}

/// The file's lines, a `\` at the end of one carrying it on over the next.
fn statements(text: &str) -> impl Iterator<Item = std::borrow::Cow<'_, str>> {
    let mut lines = text.lines();
    std::iter::from_fn(move || {
        let line = lines.next()?.trim();
        // (A comment may end in a folder's name.)
        if !line.ends_with('\\') || line.starts_with('#') {
            return Some(line.into());
        }
        let mut whole = String::new();
        let mut line = line;
        while let Some(head) = line.strip_suffix('\\') {
            whole.push_str(head);
            whole.push(' ');
            line = lines.next().unwrap_or("").trim();
        }
        whole.push_str(line);
        Some(whole.into())
    })
}

/// Parses the geometry: polygons cut into triangles, negative (relative) indices, `usemtl` parts, `s`
/// smoothing groups for files without normals (smooth within a group, flat with `s off`), and vertex colours
/// (`v x y z r g b`). A file with neither normals nor `s` (scans, CAD exports) is smoothed by angle: faces
/// meeting at under `AUTO_SMOOTH` share a normal, sharper edges stay hard.
fn parse_obj(text: &str) -> Obj {
    let mut pos: Vec<[f64; 3]> = Vec::new();
    let mut origin = Origin::default();
    let mut cols: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut vertices: Vec<Vertex> = Vec::new();
    // Per material name: its triangles' indices, in the order the names first appear.
    let mut groups: Vec<(String, Vec<u32>)> = vec![(String::new(), Vec::new())];
    let mut group_of: HashMap<String, usize> = HashMap::from([(String::new(), 0)]);
    let mut current = 0usize;
    let mut libraries = Vec::new();
    let mut smooth = 0u32;
    // (position, uv, normal, smoothing group) -> vertex.
    let mut seen: HashMap<(u32, u32, u32, u32), u32> = HashMap::new();
    // Smooth vertices without a normal in the file: summed face normals per (position, group).
    let mut sums: HashMap<(u32, u32), [f32; 3]> = HashMap::new();
    let mut smooth_vertices: Vec<(u32, (u32, u32))> = Vec::new();
    let mut corners: Vec<(usize, Option<usize>, Option<usize>)> = Vec::new();
    let mut vertex_colours = false;
    // Flat corners: (vertex, position, face normal), for smoothing by angle when the file has no `s` at all.
    let mut flat: Vec<(u32, u32, [f32; 3])> = Vec::new();
    let mut any_s = false;
    let (mut outline, mut triangles): (Vec<[f64; 3]>, Vec<[usize; 3]>) = (Vec::new(), Vec::new());

    for (i, line) in statements(text).enumerate() {
        if !go_on(i) {
            break;
        }
        let mut words = line.split_whitespace();
        let Some(key) = words.next() else { continue };
        match key {
            "v" => {
                let n: Vec<f64> = words.map_while(|w| w.parse().ok()).collect();
                if n.len() >= 3 {
                    pos.push([n[0], n[1], n[2]]);
                    // x y z r g b (some exporters write x y z w; a fourth value alone is w).
                    if n.len() >= 6 {
                        cols.push([linear(n[3] as f32), linear(n[4] as f32), linear(n[5] as f32)]);
                        vertex_colours = true;
                    } else {
                        cols.push([1.0; 3]);
                    }
                }
            }
            "vt" => {
                let n: Vec<f32> = words.map_while(|w| w.parse().ok()).collect();
                uvs.push([n.first().copied().unwrap_or(0.0), n.get(1).copied().unwrap_or(0.0)]);
            }
            "vn" => {
                let n: Vec<f32> = words.map_while(|w| w.parse().ok()).collect();
                if n.len() >= 3 {
                    normals.push(normalized([n[0], n[1], n[2]]));
                }
            }
            "s" => {
                any_s = true;
                smooth = match words.next() {
                    Some("off") | None => 0,
                    Some(w) => w.parse().unwrap_or(1),
                };
            }
            "usemtl" => {
                let name = mtl::uncommented(&line[key.len()..]).to_string();
                current = *group_of.entry(name).or_insert_with_key(|name| {
                    groups.push((name.clone(), Vec::new()));
                    groups.len() - 1
                });
            }
            "mtllib" => libraries.push(mtl::uncommented(&line[key.len()..]).to_string()),
            "f" => {
                corners.clear();
                for w in words {
                    let mut it = w.split('/');
                    let Some(p) = it.next().and_then(|s| index(s, pos.len())) else { continue };
                    let t = it.next().filter(|s| !s.is_empty()).and_then(|s| index(s, uvs.len()));
                    let n = it.next().filter(|s| !s.is_empty()).and_then(|s| index(s, normals.len()));
                    corners.push((p, t, n));
                }
                // (Nor one with a corner that isn't a place: it would spoil its neighbours' normals.)
                if corners.len() < 3 || corners.iter().any(|c| !sane(pos[c.0].map(|c| c as f32))) {
                    continue;
                }
                outline.clear();
                outline.extend(corners.iter().map(|c| pos[c.0]));
                let n = polygon::normal(&outline);
                polygon::triangles(&outline, n, &mut triangles);
                let face_normal = n.map(|c| c as f32);
                let mut ids = Vec::with_capacity(corners.len());
                for &(p, t, n) in &corners {
                    let uv = t.map_or([0.0; 2], |t| uvs[t]);
                    let id = match n {
                        Some(n) => *seen.entry((p as u32, t.map_or(u32::MAX, |t| t as u32), n as u32, 0)).or_insert_with(|| {
                            vertices.push(Vertex { pos: origin.from(pos[p]), normal: normals[n], uv, colour: cols[p], clear: 0.0 });
                            vertices.len() as u32 - 1
                        }),
                        None if smooth != 0 => {
                            let s = sums.entry((p as u32, smooth)).or_insert([0.0; 3]);
                            for k in 0..3 {
                                s[k] += face_normal[k];
                            }
                            *seen.entry((p as u32, t.map_or(u32::MAX, |t| t as u32), u32::MAX, smooth)).or_insert_with(|| {
                                vertices.push(Vertex { pos: origin.from(pos[p]), normal: [0.0; 3], uv, colour: cols[p], clear: 0.0 });
                                smooth_vertices.push((vertices.len() as u32 - 1, (p as u32, smooth)));
                                vertices.len() as u32 - 1
                            })
                        }
                        None => {
                            vertices.push(Vertex { pos: origin.from(pos[p]), normal: normalized(face_normal), uv, colour: cols[p], clear: 0.0 });
                            flat.push((vertices.len() as u32 - 1, p as u32, face_normal));
                            vertices.len() as u32 - 1
                        }
                    };
                    ids.push(id);
                }
                let out = &mut groups[current].1;
                out.extend(triangles.iter().flatten().map(|&i| ids[i]));
            }
            _ => {}
        }
    }
    for (v, key) in smooth_vertices {
        vertices[v as usize].normal = normalized(sums[&key]);
    }
    if !any_s {
        smooth_by_angle(&mut vertices, &mut flat);
    }
    let mut indices = Vec::new();
    let mut parts = Vec::new();
    let mut names = Vec::new();
    for (name, idx) in groups {
        if idx.is_empty() {
            continue;
        }
        parts.push(Part { start: indices.len() as u32, count: idx.len() as u32, material: names.len() });
        names.push(name);
        indices.extend(idx);
    }
    Obj { mesh: finished(vertices, indices, parts, Vec::new(), origin.at()), libraries, names, vertex_colours }
}

/// Faces meeting at less than this share their normals in a file without smoothing information.
const AUTO_SMOOTH: f32 = 40.0;

/// Each flat corner's normal becomes the (area-weighted) sum of the face normals at its position that lie
/// within `AUTO_SMOOTH` of its own face's.
fn smooth_by_angle(vertices: &mut [Vertex], flat: &mut [(u32, u32, [f32; 3])]) {
    let cos = AUTO_SMOOTH.to_radians().cos();
    flat.sort_unstable_by_key(|c| c.1);
    for (at, group) in flat.chunk_by(|a, b| a.1 == b.1).enumerate() {
        if !go_on(at) {
            return;
        }
        let unit: Vec<[f32; 3]> = group.iter().map(|c| normalized(c.2)).collect();
        if group.len() > CROWD {
            smooth_crowd(vertices, group, &unit, cos);
            continue;
        }
        for (i, c) in group.iter().enumerate() {
            let mut n = [0.0f32; 3];
            for (j, d) in group.iter().enumerate() {
                if unit[i][0] * unit[j][0] + unit[i][1] * unit[j][1] + unit[i][2] * unit[j][2] >= cos {
                    for k in 0..3 {
                        n[k] += d.2[k];
                    }
                }
            }
            vertices[c.0 as usize].normal = normalized(n);
        }
    }
}

/// More corners than this at one place are smoothed by `smooth_crowd`.
const CROWD: usize = 128;

/// `smooth_by_angle` for a place where very many faces meet (the tip of a fine cone, or a damaged scan with every point
/// in one place), where each corner against each other took minutes: normals that lean the same way to about 7° go
/// together first.
fn smooth_crowd(vertices: &mut [Vertex], group: &[(u32, u32, [f32; 3])], unit: &[[f32; 3]], cos: f32) {
    let mut cells: HashMap<[i8; 3], usize> = HashMap::new();
    // Each cell's summed face normals, and its summed directions.
    let mut sums: Vec<([f32; 3], [f32; 3])> = Vec::new();
    let mut cell_of = Vec::with_capacity(group.len());
    for (c, u) in group.iter().zip(unit) {
        let i = *cells.entry(u.map(|c| (c * 8.0).round() as i8)).or_insert_with(|| {
            sums.push(Default::default());
            sums.len() - 1
        });
        for k in 0..3 {
            sums[i].0[k] += c.2[k];
            sums[i].1[k] += u[k];
        }
        cell_of.push(i);
    }
    step();
    let ways: Vec<[f32; 3]> = sums.iter().map(|s| normalized(s.1)).collect();
    let normals: Vec<[f32; 3]> = ways
        .iter()
        .map(|a| {
            let near = ways.iter().zip(&sums).filter(|(b, _)| a[0] * b[0] + a[1] * b[1] + a[2] * b[2] >= cos);
            normalized(near.fold([0.0; 3], |n, (_, s)| std::array::from_fn(|k| n[k] + s.0[k])))
        })
        .collect();
    for (c, i) in group.iter().zip(cell_of) {
        vertices[c.0 as usize].normal = normals[i];
    }
}

/// Reads the .mtl libraries the model names (else one beside it with its name) and gives each part its
/// material, textures decoded once each.
fn finish(f: &IWICImagingFactory, path: &Path, obj: Obj) -> Mesh {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut defs: Vec<mtl::Material> = Vec::new();
    let mut libs: Vec<PathBuf> = Vec::new();
    for l in &obj.libraries {
        // One name with spaces, else several names.
        match mtl::resolve(dir, l) {
            Some(p) => libs.push(p),
            None => {
                libs.extend(l.split_whitespace().filter_map(|w| mtl::resolve(dir, w)));
                uses(&dir.join(l));
            }
        }
    }
    if libs.is_empty() {
        let beside = path.with_extension("mtl");
        if beside.is_file() {
            libs.push(beside);
        } else {
            uses(&beside);
        }
    }
    for lib in &libs {
        uses(lib);
        if let Ok(bytes) = std::fs::read(lib) {
            defs.extend(mtl::parse(&String::from_utf8_lossy(&bytes)));
        }
    }
    let mut images: HashMap<PathBuf, Option<Arc<Image>>> = HashMap::new();
    let mut image = |lib_dir: &Path, name: Option<&str>| -> Option<Arc<Image>> {
        let name = name?;
        let Some(p) = mtl::resolve(lib_dir, name) else {
            uses(&lib_dir.join(name));
            return None;
        };
        images
            .entry(p.clone())
            .or_insert_with(|| match texture::file(f, &p) {
                Ok(i) => Some(Arc::new(i)),
                Err(e) => {
                    crate::trace::mark(format!("model: texture {} failed: {e}", p.display()));
                    None
                }
            })
            .clone()
    };
    let lib_dir = libs.first().and_then(|l| l.parent()).unwrap_or(dir).to_path_buf();
    // By name, the first of each; and without what may be a comment ("Foo #old", which can't be told from "Material #25").
    let mut by_name: HashMap<&str, &mtl::Material> = HashMap::new();
    for m in &defs {
        by_name.entry(&m.name).or_insert(m);
    }
    for m in &defs {
        by_name.entry(m.name.split(" #").next().unwrap_or("").trim_end()).or_insert(m);
    }
    // Diffuse maps with an opacity map in them, once per pair.
    let mut masked: HashMap<(Option<*const Image>, *const Image), (Arc<Image>, bool)> = HashMap::new();
    // Tiling and offset are of coordinates that run up the picture; the shader's run down.
    let placing = |[su, sv, ou, ov]: [f32; 4]| [su, 0.0, ou, 0.0, sv, 1.0 - sv - ov];
    let mut mesh = obj.mesh;
    mesh.materials = obj
        .names
        .iter()
        .map(|name| {
            let Some(m) = by_name.get(name.as_str()) else {
                return Material::fallback(obj.vertex_colours);
            };
            let mut map_kd = image(&lib_dir, m.map("map_Kd"));
            let mut place = m.place(if map_kd.is_some() { "map_Kd" } else { "map_d" });
            // A diffuse map with transparent texels (or an opacity map) cuts out; whole-surface opacity blends, and so
            // does an opacity map that's mostly in between.
            let mut soft = false;
            if let Some(d) = image(&lib_dir, m.map("map_d")) {
                let key = (map_kd.as_ref().map(Arc::as_ptr), Arc::as_ptr(&d));
                let (i, s) = masked.entry(key).or_insert_with(|| {
                    let (i, soft) = texture::with_opacity(map_kd.as_ref(), &d);
                    (Arc::new(i), soft)
                });
                (map_kd, soft) = (Some(i.clone()), *s);
            }
            let cutout = !soft && map_kd.as_ref().is_some_and(|i| i.pixels.chunks_exact(4).any(|p| p[3] < 250));
            if map_kd.is_none() {
                place = [1.0, 1.0, 0.0, 0.0];
            }
            let map_ke = image(&lib_dir, m.map("map_Ke"));
            // An emission map with no colour of its own beside it, or a black one as exporters write it, glows as it is.
            let ke = m.ke.filter(|k| map_ke.is_none() || k.iter().any(|&c| c > 0.0)).unwrap_or(if map_ke.is_some() { [1.0; 3] } else { [0.0; 3] });
            Material {
                kd: m.kd.unwrap_or(if obj.vertex_colours { [1.0; 3] } else { [0.8; 3] }),
                d: m.d.unwrap_or(1.0).clamp(0.0, 1.0),
                ks: m.ks.unwrap_or([0.0; 3]),
                ns: m.ns.unwrap_or(10.0).clamp(1.0, 1000.0),
                ke,
                place_ke: placing(m.place("map_Ke")),
                map_ke,
                place_kd: placing(place),
                map_kd,
                cutout,
                cutoff: 0.5,
                blend: soft,
                one_sided: false,
            }
        })
        .collect();
    mesh
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const CUBE: &str = "mtllib cube.mtl\n\
        o Cube\n\
        v -1 -1 -1\nv 1 -1 -1\nv 1 1 -1\nv -1 1 -1\nv -1 -1 1\nv 1 -1 1\nv 1 1 1\nv -1 1 1\n\
        vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
        usemtl Red\n\
        f 1/1 2/2 3/3 4/4\nf 5/1 8/4 7/3 6/2\n\
        usemtl Blue\n\
        f 1 5 6 2\nf -5 -1 -2 -6\n\
        usemtl Red\n\
        f 2 6 7 3\nf 1 4 8 5\n";

    #[test]
    fn a_model_with_nothing_to_see_is_refused() {
        // Zeros after an .stl's header: triangles, all at one point.
        let m = stl::parse(&vec![0u8; 84 + 50 * 3]).unwrap();
        assert_eq!((m.triangles(), m.shows()), (3, false));
        // Three points in a line have no area either.
        assert!(!parse_obj("v 0 0 0\nv 1 1 1\nv 2 2 2\nf 1 2 3\n").mesh.shows());
        // One real triangle is enough, however small.
        assert!(parse_obj("v 0 0 0\nv 1e-9 0 0\nv 0 1e-9 0\nf 1 1 1\nf 1 2 3\n").mesh.shows());
        assert!(parse_obj(CUBE).mesh.shows());
        let f = wic();
        let path = std::env::temp_dir().join(format!("looker-zeros-{}.stl", std::process::id()));
        std::fs::write(&path, vec![0u8; 84 + 50 * 3]).unwrap();
        let r = load(&f, &path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(r.err().as_deref(), Some("the file has no faces"));
    }

    #[test]
    fn quads_fan_into_triangles_grouped_by_material() {
        let o = parse_obj(CUBE);
        assert_eq!(o.mesh.triangles(), 12);
        assert_eq!(o.names, vec!["Red".to_string(), "Blue".to_string()]);
        assert_eq!(o.mesh.parts, vec![Part { start: 0, count: 24, material: 0 }, Part { start: 24, count: 12, material: 1 }]);
        assert_eq!(o.libraries, vec!["cube.mtl".to_string()]);
        assert_eq!((o.mesh.min, o.mesh.max), ([-1.0; 3], [1.0; 3]));
        // No normals, no `s`: every corner its own vertex; a cube's 90° edges stay hard under smoothing by
        // angle, so each keeps its face's normal (from the winding).
        assert_eq!(o.mesh.vertices.len(), 24);
        assert_eq!(o.mesh.vertices[0].normal, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn smoothing_groups_share_normals_and_negative_indices_count_back() {
        let o = parse_obj("v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\ns 1\nf 1 2 3\nf 1 4 2\nf -1 -2 -3\n");
        assert_eq!(o.mesh.triangles(), 3);
        // Vertex 1 is shared by the first two faces: one vertex, a normal between theirs.
        let v1 = o.mesh.vertices[0];
        assert!(v1.normal[1] > 0.7 && v1.normal[2] > 0.7 && v1.normal[0].abs() < 1e-6, "{:?}", v1.normal);
        let last = &o.mesh.indices[6..9];
        assert_eq!(last.iter().map(|&i| o.mesh.vertices[i as usize].pos).collect::<Vec<_>>(), vec![[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
    }

    #[test]
    fn shallow_creases_smooth_and_s_off_stays_flat() {
        // Two triangles folded 20° along the edge 1-2.
        let fold = "v 0 0 0
v 0 1 0
v 1 0 0
v -1 0 0.364
f 1 3 2
f 1 2 4
";
        let o = parse_obj(fold);
        let at_origin: Vec<[f32; 3]> = o.mesh.vertices.iter().filter(|v| v.pos == [0.0; 3]).map(|v| v.normal).collect();
        assert_eq!(at_origin.len(), 2);
        assert!((at_origin[0][0] - at_origin[1][0]).abs() < 1e-5, "{at_origin:?}");
        let o = parse_obj(&format!("s off
{fold}"));
        let at_origin: Vec<[f32; 3]> = o.mesh.vertices.iter().filter(|v| v.pos == [0.0; 3]).map(|v| v.normal).collect();
        assert!((at_origin[0][0] - at_origin[1][0]).abs() > 0.1, "{at_origin:?}");
    }

    #[test]
    fn vertex_colours_and_given_normals() {
        let o = parse_obj("v 0 0 0 1 0 0\nv 1 0 0 0 1 0\nv 0 1 0 0 0 1\nvn 0 0 2\nf 1//1 2//1 3//1\n");
        assert!(o.vertex_colours);
        assert_eq!(o.mesh.vertices[1].colour, [0.0, 1.0, 0.0]);
        assert_eq!(o.mesh.vertices[2].normal, [0.0, 0.0, 1.0]);
    }

    pub(crate) use crate::imaging::wic::tests::folder;

    pub(crate) fn wic() -> IWICImagingFactory {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    /// The area of all a mesh's triangles.
    pub(super) fn area(m: &Mesh) -> f32 {
        let at = |i: u32| m.vertices[i as usize].pos.map(|c| c as f64);
        let one = |t: &[u32]| polygon::normal(&[at(t[0]), at(t[1]), at(t[2])]).iter().map(|c| c * c).sum::<f64>().sqrt() / 2.0;
        m.indices.chunks_exact(3).map(one).sum::<f64>() as f32
    }

    #[test]
    fn dented_faces_long_lines_and_names_with_a_hash() {
        let o = parse_obj("v 2 1 0\nv 1 1 0\nv 1 2 0\nv 0 2 0\nv 0 0 0\nv 2 0 0\nusemtl Material #25\nf 1 2 3 \\\n 4 5 6\n# in C:\\models\\\nf 1 2 3\n");
        assert_eq!(o.mesh.triangles(), 5);
        assert!((area(&o.mesh) - 3.5).abs() < 1e-5, "{}", area(&o.mesh));
        assert_eq!(o.names, ["Material #25"]);
    }

    #[test]
    fn a_model_far_away_keeps_its_shape_and_size() {
        // A 1 x 1 square in map coordinates, and one near enough to stay where it is.
        let square = |x: f64, y: f64| format!("v {} {} 0\nv {} {} 0\nv {} {} 0\nv {} {} 0\nf 1 2 3 4\n", x, y, x + 1.0, y, x + 1.0, y + 1.0, x, y + 1.0);
        let far = parse_obj(&square(500_000.25, 4_500_000.25)).mesh;
        assert!((area(&far) - 1.0).abs() < 1e-5);
        assert_eq!([far.max[0] - far.min[0], far.max[1] - far.min[1]], [1.0, 1.0]);
        assert_eq!((far.min[0], far.min[1]), (-0.75, -0.75), "moved by whole units");
        let near = parse_obj(&square(3.0, 3.0)).mesh;
        assert_eq!((near.min, near.max), ([3.0, 3.0, 0.0], [4.0, 4.0, 0.0]));
    }

    #[test]
    fn damaged_points_are_left_out() {
        for bad in ["inf", "nan", "1e300", "1e38"] {
            let m = parse_obj(&format!("v 0 0 0\nv 1 0 0\nv 0 1 0\nv {bad} 0 0\nv 50 50 50\nf 1 2 3\nf 1 2 4\n")).mesh;
            // (Nor does the point no face uses count.)
            assert_eq!((m.triangles(), m.max), (1, [1.0, 1.0, 0.0]), "{bad}");
            assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
        }
    }

    #[test]
    fn a_crowd_at_one_place_is_smoothed_soon() {
        // -0 is 0: two triangles, bent a little along the edge from 0 0 0.
        let v = |x: f32, y: f32, z: f32| Vertex { pos: [x, y, z], ..Default::default() };
        let (s, _) = soup(vec![v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0), v(-0.0, -0.0, 0.0), v(0.0, 1.0, 0.0), v(-1.0, 0.0, 0.3)]);
        assert_eq!(s[0].normal, s[3].normal);
        // A cone of 60,000 sides, its tip shared by all: as smooth as it was with few.
        let t = Instant::now();
        let n = 60_000;
        let at = |i: usize| (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
        let cone = (0..n).flat_map(|i| [v(0.0, 0.2, 0.0), v(at(i).0, 0.0, at(i).1), v(at(i + 1).0, 0.0, at(i + 1).1)]).collect();
        let (s, _) = soup(cone);
        assert!(s[0].normal[1] > 0.99, "{:?}", s[0].normal);
        assert!(t.elapsed().as_secs() < 5);
    }

    #[test]
    fn mtl_opacity_tiling_and_glow() {
        let f = wic();
        let dir = folder("model-mtl");
        let image = |name: &str, px: &[u8]| image::save_buffer(dir.join(name), px, px.len() as u32 / 3, 1, image::ExtendedColorType::Rgb8).unwrap();
        image("red.png", &[255, 0, 0]);
        image("hole.png", &[255, 255, 255, 0, 0, 0]);
        image("glass.png", &[128, 128, 128]);
        let mtl = "newmtl Fence #2\nmap_Kd -s 2 4 1 -o 0.25 0.5 red.png\nmap_d hole.png\nnewmtl Glass\nmap_d glass.png\nnewmtl Lamp\nKe 0 0 0\nmap_Ke red.png\nnewmtl Dark\nKe 0.5 0 0\n";
        std::fs::write(dir.join("m.mtl"), mtl).unwrap();
        let path = dir.join("m.obj");
        let faces: String = ["Fence #2", "Glass", "Lamp", "Dark"].iter().map(|n| format!("usemtl {n}\nf 1 2 3\n")).collect();
        std::fs::write(&path, format!("mtllib m.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\n{faces}")).unwrap();
        let m = load(&f, &path).unwrap();
        let [fence, glass, lamp, dark] = [0, 1, 2, 3].map(|i| &m.materials[i]);
        assert_eq!(fence.map_kd.as_ref().unwrap().pixels, [0, 0, 255, 255, 0, 0, 255, 0]);
        assert!(fence.cutout && !fence.blend);
        // u' = 2u + 0.25 across; up the picture v' = 4v + 0.5, so down it 1 - v' = 4(1 - v) + 1 - 4 - 0.5.
        assert_eq!(fence.place_kd, [2.0, 0.0, 0.25, 0.0, 4.0, -3.5]);
        assert!(glass.blend && glass.map_kd.as_ref().unwrap().pixels == [255, 255, 255, 128]);
        assert_eq!((lamp.ke, dark.ke), ([1.0; 3], [0.5, 0.0, 0.0]));

        // The same mesh for as long as none of its files changes.
        assert!(Arc::ptr_eq(&m, &load(&f, &path).unwrap()) || LAST.lock().unwrap().as_ref().is_none_or(|k| k.path != path));
        std::fs::write(dir.join("m.mtl"), mtl.replace("Ke 0.5 0 0", "Ke 0.25 0 0")).unwrap();
        assert_eq!(load(&f, &path).unwrap().materials[3].ke, [0.25, 0.0, 0.0]);
    }
}
