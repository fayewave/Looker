//! Word documents and presentations open in a decode host (2026-12-29): the pages after the first, and printing, used to
//! read the file in Looker itself.
//!
//! The page thread (pages.rs) and printing (print.rs) open one through `Document`. With decode hosts in use that is a
//! session in a media host (decodehost.rs's `Session`): the document is read and laid out there once and stays open, and
//! each page comes back as pixels in a shared section, or, for printing, as its drawing (imaging/drawing.rs) to be made
//! again on the print device. A crash or hang sets the file aside like any other decode's. When no host can be had the
//! document opens in Looker.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_numerics::Matrix3x2;

use crate::decodehost::{Session, wire};
use crate::imaging::OfficeDoc;
use crate::imaging::drawing::{self, Recorder};
use crate::mediahost::CLOSE;

pub const SESSION_OFFICE: u8 = 24;

const RENDER: u8 = 1;
const DRAWING: u8 = 2;
/// Looker has copied the last answer: its section can go.
const TAKEN: u8 = 3;

const GARBLED: &str = "the decode host's answer was garbled";

pub struct Document {
    sizes: Vec<(f32, f32)>,
    at: At,
}

enum At {
    Here(OfficeDoc),
    Host(Session),
}

impl Document {
    /// The file as a Word document or a presentation (None: it's neither).
    pub fn open(path: &Path) -> Option<Result<Document, String>> {
        if !OfficeDoc::is(path) {
            return None;
        }
        let (s, answer) = match Session::open(SESSION_OFFICE, path, &|_| {}) {
            Ok(x) => x,
            Err(Some(e)) => return Some(Err(e)),
            Err(None) => return OfficeDoc::open(path).map(|d| d.map(|d| Document { sizes: d.page_sizes(), at: At::Here(d) })),
        };
        let mut r = wire::R(&answer);
        Some(match r.status() {
            Some(Ok(())) => read_sizes(&mut r).map(|sizes| Document { sizes, at: At::Host(s) }).ok_or_else(|| GARBLED.to_string()),
            Some(Err(e)) => Err(e),
            None => Err(GARBLED.into()),
        })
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
                let mut c = wire::W::default();
                c.u8(DRAWING);
                c.u32(index as u32);
                for v in [base.M11, base.M12, base.M21, base.M22, base.M31, base.M32] {
                    c.f32(v);
                }
                drawing::replay(dc, &ask(s, &c.0)?)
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

/// A document's session in a host: opens it, then answers `RENDER` and `DRAWING` until `CLOSE`.
pub fn serve(r: &mut wire::R, input: &mut impl std::io::Read) {
    let send = |w: wire::W| {
        let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
    };
    let path = r.path().unwrap_or_default();
    let crash = crashes(&path);
    let opened = OfficeDoc::open(&path).unwrap_or_else(|| Err("not a document".into())).and_then(|d| {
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
        if crash && kind != Some(TAKEN) {
            unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
        }
        let made = match kind {
            Some(RENDER) => {
                let (Some(i), Some(pw), Some(ph)) = (c.u32(), c.u32(), c.u32()) else { break };
                doc.render(f, i as usize, pw, ph)
            }
            Some(DRAWING) => {
                let (Some(i), Some(m)) = (c.u32(), (0..6).map(|_| c.f32()).collect::<Option<Vec<f32>>>()) else { break };
                let base = Matrix3x2 { M11: m[0], M12: m[1], M21: m[2], M22: m[3], M31: m[4], M32: m[5] };
                if recorder.is_none() {
                    recorder = Recorder::new().map_err(|e| crate::trace::mark(format!("no device to record pages on: {e}"))).ok();
                }
                match &recorder {
                    Some(r) => r.record(|dc| doc.draw_page(dc, f, i as usize, &base)),
                    None => Err("no device to record the page on".into()),
                }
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
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::{GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad};
    use windows::core::Interface;

    fn wic() -> IWICImagingFactory {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    fn drawn(f: &IWICImagingFactory, w: u32, h: u32, draw: impl FnOnce(&ID2D1DeviceContext) -> Result<(), String>) -> Vec<u8> {
        unsafe {
            let bmp = f.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let dc: ID2D1DeviceContext = factory.CreateWicBitmapRenderTarget(&bmp, &props).unwrap().cast().unwrap();
            dc.BeginDraw();
            draw(&dc).unwrap();
            dc.EndDraw(None, None).unwrap();
            let mut px = vec![0u8; (w * h * 4) as usize];
            bmp.CopyPixels(std::ptr::null(), w * 4, &mut px).unwrap();
            px
        }
    }

    /// Documents in a host give what they give here, as pixels and as the drawing printing makes again; one that crashes
    /// its host is set aside: `LOOKER_DECODE_HOST_EXE=<looker.exe> LOOKER_DOCX=<a.docx>|<b.pptx> LOOKER_SCRATCH=<dir>
    /// cargo test -- --ignored --nocapture documents_open_in_a_host`.
    #[test]
    #[ignore]
    fn documents_open_in_a_host() {
        let f = wic();
        let files = std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX");
        for file in files.split('|').map(Path::new) {
            let t = std::time::Instant::now();
            let here = OfficeDoc::open(file).unwrap().unwrap();
            let read_here = t.elapsed();
            let t = std::time::Instant::now();
            let mut there = Document::open(file).unwrap().unwrap();
            println!("{}: {} pages, read here in {read_here:?}, in a host in {:?}", file.display(), there.page_sizes().len(), t.elapsed());
            assert!(matches!(there.at, At::Host(_)), "it opened in a host");
            assert_eq!(here.page_sizes(), there.page_sizes());
            let (mut slowest, mut most) = (std::time::Duration::ZERO, 0);
            for (i, s) in here.page_sizes().iter().enumerate().take(12) {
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
                    let a = drawn(&f, w, h, |dc| here.draw_page(dc, &f, i, &base));
                    let b = drawn(&f, w, h, |dc| there.draw_page(dc, &f, i, &base));
                    most = most.max(a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > 40).count());
                }
            }
            println!("  slowest page {slowest:?}; the drawing differs in {most} values at most");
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
            let mut d = Document::open(&bad).unwrap().unwrap();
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
        assert!(matches!(Document::open(&bad), Some(Err(e)) if e == crate::decodehost::CRASHED), "it's set aside");
        drop(held);
        assert!(Document::open(first).unwrap().is_ok(), "others still open");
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
