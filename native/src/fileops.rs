//! File actions, ported from `Services/FileOperationsService.cs`: rotate-and-save, recycle, set as wallpaper,
//! and the pixels "Copy image" puts on the clipboard. Each runs on its own short-lived thread (they touch the
//! disk, and recycling or setting the wallpaper can take a while) and posts a [`Done`] back to the window.
//! Every action is failure-tolerant: a denied or impossible operation reports `false`/`None`, never panics.

use std::os::windows::ffi::OsStrExt;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Foundation::{PropertyType, PropertyValue};
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapFlip, BitmapPixelFormat, BitmapPropertySet, BitmapRotation, BitmapTypedValue,
};
use windows::Storage::FileAccessMode;
use windows::Storage::Streams::FileRandomAccessStream;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory2, IWICImagingFactory};
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW, WM_APP,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

use crate::format::{self, Format};
use crate::imaging;

/// Posted with a boxed [`Done`] in the LPARAM.
pub const WM_FILE_OP: u32 = WM_APP + 4;

/// Full-size premultiplied BGRA, for the clipboard.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub enum Done {
    /// The names in folders batch rename has items in, by `renamer::folder_key`, for listing `serial`.
    RenameFolders { serial: usize, names: Vec<(String, HashSet<String>)> },
    Rotated { path: PathBuf, ok: bool },
    /// `bin`: its file in the Recycle Bin (None when it was deleted for good), for undo.
    Recycled { path: PathBuf, ok: bool, bin: Option<PathBuf> },
    Wallpaper { ok: bool },
    /// The decode for "Copy image" (None when the file couldn't be decoded: the file still goes on the
    /// clipboard, just without a bitmap).
    Copied { path: PathBuf, image: Option<Image> },
    /// A rename (in the list or the Rename dialog), so it can be undone.
    /// `want`: the name an undo or redo was after, so one that failed can be tried again.
    RenamedItem { from: PathBuf, to: Result<PathBuf, String>, want: Option<PathBuf>, origin: Origin },
    /// The explorer's moves and copies (drag and drop, paste), and their undos.
    Transferred(Transfer),
    /// The explorer's delete of a selection: each path, whether it went and its file in the Recycle Bin. `undo`: these were what a copy (or
    /// shortcuts, `true`) made, recycled to undo it (their pairs, to redo).
    /// `origin`: the user's delete, or a redo's.
    RecycledMany { paths: Vec<(PathBuf, bool, Option<PathBuf>)>, undo: Option<(Vec<(PathBuf, PathBuf)>, Origin, bool)>, origin: Origin },
    /// A delete undone: the items back in place, those still in the bin (each path and its file there), and why.
    Undeleted { back: Vec<(PathBuf, PathBuf)>, left: Vec<(PathBuf, PathBuf)>, why: Option<String> },
    /// "New folder", and its undo (`removed`).
    /// A new folder, or (`file`) a new empty file (the command row's New ▸ Text document).
    NewFolder { path: Result<PathBuf, String>, want: Option<PathBuf>, origin: Origin, file: bool },
    FolderRemoved { path: PathBuf, ok: bool, origin: Origin, file: bool },
    /// Which tagged paths are folders, for the sidebar (`App::read_tagged`).
    TaggedFolders(std::collections::HashSet<String>),
    /// More is known about a folder an Inspector shows (app/folderinfo.rs): draw it.
    FolderFacts,
    /// Rip DVD: the disc read (or why it can't be ripped), and a finished rip.
    DvdOpened { path: PathBuf, result: Result<Box<crate::dvd::Disc>, String> },
    Ripped { out: PathBuf, result: Result<u32, String> },
    /// Archives extracted from the explorer's menu (app/extract.rs).
    Extracted(crate::app::ExtractResult),
    /// Rename with several picked (app/batchrename.rs), and its undo: the renames done and those that failed.
    /// `left`: those an undo or redo couldn't do but could another time.
    RenamedMany { pairs: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)>, left: Vec<(PathBuf, PathBuf)>, origin: Origin },
    /// Compress to: the archive written (or why not), how many files went in, and what was left out (app/extract.rs).
    Compressed { dest: PathBuf, result: Result<(usize, Vec<(PathBuf, String)>), String> },
    /// Files dropped into the folder `dir` of an archive (app/archive.rs): how many went in, and how many links didn't.
    ArchiveAdded { archive: PathBuf, dir: String, result: Result<(usize, usize), String> },
    /// New archive: made empty, to be opened (app/archive/change.rs).
    ArchiveMade { result: Result<PathBuf, String> },
    /// A file opened from an archive: the copy taken out, or None when Looker can't show it (app/archive/open.rs).
    ArchiveOpened { name: String, result: Result<Option<PathBuf>, String> },
    /// An archive to extract needs a password, and one typed in was tried (app/unlock.rs).
    ArchiveLocked(Box<crate::app::Locked>),
    PasswordTried { locked: Box<crate::app::Locked>, result: Result<bool, String> },
    /// An archive's rows copied: extracted to these, for the clipboard.
    ArchiveCopied { result: Result<Vec<PathBuf>, String> },
    /// Convert to: the files written, the pictures that couldn't be converted and why, whether it was stopped.
    Converted { target: crate::convert::Target, written: Vec<PathBuf>, failed: Vec<(PathBuf, String)>, cancelled: bool },
    /// The info card's Ctrl+S: each file, the edits written into it, and how it went.
    MetaWritten { results: Vec<(PathBuf, Vec<(crate::metawrite::Field, Option<String>)>, Result<(), String>)> },
    /// An edit saved (app/edit.rs): the photo, the file written (or why not), and whether it was a copy.
    Edited { path: PathBuf, out: Result<PathBuf, String>, copy: bool },
    /// Virtual files dropped in (`virtualdrop.rs`): what was written, and whether to open it (dropped somewhere
    /// that isn't a folder: written to a temporary folder first).
    VirtualDropped { written: crate::virtualdrop::Written, open: bool },
    /// Shortcuts made in `dest` (Alt-drag, a right-drag's "Create shortcuts here").
    Shortcuts { dest: PathBuf, made: Vec<(PathBuf, PathBuf)>, failed: Vec<(PathBuf, String)>, origin: Origin },
    /// The Recycle Bin's Restore, Delete permanently or Empty (`shellplace.rs`): what was done, and how it went.
    BinDone { what: &'static str, result: Result<(), String> },
    /// A phone's file copied to a temporary folder to open it (`shellplace::fetch`).
    Fetched(Result<(PathBuf, PathBuf), String>),
    /// The list's "Sign in…" for a share: signed in (true), cancelled (false), or why not.
    SignedIn(Result<bool, String>),
    /// The folders pinned to File Explorer's Quick access, for the Bookmarks heading's import (`shellplace`).
    QuickAccess(Vec<PathBuf>),
    /// Paste edits onto photos picked in the explorer (app/batchedit.rs).
    EditsPasted(crate::app::PasteResult),
}

static WORKING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held while a thread changes files: Looker's process stays until all are gone (`App::finish_first`).
pub struct Working(());

impl Working {
    pub fn start() -> Working {
        WORKING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Working(())
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        WORKING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether any thread is changing files.
pub fn working() -> bool {
    WORKING.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// Runs `job` on a new thread with COM initialised and posts its result to `hwnd`. `sta` for shell work
/// that may show UI (recycling a file that can't go to the Recycle Bin asks first). Looker doesn't end before it has.
pub fn spawn(hwnd: HWND, sta: bool, job: impl FnOnce() -> Done + Send + 'static) {
    start(hwnd, sta, Some(Working::start()), job);
}

/// `spawn` for a job that only reads: closing Looker doesn't wait for it.
pub fn spawn_reading(hwnd: HWND, sta: bool, job: impl FnOnce() -> Done + Send + 'static) {
    start(hwnd, sta, None, job);
}

fn start(hwnd: HWND, sta: bool, working: Option<Working>, job: impl FnOnce() -> Done + Send + 'static) {
    let hwnd = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("file-op".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, if sta { COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE } else { COINIT_MULTITHREADED });
            }
            let ptr = Box::into_raw(Box::new(job()));
            unsafe {
                if PostMessageW(Some(HWND(hwnd as _)), WM_FILE_OP, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                    drop(Box::from_raw(ptr));
                }
            }
            drop(working);
        })
        .ok();
}

pub(crate) fn wic() -> Option<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok() }
}

fn err(e: windows::core::Error) -> String {
    let says = e.message().to_string();
    if !says.trim().is_empty() {
        return says;
    }
    engine_error(e.code()).map_or_else(|| format!("Windows gave error {:#010X}", e.code().0 as u32), Into::into)
}

/// What the copy engine's own errors mean (`COPYENGINE_E_*`, sherrors.h): Windows has no text for them.
fn engine_error(hr: HRESULT) -> Option<&'static str> {
    let code = hr.0 as u32;
    if code >> 16 != 0x8027 {
        return None;
    }
    Some(match code & 0xFFFF {
        0x00 | 0x01 => "it was cancelled",
        0x02 => "it needs an administrator",
        0x03 | 0x05 => "it's already there",
        0x09 | 0x0A => "a folder can't go into itself",
        0x0B => "there's a file with the folder's name",
        0x0C => "there's a folder with the file's name",
        0x0D => "the file is too big for that drive",
        0x0E | 0x32 | 0x33 => "the disk is full",
        0x0F..=0x14 => "a disc can't be written to like this",
        0x15..=0x1A => "it's on a disc, which can't be changed",
        0x1B | 0x1C => "Windows doesn't allow its name",
        0x1D | 0x1E | 0x38 | 0x3B | 0x3C => "its name or path is too long",
        0x1F | 0x20 => "a drive itself can't be moved or copied",
        0x21 | 0x22 | 0x3F => "you don't have permission",
        0x23 => "it isn't there any more",
        0x24 => "the folder it goes to isn't there any more",
        0x25 | 0x26 => "the network connection was lost",
        0x27 | 0x28 => "it's open in another app",
        0x29..=0x2C => "something with that name is already there",
        0x2D..=0x31 | 0x34 => "some of what's stored with it would be lost",
        0x35 => "it can't be read",
        0x36 | 0x37 | 0x3A => "it doesn't fit in the Recycle Bin",
        0x3D => "the folder isn't empty",
        0x3E => "that drive's top folder can't hold any more files",
        0x42 | 0x45 | 0x46 => "the cloud storage app couldn't provide it",
        0x48 | 0x4A | 0x4C => "your organization doesn't allow it",
        _ => return None,
    })
}

// --- Renaming many ----------------------------------------------------------------------------------

/// Renames `from` to `to` unless something else has that name (`std::fs::rename` replaces it). A change of case only
/// is a rename like any other.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (f, t) = (wide(from), wide(to));
    // The error is Win32's own number, for the caller's message (and `ErrorKind::AlreadyExists`).
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|e| {
        let code = e.code().0 as u32;
        if code >> 16 == 0x8007 { std::io::Error::from_raw_os_error((code & 0xFFFF) as i32) } else { std::io::Error::other(e.message()) }
    })
}

fn taken(to: &Path) -> String {
    format!("There's already something called \u{201C}{}\u{201D}", crate::explorer::folder_name(to))
}

fn why_not(e: std::io::Error, to: &Path) -> String {
    if e.kind() == std::io::ErrorKind::AlreadyExists { taken(to) } else { e.to_string() }
}

/// The pairs of an undo or redo worth trying again: the item is still there and nothing else has the name it's to
/// get. (One that can never work would block everything before it on the undo list.)
pub fn could_retry(pairs: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    pairs
        .iter()
        .filter(|(f, t)| std::fs::symlink_metadata(f).is_ok() && (crate::explorer::same_path(f, t) || std::fs::symlink_metadata(t).is_err()))
        .cloned()
        .collect()
}

/// Renames each `(from, to)` (same folder). When a new name is another's old one (a swap, or names shifting along),
/// everything goes through a temporary name first so none is in the way. A name another file has by now is left to
/// it. Returns the pairs done and those that failed (a failure part way leaves the others done, each pair on its own).
pub fn rename_many(all: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, String)>) {
    let mut done = Vec::new();
    let mut failed = Vec::new();
    // The names another file has: that item keeps its old name, which may be in the way of the next one in turn.
    let mut pairs = all.to_vec();
    loop {
        let olds: HashSet<String> = pairs.iter().map(|(f, _)| f.to_string_lossy().to_lowercase()).collect();
        let before = pairs.len();
        pairs.retain(|(f, t)| {
            let blocked = !olds.contains(&t.to_string_lossy().to_lowercase()) && std::fs::symlink_metadata(t).is_ok();
            if blocked {
                failed.push((f.clone(), taken(t)));
            }
            !blocked
        });
        if pairs.len() == before {
            break;
        }
    }
    let olds: HashSet<String> = pairs.iter().map(|(f, _)| f.to_string_lossy().to_lowercase()).collect();
    let crossing = pairs.iter().any(|(f, t)| {
        let tl = t.to_string_lossy().to_lowercase();
        tl != f.to_string_lossy().to_lowercase() && olds.contains(&tl)
    });
    if !crossing {
        for (f, t) in &pairs {
            match rename_new(f, t) {
                Ok(()) => done.push((f.clone(), t.clone())),
                Err(e) => failed.push((f.clone(), why_not(e, t))),
            }
        }
        return (done, failed);
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let mut parked = Vec::new();
    for (i, (f, t)) in pairs.iter().enumerate() {
        let tmp = f.with_file_name(format!(".looker-rename-{stamp}-{i}"));
        match rename_new(f, &tmp) {
            Ok(()) => parked.push((f.clone(), tmp, t.clone())),
            Err(e) => failed.push((f.clone(), e.to_string())),
        }
    }
    for (f, tmp, t) in parked {
        match rename_new(&tmp, &t) {
            Ok(()) => done.push((f, t)),
            Err(e) => {
                // Back to its old name if it can be; else it keeps the temporary one and says so.
                let why = why_not(e, &t);
                if rename_new(&tmp, &f).is_err() {
                    failed.push((f, format!("{why} (it's now {})", tmp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())));
                } else {
                    failed.push((f, why));
                }
            }
        }
    }
    (done, failed)
}

// --- Recycle ----------------------------------------------------------------------------------------

/// Moves the file to the Recycle Bin. A file that can't be recycled (a network share) is not deleted
/// silently: the shell asks first (`FOF_WANTNUKEWARNING`), with the window as the owner.
pub fn recycle(path: &Path, owner: isize) -> bool {
    recycle_to(path, owner).0
}

/// `recycle`, and the item's file in the bin (None when Windows deleted it for good, after asking).
pub fn recycle_to(path: &Path, owner: isize) -> (bool, Option<PathBuf>) {
    let (_, ok, bin) = recycle_all(vec![path.to_path_buf()], owner).remove(0);
    (ok, bin)
}

/// `recycle_to` for each of `paths`, as one operation of Windows' (each on its own took 23 ms), with its progress window
/// and Cancel when it takes a while. One that can't be deleted leaves the others to go.
pub fn recycle_all(paths: Vec<PathBuf>, owner: isize) -> Vec<(PathBuf, bool, Option<PathBuf>)> {
    let done = Arc::new(Mutex::new(Vec::new()));
    let mut queued: HashSet<usize> = HashSet::new();
    let r = (|| -> windows::core::Result<bool> {
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            let silent = if owner == 0 { FOF_SILENT.0 } else { 0 };
            op.SetOperationFlags(FILEOPERATION_FLAGS(
                FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0 | FOF_NOERRORUI.0 | silent | FOFX_RECYCLEONDELETE.0,
            ))?;
            let _ = op.SetOwnerWindow(HWND(owner as _));
            let sink: IFileOperationProgressSink = Sink { done: done.clone(), deletes: true, merged: None }.into();
            let cookie = op.Advise(&sink)?;
            for (i, p) in paths.iter().enumerate() {
                let item = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p.as_os_str()), None);
                if item.and_then(|item| op.DeleteItem(&item, None)).is_ok() {
                    queued.insert(i);
                }
            }
            let r = if queued.is_empty() { Ok(()) } else { op.PerformOperations() };
            let _ = op.Unadvise(cookie);
            r?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        }
    })();
    if let Err(e) = &r {
        crate::trace::mark(format!("recycle failed: {}", err(e.clone())));
    }
    let whole = matches!(r, Ok(true));
    let said: std::collections::HashMap<String, Finished> = done.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default().into_iter().map(|f| (crate::explorer::norm(&f.from), f)).collect();
    paths
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let f = said.get(&crate::explorer::norm(&p));
            // (A phone's item can't be looked for: what was said of it goes.)
            let went = f.map_or(whole && queued.contains(&i), |f| f.hr.is_ok());
            let ok = went && std::fs::symlink_metadata(&p).is_err();
            let bin = f.filter(|_| ok).and_then(|f| f.to.clone());
            (p, ok, bin)
        })
        .collect()
}

/// Undoes deletes: each `(path, its file in the bin)` back where it was. What came back, what's still in the bin with
/// its place free (so it can be tried again), and why anything didn't. On an STA thread.
pub fn undelete(pairs: Vec<(PathBuf, PathBuf)>, owner: isize) -> Done {
    let there = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    // One with something else in its place by now stays in the bin: Windows would ask to replace it.
    let (blocked, free): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|(p, _)| there(p));
    let files: Vec<PathBuf> = free.iter().map(|(_, b)| b.clone()).filter(|b| there(b)).collect();
    let mut why = if files.is_empty() { None } else { crate::shellplace::restore(&files, owner).err() };
    let (back, left): (Vec<_>, Vec<_>) = free.into_iter().partition(|(p, _)| there(p));
    if why.is_none() {
        if let Some((p, _)) = blocked.first() {
            why = Some(taken(p));
        } else if !left.is_empty() {
            why = Some("it isn't in the Recycle Bin any more".into());
        }
    }
    Done::Undeleted { back, left: left.into_iter().filter(|(_, b)| there(b)).collect(), why }
}

// --- Rename -----------------------------------------------------------------------------------------

/// The path a rename to `new_name` would produce: trimmed, with the original extension kept when the new
/// name has none (the dialog pre-selects only the base name). Err with a message the toast can show.
pub fn rename_target(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    let name = new_name.trim().trim_end_matches('.');
    if name.is_empty() {
        return Err("Type a name".into());
    }
    if name.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        return Err("A file name can't contain any of these characters: \\ / : * ? \" < > |".into());
    }
    let mut name = name.to_string();
    if Path::new(&name).extension().is_none_or(|e| e.is_empty()) {
        if let Some(ext) = path.extension().filter(|e| !e.is_empty()) {
            name.push('.');
            name.push_str(&ext.to_string_lossy());
        }
    }
    Ok(path.with_file_name(name))
}

/// Renames in place. A case-only change is a real rename; an existing other file is never replaced.
pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    let to = rename_target(path, new_name)?;
    if to == path {
        return Ok(to);
    }
    let same_file = to.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
    if !same_file && std::fs::symlink_metadata(&to).is_ok() {
        return Err(format!("There's already a file called \u{201C}{}\u{201D}", to.file_name().unwrap_or_default().to_string_lossy()));
    }
    rename_new(path, &to).map_err(|e| if e.kind() == std::io::ErrorKind::AlreadyExists { taken(&to) } else { format!("Couldn't rename: {e}") })?;
    Ok(to)
}

/// Undo and redo's rename: back to exactly `to` (no extension carried over, as a typed name has), never over
/// another file.
pub fn rename_exact(path: &Path, to: &Path) -> Result<PathBuf, String> {
    rename_new(path, to).map_err(|e| if e.kind() == std::io::ErrorKind::AlreadyExists { taken(to) } else { format!("Couldn't rename: {e}") })?;
    Ok(to.to_path_buf())
}

/// A path that's the shell's name for an item with no file (a phone's), not a file path.
pub fn is_shell_name(p: &Path) -> bool {
    p.to_string_lossy().starts_with("::")
}

/// A phone's item renamed through the copy engine. Its shell name (an object id) stays as it was.
fn rename_shell(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    let name = new_name.trim();
    if name.is_empty() {
        return Err("A name can't be empty".into());
    }
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI)?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
            op.RenameItem(&item, &HSTRING::from(name), None)?;
            op.PerformOperations()?;
            if op.GetAnyOperationsAborted()?.as_bool() { Err(windows::Win32::Foundation::E_ABORT.into()) } else { Ok(()) }
        }
    })();
    r.map(|_| path.to_path_buf()).map_err(|e| format!("Couldn't rename: {}", err(e)))
}

/// "New folder" in a phone's folder, through the copy engine (it numbers a taken name). The new folder's shell name.
fn new_folder_shell(dir: &Path) -> Result<PathBuf, String> {
    let done = Arc::new(Mutex::new(Vec::new()));
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FILEOPERATION_FLAGS(FOF_NO_UI.0 | FOF_RENAMEONCOLLISION.0))?;
            let sink: IFileOperationProgressSink = Sink { done: done.clone(), deletes: false, merged: None }.into();
            let cookie = op.Advise(&sink)?;
            let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
            op.NewItem(&folder, 0x10, &HSTRING::from("New folder"), PCWSTR::null(), None)?;
            let r = op.PerformOperations();
            let _ = op.Unadvise(cookie);
            r
        }
    })();
    r.map_err(|e| format!("Couldn't make a folder: {}", err(e)))?;
    let made = done.lock().unwrap().iter().find_map(|f| f.to.clone().filter(|_| f.hr.is_ok()));
    made.ok_or_else(|| "Couldn't make a folder here".into())
}

/// Renames a file or folder. A folder's name is taken as typed (no extension carried over).
pub fn rename_item(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    if is_shell_name(path) {
        return rename_shell(path, new_name);
    }
    if !path.is_dir() {
        return rename(path, new_name);
    }
    let name = new_name.trim().trim_end_matches('.');
    let probe = path.with_file_name("x");
    let to = rename_target(&probe, name).map(|_| path.with_file_name(name))?;
    if to == path {
        return Ok(to);
    }
    let same = to.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
    if !same && std::fs::symlink_metadata(&to).is_ok() {
        return Err(format!("There's already something called \u{201C}{name}\u{201D}"));
    }
    rename_new(path, &to).map_err(|e| if e.kind() == std::io::ErrorKind::AlreadyExists { taken(&to) } else { format!("Couldn't rename: {e}") })?;
    Ok(to)
}

// --- Moves, copies, new folders (the explorer's) ------------------------------------------------------

/// Who asked for a file operation: the user, or undo / redo replaying one (the result goes on the other
/// stack).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    User,
    Undo,
    Redo,
}

/// What a move or copy did: every item that went, from where to where, and what didn't.
pub struct Transfer {
    pub copy: bool,
    pub pairs: Vec<(PathBuf, PathBuf)>,
    pub failed: Vec<(PathBuf, String)>,
    pub origin: Origin,
    /// What an undo or redo couldn't do but could another time, as its step had it: `(from, to)`.
    pub left: Vec<(PathBuf, PathBuf)>,
    /// Cancelled partway (Windows' progress window): `pairs` is what went before.
    pub stopped: bool,
    /// Folders an undo made again to put things back in (a merge had removed them): the redo removes them.
    pub made: Vec<PathBuf>,
}

impl Transfer {
    fn new(copy: bool, origin: Origin) -> Transfer {
        Transfer { copy, pairs: Vec::new(), failed: Vec::new(), origin, left: Vec::new(), stopped: false, made: Vec::new() }
    }
}

// The copy engine's HRESULTs for a cancel (sherrors.h; not in windows-rs).
const COPYENGINE_E_USER_CANCELLED: HRESULT = HRESULT(0x8027_0000_u32 as i32);
const E_CANCELLED: HRESULT = HRESULT(0x8007_04C7_u32 as i32);
/// Skip, in Windows' name clash window: it counts as a success, and the file there isn't the one that was sent.
const COPYENGINE_S_USER_IGNORED: HRESULT = HRESULT(0x0027_0005);

fn cancelled(hr: HRESULT) -> bool {
    hr == COPYENGINE_E_USER_CANCELLED || hr == E_CANCELLED
}

/// One item the copy engine finished (`PostCopyItem` / `PostMoveItem`), at any depth: a folder copied to
/// another drive, or merged, reports its contents one by one too.
#[derive(Debug)]
struct Finished {
    from: PathBuf,
    to: Option<PathBuf>,
    hr: HRESULT,
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    done: Arc<Mutex<Vec<Finished>>>,
    /// Deletes are noted too, with the item's file in the bin (not a move's between drives, which end in one).
    deletes: bool,
    /// For copies and moves: the folders something goes into that were there before, as `norm` keys. The ones asked for
    /// to begin with; a folder merging into one of the same name adds that one as it starts.
    merged: Option<Arc<Mutex<HashSet<String>>>>,
}

fn item_path(item: Option<&IShellItem>) -> Option<PathBuf> {
    unsafe {
        // A phone's item has no file path: the shell's name for it, as Looker's rows carry it.
        let item = item?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).or_else(|_| item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

impl Sink_Impl {
    fn note(&self, from: Ref<IShellItem>, hr: HRESULT, made: Ref<IShellItem>) {
        if let (Some(from), Ok(mut done)) = (item_path(from.as_ref()), self.done.lock()) {
            done.push(Finished { from, to: item_path(made.as_ref()), hr });
        }
    }

    /// `item` is about to go into `folder`. (Asked as it happens: reading everything in the folder first took long for a
    /// big one.)
    fn starts(&self, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) {
        let Some(merged) = &self.merged else { return };
        let Some(folder) = item_path(folder.as_ref()) else { return };
        // Only a folder that was there can have another inside that was.
        if !merged.lock().is_ok_and(|m| m.contains(&crate::explorer::norm(&folder))) {
            return;
        }
        let Some(from) = item_path(item.as_ref()) else { return };
        let given = if name.is_null() { String::new() } else { unsafe { name.to_string() }.unwrap_or_default() };
        let to = if given.is_empty() { folder.join(crate::explorer::folder_name(&from)) } else { folder.join(given) };
        if to.is_dir() && from.is_dir() {
            if let Ok(mut m) = merged.lock() {
                m.insert(crate::explorer::norm(&to));
            }
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) -> windows::core::Result<()> {
        self.starts(item, folder, name);
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, hr: HRESULT, made: Ref<IShellItem>) -> windows::core::Result<()> {
        self.note(item, hr, made);
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) -> windows::core::Result<()> {
        self.starts(item, folder, name);
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, hr: HRESULT, made: Ref<IShellItem>) -> windows::core::Result<()> {
        self.note(item, hr, made);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, item: Ref<IShellItem>, hr: HRESULT, made: Ref<IShellItem>) -> windows::core::Result<()> {
        if self.deletes {
            self.note(item, hr, made);
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, hr: HRESULT, made: Ref<IShellItem>) -> windows::core::Result<()> {
        if let Ok(mut done) = self.done.lock() {
            done.push(Finished { from: PathBuf::new(), to: item_path(made.as_ref()), hr });
        }
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// One item for [`perform`]: what, into which folder, under which name (None: its own).
type Job = (PathBuf, PathBuf, Option<String>);

/// Runs `jobs` as one `IFileOperation` (Windows' copy engine: long paths, moves across drives that never leave
/// half a copy, the administrator prompt for protected folders). `owner`: Windows' progress window and its
/// name-clash (Replace / Skip / Keep both), error and elevation dialogs, owned by that window; None shows
/// nothing (tests: a clash replaces, folders merge). Everything that finished, at any depth, and whether
/// it was cancelled. An item that can't even be queued (gone since) comes back as a failure.
/// `merged` gets the folders merged into, on top of those they go into (`Sink::merged`).
fn perform(jobs: &[Job], copy: bool, owner: Option<isize>, merged: &Arc<Mutex<HashSet<String>>>) -> windows::core::Result<(Vec<Finished>, bool)> {
    let done = Arc::new(Mutex::new(Vec::new()));
    if let Ok(mut m) = merged.lock() {
        m.extend(jobs.iter().map(|j| crate::explorer::norm(&j.1)));
    }
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(match owner {
            Some(_) => FOF_NOCONFIRMMKDIR,
            None => FOF_NO_UI,
        })?;
        if let Some(h) = owner {
            let _ = op.SetOwnerWindow(HWND(h as _));
        }
        let sink: IFileOperationProgressSink = Sink { done: done.clone(), deletes: false, merged: Some(merged.clone()) }.into();
        let cookie = op.Advise(&sink)?;
        let mut queued = 0;
        for (from, dir, name) in jobs {
            let r = (|| -> windows::core::Result<()> {
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(from.as_os_str()), None)?;
                let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
                let name = name.as_deref().map(HSTRING::from);
                let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
                if copy { op.CopyItem(&item, &folder, name, None) } else { op.MoveItem(&item, &folder, name, None) }
            })();
            match r {
                Ok(()) => queued += 1,
                Err(e) => done.lock().unwrap().push(Finished { from: from.clone(), to: None, hr: e.code() }),
            }
        }
        let mut stopped = false;
        if queued > 0 {
            if let Err(e) = op.PerformOperations() {
                if !cancelled(e.code()) && done.lock().unwrap().is_empty() {
                    let _ = op.Unadvise(cookie);
                    return Err(e);
                }
                stopped = cancelled(e.code());
            }
            stopped |= op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool());
        }
        let _ = op.Unadvise(cookie);
        let done = std::mem::take(&mut *done.lock().unwrap());
        Ok((done, stopped))
    }
}

/// Sorts what [`perform`] finished into `out`: failures of the items asked for (`tops`; a cancel isn't one),
/// and the pairs `keep` picks (the depth a step can be undone at).
fn collect(out: &mut Transfer, jobs: &[Job], r: windows::core::Result<(Vec<Finished>, bool)>, keep: impl Fn(&Path, &Path) -> bool) {
    let tops: HashSet<String> = jobs.iter().map(|j| crate::explorer::norm(&j.0)).collect();
    match r {
        Err(e) => out.failed.extend(jobs.iter().map(|j| (j.0.clone(), err(e.clone())))),
        Ok((done, stopped)) => {
            out.stopped = stopped;
            for f in done {
                if f.hr.is_err() {
                    if !cancelled(f.hr) && tops.contains(&crate::explorer::norm(&f.from)) {
                        out.failed.push((f.from, err(windows::core::Error::from(f.hr))));
                    }
                } else if let Some(to) = f.to.filter(|to| f.hr != COPYENGINE_S_USER_IGNORED && keep(&f.from, to)) {
                    out.pairs.push((f.from, to));
                }
            }
        }
    }
}


/// Explorer's name for a copy beside its original: "name - Copy.ext", then "name - Copy (2).ext"…
fn copy_name(folder: &Path, name: &str) -> String {
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) if !s.is_empty() && !folder.join(name).is_dir() => (s.to_string_lossy().into_owned(), format!(".{}", e.to_string_lossy())),
        _ => (name.to_string(), String::new()),
    };
    std::iter::once(format!("{stem} - Copy{ext}"))
        .chain((2..10_000).map(|n| format!("{stem} - Copy ({n}){ext}")))
        .find(|c| std::fs::symlink_metadata(folder.join(c)).is_err())
        .unwrap_or_else(|| format!("{stem} - Copy{ext}"))
}

/// Moves (or copies) each of `items` into `dest` through Windows' copy engine ([`perform`]): a taken name
/// asks (Replace, Skip, Keep both), a copy into its own folder becomes "name - Copy", a folder onto a folder
/// of the same name merges. A folder never goes into itself, and an item already in `dest` isn't moved onto
/// itself. The pairs are what undo needs: the items themselves, but inside a merged folder its contents
/// (undoing it must not recycle or move what was there before).
pub fn transfer(items: &[PathBuf], dest: &Path, copy: bool, origin: Origin, owner: Option<isize>) -> Transfer {
    let mut out = Transfer::new(copy, origin);
    let mut jobs = Vec::new();
    for from in items {
        if crate::explorer::within(dest, from) {
            out.failed.push((from.clone(), "A folder can't go into itself".into()));
            continue;
        }
        if !copy && from.parent().is_some_and(|p| crate::explorer::same_path(p, dest)) {
            continue;
        }
        let target = dest.join(crate::explorer::folder_name(from));
        if crate::explorer::same_path(&target, from) {
            // A copy into its own folder (the engine does nothing with it unnamed): "name - Copy", as Explorer.
            jobs.push((from.clone(), dest.to_path_buf(), Some(copy_name(dest, &crate::explorer::folder_name(from)))));
            continue;
        }
        jobs.push((from.clone(), dest.to_path_buf(), None));
    }
    if jobs.is_empty() {
        return out;
    }
    let merged = Arc::default();
    let r = perform(&jobs, copy, owner, &merged);
    let merged = merged.lock().map(|m| m.clone()).unwrap_or_default();
    collect(&mut out, &jobs, r, |_, to| {
        let key = |p: &Path| crate::explorer::norm(p);
        // What went into a folder that was there, but not such a folder itself. (A phone's have no path to go by.)
        !merged.contains(&key(to)) && to.parent().is_some_and(|p| crate::explorer::same_path(p, dest) || merged.contains(&key(p)))
    });
    out
}

/// Puts moved items back where they came from (undoing a move): each `to` goes back to its `from`, or a free
/// name beside it should that be taken now, its folder made again if it's gone (a merge moved the contents
/// and removed it). `made`: the folders the step before this one made again so, to go once they're empty.
pub fn transfer_back(pairs: &[(PathBuf, PathBuf)], made: &[PathBuf], origin: Origin, owner: Option<isize>) -> Transfer {
    let mut out = Transfer::new(false, origin);
    let mut jobs = Vec::new();
    for (from, to) in pairs {
        let Some(dir) = from.parent() else { continue };
        let gone: Vec<PathBuf> = dir.ancestors().take_while(|d| !d.exists()).map(Path::to_path_buf).collect();
        if std::fs::create_dir_all(dir).is_ok() {
            out.made.extend(gone);
        }
        let back = crate::explorer::free_name(dir, &crate::explorer::folder_name(from));
        jobs.push((to.clone(), dir.to_path_buf(), Some(crate::explorer::folder_name(&back))));
    }
    if jobs.is_empty() {
        return out;
    }
    let tops: HashSet<String> = jobs.iter().map(|j| crate::explorer::norm(&j.0)).collect();
    let r = perform(&jobs, false, owner, &Arc::default());
    collect(&mut out, &jobs, r, |from, _| tops.contains(&crate::explorer::norm(from)));
    let mut made = made.to_vec();
    made.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in made {
        remove_empty_folder(&d);
    }
    let back: HashSet<String> = out.pairs.iter().map(|(from, _)| crate::explorer::norm(from)).collect();
    out.left = pairs.iter().filter(|(_, to)| !back.contains(&crate::explorer::norm(to)) && std::fs::symlink_metadata(to).is_ok()).cloned().collect();
    out
}

/// Makes a copy step's copies again (redoing it), each in the folder it was in: a copy that merged into folders has
/// its files in several (its folder made again if it's gone).
pub fn copy_again(pairs: &[(PathBuf, PathBuf)], owner: Option<isize>) -> Transfer {
    let mut out = Transfer::new(true, Origin::Redo);
    let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for (from, to) in pairs {
        let Some(dir) = to.parent() else { continue };
        match groups.iter_mut().find(|(d, _)| crate::explorer::same_path(d, dir)) {
            Some((_, items)) => items.push(from.clone()),
            None => groups.push((dir.to_path_buf(), vec![from.clone()])),
        }
    }
    for (dir, items) in groups {
        let _ = std::fs::create_dir_all(&dir);
        let t = transfer(&items, &dir, true, Origin::Redo, owner);
        out.pairs.extend(t.pairs);
        out.failed.extend(t.failed);
        if t.stopped {
            out.stopped = true;
            break;
        }
    }
    if out.pairs.is_empty() {
        out.left = pairs.iter().filter(|(from, _)| std::fs::symlink_metadata(from).is_ok()).cloned().collect();
    }
    out
}

/// Explorer's shortcut name for `target`: "name - Shortcut.lnk" (a drive's: "Local Disk (C) - Shortcut.lnk").
fn shortcut_name(target: &Path) -> String {
    let name = crate::explorer::folder_name(target).replace([':', '\\'], "");
    format!("{name} - Shortcut.lnk")
}

/// Makes a shortcut (`.lnk`) in `dest` to each of `targets`, named as Explorer names them ("name - Shortcut",
/// then "(2)"…). COM (an STA) must be up on the calling thread.
pub fn make_shortcuts(targets: &[PathBuf], dest: &Path) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, String)>) {
    use windows::Win32::System::Com::IPersistFile;
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for t in targets {
        let to = crate::explorer::free_name(dest, &shortcut_name(t));
        let r = (|| -> windows::core::Result<()> {
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(t.as_os_str()))?;
                if let Some(dir) = t.parent() {
                    let _ = link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()));
                }
                let file: IPersistFile = windows::core::Interface::cast(&link)?;
                file.Save(&HSTRING::from(to.as_os_str()), true)
            }
        })();
        match r {
            Ok(()) => made.push((t.clone(), to)),
            Err(e) => failed.push((t.clone(), err(e))),
        }
    }
    (made, failed)
}

/// Makes "New folder" (or "New folder (2)"…) in `dir`.
pub fn new_folder(dir: &Path) -> Result<PathBuf, String> {
    if is_shell_name(dir) {
        return new_folder_shell(dir);
    }
    let p = crate::explorer::free_name(dir, "New folder");
    std::fs::create_dir(&p).map(|_| p).map_err(|e| format!("Couldn't make a folder: {e}"))
}

/// "New Text Document.txt" (or "… (2).txt"), empty, in `dir`.
pub fn new_text_file(dir: &Path) -> Result<PathBuf, String> {
    if is_shell_name(dir) {
        return Err("Files can't be made here".into());
    }
    let p = crate::explorer::free_name(dir, "New Text Document.txt");
    std::fs::OpenOptions::new().write(true).create_new(true).open(&p).map(|_| p).map_err(|e| format!("Couldn't make a file: {e}"))
}

/// Makes `p` again, empty (redoing a new file).
pub fn make_empty_file(p: &Path) -> Result<PathBuf, String> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(p).map(|_| p.to_path_buf()).map_err(|e| format!("Couldn't make the file again: {e}"))
}

/// Removes a file only if it's still empty (undoing a new file).
pub fn remove_empty_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == 0) && std::fs::remove_file(p).is_ok()
}

/// Removes a folder only if it's still empty (undoing "New folder").
pub fn remove_empty_folder(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none()) && std::fs::remove_dir(p).is_ok()
}

// --- Rotate -----------------------------------------------------------------------------------------

fn encoder_for(path: &Path) -> Option<windows::core::GUID> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => BitmapEncoder::JpegEncoderId().ok(),
        "png" => BitmapEncoder::PngEncoderId().ok(),
        "tif" | "tiff" => BitmapEncoder::TiffEncoderId().ok(),
        "bmp" | "dib" => BitmapEncoder::BmpEncoderId().ok(),
        _ => None,
    }
}

/// Rotates the file by `degrees` clockwise (a multiple of 90) for the encodable formats (JPEG, PNG, TIFF,
/// BMP). An upright file (no EXIF orientation) is transcoded, which keeps all its metadata; an EXIF-oriented
/// one has its orientation and the turn put into the pixels and its tag set upright (the tag would otherwise
/// compose with the turn), the rest of its metadata kept too. Writes a sibling temp file and swaps it in, then bumps the write time so the cache key changes.
pub fn rotate(path: &Path, degrees: i32) -> Result<(), String> {
    let delta = degrees.rem_euclid(360);
    if delta == 0 {
        return Err("no rotation".into());
    }
    let encoder = encoder_for(path).ok_or("format can't be re-encoded")?;
    let name = path.file_name().ok_or("no file name")?.to_string_lossy().into_owned();
    let temp = path.with_file_name(format!(".{name}.looker.tmp"));
    let f = wic().ok_or("WIC unavailable")?;
    let orientation = imaging::wic::orientation(&f, path);
    // A photo with something after its picture (a motion photo's video, an HDR photo's gain map, which turns with
    // it): its tag says the turn, and every byte of the rest stays.
    if std::fs::read(path).is_ok_and(|b| imaging::jpeg::has_tail(&b)) {
        crate::metawrite::write_set(path, &orientation_set(turned(orientation, delta))?)?;
        touch(path);
        return Ok(());
    }
    let encoder = crate::photoedit::encoder_of_content(path).unwrap_or(encoder);
    let result = (|| {
        let r = transcode_rotate(path, &temp, delta, orientation);
        if orientation == 1 {
            r?;
        } else if let Err(e) = r {
            crate::trace::mark(format!("rotate: transcoding failed ({e}), writing the pixels anew"));
            bake_rotate(&f, path, &temp, encoder, delta)?;
        }
        replace_file(&temp, path)
    })();
    let _ = std::fs::remove_file(&temp);
    result?;
    touch(path);
    Ok(())
}

/// A new cache key even if the write preserved the write time.
fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

/// The EXIF orientation of a picture that has orientation `o`, turned `delta` degrees clockwise.
fn turned(o: u16, delta: i32) -> u16 {
    (0..delta / 90).fold(o, |o, _| match o {
        2 => 7,
        3 => 8,
        4 => 5,
        5 => 2,
        6 => 3,
        7 => 4,
        8 => 1,
        _ => 6,
    })
}

fn orientation_set(o: u16) -> Result<BitmapPropertySet, String> {
    let set = BitmapPropertySet::new().map_err(err)?;
    let v = BitmapTypedValue::Create(&PropertyValue::CreateUInt16(o).map_err(err)?, PropertyType::UInt16).map_err(err)?;
    set.Insert(&HSTRING::from("System.Photo.Orientation"), &v).map_err(err)?;
    Ok(set)
}

fn rotation(delta: i32) -> BitmapRotation {
    match delta {
        90 => BitmapRotation::Clockwise90Degrees,
        180 => BitmapRotation::Clockwise180Degrees,
        270 => BitmapRotation::Clockwise270Degrees,
        _ => BitmapRotation::None,
    }
}

pub(crate) fn open_stream(path: &Path, mode: FileAccessMode) -> Result<windows::Storage::Streams::IRandomAccessStream, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    FileRandomAccessStream::OpenAsync(&HSTRING::from(absolute.as_os_str()), mode).and_then(|op| op.join()).map_err(err)
}

/// The file transcoded with the turn and what its EXIF `orientation` asks for in the pixels: all its metadata is copied,
/// and an orientation other than upright is set to upright.
fn transcode_rotate(path: &Path, temp: &Path, delta: i32, orientation: u16) -> Result<(), String> {
    std::fs::File::create(temp).map_err(|e| e.to_string())?;
    let src = open_stream(path, FileAccessMode::Read)?;
    let dst = open_stream(temp, FileAccessMode::ReadWrite)?;
    let decoder = BitmapDecoder::CreateAsync(&src).and_then(|op| op.join()).map_err(err)?;
    // Transcoding copies all metadata; the transform rotates the raster.
    let encoder = BitmapEncoder::CreateForTranscodingAsync(&dst, &decoder).and_then(|op| op.join()).map_err(err)?;
    // Mirrored first, then turned (the transform's order).
    let (mirrored, turn) = match orientation {
        2 => (true, 0),
        3 => (false, 180),
        4 => (true, 180),
        5 => (true, 270),
        6 => (false, 90),
        7 => (true, 90),
        8 => (false, 270),
        _ => (false, 0),
    };
    let t = encoder.BitmapTransform().map_err(err)?;
    if mirrored {
        t.SetFlip(BitmapFlip::Horizontal).map_err(err)?;
    }
    t.SetRotation(rotation((delta + turn) % 360)).map_err(err)?;
    if orientation != 1 {
        encoder.BitmapProperties().map_err(err)?.SetPropertiesAsync(&orientation_set(1)?).and_then(|op| op.join()).map_err(err)?;
    }
    encoder.FlushAsync().and_then(|op| op.join()).map_err(err)?;
    Ok(())
}

fn bake_rotate(f: &IWICImagingFactory, path: &Path, temp: &Path, encoder_id: windows::core::GUID, delta: i32) -> Result<(), String> {
    // Display-oriented, sRGB, premultiplied pixels at full size; then turn the buffer ourselves.
    let d = imaging::wic::decode(f, imaging::wic::Source::File(path), 0, 0).map_err(err)?;
    let (w, h) = (d.width, d.height);
    let (pixels, nw, nh) = rotate_bgra(&d.frames[0].pixels, w, h, delta);
    std::fs::File::create(temp).map_err(|e| e.to_string())?;
    let dst = open_stream(temp, FileAccessMode::ReadWrite)?;
    let encoder = if encoder_id == BitmapEncoder::JpegEncoderId().map_err(err)? {
        let options = BitmapPropertySet::new().map_err(err)?;
        let quality = BitmapTypedValue::Create(&PropertyValue::CreateSingle(0.95).map_err(err)?, PropertyType::Single).map_err(err)?;
        options.Insert(&HSTRING::from("ImageQuality"), &quality).map_err(err)?;
        BitmapEncoder::CreateWithEncodingOptionsAsync(encoder_id, &dst, &options).and_then(|op| op.join()).map_err(err)?
    } else {
        BitmapEncoder::CreateAsync(encoder_id, &dst).and_then(|op| op.join()).map_err(err)?
    };
    let (dx, dy) = crate::photoedit::resolution(path, delta % 180 != 0);
    encoder.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied, nw, nh, dx, dy, &pixels).map_err(err)?;
    crate::photoedit::copy_metadata(path, &encoder);
    encoder.FlushAsync().and_then(|op| op.join()).map_err(err)?;
    Ok(())
}

/// Rotates a tightly packed 4-byte-per-pixel buffer by 90/180/270° clockwise. Returns the new size.
pub fn rotate_bgra(src: &[u8], w: u32, h: u32, delta: i32) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let mut dst = vec![0u8; src.len()];
    let px = |i: usize| &src[i * 4..i * 4 + 4];
    match delta {
        180 => {
            for y in 0..h {
                for x in 0..w {
                    let d = (y * w + x) * 4;
                    dst[d..d + 4].copy_from_slice(px((h - 1 - y) * w + (w - 1 - x)));
                }
            }
            (dst, w as u32, h as u32)
        }
        270 => {
            // Counter-clockwise: the new row `dy` is the old column `w - 1 - dy`, read top to bottom.
            for dy in 0..w {
                for dx in 0..h {
                    let d = (dy * h + dx) * 4;
                    dst[d..d + 4].copy_from_slice(px(dx * w + (w - 1 - dy)));
                }
            }
            (dst, h as u32, w as u32)
        }
        _ => {
            // Clockwise: the new row `dy` is the old column `dy`, read bottom to top.
            for dy in 0..w {
                for dx in 0..h {
                    let d = (dy * h + dx) * 4;
                    dst[d..d + 4].copy_from_slice(px((h - 1 - dx) * w + dy));
                }
            }
            (dst, h as u32, w as u32)
        }
    }
}

/// Swaps `temp` in for `dest`, keeping dest's attributes; a plain rename over it where the filesystem can't (some
/// network shares, FAT), and an overwrite copy where neither works (dest open in an app that lets it be written but
/// not replaced). Should that copy fail part way, `temp` stays beside it under a name of its own, which the error says.
pub(crate) fn replace_file(temp: &Path, dest: &Path) -> Result<(), String> {
    for tries in 0..5 {
        let r = unsafe {
            ReplaceFileW(&HSTRING::from(dest.as_os_str()), &HSTRING::from(temp.as_os_str()), PCWSTR::null(), REPLACE_FILE_FLAGS(0), None, None)
        };
        match r {
            Ok(()) => return Ok(()),
            // Held for a moment (Defender, a sync app): ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED.
            Err(e) if tries < 4 && matches!(e.code().0 as u32, 0x8007_0020 | 0x8007_0005) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    if std::fs::rename(temp, dest).is_ok() {
        return Ok(());
    }
    // Opened before anything is cut: a dest that can't be written at all is left as it was.
    std::fs::OpenOptions::new().write(true).open(dest).map_err(|e| e.to_string())?;
    std::fs::copy(temp, dest).map(|_| ()).map_err(|e| {
        let kept = crate::explorer::free_name(dest.parent().unwrap_or(Path::new("")), &crate::explorer::folder_name(dest));
        match std::fs::rename(temp, &kept) {
            Ok(()) => format!("{e}. The new version is in {}", crate::explorer::folder_name(&kept)),
            Err(_) => e.to_string(),
        }
    })
}

/// Writes `bytes` as the file `dest`: whole into a temporary file beside it, then swapped in, so a full disk or a
/// share that goes away half way leaves the old contents. In a folder where no file can be made, straight over it.
pub(crate) fn write_whole(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    // Through a link, to the file it stands for.
    let real = match std::fs::symlink_metadata(dest) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(dest).map_err(|e| e.to_string())?,
        _ => dest.to_path_buf(),
    };
    let name = real.file_name().ok_or("no file name")?.to_string_lossy().into_owned();
    let temp = real.with_file_name(format!(".{name}.looker.tmp"));
    let mut f = match std::fs::File::create(&temp) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return std::fs::write(&real, bytes).map_err(|e| e.to_string()),
        Err(e) => return Err(e.to_string()),
    };
    let r = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    let r = r.map_err(|e| e.to_string()).and_then(|_| if real.exists() { replace_file(&temp, &real) } else { std::fs::rename(&temp, &real).map_err(|e| e.to_string()) });
    if r.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    r
}

// --- Pixels for the clipboard and the wallpaper -----------------------------------------------------

/// The whole image (first frame) at full size, capped at the largest bitmap edge; for a document, `page`.
/// Straight RGBA as `Image` holds pixels: premultiplied BGRA.
pub fn premultiplied_bgra(mut px: Vec<u8>) -> Vec<u8> {
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        let (r, g, b) = (pm(p[0]), pm(p[1]), pm(p[2]));
        p[0] = b;
        p[1] = g;
        p[2] = r;
    }
    px
}

/// The full-size picture copy image, wallpaper and print work from: read in a decode host (a crash there sets the
/// file aside instead of taking Looker down), else here.
pub fn full_image(path: &Path, page: usize) -> Option<Image> {
    if let Some(r) = crate::decodehost::full_image(path, page) {
        return r;
    }
    let f = wic()?;
    let kind = format::sniff_file(path);
    if matches!(kind, Format::Pdf | Format::Docx | Format::Slides) {
        let rendered = if kind == Format::Pdf { imaging::pdf::render_page_of(&f, path, page) } else { imaging::render_office_page_of(&f, path, page) };
        let (width, height, pixels) = rendered
            .map_err(|e| crate::trace::mark(format!("page render failed: {e}")))
            .ok()?;
        return Some(Image { width, height, pixels });
    }
    let d = imaging::decode(&f, path, imaging::MAX_EDGE, imaging::MAX_EDGE, true)
        .map_err(|e| crate::trace::mark(format!("full decode failed: {e}")))
        .ok()?;
    let pixels = d.frames.into_iter().next()?.pixels;
    Some(Image { width: d.width, height: d.height, pixels })
}

/// The full-size picture an edit is saved from: in the file's own colour space with its ICC profile when it has
/// an RGB one, else sRGB (no profile). A colour space named only by EXIF (Adobe RGB) is converted to sRGB.
pub fn full_image_own_space(path: &Path) -> Option<(Image, Option<Vec<u8>>)> {
    if let Some(r) = crate::decodehost::full_image_own_space(path) {
        return r;
    }
    let f = wic()?;
    if matches!(format::sniff_file(path), Format::Pdf | Format::Docx | Format::Slides) {
        return full_image(path, 0).map(|i| (i, None));
    }
    let d = imaging::decode_own_space(&f, path).map_err(|e| crate::trace::mark(format!("full decode failed: {e}"))).ok()?;
    let (width, height) = (d.width, d.height);
    match d.colour {
        imaging::Colour::Srgb => Some((Image { width, height, pixels: d.frames.into_iter().next()?.pixels }, None)),
        imaging::Colour::Icc(p) => Some((Image { width, height, pixels: d.frames.into_iter().next()?.pixels }, Some(p.to_vec()))),
        _ => full_image(path, 0).map(|i| (i, None)),
    }
}

// --- Wallpaper --------------------------------------------------------------------------------------

/// Sets the desktop wallpaper. JPEG, PNG and BMP are used as they are; anything else is rendered to a PNG in
/// Looker's data folder first, so every format Looker opens works.
pub fn set_wallpaper(path: &Path, page: usize) -> bool {
    let image_path = match format::sniff_file(path) {
        Format::Jpeg | Format::Png | Format::Bmp => path.to_path_buf(),
        _ => {
            let Some(dest) = crate::settings::data_dir().map(|d| d.join("wallpaper.png")) else { return false };
            let (Some(img), Some(f)) = (full_image(path, page), wic()) else { return false };
            if let Some(dir) = dest.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = imaging::wic::save_png(&f, &dest, img.width, img.height, &img.pixels) {
                crate::trace::mark(format!("wallpaper png failed: {}", err(e)));
                return false;
            }
            dest
        }
    };
    let Ok(absolute) = std::path::absolute(&image_path) else { return false };
    let mut w: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    w.push(0);
    unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(w.as_mut_ptr() as _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE).is_ok() }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // 3 x 2 image, one byte per pixel tagged in channel 0: 1 2 3 / 4 5 6
    fn sample() -> Vec<u8> {
        (1..=6u8).flat_map(|v| [v, 0, 0, 0]).collect()
    }

    fn tags(px: &[u8]) -> Vec<u8> {
        px.chunks_exact(4).map(|c| c[0]).collect()
    }

    #[test]
    fn rotates_quarter_turns() {
        let (cw, w, h) = rotate_bgra(&sample(), 3, 2, 90);
        assert_eq!((w, h), (2, 3));
        assert_eq!(tags(&cw), [4, 1, 5, 2, 6, 3]);
        let (ccw, _, _) = rotate_bgra(&sample(), 3, 2, 270);
        assert_eq!(tags(&ccw), [3, 6, 2, 5, 1, 4]);
        let (half, w, h) = rotate_bgra(&sample(), 3, 2, 180);
        assert_eq!((w, h), (3, 2));
        assert_eq!(tags(&half), [6, 5, 4, 3, 2, 1]);
    }

    /// The wallpaper/clipboard render of `LOOKER_DECODE`, written as a PNG next to the system temp folder
    /// (doesn't touch the desktop or the clipboard). `cargo test --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn renders_a_png_for_the_wallpaper() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let src = PathBuf::from(std::env::var("LOOKER_DECODE").expect("set LOOKER_DECODE"));
        let img = full_image(&src, 0).expect("decodes");
        let out = std::env::temp_dir().join("looker-wallpaper-test.png");
        imaging::wic::save_png(&wic().unwrap(), &out, img.width, img.height, &img.pixels).unwrap();
        println!("{}x{} -> {}", img.width, img.height, out.display());
    }

    #[test]
    fn rename_keeps_the_extension_unless_given_one() {
        let p = Path::new(r"C:\pics\holiday.jpg");
        assert_eq!(rename_target(p, " beach ").unwrap(), Path::new(r"C:\pics\beach.jpg"));
        assert_eq!(rename_target(p, "beach.").unwrap(), Path::new(r"C:\pics\beach.jpg"));
        assert_eq!(rename_target(p, "beach.png").unwrap(), Path::new(r"C:\pics\beach.png"));
        assert!(rename_target(p, "  ").is_err());
        assert!(rename_target(p, "a/b").is_err());
    }

    #[test]
    fn only_encodable_formats_rotate() {
        assert!(encoder_for(Path::new("a.JPG")).is_some());
        assert!(encoder_for(Path::new("a.tiff")).is_some());
        assert!(encoder_for(Path::new("a.heic")).is_none());
        assert!(rotate(Path::new("a.heic"), 90).is_err());
    }

    /// Several deleted at once, one of them open in another app and one gone already: the rest go, each with its file
    /// in the bin.
    #[test]
    fn deletes_many_at_once() {
        use std::os::windows::fs::OpenOptionsExt;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-recycle-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("folder").join("deep")).unwrap();
        let mut all: Vec<PathBuf> = (0..12).map(|i| root.join(format!("{i}.txt"))).collect();
        for p in &all {
            std::fs::write(p, b"x").unwrap();
        }
        all.push(root.join("folder"));
        all.push(root.join("never.txt"));
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&all[4]).unwrap();
        let r = recycle_all(all.clone(), 0);
        drop(held);
        assert_eq!(r.iter().map(|x| x.0.clone()).collect::<Vec<_>>(), all);
        for (i, (p, ok, bin)) in r.iter().enumerate() {
            let goes = i != 4 && i != 13;
            assert_eq!((*ok, bin.is_some()), (goes, goes), "{}", p.display());
            assert_eq!(p.exists(), i == 4);
        }
        let back = r.into_iter().filter_map(|(p, _, bin)| Some((p, bin?))).collect();
        assert!(matches!(undelete(back, 0), Done::Undeleted { back, why: None, .. } if back.len() == 12));
        assert!(root.join("folder").join("deep").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How long 200 files take to delete at once (23 ms each one by one); put back after.
    #[test]
    #[ignore]
    fn times_deleting() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-recycle-time-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let all: Vec<PathBuf> = (0..200).map(|i| root.join(format!("{i}.txt"))).collect();
        for p in &all {
            std::fs::write(p, b"x").unwrap();
        }
        let t = std::time::Instant::now();
        let r = recycle_all(all, 0);
        println!("200 files in {:.2} s", t.elapsed().as_secs_f64());
        assert!(r.iter().all(|x| x.1));
        undelete(r.into_iter().filter_map(|(p, _, bin)| Some((p, bin?))).collect(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_engine_errors_have_words() {
        let says = |code: u32| err(windows::core::Error::from(HRESULT(code as i32)));
        assert_eq!(says(0x8027_0027), "it's open in another app");
        assert_eq!(says(0x8027_0023), "it isn't there any more");
        assert_eq!(says(0x8027_00FF), "Windows gave error 0x802700FF");
        assert!(says(0x8007_0005).contains("denied") || !says(0x8007_0005).is_empty());
    }

    /// Windows' copy engine with no UI (a clash replaces, folders merge): the pairs undo needs.
    #[test]
    fn transfers_through_the_copy_engine() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-transfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, dest, dest2) = (root.join("src"), root.join("dest"), root.join("dest2"));
        for d in [src.join("F").join("G"), dest.join("F").join("G"), dest2.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [src.join("a.txt"), src.join("F").join("x.txt"), src.join("F").join("G").join("y.txt"), dest.join("F").join("old.txt")] {
            std::fs::write(f, b"x").unwrap();
        }
        let sorted = |t: &Transfer| {
            let mut p: Vec<(PathBuf, PathBuf)> = t.pairs.clone();
            p.sort();
            p
        };

        // A copy merging F into dest's F: the new files are the pairs, never F itself (undo would recycle old.txt).
        let t = transfer(&[src.join("a.txt"), src.join("F")], &dest, true, Origin::User, None);
        assert!(t.failed.is_empty(), "{:?}", t.failed);
        let mut want = vec![
            (src.join("a.txt"), dest.join("a.txt")),
            (src.join("F").join("x.txt"), dest.join("F").join("x.txt")),
            (src.join("F").join("G").join("y.txt"), dest.join("F").join("G").join("y.txt")),
        ];
        want.sort();
        assert_eq!(sorted(&t), want);
        assert!(dest.join("F").join("old.txt").exists());

        // Copies into their own folder: "name - Copy", one pair each.
        let t = transfer(&[src.join("F"), src.join("a.txt")], &src, true, Origin::User, None);
        assert_eq!(sorted(&t), vec![(src.join("F"), src.join("F - Copy")), (src.join("a.txt"), src.join("a - Copy.txt"))]);
        assert_eq!(copy_name(&src, "a.txt"), "a - Copy (2).txt");
        std::fs::remove_file(src.join("a - Copy.txt")).unwrap();

        // A move into an empty folder and back: one pair per item, the folders whole.
        let t = transfer(&[src.join("a.txt"), src.join("F")], &dest2, false, Origin::User, None);
        assert_eq!(sorted(&t), vec![(src.join("F"), dest2.join("F")), (src.join("a.txt"), dest2.join("a.txt"))]);
        assert!(!src.join("F").exists() && dest2.join("F").join("G").join("y.txt").exists());
        let back = transfer_back(&t.pairs, &[], Origin::Undo, None);
        assert!(back.failed.is_empty() && back.pairs.len() == 2 && back.made.is_empty(), "{:?} {:?}", back.pairs, back.failed);
        assert!(src.join("F").join("G").join("y.txt").exists() && src.join("a.txt").exists());

        // A move merging F into dest's F, undone: F made again in src, old.txt stays put.
        let t = transfer(&[src.join("F")], &dest, false, Origin::User, None);
        assert!(t.failed.is_empty(), "{:?}", t.failed);
        assert!(t.pairs.iter().all(|(_, to)| !crate::explorer::same_path(to, &dest.join("F"))), "{:?}", t.pairs);
        let back = transfer_back(&t.pairs, &[], Origin::Undo, None);
        assert!(back.failed.is_empty(), "{:?}", back.failed);
        assert!(src.join("F").join("x.txt").exists() && dest.join("F").join("old.txt").exists());
        // Redone: the emptied F goes again, as it did the first time; undone again, it's back.
        let again = transfer_back(&back.pairs, &back.made, Origin::Redo, None);
        assert!(again.failed.is_empty() && !src.join("F").exists() && dest.join("F").join("x.txt").exists(), "{:?}", again.failed);
        let back = transfer_back(&again.pairs, &again.made, Origin::Undo, None);
        assert!(back.failed.is_empty() && src.join("F").join("x.txt").exists() && src.join("F").join("G").join("y.txt").exists());
        assert!(dest.join("F").join("old.txt").exists());

        // Across drives (set LOOKER_OTHER_DRIVE to a folder on another drive): still one pair per item.
        if let Some(other) = std::env::var_os("LOOKER_OTHER_DRIVE").map(PathBuf::from) {
            let far = other.join(format!("looker-transfer-{}", std::process::id()));
            std::fs::create_dir_all(&far).unwrap();
            let t = transfer(&[src.join("F")], &far, false, Origin::User, None);
            assert_eq!(sorted(&t), vec![(src.join("F"), far.join("F"))]);
            assert!(!src.join("F").exists() && far.join("F").join("G").join("y.txt").exists());
            let back = transfer_back(&t.pairs, &[], Origin::Undo, None);
            assert_eq!(back.pairs.len(), 1, "{:?} {:?}", back.pairs, back.failed);
            assert!(src.join("F").join("G").join("y.txt").exists());
            let _ = std::fs::remove_dir_all(&far);
        }

        // Something gone since: a failure, not a panic.
        let t = transfer(&[src.join("missing.txt")], &dest, true, Origin::User, None);
        assert!(t.pairs.is_empty() && t.failed.len() == 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Deletes scratch files of its own and undoes it: they come back whole, and one whose name is taken by then stays in
    /// the bin (then is deleted there). Run: `cargo test --profile fast -- --ignored undoes_a_delete`.
    #[test]
    #[ignore]
    fn undoes_a_delete() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-undelete-{}", std::process::id()));
        std::fs::create_dir_all(root.join("looker-test-F").join("in")).unwrap();
        let (a, f, c) = (root.join("looker-test-a.txt"), root.join("looker-test-F"), root.join("looker-test-c.txt"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(f.join("in").join("x.txt"), b"x").unwrap();
        std::fs::write(&c, b"old").unwrap();
        let pairs: Vec<_> = [&a, &f, &c].into_iter().map(|p| { let (ok, bin) = recycle_to(p, 0); assert!(ok && !p.exists()); (p.clone(), bin.expect("its file in the bin")) }).collect();
        assert!(pairs.iter().all(|(_, b)| b.exists()), "{pairs:?}");
        std::fs::write(&c, b"new").unwrap();
        let Done::Undeleted { back, left, why } = undelete(pairs.clone(), 0) else { panic!() };
        assert_eq!(back.len(), 2, "{why:?}");
        assert!(left.is_empty() && why.is_some());
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        assert_eq!(std::fs::read(f.join("in").join("x.txt")).unwrap(), b"x");
        assert_eq!(std::fs::read(&c).unwrap(), b"new");
        crate::shellplace::delete_forever(std::slice::from_ref(&pairs[2].1), 0).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Paths past 260 characters (the manifest's longPathAware): listed, decoded through WIC, renamed, copied
    /// through the copy engine.
    #[test]
    fn long_paths_work() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut deep = root.clone();
        while deep.as_os_str().len() < 300 {
            deep.push("a folder name that goes on for a while");
        }
        std::fs::create_dir_all(&deep).unwrap();
        let png = deep.join("photo.png");
        image::RgbaImage::from_pixel(4, 3, image::Rgba([200, 30, 30, 255])).save(&png).unwrap();
        assert!(png.as_os_str().len() > 300);

        let (_, files) = crate::explorer::entries(&deep);
        assert_eq!(files, vec![png.clone()]);
        let f = wic().unwrap();
        let d = crate::imaging::decode(&f, &png, 64, 64, true);
        assert!(d.is_ok(), "{:?}", d.err());

        let renamed = rename(&png, "renamed").unwrap();
        assert!(renamed.exists());
        let into = deep.join("into");
        std::fs::create_dir(&into).unwrap();
        let t = transfer(std::slice::from_ref(&renamed), &into, true, Origin::User, None);
        assert!(t.failed.is_empty(), "{:?}", t.failed);
        assert_eq!(t.pairs, vec![(renamed.clone(), into.join("renamed.png"))]);
        assert!(into.join("renamed.png").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn makes_shortcuts_as_explorer_names_them() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Album")).unwrap();
        std::fs::write(root.join("a.jpg"), b"x").unwrap();
        let (made, failed) = make_shortcuts(&[root.join("a.jpg"), root.join("Album")], &root);
        assert!(failed.is_empty(), "{failed:?}");
        let made: Vec<PathBuf> = made.into_iter().map(|(_, l)| l).collect();
        assert_eq!(made, vec![root.join("a.jpg - Shortcut.lnk"), root.join("Album - Shortcut.lnk")]);
        assert!(made.iter().all(|p| p.metadata().is_ok_and(|m| m.len() > 0)));
        let (again, _) = make_shortcuts(&[root.join("a.jpg")], &root);
        assert_eq!(again, vec![(root.join("a.jpg"), root.join("a.jpg - Shortcut (2).lnk"))]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The copy engine's new folder (numbered on a clash) and rename, as a phone's folder gets them: run here on a
    /// scratch folder, which the shell takes by the same kind of name.
    #[test]
    fn makes_and_renames_through_the_copy_engine() {
        let root = std::env::temp_dir().join(format!("looker-shellnew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let a = new_folder_shell(&root).unwrap();
        assert_eq!(a, root.join("New folder"));
        let b = new_folder_shell(&root).unwrap();
        assert_eq!(b, root.join("New folder (2)"));
        rename_shell(&b, "Holiday").unwrap();
        assert!(root.join("Holiday").is_dir() && !b.exists());
        assert!(rename_shell(&a, "  ").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn scratch(name: &str) -> PathBuf {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let root = std::env::temp_dir().join(format!("looker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A name taken since (undoing a batch rename after a new file got the old name) stays the other file's.
    #[test]
    fn rename_many_never_replaces_a_file() {
        let root = scratch("many");
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"renamed").unwrap();
        let (done, failed) = rename_many(&[(b.clone(), a.clone())]);
        assert_eq!(std::fs::read(&a).unwrap(), b"new");
        assert_eq!(std::fs::read(&b).unwrap(), b"renamed");
        assert!(done.is_empty() && failed.len() == 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Names shifting along (a to b, b to c) with c another file's: all three files are still there.
    #[test]
    fn rename_many_shifting_never_replaces_a_file() {
        let root = scratch("shift");
        let (a, b, c) = (root.join("a.txt"), root.join("b.txt"), root.join("c.txt"));
        for (p, t) in [(&a, "one"), (&b, "two"), (&c, "other")] {
            std::fs::write(p, t).unwrap();
        }
        let (_, failed) = rename_many(&[(a, b.clone()), (b, c.clone())]);
        assert_eq!(std::fs::read(&c).unwrap(), b"other");
        assert!(!failed.is_empty());
        let mut all: Vec<String> = std::fs::read_dir(&root).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
        all.sort();
        assert_eq!(all, ["one", "other", "two"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_takes_an_added_extension_off() {
        let root = scratch("ext");
        let a = root.join("LICENSE");
        std::fs::write(&a, b"x").unwrap();
        let to = rename_item(&a, "LICENSE.txt").unwrap();
        let back = rename_exact(&to, &a).unwrap();
        assert_eq!(back, a);
        assert!(a.exists() && !to.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn redoing_a_merged_copy_keeps_its_folders() {
        let root = scratch("redo");
        let (src, dest) = (root.join("src"), root.join("dest"));
        std::fs::create_dir_all(src.join("F")).unwrap();
        std::fs::create_dir_all(dest.join("F")).unwrap();
        std::fs::write(src.join("a.txt"), b"x").unwrap();
        std::fs::write(src.join("F").join("x.txt"), b"x").unwrap();
        let t = transfer(&[src.join("a.txt"), src.join("F")], &dest, true, Origin::User, None);
        for (_, c) in &t.pairs {
            std::fs::remove_file(c).unwrap();
        }
        let again = copy_again(&t.pairs, None);
        assert_eq!(again.pairs.len(), 2, "{:?}", again.failed);
        assert!(dest.join("a.txt").exists() && dest.join("F").join("x.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A 64 x 32 JPEG, a colour in each corner, with a camera, a date, a place and EXIF orientation `o`.
    pub(crate) fn tagged_jpeg(path: &Path, o: u16) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (w, h) = (64u32, 32u32);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(match (x < w / 2, y < h / 2) {
                    (true, true) => &[0, 0, 220, 255],
                    (false, true) => &[0, 220, 0, 255],
                    (true, false) => &[220, 0, 0, 255],
                    (false, false) => &[230, 230, 230, 255],
                });
            }
        }
        std::fs::File::create(path).unwrap();
        {
            let dst = open_stream(path, FileAccessMode::ReadWrite).unwrap();
            let e = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId().unwrap(), &dst).unwrap().join().unwrap();
            e.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore, w, h, 96.0, 96.0, &px).unwrap();
            e.FlushAsync().unwrap().join().unwrap();
        }
        // The EXIF block: IFD0 at 8 (4 entries), EXIF at 62 (1), GPS at 80 (6), then the values.
        let mut t: Vec<u8> = b"II*\0\x08\0\0\0".to_vec();
        let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, n: u32, v: [u8; 4]| {
            t.extend(tag.to_le_bytes());
            t.extend(kind.to_le_bytes());
            t.extend(n.to_le_bytes());
            t.extend(v);
        };
        let at = |v: u32| v.to_le_bytes();
        t.extend(4u16.to_le_bytes());
        entry(&mut t, 0x010F, 2, 6, at(158));
        entry(&mut t, 0x0112, 3, 1, at(o as u32));
        entry(&mut t, 0x8769, 4, 1, at(62));
        entry(&mut t, 0x8825, 4, 1, at(80));
        t.extend([0; 4]);
        t.extend(1u16.to_le_bytes());
        entry(&mut t, 0x9003, 2, 20, at(164));
        t.extend([0; 4]);
        t.extend(6u16.to_le_bytes());
        entry(&mut t, 1, 2, 2, *b"N\0\0\0");
        entry(&mut t, 2, 5, 3, at(184));
        entry(&mut t, 3, 2, 2, *b"W\0\0\0");
        entry(&mut t, 4, 5, 3, at(208));
        entry(&mut t, 5, 1, 1, at(0));
        entry(&mut t, 6, 5, 1, at(232));
        t.extend([0; 4]);
        assert_eq!(t.len(), 158);
        t.extend(b"Apple\0");
        t.extend(b"2024:05:06 07:08:09\0");
        for (n, d) in [(51u32, 1u32), (30, 1), (252, 100), (0, 1), (7, 1), (2856, 100), (355, 10)] {
            t.extend(n.to_le_bytes());
            t.extend(d.to_le_bytes());
        }
        let mut file = std::fs::read(path).unwrap();
        let mut seg = vec![0xFF, 0xE1];
        seg.extend(((t.len() + 8) as u16).to_be_bytes());
        seg.extend(b"Exif\0\0");
        seg.extend(t);
        file.splice(2..2, seg);
        std::fs::write(path, file).unwrap();
    }

    /// Turning a photo with an EXIF orientation: every orientation turns the right way, and the camera, date and place
    /// stay.
    #[test]
    fn turning_a_photo_keeps_its_details() {
        // (Not `scratch`: its apartment never finishes WinRT's calls.)
        let dir = std::env::temp_dir().join(format!("looker-turn-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("p.jpg");
        for o in 1..=8 {
            for degrees in [90, 180, 270] {
                tagged_jpeg(&photo, o);
                let f = wic().unwrap();
                assert_eq!(imaging::wic::orientation(&f, &photo), o);
                let shown = |f: &IWICImagingFactory| imaging::wic::decode(f, imaging::wic::Source::File(&photo), 0, 0).unwrap();
                let was = shown(&f);
                let (want, w, h) = rotate_bgra(&was.frames[0].pixels, was.width, was.height, degrees);
                let words = crate::metadata::read(&photo).unwrap();
                rotate(&photo, degrees).unwrap();
                let now = shown(&f);
                assert_eq!((now.width, now.height), (w, h), "{o} {degrees}");
                let far = want.iter().zip(&now.frames[0].pixels).filter(|(a, b)| a.abs_diff(**b) > 60).count();
                assert!(far * 20 < want.len(), "orientation {o} turned {degrees}: {far} values differ");
                let n = crate::metadata::read(&photo).expect("its EXIF is gone");
                assert_eq!((n.latitude, n.longitude, n.altitude, n.taken, n.make), (words.latitude, words.longitude, words.altitude, words.taken, words.make), "orientation {o}");
            }
        }
    }

    /// Each EXIF orientation as the standard defines it: which stored corner (0 top left, 1 top right, 2 bottom left,
    /// 3 bottom right) shows top left, top right, bottom left and bottom right.
    #[test]
    fn every_orientation_shows_the_right_way_up() {
        let dir = std::env::temp_dir().join(format!("looker-orient-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("p.jpg");
        let want = [[0, 1, 2, 3], [1, 0, 3, 2], [3, 2, 1, 0], [2, 3, 0, 1], [0, 2, 1, 3], [2, 0, 3, 1], [3, 1, 2, 0], [1, 3, 0, 2]];
        let mut wrong = Vec::new();
        for (i, want) in want.iter().enumerate() {
            tagged_jpeg(&photo, i as u16 + 1);
            let d = imaging::wic::decode(&wic().unwrap(), imaging::wic::Source::File(&photo), 0, 0).unwrap();
            let (w, h) = (d.width as usize, d.height as usize);
            let corner = |x: usize, y: usize| {
                let p = &d.frames[0].pixels[(y * w + x) * 4..];
                match (p[0] > 128, p[1] > 128, p[2] > 128) {
                    (true, true, true) => 3,
                    (false, false, true) => 0,
                    (false, true, false) => 1,
                    _ => 2,
                }
            };
            let got = [corner(4, 4), corner(w - 5, 4), corner(4, h - 5), corner(w - 5, h - 5)];
            if got != *want {
                wrong.push((i + 1, got));
            }
        }
        assert!(wrong.is_empty(), "wrong: {wrong:?}");
    }
}
