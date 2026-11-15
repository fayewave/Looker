//! "Show in folder" from other apps (a browser's downloads, an editor's "Reveal in Explorer"): they call
//! `SHOpenFolderAndSelectItems`, which opens the folder through its default verb (Looker's, with "Open folders in
//! Looker" on) and then waits for a window in the shell's list of folder windows (`IShellWindows`) showing it, to
//! ask its view to select the file (`IShellBrowser::QueryActiveShellView` -> `IShellView::SelectItem`). Explorer's
//! windows are in that list; Looker puts its own there too, at the folder its explorer shows (`OnNavigate` as it
//! moves), and takes `SelectItem` as "select this file" (`WM_SHELL_SELECT`). After RegShellWindow's demo
//! (fafalone/RegShellWindow). Only while "Open folders in Looker" is on: otherwise Explorer is the folder handler
//! and a "Show in folder" must go to it, not to a Looker window that happens to show the folder.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoCreateInstance, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, IServiceProvider, IServiceProvider_Impl,
    ITypeInfo,
};
use windows::Win32::System::Ole::{IOleWindow_Impl, OLEMENUGROUPWIDTHS};
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT};
use windows::Win32::UI::Controls::{LPFNSVADDPROPSHEETPAGE, TBBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOLDERSETTINGS, GPFIDL_DEFAULT, ILCombine, ILCreateFromPathW, ILFree, ILGetSize, IShellBrowser, IShellBrowser_Impl, IShellView, IShellView_Impl,
    IShellWindows, SHGetPathFromIDListEx, SID_STopLevelBrowser, SWC_BROWSER, ShellWindows, _SVGIO,
};
use windows::Win32::UI::WindowsAndMessaging::{HMENU, MSG, PostMessageW, WM_APP};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, PCWSTR, Ref, implement};

/// A file a "Show in folder" asked to select (boxed `PathBuf` in the LPARAM).
pub const WM_SHELL_SELECT: u32 = WM_APP + 26;

/// Looker's window as the shell sees a folder window: a browser whose view selects items.
#[implement(IDispatch, IServiceProvider, IShellBrowser, IShellView)]
struct Window {
    hwnd: isize,
    folder: Arc<Mutex<PathBuf>>,
}

/// The registration: the shell's window list and Looker's cookie in it.
pub struct Registered {
    windows: IShellWindows,
    cookie: i32,
    /// Kept alive while registered (the shell holds it too).
    _object: IDispatch,
    folder: Arc<Mutex<PathBuf>>,
}

fn pidl_variant(path: &std::path::Path) -> Option<VARIANT> {
    unsafe {
        let pidl = ILCreateFromPathW(&windows::core::HSTRING::from(path.as_os_str()));
        if pidl.is_null() {
            return None;
        }
        let v = InitVariantFromBuffer(pidl as *const _, ILGetSize(Some(pidl))).ok();
        ILFree(Some(pidl));
        v
    }
}

/// Puts Looker's window in the shell's list at `folder` (an STA: the UI thread). None when the shell refuses.
pub fn register(hwnd: HWND, folder: &std::path::Path) -> Option<Registered> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let shared = Arc::new(Mutex::new(folder.to_path_buf()));
        let object: IDispatch = Window { hwnd: hwnd.0 as isize, folder: shared.clone() }.into();
        let cookie = windows.Register(&object, hwnd.0 as i32, SWC_BROWSER).ok()?;
        let r = Registered { windows, cookie, _object: object, folder: shared };
        r.navigate(folder);
        Some(r)
    }
}

impl Registered {
    /// The explorer moved to `folder`.
    pub fn navigate(&self, folder: &std::path::Path) {
        if let Ok(mut f) = self.folder.lock() {
            *f = folder.to_path_buf();
        }
        if let Some(v) = pidl_variant(folder) {
            unsafe {
                let _ = self.windows.OnNavigate(self.cookie, &v);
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
            let _ = self.windows.Revoke(self.cookie);
        }
    }
}

impl Window_Impl {
    fn post_select(&self, path: PathBuf) {
        let ptr = Box::into_raw(Box::new(path));
        unsafe {
            if PostMessageW(Some(HWND(self.hwnd as _)), WM_SHELL_SELECT, WPARAM(0), LPARAM(ptr as isize)).is_err() {
                drop(Box::from_raw(ptr));
            }
        }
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

#[allow(non_snake_case)]
impl IServiceProvider_Impl for Window_Impl {
    /// The shell asks the window for its browser (`SID_STopLevelBrowser`, `SID_SShellBrowser`): itself.
    fn QueryService(&self, service: *const GUID, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        unsafe {
            if out.is_null() {
                return Err(E_NOINTERFACE.into());
            }
            *out = std::ptr::null_mut();
            const SID_SSHELLBROWSER: GUID = GUID::from_u128(0x000214e2_0000_0000_c000_000000000046);
            if *service != SID_STopLevelBrowser && *service != SID_SSHELLBROWSER && *service != IShellBrowser::IID {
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
    fn SelectItem(&self, item: *const ITEMIDLIST, _: u32) -> windows::core::Result<()> {
        let folder = self.folder.lock().map(|f| f.clone()).unwrap_or_default();
        unsafe {
            let parent = ILCreateFromPathW(&windows::core::HSTRING::from(folder.as_os_str()));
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
            self.post_select(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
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

    /// What `SHOpenFolderAndSelectItems` does once the folder is open, against a running Looker started with
    /// `LOOKER_SHELL_WINDOW=1` at `LOOKER_SHELL_FOLDER`: its window is found in the shell's list, and its view selects
    /// `LOOKER_SHELL_FILE` (check the screenshot).
    #[test]
    #[ignore]
    fn shell_finds_and_selects() {
        use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::{ILFindLastID, SVSI_DESELECTOTHERS, SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT, SWFO_NEEDDISPATCH};
        let folder = PathBuf::from(std::env::var_os("LOOKER_SHELL_FOLDER").unwrap());
        let file = PathBuf::from(std::env::var_os("LOOKER_SHELL_FILE").unwrap());
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).unwrap();
            let v = pidl_variant(&folder).unwrap();
            let empty = VARIANT::default();
            let mut hwnd = 0i32;
            let disp = windows.FindWindowSW(&v, &empty, SWC_BROWSER, &mut hwnd, SWFO_NEEDDISPATCH).unwrap();
            println!("found window {hwnd:#x}");
            let sp: IServiceProvider = disp.cast().unwrap();
            let sb: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).unwrap();
            let sv = sb.QueryActiveShellView().unwrap();
            let full = ILCreateFromPathW(&windows::core::HSTRING::from(file.as_os_str()));
            let child = ILFindLastID(full);
            sv.SelectItem(child, (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32).unwrap();
            ILFree(Some(full));
        }
    }
}
