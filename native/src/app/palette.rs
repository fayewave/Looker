//! The command palette (Alt+Space since 3.1.109.0, Ctrl+Shift+P too, or Looker's menu; 3.1.105.0, step
//! 4): a card of glass (`crate::lens`) near the window's top with a box to type in and every command that can run now, best match first
//! (`crate::palette::score`).
//!
//! Its commands are the menus' own, read from them as they'd open now (the viewer's right-click menu, the
//! explorer's for the picked rows, the list's, the Sort and View menus, the front tab's, Sort,
//! Looker's menu), so names, icons, keys, and ticks always agree with the menus, and a pick runs
//! exactly what the same pick in its menu does (`dispatch_action`). Greyed-out items aren't listed. A few that only
//! have keys or toolbar buttons are added (`Extra`). Picked commands come first next time, across launches too
//! (`palette-recent.txt` in the data folder, 3.1.106.0).
//!
//! Besides commands (3.1.106.0): the sidebar's places ("Go to Downloads", every section's, open trees' folders
//! too), the folder's own files and folders once two letters are typed (`files_for`: `palette::in_order` sorts
//! out the names without allocating, then the first `FILE_SCAN` left are scored; the best `MAX_FILES` listed with
//! Windows' icons), a Looker View window's recent files, and a last row that searches the folder
//! and everything under it for what's typed (`explorer_search`, as Enter in the filter).
//!
//! With the search index on, every file and folder on the local drives too (3.1.137.0):
//! each key asks Looker's name index on a thread of its own (`quickfind.rs`), the best matches
//! come back as rows with their folder beside them (`Run::Disk`), the last answer's rows that still match staying
//! meanwhile. Enter opens one as a double-click in the list would (a folder in the explorer, a picture in a Looker
//! View window, anything else with its app), Shift+Enter (or Shift+click) opens the folder it's in with it
//! picked. A last row lists every match on This PC in the explorer (`Run::SearchAll`).

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::*;
use super::explorer::{Explorer, FOLDER_TINT, SideTarget};
use super::menus::{Action, MenuKind};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use super::filetypes_page::Opens;
use crate::explorer::Place;
use crate::lens::{Lens, Look, Pose};
use crate::textedit::TextEdit;
use crate::ui::{Entry, TextField};

/// The card's width until its edges are dragged (`Settings::palette_width` then), and the narrowest it goes.
const DEFAULT_W: f32 = 640.0;
const MIN_W: f32 = 360.0;
/// Room round the box and the rows inside the card (the box is a row's width and height).
const INSET: f32 = 6.0;
fn row_h() -> f32 {
    34.0 + crate::gfx::row_extra().round()
}
/// The search row across the card's top: taller than a row (44 as the filter menu's, 2026-12-14; 50).
const FIELD_H: f32 = 50.0;
/// The text box inside it: the other boxes' height (`FILTER_H`), so its caret is theirs.
const FIELD_TEXT_H: f32 = 34.0;
/// The room right of the rows for the scrollbar when the list scrolls.
const SCROLL_GUTTER: f32 = 14.0;
/// Where a row's name starts from its left (icon 10 in, 18 wide, 10 after): the box's text lines up with it.
const TEXT_X: f32 = 38.0;
/// How wide each edge's grip is (half inside the card, half out).
const EDGE_GRIP: f32 = 10.0;
/// How far into the card its bottom corners are grabbed.
const CORNER_GRIP: f32 = 16.0;
/// How fast an edge not under the pointer glides to where centring puts it (time constant).
const EDGE_TAU: f32 = 0.07;
const MAX_ROWS: usize = 10;
/// How long the palette takes to spring open and to melt away, in seconds, and to join the one from the other when it's
/// closed or opened again half way.
const OPEN: f32 = 0.6;
/// How long it takes to grow to its size.
const GROW: f32 = 0.45;
const CLOSE: f32 = 0.2;
const JOIN: f32 = 0.09;
/// How long a scroll glides (wheel notches and the cursor's row coming into view), as the explorer's lists.
const SCROLL_MS: f32 = crate::motion::SCROLL_MS;
const PLACEHOLDER: &str = "Type a command, a place or a file";
/// With the whole computer searched.
const PLACEHOLDER_PC: &str = "Type a command, a place, or any file or folder on this PC";
/// File results listed at most, and names scored at most once the cheap test has passed them (a huge folder and
/// two letters would otherwise score most of it on every key).
const MAX_FILES: usize = 40;
const FILE_SCAN: usize = 3000;
/// Picks remembered (latest first).
const RECENT_MAX: usize = 30;
/// Places and files rank a little under a command matching as well.
const PLACE_BIAS: i32 = -2;
const FILE_BIAS: i32 = -6;
/// Files and folders from the rest of the computer rank under the folder's own.
const DISK_BIAS: i32 = -8;
/// Letters typed (spaces aside) before the folder's files, and the whole computer, are looked through.
const MIN_TYPED: usize = 2;

/// Commands without a menu item: a key or a toolbar button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Extra {
    Tool(Tool),
    Back,
    Forward,
    Up,
    GoTo,
    Find,
    Slideshow,
    OpenFile,
    OpenFolder,
}

#[derive(Clone, Debug)]
enum Run {
    Menu(MenuKind, Action),
    Extra(Extra),
    /// A sidebar place: the explorer goes there.
    Place(Place),
    /// A row of the folder showing (its path, and its view index when the palette opened, to find it fast):
    /// picked and opened as Enter on it would.
    Row(PathBuf, usize),
    /// A recent file (a Looker View window's home): opened in the viewer.
    Recent(PathBuf),
    /// Search the folder and everything under it for this.
    Search(String),
    /// A file or folder anywhere on the computer, from the index (`quickfind.rs`).
    Disk(Box<crate::explorer::Row>),
    /// Every drive searched for this, the results in the explorer.
    SearchAll(String),
}

#[derive(Clone)]
struct Command {
    label: String,
    /// Where it comes from ("Selection", "View"…), shown beside it and matched too.
    group: &'static str,
    /// Shown in the group's place, not matched: a place's or recent file's folder.
    detail: Option<String>,
    glyph: Option<u16>,
    /// The glyph's colour (a folder's yellow), else the theme's icon colour.
    tint: Option<u32>,
    /// A colour label's colour, drawn in place of a glyph.
    swatch: Option<u32>,
    accel: Option<String>,
    check: Option<bool>,
    /// Added to its score (places and files rank a little under commands).
    bias: i32,
    run: Run,
}

impl Command {
    fn new(label: String, group: &'static str, glyph: Option<u16>, run: Run) -> Command {
        Command { label, group, detail: None, glyph, tint: None, swatch: None, accel: None, check: None, bias: 0, run }
    }

    /// What it's remembered by: a place or file by where it is, a command by its group and name.
    fn key(&self) -> String {
        match &self.run {
            Run::Place(p) => format!("Go to\u{1F}{}", crate::explorer::place_key(p)),
            Run::Row(p, _) | Run::Recent(p) => format!("File\u{1F}{}", p.display()),
            Run::Disk(r) => format!("File\u{1F}{}", r.path.display()),
            _ => format!("{}\u{1F}{}", self.group, self.label),
        }
    }
}

pub(super) struct Palette {
    pub(super) field: TextField,
    /// The commands and places (the first `base`), then the files matching what's typed (made again each time).
    commands: Vec<Command>,
    base: usize,
    /// Whether the folder showing's rows are looked through, and whether a search row is offered.
    files: bool,
    can_search: bool,
    /// The whole computer is looked through (with the index on), and what it last answered: the text
    /// asked, its rows, every match, drives searched of those indexed; and the serial of the answer awaited.
    disk: bool,
    disk_text: String,
    disk_rows: Vec<crate::explorer::Row>,
    disk_total: usize,
    disk_drives: (usize, usize),
    disk_serial: u64,
    /// A last row offers every drive's matches in the explorer (the folder row isn't This PC's).
    search_all: bool,
    /// `commands` matching what's typed, best first.
    shown: Vec<usize>,
    cursor: usize,
    /// Where the list is scrolled to; it's drawn gliding there from `scroll_from` since `scroll_at`.
    scroll: f32,
    scroll_from: f32,
    scroll_at: Option<Instant>,
    /// The keys moved the cursor: its row is brought into view at the next frame (not on every frame, which undid
    /// the wheel).
    reveal: bool,
    opened: Instant,
    /// How it stood when it was opened while still closing, or closed while still opening.
    from: Option<Pose>,
    /// The row the pointer was last over: moving onto another moves the cursor there.
    last_hover: Option<usize>,
    /// The width its edges were dragged to, centred in the window (`Settings::palette_width`, 0 = `DEFAULT_W`).
    width: f32,
    /// The edges as drawn (left, right), gliding to the centred ones; None until the first frame.
    edges: Option<(f32, f32)>,
    last_frame: Instant,
    /// An edge or corner being dragged.
    resize: Option<Resize>,
    /// The results area's height as its bottom edge was dragged to (`Settings::palette_height`, 0 = as tall as the
    /// results, up to `MAX_ROWS`), and as drawn: gliding there after a double-click, None until the first frame.
    height: f32,
    list_h: Option<f32>,
    /// The scrollbar held: where on the thumb the press was.
    thumb_drag: Option<f32>,
    /// The results area is gliding to its height (after a double-click on the bottom edge).
    gliding_h: bool,
    /// Where the box's text is drawn (the caret's maths: `active_field_rect`).
    pub(super) text_box: D2D_RECT_F,
}

/// Commands picked, latest first (by `Command::key`), read from `palette-recent.txt` the first time.
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static RECENT_READ: AtomicBool = AtomicBool::new(false);

fn recent_file() -> Option<PathBuf> {
    crate::settings::data_dir().map(|d| d.join("palette-recent.txt"))
}

fn recent() -> Vec<String> {
    let mut r = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    if !RECENT_READ.swap(true, Ordering::Relaxed) {
        if let Some(text) = recent_file().and_then(|f| std::fs::read_to_string(f).ok()) {
            *r = text.lines().filter(|l| !l.is_empty()).take(RECENT_MAX).map(String::from).collect();
        }
    }
    r.clone()
}

/// Settings > General's Clear all search history: no picks remembered, here or on disk.
pub(super) fn clear_recent() {
    RECENT_READ.store(true, Ordering::Relaxed);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if let Some(f) = recent_file() {
        let _ = std::fs::remove_file(f);
    }
}

/// A pick goes to the front, and the list to disk (every window shares it).
fn remember(key: String) {
    let mut list = recent();
    list.retain(|x| *x != key);
    list.insert(0, key);
    list.truncate(RECENT_MAX);
    if let Some(f) = recent_file() {
        let _ = std::fs::write(f, list.iter().map(|k| format!("{k}\n")).collect::<String>());
    }
    *RECENT.lock().unwrap_or_else(|e| e.into_inner()) = list;
}

/// The folder showing's rows whose names match `q`, best first, as commands.
fn files_for(e: &Explorer, q: &str) -> Vec<Command> {
    let words = crate::palette::words(q);
    // (Those in collapsed groups too: picking one expands its group.)
    let mut found: Vec<(i32, usize, usize)> = Vec::new();
    for (vi, ri) in e.found().enumerate() {
        let Some(r) = e.rows.get(ri) else { continue };
        if !crate::palette::in_order(&words, &r.name) {
            continue;
        }
        if let Some((s, _)) = crate::palette::score(q, &r.name) {
            found.push((s, vi, ri));
        }
        if found.len() >= FILE_SCAN {
            break;
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.truncate(MAX_FILES);
    found
        .into_iter()
        .filter_map(|(_, vi, ri)| {
            let r = e.rows.get(ri)?;
            let mut c = Command::new(r.name.clone(), if r.is_folder() { "Folder here" } else { "File here" }, None, Run::Row(r.path.clone(), vi));
            c.bias = FILE_BIAS;
            Some(c)
        })
        .collect()
}

/// An edge or corner of the card held: which (`Hit::PaletteEdge`), where the press was, and the card's width and its
/// results' height then.
#[derive(Clone, Copy)]
struct Resize {
    side: u8,
    from: (f32, f32),
    width: f32,
    list_h: f32,
}

/// Whether dragging `side` (`Hit::PaletteEdge`) moves the card's left edge, its right and its bottom.
fn moves(side: u8) -> (bool, bool, bool) {
    (matches!(side, 0 | 3), matches!(side, 1 | 4), matches!(side, 2..=4))
}

impl Palette {
    fn refilter(&mut self, explorer: &Explorer) {
        self.commands.truncate(self.base);
        let q = self.field.edit.text();
        let typed = q.chars().filter(|c| !c.is_whitespace()).count();
        if self.files && typed >= MIN_TYPED {
            let found = files_for(explorer, &q);
            self.commands.extend(found);
        }
        // The computer's matches: the last answer's rows that still match what's typed (the next answer is on its
        // way), not those the folder's own rows already list.
        let (dq, path_words) = crate::quickfind::parse(&q);
        let disk_from = self.commands.len();
        if self.disk && typed >= MIN_TYPED {
            let here: std::collections::HashSet<String> = self.commands[self.base..].iter().filter_map(|c| if let Run::Row(p, _) = &c.run { Some(crate::explorer::norm(p)) } else { None }).collect();
            for r in &self.disk_rows {
                if !crate::quickfind::name_has(&r.name, &dq.words) || here.contains(&crate::explorer::norm(&r.path)) {
                    continue;
                }
                if !path_words.is_empty() {
                    let p = r.path.to_string_lossy().to_lowercase();
                    if !path_words.iter().all(|w| p.contains(w.as_str())) {
                        continue;
                    }
                }
                let mut c = Command::new(r.name.clone(), if r.is_folder() { "Folder" } else { "File" }, None, Run::Disk(Box::new(r.clone())));
                c.detail = Some(crate::quickfind::folder_of(&r.path));
                c.bias = DISK_BIAS;
                self.commands.push(c);
            }
        }
        // They're matched by their names' words alone (not `ext:` or a path).
        let disk_words = dq.words.join(" ");
        let recent = recent();
        let rank = |c: &Command| recent.iter().position(|k| *k == c.key());
        if q.trim().is_empty() {
            let mut order: Vec<usize> = (0..self.commands.len()).collect();
            // Recent first, the rest as the menus have them.
            order.sort_by_key(|&i| rank(&self.commands[i]).unwrap_or(usize::MAX));
            self.shown = order;
        } else {
            let mut scored: Vec<(i32, usize)> = self
                .commands
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    if i >= disk_from && matches!(c.run, Run::Disk(_)) {
                        return Some((crate::palette::score(&disk_words, &c.label).map_or(0, |(s, _)| s) + c.bias, i));
                    }
                    let own = crate::palette::score(&q, &c.label).map(|(s, _)| s);
                    // A match on the group alone ("Looker" for Settings) ranks well under one on the name: typing a file's
                    // name shouldn't bring up every command of a group that shares it.
                    let with_group = crate::palette::score(&q, &format!("{} {}", c.group, c.label)).map(|(s, _)| s - if own.is_some() { 6 } else { 30 });
                    let s = own.max(with_group)?;
                    Some((s + c.bias + rank(c).map_or(0, |r| 10 - r.min(8) as i32), i))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            // Letters scattered through a long name match nearly anything: past a couple typed, only names that
            // match at least half as well as the best are listed.
            let best = scored.first().map_or(0, |s| s.0);
            if q.chars().filter(|c| !c.is_whitespace()).count() >= 3 && best > 0 {
                scored.retain(|s| s.0 * 2 >= best);
            }
            self.shown = scored.into_iter().map(|(_, i)| i).collect();
            // Last, whatever matched: search the folder and everything under it for what's typed.
            if self.can_search && !q.trim().is_empty() {
                let label = format!("Search for \u{201C}{}\u{201D} here and in every folder under it", q.trim());
                self.commands.push(Command::new(label, "Search", Some(0xE721), Run::Search(q.trim().to_string())));
                self.shown.push(self.commands.len() - 1);
            }
            // And every drive's matches, as many as there are, in the explorer.
            if self.search_all && typed >= MIN_TYPED && !crate::search::Query::parse(&q).is_empty() {
                let answered = self.disk && self.disk_text == q;
                let label = if answered && self.disk_total > 0 {
                    let n = self.disk_total;
                    format!("Show all {} {} on this PC", super::info::grouped(n as u64), if n == 1 { "match" } else { "matches" })
                } else {
                    format!("Search this PC for \u{201C}{}\u{201D}", q.trim())
                };
                let mut c = Command::new(label, "Search", Some(0xEC4E), Run::SearchAll(q.trim().to_string()));
                let (ready, drives) = self.disk_drives;
                if self.disk && ready < drives {
                    c.detail = Some(format!("Still indexing {} of {} drives", drives - ready, drives));
                }
                self.commands.push(c);
                self.shown.push(self.commands.len() - 1);
            }
        }
        self.cursor = 0;
        self.scroll = 0.0;
        self.scroll_at = None;
    }

    /// How far the list is scrolled as drawn this frame (the explorer list's ease-out).
    fn scroll_now(&self) -> f32 {
        match self.scroll_at {
            Some(at) if crate::motion::enabled() => {
                let t = at.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS;
                if t >= 1.0 { self.scroll } else { self.scroll_from + (self.scroll - self.scroll_from) * crate::motion::scroll_ease(t) }
            }
            _ => self.scroll,
        }
    }

    fn scroll_moving(&self) -> bool {
        self.scroll_at.is_some_and(|at| crate::motion::enabled() && at.elapsed().as_secs_f32() * 1000.0 < SCROLL_MS)
    }

    /// Glides to `to` from where it's drawn now (wheel notches in a row add up to one glide).
    fn ease_scroll(&mut self, to: f32) {
        if (to - self.scroll).abs() < 0.01 {
            return;
        }
        if crate::motion::enabled() {
            self.scroll_from = self.scroll_now();
            self.scroll_at = Some(Instant::now());
        }
        self.scroll = to;
    }

    fn rows(&self) -> usize {
        self.shown.len().clamp(1, MAX_ROWS)
    }

    /// The card's top in a window `wh` tall.
    fn top(wh: f32) -> f32 {
        (wh * 0.12).clamp(48.0, 120.0)
    }

    /// The most the results area can take in a window `wh` tall (16 DIPs kept under the card).
    fn most_list_h(wh: f32) -> f32 {
        (wh - Self::top(wh) - FIELD_H - INSET * 2.0 - 16.0).max(row_h() * 3.0)
    }

    /// The results area's height to be: dragged, else as many rows as there are results up to `MAX_ROWS`.
    fn target_list_h(&self, wh: f32) -> f32 {
        let most = Self::most_list_h(wh);
        if self.height > 0.0 {
            self.height.clamp((row_h() * 3.0).min(most), most)
        } else {
            let rows = self.rows().min((((wh - 120.0) / row_h()).floor() as usize).max(3));
            (rows as f32 * row_h()).min(most)
        }
    }

    /// The centred edges for the width asked for, in a window `ww` wide.
    fn target_edges(&self, ww: f32) -> (f32, f32) {
        let w = self.target_width(ww);
        ((ww - w) / 2.0, (ww + w) / 2.0)
    }

    fn target_width(&self, ww: f32) -> f32 {
        let want = if self.width > 0.0 { self.width } else { DEFAULT_W };
        want.min(ww - 32.0).max(MIN_W.min(ww - 16.0)).max(200.0)
    }

    /// Eases the drawn edges toward the centred ones (the one being dragged stays under the pointer). Returns
    /// whether they're still moving.
    fn settle_edges(&mut self, ww: f32, wh: f32) -> bool {
        let dt = self.last_frame.elapsed().as_secs_f32().min(0.1);
        self.last_frame = Instant::now();
        let (tl, tr) = self.target_edges(ww);
        let (mut l, mut r) = self.edges.unwrap_or((tl, tr));
        let k = if crate::motion::enabled() { 1.0 - (-dt / EDGE_TAU).exp() } else { 1.0 };
        l += (tl - l) * k;
        r += (tr - r) * k;
        let (left, right, _) = self.resize.map_or((false, false, false), |z| moves(z.side));
        if left {
            l = tl;
        }
        if right {
            r = tr;
        }
        let moving = (l - tl).abs() > 0.2 || (r - tr).abs() > 0.2;
        self.edges = Some(if moving { (l, r) } else { (tl, tr) });
        // The bottom: under the pointer while dragged, the results' count changing jumps, a double-click glides.
        let th = self.target_list_h(wh);
        let h = match (self.list_h, self.resize) {
            (Some(h), None) if self.gliding_h => h + (th - h) * k,
            _ => th,
        };
        let tall = (h - th).abs() > 0.2;
        self.gliding_h &= tall;
        self.list_h = Some(if tall { h } else { th });
        moving || tall
    }

    fn layout(&self, g: &Gfx, window: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let ww = window.right - window.left;
        let wh = window.bottom - window.top;
        let (l, r) = self.edges.unwrap_or_else(|| self.target_edges(ww));
        let list_h = g.snap(self.list_h.unwrap_or_else(|| self.target_list_h(wh)));
        let h = FIELD_H + INSET + list_h + INSET;
        let x = g.snap(window.left + l);
        let w = g.snap(window.left + r) - x;
        let y = g.snap(window.top + Self::top(wh));
        let card = rect(x, y, w, h);
        let field = rect(x, y, w, FIELD_H);
        let list = rect(x + INSET, field.bottom + INSET, w - INSET * 2.0, list_h);
        (card, field, list)
    }

    fn max_scroll(&self, list: D2D_RECT_F) -> f32 {
        (self.shown.len() as f32 * row_h() - (list.bottom - list.top)).max(0.0)
    }
}

/// The palette opening, `t` seconds in (2026-12-21, picked from mockups: "Splash", with hardly any squish and no
/// ripple; calmer since 2026-12-22: from 70 % not half, and no bounce): clear glass grows to its size, no further,
/// while it frosts over and its content comes into focus.
fn opening(t: f32) -> Pose {
    use crate::motion::smooth;
    // The whole palette, its content too, grows to its size and no further ("remove the bounce"; it
    // sprang once past it, and before that its edges bowed on their own).
    let scale = 0.7 + 0.3 * crate::motion::ease_out(t / GROW);
    // The glass starts a bit smaller than the content on it, cutting its edges off, and catches up as both grow.
    let glass = 1.0 - 0.12 * (1.0 - crate::motion::ease_out_soft(t / GROW));
    let p = Pose {
        w: scale * glass,
        h: scale * glass,
        inner: 1.0 / glass,
        bow: (0.0, 0.0),
        solid: smooth((t - 0.12) / 0.26),
        content: smooth((t - 0.05) / 0.18),
        soft: 1.0 - smooth((t - 0.05) / 0.25),
        opacity: smooth(t / 0.06),
        // No pull, which warped its edges in and back out, and no colour split ("remove" both). The rim's
        // bend, which stays at rest, grows over the whole opening: at full on the first frame, then
        // within 0.16 s, what was under the palette jumped as it appeared.
        warp: 0.0,
        split: 0.0,
        bend: smooth(t / OPEN),
        // What's behind blurs over the whole opening (it was done within 0.2 s, with the content).
        blur: smooth(t / OPEN),
    };
    // What's left of the spring is eased out by the end.
    Pose::mix(&p, &Pose::REST, smooth((t / OPEN - 0.6) / 0.4))
}

/// The palette going, `t` seconds in ("Quick melt"): a touch smaller, its content out of focus, and all of it fading as
/// one. It clears only part of the way: clear glass is nothing but its rim, so the card seemed to vanish at once and
/// leave its outline to fade.
fn closing(t: f32) -> Pose {
    use crate::motion::smooth;
    let (e, bell) = (smooth(t / CLOSE), ((t / CLOSE).clamp(0.0, 1.0) * std::f32::consts::PI).sin());
    Pose {
        w: 1.0 - 0.07 * e,
        h: 1.0 - 0.1 * e,
        inner: 1.0,
        bow: (2.0 * bell, -2.0 * bell),
        solid: 1.0 - 0.35 * e,
        content: 1.0 - smooth(t / 0.16),
        soft: e,
        opacity: 1.0 - e,
        // Pulled in towards the middle as it melts, its colours splitting (the welcome wave's distortion).
        warp: 0.22 * e,
        split: 6.0 * e,
        // As it was when the blur came with the frost and the content: it stays mostly blurred as it goes.
        blur: (1.0 - 0.35 * e).max(smooth((1.0 - smooth(t / 0.16)) * 1.6)),
        bend: 1.0,
    }
}

/// Seconds into the opening or closing begun at `since`, a frame in at once (`crate::motion`). Tests hold it at a moment:
/// the milliseconds in the file `LOOKER_TEST_PALETTE_AT` names ("2000 60": the opening at 2000, the closing at 60).
fn seconds(since: Instant, closing: bool) -> f32 {
    static HELD: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    let held = HELD.get_or_init(|| std::env::var_os("LOOKER_TEST_PALETTE_AT")).as_ref();
    let held = held.and_then(|f| {
        let f = std::fs::read_to_string(f).ok()?;
        let mut ms = f.split_whitespace().filter_map(|v| v.parse::<f32>().ok());
        let open = ms.next()?;
        Some(if closing { ms.next().unwrap_or(open) } else { open })
    });
    held.map_or_else(|| since.elapsed().as_secs_f32() + 1.0 / 60.0, |ms| ms / 1000.0)
}

/// `pose`, coming from `from` over the first `JOIN` seconds.
fn joined(from: Option<Pose>, pose: Pose, t: f32) -> Pose {
    from.map_or(pose, |f| Pose::mix(&f, &pose, crate::motion::smooth(t / JOIN)))
}

/// The least of an ink that, laid over `from`, comes to `to`: a surface's colour as a wash, for the glass to show through.
fn wash(from: u32, to: u32) -> D2D1_COLOR_F {
    let ch = |c: u32| [16, 8, 0].map(|b| (c >> b & 0xFF) as f32 / 255.0);
    let (f, t) = (ch(from), ch(to));
    let a = (0..3).map(|i| if t[i] > f[i] { (t[i] - f[i]) / (1.0 - f[i]) } else if t[i] < f[i] { (f[i] - t[i]) / f[i] } else { 0.0 }).fold(0.0, f32::max);
    if a <= 0.0 {
        return D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    }
    let ink = |i: usize| ((t[i] - f[i] * (1.0 - a)) / a).clamp(0.0, 1.0);
    D2D1_COLOR_F { r: ink(0), g: ink(1), b: ink(2), a }
}

/// What drawing the palette's content found, for its hits: the rows, the scrollbar and the caret.
struct Content {
    rows: Vec<(usize, D2D_RECT_F)>,
    thumb: Option<(D2D_RECT_F, f32, f32)>,
    caret: Option<D2D_RECT_F>,
}

impl App {
    /// Alt+Space (or Ctrl+Shift+P), or Looker's menu: the palette, its commands read from the menus as they stand now.
    pub(super) fn open_palette(&mut self) {
        if self.gfx.is_none() || self.page_open() || self.dialog.is_some() || self.batch.is_some() {
            return;
        }
        self.close_menu();
        self.hide_tooltip();
        // Opened again while it was still going: from where it is.
        let from = self.palette_closing.take().map(|(p, at)| joined(p.from, closing(seconds(at, true)), seconds(at, true)));
        let mut commands = self.palette_commands();
        let explorer = self.explorer_shown();
        if explorer {
            self.palette_places(&mut commands);
        }
        self.palette_recents(&mut commands);
        // The same place twice (a bookmark that's also in History): the first kept.
        let mut seen = std::collections::HashSet::new();
        commands.retain(|c| seen.insert(c.key()));
        let base = commands.len();
        let can_search = explorer && self.searchable_root().is_some();
        let disk = self.settings.search_index && std::env::var_os("LOOKER_NO_INDEX").is_none();
        if disk {
            crate::index::warm();
        }
        let search_all = !(can_search && self.searchable_root() == Some(Place::Computer));
        let files = explorer && matches!(self.explorer.place, Some(Place::Folder(_)) | Some(Place::Computer) | Some(Place::Search(..)) | Some(Place::Collection(_)));
        let width = self.settings.palette_width;
        let mut p = Palette {
            field: { let mut f = TextField::new(TextEdit::new("")); f.large = true; f },
            commands,
            base,
            files,
            can_search,
            disk,
            disk_text: String::new(),
            disk_rows: Vec::new(),
            disk_total: 0,
            disk_drives: (0, 0),
            disk_serial: 0,
            search_all,
            shown: Vec::new(),
            cursor: 0,
            scroll: 0.0,
            scroll_from: 0.0,
            scroll_at: None,
            reveal: false,
            opened: Instant::now(),
            from,
            last_hover: None,
            width,
            height: self.settings.palette_height,
            list_h: None,
            gliding_h: false,
            edges: None,
            last_frame: Instant::now(),
            resize: None,
            thumb_drag: None,
            text_box: rect(0.0, 0.0, 0.0, 0.0),
        };
        p.refilter(&self.explorer);
        self.palette = Some(p);
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
    }

    /// Closes it: it melts away (`palette_closing`, drawn with no hits).
    pub(super) fn close_palette(&mut self) {
        if let Some(mut p) = self.palette.take() {
            if p.disk {
                crate::quickfind::cancel();
            }
            p.resize = None;
            let t = seconds(p.opened, false);
            p.from = (t < OPEN && crate::motion::enabled()).then(|| joined(p.from, opening(t), t));
            self.palette_closing = Some((p, Instant::now()));
            self.text_drag = None;
            self.caret_rect = None;
            self.keys_back();
            self.invalidate();
        }
    }

    /// Every command that can run now, menu by menu.
    fn palette_commands(&self) -> Vec<Command> {
        let mut out: Vec<Command> = Vec::new();
        let file = self.viewer.current.is_some() || self.placeholder.is_some();
        let explorer = self.explorer_shown();
        // The explorer's first when it's what has the keys, else the viewer's.
        let explorer_first = explorer && (self.explorer.focused || !file);
        let viewer = |out: &mut Vec<Command>| {
            if file {
                if self.archive_only {
                    flatten(out, self.archive_commands(), &MenuKind::Archive, "Archive");
                }
                flatten(out, self.context_entries(), &MenuKind::Context, "File");
                if !self.archive_only {
                    flatten(out, self.sort_entries(), &MenuKind::Sort, "Sort");
                }
            }
        };
        if !explorer_first {
            viewer(&mut out);
        }
        if explorer {
            let paths = self.explorer.targets();
            let row = self.explorer.cursor.as_ref().filter(|c| paths.iter().any(|p| crate::explorer::same_path(p, c))).or(paths.first()).and_then(|p| self.explorer.index_of(p)).and_then(|vi| self.explorer.row(vi)).cloned();
            if let Some(r) = row {
                let (e, _) = self.row_entries(&r, &paths);
                flatten(&mut out, e, &MenuKind::Rows(paths), "Selection");
            }
            flatten(&mut out, self.bg_entries(), &MenuKind::ExplorerBg, "Folder");
            flatten(&mut out, vec![super::menus::item(Action::NewArchive, 0xF012, "New archive\u{2026}", None, self.write_dest().is_some())], &MenuKind::NewItem, "Folder");
            let i = self.explorer.active_tab;
            flatten(&mut out, self.tab_entries(i), &MenuKind::Tab(i), "Tab");
            flatten(&mut out, self.arrange_entries(), &MenuKind::Layout, "View");
            flatten(&mut out, vec![Entry::Sub(Some(0xF801), "Apply this view to".into(), self.apply_view_entries())], &MenuKind::Layout, "View");
            if !self.view_only {
                flatten(&mut out, self.inspector_side_entries(), &MenuKind::InspectorSide, "View");
            }
        }
        if explorer_first {
            viewer(&mut out);
        }
        self.palette_extras(&mut out, file && !self.archive_only, explorer);
        let logo: Vec<Entry<Action>> = self.logo_entries();
        flatten(&mut out, logo, &MenuKind::Logo, "Looker");
        // The palette itself, and the same command twice (Copy path in File and Selection is kept: they differ).
        out.retain(|c| !matches!(c.run, Run::Menu(_, Action::CommandPalette)));
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(c.key()));
        out
    }

    /// The sidebar's places, every section's (folded or not), as "Go to" commands; not the one showing.
    fn palette_places(&mut self, out: &mut Vec<Command>) {
        let here = self.explorer.place.clone();
        let mut seen: Vec<Place> = Vec::new();
        for it in self.sidebar_items().iter().cloned() {
            let SideTarget::Place(p) = it.target else { continue };
            // A folder in several sections (a bookmark that's a favourite too) is listed once.
            if here.as_ref().is_some_and(|h| h.same(&p)) || seen.iter().any(|s| s.same(&p)) {
                continue;
            }
            seen.push(p.clone());
            let mut c = Command::new(it.label, "Go to", Some(it.glyph).filter(|&g| g != 0), Run::Place(p.clone()));
            c.tint = it.tint.or((it.glyph == 0xE8B7).then_some(FOLDER_TINT));
            c.detail = match &p {
                Place::Folder(f) => Some(f.display().to_string()),
                _ => None,
            };
            c.bias = PLACE_BIAS;
            out.push(c);
        }
    }

    /// A Looker View window's recent files (its home page's).
    fn palette_recents(&self, out: &mut Vec<Command>) {
        if !self.view_only || !self.settings.recents_enabled {
            return;
        }
        for p in &self.settings.recents {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut c = Command::new(name, "Recent", Some(0xE81C), Run::Recent(p.clone()));
            c.detail = p.parent().map(|f| f.display().to_string());
            c.bias = FILE_BIAS;
            out.push(c);
        }
    }

    /// The commands only keys and buttons have.
    fn palette_extras(&self, out: &mut Vec<Command>, file: bool, explorer: bool) {
        let mut add = |label: &str, group: &'static str, glyph: u16, accel: Option<&str>, run: Extra| {
            let mut c = Command::new(label.into(), group, Some(glyph), Run::Extra(run));
            c.accel = accel.map(String::from);
            out.push(c);
        };
        if explorer {
            if self.explorer.history.can_back() {
                add("Back", "Go", 0xE72B, accel(Cmd::Back), Extra::Back);
            }
            if self.explorer.history.can_forward() {
                add("Forward", "Go", 0xE72A, accel(Cmd::Forward), Extra::Forward);
            }
            add("Up a folder", "Go", 0xE74A, accel(Cmd::Up), Extra::Up);
            add("Go to a folder\u{2026}", "Go", 0xE8DA, accel(Cmd::GoTo), Extra::GoTo);
            add("Find in this folder", "Go", 0xE721, accel(Cmd::Find), Extra::Find);
        }
        let tools: [(Tool, &str, u16, Option<&str>); 7] = [
            (Tool::Previous, "Previous file", 0xE76B, accel(Cmd::PrevFile)),
            (Tool::Next, "Next file", 0xE76C, accel(Cmd::NextFile)),
            (Tool::ZoomIn, "Zoom in", 0xE8A3, accel(Cmd::ZoomIn)),
            (Tool::ZoomOut, "Zoom out", 0xE71F, accel(Cmd::ZoomOut)),
            (Tool::Fit, "Fit to window", 0xE9A6, accel(Cmd::Fit)),
            (Tool::Fullscreen, "Full screen", 0xE740, accel(Cmd::Fullscreen)),
            (Tool::ClosePreview, "Close the Inspector", 0xE90D, accel(Cmd::Preview)),
        ];
        for (t, label, glyph, accel) in tools {
            if file && self.tool_enabled(t) && (t != Tool::ClosePreview || self.preview_below()) {
                add(label, "Viewer", glyph, accel, Extra::Tool(t));
            }
        }
        if file {
            add("Slideshow", "Viewer", 0xE786, accel(Cmd::Slideshow), Extra::Slideshow);
        }
        add("Open a file\u{2026}", "Looker", 0xE8E5, accel(Cmd::OpenFile), Extra::OpenFile);
        add("Open a folder\u{2026}", "Looker", 0xE838, accel(Cmd::OpenFolder), Extra::OpenFolder);
    }

    pub(super) fn palette_field(&mut self) -> Option<&mut TextField> {
        self.palette.as_mut().map(|p| &mut p.field)
    }

    /// Typed text changed: the list again, best first.
    pub(super) fn palette_changed(&mut self) {
        if let Some(p) = &mut self.palette {
            p.refilter(&self.explorer);
        }
        self.palette_ask_disk();
    }

    /// What's typed asked of the whole computer (an answer comes as `WM_QUICK_FOUND`), or the last answer dropped
    /// when too little is typed.
    fn palette_ask_disk(&mut self) {
        let hwnd = self.hwnd;
        let Some(p) = self.palette.as_mut().filter(|p| p.disk) else { return };
        let q = p.field.edit.text();
        if q.chars().filter(|c| !c.is_whitespace()).count() < MIN_TYPED {
            crate::quickfind::cancel();
            p.disk_rows.clear();
            p.disk_text.clear();
            p.disk_serial = 0;
            return;
        }
        if q != p.disk_text {
            p.disk_serial = crate::quickfind::ask(hwnd, &q);
        }
    }

    /// The whole computer's answer: its rows replace the last, the cursor kept on the row it was on (unless that
    /// was the first, which stays first).
    pub(super) fn on_quick_found(&mut self, a: crate::quickfind::Answer) {
        let Some(p) = self.palette.as_mut() else { return };
        if a.serial != p.disk_serial || a.text != p.field.edit.text() {
            return;
        }
        let keep = (p.cursor > 0).then(|| p.shown.get(p.cursor).and_then(|&k| p.commands.get(k)).map(Command::key)).flatten();
        p.disk_text = a.text;
        p.disk_rows = a.rows;
        p.disk_total = a.total;
        p.disk_drives = (a.ready, a.drives);
        let scroll = p.scroll;
        p.refilter(&self.explorer);
        if let Some(k) = keep {
            if let Some(i) = p.shown.iter().position(|&i| p.commands[i].key() == k) {
                p.cursor = i;
                p.scroll = scroll;
                p.scroll_from = scroll;
            }
        }
        self.invalidate();
    }

    pub(super) fn palette_char(&mut self, unit: u16) {
        let Some(p) = &mut self.palette else { return };
        // Enter, Escape, Tab and the other control characters are the keys' (`palette_key`).
        if unit < 32 || unit == 127 {
            return;
        }
        p.field.edit.type_unit(unit);
        p.refilter(&self.explorer);
        self.palette_ask_disk();
        self.restart_caret();
    }

    pub(super) fn palette_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let n = self.palette.as_ref().map_or(0, |p| p.shown.len());
        let step = |p: &mut Palette, by: isize| {
            if n > 0 {
                p.cursor = (p.cursor as isize + by).rem_euclid(n as isize) as usize;
            }
        };
        match vk {
            VK_ESCAPE => self.close_palette(),
            VK_RETURN => {
                let i = self.palette.as_ref().map_or(0, |p| p.cursor);
                self.palette_run_as(i, shift);
            }
            VK_UP | VK_DOWN => {
                if let Some(p) = &mut self.palette {
                    step(p, if vk == VK_UP { -1 } else { 1 });
                    p.reveal = true;
                }
            }
            VK_PRIOR | VK_NEXT if n > 0 => {
                if let Some(p) = &mut self.palette {
                    let by = MAX_ROWS as isize - 1;
                    p.cursor = (p.cursor as isize + if vk == VK_PRIOR { -by } else { by }).clamp(0, n as isize - 1) as usize;
                    p.reveal = true;
                }
            }
            _ if Chord::now(vk).is(Cmd::Palette) => self.close_palette(),
            _ => {
                self.field_key(vk, shift, ctrl);
            }
        }
        self.invalidate();
    }

    /// Runs the command at row `i` (of those shown): the palette goes first, then it runs as its menu pick would.
    pub(super) fn palette_run(&mut self, i: usize) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        self.palette_run_as(i, shift);
    }

    /// `palette_run`, Shift held or not: a file or folder from the computer then opens the folder it's in instead.
    fn palette_run_as(&mut self, i: usize, shift: bool) {
        let Some(c) = self.palette.as_ref().and_then(|p| p.shown.get(i).and_then(|&k| p.commands.get(k))).cloned() else { return };
        self.close_palette();
        if !matches!(c.run, Run::Search(_) | Run::SearchAll(_)) {
            remember(c.key());
        }
        match c.run {
            Run::Menu(kind, action) => self.dispatch_action(Some(kind), action),
            Run::Extra(e) => match e {
                Extra::Tool(t) => self.act(t),
                Extra::Back => self.explorer_back(),
                Extra::Forward => self.explorer_forward(),
                Extra::Up => self.explorer_up(),
                Extra::GoTo => self.explorer_edit_path(),
                Extra::Find => self.explorer_find(),
                Extra::Slideshow => self.toggle_slideshow(),
                Extra::OpenFile => self.open_dialog(),
                Extra::OpenFolder => self.open_folder_dialog(),
            },
            Run::Place(p) => {
                self.explorer.focused = true;
                self.explorer_commit_fields();
                self.explorer_crumb(p);
            }
            Run::Row(path, vi) => {
                self.explorer.uncover(&path);
                // Where the row is now (the list may have changed since), then Enter on it.
                let vi = if self.explorer.row(vi).is_some_and(|r| crate::explorer::same_path(&r.path, &path)) { Some(vi) } else { self.explorer.index_of(&path) };
                if let Some(vi) = vi {
                    let e = &mut self.explorer;
                    e.focused = true;
                    e.cursor = Some(path.clone());
                    e.anchor = Some(path.clone());
                    e.selected = [crate::explorer::norm(&path)].into();
                    e.reveal = Some(vi);
                    self.explorer_double_click(vi);
                }
            }
            Run::Recent(path) => self.open_asked(path),
            Run::Search(q) => {
                self.explorer.focused = true;
                self.explorer.filter.edit = TextEdit::new(&q);
                self.explorer.refilter();
                self.explorer_search();
            }
            Run::Disk(r) if shift => self.open_found_location(r.path),
            Run::Disk(r) => self.open_found(*r),
            Run::SearchAll(q) => {
                let place = Place::Search(Box::new(Place::Computer), q.clone());
                if self.view_only || !self.explorer_shown() {
                    self.new_window(Some(place));
                } else {
                    self.explorer.focused = true;
                    self.explorer_commit_fields();
                    self.explorer_go(place, true);
                    self.explorer.filter.edit = TextEdit::new(&q);
                    self.explorer.refilter();
                }
            }
        }
        self.invalidate();
    }

    /// A file or folder from anywhere, opened as a double-click on its row would: a folder in the explorer (a new
    /// explorer window from a Looker View window), a file Looker shows in a Looker View window (in this one, from a
    /// Looker View window), anything else with its app.
    fn open_found(&mut self, r: crate::explorer::Row) {
        let path = r.path.clone();
        if r.is_folder() {
            let place = Place::Folder(path);
            if self.view_only || !self.explorer_shown() {
                self.new_window(Some(place));
            } else {
                self.explorer.focused = true;
                self.explorer_commit_fields();
                self.explorer_crumb(place);
            }
        } else if let Some(with) = Some(self.opens_with(&path, r.kind == crate::explorer::Kind::Image)).filter(|w| !matches!(w, Opens::Looker)) {
            match crate::shellverbs::link_target(&path).filter(|t| t.is_dir()) {
                Some(dir) => self.open_found(crate::explorer::row_from(dir, true, 0, 0, 0, 0)),
                None => match &with {
                    Opens::App(a) => self.open_in_app(&path, a),
                    _ => crate::shellverbs::open_default(self.hwnd, &path),
                },
            }
        } else if self.view_only {
            self.open_asked(path);
        } else if self.explorer_shown() {
            self.open_viewer_window(path);
        } else {
            self.reopen_preview();
            self.open_found_location(path.clone());
            self.open(path);
        }
    }

    /// Shift+Enter on a file or folder from anywhere: the folder it's in, with it picked.
    fn open_found_location(&mut self, path: PathBuf) {
        if self.view_only || !self.explorer_shown() {
            if let Some(dir) = path.parent() {
                self.new_window(Some(Place::Folder(dir.to_path_buf())));
            }
            return;
        }
        self.explorer.focused = true;
        self.explorer_commit_fields();
        self.reveal_from_shell(path, false);
    }

    pub(super) fn palette_scroll(&mut self, by: f32) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = self.size_dip();
        let Some(p) = &self.palette else { return };
        let (_, _, list) = p.layout(g, rect(0.0, 0.0, w, h));
        let max = p.max_scroll(list);
        if let Some(p) = &mut self.palette {
            let to = (p.scroll + by).clamp(0.0, max);
            p.ease_scroll(to);
        }
        self.invalidate();
    }

    /// For screen readers (app/a11y.rs): the box's text, a row's command.
    /// The row the arrow keys are on.
    pub(super) fn palette_picked(&self) -> Option<usize> {
        self.palette.as_ref().map(|p| p.cursor)
    }

    pub(super) fn palette_a11y(&self, h: Hit) -> Option<String> {
        let p = self.palette.as_ref()?;
        match h {
            Hit::PaletteField => Some(p.field.edit.text()),
            Hit::PaletteRow(i) => p.shown.get(i as usize).and_then(|&k| p.commands.get(k)).map(|c| format!("{}, {}", c.label, c.group)),
            _ => None,
        }
    }

    /// Before the dim goes over the window: what's behind the palette, copied for its glass while it's up. It's a plain
    /// card with no graphics card to draw the glass, or if that failed.
    pub(super) fn palette_behind(&mut self, g: &Gfx) {
        if self.palette.is_none() && self.palette_closing.is_none() {
            if let Some(l) = &mut self.lens {
                l.forget();
            }
            return;
        }
        if g.is_warp() || self.lens_failed {
            return;
        }
        let taken = match self.lens.take().filter(|l| l.owned_by(g)).map_or_else(|| Lens::new(g), Ok) {
            Ok(mut l) => l.take(g).map(|()| self.lens = Some(l)),
            Err(e) => Err(e),
        };
        if let Err(e) = taken {
            self.lens_failed = true;
            crate::trace::mark(format!("palette glass failed: {e}"));
        }
    }

    /// Draws the palette (from `draw_overlays`). Returns whether it's still moving.
    pub(super) fn draw_palette(&mut self, g: &Gfx) -> bool {
        if self.palette.is_some() {
            return self.draw_palette_card(g, None);
        }
        // Closing: drawn on its way out (as itself, briefly back in `palette`), taking no presses.
        let Some((p, at)) = self.palette_closing.take() else { return false };
        if seconds(at, true) >= CLOSE || !crate::motion::enabled() {
            return false;
        }
        self.palette = Some(p);
        self.draw_palette_card(g, Some(at));
        let p = self.palette.take();
        self.palette_closing = p.map(|p| (p, at));
        true
    }

    /// The card; `gone`: when it was closed, on its way out (no hits, hover or caret then).
    fn draw_palette_card(&mut self, g: &Gfx, gone: Option<Instant>) -> bool {
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        let Some(p) = &mut self.palette else { return false };
        let mut moving = gone.is_none() && p.settle_edges(w, h);
        let (card, field, list) = p.layout(g, window);
        let max = p.max_scroll(list);
        let live = gone.is_none();
        if live {
            self.hits.add(Hit::PaletteSurface, window);
            self.hits.add(Hit::PaletteCard, card);
            self.hits.add(Hit::PaletteField, field);
        }
        let field_hover = if live { self.state(Hit::PaletteField, true).hover } else { 0.0 };
        let hover_row = match self.hover {
            Some(Hit::PaletteRow(i)) if live => Some(i as usize),
            _ => None,
        };
        let Some(p) = &mut self.palette else { return false };
        // The pointer moving onto a row takes the cursor there; the keys move it on from wherever it is.
        if hover_row != p.last_hover {
            if let Some(i) = hover_row.filter(|&i| i < p.shown.len()) {
                p.cursor = i;
            }
            p.last_hover = hover_row;
        }
        let view = list.bottom - list.top;
        if p.scroll > max {
            p.scroll = max;
            p.scroll_at = None;
        }
        // The keys moved the cursor: its row glides into view.
        if std::mem::take(&mut p.reveal) {
            let top = p.cursor as f32 * row_h();
            let mut to = p.scroll;
            if top < to {
                to = top;
            } else if top + row_h() > to + view {
                to = top + row_h() - view;
            }
            p.ease_scroll(to.clamp(0.0, max));
        }
        moving |= live && p.scroll_moving();
        let (pose, t) = match gone {
            Some(at) => (joined(p.from, closing(seconds(at, true)), seconds(at, true)), seconds(at, true) / CLOSE),
            None if !crate::motion::enabled() || seconds(p.opened, false) >= OPEN => (Pose::REST, 1.0),
            None => (joined(p.from, opening(seconds(p.opened, false)), seconds(p.opened, false)), seconds(p.opened, false) / OPEN),
        };
        moving |= live && t < 1.0;
        let raised = theme::raised();
        let mut lens = self.lens.take();
        let content = if let Some(l) = lens.as_mut().filter(|l| l.fresh()) {
            let at_rest = pose == Pose::REST;
            // On the move the content is a picture on the glass; at rest it's drawn over it.
            let mut content = None;
            let mut drawn = if at_rest { Ok(()) } else { l.picture(g, card, || content = Some(self.palette_content(g, (card, field, list), live, field_hover, true))) };
            ui::modal_shadow_faded(g, pose.place(card), ui::MODAL_R, pose.opacity * (0.5 + 0.5 * pose.solid));
            let look = Look { panel: raised.popup, edge: raised.divider, dark: raised.dark, undimmed: 1.0 - self.over_dim() };
            drawn = drawn.and_then(|()| l.draw(g, card, ui::MODAL_R, &pose, &look, !at_rest));
            if let Err(e) = drawn {
                // A plain card from the next frame on.
                self.lens_failed = true;
                lens = None;
                moving = true;
                crate::trace::mark(format!("palette glass failed: {e}"));
            }
            content.unwrap_or_else(|| self.palette_content(g, (card, field, list), live, field_hover, true))
        } else {
            let e = if live { crate::motion::ease_out(t * OPEN / crate::motion::POPUP) } else { 1.0 - crate::motion::ease_out(t) };
            g.push_fade(e, 0.97 + 0.03 * e, (card.left + card.right) / 2.0, card.top);
            ui::modal_card(g, card, raised.popup, raised.divider);
            let content = self.palette_content(g, (card, field, list), live, field_hover, false);
            g.pop_fade();
            content
        };
        self.lens = lens;
        if !live {
            return true;
        }
        let area = D2D_RECT_F { top: field.bottom, bottom: card.bottom - 1.0, ..list };
        for (vi, r) in content.rows {
            let clipped = rect(r.left, r.top.max(area.top), r.right - r.left, (r.bottom.min(area.bottom) - r.top.max(area.top)).max(0.0));
            self.hits.add(Hit::PaletteRow(vi as u16), clipped);
        }
        if let Some((tr, ..)) = content.thumb {
            self.hits.add(Hit::PaletteThumb, tr);
        }
        // The edges drag to resize it (over the rows' ends: last added wins).
        self.hits.add(Hit::PaletteEdge(0), rect(card.left - EDGE_GRIP / 2.0, card.top, EDGE_GRIP, card.bottom - card.top));
        self.hits.add(Hit::PaletteEdge(1), rect(card.right - EDGE_GRIP / 2.0, card.top, EDGE_GRIP, card.bottom - card.top));
        // The bottom drags for more (or fewer) results.
        self.hits.add(Hit::PaletteEdge(2), rect(card.left + EDGE_GRIP / 2.0, card.bottom - EDGE_GRIP / 2.0, card.right - card.left - EDGE_GRIP, EDGE_GRIP));
        // Its bottom corners drag both ways at once; the top stays where it is.
        let (out, top) = (EDGE_GRIP / 2.0, card.bottom - CORNER_GRIP);
        self.hits.add(Hit::PaletteEdge(3), rect(card.left - out, top, out + CORNER_GRIP, CORNER_GRIP + out));
        self.hits.add(Hit::PaletteEdge(4), rect(card.right - CORNER_GRIP, top, CORNER_GRIP + out, CORNER_GRIP + out));
        // The one under the pointer glows, to show it drags: in the accent while it's held, as the
        // cards' edges (`ui::card_edge`).
        if t >= 1.0 {
            let held = self.palette_resizing();
            let lit = held.or(match self.hover {
                Some(Hit::PaletteEdge(s)) if self.pressed.is_none() => Some(s),
                _ => None,
            });
            for side in 0..5 {
                let h = self.fades.hover(Hit::PaletteEdge(side), lit == Some(side));
                if h > 0.0 {
                    let c = if held == Some(side) { raised.accent } else { raised.ink };
                    g.glow_edge(card, ui::MODAL_R, side, c, h * if held == Some(side) { 0.9 } else { 0.5 });
                }
            }
        }
        self.caret_rect = content.caret;
        moving
    }

    /// The search box and the rows, on a card already there: `glass`, with the surfaces of their own see-through.
    fn palette_content(&mut self, g: &Gfx, (card, field, list): (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F), live: bool, field_hover: f32, glass: bool) -> Content {
        let Some(p) = &mut self.palette else { return Content { rows: Vec::new(), thumb: None, caret: None } };
        let max = p.max_scroll(list);
        let view = list.bottom - list.top;
        // The rows scroll under the search's divider and out at the card's foot (they stopped
        // `INSET` short of both); the padding stays at the ends of the list.
        let area = D2D_RECT_F { top: field.bottom, bottom: card.bottom - 1.0, ..list };
        // With a scrollbar the rows stop short of it, so it never sits over their ends.
        let row_w = list.right - list.left - if max > 0.0 { SCROLL_GUTTER } else { 0.0 };
        let scroll = p.scroll_now();
        let raised = theme::raised();
        // The search is the card's whole top (2026-12-14, as the filter menu's): the text boxes' colour with
        // the card's top corners, a divider along its foot; its magnifier where the rows' icons are and its text
        // where their names start.
        g.push_clip(field);
        let px = g.px();
        let inside = D2D_RECT_F { left: card.left + px, top: card.top + px, right: card.right - px, bottom: card.bottom - px };
        g.fill_round(inside, ui::MODAL_R - px, if glass { wash(raised.popup, raised.field) } else { rgb(raised.field) });
        if !glass && !live && field_hover > 0.0 {
            g.fill_round(inside, ui::MODAL_R - px, ui::ghost_fill(raised, field_hover * 0.5));
        }
        g.pop_clip();
        g.hline(card.left + 1.0, g.snap(field.bottom) - g.px(), card.right - card.left - 2.0, if glass { wash(raised.popup, raised.divider) } else { rgb(raised.divider) });
        let left = field.left + INSET;
        // Larger than the rows' icons, as the text is.
        g.text(&[0xE721], &g.fonts.large_icons, rect(left + 7.0, field.top, 24.0, FIELD_H), rgb(raised.icon), Align::Center);
        // A text box's height in the middle of the row, so the caret is the other boxes' (it ran the
        // row's height).
        let text_box = rect(left + TEXT_X - 9.0, field.top + (FIELD_H - FIELD_TEXT_H) / 2.0, field.right - INSET - left - TEXT_X, FIELD_TEXT_H);
        p.text_box = text_box;
        let caret = p.field.draw_text(g, text_box, raised, live, None);
        if p.field.edit.units().is_empty() {
            // A little right of the caret (it sat on the hint's first letter), a third of the way to
            // the row's colour (more see-through).
            let tr = rect(left + TEXT_X + 2.0, field.top, field.right - INSET - left - TEXT_X - 12.0, FIELD_H);
            ui::label(g, if p.disk { PLACEHOLDER_PC } else { PLACEHOLDER }, &g.fonts.search, tr, theme::mix(raised.placeholder, raised.field, 0.35), Align::Left);
        }
        g.push_clip(area);
        if p.shown.is_empty() {
            ui::label(g, "No command matches", &g.fonts.body, rect(list.left + 12.0, list.top, list.right - list.left - 24.0, row_h()), rgb(raised.label), Align::Left);
        }
        let first = ((scroll - INSET).max(0.0) / row_h()).floor() as usize;
        let count = ((view + 2.0 * INSET) / row_h()).ceil() as usize + 2;
        let mut rows = Vec::new();
        // File rows get Windows' icons (as the list's), drawn once the borrow of the palette is over.
        let mut icons: Vec<(PathBuf, usize, D2D_RECT_F, bool)> = Vec::new();
        let mut disk_icons: Vec<(crate::explorer::Row, D2D_RECT_F, bool)> = Vec::new();
        for vi in first..(first + count).min(p.shown.len()) {
            let c = &p.commands[p.shown[vi]];
            let y = list.top + vi as f32 * row_h() - scroll;
            let row = rect(list.left, y, row_w, row_h());
            rows.push((vi, row));
            let hot = vi == p.cursor;
            // The keys' row: a menu's ghost wash (the controls audit, 2026-12-14: no solid accent rows).
            if hot {
                // The card's corner less the room round the rows.
                g.fill_round(row, ui::MODAL_R - INSET, ui::ghost_fill(raised, 1.0));
            }
            let on_accent = false;
            let fg = if on_accent { rgb(raised.on_accent) } else { rgb(raised.text) };
            let soft = if on_accent { gfx::rgba(raised.on_accent, 0.8) } else { rgb(raised.label) };
            let icon = rect(row.left + 10.0, y, 18.0, row_h());
            if let Run::Row(path, at) = &c.run {
                icons.push((path.clone(), *at, rect(icon.left + 1.0, y + (row_h() - 16.0) / 2.0, 16.0, 16.0), on_accent));
            } else if let Run::Disk(r) = &c.run {
                disk_icons.push(((**r).clone(), rect(icon.left + 1.0, y + (row_h() - 16.0) / 2.0, 16.0, 16.0), on_accent));
            } else if let Some(colour) = c.swatch {
                g.fill_round(rect(icon.left + 2.0, y + (row_h() - 14.0) / 2.0, 14.0, 14.0), 7.0, rgb(colour));
            } else if let Some(glyph) = c.glyph {
                g.text(&[glyph], &g.fonts.body_icons, icon, if on_accent { fg } else { rgb(c.tint.unwrap_or(raised.icon)) }, Align::Center);
            }
            // Right: the key, then a tick for what's on; the group beside the name.
            let mut right = row.right - 12.0;
            if let Some(on) = c.check {
                let b = rect(right - 16.0, y + (row_h() - 16.0) / 2.0, 16.0, 16.0);
                if on {
                    g.fill_round(b, ui::R_TICK, rgb(raised.accent));
                    g.polyline(&[(b.left + 4.2, b.top + 8.3), (b.left + 6.9, b.top + 11.0), (b.left + 11.9, b.top + 5.6)], rgb(raised.on_accent), 1.9);
                } else {
                    g.fill_round(b, ui::R_TICK, ui::track_fill(raised, 0.0));
                }
                right = b.left - 10.0;
            }
            // The row the keys are on says what Shift+Enter does for a file or folder from the computer.
            let hint = (hot && matches!(c.run, Run::Disk(_))).then_some("Shift+Enter opens its folder");
            if let Some(a) = c.accel.as_deref().or(hint) {
                let aw = g.measure(&wide(a), &g.fonts.caption).ceil();
                ui::label(g, a, &g.fonts.caption, rect(right - aw, y, aw, row_h()), soft, Align::Right);
                right -= aw + 14.0;
            }
            let lx = icon.right + 10.0;
            let lw = g.measure(&wide(&c.label), &g.fonts.body).ceil().min((right - lx).max(0.0));
            ui::label(g, &c.label, &g.fonts.body, rect(lx, y, lw, row_h()), fg, Align::Left);
            let gx = lx + lw + 10.0;
            if right - gx > 30.0 {
                let side = c.detail.as_deref().unwrap_or(c.group);
                ui::label(g, side, &g.fonts.caption, rect(gx, y, right - gx, row_h()), soft, Align::Left);
            }
        }
        g.pop_clip();
        let thumb_held = p.thumb_drag.is_some();
        let thumb = (max > 0.0).then(|| Self::palette_thumb_at(list, view, max, scroll, p.shown.len()));
        if let Some((tr, ty, th)) = thumb {
            let lit = self.fades.hover(Hit::PaletteThumb, live && (thumb_held || self.hover == Some(Hit::PaletteThumb)));
            ui::scroll_thumb(g, rect(tr.left + (tr.right - tr.left - ui::SCROLL_W) / 2.0, ty, ui::SCROLL_W, th), lit);
        }
        if !disk_icons.is_empty() {
            g.push_clip(area);
            for (r, ib, lit) in disk_icons {
                self.draw_row_icon(g, &r, ib, lit, 1.0, None);
            }
            g.pop_clip();
        }
        if !icons.is_empty() {
            g.push_clip(area);
            for (path, at, ib, lit) in icons {
                let row = self.explorer.row(at).filter(|r| crate::explorer::same_path(&r.path, &path)).or_else(|| self.explorer.index_of(&path).and_then(|vi| self.explorer.row(vi))).cloned();
                if let Some(r) = row {
                    self.draw_row_icon(g, &r, ib, lit, 1.0, None);
                }
            }
            g.pop_clip();
        }
        Content { rows, thumb, caret }
    }

    /// A press on an edge or a bottom corner: it follows the pointer, the card staying centred (the other edge glides
    /// after it).
    pub(super) fn palette_edge_down(&mut self, side: u8, x: f32, y: f32) {
        let (w, h) = self.size_dip();
        if let Some(p) = &mut self.palette {
            let list_h = p.list_h.unwrap_or_else(|| p.target_list_h(h));
            p.gliding_h = false;
            p.resize = Some(Resize { side, from: (x, y), width: p.target_width(w), list_h });
        }
    }

    /// The scrollbar's track (the gutter right of the rows, the list's height) and its thumb's top and height.
    fn palette_thumb_at(list: D2D_RECT_F, view: f32, max: f32, scroll: f32, n: usize) -> (D2D_RECT_F, f32, f32) {
        let track = D2D_RECT_F { left: list.right - SCROLL_GUTTER + 2.0, right: list.right + 2.0, ..list };
        let th = (view * view / (n as f32 * row_h())).max(24.0).min(view);
        (track, list.top + scroll / max * (view - th), th)
    }

    /// A press on the scrollbar: on the thumb it holds where it was taken, elsewhere the thumb's middle jumps there;
    /// then it follows the pointer.
    pub(super) fn palette_thumb_press(&mut self, y: f32) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = self.size_dip();
        let Some(p) = &mut self.palette else { return };
        let (_, _, list) = p.layout(g, rect(0.0, 0.0, w, h));
        let max = p.max_scroll(list);
        if max <= 0.0 {
            return;
        }
        let (_, ty, th) = Self::palette_thumb_at(list, list.bottom - list.top, max, p.scroll_now(), p.shown.len());
        p.thumb_drag = Some(if y >= ty && y < ty + th { y - ty } else { th / 2.0 });
        p.scroll_at = None;
        self.palette_thumb_move(y);
    }

    pub(super) fn palette_thumb_move(&mut self, y: f32) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = self.size_dip();
        let Some(p) = &mut self.palette else { return };
        let Some(offset) = p.thumb_drag else { return };
        let (_, _, list) = p.layout(g, rect(0.0, 0.0, w, h));
        let max = p.max_scroll(list);
        let view = list.bottom - list.top;
        let (_, _, th) = Self::palette_thumb_at(list, view, max.max(1.0), 0.0, p.shown.len());
        let travel = (view - th).max(1.0);
        p.scroll = ((y - offset - list.top) / travel).clamp(0.0, 1.0) * max;
        p.scroll_at = None;
        self.invalidate();
    }

    pub(super) fn palette_thumb_up(&mut self) {
        if let Some(p) = &mut self.palette {
            if p.thumb_drag.take().is_some() {
                self.invalidate();
            }
        }
    }

    /// The edge or corner held (`Hit::PaletteEdge`).
    pub(super) fn palette_resizing(&self) -> Option<u8> {
        self.palette.as_ref()?.resize.map(|r| r.side)
    }

    pub(super) fn palette_edge_move(&mut self, x: f32, y: f32) {
        let (w, h) = self.size_dip();
        let Some(p) = &mut self.palette else { return };
        let Some(r) = p.resize else { return };
        let (left, right, bottom) = moves(r.side);
        // Not before it moves that way: a click, or a corner dragged only sideways, leaves the height the results'.
        if bottom && (y != r.from.1 || p.height > 0.0) {
            let most = Palette::most_list_h(h);
            p.height = (r.list_h + y - r.from.1).clamp((row_h() * 3.0).min(most), most);
        }
        if (left || right) && (x != r.from.0 || p.width > 0.0) {
            // Centred, an edge moving by d makes the card 2d wider.
            let d = if left { r.from.0 - x } else { x - r.from.0 };
            p.width = (r.width + 2.0 * d).clamp(MIN_W.min(w - 16.0), (w - 32.0).max(MIN_W.min(w - 16.0)));
        }
        self.invalidate();
    }

    /// The drag ends: the size is kept for next time (every window's).
    pub(super) fn palette_edge_up(&mut self) {
        let Some(p) = &mut self.palette else { return };
        let Some(r) = p.resize.take() else { return };
        let (left, right, bottom) = moves(r.side);
        let (width, height) = (p.width.round(), p.height.round());
        let mut changed = false;
        if bottom && (self.settings.palette_height - height).abs() >= 1.0 {
            self.settings.palette_height = height;
            changed = true;
        }
        if (left || right) && (self.settings.palette_width - width).abs() >= 1.0 {
            self.settings.palette_width = width;
            changed = true;
        }
        if changed {
            settings::save(&self.settings);
        }
        self.invalidate();
    }

    /// A double-click on an edge: back to the width it started at; on the bottom, as tall as its results again,
    /// gliding there; on a corner, both.
    pub(super) fn palette_edge_reset(&mut self, side: u8) {
        let (left, right, bottom) = moves(side);
        let Some(p) = &mut self.palette else { return };
        p.resize = None;
        let before = (self.settings.palette_width, self.settings.palette_height);
        if bottom {
            p.height = 0.0;
            p.gliding_h = true;
            self.settings.palette_height = 0.0;
        }
        if left || right {
            p.width = 0.0;
            self.settings.palette_width = 0.0;
        }
        if before != (self.settings.palette_width, self.settings.palette_height) {
            settings::save(&self.settings);
        }
        self.invalidate();
    }
}

/// A menu's entries as commands: enabled items, submenus' rows named after their submenu ("Compress to: ZIP
/// file"), items under a heading after it ("View: Details") until the next separator, colour swatches by name.
fn flatten(out: &mut Vec<Command>, entries: Vec<Entry<Action>>, kind: &MenuKind, group: &'static str) {
    flatten_in(out, entries, kind, group, None, None);
}

fn flatten_in(out: &mut Vec<Command>, entries: Vec<Entry<Action>>, kind: &MenuKind, group: &'static str, prefix: Option<&str>, glyph: Option<u16>) {
    let mut heading: Option<String> = None;
    for e in entries {
        match e {
            Entry::Item(m) if m.enabled => {
                let under = prefix.map(String::from).or_else(|| heading.clone());
                let mut c = Command::new(under.map_or(m.label.clone(), |h| format!("{h}: {}", m.label)), group, m.glyph.or(glyph), Run::Menu(kind.clone(), m.action));
                c.accel = m.accel.map(String::from);
                c.check = m.check;
                out.push(c);
            }
            Entry::Sub(g, label, rows) => flatten_in(out, rows, kind, group, Some(&label), g),
            Entry::Swatches(v) => {
                for (i, (action, colour, on)) in v.into_iter().enumerate() {
                    let name = crate::explorer::COLOURS.get(i).map_or("Colour", |c| c.0);
                    let mut c = Command::new(format!("Colour label: {name}"), group, None, Run::Menu(kind.clone(), action));
                    c.swatch = Some(colour);
                    c.check = Some(on);
                    out.push(c);
                }
            }
            Entry::Heading(h) => heading = Some(h),
            Entry::Separator => heading = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod glass_tests {
    use super::*;

    #[test]
    fn opens_and_closes_smoothly() {
        // Near enough at rest that the last frame doesn't jump: under a tenth of a pixel, the card 800 wide.
        let end = opening(OPEN - 1e-3);
        assert!((end.w - 1.0).abs() * 800.0 < 0.1 && (end.h - 1.0).abs() * 800.0 < 0.1, "{end:?}");
        assert_eq!(opening(OPEN), Pose::REST);
        assert!(opening(0.0).w <= 0.7 && opening(0.0).opacity == 0.0);
        // What's under it is untouched on the first frame: no bend, pull, split or blur.
        let o = opening(0.0);
        assert!(o.bend == 0.0 && o.warp == 0.0 && o.split == 0.0 && o.blur == 0.0);
        // The whole palette grows as one and never past its size; its edges never bow or warp.
        let mut most = 0.0f32;
        for i in 0..600 {
            let p = opening(i as f32 / 1000.0);
            assert!(p.w == p.h && p.bow == (0.0, 0.0) && p.warp == 0.0 && p.split == 0.0, "{i} {p:?}");
            most = most.max(p.w);
        }
        assert!(most <= 1.0, "{most}");
        // The glass starts smaller than the content, never larger, and has caught up once it's grown.
        assert!(opening(0.0).inner > 1.1 && (0..600).all(|i| opening(i as f32 / 1000.0).inner >= 1.0));
        assert!((opening(GROW).inner - 1.0).abs() < 1e-4);
        assert_eq!(closing(0.0), Pose { bow: (0.0, -0.0), ..Pose::REST });
        assert!(closing(CLOSE).opacity < 1e-4);
        // The card itself fades with its rim: it's still frosted as long as there's anything to see.
        for i in 0..200 {
            let p = closing(i as f32 / 1000.0);
            assert!(p.solid > 0.6 && p.opacity <= closing((i as f32 - 1.0) / 1000.0).opacity, "{i} {p:?}");
        }
        // Closed half way: from there.
        let half = opening(0.1);
        assert_eq!(joined(Some(half), closing(0.0), 0.0), half);
    }

    #[test]
    fn washes_come_to_the_colour() {
        for (from, to) in [(0x1C1C23, 0x141419), (0x1C1C23, 0x343643), (0xFFFFFF, 0xF3F4FA), (0x202028, 0x202028)] {
            let w = wash(from, to);
            for (b, ink) in [(16, w.r), (8, w.g), (0, w.b)] {
                let f = (from >> b & 0xFF) as f32 / 255.0;
                let got = f * (1.0 - w.a) + ink * w.a;
                assert!((got * 255.0 - (to >> b & 0xFF) as f32).abs() < 0.6, "{from:x} {to:x}");
            }
        }
    }
}
