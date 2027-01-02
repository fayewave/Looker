//! Looker, native. Startup order is the whole point:
//! 1. the launch photo's decode starts on the pool before anything else, sized for the window that will open;
//! 2. a WARP device + fonts are built on another thread meanwhile (see gfx.rs for why not the GPU yet);
//! 3. the UI thread creates the window, then draws the first frame with the image already in it when the
//!    decode is fast enough, and only then shows the window;
//! 4. the hardware device is built in the background and swapped in.

#![windows_subsystem = "windows"]

mod address;
mod app;
mod audio;
mod changelog;
mod clipboard;
mod code;
mod colour;
mod convert;
mod decode;
mod decodehost;
mod doctext;
mod mediahost;
mod dochost;
mod subshost;
mod describe;
mod drivespace;
mod dvd;
mod dvdcss;
mod engine;
mod explorer;
#[allow(dead_code)] // (looker-folder.exe uses the rest)
mod explorerwin;
mod virtualdrop;
mod file_icons;
mod fileops;
mod filetypes;
mod folder;
mod folderhandler;
mod format;
mod foldersize;
mod gfx;
mod imaging;
mod media;
mod instance;
mod keys;
mod keyvalues;
mod lockdown;
mod lucide;
mod mark;
mod metadata;
mod metawrite;
mod model;
mod motion;
mod motionphoto;
mod pages;
mod order;
mod palette;
mod photoedit;
mod print;
mod quickfind;
mod renamer;
mod listgroups;
mod rowfilter;
mod player;
mod reach;
mod settings;
mod shell_icons;
mod shellmenu;
mod index;
mod search;
mod shellplace;
mod shellverbs;
mod spell;
mod squircle;
mod store;
mod subs;
mod syntax;
mod substyle;
mod tags;
mod tempfiles;
mod textedit;
mod theme;
mod thumbs;
mod syncstatus;
mod touchpad;
mod trace;
mod trail;
mod quiet;
mod usn;
mod udf;
mod ui;
mod view;
mod viewer;
mod xlsx;
mod lens;
mod waveform;
mod wave;
mod yuv;



use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() {
    trace::mark("main");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // `--shell-menu-host`: Windows' right-click menus built in a process of their own (shellmenu.rs).
    if std::env::args_os().nth(1).is_some_and(|a| a == "--shell-menu-host") {
        shellmenu::host_main();
        return;
    }
    // `--decode-host mta|sta`: decoders and thumbnails in a process of their own (decodehost.rs).
    if std::env::args_os().nth(1).is_some_and(|a| a == "--decode-host") {
        decodehost::host_main(std::env::args_os().nth(2).is_some_and(|a| a == "sta"));
        return;
    }
    // `--set-open-folders on|off`: "Open folders in Looker" switched without a window (scripts, and before an
    // uninstall); exit code 0 when it took.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--set-open-folders") {
        let on = args.next().is_some_and(|v| v == "on");
        std::process::exit(if folderhandler::set(on).is_ok() { 0 } else { 1 });
    }
    if store::packaged() {
        // "Open folders in Looker": its helper outside the package kept current (folderhandler.rs).
        let _ = std::thread::Builder::new().name("folder-handler".into()).spawn(folderhandler::refresh);
    }
    let launch = instance::launch();
    let path = match &launch {
        instance::Launch::File(p) => p.clone(),
        _ => None,
    };
    if !instance::claim_or_forward(&launch) {
        trace::mark("handed to the running instance");
        return;
    }
    // The device and fonts, made while the settings and colour space are read (~6 ms sooner than after
    // them; the device is what the window waits on). The title icon's size comes once the placement is known.
    let (icon_size, icon_size_rx) = std::sync::mpsc::channel::<u32>();
    let gfx_thread = std::thread::Builder::new()
        .name("gfx-init".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let ready = gfx::create_device(true).and_then(|d| gfx::init_text().map(|t| (d, t)));
            let (dev, text) = match ready {
                Ok(r) => r,
                Err(e) => {
                    trace::mark(format!("gfx init failed: {e}"));
                    return None;
                }
            };
            let icon = icon_size_rx.recv().ok().and_then(|px| imaging::wic::decode_icon(include_bytes!("../assets/AppIcon.ico"), px).ok());
            Some((gfx::Sendable((dev, text)), icon))
        })
        .expect("spawn gfx init");
    let loaded = settings::load();
    // The sidebar's drives, known folders and cloud folders, read while the window is made (explorer.rs).
    explorer::prefetch_places();
    // A file opened from Windows opens in a Looker View window: the viewer windows' placement and panels.
    // (An archive's window is a kind of its own.)
    let mut settings = match &path {
        Some(p) if app::multi::for_archive_window(&loaded, p) => loaded.as_archive(),
        Some(_) => loaded.as_viewer(),
        None => loaded,
    };
    if path.is_none() {
        app::first_panes(&mut settings);
    }
    explorer::set_show_hidden(settings.explorer_hidden);
    index::set_enabled(settings.search_index);
    gfx::preset_text_scale(settings.text_scale());
    gfx::set_spacing(settings.spacing);
    let placement = app::initial_placement(&settings);
    // Before the launch decode: it decodes for the colour space of the monitor the window opens on.
    unsafe {
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect};
        colour::set(colour::query(MonitorFromRect(&placement.rect, MONITOR_DEFAULTTONEAREST)));
    }
    trace::mark("colour space");

    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(2, 4));
    let pool = decode::Pool::start(workers);
    // The same keys the viewer will ask for once the window exists: placeholder (when the window is big
    // enough to need one) then sharp, both at the front of the queue.
    let launch_keys = path.as_deref().map(|p| app::submit_launch(&pool, &settings, &placement, p)).unwrap_or_default();
    trace::mark("launch decode submitted");

    let _ = icon_size.send((app::TITLE_ICON * placement.dpi as f32 / 96.0).round() as u32);

    app::run(path, launch, launch_keys, settings, placement, pool, gfx_thread);
}
