//! Playing an audio file (the audio view, app/audio.rs). A decode thread reads the file (imaging/audio.rs) about a
//! second ahead into a queue of blocks; a render thread feeds WASAPI (shared mode) from it at the file's own rate,
//! Windows converting to the device's (AUTOCONVERTPCM). More than two channels are folded to stereo here.
//!
//! The playhead is exact: the render thread keeps, for what it wrote, where each run of device frames came from in
//! the file (`State::segments`), and the device's own position (`IAudioClock`, stamped with the QPC time it was
//! read) says which device frame is being heard; between readings it runs on at the file's rate.
//!
//! Loops are seamless: the decode thread cuts the block at the loop's end and goes back to its start itself, so the
//! device never runs dry and the playhead follows through the segment map. A seek drops what's queued and what the
//! device holds, and fades the first 3 ms in.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::imaging::audio::{Block, Facts, Interrupter, Reader, Tags};
use crate::imaging::video::Info;

/// Decoded ahead of what the device holds.
const AHEAD_SECS: f64 = 1.0;
/// The fade-in after a seek or a start, in seconds.
const FADE_SECS: f64 = 0.003;

/// What opening found: the facts, the tags and the cover's encoded bytes.
pub struct Opened {
    pub facts: Facts,
    pub tags: Tags,
    pub cover: Option<Vec<u8>>,
}

struct Chunk {
    /// The file frame its first frame is.
    pos: i64,
    /// Interleaved, `out_channels` a frame.
    samples: Vec<f32>,
    /// Frames already written.
    read: usize,
}

struct State {
    chunks: VecDeque<Chunk>,
    /// Frames queued.
    queued: usize,
    epoch: u32,
    seek: Option<i64>,
    /// Where the decoder goes on from with what's queued kept (Loop turned on after it had read to the end).
    rewind: Option<i64>,
    /// The decoder reached the end of the file (not looping).
    end: bool,
    quit: bool,
    playing: bool,
    volume: f32,
    muted: bool,
    /// What loops, in file frames (`i64::MAX` as the end: the whole file), or nothing.
    looping: Option<(i64, i64)>,
    /// The position when nothing is heard yet (paused before any sound, right after a seek).
    anchor: i64,
    /// The render thread drops what the device holds (a seek).
    reset: bool,
    /// Runs of device frames as written: (first device frame, the file frame it is, length).
    segments: VecDeque<(i64, i64, i64)>,
    /// Device frames written since the last reset.
    written: i64,
    /// Device frames heard, and when (from `IAudioClock`).
    heard: Option<(f64, Instant)>,
    /// Played to the end and stopped there.
    finished: bool,
    error: Option<String>,
}

impl State {
    /// The file frame being heard at `now`.
    fn position(&self, now: Instant, rate: f64) -> i64 {
        let Some((played, at)) = self.heard else { return self.anchor };
        if self.segments.is_empty() {
            return self.anchor;
        }
        let mut dev = played;
        if self.playing {
            dev += now.saturating_duration_since(at).as_secs_f64() * rate;
        }
        let dev = (dev as i64).min(self.written);
        let first = self.segments[0];
        if dev < first.0 {
            return first.1;
        }
        for &(d, s, n) in &self.segments {
            if dev < d + n {
                return s + (dev - d);
            }
        }
        let last = self.segments[self.segments.len() - 1];
        last.1 + last.2
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.queued = 0;
        self.rewind = None;
        self.end = false;
        self.finished = false;
        self.reset = true;
        self.heard = None;
        self.segments.clear();
        self.written = 0;
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    interrupt: Mutex<Option<Interrupter>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

type OpenSlot = Arc<Mutex<Option<Result<Opened, String>>>>;

pub struct AudioPlayer {
    shared: Arc<Shared>,
    /// The facts in a video's shape, for the controls bar.
    pub info: Option<Info>,
    pub facts: Option<Facts>,
    pub tags: Tags,
    /// The cover's bytes, until the view takes them.
    pub cover: Option<Vec<u8>>,
    /// The whole file loops (the loop button / setting); a region loops whatever this says.
    pub looping: bool,
    region: Option<(i64, i64)>,
    /// Frames in the file, once the scan has counted them (more exact than the header's duration).
    total: Option<i64>,
    /// Where to go once it's open, in microseconds: the file's rate isn't known before.
    pending: Option<i64>,
    opened: OpenSlot,
}

impl AudioPlayer {
    /// Starts reading `path`'s audio stream `stream` (None: the best one), playing at once when `play`.
    pub fn open(path: &Path, stream: Option<i32>, play: bool, volume: f32, muted: bool) -> AudioPlayer {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                chunks: VecDeque::new(),
                queued: 0,
                epoch: 0,
                seek: None,
                rewind: None,
                end: false,
                quit: false,
                playing: play,
                volume,
                muted,
                looping: None,
                anchor: 0,
                reset: false,
                segments: VecDeque::new(),
                written: 0,
                heard: None,
                finished: false,
                error: None,
            }),
            wake: Condvar::new(),
            interrupt: Mutex::new(None),
        });
        let opened: OpenSlot = Arc::new(Mutex::new(None));
        let (s, p, o) = (shared.clone(), path.to_path_buf(), opened.clone());
        std::thread::Builder::new().name("audio-decode".into()).spawn(move || decode_thread(s, &p, stream, o)).ok();
        AudioPlayer { shared, info: None, facts: None, tags: Tags::default(), cover: None, looping: false, region: None, total: None, pending: None, opened }
    }

    /// The facts once the file is open (`Err` when it couldn't be); starts the sound then.
    pub fn poll_open(&mut self) -> Option<Result<(), String>> {
        if self.info.is_some() {
            return Some(Ok(()));
        }
        let r = self.opened.lock().ok()?.take()?;
        Some(r.map(|o| {
            let f = &o.facts;
            self.info = Some(Info::audio_only(f.duration_us, f.channels, f.rate, f.bit_rate, &f.codec()));
            let (rate, channels) = (f.rate as u32, if f.channels == 1 { 1 } else { 2 });
            let s = self.shared.clone();
            self.facts = Some(o.facts);
            if let Some(us) = self.pending.take() {
                self.seek(us, true);
            }
            std::thread::Builder::new().name("audio-render".into()).spawn(move || render_thread(s, rate, channels)).ok();
            self.tags = o.tags;
            self.cover = o.cover;
            self.apply_loop();
        }))
    }

    pub fn rate(&self) -> f64 {
        self.facts.as_ref().map_or(48000.0, |f| f.rate.max(1) as f64)
    }

    /// Frames in the file: counted by the scan when it's done, else from the header.
    pub fn total_frames(&self) -> i64 {
        self.total.or_else(|| self.facts.as_ref().map(|f| f.frames)).unwrap_or(0)
    }

    /// The scan counted the frames: the length follows.
    pub fn set_total_frames(&mut self, frames: i64) {
        self.total = Some(frames);
        let us = (frames as f64 * 1e6 / self.rate()) as i64;
        if let Some(i) = &mut self.info {
            i.duration_us = us;
        }
    }

    pub fn animating(&self) -> bool {
        self.info.is_none() || self.shared.lock().playing
    }

    pub fn playing(&self) -> bool {
        self.shared.lock().playing
    }

    pub fn set_playing(&mut self, play: bool) {
        let mut st = self.shared.lock();
        if st.playing == play {
            return;
        }
        if play && st.finished {
            let start = self.region.map_or(0, |r| r.0);
            drop(st);
            self.seek_frame(start);
            self.shared.lock().playing = true;
            return;
        }
        st.playing = play;
        self.shared.wake.notify_all();
    }

    /// The file frame being heard now.
    pub fn position_frame(&self) -> i64 {
        let rate = self.rate();
        self.shared.lock().position(Instant::now(), rate)
    }

    /// The time being heard now.
    pub fn position(&self) -> i64 {
        if let Some(us) = self.pending {
            return us;
        }
        (self.position_frame() as f64 * 1e6 / self.rate()) as i64
    }

    pub fn duration(&self) -> i64 {
        self.info.as_ref().map_or(0, |i| i.duration_us)
    }

    pub fn seek(&mut self, us: i64, _exact: bool) {
        if self.facts.is_none() {
            self.pending = Some(us.max(0));
            return;
        }
        let f = (us.max(0) as f64 * self.rate() / 1e6).round() as i64;
        self.seek_frame(f);
    }

    /// Jumps to file frame `frame` (clamped to the file).
    pub fn seek_frame(&mut self, frame: i64) {
        let total = self.total_frames();
        let frame = if total > 0 { frame.clamp(0, total) } else { frame.max(0) };
        let mut st = self.shared.lock();
        st.clear();
        st.epoch = st.epoch.wrapping_add(1);
        st.seek = Some(frame);
        st.anchor = frame;
        drop(st);
        self.shared.wake.notify_all();
        if let Some(i) = self.shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            i.interrupt();
        }
    }

    /// Its reader crashed or hung in a decode host (mediahost.rs): playing is over.
    pub fn crashed(&self) -> bool {
        self.shared.lock().error.as_deref().is_some_and(crate::decodehost::is_crash)
    }

    pub fn at_end(&self) -> bool {
        self.shared.lock().finished
    }

    pub fn set_looping(&mut self, on: bool) {
        self.looping = on;
        self.apply_loop();
    }

    /// The loop region in file frames (None: the whole file, as the loop button says).
    pub fn region(&self) -> Option<(i64, i64)> {
        self.region
    }

    /// Loops `r` (file frames), or stops looping a region. Playing from outside a new region jumps into it; from
    /// inside, the queue is read again from where it's heard (what was queued may run past the region's end).
    pub fn set_region(&mut self, r: Option<(i64, i64)>) {
        let r = r.filter(|(a, b)| b > a);
        if self.region == r {
            return;
        }
        self.region = r;
        self.apply_loop();
        let at = self.position_frame();
        match r {
            Some((a, b)) if at < a || at >= b => self.seek_frame(a),
            _ => {
                let playing = self.playing();
                if playing || r.is_some() {
                    self.seek_frame(at);
                }
            }
        }
    }

    fn apply_loop(&mut self) {
        let l = self.region.or(self.looping.then_some((0, i64::MAX)));
        let mut st = self.shared.lock();
        let was = std::mem::replace(&mut st.looping, l);
        if let (Some((a, _)), true, false) = (l, st.end, st.finished) {
            // It has all been read: round again after what's queued.
            st.end = false;
            st.rewind = Some(a);
        } else if was.is_some() && l.is_none() {
            // What's queued may have gone round already: it ends before that.
            st.rewind = None;
            let mut last = st.segments.back().map_or(i64::MIN, |s| s.1 + s.2 - 1);
            let turn = st.chunks.iter().position(|c| {
                let back = c.pos < last;
                last = c.pos;
                back
            });
            if let Some(i) = turn {
                let ch = self.facts.as_ref().map_or(2, |f| if f.channels == 1 { 1 } else { 2 });
                let gone: usize = st.chunks.drain(i..).map(|c| c.samples.len() / ch - c.read).sum();
                st.queued -= gone;
                st.end = true;
                st.epoch = st.epoch.wrapping_add(1); // (a block being read now is past it too)
            }
        }
        drop(st);
        self.shared.wake.notify_all();
    }

    pub fn set_volume(&mut self, volume: f32, muted: bool) {
        let mut st = self.shared.lock();
        st.volume = volume;
        st.muted = muted;
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_all();
        if let Some(i) = self.shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            i.interrupt();
        }
    }
}

/// How much of each channel goes left and right when a file's layout is folded to stereo (the LFE is left out, as
/// downmixes do).
fn fold(layout: &str, channels: usize) -> Vec<(f32, f32)> {
    const C: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let mut g: Vec<(f32, f32)> = crate::imaging::audio::speakers(layout, channels)
        .iter()
        .enumerate()
        .map(|(i, s)| match *s {
            "FL" => (1.0, 0.0),
            "FR" => (0.0, 1.0),
            "FC" => (C, C),
            "BC" | "TC" | "TFC" | "TBC" => (0.5, 0.5),
            "FLC" | "BL" | "SL" | "TFL" | "TBL" => (C, 0.0),
            "FRC" | "BR" | "SR" | "TFR" | "TBR" => (0.0, C),
            "LFE" | "LFE2" => (0.0, 0.0),
            // Not known: side by side.
            _ if i % 2 == 0 => (C, 0.0),
            _ => (0.0, C),
        })
        .collect();
    let full = g.iter().map(|g| g.0).sum::<f32>().max(g.iter().map(|g| g.1).sum()).max(1.0);
    for v in &mut g {
        *v = (v.0 / full, v.1 / full);
    }
    g
}

/// Folds frames to stereo by `gains` (one per channel), or copies mono and stereo.
fn to_output(s: &[f32], gains: &[(f32, f32)]) -> Vec<f32> {
    let channels = gains.len();
    if channels <= 2 {
        return s.to_vec();
    }
    let mut out = Vec::with_capacity(s.len() / channels * 2);
    for f in s.chunks_exact(channels) {
        let (mut l, mut r) = (0.0, 0.0);
        for (v, g) in f.iter().zip(gains) {
            l += v * g.0;
            r += v * g.1;
        }
        out.push(l);
        out.push(r);
    }
    out
}

fn decode_thread(shared: Arc<Shared>, path: &Path, stream: Option<i32>, opened: OpenSlot) {
    let t = Instant::now();
    let mut r = match Reader::open(path, stream) {
        Ok(r) => r,
        Err(e) => {
            crate::trace::mark(format!("audio: {e}"));
            shared.lock().error = Some(e.clone());
            if let Ok(mut o) = opened.lock() {
                *o = Some(Err(e));
            }
            return;
        }
    };
    let facts = r.facts.clone();
    crate::trace::mark(format!("audio: opened {} in {:.0} ms", crate::imaging::audio::format_line(&facts), t.elapsed().as_secs_f64() * 1000.0));
    let o = Opened { facts: facts.clone(), tags: r.tags(), cover: r.cover() };
    if let Ok(mut slot) = opened.lock() {
        *slot = Some(Ok(o));
    }
    *shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()) = Some(r.interrupter());
    let ch = facts.channels.max(1) as usize;
    let gains = fold(&facts.layout(), ch);
    // The frame the next block should start at, and whether anything has come since the loop last went round.
    let mut next = 0i64;
    let mut gave = false;
    let ahead = (facts.rate.max(1) as f64 * AHEAD_SECS) as usize;
    loop {
        let (seek, epoch, looping) = {
            let mut st = shared.lock();
            loop {
                if st.quit {
                    *shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    return;
                }
                if st.seek.is_some() || st.rewind.is_some() || (!st.end && st.queued < ahead) {
                    break;
                }
                st = shared.wake.wait_timeout(st, Duration::from_millis(100)).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
            }
            let rewind = st.rewind.take();
            (st.seek.take().or(rewind), st.epoch, st.looping)
        };
        if let Some(f) = seek {
            next = f;
            if let Err(e) = r.seek(f) {
                crate::trace::mark(format!("audio: seek: {e}"));
            }
            continue;
        }
        let back_to = match r.read() {
            Ok(Block::Samples(pos, s)) => {
                let n = s.len() / ch;
                let (mut from, mut take, mut wrap) = (0usize, n, None);
                if let Some((a, b)) = looping {
                    // A region set while elsewhere starts at its start (the seek that comes with it does that), but
                    // what was read before it is never queued.
                    if pos < a && pos + (n as i64) > a {
                        from = (a - pos) as usize;
                    }
                    if b != i64::MAX && pos + n as i64 >= b {
                        take = (b - pos).clamp(0, n as i64) as usize;
                        wrap = Some(a);
                    }
                }
                let samples = if take > from { to_output(&s[from * ch..take * ch], &gains) } else { Vec::new() };
                let mut st = shared.lock();
                if st.seek.is_some() || st.epoch != epoch {
                    continue;
                }
                next = pos + n as i64;
                if !samples.is_empty() {
                    gave = true;
                    st.queued += take - from;
                    st.chunks.push_back(Chunk { pos: pos + from as i64, samples, read: 0 });
                }
                wrap
            }
            Ok(Block::End) => match looping {
                Some((a, _)) if gave => Some(a),
                // (Or it loops, but there's nothing in it.)
                _ => {
                    let mut st = shared.lock();
                    if st.epoch == epoch && st.seek.is_none() {
                        st.end = true;
                    }
                    None
                }
            },
            Ok(Block::Interrupted) => {
                // For a seek (taken at the top); else it came too late: read on.
                let st = shared.lock();
                if st.seek.is_none() && !st.quit {
                    drop(st);
                    let _ = r.seek(next);
                }
                None
            }
            Err(e) => {
                crate::trace::mark(format!("audio: decode: {e}"));
                let mut st = shared.lock();
                st.error = Some(e);
                st.end = true;
                None
            }
        };
        if let Some(a) = back_to {
            // Seamless: the next block read is the loop's start, queued straight after.
            if shared.lock().seek.is_none() {
                next = a;
                gave = false;
                if let Err(e) = r.seek(a) {
                    crate::trace::mark(format!("audio: loop: {e}"));
                }
            }
        }
    }
}

/// This thread at Windows' audio priority until dropped (it holds a handle, which outlives the thread otherwise).
pub(crate) struct AudioPriority(windows::Win32::Foundation::HANDLE);

impl AudioPriority {
    pub(crate) fn new(task: windows::core::PCWSTR) -> Option<AudioPriority> {
        let mut index = 0u32;
        unsafe { windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(task, &mut index) }.ok().map(AudioPriority)
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// Whether `e` means the output device went (unplugged, switched off, its service restarting, none at all) or another
/// app has it to itself: it, or another, may be there later.
pub(crate) fn device_gone(e: &windows::core::Error) -> bool {
    use windows::Win32::Media::Audio::*;
    [AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_ENDPOINT_CREATE_FAILED, windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult()].contains(&e.code())
}

/// A test takes the output device away (once).
#[cfg(test)]
pub(crate) static LOSE_DEVICE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Another app has the output to itself, for a test.
#[cfg(test)]
pub(crate) static DEVICE_IN_USE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The default output device, and whether it still is: Windows leaves a stream on the device it was opened on when
/// another is chosen (or plugged in).
pub(crate) struct Output {
    devices: windows::Win32::Media::Audio::IMMDeviceEnumerator,
    id: String,
    asked: Instant,
}

impl Output {
    pub(crate) unsafe fn open() -> windows::core::Result<(Output, windows::Win32::Media::Audio::IMMDevice)> {
        use windows::Win32::Media::Audio::*;
        use windows::Win32::System::Com::*;
        unsafe {
            #[cfg(test)]
            if DEVICE_IN_USE.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AUDCLNT_E_DEVICE_IN_USE.into());
            }
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let id = device_id(&device).unwrap_or_default();
            Ok((Output { devices, id, asked: Instant::now() }, device))
        }
    }

    /// An error (`device_gone`) once another device is the default. Looks once a second.
    pub(crate) unsafe fn check(&mut self) -> windows::core::Result<()> {
        use windows::Win32::Media::Audio::*;
        #[cfg(test)]
        if LOSE_DEVICE.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
        }
        if self.asked.elapsed() < Duration::from_secs(1) {
            return Ok(());
        }
        self.asked = Instant::now();
        let now = unsafe { self.devices.GetDefaultAudioEndpoint(eRender, eConsole).ok().and_then(|d| device_id(&d)) };
        if now.is_some_and(|n| n != self.id) { Err(AUDCLNT_E_DEVICE_INVALIDATED.into()) } else { Ok(()) }
    }
}

unsafe fn device_id(d: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn render_thread(shared: Arc<Shared>, rate: u32, channels: u16) {
    let mut fails = 0;
    loop {
        let began = Instant::now();
        let Err(e) = (unsafe { run(&shared, rate, channels) }) else { return };
        if began.elapsed() > Duration::from_secs(2) {
            fails = 0;
        }
        if fails == 0 {
            crate::trace::mark(format!("audio: no sound: {e}"));
        }
        fails += 1;
        let gone = device_gone(&e);
        let mut st = shared.lock();
        if st.playing || st.written > 0 {
            // The device went (or another was chosen): on from what was being heard, on what's the default now. (Paused
            // in that moment too: what was written went with it.)
            let at = st.position(Instant::now(), rate as f64);
            st.clear();
            st.epoch = st.epoch.wrapping_add(1);
            st.seek = Some(at);
            st.anchor = at;
            shared.wake.notify_all();
        }
        if !gone || fails > 6 {
            st.error = Some(format!("No sound: {}", e.message()));
            st.playing = false;
        }
        // Tried again in a moment, once it's to play (Play pressed again, when it was stopped here).
        let since = Instant::now();
        while since.elapsed() < Duration::from_millis(400) || !st.playing {
            if st.quit {
                return;
            }
            st = shared.wake.wait_timeout(st, Duration::from_millis(100)).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

unsafe fn run(shared: &Shared, rate: u32, channels: u16) -> windows::core::Result<()> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::Media::KernelStreaming::{SPEAKER_FRONT_CENTER, SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE};
    // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    const IEEE_FLOAT: windows::core::GUID = windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _priority = crate::audio::AudioPriority::new(windows::core::w!("Audio"));
        let (mut output, device) = Output::open()?;
        // (Before the client, so it's closed after it.)
        let event = windows::core::Owned::new(CreateEventW(None, false, false, None)?);
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let ch = channels as usize;
        let block = 4 * channels;
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * block as u32,
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
            dwChannelMask: if channels == 1 { SPEAKER_FRONT_CENTER } else { SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT },
            SubFormat: IEEE_FLOAT,
        };
        // 100 ms of buffer at the file's rate; Windows converts it to the device's format.
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000,
            0,
            &format.Format,
            None,
        )?;
        client.SetEventHandle(*event)?;
        let size = client.GetBufferSize()? as usize;
        let render: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let clock_rate = clock.GetFrequency()?.max(1) as f64;
        let mut qpf = 0i64;
        let _ = QueryPerformanceFrequency(&mut qpf);
        // Device frames heard, and when.
        let heard = || -> Option<(f64, Instant)> {
            let (mut pos, mut qpc) = (0u64, 0u64);
            clock.GetPosition(&mut pos, Some(&mut qpc)).ok()?;
            let mut now_qpc = 0i64;
            let _ = QueryPerformanceCounter(&mut now_qpc);
            let now = Instant::now();
            let now_100ns = (now_qpc as f64 * 1e7 / qpf.max(1) as f64) as u64;
            let at = now.checked_sub(Duration::from_nanos(now_100ns.saturating_sub(qpc) * 100))?;
            Some((pos as f64 * rate as f64 / clock_rate, at))
        };
        let fade = ((rate as f64 * FADE_SECS) as usize).max(1);
        let mut faded = 0usize;
        let mut started = false;
        loop {
            WaitForSingleObject(*event, 20);
            if started || shared.lock().playing {
                output.check()?;
            }
            let mut st = shared.lock();
            if st.quit {
                let _ = client.Stop();
                return Ok(());
            }
            if st.reset {
                st.reset = false;
                let _ = client.Stop();
                let _ = client.Reset();
                started = false;
                faded = 0;
            }
            if !st.playing {
                if started {
                    let _ = client.Stop();
                    started = false;
                    // Where it stopped: the playhead holds there.
                    if let Some(h) = heard() {
                        st.heard = Some(h);
                    }
                }
                continue;
            }
            let queued = client.GetCurrentPadding()? as usize;
            let room = size.saturating_sub(queued);
            let n = room.min(st.queued);
            if n > 0 {
                let buf = render.GetBuffer(n as u32)? as *mut f32;
                let out = std::slice::from_raw_parts_mut(buf, n * ch);
                let gain = if st.muted { 0.0 } else { st.volume * st.volume };
                let mut done = 0usize;
                while done < n {
                    let Some(c) = st.chunks.front_mut() else { break };
                    let have = c.samples.len() / ch - c.read;
                    let take = have.min(n - done);
                    for i in 0..take {
                        let g = if faded < fade {
                            faded += 1;
                            gain * faded as f32 / fade as f32
                        } else {
                            gain
                        };
                        for k in 0..ch {
                            out[(done + i) * ch + k] = c.samples[(c.read + i) * ch + k] * g;
                        }
                    }
                    let src = c.pos + c.read as i64;
                    c.read += take;
                    let finished_chunk = c.read * ch >= c.samples.len();
                    let dev = st.written + done as i64;
                    match st.segments.back_mut() {
                        Some(last) if last.0 + last.2 == dev && last.1 + last.2 == src => last.2 += take as i64,
                        _ => st.segments.push_back((dev, src, take as i64)),
                    }
                    done += take;
                    if finished_chunk {
                        st.chunks.pop_front();
                    }
                }
                st.queued -= done;
                st.written += done as i64;
                render.ReleaseBuffer(done as u32, 0)?;
                shared.wake.notify_all();
                if !started {
                    client.Start()?;
                    started = true;
                }
            } else if queued == 0 && st.queued == 0 && st.end {
                // Played to the end (or sent there): it stops there.
                let now = Instant::now();
                let at = st.position(now, rate as f64);
                st.playing = false;
                st.finished = true;
                st.anchor = at;
                st.heard = None;
                let _ = client.Stop();
                started = false;
                continue;
            }
            if started {
                if let Some(h) = heard() {
                    st.heard = Some(h);
                    // Runs fully heard are let go (the last one stays: it places the playhead).
                    while st.segments.len() > 1 && (st.segments[0].0 + st.segments[0].2) as f64 <= h.0 {
                        st.segments.pop_front();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LOOKER_AUDIO=<file>: plays it (silent) with a half-second loop; the playhead must move and stay in it.
    #[test]
    #[ignore]
    fn loops_a_region() {
        let Some(p) = std::env::var_os("LOOKER_AUDIO") else { return };
        let mut pl = AudioPlayer::open(Path::new(&p), None, true, 0.0, true);
        while pl.poll_open().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let rate = pl.rate() as i64;
        let (a, b) = (rate * 2, rate * 2 + rate / 2);
        pl.set_region(Some((a, b)));
        let mut seen = Vec::new();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            seen.push(pl.position_frame());
        }
        println!("{:?}", seen.iter().map(|f| f - a).collect::<Vec<_>>());
        assert!(seen.iter().all(|&f| f >= a && f <= b), "left the loop");
        assert!(seen.windows(2).any(|w| w[1] < w[0]), "never wrapped");
        assert!(seen.windows(2).filter(|w| w[1] > w[0]).count() > 25, "didn't move");
    }

    #[test]
    fn folds_surround_to_stereo() {
        let s = [1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let o = to_output(&s, &fold("5.1", 6));
        assert_eq!(o.len(), 2);
        assert!(o[0] > 0.0 && o[1] == 0.0);
        assert_eq!(to_output(&[0.5, -0.5], &fold("stereo", 2)), vec![0.5, -0.5]);
    }

    #[test]
    fn playhead_follows_the_segments() {
        let mut st = State {
            chunks: VecDeque::new(),
            queued: 0,
            epoch: 0,
            seek: None,
            rewind: None,
            end: false,
            quit: false,
            playing: false,
            volume: 1.0,
            muted: false,
            looping: None,
            anchor: 7,
            reset: false,
            segments: VecDeque::new(),
            written: 0,
            heard: None,
            finished: false,
            error: None,
        };
        let now = Instant::now();
        assert_eq!(st.position(now, 48000.0), 7);
        // A loop: device frames 0..100 are file 900..1000, then 100..200 are file 500..600.
        st.segments.push_back((0, 900, 100));
        st.segments.push_back((100, 500, 100));
        st.written = 200;
        st.heard = Some((50.0, now));
        assert_eq!(st.position(now, 48000.0), 950);
        st.heard = Some((150.0, now));
        assert_eq!(st.position(now, 48000.0), 550);
        st.heard = Some((500.0, now));
        assert_eq!(st.position(now, 48000.0), 600);
    }

    /// The output device going away: it plays on from where it was, on what's the default then.
    #[test]
    #[ignore]
    fn plays_on_after_its_device_goes() {
        let p = std::path::PathBuf::from(std::env::var("LOOKER_TEST_VIDEOS").expect("set LOOKER_TEST_VIDEOS")).join("tone.wav");
        let mut pl = AudioPlayer::open(&p, None, true, 0.0, true);
        while pl.poll_open().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(1000));
        LOSE_DEVICE.store(true, std::sync::atomic::Ordering::Relaxed);
        let before = pl.position();
        std::thread::sleep(Duration::from_millis(1500));
        let after = pl.position();
        assert!(pl.playing() && after > before + 700_000 && after < before + 1_600_000, "{before} then {after}");
    }

    fn test_file(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var("LOOKER_TEST_VIDEOS").expect("set LOOKER_TEST_VIDEOS")).join(name)
    }

    fn wait_open(pl: &mut AudioPlayer) {
        while pl.poll_open().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn opened(name: &str, play: bool) -> AudioPlayer {
        let mut pl = AudioPlayer::open(&test_file(name), None, play, 0.0, true);
        wait_open(&mut pl);
        pl
    }

    fn ms(n: u64) {
        std::thread::sleep(Duration::from_millis(n));
    }

    /// Resuming (a seek before the file is open) goes to that time, whatever the file's rate.
    #[test]
    #[ignore]
    fn resumes_at_the_time_asked_for() {
        let mut pl = AudioPlayer::open(&test_file("s44.wav"), None, false, 0.0, true);
        pl.seek(100_000_000, true);
        assert_eq!(pl.position(), 100_000_000);
        wait_open(&mut pl);
        ms(300);
        assert!((pl.position() - 100_000_000).abs() < 1000, "at {}", pl.position());
        pl.set_playing(true);
        ms(700);
        assert!((100_100_000..101_000_000).contains(&pl.position()), "at {}", pl.position());
    }

    /// A seek to the very end ends it, and Play then starts it again.
    #[test]
    #[ignore]
    fn ends_after_a_seek_to_the_end() {
        let mut pl = opened("tone.wav", true);
        ms(300);
        pl.seek_frame(pl.total_frames());
        ms(700);
        assert!(pl.at_end() && !pl.playing());
        pl.set_playing(true);
        ms(500);
        assert!(pl.playing() && (50_000..700_000).contains(&pl.position()), "at {}", pl.position());
    }

    /// An interrupt that lands after its seek was taken doesn't send the file back to its start.
    #[test]
    #[ignore]
    fn a_late_interrupt_keeps_the_place() {
        let mut pl = opened("s44.wav", true);
        for i in 0..60 {
            pl.seek(100_000_000, true);
            while pl.shared.lock().seek.is_some() {
                std::hint::spin_loop();
            }
            if i % 2 == 1 {
                std::thread::sleep(Duration::from_micros(i * 10));
            }
            pl.shared.interrupt.lock().unwrap().as_ref().unwrap().interrupt();
            ms(40);
            assert!((99_900_000..101_000_000).contains(&pl.position()), "at {}", pl.position());
        }
    }

    /// Another app holds the output: it's silent meanwhile, and plays once it can.
    #[test]
    #[ignore]
    fn plays_once_the_output_is_free() {
        DEVICE_IN_USE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut pl = opened("tone.wav", true);
        ms(1000);
        DEVICE_IN_USE.store(false, std::sync::atomic::Ordering::Relaxed);
        pl.set_playing(true);
        ms(1500);
        assert!(pl.playing() && pl.position() > 500_000, "at {}", pl.position());
    }

    /// Loop turned on when all of it has been read already; and off again.
    #[test]
    #[ignore]
    fn loop_turned_on_near_the_end() {
        let mut pl = opened("short.wav", true);
        ms(250);
        pl.set_looping(true);
        ms(1500);
        assert!(pl.playing(), "it stopped at its end");
        pl.set_looping(false);
        ms(1100);
        assert!(pl.at_end() && !pl.playing(), "went round once more");
    }

    /// Paused in the moment the device goes: the playhead stays, and goes on from there.
    #[test]
    #[ignore]
    fn paused_as_the_device_goes() {
        let mut pl = opened("s44.wav", true);
        pl.seek(50_000_000, true);
        ms(1500);
        LOSE_DEVICE.store(true, std::sync::atomic::Ordering::Relaxed);
        pl.set_playing(false);
        ms(700);
        let at = pl.position();
        assert!((51_000_000..51_700_000).contains(&at), "at {at}");
        pl.set_playing(true);
        ms(900);
        assert!((at + 300_000..at + 1_100_000).contains(&pl.position()), "{at} then {}", pl.position());
    }

    /// The surrounds go to their own sides, and the centre to both, whatever the layout.
    #[test]
    fn folds_each_layout_by_its_channels() {
        let side = |layout: &str, n: usize, c: usize| {
            let mut f = vec![0.0f32; n];
            f[c] = 1.0;
            let o = to_output(&f, &fold(layout, n));
            (o[0] > 0.0, o[1] > 0.0)
        };
        const L: (bool, bool) = (true, false);
        const R: (bool, bool) = (false, true);
        const BOTH: (bool, bool) = (true, true);
        const NONE: (bool, bool) = (false, false);
        for (layout, want) in [
            ("5.0", vec![L, R, BOTH, L, R]),
            ("5.0(side)", vec![L, R, BOTH, L, R]),
            ("quad", vec![L, R, L, R]),
            ("4.0", vec![L, R, BOTH, BOTH]),
            ("2.1", vec![L, R, NONE]),
            ("3.0", vec![L, R, BOTH]),
            ("5.1", vec![L, R, BOTH, NONE, L, R]),
            ("6.1", vec![L, R, BOTH, NONE, BOTH, L, R]),
            ("7.0", vec![L, R, BOTH, L, R, L, R]),
            ("7.1", vec![L, R, BOTH, NONE, L, R, L, R]),
            ("3 channels (FL+FR+LFE)", vec![L, R, NONE]),
        ] {
            for (c, w) in want.iter().enumerate() {
                assert_eq!(side(layout, want.len(), c), *w, "{layout}, channel {c}");
            }
        }
    }
}
