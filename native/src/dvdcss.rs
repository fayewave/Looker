//! Copy-protected DVDs through a libdvdcss the user adds. Looker carries no decryption of its
//! own: Settings > Video and audio, or the dialog a protected disc brings up, takes a 64-bit `libdvdcss-2.dll`
//! the user has, copies it into the data folder (`<data dir>\dvdcss\`), and `dvd.rs` reads a protected title's
//! sectors through it (`Handle`): the drive opened by its letter, the title key found at the title set's first
//! VOB (`DVDCSS_SEEK_KEY`, as libdvdread does), every read decrypted. The VOBs' places on the disc come from its
//! UDF file system (`udf.rs`), read through the same handle. Only a disc in a drive can be decrypted (its keys
//! are on the disc), not a folder copied off one.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

/// libdvdcss's flags (dvdcss.h).
const NOFLAGS: c_int = 0;
const READ_DECRYPT: c_int = 1;
const SEEK_KEY: c_int = 2;

type Open = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Seek = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type ReadFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, c_int) -> c_int;
type ErrorFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;

/// A loaded libdvdcss.
pub struct Library {
    module: HMODULE,
    open: Open,
    close: Close,
    seek: Seek,
    read: ReadFn,
    error: ErrorFn,
    /// "1.4.3", from its `dvdcss_interface_2`, if it says.
    pub version: Option<String>,
}

// SAFETY: the module stays loaded while any Library lives; libdvdcss's calls take their own handle.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

/// The file isn't a 64-bit libdvdcss: what to tell the user.
fn load(dll: &Path) -> Result<Library, String> {
    unsafe {
        let module = match LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) {
            Ok(m) => m,
            // ERROR_BAD_EXE_FORMAT
            Err(e) if e.code().0 as u32 == 0x8007_00C1 => return Err("That's a 32-bit file. Looker needs the 64-bit libdvdcss-2.dll.".into()),
            Err(e) => return Err(format!("Windows couldn't load that file: {}", e.message())),
        };
        let sym = |name: &str| GetProcAddress(module, PCSTR(format!("{name}\0").as_ptr()));
        let (Some(open), Some(close), Some(seek), Some(read), Some(error)) = (sym("dvdcss_open"), sym("dvdcss_close"), sym("dvdcss_seek"), sym("dvdcss_read"), sym("dvdcss_error")) else {
            let _ = FreeLibrary(module);
            return Err("That file isn't libdvdcss.".into());
        };
        // A `char *` variable holding the version.
        let version = sym("dvdcss_interface_2").and_then(|p| {
            let s = *(p as *const *const c_char);
            if s.is_null() {
                return None;
            }
            let v = CStr::from_ptr(s).to_string_lossy().into_owned();
            (!v.is_empty() && v.len() < 32 && v.chars().all(|c| c.is_ascii_graphic())).then_some(v)
        });
        Ok(Library {
            module,
            open: std::mem::transmute::<_, Open>(open),
            close: std::mem::transmute::<_, Close>(close),
            seek: std::mem::transmute::<_, Seek>(seek),
            read: std::mem::transmute::<_, ReadFn>(read),
            error: std::mem::transmute::<_, ErrorFn>(error),
            version,
        })
    }
}

// --- The user's copy ---

fn folder() -> Option<PathBuf> {
    Some(crate::settings::data_dir()?.join("dvdcss"))
}

/// The copy in use: its path, and the library once loaded (`Some(None)`: it didn't load).
static CURRENT: Mutex<Option<(PathBuf, Option<Option<Arc<Library>>>)>> = Mutex::new(None);
static SCANNED: std::sync::Once = std::sync::Once::new();

/// The newest DLL in the folder (each added copy gets a name of its own, since a loaded one can't be replaced).
fn scan() {
    SCANNED.call_once(|| {
        let Some(dir) = folder() else { return };
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let mut dlls: Vec<PathBuf> = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            match p.extension().and_then(|x| x.to_str()) {
                Some(x) if x.eq_ignore_ascii_case("dll") => dlls.push(p),
                // Removed while it was loaded: gone now.
                Some("removed") => {
                    let _ = std::fs::remove_file(&p);
                }
                _ => {}
            }
        }
        dlls.sort();
        if let Some(p) = dlls.pop() {
            *CURRENT.lock().unwrap() = Some((p, None));
        }
    });
}

pub enum Added {
    No,
    /// Added and loading, with its version if it says.
    Yes(Option<String>),
    /// Added, but it doesn't load any more.
    Broken,
}

/// Whether the user has added libdvdcss (loading it the first time asked).
pub fn added() -> Added {
    scan();
    let mut cur = CURRENT.lock().unwrap();
    let Some((path, lib)) = cur.as_mut() else { return Added::No };
    match lib.get_or_insert_with(|| load(path).ok().map(Arc::new)) {
        Some(l) => Added::Yes(l.version.clone()),
        None => Added::Broken,
    }
}

/// The library to decrypt with, if the user has added one that loads.
pub fn library() -> Option<Arc<Library>> {
    added();
    CURRENT.lock().unwrap().as_ref()?.1.clone().flatten()
}

/// Copies `from` (the user's libdvdcss) into the data folder and loads it. On success it replaces any copy added
/// before.
pub fn add(from: &Path) -> Result<Option<String>, String> {
    scan();
    let dir = folder().ok_or("Looker's data folder is missing.")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't make {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let to = dir.join(format!("libdvdcss-{stamp}.dll"));
    std::fs::copy(from, &to).map_err(|e| format!("Couldn't copy the file: {e}"))?;
    let lib = match load(&to) {
        Ok(l) => Arc::new(l),
        Err(e) => {
            let _ = std::fs::remove_file(&to);
            return Err(e);
        }
    };
    let version = lib.version.clone();
    let old = CURRENT.lock().unwrap().replace((to, Some(Some(lib))));
    if let Some((p, l)) = old {
        drop(l);
        retire(&p);
    }
    Ok(version)
}

/// Forgets the added copy and deletes it (renamed aside first if it's still loaded, as a rip running holds it).
pub fn remove() {
    scan();
    if let Some((p, l)) = CURRENT.lock().unwrap().take() {
        drop(l);
        retire(&p);
    }
}

fn retire(p: &Path) {
    if std::fs::remove_file(p).is_err() {
        let _ = std::fs::rename(p, p.with_extension("removed"));
    }
}

// --- A disc ---

/// A disc opened through libdvdcss (its keys found when opened).
pub struct Handle {
    lib: Arc<Library>,
    h: *mut c_void,
}

// SAFETY: one thread uses a handle at a time (it moves with the rip).
unsafe impl Send for Handle {}

impl Handle {
    /// Opens `target`: a drive ("D:"), or a disc image's path.
    pub fn open(lib: Arc<Library>, target: &str) -> io::Result<Handle> {
        let c = CString::new(target).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad target"))?;
        let h = unsafe { (lib.open)(c.as_ptr()) };
        if h.is_null() {
            return Err(io::Error::other("libdvdcss couldn't open the disc"));
        }
        Ok(Handle { lib, h })
    }

    fn fail(&self, what: &str) -> io::Error {
        let msg = unsafe {
            let p = (self.lib.error)(self.h);
            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        };
        io::Error::other(if msg.is_empty() { format!("libdvdcss couldn't {what}") } else { format!("libdvdcss couldn't {what}: {msg}") })
    }

    fn seek(&mut self, sector: u32, flags: c_int) -> io::Result<()> {
        let s = c_int::try_from(sector).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "sector past the disc"))?;
        if unsafe { (self.lib.seek)(self.h, s, flags) } != s {
            return Err(self.fail("seek"));
        }
        Ok(())
    }

    /// Finds the title key of the title set whose VOBs start at `sector`; reads with `decrypt` use it after.
    pub fn key_at(&mut self, sector: u32) -> io::Result<()> {
        self.seek(sector, SEEK_KEY)
    }

    /// Reads whole sectors from `sector` into `buf`, decrypted with the last key found when `decrypt`.
    pub fn read(&mut self, sector: u32, buf: &mut [u8], decrypt: bool) -> io::Result<()> {
        debug_assert!(buf.len() % crate::dvd::SECTOR == 0);
        self.seek(sector, NOFLAGS)?;
        let n = (buf.len() / crate::dvd::SECTOR) as c_int;
        let got = unsafe { (self.lib.read)(self.h, buf.as_mut_ptr() as *mut c_void, n, if decrypt { READ_DECRYPT } else { NOFLAGS }) };
        if got != n {
            return Err(self.fail("read the disc"));
        }
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            (self.lib.close)(self.h);
        }
    }
}

/// Opens a test copy of libdvdcss (`LOOKER_DVDCSS`) without adding it.
#[cfg(test)]
pub fn load_for_test(dll: &Path) -> Result<Arc<Library>, String> {
    load(dll).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_other_files() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
        assert_eq!(load(&windows.join("System32").join("version.dll")).err().as_deref(), Some("That file isn't libdvdcss."));
        let wow = windows.join("SysWOW64").join("version.dll");
        if wow.exists() {
            assert!(load(&wow).err().unwrap().contains("32-bit"));
        }
    }
}
