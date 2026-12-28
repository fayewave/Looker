//! A PDF page's text through PDFium (`codecs\pdfium.dll`, Google's PDF engine, scripts/Get-Pdfium.ps1): every
//! character and its box, for selecting and copying (`crate::doctext`). Pages still render through Windows' own
//! renderer (`pdf.rs`); this only reads where the text is. Loaded on first use, no import library, as heif.dll.
//!
//! PDFium isn't thread-safe: every call is under one lock. The last document stays open (from a copy in memory,
//! so the file isn't held) while pages of it are asked for one after another.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

use crate::doctext::{Ch, PageText};

type Doc = *mut c_void;
type Page = *mut c_void;
type TextPage = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct RectF {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

#[allow(non_snake_case)]
struct Lib {
    LoadMemDocument64: unsafe extern "C" fn(*const c_void, usize, *const i8) -> Doc,
    CloseDocument: unsafe extern "C" fn(Doc),
    GetPageCount: unsafe extern "C" fn(Doc) -> i32,
    LoadPage: unsafe extern "C" fn(Doc, i32) -> Page,
    ClosePage: unsafe extern "C" fn(Page),
    GetPageWidthF: unsafe extern "C" fn(Page) -> f32,
    GetPageHeightF: unsafe extern "C" fn(Page) -> f32,
    PageToDevice: unsafe extern "C" fn(Page, i32, i32, i32, i32, i32, f64, f64, *mut i32, *mut i32) -> i32,
    TextLoadPage: unsafe extern "C" fn(Page) -> TextPage,
    TextClosePage: unsafe extern "C" fn(TextPage),
    CountChars: unsafe extern "C" fn(TextPage) -> i32,
    GetUnicode: unsafe extern "C" fn(TextPage, i32) -> u32,
    IsGenerated: unsafe extern "C" fn(TextPage, i32) -> i32,
    GetLooseCharBox: unsafe extern "C" fn(TextPage, i32, *mut RectF) -> i32,
    GetLastError: unsafe extern "C" fn() -> u32,
}

// The function pointers are plain code addresses.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn load() -> Result<Lib, String> {
    let dll = super::heif::codecs_dir().ok_or("no exe path")?.join("pdfium.dll");
    unsafe {
        let m = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
            .map_err(|e| format!("{}: {}", dll.display(), e.message()))?;
        macro_rules! sym {
            ($name:literal) => {
                std::mem::transmute(GetProcAddress(m, PCSTR(concat!($name, "\0").as_ptr())).ok_or(concat!("pdfium lacks ", $name))?)
            };
        }
        let init: unsafe extern "C" fn() = sym!("FPDF_InitLibrary");
        init();
        Ok(Lib {
            LoadMemDocument64: sym!("FPDF_LoadMemDocument64"),
            CloseDocument: sym!("FPDF_CloseDocument"),
            GetPageCount: sym!("FPDF_GetPageCount"),
            LoadPage: sym!("FPDF_LoadPage"),
            ClosePage: sym!("FPDF_ClosePage"),
            GetPageWidthF: sym!("FPDF_GetPageWidthF"),
            GetPageHeightF: sym!("FPDF_GetPageHeightF"),
            PageToDevice: sym!("FPDF_PageToDevice"),
            TextLoadPage: sym!("FPDFText_LoadPage"),
            TextClosePage: sym!("FPDFText_ClosePage"),
            CountChars: sym!("FPDFText_CountChars"),
            GetUnicode: sym!("FPDFText_GetUnicode"),
            IsGenerated: sym!("FPDFText_IsGenerated"),
            GetLooseCharBox: sym!("FPDFText_GetLooseCharBox"),
            GetLastError: sym!("FPDF_GetLastError"),
        })
    }
}

fn lib() -> Result<&'static Lib, String> {
    LIB.get_or_init(load).as_ref().map_err(|e| e.clone())
}

/// The open document: its file, its bytes (PDFium reads them for as long as it's open) and its handle.
struct Open {
    file: (PathBuf, u64),
    _bytes: Vec<u8>,
    doc: Doc,
}

unsafe impl Send for Open {}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

/// Past this many characters a page's text is cut short (a page that's a wall of glyphs, or a broken one).
const MAX_CHARS: i32 = 200_000;
/// Device units per page pixel when mapping boxes (`FPDF_PageToDevice` answers in whole units).
const SUB: f64 = 16.0;

pub fn page_text(path: &Path, index: usize) -> Result<PageText, String> {
    let lib = lib()?;
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let file = (path.to_path_buf(), crate::engine::stamp(path));
    if open.as_ref().is_none_or(|o| o.file != file) {
        if let Some(o) = open.take() {
            unsafe { (lib.CloseDocument)(o.doc) };
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let doc = unsafe { (lib.LoadMemDocument64)(bytes.as_ptr() as *const c_void, bytes.len(), std::ptr::null()) };
        if doc.is_null() {
            return Err(match unsafe { (lib.GetLastError)() } {
                4 => "the PDF has a password".into(),
                e => format!("PDFium couldn't open it (error {e})"),
            });
        }
        *open = Some(Open { file, _bytes: bytes, doc });
    }
    let doc = open.as_ref().unwrap().doc;
    unsafe {
        if index as i32 >= (lib.GetPageCount)(doc) {
            return Err("no such page".into());
        }
        let page = (lib.LoadPage)(doc, index as i32);
        if page.is_null() {
            return Err("the page didn't load".into());
        }
        let text = (lib.TextLoadPage)(page);
        let out = if text.is_null() { Err("the page's text didn't load".to_string()) } else { Ok(read_chars(lib, page, text)) };
        if !text.is_null() {
            (lib.TextClosePage)(text);
        }
        (lib.ClosePage)(page);
        out
    }
}

/// Every character with its box in page pixels: the page's size in points at 96 dpi, rounded as Windows' renderer
/// rounds it (`pdf::page_sizes`), so boxes land on the pages Looker draws. The page's own rotation is applied by
/// `FPDF_PageToDevice`, whose width and height are the rotated page's.
unsafe fn read_chars(lib: &Lib, page: Page, text: TextPage) -> PageText {
    unsafe {
        let (w, h) = ((lib.GetPageWidthF)(page) as f64 * 96.0 / 72.0, (lib.GetPageHeightF)(page) as f64 * 96.0 / 72.0);
        let (dw, dh) = ((w.round().max(1.0) * SUB) as i32, (h.round().max(1.0) * SUB) as i32);
        let to_px = |x: f64, y: f64| -> (f32, f32) {
            let (mut dx, mut dy) = (0i32, 0i32);
            (lib.PageToDevice)(page, 0, 0, dw, dh, 0, x, y, &mut dx, &mut dy);
            ((dx as f64 / SUB) as f32, (dy as f64 / SUB) as f32)
        };
        let n = (lib.CountChars)(text).clamp(0, MAX_CHARS);
        let mut chars = Vec::with_capacity(n as usize);
        for i in 0..n {
            let u = (lib.GetUnicode)(text, i);
            // PDFium's own mark for the hyphen of a word broken over a line.
            let c = if u == 2 { Some(crate::doctext::SOFT_HYPHEN) } else { char::from_u32(u) };
            let Some(c) = c.filter(|&c| c != '\0') else { continue };
            let mut r = RectF::default();
            let generated = (lib.IsGenerated)(text, i) == 1;
            if generated || (lib.GetLooseCharBox)(text, i, &mut r) == 0 || c == '\r' || c == '\n' {
                chars.push(Ch { c, l: 0.0, t: 0.0, r: 0.0, b: 0.0 });
                continue;
            }
            let (x0, y0) = to_px(r.left as f64, r.top as f64);
            let (x1, y1) = to_px(r.right as f64, r.bottom as f64);
            chars.push(Ch { c, l: x0.min(x1), t: y0.min(y1), r: x0.max(x1), b: y0.max(y1) });
        }
        PageText { chars }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `LOOKER_CODECS=<codecs> LOOKER_DECODE=x.pdf cargo test -- --ignored --nocapture reads_pdf_text`: page 1's
    /// text and its first boxes.
    #[test]
    #[ignore]
    fn reads_pdf_text() {
        let path = PathBuf::from(std::env::var("LOOKER_DECODE").expect("LOOKER_DECODE"));
        let t = page_text(&path, 0).unwrap();
        let s = t.text(0, t.len());
        println!("{} characters:\n{}", t.len(), &s[..s.len().min(600)]);
        for c in t.chars.iter().filter(|c| c.boxed()).take(5) {
            println!("{c:?}");
        }
        assert!(t.chars.iter().any(|c| c.boxed()));
    }
}
