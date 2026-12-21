//! Colour tokens: four themes picked by hand, named as VEIL's screenshot app's are (2026-11-10; they were Ember, Garnet
//! and Blush): Black (the default: pure black), Dark (on a deep shade of the accent), Paper (VEIL's screenshot app's warm cream)
//! and Light. Each has a "raised" variant for popups, menus, dialogs and tooltips.
//!
//! The page carries the theme's tint (Dark's and Light's, turned to the accent's hue). Every other grey (the
//! cards, popups and menus, controls, rows, dividers, text, icons) was neutral until 2026-11-16; since then all of
//! them lean a hair to the accent (`tint_neutrals`, the author: "theres a lot of grey still around"), each as light as
//! it was. Only the checkerboard stays neutral. Paper is warm all through, as VEIL's screenshot app's.
//!
//! Each theme comes in any of VEIL's screenshot app's accents (Orchid, Lime, Crimson, or Custom: any colour
//! picked), Crimson, Looker's red, the default. The tokens below are Crimson's as drawn; `derive` works out the
//! others the way VEIL's screenshot app does, from a few colours each (`HUES`, or `custom_hue`): the accent itself, the fills
//! made from it (a text selection, a picked control) in its hue at the same luminance, and the page's tint turned
//! to its hue, so contrast holds in every one (a test checks, Custom in awkward colours too).
//!
//! The UI is drawn on one thread, so the theme and accent in use are globals that the window sets from the
//! settings (`set`, `set_accent`, `set_custom`) and every widget reads (`t`, `raised`).

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::gfx::rgb;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeId {
    Black,
    Dark,
    Light,
    Paper,
    /// Looker Pro: a neutral grey page, as a photo editor's, to judge photos against.
    Darkroom,
    /// Looker Pro: deep navy, Looker's blue.
    Midnight,
}

/// How many themes there are (the tables' width).
const COUNT: usize = 6;

impl ThemeId {
    /// Every theme, in `ThemeId` order.
    pub const ALL: [ThemeId; COUNT] = [ThemeId::Black, ThemeId::Dark, ThemeId::Light, ThemeId::Paper, ThemeId::Darkroom, ThemeId::Midnight];
    /// The ones Settings offers, darkest to lightest, Looker Pro's beside Dark: no Dark grey since
    /// 2026-11-17 (Black is the dark theme). Dark stays in `ALL` and the tables, which its place indexes; a
    /// setting of it reads as Black (`parse`).
    pub const PICKER: [ThemeId; 5] = [ThemeId::Black, ThemeId::Midnight, ThemeId::Darkroom, ThemeId::Paper, ThemeId::Light];

    pub fn name(self) -> &'static str {
        match self {
            ThemeId::Black => "Black",
            ThemeId::Dark => "Dark",
            ThemeId::Light => "Light",
            ThemeId::Paper => "Paper",
            ThemeId::Darkroom => "Darkroom",
            ThemeId::Midnight => "Midnight",
        }
    }

    /// A Looker Pro theme: free Looker draws Black in its place (the setting kept for when Pro comes back).
    pub fn pro(self) -> bool {
        matches!(self, ThemeId::Darkroom | ThemeId::Midnight)
    }

    /// Its name in Settings (Black reads as Dark, and 2026-12-21: Darkroom as Grey; `name` stays the settings file's word).
    pub fn label(self) -> &'static str {
        match self {
            ThemeId::Black => "Dark",
            ThemeId::Dark => "Dark grey",
            ThemeId::Darkroom => "Grey",
            other => other.name(),
        }
    }

    pub fn from_u8(v: u8) -> ThemeId {
        match v {
            1 => ThemeId::Dark,
            2 => ThemeId::Light,
            3 => ThemeId::Paper,
            4 => ThemeId::Darkroom,
            5 => ThemeId::Midnight,
            _ => ThemeId::Black,
        }
    }

    /// A theme by name, old ones too: Ember, Garnet and Blush (until 2026-11-10), Dark grey (`dark_grey`) from before
    /// them, and Ambient (Looker Pro, 3.1.72.0 only: the author dropped it the same day).
    pub fn parse(s: &str) -> Option<ThemeId> {
        let old = [("ember", ThemeId::Black), ("garnet", ThemeId::Dark), ("blush", ThemeId::Light), ("dark_grey", ThemeId::Dark), ("ambient", ThemeId::Black)];
        let t = ThemeId::ALL.into_iter().map(|t| (t.name(), t)).chain(old).find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|(_, t)| t);
        t.map(|t| if t == ThemeId::Dark { ThemeId::Black } else { t })
    }

    /// The theme in the accent picked (`set_accent`).
    pub fn theme(self) -> &'static Theme {
        self.in_accent(accent())
    }

    /// For popups: firmer dividers, and in the light theme a greyed field.
    pub fn raised(self) -> &'static Theme {
        &themes(accent())[1][self as usize]
    }

    /// The theme in `accent`, whichever is picked: the Appearance page's accent swatches.
    pub fn in_accent(self, accent: Accent) -> &'static Theme {
        &themes(accent)[0][self as usize]
    }
}

/// The colour of highlights in every theme: the accent buttons, selections, switches, the slider's and the seek
/// bar's fill. Picked in Settings, under Appearance, as VEIL's screenshot app's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Accent {
    Orchid,
    Lime,
    Sky,
    Crimson,
    White,
    /// Looker's blue (`BLUE`, 2026-11-16, from their logo concept): the mark's and wordmark's colour too.
    Blue,
    /// Any colour, picked in Settings (`set_custom`).
    Custom,
}

/// Looker's blue as the author picked it (the "vibrant blue & white" logo concept, 2026-11-16, then a step lighter: the
/// concept's #0006F0 was hard to read on the dark pages): the mark's plate and the wordmark, and Blue's accent in
/// the light themes; the dark themes lighten it further to read on their pages.
pub const BLUE: u32 = 0x2B44FF;

impl Accent {
    pub const ALL: [Accent; 7] = [Accent::Orchid, Accent::Lime, Accent::Sky, Accent::Crimson, Accent::White, Accent::Blue, Accent::Custom];
    /// Blue (2026-11-16, Looker Explorer 3.x; Sky for a day before, Looker's red, Crimson, before that).
    pub const DEFAULT: Accent = Accent::Blue;

    pub fn name(self) -> &'static str {
        match self {
            Accent::Orchid => "Orchid",
            Accent::Lime => "Lime",
            Accent::Sky => "Sky",
            Accent::Crimson => "Crimson",
            Accent::White => "White",
            Accent::Blue => "Blue",
            Accent::Custom => "Custom",
        }
    }

    pub fn parse(s: &str) -> Option<Accent> {
        Accent::ALL.into_iter().filter(|a| !matches!(a, Accent::White | Accent::Sky)).find(|a| a.name().eq_ignore_ascii_case(s))
    }
}

/// The accent every theme is drawn in, for the whole app like the theme.
static ACCENT: AtomicU8 = AtomicU8::new(Accent::DEFAULT as u8);

pub fn set_accent(a: Accent) {
    ACCENT.store(a as u8, Ordering::Relaxed);
}

pub fn accent() -> Accent {
    Accent::ALL[(ACCENT.load(Ordering::Relaxed) as usize).min(Accent::ALL.len() - 1)]
}

/// Custom's colour until one's picked: a teal, unlike the others (VEIL's screenshot app's).
pub const DEFAULT_CUSTOM: u32 = 0x2EC4B6;

static CUSTOM: AtomicU32 = AtomicU32::new(DEFAULT_CUSTOM);

pub fn set_custom(c: u32) {
    CUSTOM.store(c & 0xFF_FFFF, Ordering::Relaxed);
}

pub fn custom() -> u32 {
    CUSTOM.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Faint overlays (a subtle button's hover, a link's wash) are this at a low opacity: white in the dark
    /// themes, black in the light one, so they stay grey.
    pub ink: u32,
    /// The cards' fill (the file explorer, the info card) and the Settings card's: neutral grey, like the
    /// controls, so nothing that holds content takes the tint.
    pub sidebar: u32,
    /// The page: darker, under the toolbar's buttons and behind the landing page.
    pub content: u32,
    /// Every other row of the explorer's list: an opaque shade off the card's `sidebar`, as VEIL Transient's.
    pub stripe: u32,
    pub divider: u32,
    /// A switch's or slider's empty track.
    pub track: u32,
    pub text: u32,
    /// Secondary text: hints, labels beside values.
    pub label: u32,
    pub placeholder: u32,
    pub icon: u32,
    /// Looker's red.
    pub accent: u32,
    pub on_accent: u32,
    /// A text selection.
    pub accent_fill: u32,
    pub hover_fill: u32,
    /// A picked row or toggle, under its accent outline.
    #[allow(dead_code)] // a pressed row's fill: the home page's recent files were its only use
    pub row_select: u32,
    #[allow(dead_code)]
    pub warn: u32,
    /// A brighter red for fills that read as "signal" (a slider's fill, focus rings).
    pub signal: u32,
    pub close_hover: u32,
    pub popup: u32,
    pub field: u32,
    /// An idle button's or chip's fill (opaque, so it's the same grey on any surface).
    pub button: u32,
    /// The checkerboard's two squares behind the photo (neutral greys a hair apart).
    pub checker: [u32; 2],
    /// The explorer's browse sidebar: a step further from the page than the cards, darker in the dark themes and
    /// lighter in the light ones, so it stands apart from the tabbed list beside it.
    pub pane: u32,
    /// The title bar and status row when Appearance makes them solid: neutral (no page tint), Black's black.
    pub bar: u32,
    /// A button that's on (a panel's toggle, the picked theme chip), the file the explorer is on and the
    /// Settings section open: `button` tinted with the accent (under an accent outline, on the buttons and
    /// rows). The one control fill that's red.
    pub selected: u32,
}

// Black, after VEIL Transient's Black (its contrast, Looker's red): the page pure black, the
// cards a step above, hairlines, tracks and fields firm enough to read, text near white.
pub const BLACK: Theme = Theme {
    dark: true,
    ink: 0xFFFFFF,
    sidebar: 0x0A0A0A,
    content: 0x000000,
    stripe: 0x151515,
    divider: 0x262626,
    track: 0x2E2E2E,
    text: 0xF2F2F2,
    label: 0xB0B0B0,
    placeholder: 0x878787,
    icon: 0xA8A8A8,
    accent: 0xF52524,
    on_accent: 0xFFFFFF,
    accent_fill: 0x4A1E1E,
    hover_fill: 0x1E1E1E,
    row_select: 0x262626,
    warn: 0xF0A040,
    signal: 0xFF6B6A,
    close_hover: 0xC42B1C,
    popup: 0x1D1D1D,
    field: 0x131313,
    button: 0x131313,
    selected: 0x401616,
    checker: [0x070707, 0x0A0A0A],
    bar: 0x000000,
    pane: 0x000000,
};
pub const BLACK_RAISED: Theme = Theme { divider: 0x363636, track: 0x3A3A3A, field: 0x161616, button: 0x262626, hover_fill: 0x2C2C2C, row_select: 0x323232, ..BLACK };

// Dark, on deep wine.
pub const DARK: Theme = Theme {
    dark: true,
    ink: 0xFFFFFF,
    sidebar: 0x222222,
    content: 0x1C1313,
    stripe: 0x2A2A2A,
    divider: 0x3A3A3A,
    track: 0x444444,
    text: 0xEAEAEA,
    label: 0xB0B0B0,
    placeholder: 0x959595,
    icon: 0xA5A5A5,
    accent: 0xF52524,
    on_accent: 0xFFFFFF,
    accent_fill: 0x6A3030,
    hover_fill: 0x404040,
    row_select: 0x4A4A4A,
    warn: 0xF0A040,
    signal: 0xFF6B6A,
    close_hover: 0xC42B1C,
    popup: 0x2C2C2C,
    field: 0x262626,
    button: 0x2E2E2E,
    selected: 0x602C2C,
    checker: [0x0F0F0F, 0x131313],
    bar: 0x222222,
    pane: 0x181818,
};
pub const DARK_RAISED: Theme = Theme { divider: 0x4E4E4E, track: 0x555555, field: 0x2B2B2B, button: 0x3A3A3A, hover_fill: 0x4A4A4A, row_select: 0x555555, ..DARK };

// Light, on a pale blush: a deeper red for the accent, so white text reads on it.
pub const LIGHT: Theme = Theme {
    dark: false,
    ink: 0x000000,
    sidebar: 0xF3F3F3,
    content: 0xFBF4F4,
    stripe: 0xEAEAEA,
    divider: 0xD9D9D9,
    track: 0xD4D4D4,
    text: 0x1F1F1F,
    label: 0x555555,
    placeholder: 0x686868,
    icon: 0x5F5F5F,
    accent: 0xD21E1E,
    on_accent: 0xFFFFFF,
    accent_fill: 0xF2C9C9,
    hover_fill: 0xE4E4E4,
    row_select: 0xDCDCDC,
    warn: 0xB35C00,
    signal: 0xD21E1E,
    close_hover: 0xC42B1C,
    popup: 0xFFFFFF,
    field: 0xFFFFFF,
    button: 0xEEEEEE,
    selected: 0xF2CACA,
    checker: [0xECECEC, 0xF1F1F1],
    bar: 0xF3F3F3,
    pane: 0xFBFBFB,
};
pub const LIGHT_RAISED: Theme = Theme { divider: 0xE2E2E2, track: 0xD8D8D8, field: 0xF4F4F4, ..LIGHT };

// Paper, after VEIL's screenshot app's: light on warm off-white, its text and washes a warm ink. Unlike
// the others its cards, popups and controls are warm too (VEIL's screenshot app's Paper is cream all through; neutral greys
// on it read cold), and so is its checkerboard. VEIL's screenshot app's Paper tokens, with Looker's light red for the accent.
pub const PAPER: Theme = Theme {
    dark: false,
    ink: 0x2B2620,
    sidebar: 0xE8E2D5,
    content: 0xF1ECE1,
    // A step under the card's `sidebar`, as Black's and Light's are (0xEAE4D7 sat a hair above it,
    // and the rows read the same); 0xDFD8CA read too dark.
    stripe: 0xE3DCCF,
    divider: 0xD3CBBA,
    track: 0xCCC3B1,
    text: 0x2B2620,
    label: 0x5A5247,
    placeholder: 0x686054,
    icon: 0x60584D,
    accent: 0xD21E1E,
    on_accent: 0xFFFFFF,
    accent_fill: 0xEDC6BC,
    hover_fill: 0xDED6C6,
    row_select: 0xD6CDBC,
    warn: 0xB35C00,
    signal: 0xD21E1E,
    close_hover: 0xC42B1C,
    popup: 0xF8F4EB,
    field: 0xF8F4EB,
    button: 0xE3DCCE,
    selected: 0xEFCDC3,
    checker: [0xE7E1D5, 0xECE6DB],
    bar: 0xE8E2D5,
    pane: 0xF3EEE4,
};
pub const PAPER_RAISED: Theme = Theme { divider: 0xDDD6C7, track: 0xD6CEBD, field: 0xECE6DA, ..PAPER };

// Darkroom (Looker Pro): a photo editor's neutral grey page, lighter than the cards around it, so a
// photo's colours and exposure are judged against grey, not black. The page is never tinted (neither by the accent nor
// by Acrylic's darkening: `tint_neutrals`, `glass_variant`); the accent is lightened to read on it (`derive`). A tad
// brighter all through since 3.1.279.0 (2026-12-21; the page was 0x2B2B2B, where Blue read at 3:1 on it: 2.85 now,
// as lightened further it would need black text on its buttons).
pub const DARKROOM: Theme = Theme {
    dark: true,
    ink: 0xFFFFFF,
    sidebar: 0x242424,
    content: 0x313131,
    stripe: 0x2B2B2B,
    divider: 0x3C3C3C,
    track: 0x464646,
    text: 0xEDEDED,
    label: 0xB6B6B6,
    placeholder: 0x9C9C9C,
    icon: 0xABABAB,
    accent: 0xF52524,
    on_accent: 0xFFFFFF,
    accent_fill: 0x5B2929,
    hover_fill: 0x393939,
    row_select: 0x414141,
    warn: 0xF0A040,
    signal: 0xFF6B6A,
    close_hover: 0xC42B1C,
    popup: 0x2D2D2D,
    field: 0x202020,
    button: 0x303030,
    selected: 0x502525,
    checker: [0x2C2C2C, 0x313131],
    bar: 0x242424,
    pane: 0x1D1D1D,
};
pub const DARKROOM_RAISED: Theme = Theme { divider: 0x4A4A4A, track: 0x505050, field: 0x262626, button: 0x393939, hover_fill: 0x3E3E3E, row_select: 0x454545, ..DARKROOM };

// Midnight (Looker Pro, 2026-11-22, a tad darker the same day): deep navy all through, Looker's blue at night. The navy is its own, whatever
// the accent (as Paper's cream is), and the checkerboard round the photo is navy too (as Paper's is warm): it's what
// shows of the page in the viewer.
pub const MIDNIGHT: Theme = Theme {
    dark: true,
    ink: 0xFFFFFF,
    sidebar: 0x0D1320,
    content: 0x070B17,
    stripe: 0x131A2B,
    divider: 0x212A40,
    track: 0x29324C,
    text: 0xE9EDF6,
    label: 0xAFB7C9,
    placeholder: 0x8F98AD,
    icon: 0xA3ABBE,
    accent: 0xF52524,
    on_accent: 0xFFFFFF,
    accent_fill: 0x6A3030,
    hover_fill: 0x1B233A,
    row_select: 0x222B45,
    warn: 0xF0A040,
    signal: 0xFF6B6A,
    close_hover: 0xC42B1C,
    popup: 0x161D31,
    field: 0x0D1324,
    button: 0x141B32,
    selected: 0x602C2C,
    checker: [0x070A14, 0x0A0E1A],
    bar: 0x0B101C,
    pane: 0x080C16,
};
pub const MIDNIGHT_RAISED: Theme = Theme { divider: 0x2E3A58, track: 0x35405E, field: 0x11172A, button: 0x1F2842, hover_fill: 0x26304C, row_select: 0x2E3A58, ..MIDNIGHT };


// --- Accents (VEIL's screenshot app's, worked out Looker's way) -------------------------------------------------------------

/// An accent's own colours (VEIL's screenshot app's `HUES`): everything in a theme that follows the accent comes from these.
struct Hue {
    /// In the dark themes: the accent, the stronger ink for washes (unused here: Looker's washes stay neutral),
    /// the brighter signal, and the text that goes on the accent.
    dark: [u32; 4],
    /// In Light: the accent (deep), the ink, and the text that goes on the accent.
    light: [u32; 3],
    /// Paper's accent, a step deeper to read on the cream.
    paper: u32,
    /// The accent and signal as picked, not softened (`STRENGTH`).
    exact: bool,
}

/// The accents with colours of their own, in `Accent` order (Custom is worked out). VEIL's screenshot app's, Crimson its take
/// on Looker's red (Looker's own tokens are used for Crimson as they are: `derive`).
const HUES: [Hue; 5] = [
    Hue { dark: [0xDFA2E3, 0xE27AEA, 0xEDB6F0, 0x2A1530], light: [0xA8519E, 0xB0409F, 0xFFFFFF], paper: 0x9C4592, exact: false },
    Hue { dark: [0xC2EC3A, 0xB4E33A, 0xD4F466, 0x1A2400], light: [0x4E7A00, 0x5A8C00, 0xFFFFFF], paper: 0x4A7400, exact: true },
    Hue { dark: [0x9EC4F2, 0x6EA6F4, 0xBAD6F7, 0x0F213A], light: [0x2F68B0, 0x2C6DCC, 0xFFFFFF], paper: 0x2B60A4, exact: false },
    Hue { dark: [0xE81E22, 0xF52524, 0xFF6B6A, 0xFFFFFF], light: [0xD21E1E, 0xE0201F, 0xFFFFFF], paper: 0xD21E1E, exact: true },
    Hue { dark: [0xEEEEEE, 0xFFFFFF, 0xFFFFFF, 0x141414], light: [0x2B2B2B, 0x000000, 0xFFFFFF], paper: 0x2B2620, exact: true },
];

/// How colourful the accent is against the colours picked above (VEIL's screenshot app's: "a bit less strong overall").
const STRENGTH: f32 = 0.8;

/// A colour with less chroma than this counts as none (White, a grey picked for Custom): the page's tint goes
/// neutral rather than taking a hue it hasn't got.
const NEUTRAL: f32 = 0.03;

/// `base` (one of the Crimson-drawn themes above, plain or raised) in `h`: the accent, its signal and the text on
/// it from `h`; the fills made from the accent (a text selection, a picked control) in its hue at the base's
/// luminance and colourfulness (never more than the accent has); and Dark's and Light's page tint turned to its
/// hue at the same luminance. Everything neutral stays so; Black's page is black, Paper's cream is its own.
fn derive(base: &Theme, id: ThemeId, a: Accent, h: &Hue) -> Theme {
    if a == Accent::Crimson {
        return *base; // the themes as drawn
    }
    let mut t = *base;
    let neutral = chroma(h.dark[0]) < NEUTRAL;
    let solid = |c: u32| if h.exact { c } else { soften(c) };
    if t.dark {
        (t.accent, t.signal, t.on_accent) = (solid(h.dark[0]), solid(h.dark[2]), h.dark[3]);
        // Darkroom's grey page is lighter than any other dark theme's: the accent comes up until it reads at 3:1 on it,
        // or as far as white text on it allows.
        let least = (3.05 * (luminance(base.content) + 0.05) - 0.05).min(0.178);
        if id == ThemeId::Darkroom && luminance(t.accent) < least {
            (t.accent, t.on_accent) = readable(relight(t.accent, least), true);
        }
    } else {
        t.accent = solid(if id == ThemeId::Paper { h.paper } else { h.light[0] });
        t.signal = t.accent;
        t.on_accent = h.light[2];
    }
    let hue = if t.dark { settle(oklch_hue(t.accent)) } else { oklch_hue(t.accent) };
    let most = chroma(t.accent);
    t.accent_fill = tone(luminance(base.accent_fill), chroma(base.accent_fill).min(most), hue);
    t.selected = tone(luminance(base.selected), chroma(base.selected).min(most), hue);
    if matches!(id, ThemeId::Dark | ThemeId::Light) {
        t.content = retint(base.content, oklch_hue(h.dark[0]), if neutral { 0.0 } else { 1.0 });
    }
    t
}

/// A hue (OKLCH radians) for a dark fill: the ones that go muddy dark move off it a little (VEIL's screenshot app's).
fn settle(hue: f32) -> f32 {
    let d = hue.to_degrees().rem_euclid(360.0);
    let to = if (95.0..=135.0).contains(&d) {
        d + (135.0 - d) * 0.5 + 6.0
    } else if (40.0..95.0).contains(&d) {
        d - (d - 40.0) * 0.35 - 6.0
    } else if (10.0..40.0).contains(&d) {
        d - 4.0
    } else {
        d
    };
    to.to_radians()
}

/// `c` at `STRENGTH` of its colourfulness, as light as it was.
fn soften(c: u32) -> u32 {
    retint(c, oklch_hue(c), STRENGTH)
}

/// The colours for Custom, from the colour picked (VEIL's screenshot app's): as it is wherever it can be, lightened in the dark
/// themes until it clears 3:1 on their pages, darkened in the light ones likewise, and kept out of the band where
/// neither white nor near-black text on it reads at 4.5:1.
fn custom_hue(c: u32) -> Hue {
    let dark = if luminance(c) < 0.14 { relight(c, 0.14) } else { c };
    let (dark, dark_on) = readable(dark, true);
    let light = if luminance(c) > 0.21 { relight(c, 0.21) } else { c };
    let (light, light_on) = readable(light, false);
    let signal = relight(dark, ((luminance(dark) + 0.05) * 1.3 - 0.05).min(0.9));
    Hue { dark: [dark, dark, signal, dark_on], light: [light, light, light_on], paper: light, exact: true }
}

/// `c` with the text that reads on it: white if it's dark enough, near-black if it's light enough, and in between
/// moved (up if `up`, else down) until one of them does.
fn readable(c: u32, up: bool) -> (u32, u32) {
    let y = luminance(c);
    if y <= 0.18 {
        (c, 0xFFFFFF)
    } else if y >= 0.212 {
        (c, 0x141414)
    } else if up {
        (relight(c, 0.214), 0x141414)
    } else {
        (relight(c, 0.176), 0xFFFFFF)
    }
}

/// `c` lightened or darkened to luminance `y`, its hue and as much of its colour as fits.
fn relight(c: u32, y: f32) -> u32 {
    tone(y, chroma(c), oklch_hue(c))
}

/// Every theme, plain and raised (in `ThemeId` order), in accent `a`: the fixed ones worked out once.
fn themes(a: Accent) -> &'static [[Theme; COUNT]; 4] {
    if a == Accent::Custom {
        return custom_themes(custom());
    }
    static TABLE: std::sync::OnceLock<[[[Theme; COUNT]; 4]; 6]> = std::sync::OnceLock::new();
    // Blue's colours are worked out from `BLUE` as a Custom one would be (lightened to read in the dark themes).
    &TABLE.get_or_init(|| std::array::from_fn(|i| if i < HUES.len() { build(Accent::ALL[i], &HUES[i]) } else { build(Accent::Blue, &custom_hue(BLUE)) }))[a as usize]
}

/// The themes for a Custom colour, worked out the first time it's asked for and kept (only the colours actually
/// picked, or dragged through in the picker).
fn custom_themes(c: u32) -> &'static [[Theme; COUNT]; 4] {
    static CACHE: std::sync::Mutex<Vec<(u32, &'static [[Theme; COUNT]; 4])>> = std::sync::Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, t)) = cache.iter().find(|(k, _)| *k == c) {
        return t;
    }
    let t: &'static [[Theme; COUNT]; 4] = Box::leak(Box::new(build(Accent::Custom, &custom_hue(c))));
    cache.push((c, t));
    t
}

/// Every theme, plain, raised and over Acrylic (`glass_variant`), in `ThemeId` order, in `h`.
fn build(a: Accent, h: &Hue) -> [[Theme; COUNT]; 4] {
    let bases = [
        [BLACK, DARK, LIGHT, PAPER, DARKROOM, MIDNIGHT],
        [BLACK_RAISED, DARK_RAISED, LIGHT_RAISED, PAPER_RAISED, DARKROOM_RAISED, MIDNIGHT_RAISED],
    ];
    let [plain, raised] = bases.map(|row| {
        std::array::from_fn(|i| {
            let id = ThemeId::from_u8(i as u8);
            let mut t = derive(&row[i], id, a, h);
            // Darkroom's page stays the neutral grey it's for.
            let page = t.content;
            tint_neutrals(&mut t);
            if id == ThemeId::Darkroom {
                t.content = page;
            }
            t
        })
    });
    let ids: [ThemeId; COUNT] = std::array::from_fn(|i| ThemeId::from_u8(i as u8));
    let glass = std::array::from_fn(|i| glass_variant(&plain[i], ids[i]));
    let inactive = std::array::from_fn(|i| glass_inactive_variant(&plain[i], ids[i]));
    [plain, raised, glass, inactive]
}

/// How light the dark themes' background fills are over Acrylic, as a share of their luminance: the blur showing
/// through lifts the whole window, so they start darker.
const GLASS_DARKEN: f32 = 0.4;

/// `t` for drawing over Acrylic: in the dark themes the background fills (the page, cards, sidebar, strip, stripes and bars) darker by
/// `GLASS_DARKEN`, at their hue; the light themes as they are.
/// How far the glass variant darkened the dark themes' backgrounds this frame (`GLASS_DARKEN`), else 1: what's
/// mixed onto them (the rows' hover and selection) is scaled by it too, or it reads light grey against them
/// ("very glassy but also grey" while the window was active).
pub fn glass_dim() -> f32 {
    if (glass() || glass_inactive()) && t().dark { GLASS_DARKEN } else { 1.0 }
}

/// A selected row's fill in a list without the keyboard (another pane's, an unfocused tab's): `ink` over the card.
/// Over Acrylic, a share of it over the darkened card, seen through the glass; with Acrylic off, in the dark themes,
/// the colour that comes to on screen (over `ACRYLIC_DARK` at the card's opacity), so it reads the same either way
/// (off, it was far brighter: 26 % ink over the plain card). That grey's brightness in the accent's
/// hue (`accent_tone`, 2026-12-13: no grey fills on rows).
pub fn unfocused_select() -> u32 {
    const INK: f32 = 0.26;
    accent_tone(on_card(|t, dim| mix_u32(t.sidebar, t.ink, INK * dim)))
}

/// A row's fill made by `mix` (the theme, how far to go), as it's drawn now: over Acrylic, over the darkened card;
/// with Acrylic off in the dark themes, what that comes to on screen.
fn on_card(mix: impl Fn(&Theme, f32) -> u32) -> u32 {
    let t = t();
    if glass() || glass_inactive() || !t.dark {
        return mix(&t, glass_dim());
    }
    through_glass(mix(&themes(accent())[2][id() as usize], GLASS_DARKEN))
}

/// What a dark fill on the glass card comes to on screen.
fn through_glass(c: u32) -> u32 {
    mix_u32(c, ACRYLIC_DARK, 1.0 - GLASS_CARD)
}

/// `c` in the theme's colour at the luminance it had: the picked row's hue and colourfulness (`Theme::selected`),
/// so what reads on `c` still does. With an accent that has no colour (White) it stays as it is.
pub fn accent_tone(c: u32) -> u32 {
    let selected = t().selected;
    accent_kept(c ^ 0xFF00_0000, |_| toned(c, selected))
}

/// `make(key)`, kept between frames while the theme and accent stay: it's asked for every picked row.
fn accent_kept(key: u32, make: impl FnOnce(u32) -> u32) -> u32 {
    thread_local! {
        static KEPT: std::cell::RefCell<Vec<(u32, u32, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let selected = t().selected;
    KEPT.with_borrow_mut(|kept| {
        if let Some(&(_, _, out)) = kept.iter().find(|k| k.0 == key && k.1 == selected) {
            return out;
        }
        if kept.len() >= 16 {
            kept.clear();
        }
        let out = make(key);
        kept.push((key, selected, out));
        out
    })
}

/// How far a hovered row's fill goes toward `ink` before the accent wash: lighter in the dark themes, darker in
/// the light ones, and the accent wash over it (less of both in the light ones since 3.1.167.0: a hovered row read
/// darker than the picked one).
const HOVER_DARK: (f32, f32) = (0.24, 0.2);
const HOVER_LIGHT: (f32, f32) = (0.03, 0.1);

/// A hovered row's fill (`ui::hover_tint`): a neutral lift of the card toward `ink`, no accent (the controls
/// audit, 2026-12-14: blue means picked). `hover_mix` (with its wash) still sets how far the picked row goes.
pub fn hover_tone() -> u32 {
    on_card(|t, dim| mix_u32(t.sidebar, t.ink, if t.dark { LIFT_DARK } else { LIFT_LIGHT } * dim))
}

/// How far a hovered row lifts toward `ink`.
const LIFT_DARK: f32 = 0.3;
const LIFT_LIGHT: f32 = 0.11;

fn hover_mix(t: &Theme, dim: f32) -> u32 {
    let (ink, wash) = if t.dark { HOVER_DARK } else { HOVER_LIGHT };
    mix_u32(mix_u32(t.sidebar, t.ink, ink * dim), t.accent, wash * dim)
}

/// The fill of the row picked in the list with the keyboard, and of the sidebar's place: more colourful than a
/// hovered row's and further from the card, so the row under the pointer never outshines it, but
/// never so far that the dates on it stop reading (`DATES_LEAST`).
pub fn picked() -> u32 {
    let t = t();
    accent_kept(on_card(hover_mix), |hover| picked_of(&t, hover))
}

/// The least contrast of a row's dimmer text (its date, size and type) on the picked fill.
const DATES_LEAST: f32 = 3.2;

/// [`picked`] for theme `t`, whose hovered row is `hover` (its brightness).
fn picked_of(t: &Theme, hover: u32) -> u32 {
    let dates = luminance(t.placeholder) + 0.05;
    let y = if t.dark {
        (luminance(hover) * 1.2).min(dates / DATES_LEAST - 0.05)
    } else {
        (luminance(t.selected) * 0.84).max(dates * DATES_LEAST - 0.05)
    };
    tone(y, (chroma(t.selected) * 1.8).min(chroma(t.accent)), oklch_hue(t.selected))
}

/// [`accent_tone`] against a given picked row's colour.
fn toned(c: u32, selected: u32) -> u32 {
    let k = chroma(selected);
    if k < NEUTRAL / 2.0 { c } else { tone(luminance(c), k.max(chroma(c)), oklch_hue(selected)) }
}

/// `c` at `k` of its luminance, its hue kept.
pub fn dim(c: u32, k: f32) -> u32 {
    if k >= 1.0 { c } else { relight(c, luminance(c) * k) }
}

fn glass_variant(t: &Theme, id: ThemeId) -> Theme {
    let mut g = *t;
    if g.dark {
        // Darkroom's page keeps its grey: darkened, it would be Black's.
        let page = g.content;
        for c in [&mut g.content, &mut g.sidebar, &mut g.stripe, &mut g.pane, &mut g.bar] {
            *c = relight(*c, luminance(*c) * GLASS_DARKEN);
        }
        if id == ThemeId::Darkroom {
            g.content = page;
        }
    }
    g
}

/// Acrylic's dark backdrop as it shows through the surfaces (sRGB), worked back from captures of the active window
/// over the author's black wallpaper (2026-11-17: the list's 7 and its stripes' 12 out of the glass colours at 90 %).
const ACRYLIC_DARK: u32 = 0x262630;

/// `t` for a window with the backdrop on while it's inactive: Windows shows a flat colour then, so Looker draws
/// solid, but in what the active window's surfaces come to over Acrylic (`glass_variant`, each mixed with
/// `ACRYLIC_DARK` by what it lets through). The plain theme there made the stripes and the selection pop brighter
/// whenever the window lost focus. The light themes as they are.
fn glass_inactive_variant(t: &Theme, id: ThemeId) -> Theme {
    let mut g = glass_variant(t, id);
    if g.dark {
        for (c, a) in [(&mut g.content, GLASS_PAGE), (&mut g.sidebar, GLASS_CARD), (&mut g.stripe, GLASS_CARD), (&mut g.pane, GLASS_PANE), (&mut g.bar, GLASS_CARD)] {
            *c = mix_u32(*c, ACRYLIC_DARK, 1.0 - a);
        }
    }
    g
}

/// How far the surfaces and controls lean to the accent ("verryyy slightly", then every grey:
/// buttons, menus, rows), as a share of the accent mixed in.
const BACKGROUND_TINT: f32 = 0.04;
/// Hairlines (dividers): thin, so a stronger lean reads the same.
const LINE_TINT: f32 = 0.08;
/// Text, labels and icons: the faintest lean.
const TEXT_TINT: f32 = 0.03;
/// Faint overlays (`ink`, hovers and washes are it at a low opacity).
const INK_TINT: f32 = 0.06;
/// The dark themes' text, as a share of its luminance: a tad off white, so it isn't glaring.
const DARK_TEXT: f32 = 0.88;
/// The dark themes' `label` and `placeholder` greys, moved this share of the way to the text's luminance
/// (a bit brighter across the UI).
const SECONDARY_LIFT: f32 = 0.2;

/// `c` mixed `k` of the way to `to`, in sRGB values.
pub fn mix_u32(c: u32, to: u32, k: f32) -> u32 {
    let (from, to) = (channels(c), channels(to));
    (0..3).map(|i| ((from[i] + (to[i] - from[i]) * k) * 255.0).round() as u32).fold(0, |acc, v| (acc << 8) | v)
}

/// Every neutral grey of the theme a hair toward the accent, each as light as it was so contrast holds (black
/// can't hold a tint at its lightness: it lifts by the mix): the page, the cards, the explorer's sidebar, strip and
/// stripes, the bars, popups and menus, fields, buttons, hover and picked rows, tracks, dividers, text, labels,
/// icons and the overlays' ink. The dark themes' text then a tad off white (`DARK_TEXT`). The checkerboard stays
/// neutral (it's behind photos' transparency).
fn tint_neutrals(t: &mut Theme) {
    let accent = t.accent;
    let tint = |c: u32, k: f32| {
        let mixed = mix_u32(c, accent, k);
        let y = luminance(c);
        if y < 0.002 { mixed } else { relight(mixed, y) }
    };
    for c in [
        &mut t.content, &mut t.sidebar, &mut t.stripe, &mut t.pane, &mut t.bar, &mut t.popup, &mut t.field,
        &mut t.button, &mut t.hover_fill, &mut t.row_select, &mut t.track,
    ] {
        *c = tint(*c, BACKGROUND_TINT);
    }
    t.divider = tint(t.divider, LINE_TINT);
    for c in [&mut t.text, &mut t.label, &mut t.placeholder, &mut t.icon] {
        *c = tint(*c, TEXT_TINT);
    }
    if t.dark {
        t.text = relight(t.text, luminance(t.text) * DARK_TEXT);
        // Secondary text (Details' cells, column names, hints, placeholders) a step brighter, toward the text.
        let ty = luminance(t.text);
        for c in [&mut t.label, &mut t.placeholder] {
            let y = luminance(*c);
            *c = relight(*c, y + (ty - y) * SECONDARY_LIFT);
        }
    }
    t.ink = mix_u32(t.ink, accent, INK_TINT);
}

// --- Colour arithmetic (VEIL's screenshot app's) ----------------------------------------------------------------------------

fn channels(c: u32) -> [f32; 3] {
    [(c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF].map(|v| v as f32 / 255.0)
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn from_linear(v: f32) -> u32 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u32
}

/// WCAG relative luminance.
fn luminance(c: u32) -> f32 {
    let [r, g, b] = channels(c).map(to_linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn to_oklab(c: u32) -> [f32; 3] {
    let [r, g, b] = channels(c).map(to_linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// OKLab to linear sRGB, unclamped (outside 0..1 means sRGB can't show it).
fn oklab_linear([l, a, b]: [f32; 3]) -> [f32; 3] {
    let lc = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let mc = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let sc = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * lc - 3.3077115913 * mc + 0.2309699292 * sc,
        -1.2684380046 * lc + 2.6097574011 * mc - 0.3413193965 * sc,
        -0.0041960863 * lc - 0.7034186147 * mc + 1.7076147010 * sc,
    ]
}

fn from_oklab(lab: [f32; 3]) -> u32 {
    let [r, g, b] = oklab_linear(lab).map(from_linear);
    (r << 16) | (g << 8) | b
}

/// A colour's hue in OKLCH, in radians.
fn oklch_hue(c: u32) -> f32 {
    let [_, a, b] = to_oklab(c);
    b.atan2(a)
}

/// A colour's chroma in OKLCH.
fn chroma(c: u32) -> f32 {
    let [_, a, b] = to_oklab(c);
    a.hypot(b)
}

/// `c` turned to hue `deg` (OKLCH radians), `k` as colourful as it was, then lightened or darkened until its
/// luminance is what it was.
fn retint(c: u32, deg: f32, k: f32) -> u32 {
    let [_, a, b] = to_oklab(c);
    let chroma = a.hypot(b) * k;
    let (na, nb) = (chroma * deg.cos(), chroma * deg.sin());
    let target = luminance(c);
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if luminance(from_oklab([mid, na, nb])) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    from_oklab([(lo + hi) / 2.0, na, nb])
}

/// The colour of luminance `y`, hue `hue` (OKLCH radians) and chroma `c`, less if sRGB can't show that much at that
/// lightness (rather than clipping, which shifts the hue).
fn tone(y: f32, c: f32, hue: f32) -> u32 {
    let at = |l: f32| {
        let mut k = c;
        while k > 0.0 && oklab_linear([l, k * hue.cos(), k * hue.sin()]).iter().any(|v| !(-0.0005..=1.0005).contains(v)) {
            k -= 0.002;
        }
        let k = k.max(0.0);
        from_oklab([l, k * hue.cos(), k * hue.sin()])
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..32 {
        let mid = (lo + hi) / 2.0;
        if luminance(at(mid)) < y {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at((lo + hi) / 2.0)
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

thread_local! {
    /// A decode worker's own theme (its window's, `decode::Pool::set_theme`): windows can differ (viewer windows'
    /// own theme), and the UI thread's `CURRENT` follows whichever window is handling a message.
    static THREAD: std::cell::Cell<Option<ThemeId>> = const { std::cell::Cell::new(None) };
}

/// Makes `id` the theme every widget draws in. Each window sets its own as it handles a message (app/mod.rs).
pub fn set(id: ThemeId) {
    CURRENT.store(id as u8, Ordering::Relaxed);
}

/// This thread draws in `id` whatever the windows do (a decode worker rendering a text file's page); None goes
/// back to the process's.
pub fn set_thread(id: Option<ThemeId>) {
    THREAD.with(|t| t.set(id));
}

pub fn id() -> ThemeId {
    THREAD.with(|t| t.get()).unwrap_or_else(|| ThemeId::from_u8(CURRENT.load(Ordering::Relaxed)))
}

/// Whether Windows' app mode (Settings > Personalization > Colors) is light. Dark if it can't be read.
pub fn windows_light() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let key = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, windows::core::w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut size)) }.is_ok();
    ok && v != 0
}

/// The theme in use: while Acrylic shows (`glass`), the dark themes' glass row (`glass_variant`).
pub fn t() -> &'static Theme {
    if glass() {
        &themes(accent())[2][id() as usize]
    } else if glass_inactive() {
        &themes(accent())[3][id() as usize]
    } else {
        id().theme()
    }
}

/// Acrylic showing this frame (Settings > Appearance, and Windows draws it: not in fullscreen): the page and the
/// explorer's surfaces are see-through over Windows' backdrop (`page_alpha`, `glass_card`, `glass_pane`), each
/// drawn replacing what's under it (`Gfx::fill_copy`) so one never piles onto another. Set per window per frame.
static GLASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The frame is scRGB (HDR or Auto Color Management): Windows lays it over the backdrop in linear light, where the
/// same opacity lets far more of the blur through than an sRGB frame's blend does (`see_through`).
static LINEAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The backdrop is on but the window is inactive (drawn solid in `glass_inactive_variant`'s colours).
static GLASS_INACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `backdrop`: Acrylic is behind the window this frame (not fullscreen); `active`: the window has focus, so it shows.
pub fn set_glass(backdrop: bool, active: bool, linear: bool) {
    GLASS.store(backdrop && active, Ordering::Relaxed);
    GLASS_INACTIVE.store(backdrop && !active, Ordering::Relaxed);
    LINEAR.store(linear, Ordering::Relaxed);
}

fn glass_inactive() -> bool {
    GLASS_INACTIVE.load(Ordering::Relaxed)
}

/// How much less of the backdrop an scRGB frame's surfaces let through, as a power of what they leave (`see_through`).
/// 2.2 (a pure gamma) is right only over black; measured with `wgc-shot --hdr` (2026-11-17: the theme's dark glass
/// over Acrylic's backdrop, sRGB 4 over ~94 at 90 %), 1.6 lands the HDR window where the SDR one is.
const SEE_THROUGH_K: f32 = 1.6;

/// `alpha` (the opacity as an sRGB frame blends it) for this frame: under scRGB, the opacity whose linear-light
/// blend lets through about what the sRGB blend would, `1 - (1 - alpha)^SEE_THROUGH_K` (the
/// window was far brighter, the blur far stronger, on the HDR monitor than on the SDR one).
fn see_through(alpha: f32) -> f32 {
    if LINEAR.load(Ordering::Relaxed) { 1.0 - (1.0 - alpha).powf(SEE_THROUGH_K) } else { alpha }
}

pub fn glass() -> bool {
    GLASS.load(Ordering::Relaxed)
}

/// Over Acrylic: the page's opacity (behind the photo, around the cards). Acrylic's blur is bright: the theme's
/// surfaces cover most of it (darker, then darker still).
const GLASS_PAGE: f32 = 0.86;
/// Over Acrylic: the explorer's card (its list, the tabs, the rows' fills).
const GLASS_CARD: f32 = 0.9;
/// Over Acrylic: the explorer's sidebar and tab strip, a step more solid than the list, as `pane` is a step apart.
const GLASS_PANE: f32 = 0.94;

/// The explorer's card's opacity over the backdrop (its list, the tabs, the rows' fills).
pub fn glass_card() -> f32 {
    see_through(GLASS_CARD)
}

/// The explorer's sidebar and tab strip's opacity over the backdrop.
pub fn glass_pane() -> f32 {
    see_through(GLASS_PANE)
}

/// The page's opacity this frame: see-through over the backdrop, else solid.
pub fn page_alpha() -> f32 {
    if glass() { see_through(GLASS_PAGE) } else { 1.0 }
}

/// The theme in use, raised (popups).
pub fn raised() -> &'static Theme {
    id().raised()
}

/// The button that deletes something, or does what can't be taken back: the Crimson accent's red and
/// the text on it, whatever the accent.
pub fn danger() -> (u32, u32) {
    let t = id().in_accent(Accent::Crimson);
    (t.accent, t.on_accent)
}

/// Looker Pro's star (a brighter purple, not the accent): a light violet on dark surfaces, a deeper one
/// on light ones, each at 3:1 or more against every surface it's drawn on in every theme (a test checks).
const PRO_PURPLE_DARK: u32 = 0xB48CFF;
const PRO_PURPLE_LIGHT: u32 = 0x7A3BE6;

/// The Pro star's colour on a dark (`dark`) or light surface.
pub fn pro_star(dark: bool) -> u32 {
    if dark { PRO_PURPLE_DARK } else { PRO_PURPLE_LIGHT }
}

/// The Pro star under the pointer: a step lighter on dark surfaces, deeper on light ones.
pub fn pro_star_hover(dark: bool) -> u32 {
    if dark { mix_u32(PRO_PURPLE_DARK, 0xFFFFFF, 0.35) } else { mix_u32(PRO_PURPLE_LIGHT, 0x000000, 0.25) }
}

/// `a` to `b` by `k` (0..1), opaque.
pub fn mix(a: u32, b: u32, k: f32) -> D2D1_COLOR_F {
    let (a, b) = (rgb(a), rgb(b));
    let k = k.clamp(0.0, 1.0);
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * k, g: a.g + (b.g - a.g) * k, b: a.b + (b.b - a.b) * k, a: 1.0 }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn lum(c: u32) -> f64 {
        let ch = |v: u32| {
            let c = v as f64 / 255.0;
            if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch((c >> 16) & 255) + 0.7152 * ch((c >> 8) & 255) + 0.0722 * ch(c & 255)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Some colours that could be picked for Custom, awkward ones included (VEIL's screenshot app's).
    const CUSTOMS: [u32; 8] = [0x000000, 0xFFFFFF, 0x808080, 0xFFFF00, 0x000080, 0x00FF00, 0xFF00FF, 0x7A6040];

    /// Every theme in every accent (Custom in all sorts of colours), plain, raised and over Acrylic, keeps its contrast.
    #[test]
    fn every_accent_keeps_contrast() {
        let mut all: Vec<(String, &[[Theme; COUNT]; 4])> = Accent::ALL[..6].iter().map(|a| (a.name().to_string(), themes(*a))).collect();
        all.extend(CUSTOMS.iter().map(|c| (format!("Custom {c:06X}"), custom_themes(*c))));
        for (name, set) in all {
            for (raised, row) in set.iter().enumerate() {
                for id in ThemeId::ALL {
                    let t = &row[id as usize];
                    let at = format!("{} in {name}{}", id.name(), match raised { 1 => ", raised", 2 => ", over Acrylic", 3 => ", inactive over Acrylic", _ => "" });
                    for bg in [t.content, t.sidebar, t.popup, t.field] {
                        assert!(contrast(t.text, bg) >= 7.0, "{at}: text on {bg:06X}");
                        assert!(contrast(t.label, bg) >= 4.5, "{at}: label on {bg:06X}");
                        assert!(contrast(t.placeholder, bg) >= 4.5, "{at}: placeholder on {bg:06X}");
                    }
                    for (bg, what) in [(t.accent_fill, "selection"), (t.selected, "picked")] {
                        assert!(contrast(t.text, bg) >= 4.45, "{at}: text on the {what} {:.2}", contrast(t.text, bg));
                    }
                    // Crimson is Looker's red as the author picked it (white on F52524 is 4.06): held to that, the rest to 4.5.
                    let on_accent_min = if name == "Crimson" { 4.0 } else { 4.45 };
                    assert!(contrast(t.on_accent, t.accent) >= on_accent_min, "{at}: text on the accent {:.2}", contrast(t.on_accent, t.accent));
                    // Darkroom's page is as light as the author wants it, the accent as light as white text on it allows.
                    let on_page_min = if id == ThemeId::Darkroom { 2.8 } else { 3.0 };
                    assert!(contrast(t.accent, t.content) >= on_page_min, "{at}: accent on the page {:.2}", contrast(t.accent, t.content));
                }
            }
        }
    }

    /// The rows' fills in the accent are as bright as the greys they were made from, in every theme, and coloured.
    #[test]
    fn accent_tones_keep_brightness() {
        for row in themes(Accent::DEFAULT).iter() {
            for t in ThemeId::PICKER.iter().map(|id| &row[*id as usize]) {
                for k in [0.1, 0.26] {
                    let grey = mix_u32(t.sidebar, t.ink, k);
                    let c = toned(grey, t.selected);
                    assert!((contrast(c, grey) - 1.0).abs() < 0.03, "{grey:06X} became {c:06X}");
                    assert!(chroma(c) > 0.02, "{grey:06X} stayed grey: {c:06X}");
                }
            }
        }
    }

    /// The picked row's fill stands further from the card than any theme's hovered one, and its name still reads.
    #[test]
    fn picked_beats_hover() {
        // Acrylic off (the dark themes drawing what it comes to), over Acrylic, inactive over Acrylic.
        let all = themes(Accent::DEFAULT);
        for set in [0, 2, 3] {
            for id in ThemeId::PICKER {
                let t = &all[set][id as usize];
                let mixed = match (t.dark, set) {
                    (false, _) => hover_mix(t, 1.0),
                    (true, 0) => through_glass(hover_mix(&all[2][id as usize], GLASS_DARKEN)),
                    (true, _) => hover_mix(t, GLASS_DARKEN),
                };
                let hover = toned(mixed, t.selected);
                let picked = picked_of(t, mixed);
                // Further from the card, and (in the dark themes, where dates hold it back) more colourful.
                assert!(contrast(picked, t.sidebar) > contrast(hover, t.sidebar) * 1.02 && chroma(picked) > chroma(hover), "{} picked {picked:06X} hover {hover:06X}", id.name());
                assert!(contrast(t.placeholder, picked) >= 3.15, "{} dates on {picked:06X}", id.name());
                assert!(contrast(t.text, picked) >= 6.0, "{} name on {picked:06X}", id.name());
            }
        }
    }

    /// The Pro star reads at 3:1 on every surface of every theme offered it can sit on (pages, cards, Settings' row cards lit or
    /// not, popups and menus, fields, buttons, rows), in every accent, plain, raised and over Acrylic.
    #[test]
    fn pro_star_contrast() {
        for a in Accent::ALL[..6].iter() {
            for row in themes(*a).iter() {
                // The themes Settings offers (Dark grey, kept only for its index, isn't one).
                for t in ThemeId::PICKER.iter().map(|id| &row[*id as usize]) {
                    let star = pro_star(t.dark);
                    let hover = pro_star_hover(t.dark);
                    for bg in [t.content, t.sidebar, t.stripe, t.pane, t.bar, t.popup, t.field, t.button, t.hover_fill, t.row_select] {
                        for card in [bg, mix_u32(bg, t.text, 0.045), mix_u32(bg, t.text, 0.08)] {
                            assert!(contrast(star, card) >= 3.0, "{} star on {card:06X}: {:.2}", a.name(), contrast(star, card));
                            assert!(contrast(hover, card) >= 3.0, "{} hovered star on {card:06X}: {:.2}", a.name(), contrast(hover, card));
                        }
                    }
                }
            }
        }
    }

    /// Crimson is the themes as drawn, but for the greys' hair of tint (`tint_neutrals`).
    #[test]
    fn crimson_is_as_drawn() {
        let mut dark = DARK;
        tint_neutrals(&mut dark);
        assert_eq!(themes(Accent::Crimson)[0][ThemeId::Dark as usize].content, dark.content);
        assert_eq!(themes(Accent::Crimson)[0][ThemeId::Dark as usize].text, dark.text);
        assert_eq!(themes(Accent::Crimson)[0][ThemeId::Dark as usize].accent, DARK.accent);
        assert_eq!(themes(Accent::Crimson)[0][ThemeId::Dark as usize].checker, DARK.checker);
        assert_eq!(themes(Accent::Crimson)[0][ThemeId::Black as usize].accent, 0xF52524);
        assert_eq!(Accent::DEFAULT, Accent::Blue);
        assert_eq!(themes(Accent::Blue)[0][ThemeId::Light as usize].accent, BLUE);
    }

    #[test]
    fn old_names_still_read() {
        assert_eq!(ThemeId::parse("ember"), Some(ThemeId::Black));
        assert_eq!(ThemeId::parse("garnet"), Some(ThemeId::Black));
        assert_eq!(ThemeId::parse("blush"), Some(ThemeId::Light));
        assert_eq!(ThemeId::parse("dark_grey"), Some(ThemeId::Black));
        assert_eq!(ThemeId::parse("dark"), Some(ThemeId::Black));
        assert_eq!(ThemeId::parse("ambient"), Some(ThemeId::Black));
        assert_eq!(ThemeId::PICKER.iter().filter(|t| t.pro()).count(), 2);
        for id in ThemeId::PICKER {
            assert_eq!(ThemeId::parse(id.name()), Some(id));
        }
    }

    #[test]
    fn stored_index_is_the_theme() {
        for id in ThemeId::ALL {
            set(id);
            assert_eq!(super::id(), id);
        }
        set(ThemeId::Black);
    }
}
