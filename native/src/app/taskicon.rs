//! An explorer window's icon follows the place showing, as File Explorer's does on the taskbar and in Alt+Tab:
//! a folder's or drive's own icon (Downloads' arrow, a cloud folder's logo), This PC's, the
//! Recycle Bin's; anywhere else (a collection, a search) and in Looker View windows, Looker's own. The pixels come
//! from `shell_icons` (looked up in the icon host, so other apps' icon handlers never load in Looker), made into
//! icons here once both sizes are in.

use super::*;
use crate::explorer::Place;
use crate::shell_icons::{self, Kind, Lookup};

/// The window icons set, and what for.
#[derive(Default)]
pub(super) struct TaskIcon {
    /// The place's icon applied (None: Looker's own, the class icon).
    shown: Option<Kind>,
    big: Option<HICON>,
    small: Option<HICON>,
    /// The Recycle Bin's pixels it was made from: they change as the bin fills and empties.
    bin: Option<[std::sync::Arc<shell_icons::Icon>; 2]>,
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
    /// Called as the title is: the window's icon to the place's, once its pixels are in (each arrival redraws).
    pub(super) fn sync_task_icon(&mut self) {
        let want = if self.view_only || !self.settings.taskbar_folder_icon { None } else { kind_of(self.explorer.place.as_ref()) };
        if want == self.task_icon.shown && (want != Some(shell_icons::bin_kind()) || self.bin_icon_kept()) {
            return;
        }
        let Some(kind) = want else {
            self.set_task_icons(None, None, None);
            return;
        };
        let (big_px, small_px) = unsafe { (GetSystemMetricsForDpi(SM_CXICON, self.dpi) as u32, GetSystemMetricsForDpi(SM_CXSMICON, self.dpi) as u32) };
        let (big, small) = (shell_icons::get(&kind, big_px), shell_icons::get(&kind, small_px));
        match (big, small) {
            (Lookup::Ready(b), Lookup::Ready(s)) => {
                let (hb, hs) = unsafe { (hicon(&b), hicon(&s)) };
                let bin = (kind == shell_icons::bin_kind()).then_some([b, s]);
                self.set_task_icons(Some(kind), hb, hs);
                self.task_icon.bin = bin;
            }
            // Windows has none: Looker's own.
            (Lookup::Missing, _) | (_, Lookup::Missing) => self.set_task_icons(Some(kind), None, None),
            // On its way (WM_SHELL_ICONS redraws, and this comes again).
            _ => {}
        }
    }

    /// Whether the window's Recycle Bin icon is still the one Windows has for it.
    fn bin_icon_kept(&self) -> bool {
        let Some(was) = &self.task_icon.bin else { return true };
        let px = unsafe { [GetSystemMetricsForDpi(SM_CXICON, self.dpi) as u32, GetSystemMetricsForDpi(SM_CXSMICON, self.dpi) as u32] };
        was.iter().zip(px).all(|(was, px)| match shell_icons::get(&shell_icons::bin_kind(), px) {
            Lookup::Ready(now) => std::sync::Arc::ptr_eq(&now, was),
            _ => true,
        })
    }

    fn set_task_icons(&mut self, kind: Option<Kind>, big: Option<HICON>, small: Option<HICON>) {
        unsafe {
            // A null icon puts the class's (Looker's) back.
            let lp = |i: Option<HICON>| LPARAM(i.map_or(0, |i| i.0 as isize));
            SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(lp(big)));
            SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(lp(small)));
        }
        // The old ones go once the window has the new.
        let old = std::mem::replace(&mut self.task_icon, TaskIcon { shown: kind, big, small, bin: None });
        drop(old);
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
