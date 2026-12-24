//! Video and audio playback's decoders in a decode host (2026-11-17, the last of "crash-proof previews").
//!
//! The player (player.rs), the seek bar's previews, the audio player (audio.rs) and the waveform scan
//! (waveform.rs) read through `imaging::video::Decoder` and `imaging::audio::Reader` as ever; when decode hosts are
//! in use those are remote (`RemoteDecoder`, `RemoteReader`): a session in a host of their own (decodehost.rs's
//! `Session`, the media set), which opens the file with the shim there and answers one call at a time (`serve_video`,
//! `serve_audio`). A crash or hang in FFmpeg ends that session (the call says so, the file is set aside) and Looker
//! goes on.
//!
//! Pictures cross like this. GPU pictures: the host decodes on a D3D11 device of its own on the window's adapter
//! (found by its LUID), copies each picture into one of a few shared textures (NT handles, keyed mutexes: the host
//! takes key 0 and gives 1, Looker takes 1 and gives 0) and Looker copies it at once into a texture of its own on
//! the window's device (`Uploader::copy_surface`), recycled through a small pool, which the picture keeps (`Picture`'s
//! keep-alive). CPU pictures (software decoding, deinterlacing): their planes go into a shared section that Looker
//! maps; the decode thread uploads them from there as before. Sound and everything else go through the pipe.
//!
//! Interrupts (a seek while `next` waits on the file) are an event duplicated into the host, which a thread there
//! turns into `lv_interrupt`/`la_interrupt`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, LUID, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{GetCurrentProcess, ResetEvent, WaitForSingleObject};
use windows::core::Interface;

use crate::decodehost::{Session, wire};
use crate::imaging::video::{Chapter, Info, Item, LvFrame, Pass, Picture, TEXTURE, Track};

pub const SESSION_VIDEO: u8 = 14;
pub const SESSION_AUDIO: u8 = 15;
/// A session that only gets the host ready (its device made, the shim loaded) and closes: `warm`.
pub const SESSION_WARM: u8 = 16;

/// Session calls.
const NEXT: u8 = 1;
const NEXT_AUDIO: u8 = 2;
const SEEK: u8 = 3;
const RESUME: u8 = 4;
const STILL_AT: u8 = 6;
const READ: u8 = 1;
const READ_SEEK: u8 = 2;
const COVER: u8 = 3;
const TAGS: u8 = 4;
pub const CLOSE: u8 = 255;

/// How a picture crossed.
const VIA_TEXTURE: u8 = 0;
const VIA_SECTION: u8 = 1;
/// Shared textures in the ring: Looker copies each out at once, so a few are plenty.
const RING: usize = 4;
/// How long either side waits for the other's key on a shared texture.
const KEY_MS: u32 = 5000;

/// A keyed-mutex acquire that never blocks inside D3D (raw: windows-rs folds WAIT_TIMEOUT, a success code, into Ok).
/// Waiting there holds the device's lock, so Looker's UI thread couldn't draw meanwhile (playback missed twice the
/// vsyncs it does in one process): it's tried without waiting, and again after a moment, for up to `KEY_MS`.
unsafe fn acquire(m: &IDXGIKeyedMutex, key: u64) -> bool {
    let start = std::time::Instant::now();
    loop {
        if unsafe { (Interface::vtable(m).AcquireSync)(Interface::as_raw(m), key, 0).0 } == 0 {
            return true;
        }
        if start.elapsed().as_millis() as u32 > KEY_MS {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
}

// --- Looker's side: the video decoder ---------------------------------------------------------------------------

/// A texture back to its pool when the picture holding it goes.
struct Recycled {
    tex: Option<ID3D11Texture2D>,
    pool: Arc<Mutex<Vec<ID3D11Texture2D>>>,
}
// SAFETY: D3D11 resources are free-threaded; the window's device is multithread-protected.
unsafe impl Send for Recycled {}

impl Drop for Recycled {
    fn drop(&mut self) {
        if let (Some(t), Ok(mut p)) = (self.tex.take(), self.pool.lock()) {
            if p.len() < 6 {
                p.push(t);
            }
        }
    }
}

/// A mapped view of a host's shared section, unmapped when the picture holding it goes.
struct View {
    addr: *mut std::ffi::c_void,
    handle: isize,
}
// SAFETY: the view is read-only memory of this process; only the picture's owner reads it.
unsafe impl Send for View {}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Memory::UnmapViewOfFile(windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.addr });
            let _ = CloseHandle(HANDLE(self.handle as _));
        }
    }
}

/// One of the host's shared textures, opened on the window's device.
struct Slot {
    generation: u32,
    tex: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
}

/// Stops a remote decoder's or reader's current read from another thread.
#[derive(Clone)]
pub struct RemoteInterrupt(pub(crate) Arc<crate::decodehost::Cancel>);

impl RemoteInterrupt {
    pub fn interrupt(&self) {
        self.0.set();
    }
}

pub struct RemoteDecoder {
    s: Session,
    pub hardware: bool,
    pub frame_times: Vec<i64>,
    pub audio_tracks: Vec<Track>,
    pub video_tracks: Vec<Track>,
    pub sub_tracks: Vec<Track>,
    pub start_us: i64,
    pub chapters: Vec<Chapter>,
    pub passthrough: Option<Pass>,
    /// The window's device and a copier on it (None: CPU pictures only).
    device: Option<ID3D11Device>,
    up: Option<crate::yuv::Uploader>,
    slots: Vec<Option<Slot>>,
    pool: Arc<Mutex<Vec<ID3D11Texture2D>>>,
}

impl RemoteDecoder {
    /// Opens `path` in a host's session (`Decoder::open_with`'s arguments; `d3d11` the window's device or null).
    /// None when no host can be had (open it in Looker).
    pub fn open(path: &Path, d3d11: *mut std::ffi::c_void, flags: i32, video: Option<i32>, audio: Option<i32>) -> Option<Result<(RemoteDecoder, Info), String>> {
        let device = unsafe { ID3D11Device::from_raw_borrowed(&d3d11) }.cloned();
        let luid = device.as_ref().and_then(|d| unsafe { d.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetDesc().ok() }).map(|d| d.AdapterLuid);
        let fields = |w: &mut wire::W| {
            match luid {
                Some(l) => {
                    w.u8(1);
                    w.u32(l.LowPart);
                    w.i32(l.HighPart);
                }
                // (The host reads every field: left out, it couldn't tell what was asked, and never answered.)
                None => {
                    w.u8(0);
                    w.u32(0);
                    w.i32(0);
                }
            }
            w.i32(flags);
            w.i32(video.unwrap_or(-1));
            w.i32(audio.unwrap_or(-1));
        };
        let (s, answer) = match Session::open(SESSION_VIDEO, path, &fields) {
            Ok(x) => x,
            Err(None) => return None,
            Err(Some(e)) => return Some(Err(e)),
        };
        let mut r = wire::R(&answer);
        let parsed = (|| {
            if let Err(e) = r.status()? {
                return Some(Err(e));
            }
            let info: Info = wire::pod(&r.bytes()?)?;
            let n = r.u32()? as usize;
            let mut frame_times = Vec::with_capacity(n.min(1 << 24));
            for _ in 0..n {
                frame_times.push(r.i64()?);
            }
            let audio_tracks = tracks(&mut r)?;
            let video_tracks = tracks(&mut r)?;
            let sub_tracks = tracks(&mut r)?;
            let start_us = r.i64()?;
            let n = r.u32()? as usize;
            let mut chapters = Vec::with_capacity(n.min(1 << 12));
            for _ in 0..n {
                chapters.push(Chapter { start_us: r.i64()?, end_us: r.i64()?, title: r.str()? });
            }
            let passthrough = match r.u8()? {
                0 => None,
                _ => Some(Pass { codec: r.i32()?, rate: r.u32()?, channels: r.u32()? as u16 }),
            };
            let hardware = r.u8()? != 0;
            Some(Ok((info, frame_times, audio_tracks, video_tracks, sub_tracks, start_us, chapters, passthrough, hardware)))
        })();
        let (info, frame_times, audio_tracks, video_tracks, sub_tracks, start_us, chapters, passthrough, hardware) = match parsed {
            Some(Ok(x)) => x,
            Some(Err(e)) => return Some(Err(e)),
            None => return Some(Err("the decode host's answer was garbled".into())),
        };
        let up = device.as_ref().and_then(|d| crate::yuv::Uploader::new(d).ok());
        Some(Ok((
            RemoteDecoder { s, hardware, frame_times, audio_tracks, video_tracks, sub_tracks, start_us, chapters, passthrough, device, up, slots: (0..RING).map(|_| None).collect(), pool: Arc::new(Mutex::new(Vec::new())) },
            info,
        )))
    }

    pub fn interrupter(&self) -> Option<RemoteInterrupt> {
        self.s.cancel().map(RemoteInterrupt)
    }

    pub fn resume(&mut self) {
        let _ = self.s.call(&[RESUME]);
    }

    pub fn seek(&mut self, us: i64, exact: bool) -> Result<(), String> {
        let mut w = wire::W::default();
        w.u8(SEEK);
        w.i64(us);
        w.u8(exact as u8);
        let b = self.s.call(&w.0)?;
        wire::R(&b).status().ok_or("garbled")?
    }

    pub fn next(&mut self) -> Result<Item, String> {
        let b = self.s.call(&[NEXT])?;
        let mut r = wire::R(&b);
        r.status().ok_or("garbled")??;
        self.item(&mut r)
    }

    pub fn next_audio(&mut self) -> Result<Option<Item>, String> {
        let b = self.s.call(&[NEXT_AUDIO])?;
        let mut r = wire::R(&b);
        r.status().ok_or("garbled")??;
        Ok(match r.u8().ok_or("garbled")? {
            0 => None,
            _ => Some(self.item(&mut r)?),
        })
    }

    /// `Decoder::still_at`, in the host (fitting a picture to RGBA needs its AVFrame, which stays there).
    pub fn still_at(&mut self, us: i64, exact: bool, rotation: i32, box_w: u32, box_h: u32, tries: u32) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let mut w = wire::W::default();
        w.u8(STILL_AT);
        w.i64(us);
        w.u8(exact as u8);
        w.i32(rotation);
        w.u32(box_w);
        w.u32(box_h);
        w.u32(tries);
        let b = self.s.call(&w.0)?;
        let mut r = wire::R(&b);
        if let Err(e) = r.status().ok_or("garbled")? {
            return Err(e);
        }
        Ok(match r.u8().ok_or("garbled")? {
            0 => None,
            _ => Some((r.u32().ok_or("garbled")?, r.u32().ok_or("garbled")?, r.bytes().ok_or("garbled")?)),
        })
    }

    /// An item as the host sent it (`r` at its kind).
    fn item(&mut self, r: &mut wire::R) -> Result<Item, String> {
        let g = || "the decode host's picture was garbled".to_string();
        match r.u8().ok_or_else(g)? {
            0 => self.picture(r).ok_or_else(g),
            1 => {
                let pts = r.i64().ok_or_else(g)?;
                let bytes = r.bytes().ok_or_else(g)?;
                Ok(Item::Audio(pts, bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()))
            }
            2 => Ok(Item::End),
            3 => Ok(Item::Interrupted),
            k => Err(format!("unknown item {k}")),
        }
    }

    fn picture(&mut self, r: &mut wire::R) -> Option<Item> {
        let mut f: LvFrame = unsafe { std::mem::zeroed() };
        f.kind = crate::imaging::video::VIDEO;
        f.layout = r.i32()?;
        f.pts_us = r.i64()?;
        f.duration_us = r.i64()?;
        f.width = r.i32()?;
        f.height = r.i32()?;
        f.bit_depth = r.i32()?;
        f.shift = r.i32()?;
        f.chroma_w_shift = r.i32()?;
        f.chroma_h_shift = r.i32()?;
        f.nplanes = r.i32()?;
        f.matrix = r.i32()?;
        f.full_range = r.i32()?;
        f.transfer = r.i32()?;
        f.primaries = r.i32()?;
        match r.u8()? {
            VIA_TEXTURE => {
                let (slot, generation, handle) = (r.u8()? as usize, r.u32()?, r.u64()?);
                let up = self.up.as_ref()?;
                let child = self.s.child()?;
                if self.slots.get(slot)?.as_ref().is_none_or(|s| s.generation != generation) {
                    let dev1: ID3D11Device1 = self.device.as_ref()?.cast().ok()?;
                    let tex: ID3D11Texture2D = unsafe {
                        let mut local = HANDLE::default();
                        DuplicateHandle(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(child)), HANDLE(handle as _), GetCurrentProcess(), &mut local, 0, false, DUPLICATE_SAME_ACCESS).ok()?;
                        let t = dev1.OpenSharedResource1(local);
                        let _ = CloseHandle(local);
                        t.ok()?
                    };
                    let mutex: IDXGIKeyedMutex = tex.cast().ok()?;
                    self.slots[slot] = Some(Slot { generation, tex, mutex });
                }
                let s = self.slots[slot].as_ref()?;
                let mut src = f.clone_head();
                src.texture = s.tex.as_raw();
                src.texture_index = 0;
                let copy = unsafe {
                    if !acquire(&s.mutex, 1) {
                        return None;
                    }
                    let reuse = self.pool.lock().ok().and_then(|mut p| p.pop());
                    let c = up.copy_surface(&src, reuse);
                    let _ = s.mutex.ReleaseSync(0);
                    c.ok()?
                };
                f.layout = TEXTURE;
                f.nplanes = 2;
                f.texture = copy.as_raw();
                f.texture_index = 0;
                Some(Item::Picture(Picture::kept(f, Box::new(Recycled { tex: Some(copy), pool: self.pool.clone() }))))
            }
            _ => {
                let (handle, total) = (r.u64()?, r.u64()? as usize);
                let mut offsets = [0u64; 4];
                for i in 0..4 {
                    f.linesize[i] = r.i32()?;
                    offsets[i] = r.u64()?;
                }
                let child = self.s.child()?;
                let view = unsafe {
                    let mut local = HANDLE::default();
                    DuplicateHandle(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(child)), HANDLE(handle as _), GetCurrentProcess(), &mut local, 0, false, DUPLICATE_SAME_ACCESS).ok()?;
                    let v = windows::Win32::System::Memory::MapViewOfFile(local, windows::Win32::System::Memory::FILE_MAP_READ, 0, 0, total);
                    if v.Value.is_null() {
                        let _ = CloseHandle(local);
                        return None;
                    }
                    View { addr: v.Value, handle: local.0 as isize }
                };
                for i in 0..4 {
                    if f.linesize[i] != 0 {
                        f.data[i] = unsafe { (view.addr as *const u8).add(offsets[i] as usize) };
                    }
                }
                Some(Item::Picture(Picture::kept(f, Box::new(view))))
            }
        }
    }
}

fn tracks(r: &mut wire::R) -> Option<Vec<Track>> {
    let n = r.u32()? as usize;
    let mut v = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        v.push(wire::pod(&r.bytes()?)?);
    }
    Some(v)
}

/// Gets a playback host ready on the window's GPU in the background (once per process): its D3D11 device made and
/// the shim loaded, so the first video opens without that (~0.2 s).
/// The window's hardware device is ready: a media host is warmed on its adapter once something wants one
/// (`want_for`). Not before (3.0.90.0, RAM audit): a warm host held ~14 MB of memory, ~64 MB committed and 10 MB
/// of video memory for the whole run, in sessions that never played anything.
pub fn warm(dev: &ID3D11Device) {
    let Some(luid) = (unsafe { dev.cast::<IDXGIDevice>().ok().and_then(|d| d.GetAdapter().ok()).and_then(|a| a.GetDesc().ok()) }).map(|d| d.AdapterLuid) else { return };
    *WARM_ON.lock().unwrap() = Some((luid.LowPart, luid.HighPart));
    if WANTED.load(std::sync::atomic::Ordering::Relaxed) {
        start_warm();
    }
}

/// A folder showing (`paths`) has a video or a sound in it: the first one played needn't wait for a host.
pub fn want_for<'a>(paths: impl IntoIterator<Item = &'a Path>) {
    use std::sync::atomic::Ordering;
    if WANTED.load(Ordering::Relaxed) {
        return;
    }
    // By extension alone (`of_path` may open a `.ts`: not on the UI thread for every row).
    let media = |p: &Path| {
        let Some(ext) = p.extension().and_then(|e| e.to_str()).filter(|e| e.len() <= 16) else { return false };
        let mut low = [0u8; 16];
        low[..ext.len()].copy_from_slice(ext.as_bytes());
        low[..ext.len()].make_ascii_lowercase();
        let ext = std::str::from_utf8(&low[..ext.len()]).ok();
        matches!(crate::format::from_extension(ext), crate::format::Format::Video | crate::format::Format::Audio)
    };
    if paths.into_iter().any(media) {
        WANTED.store(true, Ordering::Relaxed);
        start_warm();
    }
}

static WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The hardware adapter's LUID, once `warm` has seen it.
static WARM_ON: std::sync::Mutex<Option<(u32, i32)>> = std::sync::Mutex::new(None);

fn start_warm() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !crate::decodehost::active() {
        return;
    }
    let Some((low, high)) = *WARM_ON.lock().unwrap() else { return };
    let luid = LUID { LowPart: low, HighPart: high };
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("media-warm".into()).spawn(move || {
            let fields = |w: &mut wire::W| {
                w.u32(luid.LowPart);
                w.i32(luid.HighPart);
            };
            // Opened and closed at once: the host goes back to the media set, ready.
            let _ = Session::open(SESSION_WARM, Path::new(""), &fields);
        });
    });
}

/// The host's side of `warm`.
pub fn serve_warm(r: &mut wire::R) {
    if let (Some(_), Some(low), Some(high)) = (r.path(), r.u32(), r.i32()) {
        let _ = device_on(LUID { LowPart: low, HighPart: high });
        // Loads looker_video.dll (and FFmpeg's): the probe of nothing fails after that.
        let _ = crate::imaging::video::probe(Path::new(""));
    }
    let mut w = wire::answer();
    w.u8(0);
    let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
}

// --- Looker's side: the audio reader ----------------------------------------------------------------------------

pub struct RemoteReader {
    s: Session,
    /// The last block read (`Reader::read` lends it out).
    pub block: Vec<f32>,
}

/// A read's answer.
pub enum Read {
    Samples(i64),
    End,
    Interrupted,
}

impl RemoteReader {
    /// Opens `path`'s audio stream in a host's session; None when no host can be had.
    pub fn open(path: &Path, stream: Option<i32>) -> Option<Result<(RemoteReader, crate::imaging::audio::Facts), String>> {
        let (s, answer) = match Session::open(SESSION_AUDIO, path, &|w| w.i32(stream.unwrap_or(-1))) {
            Ok(x) => x,
            Err(None) => return None,
            Err(Some(e)) => return Some(Err(e)),
        };
        let mut r = wire::R(&answer);
        let facts = match r.status() {
            Some(Ok(())) => match r.bytes().and_then(|b| wire::pod(&b)) {
                Some(f) => f,
                None => return Some(Err("the decode host's answer was garbled".into())),
            },
            Some(Err(e)) => return Some(Err(e)),
            None => return Some(Err("the decode host's answer was garbled".into())),
        };
        Some(Ok((RemoteReader { s, block: Vec::new() }, facts)))
    }

    pub fn interrupter(&self) -> Option<RemoteInterrupt> {
        self.s.cancel().map(RemoteInterrupt)
    }

    pub fn read(&mut self) -> Result<Read, String> {
        let b = self.s.call(&[READ])?;
        let mut r = wire::R(&b);
        r.status().ok_or("garbled")??;
        Ok(match r.u8().ok_or("garbled")? {
            0 => {
                let pos = r.i64().ok_or("garbled")?;
                let bytes = r.bytes().ok_or("garbled")?;
                self.block.clear();
                self.block.extend(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                Read::Samples(pos)
            }
            1 => Read::End,
            _ => Read::Interrupted,
        })
    }

    pub fn seek(&mut self, frame: i64) -> Result<(), String> {
        let mut w = wire::W::default();
        w.u8(READ_SEEK);
        w.i64(frame);
        let b = self.s.call(&w.0)?;
        wire::R(&b).status().ok_or("garbled")?
    }

    pub fn cover(&mut self) -> Option<Vec<u8>> {
        let b = self.s.call(&[COVER]).ok()?;
        let mut r = wire::R(&b);
        r.status()?.ok()?;
        match r.u8()? {
            0 => None,
            _ => r.bytes(),
        }
    }

    pub fn tags(&mut self) -> crate::imaging::audio::Tags {
        let read = |s: &mut Session| -> Option<crate::imaging::audio::Tags> {
            let b = s.call(&[TAGS]).ok()?;
            let mut r = wire::R(&b);
            r.status()?.ok()?;
            Some(crate::imaging::audio::Tags {
                title: r.str()?,
                artist: r.str()?,
                album: r.str()?,
                album_artist: r.str()?,
                date: r.str()?,
                genre: r.str()?,
                track: r.str()?,
                disc: r.str()?,
                composer: r.str()?,
                comment: r.str()?,
                bpm: r.str()?,
                key: r.str()?,
            })
        };
        read(&mut self.s).unwrap_or_default()
    }
}

// --- The host's side --------------------------------------------------------------------------------------------

thread_local! {
    /// The device the host decodes on, by adapter: kept between sessions (making one costs ~100 ms).
    static DEVICE: std::cell::RefCell<Option<(LUID, ID3D11Device)>> = const { std::cell::RefCell::new(None) };
}

/// A hardware D3D11 device (with video support, multithread-protected, as gfx.rs makes the window's) on the
/// adapter `luid`.
fn device_on(luid: LUID) -> Option<ID3D11Device> {
    if let Some(d) = DEVICE.with(|d| d.borrow().as_ref().filter(|(l, _)| l.LowPart == luid.LowPart && l.HighPart == luid.HighPart).map(|(_, d)| d.clone()))
        // Not one Windows has taken away since (a driver reset).
        && unsafe { d.GetDeviceRemovedReason() }.is_ok()
    {
        return Some(d);
    }
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut i = 0;
        let adapter = loop {
            let a = f.EnumAdapters1(i).ok()?;
            let d = a.GetDesc1().ok()?;
            if d.AdapterLuid.LowPart == luid.LowPart && d.AdapterLuid.HighPart == luid.HighPart {
                break a;
            }
            i += 1;
        };
        let mut dev = None;
        windows::Win32::Graphics::Direct3D11::D3D11CreateDevice(
            &adapter,
            windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )
        .ok()?;
        let dev: ID3D11Device = dev?;
        if let Ok(mt) = dev.GetImmediateContext().and_then(|c| c.cast::<ID3D11Multithread>()) {
            let _ = mt.SetMultithreadProtected(true);
        }
        DEVICE.with(|d| *d.borrow_mut() = Some((luid, dev.clone())));
        Some(dev)
    }
}

/// Whether `dev` makes shared textures of the decoder's formats (8-bit NV12 and 10-bit P010).
fn can_share(dev: &ID3D11Device) -> bool {
    [DXGI_FORMAT_NV12, DXGI_FORMAT_P010].iter().all(|&f| {
        let mut r = Ring { slots: Vec::new(), next: 0, generation: 0, shape: (0, 0, DXGI_FORMAT_UNKNOWN) };
        r.fit(dev, (64, 64, f))
    })
}

/// The host's shared textures pictures are copied into for Looker.
struct Ring {
    slots: Vec<(ID3D11Texture2D, IDXGIKeyedMutex, HANDLE)>,
    next: usize,
    generation: u32,
    shape: (u32, u32, DXGI_FORMAT),
}

impl Ring {
    fn clear(&mut self) {
        for (_, _, h) in self.slots.drain(..) {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }

    /// Ready for pictures of `shape` (made again when it changes); false when shared textures can't be made.
    fn fit(&mut self, dev: &ID3D11Device, shape: (u32, u32, DXGI_FORMAT)) -> bool {
        if self.shape == shape && self.slots.len() == RING {
            return true;
        }
        self.clear();
        self.generation += 1;
        self.shape = shape;
        for _ in 0..RING {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: shape.0,
                Height: shape.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: shape.2,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,
            };
            let made = unsafe {
                let mut t = None;
                dev.CreateTexture2D(&desc, None, Some(&mut t)).ok().and_then(|_| t).and_then(|t: ID3D11Texture2D| {
                    let m: IDXGIKeyedMutex = t.cast().ok()?;
                    let r: IDXGIResource1 = t.cast().ok()?;
                    let h = r.CreateSharedHandle(None, (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0, None).ok()?;
                    Some((t, m, h))
                })
            };
            match made {
                Some(s) => self.slots.push(s),
                None => {
                    self.clear();
                    return false;
                }
            }
        }
        true
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The interrupt event's watcher: `interrupt` on each signal until the session ends.
pub(crate) struct Watcher {
    done: Arc<std::sync::atomic::AtomicBool>,
    event: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watcher {
    pub(crate) fn start(event: u64, interrupt: impl Fn() + Send + 'static) -> Option<Watcher> {
        if event == 0 {
            return None;
        }
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let ev = event as isize;
        let thread = std::thread::Builder::new()
            .name("interrupts".into())
            .spawn(move || loop {
                if unsafe { WaitForSingleObject(HANDLE(ev as _), u32::MAX) } != WAIT_OBJECT_0 || d.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                unsafe {
                    let _ = ResetEvent(HANDLE(ev as _));
                }
                interrupt();
            })
            .ok()?;
        Some(Watcher { done, event: ev, thread: Some(thread) })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Release);
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(HANDLE(self.event as _));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A frame's facts, without its pointers (both sides).
trait Head {
    fn clone_head(&self) -> LvFrame;
}

impl Head for LvFrame {
    fn clone_head(&self) -> LvFrame {
        let mut f: LvFrame = unsafe { std::mem::zeroed() };
        f.kind = self.kind;
        f.layout = self.layout;
        f.pts_us = self.pts_us;
        f.duration_us = self.duration_us;
        f.width = self.width;
        f.height = self.height;
        f.bit_depth = self.bit_depth;
        f.shift = self.shift;
        f.chroma_w_shift = self.chroma_w_shift;
        f.chroma_h_shift = self.chroma_h_shift;
        f.nplanes = self.nplanes;
        f.matrix = self.matrix;
        f.full_range = self.full_range;
        f.transfer = self.transfer;
        f.primaries = self.primaries;
        f
    }
}

fn write_head(w: &mut wire::W, f: &LvFrame) {
    for v in [f.layout] {
        w.i32(v);
    }
    w.i64(f.pts_us);
    w.i64(f.duration_us);
    for v in [f.width, f.height, f.bit_depth, f.shift, f.chroma_w_shift, f.chroma_h_shift, f.nplanes, f.matrix, f.full_range, f.transfer, f.primaries] {
        w.i32(v);
    }
}

/// The rows of each plane of a CPU picture (yuv.rs's `plane_specs`).
fn plane_rows(f: &LvFrame) -> [usize; 4] {
    let h = f.height.max(1) as usize;
    let ch = (h + (1 << f.chroma_h_shift) - 1) >> f.chroma_h_shift;
    match f.layout {
        crate::imaging::video::RGBA => [h, 0, 0, 0],
        _ => match f.nplanes {
            2 => [h, ch, 0, 0],
            4 => [h, ch, ch, h],
            _ => [h, ch, ch, 0],
        },
    }
}

/// `looker.exe --decode-host`'s video session: opens the file (fields after the path in `r`), answers, then serves
/// calls from `input` until Looker closes it (or goes).
pub fn serve_video(r: &mut wire::R, input: &mut impl std::io::Read, event: u64) {
    use crate::imaging::video::Decoder;
    let send = |w: wire::W| {
        let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
    };
    let fields = (|| Some((r.path()?, r.u8()?, r.u32()?, r.i32()?, r.i32()?, r.i32()?, r.i32()?)))();
    let Some((path, has_luid, low, high, flags, video, audio)) = fields else { return };
    // Pictures cross as shared textures; a device that can't share both of the decoder's formats decodes on the CPU.
    let dev = (has_luid != 0).then(|| device_on(LUID { LowPart: low, HighPart: high })).flatten().filter(can_share);
    let raw = dev.as_ref().map_or(std::ptr::null_mut(), |d| d.as_raw());
    let opened = Decoder::open_here(&path, raw, flags | crate::imaging::video::COPIED, (video >= 0).then_some(video), (audio != -1).then_some(audio)); // (-2: ALL_AUDIO)
    let mut w = wire::answer();
    let mut dec = match opened {
        Ok((d, info)) => {
            w.u8(0);
            w.bytes(wire::pod_bytes(&info));
            let t = d.frame_times();
            w.u32(t.len() as u32);
            for v in t {
                w.i64(v);
            }
            for list in [d.audio_tracks(), d.video_tracks(), d.sub_tracks()] {
                w.u32(list.len() as u32);
                for t in &list {
                    w.bytes(wire::pod_bytes(t));
                }
            }
            w.i64(d.start_us());
            let ch = d.chapters();
            w.u32(ch.len() as u32);
            for c in &ch {
                w.i64(c.start_us);
                w.i64(c.end_us);
                w.str(&c.title);
            }
            match d.passthrough() {
                Some(p) => {
                    w.u8(1);
                    w.i32(p.codec);
                    w.u32(p.rate);
                    w.u32(p.channels as u32);
                }
                None => w.u8(0),
            }
            w.u8(d.hardware() as u8);
            send(w);
            d
        }
        Err(e) => {
            w.u8(1);
            w.str(&e);
            send(w);
            // Looker closes the session at once; wait for that so the frames stay in step.
            while let Some(f) = wire::read_frame(input) {
                if f.first() == Some(&CLOSE) {
                    break;
                }
            }
            return;
        }
    };
    let interrupter = dec.interrupter();
    let watcher = Watcher::start(event, move || interrupter.interrupt());
    let mut ring = Ring { slots: Vec::new(), next: 0, generation: 0, shape: (0, 0, DXGI_FORMAT_UNKNOWN) };
    // Test hook: a file whose name holds LOOKER_TEST_CRASH_PLAY's text crashes the session 48 pictures in (FFmpeg
    // crashing mid-file, as a corrupt stream would).
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let crash_at = std::env::var("LOOKER_TEST_CRASH_PLAY").ok().filter(|v| !v.is_empty() && name.contains(&v.to_lowercase())).map(|_| 48u32);
    let mut nexts = 0u32;
    // The last CPU picture's shared section, open until Looker has mapped it (it calls again only after).
    let mut section: Option<HANDLE> = None;
    while let Some(frame) = wire::read_frame(input) {
        if let Some(h) = section.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        let mut c = wire::R(&frame);
        let mut w = wire::answer();
        match c.u8() {
            Some(NEXT) => {
                nexts += 1;
                if crash_at.is_some_and(|n| nexts >= n) {
                    unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
                }
                let item = dec.next();
                send_item(&mut w, item, dev.as_ref(), &mut ring, &mut section);
            }
            Some(NEXT_AUDIO) => match dec.next_audio() {
                Ok(None) => {
                    w.u8(0);
                    w.u8(0);
                }
                Ok(Some(item)) => {
                    w.u8(0);
                    w.u8(1);
                    write_item(&mut w, item, dev.as_ref(), &mut ring, &mut section);
                }
                Err(e) => {
                    w.u8(1);
                    w.str(&e);
                }
            },
            Some(SEEK) => {
                let (Some(us), Some(exact)) = (c.i64(), c.u8()) else { break };
                match dec.seek(us, exact != 0) {
                    Ok(()) => w.u8(0),
                    Err(e) => {
                        w.u8(1);
                        w.str(&e);
                    }
                }
            }
            Some(RESUME) => {
                dec.resume();
                w.u8(0);
            }
            Some(STILL_AT) => {
                let (Some(us), Some(exact), Some(rot), Some(bw), Some(bh), Some(tries)) = (c.i64(), c.u8(), c.i32(), c.u32(), c.u32(), c.u32()) else { break };
                match dec.still_at(us, exact != 0, rot, bw, bh, tries) {
                    Ok(Some((sw, sh, px))) => {
                        w.u8(0);
                        w.u8(1);
                        w.u32(sw);
                        w.u32(sh);
                        w.bytes(&px);
                    }
                    Ok(None) => {
                        w.u8(0);
                        w.u8(0);
                    }
                    Err(e) => {
                        w.u8(1);
                        w.str(&e);
                    }
                }
            }
            _ => break, // CLOSE, or garbled
        }
        send(w);
    }
    if let Some(h) = section.take() {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    drop(watcher);
    drop(dec);
    drop(ring);
    if let Some(d) = &dev {
        release(d);
    }
}

/// Lets a closed session's surfaces go now. The device stays for the host's next session, and D3D11 only frees what
/// was let go of when its context is next flushed: an idle host kept 3 GB of an 8K video's.
fn release(dev: &ID3D11Device) {
    unsafe {
        if let Ok(ctx) = dev.GetImmediateContext() {
            ctx.ClearState();
            ctx.Flush();
        }
    }
}

/// `next`'s answer: the status, then the item.
fn send_item(w: &mut wire::W, item: Result<Item, String>, dev: Option<&ID3D11Device>, ring: &mut Ring, section: &mut Option<HANDLE>) {
    match item {
        Ok(i) => {
            w.u8(0);
            write_item(w, i, dev, ring, section);
        }
        Err(e) => {
            w.u8(1);
            w.str(&e);
        }
    }
}

/// An item for Looker: kind 0 a picture (its facts, then how it crosses), 1 sound, 2 the end, 3 interrupted.
fn write_item(w: &mut wire::W, item: Item, dev: Option<&ID3D11Device>, ring: &mut Ring, section: &mut Option<HANDLE>) {
    match item {
        Item::Picture(p) => {
            w.u8(0);
            if p.layout == TEXTURE {
                if let Some((slot, generation, handle)) = dev.and_then(|d| copy_to_ring(d, &p, ring)) {
                    write_head(w, &p);
                    w.u8(VIA_TEXTURE);
                    w.u8(slot as u8);
                    w.u32(generation);
                    w.u64(handle);
                    return;
                }
            }
            write_head(w, &p);
            w.u8(VIA_SECTION);
            // A texture that couldn't be shared has no planes: Looker gets an empty picture (the frame is skipped).
            let rows = plane_rows(&p);
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut offsets = [0u64; 4];
            let mut lines = [0i32; 4];
            let mut at = 0u64;
            for i in 0..4 {
                let stride = p.linesize[i];
                if p.layout == TEXTURE || p.data[i].is_null() || stride <= 0 || rows[i] == 0 {
                    continue;
                }
                let len = stride as usize * rows[i];
                chunks.push(unsafe { std::slice::from_raw_parts(p.data[i], len) });
                offsets[i] = at;
                lines[i] = stride;
                at += len as u64;
            }
            let h = crate::decodehost::share_pub(&chunks);
            w.u64(h.map_or(0, |h| h.0 as u64));
            w.u64(at);
            for i in 0..4 {
                w.i32(lines[i]);
                w.u64(offsets[i]);
            }
            *section = h;
        }
        Item::Audio(pts, samples) => {
            w.u8(1);
            w.i64(pts);
            let mut b = Vec::with_capacity(samples.len() * 4);
            for s in samples {
                b.extend_from_slice(&s.to_le_bytes());
            }
            w.bytes(&b);
        }
        Item::End => w.u8(2),
        Item::Interrupted => w.u8(3),
    }
}

/// Copies GPU picture `p` into the next shared texture: (its slot, the ring's generation, its handle here).
fn copy_to_ring(dev: &ID3D11Device, p: &LvFrame, ring: &mut Ring) -> Option<(usize, u32, u64)> {
    let src = unsafe { ID3D11Texture2D::from_raw_borrowed(&p.texture) }?;
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { src.GetDesc(&mut d) };
    if !ring.fit(dev, (d.Width, d.Height, d.Format)) {
        return None;
    }
    let i = ring.next;
    ring.next = (ring.next + 1) % RING;
    let (tex, mutex, handle) = &ring.slots[i];
    unsafe {
        if !acquire(mutex, 0) {
            return None;
        }
        let ctx = dev.GetImmediateContext().ok()?;
        ctx.CopySubresourceRegion(tex, 0, 0, 0, 0, src, p.texture_index.max(0) as u32, None);
        // Done on the GPU before it's handed over, so Looker's side takes it at once (its wait would stall its UI).
        let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut q = None;
        if dev.CreateQuery(&desc, Some(&mut q)).is_ok() {
            if let Some(q) = q {
                ctx.End(&q);
                ctx.Flush();
                let start = std::time::Instant::now();
                let mut done = 0i32;
                while ctx.GetData(&q, Some(&mut done as *mut i32 as *mut _), 4, 0).is_err() || done == 0 {
                    if start.elapsed().as_millis() > 200 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
            }
        }
        let _ = mutex.ReleaseSync(1);
    }
    Some((i, ring.generation, handle.0 as u64))
}

/// `looker.exe --decode-host`'s audio session: opens the stream, answers, then serves reads until Looker closes it.
pub fn serve_audio(r: &mut wire::R, input: &mut impl std::io::Read, event: u64) {
    use crate::imaging::audio::{Block, Reader};
    let send = |w: wire::W| {
        let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
    };
    let (Some(path), Some(stream)) = (r.path(), r.i32()) else { return };
    let mut w = wire::answer();
    let mut reader = match Reader::open_here(&path, (stream >= 0).then_some(stream)) {
        Ok(rd) => {
            w.u8(0);
            w.bytes(wire::pod_bytes(&rd.facts));
            send(w);
            rd
        }
        Err(e) => {
            w.u8(1);
            w.str(&e);
            send(w);
            while let Some(f) = wire::read_frame(input) {
                if f.first() == Some(&CLOSE) {
                    break;
                }
            }
            return;
        }
    };
    let interrupter = reader.interrupter();
    let watcher = Watcher::start(event, move || interrupter.interrupt());
    while let Some(frame) = wire::read_frame(input) {
        let mut c = wire::R(&frame);
        let mut w = wire::answer();
        match c.u8() {
            Some(READ) => match reader.read() {
                Ok(Block::Samples(pos, s)) => {
                    w.u8(0);
                    w.u8(0);
                    w.i64(pos);
                    let mut b = Vec::with_capacity(s.len() * 4);
                    for v in s {
                        b.extend_from_slice(&v.to_le_bytes());
                    }
                    w.bytes(&b);
                }
                Ok(Block::End) => {
                    w.u8(0);
                    w.u8(1);
                }
                Ok(Block::Interrupted) => {
                    w.u8(0);
                    w.u8(2);
                }
                Err(e) => {
                    w.u8(1);
                    w.str(&e);
                }
            },
            Some(READ_SEEK) => {
                let Some(f) = c.i64() else { break };
                match reader.seek(f) {
                    Ok(()) => w.u8(0),
                    Err(e) => {
                        w.u8(1);
                        w.str(&e);
                    }
                }
            }
            Some(COVER) => {
                w.u8(0);
                match reader.cover() {
                    Some(b) => {
                        w.u8(1);
                        w.bytes(&b);
                    }
                    None => w.u8(0),
                }
            }
            Some(TAGS) => {
                let t = reader.tags();
                w.u8(0);
                for s in [&t.title, &t.artist, &t.album, &t.album_artist, &t.date, &t.genre, &t.track, &t.disc, &t.composer, &t.comment, &t.bpm, &t.key] {
                    w.str(s);
                }
            }
            _ => break,
        }
        send(w);
    }
    drop(watcher);
    drop(reader);
}

