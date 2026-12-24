//! Subtitles in a decode host (2026-11-24): the last of FFmpeg's and libass's work that ran in Looker.
//!
//! A subtitle track (subs.rs's `Track`) reads through `imaging::video::Subs`; with decode hosts in use that is a
//! `RemoteSubs`, a session in a media host (decodehost.rs's `Session`, opened quietly: a crash ends the subtitles
//! and is logged, but the video they belong to isn't set aside, it keeps playing). The reader thread's `next` and
//! `seek` and the UI's `render` (libass's picture, ASS tracks) share the session one call at a time; the UI only
//! *tries* for it, and while the reader's call is in the host it keeps the last picture and asks again (`Busy`),
//! so a frame never waits on a read. Interrupts (a seek while `next` reads) are the session's event, turned into
//! `lv_subs_interrupt` by a thread in the host (mediahost.rs's `Watcher`).

use std::path::Path;
use std::sync::Mutex;

use crate::decodehost::{Session, wire};
use crate::imaging::video::{LocalSubs, SubDraw, SubEvent, SubImage, SubInfo, SubRead, SubRect};
use crate::mediahost::{CLOSE, RemoteInterrupt, Watcher};

pub const SESSION_SUBS: u8 = 20;

const NEXT: u8 = 1;
const SEEK: u8 = 2;
const RENDER: u8 = 3;

/// How it's opened: a video's stream or a binary sidecar (VobSub) by path, or a text file's UTF-8.
const BY_PATH: u8 = 0;
const BY_TEXT: u8 = 1;

pub struct RemoteSubs {
    s: Mutex<Session>,
}

const GARBLED: &str = "the decode host's answer was garbled";

impl RemoteSubs {
    /// `LocalSubs::open` in a host. None: no host can be had (open it here).
    pub fn open(path: &Path, stream: Option<i32>, zero_us: i64, fps: f64) -> Option<Result<(RemoteSubs, SubInfo), String>> {
        RemoteSubs::start(path, &|w| {
            w.u8(BY_PATH);
            w.i32(stream.unwrap_or(-1));
            w.i64(zero_us);
            w.f64(fps);
        })
    }

    /// `LocalSubs::open_text` in a host.
    pub fn open_text(utf8: &[u8], name: &Path, fps: f64) -> Option<Result<(RemoteSubs, SubInfo), String>> {
        RemoteSubs::start(name, &|w| {
            w.u8(BY_TEXT);
            w.bytes(utf8);
            w.f64(fps);
        })
    }

    fn start(path: &Path, fields: &dyn Fn(&mut wire::W)) -> Option<Result<(RemoteSubs, SubInfo), String>> {
        let (s, answer) = match Session::open_quiet(SESSION_SUBS, path, fields) {
            Ok(x) => x,
            Err(None) => return None,
            Err(Some(e)) => return Some(Err(e)),
        };
        let mut r = wire::R(&answer);
        Some(match r.status() {
            Some(Ok(())) => match r.bytes().and_then(|b| wire::pod::<SubInfo>(&b)) {
                Some(info) => Ok((RemoteSubs { s: Mutex::new(s) }, info)),
                None => Err(GARBLED.into()),
            },
            Some(Err(e)) => Err(e),
            None => Err(GARBLED.into()),
        })
    }

    pub fn interrupter(&self) -> Option<RemoteInterrupt> {
        self.s.lock().unwrap_or_else(|e| e.into_inner()).cancel().map(RemoteInterrupt)
    }

    pub fn seek(&self, us: i64) -> Result<(), String> {
        let mut w = wire::W::default();
        w.u8(SEEK);
        w.i64(us);
        let b = self.s.lock().unwrap_or_else(|e| e.into_inner()).call(&w.0)?;
        wire::R(&b).status().ok_or(GARBLED)?
    }

    pub fn next(&self) -> Result<SubRead, String> {
        let b = self.s.lock().unwrap_or_else(|e| e.into_inner()).call(&[NEXT])?;
        let mut r = wire::R(&b);
        r.status().ok_or(GARBLED)??;
        read_next(&mut r).ok_or_else(|| GARBLED.to_string())
    }

    pub fn render(&self, us: i64, w: u32, h: u32, video_w: u32, video_h: u32, scale: f64, afresh: bool) -> Result<SubDraw, String> {
        let Ok(mut s) = self.s.try_lock() else { return Ok(SubDraw::Busy) };
        let mut f = wire::W::default();
        f.u8(RENDER);
        f.i64(us);
        for v in [w, h, video_w, video_h] {
            f.u32(v);
        }
        f.f64(scale);
        f.u8(afresh as u8);
        let b = s.call(&f.0)?;
        drop(s);
        let mut r = wire::R(&b);
        r.status().ok_or(GARBLED)??;
        let read = (|| {
            Some(match r.u8()? {
                0 => SubDraw::Same,
                1 => SubDraw::Nothing,
                _ => SubDraw::Picture(SubImage { x: r.i32()?, y: r.i32()?, w: r.u32()?, h: r.u32()?, bgra: r.bytes()? }),
            })
        })();
        read.ok_or_else(|| GARBLED.to_string())
    }
}

fn read_next(r: &mut wire::R) -> Option<SubRead> {
    Some(match r.u8()? {
        0 => {
            let start_us = r.i64()?;
            let end = r.i64()?;
            let read_us = r.i64()?;
            let text = r.str()?;
            let canvas = (r.i32()?, r.i32()?);
            let read_order = r.i32()?;
            let n = r.u32()? as usize;
            let mut rects = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                rects.push(SubRect { x: r.i32()?, y: r.i32()?, w: r.u32()?, h: r.u32()?, bgra: std::sync::Arc::new(r.bytes()?) });
            }
            SubRead::Event(SubEvent { start_us, end_us: (end >= 0).then_some(end), read_us, text, rects, canvas, read_order })
        }
        1 => SubRead::End,
        3 => SubRead::None(Some(r.i64()?).filter(|&t| t != i64::MIN)),
        _ => SubRead::Interrupted,
    })
}

// --- The host's side --------------------------------------------------------------------------------------------

/// Test hook: a subtitle source whose file name contains `LOOKER_TEST_CRASH_SUBS`'s text crashes its session (an
/// access violation, as FFmpeg or libass would), so the "subtitles end, the video plays on" path can be checked.
fn test_hook(path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if std::env::var("LOOKER_TEST_CRASH_SUBS").ok().filter(|v| !v.is_empty()).is_some_and(|v| !name.is_empty() && name.contains(&v.to_lowercase())) {
        unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
    }
}

/// A subtitle session in a host: opens the stream, then answers `NEXT`, `SEEK` and `RENDER` until `CLOSE`.
pub fn serve(r: &mut wire::R, input: &mut impl std::io::Read, event: u64) {
    let send = |w: wire::W| {
        let _ = wire::write_frame(&mut std::io::stdout().lock(), &w.0);
    };
    let opened = (|| {
        let path = r.path()?;
        test_hook(&path);
        Some(match r.u8()? {
            BY_PATH => {
                let (stream, zero, fps) = (r.i32()?, r.i64()?, r.f64()?);
                LocalSubs::open(&path, (stream >= 0).then_some(stream), zero, fps)
            }
            _ => {
                let (bytes, fps) = (r.bytes()?, r.f64()?);
                LocalSubs::open_text(&bytes, &path, fps)
            }
        })
    })()
    .unwrap_or_else(|| Err(GARBLED.into()));
    let mut w = wire::answer();
    let subs = match opened {
        Ok((subs, info)) => {
            w.u8(0);
            w.bytes(wire::pod_bytes(&info));
            send(w);
            subs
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
    let interrupter = subs.interrupter();
    let watcher = Watcher::start(event, move || interrupter.interrupt());
    while let Some(frame) = wire::read_frame(input) {
        let mut c = wire::R(&frame);
        let mut w = wire::answer();
        match c.u8() {
            Some(NEXT) => match subs.next() {
                Ok(SubRead::Event(e)) => {
                    w.u8(0);
                    w.u8(0);
                    w.i64(e.start_us);
                    w.i64(e.end_us.unwrap_or(-1));
                    w.i64(e.read_us);
                    w.str(&e.text);
                    w.i32(e.canvas.0);
                    w.i32(e.canvas.1);
                    w.i32(e.read_order);
                    w.u32(e.rects.len() as u32);
                    for rc in &e.rects {
                        w.i32(rc.x);
                        w.i32(rc.y);
                        w.u32(rc.w);
                        w.u32(rc.h);
                        w.bytes(&rc.bgra);
                    }
                }
                Ok(SubRead::End) => {
                    w.u8(0);
                    w.u8(1);
                }
                Ok(SubRead::None(read)) => {
                    w.u8(0);
                    w.u8(3);
                    w.i64(read.unwrap_or(i64::MIN));
                }
                Ok(SubRead::Interrupted) => {
                    w.u8(0);
                    w.u8(2);
                }
                Err(e) => {
                    w.u8(1);
                    w.str(&e);
                }
            },
            Some(SEEK) => {
                let Some(us) = c.i64() else { break };
                match subs.seek(us) {
                    Ok(()) => w.u8(0),
                    Err(e) => {
                        w.u8(1);
                        w.str(&e);
                    }
                }
            }
            Some(RENDER) => {
                let (Some(us), Some(fw), Some(fh), Some(vw), Some(vh), Some(scale), Some(afresh)) = (c.i64(), c.u32(), c.u32(), c.u32(), c.u32(), c.f64(), c.u8()) else { break };
                match subs.render(us, fw, fh, vw, vh, scale, afresh != 0) {
                    Ok(SubDraw::Same | SubDraw::Busy) => {
                        w.u8(0);
                        w.u8(0);
                    }
                    Ok(SubDraw::Nothing) => {
                        w.u8(0);
                        w.u8(1);
                    }
                    Ok(SubDraw::Picture(img)) => {
                        w.u8(0);
                        w.u8(2);
                        w.i32(img.x);
                        w.i32(img.y);
                        w.u32(img.w);
                        w.u32(img.h);
                        w.bytes(&img.bgra);
                    }
                    Err(e) => {
                        w.u8(1);
                        w.str(&e);
                    }
                }
            }
            _ => break,
        }
        send(w);
    }
    drop(watcher);
    drop(subs);
}
