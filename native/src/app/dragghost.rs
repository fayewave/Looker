//! A dragged tab's card once it's past its window's edge (it stopped at the edge, so nothing showed the
//! tab was still held): a small window of its own that follows the pointer over everything, never takes the mouse and is
//! gone with the drag. Inside its window the card is drawn there (`panes::draw_tab_drop`).
//!
//! It holds still inside itself (the card always at `ROOM` from its corner) and moves whole, so an old picture is never
//! seen in the wrong place. Drawn in the source window's frame, on its device, as the menus' popup is.

use super::*;

/// Room round the card for its shadow, and the most a card takes (DIPs).
const ROOM: f32 = 18.0;
const MOST: (f32, f32) = (340.0, 46.0);

pub(super) struct DragGhost {
    pub hwnd: HWND,
    surface: Option<gfx::Surface>,
    /// Pixels: x, y, width, height.
    placed: (i32, i32, i32, i32),
    shown: bool,
    /// Drawn this frame: present after the frame ends.
    drawn: bool,
}

impl DragGhost {
    /// Its picture was on the device just lost: made again when next drawn.
    pub(super) fn device_lost(&mut self) {
        self.surface = None;
    }
}

unsafe extern "system" fn ghost_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn create(owner: HWND) -> Option<HWND> {
    let class = w!("LookerDragGhost");
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        static DONE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let ok = *DONE.get_or_init(|| {
            let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(ghost_proc), hInstance: module.into(), lpszClassName: class, ..Default::default() };
            RegisterClassExW(&wc) != 0
        });
        if !ok {
            return None;
        }
        let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let hwnd = CreateWindowExW(ex, class, w!(""), WS_POPUP, 0, 0, 1, 1, Some(owner), None, Some(module.into()), None).ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        Some(hwnd)
    }
}

impl App {
    /// Draws the card (`draw`, told where) in the ghost, over `at` (client DIPs). False when it couldn't go there.
    pub(super) fn draw_ghost(&mut self, g: &Gfx, at: D2D_RECT_F, draw: impl FnOnce(D2D_RECT_F)) -> bool {
        if self.drag_ghost.is_none() {
            let Some(hwnd) = create(self.hwnd) else { return false };
            self.drag_ghost = Some(DragGhost { hwnd, surface: None, placed: (0, 0, 0, 0), shown: false, drawn: false });
        }
        let (s, owner) = (self.scale(), self.hwnd);
        let Some(p) = self.drag_ghost.as_mut() else { return false };
        let (w, h) = (((MOST.0 + ROOM * 2.0) * s).ceil() as i32, ((MOST.1 + ROOM * 2.0) * s).ceil() as i32);
        let made = (|| {
            if p.surface.as_ref().is_none_or(|sf| !g.owns(sf)) {
                p.surface = Some(g.surface(p.hwnd, w as u32, h as u32).ok()?);
            } else if let Some(sf) = p.surface.as_mut() {
                g.resize_surface(sf, w as u32, h as u32).ok()?;
            }
            let size = ((at.right - at.left).min(MOST.0), (at.bottom - at.top).min(MOST.1));
            g.draw_on(p.surface.as_mut()?, (0.0, 0.0), None, || draw(rect(ROOM, ROOM, size.0, size.1))).ok()
        })();
        if made.is_none() {
            return false;
        }
        p.drawn = true;
        unsafe {
            let mut o = POINT { x: ((at.left - ROOM) * s).round() as i32, y: ((at.top - ROOM) * s).round() as i32 };
            let _ = ClientToScreen(owner, &mut o);
            let placed = (o.x, o.y, w, h);
            if p.placed != placed || !p.shown {
                // Over every window; a test run's just above its own, so it stays behind everything.
                let after = if multi::test_run() { GetWindow(owner, GW_HWNDPREV).ok().filter(|h| *h != p.hwnd).unwrap_or(HWND_TOP) } else { HWND_TOPMOST };
                let _ = SetWindowPos(p.hwnd, Some(after), placed.0, placed.1, placed.2, placed.3, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                p.placed = placed;
                p.shown = true;
            }
        }
        true
    }

    /// After the frame: shows what was drawn on it.
    pub(super) fn present_ghost(&mut self, g: &Gfx) {
        if let Some(p) = self.drag_ghost.as_mut()
            && std::mem::take(&mut p.drawn)
            && let Some(s) = &mut p.surface
        {
            let _ = g.present_surface(s);
        }
    }

    pub(super) fn hide_ghost(&mut self) {
        if let Some(p) = self.drag_ghost.as_mut().filter(|p| p.shown) {
            unsafe {
                let _ = ShowWindow(p.hwnd, SW_HIDE);
            }
            p.shown = false;
        }
    }
}
