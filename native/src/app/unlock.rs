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

/// What a new password is for.
pub(super) enum NewLock {
    /// The empty ZIP at this path: what's added to it from now on.
    Empty(PathBuf),
    /// Compress to > ZIP file with password: these files.
    Compress(Vec<PathBuf>),
}

impl App {
    /// Asks for a new password, twice (what's typed shows as dots).
    pub(super) fn ask_new_password(&mut self, what: NewLock) {
        self.new_password_dialog(what, None, false);
    }

    fn new_password_dialog(&mut self, what: NewLock, first: Option<String>, differed: bool) {
        let (title, go) = match (&first, &what) {
            (None, _) => ("Set password", "Next"),
            (Some(_), NewLock::Empty(_)) => ("Confirm password", "Set password"),
            (Some(_), NewLock::Compress(_)) => ("Confirm password", "Compress"),
        };
        let body = match first {
            Some(_) => "Enter the password again.",
            None if differed => "The passwords didn't match. Enter a new one.",
            None => "This password will be needed to open the files. Their names stay visible. A forgotten password can't be recovered.",
        };
        let mut buttons = vec![ui::DialogButton { enabled: false, ..ui::DialogButton::new(go, Choice::Confirm) }];
        if first.is_none() && matches!(&what, NewLock::Empty(p) if arc::password(p).is_some()) {
            buttons.push(ui::DialogButton::new("Remove password", Choice::Discard));
        }
        buttons.push(ui::DialogButton::new("Cancel", Choice::Cancel));
        let mut field = ui::TextField::new(TextEdit::new(""));
        field.hidden = true;
        let d = ui::Dialog::new(title.into(), body.into(), buttons, 0, true).with_field(field);
        self.open_dialog_ui(DialogKind::NewPassword(what, first), d);
    }

    pub(super) fn new_password_answer(&mut self, what: NewLock, first: Option<String>, choice: Choice, typed: String) {
        let pw = match (choice, first) {
            (Choice::Discard, _) => None,
            (Choice::Confirm, _) if typed.is_empty() => return,
            (Choice::Confirm, None) => return self.new_password_dialog(what, Some(typed), false),
            (Choice::Confirm, Some(first)) if first != typed => return self.new_password_dialog(what, None, true),
            (Choice::Confirm, Some(first)) => Some(first),
            _ => return,
        };
        match what {
            NewLock::Empty(archive) => self.archive_lock_new(&archive, pw),
            NewLock::Compress(paths) => self.compress(paths, arc::NewKind::Zip, pw),
        }
    }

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
