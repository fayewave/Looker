//! Putting files into an archive, and making a new one: the archive window's Add and New archive, the menus' and the
//! command palette's. Files dropped on the list come this way too. A new archive is made empty where it's saved, and
//! opened to be filled.

use windows::Win32::UI::Shell::{FOS_ALLOWMULTISELECT, FileSaveDialog, IFileSaveDialog};

use super::super::*;
use super::*;

/// Why a locked archive takes no files (the new one would have no password).
pub(super) const LOCKED: &str = "files can't be added to an archive with a password";

/// Why files can't be added, as a sentence.
pub(in crate::app) fn refusal(why: &str) -> String {
    match why.strip_prefix("files can't") {
        Some(rest) => format!("Files can't{rest}"),
        None => format!("Can't add: {why}"),
    }
}

/// What Windows' dialogs answer in a test, which mustn't show one: LOOKER_TEST_PICK, paths with | between them.
fn test_picks() -> Option<Vec<PathBuf>> {
    let v = std::env::var_os("LOOKER_TEST_PICK").filter(|_| multi::test_run())?;
    Some(v.to_string_lossy().split('|').filter(|p| !p.is_empty()).map(PathBuf::from).collect())
}

/// Where a new archive named `picked` in the Save dialog goes, and what it is: the kind its name says, else the one
/// chosen in the list (`seven`), added to the name.
fn named(picked: PathBuf, seven: bool) -> (PathBuf, arc::NewKind) {
    let ext = picked.extension().map(|e| e.to_string_lossy().to_lowercase());
    match ext.as_deref() {
        Some("zip") => (picked, arc::NewKind::Zip),
        Some("7z") => (picked, arc::NewKind::SevenZip),
        _ => {
            let kind = if seven { arc::NewKind::SevenZip } else { arc::NewKind::Zip };
            let (dir, name) = (picked.parent().unwrap_or(Path::new("")), format!("{}.{}", file_name(&picked), kind.ext()));
            // (Windows asked about replacing the name without it.)
            (crate::explorer::free_name(dir, &name), kind)
        }
    }
}

/// What `paths` would be called in folder `dir` of an archive.
fn names_in<'a>(paths: &'a [PathBuf], dir: &'a str) -> impl Iterator<Item = String> + 'a {
    paths.iter().map(move |p| if dir.is_empty() { file_name(p) } else { format!("{dir}/{}", file_name(p)) })
}

/// The entries of `list` that `paths` added in `dir` would meet by name (Windows' way: case aside).
fn met<'a>(list: &'a [Entry], paths: &[PathBuf], dir: &str) -> Vec<&'a Entry> {
    let names: std::collections::HashSet<String> = names_in(paths, dir).map(|n| n.to_lowercase()).collect();
    list.iter().filter(|e| names.contains(&e.path.to_lowercase())).collect()
}

/// The question before they're added, when some are there already: its title and what it asks.
fn replace_question(met: &[&Entry], place: &str) -> Option<(&'static str, String)> {
    match met {
        [] => None,
        [e] if e.dir => Some(("Replace files", format!("\u{201c}{}\u{201d} is already in \u{201c}{place}\u{201d}. Files with the same names in it will be replaced.", e.name()))),
        [e] => Some(("Replace file", format!("\u{201c}{}\u{201d} is already in \u{201c}{place}\u{201d}. Do you want to replace it?", e.name()))),
        more => Some(("Replace files", format!("{} of these are already in \u{201c}{place}\u{201d}. Do you want to replace them?", more.len()))),
    }
}

impl App {
    /// Whether files can go into the archive showing, or why not. None while that isn't known: it's asked on a thread
    /// (a slow drive froze a drag), which `wait` gives a moment (a local archive answers at once).
    pub(super) fn archive_can_add(&mut self, wait: bool) -> Option<Result<(), String>> {
        let a = self.archive.as_mut()?;
        a.list()?;
        if crate::tempfiles::is_opened(&a.path) {
            return Some(Err("files can't be added to an archive inside another one".into()));
        }
        if a.locks(None).0 > 0 {
            return Some(Err(if zip_by_name(&a.path) { "enter its password first" } else { LOCKED }.into()));
        }
        let known = a.writable.get_or_insert_with(|| {
            let known = Arc::new(OnceLock::new());
            let (k, p) = (known.clone(), a.path.clone());
            let _ = std::thread::Builder::new().name("archive-can-add".into()).spawn(move || k.set(crate::decodehost::archive_can_add(&p)));
            known
        });
        for _ in 0..if wait { 10 } else { 0 } {
            if known.get().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        known.get().cloned()
    }

    /// Add's drop-down, under its button: files or a folder (Windows' dialog picks one or the other). A second click
    /// closes it. Where files can't be added it says why.
    pub(super) fn archive_add_menu(&mut self, button: Hit) {
        if matches!(self.menu, Some((menus::MenuKind::ArchiveAdd, _))) {
            self.close_menu();
            return;
        }
        if self.archive_refuses_files() {
            return;
        }
        let Some(r) = self.hits.rect_of(button) else { return };
        let e = vec![menus::item(menus::Action::ArchiveAddFiles, 0xE8A5, "Files\u{2026}", None, true), menus::item(menus::Action::ArchiveAddFolder, 0xE8B7, "Folder\u{2026}", None, true)];
        self.show_menu_below(menus::MenuKind::ArchiveAdd, e, r);
    }

    /// Says so when files can't be added now.
    fn archive_refuses_files(&mut self) -> bool {
        let why = match self.archive_can_add(true) {
            _ if self.extracting.is_some() => "Another archive is still being worked on".to_string(),
            Some(Err(why)) => refusal(&why),
            Some(Ok(())) => return false,
            None => "The archive is still being read".to_string(),
        };
        self.show_toast(why, false);
        true
    }

    /// Add files… and Add folder…: picked in Windows' dialog, into the folder showing.
    pub(in crate::app) fn archive_add_picked(&mut self, folder: bool) {
        if self.archive_refuses_files() {
            return;
        }
        let Some((dir, name)) = self.archive.as_ref().map(|a| (a.dir.clone(), file_name(&a.path))) else { return };
        let picked = self.pick_to_add(folder, &name);
        self.archive_drop_in(picked, dir);
    }

    fn pick_to_add(&self, folder: bool, archive: &str) -> Vec<PathBuf> {
        if let Some(t) = test_picks() {
            return t;
        }
        let picked = unsafe {
            (|| -> Option<Vec<PathBuf>> {
                let dlg = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let o = dlg.GetOptions().ok()?;
                let _ = dlg.SetOptions(if folder { o | FOS_ALLOWMULTISELECT | FOS_PICKFOLDERS } else { o | FOS_ALLOWMULTISELECT });
                let _ = dlg.SetTitle(&HSTRING::from(format!("Add to \u{201c}{archive}\u{201d}")));
                let _ = dlg.SetOkButtonLabel(w!("Add"));
                dlg.Show(Some(self.hwnd)).ok()?;
                let items = dlg.GetResults().ok()?;
                let mut out = Vec::new();
                for i in 0..items.GetCount().ok()? {
                    // (A phone's files have no path: they can't be picked here.)
                    let Ok(name) = items.GetItemAt(i).and_then(|it| it.GetDisplayName(SIGDN_FILESYSPATH)) else { continue };
                    out.push(PathBuf::from(name.to_string().unwrap_or_default()));
                    CoTaskMemFree(Some(name.0 as _));
                }
                Some(out)
            })()
        };
        picked.unwrap_or_default()
    }

    /// Files for the archive's folder `dir`, picked or dropped: asked about first when some are there already.
    pub(in crate::app) fn archive_drop_in(&mut self, paths: Vec<PathBuf>, dir: String) {
        let paths = crate::explorer::outermost(paths);
        let Some(a) = self.archive.as_ref().filter(|_| !paths.is_empty()) else { return };
        let place = if dir.is_empty() { file_name(&a.path) } else { dir.rsplit('/').next().unwrap_or(&dir).to_string() };
        let Some((title, body)) = a.list().and_then(|l| replace_question(&met(l, &paths, &dir), &place)) else { return self.archive_add(paths, dir) };
        let archive = a.path.clone();
        let buttons = vec![ui::DialogButton::new("Replace", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::ArchiveReplace { archive, paths, dir }, ui::Dialog::new(title.into(), body, buttons, 0, false));
    }

    /// The answer was Replace.
    pub(in crate::app) fn archive_replace(&mut self, archive: &Path, paths: Vec<PathBuf>, dir: String) {
        if self.archive.as_ref().is_some_and(|a| a.path == archive) {
            self.archive_add(paths, dir);
        }
    }

    /// Adds them, in a window of its own.
    fn archive_add(&mut self, paths: Vec<PathBuf>, dir: String) {
        let Some(a) = self.archive.as_mut() else { return };
        if self.extracting.is_some() {
            self.show_toast("Another archive is still being worked on", false);
            return;
        }
        // (Never in the open where they were to be locked.)
        let pw = arc::password(&a.path);
        if a.locks_new && pw.is_none() {
            self.show_toast("This archive has changed since its password was entered. Open it again to add files.", false);
            return;
        }
        // The thumbnail thread may still be reading it: stop that first.
        a.thumb_gen.fetch_add(1, Ordering::Relaxed);
        // (Selected once they're in.)
        a.keep = names_in(&paths, &dir).collect();
        let archive = a.path.clone();
        let ex = Extracting::new(Slot::Files, "Adding", file_name(&archive), 0, None);
        let w = ex.clone();
        let run = move || {
            let (total, links) = arc::measure(&paths);
            w.set_total(total);
            let r = crate::decodehost::archive_add(&archive, &paths, &dir, pw.as_deref(), &mut |written, _| {
                w.set_done(written);
                w.go_on()
            });
            if r.is_ok() && pw.is_some() {
                arc::remember(&archive, pw); // (for the new one in its place)
            }
            Done::ArchiveAdded { archive, dir, result: r.map(|n| (n, links)) }
        };
        self.start_in_window(ex, Box::new(run));
    }

    /// Set password…, on an empty ZIP.
    pub(in crate::app) fn archive_set_password(&mut self) {
        if let Some(p) = self.archive_path().map(Path::to_path_buf) {
            self.ask_new_password(NewLock::Empty(p));
        }
    }

    /// What's added to the empty ZIP `archive` is locked with `pw` from now on (None: isn't). It's kept in memory only.
    pub(in crate::app) fn archive_lock_new(&mut self, archive: &Path, pw: Option<String>) {
        if let Some(a) = self.archive.as_mut().filter(|a| a.path == archive && a.list().is_some_and(|l| l.is_empty())) {
            a.locks_new = pw.is_some();
            arc::remember(archive, pw);
        }
        self.invalidate();
    }

    /// New archive: where and what it's called in Windows' Save dialog (starting in `dir`), then made empty and opened.
    pub(in crate::app) fn new_archive(&mut self, dir: Option<PathBuf>) {
        let dir = dir.or_else(|| self.current_path().and_then(crate::tempfiles::home));
        let Some((to, kind)) = self.pick_new_archive(dir.as_deref()) else { return };
        crate::fileops::spawn(self.hwnd, false, move || Done::ArchiveMade { result: arc::create_empty(&to, kind).map(|()| to) });
    }

    fn pick_new_archive(&self, dir: Option<&Path>) -> Option<(PathBuf, arc::NewKind)> {
        if let Some(t) = test_picks() {
            return t.into_iter().next().map(|p| named(p, false));
        }
        unsafe {
            let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dlg.SetTitle(w!("New archive"));
            let _ = dlg.SetOkButtonLabel(w!("Create"));
            let _ = dlg.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("ZIP archive (*.zip)"), pszSpec: w!("*.zip") }, COMDLG_FILTERSPEC { pszName: w!("7z archive (*.7z)"), pszSpec: w!("*.7z") }]);
            let _ = dlg.SetDefaultExtension(w!("zip"));
            let first = dir.map_or_else(|| PathBuf::from("New archive.zip"), |d| crate::explorer::free_name(d, "New archive.zip"));
            let _ = dlg.SetFileName(&HSTRING::from(file_name(&first)));
            if let Some(item) = dir.and_then(|d| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(d.as_os_str()), None).ok()) {
                let _ = dlg.SetFolder(&item);
            }
            dlg.Show(Some(self.hwnd)).ok()?;
            let name = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let out = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            Some(named(out, dlg.GetFileTypeIndex().is_ok_and(|i| i == 2)))
        }
    }

    pub(in crate::app) fn on_archive_made(&mut self, result: Result<PathBuf, String>) {
        match result {
            Ok(path) => {
                self.explorer_refresh();
                self.open_new_archive(path);
            }
            Err(e) => self.show_toast(format!("Couldn't create the archive: {e}"), false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_archive_is_what_its_name_says() {
        let at = |s: &str| PathBuf::from(format!("Z:\\none\\{s}"));
        assert_eq!(named(at("a.zip"), true), (at("a.zip"), arc::NewKind::Zip));
        assert_eq!(named(at("a.7Z"), false), (at("a.7Z"), arc::NewKind::SevenZip));
        assert_eq!(named(at("v1.2"), false), (at("v1.2.zip"), arc::NewKind::Zip));
        assert_eq!(named(at("notes"), true), (at("notes.7z"), arc::NewKind::SevenZip));
    }

    #[test]
    fn asks_before_replacing() {
        let e = |path: &str, dir: bool| Entry { path: path.into(), dir, size: 0, mtime: 0, encrypted: false };
        let list = [e("a.txt", false), e("Photos", true), e("Photos/a.txt", false), e("b.txt", false)];
        let ask = |paths: &[&str], dir: &str| replace_question(&met(&list, &paths.iter().map(PathBuf::from).collect::<Vec<_>>(), dir), "x.zip").map(|q| q.1);
        assert_eq!(ask(&["C:\\new.txt"], ""), None);
        assert_eq!(ask(&["C:\\b.txt"], "Photos"), None);
        assert_eq!(ask(&["C:\\A.TXT"], "").unwrap(), "\u{201c}a.txt\u{201d} is already in \u{201c}x.zip\u{201d}. Do you want to replace it?");
        assert!(ask(&["C:\\a.txt"], "Photos").is_some());
        assert!(ask(&["C:\\Photos"], "").unwrap().contains("Files with the same names"));
        assert!(ask(&["C:\\a.txt", "C:\\b.txt", "C:\\c.txt"], "").unwrap().starts_with("2 of these"));
    }
}
