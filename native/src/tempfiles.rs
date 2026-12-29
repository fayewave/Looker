//! Files Looker makes in %TEMP% for others to take: rows dragged or copied out of an archive, a browser's picture
//! dropped on the window, a phone's file being opened. Another app may still want them after Looker closes (the
//! clipboard), so they stay for two days.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const ARCHIVE: &str = "looker-archive-drag";
pub const DROPPED: &str = "looker-drop";
pub const DEVICE: &str = "looker-device";

const KEEP: Duration = Duration::from_secs(2 * 24 * 3600);

/// A folder in `kind` that nothing has used yet (not made).
pub fn fresh(kind: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let stamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(kind).join(format!("{stamp}-{n}"))
}

/// Once, a minute after Looker starts: what's older than two days goes, but for what someone has worked on since.
pub fn clean_later() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("temp-clean".into()).spawn(|| {
            std::thread::sleep(Duration::from_secs(60));
            for kind in [ARCHIVE, DROPPED, DEVICE] {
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
        std::thread::sleep(Duration::from_millis(30));
        clean(&dir, Duration::from_millis(1));
        assert!(dir.join("edited").join("a.txt").exists() && !dir.join("one").exists() && !dir.join("old").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
