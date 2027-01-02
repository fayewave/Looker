//! Settings > File types: what a double-click in Looker opens each type with: Looker, Windows' default
//! app, or an app of the user's choosing. By kind (Images, Audio...), any type set apart from its kind, and types Looker
//! can't show that were added by hand. Only files opened from Looker are affected.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::format::{EXTENSIONS, Format, from_extension};
use crate::shell_icons::{AppType, Kind as Icon};
use crate::shellverbs::App;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Images,
    Raw,
    Videos,
    Audio,
    Pdf,
    Office,
    Text,
    Models,
    Archives,
}

impl Kind {
    pub const ALL: [Kind; 9] = [Kind::Images, Kind::Raw, Kind::Videos, Kind::Audio, Kind::Pdf, Kind::Office, Kind::Text, Kind::Models, Kind::Archives];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Images => "Images",
            Kind::Raw => "Camera RAW",
            Kind::Videos => "Videos",
            Kind::Audio => "Audio",
            Kind::Pdf => "PDFs",
            Kind::Office => "Office files",
            Kind::Text => "Text and code",
            Kind::Models => "3D models",
            Kind::Archives => "Archives",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Kind::Images => "images",
            Kind::Raw => "raw",
            Kind::Videos => "videos",
            Kind::Audio => "audio",
            Kind::Pdf => "pdf",
            Kind::Office => "office",
            Kind::Text => "text",
            Kind::Models => "models",
            Kind::Archives => "archives",
        }
    }

    /// The types whose apps its menu lists, and whose default app stands for the kind's.
    pub fn typical(self) -> &'static [&'static str] {
        match self {
            Kind::Images => &["jpg", "png", "psd"],
            Kind::Raw => &["cr2", "nef", "dng"],
            Kind::Videos => &["mp4", "mkv", "mov"],
            Kind::Audio => &["mp3", "wav", "flac"],
            Kind::Pdf => &["pdf"],
            Kind::Office => &["docx", "xlsx", "pptx"],
            Kind::Text => &["txt", "json", "html"],
            Kind::Models => &["obj", "stl", "glb"],
            Kind::Archives => &["zip", "7z", "rar"],
        }
    }

    /// A type's kind: None for one Looker doesn't show.
    pub fn of(ext: &str) -> Option<Kind> {
        Some(match from_extension(Some(ext)) {
            Format::Unknown => return None,
            Format::Raw => Kind::Raw,
            Format::Video => Kind::Videos,
            Format::Audio => Kind::Audio,
            Format::Pdf => Kind::Pdf,
            Format::Docx | Format::Slides | Format::Sheet => Kind::Office,
            Format::Text => Kind::Text,
            Format::Model | Format::Mtl => Kind::Models,
            Format::Archive => Kind::Archives,
            _ => Kind::Images,
        })
    }

    /// Its types, by their places in `EXTENSIONS`, the most usual ones first.
    pub fn types(self) -> impl Iterator<Item = u16> {
        let mut all: Vec<u16> = (0..EXTENSIONS.len() as u16).filter(|&i| Kind::of(EXTENSIONS[i as usize]) == Some(self)).collect();
        all.sort_by_key(|&i| self.typical().iter().position(|t| *t == EXTENSIONS[i as usize]).unwrap_or(usize::MAX));
        all.into_iter()
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Opener {
    /// Looker Archive Viewer, a window of its own (app/archive/window.rs). Only archives have it: Looker is a Viewer window
    /// for them.
    Archiver,
    Looker,
    Windows,
    App(App),
}

/// One drop-down of the page: a kind (its place in `Kind::ALL`), a type (in `EXTENSIONS`), an added type (in `extras`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Slot {
    Kind(u8),
    Type(u16),
    Extra(u16),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Choices {
    kinds: [Opener; 9],
    types: Vec<(String, Opener)>,
    pub extras: Vec<(String, Opener)>,
}

/// Someone new to Looker: files open in Looker, except the ones people mostly edit.
impl Default for Choices {
    fn default() -> Self {
        let kinds = Kind::ALL.map(|k| match k {
            Kind::Office | Kind::Text => Opener::Windows,
            Kind::Archives => Opener::Archiver,
            _ => Opener::Looker,
        });
        Choices { kinds, types: Vec::new(), extras: Vec::new() }
    }
}

impl Choices {
    /// What a settings file without a line for a kind means. Someone who had Looker before this page: Windows' default
    /// apps, as it always was; but archives open in Looker Archive Viewer for everyone who hasn't said otherwise since it came.
    pub fn existing() -> Self {
        let kinds = Kind::ALL.map(|k| if k == Kind::Archives { Opener::Archiver } else { Opener::Windows });
        Choices { kinds, types: Vec::new(), extras: Vec::new() }
    }

    fn own(&self, ext: &str) -> Option<&Opener> {
        self.types.iter().find(|(e, _)| e == ext).map(|(_, o)| o)
    }

    /// What opens a file of this type (lower case, no dot).
    pub fn of(&self, ext: &str) -> &Opener {
        if let Some((_, o)) = self.extras.iter().find(|(e, _)| e == ext) {
            return o;
        }
        if !EXTENSIONS.contains(&ext) {
            return &Opener::Windows;
        }
        self.own(ext).unwrap_or_else(|| Kind::of(ext).map_or(&Opener::Windows, |k| &self.kinds[k as usize]))
    }

    /// The place an extension's choice comes from: its own if it has one, else its kind's.
    pub fn source(&self, ext: &str) -> Option<Slot> {
        if let Some(i) = self.extras.iter().position(|(e, _)| e == ext) {
            return Some(Slot::Extra(i as u16));
        }
        let i = EXTENSIONS.iter().position(|e| *e == ext)?;
        if self.own(ext).is_some() { Some(Slot::Type(i as u16)) } else { Kind::of(ext).map(|k| Slot::Kind(k as u8)) }
    }

    pub fn get(&self, slot: Slot) -> &Opener {
        match slot {
            Slot::Kind(k) => self.kinds.get(k as usize).unwrap_or(&Opener::Windows),
            Slot::Type(i) => EXTENSIONS.get(i as usize).map_or(&Opener::Windows, |e| self.of(e)),
            Slot::Extra(i) => self.extras.get(i as usize).map_or(&Opener::Windows, |(_, o)| o),
        }
    }

    pub fn set(&mut self, slot: Slot, to: Opener) {
        match slot {
            Slot::Kind(k) => {
                if let Some(o) = self.kinds.get_mut(k as usize) {
                    *o = to;
                }
            }
            Slot::Type(i) => {
                let Some(&ext) = EXTENSIONS.get(i as usize) else { return };
                self.follow(i);
                // The same as its kind: it follows it.
                if *self.of(ext) != to {
                    self.types.push((ext.to_string(), to));
                }
            }
            Slot::Extra(i) => {
                if let Some((_, o)) = self.extras.get_mut(i as usize) {
                    *o = to;
                }
            }
        }
    }

    /// A type set apart from its kind follows it again.
    pub fn follow(&mut self, i: u16) {
        if let Some(ext) = EXTENSIONS.get(i as usize) {
            self.types.retain(|(e, _)| e != ext);
        }
    }

    pub fn is_apart(&self, i: u16) -> bool {
        EXTENSIONS.get(i as usize).is_some_and(|e| self.own(e).is_some())
    }

    /// How many of a kind's types are set apart from it.
    pub fn apart(&self, kind: Kind) -> usize {
        self.types.iter().filter(|(e, _)| Kind::of(e) == Some(kind)).count()
    }

    /// The settings file's lines.
    pub fn lines(&self) -> String {
        let mut out = String::new();
        let unsaid = Choices::existing();
        for k in Kind::ALL {
            if self.kinds[k as usize] != unsaid.kinds[k as usize] {
                out.push_str(&format!("open.kind.{}={}\n", k.key(), write(&self.kinds[k as usize], k == Kind::Archives)));
            }
        }
        for (what, list) in [("type", &self.types), ("extra", &self.extras)] {
            for (e, o) in list {
                out.push_str(&format!("open.{what}.{e}={}\n", write(o, what == "type" && Kind::of(e) == Some(Kind::Archives))));
            }
        }
        out
    }

    /// A line's `kind.audio`, `type.wav` or `extra.blend`, and its value.
    pub fn read(&mut self, key: &str, value: &str) {
        let Some((what, name)) = key.split_once('.') else { return };
        let archives = match what {
            "kind" => name == Kind::Archives.key(),
            "type" => Kind::of(name) == Some(Kind::Archives),
            _ => false,
        };
        let Some(o) = read(value, archives) else { return };
        match what {
            "kind" => {
                if let Some(k) = Kind::ALL.into_iter().find(|k| k.key() == name) {
                    self.kinds[k as usize] = o;
                }
            }
            // (Not one that's the same as its kind: it follows it.)
            "type" if EXTENSIONS.contains(&name) && self.own(name).is_none() && *self.of(name) != o => self.types.push((name.to_string(), o)),
            "extra" if clean(name).as_deref() == Some(name) && !self.extras.iter().any(|(e, _)| e == name) => self.extras.push((name.to_string(), o)),
            _ => {}
        }
    }
}

thread_local! {
    /// The choices the explorer's icons follow, and the icon of each type asked for (every window is on one thread).
    static ICONS: RefCell<(Choices, HashMap<String, Option<Icon>>)> = RefCell::new((Choices::existing(), HashMap::new()));
}

/// The settings were read or saved: icons follow these choices from now on.
pub fn publish(c: &Choices) {
    ICONS.with_borrow_mut(|i| {
        if i.0 != *c {
            *i = (c.clone(), HashMap::new());
        }
    });
}

/// The icon a type (lower case, no dot) takes from what it's set to open with. None on Windows' default app: Windows'
/// icon for it.
pub fn icon(ext: &str) -> Option<Icon> {
    ICONS.with_borrow_mut(|(choices, icons)| {
        if let Some(i) = icons.get(ext) {
            return i.clone();
        }
        let i = match choices.of(ext) {
            Opener::Windows => None,
            Opener::Looker | Opener::Archiver => Some(Icon::LookerType(ext.to_string())),
            Opener::App(a) => Some(Icon::AppType(Arc::new(AppType { ext: ext.to_string(), exe: a.exe.clone(), icon: a.icon.clone() }))),
        };
        icons.insert(ext.to_string(), i.clone());
        i
    })
}

/// A typed extension as it's kept: lower case, without its dot. None when it isn't one.
pub fn clean(typed: &str) -> Option<String> {
    let t = typed.trim().trim_start_matches('*').trim_start_matches('.').to_lowercase();
    let good = !t.is_empty() && t.chars().count() <= 24 && t.chars().all(|c| c.is_alphanumeric() || "-_+~!#$@&".contains(c));
    good.then_some(t)
}

/// An archive's `looker` is Looker Archive Viewer: it was written before there was one, by those who open archives in Looker,
/// so a Viewer window is the one with a word of its own.
fn write(o: &Opener, archives: bool) -> String {
    let field = |s: &str| s.replace(['|', '\r', '\n'], " ");
    match o {
        Opener::Looker if archives => "viewer".into(),
        Opener::Looker | Opener::Archiver => "looker".into(),
        Opener::Windows => "windows".into(),
        Opener::App(a) => {
            let icon = match &a.icon {
                Some(Icon::Location(f, i)) => format!("file {i} {}", field(f)),
                Some(Icon::Picture(p)) => format!("picture {}", field(&p.to_string_lossy())),
                Some(Icon::Shell(n)) => format!("shell {}", field(n)),
                _ => String::new(),
            };
            format!("app|{}|{}|{icon}", field(&a.name), field(&a.exe))
        }
    }
}

fn read(v: &str, archives: bool) -> Option<Opener> {
    match v {
        "looker" if archives => return Some(Opener::Archiver),
        "viewer" if archives => return Some(Opener::Looker),
        "looker" => return Some(Opener::Looker),
        "windows" => return Some(Opener::Windows),
        _ => {}
    }
    let mut parts = v.strip_prefix("app|")?.splitn(3, '|');
    let (name, exe, icon) = (parts.next()?.trim(), parts.next()?.trim(), parts.next().unwrap_or("").trim());
    let icon = match icon.split_once(' ') {
        Some(("file", rest)) => rest.split_once(' ').and_then(|(i, f)| Some(Icon::Location(f.to_string(), i.parse().ok()?))),
        Some(("picture", p)) => Some(Icon::Picture(p.into())),
        Some(("shell", n)) => Some(Icon::Shell(n.to_string())),
        _ => None,
    };
    (!name.is_empty()).then(|| Opener::App(App { name: name.to_string(), exe: exe.to_string(), icon }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> Opener {
        Opener::App(App { name: "Sound = Tool".into(), exe: r"C:\Apps\Tool.exe".into(), icon: Some(Icon::Location(r"C:\Apps\Tool.exe".into(), -3)) })
    }

    fn back(c: &Choices) -> Choices {
        let mut o = Choices::existing();
        for l in c.lines().lines() {
            let (k, v) = l.split_once('=').unwrap();
            o.read(k.strip_prefix("open.").unwrap(), v);
        }
        o
    }

    #[test]
    fn every_type_has_a_kind() {
        for e in EXTENSIONS {
            assert!(Kind::of(e).is_some(), "{e}");
        }
        assert_eq!(Kind::ALL.iter().map(|k| k.types().count()).sum::<usize>(), EXTENSIONS.len());
        for (i, k) in Kind::ALL.into_iter().enumerate() {
            assert_eq!(k as usize, i);
            for e in k.typical() {
                assert_eq!(Kind::of(e), Some(k), "{e}");
            }
        }
    }

    #[test]
    fn starts() {
        let new = Choices::default();
        for (e, looker) in [("jpg", true), ("cr2", true), ("mp4", true), ("wav", true), ("pdf", true), ("stl", true), ("docx", false), ("txt", false), ("zip", false), ("py", false), ("blend", false)] {
            assert_eq!(*new.of(e) == Opener::Looker, looker, "{e}");
        }
        assert!(Kind::Archives.types().all(|i| *new.of(EXTENSIONS[i as usize]) == Opener::Archiver));
        assert!(EXTENSIONS.iter().all(|e| *Choices::existing().of(e) == if Kind::of(e) == Some(Kind::Archives) { Opener::Archiver } else { Opener::Windows }));
    }

    #[test]
    fn sets_and_reads_back() {
        let i = |e: &str| EXTENSIONS.iter().position(|x| *x == e).unwrap() as u16;
        let mut c = Choices::default();
        c.set(Slot::Type(i("wav")), app());
        c.set(Slot::Type(i("mp3")), Opener::Looker); // the same as its kind: nothing set
        c.extras.push(("blend".into(), Opener::Windows));
        c.extras.push(("prproj".into(), app()));
        assert_eq!((c.apart(Kind::Audio), c.apart(Kind::Images)), (1, 0));
        assert_eq!(*c.of("wav"), app());
        assert_eq!(*c.of("prproj"), app());
        assert_eq!(c.source("wav"), Some(Slot::Type(i("wav"))));
        assert_eq!(c.source("flac"), Some(Slot::Kind(Kind::Audio as u8)));
        assert_eq!(c.source("nope"), None);
        assert_eq!(back(&c), c);
        assert_eq!(back(&Choices::existing()), Choices::existing());
        // Archives put back on Windows' default stay there.
        let mut w = Choices::existing();
        w.set(Slot::Kind(Kind::Archives as u8), Opener::Windows);
        assert_eq!((w.lines().as_str(), back(&w)), ("open.kind.archives=windows\n", w.clone()));
        // And in a Viewer window, with one type in Looker Archive Viewer.
        w.set(Slot::Kind(Kind::Archives as u8), Opener::Looker);
        w.set(Slot::Type(i("7z")), Opener::Archiver);
        assert_eq!((w.lines().as_str(), back(&w)), ("open.kind.archives=viewer\nopen.type.7z=looker\n", w));
        // A file from before Looker Archive Viewer.
        let mut old = Choices::existing();
        old.read("kind.archives", "looker");
        assert_eq!(old, Choices::existing());
        c.follow(i("wav"));
        assert_eq!(*c.of("wav"), Opener::Looker);
        assert!(c.types.is_empty());
    }

    #[test]
    fn icons_follow_the_choices() {
        let mut c = Choices::existing();
        publish(&c);
        assert_eq!(icon("mp3"), None);
        c.set(Slot::Kind(Kind::Audio as u8), app());
        c.set(Slot::Type(EXTENSIONS.iter().position(|e| *e == "wav").unwrap() as u16), Opener::Looker);
        publish(&c);
        assert!(matches!(icon("mp3"), Some(Icon::AppType(a)) if a.ext == "mp3" && a.exe == r"C:\Apps\Tool.exe"));
        assert_eq!(icon("wav"), Some(Icon::LookerType("wav".into())));
        assert_eq!(icon("jpg"), None);
        publish(&Choices::existing());
        assert_eq!(icon("mp3"), None);
    }

    #[test]
    fn cleans_typed_types() {
        for (typed, kept) in [(".PrProj", Some("prproj")), ("*.blend", Some("blend")), (" 7z ", Some("7z")), ("", None), (".", None), ("a.b", None), ("a b", None), ("a/b", None), ("a=b", None)] {
            assert_eq!(clean(typed).as_deref(), kept, "{typed}");
        }
    }
}
