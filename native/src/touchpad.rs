//! Whether a wheel message comes from a touchpad or a mouse, for Settings > General's two scroll speeds.
//!  Windows says so for a precision touchpad's messages; where it doesn't, a turn that isn't whole notches is
//! a touchpad's, but only on a PC that has one: a free-spinning mouse wheel sends parts of a notch too.

use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::*;

/// A swipe's messages come closer together than this: one that happens to be a whole notch is still the touchpad's.
const SWIPE: Duration = Duration::from_millis(300);
/// How long a look at the PC's devices holds (a touchpad can be plugged in).
const LOOK: Duration = Duration::from_secs(20);

/// The wheel message being handled, of `delta`, is a touchpad's. `last`: when one last was.
pub fn sent_wheel(delta: f32, last: &mut Option<Instant>) -> bool {
    let mut source = INPUT_MESSAGE_SOURCE::default();
    let told = unsafe { GetCurrentInputMessageSource(&mut source) }.is_ok() && source.deviceType == IMDT_TOUCHPAD;
    let now = Instant::now();
    let swiping = last.is_some_and(|t| now.saturating_duration_since(t) < SWIPE);
    let pad = told || ((swiping || delta % 120.0 != 0.0) && present());
    *last = pad.then_some(now);
    pad
}

/// The PC has a precision touchpad.
fn present() -> bool {
    static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, has)) = *seen
        && at.elapsed() < LOOK
    {
        return has;
    }
    let has = std::env::var_os("LOOKER_TEST_TOUCHPAD").is_some() || look();
    *seen = Some((Instant::now(), has));
    has
}

fn look() -> bool {
    /// HID's Digitizers page, and Touch Pad on it.
    const DIGITIZERS: u16 = 0x0D;
    const TOUCH_PAD: u16 = 0x05;
    unsafe {
        let each = size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut n = 0u32;
        GetRawInputDeviceList(None, &mut n, each);
        let mut list = vec![RAWINPUTDEVICELIST::default(); n as usize];
        if list.is_empty() {
            return false;
        }
        let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut n, each);
        if got == u32::MAX {
            return false;
        }
        list.iter().take(got as usize).filter(|d| d.dwType == RIM_TYPEHID).any(|d| {
            let mut size = size_of::<RID_DEVICE_INFO>() as u32;
            let mut info = RID_DEVICE_INFO { cbSize: size, ..Default::default() };
            let read = GetRawInputDeviceInfoW(Some(d.hDevice), RIDI_DEVICEINFO, Some(&mut info as *mut _ as *mut _), &mut size);
            read != u32::MAX && read > 0 && info.Anonymous.hid.usUsagePage == DIGITIZERS && info.Anonymous.hid.usUsage == TOUCH_PAD
        })
    }
}
