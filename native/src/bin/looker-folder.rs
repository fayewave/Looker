//! The folder verbs' command while "Open folders in Looker" is on (`folderhandler.rs`): `looker-folder.exe
//! "<Looker's alias>" --folder "<path>"` (or `--explorer`, Win+E). It lives outside the package
//! (`%LOCALAPPDATA%\Programs\Looker`), so it outlives an uninstall: Looker still there, it hands over at once; Looker
//! gone, it switches the setting off (File Explorer is the folder handler again, for good) and opens the folder in
//! Explorer, so folders never stop opening. No window of its own.

#![windows_subsystem = "windows"]

#[allow(dead_code)]
#[path = "../folderhandler.rs"]
mod folderhandler;

/// What `folderhandler` asks of the app (only `enable` uses it, which this never calls).
#[allow(dead_code)]
mod store {
    pub fn packaged() -> bool {
        false
    }
    pub fn family_name() -> Option<String> {
        None
    }
}

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return;
    }
    let looker = PathBuf::from(args.remove(0));
    // From inside File Explorer (a folder double-clicked in one of its windows, which then has the foreground), File
    // Explorer keeps it: that window's tab goes there, as if Looker weren't the handler ("if I'm in
    // Explorer, I want to be"). The desktop, other apps and Win+E still open Looker.
    if args.first().is_some_and(|a| a == "--folder") {
        if let Some(p) = args.get(1) {
            if explorer::navigate_foreground(std::path::Path::new(p)) {
                return;
            }
        }
    }
    // An app alias is a reparse point that can't be followed as a file: ask about the link itself. An update can
    // take it away for a moment: look again before deciding Looker is gone.
    let present = || std::fs::symlink_metadata(&looker).is_ok();
    let here = present() || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        present()
    };
    if here && Command::new(&looker).args(&args).spawn().is_ok() {
        return;
    }
    let _ = folderhandler::set(false);
    let explorer = std::env::var_os("SystemRoot").map_or(PathBuf::from(r"C:\Windows"), PathBuf::from).join("explorer.exe");
    let mut c = Command::new(explorer);
    if args.first().is_some_and(|a| a == "--folder") {
        if let Some(p) = args.get(1) {
            c.arg(p);
        }
    }
    let _ = c.spawn();
}

mod explorer {
    use std::path::Path;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IServiceProvider};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{IShellBrowser, IShellWindows, IWebBrowser2, SID_STopLevelBrowser, ShellWindows};
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetClassNameW, GetForegroundWindow, GA_ROOT, IsWindowVisible};
    use windows::core::{BSTR, Interface};

    /// Whether the window in front is a File Explorer window ("CabinetWClass").
    fn foreground_explorer() -> Option<HWND> {
        unsafe {
            let w = GetAncestor(GetForegroundWindow(), GA_ROOT);
            let mut name = [0u16; 64];
            let n = GetClassNameW(w, &mut name) as usize;
            (String::from_utf16_lossy(&name[..n]) == "CabinetWClass").then_some(w)
        }
    }

    /// The File Explorer window in front shows `path` in its tab in front. False when the foreground isn't File
    /// Explorer or the shell wouldn't (the caller then opens Looker as before).
    pub fn navigate_foreground(path: &Path) -> bool {
        let front = foreground_class();
        let done = foreground_explorer().map(|top| navigate(top, path));
        // One line a time it runs, to see why a folder went where it did: `%TEMP%\looker-folder.log` (kept short).
        log(&format!("{} in front ({front}): {}", path.display(), match &done {
            None => "Looker".to_string(),
            Some(Ok(())) => "File Explorer".to_string(),
            Some(Err(e)) => format!("Looker (File Explorer refused: {e})"),
        }));
        matches!(done, Some(Ok(())))
    }

    fn foreground_class() -> String {
        unsafe {
            let w = GetAncestor(GetForegroundWindow(), GA_ROOT);
            let mut name = [0u16; 64];
            let n = GetClassNameW(w, &mut name) as usize;
            String::from_utf16_lossy(&name[..n])
        }
    }

    fn log(line: &str) {
        let Some(path) = std::env::var_os("TEMP").map(|t| std::path::PathBuf::from(t).join("looker-folder.log")) else { return };
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let keep: Vec<&str> = old.lines().rev().take(49).collect();
        let mut text: String = keep.into_iter().rev().map(|l| format!("{l}
")).collect();
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        text.push_str(&format!("{secs} {line}
"));
        let _ = std::fs::write(&path, text);
    }

    /// Window `top`'s tab in front goes to `path`. (Explorer wants every optional argument there, empty: null ones
    /// are refused.)
    pub fn navigate(top: HWND, path: &Path) -> windows::core::Result<()> {
        let b = front_tab(top).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        let url = VARIANT::from(BSTR::from(path.to_string_lossy().as_ref()));
        let none = VARIANT::default();
        unsafe { b.Navigate2(&url, Some(&none), Some(&none), Some(&none), Some(&none)) }
    }

    /// Window `top`'s tab in front: each tab is its own browser in the shell's list, all with the window's handle;
    /// the one in front is the one whose tab window is visible (else the first).
    pub fn front_tab(top: HWND) -> Option<IWebBrowser2> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
            let mut first = None;
            for i in 0..windows.Count().ok()? {
                let Ok(d) = windows.Item(&VARIANT::from(i)) else { continue };
                let Ok(b) = d.cast::<IWebBrowser2>() else { continue };
                if b.HWND().map(|h| h.0 as isize) != Ok(top.0 as isize) {
                    continue;
                }
                let tab = d.cast::<IServiceProvider>().and_then(|sp| sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser)).and_then(|sb| sb.GetWindow());
                if tab.is_ok_and(|t| IsWindowVisible(t).as_bool()) {
                    return Some(b);
                }
                first = first.or(Some(b));
            }
            first
        }
    }
}

#[cfg(test)]
mod tests {
    /// The installed Looker's alias (a reparse point that can't be opened as a file) counts as there. Needs Looker
    /// installed: `cargo test --release --bin looker-folder -- --ignored`.
    /// Read only: each open File Explorer window's tab in front and where it is (nothing navigates). `cargo test
    /// --profile fast --bin looker-folder -- --ignored --nocapture finds_front_tabs`.
    #[test]
    #[ignore]
    fn finds_front_tabs() {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW};
        unsafe extern "system" fn each(w: HWND, l: LPARAM) -> windows::core::BOOL {
            let mut name = [0u16; 64];
            let n = unsafe { GetClassNameW(w, &mut name) } as usize;
            if String::from_utf16_lossy(&name[..n]) == "CabinetWClass" {
                unsafe { (*(l.0 as *mut Vec<HWND>)).push(w) };
            }
            true.into()
        }
        let mut found: Vec<HWND> = Vec::new();
        unsafe { EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize)).unwrap() };
        println!("{} File Explorer windows", found.len());
        for w in found {
            let tab = super::explorer::front_tab(w);
            let at = tab.as_ref().and_then(|b| unsafe { b.LocationName() }.ok()).map(|u| u.to_string());
            let shown = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(w) }.as_bool();
            println!("{:?} (visible {shown}): front tab {}", w.0, at.as_deref().unwrap_or("(none)"));
            // Windows keeps a hidden File Explorer window of its own (not in the shell's list): only shown ones count.
            assert!(!shown || tab.is_some());
        }
    }

    /// A File Explorer window of its own (opened minimized, not activated, closed after) goes from one scratch folder
    /// to another. `LOOKER_SCRATCH=<folder with subfolders a and b> cargo test --profile fast --bin looker-folder --
    /// --ignored --nocapture navigates_a_window`.
    #[test]
    #[ignore]
    fn navigates_a_window() {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, PostMessageW, WM_CLOSE};
        unsafe extern "system" fn each(w: HWND, l: LPARAM) -> windows::core::BOOL {
            let mut name = [0u16; 64];
            let n = unsafe { GetClassNameW(w, &mut name) } as usize;
            if String::from_utf16_lossy(&name[..n]) == "CabinetWClass" {
                unsafe { (*(l.0 as *mut Vec<isize>)).push(w.0 as isize) };
            }
            true.into()
        }
        let list = || {
            let mut v: Vec<isize> = Vec::new();
            unsafe { EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize)).unwrap() };
            v
        };
        let root = std::path::PathBuf::from(std::env::var_os("LOOKER_SCRATCH").expect("LOOKER_SCRATCH"));
        let (a, b) = (root.join("a"), root.join("b"));
        let before = list();
        // `start /min`: shown minimized and not activated.
        std::process::Command::new("cmd").args(["/c", "start", "", "/min", "explorer.exe"]).arg(&a).status().unwrap();
        let mut mine = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Some(w) = list().into_iter().find(|w| !before.contains(w)) {
                mine = Some(HWND(w as _));
                break;
            }
        }
        let w = mine.expect("no new File Explorer window");
        std::thread::sleep(std::time::Duration::from_millis(800));
        let r = super::explorer::navigate(w, &b);
        std::thread::sleep(std::time::Duration::from_millis(800));
        let at = super::explorer::front_tab(w).and_then(|t| unsafe { t.LocationURL() }.ok()).map(|u| u.to_string());
        unsafe { PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        println!("navigate: {r:?}, now at {at:?}");
        r.unwrap();
        assert!(at.unwrap_or_default().to_lowercase().ends_with("/b"));
    }

    #[test]
    #[ignore]
    fn sees_the_installed_alias() {
        let apps = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(r"Microsoft\WindowsApps");
        let alias = apps.join("fayewave.Looker-PhotoViewer_tp8spdf6gttjc").join("Looker.exe");
        assert!(std::fs::symlink_metadata(&alias).is_ok(), "{}", alias.display());
        assert!(std::fs::symlink_metadata(apps.join("no-such-app.exe")).is_err());
    }
}
