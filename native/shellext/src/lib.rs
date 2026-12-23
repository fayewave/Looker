//! "Open in Looker" in File Explorer's right-click menu, for files, folders and drives, among the other apps' rows.
//!  The package's manifest names this DLL's class (`windows.fileExplorerContextMenus`), and Windows
//! loads it in a `dllhost.exe` of its own, never in File Explorer.
//!
//! It always opens Looker: the folder handler's verb (`src/folderhandler.rs`) hands a folder opened from inside a File
//! Explorer window back to that window, so its "Open in Looker" row looked as if it did nothing.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, E_POINTER, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::Shell::{ECF_DEFAULT, ECS_ENABLED, IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH};
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement};

/// The class in the manifest.
const CLSID: GUID = GUID::from_u128(0x6f0c4f5e_3d5b_4c0e_9a57_2b8d1e7c4a93);
/// More picked than this and the rest aren't opened: each is a window or a tab.
const MOST: u32 = 20;

/// Objects and locks in use. At none the DLL may go, and its `dllhost.exe` with it: one that stays holds the package's
/// files open, and no update of Looker installs while it does (4.0.32.0's did).
static IN_USE: AtomicIsize = AtomicIsize::new(0);

/// Counts its owner in `IN_USE` for as long as it lives.
struct Held;

impl Held {
    fn new() -> Held {
        IN_USE.fetch_add(1, Ordering::SeqCst);
        Held
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        IN_USE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// File Explorer keeps the command long after its menu has closed, and an update waits for as long as it does. So the
/// `dllhost.exe` ends once nothing has asked for this long; the next menu starts another. (Longer than a menu is
/// left open: a row clicked after it would do nothing.)
const IDLE: Duration = Duration::from_secs(180);

/// When something was last asked (`GetTickCount64`), and how many calls are being answered.
static LAST: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicIsize = AtomicIsize::new(0);

/// A call being answered.
struct Call;

impl Call {
    fn new() -> Call {
        CALLS.fetch_add(1, Ordering::SeqCst);
        LAST.store(unsafe { GetTickCount64() }, Ordering::SeqCst);
        Call
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        LAST.store(unsafe { GetTickCount64() }, Ordering::SeqCst);
        CALLS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn idle(now: u64, last: u64, calls: isize) -> bool {
    calls == 0 && now.saturating_sub(last) >= IDLE.as_millis() as u64
}

/// Ends this process when it has been idle, only ever the `dllhost.exe` that is this DLL's own.
fn end_when_idle() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hosted = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.eq_ignore_ascii_case("dllhost.exe"))).unwrap_or(false);
        if !hosted {
            return;
        }
        unsafe {
            // The DLL stays loaded for the thread.
            let mut module = HMODULE::default();
            let here = end_when_idle as fn() as *const c_void;
            if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, PCWSTR(here as _), &mut module).is_err() {
                return;
            }
        }
        let _ = std::thread::Builder::new().spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(10));
                unsafe {
                    if idle(GetTickCount64(), LAST.load(Ordering::SeqCst), CALLS.load(Ordering::SeqCst)) {
                        let _ = TerminateProcess(GetCurrentProcess(), 0);
                    }
                }
            }
        });
    });
}

/// The package's folder, which this DLL is in.
fn folder() -> Option<PathBuf> {
    unsafe {
        let mut module = HMODULE::default();
        let here = folder as fn() -> Option<PathBuf> as *const c_void;
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(here as _), &mut module).ok()?;
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
        PathBuf::from(OsString::from_wide(&buf[..n])).parent().map(PathBuf::from)
    }
}

/// The package family a folder of installed packages is named for (`Name_1.2.3.4_x64__hash` is `Name_hash`).
fn family(folder: &str) -> Option<String> {
    let (name, rest) = folder.split_once('_')?;
    let hash = rest.rsplit_once("__")?.1;
    Some(format!("{name}_{hash}"))
}

/// Looker's alias, which starts it as the installed app; else the exe beside this DLL.
fn looker() -> Option<PathBuf> {
    let dir = folder()?;
    let alias = dir.file_name().and_then(|n| family(&n.to_string_lossy())).and_then(|f| {
        let apps = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WindowsApps");
        Some(apps.join(f).join("Looker.exe"))
    });
    // (A reparse point that can't be followed as a file: asked about itself.)
    alias.filter(|a| std::fs::symlink_metadata(a).is_ok()).or_else(|| Some(dir.join("Looker.exe")))
}

fn text(s: &str) -> Result<PWSTR> {
    unsafe { SHStrDupW(&HSTRING::from(s)) }
}

/// What the row says for `items`: folders are named as such (drives, files and mixed selections aren't). Asked of the
/// shell, which knows without opening them. (A .zip is a folder to it too, but one with a stream.)
fn title(items: &IShellItemArray) -> &'static str {
    unsafe {
        let n = items.GetCount().unwrap_or(0);
        let folder = |i| {
            let Ok(item) = items.GetItemAt(i) else { return false };
            let Ok(a) = item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) else { return false };
            a.contains(SFGAO_FOLDER) && !a.contains(SFGAO_STREAM) && item.GetParent().and_then(|p| p.GetAttributes(SFGAO_FILESYSTEM)).is_ok_and(|a| a.contains(SFGAO_FILESYSTEM))
        };
        if n == 0 || !(0..n.min(MOST)).all(folder) {
            "Open in Looker"
        } else if n == 1 {
            "Open folder in Looker"
        } else {
            "Open folders in Looker"
        }
    }
}

#[implement(IExplorerCommand)]
struct Open(#[allow(dead_code)] Held);

impl IExplorerCommand_Impl for Open_Impl {
    fn GetTitle(&self, items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let _call = Call::new();
        text(items.as_ref().map_or("Open in Looker", title))
    }

    fn GetIcon(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        let _call = Call::new();
        let exe = folder().ok_or(E_NOTIMPL)?.join("Looker.exe");
        text(&format!("{},0", exe.display()))
    }

    fn GetToolTip(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID)
    }

    fn GetState(&self, _: Ref<IShellItemArray>, _: BOOL) -> Result<u32> {
        let _call = Call::new();
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _: Ref<IBindCtx>) -> Result<()> {
        let _call = Call::new();
        let items = items.ok()?;
        let exe = looker().ok_or(E_NOTIMPL)?;
        unsafe {
            for i in 0..items.GetCount()?.min(MOST) {
                // (A phone's file or a library has no path: nothing to hand over.)
                let Ok(p) = items.GetItemAt(i).and_then(|it| it.GetDisplayName(SIGDN_FILESYSPATH)) else { continue };
                let path = PathBuf::from(OsString::from_wide(p.as_wide()));
                CoTaskMemFree(Some(p.0 as _));
                let mut run = Command::new(&exe);
                if path.is_dir() {
                    run.arg("--folder");
                }
                // Looker may come to the front, as this process was asked by the one that is.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                run.arg(&path).creation_flags(0).spawn().map_err(|_| E_NOTIMPL)?;
            }
        }
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        let _call = Call::new();
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct Factory(#[allow(dead_code)] Held);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        let _call = Call::new();
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *out = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let c: IExplorerCommand = Open(Held::new()).into();
        unsafe { c.query(iid, out).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        IN_USE.fetch_add(if lock.as_bool() { 1 } else { -1 }, Ordering::SeqCst);
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if clsid.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let _call = Call::new();
    end_when_idle();
    unsafe {
        *out = std::ptr::null_mut();
        if *clsid != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory(Held::new()).into();
        f.query(iid, out)
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if IN_USE.load(Ordering::SeqCst) == 0 { S_OK } else { S_FALSE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_from_folder() {
        assert_eq!(family("fayewave.Looker-PhotoViewer_4.0.32.0_x64__tp8spdf6gttjc").as_deref(), Some("fayewave.Looker-PhotoViewer_tp8spdf6gttjc"));
        assert_eq!(family("package-a"), None);
    }

    #[test]
    fn ends_only_when_nothing_has_asked_for_a_while() {
        let long = IDLE.as_millis() as u64;
        assert!(!idle(1000 + long - 1, 1000, 0));
        assert!(idle(1000 + long, 1000, 0));
        assert!(!idle(1000 + long, 1000, 1));
        assert!(!idle(1000, 2000, 0));
    }

    #[test]
    fn names_folders() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SHCreateShellItemArrayFromShellItem};
        let says = |p: &std::path::Path| unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None).unwrap();
            title(&SHCreateShellItemArrayFromShellItem::<_, IShellItemArray>(&item).unwrap())
        };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(says(&here.canonicalize().map(|p| PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap()), "Open folder in Looker");
        assert_eq!(says(&here.join("Cargo.toml")), "Open in Looker");
        assert_eq!(says(std::path::Path::new(r"C:\")), "Open in Looker");
    }

    #[test]
    fn makes_the_command() {
        unsafe {
            let mut f = std::ptr::null_mut();
            assert!(DllGetClassObject(&CLSID, &IClassFactory::IID, &mut f).is_ok());
            let f = IClassFactory::from_raw(f);
            let c: IExplorerCommand = f.CreateInstance(None).unwrap();
            let title = c.GetTitle(None).unwrap();
            assert_eq!(title.to_string().unwrap(), "Open in Looker");
            CoTaskMemFree(Some(title.0 as _));
            assert!(c.GetIcon(None).unwrap().to_string().unwrap().ends_with("Looker.exe,0"));
            let mut none = std::ptr::null_mut();
            assert_eq!(DllGetClassObject(&GUID::zeroed(), &IClassFactory::IID, &mut none), CLASS_E_CLASSNOTAVAILABLE);
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            drop((c, f));
            assert_eq!(DllCanUnloadNow(), S_OK);
        }
    }
}
