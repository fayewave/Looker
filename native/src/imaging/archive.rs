//! Archives through libarchive (`codecs\archive.dll`, BSD): zip, 7z, RAR, tar and its compressed forms, gzip/bzip2/
//! xz/zstd on their own, cab, ISO, cpio, lha... Looker lists an archive's entries, reads the ones it wants (in the
//! archive's order: a solid 7z or RAR can only be read through), and extracts them itself rather than through
//! libarchive's disk writer, so no entry can land outside the folder asked for (`..`, absolute paths, drive letters
//! and Windows' reserved names are refused or made safe).
//!
//! One with a password: `remember` it for the archive, and everything here reads it unlocked (zips by libarchive, 7z and
//! RAR through unlock.rs). Without it the locked files are `Entry::encrypted`, or the whole list is `LOCKED`.

use std::ffi::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

use super::unlock::{self, Unlocked, Why};

const ARCHIVE_OK: c_int = 0;
const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_WARN: c_int = -20;
const AE_IFMT: u32 = 0o170000;
const AE_IFDIR: u32 = 0o040000;
const AE_IFREG: u32 = 0o100000;
const AE_IFLNK: u32 = 0o120000;

struct Lib {
    read_new: unsafe extern "C" fn() -> *mut c_void,
    support_filter_all: unsafe extern "C" fn(*mut c_void) -> c_int,
    support_format_all: unsafe extern "C" fn(*mut c_void) -> c_int,
    support_format_raw: unsafe extern "C" fn(*mut c_void) -> c_int,
    open_filename_w: unsafe extern "C" fn(*mut c_void, *const u16, usize) -> c_int,
    open2: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, ReadCb, SkipCb, *const c_void) -> c_int,
    set_seek: unsafe extern "C" fn(*mut c_void, SeekCb) -> c_int,
    add_passphrase: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    next_header: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    read_data: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> isize,
    data_skip: unsafe extern "C" fn(*mut c_void) -> c_int,
    read_free: unsafe extern "C" fn(*mut c_void) -> c_int,
    error_string: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    format_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    entry_pathname_w: unsafe extern "C" fn(*mut c_void) -> *const u16,
    entry_pathname_utf8: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    entry_size: unsafe extern "C" fn(*mut c_void) -> i64,
    entry_mtime: unsafe extern "C" fn(*mut c_void) -> i64,
    entry_filetype: unsafe extern "C" fn(*mut c_void) -> u32,
    entry_is_encrypted: unsafe extern "C" fn(*mut c_void) -> c_int,
    entry_symlink_w: unsafe extern "C" fn(*mut c_void) -> *const u16,
    entry_hardlink_w: unsafe extern "C" fn(*mut c_void) -> *const u16,
    // Writing (adding files: the archive is written anew).
    format: unsafe extern "C" fn(*mut c_void) -> c_int,
    filter_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    filter_code: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    write_new: unsafe extern "C" fn() -> *mut c_void,
    write_set_format: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    write_set_options: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    write_set_passphrase: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    write_add_filter: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    write_open_filename_w: unsafe extern "C" fn(*mut c_void, *const u16) -> c_int,
    write_header: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    write_data: unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> isize,
    write_close: unsafe extern "C" fn(*mut c_void) -> c_int,
    write_free: unsafe extern "C" fn(*mut c_void) -> c_int,
    entry_new: unsafe extern "C" fn() -> *mut c_void,
    entry_free: unsafe extern "C" fn(*mut c_void),
    entry_copy_pathname_w: unsafe extern "C" fn(*mut c_void, *const u16),
    entry_set_size: unsafe extern "C" fn(*mut c_void, i64),
    entry_set_filetype: unsafe extern "C" fn(*mut c_void, u32),
    entry_set_perm: unsafe extern "C" fn(*mut c_void, u32),
    entry_set_mtime: unsafe extern "C" fn(*mut c_void, i64, std::ffi::c_long),
}

type ReadCb = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *const c_void) -> isize;
type SkipCb = unsafe extern "C" fn(*mut c_void, *mut c_void, i64) -> i64;
type SeekCb = unsafe extern "C" fn(*mut c_void, *mut c_void, i64, c_int) -> i64;

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn lib() -> Result<&'static Lib, String> {
    LIB.get_or_init(|| unsafe {
        let dll = super::heif::codecs_dir().ok_or("no exe path")?.join("archive.dll");
        let m = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
            .map_err(|e| format!("{}: {}", dll.display(), e.message()))?;
        macro_rules! sym {
            ($name:literal) => {
                std::mem::transmute(GetProcAddress(m, PCSTR(concat!($name, "\0").as_ptr())).ok_or(concat!("archive.dll lacks ", $name))?)
            };
        }
        Ok(Lib {
            read_new: sym!("archive_read_new"),
            support_filter_all: sym!("archive_read_support_filter_all"),
            support_format_all: sym!("archive_read_support_format_all"),
            support_format_raw: sym!("archive_read_support_format_raw"),
            open_filename_w: sym!("archive_read_open_filename_w"),
            open2: sym!("archive_read_open2"),
            set_seek: sym!("archive_read_set_seek_callback"),
            add_passphrase: sym!("archive_read_add_passphrase"),
            next_header: sym!("archive_read_next_header"),
            read_data: sym!("archive_read_data"),
            data_skip: sym!("archive_read_data_skip"),
            read_free: sym!("archive_read_free"),
            error_string: sym!("archive_error_string"),
            format_name: sym!("archive_format_name"),
            entry_pathname_w: sym!("archive_entry_pathname_w"),
            entry_pathname_utf8: sym!("archive_entry_pathname_utf8"),
            entry_size: sym!("archive_entry_size"),
            entry_mtime: sym!("archive_entry_mtime"),
            entry_filetype: sym!("archive_entry_filetype"),
            entry_is_encrypted: sym!("archive_entry_is_encrypted"),
            entry_symlink_w: sym!("archive_entry_symlink_w"),
            entry_hardlink_w: sym!("archive_entry_hardlink_w"),
            format: sym!("archive_format"),
            filter_count: sym!("archive_filter_count"),
            filter_code: sym!("archive_filter_code"),
            write_new: sym!("archive_write_new"),
            write_set_format: sym!("archive_write_set_format"),
            write_set_options: sym!("archive_write_set_options"),
            write_set_passphrase: sym!("archive_write_set_passphrase"),
            write_add_filter: sym!("archive_write_add_filter"),
            write_open_filename_w: sym!("archive_write_open_filename_w"),
            write_header: sym!("archive_write_header"),
            write_data: sym!("archive_write_data"),
            write_close: sym!("archive_write_close"),
            write_free: sym!("archive_write_free"),
            entry_new: sym!("archive_entry_new"),
            entry_free: sym!("archive_entry_free"),
            entry_copy_pathname_w: sym!("archive_entry_copy_pathname_w"),
            entry_set_size: sym!("archive_entry_set_size"),
            entry_set_filetype: sym!("archive_entry_set_filetype"),
            entry_set_perm: sym!("archive_entry_set_perm"),
            entry_set_mtime: sym!("archive_entry_set_mtime"),
        })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// One entry of an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Its path inside the archive, `/`-separated, no leading `/` or `./`, no trailing `/` (a folder's too).
    pub path: String,
    pub size: i64,
    /// Unix seconds, 0 when the archive doesn't say.
    pub mtime: i64,
    pub dir: bool,
    /// Locked: it can't be read without a password.
    pub encrypted: bool,
}

impl Entry {
    /// Its name (the path's last part).
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// `list`'s error when an archive can't even be listed without its password.
pub const LOCKED: &str = "it's locked with a password";

/// What's wrong with a password that isn't the archive's.
pub const WRONG: &str = "the password isn't right";

/// The passwords given since Looker started, each for the archive at a path as it was then. Only ever in memory.
static PASSWORDS: Mutex<Vec<(PathBuf, u64, String)>> = Mutex::new(Vec::new());

/// The password given for the archive at `path`.
pub fn password(path: &Path) -> Option<String> {
    let all = PASSWORDS.lock().unwrap_or_else(|e| e.into_inner());
    let found = all.iter().rev().find(|(p, ..)| p == path)?;
    (found.1 == crate::engine::stamp(path)).then(|| found.2.clone())
}

/// The last password given for any archive: archives picked together often share one.
pub fn last_password() -> Option<String> {
    PASSWORDS.lock().unwrap_or_else(|e| e.into_inner()).last().map(|p| p.2.clone())
}

/// Everything reads the archive at `path` with this password from here on (None: without one).
pub fn remember(path: &Path, pw: Option<String>) {
    let mut all = PASSWORDS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(p, ..)| p != path);
    if let Some(pw) = pw {
        all.push((path.to_path_buf(), crate::engine::stamp(path), pw));
    }
}

/// An open archive, read front to back once.
struct Reader {
    l: &'static Lib,
    a: *mut c_void,
    /// A plain .gz/.bz2/.xz file: libarchive's raw format names its one entry "data"; this is what it's called.
    raw_name: Option<String>,
    /// What the entry `next` gave points at, when it's a link: a path inside the archive ("" when it leads outside).
    link: Option<String>,
    path: PathBuf,
    /// A zip's names in an old code page, once one is met (zipnames.rs).
    names: Option<super::zipnames::Names>,
    /// A password was given (a zip's locked files are read with it).
    key: bool,
    /// What libarchive reads in place of a 7z or RAR with a password, and how many of its entries have been met.
    unlocked: Option<Box<Unlocked>>,
    met: usize,
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.l.read_free)(self.a) };
    }
}

fn wstr(w: *const u16) -> String {
    if w.is_null() {
        return String::new();
    }
    let n = (0..).take_while(|&i| unsafe { *w.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(w, n) })
}

/// Where a link in folder `from` of the archive leads: `to` with its `.` and `..` worked out. "" when that's outside.
fn follow(from: &str, to: &str) -> String {
    let to = to.replace('\\', "/");
    if to.starts_with('/') || to.contains(':') {
        return String::new();
    }
    let mut parts: Vec<&str> = from.split('/').filter(|p| !p.is_empty()).collect();
    for p in to.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return String::new();
                }
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

impl Reader {
    fn open(path: &Path) -> Result<Reader, String> {
        Reader::open_with(path, password(path).as_deref())
    }

    fn open_with(path: &Path, pw: Option<&str>) -> Result<Reader, String> {
        let l = lib()?;
        let unlocked = match pw {
            Some(pw) => unlock::open(path, Some(pw)).map_err(|e| match e {
                Why::Locked => LOCKED.to_string(),
                Why::Wrong => WRONG.to_string(),
                Why::Other(e) => e,
            })?,
            None => None,
        };
        let a = unsafe { (l.read_new)() };
        if a.is_null() {
            return Err("archive_read_new failed".into());
        }
        let mut r = Reader { l, a, raw_name: None, link: None, path: path.to_path_buf(), names: None, key: pw.is_some(), unlocked: unlocked.map(Box::new), met: 0 };
        unsafe {
            (l.support_filter_all)(a);
            (l.support_format_all)(a);
            // Last resort, for a single compressed file (photo.jpg.gz): its one entry.
            (l.support_format_raw)(a);
        }
        // (As UTF-8, and as older programs wrote it: in the PC's own code pages.)
        for pw in pw.map(spellings).unwrap_or_default() {
            unsafe { (l.add_passphrase)(a, pw.as_ptr()) };
        }
        let opened = if let Some(u) = r.unlocked.as_mut() {
            let me: *mut Unlocked = &mut **u;
            unsafe {
                (l.set_seek)(a, Unlocked::seek_cb);
                (l.open2)(a, me as *mut c_void, std::ptr::null(), Unlocked::read_cb, Unlocked::skip_cb, std::ptr::null())
            }
        } else {
            let w: Vec<u16> = path.as_os_str().encode_wide_nul();
            unsafe { (l.open_filename_w)(a, w.as_ptr(), 1 << 16) }
        };
        if opened != ARCHIVE_OK {
            return Err(r.error());
        }
        // The raw format's entry is named after the file, its compression's extension dropped.
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("data").to_string();
        r.raw_name = Some(stem);
        Ok(r)
    }

    fn error(&self) -> String {
        let e = cstr(unsafe { (self.l.error_string)(self.a) });
        if e.is_empty() { "the archive couldn't be read".into() } else { e }
    }

    /// Whether the file is read as is, as one entry, and isn't even compressed: it's no archive at all. (libarchive's raw
    /// format takes anything: a web page saved as "photos.zip" was an archive of one file, "photos".)
    fn no_archive(&self) -> bool {
        let raw = cstr(unsafe { (self.l.format_name)(self.a) }) == "raw";
        raw && !(0..unsafe { (self.l.filter_count)(self.a) }).any(|i| unsafe { (self.l.filter_code)(self.a, i) } != 0)
    }

    /// `name` as it should read: archives needn't say how their names are written (zipnames.rs).
    fn mended(&mut self, name: String) -> String {
        let zip = unsafe { (self.l.format)(self.a) } & 0xFF0000 == 0x50000;
        let path = &self.path;
        super::zipnames::mend(&name, || zip.then(|| super::zipnames::Names::of(path)), &mut self.names).unwrap_or(name)
    }

    /// The next entry, or None at the end.
    fn next(&mut self) -> Result<Option<Entry>, String> {
        let mut e: *mut c_void = std::ptr::null_mut();
        let r = unsafe { (self.l.next_header)(self.a, &mut e) };
        if r == ARCHIVE_EOF {
            return Ok(None);
        }
        if (r != ARCHIVE_OK && r != ARCHIVE_WARN) || e.is_null() {
            return Err(self.error());
        }
        self.met += 1;
        if self.no_archive() {
            return Err("it isn't an archive, or it's damaged".into());
        }
        let raw = cstr(unsafe { (self.l.format_name)(self.a) }) == "raw";
        let w = unsafe { (self.l.entry_pathname_w)(e) };
        let path = if !w.is_null() {
            wstr(w)
        } else {
            cstr(unsafe { (self.l.entry_pathname_utf8)(e) })
        };
        let mut path = self.mended(path);
        if raw {
            path = self.raw_name.clone().unwrap_or(path);
        }
        let kind = unsafe { (self.l.entry_filetype)(e) } & AE_IFMT;
        let path = path.replace('\\', "/");
        let dir = kind == AE_IFDIR || path.ends_with('/');
        let path = path.trim_start_matches("./").trim_start_matches('/').trim_end_matches('/').to_string();
        // A hard link names a path in the archive, a symbolic one a path from its own folder.
        let hard = wstr(unsafe { (self.l.entry_hardlink_w)(e) });
        self.link = if !hard.is_empty() {
            Some(follow("", self.mended(hard).trim_start_matches('/')))
        } else if kind == AE_IFLNK {
            let to = self.mended(wstr(unsafe { (self.l.entry_symlink_w)(e) }));
            Some(follow(path.rsplit_once('/').map_or("", |(d, _)| d), &to))
        } else {
            None
        };
        Ok(Some(Entry {
            path,
            size: unsafe { (self.l.entry_size)(e) }.max(0),
            mtime: unsafe { (self.l.entry_mtime)(e) },
            dir: dir || (kind != AE_IFREG && kind != AE_IFLNK && kind != 0 && !raw),
            encrypted: unsafe { (self.l.entry_is_encrypted)(e) } > 0 && (self.unlocked.is_some() || !self.key),
        }))
    }

    /// The current entry's data, in pieces handed to `f` (false stops early).
    fn data(&mut self, f: &mut dyn FnMut(&[u8]) -> Result<bool, String>) -> Result<(), String> {
        let mut buf = vec![0u8; 1 << 18];
        let sum = self.unlocked.as_ref().and_then(|u| u.sums.get(self.met.wrapping_sub(1))).and_then(|s| s.as_ref());
        let mut crc = flate2::Crc::new();
        loop {
            let n = unsafe { (self.l.read_data)(self.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n < 0 {
                let why = self.error();
                let unsure = self.unlocked.as_ref().and_then(|u| u.unsure.get(self.met.wrapping_sub(1))) == Some(&true);
                return Err(if unsure && !why.contains("nsupported") { "it has a different password, or it's damaged".into() } else { why });
            }
            if sum.is_some() {
                crc.update(&buf[..n as usize]);
            }
            if n == 0 && sum.is_some_and(|s| !s.fits(crc.sum())) {
                return Err("it's damaged".into());
            }
            if n == 0 || !f(&buf[..n as usize])? {
                return Ok(());
            }
        }
    }

    fn skip(&mut self) {
        unsafe { (self.l.data_skip)(self.a) };
    }
}

/// `pw` as the bytes a zip's program may have made of it.
fn spellings(pw: &str) -> Vec<std::ffi::CString> {
    use windows::Win32::Globalization::{CP_ACP, CP_OEMCP, WideCharToMultiByte};
    let mut out: Vec<Vec<u8>> = vec![pw.as_bytes().to_vec()];
    let w: Vec<u16> = pw.encode_utf16().collect();
    for page in [CP_ACP, CP_OEMCP] {
        let mut b = vec![0u8; w.len() * 4];
        let n = unsafe { WideCharToMultiByte(page, 0, &w, Some(&mut b), None, None) };
        b.truncate(n.max(0) as usize);
        if !b.is_empty() && !out.contains(&b) {
            out.push(b);
        }
    }
    out.into_iter().filter_map(|b| std::ffi::CString::new(b).ok()).collect()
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

/// What's in an archive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Why the rest couldn't be read, when it's damaged part way (a download cut short): `entries` are those before.
    pub damaged: Option<String>,
}

/// Every entry of the archive at `path`, with the folders its files imply added (zips often list none), in the
/// archive's order.
pub fn list(path: &Path) -> Result<Listing, String> {
    list_with(path, password(path).as_deref()).map_err(|e| {
        // libarchive's own words for it differ by format.
        if password(path).is_none() && matches!(unlock::open(path, None), Err(Why::Locked)) { LOCKED.into() } else { e }
    })
}

/// Whether `pw` is the password of the archive at `path`: its first locked file is read with it (the smallest, in a zip,
/// which needn't be read in order), at most this much of it.
pub fn try_password(path: &Path, pw: &str) -> Result<bool, String> {
    const ENOUGH: u64 = 256 << 20;
    if pw.is_empty() {
        return Ok(false);
    }
    // (Files that aren't locked say nothing about it. With the names locked too, all are.)
    let target = match list_with(path, None) {
        Ok(l) => {
            let mut locked = l.entries.into_iter().filter(|e| e.encrypted && e.size > 0);
            match if is_zip(path) { locked.min_by_key(|e| e.size) } else { locked.next() } {
                Some(e) => Some(e.path),
                None => return Ok(true),
            }
        }
        Err(_) => None,
    };
    let mut r = match Reader::open_with(path, Some(pw)) {
        Ok(r) => r,
        Err(e) if e == WRONG => return Ok(false),
        Err(e) => return Err(e),
    };
    loop {
        let e = match r.next() {
            Ok(Some(e)) => e,
            Ok(None) => return Ok(true),
            Err(e) => return Err(e),
        };
        if !target.as_ref().map_or(!e.dir && e.size > 0, |t| *t == e.path) {
            r.skip();
            continue;
        }
        if e.encrypted {
            return Ok(false);
        }
        let mut n = 0u64;
        let read = r.data(&mut |b| {
            n += b.len() as u64;
            Ok(n < ENOUGH)
        });
        return match read {
            Err(e) if e.contains("nsupported") => Err(e),
            r => Ok(r.is_ok()),
        };
    }
}

pub fn is_zip(path: &Path) -> bool {
    let mut b = [0u8; 2];
    std::fs::File::open(path).is_ok_and(|mut f| std::io::Read::read_exact(&mut f, &mut b).is_ok()) && &b == b"PK"
}

fn list_with(path: &Path, pw: Option<&str>) -> Result<Listing, String> {
    let mut r = Reader::open_with(path, pw)?;
    let mut out: Vec<Entry> = Vec::new();
    let mut damaged = None;
    let mut seen = std::collections::HashSet::new();
    loop {
        let e = match r.next() {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(why) if out.is_empty() => return Err(why),
            Err(why) => {
                damaged = Some(why);
                break;
            }
        };
        r.skip();
        if e.path.is_empty() || !seen.insert(e.path.clone()) {
            continue;
        }
        // The folders above it.
        let mut at = 0;
        while let Some(i) = e.path[at..].find('/') {
            let d = &e.path[..at + i];
            if seen.insert(d.to_string()) {
                out.push(Entry { path: d.to_string(), size: 0, mtime: e.mtime, dir: true, encrypted: false });
            }
            at += i + 1;
        }
        out.push(e);
    }
    Ok(Listing { entries: out, damaged })
}

/// Reads the files `want` picks, in the archive's order, handing each to `f` with its bytes (up to `max` bytes; a
/// larger one is passed over). `f` returns false to stop.
pub fn read_files(path: &Path, max: i64, want: &dyn Fn(&Entry) -> bool, f: &mut dyn FnMut(&Entry, Vec<u8>) -> bool) -> Result<(), String> {
    let mut r = Reader::open(path)?;
    while let Some(e) = r.next()? {
        if e.dir || e.encrypted || !want(&e) || e.size > max {
            r.skip();
            continue;
        }
        let mut bytes = Vec::with_capacity(e.size.max(0) as usize);
        let res = r.data(&mut |b| {
            bytes.extend_from_slice(b);
            Ok((bytes.len() as i64) <= max)
        });
        if res.is_err() || bytes.len() as i64 > max {
            continue; // a damaged or too-large entry: the rest may still read
        }
        if !f(&e, bytes) {
            break;
        }
    }
    Ok(())
}

/// A safe place under `dest` for the archive path `p` with `strip` taken off its front: each part kept only if it's
/// an ordinary name (no `..`, no drive or root, no device names like CON or NUL; characters Windows refuses become
/// `_`). None when nothing is left.
pub fn safe_target(dest: &Path, p: &str, strip: &str) -> Option<PathBuf> {
    let rel = p.strip_prefix(strip).unwrap_or(p).trim_start_matches('/');
    let mut out = dest.to_path_buf();
    let mut any = false;
    for part in rel.split('/') {
        let part = part.trim_end_matches(['.', ' ']);
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        let mut clean: String = part.chars().map(|c| if c < ' ' || "<>:\"|?*\\".contains(c) { '_' } else { c }).collect();
        let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            clean.insert(0, '_');
        }
        out.push(clean);
        any = true;
    }
    any.then_some(out)
}

/// What an extraction did.
#[derive(Default, Debug)]
pub struct Extracted {
    pub files: usize,
    pub skipped_encrypted: usize,
    pub failed: usize,
    /// Why the first of the failed ones did.
    pub why: Option<String>,
    /// It ended before the last file, and why: the disk is full, or the rest of the archive can't be read.
    pub ended: Option<String>,
    /// The first of those: another archive won't fit either.
    pub full: bool,
}

/// There's no room left on the disk (or the user's share of it).
fn disk_full(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(112 | 39 | 1295))
}

/// Extracts the entries `pick` chooses into `dest`, each at its path with `strip` (a folder prefix, or "") taken off
/// the front. An existing file of the same name isn't overwritten: the new one gets " (2)" and so on. `progress` is
/// told the bytes written so far and each file's name; returning false from it stops. The files of a downloaded archive
/// are marked as downloaded too (`mark.rs`).
pub fn extract(path: &Path, dest: &Path, strip: &str, pick: &dyn Fn(&Entry) -> bool, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<Extracted, String> {
    let mut r = Reader::open(path)?;
    let mut done = Extracted::default();
    let mut written = 0u64;
    // Links come out as copies of the files they point at, once all are there.
    let mut links: Vec<(PathBuf, String)> = Vec::new();
    let mut made: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    let mut stop = false;
    let zone = crate::mark::of(path);
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut any = false;
    loop {
        let e = match r.next() {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(why) if !any => return Err(why),
            Err(why) => {
                done.ended = Some(format!("the rest is damaged ({why})"));
                break;
            }
        };
        any = true;
        if !pick(&e) {
            r.skip();
            continue;
        }
        let Some(target) = safe_target(dest, &e.path, strip) else {
            r.skip();
            continue;
        };
        if e.dir {
            let _ = std::fs::create_dir_all(&target);
            r.skip();
            continue;
        }
        if let Some(to) = r.link.take() {
            links.push((target, to));
            r.skip();
            continue;
        }
        if e.encrypted {
            done.skipped_encrypted += 1;
            r.skip();
            continue;
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let target = unique(&target);
        let mut file = match std::fs::File::create(&target) {
            Ok(f) => f,
            Err(err) => {
                if disk_full(&err) {
                    done.full = true;
                    break;
                }
                done.failed += 1;
                done.why.get_or_insert(format!("{}: {err}", e.name()));
                r.skip();
                continue;
            }
        };
        let name = e.name().to_string();
        let mut full = false;
        let res = r.data(&mut |b| {
            use std::io::Write;
            file.write_all(b).map_err(|e| {
                full = disk_full(&e);
                e.to_string()
            })?;
            written += b.len() as u64;
            if !progress(written, &name) {
                stop = true;
                return Ok(false);
            }
            Ok(true)
        });
        if res.is_err() || stop {
            // (Stopped part way: a cut-off file would pass for the whole one.)
            drop(file);
            let _ = std::fs::remove_file(&target);
            if let Err(err) = res {
                if full {
                    done.full = true;
                    break;
                }
                done.failed += 1;
                done.why.get_or_insert(format!("{name}: {err}"));
            }
        } else {
            if let Some(z) = zone {
                crate::mark::set(&target, z);
            }
            if e.mtime > 0 {
                // (A damaged one can be past any date.)
                if let Some(t) = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(e.mtime as u64)) {
                    let _ = file.set_modified(t);
                }
            }
            done.files += 1;
            made.insert(e.path, target);
        }
        if stop {
            break;
        }
    }
    if done.full {
        // (The rest aren't in `failed`: how many they are isn't known without reading on.)
        done.ended = Some("the disk is full".into());
    }
    // Again while some are found: a link can point at another.
    while !stop && !done.full && !links.is_empty() {
        let before = links.len();
        links.retain(|(at, to)| {
            let Some(from) = made.get(to) else { return true };
            if let Some(parent) = at.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let at = unique(at);
            match std::fs::copy(from, &at) {
                Ok(_) => done.files += 1,
                Err(err) => {
                    done.failed += 1;
                    done.why.get_or_insert(format!("{}: {err}", at.file_name().unwrap_or_default().to_string_lossy()));
                }
            }
            false
        });
        if links.len() == before {
            // To a folder, or to something that isn't here.
            done.failed += before;
            done.why.get_or_insert(format!("{}: it's a link to something that wasn't extracted", links[0].0.file_name().unwrap_or_default().to_string_lossy()));
            break;
        }
    }
    Ok(done)
}

/// Whether WIC decodes the picture `path` (by name) from memory: what an archive's thumbnail and its rows'
/// thumbnails can show.
pub fn is_picture(path: &str) -> bool {
    use crate::format::Format;
    let ext = Path::new(path).extension().and_then(|e| e.to_str());
    matches!(crate::format::from_extension(ext), Format::Jpeg | Format::Png | Format::Gif | Format::Bmp | Format::Tiff | Format::Webp | Format::JpegXr | Format::Ico)
}

/// The decode pool's still for an archive: its first picture (by the archive's order, up to 64 MB), so a zip of
/// photos or a comic book shows its first page. An archive with none is declined (its type's icon shows).
pub fn still(f: &windows::Win32::Graphics::Imaging::IWICImagingFactory, path: &Path, box_w: u32, box_h: u32) -> Result<super::Decoded, String> {
    let mut found = None;
    read_files(path, 64 << 20, &|e| is_picture(&e.path) && !e.name().starts_with('.'), &mut |_, bytes| {
        found = Some(bytes);
        false
    })?;
    let bytes = found.ok_or("no picture inside")?;
    let mut d = super::wic::decode(f, super::wic::Source::Memory(&bytes), box_w, box_h).map_err(|e| e.message().to_string())?;
    d.taken = None;
    Ok(d)
}

/// The format a rewrite writes, for an archive read as `code` (libarchive's ARCHIVE_FORMAT_*): zip, 7z, tar (any
/// kind, written as POSIX pax) and cpio. None for what libarchive reads but can't write (RAR, CAB, LHA, ISO...).
fn writable(code: c_int) -> Option<c_int> {
    match code & 0xFF0000 {
        0x50000 => Some(0x50000),        // zip
        0xE0000 => Some(0xE0000),        // 7z
        0x30000 => Some(0x30003),        // tar -> pax restricted
        0x10000 => Some(0x10001),        // cpio -> POSIX odc
        _ => None,
    }
}

/// The zip being written by `w` has its files locked with `pw` (AES-256). An error when they wouldn't be: never on without.
fn lock_with(l: &Lib, w: *mut c_void, pw: &str) -> Result<(), String> {
    const CANT: &str = "it can't be locked with that password";
    let pw = std::ffi::CString::new(pw).ok().filter(|p| !p.is_empty()).ok_or(CANT)?;
    let ok = unsafe { (l.write_set_options)(w, c"zip:encryption=aes256".as_ptr()) == ARCHIVE_OK && (l.write_set_passphrase)(w, pw.as_ptr()) == ARCHIVE_OK };
    ok.then_some(()).ok_or_else(|| CANT.into())
}

/// Whether files can be added to the archive at `path`: its format is one libarchive writes, and if it has a password
/// it's a zip (the only kind written with one).
pub fn can_add(path: &Path) -> Result<(), String> {
    let r = Reader::open_with(path, None)?;
    let mut e: *mut c_void = std::ptr::null_mut();
    let first = unsafe { (r.l.next_header)(r.a, &mut e) };
    if (password(path).is_some() || (first == ARCHIVE_OK && unsafe { (r.l.entry_is_encrypted)(e) } > 0)) && !is_zip(path) {
        return Err("files can't be added to an archive with a password".into());
    }
    if first != ARCHIVE_OK && first != ARCHIVE_WARN && first != ARCHIVE_EOF {
        return Err(r.error());
    }
    let code = unsafe { (r.l.format)(r.a) };
    let raw = cstr(unsafe { (r.l.format_name)(r.a) }) == "raw";
    if raw {
        return Err("files can't be added to this kind of archive".into());
    }
    if writable(code).is_none() {
        let name = cstr(unsafe { (r.l.format_name)(r.a) });
        return Err(format!("files can't be added to {} archive", if name.is_empty() { "this kind of".into() } else { format!("a {name}") }));
    }
    Ok(())
}

/// Adds `files` (folders with all inside) to the archive at `path`, in its folder `dir` ("" its top): the archive is
/// written anew beside it in the same format and compression, every entry copied across except those the new files
/// replace, then put in its place. With `pw`, a zip's password, all of it is locked with that. Returns how many files
/// went in.
pub fn add(path: &Path, files: &[PathBuf], dir: &str, pw: Option<&str>, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<usize, String> {
    let tmp = unfinished(path);
    let r = add_as(path, &tmp, files, dir, pw, progress);
    if r.is_err() {
        discard(&tmp); // (once libarchive has let go of it)
    }
    let added = r?;
    // In its place (MoveFileEx replaces): the old one is gone only once the new one is whole.
    put_in_place(&tmp, path)?;
    Ok(added)
}

/// `add`'s work: the archive with the files in it, written as `tmp`.
fn add_as(path: &Path, tmp: &Path, files: &[PathBuf], dir: &str, pw: Option<&str>, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<usize, String> {
    // What goes in, and where: each file at dir/name, a folder's files under dir/folder/...
    let mut w = Walk::default();
    w.all(dir.trim_matches('/'), files);
    // (A folder that can't be read stops it before anything is changed. Links are counted beforehand: `measure`.)
    if let Some((p, why)) = w.left.first() {
        return Err(format!("{}: {why}", p.display()));
    }
    // (A folder can have the archive itself in it.)
    let items: Vec<_> = w.items.into_iter().filter(|(_, p)| !crate::explorer::same_path(p, path)).collect();
    if items.is_empty() {
        return Err("it can't be added to itself".into());
    }
    // (Windows takes "Photo.jpg" and "photo.JPG" for one file: so does this.)
    let replaced: std::collections::HashSet<String> = items.iter().map(|(a, _)| a.to_lowercase()).collect();

    let l = lib()?;
    // (Without a password its locked files stop it: the new archive's wouldn't be locked.)
    let mut r = Reader::open_with(path, pw)?;
    let w = unsafe { (l.write_new)() };
    if w.is_null() {
        return Err("archive_write_new failed".into());
    }
    struct W(&'static Lib, *mut c_void);
    impl Drop for W {
        fn drop(&mut self) {
            unsafe { (self.0.write_free)(self.1) };
        }
    }
    let w = W(l, w);
    let werr = |w: &W| {
        let e = cstr(unsafe { (l.error_string)(w.1) });
        if e.is_empty() { "the archive couldn't be written".to_string() } else { e }
    };
    let mut opened = false;
    let written = 0u64;
    let mut buf = vec![0u8; 1 << 18];
    loop {
        let mut e: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { (l.next_header)(r.a, &mut e) };
        if rc == ARCHIVE_EOF && opened {
            break;
        }
        if !opened {
            // The format and compression are known once the first header is read (an empty archive: none).
            let code = unsafe { (l.format)(r.a) };
            let raw = cstr(unsafe { (l.format_name)(r.a) }) == "raw";
            let Some(fmt) = writable(code).filter(|_| !raw) else {
                return Err(format!("files can't be added to a {} archive", cstr(unsafe { (l.format_name)(r.a) })));
            };
            if unsafe { (l.write_set_format)(w.1, fmt) } != ARCHIVE_OK {
                return Err(werr(&w));
            }
            if fmt == 0x50000 {
                unsafe { (l.write_set_options)(w.1, c"zip:hdrcharset=UTF-8".as_ptr()) };
            }
            match pw {
                Some(pw) if fmt == 0x50000 => lock_with(l, w.1, pw)?,
                Some(_) => return Err("files can't be added to this kind of archive with a password".into()),
                None => {}
            }
            let n = unsafe { (l.filter_count)(r.a) };
            for i in 0..n {
                let f = unsafe { (l.filter_code)(r.a, i) };
                if f != 0 {
                    unsafe { (l.write_add_filter)(w.1, f) };
                }
            }
            let t: Vec<u16> = tmp.as_os_str().encode_wide_nul();
            if unsafe { (l.write_open_filename_w)(w.1, t.as_ptr()) } != ARCHIVE_OK {
                return Err(werr(&w));
            }
            opened = true;
            if rc == ARCHIVE_EOF {
                break;
            }
        }
        if (rc != ARCHIVE_OK && rc != ARCHIVE_WARN) || e.is_null() {
            return Err(r.error());
        }
        let locked = unsafe { (l.entry_is_encrypted)(e) } > 0;
        if locked && pw.is_none() {
            return Err("it has encrypted files, which Looker can't copy across".into());
        }
        // (Written anew, all of them are locked: not something to do to files that weren't.)
        if pw.is_some() && !locked && unsafe { (l.entry_filetype)(e) } & AE_IFMT != AE_IFDIR && unsafe { (l.entry_size)(e) } > 0 {
            return Err("only some of its files have a password".into());
        }
        // Its path as the listing names it: replaced ones are left out.
        let w16 = unsafe { (l.entry_pathname_w)(e) };
        let p = if w16.is_null() {
            cstr(unsafe { (l.entry_pathname_utf8)(e) })
        } else {
            let n = (0..).take_while(|&i| unsafe { *w16.add(i) } != 0).count();
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(w16, n) })
        };
        // (One in an old code page is written on as it reads.)
        let mended = r.mended(p.clone());
        if mended != p {
            let w16 = std::ffi::OsStr::new(&mended).encode_wide_nul();
            unsafe { (l.entry_copy_pathname_w)(e, w16.as_ptr()) };
        }
        let key = mended.replace('\\', "/");
        let key = key.trim_start_matches("./").trim_matches('/');
        // (Heard about here too: copying a large archive across takes a while, and can be stopped.)
        if !progress(written, key) {
            return Err("cancelled".into());
        }
        if replaced.contains(&key.to_lowercase()) {
            unsafe { (l.data_skip)(r.a) };
            continue;
        }
        if unsafe { (l.write_header)(w.1, e) } < ARCHIVE_WARN {
            return Err(werr(&w));
        }
        loop {
            let n = unsafe { (l.read_data)(r.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n < 0 {
                return Err(r.error());
            }
            if n == 0 {
                break;
            }
            if unsafe { (l.write_data)(w.1, buf.as_ptr() as *const c_void, n as usize) } < 0 {
                return Err(werr(&w));
            }
            if !progress(written, key) {
                return Err("cancelled".into());
            }
        }
    }
    drop(r);
    let added = match write_items(l, w.1, &items, &mut buf, written, None, progress) {
        Ok(n) => n,
        Err(e) => {
            return Err(if e.is_empty() { werr(&w) } else { e });
        }
    };
    if unsafe { (l.write_close)(w.1) } != ARCHIVE_OK {
        return Err(werr(&w));
    }
    Ok(added)
}

/// Each `(path inside, file on disk)` of `items` written into the open archive `w` (folders as folder entries, files
/// with their bytes), counting on from `written` bytes for `progress`. Returns how many files went in; an error is
/// libarchive's for "" (the caller reads it from `w`), "cancelled", or a file that couldn't be read. With `left`, one that
/// can't be opened (another app has it locked) goes there instead, and the rest go on.
fn write_items(l: &Lib, w: *mut c_void, items: &[(String, PathBuf)], buf: &mut [u8], mut written: u64, mut left: Option<&mut Vec<Left>>, progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<usize, String> {
    let mut added = 0;
    for (at, src) in items {
        // Opened before it's named in the archive, where it can't be taken back.
        let opened = std::fs::metadata(src).and_then(|m| Ok((if m.is_dir() { None } else { Some(std::fs::File::open(src)?) }, m)));
        let (file, meta) = match opened {
            Ok(x) => x,
            Err(err) => match left.as_deref_mut() {
                Some(left) => {
                    left.push((src.clone(), err.to_string()));
                    continue;
                }
                None => return Err(format!("{}: {err}", src.display())),
            },
        };
        let e = unsafe { (l.entry_new)() };
        let pw: Vec<u16> = std::ffi::OsStr::new(at).encode_wide_nul();
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        unsafe {
            (l.entry_copy_pathname_w)(e, pw.as_ptr());
            (l.entry_set_mtime)(e, mtime, 0);
            if meta.is_dir() {
                (l.entry_set_filetype)(e, AE_IFDIR);
                (l.entry_set_perm)(e, 0o755);
                (l.entry_set_size)(e, 0);
            } else {
                (l.entry_set_filetype)(e, AE_IFREG);
                (l.entry_set_perm)(e, 0o644);
                (l.entry_set_size)(e, meta.len() as i64);
            }
        }
        let ok = unsafe { (l.write_header)(w, e) } >= ARCHIVE_WARN;
        unsafe { (l.entry_free)(e) };
        if !ok {
            return Err(String::new());
        }
        let Some(mut f) = file else { continue };
        use std::io::Read;
        let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        loop {
            let n = f.read(buf).map_err(|err| format!("{}: {err}", src.display()))?;
            if n == 0 {
                break;
            }
            if unsafe { (l.write_data)(w, buf.as_ptr() as *const c_void, n) } < 0 {
                return Err(String::new());
            }
            written += n as u64;
            if !progress(written, &name) {
                return Err("cancelled".into());
            }
        }
        added += 1;
    }
    Ok(added)
}

/// Renames the finished `tmp` to `to` (replacing it), retrying for a moment while something holds the new file
/// (Defender scans a freshly written archive: "being used by another process"); on failure `tmp` is removed.
fn put_in_place(tmp: &Path, to: &Path) -> Result<(), String> {
    patiently(|| std::fs::rename(tmp, to)).map_err(|e| {
        discard(tmp);
        format!("{}: {e}", to.display())
    })
}

/// An unfinished archive nobody wants any more.
fn discard(tmp: &Path) {
    let _ = patiently(|| std::fs::remove_file(tmp));
}

/// `f`, tried again for two seconds while another program has the file (Defender, a sync app): a sharing violation, or
/// access denied, which is what a rename over an open file gives.
fn patiently(f: impl Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match f() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && tries < 40 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// What `add` writes the archive at `path` anew as, until it's whole.
pub fn unfinished(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.looker-new", path.extension().and_then(|e| e.to_str()).unwrap_or("")))
}

/// Something that didn't go into an archive, and why.
pub type Left = (PathBuf, String);

/// Files and folders on their way into an archive.
#[derive(Default)]
struct Walk {
    /// Each one's path in the archive, and on the disk.
    items: Vec<(String, PathBuf)>,
    bytes: u64,
    /// Folders that can't be read.
    left: Vec<Left>,
    /// Junctions and symbolic links: they aren't followed (one can lead back to a folder it's in).
    links: Vec<PathBuf>,
}

impl Walk {
    /// Each of `files` in the archive's folder `base`, with all inside. Two of the same name (from different folders)
    /// can't share a path in it: the second is "name (2)".
    fn all(&mut self, base: &str, files: &[PathBuf]) {
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        for f in files {
            let name = f.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
            let mut free = name.clone();
            let mut n = 2;
            while !taken.insert(free.to_lowercase()) {
                let p = Path::new(&name);
                free = match (p.file_stem(), p.extension()) {
                    (Some(s), Some(x)) if !f.is_dir() => format!("{} ({n}).{}", s.to_string_lossy(), x.to_string_lossy()),
                    _ => format!("{name} ({n})"),
                };
                n += 1;
            }
            self.one(if base.is_empty() { free } else { format!("{base}/{free}") }, f);
        }
    }

    fn one(&mut self, at: String, p: &Path) {
        let meta = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) => return self.left.push((p.to_path_buf(), e.to_string())),
        };
        if meta.file_type().is_symlink() {
            self.links.push(p.to_path_buf());
        } else if meta.is_dir() {
            self.items.push((at.clone(), p.to_path_buf()));
            match std::fs::read_dir(p) {
                Ok(rd) => {
                    let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                    kids.sort();
                    for k in kids {
                        let name = k.file_name().unwrap_or_default().to_string_lossy();
                        self.one(format!("{at}/{name}"), &k);
                    }
                }
                Err(e) => self.left.push((p.to_path_buf(), e.to_string())),
            }
        } else {
            self.bytes += meta.len();
            self.items.push((at, p.to_path_buf()));
        }
    }
}

/// How many bytes adding `files` (folders with all inside) reads, and how many links among them are left out.
pub fn measure(files: &[PathBuf]) -> (u64, usize) {
    let mut w = Walk::default();
    w.all("", files);
    (w.bytes, w.links.len())
}

/// What `create` writes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NewKind {
    /// Deflate, names in UTF-8: what Windows' own zip folders and every other tool read.
    Zip,
    /// LZMA2.
    SevenZip,
}

impl NewKind {
    pub fn ext(self) -> &'static str {
        match self {
            NewKind::Zip => "zip",
            NewKind::SevenZip => "7z",
        }
    }
}

/// A new archive with nothing in it, at `dest` (in place of a file there), for `add` to fill.
pub fn create_empty(dest: &Path, kind: NewKind) -> Result<(), String> {
    // A ZIP's end record; a 7z's signature, version 0.4 and a header of no length, with its checksum.
    let bytes: &[u8] = match kind {
        NewKind::Zip => b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        NewKind::SevenZip => b"7z\xBC\xAF\x27\x1C\0\x04\x8D\x9B\xD5\x0F\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
    };
    let tmp = unfinished(dest);
    std::fs::write(&tmp, bytes).map_err(|e| {
        discard(&tmp);
        e.to_string()
    })?;
    put_in_place(&tmp, dest)
}

/// `files` and `folders` (each folder with all inside, links not followed: junctions and symbolic links are left
/// out) as each one's name and below, in a new archive written to `dest` (written beside it first, then named, so
/// a cancelled or failed one leaves nothing behind). `total` is set to the bytes to read before any are; `progress`
/// hears the bytes read and each file's name, and stops it by returning false. Returns how many files went in, and
/// what couldn't be read or is a link, with why. With `pw` its files are locked with that password (a ZIP's only).
pub fn create(dest: &Path, files: &[PathBuf], kind: NewKind, pw: Option<&str>, total: &mut dyn FnMut(u64), progress: &mut dyn FnMut(u64, &str) -> bool) -> Result<(usize, Vec<Left>), String> {
    let mut walked = Walk::default();
    walked.all("", files);
    let (items, mut left) = (walked.items, walked.left);
    left.extend(walked.links.into_iter().map(|p| (p, "it's a link to somewhere else".to_string())));
    if items.is_empty() {
        return Err(left.first().map_or("there's nothing to compress".into(), |(_, why)| why.clone()));
    }
    total(walked.bytes);
    let l = lib()?;
    let tmp = dest.with_extension(format!("{}.looker-new", kind.ext()));
    let w = unsafe { (l.write_new)() };
    if w.is_null() {
        return Err("archive_write_new failed".into());
    }
    struct W(&'static Lib, *mut c_void);
    impl Drop for W {
        fn drop(&mut self) {
            unsafe { (self.0.write_free)(self.1) };
        }
    }
    let w = W(l, w);
    let werr = |w: &W| {
        let e = cstr(unsafe { (l.error_string)(w.1) });
        if e.is_empty() { "the archive couldn't be written".to_string() } else { e }
    };
    let (format, options) = match kind {
        NewKind::Zip => (0x50000, "zip:compression=deflate,zip:hdrcharset=UTF-8\0"),
        NewKind::SevenZip => (0xE0000, "7zip:compression=lzma2\0"),
    };
    unsafe {
        if (l.write_set_format)(w.1, format) != ARCHIVE_OK {
            return Err(werr(&w));
        }
        // Options a build doesn't know are only a warning (the defaults are fine too).
        (l.write_set_options)(w.1, options.as_ptr() as *const c_char);
        match pw {
            Some(pw) if kind == NewKind::Zip => lock_with(l, w.1, pw)?,
            Some(_) => return Err("only a ZIP can have a password".into()),
            None => {}
        }
        let t: Vec<u16> = tmp.as_os_str().encode_wide_nul();
        if (l.write_open_filename_w)(w.1, t.as_ptr()) != ARCHIVE_OK {
            return Err(werr(&w));
        }
    }
    let mut buf = vec![0u8; 1 << 18];
    let added = write_items(l, w.1, &items, &mut buf, 0, Some(&mut left), progress);
    let added = match added {
        // (Not one of them could be read.)
        Ok(0) if !left.is_empty() && !items.iter().any(|(_, p)| p.is_dir()) => Err(left[0].1.clone()),
        Err(e) if e.is_empty() => Err(werr(&w)),
        r => r,
    };
    let added = match added {
        Ok(n) => n,
        Err(msg) => {
            drop(w);
            discard(&tmp);
            return Err(msg);
        }
    };
    if unsafe { (l.write_close)(w.1) } != ARCHIVE_OK {
        let msg = werr(&w);
        drop(w);
        discard(&tmp);
        return Err(msg);
    }
    drop(w);
    put_in_place(&tmp, dest)?;
    Ok((added, left))
}

/// `p`, or "name (2).ext", "name (3).ext"... when it's taken.
fn unique(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file").to_string();
    let ext = p.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    (2..).map(|n| p.with_file_name(format!("{stem} ({n}){ext}"))).find(|q| !q.exists()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_stay_inside() {
        let d = Path::new(r"C:\out");
        assert_eq!(safe_target(d, "a/b.txt", ""), Some(PathBuf::from(r"C:\out\a\b.txt")));
        assert_eq!(safe_target(d, "../../evil.exe", ""), Some(PathBuf::from(r"C:\out\evil.exe")));
        assert_eq!(safe_target(d, "/abs/x", ""), Some(PathBuf::from(r"C:\out\abs\x")));
        assert_eq!(safe_target(d, "C:/Windows/x.dll", ""), Some(PathBuf::from(r"C:\out\C_\Windows\x.dll")));
        assert_eq!(safe_target(d, "con.txt", ""), Some(PathBuf::from(r"C:\out\_con.txt")));
        assert_eq!(safe_target(d, "a/b/c.jpg", "a/b"), Some(PathBuf::from(r"C:\out\c.jpg")));
        assert_eq!(safe_target(d, "..", ""), None);
    }

    /// Adds a file to a zip, a 7z and a tar.gz written by Windows' tar, and reads it back out.
    #[test]
    #[ignore]
    fn adds_files() {
        let dir = std::env::temp_dir().join(format!("looker-archive-add-{}", std::process::id()));
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("inner")).unwrap();
        std::fs::write(src.join("a.txt"), b"first").unwrap();
        std::fs::write(src.join("inner").join("b.txt"), b"second").unwrap();
        let extra = dir.join("added.txt");
        std::fs::write(&extra, b"added later").unwrap();
        for (name, flags) in [("t.zip", "-acf"), ("t.7z", "-acf"), ("t.tar.gz", "-czf")] {
            let ar = dir.join(name);
            let ok = std::process::Command::new("tar").current_dir(&src).args([flags, ar.to_str().unwrap(), "a.txt", "inner"]).status().unwrap();
            assert!(ok.success(), "tar made {name}");
            can_add(&ar).unwrap();
            assert_eq!(add(&ar, &[extra.clone()], "inner", None, &mut |_, _| true).unwrap(), 1, "{name}");
            let names: Vec<String> = list(&ar).unwrap().entries.into_iter().map(|e| e.path).collect();
            assert!(names.contains(&"inner/added.txt".to_string()) && names.contains(&"a.txt".to_string()) && names.contains(&"inner/b.txt".to_string()), "{name}: {names:?}");
            let mut got = None;
            read_files(&ar, 1 << 20, &|e| e.path == "inner/added.txt", &mut |_, b| {
                got = Some(b);
                false
            })
            .unwrap();
            assert_eq!(got.as_deref(), Some(&b"added later"[..]), "{name}");
            // Again: it replaces, not doubles.
            add(&ar, &[extra.clone()], "inner", None, &mut |_, _| true).unwrap();
            assert_eq!(list(&ar).unwrap().entries.iter().filter(|e| e.path == "inner/added.txt").count(), 1, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty one lists as empty, takes files and keeps its format; a folder with the archive in it leaves that out.
    /// A zip made with a password, then added to: what's in it is locked, before and after, and opens with that password only.
    #[test]
    #[ignore]
    fn a_new_zip_can_have_a_password() {
        let d = scratch("newlock");
        let secret = b"the secret is out ".repeat(40);
        std::fs::write(d.join("a.txt"), &secret).unwrap();
        std::fs::create_dir_all(d.join("in")).unwrap();
        std::fs::write(d.join("in").join("b.txt"), &secret).unwrap();
        std::fs::write(d.join("empty.txt"), b"").unwrap();
        let pw = "p\u{e4}ss w0rd";
        let locked = |ar: &Path, want: usize| {
            remember(ar, None);
            let l = list(ar).unwrap();
            let files: Vec<&Entry> = l.entries.iter().filter(|e| !e.dir && e.size > 0).collect();
            assert!(files.len() == want && files.iter().all(|e| e.encrypted), "{:?}", l.entries);
            let x = extract(ar, &d.join("without"), "", &|e| e.size > 0, &mut |_, _| true).unwrap();
            assert_eq!((x.files, x.skipped_encrypted), (0, want));
            assert_eq!((try_password(ar, "other"), try_password(ar, pw)), (Ok(false), Ok(true)));
            remember(ar, Some(pw.into()));
            let out = unique(&d.join("with"));
            assert!(extract(ar, &out, "", &|_| true, &mut |_, _| true).unwrap().failed == 0);
            out
        };
        // Made with its files.
        let ar = d.join("made.zip");
        assert!(create(&ar, &[d.join("a.txt"), d.join("in")], NewKind::SevenZip, Some(pw), &mut |_| {}, &mut |_, _| true).is_err() && !ar.exists());
        create(&ar, &[d.join("a.txt"), d.join("in"), d.join("empty.txt")], NewKind::Zip, Some(pw), &mut |_| {}, &mut |_, _| true).unwrap();
        let out = locked(&ar, 2);
        assert_eq!(std::fs::read(out.join("in").join("b.txt")).unwrap(), secret);
        assert!(out.join("empty.txt").exists());
        // Added to: not without its password, nor with another.
        std::fs::write(d.join("c.txt"), &secret).unwrap();
        let before = std::fs::read(&ar).unwrap();
        for wrong in [None, Some("other")] {
            assert!(add(&ar, &[d.join("c.txt")], "", wrong, &mut |_, _| true).is_err());
            assert_eq!(std::fs::read(&ar).unwrap(), before);
        }
        assert!(can_add(&ar).is_ok());
        add(&ar, &[d.join("c.txt")], "in", Some(pw), &mut |_, _| true).unwrap();
        let out = locked(&ar, 3);
        for f in ["a.txt", "in\\b.txt", "in\\c.txt"] {
            assert_eq!(std::fs::read(out.join(f)).unwrap(), secret);
        }
        // Made empty, then filled.
        let ar = d.join("filled.zip");
        create_empty(&ar, NewKind::Zip).unwrap();
        add(&ar, &[d.join("a.txt")], "", Some(pw), &mut |_, _| true).unwrap();
        locked(&ar, 1);
        // One that isn't locked doesn't become so.
        let ar = d.join("open.zip");
        create(&ar, &[d.join("a.txt")], NewKind::Zip, None, &mut |_| {}, &mut |_, _| true).unwrap();
        assert!(add(&ar, &[d.join("c.txt")], "", Some(pw), &mut |_, _| true).unwrap_err().contains("only some"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore]
    fn an_empty_archive_takes_files() {
        let d = scratch("empty");
        std::fs::write(d.join("a.txt"), b"first").unwrap();
        for kind in [NewKind::Zip, NewKind::SevenZip] {
            let ar = d.join(format!("new.{}", kind.ext()));
            create_empty(&ar, kind).unwrap();
            assert_eq!(list(&ar).unwrap().entries, [], "{kind:?}");
            can_add(&ar).unwrap();
            assert_eq!(add(&ar, &[ar.clone()], "", None, &mut |_, _| true).unwrap_err(), "it can't be added to itself");
            assert_eq!(add(&ar, &[d.join("a.txt")], "", None, &mut |_, _| true).unwrap(), 1, "{kind:?}");
            assert_eq!(list(&ar).unwrap().entries.len(), 1, "{kind:?}");
            assert_eq!(std::fs::read(&ar).unwrap()[..2], if kind == NewKind::Zip { *b"PK" } else { *b"7z" });
            add(&ar, &[d.clone()], "", None, &mut |_, _| true).unwrap();
            let names: Vec<String> = list(&ar).unwrap().entries.into_iter().map(|e| e.path).collect();
            assert!(!names.iter().any(|n| n.ends_with(&format!("new.{}", kind.ext()))), "{names:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Writes a zip and a 7z of a file and a folder (a non-ASCII name in it) and reads them back.
    #[test]
    #[ignore]
    fn creates_archives() {
        let dir = std::env::temp_dir().join(format!("looker-archive-create-{}", std::process::id()));
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("inner")).unwrap();
        std::fs::write(src.join("a.txt"), b"first").unwrap();
        std::fs::write(src.join("inner").join("caf\u{e9} b.txt"), b"second").unwrap();
        for kind in [NewKind::Zip, NewKind::SevenZip] {
            let ar = dir.join(format!("out.{}", kind.ext()));
            let mut total = 0;
            let n = create(&ar, &[src.join("a.txt"), src.join("inner")], kind, None, &mut |t| total = t, &mut |_, _| true).unwrap();
            assert_eq!((n, total), ((2, Vec::new()), 11), "{kind:?}");
            let names: Vec<String> = list(&ar).unwrap().entries.into_iter().map(|e| e.path).collect();
            assert!(names.contains(&"a.txt".to_string()) && names.contains(&"inner/caf\u{e9} b.txt".to_string()), "{kind:?}: {names:?}");
            let mut got = None;
            read_files(&ar, 1 << 20, &|e| e.path.ends_with(" b.txt"), &mut |_, b| {
                got = Some(b);
                false
            })
            .unwrap();
            assert_eq!(got.as_deref(), Some(&b"second"[..]), "{kind:?}");
            // Windows' tar (bsdtar) reads it too.
            let ok = std::process::Command::new("tar").args(["-tf", ar.to_str().unwrap()]).output().unwrap();
            assert!(ok.status.success(), "{kind:?}: tar lists it");
            // Cancelled: nothing left behind.
            let ar2 = dir.join(format!("cancelled.{}", kind.ext()));
            assert!(create(&ar2, &[src.join("a.txt")], kind, None, &mut |_| {}, &mut |_, _| false).is_err());
            assert!(!ar2.exists() && !ar2.with_extension(format!("{}.looker-new", kind.ext())).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LOOKER_ARCHIVE=<file>: lists it, reads its first image, and extracts it all into %TEMP%.
    /// `LOOKER_CODECS=%LOCALAPPDATA%\Looker\codecs LOOKER_ARCHIVE=x.zip cargo test --release -- --ignored --nocapture lists_and_extracts`
    #[test]
    #[ignore]
    fn lists_and_extracts() {
        let Some(p) = std::env::var_os("LOOKER_ARCHIVE") else { return };
        let p = PathBuf::from(p);
        let t = std::time::Instant::now();
        let list = list(&p).expect("lists").entries;
        println!("{} entries in {:.1} ms", list.len(), t.elapsed().as_secs_f64() * 1000.0);
        for e in list.iter().take(12) {
            println!("  {}{} {} bytes {}", e.path, if e.dir { "/" } else { "" }, e.size, if e.encrypted { "(encrypted)" } else { "" });
        }
        let mut first = None;
        read_files(&p, 64 << 20, &|e| crate::format::from_extension(Path::new(&e.path).extension().and_then(|x| x.to_str())) != crate::format::Format::Unknown, &mut |e, b| {
            first = Some((e.path.clone(), b.len()));
            false
        })
        .unwrap();
        println!("first readable file: {first:?}");
        let dest = std::env::temp_dir().join(format!("looker-archive-test-{}", std::process::id()));
        let done = extract(&p, &dest, "", &|_| true, &mut |_, _| true).unwrap();
        println!("extracted {done:?} into {}", dest.display());
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// A tar with each `(name, type, link, mtime, bytes)`.
    fn tar(path: &Path, items: &[(&str, u8, &str, u64, &[u8])]) {
        let mut out = Vec::new();
        for (name, kind, link, mtime, data) in items {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..107].copy_from_slice(b"0000644");
            h[108..115].copy_from_slice(b"0000000");
            h[116..123].copy_from_slice(b"0000000");
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            // (Base 256: any 64-bit time.)
            h[136] = 0x80;
            h[140..148].copy_from_slice(&mtime.to_be_bytes());
            h[156] = *kind;
            h[157..157 + link.len()].copy_from_slice(link.as_bytes());
            h[257..265].copy_from_slice(b"ustar\x0000");
            h[148..156].copy_from_slice(b"        ");
            let sum: u32 = h.iter().map(|&b| b as u32).sum();
            h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend(h);
            out.extend(*data);
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        std::fs::write(path, out).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("looker-archive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A zip with each `(name, UTF-8 flag, bytes)`, stored.
    fn zip(path: &Path, items: &[(&[u8], bool, &[u8])]) {
        let crc = |data: &[u8]| {
            !data.iter().fold(u32::MAX, |mut c, &b| {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
                }
                c
            })
        };
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, utf8, data) in items {
            let at = out.len() as u32;
            let mut common = Vec::new();
            for v in [20u16, if *utf8 { 0x800 } else { 0 }, 0, 0, 0x5A21] {
                common.extend(v.to_le_bytes());
            }
            for v in [crc(data), data.len() as u32, data.len() as u32] {
                common.extend(v.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend([0, 0]);
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(*name);
            out.extend(*data);
            dir.extend(b"PK\x01\x02\x14\x00");
            dir.extend(&common);
            dir.extend([0u8; 10]);
            dir.extend(at.to_le_bytes());
            dir.extend(*name);
        }
        let (at, size, n) = (out.len() as u32, dir.len() as u32, items.len() as u16);
        out.extend(dir);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0, 0]);
        std::fs::write(path, out).unwrap();
    }

    fn names_in(p: &Path) -> Vec<String> {
        let mut n: Vec<String> = list(p).unwrap().entries.into_iter().map(|e| e.path).collect();
        n.sort();
        n
    }

    /// (These need LOOKER_CODECS, as `adds_files`.) Names as they were written, listed, extracted and after adding to it.
    #[test]
    #[ignore]
    fn names_come_out_right() {
        let d = scratch("names");
        let sjis = b"\x8E\xCA\x90\x5E\x82\xCC\x83\x74\x83\x48\x83\x8B\x83\x5F.txt"; // "写真のフォルダ"
        zip(&d.join("flag.zip"), &[("caf\u{e9}.txt".as_bytes(), true, b"1")]);
        zip(&d.join("noflag.zip"), &[("caf\u{e9}.txt".as_bytes(), false, b"1")]);
        zip(&d.join("dos.zip"), &[(b"caf\x82.txt", false, b"1")]);
        zip(&d.join("japan.zip"), &[(sjis, false, b"1")]);
        tar(&d.join("utf8.tar"), &[("caf\u{e9}.txt", b'0', "", 1, b"1")]);
        std::fs::write(d.join("more.txt"), b"2").unwrap();
        for (ar, want) in [("flag.zip", "caf\u{e9}.txt"), ("noflag.zip", "caf\u{e9}.txt"), ("dos.zip", "caf\u{e9}.txt"), ("japan.zip", "\u{5199}\u{771F}\u{306E}\u{30D5}\u{30A9}\u{30EB}\u{30C0}.txt"), ("utf8.tar", "caf\u{e9}.txt")] {
            let p = d.join(ar);
            assert_eq!(names_in(&p), [want], "{ar}");
            let out = d.join(format!("{ar}.out"));
            extract(&p, &out, "", &|_| true, &mut |_, _| true).unwrap();
            assert!(out.join(want).exists(), "{ar}");
            add(&p, &[d.join("more.txt")], "", None, &mut |_, _| true).unwrap();
            assert!(names_in(&p).contains(&want.to_string()) && names_in(&p).len() == 2, "{ar}: {:?}", names_in(&p));
        }
    }

    /// A file that isn't an archive isn't opened as one; one that's cut short gives what's whole, and says so.
    #[test]
    #[ignore]
    fn damaged_archives_give_what_they_have() {
        let d = scratch("damaged");
        for (name, bytes) in [("page.zip", &b"<html>Not found</html>"[..]), ("junk.7z", b"nothing like it"), ("junk.rar", b"nor this")] {
            std::fs::write(d.join(name), bytes).unwrap();
            assert!(list(&d.join(name)).is_err(), "{name}");
            assert!(extract(&d.join(name), &d.join("out"), "", &|_| true, &mut |_, _| true).is_err(), "{name}");
        }
        let big = vec![7u8; 4000];
        tar(&d.join("whole.tar"), &[("a.txt", b'0', "", 1, b"first"), ("b.txt", b'0', "", 1, &big), ("c.txt", b'0', "", 1, &big)]);
        assert_eq!(list(&d.join("whole.tar")).unwrap().damaged, None);
        let bytes = std::fs::read(d.join("whole.tar")).unwrap();
        // In the last file, and in its header.
        for (name, at) in [("data.tar", 512 * 2 + 512 + 4096 + 512 + 1000), ("head.tar", 512 * 2 + 512 + 4096 + 100)] {
            std::fs::write(d.join(name), &bytes[..at]).unwrap();
            let l = list(&d.join(name)).unwrap();
            assert!(l.damaged.is_some() && l.entries.iter().any(|e| e.path == "b.txt"), "{name}: {l:?}");
            let out = d.join(format!("{name}.out"));
            let r = extract(&d.join(name), &out, "", &|_| true, &mut |_, _| true).unwrap();
            assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"first", "{name}");
            assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), big, "{name}");
            assert!(!out.join("c.txt").exists(), "{name}: nothing cut short is left");
            assert!(r.ended.is_some() || r.failed > 0, "{name}: {r:?}");
        }
        // A zip without its end, where the list of what's in it is.
        zip(&d.join("whole.zip"), &[(b"a.txt", false, b"first"), (b"b.txt", false, &big), (b"c.txt", false, &big)]);
        let bytes = std::fs::read(d.join("whole.zip")).unwrap();
        std::fs::write(d.join("cut.zip"), &bytes[..4000 + 1000]).unwrap();
        let l = list(&d.join("cut.zip")).unwrap();
        assert!(l.damaged.is_some() && l.entries.iter().any(|e| e.path == "b.txt"), "{l:?}");
        let r = extract(&d.join("cut.zip"), &d.join("cut"), "", &|_| true, &mut |_, _| true).unwrap();
        assert_eq!(std::fs::read(d.join("cut").join("b.txt")).unwrap(), big);
        assert!(!d.join("cut").join("c.txt").exists() && (r.ended.is_some() || r.failed > 0), "{r:?}");
    }

    /// Two files of one name from two folders both go in, under names of their own; what can't be read is told of.
    #[test]
    #[ignore]
    fn compressing_keeps_every_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = scratch("same");
        for (dir, text) in [("one", "1"), ("two", "2")] {
            std::fs::create_dir_all(d.join(dir)).unwrap();
            std::fs::write(d.join(dir).join("report.txt"), text).unwrap();
        }
        std::fs::write(d.join("held.txt"), b"x").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(d.join("held.txt")).unwrap();
        for kind in [NewKind::Zip, NewKind::SevenZip] {
            let ar = d.join(format!("out.{}", kind.ext()));
            let files = [d.join("one").join("report.txt"), d.join("two").join("report.txt"), d.join("held.txt")];
            let (n, left) = create(&ar, &files, kind, None, &mut |_| {}, &mut |_, _| true).unwrap();
            assert_eq!((n, left.len()), (2, 1), "{left:?}");
            assert_eq!(left[0].0, files[2]);
            assert_eq!(names_in(&ar), ["report (2).txt", "report.txt"], "{kind:?}");
        }
        drop(held);
    }

    /// The archive is open in another program for a moment (Defender reads it): the new one takes its place all the same.
    #[test]
    #[ignore]
    fn a_file_held_for_a_moment_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = scratch("held");
        zip(&d.join("t.zip"), &[(b"a.txt", false, b"1")]);
        std::fs::write(d.join("more.txt"), b"2").unwrap();
        for share in [1, 7] {
            let held = std::fs::OpenOptions::new().read(true).share_mode(share).open(d.join("t.zip")).unwrap();
            let t = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(400));
                drop(held);
            });
            add(&d.join("t.zip"), &[d.join("more.txt")], "", None, &mut |_, _| true).unwrap();
            t.join().unwrap();
            assert_eq!(names_in(&d.join("t.zip")), ["a.txt", "more.txt"]);
        }
        assert!(!unfinished(&d.join("t.zip")).exists());
    }

    /// What comes out of a downloaded archive is marked as downloaded too.
    #[test]
    #[ignore]
    fn the_download_mark_goes_along() {
        let d = scratch("mark");
        zip(&d.join("t.zip"), &[(b"setup.exe", false, b"MZ"), (b"in/doc.docm", false, b"x")]);
        extract(&d.join("t.zip"), &d.join("plain"), "", &|_| true, &mut |_, _| true).unwrap();
        assert_eq!(crate::mark::of(&d.join("plain").join("setup.exe")), None);
        crate::mark::set(&d.join("t.zip"), crate::mark::INTERNET);
        extract(&d.join("t.zip"), &d.join("out"), "", &|_| true, &mut |_, _| true).unwrap();
        for f in ["setup.exe", r"in\doc.docm"] {
            assert_eq!(crate::mark::of(&d.join("out").join(f)), Some(crate::mark::INTERNET), "{f}");
        }
    }

    /// (These need LOOKER_CODECS, as `adds_files`.)
    #[test]
    #[ignore]
    fn far_off_dates_extract() {
        let d = scratch("dates");
        tar(&d.join("t.tar"), &[("a.txt", b'0', "", i64::MAX as u64, b"one"), ("b.txt", b'0', "", 1 << 40, b"two")]);
        let r = extract(&d.join("t.tar"), &d.join("out"), "", &|_| true, &mut |_, _| true).unwrap();
        assert_eq!((r.files, r.failed), (2, 0));
        assert_eq!(std::fs::read(d.join("out").join("b.txt")).unwrap(), b"two");
    }

    #[test]
    #[ignore]
    fn links_extract_as_what_they_point_at() {
        let d = scratch("links");
        tar(&d.join("t.tar"), &[
            ("early.txt", b'2', "real/f.txt", 1, b""),
            ("real/", b'5', "", 1, b""),
            ("real/f.txt", b'0', "", 1, b"hello"),
            ("real/up.txt", b'2', "../real/f.txt", 1, b""),
            ("hard.txt", b'1', "real/f.txt", 1, b""),
            ("gone.txt", b'2', "../../outside.txt", 1, b""),
        ]);
        let l = list(&d.join("t.tar")).unwrap().entries;
        assert!(l.iter().filter(|e| e.path != "real").all(|e| !e.dir), "{l:?}");
        let r = extract(&d.join("t.tar"), &d.join("out"), "", &|_| true, &mut |_, _| true).unwrap();
        for f in ["early.txt", "real/up.txt", "hard.txt", "real/f.txt"] {
            assert_eq!(std::fs::read(d.join("out").join(f)).ok().as_deref(), Some(&b"hello"[..]), "{f}");
        }
        assert!(!d.join("out").join("gone.txt").exists());
        assert_eq!((r.files, r.failed), (4, 1));
    }

    #[test]
    #[ignore]
    fn adding_a_folder_leaves_its_links_out() {
        let d = scratch("junction");
        let src = d.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(src.join("loop")).arg(&src).output().unwrap();
        assert!(ok.status.success());
        tar(&d.join("t.tar"), &[("x.txt", b'0', "", 1, b"x")]);
        let n = add(&d.join("t.tar"), &[src], "", None, &mut |_, _| true).unwrap();
        assert_eq!(n, 1);
    }

    /// Copying what's there already is heard about, and can be stopped; the archive stays as it was.
    #[test]
    #[ignore]
    fn adding_can_be_stopped_while_copying() {
        let d = scratch("stop");
        let ar = d.join("t.tar");
        tar(&ar, &[("x.bin", b'0', "", 1, &vec![7u8; 3 << 20])]);
        std::fs::write(d.join("n.txt"), b"new").unwrap();
        let before = std::fs::read(&ar).unwrap();
        let mut heard = Vec::new();
        let r = add(&ar, &[d.join("n.txt")], "", None, &mut |n, name| {
            heard.push((n, name.to_string()));
            false
        });
        assert_eq!(r, Err("cancelled".into()));
        assert_eq!(heard, [(0, "x.bin".to_string())]);
        assert!(std::fs::read(&ar).unwrap() == before && !d.join("t.tar.looker-new").exists());
    }

    /// Stopped part way through a file: the cut-off file goes.
    #[test]
    #[ignore]
    fn a_stopped_extraction_leaves_no_cut_off_file() {
        let d = scratch("cut");
        tar(&d.join("t.tar"), &[("x.bin", b'0', "", 1, &vec![7u8; 3 << 20])]);
        let r = extract(&d.join("t.tar"), &d.join("out"), "", &|_| true, &mut |_, _| false).unwrap();
        assert_eq!(r.files, 0);
        assert!(!d.join("out").join("x.bin").exists());
    }

    /// Archives 7-Zip made with a password, in every way it has: `LOOKER_LOCKED` is a folder of them, each from the files in
    /// its `src` with the password Secret1 (uni.*: another), and `LOOKER_CODECS`.
    #[test]
    #[ignore]
    fn locked_archives_open() {
        let dir = PathBuf::from(std::env::var("LOOKER_LOCKED").expect("LOOKER_LOCKED"));
        let src = dir.join("src");
        let mut want: Vec<(String, Vec<u8>)> = Vec::new();
        let mut todo = vec![src.clone()];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    todo.push(e.path());
                } else {
                    want.push((e.path().strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(e.path()).unwrap()));
                }
            }
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| ["zip", "7z", "rar"].iter().any(|x| e == *x))).collect();
        files.sort();
        assert!(!files.is_empty());
        for p in files {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("plain") {
                continue;
            }
            let pw = if name.starts_with("uni.") { "P\u{e4}ss\u{65e5}\u{672c}" } else { "Secret1" };
            let bare = list(&p);
            println!("{name}: {:?}", bare.as_ref().map(|l| (l.entries.len(), l.entries.iter().filter(|e| e.encrypted).count())));
            let names_too = name.starts_with("names") || name.starts_with("bcj2") || name.starts_with("ppmd") || name.starts_with("nohc");
            assert_eq!(names_too, bare == Err(LOCKED.into()), "{name}");
            assert_eq!(try_password(&p, "secret1"), Ok(false), "{name}");
            assert_eq!(try_password(&p, ""), Ok(false), "{name}");
            let t = std::time::Instant::now();
            assert_eq!(try_password(&p, pw), Ok(true), "{name}");
            let ms = t.elapsed().as_millis();
            remember(&p, Some(pw.into()));
            let l = list(&p).unwrap();
            assert!(l.damaged.is_none() && l.entries.iter().all(|e| !e.encrypted), "{name}");
            let out = scratch(&format!("locked-{name}"));
            let x = extract(&p, &out, "", &|_| true, &mut |_, _| true).unwrap();
            assert_eq!((x.failed, x.skipped_encrypted, x.why, x.ended), (0, 0, None, None), "{name}");
            let here: Vec<_> = want.iter().filter(|(n, _)| l.entries.iter().any(|e| e.path == *n)).collect();
            assert_eq!(x.files, here.len(), "{name}");
            for (n, bytes) in here {
                assert!(&std::fs::read(out.join(n)).unwrap() == bytes, "{name}: {n}");
            }
            println!("  {} files, password tried in {ms} ms", x.files);
            assert!((is_zip(&p) || can_add(&p).is_err()) && add(&p, &[src.join("s.txt")], "", None, &mut |_, _| true).is_err(), "{name}");
            // One that changed asks again.
            remember(&p, None);
            assert_eq!(password(&p), None);
            let _ = std::fs::remove_dir_all(&out);
        }
    }

    /// Real RARs with the password "password" ("12345678" for `rar_encryption_*`), in LOOKER_RARS: extracted into `out` there, each file's checksum printed.
    #[test]
    #[ignore]
    fn locked_rars_open() {
        let dir = PathBuf::from(std::env::var("LOOKER_RARS").expect("LOOKER_RARS"));
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "rar")).collect();
        files.sort();
        assert!(!files.is_empty());
        let mut bad = Vec::new();
        for p in files {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            let pw = if name.starts_with("rar_encryption") { "12345678" } else { "password" };
            let bare = list(&p);
            println!("{name}: {:?}", bare.as_ref().map(|l| (l.entries.len(), l.entries.iter().filter(|e| e.encrypted).count())));
            let wrong = try_password(&p, "Password");
            let t = std::time::Instant::now();
            let right = try_password(&p, pw);
            println!("  wrong {wrong:?}, right {right:?} in {} ms", t.elapsed().as_millis());
            remember(&p, Some(pw.into()));
            let x = extract(&p, &dir.join("out").join(&name), "", &|_| true, &mut |_, _| true);
            remember(&p, None);
            let x = x.map(|x| (x.files, x.failed, x.skipped_encrypted, x.why, x.ended));
            println!("  {x:?}");
            let says = |w: &Option<String>, t: &str| w.as_ref().is_some_and(|w| w.contains(t));
            let good = match name.as_str() {
                // RAR 2's cipher isn't read.
                "rar202-comment-psw" => says(&right.as_ref().err().cloned(), "can't read"),
                // Empty files only: nothing to check a password against.
                "rar3-comment-psw" | "rar5_only_crypt_exfld" => right == Ok(true) && matches!(x, Ok((1.., 0, 0, None, None))),
                // d.txt has a second password. RAR5 says so, RAR4 only fails.
                "rar4_encrypted" => wrong == Ok(false) && right == Ok(true) && matches!(&x, Ok((3, 1, 0, w, None)) if says(w, "different password")),
                "rar5_encrypted" => wrong == Ok(false) && right == Ok(true) && matches!(x, Ok((3, 0, 1, None, None))),
                // libarchive doesn't read solid RAR4s, locked or not: the first file comes out.
                n if n.starts_with("rar4_solid") => wrong == Ok(false) && right == Ok(true) && matches!(&x, Ok((1, 0, 0, None, w)) if says(w, "solid")),
                _ => wrong == Ok(false) && right == Ok(true) && matches!(x, Ok((1.., 0, 0, None, None))),
            };
            if !good {
                bad.push(name);

            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }
}
