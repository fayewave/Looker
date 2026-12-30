//! Multi-page documents (PDF, Word, PowerPoint), the C# `PdfLayout` / `PdfPageSet` pair: the pages laid out as one column, top
//! to bottom (side by side until 2026-11-30: scroll down through a document as in a PDF reader), and a thread
//! that renders the pages the viewport draws, one at a time.
//!
//! The strip is the "image" the zoom works on and one page is its focus (see `View::set_focus`). Only pages
//! that are actually drawn get rasterized (a 300-page file must not cost 300 bitmaps), and a bounded number
//! stay resident per decode; page 1 is the decode itself and always stays.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::dochost::{Document, Ready};
use crate::engine::Key;
use crate::view::Rect;

/// Posted when rendered pages are waiting in [`Renderer::take`].
pub const WM_PAGE_RENDERED: u32 = WM_APP + 11;

/// Space between pages in page pixels (a third of an inch at 96 dpi).
pub const GAP: f64 = 32.0;

/// Resident pages per decode: enough for the visible ones plus some scroll-back, capped so a zoomed-in
/// render (up to 4096 px a page) can't hold a gigabyte of textures.
const RESIDENT_BUDGET: usize = 192 << 20;
const MIN_RESIDENT: usize = 2;
const MAX_RESIDENT: usize = 12;

#[derive(Debug, PartialEq)]
pub struct Layout {
    /// One rect per page, in strip coordinates (page pixels).
    pub pages: Vec<Rect>,
    /// The widest page.
    pub width: f64,
    /// Every page plus the gaps between them.
    pub height: f64,
    pub max_w: f64,
    pub max_h: f64,
}

impl Layout {
    /// Pages top to bottom in reading order, each centred across on the widest.
    pub fn compute(sizes: &[(f32, f32)]) -> Layout {
        let sane = |v: f32| if v.is_finite() && v > 0.0 { v as f64 } else { 1.0 };
        let max_w = sizes.iter().map(|s| sane(s.0)).fold(1.0, f64::max);
        let max_h = sizes.iter().map(|s| sane(s.1)).fold(1.0, f64::max);
        let mut pages = Vec::with_capacity(sizes.len());
        let mut y = 0.0;
        for (i, &(w, h)) in sizes.iter().enumerate() {
            let (w, h) = (sane(w), sane(h));
            pages.push(Rect { x: (max_w - w) / 2.0, y, w, h });
            y += h + if i + 1 < sizes.len() { GAP } else { 0.0 };
        }
        Layout { pages, width: max_w, height: y.max(1.0), max_w, max_h }
    }

    /// The page whose centre is nearest `y` (strip coordinates).
    pub fn page_at(&self, y: f64) -> usize {
        let d = |r: &Rect| (r.y + r.h / 2.0 - y).abs();
        (0..self.pages.len()).min_by(|&a, &b| d(&self.pages[a]).total_cmp(&d(&self.pages[b]))).unwrap_or(0)
    }

    /// The edge a decode bucket measures: the longest page edge.
    pub fn max_edge(&self) -> f64 {
        self.max_w.max(self.max_h)
    }
}

/// How many rendered pages a decode keeps, from the size of its largest page bitmap.
pub fn resident_limit(page_bytes: usize) -> usize {
    (RESIDENT_BUDGET / page_bytes.max(1)).clamp(MIN_RESIDENT, MAX_RESIDENT)
}

/// The resident page to drop to make room for one more, or `None` while there is room: the one furthest
/// from `near`. Page 0 is the decode itself and is never a candidate.
pub fn victim(resident: &[usize], near: usize, limit: usize) -> Option<usize> {
    let others: Vec<usize> = resident.iter().copied().filter(|&p| p != 0).collect();
    // Page 0 counts against the limit too: it is always resident.
    if others.len() + 2 <= limit {
        return None;
    }
    others.into_iter().max_by_key(|&p| p.abs_diff(near))
}

// --- The render thread ------------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct Request {
    /// The decode the page belongs to (its bucket decides the render scale).
    pub key: Key,
    pub page: usize,
    pub w: u32,
    pub h: u32,
    /// A small render for the page map (app/pagemap.rs), kept apart from the pages drawn in the view.
    pub thumb: bool,
}

pub struct Rendered {
    pub key: Key,
    pub page: usize,
    pub w: u32,
    pub h: u32,
    pub thumb: bool,
    pub result: Result<Vec<u8>, String>,
}

struct Queue {
    wanted: Vec<Request>,
    /// The page being rendered now (a fresh `want` doesn't ask for it twice).
    running: Option<(Key, usize, bool)>,
    /// The document on screen, when it has more pages than its first.
    shown: Option<Shown>,
    /// The one being opened in a session on a thread of its own (`prepare`), and it once that's done.
    preparing: Option<File>,
    prepared: Option<(File, Ready)>,
    /// Its window closed: the worker ends.
    quit: bool,
}

/// A file as of a stamp.
type File = (PathBuf, u64);

struct Shown {
    file: File,
    since: Instant,
    /// It's being got ready, or has been.
    ready: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    results: Mutex<Vec<Rendered>>,
    hwnd: isize,
}

pub struct Renderer {
    shared: Arc<Shared>,
}

/// An idle document is closed after this long, so a PDF left behind doesn't keep its bytes in memory. A Word
/// document or presentation is kept longer: reading and laying one out again took ~120 ms (63 pages), and a pause
/// in scrolling of more than 3 s was enough to need it.
const IDLE_CLOSE: Duration = Duration::from_secs(3);
const IDLE_CLOSE_OFFICE: Duration = Duration::from_secs(60);
/// The one on screen is kept longer, unless it's a large file.
const IDLE_CLOSE_SHOWN: Duration = Duration::from_secs(600);
const LARGE: u64 = 64 << 20;
/// A document on screen this long with no page asked for is got ready for its next one (`prepare`). Not at once: stepping
/// through a folder of them would open each.
const SETTLED: Duration = Duration::from_millis(500);

/// The open document, as far as closing it goes.
struct Held<'a> {
    file: &'a File,
    office: bool,
    large: bool,
    /// When it was last used.
    used: Instant,
}

#[derive(Debug, PartialEq)]
enum Idle {
    GetReady,
    Close,
    /// Until something is asked for, or this long.
    Wait(Option<Duration>),
}

/// What the page thread does with no page to render.
fn idle(shown: Option<&Shown>, open: Option<&Held>, now: Instant) -> Idle {
    let shown_is_open = shown.zip(open).is_some_and(|(s, o)| s.file == *o.file);
    let settle = shown.filter(|s| !s.ready && !shown_is_open).map(|s| SETTLED.saturating_sub(now.duration_since(s.since)));
    if settle == Some(Duration::ZERO) {
        return Idle::GetReady;
    }
    let close = open.map(|o| {
        let keep = if shown_is_open && !o.large {
            IDLE_CLOSE_SHOWN
        } else if o.office {
            IDLE_CLOSE_OFFICE
        } else {
            IDLE_CLOSE
        };
        keep.saturating_sub(now.duration_since(o.used))
    });
    if close == Some(Duration::ZERO) {
        return Idle::Close;
    }
    Idle::Wait(settle.into_iter().chain(close).min())
}

impl Renderer {
    pub fn start(hwnd: HWND) -> Renderer {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue { wanted: Vec::new(), running: None, shown: None, preparing: None, prepared: None, quit: false }),
            wake: Condvar::new(),
            results: Mutex::new(Vec::new()),
            hwnd: hwnd.0 as isize,
        });
        let s = shared.clone();
        std::thread::Builder::new().name("pdf-pages".into()).spawn(move || worker(&s)).expect("spawn page renderer");
        Renderer { shared }
    }

    /// What the viewport wants now, most wanted first. Replaces the previous wish list: a page that scrolled
    /// out of view before its turn is never rendered.
    pub fn want(&self, mut wanted: Vec<Request>) {
        let mut q = self.shared.queue.lock().unwrap();
        if let Some((k, p, t)) = &q.running {
            wanted.retain(|r| !(r.key == *k && r.page == *p && r.thumb == *t));
        }
        q.wanted = wanted;
        drop(q);
        self.shared.wake.notify_one();
    }

    /// The document on screen (None: something else, or a single page), told each time the viewer draws. Its next page is got
    /// ready for before it's asked for.
    pub fn show(&self, doc: Option<(&Path, u64)>) {
        let mut q = self.shared.queue.lock().unwrap();
        if q.shown.as_ref().map(|s| (s.file.0.as_path(), s.file.1)) == doc {
            return;
        }
        q.shown = doc.map(|(path, stamp)| Shown { file: (path.to_path_buf(), stamp), since: Instant::now(), ready: !crate::decodehost::active() });
        drop(q);
        self.shared.wake.notify_one();
    }

    pub fn take(&self) -> Vec<Rendered> {
        std::mem::take(&mut *self.shared.results.lock().unwrap())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().quit = true;
        self.shared.wake.notify_all();
    }
}

/// Opens the document on screen in a session, on a thread of its own: its host's renderer takes ~200 ms to start, and pages
/// asked for meanwhile come from the host that drew the first (`decodehost::pdf_page`).
fn prepare(s: &Arc<Shared>, file: File) {
    {
        let mut q = s.queue.lock().unwrap();
        if q.preparing.is_some() || q.prepared.is_some() || q.shown.as_ref().is_none_or(|d| d.file != file) {
            return;
        }
        if let Some(shown) = q.shown.as_mut() {
            shown.ready = true;
        }
        q.preparing = Some(file.clone());
    }
    let shared = s.clone();
    let started = std::thread::Builder::new().name("pages-ready".into()).spawn(move || {
        let doc = Ready::open(&file.0);
        let mut q = shared.queue.lock().unwrap();
        q.preparing = None;
        q.prepared = doc.map(|d| (file, d));
        drop(q);
        shared.wake.notify_one();
    });
    if started.is_err() {
        s.queue.lock().unwrap().preparing = None;
    }
}

fn is_pdf(file: &File) -> bool {
    crate::format::of_path(&file.0) == crate::format::Format::Pdf
}

fn is_large(file: &File) -> bool {
    std::fs::metadata(&file.0).is_ok_and(|m| m.len() > LARGE)
}

fn worker(s: &Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let factory: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok() };
    // The open document, in a decode host: consecutive pages of one file don't re-read it.
    let mut open: Option<(File, Result<Document, String>)> = None;
    let (mut large, mut used) = (false, Instant::now());
    loop {
        // A page to render, or None: the document on screen, to get ready.
        let (file, req) = {
            let mut q = s.queue.lock().unwrap();
            q.running = None;
            loop {
                if q.quit {
                    return;
                }
                if let Some((file, doc)) = q.prepared.take() {
                    let wanted = q.shown.as_ref().is_some_and(|d| d.file == file) && open.as_ref().is_none_or(|(f, _)| *f != file);
                    // (What isn't needed closes with the queue free.)
                    drop(q);
                    if wanted {
                        large = is_large(&file);
                        used = Instant::now();
                        open = Some((file, Ok(doc.into())));
                    } else {
                        drop(doc);
                    }
                    q = s.queue.lock().unwrap();
                    continue;
                }
                if !q.wanted.is_empty() {
                    let r = q.wanted.remove(0);
                    q.running = Some((r.key.clone(), r.page, r.thumb));
                    break ((r.key.path.clone(), r.key.stamp), Some(r));
                }
                let held = open.as_ref().map(|(file, _)| Held { file, office: !is_pdf(file), large, used });
                match idle(q.shown.as_ref(), held.as_ref(), Instant::now()) {
                    // (One at a time: another's end wakes this.)
                    Idle::GetReady if q.preparing.is_some() => q = s.wake.wait(q).unwrap(),
                    Idle::GetReady => {
                        if let Some(shown) = q.shown.as_mut() {
                            shown.ready = true;
                            break (shown.file.clone(), None);
                        }
                    }
                    Idle::Close => {
                        drop(q);
                        open = None;
                        q = s.queue.lock().unwrap();
                    }
                    Idle::Wait(None) => q = s.wake.wait(q).unwrap(),
                    Idle::Wait(Some(t)) => q = s.wake.wait_timeout(q, t).unwrap().0,
                }
            }
        };
        let Some(req) = req else {
            prepare(s, file);
            continue;
        };
        let mut alone = None;
        if open.as_ref().is_none_or(|(f, _)| *f != file) {
            drop(open.take()); // (its host goes back first)
            // A PDF just opened: the host that drew its first page draws this one too, while a session is got ready.
            if is_pdf(&file) && !is_large(&file) && !crate::decodehost::pdf_session_free() {
                alone = crate::decodehost::pdf_page(&file.0, req.page, req.w, req.h);
            }
            if alone.is_none() {
                // (One open in Looker itself isn't kept for long either.)
                large = !crate::decodehost::active() || is_large(&file);
                let doc = Document::open(&file.0);
                open = Some((file.clone(), doc));
            }
        }
        let on_its_own = alone.is_some();
        let result = match (alone, &factory, &mut open) {
            (Some(r), _, _) => r,
            (_, Some(f), Some((_, Ok(doc)))) => doc.render(f, req.page, req.w, req.h),
            (_, Some(_), Some((_, Err(e)))) => Err(e.clone()),
            _ => Err("WIC is unavailable".into()),
        };
        used = Instant::now();
        // (It may open the next time.)
        if matches!(open, Some((_, Err(_)))) {
            open = None;
        }
        if let Err(e) = &result {
            crate::trace::mark(format!("page {} FAIL: {e}", req.page + 1));
        }
        crate::trace::early(|| format!("page {}{} rendered", req.page + 1, if req.thumb { " (small)" } else { "" }));
        s.results.lock().unwrap().push(Rendered { key: req.key, page: req.page, w: req.w, h: req.h, thumb: req.thumb, result });
        unsafe {
            let _ = PostMessageW(Some(HWND(s.hwnd as _)), WM_PAGE_RENDERED, WPARAM(0), LPARAM(0));
        }
        if on_its_own {
            prepare(s, file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_run_top_to_bottom_centred_on_the_widest() {
        let l = Layout::compute(&[(816.0, 1056.0), (1056.0, 816.0), (400.0, 600.0)]);
        assert_eq!(l.pages[0], Rect { x: 120.0, y: 0.0, w: 816.0, h: 1056.0 });
        assert_eq!(l.pages[1], Rect { x: 0.0, y: 1056.0 + GAP, w: 1056.0, h: 816.0 });
        assert_eq!(l.pages[2].y, 1056.0 + GAP + 816.0 + GAP);
        assert_eq!(l.height, 1056.0 + GAP + 816.0 + GAP + 600.0);
        assert_eq!(l.width, 1056.0);
        assert_eq!(l.max_edge(), 1056.0);
    }

    #[test]
    fn the_document_on_screen_is_got_ready_and_kept() {
        let now = Instant::now() + Duration::from_secs(1000);
        let ago = |s: f32| now - Duration::from_millis((s * 1000.0).round() as u64);
        let file = |n: &str| (PathBuf::from(n), 1);
        let shown = |n: &str, since: f32, ready| Shown { file: file(n), since: ago(since), ready };
        let (a, b) = (file("a.pdf"), file("b.pdf"));
        let held = |f, used: f32| Held { file: f, office: false, large: false, used: ago(used) };
        // Nothing to do: it sleeps.
        assert_eq!(idle(None, None, now), Idle::Wait(None));
        // Got ready once it has stayed a moment, and only once.
        assert_eq!(idle(Some(&shown("a.pdf", 0.4, false)), None, now), Idle::Wait(Some(Duration::from_millis(100))));
        assert_eq!(idle(Some(&shown("a.pdf", 0.6, false)), None, now), Idle::GetReady);
        assert_eq!(idle(Some(&shown("a.pdf", 0.6, true)), None, now), Idle::Wait(None));
        // Another one is still open: it doesn't hold this one up. Its own pages came first: nothing to get ready.
        assert_eq!(idle(Some(&shown("a.pdf", 0.6, false)), Some(&held(&b, 0.1)), now), Idle::GetReady);
        assert_eq!(idle(Some(&shown("a.pdf", 0.6, false)), Some(&held(&a, 100.0)), now), Idle::Wait(Some(Duration::from_secs(500))));
        // Closed after a while on screen, soon once it has gone, and as soon if it's large.
        assert_eq!(idle(Some(&shown("a.pdf", 700.0, true)), Some(&held(&a, 601.0)), now), Idle::Close);
        assert_eq!(idle(None, Some(&held(&a, 1.0)), now), Idle::Wait(Some(Duration::from_secs(2))));
        assert_eq!(idle(None, Some(&held(&a, 3.0)), now), Idle::Close);
        assert_eq!(idle(Some(&shown("a.pdf", 9.0, true)), Some(&Held { large: true, ..held(&a, 4.0) }), now), Idle::Close);
        assert_eq!(idle(None, Some(&Held { office: true, ..held(&a, 4.0) }), now), Idle::Wait(Some(Duration::from_secs(56))));
    }

    /// How long the page thread takes over page 2 when it's asked for at once, and after page 1 has been on screen for a
    /// second: `LOOKER_DECODE_HOST_EXE=<looker.exe> LOOKER_DOCX=<a.pdf>|<b.docx> cargo test -- --ignored --nocapture
    /// page_two_after_a_look_at_page_one`.
    #[test]
    #[ignore]
    fn page_two_after_a_look_at_page_one() {
        // (Each kept, so the next starts a host of its own.)
        let mut kept = Vec::new();
        for file in std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX").split('|') {
            let key = Key::new(std::path::Path::new(file), crate::engine::stamp(std::path::Path::new(file)), 0);
            for look in [false, true, false, true] {
                let r = Renderer::start(HWND::default());
                if look {
                    r.show(Some((&key.path, key.stamp)));
                    std::thread::sleep(Duration::from_secs(1));
                }
                let t = Instant::now();
                r.want(vec![Request { key: key.clone(), page: 1, w: 1224, h: 1584, thumb: false }]);
                let done = loop {
                    if let Some(done) = r.take().pop() {
                        break done;
                    }
                    std::thread::sleep(Duration::from_micros(200));
                };
                println!("{} looked at page 1 first: {look}; page 2 in {:.1?}", key.path.file_name().unwrap().to_string_lossy(), t.elapsed());
                assert_eq!(done.result.unwrap().len(), 1224 * 1584 * 4);
                kept.push(r);
            }
        }
    }

    #[test]
    fn a_broken_page_still_gets_a_slot() {
        let l = Layout::compute(&[(f32::NAN, 0.0), (100.0, 100.0)]);
        assert_eq!(l.pages[0].h, 1.0);
        assert_eq!(l.pages[1].y, 1.0 + GAP);
    }

    #[test]
    fn page_at_picks_the_nearest_centre() {
        let l = Layout::compute(&[(100.0, 100.0); 4]);
        assert_eq!(l.page_at(-50.0), 0);
        assert_eq!(l.page_at(50.0), 0);
        assert_eq!(l.page_at(190.0), 1);
        assert_eq!(l.page_at(1e9), 3);
    }

    #[test]
    fn eviction_keeps_page_one_and_drops_the_furthest() {
        assert_eq!(resident_limit(1), MAX_RESIDENT);
        assert_eq!(resident_limit(usize::MAX), MIN_RESIDENT);
        assert_eq!(victim(&[0, 1, 2], 2, 4), None);
        assert_eq!(victim(&[0, 1, 2, 3], 2, 4), Some(3)); // a tie goes to the later page
        assert_eq!(victim(&[0, 1, 5, 6], 6, 4), Some(1));
        assert_eq!(victim(&[0, 9], 1, 2), Some(9));
    }
}
