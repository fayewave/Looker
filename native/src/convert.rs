//! Convert to ▸ (3.1.144.0): a picture written again in another format, beside the original
//! with the same name and the new extension ("photo.heic" -> "photo.jpg", "photo (2).jpg" when that's taken); the
//! original is left as it is. Any still Looker reads is a source: it's decoded at full size (upright, in a decode
//! host like every other full-size read), then written by
//! - Windows' own encoders (WinRT `BitmapEncoder`, photoedit.rs's `encode`): JPEG, PNG, TIFF, BMP, JPEG XR, with
//!   the date taken, camera and words carried over as far as the format holds them, and an RGB colour profile kept
//!   in JPEG and PNG (photoedit's `embed_icc`), else converted to sRGB;
//! - libwebp (imaging/webp.rs): WebP, lossy at 90 (lossless from graphics formats: PNG, GIF, BMP, ICO, QOI);
//! - libavif + libaom (imaging/avif.rs `encode`): AVIF at quality 80;
//! - the image crate: GIF (one frame, NeuQuant palette), ICO (256, 48, 32 and 16, squared), TGA, QOI, PPM.
//! Formats without transparency (JPEG, BMP, PPM) get it flattened onto white. An animation gives its first frame.
//! Each file is written to a hidden temp beside it first and renamed into place once whole.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageEncoder};

use crate::photoedit::Pixels;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Jpeg,
    Png,
    Webp,
    Avif,
    Tiff,
    Gif,
    Bmp,
    Ico,
    Jxr,
    Tga,
    Qoi,
    Ppm,
}

impl Target {
    /// The menu's first rows.
    pub const MAIN: [Target; 7] = [Target::Jpeg, Target::Png, Target::Webp, Target::Avif, Target::Tiff, Target::Gif, Target::Bmp];
    /// Its "More formats" submenu.
    pub const MORE: [Target; 5] = [Target::Ico, Target::Jxr, Target::Tga, Target::Qoi, Target::Ppm];

    /// The extension written.
    pub fn ext(self) -> &'static str {
        match self {
            Target::Jpeg => "jpg",
            Target::Png => "png",
            Target::Webp => "webp",
            Target::Avif => "avif",
            Target::Tiff => "tif",
            Target::Gif => "gif",
            Target::Bmp => "bmp",
            Target::Ico => "ico",
            Target::Jxr => "jxr",
            Target::Tga => "tga",
            Target::Qoi => "qoi",
            Target::Ppm => "ppm",
        }
    }

    /// The menu's label: the format's usual name.
    pub fn label(self) -> &'static str {
        match self {
            Target::Jpeg => "JPG",
            Target::Png => "PNG",
            Target::Webp => "WebP",
            Target::Avif => "AVIF",
            Target::Tiff => "TIFF",
            Target::Gif => "GIF",
            Target::Bmp => "BMP",
            Target::Ico => "ICO (icon)",
            Target::Jxr => "JPEG XR",
            Target::Tga => "TGA",
            Target::Qoi => "QOI",
            Target::Ppm => "PPM",
        }
    }

    /// The format a file already is, by its extension.
    pub fn of_path(path: &Path) -> Option<Target> {
        let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
        Some(match ext.as_str() {
            "jpg" | "jpeg" | "jpe" | "jfif" => Target::Jpeg,
            "png" => Target::Png,
            "webp" => Target::Webp,
            "avif" => Target::Avif,
            "tif" | "tiff" => Target::Tiff,
            "gif" => Target::Gif,
            "bmp" | "dib" => Target::Bmp,
            "ico" => Target::Ico,
            "jxr" | "wdp" | "hdp" => Target::Jxr,
            "tga" => Target::Tga,
            "qoi" => Target::Qoi,
            "ppm" | "pnm" => Target::Ppm,
            _ => return None,
        })
    }

    /// Whether the format can hold transparency (else it's flattened onto white).
    fn has_alpha(self) -> bool {
        !matches!(self, Target::Jpeg | Target::Bmp | Target::Ppm)
    }

    /// Whether a colour profile is kept in the file written (photoedit's `embed_icc`).
    fn keeps_icc(self) -> bool {
        matches!(self, Target::Jpeg | Target::Png)
    }
}

/// Where `src` converted to `t` goes: beside it, "name.ext", or "name (2).ext"... when that's taken.
pub fn target_path(src: &Path, t: Target) -> PathBuf {
    let dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "picture".into());
    let first = dir.join(format!("{stem}.{}", t.ext()));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem} ({n}).{}", t.ext()))).find(|p| !p.exists()).unwrap()
}

/// Converts `src` to `t`: the file written.
pub fn convert(src: &Path, t: Target) -> Result<PathBuf, String> {
    let (img, icc) = if t.keeps_icc() {
        crate::fileops::full_image_own_space(src)
    } else {
        crate::fileops::full_image(src, 0).map(|i| (i, None))
    }
    .ok_or("couldn't read the picture")?;
    let (w, h) = (img.width, img.height);
    let mut px = img.pixels;
    if !t.has_alpha() {
        flatten_white(&mut px);
    }
    let px = Pixels::Eight(px);
    let out = target_path(src, t);
    let name = out.file_name().ok_or("no file name")?.to_string_lossy().into_owned();
    let temp = out.with_file_name(format!(".{name}.looker.tmp"));
    let r = (|| -> Result<(), String> {
        std::fs::File::create(&temp).map_err(|e| e.to_string())?;
        if let Some(id) = wic_encoder(t) {
            crate::photoedit::encode(src, &temp, id, &px, w, h, false)?;
            if let Some(icc) = &icc {
                let bytes = std::fs::read(&temp).map_err(|e| e.to_string())?;
                // A profile that can't be embedded leaves the file as written (sRGB values from then on would be
                // wrong, so read it again in sRGB).
                match crate::photoedit::embed_icc(&bytes, icc) {
                    Some(with) => std::fs::write(&temp, with).map_err(|e| e.to_string())?,
                    None => {
                        let img = crate::fileops::full_image(src, 0).ok_or("couldn't read the picture")?;
                        let mut px = img.pixels;
                        if !t.has_alpha() {
                            flatten_white(&mut px);
                        }
                        crate::photoedit::encode(src, &temp, id, &Pixels::Eight(px), img.width, img.height, false)?;
                    }
                }
            }
        } else {
            let Pixels::Eight(px) = &px else { unreachable!() };
            let bytes = encode_other(src, t, px, w, h)?;
            std::fs::write(&temp, bytes).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&temp, &out).map_err(|e| e.to_string())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    r.map(|()| out)
}

fn wic_encoder(t: Target) -> Option<windows::core::GUID> {
    use windows::Graphics::Imaging::BitmapEncoder;
    match t {
        Target::Jpeg => BitmapEncoder::JpegEncoderId().ok(),
        Target::Png => BitmapEncoder::PngEncoderId().ok(),
        Target::Tiff => BitmapEncoder::TiffEncoderId().ok(),
        Target::Bmp => BitmapEncoder::BmpEncoderId().ok(),
        Target::Jxr => BitmapEncoder::JpegXREncoderId().ok(),
        _ => None,
    }
}

/// The formats Windows has no encoder for.
fn encode_other(src: &Path, t: Target, px: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let e = |e: image::ImageError| e.to_string();
    let rgba = straight_rgba(px);
    let mut out = Vec::new();
    match t {
        Target::Webp => {
            let lossless = matches!(Target::of_path(src), Some(Target::Png | Target::Gif | Target::Bmp | Target::Ico | Target::Qoi));
            return crate::imaging::webp::encode(&rgba, w, h, if lossless { None } else { Some(90.0) });
        }
        Target::Avif => return crate::imaging::avif::encode(&rgba, w, h, 80),
        Target::Gif => {
            if w > 65535 || h > 65535 {
                return Err("GIF pictures can be at most 65,535 pixels across".into());
            }
            let mut enc = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 10);
            enc.encode(&rgba, w, h, ExtendedColorType::Rgba8).map_err(e)?;
        }
        Target::Ico => {
            let full = image::RgbaImage::from_raw(w, h, rgba).ok_or("no picture")?;
            let mut frames = Vec::new();
            for size in [256u32, 48, 32, 16] {
                let icon = square_icon(&full, size);
                frames.push(image::codecs::ico::IcoFrame::as_png(icon.as_raw(), size, size, ExtendedColorType::Rgba8).map_err(e)?);
            }
            image::codecs::ico::IcoEncoder::new(&mut out).encode_images(&frames).map_err(e)?;
        }
        Target::Tga => image::codecs::tga::TgaEncoder::new(&mut out).write_image(&rgba, w, h, ExtendedColorType::Rgba8).map_err(e)?,
        Target::Qoi => image::codecs::qoi::QoiEncoder::new(Cursor::new(&mut out)).write_image(&rgba, w, h, ExtendedColorType::Rgba8).map_err(e)?,
        Target::Ppm => {
            let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::codecs::pnm::PnmEncoder::new(&mut out)
                .with_subtype(image::codecs::pnm::PnmSubtype::Pixmap(image::codecs::pnm::SampleEncoding::Binary))
                .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
                .map_err(e)?
        }
        _ => return Err("no encoder".into()),
    }
    Ok(out)
}

/// `full` fitted into a `size` x `size` square (scaled down, never up past it; centred, transparent round it).
fn square_icon(full: &image::RgbaImage, size: u32) -> image::RgbaImage {
    let (w, h) = full.dimensions();
    let scale = (size as f32 / w.max(h) as f32).min(1.0);
    let (nw, nh) = (((w as f32 * scale).round() as u32).clamp(1, size), ((h as f32 * scale).round() as u32).clamp(1, size));
    let scaled = if (nw, nh) == (w, h) { full.clone() } else { image::imageops::resize(full, nw, nh, image::imageops::FilterType::Lanczos3) };
    let mut out = image::RgbaImage::new(size, size);
    image::imageops::overlay(&mut out, &scaled, ((size - nw) / 2) as i64, ((size - nh) / 2) as i64);
    out
}

/// Premultiplied BGRA laid on white, opaque.
fn flatten_white(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let k = 255 - p[3];
        p[0] = p[0].saturating_add(k);
        p[1] = p[1].saturating_add(k);
        p[2] = p[2].saturating_add(k);
        p[3] = 255;
    }
}

/// Premultiplied BGRA as straight RGBA.
fn straight_rgba(px: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len());
    for p in px.chunks_exact(4) {
        let a = p[3] as u32;
        let un = |c: u8| if a == 0 { 0 } else if a == 255 { c } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
        out.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), p[3]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_flatten_and_unpremultiply() {
        // Half-transparent red (premultiplied BGRA 0,0,128,128) and a clear pixel.
        let mut px = vec![0, 0, 128, 128, 0, 0, 0, 0];
        assert_eq!(straight_rgba(&px), vec![255, 0, 0, 128, 0, 0, 0, 0]);
        flatten_white(&mut px);
        assert_eq!(px, vec![127, 127, 255, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn names_beside_the_original() {
        let dir = std::env::temp_dir().join(format!("looker-convert-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("photo.heic");
        assert_eq!(target_path(&src, Target::Jpeg), dir.join("photo.jpg"));
        std::fs::write(dir.join("photo.jpg"), b"x").unwrap();
        assert_eq!(target_path(&src, Target::Jpeg), dir.join("photo (2).jpg"));
        assert_eq!(Target::of_path(Path::new("a.JPEG")), Some(Target::Jpeg));
        assert_eq!(Target::of_path(Path::new("a.heic")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_the_crate_formats() {
        // 3 x 2, a gradient with one see-through pixel (premultiplied BGRA).
        let mut px = Vec::new();
        for i in 0..6u8 {
            let a = if i == 4 { 100 } else { 255 };
            px.extend_from_slice(&[(i * 40).min(a), 90.min(a), 200.min(a), a]);
        }
        for t in [Target::Gif, Target::Ico, Target::Tga, Target::Qoi, Target::Ppm] {
            let bytes = encode_other(Path::new("x.png"), t, &px, 3, 2).unwrap();
            let fmt = match t {
                Target::Gif => image::ImageFormat::Gif,
                Target::Ico => image::ImageFormat::Ico,
                Target::Tga => image::ImageFormat::Tga,
                Target::Qoi => image::ImageFormat::Qoi,
                _ => image::ImageFormat::Pnm,
            };
            let back = image::load_from_memory_with_format(&bytes, fmt).unwrap();
            if t == Target::Ico {
                assert_eq!((back.width(), back.height()), (256, 256), "{t:?}");
            } else {
                assert_eq!((back.width(), back.height()), (3, 2), "{t:?}");
            }
        }
    }

    /// `LOOKER_CONVERT=<picture> [LOOKER_CONVERT_OUT=<dir>] cargo test -- --ignored --nocapture converts_to_every_format`
    /// (with `LOOKER_CODECS` for WebP and AVIF): a copy of the picture converted to every format, each read back.
    #[test]
    #[ignore]
    fn converts_to_every_format() {
        let src = PathBuf::from(std::env::var("LOOKER_CONVERT").expect("LOOKER_CONVERT"));
        let dir = std::env::var_os("LOOKER_CONVERT_OUT").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("looker-convert"));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join(src.file_name().unwrap());
        std::fs::copy(&src, &copy).unwrap();
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let orig = crate::fileops::full_image(&copy, 0).expect("source read");
        let mut bad = Vec::new();
        for t in Target::MAIN.into_iter().chain(Target::MORE) {
            if Target::of_path(&copy) == Some(t) {
                continue;
            }
            let start = std::time::Instant::now();
            match convert(&copy, t) {
                Ok(out) => {
                    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                    let back = crate::fileops::full_image(&out, 0);
                    // Mean difference per channel from the original (opaque pixels), when the size held.
                    let diff = back.as_ref().filter(|b| b.width == orig.width && b.height == orig.height).map(|b| {
                        let (mut sum, mut n) = (0u64, 0u64);
                        for (p, q) in orig.pixels.chunks_exact(4).zip(b.pixels.chunks_exact(4)).step_by(7) {
                            if p[3] == 255 {
                                sum += (0..3).map(|c| (p[c] as i32 - q[c] as i32).unsigned_abs() as u64).sum::<u64>();
                                n += 3;
                            }
                        }
                        sum as f64 / n.max(1) as f64
                    });
                    println!(
                        "{:10} {:>10} bytes {:>6} ms  read back: {}  mean difference {}",
                        t.label(),
                        size,
                        start.elapsed().as_millis(),
                        back.as_ref().map_or("FAILED".into(), |i| format!("{} x {}", i.width, i.height)),
                        diff.map_or("-".into(), |d| format!("{d:.2}"))
                    );
                    if diff.is_some_and(|d| d > 6.0) {
                        bad.push(format!("{t:?}: colours off by {:.1}", diff.unwrap()));
                    }
                    if back.is_none() {
                        bad.push(format!("{t:?}: not read back"));
                    }
                }
                Err(e) => {
                    println!("{:8} failed: {e}", t.label());
                    bad.push(format!("{t:?}: {e}"));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }
}
