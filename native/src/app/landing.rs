//! The wordmark, rasterized in the logo's colour (Settings' About uses it). The landing page that lived here
//! was removed in 3.0.18.0: Looker opens to the folder last viewed.

use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};

use super::*;

static WORDMARK: &[u8] = include_bytes!("../../assets/Brand/looker_wordmark.svg");
/// Settings > About's wordmark height in DIPs, rasterized at it (drawn 1:1). 42 ("a tad
/// bigger"; it was drawn 36, from a 52 raster).
pub(super) const WORDMARK_H: f32 = 42.0;
/// VEIL's lockup (its mark and wordmark, veil-site's `brand/veil-lockup-white.svg`, its white made the swap colour),
/// at the foot of Settings > About: a link to veil.page.
static VEIL_LOCKUP: &[u8] = include_bytes!("../../assets/Brand/veil_lockup.svg");
/// Its height in DIPs, rasterized at it (drawn 1:1).
pub(super) const VEIL_H: f32 = 24.0;
/// The v4 wordmark's glyphs (Basteleur Bold, font units): its ink runs from the overshoot under the baseline (-15)
/// to the k's top (828), and the SVG's viewBox is exactly that ink; the lowercase body (the o's) is -15..565, the
/// capital L 0..750.
const INK_BOTTOM: f32 = -15.0;
const INK_TOP: f32 = 828.0;
const X_TOP: f32 = 565.0;
const CAP_TOP: f32 = 750.0;

/// The title bar's wordmark: the lowercase body this tall, in DIPs, beside the icon's 18 x 10.5
/// mark (its ink 12.4 tall, 72 wide).
pub(super) const TITLE_WORDMARK_XH: f32 = 8.5;

/// The middle of the title wordmark's cap height (baseline to the L's top), as a share of its ink height from the
/// top: centred on the mark's middle, that's the optical alignment (centring the lowercase body
/// left the word riding high, the L and the k's ascender pulling its weight up).
pub(super) const TITLE_WORDMARK_BODY: f32 = (INK_TOP - CAP_TOP / 2.0) / (INK_TOP - INK_BOTTOM);

/// The title wordmark's ink height for a lowercase body `xh` tall.
pub(super) fn title_wordmark_h(xh: f32) -> f32 {
    xh * (INK_TOP - INK_BOTTOM) / (X_TOP - INK_BOTTOM)
}

pub(super) struct Landing {
    /// The wordmark rasterized for (dpi, colour, bitmap).
    wordmark: Option<(f32, u32, ID2D1Bitmap1)>,
    /// The title bar's, for (dpi, colour, quarter pixels down, bitmap).
    title: Option<(f32, u32, u32, ID2D1Bitmap1)>,
    /// Settings > About's title in the head row, for (dpi, colour, bitmap).
    about_head: Option<(f32, u32, ID2D1Bitmap1)>,
    /// VEIL's lockup, for (dpi, colour, bitmap).
    veil: Option<(f32, u32, ID2D1Bitmap1)>,
}

impl Landing {
    pub fn new() -> Landing {
        Landing { wordmark: None, title: None, about_head: None, veil: None }
    }

    pub fn device_lost(&mut self) {
        self.wordmark = None;
        self.title = None;
        self.about_head = None;
        self.veil = None;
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

    /// VEIL's lockup, `VEIL_H` tall, in the text's colour.
    pub(super) fn veil_lockup(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        let colour = theme::t().text;
        if let Some((dpi, c, bmp)) = &self.landing.veil {
            if *dpi == g.dpi && *c == colour {
                return Some(bmp.clone());
            }
        }
        let bmp = svg_bitmap(g, VEIL_LOCKUP, (VEIL_H * g.dpi / 96.0).round() as u32, 5, colour)?;
        self.landing.veil = Some((g.dpi, colour, bmp.clone()));
        Some(bmp)
    }

    /// Settings > About's title: Looker's wordmark in the text's colour, `HEAD_H` tall.
    pub(super) fn about_head_mark(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        let colour = theme::raised().text;
        if let Some((dpi, c, b)) = &self.landing.about_head {
            if *dpi == g.dpi && *c == colour {
                return Some(b.clone());
            }
        }
        let b = wordmark_bitmap(g, (HEAD_H * g.dpi / 96.0).round() as u32, colour)?;
        self.landing.about_head = Some((g.dpi, colour, b.clone()));
        Some(b)
    }

}

/// Settings > About's head-row title: the wordmark's ink this tall (DIPs).
pub(super) const HEAD_H: f32 = 27.0;

/// The v4 mark `( )` `h` device pixels tall in `colour`: both crescents (`side` 0), the left alone (1) or the right
/// alone (2), each in the whole mark's raster so they line up.
pub(super) fn mark_bitmap(g: &Gfx, h: u32, colour: u32, side: u8) -> Option<ID2D1Bitmap1> {
    static MARK: &[u8] = include_bytes!("../../assets/Brand/looker_mark.svg");
    let mut svg = String::from_utf8_lossy(MARK).into_owned();
    // Each crescent is a <g> of its own: the left's matrix starts 6.575342, the right's -6.575342 (mirrored).
    let cut = |svg: &mut String, mark: &str| {
        if let Some(i) = svg.find(mark) {
            if let Some(j) = svg[i..].find("</g>") {
                svg.replace_range(i..i + j + 4, "");
            }
        }
    };
    match side {
        1 => cut(&mut svg, "<g transform=\"matrix(-6.575342"),
        2 => cut(&mut svg, "<g transform=\"matrix(6.575342"),
        _ => {}
    }
    let svg = svg.replace("#FF002B", "#F52524");
    svg_bitmap(g, svg.as_bytes(), h, 2, colour)
}

/// The wordmark `h` device pixels tall in `colour` (the welcome's).
pub(super) fn wordmark_sized(g: &Gfx, h: u32, colour: u32) -> Option<ID2D1Bitmap1> {
    wordmark_bitmap(g, h, colour)
}

impl App {
    /// The title bar's wordmark in `colour`, rasterized at its own size (whole device pixels tall, so it's drawn
    /// 1:1 and stays crisp), its ink `quarters` quarter pixels down inside a raster one pixel taller: placed between
    /// pixels where whole ones put it a touch high or low (2026-11-18, at 100 %).
    pub(super) fn title_wordmark(&mut self, g: &Gfx, colour: u32, quarters: u32) -> Option<ID2D1Bitmap1> {
        if let Some((dpi, c, q, bmp)) = &self.landing.title {
            if *dpi == g.dpi && *c == colour && *q == quarters {
                return Some(bmp.clone());
            }
        }
        let px = title_wordmark_px(g);
        let bmp = shifted_wordmark_bitmap(g, px, colour, quarters as f32 / 4.0)?;
        self.landing.title = Some((g.dpi, colour, quarters, bmp.clone()));
        Some(bmp)
    }
}

/// The title wordmark's ink height `g`'s pixels, as `title_wordmark` rasterizes it.
pub(super) fn title_wordmark_px(g: &Gfx) -> u32 {
    (title_wordmark_h(TITLE_WORDMARK_XH) * g.dpi / 96.0).round().max(1.0) as u32
}

/// The wordmark `h` pixels tall in `colour`, `down` of a pixel lower inside a raster `h + 1` tall: its SVG's canvas
/// grown by a pixel's worth and its viewBox started that share of a pixel higher.
fn shifted_wordmark_bitmap(g: &Gfx, h: u32, colour: u32, down: f32) -> Option<ID2D1Bitmap1> {
    let text = String::from_utf8_lossy(WORDMARK);
    let (w, vh) = crate::imaging::svg::intrinsic_size(&text)?;
    let start = text.find("<svg")?;
    let end = start + text[start..].find('>')?;
    let unit = vh / h as f64;
    let (tall, off) = (vh + unit, down as f64 * unit);
    let svg = format!("<svg width=\"{w}\" height=\"{tall}\" viewBox=\"0 {} {w} {tall}\" xmlns=\"http://www.w3.org/2000/svg\"{}", -off, &text[end..]);
    svg_bitmap(g, svg.as_bytes(), h + 1, 8, colour)
}

/// The wordmark `h` pixels tall in `colour` (the text's): the SVG's red swapped before rendering.
fn wordmark_bitmap(g: &Gfx, h: u32, colour: u32) -> Option<ID2D1Bitmap1> {
    svg_bitmap(g, WORDMARK, h, 8, colour)
}

/// A brand SVG `h` pixels tall (at most `aspect` times as wide) in `colour`: its red swapped before rendering.
fn svg_bitmap(g: &Gfx, svg: &[u8], h: u32, aspect: u32, colour: u32) -> Option<ID2D1Bitmap1> {
    let svg = String::from_utf8_lossy(svg).replace("#F52524", &format!("#{colour:06X}"));
    let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok()? };
    let d = crate::imaging::svg::render(&f, svg.as_bytes(), h * aspect, h).ok()?;
    g.bitmap(d.width, d.height, &d.frames[0].pixels).ok()
}
