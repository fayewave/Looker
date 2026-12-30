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

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, PCWSTR, w};

/// Under HKCU (the tests have a key of their own).
#[cfg(not(test))]
const ROOT: &str = r"Software\Classes";
#[cfg(test)]
const ROOT: &str = r"Software\Looker tests\Classes";
const DIR: &str = r"Directory\shell";
const DRIVE: &str = r"Drive\shell";
/// File Explorer's own item (what Win+E opens).
const EXPLORER: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
/// Another program's Win+E command from before, kept in Looker's verb.
const WIN_E: &str = "LookerPreviousWinE";
const WIN_E_DELEGATE: &str = "LookerPreviousWinEDelegate";
const VERB: &str = "open";
/// The verb it had before 4.0.32.0.
const OLD_VERB: &str = "looker";

/// A folder argument as Windows passes it: `"%1"` for a drive is `"C:\"`, whose backslash escapes the closing quote,
/// so it arrives as `C:"`.
pub fn folder_arg(a: &std::ffi::OsStr) -> PathBuf {
    let s = a.to_string_lossy();
    let s = s.trim_end_matches('"');
    let s = if s.len() == 2 && s.ends_with(':') { format!("{s}\\") } else { s.to_string() };
    PathBuf::from(s)
}

/// Whether Smart App Control is on: it stops programs outside a package that aren't signed, and the helper is one.
fn smart_app_control() -> bool {
    let (mut on, mut len) = (0u32, 4u32);
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SYSTEM\CurrentControlSet\Control\CI\Policy"), w!("VerifiedAndReputablePolicyState"), RRF_RT_REG_DWORD, None, Some(&mut on as *mut u32 as _), Some(&mut len)).is_ok() && on == 1
    }
}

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
    if smart_app_control() {
        return None;
    }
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
    let command = read(&format!(r"{DIR}\{VERB}\command"), None).unwrap_or_default();
    let old = [DIR, DRIVE].iter().any(|b| exists(&format!(r"{b}\{OLD_VERB}")));
    if old || outdated(&command, helper().as_deref(), |p| std::fs::symlink_metadata(p).is_ok()) {
        let _ = enable();
    }
}

/// Whether the folder command names a helper that isn't the one to use now, or a Looker that's gone (the Store's Looker
/// put in for the one from GitHub, or the other way round: each has an alias of its own).
fn outdated(command: &str, helper: Option<&std::path::Path>, there: impl Fn(&str) -> bool) -> bool {
    let quoted: Vec<&str> = command.split('"').skip(1).step_by(2).collect();
    let by = quoted.first().filter(|q| q.to_lowercase().ends_with("looker-folder.exe"));
    let looker = quoted.get(by.is_some() as usize);
    by.map(|b| b.to_lowercase()) != helper.map(|h| h.to_string_lossy().to_lowercase()) || !looker.is_some_and(|l| there(l))
}

/// A text value under HKCU (`None` for the key's default), if it's there.
fn read(key: &str, value: Option<&str>) -> Option<String> {
    read_kind(key, value).map(|r| r.0)
}

/// The same, unexpanded, and whether it has variables in it (`%SystemRoot%`).
fn read_kind(key: &str, value: Option<&str>) -> Option<(String, bool)> {
    let mut buf = vec![0u16; 8192];
    let mut len = (buf.len() * 2) as u32;
    let value = value.map(HSTRING::from);
    let mut kind = REG_VALUE_TYPE::default();
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(format!(r"{ROOT}\{key}")),
            value.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as _),
            Some(&mut len),
        )
        .ok()
        .ok()?;
    }
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some((s.trim_end_matches('\0').to_string(), kind == REG_EXPAND_SZ))
}

/// Writes a text value (`None`: the key's default), of the kind it was read as.
fn write(key: &str, value: Option<&str>, (text, expands): (&str, bool)) -> bool {
    let key = hkcu(key);
    let mut args = vec!["add", key.as_str()];
    match value {
        Some(v) => args.extend(["/v", v]),
        None => args.push("/ve"),
    }
    args.extend(["/t", if expands { "REG_EXPAND_SZ" } else { "REG_SZ" }, "/d", text, "/f"]);
    reg(&args)
}

fn exists(key: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegOpenKeyExW};
    let mut h = HKEY::default();
    unsafe {
        let ok = RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(format!(r"{ROOT}\{key}")), None, KEY_READ, &mut h).is_ok();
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
    format!(r"HKCU\{ROOT}\{key}")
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
    enable_with(&run)
}

fn enable_with(run: &str) -> Result<(), String> {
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
        if let Some((c, x)) = read_kind(&format!(r"{verb}\command"), None).filter(|c| !mine && !c.0.is_empty()) {
            ok &= write(&verb, Some("LookerPreviousCommand"), (&c, x));
        }
        ok &= write(&verb, Some("LookerPrevious"), (&previous, false));
        // The command before the default that uses it: with the command refused, folders stay as they were.
        if !ok || !write(&format!(r"{verb}\command"), None, (&open, false)) {
            ok = false;
            if !mine {
                for v in ["LookerPrevious", "LookerPreviousCommand"] {
                    if read(&verb, Some(v)).is_some() {
                        let _ = reg(&["delete", &hkcu(&verb), "/v", v, "/f"]);
                    }
                }
            }
            break;
        }
        ok &= write(base, None, (VERB, false));
        if exists(&old) {
            ok &= reg(&["delete", &hkcu(&old), "/f"]);
        }
    }
    // Win+E. Whether File Explorer's key was there before, so switching off removes only what Looker added.
    let verb = format!(r"{DIR}\{VERB}");
    let command = format!(r"{EXPLORER}\shell\opennewwindow\command");
    if ok {
        if read(&verb, Some("LookerExplorerKey")).is_none() {
            let was = explorer_key.unwrap_or_else(|| if exists(EXPLORER) { "kept" } else { "made" }.to_string());
            ok &= write(&verb, Some("LookerExplorerKey"), (&was, false));
        }
        // Another program's command for Win+E, put back too.
        if let Some((c, x)) = read_kind(&command, None).filter(|c| !c.0.is_empty() && !ours_win_e(&c.0)) {
            ok &= write(&verb, Some(WIN_E), (&c, x));
            if let Some((d, x)) = read_kind(&command, Some("DelegateExecute")) {
                ok &= write(&verb, Some(WIN_E_DELEGATE), (&d, x));
            }
        }
        ok &= write(&command, None, (&format!("{run} --explorer"), false));
        ok &= write(&command, Some("DelegateExecute"), ("", false));
    }
    if !ok || !enabled() {
        let _ = disable();
        return Err("Windows didn't take the change".into());
    }
    Ok(())
}

/// A Win+E command that's Looker's.
fn ours_win_e(command: &str) -> bool {
    command.contains("--explorer") && command.to_lowercase().contains("looker")
}

fn disable() -> Result<(), String> {
    let mut ok = true;
    let kept = |v: &str| read_kind(&format!(r"{DIR}\{VERB}"), Some(v));
    let (win_e, win_e_delegate) = (kept(WIN_E), kept(WIN_E_DELEGATE));
    let explorer_key = [VERB, OLD_VERB].iter().find_map(|v| read(&format!(r"{DIR}\{v}"), Some("LookerExplorerKey")));
    for (base, name) in [DIR, DRIVE].into_iter().flat_map(|b| [(b, VERB), (b, OLD_VERB)]) {
        let verb = format!(r"{base}\{name}");
        // (Open is only Looker's to take away while its command is.)
        if name == VERB && !ours(base) {
            continue;
        }
        let command = read_kind(&verb, Some("LookerPreviousCommand")).filter(|c| !c.0.is_empty());
        if read(base, None).is_some_and(|v| v.eq_ignore_ascii_case(name)) {
            match read(&verb, Some("LookerPrevious")).filter(|p| !p.is_empty()) {
                Some(p) => ok &= reg(&["add", &hkcu(base), "/ve", "/d", &p, "/f"]),
                None => ok &= reg(&["delete", &hkcu(base), "/ve", "/f"]),
            }
        }
        if exists(&verb) {
            ok &= reg(&["delete", &hkcu(&verb), "/f"]);
        }
        if let Some((c, x)) = command {
            ok &= write(&format!(r"{verb}\command"), None, (&c, x));
        }
    }
    let key = format!(r"{EXPLORER}\shell\opennewwindow\command");
    if read(&key, None).is_some_and(|c| ours_win_e(&c)) {
        if let Some((c, x)) = win_e {
            ok &= write(&key, None, (&c, x));
            ok &= match win_e_delegate {
                Some((d, x)) => write(&key, Some("DelegateExecute"), (&d, x)),
                None => reg(&["delete", &hkcu(&key), "/v", "DelegateExecute", "/f"]),
            };
        } else {
            let target = if explorer_key.as_deref() == Some("kept") { format!(r"{EXPLORER}\shell\opennewwindow") } else { EXPLORER.to_string() };
            ok &= reg(&["delete", &hkcu(&target), "/f"]);
        }
    }
    if ok && !enabled() { Ok(()) } else { Err("Windows didn't take the change".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_arrives_with_a_quote() {
        let of = |s: &str| folder_arg(std::ffi::OsStr::new(s));
        assert_eq!(of("D:\""), PathBuf::from("D:\\"));
        assert_eq!(of("D:\\Work"), PathBuf::from("D:\\Work"));
    }

    #[test]
    fn renews_a_command_for_a_looker_that_is_gone() {
        let helper = std::path::Path::new(r"C:\P\looker-folder.exe");
        let now = r#""C:\P\looker-folder.exe" "C:\W\Looker_a\Looker.exe" --folder "%1""#;
        assert!(!outdated(now, Some(helper), |_| true));
        assert!(outdated(now, Some(helper), |p| !p.contains("Looker_a")), "the other version's alias");
        assert!(outdated(now, None, |_| true), "Smart App Control came on");
        assert!(outdated(r#""C:\W\Looker_a\Looker.exe" --folder "%1""#, Some(helper), |_| true));
        assert!(!outdated(r#""C:\W\Looker_a\Looker.exe" --folder "%1""#, None, |_| true));
    }

    /// On and off again, in a key of the tests' own: what another program had for folders and for Win+E is back as it was,
    /// variables included, also after being switched on twice.
    #[test]
    fn puts_back_what_was_there() {
        let top = r"HKCU\Software\Looker tests";
        let _ = reg(&["delete", top, "/f"]);
        let win_e = format!(r"{EXPLORER}\shell\opennewwindow\command");
        assert!(write(DIR, None, ("other", false)));
        assert!(write(&format!(r"{DIR}\{VERB}\command"), None, (r"%SystemRoot%\other.exe %1", true)));
        assert!(write(&win_e, None, (r"%ProgramFiles%\other.exe", true)) && write(&win_e, Some("DelegateExecute"), ("{x}", false)));
        let all = || [read_kind(DIR, None), read_kind(&format!(r"{DIR}\{VERB}\command"), None), read_kind(DRIVE, None), read_kind(&win_e, None), read_kind(&win_e, Some("DelegateExecute"))];
        let before = all();
        for run in ["\"looker.exe\"", "\"looker-folder.exe\" \"looker.exe\""] {
            enable_with(run).unwrap();
            assert!(enabled() && ours(DRIVE) && read(&win_e, None).is_some_and(|c| c.starts_with(run)));
        }
        disable().unwrap();
        assert!(!enabled());
        assert_eq!(all(), before);
        assert!(!exists(&format!(r"{DRIVE}\{VERB}")));
        let _ = reg(&["delete", top, "/f"]);
    }
}
