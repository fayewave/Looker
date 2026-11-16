//! The landing page (Controls/EmptyState), shown when nothing is open: the wordmark, "Open a file" and
//! "Open a folder", and the recently shown photos with thumbnails (click to open, right-click to remove,
//! Clear for all). The block sits a little above centre (2 : 3) and scrolls when the window is too short.
//! Recent entries whose files are gone are dropped; checking runs off the UI thread, since a sleeping drive
//! or a cloud placeholder can stall it.

use std::os::windows::fs::MetadataExt;
use std::time::Instant;

use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};

use super::*;

pub(super) const WM_RECENTS: u32 = WM_APP + 10;
static WORDMARK: &[u8] = include_bytes!("../../assets/Brand/looker_wordmark.svg");
const WORDMARK_H: f32 = 52.0;
/// The wordmark in the title bar's row (in place of the word "Looker").
pub(super) const TITLE_WORDMARK_H: f32 = 16.0; // the icon's height: the wordmark's ink fills its box, as the icon's does
const COLUMN_W: f32 = 480.0;
fn row_h() -> f32 { crate::gfx::tsr(42.0) }
const THUMB_W: f32 = 48.0;
const THUMB_H: f32 = 36.0;
const FILE_ATTRIBUTE_RECALL: u32 = 0x1000 | 0x40000 | 0x400000;

#[derive(Clone)]
pub(super) struct Recent {
    path: PathBuf,
    name: String,
    folder: String,
    stamp: u64,
    cloud: bool,
}

pub(super) struct Landing {
    /// The recent files that still exist (None: not checked yet).
    entries: Option<Vec<Recent>>,
    checking: bool,
    scroll: f32,
    /// The wheel's eased glide (from, to, since), as the other lists scroll (it jumped).
    anim: Option<(f32, f32, Instant)>,
    max_scroll: f32,
    /// The wordmark rasterized for (dpi, colour, bitmap).
    wordmark: Option<(f32, u32, ID2D1Bitmap1)>,
    /// The same, small, for the title bar's row (rasterized at its own size: scaling the big one down blurred it).
    title_wordmark: Option<(f32, u32, ID2D1Bitmap1)>,
}

/// The wheel's glide, as the info card's.
const SCROLL_MS: f32 = 150.0;

impl Landing {
    pub fn new() -> Landing {
        Landing { entries: None, checking: false, scroll: 0.0, anim: None, max_scroll: 0.0, wordmark: None, title_wordmark: None }
    }

    /// The scroll offset to draw this frame, and whether it is still moving.
    fn scroll_now(&mut self) -> (f32, bool) {
        let Some((from, to, t0)) = self.anim else { return (self.scroll, false) };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS).min(1.0);
        if t >= 1.0 {
            self.anim = None;
            self.scroll = to;
            return (to, false);
        }
        (from + (to - from) * (1.0 - (1.0 - t).powi(3)), true)
    }

    fn target(&self) -> f32 {
        self.anim.map_or(self.scroll, |(_, to, _)| to)
    }

    /// Check the list again next time the page draws.
    pub fn stale(&mut self) {
        self.entries = None;
    }

    pub fn device_lost(&mut self) {
        self.wordmark = None;
        self.title_wordmark = None;
    }
}

impl App {
    fn check_recents(&mut self) {
        if self.landing.checking {
            return;
        }
        self.landing.checking = true;
        let paths = self.settings.recents.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("recents".into())
            .spawn(move || {
                let list: Vec<Recent> = paths
                    .into_iter()
                    .filter_map(|p| {
                        let md = std::fs::metadata(&p).ok().filter(|m| m.is_file())?;
                        Some(Recent {
                            name: file_name(&p),
                            folder: p.parent().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
                            stamp: md.last_write_time(),
                            cloud: md.file_attributes() & FILE_ATTRIBUTE_RECALL != 0,
                            path: p,
                        })
                    })
                    .collect();
                let ptr = Box::into_raw(Box::new(list));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), WM_RECENTS, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    pub(super) fn on_recents(&mut self, list: Vec<Recent>) {
        self.landing.checking = false;
        self.landing.entries = Some(list);
        self.invalidate();
    }

    pub(super) fn open_recent(&mut self, i: usize) {
        if let Some(r) = self.landing.entries.as_ref().and_then(|e| e.get(i)).cloned() {
            self.open(r.path);
        }
    }

    pub(super) fn clear_recents(&mut self) {
        self.settings.recents.clear();
        settings::save(&self.settings);
        self.landing.entries = Some(Vec::new());
        self.landing.scroll = 0.0;
        self.landing.anim = None;
        self.invalidate();
    }

    pub(super) fn remove_recent(&mut self, path: &Path) {
        self.settings.remove_recent(path);
        settings::save(&self.settings);
        if let Some(e) = &mut self.landing.entries {
            e.retain(|r| r.path != path);
        }
        self.invalidate();
    }

    pub(super) fn recent_path(&self, i: usize) -> Option<PathBuf> {
        self.landing.entries.as_ref()?.get(i).map(|r| r.path.clone())
    }

    pub(super) fn scroll_landing(&mut self, delta: f32) {
        let l = &mut self.landing;
        let (now, _) = l.scroll_now();
        let to = (l.target() - delta / 120.0 * row_h() * super::explorer::WHEEL_ITEMS).clamp(0.0, l.max_scroll);
        l.scroll = now;
        l.anim = Some((now, to, Instant::now()));
        self.invalidate();
    }

    /// The wordmark `TITLE_WORDMARK_H` tall, for the title bar's row.
    pub(super) fn title_wordmark(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        let colour = theme::logo_colour();
        if let Some((dpi, c, bmp)) = &self.landing.title_wordmark {
            if *dpi == g.dpi && *c == colour {
                return Some(bmp.clone());
            }
        }
        let bmp = wordmark_bitmap(g, (TITLE_WORDMARK_H * g.dpi / 96.0).round() as u32, colour)?;
        self.landing.title_wordmark = Some((g.dpi, colour, bmp.clone()));
        Some(bmp)
    }

    pub(super) fn landing_wordmark(&mut self, g: &Gfx) -> Option<ID2D1Bitmap1> {
        let colour = theme::logo_colour();
        if let Some((dpi, c, bmp)) = &self.landing.wordmark {
            if *dpi == g.dpi && *c == colour {
                return Some(bmp.clone());
            }
        }
        let bmp = wordmark_bitmap(g, (WORDMARK_H * g.dpi / 96.0).round() as u32, colour)?;
        self.landing.wordmark = Some((g.dpi, colour, bmp.clone()));
        Some(bmp)
    }

    /// "Set Looker as your default photo viewer" and an X that hides it for good.
    fn draw_default_hint(&mut self, g: &Gfx, cx: f32, y: f32) {
        let label = "Set Looker as your default photo viewer";
        let bw = ui::icon_label_width(g, label);
        let total = bw + 4.0 + 32.0;
        let b = rect(g.snap(cx - total / 2.0), g.snap(y), bw, 32.0);
        let x = rect(b.right + 4.0, b.top, 32.0, 32.0);
        self.hits.add(Hit::DefaultHint, b);
        let st = self.state(Hit::DefaultHint, true);
        ui::icon_label_button(g, b, 0xE71D, label, ui::Kind::Standard, &st);
        self.hits.add(Hit::DefaultHintClose, x);
        let st = self.state(Hit::DefaultHintClose, true);
        let fg = ui::button_frame(g, x, ui::Kind::Standard, &st);
        g.text(&[0xE8BB], &g.fonts.small_icons, x, fg, Align::Center);
    }

    pub(super) fn draw_landing(&mut self, g: &Gfx) {
        if self.landing.entries.is_none() {
            self.check_recents();
        }
        // Launched onto the home page with the explorer on: it lists the folder last listed, else This PC.
        if self.explorer_shown() && self.explorer.place.is_none() {
            let start = self.settings.visited.first().cloned().map_or(crate::explorer::Place::Computer, crate::explorer::Place::Folder);
            self.explorer_go(start, true);
        }
        // Right of the explorer card while it's out, moving with its slide.
        let mut v = self.viewport();
        v.left = (v.left + self.left_inset()).min(v.right);
        // Under the toolbar, which sits over this column.
        v.top = (v.top + TOOLBAR_H).min(v.bottom);
        v.bottom = self.content_bottom().max(v.top);
        let entries = self.landing.entries.clone().unwrap_or_default();
        let has_recent = !entries.is_empty();

        // Measure the block, then place it 2 : 3 between the spare space above and below.
        let head = 16.0 + WORDMARK_H + 8.0 + 16.0 + 8.0 + 32.0 + 16.0;
        let mut content = head;
        if has_recent {
            content += 16.0 + 16.0 + 28.0 + 4.0 + entries.len() as f32 * row_h();
        }
        // The default-app hint sits on the bottom edge, under the scrolling block.
        let hint = crate::store::packaged() && !self.settings.default_hint_dismissed;
        let hint_h = if hint { 8.0 + 32.0 + 28.0 } else { 0.0 };
        let height = (v.bottom - v.top - hint_h).max(0.0);
        // A long list doesn't pull the wordmark up to the top: it starts a quarter of the way down, as the page
        // would with few recents, and goes up as the list scrolls.
        let lead = ((height - content) * 2.0 / 5.0).max((height - head) / 4.0).max(0.0).round();
        self.landing.max_scroll = (lead + content - height).max(0.0);
        if let Some((_, to, _)) = &mut self.landing.anim {
            *to = to.min(self.landing.max_scroll);
        }
        let (scroll, moving) = self.landing.scroll_now();
        let scroll = scroll.min(self.landing.max_scroll);
        self.landing.scroll = self.landing.scroll.min(self.landing.max_scroll);
        if moving {
            self.invalidate();
        }
        let mut y = v.top + lead + 16.0 - scroll;
        let cx = (v.left + v.right) / 2.0;
        g.push_clip(D2D_RECT_F { bottom: v.bottom - hint_h, ..v });

        if let Some(bmp) = self.landing_wordmark(g) {
            let size = unsafe { bmp.GetPixelSize() };
            let w = WORDMARK_H * size.width as f32 / size.height.max(1) as f32;
            g.draw_bitmap(&bmp, rect(g.snap(cx - w / 2.0), g.snap(y), w, WORDMARK_H), 1.0);
        }
        y += WORDMARK_H + 8.0 + 16.0 + 8.0;

        // Both buttons alike ("Open a file" was the accent).
        for (id, glyph, label, x, kind) in [
            (Hit::Open, 0xE8E5u16, "Open a file", cx - 4.0 - 140.0, ui::Kind::Standard),
            (Hit::LandingFolder, 0xE838, "Open a folder", cx + 4.0, ui::Kind::Standard),
        ] {
            let r = rect(g.snap(x), g.snap(y), 140.0, 32.0);
            self.hits.add(id, r);
            let st = self.state(id, true);
            ui::icon_label_button(g, r, glyph, label, kind, &st);
        }
        y += 32.0;

        if has_recent {
            y += 16.0 + 16.0;
            let col = rect(g.snap(cx - COLUMN_W / 2.0), 0.0, COLUMN_W, 0.0);
            ui::section(g, "Recent", rect(col.left + 8.0, y, 200.0, 24.0));
            let cw = g.measure(&wide("Clear"), &g.fonts.body) + 24.0;
            let clear = rect(col.right - 6.0 - cw, y, cw, 24.0);
            self.hits.add(Hit::RecentClear, clear);
            let st = self.state(Hit::RecentClear, true);
            let fg = ui::button_frame(g, clear, ui::Kind::Subtle, &st);
            g.text(&wide("Clear"), &g.fonts.body, clear, if st.hover > 0.0 { fg } else { ui::link_color(0.0) }, Align::Center);
            y += 28.0 + 4.0;

            let want = ((THUMB_W * self.scale()).ceil() as u32).max(96);
            for (i, e) in entries.iter().enumerate() {
                let row = rect(col.left, g.snap(y), COLUMN_W, row_h());
                y += row_h();
                if row.bottom < v.top || row.top > v.bottom {
                    continue;
                }
                let id = Hit::RecentRow(i);
                self.hits.add(id, row);
                // A list row: the grey hover fill, firmer while pressed.
                let st = self.state(id, true);
                let th = theme::t();
                if st.pressed {
                    g.fill_round(row, 5.0, rgb(th.row_select));
                } else if st.hover > 0.0 {
                    g.fill_round(row, 5.0, gfx::rgba(th.hover_fill, st.hover));
                }
                let tb = rect(row.left + 6.0, row.top + (row.bottom - row.top - THUMB_H) / 2.0, THUMB_W, THUMB_H);
                g.fill_round(tb, 4.0, rgb(th.field));
                if let Some(t) = self.thumbs.get(&e.path, e.stamp) {
                    t.draw_fit(g, tb);
                }
                self.thumbs.want(&e.path, e.stamp, want, e.cloud, true);
                let tx = tb.right + 12.0;
                let tw = (row.right - 6.0 - tx).max(0.0);
                // The two lines grow with the text size, as the row does.
                let (l1, l2) = (crate::gfx::tsr(18.0), crate::gfx::tsr(16.0));
                g.text(&wide(&e.name), &g.fonts.body, rect(tx, row.top + 4.0, tw, l1), rgb(th.text), Align::Left);
                g.text(&wide(&e.folder), &g.fonts.caption, rect(tx, row.top + 4.0 + l1, tw, l2), rgb(th.label), Align::Left);
            }
        }
        g.pop_clip();
        // Last, so its buttons are on top of the rows scrolled under it (a click went through
        // to the recent file beneath).
        if hint {
            self.draw_default_hint(g, cx, v.bottom - 28.0 - 32.0);
        }
    }
}

/// The wordmark `h` pixels tall in `colour` (`theme::logo_colour`): the SVG's red swapped before rendering.
fn wordmark_bitmap(g: &Gfx, h: u32, colour: u32) -> Option<ID2D1Bitmap1> {
    let svg = String::from_utf8_lossy(WORDMARK).replace("#F52524", &format!("#{colour:06X}"));
    let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok()? };
    let d = crate::imaging::svg::render(&f, svg.as_bytes(), h * 8, h).ok()?;
    g.bitmap(d.width, d.height, &d.frames[0].pixels).ok()
}
