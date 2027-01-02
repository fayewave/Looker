//! Looker View's home page (back from before 3.0.18.0, in Looker View windows only): shown when
//! nothing is open, on a launch with no file and after the toolbar's Home. The wordmark, "Open a file" and "Open a
//! folder", and the recently shown files with thumbnails (click to open, right-click to remove, Clear for all). The
//! block sits a little above centre (2 : 3) of the photo's area and scrolls when it's too short. Recent entries whose
//! files are gone are dropped; checking runs off the UI thread, since a sleeping drive or a cloud placeholder can
//! stall it. Explorer windows have no home page: they open to the folder last viewed.

use std::os::windows::fs::MetadataExt;
use std::time::Instant;

use super::*;

pub(super) const WM_RECENTS: u32 = WM_APP + 10;
const COLUMN_W: f32 = 480.0;
fn row_h() -> f32 {
    crate::gfx::row(42.0)
}
const THUMB_W: f32 = 48.0;
const THUMB_H: f32 = 36.0;
const FILE_ATTRIBUTE_RECALL: u32 = 0x1000 | 0x40000 | 0x400000;
/// The wheel's glide, as the info card's.
const SCROLL_MS: f32 = crate::motion::SCROLL_MS;

#[derive(Clone)]
pub(super) struct Recent {
    path: PathBuf,
    name: String,
    folder: String,
    stamp: u64,
    cloud: bool,
}

pub(super) struct Home {
    /// The recent files that still exist (None: not checked yet).
    entries: Option<Vec<Recent>>,
    /// The list being checked on its thread, as it was then.
    checking: Option<Vec<PathBuf>>,
    scroll: f32,
    /// The wheel's eased glide (from, to, since).
    anim: Option<(f32, f32, Instant)>,
    max_scroll: f32,
}

impl Home {
    pub fn new() -> Home {
        Home { entries: None, checking: None, scroll: 0.0, anim: None, max_scroll: 0.0 }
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
}

impl App {
    /// The home page shows: a Looker View window with nothing open (a file Looker can't show, picked in the card,
    /// covers it instead).
    pub(super) fn home_shown(&self) -> bool {
        self.view_only && self.viewer.current.is_none() && self.placeholder.is_none()
    }

    /// The toolbar's Home (and an emptied Looker View window): the file closes and the home page shows; the file
    /// list beside it stays where it was.
    pub(super) fn go_home(&mut self) {
        self.stop_slideshow();
        self.begin_navigation();
        self.viewer.close();
        self.placeholder = None;
        self.info = None;
        self.view.clear();
        self.folder_watch = None;
        self.home.stale();
        self.home.scroll = 0.0;
        self.home.anim = None;
        self.sync_model();
        self.sync_video();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, w!("Looker"));
        }
        self.title_shown = "Looker".to_string();
        self.invalidate();
    }

    /// A file was shown in a Looker View window: to the front of the recent list.
    pub(super) fn note_recent(&mut self, path: &Path) {
        if self.view_only && !crate::tempfiles::is_opened(path) && self.settings.push_recent(path) {
            settings::save(&self.settings);
            self.home.stale();
        }
    }

    fn check_recents(&mut self) {
        if self.home.checking.is_some() {
            return;
        }
        let paths = self.settings.recents.clone();
        self.home.checking = Some(paths.clone());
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
        // Cleared, or a file added or removed, while it was being checked: this is the old list, so it's checked again.
        let same = self.home.checking.take().is_some_and(|paths| paths == self.settings.recents);
        self.home.entries = same.then_some(list);
        self.invalidate();
    }

    pub(super) fn open_recent(&mut self, i: usize) {
        if let Some(p) = self.recent_path(i) {
            self.open_asked(p);
        }
    }

    pub(super) fn clear_recents(&mut self) {
        self.settings.recents.clear();
        settings::save(&self.settings);
        self.home.entries = Some(Vec::new());
        self.home.scroll = 0.0;
        self.home.anim = None;
        self.invalidate();
    }

    pub(super) fn remove_recent(&mut self, path: &Path) {
        self.settings.remove_recent(path);
        settings::save(&self.settings);
        if let Some(e) = &mut self.home.entries {
            e.retain(|r| r.path != path);
        }
        self.invalidate();
    }

    pub(super) fn recent_path(&self, i: usize) -> Option<PathBuf> {
        self.home.entries.as_ref()?.get(i).map(|r| r.path.clone())
    }

    pub(super) fn scroll_home(&mut self, delta: f32) {
        let l = &mut self.home;
        let (now, _) = l.scroll_now();
        let to = (l.target() - delta / 120.0 * row_h() * super::explorer::WHEEL_ITEMS).clamp(0.0, l.max_scroll);
        l.scroll = now;
        l.anim = Some((now, to, Instant::now()));
        self.invalidate();
    }

    pub(super) fn dismiss_default_hint(&mut self) {
        self.settings.default_hint_dismissed = true;
        settings::save(&self.settings);
        self.invalidate();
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

    pub(super) fn draw_home(&mut self, g: &Gfx) {
        if self.home.entries.is_none() {
            self.check_recents();
        }
        // The file list beside it, opened with nothing to follow: where it was last.
        if self.explorer_shown() && self.explorer.place.is_none() {
            let start = self.start_place();
            self.explorer_go(start, true);
        }
        let v = self.image_area();
        let entries = self.home.entries.clone().unwrap_or_default();
        let has_recent = !entries.is_empty();
        let wordmark = self.landing_wordmark(g);
        let mark_h = super::landing::WORDMARK_H;

        // Measure the block, then place it 2 : 3 between the spare space above and below.
        let head = 16.0 + mark_h + 8.0 + 16.0 + 8.0 + 32.0 + 16.0;
        let mut content = head;
        if has_recent {
            content += 16.0 + 16.0 + 28.0 + 4.0 + entries.len() as f32 * row_h();
        }
        // The default-app hint sits on the bottom edge, under the scrolling block.
        let hint = crate::store::packaged() && !self.settings.default_hint_dismissed;
        let hint_h = if hint { 8.0 + 32.0 + 20.0 } else { 0.0 };
        let height = (v.bottom - v.top - hint_h).max(0.0);
        // A long list doesn't pull the wordmark up to the top: it starts a quarter of the way down, as the page
        // would with few recents, and goes up as the list scrolls.
        let lead = ((height - content) * 2.0 / 5.0).max((height - head) / 4.0).max(0.0).round();
        self.home.max_scroll = (lead + content - height).max(0.0);
        if let Some((_, to, _)) = &mut self.home.anim {
            *to = to.min(self.home.max_scroll);
        }
        let (scroll, moving) = self.home.scroll_now();
        let scroll = scroll.min(self.home.max_scroll);
        self.home.scroll = self.home.scroll.min(self.home.max_scroll);
        if moving {
            self.invalidate();
        }
        let mut y = v.top + lead + 16.0 - scroll;
        let cx = (v.left + v.right) / 2.0;
        // The block scrolls on up and down to the window's edges, under the toolbar and the status row
        // (cut off at the photo area's edges, it stopped short), fading out over the room past the area
        // so it's gone at the very edge. Only the photo area takes clicks (the title row still drags the window).
        let hits_bottom = v.bottom - hint_h;
        let (_, win_h) = self.size_dip();
        let shown = D2D_RECT_F { top: 0.0, bottom: win_h, ..v };
        g.push_clip(shown);
        g.push_vfade_layer(shown, v.top.max(24.0), (win_h - hits_bottom).max(24.0));
        let clickable = |r: D2D_RECT_F| {
            let r = D2D_RECT_F { top: r.top.max(v.top), bottom: r.bottom.min(hits_bottom), ..r };
            (r.bottom > r.top).then_some(r)
        };

        if let Some(bmp) = wordmark {
            // At its own pixel size (rasterized at `WORDMARK_H`), drawn 1:1.
            let size = unsafe { bmp.GetPixelSize() };
            let k = 96.0 / g.dpi;
            let (w, h) = (size.width as f32 * k, size.height as f32 * k);
            g.draw_bitmap(&bmp, rect(g.snap(cx - w / 2.0), g.snap(y), w, h), 1.0);
        }
        y += mark_h + 8.0 + 16.0 + 8.0;

        for (id, glyph, label, x) in [(Hit::HomeFile, 0xE8E5u16, "Open a file", cx - 4.0 - 140.0), (Hit::HomeFolder, 0xE838, "Open a folder", cx + 4.0)] {
            let r = rect(g.snap(x), g.snap(y), 140.0, 32.0);
            if let Some(h) = clickable(r) {
                self.hits.add(id, h);
            }
            let st = self.state(id, true);
            ui::icon_label_button(g, r, glyph, label, ui::Kind::Standard, &st);
        }
        y += 32.0;

        if has_recent {
            y += 16.0 + 16.0;
            let cw = COLUMN_W.min(v.right - v.left - 24.0).max(160.0);
            let col = rect(g.snap(cx - cw / 2.0), 0.0, cw, 0.0);
            ui::section(g, "Recent", rect(col.left + 8.0, y, 200.0, 24.0));
            let clear_w = g.measure(&wide("Clear"), &g.fonts.body) + 24.0;
            let clear = rect(col.right - 6.0 - clear_w, y, clear_w, 24.0);
            if let Some(h) = clickable(clear) {
                self.hits.add(Hit::RecentClear, h);
            }
            let st = self.state(Hit::RecentClear, true);
            let fg = ui::button_frame(g, clear, ui::Kind::Subtle, &st);
            g.text(&wide("Clear"), &g.fonts.body, clear, if st.hover > 0.0 { fg } else { ui::link_color(0.0) }, Align::Center);
            y += 28.0 + 4.0;

            let want = ((THUMB_W * self.scale()).ceil() as u32).max(96);
            let th = theme::t();
            for (i, e) in entries.iter().enumerate() {
                let row = rect(col.left, g.snap(y), cw, row_h());
                y += row_h();
                if row.bottom < shown.top || row.top > shown.bottom {
                    continue;
                }
                let id = Hit::RecentRow(i);
                if let Some(h) = clickable(row) {
                    self.hits.add(id, h);
                }
                // A list row: the ghost wash, firmer while pressed.
                let st = self.state(id, true);
                let step = if st.pressed { 2.0 } else { st.hover };
                if step > 0.0 {
                    g.fill_round(row, crate::ui::CONTROL_R, crate::ui::ghost_fill(th, step));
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
        g.pop_layer();
        g.pop_clip();
        // Last, so its buttons are on top of the rows scrolled under it.
        if hint {
            self.draw_default_hint(g, cx, v.bottom - 20.0 - 32.0);
        }
    }
}
