//! File Explorer's own windows, for when it's File Explorer that should show something although "Open folders in Looker"
//! makes Looker the folder handler: "Reveal in Explorer…" in Looker, and what `looker-folder.exe` (src/bin) leaves to it.
//! Windows' usual ways (`SHOpenFolderAndSelectItems`, the folder's own verb) would come straight back to Looker, so a
//! window is opened with the `explore` verb, which stays File Explorer's, and the file is selected in it here.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IServiceProvider};
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFindLastID, ILGetSize, IShellBrowser, IShellWindows, IWebBrowser2, PathCreateFromUrlW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHParseDisplayName, SID_STopLevelBrowser,
    SVSI_DESELECTOTHERS, SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT, ShellExecuteExW, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsIconic, IsWindowVisible, PostMessageW, SHOW_WINDOW_CMD, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindowAsync, WM_CLOSE};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

/// This PC, where Win+E goes.
const COMPUTER: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// A new File Explorer window at `path` (None: This PC). False when Windows wouldn't.
pub fn open(path: Option<&Path>) -> bool {
    open_as(path, SW_SHOWNORMAL)
}

fn open_as(path: Option<&Path>, show: SHOW_WINDOW_CMD) -> bool {
    let file = path.map_or(HSTRING::from(COMPUTER), |p| HSTRING::from(p.as_os_str()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("explore"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: show.0,
        ..Default::default()
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        ShellExecuteExW(&mut info).is_ok()
    }
}

/// Whether `h` is one of File Explorer's windows.
pub fn is_explorer(h: HWND) -> bool {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "CabinetWClass"
}

/// Every tab of File Explorer's windows: each is its own browser in the shell's list, all with their window's handle.
fn tabs() -> Vec<(HWND, IWebBrowser2)> {
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_LOCAL_SERVER) else { return out };
        for i in 0..windows.Count().unwrap_or(0) {
            let Ok(b) = windows.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowser2>()) else { continue };
            // (Looker's own entries are in the list too, and theirs is no File Explorer window.)
            if let Ok(h) = b.HWND().map(|h| HWND(h.0 as _)) {
                if is_explorer(h) {
                    out.push((h, b));
                }
            }
        }
    }
    out
}

fn shell_browser(b: &IWebBrowser2) -> windows::core::Result<IShellBrowser> {
    unsafe { b.cast::<IServiceProvider>()?.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) }
}

/// The tab in front is the one whose tab window is visible.
fn in_front(b: &IWebBrowser2) -> bool {
    shell_browser(b).and_then(|s| unsafe { s.GetWindow() }).is_ok_and(|t| unsafe { IsWindowVisible(t) }.as_bool())
}

/// Window `top`'s tab in front (else its first).
pub fn front_tab(top: HWND) -> Option<IWebBrowser2> {
    let mut of: Vec<IWebBrowser2> = tabs().into_iter().filter(|(h, _)| *h == top).map(|(_, b)| b).collect();
    let i = of.iter().position(in_front).unwrap_or(0);
    (i < of.len()).then(|| of.swap_remove(i))
}

/// The folder a tab shows, when it's one on disk.
fn folder(b: &IWebBrowser2) -> Option<PathBuf> {
    let url = unsafe { b.LocationURL() }.ok().filter(|u| !u.is_empty())?;
    let mut buf = vec![0u16; 4096];
    let mut n = buf.len() as u32;
    unsafe { PathCreateFromUrlW(&HSTRING::from(url.to_string()), PWSTR(buf.as_mut_ptr()), &mut n, 0) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])))
}

fn same(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// `path`'s ID list, freed when done.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn of(path: &Path) -> windows::core::Result<Pidl> {
        let mut p = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut p, 0, None)? };
        if p.is_null() { Err(E_FAIL.into()) } else { Ok(Pidl(p)) }
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as _)) };
    }
}

/// Window `top`'s tab in front goes to `path`. By its ID list: a text is read as a web address, where `#` and `%20` mean
/// something else. (File Explorer wants every optional argument there, empty: null ones are refused.)
pub fn navigate(top: HWND, path: &Path) -> windows::core::Result<()> {
    let b = front_tab(top).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let id = Pidl::of(path)?;
    let none = VARIANT::default();
    unsafe {
        let to = InitVariantFromBuffer(id.0 as *const _, ILGetSize(Some(id.0)))?;
        b.Navigate2(&to, Some(&none), Some(&none), Some(&none), Some(&none))
    }
}

/// Selects `file` in a tab showing its folder.
fn select(b: &IWebBrowser2, file: &Path) -> windows::core::Result<()> {
    let id = Pidl::of(file)?;
    unsafe {
        let view = shell_browser(b)?.QueryActiveShellView()?;
        view.SelectItem(ILFindLastID(id.0), (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32)
    }
}

/// `file` selected in File Explorer: in a window whose tab in front shows its folder, else in a new one. Waits for that
/// window: call it on a thread of its own.
pub fn reveal(file: &Path) -> bool {
    reveal_as(file, SW_SHOWNORMAL).is_some()
}

fn reveal_as(file: &Path, show: SHOW_WINDOW_CMD) -> Option<HWND> {
    let Some(dir) = file.parent() else {
        // A drive: itself, open.
        return open_as(Some(file), show).then_some(HWND::default());
    };
    let at = || tabs().into_iter().find(|(_, b)| folder(b).is_some_and(|f| same(&f, dir)) && in_front(b));
    let mut found = at();
    if let Some((h, _)) = &found {
        unsafe {
            if IsIconic(*h).as_bool() {
                let _ = ShowWindowAsync(*h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(*h);
        }
    } else {
        if !open_as(Some(dir), show) {
            return None;
        }
        let until = Instant::now() + Duration::from_secs(10);
        while found.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
            // (A minimized window's tab isn't visible.)
            found = at().or_else(|| tabs().into_iter().find(|(h, b)| unsafe { IsIconic(*h) }.as_bool() && folder(b).is_some_and(|f| same(&f, dir))));
        }
    }
    let (h, b) = found?;
    // The view is there a moment after the window, and its files a moment after that.
    for _ in 0..30 {
        if select(&b, file).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(h)
}

/// Closes a window a test opened.
#[allow(dead_code)]
fn close(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{IFolderView2, SVGIO_SELECTION};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;

    /// A File Explorer window of its own, opened minimized and closed after: at a folder and file whose names have what a
    /// web address reads otherwise, then on to another folder. It must be File Explorer's although Looker is the folder
    /// handler. `cargo test --profile fast --bin looker explorerwin -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn reveals_in_a_window_of_its_own() {
        let root = std::env::temp_dir().join(format!("looker reveal {}", std::process::id()));
        let (a, b) = (root.join("a #1 50%20"), root.join("b#2"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for n in ["one.txt", "two #2.txt"] {
            std::fs::write(a.join(n), "x").unwrap();
        }
        let h = reveal_as(&a.join("two #2.txt"), SW_SHOWMINNOACTIVE).expect("no window");
        std::thread::sleep(Duration::from_millis(500));
        let tab = front_tab(h).unwrap();
        let shown = folder(&tab);
        let picked = shell_browser(&tab).and_then(|s| unsafe { s.QueryActiveShellView() }).and_then(|v| v.cast::<IFolderView2>()).and_then(|v| unsafe { v.ItemCount(SVGIO_SELECTION) });
        let went = navigate(h, &b);
        std::thread::sleep(Duration::from_millis(1000));
        let then = front_tab(h).and_then(|t| folder(&t));
        close(h);
        println!("{shown:?}, selected {picked:?}, then {went:?} {then:?}");
        assert!(shown.is_some_and(|f| same(&f, &a)) && picked == Ok(1) && then.is_some_and(|f| same(&f, &b)));
    }
}
