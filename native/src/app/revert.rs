//! Settings' revert buttons: a setting that isn't at its default has a small button left of its
//! control that puts it back. It fades in as the setting changes. Keybinds and Default apps have their own.
//! None for "Open folders in Looker" (it's Windows' setting, with no default of Looker's) or the Subtitle styles
//! card (a style is the user's own).

use std::sync::LazyLock;

use super::page::{CHIPS_DARK, CHIPS_LIGHT, CHIPS_VIEWER, ROW_CARD_PAD, Setting, choices, right_part};
use super::*;
use crate::theme::ThemeId;

/// The button's side, and the gap to its control. A row keeps `REVERT_ROOM` clear of its text for it.
const REVERT_W: f32 = 28.0;
const REVERT_GAP: f32 = 6.0;
pub(super) const REVERT_ROOM: f32 = REVERT_W + REVERT_GAP;

/// What a revert button puts back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Revert {
    /// A drop-down.
    Choice(Setting),
    Switch(Setting),
    TextSize,
    UiScale,
    Spacing,
    Slideshow,
    Volume,
    /// The mouse wheel's speed (0) or the touchpad's (1).
    Scroll(u8),
    /// A row of theme chips, by its side (`CHIPS_*`).
    Theme(u8),
}

static DEFAULTS: LazyLock<Settings> = LazyLock::new(Settings::default);

/// A switch's state in `s`; None for one with no default to go back to.
fn switch_on(s: &Settings, which: Setting) -> Option<bool> {
    Some(match which {
        Setting::RestoreTabs => s.restore_tabs,
        Setting::ConfirmRecycle => s.confirm_recycle,
        Setting::Window => s.remember_window,
        Setting::Recents => s.recents_enabled,
        Setting::TaskbarIcon => s.taskbar_folder_icon,
        Setting::Checkerboard => s.checkerboard,
        Setting::CheckerboardVideo => s.checkerboard_video,
        Setting::Backdrop => s.backdrop == settings::Backdrop::Acrylic,
        Setting::ThemeFollow => s.theme_follow,
        Setting::ViewerThemeFollow => s.viewer_theme.follow,
        Setting::VideoMuted => s.video_start_muted,
        Setting::VideoResume => s.video_resume,
        Setting::AudioGraph => s.audio_graph,
        Setting::TitleWordmark => s.title_wordmark,
        Setting::TitleBar => s.title_bar,
        Setting::CleanClick => s.click_hides_ui,
        Setting::CleanInspector => s.click_hides_inspector,
        Setting::ViewerPathTitle => s.viewer_path_title,
        Setting::ViewerOneWindow => s.viewer_one_window,
        Setting::CleanCaptions => s.clean_hides_captions,
        Setting::Passthrough => s.video_passthrough,
        Setting::SearchIndex => s.search_index,
        Setting::FolderSizes => s.explorer_folder_sizes,
        Setting::SizesSsd => s.folder_size_drives.ssd,
        Setting::SizesHdd => s.folder_size_drives.hdd,
        Setting::SizesNetwork => s.folder_size_drives.network,
        Setting::Stripes => s.explorer_stripes,
        Setting::SidebarStripes => s.sidebar_stripes,
        Setting::ShellItems => s.shell_menu_items,
        Setting::Spring => s.spring_folders,
        Setting::EnterSearch => s.enter_searches,
        Setting::SpacePreview => s.space_previews,
        _ => return None,
    })
}

/// The theme a row of chips picks in `s`.
fn chip_theme(s: &Settings, side: u8) -> ThemeId {
    let vt = &s.viewer_theme;
    match (side & CHIPS_VIEWER != 0, side & !CHIPS_VIEWER) {
        (false, CHIPS_DARK) => s.theme_dark,
        (false, CHIPS_LIGHT) => s.theme_light,
        (false, _) => s.theme,
        (true, CHIPS_DARK) => vt.dark,
        (true, CHIPS_LIGHT) => vt.light,
        (true, _) => vt.theme,
    }
}

/// Whether `s` has it anywhere but at its default.
fn changed(s: &Settings, what: Revert) -> bool {
    let d = &*DEFAULTS;
    match what {
        Revert::Choice(Setting::SubFont | Setting::SubWeight | Setting::SubBackdrop) => false,
        Revert::Choice(w) => choices(s, w).1 != choices(d, w).1,
        Revert::Switch(w) => switch_on(s, w) != switch_on(d, w),
        Revert::TextSize => s.text_size != d.text_size,
        Revert::UiScale => (s.ui_scale - d.ui_scale).abs() > 1e-3,
        Revert::Spacing => (s.spacing - d.spacing).abs() > 1e-3,
        Revert::Slideshow => s.slideshow_seconds != d.slideshow_seconds,
        Revert::Volume => s.wheel_volume != d.wheel_volume,
        Revert::Scroll(0) => s.scroll_mouse != d.scroll_mouse,
        Revert::Scroll(_) => s.scroll_touchpad != d.scroll_touchpad,
        Revert::Theme(side) => chip_theme(s, side) != chip_theme(d, side),
    }
}

impl App {
    /// The button for the control at `control`, while its setting isn't at its default.
    pub(super) fn revert_button(&mut self, g: &Gfx, control: D2D_RECT_F, what: Revert, open: bool) {
        let mid = (control.top + control.bottom) / 2.0;
        self.revert_at(g, rect(control.left - REVERT_ROOM, mid - REVERT_W / 2.0, REVERT_W, REVERT_W), what, open);
    }

    /// The button for a row of theme chips: at the right of `line` (its label's, or its group's heading).
    pub(super) fn revert_theme(&mut self, g: &Gfx, line: D2D_RECT_F, pad: bool, side: u8, open: bool) {
        const H: f32 = 24.0;
        let right = line.right - if pad { ROW_CARD_PAD } else { 0.0 };
        self.revert_at(g, right_part(D2D_RECT_F { right, ..line }, H, H), Revert::Theme(side), open);
    }

    fn revert_at(&mut self, g: &Gfx, b: D2D_RECT_F, what: Revert, open: bool) {
        let on = changed(&self.settings, what);
        let k = self.fades.get(Hit::RevertShow(what), on);
        if k <= 0.0 {
            return;
        }
        let b = rect(g.snap(b.left), g.snap(b.top), b.right - b.left, b.bottom - b.top);
        let id = Hit::Revert(what);
        if open && on {
            self.hits.add(id, b);
        }
        let st = self.state(id, open && on);
        g.push_fade(k, 1.0, 0.0, 0.0);
        let fg = ui::button_frame(g, b, ui::Kind::Subtle, &st);
        g.text(&[0xE7A7], &g.fonts.body_icons, b, fg, Align::Center);
        g.pop_fade();
    }

    /// What it goes back to, in words ("Back to 100%").
    pub(super) fn revert_words(&self, what: Revert) -> String {
        let d = &*DEFAULTS;
        let to = match what {
            Revert::Choice(w) => {
                let i = choices(d, w).1;
                choices(&self.settings, w).0.get(i).cloned().unwrap_or_default()
            }
            Revert::Switch(w) => if switch_on(d, w) == Some(true) { "on" } else { "off" }.to_string(),
            Revert::TextSize => format!("{} px", d.text_size),
            Revert::UiScale => format!("{:.0}%", d.ui_scale * 100.0),
            Revert::Spacing => format!("{:.0}%", d.spacing * 100.0),
            Revert::Slideshow => format!("{} s", d.slideshow_seconds),
            Revert::Volume => format!("{}%", d.wheel_volume),
            Revert::Scroll(w) => format!("{}%", if w == 0 { d.scroll_mouse } else { d.scroll_touchpad }),
            Revert::Theme(side) => chip_theme(d, side).label().to_string(),
        };
        format!("Back to {to}")
    }

    /// Puts it back, as changing it by its own control would.
    pub(super) fn revert(&mut self, what: Revert) {
        if !changed(&self.settings, what) {
            return;
        }
        self.hide_tooltip();
        let d = &*DEFAULTS;
        match what {
            Revert::Choice(w) => return self.choose(w, choices(d, w).1),
            Revert::Switch(w) => return self.toggle_setting(w),
            Revert::Theme(side) => {
                let id = chip_theme(d, side);
                if let Some(i) = ThemeId::PICKER.iter().position(|t| *t == id) {
                    self.pick_theme(side as usize | i);
                }
                return;
            }
            Revert::UiScale => self.set_ui_scale(d.ui_scale),
            Revert::Spacing => self.settings.spacing = d.spacing,
            Revert::TextSize => self.settings.text_size = d.text_size,
            Revert::Slideshow => self.settings.slideshow_seconds = d.slideshow_seconds,
            Revert::Volume => self.settings.wheel_volume = d.wheel_volume,
            Revert::Scroll(0) => self.settings.scroll_mouse = d.scroll_mouse,
            Revert::Scroll(_) => self.settings.scroll_touchpad = d.scroll_touchpad,
        }
        settings::save(&self.settings);
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_looker_has_nothing_to_revert() {
        let mut s = Settings::default();
        let all = [Revert::TextSize, Revert::UiScale, Revert::Spacing, Revert::Slideshow, Revert::Volume, Revert::Scroll(0), Revert::Scroll(1), Revert::Choice(Setting::StartAt), Revert::Choice(Setting::Cache), Revert::Choice(Setting::VideoLoop), Revert::Switch(Setting::SearchIndex), Revert::Theme(0), Revert::Theme(CHIPS_VIEWER | CHIPS_DARK)];
        assert!(all.iter().all(|&w| !changed(&s, w)));
        // A folder chosen once but not in use is no change.
        s.start_folder = Some(PathBuf::from(r"D:\Photos"));
        assert!(!changed(&s, Revert::Choice(Setting::StartAt)));
        s.start_at = settings::StartAt::Folder;
        s.scroll_touchpad = 120;
        s.search_index = false;
        s.viewer_theme.dark = ThemeId::PICKER.into_iter().find(|t| *t != s.viewer_theme.dark).unwrap();
        let on: Vec<Revert> = all.into_iter().filter(|&w| changed(&s, w)).collect();
        assert_eq!(on, [Revert::Scroll(1), Revert::Choice(Setting::StartAt), Revert::Switch(Setting::SearchIndex), Revert::Theme(CHIPS_VIEWER | CHIPS_DARK)]);
    }
}
