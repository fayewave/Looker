//! Places that aren't folders on a disk, read through the shell as Explorer reads them: the Recycle Bin, and phones
//! and cameras (MTP devices, under This PC). A Recycle Bin row is its real file (`C:\$Recycle.Bin\…\$R….jpg`, so
//! previews and thumbnails work as anywhere) with its original name and folder; a device's rows have no file, only
//! the shell's name for the item (`::{20D04FE0…}\\?\usb#…\SID-{…}\…`, a desktop-absolute parsing name), which the
//! copy engine, thumbnails and Windows' menus take as they take a path. Each call here sets COM up on its thread.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, FILEOPERATION_FLAGS, FOF_NO_UI, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOLDERID_ComputerFolder,
    FOLDERID_RecycleBinFolder, FileOperation, IContextMenu, IEnumShellItems, IFileOperation, IShellItem, IShellItem2, IShellItemArray,
    KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHEmptyRecycleBinW, SHGetIDListFromObject, SHGetKnownFolderItem, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::core::{GUID, HSTRING, Interface, PCSTR};

use crate::explorer::{Kind, Row, ShellRow};

/// The Recycle Bin's "Original location" (System.Recycle.DeletedFrom) and "Date deleted" (System.Recycle.DateDeleted).
const PKEY_DELETED_FROM: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871), pid: 2 };
const PKEY_DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871), pid: 3 };
/// System.Size.
const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
/// System.DateModified.
const PKEY_DATE_MODIFIED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 14 };

/// The Recycle Bin's own name in the shell (its icon, full or empty, is looked up by it).
pub const RECYCLE_BIN_PARSING: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

fn name_of(item: &IShellItem, how: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(how).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn filetime(i: &IShellItem2, key: &PROPERTYKEY) -> u64 {
    unsafe { i.GetFileTime(key).map_or(0, |t| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) }
}

fn children(folder: &IShellItem) -> windows::core::Result<Vec<IShellItem>> {
    let mut out = Vec::new();
    unsafe {
        let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut got = [None];
            let mut n = 0u32;
            if en.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            match got[0].take() {
                Some(i) => out.push(i),
                None => break,
            }
        }
    }
    Ok(out)
}

fn is_folder(item: &IShellItem) -> bool {
    unsafe { item.GetAttributes(SFGAO_FOLDER).is_ok_and(|a| a.0 & SFGAO_FOLDER.0 != 0) }
}

/// A folder, not an archive the shell can look into.
fn is_real_folder(item: &IShellItem) -> bool {
    is_folder(item) && !unsafe { item.GetAttributes(SFGAO_STREAM) }.is_ok_and(|a| a.0 & SFGAO_STREAM.0 != 0)
}

fn kind_for(name: &str, folder: bool) -> Kind {
    if folder {
        Kind::Folder
    } else if crate::format::is_supported(Path::new(name)) {
        Kind::Image
    } else {
        Kind::Other
    }
}

/// The shell's message for a failure, for the list's empty space.
fn why(e: &windows::core::Error) -> String {
    let m = e.message().to_string();
    let m = m.trim().trim_end_matches('.').to_string();
    if m.is_empty() { "This place can't be read".into() } else { m }
}

// --- The Recycle Bin ----------------------------------------------------------------------------------------

fn recycle_bin_item() -> windows::core::Result<IShellItem> {
    unsafe { SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) }
}

/// The Recycle Bin's items, every drive's: each as its file in the bin, under its original name, with the folder it
/// came from, the date it was deleted (as the row's date) and its size.
pub fn recycle_bin(error: &mut Option<String>) -> Vec<Row> {
    com();
    let items = match recycle_bin_item().and_then(|rb| children(&rb)) {
        Ok(i) => i,
        Err(e) => {
            *error = Some(why(&e));
            return Vec::new();
        }
    };
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let Some(file) = name_of(&item, SIGDN_FILESYSPATH).map(PathBuf::from) else { continue };
        let Ok(i2) = item.cast::<IShellItem2>() else { continue };
        let folder = is_real_folder(&item);
        // The display name hides extensions when Explorer does: the file in the bin keeps the real one.
        // (Its display name is the whole original path: the name is its last part.)
        let shown = name_of(&item, SIGDN_NORMALDISPLAY).unwrap_or_default();
        let mut name = Path::new(&shown).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| crate::explorer::folder_name(&file));
        if !folder {
            if let Some(ext) = file.extension().map(|e| e.to_string_lossy().into_owned()) {
                if !name.to_lowercase().ends_with(&format!(".{}", ext.to_lowercase())) {
                    name = format!("{name}.{ext}");
                }
            }
        }
        let from = unsafe { i2.GetString(&PKEY_DELETED_FROM).ok().and_then(|p| {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }) };
        let size = unsafe { i2.GetUInt64(&PKEY_SIZE).unwrap_or(0) };
        let parsing = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING).unwrap_or_default();
        // (Always known for a recycled item: it tells one from a phone's.)
        let from = from.map(PathBuf::from).or_else(|| file.parent().map(Path::to_path_buf));
        rows.push(Row::shell(
            file,
            name.clone(),
            kind_for(&name, folder),
            filetime(&i2, &PKEY_DATE_DELETED),
            filetime(&i2, &PKEY_DATE_MODIFIED),
            if folder { 0 } else { size },
            ShellRow { parsing, from },
        ));
    }
    rows
}

/// The Recycle Bin's own items for these rows (their files in the bin), in one shell item array.
fn recycled(files: &[PathBuf]) -> windows::core::Result<IShellItemArray> {
    let rb = recycle_bin_item()?;
    let mut ids = Vec::new();
    for item in children(&rb)? {
        let Some(f) = name_of(&item, SIGDN_FILESYSPATH) else { continue };
        if files.iter().any(|p| crate::explorer::same_path(p, Path::new(&f))) {
            ids.push(unsafe { SHGetIDListFromObject(&item)? });
        }
    }
    if ids.is_empty() {
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
    }
    let consts: Vec<*const _> = ids.iter().map(|&p| p as *const _).collect();
    let arr = unsafe { SHCreateShellItemArrayFromIDLists(&consts) };
    for p in ids {
        unsafe { CoTaskMemFree(Some(p as *const _)) };
    }
    arr
}

/// Puts recycled items back where they came from, as Explorer's Restore does (Windows asks on a name clash). On an
/// STA thread: the shell may show UI, owned by `owner`.
pub fn restore(files: &[PathBuf], owner: isize) -> Result<(), String> {
    com();
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let arr = recycled(files)?;
            let cm: IContextMenu = arr.BindToHandler(None, &BHID_SFUIObject)?;
            let menu = windows::Win32::UI::WindowsAndMessaging::CreatePopupMenu()?;
            let _ = cm.QueryContextMenu(menu, 0, 1, 0x7FFF, windows::Win32::UI::Shell::CMF_NORMAL);
            let info = windows::Win32::UI::Shell::CMINVOKECOMMANDINFO {
                cbSize: size_of::<windows::Win32::UI::Shell::CMINVOKECOMMANDINFO>() as u32,
                hwnd: HWND(owner as _),
                lpVerb: PCSTR(c"undelete".as_ptr() as *const u8),
                nShow: 1,
                ..Default::default()
            };
            let r = cm.InvokeCommand(&info);
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(menu);
            r
        }
    })();
    r.map_err(|e| why(&e))
}

/// Deletes recycled items for good (asked first by Looker).
pub fn delete_forever(files: &[PathBuf], owner: isize) -> Result<(), String> {
    com();
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let arr = recycled(files)?;
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FILEOPERATION_FLAGS(FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0))?;
            let _ = op.SetOwnerWindow(HWND(owner as _));
            op.DeleteItems(&arr)?;
            op.PerformOperations()
        }
    })();
    r.map_err(|e| why(&e))
}

/// Empties the Recycle Bin (asked first by Looker).
pub fn empty(owner: isize) -> Result<(), String> {
    com();
    unsafe { SHEmptyRecycleBinW(Some(HWND(owner as _)), None, SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI) }.map_err(|e| why(&e))
}

// --- Places by the shell's name ------------------------------------------------------------------------------

/// What a `shell:` name leads to (`address.rs`).
pub enum Named {
    Computer,
    RecycleBin,
    Path(PathBuf),
    /// A folder of the shell's own with no files on a disk.
    Other,
}

pub fn named(parsing: &str) -> Option<Named> {
    com();
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing), None) }.ok()?;
    let name = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING).unwrap_or_default();
    if name.eq_ignore_ascii_case(RECYCLE_BIN_PARSING) {
        return Some(Named::RecycleBin);
    }
    if name.eq_ignore_ascii_case("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}") {
        return Some(Named::Computer);
    }
    // A library's path is the file describing it, not a folder.
    Some(match name_of(&item, SIGDN_FILESYSPATH).map(PathBuf::from) {
        Some(p) if p.is_dir() || !is_folder(&item) => Named::Path(p),
        _ => Named::Other,
    })
}

// --- File Explorer's Quick access ----------------------------------------------------------------------------

/// System.Home.IsPinned: true for the folders pinned to Quick access, false for the ones it lists as frequent.
const PKEY_HOME_IS_PINNED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x30c8eef4_a832_41e2_ab32_e3c3ca28fd29), pid: 4 };
/// Explorer's Frequent Places folder: Quick access's folders, pinned ones first in the order they're pinned in.
const FREQUENT_PLACES: &str = "shell:::{3936E9E4-D92C-4EEE-A85A-BC16D5EA0819}";

/// The folders pinned to File Explorer's Quick access, in its order, as bookmarks would hold them: a folder's path
/// (shares' `\\server\…` too), the Recycle Bin as `explorer::BIN_TARGET`. Shell-only places (This PC, libraries)
/// are left out. Empty if Windows has no such list. Reads only names and one property: nothing is downloaded.
pub fn quick_access_pins() -> Vec<PathBuf> {
    com();
    let Ok(qa) = (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(FREQUENT_PLACES), None) }) else { return Vec::new() };
    let mut out = Vec::new();
    for item in children(&qa).unwrap_or_default() {
        let pinned = item.cast::<IShellItem2>().is_ok_and(|i2| unsafe { i2.GetBool(&PKEY_HOME_IS_PINNED) }.is_ok_and(|b| b.as_bool()));
        if !pinned || !is_folder(&item) {
            continue;
        }
        let Some(parsing) = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING) else { continue };
        if parsing.eq_ignore_ascii_case(RECYCLE_BIN_PARSING) {
            out.push(PathBuf::from(crate::explorer::BIN_TARGET));
        } else if !parsing.starts_with("::") {
            out.push(PathBuf::from(parsing));
        }
    }
    out
}

// --- Phones and cameras --------------------------------------------------------------------------------------

/// This PC's devices that aren't drives: phones, cameras, media players (MTP), each a row at the shell's name for it.
pub fn devices() -> Vec<Row> {
    com();
    let Ok(pc) = (unsafe { SHGetKnownFolderItem::<IShellItem>(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None) }) else { return Vec::new() };
    let mut rows = Vec::new();
    for item in children(&pc).unwrap_or_default() {
        let fs = unsafe { item.GetAttributes(SFGAO_FILESYSTEM).is_ok_and(|a| a.0 & SFGAO_FILESYSTEM.0 != 0) };
        if fs || !is_folder(&item) {
            continue;
        }
        let Some(parsing) = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING) else { continue };
        // Portable devices parse as `::{20D04FE0…}\\?\usb#…` (or swd#wpdbusenum…); This PC's own folders and
        // network locations don't.
        let lower = parsing.to_lowercase();
        if !(lower.contains("\\\\?\\usb#") || lower.contains("\\\\?\\swd#") || lower.contains("wpdbusenum")) {
            continue;
        }
        let name = name_of(&item, SIGDN_NORMALDISPLAY).unwrap_or_else(|| "Device".into());
        rows.push(Row::shell(PathBuf::from(&parsing), name, Kind::Drive, 0, 0, 0, ShellRow { parsing, from: None }));
    }
    rows
}

/// A device folder's items (by its shell name).
pub fn list(parsing: &str, error: &mut Option<String>) -> Vec<Row> {
    com();
    let folder: windows::core::Result<IShellItem> = unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing), None) };
    let items = match folder.and_then(|f| children(&f)) {
        Ok(i) => i,
        Err(e) => {
            *error = Some(if e.code().0 as u32 == 0x8007_0002 || e.code().0 as u32 == 0x8007_0003 {
                "This device isn't connected (or is locked: unlock it and allow access)".into()
            } else {
                why(&e)
            });
            return Vec::new();
        }
    };
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let Some(p) = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING) else { continue };
        let name = name_of(&item, SIGDN_NORMALDISPLAY).unwrap_or_default();
        let folder = is_real_folder(&item);
        let (stamp, size) = match item.cast::<IShellItem2>() {
            Ok(i2) => (filetime(&i2, &PKEY_DATE_MODIFIED), if folder { 0 } else { unsafe { i2.GetUInt64(&PKEY_SIZE).unwrap_or(0) } }),
            Err(_) => (0, 0),
        };
        rows.push(Row::shell(PathBuf::from(&p), name.clone(), kind_for(&name, folder), stamp, stamp, size, ShellRow { parsing: p, from: None }));
    }
    rows
}

/// Held while a device's file is copied to a path: a click on the photo being copied ahead waits for that copy.
struct OneAtATime(PathBuf);

static COPYING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
static COPIED: std::sync::Condvar = std::sync::Condvar::new();

impl OneAtATime {
    fn on(to: &Path) -> OneAtATime {
        let mut busy = COPYING.lock().unwrap();
        while busy.iter().any(|p| p == to) {
            busy = COPIED.wait(busy).unwrap();
        }
        busy.push(to.to_path_buf());
        OneAtATime(to.to_path_buf())
    }
}

impl Drop for OneAtATime {
    fn drop(&mut self) {
        COPYING.lock().unwrap().retain(|p| *p != self.0);
        COPIED.notify_all();
    }
}

/// A device's file copied into `dir` (a temporary folder) through the copy engine, so it can be opened. Its path. A copy
/// made before is used again while the device's file is as it was: the copy is given its date (`stamp`) once it's whole,
/// so one that broke off part way doesn't pass either. (Not by size: an iPhone sends a HEIC as a JPEG.)
pub fn fetch(parsing: &str, name: &str, dir: &Path, stamp: u64, size: u64) -> Result<PathBuf, String> {
    use std::os::windows::fs::MetadataExt;
    com();
    let to = dir.join(name);
    let _one = OneAtATime::on(&to);
    if std::fs::metadata(&to).is_ok_and(|m| if stamp > 0 { m.last_write_time() == stamp } else { size > 0 && m.file_size() == size }) {
        return Ok(to);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(parsing), None)?;
            let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI)?;
            op.CopyItem(&item, &folder, &HSTRING::from(name), None)?;
            op.PerformOperations()
        }
    })();
    r.map_err(|e| why(&e))?;
    // (FILETIME: 100 ns since 1601.)
    if let Some(t) = stamp.checked_sub(116_444_736_000_000_000) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100);
        if let Ok(f) = std::fs::File::options().write(true).open(&to) {
            let _ = f.set_modified(at);
        }
    }
    if std::fs::metadata(&to).is_ok() { Ok(to) } else { Err("The device didn't send the file".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only: `cargo test --release -- --ignored --nocapture reads_quick_access_pins` lists the pins.
    #[test]
    #[ignore]
    fn reads_quick_access_pins() {
        let pins = quick_access_pins();
        for p in &pins {
            println!("pinned: {}", p.display());
        }
        assert!(!pins.is_empty(), "this machine has folders pinned to Quick access");
    }

    /// Reads (never changes) this machine's Recycle Bin and devices. Run: `cargo test --release -- --ignored
    /// --nocapture reads_shell_places`.
    #[test]
    #[ignore]
    fn reads_shell_places() {
        let mut err = None;
        let t = std::time::Instant::now();
        let rb = recycle_bin(&mut err);
        println!("recycle bin: {} items in {:.0} ms, error {err:?}", rb.len(), t.elapsed().as_secs_f64() * 1000.0);
        for r in rb.iter().take(5) {
            println!("  {} | from {:?} | {} | {} bytes | {:?}", r.name, r.shell.as_ref().and_then(|s| s.from.clone()), r.path.display(), r.size, r.kind);
        }
        let t = std::time::Instant::now();
        let d = devices();
        println!("devices: {} in {:.0} ms", d.len(), t.elapsed().as_secs_f64() * 1000.0);
        for r in &d {
            println!("  {} | {}", r.name, r.path.display());
            let mut e = None;
            let kids = list(&r.path.to_string_lossy(), &mut e);
            println!("    {} items, error {e:?}", kids.len());
            for k in kids.iter().take(5) {
                println!("    {} {:?} {}", k.name, k.kind, k.path.display());
            }
        }
    }

    /// Recycles two scratch files of its own, finds them in the bin by original name and folder, restores one and
    /// deletes the other for good (nothing else in the bin is touched; Empty is never run). Run: `cargo test
    /// --release -- --ignored --nocapture restores_and_deletes_own_files`.
    #[test]
    #[ignore]
    fn restores_and_deletes_own_files() {
        com();
        let dir = std::env::temp_dir().join(format!("looker-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The bin's folders can be watched (the list's live updates).
        let bins: Vec<PathBuf> = crate::explorer::recycle_roots().iter().map(|d| d.join("$Recycle.Bin")).filter(|b| b.exists()).collect();
        assert!(!bins.is_empty());
        assert!(crate::explorer::Watcher::start_many(&bins, HWND::default(), 0, true).is_some(), "{bins:?}");
        let (a, b) = (dir.join("looker-restore-me.txt"), dir.join("looker-delete-me.txt"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert!(crate::fileops::recycle(&a, 0) && crate::fileops::recycle(&b, 0));
        let mut err = None;
        let rows = recycle_bin(&mut err);
        let find = |name: &str| rows.iter().find(|r| r.name == name && r.shell.as_ref().is_some_and(|s| s.from.as_deref().is_some_and(|f| crate::explorer::same_path(f, &dir)))).cloned();
        let (ra, rb) = (find("looker-restore-me.txt").expect("a in the bin"), find("looker-delete-me.txt").expect("b in the bin"));
        assert!(ra.path.exists(), "its file in the bin: {}", ra.path.display());
        restore(std::slice::from_ref(&ra.path), 0).unwrap();
        assert!(a.exists(), "restored");
        delete_forever(std::slice::from_ref(&rb.path), 0).unwrap();
        assert!(!rb.path.exists(), "gone from the bin");
        let rows = recycle_bin(&mut err);
        assert!(!rows.iter().any(|r| r.path == ra.path || r.path == rb.path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Deletes for good whatever a test left in the bin under a name starting `looker-test-` (and nothing else).
    #[test]
    #[ignore]
    fn forgets_test_leftovers() {
        let mut err = None;
        let ours: Vec<PathBuf> = recycle_bin(&mut err).into_iter().filter(|r| r.name.starts_with("looker-test-")).map(|r| r.path).collect();
        println!("test leftovers in the bin: {}", ours.len());
        if !ours.is_empty() {
            delete_forever(&ours, 0).unwrap();
        }
    }

    /// A photo edited on the phone after it was opened here: the new one comes, not the copy from before; one not changed
    /// isn't copied again. (Any shell name will do: a file's path here.)
    #[test]
    fn a_changed_phone_file_is_copied_again() {
        com();
        let dir = std::env::temp_dir().join(format!("looker-fetch-{}", std::process::id()));
        let (phone, temp) = (dir.join("phone"), dir.join("temp"));
        std::fs::create_dir_all(&phone).unwrap();
        let src = phone.join("IMG_1.jpg");
        let get = || {
            let m = std::fs::metadata(&src).unwrap();
            use std::os::windows::fs::MetadataExt;
            fetch(&src.to_string_lossy(), "IMG_1.jpg", &temp, m.last_write_time(), m.file_size()).map(|p| std::fs::read(p).unwrap()).unwrap()
        };
        std::fs::write(&src, b"first").unwrap();
        assert_eq!(get(), b"first");
        std::fs::write(&src, b"edited on the phone").unwrap();
        assert_eq!(get(), b"edited on the phone");
        // As it was: the copy made before is used (this one is told apart by its bytes).
        let copy = temp.join("IMG_1.jpg");
        let at = std::fs::metadata(&copy).unwrap().modified().unwrap();
        std::fs::write(&copy, b"the copy").unwrap();
        std::fs::File::options().write(true).open(&copy).unwrap().set_modified(at).unwrap();
        assert_eq!(get(), b"the copy");
        // One that broke off part way (no date of the phone's yet) is made again.
        std::fs::write(&copy, b"edi").unwrap();
        assert_eq!(get(), b"edited on the phone");
    }
}
