//! A text file on screen (.txt, and Source materials, .vmt, which are text): one scrolling view to read and edit
//! it in the photo's place, as Windows 11's Notepad does. The theme's card with line numbers
//! down the left, the text in Consolas (wrapped at the view's width, or not: Word wrap), a find bar at the top
//! (Find, Replace, Go to line), a status line at the foot (where the caret is, the selection's length, the
//! encoding and line endings, which pick others, Word wrap, the size).
//!
//! Only the lines on screen are laid out (each line of the file its own DirectWrite layout, made as it comes into
//! view): a file of any length scrolls and edits as quickly as a short one. Lines not laid out yet count as many
//! rows as their length fills at Consolas's fixed width, so the scrollbar is right before they're seen. A line too
//! long to lay out quickly (minified code) is laid out in pieces, each starting a row of its own (`cut_pieces`).
//!
//! A click puts the caret in and gives it the keyboard (Escape or a click elsewhere hands it back to the viewer's
//! keys). Ctrl+S saves in the file's own encoding and line endings; Save As (Ctrl+Shift+S) picks others. Moving to
//! another file or closing Looker saves unsaved edits. A file changed on disk reloads when it has no edits here
//! (what's added to the end of a log goes at the end, everything else staying as it was); with edits, the foot says
//! so and Ctrl+S asks twice before overwriting it. Mixed line endings are kept, line by line (`match_eols`).
//!
//! The decode pool still draws the first page of it (`imaging/text.rs`) for thumbnails; that still isn't drawn here.

use std::collections::HashMap;
use std::time::Instant;

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::Interface;

use super::*;
use crate::syntax::{Lang, Problem, Tok};
use crate::textedit::{Move, TextEdit};
use crate::ui::{Entry, TextField};
use super::texttabs::FontSpec;
use windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush;

const PAD: f32 = 16.0;
const FOOT_H: f32 = 28.0;
/// The foot's whole height: the explorer's footer (its 28 row with 8 above and below).
const FOOT_BOX: f32 = FOOT_H + 16.0;
const BAR_ROW: f32 = 40.0;
/// Over the find bar's boxes, in its card.
const BAR_INSET: f32 = 6.0;
/// Between a line's number and the gutter's edge.
const NUM_GAP: f32 = 12.0;
/// On the page, how far the text takes to fade out at its top and bottom.
pub(super) const FADE_TOP: f32 = 20.0;
pub(super) const FADE_BOTTOM: f32 = 32.0;
const SIZE_MIN: f32 = 8.0;
/// (The largest font on the menu, 72 pt, is 96 before any zoom.)
const SIZE_MAX: f32 = 144.0;
/// Past this the file opens read-only, its start only.
const EDIT_MAX_BYTES: usize = 64 << 20;
/// Most find results counted (`TextView::more_matches`: the ones after are still found).
const MATCH_MAX: usize = 100_000;
/// A line longer than this is laid out in pieces (`TextView::pieces`): DirectWrite takes longer and longer over one
/// layout (a line of 400,000 characters: 13 s).
const LONG_LINE: usize = 20_000;
/// About how long a piece is.
const PIECE: usize = 5_000;
/// A line longer than this isn't coloured: that reads the whole line at each edit.
const COLOUR_MAX: usize = 4 << 20;
/// Checking the file for changes made elsewhere.
pub(super) const TIMER_TEXT: usize = 14;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Ansi,
}

impl Encoding {
    pub(super) const ALL: [Encoding; 5] = [Encoding::Utf8, Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be, Encoding::Ansi];

    fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Ansi => "ANSI",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Eol {
    CrLf,
    Lf,
    Cr,
}

impl Eol {
    pub(super) const ALL: [Eol; 3] = [Eol::CrLf, Eol::Lf, Eol::Cr];

    fn label(self) -> &'static str {
        match self {
            Eol::CrLf => "Windows (CRLF)",
            Eol::Lf => "Unix (LF)",
            Eol::Cr => "Macintosh (CR)",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Eol::CrLf => "CRLF",
            Eol::Lf => "LF",
            Eol::Cr => "CR",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Eol::CrLf => "\r\n",
            Eol::Lf => "\n",
            Eol::Cr => "\r",
        }
    }
}

/// The right-click menu's and the foot's picks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TextAct {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
    Find,
    Replace,
    GoTo,
    TimeDate,
    Wrap,
    SaveAs,
    Encoding(u8),
    Eol(u8),
    New,
    /// From an untitled document to the viewer's file.
    Back,
    /// Another document with unsaved edits, by id.
    Unsaved(u64),
    Open,
    Save,
    SaveAll,
    PageSetup,
    Print,
    Close,
    FindNext,
    FindPrev,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    StatusBar,
    LineNumbers,
    Spell,
    Autocorrect,
    Markdown,
    Font(u8),
    FontStyle(u8),
    FontSize(u8),
    /// The right-clicked misspelling: a suggestion, Add to dictionary, Ignore.
    Suggest(u8),
    AddWord,
    IgnoreWord,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    None,
    Text,
    Find,
    Replace,
    GoTo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BarMode {
    Find,
    Replace,
    GoTo,
}

struct Bar {
    mode: BarMode,
    find: TextField,
    replace: TextField,
    goto: TextField,
    case: bool,
    wrap_around: bool,
}

/// A mouse drag in the text: selecting, or a press on the selection that may become a drag of it.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Select,
    /// After a double-click on the word `a..b`: by whole words.
    Words { a: usize, b: usize },
    /// Pressed on the selection at `pos`; `to` once it has moved far enough to be a drag of the text.
    Move { pos: usize, x: f32, y: f32, to: Option<usize> },
    Thumb,
    HThumb,
}

/// What's under a point: the position nearest it, whether that's the end of the row it's on rather than the start of
/// the next (one position in the text), and the character it's on.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spot {
    pos: usize,
    tail: bool,
    on: usize,
}

/// What looking at the file on disk again came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Poll {
    Same,
    /// Changed by something else, under edits here.
    Changed,
    /// Only added to: the new text is at the end.
    Appended,
    Reloaded,
    /// Read at last, when it couldn't be before.
    Opened,
}

struct Line {
    layout: IDWriteTextLayout,
    height: f32,
    width: f32,
}

pub(super) struct TextView {
    /// Its file (empty for an untitled document).
    pub(super) path: PathBuf,
    pub(super) id: u64,
    /// 0 for a file; n for "Untitled n", not saved anywhere yet.
    pub(super) untitled: u32,
    font: FontSpec,
    /// Spelling mistakes by line, for `spell_version`.
    spell: HashMap<usize, Vec<crate::spell::Miss>>,
    spell_version: u64,
    /// The misspelling right-clicked (its range) and the checker's suggestions for it.
    suggest: Option<((usize, usize), Vec<String>)>,
    /// Markdown: whether each line is inside a code fence, for `fences_version`; formatting on.
    fences: Vec<bool>,
    fences_version: u64,
    /// Markdown: each fenced line's language (from its fence's ```rust) and the lexer state it starts in.
    fence_code: Vec<Option<(Lang, crate::syntax::State)>>,
    md_view: bool,
    /// Markdown's colours (markup dimmed, links and list markers in the accent, code), on the window's device.
    md_brushes: Option<[ID2D1SolidColorBrush; 3]>,
    /// Code (syntax.rs): each line's starting lexer state, as far as it's been worked out, for `syn_version` and
    /// `syn_lang` (an edit keeps the states before its line).
    syn_states: Vec<crate::syntax::State>,
    syn_version: u64,
    syn_lang: Option<Lang>,
    /// The colours as brushes (`syn_index`), made for the theme in the key.
    syn_brushes: Option<([u32; 5], Vec<windows::core::IUnknown>)>,
    /// Long lines' coloured spans by line, for the version in front (each piece needs them).
    long_spans: (u64, HashMap<usize, std::rc::Rc<Vec<crate::syntax::Span>>>),
    /// The checker's problems and what they're of (version, language); what was last sent to it.
    problems: Vec<Problem>,
    problems_key: (u64, Option<Lang>),
    check_sent: (u64, Option<Lang>),
    /// The brackets matching at the caret, for (version, caret).
    brackets: Option<((u64, usize), Option<(usize, usize)>)>,
    edit: TextEdit,
    pub(super) encoding: Encoding,
    /// The file is in this encoding without the mark at its start that says so: saved without one again.
    no_bom: Option<Encoding>,
    /// The line endings: the most common one, which new lines get.
    pub(super) eol: Eol,
    /// A file with more than one kind: each line's (a hash of it) as it was read or saved, so saving leaves the lines
    /// that weren't edited as they are.
    mixed: Option<Vec<(u32, Eol)>>,
    /// Some of its bytes were no character in its encoding, and saving would change them; whether Ctrl+S has said so.
    lossy: bool,
    lossy_armed: bool,
    /// The length and hash of what was read of the file (or written), to tell when it has only grown.
    raw: (u64, u64),
    /// When it was last reloaded, so a file that keeps changing says so once.
    reloaded_at: Option<Instant>,
    pub(super) read_only: bool,
    /// The text's hash as saved (or loaded), and now; the encoding or line endings picked since.
    saved_hash: u64,
    hash: u64,
    meta_dirty: bool,
    scroll: f32,
    /// The wheel's glide under way (`motion::glide_by`); anything else that scrolls drops it.
    glide: Option<crate::motion::Glide>,
    scroll_x: f32,
    /// Where on a scrollbar thumb the pointer took it (DIPs from its start), while it's dragged.
    thumb_grab: Option<f32>,
    size: f32,
    /// `size` before rounding, so the small steps of a touchpad's Ctrl+wheel add up.
    size_raw: f32,
    focus: Focus,
    pub(super) caret_on: bool,
    /// Up/Down keep to this x across short lines.
    goal_x: Option<f32>,
    /// The caret at this position is drawn at the end of the row before it, not the start of the row it begins
    /// (End, or a click past a wrapped row's end).
    tail: Option<usize>,
    /// Where the caret was after the last edit: the word at it may not be finished, so it isn't marked misspelt.
    typed: Option<usize>,
    /// How many characters are selected, for (version, start, end).
    sel_chars: Option<((u64, usize, usize), usize)>,
    version: u64,
    /// Where each line starts, for `lines_version`.
    starts: Vec<usize>,
    lines_version: u64,
    /// Where each piece starts, when some line is longer than `LONG_LINE`; else empty, and the lines are the pieces.
    segs: Vec<usize>,
    /// The lines and characters for ersion (	ext_facts: the status row asks every frame).
    facts: std::cell::Cell<Option<(u64, usize, usize)>>,
    /// Laid-out lines (pieces) by index, for `cache_key` (width, size, wrap); edits drop them from their line on (`follow`).
    cache: HashMap<usize, Line>,
    cache_key: (u32, u32, bool),
    /// Every piece's height for `cache_key` (laid out, or estimated), and their running tops, kept between frames
    /// (adding up a long file's lines afresh several times a frame made scrolling lag); the tops
    /// are made again only when a height changes.
    heights: Vec<f32>,
    tops_cache: std::rc::Rc<[f32]>,
    tops_stale: bool,
    format: Option<(IDWriteTextFormat, f32, bool)>,
    /// A row's height and a character's width at this size.
    metrics: (f32, f32, f32),
    /// The widest line laid out (no wrap: how far it scrolls sideways).
    max_w: f32,
    reveal: bool,
    drag: Option<Drag>,
    /// When the last double-click was, and where: a third click soon after selects the line.
    last_double: Option<(Instant, f32, f32)>,
    bar: Option<Bar>,
    matches: Vec<(usize, usize)>,
    /// There are more after the last of `matches`.
    more_matches: bool,
    matches_key: Option<(u64, Vec<u16>, bool)>,
    /// The file on disk as last read or written (write time, length); whether it has changed since under edits,
    /// and whether Ctrl+S has warned about it once.
    disk: (u64, u64),
    pub(super) disk_changed: bool,
    overwrite_armed: bool,
    /// Enter was used by the find bar: the WM_CHAR that follows it isn't typed (Go to line closing the bar
    /// put a line break into the text).
    swallow_enter: bool,
    error: Option<String>,
}

/// Code's colours, by `syn_index`: key, string, number, literal, punctuation, comment, tag, attribute,
/// section, keyword, type, called name, then CSV's columns 1-5 (column 0 is the text's own colour).
const SYN_COLOURS: usize = 17;

fn syn_colours(t: &theme::Theme) -> [windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F; SYN_COLOURS] {
    let (key, string, number, lit, tag) = if t.dark { (0x8CC4FF, 0xB5D98C, 0xF0B46E, 0xD7A2F2, 0x7FD4D4) } else { (0x1F5FBF, 0x3D7A1E, 0xA35200, 0x8A3FB8, 0x137070) };
    let (keyword, func) = if t.dark { (0xEE8FB4, 0xF0D58C) } else { (0xB0306A, 0x7A5C00) };
    [
        rgb(key),
        rgb(string),
        rgb(number),
        rgb(lit),
        gfx::rgba(t.text, 0.55),
        gfx::rgba(t.text, 0.45),
        rgb(tag),
        rgb(key),
        rgb(tag),
        rgb(keyword),
        rgb(tag),
        rgb(func),
        rgb(key),
        rgb(string),
        rgb(number),
        rgb(lit),
        rgb(tag),
    ]
}

/// Coloured spans onto a line's layout: comments in italics, a CSV's header and sections bold.
fn apply_spans(l: &IDWriteTextLayout, spans: &[crate::syntax::Span], brushes: &[windows::core::IUnknown]) {
    for s in spans {
        let r = DWRITE_TEXT_RANGE { startPosition: s.a as u32, length: (s.b - s.a) as u32 };
        unsafe {
            if let Some(k) = syn_index(s.tok) {
                let _ = l.SetDrawingEffect(&brushes[k], r);
            }
            match s.tok {
                Tok::Comment => {
                    let _ = l.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, r);
                }
                Tok::Head(_) | Tok::Section => {
                    let _ = l.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, r);
                }
                _ => {}
            }
        }
    }
}

fn syn_index(t: Tok) -> Option<usize> {
    Some(match t {
        Tok::Key => 0,
        Tok::Str => 1,
        Tok::Num => 2,
        Tok::Lit => 3,
        Tok::Punct => 4,
        Tok::Comment => 5,
        Tok::Tag => 6,
        Tok::Attr => 7,
        Tok::Section => 8,
        Tok::Keyword => 9,
        Tok::Type => 10,
        Tok::Func => 11,
        Tok::Col(0) | Tok::Head(0) => return None,
        Tok::Col(k) | Tok::Head(k) => 11 + k as usize,
    })
}

/// `s` cut with an ellipsis to fit `w` DIPs.
fn fit_text(g: &Gfx, s: &str, fmt: &IDWriteTextFormat, w: f32) -> String {
    if g.measure(&wide(s), fmt) <= w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "\u{2026}";
        if g.measure(&wide(&t), fmt) <= w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "\u{2026}"
}

/// A file's bytes as text.
#[derive(Debug)]
struct Decoded {
    text: String,
    encoding: Encoding,
    /// Without the mark at its start its encoding should have.
    no_bom: bool,
    /// Some of it was no character in its encoding.
    lossy: bool,
}

/// UTF-16 without its mark: hardly any text has zero bytes otherwise, and UTF-16's Latin letters have one each, always
/// on the same side.
fn bare_utf16(b: &[u8]) -> Option<Encoding> {
    let b = &b[..b.len().min(4096) & !1];
    let zeros = |at: usize| b.iter().skip(at).step_by(2).filter(|&&c| c == 0).count();
    let (first, second) = (zeros(0), zeros(1));
    let most = |n: usize| n > 0 && n * 4 >= b.len();
    if first == 0 && most(second) {
        Some(Encoding::Utf16Le)
    } else if second == 0 && most(first) {
        Some(Encoding::Utf16Be)
    } else {
        None
    }
}

/// `cut`: only the start of a longer file, which may end inside a character.
fn decode_text(b: &[u8], cut: bool) -> Decoded {
    let wide = |b: &[u8], encoding: Encoding, no_bom: bool| {
        let u: Vec<u16> = b.chunks_exact(2).map(|c| if encoding == Encoding::Utf16Le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        let (text, lossy) = match String::from_utf16(&u) {
            Ok(s) => (s, false),
            Err(_) => (String::from_utf16_lossy(&u), true),
        };
        Decoded { text, encoding, no_bom, lossy: !cut && (lossy || b.len() % 2 == 1) }
    };
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        return wide(rest, Encoding::Utf16Le, false);
    }
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        return wide(rest, Encoding::Utf16Be, false);
    }
    let of = |text: String, encoding: Encoding, lossy: bool| Decoded { text, encoding, no_bom: false, lossy };
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return match std::str::from_utf8(rest) {
            Ok(s) => of(s.to_string(), Encoding::Utf8Bom, false),
            Err(_) => of(String::from_utf8_lossy(rest).into_owned(), Encoding::Utf8Bom, !cut),
        };
    }
    if let Some(e) = bare_utf16(b) {
        return wide(b, e, true);
    }
    match std::str::from_utf8(b) {
        Ok(s) => of(s.to_string(), Encoding::Utf8, false),
        Err(e) if cut && e.error_len().is_none() => of(String::from_utf8_lossy(b).into_owned(), Encoding::Utf8, false),
        Err(_) => of(crate::imaging::text_ansi(b), Encoding::Ansi, false),
    }
}

/// The text's bytes, and the encoding they're in: ANSI that can't hold it is UTF-8 instead (else some of it would be
/// lost).
fn encode_text(s: &str, e: Encoding, no_bom: bool) -> (Vec<u8>, Encoding) {
    let mark = |m: [u8; 2]| if no_bom { Vec::new() } else { m.to_vec() };
    let b = match e {
        Encoding::Utf8 => s.as_bytes().to_vec(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], s.as_bytes()].concat(),
        Encoding::Utf16Le => mark([0xFF, 0xFE]).into_iter().chain(s.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        Encoding::Utf16Be => mark([0xFE, 0xFF]).into_iter().chain(s.encode_utf16().flat_map(u16::to_be_bytes)).collect(),
        Encoding::Ansi => match crate::imaging::to_ansi(s) {
            Some(b) => b,
            None => return (s.as_bytes().to_vec(), Encoding::Utf8),
        },
    };
    (b, e)
}

/// The file's bytes, up to `EDIT_MAX_BYTES` of them, and whether there are more.
fn read_start(p: &Path) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(p)?.take(EDIT_MAX_BYTES as u64 + 1).read_to_end(&mut b)?;
    let more = b.len() > EDIT_MAX_BYTES;
    b.truncate(EDIT_MAX_BYTES);
    Ok((b, more))
}

/// How many of each line ending (as `Eol::ALL`).
fn count_eols(s: &str) -> [usize; 3] {
    let (mut n, mut cr) = ([0; 3], false);
    for &c in s.as_bytes() {
        if c == b'\n' {
            n[if cr { 0 } else { 1 }] += 1;
        } else if cr {
            n[2] += 1;
        }
        cr = c == b'\r';
    }
    n[2] += cr as usize;
    n
}

/// Every line ending, in order.
fn list_eols(s: &str) -> Vec<Eol> {
    let b = s.as_bytes();
    let mut v = Vec::new();
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'\r' if b.get(i + 1) != Some(&b'\n') => v.push(Eol::Cr),
            b'\n' => v.push(if i > 0 && b[i - 1] == b'\r' { Eol::CrLf } else { Eol::Lf }),
            _ => {}
        }
    }
    v
}

fn most_common(n: [usize; 3]) -> Eol {
    let k = (0..3).rev().max_by_key(|&k| n[k]).unwrap_or(0);
    Eol::ALL[k]
}

fn line_hash(u: &[u16]) -> u32 {
    let h = hash(u);
    (h ^ (h >> 32)) as u32 // (the low half alone misses half the characters)
}

/// Each line's hash beside the ending it had; None when they're all the same.
fn mixed_eols(u: &[u16], eols: &[Eol]) -> Option<Vec<(u32, Eol)>> {
    if eols.windows(2).all(|w| w[0] == w[1]) {
        return None;
    }
    Some(u.split(|&c| c == NL).zip(eols).map(|(l, &e)| (line_hash(l), e)).collect())
}

/// The endings for the text `u` as it is now, a file of mixed ones having had `old`: each line keeps its own, edited
/// or not, and a new one gets `new`.
fn match_eols(u: &[u16], old: &[(u32, Eol)], new: Eol) -> Vec<Eol> {
    /// How many lines edited, added or taken out in one place are looked past.
    const AHEAD: usize = 200;
    let mut now: Vec<u32> = u.split(|&c| c == NL).map(line_hash).collect();
    now.pop(); // the last line has no ending
    let mut out = Vec::with_capacity(now.len());
    let (mut i, mut j) = (0, 0);
    // Two lines the same (blank ones are everywhere), or the last.
    let same = |i: usize, j: usize| i < old.len() && j < now.len() && old[i].0 == now[j] && (i + 1 >= old.len() || j + 1 >= now.len() || old[i + 1].0 == now[j + 1]);
    while j < now.len() {
        if i >= old.len() {
            out.push(new);
            j += 1;
            continue;
        }
        if old[i].0 != now[j] {
            for d in 1..=AHEAD {
                if same(i + d, j + d) {
                    break; // edited in place
                }
                if same(i + d, j) {
                    i += d;
                    break;
                }
                if same(i, j + d) {
                    out.extend(std::iter::repeat_n(new, d));
                    j += d;
                    break;
                }
            }
        }
        out.push(old[i].1);
        i += 1;
        j += 1;
    }
    out
}

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for c in b.chunks(8) {
        let mut v = [0u8; 8];
        v[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(v)).wrapping_mul(0x100000001b3).rotate_left(29);
    }
    h
}

/// Where the search text `q` (folded unless `case`) is next in `t`, from `from` on.
fn find_from(t: &[u16], q: &[u16], case: bool, from: usize) -> Option<usize> {
    let f = |u: u16| if case { u } else { fold(u) };
    let last = t.len().checked_sub(q.len())?;
    (from..=last).find(|&i| f(t[i]) == q[0] && is_at(t, q, case, i))
}

/// The last one ending at `to` or before.
fn find_back(t: &[u16], q: &[u16], case: bool, to: usize) -> Option<usize> {
    let last = to.min(t.len()).checked_sub(q.len())?;
    (0..=last).rev().find(|&i| is_at(t, q, case, i))
}

fn is_at(t: &[u16], q: &[u16], case: bool, i: usize) -> bool {
    t.get(i..i + q.len()).is_some_and(|w| w.iter().zip(q).all(|(&a, &b)| (if case { a } else { fold(a) }) == b))
}

/// Where the lines (`starts`) are cut to be laid out: at their starts, and a line longer than `LONG_LINE` every `PIECE`
/// or so too, after a space or a comma where there is one. Empty when none is that long.
fn cut_pieces(u: &[u16], starts: &[usize]) -> Vec<usize> {
    let end = |i: usize| starts.get(i + 1).map_or(u.len(), |s| s - 1);
    if !(0..starts.len()).any(|i| end(i) - starts[i] > LONG_LINE) {
        return Vec::new();
    }
    let mut v = Vec::with_capacity(starts.len() + u.len() / PIECE);
    for (i, &a) in starts.iter().enumerate() {
        v.push(a);
        let b = end(i);
        if b - a <= LONG_LINE {
            continue;
        }
        let mut at = a;
        while b - at > PIECE {
            let to = at + PIECE;
            at = u[to - 200..to].iter().rposition(|&c| c == b' ' as u16 || c == b',' as u16).map_or(to, |k| to - 199 + k);
            // Never between a pair's halves.
            if (0xDC00..0xE000).contains(&u[at]) && (0xD800..0xDC00).contains(&u[at - 1]) {
                at -= 1;
            }
            v.push(at);
        }
    }
    v
}

fn hash(u: &[u16]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for chunk in u.chunks(4) {
        let mut v = 0u64;
        for (i, &x) in chunk.iter().enumerate() {
            v |= (x as u64) << (16 * i);
        }
        h = (h ^ v).wrapping_mul(0x100000001b3);
    }
    h ^ u.len() as u64
}

fn disk_stamp(p: &Path) -> (u64, u64) {
    std::fs::metadata(p).map_or((0, 0), |m| (m.last_write_time(), m.len()))
}

/// A UTF-16 unit, case-folded for a search that ignores case.
fn fold(u: u16) -> u16 {
    if u < 0x80 {
        return (u as u8).to_ascii_lowercase() as u16;
    }
    match char::from_u32(u as u32) {
        Some(c) => {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) if (x as u32) < 0x10000 => x as u32 as u16,
                _ => u,
            }
        }
        None => u,
    }
}

const NL: u16 = b'\n' as u16;

/// How Save all left a file.
pub(super) enum Saved {
    Done,
    /// Something else changed it since it was opened: not overwritten.
    Left,
    Failed(String),
}

fn saved_note(name: &str, utf8: bool) -> String {
    if utf8 { format!("Saved {name} as UTF-8, because ANSI can't hold all of its characters") } else { format!("Saved {name}") }
}

impl TextView {
    /// What was being dragged is let go of; the text and what is selected stay.
    pub fn drop_drag(&mut self) {
        self.drag = None;
    }

    fn read_only_note(&self) -> String {
        if self.error.is_some() {
            format!("{} couldn't be read, so it can't be saved", self.title())
        } else if crate::explorer::is_recycled(&self.path) {
            format!("{} is read only: it's in the Recycle Bin", self.title())
        } else if crate::tempfiles::is_opened(&self.path) {
            format!("{} is read only. Extract it from the archive to edit it.", self.title())
        } else {
            format!("{} is read only: too large to edit", self.title())
        }
    }

    pub(super) fn open(path: PathBuf, id: u64, font: &FontSpec) -> TextView {
        let disk = disk_stamp(&path);
        let (b, big, error) = match read_start(&path) {
            Ok((b, big)) => (b, big, None),
            Err(e) => (Vec::new(), true, Some(e.to_string())),
        };
        let raw = (b.len() as u64, hash_bytes(&b));
        let Decoded { text, encoding, no_bom, lossy } = decode_text(&b, big);
        drop(b);
        let eols = count_eols(&text);
        let listed = (!big && eols.iter().filter(|&&n| n > 0).count() > 1).then(|| list_eols(&text));
        let mut edit = TextEdit::new(&text.replace("\r\n", "\n").replace('\r', "\n"));
        drop(text);
        let mixed = listed.and_then(|l| mixed_eols(edit.units(), &l));
        edit.select(0, 0);
        edit.take_splices(); // edits from here on are followed (`TextView::follow`)
        let h = hash(edit.units());
        let (recycled, in_archive) = (crate::explorer::is_recycled(&path), crate::tempfiles::is_opened(&path));
        TextView {
            path,
            id,
            untitled: 0,
            font: font.clone(),
            spell: HashMap::new(),
            spell_version: u64::MAX,
            suggest: None,
            fences: Vec::new(),
            fence_code: Vec::new(),
            fences_version: u64::MAX,
            md_view: false,
            md_brushes: None,
            syn_states: Vec::new(),
            syn_version: u64::MAX,
            syn_lang: None,
            syn_brushes: None,
            long_spans: (u64::MAX, HashMap::new()),
            problems: Vec::new(),
            problems_key: (u64::MAX, None),
            check_sent: (u64::MAX, None),
            brackets: None,
            edit,
            encoding,
            no_bom: no_bom.then_some(encoding),
            eol: most_common(eols),
            mixed,
            lossy,
            lossy_armed: false,
            raw,
            reloaded_at: None,
            read_only: big || recycled || in_archive,
            saved_hash: h,
            hash: h,
            meta_dirty: false,
            scroll: 0.0,
            glide: None,
            scroll_x: 0.0,
            thumb_grab: None,
            size: font.px,
            size_raw: font.px,
            focus: Focus::None,
            caret_on: true,
            goal_x: None,
            tail: None,
            typed: None,
            sel_chars: None,
            version: 0,
            starts: Vec::new(),
            lines_version: u64::MAX,
            segs: Vec::new(),
            facts: std::cell::Cell::new(None),
            cache: HashMap::new(),
            cache_key: (u32::MAX, 0, false),
            heights: Vec::new(),
            tops_cache: std::rc::Rc::from(Vec::new()),
            tops_stale: true,
            format: None,
            metrics: (0.0, 0.0, 0.0),
            max_w: 0.0,
            reveal: false,
            drag: None,
            last_double: None,
            bar: None,
            matches: Vec::new(),
            more_matches: false,
            matches_key: None,
            disk,
            disk_changed: false,
            overwrite_armed: false,
            swallow_enter: false,
            error,
        }
    }

    /// "Untitled n": no file yet.
    pub(super) fn untitled(n: u32, id: u64, font: &FontSpec) -> TextView {
        let mut d = TextView::open(PathBuf::new(), id, font);
        d.error = None;
        d.read_only = false;
        d.untitled = n;
        d.encoding = Encoding::Utf8;
        d.eol = Eol::CrLf;
        d
    }

    /// The file's name, or "Untitled n".
    pub(super) fn title(&self) -> String {
        super::texttabs::doc_title(&self.path, self.untitled)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.edit.units().is_empty()
    }

    pub(super) fn has_selection(&self) -> bool {
        self.edit.has_selection()
    }

    pub(super) fn edit_caret(&self) -> usize {
        self.edit.caret()
    }

    /// The text as UTF-16 with \n line breaks (the session's copy, made UTF-8 on its writer's thread).
    pub(super) fn units(&self) -> &[u16] {
        self.edit.units()
    }

    /// What the session compares: the text's version and whether it's edited.
    pub(super) fn session_version(&self) -> u64 {
        self.version * 2 + self.dirty() as u64
    }

    /// The text from the session (unsaved edits): it replaces what was read, and counts as edited.
    pub(super) fn set_text(&mut self, s: &str) {
        self.edit = TextEdit::new(s);
        self.edit.select(0, 0);
        self.changed();
        self.reveal = false;
    }

    /// The file on disk the edits were made on (write time, length); (0, 0) when it's known to have changed since.
    pub(super) fn edited_from(&self) -> (u64, u64) {
        if self.disk_changed { (0, 0) } else { self.disk }
    }

    /// Edits put back over the file as it is now, made on it as it was at `stamp`: Ctrl+S warns first if it changed.
    pub(super) fn set_edited_from(&mut self, stamp: (u64, u64)) {
        self.disk_changed = self.untitled == 0 && stamp != self.disk;
    }

    /// For the session: the encoding and the line endings, as their places in the lists (past the end of theirs: mixed).
    pub(super) fn saved_as(&self) -> (usize, usize) {
        let eol = if self.mixed.is_some() { Eol::ALL.len() } else { Eol::ALL.iter().position(|e| *e == self.eol).unwrap_or(0) };
        (Encoding::ALL.iter().position(|e| *e == self.encoding).unwrap_or(0), eol)
    }

    /// `saved_as` from the session: another encoding or ending than the file's was picked before.
    pub(super) fn set_saved_as(&mut self, encoding: usize, eol: usize) {
        if let Some(&e) = Encoding::ALL.get(encoding).filter(|e| **e != self.encoding) {
            self.encoding = e;
            self.meta_dirty = true;
        }
        if let Some(&e) = Eol::ALL.get(eol) {
            self.set_eol(e);
        }
    }

    /// Every line ends in `e` from now on.
    fn set_eol(&mut self, e: Eol) {
        if e != self.eol || self.mixed.is_some() {
            self.eol = e;
            self.mixed = None;
            self.meta_dirty = true;
        }
    }

    pub(super) fn set_caret(&mut self, pos: usize) {
        let p = pos.min(self.edit.units().len());
        self.edit.select(p, p);
        self.reveal = true;
    }

    pub(super) fn has_focus(&self) -> bool {
        self.focus != Focus::None
    }

    pub(super) fn drop_focus(&mut self) {
        self.focus = Focus::None;
    }

    pub(super) fn take_focus(&mut self) {
        self.focus = Focus::Text;
        self.caret_on = true;
    }

    /// Markdown (formatted when View > Formatted Markdown is on).
    pub(super) fn is_markdown(&self) -> bool {
        self.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
    }

    /// Prose, which spell check reads: text and Markdown, not logs (every word squiggled),
    /// Source's materials or configs.
    fn is_prose(&self) -> bool {
        self.untitled > 0 || self.path.extension().is_some_and(|e| ["txt", "md", "markdown"].iter().any(|x| e.eq_ignore_ascii_case(x)))
    }

    pub(super) fn set_font(&mut self, f: &FontSpec) {
        let zoom = self.size / self.font.px.max(1.0);
        self.font = f.clone();
        self.size = (f.px * zoom).clamp(SIZE_MIN, SIZE_MAX);
        self.size_raw = self.size;
        self.format = None;
        self.drop_layouts();
        self.max_w = 0.0;
    }

    pub(super) fn device_lost(&mut self) {
        self.md_brushes = None;
        self.syn_brushes = None;
        self.drop_layouts();
    }

    /// A code file's language (coloured and checked), by its name.
    pub(super) fn lang(&self) -> Option<Lang> {
        if self.untitled > 0 { None } else { Lang::of(&self.path) }
    }

    /// The lexer state line `i` starts in, working out the lines before it that aren't known yet.
    fn syn_state(&mut self, i: usize, lang: Lang) -> crate::syntax::State {
        if self.syn_lang != Some(lang) {
            self.syn_states.clear();
            self.syn_lang = Some(lang);
            self.syn_version = self.version;
            self.edit.take_changed_from();
        }
        if self.syn_version != self.version {
            let from = self.edit.take_changed_from();
            if from != usize::MAX {
                let l = self.line_of(from.min(self.edit.units().len()));
                self.syn_states.truncate(l + 1);
                // What the first line starts in comes from the whole text (a CSV's separator).
                if self.syn_states.first().is_some_and(|&s| s != crate::syntax::first_state(lang, self.edit.units())) {
                    self.syn_states.clear();
                }
            }
            self.syn_version = self.version;
        }
        if self.syn_states.is_empty() {
            self.syn_states.push(crate::syntax::first_state(lang, self.edit.units()));
        }
        let mut out = Vec::new();
        while self.syn_states.len() <= i {
            let k = self.syn_states.len() - 1;
            let (a, b) = self.line_range(k);
            let st = self.syn_states[k];
            if b - a > COLOUR_MAX {
                self.syn_states.push(st);
                continue;
            }
            out.clear();
            let next = crate::syntax::lex(lang, &self.edit.units()[a..b], st, &mut out);
            self.syn_states.push(next);
        }
        self.syn_states[i]
    }

    /// Line `i`'s coloured spans (from its start).
    fn syn_spans(&mut self, i: usize, lang: Lang) -> std::rc::Rc<Vec<crate::syntax::Span>> {
        let st = self.syn_state(i, lang);
        self.spans_from(i, lang, st)
    }

    /// Line `i` coloured from the state it starts in; a long line's are kept, for each of its pieces to use.
    fn spans_from(&mut self, i: usize, lang: Lang, st: crate::syntax::State) -> std::rc::Rc<Vec<crate::syntax::Span>> {
        let (a, b) = self.line_range(i);
        let long = b - a > LONG_LINE;
        if self.long_spans.0 != self.version {
            self.long_spans = (self.version, HashMap::new());
        }
        if let Some(v) = self.long_spans.1.get(&i).filter(|_| long) {
            return v.clone();
        }
        let mut out = Vec::new();
        if b - a <= COLOUR_MAX {
            crate::syntax::lex(lang, &self.edit.units()[a..b], st, &mut out);
        }
        let out = std::rc::Rc::new(out);
        if long {
            if self.long_spans.1.len() >= 8 {
                self.long_spans.1.clear();
            }
            self.long_spans.1.insert(i, out.clone());
        }
        out
    }

    /// Code's colours on the piece `a..b` (from its line's start) of the long line `i`.
    fn style_piece(&mut self, l: &IDWriteTextLayout, i: usize, a: usize, b: usize) {
        let from = if self.md_view {
            self.fences();
            self.fence_code.get(i).copied().flatten()
        } else {
            self.lang().map(|l| (l, self.syn_state(i, l)))
        };
        let (Some((lang, st)), Some((_, brushes))) = (from, self.syn_brushes.clone()) else { return };
        let all = self.spans_from(i, lang, st);
        let first = all.partition_point(|s| s.b <= a);
        let mine: Vec<_> = all[first..].iter().take_while(|s| s.a < b).map(|s| crate::syntax::Span { a: s.a.max(a) - a, b: s.b.min(b) - a, tok: s.tok }).collect();
        apply_spans(l, &mine, &brushes);
    }

    /// The brushes for the theme in use, made again (and the lines laid out again) when it changes.
    fn syn_palette(&mut self, g: &Gfx) {
        let t = theme::t();
        let key = [t.text, t.dark as u32, t.sidebar, t.accent, t.label];
        if self.syn_brushes.as_ref().is_some_and(|b| b.0 == key) {
            return;
        }
        let v: Vec<windows::core::IUnknown> = syn_colours(t).iter().filter_map(|c| unsafe { g.dev.dc.CreateSolidColorBrush(c, None).ok().and_then(|b| b.cast().ok()) }).collect();
        if v.len() == SYN_COLOURS {
            self.syn_brushes = Some((key, v));
            self.md_brushes = None;
            self.drop_layouts();
        }
    }

    /// Code's colours on line `i`'s layout: comments in italics, a CSV's header row bold.
    fn style_code(&mut self, l: &IDWriteTextLayout, i: usize, lang: Lang) {
        let Some((_, brushes)) = self.syn_brushes.clone() else { return };
        let spans = self.syn_spans(i, lang);
        apply_spans(l, &spans, &brushes);
    }

    /// The bracket at the caret (just after it, else just before) and the one it pairs with, if any; brackets
    /// inside strings and comments don't count.
    fn bracket_pair(&mut self, lang: Lang) -> Option<(usize, usize)> {
        let key = (self.version, self.edit.caret());
        if let Some((k, v)) = self.brackets {
            if k == key {
                return v;
            }
        }
        let v = self.find_brackets(lang);
        self.brackets = Some((key, v));
        v
    }

    fn find_brackets(&mut self, lang: Lang) -> Option<(usize, usize)> {
        let caret = self.edit.caret();
        let len = self.edit.units().len();
        for pos in [Some(caret), caret.checked_sub(1)].into_iter().flatten() {
            if pos >= len {
                continue;
            }
            let c = self.edit.units()[pos];
            let Some((open, close, forward)) = crate::syntax::BRACKETS.iter().find_map(|&(o, cl)| if c == o { Some((o, cl, true)) } else if c == cl { Some((o, cl, false)) } else { None }) else { continue };
            let line = self.line_of(pos);
            let brackets_on = |tv: &mut TextView, li: usize| -> Vec<usize> {
                let a = tv.line_range(li).0;
                let spans = tv.syn_spans(li, lang);
                let u = tv.edit.units();
                spans.iter().filter(|s| s.tok == Tok::Punct && s.b == s.a + 1).map(|s| a + s.a).filter(|&p| u[p] == open || u[p] == close).collect()
            };
            if !brackets_on(self, line).contains(&pos) {
                continue;
            }
            let n = self.line_count();
            let mut depth = 0i32;
            let mut li = line;
            for _ in 0..20_000 {
                let mut ps = brackets_on(self, li);
                if forward {
                    ps.retain(|&p| p >= pos);
                } else {
                    ps.retain(|&p| p <= pos);
                    ps.reverse();
                }
                for p in ps {
                    let u = self.edit.units()[p];
                    depth += if (u == open) == forward { 1 } else { -1 };
                    if depth == 0 {
                        return Some(if forward { (pos, p) } else { (p, pos) });
                    }
                }
                if forward {
                    li += 1;
                    if li >= n {
                        break;
                    }
                } else if li == 0 {
                    break;
                } else {
                    li -= 1;
                }
            }
            return None;
        }
        None
    }

    /// The problems drawn now: the checker's for this very text (an edit hides them until it has looked again).
    fn live_problems(&self) -> &[Problem] {
        if self.problems_key == (self.version, self.lang()) { &self.problems } else { &[] }
    }

    /// Which lines are inside a ``` fence, and for a fence naming its language the state each of its lines starts
    /// in (worked out again when the text changes: the code is lexed through once).
    fn fences(&mut self) -> &[bool] {
        if self.fences_version != self.version {
            let n = self.line_count();
            let mut inside = false;
            let mut lang = None;
            let mut st = 0;
            let mut out = Vec::new();
            let mut v = Vec::with_capacity(n);
            let mut code = Vec::with_capacity(n);
            for i in 0..n {
                let (a, b) = self.line_range(i);
                let u = &self.edit.units()[a..b];
                let lead = u.iter().take_while(|&&c| c == b' ' as u16).count();
                let fence = u[lead..].iter().take(3).eq([b'`' as u16; 3].iter());
                v.push(inside || fence);
                if fence {
                    inside = !inside;
                    lang = if inside { crate::syntax::fence_lang(&u[lead + 3..]) } else { None };
                    st = lang.map_or(0, |l| crate::syntax::fence_state(l, self.edit.units().get(b + 1..).unwrap_or(&[])));
                    code.push(None);
                } else if let Some(l) = lang.filter(|_| inside) {
                    code.push(Some((l, st)));
                    if b - a > COLOUR_MAX {
                        continue;
                    }
                    out.clear();
                    st = crate::syntax::lex(l, u, st, &mut out);
                } else {
                    code.push(None);
                }
            }
            self.fences = v;
            self.fence_code = code;
            self.fences_version = self.version;
        }
        &self.fences
    }

    /// Markdown's look on line `i`'s layout: headings larger and bold, **bold**, *italic*, ~~struck~~,
    /// `code` and fenced code in Consolas, links and list markers in the accent; the markup itself stays (it's
    /// still edited as text) but dimmed.
    fn style_markdown(&mut self, g: &Gfx, l: &IDWriteTextLayout, i: usize) {
        let in_fence = self.fences().get(i).copied().unwrap_or(false);
        if self.md_brushes.is_none() {
            let t = theme::t();
            let mk = |c: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F| unsafe { g.dev.dc.CreateSolidColorBrush(&c, None).ok() };
            if let (Some(a), Some(b), Some(c)) = (mk(gfx::rgba(t.text, 0.38)), mk(rgb(t.accent)), mk(rgb(t.label))) {
                self.md_brushes = Some([a, b, c]);
            }
        }
        let Some([dim, accent, code]) = self.md_brushes.clone() else { return };
        let (dim, accent, code): (windows::core::IUnknown, windows::core::IUnknown, windows::core::IUnknown) = match (dim.cast(), accent.cast(), code.cast()) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            _ => return,
        };
        let (a, b) = self.line_range(i);
        let u: Vec<u16> = self.edit.units()[a..b].to_vec();
        let r = |s: usize, e: usize| DWRITE_TEXT_RANGE { startPosition: s as u32, length: (e - s) as u32 };
        let mono = w!("Consolas");
        unsafe {
            if in_fence {
                let _ = l.SetFontFamilyName(mono, r(0, u.len()));
                let _ = l.SetDrawingEffect(&code, r(0, u.len()));
                if u.iter().skip_while(|&&c| c == b' ' as u16).take(3).eq([b'`' as u16; 3].iter()) {
                    let _ = l.SetDrawingEffect(&dim, r(0, u.len()));
                    return;
                }
                // A fence naming its language: coloured as that language's file is.
                if let (Some(Some((lang, st))), Some((_, brushes))) = (self.fence_code.get(i).copied(), self.syn_brushes.clone()) {
                    let mut spans = Vec::new();
                    crate::syntax::lex(lang, &u, st, &mut spans);
                    apply_spans(l, &spans, &brushes);
                }
                return;
            }
            let at = |k: usize, c: u8| u.get(k) == Some(&(c as u16));
            let lead = u.iter().take_while(|&&c| c == b' ' as u16).count();
            // Headings.
            let hashes = u[lead..].iter().take_while(|&&c| c == b'#' as u16).count();
            if (1..=6).contains(&hashes) && (u.len() == lead + hashes || at(lead + hashes, b' ')) {
                let scale = [1.75, 1.5, 1.3, 1.15, 1.05, 1.0][hashes - 1];
                let _ = l.SetFontSize(self.size * scale, r(0, u.len()));
                let _ = l.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, r(0, u.len()));
                let _ = l.SetDrawingEffect(&dim, r(0, (lead + hashes + 1).min(u.len())));
            }
            // A rule.
            let body: Vec<u16> = u.iter().copied().filter(|&c| c != b' ' as u16).collect();
            if body.len() >= 3 && [b'-', b'*', b'_'].iter().any(|&m| body.iter().all(|&c| c == m as u16)) {
                let _ = l.SetDrawingEffect(&dim, r(0, u.len()));
                return;
            }
            // A quote, a list item.
            if at(lead, b'>') {
                let _ = l.SetDrawingEffect(&dim, r(lead, lead + 1));
                let _ = l.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, r(lead + 1, u.len()));
            } else if (at(lead, b'-') || at(lead, b'*') || at(lead, b'+')) && at(lead + 1, b' ') {
                let _ = l.SetDrawingEffect(&accent, r(lead, lead + 1));
            } else {
                let digits = u[lead..].iter().take_while(|&&c| (b'0' as u16..=b'9' as u16).contains(&c)).count();
                if digits > 0 && (at(lead + digits, b'.') || at(lead + digits, b')')) && at(lead + digits + 1, b' ') {
                    let _ = l.SetDrawingEffect(&accent, r(lead, lead + digits + 1));
                }
            }
            // Inline: `code` first (nothing inside it is markup), then the rest outside code.
            let mut in_code = vec![false; u.len()];
            let mut k = 0;
            while k < u.len() {
                if at(k, b'`') {
                    if let Some(e) = (k + 1..u.len()).find(|&j| at(j, b'`')) {
                        let _ = l.SetFontFamilyName(mono, r(k, e + 1));
                        let _ = l.SetDrawingEffect(&code, r(k + 1, e));
                        let _ = l.SetDrawingEffect(&dim, r(k, k + 1));
                        let _ = l.SetDrawingEffect(&dim, r(e, e + 1));
                        in_code[k..=e].iter_mut().for_each(|x| *x = true);
                        k = e + 1;
                        continue;
                    }
                }
                k += 1;
            }
            let pair = |mark: &[u8], from: usize| -> Option<(usize, usize)> {
                let n = mark.len();
                let found = |p: usize| p + n <= u.len() && !in_code[p] && (0..n).all(|j| u[p + j] == mark[j] as u16);
                let s = (from..u.len()).find(|&p| found(p))?;
                let e = (s + n + 1..u.len()).find(|&p| found(p))?;
                Some((s, e))
            };
            for (mark, bold, italic, strike) in [(&b"**"[..], true, false, false), (&b"__"[..], true, false, false), (&b"~~"[..], false, false, true), (&b"*"[..], false, true, false)] {
                let mut from = 0;
                while let Some((s0, e0)) = pair(mark, from) {
                    let n = mark.len();
                    // A single * right next to a ** is part of that one.
                    if n == 1 && (at(s0 + 1, b'*') || (s0 > 0 && at(s0 - 1, b'*'))) {
                        from = s0 + 2;
                        continue;
                    }
                    let inner = r(s0 + n, e0);
                    if bold {
                        let _ = l.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, inner);
                    }
                    if italic {
                        let _ = l.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, inner);
                    }
                    if strike {
                        let _ = l.SetStrikethrough(true, inner);
                    }
                    let _ = l.SetDrawingEffect(&dim, r(s0, s0 + n));
                    let _ = l.SetDrawingEffect(&dim, r(e0, e0 + n));
                    from = e0 + n;
                }
            }
            // [text](url)
            let mut k = 0;
            while k < u.len() {
                if at(k, b'[') && !in_code[k] {
                    if let Some(c) = (k + 1..u.len()).find(|&j| at(j, b']')) {
                        if at(c + 1, b'(') {
                            if let Some(e) = (c + 2..u.len()).find(|&j| at(j, b')')) {
                                let _ = l.SetDrawingEffect(&accent, r(k + 1, c));
                                let _ = l.SetUnderline(true, r(k + 1, c));
                                let _ = l.SetDrawingEffect(&dim, r(k, k + 1));
                                let _ = l.SetDrawingEffect(&dim, r(c, e + 1));
                                k = e + 1;
                                continue;
                            }
                        }
                    }
                }
                k += 1;
            }
        }
    }

    pub(super) fn dirty(&self) -> bool {
        self.hash != self.saved_hash || self.meta_dirty
    }

    /// After an edit: the line index, the counts and the laid-out lines follow its splices (`follow`), or are made
    /// again when next needed.
    fn changed(&mut self) {
        let followed = self.edit.take_splices().is_some_and(|s| self.follow(&s));
        if !followed {
            self.drop_layouts();
            self.max_w = 0.0;
            self.facts.set(None);
        }
        self.version += 1;
        if followed {
            self.lines_version = self.version;
        }
        self.hash = hash(self.edit.units());
        self.typed = Some(self.edit.caret());
        self.tail = None;
        self.goal_x = None;
        self.reveal = true;
        self.caret_on = true;
    }

    /// Writes the file in its encoding and line endings (to `to`, or its own path). True when it's in UTF-8 from now on,
    /// ANSI having no place for some of its characters.
    fn save_to(&mut self, to: &Path) -> Result<bool, String> {
        // Only its first part was read (or none of it): the rest would be lost.
        if self.read_only {
            return Err("it's read only here".into());
        }
        let mut s = self.edit.text();
        let mut kept = None;
        if let Some(old) = &self.mixed {
            let eols = match_eols(self.edit.units(), old, self.eol);
            let mut out = String::with_capacity(s.len() + eols.len());
            for (k, l) in s.split('\n').enumerate() {
                out.push_str(l);
                out.push_str(eols.get(k).map_or("", |e| e.text()));
            }
            s = out;
            kept = Some(eols);
        } else if self.eol != Eol::Lf {
            s = s.replace('\n', self.eol.text());
        }
        let (bytes, encoding) = encode_text(&s, self.encoding, self.no_bom == Some(self.encoding));
        crate::fileops::write_whole(to, &bytes)?;
        let changed = encoding != self.encoding;
        if to == self.path {
            self.encoding = encoding;
            if let Some(eols) = kept {
                self.eol = eols.first().copied().filter(|e| eols.iter().all(|x| x == e)).unwrap_or(self.eol);
                self.mixed = mixed_eols(self.edit.units(), &eols);
            }
            self.saved_hash = self.hash;
            self.meta_dirty = false;
            self.lossy = false;
            self.raw = (bytes.len() as u64, hash_bytes(&bytes));
            self.disk = disk_stamp(to);
            self.disk_changed = false;
            self.overwrite_armed = false;
        }
        Ok(changed)
    }

    /// The file has other contents than what was read (or written) here; one only touched, or copied over itself,
    /// hasn't. One that can't be looked into counts as changed.
    fn differs(&self) -> bool {
        read_start(&self.path).map_or(true, |(b, _)| (b.len() as u64, hash_bytes(&b)) != self.raw)
    }

    /// Just before saving: whether something else has changed the file since it was read (the check every second may
    /// not have come round yet).
    fn check_overwrite(&mut self) -> bool {
        let now = disk_stamp(&self.path);
        if now != self.disk && now != (0, 0) {
            if self.differs() {
                self.disk_changed = true;
                self.overwrite_armed = false;
            }
            self.disk = now;
        }
        self.disk_changed
    }

    /// Looks at the file on disk again: with no edits here what's new in it is read, the caret, the selection and the
    /// scrolling kept as near as they can be; with edits it's noted (`disk_changed`).
    fn poll(&mut self) -> Poll {
        if self.untitled > 0 {
            return Poll::Same;
        }
        let now = crate::reach::ask(&self.path, disk_stamp).unwrap_or((0, 0));
        if now == (0, 0) {
            return Poll::Same;
        }
        if self.error.is_some() {
            let fresh = TextView::open(self.path.clone(), self.id, &self.font.clone());
            if fresh.error.is_some() {
                return Poll::Same;
            }
            if !self.dirty() {
                self.take_over(fresh);
                return Poll::Opened;
            }
            // The edits kept for it stay; now they can be saved.
            self.disk_changed |= fresh.disk != self.disk;
            (self.error, self.read_only, self.lossy) = (None, fresh.read_only, fresh.lossy);
            (self.saved_hash, self.disk, self.raw) = (fresh.saved_hash, fresh.disk, fresh.raw);
            return Poll::Opened;
        }
        if self.dirty() {
            if now == self.disk {
                return Poll::Same;
            }
            let Ok((b, _)) = read_start(&self.path) else { return Poll::Same };
            self.disk = now;
            if (b.len() as u64, hash_bytes(&b)) == self.raw {
                return Poll::Same;
            }
            self.disk_changed = true;
            self.overwrite_armed = false;
            return Poll::Changed;
        }
        // (Changed under edits that have been undone since: read now.)
        if now == self.disk && !self.disk_changed {
            return Poll::Same;
        }
        // Too large to edit: only its start is shown, and a log that grows still starts the same.
        if self.read_only && now.1 >= self.disk.1 {
            self.disk = now;
            return Poll::Same;
        }
        // (Locked by what's writing it: next time.)
        let Ok((b, big)) = read_start(&self.path) else { return Poll::Same };
        if (b.len() as u64, hash_bytes(&b)) == self.raw {
            self.disk = now;
            self.disk_changed = false;
            return Poll::Same;
        }
        if !big && self.append(&b) {
            self.disk = now;
            self.disk_changed = false;
            return Poll::Appended;
        }
        drop(b);
        let fresh = TextView::open(self.path.clone(), self.id, &self.font.clone());
        if fresh.error.is_some() {
            return Poll::Same;
        }
        self.take_over(fresh);
        Poll::Reloaded
    }

    /// The file read afresh in this one's place.
    fn take_over(&mut self, mut fresh: TextView) {
        let n = fresh.edit.units().len();
        fresh.edit.select(self.edit.anchor().min(n), self.edit.caret().min(n));
        (fresh.scroll, fresh.scroll_x, fresh.size, fresh.size_raw, fresh.focus, fresh.bar) = (self.scroll, self.scroll_x, self.size, self.size_raw, self.focus, self.bar.take());
        fresh.reloaded_at = self.reloaded_at;
        *self = fresh;
    }

    /// The file's bytes now are what was read before and more: the new text goes at the end, everything else (undo, the
    /// caret, what's laid out) as it was. False when it isn't as simple as that, and the file is read again.
    fn append(&mut self, b: &[u8]) -> bool {
        let old = self.raw.0 as usize;
        if self.lossy || self.mixed.is_some() || old < 4 || b.len() <= old || hash_bytes(&b[..old]) != self.raw.1 {
            return false;
        }
        let more = &b[old..];
        let (text, used) = match self.encoding {
            Encoding::Utf8 | Encoding::Utf8Bom => match std::str::from_utf8(more) {
                Ok(s) => (s.to_string(), more.len()),
                // The end of what's written so far can be inside a character.
                Err(e) if e.error_len().is_none() => (String::from_utf8_lossy(&more[..e.valid_up_to()]).into_owned(), e.valid_up_to()),
                Err(_) => return false,
            },
            Encoding::Ansi => (crate::imaging::text_ansi(more), more.len()),
            Encoding::Utf16Le | Encoding::Utf16Be => {
                if old % 2 == 1 {
                    return false;
                }
                let u: Vec<u16> = more.chunks_exact(2).map(|c| if self.encoding == Encoding::Utf16Le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
                let whole = u.len() - u.last().is_some_and(|c| (0xD800..0xDC00).contains(c)) as usize;
                match String::from_utf16(&u[..whole]) {
                    Ok(s) => (s, whole * 2),
                    Err(_) => return false,
                }
            }
        };
        // The same line endings only, and none cut in two.
        let n = count_eols(&text);
        let own = Eol::ALL.iter().position(|e| *e == self.eol).unwrap_or(0);
        let had = self.edit.units().contains(&NL);
        if text.ends_with('\r') || (self.eol == Eol::Cr && had) || n.iter().enumerate().any(|(k, &c)| c > 0 && (k != own || !had)) {
            return false;
        }
        let units: Vec<u16> = text.replace("\r\n", "\n").encode_utf16().collect();
        self.edit.append(&units);
        let was = (self.reveal, self.caret_on, self.goal_x, self.tail, self.typed);
        self.changed();
        (self.reveal, self.caret_on, self.goal_x, self.tail, self.typed) = was;
        self.saved_hash = self.hash;
        self.raw = ((old + used) as u64, hash_bytes(&b[..old + used]));
        true
    }

    fn lines(&mut self) -> &[usize] {
        if self.lines_version != self.version {
            let u = self.edit.units();
            let mut s = Vec::with_capacity(u.len() / 40 + 1);
            s.push(0);
            s.extend(u.iter().enumerate().filter(|(_, c)| **c == NL).map(|(i, _)| i + 1));
            self.segs = cut_pieces(u, &s);
            self.starts = s;
            self.lines_version = self.version;
        }
        &self.starts
    }

    /// An edit's splices applied to the line index, the counts (`facts`) and the heights, and the laid-out lines
    /// from the first one touched dropped (colouring can change below an edit), instead of reading the whole text
    /// again: a 30 MB log took ~30 ms a keystroke. False (the caller starts over) when the index isn't current or
    /// a splice doesn't fit it.
    fn follow(&mut self, splices: &[crate::textedit::Splice]) -> bool {
        if self.lines_version != self.version {
            return false;
        }
        let heights = self.segs.is_empty() && self.heights.len() == self.starts.len();
        let from = splices.iter().map(|s| s.at).min().unwrap_or(usize::MAX);
        let mut facts = self.facts.get().filter(|f| f.0 == self.version);
        let mut first = usize::MAX;
        for s in splices {
            let k = self.starts.partition_point(|&p| p <= s.at).saturating_sub(1);
            let end = self.starts.partition_point(|&p| p <= s.at + s.removed);
            if end != k + 1 + s.removed_nl {
                return false;
            }
            let delta = s.inserted as isize - s.removed as isize;
            for p in &mut self.starts[end..] {
                *p = (*p as isize + delta) as usize;
            }
            self.starts.splice(k + 1..end, s.inserted_nl.iter().map(|&o| s.at + o + 1));
            if heights {
                self.heights.splice(k..end, std::iter::repeat_n(f32::NAN, 1 + s.inserted_nl.len()));
            }
            facts = facts.map(|(v, lines, chars)| {
                (v, lines + s.inserted_nl.len() - s.removed_nl, chars + s.inserted + s.removed_pairs - s.removed - s.inserted_pairs)
            });
            first = first.min(k);
        }
        self.facts.set(facts.map(|(_, l, c)| (self.version + 1, l, c)));
        let segs = cut_pieces(self.edit.units(), &self.starts);
        if !segs.is_empty() || !self.segs.is_empty() {
            // The pieces before the edit are as they were, but the last of them could end somewhere else now.
            let old = std::mem::take(&mut self.segs);
            let (was, now) = (if old.is_empty() { &[][..] } else { &old[..] }, if segs.is_empty() { &self.starts } else { &segs });
            let same = was.iter().zip(now).take_while(|(a, b)| a == b && **a <= from).count();
            self.cache.retain(|&i, _| i + 2 < same);
            self.heights.clear();
            self.segs = segs;
            self.tops_stale = true;
            return true;
        }
        self.cache.retain(|&i, _| i < first);
        if heights {
            let (width, wrap) = (self.cache_key.0 as f32, self.cache_key.2);
            for i in 0..self.heights.len() {
                if self.heights[i].is_nan() {
                    self.heights[i] = self.height_of(i, width, wrap);
                }
            }
        }
        self.tops_stale = true;
        true
    }

    fn line_count(&mut self) -> usize {
        self.lines().len()
    }

    /// Line `i`'s range, without its line break.
    fn line_range(&mut self, i: usize) -> (usize, usize) {
        let n = self.edit.units().len();
        let starts = self.lines();
        let a = starts[i];
        let b = starts.get(i + 1).map_or(n, |s| s - 1);
        (a, b)
    }

    fn line_of(&mut self, pos: usize) -> usize {
        let starts = self.lines();
        starts.partition_point(|&s| s <= pos).saturating_sub(1)
    }

    /// Where each piece laid out starts: the lines, but a very long one is several.
    fn pieces(&mut self) -> &[usize] {
        self.lines();
        if self.segs.is_empty() { &self.starts } else { &self.segs }
    }

    fn piece_of(&mut self, pos: usize) -> usize {
        self.pieces().partition_point(|&s| s <= pos).saturating_sub(1)
    }

    /// Piece `i`'s range, without its line's break.
    fn piece_range(&mut self, i: usize) -> (usize, usize) {
        if self.segs.is_empty() || self.lines_version != self.version {
            self.lines();
            if self.segs.is_empty() {
                return self.line_range(i);
            }
        }
        let u = self.edit.units();
        let a = self.segs[i];
        let b = self.segs.get(i + 1).map_or(u.len(), |&s| if u[s - 1] == NL { s - 1 } else { s });
        (a, b)
    }

    fn format(&mut self, g: &Gfx, wrap: bool) -> Option<IDWriteTextFormat> {
        if let Some((f, s, w)) = &self.format {
            if *s == self.size && *w == wrap {
                return Some(f.clone());
            }
        }
        let f = unsafe {
            let family = HSTRING::from(self.font.family.as_str());
            let style = if self.font.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
            let f = g.text.dwrite.CreateTextFormat(&family, None, DWRITE_FONT_WEIGHT(self.font.weight), style, DWRITE_FONT_STRETCH_NORMAL, self.size, w!("en-us")).ok()?;
            f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP }).ok()?;
            f.SetIncrementalTabStop(self.size * 0.5498 * 4.0).ok()?;
            f
        };
        // A row's height and a character's advance: "X" laid out once.
        let probe: Vec<u16> = "X".encode_utf16().collect();
        let (row, ch) = unsafe {
            match g.text.dwrite.CreateTextLayout(&probe, &f, 1000.0, 1000.0) {
                Ok(l) => {
                    let mut m = DWRITE_TEXT_METRICS::default();
                    let _ = l.GetMetrics(&mut m);
                    (m.height.max(1.0), m.widthIncludingTrailingWhitespace.max(1.0))
                }
                Err(_) => (self.size * 1.2, self.size * 0.55),
            }
        };
        self.metrics = (row, ch, self.size);
        self.format = Some((f.clone(), self.size, wrap));
        Some(f)
    }

    fn row_h(&self) -> f32 {
        self.metrics.0.max(1.0)
    }

    /// The laid-out lines belong to this width, size and wrap; else they're dropped (edits: `follow`).
    fn check_cache(&mut self, width: f32, wrap: bool) {
        let key = (width.round() as u32, (self.size * 10.0) as u32, wrap);
        if self.cache_key != key {
            if self.cache_key.1 != key.1 || self.cache_key.2 != key.2 {
                self.max_w = 0.0;
            }
            self.drop_layouts();
            self.cache_key = key;
        }
    }

    /// Piece `i` laid out (made now if it isn't yet).
    fn line(&mut self, g: &Gfx, i: usize, width: f32, wrap: bool) -> Option<&Line> {
        if !self.cache.contains_key(&i) {
            let fmt = self.format(g, wrap)?;
            let (a, b) = self.piece_range(i);
            let li = if self.segs.is_empty() { i } else { self.line_of(a) };
            let (la, lb) = self.line_range(li);
            let l = unsafe { g.text.dwrite.CreateTextLayout(&self.edit.units()[a..b], &fmt, if wrap { width.max(1.0) } else { 1.0e6 }, 1.0e6).ok()? };
            if lb - la > LONG_LINE {
                self.style_piece(&l, li, a - la, b - la);
            } else if self.md_view {
                self.style_markdown(g, &l, li);
            } else if let Some(lang) = self.lang() {
                self.style_code(&l, li, lang);
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe {
                let _ = l.GetMetrics(&mut m);
            }
            let line = Line { layout: l, height: m.height.max(self.row_h()), width: m.widthIncludingTrailingWhitespace };
            self.max_w = self.max_w.max(line.width);
            if let Some(h) = self.heights.get_mut(i) {
                if *h != line.height {
                    *h = line.height;
                    self.tops_stale = true;
                }
            }
            self.cache.insert(i, line);
        }
        self.cache.get(&i)
    }

    /// Piece `i`'s height: laid out, or as many rows as its characters fill at the fixed width.
    fn height_of(&self, i: usize, width: f32, wrap: bool) -> f32 {
        if let Some(l) = self.cache.get(&i) {
            return l.height;
        }
        let row = self.row_h();
        if !wrap {
            return row;
        }
        let starts = if self.segs.is_empty() { &self.starts } else { &self.segs };
        let a = starts[i];
        let b = starts.get(i + 1).map_or(self.edit.units().len(), |s| (s - 1).max(a));
        let cols: usize = self.edit.units()[a..b].iter().map(|&c| if c == b'\t' as u16 { 4 } else { 1 }).sum();
        let per_row = ((width / self.metrics.1.max(1.0)).floor() as usize).max(1);
        cols.div_ceil(per_row).max(1) as f32 * row
    }

    /// The laid-out lines and the heights kept with them are dropped (made again when next needed).
    fn drop_layouts(&mut self) {
        self.cache.clear();
        self.heights.clear();
        self.tops_stale = true;
    }

    /// Every piece's top (and the total height last), laying out the ones `view` shows on the way. Kept between
    /// calls: only the heights that change (a line laid out for the first time) make them again.
    fn tops(&mut self, g: &Gfx, width: f32, wrap: bool, view: Option<(f32, f32)>) -> std::rc::Rc<[f32]> {
        self.format(g, wrap);
        self.check_cache(width, wrap);
        let n = self.pieces().len();
        if self.heights.len() != n {
            let h: Vec<f32> = (0..n).map(|i| self.height_of(i, width, wrap)).collect();
            self.heights = h;
            self.tops_stale = true;
        }
        let mut pass = 0;
        loop {
            if self.tops_stale || self.tops_cache.len() != n + 1 {
                let mut t = Vec::with_capacity(n + 1);
                let mut y = 0.0f32;
                for h in &self.heights {
                    t.push(y);
                    y += h;
                }
                t.push(y);
                self.tops_cache = t.into();
                self.tops_stale = false;
            }
            let tops = self.tops_cache.clone();
            let Some((top, bottom)) = view else { return tops };
            let first = tops.partition_point(|&t| t <= top).saturating_sub(1).min(n - 1);
            let mut i = first;
            while i < n && tops[i] <= bottom {
                if !self.cache.contains_key(&i) {
                    self.line(g, i, width, wrap);
                }
                i += 1;
            }
            pass += 1;
            if !self.tops_stale || pass >= 3 {
                return tops;
            }
        }
    }

    /// The piece the caret at `pos` is drawn in, and whether it's after the character before it (`tail`).
    fn caret_piece(&mut self, pos: usize) -> (usize, bool) {
        let i = self.piece_of(pos);
        let tail = self.tail == Some(pos) && pos > 0 && self.edit.units()[pos - 1] != NL;
        if tail && self.piece_range(i).0 == pos { (i - 1, true) } else { (i, tail) }
    }

    /// Where the caret sits before `pos`: (x, top, height) in the text's own space (0, 0 at its start).
    fn caret_xy(&mut self, g: &Gfx, tops: &[f32], pos: usize, width: f32, wrap: bool) -> (f32, f32, f32) {
        let (i, tail) = self.caret_piece(pos);
        let start = self.piece_range(i).0;
        let row = self.row_h();
        let Some(l) = self.line(g, i, width, wrap) else { return (0.0, tops[i], row) };
        unsafe {
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            if l.layout.HitTestTextPosition((pos - start - tail as usize) as u32, tail, &mut x, &mut y, &mut m).is_ok() {
                // (Spaces at a wrapped row's end hang past it.)
                (if wrap && tail { x.min(width) } else { x }, tops[i] + m.top, m.height.max(1.0))
            } else {
                (0.0, tops[i], row)
            }
        }
    }

    /// What's at (or nearest) a point in the text's own space.
    fn pos_at(&mut self, g: &Gfx, tops: &[f32], x: f32, y: f32, width: f32, wrap: bool) -> Spot {
        let n = tops.len() - 1;
        let i = tops.partition_point(|&t| t <= y.max(0.0)).saturating_sub(1).min(n - 1);
        let (start, end) = self.piece_range(i);
        let ty = (y - tops[i]).max(0.0);
        let len = self.edit.units().len();
        let at_start = Spot { pos: start, tail: false, on: start };
        let Some(l) = self.line(g, i, width, wrap) else { return at_start };
        let (m, trailing, moved) = unsafe {
            let mut trailing = windows::core::BOOL(0);
            let mut inside = windows::core::BOOL(0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            if l.layout.HitTestPoint(x, ty.min(l.height - 1.0), &mut trailing, &mut inside, &mut m).is_err() {
                return at_start;
            }
            // After the last character of a wrapped row is also before the first of the next.
            let (mut nx, mut ny) = (0.0f32, 0.0f32);
            let mut next = DWRITE_HIT_TEST_METRICS::default();
            let moved = trailing.as_bool() && l.layout.HitTestTextPosition(m.textPosition + m.length, false, &mut nx, &mut ny, &mut next).is_ok() && next.top > m.top + 0.5;
            (m, trailing.as_bool(), moved)
        };
        let on = start + m.textPosition as usize;
        let pos = on + if trailing { m.length as usize } else { 0 };
        let cut = pos == end && pos > start && pos < len && self.edit.units()[pos] != NL;
        Spot { pos, tail: trailing && (moved || cut), on }
    }

    /// The visual row holding `pos` (a wrapped line has several): its start and end, before any line break.
    fn row_range(&mut self, g: &Gfx, pos: usize, width: f32, wrap: bool) -> (usize, usize) {
        let (i, tail) = self.caret_piece(pos);
        let (a, b) = self.piece_range(i);
        let Some(l) = self.line(g, i, width, wrap) else { return (a, b) };
        let metrics = unsafe {
            let mut n = 0u32;
            let _ = l.layout.GetLineMetrics(None, &mut n);
            let mut v = vec![DWRITE_LINE_METRICS::default(); n as usize];
            if l.layout.GetLineMetrics(Some(&mut v), &mut n).is_err() {
                return (a, b);
            }
            v
        };
        let mut s = a;
        for (k, m) in metrics.iter().enumerate() {
            let e = s + m.length as usize;
            if pos < e + tail as usize || k + 1 == metrics.len() {
                return (s, (e - m.newlineLength as usize).min(b));
            }
            s = e;
        }
        (a, b)
    }

    /// What the find bar looks for (folded unless it matches case) and whether it does; None when it's closed or empty.
    fn query(&self) -> Option<(Vec<u16>, bool)> {
        let bar = self.bar.as_ref()?;
        let q: Vec<u16> = bar.find.edit.units().iter().map(|&u| if bar.case { u } else { fold(u) }).collect();
        (!q.is_empty()).then_some((q, bar.case))
    }

    /// The find bar's results for its query (worked out again when the text or the query changes): the first
    /// `MATCH_MAX`, and whether there are more.
    fn update_matches(&mut self) {
        let Some(bar) = &self.bar else {
            self.matches.clear();
            self.more_matches = false;
            self.matches_key = None;
            return;
        };
        let key = (self.version, bar.find.edit.units().to_vec(), bar.case);
        if self.matches_key.as_ref() == Some(&key) {
            return;
        }
        self.matches.clear();
        self.more_matches = false;
        if let Some((q, case)) = self.query() {
            let t = self.edit.units();
            let mut i = 0;
            while let Some(k) = find_from(t, &q, case, i) {
                if self.matches.len() == MATCH_MAX {
                    self.more_matches = true;
                    break;
                }
                i = k + q.len();
                self.matches.push((k, i));
            }
        }
        self.matches_key = Some(key);
    }

    /// The find bar's results that reach into `a..b`.
    fn matches_in(&self, a: usize, b: usize) -> Vec<(usize, usize)> {
        let from = self.matches.partition_point(|m| m.1 <= a);
        let mut v: Vec<(usize, usize)> = self.matches[from..].iter().take_while(|m| m.0 <= b).copied().collect();
        if let Some((q, case)) = self.query().filter(|_| self.more_matches) {
            let t = &self.edit.units()[..(b + q.len()).min(self.edit.units().len())];
            let mut i = self.matches.last().map_or(0, |m| m.1).max(a.saturating_sub(q.len()));
            while let Some(k) = find_from(t, &q, case, i).filter(|&k| k < b) {
                i = k + q.len();
                if i > a {
                    v.push((k, i));
                }
            }
        }
        v
    }

    /// The next `q` after the selection (or the one before it), round the end of the text if `around`.
    fn seek(&self, q: &[u16], case: bool, forward: bool, around: bool) -> Option<(usize, usize)> {
        let t = self.edit.units();
        let (a, b) = self.edit.selection();
        let k = if forward {
            find_from(t, q, case, b).or_else(|| if around { find_from(t, q, case, 0) } else { None })
        } else {
            find_back(t, q, case, a).or_else(|| if around { find_back(t, q, case, t.len()) } else { None })
        }?;
        Some((k, k + q.len()))
    }

    /// Every one of the find bar's results replaced by `with`, as one undo step: how many there were.
    fn replace_every(&mut self, with: &str) -> usize {
        self.update_matches();
        let mut n = self.matches.len();
        if n == 0 {
            return 0;
        }
        if let Some((q, case)) = self.query().filter(|_| self.more_matches) {
            // Past the ones counted: the text between the first and the last made in one pass.
            let with: Vec<u16> = with.encode_utf16().collect();
            let t = self.edit.units();
            let first = self.matches[0].0;
            let (mut out, mut last) = (Vec::with_capacity(t.len() - first), first);
            n = 0;
            while let Some(k) = find_from(t, &q, case, last) {
                out.extend_from_slice(&t[last..k]);
                out.extend_from_slice(&with);
                last = k + q.len();
                n += 1;
            }
            self.edit.replace_part(first, last, &out);
        } else {
            self.edit.replace_all(&self.matches.clone(), with);
        }
        self.changed();
        n
    }

    /// The characters selected (a pair is one).
    fn selected_chars(&mut self) -> usize {
        let (a, b) = self.edit.selection();
        let key = (self.version, a, b);
        if let Some((_, n)) = self.sel_chars.filter(|(k, _)| *k == key) {
            return n;
        }
        let u = &self.edit.units()[a..b];
        let n = u.len() - u.windows(2).filter(|w| (0xD800..0xDC00).contains(&w[0]) && (0xDC00..0xE000).contains(&w[1])).count();
        self.sel_chars = Some((key, n));
        n
    }

    /// `pos` is in Markdown's code: a fence's lines, or after a ` that opens some in its own.
    fn in_code(&mut self, pos: usize) -> bool {
        if !self.is_markdown() {
            return false;
        }
        let i = self.line_of(pos);
        let a = self.starts[i];
        self.fences().get(i).copied().unwrap_or(false) || self.edit.units()[a..pos].iter().filter(|&&c| c == b'`' as u16).count() % 2 == 1
    }

    /// The word at the caret isn't marked while it's being typed: it isn't finished yet.
    fn typing(&self, a: usize, b: usize) -> bool {
        let caret = self.edit.caret();
        self.focus == Focus::Text && self.typed == Some(caret) && caret >= a && caret <= b
    }
}

/// Where the parts sit: the card, the find bar, the gutter, the text, the scrollbars, the foot.
#[derive(Clone, Copy)]
struct Rects {
    card: D2D_RECT_F,
    bar: Option<D2D_RECT_F>,
    gutter: D2D_RECT_F,
    text: D2D_RECT_F,
    track: D2D_RECT_F,
    htrack: D2D_RECT_F,
    foot: D2D_RECT_F,
}

impl App {
    /// The text's lines and characters, for the status row and the info card (a text file has no pixels).
    pub(super) fn text_facts(&self) -> Option<(usize, usize)> {
        // The viewer's file, even with an untitled document over it.
        let path = self.current_path()?;
        let tv = self.text.docs.iter().find(|d| d.path == path).filter(|_| self.text_shown())?;
        if let Some((_, lines, chars)) = tv.facts.get().filter(|f| f.0 == tv.version) {
            return Some((lines, chars));
        }
        let u = tv.edit.units();
        let lines = u.iter().filter(|&&c| c == NL).count() + 1;
        // Characters as chars() counts them: a surrogate pair is one, a lone half one too.
        let pairs = u.windows(2).filter(|w| (0xD800..0xDC00).contains(&w[0]) && (0xDC00..0xE000).contains(&w[1])).count();
        let chars = u.len() - pairs;
        tv.facts.set(Some((tv.version, lines, chars)));
        Some((lines, chars))
    }

    pub(super) fn text_shown(&self) -> bool {
        self.text.shown && self.text.cur().is_some() && self.placeholder.is_none()
    }

    /// Switched to a document: has its file changed on disk meanwhile?
    pub(super) fn text_check_disk(&mut self) {
        self.text_poll();
    }

    /// The view, or one of its find bar's boxes, has the keyboard.
    pub(super) fn text_focused(&self) -> bool {
        self.text.cur().is_some_and(|t| t.focus != Focus::None) && self.text_shown()
    }

    /// The editor's status bar is in the window's status row: a Looker View window's, but in fullscreen.
    pub(super) fn text_foot_in_row(&self) -> bool {
        self.settings.text_status && self.on_page_rows() && self.text_shown()
    }

    fn text_rects(&self) -> Option<Rects> {
        let tv = self.text.cur()?;
        let card = self.sheet_area();
        let on_page = self.on_page();
        if card.right - card.left < 160.0 || card.bottom - card.top < 120.0 {
            return None;
        }
        let bar_h = match tv.bar.as_ref().map(|b| b.mode) {
            Some(BarMode::Replace) => 2.0 * BAR_ROW + 4.0,
            Some(_) => BAR_ROW + 4.0,
            None => 0.0,
        };
        // (On the page its boxes start at the top.)
        let bar_h = if on_page { (bar_h - BAR_INSET).max(0.0) } else { bar_h };
        let rows = self.text_rows_height();
        // (The find bar under a row of menus, off them by what its card has over it.)
        let rows = if on_page && rows > 0.0 && bar_h > 0.0 { rows + BAR_INSET } else { rows };
        // On the page, its foot is the window's status row.
        let in_row = self.text_foot_in_row();
        let bar = (bar_h > 0.0).then(|| rect(card.left, card.top + rows, card.right - card.left, bar_h));
        let top = card.top + rows + bar_h + if on_page && rows + bar_h == 0.0 { 0.0 } else { PAD / 2.0 };
        let body_bottom = card.bottom - if self.settings.text_status && !in_row { FOOT_BOX } else { 4.0 };
        let lines = tv.starts.len().max(1);
        let digits = lines.to_string().len().max(if on_page { 2 } else { 3 }) as f32;
        let digits_w = digits * tv.size * 0.55;
        // On the page the numbers (or the text, without them) start at its very edge, the scrollbar ends at the other,
        // and the text runs to its bottom, or to the scrollbar along it.
        let (gutter_w, gap, edge, bottom, hbar) = if on_page {
            let end = card.bottom - if self.settings.text_status && !in_row { FOOT_BOX } else { 0.0 };
            (if self.settings.text_numbers { digits_w + NUM_GAP } else { 0.0 }, if self.settings.text_numbers { 8.0 } else { 0.0 }, 0.0, end - if self.settings.text_wrap { 0.0 } else { ui::SCROLL_W + 4.0 }, end)
        } else {
            (if self.settings.text_numbers { digits_w + 22.0 } else { 6.0 }, 8.0, 4.0, body_bottom - 6.0, body_bottom - 4.0)
        };
        let gutter = D2D_RECT_F { left: card.left, top, right: card.left + gutter_w, bottom };
        let text = D2D_RECT_F { left: gutter.right + gap, top, right: card.right - edge - ui::SCROLL_W - 8.0, bottom };
        let track = rect(card.right - edge - ui::SCROLL_W, top, ui::SCROLL_W, text.bottom - top);
        let htrack = rect(text.left, hbar - ui::SCROLL_W, text.right - text.left, ui::SCROLL_W);
        let foot = if in_row {
            let (left, right) = self.status_span();
            let bottom = self.viewport().bottom;
            D2D_RECT_F { left, top: bottom - status_h(), right, bottom }
        } else {
            D2D_RECT_F { left: card.left, top: body_bottom, right: card.right, bottom: card.bottom }
        };
        Some(Rects { card, bar, gutter, text, track, htrack, foot })
    }

    /// Runs `f` with the view, the graphics, the rects, the line tops (laying out what `view_lines` shows) and the
    /// text's width and wrap.
    fn with_text<R>(&mut self, view_lines: bool, f: impl FnOnce(&mut TextView, &Gfx, &Rects, &[f32], f32, bool) -> R) -> Option<R> {
        let r = self.text_rects()?;
        let wrap = self.settings.text_wrap;
        let g = self.gfx.take()?;
        let out = self.text.cur_mut().map(|tv| {
            let width = r.text.right - r.text.left - 4.0;
            let view = view_lines.then(|| (tv.scroll, tv.scroll + (r.text.bottom - r.text.top)));
            let tops = tv.tops(&g, width, wrap, view);
            f(tv, &g, &r, &tops, width, wrap)
        });
        self.gfx = Some(g);
        out
    }

    pub(super) fn draw_text_view(&mut self, g: &Gfx) {
        if !self.text_shown() {
            return;
        }
        let Some(r) = self.text_rects() else { return };
        let t = theme::t();
        let wrap = self.settings.text_wrap;
        let width = r.text.right - r.text.left - 4.0;
        let view_h = r.text.bottom - r.text.top;
        let focused_text = self.text_focused() && self.text.cur().is_some_and(|tv| tv.focus == Focus::Text);
        let focused_any = self.text_focused();
        let (mouse, pressed) = (self.mouse, self.pressed);

        // The wheel's glide, a step on.
        if self.text.cur_mut().is_some_and(|tv| crate::motion::glide_step(&mut tv.glide, &mut tv.scroll)) {
            self.invalidate();
        }
        // A drag held past the top or bottom keeps scrolling, as it does in Notepad.
        if let Some(tv) = self.text.cur_mut() {
            if matches!(tv.drag, Some(Drag::Select | Drag::Words { .. } | Drag::Move { to: Some(_), .. })) && pressed == Some(Hit::TextView) {
                let over = if mouse.1 < r.text.top { mouse.1 - r.text.top } else if mouse.1 > r.text.bottom { mouse.1 - r.text.bottom } else { 0.0 };
                let side = if !wrap && mouse.0 < r.text.left { mouse.0 - r.text.left } else if !wrap && mouse.0 > r.text.right { mouse.0 - r.text.right } else { 0.0 };
                if over != 0.0 || side != 0.0 {
                    tv.glide = None;
                    tv.scroll += over.clamp(-60.0, 60.0) * 0.5;
                    tv.scroll_x = (tv.scroll_x + side.clamp(-60.0, 60.0) * 0.5).max(0.0);
                    self.invalidate();
                }
            }
        }
        let md = self.settings.text_markdown;
        let on_page = self.on_page();
        let Some(tv) = self.text.cur_mut() else { return };
        let md_view = md && tv.is_markdown();
        if md_view != tv.md_view {
            tv.md_view = md_view;
            tv.drop_layouts();
        }
        if tv.lang().is_some() || tv.md_view {
            tv.syn_palette(g);
        }
        tv.update_matches();
        let mut tops = tv.tops(g, width, wrap, Some((tv.scroll, tv.scroll + view_h)));
        // The caret into view after a key or an edit, clear of where the text fades.
        if tv.reveal {
            tv.reveal = false;
            tv.glide = None;
            let (x, top, h) = tv.caret_xy(g, &tops, tv.edit.caret(), width, wrap);
            let (above, below) = if on_page && view_h > 4.0 * h + FADE_TOP + FADE_BOTTOM { (FADE_TOP, FADE_BOTTOM) } else { (0.0, 0.0) };
            if top - above < tv.scroll {
                tv.scroll = (top - above).max(0.0);
            } else if top + h + below > tv.scroll + view_h {
                tv.scroll = top + h + below - view_h;
            }
            if !wrap {
                let vw = r.text.right - r.text.left;
                if x < tv.scroll_x {
                    tv.scroll_x = (x - 40.0).max(0.0);
                } else if x > tv.scroll_x + vw - 8.0 {
                    tv.scroll_x = x - vw + 40.0;
                }
            }
            tops = tv.tops(g, width, wrap, Some((tv.scroll, tv.scroll + view_h)));
        }
        let total_h = *tops.last().unwrap_or(&0.0) + view_h * 0.5;
        let max_scroll = (total_h - view_h).max(0.0);
        tv.scroll = tv.scroll.clamp(0.0, max_scroll);
        if let Some(gl) = &mut tv.glide {
            gl.to = gl.to.clamp(0.0, max_scroll);
        }
        let vw = r.text.right - r.text.left;
        let max_x = if wrap { 0.0 } else { (tv.max_w + 40.0 - vw).max(0.0) };
        tv.scroll_x = tv.scroll_x.clamp(0.0, max_x);
        let (scroll, scroll_x) = (tv.scroll, tv.scroll_x);
        let tops = tv.tops(g, width, wrap, Some((scroll, scroll + view_h)));
        let n = tops.len() - 1;
        let first = tops.partition_point(|&y| y <= scroll).saturating_sub(1).min(n.saturating_sub(1));
        let row = tv.row_h();
        let fmt = tv.format(g, wrap);
        let spell_lines = (first, tops.partition_point(|&y| y < scroll + view_h).min(n));
        self.text_spell_lines(spell_lines.0, spell_lines.1);
        self.text_check();

        // The card, as the explorer's and the info card's, with their shadow; none on the page.
        if !on_page {
            ui::shadow(g, r.card, 9.0);
            g.fill_round(r.card, 9.0, rgb(t.sidebar));
            ui::stroke(g, r.card, 9.0, rgb(t.divider));
        }
        self.hits.add(Hit::TextView, D2D_RECT_F { left: r.card.left, right: r.track.left - 2.0, top: r.gutter.top - PAD / 2.0, bottom: r.text.bottom + 6.0 });
        // Not dimmed without the keyboard (2026-11-15; it was from 2026-11-12): only the selection goes grey
        // (below).
        g.push_fade(1.0, 1.0, 0.0, 0.0);
        self.draw_text_rows(g, r.card);
        let spell_on = self.settings.text_spell;

        let Some(tv) = self.text.cur_mut() else {
            g.pop_fade();
            return;
        };
        let ox = r.text.left - scroll_x;
        let oy = r.text.top - scroll;
        let (sa, sb) = tv.edit.selection();
        let caret = tv.edit.caret();
        let caret_on = tv.caret_on;
        let ch_w = tv.metrics.1;
        let mut caret_rect = None;
        // On the page it fades out where there's more above and below, with no edge to stop at.
        if on_page {
            // (A caret at the text's edge isn't cut off.)
            let more = (tops.last().copied().unwrap_or(0.0) - scroll - view_h).clamp(0.0, FADE_BOTTOM);
            g.push_vfade_layer(D2D_RECT_F { left: r.gutter.left - 2.0, right: r.text.right + 2.0, ..r.text }, scroll.min(FADE_TOP), more);
        }
        g.push_clip(D2D_RECT_F { left: r.text.left - 2.0, right: r.text.right + 2.0, top: r.text.top, bottom: r.text.bottom });
        // VEIL's launcher's typing streak, drawn first so the lines go over it, and the caret's fade (`ui::caret_fx`).
        let caret_alpha = if focused_text && sa == sb {
            let (x, top, h) = tv.caret_xy(g, &tops, caret, width, wrap);
            let (tail, a) = crate::ui::caret_fx(&*tv as *const TextView as usize, x, top);
            if let Some(tl) = tail {
                crate::ui::draw_caret_trail(g, ox + tl, g.snap(ox + x), oy + top, h);
            }
            a
        } else {
            1.0
        };
        let mut i = first;
        let mut visible = Vec::new();
        while i < n && tops[i] < scroll + view_h {
            visible.push(i);
            i += 1;
        }
        let shown = match (visible.first(), visible.last()) {
            (Some(&a), Some(&b)) => (tv.piece_range(a).0, tv.piece_range(b).1),
            _ => (0, 0),
        };
        let matches = tv.matches_in(shown.0, shown.1);
        let lang = tv.lang();
        let brackets = match lang {
            Some(l) if focused_text && !tv.edit.has_selection() => tv.bracket_pair(l),
            _ => None,
        };
        let problems: Vec<Problem> = tv.live_problems().to_vec();
        let error_c = rgb(0xE5484D);
        let warn_c = rgb(t.warn);
        // Lines with a problem on them (their numbers go red): (line, warning only).
        let mut bad_lines: Vec<(usize, bool)> = Vec::new();
        let squiggle = |x0: f32, x1: f32, base: f32, c: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F| {
            let mut pts = Vec::new();
            let mut x = x0;
            let mut up = false;
            while x <= x1 {
                pts.push((x, if up { base - 1.5 } else { base + 0.5 }));
                x += 2.0;
                up = !up;
            }
            if pts.len() > 1 {
                g.polyline(&pts, c, 1.0);
            }
        };
        for &i in &visible {
            let (a, b) = tv.piece_range(i);
            // (Not where a very long line is cut to be laid out.)
            let ends = tv.edit.units().get(b).is_none_or(|&c| c == NL);
            let has_nl = i + 1 < n && ends;
            let number = tv.line_of(a);
            let y = oy + tops[i];
            let Some(line) = tv.line(g, i, width, wrap) else { continue };
            let l = line.layout.clone();
            let ranges = |from: usize, to: usize| -> Vec<DWRITE_HIT_TEST_METRICS> {
                unsafe {
                    let mut cnt = 0u32;
                    let _ = l.HitTestTextRange(from as u32, (to - from) as u32, 0.0, 0.0, None, &mut cnt);
                    let mut v = vec![DWRITE_HIT_TEST_METRICS::default(); cnt as usize];
                    if l.HitTestTextRange(from as u32, (to - from) as u32, 0.0, 0.0, Some(&mut v), &mut cnt).is_err() {
                        return Vec::new();
                    }
                    v.truncate(cnt as usize);
                    v
                }
            };
            // Find results on this line, then the selection over them.
            for &(ma, mb) in &matches[matches.partition_point(|m| m.1 <= a)..] {
                if ma > b {
                    break;
                }
                if mb > a && ma < b {
                    for m in ranges(ma.max(a) - a, mb.min(b) - a) {
                        g.fill(rect(ox + m.left, y + m.top, m.width.max(2.0), m.height), gfx::rgba(t.accent, 0.22));
                    }
                }
            }
            if sa < sb && sb > a && sa <= b {
                let (la, lb) = (sa.max(a) - a, sb.min(b) - a);
                // White, not the accent: the text colour, so white on the dark themes and still
                // visible on the light ones.
                let sel = gfx::rgba(t.text, if focused_any { 0.30 } else { 0.16 });
                if la < lb {
                    for m in ranges(la, lb) {
                        g.fill(rect(ox + m.left, y + m.top, m.width, m.height), sel);
                    }
                }
                // The line break itself, when it's selected: a sliver past the line's end.
                if has_nl && sb > b {
                    let (ex, et, eh) = unsafe {
                        let (mut x, mut yy) = (0.0f32, 0.0f32);
                        let mut m = DWRITE_HIT_TEST_METRICS::default();
                        let _ = l.HitTestTextPosition((b - a) as u32, false, &mut x, &mut yy, &mut m);
                        (x, m.top, m.height)
                    };
                    g.fill(rect(ox + ex, y + et, ch_w * 0.6, eh.max(row)), sel);
                }
            }
            // The bracket at the caret and its partner, boxed.
            if let Some((p, q)) = brackets {
                for k in [p, q] {
                    if k >= a && k < b {
                        for m in ranges(k - a, k - a + 1) {
                            g.fill(rect(ox + m.left, y + m.top, m.width, m.height), gfx::rgba(t.text, 0.20));
                        }
                    }
                }
            }
            g.draw_layout(&l, ox, y, rgb(t.text));
            // Spelling mistakes: a red squiggle under each.
            if spell_on {
                for m in tv.spell.get(&i).cloned().unwrap_or_default() {
                    if tv.typing(a + m.start, a + m.end) {
                        continue;
                    }
                    for h in ranges(m.start.min(b - a), m.end.min(b - a)) {
                        squiggle(ox + h.left, ox + h.left + h.width, y + h.top + h.height - 1.5, error_c);
                    }
                }
            }
            // Code's problems: red (errors) or amber (warnings) squiggles; a point one character wide.
            let from = problems.partition_point(|p| p.b.max(p.a + 1) <= a);
            for p in problems[from..].iter().take_while(|p| p.a < b || (p.a == b && ends)) {
                let c = if p.warning { warn_c } else { error_c };
                match bad_lines.last_mut() {
                    Some((li, w)) if *li == number => *w &= p.warning,
                    _ => bad_lines.push((number, p.warning)),
                }
                let (pa, pb) = (p.a.max(a) - a, p.b.min(b).max(p.a.max(a)) - a);
                if pa < pb {
                    for h in ranges(pa, pb) {
                        squiggle(ox + h.left, ox + h.left + h.width, y + h.top + h.height - 1.5, c);
                    }
                } else {
                    let (x, top, h) = unsafe {
                        let (mut x, mut yy) = (0.0f32, 0.0f32);
                        let mut m = DWRITE_HIT_TEST_METRICS::default();
                        let _ = l.HitTestTextPosition(pa as u32, false, &mut x, &mut yy, &mut m);
                        (x, m.top, m.height.max(row))
                    };
                    squiggle(ox + x, ox + x + ch_w.max(6.0), y + top + h - 1.5, c);
                }
            }
        }
        // The caret, and where a dragged selection would drop.
        if focused_text || matches!(tv.drag, Some(Drag::Move { to: Some(_), .. })) {
            let at = match tv.drag {
                Some(Drag::Move { to: Some(to), .. }) => to,
                _ => caret,
            };
            let (x, top, h) = tv.caret_xy(g, &tops, at, width, wrap);
            let cr = rect(g.snap(ox + x), oy + top, 1.5, h);
            if focused_text {
                caret_rect = Some(cr);
            }
            if at != caret {
                g.fill(cr, rgb(t.accent));
            } else if caret_on {
                g.fill(cr, gfx::rgba(t.text, caret_alpha));
            }
        }
        g.pop_clip();

        // The line numbers, the caret's brighter.
        if let Some(fmt) = &fmt {
            let caret_line = tv.line_of(caret);
            g.push_clip(r.gutter);
            for &i in &visible {
                let a = tv.piece_range(i).0;
                let i_line = tv.line_of(a);
                if tv.starts[i_line] != a {
                    continue; // a very long line's further pieces
                }
                let nr = rect(r.gutter.left, oy + tops[i], r.gutter.right - r.gutter.left - NUM_GAP, row);
                let c = match bad_lines.iter().find(|b| b.0 == i_line) {
                    Some((_, true)) => warn_c,
                    Some(_) => error_c,
                    None => rgb(if i_line == caret_line { t.label } else { t.placeholder }),
                };
                g.text_tabular(&wide(&(i_line + 1).to_string()), fmt, nr, c, Align::Right);
            }
            g.pop_clip();
        }
        if on_page {
            g.pop_layer();
        }

        // The scrollbars, when it overflows.
        let held = matches!(tv.drag, Some(Drag::Thumb));
        let hheld = matches!(tv.drag, Some(Drag::HThumb));
        if max_scroll > 0.0 {
            let track_h = r.track.bottom - r.track.top;
            let thumb_h = (track_h * view_h / total_h).max(28.0);
            let ty = r.track.top + (track_h - thumb_h) * scroll / max_scroll;
            // Where the problems are, marked on the track.
            let mut last_y = f32::MIN;
            for p in problems.iter().take(2000) {
                let li = tv.piece_of(p.a.min(tv.edit.units().len()));
                let my = (r.track.top + track_h * tops.get(li).copied().unwrap_or(0.0) / total_h.max(1.0)).round();
                if my - last_y >= 2.0 {
                    g.fill(rect(r.track.left, my, ui::SCROLL_W, 2.0), if p.warning { warn_c } else { error_c });
                    last_y = my;
                }
            }
            self.hits.add(Hit::TextScroll, D2D_RECT_F { left: r.track.left - 2.0, right: r.track.right + 2.0, ..r.track });
            let lit = self.fades.hover(Hit::TextScroll, held || self.hover == Some(Hit::TextScroll));
            ui::scroll_thumb(g, rect(r.track.left, ty, ui::SCROLL_W, thumb_h), lit);
        }
        if max_x > 0.0 {
            let track_w = r.htrack.right - r.htrack.left;
            let thumb_w = (track_w * vw / (vw + max_x)).max(28.0);
            let tx = r.htrack.left + (track_w - thumb_w) * scroll_x / max_x;
            self.hits.add(Hit::TextHScroll, D2D_RECT_F { top: r.htrack.top - 2.0, bottom: r.htrack.bottom + 2.0, ..r.htrack });
            let lit = self.fades.hover(Hit::TextHScroll, hheld || self.hover == Some(Hit::TextHScroll));
            ui::scroll_thumb(g, rect(tx, r.htrack.top, thumb_w, ui::SCROLL_W), lit);
        }

        self.draw_text_bar(g, &r);
        if self.settings.text_status && !self.text_foot_in_row() {
            self.draw_text_foot(g, &r);
        }
        g.pop_fade();
        self.caret_rect = caret_rect.or(self.caret_rect.filter(|_| !focused_text));
        if focused_text {
            self.place_ime();
        }
        self.text_uia_sync();
    }

    /// The find bar: Find (and Replace) or Go to line, with their buttons.
    fn draw_text_bar(&mut self, g: &Gfx, r: &Rects) {
        let Some(br) = r.bar else { return };
        let t = theme::t();
        let focus = self.text.cur().map_or(Focus::None, |tv| tv.focus);
        let Some(tv) = self.text.cur() else { return };
        let Some(bar) = tv.bar.as_ref() else { return };
        let mode = bar.mode;
        let (case, wrap_around) = (bar.case, bar.wrap_around);
        let (count, more) = (tv.matches.len(), if tv.more_matches { "+" } else { "" });
        let (sa, sb) = tv.edit.selection();
        let current = tv.matches.iter().position(|&m| m == (sa, sb));
        let has_query = !bar.find.edit.units().is_empty();
        if !self.on_page() {
            g.hline(br.left + 1.0, br.bottom, br.right - br.left - 2.0, rgb(t.divider));
        }
        self.hits.add(Hit::TextBar, br);
        let btn = 28.0;
        let (side, over) = if self.on_page() { (0.0, 0.0) } else { (10.0, BAR_INSET) };
        let row1 = rect(br.left + side, br.top + over, br.right - br.left - 2.0 * side, btn);
        let button = |app: &mut App, id: u8, r: D2D_RECT_F, glyph: u16, on: Option<bool>, enabled: bool| {
            let hit = Hit::TextButton(id);
            if enabled {
                app.hits.add(hit, r);
            }
            let st = app.state(hit, enabled);
            let kind = match on {
                Some(on) => ui::Kind::Toggle(on),
                None => ui::Kind::Standard,
            };
            let fg = ui::quiet_frame(g, r, kind, &st);
            g.text(&[glyph], &g.fonts.icons, r, fg, Align::Center);
        };
        let mut right = row1.right;
        let mut take = |w: f32| {
            right -= w;
            let x = right;
            right -= 4.0;
            rect(x, row1.top, w, btn)
        };
        let close = take(btn);
        button(self, 2, close, 0xE711, None, true);
        if mode == BarMode::GoTo {
            let go = take(64.0);
            let hit = Hit::TextButton(8);
            self.hits.add(hit, go);
            let st = self.state(hit, true);
            let fg = ui::quiet_frame(g, go, ui::Kind::Standard, &st);
            g.text(&wide("Go"), &g.fonts.body, go, fg, Align::Center);
            let label = rect(row1.left, row1.top, 92.0, btn);
            g.text(&wide("Go to line"), &g.fonts.body, label, rgb(t.label), Align::Left);
            let field = D2D_RECT_F { left: label.right, right: right - 4.0, ..row1 };
            self.hits.add(Hit::TextField(2), field);
            if let Some(f) = self.text.cur_mut().and_then(|tv| tv.bar.as_mut()) {
                let c = f.goto.draw(g, field, t, focus == Focus::GoTo, 0.0, None);
                if focus == Focus::GoTo {
                    self.caret_rect = c;
                }
            }
            return;
        }
        let wrap_btn = take(btn);
        button(self, 4, wrap_btn, 0xE8EE, Some(wrap_around), true);
        let case_btn = take(btn);
        button(self, 3, case_btn, 0xF80A, Some(case), true);
        let next = take(btn);
        button(self, 1, next, 0xE70D, None, has_query);
        let prev = take(btn);
        button(self, 0, prev, 0xE70E, None, has_query);
        let status = if !has_query {
            String::new()
        } else if count == 0 {
            "No results".into()
        } else {
            match current {
                Some(k) => format!("{} of {count}{more}", k + 1),
                None => format!("{count}{more} results"),
            }
        };
        let sw = 96.0;
        let status_r = take(sw);
        g.text_tabular(&wide(&status), &g.fonts.caption, status_r, rgb(t.label), Align::Right);
        let expand = rect(row1.left, row1.top, btn, btn);
        button(self, 7, expand, if mode == BarMode::Replace { 0xE70D } else { 0xE76C }, None, true);
        let field = D2D_RECT_F { left: expand.right + 6.0, right: right - 4.0, ..row1 };
        self.hits.add(Hit::TextField(0), field);
        let mut caret = None;
        if let Some(b) = self.text.cur_mut().and_then(|tv| tv.bar.as_mut()) {
            let c = b.find.draw(g, field, t, focus == Focus::Find, 0.0, None);
            if focus == Focus::Find {
                caret = c;
            }
        }
        if mode == BarMode::Replace {
            let row2 = D2D_RECT_F { top: row1.bottom + 8.0, bottom: row1.bottom + 8.0 + btn, ..row1 };
            let all = rect(row2.right - 92.0, row2.top, 92.0, btn);
            let one = rect(all.left - 4.0 - 76.0, row2.top, 76.0, btn);
            for (id, rr, label) in [(5u8, one, "Replace"), (6, all, "Replace all")] {
                let hit = Hit::TextButton(id);
                let enabled = has_query && !self.text.cur().is_some_and(|tv| tv.read_only);
                if enabled {
                    self.hits.add(hit, rr);
                }
                let st = self.state(hit, enabled);
                let fg = ui::quiet_frame(g, rr, ui::Kind::Standard, &st);
                g.text(&wide(label), &g.fonts.body, rr, fg, Align::Center);
            }
            let rfield = D2D_RECT_F { left: field.left, right: one.left - 8.0, ..row2 };
            self.hits.add(Hit::TextField(1), rfield);
            if let Some(b) = self.text.cur_mut().and_then(|tv| tv.bar.as_mut()) {
                let c = b.replace.draw(g, rfield, t, focus == Focus::Replace, 0.0, None);
                if focus == Focus::Replace {
                    caret = c;
                }
            }
        }
        if caret.is_some() {
            self.caret_rect = caret;
        }
    }

    /// The foot in the window's status row (drawn with the row: the strip over it dimmed it).
    pub(super) fn draw_text_foot_row(&mut self, g: &Gfx) {
        if let Some(r) = self.text_rects() {
            self.draw_text_foot(g, &r);
        }
    }

    /// The foot: where the caret is and what's selected on the left; on the right whether it's edited, then the
    /// encoding, the line endings and Word wrap (each a button) and the size.
    fn draw_text_foot(&mut self, g: &Gfx, r: &Rects) {
        let t = theme::t();
        let wrap = self.settings.text_wrap;
        let in_row = self.text_foot_in_row();
        let on_page = self.on_page();
        // In the status row: the counter keeps its place at the right, and the row's own facts come before the encoding.
        let counter = self.status_rank().filter(|_| in_row).map_or(0.0, |s| g.measure_tabular(&wide(&s), &g.fonts.caption) + 16.0);
        let facts = if in_row { self.text_facts().map(|(lines, _)| lines) } else { None }.map(|lines| {
            let size = self.info.as_ref().map_or(String::new(), |i| format!("{STATUS_SEP}{}", format_bytes(i.size)));
            format!("{lines} line{}{size}", if lines == 1 { "" } else { "s" })
        });
        let Some(tv) = self.text.cur_mut() else { return };
        if !on_page {
            g.hline(r.foot.left + 1.0, r.foot.top, r.foot.right - r.foot.left - 2.0, rgb(t.divider));
        }
        let caret = tv.edit.caret();
        let line = tv.line_of(caret);
        let col = caret - tv.starts[line];
        let mut left = format!("Ln {}, Col {}", line + 1, col + 1);
        let (a, b) = tv.edit.selection();
        if a < b {
            let chars = tv.selected_chars();
            left.push_str(&format!("   {chars} selected"));
        }
        let (ft, fr) = if in_row {
            let ft = r.foot.top + (r.foot.bottom - r.foot.top - FOOT_H) / 2.0;
            (ft, D2D_RECT_F { right: r.foot.right - counter, top: ft, bottom: ft + FOOT_H, ..r.foot })
        } else {
            let ft = r.foot.top + 8.0;
            // (Its last button's text ends at the edge, its own padding past it.)
            let (l, e) = if on_page { (0.0, -8.0) } else { (12.0, 8.0) };
            (ft, D2D_RECT_F { left: r.foot.left + l, right: r.foot.right - e, top: ft, bottom: ft + FOOT_H })
        };
        g.text_tabular(&wide(&left), &g.fonts.caption, fr, rgb(t.label), Align::Left);
        let note = if let Some(e) = &tv.error {
            Some(e.clone())
        } else if tv.read_only {
            Some(if crate::explorer::is_recycled(&tv.path) { "Read only: in the Recycle Bin" } else if crate::tempfiles::is_opened(&tv.path) { "Read only: in an archive" } else { "Read only: too large to edit" }.into())
        } else if tv.disk_changed {
            Some("Changed on disk".into())
        } else if tv.dirty() {
            Some("Edited".into())
        } else {
            None
        };
        let eol = if tv.mixed.is_some() { "Mixed" } else { tv.eol.short() };
        let chips = [(2u8, if wrap { "Word wrap: on".to_string() } else { "Word wrap: off".to_string() }), (1, eol.to_string()), (0, tv.encoding.label().to_string())];
        let ro = tv.read_only;
        let size = format!("{}%", (tv.size / tv.font.px.max(1.0) * 100.0).round());
        let mut x = fr.right;
        let sw = g.measure_tabular(&wide(&size), &g.fonts.caption).ceil() + 12.0;
        x -= sw;
        g.text_tabular(&wide(&size), &g.fonts.caption, rect(x, ft, sw, FOOT_H), rgb(t.label), Align::Center);
        // (As many as fit clear of the caret's place: an Inspector beside the list can be narrow.)
        let left_end = fr.left + g.measure_tabular(&wide(&left), &g.fonts.caption).ceil() + 8.0;
        for (id, label) in chips {
            let w = g.measure(&wide(&label), &g.fonts.caption).ceil() + 16.0;
            if x - w - 2.0 < left_end {
                break;
            }
            x -= w + 2.0;
            let cr = rect(x, ft + 3.0, w, FOOT_H - 6.0);
            // (What it's saved in isn't picked for a file that can't be saved.)
            let fg = if ro && id != 2 {
                rgb(t.label)
            } else {
                let hit = Hit::TextFoot(id);
                self.hits.add(hit, cr);
                let st = self.state(hit, true);
                ui::quiet_frame(g, cr, ui::Kind::Standard, &st)
            };
            g.text(&wide(&label), &g.fonts.caption, cr, fg, Align::Center);
        }
        // (Where there's room for the check's line as well.)
        if let Some(s) = facts {
            let w = g.measure_tabular(&wide(&s), &g.fonts.caption).ceil() + 16.0;
            if x - w > left_end + 200.0 {
                x -= w + 2.0;
                g.text_tabular(&wide(&s), &g.fonts.caption, rect(x, ft, w, FOOT_H), rgb(t.label), Align::Center);
            }
        }
        let mut note_left = x;
        if let Some(note) = note.filter(|_| x - left_end > 40.0) {
            let note = fit_text(g, &note, &g.fonts.caption, x - left_end - 24.0);
            let w = g.measure(&wide(&note), &g.fonts.caption).ceil() + 12.0;
            note_left = x - w - 4.0;
            g.text(&wide(&note), &g.fonts.caption, rect(x - w - 4.0, ft, w, FOOT_H), rgb(if self.text.cur().is_some_and(|tv| tv.disk_changed) { t.warn } else { t.label }), Align::Center);
        }
        // A code file's check: "Valid JSON", or its first problem (a button to the next one).
        let Some(tv) = self.text.cur_mut() else { return };
        let Some(lang) = tv.lang().filter(|_| !tv.read_only && tv.problems_key.1 == tv.lang()) else { return };
        let (glyph, colour, label) = match tv.problems.first().cloned() {
            None if lang.full_check() => (0xE930u16, rgb(t.label), format!("Valid {}", lang.name())),
            None => (0xE930u16, rgb(t.label), "Brackets and quotes OK".to_string()),
            Some(p) => {
                let line = tv.line_of(p.a.min(tv.edit.units().len())) + 1;
                let more = if tv.problems.len() > 1 { format!("  (+{} more)", tv.problems.len() - 1) } else { String::new() };
                let any_error = tv.problems.iter().any(|p| !p.warning);
                (if any_error { 0xE783 } else { 0xE7BA }, rgb(if any_error { 0xE5484D } else { t.warn }), format!("Line {line}: {}{more}", p.message))
            }
        };
        let clickable = glyph != 0xE930;
        let sx = fr.left + g.measure_tabular(&wide(&left), &g.fonts.caption).ceil() + 20.0;
        let avail = note_left - 8.0 - sx - 30.0;
        if avail < 40.0 {
            return;
        }
        let label = fit_text(g, &label, &g.fonts.caption, avail);
        let w = g.measure(&wide(&label), &g.fonts.caption).ceil() + 30.0;
        let br = rect(sx, ft + 3.0, w, FOOT_H - 6.0);
        let fg = if clickable {
            let hit = Hit::TextFoot(3);
            self.hits.add(hit, br);
            let st = self.state(hit, true);
            ui::quiet_frame(g, br, ui::Kind::Standard, &st)
        } else {
            rgb(t.label)
        };
        g.text(&[glyph], &g.fonts.caption_icons, rect(br.left + 6.0, br.top, 16.0, br.bottom - br.top), colour, Align::Center);
        g.text(&wide(&label), &g.fonts.caption, D2D_RECT_F { left: br.left + 24.0, ..br }, fg, Align::Left);
    }

    /// The checker's results filed with their documents, and the document shown sent to it when its text (or
    /// language) has changed since.
    fn text_check(&mut self) {
        let hwnd = self.hwnd;
        let super::texttabs::TextDocs { docs, active, checker, .. } = &mut self.text;
        if let Some(c) = checker.as_ref() {
            for d in c.take() {
                if let Some(tv) = docs.iter_mut().find(|t| t.id == d.doc) {
                    // (A file that can't be checked has no note at the foot.)
                    tv.problems_key = (d.version, tv.check_sent.1.filter(|_| d.problems.is_some()));
                    tv.problems = d.problems.unwrap_or_default();
                }
            }
        }
        let Some(tv) = docs.get_mut(*active) else { return };
        let Some(lang) = tv.lang().filter(|l| !tv.read_only && l.checked()) else { return };
        let key = (tv.version, Some(lang));
        if tv.check_sent == key {
            return;
        }
        // Typing waits for a pause; a file just opened is checked at once.
        let wait = tv.check_sent.0 != u64::MAX && tv.check_sent.1 == Some(lang);
        tv.check_sent = key;
        let job = crate::syntax::Job { doc: tv.id, version: tv.version, lang, text: tv.edit.text(), wait };
        checker.get_or_insert_with(|| crate::syntax::Checker::start(hwnd)).want(job);
    }

    /// The foot's problem button: the caret to the next problem after it (round to the first), selecting it.
    fn text_next_problem(&mut self) {
        let Some(tv) = self.text.cur_mut() else { return };
        let caret = tv.edit.caret();
        let n = tv.edit.units().len();
        let Some(p) = tv.problems.iter().find(|p| p.a > caret).or(tv.problems.first()).cloned() else { return };
        tv.edit.select(p.a.min(n), p.b.min(n));
        tv.focus = Focus::Text;
        tv.reveal = true;
        tv.goal_x = None;
        tv.caret_on = true;
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
    }

    // --- The mouse ----------------------------------------------------------------------------------

    /// A press in the text: the caret there and the keyboard to the view. Shift extends; a press on the selection
    /// may become a drag of it; a double-click picks the word and a third click soon after the line.
    pub(super) fn text_press(&mut self, x: f32, y: f32, double: bool) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        self.explorer.focused = false;
        let triple = self.text.cur().and_then(|tv| tv.last_double).is_some_and(|(at, px, py)| {
            at.elapsed().as_millis() < unsafe { GetDoubleClickTime() } as u128 && (px - x).abs() < 4.0 && (py - y).abs() < 4.0
        });
        let Some(at) = self.with_text(false, |tv, g, r, tops, width, wrap| tv.pos_at(g, tops, x - r.text.left + tv.scroll_x, y - r.text.top + tv.scroll, width, wrap)) else { return };
        let pos = at.pos;
        let was = self.text.cur().map_or(Focus::None, |tv| tv.focus);
        let Some(tv) = self.text.cur_mut() else { return };
        tv.focus = Focus::Text;
        tv.goal_x = None;
        tv.caret_on = true;
        tv.typed = None;
        tv.tail = at.tail.then_some(pos).filter(|_| !double && !triple);
        if double {
            tv.last_double = Some((Instant::now(), x, y));
            let (a, b) = tv.edit.word_at(at.on);
            tv.edit.select(a, b);
            tv.drag = Some(Drag::Words { a, b });
        } else if triple {
            tv.last_double = None;
            let i = tv.line_of(pos);
            let (a, b) = tv.line_range(i);
            let n = tv.edit.units().len();
            tv.edit.select(a, (b + 1).min(n));
            tv.drag = None;
        } else {
            let (a, b) = tv.edit.selection();
            if !shift && a < b && pos > a && pos < b {
                tv.drag = Some(Drag::Move { pos, x, y, to: None });
            } else {
                let anchor = if shift { tv.edit.anchor() } else { pos };
                tv.edit.select(anchor, pos);
                tv.drag = Some(Drag::Select);
            }
        }
        if was == Focus::None {
            self.set_ime(true);
        }
        self.restart_caret();
        self.invalidate();
    }

    /// The pointer moved with the button down in the text.
    pub(super) fn text_drag(&mut self, x: f32, y: f32) {
        let Some(drag) = self.text.cur().and_then(|tv| tv.drag) else { return };
        if let Drag::Move { x: px, y: py, to: None, .. } = drag {
            if (x - px).abs() + (y - py).abs() < 5.0 {
                return;
            }
        }
        let Some(at) = self.with_text(false, |tv, g, r, tops, width, wrap| tv.pos_at(g, tops, x - r.text.left + tv.scroll_x, y - r.text.top + tv.scroll, width, wrap)) else { return };
        let pos = at.pos;
        let Some(tv) = self.text.cur_mut() else { return };
        match drag {
            Drag::Select => {
                let anchor = tv.edit.anchor();
                tv.edit.select(anchor, pos);
                tv.tail = at.tail.then_some(pos);
            }
            Drag::Words { a, b } => {
                let w = tv.edit.word_at(at.on);
                if w.0 < a {
                    tv.edit.select(b, w.0);
                } else {
                    tv.edit.select(a, w.1.max(b));
                }
            }
            Drag::Move { pos: p0, x: px, y: py, .. } => tv.drag = Some(Drag::Move { pos: p0, x: px, y: py, to: Some(pos) }),
            _ => {}
        }
        self.invalidate();
    }

    pub(super) fn text_release(&mut self) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let Some(tv) = self.text.cur_mut() else { return };
        match tv.drag.take() {
            // A click on the selection that didn't move: the caret goes there.
            Some(Drag::Move { pos, to: None, .. }) => tv.edit.select(pos, pos),
            // Dropped: the text moves there (Ctrl copies), unless that's inside itself.
            Some(Drag::Move { to: Some(to), .. }) if !tv.read_only => {
                tv.edit.move_selection(to, ctrl);
                tv.changed();
            }
            _ => {}
        }
        self.invalidate();
    }

    pub(super) fn text_scroll_press(&mut self, x: f32, y: f32, horizontal: bool) {
        if let Some(tv) = self.text.cur_mut() {
            tv.drag = Some(if horizontal { Drag::HThumb } else { Drag::Thumb });
            tv.thumb_grab = None;
        }
        self.text_scroll_drag(x, y);
    }

    pub(super) fn text_scroll_drag(&mut self, x: f32, y: f32) {
        let horizontal = self.text.cur().is_some_and(|tv| tv.drag == Some(Drag::HThumb));
        self.with_text(false, |tv, _, r, tops, _, _| {
            let view_h = r.text.bottom - r.text.top;
            // The thumb follows the pointer, held where it was taken (a press off it centres it there first), as
            // the drawing places it: the track less the thumb maps onto the scroll range.
            let (p, start, len, thumb, max, cur) = if horizontal {
                let vw = r.text.right - r.text.left;
                let max_x = (tv.max_w + 40.0 - vw).max(0.0);
                let len = r.htrack.right - r.htrack.left;
                (x, r.htrack.left, len, (len * vw / (vw + max_x).max(1.0)).max(28.0), max_x, tv.scroll_x)
            } else {
                let total_h = tops.last().copied().unwrap_or(0.0) + view_h * 0.5;
                let len = r.track.bottom - r.track.top;
                let max = (total_h - view_h).max(0.0);
                (y, r.track.top, len, (len * view_h / total_h.max(1.0)).max(28.0), max, tv.scroll)
            };
            let room = (len - thumb).max(1.0);
            let grab = *tv.thumb_grab.get_or_insert_with(|| {
                let at = start + room * if max > 0.0 { cur / max } else { 0.0 };
                if p >= at && p <= at + thumb { p - at } else { thumb / 2.0 }
            });
            let v = ((p - grab - start) / room).clamp(0.0, 1.0) * max;
            if horizontal {
                tv.scroll_x = v;
            } else {
                tv.glide = None;
                tv.scroll = v;
            }
        });
        self.invalidate();
    }

    pub(super) fn text_scroll_release(&mut self) {
        if let Some(tv) = self.text.cur_mut() {
            if matches!(tv.drag, Some(Drag::Thumb | Drag::HThumb)) {
                tv.drag = None;
            }
        }
    }

    /// The wheel over the text scrolls it (Shift: sideways); with Ctrl it sizes the text.
    pub(super) fn text_wheel(&mut self, delta: f32, ctrl: bool, shift: bool) {
        let Some(tv) = self.text.cur_mut() else { return };
        if ctrl {
            if tv.size_raw.round() != tv.size {
                tv.size_raw = tv.size; // sized some other way since
            }
            tv.size_raw = (tv.size_raw * 1.1f32.powf(delta / 120.0)).clamp(SIZE_MIN, SIZE_MAX);
            tv.size = tv.size_raw.round();
        } else if shift {
            tv.scroll_x = (tv.scroll_x - delta / 120.0 * tv.metrics.1 * 6.0).max(0.0);
        } else {
            let by = -delta / 120.0 * tv.row_h() * super::explorer::WHEEL_ITEMS;
            crate::motion::glide_by(&mut tv.glide, &mut tv.scroll, by, f32::MAX);
        }
        self.invalidate();
    }

    /// Sideways wheels (WM_MOUSEHWHEEL).
    pub(super) fn text_hwheel(&mut self, delta: f32) {
        if let Some(tv) = self.text.cur_mut() {
            tv.scroll_x = (tv.scroll_x + delta / 120.0 * tv.metrics.1 * 6.0).max(0.0);
            self.invalidate();
        }
    }

    /// A press anywhere else hands the keyboard back.
    pub(super) fn text_blur(&mut self) {
        if let Some(tv) = self.text.cur_mut().filter(|t| t.focus != Focus::None) {
            tv.focus = Focus::None;
            self.set_ime(false);
            self.invalidate();
        }
    }

    /// The zoom keys over a text file size its text (the still under it isn't shown).
    pub(super) fn text_zoom_key(&mut self, k: Chord) -> bool {
        match [Cmd::ZoomIn, Cmd::ZoomOut, Cmd::Fit].into_iter().find(|c| k.is(*c)) {
            Some(c) => self.text_zoom(c),
            None => false,
        }
    }

    fn text_zoom(&mut self, by: Cmd) -> bool {
        let Some(tv) = self.text.cur_mut().filter(|_| self.placeholder.is_none()) else { return false };
        tv.size = match by {
            Cmd::ZoomIn => (tv.size + 2.0).min(SIZE_MAX),
            Cmd::ZoomOut => (tv.size - 2.0).max(SIZE_MIN),
            _ => tv.font.px,
        };
        self.invalidate();
        true
    }

    /// The caret's blink: the view's and its find bar's boxes'.
    pub(super) fn text_blink(&mut self) -> bool {
        if !self.text_focused() {
            return false;
        }
        // The caret fades by the clock (`ui::caret_fx`): the timer only draws the next step.
        self.invalidate();
        true
    }

    // --- Clicks on the bar and the foot -------------------------------------------------------------

    pub(super) fn text_field_press(&mut self, i: u8, x: f32) {
        let r = self.text_rects();
        let Some(tv) = self.text.cur_mut() else { return };
        tv.focus = match i {
            0 => Focus::Find,
            1 => Focus::Replace,
            _ => Focus::GoTo,
        };
        let id = Hit::TextField(i);
        let fr = self.hits.rect_of(id);
        if let (Some(g), Some(fr), Some(bar)) = (self.gfx.as_ref(), fr, tv.bar.as_mut()) {
            let f = match i {
                0 => &mut bar.find,
                1 => &mut bar.replace,
                _ => &mut bar.goto,
            };
            let p = f.position_at(g, fr, false, x);
            f.edit.select(p, p);
            f.caret_on = true;
        }
        let _ = r;
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
    }

    pub(super) fn text_bar_button(&mut self, i: u8) {
        match i {
            0 => self.text_find(false),
            1 => self.text_find(true),
            2 => self.text_close_bar(),
            3 | 4 => {
                if let Some(b) = self.text.cur_mut().and_then(|tv| tv.bar.as_mut()) {
                    if i == 3 {
                        b.case = !b.case;
                    } else {
                        b.wrap_around = !b.wrap_around;
                    }
                }
            }
            5 => self.text_replace_one(),
            6 => self.text_replace_all(),
            7 => {
                let mode = self.text.cur().and_then(|tv| tv.bar.as_ref()).map(|b| b.mode);
                self.text_open_bar(if mode == Some(BarMode::Replace) { BarMode::Find } else { BarMode::Replace });
            }
            8 => self.text_go_to(),
            _ => {}
        }
        self.invalidate();
    }

    pub(super) fn text_foot_click(&mut self, i: u8) {
        let Some(r) = self.hits.rect_of(Hit::TextFoot(i)) else { return };
        match i {
            2 => self.text_action(TextAct::Wrap),
            3 => self.text_next_problem(),
            0 | 1 => {
                let Some(tv) = self.text.cur() else { return };
                let e: Vec<Entry<menus::Action>> = if i == 0 {
                    Encoding::ALL.iter().enumerate().map(|(k, e)| menus::check(menus::Action::Text(TextAct::Encoding(k as u8)), e.label(), *e == tv.encoding)).collect()
                } else {
                    Eol::ALL.iter().enumerate().map(|(k, e)| menus::check(menus::Action::Text(TextAct::Eol(k as u8)), e.label(), *e == tv.eol && tv.mixed.is_none())).collect()
                };
                let Some(g) = self.gfx.as_ref() else { return };
                let mut menu = ui::Menu::below(g, e, r, self.menu_bounds_at(r));
                // Upwards from the button: the foot is at the bottom.
                let mh = menu.height();
                menu.y = (r.top - mh - 4.0).max(4.0);
                self.menu = Some((menus::MenuKind::TextFoot(i), menu));
                self.hide_tooltip();
                self.invalidate();
            }
            _ => {}
        }
    }

    /// The right-click menu: Notepad's, with the find bar's and Word wrap.
    pub(super) fn text_menu(&mut self, x: f32, y: f32) {
        // A right-click off the selection moves the caret there first, as Notepad does.
        let pos = self.with_text(false, |tv, g, r, tops, width, wrap| tv.pos_at(g, tops, x - r.text.left + tv.scroll_x, y - r.text.top + tv.scroll, width, wrap));
        let Some(tv) = self.text.cur_mut() else { return };
        if let Some(p) = pos.map(|s| s.pos) {
            let (a, b) = tv.edit.selection();
            if p < a || p > b || a == b {
                tv.edit.select(p, p);
            }
        }
        tv.focus = Focus::Text;
        let caret = tv.edit.caret();
        let mut e = self.text_suggestions(caret);
        let Some(tv) = self.text.cur_mut() else { return };
        let ro = tv.read_only;
        let sel = tv.edit.has_selection();
        let can_paste = unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(13).is_ok() };
        let item = |a: TextAct, glyph: u16, label: &str, accel: Option<&'static str>, enabled: bool| {
            Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(a), glyph: Some(glyph), label: label.into(), accel, check: None, enabled, current: false })
        };
        let wrap = self.settings.text_wrap;
        e.extend([
            item(TextAct::Undo, 0xE7A7, "Undo", Some("Ctrl+Z"), !ro),
            item(TextAct::Redo, 0xE7A6, "Redo", Some("Ctrl+Y"), !ro),
            Entry::Separator,
            item(TextAct::Cut, 0xE8C6, "Cut", Some("Ctrl+X"), sel && !ro),
            item(TextAct::Copy, 0xE8C8, "Copy", Some("Ctrl+C"), sel),
            item(TextAct::Paste, 0xE77F, "Paste", Some("Ctrl+V"), can_paste && !ro),
            item(TextAct::Delete, 0xE74D, "Delete", Some("Del"), sel && !ro),
            Entry::Separator,
            item(TextAct::SelectAll, 0xE8B3, "Select all", Some("Ctrl+A"), true),
            item(TextAct::TimeDate, 0xEC92, "Time/Date", accel(Cmd::TimeDate), !ro),
            Entry::Separator,
            item(TextAct::Find, 0xE721, "Find", accel(Cmd::Find), true),
            item(TextAct::Replace, 0xF804, "Replace", accel(Cmd::Replace), !ro),
            item(TextAct::GoTo, 0xE8FD, "Go to line", accel(Cmd::GoToLine), true),
            Entry::Separator,
            Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(TextAct::Wrap), glyph: Some(0xE7FD), label: "Word wrap".into(), accel: None, check: Some(wrap), enabled: true, current: false }),
            item(TextAct::SaveAs, 0xE792, "Save as", accel(Cmd::SaveAs), !ro),
        ]);
        self.show_menu(menus::MenuKind::Text, e, x, y);
        self.hide_tooltip();
        self.invalidate();
    }

    /// A menu item picked with Enter: the key's character isn't for the document it brought up.
    fn text_skip_enter(&mut self) {
        let down = unsafe { GetKeyState(VK_RETURN.0 as i32) < 0 };
        if let Some(tv) = self.text.cur_mut().filter(|_| down) {
            tv.swallow_enter = true;
        }
    }

    pub(super) fn text_action(&mut self, a: TextAct) {
        let hwnd = self.hwnd;
        // The commands of the menu bar, which aren't edits of the text.
        match a {
            TextAct::New => {
                self.text_new();
                return self.text_skip_enter();
            }
            TextAct::Back => {
                self.text_back();
                return self.text_skip_enter();
            }
            TextAct::Unsaved(id) => {
                self.text_open_unsaved(id);
                return self.text_skip_enter();
            }
            TextAct::Open => return self.text_open_dialog(),
            TextAct::Save => {
                self.text_save();
                return;
            }
            TextAct::SaveAll => return self.text_save_all(),
            TextAct::PageSetup => return self.text_page_setup(),
            TextAct::Print => return self.text_print(),
            TextAct::Close => return self.text_close(),
            TextAct::FindNext => return self.text_find(true),
            TextAct::FindPrev => return self.text_find(false),
            TextAct::ZoomIn => {
                self.text_zoom(Cmd::ZoomIn);
                return;
            }
            TextAct::ZoomOut => {
                self.text_zoom(Cmd::ZoomOut);
                return;
            }
            TextAct::ZoomReset => {
                self.text_zoom(Cmd::Fit);
                return;
            }
            TextAct::StatusBar | TextAct::LineNumbers | TextAct::Spell | TextAct::Autocorrect | TextAct::Markdown => {
                let s = &mut self.settings;
                let flag = match a {
                    TextAct::StatusBar => &mut s.text_status,
                    TextAct::LineNumbers => &mut s.text_numbers,
                    TextAct::Spell => &mut s.text_spell,
                    TextAct::Autocorrect => &mut s.text_autocorrect,
                    _ => &mut s.text_markdown,
                };
                *flag = !*flag;
                settings::save(&self.settings);
                self.invalidate();
                return;
            }
            TextAct::Font(_) | TextAct::FontStyle(_) | TextAct::FontSize(_) => return self.text_pick_font(a),
            TextAct::Suggest(_) | TextAct::AddWord | TextAct::IgnoreWord => return self.text_suggestion(a),
            _ => {}
        }
        let Some(tv) = self.text.cur_mut() else { return };
        let ro = tv.read_only;
        let mut edited = false;
        match a {
            TextAct::Undo if !ro => edited = tv.edit.undo(),
            TextAct::Redo if !ro => edited = tv.edit.redo(),
            TextAct::Cut if !ro => {
                if let Some(s) = tv.edit.cut() {
                    clipboard::set_text(hwnd, &s.replace('\n', "\r\n"));
                    edited = true;
                }
            }
            TextAct::Copy => {
                if tv.edit.has_selection() {
                    clipboard::set_text(hwnd, &tv.edit.selected().replace('\n', "\r\n"));
                }
            }
            TextAct::Paste if !ro => {
                if let Some(s) = clipboard::get_text(hwnd) {
                    tv.edit.insert_multiline(&s);
                    edited = true;
                }
            }
            TextAct::Delete if !ro => {
                if tv.edit.has_selection() {
                    tv.edit.delete(false);
                    edited = true;
                }
            }
            TextAct::SelectAll => tv.edit.select_all(),
            TextAct::TimeDate if !ro => {
                let s = unsafe {
                    let st = windows::Win32::System::SystemInformation::GetLocalTime();
                    let mut d = [0u16; 64];
                    let mut t = [0u16; 64];
                    let dn = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&st), PCWSTR::null(), Some(&mut d), PCWSTR::null());
                    let tn = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&st), PCWSTR::null(), Some(&mut t));
                    format!("{} {}", String::from_utf16_lossy(&t[..(tn.max(1) - 1) as usize]), String::from_utf16_lossy(&d[..(dn.max(1) - 1) as usize]))
                };
                tv.edit.insert_multiline(&s);
                edited = true;
            }
            TextAct::Find => return self.text_open_bar(BarMode::Find),
            TextAct::Replace if !ro => return self.text_open_bar(BarMode::Replace),
            TextAct::GoTo => return self.text_open_bar(BarMode::GoTo),
            TextAct::Wrap => {
                self.settings.text_wrap = !self.settings.text_wrap;
                settings::save(&self.settings);
                if let Some(tv) = self.text.cur_mut() {
                    tv.reveal = true;
                    tv.scroll_x = 0.0;
                }
                self.invalidate();
                return;
            }
            TextAct::SaveAs => {
                self.text_save_as();
                return;
            }
            TextAct::Encoding(k) if !ro => {
                if let Some(&e) = Encoding::ALL.get(k as usize) {
                    if e != tv.encoding {
                        tv.encoding = e;
                        tv.meta_dirty = true;
                    }
                }
            }
            TextAct::Eol(k) if !ro => {
                if let Some(&e) = Eol::ALL.get(k as usize) {
                    tv.set_eol(e);
                }
            }
            _ => {}
        }
        if edited {
            tv.changed();
        }
        self.invalidate();
    }

    // --- The find bar -------------------------------------------------------------------------------

    fn text_open_bar(&mut self, mode: BarMode) {
        let (last, case, around) = self.text.last_find.clone().unwrap_or((String::new(), false, true));
        let Some(tv) = self.text.cur_mut() else { return };
        // The selection, if it's on one line, is what's looked for.
        let (a, b) = tv.edit.selection();
        let seed = (a < b && b - a < 200 && !tv.edit.units()[a..b].contains(&NL)).then(|| tv.edit.selected());
        let bar = tv.bar.get_or_insert_with(|| Bar {
            mode,
            find: TextField::new(TextEdit::new(&last)),
            replace: TextField::new(TextEdit::new("")),
            goto: TextField::new(TextEdit::new("")),
            case,
            wrap_around: around,
        });
        bar.mode = mode;
        if mode == BarMode::GoTo {
            let line = tv.edit.units()[..tv.edit.caret()].iter().filter(|&&c| c == NL).count() + 1;
            bar.goto.edit = TextEdit::new(&line.to_string());
            bar.goto.edit.select_all();
            tv.focus = Focus::GoTo;
        } else {
            if let Some(s) = seed {
                bar.find.edit = TextEdit::new(&s);
            }
            bar.find.edit.select_all();
            tv.focus = Focus::Find;
        }
        tv.matches_key = None;
        self.set_ime(true);
        self.restart_caret();
        self.invalidate();
    }

    /// What the find bar looks for, kept for F3 with it closed and for the next time it opens.
    fn text_keep_find(&mut self) {
        let kept = self.text.cur().and_then(|tv| tv.bar.as_ref()).map(|b| (b.find.edit.text(), b.case, b.wrap_around)).filter(|k| !k.0.is_empty());
        if kept.is_some() {
            self.text.last_find = kept;
        }
    }

    fn text_close_bar(&mut self) {
        self.text_keep_find();
        if let Some(tv) = self.text.cur_mut() {
            tv.bar = None;
            tv.matches.clear();
            tv.matches_key = None;
            tv.focus = Focus::Text;
            tv.reveal = true;
        }
        self.invalidate();
    }

    /// F3 / Enter in the find box: the next result after the selection (or before it), wrapping if allowed. With the bar
    /// closed, for what was looked for last.
    fn text_find(&mut self, forward: bool) {
        self.text_keep_find();
        let last = self.text.last_find.clone();
        let Some(tv) = self.text.cur_mut() else { return };
        let (q, case, around) = match (&tv.bar, last) {
            (Some(b), _) => {
                let around = b.wrap_around;
                match tv.query() {
                    Some((q, case)) => (q, case, around),
                    None => return,
                }
            }
            (None, Some((q, case, around))) => (q.encode_utf16().map(|u| if case { u } else { fold(u) }).collect(), case, around),
            (None, None) => return self.text_open_bar(BarMode::Find),
        };
        match tv.seek(&q, case, forward, around) {
            Some((x, y)) => {
                tv.edit.select(x, y);
                tv.tail = None;
                tv.reveal = true;
            }
            None => {
                let none = tv.seek(&q, case, forward, true).is_none();
                self.show_toast(if none { "No results" } else if forward { "No more results below" } else { "No more results above" }, true);
            }
        }
        self.invalidate();
    }

    fn text_replace_one(&mut self) {
        let Some(tv) = self.text.cur_mut() else { return };
        if tv.read_only {
            return;
        }
        let sel = tv.edit.selection();
        let with = tv.bar.as_ref().map(|b| b.replace.edit.text()).unwrap_or_default();
        if tv.query().is_some_and(|(q, case)| sel.1 - sel.0 == q.len() && is_at(tv.edit.units(), &q, case, sel.0)) {
            tv.edit.replace_range(sel.0, sel.1, &with);
            let end = tv.edit.selection().1;
            tv.edit.select(end, end);
            tv.changed();
        }
        self.text_find(true);
    }

    fn text_replace_all(&mut self) {
        self.text_keep_find();
        let Some(tv) = self.text.cur_mut() else { return };
        if tv.read_only {
            return;
        }
        let with = tv.bar.as_ref().map(|b| b.replace.edit.text()).unwrap_or_default();
        let n = tv.replace_every(&with);
        self.show_toast(if n == 0 { "No results".into() } else { format!("Replaced {n}") }, true);
    }

    fn text_go_to(&mut self) {
        let Some(tv) = self.text.cur_mut() else { return };
        let Some(n) = tv.bar.as_ref().and_then(|b| b.goto.edit.text().trim().parse::<usize>().ok()) else { return self.show_toast("Type a line number", true) };
        let count = tv.line_count();
        if n == 0 || n > count {
            return self.show_toast(if count == 1 { "This file has 1 line".into() } else { format!("This file has {count} lines") }, true);
        }
        let start = tv.starts[n - 1];
        tv.edit.select(start, start);
        tv.reveal = true;
        self.text_close_bar();
    }

    // --- Save As, and changes on disk ---------------------------------------------------------------

    /// Save As: a file name, an encoding and line endings (the dialog's own drop-downs); the copy saved is the
    /// file Looker shows from then on.
    pub(super) fn text_save_as(&mut self) -> bool {
        let Some(tv) = self.text.cur() else { return false };
        if tv.read_only {
            self.show_toast(tv.read_only_note(), true);
            return false;
        }
        let (enc, eol, mixed) = (tv.encoding, tv.eol, tv.mixed.is_some());
        // An untitled document starts in the viewer's folder, as "Untitled.txt".
        let path = if tv.untitled > 0 {
            self.current_path().and_then(|p| p.parent()).map(|d| d.join(format!("{}.txt", tv.title()))).unwrap_or_else(|| PathBuf::from(format!("{}.txt", tv.title())))
        } else {
            tv.path.clone()
        };
        let picked = unsafe {
            (|| -> Option<(PathBuf, u32, u32)> {
                let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "txt".into());
                // The file's own type first.
                let (own_name, own_spec) = (HSTRING::from(format!("{} files (*.{ext})", ext.to_uppercase())), HSTRING::from(format!("*.{ext}")));
                let mut filters = vec![
                    COMDLG_FILTERSPEC { pszName: w!("Text documents (*.txt)"), pszSpec: w!("*.txt") },
                    COMDLG_FILTERSPEC { pszName: w!("Source materials (*.vmt)"), pszSpec: w!("*.vmt") },
                    COMDLG_FILTERSPEC { pszName: w!("All files (*.*)"), pszSpec: w!("*.*") },
                ];
                match ext.as_str() {
                    "txt" => {}
                    "vmt" => filters.swap(0, 1),
                    _ => filters.insert(0, COMDLG_FILTERSPEC { pszName: PCWSTR(own_name.as_ptr()), pszSpec: PCWSTR(own_spec.as_ptr()) }),
                }
                let _ = dlg.SetFileTypes(&filters);
                let _ = dlg.SetFileTypeIndex(1);
                let _ = dlg.SetDefaultExtension(&HSTRING::from(ext.as_str()));
                if let Some(name) = path.file_name() {
                    let _ = dlg.SetFileName(&HSTRING::from(name));
                }
                if let Some(dir) = path.parent() {
                    if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(dir.as_os_str()), None) {
                        let _ = dlg.SetFolder(&item);
                    }
                }
                let c: IFileDialogCustomize = dlg.cast().ok()?;
                let _ = c.StartVisualGroup(100, w!("Encoding:"));
                let _ = c.AddComboBox(101);
                for (k, e) in Encoding::ALL.iter().enumerate() {
                    let _ = c.AddControlItem(101, k as u32, &HSTRING::from(e.label()));
                }
                let _ = c.SetSelectedControlItem(101, Encoding::ALL.iter().position(|e| *e == enc).unwrap_or(0) as u32);
                let _ = c.EndVisualGroup();
                let _ = c.StartVisualGroup(102, w!("Line endings:"));
                let _ = c.AddComboBox(103);
                for (k, e) in Eol::ALL.iter().enumerate() {
                    let _ = c.AddControlItem(103, k as u32, &HSTRING::from(e.label()));
                }
                if mixed {
                    let _ = c.AddControlItem(103, Eol::ALL.len() as u32, w!("Mixed (as they are)"));
                }
                let _ = c.SetSelectedControlItem(103, if mixed { Eol::ALL.len() } else { Eol::ALL.iter().position(|e| *e == eol).unwrap_or(0) } as u32);
                let _ = c.EndVisualGroup();
                dlg.Show(Some(self.hwnd)).ok()?;
                let item = dlg.GetResult().ok()?;
                let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let out = PathBuf::from(name.to_string().unwrap_or_default());
                CoTaskMemFree(Some(name.0 as _));
                Some((out, c.GetSelectedControlItem(101).unwrap_or(0), c.GetSelectedControlItem(103).unwrap_or(0)))
            })()
        };
        let Some((to, e, l)) = picked else { return false };
        let Some(tv) = self.text.cur_mut() else { return false };
        let (old_enc, old_eol, old_path, old_untitled) = (tv.encoding, tv.eol, tv.path.clone(), tv.untitled);
        tv.encoding = Encoding::ALL.get(e as usize).copied().unwrap_or(old_enc);
        let mut old_mixed = None;
        if let Some(&e) = Eol::ALL.get(l as usize) {
            tv.eol = e;
            old_mixed = tv.mixed.take();
        }
        let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // The document is the copy from now on (the original keeps what it had on disk), as in Notepad.
        tv.path = to.clone();
        tv.untitled = 0;
        match tv.save_to(&to) {
            Ok(utf8) => {
                // Saved over a file that's open too: this is that file's document now.
                let id = tv.id;
                self.text.docs.retain(|d| d.id == id || d.path != to);
                self.text.active = self.text.docs.iter().position(|d| d.id == id).unwrap_or(0);
                self.show_toast(saved_note(&name, utf8), true);
                self.save_session(false);
                if Some(&to) != self.current_path().map(Path::to_path_buf).as_ref() {
                    self.open(to);
                }
                self.invalidate();
                true
            }
            Err(err) => {
                tv.encoding = old_enc;
                tv.eol = old_eol;
                tv.mixed = old_mixed.or(tv.mixed.take());
                tv.path = old_path;
                tv.untitled = old_untitled;
                self.show_toast(format!("Couldn't save {name}: {err}"), false);
                self.invalidate();
                false
            }
        }
    }

    /// Ctrl+S: saved (an untitled document asks where, as Save As). True once it's on disk.
    pub(super) fn text_save(&mut self) -> bool {
        // Nothing edited here: what's on disk is read first if it has changed, not written over.
        if self.text.cur().is_some_and(|tv| !tv.dirty()) {
            self.text_poll();
        }
        let Some(tv) = self.text.cur_mut() else { return false };
        if tv.untitled > 0 {
            return self.text_save_as();
        }
        let name = tv.title();
        if tv.read_only {
            let note = tv.read_only_note();
            self.show_toast(note, true);
            return false;
        }
        // Changed on disk since it was read: the first Ctrl+S warns, the second overwrites.
        if tv.check_overwrite() && !tv.overwrite_armed {
            tv.overwrite_armed = true;
            self.show_toast(format!("{name} changed on disk since it was opened. Save again to overwrite it"), false);
            self.invalidate();
            return false;
        }
        if tv.lossy && !tv.lossy_armed {
            tv.lossy_armed = true;
            self.show_toast(format!("Some characters in {name} couldn't be read and will be replaced. Save again to go ahead"), false);
            return false;
        }
        let path = tv.path.clone();
        let ok = match tv.save_to(&path) {
            Ok(utf8) => {
                self.viewer.forget(&path);
                self.show_toast(saved_note(&name, utf8), true);
                true
            }
            Err(e) => {
                self.show_toast(format!("Couldn't save {name}: {e}"), false);
                false
            }
        };
        self.save_session(false);
        self.invalidate();
        ok
    }

    /// Save all, for the file `i`: saved unless something else has changed it (or saving would lose some of it), which
    /// Ctrl+S on it warns about first.
    pub(super) fn text_save_quietly(&mut self, i: usize) -> Saved {
        let Some(tv) = self.text.docs.get_mut(i) else { return Saved::Left };
        if tv.check_overwrite() {
            return Saved::Left;
        }
        if tv.lossy {
            return Saved::Failed("some of its characters couldn't be read, so saving would replace them".into());
        }
        let path = tv.path.clone();
        match tv.save_to(&path) {
            Ok(_) => {
                self.viewer.forget(&path);
                Saved::Done
            }
            Err(e) => Saved::Failed(e),
        }
    }

    /// Every second while any pane shows a text file, whether or not it has the keys. Once after the last one goes, for
    /// what was typed in its last second.
    pub(super) fn on_text_timer(&mut self) {
        let bands = |a: &App| a.dual.as_ref().is_some_and(|d| d.bands.iter().any(|b| b.preview.text_shown()));
        self.text_poll();
        if bands(self) {
            self.for_bands(|a| a.text_poll());
        }
        if !self.text.shown && !bands(self) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TEXT);
            }
        }
    }

    /// A text file is up: changed on disk by something else? With no edits here it reloads
    /// (the caret and scroll kept as near as they can be); with edits, the foot says so.
    pub(super) fn text_poll(&mut self) {
        // The session too, so unsaved edits survive a crash.
        self.save_session(false);
        if !self.text.shown {
            return;
        }
        let Some(tv) = self.text.cur_mut() else { return };
        match tv.poll() {
            Poll::Same => return,
            Poll::Changed | Poll::Appended | Poll::Opened => {}
            Poll::Reloaded => {
                // A file that changes all the time says so once.
                let again = tv.reloaded_at.replace(Instant::now()).is_some_and(|t| t.elapsed().as_secs() < 10);
                let path = tv.path.clone();
                self.viewer.forget(&path);
                if !again {
                    self.show_toast("Reloaded: the file changed on disk", true);
                }
            }
        }
        self.invalidate();
    }

    // --- The keyboard -------------------------------------------------------------------------------

    /// A character from WM_CHAR while the view (or a box of its find bar) has the keyboard.
    pub(super) fn text_char(&mut self, u: u16) {
        let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) < 0 };
        // Ctrl+I and Ctrl+M arrive as a tab and a line break, and Shift+Tab as a tab.
        if u < 0x20 && ((held(VK_CONTROL) && !held(VK_MENU)) || (u == 0x09 && held(VK_SHIFT))) {
            return;
        }
        let Some(tv) = self.text.cur_mut() else { return };
        tv.caret_on = true;
        if std::mem::take(&mut tv.swallow_enter) && u == 0x0D {
            return;
        }
        match tv.focus {
            Focus::Text => {
                if tv.read_only {
                    return;
                }
                match u {
                    0x0D => tv.edit.insert_multiline("\n"),
                    0x09 => tv.edit.insert_multiline("\t"),
                    u if u >= 0x20 && u != 0x7F => tv.edit.type_unit(u),
                    _ => return,
                }
                tv.changed();
                // The end of a word (a space, punctuation, a line break): autocorrect it.
                let ends_word = matches!(char::from_u32(u as u32), Some(c) if c.is_whitespace() || (c.is_ascii_punctuation() && c != '\'' && c != '-'));
                if ends_word && self.settings.text_spell && self.settings.text_autocorrect {
                    self.text_autocorrect();
                }
            }
            Focus::Find | Focus::Replace | Focus::GoTo => {
                let focus = tv.focus;
                let Some(bar) = tv.bar.as_mut() else { return };
                let f = match focus {
                    Focus::Find => &mut bar.find,
                    Focus::Replace => &mut bar.replace,
                    _ => &mut bar.goto,
                };
                if u >= 0x20 && u != 0x7F {
                    f.edit.type_unit(u);
                    f.caret_on = true;
                }
            }
            Focus::None => return,
        }
        self.restart_caret();
        self.invalidate();
    }

    /// A key while the view (or its find bar) has the keyboard. It keeps them all (a letter's character follows as
    /// WM_CHAR) but the function keys it doesn't use.
    pub(super) fn text_key(&mut self, k: Chord, vk: VIRTUAL_KEY, sys: bool) -> bool {
        // (AltGr is Ctrl+Alt: with it a key types, or does what it does alone.)
        let (shift, ctrl) = (k.shift, k.ctrl && !k.alt);
        let focus = self.text.cur().map_or(Focus::None, |tv| tv.focus);
        // Everywhere in the view.
        match vk {
            // (A key that types a character is the text's, whatever has it elsewhere.)
            _ if k.types() => {}
            _ if k.is(Cmd::TextNew) => return self.with_key(|a| a.text_new()),
            _ if k.is(Cmd::OpenFile) => return self.with_key(|a| a.text_open_dialog()),
            _ if k.is(Cmd::CloseTab) => return self.with_key(|a| a.text_close()),
            _ if k.is(Cmd::Print) => return self.with_key(|a| a.text_print()),
            _ if k.is(Cmd::SaveAll) => return self.with_key(|a| a.text_save_all()),
            // The explorer's tabs, when it shows.
            _ if k.is(Cmd::NewTab) || k.is(Cmd::NextTab) || k.is(Cmd::PrevTab) => return !self.explorer_shown(),
            _ if k.is(Cmd::Find) => return self.with_key(|a| a.text_open_bar(BarMode::Find)),
            _ if k.is(Cmd::Replace) => return self.with_key(|a| a.text_action(TextAct::Replace)),
            _ if k.is(Cmd::GoToLine) => return self.with_key(|a| a.text_open_bar(BarMode::GoTo)),
            _ if k.is(Cmd::FindNext) => return self.with_key(|a| a.text_find(true)),
            _ if k.is(Cmd::FindPrev) => return self.with_key(|a| a.text_find(false)),
            _ if k.is(Cmd::SaveAs) => return self.with_key(|a| {
                a.text_save_as();
            }),
            _ if k.is(Cmd::Save) => return self.with_key(|a| {
                a.text_save();
            }),
            _ if k.is(Cmd::ZoomIn) || k.is(Cmd::ZoomOut) || k.is(Cmd::Fit) => return self.text_zoom_key(k),
            _ if k.is(Cmd::TimeDate) && !matches!(focus, Focus::Find | Focus::Replace | Focus::GoTo) => return self.with_key(|a| a.text_action(TextAct::TimeDate)),
            // The rest are the text's own: none with Alt.
            _ if sys => return false,
            VK_ESCAPE => {
                if self.text.cur().is_some_and(|tv| tv.bar.is_some()) {
                    self.text_close_bar();
                } else {
                    self.text_blur();
                }
                return true;
            }
            _ => {}
        }
        if matches!(focus, Focus::Find | Focus::Replace | Focus::GoTo) {
            return self.text_bar_key(vk, shift, ctrl, focus);
        }
        if (VK_F1.0..=VK_F24.0).contains(&vk.0) {
            return false;
        }
        let hwnd = self.hwnd;
        let page = self.text_rects().map_or(400.0, |r| r.text.bottom - r.text.top);
        let Some(tv) = self.text.cur_mut() else { return false };
        let ro = tv.read_only;
        tv.caret_on = true;
        let mut edited = false;
        let mut moved = true;
        let mut vertical: Option<(f32, bool)> = None;
        let mut row_end: Option<bool> = None;
        let mut tail = None;
        match vk {
            VK_LEFT => tv.edit.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            VK_RIGHT => tv.edit.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            VK_UP if !ctrl => vertical = Some((-1.0, false)),
            VK_DOWN if !ctrl => vertical = Some((1.0, false)),
            VK_UP | VK_DOWN => {
                tv.glide = None;
                tv.scroll += if vk == VK_UP { -tv.row_h() } else { tv.row_h() };
                moved = false;
            }
            VK_PRIOR => vertical = Some((-1.0, true)),
            VK_NEXT => vertical = Some((1.0, true)),
            VK_HOME | VK_END if ctrl => tv.edit.move_caret(if vk == VK_HOME { Move::Home } else { Move::End }, shift),
            VK_HOME => row_end = Some(false),
            VK_END => row_end = Some(true),
            VK_BACK if !ro => {
                tv.edit.backspace(ctrl);
                edited = true;
            }
            // Shift+Delete cuts, as in every Windows edit box.
            VK_DELETE if shift && !ctrl && !ro => {
                if let Some(s) = tv.edit.cut() {
                    clipboard::set_text(hwnd, &s.replace('\n', "\r\n"));
                    edited = true;
                }
            }
            VK_DELETE if !ro => {
                tv.edit.delete(ctrl);
                edited = true;
            }
            VK_A if ctrl => tv.edit.select_all(),
            VK_C if ctrl => {
                if tv.edit.has_selection() {
                    clipboard::set_text(hwnd, &tv.edit.selected().replace('\n', "\r\n"));
                }
                moved = false;
            }
            VK_INSERT if ctrl && !shift => {
                if tv.edit.has_selection() {
                    clipboard::set_text(hwnd, &tv.edit.selected().replace('\n', "\r\n"));
                }
                moved = false;
            }
            VK_X if ctrl && !ro => {
                if let Some(s) = tv.edit.cut() {
                    clipboard::set_text(hwnd, &s.replace('\n', "\r\n"));
                    edited = true;
                }
            }
            VK_V if ctrl && !ro => {
                if let Some(s) = clipboard::get_text(hwnd) {
                    tv.edit.insert_multiline(&s);
                    edited = true;
                }
            }
            VK_INSERT if shift && !ro => {
                if let Some(s) = clipboard::get_text(hwnd) {
                    tv.edit.insert_multiline(&s);
                    edited = true;
                }
            }
            VK_Z if ctrl && shift && !ro => edited = tv.edit.redo(),
            VK_Z if ctrl && !ro => edited = tv.edit.undo(),
            VK_Y if ctrl && !ro => edited = tv.edit.redo(),
            _ => moved = false,
        }
        if let Some((dir, by_page)) = vertical {
            let goal = tv.goal_x;
            let r = self.with_text(false, |tv, g, _, tops, width, wrap| {
                let (x, top, h) = tv.caret_xy(g, tops, tv.edit.caret(), width, wrap);
                let gx = goal.unwrap_or(x);
                let y = if by_page { top + h / 2.0 + dir * page } else { top + h / 2.0 + dir * h };
                let total = tops.last().copied().unwrap_or(0.0);
                let end = |pos: usize| Spot { pos, tail: false, on: pos };
                let to = if y < 0.0 { end(0) } else if y >= total { end(tv.edit.units().len()) } else { tv.pos_at(g, tops, gx, y, width, wrap) };
                (gx, to)
            });
            if let (Some((gx, to)), Some(tv)) = (r, self.text.cur_mut()) {
                let anchor = if shift { tv.edit.anchor() } else { to.pos };
                tv.edit.select(anchor, to.pos);
                tail = to.tail.then_some(to.pos);
                tv.goal_x = Some(gx);
                if by_page {
                    tv.glide = None;
                    tv.scroll += dir * page;
                }
            }
        }
        if let Some(end) = row_end {
            let r = self.with_text(false, |tv, g, _, _, width, wrap| tv.row_range(g, tv.edit.caret(), width, wrap));
            if let (Some((a, b)), Some(tv)) = (r, self.text.cur_mut()) {
                let to = if end {
                    b
                } else {
                    // Home goes to the first non-blank first, then to the row's start, as editors do.
                    let first = a + tv.edit.units()[a..b].iter().take_while(|&&u| u == b' ' as u16 || u == b'\t' as u16).count();
                    if tv.edit.caret() == first { a } else { first }
                };
                let anchor = if shift { tv.edit.anchor() } else { to };
                tv.edit.select(anchor, to);
                // (Before a line break the caret has one place anyway.)
                tail = end.then_some(to).filter(|&p| tv.edit.units().get(p).is_some_and(|&c| c != NL));
            }
        }
        let Some(tv) = self.text.cur_mut() else { return true };
        if edited {
            tv.changed();
        } else if moved || vertical.is_some() || row_end.is_some() {
            tv.tail = tail;
            tv.typed = None;
            if vertical.is_none() {
                tv.goal_x = None;
            }
            tv.reveal = true;
        }
        self.restart_caret();
        self.invalidate();
        true
    }

    fn with_key(&mut self, f: impl FnOnce(&mut App)) -> bool {
        f(self);
        true
    }

    /// Keys in a box of the find bar: Enter finds (Shift+Enter backwards), replaces, or goes; Tab moves between
    /// Find and Replace; the usual editing keys edit the box.
    fn text_bar_key(&mut self, vk: VIRTUAL_KEY, shift: bool, ctrl: bool, focus: Focus) -> bool {
        match vk {
            VK_RETURN => {
                if let Some(tv) = self.text.cur_mut() {
                    tv.swallow_enter = true;
                }
                match focus {
                    Focus::Find => self.text_find(!shift),
                    Focus::Replace => self.text_replace_one(),
                    _ => self.text_go_to(),
                }
                return true;
            }
            VK_TAB => {
                if let Some(tv) = self.text.cur_mut() {
                    if tv.bar.as_ref().is_some_and(|b| b.mode == BarMode::Replace) {
                        tv.focus = if focus == Focus::Find { Focus::Replace } else { Focus::Find };
                    }
                }
                self.invalidate();
                return true;
            }
            _ => {}
        }
        let hwnd = self.hwnd;
        let Some(f) = self.text.cur_mut().and_then(|tv| tv.bar.as_mut()).map(|b| match focus {
            Focus::Find => &mut b.find,
            Focus::Replace => &mut b.replace,
            _ => &mut b.goto,
        }) else {
            return true;
        };
        let e = &mut f.edit;
        match vk {
            VK_LEFT => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            VK_RIGHT => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            VK_HOME | VK_UP => e.move_caret(Move::Home, shift),
            VK_END | VK_DOWN => e.move_caret(Move::End, shift),
            VK_BACK => e.backspace(ctrl),
            VK_DELETE if shift && !ctrl => {
                if let Some(s) = e.cut() {
                    clipboard::set_text(hwnd, &s);
                }
            }
            VK_DELETE => e.delete(ctrl),
            VK_A if ctrl => e.select_all(),
            VK_C | VK_INSERT if ctrl => {
                if e.has_selection() {
                    clipboard::set_text(hwnd, &e.selected());
                }
            }
            VK_X if ctrl => {
                if let Some(s) = e.cut() {
                    clipboard::set_text(hwnd, &s);
                }
            }
            VK_V | VK_INSERT if ctrl || (shift && vk == VK_INSERT) => {
                if let Some(s) = clipboard::get_text(hwnd) {
                    e.insert(&s);
                }
            }
            VK_Z if ctrl => {
                e.undo();
            }
            VK_Y if ctrl => {
                e.redo();
            }
            _ => {}
        }
        f.caret_on = true;
        self.restart_caret();
        self.invalidate();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_round_trip() {
        for (bytes, e) in [
            (b"caf\xC3\xA9".to_vec(), Encoding::Utf8),
            (b"\xEF\xBB\xBFcaf\xC3\xA9".to_vec(), Encoding::Utf8Bom),
            (vec![0xFF, 0xFE, b'h', 0, 0xE9, 0], Encoding::Utf16Le),
            (vec![0xFE, 0xFF, 0, b'h', 0, 0xE9], Encoding::Utf16Be),
            (b"caf\xE9 \x93q\x94".to_vec(), Encoding::Ansi),
        ] {
            let d = decode_text(&bytes, false);
            assert!(d.encoding == e && !d.no_bom && !d.lossy, "{d:?}");
            assert_eq!(encode_text(&d.text, e, false), (bytes, e), "{}", e.label());
        }
    }

    /// Edits followed in the line index and counts (`follow`) match the text read again.
    #[test]
    fn followed_edits_match_a_fresh_read() {
        let path = std::env::temp_dir().join(format!("looker-follow-{}.txt", std::process::id()));
        std::fs::write(&path, "one\ntwo 😀\nthree\n\nfive").unwrap();
        let font = super::super::texttabs::FontSpec { family: "Consolas".into(), weight: 400, italic: false, px: 14.0 };
        let mut tv = TextView::open(path.clone(), 1, &font);
        let _ = std::fs::remove_file(&path);
        let fresh = |tv: &mut TextView| {
            let u = tv.edit.units().to_vec();
            let mut s = vec![0];
            s.extend(u.iter().enumerate().filter(|(_, c)| **c == NL).map(|(i, _)| i + 1));
            (s, String::from_utf16_lossy(&u).chars().count())
        };
        let check = |tv: &mut TextView, what: &str| {
            let (starts, chars) = fresh(tv);
            assert_eq!(tv.lines_version, tv.version, "{what}: not followed");
            assert_eq!(tv.starts, starts, "{what}");
            let f = tv.facts.get().expect("facts kept");
            assert_eq!((f.0, f.1, f.2), (tv.version, starts.len(), chars), "{what}");
        };
        tv.lines();
        let (s, c) = fresh(&mut tv);
        tv.facts.set(Some((tv.version, s.len(), c)));
        tv.edit.select(2, 2);
        tv.edit.insert_multiline("a\nb\n");
        tv.changed();
        check(&mut tv, "insert lines");
        tv.edit.backspace(false);
        tv.edit.backspace(false);
        tv.changed();
        check(&mut tv, "backspace over a line break");
        tv.edit.select(5, 14);
        tv.edit.insert_multiline("🎉");
        tv.changed();
        check(&mut tv, "replace across lines with a pair");
        tv.edit.undo();
        tv.changed();
        check(&mut tv, "undo");
        tv.edit.redo();
        tv.changed();
        check(&mut tv, "redo");
        tv.edit.replace_all(&[(0, 1), (3, 4)], "X\nY");
        tv.changed();
        check(&mut tv, "replace all");
    }

    #[test]
    fn folding_ignores_case() {
        let a: Vec<u16> = "Café ÉTÉ".encode_utf16().map(fold).collect();
        let b: Vec<u16> = "café été".encode_utf16().collect();
        assert_eq!(a, b);
    }

    /// An ANSI file whose last byte is its only accent isn't UTF-8 cut short.
    #[test]
    fn a_last_accent_is_read_as_ansi() {
        let d = decode_text(b"Meet at the caf\xE9", false);
        assert_eq!((d.text.as_str(), d.encoding), ("Meet at the caf\u{E9}", Encoding::Ansi));
        // A long UTF-8 file's start, ending inside a character.
        assert!(decode_text(b"Meet at the caf\xC3", true).encoding == Encoding::Utf8);
    }

    fn scratch_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("looker-{name}-{}.txt", std::process::id()))
    }

    fn font() -> super::super::texttabs::FontSpec {
        super::super::texttabs::FontSpec { family: "Consolas".into(), weight: 400, italic: false, px: 14.0 }
    }

    /// A file too large to edit is only read in part: it's never written from that part.
    #[test]
    fn a_part_read_file_is_never_written() {
        let path = scratch_file("big");
        let line = [b'x'; 1024];
        let bytes: Vec<u8> = line.iter().copied().cycle().take(EDIT_MAX_BYTES + 4096).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut tv = TextView::open(path.clone(), 1, &font());
        assert!(tv.read_only);
        let r = tv.save_to(&path);
        let len = std::fs::metadata(&path).unwrap().len();
        let _ = std::fs::remove_file(&path);
        assert_eq!(len, bytes.len() as u64);
        assert!(r.is_err());
    }

    /// A save that fails part way (here: the file's first bytes are locked) leaves the old contents.
    #[test]
    fn a_failed_save_keeps_the_old_text() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
        let path = scratch_file("locked");
        std::fs::write(&path, "the old text").unwrap();
        let mut tv = TextView::open(path.clone(), 1, &font());
        tv.set_text("the new text");
        let hold = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let mut ov = windows::Win32::System::IO::OVERLAPPED::default();
        unsafe { LockFileEx(windows::Win32::Foundation::HANDLE(hold.as_raw_handle()), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, None, 64, 0, &mut ov) }.unwrap();
        let r = tv.save_to(&path);
        drop(hold);
        let now = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(now, if r.is_ok() { "the new text" } else { "the old text" });
    }

    fn opened(name: &str, bytes: &[u8]) -> (PathBuf, TextView) {
        let path = scratch_file(name);
        std::fs::write(&path, bytes).unwrap();
        let mut tv = TextView::open(path.clone(), 1, &font());
        tv.lines();
        (path, tv)
    }

    /// The bytes on disk after saving, the file gone.
    fn saved(path: &Path, tv: &mut TextView) -> Vec<u8> {
        tv.save_to(path).unwrap();
        let b = std::fs::read(path).unwrap();
        let _ = std::fs::remove_file(path);
        b
    }

    /// Only the lines edited change in a file of mixed line endings.
    #[test]
    fn mixed_line_endings_are_kept() {
        let text = b"one\r\ntwo\nthree\r\n\r\nfour\rfive\n\r\nsix";
        let (path, mut tv) = opened("mixed", text);
        assert!(tv.mixed.is_some() && tv.eol == Eol::CrLf);
        tv.edit.select(4, 7);
        tv.edit.insert_multiline("TWO");
        tv.changed();
        assert_eq!(saved(&path, &mut tv), b"one\r\nTWO\nthree\r\n\r\nfour\rfive\n\r\nsix");
        // Lines added get the usual ending, and taking some out leaves the rest theirs; more edits after a save too.
        let end = tv.edit.units().len();
        tv.edit.select(end, end);
        tv.edit.insert_multiline("\nseven");
        tv.edit.select(4, 4);
        tv.edit.insert_multiline("new\nlines\n");
        tv.changed();
        assert_eq!(saved(&path, &mut tv), b"one\r\nnew\r\nlines\r\nTWO\nthree\r\n\r\nfour\rfive\n\r\nsix\r\nseven");
        tv.edit.select(0, 18);
        tv.edit.delete(false);
        tv.changed();
        assert_eq!(saved(&path, &mut tv), b"three\r\n\r\nfour\rfive\n\r\nsix\r\nseven");
        // One picked: all of them.
        tv.set_eol(Eol::Lf);
        assert!(tv.dirty());
        assert_eq!(saved(&path, &mut tv), b"three\n\nfour\nfive\n\nsix\nseven");
    }

    #[test]
    fn mixed_line_endings_random_edits() {
        let mut seed = 77u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..300 {
            // Every line different, so the right answer is known: each line there before keeps its ending.
            let n = 30 + rnd(60);
            let mut old: Vec<(String, Eol)> = (0..n).map(|k| (format!("line {k}"), Eol::ALL[rnd(3)])).collect();
            let raw: String = old.iter().map(|(l, e)| format!("{l}{}", e.text())).collect();
            let eols = list_eols(&raw);
            assert_eq!(eols, old.iter().map(|o| o.1).collect::<Vec<_>>());
            let u: Vec<u16> = raw.replace("\r\n", "\n").replace('\r', "\n").encode_utf16().collect();
            let Some(mixed) = mixed_eols(&u, &eols) else { continue };
            let at = 5 + rnd(n - 15);
            match rnd(3) {
                0 => {
                    let k = rnd(5);
                    old.drain(at..at + k);
                }
                1 => (0..rnd(6)).for_each(|k| old.insert(at, (format!("new {k}"), Eol::Lf))),
                _ => (0..rnd(6)).for_each(|k| old[at + k].0.push('!')),
            }
            let now: Vec<u16> = old.iter().flat_map(|(l, _)| format!("{l}\n").encode_utf16().collect::<Vec<_>>()).collect();
            assert_eq!(match_eols(&now, &mixed, Eol::Lf), old.iter().map(|o| o.1).collect::<Vec<_>>());
        }
    }

    /// Two lines swapped to every ending: a file saved without edits is the same bytes.
    #[test]
    fn saving_unedited_changes_nothing() {
        for (k, b) in [
            &b"a\r\nb\nc\rd"[..],
            b"a\n\n\r\n\n\r\r\n",
            b"\r\n\n",
            b"plain",
            b"",
            b"\xEF\xBB\xBFa\nb",
            b"\xFF\xFEh\0i\0\n\0",
            b"h\0i\0\r\0\n\0t\0h\0e\0r\0e\0",
            b"\0h\0i\0\n\0t\0h\0e\0r\0e",
            b"caf\xE9\r\n\x81\x8D",
        ]
        .into_iter()
        .enumerate()
        {
            let (path, mut tv) = opened(&format!("same{k}"), b);
            assert!(!tv.lossy, "{k}");
            assert_eq!(saved(&path, &mut tv), b, "{k}");
        }
    }

    /// Bytes that are no character would be lost by saving: that's known, to warn about first.
    #[test]
    fn unreadable_characters_are_noticed() {
        for (b, lossy) in [
            (&b"\xEF\xBB\xBFok \xFF\xFE."[..], true),
            (b"\xFF\xFEh\0i\0x", true),
            (b"\xFF\xFE\x00\xD8h\0", true),
            (b"\xEF\xBB\xBFok", false),
            (b"ok \xFF\xFE.", false),
        ] {
            assert_eq!(decode_text(b, false).lossy, lossy, "{b:?}");
        }
        // Text with a stray zero byte isn't UTF-16.
        assert_eq!(decode_text(b"some text with one \0 in it", false).encoding, Encoding::Utf8);
    }

    /// ANSI has no place for some characters: the file is UTF-8 from then on, and says so.
    #[test]
    fn ansi_that_cant_hold_the_text_becomes_utf8() {
        let (path, mut tv) = opened("ansi", b"caf\xE9");
        assert_eq!(tv.encoding, Encoding::Ansi);
        tv.edit.insert_multiline("\u{4E2D}");
        tv.changed();
        assert_eq!(tv.save_to(&path), Ok(true));
        assert_eq!((tv.encoding, tv.dirty()), (Encoding::Utf8, false));
        assert_eq!(saved(&path, &mut tv), "\u{4E2D}caf\u{E9}".as_bytes());
    }

    /// Changed a moment before saving, when the check every second hasn't seen it yet.
    #[test]
    fn a_change_just_before_saving_is_seen() {
        let (path, mut tv) = opened("race", b"old");
        tv.set_text("mine");
        assert!(!tv.check_overwrite());
        std::fs::write(&path, "theirs, longer").unwrap();
        assert!(tv.check_overwrite());
        // Undone here instead: what's on disk is read.
        assert_eq!(tv.poll(), Poll::Same);
        tv.edit = TextEdit::new("old");
        tv.changed();
        assert_eq!(tv.poll(), Poll::Reloaded);
        let _ = std::fs::remove_file(&path);
        assert_eq!((tv.edit.text().as_str(), tv.disk_changed), ("theirs, longer", false));
    }

    /// The same contents written again aren't a change.
    #[test]
    fn a_touched_file_isnt_changed() {
        let (path, mut tv) = opened("touched", b"same");
        tv.set_text("mine");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "same").unwrap();
        assert_ne!(disk_stamp(&path), tv.disk);
        assert_eq!(tv.poll(), Poll::Same);
        assert!(!tv.disk_changed && !tv.check_overwrite());
        let _ = std::fs::remove_file(&path);
    }

    /// A log being written: what's new goes at the end, everything else stays as it was.
    #[test]
    fn a_growing_file_is_added_to() {
        use std::io::Write;
        let (path, mut tv) = opened("log", b"one\r\ntwo\r\n");
        let mut out = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        tv.edit.select(1, 5);
        (tv.scroll, tv.reveal) = (12.0, false);
        let mut add = |tv: &mut TextView, b: &[u8]| {
            out.write_all(b).unwrap();
            tv.poll()
        };
        assert_eq!(add(&mut tv, b"three\r\n"), Poll::Appended);
        assert_eq!((tv.edit.text().as_str(), tv.edit.selection(), tv.scroll, tv.dirty(), tv.reveal), ("one\ntwo\nthree\n", (1, 5), 12.0, false, false));
        assert_eq!(tv.starts, vec![0, 4, 8, 14]);
        // Written in the middle of a character: the rest comes with the next.
        assert_eq!(add(&mut tv, b"caf\xC3"), Poll::Appended);
        assert_eq!(add(&mut tv, b"\xA9\r\n"), Poll::Appended);
        assert!(tv.edit.text().ends_with("three\ncaf\u{E9}\n"));
        // Another line ending: read again as a whole, the selection kept.
        assert_eq!(add(&mut tv, b"four\n"), Poll::Reloaded);
        assert!(tv.mixed.is_some() && tv.edit.selection() == (1, 5));
        // Edits here, then more there.
        tv.edit.insert_multiline("x");
        tv.changed();
        assert_eq!(add(&mut tv, b"five\r\n"), Poll::Changed);
        assert!(tv.disk_changed && tv.edit.text().starts_with("ox"));
        drop(out);
        let _ = std::fs::remove_file(&path);
    }

    /// A file another program has locked is tried again, and one that can't be read later keeps what's shown.
    #[test]
    fn a_locked_file_is_read_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = scratch_file("held");
        std::fs::write(&path, "the text").unwrap();
        let lock = || std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path).unwrap();
        let hold = lock();
        let mut tv = TextView::open(path.clone(), 1, &font());
        assert!(tv.error.is_some() && tv.read_only && tv.poll() == Poll::Same);
        // Edits kept from before come back over it, and stay.
        let mut kept = TextView::open(path.clone(), 2, &font());
        kept.set_text("my edits");
        drop(hold);
        assert_eq!(tv.poll(), Poll::Opened);
        assert_eq!((tv.edit.text().as_str(), tv.read_only), ("the text", false));
        assert_eq!(kept.poll(), Poll::Opened);
        assert_eq!((kept.edit.text().as_str(), kept.read_only, kept.dirty(), kept.disk_changed), ("my edits", false, true, false));
        std::fs::write(&path, "changed since").unwrap();
        let hold = lock();
        assert_eq!(tv.poll(), Poll::Same);
        assert!(tv.edit.text() == "the text" && tv.error.is_none());
        drop(hold);
        assert_eq!(tv.poll(), Poll::Reloaded);
        assert_eq!(tv.edit.text(), "changed since");
        let _ = std::fs::remove_file(&path);
    }

    /// Very long lines are laid out in pieces, and edits keep them where a fresh cut has them.
    #[test]
    fn long_lines_are_cut_into_pieces() {
        let long = "word \u{1F600}, ".repeat(6_000);
        let text = format!("short\n{long}\nafter\n\n{}", "x".repeat(30_000));
        let (path, mut tv) = opened("pieces", text.as_bytes());
        let _ = std::fs::remove_file(&path);
        let check = |tv: &mut TextView| {
            let u = tv.edit.units().to_vec();
            assert_eq!(tv.lines_version, tv.version);
            assert_eq!(tv.segs, cut_pieces(&u, &tv.starts));
            let mut all = Vec::new();
            for i in 0..tv.pieces().len() {
                let (a, b) = tv.piece_range(i);
                assert!(b - a <= LONG_LINE);
                assert!(!u[a..b].contains(&NL) && (a == b || !(0xDC00..0xE000).contains(&u[a])));
                assert_eq!((tv.piece_of(a), tv.piece_of(b)), (i, if b < u.len() && u[b] != NL { i + 1 } else { i }));
                all.extend_from_slice(&u[a..b]);
            }
            assert_eq!(all, u.iter().copied().filter(|&c| c != NL).collect::<Vec<_>>());
        };
        check(&mut tv);
        assert!(tv.pieces().len() > 15);
        for at in [3, 8_000, 40_000, 60_000] {
            tv.edit.select(at, at);
            tv.edit.insert_multiline("some more, ");
            tv.changed();
            check(&mut tv);
            tv.edit.insert_multiline("\n");
            tv.changed();
            check(&mut tv);
        }
        // Every long line gone: the lines are the pieces again.
        tv.edit.select(3, tv.edit.units().len());
        tv.edit.delete(false);
        tv.changed();
        assert!(tv.segs.is_empty() && tv.pieces() == [0]);
    }

    /// A long line's pieces have the colours the whole line has.
    #[test]
    fn long_lines_are_coloured_once() {
        let path = scratch_file("colour").with_extension("json");
        std::fs::write(&path, format!("[{}1]", "{\"key\": \"value\", \"n\": 12},".repeat(3_000))).unwrap();
        let mut tv = TextView::open(path.clone(), 1, &font());
        let _ = std::fs::remove_file(&path);
        let all = tv.syn_spans(0, Lang::Json);
        assert!(all.len() > 30_000 && std::rc::Rc::ptr_eq(&all, &tv.syn_spans(0, Lang::Json)));
        tv.edit.insert_multiline(" ");
        tv.changed();
        assert_eq!(tv.syn_spans(0, Lang::Json)[0].a, all[0].a + 1);
    }

    fn with_bar(text: &str, find: &str) -> TextView {
        let mut tv = TextView::untitled(1, 1, &font());
        tv.set_text(text);
        let field = |s: &str| TextField::new(TextEdit::new(s));
        tv.bar = Some(Bar { mode: BarMode::Replace, find: field(find), replace: field(""), goto: field(""), case: false, wrap_around: true });
        tv.update_matches();
        tv
    }

    /// Past the results counted, everything is still found, shown and replaced.
    #[test]
    fn find_goes_past_the_count() {
        let mut tv = with_bar(&"Ab-".repeat(MATCH_MAX + 10), "aB");
        assert!(tv.more_matches && tv.matches.len() == MATCH_MAX);
        let last = (MATCH_MAX + 9) * 3;
        let q: Vec<u16> = "ab".encode_utf16().collect();
        tv.edit.select(MATCH_MAX * 3, MATCH_MAX * 3);
        assert_eq!(tv.seek(&q, false, true, true), Some((MATCH_MAX * 3, MATCH_MAX * 3 + 2)));
        assert_eq!(tv.seek(&q, false, false, true), Some((MATCH_MAX * 3 - 3, MATCH_MAX * 3 - 1)));
        tv.edit.select(0, 2);
        assert_eq!(tv.seek(&q, false, false, true), Some((last, last + 2)));
        assert_eq!(tv.seek(&q, false, false, false), None);
        assert_eq!(tv.matches_in(last - 4, last + 3), vec![(last - 3, last - 1), (last, last + 2)]);
        assert_eq!(tv.matches_in(MATCH_MAX * 3 - 3, MATCH_MAX * 3 + 1).len(), 2);
        assert_eq!(tv.replace_every("xyz"), MATCH_MAX + 10);
        assert_eq!(tv.edit.text(), "xyz-".repeat(MATCH_MAX + 10));
        assert!(tv.edit.undo() && tv.edit.text() == "Ab-".repeat(MATCH_MAX + 10));
        let mut tv = with_bar("a cat, a cat", "cat");
        assert_eq!((tv.more_matches, tv.replace_every("dog"), tv.edit.text().as_str()), (false, 2, "a dog, a dog"));
    }

    #[test]
    fn code_in_markdown_isnt_corrected() {
        let path = scratch_file("code").with_extension("md");
        std::fs::write(&path, "teh `teh` x `teh\n```\nteh\n```\nteh").unwrap();
        let mut tv = TextView::open(path.clone(), 1, &font());
        let _ = std::fs::remove_file(&path);
        assert_eq!([0, 5, 10, 13, 21, 29].map(|p| tv.in_code(p)), [false, true, false, true, true, false]);
    }

    #[test]
    fn selected_characters_are_counted() {
        let mut tv = with_bar("a\u{1F600}b\nc", "");
        tv.edit.select_all();
        assert_eq!(tv.selected_chars(), 5);
        tv.edit.select(3, 4);
        assert_eq!(tv.selected_chars(), 1);
    }
}

// --- Spelling, and printing -------------------------------------------------------------------------

impl App {
    /// Windows' spell checker, made the first time it's wanted.
    fn spell_checker(&mut self) -> Option<&crate::spell::Spell> {
        if self.text.spell.is_none() {
            self.text.spell = Some(crate::spell::Spell::new());
        }
        self.text.spell.as_ref().and_then(|s| s.as_ref())
    }

    /// The lines (pieces) `first..last` of the document (those on screen) spell-checked: results the worker has come back
    /// with are filed, and the lines not checked since the text last changed are handed to it, on its own thread.
    fn text_spell_lines(&mut self, first: usize, last: usize) {
        if !self.settings.text_spell || !self.text.cur().is_some_and(|d| d.is_prose()) {
            return;
        }
        let hwnd = self.hwnd;
        let super::texttabs::TextDocs { docs, active, spell_worker, .. } = &mut self.text;
        let worker = spell_worker.get_or_insert_with(|| crate::spell::Worker::start(hwnd));
        for d in worker.take() {
            let Some(tv) = docs.iter_mut().find(|t| t.id == d.doc) else { continue };
            if tv.spell_version != tv.version {
                tv.spell.clear();
                tv.spell_version = tv.version;
            }
            if d.version != tv.version || d.line >= tv.pieces().len() {
                continue;
            }
            let mut misses = d.misses;
            let (a, b) = tv.piece_range(d.line);
            if tv.is_markdown() {
                // Markdown's code in backticks isn't prose.
                let u = &tv.edit.units()[a..b];
                let ticks: Vec<usize> = u.iter().enumerate().filter(|(_, c)| **c == b'`' as u16).map(|(k, _)| k).collect();
                let spans: Vec<(usize, usize)> = ticks.chunks_exact(2).map(|p| (p[0], p[1])).collect();
                misses.retain(|m| !spans.iter().any(|&(s, e)| m.start >= s && m.end <= e + 1));
            }
            tv.spell.insert(d.line, misses);
        }
        let Some(tv) = docs.get_mut(*active) else { return };
        if tv.spell_version != tv.version {
            tv.spell.clear();
            tv.spell_version = tv.version;
        }
        let md = tv.is_markdown();
        let mut jobs = Vec::new();
        for i in first..last {
            if tv.spell.contains_key(&i) {
                continue;
            }
            let (a, b) = tv.piece_range(i);
            // Markdown's fenced code isn't prose.
            let line = tv.line_of(a);
            if md && tv.fences().get(line).copied().unwrap_or(false) {
                tv.spell.insert(i, Vec::new());
                continue;
            }
            if a == b {
                tv.spell.insert(i, Vec::new());
                continue;
            }
            jobs.push(crate::spell::Job { doc: tv.id, version: tv.version, line: i, text: tv.edit.units()[a..b].to_vec() });
        }
        worker.want(jobs);
    }

    /// The misspelling at `pos`, its range in the text and the word.
    fn text_miss_at(&mut self, pos: usize) -> Option<((usize, usize), String)> {
        if !self.settings.text_spell || !self.text.cur().is_some_and(|d| d.is_prose()) {
            return None;
        }
        self.spell_checker()?;
        let super::texttabs::TextDocs { docs, active, spell, .. } = &mut self.text;
        let (Some(tv), Some(Some(sp))) = (docs.get_mut(*active), spell.as_ref()) else { return None };
        let i = tv.piece_of(pos);
        let (a, b) = tv.piece_range(i);
        let m = sp.check(&tv.edit.units()[a..b]).into_iter().find(|m| pos >= a + m.start && pos <= a + m.end)?;
        let range = (a + m.start, a + m.end);
        Some((range, String::from_utf16_lossy(&tv.edit.units()[range.0..range.1])))
    }

    /// The right-click menu's first rows over a misspelt word: suggestions, Add to dictionary, Ignore.
    fn text_suggestions(&mut self, pos: usize) -> Vec<Entry<menus::Action>> {
        let Some((range, word)) = self.text_miss_at(pos) else {
            if let Some(tv) = self.text.cur_mut() {
                tv.suggest = None;
            }
            return Vec::new();
        };
        let list = self.spell_checker().map(|s| s.suggest(&word, 5)).unwrap_or_default();
        let mut e: Vec<Entry<menus::Action>> = list
            .iter()
            .enumerate()
            .map(|(k, w)| Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(TextAct::Suggest(k as u8)), glyph: None, label: w.clone(), accel: None, check: None, enabled: true, current: false }))
            .collect();
        if e.is_empty() {
            e.push(Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(TextAct::Suggest(0)), glyph: None, label: "No suggestions".into(), accel: None, check: None, enabled: false, current: false }));
        }
        e.push(Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(TextAct::AddWord), glyph: Some(0xE8EC), label: "Add to dictionary".into(), accel: None, check: None, enabled: true, current: false }));
        e.push(Entry::Item(ui::MenuItem { icon: None, tint: None, action: menus::Action::Text(TextAct::IgnoreWord), glyph: Some(0xE894), label: "Ignore".into(), accel: None, check: None, enabled: true, current: false }));
        e.push(Entry::Separator);
        if let Some(tv) = self.text.cur_mut() {
            tv.suggest = Some((range, list));
        }
        e
    }

    fn text_suggestion(&mut self, a: TextAct) {
        let Some(tv) = self.text.cur_mut() else { return };
        let Some(((s, e), list)) = tv.suggest.take() else { return };
        if e > tv.edit.units().len() {
            return;
        }
        let word = String::from_utf16_lossy(&tv.edit.units()[s..e]);
        match a {
            TextAct::Suggest(k) => {
                if let Some(w) = list.get(k as usize) {
                    tv.edit.replace_range(s, e, w);
                    let end = s + w.encode_utf16().count();
                    tv.edit.select(end, end);
                    tv.changed();
                }
            }
            TextAct::AddWord | TextAct::IgnoreWord => {
                if let Some(sp) = self.spell_checker() {
                    if a == TextAct::AddWord {
                        sp.add(&word);
                    } else {
                        sp.ignore(&word);
                    }
                }
                // The lines are checked by another checker, on its own thread.
                if let Some(w) = &self.text.spell_worker {
                    w.ignore(&word);
                }
                // Every line is checked again.
                for d in &mut self.text.docs {
                    d.spell_version = u64::MAX;
                }
            }
            _ => {}
        }
        self.invalidate();
    }

    /// Autocorrect: the word just finished (before the character typed), when the checker knows its
    /// correction for sure ("teh" to "the").
    fn text_autocorrect(&mut self) {
        let Some(tv) = self.text.cur_mut() else { return };
        if !tv.is_prose() {
            return;
        }
        let caret = tv.edit.caret();
        if caret < 2 {
            return;
        }
        let u = tv.edit.units();
        let end = caret - 1;
        let start = u[..end].iter().rposition(|&c| !char::from_u32(c as u32).is_some_and(|ch| ch.is_alphanumeric() || ch == '\'')).map_or(0, |p| p + 1);
        if end <= start || tv.in_code(start) {
            return;
        }
        let u = tv.edit.units();
        let word: Vec<u16> = u[start..end].to_vec();
        let Some(sp) = self.spell_checker() else { return };
        let Some(fix) = sp.check(&word).into_iter().find(|m| m.start == 0 && m.end == word.len()).and_then(|m| m.replace) else { return };
        let Some(tv) = self.text.cur_mut() else { return };
        tv.edit.replace_range(start, end, &fix);
        let after = start + fix.encode_utf16().count() + 1;
        tv.edit.select(after, after);
        tv.changed();
    }

    fn text_page_setup(&mut self) {
        let mut m = self.settings.text_margins;
        let mut dm = self.print_devmode;
        if super::textprint::page_setup(self.hwnd, &mut m, &mut dm) {
            self.settings.text_margins = m;
            settings::save(&self.settings);
        }
        self.print_devmode = dm;
    }

    fn text_print(&mut self) {
        let Some(tv) = self.text.cur() else { return };
        let (title, text, font) = (tv.title(), tv.edit.text(), self.font_spec());
        let mut dm = self.print_devmode;
        if let Some(e) = super::textprint::print(self.hwnd, &title, &text, &font, self.settings.text_margins, &mut dm) {
            self.show_toast(format!("Couldn't print: {e}"), false);
        }
        self.print_devmode = dm;
    }
}

// --- Screen readers ---------------------------------------------------------------------------------

impl App {
    /// Hands the reader the text, selection and focus when they've changed, and says so.
    pub(super) fn text_uia_sync(&mut self) {
        if self.uia.is_none() || !super::uia::Uia::listening() {
            return;
        }
        let focused = self.text.cur().is_some_and(|d| d.focus == Focus::Text) && self.text_shown();
        let Some(u) = self.uia.as_mut() else { return };
        let Some(tv) = self.text.cur() else { return };
        let sel = tv.edit.selection();
        let (id, version) = (tv.id, tv.version);
        if u.synced == (id, version, sel, focused) {
            return;
        }
        let text_changed = u.synced.0 != id || u.synced.1 != version;
        let focus_gained = focused && !u.synced.3;
        {
            let mut d = u.shared.lock().unwrap();
            if text_changed {
                d.text = tv.edit.units().to_vec();
            }
            d.sel = sel;
            d.name = format!("{} - Text editor", tv.title());
            d.focused = focused;
        }
        u.synced = (id, version, sel, focused);
        use windows::Win32::UI::Accessibility::*;
        let doc = super::uia::DOC_ID;
        if focus_gained {
            u.raise_on(doc, UIA_AutomationFocusChangedEventId);
        }
        if text_changed {
            u.raise_on(doc, UIA_Text_TextChangedEventId);
        }
        u.raise_on(doc, UIA_Text_TextSelectionChangedEventId);
    }

    /// The editor's node for the reader: a Document named after its file.
    pub(super) fn text_doc_info(&self) -> Option<super::a11y::DocInfo> {
        let tv = self.text.cur()?;
        Some(super::a11y::DocInfo { name: format!("{} - Text editor", tv.title()) })
    }

    /// The editor's part the keyboard is on, when the text file is up: the text, or a box of the find bar.
    pub(super) fn text_a11y_focus(&self) -> Option<Hit> {
        if !self.text_shown() {
            return None;
        }
        match self.text.cur()?.focus {
            Focus::Text => Some(Hit::TextView),
            Focus::Find => Some(Hit::TextField(0)),
            Focus::Replace => Some(Hit::TextField(1)),
            Focus::GoTo => Some(Hit::TextField(2)),
            Focus::None => Some(Hit::TextView),
        }
    }

    /// A reader selected text.
    pub(super) fn text_uia_select(&mut self) {
        let Some(sel) = self.uia.as_ref().and_then(|u| u.shared.lock().unwrap().select.take()) else { return };
        if let Some(tv) = self.text.cur_mut() {
            let n = tv.edit.units().len();
            tv.edit.select(sel.0.min(n), sel.1.min(n));
            tv.reveal = true;
        }
        self.invalidate();
    }
}
