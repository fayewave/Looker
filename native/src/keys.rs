//! Keybinds (Settings' section of that name): every command a key runs, its default key, and the
//! changes made in Settings. The key handlers ask `Chord::is(Cmd)`, menus and tooltips `accel(Cmd)`, so a new shortcut
//! is a line in `commands!` and nothing with a key says it itself.
//!
//! Not here, and not changeable: the keys that move through lists, pages and text (arrows, Page Up and Down, Enter,
//! Escape, Tab in a form), and text boxes' own editing keys (Ctrl+C, V, X, A, Z, Y while typing).

use std::collections::HashSet;
use std::sync::RwLock;

use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// A key with the modifiers held.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Chord {
    pub vk: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

const fn chord(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Chord {
    Chord { vk, ctrl, shift, alt }
}
const fn k(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, false, false, false)
}
const fn s(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, false, true, false)
}
const fn c(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, true, false, false)
}
const fn cs(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, true, true, false)
}
const fn a(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, false, false, true)
}
const fn ca(v: VIRTUAL_KEY) -> Chord {
    chord(v.0, true, false, true)
}

/// Settings' groups, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    General,
    Panels,
    Files,
    Tabs,
    Labels,
    Viewer,
    Video,
    Editing,
    Text,
}

impl Group {
    pub const ALL: [Group; 9] = [Group::General, Group::Panels, Group::Files, Group::Tabs, Group::Labels, Group::Viewer, Group::Video, Group::Editing, Group::Text];

    pub fn label(self) -> &'static str {
        match self {
            Group::General => "General",
            Group::Panels => "Panels",
            Group::Files => "Files and folders",
            Group::Tabs => "Tabs and panes",
            Group::Labels => "Colour labels",
            Group::Viewer => "Photos and files",
            Group::Video => "Video and audio",
            Group::Editing => "Editing a photo",
            Group::Text => "Text files",
        }
    }
}

// Where a command listens. Two that share a place can't have the same key; two that don't can (F5 refreshes the file
// list, and starts a slideshow while a photo has the keys).
const LIST: u8 = 1;
const VIEW: u8 = 2;
const VIDEO: u8 = 4;
const EDIT: u8 = 8;
const TEXT: u8 = 16;
/// Reached only once the file list has let the key go, so a letter on its own is fine (E edits a photo).
const LETTERS: u8 = 32;
/// The explorer's.
const PLACES: u8 = LIST | VIEW | VIDEO | EDIT | TEXT;
const MAIN: u8 = LIST | VIEW | VIDEO | LETTERS;

pub struct Def {
    pub cmd: Cmd,
    /// Its name in the settings file.
    id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// The keys it comes with: most have only the first.
    default: Keys,
    flags: u8,
    /// More words a search in Settings finds it by.
    words: &'static str,
}

/// A command's two keys as Settings lists them; `None` is an empty box.
pub type Keys = [Option<Chord>; 2];

const fn second_key(k: &[Chord]) -> Option<Chord> {
    if k.is_empty() { None } else { Some(k[0]) }
}

macro_rules! commands {
    ($($group:ident { $($cmd:ident $id:literal $label:literal $key:expr, [$($second:expr)?], $flags:expr, $words:literal;)* })*) => {
        /// A command with a key.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        #[repr(u8)]
        pub enum Cmd { $($($cmd,)*)* }

        /// Every command, in Settings' order (`Cmd as usize` is its place).
        pub static ALL: &[Def] = &[$($(Def { cmd: Cmd::$cmd, id: $id, label: $label, group: Group::$group, default: [Some($key), second_key(&[$($second)?])], flags: $flags, words: $words },)*)*];
    };
}

commands! {
    General {
        Palette "palette" "Command palette" a(VK_SPACE), [cs(VK_P)], PLACES, "commands launcher";
        Settings "settings" "Settings" c(VK_OEM_COMMA), [], MAIN, "preferences options";
        NewWindow "new_window" "New window" c(VK_N), [], LIST | VIEW | VIDEO, "";
        OpenFile "open_file" "Open a file" c(VK_O), [], MAIN | TEXT, "";
        OpenFolder "open_folder" "Open a folder" cs(VK_O), [], MAIN, "";
        Fullscreen "fullscreen" "Full screen" k(VK_F11), [], MAIN | EDIT, "fullscreen";
        Find "find" "Find" c(VK_F), [], LIST | VIEW | VIDEO | TEXT, "search filter";
        FindNext "find_next" "Next match" k(VK_F3), [], VIEW | TEXT, "find search";
        FindPrev "find_previous" "Previous match" s(VK_F3), [], VIEW | TEXT, "find search";
        Undo "undo" "Undo" c(VK_Z), [], LIST | VIEW | VIDEO | EDIT, "";
        Redo "redo" "Redo" c(VK_Y), [cs(VK_Z)], LIST | VIEW | VIDEO | EDIT, "";
        Save "save" "Save" c(VK_S), [], MAIN | EDIT | TEXT, "rotation details edits";
        Print "print" "Print" c(VK_P), [], MAIN | TEXT, "";
    }
    Panels {
        Explorer "file_explorer" "Show or hide the file explorer" c(VK_E), [], MAIN, "panel sidebar";
        Preview "preview" "Show or hide the Inspector" a(VK_P), [], LIST | VIEW | VIDEO, "preview pane";
        Info "info" "Show or hide the info panel" c(VK_I), [], MAIN, "details exif";
        Strip "thumbnails" "Show or hide the thumbnail strip" cs(VK_T), [], VIEW | VIDEO | LETTERS, "filmstrip";
    }
    Files {
        Back "back" "Back" a(VK_LEFT), [], LIST, "history";
        Forward "forward" "Forward" a(VK_RIGHT), [], LIST, "history";
        Up "up" "Up a folder" k(VK_BACK), [a(VK_UP)], LIST, "parent";
        GoTo "go_to" "Go to a folder" c(VK_L), [], LIST, "address path";
        Refresh "refresh" "Refresh" k(VK_F5), [], LIST, "reload";
        QuickPreview "quick_preview" "Show the hovered file in the Inspector" k(VK_SPACE), [], LIST, "quick look preview";
        SelectAll "select_all" "Select all" c(VK_A), [], LIST | VIEW, "";
        Cut "cut" "Cut" c(VK_X), [], LIST, "clipboard move";
        Copy "copy" "Copy" c(VK_C), [], LIST | VIEW | VIDEO, "clipboard files picture text";
        Paste "paste" "Paste" c(VK_V), [], LIST, "clipboard";
        CopyPath "copy_path" "Copy the path" cs(VK_C), [], MAIN, "clipboard address";
        Rename "rename" "Rename" k(VK_F2), [], LIST | VIEW | VIDEO, "";
        Delete "delete" "Delete" k(VK_DELETE), [], LIST | VIEW | VIDEO, "recycle bin remove";
        NewFolder "new_folder" "New folder" cs(VK_N), [], LIST, "create";
        Favourite "favourite" "Add to or remove from favourites" c(VK_D), [], LIST, "favorite bookmark star";
        Reveal "reveal" "Reveal in File Explorer" cs(VK_E), [], MAIN, "show windows";
    }
    Tabs {
        NewTab "new_tab" "New tab" c(VK_T), [], LIST | VIEW | VIDEO | TEXT, "";
        CloseTab "close_tab" "Close tab" c(VK_W), [], LIST | VIEW | VIDEO | TEXT, "";
        ReopenTab "reopen_tab" "Reopen a closed tab" cs(VK_T), [], LIST, "restore";
        NextTab "next_tab" "Next tab" c(VK_TAB), [], LIST | VIEW | VIDEO | TEXT, "switch";
        PrevTab "previous_tab" "Previous tab" cs(VK_TAB), [], LIST | VIEW | VIDEO | TEXT, "switch";
        NextPane "next_pane" "Next pane" k(VK_TAB), [], LIST, "switch split";
        SplitLeft "split_left" "Split left" ca(VK_LEFT), [], LIST | VIEW | VIDEO, "pane";
        SplitRight "split_right" "Split right" ca(VK_RIGHT), [], LIST | VIEW | VIDEO, "pane";
        SplitUp "split_up" "Split up" ca(VK_UP), [], LIST | VIEW | VIDEO, "pane";
        SplitDown "split_down" "Split down" ca(VK_DOWN), [], LIST | VIEW | VIDEO, "pane";
    }
    Labels {
        Label1 "label_red" "Red label" a(VK_1), [], LIST, "colour color tag";
        Label2 "label_orange" "Orange label" a(VK_2), [], LIST, "colour color tag";
        Label3 "label_yellow" "Yellow label" a(VK_3), [], LIST, "colour color tag";
        Label4 "label_green" "Green label" a(VK_4), [], LIST, "colour color tag";
        Label5 "label_blue" "Blue label" a(VK_5), [], LIST, "colour color tag";
        Label6 "label_purple" "Purple label" a(VK_6), [], LIST, "colour color tag";
        Label7 "label_grey" "Grey label" a(VK_7), [], LIST, "colour color tag gray";
        Label0 "label_none" "Remove the label" a(VK_0), [], LIST, "colour color tag clear";
    }
    Viewer {
        PrevFile "previous_file" "Previous file" k(VK_LEFT), [], VIEW | VIDEO | LETTERS, "photo";
        NextFile "next_file" "Next file" k(VK_RIGHT), [], VIEW | VIDEO | LETTERS, "photo";
        FirstFile "first_file" "First file" k(VK_HOME), [], VIEW | VIDEO | LETTERS, "photo";
        LastFile "last_file" "Last file" k(VK_END), [], VIEW | VIDEO | LETTERS, "photo";
        ZoomIn "zoom_in" "Zoom in" c(VK_OEM_PLUS), [cs(VK_OEM_PLUS)], MAIN | TEXT, "bigger";
        ZoomOut "zoom_out" "Zoom out" c(VK_OEM_MINUS), [], MAIN | TEXT, "smaller";
        Fit "fit" "Fit to window" c(VK_0), [], MAIN | TEXT, "zoom reset";
        ActualSize "actual_size" "Actual size" c(VK_1), [], MAIN, "zoom 100%";
        RotateRight "rotate_right" "Rotate right" c(VK_R), [], MAIN, "turn";
        RotateLeft "rotate_left" "Rotate left" cs(VK_R), [], MAIN, "turn";
        Edit "edit" "Edit a photo" k(VK_E), [], VIEW | LETTERS, "crop straighten light colour";
        Slideshow "slideshow" "Start or stop a slideshow" k(VK_F5), [], VIEW | VIDEO | LETTERS, "";
    }
    Video {
        PlayPause "play_pause" "Play or pause" k(VK_SPACE), [], VIEW | VIDEO | LETTERS, "slideshow animation";
        Pause "pause" "Pause, back to normal speed" k(VK_K), [], VIDEO | LETTERS, "stop";
        Faster "play_faster" "Play forwards, or faster" k(VK_L), [], VIDEO | LETTERS, "speed";
        Reverse "play_backwards" "Play backwards, or slower" k(VK_J), [], VIDEO | LETTERS, "speed reverse";
        JumpBack "jump_back" "Jump back" s(VK_LEFT), [], VIDEO | LETTERS, "seek rewind";
        JumpForward "jump_forward" "Jump forwards" s(VK_RIGHT), [], VIDEO | LETTERS, "seek";
        PrevFrame "previous_frame" "Previous frame" k(VK_OEM_COMMA), [], VIDEO | LETTERS, "step";
        NextFrame "next_frame" "Next frame" k(VK_OEM_PERIOD), [], VIDEO | LETTERS, "step";
        PrevChapter "previous_chapter" "Previous chapter" s(VK_P), [], VIDEO | LETTERS, "";
        NextChapter "next_chapter" "Next chapter" s(VK_N), [], VIDEO | LETTERS, "";
        VolumeUp "volume_up" "Volume up" k(VK_UP), [], VIDEO | LETTERS, "louder sound";
        VolumeDown "volume_down" "Volume down" k(VK_DOWN), [], VIDEO | LETTERS, "quieter sound";
        Mute "mute" "Mute" k(VK_M), [], VIDEO | LETTERS, "sound";
        NextSubtitles "next_subtitles" "Next subtitle track" k(VK_V), [], VIDEO | LETTERS, "captions";
        SubEarlier "subtitles_earlier" "Show subtitles earlier" k(VK_G), [], VIDEO | LETTERS, "captions delay";
        SubLater "subtitles_later" "Show subtitles later" k(VK_H), [], VIDEO | LETTERS, "captions delay";
    }
    Editing {
        EditBefore "edit_before" "See the photo before (hold)" k(VK_OEM_5), [], EDIT | LETTERS, "original compare";
        EditCopy "edit_copy" "Copy edits" cs(VK_C), [], EDIT | LETTERS, "light colour";
        EditPaste "edit_paste" "Paste edits" cs(VK_V), [], EDIT | LETTERS, "light colour";
    }
    Text {
        TextNew "text_new" "New document" c(VK_N), [], TEXT, "file";
        SaveAs "text_save_as" "Save as" cs(VK_S), [], TEXT, "";
        SaveAll "text_save_all" "Save all" ca(VK_S), [], TEXT, "";
        Replace "text_replace" "Find and replace" c(VK_H), [], TEXT, "";
        GoToLine "text_go_to_line" "Go to line" c(VK_G), [], TEXT, "";
        TimeDate "text_time_date" "Insert the time and date" k(VK_F5), [], TEXT, "";
    }
}

/// The changes in use, by `Cmd as usize`; `None` keeps the default. Every window's.
static CHANGED: RwLock<Vec<Option<Keys>>> = RwLock::new(Vec::new());

/// Puts the settings' changes in use (when they're read and each time they're saved).
pub fn set(changes: &[(Cmd, Keys)]) {
    let mut v = vec![None; ALL.len()];
    for &(cmd, keys) in changes {
        v[cmd as usize] = Some(keys);
    }
    if let Ok(mut now) = CHANGED.write() {
        *now = v;
    }
}

fn change(cmd: Cmd) -> Option<Keys> {
    CHANGED.read().ok().and_then(|v| v.get(cmd as usize).copied().flatten())
}

impl Cmd {
    pub fn def(self) -> &'static Def {
        &ALL[self as usize]
    }

    pub fn label(self) -> &'static str {
        self.def().label
    }

    pub fn from_index(i: u8) -> Option<Cmd> {
        ALL.get(i as usize).map(|d| d.cmd)
    }

    /// Its keys now.
    pub fn keys(self) -> Keys {
        change(self).unwrap_or(self.def().default)
    }

    /// The key menus show: the first it has.
    fn key(self) -> Option<Chord> {
        let k = self.keys();
        k[0].or(k[1])
    }

    pub fn default_keys(self) -> Keys {
        self.def().default
    }

    pub fn is_changed(self) -> bool {
        change(self).is_some()
    }

    fn shares(self, other: Cmd) -> bool {
        self.def().flags & other.def().flags & PLACES != 0
    }
}

impl Chord {
    /// The key just pressed with the modifiers held now. The number pad's keys count as the main ones.
    pub fn now(vk: VIRTUAL_KEY) -> Chord {
        let held = |v: VIRTUAL_KEY| unsafe { GetKeyState(v.0 as i32) } < 0;
        let mods = !ALTGR.get();
        Chord { vk: main_key(vk.0), ctrl: mods && held(VK_CONTROL), shift: held(VK_SHIFT), alt: mods && held(VK_MENU) }
    }

    /// Whether this runs `cmd`: one of its keys, or its first with Ctrl or Shift held as well while that's the default
    /// (F11, Delete), unless another command was given that key or had it taken away.
    pub fn is(self, cmd: Cmd) -> bool {
        let (keys, first) = (cmd.keys(), cmd.default_keys()[0]);
        if keys.contains(&Some(self)) {
            return true;
        }
        let loose = first == Some(Chord { ctrl: false, shift: false, ..self }) && !self.alt && !types(self.vk) && self.vk != VK_TAB.0;
        loose && keys[0] == first && !ALL.iter().any(|o| o.cmd != cmd && cmd.shares(o.cmd) && change(o.cmd).is_some_and(|b| b.contains(&Some(self)) || o.default.contains(&Some(self))))
    }

    /// Some command has it.
    pub fn used(self) -> bool {
        ALL.iter().any(|d| self.is(d.cmd))
    }

    /// It types a character (no Ctrl or Alt held).
    pub fn types(self) -> bool {
        !self.ctrl && !self.alt && types(self.vk)
    }

    /// As menus write it: "Ctrl+Shift+T".
    pub fn text(self) -> String {
        self.join(&key_name(self.vk))
    }

    fn join(self, key: &str) -> String {
        format!("{}{}{}{key}", if self.ctrl { "Ctrl+" } else { "" }, if self.alt { "Alt+" } else { "" }, if self.shift { "Shift+" } else { "" })
    }

    /// As the settings file has it: the key by name, or its code.
    pub fn save(self) -> String {
        let key = NAMES.iter().find(|n| n.0.0 == self.vk).map(|n| n.1.to_string()).unwrap_or_else(|| match self.vk {
            v if (0x30..=0x39).contains(&v) || (0x41..=0x5A).contains(&v) => (v as u8 as char).to_string(),
            v if (VK_F1.0..=VK_F24.0).contains(&v) => format!("F{}", v - VK_F1.0 + 1),
            v => format!("#{v:02X}"),
        });
        self.join(&key)
    }

    pub fn parse(text: &str) -> Option<Chord> {
        let mut out = chord(0, false, false, false);
        let mut parts = text.split('+').map(str::trim).peekable();
        while let Some(p) = parts.next() {
            if parts.peek().is_some() {
                match p {
                    "Ctrl" => out.ctrl = true,
                    "Shift" => out.shift = true,
                    "Alt" => out.alt = true,
                    _ => return None,
                }
                continue;
            }
            out.vk = if let Some(n) = NAMES.iter().find(|n| n.1 == p) {
                n.0.0
            } else if let Some(hex) = p.strip_prefix('#') {
                u16::from_str_radix(hex, 16).ok().filter(|v| (1..0xFF).contains(v))?
            } else if let Some(n) = p.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
                (1..=24).contains(&n).then(|| VK_F1.0 + n - 1)?
            } else {
                match p.as_bytes() {
                    [b] if b.is_ascii_uppercase() || b.is_ascii_digit() => *b as u16,
                    _ => return None,
                }
            };
        }
        (out.vk != 0).then_some(out)
    }
}

/// A number pad key as the main keyboard's.
fn main_key(vk: u16) -> u16 {
    match VIRTUAL_KEY(vk) {
        VK_ADD => VK_OEM_PLUS.0,
        VK_SUBTRACT => VK_OEM_MINUS.0,
        VK_DECIMAL => VK_OEM_PERIOD.0,
        v if (VK_NUMPAD0.0..=VK_NUMPAD9.0).contains(&v.0) => v.0 - VK_NUMPAD0.0 + VK_0.0,
        v => v.0,
    }
}

/// A key that types a character (letters, digits, punctuation, Space).
fn types(vk: u16) -> bool {
    vk == VK_SPACE.0 || (0x30..=0x5A).contains(&vk) || (0x60..=0x6F).contains(&vk) || (0xBA..=0xE2).contains(&vk)
}

/// Keys with a name of their own: in the settings file, and as shown.
const NAMES: [(VIRTUAL_KEY, &str, &str); 20] = [
    (VK_LEFT, "Left", "\u{2190}"),
    (VK_RIGHT, "Right", "\u{2192}"),
    (VK_UP, "Up", "\u{2191}"),
    (VK_DOWN, "Down", "\u{2193}"),
    (VK_HOME, "Home", "Home"),
    (VK_END, "End", "End"),
    (VK_PRIOR, "PageUp", "Page Up"),
    (VK_NEXT, "PageDown", "Page Down"),
    (VK_INSERT, "Insert", "Insert"),
    (VK_DELETE, "Delete", "Del"),
    (VK_BACK, "Backspace", "Backspace"),
    (VK_SPACE, "Space", "Space"),
    (VK_TAB, "Tab", "Tab"),
    (VK_RETURN, "Enter", "Enter"),
    (VK_OEM_PLUS, "Plus", "+"),
    (VK_OEM_MINUS, "Minus", "-"),
    (VK_OEM_COMMA, "Comma", ","),
    (VK_OEM_PERIOD, "Period", "."),
    (VK_PAUSE, "Pause", "Pause"),
    (VK_MULTIPLY, "Multiply", "Num *"),
];

fn key_name(vk: u16) -> String {
    if let Some(n) = NAMES.iter().find(|n| n.0.0 == vk) {
        return n.2.into();
    }
    if (VK_F1.0..=VK_F24.0).contains(&vk) {
        return format!("F{}", vk - VK_F1.0 + 1);
    }
    // What the key types on this keyboard (the top bit marks an accent waiting for its letter).
    let typed = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) } & 0x7FFF_FFFF;
    if let Some(c) = char::from_u32(typed).filter(|c| !c.is_control() && !c.is_whitespace()) {
        return c.to_uppercase().collect();
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
    let mut name = [0u16; 32];
    let n = unsafe { GetKeyNameTextW((scan << 16) as i32, &mut name) };
    if n > 0 { String::from_utf16_lossy(&name[..n as usize]) } else { format!("Key {vk}") }
}

/// `s` kept for good, each text once (menu items hold a `&'static str`; there are only so many keys).
fn keep(s: String) -> &'static str {
    static KEPT: RwLock<Option<HashSet<&'static str>>> = RwLock::new(None);
    if let Some(k) = KEPT.read().ok().and_then(|k| k.as_ref().and_then(|k| k.get(s.as_str()).copied())) {
        return k;
    }
    let made: &'static str = Box::leak(s.into_boxed_str());
    if let Ok(mut k) = KEPT.write() {
        k.get_or_insert_default().insert(made);
    }
    made
}

/// `cmd`'s key as a menu shows it; none while it's off.
pub fn accel(cmd: Cmd) -> Option<&'static str> {
    cmd.key().map(|c| keep(c.text()))
}

/// A tooltip with `cmd`'s key after it: "Rotate right (Ctrl+R)".
pub fn tip(text: &str, cmd: Cmd) -> String {
    match cmd.key() {
        Some(c) => format!("{text} ({})", c.text()),
        None => text.to_string(),
    }
}

/// Keys as a sentence has them: "Alt+Space and Ctrl+Shift+P".
pub fn list(keys: impl IntoIterator<Item = Chord>) -> String {
    keys.into_iter().map(Chord::text).collect::<Vec<_>>().join(" and ")
}

/// What a search in Settings finds `cmd` by, besides its name: its keys as written, and what people might call it.
pub fn search_words(cmd: Cmd) -> &'static str {
    let keys: Vec<String> = cmd.keys().into_iter().flatten().map(Chord::text).collect();
    let keys = if keys.is_empty() { "off disabled".into() } else { keys.join(" ") };
    keep(format!("{keys} {} keybind keyboard shortcut hotkey", cmd.def().words))
}

/// Why `cmd` can't have this key, if it can't.
pub fn refuse(cmd: Cmd, key: Chord) -> Option<String> {
    let flags = cmd.def().flags;
    let vk = VIRTUAL_KEY(key.vk);
    if cmd.default_keys().contains(&Some(key)) {
        return None;
    }
    if (key.alt && matches!(vk, VK_F4 | VK_TAB | VK_ESCAPE)) || (key.ctrl && vk == VK_ESCAPE) || (key.ctrl && key.alt && vk == VK_DELETE) {
        return Some(format!("Windows uses {} itself. Try another key.", key.text()));
    }
    if flags & TEXT != 0 && key.ctrl && !key.alt {
        let does = match vk {
            VK_A => Some("selects all the text"),
            VK_C | VK_INSERT => Some("copies text"),
            VK_X => Some("cuts text"),
            VK_V => Some("pastes text"),
            VK_Z => Some(if key.shift { "redoes a change" } else { "undoes a change" }),
            VK_Y => Some("redoes a change"),
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END => Some("moves through the text"),
            VK_BACK | VK_DELETE => Some("deletes a word"),
            _ => None,
        };
        if let Some(does) = does {
            return Some(format!("{} {does} in text files. Try another key.", key.text()));
        }
    }
    if key.ctrl || key.alt {
        return None;
    }
    if matches!(vk, VK_RETURN | VK_TAB | VK_ESCAPE | VK_PRIOR | VK_NEXT | VK_APPS) {
        return Some(format!("{} already works everywhere in Looker. Try it with Ctrl or Alt.", key.text()));
    }
    if flags & LETTERS == 0 {
        if types(key.vk) {
            let what = if flags & LIST != 0 { "filters the file list" } else { "types it into the text" };
            return Some(format!("Pressing {} {what}. Try it with Ctrl or Alt.", key.text()));
        }
        if matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_BACK | VK_DELETE | VK_INSERT) && flags & TEXT != 0 || matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END) {
            return Some(format!("{} moves through files and text. Try it with Ctrl or Alt.", key.text()));
        }
    }
    None
}

/// The commands that would lose a key if `cmd` had `keys`. (One it has already was settled before.)
pub fn clashes(cmd: Cmd, keys: Keys) -> Vec<Cmd> {
    let had = cmd.keys();
    let wanted = |k: &Chord| keys.contains(&Some(*k)) && !had.contains(&Some(*k));
    ALL.iter().map(|d| d.cmd).filter(|&o| o != cmd && cmd.shares(o) && o.keys().iter().flatten().any(wanted)).collect()
}

/// `changes` with `cmd` on `keys`, which the commands in `lose` no longer have. A command back on its defaults isn't a
/// change.
pub fn changed(changes: &[(Cmd, Keys)], cmd: Cmd, keys: Keys, lose: &[Cmd]) -> Vec<(Cmd, Keys)> {
    let mut out: Vec<(Cmd, Keys)> = changes.iter().copied().filter(|(c, _)| *c != cmd && !lose.contains(c)).collect();
    let now = |c: Cmd| changes.iter().find(|o| o.0 == c).map_or(c.default_keys(), |o| o.1);
    out.extend(lose.iter().map(|&c| (c, now(c).map(|k| k.filter(|_| !keys.contains(&k))))));
    out.push((cmd, keys));
    out.retain(|(c, k)| *k != c.default_keys());
    out.sort_by_key(|(c, _)| *c as u8);
    out
}

/// A settings line (`key.rotate_left=Ctrl+Shift+R, off`), its name without `key.`. With one key (3.1.282) the second is
/// the default's.
pub fn parse_line(id: &str, value: &str) -> Option<(Cmd, Keys)> {
    let d = ALL.iter().find(|d| d.id == id)?;
    let mut keys = d.default;
    for (slot, v) in keys.iter_mut().zip(value.split(',').map(str::trim)) {
        *slot = if v == "off" { None } else { Some(Chord::parse(v)?) };
    }
    (keys != d.default).then_some((d.cmd, keys))
}

pub fn line(cmd: Cmd, keys: Keys) -> String {
    let [a, b] = keys.map(|k| k.map_or("off".into(), Chord::save));
    format!("key.{}={a}, {b}\n", cmd.def().id)
}

thread_local! {
    /// The key just pressed was used up, so the character it types goes nowhere.
    static EAT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The key just pressed types a character with AltGr held.
    static ALTGR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the key just pressed types a character with AltGr, which Windows reports as Ctrl+Alt. Then it's that
/// character and no command's key: ś is AltGr+S on a Polish keyboard, and was Save all (found 2026-12-30).
pub fn set_altgr(on: bool) {
    ALTGR.set(on);
}

/// A key of an Alt code (Alt+0233 is é), which Windows turns into its character when Alt goes up: a number pad digit, or
/// with Num Lock off (`typing` in a box) the key that shares it. `extended`: the separate arrows and Home to Delete.
pub fn alt_code(key: Chord, vk: VIRTUAL_KEY, extended: bool, typing: bool) -> bool {
    let digit = (VK_NUMPAD0.0..=VK_NUMPAD9.0).contains(&vk.0);
    let shared = matches!(vk, VK_INSERT | VK_END | VK_DOWN | VK_NEXT | VK_LEFT | VK_CLEAR | VK_RIGHT | VK_HOME | VK_UP | VK_PRIOR);
    key.alt && !key.ctrl && !key.shift && (digit || shared && !extended && typing)
}

/// The next character message (this key's) is or isn't to be dropped.
pub fn eat_char(on: bool) {
    EAT.set(on);
}

/// Whether this character message is to be dropped.
pub fn ate_char() -> bool {
    EAT.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that change the keys in use take turns.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with(changes: &[(Cmd, Keys)], f: impl FnOnce()) {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        set(changes);
        f();
        set(&[]);
    }

    const OFF: Keys = [None, None];

    fn one(k: Chord) -> Keys {
        [Some(k), None]
    }

    #[test]
    fn table_is_sound() {
        let ids: HashSet<_> = ALL.iter().map(|d| d.id).collect();
        assert_eq!(ids.len(), ALL.len());
        for (i, d) in ALL.iter().enumerate() {
            assert_eq!(d.cmd as usize, i);
            assert!(d.flags & PLACES != 0, "{} listens nowhere", d.id);
            for o in &ALL[i + 1..] {
                assert!(!(d.cmd.shares(o.cmd) && d.default.iter().flatten().any(|k| o.default.contains(&Some(*k)))), "{} and {} have the same key in the same place", d.id, o.id);
            }
        }
        for g in Group::ALL {
            assert!(ALL.iter().any(|d| d.group == g));
        }
    }

    #[test]
    fn keys_go_through_the_settings_file() {
        for d in ALL {
            for key in d.default.iter().flatten() {
                assert_eq!(Chord::parse(&key.save()), Some(*key), "{}", key.save());
            }
        }
        let odd = chord(0xDE, true, true, true);
        assert_eq!(odd.save(), "Ctrl+Alt+Shift+#DE");
        assert_eq!(Chord::parse("Ctrl+Alt+Shift+#DE"), Some(odd));
        for bad in ["", "Ctrl", "Ctrl+", "Meta+K", "F25", "F0", "#", "#00", "k", "Ctrl+KK"] {
            assert_eq!(Chord::parse(bad), None, "{bad}");
        }
        for (cmd, keys) in [(Cmd::Info, OFF), (Cmd::Info, [None, Some(c(VK_OEM_COMMA))]), (Cmd::Palette, one(a(VK_SPACE))), (Cmd::Info, [Some(c(VK_I)), Some(k(VK_F7))])] {
            let l = line(cmd, keys);
            let (id, v) = l.trim().strip_prefix("key.").unwrap().split_once('=').unwrap();
            assert_eq!(parse_line(id, v), Some((cmd, keys)), "{l}");
        }
        assert_eq!(parse_line("info", "F7"), Some((Cmd::Info, one(k(VK_F7)))));
        assert_eq!(parse_line("info", "Ctrl+I, off"), None); // its defaults: no change
        assert_eq!(parse_line("nothing", "Ctrl+I"), None);
    }

    #[test]
    fn a_changed_command_leaves_its_key() {
        with(&[(Cmd::Info, one(k(VK_F7))), (Cmd::Fullscreen, OFF)], || {
            assert!(k(VK_F7).is(Cmd::Info) && !c(VK_I).is(Cmd::Info));
            assert!(!k(VK_F11).is(Cmd::Fullscreen) && !s(VK_F11).is(Cmd::Fullscreen) && !k(VK_F11).used());
            assert_eq!((accel(Cmd::Info), accel(Cmd::Fullscreen)), (Some("F7"), None));
            assert_eq!((tip("Info panel", Cmd::Info), tip("Fullscreen", Cmd::Fullscreen)), ("Info panel (F7)".into(), "Fullscreen".into()));
        });
    }

    #[test]
    fn two_keys_for_a_command() {
        with(&[(Cmd::Fullscreen, [Some(k(VK_F11)), Some(k(VK_F9))]), (Cmd::Info, [None, Some(k(VK_F7))]), (Cmd::Redo, one(c(VK_Y)))], || {
            // Both run it, and the first still does with Shift held.
            assert!(k(VK_F11).is(Cmd::Fullscreen) && k(VK_F9).is(Cmd::Fullscreen) && s(VK_F11).is(Cmd::Fullscreen) && !s(VK_F9).is(Cmd::Fullscreen));
            // A menu shows the first it has.
            assert_eq!((accel(Cmd::Fullscreen), accel(Cmd::Info)), (Some("F11"), Some("F7")));
            assert!(c(VK_Y).is(Cmd::Redo) && !cs(VK_Z).is(Cmd::Redo));
        });
    }

    #[test]
    fn default_keys_work_with_shift_as_they_did() {
        with(&[], || {
            assert!(s(VK_DELETE).is(Cmd::Delete) && s(VK_F11).is(Cmd::Fullscreen) && cs(VK_OEM_PLUS).is(Cmd::ZoomIn) && a(VK_UP).is(Cmd::Up));
            assert!(!s(VK_E).is(Cmd::Edit) && !c(VK_TAB).is(Cmd::NextPane) && !a(VK_F11).is(Cmd::Fullscreen));
            assert!(cs(VK_P).is(Cmd::Palette) && cs(VK_Z).is(Cmd::Redo));
        });
        // Shift+Left turned off as "Jump back" doesn't become the previous file.
        with(&[(Cmd::JumpBack, OFF)], || assert!(!s(VK_LEFT).is(Cmd::PrevFile) && k(VK_LEFT).is(Cmd::PrevFile)));
    }

    #[test]
    fn taking_a_key() {
        with(&[], || {
            assert_eq!(clashes(Cmd::Info, one(c(VK_E))), vec![Cmd::Explorer]);
            assert_eq!(clashes(Cmd::TextNew, one(c(VK_E))), vec![]); // never at the same time
            assert_eq!(clashes(Cmd::Slideshow, one(k(VK_F5))), vec![]); // Refresh is the file list's
            // The palette loses the one that was taken and keeps the other.
            let keys = [Some(c(VK_I)), Some(cs(VK_P))];
            assert_eq!(clashes(Cmd::Info, keys), vec![Cmd::Palette]);
            let v = changed(&[], Cmd::Info, keys, &[Cmd::Palette]);
            assert_eq!(v, vec![(Cmd::Palette, one(a(VK_SPACE))), (Cmd::Info, keys)]);
            assert_eq!(changed(&v, Cmd::Info, one(c(VK_I)), &[]), vec![(Cmd::Palette, one(a(VK_SPACE)))]);
            assert_eq!(changed(&v, Cmd::Palette, Cmd::Palette.default_keys(), &[Cmd::Info]), vec![]);
        });
    }

    /// Alt+0233 types é: its digits set no colour labels, while Alt+2 above the letters does.
    #[test]
    fn alt_codes_are_not_commands() {
        assert!(alt_code(a(VK_2), VK_NUMPAD2, false, false) && !alt_code(a(VK_2), VK_2, false, false));
        assert!(alt_code(a(VK_LEFT), VK_LEFT, false, true));
        assert!(!alt_code(a(VK_LEFT), VK_LEFT, true, true) && !alt_code(a(VK_LEFT), VK_LEFT, false, false));
        assert!(!alt_code(ca(VK_2), VK_NUMPAD2, false, true) && !alt_code(k(VK_2), VK_NUMPAD2, false, true));
    }

    #[test]
    fn keys_that_cannot_be_had() {
        // The text's own keys.
        for key in [c(VK_C), c(VK_V), c(VK_X), c(VK_A), c(VK_Z), cs(VK_Z), c(VK_Y), c(VK_BACK), cs(VK_RIGHT)] {
            assert!(refuse(Cmd::Replace, key).is_some() && refuse(Cmd::Find, key).is_some(), "{}", key.save());
            assert!(refuse(Cmd::Info, key).is_none());
        }
        assert!(refuse(Cmd::Replace, c(VK_K)).is_none() && refuse(Cmd::Replace, ca(VK_C)).is_none());
        assert!(refuse(Cmd::Info, chord(VK_F4.0, false, false, true)).is_some());
        assert!(refuse(Cmd::Info, k(VK_RETURN)).is_some() && refuse(Cmd::Fullscreen, a(VK_RETURN)).is_none());
        assert!(refuse(Cmd::Refresh, k(VK_R)).is_some() && refuse(Cmd::Refresh, k(VK_F9)).is_none());
        assert!(refuse(Cmd::RotateRight, k(VK_R)).is_none() && refuse(Cmd::Mute, k(VK_LEFT)).is_none());
        assert!(refuse(Cmd::Refresh, k(VK_LEFT)).is_some() && refuse(Cmd::Replace, k(VK_BACK)).is_some());
        for d in ALL {
            for key in d.default.iter().flatten() {
                assert_eq!(refuse(d.cmd, *key), None, "{}", d.id);
            }
        }
    }
}
