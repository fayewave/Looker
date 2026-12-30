//! 3MF: a zip with the model as XML (`3D/3dmodel.model`, or wherever `_rels/.rels` points). Objects are meshes
//! (`vertex`, `triangle`) or assemblies of other objects (`component`, with a transform; the production
//! extension's `p:path` takes them from another part of the zip, as Bambu Studio and PrusaSlicer write them).
//! The `build` items place objects. Colours come from `basematerials` and the materials extension's `colorgroup`,
//! `texture2dgroup` (pictures in the zip), `compositematerials` and `multiproperties`, per corner, triangle or object.
//! Millimetres, Z-up.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use super::{Image, MOST_CORNERS, Material, Mesh, Origin, Part, Vertex, finished, go_on, linear, soup, texture, z_up};

/// A tag's local name (namespace prefix dropped), its attributes' text, and whether it closes (`</x>`).
struct Tag<'a> {
    name: &'a str,
    attrs: &'a str,
    close: bool,
}

/// Where the tag that starts `s` ends: its first `>` outside quotes.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'>' => return Some(i),
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None => {}
        }
    }
    None
}

fn tags(xml: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        loop {
            rest = &rest[rest.find('<')?..];
            // What's in a comment or a CDATA section isn't the model's, tags or not.
            if let Some((_, end)) = [("<!--", "-->"), ("<![CDATA[", "]]>")].into_iter().find(|(s, _)| rest.starts_with(s)) {
                rest = &rest[rest.find(end)? + end.len()..];
                continue;
            }
            let end = tag_end(rest)?;
            let inner = &rest[1..end];
            rest = &rest[end + 1..];
            if inner.starts_with('?') || inner.starts_with('!') {
                continue;
            }
            let close = inner.starts_with('/');
            let inner = inner.trim_start_matches('/').trim_end_matches('/');
            let split = inner.find(char::is_whitespace).unwrap_or(inner.len());
            let full = &inner[..split];
            let name = full.rsplit(':').next().unwrap_or(full);
            return Some(Tag { name, attrs: &inner[split..], close });
        }
    })
}

/// An attribute by local name (any prefix).
fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let key = key.rsplit(':').next().unwrap_or(key);
        let after = rest[eq + 1..].trim_start();
        let q = after.chars().next().filter(|q| matches!(q, '"' | '\''))?;
        let close = after[1..].find(q)? + 1;
        if key == name {
            return Some(&after[1..close]);
        }
        rest = &after[close + 1..];
    }
    None
}

fn num<T: std::str::FromStr>(attrs: &str, name: &str) -> Option<T> {
    attr(attrs, name)?.trim().parse().ok()
}

/// The numbers in an attribute, spaces between them.
fn nums<T: std::str::FromStr>(attrs: &str, name: &str) -> Vec<T> {
    attr(attrs, name).map(|t| t.split_whitespace().filter_map(|s| s.parse().ok()).collect()).unwrap_or_default()
}

/// A part of the zip an attribute names, as the zip has it.
fn part_name(attrs: &str, name: &str) -> String {
    attr(attrs, name).unwrap_or("").trim_start_matches('/').to_string()
}

/// "#RRGGBB" or "#RRGGBBAA", in linear light, and its alpha.
fn colour(hex: &str) -> Option<[f32; 4]> {
    let h = hex.trim().trim_start_matches('#');
    let c = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok().map(|v| v as f32 / 255.0);
    Some([linear(c(0)?), linear(c(2)?), linear(c(4)?), c(6).unwrap_or(1.0)])
}

/// A 3MF transform: 12 numbers, row vectors ([x y z 1] times a 4x3 matrix).
type Affine = [f64; 12];
const IDENTITY: Affine = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

fn affine(attrs: &str) -> Affine {
    nums(attrs, "transform").try_into().unwrap_or(IDENTITY)
}

fn apply(m: &Affine, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|j| p[0] * m[j] + p[1] * m[3 + j] + p[2] * m[6 + j] + m[9 + j])
}

/// `a` then `b`.
fn then(a: &Affine, b: &Affine) -> Affine {
    let mut out = [0.0; 12];
    for r in 0..4 {
        for j in 0..3 {
            let base = if r == 3 { b[9 + j] } else { 0.0 };
            out[r * 3 + j] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + j]).sum::<f64>() + base;
        }
    }
    out
}

/// A triangle's corners, and the property group and each corner's place in it (0: none).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Triangle {
    corners: [u32; 3],
    pid: u32,
    p: [u32; 3],
}

#[derive(Default)]
struct Object {
    vertices: Vec<[f64; 3]>,
    triangles: Vec<Triangle>,
    /// (part path or "" for this one, object id, transform).
    components: Vec<(String, u32, Affine)>,
}

/// A group of properties, by the element that made it.
enum Group {
    /// `basematerials`' displaycolor, `colorgroup`'s color.
    Colours(Vec<[f32; 4]>),
    /// `texture2dgroup`: the texture's id and places in it.
    Texture(u32, Vec<[f32; 2]>),
    /// `compositematerials`: which base materials, and how much of each.
    Mix(u32, Vec<usize>, Vec<Vec<f32>>),
    /// `multiproperties`: the groups laid over each other, whether each multiplies, and places in them.
    Layers(Vec<u32>, Vec<bool>, Vec<Vec<usize>>),
}

/// What a corner is painted with.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Paint {
    colour: [f32; 4],
    /// A texture's id, and the place in it.
    texture: Option<(u32, [f32; 2])>,
}

/// One model part: its objects by id, and what they're painted with.
#[derive(Default)]
struct Model {
    objects: HashMap<u32, Object>,
    groups: HashMap<u32, Group>,
    /// Textures' pictures in the zip.
    textures: HashMap<u32, String>,
}

impl Model {
    /// Property `i` of group `pid`. `deep`: from inside another group (one doesn't hold its own kind).
    fn paint(&self, pid: u32, i: usize, deep: bool) -> Option<Paint> {
        const WHITE: [f32; 4] = [1.0; 4];
        match self.groups.get(&pid)? {
            Group::Colours(c) => c.get(i).map(|&colour| Paint { colour, texture: None }),
            Group::Texture(id, uv) => uv.get(i).map(|&uv| Paint { colour: WHITE, texture: Some((*id, uv)) }),
            Group::Mix(base, which, parts) if !deep => {
                let mut sum = [0.0; 4];
                for (&m, &k) in which.iter().zip(parts.get(i)?) {
                    let c = self.paint(*base, m, true)?.colour;
                    sum = std::array::from_fn(|n| sum[n] + c[n] * k);
                }
                Some(Paint { colour: sum, texture: None })
            }
            Group::Layers(pids, multiply, places) if !deep => {
                let mut all: Option<Paint> = None;
                for (n, &pid) in pids.iter().enumerate() {
                    let i = places.get(i)?.get(n).copied().unwrap_or(0);
                    // (A layer may be a mix itself, but not layers.)
                    let inner = matches!(self.groups.get(&pid), Some(Group::Layers(..)));
                    let Some(top) = self.paint(pid, i, inner) else { continue };
                    all = Some(match all {
                        None => top,
                        Some(under) if n > 0 && multiply.get(n - 1).copied().unwrap_or(false) => {
                            Paint { colour: std::array::from_fn(|k| under.colour[k] * top.colour[k]), texture: top.texture.or(under.texture) }
                        }
                        // Over it, as far as it's solid. (A picture counts as solid.)
                        Some(_) if top.texture.is_some() || top.colour[3] > 0.99 => top,
                        Some(under) => Paint { colour: std::array::from_fn(|k| under.colour[k] + (top.colour[k] - under.colour[k]) * top.colour[3]), texture: under.texture },
                    });
                }
                all
            }
            _ => None,
        }
    }
}

/// A model part, and its build items: (part path or "" for this one, object id, transform).
fn read_model(xml: &str) -> (Model, Vec<(String, u32, Affine)>) {
    let mut model = Model::default();
    let mut build = Vec::new();
    let mut group: Option<(u32, Group)> = None;
    // The object being read, and its own property.
    let mut current: Option<(u32, Object, u32, u32)> = None;
    for (i, t) in tags(xml).enumerate() {
        if !go_on(i) {
            break;
        }
        match (t.name, t.close) {
            ("basematerials" | "colorgroup" | "texture2dgroup" | "compositematerials" | "multiproperties", false) => {
                let id = |name: &str| num(t.attrs, name).unwrap_or(0);
                let new = match t.name {
                    "texture2dgroup" => Group::Texture(id("texid"), Vec::new()),
                    "compositematerials" => Group::Mix(id("matid"), nums(t.attrs, "matindices"), Vec::new()),
                    "multiproperties" => {
                        let ways = attr(t.attrs, "blendmethods").unwrap_or("").split_whitespace().map(|w| w == "multiply").collect();
                        Group::Layers(nums(t.attrs, "pids"), ways, Vec::new())
                    }
                    _ => Group::Colours(Vec::new()),
                };
                group = num(t.attrs, "id").map(|id| (id, new));
            }
            ("basematerials" | "colorgroup" | "texture2dgroup" | "compositematerials" | "multiproperties", true) => {
                if let Some((id, g)) = group.take() {
                    model.groups.insert(id, g);
                }
            }
            ("base" | "color" | "tex2coord" | "composite" | "multi", false) => match &mut group {
                // (One that can't be read keeps its place: the others are asked for by theirs.)
                Some((_, Group::Colours(c))) => c.push(attr(t.attrs, "displaycolor").or(attr(t.attrs, "color")).and_then(colour).unwrap_or([1.0; 4])),
                Some((_, Group::Texture(_, uv))) => uv.push([num(t.attrs, "u").unwrap_or(0.0), num(t.attrs, "v").unwrap_or(0.0)]),
                Some((_, Group::Mix(_, _, parts))) => parts.push(nums(t.attrs, "values")),
                Some((_, Group::Layers(_, _, places))) => places.push(nums(t.attrs, "pindices")),
                None => {}
            },
            ("texture2d", false) => {
                model.textures.insert(num(t.attrs, "id").unwrap_or(0), part_name(t.attrs, "path"));
            }
            ("object", false) => {
                current = Some((num(t.attrs, "id").unwrap_or(0), Object::default(), num(t.attrs, "pid").unwrap_or(0), num(t.attrs, "pindex").unwrap_or(0)));
            }
            ("object", true) => {
                if let Some((id, o, ..)) = current.take() {
                    model.objects.insert(id, o);
                }
            }
            ("vertex", false) => {
                if let Some((_, o, ..)) = &mut current {
                    o.vertices.push([num(t.attrs, "x").unwrap_or(0.0), num(t.attrs, "y").unwrap_or(0.0), num(t.attrs, "z").unwrap_or(0.0)]);
                }
            }
            ("triangle", false) => {
                if let Some((_, o, object_pid, object_pindex)) = &mut current {
                    let (Some(a), Some(b), Some(c)) = (num(t.attrs, "v1"), num(t.attrs, "v2"), num(t.attrs, "v3")) else { continue };
                    // A corner's property without a group of its own is in the object's.
                    let p1 = num(t.attrs, "p1").unwrap_or(*object_pindex);
                    let p = [p1, num(t.attrs, "p2").unwrap_or(p1), num(t.attrs, "p3").unwrap_or(p1)];
                    o.triangles.push(Triangle { corners: [a, b, c], pid: num(t.attrs, "pid").unwrap_or(*object_pid), p });
                }
            }
            ("component", false) => {
                if let Some((_, o, ..)) = &mut current {
                    o.components.push((part_name(t.attrs, "path"), num(t.attrs, "objectid").unwrap_or(0), affine(t.attrs)));
                }
            }
            ("item", false) => build.push((part_name(t.attrs, "path"), num(t.attrs, "objectid").unwrap_or(0), affine(t.attrs))),
            _ => {}
        }
    }
    (model, build)
}

/// The most one file in the zip may unpack to: a few MB can hold any amount.
const MOST_BYTES: u64 = 1 << 30;

/// A file in the zip; None when it isn't there, is damaged or is past `most`.
fn unpacked(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str, most: u64) -> Option<Vec<u8>> {
    let mut file = zip.by_name(name).ok()?.take(most + 1);
    let mut out = Vec::new();
    loop {
        super::step();
        if file.by_ref().take(1 << 20).read_to_end(&mut out).ok()? == 0 {
            return (out.len() as u64 <= most).then_some(out);
        }
    }
}

pub fn parse(f: &IWICImagingFactory, bytes: &[u8]) -> Result<Mesh, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut read = |name: &str| String::from_utf8(unpacked(&mut zip, name, MOST_BYTES)?).ok();
    // The root model: as `_rels/.rels` says, else the usual place.
    let root = read("_rels/.rels")
        .and_then(|rels| {
            tags(&rels).find(|t| t.name == "Relationship" && attr(t.attrs, "Type").is_some_and(|ty| ty.ends_with("/3dmodel"))).and_then(|t| attr(t.attrs, "Target")).map(|s| s.trim_start_matches('/').to_string())
        })
        .unwrap_or_else(|| "3D/3dmodel.model".to_string());
    let mut parts: HashMap<String, Model> = HashMap::new();
    let (model, build) = read_model(&read(&root).ok_or("no 3D model in the package")?);
    // The parts that items and components point into, and those that these point into.
    let points_to = |m: &Model| m.objects.values().flat_map(|o| o.components.iter().map(|c| c.0.clone())).collect::<Vec<_>>();
    let mut wanted: Vec<String> = build.iter().map(|b| b.0.clone()).chain(points_to(&model)).collect();
    let mut asked: HashSet<String> = HashSet::from([String::new()]);
    parts.insert(String::new(), model);
    while let Some(p) = wanted.pop() {
        if asked.insert(p.clone()) {
            if let Some(xml) = read(&p) {
                let model = read_model(&xml).0;
                wanted.extend(points_to(&model));
                parts.insert(p, model);
            }
        }
    }

    // Objects to place: (part, id, transform), from the build (or every object when it is empty).
    let mut stack: Vec<(&str, u32, Affine, u32)> = if build.is_empty() {
        parts[""].objects.keys().map(|&id| ("", id, IDENTITY, 0)).collect()
    } else {
        build.iter().map(|(p, id, m)| (p.as_str(), *id, *m, 0)).collect()
    };
    // The corners by the picture they're painted with (its part and id), None first: a mesh part each.
    let mut looks: Vec<(Option<(&str, u32)>, Vec<Vertex>)> = vec![(None, Vec::new())];
    let mut look_of: HashMap<(&str, u32), usize> = HashMap::new();
    let mut origin = Origin::default();
    let mut coloured = false;
    let (mut total, mut placed) = (0usize, 0usize);
    while let Some((part, id, m, depth)) = stack.pop() {
        let Some((model, o)) = parts.get(part).and_then(|p| Some((p, p.objects.get(&id)?))) else { continue };
        // Assemblies of assemblies multiply: a small file can ask for any number of objects.
        placed += 1;
        total += o.triangles.len() * 3;
        if !go_on(placed) || placed > MOST_OBJECTS || total > MOST_CORNERS {
            crate::trace::mark("3MF: too many objects, the rest left out");
            break;
        }
        if depth < 16 && stack.len() + o.components.len() <= MOST_OBJECTS {
            for (path, child, cm) in &o.components {
                // A component in "" means the same part as its parent.
                stack.push((if path.is_empty() { part } else { path }, *child, then(cm, &m), depth + 1));
            }
        }
        for (i, t) in o.triangles.iter().enumerate() {
            if !go_on(i) {
                break;
            }
            if t.corners.iter().any(|&i| i as usize >= o.vertices.len()) {
                continue;
            }
            let paints = t.p.map(|p| if t.pid == 0 { None } else { model.paint(t.pid, p as usize, false) });
            coloured |= paints[0].is_some();
            let look = paints[0].and_then(|p| p.texture).map_or(0, |(id, _)| {
                *look_of.entry((part, id)).or_insert_with(|| {
                    looks.push((Some((part, id)), Vec::new()));
                    looks.len() - 1
                })
            });
            for (&i, p) in t.corners.iter().zip(paints) {
                let c = p.map_or([1.0; 4], |p| p.colour);
                let uv = p.and_then(|p| p.texture).map_or([0.0; 2], |(_, uv)| uv);
                looks[look].1.push(Vertex { pos: origin.from(z_up(apply(&m, o.vertices[i as usize]))), uv, colour: [c[0], c[1], c[2]], ..Default::default() });
            }
        }
    }

    let mut corners: Vec<Vertex> = Vec::new();
    let (mut mesh_parts, mut materials) = (Vec::new(), Vec::new());
    let mut pictures: HashMap<String, Option<Arc<Image>>> = HashMap::new();
    for (picture, c) in looks {
        if c.is_empty() {
            continue;
        }
        let mut material = Material::fallback(coloured);
        if let Some(name) = picture.and_then(|(part, id)| parts[part].textures.get(&id)) {
            let read = || texture::memory(f, &unpacked(&mut zip, name, MOST_BYTES / 4)?).ok().map(Arc::new);
            material.map_kd = pictures.entry(name.clone()).or_insert_with(read).clone();
        }
        mesh_parts.push(Part { start: corners.len() as u32, count: c.len() as u32, material: materials.len() });
        materials.push(material);
        corners.extend(c);
    }
    if corners.is_empty() {
        return Err("no triangles".into());
    }
    let (vertices, indices) = soup(corners);
    Ok(finished(vertices, indices, mesh_parts, materials, origin.at()))
}

/// The most objects an assembly places.
const MOST_OBJECTS: usize = 1 << 18;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::wic;
    use std::io::Write;

    #[test]
    fn reads_tags_attributes_and_transforms() {
        let xml = r##"<?xml version="1.0"?><model xmlns:m="x"><resources><basematerials id="1"><base name="r" displaycolor="#FF0000FF"/></basematerials>
            <object id="2" pid="1" pindex="0"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices>
            <triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
            <object id="3"><components><component objectid="2" transform="1 0 0 0 1 0 0 0 1 10 0 0"/></components></object></resources>
            <build><item objectid="3" transform="2 0 0 0 2 0 0 0 2 0 0 5"/></build></model>"##;
        let (model, build) = read_model(xml);
        assert_eq!(model.objects[&2].triangles, vec![Triangle { corners: [0, 1, 2], pid: 1, p: [0; 3] }]);
        assert_eq!(model.paint(1, 0, false).unwrap().colour, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(model.objects[&3].components[0].1, 2);
        let m = then(&model.objects[&3].components[0].2, &build[0].2);
        // Moved 10 along x, then scaled 2 and lifted 5.
        assert_eq!(apply(&m, [1.0, 0.0, 0.0]), [22.0, 0.0, 5.0]);
        assert_eq!(attr(r#" p:path="/3D/Objects/a.model" objectid="4""#, "path"), Some("/3D/Objects/a.model"));
        assert_eq!(attr(" a=\u{e9}b\u{e9} c=\"1\"", "c"), None);
    }

    const TRIANGLE: &str = r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles>"#;
    const END: &str = "</triangles></mesh></object>";

    fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn model(resources: &str, build: &str) -> String {
        format!("<model><resources>{resources}</resources><build>{build}</build></model>")
    }

    fn mesh(xml: &str, others: &[(&str, &[u8])]) -> Result<Mesh, String> {
        parse(&wic(), &package(&[&[("3D/3dmodel.model", xml.as_bytes())], others].concat()))
    }

    #[test]
    fn corners_have_colours_of_their_own() {
        let groups = r##"<colorgroup id="1"><color color="#000000"/><color color="#FF0000FF"/><color color="#00FF00FF"/></colorgroup>
            <basematerials id="4"><base displaycolor="#FF0000"/><base displaycolor="#0000FF"/></basematerials>
            <compositematerials id="5" matid="4" matindices="0 1"><composite values="0.25 0.75"/></compositematerials>
            <multiproperties id="6" pids="4 1" blendmethods="multiply"><multi pindices="0 1"/><multi pindices="1 1"/></multiproperties>"##;
        // p1 is in the object's group; p2 and p3 are p1 unless they're given.
        let xml = model(&format!(r#"{groups}<object id="2" pid="1" pindex="0">{TRIANGLE}<triangle v1="0" v2="1" v3="2" p1="1" p2="2"/>
            <triangle v1="0" v2="1" v3="2"/><triangle v1="0" v2="1" v3="2" pid="5" p1="0"/><triangle v1="0" v2="1" v3="2" pid="6" p1="0" p2="1"/>{END}"#), r#"<item objectid="2"/>"#);
        let m = mesh(&xml, &[]).unwrap();
        let c: Vec<[f32; 3]> = m.vertices.iter().map(|v| v.colour).collect();
        let (red, green, black) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0; 3]);
        assert_eq!(c[..6], [red, green, red, black, black, black]);
        assert_eq!(c[6], [0.25, 0.0, 0.75]);
        assert_eq!(c[9..], [red, black, red]);
    }

    #[test]
    fn items_come_from_other_parts_and_not_from_comments() {
        let item = r#"<item objectid="7" p:path="/3D/other.model"/>"#;
        let commented = format!(r#"<!-- <object id="9">{TRIANGLE}<triangle v1="0" v2="1" v3="2"/>{END} --><metadata name="a > b">x</metadata>"#);
        let xml = model(&commented, &format!(r#"<!-- <item objectid="7" p:path="/3D/other.model"/> <item objectid="9"/> -->{item}"#));
        let other = model(&format!(r#"<object id="7">{TRIANGLE}<triangle v1="0" v2="1" v3="2"/>{END}"#), "");
        let m = mesh(&xml, &[("3D/other.model", other.as_bytes())]).unwrap();
        assert_eq!(m.triangles(), 1);
        assert_eq!(m.max, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn a_texture_in_the_package() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::write_buffer_with_format(&mut png, &[255u8, 0, 0], 1, 1, image::ExtendedColorType::Rgb8, image::ImageFormat::Png).unwrap();
        let xml = model(&format!(r#"<texture2d id="1" path="/3D/Textures/a.png" contenttype="image/png"/>
            <texture2dgroup id="2" texid="1"><tex2coord u="0" v="0"/><tex2coord u="0.5" v="0"/><tex2coord u="0" v="1"/></texture2dgroup>
            <object id="3">{TRIANGLE}<triangle v1="0" v2="1" v3="2"/><triangle v1="0" v2="1" v3="2" pid="2" p1="0" p2="1" p3="2"/>{END}"#), r#"<item objectid="3"/>"#);
        let m = mesh(&xml, &[("3D/Textures/a.png", &png.into_inner())]).unwrap();
        assert_eq!(m.parts.iter().map(|p| (p.count, m.materials[p.material].map_kd.is_some())).collect::<Vec<_>>(), [(3, false), (3, true)]);
        assert_eq!(m.vertices[3..].iter().map(|v| v.uv).collect::<Vec<_>>(), [[0.0, 0.0], [0.5, 0.0], [0.0, 1.0]]);
    }

    #[test]
    fn an_assembly_of_itself_ends() {
        let twice = |id: u32, of: u32| format!(r#"<object id="{id}"><components>{}</components></object>"#, format!(r#"<component objectid="{of}"/>"#).repeat(50));
        let xml = model(&format!(r#"<object id="1">{TRIANGLE}<triangle v1="0" v2="1" v3="2"/>{END}{}{}"#, twice(2, 3), twice(3, 2)), r#"<item objectid="1"/><item objectid="2"/>"#);
        let t = std::time::Instant::now();
        let _ = mesh(&xml, &[]);
        assert!(t.elapsed().as_secs() < 5);
    }

    #[test]
    fn far_from_the_origin_it_keeps_its_shape() {
        let xml = model(&format!(r#"<object id="1">{TRIANGLE}<triangle v1="0" v2="1" v3="2"/>{END}"#), r#"<item objectid="1" transform="0.1 0 0 0 0.1 0 0 0 0.1 500000 4500000 0"/>"#);
        let m = mesh(&xml, &[]).unwrap();
        assert!((crate::model::tests::area(&m) - 0.005).abs() < 1e-7);
        assert!((m.max[0] - m.min[0] - 0.1).abs() < 1e-6 && m.max[0].abs() < 1.0);
    }

    #[test]
    fn a_file_that_unpacks_to_too_much_is_refused() {
        let bytes = package(&[("a", &[0u8; 5000])]);
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes.as_slice())).unwrap();
        assert_eq!(unpacked(&mut zip, "a", 5000).map(|b| b.len()), Some(5000));
        assert!(unpacked(&mut zip, "a", 4999).is_none());
    }
}
