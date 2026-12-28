//! The editing model behind the text box: a single line of UTF-16 (the units DirectWrite hit-tests in) with a
//! caret, a selection anchor and undo. Pure, so every key's behaviour is unit tested; the widget in `ui` only
//! draws it and turns mouse positions into caret positions.
//!
//! Keys follow the Windows edit control / WinUI TextBox: Ctrl+arrows jump to word starts, Ctrl+Backspace and
//! Ctrl+Delete remove a word, typing over a selection replaces it, a run of typing undoes as one step.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Typing,
    Deleting,
    Other,
}

/// One edit: at `at`, `removed` went and `inserted` came in its place.
#[derive(Clone)]
struct Change {
    at: usize,
    removed: Vec<u16>,
    inserted: Vec<u16>,
}

/// An undo step: its edits in order, and the caret and anchor before and after (a run of typing is one step).
/// Only what changed is kept, so a big text's undo costs what was typed, not a copy of the text a step.
#[derive(Clone)]
struct Step {
    changes: Vec<Change>,
    before: (usize, usize),
    after: (usize, usize),
}

/// One splice of the text, for a view that follows edits instead of reading the whole text again (the editor's
/// line index): at `at`, `removed` units went and `inserted` came; how many line breaks the removed part held
/// and where they are in the inserted one, and the surrogate pairs in each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Splice {
    pub at: usize,
    pub removed: usize,
    pub inserted: usize,
    pub removed_nl: usize,
    pub inserted_nl: Vec<usize>,
    pub removed_pairs: usize,
    pub inserted_pairs: usize,
}

/// More splices than this between two `take_splices` and the view reads the text again.
const SPLICES_KEPT: usize = 256;

fn pairs(u: &[u16]) -> usize {
    u.windows(2).filter(|w| is_high(w[0]) && is_low(w[1])).count()
}

/// The pairs in `u` and across its ends, `before` and `after` being what's around it.
fn pairs_in(u: &[u16], before: Option<u16>, after: Option<u16>) -> usize {
    let (first, last) = (u.first().copied().or(after), u.last().copied());
    let across = |a: Option<u16>, b: Option<u16>| (a.is_some_and(is_high) && b.is_some_and(is_low)) as usize;
    pairs(u) + across(before, first) + across(last, after)
}

const NL: u16 = b'\n' as u16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(u: u16) -> Class {
    match char::from_u32(u as u32) {
        Some(c) if c.is_whitespace() => Class::Space,
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        // Surrogate halves (emoji, rare scripts) count as word characters.
        None => Class::Word,
        _ => Class::Punct,
    }
}

fn is_high(u: u16) -> bool {
    (0xD800..0xDC00).contains(&u)
}
fn is_low(u: u16) -> bool {
    (0xDC00..0xE000).contains(&u)
}

pub struct TextEdit {
    text: Vec<u16>,
    caret: usize,
    anchor: usize,
    undo: Vec<Step>,
    redo: Vec<Step>,
    last: Kind,
    /// The lowest position changed since `take_changed_from` last asked (the text's colouring is good before it).
    changed_from: usize,
    /// The splices since `take_splices` last asked; None once there were too many (or the text is new).
    splices: Option<Vec<Splice>>,
}

impl TextEdit {
    pub fn new(s: &str) -> TextEdit {
        let text: Vec<u16> = s.encode_utf16().collect();
        let end = text.len();
        TextEdit { text, caret: end, anchor: end, undo: Vec::new(), redo: Vec::new(), last: Kind::Other, changed_from: 0, splices: None }
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }
    pub fn units(&self) -> &[u16] {
        &self.text
    }
    pub fn caret(&self) -> usize {
        self.caret
    }
    /// Where the selection started (the caret's other end).
    pub fn anchor(&self) -> usize {
        self.anchor
    }
    /// The selection as (start, end); empty when they are equal.
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }
    pub fn selected(&self) -> String {
        let (a, b) = self.selection();
        String::from_utf16_lossy(&self.text[a..b])
    }

    /// Never inside a surrogate pair.
    fn snap(&self, p: usize) -> usize {
        let p = p.min(self.text.len());
        if p > 0 && p < self.text.len() && is_low(self.text[p]) && is_high(self.text[p - 1]) { p - 1 } else { p }
    }
    fn prev(&self, p: usize) -> usize {
        if p == 0 {
            0
        } else if p >= 2 && is_low(self.text[p - 1]) && is_high(self.text[p - 2]) {
            p - 2
        } else {
            p - 1
        }
    }
    fn next(&self, p: usize) -> usize {
        let n = self.text.len();
        if p >= n {
            n
        } else if p + 1 < n && is_high(self.text[p]) && is_low(self.text[p + 1]) {
            p + 2
        } else {
            p + 1
        }
    }
    /// Start of the next word (Ctrl+Right): past this run of word or punctuation, then past the spaces.
    fn word_right(&self, p: usize) -> usize {
        let n = self.text.len();
        let mut i = p;
        if i < n && class(self.text[i]) != Class::Space {
            let c = class(self.text[i]);
            while i < n && class(self.text[i]) == c {
                i += 1;
            }
        }
        while i < n && class(self.text[i]) == Class::Space {
            i += 1;
        }
        self.snap(i)
    }
    /// Start of this or the previous word (Ctrl+Left).
    fn word_left(&self, p: usize) -> usize {
        let mut i = p;
        while i > 0 && class(self.text[i - 1]) == Class::Space {
            i -= 1;
        }
        if i > 0 {
            let c = class(self.text[i - 1]);
            while i > 0 && class(self.text[i - 1]) == c {
                i -= 1;
            }
        }
        self.snap(i)
    }

    /// The word (or run of spaces or punctuation) with the character at `p` in it: what a double-click there selects.
    /// Never more than its line.
    pub fn word_at(&self, p: usize) -> (usize, usize) {
        let n = self.text.len();
        if n == 0 {
            return (0, 0);
        }
        if self.text[p.min(n - 1)] == NL {
            return (p.min(n), p.min(n));
        }
        let p = p.min(n - 1);
        let c = class(self.text[p]);
        let (mut a, mut b) = (p, p);
        while a > 0 && class(self.text[a - 1]) == c && self.text[a - 1] != NL {
            a -= 1;
        }
        while b < n && class(self.text[b]) == c && self.text[b] != NL {
            b += 1;
        }
        (self.snap(a), self.snap(b))
    }

    pub fn select(&mut self, anchor: usize, caret: usize) {
        self.anchor = self.snap(anchor);
        self.caret = self.snap(caret);
        self.last = Kind::Other;
    }
    pub fn select_all(&mut self) {
        self.select(0, self.text.len());
    }

    pub fn move_caret(&mut self, m: Move, extend: bool) {
        let (a, b) = self.selection();
        let to = match m {
            // Plain Left/Right with a selection collapse it to that side.
            Move::Left if !extend && a != b => a,
            Move::Right if !extend && a != b => b,
            Move::Left => self.prev(self.caret),
            Move::Right => self.next(self.caret),
            Move::WordLeft => self.word_left(self.caret),
            Move::WordRight => self.word_right(self.caret),
            Move::Home => 0,
            Move::End => self.text.len(),
        };
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
        self.last = Kind::Other;
    }

    fn remember(&mut self, kind: Kind) {
        if kind != self.last || kind == Kind::Other || self.undo.is_empty() {
            self.undo.push(Step { changes: Vec::new(), before: (self.caret, self.anchor), after: (self.caret, self.anchor) });
            if self.undo.len() > 1000 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last = kind;
    }

    /// `at..at + removed.len()` became `inserted`: noted for `take_splices`.
    fn note(&mut self, at: usize, removed: &[u16], inserted: &[u16]) {
        let around = (at.checked_sub(1).map(|i| self.text[i]), self.text.get(at + inserted.len()).copied());
        self.note_in(at, removed, inserted, around);
    }

    /// `note`, `around` being the units either side (a pair typed as two halves is one character).
    fn note_in(&mut self, at: usize, removed: &[u16], inserted: &[u16], around: (Option<u16>, Option<u16>)) {
        let Some(s) = self.splices.as_mut() else { return };
        if s.len() >= SPLICES_KEPT {
            self.splices = None;
            return;
        }
        s.push(Splice {
            at,
            removed: removed.len(),
            inserted: inserted.len(),
            removed_nl: removed.iter().filter(|&&c| c == NL).count(),
            inserted_nl: inserted.iter().enumerate().filter(|(_, c)| **c == NL).map(|(i, _)| i).collect(),
            removed_pairs: pairs_in(removed, around.0, around.1),
            inserted_pairs: pairs_in(inserted, around.0, around.1),
        });
    }

    /// The splices since the last call, in order (None: too many to follow, or a new text: read it all again).
    /// Following starts afresh after each call.
    pub fn take_splices(&mut self) -> Option<Vec<Splice>> {
        self.splices.replace(Vec::new())
    }

    /// `a..b` becomes `with`, the caret after it; recorded in the open undo step.
    fn replace(&mut self, a: usize, b: usize, with: &[u16]) {
        let removed: Vec<u16> = self.text.splice(a..b, with.iter().copied()).collect();
        self.note(a, &removed, with);
        self.changed_from = self.changed_from.min(a);
        self.caret = a + with.len();
        self.anchor = self.caret;
        if let Some(step) = self.undo.last_mut() {
            step.changes.push(Change { at: a, removed, inserted: with.to_vec() });
            step.after = (self.caret, self.anchor);
        }
    }

    /// `a..b` replaced by `with` as an undo step of its own, then selected (Replace).
    pub fn replace_range(&mut self, a: usize, b: usize, with: &str) {
        let units: Vec<u16> = with.encode_utf16().collect();
        self.remember(Kind::Other);
        self.replace(a, b, &units);
        self.anchor = a;
        if let Some(step) = self.undo.last_mut() {
            step.after = (self.caret, self.anchor);
        }
    }

    /// Every range (sorted, apart) replaced by `with`, as one undo step (Replace all). The caret goes after the
    /// last one.
    pub fn replace_all(&mut self, ranges: &[(usize, usize)], with: &str) {
        if ranges.is_empty() {
            return;
        }
        let units: Vec<u16> = with.encode_utf16().collect();
        self.remember(Kind::Other);
        // The new text made in one pass (a splice per match moved the rest of the text each time: 100,000 matches
        // in a big file took minutes); each change is kept where it lands, as the splices one by one had it.
        let mut out = Vec::with_capacity(self.text.len() + ranges.len() * units.len());
        let mut changes = Vec::with_capacity(ranges.len());
        let mut last = 0;
        for &(a, b) in ranges {
            out.extend_from_slice(&self.text[last..a]);
            changes.push(Change { at: out.len(), removed: self.text[a..b].to_vec(), inserted: units.clone() });
            out.extend_from_slice(&units);
            last = b;
        }
        out.extend_from_slice(&self.text[last..]);
        self.text = out;
        if ranges.len() > SPLICES_KEPT {
            self.splices = None;
        } else {
            for c in &changes {
                self.note_in(c.at, &c.removed, &c.inserted, (None, None));
            }
        }
        self.changed_from = self.changed_from.min(changes[0].at);
        self.caret = changes[changes.len() - 1].at + units.len();
        self.anchor = self.caret;
        if let Some(step) = self.undo.last_mut() {
            step.changes.extend(changes);
            step.after = (self.caret, self.anchor);
        }
        self.last = Kind::Other;
    }

    /// The selection moved (or copied) to `to`, as one undo step, and selected there (a drag of the text).
    pub fn move_selection(&mut self, to: usize, copy: bool) {
        let (a, b) = self.selection();
        if a == b || (!copy && to >= a && to <= b) {
            return;
        }
        let moved = self.text[a..b].to_vec();
        self.remember(Kind::Other);
        let at = if copy || to < a {
            to
        } else {
            to - (b - a)
        };
        if !copy {
            self.replace(a, b, &[]);
        }
        self.replace(at, at, &moved);
        self.anchor = at;
        self.caret = at + moved.len();
        if let Some(step) = self.undo.last_mut() {
            step.after = (self.caret, self.anchor);
        }
        self.last = Kind::Other;
    }

    /// Typed or pasted text, replacing the selection. A single-line box keeps only the first line, and
    /// control characters never get in.
    pub fn insert(&mut self, s: &str) {
        let line = s.split(['\r', '\n']).next().unwrap_or("");
        let units: Vec<u16> = line.chars().filter(|c| !c.is_control()).collect::<String>().encode_utf16().collect();
        self.insert_units(&units, if units.len() == 1 { Kind::Typing } else { Kind::Other });
    }

    /// Text for the multi-line editor (app/textview.rs): line breaks as \n, tabs kept, other control characters
    /// dropped. One typed character joins the run of typing before it (one undo step); a line break doesn't.
    pub fn insert_multiline(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let units: Vec<u16> = s.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect::<String>().encode_utf16().collect();
        let kind = if units.len() == 1 && units[0] != b'\n' as u16 { Kind::Typing } else { Kind::Other };
        self.insert_units(&units, kind);
    }

    /// One UTF-16 unit from WM_CHAR (a surrogate pair arrives as two).
    pub fn type_unit(&mut self, u: u16) {
        if u < 0x20 || u == 0x7F {
            return;
        }
        self.insert_units(&[u], Kind::Typing);
    }

    fn insert_units(&mut self, units: &[u16], kind: Kind) {
        if units.is_empty() && !self.has_selection() {
            return;
        }
        let kind = if self.has_selection() { Kind::Other } else { kind };
        if !units.is_empty() {
            crate::ui::caret_typed();
        }
        self.remember(kind);
        let (a, b) = self.selection();
        self.replace(a, b, units);
    }

    /// How far back a word delete at `p` goes at most: its line's start, or before the line break just before it.
    fn line_start(&self, p: usize) -> usize {
        if p > 0 && self.text[p - 1] == NL { p - 1 } else { self.text[..p].iter().rposition(|&c| c == NL).map_or(0, |k| k + 1) }
    }

    /// How far on it goes at most: its line's end, or past the line break at `p`.
    fn line_end(&self, p: usize) -> usize {
        if self.text.get(p) == Some(&NL) { p + 1 } else { self.text[p..].iter().position(|&c| c == NL).map_or(self.text.len(), |k| p + k) }
    }

    /// More at the text's end, from elsewhere (its file grew): not an edit, so not undone, and the caret stays.
    pub fn append(&mut self, units: &[u16]) {
        let at = self.text.len();
        self.text.extend_from_slice(units);
        self.note(at, &[], units);
        self.changed_from = self.changed_from.min(at);
    }

    /// `a..b` replaced by `with` as an undo step of its own, the caret after it (Replace all, its text made already).
    pub fn replace_part(&mut self, a: usize, b: usize, with: &[u16]) {
        self.remember(Kind::Other);
        self.replace(a, b, with);
    }

    pub fn backspace(&mut self, word: bool) {
        let (a, b) = self.selection();
        let (a, b) = if a != b { (a, b) } else if word { (self.word_left(b).max(self.line_start(b)), b) } else { (self.prev(b), b) };
        if a < b {
            self.remember(Kind::Deleting);
            self.replace(a, b, &[]);
        }
    }

    pub fn delete(&mut self, word: bool) {
        let (a, b) = self.selection();
        let (a, b) = if a != b { (a, b) } else if word { (a, self.word_right(a).min(self.line_end(a))) } else { (a, self.next(a)) };
        if a < b {
            self.remember(Kind::Deleting);
            self.replace(a, b, &[]);
        }
    }

    /// Ctrl+X: the selected text, now removed.
    pub fn cut(&mut self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        let s = self.selected();
        self.remember(Kind::Other);
        let (a, b) = self.selection();
        self.replace(a, b, &[]);
        Some(s)
    }

    pub fn clear(&mut self) {
        if self.text.is_empty() {
            return;
        }
        self.remember(Kind::Other);
        let n = self.text.len();
        self.replace(0, n, &[]);
    }

    /// The lowest position changed since the last call (usize::MAX: nothing; 0 for a new text).
    pub fn take_changed_from(&mut self) -> usize {
        std::mem::replace(&mut self.changed_from, usize::MAX)
    }

    /// A step of many changes in order down the text (Replace all) undone (`back`) or redone in one pass over it,
    /// rather than a splice each that moves the rest of the text every time. False when they aren't in order.
    fn in_one_pass(&mut self, changes: &[Change], back: bool) -> bool {
        if changes.len() < 64 || changes.windows(2).any(|w| w[1].at < w[0].at + w[0].inserted.len()) {
            return false;
        }
        // Each change's `at` is where it is with those before it made: in the text after the step, so in the
        // text before it less what the changes before it added.
        let mut out = Vec::with_capacity(self.text.len());
        let (mut last, mut shift) = (0usize, 0isize);
        for c in changes {
            let (at, gone, put) = if back {
                (c.at, c.inserted.len(), &c.removed)
            } else {
                ((c.at as isize - shift) as usize, c.removed.len(), &c.inserted)
            };
            out.extend_from_slice(&self.text[last..at]);
            out.extend_from_slice(put);
            last = at + gone;
            shift += c.inserted.len() as isize - c.removed.len() as isize;
        }
        out.extend_from_slice(&self.text[last..]);
        self.text = out;
        if changes.len() > SPLICES_KEPT {
            self.splices = None;
        } else if back {
            for c in changes.iter().rev() {
                self.note_in(c.at, &c.inserted, &c.removed, (None, None));
            }
        } else {
            for c in changes {
                self.note_in(c.at, &c.removed, &c.inserted, (None, None));
            }
        }
        self.changed_from = self.changed_from.min(changes[0].at);
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        if !self.in_one_pass(&step.changes, true) {
            for c in step.changes.iter().rev() {
                self.text.splice(c.at..c.at + c.inserted.len(), c.removed.iter().copied());
                self.note(c.at, &c.inserted, &c.removed);
                self.changed_from = self.changed_from.min(c.at);
            }
        }
        (self.caret, self.anchor) = step.before;
        self.redo.push(step);
        self.last = Kind::Other;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        if !self.in_one_pass(&step.changes, false) {
            for c in &step.changes {
                self.text.splice(c.at..c.at + c.removed.len(), c.inserted.iter().copied());
                self.note(c.at, &c.removed, &c.inserted);
                self.changed_from = self.changed_from.min(c.at);
            }
        }
        (self.caret, self.anchor) = step.after;
        self.undo.push(step);
        self.last = Kind::Other;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(t: &mut TextEdit, s: &str) {
        for u in s.encode_utf16() {
            t.type_unit(u);
        }
    }

    #[test]
    fn replace_all_and_moves_undo_in_one_step() {
        let mut t = TextEdit::new("a cat, a cat");
        t.replace_all(&[(2, 5), (9, 12)], "dog");
        assert_eq!(t.text(), "a dog, a dog");
        t.select(2, 5);
        t.move_selection(12, false);
        assert_eq!(t.text(), "a , a dogdog");
        assert!(t.undo());
        assert_eq!(t.text(), "a dog, a dog");
        assert!(t.undo());
        assert_eq!(t.text(), "a cat, a cat");
        assert!(t.redo());
        assert_eq!(t.text(), "a dog, a dog");
    }

    /// 100,000 matches, longer and shorter replacements: one pass, and undo and redo put each back.
    #[test]
    fn replace_all_many() {
        let src = "ab-".repeat(100_000);
        let ranges: Vec<(usize, usize)> = (0..100_000).map(|i| (i * 3, i * 3 + 2)).collect();
        for with in ["xyz", "", "q"] {
            let mut t = TextEdit::new(&src);
            let at = std::time::Instant::now();
            t.replace_all(&ranges, with);
            assert_eq!(t.text(), format!("{with}-").repeat(100_000));
            assert_eq!(t.caret(), 100_000 * (with.len() + 1) - 1);
            assert!(t.undo());
            assert_eq!(t.text(), src);
            assert!(t.redo());
            assert_eq!(t.text(), format!("{with}-").repeat(100_000));
            assert!(at.elapsed().as_millis() < 300, "{with:?}: {:?}", at.elapsed());
        }
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut t = TextEdit::new("holiday.jpg");
        t.select(0, 7); // the base name, as the rename dialog opens
        typed(&mut t, "beach");
        assert_eq!(t.text(), "beach.jpg");
        assert_eq!(t.caret(), 5);
    }

    #[test]
    fn word_jumps_and_word_deletes() {
        let mut t = TextEdit::new("my holiday photo.jpg");
        t.move_caret(Move::Home, false);
        t.move_caret(Move::WordRight, false);
        assert_eq!(t.caret(), 3);
        t.move_caret(Move::WordRight, false);
        assert_eq!(t.caret(), 11);
        t.move_caret(Move::WordRight, false);
        assert_eq!(t.caret(), 16); // "photo" ends at the dot
        t.move_caret(Move::WordLeft, false);
        assert_eq!(t.caret(), 11);
        t.move_caret(Move::End, false);
        t.backspace(true);
        assert_eq!(t.text(), "my holiday photo.");
        t.move_caret(Move::Home, false);
        t.delete(true);
        assert_eq!(t.text(), "holiday photo.");
    }

    #[test]
    fn shift_extends_and_plain_arrows_collapse() {
        let mut t = TextEdit::new("abcdef");
        t.move_caret(Move::Home, false);
        t.move_caret(Move::Right, true);
        t.move_caret(Move::Right, true);
        assert_eq!(t.selected(), "ab");
        t.move_caret(Move::Right, false);
        assert_eq!((t.caret(), t.has_selection()), (2, false));
    }

    #[test]
    fn surrogate_pairs_move_and_delete_whole() {
        let mut t = TextEdit::new("a😀b");
        t.move_caret(Move::End, false);
        t.move_caret(Move::Left, false);
        assert_eq!(t.caret(), 3);
        t.backspace(false);
        assert_eq!(t.text(), "ab");
        t.select(0, 2);
        t.select(2, 2);
        assert_eq!(t.caret(), 2);
    }

    #[test]
    fn a_run_of_typing_undoes_as_one_step() {
        let mut t = TextEdit::new("x");
        typed(&mut t, "abc");
        t.backspace(false);
        assert_eq!(t.text(), "xab");
        assert!(t.undo());
        assert_eq!(t.text(), "xabc");
        assert!(t.undo());
        assert_eq!(t.text(), "x");
        assert!(t.redo());
        assert_eq!(t.text(), "xabc");
    }

    #[test]
    fn paste_keeps_the_first_line_and_drops_controls() {
        let mut t = TextEdit::new("");
        t.insert("one\ttwo\r\nthree");
        assert_eq!(t.text(), "onetwo");
        t.type_unit(0x08);
        assert_eq!(t.text(), "onetwo");
    }

    #[test]
    fn double_click_selects_a_word() {
        let t = TextEdit::new("my holiday.jpg");
        assert_eq!(t.word_at(5), (3, 10));
        assert_eq!(t.word_at(10), (10, 11));
        // Never into the next line.
        let t = TextEdit::new("one  \n  two\n\nx");
        assert_eq!(t.word_at(1), (0, 3));
        assert_eq!(t.word_at(4), (3, 5));
        assert_eq!(t.word_at(6), (6, 8));
        assert_eq!(t.word_at(12), (12, 12));
    }

    /// Ctrl+Backspace and Ctrl+Delete took the line break and the word on the other side of it too.
    #[test]
    fn word_deletes_stay_on_their_line() {
        let mut t = TextEdit::new("");
        t.insert_multiline("one two\n    three\nfour");
        t.select(12, 12);
        t.backspace(true);
        assert_eq!(t.text(), "one two\nthree\nfour");
        t.backspace(true);
        assert_eq!(t.text(), "one twothree\nfour");
        t.delete(true);
        assert_eq!(t.text(), "one two\nfour");
        t.delete(true);
        assert_eq!(t.text(), "one twofour");
        assert!(t.undo());
        t.select(4, 4);
        t.delete(true);
        assert_eq!(t.text(), "one \n    three\nfour");
    }

    /// An emoji typed arrives as two halves: together they're one character.
    #[test]
    fn halves_of_a_pair_are_counted_together() {
        let mut t = TextEdit::new("ab");
        t.select(1, 1);
        t.take_splices();
        typed(&mut t, "\u{1F600}");
        t.undo();
        t.redo();
        t.backspace(false);
        let mut chars = 2isize;
        for s in t.take_splices().unwrap() {
            chars += s.inserted as isize - s.inserted_pairs as isize - s.removed as isize + s.removed_pairs as isize;
        }
        assert_eq!((chars, t.text().as_str()), (2, "ab"));
    }

    #[test]
    fn text_added_at_the_end_isnt_an_edit() {
        let mut t = TextEdit::new("one\n");
        t.select(1, 3);
        typed(&mut t, "x");
        t.append(&"two\n".encode_utf16().collect::<Vec<u16>>());
        assert_eq!((t.text().as_str(), t.caret()), ("ox\ntwo\n", 2));
        assert!(t.undo() && t.text() == "one\ntwo\n");
        assert!(!t.undo() && t.redo() && t.text() == "ox\ntwo\n");
    }
}
