//! Turning a file into display pixels: sniff the format, then walk that format's decoder chain (port of
//! `DecoderChain.cs` / `DecoderRouter.cs`). WIC goes first wherever Windows can decode the format, because it
//! is fastest and honours the Store codecs; pure-Rust decoders catch the rest. Every failure in a chain is
//! written to the trace so a fallback is never silent (the C# router's swallowed exceptions cost days).

mod animated;
pub mod drawing;
pub mod avif;
mod fallback;
mod gainmap;
pub(crate) mod hdr;
pub mod heif;
pub mod jpeg;
pub mod mtl;
mod nclx;
pub mod vtf;
pub mod pdf;
pub mod docx;
mod pictures;
pub mod pptx;
pub mod pdftext;
pub mod sheet;
mod raster;
pub mod raw;
pub mod svg;
mod tabs;
mod text;
pub use text::{ansi as text_ansi, to_ansi};
pub use gainmap::carry as carry_extras;
pub mod archive;
pub mod audio;
pub mod video;
pub mod webp;
pub mod wic;
mod unlock;
mod xcf;
mod zipnames;

use std::path::Path;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use crate::colour::{Output, Space};
use crate::format::{self, Format};

/// Largest bitmap edge we ever make (also Direct2D's usual maximum texture size).
pub const MAX_EDGE: u32 = 16384;
/// Vectors (SVG) re-rasterize sharp on zoom, up to this edge per bitmap.
pub const VECTOR_MAX_EDGE: u32 = 4096;

pub struct Frame {
    /// Premultiplied BGRA, `width * 4` bytes per row.
    pub pixels: Vec<u8>,
    pub delay_ms: u32,
}

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// One frame for a still image; every frame of an animation, at the same size.
    pub frames: Vec<Frame>,
    /// Oriented size of the full-resolution image (an SVG's intrinsic size).
    pub native_width: u32,
    pub native_height: u32,
    pub format: Format,
    pub taken: Option<FILETIME>,
    /// Re-rasterizes at any size (SVG, PDF, MTL): zoom caps at `VECTOR_MAX_EDGE`, not the native size.
    pub vector: bool,
    /// Page count of a document (PDF); 0 for an image.
    pub pages: u32,
    /// A document's page sizes in 96-dpi pixels (empty for an image), and the render pixels per page pixel
    /// every page of this decode uses (`frames[0]` is page 1 at that scale).
    pub page_sizes: Vec<(f32, f32)>,
    pub page_scale: f64,
    /// Of the first frame, filled in by the decode pool (the info card's histogram).
    pub histogram: Option<Box<crate::metadata::Histogram>>,
    /// What the pixels' values mean.
    pub colour: Colour,
    /// The colour generation (colour.rs) this was decoded for; 0 for anything not decoded for the screen.
    pub generation: u32,
}

/// The colour space a decode's pixels are in.
#[derive(Clone, Debug, PartialEq)]
pub enum Colour {
    /// sRGB (also every file without a profile).
    Srgb,
    /// The file's embedded ICC profile (kept for the GPU under scRGB, see colour.rs).
    Icc(std::sync::Arc<Vec<u8>>),
    /// Adobe RGB by EXIF tag, without a profile.
    AdobeRgb,
    /// Already converted to the monitor's profile.
    Display,
    /// HDR: half-float linear scRGB-primaries pixels (see hdr.rs), 1.0 being SDR white or, when `absolute`,
    /// 80 nits; `peak` is the brightest value in that unit.
    Linear { absolute: bool, peak: f32 },
}

impl Decoded {
    pub fn still(width: u32, height: u32, pixels: Vec<u8>, native_width: u32, native_height: u32, taken: Option<FILETIME>) -> Decoded {
        Decoded {
            width,
            height,
            frames: vec![Frame { pixels, delay_ms: 0 }],
            native_width,
            native_height,
            format: Format::Unknown,
            taken,
            vector: false,
            pages: 0,
            page_sizes: Vec::new(),
            page_scale: 1.0,
            histogram: None,
            colour: Colour::Srgb,
            generation: 0,
        }
    }
}

/// `src` (`w` x `h`) put upright from EXIF orientation `o`: mirrored left to right first where it says so, then turned.
pub fn orient<T: Copy>(src: &[T], w: u32, h: u32, o: u16) -> (Vec<T>, u32, u32) {
    let (mirrored, turns) = match o {
        2 => (true, 0),
        3 => (false, 2),
        4 => (true, 2),
        5 => (true, 3),
        6 => (false, 1),
        7 => (true, 1),
        8 => (false, 3),
        _ => return (src.to_vec(), w, h),
    };
    let (sw, sh) = (w as usize, h as usize);
    let (dw, dh) = if turns % 2 == 1 { (sh, sw) } else { (sw, sh) };
    let mut out = Vec::with_capacity(src.len());
    for y in 0..dh {
        for x in 0..dw {
            let (sx, sy) = match turns {
                0 => (x, y),
                1 => (y, sh - 1 - x),
                2 => (sw - 1 - x, sh - 1 - y),
                _ => (sw - 1 - y, x),
            };
            out.push(src[sy * sw + if mirrored { sw - 1 - sx } else { sx }]);
        }
    }
    (out, dw as u32, dh as u32)
}

thread_local! {
    /// The space the decode running on this thread is for (see `decode_for_screen`).
    static TARGET: std::cell::RefCell<Space> = const { std::cell::RefCell::new(Space::Srgb) };
}

/// The space the decode running on this thread is for.
pub fn target() -> Space {
    TARGET.with(|t| t.borrow().clone())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// WIC, letting it pick the codec.
    Wic,
    /// WIC with the Raw Image Extension by CLSID.
    WicRaw,
    /// WIC's ICO decoder on a cursor whose header says "icon".
    WicCursor,
    Animated,
    Svg,
    Image,
    Psd,
    JpegXl,
    Jpeg2000,
    Pcx,
    /// OpenEXR and Radiance HDR (image crate), HDR on an scRGB display.
    Float,
    Xcf,
    Pdf,
    Docx,
    Pptx,
    Sheet,
    /// A text file's first page (its thumbnail; on screen it's the editor).
    Text,
    /// A Source engine texture (vtf.rs).
    Vtf,
    /// A material library drawn as a sheet of swatches.
    Mtl,
    /// A 3D model's still (model/render.rs).
    Model,
    /// libheif (bundled), when Windows lacks the HEVC or AV1 extension.
    Heif,
    /// libavif (bundled): animated AVIF, which nothing else plays; declines a still one.
    Avif,
    /// LibRaw (bundled), when Windows lacks the Raw Image Extension.
    LibRaw,
    /// A JPEG's or HEIC's HDR gain map, on an HDR display; declines otherwise.
    GainMap,
    /// A video's first picture through FFmpeg (bundled).
    Video,
    /// An audio file's cover, or a sketch of its waveform (FFmpeg too).
    Audio,
    /// An archive's first picture inside (its thumbnail; on screen it's the archive view, app/archive.rs).
    Archive,
}

/// Decoders to try, in order. Pure function of the format (unit tested).
fn plan(f: Format) -> &'static [Step] {
    use Step::*;
    match f {
        // A JPEG with an HDR gain map, on an HDR display, has it applied; any other JPEG is declined at once.
        Format::Jpeg => &[GainMap, Wic],
        Format::Bmp | Format::Tiff | Format::Ico | Format::JpegXr => &[Wic],
        // Animated first: it declines a still file, which WIC then takes on the fast path.
        Format::Gif | Format::Png => &[Animated, Wic, Image],
        Format::Webp => &[Animated, Wic, Image],
        // The Raw Image Extension, else the bundled LibRaw; WIC's own pick last (the inbox DNG decoder: only the
        // embedded preview).
        Format::Raw => &[WicRaw, LibRaw, Wic],
        // WIC needs the HEVC Video Extension (paid); the bundled libheif catches the rest. An animated AVIF goes to
        // libavif, which reads only the first bytes of a still one before declining it, and a still one to libheif:
        // Windows' AV1 codec takes every file for Rec. 709, and nearly all are Rec. 601 (reds and skin came out too
        // light). They're as quick as each other.
        Format::Heif => &[GainMap, Wic, Heif],
        Format::Avif => &[Avif, Heif, Wic],
        Format::Cur => &[WicCursor],
        Format::Svg => &[Svg],
        Format::Psd => &[Wic, Psd],
        Format::JpegXl => &[Wic, JpegXl],
        Format::Jpeg2000 => &[Wic, Jpeg2000],
        Format::Tga | Format::Qoi | Format::Pnm => &[Image],
        Format::Dds => &[Wic, Image],
        Format::Pcx => &[Pcx],
        Format::Exr | Format::Radiance => &[Float],
        Format::Xcf => &[Xcf],
        // Magick can't read PDF without Ghostscript; the inbox renderer is the only option.
        Format::Pdf => &[Pdf],
        Format::Docx => &[Docx],
        Format::Slides => &[Pptx],
        Format::Sheet => &[Sheet],
        Format::Text => &[Text],
        Format::Vtf => &[Vtf],
        Format::Mtl => &[Mtl],
        Format::Model => &[Model],
        Format::Video => &[Video],
        Format::Audio => &[Audio],
        Format::Archive => &[Archive],
        Format::Unknown => &[],
    }
}

/// A document page's text and where it is (selecting and copying): PDFium for a PDF, the layout for Word and
/// PowerPoint.
pub fn page_text(path: &Path, page: usize) -> Result<crate::doctext::PageText, String> {
    match crate::format::sniff_file(path) {
        Format::Pdf => pdftext::page_text(path, page),
        Format::Docx => docx::page_text_of(path, page),
        Format::Slides => pptx::page_text_of(path, page),
        _ => Err("not a document".into()),
    }
}

fn run(f: &IWICImagingFactory, step: Step, path: &Path, box_w: u32, box_h: u32, still: bool) -> Result<Option<Decoded>, String> {
    let e = |e: windows::core::Error| e.message().to_string();
    match step {
        Step::Wic => wic::decode(f, wic::Source::File(path), box_w, box_h).map(Some).map_err(e),
        Step::WicRaw => wic::decode(f, wic::Source::FileWith(path, wic::RAW_IMAGE_DECODER), box_w, box_h).map(Some).map_err(e),
        Step::WicCursor => {
            let mut bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            if bytes.len() < 6 {
                return Err("truncated".into());
            }
            // CUR and ICO share the directory layout; only the type word differs (hotspots sit in the
            // planes/bit-count fields, which the embedded DIB/PNG headers make redundant).
            bytes[2] = 1;
            wic::decode(f, wic::Source::Memory(&bytes), box_w, box_h).map(Some).map_err(e)
        }
        Step::Animated => animated::decode(f, path, box_w, box_h),
        Step::Svg => svg::decode(f, path, box_w, box_h).map(Some),
        Step::Image => fallback::image(f, path, box_w, box_h).map(Some),
        Step::Psd => fallback::psd(f, path, box_w, box_h).map(Some),
        Step::JpegXl => fallback::jpeg_xl(f, path, box_w, box_h).map(Some),
        Step::Jpeg2000 => fallback::jpeg_2000(f, path, box_w, box_h).map(Some),
        Step::Pcx => fallback::pcx(f, path, box_w, box_h).map(Some),
        Step::Float => fallback::float_image(f, path, box_w, box_h).map(Some),
        Step::Xcf => fallback::xcf(f, path, box_w, box_h).map(Some),
        Step::Pdf => pdf::decode(f, path, box_w, box_h).map(Some),
        Step::Docx => docx::decode(f, path, box_w, box_h).map(Some),
        Step::Pptx => pptx::decode(f, path, box_w, box_h).map(Some),
        Step::Sheet => sheet::decode(f, path, box_w, box_h).map(Some),
        Step::Text => text::decode(f, path, box_w, box_h).map(Some),
        Step::Vtf => vtf::decode_file(path, box_w, box_h).map(Some),
        Step::Mtl => mtl::decode(f, path, box_w, box_h).map(Some),
        Step::Model => crate::model::render::still(f, path, box_w, box_h).map(Some),
        Step::Heif => fallback::heif(f, path, box_w, box_h).map(Some),
        Step::Avif => avif::decode(f, path, box_w, box_h, still),
        Step::LibRaw => fallback::raw(f, path, box_w, box_h).map(Some),
        Step::GainMap => gainmap::decode(f, path, box_w, box_h),
        Step::Video => video::decode(f, path, box_w, box_h).map(Some),
        Step::Audio => audio::decode(f, path, box_w, box_h).map(Some),
        Step::Archive => archive::still(f, path, box_w, box_h).map(Some),
    }
}

/// `decode` for the screen in `out`'s space: converted to the monitor's profile on an SDR monitor that has one,
/// left in the file's own space under scRGB (the GPU converts it, see gfx.rs).
pub fn decode_for_screen(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32, still: bool, out: &Output) -> Result<Decoded, String> {
    TARGET.with(|t| *t.borrow_mut() = out.space.clone());
    let r = decode(f, path, box_w, box_h, still);
    TARGET.with(|t| *t.borrow_mut() = Space::Srgb);
    let mut d = r?;
    // For a monitor profile (`Space::Icc`) the pixels stay in the file's space: `Gfx::photo_finish` converts them to
    // the profile on the GPU at upload.
    d.generation = out.generation;
    Ok(d)
}

/// `decode` in sRGB whatever screen the calling thread is decoding for: a texture or a swatch inside another
/// file's render (mtl.rs, the 3D models), which converts as a whole.
pub fn decode_srgb(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<Decoded, String> {
    let saved = TARGET.with(|t| t.replace(Space::Srgb));
    let r = decode(f, path, box_w, box_h, true);
    TARGET.with(|t| *t.borrow_mut() = saved);
    r
}

/// `decode` at full size with the pixels left in the file's own colour space where WIC reads it (its RGB profile
/// in `colour`), as an edit is saved in (photoedit.rs); the other decoders give sRGB as ever. The target asked
/// for is a monitor profile with no bytes: only `wic::finish` looks at it, to keep the file's space.
pub fn decode_own_space(f: &IWICImagingFactory, path: &Path) -> Result<Decoded, String> {
    let saved = TARGET.with(|t| t.replace(Space::Icc(std::sync::Arc::new(Vec::new()))));
    let r = decode(f, path, MAX_EDGE, MAX_EDGE, true);
    TARGET.with(|t| *t.borrow_mut() = saved);
    r
}

/// `decode_srgb` for an image already in memory (a texture inside a GLB), through WIC.
pub fn decode_memory_srgb(f: &IWICImagingFactory, bytes: &[u8], box_w: u32, box_h: u32) -> Result<Decoded, String> {
    let saved = TARGET.with(|t| t.replace(Space::Srgb));
    let r = wic::decode(f, wic::Source::Memory(bytes), box_w, box_h).map_err(|e| e.message().to_string());
    TARGET.with(|t| *t.borrow_mut() = saved);
    r
}

/// Decodes `path` to fit `box_w × box_h` device pixels (`(0, 0)` = full size), in sRGB unless called through
/// `decode_for_screen`. `still` asks for the first frame only (the placeholder tier), skipping the animation
/// decoders.
pub fn decode(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32, still: bool) -> Result<Decoded, String> {
    let fmt = format::sniff_file(path);
    // LOOKER_SKIP_WIC=1 takes the bundled decoders even where Windows has the codec (testing the fallbacks).
    static SKIP_WIC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let skip_wic = *SKIP_WIC.get_or_init(|| std::env::var_os("LOOKER_SKIP_WIC").is_some());
    let steps: Vec<Step> = plan(fmt)
        .iter()
        .copied()
        .filter(|s| !(still && *s == Step::Animated) && !(skip_wic && matches!(s, Step::Wic | Step::WicRaw) && plan(fmt).len() > 1))
        .collect();
    if steps.is_empty() {
        return Err(format!("no decoder for {fmt:?}"));
    }
    let mut errors = Vec::new();
    for &step in &steps {
        match run(f, step, path, box_w, box_h, still) {
            Ok(Some(mut d)) => {
                d.format = fmt;
                if !errors.is_empty() {
                    crate::trace::mark(format!("decoded by {step:?} after: {}", errors.join("; ")));
                }
                return Ok(d);
            }
            Ok(None) => {} // declined (a still image offered to an animation decoder)
            Err(e) => errors.push(format!("{step:?}: {e}")),
        }
    }
    Err(errors.join("; "))
}

/// An Ultra HDR photo's gain map: the first JPEG its index points at.
#[cfg(test)]
pub(crate) fn gain_map(jpeg: &[u8]) -> Option<&[u8]> {
    gainmap::second(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How `LOOKER_PROBE`'s files (`;`-separated) come out: by Windows and the bundled decoders for an sRGB screen (their
    /// mean colours should agree), and what colours a wider screen is told.
    #[test]
    #[ignore]
    fn shows_decoded_colours() {
        let f = wic::tests::factory();
        for p in std::env::var("LOOKER_PROBE").unwrap().split(';').map(Path::new) {
            let say = |r: Result<Decoded, String>| match r {
                Ok(d) => {
                    let px = &d.frames[0].pixels;
                    let mean = |c: usize| px.iter().skip(c).step_by(4).map(|&v| v as u64).sum::<u64>() as f64 / (px.len() / 4) as f64;
                    let colour = match &d.colour {
                        Colour::Icc(p) => format!("a {} byte profile", p.len()),
                        Colour::Srgb => "sRGB".into(),
                        Colour::Linear { peak, .. } => format!("HDR, peak {peak:.2}"),
                        _ => "other".into(),
                    };
                    format!("{}x{}, {} frames, {colour}, mean {:.1} {:.1} {:.1}", d.width, d.height, d.frames.len(), mean(2), mean(1), mean(0))
                }
                Err(e) => e,
            };
            println!("{}", p.file_name().unwrap().to_string_lossy());
            println!("  as opened: {}", say(decode(&f, p, 800, 800, false)));
            println!("  Windows:   {}", say(wic::decode(&f, wic::Source::File(p), 800, 800).map_err(|e| e.message().to_string())));
            if matches!(format::sniff_file(p), format::Format::Heif | format::Format::Avif) {
                println!("  libheif:   {}", say(fallback::heif(&f, p, 800, 800)));
            }
            TARGET.with(|t| *t.borrow_mut() = Space::Icc(std::sync::Arc::new(Vec::new())));
            TARGET.with(|t| *t.borrow_mut() = Space::Scrgb { hdr: true, white_nits: 80.0 });
            println!("  HDR:       {}", say(decode(&f, p, 800, 800, false)));
            TARGET.with(|t| *t.borrow_mut() = Space::Icc(std::sync::Arc::new(Vec::new())));
            println!("  wide:      {}", say(decode(&f, p, 800, 800, false)));
            TARGET.with(|t| *t.borrow_mut() = Space::Srgb);
        }
    }

    /// How long Windows and the bundled decoder take over `LOOKER_PROBE`'s HEICs and AVIFs, fitted to a screen.
    #[test]
    #[ignore]
    fn times_heif_decoders() {
        let f = wic::tests::factory();
        for p in std::env::var("LOOKER_PROBE").unwrap().split(';').map(Path::new) {
            let best = |go: &dyn Fn() -> Result<Decoded, String>| (0..5).map(|_| {
                let t = std::time::Instant::now();
                let r = go();
                (t.elapsed().as_millis(), r.map(|d| (d.native_width, d.native_height)))
            }).min_by_key(|(t, _)| *t);
            println!("{}: Windows {:?}, bundled {:?}", p.file_name().unwrap().to_string_lossy(), best(&|| wic::decode(&f, wic::Source::File(p), 1600, 1200).map_err(|e| e.message().to_string())), best(&|| fallback::heif(&f, p, 1600, 1200)));
        }
    }

    /// A cut animation plays what it has, and an animation's own colours are converted.
    #[test]
    fn animations_cut_short_and_with_a_profile() {
        let f = wic::tests::factory();
        let dir = wic::tests::folder("anim");
        let p = dir.join("a.gif");
        let mut b = Vec::new();
        {
            let mut e = image::codecs::gif::GifEncoder::new(&mut b);
            for i in 0..6u8 {
                e.encode_frame(image::Frame::new(image::RgbaImage::from_fn(64, 64, |x, y| image::Rgba([(x * 4) as u8, (y * 4) as u8, i * 40, 255])))).unwrap();
            }
        }
        std::fs::write(&p, &b[..b.len() * 6 / 10]).unwrap();
        let d = animated::decode(&f, &p, 64, 64).unwrap().unwrap();
        assert!((2..6).contains(&d.frames.len()), "{}", d.frames.len());
        // Adobe RGB's green is beyond sRGB's, and its mid colours are further from grey.
        if let Ok(icc) = std::fs::read(r"C:\Windows\System32\spool\drivers\color\AdobeRGB1998.icc") {
            let px = [100u8, 150, 100, 255].repeat(4);
            let out = wic::to_srgb(&f, px.clone(), 2, 2, &icc);
            assert!(out[1] >= 149 && out[2] < 90 && out[3] == 255, "{out:?}");
            assert_eq!(wic::with_profile(&f, px.clone(), 2, 2, Some(&icc)).0, out);
            // Clear and soft parts keep their alpha.
            let soft = wic::to_srgb(&f, [50u8, 75, 50, 128, 0, 0, 0, 0].repeat(2), 2, 2, &icc);
            assert!(soft[3] == 128 && soft[7] == 0 && soft[4..7] == [0; 3] && soft[1] <= 128 && soft[2] < 46, "{soft:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn orients_as_exif_says() {
        // 1 2 3
        // 4 5 6
        let want: [(&[u8], u32); 8] =
            [(&[1, 2, 3, 4, 5, 6], 3), (&[3, 2, 1, 6, 5, 4], 3), (&[6, 5, 4, 3, 2, 1], 3), (&[4, 5, 6, 1, 2, 3], 3), (&[1, 4, 2, 5, 3, 6], 2), (&[4, 1, 5, 2, 6, 3], 2), (&[6, 3, 5, 2, 4, 1], 2), (&[3, 6, 2, 5, 1, 4], 2)];
        for (i, (px, w)) in want.into_iter().enumerate() {
            assert_eq!(orient(&[1u8, 2, 3, 4, 5, 6], 3, 2, i as u16 + 1), (px.to_vec(), w, 6 / w), "{}", i + 1);
        }
    }

    #[test]
    fn every_supported_format_has_a_decoder() {
        for f in format::ALL {
            assert!(!plan(*f).is_empty(), "{f:?}");
        }
    }

    /// Times screen decodes (plus the histogram the pool adds) of the files in `LOOKER_BENCH` (`;`-separated) for
    /// each box in `LOOKER_BENCH_BOXES` (`2560x2560;2560x1536`): best of 5. Measures decode-path changes A/B.
    /// `cargo test --profile fast decode_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn decode_bench() {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let files = std::env::var("LOOKER_BENCH").unwrap_or_default();
        let boxes = std::env::var("LOOKER_BENCH_BOXES").unwrap_or_else(|_| "2560x2560".into());
        // `LOOKER_BENCH_ICC=<profile>`: decode for a monitor with that profile (the CPU conversion per decode).
        let space = std::env::var("LOOKER_BENCH_ICC").ok().and_then(|p| std::fs::read(p).ok()).map_or(Space::Srgb, |p| Space::Icc(std::sync::Arc::new(p)));
        let out = crate::colour::output(space);
        for p in files.split(';').filter(|s| !s.is_empty()) {
            for b in boxes.split(';') {
                // A trailing `s` asks for the first frame only, as the placeholder tier does.
                let (b, still) = b.strip_suffix('s').map_or((b, false), |b| (b, true));
                let (w, h) = b.split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).unwrap();
                let (mut dec, mut hist, mut dims) = (f64::MAX, f64::MAX, (0, 0));
                let name = Path::new(p).file_name().unwrap().to_string_lossy().into_owned();
                for _ in 0..5 {
                    let t = std::time::Instant::now();
                    let d = match decode_for_screen(&f, Path::new(p), w, h, still, &out) {
                        Ok(d) => d,
                        Err(e) => {
                            println!("{name:<36} box {w:>5}x{h:<5} FAILED {e}");
                            break;
                        }
                    };
                    dec = dec.min(t.elapsed().as_secs_f64() * 1e3);
                    let t = std::time::Instant::now();
                    std::hint::black_box(crate::metadata::Histogram::of(&d.frames[0].pixels));
                    hist = hist.min(t.elapsed().as_secs_f64() * 1e3);
                    dims = (d.width, d.height);
                }
                if dims == (0, 0) {
                    continue;
                }
                let s = if still { "s" } else { " " };
                println!("{name:<36} box {w:>5}x{h:<5}{s} -> {:>5}x{:<5} decode {dec:7.1} ms  histogram {hist:5.2} ms", dims.0, dims.1);
            }
        }
    }

    /// Decodes every file in `Pictures\Looker Test Photos` (written by scripts/New-TestImages.ps1 plus the
    /// real RAW/HEIC samples) and prints what each became. `cargo test --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn decodes_the_test_photos() {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        // LOOKER_PHOTOS=<folder> decodes another folder.
        let dir = std::env::var_os("LOOKER_PHOTOS").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Pictures").join("Looker Test Photos"));
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| format::is_supported(p)).collect();
        paths.sort();
        let mut failed = Vec::new();
        for p in &paths {
            let t = std::time::Instant::now();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            match decode(&f, p, 1200, 800, false) {
                Ok(d) => println!(
                    "ok   {name:<44} {:?} {}x{} native {}x{} frames {} {:.0} ms",
                    d.format,
                    d.width,
                    d.height,
                    d.native_width,
                    d.native_height,
                    d.frames.len(),
                    t.elapsed().as_secs_f64() * 1000.0
                ),
                Err(e) => {
                    println!("FAIL {name:<44} {e}");
                    failed.push(name);
                }
            }
        }
        println!("{} of {} decoded; failed: {failed:?}", paths.len() - failed.len(), paths.len());
    }

    /// Decodes the one file named by `LOOKER_DECODE` at a fit box and at full size, printing timings.
    #[test]
    #[ignore]
    fn decodes_one_file() {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        let p = std::path::PathBuf::from(std::env::var("LOOKER_DECODE").expect("set LOOKER_DECODE"));
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        for (bw, bh) in [(1280, 1280), (0, 0)] {
            let t = std::time::Instant::now();
            match decode(&f, &p, bw, bh, false) {
                Ok(d) => println!("box {bw}x{bh}: {}x{} native {}x{} in {:.0} ms", d.width, d.height, d.native_width, d.native_height, t.elapsed().as_secs_f64() * 1000.0),
                Err(e) => println!("box {bw}x{bh}: FAIL {e}"),
            }
        }
    }

    #[test]
    #[ignore]
    fn raw_preview_vs_full_brightness() {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        let dir = std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Pictures").join("Looker Test Photos");
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let mean = |d: &Decoded| {
            let p = &d.frames[0].pixels;
            p.chunks_exact(4).map(|c| (c[0] as u64 + c[1] as u64 + c[2] as u64) / 3).sum::<u64>() / (p.len() as u64 / 4)
        };
        for name in ["74 RAW MEF Mamiya ZD.mef", "62 RAW SRW Samsung EX1.srw", "45 DNG DJI drone.dng"] {
            let p = dir.join(name);
            let fit = decode(&f, &p, 1200, 800, false).unwrap();
            let full = decode(&f, &p, 0, 0, false).unwrap();
            println!("{name}: fit {}x{} mean {}  full {}x{} mean {}", fit.width, fit.height, mean(&fit), full.width, full.height, mean(&full));
        }
    }

    /// Decodes `LOOKER_DECODE` for each screen space and prints the colour and the first pixel.
    /// `LOOKER_DECODE=x.png cargo test --release -- --ignored --nocapture colour_paths`
    #[test]
    #[ignore]
    fn colour_paths() {
        use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        let p = std::path::PathBuf::from(std::env::var("LOOKER_DECODE").expect("set LOOKER_DECODE"));
        let f: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let pro = std::fs::read(r"C:\Windows\System32\spool\drivers\color\ProPhoto.icm").unwrap();
        for space in [Space::Srgb, Space::Icc(std::sync::Arc::new(pro)), Space::Scrgb { white_nits: 80.0, hdr: false }] {
            let out = Output { space: space.clone(), generation: 7 };
            let d = decode_for_screen(&f, &p, 400, 400, true, &out).unwrap();
            let c = match &d.colour {
                Colour::Icc(b) => format!("Icc({} bytes)", b.len()),
                c => format!("{c:?}"),
            };
            println!("{} -> {c}, first pixel BGRA {:?}", crate::colour::describe(&space), &d.frames[0].pixels[..4]);
        }
    }

    #[test]
    fn raw_asks_for_the_raw_extension_first() {
        assert_eq!(plan(Format::Raw)[0], Step::WicRaw);
        assert_eq!(plan(Format::Avif), &[Step::Avif, Step::Heif, Step::Wic]);
    }

    #[test]
    fn raw_tries_libraw_before_the_inbox_preview() {
        assert_eq!(plan(Format::Raw), &[Step::WicRaw, Step::LibRaw, Step::Wic]);
    }

    #[test]
    fn animatable_formats_try_animation_first() {
        for f in [Format::Gif, Format::Png, Format::Webp] {
            assert_eq!(plan(f)[0], Step::Animated);
        }
    }
}

/// A document of pages: a PDF, which Windows draws, or a Word document or a PowerPoint presentation, which Looker lays
/// out and draws itself. (The page thread and printing open one through `crate::dochost`, in a decode host.)
pub enum PagedDoc {
    Pdf(pdf::PdfPages),
    Word(docx::WordDoc),
    Slides(pptx::Presentation),
}

impl PagedDoc {
    /// Whether the file is one of these.
    pub fn is(path: &Path) -> bool {
        matches!(crate::format::sniff_file(path), Format::Pdf | Format::Docx | Format::Slides)
    }

    /// The file as one of these, by what it is.
    pub fn open(path: &Path) -> Result<PagedDoc, String> {
        match crate::format::sniff_file(path) {
            Format::Docx => docx::open(path).map(PagedDoc::Word),
            Format::Slides => pptx::open(path).map(PagedDoc::Slides),
            _ => pdf::PdfPages::open(path).map(PagedDoc::Pdf),
        }
    }

    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        match self {
            PagedDoc::Pdf(d) => d.page_sizes().to_vec(),
            PagedDoc::Word(d) => d.page_sizes(),
            PagedDoc::Slides(d) => d.page_sizes(),
        }
    }

    pub fn render(&self, f: &IWICImagingFactory, index: usize, w: u32, h: u32) -> Result<Vec<u8>, String> {
        match self {
            PagedDoc::Pdf(d) => d.render(f, index, w, h),
            PagedDoc::Word(d) => docx::render(f, d, index, w, h),
            PagedDoc::Slides(d) => pptx::render(f, d, index, w, h),
        }
    }

    /// Page `index` drawn into `dc` under `base` (vectors: printing records it into a command list).
    pub fn draw_page(&self, dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext, f: &IWICImagingFactory, index: usize, base: &windows_numerics::Matrix3x2) -> Result<(), String> {
        match self {
            PagedDoc::Pdf(d) => d.draw_page(dc, index, base),
            PagedDoc::Word(d) => docx::draw_page(dc, f, d, index, base),
            PagedDoc::Slides(d) => pptx::draw_page(dc, f, d, index, base),
        }
    }
}

/// One page of a Word document or presentation as large as a page renders.
pub fn render_office_page_of(f: &IWICImagingFactory, path: &Path, index: usize) -> Result<(u32, u32, Vec<u8>), String> {
    match crate::format::sniff_file(path) {
        Format::Slides => pptx::render_page_of(f, path, index),
        _ => docx::render_page_of(f, path, index),
    }
}
