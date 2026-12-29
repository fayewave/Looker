//! Looker closing and opening again (Settings > About's Restart now, for the welcome set to show next).

use super::*;

/// Looker is closing to reopen (`restart_looker`): `run` starts it again once the last window is gone.
static REOPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Closing was called off (Cancel, or something couldn't be saved): the last window's close, whenever it comes, is just that.
pub(super) fn forget() {
    REOPEN.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// After the message loop: start Looker again if it closed to reopen. The new process finds no window and waits on
/// the single-instance mutex until this one has exited (instance.rs).
pub(crate) fn reopen_if_asked() {
    if !REOPEN.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    use windows::Win32::System::Threading::{CreateProcessW, GetStartupInfoW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW};
    let Ok(exe) = std::env::current_exe() else { return };
    use std::os::windows::ffi::OsStrExt;
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut cmd: Vec<u16> = format!("\"{}\"", String::from_utf16_lossy(&exe[..exe.len() - 1])).encode_utf16().chain([0]).collect();
    unsafe {
        // Shown as this launch was (hidden in a test run, so it never comes up in front).
        let mut own = STARTUPINFOW::default();
        GetStartupInfoW(&mut own);
        let mut si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        if own.dwFlags.contains(STARTF_USESHOWWINDOW) {
            si.dwFlags |= STARTF_USESHOWWINDOW;
            si.wShowWindow = own.wShowWindow;
        }
        let mut pi = PROCESS_INFORMATION::default();
        match CreateProcessW(PCWSTR(exe.as_ptr()), Some(windows::core::PWSTR(cmd.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, None, &si, &mut pi) {
            Ok(()) => {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            Err(e) => crate::trace::mark(format!("reopening Looker failed: {e}")),
        }
    }
}

impl App {
    /// Closes every window (each as ever: settings saved, unsaved text asked about); `run` starts Looker again after
    /// the last.
    pub(super) fn restart_looker(&mut self) {
        REOPEN.store(true, std::sync::atomic::Ordering::SeqCst);
        // Still the foreground app now: let the new process take the foreground when it opens (not in a test run).
        if std::env::var_os("LOOKER_NEW_INSTANCE").is_none() {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
        }
        multi::post_all(WM_CLOSE);
    }
}
