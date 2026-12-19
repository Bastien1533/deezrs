//! Pure unit tests for `deezer-ui` layout, navigation, settings, and reactive state.

use std::path::PathBuf;

use deezer_audio::player::{AudioEvent, PlaybackState};
use deezer_core::downloader::DownloadEvent;
use deezer_core::error::DeezerError;
use deezer_core::models::{ArtistInfo, AudioQuality, DownloadQuality, MediaFormat, Track};
use deezer_core::queue::RepeatMode;
use deezer_ui::{
    AppModel, AuthErrorKind, Breakpoint, DownloadRow, NavHistory, Route, SafeAreaInsets,
    ThemeMode, UiSettings,
};

fn sample_track(id: &str, name: &str, dur_ms: u64) -> Track {
    Track {
        id: id.to_string(),
        name: name.to_string(),
        duration_ms: dur_ms,
        album_id: format!("alb-{id}"),
        album_name: format!("Album {name}"),
        ..Default::default()
    }
}

#[test]
fn breakpoint_classification_and_touch_targets() {
    assert_eq!(Breakpoint::from_width(390.0), Breakpoint::Compact);
    assert_eq!(Breakpoint::from_width(719.9), Breakpoint::Compact);
    assert_eq!(Breakpoint::from_width(720.0), Breakpoint::Medium);
    assert_eq!(Breakpoint::from_width(1079.9), Breakpoint::Medium);
    assert_eq!(Breakpoint::from_width(1080.0), Breakpoint::Expanded);
    assert_eq!(Breakpoint::from_width(f32::NAN), Breakpoint::Compact);

    assert_eq!(Breakpoint::Compact.min_touch_target_px(), 44.0);
    assert_eq!(Breakpoint::Expanded.min_touch_target_px(), 32.0);
    assert_eq!(Breakpoint::Compact.sidebar_width_px(false), 0.0);
    assert_eq!(Breakpoint::Medium.sidebar_width_px(false), 72.0);
    assert_eq!(Breakpoint::Expanded.sidebar_width_px(false), 224.0);
    assert_eq!(Breakpoint::Expanded.sidebar_width_px(true), 72.0);
    assert_eq!(Breakpoint::Compact.grid_columns(400.0), 2);
    assert!(Breakpoint::Expanded.grid_columns(1200.0) >= 4);
}

#[test]
fn safe_area_insets_sanitizes_negative_and_non_finite_values() {
    let raw = SafeAreaInsets::new(-4.0, 34.0, f32::NAN, f32::INFINITY);
    let clean = raw.sanitized();
    assert_eq!(clean.top, 0.0);
    assert_eq!(clean.bottom, 34.0);
    assert_eq!(clean.left, 0.0);
    assert_eq!(clean.right, 0.0);
}

#[test]
fn nav_history_tracks_back_forward_and_suppresses_duplicates() {
    let mut nav = NavHistory::new(Route::Home);
    assert!(!nav.can_back());
    assert!(!nav.can_forward());

    // Duplicate navigation does not push.
    nav.navigate(Route::Home);
    assert!(!nav.can_back());

    nav.navigate(Route::Playlists);
    nav.navigate(Route::AlbumDetail("42".to_string()));
    assert!(nav.can_back());
    assert!(!nav.can_forward());

    assert_eq!(nav.go_back(), Some(&Route::Playlists));
    assert!(nav.can_forward());
    assert_eq!(nav.go_back(), Some(&Route::Home));
    assert!(!nav.can_back());

    assert_eq!(nav.go_forward(), Some(&Route::Playlists));
    // Navigating to a new route clears forward stack.
    nav.navigate(Route::Downloads);
    assert!(!nav.can_forward());

    nav.reset_to(Route::Login);
    assert_eq!(nav.current(), &Route::Login);
    assert!(!nav.can_back());
    assert!(!nav.can_forward());
}

#[test]
fn app_model_defaults_to_mp3_320_and_dark_theme() {
    let settings = UiSettings::default();
    assert_eq!(settings.stream_quality, AudioQuality::Mp3_320);
    assert_eq!(settings.download_quality, DownloadQuality::Mp3_320);
    assert!(settings.bitrate_fallback);
    assert!(settings.isrc_fallback);
    assert!(settings.dark_mode);

    let model = AppModel::new(settings, Route::Home);
    assert_eq!(model.theme_mode(), ThemeMode::Dark);
    assert_eq!(model.playback_state, PlaybackState::Stopped);
}

#[test]
fn app_model_volume_mute_repeat_shuffle_and_recent_lists() {
    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    model.set_volume(1.4);
    assert_eq!(model.volume, 1.0);
    model.set_volume(0.65);
    assert!(!model.muted);

    assert_eq!(model.toggle_mute(), 0.0);
    assert!(model.muted);
    assert_eq!(model.toggle_mute(), 0.65);
    assert!(!model.muted);

    assert_eq!(model.cycle_repeat(), RepeatMode::All);
    assert_eq!(model.cycle_repeat(), RepeatMode::One);
    assert_eq!(model.cycle_repeat(), RepeatMode::Off);

    assert!(model.toggle_shuffle());
    assert!(model.settings.shuffle);
    assert!(!model.toggle_shuffle());
    assert!(!model.settings.shuffle);

    model.record_recent_search("  Daft Punk ");
    model.record_recent_search("Justice");
    model.record_recent_search("daft punk");
    assert_eq!(model.recent_searches, vec!["daft punk", "Justice"]);

    let t1 = sample_track("1", "One More Time", 320_000);
    let t2 = sample_track("2", "Aerodynamic", 210_000);
    model.record_recently_played_item(deezer_core::RecentlyPlayedItem::Album {
        album: deezer_core::Album {
            id: "alb-1".into(),
            name: "Discovery".into(),
            ..Default::default()
        },
        explicit: false,
    });
    model.record_recently_played_item(deezer_core::RecentlyPlayedItem::Flow {
        id: "0".into(),
        title: "Flow".into(),
        subtitle: "Mix".into(),
        artwork_url: String::new(),
    });
    model.record_recently_played_item(deezer_core::RecentlyPlayedItem::Album {
        album: deezer_core::Album {
            id: "alb-1".into(),
            name: "Discovery".into(),
            ..Default::default()
        },
        explicit: false,
    });
    assert_eq!(
        model
            .recently_played
            .iter()
            .map(|i| i.dedup_key())
            .collect::<Vec<_>>(),
        vec![("album", "alb-1"), ("flow", "0")]
    );

    model.set_favorites(vec![t1.clone(), t2.clone()]);
    assert!(model.favorite_ids.contains("1"));
    assert!(model.saved_albums.is_empty());

    model.set_saved_albums(vec![
        deezer_core::models::Album {
            id: "alb-1".into(),
            name: "Discovery".into(),
            ..Default::default()
        },
        deezer_core::models::Album {
            id: "alb-2".into(),
            name: "Homework".into(),
            ..Default::default()
        },
    ]);
    assert_eq!(model.saved_albums.len(), 2);
    assert!(model.saved_album_ids.contains("alb-1"));
}

#[test]
fn app_model_applies_audio_events_and_queue_progression() {
    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    let t1 = sample_track("10", "Track A", 180_000);
    let t2 = sample_track("20", "Track B", 240_000);
    model.queue.replace_all(vec![t1.clone(), t2.clone()], 0);

    assert!(model.apply_audio_event(AudioEvent::StateChanged(PlaybackState::Playing)).is_none());
    assert_eq!(model.playback_state, PlaybackState::Playing);

    assert!(
        model
            .apply_audio_event(AudioEvent::PositionTick {
                position_ms: 42_000,
                duration_ms: 180_000,
            })
            .is_none()
    );
    assert_eq!(model.position_ms, 42_000);
    assert_eq!(model.duration_ms, 180_000);

    let snap = model.media_sync_snapshot();
    assert_eq!(snap.track.as_ref().map(|t| t.id.as_str()), Some("10"));
    assert_eq!(snap.position_ms, 42_000);
    assert_eq!(snap.playback_state, PlaybackState::Playing);

    // TrackFinished advances to Track B and returns it for streaming.
    let next = model.apply_audio_event(AudioEvent::TrackFinished {
        track_id: "10".to_string(),
    });
    assert_eq!(next.as_ref().map(|t| t.id.as_str()), Some("20"));
    assert_eq!(model.position_ms, 0);

    // When queue is exhausted, playback stops.
    assert!(
        model
            .apply_audio_event(AudioEvent::TrackFinished {
                track_id: "20".to_string(),
            })
            .is_none()
    );
    assert_eq!(model.playback_state, PlaybackState::Stopped);

    // DeviceLost and Error set Errored state and status banner.
    model.apply_audio_event(AudioEvent::DeviceLost("unplugged".into()));
    assert_eq!(model.playback_state, PlaybackState::Errored);
    assert!(model.status_banner.as_deref().unwrap_or_default().contains("unplugged"));
}

#[test]
fn app_model_applies_download_lifecycle_and_auth_errors() {
    let mut model = AppModel::new(UiSettings::default(), Route::Downloads);
    let tmp_path = std::env::temp_dir().join("deezrs_dl_test_fake.mp3");

    model.apply_download_event(DownloadEvent::Pending {
        job_id: 7,
        track_id: "t7".into(),
        title: "Song 7".into(),
    });
    assert_eq!(model.downloads.len(), 1);
    assert_eq!(model.downloads[0].progress_fraction(), 0.0);

    model.apply_download_event(DownloadEvent::Downloading {
        job_id: 7,
        track_id: "t7".into(),
        bytes: 512,
        total: Some(1024),
        speed_bps: 2048,
    });
    assert!((model.downloads[0].progress_fraction() - 0.5).abs() < 1e-4);

    model.apply_download_event(DownloadEvent::Completed {
        job_id: 7,
        track_id: "t7".into(),
        path: tmp_path.clone(),
        actual_format: MediaFormat::Mp3_320,
        substituted: false,
        skipped: false,
    });
    assert!(model.downloads[0].finished);
    assert_eq!(model.downloads[0].progress_fraction(), 1.0);
    assert_eq!(model.downloads[0].actual_format, Some(MediaFormat::Mp3_320));

    let failed_row = DownloadRow {
        job_id: 8,
        track_id: "t8".into(),
        title: "Song 8".into(),
        bytes: 0,
        total: None,
        speed_bps: 0,
        status_label: "Queued".into(),
        completed_path: None,
        actual_format: None,
        substituted: false,
        error: None,
        finished: false,
    };
    model.downloads.insert(0, failed_row);
    model.apply_download_event(DownloadEvent::Failed {
        job_id: 8,
        track_id: "t8".into(),
        error: "network timeout".into(),
    });
    assert!(model.downloads[0].finished);
    assert_eq!(model.downloads[0].error.as_deref(), Some("network timeout"));
    assert_eq!(model.downloads[0].progress_fraction(), 0.0);

    assert_eq!(
        AppModel::classify_auth_error(&DeezerError::ArlExpired),
        AuthErrorKind::ArlExpired
    );
    assert_eq!(
        AppModel::classify_auth_error(&DeezerError::NoNetwork("offline".into())),
        AuthErrorKind::NoNetwork("offline".into())
    );
    let _ = PathBuf::from(&tmp_path);
}

#[test]
fn app_model_flow_remaining_and_deduplicated_batch_append() {
    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    assert_eq!(model.remaining_tracks_after_current(), 0);

    model.queue.replace_all(
        vec![
            sample_track("f1", "Flow 1", 180_000),
            sample_track("f2", "Flow 2", 180_000),
            sample_track("f3", "Flow 3", 180_000),
        ],
        0,
    );
    assert_eq!(model.remaining_tracks_after_current(), 2);

    // Move to last track of initial batch -> 0 tracks left after current.
    model.queue.next_track();
    model.queue.next_track();
    assert_eq!(model.remaining_tracks_after_current(), 0);

    // Append batch containing a duplicate ("f2") plus new tracks ("f4", "f5").
    let added = model.append_flow_batch(vec![
        sample_track("f2", "Flow 2", 180_000),
        sample_track("f4", "Flow 4", 180_000),
        sample_track("f5", "Flow 5", 180_000),
    ]);
    assert_eq!(added, 2);
    assert_eq!(model.queue.len(), 5);
    assert_eq!(model.remaining_tracks_after_current(), 2);
    assert_eq!(
        model.queue.next_track().map(|t| t.id.as_str()),
        Some("f4")
    );
}

#[test]
fn app_model_large_download_queue_and_clear_finished() {
    let mut model = AppModel::new(UiSettings::default(), Route::Downloads);
    let tmp_path = std::env::temp_dir().join("deezrs_dl_bulk.mp3");

    for id in 1..=350u64 {
        model.apply_download_event(DownloadEvent::Pending {
            job_id: id,
            track_id: format!("t{id}"),
            title: format!("Track {id}"),
        });
    }
    assert_eq!(model.downloads.len(), 350);

    for id in 1..=200u64 {
        model.apply_download_event(DownloadEvent::Completed {
            job_id: id,
            track_id: format!("t{id}"),
            path: tmp_path.clone(),
            actual_format: MediaFormat::Mp3_320,
            substituted: false,
            skipped: false,
        });
    }

    model.clear_finished_downloads();
    assert_eq!(model.downloads.len(), 150);
    assert!(model.downloads.iter().all(|r| !r.finished));
}

#[test]
fn lru_artwork_budget_evicts_least_recently_used_and_respects_caps() {
    let mut lru: deezer_ui::LruBudget<&'static str> = deezer_ui::LruBudget::new(3, 100);
    assert!(lru.begin_fetch("u1"));
    assert!(!lru.begin_fetch("u1")); // duplicate inflight blocked
    assert!(lru.insert("u1".into(), "img1", 40).is_empty());

    assert!(lru.begin_fetch("u2"));
    assert!(lru.insert("u2".into(), "img2", 40).is_empty());

    // Touch u1 so u2 becomes the LRU entry.
    assert_eq!(lru.get("u1"), Some("img1"));

    // Inserting u3 (40 bytes -> 120 > 100 cap) should evict u2, NOT u1.
    let evicted = lru.insert("u3".into(), "img3", 40);
    assert_eq!(evicted, vec!["img2"]);
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.total_bytes(), 80);

    // Inserting u4 + u5 triggers max_entries == 3 eviction cleanly.
    assert!(lru.insert("u4".into(), "img4", 10).is_empty());
    let evicted2 = lru.insert("u5".into(), "img5", 10);
    assert_eq!(evicted2, vec!["img1"]);
    assert_eq!(lru.len(), 3);
    assert!(lru.total_bytes() <= 100);
}

#[test]
fn app_model_favorite_artists_sets_ids_and_list() {
    let mut model = AppModel::new(UiSettings::default(), Route::Artists);
    assert!(model.saved_artists.is_empty());
    assert!(model.favorite_artist_ids.is_empty());

    model.set_favorite_artists(vec![
        ArtistInfo {
            id: "a1".into(),
            name: "Daft Punk".into(),
            artwork_url: "https://example.com/1.jpg".into(),
            nb_fans: 1000,
        },
        ArtistInfo {
            id: "a2".into(),
            name: "Justice".into(),
            artwork_url: "https://example.com/2.jpg".into(),
            nb_fans: 500,
        },
    ]);

    assert_eq!(model.saved_artists.len(), 2);
    assert!(model.favorite_artist_ids.contains("a1"));
    assert!(model.favorite_artist_ids.contains("a2"));
    assert!(!model.favorite_artist_ids.contains("a3"));
}

#[test]
fn player_bar_slider_fraction_maps_pointer_coordinates_and_clamps() {
    use deezer_ui::slider_fraction;

    assert_eq!(slider_fraction(100.0, 100.0, 400.0), 0.0);
    assert!((slider_fraction(200.0, 100.0, 400.0) - 0.25).abs() < 1e-6);
    assert!((slider_fraction(300.0, 100.0, 400.0) - 0.5).abs() < 1e-6);
    assert_eq!(slider_fraction(500.0, 100.0, 400.0), 1.0);
    assert_eq!(slider_fraction(20.0, 100.0, 400.0), 0.0);
    assert_eq!(slider_fraction(600.0, 100.0, 400.0), 1.0);

    // Invalid bounds safely yield 0.0.
    assert_eq!(slider_fraction(200.0, 100.0, 0.0), 0.0);
    assert_eq!(slider_fraction(200.0, 100.0, -50.0), 0.0);
    assert_eq!(slider_fraction(f32::NAN, 100.0, 400.0), 0.0);
}

#[test]
fn player_bar_layout_fits_across_medium_and_expanded_widths() {
    use deezer_ui::PlayerBarLayout;

    let w720 = PlayerBarLayout::for_width(720.0);
    assert!(w720.compact_transport);
    assert!(!w720.show_volume_slider);
    assert!(!w720.show_quality_badge);
    assert!(!w720.show_lyrics_btn);
    assert!(!w720.show_source_badge);
    assert!(w720.right_col_w.is_none());

    let w820 = PlayerBarLayout::for_width(820.0);
    assert!(w820.show_volume_slider);
    assert!(w820.compact_transport);

    let w900 = PlayerBarLayout::for_width(900.0);
    assert!(w900.show_quality_badge);
    assert!(!w900.compact_transport);

    let w960 = PlayerBarLayout::for_width(960.0);
    assert!(w960.show_lyrics_btn);
    assert_eq!(w960.cover_size, 48.0);
    assert!(!w960.show_source_badge);

    for width in [720.0_f32, 820.0, 900.0, 960.0, 1080.0, 1440.0] {
        let l = PlayerBarLayout::for_width(width);
        let right_reserve = l.right_col_w.unwrap_or(180.0);
        let center_available = width - (l.padding_x * 2.0) - (l.col_gap * 2.0) - l.left_col_w - right_reserve;
        assert!(
            center_available >= 240.0,
            "width {width} left only {center_available}px for center column"
        );
    }

    let w1080 = PlayerBarLayout::for_width(1080.0);
    assert!(w1080.show_source_badge);
    assert!(w1080.right_col_w.is_some());
}

#[test]
fn select_cover_tier_respects_hidpi_scale_factor() {
    use deezer_ui::select_cover_tier;

    assert_eq!(select_cover_tier(38.0, 1.0), 120);
    assert_eq!(select_cover_tier(38.0, 2.0), 120);
    assert_eq!(select_cover_tier(176.0, 1.0), 250);
    assert_eq!(select_cover_tier(176.0, 2.0), 250);
    assert_eq!(select_cover_tier(210.0, 2.0), 500);
    assert_eq!(select_cover_tier(260.0, 1.0), 250);
    assert_eq!(select_cover_tier(400.0, 1.0), 500);
    assert_eq!(select_cover_tier(f32::NAN, f32::NAN), 120);
}

#[test]
fn lru_first_decode_fade_window_avoids_scroll_flicker() {
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let mut lru: deezer_ui::LruBudget<&'static str> = deezer_ui::LruBudget::new(8, 1024);
    lru.insert_at("https://cdn/1.jpg".into(), "img1", 100, t0);

    // Immediately after decode (< 240 ms) -> fades in smoothly.
    let (val, should_fade_fresh) = lru
        .get_with_fade("https://cdn/1.jpg", t0 + Duration::from_millis(50))
        .expect("fresh hit");
    assert_eq!(val, "img1");
    assert!(should_fade_fresh);

    // Later cache hits (scrolling back) -> paints immediately without flicker.
    let (_, should_fade_settled) = lru
        .get_with_fade("https://cdn/1.jpg", t0 + Duration::from_millis(300))
        .expect("settled hit");
    assert!(!should_fade_settled);
}

#[test]
fn disk_thumb_cache_persists_and_evicts_lru_within_budget() {
    use std::fs;
    use deezer_ui::DiskThumbCache;

    let dir = std::env::temp_dir().join(format!(
        "deezrs_thumb_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);

    let cache = DiskThumbCache::open(&dir, 1024).expect("open thumb cache");
    let p1 = vec![1u8; 500];
    let p2 = vec![2u8; 500];
    let p3 = vec![3u8; 500];

    cache.put("https://cdn/a.jpg", &p1);
    cache.put("https://cdn/b.jpg", &p2);
    assert_eq!(cache.total_bytes(), 1000);

    // Touch a.jpg so b.jpg becomes least recently used.
    assert_eq!(cache.get("https://cdn/a.jpg").as_deref(), Some(p1.as_slice()));

    // Inserting c.jpg exceeds 1024 B -> evicts b.jpg while keeping a.jpg and c.jpg.
    cache.put("https://cdn/c.jpg", &p3);
    assert!(cache.total_bytes() <= 1024);
    assert!(cache.get("https://cdn/a.jpg").is_some());
    assert!(cache.get("https://cdn/b.jpg").is_none());
    assert!(cache.get("https://cdn/c.jpg").is_some());
    drop(cache);

    // Reopen from disk recovers retained entries cleanly.
    let reopened = DiskThumbCache::open(&dir, 1024).expect("reopen");
    assert_eq!(reopened.len(), 2);
    assert!(reopened.get("https://cdn/c.jpg").is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reduced_motion_and_connect_settings_persist_via_platform() {
    use deezer_ui::{MemoryPlatform, PlatformCapabilities};

    let plat = MemoryPlatform::default();
    let mut s = plat.load_settings();
    assert!(!s.reduced_motion);
    assert!(!s.connect_host_enabled);
    assert_eq!(s.connect_auth_mode, "account");
    assert_eq!(s.connect_port, 7654);

    s.reduced_motion = true;
    s.connect_host_enabled = true;
    s.connect_auth_mode = "token".to_string();
    s.connect_port = 7777;
    s.connect_token = "abc-tok".to_string();
    plat.save_settings(&s).expect("save");

    let reloaded = plat.load_settings();
    assert!(reloaded.reduced_motion);
    assert!(reloaded.connect_host_enabled);
    assert_eq!(reloaded.connect_auth_mode, "token");
    assert_eq!(reloaded.connect_port, 7777);
    assert_eq!(reloaded.connect_token, "abc-tok");
}

#[test]
fn format_added_date_handles_missing_and_leap_dates() {
    use deezer_ui::format_added_date;

    assert_eq!(format_added_date(None), "—");
    assert_eq!(format_added_date(Some(0)), "—");
    assert_eq!(format_added_date(Some(-500)), "—");
    // 2024-02-29T00:00:00Z
    assert_eq!(format_added_date(Some(1_709_164_800)), "29/02/2024");
    // 2026-12-13T14:30:00Z
    assert_eq!(format_added_date(Some(1_797_172_200)), "13/12/2026");
}

#[test]
fn track_sort_toggle_and_apply_across_columns() {
    use std::sync::Arc;
    use deezer_ui::{
        AppModel, Route, SortDir, TrackListScope, TrackSort, TrackSortKey, UiSettings,
        apply_track_sort_and_filter,
    };

    // Toggle behavior: Added starts Desc, others start Asc; repeating flips dir; Default resets.
    let mut sort = TrackSort::default();
    assert!(sort.is_default());

    sort.toggle_key(TrackSortKey::Added);
    assert_eq!(sort.key, TrackSortKey::Added);
    assert_eq!(sort.dir, SortDir::Desc);

    sort.toggle_key(TrackSortKey::Added);
    assert_eq!(sort.dir, SortDir::Asc);

    sort.toggle_key(TrackSortKey::Title);
    assert_eq!(sort.key, TrackSortKey::Title);
    assert_eq!(sort.dir, SortDir::Asc);

    sort.toggle_key(TrackSortKey::Title);
    assert_eq!(sort.dir, SortDir::Desc);

    sort.toggle_key(TrackSortKey::Default);
    assert!(sort.is_default());

    use deezer_core::models::Artist;

    // Build test tracks with distinct titles, artists, albums, durations, and added_at.
    let mut t1 = sample_track("1", "zebra", 240_000);
    t1.artists = vec![Artist {
        id: "a1".into(),
        name: "Charlie".into(),
        role: None,
    }];
    t1.album_name = "Beta Album".into();
    t1.added_at = Some(100);

    let mut t2 = sample_track("2", "Alpha", 120_000);
    t2.artists = vec![Artist {
        id: "a2".into(),
        name: "alice".into(),
        role: None,
    }];
    t2.album_name = "gamma Album".into();
    t2.added_at = None;

    let mut t3 = sample_track("3", "middle", 180_000);
    t3.artists = vec![Artist {
        id: "a3".into(),
        name: "Bob".into(),
        role: None,
    }];
    t3.album_name = "alpha Album".into();
    t3.added_at = Some(300);

    let raw = Arc::new(vec![t1, t2, t3]);

    // Zero-alloc fast path on default sort + empty filter.
    let same = apply_track_sort_and_filter(&raw, "   ", TrackSort::default());
    assert!(Arc::ptr_eq(&raw, &same));

    // Title Asc (case-insensitive)
    let by_title = apply_track_sort_and_filter(
        &raw,
        "",
        TrackSort {
            key: TrackSortKey::Title,
            dir: SortDir::Asc,
        },
    );
    let ids_title: Vec<&str> = by_title.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_title, vec!["2", "3", "1"]);

    // Artist Desc (case-insensitive)
    let by_artist = apply_track_sort_and_filter(
        &raw,
        "",
        TrackSort {
            key: TrackSortKey::Artist,
            dir: SortDir::Desc,
        },
    );
    let ids_artist: Vec<&str> = by_artist.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_artist, vec!["1", "3", "2"]);

    // Album Asc
    let by_album = apply_track_sort_and_filter(
        &raw,
        "",
        TrackSort {
            key: TrackSortKey::Album,
            dir: SortDir::Asc,
        },
    );
    let ids_album: Vec<&str> = by_album.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_album, vec!["3", "1", "2"]);

    // Added Desc & Asc: None ALWAYS stays last!
    let by_added_desc = apply_track_sort_and_filter(
        &raw,
        "",
        TrackSort {
            key: TrackSortKey::Added,
            dir: SortDir::Desc,
        },
    );
    let ids_added_desc: Vec<&str> = by_added_desc.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_added_desc, vec!["3", "1", "2"]);

    let by_added_asc = apply_track_sort_and_filter(
        &raw,
        "",
        TrackSort {
            key: TrackSortKey::Added,
            dir: SortDir::Asc,
        },
    );
    let ids_added_asc: Vec<&str> = by_added_asc.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_added_asc, vec!["1", "3", "2"]);

    // Duration Desc + substring filter combined
    let filtered_dur = apply_track_sort_and_filter(
        &raw,
        "album",
        TrackSort {
            key: TrackSortKey::Duration,
            dir: SortDir::Desc,
        },
    );
    let ids_dur: Vec<&str> = filtered_dur.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids_dur, vec!["1", "3", "2"]);

    // Per-scope independence on AppModel
    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    model.toggle_track_sort(TrackListScope::Playlist, TrackSortKey::Added);
    assert_eq!(model.track_sort(TrackListScope::Playlist).key, TrackSortKey::Added);
    assert_eq!(model.track_sort(TrackListScope::Playlist).dir, SortDir::Desc);
    assert!(model.track_sort(TrackListScope::Album).is_default());
    assert!(model.track_sort(TrackListScope::Favorites).is_default());
    assert!(model.track_sort(TrackListScope::Artist).is_default());
    assert!(model.track_sort(TrackListScope::Search).is_default());
}

#[test]
fn app_assets_resolves_every_registered_icon_svg() {
    use deezer_ui::{APP_ICON_PATH, AppAssets, FilledIcon, all_registered_icon_paths};
    use gpui::AssetSource as _;

    let icon_png = AppAssets
        .load(APP_ICON_PATH)
        .expect("load app icon")
        .expect("app icon present");
    assert!(icon_png.starts_with(b"\x89PNG\r\n\x1a\n"));

    let registered = all_registered_icon_paths();
    assert!(registered.len() >= 40);

    for path in &registered {
        let bytes = AppAssets
            .load(path.as_ref())
            .expect("load ok")
            .unwrap_or_else(|| panic!("missing icon asset for {path}"));
        let text = std::str::from_utf8(bytes.as_ref()).expect("svg utf8");
        assert!(text.contains("<svg"), "asset {path} should be valid SVG");
    }

    // Empty path returns None; missing unknown path returns None.
    assert!(AppAssets.load("").expect("empty load").is_none());
    assert!(
        AppAssets
            .load("icons/does-not-exist.svg")
            .expect("missing load")
            .is_none()
    );

    // Filled overrides load solid currentColor SVGs.
    for f in FilledIcon::ALL {
        let bytes = AppAssets
            .load(f.path_str())
            .expect("filled load")
            .expect("filled bytes");
        let text = std::str::from_utf8(bytes.as_ref()).expect("utf8");
        assert!(text.contains("fill=\"currentColor\""));
    }

    // `list("icons/")` returns sorted, deduplicated entries matching all registered paths.
    let listed = AppAssets.list("icons/").expect("list icons");
    let mut expected = listed.clone();
    expected.sort();
    expected.dedup();
    assert_eq!(listed, expected);
    assert!(listed.contains(&APP_ICON_PATH.into()));
    assert_eq!(listed.len(), registered.len() + 1);
}

#[test]
fn bundled_fonts_have_valid_sfnt_headers_and_tokens() {
    use deezer_ui::{BUNDLED_FONTS, FONT_BODY, FONT_DISPLAY, ThemeTokens};

    assert_eq!(BUNDLED_FONTS.len(), 5);
    assert_eq!(FONT_BODY, "Noto Sans");
    assert_eq!(FONT_DISPLAY, "Carter One");

    for (name, bytes) in BUNDLED_FONTS {
        assert!(
            bytes.len() > 32 * 1024,
            "bundled font {name} unexpectedly small: {} bytes",
            bytes.len()
        );
        let magic = &bytes[..4];
        assert!(
            magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO",
            "bundled font {name} has invalid SFNT header: {magic:?}"
        );
    }

    let dark = ThemeTokens::dark();
    assert_eq!(dark.font_body, FONT_BODY);
    assert_eq!(dark.font_display, FONT_DISPLAY);

    let light = ThemeTokens::light();
    assert_eq!(light.font_body, FONT_BODY);
    assert_eq!(light.font_display, FONT_DISPLAY);
}

#[test]
fn theme_presets_support_official_and_rust_light_dark() {
    use deezer_ui::{AppModel, Route, ThemeMode, ThemePreset, ThemeTokens, UiSettings};

    assert_eq!(ThemePreset::ALL.len(), 4);
    assert_eq!(ThemePreset::default(), ThemePreset::OfficialDark);

    let off_dark = ThemeTokens::for_preset(ThemePreset::OfficialDark);
    let rust_dark = ThemeTokens::for_preset(ThemePreset::RustDark);
    assert_eq!(rust_dark.mode, ThemeMode::Dark);
    assert_eq!(rust_dark.bg_canvas, off_dark.bg_canvas);
    assert_eq!(rust_dark.bg_chrome, off_dark.bg_chrome);
    assert_eq!(rust_dark.bg_surface, off_dark.bg_surface);
    assert_eq!(rust_dark.text_primary, off_dark.text_primary);
    assert_ne!(rust_dark.accent, off_dark.accent);
    assert_ne!(rust_dark.accent_violet, off_dark.accent_violet);
    // Rust accent has higher red channel than blue (orange, not purple/lavender).
    assert!(rust_dark.accent.r > rust_dark.accent.b);
    assert!(rust_dark.accent_violet.r > rust_dark.accent_violet.b);

    let off_light = ThemeTokens::for_preset(ThemePreset::OfficialLight);
    let rust_light = ThemeTokens::for_preset(ThemePreset::RustLight);
    assert_eq!(rust_light.mode, ThemeMode::Light);
    assert_eq!(rust_light.bg_canvas, off_light.bg_canvas);
    assert_eq!(rust_light.bg_chrome, off_light.bg_chrome);
    assert_eq!(rust_light.bg_surface, off_light.bg_surface);
    assert_eq!(rust_light.text_primary, off_light.text_primary);
    assert_ne!(rust_light.accent, off_light.accent);
    assert_ne!(rust_light.accent_violet, off_light.accent_violet);
    assert!(rust_light.accent.r > rust_light.accent.b);

    // Legacy dark_mode fallback + round-trip string parsing.
    assert_eq!(
        ThemePreset::from_str_or_legacy(None, true),
        ThemePreset::OfficialDark
    );
    assert_eq!(
        ThemePreset::from_str_or_legacy(None, false),
        ThemePreset::OfficialLight
    );
    for preset in ThemePreset::ALL {
        assert_eq!(
            ThemePreset::from_str_or_legacy(Some(preset.as_str()), !preset.is_dark()),
            preset
        );
    }

    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    model.set_theme_preset(ThemePreset::RustLight);
    assert_eq!(model.theme_preset(), ThemePreset::RustLight);
    assert_eq!(model.theme_mode(), ThemeMode::Light);
    assert!(!model.settings.dark_mode);
}

#[test]
fn app_model_cloud_queue_reconcile_auto_adopts_paused_and_prompts_when_playing() {
    use deezer_audio::player::PlaybackState;
    use deezer_core::queue::RepeatMode;
    use deezer_core::queue_sync::{
        DEFAULT_QUEUE_CONFIGURATION, HydratedQueue, RemoteDecision, SyncedQueueItem,
        SyncedQueueSnapshot,
    };

    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    assert!(model.settings.cloud_queue_sync);
    assert!(model.queue_sync_conflict_device.is_none());

    let make_snap = |ver: &str, ua: &str, pos: usize| SyncedQueueSnapshot {
        version: Some(ver.to_string()),
        local_queue_id: "remote-official-client".to_string(),
        locally_updated_at: "2026-12-16T20:34:00.000Z".to_string(),
        items: vec![
            SyncedQueueItem {
                track_id: "100".into(),
                local_queue_item_id: "i1".into(),
                context_id: "0".into(),
                unshuffled_position: 0,
            },
            SyncedQueueItem {
                track_id: "200".into(),
                local_queue_item_id: "i2".into(),
                context_id: "1".into(),
                unshuffled_position: 1,
            },
        ],
        original_items: None,
        position: pos,
        progress_ms: 15_000,
        repeat: RepeatMode::All,
        shuffle: false,
        context_type: "album".into(),
        context_id: "alb-1".into(),
        remote_user_agent: Some(ua.to_string()),
        queue_configuration: DEFAULT_QUEUE_CONFIGURATION.into(),
    };

    // Stopped -> AutoAdopt without stopping playback.
    model.playback_state = PlaybackState::Stopped;
    assert!(matches!(
        model.reconcile_remote_queue(make_snap("v1", "Deezer/8.0 Electron", 1)),
        RemoteDecision::AutoAdopt {
            stop_playback: false,
            ..
        }
    ));
    assert!(model.queue_sync_conflict_device.is_none());

    // Apply hydrated queue cleanly.
    model.apply_hydrated_queue(HydratedQueue {
        items: vec![sample_track("100", "First", 180_000), sample_track("200", "Second", 200_000)],
        order: None,
        position: 1,
        progress_ms: 15_000,
        repeat: RepeatMode::All,
        shuffle: false,
        source_label: "Synced · Deezer Desktop".into(),
    });
    assert_eq!(model.queue.current().unwrap().id, "200");
    assert_eq!(model.position_ms, 15_000);
    assert_eq!(model.queue.repeat(), RepeatMode::All);

    // Actively playing + identical tracks/cursor -> Ignore (no spurious stop on heartbeats).
    model.playback_state = PlaybackState::Playing;
    assert_eq!(
        model.reconcile_remote_queue(make_snap("v1b", "Deezer/8.0 Electron", 1)),
        RemoteDecision::Ignore
    );

    // Actively playing + remote device changes track/cursor -> Official behavior:
    // AutoAdopt with stop_playback == true (auto-stops local playback and adopts remote queue).
    assert!(matches!(
        model.reconcile_remote_queue(make_snap("v2", "Deezer/8.0 Electron", 0)),
        RemoteDecision::AutoAdopt {
            stop_playback: true,
            ..
        }
    ));
    assert!(model.queue_sync_conflict_device.is_none());
}

#[test]
fn cloud_write_policy_safety_gate_matrix_and_destructive_confirm() {
    use deezer_core::models::Playlist;
    use deezer_ui::{CloudWriteAction, CloudWriteGateOutcome, CloudWritePolicy};

    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    // Safe defaults on fresh install
    assert_eq!(
        model.settings.cloud_write_policy,
        CloudWritePolicy::AskEveryTime
    );
    assert!(model.settings.library_auto_sync);
    assert_eq!(model.settings.library_sync_interval_secs, 90);
    assert!(model.settings.scrobble_listening_history);

    let fav_action = CloudWriteAction::ToggleFavoriteTrack {
        track: Box::new(sample_track("42", "One More Time", 320_000)),
        add: true,
    };

    // 1. AskEveryTime stashes pending action and never executes immediately
    assert_eq!(
        model.evaluate_cloud_write(fav_action.clone()),
        CloudWriteGateOutcome::NeedsConfirmation
    );
    assert!(model.pending_cloud_write.is_some());

    // 2. Resolving with AskEveryTime returns the action and keeps policy as AskEveryTime
    let resolved = model.resolve_pending_cloud_write(CloudWritePolicy::AskEveryTime);
    assert_eq!(resolved, Some(fav_action.clone()));
    assert!(model.pending_cloud_write.is_none());
    assert_eq!(
        model.settings.cloud_write_policy,
        CloudWritePolicy::AskEveryTime
    );

    // 3. Resolving with AllowSilently mutes future prompts for normal writes
    assert_eq!(
        model.evaluate_cloud_write(fav_action.clone()),
        CloudWriteGateOutcome::NeedsConfirmation
    );
    let resolved = model.resolve_pending_cloud_write(CloudWritePolicy::AllowSilently);
    assert_eq!(resolved, Some(fav_action.clone()));
    assert_eq!(
        model.settings.cloud_write_policy,
        CloudWritePolicy::AllowSilently
    );
    assert_eq!(
        model.evaluate_cloud_write(fav_action.clone()),
        CloudWriteGateOutcome::ExecuteNow
    );

    // 4. Catastrophic DeletePlaylist ALWAYS requires confirmation even under AllowSilently
    let delete_action = CloudWriteAction::DeletePlaylist {
        playlist: Box::new(Playlist {
            id: "101".into(),
            name: "Roadtrip".into(),
            description: String::new(),
            owner: "Me".into(),
            owner_id: "777".into(),
            is_loved_track: false,
            status: deezer_core::PlaylistStatus::Public,
            checksum: "c1".into(),
            date_mod: String::new(),
            track_count: 15,
            artwork_url: String::new(),
        }),
    };
    assert!(delete_action.is_destructive());
    assert_eq!(
        model.evaluate_cloud_write(delete_action),
        CloudWriteGateOutcome::NeedsConfirmation
    );

    // 5. Resolving with ReadOnly cancels the pending action and hard-blocks all future writes
    let cancelled = model.resolve_pending_cloud_write(CloudWritePolicy::ReadOnly);
    assert!(cancelled.is_none());
    assert_eq!(model.settings.cloud_write_policy, CloudWritePolicy::ReadOnly);
    assert_eq!(
        model.evaluate_cloud_write(fav_action),
        CloudWriteGateOutcome::BlockedReadOnly
    );
    assert!(model.pending_cloud_write.is_none());
}

#[test]
fn app_model_apply_library_snapshot_is_idempotent_and_tracks_changes() {
    use deezer_core::{Album, LibrarySnapshot, Playlist};

    let mut model = AppModel::new(UiSettings::default(), Route::Home);
    let snap = LibrarySnapshot {
        playlists: vec![Playlist {
            id: "10".into(),
            name: "Chill".into(),
            description: String::new(),
            owner: "Me".into(),
            owner_id: "777".into(),
            is_loved_track: false,
            status: deezer_core::PlaylistStatus::Public,
            checksum: "v1".into(),
            date_mod: "2026-12-16".into(),
            track_count: 5,
            artwork_url: String::new(),
        }],
        favorites: vec![sample_track("1", "Track 1", 180_000)],
        saved_albums: vec![Album {
            id: "alb1".into(),
            name: "Discovery".into(),
            ..Default::default()
        }],
        favorite_artists: vec![],
        recently_played: vec![deezer_core::RecentlyPlayedItem::Podcast(
            deezer_core::Podcast {
                id: "pod-9".into(),
                name: "Tech Talk".into(),
                ..Default::default()
            },
        )],
    };

    let diff1 = model.apply_library_snapshot(snap.clone());
    assert!(diff1.any_changed());
    assert!(model.saved_album_ids.contains("alb1"));
    assert_eq!(model.recently_played.len(), 1);

    // Applying identical snapshot produces empty diff (no UI scroll disruption)
    let diff2 = model.apply_library_snapshot(snap);
    assert!(!diff2.any_changed());
}

#[test]
fn app_model_reset_profile_session_clears_account_data_and_preserves_prefs() {
    use std::sync::Arc;

    use deezer_ui::ThemePreset;

    let mut settings = UiSettings {
        theme_preset: ThemePreset::RustLight,
        stream_quality: AudioQuality::Flac,
        cloud_queue_sync: true,
        profile_id: Some("2002".into()),
        ..UiSettings::default()
    };
    let _ = &mut settings;

    let mut model = AppModel::new(settings, Route::Home);
    model
        .queue
        .replace_all(vec![sample_track("1", "Track 1", 180_000)], 0);
    model.favorites = Arc::new(vec![sample_track("1", "Track 1", 180_000)]);
    model.favorite_ids.insert("1".into());
    model.saved_album_ids.insert("alb1".into());
    model.favorite_artist_ids.insert("art1".into());
    model.flow_active = true;
    model.flow_tracks.push(sample_track("2", "Flow", 200_000));
    model.queue_sync_conflict_device = Some("Other Device".into());
    model.queue_sync_conflict_track_count = 12;

    model.reset_profile_session();

    assert!(model.queue.is_empty());
    assert!(model.favorites.is_empty());
    assert!(model.favorite_ids.is_empty());
    assert!(model.saved_album_ids.is_empty());
    assert!(model.favorite_artist_ids.is_empty());
    assert!(!model.flow_active);
    assert!(model.flow_tracks.is_empty());
    assert!(model.queue_sync_conflict_device.is_none());
    assert_eq!(model.queue_sync_conflict_track_count, 0);

    // Non-account app preferences stay intact across profile switch.
    assert_eq!(model.settings.theme_preset, ThemePreset::RustLight);
    assert_eq!(model.settings.stream_quality, AudioQuality::Flac);
    assert!(model.settings.cloud_queue_sync);
}
