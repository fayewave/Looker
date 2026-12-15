//! A workbook's still (thumbnails, the strip, a preview's first frame): the top left of its first visible sheet as
//! Excel shows it, cells on white with gridlines, fills, text and borders. On screen a workbook is the spreadsheet
//! view (`app/sheetview.rs`), not this.

use std::collections::HashMap;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::core::{HSTRING, Interface, w};

use crate::xlsx::{HAlign, Kind, Sheet, VAlign, Workbook};

/// The part of the sheet a still shows, in DIPs.
const AREA_W: f32 = 960.0;
const AREA_H: f32 = 640.0;
pub const GRIDLINE: u32 = 0xE1E1E1;

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn colour(v: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: (v >> 16 & 0xFF) as f32 / 255.0, g: (v >> 8 & 0xFF) as f32 / 255.0, b: (v & 0xFF) as f32 / 255.0, a: 1.0 }
}

/// The family to ask DirectWrite for: Office's cloud fonts (Aptos) aren't on most machines.
pub fn family(name: &str) -> &str {
    if name.to_ascii_lowercase().starts_with("aptos") { "Segoe UI" } else { name }
}

pub fn decode(f: &IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<super::Decoded, String> {
    let book = crate::xlsx::open(path)?;
    let (box_w, box_h) = if box_w == 0 || box_h == 0 { (1024, 1024) } else { (box_w, box_h) };
    let k = (box_w as f32 / AREA_W).min(box_h as f32 / AREA_H).min(2.0);
    let (w, h) = (((AREA_W * k).round() as u32).max(1), ((AREA_H * k).round() as u32).max(1));
    let px = render(f, &book, w, h)?;
    Ok(super::Decoded::still(w, h, px, AREA_W as u32, AREA_H as u32, None))
}

fn render(f: &IWICImagingFactory, book: &Workbook, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let sheet = book.sheets.iter().find(|s| !s.hidden && !s.chart).or(book.sheets.first()).ok_or("no sheets")?;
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
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)?;
        let mut brushes: HashMap<u32, ID2D1SolidColorBrush> = HashMap::new();
        let mut brush = |c: u32| -> Result<ID2D1SolidColorBrush, String> {
            if let Some(b) = brushes.get(&c) {
                return Ok(b.clone());
            }
            let b = dc.CreateSolidColorBrush(&colour(c), None).map_err(err)?;
            brushes.insert(c, b.clone());
            Ok(b)
        };
        dc.BeginDraw();
        dc.Clear(Some(&colour(0xFFFFFF)));
        let k = w as f32 / AREA_W;
        dc.SetTransform(&windows_numerics::Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: 0.0, M32: 0.0 });
        draw_cells(&dc, &dw, book, sheet, &mut brush)?;
        dc.EndDraw(None, None).map_err(err)?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        bmp.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        Ok(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_still_of_the_first_sheet() {
        let f: IWICImagingFactory = unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).unwrap()
        };
        let book = crate::xlsx::read(crate::xlsx::tests::sample(), "d/mm/yyyy").unwrap();
        let px = render(&f, &book, 480, 320).unwrap();
        // White cells, grey gridlines, dark text, the pale blue fill.
        let px: Vec<&[u8]> = px.chunks_exact(4).collect();
        assert!(px.iter().filter(|p| p[..3] == [255, 255, 255]).count() > px.len() / 2);
        assert!(px.iter().any(|p| p[0] < 100 && p[1] < 100 && p[2] < 100));
        assert!(px.iter().any(|p| p[0] > 200 && p[2] < p[0] && p[1] > 200 && p[2] > 150 && p[0] != p[2]));
    }
}

unsafe fn draw_cells(dc: &ID2D1DeviceContext, dw: &IDWriteFactory, book: &Workbook, sheet: &Sheet, brush: &mut dyn FnMut(u32) -> Result<ID2D1SolidColorBrush, String>) -> Result<(), String> {
    unsafe {
        // Column edges and row edges across the area.
        let mut xs = vec![0.0f32];
        let mut c = 0;
        while *xs.last().unwrap() < AREA_W && c < 400 {
            xs.push(xs.last().unwrap() + sheet.col_width(c));
            c += 1;
        }
        let mut ys = vec![0.0f32];
        let mut r = 0;
        while *ys.last().unwrap() < AREA_H && r < 400 {
            ys.push(ys.last().unwrap() + sheet.row_height(r));
            r += 1;
        }
        let rect = |c0: usize, r0: usize, c1: usize, r1: usize| D2D_RECT_F { left: xs[c0], top: ys[r0], right: xs[c1 + 1], bottom: ys[r1 + 1] };
        if sheet.gridlines {
            let g = brush(GRIDLINE)?;
            for x in &xs {
                dc.DrawLine(windows_numerics::Vector2 { X: *x + 0.5, Y: 0.0 }, windows_numerics::Vector2 { X: *x + 0.5, Y: AREA_H }, &g, 1.0, None);
            }
            for y in &ys {
                dc.DrawLine(windows_numerics::Vector2 { X: 0.0, Y: *y + 0.5 }, windows_numerics::Vector2 { X: AREA_W, Y: *y + 0.5 }, &g, 1.0, None);
            }
        }
        let (nc, nr) = (xs.len() - 1, ys.len() - 1);
        // Merged areas cover the gridlines inside them.
        for m in &sheet.merges {
            if (m.r0 as usize) < nr && (m.c0 as usize) < nc {
                let fill = sheet.cell(m.r0, m.c0).and_then(|c| book.style(c.style).fill).unwrap_or(0xFFFFFF);
                dc.FillRectangle(&rect(m.c0 as usize, m.r0 as usize, (m.c1 as usize).min(nc - 1), (m.r1 as usize).min(nr - 1)), &brush(fill)?);
            }
        }
        let mut formats: HashMap<(String, u32, bool, bool), IDWriteTextFormat> = HashMap::new();
        for row in sheet.rows.iter().take_while(|r| (r.row as usize) < nr) {
            for cell in row.cells.iter().take_while(|c| (c.col as usize) < nc) {
                let st = book.style(cell.style);
                let (r, c) = (row.row as usize, cell.col as usize);
                let area = match sheet.merge_at(row.row, cell.col) {
                    Some(m) if m.r0 == row.row && m.c0 == cell.col => rect(c, r, (m.c1 as usize).min(nc - 1), (m.r1 as usize).min(nr - 1)),
                    Some(_) => continue,
                    None => rect(c, r, c, r),
                };
                if let Some(fill) = st.fill {
                    dc.FillRectangle(&area, &brush(fill)?);
                }
                for (side, line) in [(0, st.borders.left), (1, st.borders.top), (2, st.borders.right), (3, st.borders.bottom)] {
                    let Some(l) = line else { continue };
                    let (a, b) = match side {
                        0 => ((area.left, area.top), (area.left, area.bottom)),
                        1 => ((area.left, area.top), (area.right, area.top)),
                        2 => ((area.right, area.top), (area.right, area.bottom)),
                        _ => ((area.left, area.bottom), (area.right, area.bottom)),
                    };
                    dc.DrawLine(windows_numerics::Vector2 { X: a.0, Y: a.1 }, windows_numerics::Vector2 { X: b.0, Y: b.1 }, &brush(l.color)?, l.width, None);
                }
                if cell.text.is_empty() {
                    continue;
                }
                let size = (st.font.size * 96.0 / 72.0).max(4.0);
                let key = (st.font.name.clone(), (size * 10.0) as u32, st.font.bold, st.font.italic);
                if !formats.contains_key(&key) {
                    let f = dw
                        .CreateTextFormat(
                            &HSTRING::from(family(&st.font.name)),
                            None,
                            if st.font.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                            if st.font.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
                            DWRITE_FONT_STRETCH_NORMAL,
                            size,
                            w!("en-us"),
                        )
                        .map_err(err)?;
                    let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                    formats.insert(key.clone(), f);
                }
                let fmt = &formats[&key];
                let text: Vec<u16> = cell.text.encode_utf16().collect();
                let inner = D2D_RECT_F { left: area.left + 3.0, right: area.right - 3.0, ..area };
                let l = dw.CreateTextLayout(&text, fmt, (inner.right - inner.left).max(1.0), (inner.bottom - inner.top).max(1.0)).map_err(err)?;
                let align = match (st.h, cell.kind) {
                    (HAlign::Center, _) | (HAlign::General, Kind::Bool | Kind::Error) => DWRITE_TEXT_ALIGNMENT_CENTER,
                    (HAlign::Right, _) | (HAlign::General, Kind::Number) => DWRITE_TEXT_ALIGNMENT_TRAILING,
                    _ => DWRITE_TEXT_ALIGNMENT_LEADING,
                };
                let _ = l.SetTextAlignment(align);
                let _ = l.SetParagraphAlignment(match st.v {
                    VAlign::Top => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                    VAlign::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    VAlign::Bottom => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
                });
                let color = cell.color.or(st.font.color).unwrap_or(0);
                dc.PushAxisAlignedClip(&D2D_RECT_F { left: area.left + 1.0, right: area.right - 1.0, ..area }, D2D1_ANTIALIAS_MODE_ALIASED);
                dc.DrawTextLayout(windows_numerics::Vector2 { X: inner.left, Y: inner.top }, &l, &brush(color)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
                dc.PopAxisAlignedClip();
            }
        }
        Ok(())
    }
}
