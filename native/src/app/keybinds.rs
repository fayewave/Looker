//! Settings' Keybinds: a row for every command in `keys.rs` with its two keys in boxes, as games have
//! them. Clicking a box waits for the next key and puts it there; the \u{d7} in it takes the key away, and a changed row has
//! a button back to its defaults. A key another command has is asked about first.

use super::page::{Rows, right_part};
use super::*;
use crate::keys::{ALL, Group, Keys};

const BOX_W: f32 = 142.0;
const BOX_GAP: f32 = 8.0;
/// The button back to the defaults, left of the boxes.
const RESET_W: f32 = 28.0;
/// The search box of Keybinds and Default apps.
pub(super) const SECTION_FIND_H: f32 = 32.0;

/// Every word typed in Keybinds' search box is in the command's name, its search words or one of its keys.
fn keybind_matches(cmd: Cmd, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let keys: Vec<String> = cmd.keys().into_iter().flatten().map(Chord::text).collect();
    let hay = format!("{} {} {}", cmd.label(), crate::keys::search_words(cmd), keys.join(" ")).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

impl App {
    pub(super) fn page_keybinds(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, open: bool) {
        // Its own search box above the rows (`section_find_box`), not in a search through every section.
        let words: Vec<String> = if rows.searching() {
            Vec::new()
        } else {
            self.page.as_ref().map(|p| p.key_find.edit.text().to_lowercase().split_whitespace().map(str::to_string).collect()).unwrap_or_default()
        };
        if !rows.searching() {
            rows.short_names();
        }
        let mut first = true;
        for group in Group::ALL {
            let cmds: Vec<Cmd> = ALL.iter().filter(|d| d.group == group && keybind_matches(d.cmd, &words)).map(|d| d.cmd).collect();
            if cmds.is_empty() {
                continue;
            }
            let head = rows.heading(g, group.label());
            if first && !self.settings.keybinds.is_empty() && !rows.searching() && words.is_empty() {
                self.heading_link(g, head, "Reset all", Hit::PageLink(super::page::link::KEYS_RESET), open);
            }
            first = false;
            for cmd in cmds {
                self.keybind_row(g, rows, cmd, view, open);
            }
        }
        if first && !words.is_empty() {
            rows.note(g, "No command has that name or key. Try fewer letters, or a key's name such as F11.");
        }
    }

    /// The search box over the rows: with the magnifier in it and a clear button
    /// once it has words (as the sidebar's). File types has one too, with its own `hint`.
    pub(super) fn section_find_box(&mut self, g: &Gfx, x: f32, y: f32, w: f32, hint: &str, open: bool) {
        let t = theme::raised();
        let bx = rect(x, g.snap(y), w, SECTION_FIND_H);
        let focused = self.find_focused() && self.page.as_ref().is_some_and(|p| p.on_keys);
        if open {
            self.hits.add(Hit::KeyFind, bx);
        }
        let hov = self.state(Hit::KeyFind, open).hover;
        if let Some(p) = &mut self.page {
            p.key_find.draw_box(g, bx, ui::CONTROL_R, t, focused, hov);
        }
        g.text(&[0xE721], &g.fonts.body_icons, rect(bx.left + 4.0, bx.top, 24.0, 32.0), rgb(t.icon), Align::Center);
        let empty = self.page.as_ref().is_none_or(|p| p.key_find.edit.units().is_empty());
        let tr = rect(bx.left + 24.0, bx.top + 2.0, bx.right - bx.left - if empty { 28.0 } else { 52.0 }, 28.0);
        if !empty {
            let c = rect(bx.right - 28.0, bx.top + 4.0, 24.0, 24.0);
            if open {
                self.hits.add(Hit::KeyFindClear, c);
            }
            let st = self.state(Hit::KeyFindClear, open);
            let fg = ui::button_frame(g, c, ui::Kind::Subtle, &st);
            g.text(&[0xE894], &g.fonts.small_icons, c, fg, Align::Center);
        }
        if let Some(p) = &mut self.page {
            p.key_find_rect = tr;
            let caret = p.key_find.draw_text(g, tr, t, focused, None);
            if focused {
                self.caret_rect = caret;
            }
        }
        if empty {
            let ph = rect(tr.left + ui::FIELD_PAD + 2.0, bx.top, tr.right - tr.left - ui::FIELD_PAD - 2.0, 32.0);
            ui::label(g, hint, &g.fonts.body, ph, theme::mix(t.placeholder, t.field, 0.35), Align::Left);
        }
    }

    fn keybind_row(&mut self, g: &Gfx, rows: &mut Rows, cmd: Cmd, view: D2D_RECT_F, open: bool) {
        let (waiting, note) = self.page.as_ref().map_or((None, None), |p| (p.recording.filter(|r| r.0 == cmd).map(|r| r.1), p.key_note.as_ref().filter(|n| n.0 == cmd).map(|n| n.1.clone())));
        // Narrower boxes where the two and the button beside them wouldn't fit.
        let box_w = BOX_W.min(((rows.w - RESET_W - 6.0 - BOX_GAP) / 2.0).floor());
        let boxes = box_w * 2.0 + BOX_GAP;
        rows.keys(crate::keys::search_words(cmd));
        let r = rows.row_room(g, cmd.label(), &note.unwrap_or_default(), boxes + RESET_W + 20.0);
        let b = right_part(r, boxes, 30.0);
        let (left, top) = (g.snap(b.left), g.snap(b.top));
        let back = rect(left - RESET_W - 6.0, top + 1.0, RESET_W, RESET_W);
        // Out of sight (scrolled, or a search left it out): nothing to draw. Tab still stops at it.
        if r.bottom < view.top || r.top > view.bottom {
            if open {
                for n in 0..2u8 {
                    self.hits.add(Hit::KeyBox(cmd as u8, n), rect(left + n as f32 * (box_w + BOX_GAP), top, box_w, 30.0));
                }
                if cmd.is_changed() {
                    self.hits.add(Hit::KeyReset(cmd as u8), back);
                }
            }
            return;
        }
        let keys = cmd.keys();
        for n in 0..2u8 {
            let b = rect(left + n as f32 * (box_w + BOX_GAP), top, box_w, 30.0);
            self.keybind_box(g, cmd, n, keys[n as usize], waiting == Some(n), b, open);
        }
        if cmd.is_changed() && waiting.is_none() {
            let id = Hit::KeyReset(cmd as u8);
            if open {
                self.hits.add(id, back);
            }
            let st = self.state(id, open);
            let fg = ui::button_frame(g, back, ui::Kind::Subtle, &st);
            g.text(&[0xE7A7], &g.fonts.body_icons, back, fg, Align::Center);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn keybind_box(&mut self, g: &Gfx, cmd: Cmd, n: u8, key: Option<Chord>, waiting: bool, b: D2D_RECT_F, open: bool) {
        let t = theme::raised();
        let id = Hit::KeyBox(cmd as u8, n);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        g.fill_round(b, ui::CONTROL_R, ui::control_fill_at(theme::t(), if st.pressed { 2.0 } else { st.hover }));
        if waiting {
            ui::field_ring(g, b, ui::CONTROL_R, 1.0);
        }
        let (text, colour, room) = match key {
            _ if waiting && b.right - b.left < BOX_W => ("Press a key".to_string(), t.label, 14.0),
            _ if waiting => ("Press a key, or Esc".to_string(), t.label, 14.0),
            Some(k) => (k.text(), t.text, 38.0),
            None => ("\u{2013}".to_string(), t.label, 38.0),
        };
        g.text(&wide(&text), &g.fonts.body, rect(b.left + 10.0, b.top, b.right - b.left - room, 30.0), rgb(colour), Align::Left);
        if key.is_some() && !waiting {
            let off = rect(b.right - 27.0, b.top + 3.0, 24.0, 24.0);
            let id = Hit::KeyOff(cmd as u8, n);
            if open {
                self.hits.add(id, off);
            }
            let st = self.state(id, open);
            let fg = ui::button_frame(g, off, ui::Kind::Subtle, &st);
            g.text(&[0xE894], &g.fonts.small_icons, off, fg, Align::Center);
        }
    }

    pub(super) fn keybind_tooltip(h: Hit) -> Option<String> {
        match h {
            Hit::KeyOff(..) => Some("Clear".into()),
            Hit::KeyReset(i) => Cmd::from_index(i).map(|c| format!("Back to {}", crate::keys::list(c.default_keys().into_iter().flatten()))),
            _ => None,
        }
    }

    pub(super) fn keybind_click(&mut self, h: Hit) {
        let (Hit::KeyBox(i, _) | Hit::KeyOff(i, _) | Hit::KeyReset(i)) = h else { return };
        let Some(cmd) = Cmd::from_index(i) else { return };
        match h {
            Hit::KeyBox(_, n) => {
                let was = self.page.as_ref().is_some_and(|p| p.recording == Some((cmd, n)));
                self.set_find_focus(false);
                self.keybind_wait((!was).then_some((cmd, n)));
                if !was {
                    self.a11y_say(&format!("Press a key for {}. Escape leaves it as it is.", cmd.label()));
                }
            }
            Hit::KeyOff(_, n) => {
                let mut keys = cmd.keys();
                keys[n as usize] = None;
                self.keybind_set(cmd, keys, &[]);
            }
            _ => self.keybind_want(cmd, cmd.default_keys()),
        }
    }

    /// Waits for a key for one of `cmd`'s boxes, or stops waiting.
    fn keybind_wait(&mut self, r: Option<(Cmd, u8)>) {
        if let Some(p) = &mut self.page {
            p.recording = r;
            p.key_note = None;
        }
        self.hide_tooltip();
        self.invalidate();
    }

    /// Messages while a keybind waits for its key: the key is its own, whatever it does elsewhere, and a press anywhere
    /// but on its box stops the wait.
    pub(super) fn keybind_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (cmd, n) = self.page.as_ref().filter(|p| p.open && self.dialog.is_none())?.recording?;
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                crate::keys::eat_char(true);
                // (Enter or Space that started the wait, still held.)
                if lp.0 & (1 << 30) != 0 {
                    return Some(LRESULT(0));
                }
                // Held modifiers wait for the key they go with; a held key's repeats count once.
                if matches!(vk, VK_CONTROL | VK_SHIFT | VK_MENU | VK_LWIN | VK_RWIN | VK_CAPITAL | VK_NUMLOCK | VK_SCROLL | VK_PROCESSKEY | VK_PACKET) {
                    return Some(LRESULT(0));
                }
                let k = Chord::now(vk);
                if vk == VK_ESCAPE && !k.ctrl && !k.alt {
                    self.keybind_wait(None);
                } else if k.alt && vk == VK_F4 {
                    self.keybind_wait(None);
                    return None;
                } else {
                    self.keybind_try(cmd, n, k);
                }
                Some(LRESULT(0))
            }
            WM_CHAR | WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP => Some(LRESULT(0)),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                let (x, y) = self.dip_from_lparam(lp);
                if self.hit(x, y) != Some(Hit::KeyBox(cmd as u8, n)) {
                    self.keybind_wait(None);
                }
                None
            }
            _ => None,
        }
    }

    /// `key` goes into `cmd`'s box `n`, or its row says why it can't. From its other box it moves over.
    fn keybind_try(&mut self, cmd: Cmd, n: u8, key: Chord) {
        self.keybind_wait(None);
        if let Some(why) = crate::keys::refuse(cmd, key) {
            self.a11y_say(&why);
            if let Some(p) = &mut self.page {
                p.key_note = Some((cmd, why));
            }
            return;
        }
        let mut keys = cmd.keys().map(|k| k.filter(|k| *k != key));
        keys[n as usize] = Some(key);
        self.keybind_want(cmd, keys);
    }

    /// `cmd` gets `keys`: at once if they're free, asked first if another command has one.
    fn keybind_want(&mut self, cmd: Cmd, keys: Keys) {
        let lose = Self::keybind_losers(cmd, keys);
        if lose.is_empty() {
            return self.keybind_set(cmd, keys, &[]);
        }
        let names: Vec<String> = lose.iter().map(|c| format!("\u{201C}{}\u{201D}", c.label())).collect();
        let taken: Vec<Chord> = keys.into_iter().flatten().filter(|k| lose.iter().any(|c| c.keys().contains(&Some(*k)))).collect();
        let (one, them) = (lose.len() == 1, if taken.len() == 1 { "it" } else { "them" });
        let k = crate::keys::list(taken);
        let body = format!("{} {} {k} now and would lose {them}.", names.join(" and "), if one { "uses" } else { "use" });
        let buttons = vec![ui::DialogButton::new(if them == "it" { "Use it here" } else { "Use them here" }, actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::KeyTaken(cmd, keys), ui::Dialog::new(format!("Use {k} for \u{201C}{}\u{201D}?", cmd.label()), body, buttons, 0, true));
    }

    /// The commands that would lose a key to `cmd`.
    fn keybind_losers(cmd: Cmd, keys: Keys) -> Vec<Cmd> {
        crate::keys::clashes(cmd, keys)
    }

    /// The dialog's "Use it here".
    pub(super) fn keybind_take(&mut self, cmd: Cmd, keys: Keys) {
        self.keybind_set(cmd, keys, &Self::keybind_losers(cmd, keys));
    }

    fn keybind_set(&mut self, cmd: Cmd, keys: Keys, lose: &[Cmd]) {
        self.keybind_wait(None);
        self.settings.keybinds = crate::keys::changed(&self.settings.keybinds, cmd, keys, lose);
        settings::save(&self.settings);
        let now = crate::keys::list(keys.into_iter().flatten());
        self.a11y_say(&format!("{}: {}", cmd.label(), if now.is_empty() { "no key" } else { &now }));
        self.invalidate();
    }

    pub(super) fn confirm_keys_reset(&mut self) {
        let body = "Every command gets the key it came with, and the ones you've set are forgotten.";
        let buttons = vec![ui::DialogButton::serious("Reset", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::KeysReset, ui::Dialog::new("Reset all keybinds?".into(), body.into(), buttons, 1, false));
    }

    pub(super) fn keys_reset(&mut self) {
        self.settings.keybinds.clear();
        settings::save(&self.settings);
        self.keybind_wait(None);
    }
}
