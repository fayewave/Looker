//! The pictures inside a Word document or a presentation: decoded when a page draws them, and kept while they fit
//! `BUDGET` (30 photos in one document took over a gigabyte when all were).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Graphics::Imaging::*;
use windows::core::Interface;

/// Kept at most this long on their longest edge (a page renders at up to `VECTOR_MAX_EDGE`, and a picture is a part of a
/// page).
const PICTURE_EDGE: u32 = 3000;
/// Bytes of decoded pictures kept, past the one drawn last.
const BUDGET: usize = 96 << 20;

/// Premultiplied BGRA.
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

pub struct Pictures {
    /// Each part's file, as it's stored.
    media: HashMap<String, Vec<u8>>,
    /// The ones decoded, the last drawn last (None: not a picture WIC reads).
    decoded: RefCell<Vec<(String, Option<Rc<Picture>>)>>,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

impl Pictures {
    pub fn new(media: HashMap<String, Vec<u8>>) -> Pictures {
        Pictures { media, decoded: RefCell::new(Vec::new()) }
    }

    pub fn get(&self, f: &IWICImagingFactory, part: &str) -> Option<Rc<Picture>> {
        let mut all = self.decoded.borrow_mut();
        let entry = match all.iter().position(|(p, _)| p == part) {
            Some(i) => all.remove(i),
            None => (part.to_string(), self.media.get(part).and_then(|b| decode(f, b).ok()).map(Rc::new)),
        };
        let picture = entry.1.clone();
        all.push(entry);
        let mut size = kept(&all);
        while size > BUDGET && all.len() > 1 {
            size -= all.remove(0).1.map_or(0, |p| p.px.len());
        }
        picture
    }
}

fn kept(all: &[(String, Option<Rc<Picture>>)]) -> usize {
    all.iter().filter_map(|(_, p)| p.as_ref()).map(|p| p.px.len()).sum()
}

fn decode(f: &IWICImagingFactory, bytes: &[u8]) -> Result<Picture, String> {
    unsafe {
        let stream = f.CreateStream().map_err(err)?;
        stream.InitializeFromMemory(bytes).map_err(err)?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).map_err(err)?;
        let frame = dec.GetFrame(0).map_err(err)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).map_err(err)?;
        if w == 0 || h == 0 {
            return Err("empty picture".into());
        }
        let source: IWICBitmapSource = if w.max(h) > PICTURE_EDGE {
            let k = PICTURE_EDGE as f64 / w.max(h) as f64;
            let (nw, nh) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
            let s = f.CreateBitmapScaler().map_err(err)?;
            s.Initialize(&frame, nw, nh, WICBitmapInterpolationModeFant).map_err(err)?;
            (w, h) = (nw, nh);
            s.cast().map_err(err)?
        } else {
            frame.cast().map_err(err)?
        };
        let conv = f.CreateFormatConverter().map_err(err)?;
        conv.Initialize(&source, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).map_err(err)?;
        let mut px = vec![0u8; w as usize * h as usize * 4];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        Ok(Picture { w, h, px })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_pictures_stay_in_their_budget() {
        let f: IWICImagingFactory = unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).unwrap()
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2400, 2000).write_to(&mut png, image::ImageFormat::Bmp).unwrap();
        let png = png.into_inner();
        let all = Pictures::new((0..8).map(|i| (i.to_string(), png.clone())).collect());
        for i in 0..8 {
            assert_eq!(all.get(&f, &i.to_string()).unwrap().w, 2400);
        }
        assert!(all.get(&f, "missing").is_none());
        assert!(kept(&all.decoded.borrow()) <= BUDGET);
        let first = all.get(&f, "7").unwrap();
        assert!(Rc::ptr_eq(&first, &all.get(&f, "7").unwrap()), "drawn again without decoding it again");
    }
}
