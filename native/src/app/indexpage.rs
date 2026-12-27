//! Settings > Search index: how much of the PC is indexed, then the settings, each drive, and the files by type.
//!
//! The figures are gathered on a thread (`index::look_again`), asked for by `TIMER_INDEX` while the page shows; a frame is
//! drawn only when they've changed. The files are counted from the saved index, so it isn't kept in memory for this.

use std::time::{Instant, SystemTime};

use super::model::thousands;
use super::page::{Rows, Setting, row_ink};
use super::*;
use crate::gfx::tsr;
use crate::index::{self, DriveKind, DriveState, DriveStat, KINDS, Overview, Tally};
use crate::theme;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

pub(super) const TIMER_INDEX: usize = 50;
/// How often the figures are looked at again.
const LOOK_MS: u32 = 500;
/// The progress bar moves on over this long: a little more than a look, so it never stops between two.
pub(super) const BAR_EASE: f32 = 0.6;

const BAR_H: f32 = 8.0;
const TYPES_H: f32 = 12.0;
/// The gap between two types' parts of the bar, and the least a type with any files gets.
const PART_GAP: f32 = 2.0;
const PART_LEAST: f32 = 3.0;

/// Each type's colour but the last's (Other is grey), dark themes' then light ones': told apart by colour-blind eyes side by
/// side, in this order (checked against the popups' greys).
const DARK: [u32; KINDS.len() - 1] = [0x338CED, 0xE76624, 0x00A888, 0xD28E05, 0xE24D8B, 0x0AAC23];
const LIGHT: [u32; KINDS.len() - 1] = [0x257DE0, 0xF47230, 0x00B894, 0xF2A600, 0xEE7FAC, 0x008A17];

fn kind_colour(t: &theme::Theme, i: usize) -> D2D1_COLOR_F {
    let set = if t.dark { &DARK } else { &LIGHT };
    set.get(i).map_or_else(|| theme::mix(t.popup, t.label, 0.6), |c| rgb(*c))
}

/// A share as a percentage, to the nearest one: "<1%" for a little that would round to nothing.
fn percent(n: usize, of: usize) -> String {
    match (n * 100 + of / 2) / of.max(1) {
        0 if n > 0 => "<1%".into(),
        p => format!("{p}%"),
    }
}

/// How long ago `then` was: "just now", "5 minutes ago", "3 days ago".
fn ago(then: SystemTime, now: SystemTime) -> String {
    let mins = now.duration_since(then).map_or(0, |d| d.as_secs() / 60);
    let (n, unit) = match mins {
        0 => return "just now".into(),
        1..60 => (mins, "minute"),
        60..1440 => (mins / 60, "hour"),
        _ => (mins / 1440, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// What the top of the page says.
struct Summary {
    /// How far the bar is (0..1), and whether anything is being done.
    part: f32,
    working: bool,
    line: String,
}

fn summary(there: &[DriveStat]) -> Summary {
    let drives: Vec<&DriveStat> = there.iter().filter(|d| !matches!(d.state, DriveState::Off | DriveState::Offline)).collect();
    let n = drives.len();
    let weigh = |part: &dyn Fn(&DriveStat) -> Option<f32>| {
        let (mut done, mut all) = (0.0f64, 0.0f64);
        for d in &drives {
            if let Some(p) = part(d) {
                done += p as f64 * d.expected as f64;
                all += d.expected as f64;
            }
        }
        if all > 0.0 { (done / all) as f32 } else { 0.0 }
    };
    if there.is_empty() {
        return Summary { part: 0.0, working: true, line: "Looking for drives".into() };
    }
    if n == 0 {
        return Summary { part: 0.0, working: false, line: if there.iter().any(|d| d.state == DriveState::Offline) { "No drives are connected" } else { "No drives are turned on" }.into() };
    }
    let unbuilt = drives.iter().filter(|d| matches!(d.state, DriveState::Waiting | DriveState::Indexing(_))).count();
    if unbuilt > 0 {
        let part = weigh(&|d| {
            Some(match d.state {
                DriveState::Waiting => 0.0,
                DriveState::Indexing(p) => p,
                _ => 1.0,
            })
        });
        let line = match drives.iter().find(|d| matches!(d.state, DriveState::Indexing(_))) {
            Some(d) if n > 1 => format!("Indexing {}, {} of {n} drives finished", d.name, n - unbuilt),
            Some(d) => format!("Indexing {}", d.name),
            None => "Waiting to index".into(),
        };
        return Summary { part, working: true, line };
    }
    if drives.iter().any(|d| matches!(d.state, DriveState::Checking(_))) {
        let part = weigh(&|d| if let DriveState::Checking(p) = d.state { Some(p) } else { None });
        return Summary { part, working: true, line: "Checking for files that changed while Looker was closed".into() };
    }
    let line = match (n, there.len()) {
        (1, 1) => "Your drive is indexed".into(),
        (1, all) => format!("1 of {all} drives is indexed"),
        (_, all) if n == all => format!("All {n} drives are indexed"),
        (_, all) => format!("{n} of {all} drives are indexed"),
    };
    Summary { part: 1.0, working: false, line }
}

/// A progress bar, `part` full.
fn bar(g: &Gfx, r: D2D_RECT_F, part: f32) {
    let t = theme::raised();
    let radius = (r.bottom - r.top) / 2.0;
    // The empty part as the sidebar's drive bars have it.
    g.fill_round(r, radius, gfx::rgba(t.text, if t.dark { 0.12 } else { 0.10 }));
    if part > 0.0 {
        let w = ((r.right - r.left) * part.min(1.0)).max(r.bottom - r.top);
        g.fill_round(D2D_RECT_F { right: r.left + w, ..r }, radius, rgb(t.accent));
    }
}

/// Where each type's part of a `w`-wide bar starts and how wide it is. A type with few files still shows, at the cost of the
/// wide ones.
fn parts(kinds: &[usize; KINDS.len()], w: f32) -> Vec<(usize, f32, f32)> {
    let all: usize = kinds.iter().sum();
    let some: Vec<usize> = (0..kinds.len()).filter(|&i| kinds[i] > 0).collect();
    if all == 0 {
        return Vec::new();
    }
    let room = w - PART_GAP * (some.len() - 1) as f32;
    let raw = |i: usize| kinds[i] as f32 / all as f32 * room;
    let small: f32 = some.iter().filter(|&&i| raw(i) < PART_LEAST).count() as f32 * PART_LEAST;
    let big: f32 = some.iter().map(|&i| raw(i)).filter(|&r| r >= PART_LEAST).sum();
    let mut x = 0.0;
    some.into_iter()
        .map(|i| {
            let pw = if raw(i) < PART_LEAST { PART_LEAST } else { raw(i) / big * (room - small) };
            let at = (i, x, pw);
            x += pw + PART_GAP;
            at
        })
        .collect()
}

impl App {
    pub(super) fn page_index(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        let on = self.settings.search_index;
        let o = index::overview();
        // A search through the settings shows only the settings.
        let whole = !rows.searching();
        if whole {
            self.watch_index(&o, open);
            self.index_overview(g, rows, &o, on);
        }
        rows.heading(g, "Search");
        rows.keys("index drives instant fast background hdd ssd usb");
        let hint = "Keep a list of the file names on your drives, so searches are instant. Looker builds it in the background at low priority.";
        self.switch_setting(g, rows, "Search index", hint, Setting::SearchIndex, on, open);
        if whole && on && !o.drives.is_empty() {
            rows.heading(g, "Drives");
            for d in &o.drives {
                self.index_drive(g, rows, d, open);
            }
        }
        if on {
            self.default_drives(g, rows, open);
        }
        rows.heading(g, "Folder sizes");
        rows.keys("size column");
        let hint = "Calculate the size of folders in the file list. Large folders on hard drives and network drives can take a few minutes.";
        self.switch_setting(g, rows, "Show folder sizes", hint, Setting::FolderSizes, self.settings.explorer_folder_sizes, open);
        if whole && on {
            let mut kinds = [0; KINDS.len()];
            for d in &o.drives {
                for (k, n) in kinds.iter_mut().zip(d.tally.kinds) {
                    *k += n;
                }
            }
            if kinds.iter().any(|&n| n > 0) {
                rows.heading(g, "File types");
                index_types(g, rows, &kinds);
            }
        }
    }

    /// The kinds of drive that are indexed unless one's own switch (under Drives) says otherwise.
    fn default_drives(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        let head = rows.heading(g, "Default indexed drives");
        rows.about(g, head, "Drives you've turned on or off yourself aren't affected");
        let d = self.settings.index_kinds;
        for (label, keys, which, on) in [
            ("SSDs", "default indexed drives solid state", Setting::IndexSsd, d.ssd),
            ("HDDs", "default indexed drives hard disks", Setting::IndexHdd, d.hdd),
            ("Network drives", "default indexed nas shared", Setting::IndexNetwork, d.network),
        ] {
            rows.keys(keys);
            self.switch_setting(g, rows, label, "", which, on, open);
        }
    }

    /// Whether drive `d` is switched on. (Its `state` follows a moment after the switch.)
    fn drive_on(&self, d: &DriveStat) -> bool {
        index::indexed(&d.id, d.kind, self.settings.index_kinds, &self.settings.index_drives)
    }

    /// A drive's switch, by its letter: that drive is indexed or not from now on, whatever its kind's default is.
    pub(super) fn toggle_index_drive(&mut self, letter: u8) {
        let o = index::overview();
        let Some(d) = o.drives.iter().find(|d| drive_letter(d) == letter) else { return };
        let on = !self.drive_on(d);
        let s = &mut self.settings;
        s.index_drives.retain(|c| c.0 != d.id);
        // Back at its kind's default, it follows that again.
        if on != s.index_kinds.has(d.kind) {
            s.index_drives.push((d.id.clone(), on));
        }
        crate::settings::save(&self.settings);
        self.invalidate();
    }

    /// Asks before the index is turned off.
    pub(super) fn ask_index_off(&mut self) {
        let body = "Looker will delete its list of the files on your drives, and searches will take longer. If you turn the index on again, every drive has to be indexed from the start.";
        let buttons = vec![ui::DialogButton::serious("Turn off", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::IndexOff, ui::Dialog::new("Turn off the search index?".into(), body.into(), buttons, 1, true));
    }

    pub(super) fn set_search_index(&mut self, on: bool) {
        self.settings.search_index = on;
        index::set_enabled(on);
        if on {
            index::ensure_started();
        }
        crate::settings::save(&self.settings);
        self.invalidate();
    }

    /// Keeps the figures coming while the page shows. The index starts here too, when no explorer window has started it.
    fn watch_index(&mut self, o: &Overview, open: bool) {
        let Some(p) = &mut self.page else { return };
        p.index_seen = o.version;
        if open && !p.index_watched {
            p.index_watched = true;
            if self.settings.search_index {
                index::ensure_started();
            }
            index::look_again(self.hwnd, o.version);
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_INDEX, LOOK_MS, None);
            }
        }
    }

    /// `TIMER_INDEX`: the figures are looked at again, until the page is gone.
    pub(super) fn on_index_timer(&mut self) {
        let shown = self.page.as_ref().is_some_and(|p| p.open && p.on_index());
        if let Some(p) = self.page.as_mut().filter(|_| shown) {
            index::look_again(self.hwnd, p.index_seen);
        } else {
            if let Some(p) = &mut self.page {
                p.index_watched = false;
            }
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_INDEX);
            }
        }
    }

    /// One drive: its name, kind and counts, how it's doing over the size of its index (a bar while it's read), and its switch.
    fn index_drive(&mut self, g: &Gfx, rows: &mut Rows, d: &DriveStat, open: bool) {
        let t = theme::raised();
        let on = self.drive_on(d);
        let h = g.snap(tsr(46.0));
        let r = rows.card(g, h);
        let line = tsr(18.0);
        let top = r.top + ((h - line * 2.0) / 2.0).round();
        let w = r.right - r.left - ui::SWITCH_W - 20.0;
        let icon = 28.0;
        g.text(&[0xEDA2], &g.fonts.icons, rect(r.left - 2.0, r.top, 20.0, h), rgb(t.icon), Align::Center);
        let left = |y: f32| rect(r.left + icon, y, w * 0.6 - icon, line);
        let right = |y: f32| rect(r.left + w * 0.6, y, w * 0.4, line);
        let name = left(top);
        g.text(&wide(&d.name), &g.fonts.body, name, row_ink(t), Align::Left);
        let kind = match d.kind {
            DriveKind::Ssd => "SSD",
            DriveKind::Hdd => "HDD",
            DriveKind::Removable => "Removable",
            DriveKind::Network => "Network",
        };
        let at = name.left + g.measure(&wide(&d.name), &g.fonts.body).ceil() + 8.0;
        if at + g.measure(&wide(kind), &g.fonts.caption) < name.right {
            g.text(&wide(kind), &g.fonts.caption, D2D_RECT_F { left: at, ..name }, rgb(t.label), Align::Left);
        }
        // Just switched on: its state is still to come.
        let state = if on && d.state == DriveState::Off { DriveState::Waiting } else { d.state };
        let counts = match state {
            _ if !on => "Not indexed".to_string(),
            DriveState::Waiting => "Not indexed yet".to_string(),
            DriveState::Offline if d.disk == 0 => "Not indexed yet".to_string(),
            _ if d.tally == Tally::default() => "Counting files".to_string(),
            _ => format!("{} files in {} folders", thousands(d.tally.files), thousands(d.tally.folders)),
        };
        g.text_tabular(&wide(&counts), &g.fonts.caption, left(top + line), rgb(t.label), Align::Left);
        let (says, part) = match state {
            DriveState::Off => (String::new(), None),
            DriveState::Waiting => ("Waiting".to_string(), Some(0.0)),
            DriveState::Indexing(p) => (format!("Indexing, {}%", (p * 100.0) as u32), Some(p)),
            DriveState::Checking(p) => (format!("Checking for changes, {}%", (p * 100.0) as u32), Some(p)),
            DriveState::Ready => ("Up to date".to_string(), None),
            DriveState::Behind if d.kind == DriveKind::Network => ("Updates when you search".to_string(), None),
            // By itself, a minute after Looker starts or once the PC isn't being used; or as a search asks.
            DriveState::Behind => ("Update pending".to_string(), None),
            DriveState::Offline => ("Not connected".to_string(), None),
        };
        if on {
            g.text_tabular(&wide(&says), &g.fonts.body, right(top), row_ink(t), Align::Right);
            match part {
                Some(p) => bar(g, rect(r.left + w - 140.0, g.snap(top + line + (line - 4.0) / 2.0), 140.0, 4.0), p),
                None if d.disk == 0 => {}
                None => g.text_tabular(&wide(&format_bytes(d.disk)), &g.fonts.caption, right(top + line), rgb(t.label), Align::Right),
            }
        }
        let l = drive_letter(d);
        self.switch_by(g, r, [Hit::IndexDrive(l), Hit::IndexDriveAnim(l), Hit::IndexDrivePress(l)], on, open);
    }

    /// The top of the page: how many items, the bar, and four figures under it. As tall with the index off, so the switch
    /// under it stays where it is.
    fn index_overview(&mut self, g: &Gfx, rows: &mut Rows, o: &Overview, on: bool) {
        let t = theme::raised();
        let (x, w, top) = (rows.left, rows.full, rows.y);
        let s = summary(&o.drives);
        let all = o.drives.iter().fold(Tally::default(), |a, d| Tally { files: a.files + d.tally.files, folders: a.folders + d.tally.folders, ..a });
        // Loaded from the saved index, and not counted yet.
        let counting = o.version == 0 || o.drives.iter().any(|d| d.disk > 0 && d.tally == Tally::default());
        let number = |n: usize| if on && !counting { thousands(n) } else { "\u{2013}".to_string() };

        let head_h = tsr(38.0);
        let head = if on { number(all.files + all.folders) } else { "Off".to_string() };
        let nw = g.measure_tabular(&wide(&head), &g.fonts.figure).ceil();
        g.text_tabular(&wide(&head), &g.fonts.figure, rect(x, top, w, head_h), rgb(t.text), Align::Left);
        if on {
            // On the number's baseline: its digits stand taller about the same middle.
            g.text(&wide("files and folders indexed"), &g.fonts.body_large, rect(x + nw + 10.0, top + tsr(5.0), (w - nw - 90.0).max(0.0), head_h), rgb(t.label), Align::Left);
        }
        let now = Instant::now();
        let part = if on { s.part } else { 0.0 };
        let mut shown = part;
        if let Some(p) = &mut self.page {
            // Straight to where it is when the page opens or the index is started afresh; else it moves on.
            if p.index_bar.target()[0] < 0.0 || part < p.index_bar.target()[0] {
                p.index_bar.jump([part]);
            } else {
                p.index_bar.set([part], now);
            }
            shown = p.index_bar.value(now)[0];
            if o.version == 0 {
                p.index_bar.jump([-1.0]);
            }
        }
        if on && s.working {
            let pc = format!("{}%", (shown.max(0.0) * 100.0) as u32);
            g.text_tabular(&wide(&pc), &g.fonts.section_title, rect(x, top + tsr(3.0), w, head_h), rgb(t.text), Align::Right);
        }
        let bar_top = g.snap(top + head_h + 10.0);
        bar(g, rect(x, bar_top, w, BAR_H), shown);

        let line_top = bar_top + BAR_H + 7.0;
        let line_h = tsr(18.0);
        let line = match on {
            false => "Without the index, Looker reads through the folders each time you search.",
            true if o.version == 0 => "",
            true => &s.line,
        };
        g.text(&wide(line), &g.fonts.caption, rect(x, line_top, w * 0.72, line_h), rgb(t.label), Align::Left);
        let saved = o.drives.iter().filter_map(|d| d.saved).max();
        if let Some(at) = saved.filter(|_| on && !s.working) {
            g.text(&wide(&format!("Saved {}", ago(at, SystemTime::now()))), &g.fonts.caption, rect(x + w * 0.72, line_top, w * 0.28, line_h), rgb(t.label), Align::Right);
        }

        // Four figures in a line, a thin rule between each two.
        let tiles_top = g.snap(line_top + line_h + 18.0);
        let (name_h, value_h) = (tsr(17.0), tsr(24.0));
        let bytes = |n: u64| if on { format_bytes(n) } else { "\u{2013}".to_string() };
        let memory: usize = o.drives.iter().map(|d| d.memory).sum();
        let tiles = [
            ("Files", number(all.files)),
            ("Folders", number(all.folders)),
            ("Size on disk", bytes(o.drives.iter().map(|d| d.disk).sum())),
            // Parked between searches, all but a few hundred bytes of it is let go.
            ("Memory in use", if on && memory < 1 << 20 { "Under 1 MB".into() } else { bytes(memory as u64) }),
        ];
        let tw = w / tiles.len() as f32;
        for (i, (name, value)) in tiles.iter().enumerate() {
            let left = g.snap(x + tw * i as f32);
            let pad = if i == 0 { 0.0 } else { 16.0 };
            if i > 0 {
                g.fill(rect(left, tiles_top + 2.0, g.px(), name_h + value_h - 4.0), rgb(t.divider));
            }
            let cell = |y: f32, h: f32| rect(left + pad, y, tw - pad - 8.0, h);
            g.text(&wide(name), &g.fonts.caption, cell(tiles_top, name_h), rgb(t.label), Align::Left);
            g.text_tabular(&wide(value), &g.fonts.title, cell(tiles_top + name_h, value_h), rgb(t.text), Align::Left);
        }
        rows.y = tiles_top + name_h + value_h + 10.0;
    }
}

/// A drive's letter, as its switch's hit has it.
fn drive_letter(d: &DriveStat) -> u8 {
    d.root.to_string_lossy().bytes().next().unwrap_or(0)
}

/// The files by type: a bar in parts, and what each part is under it, in two columns.
fn index_types(g: &Gfx, rows: &mut Rows, kinds: &[usize; KINDS.len()]) {
    let t = theme::raised();
    let (x, w) = (rows.x, rows.w);
    let all: usize = kinds.iter().sum();
    let r = rect(x, g.snap(rows.y + (tsr(36.0) - TYPES_H) / 2.0), w, TYPES_H);
    // The whole bar's ends are round, the parts' ends inside it square.
    g.with_round_clip(r, TYPES_H / 2.0, || {
        for (i, at, pw) in parts(kinds, w) {
            g.fill(rect(x + at, r.top, pw, TYPES_H), kind_colour(t, i));
        }
    });
    let (row, gap) = (g.snap(tsr(26.0)), 32.0);
    let col = (w - gap) / 2.0;
    let lines = KINDS.len().div_ceil(2);
    let top = r.bottom + 10.0;
    for (i, name) in KINDS.iter().enumerate() {
        let left = x + (col + gap) * (i / lines) as f32;
        let y = top + row * (i % lines) as f32;
        g.fill_circle(g.snap(left) + 4.0, y + row / 2.0, 4.0, kind_colour(t, i));
        let share = tsr(42.0);
        g.text(&wide(name), &g.fonts.body, rect(left + 18.0, y, col - 18.0 - share, row), row_ink(t), Align::Left);
        g.text_tabular(&wide(&thousands(kinds[i])), &g.fonts.body, rect(left, y, col - share, row), rgb(t.text), Align::Right);
        g.text_tabular(&wide(&percent(kinds[i], all)), &g.fonts.body, rect(left + col - share, y, share, row), rgb(t.label), Align::Right);
    }
    rows.y = top + row * lines as f32;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(state: DriveState, expected: usize) -> DriveStat {
        DriveStat { root: PathBuf::from("C:\\"), name: "Windows (C:)".into(), id: "1A2B3C4D".into(), kind: DriveKind::Ssd, state, tally: Tally::default(), disk: 0, saved: None, memory: 0, expected }
    }

    #[test]
    fn progress_weighs_drives_by_size() {
        let s = summary(&[drive(DriveState::Ready, 300), drive(DriveState::Indexing(0.5), 100), drive(DriveState::Waiting, 100)]);
        assert!(s.working && (s.part - 0.7).abs() < 0.001);
        assert_eq!(s.line, "Indexing Windows (C:), 1 of 3 drives finished");
        // Catching up counts only the drives that are.
        let s = summary(&[drive(DriveState::Behind, 300), drive(DriveState::Checking(0.25), 100)]);
        assert!(s.working && (s.part - 0.25).abs() < 0.001);
        let s = summary(&[drive(DriveState::Behind, 1), drive(DriveState::Ready, 1)]);
        assert!(!s.working && s.part == 1.0);
        // Drives switched off don't count, but are told of.
        let s = summary(&[drive(DriveState::Off, 900), drive(DriveState::Ready, 1), drive(DriveState::Indexing(0.5), 1)]);
        assert!((s.part - 0.75).abs() < 0.001);
        assert_eq!(s.line, "Indexing Windows (C:), 1 of 2 drives finished");
        assert_eq!(summary(&[drive(DriveState::Off, 9), drive(DriveState::Ready, 1)]).line, "1 of 2 drives is indexed");
        let s = summary(&[drive(DriveState::Off, 9)]);
        assert!(!s.working && s.part == 0.0);
    }

    #[test]
    fn every_type_shows_and_the_bar_is_full() {
        let p = parts(&[1, 0, 5, 0, 1_000_000, 2, 3_000_000], 400.0);
        assert_eq!(p.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 2, 4, 5, 6]);
        assert!(p.iter().all(|p| p.2 >= PART_LEAST));
        let last = p.last().unwrap();
        assert!((last.1 + last.2 - 400.0).abs() < 0.01);
        assert!(parts(&[0; KINDS.len()], 400.0).is_empty());
    }

    #[test]
    fn percentages_round() {
        assert_eq!([percent(0, 0), percent(0, 9), percent(1, 1000), percent(166, 1000), percent(9, 9)], ["0%", "0%", "<1%", "17%", "100%"]);
    }

    #[test]
    fn says_how_long_ago() {
        let at = |secs: u64| ago(SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        assert_eq!(at(20), "just now");
        assert_eq!(at(60), "1 minute ago");
        assert_eq!(at(7200), "2 hours ago");
        assert_eq!(at(86_400 * 3), "3 days ago");
    }
}
