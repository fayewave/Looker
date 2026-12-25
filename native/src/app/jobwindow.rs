//! Zipping and unzipping from the explorer (app/extract.rs) in a window of its own: what is being written, how far,
//! and Cancel. It was a pill inside the explorer window, which had to stay open and in view.
//!
//! The window owns the work: the file-op thread answers to it, and it hands the result on to the explorer window that
//! asked (its toast, the new archive's name ready to type), if that's still open. It has no owner window, so it has a
//! taskbar button, can be minimised, and stays when the explorer window closes; the last explorer window, closed
//! meanwhile, waits hidden (`multi::finish_first`), so a launch still finds a window to hand itself to.
//!
//! - It's made hidden and shows after `SHOW_AFTER_MS`, so work that's done at once never flashes a window; once up it
//!   stays at least `STAY_MS`.
//! - Its close button, Escape and Cancel all stop the work. It closes when the thread has stopped.
//! - When something went wrong or was left out it stays, says what, and has a Close button.
//!
//! Like a batch rename window it's an `App` whose frame is this page alone (`render_job`), with a window class of its
//! own; it takes its messages before `handle` does (`job_message`). It never saves settings.

use std::time::{Duration, Instant};

use super::extract::{self, Extracting};
use super::*;
use crate::fileops::{self, Done};

/// Until it shows.
const TIMER_JOB_SHOW: usize = 60;
/// The bar's steps while the work goes on.
const TIMER_JOB_TICK: usize = 61;
/// Done, but only just shown: closes when this comes.
const TIMER_JOB_END: usize = 62;

const SHOW_AFTER_MS: u32 = 300;
const STAY_MS: u64 = 600;
const TICK_MS: u32 = 100;

const WIDTH: f32 = 440.0;
const MARGIN: f32 = 20.0;
const BAR_H: f32 = 4.0;
const BUTTON_W: f32 = 100.0;
const BUTTON_H: f32 = 30.0;

/// The work a window is opened for.
pub(super) struct JobRequest {
    pub ex: Extracting,
    pub run: Box<dyn FnOnce() -> Done + Send>,
}

pub(super) struct JobWindow {
    /// The explorer window that asked.
    origin: HWND,
    ex: Extracting,
    /// When it showed.
    shown: Option<Instant>,
    finished: bool,
    /// The result, not handed on yet.
    result: Option<Done>,
    /// What went wrong: a title and the details. The window stays for it.
    problem: Option<(&'static str, String)>,
    /// The window's size in pixels, the only one it can have.
    track: Option<(i32, i32)>,
    /// The caption last set (the taskbar's).
    caption: String,
}

impl JobWindow {
    fn new(origin: HWND, ex: Extracting) -> JobWindow {
        JobWindow { origin, ex, shown: None, finished: false, result: None, problem: None, track: None, caption: String::new() }
    }

    fn title(&self) -> &'static str {
        self.problem.as_ref().map_or(self.ex.verb, |(t, _)| t)
    }
}

/// A line of text's height, at the text size set.
fn line_h() -> f32 {
    (20.0 * gfx::ts()).round()
}

/// The window's content height, with the title row: `message` is the problem's text height, once there is one.
fn content_h(message: Option<f32>) -> f32 {
    let running = line_h() + 10.0 + BAR_H;
    TITLE_H + 8.0 + message.map_or(running, |m| m.max(running)) + 20.0 + BUTTON_H + 16.0
}

/// A window's size before it's made, in pixels at `scale` (made exact once it has a frame: `fit_job_window`).
pub(super) fn first_size(scale: f32) -> (i32, i32) {
    ((WIDTH * scale) as i32, (content_h(None) * scale) as i32)
}

impl App {
    /// Starts `run` in a window of its own; this window is busy with it until it hears back.
    pub(super) fn start_in_window(&mut self, ex: Extracting, run: Box<dyn FnOnce() -> Done + Send>) {
        let mut mine = ex.clone();
        mine.windowed = true;
        self.extracting = Some(mine);
        self.open_job_window(JobRequest { ex, run });
        self.invalidate();
    }

    /// The window couldn't be made: the work goes on under a pill in this one.
    pub(super) fn job_in_pill(&mut self, req: JobRequest) {
        self.extracting = Some(req.ex);
        fileops::spawn(self.hwnd, false, req.run);
        unsafe {
            SetTimer(Some(self.hwnd), extract::TIMER_EXTRACT, 250, None);
        }
        self.invalidate();
    }

    /// `open_window` made this window for a job, before its first frame.
    pub(super) fn become_job_window(&mut self, origin: HWND, ex: Extracting) {
        self.job = Some(JobWindow::new(origin, ex));
    }

    /// The window is made (hidden): the work starts.
    pub(super) fn begin_job(&mut self, run: Box<dyn FnOnce() -> Done + Send>) {
        self.fit_job_window();
        fileops::spawn(self.hwnd, false, run);
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_JOB_SHOW, SHOW_AFTER_MS, None);
            SetTimer(Some(self.hwnd), TIMER_JOB_TICK, TICK_MS, None);
        }
    }

    /// The window at the size its content needs, kept inside the work area.
    fn fit_job_window(&mut self) {
        let scale = self.scale();
        let message = self.job.as_ref().and_then(|j| j.problem.as_ref()).and_then(|(_, m)| {
            let g = self.gfx.as_ref()?;
            Some(g.measure_height(&wide(m), &g.fonts.body_wrap, WIDTH - 2.0 * MARGIN).ceil())
        });
        let (cw, ch) = ((WIDTH * scale).round() as i32, (content_h(message) * scale).round() as i32);
        unsafe {
            let (mut w, mut c) = (RECT::default(), RECT::default());
            if IsIconic(self.hwnd).as_bool() || GetWindowRect(self.hwnd, &mut w).is_err() || GetClientRect(self.hwnd, &mut c).is_err() {
                return;
            }
            let size = (cw + (w.right - w.left) - (c.right - c.left), ch + (w.bottom - w.top) - (c.bottom - c.top));
            let Some(j) = &mut self.job else { return };
            if j.track == Some(size) && (w.right - w.left, w.bottom - w.top) == size {
                return;
            }
            j.track = Some(size);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let top = if mi.rcWork.bottom > mi.rcWork.top { w.top.min(mi.rcWork.bottom - size.1).max(mi.rcWork.top) } else { w.top };
            let _ = SetWindowPos(self.hwnd, None, w.left, top, size.0, size.1, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Shows the window: in front if the explorer window that asked is, else just above that one, so it never comes up
    /// over another app.
    fn show_job_window(&mut self) {
        let hwnd = self.hwnd;
        let Some(j) = self.job.as_mut().filter(|j| j.shown.is_none()) else { return };
        j.shown = Some(Instant::now());
        let origin = j.origin;
        let open = multi::is_open(origin);
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_JOB_SHOW);
            let front = open && GetForegroundWindow() == origin && !multi::test_run();
            self.active = front;
            self.job_caption();
            self.render();
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            if front {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            } else if multi::test_run() || !open {
                // (With the explorer window gone it's behind the others, on the taskbar.)
                let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, flags);
            } else {
                let after = GetWindow(origin, GW_HWNDPREV).ok().filter(|h| *h != hwnd).unwrap_or(HWND_TOP);
                let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags);
            }
        }
    }

    /// The window's caption, for the taskbar and Alt+Tab: how far it is, and with what.
    fn job_caption(&mut self) {
        let Some(j) = &mut self.job else { return };
        let caption = match &j.problem {
            Some((t, _)) => format!("{t} - Looker"),
            None => format!("{}% - {} {}", j.ex.percent(), j.ex.verb, j.ex.label()),
        };
        if caption != j.caption {
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(&caption));
            }
            j.caption = caption;
        }
    }

    /// The file-op thread is done.
    fn on_job_done(&mut self, done: Done) {
        let hwnd = self.hwnd;
        let Some(j) = &mut self.job else { return };
        j.finished = true;
        j.problem = extract::problem(&done);
        j.result = Some(done);
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_JOB_TICK);
            let _ = KillTimer(Some(hwnd), TIMER_JOB_SHOW);
        }
        if let Some((_, m)) = &j.problem {
            let m = m.clone();
            self.hand_on_job();
            self.fit_job_window();
            self.job_caption();
            self.show_job_window();
            self.a11y_say(&m);
            self.invalidate();
            return;
        }
        let up = j.shown.map(|t| t.elapsed());
        let stay = Duration::from_millis(STAY_MS);
        match up {
            Some(up) if up < stay && !j.ex.stopping() => unsafe {
                SetTimer(Some(hwnd), TIMER_JOB_END, (stay - up).as_millis() as u32 + 1, None);
            },
            _ => self.close_job_window(),
        }
        self.invalidate();
    }

    fn close_job_window(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// The result to the explorer window that asked, if it's still open.
    fn hand_on_job(&mut self) {
        let Some(j) = &mut self.job else { return };
        let Some(done) = j.result.take() else { return };
        if !multi::is_open(j.origin) {
            return;
        }
        let ptr = Box::into_raw(Box::new(done));
        unsafe {
            if PostMessageW(Some(j.origin), fileops::WM_FILE_OP, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                drop(Box::from_raw(ptr));
            }
        }
    }

    /// Cancel, Escape and the window's close button: stops the work, or closes the window once it's over.
    fn job_cancel(&mut self) {
        let Some(j) = &self.job else { return };
        if j.finished {
            self.close_job_window();
        } else {
            j.ex.stop();
        }
        self.invalidate();
    }

    /// A job window's messages, before `handle`'s own.
    pub(super) fn job_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        self.job.as_ref()?;
        match msg {
            fileops::WM_FILE_OP => {
                let done = unsafe { Box::from_raw(lp.0 as *mut Done) };
                self.on_job_done(*done);
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_JOB_SHOW => {
                self.show_job_window();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_JOB_TICK => {
                // (The interface or text size may have been changed in another window.)
                self.fit_job_window();
                if self.job.as_ref().is_some_and(|j| j.shown.is_some()) {
                    self.job_caption();
                    self.invalidate();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_JOB_END => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_JOB_END);
                }
                self.close_job_window();
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                let j = self.job.as_ref()?;
                if !j.finished {
                    self.job_cancel();
                    return Some(LRESULT(0));
                }
                let origin = j.origin;
                self.hand_on_job();
                // Back to the explorer window, so a new archive's name takes the typing there.
                unsafe {
                    if GetForegroundWindow() == self.hwnd && multi::is_open(origin) && !IsIconic(origin).as_bool() {
                        let _ = SetForegroundWindow(origin);
                    }
                }
                None
            }
            // One size.
            WM_GETMINMAXINFO => {
                if let Some((w, h)) = self.job.as_ref().and_then(|j| j.track) {
                    let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                    mmi.ptMinTrackSize = POINT { x: w, y: h };
                    mmi.ptMaxTrackSize = POINT { x: w, y: h };
                }
                Some(LRESULT(0))
            }
            WM_DPICHANGED if super::dpi_override().is_none() => {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                let r = unsafe { *(lp.0 as *const RECT) };
                if let Some(j) = &mut self.job {
                    j.track = None;
                }
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                self.fit_job_window();
                self.check_colour();
                Some(LRESULT(0))
            }
            WM_NCHITTEST => {
                let r = unsafe { DefWindowProcW(self.hwnd, msg, wp, lp) };
                let (x, y) = self.screen_to_dip(lp);
                for (c, ht) in [(Caption::Close, HTCLOSE), (Caption::Min, HTMINBUTTON)] {
                    if contains(&self.caption_rect(c), x, y) {
                        return Some(LRESULT(ht as isize));
                    }
                }
                Some(LRESULT(match r.0 as u32 {
                    HTCLIENT if y < TITLE_H => HTCAPTION as isize,
                    HTCLIENT => HTCLIENT as isize,
                    // Its edges don't resize it.
                    _ => HTBORDER as isize,
                }))
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                unsafe {
                    SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                }
                Some(LRESULT(1))
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.dip_from_lparam(lp);
                self.mouse = (x, y);
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking = true;
                }
                let h = self.hit(x, y).filter(|h| *h == Hit::ExtractCancel);
                self.set_hover(h);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = self.dip_from_lparam(lp);
                self.pressed = self.hit(x, y).filter(|h| *h == Hit::ExtractCancel);
                if self.pressed.is_some() {
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = self.dip_from_lparam(lp);
                let was = self.pressed.take();
                unsafe {
                    let _ = ReleaseCapture();
                }
                if was.is_some() && self.hit(x, y) == was {
                    self.job_cancel();
                }
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let over = self.job.as_ref().is_some_and(|j| j.finished);
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => self.job_cancel(),
                    VK_RETURN | VK_SPACE if over => self.job_cancel(),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYUP | WM_CHAR | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
            | WM_CONTEXTMENU => Some(LRESULT(0)),
            _ => None,
        }
    }

    /// A job window's frame: the title row, then the archive's name, the percentage and the bar, or what went wrong.
    pub(super) fn render_job(&mut self, mut g: Gfx) {
        let Some(j) = &self.job else {
            self.gfx = Some(g);
            return;
        };
        let (title, label, percent, frac, stopping, over) = (j.title(), j.ex.label(), j.ex.percent(), j.ex.frac(), j.ex.stopping(), j.finished);
        let problem = j.problem.as_ref().map(|(_, m)| m.clone());
        crate::motion::ensure_read();
        self.hits.clear();
        self.a11y_marks.clear();
        *g.texts.borrow_mut() = self.a11y_recording().then(Vec::new);
        self.fades.begin();
        // The page of the window it belongs to: tinted, and see-through over the backdrop.
        theme::set_glass(g.glass(), self.active, g.space().is_scrgb());
        let t = theme::t();
        g.begin(t.content, theme::page_alpha(), None, &[]);
        g.begin_ui(Some(t.content));

        if self.icon_tint != t.text {
            self.icon = self.icon_pixels.as_ref().and_then(|i| super::chrome::tinted_icon(&g, i, t.text));
            self.icon_tint = t.text;
        }
        let s = TITLE_ICON;
        let (cx, cy) = (super::explorer_view::RAIL_W / 2.0, TITLE_H / 2.0);
        if let Some(icon) = &self.icon {
            g.draw_bitmap(icon, rect(g.snap(cx - s / 2.0), g.snap(cy - s / 2.0), s, s), 1.0);
        }
        self.draw_title_text(&g, title, t.text, t.placeholder, 1.0);
        self.draw_captions(&g, t.text, t.placeholder, t.ink);

        let (w, h) = self.size_dip();
        let (x, inner) = (MARGIN, w - 2.0 * MARGIN);
        let top = TITLE_H + 8.0;
        let foot = h - 16.0 - BUTTON_H;
        if let Some(m) = &problem {
            ui::label(&g, m, &g.fonts.body_wrap, rect(x, top, inner, (foot - 12.0 - top).max(0.0)), rgb(t.text), Align::Left);
        } else {
            let row = rect(x, top, inner, line_h());
            let pct = wide(&format!("{percent}%"));
            let pw = g.measure_tabular(&wide("100%"), &g.fonts.body).ceil() + 2.0;
            let name = if stopping && !over { "Stopping\u{2026}" } else { label.as_str() };
            ui::label(&g, name, &g.fonts.body, D2D_RECT_F { right: row.right - pw - 12.0, ..row }, rgb(t.text), Align::Left);
            g.text_tabular(&pct, &g.fonts.body, D2D_RECT_F { left: row.right - pw, ..row }, rgb(t.label), Align::Right);
            let bar = rect(x, g.snap(row.bottom + 10.0), inner, BAR_H);
            self.hits.add(Hit::ExtractPill, D2D_RECT_F { top: row.top, ..bar });
            g.fill_round(bar, BAR_H / 2.0, rgb(t.track));
            if frac > 0.0 {
                g.fill_round(rect(bar.left, bar.top, (inner * frac as f32).max(BAR_H), BAR_H), BAR_H / 2.0, rgb(t.accent));
            }
        }
        let b = rect(g.snap(x + inner - BUTTON_W), g.snap(foot), BUTTON_W, BUTTON_H);
        let live = problem.is_some() || !(stopping || over);
        self.hits.add(Hit::ExtractCancel, b);
        let st = self.state(Hit::ExtractCancel, live);
        let fg = ui::button_frame(&g, b, if problem.is_some() { ui::Kind::Accent } else { ui::Kind::Standard }, &st);
        let fg = if live { fg } else { rgb(t.placeholder) };
        ui::label(&g, if problem.is_some() { "Close" } else { "Cancel" }, &g.fonts.body, b, fg, Align::Center);

        if let Err(e) = g.end() {
            crate::trace::mark(format!("present failed: {e}"));
        }
        let texts = g.texts.borrow_mut().take();
        self.gfx = Some(g);
        if let Some(t) = texts {
            self.a11y_publish(t, 0, 0);
        }
        if self.fades.moving {
            self.invalidate();
        }
    }
}
