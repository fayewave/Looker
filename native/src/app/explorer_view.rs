//! Drawing the explorer (explorer.rs has what it does): the sidebar, the breadcrumb row, the column headers,
//! the rows, the filter box and count, and the label that follows a drag. Laid out from the card's rect each
//! frame, recording hits as it goes.
//!
//! Looks after VEIL Transient's file lists: tight 26 px rows with faint stripes, metadata much dimmer than names,
//! folders in yellow, the picked rows in the accent tint with the cursor's outlined, stars and colour dots
//! at the end of the name.

use std::time::Instant;

use super::explorer::{EField, FOLDER_TINT, Meta, SideTarget};
use super::explorer_tree::{ARROW_GAP, ARROW_ROOM, INDENT};
use super::colheads::{ColDraw, HEADER, HeadRow, cell_rect};
use super::explorer_morph::{Geo, Shape};
use super::*;
use super::explorer::LOADING_MS;
use super::explorer::SlotOf;
use super::foldersizes::Blank;
use crate::settings::InspectorSide;
use crate::explorer::{self, ColKind, Kind, Place};
use crate::motion::Ease;
use crate::shell_icons;

pub(super) fn row_h() -> f32 { crate::gfx::row(26.0) }
pub(super) const NAV: f32 = 28.0;
/// The nav rows' height under a pane's tab strip: the crumbs' row and the floating command bar (`draw_nav`).
pub(super) const NAV_ROWS: f32 = CRUMB_TOP + NAV + CRUMB_FOOT + BAR_H;
/// The room over and under the crumbs' row (were 6 and 4, "a tad larger").
pub(super) const CRUMB_TOP: f32 = 9.0;
pub(super) const CRUMB_FOOT: f32 = 7.0;
/// How much taller than the crumbs' row their text box is, over and under it ("larger").
pub(super) const CRUMB_BOX_GROW: f32 = 3.0;
/// The tab strip's height (VEIL Transient's).
const STRIP_H: f32 = super::tabstrip::STRIP_H;
/// The sidebar column's width range (its width is the user's, `Settings::sidebar_width`).
pub(super) const SIDEBAR_MIN: f32 = 150.0;
pub(super) const SIDEBAR_MAX: f32 = 420.0;
/// The icon strip's flyout's narrowest and widest (its default is `settings::FLY_WIDTH`).
pub(super) const FLY_MIN: f32 = 200.0;
pub(super) const FLY_MAX: f32 = 640.0;
/// The sidebar folded to its icon strip: the strip's width, how far past its narrowest its edge is pulled to fold it
/// (and out of the strip to open it), and the list's narrowest beside the open sidebar (narrower, it's the strip).
pub(super) const RAIL_W: f32 = 44.0;
pub(super) const RAIL_SNAP: f32 = 60.0;
const LIST_MIN: f32 = 300.0;
pub(super) const FILTER_H: f32 = 28.0;
/// Where the filter's text starts in its box (after the search glyph); the caret maths uses it too
/// (`filter_text_rect`).
pub(super) const FILTER_TEXT_X: f32 = 25.0;
/// The filter box at the command row's right: its width, its narrowest before it shrinks to the magnifier's
/// square, and the gap between it and the command bar.
pub(super) const FILTER_W: f32 = 220.0;
pub(super) const FILTER_MIN: f32 = 84.0;
/// How far down its side the Inspector's edge fades in from the command bar.
pub(super) const EDGE_FADE: f32 = 72.0;
pub(super) const FILTER_GAP: f32 = 8.0;
/// From the top of the tabs' row to a tab's.
pub(super) const TAB_TOP: f32 = 4.0;

/// A divider running up beside the tabs under a title bar of its own (the sidebar's, a split's): it fades out there, gone
/// by the tabs' tops.
pub(super) fn line_under_title(g: &Gfx, line: D2D_RECT_F) {
    let t = theme::t();
    let from = gfx::rgba(t.pane, if theme::glass() { theme::glass_pane() } else { 1.0 });
    let (top, foot) = (line.top + TAB_TOP, line.top + STRIP_H);
    g.fill_copy(D2D_RECT_F { bottom: top, ..line }, from);
    g.copy_blend(|| g.fill_vgradient(D2D_RECT_F { top, bottom: foot, ..line }, &[(0.0, from), (1.0, ui::glass_line(t.divider))]));
    ui::hairline(g, D2D_RECT_F { top: foot, ..line }, t.divider);
}

/// A switch of the window's own eased (`Fades::get`, but the same whichever pane has the keys).
fn eased(e: &mut Option<Ease<1>>, on: bool, moving: &mut bool) -> f32 {
    let (target, now) = ([on as u8 as f32], Instant::now());
    let e = e.get_or_insert_with(|| Ease::at(target));
    e.set(target, now);
    *moving |= e.moving(now);
    e.value(now)[0]
}

/// How dark the command row's shadow is (the command bar and the filter box): fainter on the light themes, Paper and
/// Light (too strong there).
fn cmd_row_shadow() -> f32 {
    if theme::t().dark { 1.0 } else { 0.5 }
}

/// The crumb popup's path box: its height, and where its text goes in the box `r`, past the folder glyph and in line with
/// the names under it. Presses are worked out from it too (`active_field_rect`: they were 18 DIPs off).
const PATH_BOX_H: f32 = 36.0;
pub(super) fn path_text_rect(r: D2D_RECT_F) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left + 26.0, top: r.top + 4.0, right: r.right - 4.0, bottom: r.bottom - 4.0 }
}

/// Where the filter's text goes in its box `fr` (the whole box is the text box: `draw_filter_box`).
pub(super) fn filter_text_rect(fr: D2D_RECT_F) -> D2D_RECT_F {
    D2D_RECT_F { left: fr.left + FILTER_TEXT_X, top: fr.top + BAR_PAD, right: fr.right - BAR_PAD - NAV, bottom: fr.bottom - BAR_PAD }
}
/// The floating bar under the list (it was a strip joined to the list's bottom): the filter
/// box and the counts in a rounded bar of their own, `BAR_PAD` round the box, `BAR_MARGIN` off the card's edges.
pub(super) const BAR_PAD: f32 = 5.0;
/// Their corners: their buttons' own and the room round those, so the two curves run side by side.
pub(super) const BAR_R: f32 = ui::R_SMALL + BAR_PAD;
pub(super) const BAR_MARGIN: f32 = 8.0;
pub(super) const BAR_H: f32 = FILTER_H + 2.0 * BAR_PAD;
/// The Inspector's floating bar beside the counts': its button, and the arrow that picks its side.
const INSPECTOR_ARROW_W: f32 = 18.0;
/// The rows' blur under a bar floating over them, and how much of the pane's colour lies over it (0.45 until
/// 2026-12-23: too see-through).
const FROST_BLUR: f32 = 6.0;
const FROST_TINT: f32 = 0.85;
/// The room under the list for the bar (the list stops above it).
pub(super) const FOOTER_H: f32 = BAR_H + 2.0 * BAR_MARGIN;
/// A pane's top, above its files: its tab strip, its buttons and crumbs, the command bar (`draw_nav`).
pub(super) const PANE_HEAD: f32 = STRIP_H + NAV_ROWS + 4.0;
/// The sidebar keeps no Settings bar when shorter than this (the logo's menu still has Settings).
const SIDE_SETTINGS_MIN: f32 = 140.0;

/// The Settings button at the foot of the sidebar `side`: a square at its left (no label),
/// `open` from 0 (folded to its strip: 32 DIPs, as the strip's icons) to 1 (open: the counts bar's height,
/// `BAR_MARGIN` in, level with it).
/// Folders, files and their bytes among `rows` (the status bar's counts), in one pass.
fn tally<'a>(rows: impl Iterator<Item = &'a explorer::Row>) -> (usize, usize, u64) {
    rows.fold((0, 0, 0), |(d, f, b), r| if r.is_folder() { (d + 1, f, b + r.size) } else { (d, f + 1, b + r.size) })
}

/// The status line's counts: of the rows selected, when several are, else of all that show.
#[derive(Clone, Copy)]
pub(super) struct Counts {
    several: bool,
    of: (usize, usize, u64),
}

/// What the counts were made from, cheap to compare each frame. A selection that changes without its size changing moves
/// the cursor or the anchor, or is a new set.
#[derive(PartialEq)]
pub(super) struct CountedFor {
    serial: usize,
    view: (u64, usize),
    rows: (usize, usize),
    selected: (usize, Option<usize>),
    cursor: Option<PathBuf>,
    anchor: Option<PathBuf>,
}

impl CountedFor {
    fn of(e: &super::explorer::Explorer) -> CountedFor {
        CountedFor {
            serial: e.serial,
            view: (e.view_made, e.view.len()),
            rows: (e.rows.as_ptr() as usize, e.rows.len()),
            selected: (e.selected.len(), e.selected.iter().next().map(|k| k.as_ptr() as usize)),
            cursor: e.cursor.clone(),
            anchor: e.anchor.clone(),
        }
    }
}

fn side_settings_rect(side: D2D_RECT_F, open: f32) -> D2D_RECT_F {
    let folded = 32.0;
    let h = folded + (BAR_H - folded) * open;
    let m = ((RAIL_W - folded) / 2.0) + (BAR_MARGIN - (RAIL_W - folded) / 2.0) * open;
    let bottom = side.bottom - BAR_MARGIN;
    rect(side.left + m, bottom - h, h, h)
}
pub(super) const ICON_W: f32 = 24.0;
/// The crumb popup's rows, and how many show before it scrolls.
pub(super) fn popup_row() -> f32 { crate::gfx::row(25.0) }
pub(super) const POPUP_ROWS: usize = 12;
/// Room over the breadcrumb popup's first row and under its last, which scrolls away with them.
pub(super) const POPUP_PAD: f32 = 6.0;
/// The area of `rows` rows of it.
pub(super) fn popup_view(rows: usize) -> f32 { rows as f32 * popup_row() + 2.0 * POPUP_PAD }
/// The room its scrollbar takes at the rows' right, when they don't all fit.
pub(super) const POPUP_GUTTER: f32 = 14.0;
pub(super) const ICON_H: f32 = 18.0;
/// Windows' icons are drawn this many DIPs across (the shell's small icon, as VEIL Transient's Browser draws them).
pub(super) const SHELL_ICON: f32 = 16.0;

/// Windows' own icon for `kind`, centred in `r` (as VEIL Transient's Browser tab draws folders, drives and places):
/// faded by `opacity`, recoloured in `tint`. False when Windows has none (the caller draws its glyph); nothing
/// is drawn while it loads, and it fades in (`shell_icons::fade`).
pub(super) fn shell_icon(g: &Gfx, kind: &shell_icons::Kind, r: D2D_RECT_F, opacity: f32, tint: Option<u32>) -> bool {
    shell_icon_at(g, kind, r, SHELL_ICON, opacity, tint)
}

/// The same, `dip` across (the system image lists go to 48 at 100 %).
pub(super) fn shell_icon_at(g: &Gfx, kind: &shell_icons::Kind, r: D2D_RECT_F, dip: f32, opacity: f32, tint: Option<u32>) -> bool {
    let px = (dip * g.dpi / 96.0).round() as u32;
    match shell_icons::get(kind, px) {
        shell_icons::Lookup::Ready(icon) => {
            g.draw_icon(&icon, r, dip, opacity * shell_icons::fade(kind), tint);
            true
        }
        shell_icons::Lookup::Pending => true,
        shell_icons::Lookup::Missing => false,
    }
}

/// An icon changing size: `size.0` DIPs across now, on its way from `size.1` to `size.2`, in the middle of `r`. The
/// bigger of the two is drawn scaled until it's nearly the size it's going to. Whether there is one, and whether
/// the one it's going to isn't in yet.
fn shell_icon_moving(g: &Gfx, kind: &shell_icons::Kind, r: D2D_RECT_F, size: (f32, f32, f32), opacity: f32) -> (bool, bool) {
    use shell_icons::Lookup;
    let (now, from, to) = size;
    let scale = g.dpi / 96.0;
    let get = |dip: f32| shell_icons::get(kind, (dip * scale).round() as u32);
    // (Windows has some icons no bigger than 48: those stay that size in a bigger cell.)
    let fill = |i: &shell_icons::Icon, dip: f32| (i.w as f32 / scale / dip).min(1.0);
    let (a, b) = (get(from), get(to));
    let pending = matches!(b, Lookup::Pending);
    let (icon, k) = match (a, b) {
        (_, Lookup::Missing) | (Lookup::Missing, Lookup::Pending) => return (false, false),
        (Lookup::Ready(a), Lookup::Ready(b)) => {
            let t = if (to - from).abs() < 0.5 { 1.0 } else { ((now - from) / (to - from)).clamp(0.0, 1.0) };
            let k = fill(&a, from) * (1.0 - t) + fill(&b, to) * t;
            (if to >= from || now < to * 1.12 { b } else { a }, k)
        }
        (_, Lookup::Ready(b)) => {
            let k = fill(&b, to);
            (b, k)
        }
        (Lookup::Ready(a), _) => {
            let k = fill(&a, from);
            (a, k)
        }
        _ => return (true, true),
    };
    g.draw_icon_scaled(&icon, ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0), now * k, opacity * shell_icons::fade(kind));
    (true, pending)
}

/// Types whose files each carry their own icon in Explorer (a program's, a shortcut's target's, an icon file's).
const OWN_ICON: [&str; 10] = ["exe", "lnk", "url", "ico", "cur", "ani", "scr", "cpl", "msc", "appref-ms"];

/// The icon Windows' Explorer shows for a listed file (Windows' icons, not Looker's own; a type
/// set to open in Looker shows Looker's because that's Windows' icon for it then). By type, by attributes only, so
/// nothing is read; programs, shortcuts and icon files their own, unless the file is in the cloud only (reading it
/// would download it) or on a phone.
pub(super) fn file_icon(r: &explorer::Row) -> shell_icons::Kind {
    file_icon_of(&r.path, r.cloud || r.is_device())
}

/// `file_icon` for a path: its own icon if its type carries one and it can be read (`far`: in the cloud only, or on
/// a phone), else its type's: from what Settings > Default apps opens the type with, or Windows'. On
/// Windows' default, every archive but comic books takes Windows' zip icon, the zipped folder
/// (7z, RAR and the rest too, whose own icon is often a blank page).
pub(super) fn file_icon_of(path: &Path, far: bool) -> shell_icons::Kind {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if OWN_ICON.contains(&ext.as_str()) && !far {
        shell_icons::Kind::Path(path.to_path_buf())
    } else if let Some(k) = crate::filetypes::icon(&ext) {
        k
    } else if plain_archive(path) {
        shell_icons::Kind::Extension("zip".into())
    } else {
        shell_icons::Kind::Extension(ext)
    }
}

/// The icon a listed folder or drive gets: drives and customised folders (Desktop, Downloads, …) their own, by
/// path; any other folder the one folder icon, never read from disk.
pub(super) fn row_icon(r: &explorer::Row) -> shell_icons::Kind {
    if r.is_device() && r.kind == Kind::Drive {
        // A phone or camera: its own icon, by the shell's name for it.
        shell_icons::Kind::Shell(r.path.to_string_lossy().into_owned())
    } else if r.kind == Kind::Drive || r.custom_icon {
        shell_icons::Kind::Path(r.path.clone())
    } else {
        shell_icons::Kind::Folder
    }
}

/// A place's icon (a tab's, a sidebar row's): a folder by path, This PC.
pub(super) fn place_icon(p: &Place) -> Option<shell_icons::Kind> {
    match p {
        Place::Folder(f) => Some(shell_icons::Kind::Path(f.clone())),
        Place::Computer => Some(shell_icons::Kind::Computer),
        Place::Collection(_) => None,
        Place::RecycleBin => Some(shell_icons::bin_kind()),
        Place::Shell(chain) if chain.len() == 1 => Some(shell_icons::Kind::Shell(chain[0].0.clone())),
        Place::Shell(_) => Some(shell_icons::Kind::Folder),
        Place::Search(..) => None,
    }
}

/// A cell's text (not Name's, which draws its own way).
pub(super) fn cell_text(r: &explorer::Row, c: ColKind, m: Option<&Meta>) -> String {
    // (A phone doesn't say when a folder changed.)
    let ft = |t: u64| if t == 0 { String::new() } else { format_column_time(FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }) };
    match c {
        ColKind::Name => r.name.clone(),
        ColKind::Extension if !r.is_folder() => r.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default(),
        ColKind::Type => r.type_name(),
        ColKind::Size if !r.is_folder() => format_bytes(r.size),
        ColKind::Size => r.dir_size.map(format_bytes).unwrap_or_default(),
        ColKind::Parent => r.shown_parent().map(|p| explorer::folder_name(&p)).unwrap_or_default(),
        ColKind::Path => r.shown_parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        ColKind::Modified if r.kind != Kind::Drive => ft(r.stamp),
        ColKind::Created if r.kind != Kind::Drive => ft(r.created),
        ColKind::Status => sync_status(r).map_or(String::new(), |s| s.label().into()),
        ColKind::Taken => m.and_then(|m| m.taken).map_or(String::new(), |t| {
            let st = SYSTEMTIME { wYear: t.year, wMonth: t.month, wDay: t.day, wHour: t.hour, wMinute: t.minute, wSecond: t.second, ..Default::default() };
            format_column(&st)
        }),
        ColKind::Dimensions => m.and_then(|m| m.dims).map_or(String::new(), |(w, h)| format!("{w} \u{00D7} {h}")),
        ColKind::Megapixels => m.and_then(|m| m.dims).map_or(String::new(), |(w, h)| format!("{:.1} MP", w as f64 * h as f64 / 1_000_000.0)),
        ColKind::Camera => m.and_then(|m| m.camera.clone()).unwrap_or_default(),
        ColKind::Lens => m.and_then(|m| m.lens.clone()).unwrap_or_default(),
        ColKind::Width => m.and_then(|m| m.dims).map_or(String::new(), |(w, _)| w.to_string()),
        ColKind::Height => m.and_then(|m| m.dims).map_or(String::new(), |(_, h)| h.to_string()),
        ColKind::AspectRatio => m.and_then(|m| m.dims).map_or(String::new(), |(w, h)| aspect_text(w, h)),
        ColKind::Duration => m.and_then(|m| m.duration_us).map_or(String::new(), crate::imaging::video::duration_text),
        c if c.lazy() => m.and_then(|m| m.field(c)).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

/// A cloud folder's item: whether it's on this PC.
pub(super) fn sync_status(r: &explorer::Row) -> Option<crate::syncstatus::Shown> {
    if r.shell.is_some() || !crate::syncstatus::synced(&r.path) { None } else { crate::syncstatus::of(&r.path, r.cloud) }
}

/// The room a status icon takes beside a name.
pub(super) const SYNC_W: f32 = 18.0;

thread_local! {
    /// A loading ring, or one fading into its icon, was drawn since `sync_icons_drawn` last looked.
    static RINGS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The loading ring's turn, and its fade into the icon that takes its place, in seconds.
const RING_TURN: f32 = 1.8;
const RING_FADE: f32 = 0.25;
/// How strong the ring's bright half is, and the far side of the half that fades away.
const RING_ALPHA: f32 = 0.45;
const RING_DIM: f32 = 0.1;

/// The grey ring of a status being read: half of it fades away, and that turns slowly.
fn draw_sync_ring(g: &Gfx, r: D2D_RECT_F, opacity: f32) {
    static CLOCK: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let turn = if crate::motion::enabled() { (CLOCK.get_or_init(Instant::now).elapsed().as_secs_f32() / RING_TURN).fract() } else { 0.0 };
    let c = theme::t().placeholder;
    g.text_half_faded(&[0xF820], &g.fonts.small_icons, r, (gfx::rgba(c, RING_ALPHA), gfx::rgba(c, RING_DIM)), turn, 6.0, opacity);
    RINGS.with(|x| x.set(true));
}

/// A status's icon, or the ring it's fading in from.
pub(super) fn draw_sync_status(g: &Gfx, r: D2D_RECT_F, s: crate::syncstatus::Shown, alpha: f32) {
    if s.status == crate::syncstatus::Status::Loading {
        return draw_sync_ring(g, r, alpha);
    }
    let k = match s.since {
        Some(at) if crate::motion::enabled() => crate::motion::smooth(at.elapsed().as_secs_f32() / RING_FADE),
        _ => 1.0,
    };
    if k < 1.0 {
        draw_sync_ring(g, r, alpha * (1.0 - k));
    }
    draw_sync_icon(g, r, s.status, alpha * k);
}

/// A status's icon, in the middle of `r`: File Explorer's meanings (a cloud, a tick, a solid tick) in Looker's icons.
fn draw_sync_icon(g: &Gfx, r: D2D_RECT_F, s: crate::syncstatus::Status, alpha: f32) {
    use crate::syncstatus::Status;
    let t = theme::t();
    let (green, blue, red, amber) = if t.dark { (0x4CC38A, 0x6CB2FF, 0xFF6B6B, 0xF2C94C) } else { (0x1E8E5A, 0x1F6FD0, 0xC93636, 0xA87400) };
    let (glyph, colour) = match s {
        Status::Error => (0xF823, red),
        Status::Warning => (0xF824, amber),
        Status::Syncing | Status::Pending => (0xE72C, blue),
        Status::Online => (0xE753, blue),
        Status::Local => (0xF821, green),
        Status::Excluded => (0xF81E, t.placeholder),
        Status::Loading => return,
        Status::Kept => (0xF822, green),
    };
    g.text(&[glyph], &g.fonts.small_icons, r, gfx::rgba(colour, alpha), Align::Center);
}

/// The command row's buttons (`Hit::ExplorerCommand` by place): New (opens a menu), Cut, Copy, Paste, Rename, Share,
/// Delete. New has an arrow; all have their names (`CMD_NAMES`) while there's room, else they're icons.
pub(super) const COMMANDS: [u16; 7] = [0xE710, 0xE8C6, 0xE8C8, 0xE77F, 0xE8AC, 0xE72D, 0xE74D];

/// Sort's icon.
const SORT_ICON: u16 = 0xE8CB;

const CMD_NAMES: [&str; 7] = ["New", "Cut", "Copy", "Paste", "Rename", "Share", "Delete"];

/// A command bar button's insides: from each end to the ink nearest it, and from the icon's ink to its name's (and on to
/// the arrow's). Measured to what shows, as the viewer's `DROP_PAD`: icons fill their cells differently, so from cell to
/// cell a wide one sat nearer its button's edge than a slight one, and than the name did at the other end.
const CMD_PAD: f32 = 9.0;
const CMD_GAP: f32 = 7.0;

/// The Sort and View buttons without their labels: the icon and the arrow.
pub(super) const DROP_W: f32 = 44.0;

/// A sidebar section's icon in the middle of `r`: its glyph, or a colour tag's section its colour as a dot.
fn section_icon(g: &Gfx, glyph: u16, tint: Option<u32>, font: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat, r: D2D_RECT_F, ink: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F) {
    match tint {
        Some(c) => g.fill_round(rect((r.left + r.right) / 2.0 - 5.0, (r.top + r.bottom) / 2.0 - 5.0, 10.0, 10.0), 5.0, rgb(c)),
        None => g.text(&[glyph], font, r, ink, Align::Center),
    }
}

/// A bar of the command row: the pane's surface, its shadow and edge.
pub(super) fn bar_surface(g: &Gfx, bar: D2D_RECT_F) {
    let t = theme::t();
    ui::shadow_faded(g, bar, BAR_R, cmd_row_shadow());
    ui::surface(g, bar, BAR_R, rgb(t.pane), theme::glass_pane());
    g.copy_blend(|| ui::stroke(g, bar, BAR_R, ui::glass_line(t.divider)));
}

/// The search box at its end: one of its bars, with a ghost wash under the pointer, lifted while it has the keys
/// (`lit`), a ring while there's text in it and it hasn't (`active`).
pub(super) fn filter_surface(g: &Gfx, fr: D2D_RECT_F, hover: f32, lit: f32, active: f32) {
    let t = theme::t();
    bar_surface(g, fr);
    let wash = hover * (1.0 - lit) * 0.5;
    if wash > 0.0 {
        g.fill_round(fr, BAR_R, ui::ghost_fill(t, wash));
    }
    ui::lift(g, fr, BAR_R, t, lit);
    ui::field_ring(g, fr, BAR_R, active * (1.0 - lit) * 0.6);
}

/// Its magnifier, in the middle of its square end.
pub(super) fn filter_glyph(g: &Gfx, fr: D2D_RECT_F) {
    g.text(&[0xE721], &g.fonts.icons, rect(fr.left, fr.top, BAR_H, fr.bottom - fr.top), rgb(theme::t().text), Align::Center);
}

/// Its hint while it's empty: a step dimmer than other placeholders, toward the surface's own colour.
pub(super) fn filter_hint(g: &Gfx, fr: D2D_RECT_F, room: f32, text: &str) {
    let t = theme::t();
    g.text(&wide(text), &g.fonts.body, rect(fr.left + FILTER_TEXT_X + 9.0, fr.top, room, fr.bottom - fr.top), theme::mix(t.placeholder, t.sidebar, 0.3), Align::Left);
}

/// A command bar button's parts, from its left edge: where the icon, its name and the arrow are drawn from, where the
/// icon's ink ends, and how wide it all is.
struct CmdParts {
    icon: f32,
    icon_end: f32,
    name: f32,
    arrow: f32,
    w: f32,
}

/// Lays one out, `CMD_PAD` and `CMD_GAP` apart. No `label`: the icon, and the arrow if it has one.
fn cmd_parts(g: &Gfx, glyph: u16, label: &str, arrow: bool) -> CmdParts {
    // (Each on a pixel, as it's drawn.)
    let (a, z) = g.ink(&[glyph], &g.fonts.body_icons);
    let icon = g.snap(CMD_PAD - a);
    let icon_end = icon + z;
    let (mut end, mut name, mut at) = (icon_end, 0.0, 0.0);
    if !label.is_empty() {
        let (a, z) = g.ink(&wide(label), &g.fonts.body);
        name = g.snap(end + CMD_GAP - a);
        end = name + z;
    }
    if arrow {
        let (a, z) = g.ink(&[0xE70D], &g.fonts.caption_icons);
        at = g.snap(end + CMD_GAP - a);
        end = at + z;
    }
    CmdParts { icon, icon_end, name, arrow: at, w: g.snap(end + CMD_PAD) }
}

/// How wide a button with a name and an arrow is.
pub(super) fn cmd_w(g: &Gfx, glyph: u16, label: &str) -> f32 {
    cmd_parts(g, glyph, label, true).w
}

/// The same without an arrow.
pub(super) fn plain_w(g: &Gfx, glyph: u16, label: &str) -> f32 {
    cmd_parts(g, glyph, label, false).w
}

/// Its icon and name, `x` in from `r`'s left.
fn draw_cmd(g: &Gfx, r: D2D_RECT_F, p: &CmdParts, x: f32, glyph: u16, label: &str, ink: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F) {
    g.text(&[glyph], &g.fonts.body_icons, rect(r.left + x + p.icon, r.top, 24.0, NAV), ink, Align::Left);
    if !label.is_empty() {
        let label = wide(label);
        g.text(&label, &g.fonts.body, rect(r.left + x + p.name, r.top, g.measure(&label, &g.fonts.body).ceil() + 1.0, NAV), ink, Align::Left);
    }
}

/// How wide command `i` is with its name.
fn named_w(g: &Gfx, i: usize) -> f32 {
    if i == 0 { cmd_w(g, COMMANDS[0], CMD_NAMES[0]) } else { plain_w(g, COMMANDS[i], CMD_NAMES[i]) }
}

/// Round a crumb's name, and the chevron after each.
const CRUMB_PAD: f32 = 6.0;
pub(super) const CHEVRON: f32 = 16.0;

/// A breadcrumb row laid out: the first crumb that shows, how wide the ellipsis standing for those before it is, and
/// each one's rect and name.
pub(super) struct CrumbRow {
    pub from: usize,
    pub more_w: f32,
    pub laid: Vec<(D2D_RECT_F, String)>,
}

/// The crumbs `names` across `area`, the first ones folded away when they don't all fit.
pub(super) fn lay_crumbs(g: &Gfx, names: &[String], area: D2D_RECT_F) -> CrumbRow {
    // A long folder name loses its middle, so its start and its end both show.
    const MAX_NAME: f32 = 180.0;
    let (x0, x1) = (area.left, area.right);
    let names: Vec<String> = names.iter().map(|n| middle_fit(g, n, MAX_NAME)).collect();
    let widths: Vec<f32> = names.iter().map(|n| g.measure(&wide(n), &g.fonts.body) + 2.0 + 2.0 * CRUMB_PAD).collect();
    let more_w = g.measure(&wide("\u{2026}"), &g.fonts.body) + 2.0 + 2.0 * CRUMB_PAD;
    let avail = (x1 - x0).max(0.0);
    let total = |from: usize, ellipsis: bool| -> f32 {
        let mut t: f32 = widths[from..].iter().sum::<f32>() + CHEVRON * (names.len() - from - 1) as f32;
        if ellipsis {
            t += more_w + CHEVRON;
        }
        t
    };
    let mut from = 0;
    while from + 1 < names.len() && total(from, from > 0) > avail {
        from += 1;
    }
    let mut x = x0 + if from > 0 { more_w + CHEVRON } else { 0.0 };
    let mut laid: Vec<(D2D_RECT_F, String)> = Vec::new();
    for i in from..names.len() {
        let last = i + 1 == names.len();
        let w = if last { widths[i].min((x1 - x).max(0.0)) } else { widths[i] };
        // The last one squeezed by the row's end: shortened in the middle too, to what's left.
        let name = if last && w < widths[i] { middle_fit(g, &names[i], (w - 2.0 - 2.0 * CRUMB_PAD).max(0.0)) } else { names[i].clone() };
        laid.push((rect(x, area.top, w, area.bottom - area.top), name));
        x += w + CHEVRON;
    }
    CrumbRow { from, more_w, laid }
}

/// A breadcrumb's highlight: over and under it in the row.
pub(super) fn crumb_chip(r: D2D_RECT_F) -> D2D_RECT_F {
    D2D_RECT_F { top: r.top - CRUMB_BOX_GROW, bottom: r.bottom + CRUMB_BOX_GROW, ..r }
}

impl App {
    pub(super) fn draw_explorer(&mut self, g: &Gfx) -> bool {
        self.explorer.title_right = None;
        if self.slides.explorer.value() <= 0.0 {
            return false;
        }
        let card = self.explorer_rect();
        if card.bottom - card.top < 120.0 || card.right - card.left < 120.0 {
            return false;
        }
        // Part of the window: its frame runs on past the window's left, top and bottom edges, so no corner is
        // rounded and only its edge beside the photo has an outline (`explorer_frame`).
        // The whole window (the preview closed): past the right edge too. Browse mode is always the whole window,
        // its preview a band cut out of the list side's bottom (`preview_below`): the card's frame stops at the
        // band's top (its outline the line between them) and the sidebar runs on down beside it.
        let below = self.preview_below();
        let gone = if below { 1.0 } else { self.preview_gone() };
        // (A Looker View window's card floats, as the info card: every edge shows, every corner rounds.)
        let frame = self.explorer_frame(card, gone);
        let inner = D2D_RECT_F { left: card.left, top: card.top, right: card.right - 1.0, bottom: card.bottom };
        // The title bar's row: the tabs run along it, and the sidebar keeps it clear for the title bar's icon and
        // "Looker" (`draw_title`), so the window drags from there.
        let title_row = if self.chrome() && !self.view_only { TITLE_H } else { 0.0 };
        let frame_inner = D2D_RECT_F { left: frame.left + 1.0, top: frame.top + 1.0, right: frame.right - 1.0, bottom: frame.bottom - 1.0 };
        let w = inner.right - inner.left;
        // (Never dimmed without the keyboard (2026-11-13; it was, 2026-11-12): the selection's colour and the
        // cursor (in the list) still say where the keys are.)
        // The sidebar is always there, in the card and in browse mode (it used to come only with
        // browse mode's width, and nobody would find it): open, or folded to its icon strip when its edge is dragged
        // in past its narrowest or the card leaves the list too little room beside it. It eases between the two.
        let full_w = self.sidebar_w().clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        let room = w - full_w >= LIST_MIN;
        let open = eased(&mut self.explorer.side_open, room && !self.settings.sidebar_rail, &mut self.fades.moving);
        let mut moving = (open > 0.0 && open < 1.0) | self.sidebar_springing() | self.explorer.side_settle.is_some_and(|s| s.moving());
        // Only its own choice of width gives on the rubber band (the strip the card forces doesn't resize).
        let resizable = room || self.settings.sidebar_rail;
        let stretch = if resizable { self.sidebar_stretch() } else { 0.0 };
        let side_w = g.snap((RAIL_W + (full_w - RAIL_W) * open + stretch).max(RAIL_W * 0.6));
        let side = D2D_RECT_F { right: inner.left + side_w, ..inner };
        let side_body = D2D_RECT_F { top: side.top + title_row, ..side };
        self.explorer.title_right = Some(side.right);
        self.explorer.side_edge = Some(side.right + 1.0);
        // The list side, and the previews' bands: each pane's cut out of its own bottom (any pane
        // opens a preview of its own), the one with the keys' in `App`'s own fields (app/previews.rs).
        // Under the title bar of their own, with Appearance's "Separate title bar".
        let bar_h = self.title_bar_h();
        let main_full = D2D_RECT_F { left: side.right + 1.0, top: inner.top + bar_h, ..inner };
        let rooms = self.pane_rooms(main_full);
        // A band at the list side's right edge runs on to the card's (the window's).
        let to_edge = |(l, r): (f32, f32)| (l, if (r - main_full.right).abs() <= 0.5 { card.right } else { r });
        let live = self.explorer.pane_key();
        let mut bands = Vec::new();
        let mut cuts = Vec::new();
        // The photos are drawn before this, in the rooms of the frame before: one that moved wants another frame.
        let mut rooms_moved = false;
        for &(k, r) in &rooms {
            let span = to_edge((r.left, r.right));
            if k == live || self.dual.is_none() {
                let room = Some(D2D_RECT_F { left: span.0, right: span.1, ..r });
                rooms_moved |= room != self.explorer.band_room;
                self.explorer.band_room = room;
                let b = self.band_showing();
                if below && b.top < b.bottom && b.left < b.right {
                    let side = self.inspector_side();
                    bands.push((side, b));
                    if side == InspectorSide::Bottom {
                        cuts.push((k, b.top));
                    }
                }
            } else if let Some(j) = self.dual.as_ref().and_then(|d| d.band_of(k)) {
                // Kept even while closed (it's where its band slides up from).
                if let Some(b) = self.dual.as_mut().map(|d| &mut d.bands[j]) {
                    let room = Some(D2D_RECT_F { left: span.0, right: span.1, ..r });
                    rooms_moved |= room != b.band_room;
                    b.band_room = room;
                }
                let side = self.dual.as_ref().map_or(InspectorSide::Bottom, |d| d.bands[j].side());
                if let Some(b) = self.band_rect(j).filter(|b| b.top < b.bottom && b.left < b.right) {
                    bands.push((side, b));
                    if side == InspectorSide::Bottom {
                        cuts.push((k, b.top));
                    }
                }
            }
        }
        moving |= rooms_moved;
        // The card (and its hit) everywhere but the bands: above them, and beside them.
        let parts = card_parts(frame, &bands.iter().map(|b| b.1).collect::<Vec<_>>());
        for p in &parts {
            self.hits.add(Hit::ExplorerCard, D2D_RECT_F { left: p.left.max(card.left), top: p.top.max(card.top), right: p.right.min(card.right), bottom: p.bottom.min(card.bottom) });
        }
        if parts.len() == 1 {
            ui::glass_card(g, frame);
        } else {
            for p in &parts {
                g.push_clip(*p);
                ui::glass_card(g, frame);
                g.pop_clip();
            }
            // Each band's outline: its edge by the list, and above or below it along its top (its other sides are the
            // sidebar's edge, the splitter or the window's). Beside the list it has no line under the command bar, and its
            // edge fades out on the way up to it.
            let t = theme::t();
            for (side, b) in &bands {
                match side {
                    InspectorSide::Auto | InspectorSide::Bottom => crate::ui::hairline_h(g, b.left, b.top - g.px(), b.right - b.left, t.divider),
                    // No line under the command bar either: it fades up into it.
                    InspectorSide::Top => crate::ui::hairline_h(g, b.left, b.bottom, b.right - b.left, t.divider),
                    InspectorSide::Left | InspectorSide::Right => {
                        let x = if *side == InspectorSide::Left { b.right } else { b.left - g.px() };
                        let line = rect(x, b.top, g.px(), b.bottom - b.top);
                        let mid = (b.top + EDGE_FADE).min(b.bottom);
                        // From the list's own surface (the card's, `ui::glass_card`), as see-through over Acrylic as that is.
                        let from = if theme::glass() { crate::gfx::rgba(t.sidebar, theme::glass_card()) } else { rgb(t.sidebar) };
                        g.copy_blend(|| g.fill_vgradient(D2D_RECT_F { bottom: mid, ..line }, &[(0.0, from), (1.0, ui::glass_line(t.divider))]));
                        crate::ui::hairline(g, D2D_RECT_F { top: mid, ..line }, t.divider);
                    }
                }
            }
        }
        g.push_clip(inner);
        g.push_fade(1.0, 1.0, 0.0, 0.0);
        // Its own fill, a step further from the page than the list's (theme `pane`), inside the card's corners
        // (down past the card's frame, beside the preview under the list).
        g.push_clip(side);
        if below {
            ui::surface(g, side, 0.0, rgb(theme::t().pane), theme::glass_pane());
        } else {
            ui::surface(g, frame_inner, 9.0, rgb(theme::t().pane), theme::glass_pane());
        }
        // Open: the sections at their full width (so nothing reflows as it eases), cut off at its edge; folded,
        // the strip's icons. Each fades over the other.
        // Settings floats at its foot (it was only in the title bar's logo menu); the rows run
        // under it as the list's run under the counts bar, scrolling far enough to clear it.
        let gear = (side_body.bottom - side_body.top >= SIDE_SETTINGS_MIN).then(|| side_settings_rect(side, open));
        let foot = if gear.is_some() { FOOTER_H } else { 0.0 };
        if open > 0.0 {
            g.push_fade(open, 1.0, 0.0, 0.0);
            moving |= self.draw_sidebar(g, D2D_RECT_F { right: inner.left + full_w.max(side_w), ..side_body }, None, foot);
            g.pop_fade();
        }
        self.explorer.rail_folded = open < 0.5;
        if open < 1.0 {
            g.push_fade(1.0 - open, 1.0, 0.0, 0.0);
            moving |= self.draw_rail(g, D2D_RECT_F { bottom: side_body.bottom - foot, ..side_body }, open < 0.5);
            g.pop_fade();
        }
        if let Some(bar) = gear {
            self.draw_side_settings(g, bar, open);
        }
        g.pop_clip();
        if bar_h > 0.0 {
            let bar = D2D_RECT_F { left: side.right, bottom: main_full.top, ..inner };
            g.push_clip(D2D_RECT_F { right: card.right, ..bar });
            ui::surface(g, frame_inner, 9.0, rgb(theme::t().pane), theme::glass_pane());
            g.pop_clip();
        }
        let line = rect(side.right, main_full.top, g.px(), inner.bottom - main_full.top);
        if bar_h > 0.0 {
            line_under_title(g, line);
        } else {
            crate::ui::hairline(g, line, theme::t().divider);
        }
        // Its edge resizes it: a line in the accent while held, the ink on hover.
        // (Its hit goes in after the list's, which would otherwise take the half over it.)
        let side_grip = resizable.then(|| rect(side.right - ui::GRIP / 2.0, main_full.top, ui::GRIP, inner.bottom - main_full.top));
        if side_grip.is_some() {
            let dragging = self.explorer.side_drag.is_some();
            let k = self.fades.hover(Hit::SidebarGrip, self.hover == Some(Hit::SidebarGrip) || dragging);
            ui::grip_line(g, rect(side.right - 1.0, main_full.top + 10.0, 2.0, inner.bottom - main_full.top - 20.0), k, dragging);
        }
        // One pane, or several (app/panes.rs): each stops above the band under it.
        moving |= self.draw_panes(g, main_full, frame_inner, &cuts);
        // The strip's flyout: its section's tree over the list, beside the strip, sliding and fading in.
        if open >= 0.5 && self.explorer.rail_fly.is_some() {
            self.explorer.rail_fly = None;
        }
        let fly = eased(&mut self.explorer.fly_open, self.explorer.rail_fly.is_some(), &mut self.fades.moving);
        moving |= fly > 0.0 && fly < 1.0 || self.explorer.fly_settle.is_some_and(|s| s.moving());
        if let (true, Some(sec)) = (fly > 0.0, self.explorer.fly_shown) {
            // Its own width (wider than the sidebar by default, and its edge resizes it).
            let fw = g.snap(self.fly_w().clamp(FLY_MIN, FLY_MAX).min(w - side_w - 16.0).max(SIDEBAR_MIN.min(w - side_w)));
            let dx = g.snap(-12.0 * (1.0 - fly));
            let fr = D2D_RECT_F { left: side.right + 1.0 + dx, right: side.right + 1.0 + dx + fw, ..main_full };
            g.push_fade(fly, 1.0, 0.0, 0.0);
            ui::shadow(g, fr, 0.0);
            ui::surface(g, fr, 0.0, rgb(theme::t().pane), theme::glass_pane());
            crate::ui::hairline(g, rect(fr.right, fr.top, g.px(), fr.bottom - fr.top), theme::t().divider);
            moving |= self.draw_sidebar(g, fr, Some(sec), 0.0);
            // Its right edge resizes it, lit like the sidebar's.
            if fly >= 1.0 {
                let grip = rect(fr.right - 4.0, fr.top, 8.0, fr.bottom - fr.top);
                self.hits.add(Hit::FlyoutGrip, grip);
                let dragging = self.explorer.fly_drag.is_some();
                let k = self.fades.hover(Hit::FlyoutGrip, self.hover == Some(Hit::FlyoutGrip) || dragging);
                ui::grip_line(g, rect(fr.right - 1.0, fr.top + 10.0, 2.0, fr.bottom - fr.top - 20.0), k, dragging);
            }
            g.pop_fade();
        }
        if let Some(grip) = side_grip {
            self.hits.add(Hit::SidebarGrip, grip);
        }
        g.pop_fade();
        g.pop_clip();

        // The grip straddles the card's right border: a Looker View window's only (an explorer window's explorer runs
        // across it, always browse mode).
        if gone <= 0.0 && self.view_only {
            self.hits.add(Hit::ExplorerGrip, ui::card_grip(card.right, card.top, card.bottom, 1.0));
        }
        if gone < 1.0 {
            let dragging = self.explorer.drag.is_some();
            let t = self.fades.hover(Hit::ExplorerGrip, self.hover == Some(Hit::ExplorerGrip) || dragging);
            ui::card_edge(g, card, true, t, dragging);
        }
        // The Inspector's edge by the list resizes it (double-click: its default).
        if let Some((grip, line)) = self.preview_grip() {
            self.hits.add(Hit::PreviewGrip, grip);
            let dragging = self.explorer.preview_drag.is_some();
            let k = self.fades.hover(Hit::PreviewGrip, self.hover == Some(Hit::PreviewGrip) || dragging);
            ui::grip_line(g, line, k, dragging);
        }
        moving |= self.auto_side_due();
        moving
    }

    /// The selection rectangle while it's dragged; let go, it's gone at once.
    pub(super) fn draw_marquee(&self, g: &Gfx, live: Option<D2D_RECT_F>) {
        if let Some(r) = live.filter(|r| r.right > r.left && r.bottom > r.top) {
            let t = theme::t();
            g.fill(r, gfx::rgba(t.accent, 0.14));
            g.outline_round(r, 0.0, rgb(t.accent), g.px());
        }
    }

    /// The explorer's card as `draw_explorer` lays its frame out, while it draws: with Mica the page is left
    /// clear there (`Gfx::begin`), its own see-through fill going in its place.
    pub(super) fn explorer_glass_rect(&self) -> Option<D2D_RECT_F> {
        if self.slides.explorer.value() <= 0.0 {
            return None;
        }
        let card = self.explorer_rect();
        if card.bottom - card.top < 120.0 || card.right - card.left < 120.0 {
            return None;
        }
        let gone = if self.preview_below() { 1.0 } else { self.preview_gone() };
        Some(self.explorer_frame(card, gone))
    }

    /// The card's frame: past the window's edges it's attached to (`OFF`, so no corner rounds there), or in a
    /// Looker View window the card itself, floating.
    fn explorer_frame(&self, card: D2D_RECT_F, gone: f32) -> D2D_RECT_F {
        const OFF: f32 = 16.0;
        if self.view_only {
            return card;
        }
        D2D_RECT_F { left: card.left - OFF, top: card.top - OFF, right: card.right + OFF * gone, bottom: card.bottom + OFF }
    }

    /// One pane of the explorer in `main`: its tab strip, its buttons and crumbs, its files. (The strip's fill
    /// follows `frame_inner`, the card, square at the window's top.)
    pub(super) fn draw_pane(&mut self, g: &Gfx, main: D2D_RECT_F, frame_inner: D2D_RECT_F) -> bool {
        let (strip_bottom, mut moving) = self.draw_tabs(g, main, frame_inner);
        let main = D2D_RECT_F { top: strip_bottom, ..main };
        // The front tab's accent wash runs on down through the buttons and crumbs, fading out (tabstrip.rs).
        let wash = super::tabstrip::WASH * self.tab_wash();
        if wash > 0.0 {
            use super::tabstrip::{STRIP_H, WASH_BELOW};
            let t = theme::t();
            let foot = wash * WASH_BELOW / (STRIP_H - 4.0 + WASH_BELOW);
            let r = D2D_RECT_F { bottom: (strip_bottom + WASH_BELOW).min(main.bottom), ..main };
            g.fill_vgradient(r, &[(0.0, gfx::rgba(t.accent, foot)), (1.0, gfx::rgba(t.accent, 0.0))]);
        }
        let (top, gliding) = self.draw_nav(g, main);
        moving |= gliding;
        let body = self.beside_band(D2D_RECT_F { top, ..main });
        self.explorer.grid = None;
        self.explorer.toast_room = Some((body, body.right));
        g.push_clip(body);
        moving |= self.draw_files_moving(g, body);
        if !self.view_only {
            self.draw_inspector_bar(g, body);
        }
        g.pop_clip();
        moving
    }

    /// The files' room `body` less the Inspector's band when it's above or beside them (under them, the pane was cut
    /// short already: `draw_panes`).
    fn beside_band(&self, body: D2D_RECT_F) -> D2D_RECT_F {
        if !self.preview_below() || self.preview_hidden() || !self.band_under_drawing_pane() {
            return body;
        }
        let b = self.band();
        match self.inspector_side() {
            InspectorSide::Auto | InspectorSide::Bottom => body,
            InspectorSide::Top => D2D_RECT_F { top: (b.bottom + 1.0).clamp(body.top, body.bottom), ..body },
            InspectorSide::Left => D2D_RECT_F { left: (b.right + 1.0).clamp(body.left, body.right), ..body },
            InspectorSide::Right => D2D_RECT_F { right: (b.left - 1.0).clamp(body.left, body.right), ..body },
        }
    }

    /// The Inspector's bar: its button (the icon alone) and the arrow.
    const INSPECTOR_BAR_W: f32 = 2.0 * BAR_PAD + NAV + 2.0 + INSPECTOR_ARROW_W;

    /// A view's status icons were drawn: the next frame comes while any ring turns or fades (on the folder sizes' timer,
    /// not every vsync: a status can take seconds, and drawing flat out starves the other timers).
    pub(super) fn sync_icons_drawn(&mut self) {
        if RINGS.with(|x| x.take()) {
            self.size_bars_drawn();
        }
    }

    /// A floating bar at the files' bottom right starts at `x`: this pane's toasts keep clear of it.
    fn toast_beside(&mut self, x: f32) {
        if let Some((_, right)) = &mut self.explorer.toast_room {
            *right = right.min(x);
        }
    }

    /// Where a toast `w` wide about pane `key`'s tab goes: the middle of its files' bottom (not the sidebar or the
    /// Inspector), in the floating bars' row, or above them where it would touch them. Its middle and top.
    pub(super) fn tab_toast_at(&self, key: u64, w: f32) -> Option<(f32, f32)> {
        if !self.explorer_shown() || self.view_only || self.page_open() {
            return None;
        }
        let e = if self.explorer.pane_key() == key { &self.explorer } else { &*self.dual.as_ref()?.parked.iter().find(|p| p.ex.pane_key() == key)?.ex };
        let (body, bars) = e.toast_room?;
        let mid = (body.left + body.right) / 2.0;
        let row = body.bottom - BAR_MARGIN - BAR_H;
        let clear = mid + w / 2.0 + BAR_MARGIN <= bars;
        let top = if clear { row + (BAR_H - ui::Toast::H) / 2.0 } else { row - BAR_MARGIN - ui::Toast::H };
        Some((mid, top.max(body.top)))
    }

    /// The Inspector's button, and the arrow that picks its side: a floating bar of their own at the files' bottom right,
    /// beside the counts' (`draw_footer`).
    fn draw_inspector_bar(&mut self, g: &Gfx, body: D2D_RECT_F) {
        let bar_w = Self::INSPECTOR_BAR_W;
        let bar = rect(body.right - BAR_MARGIN - bar_w, body.bottom - BAR_MARGIN - BAR_H, bar_w, BAR_H);
        if bar.left < body.left || bar.top < body.top {
            return;
        }
        self.floating_bar(g, bar);
        self.toast_beside(bar.left);
        let y = bar.top + BAR_PAD;
        // Lit while it shows for this pane.
        let shown = !self.preview_closed() && self.band_under_drawing_pane();
        let glyph = 0xF81D;
        let r = rect(bar.left + BAR_PAD, y, NAV, NAV);
        self.nav_button(g, r, Hit::ExplorerPreview, glyph, true, shown);
        let r = rect(r.right + 2.0, y, INSPECTOR_ARROW_W, NAV);
        self.hits.add(Hit::InspectorSide, r);
        let st = self.state(Hit::InspectorSide, true);
        let open = matches!(self.menu, Some((menus::MenuKind::InspectorSide, _))) && !self.drawing_other;
        let fg = ui::bar_button(g, r, if open { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, &st);
        g.text(&[0xE70E], &g.fonts.caption_icons, r, fg, Align::Center);
    }

    /// A bar floating over the rows: the rows under it blurred, the pane's colour laid over, so they
    /// show through softly. A plain surface when it can't be (mid-animation). Its own hit, so a press on it never lands
    /// on a row under it.
    fn floating_bar(&mut self, g: &Gfx, bar: D2D_RECT_F) {
        let t = theme::t();
        self.hits.add(Hit::ExplorerCard, bar);
        let frost = g.frost(bar, FROST_BLUR);
        ui::shadow(g, bar, BAR_R);
        match &frost {
            Some(b) => {
                g.fill_round_brush_copy(bar, BAR_R, b);
                g.fill_round(bar, BAR_R, gfx::rgba(t.pane, FROST_TINT));
            }
            None => ui::surface(g, bar, BAR_R, rgb(t.pane), theme::glass_pane()),
        }
        g.copy_blend(|| ui::stroke(g, bar, BAR_R, ui::glass_line(t.divider)));
    }

    /// Tab `k`'s title and icon (its strip, and the tab dragged).
    pub(super) fn tab_spec(&self, k: usize) -> super::tabstrip::TabSpec {
        use super::tabstrip::{TabIcon, TabSpec};
        let t = theme::t();
        let place = self.tab_place(k);
        let icon = match &place {
            Some(Place::Collection(explorer::Collection::Favourites)) => TabIcon::Glyph(0xE735, 0xF2C94C),
            Some(Place::Collection(explorer::Collection::Colour(c))) => TabIcon::Dot(explorer::COLOURS[*c as usize].1),
            Some(Place::Computer) | None => TabIcon::Shell(shell_icons::Kind::Computer, 0xE7F8, t.icon),
            Some(Place::Folder(f)) => TabIcon::Shell(shell_icons::Kind::Path(f.clone()), 0xE8D5, FOLDER_TINT),
            Some(Place::RecycleBin) => TabIcon::Shell(shell_icons::bin_kind(), 0xE74D, t.icon),
            Some(p @ Place::Shell(_)) => TabIcon::Shell(place_icon(p).unwrap_or(shell_icons::Kind::Folder), 0xE8EA, t.icon),
            Some(Place::Search(..)) => TabIcon::Glyph(0xE721, t.icon),
        };
        let title = place.as_ref().map_or_else(|| explorer::COMPUTER_NAME.to_string(), Place::name);
        TabSpec { id: self.explorer.tabs.get(k).map_or(0, |t| t.id), title, icon }
    }

    /// A small borderless icon button of the breadcrumb row.
    pub(super) fn nav_button(&mut self, g: &Gfx, r: D2D_RECT_F, id: Hit, glyph: u16, enabled: bool, on: bool) {
        self.hits.add(id, r);
        let st = self.state(id, enabled);
        let fg = ui::bar_button(g, r, if on { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, &st);
        // The breadcrumb row's look one size: Lucide's refresh fills its box more than its arrows do, so
        // at one font size it's a quarter larger (at 14, 13.4 DIPs across against 10.7). A step up from 16 and 12 (later that
        // day: "a tad larger").
        let font = match glyph {
            0xE72A | 0xE72B | 0xE74A => &g.fonts.large_icons,
            _ => &g.fonts.body_icons,
        };
        g.text(&[glyph], font, r, fg, Align::Center);
    }

    /// A button of the command bar with its name beside its icon.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn named_button(&mut self, g: &Gfx, r: D2D_RECT_F, id: Hit, glyph: u16, label: &str, enabled: bool, kind: ui::Kind) {
        self.hits.add(id, r);
        let st = self.state(id, enabled);
        let fg = ui::bar_button(g, r, kind, &st);
        let p = cmd_parts(g, glyph, label, false);
        // (On its way to being as wide as its name: that's uncovered as it goes.)
        let cut = p.w > r.right - r.left + 0.5;
        if cut {
            g.push_clip(r);
        }
        draw_cmd(g, r, &p, 0.0, glyph, label, fg);
        if cut {
            g.pop_clip();
        }
    }

    /// History's arrow, beside the row's buttons.
    pub(super) fn history_button(&mut self, g: &Gfx, r: D2D_RECT_F, id: Hit, enabled: bool, open: bool) {
        self.hits.add(id, r);
        let st = self.state(id, enabled);
        let fg = ui::button_frame(g, r, if open { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, &st);
        g.text(&[0xE70D], &g.fonts.body_icons, r, fg, Align::Center);
    }

    /// A button of the command bar that opens a drop-down: its icon, its label if it has one, and an arrow. Returns where
    /// its icon's ink ends.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn drop_button(&mut self, g: &Gfx, r: D2D_RECT_F, id: Hit, glyph: u16, label: &str, enabled: bool, open: bool) -> f32 {
        self.hits.add(id, r);
        let st = self.state(id, enabled);
        let fg = ui::bar_button(g, r, if open { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, &st);
        let p = cmd_parts(g, glyph, label, true);
        // (Without a name they're all `DROP_W`, whatever the icon: it goes in the middle.)
        let x = g.snap(((r.right - r.left - p.w) / 2.0).max(0.0));
        draw_cmd(g, r, &p, x, glyph, label, fg);
        g.text(&[0xE70D], &g.fonts.caption_icons, rect(r.left + x + p.arrow, r.top, 14.0, NAV), fg, Align::Left);
        r.left + x + p.icon_end
    }

    /// The breadcrumb rows: the buttons, then the crumbs under them. Returns where they end.
    /// The tab strip along the top (tabstrip.rs, shared with the text editor). Returns the strip's bottom, and
    /// whether the tabs are still moving.
    fn draw_tabs(&mut self, g: &Gfx, main: D2D_RECT_F, inner: D2D_RECT_F) -> (f32, bool) {
        use super::tabstrip::TabSpec;
        let t = theme::t();
        let n = self.explorer.tabs.len();
        let specs: Vec<TabSpec> = (0..n).map(|k| self.tab_spec(k)).collect();
        // Clear of Windows' buttons when the explorer reaches the window's right edge (the preview closed), in the
        // title bar's row.
        let right = if self.chrome() && main.top < TITLE_H { main.right.min(self.size_dip().0 - CAPTION_W * 3.0 - 8.0) } else { main.right };
        let strip = rect(main.left, main.top, (right - main.left).max(0.0), STRIP_H);
        let (front, focused) = (self.explorer.active_tab, self.explorer.focused);
        // Under Windows' buttons the strip's fill and line run on to the explorer's edge.
        if right < main.right {
            let gap = rect(right, main.top, main.right - right, STRIP_H);
            g.push_clip(gap);
            ui::surface(g, inner, 9.0, rgb(t.pane), theme::glass_pane());
            g.pop_clip();
            crate::ui::hairline_h(g, gap.left, gap.bottom - g.px(), gap.right - gap.left, t.divider);
        }
        self.draw_tab_strip(g, strip, inner, 9.0, &specs, front, focused, n > 1 || self.dual_on() || !self.view_only)
    }

    /// The buttons above the list, and the crumbs: back, forward, up, refresh, history, then the crumbs along the top row;
    /// the command bar and the filter on the row under it (the crumbs had a row of their own). The
    /// Inspector's button is by the counts bar (`draw_inspector_bar`). As tall as `PANE_HEAD` says, with the tabs.
    fn draw_nav(&mut self, g: &Gfx, main: D2D_RECT_F) -> (f32, bool) {
        let t = theme::t();
        let y = main.top + CRUMB_TOP;
        let can_up = self.explorer.place.as_ref().and_then(Place::parent).is_some();
        let mut x = main.left + BAR_MARGIN;
        for (id, glyph, enabled) in [
            (Hit::ExplorerBack, 0xE72Bu16, self.explorer.history.can_back()),
            (Hit::ExplorerForward, 0xE72A, self.explorer.history.can_forward()),
            (Hit::ExplorerUp, 0xE74A, can_up),
            (Hit::ExplorerRefresh, 0xE72C, true),
        ] {
            self.nav_button(g, rect(x, y, NAV, NAV), id, glyph, enabled, false);
            x += NAV + 2.0;
        }
        let hist = rect(x, y, 20.0, NAV);
        let open = matches!(self.menu, Some((menus::MenuKind::History, _)));
        self.history_button(g, hist, Hit::ExplorerHistory, true, open);

        // The crumbs, beside the buttons.
        let (cx0, cx1) = (hist.right + 6.0, main.right - 8.0);
        let crumbs = rect(cx0, y, (cx1 - cx0).max(0.0), NAV);
        self.hits.add(Hit::CrumbArea, crumbs);
        let gliding = self.draw_crumbs(g, crumbs);
        // The row under them, from the right: the grouping, the layout. (Bookmarks and places are the sidebar's,
        // always there now; the browse mode button went, 2026-11-16: B, Ctrl+B and pulling the card's edge still
        // switch.)
        // The row is a floating bar like the counts' under the list: rounded, its shadow under it,
        // the pane's surface, inset from the card's edges, no divider under it; its buttons `BAR_PAD` inside it.
        let y = y + NAV + CRUMB_FOOT + BAR_PAD;
        let (row_l, row_r) = (main.left + BAR_MARGIN, main.right - BAR_MARGIN);
        // The filter is a box of its own at the row's right end (out of the command bar), level
        // with the bar, the text box being the whole box. The command bar keeps its room first, Sort's and View's names
        // too (they went before the box had narrowed at all): the box narrows to `FILTER_MIN`, then
        // shrinks into a square with the magnifier alone, eased both ways (`Hit::FilterOpen`), and only then does the
        // bar give anything up; in use there, it opens leftwards over the command bar, which fades under it. Room to
        // spare is left empty between the file commands and Sort and View, each bar as wide as its buttons.
        // The file commands have their names while the box has its narrowest beside them, else New alone.
        let named = cmd_w(g, SORT_ICON, self.list_sort_label()) + cmd_w(g, self.explorer.look.layout.label().1, "View");
        let natural = |cmds: f32| (2.0 * BAR_PAD + cmds - 2.0 + FILTER_GAP + 2.0 * BAR_PAD + named + 2.0).ceil();
        let mut all_cmds: f32 = (0..COMMANDS.len()).map(|i| named_w(g, i) + 2.0).sum();
        let names = row_l + natural(all_cmds) + FILTER_GAP + FILTER_MIN <= row_r;
        if !names {
            all_cmds = named_w(g, 0) + 2.0 + (COMMANDS.len() - 1) as f32 * (NAV + 2.0);
        }
        let bar_natural = natural(all_cmds);
        let room = row_r - (row_l + bar_natural) - FILTER_GAP;
        let in_use = self.explorer.field == Some(EField::Filter) || !self.explorer.filter.edit.units().is_empty();
        let narrow = room < FILTER_MIN;
        let open = self.fades.get(Hit::FilterOpen, !narrow || in_use);
        // Shrinking, from the width it was open at (it would jump down to what's left beside the bar).
        let open_w = if !narrow {
            room.min(FILTER_W)
        } else if in_use {
            row_r - row_l
        } else {
            self.explorer.filter_open_w.max(BAR_H)
        };
        if !narrow || in_use {
            self.explorer.filter_open_w = open_w;
        }
        let w = BAR_H + (open_w - BAR_H) * open;
        let search = rect(row_r - w, y - BAR_PAD, w, BAR_H);
        // The command bar up to the box (to its square while it opens over the bar).
        let bar_right = if narrow { row_r - BAR_H - FILTER_GAP } else { search.left - FILTER_GAP };
        let cmd_bar = rect(row_l, y - BAR_PAD, (bar_right - row_l).max(0.0), BAR_H);
        let bar_k = if narrow { 1.0 - open } else { 1.0 };
        let bar_hits = self.hits.len();
        if bar_k > 0.005 {
            if bar_k < 1.0 {
                g.push_fade(bar_k, 1.0, 0.0, 0.0);
            }
            self.draw_cmd_bar(g, cmd_bar, y, all_cmds, names);
            if bar_k < 1.0 {
                g.pop_fade();
                // While the box moves over it the bar takes no clicks.
                self.hits.truncate(bar_hits);
            }
        }
        self.draw_filter_box(g, search, open);
        let _ = t;
        (cmd_bar.bottom + 4.0, gliding)
    }

    /// The command bar's room (its buttons' row at `y`): the file commands in a bar of their own, as many as fit, then
    /// Sort and View in another at its right, by the filter box.
    fn draw_cmd_bar(&mut self, g: &Gfx, cmd_bar: D2D_RECT_F, y: f32, all_cmds: f32, names: bool) {
        // Sort named after what it's sorted by, as the viewer's; View always View, its icon the view showing; while there's
        // room for that beside all the commands (Sort's name stays the longer).
        let (view_label, view_glyph) = ("View", self.explorer.look.layout.label().1);
        let sort_label = self.list_sort_label();
        let (sort_named, view_named) = (cmd_w(g, SORT_ICON, sort_label), cmd_w(g, view_glyph, view_label));
        let room = cmd_bar.right - cmd_bar.left;
        let spare = room - (2.0 * BAR_PAD + all_cmds - 2.0) - FILTER_GAP - (2.0 * BAR_PAD + 2.0);
        let (sort_w, view_w) = if sort_named + view_named <= spare {
            (sort_named, view_named)
        } else if sort_named + DROP_W <= spare {
            (sort_named, DROP_W)
        } else {
            (DROP_W, DROP_W)
        };
        // Then New's, so the other commands keep their places longest.
        let new_named = named_w(g, 0);
        let new_w = if spare >= 2.0 * DROP_W { new_named } else { DROP_W };
        // Beside one command at least; a very narrow pane's gives up Sort.
        let most = room - (2.0 * BAR_PAD + new_w) - FILTER_GAP;
        let sort = 2.0 * BAR_PAD + sort_w + 2.0 + view_w <= most;
        let view_bar_w = 2.0 * BAR_PAD + view_w + if sort { sort_w + 2.0 } else { 0.0 };
        let view_bar = D2D_RECT_F { left: cmd_bar.right - view_bar_w, ..cmd_bar };
        // No wider than its buttons: what's left over is empty, between the two bars.
        let files_w = 2.0 * BAR_PAD + if names { all_cmds - 2.0 } else { new_w + (COMMANDS.len() - 1) as f32 * (NAV + 2.0) };
        let files_bar = D2D_RECT_F { right: (view_bar.left - FILTER_GAP).min(cmd_bar.left + files_w), ..cmd_bar };
        if files_bar.right - files_bar.left >= 2.0 * BAR_PAD + new_w {
            self.command_surface(g, files_bar);
            // New (a drop-down), then Cut, Copy, Paste, Rename, Share, Delete, as Explorer's command bar.
            let limit = files_bar.right - BAR_PAD;
            let mut cx = files_bar.left + BAR_PAD;
            let new_open = matches!(self.menu, Some((menus::MenuKind::NewItem, _))) && !self.drawing_other;
            for (i, &glyph) in COMMANDS.iter().enumerate() {
                let w = if i == 0 { new_w } else if names { named_w(g, i) } else { NAV };
                if cx + w > limit + 0.5 {
                    break;
                }
                let enabled = self.explorer_command_enabled(i as u8);
                let (r, id) = (rect(cx, y, w, NAV), Hit::ExplorerCommand(i as u8));
                if i == 0 {
                    self.drop_button(g, r, id, glyph, if w > DROP_W { "New" } else { "" }, enabled, new_open);
                } else if names {
                    self.named_button(g, r, id, glyph, CMD_NAMES[i], enabled, ui::Kind::Subtle);
                } else {
                    self.nav_button(g, r, id, glyph, enabled, false);
                }
                cx += w + 2.0;
            }
        }
        if view_bar.left < cmd_bar.left {
            return;
        }
        self.command_surface(g, view_bar);
        let mut x = view_bar.left + BAR_PAD;
        if sort {
            let open = matches!(self.menu, Some((menus::MenuKind::ListSort, _))) && !self.drawing_other;
            self.drop_button(g, rect(x, y, sort_w, NAV), Hit::ExplorerSort, SORT_ICON, if sort_w > DROP_W { sort_label } else { "" }, true, open);
            x += sort_w + 2.0;
        }
        let open = matches!(self.menu, Some((menus::MenuKind::Layout, _))) && !self.drawing_other;
        let icon_end = self.drop_button(g, rect(x, y, view_w, NAV), Hit::ExplorerLayout, view_glyph, if view_w > DROP_W { view_label } else { "" }, true, open);
        // A dot on its icon's corner while this folder isn't shown as the rest are (its tooltip says why).
        if self.own_view() {
            let c = if open { ui::on_ink(theme::t()) } else { rgb(theme::t().accent) };
            g.fill_round(rect(g.snap(icon_end - 0.7), y + 4.0, 5.0, 5.0), 2.5, c);
        }
    }

    /// A bar of the command row (`bar_surface`), which the explorer's own.
    fn command_surface(&mut self, g: &Gfx, bar: D2D_RECT_F) {
        self.hits.add(Hit::ExplorerCard, bar);
        bar_surface(g, bar);
    }

    /// The breadcrumbs in `area`: where you are is the last one, the others open their folder. A click on the last one or
    /// the empty space after it turns the row into a text box with the path in it, each name gliding to its place in the
    /// path, and back when the box closes. A right-click on a crumb or a chevron opens that folder's popup. When they don't fit, the leading ones
    /// fold into "…", whose right-click menu has them. Returns whether it's still moving.
    fn draw_crumbs(&mut self, g: &Gfx, area: D2D_RECT_F) -> bool {
        let Some(place) = self.explorer.place.clone() else {
            self.explorer.hidden_crumbs.clear();
            return false;
        };
        let t = theme::t();
        let (x0, y, h) = (area.left, area.top, area.bottom - area.top);
        // The highlight and the text box are one size.
        let fr = D2D_RECT_F { top: area.top - CRUMB_BOX_GROW, bottom: area.bottom + CRUMB_BOX_GROW, ..area };
        let all = explorer::crumbs(&place);
        let CrumbRow { from, more_w, laid } = lay_crumbs(g, &all.iter().map(Place::name).collect::<Vec<_>>(), area);
        self.explorer.hidden_crumbs = all[..from].to_vec();

        let open = self.explorer.path_edit.as_ref().is_some_and(|p| p.inline);
        let now = std::time::Instant::now();
        let b = &mut self.explorer.crumb_box;
        b.k.set(if open { 1.0 } else { 0.0 }, now);
        b.k.step(now);
        let k = b.k.value(now).clamp(0.0, 1.0);
        let moving = b.k.moving(now);

        // The box: the highlight under the pointer becomes it.
        self.hits.add(Hit::CrumbArea, fr);
        // (Kept lit under the box rising over it, or the row dims first.)
        let over = open || self.hover == Some(Hit::CrumbArea) || self.hover == Some(Hit::Crumb(all.len() - 1));
        let lit = self.fades.hover(Hit::CrumbArea, over);
        // From the current folder to the row's end; the box is the whole row from the start.
        let near = laid.last().map_or(fr.left, |(r, _)| r.left);
        ui::crumb_area_frame(g, D2D_RECT_F { left: near, ..fr }, lit * (1.0 - k));
        if k > 0.0 {
            ui::lift(g, fr, ui::CONTROL_R, t, k);
        }
        if open {
            self.hits.add(Hit::ExplorerPath, fr);
            if let Some(pp) = &mut self.explorer.path_edit {
                pp.anchor = fr;
            }
        } else {
            if from > 0 {
                self.hits.add(Hit::CrumbMore, D2D_RECT_F { right: x0 + more_w + CHEVRON, ..fr });
            }
            for (j, (r, _)) in laid.iter().enumerate() {
                self.hits.add(Hit::Crumb(from + j), D2D_RECT_F { top: fr.top, bottom: fr.bottom, ..*r });
                if from + j + 1 < all.len() {
                    // As tall as the row: over and under it isn't the current folder's.
                    self.hits.add(Hit::CrumbChevron(from + j), D2D_RECT_F { left: r.right, right: r.right + CHEVRON, ..fr });
                }
            }
        }

        // The box's text, settled or being typed in.
        let typing = self.explorer.path_edit.as_ref().is_some_and(|p| p.inline && p.edited);
        if open {
            let focused = self.explorer.field == Some(EField::Path);
            let empty = self.explorer.path_edit.as_ref().is_none_or(|p| p.field.edit.units().is_empty());
            let clear = (!empty).then(|| {
                let cr = ui::TextField::clear_rect(fr);
                self.hits.add(Hit::PathClear, cr);
                (cr, self.state(Hit::PathClear, true))
            });
            let e = &mut self.explorer;
            let Some(pp) = e.path_edit.as_mut() else { return moving };
            let (tx, _) = pp.field.place_text(g, area, clear.is_some());
            let (a, z) = pp.field.edit.selection();
            e.crumb_box.dx = tx - area.left;
            e.crumb_box.selected = a != z && z - a == pp.field.edit.units().len();
            e.crumb_box.text = pp.field.edit.units().to_vec();
            if !moving || typing {
                // In the row's 28, as the search box and the popup's path box: the selection and caret are their height.
                let caret = pp.field.draw_text(g, area, t, focused, clear);
                if focused {
                    self.caret_rect = caret;
                }
                return moving;
            }
        }

        if k <= 0.0 {
            if from > 0 {
                let r = rect(x0, y, more_w, h);
                let st = self.state(Hit::CrumbMore, true);
let on = matches!(self.menu, Some((menus::MenuKind::Crumbs(_), _)));
                let fg = ui::crumb_frame(g, D2D_RECT_F { top: fr.top, bottom: fr.bottom, ..r }, &st, on, rgb(t.label));
                g.text(&wide("\u{2026}"), &g.fonts.body, r, fg, Align::Center);
                g.text(&[0xE76C], &g.fonts.caption_icons, rect(x0 + more_w, y, CHEVRON, h), rgb(t.placeholder), Align::Center);
            }
            let popup = self.explorer.path_edit.as_ref().and_then(|p| p.crumb);
            for (j, (r, name)) in laid.iter().enumerate() {
                let i = from + j;
                let last = i + 1 == all.len();
                let st = self.state(Hit::Crumb(i), true);
                // The last one lights with the whole row, as they open the same box.
                let chip = D2D_RECT_F { top: fr.top, bottom: fr.bottom, ..*r };
                let fg = if last && popup != Some(i) { rgb(t.text) } else { ui::crumb_frame(g, chip, &st, popup == Some(i), rgb(t.label)) };
                g.text(&wide(name), &g.fonts.body, *r, fg, Align::Center);
                if !last {
                    let glyph = if popup == Some(i + 1) { 0xE70D } else { 0xE76C };
                    let cr = rect(r.right, y + 4.0, CHEVRON, h - 8.0);
                    let st = self.state(Hit::CrumbChevron(i), true);
                    let fg = ui::crumb_frame(g, cr, &st, false, rgb(t.placeholder));
                    g.text(&[glyph], &g.fonts.caption_icons, cr, fg, Align::Center);
                }
            }
            return moving;
        }

        let hovered: Vec<f32> = (0..all.len()).map(|i| if open { 0.0 } else { self.state(Hit::Crumb(i), true).hover }).collect();
        // On the way: every name between its crumb and its place in the path, the chevrons turning into backslashes.
        let b = &self.explorer.crumb_box;
        let (was, tx, selected) = (b.text.clone(), area.left + b.dx, b.selected);
        // Closed on another text than where you are now (typed over, or gone elsewhere): the folders both have glide as
        // ever; with none in common the text gives way to the crumbs.
        let here = wide(&explorer::box_text(&place));
        let common = was.iter().zip(&here).take_while(|(a, b)| a == b).count();
        let same = was == here || (matches!(place, Place::Folder(_)) && here[..common].contains(&(b'\\' as u16)));
        let left_over = if same && common == here.len() { was[common..].to_vec() } else { Vec::new() };
        let units = if same { here } else { was };
        let ink = |c: u32, a: f32| gfx::rgba(c, a.clamp(0.0, 1.0));
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let Some(full) = g.layout(&units, &g.fonts.body, h) else { return moving };
        let clip = D2D_RECT_F { left: lerp(area.left, area.left + ui::FIELD_PAD), right: lerp(area.right, area.right - 28.0), ..fr };
        let clear = ui::TextField::clear_rect(fr);
        g.text(&[0xE894], &g.fonts.small_icons, clear, ink(t.label, k * k), Align::Center);
        g.push_clip(clip);
        let parts = if same { explorer::box_parts(&place, &all) } else { vec![None; all.len()] };
        let piece = |s: &[u16], x: f32, c: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F| {
            if c.a > 0.004 && !s.is_empty() {
                if let Some(l) = g.layout(s, &g.fonts.body, h) {
                    g.draw_layout(&l, x, y, c);
                }
            }
        };
        let at = |u: usize| tx + g.caret_at(&full, u.min(units.len())).0;
        if !same {
            piece(&units, tx, ink(t.text, k * 1.4 - 0.4));
        }
        piece(&left_over, at(units.len()), ink(t.text, k * 2.0 - 1.0));
        let gone = if same { (1.0 - k) * (1.0 - k) } else { 1.0 - k * 1.4 };
        let more_x = x0 + CRUMB_PAD + 1.0;
        // Where each name in the path starts out, as a crumb: its own letters in the crumb's name ("C:" in "Local Disk (C:)").
        let text_x = |j: usize| {
            let (r, name) = &laid[j];
            r.left + (r.right - r.left - g.measure(&wide(name), &g.fonts.body)) / 2.0
        };
        let split = |i: usize| -> Option<(String, String, f32)> {
            let (a, z) = parts[i]?;
            let j = i.checked_sub(from)?;
            let word = String::from_utf16_lossy(&units[a..z]);
            let (head, tail) = laid[j].1.split_once(word.as_str())?;
            Some((head.to_string(), tail.to_string(), text_x(j) + g.measure(&wide(head), &g.fonts.body)))
        };
        let shown_start = |i: usize| split(i).map(|s| s.2).or_else(|| i.checked_sub(from).map(text_x));
        // The folded ones are already spaced as in the path, just left of the first that shows: they slide in with it
        // (from the "…" itself they came out piled on each other).
        let lead = parts.get(from).copied().flatten().zip(shown_start(from)).map_or(0.0, |((a, _), x)| x - at(a));
        let start = |i: usize| shown_start(i).unwrap_or_else(|| parts[i].map_or(more_x, |(a, _)| at(a) + lead));
        if selected && same {
            let first = parts.iter().position(Option::is_some);
            if let (Some(i), Some((a, _)), Some((la, _))) = (first, first.and_then(|i| parts[i]), parts.last().copied().flatten()) {
                let last = parts.len() - 1;
                let right = lerp(start(last), at(la)) + at(units.len()) - at(la);
                let left = lerp(start(i), at(a));
                g.fill_round(D2D_RECT_F { left, right, top: area.top + 3.0, bottom: area.bottom - 3.0 }, ui::SELECT_R, gfx::rgba(theme::select_fill(t), k * k));
            }
        }
        // How far the first name in the path has gone: what isn't in it leaves along with it.
        let shift = parts.iter().enumerate().find_map(|(i, p)| p.map(|(a, _)| (at(a) - start(i)) * k)).unwrap_or(0.0);
        let unfolded = crate::motion::smooth((k - 0.35) / 0.65);
        if from > 0 {
            let dx = if same { -lead * k } else { 0.0 };
            let a = if same { 1.0 - k * 2.5 } else { gone };
            piece(&wide("\u{2026}"), more_x + dx, ink(t.label, a));
            g.text(&[0xE76C], &g.fonts.caption_icons, rect(x0 + more_w + dx, y, CHEVRON, h), ink(t.placeholder, a), Align::Center);
        }
        for i in 0..all.len() {
            let last = i + 1 == all.len();
            let base = if last { t.text } else { t.label };
            let shown = i.checked_sub(from);
            let mut moved = shift;
            if let Some((a, z)) = parts[i] {
                let word = &units[a..z];
                let (sx, dx) = (start(i), at(a));
                let nx = lerp(sx, dx);
                moved = nx - sx;
                let c = ui::link_color(if last { 1.0 } else { k.max(hovered[i]) });
                // A drive's crumb has the path's backslash already.
                let own_slash = split(i).is_some_and(|(_, tail, _)| tail == "\\");
                match (split(i), shown) {
                    (Some((head, tail, _)), _) => {
                        let hw = g.measure(&wide(&head), &g.fonts.body);
                        piece(&wide(&head), nx - hw, ink(base, gone));
                        piece(word, nx, c);
                        piece(&wide(&tail), nx + at(z) - dx, if own_slash { c } else { ink(base, gone) });
                    }
                    // Shortened as a crumb: the one fades into the other as they go.
                    (None, Some(j)) => {
                        piece(&wide(&laid[j].1), nx, ink(base, 1.0 - k * 1.5));
                        piece(word, nx, ink(t.text, k * 1.5 - 0.5));
                    }
                    // Folded away: out of the "…".
                    (None, None) => piece(word, nx, ink(t.text, unfolded)),
                }
                // Its backslash, from where its chevron is.
                let end = z + 1;
                if end <= units.len() && !own_slash {
                    let slash = nx + at(z) - dx;
                    let crumb_x = shown.map(|j| laid[j].0.right + 5.0).filter(|_| !last);
                    piece(&units[z..end], crumb_x.map_or(slash, |x| lerp(x, at(z))), ink(t.text, if shown.is_some() { k * k } else { unfolded }));
                }
            } else if let Some(j) = shown {
                piece(&wide(&laid[j].1), text_x(j) + moved, ink(base, gone));
            }
            if let (Some(j), false) = (shown, last) {
                let r = laid[j].0;
                let dx = if let (Some((_, z)), true) = (parts[i], same) { lerp(0.0, at(z) - (r.right + 5.0)) } else { moved };
                g.text(&[0xE76C], &g.fonts.caption_icons, rect(r.right + dx, y, CHEVRON, h), ink(t.placeholder, gone), Align::Center);
            }
        }
        g.pop_clip();
        moving
    }

    /// The name being changed, in `fr`: no box, the name's own row or cell with the selection and caret in it.
    fn draw_rename_field(&mut self, g: &Gfx, fr: D2D_RECT_F) {
        // (As much of it as the list shows.)
        let shown = self.explorer.list_geom.map_or(fr, |(list, _, _)| D2D_RECT_F { top: fr.top.max(list.top), bottom: fr.bottom.min(list.bottom), ..fr });
        self.hits.add(Hit::ExplorerRename, shown);
        let focused = self.explorer.field == Some(EField::Rename);
        if let Some((_, f)) = self.explorer.rename.as_mut() {
            let caret = f.draw_text(g, fr, theme::t(), focused, None);
            if focused {
                self.caret_rect = caret;
            }
        }
    }

    /// Details' headers, over `cols` (`slot`: where a dragged one would land).
    pub(super) fn draw_list_heads(&mut self, g: &Gfx, body: D2D_RECT_F, cols: &[ColDraw], slot: Option<(f32, f32)>) {
        let sort = self.explorer.look.sort;
        let xsort = self.explorer.look.xsort;
        let height = self.explorer.look.height;
        let rh = row_h() * height as f32;
        let icon_w = if height == 1 { ICON_W } else { (rh - 8.0) * 4.0 / 3.0 };
        let tree = self.explorer.tree_on();
        let bin = self.explorer.place == Some(Place::RecycleBin);
        let heads = HeadRow {
            archive: false,
            y: body.top + 2.0,
            bottom: body.bottom - self.footer_room(),
            slot,
            // Name's title starts where the icons of the rows furthest out do, past the room for folders' arrows.
            name_x: &|c| {
                let step = if tree { ARROW_ROOM.min((c.w - icon_w - 50.0).max(0.0)) } else { 0.0 };
                c.x + 6.0 + step + if height == 1 { (icon_w - SHELL_ICON) / 2.0 } else { 0.0 }
            },
            sorted: &|c| match xsort {
                Some((k, d)) => (k == c).then_some(d),
                None => (c.shared_sort() == Some(sort.field)).then_some(sort.descending),
            },
            // The Recycle Bin's columns are named as Explorer's are there.
            label: &|c| match (c, bin) {
                (ColKind::Parent, true) => "Original location",
                (ColKind::Path, true) => "Original path",
                (ColKind::Modified, true) => "Date deleted",
                (k, _) => k.label(),
            },
        };
        self.draw_heads(g, cols, &heads);
    }

    /// The headers, the rows and the footer. True while the list scrolls.
    pub(super) fn draw_list(&mut self, g: &Gfx, body: D2D_RECT_F) -> bool {
        let t = theme::t();
        let wide_footer = body.right - body.left >= 420.0;
        let footer_h = self.footer_room(); // one line always
        // The rows end where the command bar over them and the counts bar under them do, or short of the scrollbar, which
        // ends there then.
        self.fit_groups();
        let rows_h = self.explorer.spots(row_h() * self.explorer.look.height as f32).len(self.explorer.view.len());
        let over = rows_h > body.bottom - footer_h - (body.top + 2.0 + HEADER + 2.0);
        let list_left = body.left + BAR_MARGIN;
        let list_right = body.right - BAR_MARGIN - if over { ui::SCROLL_W + 4.0 } else { 0.0 };
        let (cols, slot, cols_moving) = self.explorer.heads.layout(&self.explorer.look.columns, list_left, list_right - list_left - 2.0);
        // Folder sizes being added up again shine, new ones pop (foldersizes.rs).
        if cols.iter().any(|c| c.kind == ColKind::Size) {
            self.sync_size_fx();
        }
        let size_fx = self.size_fx_on();
        let sizes_wanted = self.wants_folder_sizes();
        let figure_w = if sizes_wanted { Self::size_figure_width(g) } else { 0.0 };
        let (mut size_bars, mut sizes_unasked) = (false, false);
        let mut popping = false;

        let hy = body.top + 2.0;
        let raised = theme::raised();
        let hover_tint = ui::hover_tint();
        let height = self.explorer.look.height;
        let rh = row_h() * height as f32;
        let (icon_w, icon_h) = if height == 1 { (ICON_W, ICON_H) } else { ((rh - 8.0) * 4.0 / 3.0, rh - 8.0) };
        let tree = self.explorer.tree_on();
        self.draw_list_heads(g, body, &cols, slot);

        // Rows: `rh` tall (the view's Height, in rows), the thumbnail growing with it.
        // The rows stop 4 short of the scrollbar (it starts 12 in from the card's edge): a picked row's outline ran
        // under it.
        // The rows run on under the floating bar; scrolling counts only what's above it, so the
        // last row still comes up clear of it.
        let list = D2D_RECT_F { left: list_left, top: hy + HEADER + 2.0, right: list_right, bottom: body.bottom };
        self.hits.add(Hit::ExplorerList, D2D_RECT_F { left: body.left, right: body.right, ..list });
        self.explorer.drop_area = Some(D2D_RECT_F { bottom: (body.bottom - self.footer_room()).max(list.top), ..list });
        self.explorer.cell_tips.clear();
        // For the selection rectangle: where the list is, its rows' height, and the Name column's span.
        let name_span = cols.iter().find(|c| c.kind == ColKind::Name).map_or((list.left, list.right), |c| (c.x, c.x + c.w));
        self.explorer.list_geom = Some((list, rh, name_span));
        let view_h = (list.bottom - footer_h - list.top).max(1.0);
        let drawn_h = (list.bottom - list.top).max(1.0);
        self.fit_groups();
        let n = self.explorer.view.len();
        // A folder opening or closing in the list: how much of what's under it shows, and how far the rows below it are
        // from their places.
        let fold = self.explorer.fold.take().and_then(|f| f.shown().map(|k| (f, k)));
        let turn = self.explorer.turn.take().and_then(|t| t.shown().map(|k| (t, k)));
        let slide = fold.as_ref().map_or(0.0, |(f, k)| f.rows as f32 * rh * if f.closing { *k } else { k - 1.0 });
        let spots = self.explorer.spots(rh);
        let content_h = spots.len(n) + slide;
        // The first row under the folder or heading that's folding, and where it is.
        let (fold_top, fold_y) = match &fold {
            Some((f, _)) => match f.group {
                Some(k) => (f.at, spots.head_y(k) + spots.head),
                None => ((f.at + 1).min(n), spots.y(f.at) + rh),
            },
            None => (0, 0.0),
        };
        self.explorer.max_scroll = (content_h - view_h).max(0.0);
        if let Some(to) = self.explorer.take_anchor(false, list.top, |i| spots.y(i), rh) {
            // The view changed: the file under the pointer stays there.
            self.explorer.anim = None;
            self.explorer.scroll = to.clamp(0.0, self.explorer.max_scroll);
        }
        if let Some(i) = self.explorer.reveal.take() {
            // (The first row under a heading brings it along.)
            let (top, bottom) = (spots.y_with_head(i), spots.y(i) + rh);
            let (cur, _) = self.explorer.scroll_now();
            let to = if top < cur { top } else if bottom > cur + view_h { bottom - view_h } else { cur };
            self.explorer.anim = None;
            self.explorer.scroll = to.clamp(0.0, self.explorer.max_scroll);
        }
        let (scroll, moving) = self.explorer.scroll_now();
        let scroll = scroll.clamp(0.0, self.explorer.max_scroll);
        // The rows in sight: each one's index in the view (None: a closing folder's, gone from it), its place counted in
        // rows, and its top in the list's content.
        let mut in_sight: Vec<(Option<usize>, usize, f32)> = Vec::new();
        let run = |from: usize, to: usize, off: f32, out: &mut Vec<(Option<usize>, usize, f32)>| {
            let first = spots.at(scroll - off).max(from);
            let last = (spots.at(scroll + drawn_h - off) + 2).min(to);
            out.extend((first..last).map(|i| (Some(i), i, spots.y(i) + off)));
        };
        // Where what's under the folder is cut off, and the first and last places there.
        let mut cut = None;
        match &fold {
            None => run(0, n, 0.0, &mut in_sight),
            Some((f, k)) => {
                let (top, under) = (fold_top, fold_y);
                run(0, top, 0.0, &mut in_sight);
                if f.closing {
                    let ghosts = (0..f.ghosts.len()).map(|j| (None, top + j, under + j as f32 * rh));
                    in_sight.extend(ghosts.filter(|&(_, _, y)| y + rh > scroll && y < scroll + drawn_h));
                    run(top, n, slide, &mut in_sight);
                } else {
                    run(top, (top + f.rows).min(n), 0.0, &mut in_sight);
                    run((top + f.rows).min(n), n, slide, &mut in_sight);
                }
                let bottom = g.snap(list.top + under + f.rows as f32 * k * rh - scroll);
                cut = Some((bottom, top, if f.closing { None } else { Some(top + f.rows) }));
            }
        }
        // The furthest in any row is: in a narrow Name column every level goes in less, so they still tell apart.
        let deepest = self.explorer.depths.iter().copied().chain(fold.iter().flat_map(|(f, _)| f.ghosts.iter().map(|g| g.1))).max().unwrap_or(0);
        let want = ((icon_w * self.scale() / 64.0).ceil() as u32 * 64).clamp(64, 256);
        // The keyboard's fade: the selection in the accent and the cursor shown only with it (dimmer and hidden without).
        let keys = self.fades.get(Hit::Tab(u8::MAX), self.explorer.focused);
        let target = self.explorer.row_drag.as_ref().filter(|d| d.active).and_then(|d| d.target.clone());
        let lazy_shown = cols.iter().any(|c| c.kind.lazy());
        let mut lazy_wanted = Vec::new();
        // Cloud statuses, in their column or, without it, at the end of the name.
        let status_col = cols.iter().any(|c| c.kind == ColKind::Status);
        let mut synced = Vec::new();

        g.push_clip(D2D_RECT_F { left: body.left, right: body.right, ..list });
        if n == 0 && self.explorer.sections.is_empty() {
            self.draw_empty(g, list);
        }
        for (k, &start) in spots.starts.iter().enumerate() {
            let off = if fold.as_ref().is_some_and(|(f, _)| f.group.map_or(start > f.at, |at| k > at)) { slide } else { 0.0 };
            let top = list.top + spots.head_y(k) + off - scroll;
            if top < list.bottom && top + spots.head > list.top {
                self.draw_group_head(g, rect(list.left, g.snap(top), list.right - list.left, spots.head), k, list, turn.as_ref());
            }
        }
        let mut burst = None;
        for (vi, place, y) in in_sight {
            let (r, depth) = match (vi, &fold) {
                (Some(vi), _) => match self.explorer.row(vi) {
                    Some(r) => (r.clone(), self.explorer.depth_at(vi)),
                    None => break,
                },
                (None, Some((f, _))) => match f.ghosts.get(place - fold_top) {
                    Some(g) => g.clone(),
                    None => continue,
                },
                _ => continue,
            };
            let row = rect(list.left, g.snap(list.top + y - scroll), list.right - list.left, rh);
            // Under a folder opening or closing: covered from the bottom up.
            let cover = cut.filter(|&(_, from, to)| vi.is_none() || to.is_some_and(|to| place >= from && place < to)).map(|c| c.0);
            if cover.is_some_and(|b| row.top >= b) {
                continue;
            }
            let covered = cover.filter(|&b| row.bottom > b);
            if let Some(b) = covered {
                g.push_clip(D2D_RECT_F { bottom: b, ..row });
            }
            let visible = D2D_RECT_F { top: row.top.max(list.top), bottom: row.bottom.min(list.bottom).min(covered.unwrap_or(f32::MAX)), ..row };
            if let Some(vi) = vi.filter(|_| visible.bottom > visible.top) {
                self.hits.add(Hit::ExplorerRow(vi), visible);
            }
            // (No row has this number: a closing folder's rows take no hover or press.)
            let vi = vi.unwrap_or(usize::MAX);
            let selected = self.explorer.is_selected(&r.path);
            let cursor = self.explorer.cursor.as_deref().is_some_and(|c| explorer::same_path(c, &r.path));
            let is_target = false;
            let renaming = self.explorer.rename.as_ref().is_some_and(|(p, _)| explorer::same_path(p, &r.path));
            // Row states (the controls audit): picked, the accent tint (one or several alike);
            // hovered, a neutral lift; pressed, a wash over either; the keyboard's cursor outlined.
            let on_arrow = self.hover == Some(Hit::RowArrow(vi));
            let on_size = self.hover == Some(Hit::RowSize(vi));
            let hovered = (on_arrow || on_size || self.hover == Some(Hit::ExplorerRow(vi))) && target.is_none();
            let hover = self.fades.hover(Hit::ExplorerRow(vi), hovered);
            let lit = hovered && self.pressed == Some(Hit::ExplorerRow(vi)) && !self.explorer.row_drag.as_ref().is_some_and(|d| d.active);
            if self.launching(&r.path) {
                burst = Some(row);
            }
            // (Counted from the group's first row.)
            let from = match &fold {
                Some((f, _)) if vi == usize::MAX => if f.group.is_some() { fold_top } else { spots.start_of(f.at) },
                _ => spots.start_of(place),
            };
            let striped = (place - from) % 2 == 1 && self.settings.explorer_stripes;
            let base = if striped { t.stripe } else { t.sidebar };
            if striped {
                ui::surface(g, row, ui::R_SMALL, rgb(t.stripe), theme::glass_card());
            }
            if selected || is_target {
                ui::surface(g, row, ui::R_SMALL, if is_target { rgb(theme::dim(t.selected, theme::glass_dim())) } else if renaming { ui::renaming_fill() } else { ui::selected_fill(keys, hover) }, theme::glass_card());
            } else if hover > 0.0 {
                ui::surface_over(g, row, ui::R_SMALL, base, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..hover_tint }, theme::glass_card());
            }
            if lit {
                g.fill_round(row, ui::R_SMALL, ui::pressed_fill());
            }
            let at_cursor = if cursor { keys } else { 0.0 };
            if is_target {
                ui::stroke(g, row, ui::R_SMALL, rgb(t.accent));
            } else {
                ui::row_line(g, row, ui::R_SMALL, at_cursor);
            }
            let faded = if r.hidden || self.explorer.is_cut(&r.path) { ui::FADED } else { 1.0 };
            let ink = |c: u32| gfx::rgba(if selected && !renaming { ui::picked_ink(c) } else { c }, faded);
            let RowLook { badge, is_audio, is_text, .. } = row_look(&r, icon_h);
            if r.kind == Kind::Image && !is_audio {
                if !is_text {
                    self.thumbs.want(&r.path, r.stamp, want, r.cloud, selected);
                }
                if lazy_shown || badge {
                    lazy_wanted.push((r.path.clone(), r.stamp, r.cloud));
                }
            }
            let tag = self.explorer.tags.get(&r.path);
            let meta = explorer::with_norm(&r.path, |k| self.explorer.meta.get(k).cloned());
            if r.shell.is_none() && crate::syncstatus::synced(&r.path) {
                synced.push(r.path.clone());
            }
            let status = sync_status(&r);
            for c in &cols {
                let (x, w) = (c.x, c.w);
                if c.dragged {
                    // Lifted over the others, as its header is.
                    g.fill(rect(x, row.top, w, rh), gfx::rgba(raised.popup, 0.92));
                }
                if c.kind == ColKind::Status {
                    if let Some(s) = status {
                        // Under the heading's first letters, as every column's values are.
                        draw_sync_status(g, rect(x + 8.0, row.top, 14.0f32.min((w - 8.0).max(0.0)), rh), s, faded);
                        if hovered {
                            self.explorer.cell_tips.push((rect(x, row.top, w, rh), s.label().into()));
                        }
                    }
                    continue;
                }
                if c.kind != ColKind::Name {
                    let text = cell_text(&r, c.kind, meta.as_deref());
                    let right = c.kind.right_aligned();
                    let cr = cell_rect(c, row.top, rh);
                    if text.is_empty() && sizes_wanted && c.kind == ColKind::Size {
                        // A folder still being added up: a bar where its size will be.
                        match self.blank_size(&r) {
                            Blank::Waiting(since) => {
                                self.draw_size_bar(g, since, cr, ink(t.placeholder), lit);
                                size_bars = true;
                            }
                            Blank::Unasked => sizes_unasked = true,
                            Blank::Nothing => {}
                        }
                    }
                    let mut colour = ink(t.placeholder);
                    if sizes_wanted && c.kind == ColKind::Size && r.is_folder() && r.shell.is_none() && r.dir_size.is_some() && vi != usize::MAX && !c.dragged && visible.bottom > visible.top {
                        // A click on the figure adds it up again.
                        self.hits.add(Hit::RowSize(vi), D2D_RECT_F { left: (x + w - 10.0 - figure_w).max(x), top: visible.top, right: x + w, bottom: visible.bottom });
                        if on_size && hovered {
                            colour = ink(t.text);
                        }
                    }
                    if !text.is_empty() {
                        if size_fx && c.kind == ColKind::Size && r.is_folder() {
                            // Being added up again (a shine), or a new size in (a pop).
                            popping |= self.draw_folder_size(g, &r, &text, cr, colour, lit);
                        } else {
                            g.text_tabular(&wide(&text), &g.fonts.body, cr, colour, if right { Align::Right } else { Align::Left });
                        }
                        // Cut off, in the row under the pointer: its full text for a tooltip.
                        if hovered && g.measure_tabular(&wide(&text), &g.fonts.body) > cr.right - cr.left + 0.5 {
                            self.explorer.cell_tips.push((rect(x, row.top, w, rh), text));
                        }
                    }
                    continue;
                }
                // Name: a folder's arrow, the thumbnail or glyph, the name, its tags; further in under a folder open in
                // the list (as far as leaves the name some room).
                let room = (w - icon_w - 50.0).max(0.0);
                let level = ((room - ARROW_ROOM) / deepest.max(1) as f32).clamp(5.0, INDENT);
                let step = if tree { (ARROW_ROOM + depth as f32 * level).min(room) } else { 0.0 };
                let ib = rect(x + 6.0 + step, row.top + (rh - icon_h) / 2.0, icon_w, icon_h);
                // Squeezed narrower than its picture (every column shrinks): kept inside the cell.
                let squeezed = w < icon_w + 6.0 + step;
                if step >= ARROW_ROOM && r.opens_in_place() {
                    // Just left of the folder's icon (16 wide, in the middle of its box).
                    let mid = ib.left + (icon_w - SHELL_ICON) / 2.0 - ARROW_GAP;
                    // (Half a DIP down: the glyph sits high in its line.)
                    let ab = rect(mid - 9.0, row.top + 0.5, 18.0, rh);
                    if vi != usize::MAX && !c.dragged && visible.bottom > visible.top {
                        // Everything left of it too, out to the row's edge (or the column's, when Name isn't the first).
                        let left = if cols.iter().any(|o| o.x < x) { x } else { row.left };
                        self.hits.add(Hit::RowArrow(vi), D2D_RECT_F { left, top: visible.top, right: ab.right, bottom: visible.bottom });
                    }
                    let colour = ink(if on_arrow && hovered { t.text } else { t.placeholder });
                    let open = self.explorer.is_open(&r.path);
                    match turn.as_ref().filter(|(t, _)| explorer::with_norm(&r.path, |k| k == t.key)) {
                        Some((_, k)) => {
                            let (cx, cy) = ((ab.left + ab.right) / 2.0, (ab.top + ab.bottom) / 2.0);
                            g.turned(90.0 * k, cx, cy, || g.text(&[0xE76C], &g.fonts.small_icons, ab, colour, Align::Center));
                        }
                        None => g.text(&[if open { 0xE70D } else { 0xE76C }], &g.fonts.small_icons, ab, colour, Align::Center),
                    }
                }
                if squeezed {
                    g.push_clip(rect(x, row.top, w.max(0.0), rh));
                }
                self.draw_row_icon(g, &r, ib, false, faded, meta.as_deref());
                if squeezed {
                    g.pop_clip();
                }
                let tx = x + step + icon_w + 14.0;
                let mut name_right = x + w - 6.0;
                if let Some(s) = status.filter(|_| !status_col && self.settings.cloud_icons) {
                    let sr = rect(name_right - 14.0, row.top, 14.0, rh);
                    draw_sync_status(g, sr, s, faded);
                    if hovered {
                        self.explorer.cell_tips.push((sr, s.label().into()));
                    }
                    name_right -= SYNC_W;
                }
                if tag.favourite {
                    g.text(&[0xE735], &g.fonts.small_icons, rect(name_right - 14.0, row.top, 14.0, rh), rgb(0xF2C94C), Align::Center);
                    name_right -= 18.0;
                }
                if let Some(ci) = tag.colour {
                    let col = explorer::COLOURS[ci as usize].1;
                    g.fill_round(rect(name_right - 9.0, row.top + (rh - 8.0) / 2.0, 8.0, 8.0), 4.0, rgb(col));
                    name_right -= 14.0;
                }
                if renaming {
                    // As tall as the row, its text exactly where the name was (it jumped right).
                    let left = tx - crate::ui::FIELD_PAD;
                    let fr = rect(left, row.top, (x + w - 4.0 - left).max(40.0), rh);
                    self.draw_rename_field(g, fr);
                } else {
                    g.text(&wide(&r.name), &g.fonts.body, rect(tx, row.top, (name_right - tx).max(0.0), rh), ink(t.text), Align::Left);
                    // The name's tooltip whether it's cut off or not, the same for every file.
                    if hovered {
                        self.explorer.cell_tips.push((rect(x, row.top, w, rh), r.name.clone()));
                    }
                }
            }
            if covered.is_some() {
                g.pop_clip();
            }
        }
        // It goes on until it has settled (unless the rows change, which ends it).
        let folding = fold.is_some() || turn.is_some();
        self.explorer.fold = fold.map(|(f, _)| f);
        self.explorer.turn = turn.map(|(t, _)| t);
        let bursting = self.draw_burst(g, burst, 4.0);
        g.pop_clip();
        crate::syncstatus::show(self.hwnd.0 as isize, self.explorer.pane_key(), synced);
        self.sync_icons_drawn();
        if !lazy_wanted.is_empty() {
            self.want_meta(&lazy_wanted);
        }
        // Filtering by a field: every file's details, nearest the top first.
        if std::mem::take(&mut self.explorer.search_meta) {
            let all: Vec<(PathBuf, u64, bool)> = self.explorer.rows.iter().filter(|r| !r.is_folder()).map(|r| (r.path.clone(), r.stamp, r.cloud)).collect();
            self.want_meta(&all);
        }
        // The selection rectangle, from its press (scrolled with the list) to the pointer, inside the list.
        let live = self.explorer.marquee.as_ref().filter(|m| m.active).map(|m| {
            let (x0, y0) = (m.start.0, m.start.1 - scroll + list.top);
            let (x1, y1) = m.pointer;
            D2D_RECT_F { left: x0.min(x1).max(list.left), top: y0.min(y1).max(list.top), right: x0.max(x1).min(list.right), bottom: y0.max(y1).min(list.bottom) }
        });
        self.draw_marquee(g, live);

        // The scrollbar, whenever the list overflows: drag the thumb, or press the track to jump there.
        let mut bar = None;
        if self.explorer.max_scroll > 0.0 {
            let track = rect(body.right - BAR_MARGIN - ui::SCROLL_W - 2.0, list.top, BAR_MARGIN + ui::SCROLL_W + 2.0, view_h);
            self.hits.add(Hit::ExplorerThumb, track);
            let thumb_h = (view_h * view_h / content_h).max(28.0);
            let ty = list.top + (view_h - thumb_h) * scroll / self.explorer.max_scroll;
            bar = Some((ty, thumb_h));
            let held = self.explorer.thumb_drag.is_some();
            let lit = self.fades.hover(Hit::ExplorerThumb, held || self.hover == Some(Hit::ExplorerThumb));
            ui::scroll_thumb(g, rect(body.right - BAR_MARGIN - ui::SCROLL_W, ty, ui::SCROLL_W, thumb_h), lit);
        }

        self.explorer.geo = Some(std::rc::Rc::new(Geo { list, scroll, shape: Shape::Rows { spots, cols: cols.into(), tree, deepest }, thumb: bar }));
        self.draw_footer(g, body, list.bottom, wide_footer);
        if size_bars {
            self.size_bars_drawn();
        }
        // Listed before the Size column showed: asked for now, and drawn next frame.
        if sizes_unasked {
            self.request_folder_sizes();
        }
        moving || cols_moving || bursting || popping || sizes_unasked || folding
    }

    /// The list's empty space: why it's empty (loading, an error, nothing matching), and Sign in for a share.
    pub(super) fn draw_empty(&mut self, g: &Gfx, list: D2D_RECT_F) {
        let t = theme::t();
        let loading = self.explorer.loading.is_some_and(|t| t.elapsed().as_millis() >= LOADING_MS as u128 - 20);
        let msg = if self.explorer.place.is_none() || (self.explorer.loading.is_some() && !loading) {
            ""
        } else if loading {
            "Loading\u{2026}"
        } else if let Some(e) = self.explorer.error.as_deref() {
            e
        } else if matches!(self.explorer.place, Some(Place::Search(..))) {
            if self.explorer.search.as_ref().is_some_and(|s| !s.done) { "Searching\u{2026}" } else { "Nothing found" }
        } else if !self.explorer.filter.edit.units().is_empty() {
            if self.searchable_root().is_some() { "Nothing here matches: press Enter to search subfolders" } else { "Nothing matches the filter" }
        } else if matches!(self.explorer.place, Some(Place::Collection(_))) {
            "Nothing tagged with this yet"
        } else if self.explorer.place == Some(Place::RecycleBin) {
            "The Recycle Bin is empty"
        } else {
            "This folder is empty"
        };
        g.text(&wide(msg), &g.fonts.body, rect(list.left, list.top + 12.0, list.right - list.left, 24.0), rgb(t.placeholder), Align::Center);
        if msg == explorer::SIGN_IN_ERROR {
            let label = "Sign in\u{2026}";
            let bw = (g.measure(&wide(label), &g.fonts.body) + 32.0).ceil().max(120.0);
            let b = rect(g.snap((list.left + list.right - bw) / 2.0), g.snap(list.top + 46.0), bw, 30.0);
            self.hits.add(Hit::ExplorerSignIn, b);
            let st = self.state(Hit::ExplorerSignIn, true);
            let fg = crate::ui::button_frame(g, b, crate::ui::Kind::Standard, &st);
            g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
        }
    }

    /// A row's picture in `ib`: its thumbnail (with a play badge, and a video's length when there's room), else
    /// Looker's red icon for the type, Windows' icon for a folder, drive or file Looker can't open, else a glyph.
    /// `lit`: on the solid accent (everything white); `faded`: a cut or hidden file's opacity.
    pub(super) fn draw_row_icon(&mut self, g: &Gfx, r: &explorer::Row, ib: D2D_RECT_F, lit: bool, faded: f32, meta: Option<&Meta>) {
        self.draw_row_icon_sized(g, r, ib, lit, faded, meta, 48.0);
    }

    /// `draw_row_icon` with type and folder icons up to `cap` DIPs (the grid views' big cells; the list keeps 48, its
    /// folders 16).
    pub(super) fn draw_row_icon_sized(&mut self, g: &Gfx, r: &explorer::Row, ib: D2D_RECT_F, lit: bool, faded: f32, meta: Option<&Meta>, cap: f32) {
        self.draw_row_icon_as(g, r, ib, lit, faded, meta, cap, &|k, dip, opacity, tint| shell_icon_at(g, k, ib, dip, opacity, tint));
    }

    /// The same for a file on its way to another view: its icon `size.0` DIPs across now, between `size.1` and `size.2`.
    /// True while the icon isn't in yet at the size it's going to.
    pub(super) fn draw_row_icon_moving(&mut self, g: &Gfx, r: &explorer::Row, ib: D2D_RECT_F, faded: f32, meta: Option<&Meta>, size: (f32, f32, f32)) -> bool {
        let waiting = std::cell::Cell::new(false);
        self.draw_row_icon_as(g, r, ib, false, faded, meta, 256.0, &|k, _, opacity, _| {
            let (found, pending) = shell_icon_moving(g, k, ib, size, opacity);
            waiting.set(waiting.get() || pending);
            found
        });
        waiting.get()
    }

    /// A row's picture, Windows' icons drawn by `shell` (the icon, its size, its opacity, its tint).
    #[allow(clippy::too_many_arguments)]
    fn draw_row_icon_as(&mut self, g: &Gfx, r: &explorer::Row, ib: D2D_RECT_F, lit: bool, faded: f32, meta: Option<&Meta>, cap: f32, shell: &dyn Fn(&shell_icons::Kind, f32, f32, Option<u32>) -> bool) {
        let t = theme::t();
        let icon_h = ib.bottom - ib.top;
        let ink = |c: u32| if lit { gfx::rgba(t.on_accent, 1.0) } else { gfx::rgba(c, faded) };
        let RowLook { badge, moving_picture, is_audio, is_text } = row_look(r, icon_h);
        let mut drew = false;
        let type_dip = if icon_h >= 32.0 { icon_h.min(cap).floor() } else { SHELL_ICON };
        let type_opacity = if lit { 1.0 } else { faded.max(0.8) };
        if is_text {
            // Windows' icon for the type, rather than a picture of the page.
            drew = shell(&file_icon(r), type_dip, type_opacity, lit.then_some(t.on_accent));
            if !drew && is_audio {
                g.text(&[0xF802], if icon_h >= 96.0 { &g.fonts.hero_icons } else if icon_h >= 32.0 { &g.fonts.large_icons } else { &g.fonts.body_icons }, ib, ink(t.icon), Align::Center);
                drew = true;
            }
        } else if r.kind == Kind::Image {
            if let Some(th) = self.thumbs.get(&r.path, r.stamp) {
                // No plate behind it: a transparent picture shows the list through.
                th.draw_fit(g, ib);
                drew = true;
                if moving_picture {
                    video::draw_play_badge(g, ib);
                }
                if let Some(d) = meta.and_then(|m| m.duration_us).filter(|_| badge) {
                    video::draw_duration_badge(g, ib, d);
                }
            }
        }
        if !drew && matches!(r.kind, Kind::Image | Kind::Other) {
            // No thumbnail (yet, or ever), or a file Looker can't open: Windows' icon for it, not a grey glyph. A
            // thumbnail takes over when it arrives.
            drew = shell(&file_icon(r), type_dip, type_opacity, lit.then_some(t.on_accent));
        }
        if !drew && r.is_folder() {
            // Windows' icon; on the solid accent recoloured white, as VEIL Transient does a picked folder. Big cells get it
            // big (the jumbo list goes to 256).
            let dip = if cap > 48.0 && icon_h >= 32.0 { icon_h.min(cap).floor() } else { SHELL_ICON };
            drew = shell(&row_icon(r), dip, if lit { 1.0 } else { faded }, lit.then_some(t.on_accent));
        }
        if !drew {
            let (glyph, tint) = match r.kind {
                Kind::Drive => (0xEDA2u16, t.icon),
                Kind::Folder => (0xE8D5, FOLDER_TINT),
                Kind::Image => (0xE91B, t.icon),
                Kind::Other => (0xE7C3, t.icon),
            };
            g.text(&[glyph], &g.fonts.body_icons, ib, ink(tint), Align::Center);
        }
    }

    /// Whether `path` is the row whose file was just opened with Windows (its burst still running).
    pub(super) fn launching(&self, path: &Path) -> bool {
        self.explorer.launch.as_ref().is_some_and(|(p, _)| explorer::same_path(p, path))
    }

    /// The launching row was drawn at `shape` (rounded `radius`): kept for `draw_burst_over`, which draws the
    /// burst over everything once the frame's UI is in. True while it runs (or not at all: the row isn't drawn).
    pub(super) fn draw_burst(&mut self, _g: &Gfx, shape: Option<D2D_RECT_F>, radius: f32) -> bool {
        if let Some(s) = shape {
            self.explorer.launch_shape = Some((s, radius));
        }
        self.explorer.launch.is_some()
    }

    /// A file opened with Windows from its row: the row's outline pops out and fades, on the
    /// motion curve, over everything (the tab strip, the bars, the other pane: 3.0.43.0 drew it inside the list,
    /// where the strip cut off a top row's), under menus. Not with Windows' animation effects off. True while it runs.
    pub(super) fn draw_burst_over(&mut self, g: &Gfx) -> bool {
        const SECS: f32 = 0.55;
        const REACH: f32 = 18.0;
        let Some((_, at)) = self.explorer.launch else { return false };
        let t = at.elapsed().as_secs_f32() / SECS;
        if crate::trace::perf_on() {
            crate::trace::perf(format!("burst frame t={t:.3} row drawn={} active={}", self.explorer.launch_shape.is_some(), self.active));
        }
        if !crate::motion::enabled() || t >= 1.0 {
            self.explorer.launch = None;
            return false;
        }
        let Some((shape, radius)) = self.explorer.launch_shape else { return true };
        let e = crate::motion::ease_out(t);
        let grow = REACH * e;
        // A long row (Details, List, a column) goes sideways a third as far: bursting as far as it is tall it reads
        // as a thin line flying off. A grid's cell (Tiles, the icons) grows evenly all round, its corners with it,
        // so the ring keeps the cell's outline (it went out uneven, taller than wide).
        let long = shape.right - shape.left > 6.0 * (shape.bottom - shape.top);
        let (side, round) = if long { (0.33, 0.5) } else { (1.0, 1.0) };
        // A fill, not an outline: strongest at its growing edge, fading in towards the row and
        // faint over it. Drawn in a layer from the outside in, each smaller shape COPY-replacing the band inside the
        // last, so the steps don't add up; the layer fades out as the outline did.
        const STEPS: usize = 16;
        const EDGE: f32 = 1.0;
        const ROW: f32 = 0.3;
        let accent = theme::t().accent;
        g.push_fade(((1.0 - t).powf(1.2)).min(0.999), 1.0, 0.0, 0.0);
        g.copy_blend(|| {
            for i in 0..=STEPS {
                let k = 1.0 - i as f32 / STEPS as f32;
                let o = grow * k;
                let r = D2D_RECT_F { left: shape.left - o * side, top: shape.top - o, right: shape.right + o * side, bottom: shape.bottom + o };
                g.fill_round(r, radius + o * round, gfx::rgba(accent, ROW + (EDGE - ROW) * k.powf(0.8)));
            }
        });
        g.pop_fade();
        true
    }

    /// The room kept under the list for the floating bars: an explorer window's always, for the Inspector's button; the
    /// counts bar's alone goes to its margin while the view menu's Status bar is off (the folder's view's).
    pub(super) fn footer_room(&self) -> f32 {
        if self.explorer.look.status_bar || !self.view_only { FOOTER_H } else { BAR_MARGIN }
    }

    /// The floating bar under the list: the filter box (a search glyph, the text, a clear button) and the count.
    pub(super) fn draw_footer(&mut self, g: &Gfx, body: D2D_RECT_F, top: f32, wide_footer: bool) {
        let _ = (top, wide_footer);
        if self.explorer.out_of_sight {
            return;
        }
        let status = self.explorer_status();
        let t = theme::t();
        // The counts in a bar floating over the rows' bottom right, as wide as they are (the filter went up to the
        // command row). The explorer's own surface, its shadow under it, its own hit so a press on
        // it never lands on a row under it.
        // 19 from an icon to its text, 10 between parts (tight, so the size isn't cut off). The command
        // bar's icons and ink.
        const ICON_GAP: f32 = 19.0;
        const PART_GAP: f32 = 10.0;
        /// The counts' bar: its text this far from its ends.
        const COUNT_PAD: f32 = 12.0;
        if status.is_empty() || !self.explorer.look.status_bar {
            return;
        }
        let widths: Vec<f32> = status.iter().map(|(glyph, text)| if glyph.is_some() { ICON_GAP } else { 0.0 } + g.measure_tabular(&wide(text), &g.fonts.body).ceil() + 1.0).collect();
        let total = widths.iter().sum::<f32>() + PART_GAP * widths.len().saturating_sub(1) as f32;
        // Beside the Inspector's button at the corner (an explorer window's).
        let taken = if self.view_only { 0.0 } else { Self::INSPECTOR_BAR_W + BAR_MARGIN };
        let (left, right) = (body.left + BAR_MARGIN, body.right - BAR_MARGIN - taken);
        let y = body.bottom - BAR_MARGIN - BAR_H;
        let l = (right - total - 2.0 * COUNT_PAD).max(left);
        let cbar = rect(l, y, (right - l).max(0.0), BAR_H);
        if cbar.right - cbar.left <= 2.0 * COUNT_PAD {
            return;
        }
        self.floating_bar(g, cbar);
        self.toast_beside(cbar.left);
        let sr = rect(cbar.left + COUNT_PAD, y + BAR_PAD, (cbar.right - cbar.left - 2.0 * COUNT_PAD).max(0.0), FILTER_H);
        // Each part: an icon, then its text, right-aligned in its bar.
        let mut x = (sr.right - total).max(sr.left);
        g.push_clip(sr);
        for ((glyph, text), w) in status.iter().zip(widths) {
            let mut tx = x;
            if let Some(gl) = glyph {
                g.text(&[*gl], &g.fonts.body_icons, rect(x, sr.top, 14.0, sr.bottom - sr.top), rgb(t.text), Align::Center);
                tx += ICON_GAP;
            }
            g.text_tabular(&wide(text), &g.fonts.body, rect(tx, sr.top, x + w - tx + 40.0, sr.bottom - sr.top), rgb(t.text), Align::Left);
            x += w + PART_GAP;
        }
        g.pop_clip();
    }

    /// The Settings button at the sidebar's foot (`side_settings_rect`): a square of the counts bar's glass with a
    /// gear (its corners rounding as the counts bar's once open); the update dot sits on it (draw_title keeps it on
    /// the logo when no button shows). Folded, it's one of the strip's icons at its foot, with no box.
    fn draw_side_settings(&mut self, g: &Gfx, bar: D2D_RECT_F, open: f32) {
        let t = theme::t();
        let radius = ui::CONTROL_R + (BAR_R - ui::CONTROL_R) * open;
        self.hits.add(Hit::SideSettings, bar);
        if open >= 1.0 {
            let frost = g.frost(bar, FROST_BLUR);
            ui::shadow(g, bar, radius);
            match &frost {
                Some(b) => {
                    g.fill_round_brush_copy(bar, radius, b);
                    g.fill_round(bar, radius, gfx::rgba(t.pane, FROST_TINT));
                }
                None => ui::surface(g, bar, radius, rgb(t.pane), theme::glass_pane()),
            }
        } else if open > 0.0 {
            // Its box fades with the sidebar.
            ui::shadow_faded(g, bar, radius, open);
            g.fill_round(bar, radius, gfx::rgba(t.pane, theme::glass_pane() * open));
        }
        let open_page = self.page_open();
        let mut st = self.state(Hit::SideSettings, true);
        if open_page {
            st.hover = 1.0;
        }
        let fg = ui::frame(g, bar, radius, ui::Kind::Subtle, &st);
        if open >= 1.0 {
            g.copy_blend(|| ui::stroke(g, bar, radius, ui::glass_line(t.divider)));
        } else if open > 0.0 {
            ui::stroke(g, bar, radius, gfx::rgba(t.divider, open));
        }
        let icon = bar;
        g.text(&[0xE713], &g.fonts.icons, icon, fg, Align::Center);
        // A newer version is waiting (Settings > Updates): the accent dot on the gear's corner.
        if self.update == crate::store::UpdateStatus::Available {
            let (cx, cy) = ((icon.left + icon.right) / 2.0, (icon.top + icon.bottom) / 2.0);
            g.fill_round(rect(cx + 4.0, cy - 10.0, 6.0, 6.0), 3.0, rgb(t.accent));
        }
    }

    /// The filter box `fr` at the command row's right end, a floating box of its own as the command bar is: its
    /// edge is the text box's, lit with the hover and the focus (no box inside a bar). The search
    /// glyph at its left, the text or a placeholder, a clear button, the funnel at its right once it has the keys. `k`: how far it's open
    /// (0: shrunk to the magnifier's square), its contents fading and its outline taking the bar's grey with it.
    fn draw_filter_box(&mut self, g: &Gfx, fr: D2D_RECT_F, k: f32) {
        let t = theme::t();
        self.hits.add(Hit::ExplorerFilter, fr);
        // Not while the filter menu's own search box has the keys (two boxes looked active).
        let focused = self.explorer.field == Some(EField::Filter) && !self.filter_menu_open();
        let hover = self.state(Hit::ExplorerFilter, true).hover;
        let lit = self.fades.get(Hit::FilterFocus, focused);
        // Text in it but not the keys: the outline stays lit, so it's plain the list is filtered.
        let has_text = !self.explorer.filter.edit.units().is_empty();
        let active = self.fades.get(Hit::FilterActive, has_text && !focused);
        // At rest it's one of the command row's bars, their surface, shadow and edge (the text boxes' flat
        // grey didn't fit there), with a ghost wash under the pointer; with the keys it lifts as every text box.
        filter_surface(g, fr, hover, lit, active);
        if k > 0.005 {
            g.push_fade(k, 1.0, 0.0, 0.0);
            g.push_clip(fr);
            // The funnel at the right end (type, size, date modified: `filter_menu`), lit while one of those is on.
            // The command row's buttons' size (it was shorter).
            let funnel = rect(fr.right - BAR_PAD - NAV, fr.top + BAR_PAD, NAV, NAV);
            let open_enough = k > 0.5;
            // Only while the box is in use, or its menu is open; the text has its room otherwise.
            let open = matches!(self.menu, Some((super::menus::MenuKind::FilterMenu, _)));
            let in_use = open || self.explorer.field == Some(EField::Filter);
            let funnel_k = self.fades.get(Hit::FilterFunnel, in_use);
            if open_enough && in_use {
                self.hits.add(Hit::ExplorerFilterMenu, funnel);
            }
            let filtering = explorer::filter_terms(&self.explorer.filter.edit.text()).iter().any(|t| matches!(t, explorer::Term::Field(f, _) if f.of_row()));
            let fst = self.state(Hit::ExplorerFilterMenu, true);
            let mut text_r = filter_text_rect(fr);
            text_r.right += NAV * (1.0 - funnel_k);
            let empty = self.explorer.filter.edit.units().is_empty();
            let clear = (!empty).then(|| {
                let cr = ui::TextField::clear_rect(text_r);
                if open_enough {
                    self.hits.add(Hit::ExplorerFilterClear, cr);
                }
                (cr, self.state(Hit::ExplorerFilterClear, true))
            });
            if empty && !focused {
                let n = self.explorer.rows.len();
                let what = if n == 1 { "1 item".to_string() } else { format!("{n} items") };
                // Enter searches under the place showing (`explorer_search`); the longest that fits.
                let room = text_r.right - text_r.left - 12.0;
                let long = self.searchable_root().is_some().then(|| format!("Search {what}, Enter includes subfolders"));
                let ph = long
                    .into_iter()
                    .chain([format!("Search {what}\u{2026}")])
                    .find(|p| g.measure(&wide(p), &g.fonts.body) <= room)
                    .unwrap_or_else(|| format!("Search {what}\u{2026}"));
                filter_hint(g, fr, room, &ph);
            } else {
                let caret = self.explorer.filter.draw_text(g, text_r, t, focused, clear);
                if focused {
                    self.caret_rect = caret;
                }
            }
            if funnel_k > 0.0 {
                g.push_fade(funnel_k, 1.0, 0.0, 0.0);
                // On while one of its filters is, as the toolbar's lit Filter.
                let kind = if filtering { ui::Kind::Toggle(true) } else { ui::Kind::Subtle };
                let ffg = ui::bar_button(g, funnel, kind, &ui::State { pressed: open || fst.pressed, ..fst });
                let fcol = if filtering || fst.hover > 0.0 { ffg } else { rgb(t.label) };
                g.text(&[0xE71C], &g.fonts.body_icons, funnel, fcol, Align::Center);
                g.pop_fade();
            }
            g.pop_clip();
            g.pop_fade();
        }
        // Unfaded: shrunk, the box is that square (it shrinks smoothly into the magnifier).
        filter_glyph(g, fr);
    }

    /// The counts under the list, as VEIL Transient's: a file icon and the files, a folder icon and the folders,
    /// then their size; with several selected, those; with a filter on, how many of the folder's show.
    pub(super) fn explorer_status(&self) -> Vec<(Option<u16>, String)> {
        let e = &self.explorer;
        // Drawn every frame, so counted only when the rows or the selection changed (24 ms with 100,000 files selected).
        let now = CountedFor::of(e);
        let counts = match &*e.counted.borrow() {
            Some((of, counts)) if *of == now => Some(*counts),
            _ => None,
        };
        let counts = counts.unwrap_or_else(|| {
            // (Collapsed groups' rows count.)
            let rows = || e.found().map(|i| &e.rows[i]);
            let picked = || rows().filter(|r| e.is_selected(&r.path));
            let several = e.selected.len() > 1 && picked().nth(1).is_some();
            Counts { several, of: if several { tally(picked()) } else { tally(rows()) } }
        });
        *e.counted.borrow_mut() = Some((now, counts));
        let mut out = Vec::new();
        let (folders, files, bytes) = if counts.several {
            let tally = counts.of;
            out.push((Some(0xE73Au16), format!("{} selected", tally.0 + tally.1)));
            tally
        } else {
            let found = e.found_len();
            if found < e.rows.len() {
                out.push((Some(0xE71Cu16), format!("{found} of {}", e.rows.len())));
            }
            // A search still walking (`search.rs`), or stopped at its cap.
            if let Some(s) = e.search.as_ref().filter(|_| matches!(e.place, Some(Place::Search(..)))) {
                if !s.done {
                    out.push((Some(0xE721u16), format!("Searching {} folders", s.scanned)));
                } else if s.capped {
                    out.push((Some(0xE721u16), format!("First {}", crate::search::CAP)));
                } else if s.source == crate::search::Source::Index {
                    out.push((Some(0xE721u16), "Index".to_string()));
                } else {
                    // Walked because the index isn't built yet: how far it's got.
                    let (ready, all, _) = crate::index::progress();
                    if all > 0 && ready < all {
                        out.push((Some(0xE721u16), format!("Indexing {ready}/{all} drives")));
                    }
                }
            }
            // A field filter still reading the files' details.
            if e.search_fields && e.search_unread > 0 {
                out.push((Some(0xE72Cu16), format!("Reading {}", e.search_unread)));
            }
            counts.of
        };
        if files > 0 || folders == 0 {
            out.push((Some(0xE7C3), files.to_string()));
        }
        if folders > 0 {
            out.push((Some(0xE8B7), folders.to_string()));
        }
        if bytes > 0 {
            out.push((None, format_bytes(bytes)));
        }
        out
    }

    /// The outline of where something dragged in the sidebar would land (`live`); let go of, it fades out where it was,
    /// as the tab strip's does. True while it fades.
    fn drop_slot(&mut self, g: &Gfx, of: SlotOf, live: Option<D2D_RECT_F>, radius: f32) -> bool {
        let slot = &mut self.explorer.side_slot;
        let (r, k) = match live {
            Some(r) => {
                *slot = Some((of, r, None));
                (r, 1.0)
            }
            None => {
                let Some((_, r, since)) = slot.filter(|s| s.0 == of) else { return false };
                let since = since.unwrap_or_else(Instant::now);
                let k = 1.0 - since.elapsed().as_secs_f32() / super::tabstrip::GHOST_SECS;
                if k <= 0.0 || !crate::motion::enabled() {
                    *slot = None;
                    return false;
                }
                *slot = Some((of, r, Some(since)));
                (r, k)
            }
        };
        let accent = theme::t().accent;
        g.fill_round(r, radius, gfx::rgba(accent, 0.10 * k));
        ui::stroke(g, r, radius, gfx::rgba(accent, k));
        true
    }

    /// The icon strip (the sidebar folded): a button per section down its middle, each opening its flyout. `hits`:
    /// clickable (not while it fades out).
    /// Dragged up or down, an icon follows the pointer and the others make room where it would land (the sections'
    /// order, as dragging their headings in the open sidebar).
    fn draw_rail(&mut self, g: &Gfx, r: D2D_RECT_F, hits: bool) -> bool {
        const PITCH: f32 = 36.0;
        let secs: Vec<(explorer::SideSection, u16, Option<u32>)> = self.sidebar_items().iter().filter_map(|it| if let SideTarget::Header(s) = it.target { Some((s, it.glyph, it.tint)) } else { None }).collect();
        let top = r.top + 8.0;
        let drag = self.explorer.section_drag.as_ref().filter(|d| d.active).map(|d| (d.sec, d.y - d.grab));
        let dragged = drag.and_then(|(sec, _)| secs.iter().position(|s| s.0 == sec));
        let mut order: Vec<usize> = (0..secs.len()).collect();
        if let (Some(di), Some((_, y))) = (dragged, drag) {
            order.retain(|&k| k != di);
            let insert = (((y - top) / PITCH).round().max(0.0) as usize).min(order.len());
            order.insert(insert, di);
            if let Some(d) = self.explorer.section_drag.as_mut() {
                d.insert = insert;
            }
        }
        let now = Instant::now();
        let animate = drag.is_some() || now < self.explorer.section_anim_until;
        let mut moving = drag.is_some();
        let mut ys = vec![0.0; secs.len()];
        for (pos, &k) in order.iter().enumerate() {
            let target = pos as f32 * PITCH;
            let e = self.explorer.rail_pos.entry(secs[k].0).or_insert_with(|| crate::motion::Ease::at([target]));
            if Some(k) == dragged {
                let y = drag.map_or(top, |d| d.1).clamp(top, top + (secs.len() - 1) as f32 * PITCH);
                *e = crate::motion::Ease::at([y - top]);
            } else if animate {
                e.set([target], now);
            } else {
                *e = crate::motion::Ease::at([target]);
            }
            moving |= e.moving(now);
            ys[k] = top + e.value(now)[0];
        }
        // Where it would land: an accent outline in its slot.
        let slot = dragged.map(|di| {
            let slot = order.iter().position(|&k| k == di).unwrap_or(0);
            rect(r.left + (RAIL_W - 32.0) / 2.0, top + slot as f32 * PITCH, 32.0, 32.0)
        });
        moving |= self.drop_slot(g, SlotOf::Rail, slot, ui::CONTROL_R);
        for &k in order.iter().filter(|&&k| Some(k) != dragged).chain(dragged.iter()) {
            let (sec, glyph, tint) = secs[k];
            let b = rect(r.left + (RAIL_W - 32.0) / 2.0, ys[k], 32.0, 32.0);
            let id = Hit::RailIcon(sec);
            let on = self.explorer.rail_fly == Some(sec);
            if Some(k) == dragged {
                // Lifted where the pointer holds it.
                ui::drag_card(g, b);
                section_icon(g, glyph, tint, &g.fonts.icons, b, rgb(theme::raised().text));
                continue;
            }
            let st = if hits && drag.is_none() {
                self.hits.add(id, b);
                self.state(id, true)
            } else {
                if hits {
                    self.hits.add(id, b);
                }
                ui::State::IDLE
            };
            let fg = ui::button_frame(g, b, if on { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, &st);
            section_icon(g, glyph, tint, &g.fonts.icons, b, fg);
        }
        moving
    }

    /// The sidebar in `r`: section headings and their places, scrolling; `only` one section (the icon strip's
    /// flyout: its heading a plain title, never folded or dragged).
    /// Draws the sidebar; true while its sections are still easing. `foot`: room at its bottom kept clear when
    /// scrolled to the end (the Settings bar floats there).
    fn draw_sidebar(&mut self, g: &Gfx, r: D2D_RECT_F, only: Option<explorer::SideSection>, foot: f32) -> bool {
        let t = theme::t();
        self.hits.add(Hit::Sidebar, r);
        let hits_from = self.hits.len();
        let mut items = self.sidebar_items();
        // A folder of the trees opening or closing (explorer_tree.rs): a closing one's items, gone from the sidebar, are
        // put back to be covered. `real` is each item's place in `sidebar_items` (None: one of those).
        let fold = self.explorer.side_fold.take().and_then(|f| f.shown().map(|k| (f, k)));
        let turn = self.explorer.side_turn.take().and_then(|t| t.shown().map(|k| (t, k)));
        let mut real: Vec<Option<usize>> = (0..items.len()).map(Some).collect();
        if let Some((f, _)) = fold.as_ref().filter(|(f, _)| f.closing) {
            let mut all = Vec::with_capacity(items.len() + f.ghosts.len());
            real.clear();
            for (i, it) in items.iter().enumerate() {
                all.push(it.clone());
                real.push(Some(i));
                if it.node.as_deref() == Some(&f.key) && !it.expanded {
                    all.extend(f.ghosts.iter().map(|g| super::explorer::SideItem { depth: (g.depth + it.depth).saturating_sub(f.depth), ..g.clone() }));
                    real.resize(all.len(), None);
                }
            }
            items = std::rc::Rc::new(all);
        }
        // The drives' space bars, shown or folding away (the Storage heading's menu).
        let now = Instant::now();
        let want = if self.settings.sidebar_drive_space { 1.0 } else { 0.0 };
        let ds = self.explorer.drive_space.get_or_insert_with(|| crate::motion::Ease::at([want]));
        ds.set([want], now);
        let drive_moving = ds.moving(now);
        let drive_k = ds.value(now)[0].clamp(0.0, 1.0);
        // A section's heading, with the gap over it.
        let head_h = 8.0 + row_h();
        let item_h = |it: &super::explorer::SideItem| {
            if matches!(it.target, SideTarget::Header(_)) {
                head_h
            } else if drive_k > 0.0 && drive_bar(it).is_some() {
                row_h() + DRIVE_BAR_ROOM * drive_k
            } else {
                row_h()
            }
        };
        // How much of each item shows: all of it, but for those in the folder opening or closing, covered from the bottom.
        let mut tall: Vec<f32> = items.iter().map(item_h).collect();
        if let Some((f, k)) = &fold {
            for at in (0..items.len()).filter(|&i| items[i].node.as_deref() == Some(&f.key)) {
                let under = &mut tall[at + 1..=at + super::explorer_tree::side_under(&items, at)];
                let mut left = g.snap(under.iter().sum::<f32>() * k);
                for h in under {
                    let full = *h;
                    *h = full.min(left.max(0.0));
                    left -= full;
                }
            }
        }
        let target = self.explorer.row_drag.as_ref().filter(|d| d.active).and_then(|d| d.target.clone());
        let place = self.explorer.place.clone();

        // The sections as blocks (from a heading to the next), each laid out from its eased top. A section
        // dragged by its heading leaves the flow: the others close up around a slot its height, where it would
        // land, and its heading follows the pointer.
        let mut blocks: Vec<(explorer::SideSection, usize, usize, f32)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            if let SideTarget::Header(sec) = it.target {
                blocks.push((sec, i, i, 0.0));
            }
            if let Some(b) = blocks.last_mut() {
                b.2 = i + 1;
                b.3 += tall[i];
            }
        }
        if let Some(sec) = only {
            blocks.retain(|b| b.0 == sec);
        }
        // A folded section is its heading alone; folding or opening, its height eases and its rows are cut off
        // at its bottom.
        let mut opens: Vec<f32> = vec![1.0; blocks.len()];
        let mut folding = false;
        for (k, b) in blocks.iter_mut().enumerate() {
            let want = if only.is_none() && self.settings.sidebar_closed.contains(&b.0) { 0.0 } else { 1.0 };
            let e = self.explorer.section_open.entry(b.0).or_insert_with(|| crate::motion::Ease::at([want]));
            e.set([want], now);
            folding |= e.moving(now);
            opens[k] = e.value(now)[0].clamp(0.0, 1.0);
            b.3 = head_h + (b.3 - head_h) * opens[k];
        }
        let content_h = blocks.iter().map(|b| b.3).sum::<f32>() + 16.0 + foot;
        self.explorer.side_max = (content_h - (r.bottom - r.top)).max(0.0);
        // Eased like the list's (it jumped a whole step a notch).
        let (side_scroll, scrolling) = self.explorer.side_scroll_now();
        let side_scroll = side_scroll.clamp(0.0, self.explorer.side_max);
        if !scrolling {
            self.explorer.side_scroll = side_scroll; // a section folded shut: no scrolling past the end
        }
        // Each heading keeps 8 above it (the gap between sections). The first heading's box sits 6 under the
        // sidebar's top (the card's, or the title bar's row in an explorer window), as it does off its left edge
        // (it started 14 down, too low; Looker View first, then the explorer windows too).
        let lead = if only.is_none() { -2.0 } else { 6.0 };
        let origin = r.top + lead - side_scroll;
        let drag = self.explorer.section_drag.as_ref().filter(|d| d.active).map(|d| (d.sec, d.y - d.grab));
        let dragged = drag.and_then(|(sec, _)| blocks.iter().position(|b| b.0 == sec));
        let mut slot = None;
        let mut tops: Vec<f32> = vec![0.0; blocks.len()];
        if let (Some(di), Some((_, head_y))) = (dragged, drag) {
            let others: Vec<usize> = (0..blocks.len()).filter(|&k| k != di).collect();
            // Its heading's middle, against the others' middles as they'd sit without it.
            let mid = head_y + 8.0 + row_h() / 2.0 - origin;
            let mut y = 0.0;
            let mut insert = 0;
            for &k in &others {
                if y + blocks[k].3 / 2.0 < mid {
                    insert += 1;
                }
                y += blocks[k].3;
            }
            if let Some(d) = self.explorer.section_drag.as_mut() {
                d.insert = insert;
            }
            let mut y = 0.0;
            for (n, &k) in others.iter().enumerate() {
                if n == insert {
                    slot = Some(y);
                    y += blocks[di].3;
                }
                tops[k] = y;
                y += blocks[k].3;
            }
            if slot.is_none() {
                slot = Some(y);
            }
        } else {
            let mut y = 0.0;
            for (k, b) in blocks.iter().enumerate() {
                tops[k] = y;
                y += b.3;
            }
        }
        let animate = drag.is_some() || now < self.explorer.section_anim_until;
        let mut moving = drag.is_some() || folding || scrolling || drive_moving || fold.is_some() || turn.is_some();
        let mut ys: Vec<Option<f32>> = vec![None; items.len()];
        let mut bottoms: Vec<f32> = vec![f32::MAX; items.len()];
        // Where a dragged bookmark or collection would land: its slot's top and height.
        let mut row_slots: Vec<(f32, f32)> = Vec::new();
        for (k, b) in blocks.iter().enumerate() {
            if Some(k) == dragged {
                if let Some((_, head_y)) = drag {
                    self.explorer.section_pos.insert(b.0, crate::motion::Ease::at([head_y - origin]));
                }
                continue;
            }
            let e = self.explorer.section_pos.entry(b.0).or_insert_with(|| crate::motion::Ease::at([tops[k]]));
            if animate {
                e.set([tops[k]], now);
            } else {
                *e = crate::motion::Ease::at([tops[k]]);
            }
            moving |= e.moving(now);
            let top = origin + e.value(now)[0];
            let bottom = top + b.3;
            // Its entries (a top-level row and its open tree beneath it), each at its eased place in the section;
            // a bookmark or collection being dragged follows the pointer and the others make room,
            // as the sections do.
            let mut groups: Vec<(usize, usize, f32, String)> = Vec::new(); // first item, end, height, key
            let mut head_h = 0.0;
            for i in b.1..b.2 {
                let it = &items[i];
                if it.depth == 1 && matches!(it.target, SideTarget::Place(_)) {
                    groups.push((i, i + 1, tall[i], format!("{:?}|{}", b.0, it.node.clone().unwrap_or_else(|| it.label.clone()))));
                } else if let Some(gr) = groups.last_mut().filter(|_| it.depth > 1) {
                    gr.1 = i + 1;
                    gr.2 += tall[i];
                } else {
                    ys[i] = Some(top + head_h);
                    bottoms[i] = bottom;
                    head_h += tall[i];
                }
            }
            let row_drag = self.explorer.side_row_drag.as_ref().filter(|d| d.active && d.sec == b.0).map(|d| (d.from, d.y - d.grab));
            let mut offs: Vec<f32> = vec![0.0; groups.len()];
            let mut row_slot = None;
            match row_drag.filter(|&(from, _)| from < groups.len()) {
                Some((from, row_y)) => {
                    let others: Vec<usize> = (0..groups.len()).filter(|&k| k != from).collect();
                    let mid = row_y + groups[from].2 / 2.0 - (top + head_h);
                    let mut y = 0.0;
                    let mut insert = 0;
                    for &k in &others {
                        if y + groups[k].2 / 2.0 < mid {
                            insert += 1;
                        }
                        y += groups[k].2;
                    }
                    if let Some(d) = self.explorer.side_row_drag.as_mut() {
                        d.insert = insert;
                    }
                    let mut y = 0.0;
                    for (n, &k) in others.iter().enumerate() {
                        if n == insert {
                            row_slot = Some(y);
                            y += groups[from].2;
                        }
                        offs[k] = y;
                        y += groups[k].2;
                    }
                    if row_slot.is_none() {
                        row_slot = Some(y);
                    }
                    offs[from] = row_y - (top + head_h);
                }
                None => {
                    let mut y = 0.0;
                    for (k, gr) in groups.iter().enumerate() {
                        offs[k] = y;
                        y += gr.2;
                    }
                }
            }
            let row_animate = row_drag.is_some() || now < self.explorer.row_anim_until;
            for (k, gr) in groups.iter().enumerate() {
                let dragged_row = row_drag.is_some_and(|(from, _)| from == k);
                let e = self.explorer.row_pos.entry(gr.3.clone()).or_insert_with(|| crate::motion::Ease::at([offs[k]]));
                if dragged_row || !row_animate {
                    *e = crate::motion::Ease::at([offs[k]]);
                } else {
                    e.set([offs[k]], now);
                }
                moving |= e.moving(now) || dragged_row;
                let mut y = top + head_h + e.value(now)[0];
                for i in gr.0..gr.1 {
                    ys[i] = Some(y);
                    // The dragged row isn't cut off by its section's bottom while it's held.
                    bottoms[i] = if dragged_row { f32::MAX } else { bottom };
                    if tall[i] < item_h(&items[i]) {
                        bottoms[i] = bottoms[i].min(y + tall[i]);
                    }
                    y += tall[i];
                }
            }
            if let (Some(sy), Some((from, _))) = (row_slot, row_drag) {
                row_slots.push((top + head_h + sy, groups[from].2));
            }
        }

        let hover_tint = ui::hover_tint();
        g.push_clip(r);
        let slot = dragged.zip(slot).map(|(di, sy)| rect(r.left + BAR_MARGIN, origin + sy + 6.0, r.right - r.left - 2.0 * BAR_MARGIN, blocks[di].3 - 8.0));
        moving |= self.drop_slot(g, SlotOf::Section, slot, ui::CONTROL_R);
        let slot = row_slots.first().map(|&(sy, sh)| rect(r.left + BAR_MARGIN, sy, r.right - r.left - 2.0 * BAR_MARGIN, sh));
        moving |= self.drop_slot(g, SlotOf::Row, slot, ui::R_SMALL);
        // Alternating row colours, counted from each section's heading.
        let mut nth = 0;
        for (i, it) in items.iter().enumerate() {
            nth = if matches!(it.target, SideTarget::Header(_)) { 0 } else { nth + 1 };
            let striped = nth > 0 && nth % 2 == 0 && self.settings.sidebar_stripes;
            let Some(y) = ys[i] else { continue };
            // A row of a section folding away: gone past its bottom, cut off where it crosses it.
            let header = matches!(it.target, SideTarget::Header(_));
            if !header && y >= bottoms[i] {
                continue;
            }
            let cut = !header && y + item_h(it) > bottoms[i];
            if cut {
                g.push_clip(rect(r.left, y, r.right - r.left, bottoms[i] - y));
            }
            match &it.target {
                SideTarget::Header(sec) => {
                    // A button, as VEIL Transient's headings are: hover tinted and outlined, pressed solid accent; the
                    // label semibold; a chevron at the right while hovered, and while folded.
                    let hr = rect(r.left + 10.0, y + 8.0, r.right - r.left - 20.0, row_h());
                    let box_ = rect(r.left + BAR_MARGIN, y + 8.0, r.right - r.left - 2.0 * BAR_MARGIN, row_h());
                    if only.is_some() {
                        // The flyout's title.
                        section_icon(g, it.glyph, it.tint, &g.fonts.small_icons, rect(hr.left, hr.top, 16.0, row_h()), rgb(t.label));
                        g.text(&wide(&it.label), &g.fonts.overline, rect(hr.left + 24.0, hr.top, hr.right - hr.left - 48.0, row_h()), rgb(t.label), Align::Left);
                        if cut {
                            g.pop_clip();
                        }
                        continue;
                    }
                    self.hits.add(Hit::SideHeader(*sec), box_);
                    let hid = Hit::SideHeader(*sec);
                    let hovered = self.hover == Some(hid) && drag.is_none() && target.is_none();
                    let hover = self.fades.hover(hid, hovered);
                    let pressed = hovered && self.pressed == Some(hid);
                    if hover > 0.0 {
                        ui::surface_over(g, box_, ui::R_SMALL, t.pane, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..hover_tint }, theme::glass_pane());
                    }
                    if pressed {
                        g.fill_round(box_, ui::R_SMALL, ui::pressed_fill());
                    }
                    let (c, chev) = if hovered { (t.text, t.label) } else { (t.label, t.placeholder) };
                    // The section's icon a size up from the text's (12 read small beside the
                    // rows' 16 DIP icons).
                    section_icon(g, it.glyph, it.tint, &g.fonts.body_icons, rect(hr.left, hr.top, 16.0, row_h()), rgb(c));
                    g.text(&wide(&it.label), &g.fonts.overline, rect(hr.left + 24.0, hr.top, hr.right - hr.left - 48.0, row_h()), rgb(c), Align::Left);
                    let closed = self.settings.sidebar_closed.contains(sec);
                    let open = blocks.iter().position(|b| b.0 == *sec).map_or(1.0, |k| opens[k]);
                    let a = hover.max(1.0 - open);
                    if a > 0.0 {
                        let glyph = if closed { 0xE76C } else { 0xE70D };
                        g.text(&[glyph], &g.fonts.small_icons, rect(box_.right - 24.0, hr.top, 16.0, row_h()), gfx::rgba(chev, a), Align::Center);
                    }
                }
                SideTarget::Hint => {
                    g.text(&wide(&it.label), &g.fonts.body, rect(r.left + 20.0, y, r.right - r.left - 28.0, row_h()), rgb(t.placeholder), Align::Left);
                }
                SideTarget::Place(p) => {
                    let bar_root = if drive_k > 0.0 { drive_bar(it) } else { None };
                    let row = rect(r.left + BAR_MARGIN, y, r.right - r.left - 2.0 * BAR_MARGIN, item_h(it));
                    // The icon and chevron are centred in the row; a drive's name and space bar are centred in it
                    // together (they sat low): the name's capitals, `DRIVE_BAR_GAP`, the bar.
                    let mid = y + (row.bottom - row.top) / 2.0;
                    let icon_line = mid - row_h() / 2.0;
                    // As the bars fold away the name eases down to the row's middle, the bar under it fading.
                    let line = if bar_root.is_some() { mid - drive_k * (DRIVE_BAR_GAP + DRIVE_BAR_H) / 2.0 - row_h() / 2.0 } else { y };
                    let bar_top = line + row_h() / 2.0 + DRIVE_CAP_H / 2.0 + DRIVE_BAR_GAP;
                    // (A closing folder's rows take no hover or press.)
                    let real = real[i];
                    if let Some(i) = real.filter(|_| row.bottom > r.top && row.top < r.bottom) {
                        self.hits.add(Hit::SideRow(i), row);
                    }
                    let current = place.as_ref().is_some_and(|c| c.same(p)) && it.depth >= 1;
                    if let Some(i) = real {
                        self.a11y_mark(Hit::SideRow(i), super::a11y::Mark::Selected(current));
                    }
                    let is_target = false;
                    let on_arrow = real.is_some_and(|i| self.hover == Some(Hit::SideChevron(i))) && target.is_none() && drag.is_none();
                    let hover = real.map_or(0.0, |i| self.fades.hover(Hit::SideRow(i), on_arrow || (self.hover == Some(Hit::SideRow(i)) && target.is_none() && drag.is_none())));
                    let base = if striped { theme::pane_stripe() } else { t.pane };
                    if striped {
                        ui::surface(g, row, ui::R_SMALL, rgb(base), theme::glass_pane());
                    }
                    if current || is_target {
                        ui::surface(g, row, ui::R_SMALL, ui::selected_fill(1.0, hover), theme::glass_pane());
                        if is_target {
                            ui::stroke(g, row, ui::R_SMALL, rgb(t.accent));
                        }
                    } else if hover > 0.0 {
                        ui::surface_over(g, row, ui::R_SMALL, base, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: hover, ..hover_tint }, theme::glass_pane());
                    }
                    let x = row.left + 2.0 + (it.depth.saturating_sub(1)) as f32 * INDENT;
                    if let Some(node) = &it.node {
                        // (Half a DIP down, as the list's.)
                        let cr = rect(x, icon_line + 0.5, 16.0, row_h());
                        if let Some(i) = real {
                            // Everything left of it too, out to the row's edge, as in the list.
                            self.hits.add(Hit::SideChevron(i), D2D_RECT_F { right: cr.right + 1.0, ..row });
                        }
                        let colour = rgb(if on_arrow { t.text } else { t.placeholder });
                        match turn.as_ref().filter(|(t, _)| t.key == *node) {
                            Some((_, k)) => {
                                let (cx, cy) = ((cr.left + cr.right) / 2.0, (cr.top + cr.bottom) / 2.0);
                                g.turned(90.0 * k, cx, cy, || g.text(&[0xE76C], &g.fonts.small_icons, cr, colour, Align::Center));
                            }
                            None => g.text(&[if it.expanded { 0xE70D } else { 0xE76C }], &g.fonts.small_icons, cr, colour, Align::Center),
                        }
                    }
                    let ix = x + 8.0 + ARROW_GAP;
                    // Windows' icons for places, drives, bookmarks and history (by path: Downloads' arrow, a
                    // drive's own), the one folder icon for the folders opened under them, as VEIL Transient's tree.
                    // A cloud folder (Places' "c" rows): its app's logo, from its shell entry.
                    let cloud = match p {
                        Place::Folder(f) if it.depth == 1 && it.node.as_ref().is_some_and(|k| k.starts_with("c:")) => {
                            self.explorer.cloud.iter().find(|c| explorer::same_path(&c.path, f)).map(|c| shell_icons::Kind::Shell(c.shell.clone()))
                        }
                        _ => None,
                    };
                    let shell = if it.depth > 1 { Some(shell_icons::Kind::Folder) } else { cloud.or_else(|| place_icon(p)) };
                    let drew = shell.is_some_and(|k| shell_icon(g, &k, rect(ix, icon_line, 16.0, row_h()), 1.0, None));
                    if drew {
                        // Drawn.
                    } else if it.glyph == 0xEA3B {
                        // A colour collection: its swatch as a dot.
                        let c = it.tint.unwrap_or(t.icon);
                        g.fill_round(rect(ix + 3.0, icon_line + (row_h() - 10.0) / 2.0, 10.0, 10.0), 5.0, rgb(c));
                    } else {
                        let glyph = if it.glyph == 0xE8B7 { 0xE8D5 } else { it.glyph };
                        g.text(&[glyph], &g.fonts.body_icons, rect(ix, icon_line, 16.0, row_h()), rgb(it.tint.unwrap_or(t.icon)), Align::Center);
                    }
                    g.text(&wide(&it.label), &g.fonts.body, rect(ix + 24.0, line, (row.right - ix - 28.0).max(0.0), row_h()), rgb(t.text), Align::Left);
                    if let Some(root) = bar_root {
                        draw_drive_bar(g, rect(ix + 24.0, bar_top, (row.right - ix - 34.0).max(0.0), DRIVE_BAR_H), crate::drivespace::get(&root, self.hwnd), drive_k * drive_k);
                    }
                }
            }
            if cut {
                g.pop_clip();
            }
        }
        // They go on until they've settled.
        self.explorer.side_fold = fold.map(|(f, _)| f);
        self.explorer.side_turn = turn.map(|(t, _)| t);
        // The dragged heading, lifted over the rest where the pointer holds it.
        if let (Some(di), Some((_, head_y))) = (dragged, drag) {
            let raised = theme::raised();
            let it = &items[blocks[di].1];
            let hr = rect(r.left + BAR_MARGIN, head_y + 8.0, r.right - r.left - 2.0 * BAR_MARGIN, row_h());
            // The other drags' card, its icon and name as the heading's own, so it lifts without a jump.
            ui::drag_card(g, hr);
            section_icon(g, it.glyph, it.tint, &g.fonts.body_icons, rect(hr.left + 2.0, hr.top, 16.0, row_h()), rgb(raised.text));
            g.text(&wide(&it.label), &g.fonts.overline, rect(hr.left + 26.0, hr.top, hr.right - hr.left - 30.0, row_h()), rgb(raised.text), Align::Left);
        }
        // Shading where rows run on past the top or the bottom, fading in over the first steps of a
        // scroll; the same height at both ends (the bottom's ran up past the Settings bar's room too).
        {
            // The rows fade into the sidebar's own fill there (black over the dark themes' near-black didn't show).
            let dark = |a: f32| gfx::rgba(t.pane, a * 0.92);
            let above = (side_scroll / 24.0).clamp(0.0, 1.0);
            let below = ((self.explorer.side_max - side_scroll) / 24.0).clamp(0.0, 1.0);
            const SHADE_H: f32 = 36.0;
            if above > 0.0 {
                g.fill_vgradient(rect(r.left, r.top, r.right - r.left, SHADE_H), &[(0.0, dark(above)), (1.0, dark(0.0))]);
            }
            if below > 0.0 {
                g.fill_vgradient(rect(r.left, r.bottom - SHADE_H, r.right - r.left, SHADE_H), &[(0.0, dark(0.0)), (1.0, dark(below))]);
            }
        }
        g.pop_clip();
        // Rows scrolled out of view take no presses (those above it, under the title bar's row,
        // took the window's drag there).
        self.hits.clip_since(hits_from, r);
        moving
    }

    /// The cover for a file Looker can't open: Windows' own thumbnail of it when there is one (a video's frame,
    /// a document's first page), else its icon as the explorer and strip show it (a program's own, else its
    /// type's), the file glyph only when Windows has none, with its name under it, centred between
    /// the cards.
    pub(super) fn draw_placeholder(&mut self, g: &Gfx) {
        let Some((path, name, stamp, cloud, folder)) = self.placeholder.as_ref().map(|p| (p.path.clone(), p.name.clone(), p.stamp, p.cloud, p.folder)) else { return };
        if folder {
            return self.draw_folder_details(g, &name);
        }
        let a = self.image_area();
        let name = wide(&name);
        let w = (a.right - a.left - 32.0).clamp(1.0, 520.0);
        let name_h = g.measure_height(&name, &g.fonts.subtitle_wrap, w);
        let cx = (a.left + a.right) / 2.0;
        // The preview box: up to 640 x 400, leaving room for the name.
        let (bw, bh) = ((a.right - a.left - 64.0).clamp(1.0, 640.0), (a.bottom - a.top - name_h - 84.0).clamp(1.0, 400.0));
        let px = ((bw.max(bh) * self.scale() / 64.0).ceil() as u32 * 64).clamp(128, 1024);
        self.thumbs.want(&path, stamp, px, cloud, true);
        let thumb = self.thumbs.get(&path, stamp);
        let icon_h = if thumb.is_some() { bh } else { 120.0 };
        let top = ((a.top + a.bottom) - (icon_h + 20.0 + name_h)) / 2.0;
        match thumb {
            Some(t) => t.draw_fit(g, rect(cx - bw / 2.0, top, bw, bh)),
            None => {
                // Windows' icon at 112 DIPs (the jumbo list's), in the glyph's place.
                const ICON: f32 = 112.0;
                let shown = shell_icon_at(g, &file_icon_of(&path, cloud), rect(g.snap(cx - ICON / 2.0), g.snap(top + (icon_h - ICON) / 2.0), ICON, ICON), ICON, 1.0, None);
                if !shown {
                    g.text(&[0xE7C3], &g.fonts.hero_icons, rect(cx - 80.0, top, 160.0, icon_h), rgb(theme::t().icon), Align::Center);
                }
            }
        }
        g.text(&name, &g.fonts.subtitle_wrap, rect(cx - w / 2.0, top + icon_h + 20.0, w, name_h + 4.0), rgb(theme::t().text), Align::Center);
    }

    /// The folder picked in the list: its icon and name at the Inspector's top left, and its details under them as the Info
    /// panel has them, each its name with the value below (centred, they moved with every folder). The
    /// same rows at the same places for every folder, in one column that scrolls where the Inspector is too low for it
    /// (they went into more columns as it got lower).
    fn draw_folder_details(&mut self, g: &Gfx, name: &str) {
        const PAD: f32 = 12.0;
        const TOP: f32 = 8.0;
        const ICON: f32 = 32.0;
        const HEAD: f32 = ICON + 14.0;
        const ROW: f32 = 44.0;
        let t = theme::t();
        let a = self.image_area();
        let (x, w, view_h) = (g.snap(a.left + PAD), a.right - a.left - 2.0 * PAD, a.bottom - a.top);
        if w < 60.0 || view_h < ICON {
            return;
        }
        let rows = self.folder_card_rows();
        let content_h = TOP + HEAD + rows.len() as f32 * ROW;
        let Some(p) = self.placeholder.as_mut() else { return };
        p.max_scroll = (content_h - view_h).max(0.0);
        if let Some(gl) = p.glide.as_mut() {
            gl.to = gl.to.min(p.max_scroll);
        }
        let moving = crate::motion::glide_step(&mut p.glide, &mut p.scroll);
        p.scroll = p.scroll.clamp(0.0, p.max_scroll);
        let (scroll, max_scroll) = (p.scroll, p.max_scroll);
        if moving {
            self.invalidate();
        }
        g.push_clip(a);
        let y = g.snap(a.top + TOP - scroll);
        let ir = rect(x, y, ICON, ICON);
        if !shell_icon_at(g, &shell_icons::Kind::Folder, ir, ICON, 1.0, None) {
            g.text(&[0xE8D5], &g.fonts.large_icons, ir, rgb(FOLDER_TINT), Align::Center);
        }
        let nw = w - ICON - 10.0;
        ui::label(g, name, &g.fonts.title, rect(x + ICON + 10.0, y, nw, ICON), rgb(t.text), Align::Left);
        for (i, (label, value)) in rows.iter().enumerate() {
            let cy = y + HEAD + i as f32 * ROW;
            if cy + ROW < a.top || cy > a.bottom {
                continue;
            }
            g.text(&wide(label), &g.fonts.caption, rect(x, cy, w, 16.0), rgb(t.label), Align::Left);
            g.text(&wide(&middle_fit(g, value, w)), &g.fonts.body, rect(x, cy + 16.0, w, 18.0), rgb(t.text), Align::Left);
            // The Info panel's faint line between two of them.
            if i + 1 < rows.len() {
                g.hline(x, g.snap(cy + ROW - 5.0), w, gfx::rgba(t.divider, 0.6));
            }
        }
        g.pop_clip();
        // The thumb while the pointer is over them, or while they scroll, as the Info panel's.
        if max_scroll > 0.0 && (moving || self.hover == Some(Hit::Viewport)) {
            let track = view_h - 8.0;
            let thumb_h = (view_h * view_h / content_h).max(28.0).min(track);
            let ty = a.top + 4.0 + (track - thumb_h) * scroll / max_scroll;
            ui::scroll_thumb(g, rect(a.right - 2.0 - ui::SCROLL_W, ty, ui::SCROLL_W, thumb_h), 0.0);
        }
    }

    /// VEIL Transient's crumb popup (explorer.rs has what it does): the path box with Up and close, the folder's
    /// entries, and a footer of keys.
    pub(super) fn draw_crumb_popup(&mut self, g: &Gfx) -> bool {
        // Closed, it fades and shrinks away as the menus do (it vanished at once), drawn as it was
        // with no hits; a popup opening meanwhile ends it.
        let mut moving = false;
        if let Some((pp, at)) = self.explorer.popup_closing.take() {
            let k = 1.0 - crate::motion::popup(at);
            if k > 0.0 && self.explorer.path_edit.is_none() {
                self.explorer.path_edit = Some(pp);
                let n = self.hits.len();
                self.draw_crumb_popup_at(g, Some(k));
                self.hits.truncate(n);
                if let Some(pp) = self.explorer.path_edit.take() {
                    self.explorer.popup_closing = Some((pp, at));
                }
                moving = true;
            }
        }
        moving | self.draw_crumb_popup_at(g, None)
    }

    /// The popup's top: the path box (a folder glyph, the text, a clear button), Up, close.
    fn draw_popup_head(&mut self, g: &Gfx, panel: D2D_RECT_F, empty: bool, can_up: bool) {
        let raised = theme::raised();
        let (x, y) = (panel.left, panel.top);
        let close = rect(panel.right - 8.0 - 28.0, y + 8.0 + (PATH_BOX_H - 28.0) / 2.0, 28.0, 28.0);
        let up = rect(close.left - 2.0 - 28.0, close.top, 28.0, 28.0);
        let fr = rect(x + 8.0, y + 8.0, up.left - 8.0 - (x + 8.0), PATH_BOX_H);
        self.hits.add(Hit::ExplorerPath, fr);
        let focused = self.explorer.field == Some(EField::Path);
        if let Some(pp) = self.explorer.path_edit.as_mut() {
            // Its shadow stays on the panel.
            g.push_clip(panel);
            pp.field.draw_box(g, fr, ui::CONTROL_R, raised, focused, 0.0);
            g.pop_clip();
        }
        // As far in from the box's side as it is from its top and bottom ("far to the left"); the rows'
        // icons and names line up under it and the path.
        g.text(&[0xE8B7], &g.fonts.body_icons, rect(fr.left + 8.5, fr.top, 20.0, PATH_BOX_H), rgb(raised.placeholder), Align::Center);
        let text_r = path_text_rect(fr);
        let clear = (!empty).then(|| {
            let cr = ui::TextField::clear_rect(text_r);
            self.hits.add(Hit::PathClear, cr);
            (cr, self.state(Hit::PathClear, true))
        });
        for (id, r, glyph, enabled) in [(Hit::CrumbPopupUp, up, 0xE74Au16, can_up), (Hit::CrumbPopupClose, close, 0xE711, true)] {
            self.hits.add(id, r);
            let st = self.state(id, enabled);
            let fg = ui::button_frame(g, r, ui::Kind::Subtle, &st);
            g.text(&[glyph], &g.fonts.body_icons, r, fg, Align::Center);
        }
        if let Some(pp) = self.explorer.path_edit.as_mut() {
            let caret = pp.field.draw_text(g, text_r, raised, focused, clear);
            if focused {
                self.caret_rect = caret;
            }
        }
    }

    /// The popup at `fade` (None: opening, from when it opened).
    fn draw_crumb_popup_at(&mut self, g: &Gfx, fade: Option<f32>) -> bool {
        let Some(pp) = &mut self.explorer.path_edit else { return false };
        // The breadcrumbs' own text box (`draw_crumbs`) has just the list, once there's something typed for it.
        if !pp.lists() {
            pp.list_at = None;
            return false;
        }
        let inline = pp.inline;
        let since = if inline { *pp.list_at.get_or_insert_with(std::time::Instant::now) } else { pp.opened };
        let e = fade.unwrap_or_else(|| crate::motion::popup(since));
        let Some(pp) = &self.explorer.path_edit else { return false };
        let raised = theme::raised();
        let (ww, wh) = self.size_dip();
        let n = pp.shown.len();
        let anchor = pp.anchor;
        let empty = pp.field.edit.units().is_empty();
        let can_up = pp.listed.is_some();
        // Under the breadcrumbs' own box it's as wide as they are, without a path box of its own.
        let w = if inline { anchor.right - anchor.left } else { 560.0f32.min(ww - 16.0) };
        // Room round the path box, and in it (28 tall, its text hugged the sides).
        // The rows' area runs from the popup's top, or its path box, to the line over the keys.
        let head = if inline { 0.0 } else { PATH_BOX_H + 10.0 };
        let foot = 34.0;
        // Never over the box it's for: fewer rows in a low window.
        let default = popup_view(POPUP_ROWS);
        let under = wh - 8.0 - anchor.bottom - 4.0 - head - foot;
        let fit = if inline { under } else { under.max(default) }.max(popup_view(1));
        let all = popup_view(n.max(1));
        // As tall as its bottom edge was last dragged to.
        let limit = if self.settings.popup_height > 0.0 { self.settings.popup_height } else { default };
        let mut list_h = all.min(limit).min(fit);
        let mut growing = false;
        if let Some((at, from)) = pp.grow {
            let k = crate::motion::popup(at);
            growing = k < 1.0;
            list_h = from + (list_h - from) * k;
        }
        let list_h = g.snap(list_h);
        let h = head + list_h + foot;
        let x = g.snap((anchor.left - if inline { 0.0 } else { 6.0 }).clamp(8.0, (ww - w - 8.0).max(8.0)));
        let y = g.snap((anchor.bottom + 4.0).min(wh - h - 8.0).max(8.0));
        let panel = rect(x, y, w, h);
        self.hits.add(Hit::CrumbPopup, panel);
        g.push_drop(e);
        ui::shadow(g, panel, ui::R_SURFACE);
        g.fill_round(panel, ui::R_SURFACE, rgb(raised.popup));
        ui::stroke(g, panel, ui::R_SURFACE, rgb(raised.divider));

        if !inline {
            self.draw_popup_head(g, panel, empty, can_up);
        }

        // The entries.
        let list = rect(x + 6.0, y + head, w - 12.0, list_h);
        let top = list.top + POPUP_PAD;
        let pp = self.explorer.path_edit.as_mut().unwrap();
        pp.max_scroll = (all - list_h).max(0.0);
        pp.list = list;
        pp.fit = fit;
        if !growing {
            pp.grow = None;
        }
        let resizing = pp.edge_drag.is_some();
        // The wheel glides as every list's does (it jumped here).
        let gliding = crate::motion::glide_step(&mut pp.glide, &mut pp.scroll);
        pp.scroll = pp.scroll.min(pp.max_scroll);
        let (scroll, cursor) = (pp.scroll, pp.cursor);
        let (thumb, held) = (pp.thumb(), pp.thumb_drag.is_some());
        // With a scrollbar the rows stop short of it.
        let row_w = list.right - list.left - if thumb.is_some() { POPUP_GUTTER } else { 0.0 };
        let none = pp.shown.is_empty();
        // Only the rows in sight.
        let first = ((scroll - POPUP_PAD) / popup_row()).floor().max(0.0) as usize;
        let items: Vec<(usize, PathBuf, bool, Option<shell_icons::Kind>)> = pp
            .shown
            .iter()
            .enumerate()
            .skip(first)
            .take((list_h / popup_row()).ceil() as usize + 1)
            .map(|(k, &i)| (k, pp.entries[i].0.clone(), pp.entries[i].1, pp.icons.get(i).cloned().flatten()))
            .collect();
        let pending = pp.pending;
        let max_scroll = pp.max_scroll;
        g.push_clip(D2D_RECT_F { top: list.top + g.px(), ..list });
        // Rows scrolled past an end fade out there, as a menu's.
        let shaded = max_scroll > 0.0;
        if shaded {
            let shade = |past: f32| (past / 24.0).clamp(0.0, 1.0) * ui::MENU_SHADE;
            g.push_vfade_layer(list, shade(scroll), shade(max_scroll - scroll));
        }
        if none {
            let msg = if pending { "\u{2026}" } else { "Nothing here" };
            g.text(&wide(msg), &g.fonts.body, rect(list.left + 12.0, top, list.right - list.left - 24.0, popup_row()), rgb(raised.placeholder), Align::Left);
        }
        for (k, path, is_dir, icon) in items {
            let row = rect(list.left, top + k as f32 * popup_row() - scroll, row_w, popup_row());
            self.hits.add(Hit::CrumbPopupRow(k), D2D_RECT_F { top: row.top.max(list.top), bottom: row.bottom.min(list.bottom), ..row });
            let hover = self.fades.hover(Hit::CrumbPopupRow(k), self.hover == Some(Hit::CrumbPopupRow(k)));
            // As a menu's rows: the ghost wash under the pointer or the keys.
            let lit = if cursor == Some(k) { 1.0 } else { hover };
            if lit > 0.0 {
                g.fill_round(row, ui::R_SMALL, ui::ghost_fill(raised, lit));
            }
            let ir = rect(row.left + 11.0, row.top, 18.0, popup_row());
            // Each row's icon as the list shows it (files all had the one placeholder glyph).
            let shell = if path.parent().is_none() {
                Some(shell_icons::Kind::Path(path.clone()))
            } else if icon.is_some() {
                icon
            } else if is_dir {
                Some(shell_icons::Kind::Folder)
            } else {
                None
            };
            if !shell.is_some_and(|k| shell_icon(g, &k, ir, 1.0, None)) {
                let (glyph, tint) = if path.parent().is_none() {
                    (0xEDA2u16, raised.icon)
                } else if is_dir {
                    (0xE8D5, FOLDER_TINT)
                } else {
                    (0xE91B, raised.icon)
                };
                g.text(&[glyph], &g.fonts.body_icons, ir, rgb(tint), Align::Center);
            }
            g.text(&wide(&explorer::folder_name(&path)), &g.fonts.body, rect(row.left + 37.0, row.top, row.right - row.left - 43.0, popup_row()), rgb(raised.text), Align::Left);
        }
        if shaded {
            g.pop_layer();
        }
        g.pop_clip();
        if let Some((track, top, h)) = thumb {
            self.hits.add(Hit::CrumbPopupThumb, D2D_RECT_F { right: panel.right, ..track });
            let lit = self.fades.hover(Hit::CrumbPopupThumb, held || self.hover == Some(Hit::CrumbPopupThumb));
            ui::scroll_thumb(g, rect(track.right - ui::SCROLL_W, top, ui::SCROLL_W, h), lit);
        }

        // The keys, as chips.
        let fy = panel.bottom - 30.0;
        g.hline(panel.left, g.snap(fy - 4.0), w, rgb(raised.divider));
        let mut cx = x + 10.0;
        for (keys, what) in [(&["Up", "Down"][..], "to move"), (&["Enter"][..], "to go"), (&["Tab"][..], "to step in"), (&["Esc"][..], "to close")] {
            let need = keys.iter().map(|k| g.measure(&wide(k), &g.fonts.caption) + 15.0).sum::<f32>() + g.measure(&wide(what), &g.fonts.caption) + 5.0;
            if cx + need > panel.right - 6.0 {
                break;
            }
            for k in keys {
                let kw = g.measure(&wide(k), &g.fonts.caption) + 12.0;
                let kr = rect(cx, fy + 3.0, kw, 20.0);
                g.fill_round(kr, ui::R_SMALL, rgb(raised.button));
                g.text(&wide(k), &g.fonts.caption, kr, rgb(raised.label), Align::Center);
                cx += kw + 3.0;
            }
            let tw = g.measure(&wide(what), &g.fonts.caption);
            g.text(&wide(what), &g.fonts.caption, rect(cx + 3.0, fy + 3.0, tw + 2.0, 20.0), rgb(raised.placeholder), Align::Left);
            cx += tw + 18.0;
        }
        // Its bottom edge resizes it, as the context menus'.
        self.hits.add(Hit::CrumbPopupEdge, rect(panel.left, panel.bottom - 4.0, w, 8.0));
        let lit = self.fades.hover(Hit::CrumbPopupEdge, resizing || (self.pressed.is_none() && self.hover == Some(Hit::CrumbPopupEdge)));
        if lit > 0.0 {
            let (c, a) = if resizing { (raised.accent, 0.9) } else { (raised.ink, 0.5) };
            g.edge_line(panel, ui::R_SURFACE, false, c, a * lit);
        }
        g.pop_fade();
        e < 1.0 || gliding || growing
    }

    /// A drag of rows, as VEIL Transient's: an accent box over the folder a drop would go into (a row, a tab, a
    /// crumb, a sidebar folder) that pops in, glides from one to the next and fades out; and a card following
    /// the pointer with what's dragged and, under it, what a drop there does ("Copy to …" / "Move to …": Ctrl
    /// copies, Shift moves, else another drive copies). Returns whether anything is still moving.
    pub(super) fn draw_drag_label(&mut self, g: &Gfx) -> bool {
        let now = Instant::now();
        let Some(d) = self.explorer.row_drag.as_ref().filter(|d| d.active) else {
            self.explorer.drop_box = None;
            self.explorer.drop_shade = crate::motion::Ease::at([0.0]);
            self.explorer.drop_card_h = crate::motion::Ease::at([30.0]);
            return false;
        };
        let (paths, target, trect, opened) = (d.paths.clone(), d.target.clone(), d.target_rect, d.opened);
        // Looked up once a drag (a folder on a network drive answered every frame held the UI thread).
        let one_dir = paths.len() == 1 && self.dragging_folders();
        let raised = theme::raised();
        let e = &mut self.explorer;
        e.drop_shade.set([if trect.is_some() { 1.0 } else { 0.0 }], now);
        let shade = e.drop_shade.value(now)[0].clamp(0.0, 1.0);
        if let Some(t) = trect {
            let to = [t.left, t.top, t.right - t.left, t.bottom - t.top];
            match e.drop_box.as_mut() {
                Some(b) if shade >= 0.05 => b.set(to, now),
                _ => {
                    // From nothing it pops in, growing from 94 %.
                    let (w, h) = (to[2], to[3]);
                    let mut b = crate::motion::Ease::at([t.left + w * 0.03, t.top + h * 0.03, w * 0.94, h * 0.94]);
                    b.set(to, now);
                    e.drop_box = Some(b);
                }
            }
        }
        let mut moving = e.drop_shade.moving(now) || opened.elapsed().as_secs_f32() < 0.25;
        if let Some(b) = e.drop_box.as_ref() {
            moving |= b.moving(now);
            let v = b.value(now);
            let r = rect(v[0], v[1], v[2], v[3]);
            // Between two of the sidebar's rows it's a line: solid, the box thinning into it as it glides there.
            let thin = ((14.0 - v[3]) / 10.0).clamp(0.0, 1.0);
            let radius = (v[3] / 2.0).min(4.0);
            g.fill_round(r, radius, gfx::rgba(raised.accent, (0.22 + 0.78 * thin) * shade));
            if thin < 1.0 {
                g.outline_round(r, radius, gfx::rgba(raised.accent, shade), 1.0);
            }
            if shade <= 0.0 {
                e.drop_box = None;
            }
        }
        // The card.
        let n = paths.len();
        let what = if n == 1 { explorer::folder_name(&paths[0]) } else { format!("{n} items") };
        let (from_archive, into) = self.explorer.row_drag.as_ref().map_or((false, None), |d| (d.archive.is_some(), d.into.clone()));
        let action = target.as_ref().map(|dest| match (&into, from_archive) {
            // Into an archive: "Add to photos.zip" (or its folder); out of one: "Extract to …".
            (Some(dir), _) => format!("Add to {}{}", explorer::folder_name(dest), if dir.is_empty() { String::new() } else { format!(" \u{203A} {}", dir.replace('/', " \u{203A} ")) }),
            (None, true) => format!("Extract to {}", explorer::folder_name(dest)),
            (None, false) if explorer::is_bin_target(dest) => "Move to Recycle Bin".to_string(),
            (None, false) => match self.drop_op(&paths, dest) {
                super::explorer::DropOp::Copy => format!("Copy to {}", explorer::folder_name(dest)),
                super::explorer::DropOp::Move => format!("Move to {}", explorer::folder_name(dest)),
                super::explorer::DropOp::Link => format!("Create shortcut in {}", explorer::folder_name(dest)),
                super::explorer::DropOp::Ask => format!("Copy, move or link to {}\u{2026}", explorer::folder_name(dest)),
            },
        });
        // Folders over a section of the sidebar: "Add to bookmarks".
        let action = action.or_else(|| self.explorer.row_drag.as_ref().and_then(|d| d.side).map(|s| s.label()));
        // Dragged in from another app, over the photo or the landing page: a drop opens it.
        let action = action.or_else(|| self.drag_in_opens().then(|| "Open".to_string()));
        // Over an archive that can't take files: why not.
        let action = action.or_else(|| self.archive_drop_refused().filter(|_| !from_archive && self.hover.is_some_and(|h| matches!(h, Hit::ArchiveCard | Hit::ArchiveList | Hit::ArchiveRow(_)))).map(|why| super::archive::refusal(&why)));
        let tw = g.measure(&wide(&what), &g.fonts.body).max(action.as_ref().map_or(0.0, |a| g.measure(&wide(a), &g.fonts.body)));
        let w = (tw + 46.0).clamp(120.0, 340.0).ceil();
        let e = &mut self.explorer;
        e.drop_card_h.set([if action.is_some() { 46.0 } else { 30.0 }], now);
        moving |= e.drop_card_h.moving(now);
        let h = e.drop_card_h.value(now)[0].round();
        let k = crate::motion::progress(opened);
        let (mx, my) = self.mouse;
        let fr = rect(g.snap(mx + 6.0), g.snap(my + 12.0), w, h);
        g.push_fade(k, 0.94 + 0.06 * k, mx, my);
        ui::drag_card(g, fr);
        let ir = rect(fr.left + 10.0, fr.top + 7.0, 16.0, 16.0);
        if one_dir {
            if !shell_icon(g, &shell_icons::Kind::Folder, ir, 1.0, None) {
                g.text(&[0xE8D5], &g.fonts.body_icons, ir, rgb(FOLDER_TINT), Align::Center);
            }
        } else {
            g.text(&[if n == 1 { 0xE91B } else { 0xF809 }], &g.fonts.body_icons, ir, rgb(raised.icon), Align::Center);
        }
        g.push_clip(rect(fr.left, fr.top, fr.right - fr.left - 10.0, fr.bottom - fr.top));
        g.text(&wide(&what), &g.fonts.body, rect(fr.left + 34.0, fr.top + 7.0, fr.right - fr.left - 44.0, 16.0), rgb(raised.text), Align::Left);
        if let Some(a) = &action {
            g.text(&wide(a), &g.fonts.body, rect(fr.left + 34.0, fr.top + 25.0, fr.right - fr.left - 44.0, 15.0), rgb(raised.signal), Align::Left);
        }
        g.pop_clip();
        g.pop_fade();
        moving
    }
}

/// "16:9", "3:2", or "1.85:1" when the sides don't reduce to small numbers.
fn aspect_text(w: u32, h: u32) -> String {
    if w == 0 || h == 0 {
        return String::new();
    }
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = gcd(w, h);
    let (a, b) = (w / g, h / g);
    if a <= 32 && b <= 32 {
        return format!("{a}:{b}");
    }
    // Near a common one (a 1920 x 1088 frame, a crop off by a pixel): that one.
    let r = w as f64 / h as f64;
    for (a, b) in [(16, 9), (9, 16), (4, 3), (3, 4), (3, 2), (2, 3), (1, 1), (21, 9), (5, 4), (4, 5), (16, 10), (10, 16)] {
        if (r - a as f64 / b as f64).abs() < 0.01 {
            return format!("{a}:{b}");
        }
    }
    format!("{r:.2}:1")
}

/// `s` as it fits `max_w` in the body font: whole, else its start and end with "…" between them.
pub(super) fn middle_fit(g: &Gfx, s: &str, max_w: f32) -> String {
    if g.measure(&wide(s), &g.fonts.body) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let cut = |k: usize| -> String {
        let head = k.div_ceil(2);
        let tail = k / 2;
        let mut out: String = chars[..head].iter().collect();
        out.push('\u{2026}');
        out.extend(&chars[chars.len() - tail..]);
        out
    };
    // The most characters kept that still fit.
    let (mut lo, mut hi) = (0usize, chars.len().saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if g.measure(&wide(&cut(mid)), &g.fonts.body) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

/// What kind of picture a row has.
pub(super) struct RowLook {
    /// A video or sound whose length goes on its thumbnail (there's room at this height; the meta thread probes it).
    pub badge: bool,
    /// Videos and GIFs: a play badge in the thumbnail's middle.
    pub moving_picture: bool,
    /// Audio shows a plain waveform icon, not the file's own waveform.
    pub is_audio: bool,
    /// Text, documents, audio and archives show Windows' icon for the type, not a picture (2026-11-11; archives
    /// 2026-12-13: a zip is its zipped folder icon, not the first picture inside).
    pub is_text: bool,
}

/// Comic book archives keep their cover as their picture.
const COMIC_EXTS: [&str; 3] = ["cbz", "cbr", "cb7"];

/// An archive shown by the zip icon rather than a picture inside: any but a comic book.
fn plain_archive(path: &Path) -> bool {
    format::of_path(path) == format::Format::Archive && !path.extension().is_some_and(|e| COMIC_EXTS.iter().any(|c| e.eq_ignore_ascii_case(c)))
}

pub(super) fn row_look(r: &explorer::Row, icon_h: f32) -> RowLook {
    let f = (r.kind == Kind::Image).then(|| format::of_path(&r.path));
    let is_video = matches!(f, Some(format::Format::Video | format::Format::Audio));
    let plain_archive = f.is_some() && plain_archive(&r.path);
    RowLook {
        badge: is_video && icon_h >= video::BADGE_MIN_H,
        moving_picture: matches!(f, Some(format::Format::Video | format::Format::Gif)),
        is_audio: f == Some(format::Format::Audio),
        is_text: plain_archive || matches!(f, Some(format::Format::Text | format::Format::Pdf | format::Format::Docx | format::Format::Slides | format::Format::Sheet | format::Format::Audio)),
    }
}

/// The explorer card's `frame` less the preview's `band` cut out of its bottom: the part above it and those either
/// side of it.
fn card_parts(frame: D2D_RECT_F, bands: &[D2D_RECT_F]) -> Vec<D2D_RECT_F> {
    if bands.is_empty() {
        return vec![frame];
    }
    // Columns between every band edge, each running down to the top of the band under it (or the frame's bottom).
    let mut xs = vec![frame.left, frame.right];
    for b in bands {
        xs.push(b.left.clamp(frame.left, frame.right));
        xs.push(b.right.clamp(frame.left, frame.right));
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    xs.windows(2)
        .filter(|w| w[1] - w[0] >= 0.01)
        .flat_map(|w| {
            let mid = (w[0] + w[1]) / 2.0;
            // Down the column, the frame between the bands (a pane's band sits at its own bottom, panes under it).
            let mut bs: Vec<&D2D_RECT_F> = bands.iter().filter(|b| b.left <= mid && mid <= b.right).collect();
            bs.sort_by(|a, b| a.top.total_cmp(&b.top));
            let mut out = Vec::new();
            let mut y = frame.top;
            for b in bs {
                if b.top > y + 0.01 {
                    out.push(D2D_RECT_F { left: w[0], top: y, right: w[1], bottom: b.top });
                }
                y = y.max(b.bottom);
            }
            if frame.bottom > y + 0.01 {
                out.push(D2D_RECT_F { left: w[0], top: y, right: w[1], bottom: frame.bottom });
            }
            out
        })
        .collect()
}

/// The room a Storage drive's row takes under its name for its space bar, and the bar's height.
const DRIVE_BAR_ROOM: f32 = 8.0;
const DRIVE_BAR_H: f32 = 4.0;
/// The name's capitals' height (Inter's at the body size, about 0.73 em) and the gap from them down to the bar: the
/// two are centred in the row as one block.
const DRIVE_CAP_H: f32 = 9.0;
const DRIVE_BAR_GAP: f32 = 5.0;

/// A sidebar row that's a drive with a space bar: its root (Storage's own drive rows, not their folders, phones or
/// mapped network drives, which sit under Network; no optical drives).
fn drive_bar(it: &super::explorer::SideItem) -> Option<PathBuf> {
    if it.depth != 1 || !it.node.as_ref().is_some_and(|k| k.starts_with("d:")) {
        return None;
    }
    let SideTarget::Place(Place::Folder(p)) = &it.target else { return None };
    crate::drivespace::has_bar(p).then(|| p.clone())
}

/// A drive's space bar: the used share filled over a faint track, in the accent while there's room, yellow when
/// there's not much left, red when there's barely any (`drivespace::level`). Just the track until the figures come.
/// `alpha`: its opacity (folding away).
fn draw_drive_bar(g: &Gfx, r: D2D_RECT_F, space: Option<(u64, u64)>, alpha: f32) {
    if r.right - r.left < 8.0 || alpha <= 0.0 {
        return;
    }
    let t = theme::t();
    let radius = DRIVE_BAR_H / 2.0;
    g.fill_round(r, radius, gfx::rgba(t.text, alpha * if t.dark { 0.12 } else { 0.10 }));
    let Some((free, total)) = space.filter(|&(_, total)| total > 0) else { return };
    let used = (total - free) as f64 / total as f64;
    let w = ((r.right - r.left) as f64 * used) as f32;
    if w <= 0.0 {
        return;
    }
    let colour = match crate::drivespace::level(free, total) {
        crate::drivespace::Level::Fine => t.accent,
        crate::drivespace::Level::Low => if t.dark { 0xF2C94C } else { 0xB88700 },
        crate::drivespace::Level::Critical => if t.dark { 0xE5484D } else { 0xC4262B },
    };
    g.fill_round(rect(r.left, r.top, w.max(DRIVE_BAR_H), DRIVE_BAR_H), radius, gfx::rgba(colour, alpha));
}
