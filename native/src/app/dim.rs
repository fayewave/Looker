//! The darkness behind the popups that take the whole window: Settings (and the Subtitle styles), dialogs and the
//! command palette. One dim for all of them (2026-12-21; each drew its own: the palette's was lighter, and a
//! dialog over Settings darkened the window twice). The window is `DIM` black while any of them is up, title bar
//! included; one popup taking over from another keeps it, and it never adds up.

use std::time::Instant;

use super::App;
use crate::gfx::{self, Gfx, rect};
use crate::motion::{Ease, POPUP};

/// How dark the window goes behind a popup (black, at this opacity).
const DIM: f32 = 0.5;

pub(super) struct Dim {
    /// How far the window is dimmed: any of the popups is up.
    window: Ease<1>,
    /// How far what's under a dialog or the palette is, the Settings card included.
    over: Ease<1>,
    /// Both this frame.
    now: (f32, f32),
}

impl Dim {
    pub fn new() -> Dim {
        Dim { window: Ease::at([0.0]).over(POPUP), over: Ease::at([0.0]).over(POPUP), now: (0.0, 0.0) }
    }
}

/// What to lay under the Settings card so that with `over` (of `DIM`) laid over everything after it, the window round
/// the card comes to `window` of `DIM` in all.
fn under_card(window: f32, over: f32) -> f32 {
    (1.0 - (1.0 - DIM * window) / (1.0 - DIM * over)).clamp(0.0, 1.0)
}

impl App {
    /// Once a frame, before anything draws the dim. True while it's changing.
    pub(super) fn step_dim(&mut self) -> bool {
        let over = self.dialog.is_some() || self.palette.is_some();
        let window = over || self.page.as_ref().is_some_and(|p| p.open);
        let now = Instant::now();
        let d = &mut self.dim;
        d.window.set([window as u8 as f32], now);
        d.over.set([over as u8 as f32], now);
        d.now = (d.window.value(now)[0], d.over.value(now)[0]);
        d.window.moving(now) || d.over.moving(now)
    }

    /// The window is as dark as it gets.
    pub(super) fn dim_full(&self) -> bool {
        self.dim.now.0 >= 1.0
    }

    /// The dim under the Settings card.
    pub(super) fn draw_page_dim(&self, g: &Gfx) {
        self.fill_dim(g, under_card(self.dim.now.0, self.dim.now.1));
    }

    /// The dim under dialogs and the palette, over everything else.
    pub(super) fn draw_dim(&self, g: &Gfx) {
        self.fill_dim(g, self.over_dim());
    }

    /// How dark that is (black, at this opacity).
    pub(super) fn over_dim(&self) -> f32 {
        // With no Settings card, all of it (Settings just gone may leave a last trace to fade).
        DIM * if self.page.is_some() { self.dim.now.1 } else { self.dim.now.0 }
    }

    fn fill_dim(&self, g: &Gfx, a: f32) {
        if a > 0.0 {
            let (w, h) = self.size_dip();
            g.fill(rect(0.0, 0.0, w, h), gfx::rgba(0x000000, a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_adds_up() {
        for w in [0.0, 0.3, 1.0] {
            for o in [0.0, 0.1, 0.3, 0.7, 1.0] {
                if o <= w {
                    let left = (1.0 - under_card(w, o)) * (1.0 - DIM * o);
                    assert!((left - (1.0 - DIM * w)).abs() < 1e-5, "{w} {o}");
                }
            }
        }
        assert_eq!(under_card(1.0, 1.0), 0.0);
        assert_eq!(under_card(1.0, 0.0), DIM);
    }
}
