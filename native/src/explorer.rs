//! The file explorer's model, after VEIL Transient's file lists. A *place* is a folder, the virtual "This PC"
//! above the drives, or a collection (the files tagged favourite or with a colour, `tags.rs`). Rows are its
//! entries under the sort (name, date modified or size, Explorer's natural name order breaking ties) and the
//! grouping (folders first, files first, or mixed in by the sort); files Looker can't open are listed too
//! (greyed out by the card). Browser-style history records every place listed. Disk access is confined to
//! [`list`], [`subfolders`], [`dimensions`] and the [`Watcher`]; the rest is pure and unit tested.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{HSTRING, PCWSTR};

use crate::folder::{Sort, SortField};
use crate::format::is_supported;

/// The date columns' old fixed width (a four-digit year with the time): a date column still at it was never sized
/// by hand, and takes `date_width` (app/explorer.rs `adopt_view`).
pub const DATE_W_STOCK: f32 = 156.0;
static DATE_W: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A date column's default width: its date format's, as the app last measured it (`set_date_width`), else the stock.
pub fn date_width() -> f32 {
    match DATE_W.load(std::sync::atomic::Ordering::Relaxed) {
        0 => DATE_W_STOCK,
        b => f32::from_bits(b),
    }
}

pub fn set_date_width(w: f32) {
    DATE_W.store(w.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

pub const WM_EXPLORER_LISTED: u32 = WM_APP + 7;
pub const WM_EXPLORER_CHANGED: u32 = WM_APP + 8;
/// The open photo's folder changed on disk (the viewer's own watcher).
pub const WM_FOLDER_CHANGED: u32 = WM_APP + 9;
/// A folder's subfolders, listed for a tree or a crumb's menu (boxed `app::explorer::Subfolders`).
pub const WM_SUBFOLDERS: u32 = WM_APP + 20;
/// Image sizes read for the Dimensions column (boxed `Vec<(PathBuf, u64, Option<(u32, u32)>)>`).
pub const WM_DIMENSIONS: u32 = WM_APP + 21;
/// Rows dragged out of the window: Windows' own drag takes them (run after the mouse message that saw it).
pub const WM_DRAG_OUT: u32 = WM_APP + 22;
/// The drives with their labels, read off the UI thread (boxed `Vec<Row>`).
pub const WM_DRIVES: u32 = WM_APP + 25;

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;

static SHOW_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The view menu's Hidden files (one setting for every folder, as Explorer's): read by every listing thread.
pub fn set_show_hidden(on: bool) {
    SHOW_HIDDEN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Left out of a listing: hidden files unless Hidden files is on, and Windows' protected files (hidden *and* system:
/// desktop.ini, Thumbs.db, $RECYCLE.BIN, System Volume Information) always, as Explorer does by default. System alone
/// isn't hidden (C:\Windows\Fonts).
pub fn left_out(attrs: u32) -> bool {
    let hs = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
    if SHOW_HIDDEN.load(std::sync::atomic::Ordering::Relaxed) { attrs & hs == hs } else { attrs & FILE_ATTRIBUTE_HIDDEN != 0 }
}

/// A folder, or a link to one (a junction, a symbolic link): `Metadata::is_dir` says no to a link not followed.
pub fn is_folder(md: &std::fs::Metadata) -> bool {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    md.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
}
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x40000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x400000;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;

pub const COMPUTER_NAME: &str = "This PC";

/// A tag collection: the favourites, or one colour (an index into [`COLOURS`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Collection {
    Favourites,
    Colour(u8),
}

/// The colour tags, as VEIL Transient offers them: name and swatch.
pub const COLOURS: [(&str, u32); 7] = [
    ("Red", 0xE5484D),
    ("Orange", 0xF08A24),
    ("Yellow", 0xF2C94C),
    ("Green", 0x46A758),
    ("Blue", 0x3E8EED),
    ("Purple", 0x9B59D0),
    ("Grey", 0x8B8B8B),
];

impl Collection {
    pub fn name(self) -> String {
        match self {
            Collection::Favourites => "Favourites".into(),
            Collection::Colour(i) => COLOURS.get(i as usize).map_or("Colour", |c| c.0).into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Place {
    Computer,
    Folder(PathBuf),
    Collection(Collection),
    /// The Recycle Bin (every drive's), read through the shell.
    RecycleBin,
    /// A folder on a phone or camera: the chain from the device down, each the shell's name for it and its display
    /// name (the names aren't in the shell's: those are object ids).
    Shell(Vec<(String, String)>),
    /// A search's results (`search.rs`): what for, under which place (a folder, or This PC for every drive).
    Search(Box<Place>, String),
}

impl Place {
    /// `from` is `to` now (renamed or moved): this place, if it's in it (or a search in it). True when it was.
    pub fn moved(&mut self, from: &Path, to: &Path) -> bool {
        match self {
            Place::Folder(f) => match rebase(f, from, to) {
                Some(n) => {
                    *f = n;
                    true
                }
                None => false,
            },
            Place::Search(root, _) => root.moved(from, to),
            _ => false,
        }
    }
}

pub const RECYCLE_BIN_NAME: &str = "Recycle Bin";

/// A drag's target when it's over the Recycle Bin's sidebar row: a drop there recycles what's dragged.
pub const BIN_TARGET: &str = "::recyclebin";

pub fn is_bin_target(p: &Path) -> bool {
    p.as_os_str() == BIN_TARGET
}

/// What a place is bookmarked as (`Settings::bookmarks`): a folder's path, or `BIN_TARGET` for the Recycle Bin.
/// Nothing else can be bookmarked.
pub fn bookmark_key(p: &Place) -> Option<PathBuf> {
    match p {
        Place::Folder(f) => Some(f.clone()),
        Place::RecycleBin => Some(PathBuf::from(BIN_TARGET)),
        _ => None,
    }
}

impl Place {
    pub fn name(&self) -> String {
        match self {
            Place::Computer => COMPUTER_NAME.into(),
            Place::Folder(p) => folder_name(p),
            Place::Collection(c) => c.name(),
            Place::RecycleBin => RECYCLE_BIN_NAME.into(),
            Place::Shell(chain) => chain.last().map(|c| c.1.clone()).unwrap_or_default(),
            Place::Search(root, q) => format!("\u{201C}{q}\u{201D} in {}", root.name()),
        }
    }

    pub fn same(&self, other: &Place) -> bool {
        match (self, other) {
            (Place::Folder(a), Place::Folder(b)) => same_path(a, b),
            (a, b) => a == b,
        }
    }

    pub fn folder(&self) -> Option<&Path> {
        match self {
            Place::Folder(p) => Some(p),
            _ => None,
        }
    }

    /// One level up: a folder's parent, a drive root's "This PC". Nothing above This PC or a collection.
    pub fn parent(&self) -> Option<Place> {
        match self {
            // A share's root goes up to its computer, the computer to This PC.
            Place::Folder(p) if is_server(p) => Some(Place::Computer),
            Place::Folder(p) => Some(match p.parent() {
                Some(q) => Place::Folder(q.to_path_buf()),
                None => unc_server(p).map_or(Place::Computer, Place::Folder),
            }),
            Place::RecycleBin => Some(Place::Computer),
            Place::Shell(chain) if chain.len() > 1 => Some(Place::Shell(chain[..chain.len() - 1].to_vec())),
            Place::Shell(_) => Some(Place::Computer),
            Place::Search(root, _) => Some((**root).clone()),
            _ => None,
        }
    }
}

/// A place as a settings value (a tab): a folder's path, else `::pc`, `::favourites`, `::colour:N`.
pub fn place_key(p: &Place) -> String {
    match p {
        Place::Folder(f) => f.display().to_string(),
        Place::Computer => "::pc".into(),
        Place::Collection(Collection::Favourites) => "::favourites".into(),
        Place::Collection(Collection::Colour(i)) => format!("::colour:{i}"),
        Place::RecycleBin => "::recyclebin".into(),
        Place::Search(root, q) => format!("::search:{}\u{1F}{q}", place_key(root)),
        Place::Shell(chain) => format!("::shell:{}", chain.iter().map(|(p, n)| format!("{p}\u{1F}{n}")).collect::<Vec<_>>().join("\u{1E}")),
    }
}

pub fn place_from_key(s: &str) -> Option<Place> {
    match s {
        "" => None,
        "::pc" => Some(Place::Computer),
        "::favourites" => Some(Place::Collection(Collection::Favourites)),
        "::recyclebin" => Some(Place::RecycleBin),
        _ if s.starts_with("::search:") => {
            let (root, q) = s["::search:".len()..].rsplit_once('\u{1F}')?;
            Some(Place::Search(Box::new(place_from_key(root)?), q.to_string()))
        }
        _ if s.starts_with("::shell:") => {
            let chain: Vec<(String, String)> =
                s["::shell:".len()..].split('\u{1E}').filter_map(|pair| pair.split_once('\u{1F}').map(|(p, n)| (p.to_string(), n.to_string()))).collect();
            (!chain.is_empty()).then_some(Place::Shell(chain))
        }
        _ => match s.strip_prefix("::colour:") {
            Some(n) => n.parse::<u8>().ok().filter(|&i| (i as usize) < COLOURS.len()).map(|i| Place::Collection(Collection::Colour(i))),
            None if s.starts_with("::") => None,
            None => Some(Place::Folder(PathBuf::from(s))),
        },
    }
}

/// A folder's display name: its last segment, or "C:\" for a drive root.
pub fn folder_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Case-insensitive and blind to a trailing separator, like Windows paths.
pub fn same_path(a: &Path, b: &Path) -> bool {
    // Without allocating where it can (a 100,000-row folder looked its cursor up in 30 ms the slow way): ASCII paths
    // compare byte for byte ignoring case; anything else goes through `norm`'s full case folding.
    fn trim(s: &[u8]) -> &[u8] {
        let mut s = s;
        while let [rest @ .., b'\\' | b'/'] = s {
            s = rest;
        }
        s
    }
    let (x, y) = (trim(a.as_os_str().as_encoded_bytes()), trim(b.as_os_str().as_encoded_bytes()));
    if x.len() == y.len() && x.eq_ignore_ascii_case(y) {
        return true;
    }
    if x.is_ascii() && y.is_ascii() {
        return false;
    }
    norm(a) == norm(b)
}

/// A path as a case-folded key, without a trailing separator.
pub fn norm(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
}

/// `hay` lowercased contains `lower` (already lowercase), without lowercasing a copy of an ASCII `hay`: the filter runs
/// it on every row per keystroke.
pub fn contains_folded(hay: &str, lower: &str) -> bool {
    if !hay.is_ascii() {
        return hay.to_lowercase().contains(lower);
    }
    // An ASCII name lowercases to ASCII: a word with anything else in it can't be in it.
    if !lower.is_ascii() {
        return false;
    }
    let (h, n) = (hay.as_bytes(), lower.as_bytes());
    n.is_empty() || h.windows(n.len()).any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

/// `f` of [`norm`]`(p)` without allocating for an ASCII path (a reused buffer, lowercased byte for byte, which is
/// what `norm` gives ASCII): for lookups done per row, per frame (the status bar's selection check normed every row
/// of a 100,000-file folder each frame, ~7 ms).
pub fn with_norm<R>(p: &Path, f: impl FnOnce(&str) -> R) -> R {
    thread_local! {
        static BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    let mut bytes = p.as_os_str().as_encoded_bytes();
    while let [rest @ .., b'\\' | b'/'] = bytes {
        bytes = rest;
    }
    if !bytes.is_ascii() {
        return f(&norm(p));
    }
    BUF.with(|b| match b.try_borrow_mut() {
        Ok(mut buf) => {
            buf.clear();
            buf.extend(bytes.iter().map(|&c| c.to_ascii_lowercase() as char));
            f(&buf)
        }
        // Called again inside `f` (nested lookups): the plain way.
        Err(_) => f(&norm(p)),
    })
}

/// `inner` is `outer` or inside it.
pub fn within(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (norm(inner), norm(outer));
    i == o || i.starts_with(&format!("{o}\\"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Drive,
    Folder,
    /// A file Looker can open.
    Image,
    /// Any other file: listed so the folder reads like Explorer, but inert.
    Other,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub path: PathBuf,
    pub name: String,
    name_h: HSTRING,
    pub kind: Kind,
    /// Write time (FILETIME ticks).
    pub stamp: u64,
    /// Creation time (FILETIME ticks).
    pub created: u64,
    pub size: u64,
    pub cloud: bool,
    /// A folder Windows marks as customised (read-only, as Desktop, Downloads and any folder with a
    /// `desktop.ini` are) and not a cloud placeholder: its icon is looked up by path (`shell_icons`).
    pub custom_icon: bool,
    /// Hidden (or system), listed only with Hidden files on: drawn faded, as Explorer.
    pub hidden: bool,
    /// Read through the shell (`shellplace.rs`): a Recycle Bin item, a phone's file or folder.
    pub shell: Option<Box<ShellRow>>,
    /// A folder's size once `foldersize` has added it up (the Size column for folders).
    pub dir_size: Option<u64>,
    /// How many folders opened in the list (Details' arrows) it's under: 0 for the place's own rows.
    pub depth: u8,
}

/// What the shell says of a row that isn't a plain file.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellRow {
    /// Its desktop-absolute parsing name: how the shell finds it again.
    pub parsing: String,
    /// A recycled item's original folder (the Recycle Bin's "Original location").
    pub from: Option<PathBuf>,
}

impl Row {
    /// A row the shell listed (`shellplace.rs`).
    pub fn shell(path: PathBuf, name: String, kind: Kind, stamp: u64, created: u64, size: u64, shell: ShellRow) -> Row {
        Row { name_h: crate::order::folded(&name), name, path, kind, stamp, created, size, cloud: false, custom_icon: false, hidden: false, shell: Some(Box::new(shell)), dir_size: None, depth: 0 }
    }

    /// A phone's or camera's item: no file, its path is the shell's name for it (opened by copying it first). The shell's
    /// name for a recycled item is its path too, but that's a file, and it came `from` somewhere.
    pub fn is_device(&self) -> bool {
        self.shell.as_ref().is_some_and(|s| s.from.is_none() && s.parsing.as_str() == self.path.as_os_str())
    }

    /// The folder it's in as the user knows it: a recycled item's original one.
    pub fn shown_parent(&self) -> Option<PathBuf> {
        match self.shell.as_ref().and_then(|s| s.from.clone()) {
            Some(f) => Some(f),
            None if self.is_device() => None,
            None => self.path.parent().map(Path::to_path_buf),
        }
    }

    pub fn is_folder(&self) -> bool {
        matches!(self.kind, Kind::Drive | Kind::Folder)
    }

    /// The Type column: "JPG file", "Folder", "Drive".
    pub fn type_name(&self) -> String {
        match self.kind {
            Kind::Drive => "Drive".into(),
            Kind::Folder => "Folder".into(),
            _ => match self.path.extension() {
                Some(e) => format!("{} file", e.to_string_lossy().to_uppercase()),
                None => "File".into(),
            },
        }
    }

    #[cfg(test)]
    pub fn test(name: &str, kind: Kind, stamp: u64, size: u64) -> Row {
        Row { path: PathBuf::from(name), name: name.into(), name_h: crate::order::folded(name), kind, stamp, created: 0, size, cloud: false, custom_icon: false, hidden: false, shell: None, dir_size: None, depth: 0 }
    }
}

/// The list's columns, as VEIL Transient's file lists offer theirs: which show, in what order and how wide is the
/// user's (`Settings::explorer_columns`). Name is always there and takes the width the others leave.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ColKind {
    Name,
    Extension,
    Type,
    Size,
    Parent,
    Path,
    Modified,
    Created,
    Taken,
    Dimensions,
    Megapixels,
    Camera,
    Lens,
    Width,
    Height,
    AspectRatio,
    Make,
    Aperture,
    Exposure,
    Iso,
    FocalLength,
    ExposureBias,
    Flash,
    Metering,
    WhiteBalance,
    Gps,
    Altitude,
    Duration,
    FrameRate,
    VideoCodec,
    VideoFormat,
    Colour,
    BitRate,
    AudioCodec,
    Channels,
    SampleRate,
    BitDepth,
    Title,
    Artist,
    Album,
    AlbumArtist,
    Genre,
    Year,
    Track,
    Composer,
    Bpm,
    Key,
    /// Whether a cloud folder's item is on this PC (`syncstatus`): an icon.
    Status,
}

impl ColKind {
    pub const ALL: [ColKind; 48] = [
        ColKind::Name,
        ColKind::Extension,
        ColKind::Type,
        ColKind::Size,
        ColKind::Parent,
        ColKind::Path,
        ColKind::Modified,
        ColKind::Created,
        ColKind::Taken,
        ColKind::Dimensions,
        ColKind::Megapixels,
        ColKind::Camera,
        ColKind::Lens,
        ColKind::Width,
        ColKind::Height,
        ColKind::AspectRatio,
        ColKind::Make,
        ColKind::Aperture,
        ColKind::Exposure,
        ColKind::Iso,
        ColKind::FocalLength,
        ColKind::ExposureBias,
        ColKind::Flash,
        ColKind::Metering,
        ColKind::WhiteBalance,
        ColKind::Gps,
        ColKind::Altitude,
        ColKind::Duration,
        ColKind::FrameRate,
        ColKind::VideoCodec,
        ColKind::VideoFormat,
        ColKind::Colour,
        ColKind::BitRate,
        ColKind::AudioCodec,
        ColKind::Channels,
        ColKind::SampleRate,
        ColKind::BitDepth,
        ColKind::Title,
        ColKind::Artist,
        ColKind::Album,
        ColKind::AlbumArtist,
        ColKind::Genre,
        ColKind::Year,
        ColKind::Track,
        ColKind::Composer,
        ColKind::Bpm,
        ColKind::Key,
        ColKind::Status,
    ];

    /// The header menu's categories (VEIL Transient's: each a submenu), each with its columns.
    pub const GROUPS: [(&'static str, &'static [ColKind]); 8] = [
        ("Standard", &[ColKind::Name, ColKind::Extension, ColKind::Type, ColKind::Size, ColKind::Status, ColKind::Parent, ColKind::Path]),
        ("Date and Time", &[ColKind::Modified, ColKind::Created, ColKind::Taken]),
        ("Image", &[ColKind::Dimensions, ColKind::Width, ColKind::Height, ColKind::Megapixels, ColKind::AspectRatio]),
        (
            "Camera",
            &[
                ColKind::Camera,
                ColKind::Make,
                ColKind::Lens,
                ColKind::Aperture,
                ColKind::Exposure,
                ColKind::Iso,
                ColKind::FocalLength,
                ColKind::ExposureBias,
                ColKind::Flash,
                ColKind::Metering,
                ColKind::WhiteBalance,
            ],
        ),
        ("Location", &[ColKind::Gps, ColKind::Altitude]),
        ("Video", &[ColKind::Duration, ColKind::FrameRate, ColKind::VideoCodec, ColKind::VideoFormat, ColKind::Colour, ColKind::BitRate]),
        ("Audio", &[ColKind::AudioCodec, ColKind::Channels, ColKind::SampleRate, ColKind::BitDepth]),
        (
            "Music",
            &[ColKind::Title, ColKind::Artist, ColKind::Album, ColKind::AlbumArtist, ColKind::Genre, ColKind::Year, ColKind::Track, ColKind::Composer, ColKind::Bpm, ColKind::Key],
        ),
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColKind::Name => "Name",
            ColKind::Extension => "Extension",
            ColKind::Type => "Type",
            ColKind::Size => "Size",
            ColKind::Parent => "Parent folder",
            ColKind::Path => "Path",
            ColKind::Modified => "Date modified",
            ColKind::Created => "Date created",
            ColKind::Taken => "Date taken",
            ColKind::Dimensions => "Dimensions",
            ColKind::Megapixels => "Megapixels",
            ColKind::Camera => "Camera",
            ColKind::Lens => "Lens",
            ColKind::Width => "Width",
            ColKind::Height => "Height",
            ColKind::AspectRatio => "Aspect ratio",
            ColKind::Make => "Camera maker",
            ColKind::Aperture => "F-stop",
            ColKind::Exposure => "Exposure time",
            ColKind::Iso => "ISO speed",
            ColKind::FocalLength => "Focal length",
            ColKind::ExposureBias => "Exposure bias",
            ColKind::Flash => "Flash",
            ColKind::Metering => "Metering mode",
            ColKind::WhiteBalance => "White balance",
            ColKind::Gps => "Coordinates",
            ColKind::Altitude => "Altitude",
            ColKind::Duration => "Duration",
            ColKind::FrameRate => "Frame rate",
            ColKind::VideoCodec => "Video codec",
            ColKind::VideoFormat => "Video format",
            ColKind::Colour => "Colour",
            ColKind::BitRate => "Bit rate",
            ColKind::AudioCodec => "Audio codec",
            ColKind::Channels => "Channels",
            ColKind::SampleRate => "Sample rate",
            ColKind::BitDepth => "Bit depth",
            ColKind::Title => "Title",
            ColKind::Artist => "Artist",
            ColKind::Album => "Album",
            ColKind::AlbumArtist => "Album artist",
            ColKind::Genre => "Genre",
            ColKind::Year => "Year",
            ColKind::Track => "Track",
            ColKind::Composer => "Composer",
            ColKind::Bpm => "BPM",
            ColKind::Key => "Key",
            ColKind::Status => "Status",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            ColKind::Name => "name",
            ColKind::Extension => "ext",
            ColKind::Type => "type",
            ColKind::Size => "size",
            ColKind::Parent => "parent",
            ColKind::Path => "path",
            ColKind::Modified => "modified",
            ColKind::Created => "created",
            ColKind::Taken => "taken",
            ColKind::Dimensions => "dims",
            ColKind::Megapixels => "mp",
            ColKind::Camera => "camera",
            ColKind::Lens => "lens",
            ColKind::Width => "width",
            ColKind::Height => "height",
            ColKind::AspectRatio => "aspect",
            ColKind::Make => "make",
            ColKind::Aperture => "aperture",
            ColKind::Exposure => "exposure",
            ColKind::Iso => "iso",
            ColKind::FocalLength => "focal",
            ColKind::ExposureBias => "bias",
            ColKind::Flash => "flash",
            ColKind::Metering => "metering",
            ColKind::WhiteBalance => "wb",
            ColKind::Gps => "gps",
            ColKind::Altitude => "altitude",
            ColKind::Duration => "duration",
            ColKind::FrameRate => "fps",
            ColKind::VideoCodec => "vcodec",
            ColKind::VideoFormat => "vformat",
            ColKind::Colour => "colour",
            ColKind::BitRate => "bitrate",
            ColKind::AudioCodec => "acodec",
            ColKind::Channels => "channels",
            ColKind::SampleRate => "rate",
            ColKind::BitDepth => "bits",
            ColKind::Title => "title",
            ColKind::Artist => "artist",
            ColKind::Album => "album",
            ColKind::AlbumArtist => "albumartist",
            ColKind::Genre => "genre",
            ColKind::Year => "year",
            ColKind::Track => "track",
            ColKind::Composer => "composer",
            ColKind::Bpm => "bpm",
            ColKind::Key => "key",
            ColKind::Status => "status",
        }
    }

    /// A date column (Modified, Created, Taken).
    pub fn is_date(self) -> bool {
        matches!(self, ColKind::Modified | ColKind::Created | ColKind::Taken)
    }

    pub fn default_width(self) -> f32 {
        match self {
            ColKind::Name => 0.0,
            ColKind::Extension => 70.0,
            ColKind::Type => 84.0,
            ColKind::Size => 76.0,
            ColKind::Parent => 140.0,
            ColKind::Path => 220.0,
            ColKind::Modified | ColKind::Created | ColKind::Taken => date_width(),
            ColKind::Dimensions => 96.0,
            ColKind::Megapixels => 80.0,
            ColKind::Camera => 140.0,
            ColKind::Lens => 160.0,
            ColKind::Width => 70.0,
            ColKind::Height => 70.0,
            ColKind::AspectRatio => 90.0,
            ColKind::Make => 120.0,
            ColKind::Aperture => 70.0,
            ColKind::Exposure => 100.0,
            ColKind::Iso => 76.0,
            ColKind::FocalLength => 90.0,
            ColKind::ExposureBias => 96.0,
            ColKind::Flash => 140.0,
            ColKind::Metering => 120.0,
            ColKind::WhiteBalance => 100.0,
            ColKind::Gps => 170.0,
            ColKind::Altitude => 96.0,
            ColKind::Duration => 90.0,
            ColKind::FrameRate => 84.0,
            ColKind::VideoCodec => 130.0,
            ColKind::VideoFormat => 110.0,
            ColKind::Colour => 140.0,
            ColKind::BitRate => 96.0,
            ColKind::AudioCodec => 110.0,
            ColKind::Channels => 90.0,
            ColKind::SampleRate => 90.0,
            ColKind::BitDepth => 76.0,
            ColKind::Title => 180.0,
            ColKind::Artist => 160.0,
            ColKind::Album => 160.0,
            ColKind::AlbumArtist => 160.0,
            ColKind::Genre => 110.0,
            ColKind::Year => 60.0,
            ColKind::Track => 60.0,
            ColKind::Composer => 140.0,
            ColKind::Bpm => 60.0,
            ColKind::Key => 60.0,
            ColKind::Status => 76.0,
        }
    }

    /// Numbers sit at the right of their column.
    pub fn right_aligned(self) -> bool {
        matches!(self, ColKind::Size | ColKind::Megapixels | ColKind::Width | ColKind::Height | ColKind::Aperture | ColKind::Exposure | ColKind::Iso | ColKind::FocalLength | ColKind::ExposureBias | ColKind::Altitude | ColKind::Duration | ColKind::FrameRate | ColKind::BitRate | ColKind::SampleRate | ColKind::BitDepth | ColKind::Year | ColKind::Track | ColKind::Bpm)
    }

    /// Read from the file itself, off the UI thread, as rows come on screen.
    pub fn lazy(self) -> bool {
        !matches!(self, ColKind::Name | ColKind::Extension | ColKind::Type | ColKind::Size | ColKind::Parent | ColKind::Path | ColKind::Modified | ColKind::Created | ColKind::Status)
    }

    /// The toolbar's sort this column drives (the viewer's ←/→ order follows); the others sort the list alone.
    pub fn shared_sort(self) -> Option<SortField> {
        match self {
            ColKind::Name => Some(SortField::Name),
            ColKind::Modified => Some(SortField::Date),
            ColKind::Created => Some(SortField::Created),
            ColKind::Size => Some(SortField::Size),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Option<ColKind> {
        ColKind::ALL.into_iter().find(|c| c.key() == s)
    }

    /// The columns Looker starts with.
    pub fn defaults() -> Vec<(ColKind, f32)> {
        // Dimensions isn't a default; it's one tick away in the header menu.
        [ColKind::Name, ColKind::Modified, ColKind::Size, ColKind::Type].into_iter().map(|c| (c, c.default_width())).collect()
    }

    /// "name:0,modified:132,…" for the settings file.
    pub fn format(cols: &[(ColKind, f32)]) -> String {
        cols.iter().map(|(c, w)| format!("{}:{}", c.key(), w.round())).collect::<Vec<_>>().join(",")
    }

    /// The settings' column list; Name is put back at the front if it went missing.
    pub fn parse_list(s: &str) -> Vec<(ColKind, f32)> {
        let mut out: Vec<(ColKind, f32)> = Vec::new();
        for part in s.split(',') {
            let (k, w) = part.split_once(':').unwrap_or((part, ""));
            if let Some(c) = ColKind::parse(k.trim()) {
                if out.iter().all(|(o, _)| *o != c) {
                    let w = w.trim().parse::<f32>().ok().filter(|w| (30.0..=800.0).contains(w)).unwrap_or(c.default_width());
                    out.push((c, if c == ColKind::Name { 0.0 } else { w }));
                }
            }
        }
        if out.iter().all(|(c, _)| *c != ColKind::Name) {
            out.insert(0, (ColKind::Name, 0.0));
        }
        out
    }
}

/// The columns an archive's list can have, under the explorer's headings: what an archive keeps of its files without
/// taking them out.
pub const ARCHIVE_COLUMNS: [(&str, &[ColKind]); 2] = [
    ("Standard", &[ColKind::Name, ColKind::Extension, ColKind::Type, ColKind::Size, ColKind::Parent, ColKind::Path]),
    ("Date and Time", &[ColKind::Modified]),
];

impl ColKind {
    /// An archive's columns until they're changed.
    pub fn archive_defaults() -> Vec<(ColKind, f32)> {
        [ColKind::Name, ColKind::Type, ColKind::Size, ColKind::Modified].map(|c| (c, if c == ColKind::Type { 140.0 } else if c == ColKind::Name { 0.0 } else { c.default_width() })).to_vec()
    }

    /// The settings' list of an archive's columns, without any it can't have.
    pub fn parse_archive(s: &str) -> Vec<(ColKind, f32)> {
        let mut out = ColKind::parse_list(s);
        out.retain(|(c, _)| ARCHIVE_COLUMNS.iter().any(|g| g.1.contains(c)));
        out
    }
}

/// Where folders go among the files (VEIL Transient's folders/files toggle).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Group {
    #[default]
    FoldersFirst,
    FilesFirst,
    /// Folders sorted in among the files by the sort.
    Mixed,
}

impl Group {
    pub const ALL: [Group; 3] = [Group::FoldersFirst, Group::FilesFirst, Group::Mixed];

    pub fn label(self) -> &'static str {
        match self {
            Group::FoldersFirst => "Folders first",
            Group::FilesFirst => "Files first",
            Group::Mixed => "Folders and files mixed",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Group::FoldersFirst => "folders",
            Group::FilesFirst => "files",
            Group::Mixed => "mixed",
        }
    }

    pub fn parse(s: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.key() == s)
    }
}

/// The sidebar's sections, in the order the user dragged them into (VEIL Transient's: their headings drag).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SideSection {
    Bookmarks,
    /// A section of its own since 4.0.25.0 (2026-12-23; it was a row of Collections): everything in it as a list,
    /// then its folders, opening into trees.
    Favourites,
    /// The colour tags: a row for each colour in use, opening its list, its folders under it (a section for each colour
    /// from 4.0.25.0 to 4.0.31.0).
    Colours,
    /// The cloud services' folders (OneDrive, Dropbox...: Explorer's pinned namespace entries), out of Places
    /// since 3.1.7.0.
    Cloud,
    /// Desktop, Downloads, Documents, Pictures, Videos (the drives went to Storage).
    Places,
    /// This PC, the drives, phones and cameras: out of Places since 3.1.46.0 (the Recycle Bin went back to Places
    /// in 3.1.153.0).
    Storage,
    Network,
    History,
}

impl SideSection {
    /// History last; Network after Places, as Explorer's (2026-11-10); Cloud above Places,
    /// where Explorer has them (2026-11-19).
    pub const DEFAULT: [SideSection; 8] = [
        SideSection::Bookmarks,
        SideSection::Favourites,
        SideSection::Colours,
        SideSection::Cloud,
        SideSection::Places,
        SideSection::Storage,
        SideSection::Network,
        SideSection::History,
    ];

    /// Its place in `Settings::tag_orders`: what was Collections before 4.0.25.0.
    pub fn tag_index(self) -> Option<usize> {
        match self {
            SideSection::Favourites => Some(0),
            SideSection::Colours => Some(1),
            _ => None,
        }
    }

    pub fn from_key(k: &str) -> Option<SideSection> {
        SideSection::DEFAULT.into_iter().find(|x| x.key() == k)
    }

    /// Sections of Looker's own rows, any of which can be hidden ("Hide from sidebar").
    /// Bookmarks are removed rather than hidden, the favourites and colours untagged, and History is what was visited.
    pub fn hides(self) -> bool {
        matches!(self, SideSection::Cloud | SideSection::Places | SideSection::Storage | SideSection::Network)
    }

    /// Sections folders can be dropped into (app/sidedrop.rs): those made of folders, but History.
    pub fn takes_folders(self) -> bool {
        matches!(self, SideSection::Bookmarks | SideSection::Cloud | SideSection::Places | SideSection::Storage | SideSection::Network)
    }

    /// A hidden row's key in `Settings::sidebar_hidden`: its section and place, so hiding Desktop in Places
    /// leaves a Desktop bookmark alone.
    pub fn hidden_key(self, p: &Place) -> String {
        format!("{}{}", self.hidden_prefix(), place_key(p))
    }

    /// What every one of this section's `hidden_key`s starts with.
    pub fn hidden_prefix(self) -> String {
        format!("{}:", self.key())
    }

    pub fn key(self) -> &'static str {
        match self {
            SideSection::Bookmarks => "bookmarks",
            SideSection::Favourites => "favourites",
            SideSection::Colours => "colours",
            SideSection::Cloud => "cloud",
            SideSection::Places => "places",
            SideSection::Storage => "storage",
            SideSection::Network => "network",
            SideSection::History => "history",
        }
    }

    /// The settings' list: the known sections in its order, once each. Any missing (one added since the list was
    /// saved) goes in after the section it follows by default, so Network lands under Places, not at the end;
    /// Cloud (its folders were Places' first rows) goes in right above Places.
    /// The colours' own sections (4.0.25.0 to 4.0.31.0) are Colours, where the first of them was.
    pub fn parse_list(s: &str) -> Vec<SideSection> {
        let colour = |k: &str| COLOURS.iter().any(|c| c.0.eq_ignore_ascii_case(k.trim()));
        let mut out = SideSection::parse_set(&s.split(',').map(|k| if colour(k) { "colours" } else { k }).collect::<Vec<_>>().join(","));
        for (i, x) in SideSection::DEFAULT.into_iter().enumerate() {
            if !out.contains(&x) {
                if x == SideSection::Cloud {
                    if let Some(at) = out.iter().position(|&o| o == SideSection::Places) {
                        out.insert(at, x);
                        continue;
                    }
                }
                let at = SideSection::DEFAULT[..i].iter().rev().find_map(|p| out.iter().position(|o| o == p)).map_or(0, |j| j + 1);
                out.insert(at, x);
            }
        }
        out
    }

    /// A set of sections (the folded ones): the known keys, once each, nothing added. Collections, from before 4.0.25.0,
    /// is both sections it became.
    pub fn parse_set(s: &str) -> Vec<SideSection> {
        let mut out: Vec<SideSection> = Vec::new();
        let mut add = |x: SideSection| {
            if !out.contains(&x) {
                out.push(x);
            }
        };
        for k in s.split(',').map(str::trim) {
            if k == "collections" {
                [SideSection::Favourites, SideSection::Colours].into_iter().for_each(&mut add);
            } else if let Some(x) = SideSection::from_key(k) {
                add(x);
            }
        }
        out
    }

    pub fn format(v: &[SideSection]) -> String {
        v.iter().map(|x| x.key()).collect::<Vec<_>>().join(",")
    }
}

/// How the explorer shows a folder (the Sort and View menus): where the folders go, whether the
/// subfolders' files are listed too, whether files Looker can't open show, how tall the rows are, the columns,
/// and the sort. The default is the settings'; any change in a folder is kept for that folder (`SavedView`),
/// and only "Apply this view to: All folders" changes the default.
#[derive(Clone, PartialEq, Debug)]
pub struct View {
    pub group: Group,
    pub subfolders: bool,
    pub other_files: bool,
    /// Row height in rows (1-4): taller rows, bigger thumbnails.
    pub height: u8,
    pub columns: Vec<(ColKind, f32)>,
    /// Name, date or size, as the toolbar sorts (the viewer steps through the folder in this order).
    pub sort: Sort,
    /// A column the list alone is sorted by instead (Camera, Dimensions, …), and descending.
    pub xsort: Option<(ColKind, bool)>,
    /// Split under headings, as File Explorer's Group by (`group` is only where folders go).
    pub by: crate::listgroups::By,
    /// A list with columns of details, or a column view (a column per folder down the path).
    pub layout: Layout,
    /// Column view's columns' width (each can be dragged wider or narrower on its own for a while; "Make all
    /// columns this width" sets this).
    pub column_w: f32,
    /// The floating counts bar at the list's foot (the folder's, as the rest; it was every folder's).
    pub status_bar: bool,
}

impl View {
    /// Shows a folder just as `o` does: how wide the columns are aside, and the sort under a column's own (`xsort`).
    pub fn looks_like(&self, o: &View) -> bool {
        let kinds = |v: &View| v.columns.iter().map(|c| c.0).collect::<Vec<_>>();
        self.group == o.group
            && self.subfolders == o.subfolders
            && self.other_files == o.other_files
            && self.height == o.height
            && kinds(self) == kinds(o)
            && self.xsort == o.xsort
            && (self.xsort.is_some() || self.sort == o.sort)
            && self.by == o.by
            && self.layout == o.layout
            && self.status_bar == o.status_bar
    }

    /// Its columns are as wide as `o`'s too. A date column at the stock width is as wide as its date format needs once a
    /// folder opens (app/explorer.rs `adopt_view`), so it counts as that.
    pub fn same_widths(&self, o: &View) -> bool {
        let w = |&(c, w): &(ColKind, f32)| if c.is_date() && w == DATE_W_STOCK { date_width() } else { w };
        self.column_w == o.column_w && self.columns.len() == o.columns.len() && self.columns.iter().zip(&o.columns).all(|(a, b)| (w(a) - w(b)).abs() < 0.5)
    }
}

pub const HEIGHT_MAX: u8 = 4;

/// How the explorer lays a folder out: the list (Details, VEIL Transient's, its rows 1-4 tall: `View::height`), columns
/// (the column view: every folder down from where you started in a column of its own), or
/// one of Explorer's other views: List (names flowing down, then across), Small icons (names in rows), Tiles, and
/// Medium, Large and Extra large icons (thumbnails in a grid). Ctrl+wheel steps through them by size (`ZOOM`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Layout {
    #[default]
    List,
    Columns,
    Compact,
    SmallIcons,
    Tiles,
    Icons(IconSize),
}

/// The icon views' picture sizes (DIPs): bigger than Explorer's 48/96/256 at the small end, since they're photos.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconSize {
    Medium,
    Large,
    ExtraLarge,
}

impl IconSize {
    /// The cell's size in DIPs .
    pub fn px(self) -> f32 {
        match self {
            IconSize::Medium => 96.0,
            IconSize::Large => 160.0,
            IconSize::ExtraLarge => 256.0,
        }
    }
}

/// One step of Ctrl+wheel: a view, or Details at a height.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zoom {
    View(Layout),
    Details(u8),
}

/// Ctrl+wheel's steps, smallest to largest (wheel up: bigger, as Explorer's). Details is one-row rows only since
/// 3.1.75.0 (no taller rows, from the view menu or here).
pub const ZOOM: [Zoom; 7] = [
    Zoom::View(Layout::SmallIcons),
    Zoom::View(Layout::Compact),
    Zoom::Details(1),
    Zoom::View(Layout::Tiles),
    Zoom::View(Layout::Icons(IconSize::Medium)),
    Zoom::View(Layout::Icons(IconSize::Large)),
    Zoom::View(Layout::Icons(IconSize::ExtraLarge)),
];

/// Column view's default column width, and how narrow and wide a column can be dragged.
pub const COLUMN_W: f32 = 240.0;
pub const COLUMN_MIN: f32 = 120.0;
pub const COLUMN_MAX: f32 = 900.0;

impl Layout {
    /// Its word in the settings file: "list", "columns", "compact", "small", "tiles", "icons-m", "icons-l", "icons-xl".
    pub fn key(self) -> &'static str {
        match self {
            Layout::List => "list",
            Layout::Columns => "columns",
            Layout::Compact => "compact",
            Layout::SmallIcons => "small",
            Layout::Tiles => "tiles",
            Layout::Icons(IconSize::Medium) => "icons-m",
            Layout::Icons(IconSize::Large) => "icons-l",
            Layout::Icons(IconSize::ExtraLarge) => "icons-xl",
        }
    }

    pub fn from_key(k: &str) -> Layout {
        match k {
            "columns" => Layout::Columns,
            "compact" => Layout::Compact,
            "small" => Layout::SmallIcons,
            "tiles" => Layout::Tiles,
            "icons-m" => Layout::Icons(IconSize::Medium),
            "icons-l" => Layout::Icons(IconSize::Large),
            "icons-xl" => Layout::Icons(IconSize::ExtraLarge),
            _ => Layout::List,
        }
    }

    /// "list 240": its word and the column width.
    pub fn format(self, column_w: f32) -> String {
        format!("{} {}", self.key(), column_w.round())
    }

    pub fn parse(s: &str) -> (Layout, f32) {
        let (k, w) = s.split_once(' ').unwrap_or((s, ""));
        (Layout::from_key(k), w.parse::<f32>().map_or(COLUMN_W, |w| w.clamp(COLUMN_MIN, COLUMN_MAX)))
    }

    /// Its name in the Layout menu, and its glyph.
    pub fn label(self) -> (&'static str, u16) {
        match self {
            Layout::List => ("Details", 0xE8FD),
            Layout::Columns => ("Columns", 0xE89A),
            Layout::Compact => ("List", 0xE8A4),
            Layout::SmallIcons => ("Small icons", 0xE80A),
            Layout::Tiles => ("Tiles", 0xECA5),
            Layout::Icons(IconSize::Medium) => ("Medium icons", 0xE8A9),
            Layout::Icons(IconSize::Large) => ("Large icons", 0xE8A9),
            Layout::Icons(IconSize::ExtraLarge) => ("Extra large icons", 0xE8A9),
        }
    }

    /// Laid out as a grid of cells (not Details' rows or the columns).
    pub fn is_grid(self) -> bool {
        !matches!(self, Layout::List | Layout::Columns)
    }
}

impl Default for View {
    fn default() -> Self {
        View { group: Group::default(), subfolders: false, other_files: true, height: 1, columns: ColKind::defaults(), sort: Sort::default(), xsort: None, by: None, layout: Layout::List, column_w: COLUMN_W, status_bar: true }
    }
}

/// A column sort for the settings file: "camera desc", or "-" for none.
pub fn format_xsort(x: Option<(ColKind, bool)>) -> String {
    x.map_or("-".to_string(), |(c, d)| format!("{} {}", c.key(), if d { "desc" } else { "asc" }))
}

pub fn parse_xsort(s: &str) -> Option<(ColKind, bool)> {
    s.split_once(' ').and_then(|(c, d)| Some((ColKind::parse(c)?, d == "desc")))
}

/// The key a place's saved view is kept under: a folder's path, or a name for the places that aren't folders.
pub fn view_key(place: &Place) -> PathBuf {
    match place {
        Place::Folder(f) => f.clone(),
        Place::Computer => PathBuf::from("::computer"),
        Place::Collection(Collection::Favourites) => PathBuf::from("::favourites"),
        Place::Collection(Collection::Colour(c)) => PathBuf::from(format!("::colour{c}")),
        Place::RecycleBin => PathBuf::from("::recyclebin"),
        Place::Shell(_) => PathBuf::from("::device"),
        Place::Search(..) => PathBuf::from("::search"),
    }
}

/// What a saved view covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// The folder alone.
    Folder,
    /// The folder and every folder under it (unless one has its own).
    Tree,
    /// None here, though a parent's covers it: the default view.
    Off,
}

impl Scope {
    fn key(self) -> &'static str {
        match self {
            Scope::Folder => "folder",
            Scope::Tree => "tree",
            Scope::Off => "off",
        }
    }
}

/// A folder's own view (VEIL Transient's "Saved view").
#[derive(Clone, PartialEq, Debug)]
pub struct SavedView {
    pub path: PathBuf,
    pub scope: Scope,
    pub view: View,
}

impl SavedView {
    /// `scope;group;subfolders;other;height;columns;sort;xsort;layout;status;by;path` (a `view6=` line; the path
    /// last: it may hold anything). `xsort` is `-` or "column asc|desc"; `layout` is `Layout::format`'s;
    /// `status` 1 or 0, the status bar; `by` is `listgroups::format`'s.
    pub fn format(&self) -> String {
        let v = &self.view;
        let xsort = format_xsort(v.xsort);
        format!(
            "{};{};{};{};{};{};{};{};{};{};{};{}",
            self.scope.key(),
            v.group.key(),
            v.subfolders as i32,
            v.other_files as i32,
            v.height,
            ColKind::format(&v.columns),
            v.sort.to_setting(),
            xsort,
            v.layout.format(v.column_w),
            v.status_bar as i32,
            crate::listgroups::format(v.by),
            self.path.display()
        )
    }

    /// A `view6=` line (`format`).
    pub fn parse6(s: &str) -> Option<SavedView> {
        let f: Vec<&str> = s.splitn(12, ';').collect();
        if f.len() != 12 || f[11].is_empty() {
            return None;
        }
        let mut sv = SavedView::parse5(&format!("{};{}", f[..10].join(";"), f[11]))?;
        sv.view.by = crate::listgroups::parse(f[10]);
        Some(sv)
    }

    /// A `view5=` line (before views could be grouped: `format`'s without `by`).
    pub fn parse5(s: &str) -> Option<SavedView> {
        let f: Vec<&str> = s.splitn(11, ';').collect();
        if f.len() != 11 || f[10].is_empty() {
            return None;
        }
        let mut sv = SavedView::parse3(&format!("{};{}", f[..9].join(";"), f[10]))?;
        sv.view.status_bar = f[9] != "0";
        Some(sv)
    }

    /// A `view3=` or `view4=` line (before views kept the status bar: `scope;group;subfolders;other;height;
    /// columns;sort;xsort;layout;path`).
    pub fn parse3(s: &str) -> Option<SavedView> {
        let f: Vec<&str> = s.splitn(10, ';').collect();
        if f.len() != 10 || f[9].is_empty() {
            return None;
        }
        let mut sv = SavedView::parse(&format!("{};{}", f[..8].join(";"), f[9]))?;
        (sv.view.layout, sv.view.column_w) = Layout::parse(f[8]);
        Some(sv)
    }

    /// A `view2=` line (before views had a layout: `scope;group;subfolders;other;height;columns;sort;xsort;path`).
    pub fn parse(s: &str) -> Option<SavedView> {
        let f: Vec<&str> = s.splitn(9, ';').collect();
        if f.len() != 9 || f[8].is_empty() {
            return None;
        }
        let head = f[..6].join(";");
        let mut sv = SavedView::parse_v1(&format!("{head};{}", f[8]), Sort::parse(f[6]).unwrap_or_default())?;
        sv.view.xsort = parse_xsort(f[7]);
        Some(sv)
    }

    /// A `view=` line from before views kept their sort: `scope;group;subfolders;other;height;columns;path`, its
    /// sort the default's then (`sort`).
    pub fn parse_v1(s: &str, sort: Sort) -> Option<SavedView> {
        let f: Vec<&str> = s.splitn(7, ';').collect();
        if f.len() != 7 || f[6].is_empty() {
            return None;
        }
        let scope = [Scope::Folder, Scope::Tree, Scope::Off].into_iter().find(|x| x.key() == f[0])?;
        let view = View {
            group: Group::parse(f[1]).unwrap_or_default(),
            subfolders: f[2] == "1",
            // Always on since 2026-11-10 (the toggle went): an old "off" reads as on.
            other_files: true,
            height: f[4].parse::<u8>().map_or(1, |h| h.clamp(1, HEIGHT_MAX)),
            columns: ColKind::parse_list(f[5]),
            sort,
            xsort: None,
            by: None,
            layout: Layout::List,
            column_w: COLUMN_W,
            // Lines without it take the default's (settings.rs).
            status_bar: true,
        };
        Some(SavedView { path: PathBuf::from(f[6]), scope, view })
    }
}

/// The saved view that covers `folder`, by index: its own (unless it's `Off`), else the nearest parent's that
/// covers its subfolders. None: the default view.
pub fn saved_for(views: &[SavedView], folder: &Path) -> Option<usize> {
    let key = norm(folder);
    if let Some(i) = views.iter().position(|v| norm(&v.path) == key) {
        return (views[i].scope != Scope::Off).then_some(i);
    }
    let mut best: Option<(usize, usize)> = None;
    for (i, v) in views.iter().enumerate() {
        if v.scope == Scope::Tree && within(folder, &v.path) {
            let len = norm(&v.path).len();
            if best.is_none_or(|(b, _)| len > b) {
                best = Some((len, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

/// Explorer's natural order ("img9" before "img10"), case-insensitive.
pub fn natural(a: &str, b: &str) -> Ordering {
    crate::order::natural(a, b)
}

fn sort_by_name(paths: &mut [PathBuf]) {
    crate::order::sort_by(paths, |a, b| natural(&folder_name(a), &folder_name(b)));
}

/// Drives by letter, always first; folders grouped by `group`; then the sort field (folders have no size, so
/// they fall back to name), natural name order breaking ties. Descending flips the sort, not the grouping.
fn compare(a: &Row, b: &Row, sort: Sort, group: Group) -> Ordering {
    if a.kind == Kind::Drive || b.kind == Kind::Drive {
        return match (a.kind == Kind::Drive, b.kind == Kind::Drive) {
            (true, true) => a.path.cmp(&b.path),
            (true, false) => Ordering::Less,
            _ => Ordering::Greater,
        };
    }
    if a.is_folder() != b.is_folder() {
        match group {
            Group::FoldersFirst => return if a.is_folder() { Ordering::Less } else { Ordering::Greater },
            Group::FilesFirst => return if a.is_folder() { Ordering::Greater } else { Ordering::Less },
            Group::Mixed => {}
        }
    }
    // Every key must order all rows alike, or the sort aborts ("does not implement a total order"): by size a
    // folder counts as 0 against files too (it once compared by name against files and by size between files,
    // which Mixed turned into a cycle and a crash, 2026-11-09). Ties go by name, then by the whole path.
    let size = |r: &Row| if r.is_folder() { r.dir_size.unwrap_or(0) } else { r.size };
    let c = match sort.field {
        SortField::Date => a.stamp.cmp(&b.stamp),
        SortField::Created => a.created.cmp(&b.created),
        SortField::Size => size(a).cmp(&size(b)),
        SortField::Name => Ordering::Equal,
    }
    .then_with(|| crate::order::compare(&a.name_h, &b.name_h))
    .then_with(|| a.path.cmp(&b.path));
    if sort.descending { c.reverse() } else { c }
}

pub fn sort_rows(rows: &mut [Row], sort: Sort, group: Group) {
    crate::order::sort_by(rows, |a, b| compare(a, b, sort, group));
}

/// A field the filter can search by name ("keyword:beach"), in what the lazy columns read from the files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchField {
    Title,
    Description,
    Keywords,
    Rating,
    Author,
    Copyright,
    Label,
    Camera,
    Lens,
    Iso,
    Aperture,
    Exposure,
    Focal,
    Taken,
    Ext,
    Artist,
    Album,
    Genre,
    /// Read from the row itself (`rowfilter.rs`): its size, date modified, kind. (`Ext` too: `type_key`.)
    Size,
    Modified,
    Kind,
}

impl SearchField {
    /// A field the row itself answers (no file details to read).
    pub fn of_row(self) -> bool {
        matches!(self, SearchField::Size | SearchField::Modified | SearchField::Kind | SearchField::Ext)
    }

    /// The name the filter menu writes it with.
    pub fn word(self) -> &'static str {
        match self {
            SearchField::Size => "size",
            SearchField::Modified => "modified",
            SearchField::Kind => "kind",
            SearchField::Ext => "type",
            _ => "",
        }
    }
}

/// Whether row `r` satisfies a row field's word (`SearchField::of_row`): a folder's size is its added-up one once
/// known (`foldersize.rs`), else it has none.
pub fn row_matches(r: &Row, f: SearchField, want: &str) -> bool {
    match f {
        SearchField::Size if want.is_empty() => true,
        SearchField::Size if r.is_folder() => r.dir_size.is_some_and(|n| crate::rowfilter::size_matches(n, want)),
        SearchField::Size => crate::rowfilter::size_matches(r.size, want),
        SearchField::Modified => want.is_empty() || crate::rowfilter::date_matches(r.stamp, want),
        SearchField::Kind => want.is_empty() || crate::rowfilter::kind_matches(&r.path, r.is_folder(), want),
        SearchField::Ext => want.is_empty() || type_key(r) == want.trim_start_matches('.'),
        _ => true,
    }
}

/// What `type:` calls a row (the filter menu's Type): its extension in lower case, `folder`,
/// `drive`, or `none` for a file without one.
pub fn type_key(r: &Row) -> String {
    match r.kind {
        Kind::Folder => "folder".into(),
        Kind::Drive => "drive".into(),
        _ => match r.path.extension() {
            Some(e) => e.to_string_lossy().to_lowercase(),
            None => "none".into(),
        },
    }
}

/// The field a filter word names before its colon. (No one-letter names: "c:" and "f:" are drives.)
pub fn search_field(name: &str) -> Option<SearchField> {
    use SearchField::*;
    Some(match name {
        "title" => Title,
        "description" | "desc" | "caption" | "comment" => Description,
        "keyword" | "keywords" | "kw" => Keywords,
        "rating" | "stars" => Rating,
        "author" | "creator" | "by" => Author,
        "copyright" => Copyright,
        "label" => Label,
        "camera" | "make" | "model" => Camera,
        "lens" => Lens,
        "iso" => Iso,
        "aperture" | "fstop" => Aperture,
        "exposure" | "shutter" => Exposure,
        "focal" => Focal,
        "taken" | "date" | "year" => Taken,
        "ext" | "type" => Ext,
        "artist" => Artist,
        "album" => Album,
        "genre" => Genre,
        "size" => Size,
        "modified" | "datemodified" | "changed" | "edited" => Modified,
        "kind" => Kind,
        _ => return None,
    })
}

/// One word of the filter: in the name, or in a field (an empty value: the field is there at all).
#[derive(Clone, PartialEq, Debug)]
pub enum Term {
    Name(String),
    Field(SearchField, String),
}

/// The filter's words, lower-cased: split on spaces outside double quotes (`keyword:"new york"`); a word
/// whose part before its colon names a field searches that field.
pub fn filter_terms(text: &str) -> Vec<Term> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let mut tok = String::new();
        let mut quoted = false;
        while let Some(&c) = chars.peek() {
            if c == '"' {
                quoted = !quoted;
            } else if c.is_whitespace() && !quoted {
                break;
            } else {
                tok.push(c);
            }
            chars.next();
        }
        let tok = tok.to_lowercase();
        if tok.is_empty() {
            continue;
        }
        match tok.split_once(':').and_then(|(f, v)| search_field(f).map(|f| (f, v))) {
            Some((f, v)) => out.push(Term::Field(f, v.trim().to_string())),
            None => out.push(Term::Name(tok)),
        }
    }
    out
}

/// Whether a field's values (lower-cased) satisfy a filter word: contains it; a rating is a count of stars
/// ("4", or "3+" for at least three; "0": unrated); a type is the extension, dot or not.
pub fn field_matches(f: SearchField, values: &[String], want: &str) -> bool {
    if want.is_empty() {
        return !values.is_empty();
    }
    match f {
        SearchField::Rating => {
            let k = values.first().and_then(|v| crate::metawrite::parse_rating(v)).unwrap_or(0);
            match want.strip_suffix('+') {
                Some(n) => n.parse::<u32>().is_ok_and(|n| k >= n),
                None => want.parse::<u32>().is_ok_and(|n| k == n),
            }
        }
        SearchField::Ext => values.iter().any(|v| v == want.trim_start_matches('.')),
        _ => values.iter().any(|v| v.contains(want)),
    }
}

/// The breadcrumb trail: "This PC", then every ancestor from the drive root down to the place. A collection
/// is a trail of its own.
pub fn crumbs(place: &Place) -> Vec<Place> {
    if let Place::Collection(_) = place {
        return vec![place.clone()];
    }
    if let Place::Search(root, _) = place {
        let mut out = crumbs(root);
        out.push(place.clone());
        return out;
    }
    let mut out = vec![Place::Computer];
    match place {
        Place::RecycleBin => out.push(Place::RecycleBin),
        Place::Shell(chain) => out.extend((1..=chain.len()).map(|n| Place::Shell(chain[..n].to_vec()))),
        _ => {}
    }
    if let Place::Folder(p) = place {
        if is_server(p) {
            out.push(place.clone());
            return out;
        }
        let mut chain: Vec<PathBuf> = p.ancestors().map(Path::to_path_buf).filter(|a| !a.as_os_str().is_empty()).collect();
        // On a network share: its computer before the share.
        if let Some(server) = unc_server(p) {
            chain.push(server);
        }
        chain.reverse();
        out.extend(chain.into_iter().map(Place::Folder));
    }
    out
}

/// What the breadcrumbs' text box says for `place`: a folder's path, else its name.
pub fn box_text(place: &Place) -> String {
    match place {
        Place::Folder(p) => {
            let s = p.to_string_lossy();
            let cut = s.trim_end_matches('\\');
            // (A drive keeps its backslash: `C:` alone is wherever a program last was on it.)
            if cut.ends_with(':') { format!("{cut}\\") } else { cut.to_string() }
        }
        other => other.name(),
    }
}

/// Which UTF-16 units of `box_text` each of `crumbs` is (None: it isn't in the path, as This PC).
pub fn box_parts(place: &Place, crumbs: &[Place]) -> Vec<Option<(usize, usize)>> {
    let text = box_text(place);
    let mut from = 0;
    crumbs
        .iter()
        .enumerate()
        .map(|(i, c)| match (place, c) {
            (Place::Folder(_), Place::Folder(p)) => {
                let s = p.to_string_lossy();
                let head = s.trim_end_matches('\\');
                if !text.starts_with(head) {
                    return None;
                }
                let end = head.encode_utf16().count();
                let part = (from, end);
                from = end + 1;
                (part.0 < part.1).then_some(part)
            }
            (Place::Folder(_), _) => None,
            _ => (i + 1 == crumbs.len()).then(|| (0, text.encode_utf16().count())),
        })
        .collect()
}

/// Every place listed, oldest first; Back and Forward walk it like a browser's.
#[derive(Default)]
pub struct History {
    places: Vec<Place>,
    at: Option<usize>,
}

impl History {
    /// A new place was listed: drops the Forward entries. Re-listing the current place is not a move.
    pub fn record(&mut self, place: &Place) {
        if let Some(i) = self.at {
            if self.places[i].same(place) {
                return;
            }
            self.places.truncate(i + 1);
        }
        self.places.push(place.clone());
        self.at = Some(self.places.len() - 1);
    }
    pub fn can_back(&self) -> bool {
        self.at.is_some_and(|i| i > 0)
    }
    pub fn can_forward(&self) -> bool {
        self.at.is_some_and(|i| i + 1 < self.places.len())
    }
    pub fn back(&mut self) -> Option<Place> {
        let i = self.at.filter(|&i| i > 0)? - 1;
        self.at = Some(i);
        Some(self.places[i].clone())
    }
    pub fn forward(&mut self) -> Option<Place> {
        let i = self.at.filter(|&i| i + 1 < self.places.len())? + 1;
        self.at = Some(i);
        Some(self.places[i].clone())
    }
    /// The whole trail, oldest first, and where in it we are (the History drop-down).
    pub fn entries(&self) -> (&[Place], Option<usize>) {
        (&self.places, self.at)
    }
    /// Jumps to entry `i` (a pick in the History drop-down).
    pub fn jump(&mut self, i: usize) -> Option<Place> {
        let p = self.places.get(i)?.clone();
        self.at = Some(i);
        Some(p)
    }
    /// A place was renamed or moved: entries at or under `from` follow it.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        for p in &mut self.places {
            p.moved(from, to);
        }
    }
}

/// Renames done together, in an order in which each can be followed on its own: one whose new name is another's old
/// one (names shifting along) comes after that other, and names going round in a circle go through one nothing has.
pub fn in_order(pairs: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    let by_old: HashMap<String, usize> = pairs.iter().enumerate().map(|(i, (f, _))| (norm(f), i)).collect();
    let mut seen = vec![false; pairs.len()];
    let mut out = Vec::with_capacity(pairs.len());
    for first in 0..pairs.len() {
        if seen[first] {
            continue;
        }
        seen[first] = true;
        let mut chain = vec![first];
        let mut circle = false;
        while let Some(&next) = by_old.get(&norm(&pairs[*chain.last().unwrap()].1)) {
            if seen[next] {
                circle = next == first && chain.len() > 1;
                break;
            }
            seen[next] = true;
            chain.push(next);
        }
        if circle {
            let (from, to) = &pairs[first];
            let aside = from.with_file_name(".looker-rename-aside");
            out.push((from.clone(), aside.clone()));
            out.extend(chain[1..].iter().rev().map(|&i| pairs[i].clone()));
            out.push((aside, to.clone()));
        } else {
            out.extend(chain.iter().rev().map(|&i| pairs[i].clone()));
        }
    }
    out
}

/// `p` with its `from` prefix swapped for `to`, when `p` is `from` or under it.
pub fn rebase(p: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    if !within(p, from) {
        return None;
    }
    let rest = &p.to_string_lossy()[from.to_string_lossy().trim_end_matches(['\\', '/']).len()..];
    Some(PathBuf::from(format!("{}{}", to.to_string_lossy().trim_end_matches(['\\', '/']), rest)))
}

/// A free name for `name` in `folder`: `name`, else "name (2).ext", "name (3).ext"…
pub fn free_name(folder: &Path, name: &str) -> PathBuf {
    let first = folder.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) if !s.is_empty() => (s.to_string_lossy().into_owned(), format!(".{}", e.to_string_lossy())),
        _ => (name.to_string(), String::new()),
    };
    (2..10_000).map(|n| folder.join(format!("{stem} ({n}){ext}"))).find(|c| std::fs::symlink_metadata(c).is_err()).unwrap_or(first)
}

// --- Disk ----------------------------------------------------------------------------------------------

pub(crate) fn row_for(path: PathBuf, md: &std::fs::Metadata) -> Row {
    row_from(path, is_folder(md), md.file_attributes(), if is_folder(md) { 0 } else { md.len() }, md.last_write_time(), md.creation_time())
}

/// A row from what's known of a file without opening it (a listing's metadata).
pub(crate) fn row_from(path: PathBuf, dir: bool, attrs: u32, size: u64, stamp: u64, created: u64) -> Row {
    let cloud = attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0;
    let name = folder_name(&path);
    let kind = if dir {
        Kind::Folder
    } else if is_supported(&path) {
        Kind::Image
    } else {
        Kind::Other
    };
    Row {
        name_h: crate::order::folded(&name),
        name,
        kind,
        stamp,
        created,
        size: if dir { 0 } else { size },
        cloud,
        custom_icon: dir && attrs & FILE_ATTRIBUTE_READONLY != 0 && !cloud,
        hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
        shell: None,
        dir_size: None,
        depth: 0,
        path,
    }
}

/// Lists a place, sorted. A folder that can't be read lists as empty; a collection lists the `tagged` paths
/// that still exist.
/// A place's rows, sorted. `deep` (Include subfolders) adds the files of every folder under a folder, its
/// own subfolders still listed but theirs not; links (junctions) aren't followed, and it stops at
/// [`DEEP_CAP`] rows.
pub fn list(place: &Place, sort: Sort, group: Group, tagged: &[PathBuf], deep: bool) -> Vec<Row> {
    list_checked(place, sort, group, tagged, deep).0
}

/// `list`, and why the folder couldn't be read when it couldn't (offline, no permission, gone), as a sentence.
pub fn list_checked(place: &Place, sort: Sort, group: Group, tagged: &[PathBuf], deep: bool) -> (Vec<Row>, Option<String>) {
    let t = std::time::Instant::now();
    let mut error = None;
    let mut rows = match place {
        Place::Computer => {
            let mut d = drives();
            d.extend(crate::shellplace::devices());
            d
        }
        Place::Folder(dir) => list_folder(dir, deep, &mut error),
        Place::RecycleBin => crate::shellplace::recycle_bin(&mut error),
        Place::Shell(chain) => chain.last().map_or_else(Vec::new, |(p, _)| crate::shellplace::list(p, &mut error)),
        // Streamed in by `search.rs` once the (empty) list is up.
        Place::Search(..) => Vec::new(),
        Place::Collection(_) => tagged.iter().filter_map(|p| std::fs::metadata(p).ok().map(|md| row_for(p.clone(), &md))).collect(),
    };
    let read = t.elapsed();
    sort_rows(&mut rows, sort, group);
    crate::trace::perf(format!("list {}: {} rows, read {:.1} ms, sort {:.1} ms", place.name(), rows.len(), read.as_secs_f64() * 1e3, (t.elapsed() - read).as_secs_f64() * 1e3));
    (rows, error)
}

/// A file in the Recycle Bin: looked at, but not edited or renamed there, and Delete is for good.
pub fn is_recycled(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Why a folder couldn't be read, for the list's empty space.
pub fn read_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        // Access denied, a wrong or expired password, an unknown user, a locked account: on a share, worth
        // signing in (the list offers Windows' credential prompt, `sign_in`).
        Some(5 | 86 | 1244 | 1326 | 1327 | 1330 | 1331 | 1907 | 1909 | 2202) if SIGNING_IN.with(|s| s.get()) => {
            SIGN_IN_ERROR.into()
        }
        Some(2 | 3) => "This folder isn't there any more".into(),
        Some(5) => "You don't have permission to open this folder".into(),
        Some(21) => "This drive isn't ready".into(),
        // Bad net path or name, network unreachable or gone, no such device on the network.
        Some(51 | 53 | 59 | 64 | 67 | 1203 | 1231 | 1232) => "Can't reach this network location".into(),
        _ => {
            let s = e.to_string();
            s.split(" (os error").next().unwrap_or(&s).trim().trim_end_matches('.').to_string()
        }
    }
}

/// The list's message for a share that wants a user name and password; a "Sign in…" button goes under it.
pub const SIGN_IN_ERROR: &str = "This network location wants you to sign in";

thread_local! {
    /// Set while a network place is being read: its credential errors read as `SIGN_IN_ERROR`.
    static SIGNING_IN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Why the last `wnet_enum` on this thread failed (a Win32 error; 0 when it didn't).
    static ENUM_ERROR: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The share a network path is on (`\\server\share`, or what a mapped drive letter points at), for signing in.
pub fn share_root(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("\\\\") {
        if rest.starts_with(['?', '.']) {
            return None;
        }
        let mut parts = rest.split(['\\', '/']).filter(|x| !x.is_empty());
        let server = parts.next()?;
        // A computer itself: signing in to it goes through its IPC$ share, as Explorer does.
        let share = parts.next().unwrap_or("IPC$");
        return Some(format!("\\\\{server}\\{share}"));
    }
    let letter = s.chars().next().filter(|c| c.is_ascii_alphabetic() && s[1..].starts_with(':'))?;
    let root = HSTRING::from(format!("{letter}:\\"));
    (unsafe { GetDriveTypeW(&root) } == DRIVE_REMOTE).then(|| mapped_to(letter)).flatten()
}

/// Windows' credential prompt for `share` (`WNetAddConnection3`, interactive), owned by `owner`; blocks until
/// it's answered, so never on the UI thread. Ok(false) when the user cancelled.
pub fn sign_in(owner: isize, share: &str) -> Result<bool, String> {
    use windows::Win32::NetworkManagement::WNet::{CONNECT_INTERACTIVE, CONNECT_PROMPT, NETRESOURCEW, RESOURCETYPE_DISK, WNetAddConnection3W};
    let mut remote: Vec<u16> = share.encode_utf16().chain(Some(0)).collect();
    let res = NETRESOURCEW { dwType: RESOURCETYPE_DISK, lpRemoteName: windows::core::PWSTR(remote.as_mut_ptr()), ..Default::default() };
    let r = unsafe { WNetAddConnection3W(Some(windows::Win32::Foundation::HWND(owner as _)), &res, None, None, CONNECT_INTERACTIVE | CONNECT_PROMPT) };
    match r.0 {
        0 => Ok(true),
        1223 => Ok(false), // ERROR_CANCELLED
        code => Err(read_error(&std::io::Error::from_raw_os_error(code as i32))),
    }
}

pub const DEEP_CAP: usize = 100_000;

fn list_folder(dir: &Path, deep: bool, error: &mut Option<String>) -> Vec<Row> {
    SIGNING_IN.with(|s| s.set(share_root(dir).is_some()));
    if is_server(dir) {
        ENUM_ERROR.with(|e| e.set(0));
        let shares = server_shares(dir);
        let code = ENUM_ERROR.with(|e| e.get());
        if shares.is_empty() && code != 0 {
            *error = Some(read_error(&std::io::Error::from_raw_os_error(code as i32)));
        }
        return shares.into_iter().map(share_row).collect();
    }
    let mut rows = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), true)];
    while let Some((d, top)) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) => {
                if top {
                    *error = Some(read_error(&e));
                }
                continue;
            }
        };
        for e in rd {
            let e = match e {
                Ok(e) => e,
                // The drive or share went while it was being read: what's here isn't all of it.
                Err(why) => {
                    if top {
                        *error = Some(format!("Some files are missing: {}", read_error(&why)));
                    }
                    break;
                }
            };
            let Ok(md) = e.metadata() else { continue };
            let attrs = md.file_attributes();
            if left_out(attrs) {
                continue;
            }
            if is_folder(&md) {
                // Not through links (they can loop); cloud folders are reparse points too, but not links.
                if deep && !e.file_type().is_ok_and(|t| t.is_symlink()) {
                    stack.push((e.path(), false));
                }
                if !top {
                    continue;
                }
            }
            rows.push(row_for(e.path(), &md));
            if deep && rows.len() >= DEEP_CAP {
                *error = Some("Only the first 100,000 items are shown".into());
                return rows;
            }
        }
    }
    rows
}

// --- Folders opened in the list (Details' arrows) --------------------------------------------------------

/// Folders open inside each other stop here (a row's `depth` is a byte).
const TREE_DEEPEST: u8 = 200;

/// `rows` with what's in every folder of `open` (`norm` keys) right after it, one `depth` further in, each folder's
/// own rows sorted as the list's. Reads the disk.
pub fn with_open(rows: Vec<Row>, open: &HashSet<String>, sort: Sort, group: Group) -> Vec<Row> {
    fn add(rows: Vec<Row>, depth: u8, open: &HashSet<String>, sort: Sort, group: Group, out: &mut Vec<Row>) {
        for mut r in rows {
            r.depth = depth;
            let inside = (depth < TREE_DEEPEST && r.kind == Kind::Folder && with_norm(&r.path, |k| open.contains(k))).then(|| r.path.clone());
            out.push(r);
            if let Some(dir) = inside {
                let mut kids = list_folder(&dir, false, &mut None);
                sort_rows(&mut kids, sort, group);
                add(kids, depth + 1, open, sort, group, out);
            }
        }
    }
    if open.is_empty() {
        return rows;
    }
    let mut out = Vec::with_capacity(rows.len());
    add(rows, 0, open, sort, group, &mut out);
    out
}

/// The end of what's under row `at` (the first row after it that isn't inside it).
pub fn under_end(rows: &[Row], at: usize) -> usize {
    let d = rows[at].depth;
    at + 1 + rows[at + 1..].iter().take_while(|r| r.depth > d).count()
}

/// `sort` on each folder's own rows, what's under an open folder moving with it.
pub fn sort_nested(rows: &mut Vec<Row>, sort: &mut dyn FnMut(&mut Vec<Row>)) {
    fn level(rows: Vec<Row>, sort: &mut dyn FnMut(&mut Vec<Row>), out: &mut Vec<Row>) {
        let Some(depth) = rows.first().map(|r| r.depth) else { return };
        let mut heads: Vec<Row> = Vec::new();
        let mut under: HashMap<PathBuf, Vec<Row>> = HashMap::new();
        let mut kids: Vec<Row> = Vec::new();
        for r in rows {
            if r.depth <= depth {
                if let Some(h) = heads.last().filter(|_| !kids.is_empty()) {
                    under.insert(h.path.clone(), std::mem::take(&mut kids));
                }
                heads.push(r);
            } else {
                kids.push(r);
            }
        }
        if let Some(h) = heads.last().filter(|_| !kids.is_empty()) {
            under.insert(h.path.clone(), kids);
        }
        sort(&mut heads);
        for h in heads {
            let kids = under.remove(&h.path);
            out.push(h);
            if let Some(kids) = kids {
                level(kids, sort, out);
            }
        }
    }
    if rows.iter().all(|r| r.depth == 0) {
        sort(rows);
        return;
    }
    let mut out = Vec::with_capacity(rows.len());
    level(std::mem::take(rows), sort, &mut out);
    *rows = out;
}

/// How far in each row of `view` (indexes into `rows`, in order) is drawn: under the open folders that show too, so
/// a filter that hides a folder doesn't leave its files hanging out to the right. Empty when nothing is nested.
pub fn shown_depths(rows: &[Row], view: &[usize]) -> Vec<u8> {
    if rows.iter().all(|r| r.depth == 0) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(view.len());
    let mut next = view.iter().copied().peekable();
    // The open folders the row is in: each one's depth, and how far in what's under it is drawn.
    let mut above: Vec<(u8, u8)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        while above.last().is_some_and(|a| a.0 >= r.depth) {
            above.pop();
        }
        let at = above.last().map_or(0, |a| a.1);
        let shows = next.next_if_eq(&i).is_some();
        if shows {
            out.push(at);
        }
        if r.is_folder() {
            above.push((r.depth, at + shows as u8));
        }
    }
    out
}

/// `paths` without what's inside another of them: a folder picked with its own files is moved, copied or deleted
/// once, whole.
pub fn outermost(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if paths.len() < 2 {
        return paths;
    }
    let all: HashSet<String> = paths.iter().map(|p| norm(p)).collect();
    paths.into_iter().filter(|p| !p.ancestors().skip(1).any(|a| with_norm(a, |k| all.contains(k)))).collect()
}

/// A drive itself (`D:\`), or a computer's share: not something to move, rename or delete.
pub fn is_root(p: &Path) -> bool {
    p.parent().is_none() && !p.to_string_lossy().starts_with("::")
}

/// A computer's share as a folder row (nothing read from it: it may be slow or need signing in to).
fn share_row(path: PathBuf) -> Row {
    let name = folder_name(&path);
    Row { name_h: crate::order::folded(&name), name, path, kind: Kind::Folder, stamp: 0, created: 0, size: 0, cloud: false, custom_icon: false, hidden: false, shell: None, dir_size: None, depth: 0 }
}

/// A folder's visible subfolders, in natural order (a tree's children, a crumb's menu); a computer's shares.
pub fn subfolders(dir: &Path) -> Vec<PathBuf> {
    if is_server(dir) {
        return server_shares(dir);
    }
    let mut out: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| is_folder(&m) && !left_out(m.file_attributes())))
            .map(|e| e.path())
            .collect(),
        Err(_) => Vec::new(),
    };
    sort_by_name(&mut out);
    out
}

/// A folder's visible subfolders, then the files Looker can open, each in natural order (the crumb popup).
pub fn entries(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if is_server(dir) {
        return (server_shares(dir), Vec::new());
    }
    let (mut folders, mut files) = (Vec::new(), Vec::new());
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if left_out(md.file_attributes()) {
                continue;
            }
            let p = e.path();
            if is_folder(&md) {
                folders.push(p);
            } else if is_supported(&p) {
                files.push(p);
            }
        }
    }
    sort_by_name(&mut folders);
    sort_by_name(&mut files);
    (folders, files)
}

/// The popup's typed text split into the folder to list (up to and with the last separator) and what's
/// typed after it, which filters that folder's entries.
pub fn split_typed(text: &str) -> (String, String) {
    match text.rfind(['\\', '/']) {
        Some(i) => (text[..=i].to_string(), text[i + 1..].to_string()),
        None => (String::new(), text.to_string()),
    }
}

/// "Local Disk (C:)" and friends, by letter. Not-ready drives (an empty card reader) keep the generic label.
pub fn drives() -> Vec<Row> {
    drives_labelled(true)
}

/// The drives; `labels` false skips asking each volume (an optical drive spinning up, a sleeping disk) and
/// names them "Local Disk (C:)" and so on.
pub fn drives_labelled(labels: bool) -> Vec<Row> {
    let mask = unsafe { GetLogicalDrives() };
    let mut rows = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let root_h = HSTRING::from(root.as_str());
        let kind = unsafe { GetDriveTypeW(&root_h) };
        if kind == DRIVE_REMOTE {
            // Explorer's "share (\\server) (Z:)", from the mapping (asking the volume could hang on a host
            // that's gone).
            let name = match mapped_to(letter) {
                Some(unc) => match unc.trim_start_matches('\\').split_once('\\') {
                    Some((server, share)) => format!("{share} (\\\\{server}) ({letter}:)"),
                    None => format!("{unc} ({letter}:)"),
                },
                None => format!("Network Drive ({letter}:)"),
            };
            rows.push(Row { name_h: crate::order::folded(&name), name, path: PathBuf::from(root), kind: Kind::Drive, stamp: 0, created: 0, size: 0, cloud: false, custom_icon: false, hidden: false, shell: None, dir_size: None, depth: 0 });
            continue;
        }
        let mut label = [0u16; 261];
        let ok = labels && unsafe { GetVolumeInformationW(&root_h, Some(&mut label), None, None, None, None).is_ok() };
        let label = if ok { String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]) } else { String::new() };
        let label = if label.is_empty() { if kind == DRIVE_REMOVABLE { "Removable Disk".into() } else { "Local Disk".into() } } else { label };
        let name = format!("{label} ({letter}:)");
        rows.push(Row { name_h: crate::order::folded(&name), name, path: PathBuf::from(root), kind: Kind::Drive, stamp: 0, created: 0, size: 0, cloud: false, custom_icon: false, hidden: false, shell: None, dir_size: None, depth: 0 });
    }
    rows
}

/// The roots of the drives that keep a Recycle Bin of their own: fixed and removable disks, never a network
/// drive (asking whether its `$Recycle.Bin` exists could hang the UI thread on a host that's gone) or an optical one.
pub fn recycle_roots() -> Vec<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i as u8) as char))
        .filter(|root| matches!(unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) }, DRIVE_FIXED | DRIVE_REMOVABLE))
        .map(PathBuf::from)
        .collect()
}

/// The share drive `root` ("Z:\") is; None for any other drive. Asks the mapping, not the server.
pub fn share_of(root: &Path) -> Option<String> {
    let letter = root.to_string_lossy().chars().next()?;
    (unsafe { GetDriveTypeW(&HSTRING::from(root.as_os_str())) } == DRIVE_REMOTE).then(|| mapped_to(letter)).flatten()
}

/// The share a drive letter is mapped to (`\\server\share`).
fn mapped_to(letter: char) -> Option<String> {
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let r = unsafe { WNetGetConnectionW(&HSTRING::from(format!("{letter}:")), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
    (r == windows::Win32::Foundation::NO_ERROR).then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])).filter(|s| !s.is_empty())
}

/// The user's own folders for the sidebar's Places: name, path, glyph.
pub fn known_places() -> Vec<(String, PathBuf, u16)> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let mut out = Vec::new();
    for (name, id, glyph) in [
        ("Desktop", FOLDERID_Desktop, 0xE7F4u16),
        ("Downloads", FOLDERID_Downloads, 0xE896),
        ("Documents", FOLDERID_Documents, 0xE8A5),
        ("Pictures", FOLDERID_Pictures, 0xE91B),
        ("Videos", FOLDERID_Videos, 0xE714),
    ] {
        unsafe {
            if let Ok(p) = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None) {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
                if !s.is_empty() {
                    out.push((name.to_string(), PathBuf::from(s), glyph));
                }
            }
        }
    }
    out
}

/// The sidebar's places as the first window needs them: the drives, the known folders and the cloud folders.
pub struct PlacesFound {
    pub drives: Vec<Row>,
    pub known: Vec<(String, PathBuf, u16)>,
    pub cloud: Vec<CloudPlace>,
}

static PREFETCH: std::sync::Mutex<(bool, Option<PlacesFound>)> = std::sync::Mutex::new((false, None));
static PREFETCHED: std::sync::Condvar = std::sync::Condvar::new();

/// Reads the sidebar's places on a thread from the start of `main`, while the window and its device are made (the
/// first explorer frame spent ~7 ms on the cloud folders' names and waited on the drives).
pub fn prefetch_places() {
    PREFETCH.lock().unwrap_or_else(|e| e.into_inner()).0 = true;
    let spawned = std::thread::Builder::new().name("places".into()).spawn(|| {
        let found = PlacesFound { drives: drives(), known: known_places(), cloud: cloud_places() };
        PREFETCH.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(found);
        PREFETCHED.notify_all();
    });
    if spawned.is_err() {
        PREFETCH.lock().unwrap_or_else(|e| e.into_inner()).0 = false;
    }
}

/// What `prefetch_places` found, once (waiting up to `wait` for it); None when it wasn't started or ran late.
pub fn take_prefetched(wait: std::time::Duration) -> Option<PlacesFound> {
    let until = std::time::Instant::now() + wait;
    let mut p = PREFETCH.lock().unwrap_or_else(|e| e.into_inner());
    while p.0 && p.1.is_none() {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        p = PREFETCHED.wait_timeout(p, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    p.0 = false;
    p.1.take()
}

/// A cloud folder Explorer pins at the top of its sidebar (Dropbox, iCloud Drive, OneDrive, Google Drive, …).
#[derive(Clone, Debug)]
pub struct CloudPlace {
    pub name: String,
    pub path: PathBuf,
    /// Its shell entry, `::{CLSID}`: Windows' icon for it (the app's logo) comes from this.
    pub shell: String,
}

/// The cloud folders, as Explorer finds them: each sync app registers a shell folder under the desktop
/// namespace, pinned to the navigation pane, pointing at its real folder (`TargetFolderPath`, or a known folder
/// as OneDrive's). Those whose folder exists, in Explorer's order (its sort index, then name).
pub fn cloud_places() -> Vec<CloudPlace> {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW};
    use windows::core::PWSTR;
    const NAMESPACE: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
    let mut clsids = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(NAMESPACE), Some(0), KEY_READ, &mut key).is_err() {
            return Vec::new();
        }
        for i in 0.. {
            let mut buf = [0u16; 128];
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            clsids.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    let mut out: Vec<(u32, CloudPlace)> = Vec::new();
    for c in clsids {
        let class = format!(r"Software\Classes\CLSID\{c}");
        if reg_dword(&class, "System.IsPinnedToNameSpaceTree") != Some(1) {
            continue;
        }
        let bag = format!(r"{class}\Instance\InitPropertyBag");
        let path = reg_string(&bag, "TargetFolderPath").filter(|s| !s.is_empty()).map(PathBuf::from).or_else(|| known_folder(&reg_string(&bag, "TargetKnownFolder")?));
        let Some(path) = path.filter(|p| p.is_dir()) else { continue };
        let name = reg_string(&class, "")
            .map(|n| indirect(&n))
            .filter(|n| !n.is_empty())
            .or_else(|| reg_string(&format!(r"{NAMESPACE}\{c}"), ""))
            .unwrap_or_else(|| folder_name(&path));
        if out.iter().any(|(_, o)| same_path(&o.path, &path)) {
            continue;
        }
        let sort = reg_dword(&class, "SortOrderIndex").unwrap_or(u32::MAX);
        out.push((sort, CloudPlace { name, path, shell: format!("::{c}") }));
    }
    crate::order::sort_by(&mut out, |a, b| a.0.cmp(&b.0).then_with(|| natural(&a.1.name, &b.1.name)));
    out.into_iter().map(|(_, c)| c).collect()
}

/// A per-user registry string (environment variables expanded); `value` "" is the key's default.
fn reg_string(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &key, &value, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
        size = (buf.len() * 2) as u32;
        RegGetValueW(HKEY_CURRENT_USER, &key, &value, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)).ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]))
    }
}

fn reg_dword(key: &str, value: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v = 0u32;
    let mut size = 4u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(value), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut size)) }.ok().ok()?;
    Some(v)
}

/// A known folder's path, by its GUID in text (`{a52bba46-…}`).
fn known_folder(guid: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSIDFromString, CoTaskMemFree};
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let id = CLSIDFromString(&HSTRING::from(guid)).ok()?;
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

/// A name that may be a resource reference (`@C:\…\app.dll,-101`), resolved; any other text as it is.
fn indirect(s: &str) -> String {
    if !s.starts_with('@') {
        return s.to_string();
    }
    let mut buf = [0u16; 260];
    match unsafe { windows::Win32::UI::Shell::SHLoadIndirectString(&HSTRING::from(s), &mut buf, None) } {
        Ok(()) => String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]),
        Err(_) => String::new(),
    }
}

// --- Network ----------------------------------------------------------------------------------------

/// `\\server` alone (a computer on the network, no share): listed by its shares, not read as a folder.
pub fn is_server(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let s = s.trim_end_matches(['\\', '/']);
    s.strip_prefix("\\\\").is_some_and(|rest| !rest.is_empty() && !rest.contains(['\\', '/']) && !rest.starts_with(['?', '.']))
}

/// A path on another computer: a UNC path (`\\server\share`, `\\?\UNC\…`) or a mapped network drive. Asking such a
/// path anything on the UI thread can hang for as long as the host takes to time out.
pub fn on_network(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("\\\\") {
        return !rest.starts_with(['?', '.']) || rest.get(2..6).is_some_and(|u| u.eq_ignore_ascii_case("UNC\\"));
    }
    let b = s.as_bytes();
    b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() && unsafe { GetDriveTypeW(&HSTRING::from(format!("{}:\\", b[0] as char))) } == DRIVE_REMOTE
}

/// The computer a UNC path is on (`\\server` of `\\server\share\…`), when it's below that computer.
pub fn unc_server(p: &Path) -> Option<PathBuf> {
    let s = p.to_string_lossy();
    let rest = s.strip_prefix("\\\\")?;
    if rest.starts_with(['?', '.']) {
        return None;
    }
    let (server, share) = rest.split_once(['\\', '/'])?;
    (!server.is_empty() && !share.trim_matches(['\\', '/']).is_empty()).then(|| PathBuf::from(format!("\\\\{server}")))
}

/// A computer's shared folders (`\\server\share`), as Explorer lists them: the disk shares, not the admin
/// ones (`C$`). Empty when it can't be reached. Slow on an unreachable host: never on the UI thread.
pub fn server_shares(server: &Path) -> Vec<PathBuf> {
    use windows::Win32::NetworkManagement::WNet::{NETRESOURCEW, RESOURCE_GLOBALNET, RESOURCETYPE_DISK, WNET_OPEN_ENUM_USAGE};
    let name = server.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
    let mut remote: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let res = NETRESOURCEW { dwScope: RESOURCE_GLOBALNET, dwType: RESOURCETYPE_DISK, lpRemoteName: windows::core::PWSTR(remote.as_mut_ptr()), ..Default::default() };
    let mut out: Vec<PathBuf> = wnet_enum(RESOURCE_GLOBALNET, WNET_OPEN_ENUM_USAGE(0), Some(&res))
        .into_iter()
        .filter(|r| !r.ends_with('$'))
        .map(PathBuf::from)
        .collect();
    sort_by_name(&mut out);
    out.dedup_by(|a, b| same_path(a, b));
    out
}

/// The remote names a WNet enumeration returns.
fn wnet_enum(scope: windows::Win32::NetworkManagement::WNet::NET_RESOURCE_SCOPE, usage: windows::Win32::NetworkManagement::WNet::WNET_OPEN_ENUM_USAGE, under: Option<&windows::Win32::NetworkManagement::WNet::NETRESOURCEW>) -> Vec<String> {
    use windows::Win32::Foundation::{ERROR_MORE_DATA, NO_ERROR};
    use windows::Win32::NetworkManagement::WNet::{NETRESOURCEW, RESOURCETYPE_DISK, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW};
    let mut out = Vec::new();
    unsafe {
        let mut h = HANDLE::default();
        let r = WNetOpenEnumW(scope, RESOURCETYPE_DISK, usage, under.map(|r| r as *const NETRESOURCEW), &mut h);
        if r != NO_ERROR {
            ENUM_ERROR.with(|e| e.set(r.0));
            return out;
        }
        // 16 KB, as the docs suggest; u64s keep the NETRESOURCEW array aligned.
        let mut buf = vec![0u64; 2048];
        loop {
            let mut count = u32::MAX;
            let mut size = (buf.len() * 8) as u32;
            let r = WNetEnumResourceW(h, &mut count, buf.as_mut_ptr() as _, &mut size);
            if r == ERROR_MORE_DATA {
                buf = vec![0u64; size as usize / 8 + 1];
                continue;
            }
            if r != NO_ERROR {
                if r.0 != 259 {
                    // Not ERROR_NO_MORE_ITEMS: it stopped for a reason.
                    ENUM_ERROR.with(|e| e.set(r.0));
                }
                break;
            }
            let items = std::slice::from_raw_parts(buf.as_ptr() as *const NETRESOURCEW, count as usize);
            for it in items {
                if !it.lpRemoteName.is_null() {
                    if let Ok(s) = it.lpRemoteName.to_string() {
                        out.push(s);
                    }
                }
            }
        }
        let _ = WNetCloseEnum(h);
    }
    out
}

/// The computers Explorer's Network folder finds (Windows' own discovery: WSD, NetBIOS), `\\NAME` each,
/// handed to `found` one by one as the enumeration turns them up. Takes seconds (~14 here): never on the UI
/// thread. COM must be up on the calling thread.
pub fn shell_computers(mut found: impl FnMut(PathBuf)) {
    use windows::Win32::UI::Shell::{BHID_EnumItems, FOLDERID_NetworkFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN_DESKTOPABSOLUTEPARSING};
    unsafe {
        let Ok(net) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None) else { return };
        let Ok(en) = net.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return };
        loop {
            let mut got = [None];
            let mut n = 0u32;
            if en.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(item) = got[0].take() else { break };
            if let Ok(p) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
                // Computers parse as \\NAME; media servers and devices as ::{…} (not folders).
                if is_server(Path::new(&s)) {
                    found(PathBuf::from(s));
                }
            }
        }
    }
}

/// The computers the old browser service lists (the workgroup's), `\\NAME` each. Takes seconds.
pub fn browser_computers() -> Vec<PathBuf> {
    use windows::Win32::NetworkManagement::WNet::{RESOURCE_CONTEXT, WNET_OPEN_ENUM_USAGE};
    wnet_enum(RESOURCE_CONTEXT, WNET_OPEN_ENUM_USAGE(0), None).into_iter().map(PathBuf::from).filter(|p| is_server(p)).collect()
}

/// Adds computers to a sorted list, by name, once each.
pub fn merge_computers(list: &mut Vec<PathBuf>, more: Vec<PathBuf>) {
    list.extend(more);
    crate::order::sort_by(list, |a, b| natural(&a.to_string_lossy().to_lowercase(), &b.to_string_lossy().to_lowercase()));
    list.dedup_by(|a, b| same_path(a, b));
}

/// Of `drives`, those mapped to network shares (Explorer's "Network locations").
pub fn network_drives_of(drives: &[Row]) -> Vec<Row> {
    drives.iter().filter(|d| d.kind == Kind::Drive && unsafe { GetDriveTypeW(&HSTRING::from(d.path.as_os_str())) } == DRIVE_REMOTE).cloned().collect()
}

/// An image's pixel size from its header (WIC reads only that), for the Dimensions column. COM must be up
/// on the calling thread.
pub fn dimensions(f: &windows::Win32::Graphics::Imaging::IWICImagingFactory, path: &Path) -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnDemand;
    use windows::Win32::Foundation::GENERIC_READ;
    unsafe {
        let d = f.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = d.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// Posts `msg` whenever anything in one folder changes: files
/// or folders appearing, vanishing, renamed, rewritten. Not recursive. Stops when dropped.
pub struct Watcher {
    /// The folders `start_tree` reports changes in (`norm` keys): the list's own and those open in it.
    pub scope: Option<Arc<Mutex<HashSet<String>>>>,
    stop: HANDLE,
    thread: Option<std::thread::JoinHandle<()>>,
}

unsafe impl Send for Watcher {}

impl Watcher {
    /// Watches `folder` (and everything under it with `subtree`), posting `msg` on each change.
    pub fn start(folder: &Path, hwnd: HWND, msg: u32, subtree: bool) -> Option<Watcher> {
        Self::start_many(std::slice::from_ref(&folder.to_path_buf()), hwnd, msg, subtree)
    }

    /// Watches every one of `folders` that can be watched (the Recycle Bin's: each drive's `$Recycle.Bin`), one
    /// thread for all. None when none can.
    pub fn start_many(folders: &[PathBuf], hwnd: HWND, msg: u32, subtree: bool) -> Option<Watcher> {
        Self::start_tagged(folders, hwnd, msg, subtree, 0)
    }

    /// The same, `tag` posted as the message's wparam (the explorer pane it's for: app/panes.rs).
    pub fn start_tagged(folders: &[PathBuf], hwnd: HWND, msg: u32, subtree: bool, tag: usize) -> Option<Watcher> {
        let filter = FILE_NOTIFY_CHANGE(
            FILE_NOTIFY_CHANGE_FILE_NAME.0 | FILE_NOTIFY_CHANGE_DIR_NAME.0 | FILE_NOTIFY_CHANGE_LAST_WRITE.0 | FILE_NOTIFY_CHANGE_SIZE.0,
        );
        let changes: Vec<isize> = folders
            .iter()
            .filter_map(|f| unsafe { FindFirstChangeNotificationW(&HSTRING::from(f.as_os_str()), subtree, filter).ok() })
            .map(|h| h.0 as isize)
            .take(63) // WaitForMultipleObjects' limit, with the stop event
            .collect();
        if changes.is_empty() {
            return None;
        }
        let close = |changes: &[isize]| {
            for c in changes {
                unsafe {
                    let _ = FindCloseChangeNotification(HANDLE(*c as _));
                }
            }
        };
        let Ok(stop) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            close(&changes);
            return None;
        };
        let (stop_raw, hwnd_raw) = (stop.0 as isize, hwnd.0 as isize);
        let thread = std::thread::Builder::new()
            .name("watch".into())
            .spawn(move || unsafe {
                let mut handles: Vec<HANDLE> = changes.iter().map(|c| HANDLE(*c as _)).collect();
                handles.push(HANDLE(stop_raw as _));
                let n = changes.len() as u32;
                loop {
                    let r = WaitForMultipleObjects(&handles, false, INFINITE).0;
                    let i = r.wrapping_sub(WAIT_OBJECT_0.0);
                    if i >= n {
                        break; // stop, or an error
                    }
                    let _ = PostMessageW(Some(HWND(hwnd_raw as _)), msg, WPARAM(tag), LPARAM(0));
                    if FindNextChangeNotification(handles[i as usize]).is_err() {
                        break;
                    }
                }
                for h in &handles[..n as usize] {
                    let _ = FindCloseChangeNotification(*h);
                }
            })
            .ok()?;
        Some(Watcher { scope: None, stop, thread: Some(thread) })
    }

    /// Watches `root` for changes in the folders of `scope` (`root` itself, and folders under it that are open in
    /// the list), which can change while it runs. One handle on `root` for all of them: a handle on an open folder
    /// would stop Windows renaming or moving the folder it's in. None when `root` can't be watched so.
    pub fn start_tree(root: &Path, scope: HashSet<String>, hwnd: HWND, msg: u32, tag: usize) -> Option<Watcher> {
        // (A network share's notifications go up to 64 KB at a time.)
        const BUFFER: usize = 64 * 1024;
        let dir = unsafe {
            CreateFileW(
                &HSTRING::from(root.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;
        let event = || unsafe { CreateEventW(None, true, false, PCWSTR::null()) };
        let (Ok(stop), Ok(ready)) = (event(), event()) else {
            unsafe {
                let _ = CloseHandle(dir);
            }
            return None;
        };
        let scope = Arc::new(Mutex::new(scope));
        let (root, seen) = (root.to_path_buf(), scope.clone());
        let (dir_raw, stop_raw, ready_raw, hwnd_raw) = (dir.0 as isize, stop.0 as isize, ready.0 as isize, hwnd.0 as isize);
        let thread = std::thread::Builder::new()
            .name("watch-tree".into())
            .spawn(move || unsafe {
                let (dir, stop, ready) = (HANDLE(dir_raw as _), HANDLE(stop_raw as _), HANDLE(ready_raw as _));
                let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
                // Written into until the read completes or is cancelled, so neither moves.
                let mut buf = vec![0u64; BUFFER / 8].into_boxed_slice();
                let mut ov = Box::new(OVERLAPPED { hEvent: ready, ..Default::default() });
                loop {
                    let _ = ResetEvent(ready);
                    if ReadDirectoryChangesW(dir, buf.as_mut_ptr() as *mut _, BUFFER as u32, true, what, None, Some(&mut *ov), None).is_err() {
                        break;
                    }
                    let mut got = 0u32;
                    if WaitForMultipleObjects(&[stop, ready], false, INFINITE).0 != WAIT_OBJECT_0.0 + 1 {
                        let _ = CancelIoEx(dir, Some(&*ov));
                        let _ = GetOverlappedResult(dir, &*ov, &mut got, true);
                        break;
                    }
                    if GetOverlappedResult(dir, &*ov, &mut got, false).is_err() {
                        break; // the folder went, or the drive did
                    }
                    // (Nothing in the buffer: more changed than fits in it.)
                    let hit = got == 0 || {
                        let open = seen.lock().unwrap_or_else(|e| e.into_inner());
                        changed_folders(&buf, got as usize).iter().any(|d| open.contains(&norm(&root.join(d))))
                    };
                    if hit {
                        let _ = PostMessageW(Some(HWND(hwnd_raw as _)), msg, WPARAM(tag), LPARAM(0));
                    }
                }
                let _ = CloseHandle(dir);
                let _ = CloseHandle(ready);
            })
            .ok()?;
        Some(Watcher { scope: Some(scope), stop, thread: Some(thread) })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(self.stop);
        }
    }
}

/// The folder of each path in a filled notification buffer (`FILE_NOTIFY_INFORMATION`s, relative to the folder
/// watched: "" for that folder itself), each once.
fn changed_folders(buf: &[u64], got: usize) -> Vec<String> {
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got.min(buf.len() * 8)) };
    let mut out: Vec<String> = Vec::new();
    let mut at = 0usize;
    while at + 12 <= bytes.len() {
        let next = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
        let Some(raw) = bytes.get(at + 12..at + 12 + len) else { break };
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let end = units.iter().rposition(|&c| c == b'\\' as u16).unwrap_or(0);
        let dir = String::from_utf16_lossy(&units[..end]);
        if !out.contains(&dir) {
            out.push(dir);
        }
        if next == 0 {
            break;
        }
        at += next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crumbs_find_their_part_of_the_path() {
        let parts = |p: &str| {
            let place = Place::Folder(p.into());
            let text: Vec<u16> = box_text(&place).encode_utf16().collect();
            box_parts(&place, &crumbs(&place)).into_iter().map(|r| r.map(|(a, b)| String::from_utf16(&text[a..b]).unwrap())).collect::<Vec<_>>()
        };
        let some = |v: &[&str]| std::iter::once(None).chain(v.iter().map(|s| Some(s.to_string()))).collect::<Vec<_>>();
        assert_eq!(parts(r"C:\Users\Zo\u{eb}\Pictures".replace(r"\u{eb}", "\u{eb}").as_str()), some(&["C:", "Users", "Zo\u{eb}", "Pictures"]));
        assert_eq!(parts(r"C:\"), some(&["C:"]));
        assert_eq!(box_text(&Place::Folder(r"C:\".into())), r"C:\");
        assert_eq!(parts(r"\\server\share\a"), some(&[r"\\server", "share", "a"]));
        assert_eq!(box_parts(&Place::Computer, &crumbs(&Place::Computer)), vec![Some((0, COMPUTER_NAME.len()))]);
    }

    /// Windows doesn't rename a folder with one inside it being watched, which is why `release_watchers` lets it go first.
    #[test]
    fn a_folder_is_renamed_once_its_inside_isnt_watched() {
        let d = std::env::temp_dir().join(format!("looker-watched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        let w = Watcher::start(&d.join("a").join("b"), HWND::default(), 0, false);
        assert!(w.is_some());
        drop(w);
        std::fs::rename(d.join("a"), d.join("c")).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_junction_is_a_folder_and_system_ones_show() {
        let d = std::env::temp_dir().join(format!("looker-junction-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("real").join("inside")).unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(d.join("link")).arg(d.join("real")).output().unwrap().status.success();
        std::fs::create_dir(d.join("sys")).unwrap();
        std::process::Command::new("attrib").arg("+s").arg(d.join("sys")).output().unwrap();
        let rows = list(&Place::Folder(d.clone()), Sort::default(), Group::FoldersFirst, &[], false);
        let folders: Vec<&str> = rows.iter().filter(|r| r.kind == Kind::Folder).map(|r| r.name.as_str()).collect();
        assert_eq!(folders.len(), if made { 3 } else { 2 }, "{folders:?}");
        assert!(folders.contains(&"sys"));
        let _ = std::fs::remove_dir(d.join("link"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn back_to_the_default_look() {
        let d = View::default();
        let mut v = d.clone();
        assert!(v.looks_like(&d) && v.same_widths(&d));
        // Wider columns alone don't make it another view.
        v.columns.last_mut().unwrap().1 += 40.0;
        assert!(v.looks_like(&d) && !v.same_widths(&d));
        v.layout = Layout::Tiles;
        assert!(!v.looks_like(&d));
        v.layout = d.layout;
        assert!(v.looks_like(&d));
        v.sort.descending = !v.sort.descending;
        assert!(!v.looks_like(&d));
        // Both sorted by a column of the list's own: the sort under it doesn't show.
        v.xsort = Some((ColKind::Type, false));
        let mut o = d.clone();
        o.xsort = v.xsort;
        assert!(v.looks_like(&o) && !v.looks_like(&d));
    }

    /// "a" at depth 0, " b" at depth 1 (a space each), folders ending in "/".
    fn nested(rows: &[&str]) -> Vec<Row> {
        rows.iter()
            .map(|s| {
                let name = s.trim_start();
                let kind = if name.ends_with('/') { Kind::Folder } else { Kind::Image };
                Row { depth: (s.len() - name.len()) as u8, ..Row::test(name.trim_end_matches('/'), kind, 0, 0) }
            })
            .collect()
    }

    #[test]
    fn sorting_keeps_open_folders_together() {
        let mut rows = nested(&["a/", " c", " b/", "  y", "  x", " a", "d/", " z", "e"]);
        let sort = Sort { field: SortField::Name, descending: true };
        sort_nested(&mut rows, &mut |r| sort_rows(r, sort, Group::FoldersFirst));
        assert_eq!(names(&rows), ["d", "z", "a", "b", "y", "x", "c", "a", "e"]);
        assert_eq!(rows.iter().map(|r| r.depth).collect::<Vec<_>>(), [0, 1, 0, 1, 2, 2, 1, 1, 0]);
        assert_eq!(under_end(&rows, 2), 8);
        assert_eq!(under_end(&rows, 8), 9);
    }

    #[test]
    fn filtered_rows_indent_under_what_shows() {
        let rows = nested(&["a/", " b/", "  x", " c", "d"]);
        assert_eq!(shown_depths(&rows, &[0, 1, 2, 3, 4]), [0, 1, 2, 1, 0]);
        // "b" hidden: its file sits under "a"; "a" hidden too: at the edge.
        assert_eq!(shown_depths(&rows, &[0, 2, 4]), [0, 1, 0]);
        assert_eq!(shown_depths(&rows, &[2, 3]), [0, 0]);
        assert!(shown_depths(&nested(&["a/", "d"]), &[0, 1]).is_empty());
    }

    #[test]
    fn a_folder_stands_for_what_is_in_it() {
        let p = |s: &str| PathBuf::from(s);
        let got = outermost(vec![p("C:\\a"), p("C:\\A\\b"), p("C:\\a\\c\\d"), p("C:\\ab"), p("C:\\x\\y")]);
        assert_eq!(got, [p("C:\\a"), p("C:\\ab"), p("C:\\x\\y")]);
    }

    #[test]
    fn open_folders_list_in_place() {
        let dir = std::env::temp_dir().join(format!("looker-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("one\\deep")).unwrap();
        std::fs::create_dir_all(dir.join("two")).unwrap();
        for f in ["one\\1.txt", "one\\deep\\2.txt", "two\\3.txt", "4.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let sort = Sort { field: SortField::Name, descending: false };
        let open: HashSet<String> = [norm(&dir.join("one")), norm(&dir.join("one\\deep"))].into();
        let rows = with_open(list(&Place::Folder(dir.clone()), sort, Group::FoldersFirst, &[], false), &open, sort, Group::FoldersFirst);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(names(&rows), ["one", "deep", "2.txt", "1.txt", "two", "4.txt"]);
        assert_eq!(rows.iter().map(|r| r.depth).collect::<Vec<_>>(), [0, 1, 2, 1, 0, 0]);
    }

    /// Reads as changed only for the folders in its scope, and leaves the folders under it free to be renamed.
    #[test]
    fn tree_watcher_reports_open_folders() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE, WINDOW_STYLE};
        let dir = std::env::temp_dir().join(format!("looker-watch-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("open\\in")).unwrap();
        std::fs::create_dir_all(dir.join("shut\\in")).unwrap();
        let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.unwrap();
        let posted = || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let (mut n, mut m) = (0, MSG::default());
            while unsafe { PeekMessageW(&mut m, Some(hwnd), WM_EXPLORER_CHANGED, WM_EXPLORER_CHANGED, PM_REMOVE) }.as_bool() {
                n += 1;
            }
            n
        };
        let scope: HashSet<String> = [norm(&dir), norm(&dir.join("open")), norm(&dir.join("open\\in"))].into();
        let w = Watcher::start_tree(&dir, scope, hwnd, WM_EXPLORER_CHANGED, 0).unwrap();
        // (Windows tells of `shut` having been changed, by making `in`, whenever it likes, and that's in the root's list:
        // one write of several going unheard is what's asked.)
        let quiet = (0..6).any(|i| {
            std::fs::write(dir.join(format!("shut\\in\\{i}.txt")), "x").unwrap();
            posted() == 0
        });
        assert!(quiet, "a folder that isn't open");
        std::fs::write(dir.join("open\\in\\a.txt"), "x").unwrap();
        assert!(posted() > 0, "a folder open in another");
        std::fs::rename(dir.join("open"), dir.join("renamed")).unwrap();
        assert!(posted() > 0, "the folder itself");
        drop(w);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn with_norm_is_norm() {
        for p in [r"C:\Photos\IMG_01.JPG", r"C:\Photos\", "D:/a/B/", r"C:\Ünïcode\ΣΑΣ", r"\\server\Share\x", ""] {
            let p = Path::new(p);
            assert_eq!(with_norm(p, str::to_string), norm(p), "{p:?}");
            // Nested (the buffer's in use): still the same.
            assert_eq!(with_norm(p, |a| with_norm(p, |b| format!("{a}|{b}"))), format!("{0}|{0}", norm(p)));
        }
    }

    #[test]
    fn contains_folded_is_lowercase_contains() {
        for (hay, w) in [("IMG_0042.JPG", "img"), ("IMG_0042.JPG", "042.j"), ("IMG_0042.JPG", "x"), ("abc", ""), ("Ünïcode Day", "ünï"), ("Ünïcode", "code"), ("plain", "é"), ("ab", "abc")] {
            assert_eq!(contains_folded(hay, w), hay.to_lowercase().contains(w), "{hay} {w}");
        }
    }

    #[test]
    fn type_words_match_rows() {
        let clip = Row::test("Clip.MP4", Kind::Image, 1, 10);
        let folder = Row::test("Trip", Kind::Folder, 1, 0);
        let bare = Row::test("README", Kind::Other, 1, 1);
        assert_eq!((type_key(&clip).as_str(), type_key(&folder).as_str(), type_key(&bare).as_str()), ("mp4", "folder", "none"));
        assert!(row_matches(&clip, SearchField::Ext, "mp4") && row_matches(&clip, SearchField::Ext, ".mp4"));
        assert!(!row_matches(&clip, SearchField::Ext, "png") && !row_matches(&folder, SearchField::Ext, "mp4"));
        assert!(row_matches(&folder, SearchField::Ext, "folder") && row_matches(&bare, SearchField::Ext, "none"));
        assert!(SearchField::Ext.of_row());
        assert_eq!(search_field("type"), Some(SearchField::Ext));
    }

    /// A recycled file is a file: taken for a phone's, a click copied it and left the Recycle Bin.
    #[test]
    fn recycled_items_are_files() {
        let row = |from: Option<&str>| {
            let path = r"C:\$Recycle.Bin\S-1-5\$RABC.txt";
            Row::shell(path.into(), "a.txt".into(), Kind::Other, 1, 1, 1, ShellRow { parsing: path.into(), from: from.map(PathBuf::from) })
        };
        assert!(!row(Some(r"C:\Docs")).is_device());
        assert_eq!(row(Some(r"C:\Docs")).shown_parent(), Some(PathBuf::from(r"C:\Docs")));
        assert!(row(None).is_device());
        assert!(is_recycled(Path::new(r"C:\$RECYCLE.BIN\S-1-5\$RABC.txt")) && !is_recycled(Path::new(r"C:\Recycle.Bin\a.txt")));
    }

    #[test]
    fn share_roots_of_network_paths() {
        assert_eq!(share_root(Path::new(r"\\nas\photos\2026\june")).as_deref(), Some(r"\\nas\photos"));
        assert_eq!(share_root(Path::new(r"\\nas\photos\")).as_deref(), Some(r"\\nas\photos"));
        assert_eq!(share_root(Path::new(r"\\nas")).as_deref(), Some(r"\\nas\IPC$"));
        assert_eq!(share_root(Path::new(r"\\?\C:\x")), None);
        assert_eq!(share_root(Path::new(r"C:\Users")), None);
    }

    /// Hidden files: left out, or listed with the toggle on; Windows' protected files (hidden and system) never.
    #[test]
    fn hidden_files_follow_the_toggle() {
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        let dir = std::env::temp_dir().join(format!("looker-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        for f in ["a.png", "secret.png", "desktop.ini"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let set = |name: &str, attrs: u32| unsafe {
            SetFileAttributesW(&HSTRING::from(dir.join(name).as_os_str()), FILE_FLAGS_AND_ATTRIBUTES(attrs)).unwrap();
        };
        set(".git", FILE_ATTRIBUTE_HIDDEN);
        set("secret.png", FILE_ATTRIBUTE_HIDDEN);
        set("desktop.ini", FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        let names = |(folders, files): (Vec<PathBuf>, Vec<PathBuf>)| folders.iter().chain(&files).map(|p| folder_name(p)).collect::<Vec<_>>();
        set_show_hidden(false);
        assert_eq!(names(entries(&dir)), vec!["a.png"]);
        set_show_hidden(true);
        assert_eq!(names(entries(&dir)), vec![".git", "a.png", "secret.png"]);
        let mut err = None;
        let rows = list_folder(&dir, false, &mut err);
        assert!(rows.iter().any(|r| r.name == "secret.png" && r.hidden) && rows.iter().any(|r| r.name == "a.png" && !r.hidden));
        set_show_hidden(false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_path_folds_case_and_trailing_separators() {
        let p = |s: &str| PathBuf::from(s);
        assert!(same_path(&p(r"C:\Photos\IMG_1.JPG"), &p(r"c:\photos\img_1.jpg")));
        assert!(same_path(&p(r"C:\Photos\"), &p(r"C:\Photos")));
        assert!(!same_path(&p(r"C:\Photos\a.jpg"), &p(r"C:\Photos\b.jpg")));
        assert!(!same_path(&p(r"C:\Photos\a.jpg"), &p(r"C:\Photos\a.jpgx")));
        // Beyond ASCII: full case folding.
        assert!(same_path(&p(r"C:\Ärger\Été.jpg"), &p(r"c:\ärger\été.JPG")));
        assert!(!same_path(&p(r"C:\Ärger\a.jpg"), &p(r"C:\Arger\a.jpg")));
    }

    fn names(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    fn sample() -> Vec<Row> {
        vec![
            Row::test("b.jpg", Kind::Image, 1, 30),
            Row::test("Zebra", Kind::Folder, 5, 0),
            Row::test("a10.jpg", Kind::Image, 3, 10),
            Row::test("a9.txt", Kind::Other, 2, 20),
            Row::test("Apple", Kind::Folder, 9, 0),
        ]
    }

    #[test]
    fn new_sections_land_by_their_default_neighbour() {
        use SideSection::*;
        // Saved before Network existed: it goes under Places, wherever Places was dragged.
        // Saved before Cloud: it goes right above Places. Before Storage: right under Places.
        // The tag sections come in together, where Collections was.
        let with_tags = |before: &[SideSection], after: &[SideSection]| -> Vec<SideSection> { before.iter().copied().chain([Favourites, Colours]).chain(after.iter().copied()).collect() };
        let default = with_tags(&[Bookmarks], &[Cloud, Places, Storage, Network, History]);
        assert_eq!(SideSection::DEFAULT.to_vec(), default);
        assert_eq!(SideSection::parse_list("bookmarks,collections,places,history"), default);
        assert_eq!(SideSection::parse_list("places,history,bookmarks,collections"), with_tags(&[Cloud, Places, Storage, Network, History, Bookmarks], &[]));
        assert_eq!(SideSection::parse_list("bookmarks,places,network,collections,history"), with_tags(&[Bookmarks, Cloud, Places, Storage, Network], &[History]));
        assert_eq!(SideSection::parse_list(""), default);
        assert_eq!(SideSection::parse_list("history"), default);
        assert_eq!(SideSection::parse_set("collections,places").len(), 3);
        // A section for each colour, before they were one: it's where the first of them was; one folded alone folds nothing.
        assert_eq!(SideSection::parse_list("storage,bookmarks,history,cloud,network,places,blue,favourites,red,orange"), vec![Storage, Bookmarks, History, Cloud, Network, Places, Colours, Favourites]);
        assert!(SideSection::parse_set("red").is_empty());
        // Every section's key reads back as itself.
        assert_eq!(SideSection::parse_set(&SideSection::format(&SideSection::DEFAULT)), default);
    }

    #[test]
    fn network_paths() {
        assert!(is_server(Path::new(r"\\nas")));
        assert!(is_server(Path::new(r"\\nas\")));
        assert!(!is_server(Path::new(r"\\nas\photos")));
        assert!(!is_server(Path::new(r"\\?\C:")));
        assert!(!is_server(Path::new(r"C:\")));
        assert!(on_network(Path::new(r"\\nas\photos")) && on_network(Path::new(r"\\nas")));
        assert!(on_network(Path::new(r"\\?\UNC\nas\photos")));
        assert!(!on_network(Path::new(r"\\?\C:\Users")) && !on_network(Path::new(r"\\.\pipe\x")));
        assert!(!on_network(Path::new(&std::env::temp_dir())));
        assert!(recycle_roots().iter().all(|r| !on_network(r)));
        assert_eq!(unc_server(Path::new(r"\\nas\photos\2024")), Some(PathBuf::from(r"\\nas")));
        assert_eq!(unc_server(Path::new(r"\\nas")), None);
        let up = Place::Folder(PathBuf::from(r"\\nas\photos\")).parent();
        assert_eq!(up, Some(Place::Folder(PathBuf::from(r"\\nas"))));
        assert_eq!(Place::Folder(PathBuf::from(r"\\nas")).parent(), Some(Place::Computer));
        let c = crumbs(&Place::Folder(PathBuf::from(r"\\nas\photos\2024")));
        assert_eq!(c[0], Place::Computer);
        assert_eq!(c[1], Place::Folder(PathBuf::from(r"\\nas")));
        assert_eq!(c.len(), 4);
        assert_eq!(crumbs(&Place::Folder(PathBuf::from(r"\\nas"))).len(), 2);
    }

    /// The cloud folders Places shows on this machine (Dropbox, iCloud Drive, OneDrive, …).
    #[test]
    #[ignore]
    fn finds_cloud_places() {
        let all = cloud_places();
        for c in &all {
            println!("{} | {} | {}", c.name, c.path.display(), c.shell);
            assert!(c.path.is_dir() && c.shell.starts_with("::{"));
        }
    }

    #[test]
    fn registry_reads() {
        assert!(reg_string(r"Software\Microsoft\Windows\CurrentVersion\Explorer\NoSuchKey", "").is_none());
        assert_eq!(indirect("Plain"), "Plain");
        assert!(known_folder("{374DE290-123F-4565-9164-39C4925E467B}").is_some_and(|p| p.is_absolute())); // Downloads
        assert!(known_folder("not a guid").is_none());
    }

    /// What the sidebar's Network finds on this machine's network.
    #[test]
    #[ignore]
    fn finds_network() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let t = std::time::Instant::now();
        let mut computers = Vec::new();
        shell_computers(|c| {
            println!("shell found {} at {:?}", c.display(), t.elapsed());
            computers.push(c);
        });
        let b = browser_computers();
        println!("browser: {b:?} at {:?}", t.elapsed());
        merge_computers(&mut computers, b);
        println!("{} computers in {:?}: {computers:?}", computers.len(), t.elapsed());
        for c in &computers {
            println!("{}: {:?}", c.display(), server_shares(c));
        }
        println!("mapped: {:?}", network_drives_of(&drives()).iter().map(|d| &d.name).collect::<Vec<_>>());
    }

    #[test]
    fn folders_first_in_either_direction() {
        let mut rows = sample();
        sort_rows(&mut rows, Sort::default(), Group::FoldersFirst);
        assert_eq!(names(&rows), ["Apple", "Zebra", "a9.txt", "a10.jpg", "b.jpg"]);
        sort_rows(&mut rows, Sort { field: SortField::Size, descending: true }, Group::FoldersFirst);
        // Folders have no size: they fall back to name (reversed with the direction), still first.
        assert_eq!(names(&rows), ["Zebra", "Apple", "b.jpg", "a9.txt", "a10.jpg"]);
    }

    #[test]
    fn files_first_and_mixed() {
        let mut rows = sample();
        sort_rows(&mut rows, Sort::default(), Group::FilesFirst);
        assert_eq!(names(&rows), ["a9.txt", "a10.jpg", "b.jpg", "Apple", "Zebra"]);
        sort_rows(&mut rows, Sort { field: SortField::Date, descending: false }, Group::Mixed);
        assert_eq!(names(&rows), ["b.jpg", "a9.txt", "a10.jpg", "Zebra", "Apple"]);
    }

    #[test]
    fn typed_paths_split_at_the_last_separator() {
        assert_eq!(split_typed(r"F:\My Dropbox\fa"), (r"F:\My Dropbox\".to_string(), "fa".to_string()));
        assert_eq!(split_typed(r"F:\"), (r"F:\".to_string(), String::new()));
        assert_eq!(split_typed("loo"), (String::new(), "loo".to_string()));
    }

    #[test]
    fn columns_round_trip() {
        let cols = vec![(ColKind::Size, 90.0), (ColKind::Name, 0.0), (ColKind::Taken, 140.0)];
        assert_eq!(ColKind::parse_list(&ColKind::format(&cols)), cols);
        assert_eq!(ColKind::parse_list("size:90,bogus:5,size:4"), vec![(ColKind::Name, 0.0), (ColKind::Size, 90.0)]);
        assert_eq!(ColKind::parse_list("bogus:5"), vec![(ColKind::Name, 0.0)]);
        assert_eq!(ColKind::parse_list(&ColKind::format(&ColKind::defaults())), ColKind::defaults());
    }

    #[test]
    fn filter_terms_name_fields() {
        use SearchField::*;
        assert_eq!(
            filter_terms(r#"Sun  Keyword:Beach camera:"X100 V" c:\photos rating:"#),
            vec![
                Term::Name("sun".into()),
                Term::Field(Keywords, "beach".into()),
                Term::Field(Camera, "x100 v".into()),
                Term::Name(r"c:\photos".into()),
                Term::Field(Rating, String::new()),
            ]
        );
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(field_matches(Rating, &v(&["\u{2605}\u{2605}\u{2605}\u{2606}\u{2606}"]), "3"));
        assert!(field_matches(Rating, &v(&["\u{2605}\u{2605}\u{2605}\u{2605}\u{2606}"]), "3+"));
        assert!(!field_matches(Rating, &v(&["\u{2605}\u{2605}\u{2606}\u{2606}\u{2606}"]), "3+"));
        assert!(field_matches(Rating, &[], "0"));
        assert!(field_matches(Ext, &v(&["jpg"]), ".jpg"));
        assert!(!field_matches(Ext, &v(&["jpeg"]), "jpg"));
        assert!(field_matches(Keywords, &v(&["beach", "sun"]), "bea"));
        assert!(!field_matches(Title, &[], ""));
    }

    #[test]
    fn crumbs_run_from_this_pc_to_the_folder() {
        let c = crumbs(&Place::Folder(PathBuf::from(r"C:\Users\me\Pictures")));
        let n: Vec<String> = c.iter().map(Place::name).collect();
        assert_eq!(n, ["This PC", r"C:\", "Users", "me", "Pictures"]);
        assert_eq!(crumbs(&Place::Computer), [Place::Computer]);
        assert_eq!(crumbs(&Place::Collection(Collection::Favourites)).len(), 1);
    }

    #[test]
    fn history_walks_like_a_browser() {
        let a = Place::Folder(PathBuf::from(r"C:\a"));
        let b = Place::Folder(PathBuf::from(r"C:\b"));
        let c = Place::Folder(PathBuf::from(r"C:\c"));
        let mut h = History::default();
        h.record(&a);
        h.record(&b);
        h.record(&Place::Folder(PathBuf::from(r"c:\B\"))); // the same place again: not a move
        assert!(h.can_back() && !h.can_forward());
        assert_eq!(h.back(), Some(a.clone()));
        assert!(h.can_forward());
        h.record(&c); // a new branch drops Forward
        assert!(!h.can_forward());
        assert_eq!(h.back(), Some(a.clone()));
        assert_eq!(h.jump(1), Some(c));
        h.moved(Path::new(r"C:\a"), Path::new(r"C:\z"));
        assert_eq!(h.entries().0[0], Place::Folder(PathBuf::from(r"C:\z")));
    }

    #[test]
    fn paths_rebase_and_nest() {
        assert!(within(Path::new(r"C:\a\b"), Path::new(r"c:\A")));
        assert!(!within(Path::new(r"C:\ab"), Path::new(r"C:\a")));
        assert_eq!(rebase(Path::new(r"C:\a\b\c.jpg"), Path::new(r"C:\a"), Path::new(r"D:\x")), Some(PathBuf::from(r"D:\x\b\c.jpg")));
        assert_eq!(Place::Folder(PathBuf::from(r"C:\")).parent(), Some(Place::Computer));
    }

    #[test]
    fn free_names_count_up() {
        let dir = std::env::temp_dir().join(format!("looker-free-name-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        std::fs::write(dir.join("a (2).jpg"), b"x").unwrap();
        assert_eq!(free_name(&dir, "a.jpg"), dir.join("a (3).jpg"));
        assert_eq!(free_name(&dir, "b.jpg"), dir.join("b.jpg"));
        std::fs::create_dir(dir.join("New folder")).unwrap();
        assert_eq!(free_name(&dir, "New folder"), dir.join("New folder (2)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_views_cover_their_folders() {
        let sv = |p: &str, scope| SavedView { path: PathBuf::from(p), scope, view: View::default() };
        let views = vec![sv(r"C:\Photos", Scope::Tree), sv(r"C:\Photos\2026", Scope::Folder), sv(r"C:\Photos\Raw", Scope::Off), sv(r"C:\Photos\2026\May", Scope::Tree)];
        assert_eq!(saved_for(&views, Path::new(r"c:\photos")), Some(0));
        assert_eq!(saved_for(&views, Path::new(r"C:\Photos\Trips\Rome")), Some(0));
        assert_eq!(saved_for(&views, Path::new(r"C:\Photos\2026")), Some(1));
        // "This folder" doesn't reach its subfolders: the nearest "and subfolders" above does.
        assert_eq!(saved_for(&views, Path::new(r"C:\Photos\2026\June")), Some(0));
        assert_eq!(saved_for(&views, Path::new(r"C:\Photos\2026\May\1")), Some(3));
        assert_eq!(saved_for(&views, Path::new(r"C:\Photos\Raw")), None);
        assert_eq!(saved_for(&views, Path::new(r"C:\Photoshop")), None);
        let mut one = views[3].clone();
        one.view.sort = Sort { field: SortField::Size, descending: true };
        one.view.xsort = Some((ColKind::Camera, true));
        one.view.layout = Layout::Columns;
        one.view.column_w = 310.0;
        one.view.status_bar = false;
        one.view.by = Some((crate::listgroups::GroupBy::Modified, true));
        assert_eq!(SavedView::parse6(&one.format()).as_ref(), Some(&one));
        // A path with semicolons in it, and a place that isn't a folder.
        one.path = PathBuf::from(r"C:\a;b\c");
        assert_eq!(SavedView::parse6(&one.format()).as_ref(), Some(&one));
        one.path = view_key(&Place::Collection(Collection::Colour(3)));
        assert_eq!(SavedView::parse6(&one.format()).as_ref(), Some(&one));
        // A `view5=` line (no groups).
        let v5 = SavedView::parse5(r"folder;mixed;0;1;1;name:0;name asc;-;tiles 240;0;C:\a;b").unwrap();
        assert_eq!((v5.view.by, v5.view.status_bar, v5.path.clone()), (None, false, PathBuf::from(r"C:\a;b")));
        // A `view4=` line (no status bar) reads, with the bar on until settings.rs gives it the default's.
        let v4 = SavedView::parse3(r"folder;mixed;0;1;1;name:0;name asc;-;tiles 240;C:\a;b").unwrap();
        assert_eq!((v4.view.layout, v4.view.status_bar, v4.path.clone()), (Layout::Tiles, true, PathBuf::from(r"C:\a;b")));
        // A `view2=` line (no layout) reads as the list.
        let v2 = SavedView::parse(r"tree;mixed;0;1;2;name:0;name asc;-;C:\a;b").unwrap();
        assert_eq!((v2.view.layout, v2.path.clone()), (Layout::List, PathBuf::from(r"C:\a;b")));
        // An old line keeps the sort it's given (the default's when it was written).
        let old = SavedView::parse_v1(r"folder;mixed;0;1;2;name:0;C:\x", Sort { field: SortField::Date, descending: true }).unwrap();
        assert_eq!(old.view.sort, Sort { field: SortField::Date, descending: true });
    }

    #[test]
    fn every_sort_is_a_total_order() {
        // Mixed by size once ran in a circle: small "z" file < big "a" file (size) < folder "m" (name) < "z" (name).
        let rows = [
            Row::test("z.jpg", Kind::Image, 3, 1),
            Row::test("m", Kind::Folder, 2, 0),
            Row::test("a.jpg", Kind::Image, 1, 2),
            Row::test("b", Kind::Folder, 5, 0),
            Row::test("c.txt", Kind::Other, 4, 2),
        ];
        for field in [SortField::Name, SortField::Date, SortField::Created, SortField::Size] {
            for descending in [false, true] {
                for group in Group::ALL {
                    let sort = Sort { field, descending };
                    let cmp = |x: &Row, y: &Row| compare(x, y, sort, group);
                    for x in &rows {
                        for y in &rows {
                            assert_eq!(cmp(x, y), cmp(y, x).reverse(), "{field:?} {group:?}: antisymmetry");
                            for z in &rows {
                                if cmp(x, y) != Ordering::Greater && cmp(y, z) != Ordering::Greater {
                                    assert_ne!(cmp(x, z), Ordering::Greater, "{field:?} {descending} {group:?}: {} {} {}", x.name, y.name, z.name);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
