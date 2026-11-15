//! Files dragged in from other apps (Explorer, the desktop, a mail client's saved files, Looker's own drag out and
//! back): an OLE drop target, so a drag over the window gets what Looker's own row drags get:
//! the accent box on the folder a drop goes into (a folder row, a tab, a crumb, a sidebar folder, an archive's card),
//! the card under the pointer saying "Copy to …" / "Move to …", and Explorer's rules (Ctrl copies, Shift moves,
//! another drive copies). Over the list away from a folder row it goes into the folder showing; anywhere else
//! (the photo, the landing page) a drop opens what's dropped, as before.
//!
//! The drag is an ordinary `RowDrag` with `external` set, so the drawing and the drop's file work are the row
//! drag's. Moves are Looker's own (`fileops`, undoable), so the source is told it was an optimized move
//! (`CFSTR_PERFORMEDDROPEFFECT` = none) and deletes nothing. Only real files (`CF_HDROP`): virtual ones (an Outlook
//! attachment, a picture dragged from a browser) aren't taken yet.

use std::sync::atomic::Ordering;
use std::time::Instant;

use windows::Win32::Foundation::{HGLOBAL, POINTL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Ref, implement};

use super::explorer::{External, RowDrag};
use super::*;

/// Registers the window as a drop target (in place of `DragAcceptFiles`' WM_DROPFILES, which stays as the fallback).
pub(super) fn register(hwnd: HWND) {
    crate::clipboard::ole_init();
    let target: IDropTarget = DropTarget { hwnd: hwnd.0 as isize }.into();
    unsafe {
        if let Err(e) = RegisterDragDrop(hwnd, &target) {
            crate::trace::mark(format!("RegisterDragDrop failed: {e}"));
        }
    }
    if std::env::var_os("LOOKER_TEST_DROP").is_some() {
        TEST.with(|t| t.borrow_mut().0 = Some(target));
    }
}

/// Test hook: with `LOOKER_TEST_DROP=<path>|<path>...` set, posting `WM_TEST_DROP` drives the window's own drop
/// target with a shell data object for those paths, as a drag from Explorer would (a real drag needs the real
/// mouse). wparam's low word: 0 enters or moves to lparam's client point (DIPs), 1 drops there, 2 leaves; its
/// high word is the `MK_*` keys held (8 Ctrl, 4 Shift). The source allows copy, move and link.
pub const WM_TEST_DROP: u32 = WM_APP + 43;

thread_local! {
    /// The registered target and, while a test drag is over the window, its data object.
    static TEST: std::cell::RefCell<(Option<IDropTarget>, Option<IDataObject>)> = const { std::cell::RefCell::new((None, None)) };
}

/// `WM_TEST_DROP`, from the window procedure (outside `App::handle`: the target calls back into the app).
pub(super) unsafe fn test_drop(hwnd: HWND, wp: WPARAM, lp: LPARAM, scale: f32) {
    let Some(spec) = std::env::var_os("LOOKER_TEST_DROP") else { return };
    let (target, data) = TEST.with(|t| t.borrow().clone());
    let Some(target) = target else { return };
    let mut pt = POINT { x: ((lp.0 & 0xFFFF) as i16 as f32 * scale) as i32, y: (((lp.0 >> 16) & 0xFFFF) as i16 as f32 * scale) as i32 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }
    let pt = POINTL { x: pt.x, y: pt.y };
    let keys = MODIFIERKEYS_FLAGS(((wp.0 >> 16) & 0xFFFF) as u32);
    let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE | windows::Win32::System::Ole::DROPEFFECT_LINK;
    unsafe {
        match wp.0 & 0xFFFF {
            0 => match data {
                Some(_) => {
                    let _ = target.DragOver(keys, pt, &mut effect);
                }
                None => {
                    let paths: Vec<PathBuf> = spec.to_string_lossy().split('|').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                    let Some(d) = crate::clipboard::shell_data(&paths) else { return };
                    let _ = target.DragEnter(&d, keys, pt, &mut effect);
                    TEST.with(|t| t.borrow_mut().1 = Some(d));
                }
            },
            1 => {
                if let Some(d) = data {
                    let _ = target.Drop(&d, keys, pt, &mut effect);
                }
                TEST.with(|t| t.borrow_mut().1 = None);
            }
            _ => {
                let _ = target.DragLeave();
                TEST.with(|t| t.borrow_mut().1 = None);
            }
        }
    }
}

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: isize,
}

impl DropTarget {
    /// The window's app. OLE calls a drop target on the thread that registered it, the UI thread, as the window
    /// procedure is called.
    fn app(&self) -> Option<&mut App> {
        unsafe {
            let p = GetWindowLongPtrW(HWND(self.hwnd as _), GWLP_USERDATA) as *mut App;
            (!p.is_null()).then(|| &mut *p)
        }
    }

    fn dip(&self, app: &App, pt: &POINTL) -> (f32, f32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(HWND(self.hwnd as _), &mut p);
        }
        (p.x as f32 / app.scale(), p.y as f32 / app.scale())
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let allowed = unsafe { *effect };
        let paths = data.ok().map(|d| unsafe { hdrop_paths(d) }).unwrap_or_default();
        let mut e = DROPEFFECT_NONE;
        if let Some(app) = self.app() {
            let (x, y) = self.dip(app, pt);
            if !paths.is_empty() {
                e = app.drag_in_enter(paths, keys.0, allowed.0, x, y);
            }
        }
        unsafe { *effect = e };
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let mut e = DROPEFFECT_NONE;
        if let Some(app) = self.app() {
            let (x, y) = self.dip(app, pt);
            e = app.drag_in_over(keys.0, x, y);
        }
        unsafe { *effect = e };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if let Some(app) = self.app() {
            app.drag_in_leave();
        }
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let mut e = DROPEFFECT_NONE;
        let mut moved = false;
        if let Some(app) = self.app() {
            let (x, y) = self.dip(app, pt);
            (e, moved) = app.drag_in_drop(keys.0, x, y);
        }
        if moved {
            // An optimized move: Looker moved the files itself, so the source mustn't delete them.
            if let Ok(d) = data.ok() {
                unsafe { performed(d, DROPEFFECT_NONE) };
            }
        }
        unsafe { *effect = e };
        Ok(())
    }
}

/// The paths a data object carries as `CF_HDROP` (none for virtual files).
unsafe fn hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    let mut paths = Vec::new();
    unsafe {
        let Ok(mut med) = data.GetData(&fmt) else { return paths };
        let drop = HDROP(med.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(drop, i, Some(&mut buf));
            buf.truncate(len);
            paths.push(PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&buf)));
        }
        ReleaseStgMedium(&mut med);
    }
    paths
}

/// Tells the source what the drop did (`CFSTR_PERFORMEDDROPEFFECT`).
unsafe fn performed(data: &IDataObject, effect: DROPEFFECT) {
    unsafe {
        let cf = RegisterClipboardFormatW(w!("Performed DropEffect"));
        if cf == 0 {
            return;
        }
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, 4) else { return };
        let p = GlobalLock(mem) as *mut u32;
        if p.is_null() {
            return;
        }
        *p = effect.0;
        let _ = GlobalUnlock(mem);
        let fmt = FORMATETC { cfFormat: cf as u16, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let med = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: HGLOBAL(mem.0) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) };
        // Released by the data object on success (fRelease).
        let _ = data.SetData(&fmt, &med, true);
    }
}

impl App {
    fn drag_in_enter(&mut self, paths: Vec<PathBuf>, keys: u32, allowed: u32, x: f32, y: f32) -> DROPEFFECT {
        // Looker's own drag out come back: it may move (the drag out offers other apps copy and link only).
        let mine = crate::clipboard::DRAGGING_OUT.load(Ordering::Relaxed);
        let allowed = if mine { allowed | DROPEFFECT_MOVE.0 } else { allowed };
        self.explorer.row_drag = Some(RowDrag {
            start: (x, y),
            paths,
            active: true,
            target: None,
            target_rect: None,
            opened: Instant::now(),
            archive: None,
            into: None,
            external: Some(External { keys, allowed, mine }),
        });
        self.hide_tooltip();
        self.drag_in_over(keys, x, y)
    }

    fn drag_in_over(&mut self, keys: u32, x: f32, y: f32) -> DROPEFFECT {
        let Some(ext) = self.explorer.row_drag.as_mut().and_then(|d| d.external.as_mut()) else { return DROPEFFECT_NONE };
        ext.keys = keys;
        self.mouse = (x, y);
        self.explorer_row_drag(x, y);
        // Over the list away from a folder row (a file's row, the empty space): the folder showing.
        if self.explorer.row_drag.as_ref().is_some_and(|d| d.target.is_none()) {
            let over_list = matches!(self.hit(x, y), Some(Hit::ExplorerList | Hit::ExplorerCard | Hit::ExplorerRow(_)));
            if let (true, Some(folder)) = (over_list, self.explorer.folder()) {
                if let Some(d) = self.explorer.row_drag.as_mut() {
                    let all_here = d.paths.iter().all(|p| p.parent().is_some_and(|q| crate::explorer::same_path(q, &folder)));
                    let inside = d.paths.iter().any(|p| crate::explorer::within(&folder, p));
                    if !all_here && !inside {
                        d.target = Some(folder);
                        d.target_rect = None;
                    }
                }
            }
        }
        self.invalidate();
        self.drag_in_effect()
    }

    /// What a drop now would do, as the cursor shows it.
    fn drag_in_effect(&self) -> DROPEFFECT {
        let Some(d) = self.explorer.row_drag.as_ref() else { return DROPEFFECT_NONE };
        let Some(ext) = d.external else { return DROPEFFECT_NONE };
        match &d.target {
            Some(_) if d.into.is_some() => DROPEFFECT_COPY,
            Some(dest) => {
                let copy = self.drop_copies(&d.paths, dest);
                if copy && ext.allowed & DROPEFFECT_COPY.0 != 0 {
                    DROPEFFECT_COPY
                } else if !copy && ext.allowed & DROPEFFECT_MOVE.0 != 0 {
                    DROPEFFECT_MOVE
                } else {
                    DROPEFFECT_NONE
                }
            }
            // Nowhere to put them: a drop opens them (not Looker's own drag coming back).
            None if !ext.mine && self.dialog.is_none() => DROPEFFECT_COPY,
            None => DROPEFFECT_NONE,
        }
    }

    fn drag_in_leave(&mut self) {
        if self.explorer.row_drag.as_ref().is_some_and(|d| d.external.is_some()) {
            self.explorer.row_drag = None;
            self.invalidate();
        }
    }

    /// The drop: what the cursor said. Returns the effect for the source and whether Looker moved the files.
    fn drag_in_drop(&mut self, keys: u32, x: f32, y: f32) -> (DROPEFFECT, bool) {
        let effect = self.drag_in_over(keys, x, y);
        let Some(d) = self.explorer.row_drag.take() else { return (DROPEFFECT_NONE, false) };
        self.invalidate();
        if effect == DROPEFFECT_NONE {
            return (DROPEFFECT_NONE, false);
        }
        match (d.target, d.into) {
            (Some(_), Some(dir)) => {
                self.archive_drop_in(d.paths, dir);
                (DROPEFFECT_COPY, false)
            }
            (Some(dest), None) => {
                let copy = effect == DROPEFFECT_COPY;
                self.explorer_transfer(d.paths, dest, copy);
                if copy { (DROPEFFECT_COPY, false) } else { (DROPEFFECT_NONE, true) }
            }
            (None, _) => {
                self.dropped(d.paths);
                (DROPEFFECT_COPY, false)
            }
        }
    }

    /// A drag in from another app is over somewhere a drop opens it (the card says so).
    pub(super) fn drag_in_opens(&self) -> bool {
        self.explorer.row_drag.as_ref().is_some_and(|d| d.external.is_some() && d.target.is_none()) && self.drag_in_effect() == DROPEFFECT_COPY
    }

    /// The modifier keys of a drag in from another app, as OLE reports them (this thread's key state doesn't
    /// follow a drag another process runs): Ctrl and Shift.
    pub(super) fn drag_in_keys(&self) -> Option<(bool, bool)> {
        let e = self.explorer.row_drag.as_ref()?.external?;
        Some((e.keys & MK_CONTROL.0 != 0, e.keys & MK_SHIFT.0 != 0))
    }
}
