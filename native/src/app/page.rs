//! The Settings card, as VEIL's screenshot app has it: a card in the middle of the window over the viewer, which
//! dims behind it as the card fades in and grows from 96 %. A sidebar of sections at the left (General, Appearance,
//! Viewer, Video and audio, Explorer, About, and Looker Pro as a card at its foot: the settings redesign);
//! the picked section's title and a line about it, then its rows in groups under headings, each row a
//! label with a hint under it (wrapped, never cut short) and its control at the right, a hairline between the rows
//! of a group (`Rows::band`). A new section shows at once (no fade since 2026-12-15);
//! the rows scroll on a spring when they don't fit. Every control applies the moment it changes; there is no
//! Save. Escape, the close button, Ctrl+, or a press outside the card puts it away.
//!
//! While it is open every shortcut but Escape and Ctrl+, is off, and the viewer behind takes no input.

use std::time::Instant;

use super::*;
use crate::motion::{self, Ease};
use crate::settings::CACHE_CHOICES;
use crate::store::UpdateStatus;
use crate::theme::{self, ThemeId};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

const SIDEBAR_W: f32 = 210.0;
fn item_h() -> f32 { crate::gfx::tsr(34.0) }
const ROW_H: f32 = 44.0;
const CARD_W: f32 = 800.0;
const CARD_H: f32 = 600.0;
const CARD_MAX_W: f32 = 960.0;
const CARD_MAX_H: f32 = 900.0;
const CARD_SHARE_W: f32 = 0.72;
const CARD_SHARE_H: f32 = 0.85;
/// Which theme a chip picks (its `Hit::ThemeChip` code's high bits): the one in use, or with Match Windows on, the
/// one for when Windows is dark or light.
const CHIPS_ANY: u8 = 0x00;
const CHIPS_DARK: u8 = 0x10;
const CHIPS_LIGHT: u8 = 0x20;
/// With one of the above: the chip picks the Looker View windows' own theme (`Settings::viewer_theme`).
const CHIPS_VIEWER: u8 = 0x40;

/// The theme drawn for the one picked: a Looker Pro theme (`ThemeId::pro`) only with Pro, else Black (the setting
/// is kept, so it comes back with Pro).
pub(super) fn shown_theme(id: ThemeId) -> ThemeId {
    if id.pro() && !crate::licence::pro() { ThemeId::Black } else { id }
}

/// A Looker Pro theme's chip (by its `Hit::ThemeChip` code), or any explorer windows' chip, in free Looker: locked
/// (its tooltip says so).
pub(super) fn locked_chip(code: u8) -> bool {
    !crate::licence::pro() && (code & CHIPS_VIEWER == 0 || ThemeId::PICKER.get((code & 0x0F) as usize).is_some_and(|t| t.pro()))
}
const PANE_LEFT: f32 = 28.0;
const PANE_RIGHT: f32 = 24.0;
/// The pane's head: the section's title and the line under it (`Section::blurb`).
const PANE_HEAD: f32 = 84.0;
/// The head of a section with no line under its title: Looker Pro and About, whose titles are their wordmarks.
const PANE_HEAD_BARE: f32 = 64.0;
/// Where the sidebar's sections start, under its title.
const NAV_TOP: f32 = 100.0;
/// The Looker Pro card at the sidebar's foot.
const PRO_CARD_H: f32 = 52.0;
/// How many releases About shows (its "See every release" opens them all).
const ABOUT_RELEASES: usize = 3;
/// The sections a search looks through, in the sidebar's order (not Looker Pro's page: its cards are what it offers).
const SEARCHED: [Section; 7] = [Section::General, Section::Explorer, Section::Viewer, Section::Appearance, Section::Video, Section::Keybinds, Section::About];
/// A row's label and hint stop this far short of the right edge: the room for its control (a drop-down is 200).
const CONTROL_ROOM: f32 = 224.0;
/// The slideshow stepper's values, in seconds (a stepper, a drop-down before). A value set
/// otherwise steps to its neighbours here.
const SLIDESHOW_STEPS: [u32; 19] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 15, 20, 25, 30, 45, 60, 90, 120];
const WHEEL_STEP: f32 = 160.0;
/// What a Looker Pro setting's star takes before the switch, in free Looker (`locked_switch`).
const LOCKED_W: f32 = 34.0;
/// A locked setting's label and hint, and its switch, dimmed to this.
const LOCKED_DIM: f32 = 0.6;
/// What a locked row comes up to under the pointer.
const LOCKED_HOVER: f32 = 0.8;

const STORE: &str = "ms-windows-store://pdp/?productid=9NV130N4C2GZ";

/// A Looker Pro feature without a switch of its own (`Setting::Showcase`): Explorer's tiles under "Also in Looker
/// Pro", and what Looker Pro's offer calls it.
pub(super) struct Showcased {
    pub label: &'static str,
    pub hint: &'static str,
    pub offer: &'static str,
    /// Its tile's Lucide icon (icons.tsv).
    pub icon: u16,
}

/// Looker Pro's features without a switch of their own, by index; tiles at the foot of Explorer
/// since the settings redesign.
pub(super) const SHOWCASE: [Showcased; 5] = [
    Showcased { label: "Explorer windows", hint: "Ctrl+N, Win+E and Looker's menu open the explorer in a window of its own, with tabs", offer: "Explorer windows", icon: 0xE78B },
    Showcased { label: "Split panes", hint: "Drag a tab to any edge for up to twelve panes, each with its own preview", offer: "More than one pane", icon: 0xF805 },
    Showcased { label: "Every File Explorer view", hint: "List, Tiles, icons and Columns beside Details. Hold Ctrl and scroll to step through them", offer: "File Explorer's views", icon: 0xE8A9 },
    Showcased { label: "Batch rename", hint: "Rename many files at once with find and replace, numbering and dates", offer: "Renaming several files at once", icon: 0xE8AC },
    Showcased { label: "Compress to ZIP or 7z", hint: "Straight from a file's right-click menu, beside Extract", offer: "Compressing files into a zip or 7z", icon: 0xF012 },
];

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
    /// Open files in the preview (Looker Pro: explorer windows only).
    OpenInPreview,
    Checkerboard,
    CheckerboardVideo,
    Backdrop,
    ThemeFollow,
    /// Appearance's Viewer windows' Match Windows (`Settings::viewer_theme`).
    ViewerThemeFollow,
    VideoLoop,
    VideoMuted,
    VideoResume,
    AudioGraph,
    /// Appearance's Looker name beside the icon in an explorer window (`Settings::title_wordmark`).
    TitleWordmark,
    /// Viewer's double-click on a photo (or any file but a video) and on a video: zoom or full screen.
    DblPhoto,
    DblVideo,
    CleanClick,
    Passthrough,
    /// Video and audio's Default subtitle style (`Settings::subtitle_style_default`).
    SubDefault,
    /// Open folders in Looker (`folderhandler.rs`).
    OpenFolders,
    /// The search index (`index.rs`).
    SearchIndex,
    /// Looker Pro's switches: Folder sizes, Windows' right-click items, spring-loaded folders,
    /// Enter searching every folder inside, Space previewing the file under the pointer.
    FolderSizes,
    ShellItems,
    Spring,
    EnterSearch,
    SpacePreview,
    /// A Looker Pro feature shown in Settings for what it is (`SHOWCASE`): locked in free Looker, "Included" with Pro.
    Showcase(u8),
    /// Settings > Looker Pro's "Use Looker Pro" (owners only: off pauses Pro, `licence::set_paused`).
    UsePro,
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
    /// The explorer's own settings (2026-11-22; they were General's Looker Pro group): each Looker Pro's.
    Explorer,
    Viewer,
    Video,
    Appearance,
    /// Looker Pro: what it adds, buying it, its key (app/pro.rs).
    Pro,
    /// Every command's key, changeable (keybinds.rs).
    Keybinds,
    /// The version, updates, the latest changes, links and licences (What's New's latest releases since the
    /// redesign).
    About,
    /// Every release's changes, newest first (`changelog.rs`): About's "See every release", not in the sidebar.
    WhatsNew,
}

impl Section {
    /// The sidebar's sections (the settings redesign, 2026-12-15: Advanced went into General, What's New into
    /// About). Looker Pro last, a card at the sidebar's foot.
    /// Explorer second, Viewer under it.
    pub const ALL: [Section; 8] = [Section::General, Section::Explorer, Section::Viewer, Section::Appearance, Section::Video, Section::Keybinds, Section::About, Section::Pro];

    fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Explorer => "Explorer",
            Section::Viewer => "Viewer",
            Section::Video => "Video and audio",
            Section::Appearance => "Appearance",
            Section::Keybinds => "Keybinds",
            Section::Pro => "Looker Pro",
            Section::About => "About",
            Section::WhatsNew => "What's New",
        }
    }

    /// The line under the section's title.
    fn blurb(self) -> &'static str {
        match self {
            Section::General => "Choose how Looker opens files and what it keeps between sessions.",
            Section::Explorer => "How Looker's own explorer windows open, list and search your files.",
            Section::Viewer => "How photos and other files behave once they're open.",
            Section::Video => "Playback, subtitles and sound for videos and music.",
            Section::Appearance => "Pick a theme and set how large text and controls are.",
            Section::Keybinds => "Each command can have two keys. Click a box and press one, or clear it with the ×.",
            Section::About => "",
            Section::WhatsNew => "Every release's changes, newest first.",
            Section::Pro => "",
        }
    }

    fn icon(self) -> u16 {
        match self {
            Section::General => 0xE713,
            Section::Explorer => 0xE8B7,
            Section::Viewer => 0xE890,
            Section::Video => 0xE714,
            Section::Appearance => 0xE790,
            Section::Keybinds => 0xE765,
            Section::Pro => 0xE734,
            Section::About => 0xE946,
            Section::WhatsNew => 0xE81C,
        }
    }

    /// The sidebar row lit for it: What's New is About's.
    fn nav(self) -> Section {
        if self == Section::WhatsNew { Section::About } else { self }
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
    /// Looker Pro (app/pro.rs): buy it, enter a key, free this PC's slot, the VEIL account page.
    pub const PRO_BUY: u8 = 9;
    pub const PRO_KEY: u8 = 10;
    pub const PRO_DEACTIVATE: u8 = 11;
    pub const PRO_ACCOUNT: u8 = 12;
    /// Advanced: the welcome on the next launch, as on a first one.
    pub const WELCOME_NEXT: u8 = 15;
    /// Advanced: Looker's welcome on the next launch, even with Pro.
    pub const WELCOME_NEXT_FREE: u8 = 16;
    /// Advanced: the welcome set for the next launch, Looker closes and opens again to show it.
    pub const WELCOME_RESTART: u8 = 19;
    /// About: Support (an email to hello@veil.page) and VEIL's lockup (veil.page).
    pub const SUPPORT: u8 = 17;
    pub const VEIL: u8 = 18;
    /// Video and audio: add or remove the user's libdvdcss (copy-protected DVDs, dvdcss.rs).
    pub const DVDCSS_ADD: u8 = 20;
    pub const DVDCSS_REMOVE: u8 = 21;
    /// Keybinds: every one back to its default.
    pub const KEYS_RESET: u8 = 40;
    /// About: every release (What's New), and from there back to About.
    pub const WHATS_NEW: u8 = 22;
    pub const BACK: u8 = 23;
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
    /// Where each row's card was drawn last frame (`Rows::cards`): the one under the pointer lights up.
    pub(super) cards: Vec<D2D_RECT_F>,
    /// What's New's measured cards, for the width and text size they were measured at.
    notes: Option<Notes>,
    /// Keybinds: the command (and which of its two) waiting for a key, and why the last key tried for one was no good.
    pub(super) recording: Option<(Cmd, u8)>,
    pub(super) key_note: Option<(Cmd, String)>,
}

/// What's New's layout: each release's card height and its changes' wrapped heights, measured once for a width,
/// text size and DPI (several hundred releases: measuring them every frame would cost more than drawing).
struct Notes {
    key: (f32, f32, f32, usize),
    cards: Vec<(f32, Vec<f32>)>,
}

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
            cards: Vec::new(),
            recording: None,
            key_note: None,
            notes: None,
            find: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
            find_focus: false,
            find_rect: D2D_RECT_F::default(),
            key_find: crate::ui::TextField::new(crate::textedit::TextEdit::new("")),
            key_find_rect: D2D_RECT_F::default(),
            on_keys: false,
        }
    }

    /// The search box that has (or last had) the keys: Keybinds' own, or the sidebar's.
    pub(super) fn find_field(&mut self) -> &mut crate::ui::TextField {
        if self.on_keys { &mut self.key_find } else { &mut self.find }
    }

    pub(super) fn find_field_rect(&self) -> D2D_RECT_F {
        if self.on_keys { self.key_find_rect } else { self.find_rect }
    }

    /// Keybinds' box shows and filters its rows (no search through every section is on).
    pub(super) fn keys_filtering(&self) -> bool {
        self.mode == Mode::Settings && self.section == Section::Keybinds && !self.searching()
    }

    /// Settings shows a search's results (the sidebar's box has words in it).
    pub fn searching(&self) -> bool {
        self.mode == Mode::Settings && !self.find.edit.text().trim().is_empty()
    }

    /// The Subtitle styles card.
    pub fn styles() -> Page {
        Page { mode: Mode::Styles, ..Page::new(Section::Video) }
    }

    fn max_scroll(&self) -> f32 {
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

/// What the frame kept behind Settings was drawn under (`Gfx::backdrop_kept`): the settings as saved, and the theme in use.
/// A theme pick is saved before `apply_theme` draws one last frame in the old theme for its fade: keyed by the
/// saves alone, that frame was kept, the old colours behind the card for a second.
fn backdrop_keep_key() -> u64 {
    (settings::saves() << 8) | theme::id() as u64
}

/// The double-click drop-downs' choices.
const DBL_ZOOM: &str = "Zoom to 100% and back";
const DBL_FULL: &str = "Full screen";

/// The choices of a drop-down setting, and which is picked.
fn choices(s: &Settings, which: Setting) -> (Vec<String>, usize) {
    let owned = |v: &[&str]| v.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    match which {
        Setting::Wheel => (owned(&["Zoom in and out", "Next and previous file"]), s.wheel_navigates as usize),
        Setting::Backdrop => (
            settings::Backdrop::ALL.iter().map(|b| b.label().to_string()).collect(),
            settings::Backdrop::ALL.iter().position(|b| *b == s.backdrop).unwrap_or(0),
        ),
        Setting::Zoom => (owned(&["The mouse pointer", "The middle of the view"]), s.zoom_center as usize),
        // The folder by its name once one is chosen; picking it again chooses another.
        Setting::StartAt => {
            let folder = s.start_folder.as_deref().map_or_else(|| "A folder you choose\u{2026}".to_string(), crate::explorer::folder_name);
            (vec!["Last used folder".into(), "This PC".into(), folder], settings::StartAt::ALL.iter().position(|a| *a == s.start_at).unwrap_or(0))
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
    /// Each card as drawn, in order, and how lit each is (its hover fade, by the same order last frame).
    pub(super) cards: Vec<D2D_RECT_F>,
    pub(super) lit: Vec<f32>,
    /// The row above, when the next one joins it in a group: where its band ends and its fill (`Rows::band`).
    pub(super) prev: Option<(f32, D2D1_COLOR_F)>,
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
    /// The section's name is still to be drawn above its first match.
    pub(super) head_due: bool,
    pub(super) heads: Vec<(Section, D2D_RECT_F)>,
    pub(super) found: usize,
}

/// Where a row that doesn't match a search is put: far above anything shown.
const LIMBO: f32 = -1.0e6;

impl Find {
    pub(super) fn new(query: &str) -> Find {
        Find { words: query.to_lowercase().split_whitespace().map(str::to_string).collect(), keys: "", head_due: false, heads: Vec::new(), found: 0 }
    }

    /// Every word typed is somewhere in `label`, `hint` or the row's keys.
    fn matches(&self, label: &str, hint: &str) -> bool {
        let hay = format!("{label} {hint} {}", self.keys).to_lowercase();
        self.words.iter().all(|w| hay.contains(w.as_str()))
    }
}

impl Rows {
    /// Searching: only matches are laid out.
    pub(super) fn searching(&self) -> bool {
        self.find.is_some()
    }

    /// More words the next row is found by in a search (Interface size by "zoom", say).
    pub(super) fn keys(&mut self, keys: &'static str) {
        if let Some(f) = &mut self.find {
            f.keys = keys;
        }
    }

    /// A search's results move on to `sec`'s rows: its name heads its first match.
    pub(super) fn begin_section(&mut self, sec: Section) {
        self.end_group();
        self.section = sec;
        if let Some(f) = &mut self.find {
            f.head_due = true;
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
            self.end_group();
            self.y += if self.y - self.top < 0.5 { 0.0 } else { 18.0 };
            let r = rect(self.x, g.snap(self.y), self.w, crate::gfx::tsr(20.0));
            if let Some(f) = &mut self.find {
                f.heads.push((sec, r));
            }
            self.y += crate::gfx::tsr(24.0);
        }
        true
    }

    /// Where a row a search leaves out is put (its control draws there, out of sight).
    fn limbo(&self, h: f32) -> D2D_RECT_F {
        rect(self.x + ROW_CARD_PAD, LIMBO, self.w - ROW_CARD_PAD * 2.0, h.max(40.0))
    }

    /// A row's band in a group (2026-12-15, the settings redesign: rows in a group share one card, a hairline
    /// between them, where each was a card of its own). Rows one under the other join: the band above had its
    /// bottom corners rounded (it might have been the last), so they're filled square now, and this one's top is
    /// square, with the hairline over the seam. Its bottom corners round until a row joins it. The fills are
    /// opaque (the card behind is), so the pieces can overlap. Returns the band; the next row starts at its bottom.
    pub(super) fn band(&mut self, g: &Gfx, h: f32, lit: f32) -> D2D_RECT_F {
        let t = theme::raised();
        let top = g.snap(self.y);
        let h = g.snap(h).max(g.px());
        let card = rect(self.x, top, self.w, h);
        let fill = row_fill(t, lit);
        g.fill_round(card, ROW_CARD_R, fill);
        if let Some((bottom, above)) = self.prev.filter(|(b, _)| (*b - top).abs() < 0.5) {
            // Past the end of a corner's curve (`squircle::REACH`).
            let r = (ROW_CARD_R * crate::squircle::REACH).ceil();
            g.fill(rect(self.x, bottom - r, r, r), above);
            g.fill(rect(self.x + self.w - r, bottom - r, r, r), above);
            g.fill(rect(self.x, top, self.w, r), fill);
            g.fill(rect(self.x, top, self.w, g.px()), row_seam(t));
        }
        self.prev = Some((top + h, fill));
        self.y = top + h;
        card
    }

    /// The group ends: the next row starts a new one.
    pub(super) fn end_group(&mut self) {
        self.prev = None;
    }

    /// A row on an accent-tinted card of its own, an icon on a tile before its label and hint (General's Default
    /// file viewer: the settings redesign). Returns the row as `row` does, for its button.
    pub(super) fn feature(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        if !self.admit(g, label, hint) {
            return self.limbo(56.0);
        }
        // Its height with the icon tile it had (36 DIPs) until 3.1.238.0 (no icon).
        const MIN_H: f32 = 64.0;
        self.end_group();
        let t = theme::raised();
        let inner_w = self.w - ROW_CARD_PAD * 2.0;
        let tw = (inner_w - 150.0).max(160.0);
        let hint_h = g.measure_height(&wide(hint), &g.fonts.caption_wrap, tw).ceil();
        let line = crate::gfx::tsr(19.0);
        let block = line + hint_h;
        let h = g.snap((block + 30.0).max(MIN_H));
        let lit = self.lit.get(self.cards.len()).copied().unwrap_or(0.0);
        let card = rect(self.x, g.snap(self.y), self.w, h);
        g.fill_round(card, ROW_CARD_R, theme::mix(t.sidebar, t.accent, 0.10 + 0.05 * lit));
        let tx = card.left + ROW_CARD_PAD;
        let top = card.top + ((h - block) / 2.0 - 1.0).round();
        g.text(&wide(label), &g.fonts.body, rect(tx, top, tw, line + 1.0), rgb(t.text), Align::Left);
        g.text(&wide(hint), &g.fonts.caption_wrap, rect(tx, top + line, tw, hint_h), rgb(t.label), Align::Left);
        self.cards.push(card);
        self.y = card.bottom;
        rect(card.left + ROW_CARD_PAD, card.top, inner_w, h)
    }

    /// A row with `label` (and a hint under it, if any), its divider below; returns the row rect.
    pub(super) fn row(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        self.row_room(g, label, hint, CONTROL_ROOM, 0.0)
    }

    /// A row whose control is a switch: its text runs nearly to the edge.
    pub(super) fn switch_row(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        self.row_room(g, label, hint, ui::SWITCH_W + 32.0, 0.0)
    }

    /// A Looker Pro setting's row: room for its star (if it has one) before the switch (`App::pro_switch`), its
    /// text dimmed while locked.
    pub(super) fn pro_row(&mut self, g: &Gfx, label: &str, hint: &str, alpha: f32, star: bool) -> D2D_RECT_F {
        self.row_text(g, label, hint, ui::SWITCH_W + 32.0 + if star { LOCKED_W } else { 0.0 }, 0.0, alpha)
    }

    /// A row whose control is a text button.
    pub(super) fn button_row(&mut self, g: &Gfx, label: &str, hint: &str) -> D2D_RECT_F {
        self.row_room(g, label, hint, 168.0, 0.0)
    }

    /// A row with `extra` room under its label for more controls (the divider goes below that). Returns the
    /// label part, as `row` does.
    pub(super) fn row_with(&mut self, g: &Gfx, label: &str, hint: &str, extra: f32) -> D2D_RECT_F {
        self.row_room(g, label, hint, CONTROL_ROOM, extra)
    }

    pub(super) fn row_room(&mut self, g: &Gfx, label: &str, hint: &str, room: f32, extra: f32) -> D2D_RECT_F {
        self.row_text(g, label, hint, room, extra, 1.0)
    }

    /// `row_room` with its label and hint at `alpha` (a locked Looker Pro setting's are dimmed). Each row is a card
    /// of its own (they were split by dividers); the rect returned is inside its padding.
    fn row_text(&mut self, g: &Gfx, label: &str, hint: &str, room: f32, extra: f32, alpha: f32) -> D2D_RECT_F {
        if !self.admit(g, label, hint) {
            return self.limbo(crate::gfx::tsr(ROW_H));
        }
        let t = theme::raised();
        let inner_w = self.w - ROW_CARD_PAD * 2.0;
        // The label and hint run up to the control's room; a long hint wraps and the row grows (they were cut
        // short with an ellipsis at half the width).
        let tw = (inner_w - room).max(160.0);
        let hint_h = if hint.is_empty() { 0.0 } else { g.measure_height(&wide(hint), &g.fonts.caption_wrap, tw).ceil() };
        // The label's line, and the row, grow with the text size.
        let (row_h, line) = (crate::gfx::tsr(ROW_H), crate::gfx::tsr(19.0));
        let block = line + hint_h;
        // No label (the theme tiles under a heading that names them): only the padding above what it holds.
        let h = if label.is_empty() && hint.is_empty() { ROW_CARD_PAD } else if hint.is_empty() { row_h } else { (row_h + 10.0).max(block + 19.0) };
        // Room under the row's own controls (theme chips) stays inside the card, with the card's side padding under
        // it: as far as the label's capitals sit from its top (the Theme card had twice that).
        let card_h = h + if extra > 0.0 { extra + ROW_CARD_PAD } else { 0.0 };
        // In a group a locked row's band is as bright as the others' (it was dimmed a little as a card of its own):
        // its text and switch say it's locked.
        let lit = self.lit.get(self.cards.len()).copied().unwrap_or(0.0);
        let card = self.band(g, card_h, lit);
        self.cards.push(card);
        let r = rect(self.x + ROW_CARD_PAD, card.top, inner_w, h);
        if hint.is_empty() {
            g.text(&wide(label), &g.fonts.body, rect(r.left, r.top, tw, h), gfx::rgba(t.text, alpha), Align::Left);
        } else {
            // The label and hint centred in the row, a DIP high: the room above the label's capitals then matches
            // the room under the hint's baseline (they sat 6 from the top and 13 from the bottom).
            let top = r.top + ((h - block) / 2.0 - 1.0).round();
            g.text(&wide(label), &g.fonts.body, rect(r.left, top, tw, line + 1.0), gfx::rgba(t.text, alpha), Align::Left);
            g.text(&wide(hint), &g.fonts.caption_wrap, rect(r.left, top + line, tw, hint_h), gfx::rgba(t.label, alpha), Align::Left);
        }
        r
    }

    /// A break between groups of rows (a line until each row became a card: room now, as `gap`).
    pub(super) fn divider(&mut self, _g: &Gfx) {
        self.gap();
    }

    /// Room between groups of rows; the next row starts a new group.
    pub(super) fn gap(&mut self) {
        self.end_group();
        if self.searching() {
            return;
        }
        self.y += GROUP_GAP;
    }

    /// A group's heading over its rows. Returns its line (for a link at its right).
    pub(super) fn heading(&mut self, g: &Gfx, text: &str) -> D2D_RECT_F {
        // A search's results are headed by their sections' names instead (`admit`).
        if self.searching() {
            return self.limbo(20.0);
        }
        self.end_group();
        // Room above it, but not at the top of the page (the section's line is above it there).
        self.y += if self.y - self.top < 0.5 { 0.0 } else { 18.0 };
        let r = rect(self.x, self.y, self.w, crate::gfx::tsr(20.0));
        ui::section(g, text, rect(r.left + 2.0, r.top, r.right - r.left - 2.0, r.bottom - r.top));
        self.y += crate::gfx::tsr(24.0);
        r
    }

    /// Wrapped small text in the label colour, under the rows.
    pub(super) fn note(&mut self, g: &Gfx, text: &str) {
        self.end_group();
        if self.searching() {
            return;
        }
        let h = g.measure_height(&wide(text), &g.fonts.caption_wrap, self.w - 4.0).ceil();
        g.text(&wide(text), &g.fonts.caption_wrap, rect(self.x + 2.0, self.y + 10.0, self.w - 4.0, h), rgb(theme::raised().label), Align::Left);
        self.y += h + 14.0;
    }
}

/// A settings row's padding left and right, the room between groups, the corners.
const ROW_CARD_PAD: f32 = 16.0;
const GROUP_GAP: f32 = 14.0;
pub(super) const ROW_CARD_R: f32 = 10.0;

/// A settings row's fill: the Settings card's colour a step toward the text's (lighter on the dark themes, darker on
/// the light ones), opaque so a group's bands can meet and overlap (`Rows::band`; it was a wash with a hairline edge
/// round each row). `lit`: its hover highlight, a step firmer.
fn row_fill(t: &theme::Theme, lit: f32) -> D2D1_COLOR_F {
    let (fill, fill_lit) = if t.dark { (0.05, 0.085) } else { (0.045, 0.07) };
    theme::mix(t.sidebar, t.text, fill + (fill_lit - fill) * lit)
}

/// The hairline between two rows of a group.
fn row_seam(t: &theme::Theme) -> D2D1_COLOR_F {
    theme::mix(t.sidebar, t.text, 0.11)
}

impl App {
    /// Rows down a settings pane from (`x`, `y`), `w` wide, their cards lit by the pointer as they were last drawn
    /// (anywhere over a card, its controls too; not while a menu is open or outside `view`).
    pub(super) fn settings_rows(&mut self, x: f32, w: f32, y: f32, view: D2D_RECT_F, open: bool) -> Rows {
        let (mx, my) = self.mouse;
        let inside = |r: &D2D_RECT_F| mx >= r.left && mx < r.right && my >= r.top && my < r.bottom;
        let cards = self.page.as_ref().map(|p| p.cards.clone()).unwrap_or_default();
        let over = if open && self.menu.is_none() && inside(&view) { cards.iter().position(inside) } else { None };
        let lit = (0..cards.len().min(256)).map(|i| self.fades.hover(Hit::SettingCard(i as u8), over == Some(i))).collect();
        Rows { x, w, y, cards: Vec::new(), lit, prev: None, top: y, section: Section::General, find: None }
    }

    /// After the rows drew: their cards kept for the next frame, and each a hit under the rows' own (added since
    /// `hits_at`), so moving onto or off one redraws.
    pub(super) fn keep_cards(&mut self, rows: &mut Rows, hits_at: usize, open: bool) {
        if open {
            for (i, c) in rows.cards.iter().enumerate().take(256).rev() {
                self.hits.insert(hits_at, Hit::SettingCard(i as u8), *c);
            }
        }
        if let Some(p) = &mut self.page {
            p.cards = std::mem::take(&mut rows.cards);
        }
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
        self.page.as_ref().map(|p| Section::ALL.iter().position(|s| *s == p.section.nav()).unwrap_or(0))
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
        let pro = Section::ALL.iter().position(|s| *s == Section::Pro).unwrap_or(0);
        let shown = |p: &Page| p.open && p.mode == Mode::Settings;
        // Up already on another section: Looker Pro comes across the card on the wave, as from its row.
        if section == Section::Pro && self.page_settled() && self.page.as_ref().is_some_and(|p| shown(p) && p.section != Section::Pro) && self.wave_pro(pro) {
            return;
        }
        let was_pro = self.page.as_ref().is_some_and(|p| shown(p) && p.section == Section::Pro);
        self.open_page_at_now(section);
        // Opened onto Looker Pro: the page swells and lights on its own once the card is in.
        if section == Section::Pro && !was_pro && self.page.as_ref().is_some_and(|p| p.section == Section::Pro) {
            let hit = Hit::PageNav(pro as u8);
            self.start_wave(crate::wave::Kind::Horizontal, super::wave::Layer::Card, rect(0.0, 0.0, 1.0, 1.0), Some(hit), None);
        }
    }

    /// `open_page_at` without the wave (the Looker Pro offer's Get Looker Pro just goes there).
    pub(super) fn open_page_at_quiet(&mut self, section: Section) {
        if self.page.as_ref().is_some_and(|p| p.open && p.mode == Mode::Settings) {
            self.switch_section_now(section);
        } else {
            self.open_page_at_now(section);
        }
    }

    fn open_page_at_now(&mut self, section: Section) {
        self.stop_slideshow();
        // The Updates section asks again unless an answer that needs action is in.
        if matches!(self.update, UpdateStatus::Unknown | UpdateStatus::UpToDate) {
            self.check_updates();
        }
        self.close_menu();
        self.hide_tooltip();
        self.pressed = None;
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
            Section::Viewer => self.page_viewer(g, rows, open),
            Section::Video => self.page_video(g, rows, open),
            Section::Appearance => self.page_appearance(g, rows, open),
            Section::Keybinds => self.page_keybinds(g, rows, shown, open),
            Section::Pro => self.page_pro(g, rows, open),
            Section::About => self.page_about(g, rows, open),
            Section::WhatsNew => self.page_whats_new(g, rows, shown, usize::MAX),
        }
    }

    /// A search's section names over their matches, each with a button that opens the section (and ends the search).
    fn find_heads(&mut self, g: &Gfx, rows: &Rows, open: bool) {
        let Some(f) = &rows.find else { return };
        for &(sec, r) in &f.heads {
            ui::section(g, sec.label(), rect(r.left + 2.0, r.top, r.right - r.left - 2.0, r.bottom - r.top));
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

    /// Gives Keybinds' search box the keys.
    pub(super) fn set_key_find_focus(&mut self) {
        self.focus_find(true, true);
    }

    fn focus_find(&mut self, on: bool, keys: bool) {
        let Some(p) = &mut self.page else { return };
        let keys = on && keys;
        if p.find_focus != on || p.on_keys != keys {
            p.find_focus = on;
            p.on_keys = keys;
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
        self.find_command();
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
        if vk == VK_ESCAPE {
            if self.page.as_mut().is_some_and(|p| !p.find_field().edit.text().is_empty()) {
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
    fn show_section(&mut self, sec: Section) {
        // Picking a section ends a search (its results showed every section's).
        let searched = self.page.as_ref().is_some_and(|p| p.searching());
        if let Some(p) = &mut self.page {
            p.find.edit.clear();
            p.key_find.edit.clear();
            p.find_focus = false;
            p.on_keys = false;
            p.recording = None;
            p.key_note = None;
        }
        // (No wave when Looker Pro's row is clicked: 2026-11-20. It plays when something else opens the page.)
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

    /// The wave from Looker Pro's row (`i` in the sidebar) carrying the card to its page. False when it can't run.
    fn wave_pro(&mut self, i: usize) -> bool {
        let hit = Hit::PageNav(i as u8);
        let Some(source) = self.hits.rect_of(hit) else { return false };
        self.close_menu();
        self.start_wave(crate::wave::Kind::Horizontal, super::wave::Layer::Card, source, Some(hit), Some(super::wave::Then::ProSection))
    }

    /// Settings shows `sec` at once, its rows without their fade in (a wave carries them in).
    pub(super) fn switch_section_now(&mut self, sec: Section) {
        if let Some(p) = &mut self.page {
            p.mode = Mode::Settings;
            p.section = sec;
            p.switched = Instant::now() - std::time::Duration::from_secs(1);
            p.target = 0.0;
            p.pos = 0.0;
            p.vel = 0.0;
        }
        self.invalidate();
    }

    /// The Settings card is all the way in (and taking input).
    pub(super) fn page_settled(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.open && !p.shown.moving(Instant::now()) && p.shown.value(Instant::now())[0] >= 0.999)
    }

    pub(super) fn scroll_page(&mut self, delta: f32) {
        if let Some(p) = &mut self.page {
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
        self.menu = Some((menus::MenuKind::Combo(which), ui::Menu::below(g, entries, r, self.menu_bounds())));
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
        if which == Setting::UsePro {
            self.toggle_use_pro();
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
            Setting::TaskbarIcon if !crate::licence::pro() => {
                self.offer_pro("The folder's icon on the taskbar");
                return;
            }
            Setting::TaskbarIcon => s.taskbar_folder_icon = !s.taskbar_folder_icon,
            Setting::OpenInPreview => s.open_in_preview = !s.open_in_preview,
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
            // Explorer windows' theme is Looker Pro's.
            Setting::ThemeFollow if !crate::licence::pro() => {
                self.offer_pro("A theme of their own for explorer windows");
                return;
            }
            Setting::ThemeFollow => {
                s.theme_follow = !s.theme_follow;
                // The theme in use becomes the pick for its side, so nothing changes until Windows does (VEIL's screenshot app's).
                if s.theme_follow {
                    if s.theme.theme().dark {
                        s.theme_dark = s.theme;
                    } else {
                        s.theme_light = s.theme;
                    }
                    s.follow_windows();
                }
                settings::save(&self.settings);
                self.apply_theme();
                return;
            }
            Setting::ViewerThemeFollow => {
                let vt = &mut s.viewer_theme;
                vt.follow = !vt.follow;
                // As Match Windows does: the theme in use becomes the pick for its side.
                if vt.follow {
                    if vt.theme.theme().dark {
                        vt.dark = vt.theme;
                    } else {
                        vt.light = vt.theme;
                    }
                    s.follow_windows();
                }
                settings::save(&self.settings);
                self.apply_theme();
                return;
            }
            Setting::CleanClick => {
                s.click_hides_ui = !s.click_hides_ui;
                // Off brings the UI back if it's away.
                if !s.click_hides_ui {
                    self.clean_view = false;
                }
            }
            Setting::Passthrough => {
                self.toggle_passthrough();
                return;
            }
            // Pro (app/pro.rs): free Looker can turn them off, not on.
            Setting::OpenFolders => {
                if !crate::licence::pro() {
                    self.offer_pro("Opening folders, drives and Win+E in Looker");
                    return;
                }
                self.toggle_open_folders();
                return;
            }
            Setting::SearchIndex if !crate::licence::pro() => {
                self.offer_pro("The search index");
                return;
            }
            Setting::SearchIndex => {
                s.search_index = !s.search_index;
                crate::index::set_enabled(s.search_index);
                if s.search_index && self.explorer_shown() {
                    crate::index::ensure_started();
                }
            }
            // Looker Pro's: free Looker offers it.
            Setting::FolderSizes | Setting::ShellItems | Setting::Spring | Setting::EnterSearch | Setting::SpacePreview | Setting::Showcase(_) if !crate::licence::pro() => {
                let what = match which {
                    Setting::FolderSizes => "Folder sizes",
                    Setting::ShellItems => "Windows' own items in Looker's menus",
                    Setting::Spring => "Folders that spring open under a drag",
                    Setting::EnterSearch => "Searching every folder inside this one",
                    Setting::SpacePreview => "The Preview Pane",
                    Setting::Showcase(i) => SHOWCASE.get(i as usize).map_or("This", |f| f.offer),
                    _ => "This",
                };
                self.offer_pro(what);
                return;
            }
            Setting::FolderSizes => {
                self.toggle_folder_sizes();
                return;
            }
            Setting::ShellItems => s.shell_menu_items = !s.shell_menu_items,
            Setting::Spring => s.spring_folders = !s.spring_folders,
            Setting::EnterSearch => s.enter_searches = !s.enter_searches,
            Setting::SpacePreview => s.space_previews = !s.space_previews,
            // With Pro it's simply there: nothing to switch.
            Setting::Showcase(_) => return,
            Setting::VideoMuted => s.video_start_muted = !s.video_start_muted,
            Setting::VideoResume => s.video_resume = !s.video_resume,
            Setting::AudioGraph => s.audio_graph = !s.audio_graph,
            Setting::TitleWordmark => s.title_wordmark = !s.title_wordmark,
            _ => {}
        }
        settings::save(&self.settings);
        self.invalidate();
    }

    /// A theme chip was clicked: `code` is its side (`CHIPS_*`) and its place in `ThemeId::PICKER`.
    pub(super) fn pick_theme(&mut self, code: usize) {
        let (side, i) = (code as u8 & 0xF0, code & 0x0F);
        let Some(id) = ThemeId::PICKER.get(i).copied() else { return };
        if id.pro() && !crate::licence::pro() {
            self.offer_pro(&format!("The {} theme", id.label()));
            return;
        }
        if side & CHIPS_VIEWER == 0 && !crate::licence::pro() {
            self.offer_pro("A theme of their own for explorer windows");
            return;
        }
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
        shown_theme(self.settings.window_theme(self.view_only))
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
            link::STORE => {
                if !shell_open(STORE) {
                    shell_open("https://apps.microsoft.com/detail/9NV130N4C2GZ");
                }
            }
            link::UPDATE_NOW => {
                if crate::store::appinstaller_uri().is_some() {
                    self.update = UpdateStatus::Installing;
                    crate::store::install_update(self.hwnd, self.current_path());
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
            link::PRO_BUY | link::PRO_KEY | link::PRO_DEACTIVATE | link::PRO_ACCOUNT => self.pro_link(i),
            link::LOGS => {
                shell_open(&std::env::temp_dir().to_string_lossy());
            }
            link::CLEAR_HISTORY => self.ask_clear_history(),
            link::WHATS_NEW => self.show_section(Section::WhatsNew),
            link::BACK => self.show_section(Section::About),
            link::WELCOME_NEXT => {
                // Not seen: the next launch shows it as a first one does (Looker Pro's pages with Pro).
                self.settings.welcome_seen = 0;
                settings::save(&self.settings);
                self.invalidate();
            }
            link::WELCOME_RESTART => self.restart_looker(),
            link::WELCOME_NEXT_FREE => {
                // Looker's pages on the next launch, even with Pro.
                self.settings.welcome_seen = super::welcome::NEXT_FREE;
                settings::save(&self.settings);
                self.invalidate();
            }
            link::SUPPORT => {
                shell_open("mailto:hello@veil.page");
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
        let body = "Every setting goes back to its default, the recent list and the decode cache are cleared, and the saved window size and position are forgotten.";
        let buttons = vec![ui::DialogButton::serious("Reset", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::Reset, ui::Dialog::new("Reset Looker?".into(), body.into(), buttons, 1, false));
    }

    pub(super) fn reset_app(&mut self) {
        self.settings = Settings::default();
        settings::save(&self.settings);
        self.skip_placement_save = true;
        if let Some(dir) = settings::data_dir() {
            let _ = std::fs::remove_file(dir.join("wallpaper.png"));
        }
        self.viewer.set_budget((self.settings.cache_mb as usize) << 20);
        self.viewer.clear_cache();
        self.viewer.set_sort(self.settings.sort);
        let v = self.settings.default_view();
        self.adopt_view(v);
        self.explorer.resort(self.explorer.look.sort, self.explorer.look.group);
        self.apply_theme();
        self.layout_changed();
        self.show_toast("Looker reset to defaults", false);
    }

    // --- Drawing ------------------------------------------------------------------------------------

    /// Whether this frame can draw what's behind Settings from the copy kept of it (`Gfx::backdrop_kept`), nothing under
    /// the card drawn again: only for the beam's own ticks (`beam_only`), as anything else that asks for a frame may have
    /// changed what's there, which shows sharp behind the card. With the beam going, Settings drew ~40 frames a
    /// second, each the whole window under the card.
    pub(super) fn page_covers(&self, g: &Gfx, beam_only: bool) -> bool {
        let Some(p) = &self.page else { return false };
        beam_only && p.open && p.shown.value(Instant::now())[0] >= 1.0 && g.backdrop_kept(backdrop_keep_key())
    }

    /// Draws the card (and the dim behind it) over everything drawn so far, or over the copy kept of it when `covered`
    /// (`page_covers`). True while something on it moves.
    pub(super) fn draw_page(&mut self, g: &mut Gfx, covered: bool) -> bool {
        let Some(p) = &mut self.page else { return false };
        let now = Instant::now();
        let shown = p.shown.value(now)[0];
        let mut moving = p.shown.moving(now);
        if !p.open && !moving {
            self.page = None;
            return false;
        }
        moving |= p.step_scroll();
        let open = p.open;
        let (w, h) = self.size_dip();
        let window = rect(0.0, 0.0, w, h);
        // Open and still, a copy is kept for the beam's frames after.
        g.lay_backdrop(match () {
            _ if covered => gfx::Backdrop::Kept,
            _ if open && self.dim_full() && self.beam_ticking => gfx::Backdrop::Keep(backdrop_keep_key()),
            _ => gfx::Backdrop::Fresh,
        });
        self.draw_page_dim(g);
        let body = rect(0.0, TITLE_H, w, h - TITLE_H);
        let cw =((body.right - body.left) * CARD_SHARE_W).clamp(CARD_W, CARD_MAX_W).min(body.right - body.left - 32.0).max(480.0);
        let ch = ((body.bottom - body.top) * CARD_SHARE_H).clamp(CARD_H, CARD_MAX_H).min(body.bottom - body.top - 64.0).max(240.0);
        let card = rect(g.snap((w - cw) / 2.0), g.snap(body.top + ((body.bottom - body.top - ch) / 2.0).max(8.0)), cw, ch);
        if open {
            // Modal: the whole window is the card's, and a press outside it puts it away.
            self.hits.add(Hit::PageSurface, window);
            self.hits.add(Hit::PageCard, card);
        }
        let t = theme::raised();
        g.push_fade(shown, 0.96 + 0.04 * shown, (card.left + card.right) / 2.0, (card.top + card.bottom) / 2.0);
        // A step off the page's own colour, not the brighter menu grey.
        ui::modal_card(g, card, t.sidebar, t.divider);
        let side = rect(card.left, card.top, SIDEBAR_W, ch);
        let pane = D2D_RECT_F { left: side.right + 1.0, ..card };
        // The Subtitle styles share the card (a floating panel again, as before 3.1.76.0's
        // full-window page), its styles down the left.
        if self.styles_shown() {
            self.draw_preset_sidebar(g, super::presets::PresetList::SubStyles, side, open);
            moving |= self.draw_styles_content(g, pane, open);
        } else {
            self.draw_page_sidebar(g, side, open);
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
        moving |= self.draw_accent_picker(g, card);
        g.pop_fade();
        moving
    }

    fn draw_page_sidebar(&mut self, g: &Gfx, side: D2D_RECT_F, open: bool) {
        let t = theme::raised();
        g.fill(rect(side.right, side.top + 1.0, g.px(), side.bottom - side.top - 2.0), rgb(t.divider));
        g.text(&wide("Settings"), &g.fonts.page_title, rect(side.left + 22.0, side.top + 18.0, SIDEBAR_W - 34.0, 28.0), rgb(t.text), Align::Left);
        // The search box under the title (the settings redesign, stage 3): a well with the magnifier
        // in it, the accent ring while it has the keys, a clear button once it has words.
        {
            let bx = rect(side.left + 12.0, side.top + 56.0, SIDEBAR_W - 24.0, 32.0);
            let focused = self.find_focused() && self.page.as_ref().is_some_and(|p| !p.on_keys);
            if open {
                self.hits.add(Hit::FindBox, bx);
            }
            let hov = self.state(Hit::FindBox, open).hover;
            g.fill_round(bx, ui::CONTROL_R, ui::field_fill(t, if focused { 0.0 } else { hov }));
            ui::field_ring(g, bx, ui::CONTROL_R, if focused { 1.0 } else { 0.0 });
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
        let current = self.page.as_ref().filter(|p| !p.searching()).map(|p| p.section.nav());
        let mut y = side.top + NAV_TOP;
        let mut beam_animates = false;
        for (i, sec) in Section::ALL.into_iter().enumerate() {
            let pro = sec == Section::Pro;
            // Looker Pro is a card at the sidebar's foot (the settings redesign), saying whether it's
            // on; it was a row of its own under a divider.
            let r = if pro {
                let h = crate::gfx::tsr(PRO_CARD_H);
                rect(side.left + 12.0, g.snap(side.bottom - 12.0 - h), SIDEBAR_W - 24.0, h)
            } else {
                rect(side.left + 12.0, y, SIDEBAR_W - 24.0, item_h())
            };
            let id = Hit::PageNav(i as u8);
            if open {
                self.hits.add(id, r);
            }
            let on = self.fades.get(Hit::PageNavOn(i as u8), current == Some(sec));
            let hov = self.state(id, open).hover;
            let radius = if pro { ROW_CARD_R } else { ui::CONTROL_R };
            if pro {
                // A settings row's fill, lit under the pointer as they are.
                g.fill_round(r, radius, row_fill(t, hov * (1.0 - on)));
            } else if hov > 0.0 && on < 1.0 {
                // The picked section's tile is accent-tinted, as a button that's on; hover a neutral grey.
                g.fill_round(r, radius, ui::ghost_fill(t, hov * (1.0 - on)));
            }
            if on > 0.0 {
                let c = ui::on_fill(t);
                g.fill_round(r, radius, D2D1_COLOR_F { a: c.a * on, ..c });
            }
            let fg = theme::mix(t.label, t.text, on.max(hov));
            if !pro {
                g.text(&[sec.icon()], &g.fonts.body_icons, rect(r.left + 6.0, r.top, 24.0, item_h()), fg, Align::Center);
                g.text(&wide(sec.label()), &g.fonts.body, rect(r.left + 38.0, r.top, r.right - r.left - 42.0, item_h()), fg, Align::Left);
            } else {
                // Looker Pro's card: a rainbow light riding its edge (beam.rs). Not once Pro is on
                // (the tick says it); the page's PRO letters still need the beam's timer.
                beam_animates = if crate::licence::pro() { crate::motion::enabled() && current == Some(Section::Pro) } else { self.beam.draw(g, r, radius, t.dark) };
                let s = super::landing::PRO_STAR_H;
                let mid = (r.top + r.bottom) / 2.0;
                if let Some(bmp) = self.pro_star(g, theme::pro_star(t.dark)) {
                    g.draw_bitmap(&bmp, rect(g.snap(r.left + 14.0), g.snap(mid - s / 2.0), s, s), 1.0);
                }
                let status = if crate::licence::paused() {
                    "Disabled"
                } else if crate::licence::pro() {
                    "Enabled"
                } else {
                    "See what it adds"
                };
                let line = crate::gfx::tsr(17.0);
                let tx = r.left + 24.0 + s;
                let tw = r.right - tx - 30.0;
                g.text(&wide("Looker Pro"), &g.fonts.overline, rect(tx, mid - line, tw, line), rgb(t.text), Align::Left);
                g.text(&wide(status), &g.fonts.caption, rect(tx, mid, tw, line), fg, Align::Left);
                // Looker Pro on: a tick at its right, white (the accent was barely there).
                if crate::licence::pro() {
                    let tick = if t.dark { 0xFFFFFF } else { t.text };
                    g.text(&[0xE73E], &g.fonts.body_icons, rect(r.right - 30.0, r.top, 24.0, r.bottom - r.top), rgb(tick), Align::Center);
                }
                continue;
            }
            // The update waiting, marked where it is.
            if sec == Section::About && self.update == UpdateStatus::Available {
                g.fill_round(rect(r.right - 16.0, r.top + (item_h() - 7.0) / 2.0, 7.0, 7.0), 3.5, rgb(t.accent));
            }
            y += item_h();
        }
        // Not behind other apps: the beam holds still until the window's active again (each tick was a frame).
        self.beam_timer(beam_animates && open && self.active);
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
        let x = pane.left + PANE_LEFT;
        let w = pane.right - pane.left - PANE_LEFT - PANE_RIGHT;
        let head = rect(x, pane.top + 18.0, w, 28.0);
        // Looker Pro's title is its wordmark, PRO lit by the beam (here in the head row beside the
        // close button, as every section's title, not at the top of the scrolling page). It fades with the page.
        if let Some(q) = &query {
            g.push_fade(e, 1.0, 0.0, 0.0);
            g.text(&wide(&format!("Results for \u{201C}{q}\u{201D}")), &g.fonts.page_title, rect(head.left, head.top, head.right - head.left - 40.0, head.bottom - head.top), rgb(t.text), Align::Left);
            g.pop_fade();
        } else if section == Section::Pro {
            if let Some((bmp, mask, share, ink)) = self.pro_head_mark(g) {
                let size = unsafe { bmp.GetPixelSize() };
                let k = 96.0 / g.dpi;
                let (mw, mh) = (size.width as f32 * k, size.height as f32 * k);
                let ink_h = mh * (ink[3] - ink[1]);
                let r = rect(g.snap(x - mw * ink[0]), g.snap((head.top + head.bottom - ink_h) / 2.0 - mh * ink[1]), mw, mh);
                g.push_fade(e, 1.0, 0.0, 0.0);
                self.beam.text_glow(g, r, &mask, share, t.dark);
                g.draw_bitmap(&bmp, r, 1.0);
                self.beam.text_light(g, r, &mask, share, t.dark);
                g.pop_fade();
            }
        } else if section == Section::About {
            // About's title is Looker's wordmark, the same height as Looker Pro's.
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
            let mut title = head;
            // What's New is About's: a back arrow before its title.
            if section == Section::WhatsNew {
                let back = rect(head.left - 6.0, head.top, 28.0, 28.0);
                let id = Hit::PageLink(link::BACK);
                if open {
                    self.hits.add(id, back);
                }
                let st = self.state(id, open);
                let fg = ui::button_frame(g, back, ui::Kind::Subtle, &st);
                g.text(&[0xE72B], &g.fonts.body_icons, back, fg, Align::Center);
                title.left += 28.0;
            }
            g.text(&wide(section.label()), &g.fonts.page_title, title, rgb(t.text), Align::Left);
            g.pop_fade();
        }
        let blurb = if query.is_some() { "" } else { section.blurb() };
        if !blurb.is_empty() {
            g.push_fade(e, 1.0, 0.0, 0.0);
            g.text(&wide(blurb), &g.fonts.caption, rect(x, head.bottom + 2.0, w - 40.0, crate::gfx::tsr(18.0)), rgb(t.label), Align::Left);
            g.pop_fade();
        }
        let close = rect(head.right - 30.0, head.top, 30.0, 28.0);
        if open {
            self.hits.add(Hit::PageClose, close);
        }
        let st = self.state(Hit::PageClose, open);
        let fg = ui::button_frame(g, close, ui::Kind::Subtle, &st);
        g.text(&[0xE8BB], &g.fonts.small_icons, close, fg, Align::Center);

        let view = D2D_RECT_F { left: pane.left, top: pane.top + if query.is_none() && section.blurb().is_empty() { PANE_HEAD_BARE } else { PANE_HEAD }, right: pane.right, bottom: pane.bottom - 12.0 };
        let room = 0.0;
        // The rows run on to the card's bottom edge as they scroll (cut off 12 above it, they ended
        // in a hard line); the scroll range and scrollbar keep `view`, so the last row still ends clear of the edge.
        let shown = D2D_RECT_F { top: view.top - room, bottom: pane.bottom - 1.0, ..view };
        g.push_clip(shown);
        g.push_fade(e, 1.0, 0.0, 0.0);
        let mut rows = self.settings_rows(x, w, view.top - off, D2D_RECT_F { top: view.top, ..shown }, open);
        rows.section = section;
        let hits_at = self.hits.len();
        if let Some(q) = &query {
            rows.find = Some(Find::new(q));
            for sec in SEARCHED {
                rows.begin_section(sec);
                self.section_rows(g, &mut rows, sec, shown, open);
            }
            rows.end_group();
            self.find_heads(g, &rows, open);
            if rows.find.as_ref().is_some_and(|f| f.found == 0) {
                let none = "No settings match. Try fewer letters, or another word for it.";
                g.text(&wide(none), &g.fonts.caption, rect(x + 2.0, rows.y, w - 4.0, crate::gfx::tsr(18.0)), rgb(t.label), Align::Left);
                rows.y += crate::gfx::tsr(18.0);
            }
        } else {
            self.section_rows(g, &mut rows, section, shown, open);
        }
        self.keep_cards(&mut rows, hits_at, open);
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
        let used = rows.y + off - view.top + 16.0;
        let Some(p) = &mut self.page else { return false };
        p.content_h = used;
        p.view_h = view.bottom - view.top;
        // Rows scrolled past the top or bottom fade into the card, as the explorer's sidebar's do,
        // each shade coming in over the first 24 DIPs of scroll. Short of the right edge (the card's corner rounds).
        {
            let max = (used - p.view_h).max(0.0);
            let above = (p.pos / 24.0).clamp(0.0, 1.0);
            let below = ((max - p.pos) / 24.0).clamp(0.0, 1.0);
            let shade = |a: f32| gfx::rgba(t.sidebar, a * 0.92);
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
        // What most people open Settings for, on a card of its own at the top (the settings redesign).
        rows.keys("default app open with photos viewer");
        let r = rows.feature(g, "Default file viewer", "Open files in Looker when you double-click them in File Explorer");
        // The page's main button.
        self.text_button(g, r, "Set as default", Hit::PageLink(link::DEFAULT_APP), ui::Kind::Accent, open);
        // Where windows and tabs open, and what comes back.
        rows.heading(g, "Windows and tabs");
        let folder = self.settings.start_folder.as_ref().filter(|_| self.settings.start_at == settings::StartAt::Folder).map(|f| f.display().to_string());
        rows.keys("start startup launch home this pc win+e new tab folder");
        let r = rows.row(g, "New windows and tabs open to", folder.as_deref().unwrap_or(""));
        self.combo(g, right_part(r, 220.0, 30.0), Setting::StartAt, open);
        rows.keys("restore session tabs panes");
        let r = rows.switch_row(g, "Reopen last used tabs", "");
        self.switch(g, r, Setting::RestoreTabs, self.settings.restore_tabs, open);
        let r = rows.switch_row(g, "Remember window size and position", "");
        self.switch(g, r, Setting::Window, self.settings.remember_window, open);
        rows.heading(g, "Home and history");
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

    /// General's "New windows and tabs open to": the last folder, This PC, or a folder (picked here; picked again
    /// to change it, and left as it was when the picker is cancelled).
    fn choose_start(&mut self, i: usize) {
        let at = settings::StartAt::ALL[i.min(2)];
        if at == settings::StartAt::Folder {
            let Some(f) = self.choose_folder() else { return };
            self.settings.start_folder = Some(f);
        }
        self.settings.start_at = at;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// Asks before `clear_history`.
    pub(super) fn ask_clear_history(&mut self) {
        let body = "Clear the folders you've visited, your recent files and your recent command palette picks? This can't be undone.";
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
        self.clear_recents();
        self.show_toast("History cleared", false);
    }

    /// The explorer's settings (a section of their own, under General), each Looker Pro's. In groups
    /// by what they change since the redesign, no star on each row (nor a badge by the title since
    /// 2026-12-15), and Pro's features with nothing to switch as tiles at the foot.
    fn page_explorer(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Opening folders and files");
        let folders = "Folders, drives and Win+E open in Looker's explorer instead of File Explorer.";
        // Off whatever Windows' setting says without Pro: free Looker hands folders to File Explorer (shellverbs.rs).
        let on = crate::licence::pro() && self.open_folders_on();
        self.pro_switch(g, rows, "Open folders in Looker", folders, Setting::OpenFolders, on, open);
        // Free Looker's windows are all Looker View ones, which open files in their own card anyway.
        if crate::licence::pro() {
            let on = self.settings.open_in_preview;
            self.pro_switch(g, rows, "Open files in the preview", "Double-clicking a photo or video opens it in the preview pane instead of a new window", Setting::OpenInPreview, on, open);
        }
        // Explorer windows only (taskicon.rs), so Looker Pro's.
        let on = self.settings.taskbar_folder_icon;
        self.pro_switch(g, rows, "Folder icon on the taskbar", "", Setting::TaskbarIcon, on, open);
        rows.heading(g, "File list");
        let on = crate::licence::pro() && self.settings.explorer_folder_sizes;
        self.pro_switch(g, rows, "Folder sizes", "", Setting::FolderSizes, on, open);
        let on = crate::licence::pro() && self.settings.spring_folders;
        self.pro_switch(g, rows, "Spring-loaded folders", "Hold a drag over a folder and it opens, so you can drop deeper inside", Setting::Spring, on, open);
        // Explorer's since 3.1.238.0 (2026-12-16; it was Viewer's).
        let on = crate::licence::pro() && self.settings.space_previews;
        self.pro_switch(g, rows, "Space opens the Preview Pane", "", Setting::SpacePreview, on, open);
        rows.heading(g, "Search");
        // What it holds now, once it holds anything.
        let mb = crate::index::bytes() >> 20;
        let held = if mb > 0 { format!(" Now {mb} MB in memory.") } else { String::new() };
        let desc = format!("Looker indexes your drives in the background, so searches are instant.{held}");
        let on = self.settings.search_index;
        self.pro_switch(g, rows, "Search index", &desc, Setting::SearchIndex, on, open);
        let on = crate::licence::pro() && self.settings.enter_searches;
        self.pro_switch(g, rows, "Enter searches every folder inside", "Type in the filter and press Enter to find files anywhere under the folder you're in", Setting::EnterSearch, on, open);
        rows.heading(g, "Right-click menus");
        let on = crate::licence::pro() && self.settings.shell_menu_items;
        self.pro_switch(g, rows, "Windows' items in right-click menus", "Other apps' menu items (7-Zip, your editors, cloud apps) at the end of Looker's own menus", Setting::ShellItems, on, open);
        rows.heading(g, "Also in Looker Pro");
        self.pro_tiles(g, rows, open);
    }

    /// How any file shows (Photos until 3.1.10.0, 2026-11-20: its rows were never photos' alone), the
    /// checkerboards with it (they were Appearance's since 2026-11-13).
    fn page_viewer(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Mouse and zoom");
        rows.keys("scroll ctrl");
        let r = rows.row(g, "Mouse wheel", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::Wheel, open);
        rows.keys("zoom anchor pointer middle centre center double click wheel");
        let r = rows.row(g, "Zoom towards", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::Zoom, open);
        // What a double-click does, photos and videos apart.
        rows.keys("double click fullscreen full screen fit actual size photo document");
        let r = rows.row(g, "Double-click photos and other files", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::DblPhoto, open);
        rows.keys("double click fullscreen full screen fit actual size");
        let r = rows.row(g, "Double-click videos", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::DblVideo, open);
        rows.heading(g, "Viewing");
        let r = rows.switch_row(g, "Hide the interface when you click a photo", "");
        self.switch(g, r, Setting::CleanClick, self.settings.click_hides_ui, open);
        rows.keys("slideshow seconds interval delay");
        let r = rows.row_room(g, "Slideshow speed", "", 144.0, 0.0);
        self.slideshow_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.heading(g, "Transparency");
        let r = rows.switch_row(g, "Checkerboard behind images", "");
        self.switch(g, r, Setting::Checkerboard, self.settings.checkerboard, open);
        let r = rows.switch_row(g, "Checkerboard behind videos", "");
        self.switch(g, r, Setting::CheckerboardVideo, self.settings.checkerboard_video, open);
    }

    fn page_video(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.heading(g, "Playback");
        let r = rows.row(g, "Loop videos shorter than", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::VideoLoop, open);
        let r = rows.switch_row(g, "Start videos muted", "");
        self.switch(g, r, Setting::VideoMuted, self.settings.video_start_muted, open);
        let r = rows.switch_row(g, "Resume long videos", "Videos over 5 minutes open where you stopped watching");
        self.switch(g, r, Setting::VideoResume, self.settings.video_resume, open);
        rows.keys("mouse wheel scroll step sound louder quieter");
        let r = rows.row_room(g, "Scrolling over a video changes the volume by", "", 144.0, 0.0);
        self.volume_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.keys("waveform spectrogram audio music sound graph");
        let r = rows.switch_row(g, "Show the waveform for audio files", "");
        self.switch(g, r, Setting::AudioGraph, self.settings.audio_graph, open);
        rows.heading(g, "Subtitles");
        let r = rows.row(g, "Default subtitle style", "");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::SubDefault, open);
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

    fn page_appearance(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        // Two themes for everyone: explorer windows' (Looker Pro's: locked in free Looker, whose
        // windows are all viewer windows) and viewer windows'. VEIL's screenshot app's each: one theme, or (matching Windows) one for
        // when Windows is dark and one for when it's light.
        rows.heading(g, "Explorer windows");
        rows.keys("theme dark mode light mode folders");
        // A search drops the headings, so its results say which windows each theme row is for (the
        // two sets looked like the same rows twice).
        let which = if rows.searching() { "Explorer windows" } else { "" };
        self.pro_switch(g, rows, "Match Windows Theme", which, Setting::ThemeFollow, self.settings.theme_follow, open);
        if self.settings.theme_follow {
            self.theme_chips(g, rows, "When Windows is dark", CHIPS_DARK, open);
            self.theme_chips(g, rows, "When Windows is light", CHIPS_LIGHT, open);
        } else {
            self.theme_chips(g, rows, "", CHIPS_ANY, open);
        }
        rows.heading(g, "Viewer windows");
        rows.note(g, "Viewer windows are the ones a photo or other file opens in.");
        rows.keys("theme dark mode light mode photo");
        let which = if rows.searching() { "Viewer windows" } else { "" };
        let r = rows.switch_row(g, "Match Windows Theme", which);
        self.switch(g, r, Setting::ViewerThemeFollow, self.settings.viewer_theme.follow, open);
        if self.settings.viewer_theme.follow {
            self.theme_chips(g, rows, "When Windows is dark", CHIPS_VIEWER | CHIPS_DARK, open);
            self.theme_chips(g, rows, "When Windows is light", CHIPS_VIEWER | CHIPS_LIGHT, open);
        } else {
            self.theme_chips(g, rows, "", CHIPS_VIEWER | CHIPS_ANY, open);
        }
        // No accent choice in Looker Explorer: Blue always (settings.rs).
        rows.heading(g, "Size and backdrop");
        rows.keys("font bigger smaller larger zoom scale");
        let r = rows.row_room(g, "Text size", "", 144.0, 0.0);
        self.text_size_stepper(g, right_part(r, 120.0, 30.0), open);
        rows.keys("bigger smaller larger zoom scale dpi");
        let r = rows.row_room(g, "Interface size", "", 144.0, 0.0);
        self.ui_scale_stepper(g, right_part(r, 120.0, 30.0), open);
        // A switch since 3.1.41.0: Acrylic was the drop-down's only choice besides Off.
        rows.keys("transparency transparent blur backdrop mica");
        let r = rows.switch_row(g, "Acrylic background", "");
        self.switch(g, r, Setting::Backdrop, self.settings.backdrop == settings::Backdrop::Acrylic, open);
        // Off by default: the icon alone at an explorer window's top left.
        rows.keys("wordmark logo name title bar");
        let r = rows.switch_row(g, "Show the Looker name in the title bar", "");
        self.switch(g, r, Setting::TitleWordmark, self.settings.title_wordmark, open);
    }

    /// A row of theme chips under `label`: the dark themes (`CHIPS_DARK`), the light ones, or all (`CHIPS_ANY`),
    /// each ticked as the theme for that side; with `CHIPS_VIEWER`, the viewer windows' own theme's.
    fn theme_chips(&mut self, g: &Gfx, rows: &mut Rows, label: &str, code: u8, open: bool) {
        let (side, viewer) = (code & !CHIPS_VIEWER, code & CHIPS_VIEWER != 0);
        // A small picture of the window in the theme (the settings redesign, stage 4, 2026-12-15; square tiles
        // of its colour before): two lines of text at the top left, its name at the bottom left in its own text colour
        // (no sidebar strip). Up to 124 DIPs wide, smaller (to 96) so a side's tiles fit one line, wrapping past that. Looker Pro's
        // (Midnight, Grey) carry Pro's star; in free Looker they're dimmed and offer Pro.
        const GAP: f32 = 10.0;
        let tiles: Vec<(usize, ThemeId)> = ThemeId::PICKER
            .into_iter()
            .enumerate()
            .filter(|(_, id)| !((side == CHIPS_DARK && !id.theme().dark) || (side == CHIPS_LIGHT && id.theme().dark)))
            .collect();
        let inner_w = rows.w - ROW_CARD_PAD * 2.0;
        let n = tiles.len().max(1) as f32;
        let w = ((inner_w - GAP * (n - 1.0)) / n).floor().clamp(96.0, 124.0);
        let th = (w * 0.68).round();
        let per = (((inner_w + GAP) / (w + GAP)).floor() as usize).max(1);
        let lines = tiles.len().div_ceil(per).max(1);
        // In a search the tiles are found by the themes' names, under a label saying which windows they're for (the
        // headings that say it are left out of a search's results).
        let which = if viewer { "Viewer windows" } else { "Explorer windows" };
        let label = match label {
            _ if !rows.searching() => label.to_string(),
            "" => format!("{which}' theme"),
            _ => format!("{which} {}", label.to_lowercase().replacen("windows", "Windows", 1)),
        };
        let label = label.as_str();
        rows.keys("theme dark light midnight grey gray darkroom paper colours");
        let r = rows.row_with(g, label, "", lines as f32 * (th + GAP) - GAP);
        let (s, vt) = (&self.settings, &self.settings.viewer_theme);
        let chosen = shown_theme(match (viewer, side) {
            (false, CHIPS_DARK) => s.theme_dark,
            (false, CHIPS_LIGHT) => s.theme_light,
            (false, _) => s.theme,
            (true, CHIPS_DARK) => vt.dark,
            (true, CHIPS_LIGHT) => vt.light,
            (true, _) => vt.theme,
        });
        let pro = crate::licence::pro();
        for (k, &(i, id)) in tiles.iter().enumerate() {
            let c = rect(r.left + (k % per) as f32 * (w + GAP), r.bottom + (k / per) as f32 * (th + GAP), w, th);
            let hit = Hit::ThemeChip(code | i as u8);
            if open {
                self.hits.add(hit, c);
            }
            self.a11y_mark(hit, super::a11y::Mark::Selected(chosen == id));
            let st = self.state(hit, open);
            let locked = (id.pro() || !viewer) && !pro;
            let dim = if locked { LOCKED_DIM + (LOCKED_HOVER - LOCKED_DIM) * st.hover } else { 1.0 };
            let (own, card) = (id.theme(), theme::raised());
            // The edge is a fill under the tile's (a stroke over it came out jagged on the corners): the accent, 2
            // DIPs, for the one in use; else a pixel of the controls' line, firmer under the pointer.
            let c = rect(g.snap(c.left), g.snap(c.top), w, th);
            let picked = chosen == id;
            let bw = if picked { 2.0 } else { g.px() };
            let edge = if picked { rgb(card.accent) } else { theme::mix(card.divider, card.label, 0.6 * st.hover) };
            if locked {
                g.push_fade(dim, 1.0, 0.0, 0.0);
            }
            g.fill_round(c, ROW_CARD_R, edge);
            let inner = rect(c.left + bw, c.top + bw, w - 2.0 * bw, th - 2.0 * bw);
            let radius = ROW_CARD_R - bw;
            g.fill_round(inner, radius, rgb(own.content));
            // Two lines of text at the top left.
            let bar = theme::mix(own.content, own.text, if own.dark { 0.2 } else { 0.14 });
            let bx = c.left + 10.0;
            g.fill_round(rect(bx, inner.top + 12.0, (w * 0.48).round(), 6.0), 3.0, bar);
            g.fill_round(rect(bx, inner.top + 24.0, (w * 0.34).round(), 6.0), 3.0, bar);
            // Hovered: a wash of the theme's own text colour over the tile, so it shows on dark and light tiles alike.
            if st.hover > 0.0 {
                g.fill_round(inner, radius, gfx::rgba(own.text, 0.1 * st.hover));
            }
            // The name on the tile's bottom, as far from it as from the left edge.
            let name = wide(id.label());
            let nh = g.measure_height(&name, &g.fonts.body, w).ceil();
            g.text(&name, &g.fonts.body, rect(bx, c.bottom - 7.0 - nh, c.right - bx - 4.0, nh), rgb(own.text), Align::Left);
            if locked {
                g.pop_fade();
            }
            if id.pro() {
                let s = super::landing::PRO_STAR_H;
                let star = rect(g.snap(c.right - 9.0 - s), g.snap(c.top + 9.0), s, s);
                if let Some(bmp) = self.pro_star(g, theme::pro_star(own.dark)) {
                    g.draw_bitmap(&bmp, star, 1.0);
                }
            }
        }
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
        rows.keys("updates");
        let r = rows.row(g, &format!("Version {} \u{00B7} {}", env!("LOOKER_VERSION"), std::env::consts::ARCH), status);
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

    fn page_about(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        // The wordmark is the head row's title (`draw_page_content`), as Looker Pro's is.
        self.page_updates(g, rows, open);
        // What's New's latest releases, every one a click away (it was a section of its own until the settings
        // redesign).
        // Not in a search (its rows are settings, not news).
        if !rows.searching() {
            let head = rows.heading(g, "What's New");
            self.heading_link(g, head, "See every release", Hit::PageLink(link::WHATS_NEW), open);
            let all = D2D_RECT_F { left: f32::MIN, top: f32::MIN, right: f32::MAX, bottom: f32::MAX };
            self.page_whats_new(g, rows, all, ABOUT_RELEASES);
        }
        rows.heading(g, "Help and links");
        let r = rows.button_row(g, "Support", "Questions, problems or ideas: email hello@veil.page");
        self.text_button(g, r, "Email", Hit::PageLink(link::SUPPORT), ui::Kind::Standard, open);
        let r = rows.button_row(g, "Microsoft Store", "Rate Looker, or install it on another PC");
        self.text_button(g, r, "Open Store", Hit::PageLink(link::STORE), ui::Kind::Standard, open);
        let r = rows.button_row(g, "Open-source licences", "");
        self.text_button(g, r, "View licences", Hit::PageLink(link::LICENCES), ui::Kind::Standard, open);
        // Every component Build-Codecs ships (its codecs\licenses folder), with the font (2026-11-13).
        rows.note(g, "Inter (SIL Open Font License); Lucide (ISC) for the icons; libheif, libde265, dav1d and libavif for HEIC and AVIF; LibRaw, Little CMS and JasPer for camera RAW; FFmpeg, mpg123, libogg, libvorbis and liblc3 for video and sound; libass, FreeType, HarfBuzz, FriBidi, libaribcaption and libzvbi for subtitles; libopenmpt, FluidSynth and the GeneralUser GS sound bank for music files; libarchive, zlib, bzip2, liblzma, LZ4 and Zstandard for archives; libraries.dev's border-beam and distortion-waves (MIT, Jakub Antalik) for the beam and the wave. Portions of this software are copyright \u{00A9} The FreeType Project (www.freetype.org).");
        // Advanced's rows (a section of its own until the redesign; General's, then About's).
        rows.heading(g, "Memory and troubleshooting");
        rows.keys("cache ram");
        let r = rows.row(g, "Memory for photos", "Keeps photos you've opened ready, so going back is instant");
        self.combo(g, right_part(r, 200.0, 30.0), Setting::Cache, open);
        let r = rows.button_row(g, "Logs", "Helpful when reporting a problem. For support, email hello@veil.page");
        self.text_button(g, r, "Open folder", Hit::PageLink(link::LOGS), ui::Kind::Standard, open);
        // On the next launch (to test a first launch), as on a first one: Looker Pro's pages with
        // Pro, Looker's without; once set, the button restarts Looker to show it now
        // (`link::WELCOME_RESTART`).
        let pending = self.settings.welcome_seen & super::welcome::SEEN_FREE == 0;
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

    /// A small text button at the right of a group's heading line (`Rows::heading`).
    pub(super) fn heading_link(&mut self, g: &Gfx, head: D2D_RECT_F, label: &str, id: Hit, open: bool) {
        let h = 24.0;
        let bw = (g.measure(&wide(label), &g.fonts.body) + 20.0).ceil();
        let b = rect(g.snap(head.right - bw), g.snap((head.top + head.bottom - h) / 2.0), bw, h);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        let fg = ui::button_frame(g, b, ui::Kind::Subtle, &st);
        g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
    }

    /// The newest `limit` releases' changes, one group, a band each: the version and its date on top, the changes
    /// under it (every release on What's New, the latest few on About). Measured once (`Notes`); only the bands
    /// inside `view` are drawn.
    fn page_whats_new(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, limit: usize) {
        const PAD_Y: f32 = 13.0;
        const BULLET_W: f32 = 14.0;
        const CHANGE_GAP: f32 = 5.0;
        let t = theme::raised();
        let all = crate::changelog::releases();
        let releases = &all[..limit.min(all.len())];
        let inner = rows.w - ROW_CARD_PAD * 2.0;
        let text_w = (inner - BULLET_W).max(80.0);
        let head_h = crate::gfx::tsr(19.0);
        let key = (rows.w, crate::gfx::tsr(100.0), g.dpi, releases.len());
        let Some(p) = &mut self.page else { return };
        if p.notes.as_ref().is_none_or(|n| n.key != key) {
            let cards = releases
                .iter()
                .map(|r| {
                    let lines: Vec<f32> = r.changes.iter().map(|c| g.measure_height_once(&wide(c), &g.fonts.caption_wrap, text_w).ceil()).collect();
                    let h = PAD_Y * 2.0 + head_h + 4.0 + lines.iter().sum::<f32>() + CHANGE_GAP * lines.len().saturating_sub(1) as f32;
                    (h, lines)
                })
                .collect();
            p.notes = Some(Notes { key, cards });
        }
        let Some(notes) = &p.notes else { return };
        rows.end_group();
        for (r, (h, lines)) in releases.iter().zip(&notes.cards) {
            let h = g.snap(*h);
            if rows.y + h < view.top || rows.y > view.bottom {
                // Out of sight: its band isn't drawn, and the next one drawn starts its own (out of sight too).
                rows.end_group();
                rows.y = g.snap(rows.y) + h;
                continue;
            }
            let card = rows.band(g, h, 0.0);
            let x = rows.x + ROW_CARD_PAD;
            let top = card.top + PAD_Y;
            g.text(&wide(r.version), &g.fonts.body, rect(x, top, inner * 0.5, head_h), rgb(t.text), Align::Left);
            g.text(&wide(&r.date), &g.fonts.caption, rect(x + inner * 0.5, top, inner * 0.5, head_h), rgb(t.label), Align::Right);
            let mut ly = top + head_h + 4.0;
            for (c, lh) in r.changes.iter().zip(lines) {
                if ly + lh >= view.top && ly <= view.bottom {
                    g.text(&[0x2022], &g.fonts.caption_wrap, rect(x + 2.0, ly, BULLET_W, *lh), rgb(t.label), Align::Left);
                    g.text(&wide(c), &g.fonts.caption_wrap, rect(x + BULLET_W, ly, text_w, *lh), rgb(t.text), Align::Left);
                }
                ly += lh + CHANGE_GAP;
            }
        }
        rows.end_group();
    }

    /// The text size: VEIL Transient's stepper, − 100% +, in 5 % steps (the menus' Height stepper, at a row's size).
    fn text_size_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
        let (lo, hi, _) = settings::TEXT_SCALES;
        let v = self.settings.text_scale;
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
        ui::stepper(g, b, &format!("{:.0}%", v * 100.0), can, hot);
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

    /// The interface size: − 100% +, in 5 % steps, as the text size's stepper.
    fn ui_scale_stepper(&mut self, g: &Gfx, b: D2D_RECT_F, open: bool) {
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
    }

    /// The interface size set: the window drawn at the new DPI at once (the layout and the photo's fit follow).
    fn set_ui_scale(&mut self, v: f32) {
        let (lo, hi, _) = settings::UI_SCALES;
        let v = (v.clamp(lo, hi) * 100.0).round() / 100.0;
        if v == self.settings.ui_scale {
            return;
        }
        self.settings.ui_scale = v;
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

    /// The stepper's number dragged to `x`: a step for every 6 DIPs from where the press began.
    pub(super) fn text_size_drag_to(&mut self, x: f32) {
        let Some((x0, v0)) = self.text_size_drag else { return };
        let (lo, hi, step) = settings::TEXT_SCALES;
        let v = ((v0 + ((x - x0) / 6.0).round() * step).clamp(lo, hi) * 100.0).round() / 100.0;
        if v != self.settings.text_scale {
            self.settings.text_scale = v;
            self.invalidate();
        }
    }

    /// The stepper's − (0) or +: a step smaller or bigger. The fonts ease to it.
    pub(super) fn text_size_step(&mut self, k: u8) {
        let (lo, hi, step) = settings::TEXT_SCALES;
        let v = self.settings.text_scale + if k == 0 { -step } else { step };
        self.settings.text_scale = ((v.clamp(lo, hi)) * 100.0).round() / 100.0;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// A drop-down at `r` for a setting.
    pub(super) fn combo(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, open: bool) {
        let id = Hit::Combo(which);
        if open {
            self.hits.add(id, r);
        }
        let st = self.state(id, open);
        let menu_open = matches!(&self.menu, Some((menus::MenuKind::Combo(c), _)) if *c == which);
        let (items, sel) = self.choices_for(which);
        ui::dropdown(g, r, items.get(sel).map_or("", String::as_str), &st, menu_open);
    }

    /// A switch at the right of row `r`; the whole row toggles it.
    pub(super) fn switch(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, on: bool, open: bool) {
        let id = Hit::Toggle(which);
        if open {
            self.hits.add(id, r);
        }
        self.a11y_mark(id, super::a11y::Mark::Toggle(on));
        let st = self.state(id, open);
        let k = self.fades.get(Hit::ToggleAnim(which), on);
        let press = self.fades.get(Hit::TogglePress(which), st.pressed);
        ui::toggle_switch(g, right_part(r, ui::SWITCH_W, ui::SWITCH_H), k, &st, press);
    }

    /// `switch` for Looker Pro's own switches (its settings with Pro on, Use Looker Pro): in the Looker Pro button's
    /// beam colours, not the accent.
    pub(super) fn beam_switch(&mut self, g: &Gfx, r: D2D_RECT_F, which: Setting, on: bool, open: bool) {
        let id = Hit::Toggle(which);
        if open {
            self.hits.add(id, r);
        }
        self.a11y_mark(id, super::a11y::Mark::Toggle(on));
        let st = self.state(id, open);
        let k = self.fades.get(Hit::ToggleAnim(which), on);
        let stops = super::beam::Beam::switch_stops(theme::t().dark);
        let press = self.fades.get(Hit::TogglePress(which), st.pressed);
        ui::pro_toggle_switch(g, right_part(r, ui::SWITCH_W, ui::SWITCH_H), k, &st, press, &stops);
    }

    /// A Looker Pro setting's row: Pro's star before its switch (the Looker Pro section's
    /// outline, in the accent), with Pro or without. On Explorer there's no star (the settings redesign,
    /// 2026-12-15: every row there is Pro's). In free Looker it's locked: the switch
    /// off and faded, the text dimmed, and the row offers Pro (`toggle_setting`).
    pub(super) fn pro_switch(&mut self, g: &Gfx, rows: &mut Rows, label: &str, hint: &str, which: Setting, on: bool, open: bool) {
        let locked = !crate::licence::pro();
        let star = rows.section != Section::Explorer;
        // Locked, the whole row lights up under the pointer: its text, switch and star come up from
        // dimmed. Read before the row draws (the hover is last frame's, as every control's).
        let hov = if locked { self.state(Hit::Toggle(which), open).hover.max(self.state(Hit::ProStar(which), open).hover) } else { 0.0 };
        // Up to `LOCKED_HOVER`, not full (full read as too bright).
        let dim = LOCKED_DIM + (LOCKED_HOVER - LOCKED_DIM) * hov;
        let r = rows.pro_row(g, label, hint, if locked { dim } else { 1.0 }, star);
        let sw = right_part(r, ui::SWITCH_W, ui::SWITCH_H);
        if locked {
            let id = Hit::Toggle(which);
            if open {
                self.hits.add(id, r);
            }
            self.a11y_mark(id, super::a11y::Mark::Toggle(false));
            g.push_fade(dim, 1.0, 0.0, 0.0);
            ui::locked_switch(g, sw, hov);
            g.pop_fade();
        } else {
            self.beam_switch(g, r, which, on, open);
        }
        if !star {
            return;
        }
        let t = theme::raised();
        let s = super::landing::PRO_STAR_H;
        let star = rect(g.snap(sw.left - 29.0), g.snap((r.top + r.bottom - s) / 2.0), s, s);
        // Its own hit over the row's, for the tooltip ("Requires Looker Pro"); a click does what the row's does.
        if open {
            self.hits.add(Hit::ProStar(which), rect(star.left - 4.0, star.top - 4.0, s + 8.0, s + 8.0));
        }
        let Some(bmp) = self.pro_star(g, theme::pro_star(t.dark)) else { return };
        // Plain, no beam light along its edge.
        g.draw_bitmap(&bmp, star, 1.0);
        // Hovered (locked): the star a step lighter too.
        if hov > 0.0 {
            if let Some(b) = self.pro_star(g, theme::pro_star_hover(t.dark)) {
                g.draw_bitmap(&b, star, hov);
            }
        }
    }

    /// Looker Pro's features with nothing to switch (`SHOWCASE`) as tiles, three to a line where their names fit
    /// (the settings redesign, 2026-12-15: they were rows with a tick where a switch would be, which read as
    /// switches that didn't work). Each is a card of the page's, so it lights under the pointer; in free Looker its
    /// text is dimmed as a locked row's and a click offers Pro (`toggle_setting`).
    fn pro_tiles(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        const GAP: f32 = 10.0;
        const PAD: f32 = 14.0;
        const ICON: f32 = 30.0;
        rows.end_group();
        let t = theme::raised();
        let locked = !crate::licence::pro();
        let pro = theme::pro_star(t.dark);
        let widest = SHOWCASE.iter().map(|f| g.measure(&wide(f.label), &g.fonts.body)).fold(0.0, f32::max);
        let cols = if (rows.w - GAP * 2.0) / 3.0 - PAD * 2.0 >= widest { 3 } else { 2 };
        let tw = ((rows.w - GAP * (cols as f32 - 1.0)) / cols as f32).floor();
        let inner = tw - PAD * 2.0;
        let line = crate::gfx::tsr(19.0);
        let hint_h: Vec<f32> = SHOWCASE.iter().map(|f| g.measure_height(&wide(f.hint), &g.fonts.caption_wrap, inner).ceil()).collect();
        // A search shows the tiles it finds (the first making room for Explorer's name above them).
        let tiles: Vec<usize> = (0..SHOWCASE.len()).filter(|&i| rows.find.as_ref().is_none_or(|f| f.matches(SHOWCASE[i].label, SHOWCASE[i].hint))).collect();
        if tiles.is_empty() {
            return;
        }
        if rows.searching() {
            let first = &SHOWCASE[tiles[0]];
            rows.admit(g, first.label, first.hint);
            if let Some(f) = &mut rows.find {
                f.found += tiles.len() - 1;
            }
        }
        for chunk in tiles.chunks(cols) {
            let h = g.snap(PAD + ICON + 10.0 + line + chunk.iter().map(|&i| hint_h[i]).fold(0.0, f32::max) + PAD - 2.0);
            let top = g.snap(rows.y);
            for (j, &i) in chunk.iter().enumerate() {
                let f = &SHOWCASE[i];
                let which = Setting::Showcase(i as u8);
                let card = rect(g.snap(rows.x + (tw + GAP) * j as f32), top, tw, h);
                let lit = rows.lit.get(rows.cards.len()).copied().unwrap_or(0.0);
                rows.cards.push(card);
                g.fill_round(card, ROW_CARD_R, row_fill(t, lit));
                let alpha = if locked {
                    let id = Hit::Toggle(which);
                    if open {
                        self.hits.add(id, card);
                    }
                    self.a11y_mark(id, super::a11y::Mark::Toggle(false));
                    LOCKED_DIM + (LOCKED_HOVER - LOCKED_DIM) * self.state(id, open).hover
                } else {
                    1.0
                };
                let icon = rect(card.left + PAD, card.top + PAD, ICON, ICON);
                g.fill_round(icon, ui::CONTROL_R, theme::mix(t.sidebar, pro, if t.dark { 0.16 } else { 0.12 }));
                g.text(&[f.icon], &g.fonts.icons, icon, gfx::rgba(pro, alpha), Align::Center);
                let ty = icon.bottom + 10.0;
                g.text(&wide(f.label), &g.fonts.body, rect(icon.left, ty, inner, line + 1.0), gfx::rgba(t.text, alpha), Align::Left);
                g.text(&wide(f.hint), &g.fonts.caption_wrap, rect(icon.left, ty + line, inner, hint_h[i]), gfx::rgba(t.label, alpha), Align::Left);
            }
            rows.y = top + h + GAP;
        }
        rows.y -= GAP;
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
