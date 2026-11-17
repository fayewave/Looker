//! Two previews: with two panes side by side, each has a preview of its own under its list.
//!
//! The pane with the keys keeps its preview where the viewer always kept it, in `App`'s own fields, so every
//! viewer feature works on it unchanged. The other pane's waits in `Dual::preview` (this `Preview`) and swaps in
//! with that pane (`App::swap_whole`, used by `focus_other`, `with_other` and the other pane's drawing): to draw
//! its band, for what arrives for it in the background (its decodes, rendered PDF pages, a 3D model, its folder's
//! listing) and when the keys move there. Its decode pool and page renderer are its own, so their results never
//! mix with the other preview's. Media plays in one preview at a time: the one losing the keys pauses.

use super::*;
use std::time::Instant;

/// One preview's own state: what `App` holds for the preview of the pane with the keys.
pub(super) struct Preview {
    viewer: Viewer,
    info: Option<FileInfo>,
    view: View,
    text: texttabs::TextDocs,
    edit: Option<edit::Edit>,
    edit_pending: Option<(PathBuf, std::time::Instant)>,
    turns: u8,
    saving_rotation: bool,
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
    page_failed: std::collections::HashSet<(Key, usize)>,
    /// What its info card shows (the file's metadata, scroll); edits waiting stay the window's.
    card: info::Card,
}

impl Preview {
    /// An empty preview for a new pane: its own decode pool (two workers, in the window's colour space) and page
    /// renderer, half the window's cache.
    pub(super) fn new(app: &App) -> Box<Preview> {
        let pool = crate::decode::Pool::start(2);
        pool.set_window(app.hwnd);
        pool.set_space(app.viewer.pool.output().space.clone());
        let mut viewer = Viewer::new(app.hwnd, pool);
        viewer.anim_timer = crate::viewer::TIMER_ANIM2;
        viewer.stale_timer = crate::viewer::TIMER_STALE2;
        viewer.set_budget(((app.settings.cache_mb as usize) << 20) / 2);
        Box::new(Preview {
            viewer,
            info: None,
            view: View::new(),
            text: texttabs::TextDocs::new(),
            edit: None,
            edit_pending: None,
            turns: 0,
            saving_rotation: false,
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
        swap(&mut self.saving_rotation, &mut app.saving_rotation);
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
        self.card.swap_view(&mut app.info_card);
    }

    /// Its folder is being watched for changes (the folder timer runs for it too).
    pub(super) fn watching(&self) -> bool {
        self.folder_watch.is_some()
    }

    /// The 3D model it's loading is `path`.
    pub(super) fn loads_model(&self, path: &Path) -> bool {
        self.model.as_ref().is_some_and(|m| m.path == path)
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

impl App {
    /// The other pane's whole state (its list and its preview) trades places with the pane with the keys'.
    pub(super) fn swap_whole(&mut self, d: &mut super::panes::Dual) {
        super::explorer::swap_pane(&mut self.explorer, &mut d.other);
        // (`self.dual` is out while this runs: whether the panes share comes from `d`.)
        if self.view_only || !d.across {
            return;
        }
        std::mem::swap(&mut self.explorer.full, &mut d.other.full);
        std::mem::swap(&mut self.explorer.band_span, &mut d.other.band_span);
        std::mem::swap(&mut self.explorer.preview_drag, &mut d.other.preview_drag);
        std::mem::swap(&mut self.explorer.preview_settle, &mut d.other.preview_settle);
        std::mem::swap(&mut self.settings.preview_closed, &mut d.other_closed);
        // Each preview's own height, info card and strip (resizing or opening one changed both).
        d.other_panels.swap_with(&mut self.settings);
        std::mem::swap(&mut self.slides.info, &mut d.other_slides.0);
        std::mem::swap(&mut self.slides.strip, &mut d.other_slides.1);
        d.preview.swap(self);
    }

    /// Both panes show the window's one preview: a Looker View window's card split in two, or two panes stacked
    /// (one band under both). 2026-11-17: the panes' own previews swapped what was showing away for the
    /// other pane's, empty one. Each pane keeps its own list; the other pane's `Preview` sits unused.
    pub(super) fn shared_preview(&self) -> bool {
        self.view_only || self.dual.as_ref().is_some_and(|d| !d.across)
    }

    /// `with_other` for the other pane's preview (what arrives for it in the background): nothing when the panes
    /// share one (`shared_preview`), which the pane with the keys already handled.
    pub(super) fn with_other_preview<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if self.shared_preview() {
            return None;
        }
        self.with_other(f)
    }

    /// The other pane's preview is open (or opening, or closing) under it: two panes side by side, browsing.
    pub(super) fn other_band_shown(&self) -> bool {
        self.preview_below()
            && self.edit.is_none()
            && self.dual.as_ref().is_some_and(|d| !d.closing_now() && d.across && d.other.full.value(Instant::now())[0] < 1.0)
    }

    /// The preview's band under the other pane, as last laid out (None: closed, or no other pane beside this one).
    pub(super) fn other_band_rect(&self) -> Option<D2D_RECT_F> {
        if !self.other_band_shown() {
            return None;
        }
        let d = self.dual.as_ref()?;
        let (l, r) = d.other.band_span?;
        let (_, h) = self.size_dip();
        let gone = d.other.full.value(Instant::now())[0];
        let top = (h - self.other_band_h() * (1.0 - gone)).round();
        Some(D2D_RECT_F { left: l, top, right: r, bottom: h })
    }

    /// Runs `f` with the other pane's preview drawn as the one being drawn: its pane and preview swapped in, none
    /// of this pane's hover, presses or menu, its own fades; whatever it hits folds into one `Hit::OtherPane` over
    /// its band (a press there gives that pane the keys first, then lands as in the live one).
    pub(super) fn draw_other_band<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if !self.other_band_shown() {
            if let Some(d) = self.dual.as_mut() {
                d.other_band_hits.clear();
            }
            return None;
        }
        let mut d = self.dual.take()?;
        self.swap_whole(&mut d);
        d.live_first = !d.live_first;
        std::mem::swap(&mut self.fades, d.fades_mut());
        self.dual = Some(d);
        let (hover, pressed, menu, focused) = (self.hover.take(), self.pressed.take(), self.menu.take(), self.explorer.focused);
        // What the pointer is over in it (the other pane's hover, from the hits it drew last frame).
        self.hover = if hover == Some(Hit::OtherPane) && menu.is_none() { self.dual.as_ref().and_then(|d| d.other_hover) } else { None };
        self.explorer.focused = false;
        self.drawing_other = true;
        self.other_band = true;
        let n = self.hits.len();
        let out = f(self);
        let band = self.photo_layer();
        let own = self.hits.items()[n..].to_vec();
        self.hits.truncate(n);
        self.hits.add(Hit::OtherPane, band);
        self.drawing_other = false;
        self.other_band = false;
        (self.hover, self.pressed, self.menu) = (hover, pressed, menu);
        self.explorer.focused = focused;
        let mut d = self.dual.take().unwrap();
        d.other_band_hits = own;
        std::mem::swap(&mut self.fades, d.fades_mut());
        d.live_first = !d.live_first;
        self.swap_whole(&mut d);
        self.dual = Some(d);
        Some(out)
    }
}
