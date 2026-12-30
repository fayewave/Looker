//! The video on screen. The decode pool's still (its first picture, imaging/video.rs) shows first, like any
//! image; the player (player.rs) opens meanwhile on the window's hardware device and, once its pictures come,
//! each frame's due picture is turned into an RGB texture (yuv.rs) that is drawn where the still was, through
//! the same view (zoom, pan, fit).
//!
//! The controls bar floats at the bottom of the photo like the page bar: play/pause, the time, the seek bar (a
//! picture of where the pointer is above it, from a second decoder: `player::Preview`), volume, and a Settings menu of speed and loop.
//! It fades once the pointer has been still for a moment while the video plays, and stays while it's paused.
//!
//! Keys: Space, or a click on the video, plays/pauses (a click flashes a
//! play or pause in the middle); a double-click undoes the click and resets the zoom when zoomed or panned, else
//! goes in or out of fullscreen; K pauses; L plays, then 2x, 4x; J slows back down, then plays
//! backwards (2x, 4x again; L slows that, then plays forwards); `,` / `.` step a picture; Shift+Left/Right jump 5 s (Left/Right alone go to the previous/next file); M mutes; Up/Down (when the explorer isn't shown) and
//! the wheel over the video change the volume (Ctrl+wheel zooms).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::Interface;

use super::*;
use crate::audio::AudioPlayer;
use crate::imaging::video::{Chapter, Info, Track};
use crate::motion::Ease;
use crate::player::{Due, Player, Preview};
use crate::yuv::{self, Converter, Look};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};

/// The hardware device couldn't be made: videos play from the CPU on WARP rather than wait for it.
pub(super) static HW_FAILED: AtomicBool = AtomicBool::new(false);

/// What a jump (Shift+Left/Right; J and L for sound) moves. Left/Right alone go to the previous/next file.
const JUMP_US: i64 = 5_000_000;
/// The bar fades this long after the pointer last moved, while the video plays.
const BAR_IDLE: Duration = Duration::from_millis(1500);
/// The speed menu's choices.
pub(super) const SPEEDS: [f64; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// The seek line's and the volume's thickness at rest (`grip` has the rest of their sizes).
const LINE_H: f32 = 4.0;
/// What the tallest handle and some air take over the seek line: the preview sits above that.
const HEAD_ROOM: f32 = 16.0;
/// A slider's position moving further than this at once (DIPs) glides there; a video's also has to skip this long.
const JUMP_DIP: f32 = 8.0;
const JUMP_TIME_US: i64 = 400_000;
/// The gap cut in the seek line where a chapter starts.
const CHAPTER_GAP: f32 = 3.0;
const VOLUME_W: f32 = 110.0;
/// Between two buttons of the row, and the least between its left and right halves.
const BTN_GAP: f32 = 2.0;
const HALVES_GAP: f32 = 12.0;
/// The shade on the picture under the controls: how tall, and its stops (from its top down).
const SHADE_H: f32 = 160.0;
const SHADE: [(f32, f32); 6] = [(0.0, 0.0), (0.12, 0.04), (0.3, 0.22), (0.5, 0.5), (0.7, 0.7), (1.0, 0.84)];
/// A picture smaller than this on screen has its controls across the bottom of its room, not on it.
const ON_PICTURE_W: f32 = 200.0;
const ON_PICTURE_H: f32 = 120.0;
/// The least room a chapter's name is shown in.
const NAME_MIN: f32 = 60.0;
/// The hover preview's box, in DIPs.
const PREVIEW_W: f32 = 208.0;
const PREVIEW_H: f32 = 117.0;
/// Where a video counts as finished (no resume) or barely started.
const RESUME_MARGIN_US: i64 = 10_000_000;
const RESUME_CAP: usize = 200;
/// The play/pause flashed over a clicked video: how long it fades, and its rounded square.
const FLASH: Duration = Duration::from_millis(450);
const FLASH_D: f32 = 84.0;
const FLASH_R: f32 = 18.0;
/// Which the flash shows (the play and pause code points, though it draws them as shapes).
const PLAY_GLYPH: u16 = 0xE768;
const PAUSE_GLYPH: u16 = 0xE769;

/// The seek bar held down: where it's held, the last seek sent while dragging (and whether it was exact), and
/// whether it was playing.
struct Scrub {
    at: i64,
    sent: Option<i64>,
    exact: bool,
    was_playing: bool,
}

/// Dragging the seek bar closer than this to where the picture is seeks to the exact picture (slowly: almost frame by
/// frame); further, to the keyframe first (at once), then exactly once that's up.
const SCRUB_EXACT_US: i64 = 2_000_000;

pub(super) struct VideoView {
    pub path: PathBuf,
    /// An audio file (app/audio.rs draws it): its engine plays sound only.
    pub audio: bool,
    pub(super) player: Option<Engine>,
    /// On the current device; dropped when it changes.
    conv: Option<Converter>,
    bitmap: Option<ID2D1Bitmap1>,
    /// It couldn't be opened: the still stays.
    pub(super) failed: bool,
    /// How to open again after a device change or another track picked: where it was, playing, how fast.
    resume: Option<Resume>,
    /// The speed to go back to once it has opened again (negative: backwards).
    speed: Option<f64>,
    /// Its file was moved and its place kept under the new path: nothing is kept under the old one.
    moved: bool,
    /// The volume and mute its player was last told.
    volume: (f32, bool),
    /// The audio stream picked from the context menu (a `Track::stream`), None: the file's best.
    audio_track: Option<i32>,
    /// The video stream picked from the context menu, None: the file's best.
    video_track: Option<i32>,
    /// Whether the loop setting makes this one loop, once the player has opened (its length decides).
    auto_loop: Option<bool>,
    scrub: Option<Scrub>,
    /// The seek bar's previews: made the first time the pointer is over it.
    preview: Option<Preview>,
    /// The newest preview: the time asked for, the picture and its size in DIPs.
    still: Option<(i64, ID2D1Bitmap1, f32, f32)>,
    /// The seek bar and the volume as drawn: their jumps glide.
    seek_slide: Slide,
    volume_slide: Slide,
    /// The loop button, once pressed; until then the setting decides.
    looping: Option<bool>,
    /// The picture is SDR Rec. 709 (clamped to SDR white under scRGB like a photo); HDR and wide-gamut ones aren't.
    sdr: bool,
    /// A click's play/pause glyph in the middle, and when it was clicked.
    flash: Option<(u16, Instant)>,
    /// The pointer is hidden (fullscreen, playing, the bar gone).
    cursor_hidden: bool,
    stats: Stats,
    /// Its subtitles (subtitles.rs).
    pub(super) subs: super::subtitles::SubView,
    /// The controls bar's top and how far it has faded in, as last drawn (subtitles keep clear of it).
    pub(super) bar_top: Option<(f32, f32)>,
    /// A motion photo's video (app/motionphoto.rs): it plays over the still, with no bar, keys, loop or resume point.
    pub(super) motion: bool,
    /// Stopped, and not played since: out of Windows' media controls.
    stopped: bool,
}

/// Where a player that's opened again goes on from.
struct Resume {
    at: i64,
    play: bool,
    /// Negative: backwards.
    speed: f64,
}

impl VideoView {
    /// A view of `path` playing a motion photo's video: held (no loop, it ends) or in video mode (`open`: as any
    /// short video, it loops by the setting).
    pub(super) fn for_motion(path: PathBuf, open: bool) -> VideoView {
        VideoView {
            audio: false,
            path,
            player: None,
            conv: None,
            bitmap: None,
            failed: false,
            resume: Some(Resume { at: 0, play: true, speed: 1.0 }),
            speed: None,
            moved: false,
            volume: (0.0, false),
            audio_track: None,
            video_track: None,
            auto_loop: if open { None } else { Some(false) },
            scrub: None,
            preview: None,
            still: None,
            seek_slide: Slide::new(),
            volume_slide: Slide::new(),
            looping: if open { None } else { Some(false) },
            sdr: true,
            flash: None,
            cursor_hidden: false,
            stats: Stats::default(),
            subs: Default::default(),
            bar_top: None,
            motion: true,
            stopped: false,
        }
    }
}

/// How the UI thread kept up while it played, for the trace.
#[derive(Default)]
struct Stats {
    pictures: u32,
    convert_ms: f64,
    convert_max_ms: f64,
}

/// The refresh rate of the monitor `hwnd` is on, in Hz (read again every couple of seconds, or when the window
/// moves to another monitor).
fn monitor_hz(hwnd: HWND) -> Option<f64> {
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow};
    thread_local! {
        static HZ: Cell<Option<(isize, f64, Instant)>> = const { Cell::new(None) };
    }
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if let Some((m, hz, at)) = HZ.get() {
        if m == mon.0 as isize && at.elapsed() < Duration::from_secs(2) {
            return Some(hz);
        }
    }
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe {
        if !GetMonitorInfoW(mon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return None;
        }
        if !EnumDisplaySettingsW(windows::core::PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return None;
        }
    }
    let hz = dm.dmDisplayFrequency as f64;
    if hz < 20.0 {
        return None; // 0 or 1: "the hardware's default"
    }
    HZ.set(Some((mon.0 as isize, hz, Instant::now())));
    Some(hz)
}

/// Waits for the next vblank of the monitor the window is on, as a presented frame would (`Present(1)`), without
/// drawing one: the pause between a video's pictures. False when it couldn't (no output found, or the wait returned
/// at once): the caller draws a frame instead, so a failing wait can never spin the UI thread.
pub(super) fn wait_vblank(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput};
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    thread_local! {
        static OUTPUT: RefCell<Option<(isize, IDXGIOutput)>> = const { RefCell::new(None) };
    }
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
    let output = OUTPUT.with(|o| {
        if let Some(out) = o.borrow().as_ref().filter(|(m, _)| *m == mon).map(|(_, out)| out.clone()) {
            return Some(out);
        }
        // Every adapter's outputs: the monitor may hang off another GPU than the one drawing.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let found = (0..).map_while(|a| unsafe { factory.EnumAdapters1(a) }.ok()).find_map(|adapter| {
            (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()).find(|out| unsafe { out.GetDesc() }.is_ok_and(|d| d.Monitor.0 as isize == mon))
        })?;
        *o.borrow_mut() = Some((mon, found.clone()));
        Some(found)
    });
    let Some(output) = output else { return false };
    let t = Instant::now();
    let ok = unsafe { output.WaitForVBlank() }.is_ok();
    if !ok {
        OUTPUT.with(|o| *o.borrow_mut() = None);
    }
    // A vblank can fall a moment after the call, but a return under a quarter of a millisecond may be a wait that
    // doesn't wait: that time a frame is drawn (its Present waits), so this never spins.
    ok && t.elapsed() >= Duration::from_micros(250)
}

/// When the frame being drawn now reaches the screen (the next vblank of the monitor the window is on), the
/// refresh period there, and where the vblank's timing came from. The period is that monitor's; the phase is the
/// swap chain's last vblank, else DWM's when DWM runs at this monitor's rate (DWM's timing is the primary
/// monitor's: one can be 360 Hz, the next 165 Hz).
fn next_vblank(g: &Gfx, hwnd: HWND) -> (Instant, Duration, &'static str) {
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let now = Instant::now();
    let (mut qpc, mut freq) = (0i64, 0i64);
    unsafe {
        if QueryPerformanceCounter(&mut qpc).is_err() || QueryPerformanceFrequency(&mut freq).is_err() || freq <= 0 {
            return (now, Duration::from_millis(16), "none");
        }
    }
    let mut info = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let dwm = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.is_ok() && info.qpcRefreshPeriod > 0;
    let period = match monitor_hz(hwnd) {
        Some(hz) => (freq as f64 / hz) as i64,
        None if dwm => info.qpcRefreshPeriod as i64,
        None => freq / 60,
    }
    .max(1);
    let secs = |ticks: i64| Duration::from_secs_f64(ticks as f64 / freq as f64);
    let recent = |v: i64| v > 0 && v <= qpc && qpc - v < freq;
    let (vblank, source) = if let Some(v) = g.last_vblank_qpc().filter(|&v| recent(v)) {
        (v, "swap chain")
    } else if dwm && ((info.qpcRefreshPeriod as i64 - period).abs() as f64) < period as f64 * 0.02 && recent(info.qpcVBlank as i64) {
        (info.qpcVBlank as i64, "DWM")
    } else {
        return (now, secs(period), "none");
    };
    let next = vblank + ((qpc - vblank) / period + 1) * period;
    (now + secs(next - qpc), secs(period), source)
}

impl VideoView {
    /// A parked preview band's video (`App::video_frame_can_wait`): not playing, or its next picture isn't due by
    /// `at`. Sound in a band is due every vsync (its playhead's pace is only known while it's the one drawn).
    pub(super) fn can_wait(&self, at: Instant) -> bool {
        match self.player.as_ref().filter(|_| !self.failed) {
            Some(p) if p.animating() => !p.is_audio() && !p.picture_due(at),
            _ => true,
        }
    }

    /// A video, not sound alone, is playing.
    pub(super) fn film_playing(&self) -> bool {
        !self.failed && self.player.as_ref().is_some_and(|p| p.animating() && !p.is_audio() && !p.at_end())
    }

    /// Another colour space: a paused video's picture is converted for it (a playing one's next is anyway).
    pub(super) fn colour_changed(&mut self) {
        if let Some(Engine::Video(p)) = &mut self.player {
            p.show_again();
        }
    }

    /// Textures die with their device: so does the player's decoder (its surfaces are on it), reopened where it was.
    pub(super) fn device_lost(&mut self) {
        self.conv = None;
        self.bitmap = None;
        self.still = None;
        self.preview = None; // its decoder is on the old device too
        self.subs.device_lost();
        self.failed = false; // it may have been the device that failed
        self.reopen();
    }

    /// Lets the player go, to be opened again (another track, output or device) where it was, as fast as it was.
    fn reopen(&mut self) {
        let at = self.position();
        if let Some(p) = self.player.take() {
            // One let go before it had opened keeps what it was to go on with.
            let speed = self.speed.take().unwrap_or(if p.reverse() { -p.speed() } else { p.speed() });
            self.resume = Some(Resume { at, play: p.playing(), speed });
        }
    }

    /// A long video's place is kept (`resume.txt`), under `path` (its own, or where it's being moved to).
    pub(super) fn keep_place(&self, path: &Path) {
        if self.motion || self.moved {
            return;
        }
        let Some(p) = self.player.as_ref().filter(|p| p.info().is_some()) else { return };
        let dur = p.duration();
        if dur < settings::RESUME_MIN_SECS as i64 * 1_000_000 {
            return;
        }
        let at = self.position();
        let keep = at > RESUME_MARGIN_US && at < dur - RESUME_MARGIN_US;
        with_resume(|l| {
            let had = l.iter().any(|(q, _)| *q == path);
            if !keep && !had {
                return;
            }
            l.retain(|(q, _)| *q != path);
            if keep {
                l.push((path.to_path_buf(), at));
                if l.len() > RESUME_CAP {
                    l.drain(..l.len() - RESUME_CAP);
                }
            }
            save_resume(l);
        });
    }

    /// The time the bar shows: where the seek bar is held, else the picture on screen.
    pub(super) fn position(&self) -> i64 {
        match (&self.scrub, &self.player) {
            (Some(s), _) => s.at,
            (None, Some(p)) => p.position(),
            _ => 0,
        }
    }
}

/// The controls' sizes, for a player `w` wide (a small preview's are tighter).
#[derive(Clone, Copy)]
struct Metrics {
    /// The row off the sides, and off the bottom.
    side: f32,
    foot: f32,
    /// The strip that takes the seek line's clicks, and between it and the row.
    seek_h: f32,
    gap: f32,
    /// The row's height, which is a button's height and width; Play's width.
    btn: f32,
    play_w: f32,
}

fn metrics(w: f32) -> Metrics {
    if w < 360.0 {
        Metrics { side: 8.0, foot: 4.0, seek_h: 18.0, gap: 0.0, btn: 28.0, play_w: 30.0 }
    } else {
        Metrics { side: 16.0, foot: 6.0, seek_h: 20.0, gap: 2.0, btn: 34.0, play_w: 38.0 }
    }
}

impl Metrics {
    /// The controls' height off the bottom of what they're on.
    fn height(&self) -> f32 {
        self.seek_h + self.gap + self.btn + self.foot
    }
}

/// The band at the bottom of an audio file's room `area_w` wide that its controls take. (A video's are on its
/// picture, which keeps no room for them.)
pub(super) fn bar_band(area_w: f32) -> f32 {
    metrics(area_w).height() + 8.0
}

/// The controls' colours: white over a picture's shade in every theme, the theme's own on the page.
struct Inks {
    text: D2D1_COLOR_F,
    dim: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    played: D2D1_COLOR_F,
    over: bool,
}

impl Inks {
    fn new(over: bool) -> Inks {
        let t = theme::t();
        if over {
            Inks {
                text: gfx::rgba(0xFFFFFF, 0.96),
                dim: rgb(0xD6D7DE),
                track: gfx::rgba(0xFFFFFF, 0.34),
                played: rgb(theme::reading(t.accent, 0xFFFFFF, &[0x000000])),
                over,
            }
        } else {
            Inks { text: rgb(t.text), dim: rgb(t.label), track: rgb(t.track), played: rgb(t.accent), over }
        }
    }

    /// A button: no box until the pointer is on it or it's on. Returns its icon's colour.
    fn button(&self, g: &Gfx, r: D2D_RECT_F, on: bool, s: &ui::State) -> D2D1_COLOR_F {
        if !self.over {
            return ui::button_frame(g, r, if on { ui::Kind::Toggle(true) } else { ui::Kind::Subtle }, s);
        }
        let t = theme::t();
        if on {
            g.fill_round(r, ui::CONTROL_R, gfx::rgba(t.accent, ui::ON_DARK));
        }
        let wash = if s.pressed { 0.24 } else { 0.16 * s.hover };
        if wash > 0.0 {
            g.fill_round(r, ui::CONTROL_R, gfx::rgba(0xFFFFFF, wash));
        }
        if on { rgb(theme::mix_u32(t.accent, 0xFFFFFF, 0.75)) } else { self.text }
    }
}

/// The player's controls, laid out each frame: the seek line across the whole width, a slim row of buttons under
/// it. What doesn't fit the row is None.
struct BarLayout {
    /// All of it: the seek line's strip down to the bottom.
    bar: D2D_RECT_F,
    /// On a picture (or fullscreen's black): white, over the shade that darkens `stage`.
    over: bool,
    stage: D2D_RECT_F,
    /// The seek line, and the taller strip that takes its clicks. Always there.
    track: D2D_RECT_F,
    seek: D2D_RECT_F,
    /// A motion photo's Motion toggle, at the far left (back to photo mode).
    motion: Option<D2D_RECT_F>,
    play: D2D_RECT_F,
    stop: Option<D2D_RECT_F>,
    /// Previous and next chapter, for a video that has them.
    chapters: Option<(D2D_RECT_F, D2D_RECT_F)>,
    mute: Option<D2D_RECT_F>,
    volume: Option<D2D_RECT_F>,
    time: Option<D2D_RECT_F>,
    /// The name of the chapter playing.
    name: Option<D2D_RECT_F>,
    looping: Option<D2D_RECT_F>,
    speed: Option<D2D_RECT_F>,
    subs: Option<D2D_RECT_F>,
    settings: Option<D2D_RECT_F>,
    full: Option<D2D_RECT_F>,
}

/// What the row can hold besides Play, the first to stay first: as a player narrows they go from the end.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Full,
    Mute,
    Time,
    Settings,
    Stop,
    Subs,
    Volume,
    Loop,
    Speed,
    Chapters,
}

/// The parts of `all` (each with its width) that fit in `room`: from the first, up to the first that doesn't.
fn parts_that_fit(all: &[(Part, f32)], mut room: f32) -> Vec<Part> {
    all.iter()
        .take_while(|(_, w)| {
            room -= w;
            room >= 0.0
        })
        .map(|(p, _)| *p)
        .collect()
}

/// The bar's timecode: minutes, seconds and the picture within the second, "01:05:12", or "1:02:03:12" for a video
/// an hour or longer (to see each picture while stepping through). `fps` 0: no pictures part.
pub(super) fn timecode(us: i64, fps: f64, hours: bool) -> String {
    let us = us.max(0);
    let mut s = (us / 1_000_000) as u64;
    // The nearest picture, not the one before: screen recordings (NVIDIA's) stamp pictures 7.5 to 9 ms apart at
    // 120 fps, and rounding down gave two pictures one number and skipped the next (a step
    // that didn't move the timecode, then one that moved it two). Rounding up to a whole second carries.
    let mut f = if fps > 0.0 { ((us % 1_000_000) as f64 * fps / 1e6).round() as u64 } else { 0 };
    if fps > 0.0 && f >= fps.ceil() as u64 {
        s += 1;
        f = 0;
    }
    // Always as many picture digits as the rate needs: "00:00:091" at 120 fps, never "91" then "100".
    let d = frame_digits(fps);
    if hours { format!("{}:{:02}:{:02}:{:0d$}", s / 3600, s / 60 % 60, s % 60, f) } else { format!("{:02}:{:02}:{:0d$}", s / 60, s % 60, f) }
}

/// The picture number's digits at `fps`: two, three past 100 fps.
fn frame_digits(fps: f64) -> usize {
    if fps > 0.0 { ((fps.ceil() as u64).saturating_sub(1)).max(1).to_string().len().max(2) } else { 2 }
}

/// "1:05", "12:40", "1:02:03" (hours when the video is that long).
pub(super) fn clock_text(us: i64, hours: bool) -> String {
    let s = (us.max(0) / 1_000_000) as u64;
    if hours { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Thumbnails at least this tall get a video's length on them.
pub(super) const BADGE_MIN_H: f32 = 40.0;

/// The widest `timecode` can be for a video at `fps`: all zeros, with as many picture digits as the rate needs
/// (three past 100 fps: 2026-11-10, a 120 fps video's times were cut off).
fn timecode_template(fps: f64, hours: bool) -> String {
    format!("{}:{}", if hours { "0:00:00" } else { "00:00" }, "0".repeat(frame_digits(fps)))
}

/// Fills a slider's rounded line from its left end to `x`, square there, left out where `cuts` (each a left and
/// right edge, in order) go through it.
/// A slider's sizes with the pointer `over` it and its handle `held` (0 to 1 each).
struct Grip {
    line_h: f32,
    /// From the handle's middle to the line, either side of it.
    gap: f32,
    w: f32,
    h: f32,
}

/// The line doubles under the pointer and parts around the handle, which grows; dragged, the handle grows again and the
/// line slims a little. Whole pixels at each end of the motion.
fn grip(over: f32, held: f32) -> Grip {
    Grip { line_h: LINE_H + 4.0 * over - 2.0 * held, gap: 5.0 * over, w: 3.0 + over, h: 12.0 + 6.0 * over + 6.0 * held }
}

/// A slider between draws: a jump (a click, a chapter, the sound off) glides, a drag and playing don't lag.
struct Slide {
    /// Where it was last, 0 to 1. None: not drawn yet.
    to: Option<f32>,
    /// What's left of the jump, added to where it is.
    left: Ease<1>,
    held: bool,
    /// Where the pointer was on it last (window DIPs), for what fades out once it's gone.
    at: f32,
}

impl Slide {
    fn new() -> Slide {
        Slide { to: None, left: Ease::at([0.0]), held: false, at: 0.0 }
    }

    /// Where to draw it, being at `to`: further than `jump` from the last time, or just pressed, it sets off from where
    /// it was drawn. And whether it's still on its way.
    fn step(&mut self, to: f32, held: bool, jump: f32, now: Instant) -> (f32, bool) {
        if let Some(was) = self.to {
            let far = (to - was).abs();
            if far > 0.0 && ((held && !self.held) || (far > jump && !held)) {
                self.left = Ease::at([was + self.left.value(now)[0] - to]);
                self.left.set([0.0], now);
            }
        }
        self.to = Some(to);
        self.held = held;
        ((to + self.left.value(now)[0]).clamp(0.0, 1.0), self.left.moving(now))
    }
}

/// `line` from `from` to `to`, but for its `cuts`: round where a part of it ends, `r` where it's cut short.
fn fill_parts(g: &Gfx, line: D2D_RECT_F, cuts: &[(f32, f32)], (from, to): (f32, f32), r: f32, c: D2D1_COLOR_F) {
    let round = (line.bottom - line.top) / 2.0;
    let mut start = line.left;
    for &(end, next) in cuts.iter().chain(std::iter::once(&(line.right, line.right))) {
        let p = D2D_RECT_F { left: start.max(from), right: end.min(to), ..line };
        let w = p.right - p.left;
        if w > 0.3 {
            let fit = |r: f32| r.min(w / 2.0).min(round);
            let (a, b) = (fit(if from > start { r } else { round }), fit(if to < end { r } else { round }));
            if a == b {
                g.fill_round(p, a, c);
            } else {
                // Its halves, each with its own corners, meeting on a whole pixel.
                let mid = g.snap((p.left + p.right) / 2.0);
                g.push_clip(D2D_RECT_F { left: p.left - 1.0, top: p.top - 1.0, right: mid, bottom: p.bottom + 1.0 });
                g.fill_round(p, a, c);
                g.pop_clip();
                g.push_clip(D2D_RECT_F { left: mid, top: p.top - 1.0, right: p.right + 1.0, bottom: p.bottom + 1.0 });
                g.fill_round(p, b, c);
                g.pop_clip();
            }
        }
        start = next;
    }
}

/// The seek bar or the volume: what's `done` up to its upright handle at `x`, the rest past it, and a light fill on
/// from there to the pointer at `at` (where a click would put it). `line` is the line at rest.
#[allow(clippy::too_many_arguments)]
fn draw_slider(g: &Gfx, line: D2D_RECT_F, cuts: &[(f32, f32)], x: f32, at: f32, over: f32, held: f32, ink: &Inks, done: D2D1_COLOR_F) {
    let k = grip(over, held);
    let y = (line.top + line.bottom) / 2.0;
    let head = rect(g.snap((x - k.w / 2.0).clamp(line.left, (line.right - k.w).max(line.left))), y - k.h / 2.0, k.w, k.h);
    let mid = head.left + k.w / 2.0;
    let bar = D2D_RECT_F { top: y - k.line_h / 2.0, bottom: y + k.line_h / 2.0, ..line };
    let end = 2.0 * over;
    fill_parts(g, bar, cuts, (mid + k.gap, bar.right), end, ink.track);
    let light = 0.28 * over * (1.0 - held);
    if light > 0.0 {
        fill_parts(g, bar, cuts, (mid + k.gap, at.min(bar.right)), end, D2D1_COLOR_F { a: light, ..ink.text });
    }
    fill_parts(g, bar, cuts, (bar.left, mid - k.gap), end, done);
    g.fill_round(head, k.w / 2.0, ink.text);
}

/// A video's length in the bottom-right corner of its thumbnail `r`: white on a dark pill, as file managers do.

pub(super) fn draw_duration_badge(g: &Gfx, r: D2D_RECT_F, us: i64) {
    let text = clock_text(us, us >= 3_600_000_000);
    let w = g.measure_tabular(&wide(&text), &g.fonts.caption).ceil() + 8.0;
    let h = 16.0;
    if w + 8.0 > r.right - r.left {
        return;
    }
    let b = rect(g.snap(r.right - 4.0 - w), g.snap(r.bottom - 4.0 - h), w, h);
    g.fill_round(b, 3.0, gfx::rgba(0x000000, 0.72));
    g.text_tabular(&wide(&text), &g.fonts.caption, b, gfx::rgba(0xFFFFFF, 0.95), Align::Center);
}

/// A play badge in the middle of a video's or GIF's thumbnail `r`: a dark disc with a white
/// triangle, sized to the thumbnail, the triangle nudged right as the click flash's is.
pub(super) fn draw_play_badge(g: &Gfx, r: D2D_RECT_F) {
    // Most of the thumbnail's height (it was tiny).
    let d = ((r.bottom - r.top).min(r.right - r.left) * 0.8).clamp(15.0, 48.0);
    let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
    let disc = rect(cx - d / 2.0, cy - d / 2.0, d, d);
    g.fill_round(disc, d / 2.0, gfx::rgba(0x000000, 0.6));
    let (w, h) = (d * 0.4, d * 0.46);
    let left = cx - w * 0.42;
    g.fill_rounded_polygon(&[(left, cy - h / 2.0), (left + w, cy), (left, cy + h / 2.0)], (d * 0.06).max(0.5), gfx::rgba(0xFFFFFF, 0.95));
}

fn speed_text(s: f64) -> String {
    let t = format!("{s}");
    format!("{t}\u{00D7}")
}

/// A speed as the menus name it.
fn speed_name(s: f64) -> String {
    if s == 1.0 { "Normal".to_string() } else { speed_text(s) }
}

/// Said as J takes it backwards: "Backwards", "Backwards 2×".
fn reverse_text(s: f64) -> String {
    if s == 1.0 { "Backwards".to_string() } else { format!("Backwards {}", speed_text(s)) }
}

// --- Where long videos were left: `resume.txt` in the data dir, `<µs>\t<path>` a line, newest last ---

thread_local! {
    static RESUME: RefCell<Option<Vec<(PathBuf, i64)>>> = const { RefCell::new(None) };
}

fn resume_file() -> Option<PathBuf> {
    settings::data_dir().map(|d| d.join("resume.txt"))
}

fn with_resume<R>(f: impl FnOnce(&mut Vec<(PathBuf, i64)>) -> R) -> R {
    RESUME.with(|r| {
        let mut r = r.borrow_mut();
        let list = r.get_or_insert_with(|| {
            let text = resume_file().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
            text.lines()
                .filter_map(|l| {
                    let (us, path) = l.split_once('\t')?;
                    Some((PathBuf::from(path), us.parse().ok()?))
                })
                .collect()
        });
        f(list)
    })
}

fn save_resume(list: &[(PathBuf, i64)]) {
    let Some(file) = resume_file() else { return };
    let text: String = list.iter().map(|(p, us)| format!("{us}\t{}\n", p.display())).collect();
    let _ = std::fs::write(file, text);
}

/// `from` (a file, or a folder with files in the list) is now `to`; whether anything changed.
fn resume_moved(list: &mut [(PathBuf, i64)], from: &Path, to: &Path) -> bool {
    let mut moved = false;
    for (p, _) in list {
        if let Some(n) = crate::explorer::rebase(p, from, to) {
            *p = n;
            moved = true;
        }
    }
    moved
}

fn resume_point(path: &Path) -> Option<i64> {
    with_resume(|l| l.iter().find(|(p, _)| p == path).map(|&(_, us)| us))
}

impl App {
    /// After every navigation: a video on screen gets a player; anything else drops the last one.
    pub(super) fn sync_video(&mut self) {
        // A motion photo's video comes and goes with its photo (sync_motion).
        if self.video.as_ref().is_some_and(|v| v.motion) {
            return;
        }
        let kind = |p: &Path| format::of_path(p);
        let want = self.current_path().filter(|_| !self.viewer.held()).filter(|p| matches!(kind(p), format::Format::Video | format::Format::Audio)).map(Path::to_path_buf);
        if self.video.as_ref().is_some_and(|v| Some(&v.path) == want.as_ref()) {
            return;
        }
        self.leave_video();
        let Some(path) = want else {
            self.video = None;
            return;
        };
        if self.settings.video_start_muted && !self.settings.video_muted && kind(&path) == format::Format::Video {
            self.settings.video_muted = true;
            settings::save(&self.settings);
        }
        self.video_moved = Instant::now(); // the bar shows a moment as it opens
        let audio = kind(&path) == format::Format::Audio;
        self.video = Some(VideoView {
            audio,
            path,
            player: None,
            conv: None,
            bitmap: None,
            failed: false,
            resume: None,
            speed: None,
            moved: false,
            volume: (0.0, false),
            audio_track: None,
            video_track: None,
            auto_loop: None,
            scrub: None,
            preview: None,
            still: None,
            seek_slide: Slide::new(),
            volume_slide: Slide::new(),
            looping: None,
            sdr: true,
            flash: None,
            cursor_hidden: false,
            stats: Stats::default(),
            subs: Default::default(),
            bar_top: None,
            motion: false,
            stopped: false,
        });
    }

    /// A file or folder was renamed: an open video keeps playing under its new path (the decoder holds a handle,
    /// not a name), and resume points follow.
    pub(super) fn video_renamed(&mut self, from: &Path, to: &Path) {
        self.each_video(|v| {
            if let Some(n) = crate::explorer::rebase(&v.path, from, to) {
                v.path = n;
            }
        });
        with_resume(|l| {
            if resume_moved(l, from, to) {
                save_resume(l);
            }
        });
    }

    /// A file or folder was moved to another folder: resume points follow, and an open video's place is kept for
    /// where it went (the preview goes on to another file).
    pub(super) fn video_moved_to(&mut self, from: &Path, to: &Path) {
        with_resume(|l| {
            if resume_moved(l, from, to) {
                save_resume(l);
            }
        });
        if self.settings.video_resume {
            self.each_video(|v| {
                if let Some(n) = crate::explorer::rebase(&v.path, from, to) {
                    v.keep_place(&n);
                    v.moved = true;
                }
            });
        }
    }

    /// Every video this window has open: the preview's with the keys, and the other panes'.
    pub(super) fn each_video(&mut self, mut f: impl FnMut(&mut VideoView)) {
        if let Some(v) = self.video.as_mut() {
            f(v);
        }
        for b in self.dual.iter_mut().flat_map(|d| &mut d.bands) {
            if let Some(v) = b.preview.video_mut() {
                f(v);
            }
        }
    }

    /// The window is going: long videos in every pane remember where they were.
    pub(super) fn keep_places(&mut self) {
        if self.settings.video_resume {
            self.each_video(|v| v.keep_place(&v.path));
        }
    }

    /// The video going away (another file, the window closing): a long one remembers where it was left.
    pub(super) fn leave_video(&mut self) {
        let Some(v) = self.video.take() else { return };
        if v.motion {
            return;
        }
        let s = &v.stats;
        if s.pictures > 0 {
            crate::trace::mark(format!(
                "video: UI drew {} pictures; picture to texture {:.2} ms average, {:.2} max",
                s.pictures,
                s.convert_ms / s.pictures as f64,
                s.convert_max_ms
            ));
        }
        if self.settings.video_resume {
            v.keep_place(&v.path);
        }
    }

    /// For Copy: the video stream showing (None: the file's best) and the time of the picture on screen, while a
    /// video (not an audio file) is showing.
    pub(super) fn video_copy_spot(&self) -> Option<(Option<i32>, i64)> {
        if !self.video_shown() || self.audio_shown() {
            return None;
        }
        self.video.as_ref().map(|v| (v.video_track, v.position()))
    }

    /// A video is the current file (its keys and wheel apply, even before its first picture).
    pub(super) fn video_shown(&self) -> bool {
        self.placeholder.is_none() && self.video.as_ref().is_some_and(|v| !v.failed && (!v.motion || !self.motion_held))
    }

    /// The slideshow's dwell is up but this video is still opening or playing: it waits for the end.
    pub(super) fn video_holds_slideshow(&self) -> bool {
        self.video_shown() && self.video.as_ref().and_then(|v| v.player.as_ref()).is_none_or(|p| p.info().is_none() || !p.at_end())
    }

    /// Frames are moving, the player is still coming up, or a preview is on its way: draw again next vsync.
    pub(super) fn video_animating(&self) -> bool {
        self.video.as_ref().is_some_and(|v| {
            !v.failed && (v.flash.is_some() || v.player.is_none() || v.scrub.as_ref().is_some_and(|s| s.sent != Some(s.at) || !s.exact))
        })
    }

    /// Playing, or the first picture still to come: a frame only when the next picture is due
    /// (`video_frame_can_wait`), the vsyncs between waited out without drawing.
    pub(super) fn video_playing_frames(&self) -> bool {
        self.video.as_ref().is_some_and(|v| !v.failed && v.player.as_ref().is_some_and(|p| p.animating()))
    }

    /// Subtitles or the hover preview still on their threads: looked at again on the poll timer (`TIMER_POLL`).
    pub(super) fn video_waiting(&self) -> bool {
        self.video.as_ref().is_some_and(|v| !v.failed && (v.subs.busy || v.preview.as_ref().is_some_and(|p| p.busy())))
    }

    /// A frame for the video alone may wait: its next picture isn't due by the coming vsync (nothing else asked for
    /// a frame: see `App::paint`).
    pub(super) fn video_frame_can_wait(&self) -> bool {
        let Some(g) = self.gfx.as_ref() else { return false };
        let (at, _, source) = next_vblank(g, self.hwnd);
        if source == "none" {
            return false;
        }
        let own = match self.video.as_ref().filter(|v| !v.failed).and_then(|v| v.player.as_ref()) {
            Some(p) if p.animating() && p.is_audio() => !self.audio_due(p, at),
            Some(p) if p.animating() => !p.picture_due(at),
            _ => true,
        };
        // Another preview band's video too (it drew every vsync before).
        own && self.dual.as_ref().is_none_or(|d| d.bands.iter().enumerate().all(|(j, b)| !self.band_shown(j) || b.preview.video_can_wait(at)))
    }

    /// Sound playing alone: by `at` its playhead will have moved a device pixel on the waveform or the seek bar, or
    /// 1/30 s gone by (its clock shows hundredths), since the last frame (which drew every vsync before:
    /// 2026-12-15, performance audit).
    fn audio_due(&self, p: &Engine, at: Instant) -> bool {
        const CLOCK_STEP_US: f64 = 1e6 / 30.0;
        let Some((drawn, mut us_per_px)) = self.audio_pace.get() else { return true };
        if let Some(r) = self.hits.rect_of(Hit::VideoSeek) {
            let w = ((r.right - r.left) * self.scale()).max(1.0) as f64;
            us_per_px = us_per_px.min(p.duration().max(0) as f64 / w);
        }
        let ahead = at.saturating_duration_since(Instant::now()).as_micros() as i64;
        let pos = p.position() + ahead;
        (pos - drawn).abs() as f64 >= us_per_px.clamp(1.0, CLOCK_STEP_US)
    }

    /// Before the frame begins (Direct2D isn't mid-draw): opens the player once the device is right, and turns
    /// the picture due now into the bitmap drawn this frame.
    pub(super) fn prepare_video(&mut self, g: &Gfx) {
        // A file Looker can't show covering the video (the explorer opened it) stops it, as another file would; it
        // starts again when the video's back.
        if self.placeholder.is_some() {
            if self.video.is_some() {
                self.leave_video();
            }
            return;
        }
        self.sync_motion();
        self.sync_video();
        let slideshow = self.slideshow.running;
        // Videos and audio open paused: played by hand in the preview (2026-11-17; GIFs still animate, as the
        // viewer's). A slideshow plays every video (to its end, without looping). A Looker View window plays each
        // file it shows at once, as the viewer always has: opened from the explorer or Windows, or stepped to.
        let (volume, muted, autoplay) = (self.settings.video_volume, self.sound_off(), slideshow || self.view_only);
        let (loop_secs, resume_on) = (self.settings.video_loop_secs, self.settings.video_resume);
        let mut toast = None;
        let vouched = self.host_vouches();
        // One that can't play has no end for the slideshow to wait for.
        if slideshow && self.slideshow.video_wait && self.video.as_ref().is_some_and(|v| v.failed) {
            self.video_ended_in_slideshow();
        }
        let Some(v) = self.video.as_mut().filter(|v| !v.failed) else { return };
        if v.player.is_none() {
            // The player's decoder is a decode host's session (mediahost.rs), so it opens at once; only a file that
            // already crashed one is refused.
            if vouched == Some(false) {
                v.failed = true;
                self.invalidate();
                return;
            }
            // The first ~200 ms after launch draw on WARP: wait for the hardware device to decode on its GPU.
            if !v.audio && g.is_warp() && !HW_FAILED.load(Ordering::Relaxed) {
                return;
            }
            let dev = if g.is_warp() { std::ptr::null_mut() } else { g.d3d().as_raw() };
            let (at, play) = match v.resume.take() {
                Some(r) => {
                    v.speed = (r.speed != 1.0).then_some(r.speed);
                    (r.at, r.play && r.speed > 0.0)
                }
                None => match resume_point(&v.path).filter(|_| resume_on) {
                    Some(at) => {
                        toast = Some(format!("Resuming at {}", clock_text(at, at >= 3_600_000_000)));
                        (at, autoplay)
                    }
                    None => (0, autoplay),
                },
            };
            let mut p = if v.audio {
                Engine::Audio(AudioPlayer::open(&v.path, v.audio_track, play, volume, muted))
            } else {
                Engine::Video(Player::open_track(&v.path, gfx::Sendable(dev), play, volume, muted, v.video_track, v.audio_track, self.settings.video_passthrough))
            };
            if at > 0 {
                p.seek(at, true);
            }
            v.player = Some(p);
            v.volume = (volume, muted);
        }
        let p = v.player.as_mut().unwrap();
        // Set from another pane or window.
        if v.volume != (volume, muted) {
            v.volume = (volume, muted);
            p.set_volume(volume, muted);
        }
        // Its decoder crashed in its decode host (mediahost.rs): the player goes, and the viewer says so (the file is
        // set aside: draw_cant_display).
        if p.crashed() {
            v.failed = true;
            v.player = None;
            // (A Live Photo's is only the video: its photo stays, `sync_motion`.)
            if !v.motion {
                self.viewer.shown = None;
                self.viewer.error = Some(crate::decodehost::CRASHED.into());
            }
            self.invalidate();
            return;
        }
        match p.poll_open() {
            None => {}
            Some(Err(_)) => {
                v.failed = true; // the still stays
                self.invalidate();
                return;
            }
            Some(Ok(())) => {
                let dur = p.duration();
                // Short videos loop like animations; sounds don't (the loop button still loops one).
                let auto = *v.auto_loop.get_or_insert(!v.audio && (loop_secs == u32::MAX || (dur > 0 && dur < loop_secs as i64 * 1_000_000)));
                let want = v.looping.unwrap_or(auto) && !slideshow;
                if p.looping() != want {
                    p.set_looping(want);
                }
                if p.no_picture() {
                    v.failed = true; // it opened, but nothing in it can be shown
                    self.invalidate();
                    return;
                }
                // Opened again: as fast as it was, or backwards (once there's a picture to go back from).
                match v.speed {
                    Some(s) if s > 0.0 => {
                        p.set_speed(s);
                        v.speed = None;
                    }
                    Some(s) => {
                        p.play_reverse(-s);
                        if p.reverse() {
                            v.speed = None;
                        }
                    }
                    None => {}
                }
            }
        }
        let ended = slideshow && self.slideshow.video_wait && v.player.as_ref().is_some_and(|p| p.at_end());
        if ended {
            self.video_ended_in_slideshow();
        }
        if let Some(t) = toast {
            self.show_toast(t, false);
        }
        let Some(v) = self.video.as_mut() else { return };
        let Some(p) = v.player.as_mut() else { return };
        if p.info().is_none() {
            return;
        }
        // Scrubbing: the next seek once the last one's picture is up.
        if let Some(s) = &mut v.scrub {
            let refine = s.sent == Some(s.at) && !s.exact; // a keyframe seek landed: now the exact picture
            if (s.sent != Some(s.at) || refine) && (s.sent.is_none() || p.settled()) {
                // Exact while it's close and quick (forward, cached, a CPU decoder); else the keyframe at once and
                // the exact picture once the pointer rests.
                let exact = refine || ((s.at - p.position()).abs() < SCRUB_EXACT_US && p.exact_is_quick(s.at));
                p.seek(s.at, exact);
                s.sent = Some(s.at);
                s.exact = exact;
            }
        }
        if let Some(s) = v.preview.as_ref().and_then(|p| p.take()) {
            if let Ok(b) = g.bitmap(s.width, s.height, &s.bgra) {
                v.still = Some((s.asked, b, s.width as f32, s.height as f32));
            }
        }
        // The picture for the vsync this frame will be shown at: picked by the clock at that moment, not at
        // whenever this frame happened to start (which wanders, and at 165 Hz flipped pictures a vsync early or late).
        // (Frames come only when a picture is due, not every vsync: pictures shown late are the player's "skipped".)
        let (shown_at, period, timing) = next_vblank(g, self.hwnd);
        let Some(due) = p.due(shown_at) else { return };
        let Some(info) = p.info() else { return };
        // The display size, scaled by how the picture compares with the size the headers gave (a 1080p stream can
        // be stored 1088 high): square pixels and upright, as the still was.
        let (pw, ph) = (due.picture.width.max(1) as f64, due.picture.height.max(1) as f64);
        let (cw, ch) = (info.coded_width.max(1) as f64, info.coded_height.max(1) as f64);
        let (dw, dh) = if matches!(info.rotation, 90 | 270) {
            (info.width as f64 * ph / ch, info.height as f64 * pw / cw)
        } else {
            (info.width as f64 * pw / cw, info.height as f64 * ph / ch)
        };
        let cap = g.max_bitmap_size().max(1);
        let (w, h) = ((dw.round().max(1.0) as u32).min(cap), (dh.round().max(1.0) as u32).min(cap));
        // The picture's own colour tags, else the container's (2 = unspecified).
        let tag = |own: i32, stream: i32| if own != 2 && own != 0 { own } else { stream };
        let (transfer, primaries) = (tag(due.picture.transfer, info.transfer), tag(due.picture.primaries, info.primaries));
        let space = g.space();
        let white = space.is_scrgb().then(|| space.white_scale());
        // Only HDR asks for the panel's peak (its first reading costs ~12 ms).
        let headroom = if yuv::is_hdr(transfer) { space.headroom() } else { 1.0 };
        let look = Look { white, headroom, transfer, primaries };
        v.sdr = !yuv::is_wide(transfer, primaries);
        if v.conv.is_none() {
            match Converter::new(g.d3d()) {
                Ok(c) => v.conv = Some(c),
                Err(e) => {
                    crate::trace::mark(format!("video: {e}"));
                    v.failed = true;
                    self.invalidate();
                    return;
                }
            }
        }
        if v.bitmap.is_none() {
            let f = &due.picture;
            crate::trace::mark(format!(
                "video: first picture {}x{} layout {} planes {} {}-bit (shift {}) chroma {}/{} matrix {} full {}{}; {look:?}",
                f.width,
                f.height,
                f.layout,
                f.nplanes,
                f.bit_depth,
                f.shift,
                f.chroma_w_shift,
                f.chroma_h_shift,
                f.matrix,
                f.full_range,
                if f.uploaded.is_some() { ", uploaded by the decode thread" } else { "" }
            ));
            crate::trace::mark(format!("video: vsyncs every {:.2} ms, timed by the {timing}", period.as_secs_f64() * 1000.0));
        }
        let conv = v.conv.as_mut().unwrap();
        let t = Instant::now();
        let converted = conv.convert(&due.picture, due.picture.uploaded.as_ref(), info.rotation, w, h, &look);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        v.stats.pictures += 1;
        v.stats.convert_ms += ms;
        v.stats.convert_max_ms = v.stats.convert_max_ms.max(ms);
        match converted {
            Ok(remade) => {
                if remade || v.bitmap.is_none() {
                    let format = if white.is_some() { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM };
                    v.bitmap = conv.out.as_ref().and_then(|o| g.texture_bitmap(&o.texture, format).ok());
                }
            }
            Err(e) => crate::trace::mark(format!("video: picture: {e}")),
        }
    }

    /// The current picture, to draw instead of the still, and whether it's SDR (see `VideoView::sdr`).
    pub(super) fn video_bitmap(&self) -> Option<(ID2D1Bitmap1, bool)> {
        // A motion video going back to photo mode: the still, at once.
        let shows = |v: &&VideoView| !v.motion || self.motion_open || self.motion_held;
        self.video.as_ref().filter(|_| self.placeholder.is_none()).filter(shows).and_then(|v| Some((v.bitmap.clone()?, v.sdr)))
    }

    pub(super) fn player(&mut self) -> Option<&mut Engine> {
        let held = self.motion_held;
        self.video.as_mut().filter(|v| !v.failed && (!v.motion || !held)).and_then(|v| v.player.as_mut()).filter(|p| p.info().is_some())
    }

    /// The status row's facts about the video playing (frame rate, codec...), once it has opened.
    pub(super) fn video_status(&self) -> Vec<(u8, String)> {
        match self.player_ref() {
            Some(Engine::Audio(a)) => a.facts.as_ref().map(|f| vec![(1, crate::imaging::audio::format_line(f)), (2, crate::imaging::video::duration_text(a.duration()))]).unwrap_or_default(),
            p => p.and_then(|p| p.info()).map(crate::imaging::video::status_parts).unwrap_or_default(),
        }
    }

    pub(super) fn player_ref(&self) -> Option<&Engine> {
        self.video.as_ref().filter(|v| !v.failed && (!v.motion || !self.motion_held)).and_then(|v| v.player.as_ref()).filter(|p| p.info().is_some())
    }

    pub(super) fn video_volume_by(&mut self, delta: f32) {
        self.set_video_volume(self.settings.video_volume + delta, true);
    }

    /// The wheel over a video, its bar or a song's lanes: the volume by Settings' step a notch (`wheel_volume`).
    pub(super) fn volume_wheel(&mut self, delta: f32) {
        let percent = wheel_percent(&mut self.volume_acc, delta, self.settings.wheel_volume);
        if percent != 0.0 {
            self.video_volume_by(percent / 100.0);
        }
    }

    /// Whether the sound is off, as the speaker button shows it. Browse mode doesn't change it.
    pub(super) fn video_muted(&self) -> bool {
        self.settings.video_muted
    }

    /// What the players are told: the setting, or always off under LOOKER_MUTE=1, so test runs stay silent
    /// whatever the volume setting while the controls still look as they would (screenshots).
    fn sound_off(&self) -> bool {
        static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.video_muted() || *FORCED.get_or_init(|| std::env::var_os("LOOKER_MUTE").is_some())
    }

    fn set_video_volume(&mut self, v: f32, toast: bool) {
        self.settings.video_volume = (v.clamp(0.0, 1.0) * 100.0).round() / 100.0;
        self.settings.video_muted = false;
        self.apply_volume();
        if toast {
            self.show_video_toast(format!("Volume {:.0}%", self.settings.video_volume * 100.0));
        }
    }

    fn apply_volume(&mut self) {
        let (v, m) = (self.settings.video_volume, self.sound_off());
        if let Some(p) = self.player() {
            p.set_volume(v, m);
        }
        settings::save(&self.settings);
    }

    /// M, the speaker button.
    fn toggle_mute(&mut self) {
        self.settings.video_muted = !self.settings.video_muted;
        self.apply_volume();
        // Said as the volume keys say theirs.
        let text = if self.settings.video_muted { "Muted".to_string() } else { format!("Unmuted, volume {:.0}%", self.settings.video_volume * 100.0) };
        self.show_video_toast(text);
    }

    /// Plays the video on screen if it's paused.
    pub(super) fn video_play(&mut self) {
        if let Some(p) = self.player().filter(|p| !p.playing()) {
            p.set_playing(true);
            self.invalidate();
        }
    }

    /// Space, a click on the video, the play button.
    pub(super) fn video_toggle_play(&mut self) {
        if let Some(p) = self.player() {
            let play = !p.playing();
            p.set_playing(play);
            self.video_moved = Instant::now();
            self.invalidate();
        }
    }

    /// A click on the video, or Space: plays or pauses, and flashes which in the middle.
    pub(super) fn video_click(&mut self) {
        self.video_toggle_play();
        let playing = self.player_ref().map(|p| p.playing());
        if let (Some(v), Some(playing)) = (self.video.as_mut(), playing) {
            v.flash = Some((if playing { PLAY_GLYPH } else { PAUSE_GLYPH }, Instant::now()));
        }
    }

    /// A double-click on the video at (`x`, `y`): its first click's play/pause undone (and its flash dropped), then
    /// Viewer's "Double-click a video": full screen (back to fit first when zoomed or panned), or
    /// between fit and 100 % as a photo's.
    pub(super) fn video_double_click(&mut self, x: f32, y: f32) {
        self.video_toggle_play();
        if let Some(v) = self.video.as_mut() {
            v.flash = None;
        }
        if self.settings.dblclick_video_zoom {
            let (ax, ay) = self.zoom_anchor(x, y);
            self.view.toggle_fit_actual(ax, ay);
            self.after_zoom();
        } else {
            self.fit_or_fullscreen();
        }
        self.invalidate();
    }

    /// A double-click's full screen: back to fit when zoomed or panned, else into or out of full screen.
    pub(super) fn fit_or_fullscreen(&mut self) {
        if self.view.has_content() && !self.view.at_fit_position() {
            self.view.fit();
            self.after_zoom();
        } else {
            self.toggle_fullscreen();
        }
        self.invalidate();
    }

    /// The click's play/pause: a dark rounded square with a solid play (rounded) or pause, fading out.
    pub(super) fn draw_video_flash(&mut self, g: &Gfx) {
        let area = self.image_area();
        // The middle of where the video fits (above the bar's band).
        let (_, vh) = self.view_size();
        let Some(v) = self.video.as_mut() else { return };
        let Some((glyph, at)) = v.flash else { return };
        let t = at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
        if t >= 1.0 {
            v.flash = None;
            return;
        }
        let (cx, cy) = (g.snap((area.left + area.right) / 2.0), g.snap(area.top + vh as f32 / 2.0));
        let disc = rect(cx - FLASH_D / 2.0, cy - FLASH_D / 2.0, FLASH_D, FLASH_D);
        // Held, then gone: most of the fade comes at the end. Only the opacity changes (it used to grow too, and
        // the disc and glyph re-snapped to the pixels every frame: it shook).
        g.push_fade(1.0 - t * t, 1.0, cx, cy);
        g.fill_round(disc, FLASH_R, gfx::rgba(0x000000, 0.72));
        // A slight white edge.
        ui::stroke(g, disc, FLASH_R, gfx::rgba(0xFFFFFF, 0.22));
        let ink = gfx::rgba(0xFFFFFF, 1.0);
        if glyph == PLAY_GLYPH {
            // Optically centred: halfway between its ink box centred (which looked left) and its
            // centroid centred (which looked right). The rounded tip ends short of the point: the curve's middle is
            // half the corner's run back along the axis. A tad larger in the square (was 32 x 36).
            let (w, h, r) = (38.0f32, 43.0f32, 6.0f32);
            let tip_cut = r / 2.0 * (w / (w * w + h * h / 4.0).sqrt());
            let (by_box, by_centroid) = (cx - (w - tip_cut) / 2.0, cx - w / 3.0);
            let left = g.snap((by_box + by_centroid) / 2.0);
            g.fill_rounded_polygon(&[(left, cy - h / 2.0), (left + w, cy), (left, cy + h / 2.0)], r, ink);
        } else {
            let (w, h, gap) = (12.0, 40.0, 9.0);
            g.fill_round(rect(cx - gap / 2.0 - w, cy - h / 2.0, w, h), 3.0, ink);
            g.fill_round(rect(cx + gap / 2.0, cy - h / 2.0, w, h), 3.0, ink);
        }
        g.pop_fade();
    }

    pub(super) fn set_video_speed(&mut self, s: f64) {
        if let Some(p) = self.player() {
            p.set_speed(s);
            if !p.playing() {
                p.set_playing(true);
            }
            // Said, as J and L say it.
            self.show_video_toast(speed_text(s));
        }
        self.invalidate();
    }

    /// Pauses and goes one picture on, or back (`.` and `,`, and the right-click menu's).
    pub(super) fn step_video(&mut self, on: bool) {
        let Some(p) = self.player().filter(|p| !p.is_audio()) else { return };
        if on {
            p.step_forward();
        } else {
            p.step_back();
        }
        self.show_video_toast(if on { "Next frame" } else { "Previous frame" });
    }

    pub(super) fn toggle_video_loop(&mut self) {
        let Some(v) = self.video.as_mut() else { return };
        let Some(p) = v.player.as_mut() else { return };
        let on = !p.looping();
        p.set_looping(on);
        v.looping = Some(on);
        self.show_video_toast(if on { "Loop on" } else { "Loop off" });
    }

    /// A key for the video; false when it isn't one (or no video is up).
    pub(super) fn video_key(&mut self, k: Chord) -> bool {
        if !self.video_shown() {
            return false;
        }
        let explorer = self.explorer_shown();
        let open = self.player().is_some();
        let jump = if k.is(Cmd::JumpBack) { Some(-JUMP_US) } else { k.is(Cmd::JumpForward).then_some(JUMP_US) };
        if k.is(Cmd::Mute) {
            self.toggle_mute();
        } else if k.is(Cmd::VolumeUp) || k.is(Cmd::VolumeDown) {
            // The arrows go through the file list while there is one.
            if explorer && matches!(VIRTUAL_KEY(k.vk), VK_UP | VK_DOWN) && !k.ctrl && !k.alt {
                return false;
            }
            self.video_volume_by(if k.is(Cmd::VolumeUp) { 0.05 } else { -0.05 });
        } else if !open {
            // Not open yet: the keys that would act on it are still taken, not passed to the photo keys.
            return jump.is_some() || [Cmd::PlayPause, Cmd::Pause, Cmd::Faster, Cmd::Reverse, Cmd::PrevFrame, Cmd::NextFrame].iter().any(|c| k.is(*c));
        } else if k.is(Cmd::PlayPause) {
            self.video_click();
        } else if k.is(Cmd::SubEarlier) {
            // VLC's keys by default: G earlier, H later, V the next subtitle track.
            self.subtitle_delay(-1);
        } else if k.is(Cmd::SubLater) {
            self.subtitle_delay(1);
        } else if k.is(Cmd::NextSubtitles) {
            self.cycle_subtitles();
        } else if (k.is(Cmd::NextChapter) || k.is(Cmd::PrevChapter)) && self.player_ref().is_some_and(|p| !p.chapters().is_empty()) {
            self.step_chapter(k.is(Cmd::PrevChapter));
        } else if let Some(p) = self.player() {
            let mut toast = None;
            if let Some(by) = jump {
                let t = p.position() + by;
                p.seek(t, true);
            } else if p.is_audio() {
                // Sound only: no speeds or pictures to step; J and L jump back and forward.
                if k.is(Cmd::Pause) {
                    p.set_playing(false);
                } else if k.is(Cmd::Faster) && !p.playing() {
                    p.set_playing(true);
                } else if k.is(Cmd::Faster) || k.is(Cmd::Reverse) {
                    let t = p.position() + if k.is(Cmd::Faster) { JUMP_US } else { -JUMP_US };
                    p.seek(t, true);
                } else {
                    return false;
                }
            } else if k.is(Cmd::Pause) {
                p.set_playing(false);
                p.set_speed(1.0);
            } else if k.is(Cmd::Faster) {
                // Backwards, it slows down, then plays forwards at 1x.
                if p.reverse() {
                    if p.speed() > 1.0 {
                        let s = p.speed() / 2.0;
                        p.play_reverse(s);
                        toast = Some(reverse_text(s));
                    } else {
                        p.set_speed(1.0);
                        p.set_playing(true);
                    }
                } else if !p.playing() {
                    p.set_speed(1.0);
                    p.set_playing(true);
                } else {
                    let s = if p.speed() < 1.0 { 1.0 } else { (p.speed() * 2.0).min(4.0) };
                    p.set_speed(s);
                    toast = Some(speed_text(s));
                }
            } else if k.is(Cmd::Reverse) {
                // Plays backwards (again: 2x, 4x); played forwards faster than 1x, it slows down first.
                if p.reverse() {
                    let s = (p.speed() * 2.0).min(4.0);
                    p.play_reverse(s);
                    toast = Some(reverse_text(s));
                } else if p.playing() && p.speed() > 1.0 {
                    let s = (p.speed() / 2.0).max(1.0);
                    p.set_speed(s);
                    toast = Some(speed_text(s));
                } else {
                    p.play_reverse(1.0);
                    toast = Some(reverse_text(1.0));
                }
            } else if k.is(Cmd::NextFrame) || k.is(Cmd::PrevFrame) {
                // Said as the volume is.
                self.step_video(k.is(Cmd::NextFrame));
                return true;
            } else {
                return false;
            }
            if let Some(t) = toast {
                self.show_video_toast(t);
            }
        }
        self.invalidate();
        true
    }

    // --- The controls bar ---------------------------------------------------------------------------

    /// Whether the bar should be up: always while paused; while playing, for a moment after the pointer moves,
    /// and while it's over the bar or using it.
    fn bar_wanted(&self) -> bool {
        let Some(p) = self.player_ref() else { return false };
        if self.audio_shown() {
            return true;
        }
        let using = matches!(self.pressed, Some(h) if is_bar_hit(h))
            || matches!(self.menu, Some((menus::MenuKind::VideoSettings | menus::MenuKind::VideoTime | menus::MenuKind::VideoSpeed | menus::MenuKind::VideoSubs, _)));
        let over = matches!(self.hover, Some(h) if is_bar_hit(h));
        !p.playing() || using || over || (self.tracking && self.video_moved.elapsed() < BAR_IDLE)
    }

    /// While a video plays fullscreen with its bar away, the pointer hides too.
    pub(super) fn video_hides_cursor(&self) -> bool {
        self.fullscreen.is_some() && self.video_shown() && !self.bar_wanted() && self.player_ref().is_some_and(|p| p.playing())
    }

    /// The pointer moved to (x, y): the bar comes back, and a drag on the seek bar or volume follows it.
    pub(super) fn video_pointer(&mut self, x: f32, y: f32) {
        // Not a move over the file list or the info card beside it.
        let a = self.image_area_full();
        let here = self.fullscreen.is_some() || (x >= a.left && x < a.right && y >= self.viewport().top && y < self.viewport().bottom);
        if (x, y) != self.mouse && (here || self.pressed.is_some_and(is_bar_hit)) {
            // Over the bar (or using it) every move redraws: the hover fill, the time and the preview follow the
            // pointer at the display's rate. They used to wait for something else to draw a frame while paused.
            let on_bar = self.hit(x, y).is_some_and(is_bar_hit) || self.pressed.is_some_and(is_bar_hit);
            if !self.bar_wanted() || on_bar {
                self.invalidate();
            }
            self.video_moved = Instant::now();
        }
        match self.pressed {
            Some(Hit::VideoSeek) => self.scrub_to(x),
            Some(Hit::VideoVolume) => self.volume_at(x),
            _ => {}
        }
    }

    /// Where the player's bar is (or would be, while it's faded out): its readouts sit above it.
    pub(super) fn seek_bar_rect(&self, g: &Gfx) -> Option<D2D_RECT_F> {
        self.bar_layout(g).map(|l| l.bar)
    }

    /// What the controls are laid out on: the picture where it shows, right across the screen in fullscreen; whether
    /// that's a picture (or black) to write on in white.
    fn bar_stage(&self) -> (D2D_RECT_F, bool) {
        let mut a = self.image_area();
        if self.audio_shown() {
            // On the page, lined up with the waveform and the cards: their margin off the window's edges.
            a.bottom += self.preview_pad();
            a.left += (12.0 - self.left_inset()).max(0.0);
            a.right -= (12.0 - self.right_inset()).max(0.0);
            return (a, false);
        }
        if self.fullscreen.is_some() {
            return (a, true);
        }
        let r = self.view.rect_now();
        let pic = D2D_RECT_F {
            left: (a.left + r.x as f32).max(a.left),
            top: (a.top + r.y as f32).max(a.top),
            right: (a.left + (r.x + r.w) as f32).min(a.right),
            bottom: (a.top + (r.y + r.h) as f32).min(a.bottom),
        };
        if pic.right - pic.left >= ON_PICTURE_W && pic.bottom - pic.top >= ON_PICTURE_H {
            return (pic, true);
        }
        let over = pic.bottom > a.bottom - metrics(a.right - a.left).height();
        (a, over)
    }

    /// The controls, for a video and an audio file alike: the seek line, then the row. Left: Play, Stop, the chapter
    /// buttons, the sound, the time and the chapter's name; right: Loop, the speed, subtitles, Settings, Fullscreen.
    fn bar_layout(&self, g: &Gfx) -> Option<BarLayout> {
        let (stage, over) = self.bar_stage();
        let m = metrics(stage.right - stage.left);
        let audio = self.audio_shown();
        let side = if audio { 0.0 } else { m.side };
        let (left, right) = (g.snap(stage.left + side), g.snap(stage.right - side));
        if right - left < 40.0 || stage.bottom - stage.top < m.height() {
            return None;
        }
        let bar = D2D_RECT_F { left: stage.left, right: stage.right, top: g.snap(stage.bottom - m.height()), bottom: stage.bottom };
        // The seek line starts under the middle of Play's box's corner, a little in from the row.
        let inset = if audio { 0.0 } else { 4.0 };
        let track = rect(left + inset, g.snap(bar.top + (m.seek_h - LINE_H) / 2.0), (right - left - 2.0 * inset).max(1.0), LINE_H);
        let seek = rect(track.left - 6.0, bar.top, track.right - track.left + 12.0, m.seek_h);
        let y = g.snap(bar.top + m.seek_h + m.gap);

        let motion_on = self.motion_ready() || self.video.as_ref().is_some_and(|v| v.motion);
        let b = m.btn + BTN_GAP;
        let tw = g.measure_tabular(&wide(&self.time_template()), &g.fonts.caption).ceil();
        let time_w = 2.0 * tw + self.slash_w(g) + 14.0;
        let speed_w = m.btn + 10.0;
        let vol_w = VOLUME_W + 12.0;
        let mut all = vec![(Part::Full, b), (Part::Mute, b), (Part::Time, time_w + BTN_GAP), (Part::Settings, b), (Part::Stop, b)];
        if !audio {
            all.push((Part::Subs, b));
        }
        all.push((Part::Volume, vol_w));
        all.push((Part::Loop, b));
        if !audio {
            all.push((Part::Speed, speed_w + BTN_GAP));
        }
        if self.player_ref().is_some_and(|p| !p.chapters().is_empty()) {
            all.push((Part::Chapters, 2.0 * b));
        }
        let room = right - left - m.play_w - HALVES_GAP - if motion_on { b } else { 0.0 };
        let fits = parts_that_fit(&all, room);
        let has = |p: Part| fits.contains(&p);

        let mut x = left;
        let mut take = |w: f32, gap: f32| {
            let r = rect(x, y, w, m.btn);
            x += w + gap;
            r
        };
        let motion = motion_on.then(|| take(m.btn, BTN_GAP));
        let play = take(m.play_w, BTN_GAP);
        let stop = has(Part::Stop).then(|| take(m.btn, BTN_GAP));
        let chapters = has(Part::Chapters).then(|| (take(m.btn, BTN_GAP), take(m.btn, BTN_GAP)));
        let mute = has(Part::Mute).then(|| take(m.btn, 0.0));
        let volume = has(Part::Volume).then(|| take(vol_w, BTN_GAP));
        let time = has(Part::Time).then(|| take(time_w, 0.0));
        let left_end = x;
        let mut x = right;
        let mut take = |w: f32| {
            x -= w;
            let r = rect(x, y, w, m.btn);
            x -= BTN_GAP;
            r
        };
        let full = has(Part::Full).then(|| take(m.btn));
        let settings = has(Part::Settings).then(|| take(m.btn));
        let subs = has(Part::Subs).then(|| take(m.btn));
        let speed = has(Part::Speed).then(|| take(speed_w));
        let looping = has(Part::Loop).then(|| take(m.btn));
        let name_w = x - HALVES_GAP - (left_end + 6.0);
        let name = (has(Part::Chapters) && name_w >= NAME_MIN).then(|| rect(left_end + 6.0, y, name_w, m.btn));
        Some(BarLayout { bar, over, stage, track, seek, motion, play, stop, chapters, mute, volume, time, name, looping, speed, subs, settings, full })
    }

    /// The room the slash between the two times takes.
    fn slash_w(&self, g: &Gfx) -> f32 {
        g.measure(&wide("/"), &g.fonts.caption).ceil() + 8.0
    }

    /// Stop: paused, back at the start.
    pub(super) fn video_stop(&mut self) {
        if let Some(p) = self.player() {
            p.set_playing(false);
            p.seek(0, true); // the player's clock starts at 0, whatever the file's does
            self.video_moved = Instant::now();
            if let Some(v) = self.video.as_mut() {
                v.stopped = true;
            }
            self.invalidate();
        }
    }

    /// How far in the controls are, 0 to 1: a motion photo's come in as its pill goes, and leave as it comes back.
    fn bar_alpha(&mut self) -> f32 {
        if !self.video_shown() || self.player_ref().is_none() {
            return 0.0;
        }
        let wanted = self.bar_wanted();
        let a = self.fades.get(Hit::VideoBar, wanted);
        if self.video.as_ref().is_some_and(|v| v.motion) { a * ((self.motion_k() - 0.4) / 0.6).clamp(0.0, 1.0) } else { a }
    }

    /// The shade the controls are read on, over the picture (under its subtitles).
    pub(super) fn draw_video_shade(&mut self, g: &Gfx) {
        let a = self.bar_alpha();
        if a <= 0.0 {
            return;
        }
        let Some(l) = self.bar_layout(g).filter(|l| l.over) else { return };
        // Out to whole pixels: the picture's own edges can fall inside one, which stayed bright.
        let (s, px) = (l.stage, g.px());
        let r = D2D_RECT_F {
            left: (s.left / px).floor() * px,
            top: (s.bottom - SHADE_H).max(s.top),
            right: (s.right / px).ceil() * px,
            bottom: (s.bottom / px).ceil() * px,
        };
        let stops: Vec<_> = SHADE.iter().map(|&(at, k)| (at, gfx::rgba(0x000000, k))).collect();
        g.push_fade(a, 1.0, 0.0, 0.0);
        g.fill_vgradient(r, &stops);
        g.pop_fade();
    }

    /// The controls, over the picture or on an audio file's page.
    pub(super) fn draw_video_bar(&mut self, g: &Gfx) {
        if !self.video_shown() || self.player_ref().is_none() {
            return;
        }
        let a = self.bar_alpha();
        // The pointer goes with the bar in fullscreen, as it fades: Windows only asks for the cursor when the mouse
        // moves, so a pointer held still stayed up.
        let hide = a <= 0.0 && self.video_hides_cursor() && self.hover.is_none_or(|h| h == Hit::Viewport || is_bar_hit(h));
        if let Some(v) = self.video.as_mut() {
            if hide != v.cursor_hidden {
                unsafe {
                    // Back with the bar at once too (the next WM_SETCURSOR would be a move later).
                    let arrow = if hide { None } else { LoadCursorW(None, IDC_ARROW).ok() };
                    SetCursor(arrow);
                }
            }
            v.cursor_hidden = hide;
        }
        let layout = if a > 0.0 { self.bar_layout(g) } else { None };
        let audio = self.audio_shown();
        if let Some(v) = self.video.as_mut() {
            v.bar_top = layout.as_ref().filter(|_| !audio).map(|l| (l.bar.top, a));
        }
        let Some(l) = layout else { return };
        let (dur, playing, ended, looping, speed, reverse) = {
            let p = self.player_ref().unwrap();
            (p.duration(), p.playing(), p.at_end(), p.looping(), p.speed(), p.reverse())
        };
        let pos = self.video.as_ref().map_or(0, |v| v.position());
        let ink = Inks::new(l.over);
        // Hits only while it's (mostly) there: a click on a fading bar is meant for the video.
        let changing = self.video.as_ref().is_some_and(|v| v.motion) && (!self.motion_open || self.motion_k() < 1.0);
        let live = a > 0.5 && !changing;
        g.push_fade(a, 1.0, 0.0, 0.0);
        if live {
            self.hits.add(Hit::VideoBar, l.bar);
        }
        let button = |app: &mut App, id: Hit, r: D2D_RECT_F, on: bool| {
            if live {
                app.hits.add(id, r);
            }
            let st = app.state(id, true);
            ink.button(g, r, on, &st)
        };
        let small = l.play.bottom - l.play.top < 30.0;
        // Lucide's transport icons filled in, Play the largest.
        let (big, mid) = if small { (&g.fonts.icons, &g.fonts.body_icons) } else { (&g.fonts.large_icons, &g.fonts.icons) };
        if let Some(r) = l.motion {
            let fg = button(self, Hit::MotionBadge, r, true);
            super::motionphoto::draw_mark(g, (r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0, fg);
        }
        let fg = button(self, Hit::VideoPlay, l.play, false);
        g.text(&[if ended { 0xF800 } else if playing { 0xF826 } else { 0xF825 }], big, l.play, fg, Align::Center);
        if let Some(r) = l.stop {
            let fg = button(self, Hit::VideoStop, r, false);
            g.text(&[0xE71A], &g.fonts.body_icons, r, fg, Align::Center);
        }
        if let Some((back, on)) = l.chapters {
            let fg = button(self, Hit::VideoPrevChapter, back, false);
            g.text(&[0xF827], mid, back, fg, Align::Center);
            let fg = button(self, Hit::VideoNextChapter, on, false);
            g.text(&[0xF828], mid, on, fg, Align::Center);
        }

        if let Some(r) = l.time {
            // One button (Timecode or Frames), as wide as what it says. Sound has the one way to show its time.
            let (now, total) = (wide(&self.time_text(pos)), wide(&self.total_text()));
            let nw = g.measure_tabular(&now, &g.fonts.caption).ceil();
            let tw = g.measure_tabular(&total, &g.fonts.caption).ceil();
            let sw = self.slash_w(g);
            let x = r.left + 7.0;
            if !audio {
                let open = matches!(self.menu, Some((menus::MenuKind::VideoTime, _)));
                button(self, Hit::VideoTime, D2D_RECT_F { right: (x + nw + sw + tw + 7.0).min(r.right), ..r }, open);
            }
            g.text_tabular(&now, &g.fonts.caption, D2D_RECT_F { left: x, right: x + nw + 1.0, ..r }, ink.text, Align::Left);
            g.text(&wide("/"), &g.fonts.caption, D2D_RECT_F { left: x + nw, right: x + nw + sw, ..r }, ink.dim, Align::Center);
            g.text_tabular(&total, &g.fonts.caption, D2D_RECT_F { left: x + nw + sw, right: x + nw + sw + tw + 1.0, ..r }, ink.dim, Align::Left);
        }
        if let Some(r) = l.name {
            if let Some(name) = self.chapter_name(pos) {
                ui::label(g, &name, &g.fonts.caption, r, ink.dim, Align::Left);
            }
        }

        // The seek line: a light fill up to the pointer while it's on it (where a click would put the playhead), what's
        // played in the accent, and a playhead across it.
        if live {
            self.hits.add(Hit::VideoSeek, l.seek);
        }
        let scrubbing = self.pressed == Some(Hit::VideoSeek);
        let over = self.hover == Some(Hit::VideoSeek) || scrubbing;
        let k = self.fades.get(Hit::VideoSeek, over);
        let held = self.fades.get(Hit::VideoSeekHeld, scrubbing);
        let now = Instant::now();
        let line = l.track;
        let at_x = |us: i64| line.left + (line.right - line.left) * (us as f64 / dur.max(1) as f64).clamp(0.0, 1.0) as f32;
        // Chapters: a gap in the line where each starts.
        let cuts: Vec<(f32, f32)> = self.player_ref().map_or(Vec::new(), |p| {
            p.chapters()
                .iter()
                .filter(|c| c.start_us > 0 && c.start_us < dur)
                .map(|c| {
                    let x = g.snap(at_x(c.start_us) - CHAPTER_GAP / 2.0);
                    (x, x + CHAPTER_GAP)
                })
                .collect()
        });
        // At the end the position is the last picture's start, a frame short of the duration: full then
        // (the red stopped before the end).
        let full = ended && self.video.as_ref().is_none_or(|v| v.scrub.is_none());
        let part = if full { 1.0 } else if dur > 0 { (pos as f64 / dur as f64).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let mouse = self.mouse.0;
        let (mut px, mut seek_at) = (line.left, line.left);
        if let Some(v) = self.video.as_mut() {
            let width = (line.right - line.left).max(1.0);
            let skip = JUMP_TIME_US as f32 / dur.max(1) as f32;
            // Round again to the start, playing: straight there.
            let again = playing && looping && part < skip && v.seek_slide.to.is_some_and(|was| was > 1.0 - 2.0 * skip);
            let jump = if again { f32::INFINITY } else { (JUMP_DIP / width).max(skip) };
            let (f, moving) = v.seek_slide.step(part, scrubbing, jump, now);
            self.fades.moving |= moving;
            px = line.left + width * f;
            if over {
                v.seek_slide.at = if scrubbing { px } else { mouse.clamp(line.left, line.right) };
            }
            seek_at = v.seek_slide.at;
        }
        draw_slider(g, line, &cuts, px, seek_at, k, held, &ink, ink.played);

        let muted = self.video_muted();
        // The volume while it's dragged, said over its handle: where, and how far in.
        let mut level = None;
        if let Some(r) = l.mute {
            // The full speaker whatever the level, crossed out when muted (the slider shows the level).
            let fg = button(self, Hit::VideoMute, r, false);
            g.text(&[if muted { 0xE74F } else { 0xE995 }], big, r, fg, Align::Center);
        }
        if let Some(r) = l.volume {
            if live {
                self.hits.add(Hit::VideoVolume, r);
            }
            let dragged = self.pressed == Some(Hit::VideoVolume);
            let over = self.hover == Some(Hit::VideoVolume) || dragged;
            let k = self.fades.get(Hit::VideoVolume, over);
            let held = self.fades.get(Hit::VideoVolumeHeld, dragged);
            let line = rect(r.left + 6.0, g.snap((r.top + r.bottom - LINE_H) / 2.0), r.right - r.left - 12.0, LINE_H);
            let shown = if muted { 0.0 } else { self.settings.video_volume };
            let width = (line.right - line.left).max(1.0);
            if let Some(v) = self.video.as_mut() {
                let (f, moving) = v.volume_slide.step(shown, dragged, JUMP_DIP / width, now);
                self.fades.moving |= moving;
                let x = line.left + width * f;
                if over {
                    v.volume_slide.at = mouse;
                }
                draw_slider(g, line, &[], x, v.volume_slide.at, k, held, &ink, ink.text);
                if held > 0.0 {
                    level = Some((x, (line.top + line.bottom) / 2.0, held));
                }
            }
        }
        if let Some(r) = l.looping {
            let fg = button(self, Hit::VideoLoop, r, looping);
            g.text(&[0xE8EE], mid, r, fg, Align::Center);
        }
        if let Some(r) = l.speed {
            let open = matches!(self.menu, Some((menus::MenuKind::VideoSpeed, _)));
            let fg = button(self, Hit::VideoSpeed, r, open || reverse || speed != 1.0);
            let text = if reverse { format!("\u{2212}{}", speed_text(speed)) } else { speed_text(speed) };
            g.text_tabular(&wide(&text), &g.fonts.caption, r, fg, Align::Center);
        }
        if let Some(r) = l.subs {
            let open = matches!(self.menu, Some((menus::MenuKind::VideoSubs, _)));
            let fg = button(self, Hit::VideoSubs, r, open || self.subtitles_on());
            g.text(&[0xE7F0], mid, r, fg, Align::Center);
        }
        if let Some(r) = l.settings {
            let open = matches!(self.menu, Some((menus::MenuKind::VideoSettings, _)));
            let fg = button(self, Hit::VideoSettings, r, open);
            g.text(&[0xE713], mid, r, fg, Align::Center);
        }
        if let Some(r) = l.full {
            let fg = button(self, Hit::VideoFullscreen, r, false);
            // Back to window in fullscreen, full screen otherwise.
            g.text(&[if self.fullscreen.is_some() { 0xE73F } else { 0xE740 }], mid, r, fg, Align::Center);
        }
        g.pop_fade();

        if let Some((x, y, k)) = level {
            let text = wide(&format!("{:.0}%", self.settings.video_volume * 100.0));
            let raised = theme::raised();
            let w = g.measure_tabular(&text, &g.fonts.caption).ceil() + 16.0;
            let (lo, hi) = (l.bar.left + 4.0, l.bar.right - 4.0 - w);
            let r = rect(g.snap((x - w / 2.0).clamp(lo, hi.max(lo))), g.snap(y - 12.0 - 5.0 - 24.0), w, 24.0);
            g.push_rise(k * a);
            ui::shadow(g, r, ui::CONTROL_R);
            g.fill_round(r, ui::CONTROL_R, rgb(raised.popup));
            ui::stroke(g, r, ui::CONTROL_R, rgb(raised.divider));
            g.text_tabular(&text, &g.fonts.caption, r, rgb(raised.text), Align::Center);
            g.pop_fade();
        }

        // Over the seek line: the time there, and a picture of it once the preview decoder has one. It fades in and out.
        if live && k > 0.0 && dur > 0 {
            let mx = seek_at.clamp(l.track.left, l.track.right);
            let at = if scrubbing { pos } else { (((mx - l.track.left) / (l.track.right - l.track.left).max(1.0)) as f64 * dur as f64) as i64 };
            g.push_rise(k * a);
            self.draw_seek_preview(g, &l, mx, at, over);
            g.pop_fade();
        }
    }

    /// `ask`: get the picture there too (not for one fading out).
    fn draw_seek_preview(&mut self, g: &Gfx, l: &BarLayout, x: f32, at: i64, ask: bool) {
        let area = self.image_area();
        // The chapter there by name, then the time.
        let chapter = self.chapter_at(at).and_then(|i| self.player_ref().map(|p| p.chapters()[i].title.clone())).filter(|t| !t.is_empty());
        let label = match chapter {
            Some(t) => format!("{t} \u{b7} {}", self.time_text(at)),
            None => self.time_text(at),
        };
        let Some(v) = self.video.as_mut() else { return };
        if ask && v.preview.is_none() && !v.audio {
            let rotation = v.player.as_ref().and_then(|p| p.info()).map_or(0, |i| i.rotation);
            let s = g.dpi / 96.0;
            let dev = if g.is_warp() { std::ptr::null_mut() } else { g.d3d().as_raw() };
            v.preview = Some(Preview::open(&v.path, rotation, (PREVIEW_W * s) as u32, (PREVIEW_H * s) as u32, gfx::Sendable(dev), v.video_track));
        }
        // A wish a pixel's worth of time apart at most: only the newest is decoded.
        if let Some(p) = v.preview.as_ref().filter(|_| ask) {
            p.want(at);
        }
        let raised = theme::raised();
        let lw = g.measure_tabular(&wide(&label), &g.fonts.caption).ceil();
        // Smaller in a small player: at most half its width.
        let fit = ((area.right - area.left) / 2.0 / PREVIEW_W).min(1.0);
        let (iw, ih) = match &v.still {
            Some((_, _, w, h)) => {
                let s = g.dpi / 96.0 / fit;
                ((w / s).round(), (h / s).round())
            }
            None => (0.0, 0.0),
        };
        let w = (iw + 8.0).max(lw + 20.0);
        let h = if iw > 0.0 { ih + 8.0 + 22.0 } else { 26.0 };
        let (wl, wr) = (area.left + 4.0, area.right - 4.0);
        let left = g.snap((x - w / 2.0).clamp(wl, (wr - w).max(wl)));
        let r = rect(left, g.snap(l.track.top - HEAD_ROOM - h), w, h);
        ui::shadow(g, r, ui::R_SURFACE);
        g.fill_round(r, ui::R_SURFACE, rgb(raised.popup));
        ui::stroke(g, r, ui::R_SURFACE, rgb(raised.divider));
        if let Some((_, b, _, _)) = &v.still {
            let img = rect(r.left + (w - iw) / 2.0, r.top + 4.0, iw, ih);
            g.push_clip(img);
            g.draw_bitmap(b, img, 1.0);
            g.pop_clip();
        }
        g.text_tabular(&wide(&label), &g.fonts.caption, rect(r.left, r.bottom - 24.0, w, 22.0), rgb(raised.text), Align::Center);
    }

    /// The time under `x` on the seek bar.
    fn seek_time_at(&self, x: f32) -> Option<i64> {
        let g = self.gfx.as_ref()?;
        let l = self.bar_layout(g)?;
        let dur = self.player_ref()?.duration();
        let f = ((x - l.track.left) / (l.track.right - l.track.left).max(1.0)).clamp(0.0, 1.0);
        Some((f as f64 * dur as f64) as i64)
    }

    /// The seek bar pressed: playing stops while it's held, and the picture follows.
    pub(super) fn scrub_start(&mut self, x: f32) {
        let Some(at) = self.seek_time_at(x) else { return };
        let Some(v) = self.video.as_mut() else { return };
        let Some(p) = v.player.as_mut() else { return };
        let was_playing = p.playing();
        p.set_playing(false);
        v.scrub = Some(Scrub { at, sent: None, exact: false, was_playing });
        self.invalidate();
    }

    fn scrub_to(&mut self, x: f32) {
        let Some(at) = self.seek_time_at(x) else { return };
        if let Some(s) = self.video.as_mut().and_then(|v| v.scrub.as_mut()) {
            s.at = at;
        }
        self.invalidate();
    }

    /// The seek bar let go: the exact picture there, and playing again if it was.
    pub(super) fn scrub_end(&mut self) {
        let Some(v) = self.video.as_mut() else { return };
        let Some(s) = v.scrub.take() else { return };
        if let Some(p) = v.player.as_mut() {
            p.seek(s.at, true);
            if s.was_playing {
                p.set_playing(true);
            }
        }
        self.invalidate();
    }

    pub(super) fn volume_at(&mut self, x: f32) {
        let Some(g) = &self.gfx else { return };
        let Some(r) = self.bar_layout(g).and_then(|l| l.volume) else { return };
        let v = (x - r.left - 6.0) / (r.right - r.left - 12.0);
        self.set_video_volume(v, false);
        self.invalidate();
    }

    /// The playing video's audio tracks for the context menu: (stream, label, playing). Empty without sound.
    pub(super) fn video_audio_tracks(&self) -> Vec<(i32, String, bool)> {
        let Some(p) = self.player_ref().filter(|_| self.video_shown()) else { return Vec::new() };
        let t = p.audio_tracks();
        t.iter().enumerate().map(|(n, tr)| (tr.stream, tr.label(n + 1), tr.playing != 0)).collect()
    }

    /// Whether the playing video plays every audio track at once (`ALL_AUDIO`: each one is marked playing).
    pub(super) fn video_audio_mixed(&self) -> bool {
        let t = self.video_audio_tracks();
        t.len() > 1 && t.iter().all(|t| t.2)
    }

    /// Plays the video's audio stream `stream`: the player opens again on it, where it was and
    /// playing if it was.
    /// `stream` may be `ALL_AUDIO`: every track at once, mixed (game captures with the game and
    /// the mic on tracks of their own).
    pub(super) fn set_audio_track(&mut self, stream: i32) {
        let mixed = self.video_audio_mixed();
        let label = if stream == crate::imaging::video::ALL_AUDIO {
            Some("All audio tracks".to_string())
        } else {
            self.video_audio_tracks().into_iter().find(|t| t.0 == stream).map(|t| t.1)
        };
        let Some(v) = self.video.as_mut() else { return };
        let Some(p) = v.player.as_ref() else { return };
        let already = if stream == crate::imaging::video::ALL_AUDIO {
            mixed
        } else {
            !mixed && p.audio_tracks().iter().any(|t| t.stream == stream && t.playing != 0)
        };
        if already {
            return;
        }
        v.audio_track = Some(stream);
        v.reopen();
        if let Some(l) = label {
            self.show_video_toast(l);
        }
        self.invalidate();
    }

    /// The video's picture streams for the context menu: (stream, label, showing). Cover art isn't one.
    pub(super) fn video_picture_tracks(&self) -> Vec<(i32, String, bool)> {
        let Some(p) = self.player_ref().filter(|_| self.video_shown()) else { return Vec::new() };
        p.video_tracks().iter().enumerate().map(|(n, tr)| (tr.stream, tr.video_label(n + 1), tr.playing != 0)).collect()
    }

    /// Shows the video stream `stream` (some files have several): the player opens again on
    /// it, where it was and playing if it was, keeping the audio track.
    pub(super) fn set_video_track(&mut self, stream: i32) {
        let label = self.video_picture_tracks().into_iter().find(|t| t.0 == stream).map(|t| t.1);
        let Some(v) = self.video.as_mut() else { return };
        let Some(p) = v.player.as_ref() else { return };
        if p.video_tracks().iter().any(|t| t.stream == stream && t.playing != 0) {
            return;
        }
        if v.audio_track.is_none() {
            v.audio_track = p.audio_tracks().iter().find(|t| t.playing != 0).map(|t| t.stream);
        }
        v.video_track = Some(stream);
        v.reopen();
        // The seek bar's pictures are of the other one.
        v.preview = None;
        v.still = None;
        if let Some(l) = label {
            self.show_video_toast(l);
        }
        self.invalidate();
    }

    /// Each frame: the video playing (or nothing, once it's stopped) for the taskbar's progress and Windows' media controls.
    pub(super) fn update_media(&mut self) {
        let playing = self.player_ref().is_some_and(|p| p.playing());
        if let Some(v) = self.video.as_mut().filter(|_| playing) {
            v.stopped = false;
        }
        let now = if self.video_shown() && self.video.as_ref().is_some_and(|v| !v.stopped) {
            self.player_ref().map(|p| crate::media::Playing {
                title: self.current_path().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                playing: p.playing(),
                position_us: if p.at_end() { p.duration() } else { self.video.as_ref().map_or(0, |v| v.position()) },
                duration_us: p.duration(),
            })
        } else {
            None
        };
        self.media.update(self.hwnd, now.as_ref());
    }

    /// The window is closing: its video goes, from Windows' media controls too (they'd keep it, still playing, for as long
    /// as another window keeps the process going).
    pub(super) fn close_video(&mut self) {
        self.leave_video();
        self.media.update(self.hwnd, None);
    }

    /// A media control pressed (the keyboard's play/pause key, the media flyout): `button` is media.rs's.
    pub(super) fn media_button(&mut self, button: usize) {
        let Some(playing) = self.player_ref().map(|p| p.playing()) else { return };
        let want = match button {
            crate::media::BUTTON_PLAY => true,
            crate::media::BUTTON_PAUSE => false,
            crate::media::BUTTON_STOP => return self.video_stop(),
            _ => return,
        };
        if want != playing {
            self.video_toggle_play();
        }
        self.invalidate();
    }

    /// A click on one of the bar's buttons.
    pub(super) fn video_bar_click(&mut self, h: Hit) {
        match h {
            Hit::VideoPlay => self.video_toggle_play(),
            Hit::VideoStop => self.video_stop(),
            Hit::VideoMute => self.toggle_mute(),
            Hit::VideoFullscreen => self.toggle_fullscreen(),
            Hit::VideoSettings => self.toggle_settings_menu(),
            Hit::VideoTime => self.toggle_time_menu(),
            Hit::VideoSpeed => {
                let entries = self.speed_entries();
                self.toggle_bar_menu(menus::MenuKind::VideoSpeed, h, entries);
            }
            Hit::VideoSubs => {
                let entries = self.subtitle_entries();
                self.toggle_bar_menu(menus::MenuKind::VideoSubs, h, entries);
            }
            Hit::VideoLoop => self.toggle_video_loop(),
            Hit::VideoPrevChapter => self.step_chapter(true),
            Hit::VideoNextChapter => self.step_chapter(false),
            _ => {}
        }
        self.invalidate();
    }

    /// The Settings menu's rows: the Speed submenu, then Loop, each ticked as the player is now.
    pub(super) fn video_settings_entries(&self) -> Vec<ui::Entry<menus::Action>> {
        let (speed, looping) = self.player_ref().map_or((1.0, false), |p| (p.speed(), p.looping()));
        let audio = self.player_ref().is_some_and(Engine::is_audio);
        let mut entries = Vec::new();
        if !audio {
            // The speeds in a menu of their own beside it.
            entries.push(ui::Entry::Sub(Some(0xEC4A), format!("Speed: {}", speed_name(speed)), self.speed_entries()));
        }
        entries.push(menus::check(menus::Action::ToggleVideoLoop, "Loop", looping));
        // An audio file's waveform or spectrogram, off until picked.
        let graph = self.audio_graph_entries();
        if !graph.is_empty() {
            entries.push(ui::Entry::Separator);
            entries.extend(graph);
        }
        // The tracks and subtitles, as the right-click menu has them.
        let tracks = self.track_entries();
        if !tracks.is_empty() {
            entries.push(ui::Entry::Separator);
            entries.extend(tracks);
        }
        if !audio {
            entries.push(ui::Entry::Separator);
            entries.push(ui::Entry::Heading("Time".into()));
            entries.extend(self.time_display_entries());
            entries.push(ui::Entry::Separator);
            entries.push(ui::Entry::Heading("Sound".into()));
            entries.push(menus::check(menus::Action::TogglePassthrough, "Passthrough to receiver", self.settings.video_passthrough));
        }
        // The chapters, the one playing ticked: a click goes to its start.
        if let Some(p) = self.player_ref().filter(|p| !p.chapters().is_empty()) {
            let now = self.chapter_at(p.position());
            entries.push(ui::Entry::Separator);
            entries.push(ui::Entry::Heading("Chapters".into()));
            for (i, c) in p.chapters().iter().enumerate() {
                entries.push(menus::check(menus::Action::Chapter(i), &chapter_label(c, i, &self.time_text(c.start_us)), now == Some(i)));
            }
        }
        entries
    }

    /// The speeds, the one playing ticked: the speed button's menu, and the Settings menu's submenu.
    fn speed_entries(&self) -> Vec<ui::Entry<menus::Action>> {
        let speed = self.player_ref().map_or(1.0, |p| p.speed());
        SPEEDS.iter().enumerate().map(|(i, &s)| menus::check(menus::Action::Choose(i), &speed_name(s), s == speed)).collect()
    }

    /// What the chapter playing at `us` is called: its title, else "Chapter n".
    fn chapter_name(&self, us: i64) -> Option<String> {
        let i = self.chapter_at(us)?;
        let title = self.player_ref()?.chapters()[i].title.trim().to_string();
        Some(if title.is_empty() { format!("Chapter {}", i + 1) } else { title })
    }

    /// The chapter playing at `us`: the last that starts at or before it.
    fn chapter_at(&self, us: i64) -> Option<usize> {
        let cs = self.player_ref()?.chapters();
        let n = cs.partition_point(|c| c.start_us <= us);
        (n > 0).then(|| n - 1)
    }

    /// Dolby and DTS sound to a receiver undecoded, or not: the video opens again where it was (the output is
    /// opened differently), playing if it was.
    pub(super) fn toggle_passthrough(&mut self) {
        self.settings.video_passthrough = !self.settings.video_passthrough;
        settings::save(&self.settings);
        let on = self.settings.video_passthrough;
        if let Some(v) = self.video.as_mut() {
            if v.player.as_ref().is_some_and(|p| !p.is_audio()) {
                v.reopen();
            }
        }
        self.show_video_toast(if on { "Passthrough on" } else { "Passthrough off" });
        self.invalidate();
    }

    /// Goes to chapter `i`'s start, saying which.
    pub(super) fn go_to_chapter(&mut self, i: usize) {
        let Some(c) = self.player_ref().and_then(|p| p.chapters().get(i)).cloned() else { return };
        let label = chapter_label(&c, i, &self.time_text(c.start_us));
        if let Some(p) = self.player() {
            p.seek(c.start_us, true);
        }
        self.show_video_toast(label);
        self.invalidate();
    }

    /// The next chapter, or (`back`) the start of this one, or the one before when this one has only just begun
    /// (as a CD player's previous track does).
    fn step_chapter(&mut self, back: bool) {
        let Some(p) = self.player_ref() else { return };
        let (pos, n) = (p.position(), p.chapters().len());
        if n == 0 {
            return;
        }
        let at = self.chapter_at(pos);
        let to = if back {
            match at {
                Some(i) if pos - p.chapters()[i].start_us > 3_000_000 => i,
                Some(i) => i.saturating_sub(1),
                None => 0,
            }
        } else {
            match at {
                Some(i) if i + 1 < n => i + 1,
                Some(_) => return,
                None => 0,
            }
        };
        self.go_to_chapter(to);
    }

    /// Timecode or Frames, ticked as set: the time menu's rows, and the Settings menu's last.
    fn time_display_entries(&self) -> Vec<ui::Entry<menus::Action>> {
        let frames = self.settings.video_frames;
        vec![menus::check(menus::Action::VideoFrames(false), "Timecode", !frames), menus::check(menus::Action::VideoFrames(true), "Frames", frames)]
    }

    /// The bar's times: timecode, or the picture's number counted from 1.
    pub(super) fn set_video_frames(&mut self, on: bool) {
        if self.settings.video_frames != on {
            self.settings.video_frames = on;
            settings::save(&self.settings);
        }
        self.show_video_toast(if on { "Frames" } else { "Timecode" });
        self.invalidate();
    }

    /// The bar's time at `us`: timecode, or in frames mode the picture's number from the container's list of
    /// pictures (exact on a variable frame rate), else worked out from the frame rate.
    fn time_text(&self, us: i64) -> String {
        let Some(p) = self.player_ref() else { return String::new() };
        // Sound: minutes and seconds, as a music player shows them.
        if p.is_audio() {
            return clock_text(us, p.duration() >= 3_600_000_000);
        }
        let fps = p.info().and_then(|i| i.fps()).unwrap_or(0.0);
        if self.settings.video_frames {
            if let Some((n, _)) = p.frame_number(us) {
                return n.to_string();
            }
            if fps > 0.0 {
                return ((us.max(0) as f64 * fps / 1e6).round() as u64 + 1).to_string();
            }
        }
        timecode(us, fps, p.duration() >= 3_600_000_000)
    }

    /// The bar's total: the duration's timecode, or how many pictures there are.
    fn total_text(&self) -> String {
        let Some(p) = self.player_ref() else { return String::new() };
        if p.is_audio() {
            return clock_text(p.duration(), p.duration() >= 3_600_000_000);
        }
        let fps = p.info().and_then(|i| i.fps()).unwrap_or(0.0);
        if self.settings.video_frames {
            if let Some((_, count)) = p.frame_number(0) {
                return count.to_string();
            }
            if fps > 0.0 {
                return ((p.duration() as f64 * fps / 1e6).round() as u64).max(1).to_string();
            }
        }
        timecode(p.duration(), fps, p.duration() >= 3_600_000_000)
    }

    /// The widest the bar's times get, for their boxes.
    fn time_template(&self) -> String {
        let Some(p) = self.player_ref() else { return String::new() };
        if p.is_audio() {
            return clock_text(p.duration(), p.duration() >= 3_600_000_000).chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        }
        let fps = p.info().and_then(|i| i.fps()).unwrap_or(0.0);
        if self.settings.video_frames && (fps > 0.0 || p.frame_number(0).is_some()) {
            return "0".repeat(self.total_text().len());
        }
        timecode_template(fps, p.duration() >= 3_600_000_000)
    }

    /// A click on the bar's times: Timecode or Frames, in a menu off them.
    fn toggle_time_menu(&mut self) {
        if self.player_ref().is_some_and(Engine::is_audio) {
            return;
        }
        let entries = self.time_display_entries();
        self.toggle_bar_menu(menus::MenuKind::VideoTime, Hit::VideoTime, entries);
    }

    /// The bar's Settings button: a menu of the speeds and Loop.
    fn toggle_settings_menu(&mut self) {
        let entries = self.video_settings_entries();
        self.toggle_bar_menu(menus::MenuKind::VideoSettings, Hit::VideoSettings, entries);
    }

    /// Opens the menu `kind` off the bar's button `h`, or closes it if it's the one open.
    fn toggle_bar_menu(&mut self, kind: menus::MenuKind, h: Hit, entries: Vec<ui::Entry<menus::Action>>) {
        if self.menu.as_ref().is_some_and(|(k, _)| std::mem::discriminant(k) == std::mem::discriminant(&kind)) {
            self.close_menu();
            return;
        }
        let Some(r) = self.hits.rect_of(h) else { return };
        let Some(g) = &self.gfx else { return };
        self.menu = Some((kind, ui::Menu::below(g, entries, r, self.menu_bounds_at(r))));
        self.hide_tooltip();
        self.invalidate();
    }
}

/// What plays: a video's player (pictures and sound), or an audio file's (sound only, app/audio.rs). The bar,
/// keys, resume points and media controls drive either through this.
pub(super) enum Engine {
    Video(Player),
    Audio(AudioPlayer),
}

macro_rules! both {
    ($s:expr, $p:ident => $e:expr) => {
        match $s {
            Engine::Video($p) => $e,
            Engine::Audio($p) => $e,
        }
    };
}

impl Engine {
    pub(super) fn crashed(&self) -> bool {
        both!(self, p => p.crashed())
    }

    pub(super) fn no_picture(&self) -> bool {
        matches!(self, Engine::Video(p) if p.no_picture())
    }

    pub(super) fn is_audio(&self) -> bool {
        matches!(self, Engine::Audio(_))
    }
    pub(super) fn audio(&mut self) -> Option<&mut AudioPlayer> {
        if let Engine::Audio(a) = self { Some(a) } else { None }
    }
    pub(super) fn audio_ref(&self) -> Option<&AudioPlayer> {
        if let Engine::Audio(a) = self { Some(a) } else { None }
    }
    pub(super) fn info(&self) -> Option<&Info> {
        both!(self, p => p.info.as_ref())
    }
    fn poll_open(&mut self) -> Option<Result<(), String>> {
        both!(self, p => p.poll_open())
    }
    fn due(&mut self, now: Instant) -> Option<Due> {
        if let Engine::Video(p) = self { p.due(now) } else { None }
    }
    pub(super) fn animating(&self) -> bool {
        both!(self, p => p.animating())
    }
    /// A video's next picture is due by `at` (`Player::picture_due`); sound alone draws every vsync (its playhead).
    fn picture_due(&self, at: Instant) -> bool {
        if let Engine::Video(p) = self { p.picture_due(at) } else { true }
    }
    pub(super) fn playing(&self) -> bool {
        both!(self, p => p.playing())
    }
    pub(super) fn set_playing(&mut self, play: bool) {
        both!(self, p => p.set_playing(play))
    }
    pub(super) fn position(&self) -> i64 {
        both!(self, p => p.position())
    }
    pub(super) fn duration(&self) -> i64 {
        both!(self, p => p.duration())
    }
    pub(super) fn seek(&mut self, us: i64, exact: bool) {
        both!(self, p => p.seek(us, exact))
    }
    pub(super) fn at_end(&self) -> bool {
        both!(self, p => p.at_end())
    }
    pub(super) fn looping(&self) -> bool {
        both!(self, p => p.looping)
    }
    pub(super) fn set_looping(&mut self, on: bool) {
        both!(self, p => p.set_looping(on))
    }
    pub(super) fn set_volume(&mut self, volume: f32, muted: bool) {
        both!(self, p => p.set_volume(volume, muted))
    }
    pub(super) fn frame_number(&self, us: i64) -> Option<(usize, usize)> {
        if let Engine::Video(p) = self { p.frame_number(us) } else { None }
    }
    pub(super) fn audio_tracks(&self) -> &[Track] {
        if let Engine::Video(p) = self { p.audio_tracks() } else { &[] }
    }
    pub(super) fn video_tracks(&self) -> &[Track] {
        if let Engine::Video(p) = self { p.video_tracks() } else { &[] }
    }
    /// The video's subtitle streams (none for an audio file).
    pub(super) fn sub_tracks(&self) -> &[Track] {
        if let Engine::Video(p) = self { p.sub_tracks() } else { &[] }
    }
    /// The video's chapters (none for an audio file).
    pub(super) fn chapters(&self) -> &[Chapter] {
        if let Engine::Video(p) = self { p.chapters() } else { &[] }
    }
    /// The video stream's start, which the player's clock counts from.
    pub(super) fn start_us(&self) -> i64 {
        if let Engine::Video(p) = self { p.start_us() } else { 0 }
    }
    fn step_forward(&mut self) {
        if let Engine::Video(p) = self {
            p.step_forward()
        }
    }
    fn step_back(&mut self) {
        if let Engine::Video(p) = self {
            p.step_back()
        }
    }
    pub(super) fn speed(&self) -> f64 {
        if let Engine::Video(p) = self { p.speed() } else { 1.0 }
    }
    fn set_speed(&mut self, s: f64) {
        if let Engine::Video(p) = self {
            p.set_speed(s)
        }
    }
    fn reverse(&self) -> bool {
        if let Engine::Video(p) = self { p.reverse() } else { false }
    }
    fn play_reverse(&mut self, s: f64) {
        if let Engine::Video(p) = self {
            p.play_reverse(s)
        }
    }
    fn exact_is_quick(&self, us: i64) -> bool {
        if let Engine::Video(p) = self { p.exact_is_quick(us) } else { true }
    }
    fn settled(&self) -> bool {
        if let Engine::Video(p) = self { p.settled() } else { true }
    }
}

/// How a chapter is named in the Settings menu and the toast: its title, else "Chapter n", and where it starts.
fn chapter_label(c: &Chapter, i: usize, at: &str) -> String {
    let t = c.title.trim();
    if t.is_empty() { format!("Chapter {} \u{b7} {at}", i + 1) } else { format!("{t} \u{b7} {at}") }
}

/// The bar's own hits: the pointer over them keeps it up, and the photo's clicks and drags don't apply.
pub(super) fn is_bar_hit(h: Hit) -> bool {
    matches!(h, Hit::VideoBar | Hit::VideoPlay | Hit::VideoStop | Hit::VideoSeek | Hit::VideoMute | Hit::VideoVolume | Hit::VideoSettings | Hit::VideoTime | Hit::VideoFullscreen)
        || matches!(h, Hit::VideoPrevChapter | Hit::VideoNextChapter | Hit::VideoLoop | Hit::VideoSpeed | Hit::VideoSubs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click glides the handle there, a drag keeps up with the pointer, and playing on doesn't lag.
    #[test]
    fn a_slider_glides_only_when_it_jumps() {
        let t = Instant::now();
        let later = |ms: u64| t + Duration::from_millis(ms);
        let mut s = Slide::new();
        assert_eq!(s.step(0.5, false, 0.01, t), (0.5, false));
        assert_eq!(s.step(0.505, false, 0.01, later(16)), (0.505, false));
        let (at, moving) = s.step(0.9, true, 0.01, later(32));
        assert!(moving && at > 0.505 && at < 0.9);
        let (at, moving) = s.step(0.2, true, 0.01, later(300));
        assert!(!moving && at == 0.2);
        assert_eq!(s.step(0.2, false, 0.01, later(316)), (0.2, false));
        let (at, moving) = s.step(0.6, false, 0.01, later(332));
        assert!(moving && at > 0.2 && at < 0.6);
    }

    /// As the row narrows its parts go from the end, and none comes back for being small.
    #[test]
    fn the_row_drops_its_last_parts_first() {
        let all = [(Part::Full, 36.0), (Part::Mute, 36.0), (Part::Time, 140.0), (Part::Settings, 36.0)];
        assert_eq!(parts_that_fit(&all, 300.0), [Part::Full, Part::Mute, Part::Time, Part::Settings]);
        assert_eq!(parts_that_fit(&all, 212.0), [Part::Full, Part::Mute, Part::Time]);
        assert_eq!(parts_that_fit(&all, 150.0), [Part::Full, Part::Mute]);
        assert_eq!(parts_that_fit(&all, 20.0), []);
    }

    #[test]
    fn clock_texts() {
        assert_eq!(clock_text(0, false), "0:00");
        assert_eq!(clock_text(65_400_000, false), "1:05");
        assert_eq!(clock_text(760_000_000, false), "12:40");
        assert_eq!(clock_text(3_723_000_000, true), "1:02:03");
        assert_eq!(timecode(65_400_000, 25.0, false), "01:05:10");
        assert_eq!(timecode(65_983_000, 60.0, false), "01:05:59"); // picture 59 starts at .98333, stored as .983
        assert_eq!(timecode(3_723_040_000, 25.0, true), "1:02:03:01");
        assert_eq!(timecode(5_000_000, 0.0, false), "00:05:00");
        assert_eq!(timecode(760_000, 120.0, false), "00:00:091");
        assert_eq!(timecode(1_833_334, 120.0, false), "00:01:100");
        assert_eq!(timecode(1_000_000, 119.88, false), "00:01:000");
        // Late in a second, nearest is the next second's first picture.
        assert_eq!(timecode(1_999_000, 120.0, false), "00:02:000");
        // An NVIDIA capture's pictures (7.5 to 9 ms apart at 120 fps), stepped through: each one number on.
        let pts = [3_091_178, 3_100_222, 3_108_244, 3_115_778, 3_124_800, 3_132_500, 3_141_011, 3_150_044, 3_157_856];
        let got: Vec<String> = pts.iter().map(|&t| timecode(t, 120.008, false)).collect();
        let want: Vec<String> = (11..=19).map(|f| format!("00:03:{f:03}")).collect();
        assert_eq!(got, want);
        assert_eq!(timecode_template(30.0, false), "00:00:00");
        assert_eq!(timecode_template(100.0, false), "00:00:00");
        assert_eq!(timecode_template(120.0, true), "0:00:00:000");
        assert_eq!(timecode_template(0.0, false), "00:00:00");
        assert_eq!(speed_text(0.25), "0.25\u{00D7}");
        assert_eq!(speed_text(2.0), "2\u{00D7}");
    }
}

/// The whole percents a turn of the wheel (`delta`, 120 a notch) changes the volume by at `step` % a notch. What's short
/// of a whole one waits in `acc`, as the volume is kept in whole percents and a touchpad's small turns would round to
/// nothing; turning back drops it.
fn wheel_percent(acc: &mut f32, delta: f32, step: u32) -> f32 {
    if *acc * delta < 0.0 {
        *acc = 0.0;
    }
    *acc += delta / 120.0 * step as f32;
    let whole = (*acc + 0.001 * delta.signum()).trunc();
    *acc -= whole;
    whole
}

#[cfg(test)]
mod wheel_tests {
    use super::wheel_percent;

    #[test]
    fn wheel_volume_steps() {
        let mut acc = 0.0;
        assert_eq!(wheel_percent(&mut acc, 120.0, 5), 5.0);
        assert_eq!(wheel_percent(&mut acc, -240.0, 2), -4.0);
        // A touchpad's small turns add up to the same as a notch.
        let sum: f32 = (0..12).map(|_| wheel_percent(&mut acc, 10.0, 1)).sum();
        assert_eq!(sum, 1.0);
        // Turning back doesn't first use up what was left.
        acc = 0.0;
        assert_eq!(wheel_percent(&mut acc, 60.0, 1), 0.0);
        assert_eq!(wheel_percent(&mut acc, -120.0, 1), -1.0);
    }

    #[test]
    fn resume_points_follow_folders() {
        use crate::app::video::resume_moved;
        use std::path::{Path, PathBuf};
        let list = |a: &str, b: &str| vec![(PathBuf::from(a), 5), (PathBuf::from(b), 6)];
        let mut l = list(r"C:\films\one.mkv", r"C:\films 2\two.mkv");
        assert!(resume_moved(&mut l, Path::new(r"C:\Films"), Path::new(r"D:\seen")));
        assert_eq!(l, list(r"D:\seen\one.mkv", r"C:\films 2\two.mkv"));
        assert!(resume_moved(&mut l, Path::new(r"D:\seen\one.mkv"), Path::new(r"D:\seen\1.mkv")));
        assert_eq!(l, list(r"D:\seen\1.mkv", r"C:\films 2\two.mkv"));
        assert!(!resume_moved(&mut l, Path::new(r"D:\s"), Path::new(r"D:\t")));
    }

    /// Another track picked (or the device lost) while playing at 2x, and before the new player has opened too.
    #[test]
    #[ignore]
    fn opening_again_keeps_the_speed() {
        use crate::app::video::*;
        let dir = std::path::PathBuf::from(std::env::var_os("LOOKER_TEST_VIDEOS").expect("set LOOKER_TEST_VIDEOS"));
        let mut v = VideoView::for_motion(dir.join("streams.mkv"), true);
        let open = |v: &VideoView| {
            let mut p = Player::open(&v.path, gfx::Sendable(std::ptr::null_mut()), true, 0.0, true);
            while p.poll_open().is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(Engine::Video(p))
        };
        v.player = open(&v);
        v.player.as_mut().unwrap().set_speed(2.0);
        v.reopen();
        let r = v.resume.take().unwrap();
        assert!(v.player.is_none() && r.play && r.speed == 2.0);
        v.player = open(&v);
        v.speed = Some(r.speed);
        v.reopen();
        assert_eq!(v.resume.take().unwrap().speed, 2.0);
    }
}
