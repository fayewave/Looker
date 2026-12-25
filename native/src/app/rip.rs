//! Rip DVD, VLC's Convert/Save for a disc: the explorer's menu on a DVD drive or a folder
//! holding VIDEO_TS offers it. The disc is read on a file-op thread (`dvd::open`, then `dvd::prepare`: a
//! copy-protected disc in a drive is decrypted through a libdvdcss the user added, `dvdcss.rs`; with none added a
//! dialog offers to choose the file, then reads the disc again), then a dialog picks the title, the format (MKV with every track copied,
//! or MP4 with H.264 + AAC) and the file name; the rip runs on its own thread into the Videos folder while a
//! window of its own shows its progress (app/jobwindow.rs).

use std::time::Duration;

use super::*;
use crate::dvd::{self, Disc};
use crate::fileops::{self, Done};
use crate::textedit::TextEdit;
use crate::ui::{Choices, Dialog, DialogButton, Focus, TextField};
use super::actions::{Choice, DialogKind};
use super::extract::{Extracting, Slot};

/// The dialog lists at most this many titles: the longest ones, in disc order (menus' loops under 10 s left out).
const MAX_TITLES: usize = 6;

pub(super) struct RipSetup {
    disc: Disc,
    /// The titles offered, as indices into `disc.titles`.
    titles: Vec<usize>,
}

pub(super) const PILL_H: f32 = 44.0;

impl App {
    /// "Rip DVD…" on `path` (a drive, a folder holding VIDEO_TS, or VIDEO_TS itself).
    pub(super) fn open_dvd(&mut self, path: PathBuf) {
        if self.ripping.is_some() {
            self.show_toast("A DVD is already being ripped", false);
            return;
        }
        self.show_toast("Reading the DVD\u{2026}", false);
        fileops::spawn_reading(self.hwnd, false, move || {
            let result = dvd::open(&path).map_err(|e| e.to_string()).and_then(|mut d| {
                dvd::prepare(&mut d, crate::dvdcss::library())?;
                Ok(Box::new(d))
            });
            Done::DvdOpened { path, result }
        });
    }

    pub(super) fn on_dvd_opened(&mut self, path: PathBuf, r: Result<Box<Disc>, String>) {
        if self.leaving {
            return;
        }
        // Another disc's rip was started meanwhile.
        if self.ripping.is_some() {
            self.show_toast("A DVD is already being ripped", false);
            return;
        }
        // Another dialog is open (a name being typed, a question): this one waits for it.
        if self.dialog.is_some() {
            fileops::spawn_reading(self.hwnd, false, move || {
                std::thread::sleep(Duration::from_millis(300));
                Done::DvdOpened { path, result: r }
            });
            return;
        }
        let disc = match r {
            Ok(d) => *d,
            Err(e) if e == dvd::PROTECTED => {
                let body = "Looker can rip it with libdvdcss, a decryption library you add yourself. Choose your 64-bit libdvdcss-2.dll and Looker keeps a copy for next time.";
                let buttons = vec![DialogButton::new("Choose file\u{2026}", Choice::Confirm), DialogButton::new("Cancel", Choice::Cancel)];
                let d = Dialog::new("This DVD is copy-protected".into(), body.into(), buttons, 0, false);
                self.open_dialog_ui(DialogKind::DvdNeedsCss(path), d);
                return;
            }
            Err(e) => {
                self.notice("Can't rip this DVD", e);
                return;
            }
        };
        let longest = disc.titles.iter().enumerate().max_by_key(|(_, t)| t.duration_ms).map_or(0, |(i, _)| i);
        let mut titles: Vec<usize> = (0..disc.titles.len()).filter(|&i| disc.titles[i].duration_ms >= 10_000).collect();
        if titles.is_empty() {
            titles = (0..disc.titles.len()).collect();
        }
        titles.sort_by_key(|&i| std::cmp::Reverse(disc.titles[i].duration_ms));
        titles.truncate(MAX_TITLES);
        titles.sort_unstable();
        let rows = titles
            .iter()
            .map(|&i| {
                let t = &disc.titles[i];
                let name = if i == longest { format!("Title {} (main title)", t.number) } else { format!("Title {}", t.number) };
                (name, t.summary())
            })
            .collect();
        let main = titles.iter().position(|&i| i == longest).unwrap_or(0);
        let choices = vec![
            Choices { label: "Title".into(), rows, selected: main },
            Choices {
                label: "Format".into(),
                rows: vec![
                    ("MKV: every track copied".into(), "Lossless and quick: the DVD's own video, every audio and subtitle track, chapters".into()),
                    ("MP4: H.264 and AAC".into(), "Smaller and plays anywhere: re-encoded by Windows' video encoder, no subtitles".into()),
                ],
                selected: 0,
            },
        ];
        let mut edit = TextEdit::new(&disc.name);
        edit.select_all();
        let buttons = vec![DialogButton::new("Rip", Choice::Confirm), DialogButton::new("Cancel", Choice::Cancel)];
        let mut d = Dialog::new(format!("Rip \u{201C}{}\u{201D}", disc.name), "Saves to your Videos folder.".into(), buttons, 0, false)
            .with_field(TextField::new(edit))
            .with_choices(choices);
        d.field_label = Some("File name".into());
        d.focus = Focus::Choices(0);
        self.open_dialog_ui(DialogKind::Rip(Box::new(RipSetup { disc, titles })), d);
    }

    /// The dialog's Rip: title pick, format pick (1 = MP4), the file name typed.
    pub(super) fn start_rip(&mut self, setup: RipSetup, title: usize, mp4: bool, name: String) {
        let Some(&ti) = setup.titles.get(title) else { return };
        let Some(folder) = videos_folder() else {
            self.notice("Couldn't rip the DVD", "Windows didn't say where your Videos folder is.".into());
            return;
        };
        let clean: String = name.trim().chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c }).collect();
        let base = if clean.trim_matches(['.', ' ']).is_empty() { dvd::default_name(&setup.disc, &setup.disc.titles[ti]) } else { clean };
        let out = dvd::unique_path(&folder, &base, if mp4 { "mp4" } else { "mkv" });
        let ex = Extracting::new(Slot::Rip, "Ripping", file_name(&out), setup.disc.titles[ti].bytes().max(1), None);
        let w = ex.clone();
        let disc = setup.disc;
        let run = move || {
            let (cancel, done) = w.raw();
            let wait = || {
                w.go_on();
            };
            let r = dvd::rip(&disc, &disc.titles[ti], &out, mp4, cancel, done, &wait);
            Done::Ripped { out, result: r }
        };
        self.start_in_window(ex, Box::new(run));
    }

    pub(super) fn on_ripped(&mut self, out: PathBuf, result: Result<u32, String>) {
        let own_window = self.job_over(Slot::Rip);
        self.invalidate();
        match result {
            Ok(0) => self.show_toast(format!("Ripped to Videos\\{}", file_name(&out)), false),
            Err(e) if e == "Cancelled" => self.show_toast("Rip cancelled", false),
            _ if own_window => {}
            Ok(n) => self.notice("The DVD has damaged spots", damaged(&out, n)),
            Err(e) => self.notice("Couldn't rip the DVD", e),
        }
    }

    /// Picks the user's libdvdcss and adds it (Settings' Choose file…, or a protected disc's dialog, which then
    /// reads `then` again).
    pub(super) fn choose_dvdcss(&mut self, then: Option<PathBuf>) {
        use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
        let picked = unsafe {
            let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
            let filters = [COMDLG_FILTERSPEC { pszName: w!("libdvdcss"), pszSpec: w!("*.dll") }];
            let _ = dlg.SetFileTypes(&filters);
            let _ = dlg.SetTitle(w!("Choose libdvdcss-2.dll"));
            if dlg.Show(Some(self.hwnd)).is_err() {
                return;
            }
            let Ok(item) = dlg.GetResult() else { return };
            let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else { return };
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            path
        };
        match crate::dvdcss::add(&picked) {
            Ok(version) => {
                self.show_toast(match version {
                    Some(v) => format!("Added libdvdcss {v}"),
                    None => "Added libdvdcss".into(),
                }, false);
                if let Some(p) = then {
                    self.open_dvd(p);
                }
            }
            Err(e) => self.notice("Couldn't add libdvdcss", e),
        }
        self.invalidate();
    }

    /// A message with OK.
    pub(super) fn notice(&mut self, title: &str, body: String) {
        let d = Dialog::new(title.into(), body, vec![DialogButton::new("OK", Choice::Cancel)], 0, false);
        self.open_dialog_ui(DialogKind::Notice, d);
    }

    /// A pill at the bottom left whose bottom is at `bottom` (`draw_job_pills`): the text, a bar along its
    /// foot and Cancel.
    pub(super) fn draw_progress_pill(&mut self, g: &Gfx, bottom: f32, text: &str, frac: f64, pill_hit: Hit, cancel: Hit, stopping: bool) {
        let raised = theme::raised();
        let tw = g.measure(&wide(text), &g.fonts.body).ceil().min(420.0);
        let bw = 72.0;
        let w = 16.0 + tw + 12.0 + bw + 8.0;
        // At the photo column's bottom left, where the status row now starts.
        let pill = rect(self.column_span().0, g.snap(bottom - PILL_H), w, PILL_H);
        self.hits.add(pill_hit, pill);
        ui::shadow(g, pill, ui::R_SURFACE);
        g.fill_round(pill, ui::R_SURFACE, rgb(raised.popup));
        ui::stroke(g, pill, ui::R_SURFACE, rgb(raised.divider));
        ui::label(g, text, &g.fonts.body, rect(pill.left + 16.0, pill.top, tw, PILL_H - 2.0), rgb(raised.text), Align::Left);
        // The bar along the bottom edge, inside the corners.
        let track = rect(pill.left + 12.0, pill.bottom - 7.0, w - 24.0, 3.0);
        g.fill_round(track, 1.5, rgb(raised.divider));
        g.fill_round(rect(track.left, track.top, ((track.right - track.left) as f64 * frac) as f32, 3.0), 1.5, rgb(theme::t().accent));
        let b = rect(pill.right - 8.0 - bw, pill.top + 8.0, bw, PILL_H - 18.0);
        self.hits.add(cancel, b);
        let st = self.state(cancel, !stopping);
        let fg = ui::button_frame(g, b, ui::Kind::Standard, &st);
        ui::label(g, "Cancel", &g.fonts.body, b, fg, Align::Center);
    }
}

/// What's said of a rip of a disc with `n` unreadable places.
pub(super) fn damaged(out: &Path, n: u32) -> String {
    let spots = if n == 1 { "one spot".into() } else { format!("{n} spots") };
    format!("It was ripped to Videos\\{}, but {spots} on the disc couldn't be read, so the video may skip there.", file_name(out))
}

fn videos_folder() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}
