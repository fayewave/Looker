//! An explorer window's icon follows the place showing, as File Explorer's does on the taskbar and in Alt+Tab:
//! a folder's or drive's own icon (Downloads' arrow, a cloud folder's logo), This PC's, the
//! Recycle Bin's; anywhere else (a collection, a search) and in Looker View windows, Looker's own, white on a dark
//! taskbar and black on a light one, or the one picked in Settings > Appearance. The pixels come from `shell_icons` (looked up in the icon host, so other apps' icon handlers never load in Looker), made into
//! icons here once both sizes are in.

use super::*;
use crate::explorer::Place;
use crate::shell_icons::{self, Kind, Lookup};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Whether the taskbar is light now, and whether the window class got the black icons.
static LIGHT: AtomicBool = AtomicBool::new(false);
static CLASS_BLACK: AtomicBool = AtomicBool::new(false);
/// The scale (DPI) the class's icons were made for.
static CLASS_DPI: AtomicU32 = AtomicU32::new(0);

/// Looker's own icon at `px`, black or white.
fn own_icon(px: i32, black: bool) -> Option<HICON> {
    let icon = load_icon(APP_ICON, px)?;
    if black { unsafe { blackened(icon) } } else { Some(icon) }
}

/// The window classes' icons (big, small), for the taskbar and the settings as they are when Looker starts.
pub(super) fn class_icons(dpi: u32, setting: settings::TaskbarIcon) -> (HICON, HICON) {
    let light = crate::theme::taskbar_light();
    let black = setting.black(light);
    LIGHT.store(light, Ordering::Relaxed);
    CLASS_BLACK.store(black, Ordering::Relaxed);
    CLASS_DPI.store(dpi, Ordering::Relaxed);
    let at = |m| own_icon(unsafe { GetSystemMetricsForDpi(m, dpi) }, black).unwrap_or_default();
    (at(SM_CXICON), at(SM_CXSMICON))
}

/// The window icons set, and what for.
pub(super) struct TaskIcon {
    /// Whether Looker's own was the black one as they were set.
    black: bool,
    /// The place's icon applied (None: Looker's own, the class icon).
    shown: Option<Kind>,
    big: Option<HICON>,
    small: Option<HICON>,
    /// The scale (DPI) they were made for.
    dpi: u32,
    /// The pixels the place's was made from: they change as the bin fills and empties, a folder is given another icon, or
    /// the window goes to a screen with another scale.
    from: Option<[std::sync::Arc<shell_icons::Icon>; 2]>,
}

impl Default for TaskIcon {
    fn default() -> Self {
        TaskIcon { black: CLASS_BLACK.load(Ordering::Relaxed), shown: None, big: None, small: None, dpi: CLASS_DPI.load(Ordering::Relaxed), from: None }
    }
}

impl Drop for TaskIcon {
    fn drop(&mut self) {
        unsafe {
            for i in [self.big.take(), self.small.take()].into_iter().flatten() {
                let _ = DestroyIcon(i);
            }
        }
    }
}

/// The icon a place's window has (None: Looker's own).
fn kind_of(place: Option<&Place>) -> Option<Kind> {
    match place? {
        Place::Folder(f) => Some(Kind::Path(f.clone())),
        Place::Computer => Some(Kind::Computer),
        Place::RecycleBin => Some(shell_icons::bin_kind()),
        // A phone or camera: the device's own (its folders' parsing names don't parse alone).
        Place::Shell(chain) => chain.first().map(|(p, _)| Kind::Shell(p.clone())),
        Place::Collection(_) | Place::Search(..) => None,
    }
}

impl App {
    /// Windows' colours changed: Looker's own icon to the other colour if the taskbar went light or dark.
    pub(super) fn taskbar_colour_changed(&mut self) {
        LIGHT.store(crate::theme::taskbar_light(), Ordering::Relaxed);
        self.sync_task_icon();
    }

    /// Whether Looker's own icon is the black one now.
    fn icon_black(&self) -> bool {
        self.settings.taskbar_icon.black(LIGHT.load(Ordering::Relaxed))
    }

    /// Called as the title is: the window's icon to the place's, once its pixels are in (each arrival redraws).
    pub(super) fn sync_task_icon(&mut self) {
        let want = if self.view_only || !self.settings.taskbar_folder_icon { None } else { kind_of(self.explorer.place.as_ref()) };
        let own = self.task_icon.from.is_none();
        if want == self.task_icon.shown && self.task_icon.black == self.icon_black() && !(own && self.task_icon.dpi != self.dpi) && self.place_icon_kept() {
            return;
        }
        let Some(kind) = want else {
            self.set_own_icons(None);
            return;
        };
        let (big_px, small_px) = unsafe { (GetSystemMetricsForDpi(SM_CXICON, self.dpi) as u32, GetSystemMetricsForDpi(SM_CXSMICON, self.dpi) as u32) };
        let (big, small) = (shell_icons::get(&kind, big_px), shell_icons::get(&kind, small_px));
        match (big, small) {
            (Lookup::Ready(b), Lookup::Ready(s)) => {
                let (hb, hs) = unsafe { (hicon(&b), hicon(&s)) };
                self.set_task_icons(Some(kind), hb, hs);
                self.task_icon.from = Some([b, s]);
            }
            // Windows has none: Looker's own.
            (Lookup::Missing, _) | (_, Lookup::Missing) => self.set_own_icons(Some(kind)),
            // On its way (WM_SHELL_ICONS redraws, and this comes again).
            _ => {}
        }
    }

    /// Whether the window's icon is still the one Windows has for the place, at this scale.
    fn place_icon_kept(&self) -> bool {
        let Some(kind) = &self.task_icon.shown else { return true };
        let px = unsafe { [GetSystemMetricsForDpi(SM_CXICON, self.dpi) as u32, GetSystemMetricsForDpi(SM_CXSMICON, self.dpi) as u32] };
        let now = px.map(|px| match shell_icons::get(kind, px) {
            Lookup::Ready(i) => Some(i),
            _ => None,
        });
        // (Changed once both sizes are in.)
        let [Some(big), Some(small)] = now else { return true };
        self.task_icon.from.as_ref().is_some_and(|[b, s]| std::sync::Arc::ptr_eq(&big, b) && std::sync::Arc::ptr_eq(&small, s))
    }

    /// Looker's own icon: the class's, or one made here when its colour has changed since Looker started.
    fn set_own_icons(&mut self, kind: Option<Kind>) {
        let black = self.icon_black();
        if black == CLASS_BLACK.load(Ordering::Relaxed) && self.dpi == CLASS_DPI.load(Ordering::Relaxed) {
            return self.set_task_icons(kind, None, None);
        }
        let at = |m| own_icon(unsafe { GetSystemMetricsForDpi(m, self.dpi) }, black);
        let (big, small) = (at(SM_CXICON), at(SM_CXSMICON));
        self.set_task_icons(kind, big, small);
    }

    fn set_task_icons(&mut self, kind: Option<Kind>, big: Option<HICON>, small: Option<HICON>) {
        unsafe {
            // A null icon puts the class's (Looker's) back.
            let lp = |i: Option<HICON>| LPARAM(i.map_or(0, |i| i.0 as isize));
            SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(lp(big)));
            SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(lp(small)));
        }
        // The old ones go once the window has the new.
        let black = self.icon_black();
        let old = std::mem::replace(&mut self.task_icon, TaskIcon { black, shown: kind, big, small, dpi: self.dpi, from: None });
        drop(old);
    }
}

/// The icon with every pixel black and as see-through as it was. Takes `icon`, which is gone afterwards.
unsafe fn blackened(icon: HICON) -> Option<HICON> {
    unsafe {
        let mut info = ICONINFO::default();
        let got = GetIconInfo(icon, &mut info);
        let _ = DestroyIcon(icon);
        got.ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(info.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut BITMAP as _));
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let read = GetDIBits(dc, info.hbmColor, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        for p in px.chunks_exact_mut(4) {
            p[..3].fill(0);
        }
        let wrote = read == h && SetDIBits(Some(dc), info.hbmColor, 0, h as u32, px.as_ptr() as _, &bmi, DIB_RGB_COLORS) == h;
        let _ = DeleteDC(dc);
        let made = if wrote { CreateIconIndirect(&info).ok() } else { None };
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        made
    }
}

/// An icon from premultiplied BGRA pixels (icons take straight alpha).
unsafe fn hicon(icon: &shell_icons::Icon) -> Option<HICON> {
    let (w, h) = (icon.w as i32, icon.h as i32);
    if w <= 0 || h <= 0 || icon.bgra.len() < (w * h * 4) as usize {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    unsafe {
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let out = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        for (o, p) in out.chunks_exact_mut(4).zip(icon.bgra.chunks_exact(4)) {
            let a = p[3] as u32;
            if a == 0 {
                o.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
                o.copy_from_slice(&[un(p[0]), un(p[1]), un(p[2]), p[3]]);
            }
        }
        let zeros = vec![0u8; (((w + 15) / 16) * 2 * h) as usize];
        let mask = CreateBitmap(w, h, 1, 1, Some(zeros.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let made = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The icon's straight BGRA pixels.
    fn pixels(icon: HICON, px: i32) -> Vec<u8> {
        unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(icon, &mut info).unwrap();
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: px, biHeight: -px, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
                ..Default::default()
            };
            let mut out = vec![0u8; (px * px * 4) as usize];
            let dc = CreateCompatibleDC(None);
            assert_eq!(GetDIBits(dc, info.hbmColor, 0, px as u32, Some(out.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS), px);
            let _ = DeleteDC(dc);
            out
        }
    }

    #[test]
    fn own_icon_is_black_on_a_light_taskbar() {
        for px in [16, 20, 32, 40, 48, 64] {
            let white = pixels(own_icon(px, false).unwrap(), px);
            let black = pixels(own_icon(px, true).unwrap(), px);
            // (Sizes the .ico has no frame for are scaled, a shade off pure white.)
            let solid = |p: &[u8], c: u8| p.chunks_exact(4).filter(|p| p[3] > 230 && p[..3].iter().all(|&v| v.abs_diff(c) < 8)).count();
            assert!(solid(&white, 255) > 20, "{px}: white, {} pixels", solid(&white, 255));
            assert!(white.chunks_exact(4).zip(black.chunks_exact(4)).all(|(w, b)| w[3] == b[3] && b[..3] == [0; 3]), "{px}: the same edges");
        }
    }
}
