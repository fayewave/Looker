//! Motion photos (`crate::motionphoto`): a photo with a short video. In photo mode a Motion pill sits bottom left, where a video's
//! controls start; pressing it plays the clip with every control a video has (video mode, its Motion toggle at the
//! row's left end), and that toggle brings the pill and the still back. Holding the left button still on the photo in photo
//! mode plays the clip while it's held, as a phone does. The clip plays in the video view (`VideoView` with
//! `motion` set: no resume point; while held, no bar or keys either), drawn in the photo's own box.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;

/// Held this long without moving, a press on a motion photo plays it (shorter, and every click would flicker).
const HOLD: Duration = Duration::from_millis(280);

/// How long the pill takes to give way to the controls, or to come back.
const MORPH: Duration = Duration::from_millis(300);

/// The pill off the edges: the cards' margin.
const PILL_MARGIN: f32 = 12.0;

/// Ease in and out (cubic): slow off the mark, quick through the middle, slow into place.
fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// The current photo's motion part: found (and copied out) on a thread of its own.
pub(super) struct MotionPhoto {
    pub photo: PathBuf,
    /// The thread's answer: Some(the video to play) or Some(None) when it has none; None while it looks.
    found: Arc<Mutex<Option<Option<PathBuf>>>>,
    pub video: Option<PathBuf>,
    pub looked: bool,
}

/// The Motion mark: a ring around a dot, centred on (cx, cy).
pub(super) fn draw_mark(g: &Gfx, cx: f32, cy: f32, c: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F) {
    ui::stroke(g, rect(cx - 6.5, cy - 6.5, 13.0, 13.0), 6.5, c);
    g.fill_round(rect(cx - 2.5, cy - 2.5, 5.0, 5.0), 2.5, c);
}

impl App {
    /// Each frame, before the video's: a new photo is looked at for a motion part (and starts in photo mode); a
    /// motion video playing for a photo no longer shown stops; a hold long enough starts one; a held one played to
    /// its end stops; video mode, once shrunk back into the pill, lets its video go.
    pub(super) fn sync_motion(&mut self) {
        let current = self.current_path().filter(|_| self.photo_up()).map(Path::to_path_buf);
        if self.motion.as_ref().map(|m| &m.photo) != current.as_ref() {
            self.stop_motion();
            self.motion_hold = None;
            self.motion_open = false;
            self.motion_morph = (0.0, 0.0, None);
            self.motion = current.map(|photo| {
                let found = Arc::new(Mutex::new(None));
                let (f, p) = (found.clone(), photo.clone());
                std::thread::Builder::new()
                    .name("motion-photo".into())
                    .spawn(move || {
                        let v = crate::motionphoto::find(&p).and_then(|s| crate::motionphoto::playable(&p, &s)).filter(|v| crate::decodehost::vets(v));
                        if let Ok(mut f) = f.lock() {
                            *f = Some(v);
                        }
                    })
                    .ok();
                MotionPhoto { photo, found, video: None, looked: false }
            });
        }
        if let Some(m) = self.motion.as_mut().filter(|m| !m.looked) {
            if let Some(v) = m.found.lock().ok().and_then(|mut f| f.take()) {
                m.video = v;
                m.looked = true;
                self.invalidate(); // the pill
            }
        }
        // Held still long enough on the photo: play.
        if let Some(at) = self.motion_hold {
            if self.pressed != Some(Hit::Viewport) || self.motion_open {
                self.motion_hold = None;
            } else if at.elapsed() >= HOLD && self.motion_ready() && !self.motion_playing() {
                self.motion_hold = None;
                self.start_motion(true);
            }
        }
        // Its video can't be played: the photo alone, without the pill. Or it's gone (something covered the photo):
        // photo mode, where the pill plays it again.
        if self.video.as_ref().is_some_and(|v| v.motion && v.failed) {
            self.stop_motion();
            self.motion_open = false;
            self.motion_morph = (0.0, 0.0, None);
            if let Some(m) = &mut self.motion {
                m.video = None;
            }
        } else if self.motion_open && !self.motion_playing() {
            self.motion_open = false;
            self.motion_morph = (0.0, 0.0, None);
        }
        // A held clip played through: the still again.
        let done = self.motion_held && self.video.as_ref().filter(|v| v.motion).and_then(|v| v.player.as_ref()).is_some_and(|p| p.info().is_some() && p.at_end());
        if done {
            self.stop_motion();
        }
        // Back in photo mode and the bar all the way back into the pill: the video goes.
        if !self.motion_open && !self.motion_held && self.motion_playing() && self.motion_k() <= 0.0 {
            self.stop_motion();
        }
    }

    /// The current photo has a motion part ready to play.
    pub(super) fn motion_ready(&self) -> bool {
        self.motion.as_ref().is_some_and(|m| m.video.is_some()) && self.photo_up() && self.placeholder.is_none()
    }

    pub(super) fn motion_playing(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.motion)
    }

    /// Still looking for a motion part, waiting out a hold, the pill and bar changing shape, or a motion video up
    /// (a held one's end, which the player itself no longer animates, brings the still back; a shrunk bar lets its
    /// video go): draw again next vsync.
    pub(super) fn motion_animating(&self) -> bool {
        self.motion_hold.is_some()
            || self.motion_morph.2.is_some_and(|at| at.elapsed() < MORPH)
            || (self.motion_playing() && (self.motion_held || !self.motion_open))
    }

    /// Still looking for a photo's motion part (on its thread): looked at again on the poll timer (`TIMER_POLL`).
    pub(super) fn motion_waiting(&self) -> bool {
        self.motion.as_ref().is_some_and(|m| !m.looked)
    }

    /// How far the pill has given way to the controls: 0 the pill, 1 the controls.
    pub(super) fn motion_k(&self) -> f32 {
        let (from, to, at) = self.motion_morph;
        let Some(at) = at else { return to };
        let t = (at.elapsed().as_secs_f32() / MORPH.as_secs_f32()).clamp(0.0, 1.0);
        from + (to - from) * ease_in_out(t)
    }

    /// Sets the pill growing into the bar (or back) from wherever it is now, over the time that much of the way
    /// takes.
    fn morph_to(&mut self, open: bool) {
        let now = self.motion_k();
        let to = if open { 1.0 } else { 0.0 };
        // Part way already (pressed again mid-change): the rest of the way, at the same pace.
        let left = (to - now).abs();
        let start = std::time::Instant::now() - MORPH.mul_f32(1.0 - left).min(MORPH);
        let from = if left >= 1.0 { now } else { 1.0 - to };
        self.motion_morph = (from, to, Some(start));
    }

    /// Plays the motion part from its start. `held`: while the button is down (it stops when it comes up); else
    /// video mode.
    fn start_motion(&mut self, held: bool) {
        let Some(video) = self.motion.as_ref().and_then(|m| m.video.clone()) else { return };
        self.stop_motion();
        self.motion_held = held;
        self.video = Some(video::VideoView::for_motion(video, !held));
        self.invalidate();
    }

    /// Back to the still.
    pub(super) fn stop_motion(&mut self) {
        if self.motion_playing() {
            self.video = None;
            self.invalidate();
        }
        self.motion_held = false;
    }

    /// The Motion button: photo mode to video mode (the pill grows into the bar, the clip plays), or back (the
    /// still at once, the bar shrinking back into the pill, then the video goes).
    pub(super) fn toggle_motion_open(&mut self) {
        if !self.motion_open {
            if !self.motion_ready() {
                return;
            }
            self.motion_hold = None;
            self.start_motion(false);
            self.motion_open = true;
            self.morph_to(true);
            self.video_moved = Instant::now();
        } else {
            self.motion_open = false;
            self.morph_to(false);
            if let Some(p) = self.player() {
                p.set_playing(false);
            }
        }
        self.hide_tooltip();
        self.invalidate();
    }

    /// The left button down on the photo: a hold may follow (photo mode only; in video mode a click plays and
    /// pauses, as on any video).
    pub(super) fn motion_press(&mut self) {
        if self.motion_ready() && !self.motion_playing() && !self.motion_open {
            self.motion_hold = Some(Instant::now());
        }
    }

    /// The pointer moved while pressed: a drag (a pan) isn't a hold.
    pub(super) fn motion_moved(&mut self, x: f32, y: f32) {
        if self.motion_hold.is_some() && (x - self.press_at.0).abs() + (y - self.press_at.1).abs() > self.click_slop() {
            self.motion_hold = None;
        }
    }

    /// The left button up: a hold's video stops.
    pub(super) fn motion_release(&mut self) {
        self.motion_hold = None;
        if self.motion_held {
            self.stop_motion();
        }
    }

    /// The pill, bottom left where a video's controls start: it fades out as they come in, and back in as they go.
    pub(super) fn draw_motion_bar(&mut self, g: &Gfx) {
        if !self.motion_ready() && !(self.motion_playing() && !self.motion_held) {
            return;
        }
        let k = self.motion_k();
        let face = (1.0 - k / 0.5).clamp(0.0, 1.0);
        if face <= 0.0 {
            return;
        }
        let mut a = self.image_area();
        a.bottom += self.preview_pad();
        let (w, h) = (a.right - a.left, if a.right - a.left < 360.0 { 30.0 } else { 44.0 });
        let label = wide("Live Photo");
        let tw = g.measure(&label, &g.fonts.caption).ceil();
        let pill_w = 14.0 + 13.0 + 8.0 + tw + 14.0;
        let left = g.snap(a.left + (PILL_MARGIN - self.left_inset()).max(0.0));
        if left + pill_w > a.right || a.bottom - a.top < h + 2.0 * PILL_MARGIN || w < 40.0 {
            return;
        }
        let c = rect(left, g.snap(a.bottom - PILL_MARGIN - h), pill_w, h);
        let radius = ui::R_SMALL + 6.0;
        let t = theme::t();
        g.push_fade(face, 1.0, 0.0, 0.0);
        ui::shadow(g, c, radius);
        g.fill_round(c, radius, rgb(t.sidebar));
        if self.hover == Some(Hit::MotionBadge) && !self.motion_open {
            g.fill_round(c, radius, gfx::rgba(t.text, 0.06));
        }
        ui::stroke(g, c, radius, rgb(t.divider));
        let (left, cy) = (c.left + 14.0, (c.top + c.bottom) / 2.0);
        draw_mark(g, left + 6.5, cy, rgb(t.text));
        g.text(&label, &g.fonts.caption, rect(left + 13.0 + 8.0, c.top, tw + 2.0, c.bottom - c.top), rgb(t.text), Align::Left);
        g.pop_fade();
        if k < 0.5 && !self.motion_open {
            self.hits.add(Hit::MotionBadge, c);
        }
    }
}
