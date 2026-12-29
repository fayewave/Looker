//! Windows' own log of what changed on a drive (NTFS's change journal), for bringing the search index up to date without
//! looking at every folder (`index.rs`). Read the way that needs no administrator: each record then has no file name, but
//! it has its folder's id, which is all that's needed. The log keeps the last 32 MB or so of changes: hours on a busy
//! system drive, months on a quiet one. Drives that aren't NTFS have none.

use std::collections::HashSet;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE,
    FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileIdType, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW, OPEN_EXISTING, OpenFileById,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_BASIC_INFO_CHANGE, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_HARD_LINK_CHANGE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use windows::core::HSTRING;

/// A place in a drive's log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mark {
    /// The log's own id: one made afresh has another.
    pub journal: u64,
    pub at: i64,
}

/// `FILE_NAME_NORMALIZED | VOLUME_NAME_NONE`: a path with no drive, `\Users\...`.
const NO_DRIVE: GETFINALPATHNAMEBYHANDLE_FLAGS = GETFINALPATHNAMEBYHANDLE_FLAGS(4);
const SHARE: FILE_SHARE_MODE = FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0);

struct Open(HANDLE);

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The drive `root` is on, open for its log, and what the log says of itself.
fn journal(root: &Path) -> Option<(Open, USN_JOURNAL_DATA_V0)> {
    let text = root.to_string_lossy();
    let drive = text.get(..2).filter(|d| d.ends_with(':'))?;
    let h = unsafe { CreateFileW(&HSTRING::from(format!(r"\\.\{drive}")), FILE_TRAVERSE.0, SHARE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) }.ok().map(Open)?;
    let mut d = USN_JOURNAL_DATA_V0::default();
    let mut got = 0u32;
    unsafe { DeviceIoControl(h.0, FSCTL_QUERY_USN_JOURNAL, None, 0, Some(&mut d as *mut _ as *mut _), size_of_val(&d) as u32, Some(&mut got), None) }.ok()?;
    Some((h, d))
}

/// Where the log of `root`'s drive has got to.
pub fn mark(root: &Path) -> Option<Mark> {
    journal(root).map(|(_, d)| Mark { journal: d.UsnJournalID, at: d.NextUsn })
}

/// The folders under `root` (relative to it, "" for itself) that something was added to, deleted from, renamed or hidden in
/// (or had its attributes or dates set, which the log doesn't tell apart: few folders more) since `since`, as they're called now, and where the log has got to. Folders that are gone themselves are left out: the one
/// they were in is there. None when the log doesn't go back that far.
pub fn changed(root: &Path, since: Mark) -> Option<(Vec<String>, Mark)> {
    let (h, d) = journal(root)?;
    if d.UsnJournalID != since.journal || since.at < d.FirstUsn || since.at > d.NextUsn {
        return None;
    }
    let mut ids: HashSet<i64> = HashSet::new();
    let mut from = since.at;
    let mut buf = vec![0u64; 128 * 1024];
    while from < d.NextUsn {
        let ask = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: from,
            ReasonMask: USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE | USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME | USN_REASON_HARD_LINK_CHANGE | USN_REASON_BASIC_INFO_CHANGE,
            UsnJournalID: d.UsnJournalID,
            ..Default::default()
        };
        let mut got = 0u32;
        // (Fails when the log dropped what's asked for meanwhile.)
        unsafe {
            DeviceIoControl(h.0, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, Some(&ask as *const _ as *const _), size_of_val(&ask) as u32, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32, Some(&mut got), None)
        }
        .ok()?;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize) };
        let next = i64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
        folders(bytes.get(8..)?, &mut ids)?;
        if next <= from {
            break;
        }
        from = next;
    }
    let base = unsafe { CreateFileW(&HSTRING::from(root.as_os_str()), 0, SHARE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) }.ok().map(Open)?;
    let top = path_of(base.0)?;
    let paths = ids
        .into_iter()
        .filter_map(|id| {
            let id = FILE_ID_DESCRIPTOR { dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32, Type: FileIdType, Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id } };
            let f = unsafe { OpenFileById(base.0, &id, 0, SHARE, None, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) }.ok().map(Open)?;
            Some(path_of(f.0)?.strip_prefix(&top).ok()?.to_string_lossy().into_owned())
        })
        .collect();
    Some((paths, Mark { journal: d.UsnJournalID, at: d.NextUsn }))
}

/// The folders of the records (`USN_RECORD_V2`) in `bytes`. None for records of another make.
fn folders(bytes: &[u8], ids: &mut HashSet<i64>) -> Option<()> {
    let mut at = 0usize;
    while at + 60 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[at..at + 4].try_into().ok()?) as usize;
        if len < 60 || u16::from_le_bytes(bytes[at + 4..at + 6].try_into().ok()?) != 2 {
            return None;
        }
        ids.insert(i64::from_le_bytes(bytes[at + 16..at + 24].try_into().ok()?));
        at += len;
    }
    Some(())
}

fn path_of(h: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, NO_DRIVE) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(std::ffi::OsString::from_wide(&buf[..n]).into());
        }
        buf.resize(n + 1, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_folders_that_changed() {
        let root = std::env::temp_dir().join(format!("looker-usn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["a", "b", "still"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("b").join("old.txt"), b"x").unwrap();
        std::fs::write(root.join("still").join("there.txt"), b"x").unwrap();
        let Some(since) = mark(&root) else { return }; // not NTFS
        std::fs::create_dir_all(root.join("a").join("new")).unwrap();
        std::fs::write(root.join("a").join("new").join("x.txt"), b"x").unwrap();
        std::fs::remove_file(root.join("b").join("old.txt")).unwrap();
        std::fs::rename(root.join("b"), root.join("c")).unwrap();
        std::fs::write(root.join("still").join("there.txt"), b"changed").unwrap();
        let (mut got, now) = changed(&root, since).unwrap();
        got.sort();
        assert_eq!(got, ["", "a", r"a\new", "c"]);
        assert!(now.at > since.at);
        assert!(changed(&root, now).unwrap().0.is_empty());
        assert!(changed(&root, Mark { journal: since.journal + 1, ..since }).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
