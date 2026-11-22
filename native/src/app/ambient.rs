//! The Ambient theme's page (Looker Pro): a dark shade of the photo showing (its dominant colour,
//! `Histogram::dominant`, turned into a faint page by `theme::ambient_page`), easing from one photo's to the next.
//! Each window has its own; it's handed to the theme before each frame (`theme::set_ambient`), as the glass is.

use std::time::Instant;

use super::App;
use crate::theme::{self, ThemeId};

/// How long the page takes to follow a new photo: slower than the UI's 190 ms, it's the room's light changing.
const SECS: f32 = 0.6;

pub(super) struct Ambient {
    from: u32,
    to: u32,
    at: Option<Instant>,
}

impl Default for Ambient {
    fn default() -> Self {
        let n = theme::ambient_neutral();
        Ambient { from: n, to: n, at: None }
    }
}

impl Ambient {
    fn now(&self) -> (u32, bool) {
        let Some(at) = self.at else { return (self.to, false) };
        let t = if crate::motion::enabled() { at.elapsed().as_secs_f32() / SECS } else { 1.0 };
        if t >= 1.0 { (self.to, false) } else { (theme::ambient_between(self.from, self.to, crate::motion::ease_out_soft(t)), true) }
    }
}

impl App {
    /// Before a frame: Ambient's page for the photo showing, eased, handed to the theme. Returns whether it's still
    /// moving (another frame wanted).
    pub(super) fn step_ambient(&mut self) -> bool {
        if theme::id() != ThemeId::Ambient {
            theme::set_ambient(None);
            return false;
        }
        let want = self
            .viewer
            .current_entry()
            .and_then(|e| e.histogram.as_ref().map(|h| h.dominant))
            .map_or_else(theme::ambient_neutral, theme::ambient_page);
        if want != self.ambient.to {
            let (now, _) = self.ambient.now();
            self.ambient = Ambient { from: now, to: want, at: Some(Instant::now()) };
        }
        let (page, moving) = self.ambient.now();
        theme::set_ambient(Some(page));
        moving
    }
}
