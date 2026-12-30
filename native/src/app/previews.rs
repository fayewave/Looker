//! A preview per pane (2026-11-16 for two side by side; every pane since 2026-11-17): each pane's band is cut
//! out of one side of it (`Explorer::band_room`, the pane; `Settings::inspector_side`; its size a share of the pane's).
//!
//! The pane with the keys keeps its preview where the viewer always kept it, in `App`'s own fields, so every viewer
//! feature works on it unchanged. The other panes' wait in `Dual::bands` (each a `Band`: this `Preview` and the rest
//! of its state) and swap in with their pane (`App::swap_in_pane`, app/panes.rs): to draw
//! a band, for what arrives for it in the background (its decodes, rendered PDF pages, a 3D model, its folder's
//! listing) and when the keys move there. Each decode pool and page renderer is its own, so their results never
//! mix. Media plays in one preview at a time: the one losing the keys pauses.

use super::*;
use std::time::Instant;

/// One preview's own state: what `App` holds for the preview of the pane with the keys.
pub(super) struct Preview {
    viewer: Viewer,
    info: Option<FileInfo>,
    view: View,
    text: texttabs::TextDocs,
    edit: Option<edit::Edit>,
    edit_pending: Option<super::edit::EditPending>,
    turns: u8,
    turn_next: u8,
    turn_gone: bool,
    rotating: Option<PathBuf>,
    rotation_saved: bool,
    text_drag: Option<usize>,
    caret_rect: Option<D2D_RECT_F>,
    strip: strip::Strip,
    pending_folder: Option<PathBuf>,
    pending_cover: Option<PathBuf>,
    folder_watch: Option<(PathBuf, crate::explorer::Watcher)>,
    missing_extension: Option<(PathBuf, Option<crate::store::Extension>)>,
    placeholder: Option<Placeholder>,
    model: Option<model::ModelView>,
    video: Option<video::VideoView>,
    motion: Option<motionphoto::MotionPhoto>,
    motion_hold: Option<std::time::Instant>,
    motion_held: bool,
    motion_open: bool,
    motion_morph: (f32, f32, Option<std::time::Instant>),
    audio_view: Option<audio::AudioView>,
    archive: Option<archive::ArchiveView>,
    fade: Option<slideshow::Fade>,
    last_drawn: Option<(ID2D1Bitmap1, D2D_RECT_F, bool)>,
    trail: crate::trail::Trail,
    pdf_page: usize,
    renderer: crate::pages::Renderer,
    pages_wanted: bool,
    page_failed: std::collections::HashMap<(Key, usize), u8>,
    doc_sel: doctext::DocSel,
    page_entry: Option<document::PageEntry>,
    doc_thumb: Option<f32>,
    page_map: pagemap::PageMap,
    doc_find: Option<docfind::DocFind>,
    sheet: Option<sheetview::SheetView>,
    /// Its own clean view (app/clean.rs): a click on its photo hides its bars, not another preview's.
    clean_view: bool,
    clean_fade: crate::motion::Ease<1>,
    clean_k: f32,
    /// What its info card shows (the file's metadata, scroll); edits waiting stay the window's.
    card: info::Card,
}

impl Preview {
    pub(super) fn video_mut(&mut self) -> Option<&mut video::VideoView> {
        self.video.as_mut()
    }

    pub(super) fn film_playing(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.film_playing())
    }

    /// Its video can skip the coming vsync (`VideoView::can_wait`).
    pub(super) fn video_can_wait(&self, at: Instant) -> bool {
        self.video.as_ref().is_none_or(|v| v.can_wait(at))
    }

    /// An empty preview for a new pane: its own decode pool (two workers, in the window's colour space) and page
    /// renderer, half the window's cache.
    pub(super) fn new(app: &App) -> Box<Preview> {
        let pool = crate::decode::Pool::start(2);
        pool.set_window(app.hwnd);
        pool.set_space(app.viewer.pool.output().space.clone());
        let mut viewer = Viewer::new(app.hwnd, pool);
        viewer.own_timers();
        viewer.set_budget(((app.settings.cache_mb as usize) << 20) / 2);
        Box::new(Preview {
            viewer,
            info: None,
            view: View::new(),
            text: texttabs::TextDocs::new(),
            edit: None,
            edit_pending: None,
            turns: 0,
            turn_next: 0,
            turn_gone: false,
            rotating: None,
            rotation_saved: false,
            text_drag: None,
            caret_rect: None,
            strip: strip::Strip::new(),
            pending_folder: None,
            pending_cover: None,
            folder_watch: None,
            missing_extension: None,
            placeholder: None,
            model: None,
            video: None,
            motion: None,
            motion_hold: None,
            motion_held: false,
            motion_open: false,
            motion_morph: (0.0, 0.0, None),
            audio_view: None,
            archive: None,
            fade: None,
            last_drawn: None,
            trail: Default::default(),
            pdf_page: 0,
            renderer: crate::pages::Renderer::start(app.hwnd),
            pages_wanted: false,
            page_failed: Default::default(),
            doc_sel: Default::default(),
            page_entry: None,
            doc_thumb: None,
            page_map: Default::default(),
            doc_find: None,
            sheet: None,
            clean_view: false,
            clean_fade: crate::motion::Ease::at([1.0]),
            clean_k: 1.0,
            card: info::Card::new(),
        })
    }

    /// Trades places with the preview in `app`'s fields.
    pub(super) fn swap(&mut self, app: &mut App) {
        use std::mem::swap;
        swap(&mut self.viewer, &mut app.viewer);
        swap(&mut self.info, &mut app.info);
        swap(&mut self.view, &mut app.view);
        swap(&mut self.text, &mut app.text);
        swap(&mut self.edit, &mut app.edit);
        swap(&mut self.edit_pending, &mut app.edit_pending);
        swap(&mut self.turns, &mut app.turns);
        swap(&mut self.turn_next, &mut app.turn_next);
        swap(&mut self.turn_gone, &mut app.turn_gone);
        swap(&mut self.rotating, &mut app.rotating);
        swap(&mut self.rotation_saved, &mut app.rotation_saved);
        swap(&mut self.text_drag, &mut app.text_drag);
        swap(&mut self.caret_rect, &mut app.caret_rect);
        swap(&mut self.strip, &mut app.strip);
        swap(&mut self.pending_folder, &mut app.pending_folder);
        swap(&mut self.pending_cover, &mut app.pending_cover);
        swap(&mut self.folder_watch, &mut app.folder_watch);
        swap(&mut self.missing_extension, &mut app.missing_extension);
        swap(&mut self.placeholder, &mut app.placeholder);
        swap(&mut self.model, &mut app.model);
        swap(&mut self.video, &mut app.video);
        swap(&mut self.motion, &mut app.motion);
        swap(&mut self.motion_hold, &mut app.motion_hold);
        swap(&mut self.motion_held, &mut app.motion_held);
        swap(&mut self.motion_open, &mut app.motion_open);
        swap(&mut self.motion_morph, &mut app.motion_morph);
        swap(&mut self.audio_view, &mut app.audio_view);
        swap(&mut self.archive, &mut app.archive);
        swap(&mut self.fade, &mut app.fade);
        swap(&mut self.last_drawn, &mut app.last_drawn);
        swap(&mut self.trail, &mut app.trail);
        swap(&mut self.pdf_page, &mut app.pdf_page);
        swap(&mut self.renderer, &mut app.renderer);
        swap(&mut self.pages_wanted, &mut app.pages_wanted);
        swap(&mut self.page_failed, &mut app.page_failed);
        swap(&mut self.doc_sel, &mut app.doc_sel);
        swap(&mut self.page_entry, &mut app.page_entry);
        swap(&mut self.doc_thumb, &mut app.doc_thumb);
        swap(&mut self.page_map, &mut app.page_map);
        swap(&mut self.doc_find, &mut app.doc_find);
        swap(&mut self.sheet, &mut app.sheet);
        swap(&mut self.clean_view, &mut app.clean_view);
        swap(&mut self.clean_fade, &mut app.clean_fade);
        swap(&mut self.clean_k, &mut app.clean_k);
        self.card.swap_view(&mut app.info_card);
    }

    /// Its folder is being watched for changes (the folder timer runs for it too).
    pub(super) fn watching(&self) -> bool {
        self.folder_watch.is_some()
    }

    /// It's on a text file (the text timer runs for it too).
    pub(super) fn text_shown(&self) -> bool {
        self.text.shown
    }

    /// Its unsaved text goes into the stash: its pane or the window is closing.
    pub(super) fn close_text(&mut self) {
        self.text.close();
    }

    /// Its colour space follows the window's.
    pub(super) fn set_space(&self, space: crate::colour::Space) {
        self.viewer.pool.set_space(space);
    }
}

impl Drop for Preview {
    /// Its pane closed (or the window): its decode workers end (the renderer stops in its own Drop).
    fn drop(&mut self) {
        self.viewer.pool.stop();
    }
}

/// A column's preview while the pane with the keys is in another column (app/panes.rs): its `Preview`, and what of
/// it lives in the settings' and the explorer's own fields for the column with the keys (open or closed, its height,
/// info card and strip, how far its band is up, its span, a drag of its edge).
pub(super) struct Band {
    /// Its column: the key of the pane at its bottom.
    pub col: u64,
    pub preview: Box<Preview>,
    pub closed: bool,
    pub panels: crate::settings::Panels,
    slides: (ui::Slide, ui::Slide),
    pub full: crate::motion::Ease<1>,
    pub band_room: Option<D2D_RECT_F>,
    pub auto_side: crate::settings::InspectorSide,
    preview_drag: Option<(f32, f32)>,
    preview_settle: Option<crate::motion::Settle>,
}

impl Band {
    /// A new column's preview: closed, with the panels the pane with the keys has.
    pub(super) fn new(app: &App, col: u64) -> Band {
        Band {
            col,
            preview: Preview::new(app),
            closed: true,
            panels: crate::settings::Panels::of(&app.settings),
            slides: (ui::Slide::new(app.settings.info_visible), ui::Slide::new(app.settings.strip_visible)),
            full: crate::motion::Ease::at([1.0]).over(super::explorer::EDGE_SECS),
            band_room: None,
            auto_side: crate::settings::InspectorSide::Bottom,
            preview_drag: None,
            preview_settle: None,
        }
    }

    /// As saved: open or closed, its panels.
    pub(super) fn set_saved(&mut self, closed: bool, panels: crate::settings::Panels) {
        self.closed = closed;
        self.panels = panels;
        self.full = crate::motion::Ease::at([if closed { 1.0 } else { 0.0 }]).over(super::explorer::EDGE_SECS);
        self.slides = (ui::Slide::new(panels.info_visible), ui::Slide::new(panels.strip_visible));
    }

    /// Which side of its list its Inspector is on.
    pub(super) fn side(&self) -> crate::settings::InspectorSide {
        self.panels.side.or(self.auto_side)
    }

    /// Its info card and strip move on a frame. True while one is moving.
    pub(super) fn step_slides(&mut self) -> bool {
        let (info, strip) = &mut self.slides;
        let mut moving = false;
        for s in [info, strip] {
            s.step();
            moving |= s.moving();
            s.settle();
        }
        moving
    }

    /// Trades places with the preview of the column with the keys (`app`'s fields).
    pub(super) fn swap(&mut self, app: &mut App) {
        use std::mem::swap;
        swap(&mut app.explorer.full, &mut self.full);
        swap(&mut app.explorer.band_room, &mut self.band_room);
        swap(&mut app.explorer.auto_side, &mut self.auto_side);
        swap(&mut app.explorer.preview_drag, &mut self.preview_drag);
        swap(&mut app.explorer.preview_settle, &mut self.preview_settle);
        swap(&mut app.settings.preview_closed, &mut self.closed);
        // Each preview's own height, info card and strip (resizing or opening one changed both).
        self.panels.swap_with(&mut app.settings);
        swap(&mut app.slides.info, &mut self.slides.0);
        swap(&mut app.slides.strip, &mut self.slides.1);
        self.preview.swap(app);
    }
}

impl App {
    /// Band `j` (another pane's preview) is open (or opening, or closing) under its pane, browsing.
    pub(super) fn band_shown(&self, j: usize) -> bool {
        self.preview_below() && self.edit.is_none() && self.dual.as_ref().and_then(|d| d.bands.get(j)).is_some_and(|b| b.full.value(Instant::now())[0] < 1.0)
    }

    /// Band `j`'s rect as last laid out (None: closed).
    pub(super) fn band_rect(&self, j: usize) -> Option<D2D_RECT_F> {
        if !self.band_shown(j) {
            return None;
        }
        let b = self.dual.as_ref()?.bands.get(j)?;
        let room = b.band_room?;
        let gone = b.full.value(Instant::now())[0];
        let panels = crate::settings::Panels { side: b.side(), ..b.panels };
        Some(super::explorer::band_at(panels.side, room, self.band_size_in(&panels, room), 1.0 - gone))
    }

    /// Every other column's band shown, as last laid out.
    pub(super) fn band_rects(&self) -> Vec<D2D_RECT_F> {
        let n = self.dual.as_ref().map_or(0, |d| d.bands.len());
        (0..n).filter_map(|j| self.band_rect(j)).collect()
    }

    /// Runs `f` for each other column's band shown, drawn as the one being drawn: its bottom pane and its preview
    /// swapped in, none of this pane's hover, presses or menu, that pane's fades; whatever it hits folds into one
    /// `Hit::OtherPane` over its band (a press there gives that pane the keys first, then lands as in the live one).
    /// True if any `f` was.
    pub(super) fn draw_other_bands(&mut self, mut f: impl FnMut(&mut App) -> bool) -> bool {
        let n = self.dual.as_ref().map_or(0, |d| d.bands.len());
        let mut any = false;
        for j in 0..n {
            let Some(i) = self.dual.as_ref().and_then(|d| d.band_pane(j)) else { continue };
            if !self.band_shown(j) {
                if let Some(d) = self.dual.as_mut() {
                    d.parked[i].set_band_hits(Vec::new());
                }
                continue;
            }
            let Some(mut d) = self.dual.take() else { break };
            let hover_i = d.hover.filter(|(k, _)| *k == i).map(|(_, h)| h);
            self.swap_in_pane(&mut d, i);
            std::mem::swap(&mut self.fades, d.parked[i].fades_mut());
            self.dual = Some(d);
            let (hover, pressed, menu, focused) = (self.hover.take(), self.pressed.take(), self.menu.take(), self.explorer.focused);
            // What the pointer is over in it (that pane's hover, from the hits it drew last frame).
            self.hover = if hover == Some(Hit::OtherPane(i as u8)) && menu.is_none() { hover_i } else { None };
            self.explorer.focused = false;
            self.drawing_other = true;
            self.other_band = true;
            let n = self.hits.len();
            any |= f(self);
            let band = self.photo_layer();
            let own = self.hits.items()[n..].to_vec();
            self.hits.truncate(n);
            self.hits.add(Hit::OtherPane(i as u8), band);
            self.drawing_other = false;
            self.other_band = false;
            (self.hover, self.pressed, self.menu) = (hover, pressed, menu);
            self.explorer.focused = focused;
            let Some(mut d) = self.dual.take() else { break };
            d.parked[i].set_band_hits(own);
            std::mem::swap(&mut self.fades, d.parked[i].fades_mut());
            self.swap_in_pane(&mut d, i);
            self.dual = Some(d);
        }
        any
    }
}
