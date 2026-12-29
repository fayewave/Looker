//! Single instance: a second launch (a double-clicked photo while Looker is open) hands its file to the
//! running Looker (its window in front), brings that window to the front and exits, so there is only ever one
//! Looker process; Win+E or a launch with nothing to open asks it for a new window (app/multi.rs). Runs first
//! in `main`, before any decode starts: a named mutex costs microseconds, and only the losing launch looks
//! for the window.
//!
//! `LOOKER_NEW_INSTANCE=1` in the environment opts out (the test driver uses it so a test window never
//! lands in the user's own).

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, IsIconic, SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, WM_COPYDATA,
};
use windows::core::w;

/// `COPYDATASTRUCT::dwData` of an "open this" hand-over ("LOOK"); the payload is the UTF-16 path, empty
/// for a launch without one (which only activates the window).
pub const COPYDATA_OPEN: usize = 0x4C4F_4F4B;
/// A launch as the file manager ("LOKD", `folderhandler.rs`): the folder, empty for Win+E.
pub const COPYDATA_FOLDER: usize = 0x4C4F_4B44;

/// What a launch asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Launch {
    /// A file (or nothing: `File(None)`), as always.
    File(Option<PathBuf>),
    /// `--folder <path>`: a folder or drive opened in Windows with "Open folders in Looker" on.
    Folder(PathBuf),
    /// `--explorer`: Win+E with it on.
    Explorer,
}

/// The command line's launch.
pub fn launch() -> Launch {
    launch_of(std::env::args_os().skip(1))
}

fn launch_of(mut args: impl Iterator<Item = std::ffi::OsString>) -> Launch {
    match args.next() {
        Some(a) if a == "--explorer" => Launch::Explorer,
        Some(a) if a == "--folder" => args.next().map_or(Launch::Explorer, |p| Launch::Folder(folder_arg(&p))),
        None => Launch::File(None),
        Some(a) => {
            // In full: typed in a terminal, it's from the folder that's in, which the running Looker isn't.
            let p = folder_arg(&a);
            let p = std::path::absolute(&p).unwrap_or(p);
            if crate::reach::is_dir(&p) == Some(true) {
                return Launch::Folder(p);
            }
            // (One on a share that doesn't answer yet opens, and says so itself.)
            Launch::File(Some(p).filter(|p| crate::reach::ask(p, std::path::Path::is_file) != Some(false)))
        }
    }
}

/// A folder argument as Windows passes it: `"%1"` for a drive is `"C:\"`, whose backslash escapes the closing quote,
/// so it arrives as `C:"`.
fn folder_arg(a: &std::ffi::OsStr) -> PathBuf {
    let s = a.to_string_lossy();
    let s = s.trim_end_matches('"');
    let s = if s.len() == 2 && s.ends_with(':') { format!("{s}\\") } else { s.to_string() };
    PathBuf::from(s)
}

/// True when this process should go on and be Looker; false when the running one took the launch.
pub fn claim_or_forward(launch: &Launch) -> bool {
    if std::env::var_os("LOOKER_NEW_INSTANCE").is_some() {
        return true;
    }
    // The instance owns the mutex (on the main thread, which lives as long as the process), so a later
    // launch can wait on it: it is released, abandoned, the moment that process is gone.
    let mutex = unsafe {
        let Ok(mutex) = CreateMutexW(None, true, w!("Local\\Looker.Native.Instance")) else { return true };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true; // never closed: held for the life of the process
        }
        mutex
    };
    let (kind, path) = match launch {
        Launch::File(p) => (COPYDATA_OPEN, p.as_deref()),
        Launch::Folder(p) => (COPYDATA_FOLDER, Some(p.as_path())),
        Launch::Explorer => (COPYDATA_FOLDER, None),
    };
    let mut payload: Vec<u16> = path
        .and_then(|p| std::path::absolute(p).ok())
        .map(|p| p.as_os_str().encode_wide().collect())
        .unwrap_or_default();
    payload.push(0);
    // The first instance may still be starting: give its window a few seconds to appear and take messages.
    // Or it may be on its way out (window gone, process not yet): then the wait on the mutex ends as soon as
    // it has exited and this launch is the app at once. (Sleeping instead cost 3 s whenever a photo was
    // opened just as Looker was closing: the mutex was looked at once, the window never came.)
    let start = std::time::Instant::now();
    let (mut no_window, mut refused) = (0, 0);
    // A deadline, not a count: the wait's 50 ms rounds up to the system timer's 15.6 ms ticks.
    // (Longer for one whose window is there but busy: a second Looker would open beside it.)
    while start.elapsed() < std::time::Duration::from_secs(if refused > 0 { 15 } else { 3 }) {
        match forward(kind, &payload) {
            Forward::Taken => return false,
            Forward::NoWindow => no_window += 1,
            Forward::Refused => refused += 1,
        }
        let waited = unsafe { WaitForSingleObject(mutex, 50) };
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            crate::trace::mark(format!(
                "instance: the previous one exited after {} ms (no window {no_window}, refused {refused})",
                start.elapsed().as_millis()
            ));
            return true; // the mutex is ours now, never released
        }
    }
    // It never answered and never exited (hung, or very slow): be the app instead of dropping the launch.
    crate::trace::mark(format!("instance: gave up on the running one (no window {no_window}, refused {refused})"));
    true
}

enum Forward {
    Taken,
    NoWindow,
    /// The window is there but didn't take it: hung, busy past the timeout, or its app not attached yet.
    Refused,
}

fn forward(kind: usize, payload: &[u16]) -> Forward {
    unsafe {
        let Ok(hwnd) = FindWindowW(w!("LookerWindow"), None) else { return Forward::NoWindow };
        if hwnd.is_invalid() {
            return Forward::NoWindow;
        }
        // This process is the one the user just launched: Looker may take the foreground (a new window, multi.rs).
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let cds = COPYDATASTRUCT { dwData: kind, cbData: (payload.len() * 2) as u32, lpData: payload.as_ptr() as _ };
        let mut answer = 0usize;
        let sent = SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut answer));
        // 1 = taken; 2 = taken, and a new window opens for it (app/multi.rs); 0 = the window exists but its app
        // isn't attached yet.
        if sent.0 == 0 || (answer != 1 && answer != 2) {
            return Forward::Refused;
        }
        if answer == 2 {
            return Forward::Taken; // the new window comes forward itself (the foreground was allowed before sending)
        }
        // This process is the one the user just launched, so it may hand the foreground over.
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        Forward::Taken
    }
}

/// The launch in a hand-over, if it is one (`None` = not ours).
pub fn received(cds: &COPYDATASTRUCT) -> Option<Launch> {
    if (cds.dwData != COPYDATA_OPEN && cds.dwData != COPYDATA_FOLDER) || cds.lpData.is_null() {
        return None;
    }
    let units = unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) };
    let units = units.split(|&u| u == 0).next().unwrap_or(&[]);
    let path = (!units.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_wide(units)));
    Some(match (cds.dwData, path) {
        (COPYDATA_FOLDER, Some(p)) => Launch::Folder(p),
        (COPYDATA_FOLDER, None) => Launch::Explorer,
        (_, p) => Launch::File(p),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_typed_in_a_terminal_are_from_its_folder() {
        let launch = |a: &[&str]| launch_of(a.iter().map(std::ffi::OsString::from).collect::<Vec<_>>().into_iter());
        let here = std::env::current_dir().unwrap();
        assert_eq!(launch(&["Cargo.toml"]), Launch::File(Some(here.join("Cargo.toml"))));
        assert_eq!(launch(&["src"]), Launch::Folder(here.join("src")));
        assert_eq!(launch(&["."]), Launch::Folder(here));
        assert_eq!(launch(&["no such file.jpg"]), Launch::File(None));
        assert_eq!(launch(&[]), Launch::File(None));
        assert_eq!(launch(&["--explorer"]), Launch::Explorer);
        assert_eq!(launch(&["--folder", "C:\""]), Launch::Folder(PathBuf::from("C:\\")));
    }
}
