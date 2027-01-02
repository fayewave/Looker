//! An archive on screen (zip, 7z, RAR, tar..., imaging/archive.rs): a card in the photo area, the explorer card's
//! height and look, listing what's inside one folder at a time: Back, Forward and Up (and the mouse's Back and
//! Forward buttons) with the folder's path beside them, the explorer's rows (its row height, stripes, hover, selection
//! and cursor), thumbnails for its pictures. Rows are selected as in the explorer (click, Ctrl, Shift, the selection
//! rectangle from beside the names, Ctrl+A, the arrows); double-clicking a folder goes in (a file: nothing). Rows drag
//! out onto the explorer's folders (extracted there) or out of the window (extracted to a temporary folder first);
//! files dragged in from the explorer are added (the archive written anew, for the formats libarchive writes). The work
//! runs in a window of its own (app/jobwindow.rs), so it goes on, and can be stopped, whatever is shown here.
//! Extract all unpacks beside the archive into a folder named after it, Extract to… into a folder picked; with rows
//! selected, both take only those. A locked one's password is asked for when it's needed (app/unlock.rs). (The explorer's row menu extracts an archive without opening it: app/extract.rs.)

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::extract::{ExtractResult, Extracting, Extraction, Slot};
use super::unlock::{Locked, Then};
use super::*;
use crate::fileops::Done;
use crate::imaging::archive::{self as arc, Entry, Listing};

/// The explorer's own row and header heights (explorer_view.rs: row_h, HEADER), and the footer's.
const ROW_BASE: f32 = 26.0;
const COLS_H: f32 = 26.0;
const HEADER_H: f32 = 46.0;
/// Its buttons' height.
const BTN: f32 = 28.0;
const FOOT_H: f32 = 44.0;
/// A press moved this far is a drag or a rectangle, not a click (the explorer's DRAG_START).
const DRAG_START: f32 = 5.0;


type Thumbs = Arc<Mutex<Vec<(String, u32, u32, Vec<u8>)>>>;

/// The selection rectangle: where it was pressed (x, and y in the list's own scrolled space), the pointer, whether
/// it has moved far enough to be one, whether it adds to the selection (Ctrl), and what was selected before.
struct Rubber {
    start: (f32, f32),
    pointer: (f32, f32),
    active: bool,
    add: bool,
    before: BTreeSet<usize>,
}

pub(super) struct ArchiveView {
    pub path: PathBuf,
    listing: Arc<Mutex<Option<Result<Listing, String>>>>,
    entries: Option<Result<Listing, String>>,
    /// The folder of the archive showing ("" its top), and its rows: indexes into `entries`, folders first.
    dir: String,
    rows: Vec<usize>,
    selected: BTreeSet<usize>,
    /// The cursor (the last row clicked or stepped to) and where a Shift-click reaches from.
    anchor: Option<usize>,
    scroll: f32,
    /// The wheel's glide under way (`motion::glide_by`); anything else that scrolls drops it.
    glide: Option<crate::motion::Glide>,
    /// Folders visited, for Back and Forward.
    back: Vec<String>,
    forward: Vec<String>,
    rubber: Option<Rubber>,
    /// A press on a selected row: a click (no drag) picks it alone when the button comes up.
    pending: Option<usize>,
    thumbs: HashMap<String, ID2D1Bitmap1>,
    thumb_px: Thumbs,
    /// Bumped when the folder changes: the thumbnail thread for an older one stops.
    thumb_gen: Arc<AtomicU64>,
    /// Whether files can be added: asked on a thread when something is first dragged over it.
    writable: Option<Arc<OnceLock<Result<(), String>>>>,
    /// Whether it has the arrows (clicked into, or nothing else to have them): arrowing through the explorer onto
    /// an archive mustn't stop there.
    focused: bool,
    /// What was selected before it was read again with its password: selected again then.
    keep: Vec<String>,
}

impl ArchiveView {
    pub(super) fn device_lost(&mut self) {
        self.thumbs.clear();
        self.thumb_gen.fetch_add(1, Ordering::Relaxed);
        self.start_thumbs();
    }

    fn list(&self) -> Option<&Vec<Entry>> {
        self.entries.as_ref()?.as_ref().ok().map(|l| &l.entries)
    }

    /// It can't even be listed without its password.
    fn shut(&self) -> bool {
        matches!(&self.entries, Some(Err(e)) if e == arc::LOCKED)
    }

    /// How many files of `pick` (None: all) are locked, and how many aren't.
    fn locks(&self, pick: Option<&[String]>) -> (usize, usize) {
        let Some(list) = self.list() else { return (self.shut() as usize, 0) };
        let picked = pick.map(crate::decodehost::picker);
        let files = list.iter().filter(|e| !e.dir && picked.as_ref().is_none_or(|p| p(e)));
        files.fold((0, 0), |(l, o), e| if e.encrypted { (l + 1, o) } else { (l, o + 1) })
    }

    fn entry(&self, row: usize) -> Option<&Entry> {
        self.list()?.get(*self.rows.get(row)?)
    }

    /// The rows of folder `dir`: its direct children, folders first, then by name (as Explorer sorts).
    fn show_dir(&mut self, dir: String) {
        self.dir = dir;
        self.selected.clear();
        self.anchor = None;
        self.pending = None;
        self.rubber = None;
        self.scroll = 0.0;
        self.glide = None;
        let Some(list) = self.list() else { return };
        let prefix = if self.dir.is_empty() { String::new() } else { format!("{}/", self.dir) };
        let mut rows: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, e)| e.path.strip_prefix(&prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains('/')))
            .map(|(i, _)| i)
            .collect();
        rows.sort_by(|&a, &b| {
            let (a, b) = (&list[a], &list[b]);
            b.dir.cmp(&a.dir).then_with(|| natural(a.name(), b.name()))
        });
        self.rows = rows;
        self.thumb_gen.fetch_add(1, Ordering::Relaxed);
        self.start_thumbs();
    }

    /// Goes to folder `dir`, remembered for Back.
    fn go(&mut self, dir: String) {
        if dir == self.dir {
            return;
        }
        self.back.push(std::mem::take(&mut self.dir));
        self.forward.clear();
        self.show_dir(dir);
    }

    /// Thumbnails of this folder's pictures, read in the archive's order on a thread of its own (a solid 7z or RAR
    /// can only be read through), each handed over as it's decoded.
    fn start_thumbs(&mut self) {
        let Some(list) = self.list() else { return };
        let want: std::collections::HashSet<String> =
            self.rows.iter().map(|&i| &list[i]).filter(|e| !e.dir && arc::is_picture(&e.path) && e.size <= 40 << 20).map(|e| e.path.clone()).collect();
        if want.is_empty() {
            return;
        }
        let (path, out, generation) = (self.path.clone(), self.thumb_px.clone(), self.thumb_gen.clone());
        let mine = generation.load(Ordering::Relaxed);
        let want: Vec<String> = want.into_iter().collect();
        std::thread::Builder::new()
            .name("archive-thumbs".into())
            .spawn(move || {
                // Read and decoded in a decode host (decodehost.rs); a folder left stops it.
                crate::decodehost::archive_thumbs(&path, &want, 40 << 20, 256, &mut |name, w, h, px| {
                    if generation.load(Ordering::Relaxed) != mine {
                        return false;
                    }
                    if let Ok(mut o) = out.lock() {
                        o.push((name, w, h, px));
                    }
                    generation.load(Ordering::Relaxed) == mine
                });
            })
            .ok();
    }

    /// Reads the listing again (after files were added), staying in folder `dir`.
    fn relist(&mut self, dir: String) {
        let listing = Arc::new(Mutex::new(None));
        let (l, p) = (listing.clone(), self.path.clone());
        std::thread::Builder::new()
            .name("archive-list".into())
            .spawn(move || {
                let r = crate::decodehost::list_archive(&p);
                if let Ok(mut l) = l.lock() {
                    *l = Some(r);
                }
            })
            .ok();
        self.listing = listing;
        self.entries = None;
        self.dir = dir;
        self.thumbs.clear();
        self.writable = None;
    }
}

/// Names compared as Explorer does: case ignored, runs of digits by value ("2" before "10").
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek(), y.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().filter(|c| c.is_ascii_digit()) {
                        s.push(*c);
                        it.next();
                    }
                    s
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let (m2, n2) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let o = m2.len().cmp(&n2.len()).then_with(|| m2.cmp(n2));
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Unix seconds as the explorer's date column shows them.
fn date_text(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    // (A damaged archive's can be past any date.)
    let Some(t) = secs.checked_add(11_644_473_600).and_then(|s| s.checked_mul(10_000_000)).map(|t| t as u64) else { return String::new() };
    format_column_time(windows::Win32::Foundation::FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 })
}

/// The folder an archive extracts into beside it: its name without the archive's extensions ("photos.tar.gz" ->
/// "photos").
pub(super) fn base_name(path: &Path) -> String {
    let mut name = path.file_name().and_then(|n| n.to_str()).unwrap_or("archive").to_string();
    for _ in 0..2 {
        if let Some((stem, ext)) = name.rsplit_once('.') {
            let ext = ext.to_ascii_lowercase();
            if crate::format::from_extension(Some(&ext)) == crate::format::Format::Archive || ext == "tar" {
                name = stem.to_string();
                continue;
            }
        }
        break;
    }
    if name.is_empty() { "archive".into() } else { name }
}

/// A new folder in `parent` named `name`, " (2)" and so on after it when that's taken.
pub(super) fn unique_folder(parent: &Path, name: &str) -> PathBuf {
    let mut dest = parent.join(name);
    let mut n = 2;
    while dest.exists() {
        dest = parent.join(format!("{name} ({n})"));
        n += 1;
    }
    dest
}

/// Where the list's pieces are: the card, the list's rect, the row height, the Name column's span (a press beside
/// it starts a rectangle), the thumbnail's size.
struct Geom {
    card: D2D_RECT_F,
    list: D2D_RECT_F,
    /// Whether its own foot shows under the list.
    foot: bool,
    /// The header's height, and how far in from the card's sides everything is.
    head: f32,
    inset: f32,
    rh: f32,
    name: (f32, f32),
    icon: (f32, f32),
}

impl App {
    /// The archive's file count and unpacked size, once listed.
    pub(super) fn archive_facts(&self) -> Option<(usize, u64)> {
        let list = self.archive.as_ref()?.list()?;
        Some((list.iter().filter(|e| !e.dir).count(), list.iter().map(|e| e.size.max(0) as u64).sum()))
    }

    pub(super) fn archive_path(&self) -> Option<&Path> {
        self.archive.as_ref().map(|a| a.path.as_path())
    }

    /// The password of the archive at `path` is known now: read again, in the same folder with the same rows selected.
    pub(super) fn archive_unlocked(&mut self, path: &Path) {
        let Some(a) = self.archive.as_mut().filter(|a| a.path == path && a.locks(None).0 > 0) else { return };
        a.keep = a.selected.iter().filter_map(|&r| a.entry(r)).map(|e| e.path.clone()).collect();
        a.thumb_gen.fetch_add(1, Ordering::Relaxed);
        let dir = a.dir.clone();
        a.relist(dir);
        self.invalidate();
    }

    pub(super) fn archive_shown(&self) -> bool {
        self.archive.is_some() && self.placeholder.is_none()
    }

    /// Before each frame: an archive on screen gets its view (and its listing, read on a thread); what the threads
    /// have made comes in.
    pub(super) fn prepare_archive(&mut self, g: &Gfx) {
        let want = self.current_path().filter(|_| !self.viewer.held()).filter(|p| format::of_path(p) == format::Format::Archive && self.placeholder.is_none()).map(Path::to_path_buf);
        if self.archive.as_ref().map(|a| &a.path) != want.as_ref() {
            let focused = !self.explorer_shown();
            self.archive = want.map(|path| {
                let mut a = ArchiveView {
                    path,
                    listing: Arc::new(Mutex::new(None)),
                    entries: None,
                    dir: String::new(),
                    rows: Vec::new(),
                    selected: BTreeSet::new(),
                    anchor: None,
                    scroll: 0.0,
                    glide: None,
                    back: Vec::new(),
                    forward: Vec::new(),
                    rubber: None,
                    pending: None,
                    thumbs: HashMap::new(),
                    thumb_px: Arc::new(Mutex::new(Vec::new())),
                    thumb_gen: Arc::new(AtomicU64::new(0)),
                    writable: None,
                    focused,
                    keep: Vec::new(),
                };
                a.relist(String::new());
                a
            });
        }
        let Some(a) = self.archive.as_mut() else { return };
        if a.entries.is_none() {
            if let Some(r) = a.listing.lock().ok().and_then(|mut l| l.take()) {
                a.entries = Some(r);
                let dir = std::mem::take(&mut a.dir);
                // Still there after a relist? Else its top.
                let keep = dir.is_empty() || a.list().is_some_and(|l| l.iter().any(|e| e.dir && e.path == dir));
                a.show_dir(if keep { dir } else { String::new() });
                let keep = std::mem::take(&mut a.keep);
                a.selected = (0..a.rows.len()).filter(|&r| a.entry(r).is_some_and(|e| keep.contains(&e.path))).collect();
                a.anchor = a.selected.first().copied();
            }
        }
        let made: Vec<_> = a.thumb_px.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
        for (p, w, h, px) in made {
            if let Ok(b) = g.bitmap(w, h, &px) {
                a.thumbs.insert(p, b);
            }
        }
    }

    /// Still reading the listing or thumbnails: looked at again on the poll timer (`TIMER_POLL`), not
    /// every vsync (a big solid 7z's thumbnails drew whole frames flat out for as long as they took).
    pub(super) fn archive_waiting(&self) -> bool {
        self.archive.as_ref().is_some_and(|a| a.entries.is_none() || a.thumb_px.lock().is_ok_and(|v| !v.is_empty()) || Arc::strong_count(&a.thumb_px) > 1)
    }

    /// The card: the photo area's width, the explorer card's top and bottom.
    fn archive_geom(&self) -> Geom {
        // Under the toolbar, which sits over the photo's column.
        let card = self.sheet_area();
        // On the page, what it holds is in the window's status row; a partly locked one's button is in the header, or
        // still at the foot where that's too narrow.
        let foot = !self.on_page_rows() || (card.right - card.left < 620.0 && self.archive.as_ref().is_some_and(|a| !a.shut() && a.locks(None).0 > 0));
        // The header's buttons, the rows and the scrollbar share two edges: the page's own, or a margin inside the card.
        let (inset, head) = if self.on_page() { (0.0, BTN + 8.0) } else { (12.0, HEADER_H) };
        let height = self.explorer.look.height.max(1) as f32;
        let rh = crate::gfx::row(ROW_BASE) * height;
        let (top, bottom) = (card.top + head + COLS_H + 2.0, card.bottom - if foot { FOOT_H } else { 0.0 });
        let over = self.archive.as_ref().is_some_and(|a| a.rows.len() as f32 * rh > bottom - top);
        let list = D2D_RECT_F { left: card.left + inset, top, right: card.right - inset - if over { crate::ui::SCROLL_W + 4.0 } else { 0.0 }, bottom };
        let icon = if height <= 1.0 { (24.0, 18.0) } else { ((rh - 8.0) * 4.0 / 3.0, rh - 8.0) };
        let size_w = 100.0;
        let date_w = if card.right - card.left > 560.0 { 150.0 } else { 0.0 };
        let name_end = list.right - date_w - size_w - 8.0;
        Geom { card, list, foot, head, inset, rh, name: (list.left, name_end.max(list.left + 80.0)), icon }
    }

    /// The row at y on the list (None past the last).
    fn archive_row_at(&self, y: f32) -> Option<usize> {
        let g = self.archive_geom();
        let a = self.archive.as_ref()?;
        let i = ((y - g.list.top + a.scroll) / g.rh).floor();
        (i >= 0.0 && (i as usize) < a.rows.len()).then_some(i as usize)
    }

    pub(super) fn draw_archive(&mut self, g: &Gfx) {
        if !self.archive_shown() {
            return;
        }
        let card = self.archive_geom().card;
        if card.right - card.left < 240.0 || card.bottom - card.top < 160.0 {
            return;
        }
        if !self.on_page() {
            ui::card(g, card);
        }
        self.hits.add(Hit::ArchiveCard, card);
        // Never dimmed without the keyboard (2026-11-15; it was, 2026-11-12), as the explorer and the editor:
        // its selection turns grey and its cursor hides instead.
        let focused = self.archive.as_ref().is_some_and(|a| a.focused) && !self.explorer.focused && !self.text_focused();
        let keys = self.fades.get(Hit::ArchiveCard, focused);
        self.draw_archive_content(g, keys);
    }

    fn draw_archive_content(&mut self, g: &Gfx, keys: f32) {
        let geo = self.archive_geom();
        let (card, list, rh) = (geo.card, geo.list, geo.rh);
        let t = theme::t();
        let Some(a) = self.archive.as_ref() else { return };
        let name = a.path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let dir = a.dir.clone();
        let nsel = a.selected.len();
        let working = self.extracting.is_some();
        let (can_back, can_fwd, can_up) = (!a.back.is_empty(), !a.forward.is_empty(), !a.dir.is_empty());
        let ready = matches!(a.entries, Some(Ok(_))) && !working;

        // The header: Back, Forward, Up; where in the archive (each part a step up); the actions.
        let on_page = self.on_page();
        let pad = geo.inset;
        let btn = BTN;
        let by = card.top + if on_page { 0.0 } else { (HEADER_H - btn) / 2.0 };
        let mut x = card.left + pad;
        for (id, glyph, on) in [(Hit::ArchiveBack, 0xE72Bu16, can_back), (Hit::ArchiveForward, 0xE72A, can_fwd), (Hit::ArchiveUp, 0xE74A, can_up)] {
            let r = rect(x, by, btn, btn);
            if on {
                self.hits.add(id, r);
            }
            let st = self.state(id, on);
            let fg = ui::quiet_frame(g, r, ui::Kind::Standard, &st);
            g.text(&[glyph], &g.fonts.icons, r, fg, Align::Center);
            x += btn + 2.0;
        }
        x += 6.0;
        let all_label = if nsel > 0 { format!("Extract {nsel} item{}", if nsel == 1 { "" } else { "s" }) } else { "Extract all".to_string() };
        let to_label = "Extract to\u{2026}";
        let w_all = g.measure(&wide(&all_label), &g.fonts.body).ceil() + 28.0;
        let w_to = g.measure(&wide(to_label), &g.fonts.body).ceil() + 28.0;
        let r_all = rect(card.right - pad - w_all, by, w_all, btn);
        let r_to = rect(r_all.left - 8.0 - w_to, by, w_to, btn);
        for (id, r, label, kind) in [(Hit::ArchiveExtractTo, r_to, to_label.to_string(), ui::Kind::Standard), (Hit::ArchiveExtractAll, r_all, all_label, ui::Kind::Accent)] {
            if ready {
                self.hits.add(id, r);
            }
            let st = self.state(id, ready);
            let fg = ui::button_frame(g, r, kind, &st);
            g.text(&wide(&label), &g.fonts.body, r, fg, Align::Center);
        }
        let mut parts = vec![name.clone()];
        parts.extend(dir.split('/').filter(|s| !s.is_empty()).map(str::to_string));
        let mut crumb_right = r_to.left - 12.0;
        // A partly locked one's button, beside them.
        let (shut, locked) = self.archive.as_ref().map_or((false, false), |a| (a.shut(), a.locks(None).0 > 0));
        let unlock = "Enter password\u{2026}";
        let unlock_w = g.measure(&wide(unlock), &g.fonts.body).ceil() + 28.0;
        let unlock_head = (locked && !shut && !geo.foot).then(|| rect(r_to.left - 8.0 - unlock_w, by, unlock_w, btn));
        if let Some(r) = unlock_head {
            crumb_right = r.left - 12.0;
        }
        let n = parts.len();
        for (i, p) in parts.iter().enumerate() {
            if x >= crumb_right {
                break;
            }
            let last = i + 1 == n;
            let w = (g.measure(&wide(p), &g.fonts.body).ceil() + 14.0).min(crumb_right - x);
            let r = rect(x, by, w, btn);
            if !last {
                self.hits.add(Hit::ArchiveCrumb(i as u32), r);
                let st = self.state(Hit::ArchiveCrumb(i as u32), true);
                ui::quiet_frame(g, r, ui::Kind::Standard, &st);
            }
            g.text(&wide(p), &g.fonts.body, rect(x + 7.0, by, w - 14.0, btn), rgb(if last { t.text } else { t.label }), Align::Left);
            x += w;
            if !last {
                g.text(&[0xE76C], &g.fonts.small_icons, rect(x, by, 14.0, btn), rgb(t.placeholder), Align::Center);
                x += 14.0;
            }
        }

        // Column titles, the explorer's (its font and placeholder ink).
        let hy = card.top + geo.head;
        if !on_page {
            g.fill(rect(card.left + 1.0, hy - 0.5, card.right - card.left - 2.0, g.px()), rgb(t.divider));
        }
        let date_w = if card.right - card.left > 560.0 { 150.0 } else { 0.0 };
        let size_r = list.right - date_w - 4.0;
        let size_w = 100.0;
        let name_x = list.left + 6.0 + geo.icon.0 + 8.0;
        let col_y = rect(0.0, hy + 2.0, 0.0, COLS_H);
        g.text(&wide("Name"), &g.fonts.body, D2D_RECT_F { left: list.left + 8.0, right: size_r - size_w, ..col_y }, rgb(t.placeholder), Align::Left);
        g.text(&wide("Size"), &g.fonts.body, D2D_RECT_F { left: size_r - size_w, right: size_r - 10.0, ..col_y }, rgb(t.placeholder), Align::Right);
        if date_w > 0.0 {
            g.text(&wide("Date modified"), &g.fonts.body, D2D_RECT_F { left: size_r + 8.0, right: list.right, ..col_y }, rgb(t.placeholder), Align::Left);
        }

        // The rows, as the explorer draws them, the wheel's glide a step on.
        if self.archive.as_mut().is_some_and(|a| crate::motion::glide_step(&mut a.glide, &mut a.scroll)) {
            self.invalidate();
        }
        let Some(a) = self.archive.as_ref() else { return };
        let total = a.rows.len();
        let view_h = (list.bottom - list.top).max(1.0);
        let max_scroll = (total as f32 * rh - view_h).max(0.0);
        let scroll = a.scroll.clamp(0.0, max_scroll);
        self.hits.add(Hit::ArchiveList, D2D_RECT_F { left: card.left, right: card.right, ..list });
        // On the page the rows fade out where there are more, with no edge to stop at.
        if on_page {
            let more = (max_scroll - scroll).clamp(0.0, super::textview::FADE_BOTTOM);
            g.push_vfade_layer(list, scroll.min(super::textview::FADE_TOP), more);
        }
        g.push_clip(D2D_RECT_F { left: card.left, right: card.right, ..list });
        let first = (scroll / rh).floor() as usize;
        let last = (((scroll + view_h) / rh).ceil() as usize + 1).min(total);
        let hover_tint = ui::hover_tint();
        let dragging = self.explorer.row_drag.as_ref().is_some_and(|d| d.active);
        let drop_dir = self.explorer.row_drag.as_ref().filter(|d| d.active).and_then(|d| d.into.clone());
        for vi in first..last {
            let row_r = rect(list.left, g.snap(list.top + vi as f32 * rh - scroll), list.right - list.left, rh);
            let visible = D2D_RECT_F { top: row_r.top.max(list.top), bottom: row_r.bottom.min(list.bottom), ..row_r };
            if visible.bottom > visible.top {
                self.hits.add(Hit::ArchiveRow(vi as u32), visible);
            }
            let a = self.archive.as_ref().unwrap();
            let Some(e) = a.entry(vi).cloned() else { break };
            let selected = a.selected.contains(&vi);
            let cursor = a.anchor == Some(vi);
            self.a11y_mark(Hit::ArchiveRow(vi as u32), super::a11y::Mark::Selected(selected));
            let is_target = drop_dir.as_deref().is_some_and(|d| e.dir && d == e.path);
            let hovered = self.hover == Some(Hit::ArchiveRow(vi as u32)) && !dragging;
            let hover = self.fades.hover(Hit::ArchiveRow(vi as u32), hovered);
            let lit = hovered && self.pressed == Some(Hit::ArchiveRow(vi as u32)) && self.archive.as_ref().is_some_and(|a| a.rubber.is_none());
            if vi % 2 == 1 && self.settings.explorer_stripes {
                g.fill_round(row_r, ui::R_SMALL, rgb(t.stripe));
            }
            if selected || is_target {
                g.fill_round(row_r, ui::R_SMALL, if is_target { rgb(t.selected) } else { ui::selected_fill(keys, hover) });
            } else if hover > 0.0 {
                g.fill_round(row_r, ui::R_SMALL, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..hover_tint });
            }
            if lit {
                g.fill_round(row_r, ui::R_SMALL, ui::pressed_fill());
            }
            let at_cursor = if cursor && selected { keys } else { 0.0 };
            if is_target {
                ui::stroke(g, row_r, ui::R_SMALL, rgb(t.accent));
            } else {
                ui::row_line(g, row_r, ui::R_SMALL, at_cursor);
            }
            let ink = |c: u32| rgb(if selected { ui::picked_ink(c) } else { c });
            let fade: f32 = if e.encrypted { 0.45 } else { 1.0 };
            // The picture: its thumbnail, else Windows' icon for the type, a folder's.
            let ib = rect(list.left + 6.0, row_r.top + (rh - geo.icon.1) / 2.0, geo.icon.0, geo.icon.1);
            let thumb = self.archive.as_ref().unwrap().thumbs.get(&e.path).cloned();
            let dip = if geo.icon.1 >= 32.0 { geo.icon.1.min(48.0).floor() } else { 16.0 };
            if let Some(b) = thumb {
                let s = unsafe { b.GetSize() };
                let k = (geo.icon.0 / s.width.max(1.0)).min(geo.icon.1 / s.height.max(1.0));
                let (w, h) = (s.width * k, s.height * k);
                g.fill_round(ib, 2.0, rgb(t.field));
                g.draw_bitmap(&b, rect(ib.left + (geo.icon.0 - w) / 2.0, ib.top + (geo.icon.1 - h) / 2.0, w, h), 1.0);
            } else if e.dir {
                super::explorer_view::shell_icon(g, &crate::shell_icons::Kind::Folder, ib, 1.0, lit.then_some(t.on_accent));
            } else {
                if !super::explorer_view::shell_icon_at(g, &super::explorer_view::file_icon_of(Path::new(e.name()), true), ib, dip, fade.max(0.8), lit.then_some(t.on_accent)) {
                    g.text(&[0xE7C3], &g.fonts.body_icons, ib, ink(t.icon), Align::Center);
                }
            }
            let row_y = D2D_RECT_F { top: row_r.top, bottom: row_r.bottom, left: 0.0, right: 0.0 };
            let label = if e.encrypted { format!("{}  \u{1f512}", e.name()) } else { e.name().to_string() };
            g.text(&wide(&label), &g.fonts.body, D2D_RECT_F { left: name_x, right: size_r - size_w - 8.0, ..row_y }, ink(t.text), Align::Left);
            if !e.dir {
                g.text_tabular(&wide(&format_bytes(e.size as u64)), &g.fonts.body, D2D_RECT_F { left: size_r - size_w, right: size_r - 10.0, ..row_y }, ink(t.placeholder), Align::Right);
            }
            if date_w > 0.0 {
                g.text_tabular(&wide(&date_text(e.mtime)), &g.fonts.body, D2D_RECT_F { left: size_r + 8.0, right: list.right, ..row_y }, ink(t.placeholder), Align::Left);
            }
        }
        // The selection rectangle, inside the list.
        let a = self.archive.as_ref().unwrap();
        if let Some(m) = a.rubber.as_ref().filter(|m| m.active) {
            let (x0, y0) = (m.start.0, m.start.1 - scroll + list.top);
            let (x1, y1) = m.pointer;
            let r = D2D_RECT_F { left: x0.min(x1).max(list.left), top: y0.min(y1).max(list.top), right: x0.max(x1).min(list.right), bottom: y0.max(y1).min(list.bottom) };
            if r.right > r.left && r.bottom > r.top {
                g.fill(r, gfx::rgba(t.accent, 0.14));
                g.outline_round(r, 0.0, rgb(t.accent), g.px());
            }
        }
        // A drop into this folder (the list itself, not a folder row): the list outlined.
        if drop_dir.as_deref().is_some_and(|d| d == a.dir) {
            ui::stroke(g, D2D_RECT_F { top: list.top + 1.0, bottom: list.bottom - 1.0, ..list }, ui::CONTROL_R, rgb(t.accent));
        }
        let note = match &a.entries {
            None => Some("Reading\u{2026}".to_string()),
            Some(Err(_)) if a.shut() => Some("This archive is locked with a password".to_string()),
            Some(Err(e)) => Some(format!("Can't read this archive: {e}")),
            Some(Ok(_)) if a.rows.is_empty() => Some(if a.dir.is_empty() { "This archive is empty" } else { "This folder is empty" }.to_string()),
            _ => None,
        };
        g.pop_clip();
        if on_page {
            g.pop_layer();
        }
        if let Some(n) = note {
            g.text(&wide(&n), &g.fonts.body, rect(list.left, list.top + 12.0, list.right - list.left, 24.0), rgb(t.placeholder), Align::Center);
        }
        // A locked one's button: under that when nothing of it shows, else in the header (on the page) or the footer.
        let mut foot_right = card.right - 16.0;
        if locked {
            let (label, w) = (unlock, unlock_w);
            let r = if shut { rect(g.snap((list.left + list.right - w) / 2.0), list.top + 46.0, w, btn) } else { unlock_head.unwrap_or(rect(card.right - pad - w, card.bottom - (FOOT_H + btn) / 2.0, w, btn)) };
            if !shut {
                foot_right = r.left - 12.0;
            }
            self.hits.add(Hit::ArchiveUnlock, r);
            let st = self.state(Hit::ArchiveUnlock, true);
            let fg = ui::button_frame(g, r, ui::Kind::Standard, &st);
            g.text(&wide(label), &g.fonts.body, r, fg, Align::Center);
        }
        // The scrollbar, when the list overflows (the explorer's thumb).
        if max_scroll > 0.0 {
            let thumb_h = (view_h * view_h / (total as f32 * rh)).max(28.0);
            let ty = list.top + (view_h - thumb_h) * scroll / max_scroll;
            ui::scroll_thumb(g, rect(card.right - pad - ui::SCROLL_W, ty, ui::SCROLL_W, thumb_h), 0.0);
        }

        // The footer: what's here (the window's status row says it on the page).
        if self.on_page_rows() {
            return;
        }
        let foot = D2D_RECT_F { top: card.bottom - FOOT_H, ..card };
        let text_r = D2D_RECT_F { left: card.left + pad, right: foot_right, ..foot };
        let parts: Vec<String> = self.archive_status().into_iter().map(|p| p.1).collect();
        if !parts.is_empty() {
            g.text(&wide(&parts.join(" \u{b7} ")), &g.fonts.body, text_r, rgb(t.label), Align::Left);
        }
    }

    /// What's selected and what it holds, each with how soon a narrow status row gives it up (the higher the sooner).
    pub(super) fn archive_status(&self) -> Vec<(u8, String)> {
        let Some(a) = self.archive.as_ref() else { return Vec::new() };
        let Some(all) = a.list() else { return Vec::new() };
        let files = all.iter().filter(|e| !e.dir).count();
        let bytes: i64 = all.iter().map(|e| e.size).sum();
        let enc = all.iter().filter(|e| e.encrypted).count();
        let mut out = Vec::new();
        if !a.selected.is_empty() {
            out.push((0, format!("{} selected", a.selected.len())));
        }
        out.push((1, format!("{files} file{}", if files == 1 { "" } else { "s" })));
        out.push((4, format!("{} unpacked", format_bytes(bytes as u64))));
        if enc > 0 {
            out.push((2, format!("{enc} locked with a password")));
        }
        if matches!(&a.entries, Some(Ok(l)) if l.damaged.is_some()) {
            out.push((2, "the archive is damaged, so some files are missing".to_string()));
        }
        out
    }

    // --- Pointer -----------------------------------------------------------------------------------------------

    /// A press on the list at (x, y): on a row's name, it selects (Ctrl adds or takes away, Shift reaches from the
    /// cursor) and may become a drag; beside the names or under the rows, the selection rectangle.
    pub(super) fn archive_press(&mut self, x: f32, y: f32) {
        let (ctrl, shift) = unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) };
        let geo = self.archive_geom();
        let row = self.archive_row_at(y);
        let on_name = x >= geo.name.0 && x <= geo.name.1;
        // A click inside takes the keys from the explorer.
        self.explorer.focused = false;
        let Some(a) = self.archive.as_mut() else { return };
        a.focused = true;
        let scroll = a.scroll;
        match row {
            Some(r) if on_name => {
                if shift {
                    let from = a.anchor.unwrap_or(r);
                    if !ctrl {
                        a.selected.clear();
                    }
                    a.selected.extend(from.min(r)..=from.max(r));
                } else if ctrl {
                    if !a.selected.remove(&r) {
                        a.selected.insert(r);
                    }
                    a.anchor = Some(r);
                } else if a.selected.contains(&r) {
                    // Maybe a drag of all of them: a plain click picks it alone on release.
                    a.pending = Some(r);
                    a.anchor = Some(r);
                } else {
                    a.selected.clear();
                    a.selected.insert(r);
                    a.anchor = Some(r);
                }
                if a.selected.contains(&r) {
                    self.archive_drag_start(x, y);
                }
            }
            _ => {
                let before = if ctrl { a.selected.clone() } else { BTreeSet::new() };
                a.rubber = Some(Rubber { start: (x, y - geo.list.top + scroll), pointer: (x, y), active: false, add: ctrl, before });
            }
        }
        self.invalidate();
    }

    /// The pointer moved with the button down: the rectangle selects what it crosses (scrolling past the list's
    /// top or bottom).
    pub(super) fn archive_pointer(&mut self, x: f32, y: f32) {
        let geo = self.archive_geom();
        let Some(a) = self.archive.as_mut() else { return };
        let Some(m) = a.rubber.as_mut() else { return };
        m.pointer = (x, y);
        if !m.active {
            let py = y - geo.list.top + a.scroll;
            if (x - m.start.0).abs() + (py - m.start.1).abs() <= DRAG_START {
                return;
            }
            m.active = true;
        }
        let out = if y < geo.list.top { y - geo.list.top } else if y > geo.list.bottom { y - geo.list.bottom } else { 0.0 };
        let max = (a.rows.len() as f32 * geo.rh - (geo.list.bottom - geo.list.top)).max(0.0);
        if out != 0.0 {
            a.glide = None;
            a.scroll = (a.scroll + out * 0.5).clamp(0.0, max);
        }
        let m = a.rubber.as_ref().unwrap();
        let py = y.clamp(geo.list.top, geo.list.bottom) - geo.list.top + a.scroll;
        let (top, bottom) = (m.start.1.min(py), m.start.1.max(py));
        let n = a.rows.len();
        let mut picked = if m.add { m.before.clone() } else { BTreeSet::new() };
        if n > 0 && bottom >= 0.0 {
            let first = (top / geo.rh).floor().max(0.0) as usize;
            let last = ((bottom / geo.rh).floor().max(0.0) as usize).min(n - 1);
            if first < n {
                picked.extend(first..=last);
                a.anchor = Some(if py >= m.start.1 { last } else { first });
            }
        }
        a.selected = picked;
        self.invalidate();
    }

    /// The button came up: a rectangle ends; a press on a selected row that didn't drag picks it alone; a click
    /// on empty space (no rectangle) clears the selection.
    pub(super) fn archive_release(&mut self, dragged: bool) {
        let Some(a) = self.archive.as_mut() else { return };
        if let Some(m) = a.rubber.take() {
            if !m.active && !m.add {
                a.selected.clear();
                a.anchor = None;
            }
        }
        if let Some(r) = a.pending.take().filter(|_| !dragged) {
            a.selected.clear();
            a.selected.insert(r);
        }
        self.invalidate();
    }

    /// A double-click: a folder goes in. A file does nothing.
    pub(super) fn archive_double(&mut self, y: f32) {
        let Some(r) = self.archive_row_at(y) else { return };
        let Some(a) = self.archive.as_mut() else { return };
        if let Some(e) = a.entry(r).filter(|e| e.dir).cloned() {
            a.go(e.path);
            self.invalidate();
        }
    }

    /// Up a folder (Up, Backspace).
    pub(super) fn archive_up(&mut self) {
        let Some(a) = self.archive.as_mut() else { return };
        if a.dir.is_empty() {
            return;
        }
        let up = a.dir.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string());
        a.go(up);
        self.invalidate();
    }

    /// Back (and the mouse's Back button) / Forward: the folders visited. False when there's nowhere to go, so the
    /// button falls through to the files viewed.
    pub(super) fn archive_history(&mut self, back: bool) -> bool {
        let Some(a) = self.archive.as_mut() else { return false };
        let to = if back { a.back.pop() } else { a.forward.pop() };
        let Some(to) = to else { return false };
        let cur = std::mem::take(&mut a.dir);
        if back {
            a.forward.push(cur);
        } else {
            a.back.push(cur);
        }
        a.show_dir(to);
        self.invalidate();
        true
    }

    /// The header's path: part `i` (0, the archive's top).
    pub(super) fn archive_crumb(&mut self, i: usize) {
        let Some(a) = self.archive.as_mut() else { return };
        let to: Vec<&str> = a.dir.split('/').filter(|s| !s.is_empty()).take(i).collect();
        let to = to.join("/");
        a.go(to);
        self.invalidate();
    }

    // --- Dragging ----------------------------------------------------------------------------------------------

    /// What's selected, as the explorer's row drag carries it: stand-in paths under the archive (for its card's
    /// name and count) and the entries themselves.
    fn archive_drag_start(&mut self, x: f32, y: f32) {
        let Some(a) = self.archive.as_ref() else { return };
        let entries: Vec<String> = a.selected.iter().filter_map(|&r| a.entry(r)).map(|e| e.path.clone()).collect();
        if entries.is_empty() {
            return;
        }
        let paths = entries.iter().map(|p| a.path.join(p.replace('/', "\\"))).collect();
        let src = super::explorer::ArchiveSource { archive: a.path.clone(), entries, strip: a.dir.clone() };
        self.explorer.row_drag = Some(super::explorer::RowDrag {
            right: false,
            side: None,
            folders: None,
            start: (x, y),
            paths,
            active: false,
            target: None,
            target_rect: None,
            opened: std::time::Instant::now(),
            archive: Some(src),
            into: None,
            external: None,
        });
    }

    /// While the explorer's rows are dragged over the card: the folder of the archive a drop would add them to (a
    /// folder row's, else the one showing) and what stands for it. None over anything else, for archive rows
    /// themselves, or when the archive can't take files (RAR, CAB, ISO, locked...).
    /// The rect is None for the folder showing (the list outlines itself; a filled drop box over the whole list was a
    /// wall of red).
    pub(super) fn archive_drop_at(&mut self, x: f32, y: f32) -> Option<(String, Option<D2D_RECT_F>)> {
        if !self.archive_shown() || self.explorer.row_drag.as_ref().is_some_and(|d| d.archive.is_some()) {
            return None;
        }
        let hit = self.hit(x, y)?;
        if !matches!(hit, Hit::ArchiveCard | Hit::ArchiveList | Hit::ArchiveRow(_)) {
            return None;
        }
        let geo = self.archive_geom();
        let a = self.archive.as_mut()?;
        a.list()?;
        // (Not known yet: asked, and a drop does nothing for that moment. A slow drive froze the drag.)
        if a.writable.is_none() {
            let known = Arc::new(OnceLock::new());
            let (k, p) = (known.clone(), a.path.clone());
            let _ = std::thread::Builder::new().name("archive-can-add".into()).spawn(move || k.set(crate::decodehost::archive_can_add(&p)));
            // (A local archive answers at once: no blink of "can't be dropped".)
            for _ in 0..10 {
                if known.get().is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            a.writable = Some(known);
        }
        if !matches!(a.writable.as_ref()?.get(), Some(Ok(()))) {
            return None;
        }
        if let Hit::ArchiveRow(i) = hit {
            if let Some(e) = a.entry(i as usize).filter(|e| e.dir) {
                return Some((e.path.clone(), Some(self.hits.rect_of(hit)?)));
            }
        }
        let _ = geo;
        Some((a.dir.clone(), None))
    }

    /// Why files can't be dropped in, when that's known (for the drag card).
    pub(super) fn archive_drop_refused(&self) -> Option<String> {
        self.archive.as_ref()?.writable.as_ref()?.get()?.as_ref().err().cloned()
    }

    /// Archive rows dropped onto a folder: extracted there.
    pub(super) fn archive_drop_out(&mut self, src: super::explorer::ArchiveSource, dest: PathBuf) {
        let chosen = src.entries.clone();
        let total = self.archive_size(&chosen);
        self.archive_run(Some(chosen), src.strip, dest, total);
    }

    /// How big `chosen` of the archive showing are, unpacked.
    fn archive_size(&self, chosen: &[String]) -> u64 {
        let picked = crate::decodehost::picker(chosen);
        self.archive.as_ref().and_then(|a| a.list()).map_or(0, |l| l.iter().filter(|e| !e.dir && picked(e)).map(|e| e.size.max(0) as u64).sum())
    }

    /// Files dropped onto the card: added to the archive, in folder `dir`.
    pub(super) fn archive_drop_in(&mut self, paths: Vec<PathBuf>, dir: String) {
        let Some(a) = self.archive.as_mut().filter(|_| !paths.is_empty()) else { return };
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        // The thumbnail thread may still be reading it: stop that first.
        a.thumb_gen.fetch_add(1, Ordering::Relaxed);
        let archive = a.path.clone();
        let paths = crate::explorer::outermost(paths);
        let ex = Extracting::new(Slot::Files, "Adding", file_name(&archive), 0, None);
        let w = ex.clone();
        let run = move || {
            let (total, links) = arc::measure(&paths);
            w.set_total(total);
            let r = crate::decodehost::archive_add(&archive, &paths, &dir, &mut |written, _| {
                w.set_done(written);
                w.go_on()
            });
            Done::ArchiveAdded { archive, dir, result: r.map(|n| (n, links)) }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_archive_added(&mut self, archive: PathBuf, dir: String, result: Result<(usize, usize), String>) {
        let own_window = self.job_over(Slot::Files);
        if let Some(a) = self.archive.as_mut().filter(|a| a.path == archive) {
            a.relist(dir);
        }
        match result {
            Ok((n, links)) => {
                let left = match links {
                    0 => String::new(),
                    1 => ", 1 link left out".into(),
                    n => format!(", {n} links left out"),
                };
                self.show_toast(format!("Added {n} file{} to \u{201c}{}\u{201d}{left}", if n == 1 { "" } else { "s" }, file_name(&archive)), false);
            }
            Err(e) if e == "cancelled" => self.show_toast("Adding cancelled", false),
            Err(_) if own_window => {}
            Err(e) => self.show_toast(format!("Couldn't add: {e}"), false),
        }
        self.invalidate();
    }

    /// Archive rows dragged out of the window, as files in a temporary folder. They're extracted on a thread while they're
    /// dragged: until then empty ones stand in, and a drop waits for the real ones (`clipboard::Coming`).
    pub(super) fn archive_drag_out(&mut self, src: &super::explorer::ArchiveSource) {
        // (It can't be asked for in the middle of a drag: they can be dragged once it's known.)
        if self.archive.as_ref().is_some_and(|a| a.path == src.archive && a.locks(Some(&src.entries)).0 > 0) {
            return self.ask_password(Locked { archive: src.archive.clone(), then: Then::Show, wrong: false, partly: false });
        }
        let dirs: std::collections::HashSet<&str> = self.archive.as_ref().and_then(|a| a.list()).into_iter().flatten().filter(|e| e.dir).map(|e| e.path.as_str()).collect();
        let dest = crate::tempfiles::fresh(crate::tempfiles::ARCHIVE);
        if std::fs::create_dir_all(&dest).is_err() {
            return;
        }
        let mut paths: Vec<PathBuf> = Vec::new();
        for e in &src.entries {
            let Some(p) = arc::safe_target(&dest, e, &src.strip).filter(|p| !p.exists()) else { continue };
            let made = if dirs.contains(e.as_str()) { std::fs::create_dir_all(&p) } else { std::fs::File::create(&p).map(|_| ()) };
            if made.is_ok() {
                paths.push(p);
            }
        }
        if paths.is_empty() {
            return;
        }
        let coming = Arc::new(crate::clipboard::Coming::default());
        let (c, s, d, tops) = (coming.clone(), src.clone(), dest.clone(), paths.clone());
        let started = std::thread::Builder::new().name("archive-drag".into()).spawn(move || {
            // Beside them, then each in its stand-in's place: never half a file under its own name.
            let part = d.with_extension("part");
            let r = crate::decodehost::archive_extract(&s.archive, &part, &s.strip, Some(&s.entries), &mut |_, _| !c.stopped());
            let mut here = 0;
            if r.is_ok() && !c.stopped() {
                for t in &tops {
                    let _ = std::fs::remove_dir(t); // (an empty stand-in: a file's is replaced)
                    let Ok(rel) = t.strip_prefix(&d) else { continue };
                    here += std::fs::rename(part.join(rel), t).is_ok() as usize;
                }
            }
            let _ = std::fs::remove_dir_all(&part);
            c.finish(here == tops.len());
        });
        if started.is_err() {
            return;
        }
        // Small ones are out before the drag has begun.
        for _ in 0..25 {
            if coming.here().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let hwnd = self.hwnd;
        match coming.here() {
            Some(true) => crate::clipboard::drag_files(hwnd, &paths, None),
            Some(false) => {}
            None => {
                let waiting = Box::new(move || unsafe {
                    // (In Windows' drag loop, outside anything of the app's: as its drop target, app/dropin.rs.)
                    if let Some(app) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App).as_mut() {
                        app.show_toast("Extracting them first. Press Esc to stop.", false);
                    }
                });
                crate::clipboard::drag_files(hwnd, &paths, Some((coming.clone(), waiting)));
                if coming.here().is_none() {
                    coming.stop();
                }
            }
        }
        if coming.here() == Some(false) && !coming.stopped() {
            self.show_toast("Couldn't extract them", false);
        }
    }

    /// What Extract takes: the rows selected (folders with all inside), from the folder showing; else all of it.
    /// (None: all of it; else the entries chosen, as `decodehost::picked` reads them.)
    fn archive_pick(&self) -> Option<(Option<Vec<String>>, String, u64)> {
        let a = self.archive.as_ref()?;
        let list = a.list()?;
        if a.selected.is_empty() {
            let total = list.iter().filter(|e| !e.dir).map(|e| e.size.max(0) as u64).sum();
            return Some((None, String::new(), total));
        }
        let chosen: Vec<String> = a.selected.iter().filter_map(|&r| a.entry(r)).map(|e| e.path.clone()).collect();
        let total = self.archive_size(&chosen);
        let strip = a.dir.clone();
        Some((Some(chosen), strip, total))
    }

    /// Extract all (or the selection): beside the archive, into a new folder named after it.
    pub(super) fn archive_extract_beside(&mut self) {
        let Some(a) = self.archive.as_ref() else { return };
        let Some(parent) = a.path.parent() else { return };
        let dest = unique_folder(parent, &base_name(&a.path));
        let Some((pick, strip, total)) = self.archive_pick() else { return };
        self.archive_run(pick, strip, dest, total);
    }

    /// Extract to…: into a folder picked.
    pub(super) fn archive_extract_to(&mut self) {
        let Some(start) = self.archive.as_ref().and_then(|a| a.path.parent().map(Path::to_path_buf)) else { return };
        let Some(dest) = (unsafe { self.pick_folder(&start) }) else { return };
        let Some((pick, strip, total)) = self.archive_pick() else { return };
        self.archive_run(pick, strip, dest, total);
    }

    /// A folder picker opening at `start`.
    pub(super) unsafe fn pick_folder(&self, start: &Path) -> Option<PathBuf> {
        unsafe {
            let dlg = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(o) = dlg.GetOptions() {
                let _ = dlg.SetOptions(o | FOS_PICKFOLDERS);
            }
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None) {
                let _ = dlg.SetFolder(&item);
            }
            dlg.Show(Some(self.hwnd)).ok()?;
            let item = dlg.GetResult().ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            Some(path)
        }
    }

    /// Extracts from the archive showing into `dest`, its password asked for first when that takes one.
    fn archive_run(&mut self, pick: Option<Vec<String>>, strip: String, dest: PathBuf, total: u64) {
        let Some(a) = self.archive.as_ref() else { return };
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        let archive = a.path.clone();
        let (locked, open) = a.locks(pick.as_deref());
        if locked > 0 {
            return self.ask_password(Locked { archive, then: Then::Extract { pick, strip, dest, total }, wrong: false, partly: open > 0 });
        }
        self.archive_extract(archive, pick, strip, dest, total, false);
    }

    /// The same, in a window of its own, with the password it has (`skip`: what's locked is to be left out).
    pub(super) fn archive_extract(&mut self, archive: PathBuf, pick: Option<Vec<String>>, strip: String, dest: PathBuf, total: u64, skip: bool) {
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        let ex = Extracting::new(Slot::Files, "Extracting", file_name(&archive), total, None);
        let w = ex.clone();
        let run = move || {
            let r = crate::decodehost::archive_extract(&archive, &dest, &strip, pick.as_deref(), &mut |written, _| {
                w.set_done(written);
                w.go_on()
            });
            let result = match r {
                _ if w.stopping() => Err("cancelled".to_string()),
                Ok(x) => {
                    let mut all = Extraction { skip, ..Default::default() };
                    all.add(&archive, &x);
                    Ok(all)
                }
                Err(e) => Err(format!("{}: {e}", file_name(&archive))),
            };
            Done::Extracted(ExtractResult { dests: vec![dest], result })
        };
        self.start_in_window(ex, Box::new(run));
    }

    // --- The right-click menu --------------------------------------------------------------------------------

    /// Right-click: on a row, its menu (the selection's, when it's in it, else it alone); elsewhere on the card,
    /// the whole archive's.
    pub(super) fn archive_menu(&mut self, x: f32, y: f32, hit: Hit) {
        self.explorer.focused = false;
        let row = if matches!(hit, Hit::ArchiveRow(_)) { self.archive_row_at(y) } else { None };
        let Some(a) = self.archive.as_mut() else { return };
        if a.list().is_none() {
            return;
        }
        a.focused = true;
        a.rubber = None;
        a.pending = None;
        match row {
            Some(r) if !a.selected.contains(&r) => {
                a.selected = [r].into();
                a.anchor = Some(r);
            }
            Some(r) => a.anchor = Some(r),
            None => {
                a.selected.clear();
                a.anchor = None;
            }
        }
        let n = a.selected.len();
        let folder = (n == 1).then(|| a.selected.first().and_then(|&r| a.entry(r))).flatten().is_some_and(|e| e.dir);
        let busy = self.extracting.is_some();
        let here = base_name(&a.path);
        let all = n == 0;
        let mut e = Vec::new();
        if folder {
            e.push(menus::item(menus::Action::ArchiveOpen, 0xE8B7, "Open", Some("Enter"), true));
            e.push(ui::Entry::Separator);
        }
        let to_here = if all { format!("Extract all to \u{201c}{here}\u{201d}") } else { format!("Extract to \u{201c}{here}\u{201d}") };
        e.push(menus::item(menus::Action::ArchiveExtractHere, 0xE8B7, &to_here, None, !busy));
        e.push(menus::item(menus::Action::ArchiveExtractTo, 0xE8DE, if all { "Extract all to\u{2026}" } else { "Extract to\u{2026}" }, None, !busy));
        e.push(ui::Entry::Separator);
        let copy = if n > 1 { format!("Copy {n} items") } else { "Copy".to_string() };
        e.push(menus::item(menus::Action::ArchiveCopy, 0xE8C8, &copy, accel(Cmd::Copy), !all && !busy));
        e.push(menus::item(menus::Action::ArchiveSelectAll, 0xE8B3, "Select all", accel(Cmd::SelectAll), true));
        self.show_menu(menus::MenuKind::Archive, e, x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    pub(super) fn archive_action(&mut self, action: menus::Action) {
        match action {
            menus::Action::ArchiveOpen => {
                if let Some(a) = self.archive.as_mut() {
                    if let Some(e) = a.selected.first().and_then(|&r| a.entry(r)).filter(|e| e.dir).cloned() {
                        a.go(e.path);
                    }
                }
            }
            menus::Action::ArchiveExtractHere => self.archive_extract_beside(),
            menus::Action::ArchiveExtractTo => self.archive_extract_to(),
            menus::Action::ArchiveCopy => self.archive_copy(),
            menus::Action::ArchiveSelectAll => {
                if let Some(a) = self.archive.as_mut() {
                    a.selected = (0..a.rows.len()).collect();
                }
            }
            _ => {}
        }
        self.invalidate();
    }

    /// Copy (Ctrl+C): the rows selected, extracted to a temporary folder (each time a new one: the clipboard may still
    /// have the last), then on the clipboard as files (Explorer's Paste takes them, and so does the explorer's).
    fn archive_copy(&mut self) {
        let Some(a) = self.archive.as_ref() else { return };
        let entries: Vec<String> = a.selected.iter().filter_map(|&r| a.entry(r)).map(|e| e.path.clone()).collect();
        if entries.is_empty() {
            return;
        }
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        let (archive, strip, total) = (a.path.clone(), a.dir.clone(), self.archive_size(&entries));
        if a.locks(Some(&entries)).0 > 0 {
            return self.ask_password(Locked { archive, then: Then::Copy { entries, strip, total }, wrong: false, partly: false });
        }
        self.archive_copy_out(archive, entries, strip, total);
    }

    pub(super) fn archive_copy_out(&mut self, archive: PathBuf, entries: Vec<String>, strip: String, total: u64) {
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        let ex = Extracting::new(Slot::Files, "Copying", file_name(&archive), total, None);
        let w = ex.clone();
        let run = move || {
            let dest = crate::tempfiles::fresh(crate::tempfiles::ARCHIVE);
            let r = crate::decodehost::archive_extract(&archive, &dest, &strip, Some(&entries), &mut |written, _| {
                w.set_done(written);
                w.go_on()
            });
            let result = match r {
                _ if w.stopping() => Err("cancelled".to_string()),
                Err(e) => Err(format!("{}: {e}", file_name(&archive))),
                // (Part of what was asked for isn't a copy of it: a paste would leave the rest out without a word.)
                Ok(arc::Extracted { why: Some(e), .. } | arc::Extracted { ended: Some(e), .. }) => Err(format!("{}: {e}", file_name(&archive))),
                Ok(x) if x.skipped_encrypted > 0 => Err(format!("{}: it's locked with a password", file_name(&archive))),
                Ok(_) => Ok(entries.iter().filter_map(|e| arc::safe_target(&dest, e, &strip)).filter(|p| p.exists()).collect()),
            };
            Done::ArchiveCopied { result }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_archive_copied(&mut self, result: Result<Vec<PathBuf>, String>) {
        let own_window = self.job_over(Slot::Files);
        match result {
            Ok(paths) if paths.is_empty() => self.show_toast("Couldn't extract them to copy", false),
            Ok(paths) => match crate::clipboard::set_files(self.hwnd, &paths, false) {
                Some(_) => self.show_toast(if paths.len() == 1 { "Copied 1 item".to_string() } else { format!("Copied {} items", paths.len()) }, false),
                None => self.show_toast("Another app is using the clipboard. Try again.", false),
            },
            Err(e) if e == "cancelled" => self.show_toast("Copying cancelled", false),
            Err(_) if own_window => {}
            Err(e) => self.show_toast(format!("Couldn't copy: {e}"), false),
        }
        self.invalidate();
    }

    /// The wheel over the card: four rows a notch, as the explorer.
    pub(super) fn archive_wheel(&mut self, delta: f32) {
        let geo = self.archive_geom();
        let Some(a) = self.archive.as_mut() else { return };
        let max = (a.rows.len() as f32 * geo.rh - (geo.list.bottom - geo.list.top)).max(0.0);
        crate::motion::glide_by(&mut a.glide, &mut a.scroll, -delta / 120.0 * geo.rh * super::explorer::WHEEL_ITEMS, max);
        self.invalidate();
    }

    /// Keys while an archive shows: ↑/↓ move (Shift extends), Enter goes into a folder, Backspace goes up,
    /// Alt+←/→ back and forward, Ctrl+A selects all.
    pub(super) fn archive_key(&mut self, vk: VIRTUAL_KEY, shift: bool) -> bool {
        if !self.archive_shown() || self.page_open() || self.menu.is_some() || self.explorer.focused || !self.archive.as_ref().is_some_and(|a| a.focused) {
            return false;
        }
        let k = Chord::now(vk);
        // With Alt, only what was given such a key.
        if k.alt && ![Cmd::SelectAll, Cmd::Up, Cmd::Copy].iter().any(|c| k.is(*c)) {
            return false;
        }
        let geo = self.archive_geom();
        let Some(a) = self.archive.as_mut() else { return false };
        let n = a.rows.len();
        match vk {
            VK_RETURN if a.shut() => {
                self.archive_unlock();
                return true;
            }
            _ if k.is(Cmd::SelectAll) => {
                a.selected = (0..n).collect();
            }
            VK_UP | VK_DOWN if n > 0 => {
                let cur = a.anchor.unwrap_or(if vk == VK_DOWN { usize::MAX } else { n });
                let next = if vk == VK_DOWN { cur.wrapping_add(1).min(n - 1) } else { cur.saturating_sub(1) };
                if !shift {
                    a.selected.clear();
                }
                a.selected.insert(next);
                a.anchor = Some(next);
                let y = next as f32 * geo.rh;
                let h = geo.list.bottom - geo.list.top;
                a.glide = None;
                if y < a.scroll {
                    a.scroll = y;
                } else if y + geo.rh > a.scroll + h {
                    a.scroll = y + geo.rh - h;
                }
            }
            VK_RETURN => {
                if let Some(e) = a.anchor.filter(|r| a.selected.contains(r)).and_then(|r| a.entry(r)).filter(|e| e.dir).cloned() {
                    a.go(e.path);
                }
            }
            _ if k.is(Cmd::Up) => {
                self.archive_up();
                return true;
            }
            _ if k.is(Cmd::Copy) => {
                self.archive_copy();
                return true;
            }
            // The keys act on what's picked, never on the archive around it.
            _ if (vk == VK_DELETE || k.is(Cmd::Delete)) && !a.selected.is_empty() => {
                self.show_toast("Looker can't delete files inside an archive", false);
                return true;
            }
            _ if k.is(Cmd::Rename) && !a.selected.is_empty() => {
                self.show_toast("Looker can't rename files inside an archive", false);
                return true;
            }
            _ => return false,
        }
        self.invalidate();
        true
    }
}


