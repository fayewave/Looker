//! Lossy WebP for Convert to (the image crate writes only lossless WebP): libwebp's simple encoder from
//! `codecs\libwebp.dll` (with `libsharpyuv.dll` beside it), loaded on first use and looked up by name like heif.rs.
//! Decoding WebP stays WIC's / the image crate's.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

struct Lib {
    encode_rgba: unsafe extern "C" fn(*const u8, i32, i32, i32, f32, *mut *mut u8) -> usize,
    encode_lossless_rgba: unsafe extern "C" fn(*const u8, i32, i32, i32, *mut *mut u8) -> usize,
    free: unsafe extern "C" fn(*mut c_void),
}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn load() -> Result<Lib, String> {
    let dll = super::heif::codecs_dir().ok_or("no exe path")?.join("libwebp.dll");
    unsafe {
        // DLL_LOAD_DIR: its import of libsharpyuv resolves from the same folder.
        let m = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
            .map_err(|e| format!("{}: {}", dll.display(), e.message()))?;
        macro_rules! sym {
            ($name:literal) => {
                std::mem::transmute(GetProcAddress(m, PCSTR(concat!($name, "\0").as_ptr())).ok_or(concat!("libwebp lacks ", $name))?)
            };
        }
        Ok(Lib { encode_rgba: sym!("WebPEncodeRGBA"), encode_lossless_rgba: sym!("WebPEncodeLosslessRGBA"), free: sym!("WebPFree") })
    }
}

fn lib() -> Result<&'static Lib, String> {
    LIB.get_or_init(|| {
        let r = load();
        if let Err(e) = &r {
            crate::trace::mark(format!("libwebp unavailable: {e}"));
        }
        r
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// Straight (not premultiplied) 8-bit `rgba` (`w` x `h`) as a WebP file: lossy at `quality` 0..100, or lossless
/// when `quality` is None.
pub fn encode(rgba: &[u8], w: u32, h: u32, quality: Option<f32>) -> Result<Vec<u8>, String> {
    // WebP's own limit.
    if w == 0 || h == 0 || w > 16383 || h > 16383 {
        return Err("WebP pictures can be at most 16,383 pixels across".into());
    }
    if rgba.len() < w as usize * h as usize * 4 {
        return Err("no picture".into());
    }
    let l = lib()?;
    unsafe {
        let mut out: *mut u8 = std::ptr::null_mut();
        let n = match quality {
            Some(q) => (l.encode_rgba)(rgba.as_ptr(), w as i32, h as i32, (w * 4) as i32, q.clamp(0.0, 100.0), &mut out),
            None => (l.encode_lossless_rgba)(rgba.as_ptr(), w as i32, h as i32, (w * 4) as i32, &mut out),
        };
        if out.is_null() || n == 0 {
            if !out.is_null() {
                (l.free)(out as *mut c_void);
            }
            return Err("libwebp couldn't encode the picture".into());
        }
        let bytes = std::slice::from_raw_parts(out, n).to_vec();
        (l.free)(out as *mut c_void);
        Ok(bytes)
    }
}
