//! The clipboard: a path as text, and "Copy image" as both the file (pastes into Explorer) and a bitmap
//! (pastes into Paint, chat apps, documents), as the C# app's DataPackage did. The clipboard owns each
//! global block once it is set.

use std::path::Path;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BITMAPV5HEADER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::DROPFILES;
use windows::core::w;

use crate::fileops::Image;

/// `LCS_sRGB`: the bitmap's colours are sRGB (what every decode ends in).
const LCS_SRGB: u32 = 0x7352_4742;
const DROPEFFECT_COPY: u32 = 1;

/// A movable global block holding `bytes`.
fn global(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(mem);
        Some(mem)
    }
}

/// Opens the clipboard. One app at a time can have it (a clipboard history reads each copy as it's made), for a few
/// milliseconds as a rule: tried for a fifth of a second.
fn open(hwnd: HWND) -> bool {
    for i in 0..20 {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
    }
    false
}

/// Opens and empties the clipboard, runs `fill`, closes it.
fn with_clipboard(hwnd: HWND, fill: impl FnOnce() -> bool) -> bool {
    unsafe {
        if !open(hwnd) {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = fill();
        let _ = CloseClipboard();
        ok
    }
}

fn put(format: u32, bytes: &[u8]) -> bool {
    let Some(mem) = global(bytes) else { return false };
    unsafe {
        if SetClipboardData(format, Some(HANDLE(mem.0))).is_ok() {
            true
        } else {
            let _ = GlobalFree(Some(mem));
            false
        }
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

pub fn set_text(hwnd: HWND, text: &str) -> bool {
    with_clipboard(hwnd, || put(CF_UNICODETEXT.0 as u32, &utf16z(text)))
}

/// The clipboard's text, if it has any (paste into a text box).
pub fn get_text(hwnd: HWND) -> Option<String> {
    unsafe {
        if !open(hwnd) {
            return None;
        }
        let text = (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(mem) / 2;
            let len = (0..max).take_while(|&i| *p.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            let _ = GlobalUnlock(mem);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// The file (CF_HDROP, marked as a copy) and, when it decoded, its pixels (CF_DIBV5).
pub fn set_image(hwnd: HWND, path: &Path, image: Option<&Image>) -> bool {
    let drop = hdrop(path);
    let dib = image.map(dibv5);
    with_clipboard(hwnd, || {
        let mut ok = put(CF_HDROP.0 as u32, &drop);
        unsafe {
            let effect = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if effect != 0 {
                put(effect, &DROPEFFECT_COPY.to_le_bytes());
            }
        }
        if let Some(d) = &dib {
            ok &= put(CF_DIBV5.0 as u32, d);
        }
        ok
    })
}

/// DROPFILES followed by the wide path and a double NUL.
fn hdrop(path: &Path) -> Vec<u8> {
    hdrop_all(std::slice::from_ref(&path.to_path_buf()))
}

fn hdrop_all(paths: &[std::path::PathBuf]) -> Vec<u8> {
    let header = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    let mut out = unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, size_of::<DROPFILES>()) }.to_vec();
    for p in paths {
        out.extend(utf16z(&p.to_string_lossy()));
    }
    out.extend([0, 0]);
    out
}

const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

/// Files on the clipboard as Explorer puts them (the explorer's Ctrl+C / Ctrl+X): a file list plus
/// "Preferred DropEffect", copy-or-link for a copy, move for a cut, so they paste in Explorer too. Returns the
/// clipboard's sequence number after, to tell later whether it still holds them.
pub fn set_files(hwnd: HWND, paths: &[std::path::PathBuf], cut: bool) -> Option<u32> {
    let drop = hdrop_all(paths);
    let ok = with_clipboard(hwnd, || {
        let ok = put(CF_HDROP.0 as u32, &drop);
        unsafe {
            let effect = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if effect != 0 {
                let e = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
                put(effect, &e.to_le_bytes());
            }
        }
        ok
    });
    ok.then(|| unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() })
}

/// Items that aren't files (a phone's) onto the clipboard as shell items, which Explorer pastes and Looker's paste
/// reads back (`get_files`, Shell IDList Array). The data object stays the clipboard's (not flushed: that would
/// pull every file off the phone now). The clipboard's sequence number, as `set_files`.
pub fn set_shell_items(paths: &[std::path::PathBuf]) -> Option<u32> {
    ole_init();
    let data = shell_data(paths)?;
    // (As `open`: another app may have it for a moment.)
    for i in 0..20 {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if unsafe { windows::Win32::System::Ole::OleSetClipboard(&data) }.is_ok() {
            return Some(sequence());
        }
    }
    None
}

/// The clipboard's sequence number: it goes up each time something is put on it.
pub fn sequence() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Whether the ID list at `at` (items, each with its size in front, up to one of size 0) ends within `b`.
fn whole_idlist(b: &[u8], mut at: usize) -> bool {
    loop {
        match b.get(at..).and_then(|r| r.get(..2)) {
            Some(&[0, 0]) => return true,
            Some(&[l, h]) if u16::from_le_bytes([l, h]) >= 2 => at += u16::from_le_bytes([l, h]) as usize,
            _ => return false,
        }
    }
}

/// The items in a Shell IDList Array (`CIDA`: a folder's ID list, then each item's relative to it), each as the
/// shell's name for it: a file's path, or a phone's item's parsing name.
unsafe fn idlist_paths(mem: HGLOBAL) -> Vec<std::path::PathBuf> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILCombine, ILFree, SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING};
    let mut out = Vec::new();
    unsafe {
        let p = GlobalLock(mem) as *const u8;
        if p.is_null() {
            return out;
        }
        // Another app wrote it: nothing it says is read past the end of what it gave.
        let b = std::slice::from_raw_parts(p, GlobalSize(mem));
        let word = |at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) as usize);
        let list = |i: usize| word(4 + 4 * i).filter(|&at| whole_idlist(b, at)).map(|at| p.add(at) as *const ITEMIDLIST);
        let n = word(0).unwrap_or(0).min(100_000);
        let Some(folder) = list(0) else {
            let _ = GlobalUnlock(mem);
            return out;
        };
        for i in 1..=n {
            let Some(item) = list(i) else { continue };
            let full = ILCombine(Some(folder), Some(item));
            if full.is_null() {
                continue;
            }
            if let Ok(name) = SHGetNameFromIDList(full, SIGDN_DESKTOPABSOLUTEPARSING) {
                if let Ok(s) = name.to_string() {
                    out.push(std::path::PathBuf::from(s));
                }
                windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as *const _));
            }
            ILFree(Some(full));
        }
        let _ = GlobalUnlock(mem);
    }
    out
}

/// Files being dragged that are still on their way (an archive's rows, extracted on a thread).
#[derive(Default)]
pub struct Coming {
    /// 0: not yet. 1: they're all there. 2: they won't be.
    state: std::sync::atomic::AtomicU8,
    stop: std::sync::atomic::AtomicBool,
}

impl Coming {
    pub fn finish(&self, ok: bool) {
        self.state.store(if ok { 1 } else { 2 }, std::sync::atomic::Ordering::Release);
    }

    /// Whether they're there, or None while they aren't yet.
    pub fn here(&self) -> Option<bool> {
        match self.state.load(std::sync::atomic::Ordering::Acquire) {
            0 => None,
            s => Some(s == 1),
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The drag of files still on their way: let go, it waits for them before the drop. Messages are handled meanwhile, as
/// in the rest of the drag; Escape gives up.
#[windows::core::implement(windows::Win32::System::Ole::IDropSource)]
struct Waits {
    coming: std::sync::Arc<Coming>,
    /// Called once when the wait starts.
    waiting: Box<dyn Fn()>,
}

impl windows::Win32::System::Ole::IDropSource_Impl for Waits_Impl {
    fn QueryContinueDrag(&self, escape: windows::core::BOOL, keys: windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS) -> windows::core::HRESULT {
        use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, S_OK};
        use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON};
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
        use windows::Win32::UI::WindowsAndMessaging::*;
        if escape.as_bool() {
            self.coming.stop();
            return DRAGDROP_S_CANCEL;
        }
        if keys.0 & (MK_LBUTTON.0 | MK_RBUTTON.0) != 0 {
            return S_OK;
        }
        if self.coming.here().is_none() {
            (self.waiting)();
        }
        loop {
            match self.coming.here() {
                Some(true) => return DRAGDROP_S_DROP,
                Some(false) => return DRAGDROP_S_CANCEL,
                None => {}
            }
            unsafe {
                if GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 {
                    self.coming.stop();
                    return DRAGDROP_S_CANCEL;
                }
                MsgWaitForMultipleObjectsEx(None, 30, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    if m.message == WM_QUIT {
                        PostQuitMessage(m.wParam.0 as i32);
                        self.coming.stop();
                        return DRAGDROP_S_CANCEL;
                    }
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
    }

    fn GiveFeedback(&self, _: windows::Win32::System::Ole::DROPEFFECT) -> windows::core::HRESULT {
        windows::Win32::Foundation::DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Files dragged out of the window into another app (Explorer, the desktop, an editor, a browser): Windows' own
/// drag, with Explorer's drag image, from a shell data object. Copy or link only, never move (as VEIL Transient's).
/// Blocks in the system's drag loop until the drop or a cancel; it pumps messages, so the window keeps painting.
/// The UI thread is a single-threaded apartment already; OLE is set up on first use.
/// `coming`: the files at `paths` are only stand-ins until it says they're there, and what to do when the drop has to
/// wait for them.
pub fn drag_files(hwnd: HWND, paths: &[std::path::PathBuf], coming: Option<(std::sync::Arc<Coming>, Box<dyn Fn()>)>) {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, IDropSource};
    use windows::Win32::UI::Shell::SHDoDragDrop;
    ole_init();
    if let Some(data) = shell_data(paths) {
        // (Without a source of its own, Windows' says "Copy to Desktop" beside the pointer.)
        let source: Option<IDropSource> = coming.map(|(coming, waiting)| Waits { coming, waiting }.into());
        DRAGGING_OUT.store(true, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            let _ = SHDoDragDrop(Some(hwnd), &data, source.as_ref(), DROPEFFECT_COPY | DROPEFFECT_LINK);
        }
        DRAGGING_OUT.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A shell data object for files, as Explorer makes for a drag (ID lists, CF_HDROP and the rest on demand).
pub fn shell_data(paths: &[std::path::PathBuf]) -> Option<windows::Win32::System::Com::IDataObject> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHCreateDataObject};
    unsafe {
        let pidls: Vec<*mut ITEMIDLIST> = paths.iter().map(|p| ILCreateFromPathW(&windows::core::HSTRING::from(p.as_os_str()))).filter(|p| !p.is_null()).collect();
        if pidls.is_empty() {
            return None;
        }
        let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const _).collect();
        // Absolute ID lists, under the desktop's (the empty one: a lone zero terminator).
        let desktop = [0u16; 1];
        let data = SHCreateDataObject(Some(desktop.as_ptr() as *const ITEMIDLIST), Some(&consts), None);
        for p in pidls {
            ILFree(Some(p));
        }
        data.ok()
    }
}

/// Looker's own drag out is under way: coming back into the window (`app/dropin.rs`) it may move.
pub static DRAGGING_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// OLE on the UI thread (drag and drop), once. The thread is a single-threaded apartment already.
pub fn ole_init() {
    static OLE: std::sync::Once = std::sync::Once::new();
    OLE.call_once(|| unsafe {
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    });
}

/// The clipboard's file list, from Looker, Explorer or any app (None: it has none), and whether it was cut (a paste
/// moves). An error when another app has the clipboard and doesn't let go of it.
#[allow(clippy::type_complexity)]
pub fn get_files(hwnd: HWND) -> Result<Option<(Vec<std::path::PathBuf>, bool)>, ()> {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    unsafe {
        if !open(hwnd) {
            return Err(());
        }
        let r = (|| {
            let mut paths = Vec::new();
            match GetClipboardData(CF_HDROP.0 as u32) {
                Ok(h) => {
                    let drop = HDROP(h.0);
                    let n = DragQueryFileW(drop, u32::MAX, None);
                    for i in 0..n {
                        let len = DragQueryFileW(drop, i, None) as usize;
                        let mut buf = vec![0u16; len + 1];
                        DragQueryFileW(drop, i, Some(&mut buf));
                        buf.truncate(len);
                        paths.push(std::path::PathBuf::from(String::from_utf16_lossy(&buf)));
                    }
                }
                // No files: shell items (a phone's), which the copy engine takes by the shell's names.
                Err(_) => {
                    let cf = RegisterClipboardFormatW(w!("Shell IDList Array"));
                    let h = GetClipboardData(cf).ok()?;
                    paths = idlist_paths(HGLOBAL(h.0));
                }
            }
            let effect = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            let cut = effect != 0
                && GetClipboardData(effect).ok().is_some_and(|e| {
                    let mem = HGLOBAL(e.0);
                    let p = GlobalLock(mem) as *const u32;
                    let v = if p.is_null() { 0 } else { *p };
                    let _ = GlobalUnlock(mem);
                    v & DROPEFFECT_MOVE != 0 && v & DROPEFFECT_COPY == 0
                });
            (!paths.is_empty()).then_some((paths, cut))
        })();
        let _ = CloseClipboard();
        Ok(r)
    }
}

/// The clipboard has been written since `seq` (cut rows stop showing faded).
pub fn changed_since(seq: u32) -> bool {
    sequence() != seq
}

/// Empties the clipboard (after pasting cut files, as Explorer does).
pub fn clear(hwnd: HWND) {
    with_clipboard(hwnd, || true);
}

/// A bottom-up 32-bit DIB with straight alpha and explicit channel masks.
pub fn dibv5(img: &Image) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: w as i32,
        bV5Height: h as i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: (w * h * 4) as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_SRGB,
        bV5Intent: 4, // LCS_GM_IMAGES
        ..Default::default()
    };
    let mut out = Vec::with_capacity(size_of::<BITMAPV5HEADER>() + w * h * 4);
    out.extend_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, size_of::<BITMAPV5HEADER>()) });
    for y in (0..h).rev() {
        for p in img.pixels[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
            let a = p[3] as u32;
            let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
            out.extend([un(p[0]), un(p[1]), un(p[2]), p[3]]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_is_bottom_up_with_straight_alpha() {
        // 1 x 2: top pixel half-transparent premultiplied red, bottom opaque blue.
        let img = Image { width: 1, height: 2, pixels: vec![0, 0, 128, 128, 255, 0, 0, 255] };
        let d = dibv5(&img);
        let px = &d[size_of::<BITMAPV5HEADER>()..];
        assert_eq!(&px[0..4], &[255, 0, 0, 255]); // bottom row first
        assert_eq!(&px[4..8], &[0, 0, 255, 128]);
    }

    /// Let go before the files are there, the drop waits for them; Escape or files that never come cancel it.
    #[test]
    fn a_drop_waits_for_its_files() {
        use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, S_OK};
        use windows::Win32::System::Ole::IDropSource;
        use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
        let said = std::rc::Rc::new(std::cell::Cell::new(0));
        let source = |c: &std::sync::Arc<Coming>| -> IDropSource {
            let s = said.clone();
            Waits { coming: c.clone(), waiting: Box::new(move || s.set(s.get() + 1)) }.into()
        };
        for ok in [true, false] {
            let c = std::sync::Arc::new(Coming::default());
            let s = source(&c);
            unsafe {
                assert_eq!(s.QueryContinueDrag(false, MK_LBUTTON), S_OK);
                let (t, late) = (std::time::Instant::now(), c.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    late.finish(ok);
                });
                assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), if ok { DRAGDROP_S_DROP } else { DRAGDROP_S_CANCEL });
                assert!(t.elapsed().as_millis() >= 100);
                assert_eq!(s.QueryContinueDrag(true, MK_LBUTTON), DRAGDROP_S_CANCEL);
                assert!(c.stopped());
            }
        }
        assert_eq!(said.get(), 2);
    }

    /// A drag out of an archive that begins on empty stand-ins, dropped on a File Explorer folder (its real drop target)
    /// once the files are in their places: what lands is the whole files.
    #[test]
    #[ignore]
    fn explorer_takes_files_that_came_during_the_drag() {
        use windows::Win32::Foundation::POINTL;
        use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget};
        use windows::Win32::System::SystemServices::MK_LBUTTON;
        use windows::Win32::UI::Shell::{BHID_SFUIObject, IShellItem, SHCreateItemFromParsingName};
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        ole_init();
        let root = std::env::temp_dir().join(format!("looker-dragout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, part, to) = (root.join("from"), root.join("part"), root.join("to"));
        for d in [&from, &part.join("album"), &to] {
            std::fs::create_dir_all(d).unwrap();
        }
        let big = vec![7u8; 3_000_000];
        std::fs::write(part.join("big.bin"), &big).unwrap();
        std::fs::write(part.join("album").join("in.txt"), b"inside").unwrap();
        let tops = [from.join("big.bin"), from.join("album")];
        std::fs::File::create(&tops[0]).unwrap();
        std::fs::create_dir(&tops[1]).unwrap();
        unsafe {
            let data = shell_data(&tops).unwrap();
            let folder: IShellItem = SHCreateItemFromParsingName(&windows::core::HSTRING::from(to.as_os_str()), None).unwrap();
            let target: IDropTarget = folder.BindToHandler(None, &BHID_SFUIObject).unwrap();
            use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK};
            let all = DROPEFFECT_COPY | DROPEFFECT_LINK;
            let mut effect: DROPEFFECT = all;
            target.DragEnter(&data, MK_LBUTTON, POINTL::default(), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            // Meanwhile they come.
            std::fs::remove_dir(&tops[1]).unwrap();
            std::fs::rename(part.join("big.bin"), &tops[0]).unwrap();
            std::fs::rename(part.join("album"), &tops[1]).unwrap();
            effect = all;
            target.Drop(&data, MK_LBUTTON, POINTL::default(), &mut effect).unwrap();
            let t = std::time::Instant::now();
            let there = || std::fs::read(to.join("big.bin")).is_ok_and(|b| b == big) && std::fs::read(to.join("album").join("in.txt")).is_ok_and(|b| b == b"inside");
            while !there() && t.elapsed().as_secs() < 10 {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(there(), "{:?}", std::fs::read_dir(&to).unwrap().flatten().map(|e| (e.file_name(), e.metadata().map(|m| m.len()).ok())).collect::<Vec<_>>());
        }
        assert!(tops[0].exists(), "a copy, not a move");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hdrop_ends_in_a_double_nul() {
        let d = hdrop(Path::new("C:\\a.jpg"));
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), size_of::<DROPFILES>() as u32);
        assert!(d.ends_with(&[0, 0, 0, 0]));
    }

    /// Another app's clipboard data that says more than it holds isn't read past its end.
    #[test]
    fn bad_id_lists_are_left_out() {
        use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc};
        let mem = |b: &[u8]| unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, b.len()).unwrap();
            std::ptr::copy_nonoverlapping(b.as_ptr(), GlobalLock(h) as *mut u8, b.len());
            let _ = GlobalUnlock(h);
            h
        };
        let words = |w: &[u32]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        unsafe {
            assert!(idlist_paths(mem(&words(&[1, 0x4000_0000, 0x5000_0000]))).is_empty());
            assert!(idlist_paths(mem(&words(&[50_000, 8, 8]))).is_empty());
            // An item that runs past the end.
            assert!(idlist_paths(mem(&words(&[1, 12, 14, 0xFFF0_0000]))).is_empty());
        }
    }
}
