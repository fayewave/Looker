//! The screen stays on while a slideshow runs or a video plays: Windows is asked for it, and told when that's over. The
//! request is the process's; each window says whether it needs it, looked at with every frame and, as frames stop when a
//! window is covered, every `LOOK_MS`.

use std::cell::RefCell;

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Power::{PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerSetRequest};
use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use windows::core::PWSTR;

use super::App;

pub(super) const TIMER_AWAKE: usize = 63;
const LOOK_MS: u32 = 5000;

#[derive(Default)]
struct Awake {
    /// The windows that need the screen (they share a thread).
    windows: Vec<isize>,
    request: Option<HANDLE>,
}

thread_local! {
    static AWAKE: RefCell<Awake> = RefCell::new(Awake::default());
}

/// Window `hwnd` needs the screen on, or not any more. True when that changed.
fn want(hwnd: HWND, on: bool) -> bool {
    AWAKE.with_borrow_mut(|a| {
        let h = hwnd.0 as isize;
        if a.windows.contains(&h) == on {
            return false;
        }
        let before = a.windows.is_empty();
        if on { a.windows.push(h) } else { a.windows.retain(|&w| w != h) }
        if before == a.windows.is_empty() {
            return true;
        }
        if a.request.is_none() {
            let mut why: Vec<u16> = "Playing a video or slideshow\0".encode_utf16().collect();
            let context = REASON_CONTEXT { Version: POWER_REQUEST_CONTEXT_VERSION, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(why.as_mut_ptr()) } };
            a.request = unsafe { PowerCreateRequest(&context) }.ok();
        }
        if let Some(r) = a.request {
            unsafe {
                let _ = if on { PowerSetRequest(r, PowerRequestDisplayRequired) } else { PowerClearRequest(r, PowerRequestDisplayRequired) };
            }
            crate::trace::mark(format!("screen kept on: {on}"));
        }
        true
    })
}

/// The window is going.
pub(super) fn forget(hwnd: HWND) {
    want(hwnd, false);
}

impl App {
    /// After a frame, and on the timer.
    pub(super) fn sync_awake(&self) {
        let on = (self.slideshow.running && !self.slideshow.paused) || self.video.as_ref().is_some_and(|v| v.film_playing()) || self.dual.as_ref().is_some_and(|d| d.bands.iter().any(|b| b.preview.film_playing()));
        if want(self.hwnd, on) {
            unsafe {
                if on {
                    SetTimer(Some(self.hwnd), TIMER_AWAKE, LOOK_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_AWAKE);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asked_for_once_and_let_go() {
        let (a, b) = (HWND(1 as _), HWND(2 as _));
        assert!(want(a, true) && !want(a, true) && want(b, true));
        assert!(AWAKE.with_borrow(|w| w.request.is_some()));
        assert!(want(a, false) && !want(a, false));
        assert!(AWAKE.with_borrow(|w| w.windows == [2]));
        assert!(want(b, false));
    }
}
