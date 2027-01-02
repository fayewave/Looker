//! Persisted preferences: a plain `key=value` file in `%LOCALAPPDATA%\Looker\native\settings.txt` (inside an
//! MSIX it lands in the package's redirected LocalCache). Read once at startup, before the window exists,
//! because the saved window placement decides the size of the launch photo's first decode.

use std::path::PathBuf;

use crate::folder::Sort;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SavedWindow {
    /// The restored (not maximized) window rect, screen coordinates.
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// Which side of its pane's file list the Inspector sits on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum InspectorSide {
    /// On the right of a wide pane's list, at the bottom of a narrow one's.
    #[default]
    Auto,
    Bottom,
    Top,
    Left,
    Right,
}

impl InspectorSide {
    pub const ALL: [InspectorSide; 5] = [InspectorSide::Auto, InspectorSide::Bottom, InspectorSide::Top, InspectorSide::Left, InspectorSide::Right];

    /// As the settings file has it. ("bottom" was 4.0.25.0's default, before there was Auto: it reads as Auto.)
    pub fn key(self) -> &'static str {
        match self {
            InspectorSide::Auto => "auto",
            InspectorSide::Bottom => "below",
            InspectorSide::Top => "top",
            InspectorSide::Left => "left",
            InspectorSide::Right => "right",
        }
    }

    pub fn parse(s: &str) -> InspectorSide {
        Self::ALL.into_iter().find(|d| d.key() == s).unwrap_or_default()
    }

    /// Its name in the menu, and its icon (a panel on that side).
    pub fn label(self) -> (&'static str, u16) {
        match self {
            InspectorSide::Auto => ("Auto", 0xF81C),
            InspectorSide::Bottom => ("Bottom", 0xE90D),
            InspectorSide::Top => ("Top", 0xF819),
            InspectorSide::Left => ("Left", 0xF81A),
            InspectorSide::Right => ("Right", 0xF81B),
        }
    }

    /// This side, or `auto` for Auto.
    pub fn or(self, auto: InspectorSide) -> InspectorSide {
        if self == InspectorSide::Auto { auto } else { self }
    }

    /// Auto's side in a pane `room`, on this one now: the right of a pane at least this wide and no taller than it's wide,
    /// else the bottom. It goes back a little later than it came, so an edge dragged about there doesn't flick it.
    pub fn auto_in(self, room: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F) -> InspectorSide {
        const WIDE: f32 = 900.0;
        const KEEP: f32 = 40.0;
        let (w, h) = (room.right - room.left, room.bottom - room.top);
        let w = if self == InspectorSide::Right { w + KEEP } else { w };
        if w >= WIDE && w >= h { InspectorSide::Right } else { InspectorSide::Bottom }
    }

    /// Beside the list, not above or below it.
    pub fn beside(self) -> bool {
        matches!(self, InspectorSide::Left | InspectorSide::Right)
    }
}

/// One preview's side, size, info card and strip: `Settings` holds the pane with the keys' in its own fields and the
/// other pane's here (`panels2`; app/previews.rs swaps them with the panes).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Panels {
    pub side: InspectorSide,
    pub preview_h: f32,
    pub preview_w: f32,
    pub info_visible: bool,
    pub info_width: f32,
    pub strip_visible: bool,
    pub strip_height: f32,
}

impl Panels {
    /// The pane with the keys' (`s`'s own fields).
    pub fn of(s: &Settings) -> Panels {
        Panels { side: s.inspector_side, preview_h: s.preview_h, preview_w: s.preview_w, info_visible: s.info_visible, info_width: s.info_width, strip_visible: s.strip_visible, strip_height: s.strip_height }
    }

    /// Trades places with `s`'s own fields.
    pub fn swap_with(&mut self, s: &mut Settings) {
        use std::mem::swap;
        swap(&mut self.side, &mut s.inspector_side);
        swap(&mut self.preview_h, &mut s.preview_h);
        swap(&mut self.preview_w, &mut s.preview_w);
        swap(&mut self.info_visible, &mut s.info_visible);
        swap(&mut self.info_width, &mut s.info_width);
        swap(&mut self.strip_visible, &mut s.strip_visible);
        swap(&mut self.strip_height, &mut s.strip_height);
    }
}

/// The panes as `App::save_tabs` writes them (app/panes.rs): each pane's (tabs, front one, layouts) in reading
/// order, the tree (`pane_tree`), which pane has the keys, each other column's preview (its bottom pane's place in
/// that order, closed, panels), and for older builds the two-pane `split`/`split_share`.
pub struct PanesSaved {
    pub tabs: Vec<(Vec<String>, usize, Vec<crate::explorer::Layout>)>,
    pub tree: String,
    pub focus: u8,
    pub previews: Vec<(u8, bool, Panels)>,
    pub split: u8,
    pub share: f32,
}

/// `tab3=`, `tab_active3=`, `tab_layouts3=` (and on to the last pane): the pane's number and which of the three.
fn pane_line(k: &str) -> Option<(usize, u8)> {
    let (what, n) = if let Some(n) = k.strip_prefix("tab_active") {
        (1, n)
    } else if let Some(n) = k.strip_prefix("tab_layouts") {
        (2, n)
    } else {
        (0, k.strip_prefix("tab")?)
    };
    let n: usize = n.parse().ok()?;
    (3..=12).contains(&n).then_some((n, what))
}

/// Looker View windows' own placement and panels (app/multi.rs): a file opened from the explorer
/// or from Windows opens in a viewer window of its own, which keeps these apart from the explorer windows' (saved as
/// `viewer_*` lines). The rest of the settings are shared.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ViewerSide {
    pub window: Option<SavedWindow>,
    pub info_visible: bool,
    pub info_width: f32,
    pub explorer_visible: bool,
    pub explorer_width: f32,
    pub strip_visible: bool,
    pub strip_height: f32,
    /// The card's sidebar: its width and whether it's folded to its icon strip (folding it in a
    /// viewer window folded the explorer windows' too).
    pub sidebar_width: f32,
    pub sidebar_rail: bool,
}

impl Default for ViewerSide {
    fn default() -> Self {
        ViewerSide { window: None, info_visible: false, info_width: INFO_WIDTH, explorer_visible: false, explorer_width: 0.0, strip_visible: false, strip_height: STRIP_HEIGHT, sidebar_width: SIDEBAR_WIDTH, sidebar_rail: false }
    }
}

/// What the archive windows keep of their own (app/archive/window.rs), as `ViewerSide` does the viewer windows'.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ArchiveSide {
    pub window: Option<SavedWindow>,
    /// The folders beside the list, and how wide.
    pub tree: bool,
    pub tree_width: f32,
}

pub const TREE_WIDTH: f32 = 220.0;
pub const TREE_WIDTHS: (f32, f32) = (140.0, 600.0);

impl Default for ArchiveSide {
    fn default() -> Self {
        ArchiveSide { window: None, tree: true, tree_width: TREE_WIDTH }
    }
}

/// Looker View windows' own theme (Settings > Appearance, 2026-12-18; always theirs since 2026-12-19, Pro or not):
/// viewer windows draw in it and explorer windows in `Settings::theme`. Shared by every window (saved as `viewer_theme*` lines), the same three
/// as the main theme: one theme, or with `follow` the dark or light one as Windows is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ViewerTheme {
    pub theme: crate::theme::ThemeId,
    pub follow: bool,
    pub dark: crate::theme::ThemeId,
    pub light: crate::theme::ThemeId,
}

impl Default for ViewerTheme {
    fn default() -> Self {
        use crate::theme::ThemeId;
        ViewerTheme { theme: ThemeId::Black, follow: false, dark: ThemeId::Black, light: ThemeId::Light }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub window: Option<SavedWindow>,
    /// "Remember window size and position" (default on). Off clears the saved placement.
    pub remember_window: bool,
    /// The toolbar sort, applied to every folder.
    pub sort: Sort,
    pub info_visible: bool,
    /// The info card's width in DIPs, its 12 px margins included (what the image fit leaves free).
    pub info_width: f32,
    pub explorer_visible: bool,
    /// The file explorer card's width in DIPs, margins included, as its edge was dragged; 0 for the default, a
    /// quarter of the window (2026-11-10; the old default, 320, reads as 0).
    pub explorer_width: f32,
    /// The mouse wheel over the image steps through the folder instead of zooming (Ctrl+wheel still zooms).
    pub wheel_navigates: bool,
    /// Pointer zooms (wheel, double-click) aim at the middle of the view rather than the pointer.
    pub zoom_center: bool,
    /// A double-click on a photo (or any file but a video) goes full screen instead of between fit and 100 %.
    pub dblclick_photo_fullscreen: bool,
    /// A double-click on a video zooms between fit and 100 % instead of going full screen.
    pub dblclick_video_zoom: bool,
    /// The theme in use: Black (default), Dark, Paper or Light (theme.rs). While `theme_follow`, whichever of
    /// `theme_dark` and `theme_light` matches Windows' app mode (`follow_windows`).
    pub theme: crate::theme::ThemeId,
    /// Sync with Windows theme: dark or light as Windows' app mode is, in the themes picked for each (VEIL's screenshot app's).
    pub theme_follow: bool,
    pub theme_dark: crate::theme::ThemeId,
    pub theme_light: crate::theme::ThemeId,
    /// Looker View windows' own theme, when they have one (`window_theme`).
    pub viewer_theme: ViewerTheme,
    /// The status row filled with the theme's bar colour instead of floating see-through on the photo (the key
    /// keeps its first name: it covered the title bar too at first). Always off since 3.1.36.0: Appearance's switch
    /// is gone and the line is no longer read.
    pub bars_opaque: bool,
    /// The Looker wordmark beside the icon at an explorer window's top left (Appearance; off by default since
    /// 3.1.235.0). A Looker View window's home page shows it either way.
    pub title_wordmark: bool,
    /// An explorer window has a title bar of its own over its tabs, to drag it by (Appearance; off by default):
    /// `App::title_bar_h`.
    pub title_bar: bool,
    /// The accent colour (VEIL's screenshot app's set and Looker's Blue, the default since 3.0.8.0; Sky in 3.0.6.0-3.0.7.0, Crimson before) and Custom's colour.
    pub accent: crate::theme::Accent,
    pub accent_custom: u32,
    /// The checkerboard behind the image (default on); off, the viewport is the theme's plain background.
    pub checkerboard: bool,
    /// The same behind a video (default off: a video is never transparent).
    pub checkerboard_video: bool,
    /// Windows' backdrop behind the window (default Acrylic): the page and the explorer see-through over it.
    pub backdrop: Backdrop,
    /// How much memory decoded photos may take, in MB.
    pub cache_mb: u32,
    /// Remember recently shown photos (the landing page's list). Off records nothing.
    pub recents_enabled: bool,
    /// Most recently shown first, at most [`RECENT_CAPACITY`].
    pub recents: Vec<PathBuf>,
    pub strip_visible: bool,
    /// The thumbnail strip's height in DIPs (the cells are 8 less, 4:3).
    pub strip_height: f32,
    /// The strip's thumbnails fill their cells, cropped, instead of showing the whole picture letterboxed (off by
    /// default; its right-click menu).
    pub strip_fill: bool,
    /// A document of two or more pages shows small pages down its left, to see and jump to (on by default; its
    /// right-click menu's "Page thumbnails").
    pub page_map: bool,
    /// The explorer card lists files Looker can't open (greyed out).
    pub explorer_other_files: bool,
    /// How long the slideshow dwells on each image (1-120).
    pub slideshow_seconds: u32,
    /// The landing page's "Set Looker as your default photo viewer" was dismissed with its X, for good.
    pub default_hint_dismissed: bool,
    /// The explorer's bookmarked folders, in the order they were added.
    pub bookmarks: Vec<PathBuf>,
    /// Folders the explorer listed, most recent first (its sidebar's History, which shows `history_len` of them).
    pub visited: Vec<PathBuf>,
    /// How many of them are kept: `HISTORY_MIN` to `HISTORY_MAX` (History's menu).
    pub history_len: usize,
    /// Where the explorer puts folders among the files.
    pub explorer_group: crate::explorer::Group,
    /// Browse mode's width as a share of the window's, as its edge was last dragged (0: the default, all but
    /// a preview of 360 DIPs or 30 %).
    pub browse_share: f32,
    /// The preview closed (the toolbar's button, the explorer's preview button, Alt+P): in browse mode the explorer
    /// is the whole window. Opening a file brings the preview back.
    pub preview_closed: bool,
    /// The other of two panes' preview is closed (app/previews.rs: each pane has its own).
    pub preview_closed2: bool,
    /// Browse mode's preview, under the list: its share of the window's height (its top edge drags).
    pub preview_h: f32,
    /// Its share of its pane's width while it's beside the list, and which side of the list it's on.
    pub preview_w: f32,
    pub inspector_side: InspectorSide,
    /// The other of two panes' preview's height, info card and strip (each pane has its own: app/previews.rs);
    /// `preview_h`, `info_*` and `strip_*` are the pane with the keys'.
    pub panels2: Panels,
    /// The explorer's columns, in order, with their widths (Name's is 0: it takes what's left).
    pub explorer_columns: Vec<(crate::explorer::ColKind, f32)>,
    /// The explorer's sidebar column's width, as its edge was last dragged.
    pub sidebar_width: f32,
    /// The sidebar folded to its icon strip (its edge dragged in past its narrowest).
    pub sidebar_rail: bool,
    /// The icon strip's flyout's width (`sidebar_fly_width=`), shared by every window.
    pub fly_width: f32,
    /// The default view lists the subfolders' files too.
    pub explorer_subfolders: bool,
    /// The view menu's Hidden files (every folder).
    pub explorer_hidden: bool,
    /// The view menu's Status bar: the floating counts bar at the list's bottom right (every folder).
    pub explorer_status_bar: bool,
    /// The view menu's Folder sizes: the Size column adds up each folder (`foldersize.rs`).
    pub explorer_folder_sizes: bool,
    /// Every other row of the file list a little lighter or darker.
    pub explorer_stripes: bool,
    /// A cloud item's status icon beside its name, where there's no Status column.
    pub cloud_icons: bool,
    /// The same in the sidebar.
    pub sidebar_stripes: bool,
    /// The space bars under the sidebar's Storage drives (on, the Storage heading's menu turns it
    /// off).
    pub sidebar_drive_space: bool,
    /// The info card's histogram folded down to a short row (a click on it folds or opens it).
    pub histogram_folded: bool,
    /// The status row under the photo opened out to all its details (its chevron). Folded, the
    /// default, it's the type, resolution and size.
    pub status_open: bool,
    /// The command palette's width as its edges were last dragged (0: its own default).
    pub palette_width: f32,
    /// The command palette's results area as its bottom edge was dragged to, in DIPs (`palette_height=`, 0 = as
    /// tall as its results, up to ten rows).
    pub palette_height: f32,
    /// How tall menus get before they scroll, as the bottom edge of one was last dragged to, in DIPs (`menu_height=`,
    /// 0 = the default, `ui::menu_h`).
    pub menu_height: f32,
    /// The same for the breadcrumbs' popup: the area of its rows (`popup_height=`, 0 = the default).
    pub popup_height: f32,
    /// Settings > Explorer: an explorer window's taskbar button (and Alt+Tab) shows its folder's icon (app/taskicon.rs);
    /// off, always Looker's.
    pub taskbar_folder_icon: bool,
    /// Settings > Appearance: the colour of Looker's own icon there.
    pub taskbar_icon: TaskbarIcon,
    /// Settings > Explorer: Windows' own items at the end of the explorer's right-click
    /// menus (app/shellitems.rs).
    pub shell_menu_items: bool,
    /// Settings > Explorer: a drag resting on a folder opens it (`spring_follow`).
    pub spring_folders: bool,
    /// Settings > Explorer: Enter in the filter searches every folder inside (`explorer_search`); off,
    /// it only filters.
    pub enter_searches: bool,
    /// Settings > Viewer: Space shows the file under the pointer in the preview (`preview_space`).
    pub space_previews: bool,
    /// Which welcomes have shown (app/welcome.rs: 1 the viewer's, 2 the explorer's). A file without the line is from
    /// before the welcome, so from someone who had the viewer.
    pub welcome_seen: u8,
    /// Settings > Search index (`index.rs`).
    pub search_index: bool,
    /// The kinds of drive indexed by default.
    pub index_kinds: crate::index::Kinds,
    /// Drives switched on or off by themselves, by `index::DriveStat::id` (the others go by their kind).
    pub index_drives: Vec<(String, bool)>,
    /// The default view's row height, in rows (1-4).
    pub explorer_height: u8,
    /// The default view's sort by a column the list alone sorts by (`sort` is its name/date/size one).
    pub explorer_xsort: Option<(crate::explorer::ColKind, bool)>,
    /// What the default view is grouped by.
    pub explorer_group_by: crate::listgroups::By,
    /// The layout last picked, which new tabs open in: Columns is a tab's own, any other layout gives way to the
    /// folder's view. Its line also holds column view's column width (the default view's).
    pub explorer_layout: crate::explorer::Layout,
    pub explorer_column_w: f32,
    /// The default view's layout (Details, List, Tiles, the icons; never Columns): a folder without a view of its
    /// own shows in it (views are kept per folder, Columns per tab).
    pub explorer_view_layout: crate::explorer::Layout,
    /// Folders (and the places that aren't folders, `explorer::view_key`) with a view of their own.
    pub views: Vec<crate::explorer::SavedView>,
    /// The explorer sidebar's sections, top to bottom.
    pub sidebar_order: Vec<crate::explorer::SideSection>,
    /// The sections folded away to their headings.
    pub sidebar_closed: Vec<crate::explorer::SideSection>,
    /// The order the rows of Favourites and Colour tags were dragged into (`SideSection::tag_index`), as
    /// `cloud_order`: a `<section>_order=` line each.
    pub tag_orders: [Vec<String>; 2],
    /// The order the Cloud, Places and Network rows were dragged into: place keys
    /// (`explorer::place_key`), any not listed after these in their own order. Empty = the default.
    pub cloud_order: Vec<String>,
    pub places_order: Vec<String>,
    /// Storage's rows (This PC, drives, phones), as `places_order` (3.1.46.0; the Recycle Bin is in Places since 3.1.153.0).
    pub storage_order: Vec<String>,
    pub network_order: Vec<String>,
    /// Default sidebar rows hidden with "Hide from sidebar", each `<section>:<place key>`
    /// (`explorer::hidden_key`); a heading's Reset to default brings its own back. `sidebar_hidden=`, `|`-separated.
    pub sidebar_hidden: Vec<String>,
    /// Folders dropped into Cloud, Places, Storage or Network (2026-12-07, app/sidedrop.rs), keyed as
    /// `sidebar_hidden`; where each shows is its section's order. `sidebar_added=`, `|`-separated.
    pub sidebar_added: Vec<String>,
    /// The explorer's tabs, left to right (`explorer::place_key`), and the one in front.
    pub tabs: Vec<String>,
    pub tab_active: usize,
    /// Each tab's layout, in the tabs' order (missing ones take `explorer_layout`, the last one picked).
    pub tab_layouts: Vec<crate::explorer::Layout>,
    /// Two explorer panes (app/panes.rs): the second's tabs (the first's are `tabs`), the one in front, layouts;
    /// `split` 0 one pane, 1 side by side, 2 one over the other; the first pane's share.
    pub tabs2: Vec<String>,
    pub tab_active2: usize,
    pub tab_layouts2: Vec<crate::explorer::Layout>,
    pub split: u8,
    pub split_share: f32,
    /// Which pane had the keys (in reading order): `preview_closed` and the panels are its column's.
    pub pane_focus: u8,
    /// Panes after the second (up to twelve): each one's tabs, front one, layouts.
    pub tabs_more: Vec<(Vec<String>, usize, Vec<crate::explorer::Layout>)>,
    /// Where the panes are (app/panes.rs `Node::spec`); empty: `split` says, for two.
    pub pane_tree: String,
    /// The other panes' previews: the pane's place in reading order, closed, panels.
    pub pane_previews: Vec<(u8, bool, Panels)>,
    /// How the explorer's date columns read (VEIL Transient's Date and Time options): the date, the time, and the
    /// year in two digits.
    pub date_show_date: bool,
    pub date_show_time: bool,
    pub date_two_digit_year: bool,
    /// Day and month padded to two digits, 01/01/2026 (default on; saved as `u` in `explorer_dates` when off).
    pub date_pad: bool,
    /// A one-digit hour padded to line up with two (VEIL Transient's Align times; default on, saved as `n` when off).
    pub date_align: bool,
    /// Times in 24-hour form whatever the locale's (default off: the locale's own; saved as `h`).
    pub date_24h: bool,
    /// Video sound: 0..1, and muted.
    pub video_volume: f32,
    pub video_muted: bool,
    /// A video starts playing when it's opened.
    pub video_autoplay: bool,
    /// The video bar counts pictures ("372 / 732") instead of showing timecode.
    pub video_frames: bool,
    /// Videos' AC-3/E-AC-3/DTS/TrueHD sound goes undecoded to a receiver (when the output device takes it).
    pub video_passthrough: bool,
    /// Videos shorter than this many seconds loop (0: none, `u32::MAX`: all).
    pub video_loop_secs: u32,
    /// Every video starts muted (M unmutes it).
    pub video_start_muted: bool,
    /// Long videos (over `RESUME_MIN_SECS`) open where they were left.
    pub video_resume: bool,
    /// How much a notch of the wheel over a video or its bar changes the volume, in % (1-25).
    pub wheel_volume: u32,
    /// How far a mouse's wheel and a touchpad scroll, in % (2026-12-23; `App::roll`).
    pub scroll_mouse: u32,
    pub scroll_touchpad: u32,
    /// Audio files show their waveform (or spectrogram) under the cover; off, the cover alone.
    pub audio_graph: bool,
    /// Audio files show their spectrogram instead of the waveform.
    pub audio_spectrum: bool,
    /// The text editor wraps long lines to its width (Word wrap).
    pub text_wrap: bool,
    /// The text editor's font (family, weight, italic, points), and View's switches: the status bar, line
    /// numbers, spell check, autocorrect, formatted Markdown. Print margins in thousandths of an inch.
    pub text_font: String,
    pub text_font_weight: i32,
    pub text_font_italic: bool,
    pub text_font_pt: f32,
    pub text_status: bool,
    pub text_numbers: bool,
    pub text_spell: bool,
    pub text_autocorrect: bool,
    pub text_markdown: bool,
    pub text_margins: [i32; 4],
    /// The subtitle styles (`substyle.rs`), never empty, and the one the styles card has picked.
    pub subtitle_styles: Vec<crate::substyle::SubStyle>,
    pub subtitle_style: usize,
    /// Settings > Video and audio's Default subtitle style: what every video's subtitles start in;
    /// the Subtitles menu changes it for one video (remembered for that file, `app/subtitles.rs`).
    pub subtitle_style_default: usize,
    /// The batch rename page's presets (`renamer::Preset`, never empty), the one picked, and the options it was
    /// left with (remembered for next time; None: the picked preset's own).
    pub rename_presets: Vec<crate::renamer::Preset>,
    pub rename_preset: usize,
    pub rename_last: Option<crate::renamer::Options>,
    /// Where the batch rename window was last left (it's a window of its own beside the explorer, 3.1.145.0).
    pub rename_window: Option<SavedWindow>,
    /// The UI's main text size in px (Settings > Appearance, TEXT_SIZES): the fonts grow and so do the rows that
    /// hold them; icons keep their size. 12 since 4.0.17.0 (2026-12-23; 12.5 in 4.0.3.0, 13 in 4.0.2.0, a percentage of 12 before).
    pub text_size: f32,
    /// The whole interface's size (Settings > Appearance, UI_SCALES): everything drawn at this times the
    /// monitor's DPI, text, icons and panels alike; a photo at 100 % stays one pixel per pixel.
    pub ui_scale: f32,
    /// How much room rows of text have round them, everywhere (Settings > Appearance, SPACINGS; `gfx::row`).
    pub spacing: f32,
    /// A single click on a photo fades the UI out and another brings it back (clean view). On by default since
    /// 2026-12-15 (off before).
    pub click_hides_ui: bool,
    /// The same for the Inspector's own controls, in an explorer window (off).
    pub click_hides_inspector: bool,
    /// Looker View windows name their file by its whole path in the title bar (off: its name).
    pub viewer_path_title: bool,
    /// A file opens in the Looker View window already open instead of a new one (off).
    pub viewer_one_window: bool,
    /// Clean view takes Minimise, Maximise and Close too (off: they stay).
    pub clean_hides_captions: bool,
    /// Where Looker opens with no tabs to bring back, and where a new tab or Win+E opens (Settings > General):
    /// the last folder listed, This PC, or `start_folder`.
    pub start_at: StartAt,
    pub start_folder: Option<PathBuf>,
    /// The tabs (and panes) as they were come back when Looker opens. On by default.
    pub restore_tabs: bool,
    /// Recycling asks first (one file or several). On by default; deleting for good always asks.
    pub confirm_recycle: bool,
    /// Commands with keys changed from their defaults (Settings > Keybinds, keys.rs).
    pub keybinds: Vec<(crate::keys::Cmd, crate::keys::Keys)>,
    /// What files open with from Looker (Settings > File types, filetypes.rs).
    pub open_with: crate::filetypes::Choices,
    /// Looker View windows' placement and panels (their own; every other setting is shared).
    pub viewer: ViewerSide,
    /// Archives open in a window of their own kind (app/archive/window.rs), not in a viewer window. On by default.
    pub archive_own_window: bool,
    /// Archive windows' placement and folders (their own, as the viewer windows').
    pub archive: ArchiveSide,
    /// An archive's columns (app/archive/columns.rs), and the ones what a search of it found has, once those were changed
    /// (empty until then).
    pub archive_columns: Vec<(crate::explorer::ColKind, f32)>,
    pub archive_find_columns: Vec<(crate::explorer::ColKind, f32)>,
}

/// The text size stepper's smallest, largest and step in px, and the size a new Looker has.
pub const TEXT_SIZES: (f32, f32, f32) = (11.0, 16.0, 0.5);
pub const TEXT_SIZE: f32 = 12.0;
/// The size the interface was laid out at: `gfx::ts()` is the text size over this.
const TEXT_BASE: f32 = 12.0;
/// The interface size stepper's range and step.
pub const UI_SCALES: (f32, f32, f32) = (0.75, 1.5, 0.05);
/// The spacing stepper's range and step.
pub const SPACINGS: (f32, f32, f32) = (0.5, 2.5, 0.1);

impl Settings {
    /// What the fonts, and the rows that hold them, are drawn at (`gfx::ts`).
    pub fn text_scale(&self) -> f32 {
        self.text_size / TEXT_BASE
    }

    /// The nearest text size there is to `px`.
    pub fn text_size_near(px: f32) -> f32 {
        let (lo, hi, step) = TEXT_SIZES;
        ((px / step).round() * step).clamp(lo, hi)
    }

    /// Where the preset picked in a list is after another window changed the list: found by its name, or in the same place
    /// if it was only renamed. None: it was deleted there.
    pub fn pick_after(was: &[String], picked: usize, now: &[String]) -> Option<usize> {
        let name = was.get(picked)?;
        now.iter().position(|n| n == name).or((now.len() >= was.len()).then_some(picked))
    }

    /// Another window's settings, keeping this window's own: its placement, its tabs, which panels show and their
    /// sizes, browse mode (app/multi.rs).
    pub fn adopt_shared(&mut self, from: &Settings) {
        let mut next = from.clone();
        next.window_fields_from(self);
        // The styles card's row is the window's own; the list may have changed.
        let picked = &self.sub_style().name;
        next.subtitle_style = next.subtitle_styles.iter().position(|s| s.name == *picked).unwrap_or(self.subtitle_style).min(next.subtitle_styles.len() - 1);
        *self = next;
    }

    /// Takes `from`'s batch rename settings: presets, the one picked, the options left, the window's place.
    pub fn rename_from(&mut self, from: &Settings) {
        self.rename_presets = from.rename_presets.clone();
        self.rename_preset = from.rename_preset;
        self.rename_last = from.rename_last.clone();
        self.rename_window = from.rename_window;
    }

    /// Takes `from`'s per-window fields: placement, tabs, panes and panels.
    pub fn window_fields_from(&mut self, from: &Settings) {
        self.window = from.window;
        self.tabs = from.tabs.clone();
        self.tab_active = from.tab_active;
        self.tab_layouts = from.tab_layouts.clone();
        self.tabs2 = from.tabs2.clone();
        self.tab_active2 = from.tab_active2;
        self.tab_layouts2 = from.tab_layouts2.clone();
        self.split = from.split;
        self.split_share = from.split_share;
        self.pane_focus = from.pane_focus;
        self.tabs_more = from.tabs_more.clone();
        self.pane_tree = from.pane_tree.clone();
        self.pane_previews = from.pane_previews.clone();
        self.info_visible = from.info_visible;
        self.info_width = from.info_width;
        self.explorer_visible = from.explorer_visible;
        self.explorer_width = from.explorer_width;
        self.browse_share = from.browse_share;
        self.preview_closed = from.preview_closed;
        self.preview_closed2 = from.preview_closed2;
        self.preview_h = from.preview_h;
        self.preview_w = from.preview_w;
        self.inspector_side = from.inspector_side;
        self.strip_visible = from.strip_visible;
        self.strip_height = from.strip_height;
        self.panels2 = from.panels2;
    }

    /// A viewer window's settings: the shared ones, with the viewer windows' placement and panels as its own, one
    /// pane, no tabs, no browse mode.
    pub fn as_viewer(&self) -> Settings {
        let mut s = self.clone();
        let v = self.viewer;
        s.window = v.window;
        s.info_visible = v.info_visible;
        s.info_width = v.info_width;
        s.explorer_visible = v.explorer_visible;
        s.explorer_width = v.explorer_width;
        s.strip_visible = v.strip_visible;
        s.strip_height = v.strip_height;
        s.sidebar_width = v.sidebar_width;
        s.sidebar_rail = v.sidebar_rail;
        s.tabs.clear();
        s.tab_active = 0;
        s.tab_layouts.clear();
        s.tabs2.clear();
        s.tab_active2 = 0;
        s.tab_layouts2.clear();
        s.split = 0;
        s.pane_focus = 0;
        s.tabs_more.clear();
        s.pane_tree.clear();
        s.pane_previews.clear();
        s.browse_share = 0.0;
        s.preview_closed = false;
        s.panels2 = Panels::of(&s);
        s
    }

    /// What a viewer window writes: its own placement and panels as the viewer windows', the explorer windows' as
    /// they were on disk (`disk`).
    fn saved_from_viewer(&self, disk: &Settings) -> Settings {
        let mut out = self.clone();
        out.viewer = ViewerSide {
            window: self.window,
            info_visible: self.info_visible,
            info_width: self.info_width,
            explorer_visible: self.explorer_visible,
            explorer_width: self.explorer_width,
            strip_visible: self.strip_visible,
            strip_height: self.strip_height,
            sidebar_width: self.sidebar_width,
            sidebar_rail: self.sidebar_rail,
        };
        out.window_fields_from(disk);
        out.sidebar_width = disk.sidebar_width;
        out.sidebar_rail = disk.sidebar_rail;
        out
    }

    /// An archive window's settings: a viewer window's with nothing beside the archive, and its own placement.
    pub fn as_archive(&self) -> Settings {
        let mut s = self.as_viewer();
        s.window = self.archive.window;
        s.info_visible = false;
        s.explorer_visible = false;
        s.strip_visible = false;
        s
    }

    /// What an archive window writes: its own placement and folders, the other kinds' as they were on disk.
    fn saved_from_archive(&self, disk: &Settings) -> Settings {
        let mut out = self.saved_from_viewer(disk);
        out.viewer = disk.viewer;
        out.archive = ArchiveSide { window: self.window, ..self.archive };
        out
    }

    /// A viewer window took the settings another window saved: the viewer windows' sidebar is its own.
    pub fn viewer_sidebar(&mut self) {
        self.sidebar_width = self.viewer.sidebar_width;
        self.sidebar_rail = self.viewer.sidebar_rail;
    }

    pub fn sub_style(&self) -> &crate::substyle::SubStyle {
        &self.subtitle_styles[self.subtitle_style.min(self.subtitle_styles.len() - 1)]
    }

    pub fn sub_style_mut(&mut self) -> &mut crate::substyle::SubStyle {
        let i = self.subtitle_style.min(self.subtitle_styles.len() - 1);
        &mut self.subtitle_styles[i]
    }
}

/// The loop lengths the Settings page offers, in seconds.
pub const LOOP_CHOICES: [u32; 6] = [0, 5, 10, 30, 60, u32::MAX];
/// Videos at least this long are resumed where they were left.
pub const RESUME_MIN_SECS: u32 = 300;

pub const EXPLORER_WIDTH: f32 = 320.0;
/// The home page lists this many recent files (it was 12).
pub const RECENT_CAPACITY: usize = 50;
pub const HISTORY_LEN: usize = 10;
pub const HISTORY_MIN: usize = 5;
pub const HISTORY_MAX: usize = 20;
pub const SIDEBAR_WIDTH: f32 = 210.0;
/// The icon strip's flyout's default width: wider than the sidebar's, room for the tree's names.
pub const FLY_WIDTH: f32 = 300.0;
/// The preview under the list: its default share of the window's height (a tad smaller than 0.45).
pub const PREVIEW_H: f32 = 0.4;
/// Beside the list: its default share of its pane's width.
pub const PREVIEW_W: f32 = 0.4;
pub const CACHE_MB: u32 = 512;
/// The choices the Settings page offers for the decode cache.
pub const CACHE_CHOICES: [u32; 5] = [128, 256, 512, 1024, 2048];
pub const STRIP_HEIGHT: f32 = 96.0;
pub const SLIDESHOW_SECONDS: u32 = 4;
fn scroll_speed(v: &str) -> u32 {
    v.parse::<u32>().map_or(100, |n| n.clamp(SCROLL_SPEEDS.0, SCROLL_SPEEDS.1))
}

/// `wheel_volume` by default, and its most.
pub const WHEEL_VOLUME: u32 = 5;
pub const WHEEL_VOLUME_MAX: u32 = 25;
/// A speed as saved before 4.0.25.0, when 100 % was a quarter faster: the old default is the new one, and a speed someone
/// chose stays as fast as it was.
fn old_scroll_speed(v: &str) -> u32 {
    match v.parse::<u32>() {
        Ok(n) if n != 100 => ((n as f32 / SCROLL_FULL / 10.0).round() as u32 * 10).clamp(SCROLL_SPEEDS.0, SCROLL_SPEEDS.1),
        _ => 100,
    }
}

/// How much of the wheel's own travel 100 % is (80 % was the right speed, so it's 100 % now).
pub const SCROLL_FULL: f32 = 0.8;
/// The scroll speeds' least, most and step, in %.
pub const SCROLL_SPEEDS: (u32, u32, u32) = (20, 300, 10);
pub const STRIP_MIN: f32 = 56.0;
pub const STRIP_MAX: f32 = 480.0;

pub const INFO_WIDTH: f32 = 320.0;
pub const INFO_MIN: f32 = 260.0;
/// The explorer card's narrowest: a tad wider than the info card's, so its columns and footer fit.
pub const EXPLORER_MIN: f32 = 450.0;
pub const INFO_MAX: f32 = 640.0;
/// A pane's tabs read back at launch.
pub const MAX_TABS: usize = 250;

/// Where Looker opens with no tabs to bring back, and where a new tab or Win+E opens (Settings > General).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StartAt {
    /// The folder last listed (what Looker always did before the setting).
    #[default]
    Last,
    ThisPc,
    /// `Settings::start_folder`.
    Folder,
}

impl StartAt {
    pub const ALL: [StartAt; 3] = [StartAt::Last, StartAt::ThisPc, StartAt::Folder];

    pub fn key(self) -> &'static str {
        match self {
            StartAt::Last => "last",
            StartAt::ThisPc => "pc",
            StartAt::Folder => "folder",
        }
    }

    pub fn parse(v: &str) -> StartAt {
        StartAt::ALL.into_iter().find(|s| s.key() == v).unwrap_or_default()
    }
}

/// The colour of Looker's own icon on the taskbar (Settings > Appearance).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TaskbarIcon {
    /// Black on a light taskbar, white on a dark one.
    #[default]
    Windows,
    White,
    Black,
}

impl TaskbarIcon {
    /// As the Settings drop-down lists them.
    pub const ALL: [TaskbarIcon; 3] = [TaskbarIcon::Windows, TaskbarIcon::White, TaskbarIcon::Black];

    pub fn key(self) -> &'static str {
        match self {
            TaskbarIcon::Windows => "windows",
            TaskbarIcon::White => "white",
            TaskbarIcon::Black => "black",
        }
    }

    pub fn parse(v: &str) -> TaskbarIcon {
        TaskbarIcon::ALL.into_iter().find(|s| s.key() == v).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskbarIcon::Windows => "Follow Windows",
            TaskbarIcon::White => "White",
            TaskbarIcon::Black => "Black",
        }
    }

    /// Whether it's the black one, with the taskbar light or not.
    pub fn black(self, taskbar_light: bool) -> bool {
        match self {
            TaskbarIcon::Windows => taskbar_light,
            TaskbarIcon::White => false,
            TaskbarIcon::Black => true,
        }
    }
}

/// What Windows draws behind the window where Looker's frame is see-through (Settings > Appearance).
/// Acrylic is glass: a blur of whatever is behind the window (other windows, a live wallpaper). Mica was offered
/// too until 3.0.27.0: it only tints from Windows' own desktop wallpaper, never what's behind,
/// so with a live wallpaper app drawing the desktop it was a flat grey. A saved `mica` reads as Acrylic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backdrop {
    Off,
    Acrylic,
}

impl Backdrop {
    /// As the Settings drop-down lists them.
    pub const ALL: [Backdrop; 2] = [Backdrop::Off, Backdrop::Acrylic];

    pub fn key(self) -> &'static str {
        match self {
            Backdrop::Off => "off",
            Backdrop::Acrylic => "acrylic",
        }
    }

    pub fn from_key(k: &str) -> Backdrop {
        match k {
            "off" => Backdrop::Off,
            _ => Backdrop::Acrylic,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Backdrop::Off => "Off",
            Backdrop::Acrylic => "Acrylic",
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings { window: None, remember_window: true, sort: Sort { field: crate::folder::SortField::Date, descending: true }, info_visible: false, info_width: INFO_WIDTH, explorer_visible: false, explorer_width: 0.0, wheel_navigates: false, zoom_center: false, dblclick_photo_fullscreen: false, dblclick_video_zoom: false, theme: crate::theme::ThemeId::Black, theme_follow: false, theme_dark: crate::theme::ThemeId::Black, theme_light: crate::theme::ThemeId::Light, viewer_theme: ViewerTheme::default(), bars_opaque: false, title_wordmark: false, title_bar: false, accent: crate::theme::Accent::DEFAULT, accent_custom: crate::theme::DEFAULT_CUSTOM, checkerboard: true, checkerboard_video: false, backdrop: Backdrop::Acrylic, cache_mb: CACHE_MB, recents_enabled: true, recents: Vec::new(), strip_visible: false, strip_height: STRIP_HEIGHT, strip_fill: false, page_map: true, explorer_other_files: true, slideshow_seconds: SLIDESHOW_SECONDS, default_hint_dismissed: false, bookmarks: Vec::new(), visited: Vec::new(), history_len: HISTORY_LEN, explorer_group: crate::explorer::Group::Mixed, browse_share: 0.0, preview_closed: false, preview_closed2: true, preview_h: PREVIEW_H, preview_w: PREVIEW_W, inspector_side: InspectorSide::Auto, panels2: Panels { side: InspectorSide::Auto, preview_h: PREVIEW_H, preview_w: PREVIEW_W, info_visible: false, info_width: INFO_WIDTH, strip_visible: false, strip_height: STRIP_HEIGHT }, explorer_columns: crate::explorer::ColKind::defaults(), sidebar_width: SIDEBAR_WIDTH, sidebar_rail: false, fly_width: FLY_WIDTH, explorer_subfolders: false, explorer_hidden: false, explorer_status_bar: true, explorer_folder_sizes: true, explorer_stripes: true, cloud_icons: true, sidebar_stripes: false, sidebar_drive_space: true, histogram_folded: false, status_open: false, palette_width: 0.0, palette_height: 0.0, menu_height: 0.0, popup_height: 0.0, taskbar_folder_icon: true, taskbar_icon: TaskbarIcon::Windows, shell_menu_items: true, spring_folders: true, enter_searches: true, space_previews: true, welcome_seen: 0, search_index: true, index_kinds: crate::index::Kinds::DEFAULT, index_drives: Vec::new(), explorer_height: 1, explorer_xsort: None, explorer_group_by: None, explorer_layout: crate::explorer::Layout::List, explorer_column_w: crate::explorer::COLUMN_W, explorer_view_layout: crate::explorer::Layout::List, views: Vec::new(), sidebar_order: crate::explorer::SideSection::DEFAULT.to_vec(), sidebar_closed: Vec::new(), tag_orders: Default::default(), cloud_order: Vec::new(), places_order: Vec::new(), storage_order: Vec::new(), network_order: Vec::new(), sidebar_hidden: Vec::new(), sidebar_added: Vec::new(), tabs: Vec::new(), tab_active: 0, tab_layouts: Vec::new(), tabs2: Vec::new(), tab_active2: 0, tab_layouts2: Vec::new(), split: 0, split_share: 0.5, pane_focus: 0, tabs_more: Vec::new(), pane_tree: String::new(), pane_previews: Vec::new(), date_show_date: true, date_show_time: true, date_two_digit_year: true, date_pad: true, date_align: true, date_24h: false, video_volume: 0.8, video_muted: false, video_autoplay: true, video_frames: false, video_passthrough: false, video_loop_secs: 10, video_start_muted: false, video_resume: true, wheel_volume: WHEEL_VOLUME, scroll_mouse: 100, scroll_touchpad: 100, audio_graph: false, audio_spectrum: false, text_wrap: true, text_font: "Consolas".into(), text_font_weight: 400, text_font_italic: false, text_font_pt: 10.5, text_status: true, text_numbers: true, text_spell: true, text_autocorrect: true, text_markdown: true, text_margins: [750, 1000, 750, 1000], subtitle_styles: crate::substyle::presets(), subtitle_style: 0, subtitle_style_default: 0, rename_presets: crate::renamer::presets(), rename_preset: 0, rename_last: None, rename_window: None, text_size: TEXT_SIZE, ui_scale: 1.0, spacing: 1.0, click_hides_ui: true, click_hides_inspector: false, viewer_path_title: false, viewer_one_window: false, clean_hides_captions: false, start_at: StartAt::Last, start_folder: None, restore_tabs: true, confirm_recycle: true, keybinds: Vec::new(), open_with: crate::filetypes::Choices::default(), viewer: ViewerSide::default(), archive_own_window: true, archive: ArchiveSide::default(), archive_columns: crate::explorer::ColKind::archive_defaults(), archive_find_columns: Vec::new() }
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

impl Settings {
    /// A file was shown in a Looker View window: to the front of the recent list (once, case-insensitively),
    /// trimmed to capacity. False when nothing changed (it was already first, or recents are off).
    pub fn push_recent(&mut self, path: &std::path::Path) -> bool {
        if !self.recents_enabled || self.recents.first().is_some_and(|f| same_file(f, path)) {
            return false;
        }
        self.recents.retain(|r| !same_file(r, path));
        self.recents.insert(0, path.to_path_buf());
        self.recents.truncate(RECENT_CAPACITY);
        true
    }

    pub fn remove_recent(&mut self, path: &std::path::Path) {
        self.recents.retain(|r| !same_file(r, path));
    }

    /// The explorer listed a folder: to the front of its History. False when it was already first.
    pub fn push_visited(&mut self, path: &std::path::Path) -> bool {
        if self.visited.first().is_some_and(|f| same_file(f, path)) {
            return false;
        }
        self.visited.retain(|r| !same_file(r, path));
        self.visited.insert(0, path.to_path_buf());
        self.visited.truncate(self.history_len);
        true
    }

    pub fn is_bookmarked(&self, path: &std::path::Path) -> bool {
        self.bookmarks.iter().any(|b| same_file(b, path))
    }

    /// Adds or removes a bookmark; returns whether it's bookmarked now.
    pub fn toggle_bookmark(&mut self, path: &std::path::Path) -> bool {
        if self.is_bookmarked(path) {
            self.bookmarks.retain(|b| !same_file(b, path));
            false
        } else {
            self.bookmarks.push(path.to_path_buf());
            true
        }
    }

    /// Adds `pins` (File Explorer's Quick access, in its order) to the end of the bookmarks, leaving out any already
    /// bookmarked and any in `skip` (the sidebar's Places shows those). Returns how many went in.
    pub fn import_bookmarks(&mut self, pins: &[PathBuf], skip: &[PathBuf]) -> usize {
        let before = self.bookmarks.len();
        for p in pins {
            if !self.is_bookmarked(p) && !skip.iter().any(|s| same_file(s, p)) {
                self.bookmarks.push(p.clone());
            }
        }
        self.bookmarks.len() - before
    }

    /// While a theme follows Windows (the main one, the viewer windows' own), picks its dark or light one to match
    /// Windows' app mode. True if that changed either (VEIL's screenshot app's).
    pub fn follow_windows(&mut self) -> bool {
        if !self.theme_follow && !self.viewer_theme.follow {
            return false;
        }
        let light = crate::theme::windows_light();
        let before = (self.theme, self.viewer_theme.theme);
        if self.theme_follow {
            self.theme = if light { self.theme_light } else { self.theme_dark };
        }
        let vt = &mut self.viewer_theme;
        if vt.follow {
            vt.theme = if light { vt.light } else { vt.dark };
        }
        before != (self.theme, self.viewer_theme.theme)
    }

    /// Both kinds of window's themes match Windows.
    pub fn themes_follow(&self) -> bool {
        self.theme_follow && self.viewer_theme.follow
    }

    /// Has both kinds of window's themes match Windows, or neither. The theme in use becomes the pick for its side, so
    /// nothing changes until Windows does (VEIL's screenshot app's).
    pub fn match_windows(&mut self, on: bool) {
        let vt = &mut self.viewer_theme;
        for (follow, now, dark, light) in [(&mut self.theme_follow, self.theme, &mut self.theme_dark, &mut self.theme_light), (&mut vt.follow, vt.theme, &mut vt.dark, &mut vt.light)] {
            if on && !*follow {
                *(if now.theme().dark { dark } else { light }) = now;
            }
            *follow = on;
        }
        self.follow_windows();
    }

    /// The theme a window draws in: a Looker View window (`viewer`) its own while viewer windows have one, every
    /// other window the main theme.
    pub fn window_theme(&self, viewer: bool) -> crate::theme::ThemeId {
        if viewer { self.viewer_theme.theme } else { self.theme }
    }

    /// The explorer's default view (a folder without a saved view of its own shows it).
    pub fn default_view(&self) -> crate::explorer::View {
        crate::explorer::View {
            group: self.explorer_group,
            subfolders: self.explorer_subfolders,
            other_files: self.explorer_other_files,
            height: self.explorer_height,
            columns: self.explorer_columns.clone(),
            sort: self.sort,
            xsort: self.explorer_xsort,
            by: self.explorer_group_by,
            layout: self.explorer_view_layout,
            column_w: self.explorer_column_w,
            status_bar: self.explorer_status_bar,
        }
    }

    pub fn set_default_view(&mut self, v: &crate::explorer::View) {
        self.explorer_group = v.group;
        self.explorer_subfolders = v.subfolders;
        self.explorer_other_files = v.other_files;
        self.explorer_height = v.height;
        self.explorer_columns = v.columns.clone();
        self.sort = v.sort;
        self.explorer_xsort = v.xsort;
        self.explorer_group_by = v.by;
        if v.layout != crate::explorer::Layout::Columns {
            self.explorer_view_layout = v.layout;
        }
        self.explorer_column_w = v.column_w;
        self.explorer_status_bar = v.status_bar;
    }

    /// The order `sec`'s rows were dragged into, for the sections kept by place key.
    pub fn section_order(&mut self, sec: crate::explorer::SideSection) -> Option<&mut Vec<String>> {
        use crate::explorer::SideSection;
        match sec {
            SideSection::Cloud => Some(&mut self.cloud_order),
            SideSection::Places => Some(&mut self.places_order),
            SideSection::Storage => Some(&mut self.storage_order),
            SideSection::Network => Some(&mut self.network_order),
            SideSection::Favourites | SideSection::Colours => sec.tag_index().and_then(|i| self.tag_orders.get_mut(i)),
            SideSection::Bookmarks | SideSection::History => None,
        }
    }

    /// A folder was renamed or moved through Looker: bookmarks, folders added to the sidebar, History and saved views
    /// at or under it follow.
    pub fn folder_moved(&mut self, from: &std::path::Path, to: &std::path::Path) -> bool {
        let mut changed = false;
        for p in self.bookmarks.iter_mut().chain(self.visited.iter_mut()).chain(self.views.iter_mut().map(|v| &mut v.path)) {
            if let Some(n) = crate::explorer::rebase(p, from, to) {
                *p = n;
                changed = true;
            }
        }
        if let Some(n) = self.start_folder.as_deref().and_then(|p| crate::explorer::rebase(p, from, to)) {
            self.start_folder = Some(n);
            changed = true;
        }
        for p in &mut self.recents {
            if let Some(n) = crate::explorer::rebase(p, from, to) {
                *p = n;
                changed = true;
            }
        }
        // `places:F:\Work`: the path after the section's name; its section's order has it too.
        for a in self.sidebar_added.iter_mut().chain(&mut self.sidebar_hidden) {
            if let Some((sec, path)) = a.split_once(':') {
                if let Some(n) = crate::explorer::rebase(std::path::Path::new(path), from, to) {
                    *a = format!("{sec}:{}", n.display());
                    changed = true;
                }
            }
        }
        let orders = [&mut self.cloud_order, &mut self.places_order, &mut self.storage_order, &mut self.network_order];
        for t in orders.into_iter().flatten().chain(&mut self.tabs) {
            if let Some(n) = crate::explorer::rebase(std::path::Path::new(t.as_str()), from, to) {
                *t = n.display().to_string();
                changed = true;
            }
        }
        changed
    }
}

/// Looker's own data folder (settings, the rendered wallpaper): the package's LocalState when packaged,
/// else `%LOCALAPPDATA%\Looker\native`. Not the shared path when packaged: the package's file system view
/// would read a dev build's settings there and the C# app's settings would never be migrated.
pub fn data_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        Some(match crate::store::family_name() {
            Some(family) => base.join("Packages").join(family).join("LocalState"),
            None => base.join("Looker").join("native"),
        })
    })
    .clone()
}

fn file() -> Option<PathBuf> {
    Some(data_dir()?.join("settings.txt"))
}

/// A number of the file's. NaN and infinity aren't (they pass every `clamp` and would be saved back).
fn num(v: &str) -> Result<f32, ()> {
    v.trim_ascii().parse::<f32>().ok().filter(|x| x.is_finite()).ok_or(())
}

pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    s.welcome_seen = crate::app::SEEN_VIEWER;
    let mut old_collections: Vec<u8> = Vec::new();
    // A file from before the File types page has no lines of it: Windows' default apps, as before (archives in Looker).
    s.open_with = crate::filetypes::Choices::existing();
    // The first style line replaces the presets; before styles, `subtitle_size` was the one setting.
    let (mut styles_read, mut legacy_size, mut styles_v) = (false, None, 1);
    let mut style_default: Option<usize> = None;
    // The first preset line replaces Looker's presets.
    let mut presets_read = false;
    let (mut view3_at, mut view_layout): (Vec<usize>, Option<crate::explorer::Layout>) = (Vec::new(), None);
    // The views read from `view5=` lines and later (the ones that know their status bar).
    let mut status_at: Vec<usize> = Vec::new();
    let mut accent_v = 1;
    // A file from before viewer windows always had their own theme: they keep the one they drew in (the main one).
    let mut viewer_own = false;
    // A file from before each pane had its own panels: the second pane's start as the first's.
    let mut panels2_read = false;
    // A file from before viewer windows had their own sidebar: theirs starts as the explorer windows'.
    let mut viewer_sidebar_read = false;
    // A file from 4.0.59.0 to 4.0.62.0, which put the Status column in cloud folders by themselves.
    let mut status_col_auto = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        // (A folder's name can end in a no-break or a wide space, which `trim` takes too.)
        let v = v.trim_ascii();
        match k.trim() {
            "window" => {
                let n: Vec<i32> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if n.len() == 5 && n[2] > n[0] && n[3] > n[1] {
                    s.window = Some(SavedWindow { left: n[0], top: n[1], right: n[2], bottom: n[3], maximized: n[4] != 0 });
                }
            }
            "remember_window" => s.remember_window = v != "0" && !v.eq_ignore_ascii_case("false"),
            "sort" => s.sort = Sort::parse(v).unwrap_or(Settings::default().sort),
            "info_visible" => s.info_visible = v == "1",
            "info_width" => s.info_width = num(v).map_or(INFO_WIDTH, |w| w.clamp(INFO_MIN, INFO_MAX)),
            "explorer_visible" => s.explorer_visible = v == "1",
            "explorer_width" => s.explorer_width = num(v).map_or(0.0, |w| if w <= 0.0 || w == EXPLORER_WIDTH { 0.0 } else { w.clamp(EXPLORER_MIN, INFO_MAX) }),
            "wheel" => s.wheel_navigates = v == "navigate",
            "zoom_anchor" => s.zoom_center = v == "center",
            "double_click_photo" => s.dblclick_photo_fullscreen = v == "fullscreen",
            "double_click_video" => s.dblclick_video_zoom = v == "zoom",
            "video_volume" => s.video_volume = num(v).map_or(0.8, |x| x.clamp(0.0, 1.0)),
            "video_muted" => s.video_muted = v == "1",
            "audio_graph" => s.audio_graph = v == "1",
            "audio_spectrum" => s.audio_spectrum = v == "1",
            "text_wrap" => s.text_wrap = v != "0",
            "text_font" if !v.trim().is_empty() => s.text_font = v.trim().to_string(),
            "text_font_weight" => s.text_font_weight = v.parse::<i32>().map_or(400, |w| w.clamp(100, 900)),
            "text_font_italic" => s.text_font_italic = v == "1",
            "text_font_pt" => s.text_font_pt = num(v).map_or(10.5, |p| p.clamp(6.0, 96.0)),
            "text_status" => s.text_status = v != "0",
            "text_numbers" => s.text_numbers = v != "0",
            "text_spell" => s.text_spell = v != "0",
            "text_autocorrect" => s.text_autocorrect = v != "0",
            "text_markdown" => s.text_markdown = v != "0",
            "text_margins" => {
                let m: Vec<i32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if m.len() == 4 {
                    s.text_margins = [m[0], m[1], m[2], m[3]];
                }
            }
            "video_autoplay" => s.video_autoplay = v != "0",
            "video_frames" => s.video_frames = v != "0",
            "video_passthrough" => s.video_passthrough = v != "0",
            "video_loop" => s.video_loop_secs = if v == "always" { u32::MAX } else { v.parse().unwrap_or(10) },
            "video_start_muted" => s.video_start_muted = v == "1",
            "video_resume" => s.video_resume = v != "0",
            // (Written by older builds only: a file has these or the two under them.)
            "scroll_mouse" => s.scroll_mouse = old_scroll_speed(v),
            "scroll_touchpad" => s.scroll_touchpad = old_scroll_speed(v),
            "scroll_speed_mouse" => s.scroll_mouse = scroll_speed(v),
            "scroll_speed_touchpad" => s.scroll_touchpad = scroll_speed(v),
            "wheel_volume" => s.wheel_volume = v.parse::<u32>().map_or(WHEEL_VOLUME, |n| n.clamp(1, WHEEL_VOLUME_MAX)),
            "subtitle_size" => legacy_size = num(v).ok(),
            "subtitle_style" => {
                if !styles_read {
                    s.subtitle_styles.clear();
                    styles_read = true;
                }
                if s.subtitle_styles.len() < 100 {
                    s.subtitle_styles.extend(crate::substyle::SubStyle::from_line(v));
                }
            }
            "subtitle_style_active" => s.subtitle_style = v.parse().unwrap_or(0),
            "subtitle_style_default" => style_default = v.parse().ok(),
            "subtitle_styles_v" => styles_v = v.parse().unwrap_or(1),
            "rename_preset" => {
                if !presets_read {
                    s.rename_presets.clear();
                    presets_read = true;
                }
                if s.rename_presets.len() < crate::renamer::MAX_PRESETS {
                    s.rename_presets.extend(crate::renamer::Preset::from_line(v));
                }
            }
            "rename_preset_active" => s.rename_preset = v.parse().unwrap_or(0),
            "rename_last" => s.rename_last = Some(crate::renamer::Options::from_line(v)),
            "rename_window" => {
                let n: Vec<i32> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if n.len() == 4 && n[2] > n[0] && n[3] > n[1] {
                    s.rename_window = Some(SavedWindow { left: n[0], top: n[1], right: n[2], bottom: n[3], maximized: false });
                }
            }
            "accent_v" => accent_v = v.parse().unwrap_or(1),
            "click_hides_ui" => s.click_hides_ui = v == "1",
            "click_hides_inspector" => s.click_hides_inspector = v == "1",
            "viewer_path_title" => s.viewer_path_title = v == "1",
            "viewer_one_window" => s.viewer_one_window = v == "1",
            "clean_hides_captions" => s.clean_hides_captions = v == "1",
            "start_at" => s.start_at = StartAt::parse(v),
            "start_folder" if !v.is_empty() => s.start_folder = Some(PathBuf::from(v)),
            "restore_tabs" => s.restore_tabs = v != "0",
            "confirm_recycle" => s.confirm_recycle = v != "0",
            k if k.starts_with("open.") => s.open_with.read(&k[5..], v),
            k if k.starts_with("key.") => {
                if let Some(b) = crate::keys::parse_line(&k[4..], v) {
                    s.keybinds.retain(|o| o.0 != b.0);
                    s.keybinds.push(b);
                }
            }
            "ui_scale" => s.ui_scale = num(v).ok().map_or(1.0, |x| x.clamp(UI_SCALES.0, UI_SCALES.1)),
            "spacing" => s.spacing = num(v).ok().map_or(1.0, |x| x.clamp(SPACINGS.0, SPACINGS.1)),
            "text_size" => s.text_size = num(v).ok().map_or(TEXT_SIZE, Settings::text_size_near),
            // Before 4.0.2.0: a scale of 12 px. Left at 100 %, it takes the new default.
            "text_scale" => s.text_size = num(v).ok().filter(|x| x.is_finite() && (x - 1.0).abs() > 0.001).map_or(TEXT_SIZE, |x| Settings::text_size_near(x * TEXT_BASE)),
            "theme" => s.theme = crate::theme::ThemeId::parse(v).unwrap_or(crate::theme::ThemeId::Black),
            "theme_follow" => s.theme_follow = v != "0",
            "theme_dark" => s.theme_dark = crate::theme::ThemeId::parse(v).filter(|t| t.theme().dark).unwrap_or(crate::theme::ThemeId::Black),
            "theme_light" => s.theme_light = crate::theme::ThemeId::parse(v).filter(|t| !t.theme().dark).unwrap_or(crate::theme::ThemeId::Light),
            "viewer_theme_own" => viewer_own = v == "1",
            "viewer_theme" => s.viewer_theme.theme = crate::theme::ThemeId::parse(v).unwrap_or(crate::theme::ThemeId::Black),
            "viewer_theme_follow" => s.viewer_theme.follow = v == "1",
            "viewer_theme_dark" => s.viewer_theme.dark = crate::theme::ThemeId::parse(v).filter(|t| t.theme().dark).unwrap_or(crate::theme::ThemeId::Black),
            "viewer_theme_light" => s.viewer_theme.light = crate::theme::ThemeId::parse(v).filter(|t| !t.theme().dark).unwrap_or(crate::theme::ThemeId::Light),
            // Its setting is gone: off for everyone, a saved "1" included.
            "bars_opaque" => {}
            "title_wordmark" => s.title_wordmark = v == "1",
            "title_bar" => s.title_bar = v == "1",
            "accent" => s.accent = crate::theme::Accent::parse(v).unwrap_or(crate::theme::Accent::DEFAULT),
            "accent_custom" => s.accent_custom = u32::from_str_radix(v.trim_start_matches('#'), 16).map_or(crate::theme::DEFAULT_CUSTOM, |c| c & 0xFF_FFFF),
            "checkerboard" => s.checkerboard = v != "0",
            "checkerboard_video" => s.checkerboard_video = v != "0",
            // 3.0.21.0-3.0.22.0's switch: on meant glass, which only Acrylic gives (see `Backdrop`).
            "mica" => s.backdrop = if v != "0" { Backdrop::Acrylic } else { Backdrop::Off },
            "backdrop" => s.backdrop = Backdrop::from_key(v),
            "cache_mb" => s.cache_mb = v.parse::<u32>().map_or(CACHE_MB, |m| m.clamp(128, 2048)),
            "recents_enabled" => s.recents_enabled = v != "0",
            "recent" if !v.is_empty() && s.recents.len() < RECENT_CAPACITY => s.recents.push(PathBuf::from(v)),
            "strip_visible" => s.strip_visible = v == "1",
            "strip_height" => s.strip_height = num(v).map_or(STRIP_HEIGHT, |h| h.clamp(STRIP_MIN, STRIP_MAX)),
            "strip_fill" => s.strip_fill = v == "1",
            "page_map" => s.page_map = v == "1",
            // Both always on: the explorer's since 2026-11-10, the strip's since 2026-12-15 (the filter narrows
            // it, and Looker opens nearly everything). An old line of either is read and dropped.
            "strip_other_files" | "explorer_other_files" => {}
            "default_hint_dismissed" => s.default_hint_dismissed = v == "1",
            "slideshow_seconds" => s.slideshow_seconds = v.parse::<u32>().map_or(SLIDESHOW_SECONDS, |n| n.clamp(1, 120)),
            "bookmark" if !v.is_empty() => s.bookmarks.push(PathBuf::from(v)),
            "visited" if !v.is_empty() && s.visited.len() < HISTORY_MAX => s.visited.push(PathBuf::from(v)),
            "history_length" => s.history_len = v.parse::<usize>().map_or(HISTORY_LEN, |n| n.clamp(HISTORY_MIN, HISTORY_MAX)),
            "explorer_group" => s.explorer_group = crate::explorer::Group::parse(v).unwrap_or_default(),
            "sidebar_width" => s.sidebar_width = num(v).map_or(SIDEBAR_WIDTH, |w| w.clamp(150.0, 420.0)),
            "sidebar_rail" => s.sidebar_rail = v == "1",
            "sidebar_fly_width" => s.fly_width = num(v).map_or(FLY_WIDTH, |w| w.clamp(200.0, 640.0)),
            "preview_closed" => s.preview_closed = v == "1",
            "preview_closed2" => s.preview_closed2 = v == "1",
            "preview_h" => s.preview_h = num(v).map_or(PREVIEW_H, |f| f.clamp(0.1, 0.9)),
            "preview_w" => s.preview_w = num(v).map_or(PREVIEW_W, |f| f.clamp(0.1, 0.9)),
            "inspector_side" => s.inspector_side = InspectorSide::parse(v),
            "preview_w2" => s.panels2.preview_w = num(v).map_or(PREVIEW_W, |f| f.clamp(0.1, 0.9)),
            "inspector_side2" => s.panels2.side = InspectorSide::parse(v),
            "preview_h2" => {
                s.panels2.preview_h = num(v).map_or(PREVIEW_H, |f| f.clamp(0.1, 0.9));
                panels2_read = true;
            }
            "info_visible2" => s.panels2.info_visible = v == "1",
            "info_width2" => s.panels2.info_width = num(v).map_or(INFO_WIDTH, |w| w.clamp(INFO_MIN, INFO_MAX)),
            "strip_visible2" => s.panels2.strip_visible = v == "1",
            "strip_height2" => s.panels2.strip_height = num(v).map_or(STRIP_HEIGHT, |h| h.clamp(STRIP_MIN, STRIP_MAX)),
            "viewer_window" => {
                let n: Vec<i32> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if n.len() == 5 && n[2] > n[0] && n[3] > n[1] {
                    s.viewer.window = Some(SavedWindow { left: n[0], top: n[1], right: n[2], bottom: n[3], maximized: n[4] != 0 });
                }
            }
            "archive_own_window" => s.archive_own_window = v != "0",
            "archive_window" => {
                let n: Vec<i32> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if n.len() == 5 && n[2] > n[0] && n[3] > n[1] {
                    s.archive.window = Some(SavedWindow { left: n[0], top: n[1], right: n[2], bottom: n[3], maximized: n[4] != 0 });
                }
            }
            "archive_columns" => s.archive_columns = crate::explorer::ColKind::parse_archive(v),
            "archive_find_columns" if !v.trim().is_empty() => s.archive_find_columns = crate::explorer::ColKind::parse_archive(v),
            "archive_tree" => s.archive.tree = v != "0",
            "archive_tree_width" => s.archive.tree_width = num(v).map_or(TREE_WIDTH, |w| w.clamp(TREE_WIDTHS.0, TREE_WIDTHS.1)),
            "viewer_info_visible" => s.viewer.info_visible = v == "1",
            "viewer_info_width" => s.viewer.info_width = num(v).map_or(INFO_WIDTH, |w| w.clamp(INFO_MIN, INFO_MAX)),
            "viewer_explorer_visible" => s.viewer.explorer_visible = v == "1",
            "viewer_explorer_width" => s.viewer.explorer_width = num(v).map_or(0.0, |w| if w <= 0.0 { 0.0 } else { w.clamp(EXPLORER_MIN, 8000.0) }),
            "viewer_strip_visible" => s.viewer.strip_visible = v == "1",
            "viewer_strip_height" => s.viewer.strip_height = num(v).map_or(STRIP_HEIGHT, |h| h.clamp(STRIP_MIN, STRIP_MAX)),
            "viewer_sidebar_width" => {
                s.viewer.sidebar_width = num(v).unwrap_or(SIDEBAR_WIDTH);
                viewer_sidebar_read = true;
            }
            "viewer_sidebar_rail" => s.viewer.sidebar_rail = v == "1",
            "explorer_columns" => s.explorer_columns = crate::explorer::ColKind::parse_list(v),
            "explorer_subfolders" => s.explorer_subfolders = v == "1",
            "explorer_hidden" => s.explorer_hidden = v == "1",
            "explorer_status_bar" => s.explorer_status_bar = v != "0",
            "explorer_folder_sizes" => s.explorer_folder_sizes = v != "0",
            "explorer_stripes" => s.explorer_stripes = v != "0",
            "cloud_icons" => s.cloud_icons = v != "0",
            // (No longer written, so this happens once.)
            "cloud_status" => status_col_auto = true,
            // (Its own key since 4.0.33.0: 4.0.32.0 saved it on, its default then, for everyone.)
            "sidebar_row_stripes" => s.sidebar_stripes = v != "0",
            "sidebar_drive_space" => s.sidebar_drive_space = v != "0",
            "histogram_folded" => s.histogram_folded = v != "0",
            "status_open" => s.status_open = v == "1",
            "palette_height" => s.palette_height = num(v).ok().filter(|h| h.is_finite() && *h >= 0.0).unwrap_or(0.0),
            "popup_height" => s.popup_height = num(v).ok().filter(|h| h.is_finite() && *h >= 0.0).unwrap_or(0.0),
            "menu_height" => s.menu_height = num(v).ok().filter(|h| h.is_finite() && *h >= 0.0).unwrap_or(0.0),
            "palette_width" => s.palette_width = num(v).ok().filter(|w| w.is_finite() && *w >= 0.0).unwrap_or(0.0),
            "taskbar_folder_icon" => s.taskbar_folder_icon = v != "0",
            "taskbar_icon" => s.taskbar_icon = TaskbarIcon::parse(v),
            "explorer_shell_items" => s.shell_menu_items = v != "0",
            "explorer_spring" => s.spring_folders = v != "0",
            "explorer_enter_search" => s.enter_searches = v != "0",
            "space_previews" => s.space_previews = v != "0",
            "welcome" => s.welcome_seen = v.parse().unwrap_or(3),
            "search_index" => s.search_index = v == "1",
            "index_ssds" => s.index_kinds.ssd = v != "0",
            "index_hdds" => s.index_kinds.hdd = v == "1",
            "index_network" => s.index_kinds.network = v == "1",
            "index_drives" => s.index_drives = v.split_whitespace().filter_map(|d| d.split_once(':')).map(|(id, on)| (id.to_string(), on == "1")).collect(),
            "explorer_height" => s.explorer_height = v.parse::<u8>().map_or(1, |h| h.clamp(1, crate::explorer::HEIGHT_MAX)),
            "explorer_xsort" => s.explorer_xsort = crate::explorer::parse_xsort(v),
            "explorer_group_by" => s.explorer_group_by = crate::listgroups::parse(v),
            // Before views kept their sort: the default's at the time (its `sort=` line comes first).
            "view" => s.views.extend(crate::explorer::SavedView::parse_v1(v, s.sort)),
            "view2" => s.views.extend(crate::explorer::SavedView::parse(v)),
            // A view3 line's layout was never used (layouts were the tab's): the default's takes its place below.
            "view3" => {
                if let Some(sv) = crate::explorer::SavedView::parse3(v) {
                    view3_at.push(s.views.len());
                    s.views.push(sv);
                }
            }
            "view4" => s.views.extend(crate::explorer::SavedView::parse3(v)),
            "view5" | "view6" => {
                if let Some(sv) = if k == "view6" { crate::explorer::SavedView::parse6(v) } else { crate::explorer::SavedView::parse5(v) } {
                    status_at.push(s.views.len());
                    s.views.push(sv);
                }
            }
            "explorer_view_layout" => view_layout = Some(crate::explorer::Layout::from_key(v)),
            "explorer_layout" => (s.explorer_layout, s.explorer_column_w) = crate::explorer::Layout::parse(v),
            "sidebar_order" => s.sidebar_order = crate::explorer::SideSection::parse_list(v),
            "sidebar_closed" => s.sidebar_closed = crate::explorer::SideSection::parse_set(v),
            // Before 4.0.25.0: Collections' rows as dragged, 0 Favourites and 1 + a colour. They're sections now.
            "collection_order" => old_collections = v.split(',').filter_map(|k| k.trim().parse::<u8>().ok()).collect(),
            "cloud_order" => s.cloud_order = order_list(v),
            "places_order" => s.places_order = order_list(v),
            "storage_order" => s.storage_order = order_list(v),
            "network_order" => s.network_order = order_list(v),
            "sidebar_hidden" => s.sidebar_hidden = order_list(v),
            "sidebar_added" => s.sidebar_added = order_list(v),
            "tab" if !v.is_empty() && s.tabs.len() < MAX_TABS => s.tabs.push(v.to_string()),
            "tab_active" => s.tab_active = v.parse().unwrap_or(0),
            "tab2" if !v.is_empty() && s.tabs2.len() < MAX_TABS => s.tabs2.push(v.to_string()),
            "tab_active2" => s.tab_active2 = v.parse().unwrap_or(0),
            "tab_layouts2" => s.tab_layouts2 = v.split(',').filter(|k| !k.is_empty()).take(MAX_TABS).map(|k| crate::explorer::Layout::parse(k).0).collect(),
            "split" => s.split = v.parse::<u8>().unwrap_or(0).min(2),
            "split_share" => s.split_share = num(v).map_or(0.5, |f| f.clamp(0.1, 0.9)),
            "pane_focus" => s.pane_focus = v.parse::<u8>().unwrap_or(0).min(11),
            "pane_tree" => s.pane_tree = v.chars().filter(|c| matches!(c, '*' | 'H' | 'V' | '(' | ')' | ',' | '.' | '0'..='9')).take(200).collect(),
            "pane_preview" => {
                let f: Vec<&str> = v.split(' ').collect();
                // (The last two since 4.0.25.0.)
                if let [i, closed, h, iv, iw, sv, sh, ref more @ ..] = f[..] {
                    if let (Ok(i), Ok(h), Ok(iw), Ok(sh)) = (i.parse::<u8>(), num(h), num(iw), num(sh)) {
                        if s.pane_previews.len() < 12 {
                            let p = Panels { side: more.first().map_or_else(Default::default, |k| InspectorSide::parse(k)), preview_h: h.clamp(0.1, 0.9), preview_w: more.get(1).and_then(|w| num(w).ok()).map_or(PREVIEW_W, |w| w.clamp(0.1, 0.9)), info_visible: iv == "1", info_width: iw.clamp(INFO_MIN, INFO_MAX), strip_visible: sv == "1", strip_height: sh.clamp(STRIP_MIN, STRIP_MAX) };
                            s.pane_previews.push((i, closed == "1", p));
                        }
                    }
                }
            }
            k if pane_line(k).is_some() => {
                let (n, what) = pane_line(k).unwrap();
                while s.tabs_more.len() < n - 2 {
                    s.tabs_more.push((Vec::new(), 0, Vec::new()));
                }
                let t = &mut s.tabs_more[n - 3];
                match what {
                    0 if !v.is_empty() && t.0.len() < MAX_TABS => t.0.push(v.to_string()),
                    1 => t.1 = v.parse().unwrap_or(0),
                    2 => t.2 = v.split(',').filter(|k| !k.is_empty()).take(MAX_TABS).map(|k| crate::explorer::Layout::parse(k).0).collect(),
                    _ => {}
                }
            }
            "tab_layouts" => s.tab_layouts = v.split(',').filter(|k| !k.is_empty()).take(MAX_TABS).map(|k| crate::explorer::Layout::parse(k).0).collect(),
            "explorer_dates" => {
                s.date_show_date = v.contains('d');
                s.date_show_time = v.contains('t');
                s.date_two_digit_year = v.contains('y');
                s.date_pad = !v.contains('u');
                s.date_align = !v.contains('n');
                s.date_24h = v.contains('h');
            }
            "browse_share" => s.browse_share = num(v).map_or(0.0, |f| if (0.2..=0.95).contains(&f) { f } else { 0.0 }),
            _ => {
                // `favourites_order=`, `colours_order=`.
                if let Some(i) = k.strip_suffix("_order").and_then(crate::explorer::SideSection::from_key).and_then(|x| x.tag_index()) {
                    s.tag_orders[i] = order_list(v);
                }
            }
        }
    }
    s.visited.truncate(s.history_len);
    if !old_collections.is_empty() {
        // The colours among Collections' rows as they were dragged (0 was Favourites).
        s.tag_orders[1] = old_collections.iter().filter_map(|k| k.checked_sub(1)).map(|i| crate::explorer::place_key(&crate::explorer::Place::Collection(crate::explorer::Collection::Colour(i)))).collect();
    }
    // Favourites hidden in Collections: its section starts folded. (A colour that was shows again.)
    if s.sidebar_hidden.iter().any(|h| h.eq_ignore_ascii_case("collections:::favourites")) && !s.sidebar_closed.contains(&crate::explorer::SideSection::Favourites) {
        s.sidebar_closed.push(crate::explorer::SideSection::Favourites);
    }
    s.sidebar_hidden.retain(|h| !h.starts_with("collections:"));
    if s.subtitle_styles.is_empty() {
        s.subtitle_styles = crate::substyle::presets();
    }
    // Before styles, 100 % was the default the file always held: only another size carries over.
    if let (false, Some(size)) = (styles_read, legacy_size.filter(|v| *v != 100.0)) {
        s.subtitle_styles[0].set(crate::substyle::Num::Size, size);
    }
    // Version 2 made the presets 80 %: presets still at the old 100 % follow.
    if styles_read && styles_v < 2 {
        crate::substyle::migrate_sizes(&mut s.subtitle_styles);
    }
    s.subtitle_style = s.subtitle_style.min(s.subtitle_styles.len() - 1);
    if s.rename_presets.is_empty() {
        s.rename_presets = crate::renamer::presets();
    }
    s.rename_preset = s.rename_preset.min(s.rename_presets.len() - 1);
    // Before the default had a line of its own, the style in use was every video's.
    s.subtitle_style_default = style_default.unwrap_or(s.subtitle_style).min(s.subtitle_styles.len() - 1);
    // Looker Explorer has no accent choice: always Blue, whatever a file says (the line is still
    // read and written, for the viewer's settings).
    let _ = accent_v;
    s.accent = crate::theme::Accent::DEFAULT;
    if status_col_auto {
        for v in s.views.iter_mut().filter(|v| crate::syncstatus::synced(&v.path)) {
            v.view.columns.retain(|(c, _)| *c != crate::explorer::ColKind::Status);
        }
    }
    if !panels2_read {
        s.panels2 = Panels::of(&s);
    }
    if !viewer_sidebar_read {
        s.viewer.sidebar_width = s.sidebar_width;
        s.viewer.sidebar_rail = s.sidebar_rail;
    }
    // The default view's layout: before its own line, the layout last picked (unless that was Columns). A view
    // never keeps Columns (a tab's own): one that says so shows in the default's layout.
    let columns = crate::explorer::Layout::Columns;
    s.explorer_view_layout = view_layout.unwrap_or(s.explorer_layout);
    if s.explorer_view_layout == columns {
        s.explorer_view_layout = crate::explorer::Layout::List;
    }
    for i in view3_at {
        s.views[i].view.layout = s.explorer_view_layout;
    }
    for v in &mut s.views {
        if v.view.layout == columns {
            v.view.layout = s.explorer_view_layout;
        }
    }
    // Views saved before they kept the status bar (every line before `view5=`) show the default's.
    for (i, v) in s.views.iter_mut().enumerate() {
        if !status_at.contains(&i) {
            v.view.status_bar = s.explorer_status_bar;
        }
    }
    // Rows are one row tall in every folder, old and new: the view menu's Height went in 3.1.74.0,
    // Ctrl+wheel's taller Details steps in 3.1.75.0, so whatever a file says reads as 1.
    s.explorer_height = 1;
    for v in &mut s.views {
        v.view.height = 1;
    }
    if !viewer_own {
        s.viewer_theme = ViewerTheme { theme: s.theme, follow: s.theme_follow, dark: s.theme_dark, light: s.theme_light };
    }
    s
}

pub fn format(s: &Settings) -> String {
    let mut out = String::new();
    if let Some(w) = s.window {
        out.push_str(&format!("window={} {} {} {} {}\n", w.left, w.top, w.right, w.bottom, w.maximized as i32));
    }
    out.push_str(&format!("remember_window={}\n", s.remember_window as i32));
    out.push_str(&format!("sort={}\n", s.sort.to_setting()));
    out.push_str(&format!("info_visible={}\n", s.info_visible as i32));
    out.push_str(&format!("info_width={}\n", s.info_width.round()));
    out.push_str(&format!("explorer_visible={}\n", s.explorer_visible as i32));
    out.push_str(&format!("explorer_width={}\n", s.explorer_width.round()));
    out.push_str(&format!("wheel={}\n", if s.wheel_navigates { "navigate" } else { "zoom" }));
    out.push_str(&format!("zoom_anchor={}\n", if s.zoom_center { "center" } else { "pointer" }));
    out.push_str(&format!("double_click_photo={}\n", if s.dblclick_photo_fullscreen { "fullscreen" } else { "zoom" }));
    out.push_str(&format!("double_click_video={}\n", if s.dblclick_video_zoom { "zoom" } else { "fullscreen" }));
    out.push_str(&format!("video_volume={:.2}\n", s.video_volume));
    out.push_str(&format!("video_muted={}\n", s.video_muted as i32));
    out.push_str(&format!("audio_graph={}\n", s.audio_graph as i32));
    out.push_str(&format!("audio_spectrum={}\n", s.audio_spectrum as i32));
    out.push_str(&format!("text_wrap={}\n", s.text_wrap as i32));
    out.push_str(&format!("text_font={}\n", s.text_font));
    out.push_str(&format!("text_font_weight={}\n", s.text_font_weight));
    out.push_str(&format!("text_font_italic={}\n", s.text_font_italic as i32));
    out.push_str(&format!("text_font_pt={}\n", s.text_font_pt));
    out.push_str(&format!("text_status={}\n", s.text_status as i32));
    out.push_str(&format!("text_numbers={}\n", s.text_numbers as i32));
    out.push_str(&format!("text_spell={}\n", s.text_spell as i32));
    out.push_str(&format!("text_autocorrect={}\n", s.text_autocorrect as i32));
    out.push_str(&format!("text_markdown={}\n", s.text_markdown as i32));
    let m = s.text_margins;
    out.push_str(&format!("text_margins={},{},{},{}\n", m[0], m[1], m[2], m[3]));
    out.push_str(&format!("video_autoplay={}\n", s.video_autoplay as i32));
    out.push_str(&format!("video_frames={}\n", s.video_frames as i32));
    out.push_str(&format!("video_passthrough={}\n", s.video_passthrough as i32));
    if s.video_loop_secs == u32::MAX {
        out.push_str("video_loop=always\n");
    } else {
        out.push_str(&format!("video_loop={}\n", s.video_loop_secs));
    }
    out.push_str(&format!("video_start_muted={}\n", s.video_start_muted as i32));
    out.push_str(&format!("video_resume={}\n", s.video_resume as i32));
    out.push_str(&format!("wheel_volume={}\n", s.wheel_volume));
    out.push_str(&format!("scroll_speed_mouse={}\n", s.scroll_mouse));
    out.push_str(&format!("scroll_speed_touchpad={}\n", s.scroll_touchpad));
    out.push_str("subtitle_styles_v=2\n");
    out.push_str(&format!("subtitle_style_active={}\n", s.subtitle_style));
    out.push_str(&format!("subtitle_style_default={}\n", s.subtitle_style_default));
    for st in &s.subtitle_styles {
        out.push_str(&format!("subtitle_style={}\n", st.to_line()));
    }
    out.push_str(&format!("rename_preset_active={}\n", s.rename_preset));
    for p in &s.rename_presets {
        out.push_str(&format!("rename_preset={}\n", p.to_line()));
    }
    if let Some(o) = &s.rename_last {
        out.push_str(&format!("rename_last={}\n", o.to_line()));
    }
    if let Some(w) = s.rename_window {
        out.push_str(&format!("rename_window={} {} {} {}\n", w.left, w.top, w.right, w.bottom));
    }
    out.push_str(&format!("text_size={}\n", s.text_size));
    out.push_str(&format!("ui_scale={:.2}\n", s.ui_scale));
    out.push_str(&format!("spacing={:.2}\n", s.spacing));
    out.push_str(&format!("click_hides_ui={}\n", s.click_hides_ui as u8));
    out.push_str(&format!("click_hides_inspector={}\n", s.click_hides_inspector as u8));
    out.push_str(&format!("viewer_path_title={}\n", s.viewer_path_title as u8));
    out.push_str(&format!("viewer_one_window={}\n", s.viewer_one_window as u8));
    out.push_str(&format!("clean_hides_captions={}\n", s.clean_hides_captions as u8));
    out.push_str(&format!("start_at={}\n", s.start_at.key()));
    if let Some(f) = &s.start_folder {
        out.push_str(&format!("start_folder={}\n", f.display()));
    }
    out.push_str(&format!("restore_tabs={}\n", s.restore_tabs as u8));
    out.push_str(&format!("confirm_recycle={}\n", s.confirm_recycle as u8));
    for &(cmd, keys) in &s.keybinds {
        out.push_str(&crate::keys::line(cmd, keys));
    }
    out.push_str(&s.open_with.lines());
    out.push_str(&format!("theme={}\n", s.theme.name().to_lowercase()));
    out.push_str(&format!("theme_follow={}\n", s.theme_follow as i32));
    out.push_str(&format!("theme_dark={}\n", s.theme_dark.name().to_lowercase()));
    out.push_str(&format!("theme_light={}\n", s.theme_light.name().to_lowercase()));
    let vt = &s.viewer_theme;
    // Always 1: without it, a file reads as one from before viewer windows had their own theme (`parse`).
    out.push_str("viewer_theme_own=1\n");
    out.push_str(&format!("viewer_theme={}\n", vt.theme.name().to_lowercase()));
    out.push_str(&format!("viewer_theme_follow={}\n", vt.follow as i32));
    out.push_str(&format!("viewer_theme_dark={}\n", vt.dark.name().to_lowercase()));
    out.push_str(&format!("viewer_theme_light={}\n", vt.light.name().to_lowercase()));
    out.push_str(&format!("bars_opaque={}\n", s.bars_opaque as i32));
    out.push_str(&format!("title_wordmark={}\n", s.title_wordmark as i32));
    out.push_str(&format!("title_bar={}\n", s.title_bar as i32));
    out.push_str(&format!("accent={}\n", s.accent.name().to_lowercase()));
    out.push_str("accent_v=3\n");
    out.push_str(&format!("accent_custom={:06X}\n", s.accent_custom));
    out.push_str(&format!("checkerboard={}\n", s.checkerboard as i32));
    out.push_str(&format!("checkerboard_video={}\n", s.checkerboard_video as i32));
    out.push_str(&format!("backdrop={}\n", s.backdrop.key()));
    out.push_str(&format!("cache_mb={}\n", s.cache_mb));
    out.push_str(&format!("recents_enabled={}\n", s.recents_enabled as i32));
    for r in &s.recents {
        out.push_str(&format!("recent={}\n", r.display()));
    }
    out.push_str(&format!("strip_visible={}\n", s.strip_visible as i32));
    out.push_str(&format!("strip_height={}\n", s.strip_height.round()));
    out.push_str(&format!("strip_fill={}\n", s.strip_fill as i32));
    out.push_str(&format!("page_map={}\n", s.page_map as i32));
    out.push_str(&format!("explorer_other_files={}\n", s.explorer_other_files as i32));
    out.push_str(&format!("slideshow_seconds={}\n", s.slideshow_seconds));
    out.push_str(&format!("default_hint_dismissed={}\n", s.default_hint_dismissed as i32));
    for b in &s.bookmarks {
        out.push_str(&format!("bookmark={}\n", b.display()));
    }
    out.push_str(&format!("history_length={}\n", s.history_len));
    for v in s.visited.iter().take(s.history_len) {
        out.push_str(&format!("visited={}\n", v.display()));
    }
    out.push_str(&format!("explorer_group={}\n", s.explorer_group.key()));
    out.push_str(&format!("browse_share={:.3}\n", s.browse_share));
    out.push_str(&format!("explorer_columns={}\n", crate::explorer::ColKind::format(&s.explorer_columns)));
    out.push_str(&format!("sidebar_width={}\n", s.sidebar_width.round()));
    out.push_str(&format!("sidebar_rail={}\n", s.sidebar_rail as u8));
    out.push_str(&format!("sidebar_fly_width={}\n", s.fly_width));
    out.push_str(&format!("preview_closed={}\n", s.preview_closed as u8));
    out.push_str(&format!("preview_closed2={}\n", s.preview_closed2 as u8));
    out.push_str(&format!("preview_h={:.3}\n", s.preview_h));
    out.push_str(&format!("preview_w={:.3}\n", s.preview_w));
    out.push_str(&format!("inspector_side={}\n", s.inspector_side.key()));
    let p = &s.panels2;
    out.push_str(&format!("preview_h2={:.3}\n", p.preview_h));
    out.push_str(&format!("preview_w2={:.3}\n", p.preview_w));
    out.push_str(&format!("inspector_side2={}\n", p.side.key()));
    out.push_str(&format!("info_visible2={}\n", p.info_visible as i32));
    out.push_str(&format!("info_width2={}\n", p.info_width.round()));
    out.push_str(&format!("strip_visible2={}\n", p.strip_visible as i32));
    out.push_str(&format!("strip_height2={}\n", p.strip_height.round()));
    let v = &s.viewer;
    if let Some(w) = v.window {
        out.push_str(&format!("viewer_window={} {} {} {} {}\n", w.left, w.top, w.right, w.bottom, w.maximized as i32));
    }
    out.push_str(&format!("archive_own_window={}\n", s.archive_own_window as u8));
    if let Some(w) = s.archive.window {
        out.push_str(&format!("archive_window={} {} {} {} {}\n", w.left, w.top, w.right, w.bottom, w.maximized as i32));
    }
    out.push_str(&format!("archive_columns={}\n", crate::explorer::ColKind::format(&s.archive_columns)));
    out.push_str(&format!("archive_find_columns={}\n", crate::explorer::ColKind::format(&s.archive_find_columns)));
    out.push_str(&format!("archive_tree={}\n", s.archive.tree as u8));
    out.push_str(&format!("archive_tree_width={}\n", s.archive.tree_width.round()));
    out.push_str(&format!("viewer_info_visible={}\n", v.info_visible as i32));
    out.push_str(&format!("viewer_info_width={}\n", v.info_width.round()));
    out.push_str(&format!("viewer_explorer_visible={}\n", v.explorer_visible as i32));
    out.push_str(&format!("viewer_explorer_width={}\n", v.explorer_width.round()));
    out.push_str(&format!("viewer_strip_visible={}\n", v.strip_visible as i32));
    out.push_str(&format!("viewer_strip_height={}\n", v.strip_height.round()));
    out.push_str(&format!("viewer_sidebar_width={}\n", v.sidebar_width.round()));
    out.push_str(&format!("viewer_sidebar_rail={}\n", v.sidebar_rail as u8));
    out.push_str(&format!("explorer_subfolders={}\n", s.explorer_subfolders as i32));
    out.push_str(&format!("explorer_hidden={}\n", s.explorer_hidden as i32));
    out.push_str(&format!("explorer_status_bar={}\n", s.explorer_status_bar as i32));
    out.push_str(&format!("explorer_folder_sizes={}\n", s.explorer_folder_sizes as i32));
    out.push_str(&format!("explorer_stripes={}\n", s.explorer_stripes as i32));
    out.push_str(&format!("cloud_icons={}\n", s.cloud_icons as i32));
    out.push_str(&format!("sidebar_row_stripes={}\n", s.sidebar_stripes as i32));
    out.push_str(&format!("sidebar_drive_space={}\n", s.sidebar_drive_space as i32));
    out.push_str(&format!("histogram_folded={}\n", s.histogram_folded as i32));
    out.push_str(&format!("status_open={}\n", s.status_open as i32));
    out.push_str(&format!("palette_width={}\n", s.palette_width.round()));
    out.push_str(&format!("palette_height={}\n", s.palette_height.round()));
    out.push_str(&format!("menu_height={}\n", s.menu_height.round()));
    out.push_str(&format!("popup_height={}\n", s.popup_height.round()));
    out.push_str(&format!("taskbar_folder_icon={}\n", s.taskbar_folder_icon as i32));
    out.push_str(&format!("taskbar_icon={}\n", s.taskbar_icon.key()));
    out.push_str(&format!("explorer_shell_items={}\n", s.shell_menu_items as i32));
    out.push_str(&format!("explorer_spring={}\n", s.spring_folders as i32));
    out.push_str(&format!("explorer_enter_search={}\n", s.enter_searches as i32));
    out.push_str(&format!("space_previews={}\n", s.space_previews as i32));
    out.push_str(&format!("welcome={}\n", s.welcome_seen));
    out.push_str(&format!("search_index={}\n", s.search_index as i32));
    out.push_str(&format!("index_ssds={}\n", s.index_kinds.ssd as i32));
    out.push_str(&format!("index_hdds={}\n", s.index_kinds.hdd as i32));
    out.push_str(&format!("index_network={}\n", s.index_kinds.network as i32));
    out.push_str(&format!("index_drives={}\n", s.index_drives.iter().map(|(id, on)| format!("{id}:{}", *on as i32)).collect::<Vec<_>>().join(" ")));
    out.push_str(&format!("explorer_height={}\n", s.explorer_height));
    out.push_str(&format!("explorer_xsort={}\n", crate::explorer::format_xsort(s.explorer_xsort)));
    out.push_str(&format!("explorer_group_by={}\n", crate::listgroups::format(s.explorer_group_by)));
    out.push_str(&format!("explorer_layout={}\n", s.explorer_layout.format(s.explorer_column_w)));
    out.push_str(&format!("explorer_view_layout={}\n", s.explorer_view_layout.key()));
    // view4: as view3, but its layout counts (since 3.1.32.0).
    for v in &s.views {
        out.push_str(&format!("view6={}\n", v.format()));
    }
    out.push_str(&format!("sidebar_order={}\n", crate::explorer::SideSection::format(&s.sidebar_order)));
    out.push_str(&format!("sidebar_closed={}\n", crate::explorer::SideSection::format(&s.sidebar_closed)));
    for (x, order) in [crate::explorer::SideSection::Favourites, crate::explorer::SideSection::Colours].into_iter().zip(&s.tag_orders).filter(|(_, o)| !o.is_empty()) {
        out.push_str(&format!("{}_order={}\n", x.key(), order.join("|")));
    }
    out.push_str(&format!("cloud_order={}\n", s.cloud_order.join("|")));
    out.push_str(&format!("places_order={}\n", s.places_order.join("|")));
    out.push_str(&format!("storage_order={}\n", s.storage_order.join("|")));
    out.push_str(&format!("network_order={}\n", s.network_order.join("|")));
    out.push_str(&format!("sidebar_hidden={}\n", s.sidebar_hidden.join("|")));
    out.push_str(&format!("sidebar_added={}\n", s.sidebar_added.join("|")));
    for t in &s.tabs {
        out.push_str(&format!("tab={t}\n"));
    }
    out.push_str(&format!("tab_active={}\n", s.tab_active));
    out.push_str(&format!("tab_layouts={}\n", s.tab_layouts.iter().map(|l| l.key()).collect::<Vec<_>>().join(",")));
    for t in &s.tabs2 {
        out.push_str(&format!("tab2={t}\n"));
    }
    out.push_str(&format!("tab_active2={}\n", s.tab_active2));
    out.push_str(&format!("tab_layouts2={}\n", s.tab_layouts2.iter().map(|l| l.key()).collect::<Vec<_>>().join(",")));
    out.push_str(&format!("split={}\n", s.split));
    out.push_str(&format!("split_share={:.3}\n", s.split_share));
    out.push_str(&format!("pane_focus={}\n", s.pane_focus));
    for (i, (tabs, active, layouts)) in s.tabs_more.iter().enumerate() {
        let n = i + 3;
        for t in tabs {
            out.push_str(&format!("tab{n}={t}\n"));
        }
        out.push_str(&format!("tab_active{n}={active}\n"));
        out.push_str(&format!("tab_layouts{n}={}\n", layouts.iter().map(|l| l.key()).collect::<Vec<_>>().join(",")));
    }
    if !s.pane_tree.is_empty() {
        out.push_str(&format!("pane_tree={}\n", s.pane_tree));
    }
    for (i, closed, p) in &s.pane_previews {
        out.push_str(&format!(
            "pane_preview={i} {} {:.3} {} {} {} {} {} {:.3}\n",
            *closed as u8,
            p.preview_h,
            p.info_visible as u8,
            p.info_width.round(),
            p.strip_visible as u8,
            p.strip_height.round(),
            p.side.key(),
            p.preview_w
        ));
    }
    out.push_str(&format!(
        "explorer_dates={}{}{}{}{}{}\n",
        if s.date_show_date { "d" } else { "" },
        if s.date_show_time { "t" } else { "" },
        if s.date_two_digit_year { "y" } else { "" },
        if s.date_pad { "" } else { "u" },
        if s.date_align { "" } else { "n" },
        if s.date_24h { "h" } else { "" }
    ));
    out
}

/// The settings as last read or written: a viewer window's save keeps the explorer windows' placement and panels from
/// here, and an explorer window's keeps the viewer windows' (each kind changes only its own).
static LAST: std::sync::Mutex<Option<Settings>> = std::sync::Mutex::new(None);

/// The settings as last read or written.
pub fn last_saved() -> Option<Settings> {
    LAST.lock().ok().and_then(|l| l.clone())
}

static RESETS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// How many times Looker has been reset since it started.
pub fn resets() -> u32 {
    RESETS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Reset Looker: saves `s` with nothing kept from before (`save` keeps what other kinds of windows have saved, so the
/// viewer windows' settings and the rename presets outlived it).
pub fn reset(s: &Settings) {
    RESETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut l) = LAST.lock() {
        *l = Some(Settings { welcome_seen: s.welcome_seen, explorer_visible: s.explorer_visible, ..Settings::default() });
    }
    save(s);
}

pub fn load() -> Settings {
    let s = load_file();
    crate::keys::set(&s.keybinds);
    crate::filetypes::publish(&s.open_with);
    crate::index::set_drives(s.index_kinds, &s.index_drives);
    if let Ok(mut l) = LAST.lock() {
        *l = Some(s.clone());
    }
    s
}

/// The settings file is there but couldn't be read: nothing is written over it until Looker starts again.
static UNREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The file as text, tried for up to `tries` times 25 ms: a backup, sync or virus scan has it for a moment. Bytes that
/// aren't text cost only their own line (they lost the whole file, found 2026-12-30).
fn read_file(f: &std::path::Path, tries: u32) -> std::io::Result<String> {
    let mut n = 1;
    loop {
        match std::fs::read(f) {
            Ok(b) => return Ok(String::from_utf8_lossy(&b).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || n >= tries => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
        n += 1;
    }
}

fn load_file() -> Settings {
    let Some(f) = file() else { return Settings::default() };
    match read_file(&f, 40) {
        Ok(t) => parse(&t),
        // First launch: carry the C# app's preferences over when running as its package (same identity).
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match legacy_store() {
            Some(mut s) => {
                s.welcome_seen = crate::app::SEEN_VIEWER;
                s.open_with = crate::filetypes::Choices::existing();
                crate::trace::mark("settings migrated from the C# app");
                save(&s);
                s
            }
            None => Settings::default(),
        },
        Err(e) => {
            crate::trace::mark(format!("settings can't be read, nothing is saved over them: {e}"));
            UNREAD.store(true, std::sync::atomic::Ordering::Relaxed);
            Settings::default()
        }
    }
}

// --- Migration from the C# app ----------------------------------------------------------------------

/// A value in the C# app's LocalSettings.
#[derive(Clone, Debug, PartialEq)]
pub enum Legacy {
    Int(i32),
    Bool(bool),
    Str(String),
}

/// The C# app's LocalSettings (`ApplicationData.Current`), readable only with its package identity: `None`
/// when unpackaged, or when the store is empty (a fresh install has nothing to carry over).
fn legacy_store() -> Option<Settings> {
    use windows::Foundation::IPropertyValue;
    use windows::Foundation::PropertyType;
    use windows::core::{HSTRING, Interface};
    let values = windows::Storage::ApplicationData::Current().ok()?.LocalSettings().ok()?.Values().ok()?;
    if values.Size().ok()? == 0 {
        return None;
    }
    let get = |key: &str| -> Option<Legacy> {
        let v = values.Lookup(&HSTRING::from(key)).ok()?;
        let v: IPropertyValue = v.cast().ok()?;
        match v.Type().ok()? {
            PropertyType::Int32 => v.GetInt32().ok().map(Legacy::Int),
            PropertyType::Boolean => v.GetBoolean().ok().map(Legacy::Bool),
            PropertyType::String => v.GetString().ok().map(|s| Legacy::Str(s.to_string_lossy())),
            _ => None,
        }
    };
    Some(from_legacy(get))
}

/// Maps the C# app's keys (`SettingsService.cs`) onto these settings; anything missing or of the wrong type
/// keeps its default, and the ranges are clamped as the C# app does.
pub fn from_legacy(get: impl Fn(&str) -> Option<Legacy>) -> Settings {
    use crate::folder::SortField;
    let int = |k: &str| match get(k) {
        Some(Legacy::Int(i)) => Some(i),
        _ => None,
    };
    let flag = |k: &str| match get(k) {
        Some(Legacy::Bool(b)) => Some(b),
        _ => None,
    };
    let mut s = Settings::default();
    // The C# app's sort if it saved one; else the default (newest first).
    if let Some(f) = int("SortField") {
        s.sort = Sort {
            field: match f {
                1 => SortField::Date,
                2 => SortField::Size,
                _ => SortField::Name,
            },
            descending: int("SortDirection") == Some(1),
        };
    }
    s.strip_visible = flag("StripVisible").unwrap_or(false);
    s.strip_height = int("StripHeight").map_or(STRIP_HEIGHT, |h| (h as f32).clamp(STRIP_MIN, STRIP_MAX));
    s.info_visible = flag("InfoVisible").unwrap_or(false);
    s.info_width = int("InfoWidth").map_or(INFO_WIDTH, |w| (w as f32).clamp(INFO_MIN, INFO_MAX));
    s.explorer_visible = flag("ExplorerVisible").unwrap_or(false);
    s.explorer_width = int("ExplorerWidth").map_or(0.0, |w| if w as f32 == EXPLORER_WIDTH { 0.0 } else { (w as f32).clamp(EXPLORER_MIN, INFO_MAX) });
    s.slideshow_seconds = int("SlideshowSeconds").map_or(SLIDESHOW_SECONDS, |n| n.clamp(1, 120) as u32);
    s.cache_mb = int("CacheBudgetMB").map_or(CACHE_MB, |m| m.clamp(128, 2048) as u32);
    s.wheel_navigates = int("WheelMode") == Some(1);
    s.zoom_center = int("ZoomAnchor") == Some(1);
    s.theme = crate::theme::ThemeId::Black; // the C# app's Dark too (no Dark theme since 2026-11-17)
    s.remember_window = flag("RememberWindow").unwrap_or(true);
    s.default_hint_dismissed = flag("DefaultHintDismissed").unwrap_or(false);
    s.recents_enabled = flag("RecentsEnabled").unwrap_or(true);
    if s.recents_enabled {
        if let Some(Legacy::Str(list)) = get("RecentFiles") {
            s.recents = list.split('\n').filter(|l| !l.is_empty()).take(RECENT_CAPACITY).map(PathBuf::from).collect();
        }
    }
    // Physical pixels, outer bounds of the restored window.
    if s.remember_window {
        if let (Some(x), Some(y), Some(w), Some(h)) = (int("WindowX"), int("WindowY"), int("WindowW"), int("WindowH")) {
            if w > 0 && h > 0 {
                s.window = Some(SavedWindow { left: x, top: y, right: x + w, bottom: y + h, maximized: flag("WasMaximized").unwrap_or(false) });
            }
        }
    }
    s
}

pub fn save(s: &Settings) {
    // A zip or unzip's window has nothing of its own to save.
    if crate::app::multi::saving_from_job() {
        return;
    }
    let t0 = std::time::Instant::now();
    // Each kind of window writes only its own placement and panels (`ViewerSide`).
    let last = last_saved();
    // The batch rename window writes only the rename settings, and only it changes them: every other window keeps
    // them as on disk (its own copy may not have caught up with the rename window's last save yet).
    let out = if crate::app::multi::saving_from_rename() {
        let mut out = last.clone().unwrap_or_else(|| s.clone());
        out.rename_from(s);
        out
    } else {
        let fresh = Settings::default();
        let disk = last.as_ref();
        let mut out = if crate::app::multi::saving_from_archive() {
            s.saved_from_archive(disk.unwrap_or(&fresh))
        } else if crate::app::multi::saving_from_viewer() {
            let disk = disk.unwrap_or(&fresh);
            Settings { archive: disk.archive, ..s.saved_from_viewer(disk) }
        } else {
            match disk {
                Some(disk) => Settings { viewer: disk.viewer, archive: disk.archive, ..s.clone() },
                None => s.clone(),
            }
        };
        if let Some(disk) = &last {
            out.rename_from(disk);
        }
        out
    };
    if let Ok(mut l) = LAST.lock() {
        *l = Some(out.clone());
    }
    crate::keys::set(&out.keybinds);
    crate::filetypes::publish(&out.open_with);
    crate::index::set_drives(out.index_kinds, &out.index_drives);
    if let Some(f) = file() {
        write_soon(f, out.clone());
    }
    let handed = t0.elapsed();
    crate::app::multi::saved(&out);
    if crate::trace::perf_on() {
        crate::trace::perf(format!("settings saved: handed to the writer {:.2} ms, windows told {:.2} ms", handed.as_secs_f64() * 1e3, t0.elapsed().as_secs_f64() * 1e3));
    }
}

/// The settings file's writer: `save` hands it the settings to write and returns, and it writes the latest of
/// them on a thread of its own (a folder change saves twice, ~2 ms each on the UI thread when written there).
/// Saves made while it writes leave only the last to write next. `flush` waits until everything handed is on disk.
struct Pending {
    next: Option<(PathBuf, Settings)>,
    writing: bool,
}
static PENDING: std::sync::Mutex<Pending> = std::sync::Mutex::new(Pending { next: None, writing: false });
static PENDING_CHANGED: std::sync::Condvar = std::sync::Condvar::new();
static WRITER: std::sync::Once = std::sync::Once::new();
static NO_WRITER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn write_soon(f: PathBuf, s: Settings) {
    WRITER.call_once(|| {
        let spawned = std::thread::Builder::new().name("settings-writer".into()).spawn(|| loop {
            let (f, s) = {
                let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                while p.next.is_none() {
                    p = PENDING_CHANGED.wait(p).unwrap_or_else(|e| e.into_inner());
                }
                p.writing = true;
                p.next.take().unwrap()
            };
            write_file(&f, &s);
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).writing = false;
            PENDING_CHANGED.notify_all();
        });
        if spawned.is_err() {
            NO_WRITER.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::trace::mark("settings writer didn't start: saves are written at once");
        }
    });
    if NO_WRITER.load(std::sync::atomic::Ordering::Relaxed) {
        write_file(&f, &s);
        return;
    }
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.next = Some((f, s));
    PENDING_CHANGED.notify_all();
}

/// Waits until every save handed to the writer is on disk: before the process ends, and when Windows shuts down.
/// At most 2 s (a writer stuck on a full or vanished disk mustn't keep Looker from closing).
pub fn flush() {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    while p.next.is_some() || p.writing {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        p = PENDING_CHANGED.wait_timeout(p, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn write_file(f: &std::path::Path, s: &Settings) {
    if UNREAD.load(std::sync::atomic::Ordering::Relaxed) {
        return crate::app::multi::settings_trouble(crate::app::multi::UNREAD);
    }
    // (Tried again for a moment: something else can have the old file open.)
    let mut r = write_once(f, s);
    for _ in 0..5 {
        if r.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        r = write_once(f, s);
    }
    if let Err(e) = r {
        crate::trace::mark(format!("settings not saved: {e}"));
        crate::app::multi::settings_trouble(crate::app::multi::UNSAVED);
    }
}

/// Write-then-rename so a crash mid-write never leaves a half file, on disk before it takes the old one's place so a
/// power cut doesn't leave an empty one.
fn write_once(f: &std::path::Path, s: &Settings) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = f.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = f.with_extension("tmp");
    let mut t = std::fs::File::create(&tmp)?;
    t.write_all(format(s).as_bytes())?;
    t.sync_all()?;
    drop(t);
    std::fs::rename(&tmp, f)
}

/// A row order line (`cloud_order=` and the like): place keys separated by `|` (no path has one).
fn order_list(v: &str) -> Vec<String> {
    v.split('|').map(str::trim_ascii).filter(|k| !k.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_64_tabs_come_back() {
        let text: String = (0..100).map(|i| format!("tab=C:\\{i}\ntab2=D:\\{i}\n")).collect();
        let s = parse(&text);
        assert_eq!((s.tabs.len(), s.tabs2.len()), (100, 100));
        assert_eq!(s.tabs[99], r"C:\99");
    }

    #[test]
    fn added_folders_follow_a_rename() {
        let mut s = Settings { sidebar_added: vec![r"places:F:\Work".into(), r"cloud:F:\Other".into()], places_order: vec![r"C:\Users\me\Desktop".into(), r"F:\Work".into()], ..Settings::default() };
        assert!(s.folder_moved(std::path::Path::new(r"F:\Work"), std::path::Path::new(r"F:\Projects")));
        assert_eq!(s.sidebar_added, [r"places:F:\Projects", r"cloud:F:\Other"]);
        assert_eq!(s.places_order, [r"C:\Users\me\Desktop", r"F:\Projects"]);
    }

    /// The start folder, the recent files and a hidden row in the sidebar follow a renamed folder too.
    #[test]
    fn everything_follows_a_renamed_folder() {
        let mut s = Settings { start_folder: Some(r"F:\Work\Now".into()), recents: vec![r"F:\Work\a.jpg".into(), r"F:\Workshop\b.jpg".into()], sidebar_hidden: vec![r"cloud:F:\Work".into(), "places:::pc".into()], ..Settings::default() };
        assert!(s.folder_moved(std::path::Path::new(r"F:\Work"), std::path::Path::new(r"F:\Projects")));
        assert_eq!(s.start_folder, Some(r"F:\Projects\Now".into()));
        assert_eq!(s.recents, [PathBuf::from(r"F:\Projects\a.jpg"), PathBuf::from(r"F:\Workshop\b.jpg")]);
        assert_eq!(s.sidebar_hidden, [r"cloud:F:\Projects", "places:::pc"]);
    }

    /// One byte that isn't text costs its line, not the file; a file something else has open is an error, not defaults.
    #[test]
    fn a_damaged_or_locked_file_is_not_an_empty_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::env::temp_dir().join(format!("looker-settings-{}.txt", std::process::id()));
        std::fs::write(&f, b"bookmark=F:\\Work\ntab=F:\\\xFFx\nbookmark=F:\\Other\n").unwrap();
        assert_eq!(parse(&read_file(&f, 1).unwrap()).bookmarks, [PathBuf::from(r"F:\Work"), PathBuf::from(r"F:\Other")]);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        assert!(read_file(&f, 2).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound));
        let from = f.clone();
        let later = std::thread::spawn(move || read_file(&from, 40));
        std::thread::sleep(std::time::Duration::from_millis(60));
        drop(held);
        assert!(later.join().unwrap().is_ok());
        let s = Settings { bookmarks: vec![r"F:\New".into()], ..Settings::default() };
        write_once(&f, &s).unwrap();
        assert_eq!(parse(&read_file(&f, 1).unwrap()).bookmarks, s.bookmarks);
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn odd_numbers_and_spaces() {
        let s = parse("info_width=NaN\npreview_h=inf\nui_scale=nan\ntab=F:\\Wide\u{3000}\nbookmark=F:\\No-break\u{A0}\r\n");
        assert_eq!((s.info_width, s.preview_h, s.ui_scale), (INFO_WIDTH, PREVIEW_H, 1.0));
        assert_eq!(s.tabs, ["F:\\Wide\u{3000}"]);
        assert_eq!(s.bookmarks, [PathBuf::from("F:\\No-break\u{A0}")]);
    }

    #[test]
    fn a_pick_follows_its_preset() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(Settings::pick_after(&v("a b c"), 1, &v("c b a")), Some(1));
        assert_eq!(Settings::pick_after(&v("a b c"), 2, &v("b c")), Some(1));
        assert_eq!(Settings::pick_after(&v("a b c"), 1, &v("a x c")), Some(1), "renamed there");
        assert_eq!(Settings::pick_after(&v("a b c"), 1, &v("a c")), None, "deleted there");
    }

    /// Quick access's pins go in after the bookmarks already there, in their order, once each, without the Places.
    #[test]
    fn imports_quick_access_pins() {
        let mut s = Settings::default();
        s.bookmarks = vec![PathBuf::from(r"F:\Work")];
        let pins: Vec<PathBuf> = [r"C:\Users\me\Downloads", r"f:\work", r"\\nas", "::recyclebin", r"E:\Games"].iter().map(PathBuf::from).collect();
        assert_eq!(s.import_bookmarks(&pins, &[PathBuf::from(r"C:\Users\me\Downloads")]), 3);
        let want: Vec<PathBuf> = [r"F:\Work", r"\\nas", "::recyclebin", r"E:\Games"].iter().map(PathBuf::from).collect();
        assert_eq!(s.bookmarks, want);
        assert_eq!(s.import_bookmarks(&pins, &[]), 1, "only Downloads is left");
        assert_eq!(s.import_bookmarks(&pins, &[]), 0);
    }

    /// The welcome shows once to everyone: no file and a file from before the welcome have seen nothing, and what's
    /// seen is kept.
    #[test]
    fn general_settings_are_kept() {
        let mut s = Settings::default();
        assert!(s.restore_tabs && s.confirm_recycle && s.start_at == StartAt::Last);
        s.start_at = StartAt::Folder;
        s.start_folder = Some(PathBuf::from(r"D:\Photos"));
        s.restore_tabs = false;
        s.confirm_recycle = false;
        let p = parse(&format(&s));
        assert_eq!(p.start_at, StartAt::Folder);
        assert_eq!(p.start_folder, s.start_folder);
        assert!(!p.restore_tabs && !p.confirm_recycle);
        assert_eq!(parse("start_at=pc\n").start_at, StartAt::ThisPc);
    }

    #[test]
    fn the_taskbar_icon_follows_windows_unless_a_colour_is_picked() {
        assert_eq!(parse("").taskbar_icon, TaskbarIcon::Windows);
        for (icon, dark, light) in [(TaskbarIcon::Windows, false, true), (TaskbarIcon::White, false, false), (TaskbarIcon::Black, true, true)] {
            let s = Settings { taskbar_icon: icon, ..Settings::default() };
            assert_eq!(parse(&format(&s)).taskbar_icon, icon);
            assert_eq!((icon.black(false), icon.black(true)), (dark, light));
        }
    }

    /// The text size was a percentage of 12 px until 4.0.2.0; 100 % takes the new default.
    #[test]
    fn text_size_from_the_old_scale() {
        for (line, px) in [("", 12.0), ("text_scale=1.00\n", 12.0), ("text_scale=1.15\n", 14.0), ("text_scale=0.80\n", 11.0), ("text_scale=1.30\n", 15.5), ("text_size=12\n", 12.0), ("text_size=13.5\n", 13.5), ("text_size=99\n", 16.0)] {
            assert_eq!(parse(line).text_size, px, "{line}");
        }
    }

    #[test]
    fn welcome_once_for_everyone() {
        assert_eq!(Settings::default().welcome_seen, 0);
        assert_eq!(parse("theme=black\n").welcome_seen, 1);
        assert_eq!(parse("welcome=0\n").welcome_seen, 0);
        let mut s = Settings::default();
        s.welcome_seen = 1;
        assert_eq!(parse(&format(&s)).welcome_seen, 1);
    }

    /// Viewer windows always draw in their own theme, shared like any other setting; a file from before they did
    /// gives them the main theme they drew in.
    #[test]
    fn viewer_windows_have_their_own_theme() {
        use crate::theme::ThemeId;
        let s = Settings { theme: ThemeId::Paper, ..Settings::default() };
        assert_eq!(s.window_theme(true), ThemeId::Black);
        assert_eq!(s.window_theme(false), ThemeId::Paper);
        assert_eq!(parse(&format(&s)).viewer_theme, s.viewer_theme);
        let old = parse("theme=paper\ntheme_follow=1\ntheme_dark=midnight\ntheme_light=paper\nviewer_theme=light\n");
        assert_eq!(old.viewer_theme, ViewerTheme { theme: ThemeId::Paper, follow: true, dark: ThemeId::Midnight, light: ThemeId::Paper });
        let on = parse("theme=paper\nviewer_theme_own=1\nviewer_theme=light\n");
        assert_eq!(on.window_theme(true), ThemeId::Light);
        // Shared: a viewer window's save carries it to the explorer windows.
        let mut viewer = s.as_viewer();
        viewer.viewer_theme.theme = ThemeId::Light;
        assert_eq!(viewer.saved_from_viewer(&s).viewer_theme.theme, ThemeId::Light);
    }

    /// Looker View windows keep their own placement and panels: a viewer window's save changes only the `viewer_*`
    /// lines, an explorer window's only its own, and both survive the file.
    #[test]
    fn viewer_windows_keep_their_own_placement() {
        let mut disk = Settings::default();
        disk.window = Some(SavedWindow { left: 10, top: 20, right: 1210, bottom: 820, maximized: true });
        disk.tabs = vec!["C:\\Photos".into()];
        disk.explorer_visible = true;
        disk.info_visible = false;
        let mut viewer = disk.as_viewer();
        assert!(viewer.tabs.is_empty());
        assert!(!viewer.explorer_visible);
        assert_eq!(viewer.window, None);
        viewer.window = Some(SavedWindow { left: 100, top: 100, right: 900, bottom: 700, maximized: false });
        viewer.info_visible = true;
        viewer.explorer_visible = true;
        viewer.explorer_width = 500.0;
        viewer.theme = crate::theme::ThemeId::Paper; // shared: goes through
        viewer.sidebar_rail = true; // its own: the explorer windows' stays open
        let out = viewer.saved_from_viewer(&disk);
        assert!(!out.sidebar_rail && out.viewer.sidebar_rail);
        assert_eq!(out.window, disk.window);
        assert_eq!(out.tabs, disk.tabs);
        assert!(out.explorer_visible && !out.info_visible);
        assert_eq!(out.theme, crate::theme::ThemeId::Paper);
        let back = parse(&format(&out));
        assert_eq!(back.viewer, out.viewer);
        assert_eq!(back.viewer.window, Some(SavedWindow { left: 100, top: 100, right: 900, bottom: 700, maximized: false }));
        assert!(back.viewer.info_visible && back.viewer.explorer_visible);
        assert_eq!(back.viewer.explorer_width, 500.0);
        let again = back.as_viewer();
        assert_eq!(again.window, back.viewer.window);
        assert!(again.info_visible);
    }

    /// An archive window's save changes only its own lines: the viewer windows' and the explorer windows' stay.
    #[test]
    fn archive_windows_keep_their_own_placement() {
        let at = |n: i32| Some(SavedWindow { left: n, top: n, right: n + 900, bottom: n + 700, maximized: false });
        let mut disk = Settings { window: at(10), ..Settings::default() };
        disk.viewer = ViewerSide { window: at(20), info_visible: true, ..ViewerSide::default() };
        let mut a = disk.as_archive();
        assert_eq!(a.window, None);
        assert!(!a.info_visible && !a.explorer_visible && !a.strip_visible);
        a.window = at(30);
        a.archive.tree = false;
        a.archive.tree_width = 260.0;
        let out = a.saved_from_archive(&disk);
        assert_eq!((out.window, out.viewer), (disk.window, disk.viewer));
        assert_eq!(out.archive, ArchiveSide { window: at(30), tree: false, tree_width: 260.0 });
        let back = parse(&format(&out));
        assert_eq!((back.archive, back.viewer), (out.archive, out.viewer));
        assert_eq!(back.as_archive().window, at(30));
    }

    /// No accent choice in Looker Explorer: any saved accent reads as Blue.
    #[test]
    fn accent_is_always_blue() {
        use crate::theme::Accent;
        for f in ["accent=crimson
", "accent=lime
accent_v=3
", "accent=custom
accent_custom=123456
", ""] {
            assert_eq!(parse(f).accent, Accent::Blue);
        }
    }

    /// A window taking another's save keeps its own placement, tabs and panels (app/multi.rs).
    #[test]
    fn adopting_keeps_the_window_own() {
        use crate::theme::Accent;
        let mut mine = Settings { tabs: vec!["C:\\a".into(), "C:\\b".into()], tab_active: 1, explorer_visible: true, explorer_width: 0.0, ..Settings::default() };
        mine.window = Some(SavedWindow { left: 1, top: 2, right: 3, bottom: 4, maximized: false });
        let theirs = Settings { accent: Accent::Lime, tabs: vec!["::pc".into()], explorer_visible: false, explorer_width: 400.0, bookmarks: vec!["D:\\x".into()], ..Settings::default() };
        mine.adopt_shared(&theirs);
        assert_eq!(mine.accent, Accent::Lime);
        assert_eq!(mine.bookmarks, theirs.bookmarks);
        assert_eq!(mine.tabs.len(), 2);
        assert_eq!(mine.tab_active, 1);
        assert!(mine.explorer_visible);
        assert_eq!(mine.explorer_width, 0.0);
        assert_eq!(mine.window.map(|w| w.left), Some(1));
    }

    /// Views keep their layout since 3.1.32.0 (view4 lines): a view3 line's layout (never used) and a Columns one
    /// (a tab's own) read as the default's, which before its own line is the layout last picked, unless Columns.
    #[test]
    fn view_layouts_migrate() {
        use crate::explorer::{IconSize, Layout};
        let cols = "name:0,modified:156,size:76,type:84";
        let text = format!(
            "explorer_layout=tiles 240\nview3=folder;mixed;0;1;1;{cols};name asc;-;icons-l 240;C:\\a\nview4=folder;mixed;0;1;1;{cols};name asc;-;icons-l 240;C:\\b\nview4=folder;mixed;0;1;1;{cols};name asc;-;columns 240;C:\\c\n"
        );
        let s = parse(&text);
        assert_eq!(s.explorer_view_layout, Layout::Tiles);
        let layouts: Vec<Layout> = s.views.iter().map(|v| v.view.layout).collect();
        assert_eq!(layouts, [Layout::Tiles, Layout::Icons(IconSize::Large), Layout::Tiles]);
        assert_eq!(s.default_view().layout, Layout::Tiles);
        // Columns last picked: the default view is Details; its own line wins over both.
        assert_eq!(parse("explorer_layout=columns 240\n").explorer_view_layout, Layout::List);
        assert_eq!(parse("explorer_layout=columns 240\nexplorer_view_layout=small\n").explorer_view_layout, Layout::SmallIcons);
    }

    /// The status bar is a view's (2026-11-22): views saved before (`view4=`) take the default's, `view5=` its own.
    #[test]
    fn status_bar_per_view() {
        let cols = "name:0,modified:156,size:76,type:84";
        let text = format!("explorer_status_bar=0\nview4=folder;mixed;0;1;1;{cols};name asc;-;list 240;C:\\a\nview5=folder;mixed;0;1;1;{cols};name asc;-;list 240;1;C:\\b\n");
        let s = parse(&text);
        let bars: Vec<bool> = s.views.iter().map(|v| v.view.status_bar).collect();
        assert_eq!(bars, [false, true]);
        assert!(!s.default_view().status_bar);
        let again = parse(&format(&s));
        assert_eq!(again.views.iter().map(|v| v.view.status_bar).collect::<Vec<_>>(), [false, true]);
    }

    #[test]
    fn round_trips() {
        let s = Settings {
            window: Some(SavedWindow { left: -1900, top: 40, right: -100, bottom: 1000, maximized: true }),
            remember_window: true,
            sort: Sort { field: crate::folder::SortField::Date, descending: true },
            info_visible: true,
            info_width: 412.0,
            explorer_visible: true,
            explorer_width: 450.0,
            wheel_navigates: true,
            zoom_center: true,
            dblclick_photo_fullscreen: true,
            dblclick_video_zoom: true,
            theme: crate::theme::ThemeId::Paper,
            theme_follow: true,
            theme_dark: crate::theme::ThemeId::Black,
            theme_light: crate::theme::ThemeId::Paper,
            viewer_theme: ViewerTheme { theme: crate::theme::ThemeId::Paper, follow: true, dark: crate::theme::ThemeId::Midnight, light: crate::theme::ThemeId::Paper },
            bars_opaque: false,
            title_wordmark: true,
            title_bar: true,
            accent: crate::theme::Accent::Blue,
            accent_custom: 0x123456,
            checkerboard: false,
            checkerboard_video: true,
            backdrop: Backdrop::Off,
            cache_mb: 1024,
            recents_enabled: true,
            recents: Vec::new(),
            strip_visible: true,
            strip_height: 160.0,
            strip_fill: true,
            page_map: false,
            explorer_other_files: true,
            slideshow_seconds: 9,
            default_hint_dismissed: true,
            bookmarks: vec![PathBuf::from(r"S:\SFX Library"), PathBuf::from(r"C:\Users\me\Pictures")],
            visited: vec![PathBuf::from(r"C:\Users\me\Pictures\2026")],
            history_len: 15,
            explorer_group: crate::explorer::Group::Mixed,
            browse_share: 0.625,
            preview_closed: true,
            preview_closed2: false,
            preview_h: 0.3,
            preview_w: 0.35,
            inspector_side: InspectorSide::Right,
            panels2: Panels { side: InspectorSide::Top, preview_h: 0.6, preview_w: 0.45, info_visible: false, info_width: 380.0, strip_visible: false, strip_height: 140.0 },
            explorer_columns: vec![(crate::explorer::ColKind::Name, 0.0), (crate::explorer::ColKind::Taken, 150.0)],
            sidebar_width: 260.0,
            sidebar_rail: true,
            fly_width: 340.0,
            explorer_subfolders: true,
            explorer_hidden: true,
            explorer_status_bar: false,
            explorer_folder_sizes: false,
            explorer_stripes: false,
            cloud_icons: false,
            sidebar_stripes: true,
            sidebar_drive_space: false,
            histogram_folded: true,
            status_open: true,
            palette_width: 720.0,
            palette_height: 420.0,
            menu_height: 640.0,
            popup_height: 420.0,
            taskbar_folder_icon: false,
            taskbar_icon: TaskbarIcon::Black,
            shell_menu_items: false,
            spring_folders: false,
            enter_searches: false,
            space_previews: false,
            welcome_seen: 3,
            search_index: false,
            index_kinds: crate::index::Kinds { ssd: false, hdd: true, network: true },
            index_drives: vec![("1A2B3C4D".into(), true), ("00000001".into(), false)],
            explorer_height: 1, // one-row rows only (any other reads as 1)
            explorer_xsort: None,
            explorer_group_by: Some((crate::listgroups::GroupBy::Type, false)),
            explorer_layout: crate::explorer::Layout::Columns,
            explorer_column_w: 300.0,
            explorer_view_layout: crate::explorer::Layout::Icons(crate::explorer::IconSize::Large),
            views: vec![
                crate::explorer::SavedView {
                    path: PathBuf::from(r"C:\Users\me\Pictures; odd"),
                    scope: crate::explorer::Scope::Tree,
                    view: crate::explorer::View { group: crate::explorer::Group::FilesFirst, subfolders: true, other_files: true, height: 1, columns: crate::explorer::ColKind::defaults(), sort: Sort { field: crate::folder::SortField::Size, descending: true }, xsort: Some((crate::explorer::ColKind::Camera, false)), by: Some((crate::listgroups::GroupBy::Size, true)), layout: crate::explorer::Layout::Tiles, column_w: 280.0, status_bar: false },
                },
                crate::explorer::SavedView { path: PathBuf::from(r"D:\"), scope: crate::explorer::Scope::Off, view: crate::explorer::View::default() },
            ],
            sidebar_order: vec![crate::explorer::SideSection::History, crate::explorer::SideSection::Cloud, crate::explorer::SideSection::Places, crate::explorer::SideSection::Storage, crate::explorer::SideSection::Bookmarks, crate::explorer::SideSection::Network, crate::explorer::SideSection::Colours, crate::explorer::SideSection::Favourites],
            sidebar_closed: vec![crate::explorer::SideSection::Places],
            tag_orders: { let mut o: [Vec<String>; 2] = Default::default(); o[0] = vec![r"D:\Shoots".into(), "::favourites".into()]; o[1] = vec![r"C:\x".into()]; o },
            cloud_order: vec![r"C:\Users\x\OneDrive".into()],
            places_order: vec!["::pc".into(), r"C:\".into()],
            storage_order: vec![r"D:\".into(), "::pc".into()],
            network_order: Vec::new(),
            sidebar_hidden: vec![r"places:C:\Users\me\Desktop".into(), "storage:::pc".into()],
            sidebar_added: vec![r"places:F:\Work".into()],
            tabs: vec![r"C:\Users\me\Pictures".into(), "::favourites".into()],
            tab_active: 1,
            tab_layouts: vec![crate::explorer::Layout::Columns, crate::explorer::Layout::List],
            tabs2: vec![r"D:\Other".into(), "::pc".into()],
            tab_active2: 1,
            tab_layouts2: vec![crate::explorer::Layout::List, crate::explorer::Layout::Columns],
            split: 2,
            split_share: 0.375,
            pane_focus: 1,
            tabs_more: vec![(vec![r"E:\Third".into()], 0, vec![crate::explorer::Layout::List])],
            pane_tree: "H0.500(V0.375(*,*),*)".into(),
            pane_previews: vec![(2, true, Panels { side: InspectorSide::Left, preview_h: 0.5, preview_w: 0.25, info_visible: true, info_width: 330.0, strip_visible: false, strip_height: 120.0 })],
            date_show_date: false,
            date_show_time: true,
            date_two_digit_year: true,
            date_pad: false,
            date_align: false,
            date_24h: true,
            video_volume: 0.35,
            video_muted: true,
            video_autoplay: false,
            video_frames: false,
            video_passthrough: false,
            video_loop_secs: u32::MAX,
            video_start_muted: true,
            video_resume: false,
            wheel_volume: 10,
            scroll_mouse: 150,
            scroll_touchpad: 70,
            audio_graph: true,
            audio_spectrum: true,
            text_wrap: false,
            text_font: "Cascadia Mono".into(),
            text_font_weight: 700,
            text_font_italic: true,
            text_font_pt: 12.0,
            text_status: false,
            text_numbers: false,
            text_spell: false,
            text_autocorrect: false,
            text_markdown: false,
            text_margins: [500, 600, 700, 800],
            subtitle_styles: {
                let mut v = crate::substyle::presets();
                v[1].colour = 0x123456;
                v.push(crate::substyle::SubStyle::named("Mine"));
                v
            },
            subtitle_style: 2,
            subtitle_style_default: 1,
            rename_presets: {
                let mut v = crate::renamer::presets();
                v.swap(0, 2);
                v.push(crate::renamer::Preset { name: "Mine".into(), opts: crate::renamer::Options { find: "a\\d".into(), regex: true, ..Default::default() } });
                v
            },
            rename_preset: 3,
            rename_last: Some(crate::renamer::Options { replace: "{nn} {name}".into(), extension: true, ..Default::default() }),
            rename_window: Some(SavedWindow { left: 100, top: 80, right: 1100, bottom: 800, maximized: false }),
            text_size: 14.5,
            ui_scale: 1.25,
            spacing: 1.5,
            click_hides_ui: true,
            click_hides_inspector: true,
            viewer_path_title: true,
            viewer_one_window: true,
            clean_hides_captions: true,
            start_at: StartAt::ThisPc,
            start_folder: Some(PathBuf::from(r"D:\Photos")),
            restore_tabs: false,
            confirm_recycle: false,
            keybinds: vec![(crate::keys::Cmd::Info, [crate::keys::Chord::parse("Ctrl+Shift+F7"), crate::keys::Chord::parse("F8")]), (crate::keys::Cmd::Edit, [None, None])],
            open_with: {
                let mut c = crate::filetypes::Choices::default();
                c.set(crate::filetypes::Slot::Kind(3), crate::filetypes::Opener::Windows);
                c.extras.push(("blend".into(), crate::filetypes::Opener::Windows));
                c
            },
            viewer: ViewerSide { window: Some(SavedWindow { left: 5, top: 6, right: 805, bottom: 606, maximized: false }), info_visible: true, info_width: 300.0, explorer_visible: true, explorer_width: 520.0, strip_visible: true, strip_height: 120.0, sidebar_width: 260.0, sidebar_rail: true },
            archive_own_window: false,
            archive: ArchiveSide { window: Some(SavedWindow { left: 7, top: 8, right: 907, bottom: 708, maximized: true }), tree: false, tree_width: 300.0 },
            archive_columns: vec![(crate::explorer::ColKind::Size, 90.0), (crate::explorer::ColKind::Name, 0.0)],
            archive_find_columns: vec![(crate::explorer::ColKind::Name, 0.0), (crate::explorer::ColKind::Parent, 130.0)],
        };
        assert_eq!(parse(&format(&s)), s);
        assert_eq!(parse(&format(&Settings::default())), Settings::default());
    }

    #[test]
    fn recents_move_to_the_front_and_cap() {
        let mut s = Settings::default();
        let last = RECENT_CAPACITY + 2;
        for i in 0..=last {
            assert!(s.push_recent(&PathBuf::from(format!(r"C:\p\{i}.jpg"))));
        }
        assert_eq!(s.recents.len(), RECENT_CAPACITY);
        assert!(!s.push_recent(&PathBuf::from(format!(r"c:\P\{last}.JPG")))); // already first
        assert!(s.push_recent(&PathBuf::from(r"C:\p\10.jpg")));
        assert_eq!(s.recents[0], PathBuf::from(r"C:\p\10.jpg"));
        assert_eq!(s.recents.iter().filter(|r| r.ends_with("10.jpg")).count(), 1);
        // Written and read back.
        assert_eq!(parse(&format(&s)).recents, s.recents);
        s.recents_enabled = false;
        assert!(!s.push_recent(&PathBuf::from(r"C:\p\new.jpg")));
    }

    #[test]
    fn carries_the_csharp_settings_over() {
        use std::collections::HashMap;
        let m: HashMap<&str, Legacy> = [
            ("SortField", Legacy::Int(1)),
            ("SortDirection", Legacy::Int(1)),
            ("StripVisible", Legacy::Bool(true)),
            ("StripHeight", Legacy::Int(9999)),
            ("InfoWidth", Legacy::Int(400)),
            ("Theme", Legacy::Int(1)),
            ("WheelMode", Legacy::Int(1)),
            ("CacheBudgetMB", Legacy::Int(1024)),
            ("RecentFiles", Legacy::Str("C:\\a.jpg\nD:\\b.png\n".into())),
            ("WindowX", Legacy::Int(-1900)),
            ("WindowY", Legacy::Int(40)),
            ("WindowW", Legacy::Int(1600)),
            ("WindowH", Legacy::Int(900)),
            ("WasMaximized", Legacy::Bool(true)),
            ("ExplorerVisible", Legacy::Str("not a bool".into())),
        ]
        .into_iter()
        .collect();
        let s = from_legacy(|k| m.get(k).cloned());
        assert_eq!(s.sort, Sort { field: crate::folder::SortField::Date, descending: true });
        assert!(s.strip_visible && s.theme == crate::theme::ThemeId::Black && s.wheel_navigates && !s.zoom_center);
        assert_eq!(s.strip_height, STRIP_MAX);
        assert_eq!(s.info_width, 400.0);
        assert_eq!(s.cache_mb, 1024);
        assert!(!s.explorer_visible, "a wrongly typed value keeps its default");
        assert_eq!(s.recents, vec![PathBuf::from("C:\\a.jpg"), PathBuf::from("D:\\b.png")]);
        assert_eq!(s.window, Some(SavedWindow { left: -1900, top: 40, right: -300, bottom: 940, maximized: true }));
        assert_eq!(from_legacy(|_| None), Settings::default());
    }

    #[test]
    fn ignores_junk_and_bad_rects() {
        let s = parse("garbage\nwindow=10 10 5 5 0\nremember_window=0\nunknown=1");
        assert_eq!(s.window, None);
        assert!(!s.remember_window);
    }

    #[test]
    fn auto_goes_by_the_panes_shape() {
        let at = |side: InspectorSide, w: f32, h: f32| side.auto_in(crate::gfx::rect(0.0, 0.0, w, h));
        assert_eq!(at(InspectorSide::Bottom, 1200.0, 900.0), InspectorSide::Right);
        assert_eq!(at(InspectorSide::Bottom, 600.0, 900.0), InspectorSide::Bottom);
        assert_eq!(at(InspectorSide::Bottom, 1000.0, 1400.0), InspectorSide::Bottom);
        // Held a little past where it came.
        assert_eq!((at(InspectorSide::Bottom, 880.0, 700.0), at(InspectorSide::Right, 880.0, 700.0)), (InspectorSide::Bottom, InspectorSide::Right));
        assert_eq!(at(InspectorSide::Right, 850.0, 700.0), InspectorSide::Bottom);
        // 4.0.25.0 saved its default as "bottom".
        assert_eq!((InspectorSide::parse("bottom"), InspectorSide::parse("below")), (InspectorSide::Auto, InspectorSide::Bottom));
    }

    #[test]
    fn older_files_carry_over() {
        use crate::explorer::SideSection::*;
        // Collections became Favourites and Colour tags: together where it was, the colours in its rows' order, folded if it
        // was; Favourites hidden in it is folded.
        let s = parse("sidebar_order=history,collections,bookmarks\ncollection_order=3,0,1\nsidebar_closed=places\nsidebar_hidden=collections:::favourites|places:C:\\x\n");
        assert_eq!(s.sidebar_order[0], History);
        assert_eq!(s.sidebar_order[1..4], [Favourites, Colours, Cloud]);
        assert_eq!(s.tag_orders[1], ["::colour:2", "::colour:0"]);
        assert_eq!(s.sidebar_order.last(), Some(&Bookmarks));
        assert_eq!(s.sidebar_closed, vec![Places, Favourites]);
        assert_eq!(s.sidebar_hidden, vec![r"places:C:\x".to_string()]);
        assert_eq!(parse(&format(&s)), s);
        assert_eq!(parse("sidebar_closed=collections\n").sidebar_closed.len(), 2);
        // History keeps as many as it's set to, 5 to 20.
        let many: String = (0..30).map(|i| format!("visited=C:\\{i}\n")).collect();
        assert_eq!(parse(&many).visited.len(), 10);
        assert_eq!(parse(&format!("history_length=15\n{many}")).visited.len(), 15);
        assert_eq!(parse(&format!("{many}history_length=5\n")).visited.len(), 5);
        assert_eq!(parse("history_length=99\n").history_len, 20);
        // The scroll speed's 80 % became 100 %.
        for (old, new) in [(100, 100), (80, 100), (160, 200), (40, 50)] {
            assert_eq!(parse(&format!("scroll_mouse={old}\n")).scroll_mouse, new, "{old}");
        }
    }

    /// Another window saving settings doesn't change which subtitle style the styles card here is on, even when the list
    /// changed under it.
    #[test]
    fn a_sync_keeps_the_picked_subtitle_style() {
        let mut mine = Settings { subtitle_style: 2, ..Settings::default() };
        let mut theirs = Settings { accent: crate::theme::Accent::Lime, ..Settings::default() };
        let name = mine.subtitle_styles[2].name.clone();
        mine.adopt_shared(&theirs);
        assert_eq!(mine.sub_style().name, name);
        theirs.subtitle_styles.remove(0);
        mine.adopt_shared(&theirs);
        assert_eq!(mine.sub_style().name, name);
        theirs.subtitle_styles.truncate(1);
        mine.adopt_shared(&theirs);
        assert_eq!(mine.subtitle_style, 0);
    }
}
