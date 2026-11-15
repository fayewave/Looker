//! The folder verbs' command while "Open folders in Looker" is on (`folderhandler.rs`): `looker-folder.exe
//! "<Looker's alias>" --folder "<path>"` (or `--explorer`, Win+E). It lives outside the package
//! (`%LOCALAPPDATA%\Programs\Looker`), so it outlives an uninstall: Looker still there, it hands over at once; Looker
//! gone, it switches the setting off (File Explorer is the folder handler again, for good) and opens the folder in
//! Explorer, so folders never stop opening. No window of its own.

#![windows_subsystem = "windows"]

#[allow(dead_code)]
#[path = "../folderhandler.rs"]
mod folderhandler;

/// What `folderhandler` asks of the app (only `enable` uses it, which this never calls).
#[allow(dead_code)]
mod store {
    pub fn packaged() -> bool {
        false
    }
    pub fn family_name() -> Option<String> {
        None
    }
}

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return;
    }
    let looker = PathBuf::from(args.remove(0));
    // An app alias is a reparse point that can't be followed as a file: ask about the link itself. An update can
    // take it away for a moment: look again before deciding Looker is gone.
    let present = || std::fs::symlink_metadata(&looker).is_ok();
    let here = present() || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        present()
    };
    if here && Command::new(&looker).args(&args).spawn().is_ok() {
        return;
    }
    let _ = folderhandler::set(false);
    let explorer = std::env::var_os("SystemRoot").map_or(PathBuf::from(r"C:\Windows"), PathBuf::from).join("explorer.exe");
    let mut c = Command::new(explorer);
    if args.first().is_some_and(|a| a == "--folder") {
        if let Some(p) = args.get(1) {
            c.arg(p);
        }
    }
    let _ = c.spawn();
}

#[cfg(test)]
mod tests {
    /// The installed Looker's alias (a reparse point that can't be opened as a file) counts as there. Needs Looker
    /// installed: `cargo test --release --bin looker-folder -- --ignored`.
    #[test]
    #[ignore]
    fn sees_the_installed_alias() {
        let apps = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(r"Microsoft\WindowsApps");
        let alias = apps.join("fayewave.Looker-PhotoViewer_tp8spdf6gttjc").join("Looker.exe");
        assert!(std::fs::symlink_metadata(&alias).is_ok(), "{}", alias.display());
        assert!(std::fs::symlink_metadata(apps.join("no-such-app.exe")).is_err());
    }
}
