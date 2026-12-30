//! The text on a document's pages (PDF through PDFium, Word from Looker's own layout), for selecting and copying
//! it: each character with its box in page pixels (96 dpi, the page's top left at 0, 0, as `pages::Layout`
//! measures pages), read in a decode host (`decodehost::jobs::page_text`) on a thread of its own, and the maths a
//! selection needs (the caret nearest a point, a word, highlight rectangles, the text of a range).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::engine::Key;

/// Posted when page text is waiting in [`Reader::take`].
pub const WM_DOC_TEXT: u32 = WM_APP + 53;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ch {
    pub c: char,
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Ch {
    /// A character on the page (not one put in to separate words or lines, which has no box).
    pub fn boxed(&self) -> bool {
        self.r > self.l && self.b > self.t
    }
    fn mid_x(&self) -> f32 {
        (self.l + self.r) / 2.0
    }
    /// The same line as `o`: their heights overlap by half the smaller one.
    fn same_line(&self, o: &Ch) -> bool {
        let overlap = self.b.min(o.b) - self.t.max(o.t);
        overlap > 0.5 * (self.b - self.t).min(o.b - o.t)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    pub chars: Vec<Ch>,
}

/// A hyphen that's only there because the word broke over a line: it's on the page, but not in the word.
pub const SOFT_HYPHEN: char = '\u{00AD}';

/// Room round a character that still counts as over it (the I-beam, a double-click).
const NEAR: f32 = 2.0;

impl PageText {
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Over a character's box (give or take a couple of pixels).
    pub fn over_text(&self, x: f32, y: f32) -> bool {
        self.chars.iter().any(|c| c.boxed() && x >= c.l - NEAR && x <= c.r + NEAR && y >= c.t - NEAR && y <= c.b + NEAR)
    }

    /// The caret position (0..=len) nearest a point: on the line the point is in, before or after the character
    /// nearest it; off every line, by the nearest character.
    pub fn caret_at(&self, x: f32, y: f32) -> usize {
        let boxed = || self.chars.iter().enumerate().filter(|(_, c)| c.boxed());
        let dx = |c: &Ch| if x < c.l { c.l - x } else if x > c.r { x - c.r } else { 0.0 };
        let in_line = boxed().filter(|(_, c)| y >= c.t && y <= c.b).min_by(|a, b| dx(a.1).total_cmp(&dx(b.1)));
        let pick = in_line.or_else(|| {
            boxed().min_by(|a, b| {
                let d = |c: &Ch| {
                    let dy = if y < c.t { c.t - y } else if y > c.b { y - c.b } else { 0.0 };
                    // Lines first: a point between two lines belongs to the nearer one, then across it.
                    dy * dy * 4.0 + dx(c) * dx(c)
                };
                d(a.1).total_cmp(&d(b.1))
            })
        });
        match pick {
            Some((i, c)) => {
                if x > c.mid_x() { i + 1 } else { i }
            }
            None => 0,
        }
    }

    /// The word (letters, digits and joiners) under a point, as a range; None off the text or on a space.
    pub fn word_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let i = self.chars.iter().position(|c| c.boxed() && x >= c.l - NEAR && x <= c.r + NEAR && y >= c.t - NEAR && y <= c.b + NEAR)?;
        let wordy = |c: char| c.is_alphanumeric() || matches!(c, '_' | '\'' | '\u{2019}' | '-' | SOFT_HYPHEN);
        if !wordy(self.chars[i].c) {
            return Some((i, i + 1));
        }
        let mut a = i;
        while a > 0 && wordy(self.chars[a - 1].c) && self.chars[a - 1].boxed() {
            a -= 1;
        }
        let mut b = i + 1;
        while b < self.chars.len() && wordy(self.chars[b].c) && self.chars[b].boxed() {
            b += 1;
        }
        Some((a, b))
    }

    /// Highlight rectangles for characters `a..b`, one per run of a line.
    pub fn rects(&self, a: usize, b: usize) -> Vec<(f32, f32, f32, f32)> {
        let mut out: Vec<(f32, f32, f32, f32)> = Vec::new();
        let mut last: Option<Ch> = None;
        for c in self.chars.get(a.min(self.len())..b.min(self.len())).unwrap_or(&[]).iter().filter(|c| c.boxed()) {
            match (out.last_mut(), &last) {
                (Some(r), Some(p)) if p.same_line(c) && c.l >= p.l - 1.0 => {
                    r.0 = r.0.min(c.l);
                    r.1 = r.1.min(c.t);
                    r.2 = r.2.max(c.r);
                    r.3 = r.3.max(c.b);
                }
                _ => out.push((c.l, c.t, c.r, c.b)),
            }
            last = Some(*c);
        }
        out
    }

    /// Where `query` is on the page, as character ranges: ignoring case, any run of spaces, tabs and line ends in
    /// either counting as one space (a phrase that wraps onto the next line is still found), and a word broken over a
    /// line found with a hyphen or without. Matches don't overlap.
    pub fn find(&self, query: &str) -> Vec<(usize, usize)> {
        let mut q: Vec<char> = Vec::new();
        for c in query.trim().chars() {
            if c.is_whitespace() {
                if q.last() != Some(&' ') {
                    q.push(' ');
                }
            } else {
                q.extend(c.to_lowercase());
            }
        }
        if q.is_empty() {
            return Vec::new();
        }
        // The page as one lower-case line, each character remembering which page character it came from.
        let (mut hay, mut from) = (Vec::with_capacity(self.chars.len()), Vec::with_capacity(self.chars.len()));
        for (i, c) in self.chars.iter().enumerate() {
            if c.c.is_whitespace() {
                if hay.last().is_some_and(|&l| l != ' ') {
                    hay.push(' ');
                    from.push(i);
                }
            } else {
                for l in c.c.to_lowercase() {
                    hay.push(l);
                    from.push(i);
                }
            }
        }
        let mut out = Vec::new();
        let mut s = 0;
        while s < hay.len() {
            let (mut at, mut k) = (s, 0);
            while k < q.len() && at < hay.len() {
                let soft = hay[at] == SOFT_HYPHEN;
                if hay[at] == q[k] || (soft && q[k] == '-') {
                    k += 1;
                } else if !soft || k == 0 {
                    break;
                }
                at += 1;
            }
            if k == q.len() {
                out.push((from[s], from[at - 1] + 1));
                s = at;
            } else {
                s += 1;
            }
        }
        out
    }

    /// The text of characters `a..b`, with Windows line ends and words broken over a line whole.
    pub fn text(&self, a: usize, b: usize) -> String {
        let s: String = self.chars.get(a.min(self.len())..b.min(self.len())).unwrap_or(&[]).iter().map(|c| c.c).filter(|c| *c != SOFT_HYPHEN).collect();
        s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
    }

    pub fn write(&self, w: &mut crate::decodehost::wire::W) {
        w.u32(self.chars.len() as u32);
        for c in &self.chars {
            w.u32(c.c as u32);
            for v in [c.l, c.t, c.r, c.b] {
                w.f32(v);
            }
        }
    }

    pub fn read(r: &mut crate::decodehost::wire::R) -> Option<PageText> {
        let n = r.u32()? as usize;
        let mut chars = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            let c = char::from_u32(r.u32()?).unwrap_or('\u{FFFD}');
            chars.push(Ch { c, l: r.f32()?, t: r.f32()?, r: r.f32()?, b: r.f32()? });
        }
        Some(PageText { chars })
    }
}

/// A page's text: in a decode host, else here when no host can be had.
pub fn read_page(path: &std::path::Path, page: usize) -> Result<PageText, String> {
    match crate::decodehost::page_text(path, page) {
        Some(Some(t)) => Ok(t),
        Some(None) => Err("the page's text couldn't be read".into()),
        None => crate::imaging::page_text(path, page),
    }
}

// --- The reader thread ------------------------------------------------------------------------------

struct Queue {
    wanted: Vec<(Key, usize)>,
    quit: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    results: Mutex<Vec<(Key, usize, Result<PageText, String>)>>,
    hwnd: isize,
}

/// Reads pages' text one at a time, off the UI thread, and posts `WM_DOC_TEXT` as each comes back.
pub struct Reader {
    shared: Arc<Shared>,
}

impl Reader {
    pub fn start(hwnd: HWND) -> Reader {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue { wanted: Vec::new(), quit: false }),
            wake: Condvar::new(),
            results: Mutex::new(Vec::new()),
            hwnd: hwnd.0 as isize,
        });
        let s = shared.clone();
        std::thread::Builder::new().name("doc-text".into()).spawn(move || worker(&s)).expect("spawn text reader");
        Reader { shared }
    }

    /// Asks for pages (each once: the caller remembers what it asked for).
    pub fn want(&self, pages: impl IntoIterator<Item = (Key, usize)>) {
        let mut q = self.shared.queue.lock().unwrap();
        q.wanted.extend(pages);
        drop(q);
        self.shared.wake.notify_one();
    }

    pub fn take(&self) -> Vec<(Key, usize, Result<PageText, String>)> {
        std::mem::take(&mut *self.shared.results.lock().unwrap())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().quit = true;
        self.shared.wake.notify_all();
    }
}

fn worker(s: &Shared) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    loop {
        let (key, page) = {
            let mut q = s.queue.lock().unwrap();
            loop {
                if q.quit {
                    return;
                }
                if !q.wanted.is_empty() {
                    break q.wanted.remove(0);
                }
                q = s.wake.wait(q).unwrap();
            }
        };
        let result = read_page(&key.path, page);
        if let Err(e) = &result {
            crate::trace::mark(format!("page text {} FAIL: {e}", page + 1));
        }
        s.results.lock().unwrap().push((key, page, result));
        unsafe {
            let _ = PostMessageW(Some(HWND(s.hwnd as _)), WM_DOC_TEXT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Pages' text by (file, page): `None` while asked for, then the text (empty when it couldn't be read).
#[derive(Default)]
pub struct Cache {
    pages: HashMap<(PathBuf, u64, usize), Option<Arc<PageText>>>,
    /// The pages that couldn't be read: how many times each was tried, and when last (None: it's asked for again).
    failed: HashMap<(PathBuf, u64, usize), (u8, Option<Instant>)>,
}

/// How many times a page's text is asked for, and how long after one failed the next may be: another program may hold the
/// file for a while, or its drive be gone.
const TRIES: u8 = 15;
const WAIT: Duration = Duration::from_secs(2);

impl Cache {
    pub fn get(&self, key: &Key, page: usize) -> Option<&Arc<PageText>> {
        self.pages.get(&(key.path.clone(), key.stamp, page)).and_then(|p| p.as_ref())
    }
    /// Marks a page asked for; false when it already was (or has come back). One that couldn't be read is asked for again.
    pub fn ask(&mut self, key: &Key, page: usize, now: Instant) -> bool {
        if self.pages.len() > 4000 {
            self.pages.clear();
            self.failed.clear();
        }
        let k = (key.path.clone(), key.stamp, page);
        if self.pages.contains_key(&k) {
            let Some(f) = self.failed.get_mut(&k).filter(|f| f.0 < TRIES && f.1.is_some_and(|at| now.duration_since(at) >= WAIT)) else { return false };
            f.1 = None;
            return true;
        }
        self.pages.insert(k, None);
        true
    }
    /// What came back of a page: none when it couldn't be read (it counts as empty meanwhile).
    pub fn put(&mut self, key: &Key, page: usize, text: Option<PageText>, now: Instant) {
        let k = (key.path.clone(), key.stamp, page);
        if text.is_some() {
            self.failed.remove(&k);
        } else {
            let tries = self.failed.get(&k).map_or(0, |f| f.0);
            self.failed.insert(k.clone(), (tries + 1, Some(now)));
        }
        self.pages.insert(k, Some(Arc::new(text.unwrap_or_default())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_that_couldnt_be_read_is_asked_for_again() {
        let mut c = Cache::default();
        let key = Key::new(std::path::Path::new(r"C:\a.pdf"), 1, 0);
        let mut now = Instant::now();
        assert!(c.ask(&key, 0, now) && !c.ask(&key, 0, now + WAIT));
        for n in 1..=TRIES {
            c.put(&key, 0, None, now);
            assert!(c.get(&key, 0).is_some() && !c.ask(&key, 0, now + WAIT / 2));
            now += WAIT;
            // (Once each time.)
            assert_eq!(c.ask(&key, 0, now), n < TRIES);
            assert!(!c.ask(&key, 0, now + WAIT));
        }
        let mut c = Cache::default();
        c.put(&key, 0, None, now);
        c.put(&key, 0, Some(sample()), now);
        assert!(!c.ask(&key, 0, now + WAIT * 2));
    }

    /// Two lines of fixed-width characters, 10 wide and 20 tall, with a generated line break between them.
    fn sample() -> PageText {
        let mut chars = Vec::new();
        for (i, c) in "hello world".chars().enumerate() {
            chars.push(Ch { c, l: 10.0 * i as f32, t: 0.0, r: 10.0 * i as f32 + 10.0, b: 20.0 });
        }
        chars.push(Ch { c: '\r', l: 0.0, t: 0.0, r: 0.0, b: 0.0 });
        chars.push(Ch { c: '\n', l: 0.0, t: 0.0, r: 0.0, b: 0.0 });
        for (i, c) in "again".chars().enumerate() {
            chars.push(Ch { c, l: 10.0 * i as f32, t: 30.0, r: 10.0 * i as f32 + 10.0, b: 50.0 });
        }
        PageText { chars }
    }

    #[test]
    fn carets_fall_between_characters() {
        let t = sample();
        assert_eq!(t.caret_at(2.0, 10.0), 0);
        assert_eq!(t.caret_at(8.0, 10.0), 1);
        assert_eq!(t.caret_at(500.0, 10.0), 11); // past the line's end
        assert_eq!(t.caret_at(12.0, 40.0), 14); // on the second line, after its "a"
        assert_eq!(t.caret_at(12.0, 24.0), 1); // between the lines, nearer the first
        assert_eq!(PageText::default().caret_at(1.0, 1.0), 0);
    }

    #[test]
    fn words_rects_and_text() {
        let t = sample();
        assert_eq!(t.word_at(75.0, 10.0), Some((6, 11)));
        assert_eq!(t.word_at(55.0, 10.0), Some((5, 6))); // the space
        assert_eq!(t.word_at(75.0, 25.0), None);
        assert_eq!(t.rects(3, 15), vec![(30.0, 0.0, 110.0, 20.0), (0.0, 30.0, 20.0, 50.0)]);
        assert_eq!(t.text(6, 15), "world\r\nag");
        assert!(t.over_text(5.0, 5.0) && !t.over_text(5.0, 25.0));
    }

    #[test]
    fn finds_across_case_and_line_ends() {
        let t = sample();
        assert_eq!(t.find("WORLD"), vec![(6, 11)]);
        assert_eq!(t.find("world  a"), vec![(6, 14)]); // over the line break
        assert_eq!(t.find("l"), vec![(2, 3), (3, 4), (9, 10)]);
        assert_eq!(t.find("o w"), vec![(4, 7)]);
        assert!(t.find("   ").is_empty());
        assert!(t.find("nowhere").is_empty());
    }

    #[test]
    fn a_word_broken_over_a_line_is_one_word() {
        let mut t = PageText::default();
        for (i, c) in "a won\u{AD}derful well\u{AD}known one".chars().enumerate() {
            t.chars.push(Ch { c, l: 10.0 * i as f32, t: 0.0, r: 10.0 * i as f32 + 10.0, b: 20.0 });
        }
        assert_eq!(t.text(0, t.len()), "a wonderful wellknown one");
        assert_eq!(t.find("wonderful"), vec![(2, 12)]);
        assert_eq!(t.find("well-known"), vec![(13, 23)]);
        assert_eq!(t.find("wellknown"), vec![(13, 23)]);
        assert_eq!(t.find("derful"), vec![(6, 12)]);
        assert_eq!(t.word_at(25.0, 10.0), Some((2, 12)));
    }

    #[test]
    fn round_trips_the_wire() {
        let t = sample();
        let mut w = crate::decodehost::wire::W::default();
        t.write(&mut w);
        let back = PageText::read(&mut crate::decodehost::wire::R(&w.0)).unwrap();
        assert_eq!(back, t);
    }
}
