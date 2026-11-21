//! The wordmark, rasterized in the logo's colour (Settings' About uses it). The landing page that lived here
//! was removed in 3.0.18.0: Looker opens to the folder last viewed.

use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};

use super::*;

static WORDMARK: &[u8] = include_bytes!("../../assets/Brand/looker_wordmark.svg");
/// "Looker Pro" in the wordmark's font (Basteleur Bold), scale and sideways stretch: the wordmark's own path, then
/// "Pro" from the font's outlines with its mean tracking and the font's kerning (2026-11-18). Same colour swap.
static PRO_WORDMARK: &[u8] = include_bytes!("../../assets/Brand/looker_pro_wordmark.svg");
/// Settings > About's wordmark height in DIPs, rasterized at it (drawn 1:1). 42 ("a tad
/// bigger"; it was drawn 36, from a 52 raster).
pub(super) const WORDMARK_H: f32 = 42.0;
/// VEIL's lockup (its mark and wordmark, veil-site's `brand/veil-lockup-white.svg`, its white made the swap colour),
/// at the foot of Settings > About: a link to veil.page.
static VEIL_LOCKUP: &[u8] = include_bytes!("../../assets/Brand/veil_lockup.svg");
/// Its height in DIPs, rasterized at it (drawn 1:1).
pub(super) const VEIL_H: f32 = 24.0;
/// Looker Pro's star beside its settings: an outline star in the swap colour. An SVG rather than
/// Segoe's glyph so free Looker's beam light (beam.rs `text_light`, masked by the same raster in white) lines up.
const PRO_STAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12.00 2.70 L14.76 9.10 L21.70 9.75 L16.47 14.35 L18.00 21.15 L12.00 17.60 L6.00 21.15 L7.53 14.35 L2.30 9.75 L9.24 9.10 Z" fill="none" stroke="#F52524" stroke-width="1.7" stroke-linejoin="round"/></svg>"##;
/// The star's size in DIPs.
pub(super) const PRO_STAR_H: f32 = 16.0;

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
    /// Settings > Looker Pro's, for (dpi, colour, bitmap).
    pro: Option<(f32, u32, ID2D1Bitmap1)>,
    /// Its PRO letters alone (white, the same raster as `pro`), for (dpi, bitmap, their box as shares of it).
    pro_letters: Option<(f32, ID2D1Bitmap1, [f32; 4])>,
    /// VEIL's lockup, for (dpi, colour, bitmap).
    veil: Option<(f32, u32, ID2D1Bitmap1)>,
    /// Looker Pro's star in the accent and in white (the beam's mask), for (dpi, colour, bitmap).
    stars: Vec<(f32, u32, ID2D1Bitmap1)>,
}

impl Landing {
    pub fn new() -> Landing {
        Landing { wordmark: None, title: None, pro: None, pro_letters: None, veil: None, stars: Vec::new() }
    }

    pub fn device_lost(&mut self) {
        self.wordmark = None;
        self.title = None;
        self.pro = None;
        self.pro_letters = None;
        self.veil = None;
        self.stars.clear();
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

    /// Looker Pro's star, `PRO_STAR_H` square, in `colour`.
    pub(super) fn pro_star(&mut self, g: &Gfx, colour: u32) -> Option<ID2D1Bitmap1> {
        if let Some((_, _, bmp)) = self.landing.stars.iter().find(|(d, c, _)| *d == g.dpi && *c == colour) {
            return Some(bmp.clone());
        }
        let bmp = svg_bitmap(g, PRO_STAR.as_bytes(), (PRO_STAR_H * g.dpi / 96.0).round() as u32, 1, colour)?;
        self.landing.stars.retain(|(d, _, _)| *d == g.dpi);
        self.landing.stars.push((g.dpi, colour, bmp.clone()));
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

    /// The Looker Pro wordmark, `WORDMARK_H` tall (as About's), in the text's colour.
    pub(super) fn pro_wordmark_bitmap(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        let colour = theme::t().text;
        if let Some((dpi, c, bmp)) = &self.landing.pro {
            if *dpi == g.dpi && *c == colour {
                return Some(bmp.clone());
            }
        }
        let bmp = svg_bitmap(g, PRO_WORDMARK, (WORDMARK_H * g.dpi / 96.0).round() as u32, 12, colour)?;
        self.landing.pro = Some((g.dpi, colour, bmp.clone()));
        Some(bmp)
    }

    /// The Looker Pro wordmark's PRO letters alone, white, in a raster the same size as `pro_wordmark_bitmap`'s (so
    /// they sit over its own), and their box as shares of it (left, top, right, bottom): the beam lights them
    /// (beam.rs `TextBeam`). The SVG's rightmost path is PRO.
    pub(super) fn pro_letters(&mut self, g: &Gfx) -> Option<(ID2D1Bitmap1, [f32; 4])> {
        if let Some((dpi, bmp, b)) = &self.landing.pro_letters {
            if *dpi == g.dpi {
                return Some((bmp.clone(), *b));
            }
        }
        let (only, b, vw, vh) = pro_path()?;
        let bmp = svg_bitmap(g, only.as_bytes(), (WORDMARK_H * g.dpi / 96.0).round() as u32, 12, 0xFFFFFF)?;
        let share = [(b[0] / vw) as f32, (b[1] / vh) as f32, (b[2] / vw) as f32, (b[3] / vh) as f32];
        self.landing.pro_letters = Some((g.dpi, bmp.clone(), share));
        Some((bmp, share))
    }
}

/// The Looker Pro wordmark SVG with only its PRO letters left in, their box in its coordinates, and its size.
fn pro_path() -> Option<(String, [f64; 4], f64, f64)> {
    {
        let text = String::from_utf8_lossy(PRO_WORDMARK);
        let (vw, vh) = crate::imaging::svg::intrinsic_size(&text)?;
        // Each <path .../> and the box of its coordinates (they come in x, y pairs).
        let mut paths = Vec::new();
        let mut at = 0;
        while let Some(i) = text[at..].find("<path") {
            let start = at + i;
            let end = start + text[start..].find("/>")? + 2;
            let el = &text[start..end];
            let d = el.find(" d=\"").map(|j| &el[j + 4..])?;
            let d = &d[..d.find('"')?];
            // Absolute commands only (the export's M, L, Q, H, V, Z): H takes an x, V a y, the rest x, y pairs.
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            let (mut cmd, mut want_y) = ('M', false);
            let mut num = String::new();
            let mut take = |num: &mut String, cmd: char, want_y: &mut bool| {
                if let Ok(v) = num.parse::<f64>() {
                    let is_y = match cmd {
                        'H' => false,
                        'V' => true,
                        _ => std::mem::replace(want_y, !*want_y),
                    };
                    if is_y {
                        y0 = y0.min(v);
                        y1 = y1.max(v);
                    } else {
                        x0 = x0.min(v);
                        x1 = x1.max(v);
                    }
                }
                num.clear();
            };
            for ch in d.chars() {
                if ch.is_ascii_alphabetic() {
                    take(&mut num, cmd, &mut want_y);
                    cmd = ch;
                    want_y = false;
                } else if ch == '-' && !num.is_empty() {
                    take(&mut num, cmd, &mut want_y);
                    num.push(ch);
                } else if ch.is_ascii_digit() || ch == '.' || ch == '-' {
                    num.push(ch);
                } else {
                    take(&mut num, cmd, &mut want_y);
                }
            }
            take(&mut num, cmd, &mut want_y);
            paths.push((start, end, [x0, y0, x1, y1]));
            at = end;
        }
        let pro = paths.iter().max_by(|a, b| a.2[0].total_cmp(&b.2[0]))?;
        let mut only = String::new();
        let mut last = 0;
        for p in &paths {
            only.push_str(&text[last..p.0]);
            if p.0 == pro.0 {
                only.push_str(&text[p.0..p.1]);
            }
            last = p.1;
        }
        only.push_str(&text[last..]);
        Some((only, pro.2, vw, vh))
    }
}

/// The PRO letters alone, white, their ink `ink_px` device pixels tall in a raster with `pad` of that height round
/// them (room for their glow), and their box as shares of the raster: the welcome's (welcome.rs), lit by a beam.
/// The whole Looker Pro wordmark in `colour`, its ink `ink_px` tall with `pad` of its height spare all round, and its
/// PRO letters alone in white in a raster the same size; then the letters' box and the ink's as shares of the raster.
/// The welcome's last page (the wordmark, not PRO alone) lights the letters as Settings does.
pub(super) type ProMark = (ID2D1Bitmap1, ID2D1Bitmap1, [f32; 4], [f32; 4]);
pub(super) fn pro_wordmark_sized(g: &Gfx, ink_px: u32, pad: f64, colour: u32) -> Option<ProMark> {
    let (only, b, vw, vh) = pro_path()?;
    let p = vh * pad;
    let (x0, y0, w, h) = (-p, -p, vw + 2.0 * p, vh + 2.0 * p);
    let head = |svg: &str| -> Option<String> {
        let start = svg.find("<svg")?;
        let end = start + svg[start..].find('>')?;
        Some(format!("<svg width=\"{w}\" height=\"{h}\" viewBox=\"{x0} {y0} {w} {h}\" xmlns=\"http://www.w3.org/2000/svg\"{}", &svg[end..]))
    };
    let full = head(&String::from_utf8_lossy(PRO_WORDMARK))?;
    let letters = head(&only)?;
    let px_h = (ink_px as f64 * (1.0 + 2.0 * pad)).round() as u32;
    let aspect = (w / h).ceil() as u32 + 1;
    let bmp = svg_bitmap(g, full.as_bytes(), px_h, aspect, colour)?;
    let mask = svg_bitmap(g, letters.as_bytes(), px_h, aspect, 0xFFFFFF)?;
    let share = [((b[0] + p) / w) as f32, ((b[1] + p) / h) as f32, ((b[2] + p) / w) as f32, ((b[3] + p) / h) as f32];
    let ink = [(p / w) as f32, (p / h) as f32, ((vw + p) / w) as f32, ((vh + p) / h) as f32];
    Some((bmp, mask, share, ink))
}

pub(super) fn pro_letters_sized(g: &Gfx, ink_px: u32, pad: f64) -> Option<(ID2D1Bitmap1, [f32; 4])> {
    let (only, b, _, _) = pro_path()?;
    let (iw, ih) = (b[2] - b[0], b[3] - b[1]);
    let p = ih * pad;
    let (x0, y0, w, h) = (b[0] - p, b[1] - p, iw + 2.0 * p, ih + 2.0 * p);
    let start = only.find("<svg")?;
    let end = start + only[start..].find('>')?;
    let svg = format!("<svg width=\"{w}\" height=\"{h}\" viewBox=\"{x0} {y0} {w} {h}\" xmlns=\"http://www.w3.org/2000/svg\"{}", &only[end..]);
    let px_h = (ink_px as f64 * (1.0 + 2.0 * pad)).round() as u32;
    let bmp = svg_bitmap(g, svg.as_bytes(), px_h, 8, 0xFFFFFF)?;
    let share = [(p / w) as f32, (p / h) as f32, ((p + iw) / w) as f32, ((p + ih) / h) as f32];
    Some((bmp, share))
}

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
