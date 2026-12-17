#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Cross-platform GPUI desktop entrypoint (`deezrs`).

mod config;
mod media_controls;

use std::sync::Arc;

use deezer_audio::output::NullOutput;
use deezer_audio::player::AudioPlayer;
use deezer_core::cache::MediaCache;
use deezer_ui::{AppStore, PlatformCapabilities, RootView};
use gpui::{
    App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, actions, px, size,
};
#[cfg(target_os = "macos")]
use gpui::{KeyBinding, Menu, MenuItem};
use tokio::sync::mpsc;

use crate::config::DesktopPlatform;
use crate::media_controls::{DesktopMediaControls, MediaCommand};

actions!(deezrs, [Quit]);

fn main() {
    install_crash_hook();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("create tokio runtime");
    let tokio_handle = runtime.handle().clone();

    let platform_concrete = DesktopPlatform::discover();
    let cfg = platform_concrete.load_desktop_config();
    let platform: Arc<dyn PlatformCapabilities> = Arc::new(platform_concrete);

    let cache_dir = platform.cache_dir();
    let cache = match MediaCache::open(&cache_dir, 512 * 1024 * 1024) {
        Ok(c) => Some(c),
        Err(err) => {
            tracing::warn!("failed to open media cache {}: {err}", cache_dir.display());
            None
        }
    };

    let player = {
        let _rt_guard = runtime.enter();
        match AudioPlayer::new(cache.clone()) {
            Ok(p) => Arc::new(p),
            Err(err) => {
                tracing::warn!("hardware audio init failed ({err}); falling back to NullOutput");
                Arc::new(
                    AudioPlayer::with_output(Arc::new(NullOutput::new(44_100)), cache.clone())
                        .expect("init NullOutput audio player"),
                )
            }
        }
    };

    let win_w = cfg.window_width.clamp(480.0, 2560.0);
    let win_h = cfg.window_height.clamp(420.0, 1600.0);

    let (media_sync_tx, media_sync_rx) = mpsc::unbounded_channel();
    let (media_cmd_tx, mut media_cmd_rx) = mpsc::unbounded_channel();

    gpui_platform::application()
        .with_assets(deezer_ui::AppAssets)
        .run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        apply_macos_app_icon();
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(target_os = "macos")]
        {
            cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
            cx.set_menus(vec![
                Menu::new("deezrs").items(vec![MenuItem::action("Quit deezrs", Quit)]),
            ]);
        }
        if let Err(err) = deezer_ui::register_fonts(cx) {
            tracing::warn!("failed to register bundled fonts: {err}");
        }
        let store = cx.new(|cx| {
            AppStore::new(
                tokio_handle.clone(),
                player.clone(),
                cache.clone(),
                platform.clone(),
                Some(media_sync_tx),
                cx,
            )
        });

        let store_cmd = store.clone();
        cx.spawn(async move |cx| {
            while let Some(cmd) = media_cmd_rx.recv().await {
                store_cmd.update(cx, |s, cx| {
                    match cmd {
                        MediaCommand::Play => {
                            if s.model.playback_state != deezer_audio::player::PlaybackState::Playing
                            {
                                s.toggle_play_pause(cx);
                            }
                        }
                        MediaCommand::Pause => {
                            if s.model.playback_state == deezer_audio::player::PlaybackState::Playing
                            {
                                s.toggle_play_pause(cx);
                            }
                        }
                        MediaCommand::Toggle => s.toggle_play_pause(cx),
                        MediaCommand::Next => s.next_track(cx),
                        MediaCommand::Previous => s.prev_track(cx),
                        MediaCommand::Stop => s.stop(cx),
                        MediaCommand::SeekByMs(delta) => {
                            let target = (s.model.position_ms as i64 + delta).max(0) as u64;
                            s.seek_ms(target, cx);
                        }
                        MediaCommand::SetPositionMs(ms) => s.seek_ms(ms, cx),
                        MediaCommand::SetVolume(v) => s.set_volume(v, cx),
                        MediaCommand::SetShuffle(on) => {
                            if s.model.queue.is_shuffled() != on {
                                s.toggle_shuffle(cx);
                            }
                        }
                    }
                });
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("deezrs".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };

        let media_cmd_tx_for_win = media_cmd_tx.clone();
        let mut media_sync_rx = Some(media_sync_rx);
        let open_task = cx.open_window(options, move |window, cx| {
            // Initialize souvlaki MediaControls after window creation so Windows has an HWND
            // while still holding it on the main GPUI UI thread (required on macOS).
            let hwnd = extract_windows_hwnd(window);
            let mut media_controls =
                DesktopMediaControls::new(media_cmd_tx_for_win.clone(), hwnd);
            if let Some(mut rx) = media_sync_rx.take() {
                cx.spawn(async move |_cx| {
                    while let Some(snap) = rx.recv().await {
                        media_controls.apply_snapshot(&snap);
                    }
                })
                .detach();
            }
            cx.new(|cx| RootView::new(store.clone(), window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                let msg = format!("Failed to open application window: {err:#}");
                tracing::error!("{msg}");
                report_fatal_error("deezrs startup error", &msg);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });

    drop(runtime);
}

#[cfg(windows)]
fn extract_windows_hwnd(window: &gpui::Window) -> Option<*mut core::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    HasWindowHandle::window_handle(window)
        .ok()
        .and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get() as *mut core::ffi::c_void),
            _ => None,
        })
}

#[cfg(not(windows))]
fn extract_windows_hwnd(_window: &gpui::Window) -> Option<*mut core::ffi::c_void> {
    None
}

#[cfg(target_os = "macos")]
fn apply_macos_app_icon() {
    use objc2::AnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};

    const ICON_BYTES: &[u8] = include_bytes!("../assets/app-icon-512.png");
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(ICON_BYTES);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(mtm);
        unsafe { app.setApplicationIconImage(Some(&image)) };
    }
}

fn install_crash_hook() {
    std::panic::set_hook(Box::new(|info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        };
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        let msg = format!("Panic at {location}:\n{payload}");
        report_fatal_error("deezrs panic", &msg);
    }));
}

fn crash_log_path() -> std::path::PathBuf {
    if let Some(proj) = crate::config::project_dirs() {
        proj.data_local_dir().join("crash.log")
    } else {
        std::env::temp_dir().join("deezrs-crash.log")
    }
}

fn report_fatal_error(title: &str, message: &str) {
    let log_path = crash_log_path();
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let full = format!("{title}\n{message}\n\nCrash log: {}\n", log_path.display());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(file, "---\n{full}");
    }
    eprintln!("{full}");
    #[cfg(windows)]
    show_windows_error_box(title, &full);
}

#[cfg(windows)]
fn show_windows_error_box(title: &str, message: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    const MB_OK_ICONERROR_SETFOREGROUND: u32 = 0x0001_0010;
    let text: Vec<u16> = OsStr::new(message).encode_wide().chain([0]).collect();
    let caption: Vec<u16> = OsStr::new(title).encode_wide().chain([0]).collect();
    unsafe {
        MessageBoxW(
            core::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK_ICONERROR_SETFOREGROUND,
        );
    }
}
