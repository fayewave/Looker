//! Looker, native. Startup order is the whole point:
//! 1. the launch photo's decode starts on the pool before anything else, sized for the window that will open;
//! 2. a WARP device + fonts are built on another thread meanwhile (see gfx.rs for why not the GPU yet);
//! 3. the UI thread creates the window, then draws the first frame with the image already in it when the
//!    decode is fast enough, and only then shows the window;
//! 4. the hardware device is built in the background and swapped in.

#![windows_subsystem = "windows"]

mod app;
mod audio;
mod clipboard;
mod code;
mod colour;
mod decode;
mod decodehost;
mod mediahost;
mod describe;
mod dvd;
mod engine;
mod explorer;
mod virtualdrop;
mod file_icons;
mod fileops;
mod folder;
mod folderhandler;
mod format;
mod gfx;
mod imaging;
mod media;
mod instance;
mod keyvalues;
mod metadata;
mod metawrite;
mod model;
mod motion;
mod motionphoto;
mod pages;
mod photoedit;
mod print;
mod player;
mod settings;
mod shell_icons;
mod shellmenu;
mod index;
mod search;
mod shellplace;
mod shellverbs;
mod spell;
mod store;
mod subs;
mod syntax;
mod substyle;
mod tags;
mod textedit;
mod theme;
mod thumbs;
mod trace;
mod trail;
mod ui;
mod view;
mod viewer;
mod waveform;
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
    let settings = settings::load();
    explorer::set_show_hidden(settings.explorer_hidden);
    index::set_enabled(settings.search_index);
    gfx::preset_text_scale(settings.text_scale);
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
    let mut launch_keys = Vec::new();
    if let Some(p) = &path {
        let (bw, bh) = placement.viewport_px(
            if path.is_some() {
                (if settings.info_visible { settings.info_width } else { 0.0 }) + if settings.explorer_visible { settings.explorer_width } else { 0.0 }
            } else {
                0.0
            },
            if settings.strip_visible && path.is_some() { settings.strip_height } else { 0.0 },
        );
        let sharp = viewer::Viewer::sharp_bucket_for(bw, bh);
        let stamp = engine::stamp(p);
        if viewer::Viewer::uses_low_tier(sharp) {
            launch_keys.push(engine::Key::new(p, stamp, engine::LOW));
        }
        launch_keys.push(engine::Key::new(p, stamp, sharp));
        for k in &launch_keys {
            pool.submit(decode::Job { key: k.clone(), priority: decode::Priority::Current });
        }
    }
    trace::mark("launch decode submitted");

    let icon_px = (app::TITLE_ICON * placement.dpi as f32 / 96.0).round() as u32;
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
            let icon = imaging::wic::decode_icon(include_bytes!("../assets/AppIcon.ico"), icon_px).ok();
            Some((gfx::Sendable((dev, text)), icon))
        })
        .expect("spawn gfx init");

    app::run(path, launch, launch_keys, settings, placement, pool, gfx_thread);
}
