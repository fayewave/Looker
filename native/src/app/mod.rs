//! The window: a plain Win32 window with the system caption removed and everything inside drawn by us.
//! Layout (DIPs, as in MainWindow.xaml): title bar 48 / toolbar 40 / viewport / status row 28.


mod a11y;
mod accent;
mod appearance;
mod archive;
mod actions;
mod batchedit;
mod batchrename;
mod chrome;
mod clean;
mod dim;
mod docfind;
mod sheetview;
mod doctext;
mod document;
mod pagemap;
mod dropin;
mod edit;
mod folderinfo;
mod folders;
mod foldersizes;
mod explorer;
mod extract;
pub(crate) use batchedit::PasteResult;
pub(crate) use extract::ExtractResult;
pub(crate) use unlock::Locked;
use unlock::NewLock;
pub(crate) use welcome::{SEEN_VIEWER, first_panes};
mod colheads;
mod explorer_columns;
mod explorer_ops;
mod explorer_view;
mod explorer_grid;
mod explorer_morph;
mod explorer_groups;
mod explorer_tree;
mod indexpage;
mod info;
mod info_edit;
mod info_many;
mod home;
mod landing;
mod strip;
mod input;
mod jobwindow;
mod keybinds;
mod revert;
mod filetypes_page;
mod filterhistory;
mod menus;
mod menupopup;
mod menusearch;
pub(crate) mod multi;
mod model;
mod motionphoto;
mod page;
mod pagekeys;
mod palette;
mod panes;
mod previews;
mod presets;
mod reopen;
mod rip;
mod shellitems;
mod shellwindow;
mod sidedrop;
mod slideshow;
mod audio;
mod awake;
mod subtitles;
mod substyle;
mod tabstrip;
mod dragghost;
mod tabmove;
mod taskicon;
mod textprint;
mod texttabs;
mod textview;
mod uia;
mod unlock;
mod video;
mod wave;
mod welcome;
mod welcomemock;

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SSHORTDATE, LOCALE_SSHORTTIME, TIME_NOSECONDS};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::clipboard;
use crate::decode::{self, Decoded, Pool};
use crate::engine::Key;
use crate::folder::{self, Listing};
use crate::format;
use crate::settings::{self, SavedWindow, Settings};
use crate::viewer::{self, Outcome, Viewer};
use crate::gfx::{self, Align, Gfx, rect, rgb};
use crate::keys::{self, Chord, Cmd, accel, tip};
use crate::ui::{self, contains};
use crate::theme;
use crate::view::View;

/// The standard Windows 11 caption height (the C# app's compact TitleBar), caption buttons 46 × 32.
const TITLE_H: f32 = 32.0;
/// The toolbar's room above the photo, under the title bar's row: the cards' margin and its buttons. Over the
/// photo's column, inside the preview (3.0.1.0 had it in the title bar's row; it moved back
/// here). The file's name under the buttons (2.1.180.0-3.0.36.0) is gone: the list shows it.
const TOOLBAR_H: f32 = TOOLBAR_GAP + BUTTON_H;
/// From the title bar's row to the toolbar's buttons: the cards' margin.
const TOOLBAR_GAP: f32 = 12.0;
/// The photo's room is this far off the toolbar and the status row (or strip): the cards' margin, so it's even all round.
const PREVIEW_PAD: f32 = 12.0;
/// The status row: its text is the margin under the cards and over the window's bottom, as everything is off the sides.
fn status_h() -> f32 { crate::gfx::tsr(34.0) }
/// The least time an arrow key's toolbar button shows pressed (`App::key_press`), so a quick tap reads as a click.
const KEY_PRESS_MS: u128 = 110;
const CAPTION_W: f32 = 46.0;
/// The toolbar's boxed buttons, as VEIL's screenshot app's: 32 square, 4 apart within a group, 12 between groups, 12 from
/// the window's edges.
const BUTTON_W: f32 = 32.0;
const BUTTON_H: f32 = 32.0;
const BAR_GAP: f32 = 4.0;
/// A toolbar capsule's room round its buttons, and between two of them (the controls audit).
const CAPSULE_PAD: f32 = 3.0;
const CAPSULE_GAP: f32 = 2.0;
/// Between the toolbar's groups: the same small gap as inside them (it was 12).
const BAR_APART: f32 = BAR_GAP;
const SIDE_PAD: f32 = 12.0;
/// The status row's link, worded as the right-click menu's (it was "Open in Explorer").
const STATUS_LINK: &str = "Reveal in Explorer\u{2026}";
/// Between the status row's details, and its chevron's button (square, like the link's hover box in height).
const STATUS_SEP: &str = "   ·   ";
const STATUS_MORE_W: f32 = 18.0;
/// Sort's and Filter's insides (the same room at both ends and round the chevron): the icon, its
/// label unless the window is narrow, and a chevron, sized to fit. Measured to the ink, not the glyph cells: Lucide's
/// 24-unit grid leaves each icon inset in its cell. From the button's edge to the ink, and from one ink to the next.
const DROP_PAD: f32 = 10.0;
const DROP_GAP: f32 = 7.0;
/// chevron-down's ink across at 10 px (`caption_icons`), as drawn (measured 2026-12-15).
const CHEVRON_INK: f32 = 7.5;
/// The zoom control's middle: the zoom level (a click fits or goes to 100 %).
const ZOOM_W: f32 = 56.0;
/// The accent "Save" button that appears while a rotation preview is unsaved.
const SAVE_W: f32 = 64.0;
const DEFAULT_W: f32 = 1200.0;
const DEFAULT_H: f32 = 800.0;


const WM_LISTED: u32 = WM_APP + 2;
const WM_GPU_READY: u32 = WM_APP + 3;
/// The graphics device was taken away (`gfx::LostWatch`).
const WM_GPU_LOST: u32 = WM_APP + 61;
/// A hand-over from another launch (boxed `instance::Launch`), posted to itself out of the sender's WM_COPYDATA.
const WM_ACTIVATED: u32 = WM_APP + 52;
/// A window asks what to do with its unsaved work (Windows wanted to shut down: `hold_shutdown`).
const WM_ASK_UNSAVED: u32 = WM_APP + 63;
const TIMER_UPGRADE: usize = 1;
/// A closed window, hidden, looks whether the files being changed are done (multi.rs `finish_first`).
const TIMER_LEAVING: usize = 58;
const TIMER_TRACE: usize = 2;
const TIMER_TOOLTIP: usize = 5;
const TIMER_TOAST: usize = 6;
const TIMER_CARET: usize = 7;
/// The caret timer's tick while a box has the keys: the fade's frames (`ui::caret_fx`).
const CARET_TICK_MS: u32 = 33;
const TIMER_THUMBS: usize = 8;
const TIMER_EXPLORER: usize = 9;
const TIMER_FOLDER: usize = 10;
/// The Store update check, once startup has settled.
const TIMER_UPDATES: usize = 12;
/// A short animation's frames when WM_PAINT stops coming (`render`'s watchdog).
const TIMER_FRAMES: usize = 42;
const FRAMES_WATCHDOG_MS: u32 = 16;
/// Work on another thread with nothing moving on screen meanwhile (an archive's thumbnails, a waveform's scan,
/// subtitles): a frame this often shows what has come in, instead of one every vsync for as long as it takes.
const TIMER_POLL: usize = 47;
const POLL_MS: u32 = 30;
/// Recording a frame for screen readers at most this often (`a11y_recording`), and the timer for the frame owed.
const TIMER_A11Y: usize = 49;
const A11Y_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

static APP_ICON: &[u8] = include_bytes!("../../assets/AppIcon.ico");

/// Hands `dev` to its window (`on_gpu_ready`).
fn send_device(hwnd: isize, dev: gfx::Device) {
    let p = Box::into_raw(Box::new(gfx::Sendable(dev)));
    unsafe {
        if PostMessageW(Some(HWND(hwnd as _)), WM_GPU_READY, WPARAM(0), LPARAM(p as isize)).is_err() {
            drop(Box::from_raw(p));
        }
    }
}

/// How long to wait before replacing a graphics device lost for the `n`th time within a minute (0: the first).
fn lost_wait(n: u32) -> std::time::Duration {
    std::time::Duration::from_millis(if n == 0 { 100 } else { (500u64 << n.min(6)).min(30_000) })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Tool {
    Previous,
    Next,
    ZoomOut,
    /// Fit to the window (Ctrl+0; not on the toolbar since the zoom level took its place).
    Fit,
    /// The zoom control's level: fit or 100 %.
    Zoom,
    ZoomIn,
    /// A document's pages (more than one): up a page, "3 / 12", down a page, one box like the zoom control's
    /// (2026-11-30; a floating pill at the bottom before).
    PagePrevious,
    Page,
    PageNext,
    Fullscreen,
    Rotate,
    /// Edit mode: crop, straighten, exposure (app/edit.rs).
    Edit,
    Delete,
    /// The ⋯ menu: the right-click menu's file actions.
    More,
    Sort,
    /// Looker View only: the explorer filter box's funnel menu (type, size, date modified) without the file list,
    /// lit while a filter narrows the folder.
    Filter,
    SaveRotation,
    /// Looker View only: back to the home page (app/home.rs).
    Home,
    Explorer,
    Strip,
    Info,
    /// Close the preview: the explorer takes the window (browse mode only).
    ClosePreview,
    /// Settings, at the far right in a Looker View window.
    Settings,
}

/// The toolbar: getting around and the photo at the left (Previous/Next, the zoom control,
/// Rotate, Delete, ⋯), how it's seen at the right (Sort, the panel switches, Fullscreen, Settings).
/// The title bar's icon, in DIPs (a tad larger than the 16 it was; 2026-11-17: a tad smaller than 20).
pub const TITLE_ICON: f32 = 18.0;
/// Its button (hover box), square, in DIPs: kept at the size it had round the 20 DIP icon.
pub const TITLE_ICON_BUTTON: f32 = 28.0;
/// Ink between the title bar's mark and the wordmark beside it, in DIPs (6 was a touch close),
/// clear of the icon button's hover box.
pub const TITLE_WORDMARK_GAP: f32 = 8.0;
/// The title wordmark sits this far above its cap height's centring on the mark: none. At 100 % (a 1440p monitor) that
/// centring is 9.55 px down; snapped, it drew at 10 and read low ("sliiightly upwards", 2026-11-17), raised a pixel
/// it drew at 9 and read high (2026-11-18). Placed to the quarter pixel since (the raster carries the fraction): 9.5.
pub const TITLE_WORDMARK_RAISE: f32 = 0.0;

const LEFT_TOOLS: &[(Tool, u16)] = &[
    (Tool::Home, 0xE80F),
    (Tool::Previous, 0xE76B),
    (Tool::Next, 0xE76C),
    (Tool::ZoomOut, 0xE738),
    (Tool::Zoom, 0),
    (Tool::ZoomIn, 0xE710),
    (Tool::PagePrevious, 0xE70E),
    (Tool::Page, 0),
    (Tool::PageNext, 0xE70D),
    (Tool::Rotate, 0xE7AD),
    (Tool::Edit, 0xE70F),
    (Tool::Delete, 0xE74D),
    (Tool::More, 0xE712),
];
const RIGHT_TOOLS: &[(Tool, u16)] = &[
    (Tool::Sort, 0xE8CB),
    (Tool::Filter, 0xE71C),
    (Tool::Explorer, 0xE8B7),
    (Tool::Strip, 0xE90E),
    (Tool::Info, 0xE946),
    (Tool::Fullscreen, 0xE740),
    (Tool::ClosePreview, 0xE711), // an X (2026-11-17; it was the panel-close glyph)
    (Tool::Settings, 0xE713),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Hit {
    Tool(Tool),
    /// Looker View's home page (app/home.rs): "Open a file", "Open a folder", a recent file by index, Clear, and
    /// "Set Looker as your default photo viewer" with its X.
    HomeFile,
    HomeFolder,
    RecentRow(usize),
    RecentClear,
    DefaultHint,
    DefaultHintClose,
    Reveal,
    /// The status row's text and chevron: opens the row out to every detail, or folds it.
    StatusMore,
    Viewport,
    /// The Settings card: the window under it (modal: a press there puts it away), the card, a section in its
    /// sidebar (and the id the picked one's wash eases under), its close button, its scrollbar, a drop-down, a
    /// switch (and the id its slide animates under), a theme chip, a button (`page::link`).
    /// The welcome (welcome.rs): the window under it, and its buttons, dots and switch (`welcome::code`).
    WelcomeSurface,
    Welcome(u8),
    PageSurface,
    PageCard,
    PageNav(u8),
    PageNavOn(u8),
    /// The Settings sidebar's search box, its clear button, and a result section's "Open" button (by `Section::ALL` place).
    FindBox,
    FindClear,
    FindOpen(u8),
    /// Show more / Show less on a release in What's New.
    NoteFold(u8),
    PageClose,
    PageThumb,
    /// A settings row's card (the nth drawn): only for its hover highlight, under the row's own controls.
    SettingCard(u16),
    Combo(page::Setting),
    Toggle(page::Setting),
    /// Settings > Search index: a drive's switch by its letter, and the ids its slide and press animate under.
    IndexDrive(u8),
    IndexDriveAnim(u8),
    IndexDrivePress(u8),
    /// The button beside a changed setting that puts it back (revert.rs), and its fade in (a fade's key, never a hit).
    Revert(revert::Revert),
    RevertShow(revert::Revert),
    /// Settings > Appearance's text size stepper: its − (0) and + (1).
    TextSizeStep(u8),
    /// Its interface size stepper: − (0), + (1), the number (2).
    UiScaleStep(u8),
    /// Its spacing stepper: − (0), + (1), the number (2).
    SpacingStep(u8),
    /// Viewer's slideshow speed stepper: − (0), + (1), the number (2).
    SlideStep(u8),
    /// Video and audio's "Scrolling over a video changes the volume by" stepper: − (0), + (1), the number (2).
    VolumeStep(u8),
    /// General's scroll speeds: the mouse wheel's (0) or the touchpad's (1), then − (0), + (1), the number (2).
    ScrollStep(u8, u8),
    ToggleAnim(page::Setting),
    /// A switch's press, eased (its knob stretching): a fade's key, never a hit.
    TogglePress(page::Setting),
    /// A theme in Appearance's list: its side (`page::CHIPS_*`) and its place in `ThemeId::PICKER`.
    ThemeChip(u8),
    /// The drop-down of explorer windows' theme (0) or viewer windows' (1).
    ThemeBox(u8),
    /// The Custom accent's colour picker (accent.rs): everything outside it, the card, the saturation and
    /// brightness square, the hue strip, the hex box, a ready-made colour, Done and Cancel.
    PickerOutside,
    PickerCard,
    PickerSv,
    PickerHue,
    PickerHex,
    PickerPreset(u8),
    PickerDone,
    PickerCancel,
    PageLink(u8),
    /// Settings' Keybinds (keybinds.rs), by command: one of its two keys' boxes, the × in it that takes the key away, back
    /// to its defaults.
    KeyBox(u8, u8),
    KeyOff(u8, u8),
    KeyReset(u8),
    /// Settings' File types (filetypes_page.rs): a kind's row (folds it open or shut), a drop-down, the button that puts a
    /// type back to its kind's, the one that takes an added type off, the box a type is added in and its button (true:
    /// the one offered by a search that found nothing).
    FileKind(u8),
    FileOpener(crate::filetypes::Slot),
    FileTypeBack(crate::filetypes::Slot),
    FileTypeRemove(crate::filetypes::Slot),
    FileTypeBox,
    FileTypeAdd(bool),
    /// Keybinds' search box at the top of its rows, and its clear button.
    KeyFind,
    KeyFindClear,
    /// A preset page's footer (`presets.rs`; only its rise animates under it).
    PresetFooter(presets::PresetList),
    /// A preset page's list (`presets.rs`): a preset's row (and the id its wash eases under), a button
    /// (`presets::act`; New is the list's last row).
    PresetRow(presets::PresetList, u8),
    PresetRowOn(presets::PresetList, u8),
    PresetAct(presets::PresetList, u8),
    /// The Subtitle styles page (substyle.rs): a stepper's − (0), + (1) or number (2) for `substyle::Num::ALL[n]`, a colour button
    /// (`substyle::Paint::ALL`), a preview scene.
    StyleStep(u8, u8),
    StyleColour(u8),
    StyleScene(u8),
    /// An entry of the open menu, by index.
    MenuItem(usize),
    /// The menu's padding and separators: inside the menu, but nothing to click.
    MenuSurface,
    /// A menu's search box row (`ui::Entry::Field`: the filter menu's).
    MenuField,
    /// A scrolling menu's scrollbar (1: its submenu's, 2: that one's own).
    MenuThumb(u8),
    /// A menu's bottom or top (`true`) edge, dragged to make menus taller or shorter (the number as `MenuThumb`'s).
    MenuEdge(u8, bool),
    /// A dialog's button, by index.
    DialogButton(usize),
    /// The thumbnail strip: its surface (the wheel scrolls it), a cell by image index, the resize grip, and
    /// two ids that only carry the edge fades' animation.
    Strip,
    StripCell(usize),
    StripGrip,
    StripFadeLeft,
    StripFadeRight,
    /// The file explorer: its card, the list's surface, a row by view index, the resize grip; the breadcrumb
    /// row's buttons; a crumb by index, the chevron after one, the "…" holding the crumbs that don't fit, the
    /// crumbs' empty end (click to type a path) and that path box; a column header (`explorer_view::Col`); the
    /// filter box and its clear button; a row's rename box; the sidebar, a row of it and a row's chevron.
    ExplorerCard,
    ExplorerList,
    ExplorerRow(usize),
    /// A folder's arrow in Details: opens it in the list, or closes it.
    RowArrow(usize),
    /// A folder's size in Details: adds it up again.
    RowSize(usize),
    /// A group's heading, by its place among them: collapses the group, or expands it.
    GroupHead(usize),
    /// The empty list's "Sign in…" under a share's credential error.
    ExplorerSignIn,
    ExplorerGrip,
    ExplorerBack,
    ExplorerForward,
    ExplorerUp,
    /// The nav row's Refresh, beside Up: lists the tab's folder again (F5).
    ExplorerRefresh,
    ExplorerHistory,
    /// The Layout button: List or Columns, for the tab in front.
    ExplorerLayout,
    /// The command bar's Sort button.
    ExplorerSort,
    /// The explorer's preview button: close the preview (the explorer takes the window) or open it.
    ExplorerPreview,
    /// The arrow beside it: which side of the list the Inspector is on.
    InspectorSide,
    /// Another explorer pane (`Dual::parked[i]`, several showing): a press gives it the keys and goes on to what's
    /// there (panes.rs).
    OtherPane(u8),
    /// The line of a split between panes (the `n`th, as laid out): dragged, it resizes them.
    PaneSplitter(u8),
    /// The explorer's command row (under the crumbs, as Explorer's): New, Cut, Copy, Paste, Rename, Share, Delete
    /// (`explorer_view::COMMANDS`, by place).
    ExplorerCommand(u8),
    /// A toast's Undo.
    ToastUndo,
    /// The title bar's icon and wordmark: Looker's menu.
    TitleLogo,
    /// The Settings bar pinned to the sidebar's foot (a gear alone on the folded strip).
    SideSettings,
    Crumb(usize),
    CrumbChevron(usize),
    CrumbMore,
    CrumbArea,
    ExplorerPath,
    /// VEIL Transient's crumb popup: its panel, a row, its scrollbar (the whole track), Up, close, the path box's clear button.
    CrumbPopup,
    CrumbPopupRow(usize),
    CrumbPopupThumb,
    /// Its bottom edge, which resizes it.
    CrumbPopupEdge,
    CrumbPopupUp,
    CrumbPopupClose,
    /// The filter box's past searches (app/filterhistory.rs): the list, a search, its X.
    FilterPop,
    FilterPopRow(usize),
    FilterPopForget(usize),
    PathClear,
    /// A column's header and its right edge, by index in `Settings::explorer_columns`; the list's scrollbar.
    ColHeader(u8),
    ColEdge(u8),
    /// Column view (explorer_columns.rs): a row of a column that hasn't the keys (column, row), such a column's
    /// surface, a column's right edge (drag to resize it), and the sideways scrollbar. The column with the keys
    /// uses the list's hits.
    ColumnRow(u16, usize),
    ColumnPane(u16),
    ColumnEdge(u16),
    ColumnHScroll,
    ExplorerThumb,
    ExplorerFilter,
    ExplorerFilterClear,
    /// The filter box's funnel: type, size and date modified filters (app/explorer.rs `filter_menu`).
    ExplorerFilterMenu,
    ExplorerRename,
    Sidebar,
    SidebarGrip,
    /// Browse mode's preview under the list: its top edge, which resizes it.
    PreviewGrip,
    /// Another column's preview's top edge (its bottom pane `Dual::parked[i]`): a press gives that pane the keys and
    /// resizes its preview.
    OtherPreviewGrip(u8),
    /// A section's icon on the sidebar's icon strip (a narrow card's sidebar), and the key of its flyout's fade.
    RailIcon(crate::explorer::SideSection),
    /// The flyout's right edge: drag to resize, double-click for its default width.
    FlyoutGrip,
    /// Not a hit: the key of the sticky line's guide fading in and out.
    StickyGuide,
    /// Not hits: the keys the filter box opening out of its magnifier, and its outline lighting with the focus, are
    /// eased under.
    FilterOpen,
    FilterFocus,
    /// Not a hit: the filter box's outline staying lit while it has text but not the keys.
    FilterActive,
    /// Not a hit: the filter box's funnel coming in while the box is in use.
    FilterFunnel,
    SideRow(usize),
    /// The explorer's tabs: one, its close button, and the + after them.
    Tab(u8),
    TabClose(u8),
    TabNew,
    /// A sidebar section's heading: drag it to move the section.
    SideHeader(crate::explorer::SideSection),
    SideChevron(usize),
    /// A colour swatch in the open menu: (entry, swatch).
    MenuSwatch(usize, usize),
    /// The info card's surface (scrolls under the wheel), its resize grip, its file-path link, and a property
    /// by its place in `info_blocks` (a click copies its value).
    InfoCard,
    InfoGrip,
    InfoPath,
    InfoRow(usize),
    /// Editing a field: the pencil on a hovered row (by its place in `info_blocks`), the text box, a star of the
    /// rating picker, and "+ Add a field".
    InfoEdit(usize),
    InfoField,
    InfoStar(u8),
    InfoAdd,
    /// The info card's histogram: a click folds it to a row, or opens it again.
    InfoHistogram,
    /// The footer's Save and Discard all (while edits are unsaved).
    InfoSave,
    InfoDiscard,
    /// "Get it from the Microsoft Store" under "Can't display this file", when a Windows extension is missing.
    GetExtension,
    /// A video's controls: all of them (the gaps between), play/pause, the seek line, mute, the volume slider, Settings.
    VideoBar,
    VideoPlay,
    /// Stop: paused, back at the start.
    VideoStop,
    VideoSeek,
    VideoMute,
    VideoVolume,
    /// Fades only: the seek bar's and the volume's handle being dragged.
    VideoSeekHeld,
    VideoVolumeHeld,
    VideoSettings,
    /// The times either side of the seek bar: a click picks Timecode or Frames.
    VideoTime,
    VideoFullscreen,
    /// To the chapter before or after, Loop, and the menus of speeds and subtitles.
    VideoPrevChapter,
    VideoNextChapter,
    VideoLoop,
    VideoSpeed,
    VideoSubs,
    /// A motion photo's Motion button: the pill at the bottom in photo mode, the toggle at the bar's left in
    /// video mode.
    MotionBadge,
    /// An archive's card (app/archive.rs): the card, a row, `..`, a step of its path, its buttons.
    ArchiveCard,
    ArchiveList,
    ArchiveRow(u32),
    ArchiveBack,
    ArchiveForward,
    ArchiveUp,
    ArchiveRefresh,
    ArchiveHistory,
    ArchiveCrumb(u32),
    /// The chevron after a step: the folders in it. The ellipsis before the first that fits.
    ArchiveCrumbChevron(u32),
    ArchiveCrumbMore,
    ArchiveExtractAll,
    ArchiveExtractTo,
    /// "Enter password...", on a locked one.
    ArchiveUnlock,
    /// "Open in archive window", in the viewer.
    ArchiveWindow,
    /// A column's title and the edge right of it (by its place in the columns); a scrollbar (0 the list's, 1 the
    /// folders').
    ArchiveCol(u8),
    ArchiveColEdge(u8),
    ArchiveScroll(u8),
    /// An archive window's (app/archive/window.rs): a tool, the folders, one of them, its arrow, their edge, the search
    /// and its clear button.
    ArchiveTool(u8),
    /// (For fades only: Extract's width, as its name changes.)
    ArchiveTools,
    /// An empty archive's Add files… and Add folder… (true).
    ArchiveAddTo(bool),
    /// An empty ZIP's Set password.
    ArchiveSetPassword,
    ArchiveTree,
    ArchiveBranch(u32),
    ArchiveChevron(u32),
    ArchiveTreeGrip,
    ArchiveFind,
    ArchiveFindClear,

    /// An audio file's waveform (and ruler), its scrollbar while zoomed in, and the loop region's clear button.
    AudioWave,
    AudioScroll,
    AudioClear,
    /// A text file's editor (textview.rs), and its scrollbar.
    TextView,
    TextScroll,
    TextHScroll,
    /// A PDF's or other document's scrollbar, down the right of its pages.
    DocScroll,
    /// The page map down a document's left (app/pagemap.rs), and one of its pages (a click goes there).
    PageMap,
    PageMapPage(u32),
    PageMapScroll,
    /// The text editor's find bar, its boxes (Find, Replace, Go to line) and buttons, and the foot's buttons
    /// (encoding, line endings, Word wrap).
    TextBar,
    TextField(u8),
    TextButton(u8),
    TextFoot(u8),
    /// The text editor's menu bar: File, Edit and View.
    TextMenuBar(u8),
    /// The 3D view's cube (which face: worked out from the point).
    ModelCube,
    /// A document's find bar (app/docfind.rs): the bar, its box, its buttons (0 previous, 1 next, 2 close).
    DocFind,
    DocFindField,
    DocFindButton(u8),
    /// The spreadsheet view (app/sheetview.rs): its card, cells, headers, corner, scrollbars and sheet tabs.
    SheetCard,
    SheetGrid,
    SheetColHeader,
    SheetRowHeader,
    SheetCorner,
    SheetVScroll,
    SheetHScroll,
    SheetTab(u16),
    SheetTabs,
    /// A caption button: only ever an id for its hover fade (the buttons are hit-tested as non-client).
    Caption(Caption),
    /// Everything under a dialog's smoke: modal, nothing to click. Only the card for a dialog a press outside closes
    /// (`DialogOutside`).
    DialogSurface,
    /// Under a dialog that a press outside closes: the whole window, under
    /// the card's `DialogSurface`.
    DialogOutside,
    /// The batch rename card (app/batchrename.rs): behind it (the whole window), its list, Find (0) and Replace
    /// with (1), its toggles, Rename (0) and Cancel (1).
    BatchSurface,
    BatchList,
    BatchField(u8),
    BatchToggle(u8),
    BatchButton(u8),
    /// The command palette (app/palette.rs): behind it (the whole window: a press there closes it), the card, its
    /// box, a command's row (its place in the list shown).
    PaletteSurface,
    PaletteCard,
    PaletteField,
    PaletteRow(u16),
    /// The card's left (0), right (1) or bottom (2) edge, or its bottom left (3) or right (4) corner: drags to resize it.
    PaletteEdge(u8),
    /// The command palette's scrollbar (its whole track): a press jumps there, then drags.
    PaletteThumb,
    /// A dialog's text box, and its clear button.
    DialogField,
    DialogFieldClear,
    /// A dialog's option: (list, option).
    DialogChoice(usize, usize),
    /// A DVD rip's progress pill, and its Cancel.
    RipPill,
    RipCancel,
    /// An extraction's (app/extract.rs).
    ExtractPill,
    ExtractCancel,
    /// Pause and Resume in its window (app/jobwindow.rs).
    JobPause,
    /// Edits being pasted onto photos (app/batchedit.rs).
    PastePill,
    PasteCancel,
    /// Edit mode (edit.rs): the crop frame (0 inside, 1-8 its handles clockwise from the top left), the panel, an
    /// aspect choice, its orientation, the two sliders, and the buttons.
    EditCrop(u8),
    /// Outside the frame: a drag turns the photo.
    EditRotate,
    EditPanel,
    EditAspect(u8),
    /// The fixed aspects' Landscape (0) and Portrait (1).
    EditOrient(u8),
    /// Rotate left, Rotate right, Flip horizontal, Flip vertical.
    EditTool(u8),
    EditStraighten,
    EditExposure,
    /// Contrast, Highlights, Shadows, Temperature, Tint, Vibrance, Saturation (`edit::SLIDERS` from 2).
    EditAdjust(u8),
    /// The tone curve's graph, and its channel (RGB, Red, Green, Blue).
    EditCurve,
    EditCurveChannel(u8),
    /// Copy and Paste edits (the tone and colour).
    EditCopy,
    EditPaste,
    /// The panel's head: undo, redo, and Before (held: the photo as it was).
    EditUndo,
    EditRedo,
    EditBefore,
    EditReset,
    EditCancel,
    EditSave,
    EditSaveCopy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Caption {
    Min,
    Max,
    Close,
}

pub(super) struct Slides {
    info: ui::Slide,
    explorer: ui::Slide,
    strip: ui::Slide,
    /// How far the status row is opened out (`Settings::status_open`).
    status: ui::Slide,
}

/// A file the explorer or the strip landed on that Looker can't show (see `show_placeholder`).
pub(super) struct Placeholder {
    path: PathBuf,
    /// Its name and folder as the user knows them: a phone's item or a recycled one has others on disk.
    name: String,
    location: String,
    /// On a phone or camera: there's no file to look at.
    device: bool,
    size: Option<u64>,
    modified: Option<FILETIME>,
    /// Write time (the thumbnail cache's key) and whether it is an online-only cloud file.
    stamp: u64,
    cloud: bool,
    /// A folder the explorer picked: the folder glyph, never a thumbnail.
    folder: bool,
    /// And what's in it, as it's found out.
    facts: Option<folderinfo::Watching>,
    /// How far its details are scrolled, and how far they can be (the last frame's).
    scroll: f32,
    glide: Option<crate::motion::Glide>,
    max_scroll: f32,
}

struct FileInfo {
    size: u64,
    modified: FILETIME,
    /// Zero when the file system doesn't keep them.
    created: FILETIME,
    accessed: FILETIME,
}

pub struct Placement {
    /// The restored window rect.
    pub rect: RECT,
    pub dpi: u32,
    pub maximized: bool,
    /// The work area of the monitor the window opens on (a maximized window's client area).
    pub work: RECT,
    /// The interface size setting (`Settings::ui_scale`): DIPs are this much bigger again.
    pub ui: f32,
}

impl Placement {
    /// The space the first image will be fitted into, in device pixels: the viewport minus what the info
    /// card, the file list and the thumbnail strip (if they will show) take, in DIPs.
    pub fn viewport_px(&self, left_inset: f32, right_inset: f32, bottom_inset: f32) -> (u32, u32) {
        let s = self.dpi as f32 / 96.0 * self.ui;
        let (w, h) = if self.maximized {
            ((self.work.right - self.work.left).max(1) as u32, (self.work.bottom - self.work.top).max(1) as u32)
        } else {
            client_size_for(self)
        };
        let vh = h as f32 - (TITLE_H + TOOLBAR_H + PREVIEW_PAD + status_h() + bottom_inset + PREVIEW_PAD.min(bottom_inset)) * s;
        let vw = w as f32 - (left_inset.max(PREVIEW_PAD) + right_inset.max(PREVIEW_PAD)) * s;
        (vw.max(1.0) as u32, vh.max(1.0) as u32)
    }
}

fn frame_px(dpi: u32) -> (i32, i32) {
    unsafe {
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad)
    }
}

/// Client size for a window rect: the side and bottom frames stay (invisible resize borders), the top goes.
fn client_size_for(p: &Placement) -> (u32, u32) {
    let (fx, fy) = frame_px(p.dpi);
    (((p.rect.right - p.rect.left) - 2 * fx).max(1) as u32, ((p.rect.bottom - p.rect.top) - fy).max(1) as u32)
}

/// `LOOKER_DPI` (dev): draws at this DPI whatever the monitor's, e.g. 192 for a small window at 2x (Store
/// screenshots).
pub fn dpi_override() -> Option<u32> {
    std::env::var("LOOKER_DPI").ok()?.parse().ok()
}

/// The saved window placement when it is still on a connected monitor, else the default window.
pub fn initial_placement(settings: &Settings) -> Placement {
    Placement { ui: settings.ui_scale, ..monitor_placement(settings) }
}

fn monitor_placement(settings: &Settings) -> Placement {
    if let Some(w) = settings.window.filter(|_| settings.remember_window) {
        let rect = RECT { left: w.left, top: w.top, right: w.right, bottom: w.bottom };
        unsafe {
            let mon = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
            if !mon.is_invalid() && can_reach(&rect) {
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(mon, &mut mi);
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                return Placement { rect, dpi: dpi_override().unwrap_or(dx), maximized: w.maximized, work: mi.rcWork, ui: 1.0 };
            }
        }
    }
    default_placement()
}

/// A window left at `r` can be used: a fair size, and enough of its title bar on a monitor to move it by (one was off
/// past the edge, or on a monitor since unplugged).
fn can_reach(r: &RECT) -> bool {
    let bar = RECT { bottom: r.top + 40, ..*r };
    unsafe {
        let mon = MonitorFromRect(&bar, MONITOR_DEFAULTTONULL);
        if mon.is_invalid() {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        bar_in(&bar, &mi.rcWork) && r.bottom - r.top >= 200
    }
}

/// Enough of a title bar at `bar` is inside `work`.
fn bar_in(bar: &RECT, work: &RECT) -> bool {
    let wide = bar.right.min(work.right) - bar.left.max(work.left);
    let tall = bar.bottom.min(work.bottom) - bar.top.max(work.top);
    wide >= 160 && tall >= 20
}

/// Default window: 1200 × 800 DIPs centred on the primary monitor's work area.
fn default_placement() -> Placement {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let dx = dpi_override().unwrap_or(dx);
        let s = dx as f32 / 96.0;
        let (fx, fy) = frame_px(dx);
        let work = mi.rcWork;
        let ww = work.right - work.left;
        let wh = work.bottom - work.top;
        let w = ((DEFAULT_W * s) as i32 + 2 * fx).min(ww * 9 / 10);
        let h = ((DEFAULT_H * s) as i32 + fy).min(wh * 9 / 10);
        let x = work.left + (ww - w) / 2;
        let y = work.top + (wh - h) / 2;
        Placement { rect: RECT { left: x, top: y, right: x + w, bottom: y + h }, dpi: dx, maximized: false, work, ui: 1.0 }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn format_bytes(b: u64) -> String {
    if b >= 1 << 40 {
        format!("{:.2} TB", b as f64 / (1u64 << 40) as f64)
    } else if b >= 1 << 30 {
        format!("{:.2} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else if b >= 1 << 10 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// UTC FILETIME → the user's short date + short time, like .NET's `{0:g}`.
fn format_time(ft: FILETIME) -> String {
    unsafe {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        format_local(&local)
    }
}

/// How the explorer's date columns read: the date, the time, a two-digit year, leading zeros in the date, times
/// aligned, 24-hour times (bits 1, 2, 4, 8, 16, 32).
static DATE_COLUMNS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(3 | 8 | 16);

/// What pads a one-digit hour when times are aligned: a figure space, as wide as a digit in the list's tabular
/// figures, so " 4:55 PM" lines up under "11:55 PM" without a zero (VEIL Transient's).
const HOUR_PAD: char = '\u{2007}';

pub(super) fn set_date_columns(s: &settings::Settings) {
    let bits = s.date_show_date as u8 | (s.date_show_time as u8) << 1 | (s.date_two_digit_year as u8) << 2 | (s.date_pad as u8) << 3 | (s.date_align as u8) << 4 | (s.date_24h as u8) << 5;
    DATE_COLUMNS.store(bits, std::sync::atomic::Ordering::Relaxed);
}

/// A short-time picture in 24-hour form: its hours as H, its AM/PM marker (t's) and the space before it gone
/// ("h:mm tt" to "H:mm", "tt hh:mm" to "HH:mm"); quoted text is kept.
fn time_picture_24h(picture: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for c in picture.chars() {
        match c {
            '\'' => {
                quoted = !quoted;
                out.push(c);
            }
            'h' if !quoted => out.push('H'),
            't' if !quoted => {}
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
#[test]
fn time_pictures_go_24_hour() {
    assert_eq!(time_picture_24h("h:mm tt"), "H:mm");
    assert_eq!(time_picture_24h("tt hh:mm"), "HH:mm");
    assert_eq!(time_picture_24h("HH:mm"), "HH:mm");
    assert_eq!(time_picture_24h("H.mm' Uhr'"), "H.mm' Uhr'");
}

/// A time as the locale writes it, a one-digit hour padded to line up with two (`HOUR_PAD`).
fn align_time(t: String) -> String {
    let mut cs = t.chars();
    match (cs.next(), cs.next()) {
        (Some(a), Some(b)) if a.is_ascii_digit() && !b.is_ascii_digit() => format!("{HOUR_PAD}{t}"),
        _ => t,
    }
}

#[cfg(test)]
#[test]
fn one_digit_hours_line_up() {
    assert_eq!(align_time("4:55 PM".into()), "\u{2007}4:55 PM");
    assert_eq!(align_time("11:55 PM".into()), "11:55 PM");
    assert_eq!(align_time("09:05".into()), "09:05");
    assert_eq!(align_time("9:05".into()), "\u{2007}9:05");
}

#[cfg(test)]
#[test]
fn date_pictures_pad_and_shorten() {
    assert_eq!(date_picture("d/M/yyyy", true, false), "dd/MM/yyyy");
    assert_eq!(date_picture("d/M/yyyy", true, true), "dd/MM/yy");
    assert_eq!(date_picture("dd-MMM-yy", true, false), "dd-MMM-yy");
    assert_eq!(date_picture("M/d/yyyy", false, false), "M/d/yyyy");
    assert_eq!(date_picture("yyyy-MM-dd", true, true), "yy-MM-dd");
}

/// A short-date picture with its day and month padded to two digits ("d/M/yyyy" to "dd/MM/yyyy"), and its year
/// cut to two if `yy`.
fn date_picture(picture: &str, pad: bool, yy: bool) -> String {
    let mut out = String::new();
    let cs: Vec<char> = picture.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let mut n = 1;
        while i + n < cs.len() && cs[i + n] == c {
            n += 1;
        }
        let run: String = std::iter::repeat_n(c, n).collect();
        out += &match (c, n) {
            ('d' | 'M', 1) if pad => std::iter::repeat_n(c, 2).collect(),
            ('y', 4) if yy => "yy".to_string(),
            _ => run,
        };
        i += n;
    }
    out
}

/// A local time as the explorer's date columns show it: the user's short date (its year cut to two digits if
/// asked) and short time, either left out if asked (never both: then the date).
fn format_column(local: &SYSTEMTIME) -> String {
    let bits = DATE_COLUMNS.load(std::sync::atomic::Ordering::Relaxed);
    let (time, yy, pad, align) = (bits & 2 != 0, bits & 4 != 0, bits & 8 != 0, bits & 16 != 0);
    let date = bits & 1 != 0 || !time;
    unsafe {
        let mut out = Vec::new();
        if date {
            // The locale's short-date picture, its day and month padded (01/01) and its year cut
            // to two digits if asked (Windows' own pictures use d's, M's and y's).
            let mut pic = [0u16; 80];
            let pn = if yy || pad { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTDATE, Some(&mut pic)) } else { 0 };
            let picture = (pn > 1).then(|| date_picture(&String::from_utf16_lossy(&pic[..(pn - 1) as usize]), pad, yy));
            let picture_w = picture.map(|p| HSTRING::from(p.as_str()));
            let mut d = [0u16; 64];
            let flags = if picture_w.is_some() { Default::default() } else { DATE_SHORTDATE };
            let fmt = picture_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
            let dn = GetDateFormatEx(PCWSTR::null(), flags, Some(local), fmt, Some(&mut d), PCWSTR::null());
            out.push(String::from_utf16_lossy(&d[..(dn.max(1) - 1) as usize]));
        }
        if time {
            // 24-hour times: the locale's short-time picture with its hours as H and no AM/PM.
            let mut pic = [0u16; 80];
            let pn = if bits & 32 != 0 { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut pic)) } else { 0 };
            let picture_w = (pn > 1).then(|| HSTRING::from(time_picture_24h(&String::from_utf16_lossy(&pic[..(pn - 1) as usize])).as_str()));
            let fmt = picture_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
            let flags = if picture_w.is_some() { Default::default() } else { TIME_NOSECONDS };
            let mut t = [0u16; 64];
            let tn = GetTimeFormatEx(PCWSTR::null(), flags, Some(local), fmt, Some(&mut t));
            let s = String::from_utf16_lossy(&t[..(tn.max(1) - 1) as usize]);
            out.push(if align { align_time(s) } else { s });
        }
        out.join(" ")
    }
}

thread_local! {
    /// `format_column_time`'s texts by minute and `DATE_COLUMNS` (each was two locale reads and two format calls,
    /// for every date cell of every row drawn, every frame). Emptied on a locale, time zone or clock change
    /// (`forget_date_texts`), and past 8192.
    static DATE_TEXTS: std::cell::RefCell<std::collections::HashMap<(u64, u8), String>> = Default::default();
}

/// The date columns' texts are made again (WM_SETTINGCHANGE, WM_TIMECHANGE).
pub(super) fn forget_date_texts() {
    DATE_TEXTS.with(|d| d.borrow_mut().clear());
}

/// A FILETIME as the explorer's date columns show it (`format_column`). They show minutes at most, so one text
/// stands for each minute.
fn format_column_time(ft: FILETIME) -> String {
    let key = (((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) / 600_000_000, DATE_COLUMNS.load(std::sync::atomic::Ordering::Relaxed));
    if let Some(s) = DATE_TEXTS.with(|d| d.borrow().get(&key).cloned()) {
        return s;
    }
    let s = format_column_time_now(ft);
    DATE_TEXTS.with(|d| {
        let mut d = d.borrow_mut();
        if d.len() >= 8192 {
            d.clear();
        }
        d.insert(key, s.clone());
    });
    s
}

fn format_column_time_now(ft: FILETIME) -> String {
    unsafe {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        format_column(&local)
    }
}

/// A local time in the user's short date + short time format.
fn format_local(local: &SYSTEMTIME) -> String {
    unsafe {
        let local = *local;
        let mut d = [0u16; 64];
        let mut t = [0u16; 64];
        let dn = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let tn = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut t));
        let ds = String::from_utf16_lossy(&d[..(dn.max(1) - 1) as usize]);
        let ts = String::from_utf16_lossy(&t[..(tn.max(1) - 1) as usize]);
        format!("{ds} {ts}")
    }
}

pub struct App {
    hwnd: HWND,
    /// A Looker View window (multi.rs): only the viewer, with the explorer card beside the photo; no browse mode.
    view_only: bool,
    /// An archive window (app/archive/window.rs): a viewer window for that one archive, with its own toolbar, folders and
    /// list, and none of the viewer's panels.
    archive_only: bool,
    /// The theme this window draws in (`window_theme` as `apply_theme` last put it in use): set as the process's
    /// whenever this window handles a message or draws, since windows can differ (a viewer window's own theme).
    theme_now: crate::theme::ThemeId,
    gfx: Option<Gfx>,
    /// Inside a drag or resize of the window (WM_ENTERSIZEMOVE until WM_EXITSIZEMOVE): its monitor is checked as
    /// it ends, not on every move.
    size_moving: bool,
    /// The monitor `check_colour` last drew for (its handle as an integer), so a move that lands on another one
    /// without a drag (Win+Shift+arrow, Snap from the keyboard, another app) checks again.
    colour_monitor: isize,
    dpi: u32,
    client_w: u32,
    client_h: u32,
    active: bool,
    maximized: bool,
    fullscreen: Option<WINDOWPLACEMENT>,

    viewer: Viewer,
    settings: Settings,
    /// The window rect while restored (not maximized, minimized or fullscreen): what is saved on close.
    normal_rect: RECT,
    info: Option<FileInfo>,
    view: View,
    first_image_traced: bool,
    /// A Looker View window asked for by a row's double-click, opening once its burst has shown (`viewer_open_due`).
    viewer_due: Option<(PathBuf, std::time::Instant)>,
    /// A theme change fading in, since when (app/page.rs `apply_theme`, `chrome.rs` `render`).
    theme_fade: Option<std::time::Instant>,
    /// A page switch's fade (Settings' sections, the preset pages): when it was made, the frame before it kept
    /// (`begin_switch_fade`); its page's column lays that frame over itself fading out (`motion::switch_out`).
    switch_fade: Option<std::time::Instant>,

    hits: ui::Hits<Hit>,
    fades: ui::Fades<Hit>,
    menu: Option<(menus::MenuKind, ui::Menu<menus::Action>)>,
    /// Windows' own rows in the explorer's menus (`shellitems.rs`).
    shell: shellitems::ShellRows,
    /// Whether folders open in Looker (`folderhandler.rs`), as last read or as asked for while it's being changed.
    /// Menus closing (`retire_menu`), drawn until they've shrunk away.
    menus_out: Vec<ui::Menu<menus::Action>>,
    /// The menus' own window, so they can reach past this one's edges (app/menupopup.rs), and whether it failed.
    menu_popup: Option<menupopup::MenuPopup>,
    menu_popup_failed: bool,
    /// The text editor's documents, one a tab (texttabs.rs, textview.rs).
    text: texttabs::TextDocs,
    /// The printer and paper last picked (Print, Page setup): the dialogs' DEVMODE and DEVNAMES.
    print_devmode: (HGLOBAL, HGLOBAL),
    /// Screen readers' view of the text editor (uia.rs), made the first time one asks.
    uia: Option<uia::Uia>,
    /// State the drawing noted for the reader this frame, and which hit each published node is (a11y.rs).
    a11y_marks: Vec<(Hit, a11y::Mark)>,
    /// When a frame last recorded for a reader (`a11y_recording`).
    a11y_at: Option<std::time::Instant>,
    /// Edit mode, while it's up.
    edit: Option<edit::Edit>,
    /// The explorer's Edit on a file not yet up: edit mode starts once it's decoded (`edit_when_up`).
    edit_pending: Option<edit::EditPending>,
    /// The file a Looker View window's title names (`file_title`).
    title_path: PathBuf,
    /// Edits being pasted onto photos and saved (app/batchedit.rs).
    pasting: Option<extract::Extracting>,
    a11y_hits: Vec<(i32, Hit)>,
    /// The hit whose tooltip is showing (after `ui::TOOLTIP_DELAY_MS` of hovering it).
    tooltip: Option<Hit>,
    dialog: Option<(actions::DialogKind, ui::Dialog<actions::Choice>)>,
    /// The dialog just answered, fading out (drawn, never pressed).
    dialog_closing: Option<ui::Dialog<actions::Choice>>,
    /// The darkness behind Settings, dialogs and the command palette (app/dim.rs).
    dim: dim::Dim,
    /// Where the title bar's icon button was last drawn.
    title_logo: D2D_RECT_F,
    toast: Option<ui::Toast>,
    /// The DVD being ripped (app/rip.rs).
    ripping: Option<extract::Extracting>,
    /// Archives being extracted from the explorer's menu (app/extract.rs).
    extracting: Option<extract::Extracting>,
    /// A batch rename window's page (app/batchrename.rs): always there in one, never in any other window.
    batch: Option<batchrename::BatchRename>,
    /// This is a batch rename window: the explorer window whose picked items it renames.
    rename_owner: Option<HWND>,
    /// This is a zip or unzip's own window (app/jobwindow.rs).
    job: Option<jobwindow::JobWindow>,
    /// Closed, the last window, and hidden until the files being changed are done (multi.rs `finish_first`).
    leaving: bool,
    /// An explorer window with a batch rename window: what its picked items were when last sent there.
    rename_sent: u64,
    /// A preset's row held in a preset page's sidebar, maybe being dragged to another place (`presets.rs`).
    preset_drag: Option<presets::PresetDrag>,
    /// The presets' own scroll (one page of them shows at a time).
    preset_scroll: presets::PresetScroll,
    /// The command palette (app/palette.rs), while open.
    palette: Option<palette::Palette>,
    /// The palette just closed, fading out (drawn, never pressed).
    palette_closing: Option<(palette::Palette, std::time::Instant)>,
    /// The palette's glass (made on first use), and whether that failed (it's a plain card then).
    lens: Option<crate::lens::Lens>,
    lens_failed: bool,
    /// The graphics device is gone and another is on its way (`gpu_gone`); when it last went, and how many times
    /// within a minute of each other.
    gpu_recovering: bool,
    gpu_lost_at: Option<std::time::Instant>,
    gpu_losses: u32,
    gpu_watch: Option<gfx::LostWatch>,
    /// The other window a tab dragged out of this one is over (app/tabmove.rs).
    tab_out_target: Option<isize>,
    /// A tab dragged here from another window: the pointer (client DIPs) and how far into the tab it holds it.
    tab_guest: Option<(f32, f32, f32)>,
    /// A dragged tab's card outside this window (app/dragghost.rs).
    drag_ghost: Option<dragghost::DragGhost>,
    /// Clockwise quarter turns of the unsaved rotation preview.
    turns: u8,
    /// `turns` for the photo still on its way (its tab came from another pane or window).
    turn_next: u8,
    /// `turns` went with its tab to another pane or window (`drop_given_turn`).
    turn_gone: bool,
    /// The file its rotation is being saved into.
    rotating: Option<PathBuf>,
    /// The rotation was saved: keep the preview until the re-decoded file's first frame lands.
    rotation_saved: bool,
    /// A drag-select in a text box, from this caret position.
    text_drag: Option<usize>,
    /// Where the text box caret was last drawn (DIPs): the IME composition window goes there.
    caret_rect: Option<D2D_RECT_F>,
    info_card: info::Card,
    strip: strip::Strip,
    thumbs: strip::Thumbs,
    explorer: explorer::Explorer,
    /// The other explorer panes, when there are several (panes.rs).
    dual: Option<panes::Dual>,
    /// The pane without the keys is drawing (`draw_other_pane`): its front tab has no accent wash.
    drawing_other: bool,
    /// The other pane's preview is swapped in (app/previews.rs): its band has no info card or strip beside it.
    other_band: bool,
    /// Another window's work on files made this one stop watching a folder (`multi::PathNews`).
    let_go: bool,
    /// The panes came back from a save made with the second pane's keys: it gets them once the first pane has
    /// listed its place (`restore_dual`; sooner, the tabs would be saved with the first pane nowhere).
    focus_second: Option<u64>,
    /// A dragged tab's drop targets (panes.rs).
    tab_drop: panes::TabDropUi,
    /// "Open folder": show this folder's first image once its listing lands.
    pending_folder: Option<PathBuf>,
    /// A dropped file Looker can't open: once `pending_folder` (its folder) lands, it covers the photo there.
    pending_cover: Option<PathBuf>,
    /// Keeps the open folder's listing (navigation, strip, counter) live.
    folder_watch: Option<(PathBuf, crate::explorer::Watcher)>,
    /// When the first change to it not listed yet came (`TIMER_FOLDER`, every preview's).
    folder_change_due: Option<std::time::Instant>,
    landing: landing::Landing,
    /// Looker View's home page: the recent files (app/home.rs).
    home: home::Home,
    /// The window's icon, the place's (taskicon.rs).
    task_icon: taskicon::TaskIcon,
    /// `TIMER_RESORT` is set (`resort_soon`), and how long the last sort-and-filter pass of streamed rows took.
    resort_timer: bool,
    resort_cost: std::time::Duration,
    /// Something asked for a frame (`invalidate`) since the last one was drawn.
    frame_asked: std::cell::Cell<bool>,
    /// Only a playing video asked for the next frame (`invalidate_for_video`): WM_PAINT may wait out a vsync
    /// instead while its next picture isn't due.
    video_frame: std::cell::Cell<bool>,
    /// Sound playing alone: where its playhead was drawn (µs) and how many µs move it a device pixel on the
    /// waveform (`audio_due`), so its frames come as it moves a pixel or its clock a second, not every vsync.
    audio_pace: std::cell::Cell<Option<(i64, f64)>>,
    /// The Size column's shine and pops (foldersizes.rs).
    size_fx: foldersizes::SizeFx,
    /// The Settings card, while open or fading away.
    page: Option<page::Page>,
    /// The welcome (welcome.rs), while it shows or fades away.
    welcome: Option<welcome::Welcome>,
    /// The distortion wave playing (app/wave.rs), its GPU pass (made on first use), and whether that failed.
    wave: Option<wave::Wave>,
    /// A wave still running when one that changes the screen took over (app/wave.rs `start_wave`): drawn once more,
    /// in the frame the new one copies, so it's carried off with the rest.
    wave_prev: Option<wave::Wave>,
    wave_gpu: Option<crate::wave::Gpu>,
    wave_failed: bool,
    /// How many times Looker had been reset when the window opened: after another, closing it must not save its
    /// placement again.
    resets: u32,
    /// Wheel travel not yet turned into a step (wheel navigation on a fine-grained wheel).
    wheel_acc: f64,
    /// The volume the wheel has turned by short of a whole percent (`App::volume_wheel`).
    volume_acc: f32,
    slideshow: slideshow::Slideshow,
    /// The info card, the explorer card and the strip sliding in and out.
    slides: Slides,
    /// Clean view (`clean.rs`): a click on the photo put the UI away; and the UI's opacity easing to match.
    clean_view: bool,
    clean_fade: crate::motion::Ease<1>,
    /// The text size and the spacing as drawn, easing to the setting (`step_text_scale`).
    text_ease: crate::motion::Ease<2>,
    /// The text size and spacing the window was last laid out for.
    text_laid: Option<[f32; 2]>,
    /// This frame's value of `clean_fade`: 1 the UI shown, 0 gone.
    clean_k: f32,
    /// For the file that failed to display: the Windows extension it needs, if that is why (worked out once).
    missing_extension: Option<(PathBuf, Option<crate::store::Extension>)>,
    /// What the Store last said about updates (the Settings page's Updates block, the toolbar dot).
    update: crate::store::UpdateStatus,
    /// Covering the photo while the explorer's cursor is on a file Looker can't show.
    placeholder: Option<Placeholder>,
    /// The 3D model on screen, while the current file is one.
    model: Option<model::ModelView>,
    video: Option<video::VideoView>,
    /// The current photo's motion part (a motion photo's video), once looked for; when a press began that may be a
    /// hold that plays it; whether the one playing was started by a hold (and stops when the button comes up).
    motion: Option<motionphoto::MotionPhoto>,
    motion_hold: Option<std::time::Instant>,
    motion_held: bool,
    /// A motion photo in video mode (the pill grown into the video bar), or on its way back.
    motion_open: bool,
    /// The pill growing into the bar (1) or back (0): from, to, and when it set off (None: at `to`).
    motion_morph: (f32, f32, Option<std::time::Instant>),
    /// An audio file's view (cover, waveform), while one is up.
    audio_view: Option<audio::AudioView>,
    /// An archive's view (what's inside), while one is up.
    archive: Option<archive::ArchiveView>,
    /// The playing video on the taskbar button and in Windows' media controls (media.rs).
    media: crate::media::Media,
    /// The Custom accent's colour picker, open over the Settings card.
    accent_picker: Option<accent::AccentPicker>,
    /// When the pointer last moved: a playing video's bar fades a moment after.
    video_moved: std::time::Instant,
    /// The slideshow's dissolve from the previous image, while it runs.
    fade: Option<slideshow::Fade>,
    /// What the viewport drew last (the bitmap, where, and whether it is SDR: `Gfx::draw_photo`), for the
    /// dissolve to start from.
    last_drawn: Option<(ID2D1Bitmap1, D2D_RECT_F, bool)>,
    /// The files shown, for the mouse's Back and Forward buttons.
    trail: crate::trail::Trail,
    /// `open_window` has set the window up (its place, layout, welcome): until then `render` draws nothing. A frame
    /// drawn earlier (the frame change's WM_SIZE) laid out a half-made window, the explorer card 438 wide, and its
    /// fades started there: the sidebar began folded and slid open over the first frames shown (2026-11-21).
    ready: bool,
    /// The page of a document the bar points at (zero-based).
    pdf_page: usize,
    renderer: crate::pages::Renderer,
    /// The render thread has a wish list (so an empty one is sent once, to cancel it).
    pages_wanted: bool,
    page_failed: document::FailedPages,
    /// Text selected on a document's pages (app/doctext.rs); each preview has its own.
    doc_sel: doctext::DocSel,
    /// The toolbar's page count turned into a box to type a page number in (document.rs).
    page_entry: Option<document::PageEntry>,
    /// A document's scrollbar thumb held: where on the thumb it was taken (DIPs from its top).
    doc_thumb: Option<f32>,
    /// The small pages down a document's left (app/pagemap.rs).
    page_map: pagemap::PageMap,
    /// Ctrl+F's find bar over a document's pages (app/docfind.rs).
    doc_find: Option<docfind::DocFind>,
    /// An Excel workbook's view (app/sheetview.rs).
    sheet: Option<sheetview::SheetView>,
    /// Pages' text (a PDF's through PDFium, a Word document's from its layout), read off the UI thread.
    doc_reader: crate::doctext::Reader,
    doc_texts: crate::doctext::Cache,
    icon: Option<ID2D1Bitmap1>,
    icon_pixels: Option<Decoded>,
    /// The accent `icon` was tinted to (`draw_title` tints it again when the accent changes).
    icon_tint: u32,
    mouse: (f32, f32),
    /// Where the left button went down (a click on a video plays it; a drag pans).
    press_at: (f32, f32),
    tracking: bool,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// A toolbar button an arrow key stands for, drawn pressed as if clicked (Looker View's Previous/Next):
    /// since when, and whether the key is up yet. Pressed while held and `KEY_PRESS_MS` at least.
    key_press: Option<(Tool, std::time::Instant, bool)>,
    /// The toolbar shapes (every window's and band's) given in-window acrylic this frame (`frost_toolbar`): their
    /// buttons draw see-through over it.
    toolbar_frost: Vec<D2D_RECT_F>,
    /// The title last given the window (`sync_title`), so a frame needn't ask Windows for it.
    title_shown: String,
    /// The status row as last fitted, and what it was fitted for (`status_row`).
    status_fit: std::cell::RefCell<Option<(chrome::StatusKey, chrome::StatusRow)>>,
    /// The filter menu's search box (`Entry::Field`), and how many of the folder's types its Type list shows
    /// (`explorer::TYPES_STEP` at a time, Show more for the rest). Both start afresh as it opens.
    /// Boxed: the caret's effects are keyed by the box's address, which must hold while it's taken out to draw.
    filter_field: Option<Box<crate::ui::TextField>>,
    filter_pop: filterhistory::FilterPop,
    filter_types_shown: usize,
    /// The types its rows stand for (`Action::FilterTerm`), as it was last made.
    filter_type_keys: std::cell::RefCell<Vec<String>>,
    drag: Option<(f32, f32)>,
    /// A right-button press on a 3D model: where the pointer was, and whether it has moved far enough to be a
    /// pan (no context menu on release).
    pan_drag: Option<(f32, f32, bool)>,
    /// A press on the toolbar's zoom level: where the pointer last was, and whether it has moved far enough to
    /// zoom (dragging right zooms in, left out; no fit/100 % click on release).
    zoom_scrub: Option<(f32, bool)>,
    /// A drag on the text size stepper's number: where it began, and the size then.
    text_size_drag: Option<(f32, f32)>,
    /// The folder of the last file another app had Looker select, and when (`reveal_from_shell`).
    shell_select: Option<(PathBuf, std::time::Instant)>,
    /// The file shown that was gone at the last listing, waited for a moment (`on_listed`).
    gone_wait: Option<PathBuf>,
    /// The key going down is held (its message repeats).
    key_held: bool,
    /// What the last left click (or press) was on, and the middle button's press.
    click_on: Option<Hit>,
    middle_on: Option<Hit>,
    /// The left button is coming up: its ReleaseCapture isn't something else taking the mouse.
    letting_go: bool,
    /// The right button's press only stopped a drag: its release does nothing.
    right_stopped: bool,
    /// Wheel movement towards the next notch, for what goes a step a notch.
    notch_acc: f64,
    /// The interface size stepper's number held: where (device pixels) and the size then.
    ui_scale_drag: Option<(f32, f32)>,
    /// The spacing's number dragged: where the press began, and the spacing then.
    spacing_drag: Option<(f32, f32)>,
    /// Sort's and Filter's words' widths, measured at the start of each frame (`drop_w`).
    drop_text_w: [f32; 2],
    /// File, Edit and View's widths, as the last frame measured them.
    text_menu_w: [f32; 3],
    /// The slideshow stepper's number held: where, and the seconds then.
    slide_drag: Option<(f32, u32)>,
    /// The same for the wheel's volume step (`Hit::VolumeStep(2)`).
    volume_step_drag: Option<(f32, u32)>,
    /// The same for a scroll speed (`Hit::ScrollStep(which, 2)`), which one first.
    scroll_step_drag: Option<(u8, f32, u32)>,
    /// When a touchpad last scrolled (`touchpad::sent_wheel`).
    pad_scrolled: Option<std::time::Instant>,
    cap_hover: Option<Caption>,
    cap_pressed: Option<Caption>,
}

impl App {
    /// Device pixels per DIP: the monitor's DPI and the interface size together.
    fn scale(&self) -> f32 {
        self.ui_dpi() / 96.0
    }

    /// The DPI everything is drawn at: the monitor's times the interface size.
    fn ui_dpi(&self) -> f32 {
        self.dpi as f32 * self.settings.ui_scale
    }
    fn size_dip(&self) -> (f32, f32) {
        (self.client_w as f32 / self.scale(), self.client_h as f32 / self.scale())
    }
    fn current_path(&self) -> Option<&Path> {
        self.viewer.current.as_ref().map(|(p, _)| p.as_path())
    }

    /// Whether the file showing may be opened in Looker's own process too (its 3D mesh; players read in hosts' sessions
    /// and only refuse a file that crashed one): Some(true)
    /// once its still came back from a decode host, whatever it said (or decodes run in Looker anyway), Some(false)
    /// when it crashed or hung the host, None while the still is on its way. The host's read is the canary
    /// (decodehost.rs).
    pub(super) fn host_vouches(&self) -> Option<bool> {
        let (path, stamp) = self.viewer.current.as_ref()?;
        if crate::decodehost::crashed(path, *stamp).is_some() {
            return Some(false);
        }
        if !crate::decodehost::active() || self.viewer.current_entry().is_some() || self.viewer.error.is_some() {
            return Some(true);
        }
        None
    }

    /// A drag on a video moves the window (videos only) when there's nothing to pan: at fit,
    /// not in fullscreen.
    pub(super) fn drag_moves_window(&self) -> bool {
        self.fullscreen.is_none() && self.video_shown() && self.view.at_fit_position()
    }

    /// How far (DIPs, across plus down) a press on the video may move and still be a click that plays or pauses:
    /// where a drag would move the window it takes a real pull (a click that wobbled a few
    /// pixels moved the window instead of pausing).
    pub(super) fn click_slop(&self) -> f32 {
        if self.drag_moves_window() || self.video_holds_still() { 14.0 } else { 4.0 }
    }

    /// A video at fit in full screen: a drag neither moves the window (there's none to move) nor pans it
    /// (it slid the video about). Zoomed in, it pans as a photo does.
    pub(super) fn video_holds_still(&self) -> bool {
        self.fullscreen.is_some() && self.video_shown() && self.view.at_fit_position()
    }

    /// The photo is on screen to zoom and pan: there is one, and no file Looker can't open covers it.
    pub(super) fn photo_up(&self) -> bool {
        self.view.has_content() && self.placeholder.is_none() && !(self.viewer.shown.is_none() && (self.viewer.error.is_some() || self.viewer.loading()))
    }

    /// What the file actions (rename, delete, copy path, reveal) act on: the file covering the photo, else the
    /// photo.
    fn target_path(&self) -> Option<PathBuf> {
        self.placeholder.as_ref().map(|p| p.path.clone()).or_else(|| self.current_path().map(Path::to_path_buf))
    }

    // --- Images -------------------------------------------------------------------------------------

    /// The device-pixel box a fit decode targets.
    fn fit_box(&self) -> (u32, u32) {
        let v = self.image_area();
        let s = self.scale();
        (((v.right - v.left) * s).ceil().max(1.0) as u32, ((v.bottom - v.top) * s).ceil().max(1.0) as u32)
    }

    /// Applies what a viewer call says: a new image resets the zoom (and may want a sharper decode).
    fn apply(&mut self, out: Outcome) {
        if let Some((nw, nh)) = out.reset_view {
            self.image_swapped();
            if self.rotation_saved {
                // The saved file's first frame: it carries the rotation itself now.
                self.turns = 0;
                self.rotation_saved = false;
            }
            if self.turn_next != 0 {
                self.turns = std::mem::take(&mut self.turn_next);
            }
            self.reset_view(nw, nh);
            self.schedule_upgrade();
        } else if out.sharpen {
            self.schedule_upgrade();
        }
        if out.redraw {
            self.invalidate();
        }
    }

    /// The current file's size and times, from the file system (after a navigation, or a save into it).
    fn read_file_info(&mut self) {
        let Some(path) = self.current_path() else { return };
        self.info = crate::reach::ask(path, |p| std::fs::metadata(p).ok()).flatten().map(|m| {
            let ft = |t: u64| FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
            FileInfo { size: m.len(), modified: ft(m.last_write_time()), created: ft(m.creation_time()), accessed: ft(m.last_access_time()) }
        });
    }

    /// The current file's size and times from the folder listing (read with the directory, so no stat here), or
    /// from the file system when it isn't listed yet.
    fn listed_file_info(&mut self) {
        let ft = |t: u64| FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let listed = match (&self.viewer.listing, self.viewer.index, &self.viewer.current) {
            (Some(l), Some(i), Some((p, stamp))) => l.images.get(i).filter(|e| &e.path == p && e.stamp == *stamp),
            _ => None,
        };
        match listed {
            Some(e) => self.info = Some(FileInfo { size: e.size, modified: ft(e.stamp), created: ft(e.created), accessed: ft(e.accessed) }),
            None => self.read_file_info(),
        }
    }

    /// After every navigation: title, status-row file facts.
    fn current_changed(&mut self) {
        let Some(path) = self.current_path().map(Path::to_path_buf) else { return };
        // Opened again: its pages that couldn't be drawn are tried again.
        self.page_failed.forget(&path);
        self.listed_file_info();
        self.file_title(&path);
        // Looker View's home page lists it (browsing counts, not only explicit opens).
        self.note_recent(&path);
        self.trail.record(&path);
        self.update_restart();
        // Open with's apps for this type, found off the UI thread so the menu opens at once.
        crate::shellverbs::warm(&path);
        self.explorer_follow();
        self.sync_model();
        self.sync_video();
        self.invalidate();
    }

    /// The mouse's Back (`-1`) or Forward (`1`) button while viewing: the file shown before or after this one.
    pub(super) fn trail_step(&mut self, dir: isize) {
        if let Some(path) = self.trail.step(dir) {
            self.open_file(path);
        }
    }

    /// Leaving the current image drops its unsaved rotation preview (the previous image may stay on screen
    /// until the next one lands, so it goes back to its own orientation now).
    fn begin_navigation(&mut self) {
        self.placeholder = None;
        self.slideshow_navigating();
        self.rotation_saved = false;
        self.turn_next = 0;
        self.turn_gone = false;
        if self.turns != 0 {
            self.turns = 0;
            if let Some((nw, nh)) = self.viewer.shown.as_ref().map(|e| (e.native_w, e.native_h)) {
                self.reset_view(nw, nh);
            }
        }
    }

    fn show_path(&mut self, path: PathBuf) {
        self.begin_navigation();
        // (A share that doesn't answer: the folder's listing has the time, `Viewer::recheck`.)
        let stamp = crate::reach::ask(&path, crate::engine::stamp).unwrap_or(0);
        let out = self.viewer.show(path, stamp, self.gfx.as_ref());
        self.apply(out);
        self.current_changed();
    }

    /// The space the view fits the picture into: the photo's area, less an audio file's controls. (A video's are on
    /// its picture, out of its way while it plays.)
    pub(super) fn view_size(&self) -> (f64, f64) {
        let v = self.image_area();
        let (w, h) = (v.right - v.left, v.bottom - v.top);
        let audio = self.fullscreen.is_none() && self.placeholder.is_none() && self.current_path().is_some_and(|p| format::of_path(p) == format::Format::Audio);
        // The controls' band replaces the bottom pad (they keep their own margin off the status row).
        let h = if audio { h + self.preview_pad() } else { h };
        let room = if audio { video::bar_band(w).min(h * 0.4) } else { 0.0 };
        (w as f64, (h - room).max(1.0) as f64)
    }

    /// Fit a new image (or the current one, turned by the rotation preview).
    fn reset_view(&mut self, nw: u32, nh: u32) {
        let (vw, vh) = self.view_size();
        self.view.upscale = self.placeholder.is_none()
            && self.current_path().is_some_and(|p| format::of_path(p) == format::Format::Video);
        // A document opens on its first page: the strip is the content, the page the fit reference.
        if let Some(e) = self.viewer.shown.clone().filter(|e| e.layout.is_some()) {
            let l = e.layout.as_ref().unwrap();
            self.pdf_page = 0;
            self.view.reset(vw, vh, l.width, l.height, self.scale() as f64, Self::first_page_focus(&e));
            return;
        }
        let (nw, nh) = if self.turns & 1 == 1 { (nh, nw) } else { (nw, nh) };
        self.view.reset(vw, vh, nw as f64, nh as f64, self.scale() as f64, None);
    }

    /// Zoomed or resized past what the on-screen bitmap was decoded for: re-decode sharper, debounced.
    fn schedule_upgrade(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_UPGRADE, 160, None);
        }
    }

    fn upgrade(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_UPGRADE);
        }
        // The live view draws the model itself: no sharper still is needed.
        if self.model_active() {
            return;
        }
        let r = self.view.target_rect();
        // A bucket measures an image's long edge, or a document's longest page edge.
        let drawn = match self.current_doc() {
            Some(e) => {
                let l = e.layout.as_ref().unwrap();
                r.w / l.width * l.max_edge()
            }
            None => r.w.max(r.h),
        };
        let needed = (drawn * self.scale() as f64).ceil() as u32;
        let max = self.gfx.as_ref().map_or(16384, |g| g.max_bitmap_size());
        // Tiles past the biggest bitmap, up to ~1.5 GB of GPU memory: 400 MP, 200 under scRGB (half floats).
        let tile_cap = if self.gfx.as_ref().is_some_and(|g| g.space().is_scrgb()) { 200_000_000 } else { 400_000_000 };
        let out = self.viewer.upgrade(needed, max, tile_cap);
        self.apply(out);
    }

    fn on_decoded(&mut self) {
        let out = self.viewer.on_results(self.gfx.as_ref());
        self.apply(out);
        // A model's mesh waits for its still (`host_vouches`).
        self.sync_model();
    }

    fn step(&mut self, delta: isize) {
        // A phone's picture: the next one in the phone folder's list.
        if self.device_step(delta) {
            return;
        }
        // The strip listing every file: ←/→ go through the others too (the slideshow stays on photos).
        if !self.slideshow.stepping {
            self.sync_strip_filter();
            if let Some(cur) = self.strip_selected().filter(|_| self.strip_lists_all()) {
                let n = self.strip_len() as isize;
                if n >= 2 {
                    self.open_strip_item((((cur as isize + delta) % n) + n) as usize % n as usize);
                }
                return;
            }
        }
        if self.viewer.image_count() < 2 {
            return;
        }
        // The slideshow with a filter on: the next photo it lets through.
        self.sync_strip_filter();
        if let Some(cur) = self.strip_selected().filter(|_| self.slideshow.stepping && self.viewer_filtered()) {
            let n = self.strip_len() as isize;
            let next = (1..n).map(|k| ((cur as isize + delta * k) % n + n) % n).find_map(|i| self.strip_item(i as usize)?.3);
            if let Some(i) = next {
                self.go_to(i);
            }
            return;
        }
        self.begin_navigation();
        let out = self.viewer.step(delta, self.gfx.as_ref());
        self.apply(out);
        self.current_changed();
    }

    fn jump(&mut self, last: bool) {
        self.sync_strip_filter();
        if self.strip_lists_all() {
            let n = self.strip_len();
            if n > 0 {
                self.open_strip_item(if last { n - 1 } else { 0 });
            }
            return;
        }
        let n = self.viewer.image_count();
        if n == 0 {
            return;
        }
        self.go_to(if last { n - 1 } else { 0 });
    }

    /// Shows the folder's image at `i` (Home/End, a strip click).
    fn go_to(&mut self, i: usize) {
        if Some(i) != self.viewer.index && i < self.viewer.image_count() {
            self.begin_navigation();
            let out = self.viewer.show_index(i, self.gfx.as_ref());
            self.apply(out);
            self.current_changed();
        }
    }

    /// A folder's listing is this preview's: it's opening that folder, or showing a file in it.
    pub(super) fn wants_listing(&self, folder: &Path) -> bool {
        self.pending_folder.as_deref().is_some_and(|f| crate::explorer::same_path(f, folder))
            || self.viewer.listing.as_ref().is_some_and(|l| crate::explorer::same_path(&l.folder, folder))
            || self.viewer.current.as_ref().and_then(|(p, _)| p.parent()).is_some_and(|p| crate::explorer::same_path(p, folder))
    }

    fn on_listed(&mut self, mut listing: Listing) {
        // Sorted another way while it was being read.
        let sort = self.sort_for_folder(&listing.folder);
        if listing.sort != sort {
            listing.resort(sort);
        }
        crate::mediahost::want_for(listing.files().iter().filter(|f| f.supported).map(|f| f.path.as_path()));
        if self.pending_folder.as_deref().is_some_and(|f| crate::explorer::same_path(f, &listing.folder)) {
            // "Open folder": its first image becomes current, with the listing it came from.
            self.pending_folder = None;
            let cover = self.pending_cover.take();
            // Under a dropped file Looker can't open: the last image before it, so ←/→ go on from there.
            let under = cover
                .as_ref()
                .and_then(|c| listing.rank_of(c))
                .and_then(|r| listing.rank.iter().rposition(|&k| k < r))
                .unwrap_or(0);
            let Some(first) = listing.images.get(under).map(|e| e.path.clone()) else {
                match cover {
                    Some(c) => self.show_toast(&format!("Looker can't open {}", file_name(&c)), false),
                    None => self.show_toast("No images in this folder", false),
                }
                return;
            };
            self.viewer.close();
            self.show_path(first);
            self.viewer.set_listing(listing);
            if let Some(c) = cover {
                self.show_placeholder(c);
            }
            self.invalidate();
            return;
        }
        // A re-list after a change on disk: if the photo on screen is gone, show what slid into its place.
        let before = self.viewer.index;
        let folder = listing.folder.clone();
        // A share that dropped out for a moment: the photos listed before stay, not half of them.
        if listing.broken && self.viewer.listing.as_ref().is_some_and(|l| crate::explorer::same_path(&l.folder, &folder)) {
            return;
        }
        // With a filter on, what's shown for a photo that's gone is the next file it lets through.
        let gone = self.viewer.current.as_ref().map(|(p, _)| p.clone()).filter(|p| p.parent().is_some_and(|d| crate::explorer::same_path(d, &folder)) && listing.index_of(p).is_none());
        // Some apps save by deleting the file and writing it again: it gets a moment to come back.
        if let Some(p) = gone.as_ref().filter(|p| self.gone_wait.as_ref() != Some(p)) {
            self.gone_wait = Some(p.clone());
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_FOLDER, 400, None);
            }
            return;
        }
        self.gone_wait = None;
        let next = gone.and_then(|p| {
            self.sync_strip_filter();
            self.filtered_neighbour(&p, |q| listing.rank_of(q).is_some())
        });
        if self.viewer.set_listing(listing) {
            // (Its own rotation or edit being saved shows it itself.)
            if self.rotating.is_none() && self.edit.is_none() && self.viewer.recheck() {
                self.forget_exif();
                self.listed_file_info();
                self.model_rewritten();
            }
            if self.viewer.index.is_none() {
                let n = self.viewer.image_count();
                if n == 0 || matches!(next, Some(None)) {
                    self.folder_watch = None;
                    self.close_to_empty();
                    return;
                }
                let next = next.flatten();
                let to = next.as_ref().and_then(|(p, _)| self.viewer.listing.as_ref()?.index_of(p));
                if let Some(i) = to.or(before) {
                    self.viewer.index = None;
                    self.go_to(i.min(n - 1));
                }
                if let Some((file, false)) = next {
                    self.show_placeholder(file);
                }
            }
            if self.folder_watch.as_ref().is_none_or(|(f, _)| !crate::explorer::same_path(f, &folder)) {
                self.folder_watch = crate::explorer::Watcher::start(&folder, self.hwnd, crate::explorer::WM_FOLDER_CHANGED, false).map(|w| (folder, w));
            }
            self.invalidate();
        }
    }

    /// The open folder changed on disk: re-list it once the burst settles.
    fn refresh_folder(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_FOLDER);
        }
        if let Some(f) = self.viewer.listing.as_ref().map(|l| l.folder.clone()) {
            self.list_folder_async(f);
        }
    }

    fn list_folder_async(&self, folder: PathBuf) {
        let hwnd = self.hwnd.0 as isize;
        let sort = self.sort_for_folder(&folder);
        let showing = self.current_path().map(Path::to_path_buf);
        std::thread::Builder::new()
            .name("listing".into())
            .spawn(move || {
                let listing = folder::list(&folder, sort, showing.as_deref());
                crate::trace::mark(format!("folder listed: {} images of {} files", listing.images.len(), listing.total_files));
                let ptr = Box::into_raw(Box::new(listing));
                unsafe {
                    if PostMessageW(Some(HWND(hwnd as _)), WM_LISTED, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            })
            .ok();
    }

    /// Another launch handed its file over (single instance). A file opens in a Looker View window of its own, a new
    /// one each time (as the Store's Looker); a folder in the explorer.
    fn activated(&mut self, launch: crate::instance::Launch) {
        let path = match launch {
            crate::instance::Launch::File(p) => p,
            // A viewer window has no tabs to put it in: an explorer window of its own.
            crate::instance::Launch::Folder(f) if self.view_only || self.leaving => return self.new_window(Some(crate::explorer::Place::Folder(f))),
            crate::instance::Launch::Folder(f) => return self.open_as_explorer(Some(f), true),
            // Win+E, or Looker started again with nothing to open: a new window, as Explorer (multi.rs).
            crate::instance::Launch::Explorer => return self.new_window(Some(crate::explorer::Place::Computer)),
        };
        let Some(path) = path else { return self.new_window(None) };
        // (One on a share that doesn't answer yet opens, and says so itself.)
        if crate::reach::ask(&path, Path::is_file) != Some(false) {
            self.open_viewer_window(path);
        }
    }

    /// The window's title (and so the taskbar's) names the file a Looker View window shows. An explorer window's
    /// names its folder instead (`sync_title`), not the file its preview shows (both windows read
    /// "Render v1.mp4 - Looker" on the taskbar).
    /// The bar itself can show the whole path (`draw_title`); the taskbar keeps the name, which it would cut off.
    pub(super) fn file_title(&mut self, path: &Path) {
        if self.view_only {
            self.title_path = crate::tempfiles::shown(path);
            if self.archive_only {
                multi::set_archiver(self.hwnd, path);
            }
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(format!("{} - Looker", file_name(path))));
            }
        }
    }

    /// An explorer window's title: the place its explorer shows ("Looker" with none), set when it changes.
    pub(super) fn sync_title(&mut self) {
        self.sync_task_icon();
        if self.view_only {
            return;
        }
        let title = match &self.explorer.place {
            Some(p) => format!("{} - Looker", p.name()),
            None => "Looker".to_string(),
        };
        // Against the title last set, not Windows' (GetWindowTextW every frame).
        if self.title_shown != title {
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title.as_str()));
            }
            self.title_shown = title;
        }
    }

    /// A file is about to open from outside the viewer: menus, the Settings page and a slideshow give way.
    pub(super) fn make_way(&mut self) {
        self.close_menu();
        // (Subtitle styles with changes not saved stay up, with the question about them.)
        if !self.ask_style_close(false) {
            self.close_page_now();
        }
        self.stop_slideshow();
    }

    /// Files dropped on the window: a folder wins over loose files (it opens in the viewer at its first
    /// image), else the first file Looker can show, else the first file: its folder opens with that file's
    /// "can't open" cover over the photo before it. Ignored under a dialog, which is modal.
    fn dropped(&mut self, paths: Vec<PathBuf>) {
        if self.dialog.is_some() || self.welcome_covers() {
            return;
        }
        // An archive window takes files into its list (`archive_drop_at`); dropped anywhere else they open.
        if self.archive_only {
            match paths.iter().find(|p| p.is_dir()) {
                Some(folder) => self.open_folder_in_viewer_window(folder.clone()),
                None => {
                    if let Some(file) = paths.into_iter().find(|p| p.is_file() && format::is_supported(p)) {
                        self.open_viewer_window(file);
                    }
                }
            }
            return;
        }
        if let Some(folder) = paths.iter().find(|p| p.is_dir()) {
            self.make_way();
            self.open_folder(folder.clone());
        } else if let Some(file) = paths.iter().find(|p| p.is_file() && format::is_supported(p)) {
            self.make_way();
            self.open_asked(file.clone());
        } else if let Some(file) = paths.into_iter().find(|p| p.is_file()) {
            let Some(folder) = file.parent().map(Path::to_path_buf) else { return };
            self.make_way();
            self.open_folder(folder);
            self.pending_cover = Some(file);
        }
    }

    /// Opens a file asked for by name (a drop, the Open dialog, a recent one): here, or in a window of its own where an
    /// archive window comes in.
    pub(super) fn open_asked(&mut self, path: PathBuf) {
        if self.archive_only || multi::for_archive_window(&self.settings, &path) {
            return self.open_viewer_window(path);
        }
        self.open(path);
    }

    fn open(&mut self, path: PathBuf) {
        if self.archive_only {
            return self.open_viewer_window(path);
        }
        self.reopen_preview();
        self.viewer.close();
        if let Some(folder) = path.parent() {
            self.list_folder_async(folder.to_path_buf());
        }
        self.show_path(path);
    }

    /// The empty state: no file in the viewer, the photo's area bare, the explorer and its folder as they were.
    pub(super) fn close_to_empty(&mut self) {
        // A viewer window with nothing to show goes home (it closed before the home page came back, 3.1.44.0).
        if self.view_only {
            self.go_home();
            return;
        }
        self.stop_slideshow();
        self.begin_navigation();
        self.viewer.close();
        self.placeholder = None;
        self.info = None;
        self.view.clear();
        self.sync_model();
        self.sync_video();
        self.sync_title();
        // Nothing open: the explorer is what shows.
        if !self.settings.explorer_visible {
            self.toggle_explorer();
        }
        self.invalidate();
    }

    fn open_dialog(&mut self) {
        unsafe {
            let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
            let pattern = HSTRING::from(format::EXTENSIONS.iter().chain(format::UNREGISTERED).map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";"));
            let filters = [COMDLG_FILTERSPEC { pszName: w!("Images"), pszSpec: PCWSTR(pattern.as_ptr()) }];
            let _ = dlg.SetFileTypes(&filters);
            if dlg.Show(Some(self.hwnd)).is_err() {
                return;
            }
            let Ok(item) = dlg.GetResult() else { return };
            let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else { return };
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            self.open_asked(path);
        }
    }

    /// Ctrl+Shift+O / "Open a folder": pick a folder and show its first image.
    fn open_folder_dialog(&mut self) {
        if let Some(path) = self.choose_folder() {
            if self.archive_only {
                return self.open_folder_in_viewer_window(path);
            }
            self.open_folder(path);
        }
    }

    /// Windows' folder picker over this window: the folder picked (None: cancelled, or not on a drive).
    pub(super) fn choose_folder(&self) -> Option<PathBuf> {
        unsafe {
            let dlg = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(o) = dlg.GetOptions() {
                let _ = dlg.SetOptions(o | FOS_PICKFOLDERS);
            }
            dlg.Show(Some(self.hwnd)).ok()?;
            let item = dlg.GetResult().ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            Some(path).filter(|p| !p.as_os_str().is_empty())
        }
    }

    fn reveal(&self) {
        if let Some(path) = self.target_path() {
            self.reveal_path(&path);
        }
    }

    /// Opens Explorer on the item's folder with the item selected.
    fn reveal_path(&self, path: &Path) {
        // (A file opened from an archive: the archive.)
        let file = crate::tempfiles::outside(path);
        let path = HSTRING::from(file.as_os_str());
        // (On a thread: a share that doesn't answer held the window for 20 s.)
        let show = move || unsafe {
            // (While Looker is the folder handler, Windows' own way comes back here.)
            if !crate::fileops::is_shell_name(&file) && crate::folderhandler::enabled() && crate::explorerwin::reveal(&file) {
                return;
            }
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(&path, None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
                CoTaskMemFree(Some(pidl as _));
            }
            CoUninitialize();
        };
        let _ = std::thread::Builder::new().name("reveal".into()).spawn(show);
    }

    fn toggle_fullscreen(&mut self) {
        if self.archive_only {
            return;
        }
        unsafe {
            if let Some(wp) = self.fullscreen.take() {
                self.fullscreen_left();
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
                let _ = SetWindowPlacement(self.hwnd, &wp);
                let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
                self.apply_mica();
            } else {
                let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(self.hwnd, &mut wp);
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(mon, &mut mi);
                self.fullscreen = Some(wp);
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
                let mut r = mi.rcMonitor;
                // (One off every screen stays there.)
                if multi::test_run() && MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL).is_invalid() {
                    let _ = GetWindowRect(self.hwnd, &mut r);
                }
                // A test run's window stays at the bottom, never covering the screen in use.
                let (z, quiet) = if multi::test_run() { (HWND_BOTTOM, SWP_NOACTIVATE) } else { (HWND_TOP, SET_WINDOW_POS_FLAGS(0)) };
                let _ = SetWindowPos(self.hwnd, Some(z), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | quiet);
                self.apply_mica();
            }
        }
    }

    fn act(&mut self, t: Tool) {
        if !self.tool_enabled(t) {
            return;
        }
        match t {
            Tool::Previous => self.step(-1),
            Tool::Next => self.step(1),
            Tool::ZoomOut if self.model_active() => self.model_zoom(1.25),
            Tool::ZoomIn if self.model_active() => self.model_zoom(1.0 / 1.25),
            Tool::Fit if self.model_active() => self.model_reset(),
            Tool::ZoomOut => self.zoom_center(1.0 / 1.25),
            Tool::ZoomIn => self.zoom_center(1.25),
            Tool::Fit => {
                self.view.fit();
                self.after_zoom();
            }
            Tool::Zoom if self.model_active() => self.model_reset(),
            Tool::Zoom => self.status_zoom_click(),
            Tool::PagePrevious => self.turn_page(-1),
            Tool::PageNext => self.turn_page(1),
            Tool::Page => self.begin_page_entry(),
            Tool::More => self.toggle_more_menu(),
            Tool::Fullscreen => self.toggle_fullscreen(),
            Tool::Sort => self.toggle_sort_menu(),
            Tool::Filter => self.toolbar_filter_menu(),
            Tool::Rotate => self.rotate_preview(true),
            Tool::Edit => self.begin_edit(),
            Tool::SaveRotation => self.save_rotation(),
            Tool::Delete => self.confirm_delete(false),
            Tool::Info => self.toggle_info(),
            Tool::Strip => self.toggle_strip(),
            Tool::Explorer => self.toggle_explorer(),
            Tool::ClosePreview => self.toggle_preview(),
            Tool::Settings => self.run_action(menus::Action::OpenSettings),
            Tool::Home => self.go_home(),
        }
    }

    /// The pointer moved while pressed on the toolbar's zoom level: past a few DIPs it zooms about the middle,
    /// doubling every 100 DIPs to the right (a 3D model's camera the same way).
    pub(super) fn zoom_scrub_move(&mut self, x: f32) {
        let Some((last, moved)) = self.zoom_scrub else { return };
        if !moved && (x - self.press_at.0).abs() <= 3.0 {
            return;
        }
        let f = (((x - last) / 100.0) as f64).exp2();
        self.zoom_scrub = Some((x, true));
        if f == 1.0 {
            return;
        }
        if self.model_active() {
            self.model_zoom((1.0 / f) as f32);
        } else {
            self.zoom_center(f);
        }
    }

    fn zoom_center(&mut self, f: f64) {
        self.view.zoom_center(f);
        self.after_zoom();
    }

    /// A zoom gesture: re-decode sharper if needed. (No toast of the level: the toolbar shows it. 2026-11-13.)
    fn after_zoom(&mut self) {
        self.sync_page_to_view();
        self.schedule_upgrade();
        self.invalidate();
    }

    // --- Devices ------------------------------------------------------------------------------------

    fn start_gpu_device(&self) {
        let hwnd = self.hwnd.0 as isize;
        std::thread::Builder::new()
            .name("gpu-init".into())
            .spawn(move || match gfx::create_device(false) {
                Ok(dev) => {
                    send_device(hwnd, dev);
                }
                Err(e) => {
                    video::HW_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                    crate::trace::mark(format!("hardware device failed, staying on WARP: {e}"));
                }
            })
            .ok();
    }

    /// Whether the graphics device is gone (Windows takes it away when the driver resets or updates, often because of a
    /// game): the first to notice asks for another, and nothing draws until it's here (`on_gpu_ready`). Frames kept
    /// failing before, with what they asked for decoded again each time.
    fn gpu_gone(&mut self) -> bool {
        if self.gpu_recovering {
            return true;
        }
        if !self.gfx.as_ref().is_some_and(|g| g.lost()) {
            return false;
        }
        self.replace_gpu();
        true
    }

    /// Asks for a graphics device in place of this window's (`on_gpu_ready` gets it).
    fn replace_gpu(&mut self) {
        self.gpu_recovering = true;
        // At once the first time; longer each time it's lost again within a minute.
        if self.gpu_lost_at.is_none_or(|t| t.elapsed().as_secs() > 60) {
            self.gpu_losses = 0;
        }
        self.gpu_lost_at = Some(std::time::Instant::now());
        let wait = lost_wait(self.gpu_losses);
        self.gpu_losses += 1;
        crate::trace::mark(format!("graphics device lost; another in {} ms", wait.as_millis()));
        let hwnd = self.hwnd.0 as isize;
        let started = std::thread::Builder::new().name("gpu-recover".into()).spawn(move || {
            std::thread::sleep(wait);
            // The driver can take a while to come back (an update): after half a minute, Windows' software one.
            for _ in 0..30 {
                if !unsafe { IsWindow(Some(HWND(hwnd as _))).as_bool() } {
                    return;
                }
                match gfx::create_device(false) {
                    Ok(dev) => {
                        video::HW_FAILED.store(false, std::sync::atomic::Ordering::Relaxed);
                        send_device(hwnd, dev);
                        return;
                    }
                    Err(e) => crate::trace::mark(format!("no graphics device yet: {e}")),
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            if let Ok(dev) = gfx::create_device(true) {
                video::HW_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                send_device(hwnd, dev);
            }
        });
        if started.is_err() {
            self.gpu_recovering = false; // the next frame tries again
        }
    }

    /// A device for this window: the hardware one its first frames on WARP waited for, or one in place of a lost one.
    /// Every bitmap is made again on it, a frame drawn on its swap chain, then shown.
    fn on_gpu_ready(&mut self, dev: gfx::Device) {
        let lost = std::mem::take(&mut self.gpu_recovering);
        let dev = if lost { multi::working_device(self.hwnd).unwrap_or(dev) } else { dev };
        let Some(g) = &mut self.gfx else { return };
        if let Err(e) = if lost { g.recover(dev) } else { g.switch_device(dev) } {
            crate::trace::mark(format!("device switch failed: {e}"));
            if lost {
                self.replace_gpu();
            }
            return;
        }
        self.watch_gpu();
        if let Some(g) = &self.gfx {
            self.thumbs.device_lost(g);
        }
        self.landing.device_lost();
        if let Some(w) = &mut self.welcome {
            w.device_lost();
        }
        self.preview_device_lost();
        self.for_bands(|a| a.preview_device_lost());
        self.icon = None;
        self.icon_tint = u32::MAX;
        if lost {
            // Dropped here, not when next drawn: that goes by the device's address, which the new one can have.
            if let Some(p) = &mut self.menu_popup {
                p.device_lost();
            }
            self.menu_popup_failed = false;
            if let Some(p) = &mut self.drag_ghost {
                p.device_lost();
            }
            (self.lens, self.lens_failed) = (None, false);
            self.wave_gpu = None;
            self.wave_failed = false;
            if self.wave.is_some() {
                self.wave_give_up(None);
            }
            if let Some(p) = &mut self.page {
                p.preview = None;
                p.scenes = Default::default();
            }
        }
        self.render();
        if !lost && let Some(g) = &mut self.gfx {
            let _ = g.commit_swap();
        }
        crate::trace::mark(if lost { "graphics device replaced" } else { "switched to the hardware device" });
        // A playback host made ready on this GPU in the background (once a folder with a video or sound shows), so
        // the first one played doesn't wait for one.
        if let Some(g) = self.gfx.as_ref().filter(|g| !g.is_warp()) {
            crate::mediahost::warm(g.d3d());
        }
    }

    /// Hears about this window's device going, even while it isn't drawing.
    fn watch_gpu(&mut self) {
        self.gpu_watch = None;
        if let Some(g) = self.gfx.as_ref().filter(|g| !g.is_warp()) {
            self.gpu_watch = gfx::LostWatch::new(g.d3d(), self.hwnd, WM_GPU_LOST);
        }
    }

    /// The preview's bitmaps were made on the device just replaced: made again on the new one.
    fn preview_device_lost(&mut self) {
        if let Some(g) = self.gfx.as_ref() {
            self.viewer.reupload(g);
        }
        if let Some(m) = &mut self.model {
            m.device_lost();
        }
        if let Some(v) = &mut self.video {
            v.device_lost();
        }
        if let Some(a) = &mut self.audio_view {
            a.device_lost();
        }
        if let Some(a) = &mut self.archive {
            a.device_lost();
        }
        self.text.device_lost();
        self.page_map.device_lost();
        self.last_drawn = None;
        self.fade = None;
    }

    /// The window may be on another monitor, or this one's colour mode changed (HDR, Auto Color Management,
    /// SDR content brightness, its profile): draw for the space it is in now (colour.rs).
    pub(super) fn check_colour(&mut self) {
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        self.colour_monitor = monitor.0 as isize;
        let t0 = std::time::Instant::now();
        let space = crate::colour::query(monitor);
        if crate::trace::perf_on() {
            crate::trace::perf(format!("colour checked in {:.2} ms", t0.elapsed().as_secs_f64() * 1e3));
        }
        if matches!(space, crate::colour::Space::Scrgb { hdr: true, .. }) {
            let m = monitor.0 as isize;
            std::thread::spawn(move || crate::colour::refresh_peak(HMONITOR(m as _)));
        }
        self.viewer.pool.set_space(space.clone());
        if let Some(d) = &self.dual {
            for b in &d.bands {
                b.preview.set_space(space.clone());
            }
        }
        let Some(g) = &mut self.gfx else { return };
        if *g.space() == space {
            return;
        }
        crate::trace::early(|| format!("launch: colour space changes to {}", crate::colour::describe(&space)));
        let new_chain = match g.set_space(space) {
            Ok(n) => n,
            Err(e) => {
                crate::trace::mark(format!("colour space switch failed: {e}"));
                return;
            }
        };
        // What was made for the old space, in each preview: the photo, a song's cover, page thumbnails, a paused video's picture.
        let remake = |a: &mut App| {
            a.viewer.colour_changed();
            a.page_map.device_lost();
            if let Some(v) = &mut a.audio_view {
                v.colour_changed();
            }
            if let Some(v) = &mut a.video {
                v.colour_changed();
            }
        };
        remake(self);
        self.for_bands(remake);
        self.render();
        if new_chain {
            if let Some(g) = &mut self.gfx {
                let _ = g.commit_swap();
            }
        }
    }

    // --- Placement ----------------------------------------------------------------------------------

    /// A move outside a drag that put the window on another monitor: draw for that one's colour space (an HDR
    /// window moved onto an SDR screen by Win+Shift+arrow kept drawing HDR, clipped there).
    fn check_monitor_after_move(&mut self) {
        if self.size_moving {
            return;
        }
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if monitor.0 as isize != self.colour_monitor {
            self.check_colour();
        }
    }

    fn track_normal_rect(&mut self) {
        unsafe {
            if self.fullscreen.is_none() && !IsZoomed(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() {
                let mut r = RECT::default();
                if GetWindowRect(self.hwnd, &mut r).is_ok() && r.right > r.left && r.bottom > r.top {
                    self.normal_rect = r;
                }
            }
        }
    }

    /// Saved on close only while "remember window placement" is on.
    fn save_placement(&mut self) {
        if !self.settings.remember_window || self.resets != settings::resets() {
            return;
        }
        let r = self.normal_rect;
        // Full screen or minimized, it opens again as it was before that.
        let maximized = match &self.fullscreen {
            Some(wp) => wp.showCmd == SW_SHOWMAXIMIZED.0 as u32,
            None => unsafe {
                let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                IsZoomed(self.hwnd).as_bool() || (IsIconic(self.hwnd).as_bool() && GetWindowPlacement(self.hwnd, &mut wp).is_ok() && wp.flags.contains(WPF_RESTORETOMAXIMIZED))
            },
        };
        self.settings.window = Some(SavedWindow { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized });
        settings::save(&self.settings);
    }


}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        // A window asked for another: opened with no App borrowed, as creating it sends messages back (multi.rs).
        if msg == multi::WM_NEW_WINDOW {
            let t = std::time::Instant::now();
            let prepared = multi::open(Box::from_raw(lp.0 as *mut multi::NewWindow), hwnd);
            crate::trace::perf(format!("new window made in {:.1} ms", t.elapsed().as_secs_f64() * 1e3));
            // A row's window, made before its burst's first frame: the burst (and the wait to show the window)
            // count from now, so making it took none of them.
            let asker = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if prepared && !asker.is_null() {
                (*asker).restart_launch_clock();
            }
            return LRESULT(0);
        }
        // A Looker View window made hidden for a row: shown with no App borrowed, as showing it activates it.
        if msg == multi::WM_SHOW_PREPARED {
            let t = std::time::Instant::now();
            multi::show_prepared();
            crate::trace::perf(format!("prepared window shown in {:.1} ms", t.elapsed().as_secs_f64() * 1e3));
            return LRESULT(0);
        }
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        // Gone while other windows stay: its App goes, and its decode workers end. (The last one's process ends.)
        if msg == WM_NCDESTROY && !app.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            crate::drivespace::forget(hwnd);
            crate::search::stop_window(hwnd);
            if multi::count() > 0 {
                (*app).viewer.pool.stop();
                drop(Box::from_raw(app));
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        if !app.is_null() && msg == dropin::WM_TEST_DROP {
            let scale = (*app).scale();
            dropin::test_drop(hwnd, wp, lp, scale);
            return LRESULT(0);
        }
        if !app.is_null() {
            let t = crate::trace::perf_on().then(std::time::Instant::now);
            let before = multi::enter(hwnd);
            // Windows can draw in different themes (a viewer window's own): this one's, for all it does now.
            theme::set((*app).theme_now);
            let r = (*app).handle(msg, wp, lp);
            multi::leave(before);
            // The other windows waiting to draw take their turn now (with no App borrowed).
            if msg == WM_PAINT {
                multi::paint_others(hwnd);
            }
            if let Some(t) = t {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                // (While a row's burst is watched, anything over 2 ms, with the window: `trace::watch_burst`.)
                let watched = crate::trace::watching();
                if ms > 30.0 || (watched && ms > 2.0 && msg != WM_PAINT) {
                    crate::trace::perf(format!("message 0x{msg:04X} to {:?} held the UI thread {ms:.1} ms", hwnd.0));
                }
            }
            if let Some(r) = r {
                return r;
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// After `painted` drew: timers that are due run now. Windows only hands out WM_TIMER when no window needs drawing, so
/// anything that draws every frame (a playing video, an animation) held every timer back for as long as it went on: a
/// file downloaded into the folder showing never appeared until F5.
fn timers_turn(painted: HWND) {
    let mut t = MSG::default();
    // A few a frame at most, so the input waiting behind them is never far off.
    for _ in 0..4 {
        unsafe {
            if !PeekMessageW(&mut t, None, WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
                return;
            }
            // (Peeking takes WM_QUIT whatever it's asked for: back for the message loop.)
            if t.message == WM_QUIT {
                PostQuitMessage(t.wParam.0 as i32);
                return;
            }
            // The frames watchdog stands in for WM_PAINT when it stops coming: this window just had one.
            if t.hwnd == painted && t.wParam.0 == TIMER_FRAMES {
                continue;
            }
            DispatchMessageW(&t);
        }
    }
}

/// Picks the ICO entry closest above `size` and makes an HICON from it (entries here are PNG).
fn load_icon(bytes: &[u8], size: i32) -> Option<HICON> {
    let rd16 = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let rd32 = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let count = rd16(4) as usize;
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..count {
        let e = 6 + 16 * i;
        let w = if bytes[e] == 0 { 256 } else { bytes[e] as i32 };
        let len = rd32(e + 8) as usize;
        let off = rd32(e + 12) as usize;
        let better = match best {
            None => true,
            Some((bw, _, _)) => (w >= size && (bw < size || w < bw)) || (bw < size && w > bw),
        };
        if better {
            best = Some((w, off, len));
        }
    }
    let (_, off, len) = best?;
    unsafe { CreateIconFromResourceEx(&bytes[off..off + len], true, 0x0003_0000, size, size, LR_DEFAULTCOLOR).ok() }
}

/// The first frame's device and fonts: made on a thread while the first window is created, or now (later windows).
pub type GfxReady = Option<(gfx::Sendable<(gfx::Device, gfx::Text)>, Option<Decoded>)>;

enum GfxSource {
    Thread(std::thread::JoinHandle<GfxReady>),
    Now,
    /// Another window's hardware device and fonts (`Gfx::share_device`): already warm, so the first frame is quick.
    Shared(gfx::Device, gfx::Text),
}

/// What a window opens with.
struct Opening {
    path: Option<PathBuf>,
    launch: crate::instance::Launch,
    launch_keys: Vec<Key>,
    settings: Settings,
    placement: Placement,
    pool: Arc<Pool>,
    gfx: GfxSource,
    /// A window opened from another: where its explorer opens (multi.rs).
    place: Option<crate::explorer::Place>,
    /// The process's first window: it alone checks for updates and writes the startup trace.
    first: bool,
    /// A Looker View window (multi.rs).
    view_only: bool,
    /// An archive window (app/archive/window.rs).
    archive: bool,
    /// Made but not shown: a row's Looker View window, shown once its burst has played a moment (multi.rs).
    hidden: bool,
    /// A batch rename window: the explorer window it belongs to (its owner) and the items picked there.
    rename: Option<(HWND, Vec<crate::renamer::Item>)>,
    /// A zip or unzip's own window: the window that asked, and the work.
    job: Option<(HWND, extract::Extracting)>,
}

/// Starts the decodes a window opening on `p` will ask for first (placeholder, when the window is big enough to
/// need one, then sharp), at the front of the queue, before the window exists; returns their keys.
pub fn submit_launch(pool: &Pool, settings: &Settings, placement: &Placement, p: &Path) -> Vec<Key> {
    let (bw, bh) = placement.viewport_px(
        if settings.explorer_visible { settings.explorer_width } else { 0.0 },
        if settings.info_visible { settings.info_width } else { 0.0 },
        if settings.strip_visible { settings.strip_height } else { 0.0 },
    );
    // (An online-only file is downloaded first: `Viewer::show`.)
    if crate::reach::ask(p, crate::folder::online_only) != Some(false) {
        return Vec::new();
    }
    let sharp = Viewer::sharp_bucket_for(bw, bh);
    let stamp = crate::reach::ask(p, crate::engine::stamp).unwrap_or(0);
    let mut keys = Vec::new();
    if Viewer::uses_low_tier(sharp) && crate::engine::low_tier_pays(p) {
        keys.push(Key::new(p, stamp, crate::engine::low_for(sharp)));
    }
    keys.push(Key::new(p, stamp, sharp));
    for k in &keys {
        pool.submit(crate::decode::Job::new(k.clone(), crate::decode::Priority::Current));
    }
    keys
}

/// Creates a Looker window, draws its first frame and shows it. Its `App` lives in the window's user data.
fn open_window(o: Opening) -> Option<*mut App> {
    let Opening { path, launch, launch_keys, settings, placement, pool, gfx: gfx_source, place, first, view_only, archive, hidden, rename, job } = o;
    let archive_only = archive && path.is_some();
    let rename_owner = rename.as_ref().map(|(o, _)| *o);
    // A window that's one page of its own, not an explorer or a viewer: no drops, no folder, no welcome.
    let page_only = rename.is_some() || job.is_some();
    // `LOOKER_PERF_LOG`: how long each part of making a later window takes (they share the UI thread).
    let t0 = std::time::Instant::now();
    let lap = |what: &str| {
        if crate::trace::perf_on() {
            crate::trace::perf(format!("  open_window {what} at {:.1} ms", t0.elapsed().as_secs_f64() * 1e3));
        }
    };
    unsafe {
        let r = placement.rect;
        let title = match &rename {
            Some(_) => "Batch rename - Looker".into(),
            None if job.is_some() => "Looker".into(),
            None => path.as_ref().map(|p| file_name(p)).unwrap_or_else(|| "Looker".into()),
        };
        let hwnd = CreateWindowExW(
            // No GDI surface: everything is drawn through DirectComposition, and Mica shows where it's see-through
            // (`page::set_backdrop`).
            WS_EX_NOREDIRECTIONBITMAP,
            // A batch rename window is a class of its own, so a hand-over from Windows (instance.rs looks for
            // "LookerWindow") never lands in it; owned by its explorer window, it stays over it and has no taskbar
            // button.
            if rename.is_some() {
                w!("LookerRenameWindow")
            } else if job.is_some() {
                w!("LookerJobWindow")
            } else {
                w!("LookerWindow")
            },
            &HSTRING::from(title),
            if job.is_some() { WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX } else { WS_OVERLAPPEDWINDOW },
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            rename_owner,
            None,
            Some(HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0)),
            None,
        )
        .ok()?;
        let mut settings = settings;
        settings.follow_windows(); // Sync with Windows theme: the dark or light pick, as Windows is now
        theme::set_accent(settings.accent);
        theme::set_custom(settings.accent_custom);
        // A batch rename window is its explorer window's: the main theme.
        let own_theme = settings.window_theme(view_only && rename.is_none());
        theme::set(own_theme);
        pool.set_theme(own_theme);
        set_date_columns(&settings);
        page::apply_frame_colours(hwnd);
        let glass = page::set_backdrop(hwnd, if page::transparency_on() { settings.backdrop } else { settings::Backdrop::Off });
        crate::trace::mark("window created");
        lap("window created");
        crate::shell_icons::init(hwnd);
        if !page_only {
            DragAcceptFiles(hwnd, true); // files and folders dropped from Explorer
        }
        if first && crate::store::packaged() {
            SetTimer(Some(hwnd), TIMER_UPDATES, 1500, None);
        }
        multi::add(hwnd, view_only && !archive_only);
        if let Some(p) = path.as_deref().filter(|_| archive_only) {
            multi::set_archiver(hwnd, p);
        }
        if let Some(owner) = rename_owner {
            multi::add_renamer(hwnd, owner);
        }
        if job.is_some() {
            multi::add_job(hwnd);
        }
        // Settings saved while it opens are this window's (a viewer window's go to its own lines: multi.rs).
        let handling = multi::enter(hwnd);

        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let dpi = dpi_override().unwrap_or_else(|| GetDpiForWindow(hwnd));
        let mut app = Box::new(App {
            hwnd,
            view_only,
            archive_only,
            theme_now: own_theme,
            gfx: None,
            size_moving: false,
            colour_monitor: MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0 as isize,
            dpi,
            client_w: (client.right - client.left) as u32,
            client_h: (client.bottom - client.top) as u32,
            active: true,
            maximized: false,
            fullscreen: None,
            viewer: Viewer::new(hwnd, pool.clone()),
            settings,
            normal_rect: placement.rect,
            info: None,
            view: View::new(),
            first_image_traced: false,
            viewer_due: None,
            theme_fade: None,
            switch_fade: None,
            hits: ui::Hits::new(),
            fades: ui::Fades::new(),
            menu: None,
            shell: Default::default(),
            menus_out: Vec::new(),
            menu_popup: None,
            menu_popup_failed: false,
            text: texttabs::TextDocs::new(),
            print_devmode: (HGLOBAL::default(), HGLOBAL::default()),
            uia: None,
            a11y_marks: Vec::new(),
            a11y_at: None,
            edit: None,
            edit_pending: None,
            title_path: PathBuf::new(),
            pasting: None,
            a11y_hits: Vec::new(),
            tooltip: None,
            dialog: None,
            dialog_closing: None,
            dim: dim::Dim::new(),
            title_logo: rect(0.0, 0.0, 0.0, 0.0),
            toast: None,
            ripping: None,
            extracting: None,
            batch: None,
            rename_owner,
            job: None,
            leaving: false,
            rename_sent: 0,
            preset_drag: None,
            preset_scroll: Default::default(),
            palette: None,
            palette_closing: None,
            lens: None,
            lens_failed: false,
            gpu_recovering: false,
            gpu_lost_at: None,
            gpu_losses: 0,
            gpu_watch: None,
            tab_out_target: None,
            tab_guest: None,
            drag_ghost: None,
            turns: 0,
            turn_next: 0,
            turn_gone: false,
            rotating: None,
            rotation_saved: false,
            text_drag: None,
            caret_rect: None,
            info_card: info::Card::new(),
            strip: strip::Strip::new(),
            thumbs: strip::Thumbs::new(),
            explorer: explorer::Explorer::new(),
            dual: None,
            drawing_other: false,
            other_band: false,
            let_go: false,
            focus_second: None,
            tab_drop: Default::default(),
            pending_folder: None,
            pending_cover: None,
            folder_watch: None,
            folder_change_due: None,
            landing: landing::Landing::new(),
            home: home::Home::new(),
            task_icon: taskicon::TaskIcon::default(),
            resort_timer: false,
            resort_cost: std::time::Duration::ZERO,
            frame_asked: Default::default(),
            video_frame: Default::default(),
            audio_pace: Default::default(),
            size_fx: Default::default(),
            page: None,
            welcome: None,
            wave: None,
            wave_prev: None,
            wave_gpu: None,
            wave_failed: false,
            resets: settings::resets(),
            wheel_acc: 0.0,
            volume_acc: 0.0,
            slideshow: Default::default(),
            slides: Slides { info: ui::Slide::new(false), explorer: ui::Slide::new(false), strip: ui::Slide::new(false), status: ui::Slide::new(false) },
            clean_view: false,
            clean_fade: crate::motion::Ease::at([1.0]),
            text_laid: None,
            text_ease: crate::motion::Ease::at([crate::gfx::ts(), 1.0 + crate::gfx::row_extra() / crate::gfx::ROW_AIR]),
            clean_k: 1.0,
            update: Default::default(),
            missing_extension: None,
            placeholder: None,
            model: None,
            video: None,
            motion: None,
            motion_hold: None,
            motion_held: false,
            motion_open: false,
            motion_morph: (0.0, 0.0, None),
            audio_view: None,
            archive: None,
            media: Default::default(),
            accent_picker: None,
            video_moved: std::time::Instant::now(),
            fade: None,
            last_drawn: None,
            trail: Default::default(),
            ready: false,
            pdf_page: 0,
            renderer: crate::pages::Renderer::start(hwnd),
            pages_wanted: false,
            page_failed: Default::default(),
            doc_sel: Default::default(),
            page_entry: None,
            doc_thumb: None,
            page_map: Default::default(),
            doc_find: None,
            sheet: None,
            doc_reader: crate::doctext::Reader::start(hwnd),
            doc_texts: Default::default(),
            icon: None,
            icon_pixels: None,
            icon_tint: u32::MAX,
            mouse: (0.0, 0.0),
            press_at: (0.0, 0.0),
            tracking: false,
            hover: None,
            pressed: None,
            key_press: None,
            toolbar_frost: Vec::new(),
            title_shown: String::new(),
            status_fit: Default::default(),
            filter_field: None,
            filter_pop: Default::default(),
            filter_types_shown: 0,
            filter_type_keys: Default::default(),
            drag: None,
            pan_drag: None,
            zoom_scrub: None,
            text_size_drag: None,
            shell_select: None,
            gone_wait: None,
            key_held: false,
            click_on: None,
            middle_on: None,
            letting_go: false,
            right_stopped: false,
            notch_acc: 0.0,
            ui_scale_drag: None,
            spacing_drag: None,
            slide_drag: None,
            volume_step_drag: None,
            scroll_step_drag: None,
            pad_scrolled: None,
            drop_text_w: [30.0, 34.0],
            text_menu_w: [44.0, 46.0, 50.0],
            cap_hover: None,
            cap_pressed: None,
        });

        // The launch decodes were submitted before the window existed; mark them pending so they aren't
        // requested twice.
        app.viewer.adopt_pending(launch_keys);
        let budget = (app.settings.cache_mb as usize) << 20;
        app.viewer.set_budget(budget);
        // The viewport `main` predicted (a maximized window is still restored-size until it is shown), so the
        // first requests match the launch decodes already running. WM_SIZE corrects it from here on.
        let (bw, bh) = placement.viewport_px(
            if app.settings.explorer_visible && path.is_some() { app.settings.explorer_width } else { 0.0 },
            if app.settings.info_visible && path.is_some() { app.settings.info_width } else { 0.0 },
            if app.settings.strip_visible && path.is_some() { app.settings.strip_height } else { 0.0 },
        );
        app.viewer.set_fit_box(bw, bh);

        lap("app made");
        let ready = match gfx_source {
            GfxSource::Thread(t) => t.join().ok().flatten(),
            GfxSource::Shared(dev, text) => {
                let icon_px = (TITLE_ICON * dpi as f32 / 96.0).round() as u32;
                Some((gfx::Sendable((dev, text)), crate::imaging::wic::decode_icon(APP_ICON, icon_px).ok()))
            }
            // A later window: the GPU driver is loaded already, so the hardware device costs little (multi.rs).
            GfxSource::Now => {
                let icon_px = (TITLE_ICON * dpi as f32 / 96.0).round() as u32;
                let dev = gfx::create_device(false).or_else(|_| gfx::create_device(true));
                dev.and_then(|d| gfx::init_text().map(|t| (d, t)))
                    .ok()
                    .map(|r| (gfx::Sendable(r), crate::imaging::wic::decode_icon(APP_ICON, icon_px).ok()))
            }
        };
        let mut on_warp = true;
        if let Some((ready, icon)) = ready {
            let (dev, text) = ready.0;
            on_warp = dev.warp;
            match Gfx::attach(dev, text, hwnd, app.client_w, app.client_h, app.ui_dpi(), app.viewer.pool.output().space.clone(), glass) {
                Ok(g) => {
                    app.icon_pixels = icon;
                    app.gfx = Some(g);
                }
                Err(e) => crate::trace::mark(format!("gfx attach failed: {e}")),
            }
        }

        lap("gfx attached");
        app.set_ime(false);
        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
        let app = &mut *app_ptr;
        if !page_only {
            dropin::register(hwnd);
        }
        // Re-run the frame calculation now that the handler is attached (drops the system caption).
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE);

        if let Some(p) = path {
            // Give a fast decode the chance to land in the very first frame. (Not one made hidden: it draws again
            // when it shows, its decode in by then.)
            if !hidden && pool.wait_for(&p, 60) {
                crate::trace::mark("launch decode ready before first frame");
            }
            let folder = p.parent().map(Path::to_path_buf);
            app.show_path(p);
            app.on_decoded();
            // (An archive window is that archive's alone: no other files to go through.)
            if let Some(f) = folder.filter(|_| !archive_only) {
                app.list_folder_async(f);
            }
        }
        lap("file shown");
        // The date columns' default width, from the date format as set (two-digit year...).
        app.measure_date_width();
        // Win+E or a folder opened in Windows ("Open folders in Looker"): the explorer, in browse mode.
        match launch {
            crate::instance::Launch::Folder(f) => app.open_as_explorer(Some(f), false),
            crate::instance::Launch::Explorer => app.open_as_explorer(None, false),
            // A bare launch: no home page any more, the explorer at the folder last viewed.
            // A Looker View window's is its home page.
            crate::instance::Launch::File(None) if place.is_none() && !app.view_only && !page_only => app.open_as_explorer(None, false),
            crate::instance::Launch::File(_) => {}
        }
        // A window opened from another (New window, Open in new window, Win+E while running): its own explorer.
        if let Some(place) = place {
            app.open_window_at(place);
        }
        // Looker View's file list, info card and strip slide slower and softer.
        if app.view_only {
            app.slides.info.gentle();
            app.slides.explorer.gentle();
            app.slides.strip.gentle();
        }
        // The status row's details slide as softly in every window: they go further than a panel.
        app.slides.status.gentle();
        app.slides.status.snap(app.settings.status_open);
        app.settle_layout();
        // A batch rename window: its page, for the items picked in its explorer window.
        if let Some((owner, items)) = rename {
            app.begin_rename_window(owner, items);
        }
        if let Some((origin, ex)) = job {
            app.become_job_window(origin, ex);
        }
        // The welcome, in place before the first frame: a new user's first window, or the first explorer window of
        // someone who had the free viewer.
        if !page_only {
            if let Some(flow) = welcome::wanted(&app.settings, app.view_only, hidden) {
                app.start_welcome(flow);
            }
        }
        pool.set_window(hwnd);
        lap("laid out");
        app.ready = true;
        app.render();
        crate::trace::mark("first frame presented");
        lap("first frame");
        if hidden {
            // Shown later (`multi::show_prepared`).
        } else if !first && multi::test_run() {
            // A test's second window opens behind everything, never in front of the user (multi.rs).
            let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(hwnd, if placement.maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        }
        crate::trace::mark("window shown");
        if on_warp {
            app.start_gpu_device();
        } else {
            app.watch_gpu();
        }
        if first {
            SetTimer(Some(hwnd), TIMER_TRACE, 1500, None);
        }
        multi::leave(handling);
        Some(app_ptr)
    }
}

pub fn run(path: Option<PathBuf>, launch: crate::instance::Launch, launch_keys: Vec<Key>, settings: Settings, placement: Placement, pool: Arc<Pool>, gfx_thread: std::thread::JoinHandle<GfxReady>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let dpi = placement.dpi;
        let (icon, small_icon) = taskicon::class_icons(dpi, settings.taskbar_icon);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("LookerWindow"),
            hIcon: icon,
            hIconSm: small_icon,
            ..Default::default()
        };
        RegisterClassExW(&class);
        // The batch rename windows' (app/batchrename.rs): the same windows, under a name of their own.
        RegisterClassExW(&WNDCLASSEXW { lpszClassName: w!("LookerRenameWindow"), ..class });
        // A zip or unzip's (app/jobwindow.rs).
        RegisterClassExW(&WNDCLASSEXW { lpszClassName: w!("LookerJobWindow"), ..class });
        // A file opened from Windows opens in a Looker View window (multi.rs); main gave it the viewer's settings.
        let view_only = path.is_some();
        let archive = path.as_deref().is_some_and(|p| multi::for_archive_window(&settings, p));
        let opened = open_window(Opening { path, launch, launch_keys, settings, placement, pool, gfx: GfxSource::Thread(gfx_thread), place: None, first: true, view_only, archive, hidden: false, rename: None, job: None });
        if opened.is_none() {
            panic!("CreateWindowExW");
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if msg.message == WM_PAINT {
                timers_turn(msg.hwnd);
            }
        }
        // Saves still with the settings writer reach the disk before anything ends (or a new process reads them).
        crate::settings::flush();
        crate::tempfiles::forget_locked();
        // Settings asked for a restart: a new process (reopen.rs).
        reopen::reopen_if_asked();
        // Settings were saved on WM_CLOSE and the trace flushed on WM_DESTROY; nothing is left to tear down.
        // ExitProcess would run every DLL's detach first (the GPU driver's among them), keeping the process,
        // and with it the single-instance mutex, alive ~4.5 s after the window is gone: a photo opened in
        // that time waited 3 s for a window that never came (instance.rs).
        let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), 0);
        std::process::exit(0);
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    #[test]
    fn a_window_needs_its_title_bar_on_a_monitor() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let bar = |left: i32, top: i32| RECT { left, top, right: left + 1200, bottom: top + 40 };
        assert!(bar_in(&bar(100, 100), &work));
        assert!(bar_in(&bar(-8, -8), &work), "snapped to a corner, its frame is just outside");
        assert!(!bar_in(&bar(1900, 100), &work), "20 px left of it");
        assert!(!bar_in(&bar(100, 1030), &work), "under the taskbar");
        assert!(!bar_in(&bar(100, -300), &work), "above the screen");
    }
}

#[cfg(test)]
mod gpu_tests {
    /// The first loss is answered at once; losses close together wait longer each time, half a minute at most.
    #[test]
    fn lost_waits_grow() {
        let ms: Vec<u128> = (0..12).map(|n| super::lost_wait(n).as_millis()).collect();
        assert_eq!(ms[0], 100);
        assert!(ms.windows(2).all(|w| w[0] <= w[1]), "{ms:?}");
        assert_eq!(*ms.last().unwrap(), 30_000);
    }
}
