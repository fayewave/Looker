//! Clean view: a single click on a photo fades the UI out (title bar, toolbar, status row, the gradients behind
//! them, the page and Live Photo pills) and the strip with it, and slides the Info pane and a Looker View window's explorer card away, leaving the photo alone; it still
//! zooms, pans and steps. The bars and the strip fade where they are; the photo refits to the room the panes leave, as their own toggles do. Another single click brings it all back, the panes that were open too (2026-11-13; the panes 2026-12-23: their toggles are left alone, `info_shown` and `explorer_shown` look at `clean_view`). The right-click menu's Hide UI does the same, whether or not the click is on in Settings. The click waits out the
//! double-click time, so a double-click still zooms without the UI blinking.
//!
//! Windows' three buttons stay (`captions_k`), unless Settings > Viewer's "Also hide minimise, maximise and close" is on.
//!
//! In an explorer window it's the preview's own UI that goes (its toolbar, status row, strip and Info pane): the explorer and
//! the title bar stay (they faded too, leaving the backdrop's blur). Each preview has its own
//! (`Preview::clean_view`).

use std::time::Instant;

use super::*;

pub(super) const TIMER_CLEAN: usize = 16;

/// The start of the toast that says the UI went.
const HIDDEN: &str = "Controls hidden.";

impl App {
    /// What clean view applies to: a still photo (or a PDF) on screen, no Settings over it. A video's click plays
    /// and pauses, a model's drag orbits, and the text, archive and audio views are UI themselves.
    pub(super) fn clean_possible(&self) -> bool {
        self.photo_up()
            && !self.video_shown()
            && !self.model_active()
            && !self.text_shown()
            && !self.archive_shown()
            && !self.audio_shown()
            && !self.page_open()
    }

    /// The UI is (going) away.
    pub(super) fn clean(&self) -> bool {
        self.clean_view && self.clean_possible()
    }

    /// The UI's opacity this frame (1 shown, 0 gone), easing towards where clean view says. Leaving what it
    /// applies to (a video, Settings) brings the UI back for good.
    pub(super) fn step_clean(&mut self) -> f32 {
        if self.clean_view && !self.clean_possible() {
            self.slide_panels();
        }
        let now = Instant::now();
        self.clean_fade.set([if self.clean() { 0.0 } else { 1.0 }], now);
        self.clean_fade.settle(now);
        self.clean_k = self.clean_fade.value(now)[0];
        self.clean_k
    }

    /// The opacity of what's round the preview, the explorer and the title bar: clean view takes them only where the photo has
    /// the window (a Looker View window, fullscreen).
    pub(super) fn around_k(&self) -> f32 {
        if self.view_only || self.fullscreen.is_some() { self.clean_k } else { 1.0 }
    }

    /// The opacity of Minimise, Maximise and Close: clean view leaves them, but for the setting that takes them too.
    pub(super) fn captions_k(&self) -> f32 {
        if self.settings.clean_hides_captions { self.around_k() } else { 1.0 }
    }

    /// The text size and the spacing ease to their settings (Settings > Appearance): the fonts are remade every frame of it, and
    /// everything that holds text is to be laid out afresh (VEIL Transient's). Whether it's moving, and whether this frame's
    /// aren't what this window was last laid out for.
    pub(super) fn step_text_scale(&mut self, g: &mut Gfx) -> (bool, bool) {
        let now = Instant::now();
        self.text_ease.set([self.settings.text_scale(), self.settings.spacing], now);
        let moving = self.text_ease.moving(now);
        let landed = self.text_ease.settle(now);
        let [text, spacing] = self.text_ease.value(now);
        g.set_text_scale(text);
        crate::gfx::set_spacing(spacing);
        // (Both are every window's: what this one had is its own to remember.)
        let had = self.text_laid.replace([text, spacing]);
        (moving, landed || had.is_some_and(|h| h != [text, spacing]))
    }

    pub(super) fn clean_moving(&self) -> bool {
        self.clean_fade.moving(Instant::now())
    }

    /// Whether a single click hides the UI here: the Inspector has a switch of its own, off by default.
    fn click_hides(&self) -> bool {
        if self.preview_below() { self.settings.click_hides_inspector } else { self.settings.click_hides_ui }
    }

    /// A single click on the photo (not a pan): toggles once the double-click time has passed without a second.
    pub(super) fn clean_click(&mut self) {
        // Only with Settings > Viewer's switch on (on by default since 2026-12-15; off before).
        if !self.click_hides() || !self.clean_possible() {
            return;
        }
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_CLEAN, GetDoubleClickTime(), None);
        }
    }

    /// A double-click: the first click's toggle is called off.
    pub(super) fn clean_cancel(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_CLEAN);
        }
    }

    pub(super) fn on_clean_timer(&mut self) {
        self.clean_cancel();
        if !self.clean_possible() {
            return;
        }
        self.set_clean(!self.clean_view);
    }

    /// Into or out of clean view: the UI fades, the panels with it.
    pub(super) fn set_clean(&mut self, on: bool) {
        if self.clean_view == on {
            return;
        }
        if on {
            self.hide_tooltip();
            // The keys go to the photo: a Looker View window's explorer card is on its way out.
            if self.view_only {
                self.explorer.focused = false;
                self.explorer_blur_field();
            }
        }
        self.clean_view = on;
        // What happened and the way back, gone at once when the UI is.
        if on {
            let what = if self.page_count() > 0 { "page" } else { "photo" };
            let back = if self.click_hides() { format!("Click the {what}") } else { "Press Esc".to_string() };
            self.show_toast(format!("{HIDDEN} {back} to show them."), false);
            let inspector = self.preview_below();
            if let Some(t) = &mut self.toast {
                t.inspector = inspector;
            }
        } else if self.toast.as_ref().is_some_and(|t| t.text.starts_with(HIDDEN)) {
            self.toast = None;
        }
        self.animate_panels();
    }

    /// A panel's toggle while the UI is hidden: one that was open comes back with everything else, rather than being
    /// turned off unseen. True when that was all there was to do.
    pub(super) fn clean_toggle(&mut self, was_open: bool) -> bool {
        let back = self.clean() && was_open;
        if back {
            self.set_clean(false);
        }
        back
    }
}
