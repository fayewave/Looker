//! Code files in the text editor: the formats Looker opens as text that are data or config,
//! coloured as they're read (keys, strings, numbers, true/false/null, punctuation, comments, tags) and checked
//! for mistakes by a real parser.
//!
//! The colouring is a small hand-written lexer per format, one line at a time: each line starts in the state
//! the line before left (inside a block comment, a multi-line string, a YAML block scalar, a quoted CSV field),
//! so only the lines on screen are ever lexed, with the states before them kept by the view (`TextView`).
//! Spans are in UTF-16 units from the line's start: what DirectWrite's layouts take.
//!
//! The checks are the formats' own parsers (serde_json, roxmltree, toml, yaml-rust2), plus Looker's for
//! KeyValues (braces and quotes), INI (sections and quotes) and CSV (every row as wide as the header). They run
//! on a thread of their own (`Checker`), a moment after typing stops. Problems are ranges of the document's
//! UTF-16 units.

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Json,
    Xml,
    Yaml,
    Toml,
    /// INI and .cfg (Windows' and Source's console configs alike).
    Ini,
    /// Valve's KeyValues: .vdf, .vmt, and .qc model scripts.
    KeyValues,
    Csv,
    Tsv,
    /// JSON with comments and trailing commas (VS Code's settings).
    Jsonc,
    /// Code (code.rs): coloured, and checked for brackets and strings where the language allows (`checked`).
    Html,
    Css,
    /// SCSS and LESS: CSS with // comments.
    Scss,
    Rust,
    Python,
    JavaScript,
    /// JSX and TSX: JavaScript/TypeScript, but their markup's text (apostrophes) isn't checked.
    Jsx,
    TypeScript,
    Tsx,
    C,
    Cpp,
    CSharp,
    Java,
    Kotlin,
    Swift,
    Go,
    Php,
    Lua,
    Ruby,
    Shell,
    PowerShell,
    Batch,
    Sql,
    /// HLSL and GLSL.
    Shader,
}

impl Lang {
    pub fn of(path: &Path) -> Option<Lang> {
        let e = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match e.as_str() {
            "json" => Lang::Json,
            "xml" => Lang::Xml,
            "yaml" | "yml" => Lang::Yaml,
            "toml" => Lang::Toml,
            "ini" | "cfg" => Lang::Ini,
            "vdf" | "vmt" | "qc" => Lang::KeyValues,
            "csv" => Lang::Csv,
            "tsv" => Lang::Tsv,
            "jsonc" => Lang::Jsonc,
            "xaml" => Lang::Xml,
            "html" | "htm" => Lang::Html,
            "css" => Lang::Css,
            "scss" | "less" => Lang::Scss,
            "rs" => Lang::Rust,
            "py" | "pyw" => Lang::Python,
            "js" | "mjs" | "cjs" => Lang::JavaScript,
            "jsx" => Lang::Jsx,
            "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "c" | "h" => Lang::C,
            "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "hh" => Lang::Cpp,
            "cs" => Lang::CSharp,
            "java" => Lang::Java,
            "kt" | "kts" => Lang::Kotlin,
            "swift" => Lang::Swift,
            "go" => Lang::Go,
            "php" => Lang::Php,
            "lua" => Lang::Lua,
            "rb" => Lang::Ruby,
            "sh" | "bash" | "zsh" => Lang::Shell,
            "ps1" | "psm1" | "psd1" => Lang::PowerShell,
            "bat" | "cmd" => Lang::Batch,
            "sql" => Lang::Sql,
            "hlsl" | "glsl" => Lang::Shader,
            _ => return None,
        })
    }

    /// Checked at all: the data formats fully, code for its brackets and strings (not where markup, heredocs,
    /// `case` patterns or regexes make that guesswork).
    pub fn checked(self) -> bool {
        !matches!(self, Lang::Html | Lang::Php | Lang::Ruby | Lang::Shell | Lang::Batch | Lang::Jsx | Lang::Tsx)
    }

    /// Checked by a real parser (else only brackets and strings).
    pub fn full_check(self) -> bool {
        matches!(self, Lang::Json | Lang::Jsonc | Lang::Xml | Lang::Yaml | Lang::Toml | Lang::Ini | Lang::KeyValues | Lang::Csv | Lang::Tsv)
    }

    fn spec(self) -> Option<&'static crate::code::Spec> {
        use crate::code::*;
        Some(match self {
            Lang::Rust => &RUST,
            Lang::Python => &PYTHON,
            Lang::JavaScript | Lang::Jsx => &JAVASCRIPT,
            Lang::TypeScript | Lang::Tsx => &TYPESCRIPT,
            Lang::C => &C,
            Lang::Cpp => &CPP,
            Lang::CSharp => &CSHARP,
            Lang::Java => &JAVA,
            Lang::Kotlin => &KOTLIN,
            Lang::Swift => &SWIFT,
            Lang::Go => &GO,
            Lang::Lua => &LUA,
            Lang::Ruby => &RUBY,
            Lang::Shell => &SHELL,
            Lang::PowerShell => &POWERSHELL,
            Lang::Sql => &SQL,
            Lang::Shader => &SHADER,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Lang::Json => "JSON",
            Lang::Xml => "XML",
            Lang::Yaml => "YAML",
            Lang::Toml => "TOML",
            Lang::Ini => "INI",
            Lang::KeyValues => "KeyValues",
            Lang::Csv => "CSV",
            Lang::Tsv => "TSV",
            Lang::Jsonc => "JSON with comments",
            Lang::Html => "HTML",
            Lang::Css => "CSS",
            Lang::Scss => "SCSS",
            Lang::Rust => "Rust",
            Lang::Python => "Python",
            Lang::JavaScript => "JavaScript",
            Lang::Jsx => "JSX",
            Lang::TypeScript => "TypeScript",
            Lang::Tsx => "TSX",
            Lang::C => "C",
            Lang::Cpp => "C++",
            Lang::CSharp => "C#",
            Lang::Java => "Java",
            Lang::Kotlin => "Kotlin",
            Lang::Swift => "Swift",
            Lang::Go => "Go",
            Lang::Php => "PHP",
            Lang::Lua => "Lua",
            Lang::Ruby => "Ruby",
            Lang::Shell => "Shell",
            Lang::PowerShell => "PowerShell",
            Lang::Batch => "Batch",
            Lang::Sql => "SQL",
            Lang::Shader => "Shader",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    Key,
    Str,
    Num,
    /// true, false, null (and YAML's and INI's yes/no/on/off), XML entities, KeyValues' [$conditions].
    Lit,
    Punct,
    Comment,
    /// XML element names; YAML anchors, aliases and tags.
    Tag,
    /// XML attribute names.
    Attr,
    /// [sections] of INI and TOML.
    Section,
    /// A CSV/TSV column (its number), each its own colour.
    Col(u8),
    /// A CSV/TSV header row's column.
    Head(u8),
    /// Code's keywords, types and called names.
    Keyword,
    Type,
    Func,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Span {
    pub a: usize,
    pub b: usize,
    pub tok: Tok,
}

/// What a line leaves for the next: 0 is plain.
pub type State = u32;

/// One line's spans (`u` without its line break), from the state the line before left; returns the state it
/// leaves.
pub fn lex(lang: Lang, u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    lex_checked(lang, u, st, out, None)
}

/// `lex`, noting strings code leaves open where its language doesn't let them run on.
pub fn lex_checked(lang: Lang, u: &[u16], st: State, out: &mut Vec<Span>, issues: Option<&mut Vec<(usize, &'static str)>>) -> State {
    if lang == Lang::Sql && st & S_ESCAPES != 0 {
        return S_ESCAPES | crate::code::lex(&crate::code::SQL_ESCAPED, u, st & !S_ESCAPES, out, issues);
    }
    if let Some(spec) = lang.spec() {
        return crate::code::lex(spec, u, st, out, issues);
    }
    match lang {
        Lang::Json | Lang::Jsonc => json(u, st, out),
        Lang::Xml => xml(u, st, false, out),
        Lang::Html => html(u, st, out),
        Lang::Php => crate::code::php(u, st, out),
        Lang::Css => crate::code::css(u, st, false, out),
        Lang::Scss => crate::code::css(u, st, true, out),
        Lang::Batch => crate::code::batch(u, out),
        Lang::Yaml => yaml(u, st, out),
        Lang::Toml => toml_line(u, st, out),
        Lang::Ini => ini(u, out),
        Lang::KeyValues => keyvalues(u, out),
        Lang::Csv => csv(u, st, true, out),
        Lang::Tsv => csv(u, st, false, out),
        _ => 0,
    }
}

/// The language a Markdown fence's info string names (```rust, ```py, ```c++ {.class}), by name or extension.
pub fn fence_lang(info: &[u16]) -> Option<Lang> {
    let info = String::from_utf16_lossy(info);
    let word = info.trim().trim_start_matches(['{', '.']).split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == '}').next()?.to_ascii_lowercase();
    let ext = match word.as_str() {
        "" => return None,
        "rust" => "rs",
        "python" | "python3" | "py3" => "py",
        "javascript" | "node" | "js" => "js",
        "typescript" => "ts",
        "csharp" | "c#" => "cs",
        "c++" => "cpp",
        "objc" | "objective-c" => "c",
        "shell" | "bash" | "zsh" | "sh" => "sh",
        "powershell" | "pwsh" | "ps" => "ps1",
        "batch" | "bat" | "cmd" | "dos" => "bat",
        "golang" => "go",
        "kotlin" => "kt",
        "ruby" => "rb",
        "svg" | "xhtml" | "plist" => "xml",
        "json5" => "jsonc",
        "yml" => "yaml",
        "vdf" | "keyvalues" | "vmt" => "vdf",
        "dosini" | "conf" | "properties" => "ini",
        w => w,
    };
    Lang::of(Path::new(&format!("x.{ext}")))
}

/// The brackets a caret matches: (open, close).
pub const BRACKETS: [(u16, u16); 3] = [(b'(' as u16, b')' as u16), (b'[' as u16, b']' as u16), (b'{' as u16, b'}' as u16)];

// --- Small helpers over UTF-16 ------------------------------------------------------------------------

fn at(u: &[u16], i: usize, c: u8) -> bool {
    u.get(i) == Some(&(c as u16))
}

fn starts(u: &[u16], i: usize, s: &[u8]) -> bool {
    i + s.len() <= u.len() && s.iter().enumerate().all(|(k, &c)| u[i + k] == c as u16)
}

fn find(u: &[u16], from: usize, s: &[u8]) -> Option<usize> {
    (from..u.len()).find(|&i| starts(u, i, s))
}

fn ws(c: u16) -> bool {
    c == b' ' as u16 || c == b'\t' as u16 || c == b'\r' as u16
}

fn skip_ws(u: &[u16], mut i: usize) -> usize {
    while i < u.len() && ws(u[i]) {
        i += 1;
    }
    i
}

fn digit(c: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&c)
}

fn alpha(c: u16) -> bool {
    (b'a' as u16..=b'z' as u16).contains(&c) || (b'A' as u16..=b'Z' as u16).contains(&c)
}

fn word_char(c: u16) -> bool {
    alpha(c) || digit(c) || c == b'_' as u16 || c > 127
}

fn push(out: &mut Vec<Span>, a: usize, b: usize, tok: Tok) {
    if b > a {
        out.push(Span { a, b, tok });
    }
}

/// After a string opened by `q` at `i`: the index past its closing quote, honouring backslash escapes when
/// `escapes` (or the line's end, unclosed).
fn quoted(u: &[u16], i: usize, q: u16, escapes: bool) -> (usize, bool) {
    let mut j = i + 1;
    while j < u.len() {
        if escapes && u[j] == b'\\' as u16 {
            j += 2;
            continue;
        }
        if u[j] == q {
            return (j + 1, true);
        }
        j += 1;
    }
    (u.len(), false)
}

/// YAML's and TOML's literal strings, where a doubled quote is the escape ('it''s').
fn quoted_doubling(u: &[u16], i: usize, q: u16) -> (usize, bool) {
    let mut j = i + 1;
    while j < u.len() {
        if u[j] == q {
            if u.get(j + 1) == Some(&q) {
                j += 2;
                continue;
            }
            return (j + 1, true);
        }
        j += 1;
    }
    (u.len(), false)
}

fn lower(u: &[u16]) -> String {
    String::from_utf16_lossy(u).to_ascii_lowercase()
}

/// A number as YAML, TOML and INI write them (ints, floats, hex, 1_000, .5, +inf).
fn is_number(w: &[u16]) -> bool {
    let s = lower(w);
    let s = s.strip_prefix(['+', '-']).unwrap_or(&s);
    if matches!(s, "inf" | ".inf" | "nan" | ".nan") {
        return true;
    }
    if let Some(h) = s.strip_prefix("0x") {
        return !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit() || c == '_');
    }
    if let Some(o) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0b")) {
        return !o.is_empty() && o.chars().all(|c| c.is_ascii_digit() || c == '_');
    }
    let mut digits = false;
    for (k, c) in s.chars().enumerate() {
        match c {
            '0'..='9' => digits = true,
            '_' | '.' => {}
            'e' if digits => {}
            '+' | '-' if k > 0 && s.as_bytes()[k - 1] == b'e' => {}
            _ => return false,
        }
    }
    digits
}

// --- JSON ---------------------------------------------------------------------------------------------

const IN_COMMENT: State = 1;

fn json(u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut i = 0;
    if st == IN_COMMENT {
        match find(u, 0, b"*/") {
            Some(e) => {
                push(out, 0, e + 2, Tok::Comment);
                i = e + 2;
            }
            None => {
                push(out, 0, n, Tok::Comment);
                return IN_COMMENT;
            }
        }
    }
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if c == b'"' as u16 {
            let (e, _) = quoted(u, i, c, true);
            let after = skip_ws(u, e);
            push(out, i, e, if at(u, after, b':') { Tok::Key } else { Tok::Str });
            i = e;
        } else if starts(u, i, b"//") {
            push(out, i, n, Tok::Comment);
            break;
        } else if starts(u, i, b"/*") {
            match find(u, i + 2, b"*/") {
                Some(e) => {
                    push(out, i, e + 2, Tok::Comment);
                    i = e + 2;
                }
                None => {
                    push(out, i, n, Tok::Comment);
                    return IN_COMMENT;
                }
            }
        } else if b"{}[],:".contains(&(c as u8)) && c < 128 {
            push(out, i, i + 1, Tok::Punct);
            i += 1;
        } else if digit(c) || c == b'-' as u16 {
            let s = i;
            i += 1;
            while i < n && (digit(u[i]) || b".eE+-".iter().any(|&x| u[i] == x as u16)) {
                i += 1;
            }
            push(out, s, i, Tok::Num);
        } else if word_char(c) {
            let s = i;
            while i < n && word_char(u[i]) {
                i += 1;
            }
            if matches!(String::from_utf16_lossy(&u[s..i]).as_str(), "true" | "false" | "null") {
                push(out, s, i, Tok::Lit);
            }
        } else {
            i += 1;
        }
    }
    0
}

// --- XML ----------------------------------------------------------------------------------------------

const X_COMMENT: State = 1;
const X_CDATA: State = 2;
const X_TAG: State = 3;
const X_DQ: State = 4;
const X_SQ: State = 5;
/// HTML: inside a <script> or <style> tag, then its raw text (no tags in it).
const X_TAG_SCRIPT: State = 6;
const X_TAG_STYLE: State = 7;
const X_RAW_SCRIPT: State = 8;
const X_RAW_STYLE: State = 9;

fn xml_name(c: u16) -> bool {
    !ws(c) && !b"<>/=?!\"'".iter().any(|&x| c == x as u16)
}

pub fn html(u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    xml(u, st, true, out)
}

fn xml(u: &[u16], mut st: State, html: bool, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut i = 0;
    while i < n {
        match st {
            X_RAW_SCRIPT | X_RAW_STYLE => {
                let end: &[u8] = if st == X_RAW_SCRIPT { b"</script" } else { b"</style" };
                match (i..n).find(|&j| j + end.len() <= n && end.iter().enumerate().all(|(k, &c)| u[j + k] < 128 && (u[j + k] as u8).eq_ignore_ascii_case(&c))) {
                    Some(e) => {
                        i = e;
                        st = 0;
                    }
                    None => return st,
                }
            }
            X_COMMENT => match find(u, i, b"-->") {
                Some(e) => {
                    push(out, i, e + 3, Tok::Comment);
                    i = e + 3;
                    st = 0;
                }
                None => {
                    push(out, i, n, Tok::Comment);
                    return X_COMMENT;
                }
            },
            X_CDATA => match find(u, i, b"]]>") {
                Some(e) => {
                    push(out, i, e, Tok::Str);
                    push(out, e, e + 3, Tok::Punct);
                    i = e + 3;
                    st = 0;
                }
                None => {
                    push(out, i, n, Tok::Str);
                    return X_CDATA;
                }
            },
            X_DQ | X_SQ => {
                let q = if st == X_DQ { b'"' } else { b'\'' } as u16;
                match (i..n).find(|&j| u[j] == q) {
                    Some(e) => {
                        push(out, i, e + 1, Tok::Str);
                        i = e + 1;
                        st = X_TAG;
                    }
                    None => {
                        push(out, i, n, Tok::Str);
                        return st;
                    }
                }
            }
            X_TAG | X_TAG_SCRIPT | X_TAG_STYLE => {
                let c = u[i];
                if ws(c) {
                    i += 1;
                } else if c == b'>' as u16 {
                    push(out, i, i + 1, Tok::Punct);
                    i += 1;
                    st = match st {
                        X_TAG_SCRIPT => X_RAW_SCRIPT,
                        X_TAG_STYLE => X_RAW_STYLE,
                        _ => 0,
                    };
                } else if starts(u, i, b"/>") || starts(u, i, b"?>") {
                    push(out, i, i + 2, Tok::Punct);
                    i += 2;
                    st = 0;
                } else if c == b'=' as u16 {
                    push(out, i, i + 1, Tok::Punct);
                    i += 1;
                } else if c == b'"' as u16 || c == b'\'' as u16 {
                    match (i + 1..n).find(|&j| u[j] == c) {
                        Some(e) => {
                            push(out, i, e + 1, Tok::Str);
                            i = e + 1;
                        }
                        None => {
                            push(out, i, n, Tok::Str);
                            return if c == b'"' as u16 { X_DQ } else { X_SQ };
                        }
                    }
                } else if xml_name(c) {
                    let s = i;
                    while i < n && xml_name(u[i]) {
                        i += 1;
                    }
                    push(out, s, i, Tok::Attr);
                } else {
                    i += 1;
                }
            }
            _ => {
                // Text, up to the next tag; entities in it.
                let next = (i..n).find(|&j| u[j] == b'<' as u16).unwrap_or(n);
                let mut k = i;
                while k < next {
                    if u[k] == b'&' as u16 {
                        if let Some(e) = (k + 1..next).take(12).find(|&j| u[j] == b';' as u16) {
                            push(out, k, e + 1, Tok::Lit);
                            k = e + 1;
                            continue;
                        }
                    }
                    k += 1;
                }
                i = next;
                if i >= n {
                    break;
                }
                if starts(u, i, b"<!--") {
                    st = X_COMMENT;
                    continue;
                }
                if starts(u, i, b"<![CDATA[") {
                    push(out, i, i + 9, Tok::Punct);
                    i += 9;
                    st = X_CDATA;
                    continue;
                }
                let open = if starts(u, i, b"</") || starts(u, i, b"<?") || starts(u, i, b"<!") { 2 } else { 1 };
                push(out, i, i + open, Tok::Punct);
                i += open;
                let s = i;
                while i < n && xml_name(u[i]) {
                    i += 1;
                }
                push(out, s, i, Tok::Tag);
                let name = lower(&u[s..i]);
                st = if html && open == 1 && name == "script" {
                    X_TAG_SCRIPT
                } else if html && open == 1 && name == "style" {
                    X_TAG_STYLE
                } else {
                    X_TAG
                };
            }
        }
    }
    st
}

// --- YAML ---------------------------------------------------------------------------------------------

/// Inside a block scalar (| or >): its parent's indent + 1 in the low bits.
const Y_BLOCK: State = 1 << 20;

fn yaml(u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let indent = u.iter().take_while(|&&c| c == b' ' as u16).count();
    let blank = indent == n || u[indent..].iter().all(|&c| ws(c));
    if st & Y_BLOCK != 0 {
        let parent = (st & !Y_BLOCK) as usize - 1;
        if blank {
            return st;
        }
        if indent > parent {
            push(out, indent, n, Tok::Str);
            return st;
        }
    }
    if blank {
        return 0;
    }
    let mut i = indent;
    if at(u, i, b'#') {
        push(out, i, n, Tok::Comment);
        return 0;
    }
    if (starts(u, 0, b"---") || starts(u, 0, b"...")) && (n == 3 || ws(u[3])) {
        push(out, 0, 3, Tok::Punct);
        i = 3;
    }
    // Sequence dashes.
    let mut key_col = indent;
    loop {
        i = skip_ws(u, i);
        if at(u, i, b'-') && (i + 1 == n || ws(u[i + 1])) {
            push(out, i, i + 1, Tok::Punct);
            key_col = i;
            i += 1;
        } else {
            break;
        }
    }
    i = skip_ws(u, i);
    // A key: a plain or quoted scalar before ": " (or ':' ending the line).
    let key_end = if at(u, i, b'"') || at(u, i, b'\'') {
        let (e, _) = if at(u, i, b'"') { quoted(u, i, u[i], true) } else { quoted_doubling(u, i, u[i]) };
        let after = skip_ws(u, e);
        (at(u, after, b':') && (after + 1 == n || ws(u[after + 1]))).then_some((e, after))
    } else if !at(u, i, b'[') && !at(u, i, b'{') && !at(u, i, b'#') {
        (i..n).find(|&j| at(u, j, b':') && (j + 1 == n || ws(u[j + 1]))).filter(|&j| !(i..j).any(|k| at(u, k, b'#') && k > 0 && ws(u[k - 1]))).map(|j| {
            let mut e = j;
            while e > i && ws(u[e - 1]) {
                e -= 1;
            }
            (e, j)
        })
    } else {
        None
    };
    if let Some((e, colon)) = key_end {
        push(out, i, e, Tok::Key);
        push(out, colon, colon + 1, Tok::Punct);
        // A block scalar's lines are indented past its key.
        key_col = i;
        i = colon + 1;
    }
    yaml_value(u, i, key_col, out)
}

/// The rest of a YAML line after its key: scalars, flow collections, comments, a block scalar's indicator.
fn yaml_value(u: &[u16], mut i: usize, key_col: usize, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut depth = 0;
    i = skip_ws(u, i);
    // | or > (with -, + or an indent) alone: the lines after are the text.
    if at(u, i, b'|') || at(u, i, b'>') {
        let mut e = i + 1;
        while e < n && (at(u, e, b'-') || at(u, e, b'+') || digit(u[e])) {
            e += 1;
        }
        let rest = skip_ws(u, e);
        if rest == n || at(u, rest, b'#') {
            push(out, i, e, Tok::Punct);
            if rest < n {
                push(out, rest, n, Tok::Comment);
            }
            return Y_BLOCK | (key_col as State + 1);
        }
    }
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if c == b'#' as u16 && (i == 0 || ws(u[i - 1])) {
            push(out, i, n, Tok::Comment);
            break;
        } else if c == b'"' as u16 {
            let (e, _) = quoted(u, i, c, true);
            let after = skip_ws(u, e);
            push(out, i, e, if depth > 0 && at(u, after, b':') { Tok::Key } else { Tok::Str });
            i = e;
        } else if c == b'\'' as u16 {
            let (e, _) = quoted_doubling(u, i, c);
            push(out, i, e, Tok::Str);
            i = e;
        } else if c < 128 && b"[]{},".contains(&(c as u8)) {
            if c == b'[' as u16 || c == b'{' as u16 {
                depth += 1;
            } else if c != b',' as u16 {
                depth -= 1;
            }
            push(out, i, i + 1, Tok::Punct);
            i += 1;
        } else if (c == b'&' as u16 || c == b'*' as u16 || c == b'!' as u16) && i + 1 < n && !ws(u[i + 1]) {
            let s = i;
            while i < n && !ws(u[i]) && !(depth > 0 && b",]}".iter().any(|&x| u[i] == x as u16)) {
                i += 1;
            }
            push(out, s, i, Tok::Tag);
        } else if c == b':' as u16 && (i + 1 == n || ws(u[i + 1])) {
            push(out, i, i + 1, Tok::Punct);
            i += 1;
        } else {
            // A plain scalar: to a comment, or (in a flow collection) a , ] } or ": ".
            let s = i;
            while i < n {
                if ws(u[i]) && at(u, i + 1, b'#') {
                    break;
                }
                if depth > 0 && (b",]}".iter().any(|&x| u[i] == x as u16) || (at(u, i, b':') && (i + 1 == n || ws(u[i + 1])))) {
                    break;
                }
                if depth == 0 && at(u, i, b':') && (i + 1 == n || ws(u[i + 1])) {
                    break;
                }
                i += 1;
            }
            let mut e = i;
            while e > s && ws(u[e - 1]) {
                e -= 1;
            }
            let w = &u[s..e];
            let after = skip_ws(u, i);
            let tok = if depth > 0 && at(u, after, b':') {
                Tok::Key
            } else if matches!(lower(w).as_str(), "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off") {
                Tok::Lit
            } else if is_number(w) {
                Tok::Num
            } else {
                Tok::Str
            };
            push(out, s, e, tok);
            if i == s {
                i += 1;
            }
        }
    }
    0
}

// --- TOML ---------------------------------------------------------------------------------------------

const T_BASIC: State = 1;
const T_LITERAL: State = 2;

/// A line in an array that's a [section] after all (the array was never closed): bare names can't be values.
fn toml_header(u: &[u16]) -> bool {
    let t = lower(u);
    let t = t.split('#').next().unwrap_or("").trim();
    let Some(name) = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) else { return false };
    let name = name.strip_prefix('[').and_then(|t| t.strip_suffix(']')).unwrap_or(name).trim();
    name.starts_with(|c: char| c.is_alphabetic() || c == '_') && !matches!(name, "true" | "false" | "inf" | "nan") && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '"' | '\'' | ' '))
}

/// The state is the string open in the low bits, and how many brackets are from bit 8.
fn toml_line(u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut i = 0;
    let (st, mut depth) = (st & 0xFF, st >> 8);
    if st == T_BASIC || st == T_LITERAL {
        let close: &[u8] = if st == T_BASIC { b"\"\"\"" } else { b"'''" };
        match toml_ml_end(u, 0, close, st == T_BASIC) {
            Some(e) => {
                push(out, 0, e, Tok::Str);
                i = e;
            }
            None => {
                push(out, 0, n, Tok::Str);
                return st | (depth << 8);
            }
        }
        return toml_value(u, i, depth, out);
    }
    if depth > 0 && toml_header(u) {
        depth = 0;
    }
    if depth > 0 {
        return toml_value(u, 0, depth, out);
    }
    i = skip_ws(u, i);
    if at(u, i, b'#') {
        push(out, i, n, Tok::Comment);
        return 0;
    }
    if at(u, i, b'[') {
        let mut e = i;
        let mut q = None;
        while e < n {
            let c = u[e];
            if let Some(qc) = q {
                if c == qc {
                    q = None;
                }
            } else if c == b'"' as u16 || c == b'\'' as u16 {
                q = Some(c);
            } else if c == b']' as u16 {
                e += 1;
                if at(u, e, b']') {
                    e += 1;
                }
                break;
            } else if c == b'#' as u16 {
                break;
            }
            e += 1;
        }
        push(out, i, e, Tok::Section);
        let rest = skip_ws(u, e);
        if at(u, rest, b'#') {
            push(out, rest, n, Tok::Comment);
        }
        return 0;
    }
    if let Some(eq) = toml_key_end(u, i) {
        let mut e = eq;
        while e > i && ws(u[e - 1]) {
            e -= 1;
        }
        push(out, i, e, Tok::Key);
        push(out, eq, eq + 1, Tok::Punct);
        i = eq + 1;
    }
    toml_value(u, i, 0, out)
}

/// Where a key (bare, quoted, dotted) ends at its '=', if the line has one outside quotes.
fn toml_key_end(u: &[u16], from: usize) -> Option<usize> {
    let mut j = from;
    while j < u.len() {
        let c = u[j];
        if c == b'"' as u16 {
            j = quoted(u, j, c, true).0;
            continue;
        }
        if c == b'\'' as u16 {
            j = quoted(u, j, c, false).0;
            continue;
        }
        if c == b'=' as u16 {
            return Some(j);
        }
        if !(word_char(c) || ws(c) || c == b'.' as u16 || c == b'-' as u16) {
            return None;
        }
        j += 1;
    }
    None
}

/// The end (past the closing quotes) of a multi-line string from `from`, if it closes on this line.
fn toml_ml_end(u: &[u16], from: usize, close: &[u8], escapes: bool) -> Option<usize> {
    let mut j = from;
    while j < u.len() {
        if escapes && u[j] == b'\\' as u16 {
            j += 2;
            continue;
        }
        if starts(u, j, close) {
            let mut e = j + 3;
            // Up to two more quotes belong to the string.
            while e < u.len() && e < j + 5 && u[e] == close[0] as u16 {
                e += 1;
            }
            return Some(e);
        }
        j += 1;
    }
    None
}

fn toml_value(u: &[u16], mut i: usize, mut depth: State, out: &mut Vec<Span>) -> State {
    let n = u.len();
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if c == b'#' as u16 {
            push(out, i, n, Tok::Comment);
            break;
        } else if starts(u, i, b"\"\"\"") || starts(u, i, b"'''") {
            let basic = c == b'"' as u16;
            let close: &[u8] = if basic { b"\"\"\"" } else { b"'''" };
            match toml_ml_end(u, i + 3, close, basic) {
                Some(e) => {
                    push(out, i, e, Tok::Str);
                    i = e;
                }
                None => {
                    push(out, i, n, Tok::Str);
                    return if basic { T_BASIC } else { T_LITERAL } | (depth << 8);
                }
            }
        } else if c == b'"' as u16 || c == b'\'' as u16 {
            let (e, _) = quoted(u, i, c, c == b'"' as u16);
            let after = skip_ws(u, e);
            push(out, i, e, if at(u, after, b'=') { Tok::Key } else { Tok::Str });
            i = e;
        } else if c < 128 && b"[]{},=".contains(&(c as u8)) {
            push(out, i, i + 1, Tok::Punct);
            if c == b'[' as u16 || c == b'{' as u16 {
                depth += 1;
            } else if c == b']' as u16 || c == b'}' as u16 {
                depth = depth.saturating_sub(1);
            }
            i += 1;
        } else if word_char(c) || c == b'+' as u16 || c == b'-' as u16 || c == b'.' as u16 {
            let s = i;
            while i < n && (word_char(u[i]) || b":.+-".iter().any(|&x| u[i] == x as u16)) {
                i += 1;
            }
            let w = &u[s..i];
            let after = skip_ws(u, i);
            let tok = if at(u, after, b'=') {
                Some(Tok::Key)
            } else if matches!(lower(w).as_str(), "true" | "false") {
                Some(Tok::Lit)
            } else if digit(w[0]) || is_number(w) {
                Some(Tok::Num)
            } else {
                None
            };
            if let Some(t) = tok {
                push(out, s, i, t);
            }
            if i == s {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    depth.min(0xFFFF) << 8
}

// --- INI / CFG ----------------------------------------------------------------------------------------

fn ini(u: &[u16], out: &mut Vec<Span>) -> u32 {
    let n = u.len();
    let i = skip_ws(u, 0);
    if at(u, i, b';') || at(u, i, b'#') || starts(u, i, b"//") {
        push(out, i, n, Tok::Comment);
        return 0;
    }
    if at(u, i, b'[') {
        let e = (i..n).find(|&j| at(u, j, b']')).map_or(n, |j| j + 1);
        push(out, i, e, Tok::Section);
        ini_value(u, e, out);
        return 0;
    }
    // key = value (or key: value); a line without either is a console command (Source's .cfg): its first word.
    let mut q = false;
    let eq = (i..n).find(|&j| {
        if at(u, j, b'"') {
            q = !q;
        }
        !q && (at(u, j, b'=') || (at(u, j, b':') && j > i && !at(u, j + 1, b'\\')))
    });
    match eq {
        Some(eq) if eq > i => {
            let mut e = eq;
            while e > i && ws(u[e - 1]) {
                e -= 1;
            }
            push(out, i, e, Tok::Key);
            push(out, eq, eq + 1, Tok::Punct);
            ini_value(u, eq + 1, out);
        }
        _ => {
            if i < n && word_char(u[i]) {
                let mut e = i;
                while e < n && !ws(u[e]) && !at(u, e, b'"') {
                    e += 1;
                }
                push(out, i, e, Tok::Key);
                ini_value(u, e, out);
            } else {
                ini_value(u, i, out);
            }
        }
    }
    0
}

fn ini_value(u: &[u16], mut i: usize, out: &mut Vec<Span>) {
    let n = u.len();
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if starts(u, i, b"//") || ((c == b';' as u16 || c == b'#' as u16) && i > 0 && ws(u[i - 1])) {
            push(out, i, n, Tok::Comment);
            break;
        } else if c == b'"' as u16 {
            let (e, _) = quoted(u, i, c, false);
            push(out, i, e, Tok::Str);
            i = e;
        } else {
            let s = i;
            while i < n && !ws(u[i]) && !at(u, i, b'"') && !at(u, i, b';') {
                i += 1;
            }
            if i == s {
                i += 1;
                continue;
            }
            let w = &u[s..i];
            if matches!(lower(w).as_str(), "true" | "false" | "yes" | "no" | "on" | "off") {
                push(out, s, i, Tok::Lit);
            } else if is_number(w) {
                push(out, s, i, Tok::Num);
            }
        }
    }
}

// --- KeyValues ----------------------------------------------------------------------------------------

fn keyvalues(u: &[u16], out: &mut Vec<Span>) -> u32 {
    let n = u.len();
    let mut i = 0;
    let mut first = true;
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if starts(u, i, b"//") {
            push(out, i, n, Tok::Comment);
            break;
        } else if c == b'{' as u16 || c == b'}' as u16 {
            push(out, i, i + 1, Tok::Punct);
            i += 1;
            first = true;
        } else if c == b'[' as u16 {
            let e = (i..n).find(|&j| at(u, j, b']')).map_or(n, |j| j + 1);
            push(out, i, e, Tok::Lit);
            i = e;
        } else if c == b'"' as u16 {
            let (e, _) = quoted(u, i, c, true);
            push(out, i, e, if first { Tok::Key } else { Tok::Str });
            first = false;
            i = e;
        } else {
            let s = i;
            while i < n && !ws(u[i]) && !b"{}\"[".iter().any(|&x| u[i] == x as u16) && !starts(u, i, b"//") {
                i += 1;
            }
            let w = &u[s..i];
            push(out, s, i, if first { Tok::Key } else if is_number(w) { Tok::Num } else { Tok::Str });
            first = false;
        }
    }
    0
}

// --- CSV / TSV ----------------------------------------------------------------------------------------

const C_QUOTE: State = 1 << 31;
/// The header row: the first line, until its record ends.
const C_HEAD: State = 1 << 30;
const C_COLS: State = 0xFFFF;
/// The separator (its place in `SEPS`), from bit 16.
const C_SEP: u32 = 16;
/// What separates a CSV's columns: a comma, or a semicolon where the comma is the decimal point, and what else
/// programs write.
const SEPS: [u8; 4] = [b',', b';', b'\t', b'|'];

/// SQL whose strings take \' (MySQL's), all through the text.
const S_ESCAPES: State = 1 << 31;

/// Excel's first line saying which: `sep=;`.
fn sep_line(line: &[u16]) -> Option<u8> {
    let line = &line[..line.len() - line.iter().rev().take_while(|&&c| c == b'\r' as u16).count()];
    (line.len() == 5 && lower(&line[..4]) == "sep=").then(|| line[4]).filter(|&c| c < 128).map(|c| c as u8)
}

/// A CSV's separator, as its place in `SEPS`: the one in the header that the most of the rows after it have as many of.
fn csv_sep(text: &[u16]) -> usize {
    let lines: Vec<&[u16]> = text[..text.len().min(1 << 16)].split(|&c| c == b'\n' as u16).filter(|l| !l.iter().all(|&c| ws(c))).take(10).collect();
    let Some(head) = lines.first() else { return 0 };
    if let Some(k) = sep_line(head).and_then(|c| SEPS.iter().position(|&s| s == c)) {
        return k;
    }
    let count = |l: &[u16], sep: u8| {
        let mut q = false;
        l.iter().filter(|&&c| {
            q ^= c == b'"' as u16;
            !q && c == sep as u16
        }).count()
    };
    let score = |k: usize| {
        let n = count(head, SEPS[k]);
        (n > 0).then(|| (lines.iter().filter(|l| count(l, SEPS[k]) == n).count(), n))
    };
    let mut best = (0, (0, 0));
    for k in 0..SEPS.len() {
        if let Some(sc) = score(k).filter(|sc| *sc > best.1) {
            best = (k, sc);
        }
    }
    best.0
}

/// The state the first line of a file starts in: what the lexer has to know of the whole text (`text`, or its start).
pub fn first_state(lang: Lang, text: &[u16]) -> State {
    match lang {
        Lang::Csv => C_HEAD | ((csv_sep(text) as State) << C_SEP),
        Lang::Tsv => C_HEAD | (2 << C_SEP),
        // A \' in the middle of a word is an apostrophe; before a comma or a bracket it's a path's end.
        // (The start is enough to tell, and this is asked at every edit.)
        Lang::Sql if text[..text.len().min(1 << 20)].windows(3).any(|w| w[0] == b'\\' as u16 && w[1] == b'\'' as u16 && word_char(w[2])) => S_ESCAPES,
        _ => 0,
    }
}

/// `first_state` for the lines after a Markdown fence.
pub fn fence_state(lang: Lang, text: &[u16]) -> State {
    let text = &text[..text.len().min(4096)];
    // PHP in a fence mostly leaves out its <?php.
    if lang == Lang::Php && find(text, 0, b"<?").is_none() { crate::code::PHP_CODE } else { first_state(lang, text) }
}

/// Where a quoted field that opened before `from` closes: the index past its quote.
fn csv_close(u: &[u16], from: usize) -> Option<usize> {
    let mut j = from;
    while j < u.len() {
        if u[j] == b'"' as u16 {
            if at(u, j + 1, b'"') {
                j += 2;
                continue;
            }
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

fn csv(u: &[u16], st: State, quotes: bool, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let head = st & C_HEAD != 0;
    let which = st & (3 << C_SEP);
    let sep = SEPS[(which >> C_SEP) as usize];
    if head && quotes && sep_line(u).is_some() {
        push(out, 0, n, Tok::Comment);
        return st;
    }
    let mut col = (st & C_COLS) as usize;
    let tok = |c: usize| if head { Tok::Head((c % 6) as u8) } else { Tok::Col((c % 6) as u8) };
    let mut i = 0;
    let mut field = 0;
    if st & C_QUOTE != 0 {
        match csv_close(u, 0) {
            Some(e) => i = e,
            None => {
                push(out, 0, n, tok(col));
                return st;
            }
        }
    }
    loop {
        // A field from `field`; a quote at its start runs to the closing quote first (commas inside are text).
        if i == field && quotes && at(u, i, b'"') {
            match csv_close(u, i + 1) {
                Some(e) => i = e,
                None => {
                    push(out, field, n, tok(col));
                    return C_QUOTE | (st & C_HEAD) | which | col.min(C_COLS as usize) as State;
                }
            }
        }
        let e = (i..n).find(|&j| u[j] == sep as u16).unwrap_or(n);
        push(out, field, e, tok(col));
        if e >= n {
            break;
        }
        push(out, e, e + 1, Tok::Punct);
        col += 1;
        i = e + 1;
        field = i;
    }
    which
}

// --- The checks ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    /// The range it's about, in the document's UTF-16 units (a == b: a point, drawn one character wide).
    pub a: usize,
    pub b: usize,
    pub message: String,
    /// A warning (amber), not an error (red): CSV rows of another width, INI's unclosed quotes.
    pub warning: bool,
}

/// The mistakes in `text` (line breaks as \n), first first; empty when it's fine. Blank text is fine.
#[cfg(test)]
pub fn check(lang: Lang, text: &str) -> Vec<Problem> {
    try_check(lang, text).unwrap_or_default()
}

/// `check`, or None for a file that can't be: JavaScript with JSX in it, whose text can hold an apostrophe or a bracket.
fn try_check(lang: Lang, text: &str) -> Option<Vec<Problem>> {
    if text.trim().is_empty() {
        return Some(Vec::new());
    }
    let mut v = match lang {
        Lang::Json => check_json(text).into_iter().collect(),
        Lang::Xml => check_xml(text).into_iter().collect(),
        Lang::Toml => check_toml(text).into_iter().collect(),
        Lang::Yaml => check_yaml(text).into_iter().collect(),
        Lang::KeyValues => check_keyvalues(text),
        Lang::Ini => check_ini(text),
        Lang::Csv | Lang::Tsv => check_csv(text, lang == Lang::Csv),
        Lang::Jsonc => check_jsonc(text).into_iter().collect(),
        l if l.checked() => check_code(l, text)?,
        _ => Vec::new(),
    };
    v.sort_by_key(|p| p.a);
    Some(v)
}

/// A message as a sentence: its first letter capitalised.
fn sentence(s: &str) -> String {
    let s = s.trim();
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn u16_of_byte(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while !text.is_char_boundary(b) {
        b -= 1;
    }
    text[..b].encode_utf16().count()
}

/// The byte where 1-based line `line` starts.
fn line_start(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    text.match_indices('\n').nth(line - 2).map_or(text.len(), |(k, _)| k + 1)
}

/// The byte `col` characters (0-based) into 1-based line `line`, kept on that line.
fn byte_at(text: &str, line: usize, col: usize) -> usize {
    let s = line_start(text, line);
    let rest = &text[s..];
    let end = rest.find('\n').unwrap_or(rest.len());
    rest[..end].char_indices().nth(col).map_or(s + end, |(k, _)| s + k)
}

/// A problem at `byte`: over the word there, or one character.
fn problem_at(text: &str, byte: usize, message: String) -> Problem {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    let a = u16_of_byte(text, byte);
    let rest = &text[byte..];
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    // A string: all of it, to its closing quote on the line.
    let quoted = line.strip_prefix('"').and_then(|s| s.find('"')).map(|k| line[..k + 2].encode_utf16().count());
    let word: usize = quoted.unwrap_or_else(|| line.chars().take_while(|c| c.is_alphanumeric() || *c == '_').map(char::len_utf16).sum());
    let one = text[byte..].chars().next().filter(|&c| c != '\n').map_or(0, char::len_utf16);
    Problem { a, b: a + if word > 0 { word } else { one }, message, warning: false }
}

/// At the end of the text: the last thing in it.
fn problem_at_end(text: &str, message: String) -> Problem {
    let t = text.trim_end();
    let last = t.char_indices().last().map_or(0, |(k, _)| k);
    let a = u16_of_byte(text, last);
    Problem { a, b: a + t[last..].chars().next().map_or(0, char::len_utf16), message, warning: false }
}

fn check_json(text: &str) -> Option<Problem> {
    let e = serde_json::from_str::<serde::de::IgnoredAny>(text).err()?;
    let full = e.to_string();
    let msg = full.rsplit_once(" at line ").map_or(full.as_str(), |(m, _)| m);
    // serde_json's column counts bytes (1-based, at the byte it stopped on), kept on its line.
    let s = line_start(text, e.line());
    let eol = text[s..].find('\n').map_or(text.len(), |k| s + k);
    let byte = (s + e.column().saturating_sub(1)).min(eol);
    let message = match msg {
        m if e.is_eof() => format!("The file ends {}", m.replace("EOF while parsing", "inside")),
        _ if text[byte..].starts_with("//") || text[byte..].starts_with("/*") => "Comments aren't allowed in JSON".into(),
        // A comma before a list's ] reads as a missing value.
        "expected value" if text[byte..].starts_with([']', '}']) && text[..byte].trim_end().ends_with(',') => {
            return Some(problem_at(text, text[..byte].trim_end().len() - 1, "Trailing comma".into()));
        }
        "expected value" => "Expected a value".into(),
        // Found where the bad word ends: underline the word.
        "expected ident" => {
            let w = text[..byte].trim_end_matches(|c: char| c.is_alphanumeric()).len();
            return Some(problem_at(text, w, "Expected true, false or null".into()));
        }
        // A comma before an object's } reads as a missing key.
        "key must be a string" if text[byte..].starts_with('}') => {
            if let Some(c) = text[..byte].rfind(',') {
                return Some(problem_at(text, c, "Trailing comma".into()));
            }
            "Trailing comma".into()
        }
        "trailing comma" => {
            if let Some(c) = text[..byte].rfind(',') {
                return Some(problem_at(text, c, "Trailing comma".into()));
            }
            "Trailing comma".into()
        }
        m => sentence(m),
    };
    Some(if e.is_eof() { problem_at_end(text, message) } else { problem_at(text, byte, message) })
}

/// JSON with comments and trailing commas: those blanked (byte for byte, so positions hold), then JSON's check.
fn check_jsonc(text: &str) -> Option<Problem> {
    let mut bytes = text.as_bytes().to_vec();
    // Comment spans and the punctuation, in UTF-16 units of the whole text.
    let u: Vec<u16> = text.encode_utf16().collect();
    let mut blank: Vec<(usize, usize)> = Vec::new();
    let mut puncts: Vec<(usize, u16)> = Vec::new();
    let (mut st, mut start, mut out) = (0, 0, Vec::new());
    for line in u.split(|&c| c == b'\n' as u16) {
        out.clear();
        st = json(line, st, &mut out);
        for sp in &out {
            match sp.tok {
                Tok::Comment => blank.push((start + sp.a, start + sp.b)),
                Tok::Punct => puncts.push((start + sp.a, line[sp.a])),
                _ => {}
            }
        }
        start += line.len() + 1;
    }
    for w in puncts.windows(2) {
        if w[0].1 == b',' as u16 && (w[1].1 == b']' as u16 || w[1].1 == b'}' as u16) {
            blank.push((w[0].0, w[0].0 + 1));
        }
    }
    // UTF-16 ranges to bytes, in one pass.
    let mut marks: Vec<(usize, bool)> = blank.iter().flat_map(|&(a, b)| [(a, true), (b, false)]).collect();
    marks.sort();
    let (mut k, mut unit, mut depth) = (0, 0, 0);
    for (byte, ch) in text.char_indices() {
        while k < marks.len() && marks[k].0 <= unit {
            depth += if marks[k].1 { 1 } else { -1 };
            k += 1;
        }
        if depth > 0 && ch != '\n' {
            bytes[byte..byte + ch.len_utf8()].fill(b' ');
        }
        unit += ch.len_utf16();
    }
    let blanked = String::from_utf8(bytes).ok()?;
    let mut p = check_json(&blanked)?;
    // Its positions are UTF-16 of the blanked text: back to the original's through the bytes.
    let to_byte = |s: &str, units: usize| -> usize {
        let mut n = 0;
        for (b, c) in s.char_indices() {
            if n >= units {
                return b;
            }
            n += c.len_utf16();
        }
        s.len()
    };
    let (ba, bb) = (to_byte(&blanked, p.a), to_byte(&blanked, p.b));
    p.a = u16_of_byte(text, ba);
    p.b = u16_of_byte(text, bb);
    if p.message == "Comments aren't allowed in JSON" {
        p.message = "Expected a value".into();
    }
    Some(p)
}

/// Code: brackets that don't pair up, and strings and comments left open.
fn check_code(lang: Lang, text: &str) -> Option<Vec<Problem>> {
    let u: Vec<u16> = text.encode_utf16().collect();
    let mut probs = Vec::new();
    let mut stack: Vec<(usize, u16, usize)> = Vec::new();
    let mut bracket_error = false;
    let (mut st, mut start, mut out, mut issues) = (first_state(lang, &u), 0, Vec::new(), Vec::new());
    // Where the comment or string still open began.
    let mut opened_at = None;
    // C's #if branches: brackets after an #else or #elif (to its #endif) don't count, each branch opening the same
    // block being common; and macros can open and close blocks, so what's found is a warning there.
    let preproc = matches!(lang, Lang::C | Lang::Cpp | Lang::CSharp | Lang::Shader);
    let mut branches: Vec<bool> = Vec::new();
    for (li, line) in u.split(|&c| c == b'\n' as u16).enumerate() {
        out.clear();
        issues.clear();
        if preproc {
            let t = String::from_utf16_lossy(line);
            let t = t.trim_start();
            if let Some(d) = t.strip_prefix('#').map(|d| d.trim_start()) {
                if d.starts_with("if") {
                    branches.push(false);
                } else if d.starts_with("el") {
                    if let Some(b) = branches.last_mut() {
                        *b = true;
                    }
                } else if d.starts_with("endif") {
                    branches.pop();
                }
            }
        }
        let skipping = branches.iter().any(|&b| b);
        let before = crate::code::open_kind(st);
        let next = lex_checked(lang, line, st, &mut out, Some(&mut issues));
        if lang == Lang::JavaScript && out.iter().any(|s| s.tok == Tok::Tag && at(line, s.a, b'<')) {
            return None;
        }
        for &(p, msg) in &issues {
            if probs.len() < 50 {
                probs.push(Problem { a: start + p, b: start + line.len(), message: msg.into(), warning: false });
            }
        }
        if !bracket_error && !skipping {
            for sp in out.iter().filter(|s| s.tok == Tok::Punct && s.b == s.a + 1) {
                let c = line[sp.a];
                let pos = start + sp.a;
                if let Some(&(o, _)) = BRACKETS.iter().find(|b| b.0 == c) {
                    stack.push((pos, o, li));
                } else if let Some(&(o, _)) = BRACKETS.iter().find(|b| b.1 == c) {
                    let close = char::from_u32(c as u32).unwrap_or('?');
                    match stack.pop() {
                        None => {
                            probs.push(Problem { a: pos, b: pos + 1, message: format!("This {close} has nothing to close"), warning: preproc });
                            bracket_error = true;
                        }
                        Some((_, open, ol)) if open != o => {
                            let open = char::from_u32(open as u32).unwrap_or('?');
                            probs.push(Problem { a: pos, b: pos + 1, message: format!("This {close} doesn't match the {open} on line {}", ol + 1), warning: preproc });
                            bracket_error = true;
                        }
                        _ => {}
                    }
                    if bracket_error {
                        break;
                    }
                }
            }
        }
        let after = crate::code::open_kind(next);
        if before.is_none() && after.is_some() {
            opened_at = out.last().map(|s| start + s.a);
        } else if after.is_none() {
            opened_at = None;
        }
        st = next;
        start += line.len() + 1;
    }
    if let (Some(kind), Some(a)) = (crate::code::open_kind(st), opened_at) {
        probs.push(Problem { a, b: a + 2, message: format!("This {kind} is never closed"), warning: false });
    }
    if !bracket_error {
        if let Some(&(a, o, _)) = stack.last() {
            let open = char::from_u32(o as u32).unwrap_or('?');
            probs.push(Problem { a, b: a + 1, message: format!("This {open} is never closed"), warning: preproc });
        }
    }
    Some(probs)
}

fn check_xml(text: &str) -> Option<Problem> {
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let e = roxmltree::Document::parse_with_options(text, opts).err()?;
    let full = e.to_string();
    let msg = full.rsplit_once(" at ").map_or(full.as_str(), |(m, _)| m);
    let p = e.pos();
    let byte = byte_at(text, p.row as usize, (p.col as usize).saturating_sub(1));
    let message = sentence(msg);
    Some(if byte >= text.trim_end().len() { problem_at_end(text, message) } else { problem_at(text, byte, message) })
}

fn check_toml(text: &str) -> Option<Problem> {
    let e = toml::from_str::<toml::Table>(text).err()?;
    let message = sentence(e.message().lines().next().unwrap_or(""));
    Some(match e.span() {
        Some(r) if r.start < text.trim_end().len() => {
            let mut p = problem_at(text, r.start, message);
            if r.end > r.start {
                let b = u16_of_byte(text, r.end);
                // Not past the line.
                let eol = text[r.start..].find('\n').map_or(text.len(), |k| r.start + k);
                p.b = p.b.max(b.min(u16_of_byte(text, eol)));
            }
            p
        }
        _ => problem_at_end(text, message),
    })
}

struct Sink;
impl yaml_rust2::parser::MarkedEventReceiver for Sink {
    fn on_event(&mut self, _: yaml_rust2::Event, _: yaml_rust2::scanner::Marker) {}
}

/// The parser calls itself for each level, and ran out of stack on a few thousand.
const YAML_DEEPEST: usize = 5000;

/// The line where `text` nests deeper than `YAML_DEEPEST` columns (each level starts further right than the one it's in).
fn yaml_too_deep(text: &str) -> Option<usize> {
    let mut open: Vec<usize> = Vec::new();
    for (li, line) in text.split('\n').enumerate() {
        let b = line.as_bytes();
        let mut col = b.iter().take_while(|&&c| c == b' ').count();
        if col == b.len() {
            continue;
        }
        while open.last().is_some_and(|&c| c >= col) {
            open.pop();
        }
        open.push(col);
        while matches!(b.get(col), Some(b'-' | b'?' | b':')) && matches!(b.get(col + 1), Some(b' ' | b'\t')) {
            col += 1 + b[col + 1..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
            open.push(col);
        }
        if open.len() > YAML_DEEPEST {
            return Some(li);
        }
    }
    None
}

fn check_yaml(text: &str) -> Option<Problem> {
    if let Some(line) = yaml_too_deep(text) {
        let mut p = problem_at(text, line_start(text, line + 1), "This is nested too deeply to check".into());
        p.warning = true;
        return Some(p);
    }
    let mut parser = yaml_rust2::parser::Parser::new_from_str(text);
    let e = parser.load(&mut Sink, true).err()?;
    let m = e.marker();
    let byte = byte_at(text, m.line(), m.col());
    let message = sentence(e.info());
    Some(if byte >= text.trim_end().len() { problem_at_end(text, message) } else { problem_at(text, byte, message) })
}

/// Unclosed quotes and unbalanced braces.
fn check_keyvalues(text: &str) -> Vec<Problem> {
    let u: Vec<u16> = text.encode_utf16().collect();
    let mut out = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut start = 0;
    for line in u.split(|&c| c == b'\n' as u16) {
        let mut i = 0;
        while i < line.len() {
            let c = line[i];
            if starts(line, i, b"//") {
                break;
            }
            if c == b'"' as u16 {
                let (e, closed) = quoted(line, i, c, true);
                if !closed {
                    out.push(Problem { a: start + i, b: start + line.len(), message: "This quote is never closed".into(), warning: false });
                }
                i = e;
                continue;
            }
            if c == b'{' as u16 {
                open.push(start + i);
            } else if c == b'}' as u16 && open.pop().is_none() {
                out.push(Problem { a: start + i, b: start + i + 1, message: "This } has no { before it".into(), warning: false });
            }
            i += 1;
        }
        start += line.len() + 1;
    }
    if let Some(&a) = open.last() {
        let more = if open.len() > 1 { format!(" ({} blocks are open at the end)", open.len()) } else { String::new() };
        out.push(Problem { a, b: a + 1, message: format!("This {{ is never closed{more}"), warning: false });
    }
    out.truncate(100);
    out
}

/// A [section without its ], and quotes left open (warnings: some INI dialects allow them).
fn check_ini(text: &str) -> Vec<Problem> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let u: Vec<u16> = line.encode_utf16().collect();
        let i = skip_ws(&u, 0);
        if at(&u, i, b'[') && !u[i..].contains(&(b']' as u16)) {
            out.push(Problem { a: start + i, b: start + u.len(), message: "This section's ] is missing".into(), warning: false });
        } else if !(at(&u, i, b';') || at(&u, i, b'#') || starts(&u, i, b"//")) {
            let mut k = i;
            while k < u.len() {
                if starts(&u, k, b"//") || ((at(&u, k, b';') || at(&u, k, b'#')) && k > i && ws(u[k - 1])) {
                    break;
                }
                if at(&u, k, b'"') {
                    let (e, closed) = quoted(&u, k, u[k], false);
                    if !closed {
                        out.push(Problem { a: start + k, b: start + u.len(), message: "This quote is never closed".into(), warning: true });
                    }
                    k = e;
                    continue;
                }
                k += 1;
            }
        }
        start += u.len() + 1;
        if out.len() >= 100 {
            break;
        }
    }
    out
}

/// Every row as wide as the header; a quote left open.
fn check_csv(text: &str, quotes: bool) -> Vec<Problem> {
    let u: Vec<u16> = text.encode_utf16().collect();
    let n = u.len();
    let (sep, nl, q) = (if quotes { SEPS[csv_sep(&u)] } else { b'\t' } as u16, b'\n' as u16, b'"' as u16);
    let mut out = Vec::new();
    let mut header = None;
    let mut i = 0;
    while i < n {
        let rec = i;
        let mut fields = 1;
        let mut field_start = true;
        let mut end = n;
        while i < n {
            let c = u[i];
            if field_start && c == q && quotes {
                match csv_close(&u, i + 1) {
                    Some(e) => {
                        i = e;
                        field_start = false;
                        continue;
                    }
                    None => {
                        out.push(Problem { a: i, b: i + 1, message: "This quote is never closed".into(), warning: false });
                        return out;
                    }
                }
            }
            field_start = false;
            if c == sep {
                fields += 1;
                field_start = true;
            } else if c == nl {
                end = i;
                i += 1;
                break;
            }
            i += 1;
        }
        let end = end.min(n);
        // Blank lines aren't rows, nor is Excel's `sep=;`.
        if u[rec..end].iter().all(|&c| ws(c)) || (header.is_none() && quotes && sep_line(&u[rec..end]).is_some()) {
            continue;
        }
        match header {
            None => header = Some(fields),
            Some(h) if fields != h => {
                let message = format!("{fields} {}, the header has {h}", if fields == 1 { "field" } else { "fields" });
                out.push(Problem { a: rec, b: end, message, warning: true });
                if out.len() >= 1000 {
                    break;
                }
            }
            _ => {}
        }
    }
    out
}

// --- The checker's thread -----------------------------------------------------------------------------

pub const WM_CHECKED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 41;

pub struct Job {
    pub doc: u64,
    pub version: u64,
    pub lang: Lang,
    pub text: String,
    /// After an edit: waits for typing to stop (another job within the wait replaces it).
    pub wait: bool,
}

pub struct Done {
    pub doc: u64,
    pub version: u64,
    /// None: a file that can't be checked.
    pub problems: Option<Vec<Problem>>,
}

#[derive(Default)]
struct Shared {
    job: Option<Job>,
    done: Vec<Done>,
    posted: bool,
    quit: bool,
}

/// One check at a time on its own thread, the newest wanted replacing any not started.
pub struct Checker {
    shared: std::sync::Arc<(std::sync::Mutex<Shared>, std::sync::Condvar)>,
}

const PAUSE: std::time::Duration = std::time::Duration::from_millis(300);

impl Checker {
    pub fn start(hwnd: windows::Win32::Foundation::HWND) -> Checker {
        let shared = std::sync::Arc::new((std::sync::Mutex::new(Shared::default()), std::sync::Condvar::new()));
        let s = shared.clone();
        let hwnd = hwnd.0 as usize;
        // (Deep nesting needs the stack; only what's used of it takes memory.)
        let _ = std::thread::Builder::new().name("syntax check".into()).stack_size(64 << 20).spawn(move || {
            let (lock, cv) = &*s;
            loop {
                let job = {
                    let mut g = lock.lock().unwrap();
                    let mut job = loop {
                        if g.quit {
                            return;
                        }
                        if let Some(j) = g.job.take() {
                            break j;
                        }
                        g = cv.wait(g).unwrap();
                    };
                    // Typing: wait for a pause, taking any newer job meanwhile.
                    while job.wait {
                        let (g2, timeout) = cv.wait_timeout(g, PAUSE).unwrap();
                        g = g2;
                        if g.quit {
                            return;
                        }
                        match g.job.take() {
                            Some(j) => job = j,
                            None if timeout.timed_out() => break,
                            None => {}
                        }
                    }
                    job
                };
                let problems = try_check(job.lang, &job.text);
                let post = {
                    let mut g = lock.lock().unwrap();
                    g.done.retain(|d| d.doc != job.doc);
                    g.done.push(Done { doc: job.doc, version: job.version, problems });
                    !std::mem::replace(&mut g.posted, true)
                };
                if post {
                    unsafe {
                        let h = windows::Win32::Foundation::HWND(hwnd as _);
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(h), WM_CHECKED, Default::default(), Default::default());
                    }
                }
            }
        });
        Checker { shared }
    }

    pub fn want(&self, job: Job) {
        let (lock, cv) = &*self.shared;
        lock.lock().unwrap().job = Some(job);
        cv.notify_one();
    }

    pub fn take(&self) -> Vec<Done> {
        let mut g = self.shared.0.lock().unwrap();
        g.posted = false;
        std::mem::take(&mut g.done)
    }
}

impl Drop for Checker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        lock.lock().unwrap().quit = true;
        cv.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(lang: Lang, lines: &[&str]) -> Vec<Vec<(String, Tok)>> {
        let mut st = first_state(lang, &lines.join("\n").encode_utf16().collect::<Vec<u16>>());
        lines
            .iter()
            .map(|l| {
                let u: Vec<u16> = l.encode_utf16().collect();
                let mut out = Vec::new();
                st = lex(lang, &u, st, &mut out);
                out.iter().map(|s| (String::from_utf16_lossy(&u[s.a..s.b]), s.tok)).collect()
            })
            .collect()
    }

    fn has(v: &[(String, Tok)], s: &str, t: Tok) -> bool {
        v.iter().any(|(x, k)| x == s && *k == t)
    }

    #[test]
    fn fence_languages() {
        let f = |s: &str| fence_lang(&s.encode_utf16().collect::<Vec<u16>>());
        assert_eq!(f("rust"), Some(Lang::Rust));
        assert_eq!(f(" Python "), Some(Lang::Python));
        assert_eq!(f("c++ {.numberLines}"), Some(Lang::Cpp));
        assert_eq!(f("{.json}"), Some(Lang::Json));
        assert_eq!(f("ts"), Some(Lang::TypeScript));
        assert_eq!(f("powershell"), Some(Lang::PowerShell));
        assert_eq!(f("yml"), Some(Lang::Yaml));
        assert_eq!(f(""), None);
        assert_eq!(f("text"), None);
        assert_eq!(f("mermaid"), None);
    }

    #[test]
    fn json_colours() {
        let v = spans(Lang::Json, &[r#"{"name": "Looker", "n": -1.5e3, "ok": true, "x": null} // c"#, "/* a", "b */ [1]"]);
        assert!(has(&v[0], "\"name\"", Tok::Key));
        assert!(has(&v[0], "\"Looker\"", Tok::Str));
        assert!(has(&v[0], "-1.5e3", Tok::Num));
        assert!(has(&v[0], "true", Tok::Lit));
        assert!(has(&v[0], "null", Tok::Lit));
        assert!(has(&v[0], "{", Tok::Punct));
        assert!(has(&v[0], "// c", Tok::Comment));
        assert!(has(&v[1], "/* a", Tok::Comment));
        assert!(has(&v[2], "b */", Tok::Comment));
        assert!(has(&v[2], "1", Tok::Num));
    }

    #[test]
    fn xml_colours() {
        let v = spans(Lang::Xml, &[r#"<?xml version="1.0"?>"#, r#"<a href="x" b='y'>Tom &amp; Jerry<!-- c"#, "d --></a>", "<![CDATA[ <raw> ]]>", "<c", r#"  d="multi"#, r#"  line">"#]);
        assert!(has(&v[0], "xml", Tok::Tag));
        assert!(has(&v[0], "version", Tok::Attr));
        assert!(has(&v[1], "a", Tok::Tag));
        assert!(has(&v[1], "href", Tok::Attr));
        assert!(has(&v[1], "\"x\"", Tok::Str));
        assert!(has(&v[1], "'y'", Tok::Str));
        assert!(has(&v[1], "&amp;", Tok::Lit));
        assert!(has(&v[1], "<!-- c", Tok::Comment));
        assert!(has(&v[2], "d -->", Tok::Comment));
        assert!(has(&v[2], "</", Tok::Punct));
        assert!(has(&v[3], " <raw> ", Tok::Str));
        assert!(has(&v[5], "d", Tok::Attr));
        assert!(has(&v[5], "\"multi", Tok::Str));
        assert!(has(&v[6], "  line\"", Tok::Str));
        assert!(has(&v[6], ">", Tok::Punct));
    }

    #[test]
    fn yaml_colours() {
        let v = spans(Lang::Yaml, &["# top", "name: Looker # c", "- port: 8080", "  on: yes", "list: [a, b: 1, 'c']", "text: |", "  free: text # not a comment", "", "  more", "next: ~", "anchor: &a value", "\"quoted key\": 1.5"]);
        assert!(has(&v[0], "# top", Tok::Comment));
        assert!(has(&v[1], "name", Tok::Key));
        assert!(has(&v[1], "Looker", Tok::Str));
        assert!(has(&v[1], "# c", Tok::Comment));
        assert!(has(&v[2], "-", Tok::Punct));
        assert!(has(&v[2], "port", Tok::Key));
        assert!(has(&v[2], "8080", Tok::Num));
        assert!(has(&v[3], "yes", Tok::Lit));
        assert!(has(&v[4], "a", Tok::Str));
        assert!(has(&v[4], "b", Tok::Key));
        assert!(has(&v[4], "'c'", Tok::Str));
        assert!(has(&v[5], "|", Tok::Punct));
        assert!(has(&v[6], "free: text # not a comment", Tok::Str));
        assert!(has(&v[8], "more", Tok::Str));
        assert!(has(&v[9], "next", Tok::Key));
        assert!(has(&v[9], "~", Tok::Lit));
        assert!(has(&v[10], "&a", Tok::Tag));
        assert!(has(&v[11], "\"quoted key\"", Tok::Key));
        assert!(has(&v[11], "1.5", Tok::Num));
    }

    #[test]
    fn toml_colours() {
        let v = spans(Lang::Toml, &["[package] # c", "name = \"looker\"", "a.b = 1_000", "when = 1979-05-27T07:32:00Z", "t = { x = true, y = 'z' }", "s = \"\"\"", "inside", "end\"\"\"", "[[bin]]"]);
        assert!(has(&v[0], "[package]", Tok::Section));
        assert!(has(&v[0], "# c", Tok::Comment));
        assert!(has(&v[1], "name", Tok::Key));
        assert!(has(&v[1], "\"looker\"", Tok::Str));
        assert!(has(&v[2], "a.b", Tok::Key));
        assert!(has(&v[2], "1_000", Tok::Num));
        assert!(has(&v[3], "1979-05-27T07:32:00Z", Tok::Num));
        assert!(has(&v[4], "x", Tok::Key));
        assert!(has(&v[4], "true", Tok::Lit));
        assert!(has(&v[4], "'z'", Tok::Str));
        assert!(has(&v[6], "inside", Tok::Str));
        assert!(has(&v[7], "end\"\"\"", Tok::Str));
        assert!(has(&v[8], "[[bin]]", Tok::Section));
    }

    #[test]
    fn ini_and_keyvalues_colours() {
        let v = spans(Lang::Ini, &["; c", "[Section]", "key = 12 ; note", "flag: true", "bind \"w\" \"+forward\"", "sv_cheats 1 // on"]);
        assert!(has(&v[0], "; c", Tok::Comment));
        assert!(has(&v[1], "[Section]", Tok::Section));
        assert!(has(&v[2], "key", Tok::Key));
        assert!(has(&v[2], "12", Tok::Num));
        assert!(has(&v[2], "; note", Tok::Comment));
        assert!(has(&v[3], "true", Tok::Lit));
        assert!(has(&v[4], "bind", Tok::Key));
        assert!(has(&v[4], "\"+forward\"", Tok::Str));
        assert!(has(&v[5], "1", Tok::Num));
        assert!(has(&v[5], "// on", Tok::Comment));
        let v = spans(Lang::KeyValues, &["\"LightmappedGeneric\"", "{", "  \"$basetexture\" \"brick/wall\" // c", "  $surfaceprop metal [$X360]", "  \"$alpha\" 0.5", "}"]);
        assert!(has(&v[0], "\"LightmappedGeneric\"", Tok::Key));
        assert!(has(&v[2], "\"$basetexture\"", Tok::Key));
        assert!(has(&v[2], "\"brick/wall\"", Tok::Str));
        assert!(has(&v[2], "// c", Tok::Comment));
        assert!(has(&v[3], "$surfaceprop", Tok::Key));
        assert!(has(&v[3], "[$X360]", Tok::Lit));
        assert!(has(&v[4], "0.5", Tok::Num));
    }

    #[test]
    fn csv_columns() {
        let v = spans(Lang::Csv, &["a,b,c", "1,\"two, three\",4", "5,\"multi", "line\",6"]);
        assert!(has(&v[0], "a", Tok::Head(0)));
        assert!(has(&v[0], "c", Tok::Head(2)));
        assert!(has(&v[1], "\"two, three\"", Tok::Col(1)));
        assert!(has(&v[1], "4", Tok::Col(2)));
        assert!(has(&v[2], "\"multi", Tok::Col(1)));
        assert!(has(&v[3], "line\"", Tok::Col(1)));
        assert!(has(&v[3], "6", Tok::Col(2)));
        let v = spans(Lang::Tsv, &["a\tb", "1\t2"]);
        assert!(has(&v[1], "2", Tok::Col(1)));
    }

    /// The problem's line (1-based), its text and message.
    fn one(lang: Lang, text: &str) -> (usize, String, String) {
        let p = check(lang, text);
        assert!(!p.is_empty(), "no problem found in {text:?}");
        let u: Vec<u16> = text.encode_utf16().collect();
        let line = u[..p[0].a].iter().filter(|&&c| c == b'\n' as u16).count() + 1;
        (line, String::from_utf16_lossy(&u[p[0].a..p[0].b]), p[0].message.clone())
    }

    #[test]
    fn checks_json() {
        assert!(check(Lang::Json, "{\"a\": [1, 2, {\"b\": null}]}").is_empty());
        assert!(check(Lang::Json, "   ").is_empty());
        let (line, at, msg) = one(Lang::Json, "{\n  \"a\": 1\n  \"b\": 2\n}");
        assert_eq!((line, at.as_str()), (3, "\"b\""), "{msg}");
        assert_eq!(msg, "Expected `,` or `}`");
        let (line, at, msg) = one(Lang::Json, "{\n  \"a\": 1,\n}");
        assert_eq!((line, at.as_str(), msg.as_str()), (2, ",", "Trailing comma"));
        let (line, at, msg) = one(Lang::Json, "[1,\n 2,\n]");
        assert_eq!((line, at.as_str(), msg.as_str()), (2, ",", "Trailing comma"));
        let (_, _, msg) = one(Lang::Json, "{\n  // note\n  \"a\": 1\n}");
        assert_eq!(msg, "Comments aren't allowed in JSON");
        let (line, at, msg) = one(Lang::Json, "{\"a\": [1, 2\n");
        assert_eq!((line, at.as_str()), (1, "2"));
        assert!(msg.starts_with("The file ends inside"), "{msg}");
        let (line, at, _) = one(Lang::Json, "{\"é\": tru}");
        assert_eq!((line, at.as_str()), (1, "tru"));
    }

    #[test]
    fn checks_xml() {
        assert!(check(Lang::Xml, "<?xml version=\"1.0\"?>\n<a><b x=\"1\"/></a>").is_empty());
        assert!(check(Lang::Xml, "<!DOCTYPE html>\n<html></html>").is_empty());
        let (line, _, msg) = one(Lang::Xml, "<a>\n  <b>\n</a>");
        assert_eq!(line, 3, "{msg}");
        let (line, _, msg) = one(Lang::Xml, "<a x=1></a>");
        assert_eq!(line, 1, "{msg}");
    }

    #[test]
    fn checks_toml() {
        assert!(check(Lang::Toml, "[a]\nb = 1\nc = \"d\"\n").is_empty());
        let (line, _, msg) = one(Lang::Toml, "[a]\nb = 1\nb = 2\n");
        assert_eq!(line, 3, "{msg}");
        let (line, _, msg) = one(Lang::Toml, "a = \n");
        assert_eq!(line, 1, "{msg}");
    }

    #[test]
    fn checks_yaml() {
        assert!(check(Lang::Yaml, "a: 1\nb:\n  - c\n  - d: [1, 2]\n").is_empty());
        let (line, _, msg) = one(Lang::Yaml, "a: 1\nb: [1, 2\nc: 3\n");
        assert!(line >= 2, "{line} {msg}");
        let (line, _, msg) = one(Lang::Yaml, "a:\n  b: 1\n c: 2\n");
        assert_eq!(line, 3, "{msg}");
    }

    #[test]
    fn checks_code() {
        assert!(check(Lang::Rust, "fn main() {\n    let v = vec![1, 2];\n    // {\n    let s = \"(\";\n}\n").is_empty());
        let (line, at, msg) = one(Lang::Rust, "fn main() {\n    let v = (1, 2];\n}\n");
        assert_eq!((line, at.as_str(), msg.as_str()), (2, "]", "This ] doesn't match the ( on line 2"));
        let (line, at, msg) = one(Lang::JavaScript, "function f() {\n  if (x) {\n    go();\n}\n");
        assert_eq!((line, at.as_str(), msg.as_str()), (1, "{", "This { is never closed"));
        let p = check(Lang::Python, "x = [1, 2\ny = 'open\n");
        assert!(p.iter().any(|p| p.a == 14 && p.message == "This string is never closed"), "{p:?}");
        assert!(p.iter().any(|p| p.a == 4 && p.message == "This [ is never closed"), "{p:?}");
        let (line, _, msg) = one(Lang::C, "int x; /* never\n closed\n");
        assert_eq!((line, msg.as_str()), (1, "This comment is never closed"));
        assert!(check(Lang::Css, "@media (max-width: 600px) {\n  li:not(.a)[x] { color: red; }\n}\n").is_empty());
        let (line, at, _) = one(Lang::Css, "a { color: red; }\n}\n");
        assert_eq!((line, at.as_str()), (2, "}"));
        assert!(check(Lang::Shell, "case $x in a) echo;; esac").is_empty());
        assert!(check(Lang::C, "#if A\nint x[] = {\n#else\nint x[2] = {\n#endif\n  1, 2 };\n").is_empty());
        assert!(check(Lang::Rust, "#[implement(\n    IFoo,\n    IBar\n)]\nstruct S;\n").is_empty());
        let p = check(Lang::C, "void f() {\n");
        assert!(p.len() == 1 && p[0].warning);
        assert!(check(Lang::Jsonc, "{\n  // note\n  \"a\": [1, 2,],\n  /* b */ \"b\": 2,\n}\n").is_empty());
        let (line, _, _) = one(Lang::Jsonc, "{\n  // é note\n  \"a\": 1\n  \"b\": 2\n}");
        assert_eq!(line, 4);
    }

    /// Every code file under LOOKER_CODE checked: lists what it finds (real code should come back clean).
    #[test]
    #[ignore]
    fn checks_real_code() {
        let Ok(root) = std::env::var("LOOKER_CODE") else { return };
        let mut stack = vec![std::path::PathBuf::from(root)];
        let (mut files, mut flagged) = (0, 0);
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if p.is_dir() {
                    if !name.starts_with('.') && !matches!(name, "node_modules" | "target" | "dist" | "build" | "vcpkg") {
                        stack.push(p);
                    }
                    continue;
                }
                let Some(lang) = Lang::of(&p).filter(|l| l.checked() && !l.full_check()) else { continue };
                let Ok(text) = std::fs::read_to_string(&p) else { continue };
                let text = text.replace("\r\n", "\n");
                files += 1;
                let probs = check(lang, &text);
                if let Some(pr) = probs.first() {
                    flagged += 1;
                    let u: Vec<u16> = text.encode_utf16().collect();
                    let line = u[..pr.a.min(u.len())].iter().filter(|&&c| c == b'\n' as u16).count() + 1;
                    println!("{}:{line}: {} ({} in all)", p.display(), pr.message, probs.len());
                }
            }
        }
        println!("{files} files, {flagged} flagged");
    }

    #[test]
    fn html_raw_text() {
        let v = spans(Lang::Html, &["<script>if (a < b) { x(); }", "</script><p class=\"x\">Hi</p>"]);
        assert!(!v[0].iter().any(|(x, t)| x == "b" && *t == Tok::Tag));
        assert!(has(&v[1], "script", Tok::Tag));
        assert!(has(&v[1], "class", Tok::Attr));
        assert!(has(&v[1], "p", Tok::Tag));
    }

    #[test]
    fn checks_keyvalues_ini_csv() {
        assert!(check(Lang::KeyValues, "\"a\"\n{\n  \"b\" \"c\" // {\n}\n").is_empty());
        let (line, at, _) = one(Lang::KeyValues, "\"a\"\n{\n  \"b\" \"c\n}\n");
        assert_eq!((line, at.as_str()), (3, "\"c"));
        let (line, at, msg) = one(Lang::KeyValues, "\"a\"\n{\n  \"b\"\n  {\n}\n");
        assert_eq!((line, at.as_str()), (2, "{"), "{msg}");
        let (line, _, _) = one(Lang::KeyValues, "a 1\n}\n");
        assert_eq!(line, 2);
        assert!(check(Lang::Ini, "[a]\nb = \"c\"\n").is_empty());
        let (line, _, _) = one(Lang::Ini, "[a]\n[b\n");
        assert_eq!(line, 2);
        assert!(check(Lang::Csv, "a,b\n1,\"2,3\"\n\n4,5\n").is_empty());
        let p = check(Lang::Csv, "a,b,c\n1,2,3\n4,5\n6,7,8,9\n");
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].message, "2 fields, the header has 3");
        assert!(p[0].warning);
        let (line, _, msg) = one(Lang::Csv, "a,b\n1,\"open\n");
        assert_eq!((line, msg.as_str()), (2, "This quote is never closed"));
        assert!(check(Lang::Tsv, "a\tb\n1\t2\n").is_empty());
        assert_eq!(check(Lang::Tsv, "a\tb\n1\n").len(), 1);
    }

    /// Correct files that were marked as wrong.
    #[test]
    fn correct_files_have_no_problems() {
        for (l, s) in [
            (Lang::C, "#error Don't use this\nint x;\n"),
            (Lang::Cpp, "auto x = 0xFFFF'FFFF;\n"),
            (Lang::Cpp, "#if 0\nit doesn't (matter\n#endif\n"),
            (Lang::Cpp, "#if 0 // off\nit doesn't\n#else\nint x;\n#endif\n"),
            (Lang::CSharp, "#region Don't touch\n#endregion\n"),
            (Lang::CSharp, "var s = $\"\"\"\n  {x} \"it's\" (\n  \"\"\";\n"),
            (Lang::CSharp, "var s = \"\"\"\"a \"\"\" b\"\"\"\"; var t = \"\" + $\"{x}\";\n"),
            (Lang::JavaScript, "export default () => (\n  <p>Don't stop (</p>\n);\n"),
            (Lang::JavaScript, "if (x) /it's/.test(s);\nif (/['\"]/.test(s)) go();\n"),
            (Lang::JavaScript, "i++ / 2; j = (3) / k; l = a < b;\n"),
            (Lang::JavaScript, "const x = `a ${ /* c\n d */ y} it's`;\n"),
            (Lang::Lua, "--[==[\nDon't (\n]==]\nlocal s = [==[\nit's (\n]==]\nlocal t = a[b[1]] -- it's\n"),
            (Lang::Scss, "@import url(//fonts.example.com/css);\na { background: url(//x.com/a.png); }\n"),
            (Lang::Css, "a { background: url(data:image/svg+xml;utf8,<svg xmlns='x'/>); }\n"),
            (Lang::PowerShell, "Write-Host `\"hi\n$a -match '\\['\n"),
            (Lang::Sql, "SELECT [O'Brien], a[1] FROM t;\n"),
            (Lang::Sql, "SELECT 'it\\'s';\nSELECT 'a' (b);\n"),
            (Lang::Sql, "SELECT 'C:\\dir\\', ('b');\n"),
            (Lang::Rust, "let a = cr#\"a\"b\"#; let c = '\"'; let d = r#type;\n"),
            (Lang::Csv, "a;b;c\n1,5;2,3;4\n7;8;9,1\n"),
            (Lang::Csv, "sep=;\na;b\n\"1;2\";3\n"),
            (Lang::Csv, "a|b\n1,5|2\n"),
            (Lang::Ini, "size = 6 ; six inches is 6\" long\n"),
        ] {
            assert_eq!(check(l, s), vec![], "{l:?} {s}");
        }
        // JavaScript with JSX isn't said to be right either.
        assert_eq!(try_check(Lang::JavaScript, "x = <a>it's</a>;"), None);
        // Still found.
        assert_eq!(check(Lang::Csv, "a;b\n1\n").len(), 1);
        assert_eq!(check(Lang::Sql, "SELECT 'it;\n").len(), 1);
        assert_eq!(check(Lang::Lua, "x = [[a\n").len(), 1);
        assert_eq!(check(Lang::Ini, "a = \"b ; c\n").len(), 1);
        assert_eq!(check(Lang::JavaScript, "if (x) { y = 'a;\n").len(), 2);
    }

    #[test]
    fn lines_of_arrays_and_separators() {
        let v = spans(Lang::Toml, &["a = [", "  [1, 2],", "  [\"x\"]", "]", "[b] # c", "c = [", "[d.e]", "f = 1"]);
        assert!(has(&v[1], "1", Tok::Num) && has(&v[1], "[", Tok::Punct), "{v:?}");
        assert!(has(&v[2], "\"x\"", Tok::Str) && has(&v[4], "[b]", Tok::Section), "{v:?}");
        assert!(has(&v[6], "[d.e]", Tok::Section) && has(&v[7], "f", Tok::Key), "{v:?}");
        let v = spans(Lang::Csv, &["sep=;", "a;b", "1,5;\"x;y\""]);
        assert!(has(&v[1], "b", Tok::Head(1)) && has(&v[2], "1,5", Tok::Col(0)) && has(&v[2], "\"x;y\"", Tok::Col(1)), "{v:?}");
    }

    /// Thousands of levels ended the program: the parser ran out of stack.
    #[test]
    fn deep_yaml_is_answered() {
        let at = |n: usize| {
            let s = "- ".repeat(n) + "a";
            std::thread::Builder::new().stack_size(64 << 20).spawn(move || check(Lang::Yaml, &s)).unwrap().join().unwrap()
        };
        assert!(at(4_000).is_empty());
        let p = at(100_000);
        assert!(p.len() == 1 && p[0].warning, "{p:?}");
        let steps: String = (0..3000).map(|k| " ".repeat(k) + "a:\n").collect();
        std::thread::Builder::new().stack_size(64 << 20).spawn(move || assert!(check(Lang::Yaml, &steps).is_empty())).unwrap().join().unwrap();
    }

    /// Any text at all, in every language: no panic, no hang, spans in order and problems inside the text.
    #[test]
    fn any_text_is_read() {
        const LANGS: [Lang; 34] = [
            Lang::Json, Lang::Xml, Lang::Yaml, Lang::Toml, Lang::Ini, Lang::KeyValues, Lang::Csv, Lang::Tsv, Lang::Jsonc, Lang::Html, Lang::Css, Lang::Scss, Lang::Rust, Lang::Python, Lang::JavaScript,
            Lang::Jsx, Lang::TypeScript, Lang::Tsx, Lang::C, Lang::Cpp, Lang::CSharp, Lang::Java, Lang::Kotlin, Lang::Swift, Lang::Go, Lang::Php, Lang::Lua, Lang::Ruby, Lang::Shell, Lang::PowerShell,
            Lang::Batch, Lang::Sql, Lang::Shader, Lang::Css,
        ];
        let toks = [
            "\"", "'", "`", "\\", "\n", "\n", " ", "  ", "\t", "/", "//", "/*", "*/", "#", "<", ">", "<!--", "-->", "<![CDATA[", "]]>", "</script", "<script>", "{", "}", "[", "]", "(", ")", ":", ";", ",", "=", "-", "--",
            "---", "...", "|", ">-", "&a", "*a", "!t", "?", "%", "@", "$", "${", "a", "key", "1", "0x", "1e", "R\"", "r#", "u8R\"x(", "\"\"\"", "'''", "[[", "]]", "--[[", "<#", "#>", "@\"", "\"@", "é", "\u{1F600}", "\u{2028}", "url(",
            "https:", "b'", ".", "_", "::", "#if", "#if 0", "#else", "#endif", "#region", "rem ", "<?xml ", "<?php ", "<?=", "?>", "<!DOCTYPE a [", "%YAML 1.2", "~", "\u{0}", "\u{FEFF}", "\r", "<<EOF", "EOF", "<<<EOT", "<<~A", "=begin",
            "=end", "%w(", "[=[", "]=]", "--[=[", "$\"\"\"", "#{", "if (", "sep=;", "$'", "\\'s",
        ];
        let start = std::time::Instant::now();
        let watch = std::sync::Arc::new(std::sync::Mutex::new((String::new(), std::time::Instant::now(), false)));
        let w = watch.clone();
        let run = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            let mut seed = 0x1234_5678_9abc_def1u64;
            let mut rnd = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            for round in 0..60_000 {
                let l = LANGS[round % LANGS.len()];
                let s: String = (0..rnd() % 24 + 1).map(|_| toks[(rnd() % toks.len() as u64) as usize]).collect();
                *w.lock().unwrap() = (format!("{l:?} {s:?}"), std::time::Instant::now(), false);
                let all: Vec<u16> = s.encode_utf16().collect();
                let mut st = if round % 3 == 0 { fence_state(l, &all) } else { first_state(l, &all) };
                for u in all.split(|&c| c == b'\n' as u16) {
                    let mut out = Vec::new();
                    st = lex(l, u, st, &mut out);
                    let mut last = 0;
                    for sp in &out {
                        assert!(sp.a >= last && sp.b > sp.a && sp.b <= u.len(), "{l:?} {s:?}: {sp:?} after {last} of {}", u.len());
                        last = sp.b;
                    }
                }
                for p in check(l, &s) {
                    assert!(p.a <= p.b && p.a <= all.len(), "{l:?} {s:?}: {p:?}");
                }
            }
            println!("{seed:x} after 60,000 in {:?}", start.elapsed());
            w.lock().unwrap().2 = true;
        }).unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if run.is_finished() {
                run.join().unwrap();
                break;
            }
            let g = watch.lock().unwrap();
            assert!(g.2 || g.1.elapsed().as_secs() < 5, "never answered: {}", g.0);
            assert!(start.elapsed().as_secs() < 120, "slow: {}", g.0);
        }
    }
}
