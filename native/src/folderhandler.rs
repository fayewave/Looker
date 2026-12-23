//! "Open folders in Looker" (Settings > Explorer): folders double-clicked in Windows (the desktop, Explorer, other
//! apps' "open folder"), drives, and Win+E open in Looker's explorer instead of File Explorer:
//!
//! - `HKCU\Software\Classes\Directory\shell` and `Drive\shell` get a command (`"Looker.exe" --folder "%1"`) for Windows'
//!   own verb `open`, made their default; what was there before is kept in the verb's `LookerPrevious` and
//!   `LookerPreviousCommand` values. (Until 4.0.32.0 a verb of its own, `looker`, "Open in Looker": File Explorer listed it
//!   above its Open, and picked there it did nothing to see, as folders opened inside File Explorer stay in it.
//!   `refresh` moves it over. File Explorer's "Open in Looker" is the package's: `shellext`.)
//! - Win+E runs the File Explorer item's `opennewwindow` verb (`CLSID\{52205fd8-...}`), given `"Looker.exe"
//!   --explorer` with an empty `DelegateExecute` so the command is used.
//!
//! A packaged app's own registry writes go to its private copy of HKCU, which Explorer never sees (tested
//! 2026-11-15), but a process it starts runs outside that: so the writes are `reg.exe`'s. Reads are Looker's own
//! (its view merges the real HKCU, and Looker never writes these keys itself).
//!
//! The keys outlive an uninstall, so they don't name Looker itself but `looker-folder.exe` (`src/bin`), copied out of
//! the package to `%LOCALAPPDATA%\Programs\Looker` (by a `cmd` of its own: the package's own file writes there would
//! be its private copy, gone with it): it starts Looker, or with Looker gone switches this off and opens Explorer.
//! `refresh` (each packaged start) keeps that copy current and moves keys written before it to it.

use std::path::PathBuf;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, PCWSTR};

const DIR: &str = r"Software\Classes\Directory\shell";
const DRIVE: &str = r"Software\Classes\Drive\shell";
/// File Explorer's own item (what Win+E opens).
const EXPLORER: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const VERB: &str = "open";
/// The verb it had before 4.0.32.0.
const OLD_VERB: &str = "looker";

/// The Looker to run: the package's execution alias (a path that stays the same across updates), else this exe
/// (a dev build).
fn exe() -> Option<PathBuf> {
    if crate::store::packaged() {
        let apps = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WindowsApps");
        if let Some(family) = crate::store::family_name() {
            let own = apps.join(family).join("Looker.exe");
            if own.exists() {
                return Some(own);
            }
        }
        let shared = apps.join("Looker.exe");
        return shared.exists().then_some(shared);
    }
    std::env::current_exe().ok()
}

/// `looker-folder.exe` where the keys can name it: copied out of the package (refreshed each time, as an update may
/// have changed it), or beside a dev build. None when that didn't work (the keys then name Looker itself).
fn helper() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.parent()?.join("looker-folder.exe");
    if !crate::store::packaged() {
        return beside.exists().then_some(beside);
    }
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Programs\Looker");
    let to = dir.join("looker-folder.exe");
    // Copied already: `copy` keeps the write time, so the same size and time is the same file (a cmd.exe each
    // launch otherwise).
    let stamp = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    let current = stamp(&beside).is_some_and(|b| stamp(&to) == Some(b));
    if beside.exists() && !current {
        use std::os::windows::process::CommandExt;
        let system = std::env::var_os("SystemRoot").map_or(PathBuf::from(r"C:\Windows"), PathBuf::from);
        // cmd's own quoting (raw), outside the package so the copy is the real file.
        let line = format!("/d /c \"(if not exist \"{}\" mkdir \"{}\") & copy /y \"{}\" \"{}\"\"", dir.display(), dir.display(), beside.display(), to.display());
        let _ = std::process::Command::new(system.join(r"System32\cmd.exe"))
            .raw_arg(line)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    to.exists().then_some(to)
}

/// Each packaged start, off the UI thread: while it's on, the helper copied out again, and keys written by an older
/// Looker (naming its alias directly, or with a verb of their own) written anew.
pub fn refresh() {
    if !crate::store::packaged() || !enabled() {
        return;
    }
    let Some(h) = helper() else { return };
    let command = read(&format!(r"{DIR}\{VERB}\command"), None).unwrap_or_default();
    let old = [DIR, DRIVE].iter().any(|b| exists(&format!(r"{b}\{OLD_VERB}")));
    if old || !command.to_lowercase().contains(&h.to_string_lossy().to_lowercase()) {
        let _ = enable();
    }
}

/// A string value under HKCU (`None` for the key's default), if it's there.
fn read(key: &str, value: Option<&str>) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let value = value.map(HSTRING::from);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            value.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut len),
        )
        .ok()
        .ok()?;
    }
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

fn exists(key: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegOpenKeyExW};
    let mut h = HKEY::default();
    unsafe {
        let ok = RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, KEY_READ, &mut h).is_ok();
        if ok {
            let _ = RegCloseKey(h);
        }
        ok
    }
}

/// `reg.exe` with these arguments, in a process of its own (outside the package), no window. True on success.
fn reg(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    let system = std::env::var_os("SystemRoot").map_or(PathBuf::from(r"C:\Windows"), PathBuf::from);
    std::process::Command::new(system.join(r"System32\reg.exe"))
        .args(args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn hkcu(key: &str) -> String {
    format!(r"HKCU\{key}")
}

/// Whether `base`'s Open runs Looker: the command is ours.
fn ours(base: &str) -> bool {
    read(&format!(r"{base}\{VERB}\command"), None).is_some_and(|c| c.contains("--folder") && c.to_lowercase().contains("looker"))
}

/// Folders open in Looker now (its command is the default for folders).
pub fn enabled() -> bool {
    read(DIR, None).is_some_and(|v| v.eq_ignore_ascii_case(OLD_VERB) || (v.eq_ignore_ascii_case(VERB) && ours(DIR)))
}

/// Turns it on or off. Blocks for the `reg.exe` runs (~0.3 s): call it off the UI thread.
pub fn set(on: bool) -> Result<(), String> {
    if on { enable() } else { disable() }
}

fn enable() -> Result<(), String> {
    let exe = exe().ok_or("Looker's app alias wasn't found")?;
    let exe = exe.to_string_lossy();
    // Through the helper when it's there (it outlives an uninstall), else Looker itself.
    let run = match helper() {
        Some(h) => format!("\"{}\" \"{exe}\"", h.display()),
        None => format!("\"{exe}\""),
    };
    let open = format!("{run} --folder \"%1\"");
    let mut ok = true;
    // Whether File Explorer's key was there before Looker's (the old verb kept that too).
    let explorer_key = [VERB, OLD_VERB].iter().find_map(|v| read(&format!(r"{DIR}\{v}"), Some("LookerExplorerKey")));
    for base in [DIR, DRIVE] {
        let verb = format!(r"{base}\{VERB}");
        let old = format!(r"{base}\{OLD_VERB}");
        let mine = ours(base);
        // What was the default, to put back (not over a previous switch-on of Looker's own).
        let before = read(base, None).filter(|v| !v.eq_ignore_ascii_case(OLD_VERB) && !(mine && v.eq_ignore_ascii_case(VERB)));
        let kept = read(&verb, Some("LookerPrevious")).or_else(|| read(&old, Some("LookerPrevious")));
        let previous = before.or(kept).unwrap_or_default();
        // Another app's command for Open, put back too.
        if let Some(c) = read(&format!(r"{verb}\command"), None).filter(|c| !mine && !c.is_empty()) {
            ok &= reg(&["add", &hkcu(&verb), "/v", "LookerPreviousCommand", "/d", &c, "/f"]);
        }
        ok &= reg(&["add", &hkcu(&verb), "/v", "LookerPrevious", "/d", &previous, "/f"]);
        ok &= reg(&["add", &hkcu(&format!(r"{verb}\command")), "/ve", "/d", &open, "/f"]);
        ok &= reg(&["add", &hkcu(base), "/ve", "/d", VERB, "/f"]);
        if exists(&old) {
            ok &= reg(&["delete", &hkcu(&old), "/f"]);
        }
    }
    // Win+E. Whether File Explorer's key was there before, so switching off removes only what Looker added.
    let verb = format!(r"{DIR}\{VERB}");
    if read(&verb, Some("LookerExplorerKey")).is_none() {
        let was = explorer_key.unwrap_or_else(|| if exists(EXPLORER) { "kept" } else { "made" }.to_string());
        ok &= reg(&["add", &hkcu(&verb), "/v", "LookerExplorerKey", "/d", &was, "/f"]);
    }
    let command = hkcu(&format!(r"{EXPLORER}\shell\opennewwindow\command"));
    ok &= reg(&["add", &command, "/ve", "/d", &format!("{run} --explorer"), "/f"]);
    ok &= reg(&["add", &command, "/v", "DelegateExecute", "/d", "", "/f"]);
    if !ok || !enabled() {
        let _ = disable();
        return Err("Windows didn't take the change".into());
    }
    Ok(())
}

fn disable() -> Result<(), String> {
    let mut ok = true;
    let explorer_key = [VERB, OLD_VERB].iter().find_map(|v| read(&format!(r"{DIR}\{v}"), Some("LookerExplorerKey")));
    for (base, name) in [DIR, DRIVE].into_iter().flat_map(|b| [(b, VERB), (b, OLD_VERB)]) {
        let verb = format!(r"{base}\{name}");
        // (Open is only Looker's to take away while its command is.)
        if name == VERB && !ours(base) {
            continue;
        }
        let command = read(&verb, Some("LookerPreviousCommand")).filter(|c| !c.is_empty());
        if read(base, None).is_some_and(|v| v.eq_ignore_ascii_case(name)) {
            match read(&verb, Some("LookerPrevious")).filter(|p| !p.is_empty()) {
                Some(p) => ok &= reg(&["add", &hkcu(base), "/ve", "/d", &p, "/f"]),
                None => ok &= reg(&["delete", &hkcu(base), "/ve", "/f"]),
            }
        }
        if exists(&verb) {
            ok &= reg(&["delete", &hkcu(&verb), "/f"]);
        }
        if let Some(c) = command {
            ok &= reg(&["add", &hkcu(&format!(r"{verb}\command")), "/ve", "/d", &c, "/f"]);
        }
    }
    let own = read(&format!(r"{EXPLORER}\shell\opennewwindow\command"), None).is_some_and(|c| c.contains("--explorer"));
    if own {
        let target = if explorer_key.as_deref() == Some("kept") { format!(r"{EXPLORER}\shell\opennewwindow") } else { EXPLORER.to_string() };
        ok &= reg(&["delete", &hkcu(&target), "/f"]);
    }
    if ok && !enabled() { Ok(()) } else { Err("Windows didn't take the change".into()) }
}
