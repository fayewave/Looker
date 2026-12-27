//! Whether the PC is being used, for work that can wait until it isn't.

use std::time::Duration;

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};

/// No key or mouse for `since`, nothing full screen (a game, a film, a presentation), and not on battery.
pub fn quiet(since: Duration) -> bool {
    if std::env::var_os("LOOKER_TEST_QUIET").is_some() {
        return true;
    }
    unsafe {
        let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if !GetLastInputInfo(&mut last).as_bool() || (GetTickCount().wrapping_sub(last.dwTime) as u128) < since.as_millis() {
            return false;
        }
        let full = SHQueryUserNotificationState().is_ok_and(|s| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&s));
        let mut power = SYSTEM_POWER_STATUS::default();
        let battery = GetSystemPowerStatus(&mut power).is_ok() && power.ACLineStatus == 0;
        !full && !battery
    }
}
