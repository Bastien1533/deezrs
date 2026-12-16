//! Reactive UI application state (`AppModel` + `AppStore`) bridging Tokio
//! `DeezerClient`, `AudioPlayer`, `PlayQueue`, and `DownloadManager` onto GPUI.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use deezer_audio::dsp::{EqConfig, EqPreset};
use deezer_audio::output::AudioDevice;
use deezer_audio::player::{AudioEvent, AudioPlayer, PlaybackState};
use deezer_core::cache::MediaCache;
use deezer_core::client::DeezerClient;
use deezer_core::downloader::{
    CancellationToken, DownloadConfig, DownloadEvent, DownloadManager,
};
use deezer_core::error::DeezerError;
use deezer_core::models::{
    Account, Album, ArtistInfo, ArtistPage, AudioQuality, Chart, DownloadQuality, Lyrics,
    MediaFormat, Playlist, Podcast, PrepareStreamOptions, SearchResults, Track,
};
use deezer_core::queue::{PlayQueue, RepeatMode};
use deezer_core::tagger::{RetagFields, refresh_tags_merge, read_isrc};
use gpui::{AppContext, Context, Entity, Render, Window};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::mpsc;

use crate::artwork::ArtworkCache;
use crate::layout::SafeAreaInsets;
use crate::platform::{PlatformCapabilities, UiSettings};
use crate::theme::{ThemeMode, format_speed_bps};

/// Top-level route inside the Deezer UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Login,
    Home,
    Explore,
    Search,
    FavouriteTracks,
    Playlists,
    Albums,
    Artists,
    Podcasts,
    Downloads,
    AlbumDetail(String),
    PlaylistDetail(String),
    ArtistDetail(String),
    Settings,
}

/// Back / Forward navigation history stack (`<` `>` arrows in sidebar).
#[derive(Debug, Clone)]
pub struct NavHistory {
    back: Vec<Route>,
    current: Route,
    forward: Vec<Route>,
}

impl NavHistory {
    pub fn new(initial: Route) -> Self {
        Self {
            back: Vec::new(),
            current: initial,
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> &Route {
        &self.current
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn navigate(&mut self, next: Route) {
        if self.current == next {
            return;
        }
        let prev = std::mem::replace(&mut self.current, next);
        self.back.push(prev);
        self.forward.clear();
    }

    pub fn reset_to(&mut self, route: Route) {
        self.back.clear();
        self.forward.clear();
        self.current = route;
    }

    pub fn go_back(&mut self) -> Option<&Route> {
        let prev = self.back.pop()?;
        let cur = std::mem::replace(&mut self.current, prev);
        self.forward.push(cur);
        Some(&self.current)
    }

    pub fn go_forward(&mut self) -> Option<&Route> {
        let next = self.forward.pop()?;
        let cur = std::mem::replace(&mut self.current, next);
        self.back.push(cur);
        Some(&self.current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AuthErrorKind {
    #[default]
    None,
    ArlExpired,
    NoNetwork(String),
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchTab {
    #[default]
    All,
    Tracks,
    Albums,
    Playlists,
    Artists,
    Podcasts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtistTab {
    #[default]
    Discography,
    TopTracks,
    SimilarArtists,
    Playlists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NowPlayingTab {
    #[default]
    Artwork,
    Lyrics,
    Equalizer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadsTab {
    #[default]
    Queue,
    Offline,
    Settings,
}

/// Active overlay/popover rendered above the main 3-zone shell.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum OverlayState {
    #[default]
    None,
    QueueOverlay(NowPlayingTab),
    SoundPopover,
    RecentSearches,
    TrackContextMenu(Box<Track>),
}

/// One row tracked in `DownloadsView`.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadRow {
    pub job_id: u64,
    pub track_id: String,
    pub title: String,
    pub bytes: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub status_label: String,
    pub completed_path: Option<PathBuf>,
    pub actual_format: Option<MediaFormat>,
    pub substituted: bool,
    pub error: Option<String>,
    pub finished: bool,
}

impl DownloadRow {
    pub fn progress_fraction(&self) -> f32 {
        if self.finished && self.error.is_none() {
            return 1.0;
        }
        match self.total {
            Some(t) if t > 0 => (self.bytes as f32 / t as f32).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }
}

/// Metadata & playback snapshot forwarded to desktop OS media controls (`souvlaki`).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaSyncSnapshot {
    pub track: Option<Track>,
    pub playback_state: PlaybackState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub shuffle: bool,
}

/// Lightweight reactive playback clock observed by `PlayerBarView` so 200 ms
/// position ticks do not trigger full-window `RootView` re-renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackClock {
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playback_state: PlaybackState,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self {
            position_ms: 0,
            duration_ms: 0,
            playback_state: PlaybackState::Stopped,
        }
    }
}

/// Pure, synchronously testable application state model.
pub struct AppModel {
    pub nav: NavHistory,
    pub account: Account,
    pub auth_loading: bool,
    pub auth_error: AuthErrorKind,

    pub queue: PlayQueue,
    pub playback_state: PlaybackState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub current_format: Option<MediaFormat>,
    pub current_source_label: String,

    pub volume: f32,
    pub muted: bool,
    pub pre_mute_volume: f32,
    pub eq_config: EqConfig,
    pub sleep_timer_label: Option<String>,
    pub audio_devices: Vec<AudioDevice>,

    pub overlay: OverlayState,
    pub search_tab: SearchTab,
    pub artist_tab: ArtistTab,
    pub downloads_tab: DownloadsTab,
    pub sidebar_collapsed: bool,
    pub safe_area: SafeAreaInsets,

    pub charts: Option<Chart>,
    pub flow_tracks: Vec<Track>,
    pub flow_active: bool,
    pub flow_refetching: bool,
    pub recently_played: Vec<Track>,
    pub favorites: Arc<Vec<Track>>,
    pub favorite_ids: HashSet<String>,
    pub user_playlists: Arc<Vec<Playlist>>,
    pub saved_albums: Arc<Vec<Album>>,
    pub saved_artists: Arc<Vec<ArtistInfo>>,
    pub favorite_artist_ids: HashSet<String>,
    pub podcasts: Vec<Podcast>,

    pub search_query: String,
    pub recent_searches: Vec<String>,
    pub search_results: Option<SearchResults>,
    pub search_loading: bool,

    pub detail_album: Option<(Album, Arc<Vec<Track>>)>,
    pub detail_playlist: Option<(Playlist, Arc<Vec<Track>>)>,
    pub detail_artist: Option<ArtistPage>,
    pub detail_filter: String,
    pub detail_loading: bool,

    pub current_lyrics: Option<Lyrics>,
    pub downloads: Vec<DownloadRow>,
    pub local_files: Vec<PathBuf>,
    pub status_banner: Option<String>,

    // Editable UI input buffers (for Login ARL, Search, inline Track filter, New Playlist, Retagger)
    pub arl_input: String,
    pub new_playlist_title: String,
    pub show_new_playlist_input: bool,
    pub library_filter: String,
    pub settings: UiSettings,
    pub carousel_offset_recent: usize,
    pub carousel_offset_charts: usize,
}

impl AppModel {
    pub fn new(settings: UiSettings, initial_route: Route) -> Self {
        let eq_config = EqConfig::new(
            settings.eq_enabled,
            settings.mono_downmix,
            settings.eq_preamp_db,
            settings.eq_gains_db,
            settings.eq_preset,
            44_100,
        );
        let mut queue = PlayQueue::new();
        queue.set_repeat(settings.repeat_mode);
        queue.set_shuffle(settings.shuffle);

        Self {
            nav: NavHistory::new(initial_route),
            account: Account::default(),
            auth_loading: false,
            auth_error: AuthErrorKind::None,
            queue,
            playback_state: PlaybackState::Stopped,
            position_ms: 0,
            duration_ms: 0,
            current_format: None,
            current_source_label: "Queue".to_string(),
            volume: settings.volume.clamp(0.0, 1.0),
            muted: false,
            pre_mute_volume: settings.volume.clamp(0.0, 1.0),
            eq_config,
            sleep_timer_label: None,
            audio_devices: Vec::new(),
            overlay: OverlayState::None,
            search_tab: SearchTab::All,
            artist_tab: ArtistTab::Discography,
            downloads_tab: DownloadsTab::Queue,
            sidebar_collapsed: false,
            safe_area: SafeAreaInsets::default(),
            charts: None,
            flow_tracks: Vec::new(),
            flow_active: false,
            flow_refetching: false,
            recently_played: Vec::new(),
            favorites: Arc::new(Vec::new()),
            favorite_ids: HashSet::new(),
            user_playlists: Arc::new(Vec::new()),
            saved_albums: Arc::new(Vec::new()),
            saved_artists: Arc::new(Vec::new()),
            favorite_artist_ids: HashSet::new(),
            podcasts: Vec::new(),
            search_query: String::new(),
            recent_searches: Vec::new(),
            search_results: None,
            search_loading: false,
            detail_album: None,
            detail_playlist: None,
            detail_artist: None,
            detail_filter: String::new(),
            detail_loading: false,
            current_lyrics: None,
            downloads: Vec::new(),
            local_files: Vec::new(),
            status_banner: None,
            arl_input: settings.arl.clone().unwrap_or_default(),
            new_playlist_title: String::new(),
            show_new_playlist_input: false,
            library_filter: String::new(),
            settings,
            carousel_offset_recent: 0,
            carousel_offset_charts: 0,
        }
    }

    pub fn theme_mode(&self) -> ThemeMode {
        if self.settings.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        }
    }

    pub fn set_volume(&mut self, v: f32) {
        let clamped = v.clamp(0.0, 1.0);
        self.volume = clamped;
        self.settings.volume = clamped;
        if clamped > 0.0 {
            self.muted = false;
            self.pre_mute_volume = clamped;
        }
    }

    pub fn toggle_mute(&mut self) -> f32 {
        if self.muted {
            self.muted = false;
            let restore = if self.pre_mute_volume > 0.01 {
                self.pre_mute_volume
            } else {
                0.5
            };
            self.volume = restore;
            self.settings.volume = restore;
        } else {
            self.muted = true;
            if self.volume > 0.0 {
                self.pre_mute_volume = self.volume;
            }
            self.volume = 0.0;
        }
        self.volume
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        let next = self.queue.cycle_repeat();
        self.settings.repeat_mode = next;
        next
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        let next = !self.queue.is_shuffled();
        self.queue.set_shuffle(next);
        self.settings.shuffle = next;
        next
    }

    pub fn record_recent_search(&mut self, query: &str) {
        let q = query.trim();
        if q.is_empty() {
            return;
        }
        self.recent_searches
            .retain(|existing| !existing.eq_ignore_ascii_case(q));
        self.recent_searches.insert(0, q.to_string());
        self.recent_searches.truncate(12);
    }

    pub fn record_recently_played(&mut self, track: &Track) {
        self.recently_played.retain(|t| t.id != track.id);
        self.recently_played.insert(0, track.clone());
        self.recently_played.truncate(30);
    }

    pub fn set_favorites(&mut self, tracks: Vec<Track>) {
        self.favorite_ids = tracks.iter().map(|t| t.id.clone()).collect();
        let mut albums_seen = HashSet::new();
        let mut albums = Vec::new();
        for t in &tracks {
            if !t.album_id.is_empty() && albums_seen.insert(t.album_id.clone()) {
                albums.push(Album {
                    id: t.album_id.clone(),
                    name: t.album_name.clone(),
                    artists: t.artists.clone(),
                    artwork_url: t.artwork_url.clone(),
                    artwork_md5: t.artwork_md5.clone(),
                    release_date: t.release_date.clone(),
                    ..Default::default()
                });
            }
        }
        if !albums.is_empty() {
            self.saved_albums = Arc::new(albums);
        }
        self.favorites = Arc::new(tracks);
    }

    pub fn set_favorite_artists(&mut self, artists: Vec<ArtistInfo>) {
        self.favorite_artist_ids = artists.iter().map(|a| a.id.clone()).collect();
        self.saved_artists = Arc::new(artists);
    }

    /// Number of queued tracks remaining after the current cursor.
    pub fn remaining_tracks_after_current(&self) -> usize {
        let Some(cur) = self.queue.current_index() else {
            return 0;
        };
        self.queue.len().saturating_sub(cur + 1)
    }

    /// Deduplicate an incoming Flow batch against the recent queue tail, append it,
    /// and update `flow_tracks`. Returns the number of tracks added.
    pub fn append_flow_batch(&mut self, incoming: Vec<Track>) -> usize {
        if incoming.is_empty() {
            return 0;
        }
        let ordered = self.queue.ordered_tracks();
        let tail_start = ordered.len().saturating_sub(20);
        let recent_ids: HashSet<&str> = ordered[tail_start..]
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        let filtered: Vec<Track> = incoming
            .iter()
            .filter(|t| !recent_ids.contains(t.id.as_str()))
            .cloned()
            .collect();
        let to_append = if filtered.is_empty() {
            incoming
        } else {
            filtered
        };
        let added = to_append.len();
        self.flow_tracks = to_append.clone();
        for t in to_append {
            self.queue.append(t);
        }
        added
    }

    /// Apply a `deezer_audio::AudioEvent` to the UI model. Returns `Some(next_track)`
    /// if the UI should initiate playback of the next queue item.
    pub fn apply_audio_event(&mut self, ev: AudioEvent) -> Option<Track> {
        match ev {
            AudioEvent::StateChanged(st) => {
                self.playback_state = st;
                None
            }
            AudioEvent::PositionTick {
                position_ms,
                duration_ms,
            } => {
                self.position_ms = position_ms;
                if duration_ms > 0 {
                    self.duration_ms = duration_ms;
                }
                None
            }
            AudioEvent::TrackFinished { .. } => {
                self.position_ms = 0;
                if let Some(next) = self.queue.next_track().cloned() {
                    self.duration_ms = next.duration_ms;
                    self.record_recently_played(&next);
                    Some(next)
                } else {
                    self.playback_state = PlaybackState::Stopped;
                    None
                }
            }
            AudioEvent::PreloadedTransitioned { track_id } => {
                if let Some(next) = self.queue.next_track().cloned() {
                    if next.id != track_id {
                        // Sync cursor if possible.
                        if let Some(pos) = self
                            .queue
                            .ordered_tracks()
                            .iter()
                            .position(|t| t.id == track_id)
                        {
                            self.queue.jump(pos);
                        }
                    }
                    self.duration_ms = next.duration_ms;
                    self.position_ms = 0;
                    self.record_recently_played(&next);
                }
                None
            }
            AudioEvent::DeviceLost(msg) => {
                self.playback_state = PlaybackState::Errored;
                self.status_banner = Some(format!("Audio device lost: {msg}"));
                None
            }
            AudioEvent::Error(msg) => {
                self.playback_state = PlaybackState::Errored;
                self.status_banner = Some(format!("Playback error: {msg}"));
                None
            }
        }
    }

    /// Apply a `DownloadEvent` from `DownloadManager`, updating or inserting rows.
    pub fn apply_download_event(&mut self, ev: DownloadEvent) {
        match ev {
            DownloadEvent::Pending {
                job_id,
                track_id,
                title,
            } => {
                self.downloads.insert(
                    0,
                    DownloadRow {
                        job_id,
                        track_id,
                        title,
                        bytes: 0,
                        total: None,
                        speed_bps: 0,
                        status_label: "Queued".to_string(),
                        completed_path: None,
                        actual_format: None,
                        substituted: false,
                        error: None,
                        finished: false,
                    },
                );
                self.downloads.truncate(2000);
            }
            DownloadEvent::Downloading {
                job_id,
                bytes,
                total,
                speed_bps,
                ..
            } => {
                if let Some(row) = self.downloads.iter_mut().find(|r| r.job_id == job_id) {
                    row.bytes = bytes;
                    row.total = total;
                    row.speed_bps = speed_bps;
                    row.status_label = if speed_bps > 0 {
                        format!("Downloading · {}", format_speed_bps(speed_bps))
                    } else {
                        "Downloading".to_string()
                    };
                }
            }
            DownloadEvent::Decrypting { job_id, .. } => {
                if let Some(row) = self.downloads.iter_mut().find(|r| r.job_id == job_id) {
                    row.status_label = "Decrypting".to_string();
                }
            }
            DownloadEvent::Tagging { job_id, .. } => {
                if let Some(row) = self.downloads.iter_mut().find(|r| r.job_id == job_id) {
                    row.status_label = "Tagging".to_string();
                }
            }
            DownloadEvent::Completed {
                job_id,
                path,
                actual_format,
                substituted,
                skipped,
                ..
            } => {
                if let Some(row) = self.downloads.iter_mut().find(|r| r.job_id == job_id) {
                    row.finished = true;
                    row.completed_path = Some(path.clone());
                    row.actual_format = Some(actual_format.clone());
                    row.substituted = substituted;
                    row.speed_bps = 0;
                    row.status_label = if skipped {
                        "Skipped (exists)".to_string()
                    } else if substituted {
                        format!("Completed (alt · {})", actual_format.as_deezer_str())
                    } else {
                        format!("Completed · {}", actual_format.as_deezer_str())
                    };
                }
                if !self.local_files.contains(&path) && path.exists() {
                    self.local_files.insert(0, path);
                }
            }
            DownloadEvent::Failed { job_id, error, .. } => {
                if let Some(row) = self.downloads.iter_mut().find(|r| r.job_id == job_id) {
                    row.finished = true;
                    row.speed_bps = 0;
                    row.error = Some(error.clone());
                    row.status_label = format!("Failed: {error}");
                }
            }
        }
    }

    pub fn clear_finished_downloads(&mut self) {
        self.downloads.retain(|r| !r.finished);
    }

    pub fn classify_auth_error(err: &DeezerError) -> AuthErrorKind {
        match err {
            DeezerError::ArlExpired => AuthErrorKind::ArlExpired,
            DeezerError::NoNetwork(msg) => AuthErrorKind::NoNetwork(msg.clone()),
            other => AuthErrorKind::Other(other.to_string()),
        }
    }

    pub fn media_sync_snapshot(&self) -> MediaSyncSnapshot {
        MediaSyncSnapshot {
            track: self.queue.current().cloned(),
            playback_state: self.playback_state,
            position_ms: self.position_ms,
            duration_ms: self.duration_ms,
            volume: self.volume,
            shuffle: self.queue.is_shuffled(),
        }
    }
}

/// GPUI entity bridging async Tokio operations and event streams into views.
pub struct AppStore {
    pub model: AppModel,
    pub playback_clock: Entity<PlaybackClock>,
    pub tokio: TokioHandle,
    pub client: Option<Arc<DeezerClient>>,
    pub player: Arc<AudioPlayer>,
    pub downloader: Option<Arc<DownloadManager>>,
    pub dl_cancel: CancellationToken,
    pub cache: Option<MediaCache>,
    pub platform: Arc<dyn PlatformCapabilities>,
    pub artwork: Arc<ArtworkCache>,
    pub media_sync_tx: Option<mpsc::UnboundedSender<MediaSyncSnapshot>>,
    play_seq: Arc<AtomicU64>,
}

impl AppStore {
    pub fn new(
        tokio: TokioHandle,
        player: Arc<AudioPlayer>,
        cache: Option<MediaCache>,
        platform: Arc<dyn PlatformCapabilities>,
        media_sync_tx: Option<mpsc::UnboundedSender<MediaSyncSnapshot>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = platform.load_settings();
        if settings.download_dir.as_os_str().is_empty() {
            settings.download_dir = platform.default_download_dir();
        }

        // Apply persisted audio settings immediately.
        player.set_volume(settings.volume);
        player.set_replay_gain(settings.replay_gain);
        player.set_gapless(settings.gapless);
        player.set_crossfade_ms(settings.crossfade_ms);
        player.set_eq_enabled(settings.eq_enabled);
        player.set_mono_downmix(settings.mono_downmix);
        player.set_eq_preamp(settings.eq_preamp_db);
        if settings.eq_preset != EqPreset::Custom && settings.eq_preset != EqPreset::Flat {
            player.set_eq_preset(settings.eq_preset);
        } else {
            player.set_eq_gains(settings.eq_gains_db);
        }
        if let Some(ref dev) = settings.output_device {
            let _ = player.set_device(Some(dev.clone()));
        }

        let initial_route = if settings
            .arl
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            Route::Home
        } else {
            Route::Login
        };

        let mut model = AppModel::new(settings, initial_route);
        model.audio_devices = player.devices().unwrap_or_default();
        model.eq_config = player.eq_config();

        let playback_clock = cx.new(|_| PlaybackClock {
            position_ms: 0,
            duration_ms: 0,
            playback_state: model.playback_state,
        });
        let artwork = Arc::new(ArtworkCache::new(Some(cx.svg_renderer())));

        let store = Self {
            model,
            playback_clock,
            tokio,
            client: None,
            player,
            downloader: None,
            dl_cancel: CancellationToken::new(),
            cache,
            platform,
            artwork,
            media_sync_tx,
            play_seq: Arc::new(AtomicU64::new(0)),
        };

        store.start_audio_event_loop(cx);
        store.start_artwork_event_loop(cx);
        store.scan_local_downloads_async(cx);

        // Kick off public charts immediately and attempt auto-login if ARL exists.
        if let Some(arl) = store.model.settings.arl.clone()
            && !arl.trim().is_empty()
        {
            // Defer initial auto-login onto GPUI foreground task right after Entity init.
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |store, cx| {
                    store.login_with_arl(arl, cx);
                });
            })
            .detach();
        } else {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |store, cx| {
                    store.load_public_charts(cx);
                });
            })
            .detach();
        }

        store
    }

    fn sync_clock(&self, cx: &mut gpui::App) {
        let pos = self.model.position_ms;
        let dur = self.model.duration_ms;
        let state = self.model.playback_state;
        self.playback_clock.update(cx, |clk, cx| {
            clk.position_ms = pos;
            clk.duration_ms = dur;
            clk.playback_state = state;
            cx.notify();
        });
    }

    fn start_artwork_event_loop(&self, cx: &mut Context<Self>) {
        let mut rx = self.artwork.subscribe();
        cx.spawn(async move |this, cx| {
            let mut last_notify = std::time::Instant::now() - Duration::from_secs(1);
            while let Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =
                rx.recv().await
            {
                while rx.try_recv().is_ok() {}
                let should_notify = last_notify.elapsed() >= Duration::from_millis(100);
                let res = this.update(cx, |store, cx| {
                    for img in store.artwork.take_evicted() {
                        cx.drop_image(img, None);
                    }
                    if should_notify {
                        last_notify = std::time::Instant::now();
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_audio_event_loop(&self, cx: &mut Context<Self>) {
        let mut rx = self.player.subscribe();
        cx.spawn(async move |this, cx| {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let res = this.update(cx, |store, cx| {
                            let is_tick = matches!(ev, AudioEvent::PositionTick { .. });
                            let is_finished = matches!(ev, AudioEvent::TrackFinished { .. });
                            let is_transitioned =
                                matches!(ev, AudioEvent::PreloadedTransitioned { .. });
                            let next_track = store.model.apply_audio_event(ev);
                            if let Some(track) = next_track {
                                store.start_track_stream(track, cx);
                            } else if is_finished && store.model.flow_active {
                                store.maybe_refetch_flow(true, cx);
                            } else {
                                if is_transitioned {
                                    store.preload_next_track(cx);
                                    store.maybe_refetch_flow(false, cx);
                                }
                                store.sync_media_controls();
                                store.sync_clock(cx);
                            }
                            let lyrics_visible = matches!(
                                store.model.overlay,
                                OverlayState::QueueOverlay(NowPlayingTab::Lyrics)
                            );
                            if !is_tick || lyrics_visible {
                                cx.notify();
                            }
                        });
                        if res.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    pub fn sync_media_controls(&self) {
        if let Some(ref tx) = self.media_sync_tx {
            let _ = tx.send(self.model.media_sync_snapshot());
        }
    }

    pub fn persist_settings(&self) {
        if let Err(e) = self.platform.save_settings(&self.model.settings) {
            tracing::warn!(error = %e, "failed to persist settings");
        }
    }

    pub fn rebuild_downloader(&mut self, cx: &mut Context<Self>) {
        let Some(ref client) = self.client else {
            self.downloader = None;
            return;
        };
        let mut cfg = DownloadConfig {
            quality: self.model.settings.download_quality,
            bitrate_fallback: self.model.settings.bitrate_fallback,
            isrc_fallback: self.model.settings.isrc_fallback,
            save_folder_cover: self.model.settings.save_folder_cover,
            save_lrc_lyrics: self.model.settings.save_lrc_lyrics,
            ..Default::default()
        };
        cfg.templates.folder_template = self.model.settings.folder_template.clone();
        cfg.templates.track_template = self.model.settings.track_template.clone();

        let mgr = Arc::new(DownloadManager::new(client.clone(), cfg));
        let mut rx = mgr.subscribe();
        self.downloader = Some(mgr);

        cx.spawn(async move |this, cx| {
            let mut last_progress_notify =
                std::time::Instant::now() - Duration::from_secs(1);
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let mut batch = Vec::with_capacity(32);
                        batch.push(ev);
                        while batch.len() < 256 {
                            match rx.try_recv() {
                                Ok(more) => batch.push(more),
                                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }

                        let res = this.update(cx, |store, cx| {
                            let mut has_state_change = false;
                            for ev in batch {
                                if !matches!(ev, DownloadEvent::Downloading { .. }) {
                                    has_state_change = true;
                                }
                                store.model.apply_download_event(ev);
                            }
                            if has_state_change
                                || last_progress_notify.elapsed()
                                    >= Duration::from_millis(120)
                            {
                                last_progress_notify = std::time::Instant::now();
                                cx.notify();
                            }
                        });
                        if res.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Navigation & Overlays
    // -------------------------------------------------------------------------

    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.model.overlay = OverlayState::None;
        match &route {
            Route::Home => {
                if self.model.charts.is_none() {
                    self.load_dashboard(cx);
                }
            }
            Route::Explore => {
                if self.model.charts.is_none() {
                    self.load_dashboard(cx);
                }
            }
            Route::Downloads => {
                self.scan_local_downloads_async(cx);
            }
            _ => {}
        }
        self.model.nav.navigate(route);
        cx.notify();
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.model.nav.go_back().is_some() {
            self.model.overlay = OverlayState::None;
            cx.notify();
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.model.nav.go_forward().is_some() {
            self.model.overlay = OverlayState::None;
            cx.notify();
        }
    }

    pub fn toggle_queue_overlay(&mut self, tab: NowPlayingTab, cx: &mut Context<Self>) {
        self.model.overlay = match self.model.overlay {
            OverlayState::QueueOverlay(cur) if cur == tab => OverlayState::None,
            _ => OverlayState::QueueOverlay(tab),
        };
        if matches!(self.model.overlay, OverlayState::QueueOverlay(_))
            && self.model.current_lyrics.is_none()
            && let Some(track) = self.model.queue.current().cloned()
        {
            self.load_lyrics(track.id, cx);
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Authentication & Data Loading
    // -------------------------------------------------------------------------

    pub fn load_public_charts(&mut self, cx: &mut Context<Self>) {
        let Ok(client) = DeezerClient::new("") else {
            return;
        };
        let client = Arc::new(client);
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.charts("0").await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(chart)) = res {
                    store.model.charts = Some(chart);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn login_with_arl(&mut self, arl: String, cx: &mut Context<Self>) {
        let trimmed = arl.trim().to_string();
        if trimmed.is_empty() {
            self.model.auth_error = AuthErrorKind::Other("Please paste a valid ARL cookie.".into());
            cx.notify();
            return;
        }
        let Ok(client) = DeezerClient::new(trimmed.clone()) else {
            self.model.auth_error = AuthErrorKind::Other("Failed to initialize HTTP client.".into());
            cx.notify();
            return;
        };
        client.set_quality(self.model.settings.stream_quality);
        if let Some(ref pid) = self.model.settings.profile_id {
            let _ = client.set_profile_id(Some(pid));
        }

        let client = Arc::new(client);
        self.model.auth_loading = true;
        self.model.auth_error = AuthErrorKind::None;
        self.model.status_banner = None;
        cx.notify();

        let handle = self.tokio.clone();
        let c_clone = client.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(async move { c_clone.login().await }).await;
            let _ = this.update(cx, |store, cx| {
                store.model.auth_loading = false;
                match res {
                    Ok(Ok(acc)) => {
                        store.model.account = acc;
                        store.model.auth_error = AuthErrorKind::None;
                        store.model.settings.arl = Some(trimmed);
                        store.client = Some(client);
                        store.persist_settings();
                        store.rebuild_downloader(cx);
                        if matches!(store.model.nav.current(), Route::Login) {
                            store.model.nav.reset_to(Route::Home);
                        }
                        store.load_dashboard(cx);
                    }
                    Ok(Err(err)) => {
                        store.model.auth_error = AppModel::classify_auth_error(&err);
                        if err.is_arl_expired() {
                            store.model.nav.reset_to(Route::Login);
                        }
                    }
                    Err(join_err) => {
                        store.model.auth_error =
                            AuthErrorKind::Other(format!("Login task error: {join_err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn logout(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.client = None;
        self.downloader = None;
        self.model.account = Account::default();
        self.model.settings.arl = None;
        self.model.arl_input.clear();
        self.model.favorites = Arc::new(Vec::new());
        self.model.favorite_ids.clear();
        self.model.user_playlists = Arc::new(Vec::new());
        self.model.saved_albums = Arc::new(Vec::new());
        self.model.saved_artists = Arc::new(Vec::new());
        self.model.favorite_artist_ids.clear();
        self.model.flow_tracks.clear();
        self.model.flow_active = false;
        self.model.flow_refetching = false;
        self.model.auth_error = AuthErrorKind::None;
        self.model.nav.reset_to(Route::Login);
        self.persist_settings();
        cx.notify();
    }

    pub fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.load_public_charts(cx);
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let (charts, flow, favs, playlists, fav_artists) = tokio::join!(
                        client.charts("0"),
                        client.flow(),
                        client.favorites(),
                        client.playlists(),
                        client.favorite_artists(),
                    );
                    (charts, flow, favs, playlists, fav_artists)
                })
                .await;

            let _ = this.update(cx, |store, cx| {
                if let Ok((charts, flow, favs, playlists, fav_artists)) = res {
                    if let Ok(ch) = charts {
                        store.model.charts = Some(ch);
                    }
                    if let Ok(fl) = flow {
                        store.model.flow_tracks = fl;
                    }
                    if let Ok(fv) = favs {
                        store.model.set_favorites(fv);
                    }
                    if let Ok(pls) = playlists {
                        store.model.user_playlists = Arc::new(pls);
                    }
                    if let Ok(arts) = fav_artists {
                        store.model.set_favorite_artists(arts);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn submit_search(&mut self, query: String, cx: &mut Context<Self>) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.model.search_query = q.clone();
        self.model.record_recent_search(&q);
        self.model.search_loading = true;
        self.model.overlay = OverlayState::None;
        self.model.nav.navigate(Route::Search);
        cx.notify();

        let client = self
            .client
            .clone()
            .unwrap_or_else(|| Arc::new(DeezerClient::new("").expect("public client")));
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let (sr, pods) = tokio::join!(client.search(&q), client.search_podcasts(&q));
                    (sr, pods)
                })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.search_loading = false;
                if let Ok((sr_res, pods_res)) = res {
                    match sr_res {
                        Ok(sr) => store.model.search_results = Some(sr),
                        Err(e) => store.model.status_banner = Some(e.to_string()),
                    }
                    if let Ok(pods) = pods_res {
                        store.model.podcasts = pods;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_album(&mut self, album: Album, cx: &mut Context<Self>) {
        let id = album.id.clone();
        self.model.detail_album = Some((album, Arc::new(Vec::new())));
        self.model.detail_filter.clear();
        self.model.detail_loading = true;
        self.navigate(Route::AlbumDetail(id.clone()), cx);

        let client = self
            .client
            .clone()
            .unwrap_or_else(|| Arc::new(DeezerClient::new("").expect("public client")));
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { tokio::join!(client.album(&id), client.album_tracks(&id)) })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.detail_loading = false;
                if let Ok((alb_res, tracks_res)) = res {
                    let tracks = tracks_res.unwrap_or_default();
                    let alb = alb_res.ok().or_else(|| {
                        store.model.detail_album.as_ref().map(|(a, _)| a.clone())
                    });
                    if let Some(a) = alb {
                        if !store.model.saved_albums.iter().any(|x| x.id == a.id) {
                            Arc::make_mut(&mut store.model.saved_albums).insert(0, a.clone());
                        }
                        store.model.detail_album = Some((a, Arc::new(tracks)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_playlist(&mut self, playlist: Playlist, cx: &mut Context<Self>) {
        let id = playlist.id.clone();
        self.model.detail_playlist = Some((playlist, Arc::new(Vec::new())));
        self.model.detail_filter.clear();
        self.model.detail_loading = true;
        self.navigate(Route::PlaylistDetail(id.clone()), cx);

        let Some(client) = self.client.clone() else {
            self.model.detail_loading = false;
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.playlist_tracks(&id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.detail_loading = false;
                if let Ok(Ok(tracks)) = res
                    && let Some((pl, _)) = store.model.detail_playlist.clone()
                {
                    store.model.detail_playlist = Some((pl, Arc::new(tracks)));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_artist(&mut self, artist_id: String, cx: &mut Context<Self>) {
        self.model.detail_loading = true;
        self.model.artist_tab = ArtistTab::Discography;
        self.navigate(Route::ArtistDetail(artist_id.clone()), cx);

        let client = self
            .client
            .clone()
            .unwrap_or_else(|| Arc::new(DeezerClient::new("").expect("public client")));
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.artist_profile(&artist_id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.detail_loading = false;
                if let Ok(Ok(page)) = res {
                    store.model.detail_artist = Some(page);
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Playback, Queue & Sound Controls
    // -------------------------------------------------------------------------

    pub fn play_tracks(
        &mut self,
        tracks: Vec<Track>,
        start_index: usize,
        source_label: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        if tracks.is_empty() {
            return;
        }
        self.model.flow_active = false;
        self.model.flow_refetching = false;
        self.model.current_source_label = source_label.into();
        if let Some(track) = self.model.queue.replace_all(tracks, start_index).cloned() {
            self.start_track_stream(track, cx);
        }
        cx.notify();
    }

    pub fn play_single_track(
        &mut self,
        track: Track,
        source_label: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.play_tracks(vec![track], 0, source_label, cx);
    }

    pub fn add_next_in_queue(&mut self, track: Track, cx: &mut Context<Self>) {
        let was_empty = self.model.queue.is_empty();
        self.model.queue.add_next(track.clone());
        if was_empty {
            self.start_track_stream(track, cx);
        } else {
            self.preload_next_track(cx);
        }
        cx.notify();
    }

    pub fn append_to_queue(&mut self, track: Track, cx: &mut Context<Self>) {
        let was_empty = self.model.queue.is_empty();
        self.model.queue.append(track.clone());
        if was_empty {
            self.start_track_stream(track, cx);
        } else {
            self.preload_next_track(cx);
        }
        cx.notify();
    }

    fn play_flow_batch(&mut self, tracks: Vec<Track>, cx: &mut Context<Self>) {
        if tracks.is_empty() {
            return;
        }
        self.play_tracks(tracks, 0, "Flow", cx);
        self.model.flow_active = true;
        self.maybe_refetch_flow(false, cx);
    }

    pub fn start_flow(&mut self, cx: &mut Context<Self>) {
        if !self.model.flow_tracks.is_empty() {
            let tracks = self.model.flow_tracks.clone();
            self.play_flow_batch(tracks, cx);
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(async move { client.flow().await }).await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res {
                    store.model.flow_tracks = tracks.clone();
                    store.play_flow_batch(tracks, cx);
                }
            });
        })
        .detach();
    }

    /// Fetch and append the next Deezer Flow batch when approaching (or past) the
    /// end of the current batch while Flow playback is active.
    pub fn maybe_refetch_flow(&mut self, autoplay_if_exhausted: bool, cx: &mut Context<Self>) {
        if !self.model.flow_active || self.model.flow_refetching {
            return;
        }
        if !autoplay_if_exhausted && self.model.remaining_tracks_after_current() > 3 {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };

        self.model.flow_refetching = true;
        if autoplay_if_exhausted {
            self.model.playback_state = PlaybackState::Loading;
            self.model.status_banner = Some("Loading next Flow tracks...".to_string());
            cx.notify();
        }

        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(async move { client.flow().await }).await;
            let _ = this.update(cx, |store, cx| {
                if !store.model.flow_active {
                    store.model.flow_refetching = false;
                    return;
                }
                store.model.flow_refetching = false;
                match res {
                    Ok(Ok(tracks)) => {
                        let added = store.model.append_flow_batch(tracks);
                        if added > 0 {
                            if autoplay_if_exhausted
                                || store.model.playback_state == PlaybackState::Stopped
                            {
                                if let Some(next) = store.model.queue.next_track().cloned() {
                                    store.start_track_stream(next, cx);
                                } else {
                                    store.stop(cx);
                                }
                            } else {
                                store.preload_next_track(cx);
                            }
                        } else if autoplay_if_exhausted {
                            store.stop(cx);
                            store.model.status_banner =
                                Some("Flow returned no additional tracks.".to_string());
                        }
                    }
                    Ok(Err(e)) => {
                        if autoplay_if_exhausted {
                            store.model.playback_state = PlaybackState::Stopped;
                        }
                        store.model.status_banner = Some(format!("Flow refill failed: {e}"));
                    }
                    Err(e) => {
                        if autoplay_if_exhausted {
                            store.model.playback_state = PlaybackState::Stopped;
                        }
                        store.model.status_banner = Some(format!("Flow refill failed: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn start_track_mix(&mut self, track_id: String, title: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.track_mix(&track_id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res {
                    store.play_tracks(tracks, 0, format!("Mix · {title}"), cx);
                }
            });
        })
        .detach();
    }

    pub fn start_artist_mix(&mut self, artist_id: String, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.artist_mix(&artist_id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res {
                    store.play_tracks(tracks, 0, format!("Mix · {name}"), cx);
                }
            });
        })
        .detach();
    }

    pub fn toggle_play_pause(&mut self, cx: &mut Context<Self>) {
        match self.model.playback_state {
            PlaybackState::Playing | PlaybackState::Paused => {
                self.player.toggle_pause();
                self.model.playback_state = self.player.state();
                self.sync_media_controls();
                self.sync_clock(cx);
                cx.notify();
            }
            PlaybackState::Stopped | PlaybackState::Errored => {
                if let Some(cur) = self.model.queue.current().cloned() {
                    self.start_track_stream(cur, cx);
                }
            }
            PlaybackState::Loading => {}
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.play_seq.fetch_add(1, Ordering::AcqRel);
        self.player.stop();
        self.model.playback_state = PlaybackState::Stopped;
        self.model.position_ms = 0;
        self.sync_media_controls();
        self.sync_clock(cx);
        cx.notify();
    }

    pub fn next_track(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = self.model.queue.skip_next().cloned() {
            self.start_track_stream(track, cx);
        } else if self.model.flow_active {
            self.maybe_refetch_flow(true, cx);
        } else {
            self.stop(cx);
        }
    }

    pub fn prev_track(&mut self, cx: &mut Context<Self>) {
        if self.model.position_ms > 3000 {
            self.seek_ms(0, cx);
            return;
        }
        if let Some(track) = self.model.queue.prev_track().cloned() {
            self.start_track_stream(track, cx);
        } else {
            self.seek_ms(0, cx);
        }
    }

    pub fn jump_queue(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(track) = self.model.queue.jump(index).cloned() {
            self.start_track_stream(track, cx);
        }
    }

    pub fn remove_queue_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let cur_idx = self.model.queue.current_index();
        self.model.queue.remove(index);
        if cur_idx == Some(index) {
            if let Some(next_cur) = self.model.queue.current().cloned() {
                self.start_track_stream(next_cur, cx);
            } else {
                self.stop(cx);
            }
        } else {
            self.preload_next_track(cx);
            cx.notify();
        }
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.model.queue.move_item(from, to) {
            self.preload_next_track(cx);
            cx.notify();
        }
    }

    pub fn seek_ms(&mut self, ms: u64, cx: &mut Context<Self>) {
        self.player.seek_ms(ms);
        self.model.position_ms = ms;
        self.sync_media_controls();
        self.sync_clock(cx);
        cx.notify();
    }

    pub fn set_volume(&mut self, v: f32, cx: &mut Context<Self>) {
        self.model.set_volume(v);
        self.player.set_volume(self.model.volume);
        self.persist_settings();
        self.sync_media_controls();
        cx.notify();
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let vol = self.model.toggle_mute();
        self.player.set_volume(vol);
        self.sync_media_controls();
        cx.notify();
    }

    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.model.cycle_repeat();
        self.persist_settings();
        self.preload_next_track(cx);
        cx.notify();
    }

    pub fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        self.model.toggle_shuffle();
        self.persist_settings();
        self.sync_media_controls();
        self.preload_next_track(cx);
        cx.notify();
    }

    pub fn set_stream_quality(&mut self, q: AudioQuality, cx: &mut Context<Self>) {
        self.model.settings.stream_quality = q;
        if let Some(ref c) = self.client {
            c.set_quality(q);
        }
        self.persist_settings();
        cx.notify();
    }

    pub fn set_download_quality(&mut self, q: DownloadQuality, cx: &mut Context<Self>) {
        self.model.settings.download_quality = q;
        self.rebuild_downloader(cx);
        self.persist_settings();
        cx.notify();
    }

    pub fn set_eq_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.player.set_eq_enabled(on);
        self.model.eq_config = self.player.eq_config();
        self.model.settings.eq_enabled = on;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_mono_downmix(&mut self, on: bool, cx: &mut Context<Self>) {
        self.player.set_mono_downmix(on);
        self.model.eq_config = self.player.eq_config();
        self.model.settings.mono_downmix = on;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_eq_preset(&mut self, preset: EqPreset, cx: &mut Context<Self>) {
        self.player.set_eq_preset(preset);
        self.model.eq_config = self.player.eq_config();
        self.model.settings.eq_preset = preset;
        self.model.settings.eq_gains_db = self.model.eq_config.gains_db;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_eq_band(&mut self, band: usize, db: f64, cx: &mut Context<Self>) {
        if self.player.set_eq_gain(band, db).is_ok() {
            self.model.eq_config = self.player.eq_config();
            self.model.settings.eq_preset = EqPreset::Custom;
            self.model.settings.eq_gains_db = self.model.eq_config.gains_db;
            self.persist_settings();
            cx.notify();
        }
    }

    pub fn set_sleep_timer(&mut self, mins: Option<u64>, end_of_track: bool, cx: &mut Context<Self>) {
        if end_of_track {
            self.player.set_sleep_timer(None, true);
            self.model.sleep_timer_label = Some("End of track".to_string());
        } else if let Some(m) = mins
            && m > 0
        {
            self.player
                .set_sleep_timer(Some(Duration::from_secs(m * 60)), false);
            self.model.sleep_timer_label = Some(format!("{m} min"));
        } else {
            self.player.cancel_sleep_timer();
            self.model.sleep_timer_label = None;
        }
        cx.notify();
    }

    pub fn set_output_device(&mut self, device_id: Option<String>, cx: &mut Context<Self>) {
        if let Err(e) = self.player.set_device(device_id.clone()) {
            self.model.status_banner = Some(e.to_string());
        } else {
            self.model.settings.output_device = device_id;
            self.persist_settings();
        }
        cx.notify();
    }

    fn start_track_stream(&mut self, track: Track, cx: &mut Context<Self>) {
        let seq = self.play_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.model.playback_state = PlaybackState::Loading;
        self.model.position_ms = 0;
        self.model.duration_ms = track.duration_ms;
        self.model.current_lyrics = None;
        self.model.record_recently_played(&track);
        self.sync_media_controls();
        self.sync_clock(cx);
        self.maybe_refetch_flow(false, cx);
        cx.notify();

        let client = self.client.clone();
        let cache = self.cache.clone();
        let player = self.player.clone();
        let quality = self.model.settings.stream_quality;
        let bitrate_fallback = self.model.settings.bitrate_fallback;
        let play_seq = self.play_seq.clone();
        let tid = track.id.clone();
        let dur_ms = track.duration_ms;
        let handle = self.tokio.clone();

        cx.spawn(async move |this, cx| {
            let resolved = handle
                .spawn(async move {
                    let opts = PrepareStreamOptions {
                        quality: Some(quality),
                        bitrate_fallback,
                        isrc_fallback: true,
                        allow_preview_fallback: true,
                        isrc_hint: None,
                    };
                    if let Some(c) = client {
                        c.prepare_stream_cached(&tid, cache.as_ref(), &opts).await
                    } else if let Ok(c) = DeezerClient::new("") {
                        c.prepare_stream_cached(&tid, cache.as_ref(), &opts).await
                    } else {
                        Err(DeezerError::NotLoggedIn)
                    }
                })
                .await;

            if play_seq.load(Ordering::Acquire) != seq {
                return;
            }

            let _ = this.update(cx, |store, cx| {
                if play_seq.load(Ordering::Acquire) != seq {
                    return;
                }
                match resolved {
                    Ok(Ok(plan)) => {
                        let effective_dur = if plan.preview { 30_000 } else { dur_ms };
                        store.model.duration_ms = effective_dur;
                        store.model.current_format = Some(plan.format.clone());
                        if plan.preview {
                            store.model.status_banner = Some(
                                "Playing 30s preview (sign in with ARL for full MP3 320 / FLAC)"
                                    .to_string(),
                            );
                        } else {
                            store.model.status_banner = None;
                        }
                        let _guard = store.tokio.enter();
                        if let Err(e) = player.play(plan, effective_dur, None) {
                            store.model.playback_state = PlaybackState::Errored;
                            store.model.status_banner = Some(e.to_string());
                        } else {
                            store.preload_next_track(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        store.model.playback_state = PlaybackState::Errored;
                        store.model.status_banner = Some(e.to_string());
                    }
                    Err(e) => {
                        store.model.playback_state = PlaybackState::Errored;
                        store.model.status_banner = Some(e.to_string());
                    }
                }
                store.sync_media_controls();
                cx.notify();
            });
        })
        .detach();
    }

    fn preload_next_track(&self, cx: &mut Context<Self>) {
        let Some(next_track) = self.model.queue.peek_next().cloned() else {
            self.player.clear_preload();
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let cache = self.cache.clone();
        let player = self.player.clone();
        let quality = self.model.settings.stream_quality;
        let bitrate_fallback = self.model.settings.bitrate_fallback;
        let handle = self.tokio.clone();
        let tid = next_track.id.clone();
        let dur = next_track.duration_ms;

        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let opts = PrepareStreamOptions {
                        quality: Some(quality),
                        bitrate_fallback,
                        isrc_fallback: true,
                        allow_preview_fallback: true,
                        isrc_hint: None,
                    };
                    client
                        .prepare_stream_cached(&tid, cache.as_ref(), &opts)
                        .await
                })
                .await;
            let _ = this.update(cx, |store, _cx| {
                if let Ok(Ok(plan)) = res {
                    let _guard = store.tokio.enter();
                    let _ = player.preload(plan, dur, None);
                }
            });
        })
        .detach();
    }

    pub fn play_local_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Local Track")
            .to_string();
        let synthetic = Track {
            id: format!("local:{}", path.display()),
            name,
            album_name: "Local Offline Library".to_string(),
            ..Default::default()
        };
        self.model.flow_active = false;
        self.model.flow_refetching = false;
        self.model.current_source_label = "Local Offline".to_string();
        self.model.queue.replace_all(vec![synthetic.clone()], 0);
        if let Err(e) = self
            .player
            .play_local_file(&synthetic.id, &path, 0, 0.0)
        {
            self.model.status_banner = Some(e.to_string());
        } else {
            self.model.playback_state = PlaybackState::Loading;
            self.model.current_format = self.player.current_format();
        }
        self.sync_media_controls();
        self.sync_clock(cx);
        cx.notify();
    }

    pub fn load_lyrics(&mut self, track_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.lyrics(&track_id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(lyr)) = res {
                    store.model.current_lyrics = Some(lyr);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Library Favorites & Playlists
    // -------------------------------------------------------------------------

    pub fn toggle_favorite(&mut self, track: Track, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let is_fav = self.model.favorite_ids.contains(&track.id);
        let favs = Arc::make_mut(&mut self.model.favorites);
        if is_fav {
            self.model.favorite_ids.remove(&track.id);
            favs.retain(|t| t.id != track.id);
        } else {
            self.model.favorite_ids.insert(track.id.clone());
            favs.insert(0, track.clone());
        }
        cx.notify();

        let handle = self.tokio.clone();
        let tid = track.id;
        cx.spawn(async move |_, _| {
            let _ = handle
                .spawn(async move {
                    if is_fav {
                        client.remove_favorite_track(&tid).await
                    } else {
                        client.add_favorite_track(&tid).await
                    }
                })
                .await;
        })
        .detach();
    }

    pub fn toggle_favorite_artist(&mut self, artist: ArtistInfo, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let is_fav = self.model.favorite_artist_ids.contains(&artist.id);
        let artists = Arc::make_mut(&mut self.model.saved_artists);
        if is_fav {
            self.model.favorite_artist_ids.remove(&artist.id);
            artists.retain(|a| a.id != artist.id);
        } else {
            self.model.favorite_artist_ids.insert(artist.id.clone());
            if !artists.iter().any(|a| a.id == artist.id) {
                artists.insert(0, artist.clone());
            }
        }
        cx.notify();

        let handle = self.tokio.clone();
        let aid = artist.id;
        cx.spawn(async move |_, _| {
            let _ = handle
                .spawn(async move {
                    if is_fav {
                        client.remove_favorite_artist(&aid).await
                    } else {
                        client.add_favorite_artist(&aid).await
                    }
                })
                .await;
        })
        .detach();
    }

    pub fn create_playlist(&mut self, title: String, cx: &mut Context<Self>) {
        let trimmed = title.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.new_playlist_title.clear();
        self.model.show_new_playlist_input = false;
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let id = client.create_playlist(&trimmed, &[]).await?;
                    let pls = client.playlists().await?;
                    Ok::<_, DeezerError>((id, pls))
                })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok((_, pls))) = res {
                    store.model.user_playlists = Arc::new(pls);
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Deemix-Style Offline Downloads & Retagger
    // -------------------------------------------------------------------------

    pub fn download_track(&mut self, track: Track, cx: &mut Context<Self>) {
        let Some(mgr) = self.downloader.clone() else {
            self.model.status_banner = Some("Login with a paid ARL to download tracks.".into());
            cx.notify();
            return;
        };
        let out_dir = self.model.settings.download_dir.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { mgr.download_track(&track, &out_dir, None).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Err(e)) = res {
                    store.model.status_banner = Some(e.to_string());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn download_album(&mut self, album_id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.downloader.clone() else {
            self.model.status_banner = Some("Login with a paid ARL to download albums.".into());
            cx.notify();
            return;
        };
        let out_dir = self.model.settings.download_dir.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { mgr.download_album(&album_id, &out_dir, None).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Err(e)) = res {
                    store.model.status_banner = Some(e.to_string());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn download_playlist(&mut self, playlist_id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.downloader.clone() else {
            self.model.status_banner = Some("Login with a paid ARL to download playlists.".into());
            cx.notify();
            return;
        };
        let out_dir = self.model.settings.download_dir.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { mgr.download_playlist(&playlist_id, &out_dir, None).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Err(e)) = res {
                    store.model.status_banner = Some(e.to_string());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn cancel_downloads(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mgr) = self.downloader {
            mgr.cancel_all();
        }
        self.rebuild_downloader(cx);
        cx.notify();
    }

    pub fn run_retagger(&mut self, cx: &mut Context<Self>) {
        let dir = self.model.settings.download_dir.clone();
        let sep = ", ".to_string();
        let client = self
            .client
            .clone()
            .unwrap_or_else(|| Arc::new(DeezerClient::new("").expect("public client")));
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let files = collect_audio_files(&dir);
                    let mut updated = 0usize;
                    let fields = RetagFields::default();
                    for path in files {
                        if let Ok(Some(isrc)) = read_isrc(&path)
                            && let Ok(Some(base)) = client.track_by_isrc(&isrc).await
                        {
                            let enriched = client.enrich_track_metadata(&base).await;
                            if let Ok(r) = refresh_tags_merge(&path, &enriched, &fields, &sep, false)
                                && r.updated
                            {
                                updated += 1;
                            }
                        }
                    }
                    updated
                })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(n) = res {
                    store.model.status_banner = Some(format!("Retagger updated {n} file(s)."));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn scan_local_downloads_async(&self, cx: &mut Context<Self>) {
        let dir = self.model.settings.download_dir.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(async move { collect_audio_files(&dir) }).await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(files) = res {
                    store.model.local_files = files;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn collect_audio_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Some(ext) = p.extension().and_then(|e| e.to_str())
                && (ext.eq_ignore_ascii_case("mp3") || ext.eq_ignore_ascii_case("flac"))
            {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Simple focus-free render helper marker for helper structs if needed.
pub trait ViewRenderer {
    fn render_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement
    where
        Self: Render + Sized;
}
