//! Windows' own right-click items, the shell context menu (Send to, Pin to Start, 7-Zip, Git, Defender,
//! Dropbox...), read into Looker's menus in Looker's style (merged in after Looker's own items,
//! not Windows' classic menu behind "Show more options").
//!
//! The shell builds its menu into an HMENU (`IContextMenu::QueryContextMenu`); Looker walks that menu (labels,
//! enabled and checked state, icons, submenus) into `Node`s and keeps the `ShellMenu` until the next one, so a pick
//! goes back to the same object by command id (`invoke`). Submenus that fill themselves when opened (Send to, New,
//! Open with) are sent the `WM_INITMENUPOPUP` they'd get from a real menu first. Icons come from each item's bitmap
//! (`hbmpItem`, or the checkmark bitmaps older extensions such as 7-Zip use); owner-drawn ones (`HBMMENU_CALLBACK`)
//! are drawn by the extension into a bitmap of Looker's, once on black and once on white, which gives their alpha.
//!
//! Asking the shell is slow (its extensions: Dropbox's took 280 ms warm, 1.3 s cold, and the New submenu 400 ms),
//! so it all runs on a thread of its own, a single-threaded apartment with a message loop as the extensions expect,
//! which keeps the latest menu and runs picks on it: `request` posts the rows back as `WM_SHELL_MENU`, `invoke`
//! runs one. Looker's own items show at once and these join them when they arrive (`app/shellitems.rs`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODA_DRAWENTIRE, ODS_FLAGS, ODT_MENU};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILCreateFromPathW, ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHGetDesktopFolder,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, DispatchMessageW, GetMenuItemCount, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, PostMessageW, QS_ALLINPUT, TranslateMessage, WM_APP, GetMenuItemInfoW, HBMMENU_CALLBACK, HMENU, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR,
    MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_DATA, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM,
};
use windows::core::{Interface, PCSTR, PCWSTR, PSTR, PWSTR};

use crate::shell_icons::Icon;

/// The command ids the shell may use (Looker's own actions never meet them: a pick carries the id).
const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;
/// `CMIC_MASK_UNICODE`: the W fields are filled.
const CMIC_MASK_UNICODE: u32 = 0x4000;
/// How deep submenus are read (Windows' own go two levels at most; extensions rarely three).
const DEPTH: u32 = 4;

/// The rows asked for are ready: lparam is a `Box<Built>`.
pub const WM_SHELL_MENU: u32 = WM_APP + 42;

/// What a menu is for.
pub enum Target {
    /// Files, folders or drives, with more verbs to leave out (Edit, Print when Looker shows its own).
    Items(Vec<PathBuf>, Vec<&'static str>),
    /// A folder's background (the list away from any row).
    Background(PathBuf),
}

/// The rows for request `req` (none when the shell had no menu).
pub struct Built {
    pub req: u64,
    pub nodes: Vec<Node>,
}

enum Job {
    Build { req: u64, target: Target, extended: bool, hwnd: isize },
    Invoke { req: u64, id: u16, at: (i32, i32), ctrl: bool, shift: bool, hwnd: isize },
}

struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    /// Auto-reset: set when a job is queued.
    event: isize,
}

static QUEUE: OnceLock<Queue> = OnceLock::new();

fn queue() -> &'static Queue {
    QUEUE.get_or_init(|| {
        let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.map(|h| h.0 as isize).unwrap_or(0);
        let _ = std::thread::Builder::new().name("shell-menu".into()).spawn(worker);
        Queue { jobs: Mutex::new(VecDeque::new()), event }
    })
}

fn push(job: Job) {
    let q = queue();
    {
        let mut jobs = q.jobs.lock().unwrap();
        // Only the newest menu matters: one still waiting is dropped.
        if matches!(job, Job::Build { .. }) {
            jobs.retain(|j| matches!(j, Job::Invoke { .. }));
        }
        jobs.push_back(job);
    }
    unsafe {
        let _ = windows::Win32::System::Threading::SetEvent(HANDLE(q.event as _));
    }
}

/// Asks for the shell's rows for `target`; they come back to `hwnd` as `WM_SHELL_MENU` with the same `req`.
/// `extended` is Shift held (Windows' extended verbs: Copy as path, Open PowerShell window here...).
pub fn request(hwnd: HWND, req: u64, target: Target, extended: bool) {
    push(Job::Build { req, target, extended, hwnd: hwnd.0 as isize });
}

/// Runs row `id` of request `req`'s menu (if it's still the latest). `at` is the screen point the menu opened at.
pub fn invoke(hwnd: HWND, req: u64, id: u16, at: POINT) {
    let (ctrl, shift) = unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
        (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0)
    };
    push(Job::Invoke { req, id, at: (at.x, at.y), ctrl, shift, hwnd: hwnd.0 as isize });
}

fn worker() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        // Extensions copy to the clipboard and drag (Copy Dropbox link...): OLE, not just COM.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let q = queue();
    let mut current: Option<(u64, ShellMenu)> = None;
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let job = q.jobs.lock().unwrap().pop_front();
        let Some(job) = job else {
            unsafe {
                MsgWaitForMultipleObjectsEx(Some(&[HANDLE(q.event as _)]), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            continue;
        };
        match job {
            Job::Build { req, target, extended, hwnd } => {
                current = None; // the old menu goes first (its extensions let go)
                let hwnd = HWND(hwnd as _);
                let built = match &target {
                    Target::Items(paths, skip) => for_items(hwnd, paths, extended, skip),
                    Target::Background(folder) => for_background(hwnd, folder, extended),
                };
                let nodes = match built {
                    Some((menu, nodes)) => {
                        current = Some((req, menu));
                        nodes
                    }
                    None => Vec::new(),
                };
                post(hwnd, Built { req, nodes });
            }
            Job::Invoke { req, id, at, ctrl, shift, hwnd } => {
                if let Some((r, menu)) = &current {
                    if *r == req {
                        let _ = menu.invoke(HWND(hwnd as _), id, POINT { x: at.0, y: at.1 }, ctrl, shift);
                    }
                }
            }
        }
    }
}

fn post(hwnd: HWND, built: Built) {
    let b = Box::into_raw(Box::new(built));
    unsafe {
        if PostMessageW(Some(hwnd), WM_SHELL_MENU, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    }
}

#[cfg(test)]
fn count_icons(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            Node::Item { icon, .. } => icon.is_some() as usize,
            Node::Sub { children, .. } => count_icons(children),
            Node::Separator => 0,
        })
        .sum()
}

/// One row of the shell's menu.
pub enum Node {
    Separator,
    Item { id: u16, verb: String, label: String, enabled: bool, checked: bool, icon: Option<Icon> },
    Sub { label: String, children: Vec<Node> },
}

/// The shell's menu, kept alive while Looker's menu shows its items (and until the next one: an item picked may
/// still be running on the object when `invoke` returns).
pub struct ShellMenu {
    cm: IContextMenu,
    hmenu: HMENU,
    /// The folder, for a list background's menu (New, Open in Terminal...).
    dir: Option<Vec<u16>>,
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

/// Verbs Looker's own menu already has (its own versions, which go on its undo stack, open in Looker, or are
/// styled as Looker's): left out of the shell's rows.
const OWN_VERBS: &[&str] = &[
    "open", "opennewwindow", "opennewprocess", "opennewtab", "explore", "openas", "cut", "copy", "paste", "delete", "rename", "properties",
    "copyaspath", "windows.modernshare", "windows.share", "refresh", "undo", "redo",
    // Explorer's Home favourites, beside Looker's own "Add to favourites" (a different list).
    "pintohomefile",
];
/// Submenus Looker has its own of, by label (a submenu has no verb).
const OWN_SUBS: &[&str] = &["open with", "share"];

/// The shell's menu for files, folders or drives (one parent each, or any mix: then under the desktop by full
/// path, as Explorer's search results do). `extended` is Shift held (Windows' extended verbs: Copy as path,
/// Open PowerShell window here...). `skip` names more verbs to leave out (Edit, Print when Looker shows its own).
pub fn for_items(hwnd: HWND, paths: &[PathBuf], extended: bool, skip: &[&str]) -> Option<(ShellMenu, Vec<Node>)> {
    if paths.is_empty() {
        return None;
    }
    let cm = unsafe { items_menu(hwnd, paths)? };
    build(cm, None, extended, skip)
}

/// The shell's menu for a folder's background (the list away from any row): New, Paste shortcut, Open in
/// Terminal, Git Bash Here...
pub fn for_background(hwnd: HWND, folder: &Path, extended: bool) -> Option<(ShellMenu, Vec<Node>)> {
    let cm = unsafe {
        let pidl = Pidl::new(folder)?;
        let desktop = SHGetDesktopFolder().ok()?;
        let sf: IShellFolder = desktop.BindToObject(pidl.0, None).ok()?;
        sf.CreateViewObject::<IContextMenu>(hwnd).ok()?
    };
    let dir: Vec<u16> = folder.as_os_str().encode_wide_nul();
    build(cm, Some(dir), extended, &[])
}

fn build(cm: IContextMenu, dir: Option<Vec<u16>>, extended: bool, skip: &[&str]) -> Option<(ShellMenu, Vec<Node>)> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
        let menu = ShellMenu { cm, hmenu, dir };
        if menu.cm.QueryContextMenu(hmenu, 0, FIRST, LAST, flags).is_err() {
            return None;
        }
        let cm3 = menu.cm.cast::<IContextMenu3>().ok();
        let cm2 = menu.cm.cast::<IContextMenu2>().ok();
        let w = Walker { cm: &menu.cm, cm3, cm2, skip };
        let nodes = tidy(w.walk(hmenu, 0));
        Some((menu, nodes))
    }
}

impl ShellMenu {

    /// Runs the item picked. `at` is the screen point the menu was opened at (some verbs place a window there).
    fn invoke(&self, hwnd: HWND, id: u16, at: POINT, ctrl: bool, shift: bool) -> windows::core::Result<()> {
        let offset = (id as u32).saturating_sub(FIRST) as usize;
        let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
        if ctrl {
            mask |= CMIC_MASK_CONTROL_DOWN;
        }
        if shift {
            mask |= CMIC_MASK_SHIFT_DOWN;
        }
        let dir = self.dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: mask,
            hwnd,
            // The id as an offset from FIRST, passed where the verb's name would go (MAKEINTRESOURCE).
            lpVerb: PCSTR(offset as *const u8),
            lpVerbW: PCWSTR(offset as *const u16),
            lpDirectoryW: dir,
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: at,
            ..Default::default()
        };
        unsafe { self.cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO) }
    }
}

struct Walker<'a> {
    cm: &'a IContextMenu,
    cm3: Option<IContextMenu3>,
    cm2: Option<IContextMenu2>,
    skip: &'a [&'a str],
}

impl Walker<'_> {
    /// Passes a menu message to the extensions, as a real menu's owner window would.
    unsafe fn send(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        unsafe {
            if let Some(c) = &self.cm3 {
                let mut r = Default::default();
                return c.HandleMenuMsg2(msg, wp, lp, Some(&mut r)).is_ok();
            }
            if let Some(c) = &self.cm2 {
                return c.HandleMenuMsg(msg, wp, lp).is_ok();
            }
            false
        }
    }

    unsafe fn walk(&self, menu: HMENU, depth: u32) -> Vec<Node> {
        let mut out = Vec::new();
        unsafe {
            let n = GetMenuItemCount(Some(menu)).max(0) as u32;
            for i in 0..n {
                let mut mii = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_CHECKMARKS | MIIM_DATA,
                    ..Default::default()
                };
                if GetMenuItemInfoW(menu, i, true, &mut mii).is_err() {
                    continue;
                }
                if mii.fType.0 & MFT_SEPARATOR.0 != 0 {
                    out.push(Node::Separator);
                    continue;
                }
                // The label: asked for again with a buffer the length the first call gave.
                let mut buf = vec![0u16; mii.cch as usize + 1];
                mii.fMask = MIIM_STRING;
                mii.dwTypeData = PWSTR(buf.as_mut_ptr());
                mii.cch = buf.len() as u32;
                let _ = GetMenuItemInfoW(menu, i, true, &mut mii);
                let raw = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
                let label = clean_label(&raw);
                // The rest again (the string call's mask dropped them).
                mii.fMask = MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_BITMAP | MIIM_CHECKMARKS | MIIM_DATA;
                mii.dwTypeData = PWSTR::null();
                mii.cch = 0;
                let _ = GetMenuItemInfoW(menu, i, true, &mut mii);
                if label.is_empty() {
                    continue; // owner-drawn text: nothing Looker can show
                }
                let enabled = mii.fState.0 & MFS_DISABLED.0 == 0;
                if !mii.hSubMenu.is_invalid() {
                    if OWN_SUBS.contains(&label.to_lowercase().as_str()) || depth >= DEPTH {
                        continue;
                    }
                    // Filled when opened: Send to, New, Open with...
                    self.send(WM_INITMENUPOPUP, WPARAM(mii.hSubMenu.0 as usize), LPARAM(i as isize));
                    let children = tidy(self.walk(mii.hSubMenu, depth + 1));
                    if !children.is_empty() {
                        out.push(Node::Sub { label, children });
                    }
                    continue;
                }
                if mii.wID < FIRST || mii.wID > LAST {
                    continue;
                }
                let verb = self.verb(mii.wID - FIRST);
                let icon = self.icon(&mii);
                let lower = verb.to_lowercase();
                if OWN_VERBS.contains(&lower.as_str()) || self.skip.iter().any(|s| s.eq_ignore_ascii_case(&lower)) {
                    continue;
                }
                // The same item registered twice (PowerToys' File Locksmith, old and new style): once.
                if out.iter().any(|n| matches!(n, Node::Item { label: l, .. } if *l == label)) {
                    continue;
                }
                out.push(Node::Item { id: mii.wID as u16, verb, label, enabled, checked: mii.fState.0 & MFS_CHECKED.0 != 0, icon });
            }
        }
        out
    }

    /// The item's language-independent verb ("open", "properties", "pintohome"), empty when it has none.
    unsafe fn verb(&self, offset: u32) -> String {
        let mut buf = [0u16; 128];
        unsafe {
            match self.cm.GetCommandString(offset as usize, GCS_VERBW, None, PSTR(buf.as_mut_ptr() as *mut u8), buf.len() as u32) {
                Ok(()) => String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]),
                Err(_) => String::new(),
            }
        }
    }

    unsafe fn icon(&self, mii: &MENUITEMINFOW) -> Option<Icon> {
        unsafe {
            // A bitmap of its own: not none, not HBMMENU_CALLBACK (-1), not one of the HBMMENU_* system ones (1..=11).
            // (Handles can have the top bit set: as a pointer that's negative.)
            let real = |h: HBITMAP| {
                let v = h.0 as isize;
                v != 0 && v != -1 && !(1..=11).contains(&v)
            };
            if mii.hbmpItem == HBMMENU_CALLBACK {
                return self.drawn_icon(mii);
            }
            if real(mii.hbmpItem) {
                return bitmap_icon(mii.hbmpItem);
            }
            if real(mii.hbmpUnchecked) {
                return bitmap_icon(mii.hbmpUnchecked);
            }
            None
        }
    }

    /// An owner-drawn item's icon: the extension draws it into a bitmap of ours, on black and then on white; the
    /// difference is its alpha (GDI drawing keeps none of its own).
    unsafe fn drawn_icon(&self, mii: &MENUITEMINFOW) -> Option<Icon> {
        unsafe {
            let mut mis = MEASUREITEMSTRUCT { CtlType: ODT_MENU, itemID: mii.wID, itemData: mii.dwItemData, ..Default::default() };
            self.send(WM_MEASUREITEM, WPARAM(0), LPARAM(&mut mis as *mut _ as isize));
            let side = mis.itemWidth.max(mis.itemHeight).clamp(16, 64) as i32;
            let draw = |fill: u8| -> Option<Vec<u8>> {
                let dc = CreateCompatibleDC(None);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: side,
                        biHeight: -side,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    let _ = DeleteDC(dc);
                    return None;
                };
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (side * side * 4) as usize);
                px.fill(fill);
                let old = SelectObject(dc, HGDIOBJ(dib.0));
                let mut dis = DRAWITEMSTRUCT {
                    CtlType: ODT_MENU,
                    itemID: mii.wID,
                    itemAction: ODA_DRAWENTIRE,
                    itemState: ODS_FLAGS(0),
                    hwndItem: HWND(std::ptr::null_mut()),
                    hDC: dc,
                    rcItem: RECT { left: 0, top: 0, right: side, bottom: side },
                    itemData: mii.dwItemData,
                    ..Default::default()
                };
                let ok = self.send(WM_DRAWITEM, WPARAM(0), LPARAM(&mut dis as *mut _ as isize));
                let out = ok.then(|| px.to_vec());
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(dc);
                out
            };
            let (black, white) = (draw(0)?, draw(255)?);
            let mut bgra = vec![0u8; black.len()];
            let mut any = false;
            for ((o, b), w) in bgra.chunks_exact_mut(4).zip(black.chunks_exact(4)).zip(white.chunks_exact(4)) {
                // On black a pixel is c*a; on white c*a + 255*(1-a): alpha from the difference, colour premultiplied.
                let a = 255 - (w[1] as i32 - b[1] as i32).clamp(0, 255);
                if a > 0 {
                    any = true;
                }
                o[0] = (b[0] as i32).min(a) as u8;
                o[1] = (b[1] as i32).min(a) as u8;
                o[2] = (b[2] as i32).min(a) as u8;
                o[3] = a as u8;
            }
            any.then_some(Icon { w: side as u32, h: side as u32, bgra })
        }
    }
}

/// A menu bitmap's pixels: 32-bit ones carry premultiplied alpha (as menus draw them); those without any alpha
/// (older 24-bit ones) are opaque.
unsafe fn bitmap_icon(hbm: HBITMAP) -> Option<Icon> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbm.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 256 || h > 256 {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h as u32, Some(bgra.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines != h {
            return None;
        }
        let alpha = bm.bmBitsPixel == 32 && bgra.chunks_exact(4).any(|p| p[3] != 0);
        for p in bgra.chunks_exact_mut(4) {
            if alpha {
                let a = p[3];
                p[0] = p[0].min(a);
                p[1] = p[1].min(a);
                p[2] = p[2].min(a);
            } else {
                p[3] = 255;
            }
        }
        Some(Icon { w: w as u32, h: h as u32, bgra })
    }
}

/// "Open in &Terminal\tCtrl+T" → "Open in Terminal" ("&&" is a literal ampersand).
fn clean_label(s: &str) -> String {
    let s = s.split('\t').next().unwrap_or("");
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// No separator first, last or twice in a row (left behind by the rows taken out).
fn tidy(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes {
        if matches!(n, Node::Separator) && out.last().is_none_or(|l| matches!(l, Node::Separator)) {
            continue;
        }
        out.push(n);
    }
    while out.last().is_some_and(|l| matches!(l, Node::Separator)) {
        out.pop();
    }
    out
}

/// An absolute ID list for a path, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn new(p: &Path) -> Option<Pidl> {
        let pidl = unsafe { ILCreateFromPathW(&windows::core::HSTRING::from(p.as_os_str())) };
        (!pidl.is_null()).then_some(Pidl(pidl))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

unsafe fn items_menu(hwnd: HWND, paths: &[PathBuf]) -> Option<IContextMenu> {
    unsafe {
        let pidls: Vec<Pidl> = paths.iter().filter_map(|p| Pidl::new(p)).collect();
        if pidls.len() != paths.len() {
            return None;
        }
        let parent = |p: &PathBuf| p.parent().map(|q| q.to_string_lossy().to_lowercase());
        let same = paths.iter().all(|p| parent(p) == parent(&paths[0]));
        if same {
            // One folder: its own IShellFolder, the items by their last ID (as Explorer asks).
            let folder: IShellFolder = SHBindToParent(pidls[0].0, None).ok()?;
            let kids: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| ILFindLastID(p.0) as *const _).collect();
            folder.GetUIObjectOf::<IContextMenu>(hwnd, &kids, None).ok()
        } else {
            let desktop = SHGetDesktopFolder().ok()?;
            let full: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
            desktop.GetUIObjectOf::<IContextMenu>(hwnd, &full, None).ok()
        }
    }
}

trait WideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl WideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(Some(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_lose_accelerators() {
        assert_eq!(clean_label("Open in &Terminal"), "Open in Terminal");
        assert_eq!(clean_label("Tom && Jerry\tCtrl+J"), "Tom & Jerry");
    }

    /// Reads a real menu (Windows' and whatever extensions are installed) for this source file and the folder
    /// it's in, and prints it with how long it took. Run: `cargo test --release -- --ignored --nocapture
    /// reads_shell_menus`.
    #[test]
    #[ignore]
    fn reads_shell_menus() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        fn show(nodes: &[Node], depth: usize) {
            for n in nodes {
                let pad = "  ".repeat(depth);
                match n {
                    Node::Separator => println!("{pad}----"),
                    Node::Item { id, verb, label, enabled, icon, .. } => {
                        println!("{pad}{label}  [{verb}] id {id}{}{}", if *enabled { "" } else { " (disabled)" }, icon.as_ref().map_or(String::new(), |i| format!(" icon {}x{}", i.w, i.h)))
                    }
                    Node::Sub { label, children } => {
                        println!("{pad}{label} >");
                        show(children, depth + 1);
                    }
                }
            }
        }
        let file = PathBuf::from(file!()).canonicalize().unwrap_or_else(|_| std::env::current_dir().unwrap().join("src").join("shellmenu.rs"));
        let file = PathBuf::from(file.to_string_lossy().trim_start_matches(r"\\?\"));
        for round in 0..2 {
            let t = std::time::Instant::now();
            let (_m, nodes) = for_items(HWND::default(), std::slice::from_ref(&file), false, &[]).expect("menu");
            println!("--- file menu, round {round}: {:.1} ms, {} icons", t.elapsed().as_secs_f64() * 1000.0, count_icons(&nodes));
            show(&nodes, 0);
        }
        let dir = file.parent().unwrap().to_path_buf();
        let t = std::time::Instant::now();
        let (_m, nodes) = for_background(HWND::default(), &dir, false).expect("background menu");
        println!("--- background menu: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        show(&nodes, 0);
        let t = std::time::Instant::now();
        let (_m, nodes) = for_items(HWND::default(), &[dir.clone(), file.clone()], false, &[]).expect("mixed menu");
        println!("--- folder + file: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        show(&nodes, 0);
    }
}
