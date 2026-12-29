//! What's typed in the breadcrumb popup's path box, read as File Explorer's address bar reads it:
//! `%appdata%\…`, `~`, `shell:startup`, `::{GUID}`, known folders by name, `file:` URLs, forward slashes, paths relative
//! to the folder showing, web addresses and `ms-settings:` links, and programs with their arguments, started there.

use std::path::{Path, PathBuf};

use crate::shellplace::{self, Named};

#[derive(Debug, PartialEq)]
pub enum Target {
    Computer,
    RecycleBin,
    /// A folder or a file that's there (or a computer on the network, `\\server`).
    Path(PathBuf),
    /// A shell folder with no files of its own (Control Panel, Apps): only File Explorer shows it.
    FileExplorer(String),
    /// A web address or an app's link.
    Link(String),
    /// A program and its arguments.
    Run(String, String),
}

/// Folders File Explorer knows by name, and the shell's name for each.
const NAMES: &[(&str, &str)] = &[
    ("this pc", "shell:MyComputerFolder"),
    ("my computer", "shell:MyComputerFolder"),
    ("computer", "shell:MyComputerFolder"),
    ("recycle bin", "shell:RecycleBinFolder"),
    ("desktop", "shell:Desktop"),
    ("documents", "shell:Personal"),
    ("my documents", "shell:Personal"),
    ("downloads", "shell:Downloads"),
    ("music", "shell:My Music"),
    ("pictures", "shell:My Pictures"),
    ("videos", "shell:My Video"),
    ("favorites", "shell:Favorites"),
    ("favourites", "shell:Favorites"),
    ("contacts", "shell:Contacts"),
    ("links", "shell:Links"),
    ("saved games", "shell:SavedGames"),
    ("searches", "shell:Searches"),
    ("onedrive", "shell:OneDrive"),
    ("fonts", "shell:Fonts"),
    ("libraries", "shell:Libraries"),
    ("network", "shell:NetworkPlacesFolder"),
    ("network connections", "shell:ConnectionsFolder"),
    ("printers", "shell:PrintersFolder"),
    ("control panel", "shell:ControlPanelFolder"),
    ("programs and features", "shell:ChangeRemoveProgramsFolder"),
    ("home", "shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"),
    ("quick access", "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"),
    ("gallery", "shell:::{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}"),
];

fn starts_with(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len()).is_some_and(|h| h.eq_ignore_ascii_case(prefix))
}

/// `%name%`s filled in (an unknown one stays as typed), and a leading `~` as the user's folder.
fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    if let Some(r) = text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with(['\\', '/'])) {
        if let Ok(home) = std::env::var("USERPROFILE") {
            out = home;
            rest = r;
        }
    }
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        let value = after.find('%').filter(|&b| b > 0).and_then(|b| Some((b, std::env::var(&after[..b]).ok()?)));
        match value {
            Some((b, v)) => {
                out.push_str(&v);
                rest = &after[b + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A `file:` URL's path.
fn file_url(s: &str) -> Option<String> {
    if !starts_with(s, "file:") {
        return None;
    }
    let rest = s[5..].replace('\\', "/");
    let body = rest.trim_start_matches('/');
    // Two slashes and a name is a share (`file://server/share`); `file:///C:/…` a drive's.
    let share = rest.len() - body.len() == 2 && body.as_bytes().get(1) != Some(&b':');
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |k: usize| bytes.get(k).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    let path = String::from_utf8_lossy(&out).replace('/', "\\");
    Some(if share { format!("\\\\{path}") } else { path })
}

fn is_shell(s: &str) -> bool {
    starts_with(s, "shell:") || s.starts_with("::{")
}

fn shell_named(s: &str) -> Option<Named> {
    let s = if s.starts_with("::{") { format!("shell:{s}") } else { s.to_string() };
    shellplace::named(&s)
}

/// The text as a full path, whether or not it's there: `C:` is the drive's root, `\x` is on the drive showing, anything
/// else without a drive is under `base`.
fn full_path(s: &str, base: Option<&Path>) -> Option<PathBuf> {
    let mut s = s.replace('/', "\\");
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    let p = PathBuf::from(&s);
    // A computer alone (`\\nas`), and `\\?\`, whose names mean just what they say.
    if s.starts_with("\\\\") && (s.starts_with("\\\\?") || s[2..].trim_end_matches('\\').split('\\').filter(|x| !x.is_empty()).count() < 2) {
        return Some(p);
    }
    // `..` taken out here, and a `\` typed twice: the crumbs, Up and the stars go by the path as it's written.
    let mut out = if p.is_absolute() { PathBuf::new() } else { base?.to_path_buf() };
    for part in p.components() {
        use std::path::Component::*;
        match part {
            Prefix(pre) if p.is_absolute() => out.push(pre.as_os_str()),
            RootDir if p.is_absolute() => out.push("\\"),
            Prefix(_) => return None,
            RootDir => out = out.ancestors().last()?.to_path_buf(),
            CurDir => {}
            ParentDir => {
                out.pop();
            }
            Normal(n) => out.push(n),
        }
    }
    Some(out)
}

/// The text while it's typed: the folder to list ("" for This PC's drives) and what's after it, filtering that folder's
/// entries. A whole `%name%`, `~` or `shell:name` lists the folder it stands for.
pub fn typed(text: &str, base: Option<&Path>) -> (String, String) {
    let text = text.trim_start().trim_matches('"');
    let slashed = |p: &Path| format!("{}\\", p.to_string_lossy().trim_end_matches('\\'));
    if is_shell(text) {
        let (dir, rest) = crate::explorer::split_typed(text);
        return match (shell_named(text), shell_named(dir.trim_end_matches(['\\', '/']))) {
            (Some(Named::Path(p)), _) if p.is_dir() => (slashed(&p), String::new()),
            (_, Some(Named::Path(p))) => (slashed(&p), rest),
            _ => (String::new(), text.to_string()),
        };
    }
    let whole = expand(text);
    let s = file_url(&whole).unwrap_or(whole);
    if s != text && (text.ends_with('%') || text == "~") && Path::new(&s).is_dir() {
        return (slashed(Path::new(&s)), String::new());
    }
    let (dir, rest) = crate::explorer::split_typed(&s);
    if dir.is_empty() {
        return (dir, rest);
    }
    // A computer's name on its way (`\\na`): there's no folder to list yet.
    if dir.len() > 1 && dir.chars().all(|c| matches!(c, '\\' | '/')) {
        return (String::new(), s);
    }
    match full_path(&dir, base) {
        Some(p) => (slashed(&p), rest),
        None => (dir, rest),
    }
}

/// A link's scheme: two letters or more (one is a drive).
fn has_scheme(s: &str) -> bool {
    s.split_once(':').is_some_and(|(a, _)| a.len() > 1 && a.starts_with(|c: char| c.is_ascii_alphabetic()) && a.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
}

/// Where a program's name leads: its file on the PATH, or the name itself when Windows' "App Paths" knows it.
fn program(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    // Not `exists`: an app's alias (`wt.exe`) can't be followed, only seen.
    let there = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir());
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let names: Vec<String> = if Path::new(name).extension().is_some() { vec![name.to_string()] } else { exts.split(';').filter(|e| !e.is_empty()).map(|e| format!("{name}{}", e.to_lowercase())).collect() };
    if name.contains(['\\', '/']) {
        return names.into_iter().find(|n| Path::new(n).is_absolute() && there(Path::new(n)));
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
        if let Some(p) = names.iter().map(|n| dir.join(n)).find(|p| there(p)) {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_ANY, RegGetValueW};
    use windows::core::{HSTRING, PCWSTR};
    let exe = if Path::new(name).extension().is_some() { name.to_string() } else { format!("{name}.exe") };
    let key = HSTRING::from(format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"));
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|h| unsafe { RegGetValueW(h, &key, PCWSTR::null(), RRF_RT_ANY, None, None, None) }.is_ok()).then_some(exe)
}

/// Where Enter goes. None: nothing by that name.
pub fn resolve(text: &str, base: Option<&Path>) -> Option<Target> {
    let raw = text.trim();
    let text = raw.trim_matches('"').trim();
    if text.is_empty() {
        return Some(Target::Computer);
    }
    let named = |name: &str| {
        Some(match shell_named(name)? {
            Named::Computer => Target::Computer,
            Named::RecycleBin => Target::RecycleBin,
            Named::Path(p) => Target::Path(p),
            Named::Other => Target::FileExplorer(if name.starts_with("::{") { format!("shell:{name}") } else { name.to_string() }),
        })
    };
    if is_shell(text) {
        return named(text);
    }
    let whole = expand(text);
    let s = file_url(&whole).unwrap_or(whole);
    if let Some(p) = full_path(&s, base).filter(|p| crate::explorer::is_server(p) || crate::reach::exists(p).unwrap_or(true)) {
        return Some(Target::Path(p));
    }
    if let Some((_, shell)) = NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(text)) {
        return named(shell);
    }
    if starts_with(&s, "www.") {
        return Some(Target::Link(format!("https://{s}")));
    }
    if has_scheme(&s) && !starts_with(&s, "file:") {
        return Some(Target::Link(s));
    }
    let command = expand(raw);
    let (name, args) = match command.strip_prefix('"').and_then(|r| r.split_once('"')) {
        Some((n, a)) => (n, a),
        None => command.split_once(char::is_whitespace).unwrap_or((&command, "")),
    };
    program(name).map(|p| Target::Run(p, args.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(n: &str) -> PathBuf {
        PathBuf::from(std::env::var(n).unwrap())
    }

    fn path(text: &str, base: Option<&Path>) -> PathBuf {
        match resolve(text, base) {
            Some(Target::Path(p)) => p,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn variables_and_home() {
        assert_eq!(path("%appdata%", None), env("APPDATA"));
        assert_eq!(path(r#" "%LocalAppData%\Temp" "#, None), env("LOCALAPPDATA").join("Temp"));
        assert_eq!(path("%windir%/System32", None), env("WINDIR").join("System32"));
        assert_eq!(path(r"%systemdrive%\Users", None), PathBuf::from(format!(r"{}\Users", std::env::var("SystemDrive").unwrap())));
        assert_eq!(path("~", None), env("USERPROFILE"));
        assert_eq!(expand("100% %nosuchthing%"), "100% %nosuchthing%");
        assert_eq!(resolve("%nosuchthing%", None), None);
    }

    #[test]
    fn shell_names() {
        assert_eq!(path("shell:appdata", None), env("APPDATA"));
        assert!(path("shell:startup", None).ends_with("Startup"));
        assert!(path("shell:sendto", None).is_dir());
        assert_eq!(resolve("shell:MyComputerFolder", None), Some(Target::Computer));
        assert_eq!(resolve("This PC", None), Some(Target::Computer));
        assert_eq!(resolve("", None), Some(Target::Computer));
        assert_eq!(resolve("::{645FF040-5081-101B-9F08-00AA002F954E}", None), Some(Target::RecycleBin));
        assert_eq!(resolve("recycle bin", None), Some(Target::RecycleBin));
        for n in ["shell:AppsFolder", "Control Panel", "Libraries", "Network"] {
            assert!(matches!(resolve(n, None), Some(Target::FileExplorer(_))), "{n}: {:?}", resolve(n, None));
        }
        assert!(path("Documents", None).is_dir());
        assert_eq!(resolve("shell:nosuchthing", None), None);
    }

    #[test]
    fn paths_are_tidied() {
        let win = env("WINDIR");
        let s = win.to_string_lossy();
        assert_eq!(path(&format!(r"{s}\System32\.."), None), win);
        assert_eq!(path(&format!(r"{s}\\System32\.\"), None), win.join("System32"));
        assert_eq!(path(r"C:\..\..", None), PathBuf::from(r"C:\"));
        assert_eq!(full_path(r"\\nas\photos\a\..\b", None), Some(PathBuf::from(r"\\nas\photos\b")));
        assert_eq!(full_path(r"\\nas", None), Some(PathBuf::from(r"\\nas")));
        assert_eq!(typed(r"\\na", None), (String::new(), r"\\na".to_string()));
        assert_eq!(typed(r"\\nas\ph", None).1, "ph");
    }

    #[test]
    fn paths_and_urls() {
        let win = env("WINDIR");
        let root = win.parent().unwrap().to_path_buf();
        assert_eq!(path("System32", Some(&win)), win.join("System32"));
        assert_eq!(path(r"..\Users", Some(&win)), root.join("Users"));
        assert_eq!(path("..", Some(&win.join("System32"))), win);
        assert_eq!(path(r"\Users", Some(&win)), root.join("Users"));
        assert_eq!(path("C:", Some(&win)), PathBuf::from(r"C:\"));
        assert_eq!(path("file:///C:/Program%20Files", None), PathBuf::from(r"C:\Program Files"));
        assert_eq!(file_url("file://nas/photos/a%20b"), Some(r"\\nas\photos\a b".into()));
        assert_eq!(path(r"\\nas", None), PathBuf::from(r"\\nas"));
        assert_eq!(resolve("https://example.com/a", None), Some(Target::Link("https://example.com/a".into())));
        assert_eq!(resolve("www.example.com", None), Some(Target::Link("https://www.example.com".into())));
        assert_eq!(resolve("ms-settings:display", None), Some(Target::Link("ms-settings:display".into())));
        assert_eq!(resolve(r"C:\no such folder", None), None);
    }

    #[test]
    fn programs() {
        let Some(Target::Run(p, a)) = resolve("cmd /k dir", None) else { panic!() };
        assert!(p.to_lowercase().ends_with(r"\cmd.exe") && a == "/k dir");
        let Some(Target::Run(p, a)) = resolve(r#""%windir%\system32\cmd.exe" /k"#, None) else { panic!() };
        assert!(p.to_lowercase().ends_with(r"\cmd.exe") && a == "/k");
        assert!(matches!(resolve("devmgmt.msc", None), Some(Target::Run(..))));
        assert_eq!(resolve("nosuchprogram", None), None);
    }

    #[test]
    fn while_typing() {
        let dir = |p: PathBuf| format!("{}\\", p.display());
        assert_eq!(typed("%appdata%", None), (dir(env("APPDATA")), String::new()));
        assert_eq!(typed(r"%appdata%\Mic", None), (dir(env("APPDATA")), "Mic".into()));
        assert_eq!(typed("%appd", None), (String::new(), "%appd".into()));
        assert_eq!(typed("shell:appdata", None), (dir(env("APPDATA")), String::new()));
        assert_eq!(typed(r"shell:appdata\Mic", None), (dir(env("APPDATA")), "Mic".into()));
        assert_eq!(typed(r"C:\Win", None), (r"C:\".into(), "Win".into()));
        assert_eq!(typed("loo", None), (String::new(), "loo".into()));
        assert_eq!(typed(r"System32\dr", Some(&env("WINDIR"))), (dir(env("WINDIR").join("System32")), "dr".into()));
    }
}
