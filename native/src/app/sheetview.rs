//! The spreadsheet view: an Excel workbook on screen as Excel shows it, in a card like the text
//! editor's. A formula bar (the cell's address and what's in it: its formula, or its value as stored), column
//! letters and row numbers, the cells (white, Excel's gridlines, fills, borders, fonts, number formats, merged cells,
//! frozen panes), scrollbars, and the sheets' tabs at the foot. View-only: cells are picked and copied, not edited.
//!
//! Mouse: click a cell, drag or Shift+click for a range, a column letter or row number for the whole column or row,
//! the corner for everything; the wheel scrolls (Shift across, Ctrl zooms). With the sheet focused (after a click),
//! the arrows move the cell (Shift extends, Ctrl jumps to the data's edge), Page Up/Down, Home, Ctrl+Home/End, Tab
//! and Enter as Excel's; Ctrl+A selects the data, Ctrl+C copies it as tab-separated text, Ctrl+Page Up/Down change
//! sheets, Escape gives the keys back to the viewer (arrows step through the folder again).
//!
//! The workbook is read in a decode host (`decodehost::workbook`), which a thread of its own waits for: a workbook
//! that breaks the reader closes the host, not Looker.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use windows::Win32::Graphics::DirectWrite::*;

use super::*;
use crate::xlsx::{self, HAlign, Kind, Sheet, VAlign, Workbook};

/// Posted (boxed `Loaded`) when a workbook has been read.
pub(super) const WM_SHEET_LOADED: u32 = WM_APP + 54;

const BAR_H: f32 = 32.0;
const HEAD_H: f32 = 22.0;
const TABS_H: f32 = 34.0;
const SCROLL_MS: f32 = crate::motion::SCROLL_MS;
/// Rows a wheel notch scrolls (Excel's three).
const WHEEL_ROWS: f32 = 3.0;
/// Text's room from a cell's edges (Excel's is about two pixels).
const CELL_PAD: f32 = 2.0;
const GRIDLINE: u32 = crate::imaging::sheet::GRIDLINE;
const SELECT: u32 = 0x217346;

pub(super) struct Loaded {
    path: PathBuf,
    stamp: u64,
    result: Result<Workbook, String>,
}

#[derive(Clone, Default)]
struct SheetState {
    /// Scroll (screen DIPs) of the part past the frozen panes, and its glide.
    x: f32,
    y: f32,
    anim: Option<((f32, f32), (f32, f32), Instant)>,
    anchor: (u32, u32),
    cursor: (u32, u32),
}

/// Where each column and row starts (unzoomed DIPs), up to just past the data; past that every one is the default.
struct Geom {
    sheet: usize,
    cols: Vec<f32>,
    rows: Vec<f32>,
    dw: f32,
    dh: f32,
}

impl Geom {
    fn new(s: &Sheet, sheet: usize) -> Geom {
        let nc = (s.last_col + 2).max(s.cols.iter().map(|c| c.max.min(s.last_col + 256)).max().unwrap_or(0)).max(26).min(xlsx::MAX_COLS);
        let nr = (s.last_row + 2).max(s.rows.last().map_or(0, |r| r.row + 1)).max(50).min(xlsx::MAX_ROWS);
        let mut cols = Vec::with_capacity(nc as usize + 1);
        let mut x = 0.0;
        cols.push(0.0);
        for c in 0..nc {
            x += s.col_width(c);
            cols.push(x);
        }
        let mut rows = Vec::with_capacity(nr as usize + 1);
        let mut y = 0.0;
        rows.push(0.0);
        for r in 0..nr {
            y += s.row_height(r);
            rows.push(y);
        }
        Geom { sheet, cols, rows, dw: s.default_w.max(1.0), dh: s.default_h.max(1.0) }
    }
    fn at(v: &[f32], d: f32, i: u32) -> f32 {
        let n = v.len() - 1;
        if (i as usize) <= n { v[i as usize] } else { v[n] + (i as usize - n) as f32 * d }
    }
    fn index(v: &[f32], d: f32, p: f32, max: u32) -> u32 {
        let n = v.len() - 1;
        let last = v[n];
        let i = if p <= 0.0 {
            0
        } else if p >= last {
            n as u32 + ((p - last) / d) as u32
        } else {
            (v.partition_point(|&e| e <= p) - 1) as u32
        };
        i.min(max - 1)
    }
    fn x(&self, c: u32) -> f32 {
        Self::at(&self.cols, self.dw, c)
    }
    fn y(&self, r: u32) -> f32 {
        Self::at(&self.rows, self.dh, r)
    }
    fn col_at(&self, x: f32) -> u32 {
        Self::index(&self.cols, self.dw, x, xlsx::MAX_COLS)
    }
    fn row_at(&self, y: f32) -> u32 {
        Self::index(&self.rows, self.dh, y, xlsx::MAX_ROWS)
    }
}

#[derive(Clone, Copy, Default)]
struct Rects {
    card: D2D_RECT_F,
    bar: D2D_RECT_F,
    corner: D2D_RECT_F,
    colhead: D2D_RECT_F,
    rowhead: D2D_RECT_F,
    grid: D2D_RECT_F,
    vtrack: D2D_RECT_F,
    htrack: D2D_RECT_F,
    tabs: D2D_RECT_F,
}

pub(super) struct SheetView {
    path: PathBuf,
    stamp: u64,
    /// When the file's stamp was last read (`prepare_sheet` reads it at most every `RECHECK`, not every frame).
    checked: std::time::Instant,
    book: Option<Arc<Workbook>>,
    error: Option<String>,
    active: usize,
    states: Vec<SheetState>,
    pub(super) focused: bool,
    zoom: f32,
    fonts: HashMap<(String, u32, bool, bool, u8, bool), IDWriteTextFormat>,
    geom: Option<Geom>,
    rects: Option<Rects>,
    dragging: bool,
    /// A scrollbar thumb held: (vertical?, where on the thumb it was taken).
    thumb: Option<(bool, f32)>,
    tabs_scroll: f32,
    /// How far the tabs can slide, and the sheet whose tab the last frame had in view (another one slides in).
    tabs_max: f32,
    tab_shown: Option<usize>,
}

impl SheetView {
    fn sheet(&self) -> Option<&Sheet> {
        self.book.as_ref()?.sheets.get(self.active)
    }
    fn state(&mut self) -> &mut SheetState {
        let i = self.active;
        if self.states.len() <= i {
            self.states.resize(i + 1, SheetState::default());
        }
        &mut self.states[i]
    }
    /// The scroll this frame (and whether it's still gliding).
    fn scroll_now(&mut self) -> ((f32, f32), bool) {
        let st = self.state();
        let Some((from, to, t0)) = st.anim else { return ((st.x, st.y), false) };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS).min(1.0);
        if t >= 1.0 || !crate::motion::enabled() {
            st.anim = None;
            (st.x, st.y) = to;
            return (to, false);
        }
        let k = crate::motion::scroll_ease(t);
        ((from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k), true)
    }
    fn target(&mut self) -> (f32, f32) {
        let st = self.state();
        st.anim.map_or((st.x, st.y), |(_, to, _)| to)
    }
    fn geom(&mut self) -> Option<&Geom> {
        let s = self.book.as_ref()?.sheets.get(self.active)?;
        if self.geom.as_ref().is_none_or(|g| g.sheet != self.active) {
            self.geom = Some(Geom::new(s, self.active));
        }
        self.geom.as_ref()
    }
    /// The furthest the scrolled part may go: the data and a view's worth more.
    fn max_scroll(&mut self) -> (f32, f32) {
        let z = self.zoom;
        let Some(r) = self.rects else { return (0.0, 0.0) };
        let Some(s) = self.sheet() else { return (0.0, 0.0) };
        let (lr, lc, fr, fc) = (s.last_row, s.last_col, s.freeze_rows, s.freeze_cols);
        let Some(g) = self.geom() else { return (0.0, 0.0) };
        let (gw, gh) = (r.grid.right - r.grid.left, r.grid.bottom - r.grid.top);
        let w = (g.x(lc + 1) - g.x(fc)) * z;
        let h = (g.y(lr + 1) - g.y(fr)) * z;
        ((w - gw * 0.5).max(0.0), (h - gh * 0.5).max(0.0))
    }
    fn scroll_to(&mut self, x: f32, y: f32, glide: bool) {
        let (mx, my) = self.max_scroll();
        let to = (x.clamp(0.0, mx), y.clamp(0.0, my));
        let (now, _) = self.scroll_now();
        let st = self.state();
        if glide && crate::motion::enabled() {
            st.anim = Some((now, to, Instant::now()));
        } else {
            st.anim = None;
            (st.x, st.y) = to;
        }
    }
    /// The cell under a window point (in the grid or past its edges: clamped to the nearest); anywhere on a merged one is
    /// its top left.
    fn cell_at(&mut self, x: f32, y: f32) -> Option<(u32, u32)> {
        let (r, c) = self.raw_cell_at(x, y)?;
        Some(merged_top(self.sheet()?, r, c))
    }
    fn raw_cell_at(&mut self, x: f32, y: f32) -> Option<(u32, u32)> {
        let z = self.zoom;
        let r = self.rects?;
        let ((sx, sy), _) = self.scroll_now();
        let s = self.sheet()?;
        let (fr, fc) = (s.freeze_rows, s.freeze_cols);
        let g = self.geom()?;
        let (fw, fh) = (g.x(fc) * z, g.y(fr) * z);
        let rx = x - r.grid.left;
        let ry = y - r.grid.top;
        let c = if rx < fw { g.col_at(rx / z) } else { g.col_at((rx + sx) / z).max(fc) };
        let row = if ry < fh { g.row_at(ry / z) } else { g.row_at((ry + sy) / z).max(fr) };
        Some((row, c))
    }
    fn format(&mut self, dw: &IDWriteFactory5, f: &xlsx::Font, z: f32, v: VAlign, wrap: bool) -> Option<IDWriteTextFormat> {
        let size = (f.size * 96.0 / 72.0 * z).max(3.0);
        let key = (f.name.clone(), (size * 10.0) as u32, f.bold, f.italic, v as u8, wrap);
        if let Some(fmt) = self.fonts.get(&key) {
            return Some(fmt.clone());
        }
        let fmt = unsafe {
            let fmt = dw
                .CreateTextFormat(
                    &windows::core::HSTRING::from(crate::imaging::sheet::family(&f.name)),
                    None,
                    if f.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    if f.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    windows::core::w!("en-us"),
                )
                .ok()?;
            fmt.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP }).ok()?;
            fmt.SetParagraphAlignment(match v {
                VAlign::Top => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                VAlign::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                VAlign::Bottom => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
            })
            .ok()?;
            fmt
        };
        if self.fonts.len() > 256 {
            self.fonts.clear();
        }
        self.fonts.insert(key, fmt.clone());
        Some(fmt)
    }
    /// The range picked, top left to bottom right, taking in the whole of every merged area it touches.
    fn range(&mut self) -> (u32, u32, u32, u32) {
        let st = self.state();
        let ((a, b), (c, d)) = (st.anchor, st.cursor);
        let r = (a.min(c), b.min(d), a.max(c), b.max(d));
        self.sheet().map_or(r, |s| with_merges(s, r))
    }
    /// A zoom step: every sheet stays at the cells it shows.
    fn zoom_by(&mut self, k: f32) {
        let z = (self.zoom * k).clamp(0.3, 4.0);
        let k = z / self.zoom;
        self.zoom = z;
        for st in &mut self.states {
            let (x, y) = st.anim.take().map_or((st.x, st.y), |(_, to, _)| to);
            (st.x, st.y) = (x * k, y * k);
        }
        let (x, y) = self.target();
        self.scroll_to(x, y, false);
    }
}

/// How often a workbook on screen checks its file for changes.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

impl App {
    /// Each frame: the workbook showing gets its view (read on a thread the first time).
    pub(super) fn prepare_sheet(&mut self) {
        let want = self.current_path().filter(|_| !self.viewer.held()).filter(|_| self.placeholder.is_none()).filter(|p| format::of_path(p) == format::Format::Sheet).map(Path::to_path_buf);
        let Some(path) = want else {
            if self.sheet.take().is_some_and(|s| s.focused) {
                self.set_ime(false);
            }
            return;
        };
        // The same workbook: is the file still as it was read? Asked at most once a second (a stat each frame was
        // a disk or network round trip per frame).
        if let Some(s) = self.sheet.as_mut().filter(|s| s.path == path) {
            if s.checked.elapsed() < RECHECK {
                return;
            }
            s.checked = std::time::Instant::now();
            if crate::engine::stamp(&path) == s.stamp {
                return;
            }
        }
        let stamp = crate::engine::stamp(&path);
        let focused = self.sheet.as_ref().is_some_and(|s| s.focused);
        self.sheet = Some(SheetView {
            path: path.clone(),
            stamp,
            checked: std::time::Instant::now(),
            book: None,
            error: None,
            active: 0,
            states: Vec::new(),
            focused,
            zoom: 1.0,
            fonts: HashMap::new(),
            geom: None,
            rects: None,
            dragging: false,
            thumb: None,
            tabs_scroll: 0.0,
            tabs_max: 0.0,
            tab_shown: None,
        });
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("sheet-read".into())
            .spawn(move || {
                let result = crate::decodehost::workbook(&path).unwrap_or_else(|| crate::imaging::sheet::open(&path));
                let boxed = Box::new(Loaded { path, stamp, result });
                unsafe {
                    let p = Box::into_raw(boxed);
                    if PostMessageW(Some(HWND(hwnd as _)), WM_SHEET_LOADED, WPARAM(0), LPARAM(p as isize)).is_err() {
                        drop(Box::from_raw(p));
                    }
                }
            })
            .ok();
    }

    /// A workbook came back: the view waiting for it takes it (`loaded` is left for another preview's otherwise).
    pub(super) fn on_sheet_loaded(&mut self, loaded: &mut Option<Loaded>) {
        let Some(sv) = self.sheet.as_mut() else { return };
        if !loaded.as_ref().is_some_and(|l| l.path == sv.path && l.stamp == sv.stamp) {
            return;
        }
        let l = loaded.take().unwrap();
        match l.result {
            Ok(book) => {
                // The first sheet that isn't hidden.
                sv.active = book.sheets.iter().position(|s| !s.hidden).unwrap_or(0);
                sv.book = Some(Arc::new(book));
            }
            Err(e) => sv.error = Some(e),
        }
        self.invalidate();
    }

    /// A workbook is showing and has been read.
    pub(super) fn sheet_loaded(&self) -> bool {
        self.sheet_shown() && self.sheet.as_ref().is_some_and(|s| s.book.is_some())
    }

    pub(super) fn sheet_file(&self) -> Option<(PathBuf, u64)> {
        self.sheet.as_ref().filter(|_| self.sheet_loaded()).map(|s| (s.path.clone(), s.stamp))
    }

    /// Where the cells are drawn (the find bar sits at their top right).
    pub(super) fn sheet_grid_rect(&self) -> Option<D2D_RECT_F> {
        self.sheet.as_ref()?.rects.map(|r| r.grid)
    }

    /// Every visible sheet's cells containing `q` (ignoring case), as (sheet, row, column), sheet by sheet, row by row.
    pub(super) fn sheet_find(&self, q: &str) -> Vec<(usize, usize, usize)> {
        let q = q.trim().to_lowercase();
        let Some(book) = self.sheet.as_ref().and_then(|s| s.book.as_ref()) else { return Vec::new() };
        if q.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (i, s) in book.sheets.iter().enumerate().filter(|(_, s)| !s.hidden) {
            for row in &s.rows {
                for cell in &row.cells {
                    if !cell.text.is_empty() && cell.text.to_lowercase().contains(&q) {
                        out.push((i, row.row as usize, cell.col as usize));
                        if out.len() >= 100_000 {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }

    /// The sheet and cell showing, where a new find starts from.
    pub(super) fn sheet_here(&self) -> Option<(usize, usize, usize)> {
        let s = self.sheet.as_ref()?;
        let (r, c) = s.states.get(s.active).map_or((0, 0), |st| st.anchor);
        Some((s.active, r as usize, c as usize))
    }

    /// A find's match: its sheet comes up, the cell is picked and scrolled into view.
    pub(super) fn sheet_show_cell(&mut self, sheet: usize, r: u32, c: u32) {
        let Some(sv) = self.sheet.as_mut() else { return };
        if sv.active != sheet {
            sv.active = sheet;
            sv.geom = None;
        }
        let at = sv.sheet().map_or((r, c), |s| merged_top(s, r, c));
        let st = sv.state();
        st.anchor = at;
        st.cursor = at;
        self.sheet_reveal();
        self.invalidate();
    }

    pub(super) fn sheet_shown(&self) -> bool {
        self.sheet.is_some() && self.placeholder.is_none()
    }

    pub(super) fn sheet_focused(&self) -> bool {
        self.sheet_shown() && self.sheet.as_ref().is_some_and(|s| s.focused)
    }

    pub(super) fn sheet_blur(&mut self) {
        if let Some(s) = self.sheet.as_mut().filter(|s| s.focused) {
            s.focused = false;
            self.invalidate();
        }
    }

    pub(super) fn sheet_animating(&self) -> bool {
        self.sheet.as_ref().is_some_and(|s| s.states.get(s.active).is_some_and(|st| st.anim.is_some()))
    }

    /// The status row's part: how many sheets, and which.
    pub(super) fn sheet_status(&self) -> Option<String> {
        let s = self.sheet.as_ref()?;
        let book = s.book.as_ref()?;
        let shown: Vec<&Sheet> = book.sheets.iter().filter(|s| !s.hidden).collect();
        let mut out = if shown.len() == 1 { "1 sheet".to_string() } else { format!("{} sheets", shown.len()) };
        if book.truncated {
            out.push_str(&format!(" (the first {} cells)", xlsx::MAX_CELLS));
        }
        Some(out)
    }

    fn sheet_rects(&self) -> Option<Rects> {
        let a = self.image_area();
        let card = D2D_RECT_F {
            left: a.left + (12.0 - self.left_inset()).max(0.0),
            top: a.top,
            right: a.right - (12.0 - self.right_inset()).max(0.0),
            bottom: a.bottom + self.preview_pad() - 12.0,
        };
        let card = self.on_page_rect(card);
        if card.right - card.left < 200.0 || card.bottom - card.top < 150.0 {
            return None;
        }
        let s = self.sheet.as_ref()?;
        let last = s.sheet().map_or(100, |s| s.last_row + 60);
        let digits = (last + 1).to_string().len() as f32;
        let z = s.zoom;
        let rh_w = (12.0 + digits * 7.5 * z.max(0.75)).max(36.0);
        let head_h = (HEAD_H * z.clamp(0.8, 1.6)).round();
        let on_page = self.on_page();
        let top = card.top + BAR_H + if on_page { 6.0 } else { 0.0 };
        let foot = card.bottom - TABS_H;
        let track = ui::SCROLL_W + 6.0;
        let grid = D2D_RECT_F { left: card.left + rh_w, top: top + head_h, right: card.right - track, bottom: foot - track };
        Some(Rects {
            card,
            // On the page, a box of its own over the cells.
            bar: if on_page { D2D_RECT_F { left: grid.left, top: card.top, right: grid.right, bottom: card.top + BAR_H } } else { D2D_RECT_F { left: card.left, top: card.top, right: card.right, bottom: top } },
            corner: D2D_RECT_F { left: card.left, top, right: grid.left, bottom: grid.top },
            colhead: D2D_RECT_F { left: grid.left, top, right: grid.right, bottom: grid.top },
            rowhead: D2D_RECT_F { left: card.left, top: grid.top, right: grid.left, bottom: grid.bottom },
            grid,
            vtrack: D2D_RECT_F { left: card.right - 4.0 - ui::SCROLL_W, top: grid.top + 2.0, right: card.right - 4.0, bottom: grid.bottom - 2.0 },
            htrack: D2D_RECT_F { left: grid.left + 2.0, top: foot - 4.0 - ui::SCROLL_W, right: grid.right - 2.0, bottom: foot - 4.0 },
            tabs: D2D_RECT_F { left: if on_page { grid.left - 10.0 } else { card.left }, top: foot, right: card.right, bottom: card.bottom },
        })
    }

    pub(super) fn draw_sheet_view(&mut self, g: &Gfx) {
        if !self.sheet_shown() {
            return;
        }
        let Some(r) = self.sheet_rects() else { return };
        let t = theme::t();
        // On the page the cells are the picture, rounded like a sheet of paper; the letters, the numbers, the formula and
        // the tabs are round it, with no card.
        let on_page = self.on_page();
        if !on_page {
            ui::shadow(g, r.card, 9.0);
            g.fill_round(r.card, 9.0, rgb(t.sidebar));
            ui::stroke(g, r.card, 9.0, rgb(t.divider));
        }
        self.hits.add(Hit::SheetCard, r.card);
        let sv = self.sheet.as_mut().unwrap();
        sv.rects = Some(r);
        if sv.book.is_none() {
            let msg = sv.error.clone().map_or("Loading\u{2026}".to_string(), |e| format!("Can't show this workbook: {e}"));
            g.text(&wide(&msg), &g.fonts.body, r.grid, rgb(t.label), Align::Center);
            return;
        }
        let dw = g.text.dwrite.clone();
        let book = sv.book.clone().unwrap();
        let z = sv.zoom;
        let ((sx, sy), _) = sv.scroll_now();
        let focused = sv.focused;
        let (r0, c0, r1, c1) = sv.range();
        // The active cell is where the pick began (Excel's): the formula bar shows it and the wash leaves it clear.
        let cursor = sv.state().anchor;
        let active = sv.active;
        let sheet = &book.sheets[active];
        // The active cell, all of it when it's a merged one.
        let one = merged(sheet, cursor.0, cursor.1);
        sv.geom();
        let geom = sv.geom.take().unwrap();
        let (fr, fc) = (sheet.freeze_rows, sheet.freeze_cols);
        let (fw, fh) = ((geom.x(fc) * z).min(r.grid.right - r.grid.left), (geom.y(fr) * z).min(r.grid.bottom - r.grid.top));
        // Window x of a column's left edge, y of a row's top.
        let sxf = |c: u32| r.grid.left + geom.x(c) * z - if c >= fc { sx } else { 0.0 };
        let syf = |row: u32| r.grid.top + geom.y(row) * z - if row >= fr { sy } else { 0.0 };
        // A column's right edge and a row's bottom, as the column or row itself scrolls (the next one's left edge
        // would scroll away from a frozen pane's last column).
        let sxe = |c: u32| r.grid.left + geom.x(c + 1) * z - if c >= fc { sx } else { 0.0 };
        let sye = |row: u32| r.grid.top + geom.y(row + 1) * z - if row >= fr { sy } else { 0.0 };
        let (gw, gh) = (r.grid.right - r.grid.left, r.grid.bottom - r.grid.top);
        let col_span = |frozen: bool| -> (u32, u32) {
            if frozen {
                (0, fc)
            } else {
                let a = geom.col_at((fw + sx) / z).max(fc);
                (a, geom.col_at((gw + sx) / z).max(a) + 1)
            }
        };
        let row_span = |frozen: bool| -> (u32, u32) {
            if frozen {
                (0, fr)
            } else {
                let a = geom.row_at((fh + sy) / z).max(fr);
                (a, geom.row_at((gh + sy) / z).max(a) + 1)
            }
        };

        // The cells: white, then per region (frozen and scrolled rows by frozen and scrolled columns) their fills,
        // gridlines and borders, then their text.
        let rounded = on_page && g.push_round_clip(r.grid, 10.0);
        g.fill(r.grid, rgb(0xFFFFFF));
        let regions = [(true, true), (true, false), (false, true), (false, false)];
        for (frow, fcol) in regions {
            let (ra, rb) = row_span(frow);
            let (ca, cb) = col_span(fcol);
            if ra >= rb || ca >= cb {
                continue;
            }
            let clip = D2D_RECT_F {
                left: if fcol { r.grid.left } else { r.grid.left + fw },
                right: if fcol { r.grid.left + fw } else { r.grid.right },
                top: if frow { r.grid.top } else { r.grid.top + fh },
                bottom: if frow { r.grid.top + fh } else { r.grid.bottom },
            };
            g.push_clip(clip);
            self.draw_sheet_region(g, &dw, &book, sheet, (ra, rb), (ca, cb), &[&sxf, &sxe, &syf, &sye], z, clip);
            g.pop_clip();
        }
        // Frozen panes' edges.
        if fc > 0 {
            g.fill(rect(r.grid.left + fw - 0.5, r.grid.top, 1.0, gh), rgb(0xA6A6A6));
        }
        if fr > 0 {
            g.fill(rect(r.grid.left, r.grid.top + fh - 0.5, gw, 1.0), rgb(0xA6A6A6));
        }
        // A find's matches: every matched cell lit, the current one brighter, popping when it changes.
        let (found, pop) = self.find_cells_on(active);
        if !found.is_empty() {
            g.push_clip(r.grid);
            for &(fr_, fc_, current) in &found {
                let m = D2D_RECT_F { left: sxf(fc_), top: syf(fr_), right: sxe(fc_), bottom: sye(fr_) };
                if m.right < r.grid.left || m.left > r.grid.right || m.bottom < r.grid.top || m.top > r.grid.bottom {
                    continue;
                }
                g.fill(m, rgba(if current { 0xFF8A1F } else { 0xFFD84D }, if current { 0.45 } else { 0.4 }));
                if let (true, Some(t)) = (current, pop) {
                    let k = crate::motion::ease_out(t);
                    let grow = (1.0 - k) * ((m.bottom - m.top) * 1.2 + 14.0);
                    let big = D2D_RECT_F { left: m.left - grow, top: m.top - grow, right: m.right + grow, bottom: m.bottom + grow };
                    g.fill_round(big, 3.0 + grow * 0.3, rgba(0xFF8A1F, 0.5 * k * (1.0 - t)));
                    g.outline_round(big, 3.0 + grow * 0.3, rgba(0xFF8A1F, 1.0 - t), 2.5);
                }
            }
            g.pop_clip();
        }
        // The pick: a wash over the range, the cell with the keys left clear, a green edge round it all (Excel's).
        g.push_clip(r.grid);
        let (x0, x1) = (sxf(c0).max(r.grid.left - 4.0), sxe(c1).min(r.grid.right + 4.0));
        let (y0, y1) = (syf(r0).max(r.grid.top - 4.0), sye(r1).min(r.grid.bottom + 4.0));
        if x1 > x0 && y1 > y0 {
            if (r0, c0, r1, c1) != one {
                g.fill(D2D_RECT_F { left: x0, top: y0, right: x1, bottom: y1 }, rgba(SELECT, 0.12));
                let (ar, ac, br, bc) = one;
                let clear = D2D_RECT_F { left: sxf(ac), top: syf(ar), right: sxe(bc), bottom: sye(br) };
                g.fill(clear, rgb(0xFFFFFF));
                // The cursor cell's own text shows through again.
                g.push_clip(clear);
                self.draw_sheet_region(g, &dw, &book, sheet, (ar, ar + 1), (ac, ac + 1), &[&sxf, &sxe, &syf, &sye], z, clear);
                g.pop_clip();
            }
            let edge = rgba(SELECT, if focused { 1.0 } else { 0.55 });
            let o = D2D_RECT_F { left: x0 - 1.0, top: y0 - 1.0, right: x1 + 1.0, bottom: y1 + 1.0 };
            g.outline_round(o, 0.0, edge, 2.0);
        }
        g.pop_clip();
        if rounded {
            g.pop_layer();
        }

        // Column letters and row numbers, the picked ones lit.
        if !on_page {
            let head_bg = rgb(t.sidebar);
            g.fill(r.colhead, head_bg);
            g.fill(r.rowhead, head_bg);
            g.fill(r.corner, head_bg);
        }
        let lit = rgba(SELECT, if on_page { 0.0 } else { 0.16 });
        let head_line = rgba(t.divider, if on_page { 0.0 } else { 1.0 });
        for frozen in [true, false] {
            let (ca, cb) = col_span(frozen);
            let clip = D2D_RECT_F { left: if frozen { r.colhead.left } else { r.colhead.left + fw }, right: if frozen { r.colhead.left + fw } else { r.colhead.right }, ..r.colhead };
            g.push_clip(clip);
            for c in ca..cb {
                let (a, b) = (sxf(c), sxe(c));
                if b - a < 1.0 {
                    continue;
                }
                let cell = D2D_RECT_F { left: a, right: b, ..r.colhead };
                if c >= c0 && c <= c1 {
                    g.fill(cell, lit);
                }
                g.fill(rect(b - 0.5, cell.top + 4.0, 1.0, cell.bottom - cell.top - 8.0), head_line);
                g.text(&wide(&xlsx::col_name(c)), &g.fonts.caption, cell, rgb(if c >= c0 && c <= c1 { t.text } else { t.label }), Align::Center);
            }
            g.pop_clip();
            let (ra, rb) = row_span(frozen);
            let clip = D2D_RECT_F { top: if frozen { r.rowhead.top } else { r.rowhead.top + fh }, bottom: if frozen { r.rowhead.top + fh } else { r.rowhead.bottom }, ..r.rowhead };
            g.push_clip(clip);
            for row in ra..rb {
                let (a, b) = (syf(row), sye(row));
                if b - a < 1.0 {
                    continue;
                }
                let cell = D2D_RECT_F { top: a, bottom: b, ..r.rowhead };
                if row >= r0 && row <= r1 {
                    g.fill(cell, lit);
                }
                g.fill(rect(cell.left + 4.0, b - 0.5, cell.right - cell.left - 8.0, 1.0), head_line);
                g.text(&wide(&(row + 1).to_string()), &g.fonts.caption, cell, rgb(if row >= r0 && row <= r1 { t.text } else { t.label }), Align::Center);
            }
            g.pop_clip();
        }
        g.fill(rect(r.colhead.left, r.colhead.bottom - 0.5, r.colhead.right - r.colhead.left, 1.0), head_line);
        g.fill(rect(r.rowhead.right - 0.5, r.colhead.top, 1.0, r.rowhead.bottom - r.colhead.top), head_line);
        self.hits.add(Hit::SheetCorner, r.corner);
        self.hits.add(Hit::SheetColHeader, r.colhead);
        self.hits.add(Hit::SheetRowHeader, r.rowhead);
        self.hits.add(Hit::SheetGrid, r.grid);

        // The formula bar: the address, and the cell's formula or value.
        let name = if (r0, c0, r1, c1) == one {
            format!("{}{}", xlsx::col_name(c0), r0 + 1)
        } else {
            format!("{}{}:{}{}", xlsx::col_name(c0), r0 + 1, xlsx::col_name(c1), r1 + 1)
        };
        let content = sheet.cell(cursor.0, cursor.1).map_or(String::new(), |c| match &c.formula {
            Some(f) => format!("={f}"),
            None if c.kind == Kind::Number => c.raw.clone(),
            None => c.text.clone(),
        });
        let name_r = rect(r.bar.left + 10.0, r.bar.top + 5.0, 88.0, BAR_H - 10.0);
        if on_page {
            g.fill_round(r.bar, ui::CONTROL_R, ui::field_fill(&t, 0.0));
        } else {
            g.fill_round(name_r, ui::R_SMALL, rgb(t.field));
        }
        let (name_at, align) = if on_page { (D2D_RECT_F { left: name_r.left + 4.0, ..name_r }, Align::Left) } else { (name_r, Align::Center) };
        g.text_tabular(&wide(&name), &g.fonts.body, name_at, rgb(t.text), align);
        g.text(&wide("fx"), &g.fonts.body, rect(name_r.right + 8.0, r.bar.top, 20.0, BAR_H), rgb(t.label), Align::Center);
        let content_r = D2D_RECT_F { left: name_r.right + 36.0, right: r.bar.right - 12.0, ..r.bar };
        g.text(&wide(&content.replace('\n', " ")), &g.fonts.body, content_r, rgb(t.text), Align::Left);
        g.fill(rect(r.bar.left, r.bar.bottom - 0.5, r.bar.right - r.bar.left, 1.0), head_line);

        // Scrollbars.
        let sv = self.sheet.as_mut().unwrap();
        sv.geom = Some(geom);
        let (mx, my) = sv.max_scroll();
        let (held_v, held_h) = (sv.thumb.is_some_and(|(v, _)| v), sv.thumb.is_some_and(|(v, _)| !v));
        for (vertical, track, max, pos, view, hit, held) in [(true, r.vtrack, my, sy, gh - fh, Hit::SheetVScroll, held_v), (false, r.htrack, mx, sx, gw - fw, Hit::SheetHScroll, held_h)] {
            if max <= 0.5 {
                continue;
            }
            let len = if vertical { track.bottom - track.top } else { track.right - track.left };
            let total = max + view;
            let thumb_len = (len * view / total).max(28.0).min(len);
            let at = (len - thumb_len) * (pos / max).clamp(0.0, 1.0);
            let thumb = if vertical { D2D_RECT_F { top: track.top + at, bottom: track.top + at + thumb_len, ..track } } else { D2D_RECT_F { left: track.left + at, right: track.left + at + thumb_len, ..track } };
            let wide_hit = D2D_RECT_F { left: track.left - 2.0, top: track.top - 2.0, right: track.right + 2.0, bottom: track.bottom + 2.0 };
            self.hits.add(hit, wide_hit);
            let lit = self.fades.hover(hit, held || self.hover == Some(hit));
            ui::scroll_thumb(g, thumb, lit);
        }

        // The sheets' tabs (hidden sheets left out).
        g.fill(rect(r.tabs.left + 8.0, r.tabs.top, r.tabs.right - r.tabs.left - 16.0, 1.0), head_line);
        let sv = self.sheet.as_ref().unwrap();
        let tabs_scroll = sv.tabs_scroll;
        g.push_clip(D2D_RECT_F { left: r.tabs.left + 6.0, right: r.tabs.right - 6.0, ..r.tabs });
        self.hits.add(Hit::SheetTabs, r.tabs);
        let first = r.tabs.left + 10.0;
        let mut x = first - tabs_scroll;
        let mut at = (0.0, 0.0);
        for (i, s) in book.sheets.iter().enumerate().filter(|(_, s)| !s.hidden) {
            let label = wide(&s.name);
            let w = g.measure(&label, &g.fonts.body).ceil() + 28.0;
            if i == active {
                at = (x + tabs_scroll - first, x + tabs_scroll - first + w);
            }
            let tab = rect(x, r.tabs.top + 4.0, w, TABS_H - 8.0);
            let hit = Hit::SheetTab(i as u16);
            self.hits.add(hit, tab);
            let st = self.state(hit, true);
            let on = i == active;
            let fg = ui::button_frame(g, tab, ui::Kind::Toggle(on), &st);
            g.text(&label, &g.fonts.body, tab, fg, Align::Center);
            if on && !on_page {
                g.fill(rect(tab.left + 10.0, tab.bottom - 2.5, w - 20.0, 2.0), rgb(SELECT));
            }
            x += w + 4.0;
        }
        g.pop_clip();
        // The tabs slide no further than their end, and a sheet reached by a key or a find has its tab in view.
        let room = r.tabs.right - 10.0 - first;
        let sv = self.sheet.as_mut().unwrap();
        sv.tabs_max = (x + tabs_scroll - 4.0 - first - room).max(0.0);
        let mut to = tabs_scroll;
        if sv.tab_shown != Some(active) {
            sv.tab_shown = Some(active);
            to = to.max(at.1 - room).min(at.0);
        }
        to = to.clamp(0.0, sv.tabs_max);
        if (to - tabs_scroll).abs() > 0.5 {
            sv.tabs_scroll = to;
            self.invalidate();
        }
    }

    /// One region of cells: fills, gridlines, borders, then text (which may run on into empty neighbours).
    #[allow(clippy::too_many_arguments)]
    fn draw_sheet_region(&mut self, g: &Gfx, dw: &IDWriteFactory5, book: &Workbook, sheet: &Sheet, (ra, rb): (u32, u32), (ca, cb): (u32, u32), edges: &[&dyn Fn(u32) -> f32; 4], z: f32, clip: D2D_RECT_F) {
        // Window edges: a column's left and right, a row's top and bottom.
        let [sxf, sxe, syf, sye] = *edges;
        let first_row = sheet.rows.partition_point(|r| r.row < ra);
        let rows = sheet.rows[first_row..].iter().take_while(|r| r.row < rb);
        // Whole rows' and columns' fills and borders, where no cell is stored.
        let blanks = sheet.blanks((ra, rb), (ca, cb));
        let blank_fills = |grow: f32| {
            for &(row, c, s) in &blanks {
                if let Some(fill) = book.style(s).fill {
                    g.fill(D2D_RECT_F { left: sxf(c) - grow, top: syf(row) - grow, right: sxe(c) + grow, bottom: sye(row) + grow }, rgb(fill));
                }
            }
        };
        // Fills.
        blank_fills(0.0);
        for row in rows.clone() {
            let first = row.cells.partition_point(|c| c.col < ca);
            for cell in row.cells[first..].iter().take_while(|c| c.col < cb) {
                if let Some(fill) = book.style(cell.style).fill {
                    let (r0, c0, r1, c1) = merged(sheet, row.row, cell.col);
                    g.fill(D2D_RECT_F { left: sxf(c0), top: syf(r0), right: sxe(c1), bottom: sye(r1) }, rgb(fill));
                }
            }
        }
        // Gridlines, not inside merged areas or over fills.
        if sheet.gridlines {
            let c = rgb(GRIDLINE);
            for col in ca..=cb {
                let x = if col == cb { sxe(cb - 1) } else { sxf(col) }.round() - 0.5;
                if x >= clip.left - 1.0 && x <= clip.right + 1.0 {
                    g.fill(rect(x, clip.top, 1.0, clip.bottom - clip.top), c);
                }
            }
            for row in ra..=rb {
                let y = if row == rb { sye(rb - 1) } else { syf(row) }.round() - 0.5;
                if y >= clip.top - 1.0 && y <= clip.bottom + 1.0 {
                    g.fill(rect(clip.left, y, clip.right - clip.left, 1.0), c);
                }
            }
            for m in &sheet.merges {
                if m.r1 < ra || m.r0 >= rb || m.c1 < ca || m.c0 >= cb {
                    continue;
                }
                let fill = sheet.cell(m.r0, m.c0).and_then(|c| book.style(c.style).fill).unwrap_or(0xFFFFFF);
                g.fill(D2D_RECT_F { left: sxf(m.c0) + 0.5, top: syf(m.r0) + 0.5, right: sxe(m.c1) - 0.5, bottom: sye(m.r1) - 0.5 }, rgb(fill));
            }
            // A filled cell hides its own gridlines, as in Excel.
            blank_fills(0.5);
            for row in rows.clone() {
                let first = row.cells.partition_point(|c| c.col < ca);
                for cell in row.cells[first..].iter().take_while(|c| c.col < cb) {
                    if let Some(fill) = book.style(cell.style).fill {
                        if sheet.merge_at(row.row, cell.col).is_none() {
                            g.fill(D2D_RECT_F { left: sxf(cell.col) - 0.5, top: syf(row.row) - 0.5, right: sxe(cell.col) + 0.5, bottom: sye(row.row) + 0.5 }, rgb(fill));
                        }
                    }
                }
            }
        }
        // Borders.
        let draw_borders = |b: &xlsx::Borders, (r0, c0, r1, c1): (u32, u32, u32, u32)| {
            let (l, t, rr, bb) = (sxf(c0), syf(r0), sxe(c1), sye(r1));
            for (line, side) in [(b.left, 0), (b.top, 1), (b.right, 2), (b.bottom, 3)] {
                let Some(ln) = line else { continue };
                let w = (ln.width * z).max(1.0);
                let r = match side {
                    0 => rect(l - w / 2.0, t, w, bb - t),
                    1 => rect(l, t - w / 2.0, rr - l, w),
                    2 => rect(rr - w / 2.0, t, w, bb - t),
                    _ => rect(l, bb - w / 2.0, rr - l, w),
                };
                g.fill(r, rgb(ln.color));
            }
        };
        for &(row, c, s) in &blanks {
            draw_borders(&book.style(s).borders, (row, c, row, c));
        }
        for row in rows.clone() {
            let first = row.cells.partition_point(|c| c.col < ca);
            for cell in row.cells[first..].iter().take_while(|c| c.col < cb) {
                draw_borders(&book.style(cell.style).borders, merged(sheet, row.row, cell.col));
            }
        }
        // Text.
        for row in rows {
            let first = row.cells.partition_point(|c| c.col < ca);
            // Text that starts left of the region but runs into it.
            let from = row.cells[..first].iter().rposition(|c| !c.text.is_empty()).filter(|&i| ca - row.cells[i].col <= 32).unwrap_or(first);
            for cell in row.cells[from..].iter().take_while(|c| c.col < cb) {
                if cell.text.is_empty() {
                    continue;
                }
                let st = book.style(cell.style);
                let (r0, c0, r1, c1) = merged(sheet, row.row, cell.col);
                if (r0, c0) != (row.row, cell.col) {
                    continue;
                }
                let mut area = D2D_RECT_F { left: sxf(c0), top: syf(r0), right: sxe(c1), bottom: sye(r1) };
                if area.right - area.left < 2.0 || area.bottom - area.top < 2.0 {
                    continue;
                }
                let Some(fmt) = self.sheet.as_mut().and_then(|s| s.format(dw, &st.font, z, st.v, st.wrap)) else { continue };
                let align = match (st.h, cell.kind) {
                    (HAlign::Center, _) | (HAlign::General, Kind::Bool | Kind::Error) => Align::Center,
                    (HAlign::Right, _) | (HAlign::General, Kind::Number) => Align::Right,
                    _ => Align::Left,
                };
                let text16 = wide(&cell.text);
                let pad = CELL_PAD * z + st.indent as f32 * 9.0 * z;
                let width = g.measure(&text16, &fmt);
                let room = area.right - area.left - 2.0 * pad;
                let mut shown = text16;
                let mut pad = pad;
                // A number that only needs the padding takes it, as Excel's do (hashes only when it can't fit at all).
                let full = area.right - area.left - 2.0;
                // General numbers give up decimals to fit, as in Excel ("4202.1105" in a narrow column: "4202.111").
                if width > full && cell.kind == Kind::Number && st.numfmt.eq_ignore_ascii_case("general") {
                    if let Ok(v) = cell.raw.trim().parse::<f64>() {
                        let places = cell.text.split_once('.').map_or(0, |(_, d)| d.len());
                        for d in (0..places).rev() {
                            let s = wide(&xlsx::numfmt::general_places(v, d));
                            let w = g.measure(&s, &fmt);
                            if w <= full {
                                shown = s;
                                pad = ((area.right - area.left - w) / 2.0).clamp(1.0, pad);
                                break;
                            }
                        }
                    }
                }
                let width = g.measure(&shown, &fmt);
                if width > room && cell.kind == Kind::Number && width <= full {
                    pad = ((area.right - area.left - width) / 2.0).clamp(1.0, pad);
                } else if width > room && !st.wrap && sheet.merge_at(row.row, cell.col).is_none() {
                    if cell.kind == Kind::Number {
                        // A number that doesn't fit is hashes, as in Excel.
                        let hw = g.measure(&wide("#"), &fmt).max(1.0);
                        shown = wide(&"#".repeat(((room / hw).floor() as usize).max(1)));
                    } else {
                        // Text runs on over empty cells beside it (right, or left for right-aligned text).
                        let empty = |c: u32| sheet.cell(row.row, c).is_none_or(|x| x.text.is_empty());
                        let mut need = width - room;
                        if align != Align::Right {
                            let mut c = c1 + 1;
                            while need > 0.0 && c < cb + 32 && empty(c) {
                                let w = sxe(c) - sxf(c);
                                area.right += if align == Align::Center { w / 2.0 } else { w };
                                if align == Align::Center {
                                    area.left -= w / 2.0;
                                }
                                need -= w;
                                c += 1;
                            }
                        } else {
                            let mut c = c0;
                            while need > 0.0 && c > 0 && empty(c - 1) {
                                let w = sxe(c - 1) - sxf(c - 1);
                                area.left -= w;
                                need -= w;
                                c -= 1;
                            }
                        }
                    }
                }
                let inner = D2D_RECT_F { left: area.left + pad, right: area.right - pad, top: area.top + 1.0, bottom: area.bottom - 1.0 };
                let color = cell.color.or(st.font.color).unwrap_or(0);
                g.push_clip(D2D_RECT_F { left: area.left + 1.0, right: area.right - 1.0, ..area });
                g.text(&shown, &fmt, inner, rgb(color), align);
                if st.font.underline || st.font.strike {
                    let w = g.measure(&shown, &fmt).min(inner.right - inner.left);
                    let x = match align {
                        Align::Left => inner.left,
                        Align::Right => inner.right - w,
                        Align::Center => (inner.left + inner.right - w) / 2.0,
                    };
                    let size = st.font.size * 96.0 / 72.0 * z;
                    let base = match st.v {
                        VAlign::Bottom => inner.bottom - size * 0.28,
                        VAlign::Center => (inner.top + inner.bottom) / 2.0 + size * 0.42,
                        VAlign::Top => inner.top + size * 1.0,
                    };
                    let th = (size / 14.0).max(1.0);
                    if st.font.underline {
                        g.fill(rect(x, base + th, w, th), rgb(color));
                    }
                    if st.font.strike {
                        g.fill(rect(x, base - size * 0.3, w, th), rgb(color));
                    }
                }
                g.pop_clip();
            }
        }
    }

    // --- Input ----------------------------------------------------------------------------------------------

    /// A press in the view: a cell (Shift extends), a column letter, a row number, the corner, a scrollbar.
    pub(super) fn sheet_press(&mut self, h: Hit, x: f32, y: f32) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let Some(sv) = self.sheet.as_mut() else { return };
        if sv.book.is_none() {
            return;
        }
        sv.focused = true;
        self.explorer.focused = false;
        let sv = self.sheet.as_mut().unwrap();
        match h {
            Hit::SheetGrid => {
                if let Some(cell) = sv.cell_at(x, y) {
                    let st = sv.state();
                    st.cursor = cell;
                    if !shift {
                        st.anchor = cell;
                    }
                    sv.dragging = true;
                }
            }
            Hit::SheetColHeader => {
                if let Some((_, c)) = sv.raw_cell_at(x, sv.rects.map_or(y, |r| r.grid.top + 1.0)) {
                    let st = sv.state();
                    if !shift {
                        st.anchor = (0, c);
                    }
                    st.cursor = (xlsx::MAX_ROWS - 1, c);
                }
            }
            Hit::SheetRowHeader => {
                if let Some((r, _)) = sv.raw_cell_at(sv.rects.map_or(x, |r| r.grid.left + 1.0), y) {
                    let st = sv.state();
                    if !shift {
                        st.anchor = (r, 0);
                    }
                    st.cursor = (r, xlsx::MAX_COLS - 1);
                }
            }
            Hit::SheetCorner => {
                let st = sv.state();
                st.anchor = (0, 0);
                st.cursor = (xlsx::MAX_ROWS - 1, xlsx::MAX_COLS - 1);
            }
            Hit::SheetVScroll | Hit::SheetHScroll => {
                let vertical = h == Hit::SheetVScroll;
                sv.thumb = Some((vertical, 0.0));
                self.sheet_thumb_to(x, y);
            }
            _ => {}
        }
        self.invalidate();
    }

    /// The pointer moved with the button down: the range follows it (scrolling past the edges), or the thumb does.
    pub(super) fn sheet_drag(&mut self, x: f32, y: f32) {
        let Some(sv) = self.sheet.as_mut() else { return };
        if sv.thumb.is_some() {
            self.sheet_thumb_to(x, y);
            return;
        }
        if !sv.dragging {
            return;
        }
        let Some(r) = sv.rects else { return };
        let push = |v: f32, lo: f32, hi: f32| if v < lo { (v - lo).max(-60.0) } else if v > hi { (v - hi).min(60.0) } else { 0.0 };
        let (dx, dy) = (push(x, r.grid.left, r.grid.right), push(y, r.grid.top, r.grid.bottom));
        if dx != 0.0 || dy != 0.0 {
            let (tx, ty) = sv.target();
            sv.scroll_to(tx + dx * 0.5, ty + dy * 0.5, false);
        }
        let (cx, cy) = (x.clamp(r.grid.left + 1.0, r.grid.right - 1.0), y.clamp(r.grid.top + 1.0, r.grid.bottom - 1.0));
        if let Some(cell) = sv.cell_at(cx, cy) {
            sv.state().cursor = cell;
        }
        self.invalidate();
    }

    fn sheet_thumb_to(&mut self, x: f32, y: f32) {
        let Some(sv) = self.sheet.as_mut() else { return };
        let (Some((vertical, _)), Some(r)) = (sv.thumb, sv.rects) else { return };
        let (mx, my) = sv.max_scroll();
        let (tx, ty) = sv.target();
        if vertical {
            let k = ((y - r.vtrack.top) / (r.vtrack.bottom - r.vtrack.top).max(1.0)).clamp(0.0, 1.0);
            sv.scroll_to(tx, k * my, false);
        } else {
            let k = ((x - r.htrack.left) / (r.htrack.right - r.htrack.left).max(1.0)).clamp(0.0, 1.0);
            sv.scroll_to(k * mx, ty, false);
        }
        self.invalidate();
    }

    pub(super) fn sheet_release(&mut self) {
        if let Some(sv) = self.sheet.as_mut() {
            sv.dragging = false;
            sv.thumb = None;
        }
    }

    pub(super) fn sheet_dragging(&self) -> bool {
        self.sheet.as_ref().is_some_and(|s| s.dragging || s.thumb.is_some())
    }

    pub(super) fn sheet_tab_click(&mut self, i: u16) {
        if let Some(sv) = self.sheet.as_mut() {
            if sv.book.as_ref().is_some_and(|b| (i as usize) < b.sheets.len()) {
                sv.active = i as usize;
                sv.geom = None;
                self.invalidate();
            }
        }
    }

    /// The wheel over the cells: down a few rows (Shift: across; Ctrl: zoom).
    pub(super) fn sheet_wheel(&mut self, delta: f32, ctrl: bool, shift: bool) {
        let Some(sv) = self.sheet.as_mut() else { return };
        if ctrl {
            sv.zoom_by(1.1f32.powf(delta / 120.0));
            self.invalidate();
            return;
        }
        let step = -delta / 120.0 * WHEEL_ROWS * sv.sheet().map_or(20.0, |s| s.default_h) * sv.zoom;
        let (tx, ty) = sv.target();
        if shift {
            sv.scroll_to(tx + step * 2.0, ty, true);
        } else {
            sv.scroll_to(tx, ty + step, true);
        }
        self.invalidate();
    }

    /// The wheel over the tabs: they slide sideways when they don't all fit.
    pub(super) fn sheet_tabs_wheel(&mut self, delta: f32) {
        if let Some(sv) = self.sheet.as_mut() {
            sv.tabs_scroll = (sv.tabs_scroll - delta / 120.0 * 60.0).clamp(0.0, sv.tabs_max);
            self.invalidate();
        }
    }

    /// Scrolls so the cell with the keys is in view.
    fn sheet_reveal(&mut self) {
        let Some(sv) = self.sheet.as_mut() else { return };
        let z = sv.zoom;
        let Some(r) = sv.rects else { return };
        let (cr, cc) = sv.state().cursor;
        let Some(s) = sv.sheet() else { return };
        let (fr, fc) = (s.freeze_rows, s.freeze_cols);
        let Some(g) = sv.geom() else { return };
        let (fw, fh) = (g.x(fc) * z, g.y(fr) * z);
        let (gw, gh) = (r.grid.right - r.grid.left, r.grid.bottom - r.grid.top);
        let (x0, x1) = ((g.x(cc) - g.x(fc)) * z, (g.x(cc + 1) - g.x(fc)) * z);
        let (y0, y1) = ((g.y(cr) - g.y(fr)) * z, (g.y(cr + 1) - g.y(fr)) * z);
        let (mut tx, mut ty) = sv.target();
        if cc >= fc {
            if x0 < tx {
                tx = x0;
            } else if x1 > tx + gw - fw {
                tx = x1 - (gw - fw);
            }
        }
        if cr >= fr {
            if y0 < ty {
                ty = y0;
            } else if y1 > ty + gh - fh {
                ty = y1 - (gh - fh);
            }
        }
        sv.scroll_to(tx, ty, true);
    }

    /// Keys while the sheet has them. False for keys it doesn't use.
    pub(super) fn sheet_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        let hwnd = self.hwnd;
        let Some(sv) = self.sheet.as_mut() else { return false };
        let Some(book) = sv.book.clone() else { return false };
        let s = &book.sheets[sv.active];
        let (lr, lc) = (s.last_row, s.last_col);
        let page = sv.rects.map_or(20, |r| (((r.grid.bottom - r.grid.top) / (s.default_h * sv.zoom)).floor() as u32).max(1));
        let visible: Vec<usize> = book.sheets.iter().enumerate().filter(|(_, s)| !s.hidden).map(|(i, _)| i).collect();
        let st = sv.state();
        let (mut r, mut c) = st.cursor;
        // A step off a merged cell starts from its edge.
        let (top, left, bottom, right) = merged(s, r, c);
        match vk {
            VK_ESCAPE => {
                sv.focused = false;
                self.invalidate();
                return true;
            }
            VK_PRIOR | VK_NEXT if ctrl => {
                let at = visible.iter().position(|&i| i == sv.active).unwrap_or(0);
                let to = if vk == VK_PRIOR { at.saturating_sub(1) } else { at + 1 };
                if let Some(&to) = visible.get(to) {
                    sv.active = to;
                    sv.geom = None;
                }
                self.invalidate();
                return true;
            }
            VK_A if ctrl => {
                st.anchor = (0, 0);
                st.cursor = (lr, lc);
                self.invalidate();
                return true;
            }
            VK_C if ctrl => {
                let (r0, c0, r1, c1) = sv.range();
                let (r1, c1) = (r1.min(lr), c1.min(lc));
                let mut out = String::new();
                let mut n = 0usize;
                for row in r0..=r1 {
                    for col in c0..=c1 {
                        if col > c0 {
                            out.push('\t');
                        }
                        if let Some(cell) = s.cell(row, col) {
                            out.push_str(&cell.text.replace(['\t', '\n', '\r'], " "));
                        }
                        n += 1;
                    }
                    out.push_str("\r\n");
                    if n > 2_000_000 {
                        break;
                    }
                }
                if crate::clipboard::set_text(hwnd, &out) {
                    self.show_toast("Copied cells", true);
                }
                return true;
            }
            VK_UP => r = if ctrl { 0 } else { top.saturating_sub(1) },
            VK_DOWN => r = if ctrl { lr } else { (bottom + 1).min(xlsx::MAX_ROWS - 1) },
            VK_LEFT => c = if ctrl { 0 } else { left.saturating_sub(1) },
            VK_RIGHT => c = if ctrl { lc } else { (right + 1).min(xlsx::MAX_COLS - 1) },
            VK_PRIOR => r = r.saturating_sub(page),
            VK_NEXT => r = (r + page).min(xlsx::MAX_ROWS - 1),
            VK_HOME if ctrl => (r, c) = (0, 0),
            VK_HOME => c = 0,
            VK_END if ctrl => (r, c) = (lr, lc),
            VK_TAB => c = if shift { left.saturating_sub(1) } else { (right + 1).min(xlsx::MAX_COLS - 1) },
            VK_RETURN => r = if shift { top.saturating_sub(1) } else { (bottom + 1).min(xlsx::MAX_ROWS - 1) },
            // (With a cell picked these would delete or rename the whole file.)
            VK_DELETE | VK_F2 => {
                self.show_toast("Looker shows spreadsheets but can't edit them", false);
                return true;
            }
            _ => return false,
        }
        let (r, c) = merged_top(s, r, c);
        st.cursor = (r, c);
        if !(shift && !matches!(vk, VK_TAB | VK_RETURN)) {
            st.anchor = (r, c);
        }
        self.sheet_reveal();
        self.invalidate();
        true
    }
}

/// The cell that holds what (r, c) shows: a merged area's top left.
fn merged_top(s: &Sheet, r: u32, c: u32) -> (u32, u32) {
    s.merge_at(r, c).map_or((r, c), |m| (m.r0, m.c0))
}

/// A range grown until no merged area crosses its edge.
fn with_merges(s: &Sheet, mut r: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    // (Whole rows and columns stay as they are, as in Excel.)
    if r.2 - r.0 >= xlsx::MAX_ROWS - 1 || r.3 - r.1 >= xlsx::MAX_COLS - 1 {
        return r;
    }
    loop {
        let was = r;
        for m in &s.merges {
            if m.r0 <= r.2 && m.r1 >= r.0 && m.c0 <= r.3 && m.c1 >= r.1 {
                r = (r.0.min(m.r0), r.1.min(m.c0), r.2.max(m.r1), r.3.max(m.c1));
            }
        }
        if r == was {
            return r;
        }
    }
}

/// The merged area a cell starts or is inside, else the cell: (r0, c0, r1, c1).
fn merged(s: &Sheet, r: u32, c: u32) -> (u32, u32, u32, u32) {
    match s.merge_at(r, c) {
        Some(m) => (m.r0, m.c0, m.r1, m.c1),
        None => (r, c, r, c),
    }
}

fn rgba(v: u32, a: f32) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    let mut c = rgb(v);
    c.a = a;
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(sheet: Sheet) -> SheetView {
        SheetView {
            path: PathBuf::new(),
            stamp: 0,
            checked: Instant::now(),
            book: Some(Arc::new(Workbook { sheets: vec![sheet], ..Default::default() })),
            error: None,
            active: 0,
            states: Vec::new(),
            focused: true,
            zoom: 1.0,
            fonts: HashMap::new(),
            geom: None,
            rects: Some(Rects { grid: rect(40.0, 60.0, 600.0, 400.0), ..Default::default() }),
            dragging: false,
            thumb: None,
            tabs_scroll: 0.0,
            tabs_max: 0.0,
            tab_shown: None,
        }
    }

    fn merged_sheet() -> Sheet {
        let mut s = Sheet { last_row: 500, last_col: 40, ..Default::default() };
        s.merges = vec![xlsx::Range { r0: 1, c0: 1, r1: 3, c1: 3 }, xlsx::Range { r0: 3, c0: 4, r1: 6, c1: 4 }];
        s.index_merges();
        s
    }

    /// Anywhere on a merged cell picks all of it, and what it shows.
    #[test]
    fn a_click_on_a_merged_cell_picks_it() {
        let mut v = view(merged_sheet());
        // Row 3, column C: inside B2:D4, away from its top left.
        assert_eq!(v.cell_at(40.0 + 64.0 * 2.5, 60.0 + 20.0 * 2.5), Some((1, 1)));
        let st = v.state();
        (st.anchor, st.cursor) = ((1, 1), (1, 1));
        assert_eq!(v.range(), (1, 1, 3, 3));
        // A range to the cell beside it takes in the other merged area it crosses, and what that reaches.
        v.state().cursor = (3, 4);
        assert_eq!(v.range(), (1, 1, 6, 4));
        v.state().cursor = (xlsx::MAX_ROWS - 1, 1);
        v.state().anchor = (0, 1);
        assert_eq!(v.range(), (0, 1, xlsx::MAX_ROWS - 1, 1));
    }

    /// Zooming keeps the rows showing, and never leaves the view past the end.
    #[test]
    fn zooming_stays_at_the_same_cells() {
        let mut v = view(merged_sheet());
        v.scroll_to(320.0, 4000.0, false);
        let at = v.raw_cell_at(41.0, 61.0);
        assert_eq!(at, Some((200, 5)));
        for k in [1.1, 1.1, 1.1, 0.8, 0.7, 1.4] {
            v.zoom_by(k);
            assert_eq!(v.raw_cell_at(41.0, 61.0), at, "at {}", v.zoom);
        }
        v.scroll_to(0.0, 1e9, false);
        v.zoom_by(0.5);
        let (_, my) = v.max_scroll();
        assert!(v.state().y <= my);
    }
}
