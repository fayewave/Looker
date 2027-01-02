//! Window messages: the custom frame (caption removal, hit-testing, caption buttons), pointer and keyboard
//! input, timers, and the cross-thread notifications from the decode pool and the folder lister.

use super::*;

/// How far a wheel notch scrolls a document's pages, in DIPs (120 too strong, 60 too weak).
const DOC_WHEEL_STEP: f64 = 80.0;

impl App {
    // --- Window messages ----------------------------------------------------------------------------

    pub(super) fn dip_from_lparam(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale(), y / self.scale())
    }

    /// Where a pointer zoom aims, in image-area coordinates: the pointer, or the middle (Settings).
    pub(super) fn zoom_anchor(&self, x: f32, y: f32) -> (f64, f64) {
        let a = self.image_area();
        if self.settings.zoom_center {
            (((a.right - a.left) / 2.0) as f64, ((a.bottom - a.top) / 2.0) as f64)
        } else {
            ((x - a.left) as f64, (y - a.top) as f64)
        }
    }

    pub(super) fn screen_to_dip(&self, lp: LPARAM) -> (f32, f32) {
        let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        (pt.x as f32 / self.scale(), pt.y as f32 / self.scale())
    }

    pub(super) fn set_hover(&mut self, h: Option<Hit>) {
        if self.hover != h {
            self.hover = h;
            self.hide_tooltip();
            // A row's or a tab's tooltip depends on what's cut off, known once it's drawn: its timer always starts.
            let maybe = matches!(h, Some(Hit::ExplorerRow(_) | Hit::Tab(_)));
            if (maybe || h.and_then(|h| self.tooltip_for(h)).is_some()) && self.menu.is_none() {
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_TOOLTIP, ui::TOOLTIP_DELAY_MS, None);
                }
            }
            self.invalidate();
        }
    }

    pub(super) fn hide_tooltip(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP);
        }
        if self.tooltip.take().is_some() {
            self.invalidate();
        }
    }

    /// Keys while a menu is open: it has them all (arrows, Enter, Escape), like a WinUI flyout.
    fn menu_key(&mut self, vk: VIRTUAL_KEY) {
        self.menu_keys_used();
        if self.filter_menu_key(vk) {
            return;
        }
        // The submenu the keys are in, how many in from the menu (0: the menu itself).
        let at = self.menu.as_ref().map_or(0, |(_, m)| m.key_level());
        match vk {
            // Escape or Left closes an open submenu first.
            VK_ESCAPE | VK_LEFT if at > 0 => {
                if let Some(m) = self.menu.as_mut().and_then(|(_, m)| m.level_mut(at - 1)) {
                    m.close_sub();
                }
                self.invalidate();
            }
            VK_ESCAPE => self.close_menu(),
            VK_UP | VK_DOWN => {
                if let Some(m) = self.menu.as_mut().and_then(|(_, m)| m.level_mut(at)) {
                    m.move_cursor(vk == VK_DOWN);
                }
                self.invalidate();
            }
            // Right (or Enter) on a submenu row opens it with its first row picked.
            VK_RIGHT | VK_RETURN | VK_SPACE if self.menu.as_ref().and_then(|(_, m)| m.level(at)).is_some_and(|m| m.cursor.is_some_and(|c| m.is_sub(c))) => {
                let bounds = self.menu_bounds();
                if let (Some(m), Some(g)) = (self.menu.as_mut().and_then(|(_, m)| m.level_mut(at)), &self.gfx) {
                    if let Some(c) = m.cursor {
                        m.open_sub(g, c, bounds);
                        if let Some((_, s)) = &mut m.sub {
                            s.move_cursor(true);
                        }
                    }
                }
                self.invalidate();
            }
            VK_RETURN | VK_SPACE => {
                let pick = self.menu.as_ref().and_then(|(_, m)| m.level(at)?.cursor).map(|c| at * ui::MENU_SUB + c);
                if let Some(i) = pick {
                    self.activate_menu(i);
                }
            }
            _ => {}
        }
    }

    /// A box or the text editor has the keys (or something over the window that keeps them all).
    fn typing(&self) -> bool {
        self.dialog.is_some()
            || self.menu.is_some()
            || self.palette.is_some()
            || self.batch.is_some()
            || self.page_open()
            || self.page_entry.is_some()
            || self.explorer.field.is_some()
            || self.doc_find_focused()
            || self.archive_find_focused()
            || self.info_editing()
            || self.text_focused()
    }

    /// What is over the window with the keys: a menu, a dialog, the palette, the batch rename page, the colour picker.
    fn over_keys(&self) -> u8 {
        [self.menu.is_some(), self.dialog.is_some(), self.palette.is_some(), self.batch.is_some(), self.picker_live(), self.theme_list_live()].iter().enumerate().fold(0, |b, (i, &on)| b | (on as u8) << i)
    }

    /// Whole notches the wheel has turned (up is positive): a precision wheel or touchpad sends parts of one.
    fn notches(&mut self, delta: f64) -> i32 {
        if self.notch_acc * delta < 0.0 {
            self.notch_acc = 0.0;
        }
        self.notch_acc += delta;
        let n = (self.notch_acc / 120.0).trunc();
        self.notch_acc -= n * 120.0;
        n as i32
    }

    /// What's at a point gets bigger or smaller with Ctrl and the wheel.
    fn pinch_zooms(&self, x: f32, y: f32) -> bool {
        !self.page_open()
            && match self.hit(x, y) {
                Some(Hit::ExplorerList | Hit::ExplorerRow(_) | Hit::RowArrow(_) | Hit::RowSize(_) | Hit::GroupHead(_) | Hit::ColumnRow(..) | Hit::ColumnPane(_) | Hit::ColHeader(_) | Hit::ExplorerCard) => true,
                Some(Hit::SheetCard | Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll | Hit::SheetHScroll) => true,
                Some(Hit::TextView | Hit::TextScroll | Hit::TextHScroll | Hit::AudioWave | Hit::AudioScroll) => true,
                Some(Hit::Viewport | Hit::DocScroll) => self.viewer.current.is_some() && !self.folder_inspected(),
                _ => false,
            }
    }

    /// Something else took the mouse in the middle of a drag (Alt+Tab, a dialog, the right button): nothing goes on
    /// following the pointer. What was being resized or scrolled stays where it got to; what was being moved goes back.
    fn drop_drags(&mut self) {
        self.cancel_tab_drag();
        self.explorer.strip.drag = None;
        self.splitter_release();
        self.explorer.section_drag = None;
        self.explorer.side_row_drag = None;
        self.preset_drag = None;
        self.archive_release(true);
        self.text_drag = None;
        self.zoom_scrub = None;
        self.text_scroll_release();
        if let Some(tv) = self.text.cur_mut() {
            tv.drop_drag();
        }
        self.sheet_release();
        self.doc_scroll_release();
        self.page_map_scroll_release();
        self.doc_select_release();
        self.palette_edge_up();
        self.palette_thumb_up();
        self.popup_thumb_up();
        self.style_drag_end();
        self.motion_release();
        self.explorer.cols.hthumb = None;
        let steppers = [&mut self.ui_scale_drag, &mut self.text_size_drag];
        let mut changed = steppers.into_iter().fold(false, |c, d| d.take().is_some() | c);
        changed |= self.spacing_drag.take().is_some();
        changed |= self.volume_step_drag.take().is_some() | self.scroll_step_drag.take().is_some() | self.slide_drag.take().is_some();
        if changed || self.pressed == Some(Hit::VideoVolume) {
            settings::save(&self.settings);
        }
        self.pressed = None;
        self.invalidate();
    }

    /// The wheel over another pane does what it does over the one with the keys: its list, its Inspector, its document.
    fn wheel_other_pane(&mut self, i: usize, msg: u32, wp: WPARAM, lp: LPARAM) {
        let Some(hits) = self.dual.as_ref().and_then(|d| d.parked.get(i)).map(|p| p.all_hits()) else { return };
        self.with_parked(i, |a| {
            let was = std::mem::replace(&mut a.hits, hits);
            unsafe {
                a.handle(msg, wp, lp);
            }
            a.hits = was;
        });
        if wp.0 & 0x8 != 0 {
            // (A view changed there was saved with that pane's own panels for the window's.)
            settings::save(&self.settings);
        }
    }

    /// A key going down, wherever the keyboard is: each place it can be takes it or lets it go on to the next. `sys`: it
    /// came with Alt held (or is F10), so only a command can have it, never a text box or a list.
    fn key_down(&mut self, vk: VIRTUAL_KEY, sys: bool) -> Option<LRESULT> {
        let k = Chord::now(vk);
        // For the text boxes: AltGr, which types, is Ctrl+Alt (AltGr+V pasted, AltGr+Z undid).
        let (ctrl, shift) = (k.ctrl && !k.alt, k.shift);
        if vk == VK_ESCAPE && self.cancel_tab_drag() {
            return Some(LRESULT(0));
        }
        // Escape stops a drag of files wherever it began (out of an archive it closed the window).
        if vk == VK_ESCAPE && self.explorer.row_drag.as_ref().is_some_and(|d| d.active && d.external.is_none()) {
            self.pressed = None;
            unsafe {
                let _ = ReleaseCapture();
            }
            self.explorer.row_drag = None;
            self.invalidate();
            return Some(LRESULT(0));
        }
        // Held down, these go once.
        if self.key_held && [Cmd::Delete, Cmd::NewWindow, Cmd::Fullscreen, Cmd::CloseTab, Cmd::Slideshow, Cmd::Print].iter().any(|c| k.is(*c)) && !self.typing() {
            return Some(LRESULT(0));
        }
        if matches!(vk, VK_SHIFT | VK_CONTROL) && self.explorer.row_drag.as_ref().is_some_and(|d| d.active) {
            self.invalidate();
            return Some(LRESULT(0));
        }
        if self.picker_live() {
            self.picker_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.theme_list_live() {
            self.theme_list_key(vk);
            return Some(LRESULT(0));
        }
        if self.dialog.is_some() {
            self.dialog_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.batch.is_some() && self.menu.is_none() {
            self.batch_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.palette.is_some() {
            self.palette_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.page_entry.is_some() && self.menu.is_none() && !sys {
            self.page_entry_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.doc_find_focused() && self.menu.is_none() && !sys {
            self.doc_find_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        if self.archive_find_focused() && self.menu.is_none() && !sys {
            self.archive_find_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        // The command palette, over whatever menu is open (not over Settings).
        if k.is(Cmd::Palette) && !self.page_open() {
            self.open_palette();
            return Some(LRESULT(0));
        }
        if self.menu.is_some() {
            self.menu_key(vk);
            return Some(LRESULT(0));
        }
        self.hide_tooltip();
        // Find on a document: its find bar; next, previous and Escape for the bar while it's open.
        if !self.page_open() && self.doc_find_global_key(vk) {
            return Some(LRESULT(0));
        }
        if self.info_editing() && !self.page_open() && !sys {
            self.info_edit_key(vk, shift, ctrl);
            return Some(LRESULT(0));
        }
        // Undo and redo: the info card's edits on the photo shown, before the explorer's.
        if !self.page_open() && ((k.is(Cmd::Undo) && self.info_undo()) || (k.is(Cmd::Redo) && self.info_redo())) {
            return Some(LRESULT(0));
        }
        if self.text_focused() && !self.page_open() && self.text_key(k, vk, sys) {
            return Some(LRESULT(0));
        }
        if self.sheet_focused() && !self.page_open() && !sys && self.sheet_key(vk, shift, ctrl) {
            return Some(LRESULT(0));
        }
        // A new window (the text editor's Ctrl+N, a new document, went first).
        if k.is(Cmd::NewWindow) && !self.page_open() {
            self.new_window(None);
            return Some(LRESULT(0));
        }
        // Over a text file the zoom keys size its text (the still under it isn't shown).
        if self.text_shown() && !self.page_open() && self.text_zoom_key(k) {
            return Some(LRESULT(0));
        }
        if !self.page_open() {
            // A text box with the keys keeps them all: what it doesn't use (a letter, whose character
            // follows as WM_CHAR) mustn't reach the viewer's keys.
            if self.explorer.field.is_some() && !sys {
                self.explorer_field_key(vk, shift, ctrl);
                return Some(LRESULT(0));
            }
            if let Some(r) = self.explorer_key(k, vk, sys) {
                return Some(r);
            }
        }
        // A page has the keyboard to itself: Escape closes it, nothing else reaches the viewer.
        if self.page_open() {
            // Tab, and the control it's on (pagekeys.rs).
            if self.menu.is_none() && !sys && self.page_key(vk, shift, ctrl) {
                return Some(LRESULT(0));
            }
            // Its search box first, while it has the keys; Find gives it them.
            if self.find_focused() && self.menu.is_none() && !sys && self.find_key(vk, shift, ctrl) {
                return Some(LRESULT(0));
            }
            if k.is(Cmd::Find) {
                self.find_command();
                return Some(LRESULT(0));
            }
            if vk == VK_ESCAPE || k.is(Cmd::Settings) {
                self.close_page();
            }
            return Some(LRESULT(0));
        }
        if self.archive_key(vk, shift) || self.audio_key(vk) || self.video_key(k) || self.viewer_key(k) {
            return Some(LRESULT(0));
        }
        if sys {
            return None;
        }
        if self.archive_only {
            if vk == VK_ESCAPE {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return Some(LRESULT(0));
            }
            return None;
        }
        match vk {
            // Page Up / Down: a PDF's pages while there is one that way, else the top / bottom
            // of the explorer's list, else the folder's first / last photo.
            VK_PRIOR if self.page_count() > 1 && self.pdf_page > 0 => self.turn_page(-1),
            VK_NEXT if self.pdf_page + 1 < self.page_count() => self.turn_page(1),
            VK_PRIOR if self.explorer_shown() => self.explorer_jump(false),
            VK_NEXT if self.explorer_shown() => self.explorer_jump(true),
            VK_PRIOR => self.jump(false),
            VK_NEXT => self.jump(true),
            // Escape steps out: the slideshow, then fullscreen, then the window.
            VK_ESCAPE if self.slideshow.running => self.stop_slideshow(),
            VK_ESCAPE if self.clean() => self.set_clean(false),
            VK_ESCAPE if self.fullscreen.is_some() => self.toggle_fullscreen(),
            // A Looker View window only: an explorer window isn't closed by Escape (as File Explorer).
            VK_ESCAPE if self.view_only => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            VK_UP | VK_DOWN if self.explorer_shown() => {
                self.explorer_arrow(vk);
            }
            VK_RETURN if self.explorer_shown() => {
                if !self.explorer_enter() {
                    return None;
                }
            }
            VK_APPS => {
                let v = self.viewport();
                self.open_context_menu((v.left + v.right) / 2.0, (v.top + v.bottom) / 2.0);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// The viewer's commands, and the window's that nothing before them took. False for a key that's none of them.
    fn viewer_key(&mut self, k: Chord) -> bool {
        // An archive window has one file and no viewer: what acts on a photo has nothing to act on, and Delete and Rename
        // are for what's picked in the archive, never the archive itself.
        if self.archive_only && ![Cmd::Settings, Cmd::OpenFolder, Cmd::OpenFile, Cmd::Reveal, Cmd::CopyPath].iter().any(|c| k.is(*c)) {
            return false;
        }
        // Up and Down on their own go through the file list while there is one.
        if matches!(VIRTUAL_KEY(k.vk), VK_UP | VK_DOWN) && !k.ctrl && !k.alt && self.explorer_shown() {
            return false;
        }
        if k.is(Cmd::PrevFile) || k.is(Cmd::NextFile) {
            let (tool, d) = if k.is(Cmd::PrevFile) { (Tool::Previous, -1) } else { (Tool::Next, 1) };
            self.press_tool_by_key(tool);
            self.step(d);
        } else if k.is(Cmd::FirstFile) {
            self.jump(false);
        } else if k.is(Cmd::LastFile) {
            self.jump(true);
        } else if k.is(Cmd::Fullscreen) {
            self.toggle_fullscreen();
        } else if k.is(Cmd::Slideshow) {
            self.toggle_slideshow();
        } else if k.is(Cmd::PlayPause) {
            // Pauses a slideshow, else an animation.
            if !self.slideshow_play_pause() && self.viewer.toggle_animation_pause() {
                self.invalidate();
            }
        } else if k.is(Cmd::Fit) {
            self.act(Tool::Fit);
        } else if k.is(Cmd::ActualSize) {
            if self.photo_up() && !self.model_active() {
                let a = self.image_area();
                self.view.actual_size_at(((a.right - a.left) / 2.0) as f64, ((a.bottom - a.top) / 2.0) as f64);
                self.after_zoom();
            }
        } else if k.is(Cmd::ZoomIn) {
            self.act(Tool::ZoomIn);
        } else if k.is(Cmd::ZoomOut) {
            self.act(Tool::ZoomOut);
        } else if k.is(Cmd::Settings) {
            self.open_page();
        } else if k.is(Cmd::OpenFolder) {
            self.open_folder_dialog();
        } else if k.is(Cmd::OpenFile) {
            self.open_dialog();
        } else if k.is(Cmd::Reveal) {
            self.reveal();
        } else if k.is(Cmd::Explorer) {
            self.toggle_explorer();
        } else if k.is(Cmd::Preview) {
            if self.explorer_shown() || self.viewer.current.is_some() {
                self.toggle_preview();
            }
        } else if k.is(Cmd::Info) {
            self.toggle_info();
        } else if k.is(Cmd::Strip) {
            self.toggle_strip();
        } else if k.is(Cmd::Edit) {
            if self.can_edit() {
                self.begin_edit();
            }
        } else if k.is(Cmd::CopyPath) {
            self.copy_path();
        } else if k.is(Cmd::Copy) {
            // Text selected on a document is what it copies; else the picture, as before.
            if !(self.doc_has_selection() && self.copy_doc_text()) {
                self.copy_image();
            }
        } else if k.is(Cmd::SelectAll) {
            return self.doc_select_all();
        } else if k.is(Cmd::RotateRight) || k.is(Cmd::RotateLeft) {
            self.rotate_preview(k.is(Cmd::RotateRight));
        } else if k.is(Cmd::Print) {
            self.print_current();
        } else if k.is(Cmd::Save) {
            self.save_rotation();
            self.save_info_edits();
        } else if k.is(Cmd::Delete) {
            self.confirm_delete(true);
        } else if k.is(Cmd::Rename) {
            self.begin_rename(true);
        } else {
            return false;
        }
        true
    }

    pub(super) fn set_cap_hover(&mut self, c: Option<Caption>) {
        if self.cap_hover != c {
            self.cap_hover = c;
            self.invalidate();
        }
    }

    pub(super) unsafe fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        unsafe {
            if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
                keys::eat_char(false);
                keys::set_altgr(false);
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let k = Chord::now(vk);
                keys::set_altgr(k.ctrl && k.alt && types_char(self.hwnd));
                if msg == WM_SYSKEYDOWN && keys::alt_code(k, vk, lp.0 & (1 << 24) != 0, self.typing()) {
                    return None;
                }
            }
            // A zip or unzip's window (jobwindow.rs).
            if self.job.is_some() {
                if let Some(r) = self.job_message(msg, wp, lp) {
                    return Some(r);
                }
            }
            // A keybind being set in Settings takes the next key, whatever it is (keybinds.rs).
            if let Some(r) = self.keybind_message(msg, wp, lp) {
                return Some(r);
            }
            // The welcome takes the pointer and keys first (welcome.rs).
            if self.welcome.is_some() {
                if let Some(r) = self.welcome_message(msg, wp, lp) {
                    return Some(r);
                }
            }
            // Edit mode takes the pointer and keys first (edit.rs).
            if self.edit.is_some() {
                if let Some(r) = self.edit_message(msg, wp, lp) {
                    return Some(r);
                }
            }
            match msg {
                WM_NCCALCSIZE if wp.0 != 0 && self.fullscreen.is_none() => {
                    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    let top = params.rgrc[0].top;
                    DefWindowProcW(self.hwnd, msg, wp, lp);
                    params.rgrc[0].top = top;
                    if IsZoomed(self.hwnd).as_bool() {
                        params.rgrc[0].top += frame_px(self.dpi).1;
                    }
                    Some(LRESULT(0))
                }
                WM_NCHITTEST => {
                    let r = DefWindowProcW(self.hwnd, msg, wp, lp);
                    if r.0 as u32 != HTCLIENT || self.fullscreen.is_some() {
                        return Some(r);
                    }
                    let (x, y) = self.screen_to_dip(lp);
                    let (_, fy) = frame_px(self.dpi);
                    let border = fy as f32 / self.scale();
                    if !IsZoomed(self.hwnd).as_bool() && y < border {
                        let (w, _) = self.size_dip();
                        return Some(LRESULT(if x < border * 2.0 {
                            HTTOPLEFT
                        } else if x > w - border * 2.0 {
                            HTTOPRIGHT
                        } else {
                            HTTOP
                        } as isize));
                    }
                    // Clean view: the title bar and toolbar aren't there; a click anywhere is on the photo, but for the
                    // window's buttons while they stay. (An explorer window's title bar stays.)
                    let off_captions = self.settings.clean_hides_captions || ![Caption::Close, Caption::Max, Caption::Min].iter().any(|&c| contains(&self.caption_rect(c), x, y));
                    if off_captions && self.clean() && self.view_only {
                        return Some(LRESULT(HTCLIENT as isize));
                    }
                    for (c, ht) in [(Caption::Close, HTCLOSE), (Caption::Max, HTMAXBUTTON), (Caption::Min, HTMINBUTTON)] {
                        if contains(&self.caption_rect(c), x, y) {
                            return Some(LRESULT(ht as isize));
                        }
                    }
                    // The title bar's row, but for what the explorer has there (its tabs, the sidebar's edge).
                    // Over the other explorer pane (two showing), what it has there: its strip's empty space drags the
                    // window as the front pane's does (it took a press to focus it first).
                    let h = match self.hit(x, y) {
                        Some(Hit::OtherPane(_)) => self.other_pane_hit(x, y).or(Some(Hit::ExplorerCard)),
                        h => h,
                    };
                    if y < TITLE_H && matches!(h, None | Some(Hit::Viewport | Hit::ExplorerCard)) {
                        return Some(LRESULT(HTCAPTION as isize));
                    }
                    // Settings up: the title row still drags the window (a press there put Settings
                    // away). Its surface covers the window; the title bar's own controls are hit over it.
                    if y < TITLE_H && matches!(h, Some(Hit::PageSurface | Hit::BatchSurface)) && self.menu.is_none() {
                        return Some(LRESULT(HTCAPTION as isize));
                    }
                    // The sidebar folded to its icon strip: its empty space drags the window, as the title bar does.
                    if self.explorer.rail_folded && self.explorer_shown() && x < self.side_edge() && matches!(h, None | Some(Hit::Viewport | Hit::ExplorerCard)) {
                        return Some(LRESULT(HTCAPTION as isize));
                    }
                    // The toolbar's empty space between its buttons drags the window too, and
                    // the gap above the cards, unless something over it takes the click (a menu or dialog closing,
                    // Settings).
                    if y < TITLE_H + TOOLBAR_H
                        && matches!(self.hit(x, y), None | Some(Hit::Viewport))
                        && self.menu.is_none()
                        && self.dialog.is_none()
                        && !self.page_open()
                        && self.explorer.path_edit.is_none()
                    {
                        return Some(LRESULT(HTCAPTION as isize));
                    }
                    Some(LRESULT(HTCLIENT as isize))
                }
                WM_NCMOUSEMOVE => {
                    let c = caption_for(wp.0 as u32);
                    self.set_cap_hover(c);
                    self.set_hover(None);
                    if c.is_some() {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE | TME_NONCLIENT,
                            hwndTrack: self.hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        self.tracking = false;
                        return Some(LRESULT(0));
                    }
                    None
                }
                WM_NCMOUSELEAVE => {
                    self.set_cap_hover(None);
                    if self.cap_pressed.take().is_some() {
                        self.invalidate();
                    }
                    None
                }
                WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                    self.close_menu(); // (it stayed where it was as the window moved)
                    if let Some(c) = caption_for(wp.0 as u32) {
                        self.cap_pressed = Some(c);
                        self.invalidate();
                        return Some(LRESULT(0));
                    }
                    None
                }
                WM_NCLBUTTONUP => {
                    if let Some(c) = caption_for(wp.0 as u32) {
                        if self.cap_pressed.take() == Some(c) {
                            match c {
                                Caption::Min => {
                                    let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                                }
                                Caption::Max => {
                                    let _ = ShowWindow(self.hwnd, if self.maximized { SW_RESTORE } else { SW_MAXIMIZE });
                                }
                                Caption::Close => {
                                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                        self.invalidate();
                        return Some(LRESULT(0));
                    }
                    None
                }
                WM_MOUSEMOVE => {
                    let (x, y) = self.dip_from_lparam(lp);
                    if !self.tracking {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: self.hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        self.tracking = true;
                    }
                    self.set_cap_hover(None);
                    // The title bar's icon: a click opens Looker's menu, a drag moves the window.
                    if self.pressed == Some(Hit::TitleLogo) && (x - self.press_at.0).abs() + (y - self.press_at.1).abs() > 4.0 {
                        self.pressed = None;
                        let _ = ReleaseCapture();
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let lp = LPARAM(((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize));
                        SendMessageW(self.hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(lp));
                        return Some(LRESULT(0));
                    }
                    if self.text_drag.is_some() {
                        self.field_drag(x);
                    }
                    if self.palette_resizing().is_some() {
                        self.palette_edge_move(x, y);
                    }
                    self.palette_thumb_move(y);
                    self.popup_thumb_move(y);
                    self.popup_edge_move(y);
                    self.menu_pointer_moved(x, y);
                    self.menu_drag_move(y);
                    if self.info_card.drag.is_some() {
                        self.info_grip_drag(x);
                    }
                    if self.strip.drag.is_some() {
                        self.strip_grip_drag(y);
                    }
                    if self.explorer.drag.is_some() {
                        self.explorer_grip_drag(x);
                    }
                    if self.explorer.row_drag.is_some() && matches!(self.pressed, Some(Hit::ExplorerRow(_) | Hit::ArchiveRow(_))) {
                        self.explorer_row_drag(x, y);
                    }
                    if matches!(self.pressed, Some(Hit::ArchiveRow(_) | Hit::ArchiveList | Hit::ArchiveScroll(_) | Hit::ArchiveTreeGrip)) {
                        self.archive_pointer(x, y);
                    }
                    if matches!(self.pressed, Some(Hit::ArchiveCol(_) | Hit::ArchiveColEdge(_))) {
                        self.archive_heads_move(x);
                    }
                    if self.explorer.heads.drag.is_some() {
                        self.header_drag_move(x);
                    }
                    if self.explorer.side_row_drag.is_some() {
                        self.side_row_drag_move(y);
                    }
                    if self.explorer.marquee.is_some() {
                        self.marquee_move(x, y);
                    }
                    if self.explorer.section_drag.is_some() {
                        self.section_drag_move(y);
                    }
                    if self.explorer.strip.drag.is_some() {
                        self.tab_drag_move(x, y);
                    }
                    if self.splitter_held() {
                        self.splitter_drag(x, y);
                    }
                    if self.explorer.heads.resize.is_some() {
                        self.col_edge_drag(x);
                    }
                    if self.explorer.cols.resize.is_some() {
                        self.column_edge_drag(x);
                    }
                    if self.explorer.cols.hthumb.is_some() {
                        self.hthumb_move(x);
                    }
                    if self.explorer.thumb_drag.is_some() {
                        self.thumb_move(y);
                    }
                    if self.explorer.side_drag.is_some() {
                        self.sidebar_grip_drag(x);
                    }
                    if self.explorer.fly_drag.is_some() {
                        self.fly_grip_drag(x);
                    }
                    if self.explorer.preview_drag.is_some() {
                        self.preview_grip_move(x, y);
                    }
                    if self.pressed == Some(Hit::PageThumb) {
                        self.page_thumb_drag(y);
                    }
                    if matches!(self.pressed, Some(Hit::PickerSv | Hit::PickerHue)) {
                        self.picker_drag(x, y);
                    }
                    if self.video.is_some() {
                        self.video_pointer(x, y);
                    }
                    if self.pressed == Some(Hit::Viewport) {
                        self.motion_moved(x, y);
                    }
                    if self.doc_select_dragging() {
                        self.doc_select_move(x, y, wp.0 & 0x1 != 0);
                    }
                    if matches!(self.pressed, Some(Hit::AudioWave | Hit::AudioScroll)) {
                        self.audio_pointer(x);
                    }
                    if self.pressed == Some(Hit::Tool(Tool::Zoom)) {
                        self.zoom_scrub_move(x);
                    }
                    if self.pressed == Some(Hit::TextSizeStep(2)) {
                        self.text_size_drag_to(x);
                    }
                    if self.pressed == Some(Hit::SlideStep(2)) {
                        self.slideshow_drag_to(x);
                    }
                    if self.pressed == Some(Hit::VolumeStep(2)) {
                        self.volume_step_drag_to(x);
                    }
                    if matches!(self.pressed, Some(Hit::ScrollStep(_, 2))) {
                        self.scroll_drag_to(x);
                    }
                    if self.pressed == Some(Hit::UiScaleStep(2)) {
                        self.ui_scale_drag_to(x);
                    }
                    if self.pressed == Some(Hit::SpacingStep(2)) {
                        self.spacing_drag_to(x);
                    }
                    if matches!(self.pressed, Some(Hit::StyleStep(_, 2))) {
                        self.style_drag_to(x);
                    }
                    if matches!(self.pressed, Some(Hit::PresetRow(..))) {
                        self.preset_row_drag_to(y);
                    }
                    match self.pressed {
                        Some(Hit::TextView) => self.text_drag(x, y),
                        _ if self.sheet_dragging() => self.sheet_drag(x, y),
                        Some(Hit::TextScroll | Hit::TextHScroll) => self.text_scroll_drag(x, y),
                        Some(Hit::DocScroll) => self.doc_scroll_drag(y),
                        Some(Hit::PageMapScroll) => self.page_map_scroll_drag(y),
                        _ => {}
                    }
                    if let Some((px, py, moved)) = self.pan_drag {
                        // A few DIPs of slack, so a right-click that wobbles still opens the menu.
                        if moved || (x - px).abs() + (y - py).abs() > 4.0 {
                            self.model_drag(x - px, y - py, true);
                            self.pan_drag = Some((x, y, true));
                        }
                    }
                    if let Some((px, py)) = self.drag.filter(|_| self.model_active()) {
                        self.model_drag(x - px, y - py, GetKeyState(VK_SHIFT.0 as i32) < 0);
                        self.drag = Some((x, y));
                    } else if self.drag.is_some() && self.drag_moves_window() {
                        // Nothing to pan: past a few DIPs (a click still plays a video), the drag moves the window,
                        // handed to Windows as a drag on the title bar (snapping and all).
                        if (x - self.press_at.0).abs() + (y - self.press_at.1).abs() > self.click_slop() {
                            self.drag = None;
                            self.pressed = None;
                            let _ = ReleaseCapture();
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let lp = LPARAM(((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize));
                            SendMessageW(self.hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(lp));
                            return Some(LRESULT(0));
                        }
                    } else if self.drag.is_some() && self.video_holds_still() {
                        // Full screen, the video stays put.
                    } else if let Some((px, py)) = self.drag.filter(|_| {
                        // At the fit position a press must pull a few DIPs before it pans: a double-click that
                        // wobbled would nudge the image off fit, and the double-click would refit instead of
                        // going to 100 %.
                        !self.view.at_fit_position() || (x - self.press_at.0).abs() + (y - self.press_at.1).abs() > 4.0
                    }) {
                        self.view.pan((x - px) as f64, (y - py) as f64);
                        self.sync_page_to_view(); // dragging across a document moves the page bar along
                        self.drag = Some((x, y));
                        self.invalidate();
                    }
                    self.mouse = (x, y);
                    // A tab being dragged (to the other pane, a new one): nothing under it lights up
                    // (rows hovered under the drop targets).
                    let tab_dragging = self.explorer.strip.drag.as_ref().is_some_and(|d| d.active);
                    let h = if tab_dragging { None } else { self.hit(x, y) };
                    self.set_hover(h);
                    self.other_pane_hover(x, y);
                    self.menu_bar_hover();
                    // The waveform's pointer line follows the pointer: playing, the vsync redraws it anyway;
                    // stopped, only this does (it froze and jumped otherwise).
                    if matches!(self.hover, Some(Hit::AudioWave)) {
                        self.invalidate();
                    }
                    self.explorer_tip_moved(x, y);
                    Some(LRESULT(0))
                }
                WM_MOUSELEAVE => {
                    self.tracking = false;
                    // Onto the menus' popup: still "over" the window (the popup hands its moves on, app/menupopup.rs).
                    if self.pointer_over_menu_popup() {
                        return Some(LRESULT(0));
                    }
                    // Test hook: a posted move's hover stays (the real pointer elsewhere ends it at once otherwise),
                    // so a capture can show it.
                    if super::multi::test_run() && std::env::var_os("LOOKER_TEST_KEEP_HOVER").is_some() {
                        self.tracking = true;
                        return Some(LRESULT(0));
                    }
                    if self.video.is_some() {
                        self.invalidate(); // a playing video's bar goes
                    }
                    self.set_hover(None);
                    self.other_pane_hover(0.0, 0.0); // hover is None now: clears the other pane's
                    self.hide_tooltip();
                    Some(LRESULT(0))
                }
                WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                    if matches!(self.hover, Some(Hit::Viewport)) && self.video_hides_cursor() {
                        SetCursor(None);
                        return Some(LRESULT(1));
                    }
                    // Outside an edit's crop frame: the photo turns.
                    if matches!(self.hover, Some(Hit::EditRotate)) || self.pressed == Some(Hit::EditRotate) {
                        if let Some(c) = super::edit::rotate_cursor() {
                            SetCursor(Some(c));
                            return Some(LRESULT(1));
                        }
                    }
                    // Over the pane without the keys, the cursor is what it would be there: its own hits (they all
                    // fold into `Hit::OtherPane` for the press that focuses it first).
                    let hover = match self.hover {
                        Some(Hit::OtherPane(_)) => {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let _ = ScreenToClient(self.hwnd, &mut pt);
                            self.other_pane_hit(pt.x as f32 / self.scale(), pt.y as f32 / self.scale()).or(self.hover)
                        }
                        h => h,
                    };
                    // As VEIL's screenshot app: a hand over anything that clicks.
                    let cursor = match self.palette_resizing().map(Hit::PaletteEdge).or(hover) {
                        // The zoom level drags left and right (all the way through a drag, wherever the pointer goes).
                        _ if self.zoom_scrub.is_some_and(|(_, moved)| moved) => IDC_SIZEWE,
                        Some(Hit::PaletteEdge(2)) => IDC_SIZENS,
                        Some(Hit::PaletteEdge(3)) => IDC_SIZENESW,
                        Some(Hit::PaletteEdge(4)) => IDC_SIZENWSE,
                        Some(Hit::PaletteEdge(_)) => IDC_SIZEWE,
                        Some(Hit::Viewport) if self.doc_ibeam() => IDC_IBEAM,
                        Some(Hit::Tool(Tool::Page)) if self.page_entry.is_some() => IDC_IBEAM,
                        Some(Hit::DocFindField | Hit::ArchiveFind) => IDC_IBEAM,
                        Some(Hit::Tool(Tool::Zoom)) if self.tool_enabled(Tool::Zoom) => IDC_SIZEWE,
                        Some(Hit::InfoGrip | Hit::ExplorerGrip | Hit::ColEdge(_) | Hit::ArchiveColEdge(_) | Hit::ColumnEdge(_) | Hit::SidebarGrip | Hit::FlyoutGrip | Hit::ArchiveTreeGrip) => IDC_SIZEWE,
                        Some(Hit::PaneSplitter(i)) => if self.splitter_across(i) { IDC_SIZEWE } else { IDC_SIZENS },
                        Some(Hit::PreviewGrip) => if self.grip_across(None) { IDC_SIZEWE } else { IDC_SIZENS },
                        Some(Hit::OtherPreviewGrip(i)) => if self.grip_across(Some(i)) { IDC_SIZEWE } else { IDC_SIZENS },
                        Some(Hit::MenuEdge(..)) if self.menu_pointer_still() => IDC_ARROW,
                        Some(Hit::StripGrip | Hit::MenuEdge(..) | Hit::CrumbPopupEdge) => IDC_SIZENS,
                        Some(Hit::EditCrop(0)) => IDC_SIZEALL,
                        Some(Hit::EditCrop(1 | 5)) => IDC_SIZENWSE,
                        Some(Hit::EditCrop(3 | 7)) => IDC_SIZENESW,
                        Some(Hit::EditCrop(2 | 6)) => IDC_SIZENS,
                        Some(Hit::EditCrop(4 | 8)) => IDC_SIZEWE,
                        Some(Hit::SideHeader(_)) => IDC_SIZEALL,
                        Some(Hit::Crumb(i)) if self.last_crumb() == Some(i) => IDC_IBEAM,
                        Some(Hit::DialogField | Hit::BatchField(_) | Hit::PaletteField | Hit::MenuField | Hit::FindBox | Hit::KeyFind | Hit::FileTypeBox | Hit::ExplorerFilter | Hit::ExplorerRename | Hit::ExplorerPath | Hit::CrumbArea | Hit::TextView | Hit::TextField(_) | Hit::InfoField) => IDC_IBEAM,
                        Some(Hit::Tool(t)) if self.tool_enabled(t) => IDC_HAND,
                        _ if self.text_size_drag.is_some() || self.ui_scale_drag.is_some() || self.spacing_drag.is_some() || self.slide_drag.is_some() || self.volume_step_drag.is_some() || self.scroll_step_drag.is_some() => IDC_SIZEWE,
                        Some(Hit::TextSizeStep(2) | Hit::UiScaleStep(2) | Hit::SpacingStep(2) | Hit::SlideStep(2) | Hit::VolumeStep(2) | Hit::ScrollStep(_, 2) | Hit::StyleStep(_, 2)) => IDC_SIZEWE,
                        Some(h) if h.clicks() => IDC_HAND,
                        _ => IDC_ARROW,
                    };
                    SetCursor(LoadCursorW(None, cursor).ok());
                    Some(LRESULT(1))
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = self.dip_from_lparam(lp);
                    self.click_on = None;
                    self.hide_tooltip();
                    self.pane_press_focus(x, y);
                    if self.menu.is_none() && self.dialog.is_none() && !self.page_open() {
                        self.column_press_focus(x, y);
                    }
                    let h = self.hit(x, y);
                    // The Custom accent's picker has every press while it's open.
                    if self.picker_live() {
                        self.picker_press(h, x, y);
                        return Some(LRESULT(0));
                    }
                    // The theme list stays open as themes are picked; a press outside it only closes it.
                    if self.theme_list_live() && !matches!(h, Some(Hit::ThemeChip(_))) {
                        if h != Some(Hit::PickerCard) {
                            self.close_theme_list();
                        }
                        return Some(LRESULT(0));
                    }
                    // Light dismiss: a press outside an open menu only closes it.
                    if self.menu.is_some() && !matches!(h, Some(Hit::MenuItem(_) | Hit::MenuSurface | Hit::MenuField | Hit::MenuThumb(_) | Hit::MenuEdge(..) | Hit::MenuSwatch(..))) {
                        // On the card, a press elsewhere on it closes the menu and carries on (another drop-down).
                        let on_card = self.page_open() && h.is_some_and(|h| h != Hit::PageSurface);
                        // A toolbar drop-down pressed: its own menu just closes; another menu closes and it opens.
                        let own = matches!(
                            (h, &self.menu),
                            (Some(Hit::Tool(Tool::Sort)), Some((menus::MenuKind::Sort, _))) | (Some(Hit::Tool(Tool::More)), Some((menus::MenuKind::More, _))) | (Some(Hit::Tool(Tool::Filter)), Some((menus::MenuKind::FilterMenu, _)))
                        );
                        let reopening = matches!(h, Some(Hit::Tool(Tool::Sort | Tool::More | Tool::Filter))) && !own;
                        // A Settings drop-down pressed again: its menu just closes (it closed and
                        // opened again, the press carrying on to the drop-down).
                        let own_combo = matches!((h, &self.menu), (Some(Hit::Combo(c)), Some((menus::MenuKind::Combo(m), _))) if c == *m) || matches!((h, &self.menu), (Some(Hit::FileOpener(c)), Some((menus::MenuKind::Opener(m) | menus::MenuKind::AppPicker(m), _))) if c == *m);
                        self.close_menu();
                        if own_combo || (!reopening && !on_card) {
                            return Some(LRESULT(0));
                        }
                    }
                    // A press outside a dialog that allows it (a delete's) closes it, as its Cancel.
                    if h == Some(Hit::DialogOutside) {
                        self.dialog_choose(super::actions::Choice::Cancel);
                        return Some(LRESULT(0));
                    }
                    // A press outside the Settings card puts it away.
                    if h == Some(Hit::PageSurface) {
                        self.close_page();
                        return Some(LRESULT(0));
                    }
                    SetCapture(self.hwnd);
                    self.pressed = h;
                    if self.menu_drag_press(h, y) {
                        return Some(LRESULT(0));
                    }
                    // The filter menu's search box: the caret goes where it's pressed, a drag selects.
                    if h == Some(Hit::MenuField) {
                        self.field_press(x, false);
                        return Some(LRESULT(0));
                    }
                    // Settings' search box takes the keys and the caret where it's pressed; a press anywhere else on the card
                    // takes the keys away (its clear button keeps them).
                    if self.page_open() {
                        self.page_pressed(h);
                        match h {
                            Some(Hit::FindBox) => {
                                self.set_find_focus(true);
                                self.field_press(x, false);
                                return Some(LRESULT(0));
                            }
                            Some(Hit::KeyFind) => {
                                self.set_key_find_focus();
                                self.field_press(x, false);
                                return Some(LRESULT(0));
                            }
                            Some(Hit::FileTypeBox) => {
                                self.set_add_focus();
                                self.field_press(x, false);
                                return Some(LRESULT(0));
                            }
                            Some(Hit::FindClear | Hit::KeyFindClear | Hit::FileTypeAdd(_)) => {}
                            _ => self.set_find_focus(false),
                        }
                    }
                    // The command palette has every press while it's open: its box takes the caret.
                    if self.palette.is_some() {
                        match h {
                            Some(Hit::PaletteField) => self.field_press(x, false),
                            Some(Hit::PaletteEdge(side)) => self.palette_edge_down(side, x, y),
                            Some(Hit::PaletteThumb) => self.palette_thumb_press(y),
                            _ => {}
                        }
                        return Some(LRESULT(0));
                    }
                    // The batch rename page has every press while it's open (a dialog over it has its own).
                    if self.batch.is_some() && self.dialog.is_none() {
                        match h {
                            Some(Hit::BatchField(i)) => self.batch_field_press(i, x, false),
                            Some(Hit::PresetRow(list, i)) => self.preset_row_press(list, i as usize, y),
                            _ => {}
                        }
                        return Some(LRESULT(0));
                    }
                    self.explorer_press_focus(h);
                    if h == Some(Hit::DialogField) {
                        self.field_press(x, false);
                    }
                    if self.info_editing() {
                        match h {
                            Some(Hit::InfoField) => self.field_press(x, false),
                            Some(Hit::InfoStar(_)) => {}
                            _ => self.info_cancel(),
                        }
                    }
                    // A press anywhere but the icon strip's flyout (or the strip) closes the flyout.
                    if self.explorer.rail_fly.is_some() && !matches!(h, Some(Hit::RailIcon(_) | Hit::Sidebar | Hit::SideRow(_) | Hit::SideChevron(_) | Hit::SideHeader(_) | Hit::FlyoutGrip)) {
                        self.explorer.rail_fly = None;
                        self.invalidate();
                    }
                    match h {
                        Some(Hit::ExplorerRow(_) | Hit::RowSize(_)) if self.marquee_starts_at(x, true) => self.marquee_press(x, y),
                        Some(Hit::ExplorerRow(i)) => self.explorer_row_press(i, x, y),
                        Some(Hit::ExplorerList) => self.marquee_press(x, y),
                        Some(Hit::ColHeader(i)) => self.header_press(i as usize, x),
                        Some(Hit::ColEdge(i)) => self.col_edge_press(i as usize, x),
                        Some(Hit::ArchiveCol(i)) => self.archive_head_press(i, x),
                        Some(Hit::ArchiveColEdge(i)) => self.archive_edge_press(i, x),
                        Some(Hit::ColumnEdge(i)) => self.column_edge_press(i as usize, x),
                        Some(Hit::ColumnHScroll) => self.hthumb_press(x),
                        Some(Hit::ExplorerThumb) => self.thumb_press(y),
                        Some(Hit::CrumbPopupThumb) => self.popup_thumb_press(y),
                        Some(Hit::CrumbPopupEdge) => self.popup_edge_press(y),
                        Some(Hit::SidebarGrip) => self.sidebar_grip_press(x),
                        Some(Hit::FlyoutGrip) => self.fly_grip_press(x),
                        Some(Hit::PreviewGrip) => self.preview_grip_down(x, y),
                        Some(Hit::OtherPreviewGrip(i)) => self.other_preview_grip_down(i, x, y),
                        Some(Hit::SideHeader(s)) => self.section_press(s, y),
                        Some(Hit::RailIcon(s)) => self.rail_press(s, y),
                        Some(Hit::SideRow(i)) => self.side_row_press(i, y),
                        Some(Hit::Tab(i)) => self.tab_press(i as usize, x, y),
                        Some(Hit::PaneSplitter(i)) => self.splitter_press(i, x, y),
                        Some(Hit::ArchiveRow(_) | Hit::ArchiveList) => self.archive_press(x, y),
                        Some(Hit::ArchiveScroll(w)) => self.archive_scroll_press(w == 1, y),
                        Some(Hit::ArchiveTreeGrip) => self.archive_tree_grip_press(x),
                        _ => {}
                    }
                    match h {
                        Some(Hit::ExplorerFilter) => {
                            self.explorer_focus_field(explorer::EField::Filter);
                            self.field_press(x, false);
                        }
                        Some(Hit::ExplorerRename | Hit::ExplorerPath) => self.field_press(x, false),
                        _ => {}
                    }
                    if h == Some(Hit::InfoGrip) {
                        self.info_grip_press(x);
                    }
                    if h == Some(Hit::StripGrip) {
                        self.strip_grip_press(y);
                    }
                    if h == Some(Hit::ExplorerGrip) {
                        self.explorer_grip_press(x);
                    }
                    if h == Some(Hit::PageThumb) {
                        self.page_thumb_press(y);
                    }
                    match h {
                        Some(Hit::VideoSeek) => self.scrub_start(x),
                        Some(Hit::VideoVolume) => self.volume_at(x),
                        Some(Hit::TextSizeStep(2)) => self.text_size_drag = Some((x, self.settings.text_size)),
                        Some(Hit::SpacingStep(2)) => self.spacing_drag = Some((x, self.settings.spacing)),
                        Some(Hit::UiScaleStep(2)) => self.ui_scale_drag = Some((x * self.scale(), self.settings.ui_scale)),
                        Some(Hit::SlideStep(2)) => self.slide_drag = Some((x, self.settings.slideshow_seconds.clamp(1, 120))),
                        Some(Hit::VolumeStep(2)) => self.volume_step_drag = Some((x, self.settings.wheel_volume)),
                        Some(Hit::ScrollStep(w, 2)) => self.scroll_drag_start(w, x),
                        Some(Hit::StyleStep(n, 2)) => self.style_drag_start(n, x),
                        Some(Hit::PresetRow(list, i)) => self.preset_row_press(list, i as usize, y),
                        Some(Hit::AudioWave) => self.audio_press(x),
                        Some(Hit::AudioScroll) => self.audio_scroll_press(x),
                        Some(Hit::TextView) => self.text_press(x, y, false),
                        Some(Hit::TextScroll) => self.text_scroll_press(x, y, false),
                        Some(Hit::DocScroll) => self.doc_scroll_press(y),
                        Some(Hit::PageMapScroll) => self.page_map_scroll_press(y),
                        Some(Hit::TextHScroll) => self.text_scroll_press(x, y, true),
                        Some(Hit::TextField(i)) => self.text_field_press(i, x),
                        Some(h @ (Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll | Hit::SheetHScroll)) => self.sheet_press(h, x, y),
                        _ => {}
                    }
                    if !matches!(h, Some(Hit::TextView | Hit::TextScroll | Hit::TextHScroll | Hit::TextBar | Hit::TextField(_) | Hit::TextButton(_) | Hit::TextFoot(_) | Hit::TextMenuBar(_) | Hit::MenuItem(_) | Hit::MenuSurface)) {
                        self.text_blur();
                    }
                    if !matches!(h, Some(Hit::SheetCard | Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll | Hit::SheetHScroll | Hit::SheetTab(_) | Hit::SheetTabs | Hit::MenuItem(_) | Hit::MenuSurface)) {
                        self.sheet_blur();
                    }
                    self.doc_find_press(h, x);
                    if self.archive_only {
                        self.archive_find_press(h, x, false);
                    }
                    // The page number box: a press in it places the caret, anywhere else leaves it.
                    if self.page_entry.is_some() {
                        if h == Some(Hit::Tool(Tool::Page)) {
                            self.field_press(x, false);
                        } else {
                            self.cancel_page_entry();
                        }
                    }
                    self.press_at = (x, y);
                    // Dragging the view cube orbits as the model itself does (a click without moving snaps).
                    // On a document a drag selects text (Ctrl+drag pans, app/doctext.rs).
                    let selecting = h == Some(Hit::Viewport) && self.doc_select_press(x, y);
                    if !selecting && (h == Some(Hit::Viewport) && (self.photo_up() || self.model_active()) || h == Some(Hit::ModelCube) && self.model_active()) {
                        self.drag = Some((x, y));
                    }
                    if h == Some(Hit::Viewport) {
                        self.motion_press();
                    }
                    self.zoom_scrub = (h == Some(Hit::Tool(Tool::Zoom)) && self.tool_enabled(Tool::Zoom)).then_some((x, false));
                    self.invalidate();
                    Some(LRESULT(0))
                }
                WM_LBUTTONUP => {
                    self.click_on = self.pressed;
                    let dropped = self.explorer_row_release() | self.header_release() | self.archive_heads_release() | self.section_release() | self.side_row_release() | self.marquee_release() | self.tab_release();
                    self.archive_release(dropped);
                    self.col_edge_release();
                    self.sidebar_grip_release();
                    self.fly_grip_release();
                    self.preview_grip_up();
                    self.splitter_release();
                    self.explorer.thumb_drag = None;
                    self.letting_go = true;
                    let _ = ReleaseCapture();
                    self.letting_go = false;
                    let (x, y) = self.dip_from_lparam(lp);
                    // A preset's row dragged to another place: moved there, and no click.
                    let reordered = self.preset_row_release();
                    let pressed = self.pressed.take();
                    let was_drag = self.drag.take().is_some();
                    let held = self.motion_held;
                    // A drag on the zoom level zoomed: no fit/100 % click as well.
                    let scrubbed = self.zoom_scrub.take().is_some_and(|(_, moved)| moved);
                    self.motion_release();
                    self.text_drag = None;
                    self.palette_edge_up();
                    self.palette_thumb_up();
                    self.popup_thumb_up();
                    self.popup_edge_up();
                    self.menu_drag_release();
                    self.info_grip_release();
                    self.strip_grip_release();
                    self.explorer_grip_release();
                    self.page_thumb_release();
                    self.doc_scroll_release();
                    self.page_map_scroll_release();
                    self.style_drag_end();
                    if pressed == Some(Hit::VideoSeek) {
                        self.scrub_end();
                    }
                    if matches!(pressed, Some(Hit::AudioWave | Hit::AudioScroll)) {
                        self.audio_release();
                    }
                    if pressed == Some(Hit::TextView) {
                        self.text_release();
                    }
                    self.sheet_release();
                    if matches!(pressed, Some(Hit::TextScroll | Hit::TextHScroll)) {
                        self.text_scroll_release();
                    }
                    if pressed == Some(Hit::VideoVolume) {
                        settings::save(&self.settings);
                    }
                    if self.ui_scale_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    if self.spacing_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    if self.text_size_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    if self.volume_step_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    if self.scroll_step_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    if self.slide_drag.take().is_some() {
                        settings::save(&self.settings);
                    }
                    let h = self.hit(x, y);
                    let doc_press = self.doc_select_release();
                    // A click on the video (not a pan) plays or pauses it.
                    if pressed == Some(Hit::Viewport) && h == pressed && self.video_shown() && (x - self.press_at.0).abs() + (y - self.press_at.1).abs() <= self.click_slop() {
                        self.video_click();
                    } else if pressed == Some(Hit::Viewport) && h == pressed && !held && !doc_press && (x - self.press_at.0).abs() + (y - self.press_at.1).abs() <= self.click_slop() {
                        // A click on the photo (not a pan, nor a Live Photo held): clean view on or off.
                        self.clean_click();
                    }
                    if pressed.is_some() && pressed == h && !dropped && !scrubbed {
                        let r = h.and_then(|h| self.hits.rect_of(h));
                        match h {
                            Some(p @ (Hit::PickerPreset(_) | Hit::PickerDone | Hit::PickerCancel)) => self.picker_click(p),
                            Some(Hit::DocFindButton(i)) => self.doc_find_click(i),
                            Some(Hit::PageMapPage(i)) => self.go_to_page(i as usize),
                            Some(Hit::SheetTab(i)) => self.sheet_tab_click(i),
                            Some(Hit::MotionBadge) => self.toggle_motion_open(),
                            Some(Hit::ArchiveCrumb(i)) => self.archive_crumb(i as usize),
                            Some(Hit::ArchiveUp) => self.archive_up(),
                            Some(Hit::ArchiveRefresh) => self.archive_reread(),
                            Some(Hit::ArchiveHistory) => self.archive_history_menu(),
                            Some(Hit::ArchiveCrumbMore) => self.archive_crumb_more(),
                            Some(Hit::ArchiveCrumbChevron(i)) => self.archive_crumb_chevron(i),
                            Some(Hit::ArchiveBack) => {
                                self.archive_history(true);
                            }
                            Some(Hit::ArchiveForward) => {
                                self.archive_history(false);
                            }
                            Some(Hit::ArchiveExtractAll) => self.archive_extract_beside(),
                            Some(Hit::ArchiveExtractTo) => self.archive_extract_to(),
                            Some(Hit::ArchiveUnlock) => self.archive_unlock(),
                            Some(Hit::ArchiveWindow) => self.open_in_archive_window(),
                            Some(Hit::ArchiveCol(c)) => self.archive_sort(c),
                            Some(Hit::ArchiveTool(i)) => self.archive_tool(i),
                            Some(Hit::ArchiveAddTo(folder)) => self.archive_add_picked(folder),
                            Some(Hit::ArchiveSetPassword) => self.archive_set_password(),
                            Some(Hit::ArchiveBranch(i)) => self.archive_branch_click(i as usize),
                            Some(Hit::ArchiveChevron(i)) => self.archive_branch_toggle(i as usize),
                            Some(Hit::ArchiveFindClear) => self.archive_find_clear(),

                            Some(Hit::AudioClear) => {
                                self.audio_clear_region();
                            }
                            Some(Hit::ExplorerUp) => self.explorer_up(),
                            Some(Hit::ExplorerRefresh) => self.explorer_refresh_all(),
                            Some(Hit::ExplorerHistory) => self.explorer_history_menu(r.unwrap_or_default()),
                            Some(Hit::ExplorerLayout) => self.explorer_layout_menu(r.unwrap_or_default()),
                            Some(Hit::ExplorerSort) => self.explorer_sort_menu(r.unwrap_or_default()),
                            Some(Hit::ExplorerPreview) => self.toggle_preview(),
                            Some(Hit::InspectorSide) => self.inspector_side_menu(r.unwrap_or_default()),
                            Some(Hit::ExplorerCommand(i)) => self.explorer_command(i, r.unwrap_or_default()),
                            Some(Hit::TitleLogo) => self.logo_menu(r.unwrap_or_default()),
                            Some(Hit::ToastUndo) => self.explorer_undo(),
                            Some(Hit::SideSettings) => self.run_action(menus::Action::OpenSettings),
                            Some(Hit::RailIcon(s)) => self.rail_click(s),
                            Some(Hit::CrumbPopupRow(i)) => self.popup_pick(i),
                            Some(Hit::CrumbPopupUp) => self.popup_up(),
                            Some(Hit::CrumbPopupClose) => self.close_popup(),
                            Some(Hit::PathClear) => self.popup_clear(),
                            Some(Hit::CrumbArea) => self.explorer_edit_path(),
                            Some(h @ Hit::CrumbChevron(i)) => {
                                if !self.popup_toggled_off(h) {
                                    self.crumb_popup(i + 1, r.unwrap_or_default());
                                }
                            }
                            Some(Hit::CrumbMore) => self.open_crumb_menu(),
                            Some(Hit::ColHeader(c)) => self.header_click(c as usize),
                            Some(Hit::FilterPopRow(i)) => self.filter_pop_pick(i),
                            Some(Hit::FilterPopForget(i)) => self.filter_pop_forget(i),
                            Some(Hit::ExplorerFilterClear) => {
                                self.remember_filter();
                                self.explorer.filter.edit.clear();
                                self.explorer_filter_changed();
                            }
                            Some(Hit::ExplorerFilterMenu) => {
                                self.box_filter_menu();
                            }
                            Some(Hit::ExplorerList) => {
                                self.explorer.selected.clear();
                                self.explorer_commit_fields();
                            }
                            Some(Hit::SideRow(i)) => self.sidebar_click(i),
                            Some(Hit::SideHeader(s)) => self.toggle_section(s),
                            Some(Hit::TabClose(i)) => self.close_tab(i as usize),
                            Some(Hit::TabNew) => self.new_tab(None),
                            Some(Hit::SideChevron(i)) => {
                                if let Some(k) = self.sidebar_items().get(i).and_then(|it| it.node.clone()) {
                                    self.toggle_node(k);
                                }
                            }
                            Some(Hit::MenuSwatch(i, k)) => self.activate_swatch(i, k),
                            Some(Hit::Tool(t)) => self.act(t),
                            Some(Hit::TextSizeStep(k @ (0 | 1))) => self.text_size_step(k),
                            Some(Hit::SpacingStep(k @ (0 | 1))) => self.spacing_step(k),
                            Some(Hit::UiScaleStep(k @ (0 | 1))) => self.ui_scale_step(k),
                            Some(Hit::SlideStep(k @ (0 | 1))) => self.slideshow_step(k),
                            Some(Hit::VolumeStep(k @ (0 | 1))) => self.volume_step(k),
                            Some(Hit::ScrollStep(w, k @ (0 | 1))) => self.scroll_speed_step(w, k),
                            Some(Hit::Reveal | Hit::InfoPath) => self.reveal(),
                            Some(Hit::StatusMore) => self.toggle_status_details(),
                            Some(Hit::InfoRow(i)) => self.info_copy(i),
                            Some(Hit::InfoEdit(i)) => {
                                if let Some(f) = self.info_row_field(i) {
                                    self.info_start_edit(f);
                                }
                            }
                            Some(Hit::InfoStar(k)) => self.info_pick_stars(k as u32 + 1),
                            Some(Hit::InfoAdd) => self.open_info_add_menu(r.unwrap_or_default()),
                            Some(Hit::InfoHistogram) => self.toggle_histogram(),
                            Some(Hit::InfoSave) => {
                                self.save_info_edits();
                            }
                            Some(Hit::InfoDiscard) => self.ask_info_discard(),
                            Some(Hit::StripCell(i)) => self.open_strip_item(i),
                            Some(Hit::ExplorerRow(i)) => self.explorer_click(i),
                            Some(Hit::RowArrow(i)) => self.toggle_folder(i),
                            // (With Ctrl or Shift it's a click on the row, as anywhere else on it.)
                            Some(Hit::RowSize(i)) if GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_SHIFT.0 as i32) < 0 => self.explorer_click(i),
                            Some(Hit::RowSize(i)) => self.recount_row(i),
                            Some(Hit::GroupHead(k)) => self.toggle_group(k),
                            Some(Hit::ExplorerBack) => self.explorer_back(),
                            Some(Hit::ExplorerSignIn) => self.explorer_sign_in(),
                            Some(Hit::ExplorerForward) => self.explorer_forward(),
                            Some(Hit::Crumb(i)) => self.crumb_click(i),
                            Some(Hit::PageClose) => self.close_page(),
                            Some(Hit::PageNav(i)) => self.page_section(i as usize),
                            Some(Hit::FindClear) => self.find_clear(),
                            Some(Hit::KeyFindClear) => self.key_find_clear(),
                            Some(Hit::FindOpen(i)) => self.find_open(i as usize),
                            Some(Hit::NoteFold(i)) => self.note_fold(i as usize),
                            Some(Hit::ThemeChip(i)) => self.pick_theme(i as usize),
                            Some(Hit::ThemeBox(i)) => self.open_theme_list(i == 1),
                            Some(Hit::Combo(s)) => self.open_combo(s),
                            Some(Hit::Toggle(s)) => self.toggle_setting(s),
                            Some(Hit::IndexDrive(l)) => self.toggle_index_drive(l),
                            Some(Hit::Revert(w)) => self.revert(w),
                            Some(Hit::PageLink(i)) => self.page_link(i),
                            Some(h @ (Hit::KeyBox(..) | Hit::KeyOff(..) | Hit::KeyReset(_))) => self.keybind_click(h),
                            Some(h @ (Hit::FileKind(_) | Hit::FileOpener(_) | Hit::FileTypeBack(_) | Hit::FileTypeRemove(_) | Hit::FileTypeAdd(_))) => self.filetypes_click(h),
                            Some(Hit::PresetRow(list, i)) if !reordered => self.preset_row(list, i as usize),
                            Some(Hit::PresetAct(list, a)) => self.preset_act(list, a),
                            Some(Hit::StyleStep(n, k @ (0 | 1))) => self.style_step(n, k),
                            Some(Hit::StyleColour(i)) => self.open_style_picker(i as usize),
                            Some(Hit::StyleScene(i)) => self.style_scene(i),
                            Some(Hit::GetExtension) => self.get_extension(),
                            Some(Hit::HomeFile) => self.open_dialog(),
                            Some(Hit::HomeFolder) => self.open_folder_dialog(),
                            Some(Hit::RecentRow(i)) => self.open_recent(i),
                            Some(Hit::RecentClear) => self.ask_clear_recents(),
                            Some(Hit::DefaultHint) => self.page_link(page::link::DEFAULT_APP),
                            Some(Hit::DefaultHintClose) => self.dismiss_default_hint(),
                            Some(Hit::MenuItem(i)) => self.activate_menu(i),
                            Some(Hit::DialogButton(i)) => self.dialog_click(i),
                            Some(Hit::PaletteRow(i)) => self.palette_run(i as usize),
                            Some(Hit::PaletteSurface) => self.close_palette(),
                            Some(Hit::BatchToggle(i)) => self.batch_toggle(i),
                            Some(Hit::BatchButton(i)) => self.batch_button(i),
                            Some(Hit::DialogChoice(i, j)) => self.dialog_pick(i, j),
                            Some(Hit::RipCancel) => self.cancel_job(extract::Slot::Rip),
                            Some(Hit::ExtractCancel) => self.cancel_job(extract::Slot::Files),
                            Some(Hit::PasteCancel) => self.cancel_job(extract::Slot::Paste),
                            Some(Hit::DialogFieldClear) => self.field_clear(),
                            Some(Hit::TextButton(i)) => self.text_bar_button(i),
                        Some(Hit::TextFoot(i)) => self.text_foot_click(i),
                        Some(Hit::TextMenuBar(k)) => self.text_menubar_click(k),
                        Some(h @ (Hit::VideoPlay | Hit::VideoStop | Hit::VideoMute | Hit::VideoSettings | Hit::VideoTime | Hit::VideoFullscreen | Hit::VideoPrevChapter | Hit::VideoNextChapter | Hit::VideoLoop | Hit::VideoSpeed | Hit::VideoSubs)) => self.video_bar_click(h),
                            Some(Hit::ModelCube) if (x - self.press_at.0).abs() + (y - self.press_at.1).abs() <= 4.0 => self.view_cube_click(x, y),
                            _ => {}
                        }
                    }
                    if was_drag {
                        self.schedule_upgrade();
                    }
                    self.invalidate();
                    Some(LRESULT(0))
                }
                WM_RBUTTONDOWN => {
                    // With the left button down, it stops what that's dragging, as in File Explorer.
                    self.right_stopped = wp.0 & 0x1 != 0 && self.pressed.is_some();
                    if self.right_stopped {
                        let _ = ReleaseCapture();
                        self.drop_drags();
                        return Some(LRESULT(0));
                    }
                    let (x, y) = self.dip_from_lparam(lp);
                    self.pane_press_focus(x, y);
                    // A right press on a row may become a right-drag (its drop asks what to do).
                    if self.dialog.is_none() && self.menu.is_none() && !self.page_open() && self.explorer.row_drag.is_none() {
                        if let Some(Hit::ExplorerRow(vi) | Hit::RowArrow(vi) | Hit::RowSize(vi)) = self.hit(x, y) {
                            self.explorer_row_press(vi, x, y);
                            if let Some(d) = self.explorer.row_drag.as_mut() {
                                d.right = true;
                                self.pressed = Some(Hit::ExplorerRow(vi));
                                SetCapture(self.hwnd);
                            }
                        }
                    }
                    if self.dialog.is_none() && self.menu.is_none() && !self.page_open() && self.hit(x, y) == Some(Hit::Viewport) && self.model_active() {
                        SetCapture(self.hwnd);
                        self.pan_drag = Some((x, y, false));
                        self.model_pan_start();
                        return Some(LRESULT(0));
                    }
                    None
                }
                WM_MBUTTONDOWN => {
                    let (x, y) = self.dip_from_lparam(lp);
                    self.pane_press_focus(x, y);
                    self.middle_on = self.hit(x, y);
                    None
                }
                WM_MBUTTONUP if self.middle_on.take().is_none_or(|h| {
                    let (x, y) = self.dip_from_lparam(lp);
                    self.hit(x, y) != Some(h)
                }) => Some(LRESULT(0)),
                WM_MBUTTONUP if self.dialog.is_none() && self.menu.is_none() && !self.page_open() => {
                    let (x, y) = self.dip_from_lparam(lp);
                    self.pane_press_focus(x, y);
                    match self.hit(x, y) {
                        Some(Hit::ColHeader(i)) => self.col_close(i as usize),
                        Some(Hit::ArchiveCol(i)) => self.archive_col_close(i),
                        // Middle-click: a tab closes; a folder opens in a new tab.
                        Some(Hit::Tab(i) | Hit::TabClose(i)) => self.close_tab(i as usize),
                        Some(Hit::ExplorerRow(i) | Hit::RowArrow(i) | Hit::RowSize(i)) => {
                            if let Some(r) = self.explorer.row(i).filter(|r| r.is_folder()).cloned() {
                                let place = self.row_place(&r);
                                self.new_tab(Some(place));
                            }
                        }
                        Some(Hit::ColumnRow(p, i)) => {
                            let place = self.explorer.cols.panes.get(p as usize).and_then(|c| Some((&c.place, c.rows.get(i).filter(|r| r.is_folder())?))).map(|(at, r)| Self::row_place_in(Some(at), r));
                            if place.is_some() {
                                self.new_tab(place);
                            }
                        }
                        _ => {}
                    }
                    Some(LRESULT(0))
                }
                WM_RBUTTONUP if std::mem::take(&mut self.right_stopped) => Some(LRESULT(0)),
                WM_RBUTTONUP => {
                    // A preset page's rows: Rename, Duplicate, Delete (and the subtitle styles' Use as default).
                    if self.dialog.is_none() && ((self.styles_shown() && self.page_open()) || self.batch.is_some()) {
                        let (x, y) = self.dip_from_lparam(lp);
                        if let Some(Hit::PresetRow(list, i)) = self.hit(x, y) {
                            if self.preset_page_open(list) {
                                self.close_menu();
                                self.open_preset_row_menu(list, i as usize, x, y);
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    if self.dialog.is_some() || self.batch.is_some() || self.palette.is_some() || self.page_open() {
                        return Some(LRESULT(0));
                    }
                    // A right-drag of rows: dropped on a folder, its menu; one that never moved is a right-click.
                    if let Some(d) = self.explorer.row_drag.take_if(|d| d.right) {
                        self.pressed = None;
                        let _ = ReleaseCapture();
                        if d.active {
                            self.invalidate();
                            if let Some(s) = d.side {
                                self.drop_into_section(s, d.paths);
                                return Some(LRESULT(0));
                            }
                            if let Some(dest) = d.target.filter(|_| d.archive.is_none() && d.into.is_none()) {
                                if crate::explorer::is_bin_target(&dest) {
                                    self.recycle_many(d.paths, None);
                                    return Some(LRESULT(0));
                                }
                                let (x, y) = self.dip_from_lparam(lp);
                                let pending = super::explorer::PendingDrop { paths: d.paths, dest, virtual_files: None, can_move: true };
                                self.ask_drop(pending, x, y);
                            }
                            return Some(LRESULT(0));
                        }
                    }
                    // A right-drag that panned a model, or a hold to see its orbit centre: no menu.
                    if let Some((_, _, moved)) = self.pan_drag.take() {
                        let held = self.model_pan_end();
                        let _ = ReleaseCapture();
                        if moved || held {
                            return Some(LRESULT(0));
                        }
                    }
                    let (x, y) = self.dip_from_lparam(lp);
                    if self.menu.is_none() {
                        self.column_press_focus(x, y);
                    }
                    match self.hit(x, y) {
                        // The video bar's times: their Timecode/Frames menu, as a left click opens it.
                        Some(Hit::VideoTime) => self.video_bar_click(Hit::VideoTime),
                        // Right-click on a playing waveform stops it, as VEIL Transient's; stopped, the
                        // menu as anywhere else.
                        Some(Hit::AudioWave) if self.player_ref().is_some_and(|p| p.playing()) => {
                            self.close_menu();
                            if let Some(p) = self.player() {
                                p.set_playing(false);
                            }
                            self.invalidate();
                        }
                        Some(Hit::ExplorerRow(i) | Hit::RowArrow(i) | Hit::RowSize(i)) => {
                            self.close_menu();
                            self.explorer_menu(i, x, y);
                        }
                        // Right-click on a filter button (the toolbar's, the filter box's funnel) clears the filter.
                        Some(Hit::Tool(Tool::Filter) | Hit::ExplorerFilterMenu) => {
                            self.close_menu();
                            self.clear_filter_with_toast();
                        }
                        // Anywhere else on the filter box opens the funnel's menu.
                        Some(Hit::ExplorerFilter) => {
                            self.close_menu();
                            self.box_filter_menu();
                        }
                        Some(Hit::TextView) => {
                            self.close_menu();
                            self.text_menu(x, y);
                        }
                        Some(Hit::RecentRow(i)) => {
                            self.close_menu();
                            self.open_recent_menu(i, x, y);
                        }
                        Some(h @ (Hit::InfoRow(_) | Hit::InfoPath | Hit::InfoCard)) => {
                            self.close_menu();
                            let i = match h {
                                Hit::InfoRow(i) => Some(i),
                                Hit::InfoPath => self.info_path_row(),
                                _ => None,
                            };
                            self.open_info_menu(i, x, y);
                        }
                        Some(Hit::Strip | Hit::StripCell(_) | Hit::StripGrip) => {
                            self.close_menu();
                            self.open_strip_menu(x, y);
                        }
                        Some(Hit::ExplorerCard | Hit::ExplorerList | Hit::GroupHead(_)) => {
                            self.close_menu();
                            self.explorer_bg_menu(x, y);
                        }
                        Some(h @ (Hit::ArchiveRow(_) | Hit::ArchiveList | Hit::ArchiveCard)) => {
                            self.close_menu();
                            self.archive_menu(x, y, h);
                        }
                        Some(Hit::SideRow(i) | Hit::SideChevron(i)) => {
                            self.close_menu();
                            self.sidebar_menu(i, x, y);
                        }
                        Some(Hit::SideHeader(sec)) => {
                            self.close_menu();
                            self.section_menu(sec, x, y);
                        }
                        Some(h @ (Hit::ExplorerPreview | Hit::InspectorSide)) => {
                            self.close_menu();
                            let r = self.hits.rect_of(h).unwrap_or_default();
                            self.inspector_side_menu(r);
                        }
                        // The folded strip's History icon: the same menu.
                        Some(Hit::RailIcon(sec @ crate::explorer::SideSection::History)) => {
                            self.close_menu();
                            self.section_menu(sec, x, y);
                        }
                        Some(Hit::ColHeader(i) | Hit::ColEdge(i)) => {
                            self.close_menu();
                            self.column_menu(i as usize, x, y);
                        }
                        Some(Hit::ArchiveCol(i) | Hit::ArchiveColEdge(i)) => {
                            self.close_menu();
                            self.archive_column_menu(i, x, y);
                        }
                        Some(Hit::ColumnEdge(i)) => {
                            self.close_menu();
                            self.column_edge_menu(i as usize, x, y);
                        }
                        Some(Hit::Tab(i) | Hit::TabClose(i)) => {
                            self.close_menu();
                            self.tab_menu(i as usize, x, y);
                        }
                        Some(Hit::Crumb(i)) => {
                            self.close_menu();
                            let r = self.hits.rect_of(Hit::Crumb(i)).unwrap_or_default();
                            self.crumb_popup(i, r);
                        }
                        Some(Hit::CrumbChevron(i)) => {
                            self.close_menu();
                            let r = self.hits.rect_of(Hit::CrumbChevron(i)).unwrap_or_default();
                            self.crumb_popup(i + 1, r);
                        }
                        Some(Hit::CrumbMore) => {
                            self.close_menu();
                            self.open_crumb_menu();
                        }
                        // On the open menu itself: nothing (it became the photo's under it, whoever's it was).
                        Some(Hit::MenuSurface | Hit::MenuItem(_) | Hit::MenuField | Hit::MenuEdge(..) | Hit::MenuThumb(_) | Hit::MenuSwatch(..)) => {}
                        Some(Hit::Viewport) if self.viewer.current.is_some() || self.placeholder.is_some() => {
                            self.open_context_menu(x, y);
                        }
                        _ => self.close_menu(),
                    }
                    Some(LRESULT(0))
                }
                WM_LBUTTONDBLCLK => {
                    let (x, y) = self.dip_from_lparam(lp);
                    // The first click was on something else (it closed what was over this, or the list moved under it): a press
                    // of its own. A box the first click opened still picks a word.
                    let now = self.hit(x, y);
                    if now != self.click_on && !matches!(now, Some(Hit::MenuField | Hit::InfoField | Hit::DialogField | Hit::ExplorerFilter | Hit::ExplorerRename | Hit::ExplorerPath | Hit::PaletteField | Hit::BatchField(_))) {
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    self.clean_cancel();
                    match self.hit(x, y) {
                        // A menu's scrollbar pressed twice quickly: a press like the first.
                        h @ Some(Hit::MenuThumb(_)) => {
                            self.pressed = h;
                            SetCapture(self.hwnd);
                            self.menu_drag_press(h, y);
                            return Some(LRESULT(0));
                        }
                        Some(Hit::MenuEdge(sub, top)) => {
                            self.menu_edge_reset(sub, top);
                            return Some(LRESULT(0));
                        }
                        Some(Hit::CrumbPopupEdge) => {
                            self.popup_edge_reset();
                            return Some(LRESULT(0));
                        }
                        _ => {}
                    }
                    // The filter menu's search box: a word picked.
                    if self.menu.is_some() && self.hit(x, y) == Some(Hit::MenuField) {
                        self.pressed = Some(Hit::MenuField);
                        SetCapture(self.hwnd);
                        self.field_press(x, true);
                        return Some(LRESULT(0));
                    }
                    if let Some(Hit::PaneSplitter(i)) = self.hit(x, y) {
                        self.splitter_reset(i);
                        return Some(LRESULT(0));
                    }
                    self.pane_press_focus(x, y);
                    if self.hit(x, y) == Some(Hit::InfoGrip) {
                        self.info_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if self.menu.is_none() && self.dialog.is_none() {
                        match self.hit(x, y) {
                            Some(Hit::InfoField) => {
                                self.pressed = Some(Hit::InfoField);
                                SetCapture(self.hwnd);
                                self.field_press(x, true);
                                return Some(LRESULT(0));
                            }
                            Some(Hit::InfoRow(i)) => {
                                if let Some(f) = self.info_row_field(i) {
                                    self.info_start_edit(f);
                                    return Some(LRESULT(0));
                                }
                            }
                            _ => {}
                        }
                    }
                    if self.hit(x, y) == Some(Hit::StripGrip) {
                        self.strip_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::ArchiveRow(_))) {
                        self.archive_double(y);
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y) == Some(Hit::ArchiveTreeGrip) {
                        self.archive_tree_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if self.archive_only && self.menu.is_none() && self.dialog.is_none() && self.hit(x, y) == Some(Hit::ArchiveFind) {
                        self.pressed = Some(Hit::ArchiveFind);
                        SetCapture(self.hwnd);
                        self.archive_find_press(Some(Hit::ArchiveFind), x, true);
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y) == Some(Hit::ExplorerGrip) {
                        self.explorer_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if let Some(Hit::ColEdge(i)) = self.hit(x, y) {
                        self.col_fit(i as usize);
                        return Some(LRESULT(0));
                    }
                    if let Some(Hit::ArchiveColEdge(i)) = self.hit(x, y) {
                        self.archive_col_fit(i);
                        return Some(LRESULT(0));
                    }
                    if let Some(Hit::ColumnEdge(i)) = self.hit(x, y) {
                        self.column_fit(i as usize);
                        return Some(LRESULT(0));
                    }
                    if self.menu.is_none() && self.dialog.is_none() {
                        self.column_press_focus(x, y);
                    }
                    if self.hit(x, y) == Some(Hit::SidebarGrip) {
                        self.sidebar_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y) == Some(Hit::FlyoutGrip) {
                        self.fly_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y) == Some(Hit::PreviewGrip) {
                        self.preview_grip_reset();
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::RowArrow(_) | Hit::RowSize(_) | Hit::GroupHead(_))) {
                        // Two presses, not a double-click on the row.
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    if let Some(Hit::ExplorerRow(i)) = self.hit(x, y) {
                        if self.menu.is_none() && self.dialog.is_none() {
                            self.explorer_double_click(i);
                            return Some(LRESULT(0));
                        }
                    }
                    if self.palette.is_some() {
                        if let Some(Hit::PaletteEdge(side)) = self.hit(x, y) {
                            self.palette_edge_reset(side);
                            return Some(LRESULT(0));
                        }
                        if self.hit(x, y) == Some(Hit::PaletteField) {
                            self.pressed = Some(Hit::PaletteField);
                            SetCapture(self.hwnd);
                            self.field_press(x, true);
                            return Some(LRESULT(0));
                        }
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    if let Some(Hit::BatchField(i)) = self.hit(x, y) {
                        self.pressed = Some(Hit::BatchField(i));
                        SetCapture(self.hwnd);
                        self.batch_field_press(i, x, true);
                        return Some(LRESULT(0));
                    }
                    if self.batch.is_some() && self.dialog.is_none() {
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    if let Some(f @ (Hit::DialogField | Hit::ExplorerFilter | Hit::ExplorerRename | Hit::ExplorerPath)) = self.hit(x, y) {
                        self.pressed = Some(f);
                        SetCapture(self.hwnd);
                        self.field_press(x, true);
                        return Some(LRESULT(0));
                    }
                    if self.menu.is_some() || self.dialog.is_some() || self.page_open() {
                        // Treat as a fresh press: it may dismiss the menu or pick an item.
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    if self.hit(x, y) == Some(Hit::TextView) {
                        // (kept down and dragged: selects word by word)
                        self.pressed = Some(Hit::TextView);
                        SetCapture(self.hwnd);
                        self.text_press(x, y, true);
                    } else if self.hit(x, y) == Some(Hit::AudioWave) {
                        self.audio_double_click();
                    } else if self.hit(x, y) == Some(Hit::AudioScroll) {
                        self.audio_zoom_fit();
                    } else if self.hit(x, y) == Some(Hit::Viewport) && self.video_shown() {
                        self.video_double_click(x, y);
                    } else if self.hit(x, y) == Some(Hit::Viewport) && self.model_active() {
                        self.model_reset();
                    } else if self.hit(x, y) == Some(Hit::Viewport) && self.doc_select_word(x, y) {
                        // A word on a document's page selected.
                    } else if self.hit(x, y) == Some(Hit::Viewport) && self.photo_up() {
                        // Viewer's "Double-click a photo": between fit and 100 %, or full screen
                        // (as a video's: back to fit first when zoomed or panned).
                        if self.settings.dblclick_photo_fullscreen {
                            self.fit_or_fullscreen();
                        } else {
                            let (ax, ay) = self.zoom_anchor(x, y);
                            self.view.toggle_fit_actual(ax, ay);
                            self.after_zoom();
                        }
                    } else {
                        // A double-click on a button is two clicks, and on what can be dragged a second press.
                        return self.handle(WM_LBUTTONDOWN, wp, lp);
                    }
                    Some(LRESULT(0))
                }
                WM_CAPTURECHANGED => {
                    self.drag = None;
                    self.scrub_end();
                    self.audio_release(); // ReleaseCapture in WM_LBUTTONUP lands here first: the drag is applied, not lost
                    if self.explorer.row_drag.take().is_some() {
                        self.invalidate();
                    }
                    // Something else took the mouse (a button let go ends it before this): what's picked stays picked.
                    if self.marquee_release() {
                        self.pressed = None;
                    }
                    self.explorer.heads.drag = None;
                    self.archive_heads_lost();
                    self.explorer.thumb_drag = None;
                    self.col_edge_release();
                    self.column_edge_release();
                    self.explorer.cols.hthumb = None;
                    self.sidebar_grip_release();
                    self.fly_grip_release();
                    self.preview_grip_up();
                    if self.pan_drag.take().is_some() {
                        self.model_pan_end();
                    }
                    self.info_grip_release();
                    self.strip_grip_release();
                    self.explorer_grip_release();
                    self.page_thumb_release();
                    self.popup_edge_up();
                    self.menu_drag_release();
                    if !self.letting_go {
                        self.edit_capture_lost();
                        self.drop_drags();
                    }
                    None
                }
                // A sideways wheel (or a touchpad's sideways swipe) over a text file scrolls it sideways.
                WM_MOUSEHWHEEL if self.dialog.is_some() || self.palette.is_some() || self.batch.is_some() || self.page_open() => Some(LRESULT(0)),
                WM_MOUSEHWHEEL => {
                    let delta = self.roll(((wp.0 >> 16) & 0xFFFF) as i16 as f32);
                    let (x, y) = self.screen_to_dip(lp);
                    match self.hit(x, y) {
                        Some(Hit::TextView | Hit::TextHScroll) => self.text_hwheel(delta),
                        Some(Hit::SheetCard | Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll | Hit::SheetHScroll) => self.sheet_wheel(-delta, false, true),
                        Some(Hit::SheetTab(_) | Hit::SheetTabs) => self.sheet_tabs_wheel(-delta),
                        Some(Hit::AudioWave | Hit::AudioScroll) => self.audio_wheel(-delta, x, false, true),
                        Some(Hit::Tab(_) | Hit::TabClose(_) | Hit::TabNew) => self.tabs_wheel(-delta),
                        Some(Hit::Strip | Hit::StripCell(_)) => self.scroll_strip(-delta),
                        Some(Hit::Viewport) if self.current_doc().is_some() && self.placeholder.is_none() => {
                            self.view.glide(-delta as f64 / 120.0 * DOC_WHEEL_STEP, 0.0);
                            self.invalidate();
                        }
                        Some(Hit::ColumnRow(..) | Hit::ColumnPane(_) | Hit::ColumnEdge(_) | Hit::ColumnHScroll | Hit::ExplorerRow(_) | Hit::ExplorerList) if self.columns_on() => self.scroll_columns_sideways(delta),
                        Some(Hit::ExplorerRow(_) | Hit::ExplorerList | Hit::GroupHead(_)) if self.explorer.grid.as_ref().is_some_and(|g| g.across) => self.scroll_explorer(-delta),
                        Some(Hit::OtherPane(i)) => self.wheel_other_pane(i as usize, msg, wp, lp),
                        _ => {}
                    }
                    Some(LRESULT(0))
                }
                WM_MOUSEWHEEL => {
                    if let Some((_, d)) = &mut self.dialog {
                        d.scroll_by(-(((wp.0 >> 16) & 0xFFFF) as i16 as f32) / 120.0 * 48.0);
                        self.invalidate();
                        return Some(LRESULT(0));
                    }
                    // What scrolls goes by `roll`; zooming, volume and steps by `delta`.
                    let roll = self.roll(((wp.0 >> 16) & 0xFFFF) as i16 as f32);
                    let (px, py) = self.screen_to_dip(lp);
                    if self.menu.is_none() && self.preset_wheel(px, py, -roll / 120.0) {
                        return Some(LRESULT(0));
                    }
                    if self.batch.is_some() {
                        self.batch_wheel(-roll / 120.0);
                        return Some(LRESULT(0));
                    }
                    if self.palette.is_some() {
                        self.palette_scroll(-roll / 120.0 * 34.0 * explorer::WHEEL_ITEMS);
                        return Some(LRESULT(0));
                    }
                    // Over an open menu taller than the window: the wheel scrolls it (its submenu if over that).
                    let (mx, my) = self.screen_to_dip(lp);
                    if matches!(self.hit(mx, my), Some(Hit::MenuSurface | Hit::MenuItem(_) | Hit::MenuField | Hit::MenuThumb(_) | Hit::MenuEdge(..) | Hit::MenuSwatch(..))) {
                        let dy = -roll / 120.0 * ui::MENU_SCROLL_STEP;
                        if let Some((_, m)) = self.menu.as_mut() {
                            let over = (0..=m.depth()).rev().find(|&n| m.level(n).is_some_and(|s| ui::contains(&s.bounds(), mx, my))).unwrap_or(0);
                            if let Some(m) = m.level_mut(over)
                                && m.scroll_by(dy)
                            {
                                m.close_sub();
                                self.invalidate();
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    self.close_menu();
                    self.hide_tooltip();
                    let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f64;
                    // Ctrl as the message carries it too (MK_CONTROL): a touchpad's pinch comes as Ctrl+wheel with no key down.
                    let ctrl = wp.0 & 0x8 != 0 || GetKeyState(VK_CONTROL.0 as i32) < 0;
                    let (x, y) = self.screen_to_dip(lp);
                    if let Some(Hit::OtherPane(i)) = self.hit(x, y) {
                        self.wheel_other_pane(i as usize, msg, wp, lp);
                        return Some(LRESULT(0));
                    }
                    // A pinch over what has no zoom (the sidebar, Settings, the strip) does nothing: it isn't a scroll.
                    if ctrl && GetKeyState(VK_CONTROL.0 as i32) >= 0 && !self.pinch_zooms(x, y) {
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::Tab(_) | Hit::TabClose(_) | Hit::TabNew)) {
                        self.tabs_wheel(roll);
                        return Some(LRESULT(0));
                    }
                    // Over the text size stepper the wheel steps it (VEIL Transient's), not the page.
                    let stepper = self.hit(x, y).filter(|h| {
                        self.page_open() && matches!(h, Hit::TextSizeStep(_) | Hit::UiScaleStep(_) | Hit::SpacingStep(_) | Hit::SlideStep(_) | Hit::VolumeStep(_) | Hit::ScrollStep(..) | Hit::StyleStep(..))
                    });
                    if let Some(h) = stepper {
                        let n = self.notches(delta);
                        let k = (n > 0) as u8;
                        for _ in 0..n.abs() {
                            self.page_step(h, k);
                        }
                        return Some(LRESULT(0));
                    } else if self.page_open() {
                        self.scroll_page(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::Strip | Hit::StripCell(_) | Hit::StripGrip)) {
                        self.scroll_strip(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::CrumbPopup | Hit::CrumbPopupRow(_) | Hit::CrumbPopupThumb | Hit::CrumbPopupEdge | Hit::ExplorerPath)) {
                        self.scroll_popup(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::FilterPop | Hit::FilterPopRow(_) | Hit::FilterPopForget(_))) {
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::Sidebar | Hit::SideRow(_) | Hit::SideChevron(_) | Hit::SideHeader(_))) {
                        self.scroll_sidebar(roll);
                        return Some(LRESULT(0));
                    }
                    // Ctrl+wheel over the explorer's files: the view smaller or bigger (Explorer's).
                    if ctrl
                        && matches!(
                            self.hit(x, y),
                            Some(Hit::ExplorerList | Hit::ExplorerRow(_) | Hit::RowArrow(_) | Hit::RowSize(_) | Hit::GroupHead(_) | Hit::ColumnRow(..) | Hit::ColumnPane(_) | Hit::ColHeader(_) | Hit::ExplorerCard)
                        )
                    {
                        self.explorer_zoom_wheel(delta as f32, x, y);
                        return Some(LRESULT(0));
                    }
                    // Column view: Shift (or the scrollbar under them) scrolls the columns sideways; a column
                    // without the keys scrolls by itself.
                    if self.columns_on() {
                        let h = self.hit(x, y);
                        let over = matches!(h, Some(Hit::ColumnRow(..) | Hit::ColumnPane(_) | Hit::ColumnEdge(_) | Hit::ColumnHScroll | Hit::ExplorerRow(_) | Hit::ExplorerList));
                        if over && (GetKeyState(VK_SHIFT.0 as i32) < 0 || matches!(h, Some(Hit::ColumnHScroll | Hit::ColumnEdge(_)))) {
                            self.scroll_columns_sideways(-roll);
                            return Some(LRESULT(0));
                        }
                        if let Some(Hit::ColumnRow(p, _) | Hit::ColumnPane(p)) = h {
                            self.scroll_column(p as usize, roll);
                            return Some(LRESULT(0));
                        }
                    }
                    if matches!(
                        self.hit(x, y),
                        Some(
                            Hit::ExplorerCard
                                | Hit::ExplorerList
                                | Hit::ExplorerRow(_)
                                | Hit::RowArrow(_)
                                | Hit::RowSize(_)
                                | Hit::GroupHead(_)
                                | Hit::ExplorerGrip
                                | Hit::ColHeader(_)
                                | Hit::ExplorerFilter
                                | Hit::ExplorerRename
                        )
                    ) {
                        self.scroll_explorer(roll);
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y) == Some(Hit::Viewport) && self.folder_wheel(roll) {
                        return Some(LRESULT(0));
                    }
                    if self.viewer.current.is_none() {
                        // The home page scrolls its recent files, but not from over the file list beside it.
                        if self.home_shown() && !(self.explorer_shown() && contains(&self.explorer_rect(), x, y)) {
                            self.scroll_home(roll);
                        }
                        return Some(LRESULT(0));
                    }
                    if self.hit(x, y).is_some_and(video::is_bar_hit) {
                        self.volume_wheel(delta as f32);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::ArchiveTree | Hit::ArchiveBranch(_) | Hit::ArchiveChevron(_) | Hit::ArchiveScroll(1))) {
                        self.archive_tree_wheel(roll);
                        return Some(LRESULT(0));
                    }
                    if self.archive_only || matches!(self.hit(x, y), Some(Hit::ArchiveCard | Hit::ArchiveList | Hit::ArchiveRow(_) | Hit::ArchiveScroll(_) | Hit::ArchiveCol(_) | Hit::ArchiveColEdge(_))) {
                        self.archive_wheel(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::SheetCard | Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll | Hit::SheetHScroll)) {
                        self.sheet_wheel(if ctrl { delta as f32 } else { roll }, ctrl, GetKeyState(VK_SHIFT.0 as i32) < 0);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::SheetTab(_) | Hit::SheetTabs)) {
                        self.sheet_tabs_wheel(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::TextView | Hit::TextScroll | Hit::TextHScroll)) {
                        self.text_wheel(if ctrl { delta as f32 } else { roll }, ctrl, GetKeyState(VK_SHIFT.0 as i32) < 0);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::AudioWave | Hit::AudioScroll)) {
                        // Shift scrolls along the sound; by itself it's the volume, with Ctrl the zoom.
                        let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                        self.audio_wheel(if shift && !ctrl { roll } else { delta as f32 }, x, ctrl, shift);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::InfoCard | Hit::InfoPath | Hit::InfoRow(_) | Hit::InfoGrip | Hit::InfoEdit(_) | Hit::InfoField | Hit::InfoStar(_) | Hit::InfoAdd | Hit::InfoHistogram)) {
                        self.scroll_info(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::PageMap | Hit::PageMapPage(_) | Hit::PageMapScroll)) {
                        self.page_map_wheel(roll);
                        return Some(LRESULT(0));
                    }
                    if matches!(self.hit(x, y), Some(Hit::Viewport | Hit::DocScroll)) && self.view.has_content() {
                        // Over a video the wheel is its volume; Ctrl+wheel still zooms.
                        if self.video_shown() && !ctrl {
                            self.volume_wheel(delta as f32);
                            return Some(LRESULT(0));
                        }
                        // A document scrolls through its pages (top to bottom since 2026-11-30); Shift scrolls
                        // across, Ctrl+wheel zooms as on a photo.
                        if self.current_doc().is_some() && !ctrl && self.placeholder.is_none() {
                            let step = roll as f64 / 120.0 * DOC_WHEEL_STEP;
                            if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                                self.view.glide(step, 0.0);
                            } else {
                                self.view.glide(0.0, step);
                            }
                            self.sync_page_to_view();
                            self.invalidate();
                            return Some(LRESULT(0));
                        }
                        if self.settings.wheel_navigates && !ctrl {
                            // A notch a step: down is next. Fine-grained wheels add up to a notch first.
                            self.wheel_acc += delta;
                            while self.wheel_acc.abs() >= 120.0 {
                                let dir = -self.wheel_acc.signum();
                                self.wheel_acc += dir * 120.0;
                                self.step(dir as isize);
                            }
                            return Some(LRESULT(0));
                        }
                        if self.model_active() {
                            self.model_zoom(0.85f32.powf(delta as f32 / 120.0));
                            return Some(LRESULT(0));
                        }
                        // Navigating works over a covering file; zooming the photo hidden under it doesn't.
                        if self.placeholder.is_none() {
                            let (ax, ay) = self.zoom_anchor(x, y);
                            self.view.zoom_at(1.2f64.powf(delta / 120.0), ax, ay);
                            self.after_zoom();
                        }
                    }
                    Some(LRESULT(0))
                }
                // Alt+Space: the command palette (2026-11-24; Ctrl+Shift+P still works), again to close it. Never
                // Windows' window menu: the key, its WM_SYSCHAR and the SC_KEYMENU those would make are all kept from
                // DefWindowProc.
                WM_SYSKEYDOWN if Chord::now(VIRTUAL_KEY(wp.0 as u16)).is(Cmd::Palette) => {
                    keys::eat_char(true);
                    if self.palette.is_some() {
                        self.close_palette();
                    } else {
                        self.open_palette();
                    }
                    Some(LRESULT(0))
                }
                WM_SYSCHAR if keys::ate_char() => Some(LRESULT(0)),
                WM_SYSCOMMAND if (wp.0 & 0xFFF0) == 0xF100 && lp.0 == ' ' as isize && Chord::now(VK_SPACE).used() => Some(LRESULT(0)),
                // Alt mid-drag makes shortcuts: the card says so, and it doesn't open the window menu.
                WM_SYSKEYDOWN | WM_SYSKEYUP if VIRTUAL_KEY(wp.0 as u16) == VK_MENU && self.explorer.row_drag.as_ref().is_some_and(|d| d.active) => {
                    self.invalidate();
                    Some(LRESULT(0))
                }
                // Shift or Ctrl going down or up mid-drag changes Copy to Move on the card.
                WM_KEYUP if self.explorer.row_drag.as_ref().is_some_and(|d| d.active) => {
                    self.invalidate();
                    None
                }
                WM_KEYUP | WM_SYSKEYUP if self.key_press.is_some_and(|k| !k.2) => {
                    if let Some(k) = &mut self.key_press {
                        k.2 = true;
                    }
                    self.invalidate();
                    None
                }
                WM_KEYDOWN => {
                    let page = self.page_open();
                    // Enter or Space that closes a menu, the palette or a dialog mustn't be typed into the text under it. Set
                    // before too: what it runs may have its own message loop (a file dialog), where the character comes.
                    let over = self.over_keys();
                    let typed = over != 0 && char_waiting(self.hwnd);
                    if typed {
                        keys::eat_char(true);
                    }
                    self.key_held = lp.0 & (1 << 30) != 0;
                    let r = self.key_down(VIRTUAL_KEY(wp.0 as u16), false);
                    self.key_held = false;
                    if typed && self.over_keys() == over {
                        keys::eat_char(false);
                    }
                    // Settings opened with a letter: its character isn't typed into Settings' search box.
                    if !page && self.page_open() && char_waiting(self.hwnd) {
                        keys::eat_char(true);
                    }
                    r
                }
                WM_TIMER => {
                    match wp.0 {
                        TIMER_UPGRADE => self.upgrade(),
                        TIMER_LEAVING => self.on_leaving_timer(),
                        clean::TIMER_CLEAN => self.on_clean_timer(),
                        TIMER_CARET => self.blink_caret(),
                        TIMER_POLL => self.invalidate(),
                        indexpage::TIMER_INDEX => self.on_index_timer(),
                        document::TIMER_PAGES => {
                            let _ = KillTimer(Some(self.hwnd), document::TIMER_PAGES);
                            self.invalidate();
                        }
                        TIMER_A11Y => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_A11Y);
                            self.invalidate();
                        }
                        explorer::TIMER_RESORT => self.on_resort_timer(),
                        foldersizes::TIMER_SIZE_SHINE => self.on_size_shine_timer(),
                        // No frame came for a while mid-animation: one now (it re-arms itself while it moves).
                        TIMER_FRAMES => self.render(),
                        explorer::TIMER_RESEARCH => self.research_due(),
                        explorer::TIMER_VIEWER_OPEN => self.viewer_open_due(),
                        explorer::TIMER_DEVICES => self.devices_changed_due(),
                        explorer::TIMER_SHELL_AGAIN | explorer::TIMER_SHELL_AGAIN_2 => {
                            let _ = KillTimer(Some(self.hwnd), wp.0);
                            self.reregister_shell_windows();
                        }
                        textview::TIMER_TEXT => self.on_text_timer(),
                        TIMER_EXPLORER => self.explorer_changed_due(),
                        explorer::TIMER_LOADING => {
                            let _ = KillTimer(Some(self.hwnd), explorer::TIMER_LOADING);
                            self.invalidate();
                        }
                        TIMER_FOLDER => {
                            self.folder_change_due = None;
                            self.refresh_folder();
                            self.for_bands(|a| a.refresh_folder());
                        }
                        super::explorer::TIMER_SPRING => self.spring_tick(),
                        slideshow::TIMER_SLIDESHOW => self.on_slideshow_timer(),
                        super::awake::TIMER_AWAKE => self.sync_awake(),
                        TIMER_UPDATES => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_UPDATES);
                            self.check_updates();
                        }
                        TIMER_THUMBS => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_THUMBS);
                            self.invalidate();
                        }
                        TIMER_TOAST => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_TOAST);
                            // The pointer resting on its Undo: it stays (nothing draws meanwhile to say so).
                            if self.hover == Some(Hit::ToastUndo)
                                && let Some(t) = &mut self.toast
                            {
                                t.hold(true);
                            }
                            self.invalidate();
                        }
                        extract::TIMER_JOB_PILLS => self.invalidate(),
                        TIMER_TOOLTIP => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP);
                            if self.menu.is_none() && self.pressed.is_none() {
                                self.tooltip = self.hover;
                                self.invalidate();
                            }
                        }
                        id if id == self.viewer.anim_timer || id == viewer::TIMER_ANIM || (id >= viewer::OWN_TIMERS && id % 3 == viewer::OWN_TIMERS % 3) => {
                            // Whichever preview's viewer it is (app/previews.rs); a stray one (its preview gone) stops.
                            let id = wp.0;
                            let stepped = if self.viewer.anim_timer == id {
                                Some(self.viewer.next_frame())
                            } else {
                                self.find_band(|a| (a.viewer.anim_timer == id).then(|| a.viewer.next_frame()))
                            };
                            match stepped {
                                Some(true) => self.invalidate(),
                                Some(false) => {}
                                None => {
                                    let _ = KillTimer(Some(self.hwnd), id);
                                }
                            }
                        }
                        id if id == self.viewer.stale_timer || id == viewer::TIMER_STALE || (id >= viewer::OWN_TIMERS && id % 3 == (viewer::OWN_TIMERS + 1) % 3) => {
                            let id = wp.0;
                            let changed = if self.viewer.stale_timer == id {
                                Some(self.viewer.on_stale_timer())
                            } else {
                                self.find_band(|a| (a.viewer.stale_timer == id).then(|| a.viewer.on_stale_timer()))
                            };
                            match changed {
                                Some(true) => self.invalidate(),
                                Some(false) => {}
                                None => {
                                    let _ = KillTimer(Some(self.hwnd), id);
                                }
                            }
                        }
                        id if id == self.viewer.settle_timer || id == viewer::TIMER_SETTLE || id >= viewer::OWN_TIMERS => {
                            let known = if self.viewer.settle_timer == id {
                                self.viewer.on_settle_timer();
                                true
                            } else {
                                self.find_band(|a| (a.viewer.settle_timer == id).then(|| a.viewer.on_settle_timer())).is_some()
                            };
                            if !known {
                                let _ = KillTimer(Some(self.hwnd), id);
                            }
                        }
                        TIMER_TRACE => {
                            let _ = KillTimer(Some(self.hwnd), TIMER_TRACE);
                            crate::trace::flush("1.5 s after the first frame");
                        }
                        _ => {}
                    }
                    Some(LRESULT(0))
                }
                decode::WM_DECODED => {
                    // Each preview takes what its own pool finished (app/previews.rs).
                    self.on_decoded();
                    self.for_bands(|a| a.on_decoded());
                    Some(LRESULT(0))
                }
                WM_CHAR if keys::ate_char() => Some(LRESULT(0)),
                WM_CHAR => {
                    if self.picker_live() {
                        self.picker_char(wp.0 as u16);
                    } else if self.theme_list_live() {
                        // Nothing's typed into it.
                    } else if self.dialog.is_some() {
                        self.dialog_char(wp.0 as u16);
                    } else if self.palette.is_some() {
                        self.palette_char(wp.0 as u16);
                    } else if self.batch.is_some() {
                        self.batch_char(wp.0 as u16);
                    } else if self.find_char(wp.0 as u16) {
                        // Settings' search box took it (typing anywhere on Settings searches).
                    } else if self.filter_menu_char(wp.0 as u16) {
                        // The filter menu's search box took it.
                    } else if self.doc_find_focused() && self.menu.is_none() {
                        self.doc_find_char(wp.0 as u16);
                    } else if self.archive_find_focused() && self.menu.is_none() {
                        self.archive_find_char(wp.0 as u16);
                    } else if self.page_entry.is_some() && self.menu.is_none() {
                        self.page_entry_char(wp.0 as u16);
                    } else if self.info_editing() && self.menu.is_none() && !self.page_open() {
                        self.info_edit_char(wp.0 as u16);
                    } else if self.text_focused() && self.menu.is_none() && !self.page_open() {
                        self.text_char(wp.0 as u16);
                    } else if self.explorer.field.is_some() {
                        let u = wp.0 as u16;
                        if u >= 0x20 && u != 0x7F {
                            self.explorer_char(u);
                        }
                    } else if self.menu.is_none() && self.explorer_shown() && self.explorer.focused {
                        // A letter or digit starts the filter with it (as its key down was kept from the viewer's keys).
                        if char::from_u32(wp.0 as u32).is_some_and(|c| c.is_alphanumeric()) {
                            self.explorer_type_to_filter(wp.0 as u16);
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_SYSKEYDOWN
                    if self.dialog.is_none()
                        && self.menu.is_none()
                        && self.palette.is_none()
                        && self.batch.is_none()
                        && !self.page_open()
                        && self.text_focused()
                        && matches!(VIRTUAL_KEY(wp.0 as u16), VK_F | VK_E | VK_V) =>
                {
                    let vk = VIRTUAL_KEY(wp.0 as u16);
                    // A command given that key goes first, unless it's one that does nothing from here (the file list's).
                    if Chord::now(vk).used() {
                        self.key_held = lp.0 & (1 << 30) != 0;
                        let r = self.key_down(vk, true);
                        self.key_held = false;
                        if r.is_some() {
                            keys::eat_char(true);
                            return r;
                        }
                    }
                    let k = match vk {
                        VK_F => 0,
                        VK_E => 1,
                        _ => 2,
                    };
                    self.text_menubar_click(k);
                    Some(LRESULT(0))
                }
                // A command with Alt (Alt+P the preview, Alt+Left back) runs from wherever the keyboard is, but a menu or a
                // popup over the window has it first.
                WM_SYSKEYDOWN if self.menu.is_none() && self.dialog.is_none() && self.palette.is_none() && self.batch.is_none() && !self.picker_live() && Chord::now(VIRTUAL_KEY(wp.0 as u16)).used() => {
                    self.key_held = lp.0 & (1 << 30) != 0;
                    let r = self.key_down(VIRTUAL_KEY(wp.0 as u16), true);
                    self.key_held = false;
                    keys::eat_char(r.is_some());
                    r
                }
                WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION => {
                    self.place_ime();
                    None
                }
                crate::explorer::WM_EXPLORER_LISTED => {
                    let l = Box::from_raw(lp.0 as *mut explorer::Listed);
                    // The other pane's (panes.rs): handed to it.
                    let key = l.serial as u64 >> 40;
                    if self.is_other_pane(key) {
                        self.with_pane(key, |a| a.on_explorer_listed(*l));
                    } else {
                        self.on_explorer_listed(*l);
                        // Restored with another pane's keys (`restore_dual`): now the first pane has its place.
                        if let Some(k) = self.focus_second.take() {
                            self.focus_key(k);
                        }
                    }
                    Some(LRESULT(0))
                }
                crate::explorer::WM_FOLDER_CHANGED => {
                    if self.folder_watch.is_some() || self.dual.as_ref().is_some_and(|d| d.bands.iter().any(|b| b.preview.watching())) {
                        let since = *self.folder_change_due.get_or_insert_with(std::time::Instant::now);
                        SetTimer(Some(self.hwnd), TIMER_FOLDER, explorer::folder_settle_wait(since), None);
                    }
                    Some(LRESULT(0))
                }
                crate::explorer::WM_DRAG_OUT => {
                    self.explorer_drag_out();
                    Some(LRESULT(0))
                }
                super::shellwindow::WM_SHELL_SELECT => {
                    let p = Box::from_raw(lp.0 as *mut PathBuf);
                    self.reveal_from_shell(*p, wp.0 as u32 & SVSI_DESELECTOTHERS.0 as u32 == 0);
                    Some(LRESULT(0))
                }
                crate::search::WM_SEARCH => {
                    let b = Box::from_raw(lp.0 as *mut crate::search::Batch);
                    if self.is_other_pane(b.serial >> 40) {
                        self.with_pane(b.serial >> 40, |a| a.on_search_batch(*b));
                    } else {
                        self.on_search_batch(*b);
                    }
                    Some(LRESULT(0))
                }
                crate::explorer::WM_DRIVES => {
                    let d = Box::from_raw(lp.0 as *mut Vec<crate::explorer::Row>);
                    self.on_drives(*d, wp.0 == 1);
                    Some(LRESULT(0))
                }
                crate::explorer::WM_SUBFOLDERS => {
                    let s = Box::from_raw(lp.0 as *mut explorer::Subfolders);
                    self.on_subfolders(*s);
                    Some(LRESULT(0))
                }
                crate::explorer::WM_DIMENSIONS => {
                    let d = Box::from_raw(lp.0 as *mut Vec<(PathBuf, explorer::Meta)>);
                    self.on_meta(*d);
                    Some(LRESULT(0))
                }
                crate::explorer::WM_EXPLORER_CHANGED => {
                    if self.is_other_pane(wp.0 as u64) {
                        self.with_pane(wp.0 as u64, |a| a.on_explorer_changed());
                    } else {
                        self.on_explorer_changed();
                    }
                    Some(LRESULT(0))
                }
                // Mouse buttons 4 and 5: Back / Forward. Over the explorer (or in browse mode, or with no file up)
                // through its folders; viewing a file, through the files shown, as a browser's pages.
                WM_XBUTTONUP if self.palette.is_some() || self.batch.is_some() || self.page_open() || self.picker_live() => Some(LRESULT(1)),
                WM_XBUTTONUP if self.menu.is_some() => {
                    self.close_menu();
                    Some(LRESULT(1))
                }
                WM_XBUTTONUP if self.dialog.is_none() => {
                    let (x, y) = self.dip_from_lparam(lp);
                    // (The pane under the pointer, as a click there.)
                    self.pane_press_focus(x, y);
                    let viewing = self.viewer.current.is_some() && !self.browsing();
                    let explorer = self.explorer_shown() && (!viewing || x < self.explorer_rect().right);
                    let back = (wp.0 >> 16) & 0xFFFF == 1;
                    // Over an archive: its folders first, then (with nowhere left to go) the files viewed.
                    let over_archive = self.archive_only || self.archive_shown() && matches!(self.hit(x, y), Some(Hit::ArchiveCard | Hit::ArchiveList | Hit::ArchiveRow(_)));
                    if over_archive && (self.archive_history(back) || self.archive_only) {
                    } else if explorer {
                        if back { self.explorer_back() } else { self.explorer_forward() }
                    } else if viewing {
                        self.trail_step(if back { -1 } else { 1 });
                    }
                    Some(LRESULT(1))
                }
                WM_DROPFILES => {
                    let drop = HDROP(wp.0 as _);
                    let n = DragQueryFileW(drop, u32::MAX, None);
                    let mut paths = Vec::new();
                    for i in 0..n {
                        let len = DragQueryFileW(drop, i, None) as usize;
                        let mut buf = vec![0u16; len + 1];
                        DragQueryFileW(drop, i, Some(&mut buf));
                        buf.truncate(len);
                        paths.push(PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&buf)));
                    }
                    DragFinish(drop);
                    self.dropped(paths);
                    Some(LRESULT(0))
                }
                folders::WM_FOLDER_HANDLER if wp.0 == 2 => {
                    self.invalidate();
                    Some(LRESULT(0))
                }
                folders::WM_FOLDER_HANDLER => {
                    self.on_open_folders_set(wp.0 == 1, lp.0 == 1);
                    Some(LRESULT(0))
                }
                crate::shellmenu::WM_SHELL_MENU => {
                    let b = Box::from_raw(lp.0 as *mut crate::shellmenu::Built);
                    self.on_shell_menu(*b);
                    Some(LRESULT(0))
                }
                crate::store::WM_UPDATE_STATUS => {
                    self.update = crate::store::UpdateStatus::from_u8(wp.0 as u8);
                    self.update_restart();
                    self.invalidate();
                    Some(LRESULT(0))
                }
                WM_COPYDATA => {
                    let cds = &*(lp.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
                    let Some(launch) = crate::instance::received(cds) else { return None };
                    // 2: a new window opens, so the launch shouldn't bring this one forward (instance.rs). A file opens
                    // in a viewer window of its own; a folder too when this is a viewer window.
                    let window = matches!(launch, crate::instance::Launch::Explorer | crate::instance::Launch::File(_))
                        || ((self.view_only || self.leaving) && matches!(launch, crate::instance::Launch::Folder(_)));
                    // Opened once the sender has its answer: inside its SendMessage every outgoing COM call fails
                    // (RPC_E_CANTCALLOUT_ININPUTSYNCCALL), so the folder went unregistered in the shell's window list
                    // and the next "Show in folder" there relaunched it and hung its caller 20 s (shellwindow.rs).
                    let boxed = Box::into_raw(Box::new(launch));
                    if PostMessageW(Some(self.hwnd), WM_ACTIVATED, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                        self.activated(*Box::from_raw(boxed));
                    }
                    Some(LRESULT(if window { 2 } else { 1 }))
                }
                WM_ACTIVATED => {
                    let launch = Box::from_raw(lp.0 as *mut crate::instance::Launch);
                    let folder = matches!(*launch, crate::instance::Launch::Folder(_));
                    if folder {
                        super::shellwindow::log(&format!("hand-over: {:?}", launch));
                    }
                    self.activated(*launch);
                    if folder {
                        // The shell that opened it may wait for a registration: make them again once it waits.
                        SetTimer(Some(self.hwnd), explorer::TIMER_SHELL_AGAIN, 400, None);
                        SetTimer(Some(self.hwnd), explorer::TIMER_SHELL_AGAIN_2, 1500, None);
                    }
                    Some(LRESULT(0))
                }
                multi::WM_TAGS_CHANGED => {
                    self.explorer_tags_changed();
                    Some(LRESULT(0))
                }
                crate::doctext::WM_DOC_TEXT => {
                    self.on_doc_text();
                    Some(LRESULT(0))
                }
                crate::pages::WM_PAGE_RENDERED => {
                    self.on_pages_rendered();
                    self.for_bands(|a| a.on_pages_rendered());
                    Some(LRESULT(0))
                }
                crate::quickfind::WM_QUICK_FOUND => {
                    let a = Box::from_raw(lp.0 as *mut crate::quickfind::Answer);
                    self.on_quick_found(*a);
                    Some(LRESULT(0))
                }
                sheetview::WM_SHEET_LOADED => {
                    let l = Box::from_raw(lp.0 as *mut sheetview::Loaded);
                    let mut l = Some(*l);
                    self.on_sheet_loaded(&mut l);
                    if l.is_some() {
                        self.for_bands(|a| a.on_sheet_loaded(&mut l));
                    }
                    Some(LRESULT(0))
                }
                model::WM_MODEL_LOADED => {
                    let l = Box::from_raw(lp.0 as *mut model::Loaded);
                    // By its load, not its path: two panes can show the same model. (None waits for one that's been replaced.)
                    let id = l.id;
                    let mut l = Some(*l);
                    if self.model.as_ref().is_some_and(|m| m.waits_for(id)) {
                        self.on_model_loaded(l.take().unwrap());
                    } else {
                        self.find_band(|a| a.model.as_ref().is_some_and(|m| m.waits_for(id)).then(|| a.on_model_loaded(l.take().unwrap())));
                    }
                    Some(LRESULT(0))
                }
                crate::spell::WM_SPELLED | crate::syntax::WM_CHECKED => {
                    self.invalidate();
                    Some(LRESULT(0))
                }
                crate::thumbs::WM_THUMBS => {
                    self.on_thumbs();
                    Some(LRESULT(0))
                }
                crate::media::WM_MEDIA_BUTTON => {
                    self.media_button(wp.0);
                    Some(LRESULT(0))
                }
                crate::shell_icons::WM_SHELL_CHANGED => {
                    crate::shell_icons::changed_soon();
                    Some(LRESULT(0))
                }
                crate::shell_icons::WM_SHELL_ICONS => {
                    self.invalidate();
                    Some(LRESULT(0))
                }
                home::WM_RECENTS => {
                    let list = Box::from_raw(lp.0 as *mut Vec<home::Recent>);
                    self.on_recents(*list);
                    Some(LRESULT(0))
                }
                info_many::WM_EXIF_MANY => {
                    let r = Box::from_raw(lp.0 as *mut info_many::ManyResult);
                    self.on_exif_many(*r);
                    Some(LRESULT(0))
                }
                info::WM_EXIF => {
                    let r = Box::from_raw(lp.0 as *mut info::ExifResult);
                    self.on_exif(*r);
                    Some(LRESULT(0))
                }
                crate::fileops::WM_FILE_OP => {
                    let done = Box::from_raw(lp.0 as *mut crate::fileops::Done);
                    self.on_file_op(*done);
                    Some(LRESULT(0))
                }
                WM_GPU_READY => {
                    let dev = Box::from_raw(lp.0 as *mut gfx::Sendable<gfx::Device>);
                    self.on_gpu_ready(dev.0);
                    Some(LRESULT(0))
                }
                WM_GPU_LOST => {
                    self.gpu_gone();
                    Some(LRESULT(0))
                }
                WM_LISTED => {
                    let listing = Box::from_raw(lp.0 as *mut Listing);
                    // The other pane's preview asked for this folder (and this one didn't): it's that one's.
                    let mut listing = Some(*listing);
                    if !listing.as_ref().is_some_and(|l| self.wants_listing(&l.folder)) {
                        let folder = listing.as_ref().map(|l| l.folder.clone()).unwrap_or_default();
                        self.find_band(|a| a.wants_listing(&folder).then(|| a.on_listed(listing.take().unwrap())));
                    }
                    if let Some(l) = listing {
                        self.on_listed(l);
                    }
                    Some(LRESULT(0))
                }
                WM_SIZE => {
                    crate::trace::early(|| format!("launch: WM_SIZE {} {}x{}", wp.0, lp.0 & 0xFFFF, (lp.0 >> 16) & 0xFFFF));
                    self.client_w = (lp.0 & 0xFFFF) as u32;
                    self.client_h = ((lp.0 >> 16) & 0xFFFF) as u32;
                    self.maximized = wp.0 as u32 == SIZE_MAXIMIZED;
                    self.track_normal_rect();
                    self.menu = None;
                    self.tooltip = None;
                    if self.client_w > 0 && self.client_h > 0 {
                        let dpi = self.ui_dpi();
                        if let Some(g) = &mut self.gfx {
                            let _ = g.resize(self.client_w, self.client_h, dpi);
                        }
                        self.layout_changed();
                        self.render();
                    }
                    Some(LRESULT(0))
                }
                WM_DPICHANGED if super::dpi_override().is_some() => Some(LRESULT(0)),
                WM_DPICHANGED => {
                    self.dpi = (wp.0 & 0xFFFF) as u32;
                    let r = &*(lp.0 as *const RECT);
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    // (The same size in pixels sends no WM_SIZE.)
                    self.scale_changed();
                    self.check_colour();
                    Some(LRESULT(0))
                }
                WM_GETMINMAXINFO => {
                    let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                    mmi.ptMinTrackSize = POINT { x: (520.0 * self.scale()) as i32, y: (380.0 * self.scale()) as i32 };
                    Some(LRESULT(0))
                }
                WM_NCACTIVATE => {
                    crate::trace::early(|| format!("launch: WM_NCACTIVATE {}", wp.0));
                    None
                }
                WM_ACTIVATE => {
                    crate::trace::early(|| format!("launch: WM_ACTIVATE {} other {}", wp.0 & 0xFFFF, describe_window(HWND(lp.0 as _))));
                    self.active = (wp.0 & 0xFFFF) as u32 != WA_INACTIVE;
                    crate::trace::perf(format!("WM_ACTIVATE {:?} active={}", self.hwnd.0, self.active));
                    if !self.active {
                        self.close_menu();
                        self.hide_tooltip();
                    } else {
                        // SDR content brightness has no message of its own.
                        self.check_colour();
                        // The Recycle Bin may have been emptied elsewhere meanwhile.
                        crate::shell_icons::bin_changed();
                        // The caret fades again (it held still while away, and its timer stopped).
                        crate::ui::caret_wake();
                        self.archive_came_back();
                    }
                    self.invalidate();
                    None
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(self.hwnd, &mut ps);
                    if self.paint_can_wait() {
                        // A vsync went by without a picture due: no frame, the next asked for.
                        let _ = EndPaint(self.hwnd, &ps);
                        self.invalidate_for_video();
                        return Some(LRESULT(0));
                    }
                    self.render();
                    let _ = EndPaint(self.hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_MOVE => {
                    self.track_normal_rect();
                    self.check_monitor_after_move();
                    None
                }
                WM_ENTERSIZEMOVE => {
                    self.size_moving = true;
                    self.close_menu();
                    None
                }
                WM_EXITSIZEMOVE => {
                    self.size_moving = false;
                    self.track_normal_rect();
                    self.check_colour();
                    None
                }
                WM_DISPLAYCHANGE => {
                    // Another resolution: full screen fills it again.
                    if self.fullscreen.is_some() {
                        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                        if GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                            let r = mi.rcMonitor;
                            let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                        }
                    }
                    self.check_colour();
                    None
                }
                // A USB drive, disc, phone or mapped drive came or went: Windows tells every top-level window (volumes
                // as arrival/removal, phones and other devices as DBT_DEVNODES_CHANGED). The sidebar follows.
                WM_DEVICECHANGE if matches!(wp.0 as u32, 0x8000 | 0x8004 | 0x0007) => {
                    self.devices_changed();
                    None
                }
                // Windows went dark or light: a theme that matches Windows follows it.
                multi::WM_PATH_NEWS => {
                    self.on_path_news();
                    Some(LRESULT(0))
                }
                crate::print::WM_PRINT_TROUBLE => {
                    let text = Box::from_raw(lp.0 as *mut String);
                    self.show_toast(text.as_str(), false);
                    Some(LRESULT(0))
                }
                multi::WM_SETTINGS_TROUBLE => {
                    let text = if wp.0 == multi::UNREAD {
                        "Looker couldn't read its settings file and is using the defaults for now. Your settings are still there: close Looker and open it again."
                    } else {
                        "Looker couldn't save its settings. Check that the drive Windows is on isn't full."
                    };
                    self.show_toast(text, false);
                    // (Long enough to read.)
                    self.toast.as_mut().unwrap().hold_ms = 6000.0;
                    Some(LRESULT(0))
                }
                multi::WM_SETTINGS_SYNC => {
                    self.on_settings_sync();
                    Some(LRESULT(0))
                }
                super::tabmove::WM_TAB_HOVER => {
                    self.on_tab_hover(wp.0, lp.0);
                    Some(LRESULT(0))
                }
                super::tabmove::WM_TAB_ADOPT => {
                    let moved = *Box::from_raw(lp.0 as *mut super::tabmove::MovedTab);
                    self.on_tab_adopt(moved);
                    Some(LRESULT(0))
                }
                crate::syncstatus::WM_SYNC_STATUS => {
                    self.on_sync_status();
                    Some(LRESULT(0))
                }
                crate::foldersize::WM_FOLDER_SIZES => {
                    self.on_folder_sizes();
                    Some(LRESULT(0))
                }
                WM_TIMECHANGE => {
                    super::forget_date_texts();
                    self.invalidate();
                    None
                }
                WM_SETTINGCHANGE => {
                    // "Animation effects" may have been switched (SPI_SETCLIENTAREAANIMATION), the date format or time
                    // zone changed.
                    crate::motion::refresh();
                    super::forget_date_texts();
                    if lp.0 == 0 {
                        return None;
                    }
                    let area = windows::core::PCWSTR(lp.0 as *const u16).to_string().unwrap_or_default();
                    if area == "ImmersiveColorSet" && self.settings.follow_windows() {
                        settings::save(&self.settings);
                        self.apply_theme();
                    }
                    // Transparency effects switched (it's announced as a colour set change too).
                    if area == "ImmersiveColorSet" {
                        self.taskbar_colour_changed();
                        self.apply_mica();
                    }
                    None
                }
                // Screen readers asking for the window (a11y.rs).
                WM_GETOBJECT => self.uia_object(wp, lp),
                uia::WM_UIA_INVOKE => {
                    self.a11y_invoke(wp.0 as u32 as i32);
                    Some(LRESULT(0))
                }
                uia::WM_UIA_SELECT => {
                    self.text_uia_select();
                    Some(LRESULT(0))
                }
                super::batchrename::WM_RENAME_ITEMS => {
                    self.on_rename_items(lp);
                    Some(LRESULT(0))
                }
                super::batchrename::WM_RENAME_PAIRS => {
                    self.on_rename_pairs(lp);
                    Some(LRESULT(0))
                }
                super::batchrename::WM_RENAME_DONE => {
                    self.on_rename_done(wp.0, lp.0 as usize);
                    Some(LRESULT(0))
                }
                // A batch rename window: remembers how it was left, nothing else of a window's.
                // Windows' Open or Save dialog is up over it, and answers to it: it stays until that's closed.
                WM_CLOSE if !IsWindowEnabled(self.hwnd).as_bool() => {
                    reopen::forget();
                    Some(LRESULT(0))
                }
                // A photo double-clicked a moment ago is still to open: its window first (it stayed hidden, and Looker running).
                WM_CLOSE if self.viewer_due.is_some() => {
                    self.viewer_open_due();
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    Some(LRESULT(0))
                }
                WM_CLOSE if self.rename_owner.is_some() => {
                    self.rename_window_closing();
                    None
                }
                // A zip or unzip's window, its work over (`job_message`).
                WM_CLOSE if self.job.is_some() => None,
                // Closed already, and hidden until the file work is done.
                WM_CLOSE if self.leaving => multi::work_left().then_some(LRESULT(0)),
                WM_CLOSE => {
                    if self.ask_edit_close() || self.ask_info_close() || self.ask_style_close(true) {
                        // (Minimized, the question would wait unseen.)
                        if IsIconic(self.hwnd).as_bool() {
                            let _ = ShowWindowAsync(self.hwnd, if multi::test_run() { SW_SHOWNOACTIVATE } else { SW_RESTORE });
                        }
                        return Some(LRESULT(0));
                    }
                    multi::close_renamer_of(self.hwnd);
                    self.close_texts(); // unsaved edits are saved, as when moving to another file
                    self.stop_jobs_for_close();
                    self.save_placement();
                    self.finish_first().then_some(LRESULT(0))
                }
                // Windows is about to shut down, sign out or replace Looker's files: not over something unsaved or file work
                // still going. Windows shows why and offers to go on anyway.
                WM_QUERYENDSESSION if lp.0 as u32 & ENDSESSION_CRITICAL == 0 && self.hold_shutdown() => Some(LRESULT(0)),
                // Windows is shutting down or signing out: the process may end without another message, so what a close
                // keeps is written now.
                WM_ASK_UNSAVED => {
                    if self.edit.as_ref().is_none_or(|e| !e.saving) && !self.ask_edit_close() && !self.ask_info_close() {
                        self.ask_style_close(true);
                    }
                    Some(LRESULT(0))
                }
                WM_ENDSESSION => {
                    if wp.0 != 0 {
                        if self.rename_owner.is_some() {
                            self.rename_window_closing();
                        } else if self.job.is_none() && !self.leaving {
                            self.close_texts();
                            self.save_placement();
                        }
                        self.keep_places();
                        crate::settings::flush();
                    } else {
                        let _ = windows::Win32::System::Shutdown::ShutdownBlockReasonDestroy(self.hwnd);
                    }
                    None
                }
                WM_DESTROY => {
                    self.explorer.shell_windows.clear(); // out of the shell's list of folder windows
                    self.keep_places();
                    if let Some(p) = self.current_path() {
                        crate::tempfiles::let_go(p);
                    }
                    self.close_video(); // stops the sound now, and traces its counts
                    crate::shell_icons::forget(self.hwnd);
                    super::awake::forget(self.hwnd);
                    crate::foldersize::forget_window(self.hwnd.0 as isize);
                    let _ = windows::Win32::System::Ole::RevokeDragDrop(self.hwnd);
                    // The last window ends the process; another's App is dropped in WM_NCDESTROY (multi.rs).
                    if multi::remove(self.hwnd) == 0 {
                        crate::trace::flush("window closed");
                        PostQuitMessage(0);
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            }
        }
    }
}

impl App {
    /// Something here would be lost if Windows shut down now: it hears why, and the window asks what to do with it.
    fn hold_shutdown(&mut self) -> bool {
        let why = if self.edit.as_ref().is_some_and(|e| e.saving || e.changed()) {
            w!("A photo edit isn't saved yet.")
        } else if self.info_unsaved_files() > 0 {
            w!("The photo details you changed aren't saved yet.")
        } else if self.page.as_ref().is_some_and(|p| p.open) && self.style_dirty() {
            w!("The subtitle style you changed isn't saved yet.")
        } else if multi::work_left() {
            w!("Looker is still working on your files.")
        } else {
            return false;
        };
        unsafe {
            let _ = windows::Win32::System::Shutdown::ShutdownBlockReasonCreate(self.hwnd, why);
            let _ = PostMessageW(Some(self.hwnd), WM_ASK_UNSAVED, WPARAM(0), LPARAM(0));
        }
        true
    }
}

/// A character this key press makes is already on its way (`TranslateMessage` posts it before the key is handled).
pub(super) fn char_waiting(hwnd: HWND) -> bool {
    let mut m = MSG::default();
    unsafe { PeekMessageW(&mut m, Some(hwnd), WM_CHAR, WM_CHAR, PM_NOREMOVE).as_bool() }
}

/// The character this key press makes is one to type (or an accent for the next one), not a control code.
fn types_char(hwnd: HWND) -> bool {
    let mut m = MSG::default();
    unsafe { PeekMessageW(&mut m, Some(hwnd), WM_CHAR, WM_DEADCHAR, PM_NOREMOVE).as_bool() && m.wParam.0 >= 0x20 }
}

/// "class (pid n)" of a window, for the launch log (which window took or gave the focus).
fn describe_window(h: HWND) -> String {
    if h.0.is_null() {
        return "none".into();
    }
    unsafe {
        let mut buf = [0u16; 64];
        let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(h, &mut buf);
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(h, Some(&mut pid));
        format!("{} (pid {pid})", String::from_utf16_lossy(&buf[..n.max(0) as usize]))
    }
}

fn caption_for(ht: u32) -> Option<Caption> {
    match ht {
        HTMINBUTTON => Some(Caption::Min),
        HTMAXBUTTON => Some(Caption::Max),
        HTCLOSE => Some(Caption::Close),
        _ => None,
    }
}

impl Hit {
    /// What takes the hand cursor: buttons, links, sliders. Every part is named here, with no `_` arm, so a new one
    /// doesn't build until it's in one list or the other (an archive's buttons and the photo editor's kept the arrow).
    /// The parts with a cursor of their own (edges, text boxes, the toolbar's, which can be off) are in `WM_SETCURSOR`.
    pub(super) fn clicks(self) -> bool {
        match self {
            Hit::HomeFile | Hit::HomeFolder | Hit::RecentRow(_) | Hit::RecentClear | Hit::DefaultHint
            | Hit::DefaultHintClose | Hit::Reveal | Hit::StatusMore | Hit::PageNav(_) | Hit::FindClear | Hit::FindOpen(_)
            | Hit::NoteFold(_) | Hit::PageClose | Hit::Combo(_) | Hit::Toggle(_) | Hit::IndexDrive(_) | Hit::Revert(_)
            | Hit::TextSizeStep(_) | Hit::UiScaleStep(_) | Hit::SpacingStep(_) | Hit::SlideStep(_) | Hit::VolumeStep(_)
            | Hit::ScrollStep(..) | Hit::ThemeChip(_) | Hit::ThemeBox(_) | Hit::PickerSv | Hit::PickerHue
            | Hit::PickerPreset(_) | Hit::PickerDone | Hit::PickerCancel | Hit::PageLink(_) | Hit::KeyBox(..)
            | Hit::KeyOff(..) | Hit::KeyReset(_) | Hit::FileKind(_) | Hit::FileOpener(_) | Hit::FileTypeBack(_)
            | Hit::FileTypeRemove(_) | Hit::FileTypeAdd(_) | Hit::KeyFindClear | Hit::PresetRow(..) | Hit::PresetAct(..)
            | Hit::StyleStep(..) | Hit::StyleColour(_) | Hit::StyleScene(_) | Hit::DialogButton(_) | Hit::StripCell(_)
            | Hit::RowArrow(_) | Hit::RowSize(_) | Hit::GroupHead(_) | Hit::ExplorerSignIn | Hit::ExplorerBack
            | Hit::ExplorerForward | Hit::ExplorerUp | Hit::ExplorerRefresh | Hit::ExplorerHistory | Hit::ExplorerLayout
            | Hit::ExplorerSort | Hit::ExplorerPreview | Hit::InspectorSide | Hit::ExplorerCommand(_) | Hit::ToastUndo
            | Hit::TitleLogo | Hit::SideSettings | Hit::Crumb(_) | Hit::CrumbChevron(_) | Hit::CrumbMore
            | Hit::CrumbPopupRow(_) | Hit::CrumbPopupUp | Hit::CrumbPopupClose | Hit::FilterPopRow(_)
            | Hit::FilterPopForget(_) | Hit::PathClear | Hit::ColHeader(_) | Hit::ExplorerFilterClear
            | Hit::ExplorerFilterMenu | Hit::RailIcon(_) | Hit::SideRow(_) | Hit::TabClose(_) | Hit::TabNew
            | Hit::SideChevron(_) | Hit::MenuSwatch(..) | Hit::InfoPath | Hit::InfoRow(_) | Hit::InfoEdit(_)
            | Hit::InfoStar(_) | Hit::InfoAdd | Hit::InfoHistogram | Hit::InfoSave | Hit::InfoDiscard | Hit::GetExtension
            | Hit::VideoPlay | Hit::VideoStop | Hit::VideoSeek | Hit::VideoMute | Hit::VideoVolume | Hit::VideoSettings
            | Hit::VideoTime | Hit::VideoFullscreen | Hit::VideoPrevChapter | Hit::VideoNextChapter | Hit::VideoLoop
            | Hit::VideoSpeed | Hit::VideoSubs | Hit::MotionBadge | Hit::ArchiveBack | Hit::ArchiveForward
            | Hit::ArchiveUp | Hit::ArchiveRefresh | Hit::ArchiveHistory | Hit::ArchiveCrumb(_) | Hit::ArchiveCrumbChevron(_) | Hit::ArchiveCrumbMore | Hit::ArchiveExtractAll | Hit::ArchiveExtractTo | Hit::ArchiveUnlock
            | Hit::ArchiveWindow | Hit::ArchiveCol(_) | Hit::ArchiveTool(_) | Hit::ArchiveAddTo(_) | Hit::ArchiveSetPassword | Hit::ArchiveBranch(_)
            | Hit::ArchiveChevron(_) | Hit::ArchiveFindClear
            | Hit::AudioClear | Hit::PageMapPage(_) | Hit::TextButton(_) | Hit::TextFoot(_) | Hit::TextMenuBar(_)
            | Hit::ModelCube | Hit::DocFindButton(_) | Hit::SheetTab(_) | Hit::BatchToggle(_) | Hit::BatchButton(_)
            | Hit::DialogFieldClear | Hit::DialogChoice(..) | Hit::RipCancel | Hit::ExtractCancel | Hit::JobPause
            | Hit::PasteCancel | Hit::EditAspect(_) | Hit::EditOrient(_) | Hit::EditTool(_) | Hit::EditStraighten
            | Hit::EditExposure | Hit::EditAdjust(_) | Hit::EditCurve | Hit::EditCurveChannel(_) | Hit::EditCopy
            | Hit::EditPaste | Hit::EditUndo | Hit::EditRedo | Hit::EditBefore | Hit::EditReset | Hit::EditCancel
            | Hit::EditSave | Hit::EditSaveCopy => true,
            // Files, tabs and menus keep the arrow, as Windows' do; the rest is surfaces, text boxes and edges.
            Hit::Tool(_) | Hit::Viewport | Hit::WelcomeSurface | Hit::Welcome(_) | Hit::PageSurface | Hit::PageCard
            | Hit::PageNavOn(_) | Hit::FindBox | Hit::PageThumb | Hit::SettingCard(_) | Hit::IndexDriveAnim(_)
            | Hit::IndexDrivePress(_) | Hit::RevertShow(_) | Hit::ToggleAnim(_) | Hit::TogglePress(_) | Hit::PickerOutside
            | Hit::PickerCard | Hit::PickerHex | Hit::FileTypeBox | Hit::KeyFind | Hit::PresetFooter(_)
            | Hit::PresetRowOn(..) | Hit::MenuItem(_) | Hit::MenuSurface | Hit::MenuField | Hit::MenuThumb(_)
            | Hit::MenuEdge(..) | Hit::Strip | Hit::StripGrip | Hit::StripFadeLeft | Hit::StripFadeRight
            | Hit::ExplorerCard | Hit::ExplorerList | Hit::ExplorerRow(_) | Hit::ExplorerGrip | Hit::OtherPane(_)
            | Hit::PaneSplitter(_) | Hit::CrumbArea | Hit::ExplorerPath | Hit::CrumbPopup | Hit::CrumbPopupThumb
            | Hit::CrumbPopupEdge | Hit::FilterPop | Hit::ColEdge(_) | Hit::ColumnRow(..) | Hit::ColumnPane(_)
            | Hit::ColumnEdge(_) | Hit::ColumnHScroll | Hit::ExplorerThumb | Hit::ExplorerFilter | Hit::ExplorerRename
            | Hit::Sidebar | Hit::SidebarGrip | Hit::PreviewGrip | Hit::OtherPreviewGrip(_) | Hit::FlyoutGrip
            | Hit::StickyGuide | Hit::FilterOpen | Hit::ArchiveTools | Hit::FilterFocus | Hit::FilterActive | Hit::FilterFunnel | Hit::Tab(_)
            | Hit::SideHeader(_) | Hit::InfoCard | Hit::InfoGrip | Hit::InfoField | Hit::VideoBar | Hit::VideoSeekHeld
            | Hit::VideoVolumeHeld | Hit::ArchiveCard | Hit::ArchiveList | Hit::ArchiveRow(_) | Hit::AudioWave
            | Hit::ArchiveScroll(_) | Hit::ArchiveColEdge(_) | Hit::ArchiveTree | Hit::ArchiveTreeGrip | Hit::ArchiveFind
            | Hit::AudioScroll | Hit::TextView | Hit::TextScroll | Hit::TextHScroll | Hit::DocScroll | Hit::PageMap
            | Hit::PageMapScroll | Hit::TextBar | Hit::TextField(_) | Hit::DocFind | Hit::DocFindField | Hit::SheetCard
            | Hit::SheetGrid | Hit::SheetColHeader | Hit::SheetRowHeader | Hit::SheetCorner | Hit::SheetVScroll
            | Hit::SheetHScroll | Hit::SheetTabs | Hit::Caption(_) | Hit::DialogSurface | Hit::DialogOutside
            | Hit::BatchSurface | Hit::BatchList | Hit::BatchField(_) | Hit::PaletteSurface | Hit::PaletteCard
            | Hit::PaletteField | Hit::PaletteRow(_) | Hit::PaletteEdge(_) | Hit::PaletteThumb | Hit::DialogField
            | Hit::RipPill | Hit::ExtractPill | Hit::PastePill | Hit::EditCrop(_) | Hit::EditRotate | Hit::EditPanel => false,
        }
    }
}
