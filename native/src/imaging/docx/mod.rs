//! Word documents (.docx, .docm, .dotx, .dotm), shown as pages the way a PDF is (`crate::pages`): read by
//! `model` (the package's XML, no Word needed), laid out by `layout` with DirectWrite, drawn here with
//! Direct2D into a WIC bitmap at the size a page is asked for. Read-only: Looker shows a document, it doesn't
//! edit one.
//!
//! Not drawn: footnote and endnote text (their numbers are), comments, tracked deletions, columns, shapes
//! other than pictures and text boxes, text wrapped round pictures (a wrapped picture takes a line of its
//! own), charts and SmartArt, EMF/WMF pictures (grey boxes).

mod layout;
mod model;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::core::Interface;

use super::{Decoded, VECTOR_MAX_EDGE};
use layout::Item;

/// Pictures inside a document are kept at most this long on their longest edge (a page renders at up to
/// `VECTOR_MAX_EDGE`, and a picture is a part of a page).
const PICTURE_EDGE: u32 = 3000;

pub struct WordDoc {
    laid: layout::Laid,
    media: HashMap<String, Vec<u8>>,
    /// Pictures decoded the first time a page draws them (None: not a picture WIC reads).
    pictures: RefCell<HashMap<String, Option<std::rc::Rc<(u32, u32, Vec<u8>)>>>>,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// Reads and lays out a document (from a copy in memory: the file isn't held open).
pub fn open(path: &Path) -> Result<WordDoc, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    open_bytes(bytes)
}

pub fn open_bytes(bytes: Vec<u8>) -> Result<WordDoc, String> {
    let mut doc = model::read(bytes)?;
    let laid = layout::lay_out(&doc)?;
    Ok(WordDoc { laid, media: std::mem::take(&mut doc.media), pictures: RefCell::new(HashMap::new()) })
}

impl WordDoc {
    /// Every page's size in 96-dpi pixels, as `pdf::page_sizes` gives them.
    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        self.laid.pages.iter().map(|p| (p.w.round().max(1.0), p.h.round().max(1.0))).collect()
    }

    fn picture(&self, f: &IWICImagingFactory, part: &str) -> Option<std::rc::Rc<(u32, u32, Vec<u8>)>> {
        if let Some(p) = self.pictures.borrow().get(part) {
            return p.clone();
        }
        let decoded = self.media.get(part).and_then(|b| decode_picture(f, b).ok()).map(std::rc::Rc::new);
        self.pictures.borrow_mut().insert(part.to_string(), decoded.clone());
        decoded
    }
}

fn decode_picture(f: &IWICImagingFactory, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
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
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        Ok((w, h, px))
    }
}

fn colour(v: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: (v >> 16 & 0xFF) as f32 / 255.0, g: (v >> 8 & 0xFF) as f32 / 255.0, b: (v & 0xFF) as f32 / 255.0, a: 1.0 }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// Page `index` at exactly `w × h`, premultiplied BGRA on white paper.
pub fn render(f: &IWICImagingFactory, doc: &WordDoc, index: usize, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let page = doc.laid.pages.get(index).ok_or("no such page")?;
    unsafe {
        let bmp = f.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).map_err(err)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = super::svg::factory()?.CreateWicBitmapRenderTarget(&bmp, &props).map_err(err)?;
        let dc: ID2D1DeviceContext = rt.cast().map_err(err)?;
        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        dc.BeginDraw();
        dc.Clear(Some(&colour(0xFFFFFF)));
        let (sx, sy) = (w as f32 / page.w.max(1.0), h as f32 / page.h.max(1.0));
        let drawn = draw_page(&dc, f, doc, index, &windows_numerics::Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: 0.0, M32: 0.0 });
        dc.EndDraw(None, None).map_err(err)?;
        drawn?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        bmp.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        Ok(px)
    }
}

/// Draws page `index` into `dc` (between its BeginDraw and EndDraw) on white paper, page coordinates (DIPs
/// from the page's top left) mapped by `base`. Text stays text and lines stay lines: printing draws through
/// this into a command list, so a printed page is vectors. Leaves the transform at `base`.
pub fn draw_page(dc: &ID2D1DeviceContext, f: &IWICImagingFactory, doc: &WordDoc, index: usize, base: &windows_numerics::Matrix3x2) -> Result<(), String> {
    let page = doc.laid.pages.get(index).ok_or("no such page")?;
    unsafe {
        let mut brushes: HashMap<u32, ID2D1SolidColorBrush> = HashMap::new();
        let mut brush = |c: u32| -> Result<ID2D1SolidColorBrush, String> {
            if let Some(b) = brushes.get(&c) {
                return Ok(b.clone());
            }
            let b = dc.CreateSolidColorBrush(&colour(c), None).map_err(err)?;
            brushes.insert(c, b.clone());
            Ok(b)
        };
        let black = brush(0)?;
        dc.SetTransform(base);
        dc.FillRectangle(&rect(0.0, 0.0, page.w, page.h), &brush(0xFFFFFF)?);
        // Device pixels per page pixel, for lines that must stay visible however small the page draws.
        let k = (base.M11 * base.M11 + base.M12 * base.M12).sqrt().max(0.01);
        // Pictures behind the text first, then everything in order.
        let behind = page.items.iter().filter(|i| matches!(i, Item::Image { behind: true, .. }));
        let rest = page.items.iter().filter(|i| !matches!(i, Item::Image { behind: true, .. }));
        for item in behind.chain(rest) {
            match item {
                Item::Fill { x, y, w, h, color } => dc.FillRectangle(&rect(*x, *y, *w, *h), &brush(*color)?),
                Item::Line { x0, y0, x1, y1, width, color } => {
                    // At least a device pixel, so hairline borders don't vanish on a small page.
                    let width = width.max(1.0 / k);
                    dc.DrawLine(
                        windows_numerics::Vector2 { X: *x0, Y: *y0 },
                        windows_numerics::Vector2 { X: *x1, Y: *y1 },
                        &brush(*color)?,
                        width,
                        None,
                    );
                }
                Item::Dots { x0, x1, y, size, color } => {
                    let step = (size * 4.0).max(2.0);
                    let b = brush(*color)?;
                    let mut x = *x0;
                    while x < *x1 {
                        dc.FillEllipse(&D2D1_ELLIPSE { point: windows_numerics::Vector2 { X: x, Y: *y }, radiusX: *size, radiusY: *size }, &b);
                        x += step;
                    }
                }
                Item::Image { part, x, y, w, h, .. } => {
                    let r = rect(*x, *y, *w, *h);
                    match doc.picture(f, part) {
                        Some(p) => {
                            let (pw, ph, px) = (p.0, p.1, &p.2);
                            let bp = D2D1_BITMAP_PROPERTIES1 {
                                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                                dpiX: 96.0,
                                dpiY: 96.0,
                                ..Default::default()
                            };
                            let b = dc.CreateBitmap(D2D_SIZE_U { width: pw, height: ph }, Some(px.as_ptr() as _), pw * 4, &bp).map_err(err)?;
                            dc.DrawBitmap(&b, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                        }
                        None => {
                            dc.FillRectangle(&r, &brush(0xEEEEEE)?);
                            dc.DrawRectangle(&r, &brush(0xBBBBBB)?, (1.0 / k).max(0.5), None);
                        }
                    }
                }
                Item::Text { at, x, y, clip } => {
                    let Some(t) = doc.laid.texts.get(*at) else { continue };
                    for (s, n, c) in &t.colors {
                        let b: windows::core::IUnknown = brush(*c)?.cast().map_err(err)?;
                        let _ = t.layout.SetDrawingEffect(&b, windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE { startPosition: *s, length: *n });
                    }
                    for (l, c) in &t.nested {
                        if *c != 0 {
                            let b: windows::core::IUnknown = brush(*c)?.cast().map_err(err)?;
                            let _ = l.SetDrawingEffect(&b, windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE { startPosition: 0, length: u32::MAX });
                        }
                    }
                    if let Some((a, b)) = clip {
                        dc.PushAxisAlignedClip(&rect(0.0, *a, page.w, b - a), D2D1_ANTIALIAS_MODE_ALIASED);
                    }
                    dc.DrawTextLayout(windows_numerics::Vector2 { X: *x, Y: *y }, &t.layout, &black, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                    if clip.is_some() {
                        dc.PopAxisAlignedClip();
                    }
                }
            }
        }
    }
    Ok(())
}

/// A page's characters and their boxes (`crate::doctext`), in the order the page draws its text: a paragraph's
/// characters, then a line end; a list label, then a space; headers and footers last.
pub fn page_text(doc: &WordDoc, index: usize) -> Result<crate::doctext::PageText, String> {
    use crate::doctext::Ch;
    use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;
    let page = doc.laid.pages.get(index).ok_or("no such page")?;
    let mut chars = Vec::new();
    let gap = |c: char| Ch { c, l: 0.0, t: 0.0, r: 0.0, b: 0.0 };
    for item in &page.items {
        let Item::Text { at, x, y, clip } = item else { continue };
        let Some(t) = doc.laid.texts.get(*at) else { continue };
        let before = chars.len();
        let mut i = 0;
        while i < t.chars.len() {
            let u = t.chars[i];
            let (c, width) = match char::decode_utf16([u, t.chars.get(i + 1).copied().unwrap_or(0)]).next() {
                Some(Ok(c)) => (c, c.len_utf16()),
                _ => ('\u{FFFD}', 1),
            };
            let (mut px, mut py) = (0.0f32, 0.0f32);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                let _ = t.layout.HitTestTextPosition(i as u32, false, &mut px, &mut py, &mut m);
            }
            let (l, top, r, b) = (x + m.left, y + m.top, x + m.left + m.width, y + m.top + m.height);
            let mid = (top + b) / 2.0;
            if clip.is_none_or(|(a, z)| mid >= a && mid <= z) {
                match c {
                    '\u{2028}' => {
                        chars.push(gap('\r'));
                        chars.push(gap('\n'));
                    }
                    '\u{FFFC}' => {
                        let s = t.objects.iter().find(|(p, _)| *p == i).map(|(_, s)| s.as_str()).unwrap_or("");
                        let n = s.chars().count().max(1) as f32;
                        let w = (r - l) / n;
                        for (k, c) in s.chars().enumerate() {
                            if c == '\t' {
                                chars.push(gap(c));
                            } else {
                                chars.push(Ch { c, l: l + w * k as f32, t: top, r: l + w * (k + 1) as f32, b });
                            }
                        }
                    }
                    c => chars.push(Ch { c, l, t: top, r: r.max(l + 0.5), b }),
                }
            }
            i += width;
        }
        if chars.len() > before {
            if t.label {
                chars.push(gap(' '));
            } else {
                chars.push(gap('\r'));
                chars.push(gap('\n'));
            }
        }
    }
    Ok(crate::doctext::PageText { chars })
}

thread_local! {
    /// The Word document whose text was asked for last: its pages are usually asked for one after another.
    static TEXT_DOC: RefCell<Option<((std::path::PathBuf, u64), WordDoc)>> = const { RefCell::new(None) };
}

/// `page_text` of a file, keeping the document laid out for the next page's.
pub fn page_text_of(path: &Path, index: usize) -> Result<crate::doctext::PageText, String> {
    let file = (path.to_path_buf(), crate::engine::stamp(path));
    TEXT_DOC.with(|d| {
        let mut d = d.borrow_mut();
        if d.as_ref().is_none_or(|(f, _)| *f != file) {
            *d = Some((file, open(path)?));
        }
        page_text(&d.as_ref().unwrap().1, index)
    })
}

pub fn decode(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<Decoded, String> {
    let doc = open(path)?;
    let sizes = doc.page_sizes();
    let Some(&first) = sizes.first() else { return Err("the document has no pages".into()) };
    let scale = super::pdf::scale_for(&sizes, box_w, box_h);
    let (w, h) = super::pdf::page_pixels(first, scale);
    let px = render(f, &doc, 0, w, h)?;
    let mut d = Decoded::still(w, h, px, first.0 as u32, first.1 as u32, None);
    d.vector = true;
    d.pages = sizes.len() as u32;
    d.page_sizes = sizes;
    d.page_scale = scale;
    Ok(d)
}

/// One page as large as a page renders (copy image and the wallpaper take the page on the bar).
pub fn render_page_of(f: &IWICImagingFactory, path: &Path, index: usize) -> Result<(u32, u32, Vec<u8>), String> {
    let doc = open(path)?;
    let sizes = doc.page_sizes();
    let size = *sizes.get(index).ok_or("no such page")?;
    let (w, h) = super::pdf::page_pixels(size, VECTOR_MAX_EDGE as f64 / size.0.max(size.1) as f64);
    Ok((w, h, render(f, &doc, index, w, h)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wic() -> IWICImagingFactory {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).unwrap()
        }
    }

    #[test]
    fn lays_out_and_draws_a_long_document() {
        let body: String = (0..120).map(|i| format!(r#"<w:p><w:r><w:t>Paragraph {i} with enough words in it to take a line or two of the page when it wraps round.</w:t></w:r></w:p>"#)).collect();
        let doc = open_bytes(model::tests::package(&model::tests::doc(&body), None, None)).unwrap();
        let sizes = doc.page_sizes();
        assert!(sizes.len() >= 3, "{} pages", sizes.len());
        assert_eq!(sizes[0], (816.0, 1056.0));
        let px = render(&wic(), &doc, 1, 204, 264).unwrap();
        assert_eq!(px.len(), 204 * 264 * 4);
        // White paper with dark text on it.
        assert!(px.chunks_exact(4).any(|p| p[0] < 128));
        assert!(px.chunks_exact(4).filter(|p| p[0] == 255).count() > px.len() / 8);
    }

    #[test]
    fn pages_give_their_text_in_order_with_boxes() {
        let body = r#"<w:p><w:r><w:t>Hello world</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:p>"#;
        let doc = open_bytes(model::tests::package(&model::tests::doc(body), None, None)).unwrap();
        let t = page_text(&doc, 0).unwrap();
        assert_eq!(t.text(0, t.len()), "Hello world\r\nSecond2\r\n");
        let h = t.chars.iter().find(|c| c.c == 'H').unwrap();
        let s = t.chars.iter().find(|c| c.c == 'S').unwrap();
        assert!(h.boxed() && s.boxed());
        assert!(s.t > h.t, "the second paragraph is lower");
        assert!((h.l - 96.0).abs() < 1.0, "text starts at the 1-inch margin: {}", h.l);
        assert_eq!(t.caret_at(h.l + 1.0, h.t + 2.0), 0);
    }

    /// How long reading and laying out a long document takes: `cargo test -- --ignored --nocapture open_bench`.
    #[test]
    #[ignore]
    fn open_bench() {
        let body: String = (0..3000).map(|i| format!(r#"<w:p><w:r><w:t>Paragraph {i} with enough words in it to take a line or two of the page when it wraps round.</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t> Bold bit.</w:t></w:r></w:p>"#)).collect();
        let bytes = model::tests::package(&model::tests::doc(&body), None, None);
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let doc = open_bytes(bytes.clone()).unwrap();
            println!("{} pages in {:?}", doc.page_sizes().len(), t.elapsed());
        }
    }

    #[test]
    fn an_empty_document_is_one_blank_page() {
        let doc = open_bytes(model::tests::package(&model::tests::doc(""), None, None)).unwrap();
        assert_eq!(doc.page_sizes().len(), 1);
        let px = render(&wic(), &doc, 0, 80, 100).unwrap();
        assert!(px.chunks_exact(4).all(|p| p == [255, 255, 255, 255]));
    }

    /// `LOOKER_DOCX=<a.docx>|<b.docx> LOOKER_DOCX_OUT=<dir> cargo test -- --ignored --nocapture renders_word_files`:
    /// every page of each as a PNG.
    #[test]
    #[ignore]
    fn renders_word_files() {
        let files = std::env::var("LOOKER_DOCX").expect("LOOKER_DOCX");
        let out = std::path::PathBuf::from(std::env::var("LOOKER_DOCX_OUT").unwrap_or_else(|_| std::env::temp_dir().display().to_string()));
        let f = wic();
        for file in files.split('|') {
            let t = std::time::Instant::now();
            let doc = open(Path::new(file)).unwrap();
            let sizes = doc.page_sizes();
            println!("{file}: {} pages, read and laid out in {:?}", sizes.len(), t.elapsed());
            let stem = Path::new(file).file_stem().unwrap().to_string_lossy().to_string();
            for (i, s) in sizes.iter().enumerate().take(40) {
                let (w, h) = ((s.0 * 1.25) as u32, (s.1 * 1.25) as u32);
                let px = render(&f, &doc, i, w, h).unwrap();
                let img = image::RgbaImage::from_fn(w, h, |x, y| {
                    let o = ((y * w + x) * 4) as usize;
                    image::Rgba([px[o + 2], px[o + 1], px[o], 255])
                });
                img.save(out.join(format!("{stem}-p{}.png", i + 1))).unwrap();
            }
        }
    }
}
