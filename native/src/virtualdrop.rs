//! Files dragged in that aren't on disk yet: a picture from a browser, an Outlook attachment or message, items
//! from a phone or an Explorer zip folder. Their source offers `FileGroupDescriptorW` (names, sizes, dates, a
//! relative path each, folders too) and `FileContents` (each item's bytes, asked for by index, as a memory block,
//! a stream or, for an Outlook message, a structured storage). Looker writes them into the folder they're dropped
//! on, on a thread of its own (a phone's videos take a while): the data object goes there as an agile reference.

use std::io::Write;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FILETIME, HGLOBAL};
use windows::Win32::System::Com::StructuredStorage::StgCreateDocfile;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGM_CREATE, STGM_READWRITE, STGM_SHARE_EXCLUSIVE, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::ReleaseStgMedium;
use windows::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FD_WRITESTIME, FILEDESCRIPTORW};
use windows::core::{AgileReference, HSTRING, w};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// One item a source offers: its path relative to the drop (`folder\file.jpg`; never absolute, never `..`),
/// whether it's a folder, and what the descriptor says of its size and write time.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Its place in the source's list, by which its contents are asked for.
    pub index: i32,
    pub name: String,
    pub dir: bool,
    pub size: Option<u64>,
    pub written: Option<u64>,
}

fn format(name: windows::core::PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

fn fmt(cf: u16, index: i32, tymed: u32) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed }
}

/// A name from a descriptor made safe to join under the drop folder: its parts, without empty, `.`, `..` or
/// drive parts, and without characters Windows refuses in names.
fn safe_name(raw: &str) -> Option<String> {
    let parts: Vec<String> = raw
        .split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(|p| p.chars().map(|c| if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 32 { '_' } else { c }).collect::<String>())
        .map(|p| p.trim_end_matches([' ', '.']).to_string())
        .filter(|p| !p.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\\"))
}

/// The items a data object offers as virtual files (empty when it offers none).
pub fn items(data: &IDataObject) -> Vec<Item> {
    let mut out = Vec::new();
    unsafe {
        let Ok(mut med) = data.GetData(&fmt(format(w!("FileGroupDescriptorW")), -1, TYMED_HGLOBAL.0 as u32)) else { return out };
        let h = med.u.hGlobal;
        let size = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if !p.is_null() && size >= 4 {
            let n = (p as *const u32).read_unaligned() as usize;
            let each = size_of::<FILEDESCRIPTORW>();
            for i in 0..n.min((size - 4) / each) {
                let d = (p.add(4 + i * each) as *const FILEDESCRIPTORW).read_unaligned();
                let fname = d.cFileName;
                let len = fname.iter().position(|&c| c == 0).unwrap_or(fname.len());
                let Some(name) = safe_name(&String::from_utf16_lossy(&fname[..len])) else { continue };
                let flags = d.dwFlags as i32;
                let has = |f: windows::Win32::UI::Shell::FD_FLAGS| flags & f.0 != 0;
                out.push(Item {
                    index: i as i32,
                    name,
                    dir: has(FD_ATTRIBUTES) && d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                    size: has(FD_FILESIZE).then(|| ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64),
                    written: has(FD_WRITESTIME).then(|| ((d.ftLastWriteTime.dwHighDateTime as u64) << 32) | d.ftLastWriteTime.dwLowDateTime as u64),
                });
            }
        }
        if !p.is_null() {
            let _ = GlobalUnlock(h);
        }
        ReleaseStgMedium(&mut med);
    }
    out
}

/// The zone the files come from, when their source says it's the internet: a browser marks its drags as untrusted, a
/// mail app or Explorer's zip folder names the zone. They're marked with it, as Explorer marks them (`mark.rs`).
fn zone(data: &IDataObject) -> Option<u32> {
    let number = |name| unsafe {
        let mut med = data.GetData(&fmt(format(name), -1, TYMED_HGLOBAL.0 as u32)).ok()?;
        let h = med.u.hGlobal;
        let p = GlobalLock(h) as *const u32;
        let v = (!p.is_null() && GlobalSize(h) >= 4).then(|| p.read_unaligned());
        if !p.is_null() {
            let _ = GlobalUnlock(h);
        }
        ReleaseStgMedium(&mut med);
        v
    };
    match number(w!("ZoneIdentifier")) {
        Some(z) => (crate::mark::INTERNET..=4).contains(&z).then_some(z),
        None => number(w!("UntrustedDragDrop")).map(|_| crate::mark::INTERNET),
    }
}

/// An item's bytes into `to` (a new file), marked as from `zone`.
fn write_item(data: &IDataObject, item: &Item, to: &Path, zone: Option<u32>) -> Result<(), String> {
    let cf = format(w!("FileContents"));
    unsafe {
        let mut med = data
            .GetData(&fmt(cf, item.index, (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0) as u32))
            .map_err(|e| e.message().to_string())?;
        let r = (|| -> Result<(), String> {
            if med.tymed == TYMED_ISTORAGE.0 as u32 {
                // An Outlook message: a compound file of its own.
                let src = (*med.u.pstg).as_ref().ok_or("No storage")?;
                let dst = StgCreateDocfile(&HSTRING::from(to.as_os_str()), STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, None).map_err(|e| e.message().to_string())?;
                src.CopyTo(None, None, &dst).map_err(|e| e.message().to_string())?;
                dst.Commit(0).map_err(|e| e.message().to_string())?;
                drop(dst);
                if let Some(z) = zone {
                    crate::mark::set(to, z);
                }
                return Ok(());
            }
            let mut file = std::fs::File::create(to).map_err(|e| e.to_string())?;
            if med.tymed == TYMED_ISTREAM.0 as u32 {
                let s = (*med.u.pstm).as_ref().ok_or("No stream")?;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    let mut got = 0u32;
                    let hr = s.Read(buf.as_mut_ptr() as _, buf.len() as u32, Some(&mut got));
                    if hr.is_err() {
                        return Err(windows::core::Error::from(hr).message().to_string());
                    }
                    if got == 0 {
                        break;
                    }
                    file.write_all(&buf[..got as usize]).map_err(|e| e.to_string())?;
                }
            } else {
                // A memory block, often rounded up past the file's end: the descriptor's size says where it stops.
                let h: HGLOBAL = med.u.hGlobal;
                let n = GlobalSize(h);
                let n = item.size.map_or(n, |s| (s as usize).min(n));
                let p = GlobalLock(h) as *const u8;
                if p.is_null() {
                    return Err("Couldn't read the dropped data".into());
                }
                let r = file.write_all(std::slice::from_raw_parts(p, n)).map_err(|e| e.to_string());
                let _ = GlobalUnlock(h);
                r?;
            }
            if let Some(z) = zone {
                crate::mark::set(to, z);
            }
            if let Some(t) = item.written {
                let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
                let h = windows::Win32::Foundation::HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&file));
                let _ = windows::Win32::Storage::FileSystem::SetFileTime(h, None, None, Some(&ft));
            }
            Ok(())
        })();
        ReleaseStgMedium(&mut med);
        if r.is_err() {
            let _ = std::fs::remove_file(to);
        }
        r
    }
}

/// What a drop of virtual files made: the top-level items written into `dest` (folders whole), and the items
/// that couldn't be written, with why.
#[derive(Debug, Default)]
pub struct Written {
    pub dest: PathBuf,
    pub made: Vec<PathBuf>,
    pub failed: Vec<(String, String)>,
}

/// Writes every item into `dest`. A name already taken, here or by another of the items (two attachments called
/// "invoice.pdf"), becomes "name (2)"; everything in a folder follows it. COM must be up on the calling thread.
pub fn write_all(data: &IDataObject, items: &[Item], dest: &Path) -> Written {
    let mut out = Written { dest: dest.to_path_buf(), ..Default::default() };
    let zone = zone(data);
    // A top-level folder's name as offered (lowercased) -> the name it got here.
    let mut tops: Vec<(String, PathBuf)> = Vec::new();
    for it in items {
        let (top, rest) = match it.name.split_once('\\') {
            Some((t, r)) => (t, Some(r)),
            None => (it.name.as_str(), None),
        };
        let r = if rest.is_none() && !it.dir {
            let to = crate::explorer::free_name(dest, top);
            write_item(data, it, &to, zone).map(|_| out.made.push(to))
        } else {
            let key = top.to_lowercase();
            let base = match tops.iter().find(|(k, _)| *k == key) {
                Some((_, p)) => p.clone(),
                None => {
                    let p = crate::explorer::free_name(dest, top);
                    // (Made now, so a file of the same name offered next sees it's taken.)
                    let _ = std::fs::create_dir_all(&p);
                    tops.push((key, p.clone()));
                    out.made.push(p.clone());
                    p
                }
            };
            let to = rest.map_or(base.clone(), |r| base.join(r));
            if it.dir {
                std::fs::create_dir_all(&to).map_err(|e| e.to_string())
            } else {
                let dir = to.parent().unwrap_or(&base);
                let name = to.file_name().unwrap_or_default().to_string_lossy();
                std::fs::create_dir_all(dir).map_err(|e| e.to_string()).and_then(|_| write_item(data, it, &crate::explorer::free_name(dir, &name), zone))
            }
        };
        if let Err(why) = r {
            out.failed.push((it.name.clone(), why));
        }
    }
    out.made.retain(|p| std::fs::symlink_metadata(p).is_ok());
    out
}

/// The data object as something another thread can use (it's the source app's, reached through COM): the
/// writing runs off the UI thread (`fileops::spawn`).
pub type Agile = AgileReference<IDataObject>;

pub fn agile(data: &IDataObject) -> Option<Agile> {
    AgileReference::new(data).ok()
}

/// `write_all` through an agile reference, on a thread with COM up.
pub fn write_from(data: &Agile, items: &[Item], dest: &Path) -> Written {
    match data.resolve() {
        Ok(d) => write_all(&d, items, dest),
        Err(e) => Written { dest: dest.to_path_buf(), made: Vec::new(), failed: items.iter().map(|i| (i.name.clone(), e.message().to_string())).collect() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc};
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::{BOOL, HRESULT, Ref, implement};

    /// A source of virtual files, as a browser or Outlook offers them: a descriptor, then each item's bytes
    /// (even ones as a memory block, odd ones as a stream).
    #[implement(IDataObject)]
    struct Source {
        items: Vec<(String, bool, Vec<u8>)>,
        /// A browser's: says its files aren't to be trusted.
        untrusted: bool,
    }

    fn global(bytes: &[u8]) -> HGLOBAL {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).unwrap();
            let p = GlobalLock(h) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            h
        }
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for Source_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            let f = unsafe { &*f };
            if f.cfFormat == format(w!("FileGroupDescriptorW")) {
                let mut bytes = (self.items.len() as u32).to_le_bytes().to_vec();
                for (name, dir, data) in &self.items {
                    let mut d = FILEDESCRIPTORW { dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0) as u32, ..Default::default() };
                    d.dwFileAttributes = if *dir { FILE_ATTRIBUTE_DIRECTORY } else { 0x80 };
                    d.nFileSizeLow = data.len() as u32;
                    let mut fname = [0u16; 260];
                    for (i, c) in name.encode_utf16().enumerate() {
                        fname[i] = c;
                    }
                    d.cFileName = fname;
                    let raw = unsafe { std::slice::from_raw_parts(&d as *const _ as *const u8, size_of::<FILEDESCRIPTORW>()) };
                    bytes.extend_from_slice(raw);
                }
                return Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global(&bytes) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) });
            }
            if self.untrusted && f.cfFormat == format(w!("UntrustedDragDrop")) {
                return Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global(&0x180Bu32.to_le_bytes()) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) });
            }
            if f.cfFormat == format(w!("FileContents")) {
                let (_, _, data) = self.items.get(f.lindex as usize).ok_or(windows::core::Error::from(HRESULT(0x8004_0064_u32 as i32)))?;
                if f.lindex % 2 == 0 {
                    // Rounded up, as a real source's block often is.
                    let mut padded = data.clone();
                    padded.extend_from_slice(&[0xEE; 13]);
                    return Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global(&padded) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) });
                }
                let s = unsafe { SHCreateMemStream(Some(data)) }.unwrap();
                return Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(s)) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) });
            }
            Err(windows::core::Error::from(HRESULT(0x8004_0064_u32 as i32)))
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(windows::core::Error::empty())
        }
        fn QueryGetData(&self, _: *const FORMATETC) -> HRESULT {
            HRESULT(0)
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            HRESULT(0)
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
            Err(windows::core::Error::empty())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(windows::core::Error::empty())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(windows::core::Error::empty())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(windows::core::Error::empty())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(windows::core::Error::empty())
        }
    }

    #[test]
    fn names_are_kept_under_the_drop() {
        assert_eq!(safe_name(r"..\..\Windows\evil.dll").as_deref(), Some(r"Windows\evil.dll"));
        assert_eq!(safe_name(r"C:\x\y.txt").as_deref(), Some(r"C_\x\y.txt"));
        assert_eq!(safe_name("a<b>.jpg").as_deref(), Some("a_b_.jpg"));
        assert_eq!(safe_name(r"\\"), None);
    }

    #[test]
    fn writes_virtual_files() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dest = std::env::temp_dir().join(format!("looker-vdrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("photo.jpg"), b"already here").unwrap();
        let src: IDataObject = Source {
            items: vec![
                ("photo.jpg".into(), false, b"jpeg bytes".to_vec()),
                ("Album".into(), true, Vec::new()),
                (r"Album\a.txt".into(), false, b"in the album".to_vec()),
                (r"Album\Sub\b.txt".into(), false, b"deeper".to_vec()),
            ],
            untrusted: false,
        }
        .into();
        let items = items(&src);
        assert_eq!(items.len(), 4);
        assert!(items[1].dir && items[0].size == Some(10));
        let w = write_all(&src, &items, &dest);
        assert!(w.failed.is_empty(), "{:?}", w.failed);
        assert_eq!(w.made, vec![dest.join("photo (2).jpg"), dest.join("Album")]);
        assert_eq!(std::fs::read(dest.join("photo (2).jpg")).unwrap(), b"jpeg bytes");
        assert_eq!(std::fs::read(dest.join("photo.jpg")).unwrap(), b"already here");
        assert_eq!(std::fs::read(dest.join("Album").join("a.txt")).unwrap(), b"in the album");
        assert_eq!(std::fs::read(dest.join("Album").join("Sub").join("b.txt")).unwrap(), b"deeper");
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// Items of the same name, or the same once cleaned, are all kept; one with no name doesn't shift the contents of
    /// those after it; a browser's are marked as from the internet.
    #[test]
    fn names_that_clash_and_names_missing() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dest = std::env::temp_dir().join(format!("looker-vclash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest).unwrap();
        let f = |name: &str, says: &str| (name.to_string(), false, says.as_bytes().to_vec());
        let src: IDataObject = Source {
            items: vec![
                f("invoice.pdf", "one"),
                f("Invoice.pdf", "two"),
                f("..", "nobody's"),
                f("a?.txt", "query"),
                f("a*.txt", "star"),
                f(r"Mail\x.txt", "x"),
                f(r"Mail\x.txt", "x again"),
                f("Mail", "a file"),
            ],
            untrusted: true,
        }
        .into();
        let its = items(&src);
        assert_eq!(its.iter().map(|i| i.index).collect::<Vec<_>>(), [0, 1, 3, 4, 5, 6, 7]);
        let w = write_all(&src, &its, &dest);
        assert!(w.failed.is_empty(), "{:?}", w.failed);
        let read = |n: &str| std::fs::read_to_string(dest.join(n)).unwrap();
        assert_eq!([read("invoice.pdf"), read("Invoice (2).pdf")], ["one", "two"]);
        assert_eq!([read("a_.txt"), read("a_ (2).txt")], ["query", "star"]);
        assert_eq!([read(r"Mail\x.txt"), read(r"Mail\x (2).txt"), read("Mail (2)")], ["x", "x again", "a file"]);
        assert_eq!(w.made.len(), 6);
        assert_eq!(crate::mark::of(&dest.join("invoice.pdf")), Some(3));
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// A real source of virtual files: Explorer's zip folder (what a drag out of an opened zip offers).
    #[test]
    fn writes_from_a_zip_folder() {
        use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let root = std::env::temp_dir().join(format!("looker-vzip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src").join("Album")).unwrap();
        std::fs::write(root.join("src").join("Album").join("a.txt"), b"zipped").unwrap();
        let zip = root.join("x.zip");
        let ok = std::process::Command::new("tar").arg("-a").arg("-cf").arg(&zip).arg("-C").arg(root.join("src")).arg("Album").status().unwrap().success();
        assert!(ok);
        let inner = zip.join("Album");
        let data: IDataObject = unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(inner.as_os_str()), None).unwrap();
            item.BindToHandler(None, &BHID_DataObject).unwrap()
        };
        let items = items(&data);
        assert!(items.iter().any(|i| i.name == r"Album\a.txt"), "{items:?}");
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let w = write_all(&data, &items, &dest);
        assert!(w.failed.is_empty(), "{:?}", w.failed);
        assert_eq!(std::fs::read(dest.join("Album").join("a.txt")).unwrap(), b"zipped");
        let _ = std::fs::remove_dir_all(&root);
    }
}
