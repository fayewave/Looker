//! Settings' Keybinds: a row for every command in `keys.rs`, its key in a box. Clicking the box waits
//! for the next key and gives it to the command; the \u{d7} in the box turns the key off, and a changed row has a button
//! back to its default. A key another command has is asked about first.

use super::page::{Rows, right_part};
use super::*;
use crate::keys::{ALL, Bind, Group};

const BOX_W: f32 = 172.0;
/// The button back to the default, left of the box.
const RESET_W: f32 = 28.0;

impl App {
    pub(super) fn page_keybinds(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, open: bool) {
        let pro = crate::licence::pro();
        for (n, group) in Group::ALL.into_iter().enumerate() {
            let cmds: Vec<Cmd> = ALL.iter().filter(|d| d.group == group && (pro || !d.cmd.pro())).map(|d| d.cmd).collect();
            if cmds.is_empty() {
                continue;
            }
            let head = rows.heading(g, group.label());
            if n == 0 && !self.settings.keybinds.is_empty() && !rows.searching() {
                self.heading_link(g, head, "Reset all", Hit::PageLink(super::page::link::KEYS_RESET), open);
            }
            for cmd in cmds {
                self.keybind_row(g, rows, cmd, view, open);
            }
        }
    }

    fn keybind_row(&mut self, g: &Gfx, rows: &mut Rows, cmd: Cmd, view: D2D_RECT_F, open: bool) {
        let (waiting, note) = self.page.as_ref().map_or((false, None), |p| (p.recording == Some(cmd), p.key_note.as_ref().filter(|n| n.0 == cmd).map(|n| n.1.clone())));
        let hint = match note {
            Some(n) => n,
            None => cmd.also().map(|k| format!("{} opens it too", k.text())).unwrap_or_default(),
        };
        rows.keys(crate::keys::search_words(cmd));
        let r = rows.row_room(g, cmd.label(), &hint, BOX_W + RESET_W + 20.0, 0.0);
        // Out of sight (scrolled, or a search left it out): nothing to draw or press.
        if r.bottom < view.top || r.top > view.bottom {
            return;
        }
        let t = theme::raised();
        let i = cmd as u8;
        let b = right_part(r, BOX_W, 30.0);
        let b = rect(g.snap(b.left), g.snap(b.top), BOX_W, 30.0);
        let key = crate::keys::accel(cmd);
        let id = Hit::KeyBox(i);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        g.fill_round(b, ui::CONTROL_R, ui::control_fill_at(theme::t(), if st.pressed { 2.0 } else { st.hover }));
        if waiting {
            ui::field_ring(g, b, ui::CONTROL_R, 1.0);
        }
        let (text, colour) = if waiting { ("Press a key, or Esc", rgb(t.label)) } else { key.map_or(("Off", rgb(t.label)), |k| (k, rgb(t.text))) };
        g.text(&wide(text), &g.fonts.body, rect(b.left + 10.0, b.top, BOX_W - if waiting { 20.0 } else { 40.0 }, 30.0), colour, Align::Left);
        if key.is_some() && !waiting {
            let off = rect(b.right - 27.0, b.top + 3.0, 24.0, 24.0);
            let id = Hit::KeyOff(i);
            if open {
                self.hits.add(id, off);
            }
            let st = self.state(id, open);
            let fg = ui::button_frame(g, off, ui::Kind::Subtle, &st);
            g.text(&[0xE894], &g.fonts.small_icons, off, fg, Align::Center);
        }
        if cmd.is_changed() && !waiting {
            let back = rect(b.left - RESET_W - 6.0, b.top + 1.0, RESET_W, RESET_W);
            let id = Hit::KeyReset(i);
            if open {
                self.hits.add(id, back);
            }
            let st = self.state(id, open);
            let fg = ui::button_frame(g, back, ui::Kind::Subtle, &st);
            g.text(&[0xE7A7], &g.fonts.body_icons, back, fg, Align::Center);
        }
    }

    pub(super) fn keybind_tooltip(h: Hit) -> Option<String> {
        match h {
            Hit::KeyOff(_) => Some("Turn off".into()),
            Hit::KeyReset(i) => Cmd::from_index(i).map(|c| format!("Back to {}", c.default_key().text())),
            _ => None,
        }
    }

    pub(super) fn keybind_click(&mut self, h: Hit) {
        let (Hit::KeyBox(i) | Hit::KeyOff(i) | Hit::KeyReset(i)) = h else { return };
        let Some(cmd) = Cmd::from_index(i) else { return };
        match h {
            Hit::KeyBox(_) => {
                let was = self.page.as_ref().is_some_and(|p| p.recording == Some(cmd));
                self.set_find_focus(false);
                self.keybind_wait((!was).then_some(cmd));
                if !was {
                    self.a11y_say(&format!("Press a key for {}. Escape keeps the one it has.", cmd.label()));
                }
            }
            Hit::KeyOff(_) => self.keybind_set(cmd, None, &[]),
            _ => self.keybind_try(cmd, cmd.default_key()),
        }
    }

    /// Waits for a key for `cmd`, or stops waiting.
    fn keybind_wait(&mut self, cmd: Option<Cmd>) {
        if let Some(p) = &mut self.page {
            p.recording = cmd;
            p.key_note = None;
        }
        self.hide_tooltip();
        self.invalidate();
    }

    /// Messages while a keybind waits for its key: the key is its own, whatever it does elsewhere, and a press anywhere
    /// but on its box stops the wait.
    pub(super) fn keybind_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let cmd = self.page.as_ref().filter(|p| p.open && self.dialog.is_none())?.recording?;
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                crate::keys::eat_char(true);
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
                    self.keybind_try(cmd, k);
                }
                Some(LRESULT(0))
            }
            WM_CHAR | WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP => Some(LRESULT(0)),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                let (x, y) = self.dip_from_lparam(lp);
                if self.hit(x, y) != Some(Hit::KeyBox(cmd as u8)) {
                    self.keybind_wait(None);
                }
                None
            }
            _ => None,
        }
    }

    /// `cmd` gets `key`: at once if it's free, asked first if another command has it, or its row says why it can't.
    fn keybind_try(&mut self, cmd: Cmd, key: Chord) {
        self.keybind_wait(None);
        if let Some(why) = crate::keys::refuse(cmd, key) {
            self.a11y_say(&why);
            if let Some(p) = &mut self.page {
                p.key_note = Some((cmd, why));
            }
            return;
        }
        // (Free Looker doesn't list the explorer's commands, so it doesn't ask about their keys either.)
        let pro = crate::licence::pro();
        let lose: Vec<Cmd> = crate::keys::clashes(cmd, key).into_iter().filter(|c| pro || !c.pro()).collect();
        if lose.is_empty() {
            return self.keybind_set(cmd, Some(key), &[]);
        }
        let names: Vec<String> = lose.iter().map(|c| format!("\u{201C}{}\u{201D}", c.label())).collect();
        let (names, one) = (names.join(" and "), lose.len() == 1);
        let k = key.text();
        let body = format!("{names} {} {k} now. Using it for \u{201C}{}\u{201D} leaves {} without a keybind.", if one { "uses" } else { "use" }, cmd.label(), if one { "that" } else { "those" });
        let buttons = vec![ui::DialogButton::new("Use it here", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::KeyTaken(cmd, key), ui::Dialog::new(format!("Use {k} here?"), body, buttons, 0, true));
    }

    /// The dialog's "Use it here".
    pub(super) fn keybind_take(&mut self, cmd: Cmd, key: Chord) {
        let pro = crate::licence::pro();
        let lose: Vec<Cmd> = crate::keys::clashes(cmd, key).into_iter().filter(|c| pro || !c.pro()).collect();
        self.keybind_set(cmd, Some(key), &lose);
    }

    fn keybind_set(&mut self, cmd: Cmd, key: Bind, lose: &[Cmd]) {
        self.keybind_wait(None);
        self.settings.keybinds = crate::keys::changed(&self.settings.keybinds, cmd, key, lose);
        settings::save(&self.settings);
        self.a11y_say(&match key {
            Some(k) => format!("{}: {}", cmd.label(), k.text()),
            None => format!("{}: off", cmd.label()),
        });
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
