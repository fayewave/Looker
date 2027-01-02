//! The text editor's documents and the menu bar above them (File, Edit, View), holding every command. One document
//! shows at a time, the viewer's file (no tabs since 4.0.66.0) or a new untitled one in its place.
//!
//! Unsaved edits outlive leaving the file, the window and Looker: they come back with the file, and File > Unsaved
//! files lists them. They're kept in one stash for every window (`STASH`), written to the data dir's `text-session`;
//! nothing is written to the files themselves.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::textview::{Saved, TextAct, TextView};
use super::*;
use super::actions::{Choice, DialogKind};
use crate::ui::{Entry, MenuItem};

const MENUBAR_H: f32 = 30.0;
/// A menu's room beside its name, both sides together, and the gap between two.
pub(super) const MENU_PAD: f32 = 22.0;
pub(super) const MENU_GAP: f32 = 2.0;

/// The stash's writes in order: each takes a number, and one that finds a later one already written skips.
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);
static SESSION_WRITTEN: Mutex<u64> = Mutex::new(0);
/// Documents' and `TextDocs`' ids, unlike in every window (a stash's buffer file is named after its document's).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Every document with unsaved edits, whichever window has it (None: not read from disk yet).
static STASH: Mutex<Option<Vec<Stash>>> = Mutex::new(None);

/// What's in a session's folder that couldn't be read (locked by a virus scanner, say): written back as it was until it
/// can be.
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

struct Kept {
    dir: PathBuf,
    /// Its line in `session.txt`; None for the list itself.
    line: Option<String>,
    /// Read since, as of this write (`SESSION_GEN`): the later ones have it.
    since: Option<u64>,
}

/// One document's unsaved edits.
#[derive(Clone)]
struct Stash {
    /// The `TextDocs` that has it open; 0 when none does.
    owner: u64,
    id: u64,
    /// Empty for an untitled document.
    path: PathBuf,
    untitled: u32,
    text: Arc<Vec<u16>>,
    encoding: usize,
    eol: usize,
    caret: usize,
    /// The file the edits were made on (`TextView::edited_from`); None in a session an older version wrote.
    disk: Option<(u64, u64)>,
}

impl Stash {
    fn title(&self) -> String {
        doc_title(&self.path, self.untitled)
    }

    /// The document again: its file with the edits over it, or an untitled one when the file has gone.
    fn open(&self, untitled: u32, font: &FontSpec) -> TextView {
        let mut d = if self.untitled == 0 && self.path.is_file() {
            TextView::open(self.path.clone(), self.id, font)
        } else {
            TextView::untitled(if self.untitled > 0 { self.untitled } else { untitled }, self.id, font)
        };
        d.set_text(&String::from_utf16_lossy(&self.text));
        d.set_saved_as(self.encoding, self.eol);
        d.set_caret(self.caret);
        if let Some(stamp) = self.disk {
            d.set_edited_from(stamp);
        }
        d
    }
}

pub(super) fn doc_title(path: &Path, untitled: u32) -> String {
    match untitled {
        0 => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        1 => "Untitled".into(),
        n => format!("Untitled {n}"),
    }
}

/// Runs `f` on the stash, read from disk the first time (and what couldn't be read then, once it can).
fn with_stash<R>(f: impl FnOnce(&mut Vec<Stash>) -> R) -> R {
    let mut s = STASH.lock().unwrap_or_else(|e| e.into_inner());
    match (s.as_mut(), session_dir()) {
        (Some(all), Some(d)) => all.extend(read_kept(&d)),
        (Some(_), None) => {}
        (None, d) => *s = Some(d.map(|d| read_stash(&d)).unwrap_or_default()),
    }
    f(s.get_or_insert_default())
}

/// A buffer's id, from its file's name.
fn buffer_id(name: &str) -> Option<u64> {
    name.strip_prefix("buffer-")?.strip_suffix(".txt")?.parse().ok()
}

/// `session.txt`: a `tab=` line per document (path, untitled, buffer file, encoding, line endings, caret, and the
/// file's write time and length when the edits were made). Older
/// versions listed tabs without edits too (no buffer): skipped.
fn read_stash(dir: &Path) -> Vec<Stash> {
    // No new document takes the name of a buffer that's there.
    let used = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| buffer_id(&e.file_name().to_string_lossy())).max();
    NEXT_ID.fetch_max(used.map_or(0, |n| n + 1), Ordering::Relaxed);
    let s = match std::fs::read(dir.join("session.txt")) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            keep(dir, None);
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for rest in s.lines().filter_map(|l| l.strip_prefix("tab=")) {
        match read_line(dir, rest) {
            Ok(s) => out.extend(s),
            Err(()) => keep(dir, Some(rest.to_string())),
        }
    }
    out
}

fn keep(dir: &Path, line: Option<String>) {
    let mut k = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if !k.iter().any(|x| x.dir == dir && x.line == line) {
        k.push(Kept { dir: dir.to_path_buf(), line, since: None });
    }
}

/// One line's document (None: nothing to keep for it); an error when its buffer is there but can't be read now.
fn read_line(dir: &Path, rest: &str) -> Result<Option<Stash>, ()> {
    let f: Vec<&str> = rest.split('\t').collect();
    if f.len() < 6 || f[2].is_empty() {
        return Ok(None);
    }
    let b = match std::fs::read(dir.join(f[2])) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let untitled = f[1].parse().unwrap_or(0);
    if untitled > 0 && b.is_empty() {
        return Ok(None);
    }
    Ok(Some(Stash {
        owner: 0,
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        path: PathBuf::from(f[0]),
        untitled,
        text: Arc::new(String::from_utf8_lossy(&b).encode_utf16().collect()),
        encoding: f[3].parse().unwrap_or(0),
        eol: f[4].parse().unwrap_or(0),
        caret: f[5].parse().unwrap_or(0),
        disk: f.get(6).zip(f.get(7)).and_then(|(t, n)| Some((t.parse().ok()?, n.parse().ok()?))),
    }))
}

/// What couldn't be read before and can be now. (Called with the stash held, so a write numbered after this has it.)
fn read_kept(dir: &Path) -> Vec<Stash> {
    let mut out = Vec::new();
    let mut k = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let list = k.iter().position(|x| x.dir == dir && x.line.is_none());
    if let Some(i) = list {
        k.remove(i);
        drop(k);
        out = read_stash(dir); // (kept again if it still can't be)
        k = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    }
    for x in k.iter_mut().filter(|x| x.dir == dir && x.since.is_none()) {
        if let Some(Ok(s)) = x.line.as_deref().map(|l| read_line(dir, l)) {
            out.extend(s);
            x.since = Some(SESSION_GEN.load(Ordering::Relaxed));
        }
    }
    out
}

fn write_stash(dir: &Path, all: &[Stash], seq: u64) {
    let mut written = SESSION_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if *written > seq {
        return;
    }
    *written = seq;
    write_stash_files(dir, all, seq);
}

/// Each buffer whole beside its last copy, then in its place, and the list of them last: what can't be written (a full
/// disk) leaves the copy before it.
fn write_stash_files(dir: &Path, all: &[Stash], seq: u64) {
    let put = |name: &str, bytes: &[u8]| -> bool {
        let tmp = dir.join(format!("{name}.tmp"));
        let ok = std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, dir.join(name)).is_ok();
        if !ok {
            let _ = std::fs::remove_file(&tmp);
        }
        ok
    };
    let _ = std::fs::create_dir_all(dir);
    let mut out = String::new();
    let mut keep = Vec::new();
    for s in all {
        let name = format!("buffer-{}.txt", s.id);
        if put(&name, String::from_utf16_lossy(&s.text).as_bytes()) || dir.join(&name).is_file() {
            let stamp = s.disk.map(|(t, n)| format!("\t{t}\t{n}")).unwrap_or_default();
            out.push_str(&format!("tab={}\t{}\t{name}\t{}\t{}\t{}{stamp}\n", s.path.display(), s.untitled, s.encoding, s.eol, s.caret));
            keep.push(name);
        }
    }
    {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if kept.iter().any(|k| k.dir == dir && k.line.is_none()) {
            return; // the list couldn't be read: writing it would lose what it has
        }
        kept.retain(|k| k.dir != dir || k.since.is_none_or(|n| seq <= n));
        for line in kept.iter().filter(|k| k.dir == dir).filter_map(|k| k.line.as_ref()) {
            out.push_str(&format!("tab={line}\n"));
            keep.extend(line.split('\t').nth(2).map(str::to_string));
        }
    }
    if !put("session.txt", out.as_bytes()) {
        return; // the list as it was still names the old buffers
    }
    // Buffers no document names any more.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("buffer-") && !keep.contains(&n) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// The editor's typeface: family, weight, italic, and size in DIPs.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct FontSpec {
    pub family: String,
    pub weight: i32,
    pub italic: bool,
    pub px: f32,
}

/// Families offered under Edit > Font, those installed.
const FAMILIES: [&str; 16] = [
    "Consolas",
    "Cascadia Mono",
    "Cascadia Code",
    "Courier New",
    "Lucida Console",
    "Segoe UI",
    "Segoe UI Variable Text",
    "Arial",
    "Calibri",
    "Cambria",
    "Candara",
    "Georgia",
    "Tahoma",
    "Times New Roman",
    "Trebuchet MS",
    "Verdana",
];
const STYLES: [(&str, i32, bool); 6] = [("Light", 300, false), ("Regular", 400, false), ("Italic", 400, true), ("Semibold", 600, false), ("Bold", 700, false), ("Bold italic", 700, true)];
/// Points, as Notepad lists them.
pub(super) const SIZES: [f32; 15] = [8.0, 9.0, 10.0, 10.5, 11.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 36.0, 48.0, 72.0];

pub(super) struct TextDocs {
    /// This one's `Stash::owner`.
    owner: u64,
    /// The one showing, and any others with unsaved edits left here.
    pub(super) docs: Vec<TextView>,
    pub(super) active: usize,
    /// The viewer's text file as last seen.
    viewer: Option<PathBuf>,
    /// The viewer is on a text file: the editor is up.
    pub(super) shown: bool,
    /// What was looked for last (the text, whether it matches case, whether it goes round the end).
    pub(super) last_find: Option<(String, bool, bool)>,
    /// The unsaved documents as last put in the stash: each one's id and version.
    session_mark: Vec<(u64, u64)>,
    /// A document whose tab went to another pane or window, unsaved edits and all (`give_away`), and when: it's drawn
    /// here until the Inspector has closed, but its edits are the other place's.
    given: Option<(u64, std::time::Instant)>,
    /// Windows' spell checker, made the first time it's wanted (None inside: no checker for the language).
    pub(super) spell: Option<Option<crate::spell::Spell>>,
    /// The spell check of the lines on screen, on its own thread (started the first time it's wanted).
    pub(super) spell_worker: Option<crate::spell::Worker>,
    /// Code files' checks (syntax.rs), on their own thread (started the first time one is wanted).
    pub(super) checker: Option<crate::syntax::Checker>,
}

impl Drop for TextDocs {
    /// Its unsaved edits are free for another window to open.
    fn drop(&mut self) {
        self.release();
    }
}

impl TextDocs {
    pub(super) fn new() -> TextDocs {
        TextDocs { owner: NEXT_ID.fetch_add(1, Ordering::Relaxed), docs: Vec::new(), active: 0, viewer: None, shown: false, last_find: None, session_mark: Vec::new(), given: None, spell: None, spell_worker: None, checker: None }
    }

    pub(super) fn cur(&self) -> Option<&TextView> {
        self.docs.get(self.active)
    }

    pub(super) fn cur_mut(&mut self) -> Option<&mut TextView> {
        self.docs.get_mut(self.active)
    }

    fn release(&self) {
        // (Not read yet: nothing of this one's in it.)
        if let Some(all) = STASH.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            all.iter_mut().filter(|s| s.owner == self.owner).for_each(|s| s.owner = 0);
        }
    }

    /// Puts its unsaved edits in the stash and writes it, when they changed since last time (`force`: whatever).
    pub(super) fn stash(&mut self, force: bool) {
        let given = self.given.map(|g| g.0);
        let unsaved = || self.docs.iter().filter(|d| Some(d.id) != given && d.dirty() && !(d.untitled > 0 && d.is_empty()));
        let mark: Vec<(u64, u64)> = unsaved().map(|d| (d.id, d.session_version())).collect();
        if mark == self.session_mark && !(force && !mark.is_empty()) {
            return;
        }
        let Some(dir) = session_dir() else { return };
        let mine: Vec<Stash> = unsaved()
            .map(|d| Stash {
                owner: self.owner,
                id: d.id,
                path: d.path.clone(),
                untitled: d.untitled,
                text: Arc::new(d.units().to_vec()),
                encoding: d.saved_as().0,
                eol: d.saved_as().1,
                caret: d.edit_caret(),
                disk: Some(d.edited_from()),
            })
            .collect();
        // (Numbered while the stash is held, so a later number always has the later contents.)
        let (all, seq) = with_stash(|all| {
            all.retain(|s| s.owner != self.owner);
            all.extend(mine);
            (all.clone(), SESSION_GEN.fetch_add(1, Ordering::Relaxed) + 1)
        });
        // Writing a big buffer (a 30 MB log: ~75 ms) on its own thread, every second while typing; closing the
        // window writes at once, after any write still going.
        if force {
            write_stash(&dir, &all, seq);
        } else {
            std::thread::spawn(move || write_stash(&dir, &all, seq));
        }
        self.session_mark = mark;
    }

    /// Going away (its window or its pane closes): the unsaved edits stay in the stash, for wherever the file opens next.
    pub(super) fn close(&mut self) {
        self.stash(true);
        self.release();
    }

    /// The tab showing `path` is moving to another pane or window: its unsaved edits are that one's to open.
    pub(super) fn give_away(&mut self, path: &Path) {
        let Some(id) = self.docs.iter().find(|d| d.untitled == 0 && d.path == path && d.dirty()).map(|d| d.id) else { return };
        self.stash(true);
        with_stash(|all| all.iter_mut().filter(|s| s.owner == self.owner && s.id == id).for_each(|s| s.owner = 0));
        self.given = Some((id, std::time::Instant::now()));
    }

    /// A document given away goes once another file shows here, or the Inspector is open again (`open`, a moment after).
    fn drop_given(&mut self, moved_on: bool, open: bool) {
        let Some((id, at)) = self.given else { return };
        if moved_on || (open && at.elapsed().as_secs() >= 1) {
            self.given = None;
            self.docs.retain(|d| d.id != id);
            self.active = 0;
            self.viewer = None;
        }
    }

    fn next_untitled(&self) -> u32 {
        let used: Vec<u32> = with_stash(|all| all.iter().map(|s| s.untitled).collect());
        (1..).find(|n| !used.contains(n) && self.docs.iter().all(|d| d.untitled != *n)).unwrap_or(1)
    }

    /// The stashed edits `want` picks that no window has open, now this one's.
    fn take(&self, want: impl Fn(&Stash) -> bool) -> Option<Stash> {
        with_stash(|all| {
            let s = all.iter_mut().find(|s| s.owner == 0 && want(s))?;
            s.owner = self.owner;
            Some(s.clone())
        })
    }

    /// Shows the document with this id; those with nothing unsaved go (but the viewer's file's).
    fn show(&mut self, id: u64) {
        let viewer = self.viewer.clone();
        self.docs.retain(|d| d.id == id || d.dirty() || (d.untitled == 0 && Some(&d.path) == viewer.as_ref()));
        self.active = self.docs.iter().position(|d| d.id == id).unwrap_or(0);
    }

    /// The other documents with unsaved edits, here or left by a window that has closed: id and name.
    fn unsaved(&self) -> Vec<(u64, String)> {
        let mut out: Vec<(u64, String)> = self.docs.iter().enumerate().filter(|(i, d)| *i != self.active && d.dirty() && self.given.is_none_or(|g| g.0 != d.id)).map(|(_, d)| (d.id, d.title())).collect();
        with_stash(|all| out.extend(all.iter().filter(|s| s.owner == 0).map(|s| (s.id, s.title()))));
        out
    }

    /// Bitmaps and brushes die with their device.
    pub(super) fn device_lost(&mut self) {
        for d in &mut self.docs {
            d.device_lost();
        }
    }
}

/// What Save all says it did (None: nothing but Save as dialogs, which speak for themselves).
fn save_all_note(saved: &[String], left: &[String], failed: Option<&(String, String)>) -> Option<String> {
    if let Some((name, e)) = failed {
        return Some(format!("Couldn't save {name}: {e}"));
    }
    match (saved, left) {
        ([], []) => None,
        ([one], []) => Some(format!("Saved {one}")),
        (s, []) => Some(format!("Saved {} files", s.len())),
        (_, [one]) => Some(format!("{one} wasn't saved because it changed on disk. Open it and save it to overwrite it")),
        (_, l) => Some(format!("{} files weren't saved because they changed on disk. Open each one and save it to overwrite it", l.len())),
    }
}

fn session_dir() -> Option<PathBuf> {
    settings::data_dir().map(|d| d.join("text-session"))
}

fn text_ext(p: &Path) -> bool {
    format::of_path(p) == format::Format::Text
}

impl App {
    pub(super) fn font_spec(&self) -> FontSpec {
        let s = &self.settings;
        FontSpec { family: s.text_font.clone(), weight: s.text_font_weight, italic: s.text_font_italic, px: s.text_font_pt * 96.0 / 72.0 }
    }

    /// After every navigation and before each frame: the viewer's text file is the document shown, with the edits it
    /// was left with.
    pub(super) fn prepare_text(&mut self) {
        let want = self.current_path().filter(|_| !self.viewer.held()).filter(|p| self.placeholder.is_none() && text_ext(p)).map(Path::to_path_buf);
        let was_shown = self.text.shown;
        self.text.shown = want.is_some();
        self.text.drop_given(want != self.text.viewer, !self.preview_closed());
        if want != self.text.viewer {
            self.text.viewer = want.clone();
            if let Some(p) = want {
                let had = self.text_drop_focus();
                let id = self.text_doc_for(&p);
                self.text.show(id);
                self.text_keep_focus(had);
                self.text_check_disk();
            }
        }
        if self.text.shown != was_shown {
            if self.text.shown {
                // (`on_text_timer` stops it, once no pane shows a text file.)
                unsafe {
                    SetTimer(Some(self.hwnd), super::textview::TIMER_TEXT, 1000, None);
                }
            } else {
                self.text_blur();
            }
        }
    }

    /// This file's document, opened if it isn't yet (with the edits stashed for it): its id.
    fn text_doc_for(&mut self, p: &Path) -> u64 {
        if let Some(d) = self.text.docs.iter().find(|d| d.untitled == 0 && d.path == p) {
            return d.id;
        }
        let font = self.font_spec();
        let doc = match self.text.take(|s| s.untitled == 0 && s.path == p) {
            Some(s) => s.open(1, &font),
            None => TextView::open(p.to_path_buf(), NEXT_ID.fetch_add(1, Ordering::Relaxed), &font),
        };
        let id = doc.id;
        self.text.docs.push(doc);
        id
    }

    /// The window is closing: every pane's unsaved edits go into the stash (nothing is written to the files themselves,
    /// as Notepad does).
    pub(super) fn close_texts(&mut self) {
        self.text.close();
        for b in self.dual.iter_mut().flat_map(|d| d.bands.iter_mut()) {
            b.preview.close_text();
        }
    }

    pub(super) fn save_session(&mut self, force: bool) {
        self.text.stash(force);
    }

    // --- Documents ----------------------------------------------------------------------------------

    /// The document showing gives up the keyboard, for another to take (`text_keep_focus`). True when it had it.
    fn text_drop_focus(&mut self) -> bool {
        let Some(d) = self.text.cur_mut() else { return false };
        let had = d.has_focus();
        d.drop_focus();
        had
    }

    fn text_keep_focus(&mut self, had: bool) {
        if let Some(tv) = self.text.cur_mut().filter(|_| had) {
            tv.take_focus();
        }
    }

    /// Shows a document over the viewer's file, with the keyboard.
    fn text_show(&mut self, id: u64) {
        self.text_drop_focus();
        self.text.show(id);
        self.explorer.focused = false;
        self.text_keep_focus(true);
        self.set_ime(true);
        self.restart_caret();
        self.text_check_disk();
        self.invalidate();
    }

    /// File > New: an untitled document in the file's place.
    pub(super) fn text_new(&mut self) {
        let doc = TextView::untitled(self.text.next_untitled(), NEXT_ID.fetch_add(1, Ordering::Relaxed), &self.font_spec());
        let id = doc.id;
        self.text.docs.push(doc);
        self.text_show(id);
    }

    /// From an untitled document back to the viewer's file.
    pub(super) fn text_back(&mut self) {
        let Some(p) = self.text.viewer.clone() else { return };
        let id = self.text_doc_for(&p);
        self.text_show(id);
    }

    /// File > Unsaved files: a file opens in the viewer (its edits come with it), an untitled document over it.
    pub(super) fn text_open_unsaved(&mut self, id: u64) {
        let own = self.text.docs.iter().find(|d| d.id == id).map(|d| (d.path.clone(), d.untitled));
        let Some((path, untitled)) = own.clone().or_else(|| with_stash(|all| all.iter().find(|s| s.id == id).map(|s| (s.path.clone(), s.untitled)))) else { return };
        if untitled == 0 && path.is_file() {
            if self.text.viewer.as_ref() == Some(&path) {
                return self.text_back();
            }
            return self.open(path);
        }
        if own.is_none() {
            let n = self.text.next_untitled();
            let Some(s) = self.text.take(|s| s.id == id) else { return };
            self.text.docs.push(s.open(n, &self.font_spec()));
        }
        self.text_show(id);
    }

    /// File > Close: unsaved edits ask first.
    pub(super) fn text_close(&mut self) {
        let Some(d) = self.text.cur() else { return };
        let id = d.id;
        if d.dirty() && !d.read_only {
            let buttons = vec![
                ui::DialogButton::new("Save", Choice::Confirm),
                ui::DialogButton::new("Don't save", Choice::Discard),
                ui::DialogButton::new("Cancel", Choice::Cancel),
            ];
            let body = format!("Do you want to save the changes to {}?", d.title());
            self.open_dialog_ui(DialogKind::TextClose(id), ui::Dialog::new("Looker".into(), body, buttons, 0, false));
            return;
        }
        self.text_remove(id);
    }

    /// The Save / Don't save / Cancel answer for the document with this id.
    pub(super) fn text_close_answer(&mut self, id: u64, choice: Choice) {
        let Some(i) = self.text.docs.iter().position(|d| d.id == id) else { return };
        match choice {
            Choice::Cancel => {}
            Choice::Discard => self.text_remove(id),
            Choice::Confirm => {
                self.text.active = i;
                if self.text_save() {
                    self.text_remove(id);
                }
            }
        }
    }

    /// An untitled document gives way to the viewer's file; the file itself closes in the viewer, which goes empty.
    fn text_remove(&mut self, id: u64) {
        let Some(i) = self.text.docs.iter().position(|d| d.id == id) else { return };
        let untitled = self.text.docs.remove(i).untitled > 0;
        self.text.active = 0;
        self.save_session(false);
        if untitled {
            self.text_back();
        } else if self.text.shown {
            self.close_to_empty();
        }
        self.invalidate();
    }

    pub(super) fn text_save_all(&mut self) {
        let keep = self.text.cur().map(|d| d.id);
        // Those left by windows that have closed too.
        while let Some(s) = self.text.take(|_| true) {
            let n = self.text.next_untitled();
            self.text.docs.push(s.open(n, &self.font_spec()));
        }
        let ids: Vec<u64> = self.text.docs.iter().filter(|d| d.dirty() && !d.read_only && self.text.given.is_none_or(|g| g.0 != d.id)).map(|d| d.id).collect();
        let (mut saved, mut left, mut failed) = (Vec::new(), Vec::new(), None);
        for id in ids {
            let Some(i) = self.text.docs.iter().position(|d| d.id == id) else { continue };
            let name = self.text.docs[i].title();
            if self.text.docs[i].untitled > 0 {
                self.text.active = i;
                self.text_save_as();
                continue;
            }
            match self.text_save_quietly(i) {
                Saved::Done => saved.push(name),
                Saved::Left => left.push(name),
                Saved::Failed(e) => failed = failed.or(Some((name, e))),
            }
        }
        self.text.active = self.text.docs.iter().position(|d| Some(d.id) == keep).unwrap_or(0);
        self.save_session(false);
        if let Some(note) = save_all_note(&saved, &left, failed.as_ref()) {
            self.show_toast(note, left.is_empty() && failed.is_none());
        }
        self.invalidate();
    }

    /// File > Open: a text file, opened in the viewer.
    pub(super) fn text_open_dialog(&mut self) {
        let picked = unsafe {
            (|| -> Option<PathBuf> {
                let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let exts: Vec<String> = format::EXTENSIONS.iter().chain(format::UNREGISTERED).filter(|e| format::from_extension(Some(e)) == format::Format::Text).map(|e| format!("*.{e}")).collect();
                let pattern = HSTRING::from(exts.join(";"));
                let filters = [COMDLG_FILTERSPEC { pszName: w!("Text documents"), pszSpec: PCWSTR(pattern.as_ptr()) }];
                let _ = dlg.SetFileTypes(&filters);
                dlg.Show(Some(self.hwnd)).ok()?;
                let item = dlg.GetResult().ok()?;
                let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let out = PathBuf::from(name.to_string().unwrap_or_default());
                CoTaskMemFree(Some(name.0 as _));
                Some(out)
            })()
        };
        let Some(path) = picked else { return };
        self.open(path);
    }

    /// The font picked under Edit: every document takes it.
    pub(super) fn text_font_changed(&mut self) {
        settings::save(&self.settings);
        let f = self.font_spec();
        for d in &mut self.text.docs {
            d.set_font(&f);
        }
        self.invalidate();
    }

    // --- The menu bar -------------------------------------------------------------------------------

    /// The menu bar's height, above the text: none while it's in the toolbar.
    pub(super) fn text_rows_height(&self) -> f32 {
        if self.text_menus_at().is_some() { 0.0 } else { MENUBAR_H }
    }

    pub(super) fn draw_text_rows(&mut self, g: &Gfx, card: D2D_RECT_F) {
        let t = theme::t();
        let tools = self.text_menus_at();
        let bar = tools.unwrap_or(rect(card.left, card.top, card.right - card.left, MENUBAR_H));
        if !self.on_page() {
            g.hline(card.left + 1.0, bar.bottom, card.right - card.left - 2.0, rgb(t.divider));
        }
        // (The toolbar's height there, as its buttons are.)
        let inset = if tools.is_some() { 0.0 } else { 3.0 };

        let mut x = bar.left + if tools.is_some() || self.on_page() { 0.0 } else { 8.0 };
        let open = match self.menu {
            Some((menus::MenuKind::TextBar(k), _)) => Some(k),
            _ => None,
        };
        for (k, label) in ["File", "Edit", "View"].iter().enumerate() {
            let w = self.text_menu_w[k];
            let r = rect(x, bar.top + inset, w, bar.bottom - bar.top - 2.0 * inset);
            let hit = Hit::TextMenuBar(k as u8);
            self.hits.add(hit, r);
            let st = self.state(hit, true);
            let fg = ui::quiet_frame(g, r, ui::Kind::Toggle(open == Some(k as u8)), &st);
            g.text(&wide(label), &g.fonts.body, r, fg, Align::Center);
            x += w + MENU_GAP;
        }
        // An untitled document's name, at the right: the window and the strip name the viewer's file.
        if let Some(name) = self.text.cur().filter(|d| d.untitled > 0).map(|d| d.title()) {
            g.text(&wide(&name), &g.fonts.body, D2D_RECT_F { left: x + 8.0, right: bar.right - 14.0, ..bar }, rgb(t.label), Align::Right);
        }
    }

    pub(super) fn text_menubar_click(&mut self, k: u8) {
        if matches!(self.menu, Some((menus::MenuKind::TextBar(o), _)) if o == k) {
            self.close_menu();
            return;
        }
        let Some(r) = self.hits.rect_of(Hit::TextMenuBar(k)) else { return };
        self.text_open_bar_menu(k, r);
    }

    fn text_open_bar_menu(&mut self, k: u8, r: D2D_RECT_F) {
        let e = self.text_bar_entries(k);
        let Some(g) = &self.gfx else { return };
        self.menu = Some((menus::MenuKind::TextBar(k), ui::Menu::below(g, e, r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }

    fn text_bar_entries(&self, k: u8) -> Vec<Entry<menus::Action>> {
        let Some(tv) = self.text.cur() else { return Vec::new() };
        let ro = tv.read_only;
        let sel = tv.has_selection();
        let s = &self.settings;
        let item = |a: TextAct, glyph: u16, label: &str, accel: Option<&'static str>, enabled: bool| {
            Entry::Item(MenuItem { icon: None, tint: None, action: menus::Action::Text(a), glyph: Some(glyph), label: label.into(), accel, check: None, enabled, current: false })
        };
        let tick = |a: TextAct, label: &str, accel: Option<&'static str>, on: bool, enabled: bool| {
            Entry::Item(MenuItem { icon: None, tint: None, action: menus::Action::Text(a), glyph: None, label: label.into(), accel, check: Some(on), enabled, current: false })
        };
        match k {
            0 => {
                let unsaved = self.text.unsaved();
                let mut e = vec![item(TextAct::New, 0xE710, "New", accel(Cmd::TextNew), true), item(TextAct::Open, 0xE8E5, "Open", accel(Cmd::OpenFile), true)];
                if let Some(p) = self.text.viewer.as_ref().filter(|_| tv.untitled > 0) {
                    e.push(item(TextAct::Back, 0xE72B, &format!("Back to {}", doc_title(p, 0)), None, true));
                }
                if !unsaved.is_empty() {
                    let list = unsaved.iter().map(|(id, name)| item(TextAct::Unsaved(*id), 0xE8A5, name, None, true)).collect();
                    e.push(Entry::Sub(Some(0xE8A5), "Unsaved files".into(), list));
                }
                e.extend([
                    Entry::Separator,
                    item(TextAct::Save, 0xE74E, "Save", accel(Cmd::Save), !ro),
                    item(TextAct::SaveAs, 0xE792, "Save as", accel(Cmd::SaveAs), !ro),
                    item(TextAct::SaveAll, 0xEA35, "Save all", accel(Cmd::SaveAll), !unsaved.is_empty() || (tv.dirty() && !ro)),
                    Entry::Separator,
                    item(TextAct::PageSetup, 0xE7C3, "Page setup", None, true),
                    item(TextAct::Print, 0xE749, "Print", accel(Cmd::Print), true),
                    Entry::Separator,
                    item(TextAct::Close, 0xE711, "Close", accel(Cmd::CloseTab), true),
                ]);
                e
            }
            1 => {
                let fonts = self.installed_families();
                let font_entries: Vec<Entry<menus::Action>> =
                    fonts.iter().enumerate().map(|(i, f)| tick(TextAct::Font(i as u8), f, None, *f == s.text_font, true)).collect();
                let style_entries: Vec<Entry<menus::Action>> = STYLES
                    .iter()
                    .enumerate()
                    .map(|(i, (name, w, it))| tick(TextAct::FontStyle(i as u8), name, None, *w == s.text_font_weight && *it == s.text_font_italic, true))
                    .collect();
                let size_entries: Vec<Entry<menus::Action>> =
                    SIZES.iter().enumerate().map(|(i, p)| tick(TextAct::FontSize(i as u8), &format!("{p} pt"), None, (*p - s.text_font_pt).abs() < 0.01, true)).collect();
                vec![
                    item(TextAct::Undo, 0xE7A7, "Undo", Some("Ctrl+Z"), !ro),
                    item(TextAct::Redo, 0xE7A6, "Redo", Some("Ctrl+Y"), !ro),
                    Entry::Separator,
                    item(TextAct::Cut, 0xE8C6, "Cut", Some("Ctrl+X"), sel && !ro),
                    item(TextAct::Copy, 0xE8C8, "Copy", Some("Ctrl+C"), sel),
                    item(TextAct::Paste, 0xE77F, "Paste", Some("Ctrl+V"), !ro),
                    item(TextAct::Delete, 0xE74D, "Delete", Some("Del"), sel && !ro),
                    Entry::Separator,
                    item(TextAct::Find, 0xE721, "Find", accel(Cmd::Find), true),
                    item(TextAct::FindNext, 0xE70D, "Find next", accel(Cmd::FindNext), true),
                    item(TextAct::FindPrev, 0xE70E, "Find previous", accel(Cmd::FindPrev), true),
                    item(TextAct::Replace, 0xF804, "Replace", accel(Cmd::Replace), !ro),
                    item(TextAct::GoTo, 0xE8FD, "Go to line", accel(Cmd::GoToLine), true),
                    Entry::Separator,
                    item(TextAct::SelectAll, 0xE8B3, "Select all", Some("Ctrl+A"), true),
                    item(TextAct::TimeDate, 0xEC92, "Time/Date", accel(Cmd::TimeDate), !ro),
                    Entry::Separator,
                    Entry::Sub(Some(0xE8D2), format!("Font: {}", s.text_font), font_entries),
                    Entry::Sub(Some(0xE8DD), "Font style".into(), style_entries),
                    Entry::Sub(Some(0xE8E8), format!("Font size: {} pt", s.text_font_pt), size_entries),
                ]
            }
            _ => {
                let md = tv.is_markdown();
                vec![
                    item(TextAct::ZoomIn, 0xE8A3, "Zoom in", accel(Cmd::ZoomIn), true),
                    item(TextAct::ZoomOut, 0xE71F, "Zoom out", accel(Cmd::ZoomOut), true),
                    item(TextAct::ZoomReset, 0xE9A6, "Restore default zoom", accel(Cmd::Fit), true),
                    Entry::Separator,
                    tick(TextAct::StatusBar, "Status bar", None, s.text_status, true),
                    tick(TextAct::LineNumbers, "Line numbers", None, s.text_numbers, true),
                    tick(TextAct::Wrap, "Word wrap", None, s.text_wrap, true),
                    Entry::Separator,
                    tick(TextAct::Spell, "Spell check", None, s.text_spell, true),
                    tick(TextAct::Autocorrect, "Autocorrect", None, s.text_autocorrect, s.text_spell),
                    tick(TextAct::Markdown, "Formatted Markdown", None, s.text_markdown, md),
                ]
            }
        }
    }

    /// The families of `FAMILIES` that are installed.
    pub(super) fn installed_families(&self) -> Vec<String> {
        static FOUND: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let Some(g) = &self.gfx else { return vec!["Consolas".into()] };
        FOUND
            .get_or_init(|| unsafe {
                let mut col: Option<windows::Win32::Graphics::DirectWrite::IDWriteFontCollection1> = None;
                if g.text.dwrite.GetSystemFontCollection(false, &mut col, false).is_err() {
                    return vec!["Consolas".into()];
                }
                let Some(col) = col else { return vec!["Consolas".into()] };
                FAMILIES
                    .iter()
                    .filter(|f| {
                        let (mut idx, mut exists) = (0u32, windows::core::BOOL(0));
                        col.FindFamilyName(&HSTRING::from(**f), &mut idx, &mut exists).is_ok() && exists.as_bool()
                    })
                    .map(|f| f.to_string())
                    .collect()
            })
            .clone()
    }

    pub(super) fn text_pick_font(&mut self, a: TextAct) {
        match a {
            TextAct::Font(i) => {
                if let Some(f) = self.installed_families().get(i as usize) {
                    self.settings.text_font = f.clone();
                }
            }
            TextAct::FontStyle(i) => {
                if let Some((_, w, it)) = STYLES.get(i as usize) {
                    self.settings.text_font_weight = *w;
                    self.settings.text_font_italic = *it;
                }
            }
            TextAct::FontSize(i) => {
                if let Some(p) = SIZES.get(i as usize) {
                    self.settings.text_font_pt = *p;
                }
            }
            _ => return,
        }
        self.text_font_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stash(id: u64, path: &str, untitled: u32, text: &str) -> Stash {
        Stash { owner: 7, id, path: path.into(), untitled, text: Arc::new(text.encode_utf16().collect()), encoding: 1, eol: 0, caret: 3, disk: None }
    }

    #[test]
    fn unsaved_edits_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("looker-stash-{}", std::process::id()));
        write_stash(&dir, &[stash(901, "C:\\notes\\a.txt", 0, "one\ntwo \u{1F600}"), stash(902, "", 2, "loose")], 1);
        // As older versions left it: a tab with no edits.
        let f = dir.join("session.txt");
        let old = std::fs::read_to_string(&f).unwrap();
        std::fs::write(&f, format!("active=0\n{old}tab=C:\\notes\\b.txt\t0\t\t0\t0\t0\n")).unwrap();
        let back = read_stash(&dir);
        assert_eq!(back.iter().map(|s| (s.title(), s.owner, s.caret, s.encoding)).collect::<Vec<_>>(), vec![("a.txt".into(), 0, 3, 1), ("Untitled 2".into(), 0, 3, 1)]);
        assert_eq!(String::from_utf16_lossy(&back[0].text), "one\ntwo \u{1F600}");
        // Saved or closed: its buffer goes.
        write_stash(&dir, &back[1..], u64::MAX - 1);
        assert_eq!(read_stash(&dir).len(), 1);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn font() -> FontSpec {
        FontSpec { family: "Consolas".into(), weight: 400, italic: false, px: 14.0 }
    }

    /// Edits kept over a restart, the file changed by something else meanwhile: Ctrl+S warns first.
    #[test]
    fn kept_edits_know_the_file_changed() {
        let dir = std::env::temp_dir().join(format!("looker-stash-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "old").unwrap();
        let mut s = stash(903, &file.display().to_string(), 0, "my edits");
        s.disk = Some(TextView::open(file.clone(), 1, &font()).edited_from());
        write_stash_files(&dir, &[s], u64::MAX);
        assert!(!read_stash(&dir)[0].open(1, &font()).disk_changed);
        std::fs::write(&file, "changed elsewhere").unwrap();
        let back = read_stash(&dir)[0].open(1, &font());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(back.disk_changed);
    }

    /// A buffer that can't be written now (a full disk) keeps its last good copy, and its line.
    #[test]
    fn a_failed_write_keeps_the_last_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("looker-stash-full-{}", std::process::id()));
        write_stash_files(&dir, &[stash(904, "", 1, "first")], u64::MAX);
        // Shared for reading only: writing it fails, as on a full disk.
        let hold = std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("buffer-904.txt")).unwrap();
        write_stash_files(&dir, &[stash(904, "", 1, "first and more")], u64::MAX);
        drop(hold);
        let back = read_stash(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.len(), 1);
        assert_eq!(String::from_utf16_lossy(&back[0].text), "first");
    }

    /// Edits that can't be read when Looker starts (a virus scanner has them) aren't dropped by the next write.
    #[test]
    fn locked_edits_are_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("looker-stash-locked-{}", std::process::id()));
        write_stash_files(&dir, &[stash(905, "", 1, "one"), stash(906, "", 2, "two")], u64::MAX);
        let lock = |f: &str| std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(f)).unwrap();
        let names = |v: &[Stash]| v.iter().map(|s| String::from_utf16_lossy(&s.text)).collect::<Vec<_>>();
        // One of the buffers.
        let hold = lock("buffer-905.txt");
        let back = read_stash(&dir);
        assert_eq!(names(&back), ["two"]);
        assert!(back[0].id > 906, "a new document could take a kept buffer's name");
        assert!(read_kept(&dir).is_empty());
        write_stash_files(&dir, &back, 1);
        drop(hold);
        let more = read_kept(&dir);
        assert_eq!(names(&more), ["one"]);
        assert!(read_kept(&dir).is_empty());
        // A write from before it was read has it still; one after has it as any other.
        write_stash_files(&dir, &back, 0);
        assert_eq!(std::fs::read_to_string(dir.join("session.txt")).unwrap().lines().count(), 2);
        write_stash_files(&dir, &[back, more].concat(), u64::MAX);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        // The list itself.
        let hold = lock("session.txt");
        assert!(read_stash(&dir).is_empty());
        write_stash_files(&dir, &[stash(907, "", 3, "three")], u64::MAX);
        drop(hold);
        assert_eq!(names(&read_kept(&dir)).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_all_says_what_it_left() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(save_all_note(&[], &[], None), None);
        assert_eq!(save_all_note(&s(&["a.txt"]), &[], None).unwrap(), "Saved a.txt");
        assert_eq!(save_all_note(&s(&["a.txt", "b.txt"]), &[], None).unwrap(), "Saved 2 files");
        assert!(save_all_note(&s(&["a.txt"]), &s(&["b.txt"]), None).unwrap().starts_with("b.txt wasn't saved because"));
        assert_eq!(save_all_note(&[], &s(&["b.txt"]), Some(&("c.txt".into(), "disk full".into()))).unwrap(), "Couldn't save c.txt: disk full");
    }
}
