//! Questions about a path the window has to wait for: a share whose computer is off takes Windows 20 seconds to say no,
//! and asked on the window's thread Looker froze for all of them (2026-12-29).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the window waits for a network path.
const WAIT: Duration = Duration::from_millis(700);
/// A computer that didn't answer isn't asked again for this long.
const SILENT: Duration = Duration::from_secs(10);

/// What `ask` says of `path`; None when it's on a network and there's no answer in time. A local path is just asked.
pub fn ask<T: Send + 'static>(path: &Path, ask: impl FnOnce(&Path) -> T + Send + 'static) -> Option<T> {
    if !crate::explorer::on_network(path) { Some(ask(path)) } else { in_time(path, WAIT, ask) }
}

pub fn is_dir(path: &Path) -> Option<bool> {
    ask(path, Path::is_dir)
}

pub fn exists(path: &Path) -> Option<bool> {
    ask(path, Path::exists)
}

/// The part of a network path that answers or doesn't: `\\server\share`, or the drive.
fn root(path: &Path) -> PathBuf {
    path.ancestors().last().map(Path::to_path_buf).unwrap_or_default()
}

fn in_time<T: Send + 'static>(path: &Path, wait: Duration, ask: impl FnOnce(&Path) -> T + Send + 'static) -> Option<T> {
    static QUIET: Mutex<Vec<(PathBuf, Instant)>> = Mutex::new(Vec::new());
    let root = root(path);
    {
        let mut quiet = QUIET.lock().unwrap_or_else(|e| e.into_inner());
        quiet.retain(|(_, at)| at.elapsed() < SILENT);
        if quiet.iter().any(|(r, _)| crate::explorer::same_path(r, &root)) {
            return None;
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.to_path_buf();
    std::thread::Builder::new().name("reach".into()).spawn(move || tx.send(ask(&p))).ok()?;
    let answer = rx.recv_timeout(wait).ok();
    if answer.is_none() {
        QUIET.lock().unwrap_or_else(|e| e.into_inner()).push((root, Instant::now()));
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_computer_is_asked_once() {
        let t = Instant::now();
        let slow = |_: &Path| std::thread::sleep(Duration::from_secs(3));
        assert_eq!(in_time(Path::new(r"\\looker-test-silent\a\b"), Duration::from_millis(50), slow), None);
        assert_eq!(in_time(Path::new(r"\\looker-test-silent\a\c"), Duration::from_secs(2), slow), None);
        assert!(t.elapsed() < Duration::from_secs(1));
        assert_eq!(in_time(Path::new(r"\\looker-test-other\a"), Duration::from_secs(2), |p| p.to_path_buf()), Some(PathBuf::from(r"\\looker-test-other\a")));
        assert_eq!(is_dir(&std::env::temp_dir()), Some(true));
    }
}
