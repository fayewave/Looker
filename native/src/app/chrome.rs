//! Layout and drawing of the window's own chrome and content: title bar, toolbar, viewport, status row,
//! landing page. Everything is laid out from the client size each frame (immediate mode); hit-testing uses
//! the same rects.

use super::*;

/// A sort in words, for a Sort button's tooltip.
pub(super) fn sort_words(s: crate::folder::Sort) -> String {
    use crate::folder::SortField;
    let (field, order) = match (s.field, s.descending) {
        (SortField::Name, false) => ("name", "A to Z"),
        (SortField::Name, true) => ("name", "Z to A"),
        (SortField::Date, false) => ("date modified", "oldest first"),
        (SortField::Date, true) => ("date modified", "newest first"),
        (SortField::Created, false) => ("date created", "oldest first"),
        (SortField::Created, true) => ("date created", "newest first"),
        (SortField::Size, false) => ("size", "smallest first"),
        (SortField::Size, true) => ("size", "largest first"),
    };
    format!("Sorted by {field}, {order}")
}

impl App {
    pub(super) fn chrome(&self) -> bool {
        self.fullscreen.is_none()
    }

    pub(super) fn viewport(&self) -> D2D_RECT_F {
        let (w, h) = self.size_dip();
        if self.chrome() {
            // Clean view only fades the bars: their room stays, so the photo doesn't move.
            // The status row sits under the photo's column only: the cards run to the bottom.
            let top = TITLE_H;
            // Browse mode: the preview is the band under the explorer's list.
            // (Or on another side of it: `Settings::inspector_side`. Each pane's is cut out of its own.)
            let (top, h) = if self.preview_below() {
                let b = self.band();
                (b.top.max(top), b.bottom)
            } else {
                (top, h)
            };
            D2D_RECT_F { left: 0.0, top, right: w, bottom: h.max(top) }
        } else {
            D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h.max(1.0) }
        }
    }

    /// Where the content ends at the bottom: above the status row, or the window's edge in fullscreen.
    pub(super) fn content_bottom(&self) -> f32 {
        let (_, h) = self.size_dip();
        let h = if self.preview_below() { self.band().bottom } else { h };
        if self.chrome() { h - status_h() } else { h }
    }

    /// The cards and the strip follow their toggles while a photo is up, in fullscreen too, but not behind
    /// a page, during a slideshow (that is the photos alone), or for a video in fullscreen (the video alone, like a
    /// cinema).
    pub(super) fn panels_allowed(&self) -> bool {
        self.viewer.current.is_some() && !self.archive_only && !self.slideshow.running && !(self.fullscreen.is_some() && self.video_shown())
    }

    /// The panels slide to where their toggles say (a toggle, a slideshow starting or ending). A panel toggled
    /// brings the UI back from clean view.
    pub(super) fn slide_panels(&mut self) {
        self.clean_view = false;
        self.animate_panels();
    }

    /// The panels slide to where `*_shown` says now.
    pub(super) fn animate_panels(&mut self) {
        let (i, e, s) = (self.info_shown(), self.explorer_shown(), self.strip_shown());
        self.slides.info.animate(i);
        self.slides.explorer.animate(e);
        self.slides.strip.animate(s);
        self.invalidate();
    }

    /// Before each frame: any other change of panel state (launch, landing page, a page) jumps and re-lays the
    /// image out; a slide in progress re-lays it out every frame, and once more, with a sharper decode, when it
    /// lands.
    /// True while one is moving.
    fn step_slides(&mut self) -> bool {
        let (i, e, s) = (self.info_shown(), self.explorer_shown(), self.strip_shown());
        let sl = &mut self.slides;
        let mut snapped = false;
        for (slide, shown) in [(&mut sl.info, i), (&mut sl.explorer, e), (&mut sl.strip, s)] {
            if slide.shown() != shown {
                slide.snap(shown);
                snapped = true;
            }
        }
        // The status row opening out or folding (here, or in another window): no layout to redo for it.
        sl.status.animate(self.settings.status_open);
        for slide in [&mut sl.info, &mut sl.explorer, &mut sl.strip, &mut sl.status] {
            slide.step();
        }
        let status = sl.status.moving();
        sl.status.settle();
        let moving = sl.info.moving() || sl.explorer.moving() || sl.strip.moving();
        let landed = sl.info.settle() | sl.explorer.settle() | sl.strip.settle();
        // The other panes' previews' (one still sliding when the keys went to another pane).
        let others = self.dual.as_mut().is_some_and(|d| d.bands.iter_mut().fold(false, |m, b| m | b.step_slides()));
        let browse = self.browse_moving() | self.info_settling() | self.strip_settling();
        let (moving, landed) = (moving || browse, landed);
        // A snap moves the insets too: the layout done by whatever changed the state (a page closing) measured
        // the old ones.
        if moving || landed || snapped {
            self.layout_changed();
        }
        moving || status || others
    }

    /// Where the image fits and zooms: the viewport minus the floating cards.
    /// The background and the photo fill the whole window: the title bar, toolbar, strip, status row and cards
    /// float on them (not behind a page, which keeps its own surface below the toolbar).
    pub(super) fn photo_layer(&self) -> D2D_RECT_F {
        let v = self.viewport();
        let (_, wh) = self.size_dip();
        // Under the list, the band alone: the explorer covers the rest.
        if self.preview_below() {
            let b = self.band();
            return D2D_RECT_F { left: b.left, right: b.right.max(b.left), ..v };
        }
        let (top, bottom) = if self.chrome() { (0.0, wh) } else { (v.top, self.content_bottom()) };
        D2D_RECT_F { top, bottom, ..v }
    }

    /// The photo's room off the toolbar and the status row: `PREVIEW_PAD`, none in fullscreen.
    pub(super) fn preview_pad(&self) -> f32 {
        if self.chrome() { PREVIEW_PAD } else { 0.0 }
    }

    /// The photo's area: `image_area_full` less a document's page map down its left (app/pagemap.rs).
    pub(super) fn image_area(&self) -> D2D_RECT_F {
        let a = self.image_area_full();
        D2D_RECT_F { left: a.left + self.page_map_room(a.right - a.left), ..a }
    }

    /// A video up (or on its way) in a Looker View window.
    fn video_fills(&self) -> bool {
        self.view_only && self.placeholder.is_none() && self.current_path().is_some_and(|p| format::of_path(p) == format::Format::Video)
    }

    /// Text, a workbook and an archive sit straight on the page in a Looker View window, as a photo does, with no card
    /// round them. In an explorer's Inspector they keep their card.
    pub(super) fn on_page(&self) -> bool {
        self.view_only
    }

    /// Their own lines (the text's caret and encoding, what an archive holds) go in the window's status row then, and
    /// the text's menus in the toolbar. Fullscreen has neither.
    pub(super) fn on_page_rows(&self) -> bool {
        self.on_page() && self.chrome()
    }

    /// Where text, a workbook or an archive goes, in its card or on the page: the photo's area, whose sides, top and
    /// bottom are the toolbar's and the cards'. Fullscreen's runs to the screen's edges, so they keep the margin off
    /// those, and on the page keep clear of its exit button too.
    pub(super) fn sheet_area(&self) -> D2D_RECT_F {
        let a = self.image_area();
        let (l, r) = self.side_room();
        let card = D2D_RECT_F { left: a.left + l, top: a.top, right: a.right - r, bottom: a.bottom - if self.chrome() { 0.0 } else { explorer::MARGIN } };
        if !self.on_page() || self.chrome() || card.right - card.left < 600.0 {
            return card;
        }
        D2D_RECT_F { left: card.left + 48.0, top: card.top + 16.0, right: card.right - 48.0, ..card }
    }

    /// What's left of the cards' margin between the photo's area and the window's edges: none but in fullscreen.
    pub(super) fn side_room(&self) -> (f32, f32) {
        let (v, a) = (self.viewport(), self.image_area_full());
        ((explorer::MARGIN - (a.left - v.left)).max(0.0), (explorer::MARGIN - (v.right - a.right)).max(0.0))
    }

    pub(super) fn image_area_full(&self) -> D2D_RECT_F {
        let v = self.viewport();
        // A video in a Looker View window has the whole room between the title bar and the status row, the
        // toolbar's buttons floating on it: its controls are on the picture.
        let filled = self.chrome() && self.video_fills();
        // Off the toolbar, and off the status row or the strip, by the cards' margin: the same 12 all round as
        // between the photo and a card (it touched the toolbar's buttons). Fullscreen has neither.
        let pad = if filled { 0.0 } else { self.preview_pad() };
        // And off the window's edges where no card is beside it: everything keeps to the toolbar's two ends.
        let left = v.left + self.left_inset().max(pad);
        let bar = if self.chrome() && !filled { TOOLBAR_H } else { 0.0 };
        let top = (v.top + bar + pad).min(v.bottom - 1.0);
        // The strip sits under the photo's column only: the cards run down past it.
        let status = if self.chrome() { status_h() } else { 0.0 };
        // Down to the status row, whose text keeps its own distance, as the cards beside it go (`cards_bottom`); the margin
        // is off the strip.
        let bottom = (v.bottom - status - self.bottom_inset() - pad.min(self.bottom_inset())).max(top + 1.0);
        // An Inspector at the window's right edge keeps it there too, as beside another pane (the photo
        // jumped to the edge as a dropped tab's pane settled there). The info card brings its own margins.
        let right = if self.preview_below() {
            let edge = if self.band_right_gap() <= 0.0 { pad * (1.0 - self.slides.info.value()).clamp(0.0, 1.0) } else { 0.0 };
            self.right_inset() + edge
        } else {
            self.right_inset().max(pad)
        };
        D2D_RECT_F { left, top, right: (v.right - right).max(left + 1.0), bottom }
    }

    pub(super) fn caption_rect(&self, c: Caption) -> D2D_RECT_F {
        let (w, _) = self.size_dip();
        let i = match c {
            Caption::Close => 1.0,
            // (A zip or unzip's window has one size: no maximize button.)
            Caption::Min if self.job.is_some() => 2.0,
            Caption::Max => 2.0,
            Caption::Min => 3.0,
        };
        rect(w - CAPTION_W * i, 0.0, CAPTION_W, TITLE_H)
    }

    /// The preview's top: under the title bar's row, or browse mode's band under the list.
    pub(super) fn preview_top(&self) -> f32 {
        if self.preview_below() { self.band().top } else { TITLE_H }
    }

    /// The preview under the list while it slides open or shut: its band, which what's drawn on it is kept inside
    /// (with another pane below, the buttons ran down over that pane's tabs). None at rest.
    fn band_clip(&self) -> Option<D2D_RECT_F> {
        if !self.preview_below() || self.preview_gone() <= 0.0 {
            return None;
        }
        let b = self.band();
        Some(rect(b.left, b.top, (b.right - b.left).max(0.0), (b.bottom - b.top).max(0.0)))
    }

    /// How much of the toolbar shows as that band slides: gone before the band is too low to hold it.
    fn toolbar_k(&self) -> f32 {
        // Beside the list: once most of its width is out (its buttons are the ones it ends with: `tool_rects`).
        if self.inspector_side().beside() && self.preview_below() {
            return 1.0 - (self.band_to_come() / (0.3 * self.band_size()).max(1.0)).clamp(0.0, 1.0);
        }
        self.band_clip().map_or(1.0, |b| ((b.bottom - b.top - (TOOLBAR_GAP + BUTTON_H + 8.0)) / 60.0).clamp(0.0, 1.0))
    }

    /// The width still to slide out while the Inspector opens beside the list.
    fn band_to_come(&self) -> f32 {
        if !self.preview_below() || !self.inspector_side().beside() {
            return 0.0;
        }
        let b = self.band();
        (self.band_size() - (b.right - b.left)).max(0.0)
    }

    /// The toolbar's buttons' top edge: inside the preview, the cards' margin under its top.
    pub(super) fn toolbar_y(&self) -> f32 {
        self.preview_top() + TOOLBAR_GAP
    }

    /// The photo's column: between the explorer card and the info card (moving with them as they slide or are
    /// resized), a card's margin off each and off the window's edges. The file's name, the strip's pills and the
    /// status row run across it.
    pub(super) fn column_span(&self) -> (f32, f32) {
        let (w, _) = self.size_dip();
        let left = self.left_inset().max(SIDE_PAD);
        let right = (w - self.right_inset().max(SIDE_PAD)).max(left);
        (left, right)
    }

    /// The status row's span: the photo's column; in a Looker View window the whole window, under the file list and
    /// the info card, as the toolbar runs over them (`cards_bottom`).
    pub(super) fn status_span(&self) -> (f32, f32) {
        if self.view_only && self.chrome() {
            let (w, _) = self.size_dip();
            return (SIDE_PAD, (w - SIDE_PAD).max(SIDE_PAD));
        }
        self.column_span()
    }

    /// Where the cards beside the photo end (the file list, the info card): a margin over the viewport's bottom, or
    /// in a Looker View window the status row's top, the row running under them.
    pub(super) fn cards_bottom(&self) -> f32 {
        let v = self.viewport();
        let gap = if self.view_only && self.chrome() { status_h().max(explorer::MARGIN) } else { explorer::MARGIN };
        v.bottom - gap
    }

    /// The toolbar's span: the photo's column; in a Looker View window the whole window, as the Store's Looker
    /// has it, the cards under it (`cards_top`).
    pub(super) fn toolbar_span(&self) -> (f32, f32) {
        let (w, _) = self.size_dip();
        // Lined up with the file list's and the info card's outer edges (it sat 4 DIPs in).
        if self.view_only {
            return (explorer::MARGIN, (w - explorer::MARGIN).max(explorer::MARGIN));
        }
        // The preview under the list: across its band, the info card under it, as in Looker View
        // (the card opening pushed the buttons aside).
        if self.preview_below() {
            let left = self.left_inset().max(SIDE_PAD);
            let gap = self.band_right_gap();
            return (left, (w - if gap < 0.0 { gap + SIDE_PAD } else { gap.max(SIDE_PAD) }).max(left));
        }
        self.column_span()
    }

    /// Where the cards beside the photo start (a margin under this): the viewport's top, or under the toolbar
    /// running across a Looker View window or the explorer's preview band.
    pub(super) fn cards_top(&self) -> f32 {
        let top = self.viewport().top;
        if (self.view_only || self.preview_below()) && self.chrome() { top + TOOLBAR_H } else { top }
    }

    /// The toolbar's groups; buttons of one group sit `BAR_GAP` apart, or touch when the group is joined into
    /// one box (`joined`).
    pub(super) fn tool_group(t: Tool) -> u8 {
        match t {
            Tool::Home => 0,
            Tool::Previous | Tool::Next => 1,
            Tool::ZoomOut | Tool::Zoom | Tool::Fit | Tool::ZoomIn => 2,
            Tool::PagePrevious | Tool::Page | Tool::PageNext => 5,
            Tool::Rotate | Tool::Edit | Tool::Delete | Tool::More => 3,
            Tool::SaveRotation => 4,
            Tool::Sort => 10,
            // A capsule of its own beside Sort (they're separate things).
            Tool::Filter => 9,
            Tool::Explorer | Tool::Strip | Tool::Info => 11,
            Tool::Fullscreen | Tool::ClosePreview | Tool::Settings => 12,
        }
    }

    /// Every group is one capsule of bare buttons (the controls audit), but Save, a primary
    /// button of its own.
    pub(super) fn tool_joined(t: Tool) -> bool {
        Self::tool_group(t) != 4
    }

    pub(super) fn tool_rects(&self) -> Vec<(Tool, u16, D2D_RECT_F)> {
        // (An archive window has tools of its own: app/archive/window.rs.)
        if self.archive_only {
            return Vec::new();
        }
        // A narrow window gives up room in this order (each has a key, the wheel, a double-click or the ⋯ menu):
        // zoom's − and +, Fullscreen, Rotate, Sort's label, the zoom level, Delete.
        #[derive(Clone, Copy)]
        enum Give {
            Drop(&'static [Tool]),
            SortLabel,
        }
        // The photo's column can be narrow beside both cards: then Edit, Home and Previous/Next go too.
        const GIVE: [Give; 12] = [
            Give::Drop(&[Tool::ZoomOut, Tool::ZoomIn]),
            Give::Drop(&[Tool::PagePrevious, Tool::PageNext]),
            Give::Drop(&[Tool::Fullscreen]),
            Give::Drop(&[Tool::Rotate]),
            Give::SortLabel,
            Give::Drop(&[Tool::Zoom]),
            Give::Drop(&[Tool::Delete]),
            Give::Drop(&[Tool::Edit]),
            Give::Drop(&[Tool::Home]),
            Give::Drop(&[Tool::Previous, Tool::Next]),
            // A document of thousands of pages in the narrowest Inspector (the strip is in the ⋯ menu).
            Give::Drop(&[Tool::Strip]),
            Give::Drop(&[Tool::Page]),
        ];
        // A capsule's padding counts as part of the gap round it.
        let pad = |t: Tool| if Self::tool_joined(t) { CAPSULE_PAD } else { 0.0 };
        let gap = |a: Tool, b: Tool| {
            if Self::tool_group(a) != Self::tool_group(b) {
                BAR_APART + pad(a) + pad(b)
            } else if Self::tool_joined(a) {
                CAPSULE_GAP
            } else {
                BAR_GAP
            }
        };
        // The page count's segment fits "12 / 34": wider for documents of hundreds or thousands of pages.
        let digits = self.page_count().max(1).to_string().len() as f32;
        let page_w = (32.0 + 16.0 * digits).max(ZOOM_W);
        let drop = [(Tool::Sort, self.drop_w(Tool::Sort, true), self.drop_w(Tool::Sort, false)), (Tool::Filter, self.drop_w(Tool::Filter, true), self.drop_w(Tool::Filter, false))];
        let width = |t: Tool, given: &[Give]| match t {
            Tool::Sort | Tool::Filter => {
                let &(_, wide_w, narrow_w) = drop.iter().find(|d| d.0 == t).unwrap_or(&drop[0]);
                if given.iter().any(|g| matches!(g, Give::SortLabel)) { narrow_w } else { wide_w }
            }
            Tool::SaveRotation => SAVE_W,
            Tool::Zoom => ZOOM_W,
            Tool::Page => page_w,
            _ => BUTTON_W,
        };
        let run = |tools: &[Tool], given: &[Give]| {
            let mut w = tools.first().map_or(0.0, |&t| pad(t)) + tools.last().map_or(0.0, |&t| pad(t));
            for (i, &t) in tools.iter().enumerate() {
                if i > 0 {
                    w += gap(tools[i - 1], t);
                }
                w += width(t, given);
            }
            w
        };
        let dropped = |t: Tool, given: &[Give]| given.iter().any(|g| matches!(g, Give::Drop(d) if d.contains(&t)));
        let left_of = |given: &[Give]| {
            let mut v: Vec<Tool> = LEFT_TOOLS.iter().map(|&(t, _)| t).filter(|&t| !dropped(t, given) && self.tool_applies(t) && (t != Tool::Home || self.view_only)).collect();
            if self.turns != 0 {
                v.push(Tool::SaveRotation);
            }
            v
        };
        // No Sort while the explorer is open: its columns sort. It's the right group's first, so
        // nothing else moves. Looker View keeps it, beside its Filter.
        let explorer = self.explorer_shown() && !self.view_only;
        let right_of = |given: &[Give]| -> Vec<Tool> {
            // Close preview only while browsing, where the explorer can take the window.
            RIGHT_TOOLS
                .iter()
                .map(|&(t, _)| t)
                // No explorer toggle in the preview under the list: the explorer is the window there.
                .filter(|&t| !dropped(t, given) && !(explorer && t == Tool::Sort) && (t != Tool::ClosePreview || self.browsing()) && !(t == Tool::Explorer && self.preview_below()) && (!matches!(t, Tool::Settings | Tool::Filter) || self.view_only))
                .collect()
        };
        let (span_l, span_r) = self.toolbar_span();
        let room = span_r - span_l - 16.0 + self.band_to_come();
        let total = |n: usize| run(&left_of(&GIVE[..n]), &GIVE[..n]) + run(&right_of(&GIVE[..n]), &GIVE[..n]);
        // The text editor's menus between the two sides, while that costs no more than Sort's label (else they're a row
        // of their own over the text).
        let menus = if self.on_page_rows() && self.text_shown() { self.text_menus_w() + 2.0 * BAR_APART } else { 0.0 };
        let room = if total(5) + menus <= room { room - menus } else { room };
        let mut n = 0;
        while n < GIVE.len() && total(n) > room {
            n += 1;
        }
        let given = &GIVE[..n];
        let y = self.toolbar_y();
        let glyph = |t: Tool| LEFT_TOOLS.iter().chain(RIGHT_TOOLS).find(|(x, _)| *x == t).map_or(0, |&(_, g)| g);
        let mut out = Vec::new();
        let lefts = left_of(given);
        let mut x = span_l + lefts.first().map_or(0.0, |&t| pad(t));
        let mut prev: Option<Tool> = None;
        for t in lefts {
            if let Some(p) = prev {
                x += gap(p, t);
            }
            out.push((t, glyph(t), rect(x, y, width(t, given), BUTTON_H)));
            x += width(t, given);
            prev = Some(t);
        }
        let rights = right_of(given);
        let mut x = span_r - rights.last().map_or(0.0, |&t| pad(t));
        let mut prev: Option<Tool> = None;
        for t in rights.into_iter().rev() {
            if let Some(p) = prev {
                x -= gap(t, p);
            }
            x -= width(t, given);
            out.push((t, glyph(t), rect(x, y, width(t, given), BUTTON_H)));
            prev = Some(t);
        }
        out
    }

    fn text_menus_w(&self) -> f32 {
        self.text_menu_w.iter().sum::<f32>() + 2.0 * super::texttabs::MENU_GAP
    }

    /// The room between the toolbar's two sides, where the text editor's menus go in a Looker View window. None when
    /// they don't fit, or aren't there.
    pub(super) fn text_menus_at(&self) -> Option<D2D_RECT_F> {
        if !self.on_page_rows() || !self.text_shown() {
            return None;
        }
        let (mut left, mut right) = (self.toolbar_span().0, self.toolbar_span().1);
        for (t, _, r) in self.tool_rects() {
            if LEFT_TOOLS.iter().any(|&(l, _)| l == t) || t == Tool::SaveRotation {
                left = left.max(r.right + CAPSULE_PAD);
            } else {
                right = right.min(r.left - CAPSULE_PAD);
            }
        }
        let at = D2D_RECT_F { left: left + BAR_APART, top: self.toolbar_y(), right: right - BAR_APART, bottom: self.toolbar_y() + BUTTON_H };
        (at.right - at.left >= self.text_menus_w() - 0.5).then_some(at)
    }

    /// Whether a toolbar button means anything for the file showing: one that doesn't is left off the bar, not
    /// greyed (Rotate and Edit on a video). What only isn't ready yet (a decode, a save) is still
    /// greyed by `tool_enabled`; an animation or a multi-page file shows as one once decoded.
    pub(super) fn tool_applies(&self, t: Tool) -> bool {
        use format::Format as F;
        // A file Looker can't open covers the photo: nothing to turn, edit or zoom.
        let cover = self.placeholder.is_some();
        // Before it has loaded, what its name says it is (the zoom and page buttons came up for a moment
        // as the Inspector opened on an archive).
        let (format, pages, frames) = match (self.viewer.current_entry(), self.viewer.current.as_ref()) {
            (Some(e), _) => (e.format, e.pages, e.frames.borrow().len()),
            (None, Some((p, _))) => (format::of_path(p), 0, 0),
            // An Inspector with nothing in it.
            (None, None) if !self.view_only => return !matches!(t, Tool::Rotate | Tool::Edit | Tool::ZoomOut | Tool::Zoom | Tool::ZoomIn | Tool::Fit | Tool::PagePrevious | Tool::Page | Tool::PageNext),
            (None, None) => return true,
        };
        let picture = !cover && super::edit::editable_kind(format) && pages == 0;
        match t {
            Tool::Rotate => picture,
            Tool::Edit => picture && frames <= 1,
            Tool::ZoomOut | Tool::Zoom | Tool::ZoomIn | Tool::Fit => !cover && !matches!(format, F::Audio | F::Text | F::Sheet | F::Archive),
            Tool::PagePrevious | Tool::Page | Tool::PageNext => !cover && self.page_count() > 1,
            _ => true,
        }
    }

    /// A toolbar button that's on: a panel's while it shows, a drop-down's while its menu is open, Filter while a
    /// filter narrows what's shown (so it's never forgotten).
    fn tool_on(&self, t: Tool) -> bool {
        match t {
            Tool::Info => self.info_shown(),
            Tool::Strip => self.strip_shown(),
            Tool::Explorer => self.explorer_shown(),
            Tool::Sort => matches!(self.menu, Some((menus::MenuKind::Sort, _))),
            Tool::Filter => self.viewer_filtered() || matches!(self.menu, Some((menus::MenuKind::FilterMenu, _))),
            Tool::More => matches!(self.menu, Some((menus::MenuKind::More, _))),
            _ => false,
        }
    }

    pub(super) fn tool_enabled(&self, t: Tool) -> bool {
        let has = self.viewer.current.is_some();
        match t {
            Tool::ClosePreview | Tool::Settings => true,
            // Not from the text editor, whose tabs close themselves (the last one goes home).
            Tool::Home => has && !self.text_shown(),
            Tool::Previous | Tool::Next => has && self.viewer.image_count() > 1,
            Tool::Sort | Tool::Filter | Tool::Delete | Tool::More => has,
            Tool::Rotate => has && self.can_rotate(),
            Tool::Edit => has && self.can_edit(),
            // Nothing to zoom while a file Looker can't open covers the photo.
            Tool::ZoomIn | Tool::ZoomOut | Tool::Fit | Tool::Zoom => has && self.placeholder.is_none(),
            Tool::PagePrevious => has && self.pdf_page > 0,
            Tool::PageNext => has && self.pdf_page + 1 < self.page_count(),
            Tool::Page => has,
            Tool::SaveRotation => self.rotating.is_none(),
            // A folder's details are all on its own page, and it has no thumbnails.
            Tool::Info | Tool::Strip => has && !self.folder_inspected(),
            Tool::Explorer => has || self.home_explorer(),
            _ => has,
        }
    }

    /// A tooltip for anything: the static ones below, or a thumbnail's file name.
    pub(super) fn tooltip_for(&mut self, h: Hit) -> Option<String> {
        match h {
            Hit::StripCell(i) => self.strip_tooltip(i),
            Hit::RecentRow(i) => self.recent_path(i).map(|p| p.to_string_lossy().into_owned()),
            Hit::InfoRow(i) if self.info_row_field(i).is_some() => Some("Click to copy, double-click to edit".to_string()),
            Hit::Tool(Tool::Sort) => Some(self.sort_tooltip()),
            Hit::Tool(Tool::Filter) => Some(if self.viewer_filtered() {
                format!("Filtered: {}", self.explorer.filter.edit.text().trim())
            } else {
                "Filter by type, size or date modified".to_string()
            }),
            Hit::StatusMore => Some(if self.settings.status_open { "Show fewer details" } else { "Show more details" }.to_string()),
            Hit::Tool(Tool::Zoom) if self.model_active() => Some("Drag left or right to zoom, click to reset the view".to_string()),
            Hit::ExplorerRow(_)
            | Hit::Crumb(_)
            | Hit::CrumbMore
            | Hit::ExplorerBack
            | Hit::ExplorerForward
            | Hit::ExplorerUp
            | Hit::ExplorerRefresh
            | Hit::ExplorerHistory
            | Hit::ExplorerLayout
            | Hit::ExplorerSort
            | Hit::ExplorerPreview
            | Hit::InspectorSide
            | Hit::ExplorerCommand(_)
            | Hit::Tab(_)
            | Hit::RailIcon(_)
            | Hit::SideRow(_) => self.explorer_tooltip(h),
            Hit::ArchiveTool(0) => Some(format!("{} to a new folder beside the archive", self.archive_tool_name(0))),
            Hit::ArchiveTool(super::archive::ADD) if self.archive_drop_refused().is_some() => self.archive_drop_refused().map(|why| super::archive::refusal(&why)),
            Hit::ArchiveTool(i) => Some(self.archive_tool_name(i).to_string()).filter(|_| self.archive_tool_bare(i)),
            Hit::ArchiveBack if self.archive_only => Some(crate::keys::tip("Back", Cmd::Back)),
            Hit::ArchiveForward if self.archive_only => Some(crate::keys::tip("Forward", Cmd::Forward)),
            Hit::ArchiveUp if self.archive_only => Some(crate::keys::tip("Up a folder", Cmd::Up)),
            Hit::ArchiveRefresh => Some(crate::keys::tip("Refresh", Cmd::Refresh)),
            Hit::ArchiveHistory => Some("Recent folders".into()),
            Hit::PresetAct(list, a) => Self::preset_tooltip(list, a).map(String::from),
            Hit::StyleColour(_) | Hit::StyleStep(..) => Self::style_tooltip(h).map(String::from),
            Hit::KeyBox(..) | Hit::KeyOff(..) | Hit::KeyReset(_) => Self::keybind_tooltip(h),
            Hit::FileTypeBack(_) | Hit::FileTypeRemove(_) => self.filetypes_tooltip(h),
            Hit::Revert(w) => Some(self.revert_words(w)),
            Hit::VideoFullscreen => Some(accel(Cmd::Fullscreen).map_or("Fullscreen (double-click)".into(), |k| format!("Fullscreen ({k}, double-click)"))),
            Hit::VideoVolume => {
                let keys: String = [Cmd::VolumeUp, Cmd::VolumeDown].into_iter().filter_map(accel).map(|k| format!("{k} ")).collect();
                Some(if keys.is_empty() { "Volume (wheel)".into() } else { format!("Volume ({}, wheel)", keys.trim_end()) })
            }
            _ => Self::tooltip_text(h).map(|t| Self::tooltip_cmd(h).map_or_else(|| t.to_string(), |c| crate::keys::tip(t, c))),
        }
    }

    /// The command a control stands for: its tooltip ends with that key (keys.rs).
    fn tooltip_cmd(h: Hit) -> Option<Cmd> {
        Some(match h {
            Hit::Tool(Tool::Previous) => Cmd::PrevFile,
            Hit::Tool(Tool::Next) => Cmd::NextFile,
            Hit::Tool(Tool::ZoomOut) => Cmd::ZoomOut,
            Hit::Tool(Tool::Fit) => Cmd::Fit,
            Hit::Tool(Tool::ZoomIn) => Cmd::ZoomIn,
            Hit::Tool(Tool::Fullscreen) => Cmd::Fullscreen,
            Hit::Tool(Tool::Settings) => Cmd::Settings,
            Hit::SideSettings => Cmd::Settings,
            Hit::Tool(Tool::Rotate) => Cmd::RotateRight,
            Hit::Tool(Tool::Edit) => Cmd::Edit,
            Hit::EditUndo => Cmd::Undo,
            Hit::EditRedo => Cmd::Redo,
            Hit::EditBefore => Cmd::EditBefore,
            Hit::EditCopy => Cmd::EditCopy,
            Hit::EditPaste => Cmd::EditPaste,
            Hit::Tool(Tool::Delete) => Cmd::Delete,
            Hit::Tool(Tool::SaveRotation) => Cmd::Save,
            Hit::Tool(Tool::Explorer) => Cmd::Explorer,
            Hit::Tool(Tool::Strip) => Cmd::Strip,
            Hit::Tool(Tool::Info) => Cmd::Info,
            Hit::Tool(Tool::ClosePreview) => Cmd::Preview,
            Hit::InfoSave => Cmd::Save,
            Hit::VideoPlay => Cmd::PlayPause,
            Hit::TextButton(0) => Cmd::FindPrev,
            Hit::TextButton(1) => Cmd::FindNext,
            Hit::TextButton(7) => Cmd::Replace,
            Hit::VideoMute => Cmd::Mute,
            Hit::VideoPrevChapter => Cmd::PrevChapter,
            Hit::VideoNextChapter => Cmd::NextChapter,
            Hit::VideoSubs => Cmd::NextSubtitles,
            _ => return None,
        })
    }

    /// Tooltip text, as in MainWindow.xaml.
    pub(super) fn tooltip_text(h: Hit) -> Option<&'static str> {
        Some(match h {
            Hit::Tool(Tool::Previous) => "Previous",
            Hit::Tool(Tool::Next) => "Next",
            Hit::Tool(Tool::ZoomOut) => "Zoom out",
            Hit::Tool(Tool::Fit) => "Fit to window",
            Hit::Tool(Tool::Zoom) => "Drag left or right to zoom, click for fit or 100 %",
            Hit::Tool(Tool::ZoomIn) => "Zoom in",
            Hit::Tool(Tool::PagePrevious) => "Previous page (Page Up)",
            Hit::Tool(Tool::PageNext) => "Next page (Page Down)",
            Hit::Tool(Tool::Page) => "Go to page: click and type its number",
            Hit::ArchiveWindow => "Open in Looker Archive Viewer",
            Hit::DocFindButton(0) => "Previous match (Shift+Enter)",
            Hit::DocFindButton(1) => "Next match (Enter)",
            Hit::DocFindButton(_) => "Close (Esc)",
            Hit::Tool(Tool::More) => "More",
            Hit::Tool(Tool::Fullscreen) => "Fullscreen",
            Hit::Tool(Tool::Settings) => "Settings",
            Hit::Tool(Tool::Rotate) => "Rotate right",
            Hit::Tool(Tool::Edit) => "Edit: crop, straighten, light and colour",
            Hit::RowSize(_) => "Refresh size",
            Hit::EditUndo => "Undo",
            Hit::EditRedo => "Redo",
            Hit::EditBefore => "Hold to see the photo before",
            Hit::EditCopy => "Copy edits: the light and colour",
            Hit::EditPaste => "Paste edits",
            Hit::Tool(Tool::Delete) => "Delete",
            Hit::Tool(Tool::Sort) => "Sort",
            Hit::Tool(Tool::SaveRotation) => "Save the rotation to the file",
            Hit::Tool(Tool::Explorer) => "File explorer",
            Hit::Tool(Tool::Home) => "Home",
            Hit::DefaultHintClose => "Don't show this again",
            Hit::Tool(Tool::Strip) => "Thumbnails",
            Hit::Tool(Tool::Info) => "Info panel",
            Hit::Tool(Tool::ClosePreview) => "Close the Inspector",
            Hit::TitleLogo => "Looker",
            Hit::SideSettings => "Settings",
            Hit::Reveal => "Show this file in File Explorer",
            Hit::InfoPath => "Show in File Explorer",
            Hit::InfoRow(_) => "Click to copy",
            Hit::InfoEdit(_) => "Edit",
            Hit::InfoSave => "Save the changes into the files",
            Hit::InfoDiscard => "Throw away every unsaved change",
            Hit::InfoAdd => "Add a field this photo doesn't have yet",
            Hit::InfoHistogram => "Histogram (click to fold or open)",
            Hit::InfoStar(_) => "Set the rating (the same star again clears it)",
            Hit::VideoPlay => "Play or pause",
            Hit::VideoStop => "Stop",
            Hit::TextButton(0) => "Previous result",
            Hit::TextButton(1) => "Next result",
            Hit::TextButton(2) => "Close (Esc)",
            Hit::TextButton(3) => "Match case",
            Hit::TextButton(4) => "Wrap around",
            Hit::TextButton(7) => "Replace",
            Hit::TextFoot(0) => "Encoding",
            Hit::TextFoot(1) => "Line endings",
            Hit::TextFoot(3) => "Go to the next problem",
            Hit::VideoMute => "Mute",
            Hit::VideoVolume => "Volume (scroll to change it)",
            Hit::VideoSettings => "Settings",
            Hit::VideoPrevChapter => "Previous chapter",
            Hit::VideoNextChapter => "Next chapter",
            Hit::VideoLoop => "Loop",
            Hit::VideoSpeed => "Speed",
            Hit::VideoSubs => "Subtitles",
            Hit::VideoTime => "Timecode or frames",
            Hit::VideoFullscreen => "Fullscreen",
            Hit::MotionBadge => "Live Photo: play it as a video, or back to the photo",
            _ => return None,
        })
    }

    /// The status row's parts in order.
    pub(super) fn status_parts(&self) -> Vec<StatusPart> {
        if let Some(s) = self.placeholder_status() {
            return vec![StatusPart::main(0, s)];
        }
        let Some(path) = self.current_path() else { return Vec::new() };
        let mut parts = Vec::new();
        let cached = self.viewer.current_entry();
        // An archive on the page: what its card's foot says.
        if self.on_page() && self.archive_shown() {
            if let Some(name) = format::display_name(format::Format::Archive, Some(path)).filter(|_| self.archive_only) {
                parts.push(StatusPart::main(0, name));
            }
            if let Some(i) = self.info.as_ref().filter(|i| i.size > 0) {
                parts.push(StatusPart::main(3, format_bytes(i.size)));
            }
            parts.extend(self.archive_status().into_iter().map(|(give, s)| StatusPart::main(give, s)));
            if let Some(i) = &self.info {
                parts.push(StatusPart::more(6, format!("Modified {}", format_time(i.modified))));
            }
            return parts;
        }
        if let Some(c) = cached {
            if let Some(name) = format::display_name(c.format, Some(path)) {
                parts.push(StatusPart::main(0, name));
            }
            // A text file: its lines and characters (the still is only its thumbnail).
            if c.format == format::Format::Text {
                if let Some((lines, chars)) = self.text_facts() {
                    parts.push(StatusPart::main(1, format!("{lines} lines")));
                    parts.push(StatusPart::more(4, format!("{chars} characters")));
                }
                if let Some(i) = &self.info {
                    parts.push(StatusPart::main(3, format_bytes(i.size)));
                    parts.push(StatusPart::more(6, format!("Modified {}", format_time(i.modified))));
                }
                return parts;
            }
            // A workbook: its sheets (the still is only its thumbnail).
            if c.format == format::Format::Sheet {
                if let Some(s) = self.sheet_status() {
                    parts.push(StatusPart::main(1, s));
                }
                if let Some(i) = &self.info {
                    parts.push(StatusPart::main(3, format_bytes(i.size)));
                    parts.push(StatusPart::more(6, format!("Modified {}", format_time(i.modified))));
                }
                return parts;
            }
            // A model has triangles, not pixels (and the still's zoom means nothing).
            if c.format == format::Format::Model {
                if let Some(s) = self.model_status() {
                    parts.push(StatusPart::main(1, s));
                }
                if let Some(i) = &self.info {
                    parts.push(StatusPart::main(3, format_bytes(i.size)));
                    parts.push(StatusPart::more(6, format!("Modified {}", format_time(i.modified))));
                }
                return parts;
            }
            if c.pages > 0 {
                let unit = if c.format == format::Format::Slides { "slide" } else { "page" };
                parts.push(StatusPart::main(4, if c.pages == 1 { format!("1 {unit}") } else { format!("{} {unit}s", c.pages) }));
            }
            let (w, h) = self.current_dims().unwrap_or((c.native_w, c.native_h));
            // An audio file: its format and length (its cover's size means nothing here); an archive: how many files
            // (its thumbnail is a picture inside).
            if c.format == format::Format::Archive {
                if let Some((files, _)) = self.archive_facts() {
                    parts.push(StatusPart::main(1, format!("{files} file{}", if files == 1 { "" } else { "s" })));
                }
            } else if c.format != format::Format::Audio {
                // A document's page size matters less than how many pages it has.
                parts.push(StatusPart { give: 1, main: c.pages == 0, text: format!("{w} × {h}") });
            }
            // A video: its frame rate, codec, HDR, length and bit rate instead of megapixels.
            if matches!(c.format, format::Format::Video | format::Format::Audio) {
                // A sound file's length stands where a picture's resolution does.
                let audio = c.format == format::Format::Audio;
                parts.extend(self.video_status().into_iter().map(|(give, text)| StatusPart { give, main: audio && give == 2, text }));
            } else if let Some(e) = self.current_exif() {
                // A photo: the camera and its exposure, when the file says.
                if let Some(s) = crate::metadata::exposure_label(e) {
                    parts.push(StatusPart::more(4, s));
                }
                if let Some(s) = crate::metadata::camera_label(e) {
                    parts.push(StatusPart::more(5, s));
                }
            }
            if c.pages == 0 && !matches!(c.format, format::Format::Video | format::Format::Audio | format::Format::Archive) {
                // a page's 96-dpi size is not a pixel count
                parts.push(StatusPart::more(5, format!("{:.1} MP", c.native_w as f64 * c.native_h as f64 / 1_000_000.0)));
            }
        }
        if let Some(i) = &self.info {
            if i.size > 0 {
                parts.push(StatusPart::main(3, format_bytes(i.size)));
            }
        }
        if let Some(t) = cached.and_then(|c| c.taken) {
            parts.push(StatusPart::more(6, format!("Taken {}", format_time(t))));
        } else if let Some(i) = &self.info {
            parts.push(StatusPart::more(6, format!("Modified {}", format_time(i.modified))));
        }
        parts
    }

    /// The "3 / 61" at the right of the status row.
    pub(super) fn status_rank(&self) -> Option<String> {
        if let Some((r, n)) = self.strip_filtered_rank() {
            return Some(format!("{} / {}", r + 1, n));
        }
        let rank = match (&self.viewer.listing, &self.placeholder, self.viewer.index) {
            (Some(l), Some(p), _) => l.rank_of(&p.path).map(|r| (r, l.total_files)),
            (Some(l), None, Some(i)) => Some((l.rank[i], l.total_files)),
            _ => None,
        };
        rank.map(|(r, n)| format!("{} / {}", r + 1, n))
    }

    /// The status row as it fits beside the counter. A narrow window drops parts (the date first, the format last),
    /// then the "Reveal in Explorer…" link. The details a folded row leaves out come after the ones it keeps, with a
    /// chevron that opens and folds them; none when there's nothing more to show, or no room.
    fn status_row(&self, g: &Gfx) -> StatusRow {
        let (span_l, span_r) = self.status_span();
        let parts = self.status_parts();
        let rank = self.status_rank();
        // (An archive window's tools have it.)
        let can_link = self.viewer.current.is_some() && !self.archive_only;
        // As last frame's, the same fit (it measured up to ~40 strings a frame to find it).
        let key = StatusKey { parts, rank, span: (span_r - span_l).to_bits(), text: gfx::ts().to_bits(), dpi: g.dpi.to_bits(), can_link };
        if let Some((k, row)) = self.status_fit.borrow().as_ref() {
            if *k == key {
                return row.clone();
            }
        }
        let row = self.fit_status_row(g, &key, span_r - span_l);
        *self.status_fit.borrow_mut() = Some((key, row.clone()));
        row
    }

    fn fit_status_row(&self, g: &Gfx, key: &StatusKey, span: f32) -> StatusRow {
        let width = |s: &str| g.measure_tabular(&wide(s), &g.fonts.caption);
        let counter = key.rank.as_ref().map_or(0.0, |s| width(s) + 24.0);
        let room = (span - counter).max(0.0);
        let (main, more): (Vec<_>, Vec<_>) = key.parts.iter().cloned().partition(|p| p.main);
        let can_link = key.can_link;
        let lw = width(STATUS_LINK);
        // Every detail goes before any of the parts a folded row shows.
        let keep = |below: u8| -> StatusRow {
            let main: Vec<&str> = main.iter().filter(|p| p.give < below).map(|p| p.text.as_str()).collect();
            let main = main.join(STATUS_SEP);
            let more = more.iter().filter(|p| p.give + STATUS_MORE_GIVE < below).map(|p| {
                let text = format!("{STATUS_SEP}{}", p.text);
                let w = width(&text).ceil();
                (text, w)
            });
            StatusRow { main_w: width(&main).ceil(), main, more: more.collect(), link: None }
        };
        for link in [true, false] {
            if link && !can_link {
                continue;
            }
            for below in (1..=STATUS_MORE_GIVE + 8).rev() {
                let mut row = keep(below);
                // A little wider than its measured text: exactly as wide, rounding cut its last letter off.
                row.link = link.then_some(lw + 4.0);
                if row.link_x(1.0) + row.link.unwrap_or(0.0) <= room {
                    return row;
                }
            }
        }
        keep(1) // trimmed with an ellipsis
    }

    /// The status row's chevron, or its text: opens the row out to every detail, or folds it, for every window and the next
    /// launch.
    pub(super) fn toggle_status_details(&mut self) {
        self.settings.status_open = !self.settings.status_open;
        settings::save(&self.settings);
        self.hide_tooltip();
        self.invalidate();
    }

    /// What is under a point, from the regions the last frame drew.
    pub(super) fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.at(x, y)
    }

    // --- Drawing ------------------------------------------------------------------------------------

    pub(super) fn invalidate(&self) {
        self.frame_asked.set(true);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// The next frame, for a playing video only: WM_PAINT draws it once the video's next picture is due and waits
    /// out the vsyncs before (`paint_can_wait`), unless anything else asks for a frame meanwhile.
    pub(super) fn invalidate_for_video(&self) {
        self.video_frame.set(true);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// WM_PAINT: whether this frame can be skipped, a vsync waited out instead (then asked for again). Only while
    /// nothing but a playing video wants frames and its next picture isn't due by the coming vsync.
    pub(super) fn paint_can_wait(&self) -> bool {
        self.video_frame.get() && !self.frame_asked.get() && self.video_frame_can_wait() && super::video::wait_vblank(self.hwnd)
    }

    pub(super) fn render(&mut self) {
        if !self.ready {
            return;
        }
        self.frame_asked.set(false);
        self.video_frame.set(false);
        crate::ui::set_caret_still(!self.active);
        // On a device Windows has taken away nothing shows: no frame until it's replaced.
        if self.gpu_gone() {
            return;
        }
        let Some(mut g) = self.gfx.take() else { return };
        // (Also drawn outside its own messages: `multi::show_one`.)
        theme::set(self.theme_now);
        // Every kind of window has the fonts of the text size set, whichever window it was set in.
        let (text_moving, text_changed) = self.step_text_scale(&mut g);
        // Sort's and Filter's words measured for the toolbar's layout, which runs while `g` is out of `self`.
        self.text_menu_w = ["File", "Edit", "View"].map(|s| g.measure(&wide(s), &g.fonts.body).ceil() + super::texttabs::MENU_PAD);
        self.drop_text_w = [g.measure(&wide(self.drop_label(Tool::Sort)), &g.fonts.body), g.measure(&wide("Filter"), &g.fonts.body)];
        if text_changed {
            self.layout_changed();
        }
        if text_moving {
            self.invalidate();
        }
        // The welcome covers the window: nothing under it is drawn.
        if self.welcome_covers() {
            self.render_welcome(g);
            return;
        }
        // A batch rename window is its page alone (app/batchrename.rs).
        if self.rename_owner.is_some() {
            self.render_rename(g);
            return;
        }
        // A zip or unzip's window too (app/jobwindow.rs).
        if self.job.is_some() {
            self.render_job(g);
            return;
        }
        crate::motion::ensure_read();
        self.advance_panes();
        self.step_auto_sides();
        // `LOOKER_PERF_LOG`: a slow frame's parts (a new window's first frame took ~90 ms).
        let rt0 = std::time::Instant::now();
        let mut laps: Vec<(&str, f64)> = Vec::new();
        let mut lap = |what: &'static str| {
            if crate::trace::perf_on() {
                laps.push((what, rt0.elapsed().as_secs_f64() * 1e3));
            }
        };
        self.sync_title();
        self.hits.clear();
        self.a11y_marks.clear();
        self.audio_pace.set(None);
        *g.texts.borrow_mut() = self.a11y_recording().then(Vec::new);
        self.fades.begin();
        self.explorer.launch_shape = None; // set again where the launching row draws (`draw_burst`)
        self.edit_when_up();
        // Clean view's opacity: what floats over the photo is drawn at it, and not at all (nor hit) once gone.
        let ui_k = self.step_clean();
        let ui_on = ui_k > 0.0;
        let around_k = self.around_k();
        let sliding = self.step_slides();
        self.prepare_model(&g);
        self.prepare_video(&g);
        self.prepare_audio(&g);
        self.prepare_archive(&g);
        self.prepare_text();
        self.prepare_sheet();
        self.prepare_subtitles(&g);
        self.prepare_style_preview(&g);
        // The other panes' too, before the frame begins: a subtitle line's or a cover's bitmap is drawn on its own, and a
        // second BeginDraw inside the frame's fails it.
        self.draw_other_bands(|a| {
            a.follow_room();
            a.step_clean();
            a.prepare_model(&g);
            a.prepare_video(&g);
            a.prepare_audio(&g);
            a.prepare_archive(&g);
            a.prepare_text();
            a.prepare_sheet();
            a.prepare_subtitles(&g);
            false
        });
        lap("prepared");
        // Acrylic: the page see-through over Windows' backdrop, clear under the explorer's card (its own see-through
        // fill goes there). Not while the window is inactive: Windows swaps the blur for a flat light grey then, so
        // Looker draws solid over it ("super bright" inactive), in the colours the active window
        // comes to over the blur (`theme::glass_inactive_variant`).
        theme::set_glass(g.glass() && self.fullscreen.is_none(), self.active, g.space().is_scrgb());
        crate::trace::early(|| {
            format!("launch: frame active={} glass={} chain_alpha={} warp={} scrgb={} {}x{}", self.active, theme::glass(), g.glass(), g.is_warp(), g.space().is_scrgb(), self.client_w, self.client_h)
        });
        // (Rounded as the card is: `ui::glass_card`'s 10. Past the window's edges, an explorer window's corners don't show.)
        // (None while clean view fades the card: the page goes under it, so it fades to the page, not to a hole.)
        let hole = (theme::glass() && self.edit.is_none() && around_k >= 1.0).then(|| self.explorer_glass_rect()).flatten().map(|r| (r, 10.0));
        let mut keep = Vec::new();
        if hole.is_some() && self.preview_below() {
            keep.push(self.band_showing());
            keep.extend(self.band_rects());
        }
        g.begin(self.theme().content, theme::page_alpha(), hole, &keep);
        lap("begun");
        let editing = self.edit.is_some();
        let mut other_playing = false;
        // Bottom to top: hits added later win.
        // The preview closed: the explorer is the whole window and nothing of the preview is drawn; closing or
        // opening, the explorer is drawn over it (after its bars) as it slides, and it fades into the page.
        // (Under the list, browse mode's preview isn't covered: the explorer leaves its band free.)
        let gone = if self.preview_below() { 0.0 } else { self.preview_gone() };
        let hidden = self.preview_hidden();
        // Two panes side by side, the other's preview open too (app/previews.rs): its photo goes into the photo layer
        // first, then this one's.
        if !hidden {
            self.follow_room();
        }
        let other_photo = self.draw_other_bands(|a| a.draw_viewport_photo(&mut g));
        // A tab just dropped on this pane: its Inspector settles with it (`Pop`).
        let pop = self.pop().filter(|_| self.preview_below() && !hidden);
        if let Some(p) = &pop {
            p.begin(&g);
        }
        let photo = !hidden && self.draw_viewport_photo(&mut g);
        if let Some(p) = &pop {
            p.end(&g);
        }
        // The toolbars' acrylic, each band's and this one's: the photo blurred under their buttons, while the photo
        // layer is still the target (`frost_toolbar`).
        self.toolbar_frost.clear();
        self.draw_other_bands(|a| {
            if a.chrome() && a.clean_k > 0.0 {
                a.frost_toolbar(&g, a.clean_k * a.toolbar_k());
            }
            false
        });
        if self.chrome() && ui_on && self.edit.is_none() && !hidden {
            let k = ui_k * self.toolbar_k();
            if let Some(p) = &pop {
                p.begin(&g);
            }
            self.frost_toolbar(&g, k);
            if let Some(p) = &pop {
                p.end(&g);
            }
        }
        lap("photo");
        // The UI layer starts here, once (under HDR, the 8-bit layer over the photo layer): without it the UI went
        // into the photo layer, washed out, and frames failed to present (3.0.14.0's frozen window). With no photo
        // anywhere it's opaque in the page's colour.
        g.begin_ui(if photo || other_photo { None } else { Some(self.theme().content) });
        let clip = self.band_clip();
        if let Some(p) = &pop {
            p.begin(&g);
        }
        if let Some(c) = clip {
            g.push_clip(c);
        }
        if !hidden {
            self.draw_viewport_ui(&mut g, ui_k);
        }
        // Clean view turns the Info pane and a Looker View window's explorer card off (app/clean.rs): they slide
        // away unfaded. The strip stays on and fades with the bars, where it is; gone, it can't be pressed. An
        // explorer window's explorer isn't the preview's: it stays as it is (`around_k`).
        let panel_hits = self.hits.len();
        let info_moving = !editing && !hidden && self.draw_info(&g);
        if clip.is_some() {
            g.pop_clip();
        }
        if let Some(p) = &pop {
            p.end(&g);
        }
        lap("viewport ui + info");
        if !ui_on {
            self.hits.truncate(panel_hits);
        }
        // The explorer's hover highlights end at once, no fade out.
        self.fades.instant_out = true;
        g.push_fade(if self.view_only { 1.0 } else { around_k }, 1.0, 0.0, 0.0);
        let mut card_moving = info_moving | (!editing && gone <= 0.0 && self.draw_explorer(&g));
        g.pop_fade();
        self.fades.instant_out = false;
        if around_k <= 0.0 {
            self.hits.truncate(panel_hits);
        }
        let strip_hits = self.hits.len();
        if let Some(p) = &pop {
            p.begin(&g);
        }
        g.push_fade(ui_k, 1.0, 0.0, 0.0);
        if let Some(c) = clip {
            g.push_clip(c);
        }
        let strip_moving = !editing && !hidden && self.draw_strip(&g);
        if clip.is_some() {
            g.pop_clip();
        }
        g.pop_fade();
        if let Some(p) = &pop {
            p.end(&g);
        }
        if !ui_on {
            self.hits.truncate(strip_hits);
        }
        lap("explorer + strip");
        let mut other_moving = self.draw_other_bands(|a| {
                // Its own clean view, stepped with its photo above.
                let (ui_k, ui_on) = (a.clean_k, a.clean_k > 0.0);
                let clip = a.band_clip();
                if let Some(c) = clip {
                    g.push_clip(c);
                }
                a.draw_viewport_ui(&mut g, ui_k);
                let panel_hits = a.hits.len();
                g.push_fade(ui_k, 1.0, 0.0, 0.0);
                // Its own info card and strip (each preview's own: `Band::panels`).
                let panels = a.edit.is_none() && (a.draw_info(&g) | a.draw_strip(&g));
                if !ui_on {
                    a.hits.truncate(panel_hits);
                }
                if a.viewer.current.is_some() && a.placeholder.is_none() {
                    if ui_on {
                        a.draw_doc_scroll(&g);
                        a.draw_page_map(&g);
                        a.draw_doc_find(&g);
                    }
                    a.draw_view_cube(&g);
                    a.draw_video_flash(&g);
                    a.draw_video_bar(&g);
                    if ui_on {
                        a.draw_motion_bar(&g);
                    }
                }
                if a.chrome() && ui_on {
                    a.draw_toolbar(&g);
                    a.draw_status(&g);
                }
                g.pop_fade();
                if clip.is_some() {
                    g.pop_clip();
                }
                // Its hover washes fading too (its own fades, swapped in).
                // A playing video: frames only as its pictures are due (`video_frame_can_wait`).
                other_playing |= a.video_playing_frames();
                panels || a.clean_moving() || a.view.animating() || a.video_animating() || a.video_waiting() || a.motion_animating() || a.motion_waiting() || a.audio_animating() || a.audio_waiting() || a.archive_waiting() || a.model_animating() || a.fade.is_some() || a.fades.moving || a.doc_find_animating() || a.sheet_animating()
            });
        // The other preview's top edge resizes it too, lit and with its cursor (over the band, whose hits fold into
        // `Hit::OtherPane`): a press there gives that pane the keys and goes on as a drag of its own grip.
        other_moving |= self.draw_other_preview_grip(&g);
        if let Some(p) = &pop {
            p.begin(&g);
        }
        if let Some(c) = clip {
            g.push_clip(c);
        }
        g.push_fade(ui_k, 1.0, 0.0, 0.0);
        if editing {
            self.draw_edit_panel(&g);
        } else if !hidden && self.viewer.current.is_some() && self.placeholder.is_none() {
            if ui_on {
                self.draw_doc_scroll(&g);
                self.draw_page_map(&g);
                self.draw_doc_find(&g);
            }
            self.draw_view_cube(&g);
            self.draw_video_flash(&g);
            self.draw_video_bar(&g);
            if ui_on {
                self.draw_motion_bar(&g);
            }
        }
        self.update_media();
        lap("other bands + bars");
        if self.chrome() && ui_on && !editing && !hidden {
            self.draw_toolbar(&g);
            self.draw_status(&g);
        } else if !self.chrome() && ui_on && !editing && !hidden && !self.video_shown() {
            // Not over a video: its bar has its own button.
            self.draw_fullscreen_exit(&g);
        }
        g.pop_fade();
        if clip.is_some() {
            g.pop_clip();
        }
        if let Some(p) = &pop {
            p.end(&g);
        }
        g.push_fade(around_k, 1.0, 0.0, 0.0);
        if !editing && gone > 0.0 {
            let (w, h) = self.size_dip();
            g.fill(rect(0.0, 0.0, w, h), gfx::rgba(self.theme().content, gone));
            self.fades.instant_out = true;
            card_moving |= self.draw_explorer(&g);
            self.fades.instant_out = false;
        }
        g.pop_fade();
        if self.chrome() && around_k > 0.0 {
            g.push_fade(around_k, 1.0, 0.0, 0.0);
            self.draw_title(&g);
            g.pop_fade();
        }
        let captions_k = self.captions_k();
        if self.chrome() && captions_k > 0.0 {
            let t = self.theme();
            g.push_fade(captions_k, 1.0, 0.0, 0.0);
            self.draw_captions(&g, t.text, t.placeholder, t.ink);
            g.pop_fade();
        }
        // The Settings card dims all of that, the title bar too (2026-12-21; it stayed bright over the dim).
        let dimming = self.step_dim();
        let texts_at_page = g.texts.borrow().as_ref().map_or(0, Vec::len);
        let page_moving = self.draw_page(&mut g) | dimming;
        lap("toolbar, status, page");
        // Settings has the window's presses, but for the title bar's icon.
        if self.chrome() && around_k > 0.0 && self.page_open() {
            self.hits.add(Hit::TitleLogo, self.title_logo);
        }
        // Over everything, the explorer and the bars too: where the explorer's edge will hold, while it's dragged
        // near there (its fade keeps the frames coming).
        if !editing {
            self.draw_sticky_guide(&g);
        }
        // A file just opened from its row: its outline pops out over all of that (menus stay over it).
        let card_moving = card_moving | self.draw_burst_over(&g);
        // The welcome fading away over the window it leaves.
        let card_moving = card_moving | self.draw_welcome(&g);
        // The wave carrying the welcome off into Looker (app/wave.rs).
        let card_moving = card_moving | self.draw_wave(&g, super::wave::Layer::Window);
        let texts_at_overlays = g.texts.borrow().as_ref().map_or(0, Vec::len);
        let overlays_moving = self.draw_overlays(&g);
        lap("title, overlays");
        // A theme change: the old theme's last frame fading out over this one (`apply_theme`).
        const THEME_FADE_SECS: f32 = 0.32;
        let theme_moving = match self.theme_fade {
            Some(at) => {
                let t = at.elapsed().as_secs_f32() / THEME_FADE_SECS;
                let k = if t >= 1.0 { 0.0 } else { 1.0 - crate::motion::ease_out_soft(t) };
                g.set_crossfade_clip(None);
                g.set_crossfade(k);
                if k <= 0.0 {
                    self.theme_fade = None;
                }
                k > 0.0
            }
            None => self.step_switch_fade(&g),
        };
        // The frame's CPU time, before Present waits for the vsync (`LOOKER_PERF_FRAMES`).
        let draw_ms = rt0.elapsed().as_secs_f64() * 1e3;
        if let Err(e) = g.end() {
            crate::trace::mark(format!("present failed: {e}"));
        }
        self.present_menu_popup(&g);
        self.present_ghost(&g);
        lap("ended");
        if crate::trace::watching() || (crate::trace::perf_on() && std::env::var_os("LOOKER_PERF_FRAMES").is_some()) {
            crate::trace::perf(format!("frame {:?} {} active={} {:.2} ms", self.hwnd.0, if self.view_only { "viewer" } else { "explorer" }, self.active, draw_ms));
        }
        let watched = crate::trace::watching();
        if let Some(&(_, total)) = laps.last().filter(|l| l.1 > 30.0 || (watched && l.1 > 6.0)) {
            let parts: Vec<String> = laps.iter().map(|(w, ms)| format!("{w} {ms:.1}")).collect();
            crate::trace::perf(format!("slow frame {total:.1} ms: {}", parts.join(", ")));
        }
        let texts = g.texts.borrow_mut().take();
        self.gfx = Some(g);
        if let Some(t) = texts {
            self.a11y_publish(t, texts_at_page, texts_at_overlays);
        }
        // A Looker View window waiting on its row's burst (explorer.rs `viewer_open_check`).
        self.viewer_open_check();
        // The batch rename window follows what's picked here (app/batchrename.rs).
        self.sync_rename_window();
        self.pump_thumbs();
        let icons_fading = crate::shell_icons::fading();
        let moving = icons_fading || theme_moving || other_moving || text_moving || crate::ui::caret_trail_moving() || crate::ui::lift_moving() || self.view.animating() || self.fades.moving || overlays_moving || card_moving || strip_moving || sliding || self.clean_moving() || page_moving || self.fade.is_some() || self.video_animating() || self.motion_animating() || self.audio_animating() || self.model_animating() || self.doc_find_animating() || self.sheet_animating();
        let playing = self.video_playing_frames() || other_playing;
        self.sync_awake();
        if moving {
            self.invalidate();
        } else if playing {
            self.invalidate_for_video();
        }
        // Waiting on a thread with nothing moving: a frame every `POLL_MS` shows what came in (a playing video's
        // frames look anyway).
        let waiting = !moving && !playing && (self.video_waiting() || self.motion_waiting() || self.audio_waiting() || self.archive_waiting());
        // A caret fading in a box with the keys: its tick (stopped once it holds still, `blink_caret`).
        let caret = self.active && crate::ui::caret_needs_ticks();
        unsafe {
            if waiting {
                SetTimer(Some(self.hwnd), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_POLL);
            }
            if caret {
                SetTimer(Some(self.hwnd), TIMER_CARET, CARET_TICK_MS, None);
            }
        }
        // Short animations (a row's burst, fades, slides) also keep going when Windows stops sending WM_PAINT, as
        // when another app opens over the window (the burst froze mid-way): a watchdog re-armed by
        // every frame, so it only fires (`TIMER_FRAMES`: a frame drawn there and then) once frames stop coming.
        // Not for playback, which may as well wait while nothing shows.
        let transient = icons_fading || theme_moving || card_moving || overlays_moving || self.fades.moving || sliding || page_moving || strip_moving || self.fade.is_some() || self.view.animating();
        unsafe {
            if transient {
                SetTimer(Some(self.hwnd), TIMER_FRAMES, FRAMES_WATCHDOG_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_FRAMES);
            }
        }
    }

    pub(super) fn draw_title(&mut self, g: &Gfx) {
        let t = theme::t();
        // In the text's colour (2026-11-17; it was the accent's, `theme::logo_colour`).
        let logo = t.text;
        if self.icon_tint != logo {
            self.icon = self.icon_pixels.as_ref().and_then(|i| tinted_icon(g, i, logo));
            self.icon_tint = logo;
        }
        // The icon alone, in the window's corner: centred over the sidebar's folded strip (`RAIL_W`), open or
        // folded, and in the title bar's height. It's a button, Looker's menu, with a hover
        // highlight centred on it, held lit while its menu is open.
        let s = super::TITLE_ICON;
        // Beside the tabs its middle is a tab's (it sat 3 higher, in the title bar's).
        let beside_tabs = !self.view_only && self.title_bar_h() == 0.0;
        let middle = if beside_tabs { (super::explorer_view::TAB_TOP + super::tabstrip::STRIP_H) / 2.0 } else { TITLE_H / 2.0 };
        // (A Looker View window has no strip: it starts where the toolbar under it does.)
        let (cx, cy) = (if self.view_only { explorer::MARGIN + s / 2.0 } else { super::explorer_view::RAIL_W / 2.0 }, middle);
        let b = super::TITLE_ICON_BUTTON;
        let icon_button = rect(cx - b / 2.0, cy - b / 2.0, b, b);
        // The wordmark beside it in an explorer window, over the open sidebar's corner: its cap
        // height centred on the mark's middle, then `TITLE_WORDMARK_RAISE` up, placed to the quarter pixel,
        // `TITLE_WORDMARK_GAP` of ink between them. As the sidebar folds to its strip it fades out with the room,
        // leaving the icon alone.
        let mut wordmark = None;
        // Its ink's top to the quarter pixel: the whole pixel above, and the rest baked into the raster.
        let scale = 96.0 / g.dpi;
        let ink_h = super::landing::title_wordmark_px(g) as f32 * scale;
        let top = (cy - ink_h * super::landing::TITLE_WORDMARK_BODY - TITLE_WORDMARK_RAISE) / scale;
        let (mut row, mut quarters) = (top.floor(), ((top - top.floor()) * 4.0).round() as u32);
        if quarters == 4 {
            (row, quarters) = (row + 1.0, 0);
        }
        // A Looker View window shows it on its home page, with no file's name to take the room.
        // An explorer window's only with Appearance's "Show the Looker name in the title bar" (off by default since
        // 3.1.235.0).
        let side = if self.view_only {
            self.home_shown().then(|| self.size_dip().0)
        } else {
            self.explorer.title_right.filter(|_| self.settings.title_wordmark)
        };
        if let Some(side) = side
            && let Some(wm) = self.title_wordmark(g, logo, quarters)
        {
            let px = unsafe { wm.GetPixelSize() };
            let (ww, wh) = (px.width as f32 * scale, px.height as f32 * scale);
            let x = g.snap(g.snap(cx - s / 2.0) + s + TITLE_WORDMARK_GAP);
            let y = row * scale;
            let need = x + ww + TITLE_WORDMARK_GAP * 3.0;
            let k = ((side - super::explorer_view::RAIL_W) / (need - super::explorer_view::RAIL_W)).clamp(0.0, 1.0);
            if k > 0.0 {
                wordmark = Some((wm, rect(x, y, ww, wh), k, side));
            }
        }
        // One button, Looker's menu: the icon's, stretched over the wordmark as far as it shows (the same margin
        // past its end as round the icon), so a click on either opens the menu.
        let pad = (b - s) / 2.0;
        let right = match &wordmark {
            Some((_, r, k, side)) => icon_button.right + ((r.right + pad).min(side - 2.0) - icon_button.right).max(0.0) * k,
            None => icon_button.right,
        };
        let button = D2D_RECT_F { right, ..icon_button };
        self.hits.add(Hit::TitleLogo, button);
        self.title_logo = button;
        let open = matches!(self.menu, Some((menus::MenuKind::Logo, _)));
        let mut st = self.state(Hit::TitleLogo, true);
        if open {
            st.hover = 1.0;
        }
        ui::button_frame(g, button, ui::Kind::Subtle, &st);
        if let Some(icon) = &self.icon {
            let (x, y) = (g.snap(cx - s / 2.0), g.snap(cy - s / 2.0));
            g.draw_bitmap(icon, rect(x, y, s, s), 1.0);
        }
        if let Some((wm, r, k, side)) = &wordmark {
            g.push_clip(rect(0.0, 0.0, side - TITLE_WORDMARK_GAP, TITLE_H));
            g.draw_bitmap(wm, *r, k * k);
            g.pop_clip();
        }
        // A Looker View window's title bar is a row of its own across the window: the icon, its
        // file's name beside it, Windows' buttons at the right; the card and the photo start under it.
        if self.view_only {
            let name = self.window_file_name();
            if !name.is_empty() {
                let name = if self.settings.viewer_path_title { self.title_path_text(g) } else { name };
                self.draw_title_text(g, &name, t.text, t.placeholder, 1.0);
            }
        }
        // The accent dot: a newer version is waiting (Settings > Updates, in this button's menu; it sat on the
        // toolbar's Settings button until 3.0.19.0). On the sidebar's Settings bar instead while that shows.
        if self.update == crate::store::UpdateStatus::Available && self.hits.rect_of(Hit::SideSettings).is_none() {
            g.fill_round(rect(icon_button.right - 7.0, icon_button.top + 1.0, 6.0, 6.0), 3.0, rgb(t.accent));
        }
    }

    /// Windows' three buttons at the title bar's right, glyphs in `text` (`faint` while the window is inactive),
    /// hover washes of `ink` (the welcome draws them in its own colours).
    pub(super) fn draw_captions(&mut self, g: &Gfx, text: u32, faint: u32, ink: u32) {
        let close_hover = theme::t().close_hover;
        for (c, glyph) in [
            (Caption::Min, 0xE921u16),
            (Caption::Max, if self.maximized { 0xE923 } else { 0xE922 }),
            (Caption::Close, 0xE8BB),
        ] {
            if c == Caption::Max && self.job.is_some() {
                continue;
            }
            let r = self.caption_rect(c);
            let k = self.fades.hover(Hit::Caption(c), self.cap_hover == Some(c));
            let pressed = self.cap_pressed == Some(c) && self.cap_hover == Some(c);
            let idle = if self.active { rgb(text) } else { rgb(faint) };
            if c == Caption::Close {
                g.fill(r, gfx::rgba(close_hover, if pressed { 0.9 } else { k }));
                let fg = if pressed { gfx::rgba(0xFFFFFF, 0.7) } else { theme::mix(if self.active { text } else { faint }, 0xFFFFFF, k) };
                g.text(&[glyph], &g.fonts.window_buttons, r, fg, Align::Center);
            } else {
                let a = if pressed { 0.04 } else { 0.06 * k };
                if a > 0.0 {
                    g.fill(r, gfx::rgba(ink, a));
                }
                g.text(&[glyph], &g.fonts.window_buttons, r, idle, Align::Center);
            }
        }
    }

    /// The file the window shows, as its title names it ("name - Looker", set wherever the file changes: a
    /// navigation, a placeholder, a rename); empty with none.
    /// A window's title beside the corner's icon (a Looker View window's file name, the batch rename window's name),
    /// at `k` opacity, dimmed while the window isn't active.
    pub(super) fn draw_title_text(&self, g: &Gfx, text: &str, fg: u32, dim: u32, k: f32) {
        if k <= 0.0 {
            return;
        }
        let (left, right) = self.title_text_span();
        if right - left > 40.0 {
            let c = gfx::rgba(if self.active { fg } else { dim }, k);
            g.text(&wide(text), &g.fonts.body, rect(left, 0.0, right - left, TITLE_H), c, Align::Left);
        }
    }

    /// Where the title bar's text goes: from the corner's icon to Windows' buttons.
    fn title_text_span(&self) -> (f32, f32) {
        let left = super::explorer_view::RAIL_W / 2.0 + super::TITLE_ICON_BUTTON / 2.0 + 6.0;
        (left, self.size_dip().0 - 3.0 * CAPTION_W - 8.0)
    }

    /// The window's file by its path, as much of it as the bar has room for.
    fn title_path_text(&self, g: &Gfx) -> String {
        let (left, right) = self.title_text_span();
        fit_path(&self.title_path, |s| g.measure(&wide(s), &g.fonts.body) <= right - left)
    }

    fn window_file_name(&self) -> String {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(self.hwnd, &mut buf) }.max(0) as usize;
        let title = String::from_utf16_lossy(&buf[..n]);
        title.strip_suffix(" - Looker").unwrap_or_default().to_string()
    }

    /// Hover fade and pressed state of a hit, for drawing it: the hover comes on at once and fades out.
    pub(super) fn state(&mut self, id: Hit, enabled: bool) -> ui::State {
        // An arrow key standing for this button: pressed as a click is, its hover fading out after as a click's does.
        let keyed = self.key_pressed(id);
        let over = keyed || (self.hover == Some(id) && (self.pressed.is_none() || self.pressed == Some(id)));
        let hover = self.fades.hover(id, over && enabled);
        ui::State { hover, pressed: keyed || (self.pressed == Some(id) && self.hover == Some(id)), enabled }
    }

    /// An arrow key in a Looker View window presses its toolbar button (Previous/Next) as a click would.
    /// Key repeats keep it down.
    pub(super) fn press_tool_by_key(&mut self, tool: Tool) {
        if !self.view_only || !self.chrome() || !self.tool_enabled(tool) {
            return;
        }
        match &mut self.key_press {
            Some((t, _, up)) if *t == tool && !*up => {}
            _ => self.key_press = Some((tool, std::time::Instant::now(), false)),
        }
        self.invalidate();
    }

    /// Whether `id` shows pressed by its key: while the key is held, and `KEY_PRESS_MS` at least. Frames keep coming
    /// until then; after, it lets go.
    fn key_pressed(&mut self, id: Hit) -> bool {
        let Some((tool, at, up)) = self.key_press else { return false };
        if id != Hit::Tool(tool) {
            return false;
        }
        if up && at.elapsed().as_millis() >= KEY_PRESS_MS {
            self.key_press = None;
            self.invalidate(); // the release's frame: the hover starts fading out
            return false;
        }
        if up {
            self.invalidate();
        }
        true
    }

    /// What the toolbar's Sort says it sorts by.
    fn sort_label(&self) -> &'static str {
        match self.viewer_sort().field {
            crate::folder::SortField::Name => "Name",
            crate::folder::SortField::Date => "Date",
            crate::folder::SortField::Created => "Created",
            crate::folder::SortField::Size => "Size",
        }
    }

    pub(super) fn sort_tooltip(&self) -> String {
        sort_words(self.viewer_sort())
    }

    /// Full screen has no toolbar: its button alone at the top right takes it back to a window.
    fn draw_fullscreen_exit(&mut self, g: &Gfx) {
        let t = theme::t();
        let (w, _) = self.size_dip();
        let r = rect(w - 16.0 - BUTTON_W, 16.0, BUTTON_W, BUTTON_H);
        let id = Hit::Tool(Tool::Fullscreen);
        self.hits.add(id, r);
        let st = self.state(id, true);
        g.fill_round(r, ui::CONTROL_R, rgb(t.content));
        let fg = ui::button_frame(g, r, ui::Kind::Standard, &st);
        g.text(&[0xE73F], &g.fonts.icons, r, fg, Align::Center);
    }

    /// The toolbar's boxes: each joined group's once, each lone button's, not the accent Save (solid anyway).
    fn toolbar_shapes(tools: &[(Tool, u16, D2D_RECT_F)]) -> Vec<D2D_RECT_F> {
        let mut out: Vec<(Option<u8>, D2D_RECT_F)> = Vec::new();
        for &(tool, _, r) in tools {
            if tool == Tool::SaveRotation {
                continue;
            }
            if !Self::tool_joined(tool) {
                out.push((None, r));
                continue;
            }
            let gr = Self::tool_group(tool);
            match out.iter_mut().find(|(x, _)| *x == Some(gr)) {
                Some((_, b)) => *b = D2D_RECT_F { left: b.left.min(r.left), right: b.right.max(r.right), ..*b },
                None => out.push((Some(gr), r)),
            }
        }
        // A capsule reaches `CAPSULE_PAD` past its buttons' ends.
        out.into_iter().map(|(gr, b)| if gr.is_some() { D2D_RECT_F { left: b.left - CAPSULE_PAD, right: b.right + CAPSULE_PAD, ..b } } else { b }).collect()
    }

    /// The photo blurred under the toolbar's buttons (in-window acrylic), at `k` (clean view's
    /// fade). Drawn into the photo layer before the UI layer starts, so under HDR it's the photo that blurs (the
    /// UI layer has nothing of it); `draw_toolbar` then fills its boxes see-through where this went
    /// (`toolbar_frost`). Nothing when the blur can't be made: the toolbar stays solid.
    pub(super) fn frost_toolbar(&mut self, g: &Gfx, k: f32) {
        if k <= 0.0 {
            return;
        }
        let shapes = Self::toolbar_shapes(&self.tool_rects());
        let Some(area) = shapes.iter().copied().reduce(|a, b| D2D_RECT_F { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }) else { return };
        let Some(brush) = g.frost(area, ui::ACRYLIC_BLUR) else { return };
        for s in shapes {
            g.fill_round_brush(s, ui::CONTROL_R, &brush, k);
            self.toolbar_frost.push(s);
        }
    }

    /// The icon font each of the toolbar's glyphs is drawn from, so they look one size, as the
    /// breadcrumb row's do (`nav_button`). Lucide's fill their 24 units differently: at 16 the pencil spans 15.7 DIPs, the
    /// plus 11.4 and a chevron 10 tall. These bring the full ones to 14.7 and the slight ones to 12 or 13.
    fn tool_font(g: &Gfx, glyph: u16) -> &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat {
        match glyph {
            // House, pencil, bin, funnel, folder, strip, info, gear.
            0xE80F | 0xE70F | 0xE74D | 0xE71C | 0xE8B7 | 0xE90E | 0xE946 | 0xE713 => &g.fonts.body_icons,
            // Chevrons, minus, plus, X.
            0xE76B | 0xE76C | 0xE70E | 0xE70D | 0xE738 | 0xE710 | 0xE711 => &g.fonts.large_icons,
            _ => &g.fonts.icons,
        }
    }

    pub(super) fn draw_toolbar(&mut self, g: &Gfx) {
        let k = self.toolbar_k();
        if k <= 0.01 {
            return;
        }
        g.push_fade(k, 1.0, 0.0, 0.0);
        self.draw_toolbar_row(g);
        g.pop_fade();
    }

    fn draw_toolbar_row(&mut self, g: &Gfx) {
        let t = theme::t();
        let tools = self.tool_rects();
        // The buttons float on the photo, see-through over `frost_toolbar`'s blur of it; where there's no blur, over
        // the page's colour, so they look the same in a Looker View window and an explorer's preview whatever is
        // behind (the preview's fell back to the solid buttons).
        let page = rgb(t.content);
        let frost = self.toolbar_frost.clone();
        let frosted = |b: D2D_RECT_F| frost.iter().any(|f| (f.left - b.left).abs() < 0.01 && (f.top - b.top).abs() < 0.01 && (f.right - b.right).abs() < 0.01 && (f.bottom - b.bottom).abs() < 0.01);
        // A joined group's box: drawn once under its segments, at 45 % when none of them can be used.
        let box_of = |tool: Tool| {
            let mut members = tools.iter().filter(|(x, _, _)| Self::tool_joined(*x) && Self::tool_group(*x) == Self::tool_group(tool));
            let first = members.next()?.2;
            let b = members.fold(first, |a, (_, _, r)| D2D_RECT_F { left: a.left.min(r.left), right: a.right.max(r.right), ..a });
            Some(D2D_RECT_F { left: b.left - CAPSULE_PAD, right: b.right + CAPSULE_PAD, ..b })
        };
        let mut boxes: Vec<(u8, D2D_RECT_F)> = Vec::new();
        for &(tool, _, _) in &tools {
            if Self::tool_joined(tool) && !boxes.iter().any(|(gr, _)| *gr == Self::tool_group(tool)) {
                if let Some(b) = box_of(tool) {
                    let enabled = tools.iter().any(|(x, _, _)| Self::tool_group(*x) == Self::tool_group(tool) && self.tool_enabled(*x));
                    let acrylic = frosted(b);
                    if !acrylic {
                        g.fill_round(b, ui::CONTROL_R, page);
                    }
                    let mut segs: Vec<(D2D_RECT_F, bool)> = tools.iter().filter(|(x, _, _)| Self::tool_group(*x) == Self::tool_group(tool)).map(|&(x, _, r)| (r, self.tool_on(x))).collect();
                    segs.sort_by(|a, b| a.0.left.total_cmp(&b.0.left));
                    ui::group_frame(g, b, &segs, enabled, true);
                    boxes.push((Self::tool_group(tool), b));
                }
            }
        }
        let mut hovers: Vec<(Tool, f32)> = Vec::new();
        for &(tool, glyph, r) in &tools {
            let enabled = self.tool_enabled(tool);
            let id = Hit::Tool(tool);
            self.hits.add(id, r);
            let st = self.state(id, enabled);
            hovers.push((tool, if st.pressed { 0.0 } else { st.hover }));
            if let Some(&(_, b)) = boxes.iter().find(|(gr, _)| Self::tool_joined(tool) && *gr == Self::tool_group(tool)) {
                let fg = ui::segment(g, b, r, self.tool_on(tool), &st, true);
                if tool == Tool::Page {
                    let n = self.page_count();
                    if self.page_entry.is_some() {
                        // Typing a page number: the number's box, "/ 12" after it.
                        let total = wide(&format!("/ {n}"));
                        let tw = g.measure(&total, &g.fonts.body).ceil();
                        let total_r = D2D_RECT_F { left: r.right - tw - 10.0, right: r.right - 6.0, ..r };
                        g.text_tabular(&total, &g.fonts.body, total_r, rgb(t.label), Align::Right);
                        // The text box pads its text by FIELD_PAD each side: here the segment is the box, so its
                        // text runs from 6 DIPs in to just before "/ n" (a 2-digit count left it no room at all).
                        let field_r = D2D_RECT_F { left: r.left + 6.0 - ui::FIELD_PAD, right: total_r.left - 2.0 + ui::FIELD_PAD, ..r };
                        if let Some(p) = self.page_entry.as_mut() {
                            p.rect = field_r;
                            p.field.draw_text(g, field_r, &t, true, None);
                        }
                    } else {
                        let label = format!("{} / {}", self.pdf_page.min(n.saturating_sub(1)) + 1, n);
                        g.text_tabular(&wide(&label), &g.fonts.body, r, fg, Align::Center);
                    }
                } else if tool == Tool::Zoom {
                    if self.model_active() {
                        g.text(&[0xE9A6], &g.fonts.icons, r, fg, Align::Center);
                    } else {
                        let level = if self.photo_up() { format!("{:.0}%", self.view.zoom_percent()) } else { "\u{2013}".into() };
                        g.text_tabular(&wide(&level), &g.fonts.body, r, fg, Align::Center);
                    }
                } else if tool == Tool::Sort {
                    self.draw_drop_label(g, r, Tool::Sort, glyph, fg);
                } else if tool == Tool::Filter {
                    self.draw_drop_label(g, r, Tool::Filter, glyph, fg);
                } else {
                    g.text(&[glyph], Self::tool_font(g, glyph), r, fg, Align::Center);
                }
                continue;
            }
            let acrylic = frosted(r);
            if !acrylic {
                g.fill_round(r, ui::CONTROL_R, page);
            }
            if tool == Tool::SaveRotation {
                let fg = ui::button_frame(g, r, ui::Kind::Accent, &st);
                g.text(&wide("Save"), &g.fonts.body, r, fg, Align::Center);
                continue;
            }
            let kind = match tool {
                // A drop-down button is picked out while its menu is open.
                Tool::Sort => ui::Kind::Toggle(matches!(self.menu, Some((menus::MenuKind::Sort, _)))),
                // On while a filter narrows what's shown, so it's never forgotten (and while its menu is open).
                Tool::Filter => ui::Kind::Toggle(self.viewer_filtered() || matches!(self.menu, Some((menus::MenuKind::FilterMenu, _)))),
                Tool::More => ui::Kind::Toggle(matches!(self.menu, Some((menus::MenuKind::More, _)))),
                _ => ui::Kind::Standard,
            };
            let fg = ui::acrylic_frame(g, r, kind, &st);
            if tool == Tool::Sort {
                self.draw_drop_label(g, r, Tool::Sort, glyph, fg);
            } else if tool == Tool::Filter {
                self.draw_drop_label(g, r, Tool::Filter, glyph, fg);
            } else {
                g.text(&[glyph], Self::tool_font(g, glyph), r, fg, Align::Center);
            }
        }
        // The joined boxes' outlines and the hairlines between their segments, over the segments' fills.
        for (group, b) in boxes {
            let mut segs: Vec<(D2D_RECT_F, bool, f32)> = tools
                .iter()
                .filter(|(x, _, _)| Self::tool_group(*x) == group)
                .map(|&(x, _, r)| (r, self.tool_on(x), hovers.iter().find(|h| h.0 == x).map_or(0.0, |h| h.1)))
                .collect();
            segs.sort_by(|a, b| a.0.left.total_cmp(&b.0.left));
            let enabled = tools.iter().any(|(x, _, _)| Self::tool_group(*x) == group && self.tool_enabled(*x));
            ui::group_edges(g, b, &segs, enabled, true);
        }
    }

    /// Sort's or Filter's word: what Sort sorts by, or "Filter".
    fn drop_label(&self, tool: Tool) -> &'static str {
        if tool == Tool::Sort { self.sort_label() } else { "Filter" }
    }

    /// How far the icon's ink sits in from each side of its 16 DIP cell, as `tool_font` draws it (the funnel
    /// at 14, arrow-up-down at 16).
    fn icon_inset(glyph: u16) -> f32 {
        if glyph == 0xE71C { 0.7 } else { 0.9 }
    }

    /// Sort's or Filter's width: `DROP_PAD` to the icon's ink, `DROP_GAP` to the label (when `label`) and again to the
    /// chevron's ink, `DROP_PAD` to the end. Whole DIPs, so its edges stay on pixels.
    pub(super) fn drop_w(&self, tool: Tool, label: bool) -> f32 {
        let glyph = if tool == Tool::Sort { 0xE8CB } else { 0xE71C };
        let text = if label { self.drop_text_w[(tool != Tool::Sort) as usize] + DROP_GAP } else { 0.0 };
        (DROP_PAD * 2.0 + 16.0 - 2.0 * Self::icon_inset(glyph) + DROP_GAP + text + CHEVRON_INK).ceil()
    }

    /// Sort's or Filter's icon, label (when the button is wide enough for it) and chevron, as `drop_w` spaces them,
    /// centred in `r`.
    fn draw_drop_label(&self, g: &Gfx, r: D2D_RECT_F, tool: Tool, glyph: u16, fg: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F) {
        let inset = Self::icon_inset(glyph);
        let label = r.right - r.left > self.drop_w(tool, false) + 0.5;
        let text = wide(self.drop_label(tool));
        let text_w = if label { self.drop_text_w[(tool != Tool::Sort) as usize] + DROP_GAP } else { 0.0 };
        let content = 16.0 - 2.0 * inset + DROP_GAP + text_w + CHEVRON_INK;
        // The ink's left edge, the room either side alike.
        let x = r.left + ((r.right - r.left) - content) / 2.0;
        g.text(&[glyph], Self::tool_font(g, glyph), rect(x - inset, r.top, 16.0, BUTTON_H), fg, Align::Center);
        let mut ink = x + 16.0 - 2.0 * inset + DROP_GAP;
        if label {
            g.text(&text, &g.fonts.body, rect(ink, r.top, text_w, BUTTON_H), fg, Align::Left);
            ink += text_w;
        }
        // chevron-down's 10 px cell, its ink centred in it.
        g.text(&[0xE70D], &g.fonts.caption_icons, rect(ink - (10.0 - CHEVRON_INK) / 2.0, r.top, 10.0, BUTTON_H), fg, Align::Center);
    }

    /// The toolbar's zoom level clicked: fit or 100 % about the middle of the photo's area.
    pub(super) fn status_zoom_click(&mut self) {
        if !self.photo_up() {
            return;
        }
        let (vw, vh) = self.view_size();
        self.view.toggle_fit_actual(vw / 2.0, vh / 2.0);
        self.after_zoom();
    }

    /// The status row. Under the list it goes with the preview: faded out as the band slides shut and kept inside
    /// it (it stayed put until the band was gone, then vanished at once).
    pub(super) fn draw_status(&mut self, g: &Gfx) {
        // Its counter counts what the explorer's filter lets through (`strip_filtered_rank`), strip shown or not.
        self.sync_strip_filter();
        if !self.preview_below() {
            return self.draw_status_row(g);
        }
        let b = self.band();
        let (top, h) = (b.top, b.bottom);
        // Gone before the toolbar, coming down with the band's top, reaches it: out between 160 and 90 DIPs of
        // band showing (fully open bands are at least `PREVIEW_BAND_MIN`, 160).
        let k = (((h - top) - 90.0) / 70.0).clamp(0.0, 1.0).min(self.toolbar_k());
        if k <= 0.01 {
            return;
        }
        g.push_clip(rect(b.left, top, (b.right - b.left).max(0.0), (h - top).max(0.0)));
        g.push_fade(k, 1.0, 0.0, 0.0);
        self.draw_status_row(g);
        g.pop_fade();
        g.pop_clip();
    }

    fn draw_status_row(&mut self, g: &Gfx) {
        let h = self.viewport().bottom;
        // A photo's camera and exposure come from its EXIF (read once per file, as the info card does).
        if self.placeholder.is_none() && self.viewer.current_entry().is_some_and(|c| !matches!(c.format, format::Format::Video | format::Format::Audio | format::Format::Model | format::Format::Text | format::Format::Sheet)) {
            self.request_exif();
        }
        // Centred in the whole row (an inset box sat the text 1.5 px high).
        let y = h - status_h();
        let row_h = status_h();
        let row = self.status_row(g);
        if row.main.is_empty() {
            return;
        }
        let rank = self.status_rank();
        // The title bar's colour (dimmed with it when the window isn't active).
        let label = if self.active { rgb(theme::t().text) } else { rgb(theme::t().placeholder) };
        let counter_w = rank.as_ref().map_or(0.0, |s| g.measure_tabular(&wide(s), &g.fonts.caption) + 24.0);
        let (span_l, span_r) = self.status_span();
        // The text editor's own line has the row (`draw_text_foot`), but for the counter.
        if self.text_foot_in_row() {
            self.draw_text_foot_row(g);
            if let Some(text) = rank {
                g.text_tabular(&wide(&text), &g.fonts.caption, rect(span_l, y, (span_r - span_l).max(0.0), row_h), label, Align::Right);
            }
            return;
        }
        let main_r = span_l + if row.more.is_empty() { (span_r - span_l - counter_w).max(0.0) } else { row.main_w + 4.0 };
        g.text_tabular(&wide(&row.main), &g.fonts.caption, D2D_RECT_F { left: span_l, top: y, right: main_r, bottom: y + row_h }, label, Align::Left);
        let open = self.slides.status.value();
        if !row.more.is_empty() {
            // The details come out from behind the chevron as it slides right, each fading in as it's uncovered.
            let edge = span_l + row.edge(open);
            if open > 0.0 {
                g.push_clip(D2D_RECT_F { left: span_l, top: y, right: edge, bottom: y + row_h });
                let mut x = span_l + row.main_w;
                for (text, w) in &row.more {
                    let k = ((edge - x) / w.max(1.0)).clamp(0.0, 1.0);
                    if k > 0.0 {
                        g.text_tabular(&wide(text), &g.fonts.caption, rect(x, y, w + 4.0, row_h), windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: label.a * k, ..label }, Align::Left);
                    }
                    x += w;
                }
                g.pop_clip();
            }
            let b = rect(edge + STATUS_MORE_GAP, y + (row_h - STATUS_MORE_W) / 2.0, STATUS_MORE_W, STATUS_MORE_W);
            // A click on the text does it too; the chevron lights up for both.
            let hit = D2D_RECT_F { left: span_l, top: y, right: b.right, bottom: y + row_h };
            self.hits.add(Hit::StatusMore, hit);
            // Folding, it slides out from under a pointer that hasn't moved.
            if self.hover == Some(Hit::StatusMore) && !ui::contains(&hit, self.mouse.0, self.mouse.1) {
                self.hover = None;
            }
            let st = self.state(Hit::StatusMore, true);
            ui::link_fill(g, b, st.hover, st.pressed);
            let fg = ui::link_color(st.hover);
            // It points where the next click sends it, turning over on the way.
            if open > 0.0 && open < 1.0 {
                let (sin, cos) = (std::f32::consts::PI * open).sin_cos();
                let m = turned(cos, sin, (b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0);
                g.with_transform(&m, || g.text(&[0xE76C], &g.fonts.caption_icons, b, fg, Align::Center));
            } else {
                g.text(&[if open > 0.0 { 0xE76B } else { 0xE76C }], &g.fonts.caption_icons, b, fg, Align::Center);
            }
        }
        if let Some(w) = row.link {
            let r = rect(span_l + row.link_x(open), y, w, row_h);
            self.hits.add(Hit::Reveal, r);
            let st = self.state(Hit::Reveal, true);
            ui::link_fill(g, D2D_RECT_F { left: r.left - 6.0, top: r.top + 5.0, right: r.right + 6.0, bottom: r.bottom - 5.0 }, st.hover, st.pressed);
            g.text_tabular(&wide(STATUS_LINK), &g.fonts.caption, r, ui::link_color(st.hover), Align::Left);
        }
        if let Some(text) = rank {
            g.text_tabular(&wide(&text), &g.fonts.caption, rect(span_l, y, (span_r - span_l).max(0.0), row_h), label, Align::Right);
        }
    }

    /// The Inspector right under the command bar: beside the list, or above it. It fades out up to it.
    fn under_commands(&self) -> bool {
        self.preview_below() && (self.inspector_side().beside() || self.inspector_side() == crate::settings::InspectorSide::Top) && self.fullscreen.is_none()
    }

    /// The preview's photo layer: its background and the photo (a page, a video's picture, a model). False with
    /// nothing showing (the bare page: no home page since 3.0.18.0). `render` then starts the UI layer, and
    /// `draw_viewport_ui` draws what goes over the photo.
    pub(super) fn draw_viewport_photo(&mut self, g: &mut Gfx) -> bool {
        let v = self.viewport();
        self.hits.add(Hit::Viewport, if self.preview_below() { self.photo_layer() } else { v });
        let bg = self.photo_layer();
        // The Inspector beside or above the list: its background and what's on it fade out up to the command bar, into the list's own
        // surface, as its edge does.
        let fades = self.under_commands() && bg.right > bg.left;
        if fades {
            let t = theme::t();
            let head = D2D_RECT_F { bottom: (bg.top + super::explorer_view::EDGE_FADE).min(bg.bottom), ..bg };
            let from = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: if theme::glass() { theme::glass_card() } else { 1.0 }, ..g.photo_rgb(t.sidebar) };
            g.fill_copy(head, from);
        }
        if self.viewer.current.is_none() {
            if fades && g.push_top_fade(bg, super::explorer_view::EDGE_FADE) {
                g.fill(bg, g.photo_rgb(self.theme().content));
                g.pop_top_fade();
            }
            return fades;
        }
        let fading = fades && g.push_top_fade(bg, super::explorer_view::EDGE_FADE);
        if self.audio_shown() {
            // An audio file sits on the page itself (its cover is a picture of its own, not a photo on a canvas).
            g.fill(bg, g.photo_rgb(self.theme().content));
        } else if self.on_page() && (self.text_shown() || self.sheet_shown() || self.archive_shown()) {
            g.fill(bg, g.photo_rgb(self.theme().content));
        } else if self.fullscreen.is_some() && self.video_shown() {
            // A video in fullscreen: pure black around it, no checkerboard, like a cinema.
            g.fill(bg, g.photo_rgb(0x000000));
        } else if self.checkerboard_on() {
            g.checkerboard(bg);
        } else {
            g.fill(bg, g.photo_rgb(gfx::checker_plain()));
        }
        self.last_drawn = None;
        let doc = self.viewer.shown.clone().filter(|e| e.layout.is_some() && self.turns == 0);
        if doc.is_none() {
            self.want_pages(Vec::new());
        }
        self.renderer.show(doc.as_ref().filter(|d| d.page_count() > 1).map(|d| (d.key.path.as_path(), d.key.stamp)));
        // A file Looker can't open covers the photo: the photo isn't drawn at all (it would show around the
        // cover, behind the floating bars).
        let model = self.draw_model(g) || self.draw_audio_photo(g) || self.text_shown() || self.sheet_shown() || self.archive_shown();
        // Still decoding: the photo's thumbnail, when there is one, instead of the last photo.
        let stand_in = if model { None } else { self.decoding_stand_in() };
        if let Some(t) = &stand_in {
            unsafe {
                g.dev.dc.PushAxisAlignedClip(&bg, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
            }
            self.draw_stand_in(g, t);
            unsafe {
                g.dev.dc.PopAxisAlignedClip();
            }
        }
        if let Some(c) = self.viewer.shown.clone().filter(|_| stand_in.is_none() && self.placeholder.is_none() && !model) {
            {
                let r = self.view.frame();
                let a = self.image_area();
                let dest = D2D_RECT_F {
                    left: a.left + r.x as f32,
                    top: a.top + r.y as f32,
                    right: a.left + (r.x + r.w) as f32,
                    bottom: a.top + (r.y + r.h) as f32,
                };
                unsafe {
                    g.dev.dc.PushAxisAlignedClip(&bg, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
                }
                let frames = c.frames.borrow();
                let frame = &frames[self.viewer.anim_frame.min(frames.len() - 1)].0;
                // A full-size photo at 100 % and up is drawn as hard pixels: lined up with the screen's own, or it
                // shows lines at some window sizes (`Gfx::pixel_rect`). `dest` is its turned bounds.
                // Too big for one bitmap: its tiles (`frame` is then a small overview, for everything else).
                let tiles = c.tiles.clone().filter(|_| doc.is_none());
                let dest = if doc.is_none() && c.full_size() {
                    let (pw, ph) = match &tiles {
                        Some(t) => (t.width, t.height),
                        None => {
                            let px = unsafe { frame.GetPixelSize() };
                            (px.width, px.height)
                        }
                    };
                    let (tw, th) = if self.turns & 1 == 1 { (ph, pw) } else { (pw, ph) };
                    g.pixel_rect(dest, tw, th).unwrap_or(dest)
                } else {
                    dest
                };
                if self.edit.is_some() {
                    self.draw_edit_photo(g, frame);
                } else if let Some(d) = &doc {
                    self.draw_pages(g, d, dest, bg);
                } else if let Some((v, sdr)) = self.video_bitmap() {
                    // A video's picture: upright and at the still's size, so the same box.
                    g.draw_photo(&v, dest, 1.0, sdr);
                    self.last_drawn = Some((v, dest, sdr));
                } else if let Some(t) = &tiles {
                    if self.turns == 0 {
                        g.draw_photo_tiles(t, dest, bg, 1.0);
                    } else {
                        let (cx, cy) = ((dest.left + dest.right) / 2.0, (dest.top + dest.bottom) / 2.0);
                        let (w, h) = (dest.right - dest.left, dest.bottom - dest.top);
                        let (dw, dh) = if self.turns & 1 == 1 { (h, w) } else { (w, h) };
                        let unturned = rect(cx - dw / 2.0, cy - dh / 2.0, dw, dh);
                        g.with_transform(&quarter_turns(self.turns, cx, cy), || g.draw_photo_tiles(t, unturned, bg, 1.0));
                    }
                    self.last_drawn = Some((frame.clone(), dest, c.sdr()));
                } else if self.turns == 0 {
                    g.draw_photo_px(frame, dest, 1.0, c.sdr(), c.full_size());
                    self.last_drawn = Some((frame.clone(), dest, c.sdr()));
                } else {
                    // `dest` is the turned image's bounds: draw the unturned frame into the box that lands on
                    // it once turned about the centre (width and height swap for odd turns).
                    let (cx, cy) = ((dest.left + dest.right) / 2.0, (dest.top + dest.bottom) / 2.0);
                    let (w, h) = (dest.right - dest.left, dest.bottom - dest.top);
                    let (dw, dh) = if self.turns & 1 == 1 { (h, w) } else { (w, h) };
                    let unturned = rect(cx - dw / 2.0, cy - dh / 2.0, dw, dh);
                    g.with_transform(&quarter_turns(self.turns, cx, cy), || g.draw_photo_px(frame, unturned, 1.0, c.sdr(), c.full_size()));
                }
                unsafe {
                    g.dev.dc.PopAxisAlignedClip();
                }
                if !self.first_image_traced {
                    self.first_image_traced = true;
                    crate::trace::mark("first frame with the image drawn");
                }
            }
        }
        if self.placeholder.is_none() {
            self.draw_fade(g, bg);
        }
        if fading {
            g.pop_top_fade();
        }
        true
    }

    /// What goes over the preview's photo, in the UI layer (after `draw_viewport_photo` and `Gfx::begin_ui`).
    pub(super) fn draw_viewport_ui(&mut self, g: &mut Gfx, ui_k: f32) {
        if self.viewer.current.is_none() {
            // Looker View with nothing open: its home page (app/home.rs).
            if self.home_shown() {
                self.draw_home(g);
                return;
            }
            // A preview that hasn't shown a file yet still shows a folder (or unknown file) picked in its list: one
            // of two previews after a restart showed nothing there.
            self.draw_placeholder(g);
            return;
        }
        let bg = self.photo_layer();
        self.draw_audio(g);
        self.draw_text_view(g);
        self.draw_sheet_view(g);
        // Its rows' hover ends at once, as the explorer's.
        let was = std::mem::replace(&mut self.fades.instant_out, true);
        self.draw_archive(g);
        self.fades.instant_out = was;
        // Not under a placeholder (a folder, or a file Looker can't open, picked in the explorer): its own card
        // says what it is, and the viewer's error is the last file's (the text sat across the card's icon).
        if self.viewer.shown.is_none() && self.viewer.error.is_some() && !self.archive_shown() && self.placeholder.is_none() {
            self.draw_cant_display(g);
        }
        // Still decoding past the moment the last file's picture stays up (`Viewer::on_stale_timer`). Not for what
        // draws its own view over the photo (a video's player, a document, an archive, text, a model).
        if self.viewer.downloading().is_some() {
            self.draw_downloading(g);
        } else if self.viewer.loading() && self.placeholder.is_none() && self.decoding_stand_in().is_none() && !self.archive_shown() && !self.video_shown() && !self.text_shown() && !self.sheet_shown() && self.model.is_none() {
            g.text(&wide("Loading\u{2026}"), &g.fonts.body, self.image_area(), rgb(theme::t().label), Align::Center);
        }
        self.draw_placeholder(g);
        if ui_k > 0.0 {
            g.push_fade(ui_k, 1.0, 0.0, 0.0);
            self.draw_scrims(g, bg);
            g.pop_fade();
        }
        if self.placeholder.is_none() {
            if ui_k > 0.0 {
                g.push_fade(ui_k, 1.0, 0.0, 0.0);
                self.draw_video_shade(g);
                g.pop_fade();
            }
            self.draw_subtitles(g, bg);
        }
    }

    /// Gradients behind the bars, so they read on a bright photo (black in the dark themes, the page colour in
    /// the light one, whose text is dark): down from the top to the bottom of the toolbar's buttons, and up from
    /// the bottom to the top of the status text or, while the strip shows, of its cells (following them as it
    /// slides).
    fn draw_scrims(&self, g: &Gfx, bg: D2D_RECT_F) {
        let t = theme::t();
        let (colour, alpha) = if t.dark { (0x000000, 0.7) } else { (t.content, 0.85) };
        // Fading from the window's edge all the way: alpha falls as (1 - t)^1.5 over the gradient.
        let edge_out: Vec<_> =
            [0.0f32, 0.25, 0.5, 0.75, 1.0].iter().map(|&k| (k, gfx::rgba(colour, alpha * (1.0 - k).powf(1.5)))).collect();
        // Solid status row (Appearance): filled with the theme's bar colour (neutral, Black's black) and no
        // gradient under it; the title bar and toolbar keep theirs (the status row only).
        let solid = self.chrome() && self.settings.bars_opaque;
        if solid {
            let (w, _) = self.size_dip();
            g.fill(D2D_RECT_F { top: self.content_bottom(), left: self.left_inset(), right: w - self.right_inset(), ..bg }, rgb(t.bar));
        }
        // (Not beside or above the list, where the background fades into the command row: the buttons have fills of their own.)
        // Nor over a video that ends at the title bar: only the buttons are on it.
        let clear = self.video_fills() && self.view.rect_now().y >= -0.5;
        if self.chrome() && !self.under_commands() && !clear {
            let buttons_bottom = self.preview_top() + TOOLBAR_H;
            g.fill_vgradient(D2D_RECT_F { bottom: buttons_bottom, ..bg }, &edge_out);
        }
        // The status text: 12 px, centred in its row (~16 px line).
        let text_top = (self.chrome() && !solid).then(|| bg.bottom - status_h() / 2.0 - 8.0);
        let top = match (text_top, self.strip_cells_top()) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => match a.or(b) {
                Some(t) => t,
                None => return,
            },
        };
        if top < bg.bottom {
            let edge_in: Vec<_> = edge_out.iter().rev().map(|&(t, c)| (1.0 - t, c)).collect();
            g.fill_vgradient(D2D_RECT_F { top, ..bg }, &edge_in);
        }
    }

    /// The current file is online-only and on its way down: a download icon over its name, or where its
    /// cloud app has a thumbnail of it, that (`draw_stand_in`) with a small label at the foot.
    fn draw_downloading(&mut self, g: &Gfx) {
        if self.placeholder.is_some() {
            return;
        }
        let Some(percent) = self.viewer.downloading() else { return };
        let Some(name) = self.current_path().map(file_name) else { return };
        let says = if (1..100).contains(&percent) { format!("Downloading\u{2026} {percent}%") } else { "Downloading\u{2026}".to_string() };
        let a = self.image_area();
        let (cx, cy) = ((a.left + a.right) / 2.0, (a.top + a.bottom) / 2.0);
        if self.decoding_stand_in().is_some() {
            let raised = theme::raised();
            // As wide as its widest, so it doesn't twitch as the number changes.
            let w = (g.measure(&wide("Downloading\u{2026} 100%"), &g.fonts.body) + 46.0).ceil();
            let r = rect(g.snap(cx - w / 2.0), g.snap(a.bottom - 48.0), w, 32.0);
            ui::drag_card(g, r);
            g.text(&[0xF811], &g.fonts.body_icons, rect(r.left + 10.0, r.top, 16.0, 32.0), rgb(raised.icon), Align::Center);
            ui::label(g, &says, &g.fonts.body, rect(r.left + 34.0, r.top, w - 42.0, 32.0), rgb(raised.text), Align::Left);
            return;
        }
        let t = theme::t();
        let w = (a.right - a.left - 32.0).clamp(1.0, 520.0);
        g.text(&[0xF811], &g.fonts.hero_icons, rect(cx - 80.0, cy - 88.0, 160.0, 112.0), rgb(t.icon), Align::Center);
        ui::label(g, &name, &g.fonts.title, rect(cx - w / 2.0, cy + 32.0, w, 22.0), rgb(t.text), Align::Center);
        g.text(&wide(&says), &g.fonts.body, rect(cx - w / 2.0, cy + 60.0, w, 20.0), rgb(t.label), Align::Center);
    }

    /// "Can't display this file", and when the reason is a Windows extension that isn't installed, which one and
    /// a button to its Store page (as the Photos app does).
    fn draw_cant_display(&mut self, g: &Gfx) {
        let a = self.image_area();
        if self.viewer.held() {
            let (cx, cy) = ((a.left + a.right) / 2.0, (a.top + a.bottom) / 2.0);
            let w = (a.right - a.left - 32.0).clamp(1.0, 480.0);
            g.text(&wide("Couldn't download this file"), &g.fonts.title, rect(cx - w / 2.0, cy - 24.0, w, 22.0), rgb(theme::t().text), Align::Center);
            g.text(&wide("Check that you're online and your cloud storage app is running"), &g.fonts.body, rect(cx - w / 2.0, cy + 6.0, w, 20.0), rgb(theme::t().label), Align::Center);
            return;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else { return };
        if self.missing_extension.as_ref().is_none_or(|(p, _)| *p != path) {
            let ext = crate::store::missing_extension(format::sniff_file(&path));
            self.missing_extension = Some((path, ext));
        }
        let why = self.missing_extension.as_ref().and_then(|(_, e)| e.as_ref()).map(|e| e.why);
        let cy = (a.top + a.bottom) / 2.0;
        // Its decoder crashed or hung in a decode host (decodehost.rs): said so, Looker carried on.
        if let Some(crash) = self.viewer.current.as_ref().and_then(|(p, s)| crate::decodehost::crashed(p, *s)) {
            let cx = (a.left + a.right) / 2.0;
            let w = (a.right - a.left - 32.0).clamp(1.0, 480.0);
            g.text(&wide("Can't display this file"), &g.fonts.title, rect(cx - w / 2.0, cy - 24.0, w, 22.0), rgb(theme::t().text), Align::Center);
            g.text(&wide(crash), &g.fonts.body, rect(cx - w / 2.0, cy + 6.0, w, 20.0), rgb(theme::t().label), Align::Center);
            return;
        }
        let Some(why) = why else {
            g.text(&wide("Can't display this file"), &g.fonts.body, a, rgb(theme::t().label), Align::Center);
            return;
        };
        let cx = (a.left + a.right) / 2.0;
        let w = (a.right - a.left - 32.0).clamp(1.0, 480.0);
        g.text(&wide("Can't display this file"), &g.fonts.title, rect(cx - w / 2.0, cy - 60.0, w, 22.0), rgb(theme::t().text), Align::Center);
        g.text(&wide(why), &g.fonts.body, rect(cx - w / 2.0, cy - 30.0, w, 20.0), rgb(theme::t().label), Align::Center);
        let label = "Get it from the Microsoft Store";
        let bw = (g.measure(&wide(label), &g.fonts.body) + 32.0).ceil();
        let b = rect(g.snap(cx - bw / 2.0), g.snap(cy + 6.0), bw, 30.0);
        self.hits.add(Hit::GetExtension, b);
        let st = self.state(Hit::GetExtension, true);
        let fg = ui::button_frame(g, b, ui::Kind::Accent, &st);
        g.text(&wide(label), &g.fonts.body, b, fg, Align::Center);
    }

    pub(super) fn get_extension(&mut self) {
        if let Some((_, Some(e))) = &self.missing_extension {
            page::shell_open(&format!("ms-windows-store://pdp/?ProductId={}", e.product_id));
        }
    }

    /// The toast, menus, dialogs and tooltips, above everything. Returns whether any of them is moving.
    pub(super) fn draw_overlays(&mut self, g: &Gfx) -> bool {
        let mut moving = false;
        if self.explorer_shown() {
            moving |= self.draw_crumb_popup(g);
            moving |= self.draw_filter_pop(g);
        }
        // A tab dragged: its drop targets and itself, over the Inspectors too (app/panes.rs).
        moving |= self.draw_tab_drop(g);
        moving |= self.draw_drag_label(g);
        // Its Undo works until something else goes on the undo list, and it stays while the pointer is on it.
        let undo = self.toast.as_ref().and_then(|t| t.undo).map(|at| {
            let live = at == self.explorer.undo_at;
            (live, self.state(Hit::ToastUndo, live))
        });
        if self.hover == Some(Hit::ToastUndo)
            && let Some(t) = &mut self.toast
        {
            t.hold(false);
        }
        if let Some(t) = &self.toast {
            // Top middle of the whole window, in the toolbar's row (fullscreen: 16 in from the top); a player's
            // readout centred just above its seek bar.
            // Since 3.0.20.0: the window's top middle, just under the title bar's row; a video's toasts stay
            // in its toolbar's row, over the preview. One about the Inspector is over it too, but with a
            // video in there only its own readouts are: the list's (its sort) are the window's.
            let (w, _) = self.size_dip();
            let (top, mid) = if self.chrome() && self.video_shown() && (t.seek || !self.preview_below()) {
                let (l, r) = self.column_span();
                (self.toolbar_y() + (BUTTON_H - ui::Toast::H) / 2.0, (l + r) / 2.0)
            } else if t.inspector && self.preview_below() {
                let b = self.band();
                (self.toolbar_y() + (BUTTON_H - ui::Toast::H) / 2.0, (b.left + b.right) / 2.0)
            } else if self.chrome() {
                (TITLE_H + self.title_bar_h() + 4.0, w / 2.0)
            } else {
                (16.0, w / 2.0)
            };
            let mut at = (mid, top);
            if t.seek && self.video_shown() {
                if let Some(bar) = self.seek_bar_rect(g) {
                    let floor = self.viewport().top + 4.0;
                    at = ((bar.left + bar.right) / 2.0, (bar.top - 10.0 - ui::Toast::H).max(floor));
                }
            }
            // About a tab: over its files.
            if let Some(spot) = t.pane.and_then(|k| self.tab_toast_at(k, t.width(g))) {
                at = spot;
            }
            match t.phase() {
                ui::ToastPhase::Moving => {
                    let b = t.draw(g, at.0, at.1, w, undo.as_ref().map(|u| &u.1));
                    if let (Some(b), Some((true, _)), false) = (b, &undo, t.leaving()) {
                        self.hits.add(Hit::ToastUndo, b);
                    }
                    moving = true;
                }
                ui::ToastPhase::Holding(ms) => {
                    let b = t.draw(g, at.0, at.1, w, undo.as_ref().map(|u| &u.1));
                    if let (Some(b), Some((true, _))) = (b, &undo) {
                        self.hits.add(Hit::ToastUndo, b);
                    }
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_TOAST, ms, None);
                    }
                }
                ui::ToastPhase::Done => self.toast = None,
            }
        }
        self.draw_job_pills(g);
        // A submenu row under the pointer opens its menu beside it; another row of the menu closes it.
        let hovered = match self.hover {
            Some(Hit::MenuItem(i)) => Some(i),
            _ => None,
        };
        let hovered = hovered.filter(|_| !self.menu.as_ref().is_some_and(|(_, m)| m.held() || m.still.is_some()));
        let bounds = self.menu_bounds();
        if let Some((_, m)) = &mut self.menu {
            let still = m.still.is_some();
            let mut lit = |m: &mut ui::Menu<menus::Action>, sub: u8| {
                m.bar_lit = self.fades.hover(Hit::MenuThumb(sub), m.bar_held() || self.hover == Some(Hit::MenuThumb(sub)));
                for top in [false, true] {
                    let hit = Hit::MenuEdge(sub, top);
                    let lit = m.held_edge() == Some(top) || (self.pressed.is_none() && !still && self.hover == Some(hit));
                    m.edge_lit[top as usize] = self.fades.hover(hit, lit);
                }
            };
            for n in 0..=m.depth() {
                if let Some(s) = m.level_mut(n) {
                    lit(s, n as u8);
                }
            }
            // (Each submenu's rows count from another `MENU_SUB`.)
            if let Some(i) = hovered {
                let (n, i) = (i / ui::MENU_SUB, i % ui::MENU_SUB);
                if let Some(m) = m.level_mut(n) {
                    if !m.is_sub(i) {
                        m.close_sub();
                    } else if m.sub.as_ref().map(|s| s.0) != Some(i) {
                        m.open_sub(g, i, bounds);
                    }
                }
            } else if still {
                // The keys went on to another row.
                for n in 0..=m.depth() {
                    if let Some(m) = m.level_mut(n)
                        && m.sub.as_ref().is_some_and(|(i, s)| s.cursor.is_none() && m.cursor.is_some_and(|c| c != *i))
                    {
                        m.close_sub();
                    }
                }
            }
        }
        // Menus that closed, playing their opening backwards; never hit-tested.
        self.menus_out.retain(|m| !m.gone());
        moving |= !self.menus_out.is_empty();
        if let Some((_, m)) = &self.menu {
            self.hits.add(Hit::MenuSurface, m.bounds());
            if let Some((b, _)) = m.field_rects() {
                self.hits.add(Hit::MenuField, b);
            }
            for (i, r) in m.item_rects() {
                self.hits.add(Hit::MenuItem(i), r);
            }
            if let Some(r) = m.bar_rect() {
                self.hits.add(Hit::MenuThumb(0), r);
            }
            for (i, k, r) in m.swatch_rects() {
                self.hits.add(Hit::MenuSwatch(i, k), r);
            }
            for top in [false, true] {
                if let Some(r) = m.edge_rect(top) {
                    self.hits.add(Hit::MenuEdge(0, top), r);
                }
            }
            for n in 1..=m.depth() {
                let Some(s) = m.level(n) else { break };
                self.hits.add(Hit::MenuSurface, s.bounds());
                for (i, r) in s.item_rects() {
                    self.hits.add(Hit::MenuItem(n * ui::MENU_SUB + i), r);
                }
                if let Some(r) = s.bar_rect() {
                    self.hits.add(Hit::MenuThumb(n as u8), r);
                }
                for top in [false, true] {
                    if let Some(r) = s.edge_rect(top) {
                        self.hits.add(Hit::MenuEdge(n as u8, top), r);
                    }
                }
            }
            moving |= m.moving() || m.sub.as_ref().is_some_and(|(_, s)| s.moving());
        }
        // Everything open or closing, drawn in the menus' own window so it can reach past this one's edges
        // (app/menupopup.rs), else here.
        let union = |a: Option<D2D_RECT_F>, b: D2D_RECT_F| {
            Some(a.map_or(b, |a| D2D_RECT_F { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }))
        };
        let mut area = None;
        for m in &self.menus_out {
            area = union(area, m.drawn_bounds());
        }
        if let Some((_, m)) = &self.menu {
            area = union(area, m.drawn_bounds());
        }
        let hover_at = |n: usize| hovered.filter(|i| i / ui::MENU_SUB == n).map(|i| i % ui::MENU_SUB);
        let swatch = match self.hover {
            Some(Hit::MenuSwatch(i, k)) => Some((i, k)),
            _ => None,
        };
        let mon = self.menu_monitor();
        let menus = std::mem::take(&mut self.menus_out);
        let open = self.menu.take();
        // The filter menu's search box: a real text box (caret, selection, drags), drawn inside the menu's fade.
        let search = std::cell::RefCell::new(self.filter_field.take());
        let draw_field = |g: &Gfx, r: D2D_RECT_F| {
            if let Some(f) = search.borrow_mut().as_mut() {
                f.draw_text(g, r, theme::raised(), true, None);
            }
        };
        let draw = |g: &Gfx| {
            for m in &menus {
                m.draw(g, None, None);
            }
            if let Some((_, m)) = &open {
                m.draw_with(g, hover_at(0), swatch, &draw_field);
                for n in 1..=m.depth() {
                    if let Some(s) = m.level(n) {
                        s.draw(g, hover_at(n), None);
                    }
                }
            }
        };
        if !self.menus_in_popup(g, area.map(|a| (a, mon)), &draw) {
            draw(g);
        }
        self.menus_out = menus;
        self.menu = open;
        self.filter_field = search.into_inner();
        self.palette_behind(g);
        self.draw_dim(g);
        moving |= self.draw_palette(g);
        // The dialog just answered, playing its opening backwards; never hit-tested, nor there for a screen reader.
        if let Some(mut d) = self.dialog_closing.take().filter(|d| !d.gone()) {
            let (w, h) = self.size_dip();
            let texts = g.texts.borrow_mut().take();
            let layout = d.layout(g, rect(0.0, 0.0, w, h));
            d.draw(g, &layout, &[], 0.0, ui::State::IDLE, &[]);
            *g.texts.borrow_mut() = texts;
            self.dialog_closing = Some(d);
            moving = true;
        }
        if self.dialog.is_some() {
            let (w, h) = self.size_dip();
            let window = rect(0.0, 0.0, w, h);
            let layout = self.dialog.as_ref().map(|(_, d)| d.layout(g, window)).unwrap();
            if self.dialog.as_ref().is_some_and(|(k, _)| k.light_dismiss()) {
                self.hits.add(Hit::DialogOutside, window);
                self.hits.add(Hit::DialogSurface, layout.card);
            } else {
                self.hits.add(Hit::DialogSurface, window);
            }
            let mut states = Vec::new();
            for (i, r) in layout.buttons.iter().enumerate() {
                self.hits.add(Hit::DialogButton(i), *r);
                states.push(self.state(Hit::DialogButton(i), true));
            }
            let mut field_hover = 0.0;
            if let Some(r) = layout.field {
                self.hits.add(Hit::DialogField, r);
                field_hover = self.state(Hit::DialogField, true).hover;
            }
            if let Some(r) = layout.field_clear {
                self.hits.add(Hit::DialogFieldClear, r);
            }
            let clear = self.state(Hit::DialogFieldClear, true);
            let mut choice_states = Vec::new();
            for &(i, j, mut r) in &layout.choice_rows {
                // (A row scrolled out of sight can't be pressed.)
                if let Some((v, _)) = &layout.view {
                    r.top = r.top.clamp(v.top, v.bottom);
                    r.bottom = r.bottom.clamp(v.top, v.bottom);
                }
                if r.bottom > r.top {
                    self.hits.add(Hit::DialogChoice(i, j), r);
                }
                choice_states.push(self.state(Hit::DialogChoice(i, j), true));
            }
            if let Some((_, d)) = &mut self.dialog {
                self.caret_rect = d.draw(g, &layout, &states, field_hover, clear, &choice_states);
                moving |= d.moving();
            }
        }
        if let Some(t) = self.tooltip {
            if let (Some(text), Some(anchor)) = (self.tooltip_for(t), self.explorer_tip_anchor(t)) {
                let (w, h) = self.size_dip();
                ui::tooltip(g, &text, anchor, rect(0.0, 0.0, w, h));
            }
        }
        moving
    }
}

/// Turns the drawing `turns` quarter turns clockwise about (cx, cy). Exact, unlike a sin/cos of 90°.
fn quarter_turns(turns: u8, cx: f32, cy: f32) -> windows_numerics::Matrix3x2 {
    let (cos, sin) = match turns & 3 {
        1 => (0.0, 1.0),
        2 => (-1.0, 0.0),
        3 => (0.0, -1.0),
        _ => (1.0, 0.0),
    };
    turned(cos, sin, cx, cy)
}

/// A turn about (cx, cy) by the angle with this cosine and sine.
fn turned(cos: f32, sin: f32, cx: f32, cy: f32) -> windows_numerics::Matrix3x2 {
    windows_numerics::Matrix3x2 {
        M11: cos,
        M12: sin,
        M21: -sin,
        M22: cos,
        M31: cx - (cx * cos - cy * sin),
        M32: cy - (cx * sin + cy * cos),
    }
}

/// A fact on the status row. `give`: how soon it goes when the row is narrow (higher goes first; 0 stays). `main`:
/// a folded row still shows it (the type, the resolution or what stands for it, the size).
#[derive(Clone, PartialEq)]
pub(super) struct StatusPart {
    give: u8,
    main: bool,
    pub(super) text: String,
}

impl StatusPart {
    fn main(give: u8, text: String) -> StatusPart {
        StatusPart { give, main: true, text }
    }
    fn more(give: u8, text: String) -> StatusPart {
        StatusPart { give, main: false, text }
    }
}

/// Added to `StatusPart::give` for the details a folded row leaves out, so they all go before the ones it keeps.
const STATUS_MORE_GIVE: u8 = 10;
/// Before the status row's chevron.
const STATUS_MORE_GAP: f32 = 6.0;

/// What the status row's fit depends on (`App::status_fit`).
#[derive(PartialEq)]
pub(super) struct StatusKey {
    parts: Vec<StatusPart>,
    rank: Option<String>,
    span: u32,
    text: u32,
    dpi: u32,
    can_link: bool,
}

/// The status row as it fits (`App::status_row`), widths in DIPs from the row's left.
#[derive(Clone)]
pub(super) struct StatusRow {
    main: String,
    main_w: f32,
    /// What opening it out adds, each with its separator and its width; empty, and there's no chevron.
    more: Vec<(String, f32)>,
    /// The link's width, when there's room for it.
    link: Option<f32>,
}

impl StatusRow {
    /// Where the text ends, opened out this far (0 to 1).
    fn edge(&self, open: f32) -> f32 {
        self.main_w + self.more.iter().map(|(_, w)| w).sum::<f32>() * open
    }
    /// Where the link starts: 16 after the text, or past the chevron, their hover boxes 4 apart. With no link, where
    /// the row ends.
    fn link_x(&self, open: f32) -> f32 {
        let (chevron, gap) = if self.more.is_empty() { (0.0, 16.0) } else { (STATUS_MORE_GAP + STATUS_MORE_W, 10.0) };
        self.edge(open) + chevron + if self.link.is_some() { gap } else { 0.0 }
    }
}

/// The app icon's plate turned to `colour` and its eyes cut out, the title bar showing through (the
/// mark in the logo's colour, nothing inside it). The plate is the icon's commonest opaque colour, the eyes the
/// commonest one far from it (black or white, whichever the icon file has); each pixel's place between the two says
/// how much plate it is, which becomes its alpha.
pub(super) fn tinted_icon(g: &Gfx, i: &crate::imaging::Decoded, colour: u32) -> Option<ID2D1Bitmap1> {
    let mut px = i.frames[0].pixels.clone();
    let mut counts = std::collections::HashMap::new();
    for p in px.chunks_exact(4).filter(|p| p[3] == 255) {
        *counts.entry([p[0], p[1], p[2]]).or_insert(0u32) += 1;
    }
    let mut by_count: Vec<([u8; 3], u32)> = counts.into_iter().collect();
    by_count.sort_by(|a, b| b.1.cmp(&a.1));
    let plate = by_count.first().map_or([255, 255, 255], |(c, _)| *c);
    let far = |c: &[u8; 3]| (0..3).map(|k| (c[k] as i32 - plate[k] as i32).pow(2)).sum::<i32>() > 120 * 120;
    let eyes = by_count.iter().find(|(c, _)| far(c)).map_or([0, 0, 0], |(c, _)| *c);
    let d: [f32; 3] = std::array::from_fn(|k| plate[k] as f32 - eyes[k] as f32);
    let len2 = d.iter().map(|v| v * v).sum::<f32>().max(1.0);
    // BGRA, like the pixels.
    let to = [colour as u8 as f32, (colour >> 8) as u8 as f32, (colour >> 16) as u8 as f32];
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as f32;
        if a == 0.0 {
            continue;
        }
        // Premultiplied: back to straight to measure, then the plate's share as alpha.
        let k = ((0..3).map(|c| (p[c] as f32 * 255.0 / a - eyes[c] as f32) * d[c]).sum::<f32>() / len2).clamp(0.0, 1.0);
        let alpha = (a * k).round();
        for c in 0..3 {
            p[c] = (to[c] * alpha / 255.0).round().min(alpha) as u8;
        }
        p[3] = alpha as u8;
    }
    g.bitmap(i.width, i.height, &px).ok()
}

/// `path` in as much room as `fits` says there is: whole, else with folders after the drive left out ("F:\\…\\Day 1\\a.jpg"),
/// as few as will do, else the file's name alone (which the caller trims at its end).
fn fit_path(path: &Path, fits: impl Fn(&str) -> bool) -> String {
    let whole = path.display().to_string();
    if fits(&whole) {
        return whole;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let root: PathBuf = path.components().take_while(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)).collect();
    let folders: Vec<_> = path.parent().into_iter().flat_map(|p| p.components()).filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
    for skip in 1..=folders.len() {
        let mut p = root.join("\u{2026}");
        p.extend(&folders[skip..]);
        let s = p.join(&name).display().to_string();
        if fits(&s) {
            return s;
        }
    }
    name
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_long_path_loses_its_first_folders_and_keeps_the_name() {
        let p = Path::new("F:\\Photos\\2026\\Day 1\\a.jpg");
        let fit = |p: &Path, n: usize| fit_path(p, |s| s.chars().count() <= n);
        assert_eq!(fit(p, 99), "F:\\Photos\\2026\\Day 1\\a.jpg");
        assert_eq!(fit(p, 24), "F:\\\u{2026}\\2026\\Day 1\\a.jpg");
        assert_eq!(fit(p, 17), "F:\\\u{2026}\\Day 1\\a.jpg");
        assert_eq!(fit(p, 10), "F:\\\u{2026}\\a.jpg");
        assert_eq!(fit(p, 4), "a.jpg");
        assert_eq!(fit(Path::new("F:\\a.jpg"), 4), "a.jpg");
        assert_eq!(fit(Path::new("\\\\nas\\media\\one\\two\\a.jpg"), 23), "\\\\nas\\media\\\u{2026}\\two\\a.jpg");
    }
}
