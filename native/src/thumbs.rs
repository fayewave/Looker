//! Thumbnails for the strip (port of `ThumbnailLoader`): the Windows shell's thumbnail cache first (a cached
//! hit is a millisecond, and it covers RAW/HEIC and anything with a shell provider), then the shell's full
//! extraction, then Looker's own decoder for what the shell can't do (JPEG XL, PSD, TGA, DDS, …). SVG, PDF,
//! MTL and OBJ skip the shell: our renderer is deterministic, and the shell's depends on whichever app is installed.
//! Online-only cloud files never fall back to our decoder, which would download them.
//!
//! A few STA workers (shell thumbnail providers expect an apartment) pull from a queue the strip keeps
//! trimmed to the cells on screen, so flinging past a thousand files never queues a thousand extractions.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_INCACHEONLY, SIIGBF_THUMBNAILONLY};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::HSTRING;

use crate::decode::{LARGE_THUMB_BUSY, LargeTurn};
use crate::format::{self, Format};

pub const WM_THUMBS: u32 = WM_APP + 6;
const WORKERS: usize = 3;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Job {
    pub path: PathBuf,
    pub stamp: u64,
    /// Longest edge wanted, device pixels.
    pub size: u32,
    pub cloud: bool,
}

pub struct Done {
    pub job: Job,
    /// Premultiplied BGRA, or None when nothing could make one.
    pub image: Option<(u32, u32, Vec<u8>)>,
}

pub struct Pool {
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    results: Mutex<Vec<Done>>,
    hwnd: AtomicIsize,
    /// Its window closed: the workers end.
    stopped: AtomicBool,
}

impl Pool {
    pub fn start(hwnd: HWND) -> Arc<Pool> {
        let pool = Arc::new(Pool {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            results: Mutex::new(Vec::new()),
            hwnd: AtomicIsize::new(hwnd.0 as isize),
            stopped: AtomicBool::new(false),
        });
        for i in 0..WORKERS {
            let p = pool.clone();
            std::thread::Builder::new().name(format!("thumb{i}")).spawn(move || p.worker()).ok();
        }
        pool
    }

    /// Its window is gone: queued jobs are dropped and the workers end.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.hwnd.store(0, Ordering::Release);
        self.queue.lock().unwrap().clear();
        self.wake.notify_all();
    }

    pub fn submit(&self, job: Job) {
        self.queue.lock().unwrap().push_back(job);
        self.wake.notify_one();
    }

    /// Drops queued jobs `rank` gives no rank (cells that scrolled away) and returns them; the rest are put in
    /// rank order, lowest first (what the user looks at, then outwards from the middle of the screen: it was the
    /// order they were first drawn in, top first).
    pub fn retain_ranked(&self, rank: impl Fn(&Job) -> Option<usize>) -> Vec<Job> {
        let mut dropped = Vec::new();
        let mut q = self.queue.lock().unwrap();
        let mut kept: Vec<(usize, Job)> = Vec::with_capacity(q.len());
        for j in q.drain(..) {
            match rank(&j) {
                Some(r) => kept.push((r, j)),
                None => dropped.push(j),
            }
        }
        kept.sort_by_key(|k| k.0);
        q.extend(kept.into_iter().map(|k| k.1));
        dropped
    }

    pub fn take_results(&self) -> Vec<Done> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }

    fn worker(&self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let wic: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok() };
        loop {
            let job = {
                let mut q = self.queue.lock().unwrap();
                loop {
                    if self.stopped.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(j) = q.pop_front() {
                        break j;
                    }
                    q = self.wake.wait(q).unwrap();
                }
            };
            // Large files one at a time (`engine::large`): this one goes to the back while another is being read.
            let turn = if crate::engine::large_file(&job.path) {
                let Some(t) = LargeTurn::take(&LARGE_THUMB_BUSY) else {
                    self.queue.lock().unwrap().push_back(job);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    continue;
                };
                Some(t)
            } else {
                None
            };
            // In a decode host (decodehost.rs) unless none can be had.
            let image = crate::decodehost::thumb(&job).unwrap_or_else(|| load(wic.as_ref(), &job));
            drop(turn);
            self.results.lock().unwrap().push(Done { job, image });
            let h = self.hwnd.load(Ordering::Acquire);
            unsafe {
                let _ = PostMessageW(Some(HWND(h as _)), WM_THUMBS, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub(crate) fn load(wic: Option<&IWICImagingFactory>, job: &Job) -> Option<(u32, u32, Vec<u8>)> {
    let ours = || -> Option<(u32, u32, Vec<u8>)> {
        let d = crate::imaging::decode(wic?, &job.path, job.size, job.size, true).ok()?;
        Some((d.width, d.height, d.frames.into_iter().next()?.pixels))
    };
    // An online-only file goes by its name: reading its first bytes would download it.
    let format = if job.cloud { format::of_path(&job.path) } else { format::sniff_file(&job.path) };
    if !job.cloud && matches!(format, Format::Svg | Format::Pdf | Format::Docx | Format::Slides | Format::Sheet | Format::Text | Format::Mtl | Format::Model) {
        return ours();
    }
    // The cache answers with the nearest size it holds *below* the one asked for (96 x 64 for 256: the big icon
    // views drew it blown up), so a cached one that falls short is made again at the size wanted
    // (Windows then caches that); the small one only if that fails.
    let cached = shell(&job.path, job.size, true);
    let enough = cached.as_ref().is_some_and(|t| t.0.max(t.1) >= job.size);
    let found = if enough { cached } else { shell(&job.path, job.size, false).or(cached) };
    if let Some(t) = found {
        // The shell's cache sometimes holds a transparent picture flattened onto black (an entry made from
        // a cloud provider's thumbnail, say): an opaque thumbnail of a file that says it has transparency is
        // decoded again here.
        if !job.cloud && opaque(&t.2) && matches!(format, Format::Png | Format::Gif | Format::Webp) && may_be_transparent(&job.path) {
            if let Some(o) = ours() {
                return Some(o);
            }
        }
        return Some(t);
    }
    if job.cloud { None } else { ours() }
}

/// The shell's thumbnail, fitted inside `size` × `size` and never cropped. `cached`: only if it is already in
/// the thumbnail cache. Fails rather than handing back the file-type icon.
fn shell(path: &Path, size: u32, cached: bool) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let flags = SIIGBF(SIIGBF_THUMBNAILONLY.0 | if cached { SIIGBF_INCACHEONLY.0 } else { 0 });
        let hbmp = factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, flags).ok()?;
        let px = hbitmap_pixels(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        px
    }
}

/// An HBITMAP's pixels as top-down 32-bit BGRA.
unsafe fn hbitmap_pixels(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbmp.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbmp, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return None;
        }
        fix_alpha(&mut px);
        Some((w as u32, h as u32, px))
    }
}

/// Shell bitmaps carry premultiplied alpha, except that some providers leave alpha 0 on every pixel of an
/// opaque image (a fully transparent thumbnail is never meant): that is made opaque. Colour is clamped to
/// alpha so a sloppy provider can't produce invalid premultiplied pixels.
pub fn fix_alpha(px: &mut [u8]) {
    if px.chunks_exact(4).all(|p| p[3] == 0) {
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        return;
    }
    for p in px.chunks_exact_mut(4) {
        let a = p[3];
        p[0] = p[0].min(a);
        p[1] = p[1].min(a);
        p[2] = p[2].min(a);
    }
}

fn opaque(px: &[u8]) -> bool {
    px.chunks_exact(4).all(|p| p[3] == 255)
}

/// Whether a PNG, GIF or WebP file's header says it can have transparent pixels: a PNG with an alpha channel
/// or a tRNS chunk, a GIF whose first frame has a transparent colour, a WebP with its alpha flag set.
fn may_be_transparent(path: &Path) -> bool {
    use std::io::Read;
    let mut buf = vec![0u8; 64 * 1024];
    let n = std::fs::File::open(path).and_then(|f| f.take(buf.len() as u64).read(&mut buf)).unwrap_or(0);
    header_has_alpha(&buf[..n])
}

fn header_has_alpha(h: &[u8]) -> bool {
    if h.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        // IHDR's colour type: 4 grey + alpha, 6 RGBA. Else a tRNS chunk before the first IDAT.
        if h.len() > 25 && matches!(h[25], 4 | 6) {
            return true;
        }
        let mut at = 8;
        while at + 8 <= h.len() {
            let len = u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]) as usize;
            match &h[at + 4..at + 8] {
                b"tRNS" => return true,
                b"IDAT" | b"IEND" => return false,
                _ => {}
            }
            at = at.saturating_add(12).saturating_add(len);
        }
        return false;
    }
    if h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a") {
        if h.len() < 13 {
            return false;
        }
        let mut at = 13 + if h[10] & 0x80 != 0 { 3 << ((h[10] & 7) + 1) } else { 0 };
        // Extensions up to the first image: a graphic control extension's packed byte, bit 0 = transparent.
        while at + 1 < h.len() && h[at] == 0x21 {
            if h[at + 1] == 0xF9 && at + 3 < h.len() {
                return h[at + 3] & 1 != 0;
            }
            at += 2;
            while at < h.len() && h[at] != 0 {
                at += h[at] as usize + 1;
            }
            at += 1;
        }
        return false;
    }
    if h.len() >= 30 && &h[0..4] == b"RIFF" && &h[8..12] == b"WEBP" {
        return match &h[12..16] {
            b"VP8X" => h[20] & 0x10 != 0,
            // Lossless: after the 0x2F signature, 14 + 14 bits of size, then alpha_is_used.
            b"VP8L" => h[20] == 0x2F && h[24] & 0x10 != 0,
            _ => false,
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_say_when_they_can_be_transparent() {
        let png = |colour: u8, chunk: &[u8; 4]| {
            let mut h = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
            h.extend_from_slice(b"IHDR");
            h.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, colour, 0, 0, 0]);
            h.extend_from_slice(&[0; 4]); // CRC
            h.extend_from_slice(&[0, 0, 0, 0]);
            h.extend_from_slice(chunk);
            h.extend_from_slice(&[0; 4]);
            h
        };
        assert!(header_has_alpha(&png(6, b"IDAT")));
        assert!(header_has_alpha(&png(4, b"IDAT")));
        assert!(!header_has_alpha(&png(2, b"IDAT")));
        assert!(header_has_alpha(&png(3, b"tRNS")));
        assert!(!header_has_alpha(&png(3, b"IDAT")));

        // GIF89a, 1x1, a 2-colour global table, then a graphic control extension.
        let gif = |packed: u8| {
            let mut h = b"GIF89a".to_vec();
            h.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]);
            h.extend_from_slice(&[0; 6]);
            h.extend_from_slice(&[0x21, 0xF9, 4, packed, 0, 0, 0, 0, 0x2C]);
            h
        };
        assert!(header_has_alpha(&gif(1)));
        assert!(!header_has_alpha(&gif(0)));

        let webp = |kind: &[u8; 4], b20: u8, b24: u8| {
            let mut h = b"RIFF\0\0\0\0WEBP".to_vec();
            h.extend_from_slice(kind);
            h.extend_from_slice(&[0; 4]);
            h.extend_from_slice(&[b20, 0, 0, 0, b24]);
            h.resize(32, 0);
            h
        };
        assert!(header_has_alpha(&webp(b"VP8X", 0x10, 0)));
        assert!(!header_has_alpha(&webp(b"VP8X", 0, 0)));
        assert!(header_has_alpha(&webp(b"VP8L", 0x2F, 0x10)));
        assert!(!header_has_alpha(&webp(b"VP8L", 0x2F, 0)));
        assert!(!header_has_alpha(&webp(b"VP8 ", 0, 0)));
    }

    #[test]
    fn all_zero_alpha_is_opaque() {
        let mut px = vec![10, 20, 30, 0, 40, 50, 60, 0];
        fix_alpha(&mut px);
        assert_eq!(px, [10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn real_alpha_is_kept_and_clamped() {
        let mut px = vec![200, 20, 30, 100, 0, 0, 0, 0];
        fix_alpha(&mut px);
        assert_eq!(px, [100, 20, 30, 100, 0, 0, 0, 0]);
    }
}
