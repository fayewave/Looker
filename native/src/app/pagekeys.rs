//! Settings (and the Subtitle styles) by keyboard. Tab goes through what the card has, in the order it's drawn: the search box,
//! the section showing, its rows' controls, the close button. Enter or Space presses the control with the ring; the arrow keys pick
//! a section, step a stepper, or scroll the rows. A row out of sight is a stop too: the page scrolls to it.

use super::page::LIMBO;
use super::presets::PresetList;
use super::*;

/// A control Tab stops at: where it was drawn, and whether it's among the rows that scroll.
pub(super) type Stop = (Hit, D2D_RECT_F, bool);

/// The steppers' width, buttons and all (a stepper's stop is the value between them).
const STEPPER_W: f32 = 120.0;
/// How far a stop keeps from the top and bottom of the rows as they scroll to it.
const REVEAL_ROOM: f32 = 44.0;

/// The value of a stepper.
fn is_stepper(h: Hit) -> bool {
    matches!(h, Hit::TextSizeStep(2) | Hit::UiScaleStep(2) | Hit::SpacingStep(2) | Hit::SlideStep(2) | Hit::VolumeStep(2) | Hit::ScrollStep(_, 2) | Hit::StyleStep(_, 2))
}

fn is_box(h: Hit) -> bool {
    matches!(h, Hit::FindBox | Hit::KeyFind | Hit::FileTypeBox)
}

/// The stop after (or before) the one at `at` of `n`, round the ends. `None`: the first (or last).
pub(super) fn next(at: Option<usize>, n: usize, forward: bool) -> usize {
    match (at, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    }
}

impl App {
    pub(super) fn is_page_stop(&self, h: Hit) -> bool {
        match h {
            // One stop for the list of sections (or styles): the arrow keys pick among them.
            Hit::PageNav(i) => self.page_section_shown() == Some(i as usize),
            Hit::PresetRow(PresetList::SubStyles, i) => self.preset_current(PresetList::SubStyles) == i as usize,
            Hit::PresetAct(PresetList::SubStyles, _)
            | Hit::PageClose
            | Hit::Toggle(_)
            | Hit::IndexDrive(_)
            | Hit::Combo(_)
            | Hit::ThemeBox(_)
            | Hit::PageLink(_)
            | Hit::Revert(_)
            | Hit::KeyBox(..)
            | Hit::KeyReset(_)
            | Hit::FileTypeAdd(_)
            | Hit::FileOpener(_)
            | Hit::FileKind(_)
            | Hit::FileTypeBack(_)
            | Hit::FileTypeRemove(_)
            | Hit::FindOpen(_)
            | Hit::NoteFold(_)
            | Hit::StyleScene(_)
            | Hit::StyleColour(_) => true,
            _ => is_box(h) || is_stepper(h),
        }
    }

    /// Notes the stops among the hits the card added, the rows' (from `rows_at`, before what's out of `view` is dropped) with the
    /// rest.
    pub(super) fn keep_stops(&mut self, rows_at: usize, view: D2D_RECT_F) {
        let Some(from) = self.page.as_ref().map(|p| p.hits_from) else { return };
        let mut stops: Vec<Stop> = Vec::new();
        for (i, (h, r)) in self.hits.items().iter().enumerate().skip(from) {
            if r.top > LIMBO / 2.0 && self.is_page_stop(*h) && !stops.iter().any(|s| s.0 == *h) {
                stops.push((*h, *r, i >= rows_at));
            }
        }
        // A search's links to its sections are drawn after the rows: each comes before the rows it's over or beside.
        for i in 0..stops.len() {
            if matches!(stops[i].0, Hit::FindOpen(_)) {
                let top = stops[i].1.top - 40.0;
                if let Some(to) = stops[..i].iter().position(|s| s.2 && s.1.bottom > top) {
                    stops[to..=i].rotate_right(1);
                }
            }
        }
        // A style's Discard and Save, and the close button, are drawn before the rows but come after them.
        stops.sort_by_key(|s| match s.0 {
            Hit::PresetAct(_, presets::act::DISCARD | presets::act::SAVE) => 1,
            Hit::PageClose => 2,
            _ => 0,
        });
        let Some(p) = &mut self.page else { return };
        // The one with the ring went (a setting put back to its default takes the button with it): the one before it has it.
        if let Some(k) = p.kb {
            match stops.iter().position(|s| s.0 == k) {
                Some(i) => p.kb_at = i,
                None => p.kb = stops.get(p.kb_at.saturating_sub(1)).filter(|_| p.kb_on).map(|s| s.0),
            }
        }
        p.stops = stops;
        p.rows_view = view;
    }

    /// The control the keys go to: a text box that has them, else the one Tab (or a press) went to last.
    pub(super) fn page_focus(&self) -> Option<Hit> {
        let p = self.page.as_ref()?;
        if self.find_focused() {
            return Some(if p.on_add { Hit::FileTypeBox } else if p.on_keys { Hit::KeyFind } else { Hit::FindBox });
        }
        p.kb
    }

    /// The ring round the control the keys go to (a text box has its own).
    pub(super) fn draw_page_ring(&self, g: &Gfx) {
        let Some(p) = self.page.as_ref().filter(|p| p.open && p.kb_on) else { return };
        let Some(&(h, r, scrolls)) = p.stops.iter().find(|s| Some(s.0) == p.kb).filter(|s| !is_box(s.0)) else { return };
        if self.find_focused() {
            return;
        }
        let r = match h {
            _ if is_stepper(h) => {
                let d = (STEPPER_W - (r.right - r.left)) / 2.0;
                D2D_RECT_F { left: r.left - d, right: r.right + d, ..r }
            }
            Hit::Toggle(_) | Hit::IndexDrive(_) | Hit::FileKind(_) => D2D_RECT_F { left: r.left - 8.0, right: r.right + 8.0, top: r.top + 2.0, bottom: r.bottom - 2.0 },
            _ => r,
        };
        if scrolls {
            // (A little over the top, where a search's first link is.)
            g.push_clip(D2D_RECT_F { top: p.rows_view.top - 3.0, ..p.rows_view });
        }
        ui::focus_ring(g, r, ui::CONTROL_R);
        if scrolls {
            g.pop_clip();
        }
    }

    /// A key while Settings (or the Subtitle styles) is up, before its text boxes see it. True when it used the key.
    pub(super) fn page_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        if ctrl {
            return false;
        }
        if vk == VK_TAB {
            self.page_tab(!shift);
            return true;
        }
        if self.find_focused() {
            return false;
        }
        let Some((kb, on)) = self.page.as_ref().map(|p| (p.kb.filter(|_| p.kb_on), p.kb_on)) else { return false };
        match (vk, kb) {
            (VK_RETURN | VK_SPACE, Some(h)) => {
                // (Space's character isn't for the search box, and a held key presses once.)
                if vk == VK_SPACE && input::char_waiting(self.hwnd) {
                    crate::keys::eat_char(true);
                }
                if !self.key_held {
                    self.page_press(h);
                }
            }
            (VK_DELETE | VK_BACK, Some(Hit::KeyBox(i, n))) => {
                if keys::Cmd::from_index(i).is_some_and(|c| c.keys()[n as usize].is_some()) {
                    self.keybind_click(Hit::KeyOff(i, n));
                }
            }
            (VK_LEFT | VK_RIGHT, Some(h)) if is_stepper(h) => self.page_step(h, (vk == VK_RIGHT) as u8),
            (VK_UP | VK_DOWN, Some(Hit::PageNav(i))) => {
                let to = if vk == VK_UP { i.saturating_sub(1) } else { i + 1 };
                self.page_section(to as usize);
                let now = self.page_section_shown().map_or(0, |i| i as u8);
                if let Some(p) = &mut self.page {
                    p.kb = Some(Hit::PageNav(now));
                    p.kb_on = true;
                }
            }
            (VK_UP | VK_DOWN, Some(Hit::PresetRow(list, i))) => {
                self.preset_row(list, if vk == VK_UP { (i as usize).saturating_sub(1) } else { i as usize + 1 });
                let now = self.preset_current(list) as u8;
                if let Some(p) = &mut self.page {
                    p.kb = Some(Hit::PresetRow(list, now));
                }
            }
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END, _) => {
                let Some(p) = &mut self.page else { return true };
                let screen = (p.view_h - 40.0).max(40.0);
                let to = match vk {
                    VK_UP => p.target - 60.0,
                    VK_DOWN => p.target + 60.0,
                    VK_PRIOR => p.target - screen,
                    VK_NEXT => p.target + screen,
                    VK_HOME => 0.0,
                    _ => p.max_scroll(),
                };
                p.target = to.clamp(0.0, p.max_scroll());
            }
            _ => return on && vk == VK_RETURN,
        }
        self.invalidate();
        true
    }

    /// Tab, or Shift+Tab: the next control, brought into view.
    fn page_tab(&mut self, forward: bool) {
        let at = self.page_focus();
        let Some(p) = &self.page else { return };
        if p.stops.is_empty() {
            return;
        }
        let i = next(at.and_then(|h| p.stops.iter().position(|s| s.0 == h)), p.stops.len(), forward);
        let stop = p.stops[i];
        self.page_focus_on(stop, i);
    }

    fn page_focus_on(&mut self, (h, r, scrolls): Stop, i: usize) {
        self.hide_tooltip();
        match h {
            Hit::FindBox => self.set_find_focus(true),
            Hit::KeyFind => self.set_key_find_focus(),
            Hit::FileTypeBox => self.set_add_focus(),
            _ => self.set_find_focus(false),
        }
        let Some(p) = &mut self.page else { return };
        (p.kb, p.kb_at, p.kb_on) = (Some(h), i, true);
        if scrolls {
            // (Its place is where it was drawn, `pos` down; the rows may still be on their way to `target`.)
            let (top, bottom) = (r.top - p.rows_view.top + p.pos, r.bottom - p.rows_view.top + p.pos);
            if top - REVEAL_ROOM < p.target {
                p.target = top - REVEAL_ROOM;
            } else if bottom + REVEAL_ROOM > p.target + p.view_h {
                p.target = bottom + REVEAL_ROOM - p.view_h;
            }
            p.target = p.target.clamp(0.0, p.max_scroll());
        }
        self.invalidate();
    }

    /// Enter or Space on a control: it's clicked in its middle, as the pointer would.
    fn page_press(&mut self, h: Hit) {
        match h {
            Hit::FindBox => return self.set_find_focus(true),
            Hit::KeyFind => return self.set_key_find_focus(),
            Hit::FileTypeBox => return self.set_add_focus(),
            _ if is_stepper(h) => return,
            _ => {}
        }
        // Still scrolling to it: it goes there at once.
        if let Some(p) = &mut self.page
            && p.pos != p.target
        {
            p.pos = p.target;
            p.vel = 0.0;
            self.render();
        }
        let Some(r) = self.hits.rect_of(h) else { return };
        let (dialog, menu) = (self.dialog.is_some(), self.menu.is_some());
        self.press_in(r);
        if let Some(p) = &mut self.page {
            (p.kb, p.kb_on) = (Some(h), true);
        }
        // What it opened is the keys' too.
        if let Some((_, d)) = self.dialog.as_mut().filter(|_| !dialog) {
            d.focus_visible = true;
        }
        if let Some((_, m)) = self.menu.as_mut().filter(|_| !menu) {
            m.cursor = m.entries.iter().position(|e| matches!(e, ui::Entry::Item(it) if it.enabled && it.check == Some(true))).or(m.entries.iter().position(|e| matches!(e, ui::Entry::Item(it) if it.enabled)));
        }
        self.invalidate();
    }

    /// Presses and releases in the middle of `r`, and leaves the pointer where it was. Handled here and now, not posted: the real
    /// pointer is elsewhere, and its WM_MOUSELEAVE landing between a posted press and release lost the click.
    pub(super) fn press_in(&mut self, r: D2D_RECT_F) {
        let s = self.scale();
        let at = |x: f32, y: f32| LPARAM((((y * s) as i32 as u16 as u32) << 16 | (x * s) as i32 as u16 as u32) as isize);
        let was = at(self.mouse.0, self.mouse.1);
        let lp = at((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        unsafe {
            self.handle(WM_MOUSEMOVE, WPARAM(0), lp);
            self.handle(WM_LBUTTONDOWN, WPARAM(0x0001), lp);
            self.handle(WM_LBUTTONUP, WPARAM(0), lp);
            self.handle(WM_MOUSEMOVE, WPARAM(0), was);
        }
    }

    /// The stepper `h` belongs to, a step down (0) or up (1).
    pub(super) fn page_step(&mut self, h: Hit, k: u8) {
        match h {
            Hit::TextSizeStep(_) => self.text_size_step(k),
            Hit::UiScaleStep(_) => self.ui_scale_step(k),
            Hit::SpacingStep(_) => self.spacing_step(k),
            Hit::SlideStep(_) => self.slideshow_step(k),
            Hit::VolumeStep(_) => self.volume_step(k),
            Hit::ScrollStep(w, _) => self.scroll_speed_step(w, k),
            Hit::StyleStep(n, _) => self.style_step(n, k),
            _ => {}
        }
    }

    /// A press with the pointer on the card: Tab goes on from there, with no ring until it does.
    pub(super) fn page_pressed(&mut self, h: Option<Hit>) {
        let stop = h.filter(|h| self.is_page_stop(*h));
        if let Some(p) = &mut self.page {
            p.kb_on = false;
            if let Some(i) = stop.and_then(|h| p.stops.iter().position(|s| s.0 == h)) {
                (p.kb, p.kb_at) = (stop, i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next;

    #[test]
    fn tab_goes_round() {
        assert_eq!(next(None, 3, true), 0);
        assert_eq!(next(None, 3, false), 2);
        assert_eq!(next(Some(2), 3, true), 0);
        assert_eq!(next(Some(0), 3, false), 2);
        assert_eq!(next(Some(1), 3, true), 2);
    }
}
