//! The password of a locked archive (zip, 7z, RAR): asked for when something in it is wanted, tried in a decode host, then
//! kept in memory for that archive until Looker closes (imaging/archive.rs `remember`), and what was asked for goes on.
//! Opening an archive only asks when its card's button is pressed: going through a folder mustn't stop at every locked one.

use std::path::{Path, PathBuf};

use super::actions::{Choice, DialogKind};
use super::*;
use crate::fileops::{self, Done};
use crate::imaging::archive as arc;
use crate::textedit::TextEdit;

/// What goes on once the password is known.
pub enum Then {
    /// Its card shows what's in it.
    Show,
    /// Extract, from its card: the rows picked (None: all of it), the folder taken off their paths, where to, how big.
    Extract { pick: Option<Vec<String>>, strip: String, dest: PathBuf, total: u64 },
    /// Copy, from its card: the rows, the folder they're in, how big.
    Copy { entries: Vec<String>, strip: String, total: u64 },
    /// A file opened from its card: it, and what it needs beside it, and how big.
    Open { entries: Vec<String>, total: u64 },
    /// The explorer's Extract: each archive and the folder it goes into.
    Rows(Vec<(PathBuf, PathBuf)>),
}

/// An archive that needs its password.
pub struct Locked {
    pub archive: PathBuf,
    pub then: Then,
    /// The last one typed wasn't it.
    pub wrong: bool,
    /// Something of what was asked for isn't locked, so it can go on without.
    pub partly: bool,
}

impl App {
    /// Asks for the password, unless it has been given since.
    pub(super) fn ask_password(&mut self, l: Locked) {
        if !l.wrong && arc::password(&l.archive).is_some() {
            return self.on_password_right(l);
        }
        if self.dialog.is_some() {
            self.show_toast(format!("\u{201c}{}\u{201d} is locked with a password", file_name(&l.archive)), false);
            return;
        }
        let name = file_name(&l.archive);
        let body = if l.wrong { "Incorrect password".into() } else { name };
        let go = match l.then {
            Then::Show => "Unlock",
            Then::Extract { .. } | Then::Rows(_) => "Extract",
            Then::Copy { .. } => "Copy",
            Then::Open { .. } => "Open",
        };
        let mut buttons = vec![ui::DialogButton { enabled: false, ..ui::DialogButton::new(go, Choice::Confirm) }];
        if l.partly {
            buttons.push(ui::DialogButton::new("Skip locked files", Choice::Discard));
        }
        buttons.push(ui::DialogButton::new("Cancel", Choice::Cancel));
        let mut field = ui::TextField::new(TextEdit::new(""));
        field.hidden = true;
        let d = ui::Dialog::new("Enter password".into(), body, buttons, 0, true).with_field(field);
        self.open_dialog_ui(DialogKind::Password(Box::new(l)), d);
    }

    pub(super) fn password_answer(&mut self, l: Locked, choice: Choice, pw: String) {
        match choice {
            Choice::Confirm if !pw.is_empty() => fileops::spawn_reading(self.hwnd, false, move || {
                let result = crate::decodehost::archive_try(&l.archive, &pw);
                if result == Ok(true) {
                    arc::remember(&l.archive, Some(pw));
                }
                Done::PasswordTried { locked: Box::new(l), result }
            }),
            Choice::Discard => match l.then {
                Then::Extract { pick, strip, dest, total } => self.archive_extract(l.archive, pick, strip, dest, total, true),
                Then::Rows(jobs) => self.extract_jobs(jobs, true),
                Then::Show | Then::Copy { .. } | Then::Open { .. } => {}
            },
            _ => {}
        }
    }

    pub(super) fn on_password_tried(&mut self, l: Locked, result: Result<bool, String>) {
        match result {
            Ok(true) => self.on_password_right(l),
            Ok(false) => self.ask_password(Locked { wrong: true, ..l }),
            Err(e) => self.show_toast(format!("Couldn't unlock \u{201c}{}\u{201d}: {e}", file_name(&l.archive)), false),
        }
        self.invalidate();
    }

    fn on_password_right(&mut self, l: Locked) {
        self.archive_unlocked(&l.archive);
        match l.then {
            Then::Show => {}
            Then::Extract { pick, strip, dest, total } => self.archive_extract(l.archive, pick, strip, dest, total, false),
            Then::Copy { entries, strip, total } => self.archive_copy_out(l.archive, entries, strip, total),
            Then::Open { entries, total } => self.archive_open_out(l.archive, entries, total, true),
            Then::Rows(jobs) => self.extract_jobs(jobs, false),
        }
    }

    /// The button on a locked archive's card.
    pub(super) fn archive_unlock(&mut self) {
        let Some(archive) = self.archive_path().map(Path::to_path_buf) else { return };
        self.ask_password(Locked { archive, then: Then::Show, wrong: false, partly: false });
    }
}
