//! Windows' own icons for folders, drives and This PC (the solid, coloured ones File Explorer shows), as
//! VEIL Transient's Browser tab draws them: fetched on one background STA thread
//! from the shell's system image lists and kept as premultiplied BGRA pixels; the explorer card draws them
//! through `Gfx::draw_icon`, which makes each a GPU bitmap once.
//!
//! An ordinary folder is looked up by attributes only (`SHGFI_USEFILEATTRIBUTES`), which never touches the
//! disk, so cloud placeholders stay online-only. Drives, special folders (Desktop, Downloads, …), bookmarks,
//! history and folders marked customised (read-only, as Windows marks a folder with a `desktop.ini`) are
//! looked up by their real path, for their own icons. Each lookup asks for the system image list index, and
//! an index is extracted once per list: a thousand folders are one icon.

use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    SHCNE_ASSOCCHANGED, SHCNE_UPDATEIMAGE, SHCNRF_ShellLevel, SHChangeNotifyDeregister, SHChangeNotifyEntry, SHChangeNotifyRegister,
    FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_FLAGS, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    SHGetImageList, SHGetKnownFolderIDList, SHParseDisplayName, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL, SHQUERYRBINFO, SHQueryRecycleBinW,
    Shell_GetCachedImageIndexW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, PostMessageW, WM_APP};
use windows::core::{HSTRING, PCWSTR};

/// Posted to the window when icons arrive: draw again.
pub const WM_SHELL_ICONS: u32 = WM_APP + 24;
/// From Windows: a type's default app or an icon changed (`changed`).
pub const WM_SHELL_CHANGED: u32 = WM_APP + 65;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    /// Any ordinary folder (one shared icon, never read from disk).
    Folder,
    /// This very folder or drive, by path (special folders and drives have their own icons).
    Path(PathBuf),
    /// This PC.
    Computer,
    /// A shell namespace item by parsing name (`::{CLSID}`): a cloud folder's entry, for the app's own logo
    /// as Explorer's sidebar shows it.
    Shell(String),
    /// A file type's icon, by extension (lower case, no dot), by attributes only: never reads the file, so cloud
    /// files stay online-only, and one lookup serves every file of the type.
    Extension(String),
    /// An icon in a file, by index, as the registry names one (`C:\...\app.exe`, 0): an app in Open with.
    Location(String, i32),
    /// A picture file (a packaged app's PNG logo), read through WIC and scaled to fit.
    Picture(PathBuf),
    /// A type set to open in Looker (Settings > Default apps), by extension: Looker's own icon for it.
    LookerType(String),
    /// A type set to open in an app (Settings > Default apps): the app's icon for it, as Windows shows once the app is
    /// the type's default, else the app's own.
    AppType(Arc<AppType>),
    /// An icon handed over ready-made (a shell menu item's bitmap, `give`), by a hash of its pixels.
    Given(u64),
}

#[derive(PartialEq, Eq, Hash, Debug)]
pub struct AppType {
    /// Lower case, no dot.
    pub ext: String,
    /// The app's exe, or a packaged app's id.
    pub exe: String,
    pub icon: Option<Kind>,
}

pub struct Icon {
    pub w: u32,
    pub h: u32,
    /// Premultiplied BGRA, top-down rows.
    pub bgra: Vec<u8>,
}

/// What's asked for: the icon, and how many device pixels across it will be drawn.
type Key = (Kind, u32);

#[derive(Default)]
struct State {
    /// None: looked up and Windows had nothing (the caller draws its glyph). With the tick it was last asked for:
    /// past `DONE_KEPT` bytes the longest unasked go (it kept every icon ever shown).
    done: HashMap<Key, (Option<Arc<Icon>>, u64)>,
    done_bytes: usize,
    /// Waiting, with the tick each was last asked for: the newest asked goes first (what's on screen now), and one
    /// not asked for in `QUEUE_STALE` while others were (scrolled away) is dropped; drawn again, it's asked again.
    queue: HashMap<Key, (u64, Instant)>,
    tick: u64,
    /// The one the worker is fetching (asked again meanwhile, it isn't queued twice).
    fetching: Option<Key>,
    /// Ready, but changed since (the Recycle Bin filled or emptied): fetched again when next asked for, the old one
    /// drawn until it arrives.
    stale: HashSet<Key>,
    /// Those Windows had nothing for, or whose computer didn't answer: when, and how many times in a row. Asked again
    /// after a while.
    failed: HashMap<Key, (Instant, u32)>,
    started: bool,
}

/// Icon pixels kept for drawing (each window's GPU copy has its own budget, `gfx::ICONS_KEPT`).
const DONE_KEPT: usize = 96 << 20;
const QUEUE_STALE: Duration = Duration::from_secs(2);
/// One that failed is asked for again after this, twice as long each time (a handler that crashes would crash again).
const FAILED_WAIT: Duration = Duration::from_secs(30);

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    /// Every Looker window (app/multi.rs): any of them may be drawing the icon. With its registration for the shell's
    /// changes (`WM_SHELL_CHANGED`).
    hwnds: Mutex<Vec<(isize, u32)>>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// Icons handed over ready-made, by a hash of their pixels: the same few menu icons come back on every right-click,
/// so one copy of each is kept (and the drawing's bitmap cache, keyed by the `Arc`, gets no duplicates).
static GIVEN: Mutex<Option<HashMap<u64, Arc<Icon>>>> = Mutex::new(None);

/// Keeps a ready-made icon and names it, for a `MenuItem`'s `icon` (drawn at whatever size the menu asks).
pub fn give(icon: Icon) -> Kind {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (icon.w, icon.h, &icon.bgra).hash(&mut h);
    let key = h.finish();
    GIVEN.lock().unwrap().get_or_insert_with(HashMap::new).entry(key).or_insert_with(|| Arc::new(icon));
    Kind::Given(key)
}

/// A window to wake when icons arrive (each Looker window, as it opens).
pub fn init(hwnd: HWND) {
    let sh = SHARED.get_or_init(|| Shared { state: Mutex::new(State::default()), cv: Condvar::new(), hwnds: Mutex::new(Vec::new()) });
    let desktop = ITEMIDLIST::default();
    let all = SHChangeNotifyEntry { pidl: &desktop as *const _ as *mut _, fRecursive: true.into() };
    let id = unsafe { SHChangeNotifyRegister(hwnd, SHCNRF_ShellLevel, (SHCNE_ASSOCCHANGED.0 | SHCNE_UPDATEIMAGE.0) as i32, WM_SHELL_CHANGED, 1, &all) };
    sh.hwnds.lock().unwrap().push((hwnd.0 as isize, id));
}

/// Icons may have changed (an app became a type's default, a folder was given an icon, or the list was refreshed): each is
/// fetched again when next drawn, the old one showing until then.
pub fn changed() {
    let Some(sh) = SHARED.get() else { return };
    crate::decodehost::icons_changed();
    {
        let mut st = sh.state.lock().unwrap();
        let mut keys: Vec<Key> = st.done.keys().cloned().collect();
        keys.extend(st.fetching.clone());
        st.stale.extend(keys);
        st.failed.clear();
    }
    wake(sh);
}

/// Windows says so, often several times over (each file recycled is one): looked into once, a moment later.
pub fn changed_soon() {
    static COMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if COMING.swap(true, Ordering::Relaxed) {
        return;
    }
    let look = || {
        std::thread::sleep(Duration::from_secs(1));
        COMING.store(false, Ordering::Relaxed);
        changed();
    };
    if std::thread::Builder::new().name("icons-changed".into()).spawn(look).is_err() {
        COMING.store(false, Ordering::Relaxed);
    }
}

/// A window closed: not woken any more.
pub fn forget(hwnd: HWND) {
    if let Some(sh) = SHARED.get() {
        sh.hwnds.lock().unwrap().retain(|&(h, id)| {
            let gone = h == hwnd.0 as isize;
            if gone && id != 0 {
                let _ = unsafe { SHChangeNotifyDeregister(id) };
            }
            !gone
        });
    }
}

pub enum Lookup {
    Ready(Arc<Icon>),
    /// Being fetched (the window wakes when it arrives): draw nothing yet.
    Pending,
    /// Windows has none: draw a stand-in.
    Missing,
}

/// The icon `px` device pixels across if it's ready; otherwise asks for it. Never waits: drawing calls this
/// every frame.
pub fn get(kind: &Kind, px: u32) -> Lookup {
    if let Kind::Given(key) = kind {
        return match GIVEN.lock().unwrap().as_ref().and_then(|m| m.get(key)) {
            Some(i) => Lookup::Ready(i.clone()),
            None => Lookup::Missing,
        };
    }
    let Some(sh) = SHARED.get() else { return Lookup::Missing };
    let Ok(mut st) = sh.state.try_lock() else { return Lookup::Pending };
    let key = (kind.clone(), px);
    st.tick += 1;
    let tick = st.tick;
    if let Some((found, used)) = st.done.get_mut(&key) {
        *used = tick;
        let found = match found {
            Some(i) => Lookup::Ready(i.clone()),
            None => Lookup::Missing,
        };
        let again = st.failed.get(&key).is_some_and(|(at, n)| at.elapsed() > FAILED_WAIT * (1 << (*n).min(5)));
        // (One being fetched already may have been read before the change: again once it's in.)
        if (again || st.stale.contains(&key)) && st.fetching.as_ref() != Some(&key) {
            st.stale.remove(&key);
            st.enqueue(sh, key);
        }
        return found;
    }
    if st.fetching.as_ref() == Some(&key) {
        return Lookup::Pending;
    }
    st.enqueue(sh, key);
    Lookup::Pending
}

impl State {
    fn enqueue(&mut self, sh: &Shared, key: Key) {
        if self.queue.insert(key, (self.tick, Instant::now())).is_none() {
            if !self.started {
                self.started = true;
                if std::thread::Builder::new().name("shell-icons".into()).spawn(worker).is_err() {
                    self.started = false;
                }
            }
            sh.cv.notify_one();
        }
    }
}

/// Every window draws again: icons arrived, or are to be asked for again.
fn wake(sh: &Shared) {
    for (h, _) in sh.hwnds.lock().unwrap().clone() {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_SHELL_ICONS, WPARAM(0), LPARAM(0));
        }
    }
}

// --- The Recycle Bin's icon, empty or full --------------------------------------------------------------

const BIN_UNKNOWN: u8 = 0;
const BIN_EMPTY: u8 = 1;
const BIN_FULL: u8 = 2;
/// Whether the bin had anything in it when last counted.
static BIN: AtomicU8 = AtomicU8::new(BIN_UNKNOWN);
/// Held while counting, so the last count to finish is the newest.
static BIN_COUNT: Mutex<()> = Mutex::new(());

pub fn bin_kind() -> Kind {
    Kind::Shell(crate::shellplace::RECYCLE_BIN_PARSING.into())
}

/// Something may have been recycled, restored or emptied: counts the bin off this thread, and has its icon fetched
/// again if it went from empty to full or back.
pub fn bin_changed() {
    // Not drawn yet: its first fetch counts for itself.
    if BIN.load(Ordering::Relaxed) == BIN_UNKNOWN {
        return;
    }
    let _ = std::thread::Builder::new().name("bin-count".into()).spawn(|| {
        let _one = BIN_COUNT.lock().unwrap();
        let Some(now) = count_bin() else { return };
        if BIN.swap(now, Ordering::Relaxed) == now {
            return;
        }
        let Some(sh) = SHARED.get() else { return };
        {
            let mut st = sh.state.lock().unwrap();
            let bin = bin_kind();
            let mut stale: Vec<Key> = st.done.keys().filter(|k| k.0 == bin).cloned().collect();
            stale.extend(st.fetching.clone().filter(|k| k.0 == bin));
            st.stale.extend(stale);
        }
        wake(sh);
    });
}

fn count_bin() -> Option<u8> {
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some(if info.i64NumItems > 0 { BIN_FULL } else { BIN_EMPTY })
}

/// The bin's icon as it is now. The shell's own answer follows a registry value that Windows can leave at "full" after
/// the bin was emptied, so this goes by the count, and takes the drawing set for that (a theme can change them).
fn bin_icon() -> Option<Kind> {
    if BIN.load(Ordering::Relaxed) == BIN_UNKNOWN {
        let _one = BIN_COUNT.lock().unwrap();
        BIN.store(count_bin()?, Ordering::Relaxed);
    }
    let value = if BIN.load(Ordering::Relaxed) == BIN_FULL { "full" } else { "empty" };
    let clsid = crate::shellplace::RECYCLE_BIN_PARSING.trim_start_matches(':');
    let place = reg_text(HKEY_CURRENT_USER, &format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{clsid}\DefaultIcon"), value)
        .or_else(|| reg_text(HKEY_CLASSES_ROOT, &format!(r"CLSID\{clsid}\DefaultIcon"), value))?;
    let (file, index) = place.rsplit_once(',')?;
    Some(Kind::Location(file.trim().trim_matches('"').into(), index.trim().parse().ok()?))
}

/// A registry text, its %variables% filled in.
fn reg_text(root: HKEY, key: &str, value: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    unsafe { RegGetValueW(root, &HSTRING::from(key), &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)) }.ok().ok()?;
    let text = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0)?]);
    (!text.is_empty()).then_some(text)
}

thread_local! {
    /// The icons drawn so far (the windows share one thread): when each still fading in was first drawn, or None.
    static DRAWN: std::cell::RefCell<HashMap<Kind, Option<Instant>>> = std::cell::RefCell::new(HashMap::new());
    static FADING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How opaque to draw an icon that's ready: it fades in the first time it's drawn, as it arrives, instead of popping in.
/// At another size, in another window or scrolled back to, it's there at once. A menu's ready-made
/// ones never wait, so they don't fade.
pub fn fade(kind: &Kind) -> f32 {
    if matches!(kind, Kind::Given(_)) || !crate::motion::enabled() {
        return 1.0;
    }
    DRAWN.with_borrow_mut(|drawn| {
        let Some(at) = drawn.get_mut(kind) else {
            drawn.insert(kind.clone(), Some(Instant::now()));
            FADING.set(true);
            return 0.0;
        };
        let Some(since) = *at else { return 1.0 };
        let t = since.elapsed().as_secs_f32() / crate::motion::POPUP;
        if t >= 1.0 {
            *at = None;
            return 1.0;
        }
        FADING.set(true);
        crate::motion::smooth(t)
    })
}

/// Whether an icon drawn since this was last asked is still fading in (draw again).
pub fn fading() -> bool {
    FADING.replace(false)
}

/// The system image lists (small, large, extra-large, jumbo: 16, 32, 48 and 256 px at 100 %, scaled with the system DPI)
/// and the size each holds.
struct Lists(Vec<(IImageList, u32)>);

impl Lists {
    /// (Windows says there are none while another thread is making them, and an empty answer would be kept for good.)
    fn open() -> Lists {
        for _ in 0..20 {
            let l = Lists::ask();
            if !l.0.is_empty() {
                return l;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Lists::ask()
    }

    fn ask() -> Lists {
        let mut out = Vec::new();
        // Jumbo (256) too, for the explorer's large icon views.
        for id in [SHIL_SMALL, SHIL_LARGE, SHIL_EXTRALARGE, SHIL_JUMBO] {
            unsafe {
                if let Ok(l) = SHGetImageList::<IImageList>(id as i32) {
                    let (mut cx, mut cy) = (0, 0);
                    if l.GetIconSize(&mut cx, &mut cy).is_ok() && cx > 0 {
                        out.push((l, cx as u32));
                    }
                }
            }
        }
        Lists(out)
    }

    /// The smallest list at least `px` across (so it's drawn 1:1 or scaled down, never up), else the largest.
    fn pick(&self, px: u32) -> Option<usize> {
        self.0.iter().position(|(_, s)| *s >= px).or_else(|| self.0.len().checked_sub(1))
    }
}

fn worker() {
    let sh = SHARED.get().unwrap();
    unsafe {
        // The shell's icon lookups want a single-threaded apartment.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    // The same pixels (a thousand folders' one icon) are one `Arc`, so the drawing's bitmap cache holds one copy.
    // Weak: an icon dropped from `done` and from every window's cache goes.
    let mut same: HashMap<u64, Weak<Icon>> = HashMap::new();
    loop {
        let key = {
            let mut st = sh.state.lock().unwrap();
            loop {
                // Dropped: not asked for in a while, though others were since (no longer drawn anywhere).
                if let Some(newest) = st.queue.values().map(|v| v.1).max() {
                    st.queue.retain(|_, v| newest.duration_since(v.1) < QUEUE_STALE);
                }
                let next = st.queue.iter().max_by_key(|(_, v)| v.0).map(|(k, _)| k.clone());
                if let Some(k) = next {
                    st.queue.remove(&k);
                    st.fetching = Some(k.clone());
                    break k;
                }
                st = sh.cv.wait(st).unwrap();
            }
        };
        let (icon, silent) = fetch_near(&key.0, key.1);
        let icon = icon.map(|i| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (i.w, i.h, &i.bgra).hash(&mut h);
            let h = h.finish();
            if let Some(a) = same.get(&h).and_then(Weak::upgrade) {
                return a;
            }
            if same.len() >= 4096 {
                same.retain(|_, w| w.strong_count() > 0);
            }
            let a = Arc::new(i);
            same.insert(h, Arc::downgrade(&a));
            a
        });
        {
            let mut st = sh.state.lock().unwrap();
            st.fetching = None;
            if icon.is_none() || silent {
                let n = st.failed.get(&key).map_or(0, |f| f.1 + 1);
                st.failed.insert(key.clone(), (Instant::now(), n));
            } else {
                st.failed.remove(&key);
            }
            st.tick += 1;
            let tick = st.tick;
            st.done_bytes += icon.as_ref().map_or(0, |i| i.bgra.len());
            if let Some((Some(old), _)) = st.done.insert(key, (icon, tick)) {
                st.done_bytes -= old.bgra.len();
            }
            if st.done_bytes > DONE_KEPT {
                // The longest unasked go, down to three quarters.
                let mut ages: Vec<(u64, Key, usize)> = st.done.iter().map(|(k, v)| (v.1, k.clone(), v.0.as_ref().map_or(0, |i| i.bgra.len()))).collect();
                ages.sort_unstable_by_key(|a| a.0);
                let mut left = st.done_bytes;
                for (_, k, n) in ages {
                    if left <= DONE_KEPT * 3 / 4 {
                        break;
                    }
                    st.done.remove(&k);
                    left -= n;
                }
                st.done_bytes = left;
            }
        }
        wake(sh);
    }
}

/// `fetch`, but for a folder on a computer that doesn't answer: Windows waits up to 20 seconds for each, and every other
/// icon waited behind it. It gets the ordinary icon, and true.
fn fetch_near(kind: &Kind, px: u32) -> (Option<Icon>, bool) {
    let Kind::Path(p) = kind else { return (fetch(kind, px), false) };
    // (Windows itself says at once that a computer is out of reach for a while after finding out, and the icon would still
    // take its 20 seconds.)
    let gone = |e: std::io::Error| matches!(e.raw_os_error(), Some(51 | 53 | 54 | 59 | 64 | 67 | 121 | 1203 | 1222 | 1231 | 1232));
    if crate::reach::ask(p, move |p| !std::fs::symlink_metadata(p).is_err_and(gone)) == Some(true) {
        return (fetch(kind, px), false);
    }
    let drive = p.parent().is_none() && !p.to_string_lossy().starts_with('\\');
    let stand_in = if drive { Kind::Location(format!(r"{}\System32\shell32.dll", std::env::var("SystemRoot").unwrap_or_default()), GONE_DRIVE) } else { Kind::Folder };
    (fetch(&stand_in, px), true)
}

/// Windows' network drive with a red cross, in shell32.dll.
const GONE_DRIVE: i32 = 10;

/// The worker's lookup: in the icon host (other apps' icon handlers load there: decodehost.rs), here when there's none.
fn fetch(kind: &Kind, px: u32) -> Option<Icon> {
    let ask = |k: &Kind| crate::decodehost::icon(k, px).unwrap_or_else(|| fetch_here(k, px));
    match kind {
        Kind::LookerType(ext) => match crate::file_icons::icon(ext, px) {
            Some(i) => Some(Icon { w: i.w, h: i.h, bgra: i.bgra.clone() }),
            None => ask(&Kind::Extension(ext.clone())),
        },
        Kind::AppType(a) => crate::shellverbs::type_icon(&a.ext, &a.exe)
            .and_then(|k| ask(&k))
            .or_else(|| a.icon.as_ref().and_then(&ask))
            .or_else(|| ask(&Kind::Extension(a.ext.clone()))),
        _ if *kind == bin_kind() => bin_icon().and_then(|k| ask(&k)).or_else(|| ask(kind)),
        _ => ask(kind),
    }
}

thread_local! {
    static LISTS: std::cell::OnceCell<Lists> = const { std::cell::OnceCell::new() };
    /// Each image list index extracted once per list, whatever asked for it.
    static EXTRACTED: std::cell::RefCell<HashMap<(usize, i32), Option<Arc<Icon>>>> = std::cell::RefCell::new(HashMap::new());
}

/// The icon `px` across, looked up and extracted on this thread (a single-threaded apartment): the icon host's
/// work, or the worker's when there's no host.
pub fn fetch_here(kind: &Kind, px: u32) -> Option<Icon> {
    if let Kind::Picture(p) = kind {
        return unsafe { picture(drawn_for(p, px).as_deref().unwrap_or(p), px) };
    }
    if matches!(kind, Kind::Given(_) | Kind::LookerType(_) | Kind::AppType(_)) {
        return None;
    }
    LISTS.with(|lists| {
        let lists = lists.get_or_init(Lists::open);
        let li = lists.pick(px)?;
        let index = icon_index(kind)?;
        EXTRACTED.with(|c| {
            let mut c = c.borrow_mut();
            // Started again past 512 (jumbo ones are 256 KB each; it grew with every icon index ever drawn).
            if c.len() >= 512 && !c.contains_key(&(li, index)) {
                c.clear();
            }
            c.entry((li, index))
                .or_insert_with(|| unsafe { extract(&lists.0[li].0, index) }.map(Arc::new))
                .as_ref()
                .map(|i| Icon { w: i.w, h: i.h, bgra: i.bgra.clone() })
        })
    })
}

/// The icon's index in the system image lists.
fn icon_index(kind: &Kind) -> Option<i32> {
    let mut sfi = SHFILEINFOW::default();
    let size = std::mem::size_of::<SHFILEINFOW>() as u32;
    unsafe {
        let ok = match kind {
            Kind::Folder => {
                let path = wide("folder");
                SHGetFileInfoW(PCWSTR(path.as_ptr()), FILE_ATTRIBUTE_DIRECTORY, Some(&mut sfi), size, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
            }
            Kind::Path(p) => {
                let path: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
                SHGetFileInfoW(PCWSTR(path.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), size, SHGFI_SYSICONINDEX)
            }
            Kind::Extension(e) => {
                let path = wide(&format!("file.{e}"));
                SHGetFileInfoW(PCWSTR(path.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0x80), Some(&mut sfi), size, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
            }
            Kind::Computer => {
                let pidl = SHGetKnownFolderIDList(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT.0 as u32, None).ok()?;
                let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), size, SHGFI_FLAGS(SHGFI_SYSICONINDEX.0 | SHGFI_PIDL.0));
                CoTaskMemFree(Some(pidl as _));
                r
            }
            Kind::Shell(name) => {
                let mut pidl = std::ptr::null_mut();
                SHParseDisplayName(&windows::core::HSTRING::from(name.as_str()), None, &mut pidl, 0, None).ok()?;
                let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), size, SHGFI_FLAGS(SHGFI_SYSICONINDEX.0 | SHGFI_PIDL.0));
                CoTaskMemFree(Some(pidl as _));
                r
            }
            Kind::Location(file, index) => {
                let i = Shell_GetCachedImageIndexW(&windows::core::HSTRING::from(file.as_str()), *index, 0);
                return (i >= 0).then_some(i);
            }
            Kind::Picture(_) | Kind::Given(_) | Kind::LookerType(_) | Kind::AppType(_) => return None,
        };
        (ok != 0).then_some(sfi.iIcon)
    }
}

/// A packaged app's logo comes as one of several drawings (`txtfile.targetsize-256.png`): the one made for `px`, or the
/// next larger, as fine lines are lost when the largest is scaled down.
fn drawn_for(path: &std::path::Path, px: u32) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let at = name.find(".targetsize-")? + ".targetsize-".len();
    let rest = name[at..].trim_start_matches(|c: char| c.is_ascii_digit());
    [16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256]
        .into_iter()
        .filter(|&s| s >= px)
        .map(|s| path.with_file_name(format!("{}{s}{rest}", &name[..at])))
        .find(|p| p.is_file())
}

/// A picture file as an icon at most `px` across, aspect kept, premultiplied BGRA.
unsafe fn picture(path: &std::path::Path, px: u32) -> Option<Icon> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory2, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
        WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).ok()?;
        let d = f.CreateDecoderFromFilename(&windows::core::HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = d.GetFrame(0).ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let k = (px.max(1) as f32 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = f.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut).ok()?;
        let mut bgra = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut bgra).ok()?;
        Some(Icon { w: tw, h: th, bgra })
    }
}

unsafe fn extract(list: &IImageList, index: i32) -> Option<Icon> {
    unsafe {
        let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        let icon = pixels(hicon);
        let _ = DestroyIcon(hicon);
        icon
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// An HICON's pixels as premultiplied BGRA (an icon's colour bitmap has straight alpha). Icons without an
/// alpha channel (old 24-bit ones) get it from their mask.
unsafe fn pixels(hicon: HICON) -> Option<Icon> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &mut info).ok()?;
        let mut bm = BITMAP::default();
        let got = if info.hbmColor.is_invalid() { 0 } else { GetObjectW(HGDIOBJ(info.hbmColor.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) };
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let read = |hbm: HBITMAP| -> Option<Vec<u8>> {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let dc = GetDC(None);
            let lines = GetDIBits(dc, hbm, 0, h as u32, Some(buf.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            (lines == h).then_some(buf)
        };
        let color = if got != 0 && w > 0 && h > 0 { read(info.hbmColor) } else { None };
        let mask = if color.as_ref().is_some_and(|c| c.chunks_exact(4).all(|p| p[3] == 0)) { read(info.hbmMask) } else { None };
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
        let mut bgra = color?;
        premultiply(&mut bgra, mask.as_deref());
        Some(Icon { w: w as u32, h: h as u32, bgra })
    }
}

/// Straight BGRA to premultiplied; with a mask (white is transparent) its alpha replaces the pixels'.
fn premultiply(bgra: &mut [u8], mask: Option<&[u8]>) {
    for (i, p) in bgra.chunks_exact_mut(4).enumerate() {
        let a = match mask {
            Some(m) => {
                if m[i * 4] == 0 { 255 } else { 0 }
            }
            None => p[3],
        };
        for c in &mut p[..3] {
            *c = ((*c as u32 * a as u32 + 127) / 255) as u8;
        }
        p[3] = a;
    }
}

/// `icon` recoloured in `tint` (0xRRGGBB), its shading kept and its hue replaced (as VEIL Transient does a selected
/// folder on the accent): the lightness against a folder's usual (about 0.7) scales the tint.
pub fn tinted(icon: &Icon, tint: u32) -> Vec<u8> {
    let t = [(tint & 0xFF) as f32, ((tint >> 8) & 0xFF) as f32, ((tint >> 16) & 0xFF) as f32];
    icon.bgra
        .chunks_exact(4)
        .flat_map(|p| {
            let a = p[3] as f32;
            if a == 0.0 {
                return [0u8; 4];
            }
            let l = (0.114 * p[0] as f32 + 0.587 * p[1] as f32 + 0.299 * p[2] as f32) / a;
            let k = (l / 0.7).min(1.35);
            let c = |i: usize| ((t[i] * k).min(255.0) * a / 255.0).round() as u8;
            [c(0), c(1), c(2), p[3]]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows sets the lists up on first use, and two threads at it at once both come away without.
    static LISTS_ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn the_bin_has_a_drawing_for_empty_and_full() {
        let _turn = super::change_tests::turn();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let _turn = LISTS_ONE.lock().unwrap_or_else(|e| e.into_inner());
        // The image lists loaded first, as `fetch_here` does: without them no index is found.
        let _lists = Lists::open();
        let _one = BIN_COUNT.lock().unwrap();
        let at = |state| {
            BIN.store(state, Ordering::Relaxed);
            let kind = bin_icon().expect("the bin's icon");
            icon_index(&kind).unwrap_or_else(|| panic!("no index for {kind:?}"))
        };
        assert_ne!(at(BIN_EMPTY), at(BIN_FULL));
        BIN.store(BIN_UNKNOWN, Ordering::Relaxed);
    }

    #[test]
    fn folder_drive_and_computer_icons_come_back() {
        let _turn = super::change_tests::turn();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let _turn = LISTS_ONE.lock().unwrap_or_else(|e| e.into_inner());
        let lists = Lists::open();
        assert!(!lists.0.is_empty(), "no image lists");
        let small = lists.pick(1).unwrap();
        for kind in [Kind::Folder, Kind::Path(PathBuf::from("C:\\")), Kind::Computer] {
            let index = icon_index(&kind).unwrap_or_else(|| panic!("no index for {kind:?}"));
            let icon = unsafe { extract(&lists.0[small].0, index) }.unwrap_or_else(|| panic!("no icon for {kind:?}"));
            assert!(icon.w >= 16 && icon.h >= 16, "{kind:?} {}x{}", icon.w, icon.h);
            assert!(icon.bgra.chunks_exact(4).any(|p| p[3] > 0), "{kind:?} is blank");
            assert!(icon.bgra.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "{kind:?} isn't premultiplied");
        }
        // The drive's own icon, not the folder's.
        assert_ne!(icon_index(&Kind::Folder), icon_index(&Kind::Path(PathBuf::from("C:\\"))));
        // A shell item by parsing name (This PC's CLSID) has its own icon.
        let pc = icon_index(&Kind::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into()));
        assert!(pc.is_some() && pc != icon_index(&Kind::Folder));
    }

    #[test]
    fn picks_the_drawing_for_the_size() {
        let _turn = super::change_tests::turn();
        let dir = std::env::temp_dir().join(format!("looker-drawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for s in [16, 32, 256] {
            std::fs::write(dir.join(format!("a.targetsize-{s}_altform-unplated.png")), "").unwrap();
        }
        let big = dir.join("a.targetsize-256_altform-unplated.png");
        let pick = |px| drawn_for(&big, px).map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(pick(16).as_deref(), Some("a.targetsize-16_altform-unplated.png"));
        assert_eq!(pick(20).as_deref(), Some("a.targetsize-32_altform-unplated.png"));
        assert_eq!(pick(300), None);
        assert_eq!(drawn_for(&dir.join("a.png"), 16), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mask_alpha_and_premultiplying() {
        let _turn = super::change_tests::turn();
        let mut px = vec![200, 100, 50, 128, 10, 20, 30, 0];
        premultiply(&mut px, None);
        assert_eq!(px, [100, 50, 25, 128, 0, 0, 0, 0]);
        let mut px = vec![200, 100, 50, 0, 10, 20, 30, 0];
        premultiply(&mut px, Some(&[0, 0, 0, 0, 255, 255, 255, 0]));
        assert_eq!(px, [200, 100, 50, 255, 0, 0, 0, 0]);
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    /// One test at a time asks Windows for icons: as its lists are first made, another thread is told there's nothing.
    pub(super) fn turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A folder on a computer that isn't there: an ordinary icon, and soon.
    #[test]
    fn a_silent_computer_holds_nothing_up() {
        let _turn = turn();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let t = Instant::now();
        for n in ["a", "b", "c"] {
            let (icon, silent) = fetch_near(&Kind::Path(format!(r"\\192.0.2.1\{n}\d").into()), 32);
            assert!(icon.is_some() && silent, "{n}");
        }
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }
}
