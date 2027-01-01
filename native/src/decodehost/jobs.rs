//! The last of the user actions' decodes in a host (2026-11-24): the full-size pictures that copy image,
//! wallpaper, print and saving an edit work from (`fileops::full_image`, `full_image_own_space`), and the 3D
//! viewer's mesh (`model::load`), which used to load in Looker once the host had read the model's still.
//!
//! Each is one job in an MTA host, pixels and geometry back through a shared section. A crash or hang sets the file
//! aside like any other (`crashed`); the action then fails as a file that can't be read does.

use std::path::Path;
use std::process::Child;
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;

use super::*;
use crate::fileops::Image;
use crate::model::{Material, Mesh, Part, Vertex};
use crate::xlsx::{Borders, Cell, ColWidth, Font, HAlign, Line, Range, Row, Sheet, Style, VAlign, Workbook};

pub const FULL: u8 = 17;
pub const FULL_OWN: u8 = 18;
pub const MESH: u8 = 19;
/// A document page's text and where each character is (`crate::doctext`): PDFium parses the PDF here, not in
/// Looker.
pub const PAGE_TEXT: u8 = 21;
/// An Excel workbook for the spreadsheet view.
pub const WORKBOOK: u8 = 23;
/// A PDF's page on its own, from the host that drew its first.
pub const PDF_PAGE: u8 = 25;

/// Page `page` of a PDF at exactly `w × h`, premultiplied BGRA, if a host that has drawn a PDF is free (the one that drew
/// this one's first page): opening it there again is far quicker than starting a session's host. None: there's none.
pub fn pdf_page(path: &Path, page: usize, w: u32, h: u32) -> Option<Result<Vec<u8>, String>> {
    if !active() {
        return None;
    }
    let stamp = crate::engine::stamp(path);
    if let Some(why) = crashed(path, stamp) {
        return Some(Err(why.to_string()));
    }
    let fields = |out: &mut wire::W| {
        out.path(path);
        out.u32(page as u32);
        out.u32(w);
        out.u32(h);
    };
    let read = |b: &[u8], child: &Child| {
        let mut r = wire::R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        let (len, handle) = (r.u64()? as usize, r.u64()?);
        (len == w as usize * h as usize * 4).then_some(())?;
        Some(Ok(unshare(child, handle, &[len])?.pop()?))
    };
    match run(Kind::Mta, PDF_PAGE, &fields, &mut |_| true, false, Pick::PdfNow, read) {
        Ok(r) => Some(r),
        Err(Fail::NoHost) => None,
        Err(f) => Some(Err(failed(path, stamp, &f))),
    }
}

/// `imaging::page_text` in a host: None when no host can be had (read it in Looker), Some(None) when it couldn't.
pub fn page_text(path: &Path, page: usize) -> Option<Option<crate::doctext::PageText>> {
    one(path, PAGE_TEXT, &|w| w.u32(page as u32), |b, _| {
        let mut r = wire::R(b);
        match r.status()? {
            Ok(()) => Some(crate::doctext::PageText::read(&mut r)),
            Err(e) => {
                crate::trace::mark(format!("page text: {e}"));
                Some(None)
            }
        }
    })
}

/// `fileops::full_image` in a host. None: no host can be had (do it in Looker); Some(None): it couldn't be read.
pub fn full_image(path: &Path, page: usize) -> Option<Option<Image>> {
    one(path, FULL, &|w| w.u32(page as u32), |b, child| {
        let mut r = wire::R(b);
        r.status()?.ok()?;
        Some(read_image(&mut r, child))
    })
}

/// `fileops::full_image_own_space` in a host, as `full_image`.
pub fn full_image_own_space(path: &Path) -> Option<Option<(Image, Option<Vec<u8>>)>> {
    one(path, FULL_OWN, &|_| {}, |b, child| {
        let mut r = wire::R(b);
        r.status()?.ok()?;
        let icc = match r.u8()? {
            0 => None,
            _ => Some(r.bytes()?),
        };
        Some(read_image(&mut r, child).map(|i| (i, icc)))
    })
}

/// `model::load` in a host: None when no host can be had (load it in Looker). It ends early, with an error, once it isn't
/// `wanted`: the next model waited for a host behind every big one stepped past.
pub fn load_mesh(path: &Path, wanted: &dyn Fn() -> bool) -> Option<Result<Arc<Mesh>, String>> {
    if !active() {
        return None;
    }
    let stamp = crate::engine::stamp(path);
    if let Some(why) = crashed(path, stamp) {
        return Some(Err(why.to_string()));
    }
    if !wanted() {
        return Some(Err("no longer wanted".into()));
    }
    match run(Kind::Mta, MESH, &|w| w.path(path), &mut |_| wanted(), true, Pick::Any, read_mesh) {
        Ok(r) => Some(r.map(Arc::new)),
        Err(Fail::NoHost) => None,
        Err(f) => Some(Err(failed(path, stamp, &f))),
    }
}

/// `imaging::sheet::open` in a host, as `load_mesh`.
pub fn workbook(path: &Path) -> Option<Result<Workbook, String>> {
    if !active() {
        return None;
    }
    let stamp = crate::engine::stamp(path);
    if let Some(why) = crashed(path, stamp) {
        return Some(Err(why.to_string()));
    }
    let read = |b: &[u8], child: &Child| {
        let mut r = wire::R(b);
        if let Err(e) = r.status()? {
            return Some(Err(e));
        }
        let (len, handle) = (r.u64()? as usize, r.u64()?);
        let bytes = unshare(child, handle, &[len])?.pop()?;
        Some(Ok(read_workbook(&mut wire::R(&bytes))?))
    };
    match ask(Kind::Mta, WORKBOOK, &|w| w.path(path), read) {
        Ok(r) => Some(r),
        Err(Fail::NoHost) => None,
        Err(f) => Some(Err(failed(path, stamp, &f))),
    }
}

/// A job whose answer is "read or not": None when no host can be had, Some(None) when it couldn't be read (a crash
/// or hang remembered).
fn one<T>(path: &Path, req: u8, fields: &dyn Fn(&mut wire::W), read: impl FnOnce(&[u8], &Child) -> Option<Option<T>>) -> Option<Option<T>> {
    if !active() {
        return None;
    }
    let stamp = crate::engine::stamp(path);
    if crashed(path, stamp).is_some() {
        return Some(None);
    }
    let all = |w: &mut wire::W| {
        w.path(path);
        fields(w);
    };
    match ask(Kind::Mta, req, &all, read) {
        Ok(r) => Some(r),
        Err(Fail::NoHost) => None,
        Err(f) => {
            failed(path, stamp, &f);
            Some(None)
        }
    }
}

fn read_image(r: &mut wire::R, child: &Child) -> Option<Image> {
    if r.u8()? != 0 {
        return None;
    }
    let (width, height, len, handle) = (r.u32()?, r.u32()?, r.u64()? as usize, r.u64()?);
    let pixels = unshare(child, handle, &[len])?.pop()?;
    Some(Image { width, height, pixels })
}

fn write_image(w: &mut wire::W, img: Option<&Image>) -> Option<HANDLE> {
    let Some(img) = img else {
        w.u8(1);
        return None;
    };
    w.u8(0);
    w.u32(img.width);
    w.u32(img.height);
    w.u64(img.pixels.len() as u64);
    let s = share(&[&img.pixels]);
    w.u64(s.map_or(0, |h| h.0 as u64));
    s
}

/// The host's side of these jobs (from `run_job`); false when the request is garbled.
pub fn serve(kind: u8, path: &Path, r: &mut wire::R, w: &mut wire::W, shared: &mut Option<HANDLE>) -> bool {
    match kind {
        FULL => {
            let Some(page) = r.u32() else { return false };
            let img = crate::fileops::full_image(path, page as usize);
            w.trace_pub();
            w.u8(0);
            *shared = write_image(w, img.as_ref());
        }
        FULL_OWN => {
            let got = crate::fileops::full_image_own_space(path);
            w.trace_pub();
            w.u8(0);
            match got.as_ref().and_then(|(_, icc)| icc.as_ref()) {
                Some(p) => {
                    w.u8(1);
                    w.bytes(p);
                }
                None => w.u8(0),
            }
            *shared = write_image(w, got.as_ref().map(|(i, _)| i));
        }
        PAGE_TEXT => {
            let Some(page) = r.u32() else { return false };
            let got = crate::imaging::page_text(path, page as usize);
            w.trace_pub();
            match got {
                Ok(t) => {
                    w.u8(0);
                    t.write(w);
                }
                Err(e) => {
                    w.u8(1);
                    w.str(&e);
                }
            }
        }
        PDF_PAGE => {
            let (Some(page), Some(pw), Some(ph)) = (r.u32(), r.u32(), r.u32()) else { return false };
            let px = crate::dochost::one_page(path, page as usize, pw, ph);
            w.trace_pub();
            match &px {
                Ok(px) => {
                    w.u8(0);
                    w.u64(px.len() as u64);
                    *shared = share(&[px]);
                    w.u64(shared.map_or(0, |h| h.0 as u64));
                }
                Err(e) => w.err_pub(e),
            }
        }
        MESH => {
            let mesh = unsafe {
                windows::Win32::System::Com::CoCreateInstance(
                    &windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2,
                    None,
                    windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
                )
            }
            .map_err(|e| e.message().to_string())
            .and_then(|f| crate::model::load(&f, path));
            *shared = write_mesh(w, &mesh);
        }
        WORKBOOK => {
            let book = crate::imaging::sheet::open(path);
            w.trace_pub();
            match &book {
                Ok(b) => {
                    let mut all = wire::W::default();
                    write_workbook(&mut all, b);
                    w.u8(0);
                    w.u64(all.0.len() as u64);
                    *shared = share(&[&all.0]);
                    w.u64(shared.map_or(0, |h| h.0 as u64));
                }
                Err(e) => w.err_pub(e),
            }
        }
        _ => return false,
    }
    true
}

// --- Meshes on the wire -------------------------------------------------------------------------------------------

fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

fn from_bytes<T: Copy + Default>(b: &[u8]) -> Option<Vec<T>> {
    let size = std::mem::size_of::<T>();
    if size == 0 || b.len() % size != 0 {
        return None;
    }
    let mut v = vec![T::default(); b.len() / size];
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), v.as_mut_ptr() as *mut u8, b.len()) };
    Some(v)
}

/// A mesh: its numbers in the frame; vertices, indices and each texture once (materials can share one) in a shared
/// section.
fn write_mesh(w: &mut wire::W, mesh: &Result<Arc<Mesh>, String>) -> Option<HANDLE> {
    w.trace_pub();
    let m = match mesh {
        Ok(m) => m,
        Err(e) => {
            w.err_pub(e);
            return None;
        }
    };
    w.u8(0);
    for v in m.min.iter().chain(m.max.iter()) {
        w.f32(*v);
    }
    w.u32(m.parts.len() as u32);
    for p in &m.parts {
        w.u32(p.start);
        w.u32(p.count);
        w.u32(p.material as u32);
    }
    let mut textures: Vec<&Arc<crate::model::Image>> = Vec::new();
    w.u32(m.materials.len() as u32);
    for mat in &m.materials {
        for v in mat.kd.iter().chain([mat.d].iter()).chain(mat.ks.iter()).chain([mat.ns].iter()).chain(mat.ke.iter()).chain([mat.cutoff].iter()).chain(&mat.place_kd).chain(&mat.place_ke) {
            w.f32(*v);
        }
        w.u8(mat.cutout as u8 | (mat.blend as u8) << 1 | (mat.one_sided as u8) << 2);
        let (kd, ke) = (texture(&mut textures, &mat.map_kd), texture(&mut textures, &mat.map_ke));
        w.u32(kd);
        w.u32(ke);
    }
    let (vb, ib, uv) = (as_bytes(&m.vertices), as_bytes(&m.indices), as_bytes(&m.uv_ke));
    w.u64(vb.len() as u64);
    w.u64(ib.len() as u64);
    w.u64(uv.len() as u64);
    w.u32(textures.len() as u32);
    for t in &textures {
        w.u32(t.width);
        w.u32(t.height);
        w.u64(t.pixels.len() as u64);
    }
    let mut chunks: Vec<&[u8]> = vec![vb, ib, uv];
    chunks.extend(textures.iter().map(|t| t.pixels.as_slice()));
    let s = share(&chunks);
    w.u64(s.map_or(0, |h| h.0 as u64));
    s
}

/// A texture's place in the section (each once), u32::MAX for none.
fn texture<'a>(textures: &mut Vec<&'a Arc<crate::model::Image>>, t: &'a Option<Arc<crate::model::Image>>) -> u32 {
    let Some(t) = t else { return u32::MAX };
    match textures.iter().position(|o| Arc::ptr_eq(o, t)) {
        Some(i) => i as u32,
        None => {
            textures.push(t);
            (textures.len() - 1) as u32
        }
    }
}

fn read_mesh(b: &[u8], child: &Child) -> Option<Result<Mesh, String>> {
    let mut r = wire::R(b);
    if let Err(e) = r.status()? {
        return Some(Err(e));
    }
    let f3 = |r: &mut wire::R| -> Option<[f32; 3]> { Some([r.f32()?, r.f32()?, r.f32()?]) };
    let (min, max) = (f3(&mut r)?, f3(&mut r)?);
    let n = r.u32()? as usize;
    let mut parts = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        parts.push(Part { start: r.u32()?, count: r.u32()?, material: r.u32()? as usize });
    }
    let n = r.u32()? as usize;
    let mut mats = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let kd = f3(&mut r)?;
        let d = r.f32()?;
        let ks = f3(&mut r)?;
        let ns = r.f32()?;
        let ke = f3(&mut r)?;
        let cutoff = r.f32()?;
        let (mut place_kd, mut place_ke) = ([0.0; 6], [0.0; 6]);
        for v in place_kd.iter_mut().chain(&mut place_ke) {
            *v = r.f32()?;
        }
        let flags = r.u8()?;
        let (tkd, tke) = (r.u32()?, r.u32()?);
        // (Its textures are filled in below.)
        let m = Material { kd, d, ks, ns, ke, map_kd: None, map_ke: None, place_kd, place_ke, cutout: flags & 1 != 0, cutoff, blend: flags & 2 != 0, one_sided: flags & 4 != 0 };
        mats.push((m, tkd, tke));
    }
    let (vlen, ilen, uvlen) = (r.u64()? as usize, r.u64()? as usize, r.u64()? as usize);
    let n = r.u32()? as usize;
    let mut sizes = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        sizes.push((r.u32()?, r.u32()?, r.u64()? as usize));
    }
    let handle = r.u64()?;
    let mut lens = vec![vlen, ilen, uvlen];
    lens.extend(sizes.iter().map(|s| s.2));
    let mut chunks = unshare(child, handle, &lens)?.into_iter();
    let vertices: Vec<Vertex> = from_bytes(&chunks.next()?)?;
    let indices: Vec<u32> = from_bytes(&chunks.next()?)?;
    let uv_ke: Vec<[f32; 2]> = from_bytes(&chunks.next()?)?;
    let textures: Vec<Arc<crate::model::Image>> =
        sizes.iter().zip(chunks).map(|(&(width, height, _), pixels)| Arc::new(crate::model::Image { width, height, pixels })).collect();
    let tex = |i: u32| textures.get(i as usize).cloned();
    let materials: Vec<Material> = mats.into_iter().map(|(m, tkd, tke)| Material { map_kd: tex(tkd), map_ke: tex(tke), ..m }).collect();
    // Indices that run past the vertices or parts past the indices would read out of bounds on the GPU.
    if indices.iter().any(|&i| i as usize >= vertices.len()) || parts.iter().any(|p| (p.start as usize + p.count as usize) > indices.len() || p.material >= materials.len()) {
        return None;
    }
    // So would a texture with fewer pixels than its size says, or fewer coordinates than vertices.
    if textures.iter().any(|t| t.pixels.len() as u64 != t.width as u64 * t.height as u64 * 4) || !(uv_ke.is_empty() || uv_ke.len() == vertices.len()) {
        return None;
    }
    Some(Ok(Mesh { vertices, indices, parts, materials, uv_ke, min, max }))
}

// --- Workbooks on the wire ----------------------------------------------------------------------------------------

fn opt<T>(w: &mut wire::W, v: &Option<T>, put: impl FnOnce(&mut wire::W, &T)) {
    w.u8(v.is_some() as u8);
    if let Some(v) = v {
        put(w, v);
    }
}

fn read_opt<T>(r: &mut wire::R, get: impl FnOnce(&mut wire::R) -> Option<T>) -> Option<Option<T>> {
    if r.u8()? == 0 { Some(None) } else { get(r).map(Some) }
}

fn list<T>(r: &mut wire::R, mut get: impl FnMut(&mut wire::R) -> Option<T>) -> Option<Vec<T>> {
    let n = r.u32()? as usize;
    let mut v = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        v.push(get(r)?);
    }
    v.shrink_to_fit();
    Some(v)
}

const H_ALIGNS: [HAlign; 6] = [HAlign::General, HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Fill, HAlign::Justify];
const V_ALIGNS: [VAlign; 3] = [VAlign::Top, VAlign::Center, VAlign::Bottom];
const KINDS: [crate::xlsx::Kind; 4] = [crate::xlsx::Kind::Number, crate::xlsx::Kind::Text, crate::xlsx::Kind::Bool, crate::xlsx::Kind::Error];

fn write_workbook(w: &mut wire::W, b: &Workbook) {
    w.u8(b.truncated as u8);
    w.u32(b.styles.len() as u32);
    for s in &b.styles {
        w.str(&s.font.name);
        w.f32(s.font.size);
        w.u8(s.font.bold as u8 | (s.font.italic as u8) << 1 | (s.font.underline as u8) << 2 | (s.font.strike as u8) << 3 | (s.wrap as u8) << 4);
        opt(w, &s.font.color, |w, c| w.u32(*c));
        opt(w, &s.fill, |w, c| w.u32(*c));
        for l in [&s.borders.left, &s.borders.right, &s.borders.top, &s.borders.bottom] {
            opt(w, l, |w, l| {
                w.f32(l.width);
                w.u32(l.color);
                w.u8(l.double as u8);
            });
        }
        w.u8(H_ALIGNS.iter().position(|a| *a == s.h).unwrap_or(0) as u8);
        w.u8(V_ALIGNS.iter().position(|a| *a == s.v).unwrap_or(2) as u8);
        w.u8(s.indent);
        w.str(&s.numfmt);
    }
    w.u32(b.sheets.len() as u32);
    for s in &b.sheets {
        w.str(&s.name);
        w.u8(s.hidden as u8 | (s.gridlines as u8) << 1 | (s.chart as u8) << 2 | (s.fit as u8) << 3 | (s.styled_blanks as u8) << 4);
        w.f32(s.default_w);
        w.f32(s.default_h);
        for v in [s.freeze_rows, s.freeze_cols, s.last_row, s.last_col] {
            w.u32(v);
        }
        w.u32(s.cols.len() as u32);
        for c in &s.cols {
            w.u32(c.min);
            w.u32(c.max);
            w.f32(c.width);
            w.u8(c.hidden as u8);
            opt(w, &c.style, |w, v| w.u32(*v));
        }
        w.u32(s.merges.len() as u32);
        for m in &s.merges {
            for v in [m.r0, m.c0, m.r1, m.c1] {
                w.u32(v);
            }
        }
        w.u32(s.rows.len() as u32);
        for r in &s.rows {
            w.u32(r.row);
            opt(w, &r.height, |w, h| w.f32(*h));
            w.u8(r.hidden as u8);
            opt(w, &r.style, |w, v| w.u32(*v));
            w.u32(r.cells.len() as u32);
            for c in &r.cells {
                w.u32(c.col);
                // Text is mostly what's stored: sent once.
                let same = c.raw == c.text;
                w.u8(KINDS.iter().position(|k| *k == c.kind).unwrap_or(1) as u8 | (same as u8) << 4);
                w.str(&c.text);
                if !same {
                    w.str(&c.raw);
                }
                w.u32(c.style);
                opt(w, &c.formula, |w, f| w.str(f));
                opt(w, &c.color, |w, v| w.u32(*v));
            }
        }
    }
}

fn read_workbook(r: &mut wire::R) -> Option<Workbook> {
    let truncated = r.u8()? != 0;
    let styles = list(r, |r| {
        let (name, size, flags) = (r.str()?, r.f32()?, r.u8()?);
        let color = read_opt(r, |r| r.u32())?;
        let fill = read_opt(r, |r| r.u32())?;
        let mut line = || read_opt(r, |r| Some(Line { width: r.f32()?, color: r.u32()?, double: r.u8()? != 0 }));
        let borders = Borders { left: line()?, right: line()?, top: line()?, bottom: line()? };
        Some(Style {
            font: Font { name, size, bold: flags & 1 != 0, italic: flags & 2 != 0, underline: flags & 4 != 0, strike: flags & 8 != 0, color },
            fill,
            borders,
            h: *H_ALIGNS.get(r.u8()? as usize)?,
            v: *V_ALIGNS.get(r.u8()? as usize)?,
            wrap: flags & 16 != 0,
            indent: r.u8()?,
            numfmt: r.str()?,
        })
    })?;
    let sheets = list(r, |r| {
        let (name, flags) = (r.str()?, r.u8()?);
        let (default_w, default_h) = (r.f32()?, r.f32()?);
        let (freeze_rows, freeze_cols, last_row, last_col) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        let cols = list(r, |r| Some(ColWidth { min: r.u32()?, max: r.u32()?, width: r.f32()?, hidden: r.u8()? != 0, style: read_opt(r, |r| r.u32())? }))?;
        let merges = list(r, |r| Some(Range { r0: r.u32()?, c0: r.u32()?, r1: r.u32()?, c1: r.u32()? }))?;
        let rows = list(r, |r| {
            Some(Row {
                row: r.u32()?,
                height: read_opt(r, |r| r.f32())?,
                hidden: r.u8()? != 0,
                style: read_opt(r, |r| r.u32())?,
                cells: list(r, |r| {
                    let (col, flags) = (r.u32()?, r.u8()?);
                    let text = r.str()?;
                    let raw = if flags & 16 != 0 { text.clone() } else { r.str()? };
                    let kind = *KINDS.get((flags & 15) as usize)?;
                    Some(Cell { col, text, raw, kind, style: r.u32()?, formula: read_opt(r, |r| r.str())?, color: read_opt(r, |r| r.u32())? })
                })?,
            })
        })?;
        let mut s = Sheet {
            name,
            hidden: flags & 1 != 0,
            rows,
            cols,
            default_w,
            default_h,
            merges,
            merge_reach: Vec::new(),
            freeze_rows,
            freeze_cols,
            gridlines: flags & 2 != 0,
            last_row,
            last_col,
            chart: flags & 4 != 0,
            fit: flags & 8 != 0,
            styled_blanks: flags & 16 != 0,
        };
        s.index_merges();
        Some(s)
    })?;
    Some(Workbook { sheets, styles, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbooks_travel_whole() {
        let mut book = crate::xlsx::read(crate::xlsx::tests::sample(), "d/mm/yyyy").unwrap();
        crate::imaging::sheet::fit_rows(&mut book).unwrap();
        let mut w = wire::W::default();
        write_workbook(&mut w, &book);
        let got = read_workbook(&mut wire::R(&w.0)).unwrap();
        assert_eq!((&got.sheets, &got.styles, got.truncated), (&book.sheets, &book.styles, book.truncated));
        // Cut short, it isn't one.
        assert!((0..w.0.len()).step_by(7).all(|n| read_workbook(&mut wire::R(&w.0[..n])).is_none()));
    }

    /// `LOOKER_DECODE_HOST_EXE`: a workbook through a real host, one that isn't readable, and one that crashes it.
    #[test]
    #[ignore]
    fn reads_workbooks_in_a_host() {
        let dir = std::env::temp_dir().join("looker-workbook-host");
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.xlsx");
        std::fs::write(&good, crate::xlsx::tests::sample()).unwrap();
        let here = crate::imaging::sheet::open(&good).unwrap();
        let there = workbook(&good).expect("no host").unwrap();
        assert_eq!((&there.sheets, &there.styles), (&here.sheets, &here.styles));
        let bad = dir.join("bad.xlsx");
        std::fs::write(&bad, b"nope").unwrap();
        assert!(workbook(&bad).expect("no host").unwrap_err().contains("not an Excel workbook"));
    }

    /// What a host makes of each file listed in `LOOKER_FILES`, a line each, written to `LOOKER_OUT`: run it with two
    /// builds as `LOOKER_DECODE_HOST_EXE` and compare the files. Videos play on the graphics card.
    #[test]
    #[ignore]
    fn writes_down_what_hosts_read() {
        use crate::imaging::{audio, video};
        use std::hash::{Hash, Hasher};
        use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*};
        assert!(active(), "set LOOKER_DECODE_HOST_EXE");
        let sum = |b: &dyn Fn(&mut std::hash::DefaultHasher)| {
            let mut h = std::hash::DefaultHasher::new();
            b(&mut h);
            format!("{:08x}", h.finish() as u32)
        };
        let mut device = None;
        unsafe {
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None).unwrap();
        }
        let device = device.unwrap();
        let gpu = windows::core::Interface::as_raw(&device);
        let samples = |s: &[f32], h: &mut std::hash::DefaultHasher| s.iter().for_each(|v| v.to_bits().hash(h));
        let mut lines = String::new();
        for path in std::fs::read_to_string(std::env::var("LOOKER_FILES").unwrap()).unwrap().lines() {
            let p = Path::new(path);
            let mut line = path.to_string();
            let mut add = |what: &str, r: String| line.push_str(&format!(" | {what} {r}"));
            let out = Output { space: Space::Srgb, generation: 0 };
            add("still", decode(p, 0, 400, 300, false, &out).expect("a host").map_or_else(|e| e, |d| format!("{}x{} {} frames {}", d.width, d.height, d.frames.len(), sum(&|h| d.frames.iter().for_each(|f| f.pixels.hash(h))))));
            let job = crate::thumbs::Job { path: p.into(), stamp: 0, size: 256, cloud: false };
            add("thumb", thumb(&job).expect("a host").map_or("none".into(), |(w, h, px)| format!("{w}x{h} {}", sum(&|s| px.hash(s)))));
            add("facts", metadata(p).map_or("none".into(), |m| sum(&|h| format!("{m:?}").hash(h))));
            use crate::shell_icons::Kind as Icon;
            let ext = p.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            for kind in [Icon::Extension(ext), Icon::Path(p.parent().unwrap().into()), Icon::Location(path.replace('/', "\\"), 0)] {
                add("icon", icon(&kind, 32).expect("a host").map_or("none".into(), |i| sum(&|h| i.bgra.hash(h))));
            }
            if crate::format::of_path(p) == Format::Video {
                add("video", match video::Decoder::open(p, gpu, false) {
                    Err(e) => e,
                    Ok((mut d, _)) => {
                        let still = d.still_at(0, true, 0, 320, 240, 3).map(|s| s.map(|(w, h, px)| format!("{w}x{h} {}", sum(&|s| px.hash(s)))));
                        let (mut pictures, mut sound, mut end) = (0, std::hash::DefaultHasher::new(), "going".to_string());
                        while pictures < 60 {
                            match d.next() {
                                Ok(video::Item::Picture(_)) => pictures += 1,
                                Ok(video::Item::Audio(t, s)) => {
                                    t.hash(&mut sound);
                                    samples(&s, &mut sound);
                                }
                                Ok(_) => end = "end".into(),
                                Err(e) => end = e,
                            }
                            if end != "going" {
                                break;
                            }
                        }
                        format!("{still:?} {pictures} pictures, sound {:08x}, {end}", sound.finish() as u32)
                    }
                });
            }
            if matches!(crate::format::of_path(p), Format::Video | Format::Audio) {
                add("sound", match audio::Reader::open(p, None) {
                    Err(e) => e,
                    Ok(mut a) => {
                        let (mut s, mut n) = (std::hash::DefaultHasher::new(), 0);
                        for _ in 0..200 {
                            match a.read() {
                                Ok(audio::Block::Samples(_, b)) => {
                                    n += b.len();
                                    samples(b, &mut s);
                                }
                                _ => break,
                            }
                        }
                        format!("{n} samples {:08x}", s.finish() as u32)
                    }
                });
            }
            lines.push_str(&line.replace('\n', " "));
            lines.push('\n');
        }
        std::fs::write(std::env::var("LOOKER_OUT").unwrap(), lines).unwrap();
    }

    /// A 3D model through a real host: `LOOKER_DECODE_HOST_EXE` (a built looker.exe).
    #[test]
    #[ignore]
    fn a_model_comes_through_a_host() {
        assert!(active(), "set LOOKER_DECODE_HOST_EXE");
        let dir = crate::imaging::wic::tests::folder("model-host");
        image::save_buffer(dir.join("t.png"), &[9u8, 8, 7, 0], 1, 1, image::ExtendedColorType::Rgba8).unwrap();
        // Two sets of coordinates, a transform, one side: what a mesh has beyond a plain one's.
        let floats = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
        std::fs::write(dir.join("m.bin"), [floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]), floats(&[0.0, 0.0, 1.0, 0.0, 1.0, 1.0])].concat()).unwrap();
        let path = dir.join("m.gltf");
        let doc = r#"{"buffers":[{"byteLength":60,"uri":"m.bin"}],"bufferViews":[{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":24}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}],
            "images":[{"uri":"t.png"}],"textures":[{"source":0}],"materials":[{"alphaMode":"BLEND","emissiveFactor":[1,1,1],"emissiveTexture":{"index":0,"texCoord":1},
            "pbrMetallicRoughness":{"baseColorTexture":{"index":0,"extensions":{"KHR_texture_transform":{"scale":[2,3]}}}}}],
            "nodes":[{"mesh":0}],"meshes":[{"primitives":[{"material":0,"attributes":{"POSITION":0,"TEXCOORD_1":1}}]}]}"#;
        std::fs::write(&path, doc).unwrap();
        let f = crate::model::tests::wic();
        let there = load_mesh(&path, &|| true).expect("a host").unwrap();
        let here = crate::model::load(&f, &path).unwrap();
        assert_eq!((&there.vertices, &there.indices, &there.parts, &there.uv_ke), (&here.vertices, &here.indices, &here.parts, &here.uv_ke));
        let look = |m: &Mesh| {
            let m = &m.materials[0];
            (m.place_kd, m.place_ke, m.one_sided, m.blend, m.cutout, m.map_kd.as_ref().unwrap().pixels.clone())
        };
        assert_eq!(look(&there), look(&here));
        assert_eq!((there.uv_ke.len(), &there.materials[0].place_kd[..], look(&there).5), (3, &[2.0, 0.0, 0.0, 0.0, 3.0, 0.0][..], vec![7, 8, 9, 0]));

        // The still's floor is in the window's theme.
        let out = Output { space: Space::Srgb, generation: 0 };
        let mut floors = Vec::new();
        for theme in [crate::theme::ThemeId::Black, crate::theme::ThemeId::Light] {
            crate::theme::set_thread(Some(theme));
            let d = decode(&path, 0, 400, 300, false, &out).expect("a host").unwrap();
            assert!(d.frames[0].pixels == crate::model::render::still(&f, &path, 400, 300).unwrap().frames[0].pixels, "{theme:?}");
            floors.push(d.frames.into_iter().next().unwrap().pixels);
        }
        crate::theme::set_thread(None);
        assert!(floors[0] != floors[1]);

        // One nobody wants any more ends early, and its host is there for the next.
        let big = dir.join("big.stl");
        let mut b = vec![0u8; 84 + 50 * 3_000_000];
        b[80..84].copy_from_slice(&3_000_000u32.to_le_bytes());
        for (i, t) in b[84..].chunks_exact_mut(50).enumerate() {
            t[12..16].copy_from_slice(&(i as f32).to_le_bytes());
            t[28..32].copy_from_slice(&1f32.to_le_bytes());
            t[44..48].copy_from_slice(&1f32.to_le_bytes());
        }
        std::fs::write(&big, b).unwrap();
        let t = std::time::Instant::now();
        let whole = load_mesh(&big, &|| true).expect("a host").unwrap().triangles();
        let whole_time = t.elapsed();
        std::fs::File::options().append(true).open(&big).unwrap().write_all(&[0]).unwrap();
        let (t, asked) = (std::time::Instant::now(), std::cell::Cell::new(0));
        let e = load_mesh(&big, &|| asked.replace(asked.get() + 1) < 1).expect("a host").map(|m| m.triangles()).unwrap_err();
        println!("{whole} triangles in {whole_time:?}; given up after {:?}", t.elapsed());
        assert!(e == "no longer wanted" && t.elapsed() < whole_time);
        assert!(load_mesh(&path, &|| true).expect("a host").is_ok());
        std::fs::write(&big, b"").unwrap();
    }

    /// End to end through real hosts: `LOOKER_DECODE_HOST_EXE` (a built looker.exe), `LOOKER_DECODE` (a photo),
    /// `LOOKER_SCRATCH` (an empty folder), `LOOKER_CODECS` (for the subtitles). The full-size pictures and a mesh
    /// come back as Looker would read them, the subtitle session reads and renders as the shim does here, and a
    /// crash in each sets the file aside (the picture) or not (the subtitles, whose video plays on).
    #[test]
    #[ignore]
    fn runs_user_actions_and_subtitles_in_hosts() {
        // Before the first host starts: hosts read the test hooks from their environment.
        unsafe {
            std::env::set_var("LOOKER_TEST_CRASH", "crashme");
            std::env::set_var("LOOKER_TEST_CRASH_SUBS", "subcrash");
        }
        assert!(active(), "set LOOKER_DECODE_HOST_EXE");
        let photo = PathBuf::from(std::env::var("LOOKER_DECODE").expect("LOOKER_DECODE"));
        let scratch = PathBuf::from(std::env::var("LOOKER_SCRATCH").expect("LOOKER_SCRATCH"));
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let f: windows::Win32::Graphics::Imaging::IWICImagingFactory = unsafe {
            windows::Win32::System::Com::CoCreateInstance(&windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER)
        }
        .unwrap();

        // The full-size picture: the same pixels as decoding it here.
        let t = std::time::Instant::now();
        let remote = full_image(&photo, 0).expect("a host").expect("read");
        let ms = t.elapsed().as_millis();
        let here = crate::imaging::decode(&f, &photo, crate::imaging::MAX_EDGE, crate::imaging::MAX_EDGE, true).unwrap();
        assert_eq!((remote.width, remote.height), (here.width, here.height));
        assert!(remote.pixels == here.frames[0].pixels, "pixels differ");
        let (own, _icc) = full_image_own_space(&photo).expect("a host").expect("read");
        assert_eq!((own.width, own.height), (here.width, here.height));
        println!("full image {}x{} in {ms} ms through a host", remote.width, remote.height);

        // A mesh, with its material.
        std::fs::write(scratch.join("cube.mtl"), "newmtl red\nKd 0.8 0.1 0.1\n").unwrap();
        let mut obj = String::from("mtllib cube.mtl\nusemtl red\n");
        for v in [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0], [0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]] {
            obj += &format!("v {} {} {}\n", v[0], v[1], v[2]);
        }
        for q in [[1, 2, 3, 4], [5, 8, 7, 6], [1, 5, 6, 2], [2, 6, 7, 3], [3, 7, 8, 4], [5, 1, 4, 8]] {
            obj += &format!("f {} {} {} {}\n", q[0], q[1], q[2], q[3]);
        }
        let cube = scratch.join("cube.obj");
        std::fs::write(&cube, obj).unwrap();
        let m = load_mesh(&cube, &|| true).expect("a host").unwrap();
        let local = crate::model::load(&f, &cube).unwrap();
        assert_eq!(m.vertices, local.vertices);
        assert_eq!(m.indices, local.indices);
        assert_eq!((m.parts.len(), m.materials.len()), (local.parts.len(), local.materials.len()));
        assert_eq!(m.materials[m.parts[0].material].kd, local.materials[local.parts[0].material].kd);
        assert_eq!((m.min, m.max), (local.min, local.max));
        println!("mesh: {} triangles, {} materials", m.triangles(), m.materials.len());

        // A crash reading the picture: set aside, and Looker carries on.
        let bad = scratch.join("photo-crashme.jpg");
        std::fs::copy(&photo, &bad).unwrap();
        assert!(full_image(&bad, 0).expect("a host").is_none());
        assert!(crashed(&bad, crate::engine::stamp(&bad)).is_some());
        assert!(full_image(&photo, 0).expect("a host").is_some(), "hosts still work after a crash");

        // Subtitles: a text file read and an ASS moment rendered, as here.
        let srt = "1\n00:00:01,000 --> 00:00:02,500\nHello\n\n2\n00:00:03,000 --> 00:00:04,000\nWorld\n";
        let name = scratch.join("film.srt");
        let events = |s: &crate::imaging::video::Subs| {
            let mut out = Vec::new();
            while let Ok(crate::imaging::video::SubRead::Event(e)) = s.next() {
                out.push((e.start_us, e.end_us, e.text));
            }
            out
        };
        let (rs, ri) = crate::imaging::video::Subs::open_text(srt.as_bytes(), &name, 0.0).unwrap();
        assert!(matches!(rs, crate::imaging::video::Subs::Remote(_)));
        let (ls, li) = crate::imaging::video::LocalSubs::open_text(srt.as_bytes(), &name, 0.0).unwrap();
        assert_eq!(ri.codec(), li.codec());
        let local_events = {
            let mut out = Vec::new();
            while let Ok(crate::imaging::video::SubRead::Event(e)) = ls.next() {
                out.push((e.start_us, e.end_us, e.text));
            }
            out
        };
        let remote_events = events(&rs);
        assert_eq!(remote_events, local_events);
        assert_eq!(remote_events.len(), 2);
        println!("subtitles ({}): {:?}", ri.codec(), remote_events);
        let ass = "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV\nStyle: Default,Arial,28,&H00FFFFFF,&H00000000,0,0,1,2,0,2,10,10,20\n\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.00,0:00:05.00,Default,Rendered in a host\n";
        let (ra, _) = crate::imaging::video::Subs::open_text(ass.as_bytes(), &scratch.join("film.ass"), 0.0).unwrap();
        let (la, _) = crate::imaging::video::LocalSubs::open_text(ass.as_bytes(), &scratch.join("film.ass"), 0.0).unwrap();
        while let Ok(crate::imaging::video::SubRead::Event(_)) = ra.next() {}
        while let Ok(crate::imaging::video::SubRead::Event(_)) = la.next() {}
        let pic = |r: Result<crate::imaging::video::SubDraw, String>| match r.unwrap() {
            crate::imaging::video::SubDraw::Picture(i) => Some((i.x, i.y, i.w, i.h, i.bgra.len())),
            _ => None,
        };
        let rp = pic(ra.render(2_000_000, 1280, 720, 1280, 720, 1.0, false));
        let lp = pic(la.render(2_000_000, 1280, 720, 1280, 720, 1.0, false));
        assert!(rp.is_some() && rp == lp, "{rp:?} vs {lp:?}");
        println!("ASS picture {:?}", rp);

        // A crash opening subtitles: they fail, the file isn't set aside.
        let crashing = scratch.join("film-subcrash.srt");
        match crate::imaging::video::Subs::open_text(srt.as_bytes(), &crashing, 0.0) {
            Err(e) => assert!(is_crash(&e), "{e}"),
            Ok(_) => panic!("the crash hook didn't fire"),
        }
        assert!(crashed(&crashing, crate::engine::stamp(&crashing)).is_none());
    }

    /// An archive that takes longer than `HUNG` to read through isn't taken for a hung one: `LOOKER_DECODE_HOST_EXE`,
    /// `LOOKER_CODECS`, `LOOKER_ARCHIVE` (a .tar.bz2 of ~1 GB that doesn't compress).
    #[test]
    #[ignore]
    fn slow_archives_are_listed() {
        assert!(active(), "set LOOKER_DECODE_HOST_EXE");
        let p = PathBuf::from(std::env::var("LOOKER_ARCHIVE").expect("LOOKER_ARCHIVE"));
        let t = std::time::Instant::now();
        let l = list_archive(&p);
        println!("{:?} in {:.1} s", l.as_ref().map(|l| l.entries.len()), t.elapsed().as_secs_f64());
        assert_eq!(l.unwrap().entries.len(), 2);
    }
}
