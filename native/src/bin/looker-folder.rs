//! The folder verbs' command while "Open folders in Looker" is on (`folderhandler.rs`): `looker-folder.exe
//! "<Looker's alias>" --folder "<path>"` (or `--explorer`, Win+E). It lives outside the package
//! (`%LOCALAPPDATA%\Programs\Looker`), so it outlives an uninstall: Looker still there, it hands over at once; Looker
//! uninstalled, it switches the setting off (File Explorer is the folder handler again, for good) and opens the folder in
//! File Explorer, so folders never stop opening. While Looker is only being updated, the setting stays. No window of its
//! own.

#![windows_subsystem = "windows"]

#[allow(dead_code)]
#[path = "../folderhandler.rs"]
mod folderhandler;

#[path = "../explorerwin.rs"]
#[allow(dead_code)]
mod explorerwin;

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

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};

fn main() {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return;
    }
    let looker = PathBuf::from(args.remove(0));
    let folder = args.first().is_some_and(|a| a == "--folder").then(|| args.get(1)).flatten().map(|a| folderhandler::folder_arg(a));
    if let Some(p) = &folder {
        args[1] = p.clone().into_os_string();
        // From inside File Explorer (a folder double-clicked in one of its windows, which then has the foreground), File
        // Explorer keeps it: that window's tab goes there, as if Looker weren't the handler ("if I'm in
        // Explorer, I want to be"). The desktop, other apps and Win+E still open Looker.
        if stay_in_explorer(p) {
            return;
        }
    }
    if hand_over(&looker, &args) == Handed::Uninstalled {
        let _ = folderhandler::set(false);
    }
    // (`explore` is File Explorer's whoever the handler is.)
}

#[derive(PartialEq, Debug)]
enum Handed {
    Looker,
    /// File Explorer has it instead: Looker isn't starting (an update that takes long).
    Explorer,
    Uninstalled,
}

/// Starts Looker, tried for some seconds: an update takes its alias away, or starts of it fail, for a moment. It's only
/// uninstalled when Windows has no such package either, twice.
fn hand_over(looker: &Path, args: &[std::ffi::OsString]) -> Handed {
    let since = Instant::now();
    let mut gone = 0;
    let mut out = Handed::Explorer;
    while since.elapsed() < Duration::from_secs(8) {
        // An app alias is a reparse point that can't be followed as a file: ask about the link itself.
        let there = std::fs::symlink_metadata(looker).is_ok();
        if there && Command::new(looker).args(args).spawn().is_ok() {
            return Handed::Looker;
        }
        gone = if !there && !installed(looker) { gone + 1 } else { 0 };
        if gone > 3 {
            out = Handed::Uninstalled;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    explorerwin::open(args.first().filter(|a| *a == "--folder").and(args.get(1)).map(Path::new));
    out
}

/// Whether Windows still has the package an alias (`...\WindowsApps\<family>\Looker.exe`) belongs to.
fn installed(alias: &Path) -> bool {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    let Some(family) = alias.parent().and_then(Path::file_name).filter(|f| f.to_string_lossy().contains('_')) else { return false };
    let (mut n, mut len) = (0, 0);
    let r = unsafe { windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily(&windows::core::HSTRING::from(family), &mut n, None, &mut len, None) };
    r == ERROR_INSUFFICIENT_BUFFER || n > 0
}

/// The File Explorer window in front shows `path` in its tab in front. False when the foreground isn't File Explorer or it
/// wouldn't (Looker then has it). The second of several folders opened together has a window of its own, as they do
/// without Looker: all in the one tab, only the last was left.
fn stay_in_explorer(path: &Path) -> bool {
    let top = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    if !explorerwin::is_explorer(top) {
        log(&format!("{}: Looker", path.display()));
        return false;
    }
    let done = if first_of_several() { explorerwin::navigate(top, path).map_err(|e| e.to_string()) } else { explorerwin::open(Some(path)).then_some(()).ok_or("no new window".to_string()) };
    // One line a time it runs, to see why a folder went where it did: `%TEMP%\looker-folder.log` (kept short).
    log(&format!("{} from File Explorer: {}", path.display(), match &done {
        Ok(()) => "File Explorer".to_string(),
        Err(e) => format!("Looker (File Explorer refused: {e})"),
    }));
    done.is_ok()
}

/// Whether no other folder was sent to File Explorer in the last moment (each folder is a process of its own).
fn first_of_several() -> bool {
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    let Some(note) = std::env::var_os("TEMP").map(|t| PathBuf::from(t).join("looker-folder.last")) else { return true };
    unsafe {
        let turn = CreateMutexW(None, false, windows::core::w!("Local\\Looker.Folder.Turn"));
        if let Ok(m) = &turn {
            WaitForSingleObject(*m, 1000);
        }
        let last = std::fs::metadata(&note).and_then(|m| m.modified()).ok();
        let _ = std::fs::write(&note, "x");
        if let Ok(m) = &turn {
            let _ = ReleaseMutex(*m);
        }
        last.and_then(|t| t.elapsed().ok()).is_none_or(|e| e > Duration::from_millis(700))
    }
}

fn log(line: &str) {
    let Some(path) = std::env::var_os("TEMP").map(|t| PathBuf::from(t).join("looker-folder.log")) else { return };
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let keep: Vec<&str> = old.lines().rev().take(49).collect();
    let mut text: String = keep.into_iter().rev().map(|l| format!("{l}\n")).collect();
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    text.push_str(&format!("{secs} {line}\n"));
    let _ = std::fs::write(&path, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An alias whose package Windows doesn't have is an uninstall; any other missing one isn't.
    #[test]
    fn knows_an_uninstall() {
        assert!(!installed(Path::new(r"C:\x\WindowsApps\Looker.Nothing_abcdefghjkmnp\Looker.exe")));
        assert!(!installed(Path::new(r"C:\x\WindowsApps\Looker.exe")));
        // (A package every Windows has.)
        assert!(installed(Path::new(r"C:\x\WindowsApps\Microsoft.WindowsStore_8wekyb3d8bbwe\Looker.exe")));
    }

    /// The installed Looker's alias (a reparse point that can't be opened as a file) counts as there. Needs Looker
    /// installed: `cargo test --profile fast --bin looker-folder -- --ignored`.
    #[test]
    #[ignore]
    fn sees_the_installed_alias() {
        let apps = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(r"Microsoft\WindowsApps");
        let alias = apps.join("fayewave.Looker-PhotoViewer_tp8spdf6gttjc").join("Looker.exe");
        assert!(std::fs::symlink_metadata(&alias).is_ok() && installed(&alias), "{}", alias.display());
        assert!(std::fs::symlink_metadata(apps.join("no-such-app.exe")).is_err());
    }
}
