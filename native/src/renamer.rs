//! Renaming many files at once (the explorer's Rename with several picked, `app/batchrename.rs`): what each new
//! name would be, worked out as the options change so the card can show them all before anything is touched, and
//! why one can't be used (a name Windows refuses, two the same, one already taken). Pure: no disk access here but
//! what the caller hands in (the names already in each folder).
//!
//! Find empty: Replace with is each whole name (the extension kept unless Include extension). Find given: every
//! match is replaced, as text or (Regular expression) as a regex whose replacement may name groups ($1, ${name}).
//! Replace with's tokens are filled in per item before that: {n} counts up from 1 in the list's order ({nn} 01, 02,
//! {nnn} 001...), {name} the old name without its extension, {ext} the extension, {date} the date taken (a photo's,
//! else modified) as 2026-11-20, {folder} the folder it's in. Then the case change, if any.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Case {
    #[default]
    AsIs,
    Lower,
    Upper,
    /// Each word's first letter upper case, the rest lower.
    Title,
}

impl Case {
    pub fn next(self) -> Case {
        match self {
            Case::AsIs => Case::Lower,
            Case::Lower => Case::Upper,
            Case::Upper => Case::Title,
            Case::Title => Case::AsIs,
        }
    }

    /// Its word in a settings line.
    fn key(self) -> &'static str {
        match self {
            Case::AsIs => "as-is",
            Case::Lower => "lower",
            Case::Upper => "upper",
            Case::Title => "title",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Case::AsIs => "Case as is",
            Case::Lower => "lowercase",
            Case::Upper => "UPPERCASE",
            Case::Title => "Title Case",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub find: String,
    pub replace: String,
    pub match_case: bool,
    pub regex: bool,
    /// The extension is part of what's matched and replaced (folders always are whole).
    pub extension: bool,
    pub case: Case,
}

impl Options {
    /// The settings line's value: `key=value` parts between tabs, the texts escaped (backslash, tab, line breaks)
    /// so a regex's backslashes come back as they went.
    pub fn to_line(&self) -> String {
        let b = |v: bool| if v { "1" } else { "0" };
        [
            format!("find={}", escape(&self.find)),
            format!("replace={}", escape(&self.replace)),
            format!("match_case={}", b(self.match_case)),
            format!("regex={}", b(self.regex)),
            format!("extension={}", b(self.extension)),
            format!("case={}", self.case.key()),
        ]
        .join("\t")
    }

    /// Reads `to_line`'s value (parts it doesn't know are skipped, missing ones keep the default).
    pub fn from_line(line: &str) -> Options {
        let mut o = Options::default();
        for part in line.split('\t') {
            let Some((k, v)) = part.split_once('=') else { continue };
            match k {
                "find" => o.find = unescape(v),
                "replace" => o.replace = unescape(v),
                "match_case" => o.match_case = v == "1",
                "regex" => o.regex = v == "1",
                "extension" => o.extension = v == "1",
                "case" => o.case = [Case::AsIs, Case::Lower, Case::Upper, Case::Title].into_iter().find(|c| c.key() == v).unwrap_or_default(),
                _ => {}
            }
        }
        o
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// A saved set of options with a name (the rename page's sidebar, `rename_preset=` lines).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub opts: Options,
}

/// How many presets there can be.
pub const MAX_PRESETS: usize = 100;

impl Preset {
    pub fn to_line(&self) -> String {
        format!("name={}\t{}", escape(&self.name.replace(['\t', '\n', '\r'], " ")), self.opts.to_line())
    }

    /// None without a name.
    pub fn from_line(line: &str) -> Option<Preset> {
        let name = line.split('\t').find_map(|p| p.strip_prefix("name=")).map(unescape).filter(|n| !n.trim().is_empty())?;
        Some(Preset { name, opts: Options::from_line(line) })
    }
}

/// The presets Looker starts with.
pub fn presets() -> Vec<Preset> {
    let p = |name: &str, find: &str, replace: &str, case: Case| Preset { name: name.into(), opts: Options { find: find.into(), replace: replace.into(), case, ..Options::default() } };
    vec![
        p("Find and replace", "", "", Case::AsIs),
        p("Folder and number", "", "{folder} {nn}", Case::AsIs),
        p("Date first", "", "{date} {name}", Case::AsIs),
        p("Spaces to dashes", " ", "-", Case::AsIs),
        p("Lowercase", "", "", Case::Lower),
    ]
}

/// One item to rename.
#[derive(Clone, Debug)]
pub struct Item {
    pub path: PathBuf,
    pub is_dir: bool,
    /// The date for {date}: (year, month, day).
    pub date: (u16, u16, u16),
}

impl Item {
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    /// Empty, a character Windows refuses, a reserved name, ending in a dot or space.
    Invalid,
    /// Another of these gets the same name in the same folder.
    Duplicate,
    /// Something else in the folder already has it.
    Taken,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Problem::Invalid => "not a name Windows allows",
            Problem::Duplicate => "two would have this name",
            Problem::Taken => "already taken in this folder",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub new: String,
    pub problem: Option<Problem>,
}

impl Planned {
    pub fn changed(&self, old: &str) -> bool {
        self.new != old
    }
}

/// The new name for each item (in order), or why the options can't be used at all (a regex that doesn't parse).
/// `existing`: the lower-cased names in each folder (keyed by `key(folder)`), for clashes with what isn't renamed.
pub fn plan(items: &[Item], o: &Options, existing: &HashMap<String, HashSet<String>>) -> Result<Vec<Planned>, String> {
    let re = if o.regex && !o.find.is_empty() {
        let pattern = if o.match_case { o.find.clone() } else { format!("(?i){}", o.find) };
        Some(regex::Regex::new(&pattern).map_err(|e| regex_error(&e))?)
    } else {
        None
    };
    let replace = if re.is_some() { group_refs(&o.replace) } else { o.replace.clone() };
    let mut out: Vec<Planned> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let old = it.name();
            let whole = o.extension || it.is_dir;
            let (stem, ext) = split(&old, whole);
            let fill = |s: &str| tokens(s, i + 1, it, stem, ext, re.is_some());
            let mut new_stem = if o.find.is_empty() {
                if replace.is_empty() { stem.to_string() } else { fill(&replace) }
            } else if let Some(re) = &re {
                re.replace_all(stem, fill(&replace).as_str()).into_owned()
            } else {
                replace_text(stem, &o.find, &fill(&replace), o.match_case)
            };
            new_stem = change_case(&new_stem, o.case);
            let new = if ext.is_empty() { new_stem } else { format!("{new_stem}.{ext}") };
            Planned { new, problem: None }
        })
        .collect();
    // Problems: invalid names, then two of these alike, then something else there already.
    let sources: HashSet<(String, String)> = items.iter().map(|it| (folder_key(&it.path), it.name().to_lowercase())).collect();
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        let p = &out[i];
        let k = (folder_key(&it.path), p.new.to_lowercase());
        if p.new != it.name() && !valid(&p.new) {
            out[i].problem = Some(Problem::Invalid);
            continue;
        }
        if let Some(&j) = seen.get(&k) {
            out[i].problem = Some(Problem::Duplicate);
            out[j].problem.get_or_insert(Problem::Duplicate);
            continue;
        }
        seen.insert(k.clone(), i);
        // Taken by something that isn't being renamed (one of these may move out of the way: a swap is fine).
        let own = it.name().to_lowercase() == k.1;
        if !own && !sources.contains(&k) && existing.get(&k.0).is_some_and(|names| names.contains(&k.1)) {
            out[i].problem = Some(Problem::Taken);
        }
    }
    Ok(out)
}

/// The key `plan` looks folders up by.
pub fn folder_key(p: &Path) -> String {
    p.parent().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The name's parts: (stem, extension), or the whole name and "" when `whole`.
fn split(name: &str, whole: bool) -> (&str, &str) {
    if whole {
        return (name, "");
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    }
}

fn regex_error(e: &regex::Error) -> String {
    // The parser's message is several lines with a caret; its last line says what's wrong.
    let s = e.to_string();
    let last = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    let last = last.trim().trim_start_matches("error:").trim();
    if last.is_empty() { "That isn't a regular expression".into() } else { format!("Regular expression: {last}") }
}

/// A regex replacement with its groups in braces: `$2_$1` is group 2, a `_` and group 1 (the regex crate reads a group
/// called "2_"), and a token's number after one stays apart from it (`$1{nn}`).
fn group_refs(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut rest = s;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if after.starts_with('$') {
            out.push_str("$$");
            rest = &after[1..];
            continue;
        }
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let word = after.len() - after.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_').len();
        let n = if digits > 0 { digits } else { word };
        if n > 0 {
            out.push_str(&format!("${{{}}}", &after[..n]));
        } else {
            out.push('$');
        }
        rest = &after[n..];
    }
    out.push_str(rest);
    out
}

/// Replace with's tokens filled in for item number `n` ({nn}: at least two digits). In a regex replacement every
/// `$` that came from a file's own name is doubled, so it stays a `$`.
fn tokens(s: &str, n: usize, it: &Item, stem: &str, ext: &str, for_regex: bool) -> String {
    let lit = |v: &str| if for_regex { v.replace('$', "$$") } else { v.to_string() };
    let mut out = String::new();
    let mut rest = s;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let word = &after[..close];
        // A group's braces in a regex replacement (`${1}`), not a token.
        let dollars = rest[..open].len() - rest[..open].trim_end_matches('$').len();
        let value = if for_regex && dollars % 2 == 1 {
            None
        } else if !word.is_empty() && word.chars().all(|c| c == 'n') {
            Some(format!("{n:0w$}", w = word.len()))
        } else {
            match word {
                "name" => Some(lit(stem)),
                "ext" => Some(lit(ext)),
                "date" => Some(format!("{:04}-{:02}-{:02}", it.date.0, it.date.1, it.date.2)),
                "folder" => Some(lit(&it.path.parent().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default())),
                _ => None,
            }
        };
        match value {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[open..open + close + 2]),
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Every `find` in `s` replaced by `with`, ignoring case unless `match_case`.
fn replace_text(s: &str, find: &str, with: &str, match_case: bool) -> String {
    if match_case {
        return s.replace(find, with);
    }
    // Case-insensitively, matching char by char (lower-casing can change lengths, so not by byte offsets).
    let fl: Vec<char> = find.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let mut j = i;
        let mut k = 0;
        let mut lowered: Vec<char> = Vec::new();
        while k < fl.len() && j < chars.len() {
            lowered.extend(chars[j].1.to_lowercase());
            j += 1;
            if lowered.len() >= fl.len() {
                break;
            }
            k = lowered.len();
        }
        if lowered == fl {
            out.push_str(with);
            i = j;
        } else {
            out.push(chars[i].1);
            i += 1;
        }
    }
    out
}

fn change_case(s: &str, case: Case) -> String {
    match case {
        Case::AsIs => s.to_string(),
        Case::Lower => s.to_lowercase(),
        Case::Upper => s.to_uppercase(),
        Case::Title => {
            let mut out = String::new();
            let mut start = true;
            for c in s.chars() {
                if c.is_alphanumeric() || c == '\'' {
                    if start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    start = false;
                } else {
                    out.push(c);
                    start = true;
                }
            }
            out
        }
    }
}

/// Whether Windows takes `name` as a file name.
pub fn valid(name: &str) -> bool {
    if name.is_empty() || name.ends_with('.') || name.ends_with(' ') || name.encode_utf16().count() > 255 {
        return false;
    }
    if name.chars().any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return false;
    }
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.as_bytes()[3].is_ascii_digit() && base.as_bytes()[3] != b'0');
    !reserved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_and_presets_round_trip() {
        let o = Options { find: "(\\d+)\tx\\".into(), replace: "a=b\n{nn}\r".into(), match_case: true, regex: true, extension: false, case: Case::Title };
        assert!(!o.to_line().contains(['\n', '\r']));
        assert_eq!(Options::from_line(&o.to_line()), o);
        for p in presets() {
            assert_eq!(Preset::from_line(&p.to_line()), Some(p));
        }
        assert_eq!(Preset::from_line("find=x"), None);
        assert_eq!(Options::from_line(""), Options::default());
    }

    fn items(names: &[&str]) -> Vec<Item> {
        names.iter().map(|n| Item { path: PathBuf::from(format!(r"C:\p\{n}")), is_dir: !n.contains('.'), date: (2026, 11, 20) }).collect()
    }

    fn names(items: &[Item], o: &Options) -> Vec<String> {
        plan(items, o, &HashMap::new()).unwrap().into_iter().map(|p| p.new).collect()
    }

    #[test]
    fn numbers_whole_names() {
        let it = items(&["IMG_1.jpg", "IMG_2.JPG", "notes.txt"]);
        let o = Options { replace: "Holiday {nn}".into(), ..Default::default() };
        assert_eq!(names(&it, &o), ["Holiday 01.jpg", "Holiday 02.JPG", "Holiday 03.txt"]);
        let o = Options { replace: "{date} {name} {nnn}".into(), ..Default::default() };
        assert_eq!(names(&it, &o)[0], "2026-11-20 IMG_1 001.jpg");
    }

    #[test]
    fn finds_and_replaces() {
        let it = items(&["IMG_0001.jpg", "img_0002.jpg", "Photo.IMG.jpg"]);
        let o = Options { find: "img_".into(), replace: "Trip ".into(), ..Default::default() };
        assert_eq!(names(&it, &o), ["Trip 0001.jpg", "Trip 0002.jpg", "Photo.IMG.jpg"]);
        let o = Options { find: "img_".into(), replace: "Trip ".into(), match_case: true, ..Default::default() };
        assert_eq!(names(&it, &o), ["IMG_0001.jpg", "Trip 0002.jpg", "Photo.IMG.jpg"]);
        let o = Options { find: "jpg".into(), replace: "jpeg".into(), extension: true, ..Default::default() };
        assert_eq!(names(&it, &o)[0], "IMG_0001.jpeg");
        let o = Options { find: r"(\w+)_(\d+)".into(), replace: "$2-$1".into(), regex: true, ..Default::default() };
        assert_eq!(names(&it, &o)[0], "0001-IMG.jpg");
        // A group next to a letter, a digit or `_`, a named one, a token after one, and a `$` of its own.
        let re = |find: &str, replace: &str| names(&it, &Options { find: find.into(), replace: replace.into(), regex: true, ..Default::default() })[0].clone();
        assert_eq!(re(r"(\w+)_(\d+)", "$2_$1"), "0001_IMG.jpg");
        assert_eq!(re(r"(\w+)_(\d+)", "$1x$2"), "IMGx0001.jpg");
        assert_eq!(re(r"(\w+)_\d+", "$1{nn}"), "IMG01.jpg");
        assert_eq!(re(r"(?<what>\w+)_(\d+)", "$2 ${what}$what"), "0001 IMGIMG.jpg");
        assert_eq!(re(r"(\w+)_(\d+)", "$$$2 {name}"), "$0001 IMG_0001.jpg");
        let o = Options { find: "(".into(), regex: true, ..Default::default() };
        assert!(plan(&it, &o, &HashMap::new()).is_err());
        let o = Options { case: Case::Title, ..Default::default() };
        assert_eq!(names(&items(&["the BIG day.JPG"]), &o)[0], "The Big Day.JPG");
    }

    #[test]
    fn long_names_count_as_windows_does() {
        assert!(valid(&"\u{5199}".repeat(255)) && !valid(&"\u{5199}".repeat(256)));
        assert!(!valid(&"\u{1F600}".repeat(128)), "two units each");
    }

    #[test]
    fn finds_problems() {
        let it = items(&["a.jpg", "b.jpg", "c.jpg"]);
        let o = Options { replace: "same".into(), ..Default::default() };
        assert!(plan(&it, &o, &HashMap::new()).unwrap().iter().all(|p| p.problem == Some(Problem::Duplicate)));
        let o = Options { replace: "x:y".into(), ..Default::default() };
        assert_eq!(plan(&it[..1], &o, &HashMap::new()).unwrap()[0].problem, Some(Problem::Invalid));
        let o = Options { replace: "CON".into(), ..Default::default() };
        assert_eq!(plan(&it[..1], &o, &HashMap::new()).unwrap()[0].problem, Some(Problem::Invalid));
        // Taken by a file that isn't renamed; a swap between two that are is fine.
        let existing: HashMap<String, HashSet<String>> = [(r"c:\p".to_string(), ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].map(String::from).into())].into();
        let o = Options { find: "a".into(), replace: "d".into(), ..Default::default() };
        assert_eq!(plan(&it, &o, &existing).unwrap()[0].problem, Some(Problem::Taken));
        let o = Options { find: "a".into(), replace: "b".into(), ..Default::default() };
        let swap = plan(&it[..1], &o, &existing).unwrap();
        assert_eq!(swap[0].problem, Some(Problem::Taken));
        // a -> b while b stays b: two named b.
        let both = plan(&it[..2], &o, &existing).unwrap();
        assert_eq!((both[0].problem, both[1].problem), (Some(Problem::Duplicate), Some(Problem::Duplicate)));
        // Only case changes: never a clash with itself.
        let o = Options { case: Case::Upper, ..Default::default() };
        assert!(plan(&it, &o, &existing).unwrap().iter().all(|p| p.problem.is_none()));
    }
}
