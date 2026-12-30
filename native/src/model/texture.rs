//! A model's textures. The image decoders hand pictures over premultiplied, which loses the colour of clear texels, and
//! a material may ask for that colour (an opaque glTF material ignores its map's alpha). So a texture is kept
//! with its colours as they are in the file, and made ready for blending as it goes to the graphics card.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::core::HSTRING;

use crate::imaging::{self, Decoded};

/// Longest edge a model's texture is decoded at.
const TEXTURE_EDGE: u32 = 2048;
/// Below this alpha a premultiplied colour has too few digits left to be taken back.
const FAINT: u8 = 8;

/// sRGB BGRA, its colours not multiplied by its alpha.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The picture at `path`, which counts as one of the model's files (`super::uses`).
pub fn file(f: &IWICImagingFactory, path: &Path) -> Result<Image, String> {
    super::uses(path);
    let d = imaging::decode_srgb(f, path, TEXTURE_EDGE, TEXTURE_EDGE)?;
    super::step();
    image(d, || {
        let wic = unsafe { f.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand) };
        wic.ok().and_then(straight).or_else(|| {
            let i = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.into_rgba8();
            let (w, h) = i.dimensions();
            let mut px = i.into_raw();
            px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            Some(Image { width: w, height: h, pixels: px })
        })
    })
}

/// A picture inside the model's own file.
pub fn memory(f: &IWICImagingFactory, bytes: &[u8]) -> Result<Image, String> {
    let d = imaging::decode_memory_srgb(f, bytes, TEXTURE_EDGE, TEXTURE_EDGE)?;
    super::step();
    image(d, || unsafe {
        let s = f.CreateStream().ok()?;
        s.InitializeFromMemory(bytes).ok()?;
        straight(f.CreateDecoderFromStream(&s, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?)
    })
}

/// The first picture of a file, at full size, with its colours as they are.
fn straight(d: IWICBitmapDecoder) -> Option<Image> {
    unsafe {
        let src = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &d.GetFrame(0).ok()?).ok()?;
        let (mut width, mut height) = (0, 0);
        src.GetSize(&mut width, &mut height).ok()?;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        src.CopyPixels(std::ptr::null(), width.checked_mul(4)?, &mut pixels).ok()?;
        Some(Image { width, height, pixels })
    }
}

/// A decoded picture as a texture; `full` reads it again as it is in the file, for one that's see-through somewhere.
fn image(d: Decoded, full: impl FnOnce() -> Option<Image>) -> Result<Image, String> {
    let (width, height) = (d.width, d.height);
    let mut pixels = d.frames.into_iter().next().ok_or("no picture")?.pixels;
    if pixels.chunks_exact(4).all(|p| p[3] == 255) {
        return Ok(Image { width, height, pixels });
    }
    let full = full().filter(|i| i.width >= width && i.height >= height);
    // The same picture (not made smaller, turned or brought into sRGB from a profile): as it is.
    if let Some(i) = &full {
        let same = |(a, b): (&[u8], &[u8])| a[3] == b[3] && (a[3] < 255 || a == b);
        if (i.width, i.height) == (width, height) && i.pixels.chunks_exact(4).zip(pixels.chunks_exact(4)).all(same) {
            return Ok(full.unwrap());
        }
    }
    for (n, p) in pixels.chunks_exact_mut(4).enumerate() {
        let a = p[3] as u32;
        if p[3] >= FAINT {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        } else if let Some(i) = &full {
            let (x, y) = (n as u64 % width as u64, n as u64 / width as u64);
            let (x, y) = ((x * i.width as u64 / width as u64) as usize, (y * i.height as u64 / height as u64) as usize);
            let at = (y * i.width as usize + x) * 4;
            p[..3].copy_from_slice(&i.pixels[at..at + 3]);
        }
    }
    Ok(Image { width, height, pixels })
}

impl Image {
    /// Whether it's see-through anywhere.
    pub fn clear(&self) -> bool {
        self.pixels.chunks_exact(4).any(|p| p[3] < 255)
    }

    /// Its pixels with the colours multiplied by the alpha in linear light, where the graphics card filters them: a clear
    /// texel's colour then stays out of its neighbours' (a dark or bright fringe).
    pub fn multiplied(&self) -> Vec<u8> {
        static LINEAR: OnceLock<[f32; 256]> = OnceLock::new();
        let linear = LINEAR.get_or_init(|| std::array::from_fn(|i| super::linear(i as f32 / 255.0)));
        // The byte whose light is nearest.
        let encoded = |v: f32| {
            let i = linear.partition_point(|&l| l < v).min(255);
            if i > 0 && v - linear[i - 1] < linear[i] - v { i - 1 } else { i }
        };
        let mut out = self.pixels.clone();
        for p in out.chunks_exact_mut(4).filter(|p| p[3] < 255) {
            let a = p[3] as f32 / 255.0;
            for c in &mut p[..3] {
                *c = encoded(linear[*c as usize] * a) as u8;
            }
        }
        out
    }

    /// The four bytes at (u, v), 0..1 across and down, between the texels around it.
    fn at(&self, u: f32, v: f32) -> [f32; 4] {
        let (x, y) = ((u * self.width as f32 - 0.5).max(0.0), (v * self.height as f32 - 0.5).max(0.0));
        let (fx, fy) = (x.fract(), y.fract());
        let px = |x: u32, y: u32, c: usize| self.pixels[(y.min(self.height - 1) as usize * self.width as usize + x.min(self.width - 1) as usize) * 4 + c] as f32;
        let (x, y) = (x as u32, y as u32);
        std::array::from_fn(|c| (px(x, y, c) * (1.0 - fx) + px(x + 1, y, c) * fx) * (1.0 - fy) + (px(x, y + 1, c) * (1.0 - fx) + px(x + 1, y + 1, c) * fx) * fy)
    }
}

/// A diffuse map (white without one) with an opacity map (.mtl's `map_d`) as its alpha, and whether that's soft (glass,
/// smoke: to be blended) rather than a cut-out. The opacity is the map's own alpha if it has any, else its grey.
pub fn with_opacity(diffuse: Option<&Arc<Image>>, opacity: &Arc<Image>) -> (Image, bool) {
    let (width, height) = diffuse.map_or((opacity.width, opacity.height), |d| (d.width.max(opacity.width), d.height.max(opacity.height)));
    let by_alpha = opacity.clear();
    let one = diffuse.is_some_and(|d| Arc::ptr_eq(d, opacity));
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let mut soft = 0usize;
    for y in 0..height {
        for x in 0..width {
            let (u, v) = ((x as f32 + 0.5) / width as f32, (y as f32 + 0.5) / height as f32);
            let d = diffuse.map_or([255.0; 4], |d| d.at(u, v));
            let o = opacity.at(u, v);
            let o = if by_alpha { o[3] } else { o[0] * 0.0722 + o[1] * 0.7152 + o[2] * 0.2126 };
            // (The one picture for both: its alpha counts once.)
            let a = (if one { d[3] } else { o * d[3] / 255.0 }).round() as u8;
            soft += (26..230).contains(&a) as usize;
            pixels.extend([d[0].round() as u8, d[1].round() as u8, d[2].round() as u8, a]);
        }
    }
    let soft = soft * 4 > width as usize * height as usize;
    (Image { width, height, pixels }, soft)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clear_texel_keeps_its_colour() {
        let f = crate::model::tests::wic();
        let dir = crate::model::tests::folder("texture");
        let px = [200u8, 100, 50, 255, 200, 100, 50, 128, 200, 100, 50, 3, 200, 100, 50, 0];
        for name in ["a.png", "a.tga"] {
            let p = dir.join(name);
            image::save_buffer(&p, &px, 4, 1, image::ExtendedColorType::Rgba8).unwrap();
            let i = file(&f, &p).unwrap();
            assert_eq!(i.pixels, [50, 100, 200, 255, 50, 100, 200, 128, 50, 100, 200, 3, 50, 100, 200, 0], "{name}");
        }
        assert_eq!(memory(&f, &std::fs::read(dir.join("a.png")).unwrap()).unwrap().pixels[12..], [50, 100, 200, 0]);
        // Half of 200's light, not half of 200.
        let i = Image { width: 1, height: 1, pixels: vec![200, 200, 200, 128] };
        assert_eq!(i.multiplied(), [147, 147, 147, 128]);
    }

    #[test]
    fn an_opacity_map_becomes_the_alpha() {
        let img = |w: u32, px: &[u8]| Arc::new(Image { width: w, height: 1, pixels: px.to_vec() });
        let red = img(1, &[0, 0, 255, 255]);
        let (i, soft) = with_opacity(Some(&red), &img(2, &[255, 255, 255, 255, 0, 0, 0, 255]));
        assert_eq!((i.width, i.pixels, soft), (2, vec![0, 0, 255, 255, 0, 0, 255, 0], false));
        // Grey all over is glass; without a diffuse map it's white. One picture for both counts once.
        let (i, soft) = with_opacity(None, &img(1, &[128, 128, 128, 255]));
        assert_eq!((i.pixels, soft), (vec![255, 255, 255, 128], true));
        let both = img(1, &[9, 9, 9, 128]);
        assert_eq!(with_opacity(Some(&both), &both).0.pixels, [9, 9, 9, 128]);
    }
}
