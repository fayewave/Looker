//! The explorer's side of folder sizes (`foldersize.rs`): a listing's folders take any size already
//! known and ask for the rest, while the Size column shows (Details with Size among its columns) or the list is
//! sorted by size; sizes coming back fill every pane's rows and, sorted by size, take their places.
//!
//! Added up again (F5, a change inside, back after `FRESH`), a folder keeps its old size, and a band of light sweeps
//! across it, dimmed, while it's walked (`TIMER_SIZE_SHINE`, ~60 a second, not every vsync: a big folder takes seconds); a
//! size that comes back different pops: the old figure fades out over a white flash as the new
//! one comes in white and settles to the column's grey, never growing.
//!
//! A click on a folder's size (`Hit::RowSize`) has it added up again at once, and its figure pops when that's done even if it
//! came back the same.
//!
//! A folder with no size yet has a bar where the figure goes, with the same light sweeping across it;
//! its first size fades in as the bar fades out. The bar waits `BAR_DELAY`, so folders added up at once
//! (most are) never flash one.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use super::*;
use crate::explorer::{ColKind, Layout, Row};

pub(super) const TIMER_SIZE_SHINE: usize = 45;
const SHINE_TICK_MS: u32 = 16;
/// Seconds the shine takes to come up, and to go once the walk is done.
const SHINE_IN: f32 = 0.3;
const SHINE_OUT: f32 = 0.4;
/// One sweep every this many seconds, crossing the figure in `SWEEP` of it (the rest is a pause), each row a little
/// behind the one above (`ROW_LAG` of a period per DIP): a diagonal wave down the column.
const SHINE_PERIOD: f32 = 2.6;
const SWEEP: f32 = 0.65;
const ROW_LAG: f32 = 0.0018;
/// How far the figure dims while it shines (of its opacity), so the band of light stands out from it.
const SHINE_DIM: f32 = 0.4;
/// The band's half width, DIPs.
const SHINE_HALF: f32 = 16.0;
const POP_SECS: f32 = 0.6;
const FADE_IN_SECS: f32 = 0.3;
/// The bar of a folder with no size yet: as wide as a usual figure (the cell's width at most), coming up this long
/// after its size was asked for; how strongly it shows, of the text's colour, and where the light is on it.
const BAR_DELAY: f32 = 0.15;
const BAR_FIGURE: &str = "888.8 MB";
const BAR_H: f32 = 14.0;
const BAR_RADIUS: f32 = 4.0;
const BAR_ALPHA: f32 = 0.07;
const BAR_SHINE: f32 = 0.2;
const BAR_SHINE_HALF: f32 = 26.0;
/// With no bar drawn for this long (scrolled away, the window covered) its frames stop.
const BAR_GONE: f32 = 0.25;

struct Shine {
    since: Instant,
    ended: Option<Instant>,
}

struct Pop {
    /// The size it had; None for a first size (that one only fades in).
    old: Option<u64>,
    /// How far up its bar was when a first size came.
    bar: f32,
    at: Instant,
}

/// The Size column's effects, by `foldersize::key_of`.
#[derive(Default)]
pub(super) struct SizeFx {
    shine: HashMap<String, Shine>,
    pops: HashMap<String, Pop>,
    /// The folders each pane (`pane_key`) asked for that had no size then, and since when.
    waiting: HashMap<u64, HashMap<String, Instant>>,
    /// The folders whose size was clicked, until it's in.
    clicked: HashSet<String>,
    /// When a bar was last drawn.
    bar_drawn: Option<Instant>,
    epoch: Option<Instant>,
    ticking: bool,
}

fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let t = t.clamp(0.0, 1.0);
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}

fn secs(since: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(since).as_secs_f32()
}

/// How far up the bar is of a folder waiting for its size `since` then.
fn bar_up(since: Instant, now: Instant) -> f32 {
    crate::motion::ease_out(((secs(since, now) - BAR_DELAY) / SHINE_IN).clamp(0.0, 1.0))
}

impl SizeFx {
    /// A pane that closed.
    pub(super) fn forget_pane(&mut self, pane: u64) {
        self.waiting.remove(&pane);
    }

    /// How far across its sweep the light is at height `top` (0..1, eased so it glides in and out rather than
    /// starting and stopping at the edges); None in the pause between sweeps.
    fn sweep(&self, top: f32, now: Instant) -> Option<f32> {
        let phase = (secs(self.epoch.unwrap_or(now), now) / SHINE_PERIOD - top * ROW_LAG).rem_euclid(1.0) / SWEEP;
        (phase < 1.0).then(|| phase * phase * (3.0 - 2.0 * phase))
    }
}

/// What a folder's Size cell with nothing in it is waiting for.
pub(super) enum Blank {
    /// Its size, asked for then.
    Waiting(Instant),
    /// Nobody asked (the column was added, or the view changed to Details, after it was listed).
    Unasked,
    /// None is coming: folder sizes are off, or off for its kind of drive, or it's on a phone...
    Nothing,
}

impl App {
    /// Whether the explorer showing would show folder sizes now.
    pub(super) fn wants_folder_sizes(&self) -> bool {
        let look = &self.explorer.look;
        self.settings.explorer_folder_sizes
            && (look.layout == Layout::List && look.columns.iter().any(|(c, _)| *c == ColKind::Size) || by_size(look))
    }

    /// This pane, as the folder sizes' worker knows it (each pane asks, and is watched, on its own).
    fn size_owner(&self) -> crate::foldersize::Owner {
        crate::foldersize::Owner { hwnd: self.hwnd.0 as isize, pane: self.explorer.pane_key() }
    }

    /// A listing's rows: each folder's size if known, the rest asked for (and the folder they're in watched, so
    /// sizes follow changes inside). Returns whether any was filled in.
    pub(super) fn fill_folder_sizes(&mut self, rows: &mut [Row]) -> bool {
        // (A search's results can be thousands of folders, one inside another: their sizes aren't asked for.)
        if !self.wants_folder_sizes() || matches!(self.explorer.place, Some(crate::explorer::Place::Search(..))) {
            // Nothing wanted here: what this pane asked for before stops, and isn't watched.
            crate::foldersize::request(self.size_owner(), Vec::new());
            self.size_fx.forget_pane(self.explorer.pane_key());
            return false;
        }
        let mut filled = false;
        let mut ask = Vec::new();
        // A re-list keeps since when each has waited.
        let now = Instant::now();
        let before = self.size_fx.waiting.remove(&self.explorer.pane_key()).unwrap_or_default();
        let mut waiting = HashMap::new();
        for r in rows.iter_mut().filter(|r| r.kind == crate::explorer::Kind::Folder && r.shell.is_none()) {
            // One known from before its kind of drive was turned off isn't shown.
            let walks = crate::foldersize::walks(&r.path);
            r.dir_size = if walks { crate::foldersize::cached(&r.path) } else { None };
            filled |= r.dir_size.is_some();
            if r.dir_size.is_none() && walks {
                let k = crate::foldersize::key_of(&r.path);
                let since = before.get(&k).copied().unwrap_or(now);
                waiting.insert(k, since);
            }
            ask.push(r.path.clone());
        }
        self.size_fx.waiting.insert(self.explorer.pane_key(), waiting);
        crate::foldersize::request(self.size_owner(), ask);
        filled
    }

    /// Folder sizes on or off (the view menu's, Settings > Search index's).
    pub(super) fn toggle_folder_sizes(&mut self) {
        self.settings.explorer_folder_sizes = !self.settings.explorer_folder_sizes;
        crate::settings::save(&self.settings);
        self.folder_sizes_changed();
    }

    /// Folder sizes changed (here or in another window): every pane starts over. This
    /// one asks now, the others as they're next drawn (`Blank::Unasked`); sizes already known show at once.
    pub(super) fn folder_sizes_changed(&mut self) {
        crate::foldersize::forget_window(self.hwnd.0 as isize);
        self.clear_folder_sizes();
        self.request_folder_sizes();
        self.resort_if_by_size();
        self.invalidate();
    }

    /// Asks for the sizes of the folders listed now (Folder sizes turned on, the Size column shown, F5).
    pub(super) fn request_folder_sizes(&mut self) {
        let mut rows = std::mem::take(&mut self.explorer.rows);
        let filled = self.fill_folder_sizes(&mut rows);
        self.explorer.rows = rows;
        if filled {
            self.resort_if_by_size();
        }
        self.invalidate();
    }

    /// Row `vi`'s size was clicked: its folder is added up again now.
    pub(super) fn recount_row(&mut self, vi: usize) {
        self.explorer.focused = true;
        self.explorer_commit_fields();
        let Some(path) = self.explorer.row(vi).filter(|r| r.is_folder()).map(|r| r.path.clone()) else { return };
        if crate::foldersize::recount(self.size_owner(), &path) {
            self.size_fx.clicked.insert(crate::foldersize::key_of(&path));
        }
        self.invalidate();
    }

    /// How wide the clickable part of a folder's Size cell is, from its right edge: a usual figure.
    pub(super) fn size_figure_width(g: &Gfx) -> f32 {
        g.measure_tabular(&wide(BAR_FIGURE), &g.fonts.body) + 10.0
    }

    /// Brings the shine up to date with what's being walked (each list frame, and `TIMER_SIZE_SHINE`): folders
    /// walked now start shining, those done fade out; the timer runs while any shines.
    pub(super) fn sync_size_fx(&mut self) {
        let now = Instant::now();
        let fx = &mut self.size_fx;
        if !crate::motion::enabled() || !self.settings.explorer_folder_sizes {
            fx.shine.clear();
            fx.pops.clear();
        } else {
            let busy = crate::foldersize::busy(self.hwnd.0 as isize);
            if !busy.is_empty() {
                fx.epoch.get_or_insert(now);
            }
            for k in &busy {
                let s = fx.shine.entry(k.clone()).or_insert(Shine { since: now, ended: None });
                if let Some(e) = s.ended {
                    // Walked again while it faded: back up from where it was.
                    let left = (1.0 - secs(e, now) / SHINE_OUT).clamp(0.0, 1.0);
                    s.since = now - std::time::Duration::from_secs_f32(left * SHINE_IN);
                    s.ended = None;
                }
            }
            for (k, s) in fx.shine.iter_mut() {
                if s.ended.is_none() && !busy.contains(k) {
                    s.ended = Some(now);
                }
            }
            fx.shine.retain(|_, s| s.ended.is_none_or(|e| secs(e, now) < SHINE_OUT));
            fx.pops.retain(|_, p| secs(p.at, now) < POP_SECS);
        }
        self.size_fx_timer();
    }

    /// `TIMER_SIZE_SHINE` on while a size or a bar shines.
    fn size_fx_timer(&mut self) {
        let now = Instant::now();
        let fx = &mut self.size_fx;
        let bars = crate::motion::enabled() && fx.bar_drawn.is_some_and(|at| secs(at, now) < BAR_GONE);
        let tick = !fx.shine.is_empty() || bars;
        if tick != fx.ticking {
            fx.ticking = tick;
            unsafe {
                if tick {
                    SetTimer(Some(self.hwnd), TIMER_SIZE_SHINE, SHINE_TICK_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_SIZE_SHINE);
                }
            }
        }
    }

    /// `TIMER_SIZE_SHINE`: the next frame while a size shines.
    pub(super) fn on_size_shine_timer(&mut self) {
        self.sync_size_fx();
        if self.size_fx.ticking {
            self.invalidate();
        }
    }

    /// Whether any folder's Size cell has an effect to draw (`draw_folder_size`).
    pub(super) fn size_fx_on(&self) -> bool {
        !self.size_fx.shine.is_empty() || !self.size_fx.pops.is_empty()
    }

    /// What an empty Size cell of `r`'s is waiting for (with folder sizes wanted here).
    pub(super) fn blank_size(&self, r: &Row) -> Blank {
        if r.kind != crate::explorer::Kind::Folder || r.shell.is_some() || r.dir_size.is_some() {
            return Blank::Nothing;
        }
        let waiting = self.size_fx.waiting.get(&self.explorer.pane_key());
        match waiting.and_then(|w| w.get(&crate::foldersize::key_of(&r.path))) {
            Some(&since) => Blank::Waiting(since),
            // A search's folders aren't added up: there can be thousands, all over the drives.
            None if !matches!(self.explorer.place, Some(crate::explorer::Place::Search(..))) && crate::foldersize::walks(&r.path) => Blank::Unasked,
            None => Blank::Nothing,
        }
    }

    /// The bar of a folder waiting for its size `since` then, where the figure will be in `cr`.
    pub(super) fn draw_size_bar(&self, g: &Gfx, since: Instant, cr: D2D_RECT_F, base: D2D1_COLOR_F, lit: bool) {
        let up = if crate::motion::enabled() { bar_up(since, Instant::now()) } else { 1.0 };
        self.draw_size_bar_at(g, up, cr, base, lit);
    }

    fn draw_size_bar_at(&self, g: &Gfx, strength: f32, cr: D2D_RECT_F, base: D2D1_COLOR_F, lit: bool) {
        let bw = g.measure_tabular(&wide(BAR_FIGURE), &g.fonts.body).min(cr.right - cr.left - 4.0);
        if strength <= 0.0 || bw < 8.0 {
            return;
        }
        let px = g.px();
        let snap = |v: f32| (v / px).round() * px;
        let (left, top) = (snap(cr.right - bw), snap((cr.top + cr.bottom - BAR_H) / 2.0));
        let bar = D2D_RECT_F { left, top, right: snap(cr.right), bottom: top + snap(BAR_H) };
        // On the solid accent, its own white, a little stronger.
        let colour = if lit { base } else { gfx::rgba(theme::t().text, base.a) };
        let at = |a: f32| D2D1_COLOR_F { a: colour.a * strength * if lit { a * 1.5 } else { a }, ..colour };
        match self.size_fx.sweep(cr.top, Instant::now()).filter(|_| crate::motion::enabled()) {
            Some(p) => {
                let centre = bar.left - BAR_SHINE_HALF + p * (bar.right - bar.left + 2.0 * BAR_SHINE_HALF);
                g.fill_round_shine(bar, BAR_RADIUS, at(BAR_ALPHA), at(BAR_SHINE), centre, BAR_SHINE_HALF);
            }
            None => g.fill_round(bar, BAR_RADIUS, at(BAR_ALPHA)),
        }
    }

    /// Bars (or a cloud status's ring, `sync_icons_drawn`) were drawn this frame: they keep moving.
    pub(super) fn size_bars_drawn(&mut self) {
        let now = Instant::now();
        self.size_fx.epoch.get_or_insert(now);
        self.size_fx.bar_drawn = Some(now);
        self.size_fx_timer();
    }

    /// A folder's Size cell, `text` right-aligned in `cr` in `base`, with its shine or pop. `lit`: on the solid
    /// accent (no shine or flash there, the pop only crossfades). Returns whether it's still popping.
    pub(super) fn draw_folder_size(&self, g: &Gfx, r: &Row, text: &str, cr: D2D_RECT_F, base: D2D1_COLOR_F, lit: bool) -> bool {
        let k = crate::foldersize::key_of(&r.path);
        let now = Instant::now();
        let t = theme::t();
        let font = &g.fonts.body;
        let w = wide(text);
        let bright = if lit { base } else { gfx::rgba(t.text, base.a) };
        let cy = (cr.top + cr.bottom) / 2.0;
        if let Some(p) = self.size_fx.pops.get(&k) {
            let tw = g.measure_tabular(&w, font).min(cr.right - cr.left);
            let cx = cr.right - tw / 2.0;
            let Some(old) = p.old else {
                // A first size: fades in as its bar goes.
                let a = crate::motion::ease_out(secs(p.at, now) / FADE_IN_SECS);
                self.draw_size_bar_at(g, p.bar * (1.0 - a), cr, base, lit);
                g.text_tabular(&w, font, cr, D2D1_COLOR_F { a: base.a * a, ..base }, Align::Right);
                return a < 1.0;
            };
            let e = (secs(p.at, now) / POP_SECS).min(1.0);
            if !lit {
                // The flash, in the text's colour (white on the dark themes): up in a blink, then away.
                let flash = (e / 0.08).min(1.0) * (1.0 - e).powi(2) * 0.16;
                g.fill_round(rect(cx - tw / 2.0 - 7.0, cy - 10.0, tw + 14.0, 20.0), 10.0, gfx::rgba(t.text, flash));
            }
            // The old figure fades out, quickly, so the two hardly overlap (the same one, clicked, stays)...
            let same = format_bytes(old) == text;
            let out = if same { 1.0 } else { crate::motion::ease_out(e / 0.28) };
            if out < 1.0 {
                g.text_tabular(&wide(&format_bytes(old)), font, cr, D2D1_COLOR_F { a: bright.a * (1.0 - out).powi(2), ..bright }, Align::Right);
            }
            // ...as the new one comes in at full white (the text's colour) and settles into the column's grey. Same
            // size throughout (no growing).
            let shown = if same { 1.0 } else { crate::motion::ease_out((e - 0.1).max(0.0) / 0.3) };
            let colour = mix(bright, base, crate::motion::ease_out((e - 0.25).max(0.0) / 0.75));
            g.text_tabular(&w, font, cr, D2D1_COLOR_F { a: colour.a * shown, ..colour }, Align::Right);
            return e < 1.0;
        }
        if let Some(s) = self.size_fx.shine.get(&k).filter(|_| !lit) {
            let up = crate::motion::ease_out(secs(s.since, now) / SHINE_IN);
            let down = s.ended.map_or(1.0, |e| 1.0 - crate::motion::ease_out(secs(e, now) / SHINE_OUT));
            let strength = up * down;
            let tw = g.measure_tabular(&w, font).min(cr.right - cr.left);
            // Dimmed while it's walked (between sweeps too), coming back as the shine goes.
            let dim = D2D1_COLOR_F { a: base.a * (1.0 - SHINE_DIM * strength), ..base };
            if let Some(p) = self.size_fx.sweep(cr.top, now).filter(|_| strength > 0.0) {
                let centre = cr.right - tw - SHINE_HALF + p * (tw + 2.0 * SHINE_HALF);
                g.text_tabular_shine(&w, font, cr, dim, mix(dim, bright, strength), centre, SHINE_HALF, Align::Right);
            } else {
                g.text_tabular(&w, font, cr, dim, Align::Right);
            }
            return false;
        }
        g.text_tabular(&w, font, cr, base, Align::Right);
        false
    }

    /// Folder sizes changed (`folder_sizes_changed`): the column's folders go blank.
    pub(super) fn clear_folder_sizes(&mut self) {
        self.size_fx.shine.clear();
        self.size_fx.pops.clear();
        self.size_fx.waiting.clear();
        self.size_fx.clicked.clear();
        for r in self.explorer.rows.iter_mut() {
            r.dir_size = None;
        }
        if let Some(d) = &mut self.dual {
            for p in d.parked.iter_mut() {
                for r in p.ex.rows.iter_mut() {
                    r.dir_size = None;
                }
            }
        }
    }

    /// `WM_FOLDER_SIZES`: sizes ready, into every pane's rows that show those folders.
    pub(super) fn on_folder_sizes(&mut self) {
        let got = crate::foldersize::take(self.hwnd.0 as isize);
        if got.is_empty() || !self.settings.explorer_folder_sizes {
            return;
        }
        let arrived: Vec<String> = got.iter().map(|(p, _)| crate::foldersize::key_of(p)).collect();
        let sizes: std::collections::HashMap<String, u64> = got.into_iter().filter(|(p, _)| crate::foldersize::walks(p)).map(|(p, n)| (crate::explorer::norm(&p), n)).collect();
        // Sizes that change what the cell says pop (a first one fades in).
        let now = Instant::now();
        let animate = crate::motion::enabled();
        let mut pops: Vec<(String, Option<u64>)> = Vec::new();
        let clicked = &self.size_fx.clicked;
        let mut apply = |rows: &mut [Row]| {
            let mut any = false;
            for r in rows.iter_mut().filter(|r| r.is_folder()) {
                if let Some(&n) = sizes.get(&crate::explorer::norm(&r.path)) {
                    if animate && (r.dir_size.is_none_or(|o| format_bytes(o) != format_bytes(n)) || clicked.contains(&crate::foldersize::key_of(&r.path))) {
                        pops.push((crate::foldersize::key_of(&r.path), r.dir_size));
                    }
                    any |= r.dir_size != Some(n);
                    r.dir_size = Some(n);
                }
            }
            any
        };
        let resort = apply(&mut self.explorer.rows);
        let mut parked_resort = Vec::new();
        if let Some(d) = &mut self.dual {
            for (i, p) in d.parked.iter_mut().enumerate() {
                if apply(&mut p.ex.rows) {
                    parked_resort.push(i);
                }
            }
        }
        for k in &arrived {
            self.size_fx.clicked.remove(k);
        }
        for (k, old) in pops {
            let since = self.size_fx.waiting.values().filter_map(|w| w.get(&k)).min();
            let bar = since.filter(|_| old.is_none()).map_or(0.0, |&s| bar_up(s, now));
            self.size_fx.pops.entry(k).or_insert(Pop { old, bar, at: now });
        }
        if resort {
            self.resort_if_by_size();
        }
        self.for_parked_lists(|i, e| {
            if parked_resort.contains(&i) && by_size(&e.look) {
                let (sort, group) = (e.look.sort, e.look.group);
                e.resort_in_place(sort, group);
            }
        });
        self.invalidate();
    }

    /// F5 and the list's Refresh: the listing, and its folders' sizes added up again (the old ones shown meanwhile).
    pub(super) fn explorer_refresh_all(&mut self) {
        if let Some(f) = self.explorer.folder() {
            crate::foldersize::refresh_under(&f);
        }
        let _ = std::thread::Builder::new().name("icons-changed".into()).spawn(crate::shell_icons::changed);
        self.explorer_refresh();
        self.show_tab_toast("Tab refreshed", false);
    }

    fn resort_if_by_size(&mut self) {
        let e = &mut self.explorer;
        if by_size(&e.look) {
            let (sort, group) = (e.look.sort, e.look.group);
            e.resort_in_place(sort, group);
        }
    }
}

fn by_size(look: &crate::explorer::View) -> bool {
    look.sort.field == crate::folder::SortField::Size && look.xsort.is_none() || look.xsort.is_some_and(|(c, _)| c == ColKind::Size)
}
