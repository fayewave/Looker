//! Windows' own ways to hand files on, as Explorer's menu offers them: Open with (the apps registered for the
//! file's type, then Windows' app picker) and Share (the share sheet). Print is print.rs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree,
    IDataObject,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ASSOC_FILTER_RECOMMENDED, BHID_DataObject, IAssocHandler, IDataTransferManagerInterop, IShellItemArray, OAIF_ALLOW_REGISTRATION,
    OAIF_EXEC, OPENASINFO, SHAssocEnumHandlers, SHCreateShellItemArrayFromIDLists, SHLoadIndirectString, SHOpenWithDialog,
    SHParseDisplayName,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};

// --- Open with --------------------------------------------------------------------------------------

/// One app registered for a file type: its name as Windows shows it, its exe (or, for some packaged apps, a
/// name) and its icon. Plain data, so it's found on a thread of its own and kept: Windows' enumeration costs
/// 50-70 ms, too much for a menu opening.
#[derive(Clone)]
pub struct App {
    pub name: String,
    exe: String,
    pub icon: Option<crate::shell_icons::Kind>,
}

/// The apps for each extension, and when they were looked up.
static APPS: Mutex<Option<HashMap<String, (Instant, Arc<Vec<App>>)>>> = Mutex::new(None);
/// Extensions being looked up on a thread now.
static WARMING: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How long a list is trusted before it's looked up again (in the background, for next time).
const FRESH: Duration = Duration::from_secs(60);

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
}

unsafe fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn cached(ext: &str) -> Option<(Instant, Arc<Vec<App>>)> {
    APPS.lock().unwrap().as_ref().and_then(|m| m.get(ext).cloned())
}

fn store(ext: String, apps: Arc<Vec<App>>) {
    APPS.lock().unwrap().get_or_insert_with(HashMap::new).insert(ext, (Instant::now(), apps));
}

fn look_up(ext: &str) -> Arc<Vec<App>> {
    Arc::new(enumerate(ext).into_iter().map(|(a, _)| a).collect())
}

/// The recommended apps for `path`'s type, Looker left out (it's already open), in Windows' order. Looked up
/// here the first time for a type (when `warm` hasn't), then kept; a stale list is used and looked up again in
/// the background.
pub fn apps_for(path: &Path) -> Arc<Vec<App>> {
    let Some(ext) = extension(path) else { return Arc::new(Vec::new()) };
    if let Some((at, apps)) = cached(&ext) {
        if at.elapsed() > FRESH {
            warm(path);
        }
        return apps;
    }
    let apps = look_up(&ext);
    store(ext, apps.clone());
    apps
}

/// Looks up `path`'s apps on a thread of its own unless they're known and fresh (the viewer asks for each file
/// it shows, so its menu opens at once).
pub fn warm(path: &Path) {
    let Some(ext) = extension(path) else { return };
    if cached(&ext).is_some_and(|(at, _)| at.elapsed() < FRESH) {
        return;
    }
    {
        let mut w = WARMING.lock().unwrap();
        if w.contains(&ext) {
            return;
        }
        w.push(ext.clone());
    }
    let spawned = std::thread::Builder::new().name("open-with".into()).spawn({
        let ext = ext.clone();
        move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            }
            store(ext.clone(), look_up(&ext));
            WARMING.lock().unwrap().retain(|e| *e != ext);
        }
    });
    if spawned.is_err() {
        WARMING.lock().unwrap().retain(|e| *e != ext);
    }
}

fn enumerate(ext: &str) -> Vec<(App, IAssocHandler)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(list) = SHAssocEnumHandlers(&HSTRING::from(ext), ASSOC_FILTER_RECOMMENDED) else { return out };
        loop {
            let mut one = [None];
            let mut got = 0u32;
            if list.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(handler) = one[0].take() else { break };
            let exe = handler.GetName().map(|p| take(p)).unwrap_or_default();
            let name = handler.GetUIName().map(|p| take(p)).unwrap_or_default();
            if name.is_empty() || is_looker(&exe, &name) {
                continue;
            }
            let mut icon_path = PWSTR::null();
            let mut index = 0i32;
            let icon = if handler.GetIconLocation(&mut icon_path, &mut index).is_ok() && !icon_path.is_null() { icon_kind(&take(icon_path), index) } else { None };
            out.push((App { name, exe, icon }, handler));
        }
    }
    out
}

/// An icon location as the registry gives it: a file and index, or a packaged app's `@{package?ms-resource:...}`
/// logo, resolved to the PNG it names.
fn icon_kind(location: &str, index: i32) -> Option<crate::shell_icons::Kind> {
    use crate::shell_icons::Kind;
    if location.is_empty() {
        return None;
    }
    if location.starts_with("@{") {
        let mut buf = [0u16; 1024];
        unsafe { SHLoadIndirectString(&HSTRING::from(location), &mut buf, None) }.ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        return path.is_file().then_some(Kind::Picture(path));
    }
    Some(Kind::Location(location.to_string(), index))
}

/// Looker itself, packaged (its family name in the handler's name) or a dev build's exe.
fn is_looker(exe: &str, name: &str) -> bool {
    let exe = exe.to_lowercase();
    exe.contains("looker-photoviewer") || exe.ends_with("\\looker.exe") || name == "Looker"
}

/// The shell's data object for these files, as Explorer hands a selection to a verb.
fn data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    unsafe {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            // The shell's parser wants a full path with backslashes (GetFullPathNameW turns / into \).
            let p = std::path::absolute(p).unwrap_or_else(|_| p.clone());
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        let array: Option<IShellItemArray> = if pidls.len() == paths.len() && !pidls.is_empty() {
            let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const _).collect();
            SHCreateShellItemArrayFromIDLists(&consts).ok()
        } else {
            None
        };
        for p in pidls {
            CoTaskMemFree(Some(p as _));
        }
        array?.BindToHandler(None, &BHID_DataObject).ok()
    }
}

/// Opens `paths` in the app at `index` of `apps_for(paths[0])`. The handler is looked up again here (a handler
/// belongs to the thread that found it), matched by exe and name.
pub fn open_with(index: usize, paths: &[PathBuf]) -> Result<(), String> {
    let first = paths.first().ok_or("Nothing to open")?;
    let want = apps_for(first).get(index).cloned().ok_or("That app has gone")?;
    let ext = extension(first).unwrap_or_default();
    let (_, handler) =
        enumerate(&ext).into_iter().find(|(a, _)| a.exe == want.exe && a.name == want.name).ok_or_else(|| format!("{} isn't there any more", want.name))?;
    let data = data_object(paths).ok_or("Couldn't hand the file over")?;
    unsafe { handler.Invoke(&data) }.map_err(|e| format!("Couldn't open it in {}: {}", want.name, e.message()))
}

/// Windows' "How do you want to open this file?" picker, which opens the file in what's picked (and can make it
/// the default, as Explorer's Choose another app can).
pub fn choose_app(hwnd: HWND, path: &Path) {
    let file = HSTRING::from(path.as_os_str());
    let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC };
    unsafe {
        let _ = SHOpenWithDialog(Some(hwnd), &info);
    }
}

// --- Share ------------------------------------------------------------------------------------------

/// What the share sheet is sharing: set before it's shown, read when it asks (`DataRequested`).
static SHARING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// The windows whose `DataRequested` is hooked (once per window: several windows, app/multi.rs).
static HOOKED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Windows' share sheet (Nearby Share, Mail, Phone Link, apps) for these files.
pub fn share(hwnd: HWND, paths: Vec<PathBuf>) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    *SHARING.lock().unwrap() = paths;
    let err = |e: windows::core::Error| format!("Couldn't open Share: {}", e.message());
    let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>().map_err(err)?;
    let mut hooked = HOOKED.lock().unwrap();
    if !hooked.contains(&(hwnd.0 as isize)) {
        let manager: DataTransferManager = unsafe { interop.GetForWindow(hwnd) }.map_err(err)?;
        manager
            .DataRequested(&TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(|_, args| {
                if let Some(args) = args.as_ref() {
                    fill(args);
                }
                Ok(())
            }))
            .map_err(err)?;
        hooked.push(hwnd.0 as isize);
    }
    drop(hooked);
    unsafe { interop.ShowShareUIForWindow(hwnd) }.map_err(err)
}

/// The share sheet asked for the data: its title now, the files once they're looked up (`StorageFile`s come
/// from an async call, made on a thread of its own under the request's deferral so the UI thread never waits).
fn fill(args: &DataRequestedEventArgs) {
    let paths = SHARING.lock().unwrap().clone();
    let Ok(request) = args.Request() else { return };
    let Ok(data) = request.Data() else { return };
    let title = match paths.as_slice() {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        many => format!("{} files", many.len()),
    };
    if let Ok(props) = data.Properties() {
        let _ = props.SetTitle(&HSTRING::from(title));
    }
    let Ok(deferral) = request.GetDeferral() else { return };
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let files: Vec<Option<IStorageItem>> = paths
            .iter()
            .filter_map(|p| StorageFile::GetFileFromPathAsync(&HSTRING::from(p.as_os_str())).and_then(|op| op.join()).ok())
            .filter_map(|f| f.cast::<IStorageItem>().ok())
            .map(Some)
            .collect();
        if files.is_empty() {
            let _ = request.FailWithDisplayText(&HSTRING::from("Couldn't read the file"));
        } else {
            let _ = data.SetStorageItems(&windows_collections::IIterable::<IStorageItem>::from(files), true);
        }
        let _ = deferral.Complete();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which types a double-click would open in Looker (read-only: asks Windows' associations).
    #[test]
    #[ignore]
    fn reports_default_apps() {
        for ext in ["jpg", "png", "wav", "mp3", "mp4", "pdf", "heic", "txt"] {
            println!(".{ext}: {}", if opens_in_looker(Path::new(&format!("x.{ext}"))) { "Looker" } else { "another app" });
        }
    }

    /// Lists the apps for a type, to see what Windows gives: `LOOKER_EXT=.jpg cargo test --release -- --ignored
    /// --nocapture lists_apps`.
    #[test]
    #[ignore]
    fn lists_apps() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let ext = std::env::var("LOOKER_EXT").unwrap_or(".jpg".into());
        let t = Instant::now();
        let apps = enumerate(&ext);
        println!("{} apps in {:?}", apps.len(), t.elapsed());
        for (a, _) in apps.iter() {
            println!("{} | {} | {:?}", a.name, a.exe, a.icon);
        }
    }
}

// --- Open with Windows -------------------------------------------------------------------------------

/// A shortcut's (`.lnk`) target, read without resolving it (no search for a moved target, no UI).
pub fn link_target(path: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 32768];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

/// Whether a double-click on `path` opens it in Looker: its type's default app is Looker (the packaged one's app
/// id, or an app named Looker), or it has none (Looker shows it; Windows would only ask). Any other default app
/// opens it instead, as in File Explorer (their .wav files open in VEIL Transient, not Looker View).
pub fn opens_in_looker(path: &Path) -> bool {
    use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE, ASSOCSTR, ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return true };
    let assoc = HSTRING::from(format!(".{ext}"));
    let query = |what: ASSOCSTR| -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        unsafe { AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN | ASSOCF_NOTRUNCATE, what, &assoc, PCWSTR::null(), Some(PWSTR(buf.as_mut_ptr())), &mut n) }.ok().ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        (!s.is_empty()).then_some(s)
    };
    let (app_id, exe, name) = (query(ASSOCSTR_APPID), query(ASSOCSTR_EXECUTABLE), query(ASSOCSTR_FRIENDLYAPPNAME));
    if app_id.is_none() && exe.is_none() && name.is_none() {
        return true;
    }
    let is = |s: &Option<String>, f: &dyn Fn(&str) -> bool| s.as_deref().is_some_and(|s| f(&s.to_ascii_lowercase()));
    is(&app_id, &|s| s.contains("fayewave.looker"))
        || is(&name, &|s| s == "looker")
        || is(&exe, &|s| s.ends_with("\\looker.exe") && (s.contains("windowsapps") || s.contains("native-target")))
}

/// Free Looker handed a folder or Win+E by Windows (Pro paused, or a renewal pending, while "Open folders in Looker"
/// is still Windows' setting): File Explorer opens it instead, as if Looker weren't the handler.
/// The folder's `open` verb by name is File Explorer's own (`Folder\shell\open`), not the class's default (Looker's
/// `looker` verb), so it can't come back here. Win+E (`None`) opens where File Explorer's "Open File Explorer to"
/// says (`LaunchTo`: 1 This PC, 3 Downloads, else Home). Waits for the shell (`SEE_MASK_NOASYNC`): a launch that
/// isn't Looker exits right after.
pub fn open_in_file_explorer(folder: Option<&Path>) {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target = match folder {
        Some(f) => HSTRING::from(f.as_os_str()),
        None => HSTRING::from(match launch_to() {
            1 => "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            3 => "shell:::{374DE290-123F-4565-9164-39C4925E467B}",
            _ => "shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}",
        }),
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let verb = HSTRING::from("open");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(target.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// File Explorer's "Open File Explorer to" (HKCU `...\Explorer\Advanced` `LaunchTo`), 0 if unset.
fn launch_to() -> u32 {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 0;
    let mut n = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"), windows::core::w!("LaunchTo"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut n))
    };
    if ok.is_ok() { v } else { 0 }
}

/// Opens a file as File Explorer's double-click does: its default verb (a program runs, a document opens in its
/// app, a file with no app gets Windows' "How do you want to open this file?"), started in its own folder. On a
/// thread of its own: ShellExecuteEx can wait on SmartScreen or a slow handler. Errors are Windows' own dialogs.
pub fn open_default(hwnd: HWND, path: &Path) {
    let owner = hwnd.0 as isize;
    let path = path.to_path_buf();
    let _ = std::thread::Builder::new().name("open-default".into()).spawn(move || {
        use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let file = HSTRING::from(path.as_os_str());
        let dir = path.parent().map(|d| HSTRING::from(d.as_os_str()));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: HWND(owner as _),
            lpFile: PCWSTR(file.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe {
            let _ = ShellExecuteExW(&mut info);
        }
    });
}

/// Starts a program with its arguments in `dir`, as typing it in File Explorer's address bar does. Errors are Windows' own
/// dialogs.
pub fn run_program(hwnd: HWND, program: String, args: String, dir: Option<PathBuf>) {
    let owner = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("run-program".into()).spawn(move || {
        use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let (file, args) = (HSTRING::from(program), HSTRING::from(args));
        let dir = dir.or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)).map(|d| HSTRING::from(d.as_os_str()));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: HWND(owner as _),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe {
            let _ = ShellExecuteExW(&mut info);
        }
    });
}

/// Windows' name for a file type, as File Explorer's Type column shows it ("MP4 video", "PNG image", "File
/// folder"), by `explorer::type_key` (an extension, `folder`, `drive`, `none`). From the registry only
/// (`SHGFI_USEFILEATTRIBUTES`: no file read, no handler loaded); kept per type. Falls back to "MP4 file".
/// `type_name` for every key, on a thread of its own: the filter menu's search finds types by Windows' names, and
/// a big folder's 92 types took 68 ms to look up on the first letter typed.
pub fn warm_type_names(keys: Vec<String>) {
    let _ = std::thread::Builder::new().name("type-names".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        for k in keys {
            type_name(&k);
        }
    });
}

pub fn type_name(key: &str) -> String {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES};
    use windows::core::PCWSTR;
    static NAMES: std::sync::OnceLock<Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
    let names = NAMES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(n) = names.lock().unwrap_or_else(|e| e.into_inner()).get(key) {
        return n.clone();
    }
    let fallback = match key {
        "folder" => "File folder".to_string(),
        "drive" => "Drive".to_string(),
        "none" => "File".to_string(),
        _ => format!("{} file", key.to_uppercase()),
    };
    let name = match key {
        "drive" | "none" => fallback,
        _ => {
            let (probe, attrs) = if key == "folder" { ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY) } else { (format!("x.{key}"), FILE_ATTRIBUTE_NORMAL) };
            let w: Vec<u16> = probe.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sfi = SHFILEINFOW::default();
            let ok = unsafe { SHGetFileInfoW(PCWSTR(w.as_ptr()), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES) } != 0;
            let len = sfi.szTypeName.iter().position(|&c| c == 0).unwrap_or(sfi.szTypeName.len());
            let got = String::from_utf16_lossy(&sfi.szTypeName[..len]);
            if ok && !got.trim().is_empty() { got } else { fallback }
        }
    };
    names.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_string(), name.clone());
    name
}
