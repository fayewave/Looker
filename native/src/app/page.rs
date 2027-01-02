//! The Settings card, as VEIL's screenshot app has it: a card in the middle of the window over the viewer, which
//! dims behind it as the card fades in and grows from 96 %. A sidebar of sections at the left (General, Appearance,
//! Viewer, Video and audio, Explorer, Search index, and About: the settings redesign);
//! the picked section's title, then its rows in groups under headings, each row plain on the card: a
//! label with a hint under it (wrapped, never cut short) and its control at the right (no boxes round
//! the groups, no lines between the rows). A new section shows at once (no fade since 2026-12-15);
//! the rows scroll on a spring when they don't fit. Every control applies the moment it changes; there is no
//! Save. Escape, the close button, Ctrl+, or a press outside the card puts it away.
//!
//! While it is open every shortcut but Escape and Ctrl+, is off, and the viewer behind takes no input.

use std::time::Instant;

use super::revert::{REVERT_ROOM, Revert};
use super::*;
use crate::motion::{self, Ease};
use crate::settings::CACHE_CHOICES;
use crate::store::UpdateStatus;
use crate::theme::{self, ThemeId};

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

const SIDEBAR_W: f32 = 210.0;
/// The section list's in a narrow window, where the card is less than this wide; the pane's sides are closer too.
const SIDEBAR_NARROW: f32 = 176.0;
const NARROW_CARD: f32 = 640.0;
const PANE_SIDE_NARROW: f32 = 20.0;
fn item_h() -> f32 { crate::gfx::tsr(34.0) }
/// The gap between the sidebar's sections.
const ITEM_GAP: f32 = 2.0;
pub(super) const ROW_H: f32 = 36.0;
const CARD_W: f32 = 960.0;
const CARD_H: f32 = 640.0;
const CARD_MAX_W: f32 = 1000.0;
const CARD_MAX_H: f32 = 900.0;
const CARD_SHARE_W: f32 = 0.72;
const CARD_SHARE_H: f32 = 0.85;
/// Which theme a chip picks (its `Hit::ThemeChip` code's high bits): the one in use, or with Sync with Windows theme on, the
/// one for when Windows is dark or light.
pub(super) const CHIPS_ANY: u8 = 0x00;
pub(super) const CHIPS_DARK: u8 = 0x10;
pub(super) const CHIPS_LIGHT: u8 = 0x20;
/// With one of the above: the chip picks the Looker View windows' own theme (`Settings::viewer_theme`).
pub(super) const CHIPS_VIEWER: u8 = 0x40;

pub(super) const PANE_LEFT: f32 = 32.0;
pub(super) const PANE_RIGHT: f32 = 32.0;
/// The titles' line, on the sidebar and the pane: how far down it is, and its height.
const HEAD_TOP: f32 = 22.0;
const HEAD_H: f32 = 32.0;
/// The pane's head: the section's title.
const PANE_HEAD: f32 = 72.0;
/// A search's, with a line under the title.
const PANE_HEAD_FOUND: f32 = 92.0;
/// Where the sidebar's sections start, under its title and search box.
const NAV_TOP: f32 = 108.0;
/// How many releases About shows: the latest.
const ABOUT_RELEASES: usize = 1;
/// The sections a search looks through, in the sidebar's order.
const SEARCHED: [Section; 9] = Section::ALL;
/// The slideshow stepper's values, in seconds (a stepper, a drop-down before). A value set
/// otherwise steps to its neighbours here.
const SLIDESHOW_STEPS: [u32; 19] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 15, 20, 25, 30, 45, 60, 90, 120];
const WHEEL_STEP: f32 = 160.0;
const STORE: &str = "ms-windows-store://pdp/?productid=9NV130N4C2GZ";
/// Support (2026-12-25; an email until 4.0.91.0): the public repo's Issues.
const ISSUES: &str = "https://github.com/fayewave/Looker/issues";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Setting {
    Wheel,
    Zoom,
    Cache,
    /// General: where new windows and tabs open, tabs coming back, asking before recycling.
    StartAt,
    RestoreTabs,
    ConfirmRecycle,
    Window,
    /// Looker View's home page lists recent files (off clears the list).
    Recents,
    TaskbarIcon,
    /// Appearance's Taskbar icon (`Settings::taskbar_icon`).
    TaskbarColour,
    Checkerboard,
    CheckerboardVideo,
    Backdrop,
    /// Sync with Windows theme: both kinds of window's themes.
    ThemeFollow,
    VideoLoop,
    VideoMuted,
    VideoResume,
    AudioGraph,
    /// Appearance's Looker name beside the icon in an explorer window (`Settings::title_wordmark`).
    TitleWordmark,
    /// Its "Separate title bar" (`Settings::title_bar`).
    TitleBar,
    /// Viewer's double-click on a photo (or any file but a video) and on a video: zoom or full screen.
    DblPhoto,
    DblVideo,
    CleanClick,
    CleanInspector,
    ViewerPathTitle,
    ViewerOneWindow,
    ArchiveWindow,
    CleanCaptions,
    Passthrough,
    /// Video and audio's Default subtitle style (`Settings::subtitle_style_default`).
    SubDefault,
    /// Open folders in Looker (`folderhandler.rs`).
    OpenFolders,
    /// The search index (`index.rs`).
    SearchIndex,
    /// Explorer's switches: Folder sizes, Windows' right-click items, spring-loaded folders,
    /// Enter searching every folder inside, Space previewing the file under the pointer.
    FolderSizes,
    /// The kinds of drive indexed by default (`index::Kinds`).
    IndexSsd,
    IndexHdd,
    IndexNetwork,
    /// Alternating row colours.
    Stripes,
    SidebarStripes,
    ShellItems,
    Spring,
    EnterSearch,
    SpacePreview,
    /// The Subtitle styles card's (`substyle.rs`): the style in use's font, weight, box, italics, file colours.
    SubFont,
    SubWeight,
    SubBackdrop,
    SubItalic,
    SubFileColours,
}

/// What the card shows: Settings, or the Subtitle styles (`substyle.rs`) in the same frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Settings,
    Styles,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Section {
    General,
    /// The explorer's own settings.
    Explorer,
    /// The search index, its figures and what searches do (indexpage.rs).
    Index,
    Viewer,
    /// What each type of file opens with from Looker (filetypes_page.rs).
    FileTypes,
    Video,
    Appearance,
    /// Every command's key, changeable (keybinds.rs).
    Keybinds,
    /// The version, updates, the latest release's changes, links and licences.
    About,
}

impl Section {
    /// The sidebar's sections (the settings redesign, 2026-12-15: Advanced went into General, What's New into
    /// About).
    /// Explorer second, Viewer, then the search index.
    pub const ALL: [Section; 9] = [Section::General, Section::Explorer, Section::Viewer, Section::Index, Section::FileTypes, Section::Appearance, Section::Video, Section::Keybinds, Section::About];

    fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Explorer => "Explorer",
            Section::Index => "Search index",
            Section::Viewer => "Viewer",
            Section::FileTypes => "Default apps",
            Section::Video => "Video and audio",
            Section::Appearance => "Appearance",
            Section::Keybinds => "Keybinds",
            Section::About => "About",
        }
    }

    fn icon(self) -> u16 {
        match self {
            Section::General => 0xE713,
            Section::Explorer => 0xE8B7,
            Section::Index => 0xEC50,
            Section::Viewer => 0xE890,
            Section::FileTypes => 0xF80D,
            Section::Video => 0xE714,
            Section::Appearance => 0xE790,
            Section::Keybinds => 0xE765,
            Section::About => 0xE946,
        }
    }
}

/// Link buttons, by what they do.
pub(super) mod link {
    pub const STORE: u8 = 1;
    pub const RESET: u8 = 2;
    pub const UPDATE_NOW: u8 = 3;
    pub const CHECK: u8 = 4;
    pub const DEFAULT_APP: u8 = 5;
    pub const LOGS: u8 = 6;
    pub const LICENCES: u8 = 7;
    pub const SUB_STYLES: u8 = 8;
    /// Advanced: the welcome on the next launch, as on a first one.
    pub const WELCOME_NEXT: u8 = 15;
    /// Advanced: the welcome set for the next launch, Looker closes and opens again to show it.
    pub const WELCOME_RESTART: u8 = 19;
    /// About: Support (`ISSUES`) and VEIL's lockup (veil.page).
    pub const SUPPORT: u8 = 17;
    pub const VEIL: u8 = 18;
    /// Video and audio: add or remove the user's libdvdcss (copy-protected DVDs, dvdcss.rs).
    pub const DVDCSS_ADD: u8 = 20;
    pub const DVDCSS_REMOVE: u8 = 21;
    /// Keybinds: every one back to its default.
    pub const KEYS_RESET: u8 = 40;
    /// File types: every type set apart from its kind follows it again.
    pub const TYPES_RESET: u8 = 41;
    /// General: forget recent files, the folders visited (the sidebar's History) and the palette's picks.
    pub const CLEAR_HISTORY: u8 = 24;
}

pub(super) struct Page {
    /// False while it fades away (it takes no input then).
    pub open: bool,
    /// The sidebar's search box (the settings redesign, stage 3): its text, whether it has the keys,
    /// and where its text was drawn (for the caret under a press).
    pub(super) find: crate::ui::TextField,
    pub(super) find_focus: bool,
    pub(super) find_rect: D2D_RECT_F,
    /// Keybinds' own search box at the top of its rows: it filters the commands by name or key. While
    /// `find_focus`, `on_keys` says this box has the keys rather than the sidebar's.
    pub(super) key_find: crate::ui::TextField,
    pub(super) key_find_rect: D2D_RECT_F,
    pub(super) on_keys: bool,
    /// File types (its search box is `key_find`): the box a type is added in, whether it has the keys while `find_focus`,
    /// why the last one typed was no good; how far each kind is unfolded; the apps of the menu that's open; whether what
    /// it lists has been looked up ahead.
    pub(super) add_type: crate::ui::TextField,
    pub(super) add_rect: D2D_RECT_F,
    pub(super) on_add: bool,
    pub(super) add_note: Option<&'static str>,
    pub(super) kind_folds: [Ease<1>; crate::filetypes::Kind::ALL.len()],
    /// The text scale it opened at: its size follows that, so the text size's buttons stay put as they're pressed.
    card_ts: f32,
    pub(super) apps: Vec<crate::shellverbs::App>,
    pub(super) types_warmed: bool,
    pub(super) mode: Mode,
    pub(super) shown: Ease<1>,
    section: Section,
    pub(super) switched: Instant,
    /// Settings and the Subtitle styles swapped in the card: the switch's fade covers the whole card, sidebar too.
    pub(super) switch_card: bool,
    /// The rows' scroll: where it's going, and where it is, how fast, and when that was (a spring).
    pub(super) target: f32,
    pub(super) pos: f32,
    pub(super) vel: f32,
    then: Instant,
    pub(super) content_h: f32,
    pub(super) view_h: f32,
    /// Dragging the scrollbar: the pointer's offset from where the thumb's travel starts.
    pub(super) thumb_drag: Option<f32>,
    /// The styles card: the preview's scene (None: the video if one shows), a stepper's number being dragged
    /// (which, from where, from what), where the preview was last drawn, and its subtitle's picture.
    pub(super) scene: Option<u8>,
    pub(super) style_drag: Option<(crate::substyle::Num, f32, f32)>,
    /// The preview's two photos on the device.
    pub(super) scenes: super::substyle::Scenes,
    pub(super) preview_rect: Option<D2D_RECT_F>,
    pub(super) preview: Option<super::substyle::Preview>,
    /// The style being changed, not saved yet (the style in use's).
    pub(super) draft: Option<crate::substyle::SubStyle>,
    /// Appearance: the theme list while it's open, and where the explorer windows' and viewer windows' drop-downs are.
    pub(super) theme_list: Option<super::appearance::ThemeList>,
    pub(super) theme_boxes: [D2D_RECT_F; 2],
    /// Where each row was drawn last frame (`Rows::cards`): the one under the pointer lights up.
    pub(super) cards: Vec<D2D_RECT_F>,
    /// What's New's measured cards, for the width and text size they were measured at.
    notes: Option<Notes>,
    /// The releases whose changes were opened, by version.
    note_folds: std::collections::HashMap<&'static str, NoteFold>,
    /// The keyboard's (pagekeys.rs): the controls Tab stops at as last drawn, the one it's on and its place among them, whether it
    /// shows its ring, the first hit of the card's own, and where the rows are cut off.
    pub(super) stops: Vec<super::pagekeys::Stop>,
    pub(super) kb: Option<Hit>,
    pub(super) kb_at: usize,
    pub(super) kb_on: bool,
    pub(super) hits_from: usize,
    pub(super) rows_view: D2D_RECT_F,
    /// The section list's scroll in a low window: where it is, how far it goes, its right edge, and the section last brought into
    /// view.
    nav: Ease<1>,
    nav_max: f32,
    nav_right: f32,
    nav_shown: Option<Section>,
    /// Keybinds: the command (and which of its two) waiting for a key, and why the last key tried for one was no good.
    pub(super) recording: Option<(Cmd, u8)>,
    pub(super) key_note: Option<(Cmd, String)>,
    /// Search index: its bar (-1 before the first figures), the figures drawn (`index::Overview::version`), and whether
    /// `TIMER_INDEX` runs.
    pub(super) index_bar: Ease<1>,
    pub(super) index_seen: u64,
    pub(super) index_watched: bool,
}

/// What's New's layout: each release's list height and its changes' wrapped heights, measured once for a width,
/// text size and DPI (hundreds of changes: measuring them every frame would cost more than drawing).
struct Notes {
    key: (f32, f32, f32, usize),
    cards: Vec<(f32, Vec<f32>)>,
}

/// A release's changes opened with Show more: how far (0..1), and its card's height as last drawn.
struct NoteFold {
    open: Ease<1>,
    last_h: f32,
}

/// How much of a release's changes shows before Show more, and how long opening them takes (seconds).
const NOTE_FOLDED: f32 = 168.0;
const NOTE_FOLD: f32 = 0.32;

impl Page {
    pub fn new(section: Section) -> Page {
        let mut shown = Ease::at([0.0]).over(crate::motion::POPUP);
        let now = Instant::now();
        shown.set([1.0], now);
        Page {
            open: true,
            mode: Mode::Settings,
            shown,
            section,
            switched: now - std::time::Duration::from_secs(1),
            switch_card: false,
            target: 0.0,
            pos: 0.0,
            vel: 0.0,
            then: now,
            content_h: 0.0,
            view_h: 0.0,
            thumb_drag: None,
            scene: None,
            style_drag: None,
            scenes: Default::default(),
            preview_rect: None,
            preview: None,
            draft: None,
            theme_list: None,
            theme_boxes: Default::default(),
            cards: Vec::new(),
            stops: Vec::new(),
            kb: None,
            kb_at: 0,
            kb_on: false,
            hits_from: 0,
            rows_view: D2D_RECT_F::default(),
            nav: Ease::at([0.0]),
            nav_max: 0.0,
            nav_right: 0.0,
            nav_shown: None,
            recording: None,
            key_note: None,
            notes: None,
            note_folds: Default::default(),
            find: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
            find_focus: false,
            find_rect: D2D_RECT_F::default(),
            key_find: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
            key_find_rect: D2D_RECT_F::default(),
            on_keys: false,
            add_type: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
            add_rect: D2D_RECT_F::default(),
            on_add: false,
            add_note: None,
            kind_folds: [Ease::at([0.0]).over(FOLD); crate::filetypes::Kind::ALL.len()],
            card_ts: gfx::ts(),
            apps: Vec::new(),
            types_warmed: false,
            index_bar: Ease::at([-1.0]).over(super::indexpage::BAR_EASE),
            index_seen: 0,
            index_watched: false,
        }
    }

    /// The search box that has (or last had) the keys: Keybinds' own, or the sidebar's.
    pub(super) fn find_field(&mut self) -> &mut crate::ui::TextField {
        if self.on_add { &mut self.add_type } else if self.on_keys { &mut self.key_find } else { &mut self.find }
    }

    pub(super) fn find_field_rect(&self) -> D2D_RECT_F {
        if self.on_add { self.add_rect } else if self.on_keys { self.key_find_rect } else { self.find_rect }
    }

    /// Keybinds' box (or File types') shows and filters its rows (no search through every section is on).
    pub(super) fn keys_filtering(&self) -> bool {
        self.mode == Mode::Settings && matches!(self.section, Section::Keybinds | Section::FileTypes) && !self.searching()
    }

    /// Search index shows, with its figures.
    pub(super) fn on_index(&self) -> bool {
        self.mode == Mode::Settings && self.section == Section::Index && !self.searching()
    }

    pub(super) fn on_file_types(&self) -> bool {
        self.section == Section::FileTypes
    }

    /// Settings shows a search's results (the sidebar's box has words in it).
    pub fn searching(&self) -> bool {
        self.mode == Mode::Settings && !self.find.edit.text().trim().is_empty()
    }

    /// The Subtitle styles card.
    pub fn styles() -> Page {
        Page { mode: Mode::Styles, ..Page::new(Section::Video) }
    }

    pub(super) fn max_scroll(&self) -> f32 {
        (self.content_h - self.view_h).max(0.0)
    }

    /// Scrolling follows a critically damped spring rather than the ease: each wheel notch moves the target and
    /// the speed carries on smoothly instead of restarting the curve. True while it moves.
    fn step_scroll(&mut self) -> bool {
        const OMEGA: f32 = 30.0;
        let now = Instant::now();
        self.target = self.target.clamp(0.0, self.max_scroll());
        if !motion::enabled() {
            self.pos = self.target;
            self.vel = 0.0;
            self.then = now;
            return false;
        }
        let dt = now.saturating_duration_since(self.then).as_secs_f32().min(0.05);
        self.then = now;
        let x = self.pos - self.target;
        let k = (-OMEGA * dt).exp();
        let b = self.vel + OMEGA * x;
        self.pos = self.target + (x + b * dt) * k;
        self.vel = (self.vel - OMEGA * b * dt) * k;
        if (self.pos - self.target).abs() < 0.25 && self.vel.abs() < 4.0 {
            self.pos = self.target;
            self.vel = 0.0;
            return false;
        }
        true
    }
}

/// The slideshow's seconds `n` steps along `SLIDESHOW_STEPS` from `v` (− back, + on), held at the ends. From a
/// value between two steps, the first step goes to the neighbour on that side.
fn slideshow_stepped(v: u32, n: i32) -> u32 {
    let last = SLIDESHOW_STEPS.len() as i32 - 1;
    let i = match SLIDESHOW_STEPS.binary_search(&v) {
        Ok(i) => i as i32 + n,
        // Between steps `i - 1` and `i`.
        Err(i) if n < 0 => i as i32 + n,
        Err(i) if n > 0 => i as i32 + n - 1,
        Err(_) => return v,
    };
    SLIDESHOW_STEPS[i.clamp(0, last) as usize]
}

/// The double-click drop-downs' choices.
const DBL_ZOOM: &str = "Zoom to 100% and back";
const DBL_FULL: &str = "Full screen";

/// The choices of a drop-down setting, and which is picked.
pub(super) fn choices(s: &Settings, which: Setting) -> (Vec<String>, usize) {
    let owned = |v: &[&str]| v.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    match which {
        Setting::Wheel => (owned(&["Zoom in and out", "Next and previous file"]), s.wheel_navigates as usize),
        Setting::Backdrop => (
            settings::Backdrop::ALL.iter().map(|b| b.label().to_string()).collect(),
            settings::Backdrop::ALL.iter().position(|b| *b == s.backdrop).unwrap_or(0),
        ),
        Setting::TaskbarColour => (
            settings::TaskbarIcon::ALL.iter().map(|i| i.label().to_string()).collect(),
            settings::TaskbarIcon::ALL.iter().position(|i| *i == s.taskbar_icon).unwrap_or(0),
        ),
        Setting::Zoom => (owned(&["The mouse pointer", "The middle of the view"]), s.zoom_center as usize),
        // The folder by its name once one is chosen; picking it again chooses another.
        Setting::StartAt => {
            // The folder chosen before has a line of its own, so another can always be picked.
            let mut names = owned(&["Last used folder", "This PC"]);
            names.extend(s.start_folder.as_deref().map(crate::explorer::folder_name));
            names.push("Choose a folder\u{2026}".into());
            (names, settings::StartAt::ALL.iter().position(|a| *a == s.start_at).unwrap_or(0))
        }
        Setting::Cache => (
            owned(&["128 MB", "256 MB", "512 MB", "1 GB", "2 GB"]),
            CACHE_CHOICES.iter().position(|&m| m >= s.cache_mb).unwrap_or(2),
        ),
        Setting::VideoLoop => (
            owned(&["Never", "5 seconds", "10 seconds", "30 seconds", "1 minute", "Always"]),
            settings::LOOP_CHOICES.iter().position(|&c| c == s.video_loop_secs).unwrap_or(2),
        ),
        Setting::SubDefault => (s.subtitle_styles.iter().map(|st| st.name.clone()).collect(), s.subtitle_style_default.min(s.subtitle_styles.len() - 1)),
        Setting::DblPhoto => (owned(&[DBL_ZOOM, DBL_FULL]), s.dblclick_photo_fullscreen as usize),
        Setting::DblVideo => (owned(&[DBL_FULL, DBL_ZOOM]), s.dblclick_video_zoom as usize),
        _ => (Vec::new(), 0),
    }
}

/// Lays rows out down the pane.
pub(super) struct Rows {
    pub(super) x: f32,
    pub(super) w: f32,
    pub(super) y: f32,
    /// The pane's left edge and width. The rows (`x`, `w`) sit right of a column of the groups' names, `names` wide
    /// (0 in a narrow pane: a name is over its rows).
    pub(super) left: f32,
    pub(super) full: f32,
    names: f32,
    /// The least the next group's top can be: a link under a group's name needs the room.
    floor: f32,
    /// Each row as drawn, in order, and how lit each is (its hover fade, by the same order last frame).
    pub(super) cards: Vec<D2D_RECT_F>,
    pub(super) lit: Vec<f32>,
    /// How far in the next rows' text starts (`SUB_INSET` for rows that belong to the switch above them).
    pub(super) inset: f32,
    /// Where the rows began (a heading there has no room above it).
    pub(super) top: f32,
    /// The section whose rows these are (a search's results run through several).
    pub(super) section: Section,
    /// Searching (the sidebar's box): only the rows that match are laid out, under their section's name.
    pub(super) find: Option<Find>,
}

/// A search through the settings (the settings redesign, stage 3). Every section's page draws its
/// rows as always; a row that doesn't match goes to `LIMBO`, outside the view, so its control draws there unseen and
/// its hits are clipped away. A section's name heads its first match (`heads`, drawn by `App::find_heads`).
pub(super) struct Find {
    /// The words typed, lower-cased: a row matches when each is in its label, hint or `keys`.
    pub(super) words: Vec<String>,
    /// More words for the next row only (`Rows::keys`): what people might call it.
    pub(super) keys: &'static str,
    /// The section's and the group's names whose rows these are, lower-cased: they find all of them.
    names: (String, String),
    /// The section's name is still to be drawn above its first match.
    pub(super) head_due: bool,
    pub(super) heads: Vec<(Section, Head)>,
    pub(super) found: usize,
}

/// How far in a row's text sits when it belongs to the switch above it.
const SUB_INSET: f32 = 20.0;

/// Where a row that doesn't match a search is put: far above anything shown.
pub(super) const LIMBO: f32 = -1.0e6;

impl Find {
    pub(super) fn new(query: &str) -> Find {
        Find { words: query.to_lowercase().split_whitespace().map(str::to_string).collect(), keys: "", names: Default::default(), head_due: false, heads: Vec::new(), found: 0 }
    }

    /// Every word typed is somewhere in `label`, `hint` or the row's keys, or begins one of its section's or group's name.
    fn matches(&self, label: &str, hint: &str) -> bool {
        let hay = format!("{label} {hint} {}", self.keys).to_lowercase();
        let named = |w: &str| [&self.names.0, &self.names.1].iter().any(|n| n.split(|c: char| !c.is_alphanumeric()).any(|n| n.starts_with(w)));
        self.words.iter().all(|w| hay.contains(w.as_str())) || self.words.iter().all(|w| named(w))
    }
}

impl Rows {
    /// Searching: only matches are laid out.
    pub(super) fn searching(&self) -> bool {
        self.find.is_some()
    }

    /// A narrower column of names, for a page whose rows need the room (Keybinds: long commands and two boxes).
    pub(super) fn short_names(&mut self) {
        self.names = (self.names * 0.6).round();
    }

    /// More words the next row is found by in a search (Interface size by "zoom", say).
    pub(super) fn keys(&mut self, keys: &'static str) {
        if let Some(f) = &mut self.find {
            f.keys = keys;
        }
    }

    /// A search's results move on to `sec`'s rows: its name heads its first match.
    pub(super) fn begin_section(&mut self, sec: Section) {
        self.section = sec;
        if let Some(f) = &mut self.find {
            f.head_due = true;
            f.names = (sec.label().to_lowercase(), String::new());
        }
    }

    /// Whether a row with `label` and `hint` is laid out: always, unless a search leaves it out. The first match of a
    /// section gets the room for its name above it.
    pub(super) fn admit(&mut self, g: &Gfx, label: &str, hint: &str) -> bool {
        let Some(f) = &mut self.find else { return true };
        let hit = f.matches(label, hint);
        f.keys = "";
        if !hit {
            return false;
        }
        f.found += 1;
        if std::mem::take(&mut f.head_due) {
            let sec = self.section;
            let head = self.group(g);
            if head.beside {
                self.floor = head.r.bottom + LINK_H;
            }
            if let Some(f) = &mut self.find {
                f.heads.push((sec, head));
            }
        }
        true
    }

    /// Where a row a search leaves out is put (its control draws there, out of sight).
    fn limbo(&self, h: f32) -> D2D_RECT_F {
        rect(self.x, LIMBO, self.w, h.max(40.0))
    }

    /// The next `h` down the pane, a row's: a faint wash behind it, a little wider than its text, as far as it's `lit`
    /// (the pointer's over it). The next row starts at its bottom.
    pub(super) fn band(&mut self, g: &Gfx, h: f32, lit: f32) -> D2D_RECT_F {
        let top = g.snap(self.y);
        let h = g.snap(h).max(g.px());
        let band = rect(self.x, top, self.w, h);
        if lit > 0.0 {
            g.fill_round(rect(self.x - WASH, top, self.w + WASH * 2.0, h), ui::CONTROL_R, ui::ghost_fill(theme::raised(), 0.45 * lit));
        }
        self.y = top + h;
        band
    }

    /// A row whose control is a switch: its text runs nearly to the edge.
    pub(super) fn switch_row(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        self.row_room(g, label, hint, ui::SWITCH_W + 32.0 + REVERT_ROOM)
    }

    /// A row whose control is a text button.
    pub(super) fn button_row(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        self.row_room(g, label, hint, 168.0)
    }

    /// A row with `label` (and a hint under it, if any), and `room` for its control at the right. Where that leaves the label too
    /// little, the control goes under it. Returns where the control goes: the row, or the strip under its text.
    pub(super) fn row_room(&mut self, g: &Gfx, label: &str, hint: &str, room: f32) -> D2D_RECT_F {
        if !self.admit(g, label, hint) {
            return self.limbo(crate::gfx::tsr(ROW_H));
        }
        let t = theme::raised();
        let wide_w = self.w - self.inset;
        let label_w = wide(label);
        let label_len = g.measure(&label_w, &g.fonts.body);
        let under = wide_w - room < crate::gfx::tsr(LABEL_LEAST) && (label_len > wide_w - room || !hint.is_empty());
        // The label and hint run up to the control's room; a long one wraps and the row grows.
        let tw = if under { wide_w } else { wide_w - room };
        // The label's line, and the row, grow with the text size.
        let (row_h, line) = (crate::gfx::tsr(ROW_H), crate::gfx::tsr(19.0));
        let wraps = label_len > tw;
        let label_h = if wraps { g.measure_height(&label_w, &g.fonts.body_wrap, tw).ceil() } else { line };
        let hint_h = if hint.is_empty() { 0.0 } else { g.measure_height(&wide(hint), &g.fonts.caption_wrap, tw).ceil() };
        let block = label_h + hint_h;
        let h = match (under, hint.is_empty() && !wraps) {
            (true, _) => block + 13.0,
            (_, true) => row_h,
            _ => (row_h + if hint.is_empty() { 0.0 } else { 10.0 }).max(block + 19.0),
        };
        let lit = self.lit.get(self.cards.len()).copied().unwrap_or(0.0);
        let card = self.band(g, h + if under { UNDER_H } else { 0.0 }, lit);
        self.cards.push(card);
        let r = rect(self.x + self.inset, card.top, wide_w, h);
        if hint.is_empty() && !wraps && !under {
            g.text(&label_w, &g.fonts.body, rect(r.left, r.top, tw, h), row_ink(t), Align::Left);
            return r;
        }
        // The label and hint centred in the row, a DIP high: the room above the label's capitals then matches
        // the room under the hint's baseline (they sat 6 from the top and 13 from the bottom).
        let top = if under { r.top + 9.0 } else { r.top + ((h - block) / 2.0 - 1.0).round() };
        if wraps {
            g.text(&label_w, &g.fonts.body_wrap, rect(r.left, top, tw, label_h), row_ink(t), Align::Left);
        } else {
            g.text(&label_w, &g.fonts.body, rect(r.left, top, tw, line + 1.0), row_ink(t), Align::Left);
        }
        if !hint.is_empty() {
            g.text(&wide(hint), &g.fonts.caption_wrap, rect(r.left, top + label_h, tw, hint_h), rgb(t.label), Align::Left);
        }
        if under { rect(r.left, r.bottom, wide_w, UNDER_H) } else { r }
    }

    /// A line or two about the group whose heading is `head`: under its name, or over its rows in a narrow pane.
    pub(super) fn about(&mut self, g: &Gfx, head: Head, text: &str) {
        if self.searching() {
            return;
        }
        let w = head.r.right - head.r.left;
        let h = g.measure_height(&wide(text), &g.fonts.caption_wrap, w).ceil();
        let r = if head.beside {
            let r = rect(head.r.left, head.r.bottom - 6.0, w, h);
            self.floor = self.floor.max(r.bottom + 8.0);
            r
        } else {
            let r = rect(head.r.left, self.y, w, h);
            self.y = r.bottom + 4.0;
            r
        };
        g.text(&wide(text), &g.fonts.caption_wrap, r, rgb(theme::raised().label), Align::Left);
    }

    /// A row `h` tall that its page draws itself, lit under the pointer like the others.
    pub(super) fn card(&mut self, g: &Gfx, h: f32) -> D2D_RECT_F {
        let lit = self.lit.get(self.cards.len()).copied().unwrap_or(0.0);
        let card = self.band(g, h, lit);
        self.cards.push(card);
        card
    }

    /// A row whose label its page draws itself (it's still found by it).
    pub(super) fn bare_row(&mut self, g: &Gfx, label: &str) -> D2D_RECT_F {
        let h = crate::gfx::tsr(ROW_H);
        if !self.admit(g, label, "") {
            return self.limbo(h);
        }
        self.card(g, h)
    }

    /// The next group: a line across the pane, then the place for its name, beside its first row (over it in a narrow
    /// pane, with no line).
    fn group(&mut self, g: &Gfx) -> Head {
        // Room above it, but not at the top of the page.
        let first = self.y - self.top < 0.5;
        if self.names <= 0.0 {
            self.y += if first { 0.0 } else { GROUP_GAP };
            let r = rect(self.left, g.snap(self.y), self.full, crate::gfx::tsr(20.0));
            self.y += crate::gfx::tsr(24.0);
            return Head { r, beside: false };
        }
        if !first {
            self.y = self.y.max(self.floor) + GROUP_PAD;
        }
        self.y = g.snap(self.y);
        g.hline(self.left, self.y, self.full, rgb(theme::raised().divider));
        self.y = g.snap(self.y + GROUP_PAD);
        (self.x, self.w) = (self.left + self.names, self.full - self.names);
        Head { r: rect(self.left, self.y, self.names - 16.0, g.snap(crate::gfx::tsr(ROW_H))), beside: true }
    }

    /// A group's name. Returns where it is (for a link by it).
    pub(super) fn heading(&mut self, g: &Gfx, text: &str) -> Head {
        // A search's results are headed by their sections' names instead (`admit`).
        if let Some(f) = &mut self.find {
            f.names.1 = text.to_lowercase();
            return Head { r: self.limbo(20.0), beside: false };
        }
        let head = self.group(g);
        group_name(g, text, head);
        head
    }

    /// Wrapped small text in the label colour, under the rows.
    pub(super) fn note(&mut self, g: &Gfx, text: &str) {
        if self.searching() {
            return;
        }
        let h = g.measure_height(&wide(text), &g.fonts.caption_wrap, self.w).ceil();
        g.text(&wide(text), &g.fonts.caption_wrap, rect(self.x, self.y + 10.0, self.w, h), rgb(theme::raised().label), Align::Left);
        self.y += h + 14.0;
    }
}

/// Where a group's name is: beside its first row, or on a line over its rows.
#[derive(Clone, Copy)]
pub(super) struct Head {
    r: D2D_RECT_F,
    beside: bool,
}

/// The room between two groups in a narrow pane, and over and under the line between them otherwise.
const GROUP_GAP: f32 = 20.0;
const GROUP_PAD: f32 = 11.0;
/// The column of the groups' names, and the least room for one (else each is over its rows).
const NAMES_W: f32 = 190.0;
const NAMES_LEAST: f32 = 600.0;
/// A link by a group's name.
const LINK_H: f32 = 24.0;
/// The least a row's label gets beside its control (else the control is under it, in a strip this tall).
const LABEL_LEAST: f32 = 110.0;
const UNDER_H: f32 = 40.0;
/// How far a row's wash reaches past its text on either side.
const WASH: f32 = 10.0;

/// A group's name at `head`.
fn group_name(g: &Gfx, text: &str, head: Head) {
    let t = theme::raised();
    g.text(&wide(text), &g.fonts.overline, head.r, rgb(if head.beside { t.text } else { t.label }), Align::Left);
}

/// A row's label: a little softer than its group's name and its value.
pub(super) fn row_ink(t: &theme::Theme) -> D2D1_COLOR_F {
    theme::mix(t.label, t.text, 0.6)
}

/// A fold's run (Default apps' kinds), in seconds.
const FOLD: f32 = 0.26;

/// Rows part of the way unfolded (`Rows::fold_start`): their top, how much shows, and the cards laid out before them.
pub(super) struct Fold {
    top: f32,
    shown: f32,
    cards_at: usize,
}

impl Rows {
    /// The next `n` bare rows are `v` of the way unfolded: only that much of them shows. No further than `view`'s bottom,
    /// so a long run of rows moves at the pace of a short one.
    pub(super) fn fold_start(&mut self, g: &Gfx, n: usize, v: f32, view: D2D_RECT_F) -> Fold {
        let row = g.snap(crate::gfx::tsr(ROW_H));
        let top = g.snap(self.y);
        let shown = g.snap((row * n as f32).min((view.bottom - top).max(row)) * v);
        g.push_clip(rect(self.x - WASH, top, self.w + WASH * 2.0, shown));
        Fold { top, shown, cards_at: self.cards.len() }
    }

    /// Those rows are drawn: what they hold fades into the card, and the next row starts where they're cut.
    /// Returns what shows of them.
    pub(super) fn fold_end(&mut self, g: &Gfx, f: Fold, v: f32) -> D2D_RECT_F {
        let r = rect(self.x, f.top, self.w, f.shown);
        g.fill(rect(r.left - WASH, r.top, self.w + WASH * 2.0, f.shown), gfx::rgba(theme::raised().popup, 1.0 - v));
        g.pop_clip();
        for c in &mut self.cards[f.cards_at..] {
            c.top = c.top.min(r.bottom);
            c.bottom = c.bottom.min(r.bottom);
        }
        self.y = r.bottom;
        r
    }
}

impl App {
    /// Rows down a settings pane from (`x`, `y`), `w` wide, their cards lit by the pointer as they were last drawn
    /// (anywhere over a card, its controls too; not outside `view`, nor while a menu, the theme list, the colour picker or a
    /// dialog is over them).
    pub(super) fn settings_rows(&mut self, x: f32, w: f32, y: f32, view: D2D_RECT_F, open: bool) -> Rows {
        let (mx, my) = self.mouse;
        let inside = |r: &D2D_RECT_F| mx >= r.left && mx < r.right && my >= r.top && my < r.bottom;
        let cards = self.page.as_ref().map(|p| p.cards.clone()).unwrap_or_default();
        let covered = self.menu.is_some() || self.dialog.is_some() || self.theme_list_live() || self.picker_live();
        let over = if open && !covered && inside(&view) { cards.iter().position(inside) } else { None };
        let lit = (0..cards.len().min(1024)).map(|i| self.fades.hover(Hit::SettingCard(i as u16), over == Some(i))).collect();
        let k = crate::gfx::ts().max(1.0);
        let names = if w >= NAMES_LEAST * k { (NAMES_W * k).round() } else { 0.0 };
        Rows { x, w, y, left: x, full: w, names, floor: f32::MIN, cards: Vec::new(), lit, inset: 0.0, top: y, section: Section::General, find: None }
    }

    /// After the rows drew: their cards kept for the next frame, and each a hit under the rows' own (added since
    /// `hits_at`), so moving onto or off one redraws.
    pub(super) fn keep_cards(&mut self, rows: &mut Rows, hits_at: usize, view: D2D_RECT_F, open: bool) {
        rows.y = rows.y.max(rows.floor);
        if open {
            for (i, c) in rows.cards.iter().enumerate().take(1024).rev() {
                self.hits.insert(hits_at, Hit::SettingCard(i as u16), *c);
            }
        }
        if let Some(p) = &mut self.page {
            p.cards = std::mem::take(&mut rows.cards);
        }
        self.keep_stops(hits_at, view);
    }
}

/// A `w`-wide slice from `r`'s right edge, `h` tall, centred vertically.
pub(super) fn right_part(r: D2D_RECT_F, w: f32, h: f32) -> D2D_RECT_F {
    rect(r.right - w, r.top + (r.bottom - r.top - h) / 2.0, w, h)
}

impl App {
    pub(super) fn theme(&self) -> &'static theme::Theme {
        theme::t()
    }

    /// The Settings card is up and taking input (not on its way out).
    /// The Settings section showing, by place in its sidebar.
    pub(super) fn page_section_shown(&self) -> Option<usize> {
        self.page.as_ref().map(|p| Section::ALL.iter().position(|s| *s == p.section).unwrap_or(0))
    }

    pub(super) fn page_open(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.open)
    }

    pub(super) fn open_page(&mut self) {
        // An update waiting is what the toolbar's dot points at: open on it.
        let section = if matches!(self.update, UpdateStatus::Available) { Section::About } else { Section::General };
        self.open_page_at(section);
    }

    pub(super) fn open_page_at(&mut self, section: Section) {
        self.stop_slideshow();
        // The Updates section asks again unless an answer that needs action is in.
        if matches!(self.update, UpdateStatus::Unknown | UpdateStatus::UpToDate) {
            self.check_updates();
        }
        self.close_menu();
        self.hide_tooltip();
        self.pressed = None;
        folders::look_again();
        let swap = self.page.as_ref().is_some_and(|p| p.mode != Mode::Settings) && self.page_settled();
        if swap {
            self.begin_switch_fade();
        }
        match &mut self.page {
            // Reopened on its way out: it comes back from where it is.
            Some(p) => {
                p.open = true;
                p.shown.set([1.0], Instant::now());
                if p.mode != Mode::Settings {
                    p.switch_card = swap;
                    p.mode = Mode::Settings;
                    p.section = section;
                    p.switched = Instant::now();
                    p.target = 0.0;
                    p.pos = 0.0;
                }
            }
            None => self.page = Some(Page::new(section)),
        }
        self.invalidate();
    }

    /// A drop-down's choices: the styles card's from its draft.
    fn choices_for(&self, which: Setting) -> (Vec<String>, usize) {
        match which {
            Setting::SubFont | Setting::SubWeight | Setting::SubBackdrop => self.style_choices(which),
            _ => choices(&self.settings, which),
        }
    }

    /// Escape, the close button, a press outside: the styles card asks about unsaved changes first.
    pub(super) fn close_page(&mut self) {
        if self.page.as_ref().is_some_and(|p| p.open && p.mode == Mode::Styles) {
            self.preset_close(super::presets::PresetList::SubStyles);
        } else {
            self.close_page_now();
        }
    }

    /// Away at once (a draft is dropped).
    pub(super) fn close_page_now(&mut self) {
        if let Some(p) = &mut self.page {
            p.draft = None;
            if p.open {
                p.open = false;
                p.recording = None;
                p.key_note = None;
                p.thumb_drag = None;
                p.shown.set([0.0], Instant::now());
                self.close_theme_list();
                self.close_menu();
                self.hide_tooltip();
                self.invalidate();
            }
        }
    }

    pub(super) fn page_section(&mut self, i: usize) {
        let Some(sec) = Section::ALL.get(i).copied() else { return };
        self.show_section(sec);
    }

    /// `sec`'s rows (`rows` laid out by its page).
    fn section_rows(&mut self, g: &Gfx, rows: &mut Rows, sec: Section, shown: D2D_RECT_F, open: bool) {
        match sec {
            Section::General => self.page_general(g, rows, open),
            Section::Explorer => self.page_explorer(g, rows, open),
            Section::Index => self.page_index(g, rows, open),
            Section::Viewer => self.page_viewer(g, rows, open),
            Section::Video => self.page_video(g, rows, open),
            Section::Appearance => self.page_appearance(g, rows, open),
            Section::Keybinds => self.page_keybinds(g, rows, shown, open),
            Section::FileTypes => self.page_filetypes(g, rows, shown, open),
            Section::About => self.page_about(g, rows, shown, open),
        }
    }

    /// A search's section names over their matches, each with a button that opens the section (and ends the search).
    fn find_heads(&mut self, g: &Gfx, rows: &Rows, open: bool) {
        let Some(f) = &rows.find else { return };
        for &(sec, r) in &f.heads {
            group_name(g, sec.label(), r);
            let i = Section::ALL.iter().position(|s| *s == sec).unwrap_or(0);
            self.heading_link(g, r, &format!("Open {}", sec.label()), Hit::FindOpen(i as u8), open);
        }
    }

    /// The search box has the keys (Settings is up, nothing over it).
    pub(super) fn find_focused(&self) -> bool {
        self.dialog.is_none() && self.page.as_ref().is_some_and(|p| p.open && p.mode == Mode::Settings && p.find_focus)
    }

    /// Gives the sidebar's search box the keys, or takes them away from either box (a press anywhere else on the card).
    pub(super) fn set_find_focus(&mut self, on: bool) {
        self.focus_find(on, false);
    }

    /// Gives Keybinds' (or File types') search box the keys.
    pub(super) fn set_key_find_focus(&mut self) {
        self.focus_find(true, true);
    }

    /// Gives the keys to the box a file type is added in.
    pub(super) fn set_add_focus(&mut self) {
        self.focus_find(true, false);
        if let Some(p) = &mut self.page {
            p.on_add = true;
        }
    }

    fn focus_find(&mut self, on: bool, keys: bool) {
        let Some(p) = &mut self.page else { return };
        let keys = on && keys;
        if p.find_focus != on || p.on_keys != keys || p.on_add {
            p.find_focus = on;
            p.on_keys = keys;
            p.on_add = false;
            self.invalidate();
        }
        if on {
            self.restart_caret();
        }
    }

    /// The box Find and typing go to: Keybinds' own on its section (unless the sidebar's has the keys), else the sidebar's.
    fn find_goes_to_keys(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.keys_filtering() && !(p.find_focus && !p.on_keys))
    }

    /// Find (Ctrl+F) on Settings: the box it goes to takes the keys.
    pub(super) fn find_command(&mut self) {
        if self.find_goes_to_keys() {
            self.set_key_find_focus();
        } else {
            self.set_find_focus(true);
        }
    }

    /// A typed character while Settings is up: it goes into the search box, which takes the keys if it hadn't them
    /// (typing anywhere on Settings searches). False when Settings isn't up to take it.
    pub(super) fn find_char(&mut self, unit: u16) -> bool {
        if !self.page.as_ref().is_some_and(|p| p.open && p.mode == Mode::Settings) || self.dialog.is_some() || self.menu.is_some() {
            return false;
        }
        // Enter, Escape, Backspace and the other control characters are the keys' (`find_key`).
        if unit < 32 || unit == 127 {
            return true;
        }
        if !self.page.as_ref().is_some_and(|p| p.find_focus && p.on_add) {
            self.find_command();
        }
        if let Some(p) = &mut self.page {
            p.find_field().edit.type_unit(unit);
        }
        self.find_changed();
        self.restart_caret();
        true
    }

    /// A key while the search box has the keys: Escape clears it, and when it's empty lets it go (the next Escape
    /// closes Settings); the rest edit the text. True when it used the key.
    pub(super) fn find_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        if self.page.as_ref().is_some_and(|p| p.on_add) && vk == VK_RETURN {
            self.filetypes_add(false);
            return true;
        }
        if vk == VK_ESCAPE {
            if self.page.as_mut().is_some_and(|p| p.on_add && !p.add_type.edit.text().is_empty()) {
                if let Some(p) = &mut self.page {
                    p.add_type.edit.clear();
                }
                self.find_changed();
            } else if self.page.as_mut().is_some_and(|p| !p.find_field().edit.text().is_empty()) {
                let keys = self.page.as_ref().is_some_and(|p| p.on_keys);
                if keys { self.key_find_clear() } else { self.find_clear() }
            } else {
                self.set_find_focus(false);
            }
            return true;
        }
        if matches!(vk, VK_RETURN | VK_TAB) {
            return true;
        }
        self.field_key(vk, shift, ctrl)
    }

    /// The search's words changed: its results start from the top.
    pub(super) fn find_changed(&mut self) {
        if let Some(p) = self.page.as_mut().filter(|p| p.on_add) {
            // The add box isn't a search: the page stays where it is.
            p.add_note = None;
            return self.invalidate();
        }
        if let Some(p) = &mut self.page {
            p.target = 0.0;
            p.pos = 0.0;
            p.vel = 0.0;
        }
        self.close_menu();
        self.invalidate();
    }

    /// The search box's clear button: back to the section that was showing, the box keeping the keys.
    pub(super) fn find_clear(&mut self) {
        if let Some(p) = &mut self.page {
            p.find.edit.clear();
        }
        self.set_find_focus(true);
        self.find_changed();
    }

    /// Keybinds' search box's clear button: every command again, the box keeping the keys.
    pub(super) fn key_find_clear(&mut self) {
        if let Some(p) = &mut self.page {
            p.key_find.edit.clear();
        }
        self.set_key_find_focus();
        self.find_changed();
    }

    /// A result's "Open" button: its section, the search over.
    pub(super) fn find_open(&mut self, i: usize) {
        if let Some(&sec) = Section::ALL.get(i) {
            self.show_section(sec);
        }
    }

    /// Settings switches to `sec` (at once, ending any search).
    pub(super) fn show_section(&mut self, sec: Section) {
        // Picking a section ends a search (its results showed every section's).
        let searched = self.page.as_ref().is_some_and(|p| p.searching());
        if let Some(p) = &mut self.page {
            p.find.edit.clear();
            p.key_find.edit.clear();
            p.find_focus = false;
            p.on_keys = false;
            p.on_add = false;
            p.add_type.edit.clear();
            p.add_note = None;
            p.recording = None;
            p.key_note = None;
        }
        // One section gives way to another at once, with no fade (they faded out and in); coming
        // back from the Subtitle styles card still fades in.
        if let Some(p) = &mut self.page {
            let swapped = p.mode != Mode::Settings;
            p.mode = Mode::Settings;
            if p.section != sec || searched {
                p.section = sec;
                p.switched = if swapped { Instant::now() } else { Instant::now() - std::time::Duration::from_secs(1) };
                p.target = 0.0;
                p.pos = 0.0;
                p.vel = 0.0;
                self.close_menu();
                self.invalidate();
            }
        }
    }

    /// The Settings card is all the way in (and taking input).
    pub(super) fn page_settled(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.open && !p.shown.moving(Instant::now()) && p.shown.value(Instant::now())[0] >= 0.999)
    }

    pub(super) fn scroll_page(&mut self, delta: f32) {
        self.close_theme_list();
        let x = self.mouse.0;
        if let Some(p) = &mut self.page {
            // Over the section list, when it scrolls: that.
            if p.mode == Mode::Settings && p.nav_max > 0.0 && x < p.nav_right {
                let to = (p.nav.target()[0] - delta / 120.0 * WHEEL_STEP).clamp(0.0, p.nav_max);
                p.nav.set([to], Instant::now());
                return self.invalidate();
            }
            p.target = (p.target - delta / 120.0 * WHEEL_STEP).clamp(0.0, p.max_scroll());
            self.invalidate();
        }
    }

    /// A press on the scrollbar: the thumb follows the pointer from here.
    pub(super) fn page_thumb_press(&mut self, y: f32) {
        let Some(view) = self.hits.rect_of(Hit::PageThumb) else { return };
        if let Some(p) = &mut self.page {
            let max = p.max_scroll();
            let thumb_h = (p.view_h * p.view_h / p.content_h.max(1.0)).max(28.0);
            let travel = (view.bottom - view.top - thumb_h).max(1.0);
            p.thumb_drag = Some(y - p.target / max.max(1.0) * travel);
        }
    }

    pub(super) fn page_thumb_drag(&mut self, y: f32) {
        let Some(view) = self.hits.rect_of(Hit::PageThumb) else { return };
        if let Some(p) = &mut self.page {
            let Some(from) = p.thumb_drag else { return };
            let thumb_h = (p.view_h * p.view_h / p.content_h.max(1.0)).max(28.0);
            let travel = view.bottom - view.top - thumb_h;
            if travel > 0.0 {
                p.target = ((y - from) / travel).clamp(0.0, 1.0) * p.max_scroll();
                p.pos = p.target;
                p.vel = 0.0;
            }
            self.invalidate();
        }
    }

    pub(super) fn page_thumb_release(&mut self) {
        if let Some(p) = &mut self.page {
            p.thumb_drag = None;
        }
    }

    /// A drop-down was clicked: its choices, hanging below it.
    pub(super) fn open_combo(&mut self, which: Setting) {
        let Some(r) = self.hits.rect_of(Hit::Combo(which)) else { return };
        let Some(g) = &self.gfx else { return };
        let (items, sel) = self.choices_for(which);
        let entries = items.iter().enumerate().map(|(i, l)| menus::check(menus::Action::Choose(i), l.as_str(), i == sel)).collect();
        self.menu = Some((menus::MenuKind::Combo(which), ui::Menu::below(g, entries, r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    /// A drop-down choice was picked: applied at once and saved.
    pub(super) fn choose(&mut self, which: Setting, i: usize) {
        if matches!(which, Setting::SubFont | Setting::SubWeight | Setting::SubBackdrop) {
            self.style_choose(which, i);
            return;
        }
        let s = &mut self.settings;
        if which == Setting::StartAt {
            self.choose_start(i);
            return;
        }
        match which {
            Setting::Wheel => s.wheel_navigates = i == 1,
            Setting::Zoom => s.zoom_center = i == 1,
            Setting::Cache => {
                s.cache_mb = CACHE_CHOICES[i.min(CACHE_CHOICES.len() - 1)];
                self.viewer.set_budget((s.cache_mb as usize) << 20);
            }
            Setting::VideoLoop => s.video_loop_secs = settings::LOOP_CHOICES[i.min(settings::LOOP_CHOICES.len() - 1)],
            Setting::Backdrop => {
                s.backdrop = settings::Backdrop::ALL[i.min(settings::Backdrop::ALL.len() - 1)];
                settings::save(&self.settings);
                self.apply_mica();
                return;
            }
            Setting::TaskbarColour => s.taskbar_icon = settings::TaskbarIcon::ALL[i.min(settings::TaskbarIcon::ALL.len() - 1)],
            Setting::DblPhoto => s.dblclick_photo_fullscreen = i == 1,
            Setting::DblVideo => s.dblclick_video_zoom = i == 1,
            Setting::SubDefault => s.subtitle_style_default = i.min(s.subtitle_styles.len() - 1),
            _ => {}
        }
        settings::save(&self.settings);
        self.invalidate();
    }

    pub(super) fn toggle_setting(&mut self, which: Setting) {
        if matches!(which, Setting::SubItalic | Setting::SubFileColours) {
            self.style_toggle(which);
            return;
        }
        let s = &mut self.settings;
        match which {
            Setting::Backdrop => {
                s.backdrop = if s.backdrop == settings::Backdrop::Off { settings::Backdrop::Acrylic } else { settings::Backdrop::Off };
                settings::save(&self.settings);
                self.apply_mica();
                self.invalidate();
                return;
            }
            Setting::Recents => {
                s.recents_enabled = !s.recents_enabled;
                if !s.recents_enabled {
                    s.recents.clear(); // off means off: nothing lingers in the file either
                }
                self.home.stale();
            }
            Setting::TaskbarIcon => s.taskbar_folder_icon = !s.taskbar_folder_icon,
            Setting::Window => {
                s.remember_window = !s.remember_window;
                if !s.remember_window {
                    s.window = None; // the next launch opens the default window
                }
            }
            Setting::RestoreTabs => s.restore_tabs = !s.restore_tabs,
            Setting::ConfirmRecycle => s.confirm_recycle = !s.confirm_recycle,
            Setting::Checkerboard => s.checkerboard = !s.checkerboard,
            Setting::CheckerboardVideo => s.checkerboard_video = !s.checkerboard_video,
            Setting::ThemeFollow => {
                s.match_windows(!s.themes_follow());
                settings::save(&self.settings);
                self.apply_theme();
                return;
            }
            Setting::CleanClick => s.click_hides_ui = !s.click_hides_ui,
            Setting::CleanInspector => s.click_hides_inspector = !s.click_hides_inspector,
            Setting::ViewerPathTitle => s.viewer_path_title = !s.viewer_path_title,
            Setting::ViewerOneWindow => s.viewer_one_window = !s.viewer_one_window,
            Setting::ArchiveWindow => s.archive_own_window = !s.archive_own_window,
            Setting::CleanCaptions => s.clean_hides_captions = !s.clean_hides_captions,
            Setting::Passthrough => {
                self.toggle_passthrough();
                return;
            }
            Setting::OpenFolders => {
                self.toggle_open_folders();
                return;
            }
            Setting::SearchIndex => {
                if s.search_index {
                    self.ask_index_off();
                } else {
                    self.set_search_index(true);
                }
                return;
            }
            Setting::FolderSizes => {
                self.toggle_folder_sizes();
                return;
            }
            Setting::IndexSsd => s.index_kinds.ssd = !s.index_kinds.ssd,
            Setting::IndexHdd => s.index_kinds.hdd = !s.index_kinds.hdd,
            Setting::IndexNetwork => s.index_kinds.network = !s.index_kinds.network,
            Setting::Stripes => s.explorer_stripes = !s.explorer_stripes,
            Setting::SidebarStripes => s.sidebar_stripes = !s.sidebar_stripes,
            Setting::ShellItems => s.shell_menu_items = !s.shell_menu_items,
            Setting::Spring => s.spring_folders = !s.spring_folders,
            Setting::EnterSearch => s.enter_searches = !s.enter_searches,
            Setting::SpacePreview => s.space_previews = !s.space_previews,
            Setting::VideoMuted => s.video_start_muted = !s.video_start_muted,
            Setting::VideoResume => s.video_resume = !s.video_resume,
            Setting::AudioGraph => s.audio_graph = !s.audio_graph,
            Setting::TitleWordmark => s.title_wordmark = !s.title_wordmark,
            Setting::TitleBar => {
                s.title_bar = !s.title_bar;
                self.layout_changed();
            }
            _ => {}
        }
        settings::save(&self.settings);
        self.invalidate();
    }

    /// A theme chip was clicked: `code` is its side (`CHIPS_*`) and its place in `ThemeId::PICKER`.
    pub(super) fn pick_theme(&mut self, code: usize) {
        let (side, i) = (code as u8 & 0xF0, code & 0x0F);
        let Some(id) = ThemeId::PICKER.get(i).copied() else { return };
        let s = &mut self.settings;
        let vt = &mut s.viewer_theme;
        match side {
            CHIPS_DARK => s.theme_dark = id,
            CHIPS_LIGHT => s.theme_light = id,
            CHIPS_ANY => s.theme = id,
            x if x == CHIPS_VIEWER | CHIPS_DARK => vt.dark = id,
            x if x == CHIPS_VIEWER | CHIPS_LIGHT => vt.light = id,
            _ => vt.theme = id,
        }
        s.follow_windows();
        settings::save(&self.settings);
        self.apply_theme();
    }

    /// The backdrop as the settings and the window ask: off in fullscreen (the swap chain goes back to opaque there,
    /// so a video keeps Windows' fastest way to the screen) and while Windows' Transparency effects are off.
    pub(super) fn apply_mica(&mut self) {
        let want = if self.fullscreen.is_none() && transparency_on() { self.settings.backdrop } else { settings::Backdrop::Off };
        let on = set_backdrop(self.hwnd, want);
        crate::trace::early(|| format!("launch: apply_mica want={want:?} on={on}"));
        let Some(g) = &mut self.gfx else { return };
        match g.set_glass(on) {
            Ok(true) => {
                self.render();
                if let Some(g) = &mut self.gfx {
                    let _ = g.commit_swap();
                }
            }
            Ok(false) => self.invalidate(),
            Err(e) => crate::trace::mark(format!("Mica switch failed: {e}")),
        }
    }

    /// A page is about to switch (another section, another preset): the frame as it is now is kept, for the new
    /// page to lay over its column fading out (`switch_fade_column`, `step_switch_fade`). Called before the switch.
    pub(super) fn begin_switch_fade(&mut self) {
        if crate::motion::enabled() && self.ready && self.gfx.is_some() && self.theme_fade.is_none() {
            if let Some(g) = &self.gfx {
                g.snapshot_next();
            }
            self.render();
            self.switch_fade = Some(Instant::now());
        }
    }

    /// The switching page's column drew in `r`: the kept frame fades out there only.
    pub(super) fn switch_fade_column(&self, g: &Gfx, r: D2D_RECT_F) {
        if self.switch_fade.is_some() {
            g.set_crossfade_clip(Some(r));
        }
    }

    /// End of a frame: the kept frame's share of the column. It goes at once when no column drew (the page
    /// closed), never over the whole window. True while it fades.
    pub(super) fn step_switch_fade(&mut self, g: &Gfx) -> bool {
        let Some(at) = self.switch_fade else { return false };
        let k = crate::motion::switch_out(at);
        if k <= 0.0 || !g.crossfade_clipped() {
            g.set_crossfade_clip(None);
            g.set_crossfade(0.0);
            self.switch_fade = None;
            return false;
        }
        g.set_crossfade(k);
        true
    }

    /// The theme this window draws in: a Looker View window's own while viewer windows have one, else the main one.
    pub(super) fn window_theme(&self) -> ThemeId {
        self.settings.window_theme(self.view_only)
    }

    /// Puts the settings' theme in use, the window frame included.
    pub(super) fn apply_theme(&mut self) {
        self.set_accent_globals();
        let shown = self.window_theme();
        self.viewer.pool.set_theme(shown);
        let changed = self.theme_now != shown;
        // The old theme fades into the new: one more frame in the old one, kept, then laid over the
        // new frames fading out (`render`, `Gfx::set_crossfade`).
        if changed && crate::motion::enabled() && self.ready && self.gfx.is_some() {
            if let Some(g) = &self.gfx {
                g.snapshot_next();
            }
            self.switch_fade = None;
            self.render();
            self.theme_fade = Some(Instant::now());
        }
        self.theme_now = shown;
        theme::set(shown);
        if changed {
            self.viewer.theme_changed();
        }
        apply_frame_colours(self.hwnd);
        self.invalidate();
    }

    pub(super) fn page_link(&mut self, i: u8) {
        match i {
            link::TYPES_RESET => self.confirm_types_reset(),
            link::STORE => {
                if !shell_open(STORE) {
                    shell_open("https://apps.microsoft.com/detail/9NV130N4C2GZ");
                }
            }
            link::UPDATE_NOW => {
                if crate::store::appinstaller_uri().is_some() {
                    self.update = UpdateStatus::Installing;
                    crate::store::install_update(self.hwnd, self.restart_args());
                    self.invalidate();
                } else {
                    shell_open(crate::store::STORE_UPDATES);
                }
            }
            link::CHECK => self.check_updates(),
            link::SUB_STYLES => self.open_sub_styles(),
            link::DVDCSS_ADD => self.choose_dvdcss(None),
            link::DVDCSS_REMOVE => {
                crate::dvdcss::remove();
                self.show_toast("Removed libdvdcss", false);
                self.invalidate();
            }
            link::LOGS => {
                shell_open(&std::env::temp_dir().to_string_lossy());
            }
            link::CLEAR_HISTORY => self.ask_clear_history(),
            link::WELCOME_NEXT => {
                // Not seen: the next launch shows all of it, the folders switch as it is now.
                self.settings.welcome_seen = welcome::AGAIN;
                settings::save(&self.settings);
                self.invalidate();
            }
            link::WELCOME_RESTART => self.restart_looker(),
            link::SUPPORT => {
                shell_open(ISSUES);
            }
            link::VEIL => {
                shell_open("https://veil.page");
            }
            link::LICENCES => {
                // Beside Looker.exe; the exe's own folder if a dev build has no codecs.
                if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
                    let lic = dir.join("codecs").join("licenses");
                    shell_open(&if lic.is_dir() { lic } else { dir }.to_string_lossy());
                }
            }
            link::DEFAULT_APP => {
                let uri = crate::store::default_apps_uri();
                if !shell_open(&uri) {
                    shell_open("ms-settings:defaultapps");
                }
            }
            link::KEYS_RESET => self.confirm_keys_reset(),
            _ => self.confirm_reset(),
        }
    }

    pub(super) fn check_updates(&mut self) {
        if matches!(self.update, UpdateStatus::Checking | UpdateStatus::Installing) {
            return;
        }
        self.update = UpdateStatus::Checking;
        crate::store::check_updates(self.hwnd);
        self.invalidate();
    }

    /// Reset Looker: every setting back to its default, the caches emptied, the saved window forgotten.
    fn confirm_reset(&mut self) {
        let body = "Every setting goes back to its default. Your bookmarks, saved views, keybinds, subtitle styles, rename presets and the folders you added to the sidebar are removed, and so are the recent list and the decode cache. The saved window size and position are forgotten.";
        let buttons = vec![ui::DialogButton::serious("Reset", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::Reset, ui::Dialog::new("Reset Looker?".into(), body.into(), buttons, 1, false));
    }

    pub(super) fn reset_app(&mut self) {
        let old = std::mem::take(&mut self.settings);
        self.settings.welcome_seen = welcome::AGAIN;
        // An explorer window is its explorer (a new Looker shows it from the first run on).
        self.settings.explorer_visible = !self.view_only;
        settings::reset(&self.settings);
        if let Some(dir) = settings::data_dir() {
            let _ = std::fs::remove_file(dir.join("wallpaper.png"));
        }
        self.viewer.set_budget((self.settings.cache_mb as usize) << 20);
        self.viewer.clear_cache();
        self.viewer.set_sort(self.settings.sort);
        let v = self.settings.default_view();
        self.adopt_view(v);
        self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
        crate::explorer::set_show_hidden(self.settings.explorer_hidden);
        crate::index::set_enabled(self.settings.search_index);
        crate::index::ensure_started();
        self.settings_changed(&old);
        self.apply_theme();
        self.scale_changed();
        self.show_toast("Looker reset to defaults", false);
    }

    // --- Drawing ------------------------------------------------------------------------------------

    /// Draws the card (and the dim behind it) over everything drawn so far. True while something on it moves.
    pub(super) fn draw_page(&mut self, g: &mut Gfx) -> bool {
        let Some(p) = &mut self.page else { return false };
        let now = Instant::now();
        let shown = p.shown.value(now)[0];
        let mut moving = p.shown.moving(now);
        if !p.open && !moving {
            self.page = None;
            return false;
        }
        moving |= p.step_scroll();
        moving |= p.on_index() && p.index_bar.moving(now);
        moving |= p.kind_folds.iter().any(|e| e.moving(now)) || p.note_folds.values().any(|f| f.open.moving(now));
        let (open, card_ts) = (p.open, p.card_ts);
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        g.lay_backdrop();
        self.draw_page_dim(g);
        let body = rect(0.0, TITLE_H, w, h - TITLE_H);
        // Wider and taller with bigger text, so as much fits on it (it grew by default, 2026-12-23).
        let ts = card_ts.max(1.0);
        let cw = ((body.right - body.left) * CARD_SHARE_W).clamp(CARD_W * ts, CARD_MAX_W * ts).min(body.right - body.left - 32.0).max(480.0);
        let ch = ((body.bottom - body.top) * CARD_SHARE_H).clamp(CARD_H * ts, CARD_MAX_H * ts).min(body.bottom - body.top - 64.0).max(240.0);
        let card = rect(g.snap((w - cw) / 2.0), g.snap(body.top + ((body.bottom - body.top - ch) / 2.0).max(8.0)), cw, ch);
        if open {
            // Modal: the whole window is the card's, and a press outside it puts it away.
            self.hits.add(Hit::PageSurface, window);
            self.hits.add(Hit::PageCard, card);
        }
        if let Some(p) = &mut self.page {
            p.hits_from = self.hits.len();
            p.stops.clear();
        }
        let t = theme::raised();
        g.push_fade(shown, 0.96 + 0.04 * shown, (card.left + card.right) / 2.0, (card.top + card.bottom) / 2.0);
        // The dialogs' and command palette's grey (it was the page's cards', darker than every other popup).
        ui::modal_card(g, card, t.popup, t.divider);
        // (The styles' sidebar keeps its width: its names are as long as they were typed.)
        let side = rect(card.left, card.top, if cw < NARROW_CARD && !self.styles_shown() { SIDEBAR_NARROW } else { SIDEBAR_W }, ch);
        // The sidebar a shade apart from the pane, with no line between them.
        g.push_clip(D2D_RECT_F { right: g.snap(side.right), ..side });
        let (px, wash) = (g.px(), if t.dark { gfx::rgba(0x000000, 0.16) } else { gfx::rgba(0xFFFFFF, 0.45) });
        g.fill_round(rect(card.left + px, card.top + px, cw - px * 2.0, ch - px * 2.0), ui::MODAL_R - px, wash);
        g.pop_clip();
        let pane = D2D_RECT_F { left: side.right + 1.0, ..card };
        // The Subtitle styles share the card (a floating panel again, as before 3.1.76.0's
        // full-window page), its styles down the left.
        if self.styles_shown() {
            moving |= self.draw_preset_sidebar(g, super::presets::PresetList::SubStyles, side, open);
            moving |= self.draw_styles_content(g, pane, open);
        } else {
            moving |= self.draw_page_sidebar(g, side, open);
            moving |= self.draw_page_content(g, pane, open);
        }
        if let Some(p) = &mut self.page
            && p.switch_card
        {
            if self.switch_fade.is_some() {
                g.set_crossfade_clip(Some(card));
            } else {
                p.switch_card = false;
            }
        }
        self.draw_page_ring(g);
        moving |= self.draw_theme_list(g, card, open);
        moving |= self.draw_accent_picker(g, card);
        g.pop_fade();
        moving
    }

    /// The title, the search box and the sections. True while the sections scroll (a window too low for them all).
    fn draw_page_sidebar(&mut self, g: &Gfx, side: D2D_RECT_F, open: bool) -> bool {
        let t = theme::raised();
        let side_w = side.right - side.left;
        g.text(&wide("Settings"), &g.fonts.section_title, rect(side.left + 22.0, side.top + HEAD_TOP, side_w - 34.0, HEAD_H), rgb(t.text), Align::Left);
        // The search box under the title (the settings redesign, stage 3): a well with the magnifier
        // in it, the accent ring while it has the keys, a clear button once it has words.
        {
            let bx = rect(side.left + 12.0, side.top + 62.0, side_w - 24.0, 32.0);
            let focused = self.find_focused() && self.page.as_ref().is_some_and(|p| !p.on_keys && !p.on_add);
            if open {
                self.hits.add(Hit::FindBox, bx);
            }
            let hov = self.state(Hit::FindBox, open).hover;
            if let Some(p) = &mut self.page {
                p.find.draw_box(g, bx, ui::CONTROL_R, t, focused, hov);
            }
            g.text(&[0xE721], &g.fonts.body_icons, rect(bx.left + 4.0, bx.top, 24.0, 32.0), rgb(t.icon), Align::Center);
            let empty = self.page.as_ref().is_none_or(|p| p.find.edit.units().is_empty());
            // 28 tall, as the explorer's filter text, so the caret is its height (16), not the box's.
            let tr = rect(bx.left + 24.0, bx.top + 2.0, bx.right - bx.left - if empty { 28.0 } else { 52.0 }, 28.0);
            if !empty {
                let c = rect(bx.right - 28.0, bx.top + 4.0, 24.0, 24.0);
                if open {
                    self.hits.add(Hit::FindClear, c);
                }
                let st = self.state(Hit::FindClear, open);
                let fg = ui::button_frame(g, c, ui::Kind::Subtle, &st);
                g.text(&[0xE894], &g.fonts.small_icons, c, fg, Align::Center);
            }
            if let Some(p) = &mut self.page {
                p.find_rect = tr;
                let caret = p.find.draw_text(g, tr, t, focused, None);
                if focused {
                    self.caret_rect = caret;
                }
            }
            if empty {
                // A little right of the caret, as the command palette's hint.
                let ph = rect(tr.left + ui::FIELD_PAD + 2.0, bx.top, tr.right - tr.left - ui::FIELD_PAD - 2.0, 32.0);
                ui::label(g, "Search settings", &g.fonts.body, ph, theme::mix(t.placeholder, t.field, 0.35), Align::Left);
            }
        }
        // No section is lit while a search shows results from all of them.
        let current = self.page.as_ref().filter(|p| !p.searching()).map(|p| p.section);
        let view = D2D_RECT_F { top: side.top + NAV_TOP, bottom: side.bottom - 10.0, ..side };
        let view_h = view.bottom - view.top;
        let step = item_h() + ITEM_GAP;
        let all_h = step * Section::ALL.len() as f32 - ITEM_GAP;
        let (mut at, mut moving) = (0.0, false);
        if let Some(p) = &mut self.page {
            let now = Instant::now();
            let max = (all_h - view_h).max(0.0);
            let mut to = p.nav.target()[0];
            // The section picked is brought into view, with some of its neighbour.
            if p.nav_shown != Some(p.section) || p.nav_max != max {
                p.nav_shown = Some(p.section);
                p.nav_max = max;
                let top = Section::ALL.iter().position(|s| *s == p.section).unwrap_or(0) as f32 * step;
                to = to.min(top - step / 2.0).max(top + step * 1.5 - view_h);
            }
            to = to.clamp(0.0, max);
            if to != p.nav.target()[0] {
                p.nav.set([to], now);
            }
            p.nav_right = side.right;
            (at, moving) = (g.snap(p.nav.value(now)[0]), p.nav.moving(now));
        }
        let scrolls = all_h > view_h + 0.5;
        let hits_at = self.hits.len();
        if scrolls {
            g.push_clip(view);
            g.push_vfade_layer(view, at.clamp(0.0, 24.0), (all_h - view_h - at).clamp(0.0, 24.0));
        }
        let mut y = view.top - at;
        for (i, sec) in Section::ALL.into_iter().enumerate() {
            let r = rect(side.left + 12.0, y, side_w - 24.0, item_h());
            let id = Hit::PageNav(i as u8);
            if open {
                self.hits.add(id, r);
            }
            let on = self.fades.get(Hit::PageNavOn(i as u8), current == Some(sec));
            let hov = self.state(id, open).hover;
            let radius = ui::CONTROL_R;
            if hov > 0.0 && on < 1.0 {
                g.fill_round(r, radius, ui::ghost_fill(t, hov * (1.0 - on)));
            }
            if on > 0.0 {
                let c = ui::current_fill(t);
                g.fill_round(r, radius, D2D1_COLOR_F { a: c.a * on, ..c });
            }
            let fg = theme::mix(t.label, t.text, on.max(hov));
            g.text(&[sec.icon()], &g.fonts.body_icons, rect(r.left + 6.0, r.top, 24.0, item_h()), fg, Align::Center);
            g.text(&wide(sec.label()), &g.fonts.body, rect(r.left + 38.0, r.top, r.right - r.left - 42.0, item_h()), fg, Align::Left);
            // The update waiting, marked where it is.
            if sec == Section::About && self.update == UpdateStatus::Available {
                g.fill_round(rect(r.right - 16.0, r.top + (item_h() - 7.0) / 2.0, 7.0, 7.0), 3.5, rgb(t.accent));
            }
            y += step;
        }
        if scrolls {
            g.pop_layer();
            g.pop_clip();
            self.hits.clip_since(hits_at, view);
            let thumb = (view_h * view_h / all_h).max(28.0).min(view_h);
            ui::scroll_thumb(g, rect(side.right - ui::SCROLL_W - 2.0, view.top + (view_h - thumb) * at / (all_h - view_h), ui::SCROLL_W, thumb), 0.0);
        }
        moving
    }

    /// The picked section's rows. True while they move.
    fn draw_page_content(&mut self, g: &Gfx, pane: D2D_RECT_F, open: bool) -> bool {
        let Some(p) = &self.page else { return false };
        let t = theme::raised();
        let section = p.section;
        // Words in the sidebar's search box: their matches from every section, in place of a section's rows.
        let query = p.searching().then(|| p.find.edit.text().trim().to_string());
        let e = motion::switch_in(p.switched);
        let off = (p.pos / g.px()).round() * g.px();
        self.switch_fade_column(g, pane);
        let narrow = pane.right - pane.left < NARROW_CARD - SIDEBAR_NARROW;
        let (pl, pr) = if narrow { (PANE_SIDE_NARROW, PANE_SIDE_NARROW) } else { (PANE_LEFT, PANE_RIGHT) };
        let x = pane.left + pl;
        let w = pane.right - pane.left - pl - pr;
        let head = rect(x, pane.top + HEAD_TOP, w, HEAD_H);
        if let Some(q) = &query {
            g.push_fade(e, 1.0, 0.0, 0.0);
            g.text(&wide(&format!("Results for \u{201C}{q}\u{201D}")), &g.fonts.section_title, rect(head.left, head.top, head.right - head.left - 40.0, head.bottom - head.top), rgb(t.text), Align::Left);
            g.pop_fade();
        } else if section == Section::About {
            // About's title is Looker's wordmark.
            if let Some(bmp) = self.about_head_mark(g) {
                let size = unsafe { bmp.GetPixelSize() };
                let k = 96.0 / g.dpi;
                let (mw, mh) = (size.width as f32 * k, size.height as f32 * k);
                g.push_fade(e, 1.0, 0.0, 0.0);
                g.draw_bitmap(&bmp, rect(g.snap(x), g.snap((head.top + head.bottom - mh) / 2.0), mw, mh), 1.0);
                g.pop_fade();
            }
        } else {
            g.push_fade(e, 1.0, 0.0, 0.0);
            g.text(&wide(section.label()), &g.fonts.section_title, head, rgb(t.text), Align::Left);
            g.pop_fade();
        }
        // Its cross lines up with the controls under it.
        let close = rect(head.right - 24.0, head.top + 1.0, 30.0, 30.0);
        if open {
            self.hits.add(Hit::PageClose, close);
        }
        let st = self.state(Hit::PageClose, open);
        let fg = ui::button_frame(g, close, ui::Kind::Subtle, &st);
        g.text(&[0xE8BB], &g.fonts.small_icons, close, fg, Align::Center);

        let mut view = D2D_RECT_F { left: pane.left, top: pane.top + if query.is_some() { PANE_HEAD_FOUND } else { PANE_HEAD }, right: pane.right, bottom: pane.bottom - 12.0 };
        // Keybinds' and Default apps' own search box stays put over the rows as they scroll.
        let hint = match section {
            Section::Keybinds if query.is_none() => Some("Search by command or key"),
            Section::FileTypes if query.is_none() => Some("Search by type, such as .wav"),
            _ => None,
        };
        if let Some(hint) = hint {
            g.push_fade(e, 1.0, 0.0, 0.0);
            self.section_find_box(g, x, view.top, w, hint, open);
            g.pop_fade();
            view.top += super::keybinds::SECTION_FIND_H;
        }
        let room = 0.0;
        // The rows run on to the card's bottom edge as they scroll (cut off 12 above it, they ended
        // in a hard line); the scroll range and scrollbar keep `view`, so the last row still ends clear of the edge.
        let shown = D2D_RECT_F { top: view.top - room, bottom: pane.bottom - 1.0, ..view };
        g.push_clip(shown);
        g.push_fade(e, 1.0, 0.0, 0.0);
        let mut rows = self.settings_rows(x, w, view.top - off, D2D_RECT_F { top: view.top, ..shown }, open);
        rows.section = section;
        if hint.is_some() {
            rows.top = f32::MIN; // the first heading keeps its room under the box
            rows.y += 5.0;
        }
        let hits_at = self.hits.len();
        if let Some(q) = &query {
            rows.find = Some(Find::new(q));
            for sec in SEARCHED {
                rows.begin_section(sec);
                self.section_rows(g, &mut rows, sec, shown, open);
            }
            self.find_heads(g, &rows, open);
            if rows.find.as_ref().is_some_and(|f| f.found == 0) {
                let none = "No settings match. Try fewer letters, or another word for it.";
                g.text(&wide(none), &g.fonts.caption, rect(x, rows.y, w, crate::gfx::tsr(18.0)), rgb(t.label), Align::Left);
                rows.y += crate::gfx::tsr(18.0);
            }
        } else {
            self.section_rows(g, &mut rows, section, shown, open);
        }
        self.keep_cards(&mut rows, hits_at, shown, open);
        self.hits.clip_since(hits_at, D2D_RECT_F { top: view.top, ..shown });
        g.pop_fade();
        g.pop_clip();
        // A search's line under its title: how much it found, known once the rows are laid out.
        if let Some((n, k)) = rows.find.as_ref().filter(|f| f.found > 0).map(|f| (f.found, f.heads.len())) {
            let line = format!(
                "{n} setting{} in {k} section{}. Change {} here, or open a section to see the settings around {}.",
                if n == 1 { "" } else { "s" },
                if k == 1 { "" } else { "s" },
                if n == 1 { "it" } else { "them" },
                if n == 1 { "it" } else { "them" }
            );
            g.text(&wide(&line), &g.fonts.caption, rect(x, head.bottom + 2.0, w - 40.0, crate::gfx::tsr(18.0)), rgb(t.label), Align::Left);
        }
        let Some(p) = &mut self.page else { return false };
        // (The scroll again: a What's New entry closing moves it.)
        let used = rows.y + (p.pos / g.px()).round() * g.px() - view.top + 16.0;
        p.content_h = used;
        p.view_h = view.bottom - view.top;
        // Rows scrolled past the top or bottom fade into the card, as the explorer's sidebar's do,
        // each shade coming in over the first 24 DIPs of scroll. Short of the right edge (the card's corner rounds).
        {
            let max = (used - p.view_h).max(0.0);
            let above = (p.pos / 24.0).clamp(0.0, 1.0);
            let below = ((max - p.pos) / 24.0).clamp(0.0, 1.0);
            let shade = |a: f32| gfx::rgba(t.popup, a * 0.92);
            const SHADE_H: f32 = 36.0;
            let (l, w) = (pane.left, pane.right - pane.left - 10.0);
            if above > 0.0 {
                g.fill_vgradient(rect(l, view.top, w, SHADE_H), &[(0.0, shade(above)), (1.0, shade(0.0))]);
            }
            if below > 0.0 {
                g.fill_vgradient(rect(l, shown.bottom - SHADE_H, w, SHADE_H), &[(0.0, shade(0.0)), (1.0, shade(below))]);
            }
        }
        // The scrollbar, when the rows don't fit.
        if used > p.view_h + 0.5 {
            let max = used - p.view_h;
            let strip = rect(view.right - 10.0, view.top, 10.0, p.view_h);
            let thumb_h = (p.view_h * p.view_h / used).max(28.0);
            let ty = view.top + p.pos.clamp(0.0, max) / max * (p.view_h - thumb_h);
            let held = p.thumb_drag.is_some();
            if open {
                self.hits.add(Hit::PageThumb, strip);
            }
            let lit = self.fades.hover(Hit::PageThumb, held || (open && self.hover == Some(Hit::PageThumb)));
            ui::scroll_thumb(g, rect(view.right - 2.0 - ui::SCROLL_W, ty, ui::SCROLL_W, thumb_h), lit);
        }
        e < 1.0
    }

    fn page_general(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        // Where windows and tabs open, and what comes back.
        rows.heading(g, "Windows and tabs");
        let folder = self.settings.start_folder.as_ref().filter(|_| self.settings.start_at == settings::StartAt::Folder).map(|f| f.display().to_string());
        rows.keys("start startup launch home this pc win+e new tab folder");
        self.combo_row(g, rows, "New windows and tabs open to", folder.as_deref().unwrap_or(""), Setting::StartAt, open);
        rows.keys("restore session tabs panes");
        let r = rows.switch_row(g, "Reopen last used tabs", "");
        self.switch(g, r, Setting::RestoreTabs, self.settings.restore_tabs, open);
        let r = rows.switch_row(g, "Remember window size and position", "");
        self.switch(g, r, Setting::Window, self.settings.remember_window, open);
        rows.heading(g, "Scrolling");
        for (which, label) in [(0, "Mouse wheel speed"), (1, "Touchpad speed")] {
            rows.keys("scroll sensitivity faster slower trackpad mouse wheel");
            let r = rows.row_room(g, label, "", 144.0 + REVERT_ROOM);
            self.scroll_stepper(g, right_part(r, 120.0, 30.0), which, open);
        }
        rows.heading(g, "History");
        let r = rows.switch_row(g, "Show recent files on Home", "");
        self.switch(g, r, Setting::Recents, self.settings.recents_enabled, open);
        rows.keys("clear history recent visited forget privacy");
        let r = rows.button_row(g, "Clear all search history", "");
        self.text_button(g, r, "Clear", Hit::PageLink(link::CLEAR_HISTORY), ui::Kind::Standard, open);
        rows.heading(g, "Deleting");
        rows.keys("delete confirm recycle bin ask");
        let r = rows.switch_row(g, "Ask before moving files to the Recycle Bin", "");
        self.switch(g, r, Setting::ConfirmRecycle, self.settings.confirm_recycle, open);
    }

    /// General's "New windows and tabs open to": the last folder, This PC, the folder chosen before, or another one
    /// (picked here, and left as it was when the picker is cancelled).
    fn choose_start(&mut self, i: usize) {
        let at = settings::StartAt::ALL[i.min(2)];
        if at == settings::StartAt::Folder && (i > 2 || self.settings.start_folder.is_none()) {
            let Some(f) = self.choose_folder() else { return };
            self.settings.start_folder = Some(f);
        }
        self.settings.start_at = at;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// Asks before `clear_history`.
    pub(super) fn ask_clear_history(&mut self) {
        let body = "Clear your past searches, the folders you've visited, your recent files and your recent command palette picks? This can't be undone.";
        let buttons = vec![ui::DialogButton::serious("Clear", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::ClearHistory, ui::Dialog::new("Clear history".into(), body.into(), buttons, 1, true));
    }

    /// Asks before Home's Clear empties its recent files.
    pub(super) fn ask_clear_recents(&mut self) {
        let body = "Clear the list of recent files on Home? This can't be undone.";
        let buttons = vec![ui::DialogButton::serious("Clear", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::ClearRecents, ui::Dialog::new("Clear recent files".into(), body.into(), buttons, 1, true));
    }

    /// The whole history: the recent files, the folders visited and the command palette's picks.
    pub(super) fn clear_history(&mut self) {
        self.settings.visited.clear();
        super::palette::clear_recent();
        super::filterhistory::clear();
        self.clear_recents();
        self.show_toast("History cleared", false);
    }

    /// The explorer's settings (a section of their own, under General), in groups by what they
    /// change since the redesign.
    fn page_explorer(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Opening folders and files");
        let folders = "Folders, drives and Win+E open in Looker's explorer instead of File Explorer.";
        let on = self.open_folders_on();
        self.switch_setting(g, rows, "Open folders in Looker", folders, Setting::OpenFolders, on, open);
        // Explorer windows only (taskicon.rs).
        let on = self.settings.taskbar_folder_icon;
        self.switch_setting(g, rows, "Folder icon on the taskbar", "", Setting::TaskbarIcon, on, open);
        rows.heading(g, "File list");
        let on = self.settings.enter_searches;
        rows.keys("filter search subfolders");
        self.switch_setting(g, rows, "Enter searches every folder inside", "Type in the filter and press Enter to find files anywhere under the folder you're in", Setting::EnterSearch, on, open);
        let on = self.settings.spring_folders;
        self.switch_setting(g, rows, "Spring-loaded folders", "Hold a drag over a folder and it opens, so you can drop deeper inside", Setting::Spring, on, open);
        // Explorer's since 3.1.238.0 (2026-12-16; it was Viewer's).
        let on = self.settings.space_previews;
        rows.keys("preview pane quick look");
        self.switch_setting(g, rows, "Space opens the Inspector", "", Setting::SpacePreview, on, open);
        rows.heading(g, "Right-click menus");
        let on = self.settings.shell_menu_items;
        self.switch_setting(g, rows, "Windows' items in right-click menus", "Other apps' menu items (7-Zip, your editors, cloud apps) at the end of Looker's own menus", Setting::ShellItems, on, open);
    }

    /// How any file shows (Photos until 3.1.10.0, 2026-11-20: its rows were never photos' alone), the
    /// checkerboards with it (they were Appearance's since 2026-11-13).
    fn page_viewer(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Viewer windows");
        rows.keys("new window single one reuse replace open files");
        let on = self.settings.viewer_one_window;
        self.switch_setting(g, rows, "Open files in the same Viewer window", "Files open in the Viewer window you already have open, instead of a new one each time", Setting::ViewerOneWindow, on, open);
        rows.keys("archive window zip rar 7z compressed own separate default");
        let on = self.settings.archive_own_window;
        self.switch_setting(g, rows, "Open archives in an archive window", "A window with the archive's folders, a search and extract buttons. When off, archives open in a Viewer window.", Setting::ArchiveWindow, on, open);
        rows.keys("title bar full file path folder location name");
        let on = self.settings.viewer_path_title;
        self.switch_setting(g, rows, "Show the file path in the title bar", "", Setting::ViewerPathTitle, on, open);
        rows.heading(g, "Mouse and zoom");
        rows.keys("scroll ctrl");
        self.combo_row(g, rows, "Mouse wheel", "", Setting::Wheel, open);
        rows.keys("zoom anchor pointer middle centre center double click wheel");
        self.combo_row(g, rows, "Zoom towards", "", Setting::Zoom, open);
        // What a double-click does, photos and videos apart.
        rows.keys("double click fullscreen full screen fit actual size photo document");
        self.combo_row(g, rows, "Double-click photos and other files", "", Setting::DblPhoto, open);
        rows.keys("double click fullscreen full screen fit actual size");
        self.combo_row(g, rows, "Double-click videos", "", Setting::DblVideo, open);
        rows.heading(g, "Viewing");
        let r = rows.switch_row(g, "Hide the interface when you click a photo", "");
        self.switch(g, r, Setting::CleanClick, self.settings.click_hides_ui, open);
        if self.settings.click_hides_ui {
            rows.keys("window buttons minimize maximize title bar interface click photo");
            rows.inset = SUB_INSET;
            let r = rows.switch_row(g, "Also hide minimise, maximise and close", "");
            rows.inset = 0.0;
            self.switch(g, r, Setting::CleanCaptions, self.settings.clean_hides_captions, open);
        }
        rows.keys("preview pane interface toolbar hide click photo");
        let r = rows.switch_row(g, "Hide the Inspector's controls when you click a photo", "");
        self.switch(g, r, Setting::CleanInspector, self.settings.click_hides_inspector, open);
        rows.keys("slideshow seconds interval delay");
        let r = rows.row_room(g, "Slideshow speed", "", 144.0 + REVERT_ROOM);
        self.slideshow_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.heading(g, "Transparency");
        let r = rows.switch_row(g, "Checkerboard behind images", "");
        self.switch(g, r, Setting::Checkerboard, self.settings.checkerboard, open);
        let r = rows.switch_row(g, "Checkerboard behind videos", "");
        self.switch(g, r, Setting::CheckerboardVideo, self.settings.checkerboard_video, open);
    }

    fn page_video(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Playback");
        self.combo_row(g, rows, "Always loop videos shorter than", "", Setting::VideoLoop, open);
        let r = rows.switch_row(g, "Start videos muted", "");
        self.switch(g, r, Setting::VideoMuted, self.settings.video_start_muted, open);
        let r = rows.switch_row(g, "Resume long videos", "Videos over 5 minutes open where you stopped watching");
        self.switch(g, r, Setting::VideoResume, self.settings.video_resume, open);
        rows.keys("mouse wheel scroll step sound louder quieter");
        let r = rows.row_room(g, "Scrolling over a video changes the volume by", "", 144.0 + REVERT_ROOM);
        self.volume_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.keys("waveform spectrogram audio music sound graph");
        let r = rows.switch_row(g, "Always show waveform for audio files", "");
        self.switch(g, r, Setting::AudioGraph, self.settings.audio_graph, open);
        rows.heading(g, "Subtitles");
        self.combo_row(g, rows, "Default subtitle style", "", Setting::SubDefault, open);
        let r = rows.button_row(g, "Subtitle styles", "");
        self.text_button(g, r, "Customise\u{2026}", Hit::PageLink(link::SUB_STYLES), ui::Kind::Standard, open);
        rows.heading(g, "Sound and discs");
        let r = rows.switch_row(g, "Send surround sound to a receiver", "Dolby and DTS sound goes untouched to an AV receiver, when the sound output accepts it");
        self.switch(g, r, Setting::Passthrough, self.settings.video_passthrough, open);
        // The user's own libdvdcss for Rip DVD (people provide the file; Looker carries none).
        use crate::dvdcss::Added;
        let (hint, button, id) = match crate::dvdcss::added() {
            Added::No => ("Add your own 64-bit libdvdcss-2.dll and Rip DVD can decrypt them".to_string(), "Choose file\u{2026}", link::DVDCSS_ADD),
            Added::Yes(v) => (format!("Rip DVD decrypts them with the libdvdcss you added{}", v.map(|v| format!(" (version {v})")).unwrap_or_default()), "Remove", link::DVDCSS_REMOVE),
            Added::Broken => ("The libdvdcss you added won't load any more. Choose another copy".to_string(), "Choose file\u{2026}", link::DVDCSS_ADD),
        };
        let r = rows.button_row(g, "Copy-protected DVDs", &hint);
        self.text_button(g, r, button, Hit::PageLink(id), ui::Kind::Standard, open);
    }

    /// The version and its update, under the logo.
    fn page_updates(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        let github = crate::store::appinstaller_uri().is_some();
        let status = match self.update {
            UpdateStatus::Checking => "Checking for updates\u{2026}",
            UpdateStatus::UpToDate => "Looker is up to date",
            UpdateStatus::Available => "A newer version is available",
            UpdateStatus::Installing => "Installing the update\u{2026}",
            UpdateStatus::Failed => "Couldn't install the update",
            UpdateStatus::Unknown => "Couldn't check for updates",
        };
        rows.heading(g, "Updates");
        rows.keys("updates");
        let r = rows.button_row(g, &format!("Version {} \u{00B7} {}", env!("LOOKER_VERSION"), std::env::consts::ARCH), status);
        let idle = !matches!(self.update, UpdateStatus::Checking | UpdateStatus::Installing);
        // The page's main button.
        self.text_button(g, r, "Check now", Hit::PageLink(link::CHECK), ui::Kind::Accent, open && idle);
        if matches!(self.update, UpdateStatus::Available | UpdateStatus::Failed) {
            let (label, hint) = if github { ("Update now", "Looker closes and opens again") } else { ("Open the Store", "Get it from the Microsoft Store now") };
            let r = rows.button_row(g, "Install the update", hint);
            self.text_button(g, r, label, Hit::PageLink(link::UPDATE_NOW), ui::Kind::Accent, open);
        }
        let note = match (self.update, github) {
            (UpdateStatus::Available, false) => "Windows installs Store updates automatically; open the Store to get it now.",
            (UpdateStatus::Available, true) => "It installs the next time Looker starts, or now: Looker closes and opens again.",
            (UpdateStatus::Installing, _) => "Looker closes and opens again when it's in.",
            (UpdateStatus::Failed, _) => "Windows tries again the next time Looker starts.",
            (_, false) => "Updates are delivered automatically through the Microsoft Store.",
            (_, true) => "Looker updates itself from GitHub when it starts.",
        };
        rows.note(g, note);
    }

    fn page_about(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, open: bool) {
        // The wordmark is the head row's title (`draw_page_content`).
        self.page_updates(g, rows, open);
        // The latest release only (2026-12-24; the last three, and a page of every one, until then).
        // Not in a search (its rows are settings, not news).
        if !rows.searching() {
            rows.heading(g, "What's New");
            self.page_whats_new(g, rows, view, ABOUT_RELEASES, open);
        }
        rows.heading(g, "Help and links");
        rows.keys("help contact feedback bug issues");
        let r = rows.button_row(g, "Support", "Report a problem or suggest an idea on GitHub");
        self.text_button(g, r, "Open GitHub", Hit::PageLink(link::SUPPORT), ui::Kind::Standard, open);
        let r = rows.button_row(g, "Microsoft Store", "Rate Looker, or install it on another PC");
        self.text_button(g, r, "Open Store", Hit::PageLink(link::STORE), ui::Kind::Standard, open);
        let r = rows.button_row(g, "Open-source licences", "");
        self.text_button(g, r, "View licences", Hit::PageLink(link::LICENCES), ui::Kind::Standard, open);
        // Every component Build-Codecs ships (its codecs\licenses folder), with the font (2026-11-13).
        rows.note(g, "Inter (SIL Open Font License); Lucide (ISC) for the icons; libheif, libde265, dav1d and libavif for HEIC and AVIF; LibRaw, Little CMS and JasPer for camera RAW; FFmpeg, mpg123, libogg, libvorbis and liblc3 for video and sound; libass, FreeType, HarfBuzz, FriBidi, libaribcaption and libzvbi for subtitles; libopenmpt, FluidSynth and the GeneralUser GS sound bank for music files; libarchive, zlib, bzip2, liblzma, LZ4 and Zstandard for archives; libraries.dev's distortion-waves (MIT, Jakub Antalik) for the wave. Portions of this software are copyright \u{00A9} The FreeType Project (www.freetype.org).");
        // Advanced's rows (a section of its own until the redesign; General's, then About's).
        rows.heading(g, "Memory and troubleshooting");
        rows.keys("cache ram");
        self.combo_row(g, rows, "Memory for photos", "Keeps photos you've opened ready, so going back is instant", Setting::Cache, open);
        rows.keys("problem report support bug");
        let r = rows.button_row(g, "Logs", "");
        self.text_button(g, r, "Open folder", Hit::PageLink(link::LOGS), ui::Kind::Standard, open);
        // On the next launch (to test a first launch), as on a first one; once set, the button restarts Looker to show it now
        // (`link::WELCOME_RESTART`).
        let pending = self.settings.welcome_seen & (welcome::SEEN_VIEWER | welcome::SEEN_EXPLORER) == 0;
        let note = if pending { "It shows the next time Looker opens" } else { "Show the welcome the next time Looker opens, as on a first launch" };
        let r = rows.button_row(g, "Welcome on next launch", note);
        if pending {
            self.text_button(g, r, "Restart now", Hit::PageLink(link::WELCOME_RESTART), ui::Kind::Standard, open);
        } else {
            self.text_button(g, r, "Show next time", Hit::PageLink(link::WELCOME_NEXT), ui::Kind::Standard, open);
        }
        let r = rows.button_row(g, "Reset Looker", "Puts every setting back to its default");
        self.text_button(g, r, "Reset\u{2026}", Hit::PageLink(link::RESET), ui::Kind::Standard, open);
        // VEIL's lockup at the foot, a link to veil.page: dimmed, full on hover. Not in a search.
        if rows.searching() {
            return;
        }
        rows.y += 28.0;
        if let Some(bmp) = self.veil_lockup(g) {
            let size = unsafe { bmp.GetPixelSize() };
            let k = 96.0 / g.dpi;
            let r = rect(rows.x, g.snap(rows.y), size.width as f32 * k, size.height as f32 * k);
            let id = Hit::PageLink(link::VEIL);
            if open {
                self.hits.add(id, r);
            }
            let hov = self.state(id, open).hover;
            g.draw_bitmap(&bmp, r, 0.55 + 0.45 * hov);
        }
        rows.y += super::landing::VEIL_H + 24.0;
    }

    /// A small text button by a group's name (`Rows::heading`): under it, or at the right of its line.
    pub(super) fn heading_link(&mut self, g: &Gfx, head: Head, label: &str, id: Hit, open: bool) {
        let bw = (g.measure(&wide(label), &g.fonts.body) + 20.0).ceil();
        let Head { r, beside } = head;
        let (x, y) = if beside { (r.left - 10.0, r.bottom - 5.0) } else { (r.right - bw, (r.top + r.bottom - LINK_H) / 2.0) };
        let b = rect(g.snap(x), g.snap(y), bw, LINK_H);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        let fg = ui::button_frame(g, b, ui::Kind::Subtle, &st);
        g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
    }

    /// The newest `limit` releases' changes, one group, a band each: the version and its date on top, the changes
    /// under it (About shows `ABOUT_RELEASES`). A long list shows its first `NOTE_FOLDED`,
    /// fading out, over a Show more button that opens it. Measured once (`Notes`); only the bands
    /// inside `view` are drawn.
    fn page_whats_new(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, limit: usize, open: bool) {
        const PAD_Y: f32 = 8.0;
        const BULLET_W: f32 = 14.0;
        const CHANGE_GAP: f32 = 5.0;
        const FADE: f32 = 64.0;
        const BUTTON_H: f32 = 26.0;
        let t = theme::raised();
        let all = crate::changelog::releases();
        let releases = &all[..limit.min(all.len())];
        let inner = rows.w;
        let text_w = (inner - BULLET_W).max(80.0);
        let head_h = crate::gfx::tsr(19.0);
        let folded_h = crate::gfx::tsr(NOTE_FOLDED);
        let key = (rows.w, crate::gfx::tsr(100.0), g.dpi, releases.len());
        let now = Instant::now();
        let Some(p) = &mut self.page else { return };
        // Out of the page while it's drawn (the buttons need `self`).
        let notes = p.notes.take().filter(|n| n.key == key).unwrap_or_else(|| {
            let cards = releases
                .iter()
                .map(|r| {
                    let lines: Vec<f32> = r.changes.iter().map(|c| g.measure_height_once(&wide(c), &g.fonts.caption_wrap, text_w).ceil()).collect();
                    (lines.iter().sum::<f32>() + CHANGE_GAP * lines.len().saturating_sub(1) as f32, lines)
                })
                .collect();
            Notes { key, cards }
        });
        for (i, (r, (full, lines))) in releases.iter().zip(&notes.cards).enumerate() {
            // Not for the sake of a line or two.
            let folds = *full > folded_h + 48.0;
            let fold = self.page.as_ref().and_then(|p| p.note_folds.get(r.version));
            let (v, more) = fold.map_or((0.0, true), |f| (f.open.value(now)[0], f.open.target()[0] == 0.0));
            let list_h = if folds { folded_h + (full - folded_h) * v } else { *full };
            let h = g.snap(PAD_Y * 2.0 + head_h + 4.0 + list_h + if folds { 6.0 + BUTTON_H - 5.0 } else { 0.0 });
            // Closing with its top scrolled out of sight: the page scrolls back with it, so its foot (the button just
            // pressed) and what's below stay put until its top is in view.
            if let Some(p) = &mut self.page
                && let Some(f) = p.note_folds.get_mut(r.version)
            {
                let less = f.last_h - h;
                f.last_h = h;
                if more && less > 0.0 && rows.y < view.top {
                    let by = g.snap(less.min(view.top - rows.y)).min(p.pos);
                    p.pos -= by;
                    p.target = (p.target - by).max(0.0);
                    rows.y += by;
                }
            }
            if rows.y + h < view.top || rows.y > view.bottom {
                // (Tab still stops at its button.)
                if folds && open {
                    self.hits.add(Hit::NoteFold(i as u8), rect(rows.x - 10.0, rows.y + h - PAD_Y - BUTTON_H, 100.0, BUTTON_H));
                }
                rows.y = g.snap(rows.y) + h;
                continue;
            }
            let card = rows.band(g, h, 0.0);
            let x = rows.x;
            let top = card.top + PAD_Y;
            g.text(&wide(r.version), &g.fonts.body, rect(x, top, inner * 0.5, head_h), rgb(t.text), Align::Left);
            g.text(&wide(&r.date), &g.fonts.caption, rect(x + inner * 0.5, top, inner * 0.5, head_h), rgb(t.label), Align::Right);
            let list = rect(x, top + head_h + 4.0, inner, list_h);
            // Cut short: the last of it fades out, less so as the end comes into sight.
            let cut = folds && *full - list_h > 0.5;
            if cut {
                g.push_vfade_layer(list, 0.0, FADE.min(full - list_h));
            }
            let mut ly = list.top;
            for (c, lh) in r.changes.iter().zip(lines) {
                if ly + lh >= view.top && ly <= view.bottom.min(list.bottom) {
                    g.text(&[0x2022], &g.fonts.caption_wrap, rect(x + 2.0, ly, BULLET_W, *lh), rgb(t.label), Align::Left);
                    g.text(&wide(c), &g.fonts.caption_wrap, rect(x + BULLET_W, ly, text_w, *lh), rgb(t.text), Align::Left);
                }
                ly += lh + CHANGE_GAP;
            }
            if cut {
                g.pop_layer();
            }
            if folds {
                let label = wide(if more { "Show more" } else { "Show less" });
                let lw = g.measure(&label, &g.fonts.body).ceil();
                let b = rect(g.snap(x - 10.0), g.snap(list.bottom + 6.0), lw + 40.0, BUTTON_H);
                let id = Hit::NoteFold(i as u8);
                if open {
                    self.hits.add(id, b);
                }
                let st = self.state(id, open);
                let fg = ui::button_frame(g, b, ui::Kind::Subtle, &st);
                g.text(&label, &g.fonts.body, D2D_RECT_F { left: b.left + 10.0, ..b }, fg, Align::Left);
                g.text(&[if more { 0xE70D } else { 0xE70E }], &g.fonts.small_icons, D2D_RECT_F { left: b.right - 27.0, right: b.right - 7.0, ..b }, fg, Align::Center);
            }
        }
        if let Some(p) = &mut self.page {
            p.notes = Some(notes);
        }
    }

    /// Show more or Show less on a release's changes.
    pub(super) fn note_fold(&mut self, i: usize) {
        let Some(r) = crate::changelog::releases().get(i) else { return };
        let Some(p) = &mut self.page else { return };
        let f = p.note_folds.entry(r.version).or_insert_with(|| NoteFold { open: Ease::at([0.0]).over(NOTE_FOLD), last_h: 0.0 });
        let to = 1.0 - f.open.target()[0];
        f.open.set([to], Instant::now());
        self.invalidate();
    }

    /// The text size: VEIL Transient's stepper, − 12 px +, half a px a step (2026-12-23; a percentage before).
    pub(super) fn text_size_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let (lo, hi, _) = settings::TEXT_SIZES;
        let v = self.settings.text_size;
        let can = [v > lo + 1e-3, v < hi - 1e-3];
        let (minus, plus) = ui::stepper_buttons(b);
        // The number between the buttons drags left and right, a step every 6 DIPs (VEIL Transient's).
        let mid = D2D_RECT_F { left: minus.right, right: plus.left, ..b };
        if open {
            self.hits.add(Hit::TextSizeStep(2), mid);
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::TextSizeStep(k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{v} px"), can, hot);
        self.revert_button(g, b, Revert::TextSize, open);
    }

    /// The slideshow's seconds: − 5 s +, along `SLIDESHOW_STEPS`, as the text size's stepper.
    fn slideshow_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let v = self.settings.slideshow_seconds.clamp(1, 120);
        let can = [v > SLIDESHOW_STEPS[0], v < SLIDESHOW_STEPS[SLIDESHOW_STEPS.len() - 1]];
        let (minus, plus) = ui::stepper_buttons(b);
        if open {
            self.hits.add(Hit::SlideStep(2), D2D_RECT_F { left: minus.right, right: plus.left, ..b });
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::SlideStep(k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{v} s"), can, hot);
        self.revert_button(g, b, Revert::Slideshow, open);
    }

    /// The slideshow stepper's − (0) or +.
    pub(super) fn slideshow_step(&mut self, k: u8) {
        self.settings.slideshow_seconds = slideshow_stepped(self.settings.slideshow_seconds.clamp(1, 120), if k == 0 { -1 } else { 1 });
        settings::save(&self.settings);
        self.invalidate();
    }

    /// The slideshow stepper's number dragged to `x`: a step for every 6 DIPs from where the press began.
    pub(super) fn slideshow_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.slide_drag else { return };
        let v = slideshow_stepped(v0, ((x - x0) / 6.0).round() as i32);
        if v != self.settings.slideshow_seconds {
            self.settings.slideshow_seconds = v;
            self.invalidate();
        }
    }

    /// How much the wheel changes a video's volume: − 5% +, in 1 % steps, as the slideshow's stepper.
    fn volume_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let v = self.settings.wheel_volume;
        let can = [v > 1, v < settings::WHEEL_VOLUME_MAX];
        let (minus, plus) = ui::stepper_buttons(b);
        if open {
            self.hits.add(Hit::VolumeStep(2), D2D_RECT_F { left: minus.right, right: plus.left, ..b });
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::VolumeStep(k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{v}%"), can, hot);
        self.revert_button(g, b, Revert::Volume, open);
    }

    /// The volume stepper's − (0) or +.
    pub(super) fn volume_step(&mut self, k: u8) {
        self.settings.wheel_volume = self.settings.wheel_volume.saturating_add_signed(if k == 0 { -1 } else { 1 }).clamp(1, settings::WHEEL_VOLUME_MAX);
        settings::save(&self.settings);
        self.invalidate();
    }

    /// The volume stepper's number dragged to `x`: a step for every 6 DIPs from where the press began.
    pub(super) fn volume_step_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.volume_step_drag else { return };
        let v = v0.saturating_add_signed(((x - x0) / 6.0).round() as i32).clamp(1, settings::WHEEL_VOLUME_MAX);
        if v != self.settings.wheel_volume {
            self.settings.wheel_volume = v;
            self.invalidate();
        }
    }

    fn scroll_speed(&mut self, which: u8) -> &mut u32 {
        if which == 0 { &mut self.settings.scroll_mouse } else { &mut self.settings.scroll_touchpad }
    }

    /// How far a wheel message of `delta` scrolls, by the speed set for what sent it: the mouse, or a touchpad. Asked once
    /// a message, by what scrolls; zooming, volume and stepping through files take the wheel as it comes.
    pub(super) fn roll(&mut self, delta: f32) -> f32 {
        let pad = crate::touchpad::sent_wheel(delta, &mut self.pad_scrolled);
        delta * settings::SCROLL_FULL * *self.scroll_speed(pad as u8) as f32 / 100.0
    }

    /// A scroll speed: − 100% +, in 10 % steps, as the slideshow's stepper.
    fn scroll_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, which: u8, open: bool) {
        let v = *self.scroll_speed(which);
        let can = [v > settings::SCROLL_SPEEDS.0, v < settings::SCROLL_SPEEDS.1];
        let (minus, plus) = ui::stepper_buttons(b);
        if open {
            self.hits.add(Hit::ScrollStep(which, 2), D2D_RECT_F { left: minus.right, right: plus.left, ..b });
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::ScrollStep(which, k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{v}%"), can, hot);
        self.revert_button(g, b, Revert::Scroll(which), open);
    }

    fn set_scroll_speed(&mut self, which: u8, v: i32) {
        let (lo, hi, _) = settings::SCROLL_SPEEDS;
        *self.scroll_speed(which) = v.clamp(lo as i32, hi as i32) as u32;
        self.invalidate();
    }

    /// A scroll speed's − (0) or +.
    pub(super) fn scroll_speed_step(&mut self, which: u8, k: u8) {
        let step = settings::SCROLL_SPEEDS.2 as i32;
        let v = *self.scroll_speed(which) as i32;
        self.set_scroll_speed(which, v + if k == 0 { -step } else { step });
        settings::save(&self.settings);
    }

    pub(super) fn scroll_drag_start(&mut self, which: u8, x: f32) {
        self.scroll_step_drag = Some((which, x, *self.scroll_speed(which)));
    }

    /// Its number dragged to `x`: a step for every 6 DIPs from where the press began.
    pub(super) fn scroll_drag_to(&mut self, x: f32) {
        let Some((which, x0, v0)) = self.scroll_step_drag else { return };
        self.set_scroll_speed(which, v0 as i32 + ((x - x0) / 6.0).round() as i32 * settings::SCROLL_SPEEDS.2 as i32);
    }

    /// The spacing: − 100% +, in 10 % steps, as the text size's stepper.
    pub(super) fn spacing_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let (lo, hi, _) = settings::SPACINGS;
        let v = self.settings.spacing;
        let can = [v > lo + 1e-3, v < hi - 1e-3];
        let (minus, plus) = ui::stepper_buttons(b);
        if open {
            self.hits.add(Hit::SpacingStep(2), D2D_RECT_F { left: minus.right, right: plus.left, ..b });
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::SpacingStep(k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{:.0}%", v * 100.0), can, hot);
        self.revert_button(g, b, Revert::Spacing, open);
    }

    /// The spacing set: the rows ease to it (`step_text_scale`).
    fn set_spacing(&mut self, v: f32) {
        let (lo, hi, _) = settings::SPACINGS;
        let v = (v.clamp(lo, hi) * 100.0).round() / 100.0;
        if v != self.settings.spacing {
            self.settings.spacing = v;
            self.invalidate();
        }
    }

    /// The stepper's − (0) or +.
    pub(super) fn spacing_step(&mut self, k: u8) {
        let step = settings::SPACINGS.2;
        self.set_spacing(self.settings.spacing + if k == 0 { -step } else { step });
        settings::save(&self.settings);
    }

    /// The number dragged to `x`: a step for every 6 DIPs from where the press began.
    pub(super) fn spacing_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.spacing_drag else { return };
        self.set_spacing(v0 + ((x - x0) / 6.0).round() * settings::SPACINGS.2);
    }

    /// The interface size: − 100% +, in 5 % steps, as the text size's stepper.
    pub(super) fn ui_scale_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let (lo, hi, _) = settings::UI_SCALES;
        let v = self.settings.ui_scale;
        let can = [v > lo + 1e-3, v < hi - 1e-3];
        let (minus, plus) = ui::stepper_buttons(b);
        if open {
            self.hits.add(Hit::UiScaleStep(2), D2D_RECT_F { left: minus.right, right: plus.left, ..b });
        }
        let mut hot = [0.0; 2];
        for (k, r) in [(0usize, minus), (1, plus)] {
            let id = Hit::UiScaleStep(k as u8);
            if open && can[k] {
                self.hits.add(id, r);
            }
            hot[k] = self.state(id, open && can[k]).hover;
        }
        ui::stepper(g, b, &format!("{:.0}%", v * 100.0), can, hot);
        self.revert_button(g, b, Revert::UiScale, open);
    }

    /// The interface size set: the window drawn at the new DPI at once (the layout and the photo's fit follow).
    pub(super) fn set_ui_scale(&mut self, v: f32) {
        let (lo, hi, _) = settings::UI_SCALES;
        let v = (v.clamp(lo, hi) * 100.0).round() / 100.0;
        if v == self.settings.ui_scale {
            return;
        }
        self.settings.ui_scale = v;
        self.scale_changed();
    }

    /// Another size of everything (Settings, another window's Settings, another monitor's): drawn at it from now on.
    pub(super) fn scale_changed(&mut self) {
        let dpi = self.ui_dpi();
        if let Some(g) = &mut self.gfx {
            let _ = g.resize(self.client_w, self.client_h, dpi);
        }
        self.layout_changed();
        self.invalidate();
    }

    /// The stepper's − (0) or +.
    pub(super) fn ui_scale_step(&mut self, k: u8) {
        let step = settings::UI_SCALES.2;
        self.set_ui_scale(self.settings.ui_scale + if k == 0 { -step } else { step });
        settings::save(&self.settings);
    }

    /// The number dragged to `x` (DIPs at the size now): a step for every 6 device-independent pixels of the
    /// monitor from where the press began, measured in device pixels (the DIPs change size as it goes).
    pub(super) fn ui_scale_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.ui_scale_drag else { return };
        let px = x * self.scale();
        let step = settings::UI_SCALES.2;
        let monitor = self.dpi as f32 / 96.0;
        self.set_ui_scale(v0 + ((px - x0) / (6.0 * monitor)).round() * step);
    }

    /// The stepper's number dragged to `x`: half a px for every 8 DIPs from where the press began.
    pub(super) fn text_size_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.text_size_drag else { return };
        let v = settings::Settings::text_size_near(v0 + ((x - x0) / 8.0).round() * settings::TEXT_SIZES.2);
        if v != self.settings.text_size {
            self.settings.text_size = v;
            self.invalidate();
        }
    }

    /// The stepper's − (0) or +: a step smaller or bigger. The fonts ease to it.
    pub(super) fn text_size_step(&mut self, k: u8) {
        let step = settings::TEXT_SIZES.2;
        self.settings.text_size = settings::Settings::text_size_near(self.settings.text_size + if k == 0 { -step } else { step });
        settings::save(&self.settings);
        self.invalidate();
    }

    /// A drop-down at `r` for a setting.
    pub(super) fn combo(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, open: bool) {
        let id = Hit::Combo(which);
        let (items, sel) = self.choices_for(which);
        let value = items.get(sel).map_or("", String::as_str);
        // As wide as what it says (up to `r`), at the right.
        let r = right_part(r, ui::dropdown_width(g, value).min(r.right - r.left), r.bottom - r.top);
        let r = rect(g.snap(r.left), g.snap(r.top), r.right - r.left, r.bottom - r.top);
        if open {
            self.hits.add(id, r);
        }
        let st = self.state(id, open);
        let menu_open = matches!(&self.menu, Some((menus::MenuKind::Combo(c), _)) if *c == which);
        let draw = if which == Setting::TaskbarColour { ui::dropdown_filled } else { ui::dropdown };
        draw(g, r, value, &st, menu_open);
        self.revert_button(g, r, Revert::Choice(which), open);
    }

    /// A row and its drop-down, as wide as its value (at most `COMBO_MAX`): the label has the rest.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn combo_row(&mut self, g: &Gfx, rows: &mut Rows, label: &str, hint: &str, which: Setting, open: bool) {
        const COMBO_MAX: f32 = 220.0;
        let (items, sel) = self.choices_for(which);
        let w = ui::dropdown_width(g, items.get(sel).map_or("", String::as_str)).min(COMBO_MAX);
        let r = rows.row_room(g, label, hint, w + REVERT_ROOM + 12.0);
        self.combo(g, right_part(r, w.min(r.right - r.left - REVERT_ROOM), 30.0), which, open);
    }

    /// A switch at the right of row `r`; the whole row toggles it.
    pub(super) fn switch(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, on: bool, open: bool) {
        let knob = self.switch_only(g, r, which, on, open);
        self.revert_button(g, knob, Revert::Switch(which), open);
    }

    /// The same with no revert button. Returns the switch's own rect.
    pub(super) fn switch_only(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, on: bool, open: bool) -> D2D_RECT_F {
        self.switch_by(g, r, [Hit::Toggle(which), Hit::ToggleAnim(which), Hit::TogglePress(which)], on, open)
    }

    /// A switch by its hit, the id its slide animates under, and its press's.
    pub(super) fn switch_by(&mut self, g: &Gfx, r: D2D_RECT_F, [id, anim, pressed]: [Hit; 3], on: bool, open: bool) -> D2D_RECT_F {
        if open {
            self.hits.add(id, r);
        }
        self.a11y_mark(id, super::a11y::Mark::Toggle(on));
        let st = self.state(id, open);
        let k = self.fades.get(anim, on);
        let press = self.fades.get(pressed, st.pressed);
        let knob = right_part(r, ui::SWITCH_W, ui::SWITCH_H);
        ui::toggle_switch(g, knob, k, &st, press);
        knob
    }

    /// A row and its switch.
    pub(super) fn switch_setting(&mut self, g: &Gfx, rows: &mut Rows, label: &str, hint: &str, which: Setting, on: bool, open: bool) {
        let r = rows.switch_row(g, label, hint);
        self.switch(g, r, which, on, open);
    }

    /// A text button at the right of row `r`.
    pub(super) fn text_button(&mut self, g: &Gfx, r: D2D_RECT_F, label: &str, id: Hit, kind: ui::Kind, enabled: bool) {
        let bw = (g.measure(&wide(label), &g.fonts.body) + 32.0).ceil().max(120.0);
        let b = right_part(r, bw, 30.0);
        let b = rect(g.snap(b.left), g.snap(b.top), bw, 30.0);
        if enabled {
            self.hits.add(id, b);
        }
        let st = self.state(id, enabled);
        let fg = ui::field_button_frame(g, b, kind, &st);
        g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
    }
}

/// The window frame in the theme's colours: dark or light caption handling, and the border in its divider.
pub(super) fn apply_frame_colours(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::DWMWA_BORDER_COLOR;
    let t = theme::t();
    unsafe {
        let dark = windows::core::BOOL(t.dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, size_of::<windows::core::BOOL>() as u32);
        let d = t.divider;
        let border = COLORREF(((d & 0xFF) << 16) | (d & 0xFF00) | ((d >> 16) & 0xFF));
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as _, size_of::<COLORREF>() as u32);
    }
}

/// Windows' Acrylic behind the window, or not (the code's "Mica" names mean this backdrop): Windows draws it wherever
/// Looker's frame is see-through. The window has no GDI surface (`WS_EX_NOREDIRECTIONBITMAP`, `open_window`), so
/// nothing covers it, and the frame isn't extended: extended (-1), Windows draws its own caption buttons there,
/// which showed through the tab strip beside Looker's, and kept its title row solid; extended from one side only,
/// it drew its plain frame colour, not Mica (Windows Graphics Capture of each, 2026-11-16). False when Windows has
/// no system backdrop (before Windows 11 22H2): then nothing changed.
pub(super) fn set_backdrop(hwnd: HWND, want: settings::Backdrop) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE};
    unsafe {
        let kind = match want {
            settings::Backdrop::Off => DWMSBT_NONE,
            settings::Backdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
        };
        let ok = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &kind as *const _ as _, size_of_val(&kind) as u32).is_ok();
        want != settings::Backdrop::Off && ok
    }
}

/// Windows' Transparency effects (Settings > Personalisation > Colours): off, Windows draws Mica as a flat
/// colour, so Looker stays solid too.
pub(super) fn transparency_on() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v = 1u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut size),
        );
    }
    v != 0
}

/// Opens a URL with the shell (the browser, the Store). False when nothing handled it.
pub(super) fn shell_open(url: &str) -> bool {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as isize > 32 }
}


#[cfg(test)]
mod tests {
    use super::slideshow_stepped;

    #[test]
    fn slideshow_steps() {
        assert_eq!(slideshow_stepped(5, 1), 6);
        assert_eq!(slideshow_stepped(10, 1), 12);
        assert_eq!(slideshow_stepped(1, -1), 1);
        assert_eq!(slideshow_stepped(120, 1), 120);
        // Off the steps (11, from an older drop-down or the file): the first step goes to a neighbour.
        assert_eq!(slideshow_stepped(11, 1), 12);
        assert_eq!(slideshow_stepped(11, -1), 10);
        assert_eq!(slideshow_stepped(11, 0), 11);
        assert_eq!(slideshow_stepped(11, 3), 20);
    }
}

#[cfg(test)]
mod find_tests {
    use super::Find;

    #[test]
    fn a_section_or_group_finds_its_rows() {
        let find = |q: &str, section: &str, group: &str| {
            let mut f = Find::new(q);
            f.names = (section.to_lowercase(), group.to_lowercase());
            f.matches("Text size", "")
        };
        assert!(find("appearance", "Appearance", "Size"));
        assert!(find("Appear", "Appearance", ""));
        assert!(find("history", "General", "History"));
        assert!(find("general history", "General", "History"));
        assert!(find("size", "", ""));
        // Not from the middle of a name's word, nor half in the label and half in a name.
        assert!(!find("pearance", "Appearance", "Size"));
        assert!(!find("keybinds", "Appearance", "Size"));
    }
}
