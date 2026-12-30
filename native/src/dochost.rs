//! PDFs, Word documents and presentations open in a decode host (2026-12-29): the pages after the first, and printing, used
//! to read the file in Looker itself.
//!
//! The page thread (pages.rs) and printing (print.rs) open one through `Document`. With decode hosts in use that is a
//! session in a media host (decodehost.rs's `Session`): the document is read there once and stays open, and
//! each page comes back as pixels in a shared section, or, for printing, as its drawing (imaging/drawing.rs) to be made
//! again on the print device. A page that uses something the drawing can't carry prints as a picture. A crash or hang sets
//! the file aside like any other decode's. When no host can be had the document opens in Looker.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, ID2D1DeviceContext};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_numerics::Matrix3x2;

use crate::decodehost::{Session, wire};
use crate::imaging::PagedDoc;
use crate::imaging::drawing::{self, Recorder};
use crate::mediahost::CLOSE;

pub const SESSION_DOCUMENT: u8 = 24;

const RENDER: u8 = 1;
const DRAWING: u8 = 2;
/// Looker has copied the last answer: its section can go.
const TAKEN: u8 = 3;
/// Draw something, so the next page doesn't wait for the renderer to start (a PDF's first page in a new process takes
/// ~190 ms, the ones after it ~10).
const WARM: u8 = 4;

/// What a page printed as a picture is drawn at.
const PICTURE_DPI: f64 = 300.0;
/// `DRAWING`, but as a picture of the page.
const PICTURE: u8 = 5;

const GARBLED: &str = "the decode host's answer was garbled";

pub struct Document {
    sizes: Vec<(f32, f32)>,
    at: At,
    fonts: drawing::Fonts,
}

enum At {
    Here(PagedDoc),
    Host(Session),
}

/// A document in a session of its own with its renderer going, made on another thread than the one that uses it.
pub struct Ready {
    session: Session,
    sizes: Vec<(f32, f32)>,
}

impl Ready {
    /// None: it couldn't be, or no host can be had.
    pub fn open(path: &Path) -> Option<Ready> {
        let (mut session, answer) = Session::open(SESSION_DOCUMENT, path, &|_| {}).ok()?;
        let mut r = wire::R(&answer);
        r.status()?.ok()?;
        let sizes = read_sizes(&mut r)?;
        session.call(&[WARM]).ok()?;
        Some(Ready { session, sizes })
    }
}

impl From<Ready> for Document {
    fn from(r: Ready) -> Document {
        Document { sizes: r.sizes, at: At::Host(r.session), fonts: Default::default() }
    }
}

impl Document {
    /// Whether the file is one that opens here.
    pub fn is(path: &Path) -> bool {
        PagedDoc::is(path)
    }

    pub fn open(path: &Path) -> Result<Document, String> {
        let (s, answer) = match Session::open(SESSION_DOCUMENT, path, &|_| {}) {
            Ok(x) => x,
            Err(Some(e)) => return Err(e),
            Err(None) => return PagedDoc::open(path).map(|d| Document { sizes: d.page_sizes(), at: At::Here(d), fonts: Default::default() }),
        };
        let mut r = wire::R(&answer);
        r.status().ok_or(GARBLED)??;
        let sizes = read_sizes(&mut r).ok_or(GARBLED)?;
        Ok(Document { sizes, at: At::Host(s), fonts: Default::default() })
    }

    /// Every page's size in 96-dpi pixels.
    pub fn page_sizes(&self) -> &[(f32, f32)] {
        &self.sizes
    }

    /// Page `index` at exactly `w × h`, premultiplied BGRA.
    pub fn render(&mut self, f: &IWICImagingFactory, index: usize, w: u32, h: u32) -> Result<Vec<u8>, String> {
        match &mut self.at {
            At::Here(d) => d.render(f, index, w, h),
            At::Host(s) => {
                let mut c = wire::W::default();
                c.u8(RENDER);
                c.u32(index as u32);
                c.u32(w);
                c.u32(h);
                let px = ask(s, &c.0)?;
                if px.len() == w as usize * h as usize * 4 { Ok(px) } else { Err(GARBLED.into()) }
            }
        }
    }

    /// Page `index` drawn into `dc` under `base`, as vectors.
    pub fn draw_page(&mut self, dc: &ID2D1DeviceContext, f: &IWICImagingFactory, index: usize, base: &Matrix3x2) -> Result<(), String> {
        match &mut self.at {
            At::Here(d) => d.draw_page(dc, f, index, base),
            At::Host(s) => {
                let mut call = |kind: u8| {
                    let mut c = wire::W::default();
                    c.u8(kind);
                    c.u32(index as u32);
                    for v in [base.M11, base.M12, base.M21, base.M22, base.M31, base.M32] {
                        c.f32(v);
                    }
                    ask(s, &c.0)
                };
                let Err(e) = drawing::replay(dc, &call(DRAWING)?, &mut self.fonts) else { return Ok(()) };
                // Something on it can't be made again on this device: a picture of the page, over what was drawn of it.
                crate::trace::mark(format!("page {} goes as a picture after all: {e}", index + 1));
                drawing::replay(dc, &call(PICTURE)?, &mut self.fonts)
            }
        }
    }
}

/// A call answered with bytes in a shared section.
fn ask(s: &mut Session, call: &[u8]) -> Result<Vec<u8>, String> {
    let answer = s.call(call)?;
    let mut r = wire::R(&answer);
    r.status().ok_or(GARBLED)??;
    let (Some(len), Some(handle)) = (r.u64(), r.u64()) else { return Err(GARBLED.into()) };
    let bytes = s.child().and_then(|c| crate::decodehost::unshare_pub(c, handle, len as usize)).ok_or(GARBLED)?;
    s.call(&[TAKEN])?;
    Ok(bytes)
}

fn read_sizes(r: &mut wire::R) -> Option<Vec<(f32, f32)>> {
    let n = r.u32()? as usize;
    (0..n).map(|_| Some((r.f32()?, r.f32()?))).collect()
}

// --- The host's side --------------------------------------------------------------------------------------------

/// Test hook: a document whose file name contains `LOOKER_TEST_CRASH_PAGES`'s text opens and shows its first page, and
/// crashes its session when another page is asked for.
fn crashes(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    std::env::var("LOOKER_TEST_CRASH_PAGES").is_ok_and(|v| !v.is_empty() && name.contains(&v.to_lowercase()))
}

/// One page of a document, opened for it (decodehost's `PDF_PAGE`).
pub fn one_page(path: &Path, index: usize, w: u32, h: u32) -> Result<Vec<u8>, String> {
    if crashes(path) {
        unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
    }
    let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.message().to_string())?;
    PagedDoc::open(path)?.render(&f, index, w, h)
}

/// A page as a picture of it, as sharp as printing needs.
fn as_picture(r: &Recorder, doc: &PagedDoc, f: &IWICImagingFactory, index: usize, base: &Matrix3x2) -> Result<Vec<u8>, String> {
    let size = *doc.page_sizes().get(index).ok_or("no such page")?;
    let scale = (PICTURE_DPI / 96.0).min(crate::imaging::VECTOR_MAX_EDGE as f64 / size.0.max(size.1) as f64);
    let (w, h) = crate::imaging::pdf::page_pixels(size, scale);
    let px = doc.render(f, index, w, h)?;
    r.record(|dc| unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, ..Default::default() };
        let picture = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr() as _), w * 4, &props).map_err(|e| e.message().to_string())?;
        dc.SetTransform(base);
        dc.DrawBitmap(&picture, Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: size.0, bottom: size.1 }), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        Ok(())
    })
}

/// A document's session in a host: opens it, then answers `RENDER` and `DRAWING` until `CLOSE`.
pub fn serve(r: &mut wire::R, input: &mut impl std::io::Read) {
    let send = |w: wire::W| {
        let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
    };
    let path = r.path().unwrap_or_default();
    let crash = crashes(&path);
    let opened = PagedDoc::open(&path).and_then(|d| {
        let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.message().to_string())?;
        Ok((d, f))
    });
    let mut w = wire::answer();
    match &opened {
        Ok((d, _)) => {
            w.u8(0);
            let sizes = d.page_sizes();
            w.u32(sizes.len() as u32);
            for (a, b) in sizes {
                w.f32(a);
                w.f32(b);
            }
        }
        Err(e) => {
            w.u8(1);
            w.str(e);
        }
    }
    send(w);
    let mut recorder: Option<Recorder> = None;
    let mut section: Option<HANDLE> = None;
    let close = |section: &mut Option<HANDLE>| {
        if let Some(h) = section.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    };
    while let Some(frame) = wire::read_frame(input) {
        close(&mut section);
        let mut c = wire::R(&frame);
        let kind = c.u8();
        if kind == Some(CLOSE) {
            break;
        }
        let Ok((doc, f)) = &opened else { break };
        if crash && !matches!(kind, Some(TAKEN | WARM)) {
            unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
        }
        let made = match kind {
            Some(RENDER) => {
                let (Some(i), Some(pw), Some(ph)) = (c.u32(), c.u32(), c.u32()) else { break };
                doc.render(f, i as usize, pw, ph)
            }
            Some(way @ (DRAWING | PICTURE)) => {
                let (Some(i), Some(m)) = (c.u32(), (0..6).map(|_| c.f32()).collect::<Option<Vec<f32>>>()) else { break };
                let base = Matrix3x2 { M11: m[0], M12: m[1], M21: m[2], M22: m[3], M31: m[4], M32: m[5] };
                if recorder.is_none() {
                    recorder = Recorder::new().map_err(|e| crate::trace::mark(format!("no device to record pages on: {e}"))).ok();
                }
                match &recorder {
                    Some(r) if way == PICTURE => as_picture(r, doc, f, i as usize, &base),
                    Some(r) => r.record(|dc| doc.draw_page(dc, f, i as usize, &base)).or_else(|e| {
                        crate::trace::mark(format!("page {} goes as a picture: {e}", i + 1));
                        as_picture(r, doc, f, i as usize, &base)
                    }),
                    None => Err("no device to record the page on".into()),
                }
            }
            Some(WARM) => {
                // The first page, small: it has been drawn before, so it's no page that could fail early.
                let _ = doc.render(f, 0, 64, 64);
                let mut w = wire::answer();
                w.u8(0);
                send(w);
                continue;
            }
            Some(TAKEN) => {
                let mut w = wire::answer();
                w.u8(0);
                send(w);
                continue;
            }
            _ => break,
        };
        let mut w = wire::answer();
        match made {
            Ok(bytes) => {
                w.u8(0);
                w.u64(bytes.len() as u64);
                section = crate::decodehost::share_pub(&[&bytes]);
                w.u64(section.map_or(0, |h| h.0 as u64));
            }
            Err(e) => {
                w.u8(1);
                w.str(&e);
            }
        }
        send(w);
    }
    close(&mut section);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::Imaging::{GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad};
    use windows::core::Interface;

    fn wic() -> IWICImagingFactory {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    /// `draw` on a software device, as the preview and the print job draw: its pixels.
    fn drawn(w: u32, h: u32, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>) -> Vec<u8> {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Multithread};
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).unwrap();
            let d3d = d3d.unwrap();
            let _ = d3d.GetImmediateContext().unwrap().cast::<ID3D11Multithread>().unwrap().SetMultithreadProtected(true);
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).unwrap();
            let dxgi: windows::Win32::Graphics::Dxgi::IDXGIDevice = d3d.cast().unwrap();
            let dc = factory.CreateDevice(&dxgi).unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap();
            let bitmap = |options| {
                let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() };
                dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).unwrap()
            };
            let (target, read) = (bitmap(D2D1_BITMAP_OPTIONS_TARGET), bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW));
            // Into a list first, as a print job is.
            let list = dc.CreateCommandList().unwrap();
            dc.SetTarget(&list);
            dc.BeginDraw();
            draw(&dc).unwrap();
            dc.EndDraw(None, None).unwrap();
            list.Close().unwrap();
            dc.SetTarget(&target);
            dc.BeginDraw();
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));
            dc.DrawImage(&list, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.EndDraw(None, None).unwrap();
            read.CopyFromBitmap(None, &target, None).unwrap();
            let map = read.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let px = (0..h as usize).flat_map(|y| std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), w as usize * 4)).copied().collect();
            read.Unmap().unwrap();
            px
        }
    }

    /// A one-page PDF with a black square, 72 points a side, an inch from the left and the bottom.
    fn a_pdf() -> Vec<u8> {
        let mut b = b"%PDF-1.4\n".to_vec();
        let mut at = Vec::new();
        for (i, o) in ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>", "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 216] /Contents 4 0 R /Resources << >> >>", "<< /Length 21 >>\nstream\n0 g 72 72 72 72 re f \nendstream"].iter().enumerate() {
            at.push(b.len());
            b.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let table = b.len();
        b.extend(b"xref\n0 5\n0000000000 65535 f \n");
        for a in at {
            b.extend(format!("{a:010} 00000 n \n").bytes());
        }
        b.extend(format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n").bytes());
        b
    }

    /// A page the drawing can't carry prints as a picture, in the same place.
    #[test]
    fn a_page_goes_as_a_picture_or_as_it_is_drawn() {
        let f = wic();
        let path = std::env::temp_dir().join(format!("looker-picture-page-{}.pdf", std::process::id()));
        std::fs::write(&path, a_pdf()).unwrap();
        let doc = PagedDoc::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.page_sizes(), [(384.0, 288.0)]);
        let base = Matrix3x2 { M11: 0.5, M12: 0.0, M21: 0.0, M22: 0.5, M31: 20.0, M32: 10.0 };
        let r = Recorder::new().unwrap();
        for bytes in [r.record(|dc| doc.draw_page(dc, &f, 0, &base)).unwrap(), as_picture(&r, &doc, &f, 0, &base).unwrap()] {
            let px = drawn(240, 180, |dc| drawing::replay(dc, &bytes, &mut Default::default()));
            let dark = |x: usize, y: usize| px[(y * 240 + x) * 4] < 40;
            // The square is 96 pixels a side at (96, 96): halved, and moved by (20, 10).
            assert!(dark(70, 60) && dark(114, 104), "inside");
            assert!(!dark(66, 60) && !dark(118, 104) && !dark(70, 56) && !dark(114, 108), "outside");
        }
    }

    /// Documents in a host give what they give here, as pixels and as the drawing printing makes again; one that crashes
    /// its host is set aside: `LOOKER_DECODE_HOST_EXE=<looker.exe> LOOKER_DOCX=<a.docx>|<b.pdf> LOOKER_SCRATCH=<dir>
    /// cargo test -- --ignored --nocapture documents_open_in_a_host`.
    #[test]
    #[ignore]
    fn documents_open_in_a_host() {
        let f = wic();
        let files = std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX");
        for file in files.split('|').map(Path::new) {
            let t = std::time::Instant::now();
            let here = PagedDoc::open(file).unwrap();
            let read_here = t.elapsed();
            let t = std::time::Instant::now();
            let mut there = Document::open(file).unwrap();
            println!("{}: {} pages, read here in {read_here:?}, in a host in {:?}", file.display(), there.page_sizes().len(), t.elapsed());
            assert!(matches!(there.at, At::Host(_)), "it opened in a host");
            assert_eq!(here.page_sizes(), there.page_sizes());
            let (mut slowest, mut slowest_drawing, mut most) = (std::time::Duration::ZERO, std::time::Duration::ZERO, 0);
            for (i, s) in here.page_sizes().iter().enumerate().take(15) {
                let (w, h) = (s.0 as u32, s.1 as u32);
                let t = std::time::Instant::now();
                let px = there.render(&f, i, w, h).unwrap();
                slowest = slowest.max(t.elapsed());
                let mine = here.render(&f, i, w, h).unwrap();
                let (n, by) = px.iter().zip(&mine).fold((0, 0), |(n, by), (a, b)| (n + (a != b) as usize, by.max(a.abs_diff(*b))));
                // (Windows has now and then smoothed a letter's edge differently the first time it's drawn, in either process.)
                assert!(by <= 60, "page {}: {n} values differ, by {by} at most", i + 1);
                if n > 0 {
                    println!("  page {}: {n} values differ, by {by} at most", i + 1);
                    if let Ok(dir) = std::env::var("LOOKER_SCRATCH") {
                        for (name, px) in [("here", &mine), ("host", &px)] {
                            crate::imaging::wic::save_png(&f, &Path::new(&dir).join(format!("{name}.png")), w, h, px).unwrap();
                        }
                    }
                }
                // As printed: fitted to the paper, and turned.
                for base in [Matrix3x2 { M11: 0.9, M12: 0.0, M21: 0.0, M22: 0.9, M31: 12.0, M32: 20.0 }, Matrix3x2 { M11: 0.0, M12: 0.8, M21: -0.8, M22: 0.0, M31: w as f32, M32: 0.0 }] {
                    let a = drawn(w, h, |dc| here.draw_page(dc, &f, i, &base));
                    let mut took = std::time::Duration::ZERO;
                    let b = drawn(w, h, |dc| {
                        let t = std::time::Instant::now();
                        let done = there.draw_page(dc, &f, i, &base);
                        took = t.elapsed();
                        done
                    });
                    slowest_drawing = slowest_drawing.max(took);
                    let off = a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > 40).count();
                    if off > 0 {
                        println!("  page {}: the drawing differs in {off} values", i + 1);
                        if let Ok(dir) = std::env::var("LOOKER_SCRATCH") {
                            let name = file.file_stem().unwrap().to_string_lossy().into_owned();
                            for (which, px) in [("here", &a), ("host", &b)] {
                                crate::imaging::wic::save_png(&f, &Path::new(&dir).join(format!("{name}-{}-{which}.png", i + 1)), w, h, px).unwrap();
                            }
                        }
                    }
                    most = most.max(off);
                }
            }
            println!("  slowest page {slowest:?}, drawing {slowest_drawing:?}; the drawing differs in {most} values at most");
            assert!(most < 400, "the drawing made again is the same");
        }
        // Another process's crash is only that file's.
        let first = Path::new(files.split('|').next().unwrap());
        let bad = std::path::PathBuf::from(std::env::var("LOOKER_SCRATCH").expect("LOOKER_SCRATCH")).join(format!("crashpages.{}", first.extension().unwrap().to_string_lossy()));
        std::fs::copy(first, &bad).unwrap();
        // SAFETY: a single test thread, before the next host starts.
        unsafe { std::env::set_var("LOOKER_TEST_CRASH_PAGES", "crashpages") };
        let mut held: Vec<Document> = Vec::new();
        // (Hosts already running don't have the variable: hold those, so a new one starts.)
        let mut crashed = None;
        for _ in 0..4 {
            let mut d = Document::open(&bad).unwrap();
            match d.render(&f, 0, 200, 260) {
                Err(e) => {
                    crashed = Some((e, d.draw_page(&dc_for(&f), &f, 0, &Matrix3x2::identity())));
                    break;
                }
                Ok(_) => held.push(d),
            }
        }
        let (why, after) = crashed.expect("the host crashed");
        assert_eq!(why, crate::decodehost::CRASHED);
        assert!(after.is_err());
        assert!(matches!(Document::open(&bad), Err(e) if e == crate::decodehost::CRASHED), "it's set aside");
        drop(held);
        assert!(Document::open(first).is_ok(), "others still open");
    }

    /// A page from the host that drew the PDF's first is the page a session gives, and there's none before that:
    /// `LOOKER_DECODE_HOST_EXE=<looker.exe> LOOKER_DOCX=<a.pdf>|<b.pdf> cargo test -- --ignored --nocapture a_page_from_the_first_pages_host`.
    #[test]
    #[ignore]
    fn a_page_from_the_first_pages_host() {
        use crate::decodehost::{decode, pdf_page};
        let f = wic();
        let files = std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX");
        let out = crate::colour::Output { space: crate::colour::Space::Srgb, generation: 0 };
        for (n, file) in files.split('|').map(Path::new).enumerate() {
            assert!(n > 0 || pdf_page(file, 1, 600, 800).is_none(), "no host has drawn a PDF yet");
            decode(file, crate::engine::stamp(file), 1000, 1000, false, &out).expect("a host").unwrap();
            let mut session = Document::open(file).unwrap();
            assert!(matches!(session.at, At::Host(_)));
            for page in 1..session.page_sizes().len().min(6) {
                let t = std::time::Instant::now();
                let px = pdf_page(file, page, 600, 800).expect("the first page's host is free").unwrap();
                println!("{} page {}: {:.1?}", file.display(), page + 1, t.elapsed());
                let theirs = session.render(&f, page, 600, 800).unwrap();
                assert!(px.iter().zip(&theirs).all(|(a, b)| a.abs_diff(*b) <= 60), "page {}", page + 1);
            }
            assert!(pdf_page(file, 9999, 600, 800).unwrap().is_err(), "a page it doesn't have");
        }
    }

    /// How long page 2 takes in a host that has just started, as it is and once warmed:
    /// `LOOKER_DECODE_HOST_EXE=<looker.exe> LOOKER_DOCX=<a.pdf>|<b.docx> cargo test -- --ignored --nocapture page_two_in_a_new_host`.
    #[test]
    #[ignore]
    fn page_two_in_a_new_host() {
        let f = wic();
        let files = std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX");
        // (Each held to the end, so the next starts a host of its own: there can be 32.)
        let mut held = Vec::new();
        for file in files.split('|').map(Path::new) {
            for warm in [false, true] {
                let mut times = Vec::new();
                for _ in 0..5 {
                    let t = std::time::Instant::now();
                    let mut d = if warm { Ready::open(file).unwrap().into() } else { Document::open(file).unwrap() };
                    let ready = t.elapsed();
                    let s = d.page_sizes()[1];
                    let t = std::time::Instant::now();
                    d.render(&f, 1, (s.0 * 1.5) as u32, (s.1 * 1.5) as u32).unwrap();
                    times.push((t.elapsed(), ready));
                    held.push(d);
                }
                times.sort();
                assert!(held.iter().all(|d| matches!(d.at, At::Host(_))), "in hosts");
                let (m, min) = (times[times.len() / 2], times[0]);
                println!("{} warm {warm}: page 2 in {:.1?} (at least {:.1?}); ready in {:.1?}", file.file_name().unwrap().to_string_lossy(), m.0, min.0, m.1);
            }
        }
    }

    fn dc_for(f: &IWICImagingFactory) -> ID2D1DeviceContext {
        unsafe {
            let bmp = f.CreateBitmap(8, 8, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
            let props = D2D1_RENDER_TARGET_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, ..Default::default() };
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            factory.CreateWicBitmapRenderTarget(&bmp, &props).unwrap().cast().unwrap()
        }
    }
}
