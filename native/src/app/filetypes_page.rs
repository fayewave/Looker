//! Settings' File types: a row for each kind of file with a drop-down saying what opens it from Looker:
//! Looker (for archives, Looker Archive Viewer too), Windows' default app, or an app. A kind unfolds into its types, each of which can be set apart from it, and
//! types Looker can't show can be added. The choices are `filetypes.rs`'s.

use super::menus::{Action, MenuKind};
use super::page::{Rows, Section, link, right_part};
use super::*;
use crate::filetypes::{Choices, Kind, Opener, Slot, clean};
use crate::format::EXTENSIONS;
use crate::shellverbs::{self, App as Program};
use crate::ui::{Entry, MenuItem};
use std::time::Instant;

const PICK_W: f32 = 200.0;
const PICK_H: f32 = 30.0;
/// The button that puts a type back to its kind's, and the one that takes an added type off: left of the drop-down.
const BACK_W: f32 = 28.0;
/// Where a row's name starts, past the chevron.
const NAME_X: f32 = 26.0;
/// A type's name starts here, after its extension.
const TYPE_X: f32 = 84.0;

/// Looker's own icon: white, so it's drawn in the text's colour (the light themes').
fn looker_icon() -> Option<crate::shell_icons::Kind> {
    static ICON: std::sync::OnceLock<Option<crate::shell_icons::Kind>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| std::env::current_exe().ok().map(|p| crate::shell_icons::Kind::Location(p.to_string_lossy().into_owned(), 0))).clone()
}

/// A text kept for good, for a menu row's right-hand note (`MenuItem::accel` is a `&'static str`): each made once.
pub(super) fn kept(text: &str) -> &'static str {
    use std::sync::{Mutex, OnceLock};
    static TEXTS: OnceLock<Mutex<std::collections::HashSet<&'static str>>> = OnceLock::new();
    let mut m = TEXTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = m.get(text) {
        return t;
    }
    let t: &'static str = Box::leak(text.to_string().into_boxed_str());
    m.insert(t);
    t
}

/// What a kind is found by in a search through every section: its types, and what the page is for.
fn kind_words(k: Kind) -> &'static str {
    static WORDS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    &WORDS.get_or_init(|| Kind::ALL.iter().map(|k| k.types().fold(format!("file types open with default app program{}", if *k == Kind::Archives { " archive viewer window" } else { "" }), |s, i| s + " ." + EXTENSIONS[i as usize])).collect())[k as usize]
}

/// One app: the same program, or a Store app of the same name (whose folder changes with each version). Two programs of
/// one name in different places are two apps.
fn same_app(a: &Program, b: &Program) -> bool {
    let store = |p: &Program| p.exe.is_empty() || p.exe.to_lowercase().contains(r"\windowsapps\");
    a.exe.eq_ignore_ascii_case(&b.exe) || a.name == b.name && (store(a) || store(b))
}

/// What the page calls one.
fn opener_name(o: &Opener) -> &str {
    match o {
        Opener::Archiver => "Looker Archive Viewer",
        Opener::Looker => "Looker",
        Opener::Windows => "Windows default",
        Opener::App(a) => &a.name,
    }
}

/// What opens a file, once the settings and Windows have been asked.
pub(super) enum Opens {
    Looker,
    Windows,
    App(Program),
}

impl App {
    /// What a double-click on this file opens it with. In a Looker View window's list only an app chosen for the type
    /// takes it elsewhere: the window is there to show files.
    pub(super) fn opens_with(&self, path: &Path, shown: bool) -> Opens {
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        match self.settings.open_with.of(&ext) {
            Opener::App(a) => Opens::App(a.clone()),
            _ if !shown => Opens::Windows,
            Opener::Looker | Opener::Archiver => Opens::Looker,
            Opener::Windows if self.view_only || shellverbs::opens_in_looker(path) => Opens::Looker,
            Opener::Windows => Opens::Windows,
        }
    }

    /// Opens a file in the app chosen for its type. One that's gone gives the type back to Windows' default app.
    pub(super) fn open_in_app(&mut self, path: &Path, app: &Program) {
        match shellverbs::open_in(self.hwnd, path, app) {
            Ok(()) => {}
            Err(shellverbs::Failed::Other(e)) => self.show_tab_toast(e, false),
            Err(shellverbs::Failed::Gone) => {
                let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if let Some(slot) = self.settings.open_with.source(&ext) {
                    self.settings.open_with.set(slot, Opener::Windows);
                    settings::save(&self.settings);
                }
                self.show_tab_toast(format!("{} isn't installed any more, so this opened with Windows' default app", app.name), false);
                shellverbs::open_default(self.hwnd, path);
            }
        }
    }

    // --- The page ----------------------------------------------------------------------------------

    pub(super) fn page_filetypes(&mut self, g: &Gfx, rows: &mut Rows, view: D2D_RECT_F, open: bool) {
        if rows.searching() {
            // Through every section: the kinds, each found by its types.
            self.windows_defaults_row(g, rows, open);
            for k in Kind::ALL {
                rows.keys(kind_words(k));
                self.kind_row(g, rows, k, view, open);
            }
            return;
        }
        if self.page.as_mut().is_some_and(|p| !std::mem::replace(&mut p.types_warmed, true)) {
            let exts = Kind::ALL.iter().flat_map(|k| k.typical()).map(|e| e.to_string()).collect();
            shellverbs::warm_file_types(EXTENSIONS.iter().map(|e| e.to_string()).collect(), exts);
        }
        let typed = self.page.as_ref().map(|p| p.key_find.edit.text().trim().to_lowercase()).unwrap_or_default();
        if !typed.is_empty() {
            return self.filetypes_found(g, rows, &typed, view, open);
        }
        let head = rows.heading(g, "Files Looker can show");
        if self.settings.open_with != Choices::default() {
            self.heading_link(g, head, "Reset to defaults", Hit::PageLink(link::TYPES_RESET), open);
        }
        let now = Instant::now();
        for k in Kind::ALL {
            self.kind_row(g, rows, k, view, open);
            let v = self.page.as_ref().map_or(0.0, |p| p.kind_folds[k as usize].value(now)[0]);
            if k != Kind::Pdf && v > 0.0 {
                self.types_fold(g, rows, k, v, view, open);
            }
        }
        rows.heading(g, "Files Looker can't show");
        for i in 0..self.settings.open_with.extras.len() {
            self.type_row(g, rows, Slot::Extra(i as u16), view, open);
        }
        self.add_row(g, rows, open);
        // Last on the page (2026-12-23; it was over the kinds for a version).
        rows.heading(g, "Outside Looker");
        self.windows_defaults_row(g, rows, open);
    }

    /// The way to Windows' own Default apps page (General had it, on a card of its own at its top).
    fn windows_defaults_row(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        rows.keys("file types default viewer open with photos set");
        let r = rows.button_row(g, "Windows default apps", "Choose what opens a file outside Looker, such as on the desktop");
        self.text_button(g, r, "Open", Hit::PageLink(link::DEFAULT_APP), ui::Kind::Standard, open);
    }

    /// The types unfolded under a kind, `v` of the way open: the rows under them slide down as far as they show, and what
    /// they hold comes in over it. A kind of a hundred types moves only as far as the page's bottom edge.
    fn types_fold(&mut self, g: &Gfx, rows: &mut Rows, k: Kind, v: f32, view: D2D_RECT_F, open: bool) {
        let part = (v < 1.0).then(|| (rows.fold_start(g, k.types().count(), v, view), self.hits.len()));
        for i in k.types() {
            self.type_row(g, rows, Slot::Type(i), view, open);
        }
        if let Some((fold, hits_at)) = part {
            self.hits.clip_since(hits_at, rows.fold_end(g, fold, v));
        }
    }

    /// The types a search finds: by the start of the extension, Windows' name for the type, or the kind's name.
    fn filetypes_found(&mut self, g: &Gfx, rows: &mut Rows, typed: &str, view: D2D_RECT_F, open: bool) {
        let dotted = typed.starts_with('.') || typed.starts_with("*.");
        let q = typed.trim_start_matches('*').trim_start_matches('.').to_string();
        let words = !dotted && q.chars().count() >= 3;
        let hit = |ext: &str| ext.starts_with(&q) || (words && shellverbs::type_name(ext).to_lowercase().contains(&q));
        let mut any = false;
        for k in Kind::ALL {
            let all = words && k.label().to_lowercase().contains(&q);
            let mut found: Vec<u16> = k.types().filter(|&i| all || hit(EXTENSIONS[i as usize])).collect();
            // The one typed in full comes first.
            found.sort_by_key(|&i| EXTENSIONS[i as usize] != q);
            if found.is_empty() {
                continue;
            }
            any = true;
            rows.heading(g, k.label());
            for i in found {
                self.type_row(g, rows, Slot::Type(i), view, open);
            }
        }
        let added: Vec<u16> = self.settings.open_with.extras.iter().enumerate().filter(|(_, (e, _))| hit(e)).map(|(i, _)| i as u16).collect();
        if !added.is_empty() {
            any = true;
            rows.heading(g, "Files Looker can't show");
            for i in added {
                self.type_row(g, rows, Slot::Extra(i), view, open);
            }
        }
        if any {
            return;
        }
        match clean(typed).filter(|_| dotted) {
            // A type asked for by its dot (Open with's "Change what opens .prproj files"): one press adds it.
            Some(ext) => {
                rows.heading(g, "Files Looker can't show");
                let r = rows.button_row(g, &format!(".{ext} isn't in the list yet"), "");
                self.text_button(g, r, "Add", Hit::FileTypeAdd(true), ui::Kind::Standard, open);
            }
            None => rows.note(g, "No file type matches that. If Looker can't show it, you can add it at the bottom of this page."),
        }
    }

    fn kind_row(&mut self, g: &Gfx, rows: &mut Rows, k: Kind, view: D2D_RECT_F, open: bool) {
        let searching = rows.searching();
        let r = rows.bare_row(g, k.label());
        let folds = k != Kind::Pdf && !searching;
        if r.bottom < view.top || r.top > view.bottom {
            // (Tab still stops at it.)
            if open && folds {
                self.hits.add(Hit::FileKind(k as u8), r);
            }
            if open {
                self.hits.add(Hit::FileOpener(Slot::Kind(k as u8)), right_part(r, PICK_W, PICK_H));
            }
            return;
        }
        let t = theme::raised();
        let name_x = if searching { r.left } else { r.left + NAME_X };
        if folds {
            let id = Hit::FileKind(k as u8);
            if open {
                self.hits.add(id, rect(rows.x, r.top, rows.w, r.bottom - r.top));
            }
            let (on, v) = self.page.as_ref().map_or((false, 0.0), |p| {
                let e = &p.kind_folds[k as usize];
                (e.target()[0] > 0.0, e.value(Instant::now())[0])
            });
            self.a11y_mark(id, super::a11y::Mark::Toggle(on));
            let hov = self.state(id, open).hover;
            let (cr, ink) = (rect(r.left - 1.0, r.top, 16.0, r.bottom - r.top), theme::mix(t.label, t.text, hov));
            if v > 0.0 && v < 1.0 {
                // The chevron turns down with the fold.
                g.turned(90.0 * v, (cr.left + cr.right) / 2.0, (cr.top + cr.bottom) / 2.0, || g.text(&[0xE76C], &g.fonts.caption_icons, cr, ink, Align::Center));
            } else {
                g.text(&[if v > 0.0 { 0xE70D } else { 0xE76C }], &g.fonts.caption_icons, cr, ink, Align::Center);
            }
        }
        let b = self.opener_box(g, r, Slot::Kind(k as u8), false, open);
        let mut right = b.left - 14.0;
        let apart = self.settings.open_with.apart(k);
        if apart > 0 {
            let text = wide(&if apart == 1 { "1 type set separately".to_string() } else { format!("{apart} types set separately") });
            let w = g.measure(&text, &g.fonts.caption).ceil() + 1.0;
            // (Not at the cost of the kind's own name.)
            if right - w - 12.0 - name_x >= g.measure(&wide(k.label()), &g.fonts.body) {
                g.text(&text, &g.fonts.caption, rect(right - w, r.top, w, r.bottom - r.top), rgb(t.label), Align::Right);
                right -= w + 12.0;
            }
        }
        g.text(&wide(k.label()), &g.fonts.body, rect(name_x, r.top, (right - name_x).max(0.0), r.bottom - r.top), rgb(t.text), Align::Left);
    }

    /// A type's extension, Windows' name for it and its drop-down.
    fn type_row(&mut self, g: &Gfx, rows: &mut Rows, slot: Slot, view: D2D_RECT_F, open: bool) {
        let Some(ext) = self.slot_ext(slot) else { return };
        let r = rows.bare_row(g, &ext);
        if r.bottom < view.top || r.top > view.bottom {
            if open {
                self.hits.add(Hit::FileOpener(slot), right_part(r, PICK_W, PICK_H));
            }
            return;
        }
        let t = theme::raised();
        let (apart, extra) = match slot {
            Slot::Type(i) => (self.settings.open_with.is_apart(i), false),
            _ => (true, true),
        };
        let b = self.opener_box(g, r, slot, !apart, open);
        let mut right = b.left - 12.0;
        if apart {
            let back = rect(b.left - BACK_W - 6.0, b.top + 1.0, BACK_W, BACK_W);
            let id = if extra { Hit::FileTypeRemove(slot) } else { Hit::FileTypeBack(slot) };
            if open {
                self.hits.add(id, back);
            }
            let st = self.state(id, open);
            let fg = ui::button_frame(g, back, ui::Kind::Subtle, &st);
            g.text(&[if extra { 0xE74D } else { 0xE7A7 }], &g.fonts.body_icons, back, fg, Align::Center);
            right = back.left - 8.0;
        }
        let x = r.left + NAME_X;
        let dotted = wide(&format!(".{ext}"));
        // An extension wider than its column pushes the name along.
        let name_x = (x + TYPE_X).max(x + g.measure(&dotted, &g.fonts.body).ceil() + 14.0);
        g.text(&dotted, &g.fonts.body, rect(x, r.top, (right - x).max(0.0), r.bottom - r.top), rgb(t.text), Align::Left);
        g.text(&wide(&shellverbs::type_name(&ext)), &g.fonts.body, rect(name_x, r.top, (right - name_x).max(0.0), r.bottom - r.top), rgb(t.label), Align::Left);
    }

    /// The drop-down at the right of row `r`: the app's icon and name. `quiet`: a type that follows its kind, greyed
    /// until it's pointed at.
    fn opener_box(&mut self, g: &Gfx, r: D2D_RECT_F, slot: Slot, quiet: bool, open: bool) -> D2D_RECT_F {
        let mut tint = None;
        let now = self.settings.open_with.get(slot);
        let name = opener_name(now).to_string();
        let icon = match now {
            Opener::Looker | Opener::Archiver => {
                tint = Some(theme::t().text);
                looker_icon()
            }
            Opener::Windows => None,
            Opener::App(a) => a.icon.clone(),
        };
        // As wide as what it says, as Settings' other drop-downs.
        let w = (ui::dropdown_width(g, &name) + if icon.is_some() { 24.0 } else { 0.0 }).min(PICK_W);
        let b = right_part(r, w, PICK_H);
        let b = rect(g.snap(b.left), g.snap(b.top), w, PICK_H);
        let id = Hit::FileOpener(slot);
        if open {
            self.hits.add(id, b);
        }
        let st = self.state(id, open);
        let menu_open = matches!(&self.menu, Some((MenuKind::Opener(s) | MenuKind::AppPicker(s), _)) if *s == slot);
        let step = if st.pressed { 2.0 } else if menu_open { 1.0 } else { st.hover };
        let t = theme::t();
        if step > 0.0 {
            g.fill_round(b, ui::CONTROL_R, ui::ghost_fill(t, step));
        }
        let ink = if quiet { theme::mix(t.label, t.text, step.min(1.0)) } else { rgb(t.text) };
        let mut x = b.left + 10.0;
        if let Some(kind) = &icon {
            let ir = rect(x, b.top, 16.0, PICK_H);
            match crate::shell_icons::get(kind, (16.0 * g.dpi / 96.0).round() as u32) {
                crate::shell_icons::Lookup::Ready(i) => g.draw_icon(&i, ir, 16.0, if quiet { 0.55 + 0.45 * step.min(1.0) } else { 1.0 } * crate::shell_icons::fade(kind), tint),
                crate::shell_icons::Lookup::Pending => {}
                crate::shell_icons::Lookup::Missing => g.text(&[0xE737], &g.fonts.body_icons, ir, ink, Align::Center),
            }
            x += 24.0;
        }
        ui::label(g, &name, &g.fonts.body, rect(x, b.top, (b.right - 26.0 - x).max(0.0), PICK_H), ink, Align::Left);
        g.text(&[0xE70D], &g.fonts.caption_icons, rect(b.right - 24.0, b.top, 20.0, PICK_H), ink, Align::Center);
        b
    }

    /// The box a type Looker can't show is added in, its button, and why the last one typed was no good.
    fn add_row(&mut self, g: &Gfx, rows: &mut Rows, open: bool) {
        let t = theme::raised();
        let bw = 80.0;
        let y = g.snap(rows.y + if self.settings.open_with.extras.is_empty() { 2.0 } else { 8.0 });
        let bx = rect(rows.x, y, rows.w - bw - 8.0, 32.0);
        rows.y = bx.bottom;
        let focused = self.find_focused() && self.page.as_ref().is_some_and(|p| p.on_add);
        if open {
            self.hits.add(Hit::FileTypeBox, bx);
        }
        let hov = self.state(Hit::FileTypeBox, open).hover;
        if let Some(p) = &mut self.page {
            p.add_type.draw_box(g, bx, ui::CONTROL_R, t, focused, hov);
        }
        let tr = rect(bx.left + 4.0, bx.top + 2.0, bx.right - bx.left - 8.0, 28.0);
        let mut empty = true;
        if let Some(p) = &mut self.page {
            p.add_rect = tr;
            empty = p.add_type.edit.units().is_empty();
            let caret = p.add_type.draw_text(g, tr, t, focused, None);
            if focused {
                self.caret_rect = caret;
            }
        }
        if empty {
            let ph = rect(tr.left + ui::FIELD_PAD + 2.0, bx.top, tr.right - tr.left - ui::FIELD_PAD - 2.0, 32.0);
            ui::label(g, "Add a type, such as .prproj", &g.fonts.body, ph, theme::mix(t.placeholder, t.field, 0.35), Align::Left);
        }
        let b = rect(bx.right + 8.0, bx.top, bw, 32.0);
        let ready = open && !empty;
        if ready {
            self.hits.add(Hit::FileTypeAdd(false), b);
        }
        let mut st = self.state(Hit::FileTypeAdd(false), ready);
        st.enabled = !empty;
        let fg = ui::button_frame(g, b, ui::Kind::Standard, &st);
        g.text(&wide("Add"), &g.fonts.body, b, fg, Align::Center);
        if let Some(why) = self.page.as_ref().and_then(|p| p.add_note) {
            rows.note(g, why);
        }
    }

    // --- What its controls do ----------------------------------------------------------------------

    fn slot_ext(&self, slot: Slot) -> Option<String> {
        match slot {
            Slot::Kind(_) => None,
            Slot::Type(i) => EXTENSIONS.get(i as usize).map(|e| e.to_string()),
            Slot::Extra(i) => self.settings.open_with.extras.get(i as usize).map(|(e, _)| e.clone()),
        }
    }

    /// What a slot's called: "Audio", ".wav files".
    fn slot_name(&self, slot: Slot) -> String {
        match slot {
            Slot::Kind(k) => Kind::ALL.get(k as usize).map_or("", |k| k.label()).to_string(),
            _ => format!(".{} files", self.slot_ext(slot).unwrap_or_default()),
        }
    }

    pub(super) fn filetypes_click(&mut self, h: Hit) {
        match h {
            Hit::FileKind(k) => {
                if let Some(p) = &mut self.page {
                    let e = &mut p.kind_folds[k as usize];
                    e.set([1.0 - e.target()[0]], Instant::now());
                }
            }
            Hit::FileOpener(slot) => return self.opener_menu(slot),
            Hit::FileTypeBack(Slot::Type(i)) => {
                self.settings.open_with.follow(i);
                settings::save(&self.settings);
                self.hide_tooltip();
            }
            Hit::FileTypeRemove(Slot::Extra(i)) if (i as usize) < self.settings.open_with.extras.len() => {
                self.settings.open_with.extras.remove(i as usize);
                settings::save(&self.settings);
                self.hide_tooltip();
            }
            Hit::FileTypeAdd(found) => self.filetypes_add(found),
            _ => {}
        }
        self.invalidate();
    }

    /// Adds the type typed in the box, or (`found`) the one searched for that isn't in the list.
    pub(super) fn filetypes_add(&mut self, found: bool) {
        let Some(p) = &mut self.page else { return };
        let typed = if found { p.key_find.edit.text() } else { p.add_type.edit.text() };
        let Some(ext) = clean(&typed) else {
            p.add_note = Some("Type the letters after the dot, such as .prproj.");
            return self.invalidate();
        };
        p.add_note = None;
        p.add_type.edit.clear();
        // One Looker shows has a row already: it's searched for.
        if EXTENSIONS.contains(&ext.as_str()) {
            return self.filetypes_search(&ext);
        }
        if !self.settings.open_with.extras.iter().any(|(e, _)| *e == ext) {
            self.settings.open_with.extras.push((ext.clone(), Opener::Windows));
            settings::save(&self.settings);
            self.a11y_say(&format!(".{ext} added"));
            // The box moved down a row: the page follows it.
            if let Some(p) = self.page.as_mut().filter(|_| !found) {
                p.content_h += 60.0;
                p.target = p.content_h;
            }
        }
        self.restart_caret();
        self.invalidate();
    }

    fn filetypes_search(&mut self, ext: &str) {
        if let Some(p) = &mut self.page {
            p.key_find.edit = crate::textedit::TextEdit::new(&format!(".{ext}"));
        }
        self.set_key_find_focus();
        self.find_changed();
    }

    /// Open with's "Change what opens .wav files": the page, with that type searched for.
    pub(super) fn open_file_types(&mut self, path: &Path) {
        let Some(ext) = path.extension().map(|e| e.to_string_lossy().to_lowercase()) else { return };
        self.open_page_at(Section::FileTypes);
        self.show_section(Section::FileTypes);
        self.filetypes_search(&ext);
    }

    /// Open with's last row for a file with an extension.
    pub(super) fn file_types_item(path: &Path) -> Option<Entry<Action>> {
        let ext = clean(&path.extension()?.to_string_lossy())?;
        Some(super::menus::item(Action::FileTypes, 0xF80D, &format!("Change what opens .{ext} files"), None, true))
    }

    pub(super) fn confirm_types_reset(&mut self) {
        let body = "Office files, text and code go back to the Windows default, archives to Looker Archive Viewer, and everything else Looker can show opens in Looker. Types you've added are removed.";
        let buttons = vec![ui::DialogButton::serious("Reset", actions::Choice::Confirm), ui::DialogButton::new("Cancel", actions::Choice::Cancel)];
        self.open_dialog_ui(actions::DialogKind::TypesReset, ui::Dialog::new("Reset default apps?".into(), body.into(), buttons, 1, false));
    }

    pub(super) fn types_reset(&mut self) {
        self.settings.open_with = Choices::default();
        settings::save(&self.settings);
        self.invalidate();
    }

    pub(super) fn filetypes_tooltip(&self, h: Hit) -> Option<String> {
        match h {
            Hit::FileTypeBack(Slot::Type(i)) => Kind::of(EXTENSIONS.get(i as usize)?).map(|k| format!("Use the same as {}", k.label())),
            Hit::FileTypeRemove(_) => Some("Remove".into()),
            _ => None,
        }
    }

    /// Its words for a screen reader.
    pub(super) fn filetypes_a11y(&self, h: Hit) -> Option<(String, Option<String>)> {
        Some(match h {
            Hit::FileKind(k) => (format!("{}: show each type", Kind::ALL.get(k as usize)?.label()), None),
            Hit::FileOpener(s) => {
                let now = opener_name(self.settings.open_with.get(s));
                (format!("What opens {}", self.slot_name(s)), Some(now.to_string()))
            }
            Hit::FileTypeRemove(s) => (format!("Remove {}", self.slot_name(s)), None),
            Hit::FileTypeBack(s) => (format!("{}: {}", self.slot_name(s), self.filetypes_tooltip(h)?), None),
            _ => return None,
        })
    }

    // --- The menus ---------------------------------------------------------------------------------

    /// The apps a slot's menu lists: Windows' for its typical types, with the one it's set to if that isn't there.
    fn opener_apps(&self, slot: Slot) -> Vec<Program> {
        let exts: Vec<String> = match slot {
            Slot::Kind(k) => Kind::ALL.get(k as usize).map(|k| k.typical().iter().map(|e| e.to_string()).collect()).unwrap_or_default(),
            _ => self.slot_ext(slot).into_iter().collect(),
        };
        let mut out: Vec<Program> = Vec::new();
        for (i, e) in exts.iter().enumerate() {
            // Only the first is waited for: the others are there once they've been looked up.
            let apps = if i == 0 { Some(shellverbs::apps_for(Path::new(&format!("x.{e}")))) } else { shellverbs::apps_known(e) };
            for a in apps.iter().flat_map(|a| a.iter()) {
                if !out.iter().any(|o| same_app(o, a)) {
                    out.push(a.clone());
                }
            }
        }
        if let Opener::App(a) = self.settings.open_with.get(slot) {
            if !out.iter().any(|o| same_app(o, a)) {
                out.insert(0, a.clone());
            }
        }
        out
    }

    fn opener_menu(&mut self, slot: Slot) {
        let Some(r) = self.hits.rect_of(Hit::FileOpener(slot)) else { return };
        let apps = self.opener_apps(slot);
        let now = self.settings.open_with.get(slot).clone();
        let row = |i: usize, label: &str, icon: Option<crate::shell_icons::Kind>, glyph: Option<u16>, note: Option<&'static str>, on: bool| {
            Entry::Item(MenuItem { icon, tint: (i < 2).then(|| theme::raised().text), action: Action::Choose(i), glyph, label: label.into(), accel: note, check: on.then_some(true), enabled: true, current: false })
        };
        let mut e = Vec::new();
        let ext = match slot {
            Slot::Kind(k) => Kind::ALL.get(k as usize).map(|k| k.typical()[0].to_string()),
            _ => self.slot_ext(slot),
        }
        .unwrap_or_default();
        if Kind::of(&ext) == Some(Kind::Archives) {
            e.push(row(0, opener_name(&Opener::Archiver), looker_icon(), None, None, now == Opener::Archiver));
        }
        if Kind::of(&ext).is_some() {
            e.push(row(1, opener_name(&Opener::Looker), looker_icon(), None, None, now == Opener::Looker));
        }
        e.push(row(2, opener_name(&Opener::Windows), None, None, shellverbs::windows_app(&ext).as_deref().map(kept), now == Opener::Windows));
        if !apps.is_empty() {
            e.push(Entry::Separator);
        }
        for (i, a) in apps.iter().enumerate() {
            let on = matches!(&now, Opener::App(n) if same_app(n, a));
            e.push(row(i + 3, &a.name, a.icon.clone(), Some(0xE737), None, on));
        }
        e.push(Entry::Separator);
        e.push(super::menus::item(Action::ChooseApp, 0xE712, "Choose an app\u{2026}", None, true));
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::Opener(slot), ui::Menu::below(g, e, r, self.menu_bounds_at(r))));
        if let Some(p) = &mut self.page {
            p.apps = apps;
        }
        self.hide_tooltip();
        self.invalidate();
    }

    /// A pick in a drop-down's menu.
    pub(super) fn opener_action(&mut self, slot: Slot, action: Action) {
        match action {
            Action::Choose(0) => self.set_opener(slot, Opener::Archiver),
            Action::Choose(1) => self.set_opener(slot, Opener::Looker),
            Action::Choose(2) => self.set_opener(slot, Opener::Windows),
            Action::Choose(i) => {
                if let Some(a) = self.page.as_ref().and_then(|p| p.apps.get(i - 3).cloned()) {
                    self.set_opener(slot, Opener::App(a));
                }
            }
            Action::ChooseApp => self.app_picker(slot),
            _ => {}
        }
    }

    fn set_opener(&mut self, slot: Slot, mut to: Opener) {
        if let Opener::App(a) = &mut to {
            shellverbs::lasting_icon(a);
        }
        self.settings.open_with.set(slot, to);
        settings::save(&self.settings);
        self.invalidate();
    }

    /// "Choose an app…": the installed apps in a menu with a search box, and a way to find a program on disk.
    fn app_picker(&mut self, slot: Slot) {
        let Some(r) = self.hits.rect_of(Hit::FileOpener(slot)) else { return };
        let apps = shellverbs::installed_apps();
        if let Some(p) = &mut self.page {
            p.apps = apps.to_vec();
        }
        self.filter_field = Some(Box::new(crate::ui::TextField::new(crate::textedit::TextEdit::new(""))));
        let e = self.app_picker_entries();
        let Some(g) = &self.gfx else { return };
        self.menu = Some((MenuKind::AppPicker(slot), ui::Menu::below(g, e, r, self.menu_bounds_at(r))));
        self.restart_caret();
        self.hide_tooltip();
        self.invalidate();
    }

    pub(super) fn app_picker_entries(&self) -> Vec<Entry<Action>> {
        let typed = self.filter_menu_text();
        let q = typed.trim().to_lowercase();
        let browse = super::menus::item(Action::BrowseApp, 0xE8B7, "Browse for a program\u{2026}", None, true);
        let mut e = vec![Entry::Field(typed, "Search your apps".into())];
        if q.is_empty() {
            e.extend([browse.clone(), Entry::Separator]);
        }
        let apps = self.page.as_ref().map(|p| p.apps.as_slice()).unwrap_or_default();
        let found = apps.iter().enumerate().filter(|(_, a)| a.name.to_lowercase().contains(&q));
        e.extend(found.map(|(i, a)| Entry::Item(MenuItem { icon: a.icon.clone(), tint: None, action: Action::Choose(i), glyph: Some(0xE737), label: a.name.clone(), accel: None, check: None, enabled: true, current: false })));
        if !q.is_empty() {
            if e.len() > 1 {
                e.push(Entry::Separator);
            }
            e.push(browse);
        }
        e
    }

    pub(super) fn app_picker_action(&mut self, slot: Slot, action: Action) {
        let app = match action {
            Action::Choose(i) => self.page.as_ref().and_then(|p| p.apps.get(i).cloned()),
            Action::BrowseApp => self.choose_program().map(|p| shellverbs::app_of_exe(&p)),
            _ => None,
        };
        if let Some(a) = app {
            self.set_opener(slot, Opener::App(a));
        }
    }

    /// Windows' file picker, for a program.
    fn choose_program(&self) -> Option<PathBuf> {
        use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
        unsafe {
            let dlg = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let kinds = [COMDLG_FILTERSPEC { pszName: windows::core::w!("Programs"), pszSpec: windows::core::w!("*.exe") }];
            let _ = dlg.SetFileTypes(&kinds);
            dlg.Show(Some(self.hwnd)).ok()?;
            let name = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            Some(path).filter(|p| !p.as_os_str().is_empty())
        }
    }
}
