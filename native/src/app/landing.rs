//! The wordmark, rasterized in the logo's colour (Settings' About uses it). The landing page that lived here
//! was removed in 3.0.18.0: Looker opens to the folder last viewed.

use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};

use super::*;

static WORDMARK: &[u8] = include_bytes!("../../assets/Brand/looker_wordmark.svg");
const WORDMARK_H: f32 = 52.0;

pub(super) struct Landing {
    /// The wordmark rasterized for (dpi, colour, bitmap).
    wordmark: Option<(f32, u32, ID2D1Bitmap1)>,
}

impl Landing {
    pub fn new() -> Landing {
        Landing { wordmark: None }
    }

    pub fn device_lost(&mut self) {
        self.wordmark = None;
    }
}

impl App {
    pub(super) fn landing_wordmark(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        // In the text's colour, as the title bar's mark (2026-11-17, v4: white, black on light themes).
        let colour = theme::t().text;
        if let Some((dpi, c, bmp)) = &self.landing.wordmark {
            if *dpi == g.dpi && *c == colour {
                return Some(bmp.clone());
            }
        }
        let bmp = wordmark_bitmap(g, (WORDMARK_H * g.dpi / 96.0).round() as u32, colour)?;
        self.landing.wordmark = Some((g.dpi, colour, bmp.clone()));
        Some(bmp)
    }
}

/// The wordmark `h` pixels tall in `colour` (the text's): the SVG's red swapped before rendering.
fn wordmark_bitmap(g: &Gfx, h: u32, colour: u32) -> Option<ID2D1Bitmap1> {
    let svg = String::from_utf8_lossy(WORDMARK).replace("#F52524", &format!("#{colour:06X}"));
    let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok()? };
    let d = crate::imaging::svg::render(&f, svg.as_bytes(), h * 8, h).ok()?;
    g.bitmap(d.width, d.height, &d.frames[0].pixels).ok()
}
