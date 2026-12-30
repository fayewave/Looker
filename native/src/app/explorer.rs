//! The file explorer, after VEIL Transient's file tabs: a card at the left of the viewer (the info card's
//! twin), or, in browse mode, most of the window with the photo as a preview at its right.
//!
//! Its parts, top to bottom: the breadcrumb row (Back, Forward, Up, a History drop-down, the crumbs headed by
//! "This PC", and buttons for the sidebar, the grouping, the bookmark and browse mode), column headers that
//! sort (Name, Date modified, Size; Dimensions and Type as they fit), the list, and a filter box with the
//! folder's count. Once the card is wide enough a sidebar runs down its left: Bookmarks (opening into trees),
//! Favourites and the colour tags in use, History (folders listed lately) and Places (the user's folders
//! and the drives, also trees); a narrower card shows it in place of the list behind a toggle.
//!
//! Click an image to open it; Ctrl-click and Shift-click select several; double-click (or Enter) a folder to
//! list it, a file Looker doesn't show to open it with Windows (`shellverbs::open_default`). Up/Down walk the rows, opening files on the way. Dragging rows onto a folder (a row, a crumb, the
//! sidebar) moves them (Ctrl copies), and Ctrl+C / Ctrl+X / Ctrl+V work with Explorer's clipboard; Ctrl+Z
//! undoes (explorer_ops.rs). The listed folder is watched, so it stays live. An 8 px grip on the right border
//! resizes the card (260–640, double-click resets).

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::time::Instant;

use super::*;
use super::filetypes_page::Opens;
use crate::explorer::{self, ColKind, Collection, Group, History, Kind, Place, Row, SearchField, SideSection, Term, Watcher};
use crate::motion::Ease;
use crate::settings::{EXPLORER_MIN, INFO_MAX, InspectorSide};
use crate::textedit::TextEdit;
use crate::ui::TextField;

pub(super) const MARGIN: f32 = 12.0;
const SCROLL_MS: f32 = crate::motion::SCROLL_MS;
/// A wheel notch scrolls this many items, everywhere in Looker (it was 52 DIPs, two rows).
pub(super) const WHEEL_ITEMS: f32 = 4.0;
/// The filter menu's Type list: this many types as it opens, this many more for each Show more.
pub(super) const TYPES_STEP: usize = 10;
pub(super) const TYPES_MORE: usize = 20;

/// How far a wheel notch scrolls a grid view (Small icons, Tiles, the icons) whose lines are `line` DIPs tall
/// (four lines of big thumbnails, 1,200 DIPs a notch at Extra large, scrolled far too much). It
/// starts from Details' notch (four rows) and grows only gently with the cells (`GRID_WHEEL_GROWTH`), so every view
/// scrolls about as far as Details: Small icons 104 DIPs, Tiles ~149, Medium ~191, Large ~216, Extra large ~247
/// (about a line of thumbnails).
const GRID_WHEEL_GROWTH: f32 = 0.35;

pub(super) fn grid_wheel_step(line: f32) -> f32 {
    let row = super::explorer_view::row_h();
    row * WHEEL_ITEMS * (line / row).max(1.0).powf(GRID_WHEEL_GROWTH)
}
/// The pause after typing in a search's filter before it searches again (`research_due`).
pub(super) const TIMER_RESEARCH: usize = 30;
/// A row opened into a Looker View window: the window opens this long after the row's burst starts, so the burst is
/// seen (opening the window holds the UI thread every window shares, and the new window lands over the row).
/// `reregister_shell_windows`, twice after a hand-over (`TIMER_SHELL_AGAIN` then `TIMER_SHELL_AGAIN_2`).
pub(super) const TIMER_SHELL_AGAIN: usize = 43;
pub(super) const TIMER_SHELL_AGAIN_2: usize = 44;
/// A drive, disc, phone or mapped drive came or went (WM_DEVICECHANGE): the drives are read again once Windows has
/// been quiet this long (`devices_changed_due`), since one plug-in sends a burst of messages.
pub(super) const TIMER_DEVICES: usize = 46;
/// Rows streaming in (search results, details for a lazy column's sort or a field filter): the list sorts and
/// filters again once per wait (`App::resort_soon`), not per batch.
pub(super) const TIMER_RESORT: usize = 48;
const DEVICES_SETTLE_MS: u32 = 400;
pub(super) const TIMER_VIEWER_OPEN: usize = 31;

/// What `read_places` read last, for every window (all on the UI thread): Places' folders and the drives, the cloud
/// folders, the mapped network drives. A window opening takes them at once; F5 reads them again.
type PlacesRead = ((Vec<(String, PathBuf, u16)>, Vec<Row>), Vec<explorer::CloudPlace>, Vec<Row>);

thread_local! {
    static PLACES_READ: std::cell::RefCell<Option<PlacesRead>> = const { std::cell::RefCell::new(None) };
}
const VIEWER_OPEN_MS: u32 = 140;
/// The explorer edge's sticky change between the card and browse mode: how far a snap overshoots, and how long a
/// bounce swings.
const BOUNCE: f32 = 14.0;
pub(super) const SPRING_SECS: f32 = 0.62;
/// Browse mode coming in or out and the edge gliding to its place: slower than the app's 190 ms, so the explorer
/// moves with some weight.
pub(super) const EDGE_SECS: f32 = 0.30;

/// A pull of `d` DIPs off the sticky line as the edge shows it: it gives less the further it's pulled, about 23 DIPs
/// at the zone's end (iOS's rubber band: (1 - 1 / (d c / k + 1)) k).
pub(super) fn rubber(d: f32) -> f32 {
    let (c, k) = (0.55, 40.0);
    (1.0 - 1.0 / (d.max(0.0) * c / k + 1.0)) * k
}

/// A bounce let go `from` DIPs off where it rests at `at`, as it swings now: two small damped swings, gone in
/// `SPRING_SECS` (none with motion off). The explorer's edge and the info card's share it.
pub(super) fn bounce(from: f32, at: Instant) -> f32 {
    let t = at.elapsed().as_secs_f32();
    if !motion_on() || t >= SPRING_SECS {
        0.0
    } else {
        from * (-t / 0.15).exp() * (std::f32::consts::TAU * t / 0.34).cos()
    }
}

/// Motion is on (Windows' "Animation effects").
fn motion_on() -> bool {
    crate::motion::enabled()
}

/// The explorer's widest is a fixed size, not a share of the window, though never short of the
/// middle sticky line; a window too small for it gives what it has, leaving the photo `PREVIEW_DRAGGED_MIN`.
const BROWSE_MAX: f32 = 1600.0;
/// Dragging browse mode's edge leaves the photo at least this much.
const PREVIEW_DRAGGED_MIN: f32 = 200.0;
/// Browse mode's preview under the list: its lowest, and the least it leaves the list above it.
pub(super) const PREVIEW_BAND_MIN: f32 = 160.0;
const LIST_ABOVE_MIN: f32 = 180.0;
/// What a pane lower than the window keeps above its preview: its tab strip, buttons, crumbs and a row.
const PANE_LIST_MIN: f32 = 140.0;
/// The Inspector beside the list: its narrowest, and the least it leaves the list. Above the list, the rows' least.
const BAND_MIN_W: f32 = 260.0;
const LIST_BESIDE_MIN: f32 = 240.0;
const LIST_BELOW_MIN: f32 = 120.0;

/// The Inspector's band on `side` of its pane `room`, `size` deep, `open` (0-1) of it out. At the bottom it takes the
/// pane's whole width from its foot; on the other sides it starts under the pane's buttons, which stay across its top.
pub(super) fn band_at(side: InspectorSide, room: D2D_RECT_F, size: f32, open: f32) -> D2D_RECT_F {
    let under = (room.top + super::explorer_view::PANE_HEAD).min(room.bottom);
    let out = size * open;
    match side {
        InspectorSide::Auto | InspectorSide::Bottom => D2D_RECT_F { top: (room.bottom - out).round(), ..room },
        InspectorSide::Top => D2D_RECT_F { top: under, bottom: (under + out).round().min(room.bottom), ..room },
        InspectorSide::Left => D2D_RECT_F { top: under, right: (room.left + out).round().min(room.right), ..room },
        InspectorSide::Right => D2D_RECT_F { top: under, left: (room.right - out).round().max(room.left), ..room },
    }
}

/// The edge of the Inspector's band `b` that resizes it: where it takes the pointer, and the line it lights.
fn band_grip(side: InspectorSide, b: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
    if side.beside() {
        let x = if side == InspectorSide::Left { b.right } else { b.left };
        let h = (b.bottom - b.top).max(0.0);
        (rect(x - ui::GRIP / 2.0, b.top, ui::GRIP, h), rect(x - 1.0, b.top + 10.0, 2.0, (h - 20.0).max(0.0)))
    } else {
        let y = if side == InspectorSide::Top { b.bottom } else { b.top };
        let w = (b.right - b.left).max(0.0);
        (rect(b.left, y - ui::GRIP / 2.0, w, ui::GRIP), rect(b.left + 10.0, y - 1.0, (w - 20.0).max(0.0), 2.0))
    }
}
/// Changes on disk often come in bursts (a copy writes, renames, sets times): re-list once they settle.
pub(super) const REFRESH_MS: u32 = 150;
/// ...but a folder that never settles (a long download, a render writing into it) lists again this often meanwhile.
const REFRESH_MAX_MS: u32 = 1000;

/// How long the changes timer waits after a change, the first not listed yet having come at `since`: `quiet` ms for
/// the burst to settle, never past `max` ms from that first one.
pub(super) fn settle_wait(since: Instant, quiet: u32, max: u32) -> u32 {
    quiet.min(max.saturating_sub(since.elapsed().as_millis() as u32))
}

/// The same for the viewer's folder.
pub(super) fn folder_settle_wait(since: Instant) -> u32 {
    settle_wait(since, REFRESH_MS, REFRESH_MAX_MS)
}
/// Moving this far with a row pressed starts dragging it.
const DRAG_START: f32 = 5.0;

pub(super) struct Listed {
    pub serial: usize,
    pub place: Place,
    pub rows: Vec<Row>,
    /// A re-list of the same place (the folder changed on disk): keep the scroll.
    pub refresh: bool,
    /// What the rows were sorted by, which can have changed since.
    pub order: (crate::folder::Sort, Group),
    /// When the folder itself last changed, asked before it was read (a local one's first listing).
    pub stamp: Option<u64>,
    /// Column view: the column (by `Pane::id`) this is for, when it isn't the one with the keys.
    pub pane: Option<u64>,
    /// Why the folder couldn't be read (shown in the list's empty space).
    pub error: Option<String>,
    /// Only what's in a folder opened in the list (`place`), not the whole list (app/explorer_tree.rs).
    pub branch: bool,
    /// The folders open in the list when this was read (`explorer::norm` keys): what's in them is among the rows.
    pub open: HashSet<String>,
}

/// After this long still listing, the list says "Loading…" (sooner, quick folders flickered it).
pub(super) const TIMER_LOADING: usize = 18;
pub(super) const LOADING_MS: u32 = 300;

/// What a folder's subfolders were listed for.
pub(super) enum SubFor {
    /// A node of the sidebar's trees, by its key.
    Tree(String),
    /// The crumb popup's listing, by its serial and the folder.
    Popup(usize, PathBuf),
    /// Computers found on the network, by the search's generation; `done` when that way of looking finished.
    Network(u64, bool),
}

pub(super) struct Subfolders {
    pub of: SubFor,
    pub children: Vec<PathBuf>,
    /// The crumb popup's folder, in its view's order: each entry, whether it's a folder, its icon.
    pub popup: Vec<(PathBuf, bool, crate::shell_icons::Kind)>,
}

/// VEIL Transient's crumb popup: under a crumb, the folder's path in a box (selected, to type over), and its
/// folders and photos below. Typing a path lists the folder it names, what's typed after its last separator
/// filtering it; Up / Down move, Enter goes, Tab steps into the folder, Escape closes.
pub(super) struct CrumbPopup {
    pub field: TextField,
    /// The crumb it hangs from.
    pub anchor: D2D_RECT_F,
    /// The folder listed in `entries` (None: This PC, the drives), and the listing on its way.
    pub listed: Option<PathBuf>,
    pub serial: usize,
    /// Each entry and whether it's a folder, in the folder's view's order.
    pub entries: Vec<(PathBuf, bool)>,
    /// Each entry's icon, as the list shows it (None: the drives', by path).
    pub icons: Vec<Option<crate::shell_icons::Kind>>,
    /// The entries the typed text lets through.
    pub shown: Vec<usize>,
    pub cursor: Option<usize>,
    pub scroll: f32,
    pub max_scroll: f32,
    /// A wheel scroll under way (`motion::glide_by`, the one glide every list scrolls on).
    pub glide: Option<crate::motion::Glide>,
    /// The rows' area as last drawn, and the scrollbar held: where on the thumb the press was.
    pub list: D2D_RECT_F,
    pub thumb_drag: Option<f32>,
    /// The bottom edge held: where the pointer went down, how tall the rows' area was, and whether it's moved.
    pub edge_drag: Option<(f32, f32, bool)>,
    /// The most rows' area there's room for, as last drawn; and going back to the default height: since when, from what.
    pub fit: f32,
    pub grow: Option<(Instant, f32)>,
    /// When it opened: it fades in sliding down (`Gfx::push_drop`).
    pub opened: Instant,
    /// The crumb it's for (shown outlined while it's open).
    pub crumb: Option<usize>,
    /// The breadcrumbs themselves turned into the text box (a click on them), not the popup of a
    /// right-click: that popup shows under it, without its path box.
    pub inline: bool,
    /// Its text was changed, and when its list came up.
    pub edited: bool,
    pub list_at: Option<Instant>,
    /// Its folder is still being listed.
    pub pending: bool,
}

/// The breadcrumbs turning into the text box and back: 0 the crumbs, 1 the box. What the box last showed is kept, for the
/// way back.
pub(super) struct CrumbBox {
    pub k: crate::motion::Spring,
    pub text: Vec<u16>,
    /// Where its text starts, from the box's left; and whether it was all selected.
    pub dx: f32,
    pub selected: bool,
}

impl CrumbBox {
    fn new() -> CrumbBox {
        CrumbBox { k: crate::motion::Spring::at(0.0, CRUMB_SPRING), text: Vec::new(), dx: 0.0, selected: false }
    }
}

/// How quickly the crumbs glide (`motion::Spring`): slower than a tab, as each name is followed by eye.
const CRUMB_SPRING: f32 = 24.0;

impl CrumbPopup {
    fn new(edit: TextEdit, anchor: D2D_RECT_F) -> CrumbPopup {
        CrumbPopup {
            field: TextField::new(edit),
            anchor,
            listed: None,
            serial: 0,
            entries: Vec::new(),
            icons: Vec::new(),
            shown: Vec::new(),
            cursor: None,
            scroll: 0.0,
            max_scroll: 0.0,
            glide: None,
            list: D2D_RECT_F::default(),
            thumb_drag: None,
            edge_drag: None,
            fit: 0.0,
            grow: None,
            opened: Instant::now(),
            crumb: None,
            inline: false,
            edited: false,
            list_at: None,
            pending: false,
        }
    }

    /// Whether it shows: under the breadcrumbs' own box only once there's a folder listed (a flash of "\u{2026}" first
    /// otherwise), so not in the Recycle Bin and the like until something's typed.
    pub(super) fn lists(&self) -> bool {
        !self.inline || (self.serial > 0 && (!self.pending || self.list_at.is_some()))
    }

    /// The scrollbar's track (right of the rows) and its thumb's top and height; None while every row fits.
    pub(super) fn thumb(&self) -> Option<(D2D_RECT_F, f32, f32)> {
        if self.max_scroll <= 0.0 {
            return None;
        }
        let pad = super::explorer_view::POPUP_PAD;
        let track = D2D_RECT_F { left: self.list.right - super::explorer_view::POPUP_GUTTER, top: self.list.top + pad, bottom: self.list.bottom - pad, ..self.list };
        let view = track.bottom - track.top;
        let h = (view * view / (view + self.max_scroll)).max(24.0).min(view);
        Some((track, track.top + self.scroll / self.max_scroll * (view - h), h))
    }
}

/// A text box of the explorer's with the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum EField {
    Filter,
    Rename,
    Path,
}

/// Logs how long it lived (`trace::perf`), when dropped.
pub(super) struct PerfSpan(pub std::time::Instant, pub &'static str);

impl Drop for PerfSpan {
    fn drop(&mut self) {
        crate::trace::perf(format!("{}: {:.1} ms", self.1, self.0.elapsed().as_secs_f64() * 1e3));
    }
}

/// Rows being dragged with the mouse.
pub(super) struct RowDrag {
    pub start: (f32, f32),
    pub paths: Vec<PathBuf>,
    /// Past `DRAG_START`: it's a drag now, not a click.
    pub active: bool,
    /// The folder a release would drop into, and the rect of what stands for it (a row, a tab, a crumb).
    pub target: Option<PathBuf>,
    pub target_rect: Option<D2D_RECT_F>,
    /// When it became a drag: the card fades in from then.
    pub opened: Instant,
    /// Rows of an archive (app/archive.rs), not files: a drop extracts them.
    pub archive: Option<ArchiveSource>,
    /// Over an archive's card: the folder of it a drop adds the files to (`target` is the archive).
    pub into: Option<String>,
    /// Files dragged in from another app (`dropin.rs`), not rows.
    pub external: Option<External>,
    /// Rows dragged with the right button: the drop asks (Copy here, Move here, Create shortcuts here).
    pub right: bool,
    /// Folders over a section of the sidebar that a release would add them to (app/sidedrop.rs; `target` is None).
    pub side: Option<super::sidedrop::SideDrop>,
    /// Whether everything dragged is a folder, once looked up.
    pub folders: Option<bool>,
}

/// What a drop does: copy, move, make shortcuts (Alt, or Ctrl+Shift, as Explorer), or ask (a right-drag).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DropOp {
    Copy,
    Move,
    Link,
    Ask,
}

/// A right-drag's drop waiting on its menu: what, where, the virtual files' data if they aren't on disk, and
/// whether the source lets them move.
pub(super) struct PendingDrop {
    pub paths: Vec<PathBuf>,
    pub dest: PathBuf,
    pub virtual_files: Option<(crate::virtualdrop::Agile, Vec<crate::virtualdrop::Item>)>,
    pub can_move: bool,
}

/// A drag in from another app: its modifier keys (`MK_*`, as OLE reports them), the effects its source allows
/// (`DROPEFFECT_*`), and whether it's Looker's own drag out come back.
/// A search's progress (`search.rs`).
pub(super) struct SearchState {
    pub scanned: u64,
    pub done: bool,
    pub capped: bool,
    /// Who answered: Looker's index, or the walk.
    pub source: crate::search::Source,
}

/// Spring-loaded folders: a drag resting on a folder opens it; when the drag ends (dropped, cancelled,
/// out of the window) the explorer goes back to where it started.
pub(super) struct SpringLoad {
    /// The drop target the drag rests on, and since when.
    pub target: Option<PathBuf>,
    pub since: Instant,
    /// Where the explorer was before the first folder opened: its tab and place.
    pub home: Option<(usize, Option<Place>)>,
    /// The same for each other pane a folder opened in (by pane key).
    pub others: Vec<(u64, usize, Option<Place>)>,
}

/// How long a drag rests on a folder before it opens, and how often that's checked.
pub(super) const SPRING_MS: u128 = 750;
const MK_CONTROL_BIT: u32 = 0x8;
const MK_SHIFT_BIT: u32 = 0x4;
pub const TIMER_SPRING: usize = 19;

#[derive(Clone, Copy)]
pub(super) struct External {
    pub keys: u32,
    pub allowed: u32,
    pub mine: bool,
    /// Files that aren't on disk yet (`virtualdrop.rs`): `paths` are their top-level names; always a copy.
    pub virtual_files: bool,
}

/// What an archive row drag carries: the archive, its entries' paths, and the folder of it they're shown in (taken
/// off their paths when they're extracted).
#[derive(Clone)]
pub(super) struct ArchiveSource {
    pub archive: PathBuf,
    pub entries: Vec<String>,
    pub strip: String,
}

/// The key the sidebar's Network computers are kept under in `Explorer::children`.
pub(super) const NET_KEY: &str = "net:";

/// What a sidebar row leads to.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum SideTarget {
    Header(SideSection),
    Hint,
    Place(Place),
}

#[derive(Clone, Debug)]
pub(super) struct SideItem {
    pub depth: u8,
    pub glyph: u16,
    pub tint: Option<u32>,
    pub label: String,
    pub target: SideTarget,
    /// Its key in the trees (section and path), when it can open.
    pub node: Option<String>,
    pub expanded: bool,
}

/// What a lazy column knows about a file, as of its write time `stamp`.
#[derive(Clone, Debug, Default)]
pub(super) struct Meta {
    pub stamp: u64,
    pub dims: Option<(u32, u32)>,
    pub taken: Option<crate::metadata::ExifTime>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// A video's length (badges on its thumbnail).
    pub duration_us: Option<i64>,
    /// The other columns' text (camera settings, codecs, tags...), as `meta_fields` reads them.
    pub fields: Vec<(ColKind, String)>,
    /// A photo's words (title, keywords, rating...: `metadata::Exif::words`), for the filter's fields.
    pub words: Vec<(&'static str, String)>,
}

impl Meta {
    pub fn field(&self, c: ColKind) -> Option<&str> {
        self.fields.iter().find(|(k, _)| *k == c).map(|(_, v)| v.as_str())
    }
}

/// A number to sort a column's text by: "1/250 sec" as its fraction, else the first number in it ("f/2.8",
/// "48 kHz", "12.5 Mbit/s", "3/12").
pub(super) fn sort_number(c: ColKind, t: &str) -> Option<f64> {
    if c == ColKind::Exposure {
        if let Some(rest) = t.strip_prefix("1/") {
            let d: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return (d > 0.0).then(|| 1.0 / d);
        }
    }
    let start = t.find(|ch: char| ch.is_ascii_digit() || ch == '-' || ch == '+')?;
    let num: String = t[start..].chars().take_while(|ch| ch.is_ascii_digit() || *ch == '.' || *ch == '-' || *ch == '+').collect();
    num.parse().ok()
}

/// The text of the columns past the basics, from what the meta thread read.
fn photo_fields(x: &crate::metadata::Exif) -> Vec<(ColKind, String)> {
    let mut f = Vec::new();
    for (c, v) in [
        (ColKind::Make, &x.make),
        (ColKind::Aperture, &x.aperture),
        (ColKind::Exposure, &x.exposure),
        (ColKind::Iso, &x.iso),
        (ColKind::FocalLength, &x.focal),
        (ColKind::ExposureBias, &x.bias),
        (ColKind::Flash, &x.flash),
        (ColKind::Metering, &x.metering),
        (ColKind::WhiteBalance, &x.white_balance),
        (ColKind::Altitude, &x.altitude),
    ] {
        if let Some(v) = v {
            f.push((c, v.clone()));
        }
    }
    if let (Some(lat), Some(lon)) = (x.latitude, x.longitude) {
        f.push((ColKind::Gps, format!("{lat:.5}, {lon:.5}")));
    }
    f
}

/// The filter's words without those naming field `f` (None: any row field: size, date modified, kind), as typed.
fn without_field(text: &str, f: Option<SearchField>) -> Vec<String> {
    text.split_whitespace()
        .filter(|w| {
            let named = w.split_once(':').and_then(|(k, _)| explorer::search_field(&k.to_lowercase()));
            match (named, f) {
                (Some(g), Some(f)) => g != f,
                (Some(g), None) => !g.of_row(),
                (None, _) => true,
            }
        })
        .map(String::from)
        .collect()
}

/// A date cell's width in the date format as set: a wide sample date, 28 December 2026 22:58, with the cell's padding.
fn date_sample_w(g: &Gfx) -> f32 {
    let st = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 28, wHour: 22, wMinute: 58, wSecond: 58, ..Default::default() };
    g.measure_tabular(&wide(&super::format_column(&st)), &g.fonts.body) + 22.0
}

/// What a row has for a filter's field, lower-cased, from its lazy columns (None until they're read).
fn search_values(r: &Row, m: Option<&Meta>, f: SearchField) -> Option<Vec<String>> {
    use SearchField::*;
    if f == Ext {
        return Some(r.path.extension().map(|e| e.to_string_lossy().to_lowercase()).into_iter().collect());
    }
    let m = m?;
    let words = |l: &str| m.words.iter().filter(|(k, _)| *k == l).map(|(_, v)| v.to_lowercase()).collect::<Vec<_>>();
    let col = |c: ColKind| m.field(c).map(str::to_lowercase).into_iter().collect::<Vec<_>>();
    let low = |v: &Option<String>| v.as_deref().map(str::to_lowercase).into_iter().collect::<Vec<_>>();
    Some(match f {
        Title => words("Title"),
        Description => words("Description"),
        Keywords => words("Keywords").iter().flat_map(|v| crate::metawrite::split_keywords(v)).collect(),
        Rating => words("Rating"),
        Author => words("Author"),
        Copyright => words("Copyright"),
        Label => words("Label"),
        Camera => [low(&m.camera), col(ColKind::Make)].concat(),
        Lens => low(&m.lens),
        Iso => col(ColKind::Iso),
        Aperture => col(ColKind::Aperture),
        Exposure => col(ColKind::Exposure),
        Focal => col(ColKind::FocalLength),
        Taken => m.taken.map(|t| format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute)).into_iter().collect(),
        Artist => [col(ColKind::Artist), words("Author")].concat(),
        Album => col(ColKind::Album),
        Genre => col(ColKind::Genre),
        Ext | Size | Modified | Kind => unreachable!(),
    })
}

fn video_fields(i: &crate::imaging::video::Info) -> Vec<(ColKind, String)> {
    let mut f = Vec::new();
    for (label, v) in crate::imaging::video::facts(i) {
        let c = match label {
            "Codec" => ColKind::VideoCodec,
            "Frame rate" => ColKind::FrameRate,
            "Format" => ColKind::VideoFormat,
            "Colour" => ColKind::Colour,
            "Bit rate" => ColKind::BitRate,
            // "AAC, stereo, 48 kHz": the codec, its channels, its rate.
            "Audio" => {
                let mut parts = v.split(", ");
                for c in [ColKind::AudioCodec, ColKind::Channels, ColKind::SampleRate] {
                    if let Some(p) = parts.next() {
                        f.push((c, p.to_string()));
                    }
                }
                continue;
            }
            _ => continue,
        };
        f.push((c, v));
    }
    f
}

fn audio_fields(path: &std::path::Path) -> (Option<i64>, Vec<(ColKind, String)>) {
    let Ok((facts, tags)) = crate::decodehost::probe_audio(path) else { return (None, Vec::new()) };
    let duration_us = Some(facts.duration_us).filter(|&d| d > 0);
    let (a, t) = crate::imaging::audio::facts(&facts, &tags);
    let mut f = Vec::new();
    for (label, v) in a.into_iter().chain(t) {
        let c = match label {
            "Codec" => ColKind::AudioCodec,
            "Sample rate" => ColKind::SampleRate,
            "Channels" => ColKind::Channels,
            "Bit depth" => ColKind::BitDepth,
            "Bit rate" => ColKind::BitRate,
            "Title" => ColKind::Title,
            "Artist" => ColKind::Artist,
            "Album" => ColKind::Album,
            "Album artist" => ColKind::AlbumArtist,
            "Year" => ColKind::Year,
            "Genre" => ColKind::Genre,
            "Track" => ColKind::Track,
            "Composer" => ColKind::Composer,
            "BPM" => ColKind::Bpm,
            "Key" => ColKind::Key,
            _ => continue,
        };
        f.push((c, v));
    }
    (duration_us, f)
}

/// A tab that isn't in front: where it is and how it was left (the one in front lives in `Explorer` itself).
#[derive(Default)]
pub(super) struct TabState {
    pub id: u64,
    pub place: Option<Place>,
    pub history: History,
    pub cursor: Option<PathBuf>,
    pub anchor: Option<PathBuf>,
    pub selected: HashSet<String>,
    pub scroll: f32,
    pub filter: String,
    /// Column view's columns, as the tab left them.
    pub cols: super::explorer_columns::Columns,
    /// List or Columns: each tab its own.
    pub layout: explorer::Layout,
    /// The folders opened in its lists.
    pub open: HashSet<String>,
    /// Its rows as last listed, and of where: they show at once when it comes back, while it lists again
    /// (switching tabs left the list empty for a frame or more).
    pub rows: Option<(Place, Vec<Row>)>,
}

/// This PC's rows as last listed, for a new tab's first frame: reading them again takes a tenth of a second with network
/// drives about.
static PC_ROWS: std::sync::Mutex<Option<Vec<Row>>> = std::sync::Mutex::new(None);

fn keep_pc_rows(rows: &[Row]) {
    if let Ok(mut r) = PC_ROWS.lock() {
        *r = Some(rows.to_vec());
    }
}

/// How long a tab coming to the front for the first time waits for its list before it's drawn without.
const FIRST_LIST: std::time::Duration = std::time::Duration::from_millis(60);

/// A listing being waited for: the thread leaves it here, or posts it once nobody waits.
#[derive(Default)]
struct Handover {
    given_up: bool,
    /// A `Box<Listed>`, as it's posted.
    listed: Option<isize>,
}

/// Whose landing outline it is: the open sidebar's sections, its rows, or the icon strip's icons.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum SlotOf {
    Section,
    Row,
    Rail,
}

/// A sidebar section dragged by its heading, as VEIL Transient's: the heading follows the pointer, the others make
/// room, an outlined slot shows where it lands.
pub(super) struct SectionDrag {
    pub sec: SideSection,
    pub start_y: f32,
    pub y: f32,
    /// The pointer's offset from the heading's top when pressed.
    pub grab: f32,
    pub active: bool,
    /// Where it would land among the other sections (worked out as the sidebar draws).
    pub insert: usize,
}

/// A rectangle dragged over the list to select the rows it crosses, as VEIL Transient's and Windows' details view:
/// from where it was pressed (in the list's own coordinates, so it scrolls with it) to the
/// pointer; with Ctrl the rows it crosses join the selection there was.
pub(super) struct Marquee {
    /// The press, x in DIPs and y down the list's content (scroll included).
    pub start: (f32, f32),
    pub pointer: (f32, f32),
    pub active: bool,
    /// What was selected before (with Ctrl; empty without), by norm key.
    pub before: HashSet<String>,
    /// The rows (view indexes) it selected at the last move, so the next one only adds and takes away the
    /// difference (it normed every path in it and every one in `before` on each mouse move); None: not yet.
    pub rows: Option<Vec<usize>>,
}

/// A bookmark or a collection dragged up or down its section, as a section is by its heading:
/// the row (with its open tree) follows the pointer, the others ease aside round an outlined slot.
pub(super) struct EntryDrag {
    pub sec: SideSection,
    /// Its place among the section's entries when pressed.
    pub from: usize,
    pub start_y: f32,
    pub y: f32,
    /// The pointer's offset from the row's top when pressed.
    pub grab: f32,
    pub active: bool,
    /// Where it would land among the others (worked out as the sidebar draws).
    pub insert: usize,
}

/// A column header dragged along the headers (its cells come with it).
pub(super) struct HeaderDrag {
    pub idx: usize,
    pub start_x: f32,
    pub x: f32,
    /// Where in the header the pointer took hold of it.
    pub grab: f32,
    pub active: bool,
    /// Where it would land: before the other shown column at this position (worked out as it's drawn).
    pub insert: usize,
}

/// A column edge being dragged: which column's right edge (its place among the shown ones), where the
/// press was, and every shown column's index and width then.
pub(super) struct ColResize {
    pub pos: usize,
    pub x0: f32,
    pub widths: Vec<(usize, ColKind, f32)>,
    /// The squeeze at the press (`Explorer::col_scale`): `widths` are unsqueezed, the pointer's travel divided by it.
    pub scale: f32,
}

pub(super) struct Explorer {
    pub(super) place: Option<Place>,
    /// Listing a new place (not a re-list) since then: a slow one (a network share, a sleeping drive) says so.
    pub(super) loading: Option<Instant>,
    /// The rows are a tab's as it was left, until its list is in.
    pub(super) kept_rows: bool,
    /// Why the place showing couldn't be read.
    pub(super) error: Option<String>,
    pub(super) rows: Vec<Row>,
    /// The rows the filter lets through, as indices into `rows`. Hits and the cursor work in these.
    pub(super) view: Vec<usize>,
    /// Folders opened in the list by their arrow (`explorer::norm` keys): this tab's, kept as it goes from folder to
    /// folder. What's in them is in `rows` right after them (`Row::depth`; app/explorer_tree.rs).
    pub(super) open: HashSet<String>,
    /// How far in each row of `view` is drawn; empty while no folder is open.
    pub(super) depths: Vec<u8>,
    /// A folder of the list opening or closing.
    pub(super) fold: Option<super::explorer_tree::Fold>,
    pub(super) turn: Option<super::explorer_tree::Turn>,
    /// The same for the sidebar's trees, and the folder there opened but not read yet.
    pub(super) side_fold: Option<super::explorer_tree::SideFold>,
    pub(super) side_turn: Option<super::explorer_tree::Turn>,
    pub(super) side_opening: Option<String>,
    pub(super) serial: usize,
    pub(super) history: History,
    /// The open photo's folder the card last followed.
    photo_folder: Option<PathBuf>,
    /// The keyboard cursor, and where a Shift-range starts.
    pub(super) cursor: Option<PathBuf>,
    pub(super) anchor: Option<PathBuf>,
    /// The selection, by `explorer::norm` keys.
    pub(super) selected: HashSet<String>,
    /// After going up, the cursor lands on the folder we came from.
    pub(super) came_from: Option<PathBuf>,
    /// The search the results showing came from: folders read, finished, stopped at the cap.
    pub(super) search: Option<SearchState>,
    /// A phone's picture open in the viewer: its copy in the temporary folder, and the phone's item it came from.
    pub(super) device_open: Option<(PathBuf, PathBuf)>,
    /// A file to select once the folder showing is listed ("Show in folder" from another app).
    pub(super) reveal_next: Option<PathBuf>,
    /// The others to select with it (several files shown in their folder at once).
    pub(super) reveal_with: Vec<PathBuf>,
    /// Looker's window in the shell's list of folder windows (`shellwindow.rs`), while folders open in Looker: once
    /// per folder its panes show (every pane, not only the one with the keys: a "Show in folder" for the other
    /// pane's folder went unfound, relaunched it and hung its caller 20 s). Stays with the window's `Explorer`
    /// (not swapped with panes).
    pub(super) shell_windows: Vec<super::shellwindow::Registered>,
    /// Bring this view row into view on the next frame.
    pub(super) reveal: Option<usize>,
    pub(super) scroll: f32,
    pub(super) anim: Option<(f32, f32, Instant)>,
    pub(super) max_scroll: f32,
    pub(super) watcher: Option<Watcher>,
    /// The resize grip's drag.
    pub drag: Option<(f32, f32)>,
    /// The crumbs collapsed into "…" on the last frame.
    pub(super) hidden_crumbs: Vec<Place>,
    /// The last click went into the explorer: its keys (Ctrl+C, Del, F2…) act on the rows.
    pub focused: bool,
    pub(super) field: Option<EField>,
    pub(super) filter: TextField,
    /// The filter box's width while it was last open (`draw_nav`): shrinking into its magnifier eases from there,
    /// whatever made it shrink.
    pub(super) filter_open_w: f32,
    pub(super) rename: Option<(PathBuf, TextField)>,
    pub(super) path_edit: Option<CrumbPopup>,
    pub(super) crumb_box: CrumbBox,
    /// The press under way closed the popup of the chevron it's on: its click doesn't reopen it.
    pub(super) popup_toggled: Option<Hit>,
    /// The crumb popup just closed, fading out as menus do (`draw_crumb_popup`), and when it closed.
    pub(super) popup_closing: Option<(CrumbPopup, std::time::Instant)>,
    /// A folder just made: its rename opens once it's listed.
    pub(super) pending_rename: Option<PathBuf>,
    /// Where the cursor's row was in the list when it went (deleted, moved away): Up and Down go on from there.
    pub(super) gone_at: Option<usize>,
    /// How many times `view` was made (only ever goes up), and the status line's counts as they
    /// last were.
    pub(super) view_made: u64,
    pub(super) counted: std::cell::RefCell<Option<(super::explorer_view::CountedFor, super::explorer_view::Counts)>>,
    /// The day the rows were put in groups by date.
    pub(super) grouped_on: Option<(i32, u32, u32)>,
    pub row_drag: Option<RowDrag>,
    /// Rows cut to the clipboard (shown faded while it still holds them), and its sequence number then.
    pub(super) cut: Option<(HashSet<String>, u32)>,
    /// The icon strip's flyout: the section it shows (None: closed), and the one it last showed (drawn while it
    /// fades out).
    pub(super) rail_fly: Option<SideSection>,
    pub(super) fly_shown: Option<SideSection>,
    /// The sidebar's edge pulled past its narrowest or widest (live, + wider) and the bounce it springs back with.
    pub(super) side_stretch: f32,
    pub(super) springload: Option<SpringLoad>,
    pub(super) pending_drop: Option<PendingDrop>,
    pub(super) side_spring: Option<(f32, Instant)>,
    pub(super) side_scroll: f32,
    /// The sidebar's scroll easing (from, to, since), as the list's `anim`.
    pub(super) side_anim: Option<(f32, f32, Instant)>,
    pub(super) side_max: f32,
    /// The trees: listed children by node key, open nodes, and nodes being listed.
    pub(super) children: HashMap<String, Vec<PathBuf>>,
    pub(super) expanded: HashSet<String>,
    tree_pending: HashSet<String>,
    /// What the lazy columns show, read from the files themselves (size, EXIF), by norm key.
    pub(super) meta: HashMap<String, std::rc::Rc<Meta>>,
    meta_pending: HashSet<String>,
    meta_tx: Option<Sender<Vec<(PathBuf, u64)>>>,
    /// The filter names a field (`keyword:beach`): every file's details are read, not just those on screen.
    pub(super) search_fields: bool,
    /// Ask for every file's details at the next frame (the filter or the rows changed).
    pub(super) search_meta: bool,
    /// Files whose details the field filter is still waiting for.
    pub(super) search_unread: usize,
    /// Batches came in since the list was last sorted / filtered: done on `TIMER_RESORT`.
    resort_due: bool,
    filter_due: bool,
    /// A column header being dragged to a new place.
    pub(super) header_drag: Option<HeaderDrag>,
    pub(super) col_resize: Option<ColResize>,
    /// Where each column is drawn, eased while columns move (a drag, a menu's Shift or fit).
    pub(super) col_pos: HashMap<ColKind, Ease<2>>,
    pub(super) col_anim_until: Instant,
    /// The shown columns as last laid out, in order: index, kind, width.
    pub(super) col_shown: Vec<(usize, ColKind, f32)>,
    /// How far the columns are squeezed below their own widths to fit (1 = not at all), as last laid out.
    pub(super) col_scale: f32,
    /// The scrollbar being dragged: the pointer's offset from the thumb's top.
    pub(super) thumb_drag: Option<f32>,
    /// How the place showing is shown: its saved view, else the default (`Settings::default_view`).
    pub(super) look: explorer::View,
    /// A sidebar section being dragged by its heading, each section's eased top, and how long they ease
    /// after a drop.
    pub(super) section_drag: Option<SectionDrag>,
    /// The outline of where something dragged in the sidebar would land, and since when it has been let go of
    /// (`App::drop_slot`).
    pub(super) side_slot: Option<(SlotOf, D2D_RECT_F, Option<Instant>)>,
    pub(super) section_pos: HashMap<SideSection, Ease<1>>,
    /// The icon strip's icons' eased tops (dragged into another order as the sections are).
    pub(super) rail_pos: HashMap<SideSection, Ease<1>>,
    pub(super) section_anim_until: Instant,
    /// A bookmark or collection being dragged into another place, the entries' eased tops in their section (by
    /// key), and until when they ease after a drop.
    pub(super) side_row_drag: Option<EntryDrag>,
    /// The selection rectangle being dragged, and where the list was drawn last (its rect, row height and Name
    /// column's span), for it.
    pub(super) marquee: Option<Marquee>,
    pub(super) list_geom: Option<(D2D_RECT_F, f32, (f32, f32))>,
    /// The list's groups and their headings, in order (`listgroups.rs`; none when it isn't grouped), and what `view` was
    /// put in order for.
    pub(super) sections: Vec<crate::listgroups::Section>,
    pub(super) grouped: crate::listgroups::By,
    /// The groups collapsed (`group_key`: a place's, grouped one way).
    pub(super) shut_groups: HashSet<String>,
    /// The list's visible area as last drawn (above the floating bar): a drag over it drops into the folder showing,
    /// and it's what lights up then, as VEIL Transient's list does.
    pub(super) drop_area: Option<D2D_RECT_F>,
    /// The files' area as last drawn, and where the floating bars at its bottom right start (`tab_toast_at`).
    pub(super) toast_room: Option<(D2D_RECT_F, f32)>,
    /// A grid view's shape this frame (`explorer_grid.rs`); None in Details and the columns.
    pub(super) grid: Option<super::explorer_grid::Grid>,
    /// Where the sidebar ends this frame, while the explorer shows: the title bar's "Looker" sits in the sidebar's
    /// top corner and stops short of it.
    pub(super) title_right: Option<f32>,
    /// Where the list side starts (the sidebar's edge), as last drawn: browse mode's preview sits under the list,
    /// from here to the window's right.
    pub(super) side_edge: Option<f32>,
    /// The sidebar was last drawn folded to its icon strip: its empty space drags the window (WM_NCHITTEST).
    pub(super) rail_folded: bool,
    /// How far the sidebar is open, and its fly-out. Here and not in `App::fades`, which each pane has its own of: the
    /// pane clicked into still had the sidebar as it last was, and played it again.
    pub(super) side_open: Option<Ease<1>>,
    pub(super) fly_open: Option<Ease<1>>,
    /// A file just opened with Windows from its row, and when: its outline bursts out and fades
    /// (`App::draw_burst`).
    pub(super) launch: Option<(PathBuf, std::time::Instant)>,
    /// Where that row was drawn this frame (shape, corner radius), for `App::draw_burst_over`.
    pub(super) launch_shape: Option<(D2D_RECT_F, f32)>,
    /// The pane the Inspector's band is cut out of, as last laid out (app/panes.rs; None: the whole list side).
    pub(super) band_room: Option<D2D_RECT_F>,
    /// The side Auto has its Inspector on (`App::step_auto_sides`).
    pub(super) auto_side: InspectorSide,
    /// The Inspector's edge held (browse mode): the pointer then, along the way it resizes, and its share then.
    pub(super) preview_drag: Option<(f32, f32)>,
    /// The Inspector's size easing back to its default (its edge double-clicked).
    pub(super) preview_settle: Option<crate::motion::Settle>,
    /// Ctrl+wheel's change of view easing in (`explorer_grid.rs`): the view left drawn fading out under the new one.
    pub(super) zoom_fade: Option<super::explorer_grid::ZoomFade>,
    /// The row under the pointer when the view changed and where the pointer was: the new view scrolls to keep it
    /// there (taken by the next draw, as `reveal`).
    pub(super) zoom_anchor: Option<(usize, f32, f32)>,
    /// Wheel travel not yet a step (a touchpad's small deltas add up to a notch).
    pub(super) zoom_wheel: f32,
    /// The hovered row's cells whose text is cut off (their rect and full text), the cell the pointer was last over,
    /// and the tabs whose titles are cut off: for full-text tooltips.
    pub(super) cell_tips: Vec<(D2D_RECT_F, String)>,
    pub(super) tip_cell: Option<usize>,
    pub(super) row_pos: HashMap<String, Ease<1>>,
    pub(super) row_anim_until: Instant,
    /// How open each section is (1 open, 0 folded to its heading), eased.
    pub(super) section_open: HashMap<SideSection, Ease<1>>,
    /// How far the Storage drives' space bars are out (1 shown, 0 folded away with their rows' room), eased to
    /// `Settings::sidebar_drive_space`; None until the sidebar first draws (starts where the setting is).
    pub(super) drive_space: Option<Ease<1>>,
    /// The box over the folder a drag would drop into: eased from one target to the next, its opacity, and the
    /// card's height (taller once it says what a drop does).
    pub(super) drop_box: Option<Ease<4>>,
    pub(super) drop_shade: Ease<1>,
    pub(super) drop_card_h: Ease<1>,
    /// The tabs, left to right; the one at `active_tab` is a stub (its state is the fields above).
    pub(super) tabs: Vec<TabState>,
    pub(super) active_tab: usize,
    next_tab_id: u64,
    /// Tabs closed, newest last, for Ctrl+Shift+T (2026-12-15, as Chrome's): each entry is one closing, the
    /// tabs it took with where each stood, so "Close other tabs" comes back all at once.
    pub(super) closed_tabs: Vec<Vec<(usize, TabState)>>,
    tabs_loaded: bool,
    /// The tab strip's motion, drag and tooltips (tabstrip.rs).
    pub(super) strip: super::tabstrip::TabStrip,
    /// The sidebar's edge being dragged: where the press was, and its width then.
    pub(super) side_drag: Option<(f32, f32)>,
    /// The icon strip's flyout's edge held: where the press was and the width then; and its ease back to the
    /// default after a double-click.
    pub(super) fly_drag: Option<(f32, f32)>,
    pub(super) fly_settle: Option<crate::motion::Settle>,
    /// 0 the card, 1 browse mode, eased between.
    pub(super) browse: Ease<1>,
    /// 0 the preview beside the explorer, 1 the preview closed and the explorer across the whole window, eased.
    pub(super) full: Ease<1>,
    /// Browse mode was on when the explorer was closed: it opens in it again.
    pub(super) reopen_browse: bool,
    /// The edge pulled into its sticky zone (DIPs, + wider, - narrower), live while it's dragged; and the bounce
    /// it springs back with (from how far, since when).
    pub(super) stretch: f32,
    pub(super) spring: Option<(f32, Instant)>,
    /// Held on the sticky line until pulled `STICK` off it: browse mode's default (true), or the card's widest when
    /// the window has no room for that (false); and where the pointer was last (for when it crosses).
    pub(super) latched: Option<bool>,
    pub(super) last_side: f32,
    /// The card's width and the sidebar's easing back to their defaults (an edge double-clicked).
    pub(super) width_settle: Option<crate::motion::Settle>,
    pub(super) side_settle: Option<crate::motion::Settle>,
    pub(super) tags: crate::tags::Tags,
    /// The tags' version the listed collection was listed at.
    tags_listed: u64,
    /// The sidebar's Places (the user's folders, the drives), read once and again on F5.
    pub(super) places: Option<(Vec<(String, PathBuf, u16)>, Vec<Row>)>,
    /// Places' cloud folders (Dropbox, iCloud Drive, OneDrive, …), atop it as in Explorer; read with it.
    pub(super) cloud: Vec<explorer::CloudPlace>,
    /// The sidebar's Network: the drives mapped to shares (read with Places). Its computers, found off the UI
    /// thread, are `children[NET_KEY]`.
    pub(super) net_drives: Vec<Row>,
    /// The network search's generation (F5 starts another) and how many of its two ways are still looking.
    net_gen: u64,
    pub(super) net_searching: u8,
    /// Bumped by everything the sidebar shows that isn't a setting (a node opened, its subfolders come, places
    /// read again, a drive came, computers found): `sidebar_items` keeps its list while this and the settings it
    /// reads stay the same.
    pub(super) side_gen: u64,
    /// The tagged paths that are folders (`explorer::norm`), and the tags' version they were looked up for.
    tagged_folders: HashSet<String>,
    tagged_read: Option<u64>,
    side_cache: Option<(u64, std::rc::Rc<Vec<SideItem>>)>,
    /// Undo and redo for file operations (explorer_ops.rs).
    pub(super) undo: Vec<super::explorer_ops::Step>,
    pub(super) redo: Vec<super::explorer_ops::Step>,
    /// Counts every change to those two: a toast's Undo is for the step it was shown with.
    pub(super) undo_at: u64,
    /// Column view's columns (explorer_columns.rs); empty while the list shows.
    pub(super) cols: super::explorer_columns::Columns,
    /// Its folder changed on disk and is due to list again (`TIMER_EXPLORER`; per pane, app/panes.rs): when the first
    /// change not listed yet came.
    pub(super) change_due: Option<Instant>,
}

impl Explorer {
    /// Keeps tabs just closed for Ctrl+Shift+T, the last 25 closings.
    /// The other files shown in the folder with the one just selected are selected too.
    fn select_with(&mut self) {
        for p in std::mem::take(&mut self.reveal_with) {
            if self.index_of(&p).is_some() {
                self.selected.insert(explorer::norm(&p));
            }
        }
    }

    pub(super) fn remember_closed(&mut self, gone: Vec<(usize, TabState)>) {
        if gone.is_empty() {
            return;
        }
        self.closed_tabs.push(gone);
        if self.closed_tabs.len() > 25 {
            self.closed_tabs.remove(0);
        }
    }

    /// Closes the crumb popup (whichever way: a press elsewhere, Escape, going somewhere), fading out as the menus
    /// do (`App::draw_crumb_popup`). Whether it was open.
    pub(super) fn fade_path_edit(&mut self) -> bool {
        match self.path_edit.take() {
            Some(pp) => {
                self.popup_closing = Some((pp, std::time::Instant::now()));
                true
            }
            None => false,
        }
    }

    pub fn new() -> Explorer {
        Explorer {
            place: None,
            loading: None,
            kept_rows: false,
            error: None,
            rows: Vec::new(),
            view: Vec::new(),
            open: HashSet::new(),
            depths: Vec::new(),
            fold: None,
            turn: None,
            side_fold: None,
            side_turn: None,
            side_opening: None,
            serial: 0,
            history: History::default(),
            photo_folder: None,
            cursor: None,
            anchor: None,
            selected: HashSet::new(),
            came_from: None,
            search: None,
            device_open: None,
            reveal_next: None,
            reveal_with: Vec::new(),
            shell_windows: Vec::new(),
            reveal: None,
            scroll: 0.0,
            anim: None,
            max_scroll: 0.0,
            watcher: None,
            drag: None,
            hidden_crumbs: Vec::new(),
            focused: false,
            field: None,
            filter: TextField::new(TextEdit::new("")),
            filter_open_w: 0.0,
            rename: None,
            path_edit: None,
            crumb_box: CrumbBox::new(),
            popup_toggled: None,
            popup_closing: None,
            pending_rename: None,
            gone_at: None,
            grouped_on: None,
            view_made: 0,
            counted: Default::default(),
            row_drag: None,
            cut: None,
            rail_fly: None,
            fly_shown: None,
            side_stretch: 0.0,
            side_spring: None,
            springload: None,
            pending_drop: None,
            side_scroll: 0.0,
            side_anim: None,
            side_max: 0.0,
            children: HashMap::new(),
            expanded: HashSet::new(),
            tree_pending: HashSet::new(),
            meta: HashMap::new(),
            meta_pending: HashSet::new(),
            meta_tx: None,
            search_fields: false,
            search_meta: false,
            resort_due: false,
            filter_due: false,
            search_unread: 0,
            header_drag: None,
            col_resize: None,
            col_pos: HashMap::new(),
            col_anim_until: Instant::now(),
            col_shown: Vec::new(),
            col_scale: 1.0,
            thumb_drag: None,
            look: explorer::View::default(),
            section_drag: None,
            side_slot: None,
            section_pos: HashMap::new(),
            section_anim_until: Instant::now(),
            rail_pos: HashMap::new(),
            side_row_drag: None,
            marquee: None,
            list_geom: None,
            sections: Vec::new(),
            grouped: None,
            shut_groups: HashSet::new(),
            drop_area: None,
            toast_room: None,
            grid: None,
            title_right: None,
            side_edge: None,
            rail_folded: false,
            side_open: None,
            fly_open: None,
            launch: None,
            launch_shape: None,
            band_room: None,
            auto_side: InspectorSide::Bottom,
            preview_drag: None,
            preview_settle: None,
            zoom_fade: None,
            zoom_anchor: None,
            zoom_wheel: 0.0,
            cell_tips: Vec::new(),
            tip_cell: None,
            row_pos: HashMap::new(),
            row_anim_until: Instant::now(),
            section_open: HashMap::new(),
            drive_space: None,
            drop_box: None,
            drop_shade: Ease::at([0.0]),
            drop_card_h: Ease::at([30.0]),
            tabs: vec![TabState::default()],
            active_tab: 0,
            next_tab_id: 1,
            closed_tabs: Vec::new(),
            tabs_loaded: false,
            strip: Default::default(),
            side_drag: None,
            fly_drag: None,
            fly_settle: None,
            browse: Ease::at([0.0]).over(EDGE_SECS),
            full: Ease::at([0.0]).over(EDGE_SECS),
            reopen_browse: false,
            stretch: 0.0,
            spring: None,
            latched: None,
            last_side: 0.0,
            width_settle: None,
            side_settle: None,
            tags: crate::tags::Tags::load(),
            tags_listed: 0,
            places: None,
            cloud: Vec::new(),
            net_drives: Vec::new(),
            net_gen: 0,
            net_searching: 0,
            side_gen: 0,
            tagged_folders: HashSet::new(),
            tagged_read: None,
            side_cache: None,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_at: 0,
            cols: Default::default(),
            change_due: None,
        }
    }

    /// A second pane's own state (app/panes.rs): its serials count up from `key << 40`, so what arrives for it in
    /// the background is known as its; its tabs are given, not loaded from the settings.
    pub(super) fn new_pane(key: u64) -> Explorer {
        let mut e = Explorer::new();
        e.serial = (key << 40) as usize;
        e.tabs_loaded = true;
        e
    }

    /// Which pane this is (0: the first one made).
    pub(super) fn pane_key(&self) -> u64 {
        self.serial as u64 >> 40
    }

    pub(super) fn set_next_tab_id(&mut self, id: u64) {
        self.next_tab_id = id;
    }

    /// An id for a tab arriving from the other pane.
    pub(super) fn take_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    /// Its tabs as the settings keep them: places, the one in front, layouts.
    pub(super) fn tab_keys(&self) -> (Vec<String>, usize, Vec<explorer::Layout>) {
        let n = self.tabs.len();
        let place = |i: usize| if i == self.active_tab { self.place.clone() } else { self.tabs.get(i).and_then(|t| t.place.clone()) };
        let keys = (0..n).map(|i| place(i).map_or_else(|| "::pc".into(), |p| explorer::place_key(&p))).collect();
        let layouts = (0..n).map(|i| if i == self.active_tab { self.look.layout } else { self.tabs[i].layout }).collect();
        (keys, self.active_tab, layouts)
    }

    pub(super) fn scroll_now(&mut self) -> (f32, bool) {
        let Some((from, to, t0)) = self.anim else { return (self.scroll, false) };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS).min(1.0);
        if t >= 1.0 || !crate::motion::enabled() {
            self.anim = None;
            self.scroll = to;
            return (to, false);
        }
        (from + (to - from) * crate::motion::scroll_ease(t), true)
    }

    /// The sidebar's scroll this frame, and whether it's still easing.
    pub(super) fn side_scroll_now(&mut self) -> (f32, bool) {
        let Some((from, to, t0)) = self.side_anim else { return (self.side_scroll, false) };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / SCROLL_MS).min(1.0);
        if t >= 1.0 || !crate::motion::enabled() {
            self.side_anim = None;
            self.side_scroll = to;
            return (to, false);
        }
        (from + (to - from) * crate::motion::scroll_ease(t), true)
    }

    /// The view row of `path`.
    pub(super) fn index_of(&self, path: &Path) -> Option<usize> {
        self.view.iter().position(|&i| explorer::same_path(&self.rows[i].path, path))
    }

    /// The row at view index `vi`.
    pub(super) fn row(&self, vi: usize) -> Option<&Row> {
        self.view.get(vi).and_then(|&i| self.rows.get(i))
    }

    pub(super) fn is_selected(&self, path: &Path) -> bool {
        explorer::with_norm(path, |k| self.selected.contains(k))
    }

    pub(super) fn is_cut(&self, path: &Path) -> bool {
        self.cut.as_ref().is_some_and(|(set, seq)| !crate::clipboard::changed_since(*seq) && explorer::with_norm(path, |k| set.contains(k)))
    }

    /// What the file actions act on: the selection, else the cursor's row. A folder stands for the rows picked inside
    /// it (they go with it): one open in the list, or among a search's results.
    pub(super) fn targets(&self) -> Vec<PathBuf> {
        let all = self.all_targets();
        if all.windows(2).all(|w| w[0].parent() == w[1].parent()) { all } else { explorer::outermost(all) }
    }

    /// `targets` with the rows inside a picked folder too: what tags go on.
    pub(super) fn all_targets(&self) -> Vec<PathBuf> {
        let sel: Vec<PathBuf> = self.view.iter().map(|&i| &self.rows[i]).filter(|r| self.is_selected(&r.path)).map(|r| r.path.clone()).collect();
        if !sel.is_empty() {
            return sel;
        }
        self.cursor.iter().filter(|c| self.index_of(c).is_some()).cloned().collect()
    }

    /// A folder was renamed or moved: this pane's places in or under it follow (its tabs, columns, history and cursor).
    /// True when the place showing did.
    fn moved(&mut self, from: &Path, to: &Path) -> bool {
        let follow = |p: &mut Option<PathBuf>| {
            if let Some(n) = p.as_deref().filter(|p| !explorer::same_path(p, from)).and_then(|p| explorer::rebase(p, from, to)) {
                *p = Some(n);
            }
        };
        for t in &mut self.tabs {
            if let Some(p) = &mut t.place {
                p.moved(from, to);
            }
            for c in &mut t.cols.panes {
                c.place.moved(from, to);
            }
            t.history.moved(from, to);
            super::explorer_tree::rebase_open(&mut t.open, from, to);
        }
        super::explorer_tree::rebase_open(&mut self.open, from, to);
        self.history.moved(from, to);
        for c in &mut self.cols.panes {
            c.place.moved(from, to);
        }
        let here = self.place.as_mut().is_some_and(|p| p.moved(from, to));
        if here {
            if let Some(f) = self.photo_folder.as_deref().and_then(|f| explorer::rebase(f, from, to)) {
                self.photo_folder = Some(f);
            }
            follow(&mut self.cursor);
            follow(&mut self.anchor);
            self.selected = self.selected.drain().map(|k| explorer::rebase(Path::new(&k), from, to).map_or(k, |n| explorer::norm(&n))).collect();
            // Watched again where it is now, once it's listed.
            self.watcher = None;
        }
        here
    }

    /// Whether every one of `paths` is a file, from the listed rows (a path not listed is asked of the disk):
    /// the right-click menu and Share asked the disk for each, which could hang on a network drive.
    pub(super) fn all_files(&self, paths: &[PathBuf]) -> bool {
        !paths.is_empty() && self.files_among(paths).len() == paths.len()
    }

    /// The files among `paths` (folders left out), from the listed rows as `all_files`.
    pub(super) fn files_among(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let listed: std::collections::HashMap<&Path, bool> = self.view.iter().map(|&i| (self.rows[i].path.as_path(), self.rows[i].is_folder())).collect();
        paths.iter().filter(|p| !listed.get(p.as_path()).copied().unwrap_or_else(|| p.is_dir())).cloned().collect()
    }

    /// The filter's words changed (or the rows did): which rows show.
    pub(super) fn refilter(&mut self) {
        self.filter_view();
        // A field searched: every file's details are asked for (by the next frame), not just the rows on screen.
        self.search_meta = self.search_fields;
        self.max_scroll = 0.0;
        self.reveal = self.cursor.as_deref().and_then(|c| self.index_of(c));
    }

    /// The rows the filter lets through: every word in the name, or in the field it names (VEIL Transient's filter,
    /// with Looker's `field:value`). A file whose details aren't read yet doesn't match a field (yet).
    pub(super) fn filter_view(&mut self) {
        // (A selection rectangle being dragged goes by places in the list: it looks at them all again.)
        if let Some(m) = &mut self.marquee {
            m.rows = None;
        }
        let terms = explorer::filter_terms(&self.filter.edit.text());
        // Fields read from the files (not size, date modified or kind: the rows have those).
        self.search_fields = terms.iter().any(|t| matches!(t, Term::Field(f, _) if !f.of_row()));
        // Kinds are any of them (kind:video kind:picture: either), types too (type:mp4 type:png), every other word
        // all of them.
        let kinds: Vec<&str> = terms.iter().filter_map(|t| match t {
            Term::Field(SearchField::Kind, v) => Some(v.as_str()),
            _ => None,
        }).collect();
        let types: Vec<&str> = terms.iter().filter_map(|t| match t {
            Term::Field(SearchField::Ext, v) => Some(v.as_str()),
            _ => None,
        }).collect();
        let mut unread = 0;
        let mut view = Vec::new();
        for (i, r) in self.rows.iter().enumerate() {
            if !kinds.is_empty() && !kinds.iter().any(|k| explorer::row_matches(r, SearchField::Kind, k)) {
                continue;
            }
            if !types.is_empty() && !types.iter().any(|k| explorer::row_matches(r, SearchField::Ext, k)) {
                continue;
            }
            let mut meta: Option<Option<&Meta>> = None;
            let ok = terms.iter().all(|t| match t {
                Term::Name(w) => explorer::contains_folded(&r.name, w),
                Term::Field(SearchField::Kind | SearchField::Ext, _) => true,
                Term::Field(f, want) if f.of_row() => explorer::row_matches(r, *f, want),
                Term::Field(f, want) => {
                    if r.is_folder() {
                        return false;
                    }
                    let m = *meta.get_or_insert_with(|| explorer::with_norm(&r.path, |k| self.meta.get(k).map(|m| &**m)).filter(|m| m.stamp == r.stamp));
                    match search_values(r, m, *f) {
                        Some(values) => explorer::field_matches(*f, &values, want),
                        None => {
                            if !r.cloud {
                                unread += 1;
                            }
                            false
                        }
                    }
                }
            });
            if ok {
                view.push(i);
            }
        }
        self.depths = explorer::shown_depths(&self.rows, &view);
        self.view_made += 1;
        self.fold = None;
        self.view = view;
        self.arrange_groups();
        self.search_unread = unread;
    }

    pub fn resort(&mut self, sort: crate::folder::Sort, group: Group) {
        self.sort_only(sort, group);
        self.refilter();
    }

    /// `resort` of a list that's being looked at (more came in, or a value the sort goes by): it stays where it is
    /// scrolled to.
    pub fn resort_in_place(&mut self, sort: crate::folder::Sort, group: Group) {
        let (reveal, max) = (self.reveal.is_some(), self.max_scroll);
        self.resort(sort, group);
        self.max_scroll = max;
        if !reveal {
            self.reveal = None;
        }
    }

    /// Sorted, each open folder's rows among themselves: the column sort the toolbar's doesn't have goes over the
    /// toolbar's order (which breaks its ties), rows whose value isn't known (yet) last either way; folders stay
    /// grouped.
    pub(super) fn sort_only(&mut self, sort: crate::folder::Sort, group: Group) {
        let (xsort, meta) = (self.look.xsort, &self.meta);
        if xsort.is_some_and(|(c, _)| c == ColKind::Status) {
            crate::syncstatus::ask(self.rows.iter().filter(|r| r.shell.is_none() && crate::syncstatus::synced(&r.path)).map(|r| r.path.clone()));
        }
        explorer::sort_nested(&mut self.rows, &mut |rows| {
            explorer::sort_rows(rows, sort, group);
            if let Some((c, desc)) = xsort {
                sort_by_column(rows, c, desc, group, |r| explorer::with_norm(&r.path, |k| meta.get(k).map(|m| &**m)));
            }
        });
    }

    /// The folder the explorer is listing, if it's a folder (not This PC or a collection).
    pub(super) fn folder(&self) -> Option<PathBuf> {
        self.place.as_ref().and_then(|p| p.folder()).map(Path::to_path_buf)
    }
}

/// `rows` by column `c` over their present order (which breaks its ties): rows whose value isn't known (yet) go
/// last either way; folders stay grouped. The list's column sort and the crumb popup's.
pub(super) fn sort_by_column<'m>(rows: &mut Vec<Row>, c: ColKind, desc: bool, group: Group, meta: impl Fn(&Row) -> Option<&'m Meta>) {
    {
        let keys: Vec<SortKey> = rows.iter().map(|r| sort_key(r, c, meta(r))).collect();
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let folder_rank = |r: &Row| match (group, r.is_folder()) {
            (Group::FoldersFirst, true) | (Group::FilesFirst, false) => 0,
            (Group::Mixed, _) => 0,
            _ => 1,
        };
        crate::order::sort_by(&mut order, |&a, &b| {
            let (ra, rb) = (&rows[a], &rows[b]);
            folder_rank(ra).cmp(&folder_rank(rb)).then_with(|| {
                let (ka, kb) = (&keys[a], &keys[b]);
                match (ka, kb) {
                    (SortKey::None, SortKey::None) => std::cmp::Ordering::Equal,
                    (SortKey::None, _) => std::cmp::Ordering::Greater,
                    (_, SortKey::None) => std::cmp::Ordering::Less,
                    _ => {
                        let o = ka.cmp(kb);
                        if desc { o.reverse() } else { o }
                    }
                }
            })
        });
        let taken = std::mem::take(rows);
        let mut slots: Vec<Option<Row>> = taken.into_iter().map(Some).collect();
        *rows = order.into_iter().filter_map(|i| slots[i].take()).collect();
    }
}

impl App {
    pub(super) fn explorer_shown(&self) -> bool {
        // Clean view slides a Looker View window's card away.
        self.settings.explorer_visible && (self.panels_allowed() || self.home_explorer()) && !(self.view_only && self.clean_view)
    }

    /// The home page takes the explorer too, pushing its block aside; not in fullscreen.
    pub(super) fn home_explorer(&self) -> bool {
        self.viewer.current.is_none() && !self.slideshow.running && self.fullscreen.is_none()
    }

    /// The card's own width (not browsing): as its edge was dragged, else a quarter of the window.
    pub(super) fn card_width(&self) -> f32 {
        let w = self.settings.explorer_width.max(self.card_min());
        // A viewer window's card goes as wide as its widest (`card_max`), shrinking with the window.
        if self.view_only { w.min(self.card_max()) } else { w }
    }

    /// A viewer window's card's widest (much wider than the explorer window's, which stops at
    /// `INFO_MAX` and becomes browse mode past that): all the window but `PREVIEW_DRAGGED_MIN` for the photo.
    pub(super) fn card_max(&self) -> f32 {
        let (w, _) = self.size_dip();
        (w - PREVIEW_DRAGGED_MIN).max(EXPLORER_MIN)
    }

    /// The card's default width is also its narrowest: a fixed `EXPLORER_MIN` (450 since 2026-11-13) whatever the window's
    /// size (2026-11-12; it was a quarter of the window).
    pub(super) fn card_min(&self) -> f32 {
        EXPLORER_MIN
    }

    /// The explorer's widest, in browse mode: a fixed `BROWSE_MAX`, or as much as the window has while still leaving
    /// the photo `PREVIEW_DRAGGED_MIN`.
    pub(super) fn explorer_max(&self) -> f32 {
        let (w, _) = self.size_dip();
        BROWSE_MAX.max(self.browse_middle()).min(w - PREVIEW_DRAGGED_MIN).max(EXPLORER_MIN)
    }

    /// Browse mode's default width, the sticky line: always the middle of the window.
    fn browse_middle(&self) -> f32 {
        let (w, _) = self.size_dip();
        (w * 0.5).round()
    }

    /// The sticky line: the card's widest (a fixed 640), where browse mode begins.
    pub(super) fn sticky_line(&self) -> f32 {
        INFO_MAX.min(self.explorer_max())
    }

    /// The card's width now: its own, eased out to browse mode's while that's on, stretched or bouncing at the
    /// sticky change between them.
    pub(super) fn explorer_width(&self) -> f32 {
        let card = self.card_width();
        let k = self.explorer.browse.value(Instant::now())[0];
        let w = if k <= 0.0 { card } else { card + (self.browse_width() - card) * k };
        let w = w + self.explorer_stretch();
        // Double-clicked back to its default: it eases there.
        match self.explorer.width_settle {
            Some(s) if s.moving() => s.value(w),
            _ => w,
        }
    }

    /// The sidebar's width, easing back to its default after a double-click on its edge.
    pub(super) fn sidebar_w(&self) -> f32 {
        let w = self.settings.sidebar_width;
        match self.explorer.side_settle {
            Some(s) if s.moving() => s.value(w),
            _ => w,
        }
    }

    /// How far the edge is pulled or bouncing past where it rests: the live rubber band while it's dragged in the
    /// sticky zone, else the damped bounce after a snap or a let-go (two small swings, gone in under half a second).
    pub(super) fn explorer_stretch(&self) -> f32 {
        let e = &self.explorer;
        if e.stretch != 0.0 {
            return e.stretch;
        }
        e.spring.map_or(0.0, |(from, at)| bounce(from, at))
    }

    /// The bounce is still swinging.
    fn spring_moving(&self) -> bool {
        self.explorer.spring.is_some_and(|(_, at)| motion_on() && at.elapsed().as_secs_f32() < SPRING_SECS)
    }

    /// Browse mode's width: the middle of the window, or where its edge was dragged; never past
    /// its widest, never narrower than the card.
    fn browse_width(&self) -> f32 {
        let (w, _) = self.size_dip();
        let wide = if self.settings.browse_share > 0.0 { w * self.settings.browse_share } else { self.browse_middle() };
        wide.min(self.explorer_max()).max(self.card_width())
    }

    pub(super) fn browsing(&self) -> bool {
        self.explorer.browse.target()[0] > 0.5
    }

    /// True while browse mode eases in or out (the layout follows each frame).
    pub(super) fn browse_moving(&mut self) -> bool {
        let now = Instant::now();
        let springing = self.spring_moving();
        if !springing && self.explorer.spring.is_some() && self.explorer.stretch == 0.0 {
            self.explorer.spring = None; // settled: one last layout at rest
            return true;
        }
        let settling = self.explorer.width_settle.is_some_and(|s| s.moving()) | self.explorer.preview_settle.is_some_and(|s| s.moving());
        let landed = !self.explorer.width_settle.is_some_and(|s| s.moving()) && self.explorer.width_settle.take().is_some();
        let landed = landed | (!self.explorer.preview_settle.is_some_and(|s| s.moving()) && self.explorer.preview_settle.take().is_some());
        if !settling && landed {
            return true; // one last layout at its default
        }
        self.explorer.browse.moving(now) | self.explorer.browse.settle(now) | self.explorer.full.moving(now) | self.explorer.full.settle(now) | springing | settling
    }

    pub(super) fn left_inset(&self) -> f32 {
        // Under the list: the preview starts at the sidebar's edge (or the pane's, two side by side).
        if self.preview_below() {
            return self.band().left + MARGIN; // the card's margin off the sidebar, as off the card beside a photo
        }
        self.explorer_width() * self.slides.explorer.value()
    }

    /// A window's first frame shows the layout it ends at: browse mode, the preview open or closed, the explorer out,
    /// none of them sliding there (a new window showed its preview, then closed it at once).
    pub(super) fn settle_layout(&mut self) {
        if !self.view_only && self.settings.explorer_visible && !self.browsing() {
            self.explorer.browse.jump([1.0]);
            self.explorer.focused = true;
        }
        let b = self.explorer.browse.target();
        self.explorer.browse.jump(b);
        let f = self.explorer.full.target();
        self.explorer.full.jump(f);
        let shown = self.explorer_shown();
        self.slides.explorer.snap(shown);
        self.layout_changed();
    }

    /// Browse mode puts the preview under the list: the explorer is the whole window, and the
    /// preview slides up from the bottom of its list side (Space, the preview button, Alt+P), its top edge resizing it.
    /// Not in fullscreen, and not for the card beside a photo.
    pub(super) fn preview_below(&self) -> bool {
        self.chrome() && self.explorer_shown() && self.browsing()
    }

    /// The list side's left edge: as last drawn, else where the sidebar would put it.
    pub(super) fn side_edge(&self) -> f32 {
        self.explorer.side_edge.unwrap_or_else(|| {
            let side = if self.settings.sidebar_rail { super::explorer_view::RAIL_W } else { self.sidebar_w().clamp(super::explorer_view::SIDEBAR_MIN, super::explorer_view::SIDEBAR_MAX) };
            self.explorer_rect().left + side + 1.0
        })
    }

    /// The Inspector's band, as much of it as has slid out: on its side of the pane with the keys.
    pub(super) fn band(&self) -> D2D_RECT_F {
        band_at(self.inspector_side(), self.band_room(), self.band_size(), 1.0 - self.preview_gone())
    }

    /// Off the window's right, what the band leaves to the other pane (with a margin), while it's under the left one.
    pub(super) fn band_right_gap(&self) -> f32 {
        if !self.preview_below() {
            return 0.0;
        }
        let (w, _) = self.size_dip();
        let r = self.band().right;
        if r < w - 0.5 {
            w - r + MARGIN
        } else if r > w + 1.5 {
            // Its pane sliding in from the window's edge: the band runs on past it.
            w - r
        } else {
            0.0
        }
    }

    /// Which side of its list the Inspector is on, where Auto has it (`step_auto_sides`).
    pub(super) fn inspector_side(&self) -> InspectorSide {
        self.settings.inspector_side.or(self.explorer.auto_side)
    }

    /// The Inspector's panels, on the side it's on.
    fn panels_now(&self) -> settings::Panels {
        settings::Panels { side: self.inspector_side(), ..settings::Panels::of(&self.settings) }
    }

    /// Auto's side for each pane's Inspector, from the room its pane had last frame (while panes open or close, the one it
    /// will have): settled before anything of a frame
    /// is laid out, so the list and the Inspector always go by the same one.
    pub(super) fn step_auto_sides(&mut self) {
        if self.view_only {
            return;
        }
        let side = self.explorer.auto_side.auto_in(self.settled_room(self.explorer.pane_key()).unwrap_or(self.band_room()));
        let mut moved = side != self.explorer.auto_side && self.settings.inspector_side == InspectorSide::Auto;
        self.explorer.auto_side = side;
        let settled = self.tab_drop.settled.clone();
        for b in self.dual.iter_mut().flat_map(|d| d.bands.iter_mut()) {
            let Some(room) = settled.iter().find(|s| s.0 == b.col).map(|s| s.1).or(b.band_room) else { continue };
            let side = b.auto_side.auto_in(room);
            moved |= side != b.auto_side && b.panels.side == InspectorSide::Auto;
            b.auto_side = side;
        }
        if moved {
            self.explorer.preview_settle = None;
            self.explorer.preview_drag = None;
            self.layout_changed();
        }
    }

    /// A pane's room has changed so that Auto's side for it will: another frame is wanted.
    pub(super) fn auto_side_due(&self) -> bool {
        !self.view_only
            && (self.explorer.auto_side.auto_in(self.settled_room(self.explorer.pane_key()).unwrap_or(self.band_room())) != self.explorer.auto_side
                || self.dual.iter().flat_map(|d| d.bands.iter()).any(|b| self.settled_room(b.col).or(b.band_room).is_some_and(|r| b.auto_side.auto_in(r) != b.auto_side)))
    }

    /// The pane the Inspector's band is cut out of: each pane has its own; one pane, the whole
    /// list side.
    pub(super) fn band_room(&self) -> D2D_RECT_F {
        self.explorer.band_room.unwrap_or_else(|| {
            let (w, h) = self.size_dip();
            D2D_RECT_F { left: self.side_edge(), top: 0.0, right: w, bottom: h }
        })
    }

    /// How deep the Inspector is when it's all the way out: its height, or its width beside the list (its share of its
    /// pane, kept clear of both ends).
    pub(super) fn band_size(&self) -> f32 {
        let s = self.band_size_in(&self.panels_now(), self.band_room());
        match self.explorer.preview_settle {
            Some(t) if t.moving() => t.value(s).round(),
            _ => s,
        }
    }

    /// `band_size` for an Inspector with these panels in the pane `room`.
    pub(super) fn band_size_in(&self, p: &settings::Panels, room: D2D_RECT_F) -> f32 {
        let head = super::explorer_view::PANE_HEAD;
        if p.side.beside() {
            let w = (room.right - room.left).max(0.0);
            let max = (w - LIST_BESIDE_MIN).max(BAND_MIN_W);
            return (w * p.preview_w).clamp(BAND_MIN_W, max).min((w * 0.6).max(0.0)).round();
        }
        let share = p.preview_h;
        let h = (room.bottom - room.top).max(0.0);
        if p.side == InspectorSide::Top {
            let max = (h - head - LIST_BELOW_MIN).max(PREVIEW_BAND_MIN);
            return (h * share).clamp(PREVIEW_BAND_MIN, max).min((h - head).max(0.0)).round();
        }
        // A pane lower than the window keeps its strip, buttons and a row or so of list above its band; the whole
        // window's height, the title bar and `LIST_ABOVE_MIN`.
        let (_, wh) = self.size_dip();
        let keep = if h < wh - self.title_bar_h() - 1.0 { PANE_LIST_MIN } else { TITLE_H + LIST_ABOVE_MIN };
        let max = (h - keep).max(PREVIEW_BAND_MIN);
        // (A pane too low for the least band leaves its strip showing.)
        (h * share).clamp(PREVIEW_BAND_MIN, max).min((h - super::tabstrip::STRIP_H).max(0.0)).round()
    }

    /// The grip on its edge by the list, while it's open: where it takes the pointer, and its line.
    pub(super) fn preview_grip(&self) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
        if !self.preview_below() || self.preview_closed() {
            return None;
        }
        Some(band_grip(self.inspector_side(), self.band()))
    }

    /// The Inspector under the pointer's grip (`Hit::PreviewGrip`, or another pane's) resizes across, not up and down.
    pub(super) fn grip_across(&self, other: Option<u8>) -> bool {
        let Some(i) = other else { return self.inspector_side().beside() };
        let Some(d) = self.dual.as_ref() else { return false };
        (0..d.bands.len()).find(|&j| d.band_pane(j) == Some(i as usize)).is_some_and(|j| d.bands[j].side().beside())
    }

    /// The Inspector moves to another side of its pane's list, sliding in there (opening if it was closed).
    pub(super) fn set_inspector_side(&mut self, side: InspectorSide) {
        if self.view_only {
            return;
        }
        let (was, before) = (self.inspector_side(), self.settings.inspector_side);
        self.settings.inspector_side = side;
        // (Auto may leave it where it is: nothing slides.)
        let moved = self.inspector_side() != was;
        if moved {
            self.explorer.preview_settle = None;
            self.explorer.preview_drag = None;
        }
        if self.settings.preview_closed {
            self.toggle_preview(); // (saves)
            return;
        }
        if before != side {
            settings::save(&self.settings);
        }
        if moved {
            self.explorer.full.jump([1.0]);
            self.explorer.full.set([0.0], Instant::now());
            self.layout_changed();
            self.invalidate();
        }
    }

    /// The other columns' previews' top edges (open, beside this one's): their grips, lit on hover. True while one fades.
    pub(super) fn draw_other_preview_grip(&mut self, g: &Gfx) -> bool {
        let n = self.dual.as_ref().map_or(0, |d| d.bands.len());
        for j in 0..n {
            let open = self.dual.as_ref().is_some_and(|d| !d.bands[j].closed);
            let Some(band) = self.band_rect(j).filter(|_| open && self.edit.is_none()) else { continue };
            let Some(i) = self.dual.as_ref().and_then(|d| d.band_pane(j)) else { continue };
            let side = self.dual.as_ref().map_or(InspectorSide::Bottom, |d| d.bands[j].side());
            let (grip, line) = band_grip(side, band);
            let hit = Hit::OtherPreviewGrip(i as u8);
            self.hits.add(hit, grip);
            let k = self.fades.hover(hit, self.hover == Some(hit));
            ui::grip_line(g, line, k, false);
        }
        self.fades.moving
    }

    /// Another preview's top edge pressed: its pane takes the keys (its grip is this one's now) and the drag starts.
    pub(super) fn other_preview_grip_down(&mut self, i: u8, x: f32, y: f32) {
        self.focus_pane(i as usize);
        self.render();
        self.preview_grip_down(x, y);
        self.pressed = Some(Hit::PreviewGrip);
    }

    /// The Inspector's edge pressed: it follows the pointer until let go.
    pub(super) fn preview_grip_down(&mut self, x: f32, y: f32) {
        self.explorer.preview_settle = None;
        let side = self.inspector_side();
        // From the size showing, which the pane's room can hold under its share.
        let room = self.band_room();
        let whole = if side.beside() { room.right - room.left } else { room.bottom - room.top };
        self.explorer.preview_drag = Some((if side.beside() { x } else { y }, self.band_size() / whole.max(1.0)));
    }

    pub(super) fn preview_grip_move(&mut self, x: f32, y: f32) {
        let Some((from, share0)) = self.explorer.preview_drag else { return };
        let side = self.inspector_side();
        let room = self.band_room();
        let whole = if side.beside() { room.right - room.left } else { room.bottom - room.top };
        if whole <= 0.0 {
            return;
        }
        // Away from the side it's on makes it bigger.
        let by = if side.beside() { x } else { y } - from;
        let by = if matches!(side, InspectorSide::Bottom | InspectorSide::Right) { -by } else { by };
        let mut p = self.panels_now();
        let share = |p: &mut settings::Panels, v: f32| *(if side.beside() { &mut p.preview_w } else { &mut p.preview_h }) = v;
        share(&mut p, share0 + by / whole);
        // (Clamped as `band_size_in` clamps it, so the share can't run past where the band stops.)
        let size = self.band_size_in(&p, room);
        share(&mut p, (size / whole).clamp(0.1, 0.9));
        (self.settings.preview_h, self.settings.preview_w) = (p.preview_h, p.preview_w);
        self.layout_changed();
        self.invalidate();
    }

    pub(super) fn preview_grip_up(&mut self) {
        if self.explorer.preview_drag.take().is_some() {
            settings::save(&self.settings);
            self.invalidate();
        }
    }

    /// Double-clicked: back to its default share.
    pub(super) fn preview_grip_reset(&mut self) {
        // It eases from where it is to its default, as the cards' edges do.
        self.explorer.preview_drag = None;
        self.explorer.preview_settle = Some(crate::motion::Settle::over(self.band_size(), EDGE_SECS));
        if self.inspector_side().beside() {
            self.settings.preview_w = crate::settings::PREVIEW_W;
        } else {
            self.settings.preview_h = crate::settings::PREVIEW_H;
        }
        settings::save(&self.settings);
        self.layout_changed();
        self.invalidate();
    }

    /// Space in the explorer (browse mode): the preview opens on the row under the pointer, else the cursor's;
    /// open, it closes, unless the pointer is over another file, which it shows instead.
    pub(super) fn preview_space(&mut self) {
        let hovered = match self.hover {
            Some(Hit::ExplorerRow(vi) | Hit::RowArrow(vi) | Hit::RowSize(vi)) => Some(vi),
            _ => None,
        };
        let hovered_path = hovered.and_then(|vi| self.explorer.row(vi)).map(|r| r.path.clone());
        let showing = self.current_path().map(Path::to_path_buf);
        if !self.preview_closed() {
            match (hovered, hovered_path) {
                (Some(vi), Some(p)) if showing.as_deref().is_none_or(|s| !explorer::same_path(s, &p)) => self.explorer_pick(vi),
                _ => self.toggle_preview(),
            }
            return;
        }
        if let Some(vi) = hovered {
            // Picked while closed only selects: the cursor is then this row, which opening shows.
            self.explorer_pick(vi);
        }
        self.toggle_preview();
    }

    /// The title bar of its own over an explorer window's tabs (Settings > Appearance), as tall as Windows' buttons in
    /// it; 0 without one.
    pub(super) fn title_bar_h(&self) -> f32 {
        if self.settings.title_bar && !self.view_only && self.chrome() { TITLE_H } else { 0.0 }
    }

    /// Slid out to the left by however much of it is hidden.
    pub(super) fn explorer_rect(&self) -> D2D_RECT_F {
        let w = self.explorer_width();
        let dx = w * (1.0 - self.slides.explorer.value());
        // Part of the window's side (Looker is a file explorer first): no margin on the left or at
        // the bottom, only under the title bar and beside the photo. (Its left side used to move a third of a pull at
        // the sticky line; attached to the window's edge it stays.)
        // Up to the window's top too: its tabs are the title bar's row.
        // The preview under the list: the explorer is the whole window (the preview is cut out of its list side).
        if self.preview_below() {
            // (Not from `viewport`: that's the band, which is laid out from this until the first frame is drawn.)
            let (ww, wh) = self.size_dip();
            return D2D_RECT_F { left: -dx, top: 0.0, right: ww, bottom: wh };
        }
        let v = self.viewport();
        let mut right = v.left + w - MARGIN - dx;
        // The preview closing: the explorer slides over it to the window's right edge.
        let k = self.preview_gone();
        if k > 0.0 {
            let (ww, _) = self.size_dip();
            right += (ww - right) * k;
        }
        // A Looker View window has a title bar row of its own across the window, and the toolbar
        // under it across the window too, as the Store's Looker: the card starts a margin under the toolbar.
        let top = if self.view_only && self.chrome() { self.cards_top() + MARGIN } else { 0.0 };
        // And floats there as the info card does (2026-11-17, as the Store's Looker): a margin all round.
        if self.view_only {
            return D2D_RECT_F { left: v.left + MARGIN - dx, top, right, bottom: self.cards_bottom() };
        }
        D2D_RECT_F { left: v.left - dx, top, right, bottom: v.bottom }
    }

    /// How far the preview has gone: 0 beside the explorer, 1 closed (the explorer is the whole window).
    pub(super) fn preview_gone(&self) -> f32 {
        if !self.explorer_shown() {
            return 0.0;
        }
        self.explorer.full.value(Instant::now())[0]
    }

    /// The preview is closed or closing.
    pub(super) fn preview_closed(&self) -> bool {
        self.explorer.full.target()[0] > 0.5
    }

    /// Fully closed: nothing of it is drawn (or hit).
    pub(super) fn preview_hidden(&self) -> bool {
        self.preview_closed() && self.preview_gone() >= 1.0
    }

    /// The preview follows the setting while browsing with the explorer out; the card (not browsing) always has it.
    pub(super) fn sync_preview(&mut self) {
        let to = (self.settings.preview_closed && self.browsing() && self.settings.explorer_visible) as u8 as f32;
        if self.explorer.full.target()[0] == to {
            return;
        }
        self.explorer.full.set([to], Instant::now());
        if to > 0.5 {
            // Nothing plays unseen; the keys are the explorer's.
            if let Some(p) = self.player().filter(|p| p.playing()) {
                p.set_playing(false);
            }
            self.explorer.focused = true;
            self.hide_tooltip();
        }
        self.invalidate();
    }

    /// Closes the preview (the explorer takes the whole window, in browse mode) or opens it again, showing the row
    /// with the cursor.
    pub(super) fn toggle_preview(&mut self) {
        // A Looker View window is all preview: nothing to close it to.
        if self.view_only {
            return;
        }
        let close = !self.preview_closed();
        self.settings.preview_closed = close;
        settings::save(&self.settings);
        if close {
            self.enter_browse();
        } else {
            self.drop_given_turn();
        }
        self.sync_preview();
        if !close {
            self.preview_cursor();
        }
    }

    /// Opening a file brings the preview back.
    pub(super) fn reopen_preview(&mut self) {
        if self.settings.preview_closed {
            self.settings.preview_closed = false;
            settings::save(&self.settings);
            self.sync_preview();
        }
    }

    /// The preview opened again: the cursor's row in it (rows picked while it was closed only selected).
    fn preview_cursor(&mut self) {
        let Some(r) = self.explorer.cursor.clone().and_then(|c| self.explorer.index_of(&c)).and_then(|vi| self.explorer.row(vi).cloned()) else { return };
        if r.is_device() {
            return;
        }
        match r.kind {
            Kind::Image => self.open_file(r.path),
            Kind::Other | Kind::Folder => self.show_placeholder(r.path),
            Kind::Drive => {}
        }
        self.invalidate();
    }

    pub(super) fn toggle_explorer(&mut self) {
        // An explorer window is the explorer: it never hides (only a Looker View window's card does).
        if !self.view_only && self.settings.explorer_visible {
            return;
        }
        if self.viewer.current.is_none() && !self.home_explorer() {
            return;
        }
        // With nothing open the explorer is all there is (no home page since 3.0.18.0): it stays.
        if self.viewer.current.is_none() && self.settings.explorer_visible && !self.view_only {
            return;
        }
        if self.view_only && self.clean_toggle(self.settings.explorer_visible) {
            return;
        }
        self.settings.explorer_visible = !self.settings.explorer_visible;
        settings::save(&self.settings);
        if !self.settings.explorer_visible {
            self.explorer.watcher = None;
            self.explorer.focused = false;
            self.explorer_blur_field();
            // Opened again, it comes back as it was: browse mode (at its width) or the card.
            self.explorer.reopen_browse = self.browsing();
            self.explorer.browse.jump([0.0]);
        } else {
            if std::mem::take(&mut self.explorer.reopen_browse) {
                self.explorer.browse.jump([1.0]);
                self.explorer.focused = true;
            }
            // Where it was left, scrolled as it was (it used to go back to the photo's folder, losing the place):
            // it follows the photo only if the photo has moved to another folder since.
            let before = self.explorer.place.clone();
            self.explorer_follow();
            // With no photo to follow: where it was last.
            if self.explorer.place.is_none() {
                let start = self.start_place();
                self.explorer_go(start, true);
            }
            let stayed = match (&before, &self.explorer.place) {
                (Some(a), Some(b)) => a.same(b),
                _ => false,
            };
            if stayed {
                self.relist(); // what changed while it was shut, and the watcher again
            }
        }
        self.sync_preview();
        self.slide_panels();
    }

    /// Browse mode: the explorer across the window, the file as a preview under its list. An explorer window is
    /// always in it and a Looker View window never is ("two different things"; Esc, Ctrl+B,
    /// Ctrl+E, the card's edge, Edit and Open in the viewer used to take an explorer window out of it, into the
    /// viewer's layout). So this only ever turns it on, in an explorer window.
    pub(super) fn enter_browse(&mut self) {
        if self.view_only || self.browsing() {
            return;
        }
        // Always the card's width plus the sidebar's, not where its edge was last dragged.
        self.settings.browse_share = 0.0;
        if !self.settings.explorer_visible {
            self.toggle_explorer();
        }
        self.explorer.browse.set([1.0], Instant::now());
        self.explorer.focused = true;
        self.sync_preview();
        self.layout_changed();
        self.update_restart();
    }

    /// What Windows starts again after a crash or a hang (`RegisterApplicationRestart`, once Looker has run a
    /// minute): browse mode with the tabs as saved (`--explorer`), else the file showing. Explorer users lose
    /// little, as tabs are saved on every navigation. Only the installed package: a dev or test run that
    /// crashed must not come back (in front of a game).
    pub(super) fn update_restart(&mut self) {
        use windows::Win32::System::Recovery::{RESTART_NO_PATCH, RESTART_NO_REBOOT, RegisterApplicationRestart};
        if !crate::store::packaged() || std::env::var_os("LOOKER_NEW_INSTANCE").is_some() || crate::store::installing() {
            return;
        }
        let args = self.restart_args();
        let Ok(mut last) = crate::store::RESTART.lock() else { return };
        if last.as_deref() == Some(args.as_str()) {
            return;
        }
        let wide: Vec<u16> = args.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = RegisterApplicationRestart(windows::core::PCWSTR(wide.as_ptr()), RESTART_NO_PATCH | RESTART_NO_REBOOT);
        }
        *last = Some(args);
    }

    /// What Looker starts again with: browse mode, else the file showing.
    pub(super) fn restart_args(&self) -> String {
        if self.browsing() { "--explorer".to_string() } else { self.current_path().map(|p| format!("\"{}\"", p.display())).unwrap_or_default() }
    }

    /// Opened as the file manager (`folderhandler.rs`: a folder or drive opened in Windows, or Win+E, with "Open
    /// folders in Looker" on): browse mode, at the folder in a tab of its own (the tab already there brought to the
    /// front). Win+E is a new tab at This PC while Looker runs; launching Looker, the tabs as they were left.
    pub(super) fn open_as_explorer(&mut self, folder: Option<PathBuf>, running: bool) {
        if self.dialog.is_some() {
            self.dialog_choose(super::actions::Choice::Cancel);
        }
        self.make_way();
        // Read first: restoring a second pane saves the tabs, the first's place still unset.
        let start = self.start_place();
        if !self.settings.explorer_visible {
            self.toggle_explorer();
        }
        self.load_tabs();
        match folder {
            Some(f) => {
                // The tab that has it, in whichever pane (the one "Show in folder" would pick), else a new one here.
                if self.bring_folder_forward(&f) {
                    if self.explorer.place.is_none() {
                        self.explorer_go(Place::Folder(f), true);
                    }
                } else {
                    self.new_tab(Some(Place::Folder(f)));
                }
            }
            None if running => self.new_tab(Some(self.opening_place())),
            None => {}
        }
        if self.explorer.place.is_none() {
            self.explorer_go(start, true);
        }
        self.enter_browse();
        self.explorer.focused = true;
        self.update_restart();
        self.invalidate();
    }

    /// Where the explorer opens with nothing to follow (Looker opens to the folder last viewed):
    /// the front tab as saved (with Reopen your tabs on), else `opening_place`.
    pub(super) fn start_place(&self) -> Place {
        self.settings
            .tabs
            .get(self.settings.tab_active)
            .filter(|_| self.settings.restore_tabs)
            .and_then(|k| explorer::place_from_key(k))
            .unwrap_or_else(|| self.opening_place())
    }

    /// Settings > General's "New windows and tabs open to": the folder last listed, This PC, or the
    /// folder chosen (This PC when it's gone).
    pub(super) fn opening_place(&self) -> Place {
        match self.settings.start_at {
            settings::StartAt::ThisPc => Place::Computer,
            settings::StartAt::Folder => self.settings.start_folder.clone().filter(|f| crate::reach::is_dir(f) != Some(false)).map(Place::Folder).unwrap_or(Place::Computer),
            settings::StartAt::Last => self.settings.visited.first().cloned().map(Place::Folder).unwrap_or(Place::Computer),
        }
    }


    /// After every navigation: moving into another folder lists it; within one folder the listing stays where
    /// the user took it, and the photo's row is highlighted (and scrolled to) when it is listed.
    pub(super) fn explorer_follow(&mut self) {
        if !self.explorer_shown() {
            return;
        }
        let Some(file) = self.current_path().map(Path::to_path_buf) else { return };
        let Some(folder) = file.parent().map(Path::to_path_buf) else { return };
        let moved = self.explorer.photo_folder.as_deref().is_none_or(|f| !explorer::same_path(f, &folder));
        if moved {
            self.explorer.photo_folder = Some(folder.clone());
            let here = Place::Folder(folder);
            // A collection being browsed isn't left for the photo's folder.
            let in_collection = matches!(self.explorer.place, Some(Place::Collection(_)));
            // Nor is a list the photo is in: a folder open in it, a search, a list with subfolders, the Recycle Bin, a
            // phone (whose photo is a copy).
            let listed = self.explorer.rows.iter().any(|r| explorer::same_path(&r.path, &file))
                || self.explorer.device_open.as_ref().is_some_and(|(copy, _)| explorer::same_path(copy, &file)) && matches!(self.explorer.place, Some(Place::Shell(_)));
            if !in_collection && !listed && self.explorer.place.as_ref().is_none_or(|p| !p.same(&here)) {
                self.explorer_go(here, true);
                return;
            }
        }
        if let Some(i) = self.explorer.index_of(&file) {
            let e = &mut self.explorer;
            if !e.is_selected(&file) {
                e.selected.clear();
                e.selected.insert(explorer::norm(&file));
            }
            e.cursor = Some(file.clone());
            e.anchor = Some(file);
            e.reveal = Some(i);
        }
        self.invalidate();
    }

    /// Lists a place (a new one goes into the history unless Back/Forward are walking it).
    pub(super) fn explorer_go(&mut self, place: Place, record: bool) {
        self.explorer_go_with(place, record, false);
    }

    /// `at_once`: a tab just opened, whose first frame already has its files (it was drawn empty for a frame or two):
    /// those of another tab at the same place, else the folder read there and then if it's quick.
    fn explorer_go_with(&mut self, place: Place, record: bool, at_once: bool) {
        self.load_tabs();
        // Column view: a column showing it, or one above it, takes the keys.
        if self.columns_go(&place, record) {
            return;
        }
        let e = &mut self.explorer;
        // Going up: the cursor will land on the folder we came out of.
        e.came_from = match (&e.place, &place) {
            (Some(Place::Folder(cur)), Place::Folder(to)) => cur.ancestors().skip(1).any(|a| explorer::same_path(a, to)).then(|| cur.clone()),
            (Some(Place::Folder(cur)), Place::Computer) => cur.ancestors().last().map(Path::to_path_buf),
            _ => None,
        };
        if record {
            e.history.record(&place);
        }
        e.watcher = None;
        e.rows.clear();
        e.view.clear();
        e.sections.clear();
        e.fold = None;
        e.pending_rename = None;
        e.gone_at = None;
        e.selected.clear();
        e.scroll = 0.0;
        e.anim = None;
        e.rename = None;
        e.fade_path_edit();
        if e.field != Some(EField::Filter) {
            e.field = None;
        }
        // A new folder starts unfiltered (VEIL Transient clears the filter on opening a folder).
        e.filter.edit.clear();
        e.place = Some(place.clone());
        if let Place::Folder(f) = &place {
            if self.settings.push_visited(f) {
                settings::save(&self.settings);
            }
        }
        let v = self.view_for(&place);
        self.adopt_view(v);
        self.columns_reset(false);
        let pc = (at_once && matches!(place, Place::Computer)).then(|| PC_ROWS.lock().ok().and_then(|r| r.clone())).flatten();
        let lent = at_once.then(|| self.explorer.tabs.iter().filter_map(|t| t.rows.as_ref()).find(|(p, _)| p.same(&place)).map(|(_, r)| r.clone())).flatten();
        if let Some(rows) = lent.or(pc).filter(|_| self.explorer.look.layout != explorer::Layout::Columns) {
            let (sort, group) = (self.explorer.look.sort, self.explorer.look.group);
            let e = &mut self.explorer;
            e.loading = None;
            e.error = None;
            e.rows = rows.into_iter().filter(|r| r.depth == 0).collect();
            e.resort(sort, group);
            e.filter_view();
            e.cols.active_listed = true;
            e.kept_rows = true;
            self.explorer_list(place, true);
        } else if at_once {
            self.list_waiting(place, false, FIRST_LIST);
        } else {
            self.explorer_list(place, false);
        }
        self.save_tabs();
        self.invalidate();
    }

    pub(super) fn explorer_list(&mut self, place: Place, refresh: bool) {
        self.start_list(place, refresh, None);
    }

    /// Lists `place` (again: a refresh), waiting up to `wait` for it: most folders are read well inside a frame or two.
    fn list_waiting(&mut self, place: Place, refresh: bool, wait: std::time::Duration) {
        if wait.is_zero() {
            return self.explorer_list(place, refresh);
        }
        let hand = Arc::new((std::sync::Mutex::new(Handover::default()), std::sync::Condvar::new()));
        self.start_list(place, refresh, Some(hand.clone()));
        let held = hand.0.lock().unwrap_or_else(|e| e.into_inner());
        let (mut held, _) = hand.1.wait_timeout_while(held, wait, |h| h.listed.is_none()).unwrap_or_else(|e| e.into_inner());
        held.given_up = true;
        let listed = held.listed.take();
        drop(held);
        match listed {
            Some(ptr) => self.on_explorer_listed(*unsafe { Box::from_raw(ptr as *mut Listed) }),
            None => {
                // It says it's loading, not that the folder is empty.
                self.explorer.loading = Some(Instant::now());
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_LOADING, LOADING_MS, None);
                }
            }
        }
    }

    fn start_list(&mut self, place: Place, refresh: bool, hand: Option<Arc<(std::sync::Mutex<Handover>, std::sync::Condvar)>>) {
        // This pane's search still walking for the results being left (or refreshed) stops; another pane's goes on.
        crate::search::stop_pane(self.hwnd, self.explorer.pane_key());
        if !refresh {
            self.explorer.loading = Some(Instant::now());
            self.explorer.error = None;
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_LOADING, LOADING_MS, None);
            }
        }
        self.explorer.serial += 1;
        let serial = self.explorer.serial;
        let sort = self.explorer.look.sort;
        let group = self.explorer.look.group;
        let deep = self.explorer.look.subfolders && self.explorer.look.layout != explorer::Layout::Columns && matches!(place, Place::Folder(_));
        let tagged = match &place {
            Place::Collection(c) => self.explorer.tags.in_collection(*c),
            _ => Vec::new(),
        };
        self.explorer.tags_listed = self.explorer.tags.version();
        let open = if self.explorer.tree_on() && matches!(place, Place::Folder(_)) { self.explorer.open.clone() } else { HashSet::new() };
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("explorer".into())
            .spawn(move || {
                // (A folder on the network isn't compared: that could be waited for.)
                let stamp = match &place {
                    Place::Folder(f) if !refresh && !deep && !explorer::on_network(f) => folder_stamp(f),
                    _ => None,
                };
                let (rows, error) = explorer::list_checked(&place, sort, group, &tagged, deep);
                if matches!(place, Place::Computer) {
                    keep_pc_rows(&rows);
                }
                let rows = explorer::with_open(rows, &open, sort, group);
                let ptr = Box::into_raw(Box::new(Listed { serial, place, rows, refresh, order: (sort, group), stamp, pane: None, error, branch: false, open }));
                if let Some(hand) = hand {
                    let mut h = hand.0.lock().unwrap_or_else(|e| e.into_inner());
                    if !h.given_up {
                        h.listed = Some(ptr as isize);
                        hand.1.notify_one();
                        return;
                    }
                }
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_EXPLORER_LISTED, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    pub(super) fn on_explorer_listed(&mut self, l: Listed) {
        let _t = crate::trace::perf_on().then(|| PerfSpan(std::time::Instant::now(), "on_explorer_listed"));
        if let Some(id) = l.pane {
            self.on_column_listed(id, l.rows, l.error, l.order);
            return;
        }
        if l.branch {
            self.on_branch_listed(l);
            return;
        }
        if l.serial != self.explorer.serial {
            return; // superseded
        }
        self.explorer.cols.active_listed = true;
        self.explorer.loading = None;
        let kept = std::mem::take(&mut self.explorer.kept_rows);
        // Only some of it could be read, or shown: said once (with no rows the list itself says why).
        if let Some(why) = l.error.as_ref().filter(|w| !l.rows.is_empty() && self.explorer.error.as_ref() != Some(*w)) {
            self.show_tab_toast(why.clone(), false);
        }
        self.explorer.error = l.error.clone();
        // The covering file was renamed or deleted: the photo underneath comes back.
        if self.placeholder.as_ref().is_some_and(|p| !p.device && crate::reach::exists(&p.path) == Some(false)) {
            self.placeholder = None;
            self.current_changed();
        }
        let mut rows = l.rows;
        crate::mediahost::want_for(rows.iter().filter(|r| r.kind == Kind::Image).map(|r| r.path.as_path()));
        let sized = self.fill_folder_sizes(&mut rows);
        if !self.explorer.look.other_files {
            rows.retain(|r| r.kind != Kind::Other);
        }
        let e = &mut self.explorer;
        // A re-list stays where it's scrolled to, unless a row was about to be brought into view.
        let (revealing, max_scroll) = (e.reveal.is_some(), e.max_scroll);
        let cursor_at = e.cursor.as_deref().and_then(|c| e.index_of(c));
        // The old rows are freed on a thread of their own (100,000 of them took milliseconds).
        let old = std::mem::replace(&mut e.rows, rows);
        if old.len() > 2000 {
            let _ = std::thread::Builder::new().name("drop-rows".into()).spawn(move || drop(old));
        }
        // Folders closed while it was being read.
        e.drop_closed();
        // Selected rows that went (deleted, moved away) drop out of the selection.
        if !e.selected.is_empty() {
            let mut present = HashSet::with_capacity(e.selected.len());
            for r in &e.rows {
                explorer::with_norm(&r.path, |k| {
                    if let Some(k) = e.selected.get(k) {
                        present.insert(k.clone());
                    }
                });
                if present.len() == e.selected.len() {
                    break;
                }
            }
            e.selected = present;
        }
        // Sizes already known for some folders: by size, they take their places now. So does a column only the list
        // sorts by (Type...), which the listing doesn't know, and a sort picked while it was being read.
        if l.order != (e.look.sort, e.look.group) || sized && e.look.sort.field == crate::folder::SortField::Size || e.look.xsort.is_some() {
            let (sort, group) = (e.look.sort, e.look.group);
            e.resort(sort, group);
        }
        e.refilter();
        if l.refresh {
            e.max_scroll = max_scroll;
            if !revealing {
                e.reveal = None;
            }
        }
        // What came while it was being read, before anything watched it.
        let mut late = false;
        if e.watcher.is_none() {
            late = matches!((&l.place, l.stamp), (Place::Folder(f), Some(s)) if folder_stamp(f).is_some_and(|now| now != s));
            match &l.place {
                Place::Folder(f) => e.watcher = Watcher::start_tagged(std::slice::from_ref(f), self.hwnd, explorer::WM_EXPLORER_CHANGED, e.look.subfolders, e.pane_key() as usize),
                // The Recycle Bin: every drive's bin folder, so anything recycled anywhere (or emptied) shows.
                Place::RecycleBin => {
                    let bins: Vec<PathBuf> = explorer::recycle_roots().iter().map(|d| d.join("$Recycle.Bin")).filter(|b| b.exists()).collect();
                    e.watcher = Watcher::start_tagged(&bins, self.hwnd, explorer::WM_EXPLORER_CHANGED, true, e.pane_key() as usize);
                }
                _ => {}
            }
        }
        let searching = matches!(l.place, Place::Search(..));
        e.place = Some(l.place.clone());
        if late {
            self.on_explorer_changed();
        }
        self.tree_listed(&l.open);
        let e = &mut self.explorer;
        if let Place::Search(root, q) = &l.place {
            let roots: Vec<PathBuf> = match &**root {
                Place::Folder(f) => vec![f.clone()],
                // This PC: every local drive, and the network drives that are indexed (the others are searched from inside
                // them: walking a share is slow).
                _ => {
                    let drives = explorer::drives_labelled(false);
                    let remote = explorer::network_drives_of(&drives);
                    drives.into_iter().filter(|d| !remote.iter().any(|r| r.path == d.path) || crate::index::holds(&d.path)).map(|d| d.path).collect()
                }
            };
            e.search = Some(SearchState { scanned: 0, done: false, capped: false, source: crate::search::Source::Walk });
            crate::search::start(self.hwnd, e.serial as u64, roots, crate::search::Query::parse(q));
        } else if !searching {
            e.search = None;
        }
        // About to be named or shown: its group expands if it's collapsed.
        for p in [e.pending_rename.clone(), e.reveal_next.clone()].into_iter().flatten() {
            e.uncover(&p);
        }
        if let Some(p) = e.pending_rename.take() {
            if let Some(i) = e.index_of(&p) {
                e.cursor = Some(p.clone());
                e.selected = [explorer::norm(&p)].into();
                e.reveal = Some(i);
                self.explorer_begin_rename(p);
                return;
            }
            // (A filter hides it, or its kind isn't shown: no name box opens later, over something else.)
        }
        let e = &mut self.explorer;
        // "Show in folder" of a file the filter hides: the filter goes.
        if let Some(r) = &e.reveal_next {
            if e.index_of(r).is_none() && !e.filter.edit.units().is_empty() && e.rows.iter().any(|x| explorer::same_path(&x.path, r)) {
                e.filter.edit.clear();
                e.refilter();
            }
        }
        if !l.refresh {
            // The open photo when it is listed here, else (after going up) the folder we came from.
            let came_from = e.came_from.take();
            let current = self.viewer.current.as_ref().map(|(p, _)| p.clone());
            let reveal = e.reveal_next.take();
            let shown = reveal.is_some();
            // (Its own row when it's in a folder open in the list, else the folder here that it's in.)
            let came_from = came_from.and_then(|c| c.ancestors().find(|a| e.index_of(a).is_some()).map(Path::to_path_buf));
            let target = [reveal, current, came_from].into_iter().flatten().find(|c| e.index_of(c).is_some());
            e.reveal = target.as_deref().and_then(|t| e.index_of(t));
            if let Some(t) = &target {
                e.selected = [explorer::norm(t)].into();
            }
            e.anchor = target.clone();
            e.cursor = target;
            if shown {
                e.select_with();
            }
        } else if let Some(r) = e.reveal_next.take().filter(|r| e.index_of(r).is_some()) {
            // A tab brought forward re-lists as a refresh: "Show in folder" into a tab behind still selects its file
            // (not the tab's old selection).
            e.reveal = e.index_of(&r);
            e.selected = [explorer::norm(&r)].into();
            e.anchor = Some(r.clone());
            e.cursor = Some(r);
            e.select_with();
        } else if let Some(c) = e.cursor.clone() {
            if e.index_of(&c).is_none() {
                e.cursor = None;
                e.gone_at = cursor_at;
            }
            // A tab brought back is already showing where it was scrolled to.
            if kept {
                e.reveal = None;
            }
        }
        self.marquee_again();
        self.refresh_filter_menu();
        self.invalidate();
    }

    /// The listed folder changed on disk: re-list it once the burst settles. (A late event from a folder
    /// already left only re-lists the current one, which is harmless.)
    pub(super) fn on_explorer_changed(&mut self) {
        if self.explorer.watcher.is_some() {
            let since = *self.explorer.change_due.get_or_insert_with(Instant::now);
            // A very big folder waits longer for the burst to settle: each re-list reads it all again.
            let k = if self.explorer.rows.len() > 20_000 { 4 } else { 1 };
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_EXPLORER, settle_wait(since, REFRESH_MS * k, REFRESH_MAX_MS * k), None);
            }
        }
    }

    /// The folder showing changed on disk (its watcher, once the burst settles): only it lists again, and the
    /// sidebar's open trees of it. Not the drives, the other columns or every tree, as F5 does: a folder that
    /// changes all the time (a download, a log) held the UI thread ~50 ms every 150 ms re-reading the drives
    /// (measured 2026-11-16).
    /// The changes timer: each pane whose folder changed lists again.
    pub(super) fn explorer_changed_due(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_EXPLORER);
        }
        if self.explorer.change_due.take().is_some() {
            self.explorer_changed();
        }
        let n = self.dual.as_ref().map_or(0, |d| d.parked.len());
        for i in 0..n {
            if self.dual.as_ref().is_some_and(|d| d.parked.get(i).is_some_and(|p| p.ex.change_due.is_some())) {
                self.with_parked(i, |a| {
                    a.explorer.change_due = None;
                    a.explorer_changed();
                });
            }
        }
    }

    pub(super) fn explorer_changed(&mut self) {
        self.settle_changes();
        let Some(p) = self.explorer.place.clone() else { return };
        if p == Place::RecycleBin {
            crate::shell_icons::bin_changed();
        }
        if let Place::Folder(f) = &p {
            let n = explorer::norm(f);
            self.explorer.children.retain(|k, _| k.split_once(':').is_none_or(|(_, rest)| rest != n));
            self.explorer.side_gen += 1;
        }
        self.explorer_list(p, true);
    }

    /// This pane's folder no longer waits on the changes timer (it's listing again). The timer is every pane's,
    /// so it stops only when no other pane still waits on it: a file operation's refresh of the pane with the keys
    /// used to stop it under a change the other pane's watcher had just reported, and that pane never listed again
    /// (a file dragged into the other pane didn't show there).
    fn settle_changes(&mut self) {
        self.explorer.change_due = None;
        if !self.dual.as_ref().is_some_and(|d| d.parked.iter().any(|p| p.ex.change_due.is_some())) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_EXPLORER);
            }
        }
    }

    /// Every other pane showing a folder (one its watcher can see change) lists it again, its columns too: a file
    /// operation's end shows what came and went in each pane at once, not after a watcher's settling time.
    fn relist_other_panes(&mut self) {
        // (Not from inside another pane's turn: `with_parked` nests poorly, and that pane's own work asked for it.)
        if self.other_band {
            return;
        }
        let n = self.dual.as_ref().map_or(0, |d| d.parked.len());
        for i in 0..n {
            if self.dual.as_ref().is_some_and(|d| d.parked.get(i).is_some_and(|p| p.ex.watcher.is_some() || matches!(p.ex.place, Some(Place::Folder(_) | Place::RecycleBin)))) {
                self.with_parked(i, |a| {
                    a.explorer_changed();
                    a.columns_refresh();
                });
            }
        }
    }

    /// F5, and the end of each file operation: this pane, its columns, trees and drives read again, and the other
    /// panes' folders.
    pub(super) fn explorer_refresh(&mut self) {
        self.relist_other_panes();
        self.settle_changes();
        self.watch_photos_again();
        self.tell_others(multi::PathNews::Settled);
        if let Some(p) = self.explorer.place.clone() {
            self.explorer_list(p, true);
        }
        self.columns_refresh();
        // The open trees list their folders again too, and the drives are read again (not taken from another
        // window's last read).
        self.explorer.places = None;
        self.explorer.tagged_read = None;
        self.explorer.side_gen += 1;
        PLACES_READ.with(|p| *p.borrow_mut() = None);
        crate::drivespace::refresh();
        self.explorer.children.remove(NET_KEY);
        let open: Vec<String> = self.explorer.expanded.iter().cloned().collect();
        for k in open {
            self.explorer.children.remove(&k);
        }
    }

    /// Looker's own watch on a folder inside one of `paths` ends: Windows won't rename, move or delete a folder while one
    /// inside it is watched. The re-list after the operation watches it again.
    pub(super) fn release_watchers(&mut self, paths: &[PathBuf]) {
        self.let_go(paths);
        self.tell_others(multi::PathNews::Release(paths.to_vec()));
    }

    /// This window's part of `release_watchers`. True when it was watching one.
    pub(super) fn let_go(&mut self, paths: &[PathBuf]) -> bool {
        let released = std::cell::Cell::new(false);
        let holds = |f: &Path| paths.iter().any(|p| explorer::within(f, p) && !explorer::same_path(f, p));
        let pass = |e: &mut Explorer| {
            if e.watcher.is_some() && e.folder().is_some_and(|f| holds(&f)) {
                e.watcher = None;
                released.set(true);
            }
        };
        pass(&mut self.explorer);
        for p in self.dual.as_mut().map_or(&mut [][..], |d| &mut d.parked[..]) {
            pass(&mut p.ex);
        }
        let photos = |a: &mut App| {
            if a.folder_watch.as_ref().is_some_and(|(f, _)| holds(f)) {
                a.folder_watch = None;
                released.set(true);
            }
        };
        photos(self);
        if !self.other_band {
            self.for_bands(photos);
        }
        released.get()
    }

    /// Another window's work on files is over: what `let_go` let go of is read and watched again.
    pub(super) fn refresh_let_go(&mut self) {
        self.relist_other_panes();
        self.watch_photos_again();
        self.explorer_changed();
    }

    /// The photos' folders whose watch `release_watchers` ended are read and watched again.
    fn watch_photos_again(&mut self) {
        let again = |a: &mut App| {
            if a.folder_watch.is_none() {
                if let Some(f) = a.viewer.listing.as_ref().map(|l| l.folder.clone()) {
                    a.list_folder_async(f);
                }
            }
        };
        again(self);
        if !self.other_band {
            self.for_bands(again);
        }
    }

    /// A collection on show lists again when the tags change, in every pane.
    pub(super) fn explorer_tags_changed(&mut self) {
        if !self.other_band {
            let n = self.dual.as_ref().map_or(0, |d| d.parked.len());
            for i in 0..n {
                if self.dual.as_ref().is_some_and(|d| d.parked.get(i).is_some_and(|p| matches!(p.ex.place, Some(Place::Collection(_))))) {
                    self.with_parked(i, |a| a.explorer_tags_changed());
                }
            }
        }
        if matches!(self.explorer.place, Some(Place::Collection(_))) && self.explorer.tags_listed != self.explorer.tags.version() {
            if let Some(p) = self.explorer.place.clone() {
                self.explorer_list(p, true);
            }
        }
        self.invalidate();
    }

    pub(super) fn explorer_back(&mut self) {
        if let Some(p) = self.explorer.history.back() {
            self.explorer_go(p, false);
        }
    }

    pub(super) fn explorer_forward(&mut self) {
        if let Some(p) = self.explorer.history.forward() {
            self.explorer_go(p, false);
        }
    }

    pub(super) fn explorer_up(&mut self) {
        if let Some(p) = self.explorer.place.as_ref().and_then(Place::parent) {
            self.explorer_go(p, true);
        }
    }

    pub(super) fn explorer_history_jump(&mut self, i: usize) {
        if let Some(p) = self.explorer.history.jump(i) {
            self.explorer_go(p, false);
        }
    }

    pub(super) fn explorer_crumb(&mut self, place: Place) {
        if self.explorer.place.as_ref().is_none_or(|p| !p.same(&place)) {
            self.explorer_go(place, true);
        }
    }

    /// Opens a file from the card: an index jump when it is in the open folder, else a full open.
    pub(super) fn open_file(&mut self, path: PathBuf) {
        self.drop_given_turn();
        self.reopen_preview();
        let at = self.viewer.listing.as_ref().and_then(|l| l.images.iter().position(|e| explorer::same_path(&e.path, &path)));
        // Back onto the image the placeholder covered: no navigation happens, so announce it again.
        let reshow = self.placeholder.take().is_some();
        match at {
            Some(i) if Some(i) == self.viewer.index => {
                if reshow {
                    self.current_changed();
                }
            }
            Some(i) => self.go_to(i),
            None => self.open(path),
        }
    }

    /// The explorer landed on a file Looker can't open: a file glyph and its name cover the photo, and the
    /// title, status row and counter describe that file. The photo stays current (←/→ go on from it); any
    /// navigation takes the cover down.
    pub(super) fn show_placeholder(&mut self, path: PathBuf) {
        let row = self.explorer.index_of(&path).and_then(|i| self.explorer.row(i)).filter(|r| r.shell.is_some()).cloned();
        let device = row.as_ref().is_some_and(|r| r.is_device());
        let md = if device { None } else { std::fs::metadata(&path).ok() };
        let stamp = md.as_ref().map(|m| m.last_write_time()).or(row.as_ref().filter(|_| device).map(|r| r.stamp)).unwrap_or(0);
        // Online-only (Dropbox/OneDrive placeholder): only the shell's cached thumbnail, never a download.
        let cloud = md.as_ref().is_some_and(|m| m.file_attributes() & (0x1000 | 0x40000 | 0x400000) != 0);
        let modified = (stamp != 0).then_some(FILETIME { dwLowDateTime: stamp as u32, dwHighDateTime: (stamp >> 32) as u32 });
        let location = match (&self.explorer.place, row.as_ref().and_then(|r| r.shown_parent()).as_deref().or(path.parent())) {
            (Some(Place::Shell(chain)), _) if device => chain.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join("\\"),
            (_, dir) => dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        self.file_title(&path);
        // The explorer's cursor follows it, as it follows the photo (`explorer_follow`).
        if let Some(i) = self.explorer.index_of(&path) {
            self.explorer.cursor = Some(path.clone());
            self.explorer.reveal = Some(i);
        }
        let folder = md.as_ref().map_or(device && row.as_ref().is_some_and(|r| r.is_folder()), |m| m.is_dir());
        let created = md.as_ref().map_or(0, |m| m.creation_time());
        let created = FILETIME { dwLowDateTime: created as u32, dwHighDateTime: (created >> 32) as u32 };
        let facts = (folder && !device).then(|| super::folderinfo::look_into(self.hwnd, &path, created));
        self.placeholder = Some(Placeholder { size: md.filter(|m| !m.is_dir()).map(|m| m.len()), modified, name: row.map_or_else(|| file_name(&path), |r| r.name), location, device, path, stamp, cloud, folder, facts, scroll: 0.0, glide: None, max_scroll: 0.0 });
        self.invalidate();
    }

    /// The status row for the covering file: "PS1 file · 2.1 KB · Modified …" (no size in pixels, no zoom).
    pub(super) fn placeholder_status(&self) -> Option<String> {
        let p = self.placeholder.as_ref()?;
        let ext = p.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
        let mut parts = vec![if p.folder { "Folder".to_string() } else if ext.is_empty() { "File".to_string() } else { format!("{ext} file") }];
        if let Some(s) = p.size {
            parts.push(format_bytes(s));
        }
        if let Some(t) = p.modified {
            parts.push(format!("Modified {}", format_time(t)));
        }
        Some(parts.join("   ·   "))
    }

    // --- The view (the Sort and View menus) -------------------------------------------------------

    /// The saved view covering the place showing (its own, or a parent folder's "and subfolders"), by index in
    /// `Settings::views`.
    pub(super) fn view_entry(&self) -> Option<usize> {
        let place = self.view_place()?;
        explorer::saved_for(&self.settings.views, &explorer::view_key(&place))
    }

    /// The view a place shows: its saved one (or a parent folder's "and subfolders"), else the default.
    pub(super) fn view_for(&self, place: &Place) -> explorer::View {
        match explorer::saved_for(&self.settings.views, &explorer::view_key(place)) {
            Some(i) => self.settings.views[i].view.clone(),
            None => self.default_view_for(place),
        }
    }

    /// The view a place without one of its own shows: the default, with a column more where the place needs it.
    pub(super) fn default_view_for(&self, place: &Place) -> explorer::View {
        let mut v = self.settings.default_view();
        // Search results show the folder each is in.
        if matches!(place, Place::Search(..)) && !v.columns.iter().any(|(c, _)| *c == ColKind::Parent) {
            v.columns.insert(1.min(v.columns.len()), (ColKind::Parent, 160.0));
        }
        // The Recycle Bin shows where each item came from (its Original location), as Explorer's does.
        if *place == Place::RecycleBin && !v.columns.iter().any(|(c, _)| *c == ColKind::Parent) {
            let at = v.columns.iter().position(|(c, _)| *c == ColKind::Modified).map_or(v.columns.len(), |i| i + 1);
            v.columns.insert(at, (ColKind::Parent, 200.0));
        }
        v
    }

    /// Takes on a view for the place about to list (a column sort on a column it doesn't show goes).
    pub(super) fn adopt_view(&mut self, mut v: explorer::View) {
        // (By type stays: every layout's Sort has it.)
        if v.xsort.is_some_and(|(k, _)| k != ColKind::Type && v.columns.iter().all(|(c, _)| *c != k)) {
            v.xsort = None;
        }
        let e = &mut self.explorer;
        if e.look.columns != v.columns {
            e.col_pos.clear();
        }
        if e.look.subfolders != v.subfolders {
            e.watcher = None;
        }
        // Columns is the tab's own; any other layout is the place's, as the rest of its view (2026-11-21; from
        // 2026-11-12 every layout was the tab's).
        if e.look.layout == explorer::Layout::Columns {
            v.layout = explorer::Layout::Columns;
        } else if v.layout == explorer::Layout::Columns {
            v.layout = explorer::Layout::List;
        }
        // A date column at the old fixed width was never sized: its date format's width (two-digit year...).
        for col in v.columns.iter_mut() {
            if col.0.is_date() && col.1 == explorer::DATE_W_STOCK {
                col.1 = explorer::date_width();
            }
        }
        e.look = v;
    }

    /// `v` becomes `place`'s view (any change to how a place looks is kept for it alone): into
    /// its own saved view, else one made for it, "This folder". Inside a parent's "and subfolders" the change
    /// is this folder's own; the parent's stays as it was. The default only changes through Apply this view to: All folders.
    pub(super) fn save_view_for(&mut self, place: &Place, v: explorer::View) {
        let key = explorer::view_key(place);
        let k = explorer::norm(&key);
        let default = self.default_view_for(place);
        let views = &mut self.settings.views;
        // Changed back to the default by hand: it needs no view of its own any more, unless a parent's would cover it then.
        if v.looks_like(&default) && v.same_widths(&default) {
            if let Some(i) = views.iter().position(|s| explorer::norm(&s.path) == k && s.scope == explorer::Scope::Folder) {
                let own = views.remove(i);
                if explorer::saved_for(views, &key).is_none() {
                    settings::save(&self.settings);
                    return;
                }
                views.insert(i, own);
            }
        }
        match views.iter().position(|s| explorer::norm(&s.path) == k) {
            Some(i) if views[i].scope != explorer::Scope::Off => views[i].view = v,
            Some(i) => views[i] = explorer::SavedView { path: key, scope: explorer::Scope::Folder, view: v },
            None => views.push(explorer::SavedView { path: key, scope: explorer::Scope::Folder, view: v }),
        }
        settings::save(&self.settings);
    }

    /// The view showing, as `place` keeps it: Columns is a tab's own, never a place's layout, so in column view the
    /// place keeps the layout it has.
    pub(super) fn look_to_keep(&self, place: &Place) -> explorer::View {
        let mut v = self.explorer.look.clone();
        if v.layout == explorer::Layout::Columns {
            v.layout = self.view_for(place).layout;
        }
        v
    }

    /// The view changed: kept for the place showing, and the viewer re-sorts if it's showing that folder.
    pub(super) fn store_view(&mut self) {
        let Some(place) = self.view_place() else { return };
        let v = self.look_to_keep(&place);
        self.save_view_for(&place, v);
        self.sync_viewer_sort();
    }

    /// The order the viewer steps through `folder` in: its view's sort.
    pub(super) fn sort_for_folder(&self, folder: &Path) -> crate::folder::Sort {
        self.view_for(&Place::Folder(folder.to_path_buf())).sort
    }

    /// The viewer's folder takes its view's sort, if that changed.
    pub(super) fn sync_viewer_sort(&mut self) {
        let Some((folder, now)) = self.viewer.listing.as_ref().map(|l| (l.folder.clone(), l.sort)) else { return };
        let s = self.sort_for_folder(&folder);
        if s != now {
            self.viewer.set_sort(s);
        }
    }

    /// The viewer's sort (the toolbar's Sort menu ticks it): its folder's, else the default's.
    pub(super) fn viewer_sort(&self) -> crate::folder::Sort {
        self.viewer.listing.as_ref().map_or(self.settings.sort, |l| l.sort)
    }

    /// The toolbar's Sort: the viewer's folder keeps it (in its view, as a column header click does), and the
    /// explorer follows when it's showing that folder.
    pub(super) fn set_viewer_sort(&mut self, sort: crate::folder::Sort) {
        let Some(folder) = self.viewer.listing.as_ref().map(|l| l.folder.clone()) else { return };
        if sort == self.viewer_sort() {
            return;
        }
        let place = Place::Folder(folder);
        if self.explorer.place.as_ref().is_some_and(|p| p.same(&place)) {
            self.explorer.look.sort = sort;
            self.explorer.look.xsort = None;
            self.store_view();
            self.explorer.resort(sort, self.explorer.look.group);
            self.columns_refresh();
        } else {
            let mut v = self.view_for(&place);
            v.sort = sort;
            v.xsort = None;
            self.save_view_for(&place, v);
            self.sync_viewer_sort();
        }
        self.sort_toast(sort);
        self.invalidate();
    }

    fn sort_toast(&mut self, sort: crate::folder::Sort) {
        let field = match sort.field {
            crate::folder::SortField::Name => "Name",
            crate::folder::SortField::Date => "Date modified",
            crate::folder::SortField::Created => "Date created",
            crate::folder::SortField::Size => "Size",
        };
        self.show_tab_toast(format!("Sort: {field} {}", if sort.descending { "\u{2193}" } else { "\u{2191}" }), false);
    }

    pub(super) fn relist(&mut self) {
        if let Some(p) = self.explorer.place.clone() {
            self.explorer_list(p, true);
        }
    }

    /// Include subfolders: every file under the folder, listed flat.
    pub(super) fn toggle_subfolders(&mut self) {
        self.explorer.look.subfolders = !self.explorer.look.subfolders;
        self.explorer.watcher = None;
        self.store_view();
        self.relist();
    }

    /// The empty list's "Sign in…": Windows' credential prompt for the share, then the folder read again.
    pub(super) fn explorer_sign_in(&mut self) {
        let Some(share) = self.explorer.folder().as_deref().and_then(explorer::share_root) else { return };
        let owner = self.hwnd.0 as isize;
        crate::fileops::spawn_reading(self.hwnd, true, move || crate::fileops::Done::SignedIn(explorer::sign_in(owner, &share)));
    }

    pub(super) fn on_signed_in(&mut self, r: Result<bool, String>) {
        match r {
            Ok(true) => {
                if let Some(p) = self.explorer.place.clone() {
                    self.explorer_list(p, false);
                }
            }
            Ok(false) => {}
            Err(why) => self.show_tab_toast(format!("Couldn't sign in: {why}"), false),
        }
    }

    /// Where pasted, dropped and new things go in the place showing: its folder, or a phone's folder (the shell's
    /// name for it, which the copy engine takes as a path).
    pub(super) fn write_dest(&self) -> Option<PathBuf> {
        match &self.explorer.place {
            Some(Place::Shell(chain)) => chain.last().map(|(p, _)| PathBuf::from(p)),
            _ => self.explorer.folder(),
        }
    }

    /// Where a folder row leads: its folder, or on a phone or camera (and This PC's device rows) the device's folder.
    pub(super) fn row_place(&self, r: &Row) -> Place {
        Self::row_place_in(self.explorer.place.as_ref(), r)
    }

    /// `row_place` of a row listed at `place`.
    pub(super) fn row_place_in(place: Option<&Place>, r: &Row) -> Place {
        if r.is_device() {
            let mut chain = match place {
                Some(Place::Shell(c)) => c.clone(),
                _ => Vec::new(),
            };
            chain.push((r.path.to_string_lossy().into_owned(), r.name.clone()));
            return Place::Shell(chain);
        }
        Place::Folder(r.path.clone())
    }

    pub(super) fn on_fetched(&mut self, r: Result<(PathBuf, PathBuf), String>) {
        match r {
            // (Something else was picked, or the folder left, while it was copied.)
            Ok((item, _)) if !self.explorer.cursor.as_deref().is_some_and(|c| explorer::same_path(c, &item)) => {}
            Ok((item, file)) => {
                self.explorer.device_open = Some((file.clone(), item));
                self.open_file(file);
                // The next picture comes off the device ahead of ← / → (`device_step`).
                self.device_prefetch(1);
            }
            Err(why) => self.show_tab_toast(format!("Couldn't copy it from the device: {why}"), false),
        }
    }

    /// The phone's pictures in the list's order, and where the one open is among them.
    fn device_pictures(&self, showing: bool) -> Option<(Vec<usize>, usize)> {
        let (file, item) = self.explorer.device_open.as_ref()?;
        if showing && !self.current_path().is_some_and(|c| explorer::same_path(c, file)) {
            return None;
        }
        let pics: Vec<usize> = (0..self.explorer.view.len()).filter(|&vi| self.explorer.row(vi).is_some_and(|r| r.is_device() && r.kind == Kind::Image)).collect();
        let at = pics.iter().position(|&vi| self.explorer.row(vi).is_some_and(|r| explorer::same_path(&r.path, item)))?;
        Some((pics, at))
    }

    /// ← / → on a phone's picture: the one before or after it in the phone folder's list (copied off as it's
    /// reached). False when the photo open isn't a phone's.
    pub(super) fn device_step(&mut self, delta: isize) -> bool {
        let Some((pics, at)) = self.device_pictures(true) else { return false };
        let n = pics.len() as isize;
        if n >= 2 {
            let to = ((at as isize + delta) % n + n) % n;
            self.explorer_pick(pics[to as usize]);
        }
        true
    }

    /// Copies the picture `delta` from the open one off the device in the background (into the same temporary folder,
    /// where `fetch` finds it ready).
    fn device_prefetch(&mut self, delta: isize) {
        // (Right after opening, the viewer may not show it yet.)
        let Some((pics, at)) = self.device_pictures(false) else { return };
        let n = pics.len() as isize;
        if n < 2 {
            return;
        }
        let Some(r) = self.explorer.row(pics[((at as isize + delta) % n + n) as usize % n as usize]).cloned() else { return };
        let Some(dir) = self.explorer.device_open.as_ref().and_then(|(f, _)| f.parent().map(Path::to_path_buf)) else { return };
        let parsing = r.path.to_string_lossy().into_owned();
        let _ = std::thread::Builder::new().name("device-prefetch".into()).spawn(move || {
            let _ = crate::shellplace::fetch(&parsing, &r.name, &dir, r.stamp, r.size);
        });
    }

    /// Runs one of the Recycle Bin's operations on an STA thread (the shell may ask about a name clash).
    pub(super) fn bin_op(&mut self, what: &'static str, op: impl FnOnce(isize) -> Result<(), String> + Send + 'static) {
        let owner = self.hwnd.0 as isize;
        crate::fileops::spawn(self.hwnd, true, move || crate::fileops::Done::BinDone { what, result: op(owner) });
    }

    pub(super) fn bin_restore(&mut self, files: Vec<PathBuf>) {
        if !files.is_empty() {
            self.bin_op("restore", move |owner| crate::shellplace::restore(&files, owner));
        }
    }

    pub(super) fn ask_delete_forever(&mut self, files: Vec<PathBuf>) {
        let n = files.len();
        if n == 0 {
            return;
        }
        let name = self.explorer.rows.iter().find(|r| files.first().is_some_and(|f| explorer::same_path(f, &r.path))).map(|r| r.name.clone()).unwrap_or_default();
        let body = if n == 1 { format!("Delete \u{201C}{name}\u{201D} for good? This can't be undone.") } else { format!("Delete these {n} items for good? This can't be undone.") };
        let buttons = vec![ui::DialogButton::serious("Delete", super::actions::Choice::Confirm), ui::DialogButton::new("Cancel", super::actions::Choice::Cancel)];
        self.open_dialog_ui(super::actions::DialogKind::DeleteForever(files), ui::Dialog::new("Delete permanently".into(), body, buttons, 1, true));
    }

    pub(super) fn ask_empty_bin(&mut self) {
        let body = "Delete everything in the Recycle Bin for good? This can't be undone.".to_string();
        let buttons = vec![ui::DialogButton::serious("Empty", super::actions::Choice::Confirm), ui::DialogButton::new("Cancel", super::actions::Choice::Cancel)];
        self.open_dialog_ui(super::actions::DialogKind::EmptyBin, ui::Dialog::new("Empty Recycle Bin".into(), body, buttons, 1, true));
    }

    pub(super) fn on_bin_done(&mut self, what: &'static str, result: Result<(), String>) {
        match (what, result) {
            ("restore", Ok(())) => self.show_tab_toast("Restored", false),
            ("delete", Ok(())) => self.show_tab_toast("Deleted for good", false),
            ("empty", Ok(())) => self.show_tab_toast("Emptied the Recycle Bin", false),
            (_, Ok(())) => {}
            (_, Err(why)) => self.show_tab_toast(format!("Couldn't {what}: {why}"), false),
        }
        self.explorer_refresh();
    }

    /// Where Enter in the filter searches: the folder showing, This PC (every drive), or a search's own place again.
    pub(super) fn searchable_root(&self) -> Option<Place> {
        match self.explorer.place.as_ref()? {
            Place::Folder(f) if !explorer::is_server(f) => Some(Place::Folder(f.clone())),
            Place::Computer => Some(Place::Computer),
            Place::Search(root, _) => Some((**root).clone()),
            _ => None,
        }
    }

    /// Enter in the filter: its words searched for under the place showing, the results a place of their own (Back
    /// returns), the words kept in the filter (its field words, `camera:` and the like, then narrow the results).
    pub(super) fn explorer_search(&mut self) {
        let Some(root) = self.searchable_root() else { return };
        let q = self.explorer.filter.edit.text().trim().to_string();
        if q.is_empty() {
            return;
        }
        if crate::search::Query::parse(&q).is_empty() {
            self.show_tab_toast("Type part of a name, ext:jpg or kind:picture to search for", false);
            return;
        }
        self.explorer_go(Place::Search(Box::new(root), q.clone()), true);
        self.explorer.filter.edit = crate::textedit::TextEdit::new(&q);
        self.explorer.refilter();
        self.invalidate();
    }

    /// A batch of results for the search showing.
    pub(super) fn on_search_batch(&mut self, b: crate::search::Batch) {
        let e = &mut self.explorer;
        if b.serial != e.serial as u64 || !matches!(e.place, Some(Place::Search(..))) {
            return;
        }
        let done = b.done;
        if let Some(s) = e.search.as_mut() {
            s.scanned = b.scanned;
            s.done = b.done;
            s.capped = b.capped;
            s.source = b.source;
        }
        if !b.rows.is_empty() {
            // Shown at once when they're the first; after that sorted in with the next batches (`resort_soon`): a
            // full sort and filter per 120 ms batch, up to 50,000 rows, held the UI more and more as they came.
            let first = e.rows.is_empty();
            e.rows.extend(b.rows);
            if first {
                let (sort, group) = (e.look.sort, e.look.group);
                e.resort(sort, group);
            } else {
                e.resort_due = true;
                self.resort_soon();
            }
        }
        // The filter menu, if it's open, has every type found.
        if done {
            self.refresh_filter_menu();
        }
        self.invalidate();
    }

    /// Sorts and filters again what streamed in (`resort_due`, `filter_due`), on `TIMER_RESORT`: after 100 ms, or
    /// four times as long as the last pass took, so a big list spends at most a fifth of the time sorting.
    pub(super) fn resort_soon(&mut self) {
        if self.resort_timer {
            return;
        }
        self.resort_timer = true;
        let wait = (self.resort_cost * 4).max(std::time::Duration::from_millis(100));
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_RESORT, wait.as_millis().min(2000) as u32, None);
        }
    }

    /// `TIMER_RESORT`: every pane's list that has batches waiting.
    pub(super) fn on_resort_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_RESORT);
        }
        self.resort_timer = false;
        let t = std::time::Instant::now();
        let pass = |e: &mut Explorer| {
            if std::mem::take(&mut e.resort_due) {
                e.filter_due = false;
                let (sort, group) = (e.look.sort, e.look.group);
                e.resort_in_place(sort, group);
            } else if std::mem::take(&mut e.filter_due) {
                e.filter_view();
            }
        };
        pass(&mut self.explorer);
        self.for_parked_lists(|_, e| pass(e));
        self.marquee_again();
        self.resort_cost = t.elapsed();
        self.invalidate();
    }

    /// Runs `f` for each other pane's list, with the files' details they go by (`Explorer::meta` is every pane's, and kept
    /// with the one that has the keys).
    pub(super) fn for_parked_lists(&mut self, mut f: impl FnMut(usize, &mut Explorer)) {
        let Some(d) = &mut self.dual else { return };
        for (i, p) in d.parked.iter_mut().enumerate() {
            std::mem::swap(&mut self.explorer.meta, &mut p.ex.meta);
            f(i, &mut p.ex);
            std::mem::swap(&mut self.explorer.meta, &mut p.ex.meta);
        }
    }

    /// Hidden files, for every folder: the list, the trees and the columns read again.
    pub(super) fn toggle_hidden(&mut self) {
        self.settings.explorer_hidden = !self.settings.explorer_hidden;
        settings::save(&self.settings);
        explorer::set_show_hidden(self.settings.explorer_hidden);
        self.hidden_changed();
    }

    /// Hidden files were switched (here or in another window): what shows reads again.
    pub(super) fn hidden_changed(&mut self) {
        self.explorer.children.retain(|k, _| k == NET_KEY);
        self.explorer.side_gen += 1;
        self.relist();
        self.columns_refresh();
        if !self.other_band {
            for i in 0..self.dual.as_ref().map_or(0, |d| d.parked.len()) {
                self.with_parked(i, |a| {
                    a.relist();
                    a.columns_refresh();
                });
            }
        }
        self.invalidate();
    }

    pub(super) fn set_explorer_group(&mut self, g: Group) {
        if self.explorer.look.group != g {
            self.explorer.look.group = g;
            self.store_view();
            self.explorer.resort(self.explorer.look.sort, g);
            self.columns_refresh();
            self.invalidate();
        }
    }

    /// The rows' height, in rows (taller rows show bigger thumbnails); the cursor's row stays in view. Ctrl+wheel's
    /// Details steps (the view menu's Height stepper went in 3.1.74.0).
    pub(super) fn set_row_height(&mut self, h: u8) {
        let h = h.clamp(1, explorer::HEIGHT_MAX);
        if self.explorer.look.height != h {
            let old = self.explorer.look.height as f32;
            self.explorer.look.height = h;
            self.explorer.scroll = self.explorer.scroll * h as f32 / old;
            self.explorer.anim = None;
            self.explorer.reveal = self.explorer.cursor.as_deref().and_then(|c| self.explorer.index_of(c));
            self.store_view();
            self.invalidate();
        }
    }

    /// Apply this view to: Reset to default, Only this folder, or This folder and its subfolders. Saving keeps the view as it is; Use
    /// default drops the place's own (and turns away a parent's "and subfolders" with an `Off` entry).
    pub(super) fn set_saved_view(&mut self, scope: Option<explorer::Scope>) {
        let Some(place) = self.view_place() else { return };
        let path = explorer::view_key(&place);
        let key = explorer::norm(&path);
        // Only a folder has subfolders.
        let scope = scope.map(|s| if place.folder().is_none() { explorer::Scope::Folder } else { s });
        let v = self.look_to_keep(&place);
        let views = &mut self.settings.views;
        let exact = views.iter().position(|s| explorer::norm(&s.path) == key);
        match scope {
            Some(sc) => match exact {
                Some(i) => {
                    views[i].scope = sc;
                    views[i].view = v;
                }
                None => views.push(explorer::SavedView { path, scope: sc, view: v }),
            },
            None => {
                if let Some(i) = exact {
                    views.remove(i);
                }
                if explorer::saved_for(views, &path).is_some() {
                    views.push(explorer::SavedView { path, scope: explorer::Scope::Off, view: explorer::View::default() });
                }
            }
        }
        settings::save(&self.settings);
        self.readopt_view(&place);
        self.show_tab_toast(
            match scope {
                Some(explorer::Scope::Folder) => "View kept for this folder",
                Some(_) => "View kept for this folder and its subfolders",
                None => "Showing the default view",
            },
            false,
        );
        self.invalidate();
    }

    /// The place showing takes on its view again (after the saved views changed), relisting or resorting as
    /// that needs; the viewer follows.
    fn readopt_view(&mut self, place: &Place) {
        let mut nv = self.view_for(place);
        // (Column view stays: it's the tab's. Another layout is the place's, and simply changes.)
        if self.explorer.look.layout == explorer::Layout::Columns {
            nv.layout = explorer::Layout::Columns;
        }
        if nv != self.explorer.look {
            let relist = nv.subfolders != self.explorer.look.subfolders || nv.other_files != self.explorer.look.other_files;
            let resort = nv.group != self.explorer.look.group || nv.sort != self.explorer.look.sort || nv.xsort != self.explorer.look.xsort || nv.by != self.explorer.look.by;
            self.adopt_view(nv);
            if resort {
                self.columns_refresh();
            }
            self.animate_columns();
            if relist {
                self.relist();
            } else {
                if resort {
                    self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
                }
                self.tree_refit();
            }
        }
        self.sync_viewer_sort();
    }

    /// Apply this view to all folders asks first: it replaces every place's saved view.
    pub(super) fn confirm_default_view(&mut self) {
        let n = self.settings.views.iter().filter(|v| v.scope != explorer::Scope::Off).count();
        let body = if n == 0 {
            "Every folder will show this layout, with the same columns, sorting, grouping and row height.".to_string()
        } else {
            format!(
                "Every folder will show this layout, with the same columns, sorting, grouping and row height. {} will lose it.",
                if n == 1 { "The 1 folder that has its own view".to_string() } else { format!("The {n} folders that have their own view") }
            )
        };
        let buttons = vec![ui::DialogButton::new("Apply to all", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::DefaultView, ui::Dialog::new("Apply this view to all folders?".into(), body, buttons, 1, false));
    }

    /// All folders, confirmed: the view showing becomes the default and every saved view goes.
    pub(super) fn set_default_view(&mut self) {
        let v = match self.view_place() {
            Some(p) => self.look_to_keep(&p),
            None => self.explorer.look.clone(),
        };
        self.settings.set_default_view(&v);
        self.settings.views.clear();
        settings::save(&self.settings);
        if let Some(place) = self.view_place() {
            self.readopt_view(&place);
        }
        self.show_tab_toast("All folders now use this view", false);
        self.invalidate();
    }

    /// A column header: the same column flips the direction, another sorts by it, ascending. Kept in the place's
    /// view; the viewer's order (←/→, the strip) follows when it shows that folder.
    pub(super) fn sort_by_column(&mut self, field: crate::folder::SortField) {
        let s = self.explorer.look.sort;
        let to = if s.field == field { crate::folder::Sort { descending: !s.descending, ..s } } else { crate::folder::Sort { field, descending: false } };
        self.explorer.look.sort = to;
        self.explorer.look.xsort = None;
        self.store_view();
        self.explorer.resort(to, self.explorer.look.group);
        self.sort_toast(to);
        self.invalidate();
    }

    // --- Selection and opening ----------------------------------------------------------------------

    /// The cursor onto view row `vi`, selecting it alone; images open, other files cover the photo.
    pub(super) fn explorer_pick(&mut self, vi: usize) {
        let Some(r) = self.explorer.row(vi).cloned() else { return };
        // With the preview closed a pick only selects (double-click or Enter opens it, and the preview with it).
        if self.preview_closed() {
            let e = &mut self.explorer;
            e.cursor = Some(r.path.clone());
            e.anchor = Some(r.path.clone());
            e.selected = [explorer::norm(&r.path)].into();
            e.reveal = Some(vi);
            self.invalidate();
            return;
        }
        // A phone's file: copied to a temporary folder first, then opened (`on_fetched`).
        if r.is_device() && !r.is_folder() {
            let e = &mut self.explorer;
            e.cursor = Some(r.path.clone());
            e.anchor = Some(r.path.clone());
            e.selected = [explorer::norm(&r.path)].into();
            e.reveal = Some(vi);
            let parsing = r.path.to_string_lossy().into_owned();
            let dir = std::env::temp_dir().join(crate::tempfiles::DEVICE).join(format!("{:016x}", {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                r.path.parent().hash(&mut h);
                h.finish()
            }));
            let name = r.name.clone();
            let (stamp, size) = (r.stamp, r.size);
            let cached = dir.join(&name).exists();
            if !cached {
                self.show_tab_toast(format!("Copying {name} from the device\u{2026}"), false);
            }
            crate::fileops::spawn_reading(self.hwnd, false, move || {
                crate::fileops::Done::Fetched(crate::shellplace::fetch(&parsing, &name, &dir, stamp, size).map(|p| (PathBuf::from(parsing), p)))
            });
            self.invalidate();
            return;
        }
        let e = &mut self.explorer;
        e.cursor = Some(r.path.clone());
        e.anchor = Some(r.path.clone());
        e.selected = [explorer::norm(&r.path)].into();
        e.reveal = Some(vi);
        match r.kind {
            Kind::Image => self.open_file(r.path),
            // A folder covers the photo too: its glyph and name.
            Kind::Other | Kind::Folder => self.show_placeholder(r.path),
            Kind::Drive => {}
        }
        self.invalidate();
    }

    /// A click on a row: alone it picks the row; Ctrl adds or removes it; Shift selects from the anchor to it.
    pub(super) fn explorer_click(&mut self, vi: usize) {
        let (ctrl, shift) = unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) };
        self.explorer.focused = true;
        self.explorer_commit_fields();
        let Some(path) = self.explorer.row(vi).map(|r| r.path.clone()) else { return };
        if shift {
            self.explorer_select_range(vi, ctrl);
        } else if ctrl {
            let e = &mut self.explorer;
            let k = explorer::norm(&path);
            if !e.selected.remove(&k) {
                e.selected.insert(k);
            }
            e.cursor = Some(path.clone());
            e.anchor = Some(path);
            e.reveal = Some(vi);
            self.invalidate();
        } else {
            self.explorer_pick(vi);
        }
    }

    /// Selects from the anchor to view row `vi` (keeping what else was selected when `add`).
    fn explorer_select_range(&mut self, vi: usize, add: bool) {
        let e = &mut self.explorer;
        // From the cursor when there's no anchor (or it went); from here with neither.
        let a = [&e.anchor, &e.cursor].into_iter().flatten().find_map(|a| e.index_of(a)).unwrap_or(vi);
        e.anchor = e.row(a).map(|r| r.path.clone());
        if !add {
            e.selected.clear();
        }
        for i in a.min(vi)..=a.max(vi) {
            if let Some(r) = e.row(i) {
                let k = explorer::norm(&r.path);
                e.selected.insert(k);
            }
        }
        e.cursor = e.row(vi).map(|r| r.path.clone());
        e.reveal = Some(vi);
        self.invalidate();
    }

    pub(super) fn explorer_select_all(&mut self) {
        let e = &mut self.explorer;
        e.selected = e.view.iter().map(|&i| explorer::norm(&e.rows[i].path)).collect();
        self.invalidate();
    }

    /// Double-click (or Enter): a folder lists; a file Looker shows opens in a Looker View window of its own (in a
    /// viewer window's card, in this window's preview); any other file opens with Windows.
    pub(super) fn explorer_double_click(&mut self, vi: usize) {
        let Some(r) = self.explorer.row(vi).cloned() else { return };
        if r.is_folder() && self.columns_on() {
            self.explorer_pick(vi);
            self.column_right();
        } else if r.is_folder() {
            let place = self.row_place(&r);
            self.explorer_go(place, true);
        } else if let Some(with) = (matches!(r.kind, Kind::Other | Kind::Image) && !r.is_device() && self.explorer.place != Some(Place::RecycleBin)).then(|| self.opens_with(&r.path, r.kind == Kind::Image)).filter(|w| !matches!(w, Opens::Looker)) {
            // A file Looker doesn't show opens as in File Explorer: a program runs, a document
            // opens in its app; a shortcut to a folder goes there in Looker. So does one Looker shows whose type
            // another app is the default for (a .wav set to open in VEIL Transient), or that Settings > File types gives to an
            // app. The row is picked, the preview left be.
            let e = &mut self.explorer;
            e.cursor = Some(r.path.clone());
            e.anchor = Some(r.path.clone());
            e.selected = [explorer::norm(&r.path)].into();
            e.reveal = Some(vi);
            match crate::shellverbs::link_target(&r.path).filter(|t| crate::reach::is_dir(t) == Some(true)) {
                Some(dir) => self.explorer_go(Place::Folder(dir), true),
                None => {
                    match &with {
                        Opens::App(a) => self.open_in_app(&r.path, a),
                        _ => crate::shellverbs::open_default(self.hwnd, &r.path),
                    }
                    self.explorer.launch = Some((r.path.clone(), std::time::Instant::now()));
                    crate::trace::watch_burst();
                }
            }
            self.invalidate();
        } else if !self.view_only && r.kind == Kind::Image && !r.is_device() && self.explorer.place != Some(Place::RecycleBin) {
            // A new Looker View window each time, the whole window the file's; the explorer and its
            // preview are left as they are (a click previews). The row bursts as it opens, as a file Windows opens does.
            let e = &mut self.explorer;
            e.cursor = Some(r.path.clone());
            e.anchor = Some(r.path.clone());
            e.selected = [explorer::norm(&r.path)].into();
            e.reveal = Some(vi);
            // The burst first (it never showed), the window a moment later (`viewer_open_due`).
            self.explorer.launch = Some((r.path.clone(), std::time::Instant::now()));
            crate::trace::watch_burst();
            if crate::motion::enabled() {
                if let Some((earlier, _)) = self.viewer_due.replace((r.path.clone(), std::time::Instant::now())) {
                    self.open_viewer_window(earlier);
                }
                // Its device and decodes start now, on threads (the burst froze while the window was made).
                self.prepare_viewer_window(&r.path);
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_VIEWER_OPEN, VIEWER_OPEN_MS, None);
                }
            } else {
                self.open_viewer_window(r.path.clone());
            }
            self.invalidate();
        } else {
            // Browse mode stays as it is (it used to drop back to the card). A closed preview
            // opens again with it. (A viewer window's card, a phone's file, the Recycle Bin's.)
            self.reopen_preview();
            self.explorer_pick(vi);
        }
    }

    /// The Looker View window a row's double-click asked for, now its burst has had a moment (`TIMER_VIEWER_OPEN`).
    pub(super) fn viewer_open_due(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_VIEWER_OPEN);
        }
        if let Some((file, _)) = self.viewer_due.take() {
            self.open_viewer_window(file);
        }
    }

    /// The row's Looker View window has just been made (hidden, before the burst drew): the burst and the wait to
    /// show the window start now.
    pub(super) fn restart_launch_clock(&mut self) {
        let now = std::time::Instant::now();
        if let Some(l) = self.explorer.launch.as_mut() {
            l.1 = now;
        }
        if let Some(d) = self.viewer_due.as_mut() {
            d.1 = now;
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_VIEWER_OPEN, VIEWER_OPEN_MS, None);
            }
        }
        self.invalidate();
    }

    /// After each frame: the Looker View window asked for opens once its row's burst has shown for `VIEWER_OPEN_MS`.
    /// The burst's frames keep the message queue busy, which holds the timer off (it's only the fallback).
    pub(super) fn viewer_open_check(&mut self) {
        if self.viewer_due.as_ref().is_some_and(|(_, at)| at.elapsed().as_millis() as u32 >= VIEWER_OPEN_MS) {
            self.viewer_open_due();
        }
    }

    /// Up/Down: the cursor moves a row; a file under it opens. Shift extends the selection instead.
    pub(super) fn explorer_move(&mut self, delta: isize) {
        let n = self.explorer.view.len();
        if n == 0 {
            return;
        }
        let at = self.explorer.cursor.as_deref().and_then(|c| self.explorer.index_of(c));
        let i = match at {
            // The cursor's row went: the one that took its place, or the one before it.
            None => match self.explorer.gone_at {
                Some(g) => if delta > 0 { g.min(n - 1) } else { g.min(n).saturating_sub(1) },
                None => if delta > 0 { 0 } else { n - 1 },
            },
            Some(i) => (i as isize + delta).clamp(0, n as isize - 1) as usize,
        };
        if unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 } {
            self.explorer_select_range(i, false);
        } else {
            self.explorer_pick(i);
        }
    }

    /// Page Up / Page Down (Home / End while the explorer has the keys): the top or bottom of the list. Shift selects up
    /// to there.
    pub(super) fn explorer_jump(&mut self, last: bool) {
        let n = self.explorer.view.len();
        if n > 0 {
            let to = if last { n - 1 } else { 0 };
            if unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 } {
                self.explorer_select_range(to, false);
            } else {
                self.explorer_pick(to);
            }
        }
    }

    /// A letter or digit typed while the list has the keys starts the filter with it, in place of any filter text
    /// (no Ctrl+F needed). It jumped to the first row starting with it before, as File Explorer's
    /// type-ahead (2026-11-10). Once the filter has the keys, every character goes to it.
    pub(super) fn explorer_type_to_filter(&mut self, unit: u16) {
        self.explorer.filter.edit.select_all();
        self.explorer_focus_field(EField::Filter);
        self.explorer_char(unit);
    }

    /// Enter: list the folder under the cursor, or open its file. False when there's nothing to do.
    pub(super) fn explorer_enter(&mut self) -> bool {
        let Some(i) = self.explorer.cursor.as_deref().and_then(|c| self.explorer.index_of(c)) else { return false };
        self.explorer_double_click(i);
        true
    }

    /// Escape with the explorer's keys: a multiple selection goes first, then the explorer lets go of them.
    pub(super) fn explorer_escape(&mut self) -> bool {
        if self.explorer.row_drag.as_ref().is_some_and(|d| d.active) {
            self.explorer.row_drag = None;
            self.invalidate();
            return true;
        }
        if !self.explorer.focused {
            return false;
        }
        if self.explorer.selected.len() > 1 {
            let keep = self.explorer.cursor.clone();
            self.explorer.selected = keep.iter().map(|p| explorer::norm(p)).collect();
        } else {
            self.explorer.focused = false;
        }
        self.invalidate();
        true
    }

    /// "Open folder" from a folder's menu: open it in the viewer (its first image), as File > Open folder would.
    pub(super) fn open_folder(&mut self, folder: PathBuf) {
        self.reopen_preview();
        self.pending_folder = Some(folder.clone());
        self.pending_cover = None;
        self.list_folder_async(folder);
    }

    pub(super) fn scroll_explorer(&mut self, delta: f32) {
        let e = &mut self.explorer;
        let (now, _) = e.scroll_now();
        let target = e.anim.map_or(e.scroll, |(_, to, _)| to);
        // Details: four rows. A grid goes by its view's cells (one column of Explorer's List, which scrolls sideways);
        // Tiles and icons by `grid_wheel_step`, so bigger cells don't send a notch flying.
        let step = match &e.grid {
            Some(g) if g.across => g.line_len(),
            Some(g) => grid_wheel_step(g.line_len()),
            None => e.list_geom.map_or(super::explorer_view::row_h(), |(_, rh, _)| rh) * WHEEL_ITEMS,
        };
        let to = (target - delta / 120.0 * step).clamp(0.0, e.max_scroll.max(0.0));
        e.scroll = now;
        e.anim = Some((now, to, Instant::now()));
        self.invalidate();
    }

    pub(super) fn scroll_sidebar(&mut self, delta: f32) {
        let e = &mut self.explorer;
        let (now, _) = e.side_scroll_now();
        let target = e.side_anim.map_or(e.side_scroll, |(_, to, _)| to);
        let to = (target - delta / 120.0 * super::explorer_view::row_h() * WHEEL_ITEMS).clamp(0.0, e.side_max.max(0.0));
        e.side_scroll = now;
        e.side_anim = Some((now, to, Instant::now()));
        self.invalidate();
    }

    // --- Text boxes: the filter, an inline rename, the path ------------------------------------------

    /// The explorer's focused text box.
    pub(super) fn explorer_field_mut(&mut self) -> Option<&mut TextField> {
        let e = &mut self.explorer;
        match e.field? {
            EField::Filter => Some(&mut e.filter),
            EField::Rename => e.rename.as_mut().map(|(_, f)| f),
            EField::Path => e.path_edit.as_mut().map(|p| &mut p.field),
        }
    }

    /// The hit rect of the focused text box.
    pub(super) fn explorer_field_hit(&self) -> Option<Hit> {
        Some(match self.explorer.field? {
            EField::Filter => Hit::ExplorerFilter,
            EField::Rename => Hit::ExplorerRename,
            EField::Path => Hit::ExplorerPath,
        })
    }

    pub(super) fn explorer_focus_field(&mut self, f: EField) {
        // The other boxes end: a rename elsewhere commits, the path box closes (not the box taking the keys,
        // which may have just been opened).
        if f != EField::Rename && self.explorer.rename.is_some() {
            self.explorer_finish_rename(true);
        }
        if f != EField::Path && self.explorer.fade_path_edit() {
            self.invalidate();
        }
        if f == EField::Filter {
            self.filter_pop_reset();
        }
        self.explorer.field = Some(f);
        self.explorer.focused = true;
        self.set_ime(true);
        self.restart_caret();
    }

    /// Ctrl+F: the filter takes the keys (the explorer comes out if it's hidden), its text selected.
    pub(super) fn explorer_find(&mut self) {
        if self.viewer.current.is_none() && !self.home_explorer() {
            return;
        }
        if !self.settings.explorer_visible {
            self.toggle_explorer();
        }
        self.explorer.filter.edit.select_all();
        self.explorer_focus_field(EField::Filter);
    }

    /// The text box lets go of the keys (a rename commits, the path edit closes).
    pub(super) fn explorer_blur_field(&mut self) {
        if let Some(f) = self.explorer.field.take() {
            if f == EField::Filter {
                self.remember_filter();
            }
            self.set_ime(false);
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CARET);
            }
            self.invalidate();
        }
    }

    /// A press anywhere else ends what's being typed: a rename commits, the path edit closes.
    pub(super) fn explorer_commit_fields(&mut self) {
        if self.explorer.rename.is_some() {
            self.explorer_finish_rename(true);
        }
        if self.explorer.fade_path_edit() {
            self.invalidate();
        }
        if self.explorer.field.is_some() && self.explorer.field != Some(EField::Filter) {
            self.explorer.field = None;
        }
    }

    /// The filter's text changed: the rows it lets through.
    pub(super) fn explorer_filter_changed(&mut self) {
        self.filter_pop_reset();
        self.explorer.refilter();
        self.explorer.scroll = 0.0;
        self.explorer.anim = None;
        // In a search's results, what it looks for changing searches again once typing pauses (no Enter needed).
        if let Some(Place::Search(_, q)) = &self.explorer.place {
            let now = crate::search::Query::parse(&self.explorer.filter.edit.text());
            if !now.is_empty() && now != crate::search::Query::parse(q) {
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_RESEARCH, 450, None);
                }
            }
        }
        self.invalidate();
    }

    /// The pause after typing in a search's filter: search again for what it says now (in place: Back doesn't step
    /// through every pause).
    pub(super) fn research_due(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_RESEARCH);
        }
        let Some(Place::Search(root, q)) = self.explorer.place.clone() else { return };
        let text = self.explorer.filter.edit.text().trim().to_string();
        let now = crate::search::Query::parse(&text);
        if now.is_empty() || now == crate::search::Query::parse(&q) {
            return;
        }
        let edit = std::mem::replace(&mut self.explorer.filter.edit, crate::textedit::TextEdit::new(""));
        self.explorer_go(Place::Search(root, text), false);
        // The box keeps what's being typed, caret and all.
        self.explorer.filter.edit = edit;
        self.explorer.refilter();
        self.invalidate();
    }

    /// The filter box's own menu: under the box, its right edge the box's, so it comes out to the left.
    pub(super) fn box_filter_menu(&mut self) {
        if let Some(r) = self.hits.rect_of(Hit::ExplorerFilter) {
            self.open_filter_menu(r, true);
        }
    }

    /// The filter menu under a button: type, size and date modified to pick from, each writing its word into the filter.
    pub(super) fn filter_menu(&mut self, anchor: D2D_RECT_F) {
        self.open_filter_menu(anchor, false);
    }

    fn open_filter_menu(&mut self, anchor: D2D_RECT_F, leftward: bool) {
        if matches!(self.menu, Some((super::menus::MenuKind::FilterMenu, _))) {
            self.close_menu();
            return;
        }
        self.filter_field = Some(Box::new(TextField::new(TextEdit::new(""))));
        self.filter_types_shown = TYPES_STEP;
        crate::shellverbs::warm_type_names(self.folder_types().into_iter().map(|t| t.0).collect());
        let e = self.filter_menu_entries();
        let Some(g) = &self.gfx else { return };
        let room = self.menu_bounds_at(anchor);
        let menu = if leftward { crate::ui::Menu::below_end(g, e, anchor, room) } else { crate::ui::Menu::below(g, e, anchor, room) };
        self.menu = Some((super::menus::MenuKind::FilterMenu, menu));
        // Its search box has the keys: the caret's ticks (`blink_caret` draws while it's open).
        self.restart_caret();
        self.hide_tooltip();
        self.invalidate();
    }

    /// A right-click on a filter button: the whole filter emptied, said in a toast. Nothing to
    /// clear, nothing happens.
    pub(super) fn clear_filter_with_toast(&mut self) {
        if self.explorer.filter.edit.text().trim().is_empty() {
            return;
        }
        self.explorer.filter.edit.clear();
        self.explorer_filter_changed();
        self.show_tab_toast("Filter cleared", false);
    }

    /// Looker View's toolbar Filter: the same menu under its button, the file list open or not.
    /// The filter is the explorer's, so with the list put away it's sent to the photo's folder first (where it would
    /// open), else the filter wouldn't narrow what the viewer steps through.
    pub(super) fn toolbar_filter_menu(&mut self) {
        if matches!(self.menu, Some((super::menus::MenuKind::FilterMenu, _))) {
            self.close_menu();
            return;
        }
        if let Some(folder) = self.viewer.listing.as_ref().map(|l| l.folder.clone()) {
            if self.explorer.folder().is_none_or(|f| !explorer::same_path(&f, &folder)) {
                self.explorer.photo_folder = Some(folder.clone());
                self.explorer_go(Place::Folder(folder), true);
            }
        }
        if let Some(r) = self.hits.rect_of(Hit::Tool(super::Tool::Filter)) {
            self.filter_menu(r);
        }
    }

    /// The filter menu's Type rows: every type in the folder showing (all its rows, whatever the
    /// filter lets through) with how many of each, most first; a type the filter names that isn't here any more
    /// stays (0) so it can be taken out. A pick names its type by its place in this list.
    pub(super) fn folder_types(&self) -> Vec<(String, usize)> {
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for r in &self.explorer.rows {
            *counts.entry(explorer::type_key(r)).or_default() += 1;
        }
        for t in explorer::filter_terms(&self.explorer.filter.edit.text()) {
            if let Term::Field(SearchField::Ext, v) = t {
                counts.entry(v.trim_start_matches('.').to_string()).or_default();
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(250);
        out
    }

    /// The funnel's rows, ticked from the filter as it reads now (made again after each pick: the menu stays open).
    /// A search box on top; typed into, the rows below are what it finds among the types, sizes
    /// and dates. The Type list shows `filter_types_shown` of the folder's types (the most common; ticked ones
    /// always), then Show more: Windows' names and icons are looked up only for the rows shown (all 92 of a big
    /// Downloads folder held the first open 88 ms).
    pub(super) fn filter_menu_entries(&self) -> Vec<crate::ui::Entry<super::menus::Action>> {
        use super::menus::Action;
        use crate::rowfilter::{DATES, SIZES};
        use crate::ui::{Entry, MenuItem};
        let terms = explorer::filter_terms(&self.explorer.filter.edit.text());
        let have = |f: SearchField, w: &str| terms.iter().any(|t| matches!(t, Term::Field(g, v) if *g == f && v == w));
        let ticked = |key: &str| terms.iter().any(|t| matches!(t, Term::Field(SearchField::Ext, v) if v.trim_start_matches('.') == key));
        let tick = |action: Action, label: &str, on: bool| Entry::Item(MenuItem { icon: None, tint: None, action, glyph: None, label: label.into(), accel: None, check: Some(on), enabled: true, current: false });
        let note = |label: &str| Entry::Item(MenuItem { icon: None, tint: None, action: Action::FilterTerm(0, u8::MAX), glyph: None, label: label.into(), accel: None, check: None, enabled: false, current: false });
        let type_row = |i: usize, key: &str, n: usize| {
            let (icon, glyph) = match key {
                "folder" => (Some(crate::shell_icons::Kind::Folder), None),
                "drive" => (None, Some(0xEDA2)),
                _ => (Some(super::explorer_view::file_icon_of(std::path::Path::new(&format!("x.{key}")), true)), None),
            };
            Entry::Item(MenuItem { icon, tint: None, action: Action::FilterTerm(0, i as u8), glyph, label: crate::shellverbs::type_name(key), accel: Some(count_text(n)), check: Some(ticked(key)), enabled: true, current: false })
        };
        // The first `shown` (and any ticked further down), then Show more with how many are left.
        let limited = |found: Vec<(usize, String, usize)>| -> Vec<Entry<Action>> {
            let shown = self.filter_types_shown.max(TYPES_STEP);
            let mut rows = Vec::new();
            let mut left = 0;
            for (k, (i, key, n)) in found.iter().enumerate() {
                if k < shown || ticked(key) {
                    rows.push(type_row(*i, key, *n));
                } else {
                    left += 1;
                }
            }
            if left > 0 {
                rows.push(Entry::Item(MenuItem { icon: None, tint: None, action: Action::FilterTypesMore, glyph: Some(0xE70D), label: "Show more".into(), accel: Some(count_text(left)), check: None, enabled: true, current: false }));
            }
            rows
        };
        let mut types = self.folder_types();
        // Open already: its rows stay where they are, or files arriving would slide another type under the pointer.
        if matches!(self.menu, Some((super::menus::MenuKind::FilterMenu, _))) {
            keep_places(&mut types, &self.filter_type_keys.borrow());
        }
        let all: Vec<(usize, String, usize)> = types.into_iter().enumerate().map(|(i, (k, n))| (i, k, n)).collect();
        // A pick goes by what the menu showed, not by what the folder has by then.
        *self.filter_type_keys.borrow_mut() = all.iter().map(|t| t.1.clone()).collect();
        let any = terms.iter().any(|t| matches!(t, Term::Field(f, _) if f.of_row()));
        let typed = self.filter_menu_text();
        let mut e = vec![Entry::Field(typed.clone(), "Search types, sizes and dates".into())];
        let q = typed.trim().to_lowercase();
        if q.is_empty() {
            let mut types = limited(all);
            if types.is_empty() {
                types.push(note("Nothing in this folder"));
            }
            let sizes = SIZES.iter().enumerate().map(|(i, (w, label, ..))| tick(Action::FilterTerm(1, i as u8), label, have(SearchField::Size, w))).collect();
            let dates = DATES.iter().enumerate().map(|(i, (w, label))| tick(Action::FilterTerm(2, i as u8), label, have(SearchField::Modified, w))).collect();
            e.extend([
                Entry::Sub(Some(0xE7C3), "Type".into(), types),
                Entry::Sub(Some(0xE9D9), "Size".into(), sizes),
                Entry::Sub(Some(0xE787), "Date modified".into(), dates),
            ]);
        } else {
            // What the words find: types by Windows' name or extension, sizes and dates by their labels.
            let hit = |s: &str| s.to_lowercase().contains(&q);
            let types: Vec<(usize, String, usize)> = all.into_iter().filter(|(_, k, _)| hit(k) || hit(&crate::shellverbs::type_name(k))).collect();
            let sizes: Vec<Entry<Action>> = SIZES.iter().enumerate().filter(|(_, (_, label, ..))| hit(label)).map(|(i, (w, label, ..))| tick(Action::FilterTerm(1, i as u8), label, have(SearchField::Size, w))).collect();
            let dates: Vec<Entry<Action>> = DATES.iter().enumerate().filter(|(_, (_, label))| hit(label)).map(|(i, (w, label))| tick(Action::FilterTerm(2, i as u8), label, have(SearchField::Modified, w))).collect();
            if types.is_empty() && sizes.is_empty() && dates.is_empty() {
                e.push(note("Nothing matches"));
            }
            for (head, rows) in [("Type", limited(types)), ("Size", sizes), ("Date modified", dates)] {
                if !rows.is_empty() {
                    e.push(Entry::Heading(head.into()));
                    e.extend(rows);
                }
            }
        }
        e.extend([Entry::Separator, super::explorer_ops::item(Action::ClearFilterTerms, 0xE894, "Clear these filters", None, any)]);
        // Words typed into the box too (from the file list, maybe put away since): a way to clear them all, so the
        // toolbar's lit Filter can always be turned off from here.
        let text = self.explorer.filter.edit.text();
        if !without_field(&text, None).is_empty() {
            let shown: String = text.trim().chars().take(32).collect();
            let label = format!("Clear \u{201C}{shown}\u{201D}{}", if text.trim().chars().count() > 32 { "\u{2026}" } else { "" });
            e.push(super::explorer_ops::item(Action::ClearFilterAll, 0xE894, &label, None, true));
        }
        e
    }

    /// A filter menu pick: its word into the filter (picked again: taken out). Types add up (MP4 and PNG: either;
    /// 2026-11-23 for the kinds they replaced); a size or date replaces that field's.
    pub(super) fn filter_term(&mut self, field: u8, i: u8) {
        use crate::rowfilter::{DATES, SIZES};
        let (f, w): (SearchField, Option<String>) = match field {
            0 => (SearchField::Ext, self.filter_type_keys.borrow().get(i as usize).cloned()),
            1 => (SearchField::Size, SIZES.get(i as usize).map(|k| k.0.to_string())),
            _ => (SearchField::Modified, DATES.get(i as usize).map(|k| k.0.to_string())),
        };
        let Some(w) = w else { return };
        let w = w.as_str();
        let text = self.explorer.filter.edit.text();
        let same = |g: &SearchField, v: &str| *g == f && (v == w || (f == SearchField::Ext && v.trim_start_matches('.') == w));
        let had = explorer::filter_terms(&text).iter().any(|t| matches!(t, Term::Field(g, v) if same(g, v)));
        let mut words: Vec<String> = if f == SearchField::Ext {
            // Only this kind's word out (any spelling of it), the others kept.
            text.split_whitespace().filter(|word| !matches!(explorer::filter_terms(word).first(), Some(Term::Field(g, v)) if same(g, v))).map(String::from).collect()
        } else {
            without_field(&text, Some(f))
        };
        if !had {
            words.push(format!("{}:{w}", f.word()));
        }
        self.set_filter_text(words.join(" "));
    }

    /// Clear these filters: size, date modified, type and kind words out of the filter.
    pub(super) fn clear_filter_terms(&mut self) {
        let words = without_field(&self.explorer.filter.edit.text(), None);
        self.set_filter_text(words.join(" "));
    }

    fn set_filter_text(&mut self, text: String) {
        let mut edit = crate::textedit::TextEdit::new(&text);
        let n = edit.units().len();
        edit.select(n, n);
        self.explorer.filter.edit = edit;
        self.explorer_filter_changed();
    }

    /// Keys while one of the explorer's boxes has them. True when used.
    pub(super) fn explorer_field_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        let Some(f) = self.explorer.field else { return false };
        if f == EField::Filter && self.filter_pop_key(vk) {
            return true;
        }
        match (f, vk) {
            (EField::Filter, VK_ESCAPE) => {
                if self.explorer.filter.edit.units().is_empty() {
                    self.explorer_blur_field();
                } else {
                    self.remember_filter();
                    self.explorer.filter.edit.clear();
                    self.explorer_filter_changed();
                }
            }
            // Pro only, with Settings > Explorer's switch on. Free Looker's Enter is the plain one below, no Pro offer
            // (it popped the offer up).
            (EField::Filter, VK_RETURN) if !self.explorer.filter.edit.units().is_empty() && self.searchable_root().is_some() && self.settings.enter_searches => {
                self.explorer_blur_field();
                self.explorer_search();
            }
            (EField::Filter, VK_RETURN) => {
                self.explorer_blur_field();
                if !self.explorer_enter() {
                    if let Some(vi) = (!self.explorer.view.is_empty()).then_some(0) {
                        self.explorer_double_click(vi);
                    }
                }
            }
            (EField::Filter, VK_UP | VK_DOWN) => {
                self.explorer_arrow(vk);
            }
            (EField::Rename, VK_ESCAPE) => self.explorer_finish_rename(false),
            (EField::Rename, VK_RETURN) => self.explorer_finish_rename(true),
            (EField::Path, VK_ESCAPE) => self.close_popup(),
            (EField::Path, VK_RETURN) => self.popup_go(),
            (EField::Path, VK_UP) => self.popup_move(-1),
            (EField::Path, VK_DOWN) => self.popup_move(1),
            (EField::Path, VK_TAB) => self.popup_step_in(),
            _ => {
                let before = self.explorer_field_mut().map(|t| t.edit.text());
                let used = self.field_key(vk, shift, ctrl);
                if self.explorer_field_mut().map(|t| t.edit.text()) != before {
                    match f {
                        EField::Filter => self.explorer_filter_changed(),
                        EField::Path => self.popup_typed(),
                        EField::Rename => {}
                    }
                }
                return used;
            }
        }
        self.invalidate();
        true
    }

    /// A typed character for the explorer's box.
    pub(super) fn explorer_char(&mut self, unit: u16) {
        let field = self.explorer.field;
        let Some(t) = self.explorer_field_mut() else { return };
        t.edit.type_unit(unit);
        match field {
            Some(EField::Filter) => self.explorer_filter_changed(),
            Some(EField::Path) => self.popup_typed(),
            _ => {}
        }
        self.restart_caret();
    }

    /// A click on the breadcrumbs: they turn into a text box with the path in it, selected (`draw_crumbs`).
    pub(super) fn explorer_edit_path(&mut self) {
        let Some(area) = self.hits.rect_of(Hit::CrumbArea) else { return };
        let Some(place) = self.explorer.place.clone() else { return };
        self.close_menu();
        let mut edit = TextEdit::new(&explorer::box_text(&place));
        edit.select_all();
        self.explorer.path_edit = Some(CrumbPopup { inline: true, ..CrumbPopup::new(edit, area) });
        // Under it, what a right-click on the last crumb shows.
        match place {
            Place::Folder(f) => self.popup_list(Some(f)),
            Place::Computer => self.popup_list(None),
            _ => {}
        }
        self.explorer_focus_field(EField::Path);
        self.hide_tooltip();
        self.invalidate();
    }

    /// The popup for crumb `i` (a right-click on it or its chevron): peeks into that folder without leaving
    /// the one showing.
    pub(super) fn crumb_popup(&mut self, i: usize, anchor: D2D_RECT_F) {
        let Some(place) = self.explorer.place.clone() else { return };
        // Under the row's highlight, also from a chevron, which is shorter.
        let anchor = D2D_RECT_F { bottom: self.hits.rect_of(Hit::CrumbArea).map_or(anchor.bottom, |r| r.bottom), ..anchor };
        match explorer::crumbs(&place).get(i) {
            Some(Place::Folder(f)) => self.open_popup(Some(f.clone()), anchor),
            Some(Place::Computer) => self.open_popup(None, anchor),
            _ => return,
        }
        if let Some(pp) = &mut self.explorer.path_edit {
            pp.crumb = Some(i);
        }
    }

    fn open_popup(&mut self, dir: Option<PathBuf>, anchor: D2D_RECT_F) {
        self.close_menu();
        let text = dir.as_ref().map(|d| format!("{}\\", d.to_string_lossy().trim_end_matches('\\'))).unwrap_or_default();
        let mut edit = TextEdit::new(&text);
        edit.select_all();
        self.explorer.path_edit = Some(CrumbPopup::new(edit, anchor));
        self.popup_list(dir);
        self.explorer_focus_field(EField::Path);
    }

    pub(super) fn close_popup(&mut self) {
        if self.explorer.fade_path_edit() {
            self.explorer_blur_field();
            self.invalidate();
        }
    }

    /// Lists a folder for the popup (This PC: the drives, at once).
    fn popup_list(&mut self, dir: Option<PathBuf>) {
        let Some(pp) = &mut self.explorer.path_edit else { return };
        pp.serial += 1;
        pp.listed = dir.clone();
        pp.pending = dir.is_some();
        pp.entries.clear();
        pp.icons.clear();
        pp.shown.clear();
        pp.cursor = None;
        pp.scroll = 0.0;
        pp.glide = None;
        match dir {
            None => {
                let drives = self.explorer.places.as_ref().map(|(_, d)| d.clone()).unwrap_or_else(explorer::drives);
                if let Some(pp) = &mut self.explorer.path_edit {
                    pp.entries = drives.into_iter().filter(|d| !d.is_device()).map(|d| (d.path, true)).collect();
                    pp.icons = vec![None; pp.entries.len()];
                }
                self.popup_filter();
            }
            Some(d) => {
                let serial = pp.serial;
                let hwnd = self.hwnd.0 as isize;
                // In the order, grouping and files the folder shows in the list (its saved view, else the default).
                let view = self.view_for(&Place::Folder(d.clone()));
                std::thread::Builder::new()
                    .name("popup".into())
                    .spawn(move || {
                        let popup = if explorer::is_server(&d) {
                            explorer::entries(&d).0.into_iter().map(|p| (p, true, crate::shell_icons::Kind::Folder)).collect()
                        } else {
                            let mut rows = explorer::list(&Place::Folder(d.clone()), view.sort, view.group, &[], false);
                            if !view.other_files {
                                rows.retain(|r| r.kind != Kind::Other);
                            }
                            if let Some((c, desc)) = view.xsort {
                                sort_by_column(&mut rows, c, desc, view.group, |_| None);
                            }
                            rows.into_iter()
                                .map(|r| {
                                    let icon = if r.is_folder() { super::explorer_view::row_icon(&r) } else { super::explorer_view::file_icon(&r) };
                                    let dir = r.is_folder();
                                    (r.path, dir, icon)
                                })
                                .collect()
                        };
                        let ptr = Box::into_raw(Box::new(Subfolders { of: SubFor::Popup(serial, d), children: Vec::new(), popup }));
                        unsafe {
                            if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_SUBFOLDERS, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                                drop(Box::from_raw(ptr));
                            }
                        }
                    })
                    .ok();
            }
        }
        self.invalidate();
    }

    /// The typed text changed: the folder it names lists (if it isn't already), the rest filters it.
    fn popup_typed(&mut self) {
        let Some(pp) = &mut self.explorer.path_edit else { return };
        pp.edited = true;
        let Some(pp) = &self.explorer.path_edit else { return };
        let (dir, _) = crate::address::typed(&pp.field.edit.text(), self.typed_base().as_deref());
        let want = (!dir.is_empty()).then(|| PathBuf::from(&dir));
        let same = pp.serial > 0 && match (&want, &pp.listed) {
            (Some(a), Some(b)) => explorer::same_path(a, b),
            (None, None) => true,
            _ => false,
        };
        // A network folder is listed without asking first (its listing thread finds out); a local one only if it's
        // there, else nothing shows.
        if !same && want.as_ref().is_none_or(|d| explorer::on_network(d) || d.is_dir()) {
            self.popup_list(want);
        } else {
            self.popup_filter();
        }
    }

    /// Which entries the text after the last separator lets through (all of them when nothing's typed); the
    /// cursor goes to the first match.
    fn popup_filter(&mut self) {
        let base = self.typed_base();
        let Some(pp) = &mut self.explorer.path_edit else { return };
        let (dir, rest) = crate::address::typed(&pp.field.edit.text(), base.as_deref());
        // (The breadcrumbs' box untouched: its whole path is the folder that's listed.)
        let rest = if pp.inline && !pp.edited { String::new() } else { rest.to_lowercase() };
        // A folder typed that isn't there: what's in the last one isn't in it.
        let here = !pp.edited || pp.listed.as_ref().map_or(dir.is_empty(), |l| explorer::same_path(l, Path::new(&dir)));
        pp.shown = (0..pp.entries.len()).filter(|&i| here && (rest.is_empty() || explorer::folder_name(&pp.entries[i].0).to_lowercase().contains(&rest))).collect();
        // The name itself first, then names that start with it.
        if !rest.is_empty() {
            let entries = &pp.entries;
            pp.shown.sort_by_key(|&i| {
                let name = explorer::folder_name(&entries[i].0).to_lowercase();
                (name != rest, !name.starts_with(&rest))
            });
        }
        // (In the breadcrumbs' box Enter goes where the text says; the list is only what it could be.)
        pp.cursor = (!pp.inline && !rest.is_empty() && !pp.shown.is_empty()).then_some(0);
        pp.scroll = 0.0;
        pp.glide = None;
        self.invalidate();
    }

    pub(super) fn popup_move(&mut self, d: isize) {
        let Some(pp) = &mut self.explorer.path_edit else { return };
        let n = pp.shown.len();
        if n == 0 {
            return;
        }
        let i = match pp.cursor {
            None => if d > 0 { 0 } else { n - 1 },
            Some(c) => (c as isize + d).clamp(0, n as isize - 1) as usize,
        };
        pp.cursor = Some(i);
        // Kept in view.
        let row = super::explorer_view::popup_row();
        let view = (pp.list.bottom - pp.list.top).max(row);
        let (top, bottom) = (i as f32 * row, i as f32 * row + row + 2.0 * super::explorer_view::POPUP_PAD);
        if top < pp.scroll {
            pp.scroll = top;
            pp.glide = None;
        } else if bottom > pp.scroll + view {
            pp.scroll = bottom - view;
            pp.glide = None;
        }
        self.invalidate();
    }

    /// Enter: the row under the cursor (a folder lists, a photo lists its folder with it picked), else the
    /// typed path.
    pub(super) fn popup_go(&mut self) {
        let pick = self.explorer.path_edit.as_ref().and_then(|pp| pp.cursor.and_then(|c| pp.shown.get(c)).map(|&i| pp.entries[i].clone()));
        if let Some((p, dir)) = pick {
            return self.popup_open(p, Some(dir));
        }
        let Some(pp) = self.explorer.path_edit.as_ref().filter(|p| p.inline) else { return self.explorer_go_typed_path() };
        if !pp.edited {
            return self.close_popup();
        }
        // Half a name typed: the first folder or file it could be.
        let (dir, rest) = crate::address::typed(&pp.field.edit.text(), self.typed_base().as_deref());
        let of_it = !rest.is_empty() && pp.listed.as_ref().map_or(dir.is_empty(), |l| explorer::same_path(l, Path::new(&dir)));
        let first = pp.shown.first().filter(|_| of_it).map(|&i| pp.entries[i].clone());
        match first {
            Some((p, dir)) if crate::address::resolve(&pp.field.edit.text(), self.typed_base().as_deref()).is_none() => self.popup_open(p, Some(dir)),
            _ => self.explorer_go_typed_path(),
        }
    }

    /// A row of the popup was clicked.
    pub(super) fn popup_pick(&mut self, row: usize) {
        let pick = self.explorer.path_edit.as_ref().and_then(|pp| pp.shown.get(row).map(|&i| pp.entries[i].clone()));
        if let Some((p, dir)) = pick {
            self.popup_open(p, Some(dir));
        }
    }

    /// Goes to `p`; `dir`: whether it's a folder, when that's known (no answer from its computer: by its name).
    fn popup_open(&mut self, p: PathBuf, dir: Option<bool>) {
        self.close_popup();
        if dir.or_else(|| crate::reach::is_dir(&p)).unwrap_or_else(|| !crate::format::is_supported(&p)) {
            self.explorer_go(Place::Folder(p), true);
        } else if let Some(dir) = p.parent().map(Path::to_path_buf) {
            self.explorer_go(Place::Folder(dir), true);
            self.explorer.came_from = Some(p.clone());
            match self.opens_with(&p, crate::format::is_supported(&p)) {
                Opens::Looker => self.open_file(p),
                Opens::Windows => crate::shellverbs::open_default(self.hwnd, &p),
                Opens::App(a) => self.open_in_app(&p, &a),
            }
        }
    }

    /// Tab: into the folder under the cursor (its path typed in, listed).
    pub(super) fn popup_step_in(&mut self) {
        let pick = self.explorer.path_edit.as_ref().and_then(|pp| pp.cursor.or((pp.inline && pp.edited).then_some(0)).and_then(|c| pp.shown.get(c)).map(|&i| pp.entries[i].clone()));
        if let Some((p, true)) = pick {
            self.popup_set_text(&format!("{}\\", p.to_string_lossy().trim_end_matches('\\')));
        }
    }

    /// The popup's Up: the listed folder's parent (from a drive, This PC).
    pub(super) fn popup_up(&mut self) {
        let Some(pp) = &self.explorer.path_edit else { return };
        let text = match pp.listed.as_ref().and_then(|d| d.parent()) {
            Some(parent) => format!("{}\\", parent.to_string_lossy().trim_end_matches('\\')),
            None => String::new(),
        };
        self.popup_set_text(&text);
    }

    fn popup_set_text(&mut self, text: &str) {
        if let Some(pp) = &mut self.explorer.path_edit {
            let mut edit = TextEdit::new(text);
            let n = edit.units().len();
            edit.select(n, n);
            pp.field = TextField::new(edit);
        }
        self.popup_typed();
        self.explorer.field = Some(EField::Path);
        self.restart_caret();
    }

    pub(super) fn popup_clear(&mut self) {
        self.popup_set_text("");
    }

    /// A press on the popup's scrollbar: on the thumb it holds where it was taken, elsewhere the thumb's middle jumps
    /// there; then it follows the pointer.
    pub(super) fn popup_thumb_press(&mut self, y: f32) {
        let Some(pp) = &mut self.explorer.path_edit else { return };
        let Some((_, top, h)) = pp.thumb() else { return };
        pp.thumb_drag = Some(if y >= top && y < top + h { y - top } else { h / 2.0 });
        self.popup_thumb_move(y);
    }

    pub(super) fn popup_thumb_move(&mut self, y: f32) {
        let Some(pp) = &mut self.explorer.path_edit else { return };
        let (Some(held), Some((track, _, h))) = (pp.thumb_drag, pp.thumb()) else { return };
        let travel = (track.bottom - track.top - h).max(1.0);
        pp.scroll = ((y - held - track.top) / travel).clamp(0.0, 1.0) * pp.max_scroll;
        pp.glide = None;
        self.invalidate();
    }

    pub(super) fn popup_thumb_up(&mut self) {
        if self.explorer.path_edit.as_mut().and_then(|pp| pp.thumb_drag.take()).is_some() {
            self.invalidate();
        }
    }

    /// The popup's bottom edge, dragged: how tall it gets, kept for the next one (`Settings::popup_height`).
    pub(super) fn popup_edge_press(&mut self, y: f32) {
        if let Some(pp) = &mut self.explorer.path_edit {
            pp.edge_drag = Some((y, pp.list.bottom - pp.list.top, false));
            pp.grow = None;
        }
    }

    pub(super) fn popup_edge_move(&mut self, y: f32) {
        let was = self.settings.popup_height;
        let Some(pp) = &mut self.explorer.path_edit else { return };
        let Some((from, h, moved)) = &mut pp.edge_drag else { return };
        *moved |= (y - *from).abs() >= 2.0;
        if !*moved {
            return;
        }
        let view = super::explorer_view::popup_view;
        let want = (*h + y - *from).clamp(view(3), pp.fit.max(view(3)));
        // Pulled past a short folder's last row: that asks for no less than before.
        let short = want >= view(pp.shown.len().max(1));
        let old = if was > 0.0 { was } else { view(super::explorer_view::POPUP_ROWS) };
        self.settings.popup_height = if short { want.max(old) } else { want };
        self.invalidate();
    }

    pub(super) fn popup_edge_up(&mut self) {
        if let Some((_, _, moved)) = self.explorer.path_edit.as_mut().and_then(|pp| pp.edge_drag.take()) {
            if moved {
                self.settings.popup_height = self.settings.popup_height.round();
                crate::settings::save(&self.settings);
            }
            self.invalidate();
        }
    }

    /// A double-click on the edge: the default height again, gliding there.
    pub(super) fn popup_edge_reset(&mut self) {
        if let Some(pp) = &mut self.explorer.path_edit {
            pp.grow = Some((Instant::now(), pp.list.bottom - pp.list.top));
        }
        if self.settings.popup_height != 0.0 {
            self.settings.popup_height = 0.0;
            crate::settings::save(&self.settings);
        }
        self.invalidate();
    }

    pub(super) fn scroll_popup(&mut self, delta: f32) {
        if let Some(pp) = &mut self.explorer.path_edit {
            let by = -delta / 120.0 * super::explorer_view::popup_row() * WHEEL_ITEMS;
            crate::motion::glide_by(&mut pp.glide, &mut pp.scroll, by, pp.max_scroll);
            self.invalidate();
        }
    }

    /// The folder showing, which what's typed in the popup is relative to.
    fn typed_base(&self) -> Option<PathBuf> {
        match &self.explorer.place {
            Some(Place::Folder(f)) => Some(f.clone()),
            _ => None,
        }
    }

    /// Enter with no row under the cursor: where File Explorer's address bar would go (`address.rs`). A folder shows, a
    /// file opens, a web address or a program starts; what only File Explorer can show opens there.
    fn explorer_go_typed_path(&mut self) {
        use crate::address::Target;
        let text = self.explorer.path_edit.as_ref().map(|p| p.field.edit.text()).unwrap_or_default();
        let base = self.typed_base();
        let Some(target) = crate::address::resolve(&text, base.as_deref()) else {
            return self.show_tab_toast(&format!("Couldn't find \u{201c}{}\u{201d}", text.trim()), false);
        };
        match target {
            Target::Path(p) if explorer::is_server(&p) => {
                self.close_popup();
                self.explorer_go(Place::Folder(p), true);
            }
            Target::Path(p) => self.popup_open(p, None),
            Target::Computer => {
                self.close_popup();
                self.explorer_go(Place::Computer, true);
            }
            Target::RecycleBin => {
                self.close_popup();
                self.explorer_go(Place::RecycleBin, true);
            }
            Target::FileExplorer(name) => {
                self.close_popup();
                let _ = std::thread::Builder::new().name("file-explorer".into()).spawn(move || crate::shellverbs::open_in_file_explorer(Some(Path::new(&name))));
            }
            Target::Link(url) => {
                self.close_popup();
                if !super::page::shell_open(&url) {
                    self.show_tab_toast(&format!("No app could open \u{201c}{url}\u{201d}"), false);
                }
            }
            Target::Run(program, args) => {
                self.close_popup();
                crate::shellverbs::run_program(self.hwnd, program, args, base);
            }
        }
    }

    // --- Sidebar ------------------------------------------------------------------------------------

    /// The sidebar's rows this frame: section headings, then their places, open tree nodes' children
    /// indented under them.
    pub(super) fn sidebar_items(&mut self) -> std::rc::Rc<Vec<SideItem>> {
        // Kept while nothing it reads changed (it was built again two or three times a frame: ~27 µs each with a
        // plain sidebar, more with folders open in it).
        let key = {
            use std::hash::{Hash, Hasher};
            let s = &self.settings;
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (self.explorer.side_gen, self.explorer.net_searching, self.explorer.tags.version()).hash(&mut h);
            (&s.sidebar_order, &s.tag_orders, &s.sidebar_hidden, &s.sidebar_added, s.history_len).hash(&mut h);
            // Their bytes (a Path hashes component by component, a few times slower).
            for p in [&s.bookmarks, &s.visited] {
                p.len().hash(&mut h);
                p.iter().for_each(|p| p.as_os_str().as_encoded_bytes().hash(&mut h));
            }
            (&s.cloud_order, &s.places_order, &s.storage_order, &s.network_order).hash(&mut h);
            h.finish()
        };
        if let Some((k, items)) = &self.explorer.side_cache {
            if *k == key {
                return items.clone();
            }
        }
        let items = std::rc::Rc::new(self.build_sidebar_items());
        self.explorer.side_cache = Some((key, items.clone()));
        items
    }

    fn build_sidebar_items(&mut self) -> Vec<SideItem> {
        let mut out = Vec::new();
        let heading = |sec: SideSection, label: &str, glyph: u16| SideItem { depth: 0, glyph, tint: None, label: label.into(), target: SideTarget::Header(sec), node: None, expanded: false };
        for sec in self.settings.sidebar_order.clone() {
            match sec {
                SideSection::Bookmarks => {
                    out.push(heading(sec, "Bookmarks", 0xE718));
                    if self.settings.bookmarks.is_empty() {
                        out.push(SideItem { depth: 1, glyph: 0, tint: None, label: "Pin folders with the bookmark button".into(), target: SideTarget::Hint, node: None, expanded: false });
                    }
                    let bookmarks = self.settings.bookmarks.clone();
                    for b in bookmarks {
                        if explorer::is_bin_target(&b) {
                            out.push(SideItem { depth: 1, glyph: 0xE74D, tint: None, label: explorer::RECYCLE_BIN_NAME.into(), target: SideTarget::Place(Place::RecycleBin), node: None, expanded: false });
                        } else {
                            self.push_tree(&mut out, "b", &b, explorer::folder_name(&b), 0xE8B7, 1);
                        }
                    }
                }
                SideSection::Favourites => {
                    self.read_tagged();
                    let tagged = self.explorer.tags.in_collection(Collection::Favourites);
                    out.push(heading(sec, sec_name(sec), 0xE734));
                    if tagged.is_empty() {
                        out.push(SideItem { depth: 1, glyph: 0, tint: None, label: "Nothing in your favourites yet".into(), target: SideTarget::Hint, node: None, expanded: false });
                        continue;
                    }
                    // Everything in it, files too, as a list; then its folders, opening into trees.
                    let from = out.len();
                    out.push(SideItem { depth: 1, glyph: 0xE735, tint: Some(0xF2C94C), label: "All favourites".into(), target: SideTarget::Place(Place::Collection(Collection::Favourites)), node: None, expanded: false });
                    for (name, p) in self.tagged_folders(tagged) {
                        self.push_tree(&mut out, sec.key(), &p, name, 0xE8B7, 1);
                    }
                    order_entries(&mut out, from, &self.settings.tag_orders[0]);
                }
                // A row for each colour in use: its list, and under it its folders, as a folder's.
                SideSection::Colours => {
                    self.read_tagged();
                    let mut head = Some(heading(sec, sec_name(sec), 0xE8EC));
                    let from = out.len() + 1;
                    for (i, (name, tint)) in explorer::COLOURS.into_iter().enumerate() {
                        let c = Collection::Colour(i as u8);
                        let tagged = self.explorer.tags.in_collection(c);
                        if tagged.is_empty() {
                            continue;
                        }
                        out.extend(head.take());
                        let folders = self.tagged_folders(tagged);
                        let key = format!("{COLOUR_NODE}{i}");
                        let expanded = !folders.is_empty() && self.explorer.expanded.contains(&key);
                        out.push(SideItem { depth: 1, glyph: 0xEA3B, tint: Some(tint), label: name.into(), target: SideTarget::Place(Place::Collection(c)), node: (!folders.is_empty()).then(|| key.clone()), expanded });
                        if expanded {
                            for (name, p) in folders {
                                self.push_tree(&mut out, &key, &p, name, 0xE8B7, 2);
                            }
                        }
                    }
                    order_entries(&mut out, from, &self.settings.tag_orders[1]);
                }
                SideSection::History => {
                    if !self.settings.visited.is_empty() {
                        out.push(heading(sec, "History", 0xE81C));
                        let visited: Vec<PathBuf> = self.settings.visited.iter().take(self.settings.history_len).cloned().collect();
                        for v in visited {
                            self.push_tree(&mut out, "h", &v, explorer::folder_name(&v), 0xE8B7, 1);
                        }
                    }
                }
                SideSection::Cloud => {
                    // The cloud services' folders, as Explorer's sidebar has them, in a
                    // section of their own (2026-11-19); none, no heading (as History).
                    self.read_places();
                    let cloud = self.explorer.cloud.clone();
                    if !cloud.is_empty() {
                        out.push(heading(sec, "Cloud", 0xE753));
                        let from = out.len();
                        for c in cloud {
                            self.push_tree(&mut out, "c", &c.path, c.name, 0xE753, 1);
                        }
                        self.push_added(&mut out, from, sec, "c");
                        hide_entries(&mut out, from, sec, &self.settings.sidebar_hidden);
                        order_entries(&mut out, from, &self.settings.cloud_order);
                    }
                }
                SideSection::Places => {
                    out.push(heading(sec, "Places", 0xE707));
                    let from = out.len();
                    self.read_places();
                    let (known, _) = self.explorer.places.clone().unwrap_or_default();
                    for (name, path, glyph) in known {
                        self.push_tree(&mut out, "p", &path, name, glyph, 1);
                    }
                    // The Recycle Bin is a place, not storage (2026-12-05; it was Storage's last row).
                    out.push(SideItem { depth: 1, glyph: 0xE74D, tint: None, label: explorer::RECYCLE_BIN_NAME.into(), target: SideTarget::Place(Place::RecycleBin), node: None, expanded: false });
                    self.push_added(&mut out, from, sec, "p");
                    hide_entries(&mut out, from, sec, &self.settings.sidebar_hidden);
                    order_entries(&mut out, from, &self.settings.places_order);
                }
                SideSection::Storage => {
                    out.push(heading(sec, "Storage", 0xEDA2));
                    let from = out.len();
                    self.read_places();
                    let (_, drives) = self.explorer.places.clone().unwrap_or_default();
                    out.push(SideItem { depth: 1, glyph: 0xE7F8, tint: None, label: explorer::COMPUTER_NAME.into(), target: SideTarget::Place(Place::Computer), node: None, expanded: false });
                    for d in drives {
                        if d.is_device() {
                            // A phone or camera: its folders open in the list (no tree: reading one is slow).
                            let chain = vec![(d.path.to_string_lossy().into_owned(), d.name.clone())];
                            out.push(SideItem { depth: 1, glyph: 0xE8EA, tint: None, label: d.name.clone(), target: SideTarget::Place(Place::Shell(chain)), node: None, expanded: false });
                        } else if !self.explorer.net_drives.iter().any(|n| n.path == d.path) {
                            // Mapped network drives go under Network.
                            self.push_tree(&mut out, "d", &d.path, d.name.clone(), 0xEDA2, 1);
                        }
                    }
                    self.push_added(&mut out, from, sec, "d");
                    hide_entries(&mut out, from, sec, &self.settings.sidebar_hidden);
                    order_entries(&mut out, from, &self.settings.storage_order);
                }
                SideSection::Network => {
                    // As Explorer's Network: the mapped drives, then the computers Windows finds (each opening
                    // into its shares).
                    out.push(heading(sec, "Network", 0xE968));
                    let from = out.len();
                    self.read_places();
                    for d in self.explorer.net_drives.clone() {
                        self.push_tree(&mut out, "n", &d.path, d.name.clone(), 0xE8CE, 1);
                    }
                    if !self.explorer.children.contains_key(NET_KEY) {
                        self.discover_network();
                    }
                    let computers = self.explorer.children.get(NET_KEY).cloned().unwrap_or_default();
                    for c in &computers {
                        let name = c.to_string_lossy().trim_start_matches('\\').to_string();
                        self.push_tree(&mut out, "n", c, name, 0xE977, 1);
                    }
                    self.push_added(&mut out, from, sec, "n");
                    if self.explorer.net_searching > 0 {
                        out.push(SideItem { depth: 1, glyph: 0, tint: None, label: "Looking for computers\u{2026}".into(), target: SideTarget::Hint, node: None, expanded: false });
                    } else if computers.is_empty() && self.explorer.net_drives.is_empty() {
                        out.push(SideItem { depth: 1, glyph: 0, tint: None, label: "No computers found".into(), target: SideTarget::Hint, node: None, expanded: false });
                    }
                    hide_entries(&mut out, from, sec, &self.settings.sidebar_hidden);
                    order_entries(&mut out, from, &self.settings.network_order);
                }
            }
        }
        out
    }

    /// Which tagged paths are folders (the favourites' and colours' sections list those), looked up on a thread: a
    /// sleeping disk or a server can take seconds to say. Once per change to the tags, and again after F5 or a drive
    /// coming or going.
    fn read_tagged(&mut self) {
        let version = self.explorer.tags.version();
        if self.explorer.tagged_read == Some(version) {
            return;
        }
        self.explorer.tagged_read = Some(version);
        let paths = self.explorer.tags.paths();
        if paths.is_empty() {
            self.explorer.tagged_folders.clear();
            return;
        }
        crate::fileops::spawn_reading(self.hwnd, false, move || crate::fileops::Done::TaggedFolders(paths.into_iter().filter(|p| p.is_dir()).map(|p| explorer::norm(&p)).collect()));
    }

    pub(super) fn on_tagged_folders(&mut self, folders: HashSet<String>) {
        if self.explorer.tagged_folders != folders {
            self.explorer.tagged_folders = folders;
            self.explorer.side_gen += 1;
            self.invalidate();
        }
    }

    /// Places' folders and drives, and the mapped network drives, read once (again after F5).
    /// The drives' labels are read on a thread (asking a volume can stall for seconds: an optical drive spinning
    /// up, a sleeping disk): waited for briefly so the sidebar doesn't change under the eye, else shown with
    /// plain labels and filled in when they come (`on_drives`).
    fn read_places(&mut self) {
        if self.explorer.places.is_some() {
            return;
        }
        // Another window read them: taken at once (a new window spent ~70 ms of its first frame here).
        if let Some((places, cloud, net)) = PLACES_READ.with(|p| p.borrow().clone()) {
            self.explorer.places = Some(places);
            self.explorer.cloud = cloud;
            self.explorer.net_drives = net;
            self.explorer.side_gen += 1;
            return;
        }
        // Read since `main` began (the first window).
        let found = explorer::take_prefetched(std::time::Duration::from_millis(60));
        let (tx, rx) = std::sync::mpsc::channel();
        let hwnd = self.hwnd.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("drives".into())
            .spawn(move || {
                let mut drives = explorer::drives();
                // Phones and cameras come with WM_DRIVES: looking for them took longer than the wait below every time,
                // so the explorer's first frame always spent all of it.
                let _ = tx.send(drives.clone());
                drives.extend(crate::shellplace::devices());
                let ptr = Box::into_raw(Box::new(drives));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_DRIVES, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
                if PC_ROWS.lock().is_ok_and(|r| r.is_none()) {
                    keep_pc_rows(&explorer::list_checked(&Place::Computer, Default::default(), Default::default(), &[], false).0);
                }
            })
            .is_ok();
        let (drives, known, cloud) = match found {
            Some(f) => (f.drives, f.known, f.cloud),
            None => {
                let drives = spawned
                    .then(|| rx.recv_timeout(std::time::Duration::from_millis(60)).ok())
                    .flatten()
                    .unwrap_or_else(|| explorer::drives_labelled(false));
                (drives, explorer::known_places(), explorer::cloud_places())
            }
        };
        self.explorer.net_drives = explorer::network_drives_of(&drives);
        self.explorer.places = Some((known, drives));
        self.explorer.cloud = cloud;
        self.explorer.side_gen += 1;
        self.keep_places_read();
    }

    /// WM_DEVICECHANGE (USB sticks, discs and phones should come and go in the sidebar by
    /// themselves): the drives are read again after the burst settles.
    pub(super) fn devices_changed(&mut self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_DEVICES, DEVICES_SETTLE_MS, None);
        }
    }

    /// The burst settled: the drives (with phones and cameras) are read on a thread, and `on_drives` swaps them in
    /// if anything differs. The labels already shown stay until then, so nothing flickers.
    pub(super) fn devices_changed_due(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_DEVICES);
        }
        crate::index::drives_changed();
        if self.explorer.places.is_none() {
            return; // never read in this window: the next read is fresh anyway
        }
        PLACES_READ.with(|p| *p.borrow_mut() = None);
        crate::drivespace::refresh();
        crate::foldersize::forget_drives();
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("drives".into())
            .spawn(move || {
                let mut drives = explorer::drives();
                drives.extend(crate::shellplace::devices());
                let ptr = Box::into_raw(Box::new(drives));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_DRIVES, WPARAM(1), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    /// This window's places, as every window's last read (`PLACES_READ`).
    fn keep_places_read(&self) {
        if let Some(places) = self.explorer.places.clone() {
            PLACES_READ.with(|p| *p.borrow_mut() = Some((places, self.explorer.cloud.clone(), self.explorer.net_drives.clone())));
        }
    }

    /// The drives with their labels, from `read_places`' thread: swapped in when they differ.
    pub(super) fn on_drives(&mut self, drives: Vec<Row>, from_device: bool) {
        let Some((_, old)) = &mut self.explorer.places else { return };
        let same = old.len() == drives.len() && old.iter().zip(&drives).all(|(a, b)| a.name == b.name && a.path == b.path);
        if !same {
            *old = drives.clone();
            self.explorer.side_gen += 1;
            self.explorer.tagged_read = None;
            self.explorer.net_drives = explorer::network_drives_of(&drives);
            self.keep_places_read();
            // A drive came or went (or a disc's name changed): This PC's list shows it too, in every pane on it.
            if from_device {
                self.relist_computer_panes();
            }
            self.invalidate();
        }
    }

    /// Every pane showing This PC lists it again.
    fn relist_computer_panes(&mut self) {
        if self.explorer.place == Some(Place::Computer) {
            self.explorer_list(Place::Computer, true);
        }
        if self.other_band {
            return;
        }
        let n = self.dual.as_ref().map_or(0, |d| d.parked.len());
        for i in 0..n {
            if self.dual.as_ref().is_some_and(|d| d.parked.get(i).is_some_and(|p| p.ex.place == Some(Place::Computer))) {
                self.with_parked(i, |a| a.explorer_list(Place::Computer, true));
            }
        }
    }

    /// Looks for the computers on the network off the UI thread, both ways at once (Explorer's discovery
    /// takes ~14 s, the old browser service ~10): each arrives as it's found, merged into `children[NET_KEY]`.
    fn discover_network(&mut self) {
        let e = &mut self.explorer;
        e.net_gen += 1;
        e.net_searching = 2;
        e.side_gen += 1;
        e.children.insert(NET_KEY.into(), Vec::new());
        let (hwnd, net_gen) = (self.hwnd.0 as isize, e.net_gen);
        let post = move |children: Vec<PathBuf>, done: bool| {
            let ptr = Box::into_raw(Box::new(Subfolders { of: SubFor::Network(net_gen, done), children, popup: Vec::new() }));
            unsafe {
                if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_SUBFOLDERS, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                    drop(Box::from_raw(ptr));
                }
            }
        };
        std::thread::Builder::new()
            .name("network-shell".into())
            .spawn(move || {
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                }
                explorer::shell_computers(|c| post(vec![c], false));
                post(Vec::new(), true);
            })
            .ok();
        std::thread::Builder::new().name("network-wnet".into()).spawn(move || post(explorer::browser_computers(), true)).ok();
    }

    /// The folders among `tagged`, by name.
    fn tagged_folders(&self, tagged: Vec<PathBuf>) -> Vec<(String, PathBuf)> {
        let mut folders: Vec<(String, PathBuf)> = tagged.into_iter().filter(|p| self.explorer.tagged_folders.contains(&explorer::norm(p))).map(|p| (explorer::folder_name(&p), p)).collect();
        folders.sort_by_cached_key(|(n, p)| (n.to_lowercase(), p.clone()));
        folders
    }

    /// A tree node and, while it's open, its listed children under it (listing them if they aren't).
    pub(super) fn push_tree(&mut self, out: &mut Vec<SideItem>, section: &str, path: &Path, label: String, glyph: u16, depth: u8) {
        let key = format!("{section}:{}", explorer::norm(path));
        let expanded = self.explorer.expanded.contains(&key);
        let tint = (glyph == 0xE8B7).then_some(FOLDER_TINT);
        out.push(SideItem { depth, glyph, tint, label, target: SideTarget::Place(Place::Folder(path.to_path_buf())), node: Some(key.clone()), expanded });
        if !expanded || depth > 8 {
            return;
        }
        match self.explorer.children.get(&key).cloned() {
            Some(kids) => {
                for k in kids {
                    let name = explorer::folder_name(&k);
                    self.push_tree(out, section, &k, name, 0xE8B7, depth + 1);
                }
            }
            None => {
                if self.explorer.tree_pending.insert(key.clone()) {
                    self.list_subfolders(path.to_path_buf(), SubFor::Tree(key));
                }
            }
        }
    }

    /// A folder's subfolders, listed off the UI thread (a tree node opening, a crumb's menu).
    pub(super) fn list_subfolders(&self, dir: PathBuf, of: SubFor) {
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("subfolders".into())
            .spawn(move || {
                let children = explorer::subfolders(&dir);
                let ptr = Box::into_raw(Box::new(Subfolders { of, children, popup: Vec::new() }));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_SUBFOLDERS, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    pub(super) fn on_subfolders(&mut self, s: Subfolders) {
        match s.of {
            SubFor::Tree(key) => {
                self.explorer.tree_pending.remove(&key);
                self.side_opened(&key);
                self.explorer.children.insert(key, s.children);
                self.explorer.side_gen += 1;
                self.invalidate();
            }
            SubFor::Network(net_gen, done) => {
                let e = &mut self.explorer;
                if net_gen != e.net_gen {
                    return;
                }
                if done {
                    e.net_searching = e.net_searching.saturating_sub(1);
                }
                explorer::merge_computers(e.children.entry(NET_KEY.into()).or_default(), s.children);
                e.side_gen += 1;
                self.invalidate();
            }
            SubFor::Popup(serial, dir) => {
                let Some(pp) = &mut self.explorer.path_edit else { return };
                if pp.serial != serial || pp.listed.as_ref().is_none_or(|l| !explorer::same_path(l, &dir)) {
                    return;
                }
                pp.pending = false;
                (pp.entries, pp.icons) = s.popup.into_iter().map(|(p, dir, icon)| ((p, dir), Some(icon))).unzip();
                self.popup_filter();
            }
        }
    }

    /// A sidebar row was clicked.
    pub(super) fn sidebar_click(&mut self, i: usize) {
        self.explorer.focused = true;
        self.explorer_commit_fields();
        let items = self.sidebar_items();
        let Some(it) = items.get(i) else { return };
        if let SideTarget::Place(p) = &it.target {
            let p = p.clone();
            // Picked from the icon strip's flyout: it closes.
            self.explorer.rail_fly = None;
            self.explorer_crumb(p);
        }
    }

    // --- Lazy columns -------------------------------------------------------------------------------

    /// Asks for what the lazy columns show (the size from the image header, camera and date from EXIF) for
    /// the rows on screen that aren't known yet: read off the UI thread, never from online-only files.
    pub(super) fn want_meta(&mut self, rows: &[(PathBuf, u64, bool)]) {
        let e = &mut self.explorer;
        let mut batch = Vec::new();
        for (p, stamp, cloud) in rows {
            let k = explorer::norm(p);
            if *cloud || e.meta.get(&k).is_some_and(|m| m.stamp == *stamp) || e.meta_pending.contains(&k) {
                continue;
            }
            e.meta_pending.insert(k);
            batch.push((p.clone(), *stamp));
        }
        if batch.is_empty() {
            return;
        }
        if e.meta_tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<Vec<(PathBuf, u64)>>();
            let hwnd = self.hwnd.0 as isize;
            std::thread::Builder::new()
                .name("explorer-meta".into())
                .spawn(move || {
                    unsafe {
                        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                    }
                    let f: Option<windows::Win32::Graphics::Imaging::IWICImagingFactory> = unsafe {
                        windows::Win32::System::Com::CoCreateInstance(&windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory2, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).ok()
                    };
                    while let Ok(batch) = rx.recv() {
                        let out: Vec<(PathBuf, Meta)> = batch
                            .into_iter()
                            .map(|(p, stamp)| {
                                // An audio file: its length.
                                if format::of_path(&p) == format::Format::Audio {
                                    let (duration_us, fields) = audio_fields(&p);
                                    return (p, Meta { stamp, dims: None, taken: None, camera: None, lens: None, duration_us, fields, words: Vec::new() });
                                }
                                // A video: its size, length and recording date from one probe.
                                if format::of_path(&p) == format::Format::Video {
                                    let info = crate::decodehost::probe_video(&p).ok();
                                    let dims = info.as_ref().filter(|i| i.width > 0 && i.height > 0).map(|i| (i.width as u32, i.height as u32));
                                    let duration_us = info.as_ref().map(|i| i.duration_us).filter(|&d| d > 0);
                                    let taken = info.as_ref().and_then(|i| crate::metadata::local_time(i.created));
                                    let fields = info.as_ref().map(video_fields).unwrap_or_default();
                                    return (p, Meta { stamp, dims, taken, camera: None, lens: None, duration_us, fields, words: Vec::new() });
                                }
                                let dims = crate::decodehost::dims(&p, || f.as_ref().and_then(|f| explorer::dimensions(f, &p)));
                                let exif = crate::decodehost::metadata(&p);
                                let camera = exif.as_ref().and_then(|x| x.model.clone().or_else(|| x.make.clone()));
                                let lens = exif.as_ref().and_then(|x| x.lens.clone());
                                let taken = exif.as_ref().and_then(|x| x.taken);
                                let fields = exif.as_ref().map(photo_fields).unwrap_or_default();
                                let words = exif.map(|x| x.words).unwrap_or_default();
                                (p, Meta { stamp, dims, taken, camera, lens, duration_us: None, fields, words })
                            })
                            .collect();
                        let ptr = Box::into_raw(Box::new(out));
                        unsafe {
                            if PostMessageW(Some(HWND(hwnd as _)), explorer::WM_DIMENSIONS, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                                drop(Box::from_raw(ptr));
                            }
                        }
                    }
                })
                .ok();
            e.meta_tx = Some(tx);
        }
        if let Some(tx) = &e.meta_tx {
            // In small batches, so a filter by field (which asks for every row) fills in as it goes.
            for chunk in batch.chunks(24) {
                let _ = tx.send(chunk.to_vec());
            }
        }
    }

    pub(super) fn on_meta(&mut self, got: Vec<(PathBuf, Meta)>) {
        for (p, m) in got {
            let k = explorer::norm(&p);
            self.explorer.meta_pending.remove(&k);
            self.explorer.meta.insert(k, std::rc::Rc::new(m));
        }
        // Sorted by one of these columns: the rows take their places as the values come in; filtered by a
        // field, the rows that have it show as they're read. Once per wait (`resort_soon`), not per batch of 24:
        // a field filter over 100,000 files filtered them all ~4,000 times.
        let mut due = false;
        for e in std::iter::once(&mut self.explorer).chain(self.dual.as_mut().map_or(&mut [][..], |d| &mut d.parked[..]).iter_mut().map(|p| &mut *p.ex)) {
            if e.look.xsort.is_some_and(|(c, _)| c.lazy()) {
                e.resort_due = true;
                due = true;
            } else if e.search_fields {
                e.filter_due = true;
                due = true;
            }
        }
        if due {
            self.resort_soon();
        }
        self.invalidate();
    }

    /// `WM_SYNC_STATUS`: cloud statuses changed. Lists sorted by them take their new order.
    pub(super) fn on_sync_status(&mut self) {
        let mut due = false;
        for e in std::iter::once(&mut self.explorer).chain(self.dual.as_mut().map_or(&mut [][..], |d| &mut d.parked[..]).iter_mut().map(|p| &mut *p.ex)) {
            if e.look.xsort.is_some_and(|(c, _)| c == ColKind::Status) {
                e.resort_due = true;
                due = true;
            }
        }
        if due {
            self.resort_soon();
        }
        self.invalidate();
    }

    // --- Columns ------------------------------------------------------------------------------------

    fn save_columns(&mut self) {
        self.store_view();
        self.invalidate();
    }

    /// A header was clicked: Name, Date modified and Size sort the toolbar's way (the viewer follows when it shows
    /// this folder); the others sort the list alone. Again flips the direction. Kept in the place's view.
    pub(super) fn header_click(&mut self, idx: usize) {
        let Some(&(c, _)) = self.explorer.look.columns.get(idx) else { return };
        if let Some(f) = c.shared_sort() {
            let was_local = self.explorer.look.xsort.is_some();
            if was_local {
                // From a column sort back to this one: ascending, or as it was when it's the same field.
                let s = self.explorer.look.sort;
                let to = if s.field == f { s } else { crate::folder::Sort { field: f, descending: false } };
                self.explorer.look.sort = to;
                self.explorer.look.xsort = None;
                self.store_view();
                self.explorer.resort(to, self.explorer.look.group);
            } else {
                self.sort_by_column(f);
            }
        } else {
            let desc = matches!(self.explorer.look.xsort, Some((k, d)) if k == c && !d);
            self.explorer.look.xsort = Some((c, desc));
            self.store_view();
            self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
        }
        self.invalidate();
    }

    /// Columns ease to where they're going for a moment (a move, a fit, one shown or closed).
    pub(super) fn animate_columns(&mut self) {
        self.explorer.col_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    pub(super) fn header_press(&mut self, idx: usize, x: f32) {
        let left = self.hits.rect_of(Hit::ColHeader(idx as u8)).map_or(x, |r| r.left);
        self.explorer.header_drag = Some(HeaderDrag { idx, start_x: x, x, grab: x - left, active: false, insert: 0 });
    }

    /// Dragging a header: past a few DIPs it lifts and follows the pointer with its cells; the others ease
    /// aside round the slot it would land in (worked out as the headers are drawn).
    pub(super) fn header_drag_move(&mut self, x: f32) {
        let Some(d) = &mut self.explorer.header_drag else { return };
        d.x = x;
        if !d.active && (x - d.start_x).abs() > DRAG_START {
            d.active = true;
            self.hide_tooltip();
        }
        self.explorer.col_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    /// The button came up on a header: a drag drops the column into its slot, easing there from where it was
    /// let go. True when it was a drag (not a click, which sorts).
    pub(super) fn header_release(&mut self) -> bool {
        let Some(d) = self.explorer.header_drag.take() else { return false };
        if !d.active {
            return false;
        }
        // The others, as shown, in order; the column goes before the one at `insert`, else after the last.
        let others: Vec<usize> = self.explorer.col_shown.iter().map(|&(i, _, _)| i).filter(|&i| i != d.idx).collect();
        let cols = &mut self.explorer.look.columns;
        if d.idx < cols.len() {
            let before = others.get(d.insert).map(|&i| cols[i].0);
            let after = others.last().map(|&i| cols[i].0);
            let c = cols.remove(d.idx);
            let at = match (before, after) {
                (Some(b), _) => cols.iter().position(|(k, _)| *k == b).unwrap_or(0),
                (None, Some(a)) => cols.iter().position(|(k, _)| *k == a).map_or(cols.len(), |p| p + 1),
                (None, None) => 0,
            };
            cols.insert(at.min(cols.len()), c);
        }
        self.animate_columns();
        self.save_columns();
        true
    }

    /// A press on the edge between two columns.
    pub(super) fn col_edge_press(&mut self, idx: usize, x: f32) {
        let scale = self.explorer.col_scale.max(0.01);
        let widths: Vec<(usize, ColKind, f32)> = self.explorer.col_shown.iter().map(|&(i, k, w)| (i, k, w / scale)).collect();
        if let Some(pos) = widths.iter().position(|&(i, _, _)| i == idx) {
            self.explorer.col_resize = Some(ColResize { pos, x0: x, widths, scale });
        }
    }

    /// Dragging an edge, as VEIL Transient does: the column left of it takes the change, and every column to
    /// its right shares it at the same time (2026-11-10, after VEIL Transient's `kit/list.rs`), so one drag re-fits
    /// the lot and the edge stays under the pointer. Widening, the ones on the right give up room in proportion to
    /// how much each has above its narrowest; narrowing, they grow in proportion to their widths. Name fills what
    /// the others leave, so its share is taken or given implicitly. All from the widths at the press, so a drag
    /// never compounds.
    pub(super) fn col_edge_drag(&mut self, x: f32) {
        let Some(r) = &self.explorer.col_resize else { return };
        let min = |c: ColKind| if c == ColKind::Name { super::explorer_view::NAME_MIN } else { 40.0 };
        let mut w: Vec<f32> = r.widths.iter().map(|&(_, _, w)| w).collect();
        let p = r.pos;
        if p + 1 >= w.len() {
            return;
        }
        let d = (x - r.x0) / r.scale;
        let right = p + 1..w.len();
        if d > 0.0 {
            let slack: f32 = right.clone().map(|k| (w[k] - min(r.widths[k].1)).max(0.0)).sum();
            let take = d.min(slack);
            if take > 0.0 {
                for k in right {
                    w[k] -= take * (r.widths[k].2 - min(r.widths[k].1)).max(0.0) / slack;
                }
                w[p] += take;
            }
        } else {
            let give = (-d).min((w[p] - min(r.widths[p].1)).max(0.0));
            let total: f32 = right.clone().map(|k| w[k]).sum();
            if give > 0.0 && total > 0.0 {
                for k in right {
                    w[k] += give * r.widths[k].2 / total;
                }
                w[p] -= give;
            }
        }
        // Name's own width is what the others leave, so only theirs are kept.
        let updates: Vec<(usize, ColKind, f32)> = r.widths.iter().zip(&w).map(|(&(i, c, _), &nw)| (i, c, nw)).collect();
        for (i, c, nw) in updates {
            if c != ColKind::Name {
                if let Some(col) = self.explorer.look.columns.get_mut(i) {
                    col.1 = nw.round().clamp(40.0, 1200.0);
                }
            }
        }
        self.explorer.col_anim_until = Instant::now();
        self.invalidate();
    }

    pub(super) fn col_edge_release(&mut self) {
        if self.explorer.col_resize.take().is_some() {
            self.save_columns();
        }
    }

    /// Size a column to its widest value (and its header) across the folder.
    pub(super) fn col_fit(&mut self, idx: usize) {
        let Some(&(c, _)) = self.explorer.look.columns.get(idx) else { return };
        if c == ColKind::Name {
            return;
        }
        let Some(g) = self.gfx.as_ref() else { return };
        let mut w = g.measure(&wide(c.label()), &g.fonts.body) + 34.0;
        // (Its cells are icons.)
        if c == ColKind::Status {
            self.explorer.look.columns[idx].1 = w.ceil();
            self.animate_columns();
            self.save_columns();
            return;
        }
        // A date column fits its format as set now (two-digit year, time or not...), whatever the folder holds.
        if c.is_date() {
            w = w.max(date_sample_w(g));
        }
        let cells = self.explorer.view.iter().map(|&i| {
            let r = &self.explorer.rows[i];
            super::explorer_view::cell_text(r, c, explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).map(|m| &**m)))
        });
        // Measured as the cells draw (tabular figures: proportional ones measured digits too narrow).
        w = w.max(widest(cells, |s| g.measure_tabular(&wide(s), &g.fonts.body)) + 22.0);
        if let Some(col) = self.explorer.look.columns.get_mut(idx) {
            col.1 = w.ceil().clamp(40.0, 600.0);
        }
        self.animate_columns();
        self.save_columns();
    }

    /// The date columns showing, fitted again to the date format (a date option changed: 2026-11-23, they kept
    /// the old format's width), and new ones' width with them.
    pub(super) fn col_fit_dates(&mut self) {
        self.measure_date_width();
        for i in 0..self.explorer.look.columns.len() {
            if self.explorer.look.columns[i].0.is_date() {
                self.col_fit(i);
            }
        }
    }

    /// A date column's default width from the date format as set (`explorer::date_width`): the window's first and
    /// a date option changing. Date columns of the view showing that were never sized by hand take it.
    pub(super) fn measure_date_width(&mut self) {
        let Some(g) = self.gfx.as_ref() else { return };
        let w = date_sample_w(g).max(g.measure(&wide(ColKind::Modified.label()), &g.fonts.body) + 34.0).ceil().clamp(40.0, 600.0);
        explorer::set_date_width(w);
        for col in self.explorer.look.columns.iter_mut() {
            if col.0.is_date() && col.1 == explorer::DATE_W_STOCK {
                col.1 = w;
            }
        }
    }

    pub(super) fn col_fit_all(&mut self) {
        for i in 0..self.explorer.look.columns.len() {
            if self.explorer.look.columns[i].0 != ColKind::Name {
                self.col_fit(i);
            }
        }
    }

    /// Any column but Name, which always shows.
    pub(super) fn col_close(&mut self, idx: usize) {
        if self.explorer.look.columns.get(idx).is_some_and(|(c, _)| *c != ColKind::Name) {
            let (c, _) = self.explorer.look.columns.remove(idx);
            self.animate_columns();
            if self.explorer.look.xsort.is_some_and(|(k, _)| k == c) {
                self.explorer.look.xsort = None;
                self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
            }
            self.save_columns();
        }
    }

    pub(super) fn col_shift(&mut self, idx: usize, right: bool) {
        let cols = &mut self.explorer.look.columns;
        let to = if right { idx + 1 } else { idx.wrapping_sub(1) };
        if idx < cols.len() && to < cols.len() {
            cols.swap(idx, to);
            self.animate_columns();
            self.save_columns();
        }
    }

    pub(super) fn col_restore(&mut self) {
        self.explorer.look.columns = ColKind::defaults();
        self.animate_columns();
        if self.explorer.look.xsort.take().is_some() {
            self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
        }
        self.save_columns();
    }

    /// A column ticked in the header menu: shown at the end, or taken off.
    pub(super) fn col_toggle(&mut self, c: ColKind) {
        match self.explorer.look.columns.iter().position(|(k, _)| *k == c) {
            Some(i) => self.col_close(i),
            None => {
                self.explorer.look.columns.push((c, c.default_width()));
                self.animate_columns();
                self.save_columns();
                // A date column comes in fitted to its format and the folder.
                if c.is_date() {
                    self.col_fit(self.explorer.look.columns.len() - 1);
                }
            }
        }
    }

    // --- Tabs, as VEIL Transient's -------------------------------------------------------------------------

    /// The tabs as the settings last had them (once, before the first listing): the one in front then takes
    /// the photo's folder.
    pub(super) fn load_tabs(&mut self) {
        if self.explorer.tabs_loaded {
            return;
        }
        self.explorer.tabs_loaded = true;
        // Reopen your tabs from last time off (Settings > General): none come back, nor the other pane.
        let restore = self.settings.restore_tabs;
        let places: Vec<Option<Place>> = if restore { self.settings.tabs.iter().map(|k| explorer::place_from_key(k)).collect() } else { Vec::new() };
        // Two panes saved: the first one's tabs come back even when it had one (app/panes.rs).
        let dual = restore && (self.settings.split != 0 || !self.settings.pane_tree.is_empty()) && !self.settings.tabs2.is_empty();
        if places.len() > 1 || (dual && !places.is_empty()) {
            let e = &mut self.explorer;
            e.tabs = places
                .into_iter()
                .enumerate()
                .map(|(i, place)| TabState { id: i as u64, place, layout: self.settings.tab_layouts.get(i).copied().unwrap_or(self.settings.explorer_layout), ..TabState::default() })
                .collect();
            e.next_tab_id = e.tabs.len() as u64;
            e.active_tab = self.settings.tab_active.min(e.tabs.len() - 1);
            e.look.layout = e.tabs[e.active_tab].layout;
        } else if places.len() == 1 {
            // A lone tab comes back in its layout too (Columns, which is the tab's; another gives way to its folder's).
            self.explorer.look.layout = self.settings.tab_layouts.first().copied().unwrap_or(self.settings.explorer_layout);
        }
        if dual {
            self.restore_dual();
        }
    }

    /// Where tab `i` is (the one in front: where the explorer is).
    pub(super) fn tab_place(&self, i: usize) -> Option<Place> {
        let saved = || self.explorer.tabs.get(i).and_then(|t| t.place.clone());
        if i == self.explorer.active_tab { self.explorer.place.clone().or_else(saved) } else { saved() }
    }

    /// Keeps Looker's window in the shell's list of folder windows at every folder its tabs show, in every pane, so
    /// another app's "Show in folder" finds it whichever tab or pane shows the folder and selects the file here
    /// (`shellwindow.rs`). Only the tabs in front were listed before: a folder in a tab behind (or in the other
    /// pane) went unfound, the shell opened it again through the folder verb and hung its caller 20 s. The same set
    /// whichever pane is swapped in (`with_parked`). Only while folders open in Looker (else that belongs to
    /// Explorer), only the installed package (or `LOOKER_SHELL_WINDOW` set, for tests).
    pub(super) fn update_shell_window(&mut self) {
        let test = std::env::var_os("LOOKER_SHELL_WINDOW").is_some();
        let wanted = self.explorer_shown() && (test || (crate::store::packaged() && crate::folderhandler::enabled()));
        let mut folders: Vec<PathBuf> = Vec::new();
        if wanted {
            let mut all = tab_folders(&self.explorer);
            if let Some(d) = &self.dual {
                for p in &d.parked {
                    all.extend(tab_folders(&p.ex));
                }
            }
            for f in all {
                if !folders.iter().any(|g| explorer::same_path(g, &f)) {
                    folders.push(f);
                }
            }
        }
        let hwnd = self.hwnd;
        let regs = &mut self.explorer.shell_windows;
        let before = regs.len();
        regs.retain(|r| folders.iter().any(|f| explorer::same_path(&r.folder(), f)));
        let mut changed = regs.len() != before;
        for f in &folders {
            if !regs.iter().any(|r| explorer::same_path(&r.folder(), f)) {
                changed = true;
                match super::shellwindow::register(hwnd, f) {
                    Some(r) => regs.push(r),
                    None => super::shellwindow::log(&format!("register refused: {}", f.display())),
                }
            }
        }
        if changed {
            let list: Vec<String> = regs.iter().map(|r| r.folder().display().to_string()).collect();
            super::shellwindow::log(&format!("window {:#x} listed at [{}]", hwnd.0 as usize, list.join(" | ")));
        }
    }

    /// The shell's entries made again a moment after a hand-over: `SHOpenFolderAndSelectItems`, which opened the
    /// folder through the verb when it found no window there, waits for a window to be *registered* there (it
    /// watches for registrations, it doesn't look again), and the hand-over's tab was listed before it began to
    /// wait: it then waited its full 20 s (found end to end against the installed Looker, 2026-11-22).
    pub(super) fn reregister_shell_windows(&mut self) {
        if self.explorer.shell_windows.is_empty() {
            return;
        }
        self.explorer.shell_windows.clear();
        super::shellwindow::log("registered again after a hand-over");
        self.update_shell_window();
    }

    /// The tab showing `dir` comes forward, wherever it is, in this order: the pane with the keys' tab in front,
    /// another pane's tab in front (that pane takes the keys), a tab behind in the pane with the keys, a tab behind
    /// in another pane (that pane and tab come forward). False when no tab has it. A front tab restored at launch
    /// may not have gone to its place yet (`Explorer::place` None): its saved place counts, and the caller goes there.
    pub(super) fn bring_folder_forward(&mut self, dir: &Path) -> bool {
        let shows = |e: &Explorer| {
            let front = e.place.as_ref().or_else(|| e.tabs.get(e.active_tab).and_then(|t| t.place.as_ref()));
            front.and_then(|p| p.folder()).is_some_and(|f| explorer::same_path(f, dir))
        };
        let tab_behind = |e: &Explorer| {
            e.tabs.iter().enumerate().position(|(i, t)| i != e.active_tab && t.place.as_ref().and_then(|p| p.folder()).is_some_and(|f| explorer::same_path(f, dir)))
        };
        if shows(&self.explorer) {
            return true;
        }
        let parked = |f: &dyn Fn(&Explorer) -> bool| self.dual.as_ref().and_then(|d| d.parked.iter().position(|p| f(&p.ex)));
        if let Some(i) = parked(&|e| shows(e)) {
            self.focus_pane(i);
        } else if let Some(t) = tab_behind(&self.explorer) {
            self.switch_tab(t);
        } else if let Some(i) = parked(&|e| tab_behind(e).is_some()) {
            self.focus_pane(i);
            if let Some(t) = tab_behind(&self.explorer) {
                self.switch_tab(t);
            }
        } else {
            return false;
        }
        true
    }

    /// "Show in folder" from another app: the file selected where its folder shows, looked for in this order: the
    /// pane with the keys' tab in front, another pane's tab in front (that pane takes the keys), a tab behind in the
    /// pane with the keys, a tab behind in another pane (that pane and tab come forward). Nowhere: the folder opens
    /// in the pane with the keys.
    /// `more`: along with the file asked for just before it.
    pub(super) fn reveal_from_shell(&mut self, file: PathBuf, more: bool) {
        let Some(dir) = file.parent().map(Path::to_path_buf) else { return };
        self.bring_folder_forward(&dir);
        let here = self.explorer.folder().is_some_and(|f| explorer::same_path(&f, &dir));
        let first = self.shell_select.replace((dir.clone(), Instant::now()));
        if more && here && first.is_some_and(|(d, at)| explorer::same_path(&d, &dir) && at.elapsed().as_secs() < 2) {
            self.explorer.reveal_with.push(file);
            if self.explorer.reveal_next.is_none() {
                self.explorer.select_with();
            }
            self.invalidate();
            return;
        }
        self.explorer.reveal_with.clear();
        if here {
            // (A filter that hides it goes.)
            let e = &mut self.explorer;
            if !e.filter.edit.units().is_empty() && e.index_of(&file).is_none() && e.rows.iter().any(|r| explorer::same_path(&r.path, &file)) {
                e.filter.edit.clear();
                e.refilter();
            }
            self.explorer.uncover(&file);
            if let Some(i) = self.explorer.index_of(&file) {
                let e = &mut self.explorer;
                e.cursor = Some(file.clone());
                e.anchor = Some(file.clone());
                e.selected = [explorer::norm(&file)].into();
                e.reveal = Some(i);
                e.focused = true;
                self.invalidate();
                return;
            }
        }
        self.explorer.reveal_next = Some(file);
        if !here {
            self.explorer_go(Place::Folder(dir), true);
        }
    }

    pub(super) fn save_tabs(&mut self) {
        self.update_shell_window();
        if self.explorer_shown() {
            crate::shellmenu::warm();
            crate::tempfiles::clean_later();
            // Looker's own search index, built in the background.
            crate::index::ensure_started();
        }
        // Several panes: the first one's tabs are `tabs`, the second's `tabs2`, the rest `tabs_more`, where they are
        // `pane_tree`, which one has the keys `pane_focus`, and each other column's preview `pane_previews`
        // (app/panes.rs). `preview_closed` and the panels are the column with the keys' (they swap with the panes).
        let mut next = self.settings.clone();
        match self.panes_for_save() {
            Some(p) => {
                let mut tabs = p.tabs.into_iter();
                (next.tabs, next.tab_active, next.tab_layouts) = tabs.next().unwrap_or_default();
                (next.tabs2, next.tab_active2, next.tab_layouts2) = tabs.next().unwrap_or_default();
                next.tabs_more = tabs.collect();
                next.pane_tree = p.tree;
                next.split = p.split;
                next.split_share = p.share;
                next.pane_focus = p.focus;
                // (The first other column's also as before, for older builds.)
                if let Some(&(_, closed, panels)) = p.previews.first() {
                    next.preview_closed2 = closed;
                    next.panels2 = panels;
                }
                next.pane_previews = p.previews;
            }
            None => {
                (next.tabs, next.tab_active, next.tab_layouts) = self.explorer.tab_keys();
                (next.tabs2, next.tab_active2, next.tab_layouts2) = (Vec::new(), 0, Vec::new());
                next.tabs_more.clear();
                next.pane_tree.clear();
                next.split = 0;
                next.pane_focus = 0;
                next.pane_previews.clear();
            }
        }
        let s = &self.settings;
        let same = (&next.tabs, next.tab_active, &next.tab_layouts, &next.tabs2, next.tab_active2, &next.tab_layouts2, &next.tabs_more) == (&s.tabs, s.tab_active, &s.tab_layouts, &s.tabs2, s.tab_active2, &s.tab_layouts2, &s.tabs_more)
            && (&next.pane_tree, next.split, next.split_share, next.preview_closed2, next.pane_focus, next.panels2, &next.pane_previews) == (&s.pane_tree, s.split, s.split_share, s.preview_closed2, s.pane_focus, s.panels2, &s.pane_previews);
        if !same {
            self.settings = next;
            settings::save(&self.settings);
        }
    }

    /// Tab `i` leaves the pane with the keys (its state parked first by the caller): the one beside it comes to the
    /// front when it was there. Its tabs mustn't run out (a pane's last tab goes with `close_live_pane`).
    pub(super) fn take_tab(&mut self, i: usize) -> TabState {
        let e = &mut self.explorer;
        e.strip.animate();
        let t = e.tabs.remove(i);
        if i == e.active_tab {
            let heir = i.min(e.tabs.len() - 1);
            self.unpark_tab(heir);
        } else {
            if i < e.active_tab {
                e.active_tab -= 1;
            }
            self.save_tabs();
        }
        self.invalidate();
        t
    }

    /// Puts the tab in front aside: its place, history, cursor, selection, scroll, filter and column sort.
    pub(super) fn park_tab(&mut self) {
        // (The tab coming to the front takes the box, with a filter of its own.)
        if self.explorer.field == Some(EField::Filter) {
            self.remember_filter();
        }
        let e = &mut self.explorer;
        let i = e.active_tab;
        let Some(t) = e.tabs.get_mut(i) else { return };
        // A tab restored at launch has no live place until it's gone to: it keeps its own (Looker started by a folder
        // put aside its first tab for the folder's new one, and the first tab came back as This PC).
        if e.place.is_some() {
            t.place = e.place.clone();
        }
        t.history = std::mem::take(&mut e.history);
        t.cursor = e.cursor.take();
        t.anchor = e.anchor.take();
        t.selected = std::mem::take(&mut e.selected);
        t.scroll = e.scroll;
        t.filter = e.filter.edit.text();
        t.cols = std::mem::take(&mut e.cols);
        t.layout = e.look.layout;
        t.open = std::mem::take(&mut e.open);
        // (A search walks again; a list still being read has none yet.)
        let kept = !matches!(e.place, None | Some(Place::Search(..))) && e.loading.is_none() && !e.rows.is_empty();
        t.rows = if kept { e.place.clone().map(|p| (p, std::mem::take(&mut e.rows))) } else { None };
        e.view.clear();
        e.sections.clear();
        e.fold = None;
        e.rows.clear();
    }

    /// Brings tab `i` to the front as it was left, listing its place again.
    pub(super) fn unpark_tab(&mut self, i: usize) {
        let e = &mut self.explorer;
        e.active_tab = i;
        let Some(t) = e.tabs.get_mut(i) else { return };
        let place = t.place.clone();
        e.history = std::mem::take(&mut t.history);
        e.cursor = t.cursor.take();
        e.anchor = t.anchor.take();
        e.selected = std::mem::take(&mut t.selected);
        let scroll = t.scroll;
        let layout = t.layout;
        let rows = t.rows.take().filter(|(p, _)| place.as_ref().is_some_and(|q| q.same(p)));
        e.cols = std::mem::take(&mut t.cols);
        e.open = std::mem::take(&mut t.open);
        e.cols.active_listed = false;
        e.filter = TextField::new(TextEdit::new(&std::mem::take(&mut t.filter)));
        e.watcher = None;
        e.rows.clear();
        e.view.clear();
        e.sections.clear();
        e.fold = None;
        e.pending_rename = None;
        e.gone_at = None;
        e.rename = None;
        e.fade_path_edit();
        e.anim = None;
        e.came_from = None;
        if e.field.is_some() {
            e.field = None;
        }
        e.place = place.clone();
        e.scroll = scroll;
        match place {
            Some(p) => {
                if e.history.entries().0.is_empty() {
                    e.history.record(&p);
                }
                // Column view shows the view of the place gone to.
                let vp = e.cols.panes.get(e.cols.base).map_or_else(|| p.clone(), |c| c.place.clone());
                let v = self.view_for(&vp);
                self.explorer.look.layout = layout;
                self.adopt_view(v);
                if self.explorer.look.layout != explorer::Layout::Columns {
                    self.explorer.cols.clear();
                } else if self.explorer.cols.panes.is_empty() {
                    self.columns_reset(false);
                }
                match rows {
                    Some((_, rows)) => {
                        let e = &mut self.explorer;
                        e.loading = None;
                        e.error = None;
                        e.rows = rows;
                        e.filter_view();
                        e.cols.active_listed = true;
                        e.kept_rows = true;
                        self.explorer_list(p, true);
                    }
                    // Not at launch, where the window comes first.
                    None => self.list_waiting(p, true, if self.gfx.is_some() && !self.other_band { FIRST_LIST } else { std::time::Duration::ZERO }),
                }
            }
            None => self.explorer_go(Place::Computer, true),
        }
        self.save_tabs();
        self.invalidate();
    }

    pub(super) fn switch_tab(&mut self, i: usize) {
        if i == self.explorer.active_tab || i >= self.explorer.tabs.len() {
            return;
        }
        self.park_tab();
        self.unpark_tab(i);
    }

    /// A new tab right of the one in front, at `place` (the one in front's when None), brought to the front.
    pub(super) fn new_tab(&mut self, place: Option<Place>) {
        self.load_tabs();
        // Where Settings > General says (the last folder: the one showing).
        let place = place
            .or_else(|| if self.settings.start_at == settings::StartAt::Last { self.explorer.place.clone() } else { Some(self.opening_place()) })
            .unwrap_or(Place::Computer);
        self.park_tab();
        let e = &mut self.explorer;
        let id = e.next_tab_id;
        e.next_tab_id += 1;
        let at = (e.active_tab + 1).min(e.tabs.len());
        e.tabs.insert(at, TabState { id, place: Some(place.clone()), ..TabState::default() });
        e.active_tab = at;
        e.look.layout = self.settings.explorer_layout;
        e.cols.clear();
        e.strip.animate();
        e.selected.clear();
        e.cursor = None;
        e.anchor = None;
        e.place = None;
        self.explorer_go_with(place, true, true);
    }

    pub(super) fn close_tab(&mut self, i: usize) {
        self.close_tab_as(i, true);
    }

    /// Tab `i` has gone to another window: nothing for Ctrl+Shift+T to open again.
    pub(super) fn leave_tab(&mut self, i: usize) {
        self.close_tab_as(i, false);
    }

    fn close_tab_as(&mut self, i: usize, keep: bool) {
        let n = self.explorer.tabs.len();
        // A pane's last tab closes the pane (two showing).
        if n == 1 && i == 0 && self.dual_on() {
            self.close_live_pane(keep);
            return;
        }
        if n == 1 && i == 0 && !self.view_only {
            // The window's last tab takes the window with it.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if n <= 1 || i >= n {
            return;
        }
        if i == self.explorer.active_tab {
            // Its live state goes with it, for Ctrl+Shift+T.
            self.park_tab();
        }
        let e = &mut self.explorer;
        e.strip.animate();
        let gone = e.tabs.remove(i);
        if keep {
            e.remember_closed(vec![(i, gone)]);
        }
        if i == e.active_tab {
            // Its right neighbour comes to the front, else its left.
            let heir = i.min(e.tabs.len() - 1);
            self.unpark_tab(heir);
        } else {
            if i < e.active_tab {
                e.active_tab -= 1;
            }
            self.save_tabs();
            self.invalidate();
        }
    }

    pub(super) fn close_other_tabs(&mut self, keep: usize) {
        if keep >= self.explorer.tabs.len() {
            return;
        }
        self.switch_tab(keep);
        let e = &mut self.explorer;
        let id = e.tabs[e.active_tab].id;
        let gone: Vec<(usize, TabState)> = std::mem::take(&mut e.tabs).into_iter().enumerate().filter_map(|(i, t)| {
            if t.id == id {
                e.tabs.push(t);
                None
            } else {
                Some((i, t))
            }
        }).collect();
        e.remember_closed(gone);
        e.active_tab = 0;
        e.strip.animate();
        self.save_tabs();
        self.invalidate();
    }

    /// Ctrl+Shift+T: the tabs closed last come back where they stood (2026-12-15, as Chrome's). One tab comes
    /// to the front; several (Close other tabs) come back behind the one in front.
    pub(super) fn reopen_closed_tabs(&mut self) {
        let Some(group) = self.explorer.closed_tabs.pop() else { return };
        let single = group.len() == 1;
        if single {
            self.park_tab();
        }
        let e = &mut self.explorer;
        e.strip.animate();
        let mut last = e.active_tab;
        // Ascending, each at its old index, so they slot back between the tabs as they were.
        for (i, mut t) in group {
            // (Its old id can be another tab's in this pane by now.)
            t.id = e.next_tab_id;
            e.next_tab_id += 1;
            let at = i.min(e.tabs.len());
            e.tabs.insert(at, t);
            if at <= e.active_tab && !single {
                e.active_tab += 1;
            }
            last = at;
        }
        if single {
            self.unpark_tab(last);
        } else {
            self.save_tabs();
            self.invalidate();
        }
    }

    /// Ctrl+Tab and Ctrl+Shift+Tab: the next tab, or the one before, round the strip.
    pub(super) fn cycle_tab(&mut self, back: bool) {
        let n = self.explorer.tabs.len();
        if n > 1 {
            let i = self.explorer.active_tab;
            self.switch_tab(if back { (i + n - 1) % n } else { (i + 1) % n });
        }
    }

    /// A folder renamed or moved: every pane, tab, column and photo in or under it follows, in every window.
    pub(super) fn tabs_moved(&mut self, from: &Path, to: &Path) {
        // (The pane with the keys lists again at the end of the operation.)
        self.follow_moved(from, to);
        self.tell_others(multi::PathNews::Moved(from.to_path_buf(), to.to_path_buf()));
    }

    /// This window's part of `tabs_moved`. True when the pane with the keys moved: it isn't listed again here.
    pub(super) fn follow_moved(&mut self, from: &Path, to: &Path) -> bool {
        let live = self.explorer.moved(from, to);
        let mut saved = live;
        let mut again = Vec::new();
        for (i, p) in self.dual.as_mut().map_or(&mut [][..], |d| &mut d.parked[..]).iter_mut().enumerate() {
            if p.ex.moved(from, to) {
                again.push(i);
            }
        }
        saved |= !again.is_empty();
        if !self.other_band {
            for i in again {
                self.with_parked(i, |a| {
                    a.relist();
                    a.columns_refresh();
                });
            }
        }
        if saved {
            self.save_tabs();
        }
        // A photo in it opens from where it is now.
        let renamed = from.parent().zip(to.parent()).is_some_and(|(a, b)| explorer::same_path(a, b));
        let photo = |a: &mut App| {
            // The file itself renamed: it stays up under its new name.
            let shown = a.placeholder.as_ref().map(|p| p.path.as_path()).into_iter().chain(a.current_path()).find(|c| explorer::same_path(c, from)).map(Path::to_path_buf);
            if let Some(was) = shown.filter(|_| renamed) {
                return a.photo_renamed(&was, to);
            }
            let now = a.current_path().filter(|c| !explorer::same_path(c, from)).and_then(|c| explorer::rebase(c, from, to));
            if let Some(now) = now {
                a.open(now);
            }
        };
        photo(self);
        if !self.other_band {
            self.for_bands(photo);
        }
        live
    }

    /// Rows dragged out of the window: the drag inside ends and Windows' takes the files (copy or link) into
    /// whatever they're dropped on. The system's drag loop is modal and swallows the button release.
    pub(super) fn explorer_drag_out(&mut self) {
        let Some(d) = self.explorer.row_drag.take() else { return };
        self.pressed = None;
        unsafe {
            let _ = ReleaseCapture();
        }
        self.invalidate();
        match &d.archive {
            // Archive rows: extracted to a temporary folder meanwhile, and dragged as those files.
            Some(src) => self.archive_drag_out(src),
            None if !d.paths.is_empty() => crate::clipboard::drag_files(self.hwnd, &d.paths, None),
            None => {}
        }
        self.invalidate();
    }

    /// A press on a tab brings it to the front (VEIL Transient's); moving on drags it.
    pub(super) fn tab_press(&mut self, i: usize, x: f32, y: f32) {
        self.switch_tab(i);
        self.strip_press(i, x, y);
    }

    pub(super) fn tab_drag_move(&mut self, x: f32, y: f32) {
        self.strip_drag_move_xy(x, y);
        self.tab_out_move(x, y);
    }

    /// Let go: a dragged tab drops into its slot (the one in front stays in front), into the other pane, or into a
    /// pane of its own (app/panes.rs); let go anywhere else, it stays. True when it was a drag.
    pub(super) fn tab_release(&mut self) -> bool {
        // Let go outside the window: another window takes it, or a new one (app/tabmove.rs).
        let (x, y) = self.explorer.strip.drag.as_ref().map_or((0.0, 0.0), |d| (d.x, d.y));
        if self.tab_out_release(x, y) {
            return true;
        }
        // Onto a pane that's there: the tab fades in over what it shows.
        if let Some(super::panes::Drop::Join { pane } | super::panes::Drop::Strip { pane, .. }) = self.tab_drop.target
            && self.explorer.strip.drag.as_ref().is_some_and(|d| d.active && !d.in_band)
        {
            self.picture_under(pane);
        }
        let target = self.tab_drop.target.take();
        let card = self.tab_drop.card.take();
        let in_own = self.explorer.strip.drag.as_ref().is_some_and(|d| d.in_band);
        let Some((from, to)) = self.strip_release() else { return false };
        if !in_own {
            match target {
                Some(drop) => self.drop_tab(from, drop, card),
                // Nowhere: it's back in its place.
                None => {
                    let spec = self.tab_spec(from);
                    let id = spec.id;
                    self.land_tab(card, spec, id);
                }
            }
            self.invalidate();
            return true;
        }
        let e = &mut self.explorer;
        if from < e.tabs.len() {
            let front = e.tabs[e.active_tab].id;
            let t = e.tabs.remove(from);
            e.tabs.insert(to.min(e.tabs.len()), t);
            e.active_tab = e.tabs.iter().position(|t| t.id == front).unwrap_or(0);
        }
        self.save_tabs();
        self.invalidate();
        true
    }

    // --- Sidebar sections, dragged by their headings ----------------------------------------------------

    /// A click on a heading folds its section away to the heading, or opens it again (VEIL Transient's).
    pub(super) fn toggle_section(&mut self, sec: SideSection) {
        let closed = &mut self.settings.sidebar_closed;
        match closed.iter().position(|&s| s == sec) {
            Some(i) => {
                closed.remove(i);
            }
            None => closed.push(sec),
        }
        settings::save(&self.settings);
        self.invalidate();
    }

    pub(super) fn section_press(&mut self, sec: SideSection, y: f32) {
        let top = self.hits.rect_of(Hit::SideHeader(sec)).map_or(y, |r| r.top - 8.0);
        self.explorer.section_drag = Some(SectionDrag { sec, start_y: y, y, grab: y - top, active: false, insert: 0 });
    }

    pub(super) fn section_drag_move(&mut self, y: f32) {
        let Some(d) = self.explorer.section_drag.as_mut() else { return };
        d.y = y;
        if !d.active && (y - d.start_y).abs() > DRAG_START {
            d.active = true;
        }
        if d.active {
            self.invalidate();
        }
    }

    /// Let go: the section moves to its slot (and the order is saved). True when it was a drag.
    pub(super) fn section_release(&mut self) -> bool {
        let Some(d) = self.explorer.section_drag.take() else { return false };
        if !d.active {
            return false;
        }
        // `insert` counts the sections showing (History has none until there is some): it goes before the one it
        // landed above, or after the last one showing.
        let shown: Vec<SideSection> = self.sidebar_items().iter().filter_map(|it| if let SideTarget::Header(s) = it.target { Some(s) } else { None }).filter(|&s| s != d.sec).collect();
        let mut order: Vec<SideSection> = self.settings.sidebar_order.iter().copied().filter(|&s| s != d.sec).collect();
        let at = match shown.get(d.insert) {
            Some(before) => order.iter().position(|s| s == before).unwrap_or(order.len()),
            None => shown.last().and_then(|last| order.iter().position(|s| s == last)).map_or(order.len(), |i| i + 1),
        };
        order.insert(at, d.sec);
        if order != self.settings.sidebar_order {
            self.settings.sidebar_order = order;
            settings::save(&self.settings);
        }
        self.explorer.section_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
        true
    }

    /// The sidebar row `i`'s section and its place among the section's entries, when it can be dragged into
    /// another order (every section's but History's).
    pub(super) fn side_entry(&mut self, i: usize) -> Option<(SideSection, usize)> {
        let items = self.sidebar_items();
        let it = items.get(i)?;
        if it.depth != 1 || !matches!(it.target, SideTarget::Place(_)) {
            return None;
        }
        let head = items[..i].iter().rposition(|x| matches!(x.target, SideTarget::Header(_)))?;
        let SideTarget::Header(sec) = items[head].target else { return None };
        if sec == SideSection::History {
            return None;
        }
        let n = items[head + 1..i].iter().filter(|x| x.depth == 1 && matches!(x.target, SideTarget::Place(_))).count();
        Some((sec, n))
    }

    /// A press on a sidebar row: a bookmark or collection may become a drag of it.
    pub(super) fn side_row_press(&mut self, i: usize, y: f32) {
        let Some((sec, from)) = self.side_entry(i) else { return };
        let top = self.hits.rect_of(Hit::SideRow(i)).map_or(y, |r| r.top);
        self.explorer.side_row_drag = Some(EntryDrag { sec, from, start_y: y, y, grab: y - top, active: false, insert: from });
    }

    pub(super) fn side_row_drag_move(&mut self, y: f32) {
        let Some(d) = self.explorer.side_row_drag.as_mut() else { return };
        d.y = y;
        let started = !d.active && (y - d.start_y).abs() > DRAG_START;
        if started {
            d.active = true;
        }
        let active = d.active;
        if started {
            self.hide_tooltip();
        }
        if active {
            self.invalidate();
        }
    }

    /// Let go: the entry moves to its slot and the order is saved. True when it was a drag (not a click).
    pub(super) fn side_row_release(&mut self) -> bool {
        let Some(d) = self.explorer.side_row_drag.take() else { return false };
        if !d.active {
            return false;
        }
        if d.insert != d.from {
            match d.sec {
                SideSection::Bookmarks => {
                    let b = &mut self.settings.bookmarks;
                    if d.from < b.len() {
                        let it = b.remove(d.from);
                        b.insert(d.insert.min(b.len()), it);
                    }
                }
                sec => {
                    // The section's rows as they show now, by key, with the one dragged moved.
                    let mut order = self.section_keys(sec);
                    if d.from < order.len() {
                        let it = order.remove(d.from);
                        order.insert(d.insert.min(order.len()), it);
                    }
                    if let Some(o) = self.settings.section_order(sec) {
                        *o = order;
                    }
                }
            }
            settings::save(&self.settings);
        }
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
        true
    }

    /// The place keys of a section's top-level rows, in the order they show.
    pub(super) fn section_keys(&mut self, sec: SideSection) -> Vec<String> {
        let items = self.sidebar_items();
        let Some(head) = items.iter().position(|it| matches!(it.target, SideTarget::Header(s) if s == sec)) else { return Vec::new() };
        items[head + 1..]
            .iter()
            .take_while(|it| !matches!(it.target, SideTarget::Header(_)))
            .filter(|it| it.depth == 1)
            .filter_map(|it| if let SideTarget::Place(p) = &it.target { Some(explorer::place_key(p)) } else { None })
            .collect()
    }

    /// A section heading's menu: Reset to default puts its rows back in their own order (sections whose rows can
    /// be dragged). History's clears it.
    pub(super) fn section_menu(&mut self, sec: SideSection, x: f32, y: f32) {
        let e = self.section_entries(sec);
        self.show_menu(super::menus::MenuKind::SideHeader(sec), e, x, y);
    }

    pub(super) fn section_entries(&mut self, sec: SideSection) -> Vec<crate::ui::Entry<super::menus::Action>> {
        let custom = self.settings.section_order(sec).is_some_and(|o| !o.is_empty());
        let hidden = self.hidden_rows(sec);
        let custom = custom || !hidden.is_empty() || self.settings.sidebar_added.iter().any(|a| a.starts_with(&sec.hidden_prefix()));
        let clear = super::explorer_ops::item(super::menus::Action::ClearHistory, 0xE74D, "Clear history\u{2026}", None, true);
        // How many folders History keeps, the menu staying open as it's changed.
        let len = self.settings.history_len;
        let length = crate::ui::Entry::Stepper(crate::ui::Stepper {
            label: "History length".into(),
            value: len.to_string(),
            dec: (len > settings::HISTORY_MIN).then_some(super::menus::Action::HistoryLength(len.saturating_sub(1) as u8)),
            inc: (len < settings::HISTORY_MAX).then_some(super::menus::Action::HistoryLength(len as u8 + 1)),
        });
        // From the folded strip there's nothing to fold.
        if sec == SideSection::History && self.hits.rect_of(Hit::RailIcon(sec)).is_some() {
            return vec![length, crate::ui::Entry::Separator, clear];
        }
        let closed = self.settings.sidebar_closed.contains(&sec);
        let mut e = vec![super::explorer_ops::item(super::menus::Action::ToggleSection(sec), if closed { 0xE70D } else { 0xE70E }, if closed { "Expand" } else { "Collapse" }, None, true)];
        if sec == SideSection::Storage {
            // The drives' space bars, a tick as the view menu's toggles.
            e.push(crate::ui::Entry::Item(crate::ui::MenuItem { icon: None, tint: None, action: super::menus::Action::ToggleDriveSpace, glyph: Some(0xEDA2), label: "Drive space".into(), accel: None, check: Some(self.settings.sidebar_drive_space), enabled: true, current: false }));
        }
        e.push(crate::ui::Entry::Separator);
        if sec == SideSection::Bookmarks {
            // File Explorer's Quick access pins, once: its order is kept; rows drag as any bookmark.
            e.push(super::explorer_ops::item(super::menus::Action::ImportQuickAccess, 0xE896, "Add File Explorer's pinned folders", None, true));
        } else if sec == SideSection::History {
            e.push(length);
            e.push(clear);
        } else {
            // Rows hidden with "Hide from sidebar", brought back one at a time.
            if !hidden.is_empty() {
                let rows = hidden.into_iter().map(|(i, label)| super::explorer_ops::item(super::menus::Action::ShowSideRow(i), 0xE890, &label, None, true)).collect();
                e.push(crate::ui::Entry::Sub(Some(0xE890), "Show hidden items".into(), rows));
            }
            // Puts the rows back in their own order, shows every hidden one again and takes out folders added.
            e.push(super::explorer_ops::item(super::menus::Action::ResetSectionOrder(sec), 0xE72C, "Reset to default", None, custom));
        }
        e
    }

    /// History's length stepped in its menu. Fewer only hides the rest until another folder is opened, so stepping
    /// back up brings them back.
    pub(super) fn set_history_length(&mut self, n: usize) {
        self.settings.history_len = n.clamp(settings::HISTORY_MIN, settings::HISTORY_MAX);
        settings::save(&self.settings);
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    /// A section's hidden rows that would show if they weren't hidden: (index in `sidebar_hidden`, name), in the
    /// order the section lists them.
    fn hidden_rows(&mut self, sec: SideSection) -> Vec<(usize, String)> {
        if !sec.hides() || self.settings.sidebar_hidden.is_empty() {
            return Vec::new();
        }
        let hidden = std::mem::take(&mut self.settings.sidebar_hidden);
        let items = self.sidebar_items();
        self.settings.sidebar_hidden = hidden;
        let Some(head) = items.iter().position(|it| matches!(it.target, SideTarget::Header(s) if s == sec)) else { return Vec::new() };
        items[head + 1..]
            .iter()
            .take_while(|it| !matches!(it.target, SideTarget::Header(_)))
            .filter(|it| it.depth == 1)
            .filter_map(|it| {
                let SideTarget::Place(p) = &it.target else { return None };
                let key = sec.hidden_key(p);
                let i = self.settings.sidebar_hidden.iter().position(|h| h.eq_ignore_ascii_case(&key))?;
                Some((i, it.label.clone()))
            })
            .collect()
    }

    /// "Hide from sidebar" on one of a section's own rows.
    pub(super) fn hide_side_row(&mut self, sec: SideSection, p: &Place) {
        let key = sec.hidden_key(p);
        // The name as the row showed it (a drive's label, a cloud service's name).
        let label = self.sidebar_items().iter().cloned().find(|it| it.depth == 1 && matches!(&it.target, SideTarget::Place(q) if sec.hidden_key(q) == key)).map_or_else(|| p.name(), |it| it.label);
        if !self.settings.sidebar_hidden.iter().any(|h| h.eq_ignore_ascii_case(&key)) {
            self.settings.sidebar_hidden.push(key);
        }
        settings::save(&self.settings);
        self.show_toast(format!("{label} is hidden. Right-click the {} heading to show it again", sec_name(sec)), false);
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    /// A heading's "Show hidden items" pick: that row back where it was.
    pub(super) fn show_side_row(&mut self, i: usize) {
        if i < self.settings.sidebar_hidden.len() {
            self.settings.sidebar_hidden.remove(i);
            settings::save(&self.settings);
        }
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    /// The Bookmarks heading's import: Quick access is read on a thread of its own (the shell), then
    /// `on_quick_access` adds what's new.
    pub(super) fn import_quick_access(&mut self) {
        crate::fileops::spawn_reading(self.hwnd, true, || crate::fileops::Done::QuickAccess(crate::shellplace::quick_access_pins()));
    }

    /// Quick access's pins added at the end of the bookmarks, once each; the sidebar's Places (Desktop, Downloads...)
    /// are left out, as they're there already.
    pub(super) fn on_quick_access(&mut self, pins: Vec<PathBuf>) {
        let places: Vec<PathBuf> = explorer::known_places().into_iter().map(|(_, p, _)| p).collect();
        let added = self.settings.import_bookmarks(&pins, &places);
        if added > 0 {
            self.settings.sidebar_closed.retain(|s| *s != SideSection::Bookmarks);
            settings::save(&self.settings);
            self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        }
        let msg = match (added, pins.is_empty()) {
            (0, true) => "File Explorer has no folders pinned to Quick access".to_string(),
            (0, false) => "Every folder pinned in File Explorer is already in your sidebar".to_string(),
            (1, _) => "Added 1 folder from File Explorer".to_string(),
            (n, _) => format!("Added {n} folders from File Explorer"),
        };
        self.show_toast(&msg, false);
        self.invalidate();
    }

    /// Reset to default: the section's rows in their own order again, none hidden, none added.
    pub(super) fn reset_section_order(&mut self, sec: SideSection) {
        let Some(order) = self.settings.section_order(sec) else { return };
        order.clear();
        let prefix = sec.hidden_prefix();
        self.settings.sidebar_hidden.retain(|h| !h.starts_with(&prefix));
        self.settings.sidebar_added.retain(|a| !a.starts_with(&prefix));
        settings::save(&self.settings);
        self.explorer.row_anim_until = Instant::now() + std::time::Duration::from_millis(400);
        self.invalidate();
    }

    // --- Sidebar width --------------------------------------------------------------------------------

    pub(super) fn sidebar_grip_press(&mut self, x: f32) {
        use super::explorer_view::RAIL_W;
        self.explorer.side_spring = None;
        self.explorer.side_stretch = 0.0;
        self.explorer.rail_fly = None;
        let w = if self.settings.sidebar_rail { RAIL_W } else { self.settings.sidebar_width };
        self.explorer.side_drag = Some((x, w));
    }

    /// Its edge dragged: wider or narrower between its narrowest and widest, giving on the panes' rubber band past
    /// either; pulled in `RAIL_SNAP` past its narrowest it folds to its icon strip, and pulled out of the strip as
    /// far it opens again.
    pub(super) fn sidebar_grip_drag(&mut self, x: f32) {
        use super::explorer_view::{RAIL_SNAP, RAIL_W, SIDEBAR_MAX, SIDEBAR_MIN};
        let Some((x0, w0)) = self.explorer.side_drag else { return };
        let raw = (w0 + x - x0).round();
        let rail = if self.settings.sidebar_rail { raw < RAIL_W + RAIL_SNAP } else { raw < SIDEBAR_MIN - RAIL_SNAP };
        // The strip keeps its one width (it gave on the rubber band, so it seemed to change size);
        // dragged out far enough it opens.
        let stretch = if rail {
            0.0
        } else {
            self.settings.sidebar_width = raw.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
            if raw < SIDEBAR_MIN {
                -rubber(SIDEBAR_MIN - raw)
            } else if raw > SIDEBAR_MAX {
                rubber(raw - SIDEBAR_MAX)
            } else {
                0.0
            }
        };
        self.settings.sidebar_rail = rail;
        self.explorer.side_stretch = stretch;
        self.invalidate();
    }

    pub(super) fn sidebar_grip_release(&mut self) {
        // Let go stretched: it springs back.
        if self.explorer.side_stretch != 0.0 {
            self.explorer.side_spring = Some((self.explorer.side_stretch, Instant::now()));
            self.explorer.side_stretch = 0.0;
            self.invalidate();
        }
        if self.explorer.side_drag.take().is_some() {
            settings::save(&self.settings);
        }
    }

    /// The icon strip's flyout's width, easing back to its default after a double-click on its edge.
    pub(super) fn fly_w(&self) -> f32 {
        let w = self.settings.fly_width;
        match self.explorer.fly_settle {
            Some(s) if s.moving() => s.value(w),
            _ => w,
        }
    }

    pub(super) fn fly_grip_press(&mut self, x: f32) {
        self.explorer.fly_settle = None;
        self.explorer.fly_drag = Some((x, self.settings.fly_width));
    }

    /// The flyout's edge dragged: wider or narrower, between `FLY_MIN` and `FLY_MAX`.
    pub(super) fn fly_grip_drag(&mut self, x: f32) {
        use super::explorer_view::{FLY_MAX, FLY_MIN};
        let Some((x0, w0)) = self.explorer.fly_drag else { return };
        self.settings.fly_width = (w0 + x - x0).round().clamp(FLY_MIN, FLY_MAX);
        self.invalidate();
    }

    pub(super) fn fly_grip_release(&mut self) {
        if self.explorer.fly_drag.take().is_some() {
            settings::save(&self.settings);
        }
    }

    /// Double-click on the flyout's edge: it eases back to its default width.
    pub(super) fn fly_grip_reset(&mut self) {
        self.explorer.fly_settle = Some(crate::motion::Settle::from(self.fly_w()));
        self.settings.fly_width = crate::settings::FLY_WIDTH;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// Double-click on its edge: open at its default width.
    pub(super) fn sidebar_grip_reset(&mut self) {
        self.explorer.side_settle = Some(crate::motion::Settle::from(self.sidebar_w()));
        self.settings.sidebar_width = crate::settings::SIDEBAR_WIDTH;
        self.settings.sidebar_rail = false;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// How far the sidebar's edge is pulled or bouncing past where it rests.
    pub(super) fn sidebar_stretch(&self) -> f32 {
        let e = &self.explorer;
        if e.side_stretch != 0.0 {
            return e.side_stretch;
        }
        e.side_spring.map_or(0.0, |(from, at)| bounce(from, at))
    }

    /// The bounce is still swinging (the frame after it lands too).
    pub(super) fn sidebar_springing(&mut self) -> bool {
        let swinging = self.explorer.side_spring.is_some_and(|(_, at)| motion_on() && at.elapsed().as_secs_f32() < SPRING_SECS);
        swinging || (!swinging && self.explorer.side_spring.take().is_some())
    }

    /// A press on a section's icon on the strip: it may become a drag of it up or down the strip.
    pub(super) fn rail_press(&mut self, sec: SideSection, y: f32) {
        let top = self.hits.rect_of(Hit::RailIcon(sec)).map_or(y, |r| r.top);
        self.explorer.section_drag = Some(SectionDrag { sec, start_y: y, y, grab: y - top, active: false, insert: 0 });
    }

    /// A section's icon on the strip clicked: its flyout opens, or closes if it's the one open.
    pub(super) fn rail_click(&mut self, sec: SideSection) {
        if self.explorer.rail_fly == Some(sec) {
            self.explorer.rail_fly = None;
        } else {
            self.explorer.rail_fly = Some(sec);
            self.explorer.fly_shown = Some(sec);
            self.explorer.side_scroll = 0.0;
            self.explorer.side_anim = None;
        }
        self.invalidate();
    }

    // --- Scrollbar ----------------------------------------------------------------------------------

    /// The list's thumb, as last drawn: its top, its height and the track it runs in.
    fn thumb_geometry(&self) -> Option<(f32, f32, D2D_RECT_F)> {
        let track = self.hits.rect_of(Hit::ExplorerThumb)?;
        let view_h = track.bottom - track.top;
        let content_h = view_h + self.explorer.max_scroll;
        let thumb_h = (view_h * view_h / content_h.max(1.0)).max(28.0);
        let top = track.top + (view_h - thumb_h) * self.explorer.scroll / self.explorer.max_scroll.max(1.0);
        Some((top, thumb_h, track))
    }

    /// A press on the scrollbar: on the thumb it grabs it where it was pressed; elsewhere on the track the
    /// thumb jumps to centre on the pointer first.
    pub(super) fn thumb_press(&mut self, y: f32) {
        let _ = self.explorer.scroll_now();
        self.explorer.anim = None;
        let Some((top, h, _)) = self.thumb_geometry() else { return };
        let offset = if y >= top && y < top + h { y - top } else { h / 2.0 };
        self.explorer.thumb_drag = Some(offset);
        self.thumb_move(y);
    }

    pub(super) fn thumb_move(&mut self, y: f32) {
        let Some(offset) = self.explorer.thumb_drag else { return };
        let Some((_, h, track)) = self.thumb_geometry() else { return };
        let travel = (track.bottom - track.top - h).max(1.0);
        let k = ((y - offset - track.top) / travel).clamp(0.0, 1.0);
        self.explorer.scroll = k * self.explorer.max_scroll;
        self.explorer.anim = None;
        self.invalidate();
    }

    // --- Resize grip    // --- Resize grip (dragging right = wider) -------------------------------------------------------

    pub(super) fn explorer_grip_press(&mut self, x: f32) {
        // From where the edge rests: a bounce still swinging would shift where the sticky zone starts.
        self.explorer.spring = None;
        self.explorer.stretch = 0.0;
        let w = self.explorer_width();
        // Resting on the sticky line: it holds there whichever way it's pulled.
        let (line, on_browse) = self.sticky_target();
        self.explorer.latched = ((w - line).abs() < 1.5 && (!on_browse || self.browsing())).then_some(on_browse);
        self.explorer.last_side = w;
        self.explorer.drag = Some((x, w));
    }

    /// The one sticky line (only the middle one): browse mode's default width, the middle of the
    /// window, and true. When the window leaves no room for browse mode past the card's widest, that is the line
    /// instead (false: the card).
    fn sticky_target(&self) -> (f32, bool) {
        let card = self.sticky_line();
        let browse = self.browse_middle().min(self.explorer_max()).max(card);
        if browse - card >= 24.0 { (browse, true) } else { (card, false) }
    }

    /// While the explorer's edge is dragged towards the middle, a line from the window's top to its bottom shows the
    /// sticky line, where it will hold: over everything (the explorer too), fading in slowly near
    /// it and out away from it or let go (2026-11-14).
    pub(super) fn draw_sticky_guide(&mut self, g: &Gfx) -> bool {
        /// How near (DIPs) the dragged edge brings it in.
        const NEAR: f32 = 240.0;
        if self.view_only {
            return false; // no browse mode to hold at
        }
        let (line, _) = self.sticky_target();
        let near = self.explorer.drag.is_some() && (self.explorer.last_side - line).abs() < NEAR;
        // A slow fade in, three times the usual ease.
        let k = self.fades.get_over(Hit::StickyGuide, near, crate::motion::EASE * 3.0);
        if k <= 0.0 {
            return false;
        }
        // Where the card's edge (its grip line) sits at that width: a solid line the window's whole height.
        let v = self.viewport();
        let (_, wh) = self.size_dip();
        let x = g.snap(v.left + line - MARGIN);
        g.fill(rect(x - 1.0, 0.0, 2.0, wh), gfx::rgba(theme::t().ink, 0.32 * k));
        k < 1.0
    }

    /// One drag covers both widths: the card up to its widest, then browse mode on from there (leaving the photo
    /// at least 200 DIPs); dragged back, it's the card again.
    pub(super) fn explorer_grip_drag(&mut self, x: f32) {
        let Some((x0, w0)) = self.explorer.drag else { return };
        let (ww, _) = self.size_dip();
        let raw = (w0 + (x - x0)).round();
        // An explorer window has no card edge (always browse mode).
        if !self.view_only {
            return;
        }
        // A Looker View window's card: up to its widest and no further (no browse mode), giving a little past either
        // end and bouncing back when let go, as the explorer window's card does.
        if self.view_only {
            let (min, max) = (self.card_min(), self.card_max());
            let w = raw.clamp(min, max);
            self.settings.explorer_width = if w <= min { 0.0 } else { w };
            self.explorer.stretch = if raw > max { rubber(raw - max) } else if raw < min { -rubber(min - raw) } else { 0.0 };
            self.layout_changed();
            return;
        }
        let w = raw.clamp(EXPLORER_MIN, self.explorer_max());
        // One sticky line, in the middle (browse mode's default width; 2026-11-12, there used to be a second at
        // the card's widest). Reaching it, or coming within its radius while moving towards it (a magnet), latches
        // the edge: it's held there, stretching on a rubber band towards the pointer, until pulled `STICK` off either
        // side, when it lets go with a bounce. Everywhere else the edge follows the pointer: the card up to its
        // widest, browse mode past that.
        const STICK: f32 = 96.0;
        let card_line = self.sticky_line();
        let (line, on_line_browse) = self.sticky_target();
        let prev = self.explorer.last_side;
        self.explorer.last_side = w;
        let now = Instant::now();
        let before = self.explorer_width();
        let mut just_latched = false;
        if self.explorer.latched.is_none() {
            let crossed = (prev < line) != (w < line) || w == line;
            let towards = (w > prev && w < line) || (w < prev && w > line);
            if crossed || (towards && (w - line).abs() <= STICK - 8.0) {
                self.explorer.latched = Some(on_line_browse);
                just_latched = true;
            }
        } else if (w - line).abs() >= STICK {
            // Pulled free: still held, gliding to the pointer and following it.
            self.explorer.latched = None;
            self.explorer.spring = Some((BOUNCE * (w - line).signum(), now));
            self.explorer.width_settle = Some(crate::motion::Settle::over(before, EDGE_SECS));
        }
        // Grabbed by the line (the magnet reaches out up to 88 DIPs): the edge glides onto it, never jumps.
        if just_latched {
            self.explorer.width_settle = Some(crate::motion::Settle::over(before, EDGE_SECS));
        }
        let was = self.browsing();
        match self.explorer.latched {
            Some(on_browse) => {
                let d = w - line;
                let pull = if just_latched { d.clamp(-STICK * 0.5, STICK * 0.5) } else { d };
                self.explorer.stretch = pull.signum() * rubber(pull.abs());
                self.settings.explorer_width = card_line;
                if on_browse {
                    self.settings.browse_share = 0.0; // the default: half of whatever size the window is
                    if !was {
                        self.explorer.browse.set([1.0], now);
                        self.explorer.focused = true;
                    }
                } else if was {
                    self.explorer.browse.set([0.0], now);
                }
            }
            None => {
                self.explorer.stretch = 0.0;
                if w > card_line {
                    if !was {
                        self.settings.explorer_width = card_line;
                        self.explorer.browse.set([1.0], now);
                        self.explorer.focused = true;
                    }
                    self.settings.browse_share = w / ww;
                    // Pulled on past its widest, the same give and bounce as at the narrowest.
                    let max = self.explorer_max();
                    if raw > max {
                        self.explorer.stretch = rubber(raw - max);
                    }
                } else {
                    if was {
                        self.explorer.browse.set([0.0], now);
                    }
                    // No narrower than its default; dragged down to it, it's the default again (a quarter of
                    // whatever size the window is). Pulled on past it, it gives a little on the same rubber band
                    // as the sticky line and bounces back when let go.
                    let min = self.card_min();
                    self.settings.explorer_width = if w <= min { 0.0 } else { w };
                    if raw < min {
                        self.explorer.stretch = -rubber(min - raw);
                    }
                }
            }
        }
        self.layout_changed();
    }

    pub(super) fn explorer_grip_release(&mut self) {
        // Let go in the sticky zone: it springs back to where it rests.
        if self.explorer.stretch != 0.0 {
            self.explorer.spring = Some((self.explorer.stretch, Instant::now()));
            self.explorer.stretch = 0.0;
            self.layout_changed();
        }
        if self.explorer.drag.take().is_some() {
            settings::save(&self.settings);
            self.invalidate();
        }
    }

    /// Double-click: browse mode back to its default width, the card to its own.
    pub(super) fn explorer_grip_reset(&mut self) {
        self.explorer.drag = None;
        // It eases from where it is to its default.
        self.explorer.width_settle = Some(crate::motion::Settle::over(self.explorer_width(), EDGE_SECS));
        if self.browsing() {
            self.settings.browse_share = 0.0;
            settings::save(&self.settings);
            self.layout_changed();
            return;
        }
        self.settings.explorer_width = 0.0; // back to a quarter of the window
        settings::save(&self.settings);
        self.layout_changed();
    }

    // --- Dragging rows onto folders -----------------------------------------------------------------

    /// A press on a row may become a drag of it (and the rest of the selection, if it's selected).
    pub(super) fn explorer_row_press(&mut self, vi: usize, x: f32, y: f32) {
        // Nothing drags out of the Recycle Bin (its files carry the bin's names: Restore puts them back).
        if self.explorer.place == Some(Place::RecycleBin) {
            return;
        }
        let Some(r) = self.explorer.row(vi).cloned() else { return };
        let paths = if self.explorer.is_selected(&r.path) { self.explorer.targets() } else { vec![r.path] };
        self.explorer.row_drag = Some(RowDrag { start: (x, y), paths, active: false, target: None, target_rect: None, opened: Instant::now(), archive: None, into: None, external: None, right: false, side: None, folders: None });
    }

    /// Whether a press at (x, y) on the list starts a selection rectangle rather than a drag of rows: on empty
    /// space, or on a row away from its Name column (Windows' details view, VEIL Transient's).
    pub(super) fn marquee_starts_at(&self, x: f32, row: bool) -> bool {
        // A grid: from empty space only (a cell is all name).
        if self.explorer.grid.is_some() {
            return !row;
        }
        let Some((_, _, (n0, n1))) = self.explorer.list_geom else { return false };
        !row || x < n0 || x > n1
    }

    pub(super) fn marquee_press(&mut self, x: f32, y: f32) {
        if let Some(g) = self.explorer.grid.clone() {
            self.grid_marquee_press(g, x, y);
            return;
        }
        let Some((list, _, _)) = self.explorer.list_geom else { return };
        let (scroll, _) = self.explorer.scroll_now();
        let add = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let before = if add { self.explorer.selected.clone() } else { HashSet::new() };
        self.explorer.marquee = Some(Marquee { start: (x, y - list.top + scroll), pointer: (x, y), active: false, before, rows: None });
    }

    /// The pointer moved with the rectangle held: past a few DIPs it selects what it crosses (scrolling the list
    /// when it's dragged past its top or bottom).
    pub(super) fn marquee_move(&mut self, x: f32, y: f32) {
        if let Some(g) = self.explorer.grid.clone() {
            self.grid_marquee_move(g, x, y);
            return;
        }
        let Some((list, rh, _)) = self.explorer.list_geom else { return };
        let (scroll, _) = self.explorer.scroll_now();
        let Some(m) = &mut self.explorer.marquee else { return };
        m.pointer = (x, y);
        let (sx, sy) = m.start;
        if !m.active {
            let py = y - list.top + scroll;
            if (x - sx).abs() + (py - sy).abs() <= DRAG_START {
                return;
            }
            m.active = true;
        }
        // Past the list's top or bottom: it scrolls, as far as the pointer is out.
        let out = if y < list.top { y - list.top } else if y > list.bottom { y - list.bottom } else { 0.0 };
        if out != 0.0 {
            let e = &mut self.explorer;
            let (now, _) = e.scroll_now();
            e.anim = None;
            e.scroll = (now + out * 0.5).clamp(0.0, e.max_scroll.max(0.0));
        }
        let (scroll, _) = self.explorer.scroll_now();
        let py = y.clamp(list.top, list.bottom) - list.top + scroll;
        let (top, bottom) = (sy.min(py), sy.max(py));
        let n = self.explorer.view.len();
        let rows: Vec<usize> = self.explorer.spots(rh).between(top, bottom, n).collect();
        let cursor = if py >= sy { rows.last() } else { rows.first() }.copied();
        self.marquee_select(rows, cursor);
    }

    /// The rows under the selection rectangle now (view indexes) and the one the cursor goes to: only the rows
    /// that came in or went out since the last move change the selection.
    pub(super) fn marquee_select(&mut self, rows: Vec<usize>, cursor: Option<usize>) {
        let Some(mut m) = self.explorer.marquee.take() else { return };
        let old = m.rows.replace(rows.clone());
        let before = &m.before;
        let e = &mut self.explorer;
        match old {
            Some(old) if old == rows => {}
            Some(old) => {
                // Both in order (the list's are a run, the grid's sorted here): one walk finds what left and came.
                let sorted = |mut v: Vec<usize>| {
                    if !v.is_sorted() {
                        v.sort_unstable();
                    }
                    v
                };
                let (old, now) = (sorted(old), sorted(rows));
                let (mut gone, mut came) = (Vec::new(), Vec::new());
                let (mut i, mut j) = (0, 0);
                while i < old.len() || j < now.len() {
                    match (old.get(i), now.get(j)) {
                        (Some(a), Some(b)) if a == b => {
                            i += 1;
                            j += 1;
                        }
                        (Some(a), Some(b)) if a < b => {
                            gone.push(*a);
                            i += 1;
                        }
                        (Some(a), None) => {
                            gone.push(*a);
                            i += 1;
                        }
                        (_, Some(b)) => {
                            came.push(*b);
                            j += 1;
                        }
                        (None, None) => break,
                    }
                }
                for vi in gone {
                    if let Some(r) = e.view.get(vi).and_then(|&i| e.rows.get(i)) {
                        let k = explorer::norm(&r.path);
                        if !before.contains(&k) {
                            e.selected.remove(&k);
                        }
                    }
                }
                for vi in came {
                    if let Some(r) = e.view.get(vi).and_then(|&i| e.rows.get(i)) {
                        e.selected.insert(explorer::norm(&r.path));
                    }
                }
            }
            None => {
                e.selected = before.clone();
                for &vi in &rows {
                    if let Some(r) = e.view.get(vi).and_then(|&i| e.rows.get(i)) {
                        e.selected.insert(explorer::norm(&r.path));
                    }
                }
            }
        }
        self.explorer.marquee = Some(m);
        if let Some(c) = cursor.and_then(|vi| self.explorer.row(vi)).map(|r| r.path.clone()) {
            self.explorer.cursor = Some(c);
        }
        self.invalidate();
    }

    /// The rows changed under a selection rectangle being dragged: what it crosses now is selected.
    pub(super) fn marquee_again(&mut self) {
        if let Some((x, y)) = self.explorer.marquee.as_ref().filter(|m| m.active).map(|m| m.pointer) {
            self.marquee_move(x, y);
        }
    }

    /// Let go of the rectangle: true when it selected (not a click, which picks or clears as before).
    pub(super) fn marquee_release(&mut self) -> bool {
        let active = self.explorer.marquee.take().is_some_and(|m| m.active);
        if active {
            self.invalidate();
        }
        active
    }

    /// The mouse moved with a row pressed: past a few DIPs it's a drag, and the folder under it the target.
    pub(super) fn explorer_row_drag(&mut self, x: f32, y: f32) {
        let Some(d) = &self.explorer.row_drag else { return };
        let active = d.active || (x - d.start.0).abs() + (y - d.start.1).abs() > DRAG_START;
        if !active {
            return;
        }
        // Out of the window: Windows' own drag takes the rows to another app (VEIL Transient's).
        let (w, h) = (self.client_w as f32 / self.scale(), self.client_h as f32 / self.scale());
        let external = self.explorer.row_drag.as_ref().is_some_and(|d| d.external.is_some());
        if !external && (x < 0.0 || y < 0.0 || x >= w || y >= h) {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), explorer::WM_DRAG_OUT, WPARAM(0), LPARAM(0));
            }
            return;
        }
        // Folders on a section's heading or between its rows: into the section. Else the folder under the pointer.
        let side = self.side_drop_at(x, y);
        // (Files in an archive aren't deleted by dragging them to the Recycle Bin.)
        let packed = self.explorer.row_drag.as_ref().is_some_and(|d| d.archive.is_some());
        let target = if side.is_some() { None } else { self.drop_target_at(x, y).filter(|(t, _)| !packed || !explorer::is_bin_target(t)) };
        // Over an archive's card: into the archive (files only; its own rows aren't dropped back in).
        let into = if target.is_none() { self.archive_drop_at(x, y) } else { None };
        let archive = self.archive.as_ref().map(|a| a.path.clone());
        let started = self.explorer.row_drag.as_ref().is_some_and(|d| !d.active);
        if let Some(d) = &mut self.explorer.row_drag {
            if !d.active {
                d.opened = Instant::now();
            }
            d.active = true;
            d.side = side.map(|s| s.0);
            if let (Some((dir, r)), Some(ar)) = (into, archive) {
                d.target_rect = r;
                d.target = Some(ar);
                d.into = Some(dir);
            } else {
                d.target_rect = side.filter(|s| s.0.acts()).map(|s| s.1).or(target.as_ref().map(|t| t.1));
                d.target = target.map(|t| t.0);
                d.into = None;
            }
        }
        // Over the list away from a folder row (a file's row, the empty space): the folder showing (a drag in from
        // another app, or rows dragged into a folder that sprang open).
        if self.explorer.row_drag.as_ref().is_some_and(|d| d.target.is_none() && d.archive.is_none()) {
            let over = self.hit(x, y);
            let over_list = matches!(over, Some(Hit::ExplorerList | Hit::ExplorerCard | Hit::ExplorerRow(_) | Hit::RowArrow(_) | Hit::RowSize(_) | Hit::GroupHead(_)));
            // Over what's in a folder open in the list: that folder (without this, letting go of a file on its own row
            // moved it out to the folder showing).
            let inner = match over {
                Some(Hit::ExplorerRow(vi) | Hit::RowArrow(vi) | Hit::RowSize(vi)) => self.explorer.tree_drop(vi),
                _ => super::explorer_tree::TreeDrop::List,
            };
            let (dest, area) = match inner {
                // Anywhere on the Recycle Bin's list deletes them, as on its row in the sidebar.
                super::explorer_tree::TreeDrop::List if self.explorer.place == Some(Place::RecycleBin) => (Some(PathBuf::from(explorer::BIN_TARGET)), self.explorer.drop_area),
                super::explorer_tree::TreeDrop::List => (self.write_dest(), self.explorer.drop_area),
                super::explorer_tree::TreeDrop::Into(dir, folder_row) => {
                    let row = folder_row.and_then(|v| self.hits.rect_of(Hit::ExplorerRow(v))).or_else(|| self.hits.at(x, y).and_then(|h| self.hits.rect_of(h)));
                    (Some(dir), row)
                }
                super::explorer_tree::TreeDrop::Nowhere => (None, None),
            };
            if let (true, Some(folder)) = (over_list, dest) {
                // The list lights up whole, as VEIL Transient's does (nothing lit here).
                if let Some(d) = self.explorer.row_drag.as_mut() {
                    let all_here = d.paths.iter().all(|p| p.parent().is_some_and(|q| explorer::same_path(q, &folder)));
                    let inside = d.paths.iter().any(|p| explorer::within(&folder, p));
                    if !all_here && !inside {
                        d.target = Some(folder);
                        d.target_rect = area;
                    }
                }
            }
        }
        if started {
            self.hide_tooltip();
        }
        self.spring_follow();
        self.invalidate();
    }

    /// A drag moved: the folder it rests on starts its spring-loading time again when it changes.
    fn spring_follow(&mut self) {
        if !self.settings.spring_folders {
            return;
        }
        // Not the folder showing (the list's own drop target), in the pane the pointer is over.
        let over = match self.hit(self.mouse.0, self.mouse.1) {
            Some(Hit::OtherPane(i)) => self.dual.as_ref().and_then(|d| d.parked.get(i as usize)).map(|p| &*p.ex),
            _ => Some(&self.explorer),
        };
        let showing = over.and_then(|e| e.folder());
        let target = self
            .explorer
            .row_drag
            .as_ref()
            .filter(|d| d.archive.is_none() && d.into.is_none())
            .and_then(|d| d.target.clone())
            .filter(|t| !explorer::is_bin_target(t))
            .filter(|t| showing.as_ref().is_none_or(|f| !explorer::same_path(f, t)))
            // Nor one already open in that list.
            .filter(|t| over.is_none_or(|e| !(e.tree_on() && e.is_open(t))));
        let same = self.explorer.springload.as_ref().is_some_and(|s| s.target == target);
        if same {
            return;
        }
        match &mut self.explorer.springload {
            Some(s) => {
                s.target = target;
                s.since = Instant::now();
            }
            None if target.is_some() => self.explorer.springload = Some(SpringLoad { target, since: Instant::now(), home: None, others: Vec::new() }),
            None => return,
        }
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_SPRING, 120, None);
        }
    }

    /// `TIMER_SPRING`: a drag rested long enough on a folder opens it (a tab comes to the front); once the drag is
    /// over, back to where it started.
    pub(super) fn spring_tick(&mut self) {
        let dragging = self.explorer.row_drag.as_ref().is_some_and(|d| d.active);
        let Some(s) = &mut self.explorer.springload else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SPRING);
            }
            return;
        };
        if !dragging {
            let home = s.home.take();
            let others = std::mem::take(&mut s.others);
            self.explorer.springload = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SPRING);
            }
            if let Some((tab, place)) = home {
                self.spring_home(tab, place);
            }
            for (key, tab, place) in others {
                self.with_pane(key, |a| a.spring_home(tab, place));
            }
            return;
        }
        let Some(target) = s.target.clone().filter(|_| s.since.elapsed().as_millis() >= SPRING_MS) else { return };
        s.target = None;
        match self.hit(self.mouse.0, self.mouse.1) {
            // Over another pane: its folder or tab opens there, not in the pane the drag came from.
            Some(Hit::OtherPane(i)) => {
                let inner = self.other_pane_hit(self.mouse.0, self.mouse.1);
                let at = self.dual.as_ref().and_then(|d| d.parked.get(i as usize)).map(|p| (p.ex.pane_key(), p.ex.active_tab, p.ex.place.clone()));
                if let (Some((key, tab, place)), Some(s)) = (at, self.explorer.springload.as_mut()) {
                    if !s.others.iter().any(|(k, ..)| *k == key) {
                        s.others.push((key, tab, place));
                    }
                }
                self.with_parked(i as usize, |a| match inner {
                    Some(Hit::Tab(j) | Hit::TabClose(j)) => a.switch_tab(j as usize),
                    _ => a.explorer_go(Place::Folder(target.clone()), false),
                });
            }
            hit => {
                if let Some(s) = self.explorer.springload.as_mut().filter(|s| s.home.is_none()) {
                    s.home = Some((self.explorer.active_tab, self.explorer.place.clone()));
                }
                match hit {
                    Some(Hit::Tab(i) | Hit::TabClose(i)) => self.switch_tab(i as usize),
                    _ => self.explorer_go(Place::Folder(target.clone()), false),
                }
            }
        }
        // Under the pointer now is the opened folder: a drop goes into it (until the pointer moves on), its list lit
        // (the pane's area as last drawn: a pane keeps its shape when its folder changes).
        let area = match self.hit(self.mouse.0, self.mouse.1) {
            Some(Hit::OtherPane(i)) => self.dual.as_ref().and_then(|d| d.parked.get(i as usize)).and_then(|p| p.ex.drop_area),
            _ => self.explorer.drop_area,
        };
        if let Some(d) = self.explorer.row_drag.as_mut() {
            let ok = !d.paths.iter().all(|p| p.parent().is_some_and(|q| explorer::same_path(q, &target))) && !d.paths.iter().any(|p| explorer::within(&target, p));
            d.target_rect = if ok { area } else { None };
            d.target = ok.then_some(target);
        }
        self.invalidate();
    }

    /// After a spring-loaded drag: back to the tab and place the pane was at.
    fn spring_home(&mut self, tab: usize, place: Option<Place>) {
        if tab != self.explorer.active_tab && tab < self.explorer.tabs.len() {
            self.switch_tab(tab);
        }
        if let Some(p) = place.filter(|p| self.explorer.place.as_ref().is_none_or(|q| !q.same(p))) {
            self.explorer_go(p, false);
        }
    }

    /// The folder a drop at (x, y) would go into: a folder row (not one being dragged), a crumb, a sidebar
    /// folder. Never the folder the items are already all in, nor one inside what's dragged.
    pub(super) fn drop_target_at(&mut self, x: f32, y: f32) -> Option<(PathBuf, D2D_RECT_F)> {
        let dragged = self.explorer.row_drag.as_ref().map(|d| d.paths.clone()).unwrap_or_default();
        let hit = self.hit(x, y)?;
        // A tab's close button is the tab, a folder's arrow its row.
        let hit = match hit {
            Hit::TabClose(i) => Hit::Tab(i),
            Hit::RowArrow(vi) | Hit::RowSize(vi) => Hit::ExplorerRow(vi),
            Hit::SideChevron(i) => Hit::SideRow(i),
            h => h,
        };
        // Another pane: what's under the pointer there (app/panes.rs).
        if let Hit::OtherPane(i) = hit {
            let (folder, r) = self.other_pane_target(i as usize, x, y)?;
            if dragged.iter().any(|d| explorer::within(&folder, d)) || dragged.iter().all(|d| d.parent().is_some_and(|p| explorer::same_path(p, &folder))) {
                return None;
            }
            return Some((folder, r));
        }
        let folder = match hit {
            // (Not into a deleted folder: what's dropped there would go when the bin is emptied.)
            Hit::ExplorerRow(_) if self.explorer.place == Some(Place::RecycleBin) => return None,
            Hit::ExplorerRow(vi) => self.explorer.row(vi).filter(|r| r.is_folder()).map(|r| r.path.clone())?,
            Hit::ColumnRow(p, i) => self.explorer.cols.panes.get(p as usize).filter(|c| c.place != Place::RecycleBin)?.rows.get(i).filter(|r| r.is_folder()).map(|r| r.path.clone())?,
            Hit::Crumb(i) => explorer::crumbs(self.explorer.place.as_ref()?).get(i)?.folder()?.to_path_buf(),
            Hit::SideRow(i) => match &self.sidebar_items().get(i)?.target {
                SideTarget::Place(Place::Folder(p)) => p.clone(),
                // The Recycle Bin: a drop recycles (not what's already in it, which can't be dragged).
                SideTarget::Place(Place::RecycleBin) => PathBuf::from(explorer::BIN_TARGET),
                _ => return None,
            },
            // Another tab's folder (VEIL Transient's: drop onto a tab).
            Hit::Tab(i) => match self.tab_place(i as usize)? {
                Place::Folder(p) => p,
                _ => return None,
            },
            _ => return None,
        };
        let r = self.hits.rect_of(hit)?;
        if dragged.iter().any(|d| explorer::within(&folder, d)) {
            return None;
        }
        if dragged.iter().all(|d| d.parent().is_some_and(|p| explorer::same_path(p, &folder))) {
            return None;
        }
        Some((folder, r))
    }

    /// The button came up: a drag drops (moving, or copying with Ctrl or onto another drive); a press that
    /// never became a drag was a click. True when it was a drag.
    pub(super) fn explorer_row_release(&mut self) -> bool {
        let Some(d) = self.explorer.row_drag.take() else { return false };
        if !d.active {
            return false;
        }
        if let Some(s) = d.side {
            self.drop_into_section(s, d.paths);
            return true;
        }
        if let Some(dest) = d.target {
            if let Some(src) = d.archive {
                // Archive rows onto a folder: extracted there.
                self.archive_drop_out(src, dest);
            } else if let Some(dir) = d.into {
                // Files onto an archive: added to it.
                self.archive_drop_in(d.paths, dir);
            } else if explorer::is_bin_target(&dest) {
                self.recycle_many(d.paths, None);
            } else {
                match self.drop_op(&d.paths, &dest) {
                    DropOp::Link => self.make_shortcuts(d.paths, dest, crate::fileops::Origin::User),
                    op => self.explorer_transfer(d.paths, dest, op == DropOp::Copy),
                }
            }
        }
        self.invalidate();
        true
    }

    /// What a drop of `paths` into `dest` does now: a right-drag asks; Alt, or Ctrl+Shift, makes shortcuts (not of
    /// files that aren't on disk); else `drop_copies`.
    pub(super) fn drop_op(&self, paths: &[PathBuf], dest: &Path) -> DropOp {
        let d = self.explorer.row_drag.as_ref();
        let ext = d.and_then(|d| d.external);
        let (right, alt, ctrl, shift) = match ext {
            Some(e) => (e.keys & 0x2 != 0, e.keys & 0x20 != 0, e.keys & MK_CONTROL_BIT != 0, e.keys & MK_SHIFT_BIT != 0),
            None => unsafe {
                (d.is_some_and(|d| d.right), GetKeyState(VK_MENU.0 as i32) < 0, GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0)
            },
        };
        if right {
            return DropOp::Ask;
        }
        if (alt || (ctrl && shift)) && !ext.is_some_and(|e| e.virtual_files) {
            return DropOp::Link;
        }
        if self.drop_copies(paths, dest) { DropOp::Copy } else { DropOp::Move }
    }

    /// Shortcuts to `paths` in `dest`, on a thread.
    pub(super) fn make_shortcuts(&mut self, paths: Vec<PathBuf>, dest: PathBuf, origin: crate::fileops::Origin) {
        crate::fileops::spawn(self.hwnd, true, move || {
            let (made, failed) = crate::fileops::make_shortcuts(&paths, &dest);
            crate::fileops::Done::Shortcuts { dest, made, failed, origin }
        });
    }

    /// Shortcuts made: on the undo list (or the redo list, undoing), and said.
    pub(super) fn on_shortcuts(&mut self, dest: PathBuf, made: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)>, origin: crate::fileops::Origin) {
        use crate::fileops::Origin;
        let n = made.len();
        let what = if n == 1 { "a shortcut".to_string() } else { format!("{n} shortcuts") };
        if n > 0 {
            self.record_step(super::explorer_ops::Step::Shortcuts(made), origin);
        }
        if origin == Origin::Redo && failed.is_empty() {
            self.show_tab_toast("Redo", false);
            self.explorer_refresh();
            return;
        }
        match failed.first() {
            Some((p, why)) if n == 0 => self.show_tab_toast(format!("Couldn't make a shortcut to {}: {why}", explorer::folder_name(p)), false),
            Some(_) => self.show_tab_toast(format!("Made {what} in {} ({} couldn't)", explorer::folder_name(&dest), failed.len()), false),
            None if n > 0 && origin == Origin::User => self.show_undo_toast(format!("Made {what} in {}", explorer::folder_name(&dest))),
            None if n > 0 => self.show_tab_toast(format!("Made {what} in {}", explorer::folder_name(&dest)), false),
            None => {}
        }
        self.explorer_refresh();
    }

    /// A right-drag dropped: Explorer's menu of what to do, in Looker's style.
    pub(super) fn ask_drop(&mut self, pending: PendingDrop, x: f32, y: f32) {
        use super::explorer_ops::item;
        use super::menus::Action;
        use crate::ui::Entry;
        let virt = pending.virtual_files.is_some();
        let e = vec![
            Entry::Heading(format!("Into {}", explorer::folder_name(&pending.dest))),
            item(Action::DropHere(0), 0xE8C8, "Copy here", None, true),
            item(Action::DropHere(1), 0xE8DE, "Move here", None, pending.can_move && !virt),
            item(Action::DropHere(2), 0xE71B, "Create shortcuts here", None, !virt),
            Entry::Separator,
            item(Action::DropHere(3), 0xE711, "Cancel", None, true),
        ];
        self.explorer.pending_drop = Some(pending);
        self.show_menu(super::menus::MenuKind::DropHere, e, x, y);
    }

    /// The right-drag menu's pick.
    pub(super) fn drop_here(&mut self, action: super::menus::Action) {
        use super::menus::Action;
        let Some(p) = self.explorer.pending_drop.take() else { return };
        match (action, p.virtual_files) {
            (Action::DropHere(0), Some((agile, items))) => {
                let dest = p.dest;
                crate::fileops::spawn(self.hwnd, false, move || {
                    let written = crate::virtualdrop::write_from(&agile, &items, &dest);
                    crate::fileops::Done::VirtualDropped { written, open: false }
                });
            }
            (Action::DropHere(0), None) => self.explorer_transfer(p.paths, p.dest, true),
            (Action::DropHere(1), None) => self.explorer_transfer(p.paths, p.dest, false),
            (Action::DropHere(2), None) => self.make_shortcuts(p.paths, p.dest, crate::fileops::Origin::User),
            _ => {}
        }
    }

    /// Explorer's rules: Ctrl copies, Shift moves, and across drives it copies.
    pub(super) fn drop_copies(&self, paths: &[PathBuf], dest: &Path) -> bool {
        let (ctrl, shift) = self.drag_in_keys().unwrap_or_else(|| unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) });
        if ctrl || self.explorer.row_drag.as_ref().and_then(|d| d.external).is_some_and(|e| e.virtual_files) {
            return true;
        }
        if shift {
            return false;
        }
        let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
        paths.first().is_some_and(|p| drive(p) != drive(dest))
    }

    // --- Tooltips -----------------------------------------------------------------------------------

    pub(super) fn explorer_tooltip(&mut self, h: Hit) -> Option<String> {
        match h {
            // The full text of the cell under the pointer: a cut-off one's, and always the name,
            // the same plain tooltip for a file Looker can't open (2026-11-11).
            Hit::ExplorerRow(_) => {
                let (mx, my) = self.mouse;
                self.explorer.cell_tips.iter().find(|(r, _)| ui::contains(r, mx, my)).map(|(_, text)| text.clone())
            }
            // Any tab, in front or not, cut off or not: its folder's path (else its place's name), as the text
            // editor's tabs (only a cut-off title had one).
            Hit::Tab(i) => match self.tab_place(i as usize) {
                Some(Place::Folder(f)) => Some(f.to_string_lossy().into_owned()),
                Some(p) => Some(p.name()),
                None => self.strip_tip(i as usize),
            },
            // A crumb: that folder's own path (a drive's, This PC's name), cut off or not.
            // (Not over the popup a right-click on it opened.)
            Hit::Crumb(_) | Hit::CrumbMore if self.explorer.path_edit.is_some() => None,
            Hit::Crumb(i) => {
                let place = self.explorer.place.clone()?;
                explorer::crumbs(&place).get(i).map(|p| match p {
                    Place::Folder(f) => f.to_string_lossy().into_owned(),
                    other => other.name(),
                })
            }
            Hit::CrumbMore => Some(self.explorer.hidden_crumbs.iter().map(Place::name).collect::<Vec<_>>().join("  \u{203A}  ")),
            Hit::ExplorerBack => Some(tip("Back", Cmd::Back)),
            Hit::ExplorerForward => Some(tip("Forward", Cmd::Forward)),
            Hit::ExplorerUp => Some(tip("Up", Cmd::Up)),
            Hit::ExplorerRefresh => Some(tip("Refresh", Cmd::Refresh)),
            Hit::ExplorerHistory => Some("Recent folders".into()),
            Hit::ExplorerLayout => Some(self.view_tooltip()),
            Hit::ExplorerSort => Some(self.list_sort_tooltip()),
            Hit::ExplorerCommand(i) => Some(
                match i {
                    0 => "New".into(),
                    1 => tip("Cut", Cmd::Cut),
                    2 => tip("Copy", Cmd::Copy),
                    3 => tip("Paste", Cmd::Paste),
                    4 => tip("Rename", Cmd::Rename),
                    5 => "Share".into(),
                    _ => tip("Delete", Cmd::Delete),
                },
            ),
            Hit::ExplorerPreview => Some(tip(if self.preview_closed() { "Open the Inspector" } else { "Close the Inspector" }, Cmd::Preview)),
            Hit::InspectorSide => Some("Inspector position".into()),
            Hit::TabNew => Some(tip("New tab", Cmd::NewTab)),
            Hit::TabClose(_) => Some(tip("Close tab", Cmd::CloseTab)),
            Hit::RailIcon(sec) => self.sidebar_items().iter().cloned().find(|it| it.target == SideTarget::Header(sec)).map(|it| it.label),
            // A sidebar folder's path; anything else there (This PC, a collection) its name.
            Hit::SideRow(i) => {
                let it = self.sidebar_items().iter().cloned().nth(i)?;
                match it.target {
                    // A Storage drive: how much is used and free under its path.
                    SideTarget::Place(Place::Folder(p)) if it.depth == 1 && it.node.as_ref().is_some_and(|k| k.starts_with("d:")) && crate::drivespace::has_bar(&p) => {
                        let path = p.to_string_lossy().into_owned();
                        Some(match crate::drivespace::get(&p, self.hwnd) {
                            Some((free, total)) => format!("{path}\n{} used, {} free of {}", space_text(total.saturating_sub(free)), space_text(free), space_text(total)),
                            None => path,
                        })
                    }
                    SideTarget::Place(Place::Folder(p)) => Some(p.to_string_lossy().into_owned()),
                    _ => Some(it.label),
                }
            }
            _ => None,
        }
    }

    /// Where a tooltip for `h` hangs from: a row's from the cell under the pointer, else the hit's own rect.
    pub(super) fn explorer_tip_anchor(&self, h: Hit) -> Option<D2D_RECT_F> {
        if let Hit::ExplorerRow(_) = h {
            let (mx, my) = self.mouse;
            if let Some((r, _)) = self.explorer.cell_tips.iter().find(|(r, _)| ui::contains(r, mx, my)) {
                return Some(*r);
            }
        }
        self.hits.rect_of(h)
    }

    /// The pointer moved over the list: crossing into another cell of the same row starts its tooltip afresh.
    pub(super) fn explorer_tip_moved(&mut self, x: f32, y: f32) {
        if !matches!(self.hover, Some(Hit::ExplorerRow(_))) {
            self.explorer.tip_cell = None;
            return;
        }
        let cell = self.explorer.cell_tips.iter().position(|(r, _)| ui::contains(r, x, y));
        if cell != self.explorer.tip_cell {
            self.explorer.tip_cell = cell;
            self.hide_tooltip();
            if cell.is_some() && self.menu.is_none() {
                unsafe {
                    SetTimer(Some(self.hwnd), super::TIMER_TOOLTIP, ui::TOOLTIP_DELAY_MS, None);
                }
            }
        }
    }

    /// The crumbs "…" hides, for its menu.
    pub(super) fn hidden_crumbs(&self) -> Vec<Place> {
        self.explorer.hidden_crumbs.clone()
    }

    /// The click on `h` ends a press that closed its own popup (`explorer_press_focus`): nothing more to do.
    pub(super) fn popup_toggled_off(&mut self, h: Hit) -> bool {
        self.explorer.popup_toggled.take() == Some(h)
    }

    /// The crumb of where you are.
    pub(super) fn last_crumb(&self) -> Option<usize> {
        self.explorer.place.as_ref().and_then(|p| explorer::crumbs(p).len().checked_sub(1))
    }

    /// A crumb was clicked: a parent folder opens; the last one (where you are) turns the row into the text box.
    pub(super) fn crumb_click(&mut self, i: usize) {
        let Some(place) = self.explorer.place.clone() else { return };
        let all = explorer::crumbs(&place);
        match all.get(i) {
            Some(p) if i + 1 < all.len() => self.explorer_crumb(p.clone()),
            _ => self.explorer_edit_path(),
        }
    }

    /// A press decides who has the keys: anywhere in the explorer, it does; on the photo or the toolbar, it
    /// lets go (a rename commits, the filter and path boxes let go of the keys).
    pub(super) fn explorer_press_focus(&mut self, h: Option<Hit>) {
        let inside = matches!(
            h,
            Some(
                Hit::ExplorerCard
                    | Hit::ExplorerList
                    | Hit::ExplorerRow(_)
                    | Hit::RowArrow(_)
                    | Hit::RowSize(_)
                    | Hit::GroupHead(_)
                    | Hit::ExplorerSignIn
                    | Hit::ExplorerBack
                    | Hit::ExplorerForward
                    | Hit::ExplorerUp
                    | Hit::ExplorerRefresh
                    | Hit::ExplorerHistory
                    | Hit::ExplorerLayout
                    | Hit::ExplorerSort
                    | Hit::ExplorerPreview
                    | Hit::InspectorSide
                    | Hit::ExplorerCommand(_)
                    | Hit::Tab(_)
                    | Hit::TabClose(_)
                    | Hit::TabNew
                    | Hit::Crumb(_)
                    | Hit::CrumbChevron(_)
                    | Hit::CrumbMore
                    | Hit::CrumbArea
                    | Hit::ExplorerPath
                    | Hit::CrumbPopup
                    | Hit::CrumbPopupRow(_)
                    | Hit::CrumbPopupThumb
                    | Hit::CrumbPopupEdge
                    | Hit::CrumbPopupUp
                    | Hit::CrumbPopupClose
                    | Hit::PathClear
                    | Hit::ColHeader(_)
                    | Hit::ColEdge(_)
                    | Hit::ColumnRow(..)
                    | Hit::ColumnPane(_)
                    | Hit::ColumnEdge(_)
                    | Hit::ColumnHScroll
                    | Hit::ExplorerThumb
                    | Hit::SidebarGrip
                    // Its resize edge too.
                    | Hit::ExplorerGrip
                    | Hit::ExplorerFilter
                    | Hit::ExplorerFilterClear
                    | Hit::ExplorerFilterMenu
                    | Hit::FilterPop
                    | Hit::FilterPopRow(_)
                    | Hit::FilterPopForget(_)
                    | Hit::ExplorerRename
                    | Hit::Sidebar
                    | Hit::SideRow(_)
                    | Hit::SideChevron(_)
            )
        );
        if matches!(h, Some(Hit::MenuItem(_) | Hit::MenuSurface | Hit::MenuThumb(_) | Hit::MenuEdge(..) | Hit::MenuSwatch(..) | Hit::DialogSurface | Hit::DialogOutside | Hit::DialogButton(_) | Hit::DialogField | Hit::DialogFieldClear)) {
            return;
        }
        // A press on the chevron whose popup is open closes it below, and the click it ends in mustn't open it again.
        self.explorer.popup_toggled = match (h, self.explorer.path_edit.as_ref().and_then(|p| p.crumb)) {
            (Some(Hit::CrumbChevron(i)), Some(c)) if c == i + 1 => h,
            _ => None,
        };
        let keep = match self.explorer.field {
            Some(EField::Filter) => matches!(h, Some(Hit::ExplorerFilter | Hit::ExplorerFilterClear | Hit::ExplorerFilterMenu | Hit::FilterPop | Hit::FilterPopRow(_) | Hit::FilterPopForget(_))),
            Some(EField::Rename) => h == Some(Hit::ExplorerRename),
            Some(EField::Path) => matches!(h, Some(Hit::ExplorerPath | Hit::CrumbPopup | Hit::CrumbPopupRow(_) | Hit::CrumbPopupThumb | Hit::CrumbPopupEdge | Hit::CrumbPopupUp | Hit::CrumbPopupClose | Hit::PathClear)),
            None => true,
        };
        if !keep {
            self.explorer_commit_fields();
            self.explorer_blur_field();
        }
        self.explorer.focused = inside;
    }

    /// Keys for the explorer: finding, undo, the tabs and splits anywhere; the rest while it has the keys (a click
    /// went into it). None for keys it doesn't use.
    pub(super) fn explorer_key(&mut self, k: Chord, vk: VIRTUAL_KEY, sys: bool) -> Option<LRESULT> {
        use super::panes::Side;
        const SPLITS: [(Cmd, Side); 4] = [(Cmd::SplitLeft, Side::Left), (Cmd::SplitRight, Side::Right), (Cmd::SplitUp, Side::Top), (Cmd::SplitDown, Side::Bottom)];
        const LABELS: [Cmd; 7] = [Cmd::Label1, Cmd::Label2, Cmd::Label3, Cmd::Label4, Cmd::Label5, Cmd::Label6, Cmd::Label7];
        let split = SPLITS.iter().find(|(c, _)| k.is(*c)).map(|(_, side)| *side);
        let label = LABELS.iter().position(|c| k.is(*c)).map(|i| i as u8);
        let has = self.viewer.current.is_some() || self.home_explorer();
        // Escape closes the icon strip's flyout first.
        if vk == VK_ESCAPE && self.explorer.rail_fly.is_some() {
            self.explorer.rail_fly = None;
            self.invalidate();
            return Some(LRESULT(0));
        }
        match vk {
            _ if k.is(Cmd::Find) && has => {
                self.explorer_find();
                return Some(LRESULT(0));
            }
            _ if k.is(Cmd::Undo) => {
                self.explorer_undo();
                return Some(LRESULT(0));
            }
            _ if k.is(Cmd::Redo) => {
                self.explorer_redo();
                return Some(LRESULT(0));
            }
            _ if k.is(Cmd::NewTab) && self.explorer_shown() => {
                self.new_tab(None);
                return Some(LRESULT(0));
            }
            _ if k.is(Cmd::ReopenTab) && self.explorer_shown() => {
                self.reopen_closed_tabs();
                return Some(LRESULT(0));
            }
            _ if k.is(Cmd::CloseTab) && self.explorer_shown() && (self.explorer.tabs.len() > 1 || self.dual_on() || !self.view_only) => {
                let i = self.explorer.active_tab;
                self.close_tab(i);
                return Some(LRESULT(0));
            }
            _ if (k.is(Cmd::NextTab) || k.is(Cmd::PrevTab)) && self.explorer_shown() => {
                self.cycle_tab(k.is(Cmd::PrevTab));
                return Some(LRESULT(0));
            }
            // The tab in front split off to that side (2026-11-22; the tab menu's Split items).
            _ if self.explorer_shown() && split.is_some() => {
                if let Some(side) = split {
                    self.split_front_tab(side);
                }
                return Some(LRESULT(0));
            }
            // Space: browse mode's preview under the list slides up on the file under the pointer or the cursor's,
            // or back down; with the keys in the explorer, or the pointer over one of its files.
            _ if k.is(Cmd::QuickPreview) && self.settings.space_previews && self.preview_below() && (self.explorer.focused || matches!(self.hover, Some(Hit::ExplorerRow(_)))) => {
                self.preview_space();
                return Some(LRESULT(0));
            }
            // Tab: the next pane takes the keys (several showing).
            _ if k.is(Cmd::NextPane) && self.explorer_shown() && self.explorer.focused && self.dual_on() => {
                self.focus_other();
                return Some(LRESULT(0));
            }
            _ => {}
        }
        if !(self.explorer_shown() && self.explorer.focused) {
            return None;
        }
        match vk {
            _ if k.is(Cmd::SelectAll) => self.explorer_select_all(),
            _ if k.is(Cmd::Copy) => self.explorer_clip(false),
            _ if k.is(Cmd::Cut) => self.explorer_clip(true),
            _ if k.is(Cmd::Paste) => self.explorer_paste(None),
            _ if k.is(Cmd::NewFolder) => self.explorer_new_folder(),
            _ if k.is(Cmd::Favourite) => self.explorer_favourite(),
            _ if k.is(Cmd::Delete) => self.explorer_delete(),
            _ if k.is(Cmd::Rename) => self.explorer_rename_cursor(),
            _ if k.is(Cmd::Refresh) => self.explorer_refresh_all(),
            _ if k.is(Cmd::Up) => self.explorer_up(),
            _ if k.is(Cmd::Back) => self.explorer_back(),
            _ if k.is(Cmd::Forward) => self.explorer_forward(),
            _ if k.is(Cmd::GoTo) => self.explorer_edit_path(),
            _ if k.is(Cmd::Label0) => self.explorer_colour(None),
            _ if label.is_some() => self.explorer_colour(label),
            // The rest are the list's own keys: none with Alt.
            _ if sys => return None,
            // Refresh moved off F5: it doesn't start a slideshow from the list instead, unless it was given that key.
            _ if Cmd::Refresh.default_keys().contains(&Some(k)) && Cmd::Refresh.is_changed() && !Cmd::Slideshow.is_changed() => {}
            // Column view: Left and Right go between the columns.
            VK_LEFT if self.columns_on() => self.column_left(),
            VK_RIGHT if self.columns_on() => self.column_right(),
            // A grid view: Left and Right along its lines.
            VK_LEFT | VK_RIGHT if self.explorer.grid.is_some() => {
                self.explorer_arrow(vk);
            }
            // Details, on a folder: Right opens it in the list, Left closes it (on a file they go through the photos).
            VK_LEFT | VK_RIGHT if !k.ctrl && !k.shift && !k.alt && self.tree_key(vk == VK_RIGHT) => {}
            VK_HOME => self.explorer_jump(false),
            VK_END => self.explorer_jump(true),
            VK_ESCAPE => {
                if !self.explorer_escape() {
                    return None;
                }
            }
            // Letters and digits start the filter (their character comes as WM_CHAR: `explorer_type_to_filter`), not
            // the viewer's single-key commands.
            _ if k.types() && ((0x30..=0x39).contains(&k.vk) || (0x41..=0x5A).contains(&k.vk)) => {}
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// A section's rows from `from` on put in `order` (place keys): each top-level row moves with the open tree
/// under it; rows not in `order` follow in their own order; hints (not places) stay last.
/// A section's heading as the toast names it.
/// A drive's size for its tooltip, as Explorer words it: "412 GB", "8.5 GB", "1.82 TB" (three figures at most).
pub(super) fn space_text(b: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} bytes")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else if v >= 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.2} {}", UNITS[u])
    }
}

/// What a colour's node in the sidebar starts with, then its place in `COLOURS` (what's in it is always known).
pub(super) const COLOUR_NODE: &str = "tag";

pub(super) fn sec_name(sec: SideSection) -> &'static str {
    match sec {
        SideSection::Bookmarks => "Bookmarks",
        SideSection::Favourites => "Favourites",
        SideSection::Colours => "Colour tags",
        SideSection::Cloud => "Cloud",
        SideSection::Places => "Places",
        SideSection::Storage => "Storage",
        SideSection::Network => "Network",
        SideSection::History => "History",
    }
}

/// Takes out a section's rows hidden with "Hide from sidebar" (`items[from..]`), each with the tree rows open
/// under it.
fn hide_entries(items: &mut Vec<SideItem>, from: usize, sec: SideSection, hidden: &[String]) {
    if hidden.is_empty() || from >= items.len() {
        return;
    }
    let mut dropping = false;
    let mut i = from;
    while i < items.len() {
        let it = &items[i];
        if it.depth <= 1 {
            dropping = match &it.target {
                SideTarget::Place(p) => {
                    let key = sec.hidden_key(p);
                    hidden.iter().any(|h| h.eq_ignore_ascii_case(&key))
                }
                _ => false,
            };
        }
        if dropping {
            items.remove(i);
        } else {
            i += 1;
        }
    }
}

fn order_entries(items: &mut Vec<SideItem>, from: usize, order: &[String]) {
    if order.is_empty() || from >= items.len() {
        return;
    }
    let tail: Vec<SideItem> = items.drain(from..).collect();
    let mut blocks: Vec<(Option<String>, Vec<SideItem>)> = Vec::new();
    for it in tail {
        let top = it.depth <= 1;
        if top || blocks.is_empty() {
            let key = match (&it.target, top) {
                (SideTarget::Place(p), true) => Some(explorer::place_key(p)),
                _ => None,
            };
            blocks.push((key, vec![it]));
        } else if let Some(b) = blocks.last_mut() {
            b.1.push(it);
        }
    }
    let rank = |k: &Option<String>| match k {
        Some(k) => order.iter().position(|o| o.eq_ignore_ascii_case(k)).unwrap_or(order.len()),
        None => usize::MAX,
    };
    blocks.sort_by_key(|(k, _)| rank(k)); // stable: the unlisted keep their own order
    for (_, b) in blocks {
        items.extend(b);
    }
}

/// A column's value for sorting.
#[derive(PartialEq, PartialOrd)]
enum SortKey {
    None,
    Num(f64),
    Text(String),
}

impl Eq for SortKey {}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (SortKey::Num(a), SortKey::Num(b)) => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
            (SortKey::Text(a), SortKey::Text(b)) => explorer::natural(a, b),
            _ => self.partial_cmp(other).unwrap_or(std::cmp::Ordering::Equal),
        }
    }
}

fn sort_key(r: &Row, c: ColKind, m: Option<&Meta>) -> SortKey {
    let text = |s: Option<String>| s.filter(|s| !s.is_empty()).map_or(SortKey::None, SortKey::Text);
    match c {
        ColKind::Name => SortKey::Text(r.name.clone()),
        ColKind::Extension => text(r.path.extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|_| !r.is_folder())),
        ColKind::Type => SortKey::Text(r.type_name()),
        ColKind::Size => if r.is_folder() { r.dir_size.map_or(SortKey::None, |n| SortKey::Num(n as f64)) } else { SortKey::Num(r.size as f64) },
        ColKind::Parent => text(r.shown_parent().map(|p| explorer::folder_name(&p))),
        ColKind::Path => text(r.shown_parent().map(|p| p.to_string_lossy().into_owned())),
        ColKind::Modified => SortKey::Num(r.stamp as f64),
        ColKind::Created => SortKey::Num(r.created as f64),
        ColKind::Status => crate::syncstatus::of(&r.path, r.cloud).map(|s| s.status).filter(|s| *s != crate::syncstatus::Status::Loading).map_or(SortKey::None, |s| SortKey::Num(s as u8 as f64)),
        ColKind::Taken => m.and_then(|m| m.taken).map_or(SortKey::None, |t| {
            SortKey::Num(((((t.year as u64 * 13 + t.month as u64) * 32 + t.day as u64) * 24 + t.hour as u64) * 60 + t.minute as u64) as f64 * 60.0 + t.second as f64)
        }),
        ColKind::Dimensions | ColKind::Megapixels => m.and_then(|m| m.dims).map_or(SortKey::None, |(w, h)| SortKey::Num(w as f64 * h as f64)),
        ColKind::Camera => text(m.and_then(|m| m.camera.clone())),
        ColKind::Lens => text(m.and_then(|m| m.lens.clone())),
        ColKind::Width => m.and_then(|m| m.dims).map_or(SortKey::None, |(w, _)| SortKey::Num(w as f64)),
        ColKind::Height => m.and_then(|m| m.dims).map_or(SortKey::None, |(_, h)| SortKey::Num(h as f64)),
        ColKind::AspectRatio => m.and_then(|m| m.dims).filter(|d| d.1 > 0).map_or(SortKey::None, |(w, h)| SortKey::Num(w as f64 / h as f64)),
        ColKind::Duration => m.and_then(|m| m.duration_us).map_or(SortKey::None, |d| SortKey::Num(d as f64)),
        c => match m.and_then(|m| m.field(c)) {
            None => SortKey::None,
            Some(t) if c.right_aligned() => sort_number(c, t).map_or(SortKey::Text(t.to_string()), SortKey::Num),
            Some(t) => SortKey::Text(t.to_string()),
        },
    }
}

/// Folders in VEIL Transient's yellow.
pub(super) const FOLDER_TINT: u32 = 0xE8B64C;

/// Swaps what's a pane's own between two explorers (app/panes.rs): its place, listing, selection, scroll, watcher,
/// fields, view, tabs and strip, columns. What's shared stays: the sidebar, tags, places, undo, the clipboard's cut,
/// drags, browse mode.

pub(super) fn swap_pane(a: &mut Explorer, b: &mut Explorer) {
    std::mem::swap(&mut a.place, &mut b.place);
    std::mem::swap(&mut a.loading, &mut b.loading);
    std::mem::swap(&mut a.error, &mut b.error);
    std::mem::swap(&mut a.rows, &mut b.rows);
    std::mem::swap(&mut a.view, &mut b.view);
    std::mem::swap(&mut a.open, &mut b.open);
    std::mem::swap(&mut a.depths, &mut b.depths);
    std::mem::swap(&mut a.fold, &mut b.fold);
    std::mem::swap(&mut a.turn, &mut b.turn);
    std::mem::swap(&mut a.serial, &mut b.serial);
    std::mem::swap(&mut a.history, &mut b.history);
    std::mem::swap(&mut a.cursor, &mut b.cursor);
    std::mem::swap(&mut a.anchor, &mut b.anchor);
    std::mem::swap(&mut a.selected, &mut b.selected);
    std::mem::swap(&mut a.came_from, &mut b.came_from);
    std::mem::swap(&mut a.search, &mut b.search);
    std::mem::swap(&mut a.device_open, &mut b.device_open);
    std::mem::swap(&mut a.reveal_next, &mut b.reveal_next);
    std::mem::swap(&mut a.reveal_with, &mut b.reveal_with);
    std::mem::swap(&mut a.reveal, &mut b.reveal);
    std::mem::swap(&mut a.scroll, &mut b.scroll);
    std::mem::swap(&mut a.anim, &mut b.anim);
    std::mem::swap(&mut a.max_scroll, &mut b.max_scroll);
    std::mem::swap(&mut a.watcher, &mut b.watcher);
    std::mem::swap(&mut a.hidden_crumbs, &mut b.hidden_crumbs);
    std::mem::swap(&mut a.field, &mut b.field);
    std::mem::swap(&mut a.filter, &mut b.filter);
    std::mem::swap(&mut a.filter_open_w, &mut b.filter_open_w);
    std::mem::swap(&mut a.rename, &mut b.rename);
    std::mem::swap(&mut a.path_edit, &mut b.path_edit);
    std::mem::swap(&mut a.crumb_box, &mut b.crumb_box);
    std::mem::swap(&mut a.pending_rename, &mut b.pending_rename);
    std::mem::swap(&mut a.gone_at, &mut b.gone_at);
    std::mem::swap(&mut a.grouped_on, &mut b.grouped_on);
    std::mem::swap(&mut a.view_made, &mut b.view_made);
    std::mem::swap(&mut a.counted, &mut b.counted);
    std::mem::swap(&mut a.photo_folder, &mut b.photo_folder);
    std::mem::swap(&mut a.kept_rows, &mut b.kept_rows);
    std::mem::swap(&mut a.resort_due, &mut b.resort_due);
    std::mem::swap(&mut a.filter_due, &mut b.filter_due);
    std::mem::swap(&mut a.tags_listed, &mut b.tags_listed);
    std::mem::swap(&mut a.search_fields, &mut b.search_fields);
    std::mem::swap(&mut a.search_meta, &mut b.search_meta);
    std::mem::swap(&mut a.search_unread, &mut b.search_unread);
    std::mem::swap(&mut a.header_drag, &mut b.header_drag);
    std::mem::swap(&mut a.col_resize, &mut b.col_resize);
    std::mem::swap(&mut a.col_pos, &mut b.col_pos);
    std::mem::swap(&mut a.col_anim_until, &mut b.col_anim_until);
    std::mem::swap(&mut a.col_shown, &mut b.col_shown);
    std::mem::swap(&mut a.col_scale, &mut b.col_scale);
    std::mem::swap(&mut a.thumb_drag, &mut b.thumb_drag);
    std::mem::swap(&mut a.look, &mut b.look);
    std::mem::swap(&mut a.marquee, &mut b.marquee);
    std::mem::swap(&mut a.list_geom, &mut b.list_geom);
    std::mem::swap(&mut a.sections, &mut b.sections);
    std::mem::swap(&mut a.grouped, &mut b.grouped);
    std::mem::swap(&mut a.shut_groups, &mut b.shut_groups);
    std::mem::swap(&mut a.drop_area, &mut b.drop_area);
    std::mem::swap(&mut a.toast_room, &mut b.toast_room);
    std::mem::swap(&mut a.grid, &mut b.grid);
    std::mem::swap(&mut a.zoom_fade, &mut b.zoom_fade);
    std::mem::swap(&mut a.zoom_anchor, &mut b.zoom_anchor);
    std::mem::swap(&mut a.zoom_wheel, &mut b.zoom_wheel);
    std::mem::swap(&mut a.cell_tips, &mut b.cell_tips);
    std::mem::swap(&mut a.tip_cell, &mut b.tip_cell);
    std::mem::swap(&mut a.row_pos, &mut b.row_pos);
    std::mem::swap(&mut a.row_anim_until, &mut b.row_anim_until);
    std::mem::swap(&mut a.tabs, &mut b.tabs);
    std::mem::swap(&mut a.active_tab, &mut b.active_tab);
    std::mem::swap(&mut a.next_tab_id, &mut b.next_tab_id);
    std::mem::swap(&mut a.tabs_loaded, &mut b.tabs_loaded);
    std::mem::swap(&mut a.strip, &mut b.strip);
    std::mem::swap(&mut a.cols, &mut b.cols);
    std::mem::swap(&mut a.change_due, &mut b.change_due);
}

/// `types` in the order they were in `before`, the ones that weren't there after them.
fn keep_places(types: &mut [(String, usize)], before: &[String]) {
    let place: HashMap<&str, usize> = before.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    types.sort_by_key(|(k, _)| place.get(k.as_str()).copied().unwrap_or(usize::MAX));
}

/// How wide the widest of `texts` is by `measure`. Only the likeliest are measured, going by the widths of their
/// characters (each measured once): measuring 100,000 of them took seconds.
pub(super) fn widest(texts: impl Iterator<Item = String>, measure: impl Fn(&str) -> f32) -> f32 {
    const LIKELIEST: usize = 40;
    let bare = measure("xx");
    let mut chars: HashMap<char, f32> = HashMap::new();
    let mut best: Vec<(f32, String)> = Vec::new();
    let mut floor = 0.0;
    let trim = |best: &mut Vec<(f32, String)>| {
        best.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        best.dedup_by(|a, b| a.1 == b.1);
        best.truncate(LIKELIEST);
    };
    for t in texts {
        // (Between two letters: a space alone measures nothing.)
        let guess: f32 = t.chars().map(|c| *chars.entry(c).or_insert_with(|| measure(&format!("x{c}x")) - bare)).sum();
        if guess > floor {
            best.push((guess, t));
            if best.len() >= LIKELIEST * 8 {
                trim(&mut best);
                if best.len() == LIKELIEST {
                    floor = best[LIKELIEST - 1].0;
                }
            }
        }
    }
    trim(&mut best);
    best.iter().map(|(_, t)| measure(t)).fold(0.0, f32::max)
}

/// When a folder on disk last changed (something in it came, went or was renamed).
fn folder_stamp(f: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(f).ok().map(|m| m.last_write_time())
}

/// Every folder pane `e`'s tabs show: the tab in front's live place, then every tab's as saved (the front one's
/// too: a pane restored at launch has no live place until it's drawn, and its front tab went unlisted).
fn tab_folders(e: &Explorer) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = e.folder().into_iter().collect();
    for t in &e.tabs {
        if let Some(f) = t.place.as_ref().and_then(|p| p.folder()) {
            v.push(f.to_path_buf());
        }
    }
    v
}

/// A count as the menu's right-hand note (`MenuItem::accel` is a `&'static str`): each number made once and kept.
fn count_text(n: usize) -> &'static str {
    use std::sync::{Mutex, OnceLock};
    static TEXTS: OnceLock<Mutex<HashMap<usize, &'static str>>> = OnceLock::new();
    let mut m = TEXTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(n).or_insert_with(|| Box::leak(n.to_string().into_boxed_str()))
}

impl App {
    /// The filter menu, if open, made again from the filter and the folder's rows as they are now: after a pick
    /// (the menu stays open), and when the folder's listing lands (the viewer's Filter sends the list to the photo's
    /// folder as it opens, so its types come in after). An open submenu whose row count changed opens again in place.
    pub(super) fn refresh_filter_menu(&mut self) {
        self.remake_filter_menu(false);
    }

    /// `refresh_filter_menu`; `searched`: the search box's text changed, so the keys' cursor goes to the first thing
    /// found (Enter picks it), or off with the box emptied. Rows of another shape (the search's results, or the
    /// menu back) regrow it where it is; a submenu that got longer (Show more) opens again with its cursor kept.
    fn remake_filter_menu(&mut self, searched: bool) {
        // (Not for another pane's rows: the menu is on the one with the keys.)
        if !self.filter_menu_open() || self.other_band {
            return;
        }
        let entries = match &self.menu {
            Some((super::menus::MenuKind::AppPicker(_), _)) => self.app_picker_entries(),
            Some((super::menus::MenuKind::FilterMenu, _)) => self.filter_menu_entries(),
            _ => self.searched_menu_rows().unwrap_or_default(),
        };
        let bounds = self.menu_bounds();
        let query = !self.filter_menu_text().trim().is_empty();
        let Some(g) = self.gfx.as_ref() else { return };
        if let Some((_, m)) = self.menu.as_mut() {
            let same = m.entries.len() == entries.len() && m.entries.iter().zip(&entries).all(|(a, b)| std::mem::discriminant(a) == std::mem::discriminant(b));
            if !same {
                m.regrow(g, entries, bounds);
            } else {
                let mut reopen = None;
                if let Some((i, sub)) = m.sub.as_mut() {
                    if let Some(crate::ui::Entry::Sub(_, _, rows)) = entries.get(*i) {
                        if rows.len() == sub.entries.len() {
                            sub.entries = rows.clone();
                        } else {
                            reopen = Some((*i, sub.cursor));
                        }
                    }
                }
                m.entries = entries;
                if let Some((i, cursor)) = reopen {
                    m.open_sub(g, i, bounds);
                    if let (Some((_, s)), Some(c)) = (m.sub.as_mut(), cursor) {
                        s.cursor = Some(c);
                        s.reveal(c);
                    }
                }
            }
            if searched {
                m.cursor = if query { m.first_pick() } else { None };
                // The top, where the box is and the first thing found with it.
                m.reveal(0);
            }
        }
        self.invalidate();
    }

    /// A menu with a search box at its top is open: the filter menu, File types' list of apps, or a right-click menu
    /// (app/menusearch.rs).
    pub(super) fn filter_menu_open(&self) -> bool {
        matches!(self.menu, Some((super::menus::MenuKind::FilterMenu | super::menus::MenuKind::AppPicker(_), _))) || self.menu_searchable()
    }

    /// What's typed in the filter menu's search box.
    pub(super) fn filter_menu_text(&self) -> String {
        self.filter_field.as_ref().map(|f| f.edit.text()).unwrap_or_default()
    }

    /// The filter menu's search box while the menu is open (`active_field`: presses, drags, keys).
    pub(super) fn filter_menu_field(&mut self) -> Option<&mut TextField> {
        if self.filter_menu_open() { self.filter_field.as_deref_mut() } else { None }
    }

    /// Where its text box is drawn (`active_field_rect`).
    pub(super) fn filter_menu_field_rect(&self) -> Option<D2D_RECT_F> {
        self.menu.as_ref().filter(|_| self.filter_menu_open()).and_then(|(_, m)| m.field_rects()).map(|(_, r)| r)
    }

    /// A character typed while the filter menu is open: into its search box. True when the menu took it.
    pub(super) fn filter_menu_char(&mut self, u: u16) -> bool {
        if !self.filter_menu_open() {
            return false;
        }
        // Enter, Escape, Tab and the other control characters are the keys'.
        if u >= 32 && u != 127 {
            if let Some(f) = self.filter_field.as_deref_mut() {
                f.edit.type_unit(u);
            }
            self.menu_keys_used();
            self.remake_filter_menu(true);
            self.restart_caret();
        }
        true
    }

    /// The filter menu's keys: Up, Down, Enter, Tab and a submenu's Left/Right are the menu's; Escape empties a box
    /// with text before it closes the menu; the rest are its search box's, as any text box's (Left/Right, Home/End,
    /// Shift to select, Ctrl+A/C/V/X/Z, Backspace, Delete). True when the box used it.
    pub(super) fn filter_menu_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        if !self.filter_menu_open() {
            return false;
        }
        let (in_sub, on_sub) = self.menu.as_ref().map_or((false, false), |(_, m)| (m.sub.as_ref().is_some_and(|(_, s)| s.cursor.is_some()), m.cursor.is_some_and(|c| m.is_sub(c))));
        let typed = self.filter_menu_text();
        match vk {
            VK_ESCAPE if !in_sub && !typed.is_empty() => {
                if let Some(f) = self.filter_field.as_deref_mut() {
                    f.edit = TextEdit::new("");
                }
                self.remake_filter_menu(true);
                self.restart_caret();
                true
            }
            VK_UP | VK_DOWN | VK_RETURN | VK_ESCAPE | VK_TAB => false,
            VK_LEFT if in_sub => false,
            VK_RIGHT if in_sub || on_sub => false,
            // Typed as a character (WM_CHAR), never a pick.
            VK_SPACE => true,
            _ => {
                let (shift, ctrl) = unsafe { (GetKeyState(VK_SHIFT.0 as i32) < 0, GetKeyState(VK_CONTROL.0 as i32) < 0) };
                self.field_key(vk, shift, ctrl);
                if self.filter_menu_text() != typed {
                    self.remake_filter_menu(true);
                }
                self.restart_caret();
                self.invalidate();
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(names: &[&str]) -> Explorer {
        let mut e = Explorer::new();
        e.place = Some(Place::Folder(r"C:\a".into()));
        e.rows = names
            .iter()
            .map(|n| {
                let mut r = Row::test(n, Kind::Image, 0, 1);
                r.path = format!(r"C:\a\{n}").into();
                r
            })
            .collect();
        e.filter_view();
        e
    }

    #[test]
    fn a_pane_keeps_its_own_flags() {
        let (mut a, mut b) = (listing(&["1.jpg"]), Explorer::new_pane(1));
        (a.resort_due, a.filter_due, a.kept_rows, a.gone_at) = (true, true, true, Some(3));
        a.photo_folder = Some(r"C:\a".into());
        swap_pane(&mut a, &mut b);
        assert!(b.resort_due && b.filter_due && b.kept_rows && b.gone_at == Some(3) && b.photo_folder.is_some());
        assert!(!a.resort_due && !a.filter_due && !a.kept_rows && a.gone_at.is_none() && a.photo_folder.is_none());
    }

    #[test]
    fn a_list_sorted_again_stays_where_it_is() {
        let mut e = listing(&["2.jpg", "1.jpg", "3.jpg"]);
        e.cursor = Some(r"C:\a\3.jpg".into());
        (e.scroll, e.max_scroll) = (40.0, 500.0);
        e.resort_in_place(e.look.sort, e.look.group);
        assert_eq!((e.reveal, e.scroll, e.max_scroll), (None, 40.0, 500.0));
        // One that was about to be brought into view still is, where it is now.
        e.reveal = Some(0);
        e.resort_in_place(e.look.sort, e.look.group);
        assert_eq!(e.reveal, e.index_of(Path::new(r"C:\a\3.jpg")));
        e.reveal = None;
        e.refilter();
        assert!(e.reveal.is_some());
    }

    #[test]
    fn a_selection_rectangle_starts_over_when_the_rows_change() {
        let mut e = listing(&["1.jpg", "2.jpg"]);
        e.marquee = Some(Marquee { start: (0.0, 0.0), pointer: (0.0, 0.0), active: true, before: HashSet::new(), rows: Some(vec![0, 1]) });
        e.filter_view();
        assert!(e.marquee.unwrap().rows.is_none());
    }

    #[test]
    fn everything_in_a_pane_follows_a_renamed_folder() {
        let mut e = listing(&["1.jpg"]);
        let inner = |s: &str| Some(PathBuf::from(format!(r"C:\{s}\1.jpg")));
        e.cursor = inner("a");
        e.selected = [explorer::norm(e.cursor.as_deref().unwrap())].into();
        e.photo_folder = Some(r"C:\a".into());
        e.tabs.push(TabState { place: Some(Place::Search(Box::new(Place::Folder(r"C:\a\sub".into())), "x".into())), ..TabState::default() });
        assert!(!e.moved(Path::new(r"C:\ab"), Path::new(r"C:\c")));
        assert!(e.moved(Path::new(r"c:\A"), Path::new(r"C:\b")));
        assert_eq!(e.folder(), Some(r"C:\b".into()));
        assert_eq!((e.cursor.clone(), e.photo_folder.clone()), (inner("b"), Some(r"C:\b".into())));
        assert!(e.is_selected(Path::new(r"C:\b\1.jpg")));
        assert_eq!(e.tabs.last().unwrap().place, Some(Place::Search(Box::new(Place::Folder(r"C:\b\sub".into())), "x".into())));
        // A file renamed in it: the pane stays, and the row itself is left to the rename.
        assert!(!e.moved(Path::new(r"C:\b\1.jpg"), Path::new(r"C:\b\2.jpg")));
        assert_eq!(e.cursor, inner("b"));
    }

    #[test]
    fn types_stay_put_while_the_filter_menu_is_open() {
        let mut now: Vec<(String, usize)> = [("log", 6), ("png", 3), ("md", 2), ("txt", 1)].map(|(k, n)| (k.into(), n)).into();
        keep_places(&mut now, &["png".into(), "txt".into(), "gone".into()]);
        assert_eq!(now.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["png", "txt", "log", "md"]);
    }

    #[test]
    fn the_widest_text_is_found() {
        // (A capital W is four times an i; some pairs sit closer together.)
        let measure = |s: &str| s.chars().map(|c| match c { 'W' => 12.0, 'i' => 3.0, ' ' => 2.0, _ => 7.0 }).sum::<f32>() - s.matches("AV").count() as f32;
        let mut texts: Vec<String> = (0..5000).map(|n| format!("{n} iiiiiiiiii")).collect();
        texts.push("WWWWWW".into());
        assert_eq!(widest(texts.into_iter(), measure), 72.0);
        assert_eq!(widest(["AV", "Ab"].into_iter().map(String::from), measure), 14.0);
        assert_eq!(widest(std::iter::empty(), measure), 0.0);
    }
}
