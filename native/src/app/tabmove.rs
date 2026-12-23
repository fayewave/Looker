//! Tabs dragged out of their window: let go over another explorer window, the tab moves into that
//! window's strip (and that window comes forward); let go anywhere else outside the window, it opens in a new
//! window there, its tab strip under the pointer. While the tab is over another Looker window, that window says so
//! (a toast: "Let go to move the tab here"). A window's last tab moved into another closes the window it left.
//!
//! Windows of one process on one thread: the tab's place goes over in a posted message (`WM_TAB_ADOPT`, boxed).

use super::*;
use crate::explorer::Place;

/// Posted to a window a dragged tab is over (wparam 1) or has left (0).
pub(super) const WM_TAB_HOVER: u32 = WM_APP + 49;
/// Posted to the window a tab was dropped on, with a boxed `MovedTab` in lparam.
pub(super) const WM_TAB_ADOPT: u32 = WM_APP + 50;

/// What `WM_TAB_ADOPT` carries: the tab's place, and the Inspector it had open.
pub(super) type MovedTab = (Place, Option<Inspected>);

/// The Inspector as a tab leaves with it open (it was closed where the tab landed): its panels, and
/// the file or folder it shows (true: a placeholder's, with no picture of its own).
pub(super) struct Inspected {
    panels: crate::settings::Panels,
    file: Option<(PathBuf, bool)>,
}

/// The pointer's screen position for client DIPs `(x, y)` (a posted move's own coordinates, not the real cursor's,
/// so headless tests drive it too).
fn screen_point(app: &App, x: f32, y: f32) -> POINT {
    let s = app.scale();
    let mut p = POINT { x: (x * s).round() as i32, y: (y * s).round() as i32 };
    unsafe {
        let _ = ClientToScreen(app.hwnd, &mut p);
    }
    p
}

/// The other explorer window (not a Looker View window) under screen point `p`, if one is there.
fn window_at(me: HWND, p: POINT) -> Option<HWND> {
    let looker: Vec<isize> = multi::explorer_windows().into_iter().filter(|&h| h != me.0 as isize).collect();
    if looker.is_empty() {
        return None;
    }
    unsafe {
        let top = GetAncestor(WindowFromPoint(p), GA_ROOT);
        if looker.contains(&(top.0 as isize)) {
            return Some(top);
        }
        // Test runs keep their windows at the bottom, under everything: by rectangle there.
        if multi::test_run() {
            for h in looker {
                let mut r = RECT::default();
                if GetWindowRect(HWND(h as _), &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom {
                    return Some(HWND(h as _));
                }
            }
        }
    }
    None
}

impl App {
    /// The Inspector tab `from` takes with it as it moves (None: it's closed, or another tab's in front: it's that one's).
    pub(super) fn inspected(&self, from: usize) -> Option<Inspected> {
        if self.view_only || self.preview_closed() || from != self.explorer.active_tab {
            return None;
        }
        let shown = || match &self.placeholder {
            Some(p) => Some((p.path.clone(), true)),
            None => self.current_path().map(|p| (p.to_path_buf(), false)),
        };
        Some(Inspected { panels: crate::settings::Panels::of(&self.settings), file: shown() })
    }

    /// A tab left with the Inspector: it closes here, for the tabs that stay (they had it too).
    pub(super) fn leave_inspector(&mut self) {
        if !self.preview_closed() {
            self.toggle_preview();
        }
    }

    /// The Inspector open where its tab landed: at once, with what it showed (`shows`: it has it already). One that was
    /// open there keeps its own size and side.
    pub(super) fn inspect_again(&mut self, mut i: Inspected, shows: bool) {
        if self.preview_closed() {
            i.panels.swap_with(&mut self.settings);
            self.slides.info.snap(self.settings.info_visible);
            self.slides.strip.snap(self.settings.strip_visible);
            self.settings.preview_closed = false;
            self.explorer.full.jump([0.0]);
            self.layout_changed();
        }
        match i.file {
            Some((p, true)) if !shows => self.show_placeholder(p),
            Some((p, false)) if !shows => self.open_file(p),
            _ => {}
        }
        self.explorer.focused = true;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// Whether client DIPs `(x, y)` are outside this window.
    fn outside(&self, x: f32, y: f32) -> bool {
        let (w, h) = self.size_dip();
        x < 0.0 || y < 0.0 || x >= w || y >= h
    }

    /// A tab drag moved: outside the window, the window under the pointer hears it's a target.
    pub(super) fn tab_out_move(&mut self, x: f32, y: f32) {
        let active = self.explorer.strip.drag.as_ref().is_some_and(|d| d.active);
        let target = if active && self.outside(x, y) { window_at(self.hwnd, screen_point(self, x, y)) } else { None };
        let was = self.tab_out_target.take();
        if was != target.map(|h| h.0 as isize) {
            unsafe {
                if let Some(h) = was {
                    let _ = PostMessageW(Some(HWND(h as _)), WM_TAB_HOVER, WPARAM(0), LPARAM(0));
                }
                if let Some(h) = target {
                    let _ = PostMessageW(Some(h), WM_TAB_HOVER, WPARAM(1), LPARAM(0));
                }
            }
        }
        self.tab_out_target = target.map(|h| h.0 as isize);
    }

    /// The window a dragged tab was over hears it's not coming.
    pub(super) fn tab_out_forget(&mut self) {
        if let Some(h) = self.tab_out_target.take() {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as _)), WM_TAB_HOVER, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Let go of a tab outside the window: into the window under it, or a new window there. True if it went.
    pub(super) fn tab_out_release(&mut self, x: f32, y: f32) -> bool {
        let Some(d) = self.explorer.strip.drag.as_ref() else { return false };
        if !d.active || !self.outside(x, y) {
            return false;
        }
        let (idx, grab) = (d.idx, d.grab);
        let p = screen_point(self, x, y);
        self.tab_out_forget();
        let target = window_at(self.hwnd, p);
        let place = self.tab_place(idx).unwrap_or(Place::Computer);
        let inspected = self.inspected(idx);
        let last = self.explorer.tabs.len() < 2 && self.dual.is_none();
        // (A pane its only tab leaves goes with its Inspector.)
        let left = self.explorer.tabs.len() > 1 && inspected.is_some();
        // The strip's own drag ends here (nothing moves within it).
        self.explorer.strip.drag = None;
        self.tab_drop.target = None;
        let card = self.tab_drop.card.take();
        self.explorer.strip.animate();
        match target {
            Some(h) => {
                let boxed = Box::into_raw(Box::<MovedTab>::new((place, inspected)));
                unsafe {
                    if PostMessageW(Some(h), WM_TAB_ADOPT, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                        drop(Box::from_raw(boxed));
                        return true;
                    }
                }
                if last {
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                } else {
                    self.close_tab(idx);
                    if left {
                        self.leave_inspector();
                    }
                }
            }
            // Its own window, unless it's the only tab (then the window stays where it is: drag it by the strip).
            None if !last => {
                self.close_tab(idx);
                if left {
                    self.leave_inspector();
                }
                let s = self.scale();
                let at = POINT { x: p.x - (grab * s).round() as i32 - (super::explorer_view::RAIL_W * s) as i32, y: p.y - (TITLE_H * s / 2.0) as i32 };
                self.new_window_at(place, at, inspected);
            }
            None => {
                let spec = self.tab_spec(idx);
                let id = spec.id;
                self.land_tab(card, spec, id);
            }
        }
        self.invalidate();
        true
    }

    /// `WM_TAB_HOVER`: a tab from another window is over this one (or has gone).
    pub(super) fn on_tab_hover(&mut self, over: bool) {
        if over && !self.view_only {
            self.show_toast("Let go to move the tab here", false);
        }
    }

    /// `WM_TAB_ADOPT`: a tab dropped here from another window opens as a tab of this one, in front: of the pane it was let
    /// go over, where on its strip it was if that's where.
    pub(super) fn on_tab_adopt(&mut self, place: Place, inspected: Option<Inspected>) {
        if self.view_only {
            return self.new_window(Some(place));
        }
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        let s = self.scale();
        let at = (p.x as f32 / s, p.y as f32 / s);
        let inside = !self.outside(at.0, at.1);
        if inside && let Some(k) = self.pane_at(at.0, at.1) {
            self.focus_key(k);
        }
        let slot = self.explorer.strip.slot_at(at.0, at.1).filter(|_| inside);
        self.new_tab(Some(place));
        let e = &mut self.explorer;
        if let Some(slot) = slot {
            let t = e.tabs.remove(e.active_tab);
            e.active_tab = slot.min(e.tabs.len());
            e.tabs.insert(e.active_tab, t);
            self.save_tabs();
        }
        if inside {
            let spec = self.tab_spec(self.explorer.active_tab);
            let id = spec.id;
            self.land_tab(Some(super::panes::card_at(at)), spec, id);
        }
        if let Some(i) = inspected {
            self.inspect_again(i, false);
        }
        if !multi::test_run() {
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        self.invalidate();
    }
}
