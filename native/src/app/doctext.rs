//! Selecting text on a PDF's or Word document's pages: a left drag selects, as in a PDF
//! reader; Ctrl+drag pans the page as every drag did before. Double-click selects a word, Ctrl+A every page,
//! Ctrl+C (or the menu's Copy text) copies. The text and its boxes come from `crate::doctext` (PDFium for a PDF,
//! Looker's own layout for Word), read off the UI thread as pages come into view.
//!
//! A selection's ends are kept as points on their pages until the page's text is in, so a drag that starts before
//! the text arrives still selects from where it started.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::doctext::PageText;
use crate::engine::Key;
use crate::viewer::Entry;

/// One end of a selection on its page.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    /// A point in page pixels: the caret nearest it, once the page's text is in.
    At(f32, f32),
    Index(usize),
    End,
}

#[derive(Clone, Debug)]
struct Sel {
    key: Key,
    from: (usize, Pos),
    to: (usize, Pos),
}

/// A preview's selection (each preview has its own: `previews::Preview` swaps it).
#[derive(Default)]
pub(super) struct DocSel {
    /// Where the page strip was drawn last (file, rect on screen): pointer positions map back through it.
    dest: Option<(Key, D2D_RECT_F)>,
    sel: Option<Sel>,
    dragging: bool,
    moved: bool,
    /// Copy asked for while some selected pages' text was still being read.
    copy_waiting: bool,
}

/// The selection's colour on white paper: Windows' highlight blue, see-through.
const HIGHLIGHT: u32 = 0x3390FF;
const HIGHLIGHT_ALPHA: f32 = 0.32;
/// How close to the viewport's top or bottom a drag starts scrolling the pages.
const EDGE: f32 = 28.0;

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

impl App {
    /// The document showing, when its text can be selected (a PDF or Word document, not turned, not editing).
    pub(super) fn text_doc(&self) -> Option<Rc<Entry>> {
        if self.turns != 0 || self.edit.is_some() || self.placeholder.is_some() {
            return None;
        }
        self.current_doc().filter(|e| matches!(e.format, crate::format::Format::Pdf | crate::format::Format::Docx | crate::format::Format::Slides))
    }

    /// The page under a window point and the point on it in page pixels (the nearest page off every page).
    fn doc_spot(&self, x: f32, y: f32) -> Option<(Rc<Entry>, usize, f32, f32)> {
        let e = self.text_doc()?;
        let (key, dest) = self.doc_sel.dest.as_ref()?;
        if key.path != e.key.path || key.stamp != e.key.stamp {
            return None;
        }
        let l = e.layout.as_ref()?;
        let s = (dest.right - dest.left) as f64 / l.width;
        if !(s > 0.0) {
            return None;
        }
        let (sx, sy) = ((x - dest.left) as f64 / s, (y - dest.top) as f64 / s);
        let dist = |r: &crate::view::Rect| {
            let dx = if sx < r.x { r.x - sx } else if sx > r.x + r.w { sx - r.x - r.w } else { 0.0 };
            let dy = if sy < r.y { r.y - sy } else if sy > r.y + r.h { sy - r.y - r.h } else { 0.0 };
            dx * dx + dy * dy
        };
        let (i, r) = l.pages.iter().enumerate().min_by(|a, b| dist(a.1).total_cmp(&dist(b.1)))?;
        Some((e.clone(), i, (sx - r.x) as f32, (sy - r.y) as f32))
    }

    pub(super) fn page_text_of(&self, key: &Key, page: usize) -> Option<&Arc<PageText>> {
        self.doc_texts.get(key, page)
    }

    /// Asks for a page's text (once).
    pub(super) fn want_page_text(&mut self, key: &Key, page: usize) {
        if self.doc_texts.ask(key, page, Instant::now()) {
            self.doc_reader.want([(key.clone(), page)]);
        }
    }

    pub(super) fn on_doc_text(&mut self) {
        let came: Vec<(Key, usize)> = self
            .doc_reader
            .take()
            .into_iter()
            .map(|(key, page, r)| {
                self.doc_texts.put(&key, page, r.ok(), Instant::now());
                (key, page)
            })
            .collect();
        // (An earlier message brought this one's page too.)
        if came.is_empty() {
            return;
        }
        if self.doc_sel.copy_waiting {
            self.copy_doc_text();
        }
        self.doc_find_refresh(&came);
        self.for_bands(|a| {
            if a.doc_sel.copy_waiting {
                a.copy_doc_text();
            }
            a.doc_find_refresh(&came);
        });
        self.invalidate();
    }

    /// A left press on the viewport: starts a selection on a document (true), unless Ctrl is held (a pan, as
    /// before) or what's showing isn't a document.
    pub(super) fn doc_select_press(&mut self, x: f32, y: f32) -> bool {
        if ctrl_down() {
            return false;
        }
        let Some((e, page, px, py)) = self.doc_spot(x, y) else { return false };
        self.want_page_text(&e.key, page);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        // Shift+click extends the selection there is.
        let from = match &self.doc_sel.sel {
            Some(s) if shift && s.key.path == e.key.path => s.from,
            _ => (page, Pos::At(px, py)),
        };
        self.doc_sel.sel = Some(Sel { key: e.key.clone(), from, to: (page, Pos::At(px, py)) });
        self.doc_sel.dragging = true;
        self.doc_sel.moved = shift;
        self.invalidate();
        true
    }

    pub(super) fn doc_select_dragging(&self) -> bool {
        self.doc_sel.dragging
    }

    /// `held`: the move says the left button is down (MK_LBUTTON).
    pub(super) fn doc_select_move(&mut self, x: f32, y: f32, held: bool) {
        if !self.doc_sel.dragging {
            return;
        }
        // The button came up somewhere this window didn't hear of (capture lost): the drag is over.
        if !held {
            self.doc_sel.dragging = false;
            return;
        }
        if (x - self.press_at.0).abs() + (y - self.press_at.1).abs() > 3.0 {
            self.doc_sel.moved = true;
        }
        // Past the viewport's top or bottom the pages scroll under the pointer.
        let vp = self.viewport();
        let push = if y < vp.top + EDGE { (vp.top + EDGE - y).min(60.0) } else if y > vp.bottom - EDGE { -(y - vp.bottom + EDGE).min(60.0) } else { 0.0 };
        if push != 0.0 {
            self.view.pan(0.0, push as f64 * 0.5);
            self.sync_page_to_view();
        }
        if let Some((e, page, px, py)) = self.doc_spot(x, y) {
            self.want_page_text(&e.key, page);
            if let Some(s) = self.doc_sel.sel.as_mut() {
                s.to = (page, Pos::At(px, py));
            }
        }
        self.invalidate();
    }

    /// The press ends: true when it was a document's (no click on the photo to act on). A click that didn't move
    /// clears the selection.
    pub(super) fn doc_select_release(&mut self) -> bool {
        if !self.doc_sel.dragging {
            return false;
        }
        self.doc_sel.dragging = false;
        if !self.doc_sel.moved {
            self.doc_sel.sel = None;
        }
        self.invalidate();
        true
    }

    /// A double-click on a word selects it; false off the text (the double-click zooms, as before).
    pub(super) fn doc_select_word(&mut self, x: f32, y: f32) -> bool {
        if ctrl_down() {
            return false;
        }
        let Some((e, page, px, py)) = self.doc_spot(x, y) else { return false };
        let Some((a, b)) = self.page_text_of(&e.key, page).and_then(|t| t.word_at(px, py)) else { return false };
        self.doc_sel.sel = Some(Sel { key: e.key.clone(), from: (page, Pos::Index(a)), to: (page, Pos::Index(b)) });
        self.doc_sel.dragging = false;
        self.invalidate();
        true
    }

    /// Ctrl+A on a document: every page.
    pub(super) fn doc_select_all(&mut self) -> bool {
        let Some(e) = self.text_doc() else { return false };
        let last = e.page_count().saturating_sub(1);
        self.doc_sel.sel = Some(Sel { key: e.key.clone(), from: (0, Pos::Index(0)), to: (last, Pos::End) });
        self.invalidate();
        true
    }

    /// Something is selected on the document showing.
    pub(super) fn doc_has_selection(&self) -> bool {
        self.doc_range().is_some_and(|((pa, a), (pb, b))| (pa, a) != (pb, b))
    }

    fn resolve(&self, key: &Key, (page, pos): (usize, Pos)) -> Option<(usize, usize)> {
        match pos {
            Pos::Index(i) => Some((page, i)),
            Pos::At(x, y) => self.page_text_of(key, page).map(|t| (page, t.caret_at(x, y))),
            Pos::End => Some((page, self.page_text_of(key, page).map_or(usize::MAX, |t| t.len()))),
        }
    }

    /// The selection on the document showing, in order: ((page, caret), (page, caret)).
    fn doc_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let e = self.text_doc()?;
        let s = self.doc_sel.sel.as_ref().filter(|s| s.key.path == e.key.path && s.key.stamp == e.key.stamp)?;
        let a = self.resolve(&s.key, s.from)?;
        let b = self.resolve(&s.key, s.to)?;
        Some(if a <= b { (a, b) } else { (b, a) })
    }

    /// Ctrl+C or the menu's Copy text: the selection's text to the clipboard (true when there was one). Pages
    /// whose text hasn't been read yet are asked for, and the copy finishes when they're in.
    pub(super) fn copy_doc_text(&mut self) -> bool {
        self.doc_sel.copy_waiting = false;
        let Some(e) = self.text_doc() else { return false };
        let Some(sel) = self.doc_sel.sel.clone().filter(|s| s.key.path == e.key.path) else { return false };
        let (p0, p1) = (sel.from.0.min(sel.to.0), sel.from.0.max(sel.to.0));
        let missing: Vec<usize> = (p0..=p1).filter(|&p| self.page_text_of(&sel.key, p).is_none()).collect();
        if !missing.is_empty() {
            for p in missing {
                self.want_page_text(&sel.key, p);
            }
            self.doc_sel.copy_waiting = true;
            return true;
        }
        let Some(((pa, a), (pb, b))) = self.doc_range() else { return false };
        let mut out = String::new();
        for p in pa..=pb {
            let Some(t) = self.page_text_of(&sel.key, p) else { continue };
            let (from, to) = (if p == pa { a } else { 0 }, if p == pb { b.min(t.len()) } else { t.len() });
            if p > pa && !out.is_empty() && !out.ends_with('\n') {
                out.push_str("\r\n");
            }
            out.push_str(&t.text(from, to));
        }
        if out.is_empty() {
            return false;
        }
        if crate::clipboard::set_text(self.hwnd, &out) {
            self.show_toast("Copied text", true);
        }
        true
    }

    /// The pointer is over text it could select (the I-beam).
    pub(super) fn doc_ibeam(&self) -> bool {
        if ctrl_down() {
            return false;
        }
        let (x, y) = self.mouse;
        self.doc_spot(x, y).is_some_and(|(e, page, px, py)| self.page_text_of(&e.key, page).is_some_and(|t| t.over_text(px, py)))
    }

    /// Called as the page strip draws: remembers where, and asks for the text of page `i` (on screen).
    pub(super) fn doc_page_drawn(&mut self, e: &Rc<Entry>, i: usize, dest: D2D_RECT_F) {
        if !matches!(e.format, crate::format::Format::Pdf | crate::format::Format::Docx | crate::format::Format::Slides) {
            return;
        }
        self.doc_sel.dest = Some((e.key.clone(), dest));
        self.want_page_text(&e.key, i);
    }

    /// The selection's highlight on page `i`, drawn at `r` (the page on screen; `scale` screen per page pixel).
    pub(super) fn draw_doc_selection(&self, g: &Gfx, e: &Rc<Entry>, i: usize, r: D2D_RECT_F, scale: f32) {
        if self.text_doc().is_none_or(|d| !Rc::ptr_eq(&d, e)) {
            return;
        }
        let Some(((pa, a), (pb, b))) = self.doc_range() else { return };
        if i < pa || i > pb {
            return;
        }
        let Some(t) = self.page_text_of(&e.key, i) else { return };
        let (from, to) = (if i == pa { a } else { 0 }, if i == pb { b } else { t.len() });
        let mut c = g.photo_rgb(HIGHLIGHT);
        c.a = HIGHLIGHT_ALPHA;
        for (l, top, rr, bb) in t.rects(from, to) {
            g.fill(D2D_RECT_F { left: r.left + l * scale, top: r.top + top * scale, right: r.left + rr * scale, bottom: r.top + bb * scale }, c);
        }
    }
}
