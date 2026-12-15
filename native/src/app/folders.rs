//! Settings > Explorer > "Open folders in Looker": the switch for `crate::folderhandler`. The registry work runs on
//! a thread (a few `reg.exe` runs); the switch shows the new state at once and goes back if Windows refused it.

use super::*;

/// The change is done: wparam 1 if it worked, lparam 1 if it was switching on.
pub const WM_FOLDER_HANDLER: u32 = WM_APP + 44;

impl App {
    pub(super) fn open_folders_on(&mut self) -> bool {
        *self.open_folders.get_or_insert_with(crate::folderhandler::enabled)
    }

    pub(super) fn toggle_open_folders(&mut self) {
        let on = !self.open_folders_on();
        self.open_folders = Some(on);
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("folder-handler".into()).spawn(move || {
            let ok = crate::folderhandler::set(on).is_ok();
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_FOLDER_HANDLER, WPARAM(ok as usize), LPARAM(on as isize));
            }
        });
        self.invalidate();
    }

    pub(super) fn on_open_folders_set(&mut self, ok: bool, on: bool) {
        self.open_folders = Some(crate::folderhandler::enabled());
        // The welcome's switch: its own line says how it went.
        if self.welcome_folders_set(ok) {
            return;
        }
        let text = match (ok, on) {
            (true, true) => "Folders and Win+E now open in Looker",
            (true, false) => "Folders open in File Explorer again",
            (false, _) => "Windows didn't let Looker change how folders open",
        };
        self.show_toast(text, false);
        self.invalidate();
    }
}
