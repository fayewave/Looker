//! The WIC path: decode to a target size with the decoder's own downscaling, EXIF orientation and sRGB
//! colour management, ending in premultiplied BGRA. Also the shared tail every other decoder ends in
//! ([`from_rgba`]): full-size RGBA in, scaled premultiplied BGRA out.
//!
//! Decoded pixels carry no DPI: the viewer does its own DPI math and always draws into an explicit
//! destination rect, so a file's print-resolution metadata can never reach Direct2D (the C# app's worst
//! pixelation bug).

use std::path::Path;

use windows::Win32::Foundation::{FILETIME, GENERIC_READ};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VT_FILETIME, VT_UI2};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, w};

use super::{Colour, Decoded};

/// EXIF orientation (1–8) → the WIC transform that undoes it, and whether it swaps width/height.
pub(super) fn orientation_transform(o: u16) -> (WICBitmapTransformOptions, bool) {
    match o {
        2 => (WICBitmapTransformFlipHorizontal, false),
        3 => (WICBitmapTransformRotate180, false),
        4 => (WICBitmapTransformFlipVertical, false),
        // (Mirrored first, then turned.)
        5 => (WICBitmapTransformOptions(WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0), true),
        6 => (WICBitmapTransformRotate90, true),
        7 => (WICBitmapTransformOptions(WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0), true),
        8 => (WICBitmapTransformRotate270, true),
        _ => (WICBitmapTransformRotate0, false),
    }
}

unsafe fn query(reader: &IWICMetadataQueryReader, name: PCWSTR) -> Option<PROPVARIANT> {
    let mut v = PROPVARIANT::default();
    unsafe { reader.GetMetadataByName(name, &mut v).ok().map(|_| v) }
}

unsafe fn read_orientation(reader: &IWICMetadataQueryReader) -> u16 {
    for name in [w!("System.Photo.Orientation"), w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
        if let Some(mut v) = unsafe { query(reader, name) } {
            let o = unsafe {
                let inner = &v.Anonymous.Anonymous;
                if inner.vt == VT_UI2 { inner.Anonymous.uiVal } else { 0 }
            };
            unsafe {
                let _ = PropVariantClear(&mut v);
            }
            if (1..=8).contains(&o) {
                return o;
            }
        }
    }
    1
}

unsafe fn read_taken(reader: &IWICMetadataQueryReader) -> Option<FILETIME> {
    let mut v = unsafe { query(reader, w!("System.Photo.DateTaken")) }?;
    let ft = unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt == VT_FILETIME { Some(inner.Anonymous.filetime) } else { None }
    };
    unsafe {
        let _ = PropVariantClear(&mut v);
    }
    ft
}

/// The frame's first colour context: its profile, or the colour space EXIF names. Asked with room for a few at once:
/// asked how many there are, the HEIF, AVIF and WebP codecs say none (iPhone photos lost their Display P3).
unsafe fn color_context(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<IWICColorContext> {
    unsafe {
        let mut count = 0u32;
        let mut contexts: Vec<Option<IWICColorContext>> = (0..4).map(|_| f.CreateColorContext().ok()).collect();
        if frame.GetColorContexts(&mut contexts, &mut count).is_err() {
            // More than that, for a codec that minds.
            frame.GetColorContexts(&mut [], &mut count).ok()?;
            contexts = (0..count).map(|_| f.CreateColorContext().ok()).collect();
            frame.GetColorContexts(&mut contexts, &mut count).ok()?;
        }
        contexts.into_iter().take(count as usize).flatten().next()
    }
}

/// The frame's embedded colour profile, unless it has none or it says sRGB (nothing to convert then).
unsafe fn color_profile(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<IWICColorContext> {
    unsafe {
        let ctx = color_context(f, frame)?;
        if ctx.GetType().ok()? == WICColorContextExifColorSpace {
            return (ctx.GetExifColorSpace().ok()? != 1).then_some(ctx);
        }
        // An embedded sRGB profile (cameras, exports): nothing to convert either.
        let mut bytes = vec![0u8; 16 << 10];
        let mut n = 0u32;
        if ctx.GetProfileBytes(&mut bytes, &mut n).is_ok() && super::hdr::icc_is_srgb(&bytes[..(n as usize).min(bytes.len())]) {
            return None;
        }
        Some(ctx)
    }
}

/// Whether the decoder's native pixel format can carry transparency.
unsafe fn has_alpha(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> bool {
    unsafe {
        let Ok(fmt) = frame.GetPixelFormat() else { return true };
        let Ok(info) = f.CreateComponentInfo(&fmt) else { return true };
        match info.cast::<IWICPixelFormatInfo2>() {
            Ok(pf) => pf.SupportsTransparency().map_or(true, |b| b.as_bool()),
            Err(_) => true,
        }
    }
}

unsafe fn convert(f: &IWICImagingFactory, src: &IWICBitmapSource, to: &GUID) -> Result<IWICBitmapSource> {
    unsafe {
        let c = f.CreateFormatConverter()?;
        c.Initialize(src, to, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        Ok(c.into())
    }
}

unsafe fn copy_all(src: &IWICBitmapSource) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let (mut w, mut h) = (0u32, 0u32);
        src.GetSize(&mut w, &mut h)?;
        let mut px = vec![0u8; (w * 4 * h) as usize];
        src.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok((w, h, px))
    }
}

/// Straight BGRA in, premultiplied BGRA out, converted to sRGB when the file carries a profile.
///
/// WIC's colour transformer drops alpha (it comes out 0, which a premultiplied draw adds onto whatever is
/// behind: the checkerboard showed through every tagged JPEG). Opaque images therefore go through it as BGR,
/// and images with transparency get their alpha copied back from the untransformed pixels.
///
/// Decoding for another space than sRGB (`super::target`), the pixels stay in the file's space and the
/// returned [`Colour`] says which: the GPU converts them at upload (`Gfx::photo_finish`).
unsafe fn finish(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, straight: IWICBitmapSource) -> Result<(u32, u32, Vec<u8>, Colour)> {
    unsafe {
        let Some(profile) = color_profile(f, frame) else {
            let (w, h, px) = copy_all(&convert(f, &straight, &GUID_WICPixelFormat32bppPBGRA)?)?;
            return Ok((w, h, px, Colour::Srgb));
        };
        if super::target() != crate::colour::Space::Srgb {
            // A CMYK or grey profile (`describe` says sRGB for it) still goes through WIC's transform below.
            let colour = describe(&profile);
            if colour != Colour::Srgb {
                let (w, h, px) = copy_all(&convert(f, &straight, &GUID_WICPixelFormat32bppPBGRA)?)?;
                return Ok((w, h, px, colour));
            }
        }
        finish_srgb(f, frame, straight, profile).map(|(w, h, px)| (w, h, px, Colour::Srgb))
    }
}

/// A frame's profile as a [`Colour`].
unsafe fn describe(ctx: &IWICColorContext) -> Colour {
    unsafe {
        match ctx.GetType() {
            Ok(t) if t == WICColorContextExifColorSpace => {
                if ctx.GetExifColorSpace().ok() == Some(2) { Colour::AdobeRgb } else { Colour::Srgb }
            }
            Ok(_) => {
                // An empty slice can't ask for the size (the binding passes a dangling pointer, which WIC
                // refuses): most profiles fit 64 KB, a bigger one says how big on the first try.
                let mut bytes = vec![0u8; 64 << 10];
                let mut n = 0u32;
                if ctx.GetProfileBytes(&mut bytes, &mut n).is_err() {
                    if n as usize <= bytes.len() {
                        return Colour::Srgb;
                    }
                    bytes.resize(n as usize, 0);
                    if ctx.GetProfileBytes(&mut bytes, &mut n).is_err() {
                        return Colour::Srgb;
                    }
                }
                bytes.truncate(n as usize);
                // Only an RGB profile describes the BGRA pixels: a CMYK or grey one described the file's own
                // samples, which the format converter has already turned into RGB.
                if bytes.get(16..20) != Some(b"RGB ") {
                    return Colour::Srgb;
                }
                Colour::Icc(std::sync::Arc::new(bytes))
            }
            Err(_) => Colour::Srgb,
        }
    }
}

unsafe fn finish_srgb(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, straight: IWICBitmapSource, profile: IWICColorContext) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let srgb = f.CreateColorContext()?;
        srgb.InitializeFromExifColorSpace(1)?;
        let t = f.CreateColorTransformer()?;
        if !has_alpha(f, frame) {
            if t.Initialize(&straight, &profile, &srgb, &GUID_WICPixelFormat32bppBGR).is_ok() {
                if let Ok(out) = convert(f, &t.into(), &GUID_WICPixelFormat32bppPBGRA).and_then(|s| copy_all(&s)) {
                    return Ok(out);
                }
            }
            return copy_all(&convert(f, &straight, &GUID_WICPixelFormat32bppPBGRA)?);
        }
        let cached: IWICBitmapSource = f.CreateBitmapFromSource(&straight, WICBitmapCacheOnLoad)?.into();
        let (w, h, alpha) = copy_all(&cached)?;
        let mut px = match t.Initialize(&cached, &profile, &srgb, &GUID_WICPixelFormat32bppBGRA) {
            Ok(()) => copy_all(&t.into()).map(|(_, _, p)| p).unwrap_or_else(|_| alpha.clone()),
            Err(_) => alpha.clone(),
        };
        for (p, a) in px.chunks_exact_mut(4).zip(alpha.chunks_exact(4)) {
            let a = a[3] as u32;
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
            p[3] = a as u8;
        }
        Ok((w, h, px))
    }
}

/// Premultiplied BGRA (`w` x `h`) that `icc` describes, made ready for the space the thread decodes for, as `finish` does
/// for WIC's own decodes: left as it is with its profile named, else converted to sRGB.
pub(super) fn with_profile(f: &IWICImagingFactory, px: Vec<u8>, w: u32, h: u32, icc: Option<&[u8]>) -> (Vec<u8>, Colour) {
    let Some(icc) = icc.filter(|p| p.get(16..20) == Some(b"RGB ") && !super::hdr::icc_is_srgb(p)) else { return (px, Colour::Srgb) };
    if super::target() != crate::colour::Space::Srgb {
        return (px, Colour::Icc(std::sync::Arc::new(icc.to_vec())));
    }
    (to_srgb(f, px, w, h, icc), Colour::Srgb)
}

/// Premultiplied BGRA from the space of RGB profile `icc` to sRGB (as it was, should Windows refuse the profile).
pub(super) fn to_srgb(f: &IWICImagingFactory, mut px: Vec<u8>, w: u32, h: u32, icc: &[u8]) -> Vec<u8> {
    let run = |px: &[u8]| -> Result<Vec<u8>> {
        unsafe {
            let from = f.CreateColorContext()?;
            from.InitializeFromMemory(icc)?;
            let srgb = f.CreateColorContext()?;
            srgb.InitializeFromExifColorSpace(1)?;
            let t = f.CreateColorTransformer()?;
            t.Initialize(&f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGR, w * 4, px)?, &from, &srgb, &GUID_WICPixelFormat32bppBGR)?;
            copy_all(&t.into()).map(|(_, _, p)| p)
        }
    };
    let alpha: Option<Vec<u8>> = px.chunks_exact(4).any(|p| p[3] < 255).then(|| px.chunks_exact(4).map(|p| p[3]).collect());
    if alpha.is_some() {
        for p in px.chunks_exact_mut(4).filter(|p| p[3] > 0 && p[3] < 255) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let mut out = run(&px).unwrap_or(px);
    for (i, p) in out.chunks_exact_mut(4).enumerate() {
        let a = alpha.as_ref().map_or(255, |a| a[i]);
        if a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * a as u32 + 127) / 255) as u8;
            }
        }
        p[3] = a;
    }
    out
}

/// A picture with more than 8 bits a channel (a 16-bit PNG or TIFF), whole and upright, as premultiplied BGRA of 16 bits,
/// with its RGB profile; None for any other, or one whose colours only the 8-bit decode converts (CMYK, Adobe RGB
/// named by EXIF alone).
pub fn decode_deep(f: &IWICImagingFactory, path: &Path) -> Option<(Vec<u16>, u32, u32, Option<Vec<u8>>)> {
    unsafe {
        let dec = open(f, &Source::File(path)).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let fmt = frame.GetPixelFormat().ok()?;
        if is_float(f, &frame) || is_cmyk(&fmt) || channel_depth(&f.CreateComponentInfo(&fmt).ok()?.cast().ok()?)? <= 8 {
            return None;
        }
        let icc = match color_profile(f, &frame).map(|c| describe(&c)) {
            None => None,
            Some(Colour::Icc(b)) => Some(b.to_vec()),
            Some(_) => return None,
        };
        let src = convert(f, &frame.clone().into(), &GUID_WICPixelFormat64bppRGBA).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        src.GetSize(&mut w, &mut h).ok()?;
        if w > super::MAX_EDGE || h > super::MAX_EDGE {
            return None;
        }
        // (By rows: a picture can be over the 4 GB one copy takes.)
        let mut px = vec![[0u16; 4]; w as usize * h as usize];
        for (y, row) in px.chunks_exact_mut(w as usize).enumerate() {
            let r = WICRect { X: 0, Y: y as i32, Width: w as i32, Height: 1 };
            src.CopyPixels(&r, w * 8, std::slice::from_raw_parts_mut(row.as_mut_ptr() as *mut u8, w as usize * 8)).ok()?;
        }
        for p in &mut px {
            let a = p[3] as u32;
            let m = |v: u16| ((v as u32 * a + 32767) / 65535) as u16;
            *p = [m(p[2]), m(p[1]), m(p[0]), p[3]];
        }
        let o = frame.GetMetadataQueryReader().ok().map_or(1, |r| read_orientation(&r));
        let (px, w, h) = if o == 1 { (px, w, h) } else { super::orient(&px, w, h, o) };
        Some((px.into_flattened(), w, h, icc))
    }
}

/// How many pictures (a TIFF's pages) the file holds.
pub fn frame_count(f: &IWICImagingFactory, path: &Path) -> u32 {
    unsafe { open(f, &Source::File(path)).and_then(|d| d.GetFrameCount()).unwrap_or(1) }
}

/// The stored size of the picture `src` reads.
pub(super) fn size_of(f: &IWICImagingFactory, src: &Source) -> Option<(u32, u32)> {
    unsafe {
        let (mut w, mut h) = (0, 0);
        open(f, src).ok()?.GetFrame(0).ok()?.GetSize(&mut w, &mut h).ok()?;
        Some((w, h))
    }
}

/// The file's dots per inch as the picture is shown (across, down).
pub fn resolution(f: &IWICImagingFactory, path: &Path) -> Option<(f64, f64)> {
    unsafe {
        let frame = open(f, &Source::File(path)).ok()?.GetFrame(0).ok()?;
        let (mut x, mut y) = (0.0, 0.0);
        frame.GetResolution(&mut x, &mut y).ok()?;
        let o = frame.GetMetadataQueryReader().ok().map_or(1, |r| read_orientation(&r));
        (x >= 1.0 && y >= 1.0).then_some(if o >= 5 { (y, x) } else { (x, y) })
    }
}

/// Writes the TIFF `out`: the picture in `first` with profile `icc`, then the pages of `others` after its first, each in
/// its own pixel format with its own size, profile and metadata.
pub fn assemble_tiff(f: &IWICImagingFactory, first: &Path, others: Option<&Path>, icc: Option<&[u8]>, out: &Path) -> Result<()> {
    unsafe {
        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(out.as_os_str()), windows::Win32::Foundation::GENERIC_WRITE.0)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatTiff, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let add = |src: &IWICBitmapFrameDecode, context: Option<IWICColorContext>| -> Result<()> {
            let (mut to, mut options) = (None, None);
            enc.CreateNewFrame(&mut to, &mut options)?;
            let to = to.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
            to.Initialize(options.as_ref())?;
            let (mut w, mut h) = (0, 0);
            src.GetSize(&mut w, &mut h)?;
            to.SetSize(w, h)?;
            let mut fmt = src.GetPixelFormat()?;
            to.SetPixelFormat(&mut fmt)?;
            let (mut x, mut y) = (0.0, 0.0);
            if src.GetResolution(&mut x, &mut y).is_ok() {
                to.SetResolution(x, y)?;
            }
            let palette = f.CreatePalette()?;
            if src.CopyPalette(&palette).is_ok() {
                let _ = to.SetPalette(&palette);
            }
            if let (Ok(r), Ok(w)) = (src.cast::<IWICMetadataBlockReader>(), to.cast::<IWICMetadataBlockWriter>()) {
                let _ = w.InitializeFromBlockReader(&r);
            }
            if let Some(c) = context {
                to.SetColorContexts(&[Some(c)])?;
            }
            to.WriteSource(src, std::ptr::null())?;
            to.Commit()
        };
        let context = match icc {
            Some(b) => {
                let c = f.CreateColorContext()?;
                c.InitializeFromMemory(b)?;
                Some(c)
            }
            None => None,
        };
        add(&open(f, &Source::File(first))?.GetFrame(0)?, context)?;
        if let Some(p) = others {
            let dec = open(f, &Source::File(p))?;
            for i in 1..dec.GetFrameCount()? {
                let page = dec.GetFrame(i)?;
                let context = color_context(f, &page).filter(|c| c.GetType().is_ok_and(|t| t == WICColorContextProfile));
                add(&page, context)?;
            }
        }
        enc.Commit()
    }
}

/// The decoder's own reduced-size decode (JPEG's DCT scaling: 1/2, 1/4, 1/8) to the smallest size that is
/// still at least `sw × sh`, so a 24 MP JPEG shown at 1000 px wide never decodes all 24 MP. `None` when the
/// codec can't, in which case the scaler works from the full-size frame.
unsafe fn prescale(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, w: u32, h: u32, sw: u32, sh: u32) -> Option<IWICBitmapSource> {
    unsafe {
        let st = frame.cast::<IWICBitmapSourceTransform>().ok()?;
        let (mut cw, mut ch) = (sw, sh);
        st.GetClosestSize(&mut cw, &mut ch).ok()?;
        if cw < sw || ch < sh || cw >= w || ch >= h {
            return None;
        }
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        st.GetClosestPixelFormat(&mut fmt).ok()?;
        let info = f.CreateComponentInfo(&fmt).ok()?.cast::<IWICPixelFormatInfo>().ok()?;
        let bpp = info.GetBitsPerPixel().ok()?;
        let stride = (cw * bpp).div_ceil(32) * 4;
        let mut buf = vec![0u8; (stride * ch) as usize];
        st.CopyPixels(std::ptr::null(), cw, ch, &fmt, WICBitmapTransformRotate0, stride, &mut buf).ok()?;
        let bmp = f.CreateBitmapFromMemory(cw, ch, &fmt, stride, &buf).ok()?;
        Some(bmp.into())
    }
}

/// Where WIC reads from, and with which decoder.
pub enum Source<'a> {
    /// WIC picks the decoder from the content.
    File(&'a Path),
    /// This decoder (CLSID) and no other: camera RAW, where an inbox codec that only returns the embedded
    /// preview is registered ahead of the real one.
    FileWith(&'a Path, GUID),
    /// Bytes already in memory (patched cursors).
    Memory(&'a [u8]),
}

/// CLSID of the Microsoft Raw Image Extension decoder (Store, libraw-based). Windows also ships an inbox
/// "DNG Decoder" registered ahead of it for .dng that returns only the embedded preview (960x720 for a
/// 12 MP DJI file), so camera RAW asks for this codec by id.
pub const RAW_IMAGE_DECODER: GUID = GUID::from_u128(0x41945702_8302_44a6_9445_ac98e8afa086);

unsafe fn open(f: &IWICImagingFactory, src: &Source) -> Result<IWICBitmapDecoder> {
    unsafe {
        match src {
            Source::File(path) => {
                f.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            }
            Source::FileWith(path, clsid) => {
                let dec: IWICBitmapDecoder = CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER)?;
                let stream = f.CreateStream()?;
                stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_READ.0)?;
                dec.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
                Ok(dec)
            }
            Source::Memory(bytes) => {
                let stream = f.CreateStream()?;
                stream.InitializeFromMemory(bytes)?;
                f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            }
        }
    }
}

/// The decoder's embedded preview, if it has the frame's aspect ratio and at least the target size.
unsafe fn usable_preview(dec: &IWICBitmapDecoder, w: u32, h: u32, sw: u32, sh: u32) -> Option<IWICBitmapSource> {
    unsafe {
        let p = dec.GetPreview().ok()?;
        let (mut pw, mut ph) = (0u32, 0u32);
        p.GetSize(&mut pw, &mut ph).ok()?;
        let same_aspect = ((pw as f64 / ph as f64) - (w as f64 / h as f64)).abs() < 0.02;
        crate::trace::mark(format!("RAW preview {pw}x{ph} for {sw}x{sh} (sensor {w}x{h})"));
        (same_aspect && pw >= sw && ph >= sh).then_some(p)
    }
}

/// Scale factor that fits `w × h` inside the box without upscaling; `(0, 0)` = full size.
pub fn fit_scale(w: u32, h: u32, box_w: u32, box_h: u32) -> f64 {
    if box_w == 0 || box_h == 0 {
        1.0
    } else {
        (box_w as f64 / w as f64).min(box_h as f64 / h as f64).min(1.0)
    }
}

pub fn decode(f: &IWICImagingFactory, source: Source, box_w: u32, box_h: u32) -> Result<Decoded> {
    let (d, from_preview) = decode_with(f, &source, box_w, box_h, true)?;
    // Some cameras embed a linear, un-rendered thumbnail as the "preview" (a Mamiya ZD's averages 12/255
    // where the real image averages 115). A near-black preview is never what the photo looks like.
    if from_preview && mean_luma(&d.frames[0].pixels) < 26 {
        crate::trace::mark("RAW preview is near-black; decoding the sensor data instead");
        return decode_with(f, &source, box_w, box_h, false).map(|(d, _)| d);
    }
    Ok(d)
}

fn mean_luma(px: &[u8]) -> u64 {
    let n = (px.len() / 4).max(1) as u64;
    px.chunks_exact(4).map(|c| (c[0] as u64 + c[1] as u64 + c[2] as u64) / 3).sum::<u64>() / n
}

/// The frame a file is shown as: the first, but an icon's biggest (WIC lists an ICO's sizes smallest first
/// whatever the file's order, so icons showed at 16 x 16).
unsafe fn main_frame(dec: &IWICBitmapDecoder) -> Result<IWICBitmapFrameDecode> {
    unsafe {
        let first = dec.GetFrame(0)?;
        if dec.GetContainerFormat().ok() != Some(GUID_ContainerFormatIco) {
            return Ok(first);
        }
        let area = |fr: &IWICBitmapFrameDecode| {
            let (mut w, mut h) = (0u32, 0u32);
            let _ = fr.GetSize(&mut w, &mut h);
            w as u64 * h as u64
        };
        let mut best = (area(&first), first);
        for i in 1..dec.GetFrameCount().unwrap_or(1) {
            if let Ok(fr) = dec.GetFrame(i) {
                let a = area(&fr);
                if a > best.0 {
                    best = (a, fr);
                }
            }
        }
        Ok(best.1)
    }
}

fn decode_with(f: &IWICImagingFactory, source: &Source, box_w: u32, box_h: u32, allow_preview: bool) -> Result<(Decoded, bool)> {
    unsafe {
        let mut from_preview = false;
        let dec = open(f, source)?;
        let frame = main_frame(&dec)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;

        let reader = frame.GetMetadataQueryReader().ok();
        let orientation = reader.as_ref().map_or(1, |r| read_orientation(r));
        let taken = reader.as_ref().and_then(|r| read_taken(r));
        let (transform, swaps) = orientation_transform(orientation);
        let (ow, oh) = if swaps { (h, w) } else { (w, h) };

        // Scale factor from the oriented size; WIC scales before it rotates, so apply it to the raw size.
        let scale = fit_scale(ow, oh, box_w, box_h);
        let sw = ((w as f64 * scale).round() as u32).max(1);
        let sh = ((h as f64 * scale).round() as u32).max(1);

        // Float pixels (JPEG XR's scRGB, the format of Windows HDR screenshots) stay HDR on an HDR display and are
        // tone-mapped for any other (WIC's own conversion to 8 bits clips everything over 80 nits).
        if is_float(f, &frame) {
            let absolute = dec.GetContainerFormat().is_ok_and(|c| c == GUID_ContainerFormatWmp);
            return decode_float(f, &frame, w, h, orientation, box_w, box_h, absolute).map(|mut d| {
                d.taken = taken;
                (d, false)
            });
        }
        let mut src: IWICBitmapSource = frame.clone().into();
        // Camera RAW: a full sensor decode can take seconds (8.7 s for a 16 MP Hasselblad 3FR through the Raw
        // Image Extension). Cameras embed a full-size JPEG preview; when it is big enough for the box, it is
        // what a fit view shows. Zooming past it asks for full resolution (box 0), which skips this.
        let raw = matches!(source, Source::FileWith(_, id) if *id == RAW_IMAGE_DECODER);
        if raw {
            if let Some(p) = usable_preview(&dec, w, h, sw, sh).filter(|_| box_w > 0 && allow_preview) {
                src = p;
                from_preview = true;
            } else if let Some(pre) = (sw != w || sh != h).then(|| prescale(f, &frame, w, h, sw, sh)).flatten() {
                // The codec's own reduced decode (a half-size demosaic), when it has one for this box.
                src = pre;
            } else {
                // The RAW codec re-runs its decode for every CopyPixels strip the scaler asks for (8 s for a
                // 16 MP Hasselblad file); pull the frame once into memory and scale from that.
                src = f.CreateBitmapFromSource(&src, WICBitmapCacheOnLoad)?.into();
            }
        }
        // (A RAW's source is settled above: `prescale` here would decode the sensor data again, over the
        // preview or the frame already in memory.)
        if sw != w || sh != h {
            // HEIF's own scaled decode (the HEVC/AV1 extensions' source transform) is quick to half size and below
            // but slow above it: an iPhone photo to 1536 x 2048 took 425 ms, whole took 175. Above half, decode it
            // whole once, as BGRA (cached in its own pixel format it took 423 ms), and scale that: 206 ms.
            let heif = !from_preview && dec.GetContainerFormat().is_ok_and(|c| c == GUID_ContainerFormatHeif);
            if heif && sw * 2 > w {
                src = f.CreateBitmapFromSource(&convert(f, &src, &GUID_WICPixelFormat32bppBGRA)?, WICBitmapCacheOnLoad)?.into();
            } else if let Some(pre) = (!raw).then(|| prescale(f, &frame, w, h, sw, sh)).flatten() {
                src = pre;
            }
            let (mut pw, mut ph) = (0u32, 0u32);
            src.GetSize(&mut pw, &mut ph)?;
            if pw != sw || ph != sh {
                let scaler = f.CreateBitmapScaler()?;
                scaler.Initialize(&src, sw, sh, WICBitmapInterpolationModeHighQualityCubic)?;
                src = scaler.into();
            }
        }
        if transform != WICBitmapTransformRotate0 {
            // The flip-rotator reads its source in columns (or bottom-up), and each of those small reads re-runs
            // the scaler and the JPEG decode beneath it: a 2.5 MP portrait phone photo took 6.6 s. Pull the
            // scaled pixels into memory once and turn those.
            src = f.CreateBitmapFromSource(&src, WICBitmapCacheOnLoad)?.into();
            let rot = f.CreateBitmapFlipRotator()?;
            rot.Initialize(&src, transform)?;
            src = rot.into();
        }
        let straight = convert(f, &src, &GUID_WICPixelFormat32bppBGRA)?;
        let (dw, dh, pixels, colour) = finish(f, &frame, straight)?;
        let mut d = Decoded::still(dw, dh, pixels, ow, oh, taken);
        d.colour = colour;
        Ok((d, from_preview))
    }
}

/// Whether the frame's pixels are floating or fixed point (HDR-capable) rather than integers.
unsafe fn is_float(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> bool {
    unsafe {
        let Ok(fmt) = frame.GetPixelFormat() else { return false };
        let Ok(info) = f.CreateComponentInfo(&fmt).and_then(|i| i.cast::<IWICPixelFormatInfo2>()) else { return false };
        matches!(info.GetNumericRepresentation(), Ok(r) if r == WICPixelFormatNumericRepresentationFloat || r == WICPixelFormatNumericRepresentationFixed)
    }
}

/// A float frame as an HDR decode: linear, scRGB's primaries; `absolute` when 1.0 means 80 nits (JPEG XR's
/// scRGB) rather than SDR white.
#[allow(clippy::too_many_arguments)]
unsafe fn decode_float(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, w: u32, h: u32, orientation: u16, box_w: u32, box_h: u32, absolute: bool) -> Result<Decoded> {
    unsafe {
        let conv = convert(f, &frame.clone().into(), &GUID_WICPixelFormat128bppRGBAFloat)?;
        let mut buf = vec![0f32; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 16, std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 4))?;
        let clean = |v: f32| if v.is_nan() { 0.0 } else { v };
        let rgb: Vec<[f32; 3]> = buf.chunks_exact(4).map(|p| [clean(p[0]), clean(p[1]), clean(p[2])]).collect();
        let alpha: Vec<f32> = buf.chunks_exact(4).map(|p| if p[3].is_nan() { 1.0 } else { p[3].clamp(0.0, 1.0) }).collect();
        let (rgb, alpha, w, h) = if orientation == 1 {
            (rgb, alpha, w, h)
        } else {
            let (rgb, ow, oh) = super::orient(&rgb, w, h, orientation);
            (rgb, super::orient(&alpha, w, h, orientation).0, ow, oh)
        };
        let opaque = alpha.iter().all(|&a| a >= 1.0);
        Ok(super::hdr::decoded(rgb, (!opaque).then_some(alpha), w, h, box_w, box_h, absolute, "float pixels"))
    }
}

/// The EXIF orientation of the image `src` reads (1 = upright, also when it has none).
pub fn orientation_of(f: &IWICImagingFactory, src: &Source) -> u16 {
    unsafe {
        let Ok(dec) = open(f, src) else { return 1 };
        let Ok(frame) = dec.GetFrame(0) else { return 1 };
        frame.GetMetadataQueryReader().ok().map_or(1, |r| read_orientation(&r))
    }
}

/// When the photo was taken, where Windows opens the file.
pub(super) fn taken_of(f: &IWICImagingFactory, path: &Path) -> Option<FILETIME> {
    unsafe { read_taken(&open(f, &Source::File(path)).ok()?.GetFrame(0).ok()?.GetMetadataQueryReader().ok()?) }
}

/// The file's EXIF orientation (1 = upright, also when it has none).
pub fn orientation(f: &IWICImagingFactory, path: &Path) -> u16 {
    unsafe {
        let Ok(dec) = open(f, &Source::File(path)) else { return 1 };
        let Ok(frame) = dec.GetFrame(0) else { return 1 };
        frame.GetMetadataQueryReader().ok().map_or(1, |r| read_orientation(&r))
    }
}

/// The info card's Image group for a file WIC reads: its pixel format ("8-bit RGB", "16-bit RGB with alpha",
/// "Indexed, 256 colours"), colour profile by name, resolution and frame count; and its size as shown (EXIF
/// orientation applied), for a selection's summary. Its own factory: it runs on the info card's threads.
pub fn facts(path: &Path) -> (Vec<(&'static str, String)>, Option<(u32, u32)>) {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    let mut out = Vec::new();
    let mut dims = None;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(f) = CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) else { return (out, dims) };
        let Ok(dec) = open(&f, &Source::File(path)) else { return (out, dims) };
        let Ok(frame) = main_frame(&dec) else { return (out, dims) };
        let (mut w, mut h) = (0u32, 0u32);
        if frame.GetSize(&mut w, &mut h).is_ok() && w > 0 && h > 0 {
            let o = frame.GetMetadataQueryReader().ok().map_or(1, |r| read_orientation(&r));
            dims = Some(if (5..=8).contains(&o) { (h, w) } else { (w, h) });
        }
        if let Some(p) = pixel_format(&f, &frame) {
            out.push(("Pixel format", p));
        }
        if let Some(p) = profile_name(&f, &frame) {
            out.push(("Colour profile", p));
        }
        let (mut dx, mut dy) = (0.0f64, 0.0f64);
        if frame.GetResolution(&mut dx, &mut dy).is_ok() && dx > 0.0 && dy > 0.0 {
            let (dx, dy) = (dx.round() as u32, dy.round() as u32);
            out.push(("Resolution", if dx == dy { format!("{dx} dpi") } else { format!("{dx} \u{d7} {dy} dpi") }));
        }
        if let Ok(n) = dec.GetFrameCount() {
            if n > 1 {
                out.push(("Frames", n.to_string()));
            }
        }
    }
    (out, dims)
}

fn is_cmyk(fmt: &GUID) -> bool {
    [GUID_WICPixelFormat32bppCMYK, GUID_WICPixelFormat64bppCMYK, GUID_WICPixelFormat40bppCMYKAlpha, GUID_WICPixelFormat80bppCMYKAlpha].contains(fmt)
}

/// The bits of a format's first channel (dividing the pixel's bits by its channels counts padding: 32-bit BGR, which
/// HEIC and AVIF come as, said 10).
unsafe fn channel_depth(info: &IWICPixelFormatInfo) -> Option<u32> {
    let (mut mask, mut n) = ([0u8; 32], 0u32);
    unsafe { info.GetChannelMask(0, &mut mask, &mut n) }.ok()?;
    Some(mask[..(n as usize).min(mask.len())].iter().map(|b| b.count_ones()).sum()).filter(|d| *d > 0)
}

/// How the decoder's own pixels are laid out, worded.
unsafe fn pixel_format(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<String> {
    unsafe {
        let fmt = frame.GetPixelFormat().ok()?;
        let info = f.CreateComponentInfo(&fmt).ok()?.cast::<IWICPixelFormatInfo2>().ok()?;
        let bpp = info.GetBitsPerPixel().ok()?;
        let channels = info.GetChannelCount().ok()?.max(1);
        let alpha = info.SupportsTransparency().is_ok_and(|b| b.as_bool());
        let float = info.GetNumericRepresentation().ok() == Some(WICPixelFormatNumericRepresentationFloat);
        let indexed = info.GetNumericRepresentation().ok() == Some(WICPixelFormatNumericRepresentationIndexed);
        if indexed {
            return Some(format!("Indexed, {} colours{}", 1u32 << bpp.min(16), if alpha { ", with transparency" } else { "" }));
        }
        let depth = channel_depth(&info.cast().ok()?).unwrap_or(bpp / channels);
        let colour = match (is_cmyk(&fmt), channels - alpha as u32) {
            (true, _) => "CMYK",
            (_, 1) => "greyscale",
            _ => "RGB",
        };
        let kind = if float { format!("{depth}-bit float") } else if depth == 1 { "1-bit".to_string() } else { format!("{depth}-bit") };
        Some(format!("{kind} {colour}{}", if alpha { " with alpha" } else { "" }))
    }
}

/// The frame's colour profile by the name it gives itself ("Display P3"), or the EXIF colour space it names.
unsafe fn profile_name(f: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<String> {
    unsafe {
        let ctx = color_context(f, frame)?;
        if ctx.GetType().ok()? == WICColorContextExifColorSpace {
            return match ctx.GetExifColorSpace().ok()? {
                1 => Some("sRGB".into()),
                2 => Some("Adobe RGB".into()),
                _ => None,
            };
        }
        // A real buffer: the empty-slice size query passes a dangling pointer WIC refuses (see `describe`).
        let mut bytes = vec![0u8; 64 << 10];
        let mut n = 0u32;
        if ctx.GetProfileBytes(&mut bytes, &mut n).is_err() {
            if n as usize <= bytes.len() {
                return None;
            }
            bytes.resize(n as usize, 0);
            ctx.GetProfileBytes(&mut bytes, &mut n).ok()?;
        }
        bytes.truncate(n as usize);
        icc_name(&bytes)
    }
}

/// An ICC profile's description tag: `desc` (v2, ASCII) or `mluc` (v4, UTF-16BE, the first record).
pub fn icc_name(p: &[u8]) -> Option<String> {
    let be32 = |at: usize| p.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let count = be32(128)?;
    for i in 0..count.min(256) {
        let e = 132 + i * 12;
        if p.get(e..e + 4)? != b"desc" {
            continue;
        }
        let (off, size) = (be32(e + 4)?, be32(e + 8)?);
        let tag = p.get(off..off + size)?;
        let text = match tag.get(..4)? {
            b"desc" => {
                let n = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
                String::from_utf8_lossy(tag.get(12..12 + n)?).trim_end_matches('\0').to_string()
            }
            b"mluc" => {
                let len = u32::from_be_bytes(tag.get(20..24)?.try_into().ok()?) as usize;
                let at = u32::from_be_bytes(tag.get(24..28)?.try_into().ok()?) as usize;
                let units: Vec<u16> = tag.get(at..at + len)?.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&units).trim_end_matches('\0').to_string()
            }
            _ => return None,
        };
        let text = text.trim().to_string();
        return (!text.is_empty()).then_some(text);
    }
    None
}

#[cfg(test)]
mod icc_tests {
    use super::icc_name;

    /// A header, one tag-table entry pointing at `tag`.
    fn profile(tag: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p.extend(1u32.to_be_bytes());
        p.extend(b"desc");
        p.extend((144u32).to_be_bytes());
        p.extend((tag.len() as u32).to_be_bytes());
        p.extend(tag);
        p
    }

    #[test]
    fn names_v2_and_v4_profiles() {
        let mut v2 = b"desc\0\0\0\0".to_vec();
        v2.extend(12u32.to_be_bytes());
        v2.extend(b"sRGB IEC61966\0");
        assert_eq!(icc_name(&profile(&v2)).as_deref(), Some("sRGB IEC6196"));
        let text: Vec<u8> = "Display P3".encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        let mut v4 = b"mluc\0\0\0\0".to_vec();
        v4.extend(1u32.to_be_bytes());
        v4.extend(12u32.to_be_bytes());
        v4.extend(b"enUS");
        v4.extend((text.len() as u32).to_be_bytes());
        v4.extend(28u32.to_be_bytes());
        v4.extend(&text);
        assert_eq!(icc_name(&profile(&v4)).as_deref(), Some("Display P3"));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn factory() -> IWICImagingFactory {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    /// The files here are in a folder of the test's own.
    pub(crate) fn folder(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("looker-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A 4 x 2 float TIFF with orientation 6.
    #[test]
    fn float_pictures_come_upright() {
        let mut b = b"II*\0\x08\0\0\0".to_vec();
        let after = 8 + 2 + 11 * 12 + 4u32;
        let entries: [(u16, u16, u32, u32); 11] = [
            (256, 3, 1, 4),
            (257, 3, 1, 2),
            (258, 3, 3, after),
            (259, 3, 1, 1),
            (262, 3, 1, 2),
            (273, 4, 1, after + 12),
            (274, 3, 1, 6),
            (277, 3, 1, 3),
            (278, 3, 1, 2),
            (279, 4, 1, 96),
            (339, 3, 3, after + 6),
        ];
        b.extend((entries.len() as u16).to_le_bytes());
        for (t, k, n, v) in entries {
            b.extend(t.to_le_bytes());
            b.extend(k.to_le_bytes());
            b.extend(n.to_le_bytes());
            b.extend(v.to_le_bytes());
        }
        b.extend([0; 4]);
        for v in [32u16, 32, 32, 3, 3, 3] {
            b.extend(v.to_le_bytes());
        }
        for i in 0..24 {
            b.extend(if i < 3 { 1.0f32 } else { 0.0 }.to_le_bytes());
        }
        let d = folder("float");
        let p = d.join("f.tif");
        std::fs::write(&p, &b).unwrap();
        let r = decode(&factory(), Source::File(&p), 0, 0).unwrap();
        // The white pixel, first in the file, is top right.
        assert_eq!((r.width, r.height), (2, 4));
        assert_eq!((r.frames[0].pixels[0], r.frames[0].pixels[4]), (0, 255));
        let _ = std::fs::remove_dir_all(d);
    }

    /// 32-bit BGR has 8 bits a channel, and an icon is as big as its biggest size.
    #[test]
    fn the_card_says_what_the_picture_is() {
        let d = folder("facts");
        let mut b = b"BM".to_vec();
        b.extend((54u32 + 64).to_le_bytes());
        b.extend([0; 4]);
        b.extend(54u32.to_le_bytes());
        b.extend(40u32.to_le_bytes());
        b.extend(4u32.to_le_bytes());
        b.extend(4u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(32u16.to_le_bytes());
        b.extend([0; 24]);
        b.extend([90u8; 64]);
        let p = d.join("x.bmp");
        std::fs::write(&p, &b).unwrap();
        assert_eq!(facts(&p).0[0], ("Pixel format", "8-bit RGB".to_string()));
        let png = d.join("s.png");
        image::RgbaImage::from_pixel(256, 256, image::Rgba([200, 10, 10, 255])).save(&png).unwrap();
        factory();
        let ico = crate::convert::convert(&png, crate::convert::Target::Ico).unwrap();
        assert_eq!(facts(&ico).1, Some((256, 256)));
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Writes premultiplied BGRA pixels as a PNG (straight alpha in the file).
pub fn save_png(f: &IWICImagingFactory, path: &Path, w: u32, h: u32, pbgra: &[u8]) -> Result<()> {
    unsafe {
        let bmp = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, pbgra)?;
        let straight = convert(f, &bmp.into(), &GUID_WICPixelFormat32bppBGRA)?;
        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), windows::Win32::Foundation::GENERIC_WRITE.0)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options = None;
        enc.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        frame.Initialize(options.as_ref())?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WriteSource(&straight, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()
    }
}

/// The tail every non-WIC decoder ends in: full-size straight RGBA in, the box-fitted premultiplied BGRA out
/// (WIC's high-quality cubic scaler, the same filter as the WIC path).
pub fn from_rgba(f: &IWICImagingFactory, rgba: &[u8], w: u32, h: u32, box_w: u32, box_h: u32) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let bmp = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppRGBA, w * 4, rgba)?;
        let mut src: IWICBitmapSource = bmp.into();
        let scale = fit_scale(w, h, box_w, box_h);
        let sw = ((w as f64 * scale).round() as u32).max(1);
        let sh = ((h as f64 * scale).round() as u32).max(1);
        if sw != w || sh != h {
            let scaler = f.CreateBitmapScaler()?;
            scaler.Initialize(&src, sw, sh, WICBitmapInterpolationModeHighQualityCubic)?;
            src = scaler.into();
        }
        copy_all(&convert(f, &src, &GUID_WICPixelFormat32bppPBGRA)?)
    }
}

/// Decodes a small asset (the app icon, a file type icon) at roughly `px` pixels: the ICO frame closest above it.
/// Every WIC object here is gone by the return (the pixels are copied out), so `bytes` need only live this long.
pub fn decode_icon(bytes: &[u8], px: u32) -> Result<Decoded> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)?;
        let stream = f.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let mut best: Option<(IWICBitmapFrameDecode, u32)> = None;
        for i in 0..dec.GetFrameCount()? {
            let fr = dec.GetFrame(i)?;
            let (mut w, mut h) = (0, 0);
            fr.GetSize(&mut w, &mut h)?;
            let better = match &best {
                None => true,
                Some((_, bw)) => (w >= px && (*bw < px || w < *bw)) || (*bw < px && w > *bw),
            };
            if better {
                best = Some((fr, w));
            }
        }
        let (frame, w) = best.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let mut src: IWICBitmapSource = frame.into();
        if w != px {
            let scaler = f.CreateBitmapScaler()?;
            scaler.Initialize(&src, px, px, WICBitmapInterpolationModeHighQualityCubic)?;
            src = scaler.into();
        }
        let pre = f.CreateFormatConverter()?;
        pre.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut pixels = vec![0u8; (px * px * 4) as usize];
        pre.CopyPixels(std::ptr::null(), px * 4, &mut pixels)?;
        Ok(Decoded::still(px, px, pixels, px, px, None))
    }
}
