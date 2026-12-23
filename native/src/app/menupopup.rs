//! Menus in a window of their own (drawn in Looker's window they couldn't reach past its edges).
//!
//! The menus stay where they always were in the code: laid out, hit-tested and handled in the window's client
//! coordinates (`draw_overlays`, `Hit::MenuItem`), only now placed within the monitor's work area (`menu_bounds`)
//! instead of the window. One borderless popup (owned by the window, never activated, just above it in the z-order)
//! covers the monitor's work area while menus show and never moves (moved, a window shows its old picture for a
//! frame in the new place: menus replacing each other flickered); its window region is what's open or closing,
//! shadows included, so the rest of the screen still takes the pointer. Each frame `draw_overlays` draws the menus
//! onto its surface (`Gfx::surface`, on the window's own device) shifted by where it sits. The popup's mouse input goes
//! back to the window as client coordinates, so hover, clicks, submenus and the wheel work as before; the window's
//! own mouse-leave is ignored while the pointer is over the popup. If the popup can't be made, menus draw in the
//! window, kept inside it, as before.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{ClientToScreen, CreateRectRgn, DeleteObject, GetMonitorInfoW, SetWindowRgn, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::App;
use crate::gfx::{self, Gfx};

/// Room round the menus for their shadows.
const SHADOW_ROOM: f32 = 18.0;

pub(super) struct MenuPopup {
    hwnd: HWND,
    surface: Option<gfx::Surface>,
    /// Its top-left in the window's client DIPs, as last placed.
    origin: (f32, f32),
    /// Where it is on the screen (pixels: x, y, width, height) and whether it's showing.
    placed: (i32, i32, i32, i32),
    /// Its window region (the menus' area: left, top, right, bottom in its pixels).
    region: (i32, i32, i32, i32),
    shown: bool,
    /// Drawn this frame: present after the frame ends.
    drawn: bool,
}

fn class() -> windows::core::PCWSTR {
    w!("LookerMenuPopup")
}

fn register() -> bool {
    static DONE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DONE.get_or_init(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return false };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(popup_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class(),
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

fn create(owner: HWND) -> Option<HWND> {
    if !register() {
        return None;
    }
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class(),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, owner.0 as isize);
        Some(hwnd)
    }
}

/// The popup's mouse input, handed to its owner in the owner's client coordinates.
unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let owner = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _);
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // The window picks it from what's under the pointer (a menu's search row takes the text cursor), else an
            // arrow.
            WM_SETCURSOR => {
                let lp = LPARAM((HTCLIENT as isize) | ((WM_MOUSEMOVE as isize) << 16));
                if SendMessageW(owner, WM_SETCURSOR, Some(WPARAM(owner.0 as usize)), Some(lp)).0 == 0 {
                    SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
                if msg == WM_MOUSEMOVE {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                let mut p = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
                let _ = ClientToScreen(hwnd, &mut p);
                let _ = ScreenToClient(owner, &mut p);
                let lp = LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize);
                SendMessageW(owner, msg, Some(wp), Some(lp))
            }
            // In screen coordinates already.
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => SendMessageW(owner, msg, Some(wp), Some(lp)),
            WM_MOUSELEAVE => {
                // Onto the window: it has the pointer now. Anywhere else, the window hears the pointer left.
                let mut c = POINT::default();
                let _ = GetCursorPos(&mut c);
                if WindowFromPoint(c) != owner {
                    SendMessageW(owner, WM_MOUSELEAVE, Some(WPARAM(0)), Some(LPARAM(0)));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

impl App {
    /// Where menus may go, in client DIPs: the monitor's work area (the popup draws them past the window's edges),
    /// or the window if they can't leave it; and how tall they get there (`Settings::menu_height`).
    pub(super) fn menu_bounds(&self) -> crate::ui::MenuRoom {
        crate::ui::MenuRoom::new(self.menu_area(), self.settings.menu_height)
    }

    fn menu_area(&self) -> D2D_RECT_F {
        let (w, h) = self.size_dip();
        let window = gfx::rect(0.0, 0.0, w, h);
        if self.menu_popup_failed {
            return window;
        }
        unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return window;
            }
            let mut o = POINT::default();
            let _ = ClientToScreen(self.hwnd, &mut o);
            let s = self.scale();
            let r: RECT = mi.rcWork;
            D2D_RECT_F { left: (r.left - o.x) as f32 / s, top: (r.top - o.y) as f32 / s, right: (r.right - o.x) as f32 / s, bottom: (r.bottom - o.y) as f32 / s }
        }
    }

    /// The pointer is over the menus' popup, or the filter ring's (the window's own mouse-leave means nothing then).
    pub(super) fn pointer_over_menu_popup(&self) -> bool {
        let mut c = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut c);
        }
        let under = unsafe { WindowFromPoint(c) };
        [&self.menu_popup, &self.ring_popup].into_iter().any(|p| p.as_ref().is_some_and(|p| p.shown && p.hwnd == under))
    }

    /// Draws the menus (`draw`, in client coordinates) into the popup placed over `area` (client DIPs, the menus'
    /// bounds); hides it when `area` is None. False when they couldn't go there: draw them in the window.
    pub(super) fn menus_in_popup(&mut self, g: &Gfx, area: Option<D2D_RECT_F>, draw: &dyn Fn(&Gfx)) -> bool {
        self.in_popup(Which::Menus, g, area, SHADOW_ROOM, draw)
    }

    /// The filter box's outline flying in (`App::filter_ring`), in a popup of its own so it reaches past the window's
    /// edges, as the menus do. Drawn in the window when that can't be.
    pub(super) fn draw_filter_ring(&mut self, g: &Gfx) {
        let ring = self.filter_ring.take();
        let draw = |g: &Gfx| {
            if let Some(f) = ring {
                draw_ring_trail(g, f);
                crate::ui::field_ring(g, f.ring, f.radius, f.lit);
            }
        };
        if !self.in_popup(Which::Ring, g, ring.map(|f| f.start), 3.0, &draw) {
            draw(g);
        }
    }

    fn slot(&mut self, which: Which) -> (&mut Option<MenuPopup>, &mut bool) {
        match which {
            Which::Menus => (&mut self.menu_popup, &mut self.menu_popup_failed),
            Which::Ring => (&mut self.ring_popup, &mut self.ring_popup_failed),
        }
    }

    /// Draws `draw` into `which` popup placed over `area` (client DIPs) with `room` round it; hides it when `area` is
    /// None. False when it couldn't go there.
    fn in_popup(&mut self, which: Which, g: &Gfx, area: Option<D2D_RECT_F>, room: f32, draw: &dyn Fn(&Gfx)) -> bool {
        let Some(area) = area else {
            self.hide_popup(which);
            return true;
        };
        let hwnd = self.hwnd;
        let (slot, failed) = self.slot(which);
        if *failed {
            return false;
        }
        if slot.is_none() {
            match create(hwnd) {
                Some(hwnd) => *slot = Some(MenuPopup { hwnd, surface: None, origin: (0.0, 0.0), placed: (0, 0, 0, 0), region: (0, 0, 0, 0), shown: false, drawn: false }),
                None => {
                    *failed = true;
                    crate::trace::mark("popup: couldn't make its window");
                    return false;
                }
            }
        }
        let Some(mut p) = slot.take() else { return false };
        let s = self.scale();
        let mut o = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut o);
        }
        // The popup covers the monitor's work area and holds still while menus come and go (sized
        // to the menus it moved when one replaced another, and a window moves a frame before its new picture shows,
        // so the old one flickered in the wrong place). Its region is the menus' (and their shadows'), so anywhere
        // else the screen under it takes the pointer as ever.
        let work = unsafe {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let ok = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool();
            ok.then_some(mi.rcWork)
        };
        let ok = work.is_some()
            && (|| {
                let work = work?;
                let placed = (work.left, work.top, (work.right - work.left).max(1), (work.bottom - work.top).max(1));
                // Its surface first (made again after the device changed), at the work area's size.
                if p.surface.as_ref().is_none_or(|sf| !g.owns(sf)) {
                    p.surface = Some(g.surface(p.hwnd, placed.2 as u32, placed.3 as u32).ok()?);
                } else if let Some(sf) = p.surface.as_mut() {
                    g.resize_surface(sf, placed.2 as u32, placed.3 as u32).ok()?;
                }
                p.origin = ((placed.0 - o.x) as f32 / s, (placed.1 - o.y) as f32 / s);
                let origin = p.origin;
                // The region: the menus and their shadows, in the popup's pixels. Only it shows, so only it is drawn.
                let a = D2D_RECT_F { left: area.left - room, top: area.top - room, right: area.right + room, bottom: area.bottom + room };
                let region = (
                    (o.x as f32 + a.left * s).floor() as i32 - placed.0,
                    (o.y as f32 + a.top * s).floor() as i32 - placed.1,
                    (o.x as f32 + a.right * s).ceil() as i32 - placed.0,
                    (o.y as f32 + a.bottom * s).ceil() as i32 - placed.1,
                );
                let part = RECT { left: region.0, top: region.1, right: region.2, bottom: region.3 };
                g.draw_on(p.surface.as_mut()?, origin, Some(part), || draw(g)).ok()?;
                p.drawn = true;
                unsafe {
                    if p.region != region {
                        let rgn = CreateRectRgn(region.0, region.1, region.2, region.3);
                        if SetWindowRgn(p.hwnd, Some(rgn), true) == 0 {
                            let _ = DeleteObject(rgn.into());
                        }
                        p.region = region;
                    }
                    if p.placed != placed || !p.shown {
                        // Just above the window (never over windows above it: a test window at the bottom stays there).
                        let above = GetWindow(self.hwnd, GW_HWNDPREV).ok().filter(|h| *h != p.hwnd);
                        let after = above.unwrap_or(HWND_TOP);
                        let _ = SetWindowPos(p.hwnd, Some(after), placed.0, placed.1, placed.2, placed.3, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                        p.placed = placed;
                        p.shown = true;
                    }
                }
                Some(())
            })()
            .is_some();
        let (slot, failed) = self.slot(which);
        if !ok {
            *failed = true;
            crate::trace::mark("popup: couldn't draw on it; it draws in the window");
            unsafe {
                let _ = ShowWindow(p.hwnd, SW_HIDE);
            }
            p.shown = false;
        }
        *slot = Some(p);
        ok
    }

    /// After the frame: shows what was drawn on the popups.
    pub(super) fn present_menu_popup(&mut self, g: &Gfx) {
        for p in [&mut self.menu_popup, &mut self.ring_popup] {
            if let Some(p) = p.as_mut().filter(|p| p.drawn) {
                p.drawn = false;
                if let Some(s) = &mut p.surface {
                    let _ = g.present_surface(s);
                }
            }
        }
    }

    fn hide_popup(&mut self, which: Which) {
        if let Some(p) = self.slot(which).0.as_mut().filter(|p| p.shown) {
            unsafe {
                let _ = ShowWindow(p.hwnd, SW_HIDE);
            }
            p.shown = false;
        }
    }
}

#[derive(Clone, Copy)]
enum Which {
    Menus,
    Ring,
}

/// The filter ring's trail (2026-12-16, as the open burst's fill): a gradient from its tail in to the ring,
/// strongest at the ring and fading out to nothing at the tail. The tail flies the ring's path a little behind it, so
/// the trail shortens and lands in the box after the ring (3.1.243.0: it ran back to the start and vanished at once).
/// Drawn in a layer from the outside in, each smaller shape COPY-replacing the band inside the last; the box itself
/// is punched out last, so the trail never covers what's typed.
fn draw_ring_trail(g: &Gfx, f: super::FilterRing) {
    const STEPS: usize = 16;
    const EDGE: f32 = 0.5;
    if f.lit <= 0.005 || f.tail.left - f.ring.left > -0.25 {
        return;
    }
    let lerp = |a: f32, b: f32, k: f32| a + (b - a) * k;
    let accent = crate::theme::t().accent;
    g.push_fade(f.lit.min(0.999), 1.0, 0.0, 0.0);
    g.copy_blend(|| {
        for i in 0..=STEPS {
            let k = i as f32 / STEPS as f32;
            let r = D2D_RECT_F {
                left: lerp(f.tail.left, f.ring.left, k),
                top: lerp(f.tail.top, f.ring.top, k),
                right: lerp(f.tail.right, f.ring.right, k),
                bottom: lerp(f.tail.bottom, f.ring.bottom, k),
            };
            g.fill_round(r, lerp(f.tail_radius, f.radius, k), gfx::rgba(accent, EDGE * k.powf(1.25)));
        }
        g.fill_round(f.ring, f.radius, gfx::rgba(accent, 0.0));
    });
    g.pop_fade();
}
