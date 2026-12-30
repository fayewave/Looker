//! Tabs dragged out of their window: let go over another explorer window, the tab moves into that
//! window (and that window comes forward); let go anywhere else outside the window, it opens in a new window there, its
//! tab strip under the pointer. While the tab is over another Looker window, that window shows the drop points it would
//! for a tab of its own (`App::tab_guest`; 2026-12-24, it was a toast), and the card under the pointer says what
//! letting go does (app/dragghost.rs). A window's last tab moved into another closes the window it left.
//!
//! Windows of one process on one thread: the tab's place goes over in a posted message (`WM_TAB_ADOPT`, boxed).

use super::*;
use crate::explorer::Place;

/// Posted to a window a dragged tab is over, each time it moves (wparam: 1 + how far into the tab it's held, lparam: the
/// screen point), and once it has left (0).
pub(super) const WM_TAB_HOVER: u32 = WM_APP + 49;
/// Posted to the window a tab was dropped on, with a boxed `MovedTab` in lparam.
pub(super) const WM_TAB_ADOPT: u32 = WM_APP + 50;

/// What `WM_TAB_ADOPT` carries: the tab's place, the Inspector it had open, and where it was let go of (a screen point, and
/// how far into the tab it was held).
pub(super) struct MovedTab {
    place: Place,
    inspected: Option<Inspected>,
    at: POINT,
    grab: f32,
}

/// The window a tab is over would open a new pane for it, not add it to one: the card says so.
static GUEST_SPLITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn guest_splits(yes: bool) {
    GUEST_SPLITS.store(yes, std::sync::atomic::Ordering::Relaxed);
}

/// The Inspector as a tab leaves with it open (it was closed where the tab landed): its panels, and
/// the file or folder it shows (true: a placeholder's, with no picture of its own).
pub(super) struct Inspected {
    panels: crate::settings::Panels,
    file: Option<(PathBuf, bool)>,
    /// The photo's turn, not saved yet.
    pub(super) turns: u8,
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

/// Whether window `h` shows at screen point `p`.
fn under(h: HWND, p: POINT) -> bool {
    unsafe {
        let mut r = RECT::default();
        IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }
}

/// The other explorer window (not a Looker View window) under screen point `p`, if one is there.
fn window_at(me: HWND, p: POINT, ghost: Option<HWND>) -> Option<HWND> {
    let looker: Vec<isize> = multi::explorer_windows().into_iter().filter(|&h| h != me.0 as isize).collect();
    if looker.is_empty() {
        return None;
    }
    unsafe {
        let mut top = GetAncestor(WindowFromPoint(p), GA_ROOT);
        // (The card's own window lets the pointer through; should Windows name it all the same, what's under it.)
        while ghost == Some(top) || (ghost.is_some() && !under(top, p)) {
            match GetWindow(top, GW_HWNDNEXT) {
                Ok(next) => top = next,
                Err(_) => return None,
            }
        }
        if looker.contains(&(top.0 as isize)) {
            return Some(top);
        }
        // Test runs keep their windows at the bottom, under everything: by rectangle there.
        if multi::test_run() {
            for h in looker {
                if under(HWND(h as _), p) {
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
        Some(Inspected { panels: crate::settings::Panels::of(&self.settings), file: shown(), turns: if self.rotating.is_none() { self.turns } else { 0 } })
    }

    /// What its tab's Inspector hasn't saved goes with it: a text's changes, a photo's turn (it opened from the file,
    /// without them).
    pub(super) fn give_unsaved(&mut self, i: Option<&Inspected>) {
        if let Some((p, false)) = i.and_then(|i| i.file.as_ref()) {
            self.text.give_away(p);
            self.turn_gone = self.turns != 0 && self.rotating.is_none();
        }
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
            Some((p, false)) if !shows => {
                self.open_file(p);
                if i.turns != 0 {
                    self.turn_to(i.turns);
                }
            }
            _ => {}
        }
        self.explorer.focused = true;
        settings::save(&self.settings);
        self.invalidate();
    }

    /// Whether client DIPs `(x, y)` are outside this window.
    pub(super) fn outside(&self, x: f32, y: f32) -> bool {
        let (w, h) = self.size_dip();
        x < 0.0 || y < 0.0 || x >= w || y >= h
    }

    /// The card's window, if it's been made.
    fn ghost(&self) -> Option<HWND> {
        self.drag_ghost.as_ref().map(|d| d.hwnd)
    }

    /// A tab drag moved: outside the window, the window under the pointer hears where the tab is.
    pub(super) fn tab_out_move(&mut self, x: f32, y: f32) {
        let grab = self.explorer.strip.drag.as_ref().filter(|d| d.active).map(|d| d.grab);
        let p = screen_point(self, x, y);
        let target = if grab.is_some() && self.outside(x, y) { window_at(self.hwnd, p, self.ghost()) } else { None };
        if self.tab_out_target != target.map(|h| h.0 as isize) {
            self.tab_out_forget();
            guest_splits(false);
        }
        if let (Some(h), Some(grab)) = (target, grab) {
            unsafe {
                let _ = PostMessageW(Some(h), WM_TAB_HOVER, WPARAM(1 + grab.max(0.0) as usize), LPARAM((((p.y as u16 as u32) << 16) | p.x as u16 as u32) as isize));
            }
        }
        self.tab_out_target = target.map(|h| h.0 as isize);
    }

    /// What letting go of the tab outside the window does, for its card.
    pub(super) fn tab_out_says(&self) -> &'static str {
        if self.tab_out_target.is_some() {
            return if GUEST_SPLITS.load(std::sync::atomic::Ordering::Relaxed) { "Release to open in a new pane" } else { "Release to move to this window" };
        }
        if self.explorer.tabs.len() < 2 && self.dual.is_none() { "Release to put it back" } else { "Release to open a new window" }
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
        let target = window_at(self.hwnd, p, self.ghost());
        // (The one it goes to keeps its drop points up until the tab's there.)
        if self.tab_out_target.take_if(|h| target.is_some_and(|t| t.0 as isize == *h)).is_none() {
            self.tab_out_forget();
        }
        self.hide_ghost();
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
                self.give_unsaved(inspected.as_ref());
                let boxed = Box::into_raw(Box::new(MovedTab { place, inspected, at: p, grab }));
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
                    self.leave_tab(idx);
                    if left {
                        self.leave_inspector();
                    }
                }
            }
            // Its own window, unless it's the only tab (then the window stays where it is: drag it by the strip).
            None if !last => {
                self.give_unsaved(inspected.as_ref());
                self.leave_tab(idx);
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

    /// Screen point `p` in client DIPs.
    fn client_point(&self, mut p: POINT) -> (f32, f32) {
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        let s = self.scale();
        (p.x as f32 / s, p.y as f32 / s)
    }

    /// `WM_TAB_HOVER`: a tab from another window is over this one (or has gone).
    pub(super) fn on_tab_hover(&mut self, held: usize, at: isize) {
        if held == 0 || self.view_only {
            if self.tab_guest.take().is_some() {
                self.tab_drop.target = None;
                self.fade_tint();
            }
        } else {
            let p = POINT { x: at as u16 as i16 as i32, y: (at >> 16) as u16 as i16 as i32 };
            let (x, y) = self.client_point(p);
            self.tab_guest = Some((x, y, (held - 1) as f32));
        }
        self.invalidate();
    }

    /// `WM_TAB_ADOPT`: a tab dropped here from another window goes where this one's drop points said: into the pane it was
    /// let go over, where on its strip it was if that's where, or a new pane. Off the panes, into the one with the keys.
    pub(super) fn on_tab_adopt(&mut self, moved: MovedTab) {
        use super::panes::Drop;
        let MovedTab { place, inspected, at, grab } = moved;
        if self.view_only {
            return self.new_window(Some(place));
        }
        let at = self.client_point(at);
        // The drop points as of where it was let go.
        if self.tab_guest.replace((at.0, at.1, grab)).is_none_or(|g| (g.0, g.1) != at) || self.tab_drop.target.is_none() {
            self.render();
        }
        if let Some(Drop::Join { pane } | Drop::Strip { pane, .. }) = self.tab_drop.target {
            self.picture_under(pane);
        }
        self.tab_guest = None;
        match self.tab_drop.target.take() {
            Some(at @ (Drop::Split { .. } | Drop::Between { .. })) => self.split_new(at, place),
            drop => {
                let slot = match drop {
                    Some(Drop::Strip { pane, slot }) => {
                        self.focus_key(pane);
                        Some(slot)
                    }
                    Some(Drop::Join { pane }) => {
                        self.focus_key(pane);
                        None
                    }
                    _ => None,
                };
                self.new_tab(Some(place));
                if let Some(slot) = slot {
                    let e = &mut self.explorer;
                    let t = e.tabs.remove(e.active_tab);
                    e.active_tab = slot.min(e.tabs.len());
                    e.tabs.insert(e.active_tab, t);
                    self.save_tabs();
                }
            }
        }
        let spec = self.tab_spec(self.explorer.active_tab);
        let id = spec.id;
        self.land_tab(Some(super::panes::card_at(at)), spec, id);
        self.settle_drop(true);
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
