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

    let (media_sync_tx, mut media_sync_rx) = mpsc::unbounded_channel();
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

        // Hold souvlaki MediaControls on the main GPUI UI thread (required on macOS).
        let mut media_controls = DesktopMediaControls::new(media_cmd_tx.clone());
        cx.spawn(async move |_cx| {
            while let Some(snap) = media_sync_rx.recv().await {
                media_controls.apply_snapshot(&snap);
            }
        })
        .detach();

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

        let open_task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| RootView::new(store.clone(), window, cx))
        });
        cx.spawn(async move |_cx| {
            if let Err(err) = open_task.await {
                tracing::error!("failed to open window: {err:#}");
            }
        })
        .detach();
        cx.activate(true);
    });

    drop(runtime);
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
