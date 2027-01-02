//! Files Looker makes in %TEMP% for others to take: rows dragged or copied out of an archive, a browser's picture
//! dropped on the window, a phone's file being opened. Another app may still want them after Looker closes (the
//! clipboard), so they stay for two days.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const ARCHIVE: &str = "looker-archive-drag";
pub const DROPPED: &str = "looker-drop";
pub const DEVICE: &str = "looker-device";
/// Files in archives being looked at (app/archive/open.rs).
pub const OPENED: &str = "looker-archive-open";

const KEEP: Duration = Duration::from_secs(2 * 24 * 3600);

/// A folder in `kind` that nothing has used yet (not made).
pub fn fresh(kind: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let stamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(kind).join(format!("{stamp}-{n}"))
}

/// A folder in `OPENED`: the archive its files are from, the folder in it they were in, and whether it has a password.
struct From {
    dir: PathBuf,
    archive: PathBuf,
    inside: String,
    locked: bool,
    /// The archive's date then: another since isn't the same.
    stamp: u64,
    /// How many windows were opened on it, and whether the folder's photos are on their way.
    windows: u32,
    bringing: bool,
}

static FROM: std::sync::Mutex<Vec<From>> = std::sync::Mutex::new(Vec::new());

/// `dir` is for files of `archive`, from its folder `inside`.
pub fn note_opened(dir: &Path, archive: &Path, inside: &str, locked: bool) {
    let mut all = FROM.lock().unwrap();
    // (An archive in a locked one.)
    let locked = locked || all.iter().any(|f| f.locked && archive.starts_with(&f.dir));
    all.push(From { dir: dir.to_path_buf(), archive: archive.to_path_buf(), inside: inside.to_string(), locked, stamp: crate::engine::stamp(archive), windows: 0, bringing: false });
}

/// The copy of `entry`, of folder `inside` of `archive`, that an earlier one opened from there has with it.
pub fn again(archive: &Path, inside: &str, entry: &str) -> Option<PathBuf> {
    let stamp = crate::engine::stamp(archive);
    let all = FROM.lock().unwrap();
    all.iter().filter(|f| f.archive == archive && f.inside == inside && f.stamp == stamp).find_map(|f| crate::imaging::archive::safe_target(&f.dir, entry, inside).filter(|p| p.is_file()))
}

fn with<T>(dir: &Path, f: impl FnOnce(&mut From) -> T) -> Option<T> {
    FROM.lock().unwrap().iter_mut().find(|x| x.dir == dir).map(f)
}

/// A window opens on folder `dir`.
pub fn took(dir: &Path) {
    with(dir, |f| f.windows += 1);
}

/// A window showing `file` closed.
pub fn let_go(file: &Path) {
    if let Some(dir) = file.parent() {
        with(dir, |f| f.windows = f.windows.saturating_sub(1));
    }
}

/// Whether a window is still open on `dir`.
pub fn in_use(dir: &Path) -> bool {
    with(dir, |f| f.windows > 0).unwrap_or(false)
}

/// The photos for `dir` are about to be brought; false when they are already.
pub fn start_bringing(dir: &Path) -> bool {
    with(dir, |f| !std::mem::replace(&mut f.bringing, true)).unwrap_or(false)
}

pub fn done_bringing(dir: &Path) {
    with(dir, |f| f.bringing = false);
}

/// Where they're written first.
pub fn part_of(dir: &Path) -> PathBuf {
    dir.with_extension("part")
}

/// A file of an archive, opened from it: this copy is only looked at, as changes to it wouldn't be in the archive.
pub fn is_opened(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str() == OPENED)
}

/// The file someone has: `p`, or the archive that a copy opened from one came from (the outermost).
pub fn outside(p: &Path) -> PathBuf {
    let all = FROM.lock().unwrap();
    let mut p = p.to_path_buf();
    while let Some(f) = all.iter().find(|f| p.starts_with(&f.dir)) {
        p = f.archive.clone();
    }
    p
}

/// Where what is made from `p` goes: the folder it's in, or its archive is in.
pub fn home(p: &Path) -> Option<PathBuf> {
    outside(p).parent().map(Path::to_path_buf)
}

/// `p` as it's shown to someone: for a copy opened from an archive, its place in that.
pub fn shown(p: &Path) -> PathBuf {
    let all = FROM.lock().unwrap();
    let mut p = p.to_path_buf();
    while let Some((f, rest)) = all.iter().find_map(|f| p.strip_prefix(&f.dir).ok().map(|r| (f, r))) {
        p = f.inside.split('/').filter(|s| !s.is_empty()).fold(f.archive.clone(), |d, s| d.join(s)).join(rest);
    }
    p
}

/// Looker is closing: what was opened from archives with a password doesn't stay behind. (One still in use does, until
/// it's two days old, and one someone has worked on.)
pub fn forget_locked() {
    for f in FROM.lock().unwrap().iter().filter(|f| f.locked) {
        if std::fs::metadata(&f.dir).is_ok_and(|m| !worked_on(&f.dir, &m)) {
            let _ = std::fs::remove_dir_all(&f.dir);
        }
        let _ = std::fs::remove_dir_all(part_of(&f.dir));
    }
}

/// Once, a minute after Looker starts: what's older than two days goes, but for what someone has worked on since.
pub fn clean_later() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("temp-clean".into()).spawn(|| {
            std::thread::sleep(Duration::from_secs(60));
            for kind in [ARCHIVE, DROPPED, DEVICE, OPENED] {
                clean(&std::env::temp_dir().join(kind), KEEP);
            }
        });
    });
}

fn clean(dir: &Path, keep: Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let old = m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|a| a > keep));
        if old && m.is_dir() && !m.file_type().is_symlink() && !worked_on(&e.path(), &m) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Something in folder `dir` (`m` its details) was saved or added after Looker filled it: a file dropped in, then edited.
/// One that can't be read counts too.
fn worked_on(dir: &Path, m: &std::fs::Metadata) -> bool {
    const FILLED: Duration = Duration::from_secs(3600);
    let Ok(made) = m.created() else { return true };
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { return true };
        for e in rd {
            let Ok((e, m)) = e.and_then(|e| e.metadata().map(|m| (e, m))) else { return true };
            // (An extracted file has the date it had in the archive: before it was made.)
            let (Ok(born), Ok(saved)) = (m.created(), m.modified()) else { return true };
            if born > made + FILLED || m.is_file() && saved > born + Duration::from_secs(60) && saved > made {
                return true;
            }
            if m.is_dir() && !m.file_type().is_symlink() {
                todo.push(e.path());
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_know_their_archive() {
        let at = |s: &str| PathBuf::from(s);
        let (one, two) = (at(r"T:\looker-archive-open\77-1"), at(r"T:\looker-archive-open\77-2"));
        note_opened(&one, Path::new(r"D:\Docs\Garden.zip"), "Plans/Old", false);
        note_opened(&two, &one.join("In.7z"), "", false);
        let (note, deep) = (one.join("Notes.txt"), two.join("sub").join("a.jpg"));
        assert!(is_opened(&note) && !is_opened(Path::new(r"D:\Docs\Garden.zip")));
        assert_eq!((outside(&note), outside(&deep)), (at(r"D:\Docs\Garden.zip"), at(r"D:\Docs\Garden.zip")));
        assert_eq!(home(&deep), Some(at(r"D:\Docs")));
        assert_eq!(shown(&note), at(r"D:\Docs\Garden.zip\Plans\Old\Notes.txt"));
        assert_eq!(shown(&deep), at(r"D:\Docs\Garden.zip\Plans\Old\In.7z\sub\a.jpg"));
        assert_eq!((home(Path::new(r"D:\x\y.txt")), shown(Path::new(r"D:\x\y.txt"))), (Some(at(r"D:\x")), at(r"D:\x\y.txt")));
    }

    #[test]
    fn old_folders_go() {
        assert_ne!(fresh(ARCHIVE), fresh(ARCHIVE));
        let dir = std::env::temp_dir().join(format!("looker-temp-clean-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("one").join("deep")).unwrap();
        clean(&dir, KEEP);
        assert!(dir.join("one").exists());
        // One edited an hour later, and one with an archive's old date.
        for (name, saved) in [("edited", SystemTime::now() + Duration::from_secs(3600)), ("old", SystemTime::UNIX_EPOCH + Duration::from_secs(1 << 30))] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::File::create(dir.join(name).join("a.txt")).unwrap().set_modified(saved).unwrap();
        }
        // (As those for other apps are.)
        let read_only = dir.join("old").join("a.txt");
        let mut p = std::fs::metadata(&read_only).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&read_only, p).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        clean(&dir, Duration::from_millis(1));
        assert!(dir.join("edited").join("a.txt").exists() && !dir.join("one").exists() && !dir.join("old").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
