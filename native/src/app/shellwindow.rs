//! "Show in folder" from other apps (a browser's downloads, an editor's "Reveal in Explorer", the Claude app's
//! "Show in Explorer"): they call `SHOpenFolderAndSelectItems`, which looks for a window showing the folder in the
//! shell's list of folder windows (`IShellWindows`) and asks its view to select the file. With none there it opens
//! the folder through its default verb (Looker's, with "Open folders in Looker" on) and polls the list for 20 s
//! before giving up, blocking the caller's thread all that time. Explorer's windows are in that list; Looker puts
//! its own there too, once per folder its panes show (`App::update_shell_window`), and takes `SelectItem` as
//! "select this file" in the pane showing it (`WM_SHELL_SELECT`, `reveal_from_shell`). After RegShellWindow's demo (fafalone/RegShellWindow). Only while "Open
//! folders in Looker" is on: otherwise Explorer is the folder handler and a "Show in folder" must go to it, not to a
//! Looker window that happens to show the folder.
//!
//! What the shell wants of a window before it takes it (found 2026-11-22 with a stand-in object that logged every
//! call; Looker had matched none of it since 2.1.161.0, so every "Show in folder" relaunched the folder and hung the
//! caller for 20 s):
//! - class `SWC_BROWSER`, and the folder's ID list byte for byte as the caller built it: the list compares them
//!   bytes to bytes, and `SHParseDisplayName` (Chromium/Electron) and `ILCreateFromPathW` (Firefox, ...) give
//!   different bytes for one folder (862 vs 1005 for a Dropbox folder), so each window registers once per form;
//! - `IWebBrowserApp` on the registered object (`HWND`, then `Document`);
//! - the `IFolderView` service of that document, as an `IShellView`, whose `SelectItem` it calls.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, HWND, LPARAM, LRESULT, RECT, SHANDLE_PTR, VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, IServiceProvider, IServiceProvider_Impl,
    ITypeInfo,
};
use windows::Win32::System::Ole::{IOleWindow_Impl, OLEMENUGROUPWIDTHS};
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT};
use windows::Win32::UI::Controls::{LPFNSVADDPROPSHEETPAGE, TBBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOLDERSETTINGS, GPFIDL_DEFAULT, ILCombine, ILCreateFromPathW, ILFree, ILGetSize, IShellBrowser, IShellBrowser_Impl, IShellView, IShellView_Impl,
    IShellWindows, IWebBrowser_Impl, IWebBrowserApp, IWebBrowserApp_Impl, SHGetPathFromIDListEx, SHParseDisplayName, SID_STopLevelBrowser, SWC_BROWSER,
    ShellWindows, _SVGIO,
};
use windows::Win32::UI::WindowsAndMessaging::{HMENU, MSG, PostMessageW, WM_APP};
use windows::core::{BOOL, BSTR, GUID, HRESULT, HSTRING, IUnknown, IUnknownImpl, Interface, PCWSTR, Ref, implement};

/// One line in `%TEMP%\looker-shell-windows.log` (the last 200 kept, ms since the epoch first): what the shell's
/// list holds for Looker and why, each hand-over and each select, to read what a real "Show in folder" did.
/// Written on a thread of its own, in order (read and written again on the UI thread, it was a disk round trip per
/// folder change).
pub fn log(line: &str) {
    static LINES: std::sync::OnceLock<Option<std::sync::Mutex<std::sync::mpsc::Sender<(u128, String)>>>> = std::sync::OnceLock::new();
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let tx = LINES.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(u128, String)>();
        std::thread::Builder::new()
            .name("shell-windows-log".into())
            .spawn(move || {
                for (ms, line) in rx {
                    write_line(ms, &line);
                }
            })
            .ok()
            .map(|_| std::sync::Mutex::new(tx))
    });
    match tx {
        Some(tx) => {
            let _ = tx.lock().map(|t| t.send((ms, line.to_string())));
        }
        None => write_line(ms, line),
    }
}

fn write_line(ms: u128, line: &str) {
    let Some(path) = std::env::var_os("TEMP").map(|t| PathBuf::from(t).join("looker-shell-windows.log")) else { return };
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let keep: Vec<&str> = old.lines().rev().take(199).collect();
    let mut text: String = keep.into_iter().rev().map(|l| format!("{l}
")).collect();
    text.push_str(&format!("{ms} [{}] {line}
", std::process::id()));
    let _ = std::fs::write(&path, text);
}

/// A file a "Show in folder" asked to select (boxed `PathBuf` in the LPARAM, the shell's `SVSI_` flags in the WPARAM).
pub const WM_SHELL_SELECT: u32 = WM_APP + 26;

/// The `IFolderView` service, which the shell asks the window's document for (as an `IShellView`).
const SID_SFOLDERVIEW: GUID = GUID::from_u128(0xcde725b0_ccc9_4519_917e_325d72fab4ce);
const SID_SSHELLBROWSER: GUID = GUID::from_u128(0x000214e2_0000_0000_c000_000000000046);

/// Looker's window as the shell sees a folder window: a browser whose document is a view that selects items.
#[implement(IWebBrowserApp, IServiceProvider, IShellBrowser, IShellView)]
struct Window {
    hwnd: isize,
    folder: Arc<Mutex<PathBuf>>,
}

/// The registration: the shell's window list and Looker's cookies in it (one per ID list form).
pub struct Registered {
    windows: IShellWindows,
    hwnd: i32,
    cookies: Vec<i32>,
    /// Kept alive while registered (the shell holds it too).
    _object: IDispatch,
    folder: Arc<Mutex<PathBuf>>,
}

fn variant(pidl: *const ITEMIDLIST) -> Option<VARIANT> {
    unsafe { InitVariantFromBuffer(pidl as *const _, ILGetSize(Some(pidl))).ok() }
}

/// `path`'s ID list in each form callers build it (`SHParseDisplayName`'s, `ILCreateFromPathW`'s), as the shell's
/// list takes them; one when both come out the same.
fn pidl_variants(path: &std::path::Path) -> Vec<Vec<u8>> {
    let name = HSTRING::from(path.as_os_str());
    let mut forms: Vec<Vec<u8>> = Vec::new();
    unsafe {
        let mut parsed: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHParseDisplayName(&name, None, &mut parsed, 0, None).is_ok() && !parsed.is_null() {
            forms.push(std::slice::from_raw_parts(parsed as *const u8, ILGetSize(Some(parsed)) as usize).to_vec());
            ILFree(Some(parsed));
        }
        let built = ILCreateFromPathW(&name);
        if !built.is_null() {
            let bytes = std::slice::from_raw_parts(built as *const u8, ILGetSize(Some(built)) as usize).to_vec();
            if !forms.contains(&bytes) {
                forms.push(bytes);
            }
            ILFree(Some(built));
        }
    }
    forms
}

/// Puts Looker's window in the shell's list at `folder` (an STA: the UI thread). None when the shell refuses.
pub fn register(hwnd: HWND, folder: &std::path::Path) -> Option<Registered> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let shared = Arc::new(Mutex::new(folder.to_path_buf()));
        let app: IWebBrowserApp = Window { hwnd: hwnd.0 as isize, folder: shared.clone() }.into();
        let object: IDispatch = app.into();
        let mut r = Registered { windows, hwnd: hwnd.0 as i32, cookies: Vec::new(), _object: object, folder: shared };
        r.navigate(folder);
        (!r.cookies.is_empty()).then_some(r)
    }
}

impl Registered {
    /// The explorer moved to `folder`: a cookie per ID list form (made or dropped as their number changes).
    pub fn navigate(&mut self, folder: &std::path::Path) {
        if let Ok(mut f) = self.folder.lock() {
            *f = folder.to_path_buf();
        }
        // (A share that doesn't answer held the window for 13 s: it isn't listed until it does.)
        let forms = crate::reach::ask(folder, |p| unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let forms = pidl_variants(p);
            if com {
                CoUninitialize();
            }
            forms
        })
        .unwrap_or_default();
        unsafe {
            while self.cookies.len() > forms.len().max(1) {
                if let Some(c) = self.cookies.pop() {
                    let _ = self.windows.Revoke(c);
                }
            }
            for (i, bytes) in forms.iter().enumerate() {
                if i == self.cookies.len() {
                    match self.windows.Register(&self._object, self.hwnd, SWC_BROWSER) {
                        Ok(c) => self.cookies.push(c),
                        Err(_) => break,
                    }
                }
                if let Some(v) = variant(bytes.as_ptr() as *const ITEMIDLIST) {
                    let _ = self.windows.OnNavigate(self.cookies[i], &v);
                }
            }
        }
    }

    /// The folder it's registered at.
    pub fn folder(&self) -> PathBuf {
        self.folder.lock().map(|f| f.clone()).unwrap_or_default()
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        unsafe {
            for &c in &self.cookies {
                let _ = self.windows.Revoke(c);
            }
        }
    }
}

impl Window_Impl {
    fn post_select(&self, path: PathBuf, flags: u32) {
        let ptr = Box::into_raw(Box::new(path));
        unsafe {
            if PostMessageW(Some(HWND(self.hwnd as _)), WM_SHELL_SELECT, WPARAM(flags as usize), LPARAM(ptr as isize)).is_err() {
                drop(Box::from_raw(ptr));
            }
        }
    }

    fn folder(&self) -> PathBuf {
        self.folder.lock().map(|f| f.clone()).unwrap_or_default()
    }

    fn dispatch(&self) -> IDispatch {
        self.to_interface::<IWebBrowserApp>().into()
    }
}

#[allow(non_snake_case)]
impl IDispatch_Impl for Window_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> windows::core::Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, _: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

/// The browser the shell takes a folder window for: it reads `HWND` and `Document` (this same object, whose
/// `IFolderView` service is the view). The rest answers as a window that can't be driven from outside.
#[allow(non_snake_case)]
impl IWebBrowser_Impl for Window_Impl {
    fn GoBack(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GoForward(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GoHome(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GoSearch(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Navigate(&self, _: &BSTR, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Refresh(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn Refresh2(&self, _: *const VARIANT) -> windows::core::Result<()> {
        Ok(())
    }
    fn Stop(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn Application(&self) -> windows::core::Result<IDispatch> {
        Ok(self.dispatch())
    }
    fn Parent(&self) -> windows::core::Result<IDispatch> {
        Ok(self.dispatch())
    }
    fn Container(&self) -> windows::core::Result<IDispatch> {
        Err(E_NOTIMPL.into())
    }
    fn Document(&self) -> windows::core::Result<IDispatch> {
        Ok(self.dispatch())
    }
    fn TopLevelContainer(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn Type(&self) -> windows::core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn Left(&self) -> windows::core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn SetLeft(&self, _: i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Top(&self) -> windows::core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn SetTop(&self, _: i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Width(&self) -> windows::core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn SetWidth(&self, _: i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Height(&self) -> windows::core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn SetHeight(&self, _: i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LocationName(&self) -> windows::core::Result<BSTR> {
        let f = self.folder();
        Ok(BSTR::from(f.file_name().map_or_else(|| f.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())))
    }
    fn LocationURL(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(format!("file:///{}", self.folder().to_string_lossy().replace('\\', "/"))))
    }
    fn Busy(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
}

#[allow(non_snake_case)]
impl IWebBrowserApp_Impl for Window_Impl {
    fn Quit(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetProperty(&self, _: &BSTR) -> windows::core::Result<VARIANT> {
        Err(E_NOTIMPL.into())
    }
    fn Name(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from("Looker"))
    }
    fn HWND(&self) -> windows::core::Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.hwnd))
    }
    fn FullName(&self) -> windows::core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn Path(&self) -> windows::core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn Visible(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn SetVisible(&self, _: VARIANT_BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn StatusBar(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn StatusText(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn SetStatusText(&self, _: &BSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn ToolBar(&self) -> windows::core::Result<i32> {
        Ok(0)
    }
    fn SetToolBar(&self, _: i32) -> windows::core::Result<()> {
        Ok(())
    }
    fn MenuBar(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn FullScreen(&self) -> windows::core::Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[allow(non_snake_case)]
impl IServiceProvider_Impl for Window_Impl {
    /// The shell asks the window for its browser (`SID_STopLevelBrowser`, `SID_SShellBrowser`) and its document for
    /// its view (the `IFolderView` service): itself, each time.
    fn QueryService(&self, service: *const GUID, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        unsafe {
            if out.is_null() {
                return Err(E_NOINTERFACE.into());
            }
            *out = std::ptr::null_mut();
            let s = *service;
            if s != SID_STopLevelBrowser && s != SID_SSHELLBROWSER && s != IShellBrowser::IID && s != SID_SFOLDERVIEW {
                return Err(E_NOINTERFACE.into());
            }
            let unk: IUnknown = self.to_interface();
            unk.query(riid, out).ok()
        }
    }
}

#[allow(non_snake_case)]
impl IOleWindow_Impl for Window_Impl {
    fn GetWindow(&self) -> windows::core::Result<HWND> {
        Ok(HWND(self.hwnd as _))
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[allow(non_snake_case)]
impl IShellBrowser_Impl for Window_Impl {
    fn InsertMenusSB(&self, _: HMENU, _: *mut OLEMENUGROUPWIDTHS) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetMenuSB(&self, _: HMENU, _: isize, _: HWND) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn RemoveMenusSB(&self, _: HMENU) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetStatusTextSB(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnableModelessSB(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn BrowseObject(&self, _: *const ITEMIDLIST, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetViewStateStream(&self, _: u32) -> windows::core::Result<windows::Win32::System::Com::IStream> {
        Err(E_NOTIMPL.into())
    }
    fn GetControlWindow(&self, _: u32) -> windows::core::Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn SendControlMsg(&self, _: u32, _: u32, _: WPARAM, _: LPARAM, _: *mut LRESULT) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryActiveShellView(&self) -> windows::core::Result<IShellView> {
        Ok(self.to_interface())
    }
    fn OnViewWindowActive(&self, _: Ref<IShellView>) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetToolbarItems(&self, _: *const TBBUTTON, _: u32, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[allow(non_snake_case)]
impl IShellView_Impl for Window_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        HRESULT(1) // S_FALSE: not handled
    }
    fn EnableModeless(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UIActivate(&self, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn CreateViewWindow(&self, _: Ref<IShellView>, _: *const FOLDERSETTINGS, _: Ref<IShellBrowser>, _: *const RECT) -> windows::core::Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn DestroyViewWindow(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCurrentInfo(&self) -> windows::core::Result<FOLDERSETTINGS> {
        Err(E_NOTIMPL.into())
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SaveViewState(&self) -> windows::core::Result<()> {
        Ok(())
    }
    /// An item of the folder showing (an ID list relative to it): selected in Looker's explorer.
    fn SelectItem(&self, item: *const ITEMIDLIST, flags: u32) -> windows::core::Result<()> {
        let folder = self.folder();
        unsafe {
            let parent = ILCreateFromPathW(&HSTRING::from(folder.as_os_str()));
            if parent.is_null() || item.is_null() {
                return Err(E_NOINTERFACE.into());
            }
            let full = ILCombine(Some(parent), Some(item));
            ILFree(Some(parent));
            if full.is_null() {
                return Err(E_NOINTERFACE.into());
            }
            let mut buf = vec![0u16; 32768];
            let ok = SHGetPathFromIDListEx(full, &mut buf, GPFIDL_DEFAULT).as_bool();
            ILFree(Some(full));
            if !ok {
                return Err(E_NOINTERFACE.into());
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
            log(&format!("select {}", String::from_utf16_lossy(&buf[..len])));
            self.post_select(PathBuf::from(String::from_utf16_lossy(&buf[..len])), flags);
        }
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each form of a folder's ID list is registered: the shell's list matches them byte for byte.
    #[test]
    fn both_id_list_forms() {
        let dir = std::env::temp_dir();
        let forms = pidl_variants(&dir);
        assert!(!forms.is_empty());
        assert!(forms.len() <= 2);
    }

    /// What the Claude app's "Show in Explorer" (and every other "Show in folder") does, against a running Looker
    /// started with `LOOKER_SHELL_WINDOW=1` at `LOOKER_SHELL_FOLDER`: `SHOpenFolderAndSelectItems` for
    /// `LOOKER_SHELL_FILE` finds its window at once (no relaunch, no 20 s wait) and selects the file there (check
    /// the screenshot). Both ID list forms are tried. Not with Looker as the folder handler and no test window
    /// open: the shell would open the folder in the installed Looker.
    #[test]
    #[ignore]
    fn shell_finds_and_selects() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::SHOpenFolderAndSelectItems;
        let folder = PathBuf::from(std::env::var_os("LOOKER_SHELL_FOLDER").unwrap());
        let file = PathBuf::from(std::env::var_os("LOOKER_SHELL_FILE").unwrap());
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            for parse in [true, false] {
                let id = |p: &std::path::Path| {
                    let name = HSTRING::from(p.as_os_str());
                    if parse {
                        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
                        SHParseDisplayName(&name, None, &mut pidl, 0, None).unwrap();
                        pidl
                    } else {
                        ILCreateFromPathW(&name)
                    }
                };
                let (d, f) = (id(&folder), id(&file));
                let t = std::time::Instant::now();
                SHOpenFolderAndSelectItems(d, Some(&[f as *const _]), 0).unwrap();
                let ms = t.elapsed().as_millis();
                println!("{} ID lists: selected in {ms} ms", if parse { "parsed" } else { "path" });
                assert!(ms < 2000, "the shell didn't find Looker's window ({ms} ms)");
                ILFree(Some(d));
                ILFree(Some(f));
            }
        }
    }
}
