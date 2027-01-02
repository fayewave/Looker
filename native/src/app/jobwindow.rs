//! The explorer's longer file work in a window of its own: zipping, unzipping and Convert to (app/extract.rs), DVD rips
//! (app/rip.rs) and Paste edits (app/batchedit.rs). It shows what is being written, how far,
//! a graph of the speed (`Flow`), the time left, Pause and Cancel. It was a pill inside the explorer window, which had
//! to stay open and in view.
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
use crate::gfx::rgba;

/// Until it shows.
const TIMER_JOB_SHOW: usize = 60;
/// The graph's steps while the work goes on.
const TIMER_JOB_TICK: usize = 61;
/// Done, but only just shown: closes when this comes.
const TIMER_JOB_END: usize = 62;

const SHOW_AFTER_MS: u32 = 300;
const STAY_MS: u64 = 600;
const TICK_MS: u32 = 33;

const WIDTH: f32 = 440.0;
const MARGIN: f32 = 20.0;
const GRAPH_H: f32 = 92.0;
const BUTTON_W: f32 = 100.0;
const BUTTON_H: f32 = 30.0;

/// How far apart the graph's points are, of its width, at least.
const POINT_STEP: f32 = 1.0 / 200.0;
/// How often the numbers change: every frame, they can't be read.
const WORDS_MS: u128 = 500;

/// A speed averaged over about the last `over` seconds, right from the first reading on.
struct Average {
    over: f64,
    sum: f64,
    weight: f64,
}

impl Average {
    fn new(over: f64) -> Average {
        Average { over, sum: 0.0, weight: 0.0 }
    }

    fn add(&mut self, v: f64, secs: f64) {
        let k = 1.0 - (-secs / self.over).exp();
        self.sum += (v - self.sum) * k;
        self.weight += (1.0 - self.weight) * k;
    }

    fn get(&self) -> f64 {
        if self.weight > 0.0 { self.sum / self.weight } else { 0.0 }
    }
}

/// The work's speed: the graph's points (across: how far the work is; up: bytes a second) and what's said about it.
struct Flow {
    /// What's counted, when it isn't bytes: these are done one at a time, so the speed goes by when each one was.
    items: Option<&'static str>,
    last: Option<(Instant, u64)>,
    /// Seconds worked, without the pauses.
    worked: f64,
    speed: Average,
    /// Steadier, for the time left.
    steady: Average,
    points: Vec<(f32, f32)>,
    /// The speed at the graph's top, eased, so a new peak doesn't make it jump.
    top: f32,
    said: Option<Instant>,
    speed_says: String,
    left_says: String,
}

impl Flow {
    /// `bursts`: it comes in bursts (a disc read ahead of the encoder), so the averages are longer.
    fn new(items: Option<&'static str>, bursts: bool) -> Flow {
        let (short, long) = if items.is_some() || bursts { (2.0, 10.0) } else { (0.5, 4.0) };
        Flow {
            items,
            last: None,
            worked: 0.0,
            speed: Average::new(short),
            steady: Average::new(long),
            points: Vec::new(),
            top: 0.0,
            said: None,
            speed_says: String::new(),
            left_says: String::new(),
        }
    }

    fn step(&mut self, now: Instant, done: u64, total: u64, paused: bool) {
        // (Until the total is known nothing is being written.)
        if paused || total == 0 {
            self.last = None;
            self.said = None;
            return;
        }
        let Some((then, before)) = self.last else {
            self.last = Some((now, done));
            return;
        };
        let secs = now.saturating_duration_since(then).as_secs_f64();
        if secs > 0.0 && (self.items.is_none() || done != before) {
            self.last = Some((now, done));
            self.measure(secs, before, done, total);
        }
        if self.said.is_none_or(|t| now.saturating_duration_since(t).as_millis() >= WORDS_MS) {
            self.said = Some(now);
            let steady = self.steady.get();
            self.speed_says = match self.items {
                None if self.speed.get() < 1.0 => String::new(),
                None => format!("{}/s", super::explorer::space_text(self.speed.get() as u64)),
                Some(_) if steady <= 0.0 => String::new(),
                Some(what) => match self.speed.get() {
                    v if v >= 1.0 => format!("{v:.1} {what}/s"),
                    v => format!("{:.0} {what}/min", v * 60.0),
                },
            };
            let since = self.last.map_or(0.0, |(t, _)| now.saturating_duration_since(t).as_secs_f64());
            self.left_says = if self.worked < 1.0 || steady <= 0.0 {
                "Calculating time left\u{2026}".into()
            } else {
                time_left(total.saturating_sub(done) as f64 / steady - since)
            };
        }
    }

    fn measure(&mut self, secs: f64, before: u64, done: u64, total: u64) {
        self.worked += secs;
        let v = done.saturating_sub(before) as f64 / secs;
        self.speed.add(v, secs);
        self.steady.add(v, secs);
        let (x, y) = ((done as f64 / total as f64).min(1.0) as f32, self.speed.get() as f32);
        if self.points.last().is_none_or(|p| x - p.0 >= POINT_STEP) {
            self.points.push((x, y));
        }
        let peak = self.points.iter().map(|p| p.1).fold(y, f32::max);
        self.top = if self.top <= 0.0 { peak } else { self.top + (peak - self.top) * (1.0 - (-secs as f32 / 0.15).exp()) };
    }

    /// The graph's line inside `r`, up to `frac` across, below the speed written at its top.
    fn line(&self, r: D2D_RECT_F, frac: f32) -> Vec<(f32, f32)> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let at = |x: f32, y: f32| (r.left + w * x, r.bottom - h * (y / self.top.max(1e-6)).clamp(0.0, 1.0));
        let Some(first) = self.points.first() else { return Vec::new() };
        let mut out = vec![at(0.0, first.1)];
        out.extend(self.points.iter().filter(|p| p.0 > 0.0 && p.0 < frac).map(|p| at(p.0, p.1)));
        out.push(at(frac, self.speed.get() as f32));
        out
    }
}

/// "About 25 seconds left": rounded, as it's a guess.
fn time_left(secs: f64) -> String {
    let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let minutes = (secs / 60.0).round() as u64;
    if secs <= 5.0 {
        "A few seconds left".into()
    } else if secs <= 55.0 {
        format!("About {} seconds left", (secs / 5.0).ceil() as u64 * 5)
    } else if minutes < 60 {
        format!("About {} left", count(minutes.max(1), "minute"))
    } else if minutes < 24 * 60 {
        let (h, m) = (minutes / 60, minutes % 60);
        if m == 0 { format!("About {} left", count(h, "hour")) } else { format!("About {} {} left", count(h, "hour"), count(m, "minute")) }
    } else {
        "More than a day left".into()
    }
}

/// The work a window is opened for.
pub(super) struct JobRequest {
    pub ex: Extracting,
    pub run: Box<dyn FnOnce() -> Done + Send>,
}

pub(super) struct JobWindow {
    /// The explorer window that asked.
    origin: HWND,
    ex: Extracting,
    flow: Flow,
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
    /// What was done when it was last drawn by the tick: paused, it's drawn again only for more.
    drawn: u64,
}

impl JobWindow {
    fn new(origin: HWND, ex: Extracting) -> JobWindow {
        let flow = Flow::new(ex.items, ex.slot == extract::Slot::Rip);
        JobWindow { origin, ex, flow, shown: None, finished: false, result: None, problem: None, track: None, caption: String::new(), drawn: 0 }
    }

    fn title(&self) -> &str {
        self.problem.as_ref().map_or(self.ex.verb.as_str(), |(t, _)| t)
    }
}

/// A line of text's height, at the text size set.
fn line_h() -> f32 {
    (20.0 * gfx::ts()).round()
}

/// The window's content height, with the title row: `message` is the problem's text height, once there is one; `single`
/// work has no graph.
fn content_h(message: Option<f32>, single: bool) -> f32 {
    let body = match message {
        Some(m) => m.max(line_h()) + 20.0 + BUTTON_H,
        None if single => name_h() + 14.0 + foot_h(),
        None => name_h() + 10.0 + GRAPH_H + 14.0 + foot_h(),
    };
    TITLE_H + 8.0 + body + 16.0
}

/// The file's name and the percentage, at the text size set.
fn name_h() -> f32 {
    (22.0 * gfx::ts()).round()
}

/// The time left over the size done, beside the buttons.
fn foot_h() -> f32 {
    (2.0 * line_h()).max(BUTTON_H)
}

/// A window's size before it's made, in pixels at `scale` (made exact once it has a frame: `fit_job_window`).
pub(super) fn first_size(ex: &Extracting, scale: f32) -> (i32, i32) {
    ((WIDTH * scale) as i32, (content_h(None, ex.single()) * scale) as i32)
}

impl App {
    /// Starts `run` in a window of its own; this window is busy with it until it hears back.
    pub(super) fn start_in_window(&mut self, ex: Extracting, run: Box<dyn FnOnce() -> Done + Send>) {
        let mut mine = ex.clone();
        mine.windowed = true;
        let slot = mine.slot;
        *self.job_slot(slot) = Some(mine);
        self.open_job_window(JobRequest { ex, run });
        self.invalidate();
    }

    /// The window couldn't be made: the work goes on under a pill in this one.
    pub(super) fn job_in_pill(&mut self, req: JobRequest) {
        let slot = req.ex.slot;
        *self.job_slot(slot) = Some(req.ex);
        fileops::spawn(self.hwnd, false, req.run);
        unsafe {
            SetTimer(Some(self.hwnd), extract::TIMER_JOB_PILLS, 250, None);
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
        if let Some(j) = &mut self.job {
            // What's done before the first tick counts too.
            j.flow.step(Instant::now(), 0, j.ex.amounts().1, false);
        }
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
        let single = self.job.as_ref().is_some_and(|j| j.ex.single());
        let (cw, ch) = ((WIDTH * scale).round() as i32, (content_h(message, single) * scale).round() as i32);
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
            None => {
                // (Pictures go by too fast to name each one.)
                let what = if j.ex.items.is_some() { format!("{} - Looker", j.ex.verb) } else { format!("{} {}", j.ex.verb, j.ex.label()) };
                match j.ex.percent() {
                    _ if j.ex.single() => what,
                    p if j.ex.paused() && !j.ex.stopping() => format!("Paused at {p}% - {what}"),
                    p => format!("{p}% - {what}"),
                }
            }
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

    pub(super) fn job_paused(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.ex.paused())
    }

    fn job_pause(&mut self) {
        let Some(j) = self.job.as_mut().filter(|j| !j.finished && !j.ex.stopping() && !j.ex.single()) else { return };
        j.ex.set_paused(!j.ex.paused());
        self.job_caption();
        self.invalidate();
    }

    /// A job window's messages, before `handle`'s own.
    pub(super) fn job_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        self.job.as_ref()?;
        match msg {
            // Back from the taskbar: what it says may have changed there (the zip failed), and the size with it.
            WM_SIZE if wp.0 as u32 != SIZE_MINIMIZED => {
                self.fit_job_window();
                None
            }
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
                let mut more = false;
                if let Some(j) = &mut self.job {
                    let (done, total) = j.ex.amounts();
                    more = std::mem::replace(&mut j.drawn, done) != done;
                    j.flow.step(Instant::now(), done, total, j.ex.paused());
                }
                if self.job.as_ref().is_some_and(|j| j.shown.is_some()) && (!self.job_paused() || more || self.a11y_recording()) {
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
                let over = self.hover.is_some_and(Hit::clicks);
                unsafe {
                    SetCursor(LoadCursorW(None, if over { IDC_HAND } else { IDC_ARROW }).ok());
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
                let h = self.hit(x, y).filter(|h| matches!(h, Hit::ExtractCancel | Hit::JobPause));
                self.set_hover(h);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = self.dip_from_lparam(lp);
                self.pressed = self.hit(x, y).filter(|h| matches!(h, Hit::ExtractCancel | Hit::JobPause));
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
                    if was == Some(Hit::JobPause) { self.job_pause() } else { self.job_cancel() }
                }
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let over = self.job.as_ref().is_some_and(|j| j.finished);
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => self.job_cancel(),
                    VK_RETURN | VK_SPACE if over => self.job_cancel(),
                    // (Held down, it would flicker between the two.)
                    VK_SPACE if lp.0 & (1 << 30) == 0 => self.job_pause(),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYUP | WM_CHAR | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
            | WM_CONTEXTMENU => Some(LRESULT(0)),
            _ => None,
        }
    }

    /// A job window's frame: the title row, then the archive's name, the percentage, the graph, the time left and the
    /// buttons, or what went wrong.
    pub(super) fn render_job(&mut self, mut g: Gfx) {
        let Some(j) = &self.job else {
            self.gfx = Some(g);
            return;
        };
        let (title, label, percent, frac, stopping, over) = (j.title().to_string(), j.ex.label(), j.ex.percent(), j.ex.frac() as f32, j.ex.stopping(), j.finished);
        let paused = j.ex.paused() && !stopping && !over;
        let (done, total) = j.ex.amounts();
        let (items, single) = (j.ex.items, j.ex.single());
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
        self.draw_title_text(&g, &title, t.text, t.placeholder, 1.0);
        self.draw_captions(&g, t.text, t.placeholder, t.ink);

        let (w, h) = self.size_dip();
        let (x, inner) = (MARGIN, w - 2.0 * MARGIN);
        let top = TITLE_H + 8.0;
        let foot = h - 16.0 - if problem.is_some() { BUTTON_H } else { foot_h() };
        let live = problem.is_some() || !(stopping || over);
        let b = rect(g.snap(x + inner - BUTTON_W), g.snap(h - 16.0 - BUTTON_H - if problem.is_some() { 0.0 } else { (foot_h() - BUTTON_H) / 2.0 }), BUTTON_W, BUTTON_H);
        if let Some(m) = &problem {
            ui::label(&g, m, &g.fonts.body_wrap, rect(x, top, inner, (foot - 12.0 - top).max(0.0)), rgb(t.text), Align::Left);
        } else {
            let row = rect(x, top, inner, name_h());
            let pct = wide(&if single { String::new() } else { format!("{percent}%") });
            let pw = if single { 0.0 } else { g.measure_tabular(&wide("100%"), &g.fonts.body_large).ceil() + 2.0 };
            ui::label(&g, &label, &g.fonts.body_large, D2D_RECT_F { right: row.right - pw - 12.0, ..row }, rgb(t.text), Align::Left);
            g.text_tabular(&pct, &g.fonts.body_large, D2D_RECT_F { left: row.right - pw, ..row }, rgb(t.text), Align::Right);
            let panel = rect(x, g.snap(row.bottom + 10.0), inner, if single { 0.0 } else { GRAPH_H });
            self.hits.add(Hit::ExtractPill, D2D_RECT_F { top: row.top, ..panel });
            if !single {
                g.fill_round(panel, 8.0, ui::field_fill(t, 0.0));
            }
            if let Some(j) = self.job.as_ref().filter(|_| frac > 0.0 && !single) {
                let line = j.flow.line(D2D_RECT_F { top: panel.top + 12.0 + line_h(), ..panel }, frac);
                let ink = if paused || stopping { t.label } else { t.accent };
                if line.len() > 1 {
                    g.with_round_clip(panel, 8.0, || {
                        let mut area = line.clone();
                        area.push((panel.left + inner * frac, panel.bottom));
                        area.push((panel.left, panel.bottom));
                        // What's done is tinted to the panel's top.
                        let at = panel.left + inner * frac;
                        g.fill(D2D_RECT_F { right: at, ..panel }, rgba(ink, 0.10));
                        g.fill_polygon(&area, rgba(ink, 0.22));
                        g.polyline(&line, rgb(ink), 1.5);
                    });
                }
            }
            let right = b.left - 8.0 - BUTTON_H;
            let first = D2D_RECT_F { left: x, top: foot, right: right - 12.0, bottom: foot + line_h() };
            let second = D2D_RECT_F { top: first.bottom, bottom: first.bottom + line_h(), ..first };
            let flow = self.job.as_ref().map(|j| (j.flow.speed_says.clone(), j.flow.left_says.clone())).unwrap_or_default();
            let running = !(paused || stopping || over) && total > 0 && done < total;
            let says = if stopping && !over {
                "Stopping\u{2026}"
            } else if paused {
                "Paused"
            } else if total == 0 && !over {
                "Preparing\u{2026}"
            } else if single && !over {
                "Working\u{2026}"
            } else if !running {
                "Finishing\u{2026}"
            } else {
                &flow.1
            };
            let first = if single { D2D_RECT_F { bottom: foot + foot_h(), ..first } } else { first };
            g.text_tabular(&wide(says), &g.fonts.body, first, rgb(t.text), Align::Left);
            if total > 0 && !single {
                let size = match items {
                    Some(what) => format!("{done} of {total} {what}"),
                    None => format!("{} of {}", super::explorer::space_text(done.min(total)), super::explorer::space_text(total)),
                };
                g.text_tabular(&wide(&size), &g.fonts.body, second, rgb(t.label), Align::Left);
            }
            if running && !single {
                g.text_tabular(&wide(&flow.0), &g.fonts.body, rect(x + 12.0, panel.top + 6.0, inner - 24.0, line_h()), rgb(t.text), Align::Left);
            }
            if !single {
                let p = rect(g.snap(right), b.top, BUTTON_H, BUTTON_H);
                self.hits.add(Hit::JobPause, p);
                let st = self.state(Hit::JobPause, live);
                let fg = ui::button_frame(&g, p, ui::Kind::Standard, &st);
                g.text(&[if paused { 0xE768 } else { 0xE769 }], &g.fonts.body_icons, p, if live { fg } else { rgb(t.placeholder) }, Align::Center);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left_is_rounded() {
        for (secs, says) in [
            (2.0, "A few seconds left"),
            (22.0, "About 25 seconds left"),
            (57.0, "About 1 minute left"),
            (170.0, "About 3 minutes left"),
            (3600.0, "About 1 hour left"),
            (8000.0, "About 2 hours 13 minutes left"),
            (1e9, "More than a day left"),
        ] {
            assert_eq!(time_left(secs), says);
        }
    }

    /// A steady speed reads as that from the start, a pause doesn't count, and long work keeps few points.
    #[test]
    fn flow_measures_speed() {
        let (mut f, mut now, mb) = (Flow::new(None, false), Instant::now(), 1u64 << 20);
        let total = 1000 * mb;
        for i in 0..=5000 {
            if i == 2500 {
                f.step(now, i * mb / 10, total, true);
                now += Duration::from_secs(600);
            }
            f.step(now, i * mb / 10, total, false);
            now += Duration::from_millis(20);
            if i > 0 {
                assert!((f.speed.get() / mb as f64 - 5.0).abs() < 0.01, "{i}: {}", f.speed.get());
            }
        }
        assert_eq!((f.speed_says.as_str(), f.left_says.as_str()), ("5.00 MB/s", "About 2 minutes left"));
        assert!(f.points.len() <= 201);
        let r = rect(10.0, 0.0, 100.0, 50.0);
        let line = f.line(r, 0.5);
        assert_eq!((line[0].0, line.last().unwrap().0), (10.0, 60.0));
        assert!(line.windows(2).all(|w| w[0].0 <= w[1].0) && line.iter().all(|p| p.1 >= 0.0 && p.1 < 50.0));
    }

    /// Pictures, done one at a time: the speed goes by the time each took, not by the frames in between.
    #[test]
    fn flow_counts_pictures() {
        let (mut f, start) = (Flow::new(Some("pictures"), false), Instant::now());
        for i in 0..=400u64 {
            f.step(start + Duration::from_millis(i * 30), i * 30 / 2500, 40, false);
        }
        assert!((f.speed.get() - 0.4).abs() < 0.01, "{}", f.speed.get());
        assert_eq!((f.speed_says.as_str(), f.left_says.as_str()), ("24 pictures/min", "About 1 minute left"));
        assert_eq!(f.points.len(), 4);
    }
}
