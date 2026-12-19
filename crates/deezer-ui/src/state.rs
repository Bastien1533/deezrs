//! Reactive UI application state (`AppModel` + `AppStore`) bridging Tokio
//! `DeezerClient`, `AudioPlayer`, `PlayQueue`, and `DownloadManager` onto GPUI.

use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deezer_audio::dsp::{EQ_FREQS, EqConfig, EqPreset};
use deezer_audio::output::AudioDevice;
use deezer_audio::player::{AudioEvent, AudioPlayer, PlaybackState};
use deezer_connect::{
    ConnectAccount, ConnectHost, ControlCommands, ControlConfig, ControlEvent, ControlServer,
    ControlState, ControlTrack, Device, EqBridge, EqState, HostConfig, RemoteClient, discover,
};
use deezer_core::cache::MediaCache;
use deezer_core::client::DeezerClient;
use deezer_core::downloader::{
    CancellationToken, DownloadConfig, DownloadEvent, DownloadManager,
};
use deezer_core::error::DeezerError;
use deezer_core::library_sync::{LibraryDiff, LibrarySnapshot, LibrarySyncStatus, diff_library};
use deezer_core::live_ws::{LiveEvent, LiveWsHandle};
use deezer_core::models::{
    Account, Album, ArtistInfo, ArtistPage, AudioQuality, Chart, DownloadQuality, HomeSection,
    Lyrics, MediaFormat, PlayContext, Playlist, PlaylistStatus, Podcast, PrepareStreamOptions,
    Profile, RecentlyPlayedItem, SearchResults, SmartTracklist, Track,
};
use deezer_core::pipe::DeezerPipeQueueBackend;
use deezer_core::queue::{PlayQueue, RepeatMode};
use deezer_core::queue_sync::{
    CloudQueueBackend, HydratedQueue, PersistedQueueFile, QueueMutationOutcome, QueueSyncEngine,
    QueueSyncStatus, RemoteDecision, SyncedQueueSnapshot, hydrate_snapshot,
    load_local_queue_snapshot, save_local_queue_snapshot,
};
use deezer_core::tagger::{RetagFields, refresh_tags_merge, read_isrc};
use gpui::{AppContext, Context, Entity, Render, Window};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, watch};

use crate::artwork::ArtworkCache;
use crate::layout::SafeAreaInsets;
use crate::platform::{CloudWritePolicy, PlatformCapabilities, UiSettings};
use crate::theme::{ThemeMode, ThemePreset, format_speed_bps, quality_badge_label};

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
    SmartTracklistDetail(String),
    ArtistDetail(String),
    ChannelDetail(String),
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

/// Track list view owning an independent sort preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackListScope {
    Album,
    Playlist,
    SmartTracklist,
    Favorites,
    Artist,
    Search,
}

/// Sort key for track tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TrackSortKey {
    #[default]
    Default,
    Title,
    Artist,
    Album,
    Added,
    Duration,
}

/// Sort direction for active track table sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

impl SortDir {
    pub fn flipped(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

/// Active sort state for a track list view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackSort {
    pub key: TrackSortKey,
    pub dir: SortDir,
}

impl TrackSort {
    pub fn is_default(self) -> bool {
        matches!(self.key, TrackSortKey::Default)
    }

    pub fn toggle_key(&mut self, key: TrackSortKey) {
        if key == TrackSortKey::Default {
            *self = Self::default();
            return;
        }
        if self.key == key {
            self.dir = self.dir.flipped();
        } else {
            self.key = key;
            self.dir = if key == TrackSortKey::Added {
                SortDir::Desc
            } else {
                SortDir::Asc
            };
        }
    }
}

fn cmp_ascii_ci(a: &str, b: &str) -> CmpOrdering {
    for (ca, cb) in a
        .bytes()
        .map(|c| c.to_ascii_lowercase())
        .zip(b.bytes().map(|c| c.to_ascii_lowercase()))
    {
        match ca.cmp(&cb) {
            CmpOrdering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn dir_ord(ord: CmpOrdering, dir: SortDir) -> CmpOrdering {
    match dir {
        SortDir::Asc => ord,
        SortDir::Desc => ord.reverse(),
    }
}

/// Filter (case-insensitive substring over title, artist, album) and stably sort tracks.
///
/// Zero-allocation fast path: returns `Arc::clone(tracks)` when filter is empty and `sort.is_default()`.
pub fn apply_track_sort_and_filter(
    tracks: &Arc<Vec<Track>>,
    filter: &str,
    sort: TrackSort,
) -> Arc<Vec<Track>> {
    let q = filter.trim().to_ascii_lowercase();
    if q.is_empty() && sort.is_default() {
        return Arc::clone(tracks);
    }

    let mut out: Vec<Track> = if q.is_empty() {
        tracks.as_ref().clone()
    } else {
        tracks
            .iter()
            .filter(|t| {
                t.name.to_ascii_lowercase().contains(&q)
                    || t.artist_line().to_ascii_lowercase().contains(&q)
                    || t.album_name.to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    };

    match sort.key {
        TrackSortKey::Default => {}
        TrackSortKey::Title => {
            out.sort_by(|a, b| {
                dir_ord(cmp_ascii_ci(&a.name, &b.name), sort.dir)
                    .then_with(|| cmp_ascii_ci(&a.artist_line(), &b.artist_line()))
            });
        }
        TrackSortKey::Artist => {
            out.sort_by(|a, b| {
                dir_ord(cmp_ascii_ci(&a.artist_line(), &b.artist_line()), sort.dir)
                    .then_with(|| cmp_ascii_ci(&a.name, &b.name))
            });
        }
        TrackSortKey::Album => {
            out.sort_by(|a, b| {
                dir_ord(cmp_ascii_ci(&a.album_name, &b.album_name), sort.dir).then_with(|| {
                    (a.disc_number, a.track_number)
                        .cmp(&(b.disc_number, b.track_number))
                        .then_with(|| cmp_ascii_ci(&a.name, &b.name))
                })
            });
        }
        TrackSortKey::Added => {
            out.sort_by(|a, b| match (a.added_at, b.added_at) {
                (Some(ta), Some(tb)) => {
                    let ord = match sort.dir {
                        SortDir::Desc => tb.cmp(&ta),
                        SortDir::Asc => ta.cmp(&tb),
                    };
                    ord.then_with(|| cmp_ascii_ci(&a.name, &b.name))
                }
                (Some(_), None) => CmpOrdering::Less,
                (None, Some(_)) => CmpOrdering::Greater,
                (None, None) => CmpOrdering::Equal,
            });
        }
        TrackSortKey::Duration => {
            out.sort_by(|a, b| {
                dir_ord(a.duration_ms.cmp(&b.duration_ms), sort.dir)
                    .then_with(|| cmp_ascii_ci(&a.name, &b.name))
            });
        }
    }

    Arc::new(out)
}

/// Active overlay/popover rendered above the main 3-zone shell.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum OverlayState {
    #[default]
    None,
    QueueOverlay(NowPlayingTab),
    SoundPopover,
    ProfileMenu,
    RecentSearches,
    ConnectPicker,
    TrackContextMenu(Box<Track>),
    AddToPlaylistPicker(Box<Track>),
    CreatePlaylistModal,
    RenamePlaylistModal(Box<Playlist>),
}

/// Every cloud-modifying user action in `deezrs` must be represented here and routed
/// through [`AppStore::request_cloud_write`] so `CloudWritePolicy` can never be bypassed.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudWriteAction {
    ToggleFavoriteTrack {
        track: Box<Track>,
        add: bool,
    },
    ToggleFavoriteAlbum {
        album: Box<Album>,
        add: bool,
    },
    ToggleFavoriteArtist {
        artist: Box<ArtistInfo>,
        add: bool,
    },
    CreatePlaylist {
        title: String,
        description: String,
        track_ids: Vec<String>,
        status: PlaylistStatus,
    },
    AddTrackToPlaylist {
        playlist: Box<Playlist>,
        track: Box<Track>,
    },
    RemoveTrackFromPlaylist {
        playlist: Box<Playlist>,
        track: Box<Track>,
    },
    ReorderPlaylistTrack {
        playlist: Box<Playlist>,
        from: usize,
        to: usize,
    },
    RenamePlaylist {
        playlist: Box<Playlist>,
        new_title: String,
        new_description: String,
        new_status: PlaylistStatus,
    },
    DeletePlaylist {
        playlist: Box<Playlist>,
    },
}

impl CloudWriteAction {
    /// True for irreversible destructive actions that ALWAYS require explicit
    /// confirmation even when `CloudWritePolicy::AllowSilently` is enabled.
    pub fn is_destructive(&self) -> bool {
        matches!(self, Self::DeletePlaylist { .. })
    }

    /// Plain-language title shown in the Cloud Modification Safety Modal.
    pub fn title(&self) -> &'static str {
        match self {
            Self::DeletePlaylist { .. } => "Delete playlist on Deezer?",
            _ => "Modify your Deezer account?",
        }
    }

    /// Exact summary of the pending cloud mutation shown in the modal.
    pub fn summary(&self) -> String {
        match self {
            Self::ToggleFavoriteTrack { track, add } => {
                if *add {
                    format!("Add \"{}\" to your Deezer Favourite tracks", track.name)
                } else {
                    format!(
                        "Remove \"{}\" from your Deezer Favourite tracks",
                        track.name
                    )
                }
            }
            Self::ToggleFavoriteAlbum { album, add } => {
                if *add {
                    format!("Save album \"{}\" to your Deezer library", album.name)
                } else {
                    format!("Remove album \"{}\" from your Deezer library", album.name)
                }
            }
            Self::ToggleFavoriteArtist { artist, add } => {
                if *add {
                    format!("Add artist \"{}\" to your Deezer favourites", artist.name)
                } else {
                    format!(
                        "Remove artist \"{}\" from your Deezer favourites",
                        artist.name
                    )
                }
            }
            Self::CreatePlaylist {
                title,
                description: _,
                track_ids,
                status,
            } => {
                let vis = status.label();
                if track_ids.is_empty() {
                    format!("Create {vis} playlist \"{title}\" on your Deezer account")
                } else {
                    format!(
                        "Create {vis} playlist \"{title}\" ({} track{}) on your Deezer account",
                        track_ids.len(),
                        if track_ids.len() == 1 { "" } else { "s" }
                    )
                }
            }
            Self::AddTrackToPlaylist { playlist, track } => {
                format!("Add \"{}\" to playlist \"{}\"", track.name, playlist.name)
            }
            Self::RemoveTrackFromPlaylist { playlist, track } => {
                format!(
                    "Remove \"{}\" from playlist \"{}\"",
                    track.name, playlist.name
                )
            }
            Self::ReorderPlaylistTrack {
                playlist,
                from,
                to,
            } => {
                format!(
                    "Move track #{} to position #{} in playlist \"{}\"",
                    from + 1,
                    to + 1,
                    playlist.name
                )
            }
            Self::RenamePlaylist {
                playlist,
                new_title,
                new_description: _,
                new_status,
            } => {
                format!(
                    "Update playlist \"{}\" → \"{}\" ({})",
                    playlist.name,
                    new_title,
                    new_status.label()
                )
            }
            Self::DeletePlaylist { playlist } => {
                format!(
                    "Permanently delete playlist \"{}\" ({} track{}) from your Deezer account",
                    playlist.name,
                    playlist.track_count,
                    if playlist.track_count == 1 { "" } else { "s" }
                )
            }
        }
    }
}

/// Decision produced by [`AppModel::evaluate_cloud_write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudWriteGateOutcome {
    /// Blocked because `CloudWritePolicy::ReadOnly` is active (zero network calls).
    BlockedReadOnly,
    /// Stashed in `pending_cloud_write` for user confirmation via the Safety Modal.
    NeedsConfirmation,
    /// Allowed to execute immediately.
    ExecuteNow,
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
    pub profiles: Vec<Profile>,
    pub profiles_loading: bool,
    pub profile_switching: bool,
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
    pub scale_factor: f32,
    pub route_transition_seq: u64,
    pub queue_overlay_closing: Option<NowPlayingTab>,
    pub queue_anim_seq: u64,

    pub charts: Option<Chart>,
    pub flow_tracks: Vec<Track>,
    pub flow_active: bool,
    pub flow_refetching: bool,
    /// Active `FlowConfig` id (e.g. `"happy"`, `"chill"`) when a Flow mood is playing;
    /// `None` for generic Flow.
    pub flow_config_id: Option<String>,
    pub mixes_inspired_by: Vec<Track>,
    pub mixes_refreshing: bool,
    pub mixes_refresh_offset: usize,
    pub home_sections: Vec<HomeSection>,
    pub recently_played: Vec<RecentlyPlayedItem>,
    pub current_play_context: PlayContext,
    pub favorites: Arc<Vec<Track>>,
    pub favorite_ids: HashSet<String>,
    pub user_playlists: Arc<Vec<Playlist>>,
    pub saved_albums: Arc<Vec<Album>>,
    pub saved_album_ids: HashSet<String>,
    pub saved_artists: Arc<Vec<ArtistInfo>>,
    pub favorite_artist_ids: HashSet<String>,
    pub podcasts: Vec<Podcast>,
    pub library_sync_status: LibrarySyncStatus,
    pub pending_cloud_write: Option<CloudWriteAction>,
    pub rename_playlist_input: String,
    pub rename_playlist_description: String,
    pub rename_playlist_status: PlaylistStatus,

    pub search_query: String,
    pub recent_searches: Vec<String>,
    pub search_results: Option<SearchResults>,
    pub search_loading: bool,

    pub detail_album: Option<(Album, Arc<Vec<Track>>)>,
    pub detail_playlist: Option<(Playlist, Arc<Vec<Track>>)>,
    pub detail_smart_tracklist: Option<(SmartTracklist, Arc<Vec<Track>>)>,
    pub detail_artist: Option<ArtistPage>,
    pub detail_filter: String,
    pub detail_loading: bool,
    pub album_sort: TrackSort,
    pub playlist_sort: TrackSort,
    pub smarttracklist_sort: TrackSort,
    pub favorites_sort: TrackSort,
    pub artist_sort: TrackSort,
    pub search_sort: TrackSort,

    pub current_lyrics: Option<Lyrics>,
    pub downloads: Vec<DownloadRow>,
    pub local_files: Vec<PathBuf>,
    pub status_banner: Option<String>,

    // Editable UI input buffers (for Login ARL, Search, inline Track filter, New Playlist, Retagger)
    pub arl_input: String,
    pub new_playlist_title: String,
    pub new_playlist_description: String,
    pub new_playlist_status: PlaylistStatus,
    pub library_filter: String,
    pub settings: UiSettings,
    pub carousel_offset_recent: usize,
    pub carousel_offset_charts: usize,

    // OpenDeezer Connect state
    pub connect_host_running: bool,
    pub connect_host_addr: String,
    pub connect_pairing_code: Option<String>,
    pub connect_devices: Vec<Device>,
    pub connect_scanning: bool,
    pub connect_active_device: Option<Device>,
    pub connect_remote_state: Option<ControlState>,
    pub connect_error: Option<String>,

    // Official Deezer Cloud Queue Sync state (`pipe.deezer.com/api` KmpQs*)
    pub queue_sync: QueueSyncEngine,
    pub queue_sync_conflict_device: Option<String>,
    pub queue_sync_conflict_track_count: usize,

    // Official Explore & Channel pages (`channels/explore/explore-tab`)
    pub explore_page: Option<deezer_core::ExplorePage>,
    pub explore_loading: bool,
    pub channel_page: Option<(String, deezer_core::ExplorePage)>,
    pub channel_loading: bool,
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
        let cloud_queue_sync = settings.cloud_queue_sync;

        Self {
            nav: NavHistory::new(initial_route),
            account: Account::default(),
            profiles: Vec::new(),
            profiles_loading: false,
            profile_switching: false,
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
            scale_factor: 1.0,
            route_transition_seq: 0,
            queue_overlay_closing: None,
            queue_anim_seq: 0,
            charts: None,
            flow_tracks: Vec::new(),
            flow_active: false,
            flow_refetching: false,
            flow_config_id: None,
            mixes_inspired_by: Vec::new(),
            mixes_refreshing: false,
            mixes_refresh_offset: 0,
            home_sections: Vec::new(),
            recently_played: Vec::new(),
            current_play_context: PlayContext::Unknown,
            favorites: Arc::new(Vec::new()),
            favorite_ids: HashSet::new(),
            user_playlists: Arc::new(Vec::new()),
            saved_albums: Arc::new(Vec::new()),
            saved_album_ids: HashSet::new(),
            saved_artists: Arc::new(Vec::new()),
            favorite_artist_ids: HashSet::new(),
            podcasts: Vec::new(),
            library_sync_status: LibrarySyncStatus::Idle,
            pending_cloud_write: None,
            rename_playlist_input: String::new(),
            rename_playlist_description: String::new(),
            rename_playlist_status: PlaylistStatus::Public,
            search_query: String::new(),
            recent_searches: Vec::new(),
            search_results: None,
            search_loading: false,
            detail_album: None,
            detail_playlist: None,
            detail_smart_tracklist: None,
            detail_artist: None,
            detail_filter: String::new(),
            detail_loading: false,
            album_sort: TrackSort::default(),
            playlist_sort: TrackSort::default(),
            smarttracklist_sort: TrackSort::default(),
            favorites_sort: TrackSort::default(),
            artist_sort: TrackSort::default(),
            search_sort: TrackSort::default(),
            current_lyrics: None,
            downloads: Vec::new(),
            local_files: Vec::new(),
            status_banner: None,
            arl_input: settings.arl.clone().unwrap_or_default(),
            new_playlist_title: String::new(),
            new_playlist_description: String::new(),
            new_playlist_status: PlaylistStatus::Public,
            library_filter: String::new(),
            settings,
            carousel_offset_recent: 0,
            carousel_offset_charts: 0,
            connect_host_running: false,
            connect_host_addr: String::new(),
            connect_pairing_code: None,
            connect_devices: Vec::new(),
            connect_scanning: false,
            connect_active_device: None,
            connect_remote_state: None,
            connect_error: None,
            queue_sync: {
                let mut qs = QueueSyncEngine::default();
                if !cloud_queue_sync {
                    qs.set_status(QueueSyncStatus::Disabled);
                }
                qs
            },
            queue_sync_conflict_device: None,
            queue_sync_conflict_track_count: 0,
            explore_page: None,
            explore_loading: false,
            channel_page: None,
            channel_loading: false,
        }
    }

    /// Clear all profile-scoped session caches (queue, sync state, library, home
    /// dashboard, detail views) while preserving device/app preferences.
    pub fn reset_profile_session(&mut self) {
        self.queue.clear();
        self.playback_state = PlaybackState::Stopped;
        self.position_ms = 0;
        self.duration_ms = 0;
        self.current_format = None;
        self.current_source_label = "Queue".to_string();
        self.current_lyrics = None;

        self.queue_sync.reset_session();
        if !self.settings.cloud_queue_sync {
            self.queue_sync.set_status(QueueSyncStatus::Disabled);
        }
        self.queue_sync_conflict_device = None;
        self.queue_sync_conflict_track_count = 0;

        self.favorites = Arc::new(Vec::new());
        self.favorite_ids.clear();
        self.user_playlists = Arc::new(Vec::new());
        self.saved_albums = Arc::new(Vec::new());
        self.saved_album_ids.clear();
        self.saved_artists = Arc::new(Vec::new());
        self.favorite_artist_ids.clear();
        self.podcasts.clear();
        self.pending_cloud_write = None;
        self.library_sync_status = LibrarySyncStatus::Idle;

        self.flow_tracks.clear();
        self.flow_active = false;
        self.flow_refetching = false;
        self.flow_config_id = None;
        self.mixes_inspired_by.clear();
        self.mixes_refreshing = false;
        self.mixes_refresh_offset = 0;
        self.home_sections.clear();
        self.recently_played.clear();
        self.current_play_context = PlayContext::Unknown;

        self.detail_album = None;
        self.detail_playlist = None;
        self.detail_smart_tracklist = None;
        self.detail_artist = None;
        self.detail_filter.clear();
        self.detail_loading = false;
        self.carousel_offset_recent = 0;
        self.carousel_offset_charts = 0;
    }

    /// True while audio is actively playing or loading a stream.
    pub fn is_actively_playing(&self) -> bool {
        matches!(
            self.playback_state,
            PlaybackState::Playing | PlaybackState::Loading
        )
    }

    /// Current cloud queue synchronisation status.
    pub fn queue_sync_status(&self) -> &QueueSyncStatus {
        self.queue_sync.status()
    }

    /// Apply a hydrated remote or persisted cloud queue without starting playback.
    pub fn apply_hydrated_queue(&mut self, hydrated: HydratedQueue) {
        self.flow_active = false;
        self.flow_refetching = false;
        self.current_source_label = hydrated.source_label;
        self.queue.restore_synced(
            hydrated.items,
            hydrated.order,
            Some(hydrated.position),
            hydrated.repeat,
            hydrated.shuffle,
        );
        self.settings.repeat_mode = hydrated.repeat;
        self.settings.shuffle = hydrated.shuffle;
        if let Some(cur) = self.queue.current() {
            self.duration_ms = cur.duration_ms;
            self.position_ms = hydrated.progress_ms.min(cur.duration_ms);
        } else {
            self.duration_ms = 0;
            self.position_ms = 0;
        }
        self.queue_sync_conflict_device = None;
        self.queue_sync_conflict_track_count = 0;
    }

    /// Reconcile an incoming remote cloud queue against local playback state.
    pub fn reconcile_remote_queue(&mut self, remote: SyncedQueueSnapshot) -> RemoteDecision {
        let decision = self
            .queue_sync
            .reconcile_remote(remote, self.is_actively_playing());
        match &decision {
            RemoteDecision::PromptConflict {
                snapshot,
                device_name,
            } => {
                self.queue_sync_conflict_device = Some(device_name.clone());
                self.queue_sync_conflict_track_count = snapshot.items.len();
            }
            RemoteDecision::AutoAdopt { .. } => {
                self.queue_sync_conflict_device = None;
                self.queue_sync_conflict_track_count = 0;
            }
            RemoteDecision::Ignore => {}
        }
        decision
    }

    pub fn theme_mode(&self) -> ThemeMode {
        self.settings.theme_preset.mode()
    }

    pub fn theme_preset(&self) -> ThemePreset {
        self.settings.theme_preset
    }

    pub fn set_theme_preset(&mut self, preset: ThemePreset) {
        self.settings.theme_preset = preset;
        self.settings.dark_mode = preset.is_dark();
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

    pub fn record_recently_played_item(&mut self, item: RecentlyPlayedItem) {
        if item.id().is_empty() {
            return;
        }
        let kind = item.kind_key();
        let id = item.id().to_string();
        self.recently_played
            .retain(|existing| !(existing.kind_key() == kind && existing.id() == id));
        self.recently_played.insert(0, item);
        self.recently_played.truncate(30);
    }

    pub fn set_favorites(&mut self, tracks: Vec<Track>) {
        self.favorite_ids = tracks.iter().map(|t| t.id.clone()).collect();
        self.favorites = Arc::new(tracks);
    }

    pub fn set_saved_albums(&mut self, albums: Vec<Album>) {
        self.saved_album_ids = albums.iter().map(|a| a.id.clone()).collect();
        self.saved_albums = Arc::new(albums);
    }

    pub fn set_favorite_artists(&mut self, artists: Vec<ArtistInfo>) {
        self.favorite_artist_ids = artists.iter().map(|a| a.id.clone()).collect();
        self.saved_artists = Arc::new(artists);
    }

    /// Snapshot of currently loaded user library collections for read-only diffing.
    pub fn library_snapshot(&self) -> LibrarySnapshot {
        LibrarySnapshot {
            playlists: (*self.user_playlists).clone(),
            favorites: (*self.favorites).clone(),
            saved_albums: (*self.saved_albums).clone(),
            favorite_artists: (*self.saved_artists).clone(),
            recently_played: self.recently_played.clone(),
        }
    }

    /// Apply a freshly pulled read-only [`LibrarySnapshot`], mutating only collections
    /// that actually changed so UI scroll positions remain stable.
    pub fn apply_library_snapshot(&mut self, snap: LibrarySnapshot) -> LibraryDiff {
        let diff = diff_library(&self.library_snapshot(), &snap);
        if diff.playlists_changed {
            self.user_playlists = Arc::new(snap.playlists);
        }
        if diff.favorites_changed {
            self.set_favorites(snap.favorites);
        }
        if diff.saved_albums_changed {
            self.set_saved_albums(snap.saved_albums);
        }
        if diff.favorite_artists_changed {
            self.set_favorite_artists(snap.favorite_artists);
        }
        if diff.history_changed && !snap.recently_played.is_empty() {
            self.recently_played = snap.recently_played;
        }
        diff
    }

    /// Evaluate a [`CloudWriteAction`] against `settings.cloud_write_policy`.
    /// Pure helper so the Write Safety Gate is 100% unit-testable without a GPUI runtime.
    pub fn evaluate_cloud_write(&mut self, action: CloudWriteAction) -> CloudWriteGateOutcome {
        match self.settings.cloud_write_policy {
            CloudWritePolicy::ReadOnly => {
                self.status_banner = Some(
                    "Read-only mode is active — cloud modifications are disabled (change in Settings)."
                        .to_string(),
                );
                CloudWriteGateOutcome::BlockedReadOnly
            }
            CloudWritePolicy::AskEveryTime => {
                self.pending_cloud_write = Some(action);
                CloudWriteGateOutcome::NeedsConfirmation
            }
            CloudWritePolicy::AllowSilently => {
                if action.is_destructive() {
                    self.pending_cloud_write = Some(action);
                    CloudWriteGateOutcome::NeedsConfirmation
                } else {
                    CloudWriteGateOutcome::ExecuteNow
                }
            }
        }
    }

    /// Resolve `pending_cloud_write` with the user's chosen [`CloudWritePolicy`].
    /// Returns `Some(action)` when the action should execute, or `None` if Read-Only was selected.
    pub fn resolve_pending_cloud_write(
        &mut self,
        next_policy: CloudWritePolicy,
    ) -> Option<CloudWriteAction> {
        self.settings.cloud_write_policy = next_policy;
        let pending = self.pending_cloud_write.take();
        if next_policy == CloudWritePolicy::ReadOnly {
            self.status_banner = Some(
                "Read-only mode enabled — all Deezer cloud modifications are now disabled."
                    .to_string(),
            );
            None
        } else {
            pending
        }
    }

    pub fn track_sort(&self, scope: TrackListScope) -> TrackSort {
        match scope {
            TrackListScope::Album => self.album_sort,
            TrackListScope::Playlist => self.playlist_sort,
            TrackListScope::SmartTracklist => self.smarttracklist_sort,
            TrackListScope::Favorites => self.favorites_sort,
            TrackListScope::Artist => self.artist_sort,
            TrackListScope::Search => self.search_sort,
        }
    }

    pub fn toggle_track_sort(&mut self, scope: TrackListScope, key: TrackSortKey) {
        match scope {
            TrackListScope::Album => self.album_sort.toggle_key(key),
            TrackListScope::Playlist => self.playlist_sort.toggle_key(key),
            TrackListScope::SmartTracklist => self.smarttracklist_sort.toggle_key(key),
            TrackListScope::Favorites => self.favorites_sort.toggle_key(key),
            TrackListScope::Artist => self.artist_sort.toggle_key(key),
            TrackListScope::Search => self.search_sort.toggle_key(key),
        }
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

enum InboundConnectCmd {
    PlayPause,
    Next,
    Prev,
    Stop,
    Restart,
    CycleRepeat,
    SetRepeat(String),
    ToggleShuffle,
    SetShuffle(bool),
    Seek(i64),
    SetVolume(f64),
    PlayTrack(String),
    PlayPlaylist(String),
    PlayAlbum(String),
    PlayMixTrack(String),
    PlayMixArtist(String),
    QueueAdd { id: String, next: bool },
    QueueJump(usize),
    QueueRemove(usize),
    QueueMove { from: usize, to: usize },
    SetSleep { minutes: u32, end_of_track: bool },
    CancelSleep,
    SetEqEnabled(bool),
    SetEqMono(bool),
    SetEqPreamp(f64),
    SetEqPreset(String),
    SetEqBand { band: usize, db: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudSyncOp {
    Push,
    Patch,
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
    connect_status_snap: Arc<RwLock<ControlState>>,
    connect_account_snap: Arc<RwLock<ConnectAccount>>,
    connect_eq_snap: Arc<RwLock<EqState>>,
    connect_host: Arc<tokio::sync::Mutex<Option<ConnectHost>>>,
    connect_server: Arc<RwLock<Option<Arc<ControlServer>>>>,
    connect_cmd_tx: mpsc::UnboundedSender<InboundConnectCmd>,
    remote_client: Option<RemoteClient>,
    remote_sse_cancel: Option<watch::Sender<bool>>,
    pipe_backend: Option<Arc<DeezerPipeQueueBackend>>,
    live_ws: Option<LiveWsHandle>,
    queue_sync_push_seq: Arc<AtomicU64>,
    queue_sync_poll_inflight: Arc<AtomicBool>,
    queue_sync_push_inflight: Arc<AtomicBool>,
    queue_sync_pending_push: bool,
    queue_sync_pending_takeover: bool,
    queue_sync_pending_announce: bool,
    last_cloud_heartbeat_at: Instant,
    pending_resume_seek_ms: Option<u64>,
    library_sync_inflight: Arc<AtomicBool>,
    active_listen: Option<ActiveListenSession>,
}

#[derive(Debug, Clone)]
struct ActiveListenSession {
    track_id: String,
    format: MediaFormat,
    stream_id: String,
    started_at_unix: u64,
    listened_ms: u64,
    last_tick_pos_ms: u64,
    committed_30s: bool,
    committed_final: bool,
    seek_count: u32,
    pause_count: u32,
    is_shuffle: bool,
    next_track_id: Option<String>,
    context: PlayContext,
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

        // Restore persisted local queue snapshot (and persistent `localQueueID` + last cloud `version`).
        let mut initial_resume_seek_ms: Option<u64> = None;
        let snapshot_path = platform.cache_dir().join("queue_snapshot.json");
        if let Some(persisted) = load_local_queue_snapshot(&snapshot_path) {
            let mut qs = QueueSyncEngine::new(
                Some(persisted.local_queue_id),
                persisted.last_version,
            );
            if !model.settings.cloud_queue_sync {
                qs.set_status(QueueSyncStatus::Disabled);
            }
            model.queue_sync = qs;
            if !persisted.tracks.is_empty() {
                model.current_source_label = if persisted.source_label.is_empty() {
                    "Queue".to_string()
                } else {
                    persisted.source_label
                };
                model.queue.restore_synced(
                    persisted.tracks,
                    Some(persisted.order),
                    persisted.position,
                    persisted.repeat,
                    persisted.shuffle,
                );
                if let Some(cur) = model.queue.current() {
                    model.duration_ms = cur.duration_ms;
                    let clamped_pos = persisted.progress_ms.min(cur.duration_ms);
                    model.position_ms = clamped_pos;
                    if clamped_pos > 1500 {
                        initial_resume_seek_ms = Some(clamped_pos);
                    }
                }
            }
        }

        let playback_clock = cx.new(|_| PlaybackClock {
            position_ms: model.position_ms,
            duration_ms: model.duration_ms,
            playback_state: model.playback_state,
        });
        let thumb_dir = platform.cache_dir().join("artwork");
        let artwork = Arc::new(ArtworkCache::new(Some(cx.svg_renderer()), Some(thumb_dir)));
        let (connect_cmd_tx, mut connect_cmd_rx) = mpsc::unbounded_channel();

        let connect_status_snap = Arc::new(RwLock::new(build_control_state(&model)));
        let connect_account_snap = Arc::new(RwLock::new(ConnectAccount {
            user_id: model.account.user_id.clone(),
            name: model.account.name.clone(),
            offer: model.account.offer.clone(),
        }));
        let connect_eq_snap = Arc::new(RwLock::new(build_eq_state(&model.eq_config)));
        let connect_host = Arc::new(tokio::sync::Mutex::new(None));
        let connect_server = Arc::new(RwLock::new(None));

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
            connect_status_snap,
            connect_account_snap,
            connect_eq_snap,
            connect_host,
            connect_server,
            connect_cmd_tx,
            remote_client: None,
            remote_sse_cancel: None,
            pipe_backend: None,
            live_ws: None,
            queue_sync_push_seq: Arc::new(AtomicU64::new(0)),
            queue_sync_poll_inflight: Arc::new(AtomicBool::new(false)),
            queue_sync_push_inflight: Arc::new(AtomicBool::new(false)),
            queue_sync_pending_push: false,
            queue_sync_pending_takeover: false,
            queue_sync_pending_announce: false,
            last_cloud_heartbeat_at: Instant::now(),
            pending_resume_seek_ms: initial_resume_seek_ms,
            library_sync_inflight: Arc::new(AtomicBool::new(false)),
            active_listen: None,
        };

        store.start_audio_event_loop(cx);
        store.start_artwork_event_loop(cx);
        store.start_cloud_queue_poll_loop(cx);
        store.start_library_sync_loop(cx);
        store.scan_local_downloads_async(cx);

        cx.spawn(async move |this, cx| {
            while let Some(cmd) = connect_cmd_rx.recv().await {
                if this
                    .update(cx, |store, cx| store.handle_inbound_connect_cmd(cmd, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        if store.model.settings.connect_host_enabled {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |store, cx| store.start_connect_host(cx));
            })
            .detach();
        }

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
        let (pos, dur, state) = if let Some(ref rs) = self.model.connect_remote_state {
            (
                rs.position_ms.max(0) as u64,
                rs.duration_ms.max(0) as u64,
                playback_state_from_wire(&rs.state),
            )
        } else {
            (
                self.model.position_ms,
                self.model.duration_ms,
                self.model.playback_state,
            )
        };
        self.playback_clock.update(cx, |clk, cx| {
            clk.position_ms = pos;
            clk.duration_ms = dur;
            clk.playback_state = state;
            cx.notify();
        });
        self.sync_connect_host(false);
    }

    fn sync_connect_host(&self, notify_sse: bool) {
        *self.connect_status_snap.write().expect("status snap") =
            build_control_state(&self.model);
        *self.connect_account_snap.write().expect("acct snap") = ConnectAccount {
            user_id: self.model.account.user_id.clone(),
            name: self.model.account.name.clone(),
            offer: self.model.account.offer.clone(),
        };
        *self.connect_eq_snap.write().expect("eq snap") =
            build_eq_state(&self.model.eq_config);
        if notify_sse && let Some(srv) = self.connect_server.read().expect("srv").as_ref() {
            srv.notify_state_changed();
        }
    }

    fn start_artwork_event_loop(&self, cx: &mut Context<Self>) {
        let mut rx = self.artwork.subscribe();
        cx.spawn(async move |this, cx| {
            let mut last_notify = std::time::Instant::now() - Duration::from_secs(1);
            let min_interval = Duration::from_millis(60);
            while let Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =
                rx.recv().await
            {
                let elapsed = last_notify.elapsed();
                if elapsed < min_interval {
                    cx.background_executor()
                        .timer(min_interval - elapsed)
                        .await;
                }
                while rx.try_recv().is_ok() {}
                let res = this.update(cx, |store, cx| {
                    for img in store.artwork.take_evicted() {
                        cx.drop_image(img, None);
                    }
                    last_notify = std::time::Instant::now();
                    cx.notify();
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
                            let finished_track_id = match &ev {
                                AudioEvent::TrackFinished { track_id } => Some(track_id.clone()),
                                _ => None,
                            };
                            let is_finished = finished_track_id.is_some();
                            let is_transitioned =
                                matches!(ev, AudioEvent::PreloadedTransitioned { .. });
                            store.on_listen_audio_event(&ev);
                            let next_track = store.model.apply_audio_event(ev);
                            if let Some(tid) = finished_track_id
                                && let Some(srv) =
                                    store.connect_server.read().expect("srv").as_ref()
                            {
                                srv.notify_finished(&tid);
                            }
                            if let Some(track) = next_track {
                                store.start_track_stream(track, cx);
                                store.schedule_cloud_queue_sync(
                                    CloudSyncOp::Patch,
                                    false,
                                    true,
                                    150,
                                    cx,
                                );
                            } else if is_finished && store.model.flow_active {
                                store.maybe_refetch_flow(true, cx);
                            } else {
                                if is_transitioned {
                                    store.preload_next_track(cx);
                                    store.maybe_refetch_flow(false, cx);
                                    store.schedule_cloud_queue_sync(
                                        CloudSyncOp::Patch,
                                        false,
                                        true,
                                        150,
                                        cx,
                                    );
                                }
                                store.sync_media_controls();
                                store.sync_clock(cx);
                                if !is_tick {
                                    store.sync_connect_host(true);
                                }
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
                if self.model.explore_page.is_none() {
                    self.load_explore(cx);
                }
                if self.model.charts.is_none() {
                    self.load_dashboard(cx);
                }
            }
            Route::Downloads => {
                self.scan_local_downloads_async(cx);
            }
            _ => {}
        }
        self.model.route_transition_seq = self.model.route_transition_seq.wrapping_add(1);
        self.model.nav.navigate(route);
        cx.notify();
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.model.nav.go_back().is_some() {
            if matches!(self.model.overlay, OverlayState::QueueOverlay(_)) {
                self.close_queue_overlay(cx);
            } else {
                self.model.overlay = OverlayState::None;
            }
            self.model.route_transition_seq = self.model.route_transition_seq.wrapping_add(1);
            cx.notify();
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.model.nav.go_forward().is_some() {
            if matches!(self.model.overlay, OverlayState::QueueOverlay(_)) {
                self.close_queue_overlay(cx);
            } else {
                self.model.overlay = OverlayState::None;
            }
            self.model.route_transition_seq = self.model.route_transition_seq.wrapping_add(1);
            cx.notify();
        }
    }

    pub fn toggle_queue_overlay(&mut self, tab: NowPlayingTab, cx: &mut Context<Self>) {
        match self.model.overlay {
            OverlayState::QueueOverlay(cur) if cur == tab => {
                self.close_queue_overlay(cx);
                return;
            }
            OverlayState::QueueOverlay(_) => {
                self.model.overlay = OverlayState::QueueOverlay(tab);
                self.model.queue_overlay_closing = None;
            }
            _ => {
                self.model.overlay = OverlayState::QueueOverlay(tab);
                self.model.queue_overlay_closing = None;
                self.model.queue_anim_seq = self.model.queue_anim_seq.wrapping_add(1);
            }
        }
        if matches!(self.model.overlay, OverlayState::QueueOverlay(_))
            && self.model.current_lyrics.is_none()
            && let Some(track) = self.model.queue.current().cloned()
        {
            self.load_lyrics(track.id, cx);
        }
        cx.notify();
    }

    pub fn close_queue_overlay(&mut self, cx: &mut Context<Self>) {
        let OverlayState::QueueOverlay(tab) = self.model.overlay else {
            return;
        };
        self.model.overlay = OverlayState::None;
        self.model.queue_anim_seq = self.model.queue_anim_seq.wrapping_add(1);
        if !self.model.settings.reduced_motion {
            self.model.queue_overlay_closing = Some(tab);
            let seq = self.model.queue_anim_seq;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(190))
                    .await;
                let _ = this.update(cx, |s, cx| {
                    if s.model.queue_anim_seq == seq && s.model.queue_overlay_closing.is_some() {
                        s.model.queue_overlay_closing = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.model.queue_overlay_closing = None;
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Authentication & Data Loading
    // -------------------------------------------------------------------------

    pub fn load_explore(&mut self, cx: &mut Context<Self>) {
        if self.model.explore_loading {
            return;
        }
        let client = match self.client.clone() {
            Some(c) => c,
            None => match DeezerClient::new("") {
                Ok(c) => Arc::new(c),
                Err(_) => return,
            },
        };
        self.model.explore_loading = true;
        cx.notify();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.fetch_explore_page().await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.explore_loading = false;
                match res {
                    Ok(Ok(page)) => store.model.explore_page = Some(page),
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "failed to load Explore page");
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_channel(&mut self, target: String, title: String, cx: &mut Context<Self>) {
        if target == "/channels/podcasts" {
            self.navigate(Route::Podcasts, cx);
            return;
        }
        let client = match self.client.clone() {
            Some(c) => c,
            None => match DeezerClient::new("") {
                Ok(c) => Arc::new(c),
                Err(_) => return,
            },
        };
        self.model.channel_loading = true;
        self.model.channel_page = Some((title.clone(), deezer_core::ExplorePage::default()));
        self.navigate(Route::ChannelDetail(target.clone()), cx);
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.fetch_channel_page(&target).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.channel_loading = false;
                match res {
                    Ok(Ok(page)) => store.model.channel_page = Some((title, page)),
                    Ok(Err(err)) => {
                        store.model.status_banner = Some(format!("Channel unavailable: {err}"));
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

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
        if let Some(ref pid) = self.model.settings.profile_id
            && let Err(err) = client.set_profile_id(Some(pid))
        {
            tracing::debug!(error = %err, "set_profile_id failed");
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
                        store.pipe_backend = Some(Arc::new(client.pipe_queue_backend()));
                        store.client = Some(client);
                        store.persist_settings();
                        store.rebuild_downloader(cx);
                        if matches!(store.model.nav.current(), Route::Login) {
                            store.model.nav.reset_to(Route::Home);
                        }
                        store.load_dashboard(cx);
                        store.load_profiles(cx);
                        store.sync_connect_host(true);
                        if store.model.settings.cloud_queue_sync {
                            store.start_live_ws(cx);
                            store.pull_cloud_queue_once(false, cx);
                        }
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
        self.stop_live_ws();
        self.client = None;
        self.pipe_backend = None;
        self.downloader = None;
        self.active_listen = None;
        self.queue_sync_pending_push = false;
        self.queue_sync_pending_takeover = false;
        self.queue_sync_pending_announce = false;
        self.pending_resume_seek_ms = None;
        self.queue_sync_push_seq.fetch_add(1, Ordering::Relaxed);
        self.model.reset_profile_session();
        self.model.account = Account::default();
        self.model.profiles.clear();
        self.model.profiles_loading = false;
        self.model.profile_switching = false;
        self.model.settings.arl = None;
        self.model.settings.profile_id = None;
        self.model.arl_input.clear();
        self.model.auth_error = AuthErrorKind::None;
        self.model.overlay = OverlayState::None;
        self.model.nav.reset_to(Route::Login);
        self.persist_settings();
        self.sync_connect_host(true);
        cx.notify();
    }

    /// Toggle the top-bar profile popover and refresh Family profiles when opening.
    pub fn toggle_profile_menu(&mut self, cx: &mut Context<Self>) {
        if matches!(self.model.overlay, OverlayState::ProfileMenu) {
            self.model.overlay = OverlayState::None;
            cx.notify();
            return;
        }
        self.model.overlay = OverlayState::ProfileMenu;
        if self.model.account.logged_in
            && self.model.profiles.is_empty()
            && !self.model.profiles_loading
        {
            self.load_profiles(cx);
        } else {
            cx.notify();
        }
    }

    /// Fetch switchable Family profiles (`deezer.getChildAccounts`).
    pub fn load_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.model.profiles_loading {
            return;
        }
        self.model.profiles_loading = true;
        cx.notify();

        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(async move { client.profiles().await }).await;
            let _ = this.update(cx, |store, cx| {
                store.model.profiles_loading = false;
                if let Ok(Ok(profiles)) = res {
                    store.model.profiles = profiles;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Switch the live Deezer session to another Family sub-profile (or Admin),
    /// resetting all profile-scoped caches, Pipe JWT, WebSocket, and queue sync.
    pub fn switch_profile(&mut self, target_user_id: String, cx: &mut Context<Self>) {
        let target = target_user_id.trim().to_string();
        if target.is_empty()
            || self.model.profile_switching
            || self.model.account.user_id == target
        {
            if matches!(self.model.overlay, OverlayState::ProfileMenu) {
                self.model.overlay = OverlayState::None;
                cx.notify();
            }
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };

        if matches!(self.model.overlay, OverlayState::ProfileMenu) {
            self.model.overlay = OverlayState::None;
        }
        self.model.profile_switching = true;
        self.model.status_banner = Some("Switching profile...".into());

        // Stop playback, live WS, and pending sync/listen jobs before switching
        // so nothing from the old profile bleeds into the target profile.
        self.stop(cx);
        self.stop_live_ws();
        self.active_listen = None;
        self.queue_sync_pending_push = false;
        self.queue_sync_pending_takeover = false;
        self.queue_sync_pending_announce = false;
        self.pending_resume_seek_ms = None;
        self.queue_sync_push_seq.fetch_add(1, Ordering::Relaxed);
        cx.notify();

        let handle = self.tokio.clone();
        let c_clone = client.clone();
        let target_for_task = target.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { c_clone.switch_profile(Some(&target_for_task)).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.profile_switching = false;
                match res {
                    Ok(Ok(acc)) => {
                        let new_uid = acc.user_id.clone();
                        let new_name = acc.name.clone();
                        store.model.reset_profile_session();
                        store.model.account = acc;
                        store.model.settings.profile_id = Some(new_uid.clone());
                        for p in &mut store.model.profiles {
                            p.current = p.user_id == new_uid;
                        }
                        store.pipe_backend = Some(Arc::new(client.pipe_queue_backend()));
                        store.rebuild_downloader(cx);
                        store.persist_settings();
                        store.sync_connect_host(true);
                        store.sync_media_controls();
                        store.sync_clock(cx);

                        if matches!(
                            store.model.nav.current(),
                            Route::Login
                                | Route::PlaylistDetail(_)
                                | Route::SmartTracklistDetail(_)
                                | Route::FavouriteTracks
                        ) {
                            store.model.nav.reset_to(Route::Home);
                        }

                        store.model.status_banner = Some(format!("Switched to {new_name}"));
                        store.load_dashboard(cx);
                        store.load_profiles(cx);
                        if store.model.settings.cloud_queue_sync {
                            store.start_live_ws(cx);
                            store.pull_cloud_queue_once(false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        store.model.status_banner = Some(format!("Profile switch failed: {err}"));
                        if store.model.settings.cloud_queue_sync {
                            store.start_live_ws(cx);
                        }
                    }
                    Err(join_err) => {
                        store.model.status_banner =
                            Some(format!("Profile switch failed: {join_err}"));
                        if store.model.settings.cloud_queue_sync {
                            store.start_live_ws(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.load_public_charts(cx);
            return;
        };
        let pipe = self.pipe_backend.clone();
        self.model.library_sync_status = LibrarySyncStatus::Syncing;
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let rp_fut = async {
                        match pipe {
                            Some(ref p) => p.fetch_recently_played(24).await,
                            None => Ok(Vec::new()),
                        }
                    };
                    let hot_fut = async {
                        match pipe {
                            Some(ref p) => p.fetch_recommended_hot_tracks().await,
                            None => Ok(Vec::new()),
                        }
                    };
                    let feed_fut = async {
                        match pipe {
                            Some(ref p) => p.fetch_home_feed().await,
                            None => Ok(Vec::new()),
                        }
                    };
                    let (charts, flow, favs, playlists, fav_albums, fav_artists, recent, hot, feed) = tokio::join!(
                        client.charts("0"),
                        client.flow(),
                        client.favorites(),
                        client.playlists(),
                        client.favorite_albums(),
                        client.favorite_artists(),
                        rp_fut,
                        hot_fut,
                        feed_fut,
                    );
                    (charts, flow, favs, playlists, fav_albums, fav_artists, recent, hot, feed)
                })
                .await;

            let _ = this.update(cx, |store, cx| {
                if let Ok((charts, flow, favs, playlists, fav_albums, fav_artists, recent, hot, feed)) = res {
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
                    if let Ok(albs) = fav_albums {
                        store.model.set_saved_albums(albs);
                    }
                    if let Ok(arts) = fav_artists {
                        store.model.set_favorite_artists(arts);
                    }
                    if let Ok(rp) = recent
                        && !rp.is_empty()
                    {
                        store.model.recently_played = rp;
                    }
                    if let Ok(ht) = hot
                        && !ht.is_empty()
                    {
                        store.model.mixes_inspired_by = ht;
                    }
                    if let Ok(secs) = feed
                        && !secs.is_empty()
                    {
                        store.model.home_sections = secs;
                    }
                    let now_unix = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    store.model.library_sync_status = LibrarySyncStatus::Synced { at_unix: now_unix };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Refresh the Homepage "Mixes inspired by..." grid from `me.recommendations.hotTracks`
    /// and a fresh Flow batch, advancing `mixes_refresh_offset` so repeated clicks rotate
    /// through fresh seeds.
    pub fn refresh_mixes_inspired_by(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.model.mixes_refresh_offset = self.model.mixes_refresh_offset.wrapping_add(12);
            cx.notify();
            return;
        };
        if self.model.mixes_refreshing {
            return;
        }
        self.model.mixes_refreshing = true;
        self.model.mixes_refresh_offset = self.model.mixes_refresh_offset.wrapping_add(12);
        cx.notify();

        let pipe = self.pipe_backend.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let hot_fut = async {
                        match pipe {
                            Some(ref p) => p.fetch_recommended_hot_tracks().await,
                            None => Ok(Vec::new()),
                        }
                    };
                    tokio::join!(hot_fut, client.flow())
                })
                .await;

            let _ = this.update(cx, |store, cx| {
                store.model.mixes_refreshing = false;
                if let Ok((hot_res, flow_res)) = res {
                    if let Ok(hot) = hot_res
                        && !hot.is_empty()
                    {
                        store.model.mixes_inspired_by = hot;
                    }
                    if let Ok(fl) = flow_res
                        && !fl.is_empty()
                    {
                        for t in fl {
                            if !store.model.flow_tracks.iter().any(|x| x.id == t.id) {
                                store.model.flow_tracks.push(t);
                            }
                        }
                    }
                }
                cx.notify();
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
        self.model.search_sort = TrackSort::default();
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
        self.model.album_sort = TrackSort::default();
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
        self.model.playlist_sort = TrackSort::default();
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

    /// Navigate to the read-only `SmartTracklist` detail page and load it through
    /// GW `deezer.pageSmartTracklist` (optimistically showing the Home card metadata).
    pub fn open_smart_tracklist(
        &mut self,
        smart_id: String,
        title: String,
        subtitle: String,
        artwork_url: String,
        cx: &mut Context<Self>,
    ) {
        let display_title = if title.trim().is_empty() {
            "Made for you".to_string()
        } else {
            title.clone()
        };
        let optimistic = SmartTracklist {
            id: smart_id.clone(),
            title: display_title.clone(),
            subtitle: subtitle.clone(),
            artwork_url: artwork_url.clone(),
            ..Default::default()
        };
        self.model.detail_smart_tracklist = Some((optimistic, Arc::new(Vec::new())));
        self.model.detail_filter.clear();
        self.model.smarttracklist_sort = TrackSort::default();
        self.model.detail_loading = true;
        self.navigate(Route::SmartTracklistDetail(smart_id.clone()), cx);

        let Some(client) = self.client.clone() else {
            self.model.detail_loading = false;
            self.model.status_banner =
                Some("Sign in to open personalized smart tracklists.".to_string());
            cx.notify();
            return;
        };
        let handle = self.tokio.clone();
        let sid = smart_id.clone();
        cx.spawn(async move |this, cx| {
            let sid_task = sid.clone();
            let res = handle
                .spawn(async move { client.smart_tracklist(&sid_task, "en").await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if !matches!(store.model.nav.current(), Route::SmartTracklistDetail(cur) if cur == &sid)
                {
                    return;
                }
                store.model.detail_loading = false;
                match res {
                    Ok(Ok((mut meta, tracks))) => {
                        if meta.artwork_url.is_empty()
                            && let Some((old, _)) = store.model.detail_smart_tracklist.as_ref()
                        {
                            meta.artwork_url = old.artwork_url.clone();
                        }
                        if meta.title.is_empty() {
                            meta.title = display_title.clone();
                        }
                        if meta.subtitle.is_empty() && !subtitle.is_empty() {
                            meta.subtitle = subtitle.clone();
                        }
                        store.model.detail_smart_tracklist =
                            Some((meta, Arc::new(tracks)));
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, smart_id = %sid, "smart tracklist load failed");
                        store.model.status_banner =
                            Some(format!("Could not load \"{display_title}\": {e}"));
                    }
                    Err(e) => {
                        store.model.status_banner =
                            Some(format!("Could not load \"{display_title}\": {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_artist(&mut self, artist_id: String, cx: &mut Context<Self>) {
        self.model.detail_loading = true;
        self.model.artist_tab = ArtistTab::Discography;
        self.model.artist_sort = TrackSort::default();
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
        let source = source_label.into();
        self.model.current_source_label = source.clone();
        self.infer_play_context_and_record_recent(&source);
        self.pending_resume_seek_ms = None;
        if self.model.queue_sync.pending_remote().is_some() {
            self.model.queue_sync.take_over_from_pending();
            self.model.queue_sync_conflict_device = None;
            self.model.queue_sync_conflict_track_count = 0;
        }
        if let Some(track) = self.model.queue.replace_all(tracks, start_index).cloned() {
            self.start_track_stream(track, cx);
        }
        self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, true, 150, cx);
        cx.notify();
    }

    fn infer_play_context_and_record_recent(&mut self, source_label: &str) {
        if source_label == "Flow" {
            self.model.current_play_context = PlayContext::Flow("0".to_string());
            self.model
                .record_recently_played_item(RecentlyPlayedItem::Flow {
                    id: "0".to_string(),
                    title: "Flow".to_string(),
                    subtitle: "Infinite personalized mix".to_string(),
                    artwork_url: String::new(),
                });
            return;
        }
        match self.model.nav.current().clone() {
            Route::AlbumDetail(id) => {
                self.model.current_play_context = PlayContext::Album(id.clone());
                if let Some((ref album, ref tracks)) = self.model.detail_album
                    && album.id == id
                {
                    let explicit = tracks.iter().any(|t| t.explicit);
                    self.model
                        .record_recently_played_item(RecentlyPlayedItem::Album {
                            album: album.clone(),
                            explicit,
                        });
                }
            }
            Route::PlaylistDetail(id) => {
                self.model.current_play_context = PlayContext::Playlist(id.clone());
                if let Some((ref pl, _)) = self.model.detail_playlist
                    && pl.id == id
                {
                    self.model
                        .record_recently_played_item(RecentlyPlayedItem::Playlist(pl.clone()));
                }
            }
            Route::FavouriteTracks => {
                let uid = self.model.account.user_id.clone();
                self.model.current_play_context = PlayContext::Favorites(uid.clone());
                let loved_pl = self
                    .model
                    .user_playlists
                    .iter()
                    .find(|p| p.is_loved_track)
                    .cloned()
                    .unwrap_or_else(|| Playlist {
                        id: if uid.is_empty() {
                            "loved".to_string()
                        } else {
                            uid
                        },
                        name: "Favourite tracks".to_string(),
                        description: String::new(),
                        owner: self.model.account.name.clone(),
                        owner_id: self.model.account.user_id.clone(),
                        is_loved_track: true,
                        status: PlaylistStatus::Private,
                        checksum: String::new(),
                        date_mod: String::new(),
                        track_count: self.model.favorites.len() as u32,
                        artwork_url: String::new(),
                    });
                self.model
                    .record_recently_played_item(RecentlyPlayedItem::Playlist(loved_pl));
            }
            Route::ArtistDetail(id) => {
                self.model.current_play_context = PlayContext::Artist(id.clone());
                if let Some(ref page) = self.model.detail_artist
                    && page.artist.id == id
                {
                    self.model
                        .record_recently_played_item(RecentlyPlayedItem::Artist(
                            page.artist.clone(),
                        ));
                }
            }
            _ => {
                self.model.current_play_context = PlayContext::Unknown;
            }
        }
    }

    pub fn play_podcast(&mut self, podcast: Podcast, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let pid = podcast.id.clone();
        let pname = podcast.name.clone();
        let pod_clone = podcast.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.podcast_episodes(&pid).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(episodes)) = res {
                    let tracks: Vec<Track> = episodes.into_iter().map(|e| e.as_track()).collect();
                    if !tracks.is_empty() {
                        store.play_tracks(tracks, 0, pname, cx);
                        store.model.current_play_context = PlayContext::Podcast(pod_clone.id.clone());
                        store
                            .model
                            .record_recently_played_item(RecentlyPlayedItem::Podcast(pod_clone));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
        self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, was_empty, 400, cx);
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
        self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, was_empty, 400, cx);
        cx.notify();
    }

    fn play_flow_batch(&mut self, tracks: Vec<Track>, cx: &mut Context<Self>) {
        if tracks.is_empty() {
            return;
        }
        self.play_tracks(tracks, 0, "Flow", cx);
        self.model.flow_active = true;
        self.model.flow_config_id = None;
        self.maybe_refetch_flow(false, cx);
    }

    pub fn start_flow(&mut self, cx: &mut Context<Self>) {
        self.model.flow_config_id = None;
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
        let active_config = self.model.flow_config_id.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    match active_config {
                        Some(cid) => client.flow_config(&cid).await,
                        None => client.flow().await,
                    }
                })
                .await;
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
                            store.schedule_cloud_queue_sync(CloudSyncOp::Push, false, false, 600, cx);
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

    /// Play a `FlowConfig` mood/genre mix through GW `radio.getUserRadio` with
    /// `config_id`; numeric ids (user ids) fall back to generic Flow.
    pub fn play_flow_config(&mut self, config_id: String, title: String, cx: &mut Context<Self>) {
        let cid = config_id.trim().to_string();
        if cid.is_empty() || cid == "0" || cid.bytes().all(|b| b.is_ascii_digit()) {
            self.start_flow(cx);
            return;
        }
        let Some(client) = self.client.clone() else {
            self.model.status_banner = Some("Sign in to play Flow moods.".to_string());
            cx.notify();
            return;
        };
        let label = if title.trim().is_empty() {
            "Flow".to_string()
        } else {
            title
        };
        let cid_task = cid.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.flow_config(&cid_task).await })
                .await;
            let _ = this.update(cx, |store, cx| match res {
                Ok(Ok(tracks)) if !tracks.is_empty() => {
                    store.play_tracks(tracks, 0, label.clone(), cx);
                    store.model.flow_active = true;
                    store.model.flow_config_id = Some(cid.clone());
                    store.maybe_refetch_flow(false, cx);
                    cx.notify();
                }
                Ok(Ok(_)) => {
                    store.model.status_banner =
                        Some(format!("\"{label}\" returned no tracks."));
                    cx.notify();
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, config_id = %cid, "flow mood load failed");
                    store.model.status_banner =
                        Some(format!("Could not load Flow mood \"{label}\": {e}"));
                    cx.notify();
                }
                Err(e) => {
                    store.model.status_banner =
                        Some(format!("Could not load Flow mood \"{label}\": {e}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn play_album_id(&mut self, album_id: String, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let aid = album_id.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.album_tracks(&aid).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res {
                    let label = if name.is_empty() {
                        "Album".to_string()
                    } else {
                        name
                    };
                    store.play_tracks(tracks, 0, label, cx);
                    store.model.current_play_context = PlayContext::Album(album_id.clone());
                    if let Some(alb) = store
                        .model
                        .saved_albums
                        .iter()
                        .find(|a| a.id == album_id)
                        .cloned()
                    {
                        store
                            .model
                            .record_recently_played_item(RecentlyPlayedItem::Album {
                                album: alb,
                                explicit: false,
                            });
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn play_playlist_id(&mut self, playlist_id: String, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let pid = playlist_id.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.playlist_tracks(&pid).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res {
                    let label = if name.is_empty() {
                        "Playlist".to_string()
                    } else {
                        name
                    };
                    store.play_tracks(tracks, 0, label, cx);
                    store.model.current_play_context = PlayContext::Playlist(playlist_id.clone());
                    if let Some(pl) = store
                        .model
                        .user_playlists
                        .iter()
                        .find(|p| p.id == playlist_id)
                        .cloned()
                    {
                        store
                            .model
                            .record_recently_played_item(RecentlyPlayedItem::Playlist(pl));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn play_track_id(&mut self, track_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.track(&track_id).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(t)) = res {
                    store.play_single_track(t, "Connect", cx);
                }
            });
        })
        .detach();
    }

    pub fn toggle_play_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.play_pause().await });
            return;
        }
        match self.model.playback_state {
            PlaybackState::Playing | PlaybackState::Paused => {
                self.player.toggle_pause();
                self.model.playback_state = self.player.state();
                self.sync_media_controls();
                self.sync_clock(cx);
                self.sync_connect_host(true);
                if self.model.playback_state == PlaybackState::Paused {
                    self.schedule_cloud_queue_sync(CloudSyncOp::Patch, false, false, 0, cx);
                } else if self.model.playback_state == PlaybackState::Playing {
                    self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, true, 0, cx);
                }
                cx.notify();
            }
            PlaybackState::Stopped | PlaybackState::Errored => {
                if let Some(cur) = self.model.queue.current().cloned() {
                    self.start_track_stream(cur, cx);
                    self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, true, 150, cx);
                }
            }
            PlaybackState::Loading => {}
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.stop().await });
            return;
        }
        self.commit_active_listen(5_000);
        self.active_listen = None;
        self.play_seq.fetch_add(1, Ordering::AcqRel);
        self.player.stop();
        self.model.playback_state = PlaybackState::Stopped;
        self.model.position_ms = 0;
        self.sync_media_controls();
        self.sync_clock(cx);
        self.sync_connect_host(true);
        cx.notify();
    }

    pub fn next_track(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.next().await });
            return;
        }
        if let Some(track) = self.model.queue.skip_next().cloned() {
            self.pending_resume_seek_ms = None;
            self.start_track_stream(track, cx);
            self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, true, 150, cx);
        } else if self.model.flow_active {
            self.maybe_refetch_flow(true, cx);
        } else {
            self.stop(cx);
        }
    }

    pub fn prev_track(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.prev().await });
            return;
        }
        if self.model.position_ms > 3000 {
            self.seek_ms(0, cx);
            return;
        }
        if let Some(track) = self.model.queue.prev_track().cloned() {
            self.pending_resume_seek_ms = None;
            self.start_track_stream(track, cx);
            self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, true, 150, cx);
        } else {
            self.seek_ms(0, cx);
        }
    }

    pub fn jump_queue(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(track) = self.model.queue.jump(index).cloned() {
            self.pending_resume_seek_ms = None;
            self.start_track_stream(track, cx);
            self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, true, 150, cx);
        }
    }

    pub fn remove_queue_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let cur_idx = self.model.queue.current_index();
        self.model.queue.remove(index);
        if cur_idx == Some(index) {
            if let Some(next_cur) = self.model.queue.current().cloned() {
                self.pending_resume_seek_ms = None;
                self.start_track_stream(next_cur, cx);
            } else {
                self.stop(cx);
            }
        } else {
            self.preload_next_track(cx);
            cx.notify();
        }
        self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, cur_idx == Some(index), 400, cx);
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.model.queue.move_item(from, to) {
            self.preload_next_track(cx);
            self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, false, 400, cx);
            cx.notify();
        }
    }

    pub fn seek_ms(&mut self, ms: u64, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            let target = ms as i64;
            self.dispatch_remote_cmd(cx, async move { rc.seek_ms(target).await });
            return;
        }
        self.player.seek_ms(ms);
        self.model.position_ms = ms;
        if let Some(ref mut sess) = self.active_listen {
            sess.seek_count = sess.seek_count.saturating_add(1);
            sess.last_tick_pos_ms = ms;
        }
        self.sync_media_controls();
        self.sync_clock(cx);
        self.sync_connect_host(true);
        self.schedule_cloud_queue_sync(CloudSyncOp::Patch, false, false, 400, cx);
        cx.notify();
    }

    pub fn set_volume(&mut self, v: f32, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            let vf = f64::from(v.clamp(0.0, 1.0));
            self.dispatch_remote_cmd(cx, async move { rc.set_volume(vf).await });
            return;
        }
        self.model.set_volume(v);
        self.player.set_volume(self.model.volume);
        self.persist_settings();
        self.sync_media_controls();
        self.sync_connect_host(true);
        cx.notify();
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let vol = self.model.toggle_mute();
        self.player.set_volume(vol);
        self.sync_media_controls();
        self.sync_connect_host(true);
        cx.notify();
    }

    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.cycle_repeat().await });
            return;
        }
        self.model.cycle_repeat();
        self.persist_settings();
        self.preload_next_track(cx);
        self.sync_connect_host(true);
        self.schedule_cloud_queue_sync(CloudSyncOp::Patch, true, false, 300, cx);
        cx.notify();
    }

    pub fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.remote_client.clone() {
            self.dispatch_remote_cmd(cx, async move { rc.toggle_shuffle().await });
            return;
        }
        self.model.toggle_shuffle();
        self.persist_settings();
        self.sync_media_controls();
        self.preload_next_track(cx);
        self.sync_connect_host(true);
        self.schedule_cloud_queue_sync(CloudSyncOp::Push, true, false, 400, cx);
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

    fn begin_listen_session(
        &mut self,
        track_id: String,
        format: MediaFormat,
        is_shuffle: bool,
        next_track_id: Option<String>,
        context: PlayContext,
        initial_pos_ms: u64,
    ) {
        if track_id.trim().is_empty() || track_id.starts_with("local:") {
            self.active_listen = None;
            return;
        }
        let stream_id = deezer_core::new_uuid_v4();
        let started_at_unix = deezer_core::queue_sync::unix_now_secs();
        let sess = ActiveListenSession {
            track_id: track_id.clone(),
            format: format.clone(),
            stream_id: stream_id.clone(),
            started_at_unix,
            listened_ms: 0,
            last_tick_pos_ms: initial_pos_ms,
            committed_30s: false,
            committed_final: false,
            seek_count: 0,
            pause_count: 0,
            is_shuffle,
            next_track_id: next_track_id.clone(),
            context: context.clone(),
        };
        self.active_listen = Some(sess);

        if self.model.settings.scrobble_listening_history
            && self.model.settings.cloud_write_policy != CloudWritePolicy::ReadOnly
            && let Some(ref c) = self.client
        {
            let c_log = c.clone();
            self.tokio.spawn(async move {
                if let Err(err) = c_log
                    .log_listen_start(
                        &track_id,
                        &format,
                        &stream_id,
                        started_at_unix,
                        is_shuffle,
                        next_track_id.as_deref(),
                        &context,
                    )
                    .await
                {
                    tracing::warn!(error = %err, "log.listen start failed");
                }
            });
        }
    }

    fn dispatch_listen_commit(&self, sess: &ActiveListenSession) {
        if !self.model.settings.scrobble_listening_history
            || self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly
        {
            return;
        }
        let Some(ref c) = self.client else {
            return;
        };
        let c_log = c.clone();
        let track_id = sess.track_id.clone();
        let format = sess.format.clone();
        let stream_id = sess.stream_id.clone();
        let started_at = sess.started_at_unix;
        let listened_secs = (sess.listened_ms / 1000).max(1);
        let seek_count = sess.seek_count;
        let pause_count = sess.pause_count;
        let is_shuffle = sess.is_shuffle;
        let next_track_id = sess.next_track_id.clone();
        let context = sess.context.clone();
        self.tokio.spawn(async move {
            if let Err(err) = c_log
                .log_listen_commit(
                    &track_id,
                    &format,
                    &stream_id,
                    started_at,
                    listened_secs,
                    seek_count,
                    pause_count,
                    is_shuffle,
                    next_track_id.as_deref(),
                    &context,
                )
                .await
            {
                tracing::warn!(error = %err, track_id = %track_id, "log.listen commit failed");
            }
        });
    }

    fn commit_active_listen(&mut self, min_ms: u64) {
        let Some(mut sess) = self.active_listen.clone() else {
            return;
        };
        if sess.committed_final || sess.listened_ms < min_ms {
            return;
        }
        sess.committed_final = true;
        self.active_listen = Some(sess.clone());
        self.dispatch_listen_commit(&sess);
    }

    fn on_listen_audio_event(&mut self, ev: &AudioEvent) {
        match ev {
            AudioEvent::PositionTick { position_ms, .. } => {
                let mut milestone_sess: Option<ActiveListenSession> = None;
                if let Some(ref mut sess) = self.active_listen {
                    if self.model.playback_state == PlaybackState::Playing {
                        let delta = position_ms.saturating_sub(sess.last_tick_pos_ms).min(1_500);
                        sess.listened_ms = sess.listened_ms.saturating_add(delta);
                        if sess.listened_ms >= 30_000 && !sess.committed_30s {
                            sess.committed_30s = true;
                            milestone_sess = Some(sess.clone());
                        }
                    }
                    sess.last_tick_pos_ms = *position_ms;
                }
                if let Some(sess) = milestone_sess {
                    self.dispatch_listen_commit(&sess);
                }
            }
            AudioEvent::StateChanged(PlaybackState::Paused) => {
                if let Some(ref mut sess) = self.active_listen {
                    sess.pause_count = sess.pause_count.saturating_add(1);
                }
            }
            AudioEvent::TrackFinished { .. } => {
                self.commit_active_listen(5_000);
                self.active_listen = None;
            }
            AudioEvent::PreloadedTransitioned { track_id } => {
                self.commit_active_listen(5_000);
                let fmt = self
                    .model
                    .current_format
                    .clone()
                    .unwrap_or(MediaFormat::Mp3_320);
                let is_shuffle = self.model.queue.is_shuffled();
                let next_tid = self.model.queue.peek_next().map(|t| t.id.clone());
                let ctx = self.model.current_play_context.clone();
                self.begin_listen_session(track_id.clone(), fmt, is_shuffle, next_tid, ctx, 0);
            }
            _ => {}
        }
    }

    fn start_track_stream(&mut self, track: Track, cx: &mut Context<Self>) {
        self.commit_active_listen(5_000);
        self.active_listen = None;
        let seq = self.play_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let resume_seek_ms = self.pending_resume_seek_ms.take();
        self.model.playback_state = PlaybackState::Loading;
        self.model.position_ms = resume_seek_ms.unwrap_or(0);
        self.model.duration_ms = track.duration_ms;
        self.model.current_lyrics = None;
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
        let next_tid = self.model.queue.peek_next().map(|t| t.id.clone());
        let is_shuffle = self.model.queue.is_shuffled();
        let play_ctx = self.model.current_play_context.clone();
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
                    if let Some(ref c) = client {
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
                        let fmt_for_listen = plan.format.clone();
                        let is_preview = plan.preview;
                        store.model.duration_ms = effective_dur;
                        store.model.current_format = Some(plan.format.clone());
                        if is_preview {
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
                            if let Some(seek_ms) = resume_seek_ms
                                && seek_ms > 1500
                                && seek_ms < effective_dur.saturating_sub(2000)
                            {
                                player.seek_ms(seek_ms);
                                store.model.position_ms = seek_ms;
                                store.sync_clock(cx);
                            }
                            if !is_preview {
                                store.begin_listen_session(
                                    track.id.clone(),
                                    fmt_for_listen,
                                    is_shuffle,
                                    next_tid.clone(),
                                    play_ctx.clone(),
                                    resume_seek_ms.unwrap_or(0),
                                );
                            }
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
                    if let Err(err) = player.preload(plan, dur, None) {
                        tracing::debug!(error = %err, "gapless preload failed");
                    }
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

    pub fn toggle_reduced_motion(&mut self, cx: &mut Context<Self>) {
        self.model.settings.reduced_motion = !self.model.settings.reduced_motion;
        self.persist_settings();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Library Favorites & Playlists
    // -------------------------------------------------------------------------

    pub fn toggle_track_sort(
        &mut self,
        scope: TrackListScope,
        key: TrackSortKey,
        cx: &mut Context<Self>,
    ) {
        self.model.toggle_track_sort(scope, key);
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Safe Cloud Library Pull Sync & Write Safety Gate
    // -------------------------------------------------------------------------

    fn start_library_sync_loop(&self, cx: &mut Context<Self>) {
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let mut elapsed_secs: u64 = 0;
            loop {
                let _ = handle
                    .spawn(async { tokio::time::sleep(Duration::from_secs(15)).await })
                    .await;
                elapsed_secs = elapsed_secs.saturating_add(15);
                let res = this.update(cx, |store, cx| {
                    if !store.model.account.logged_in || !store.model.settings.library_auto_sync {
                        return;
                    }
                    let interval = store.model.settings.library_sync_interval_secs.clamp(30, 600);
                    if elapsed_secs >= interval {
                        elapsed_secs = 0;
                        store.sync_library(false, cx);
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Strictly read-only pull of Deezer playlists, favorites, saved albums, favorite artists,
    /// and listening history. Never issues any write/POST mutation to Deezer.
    pub fn sync_library(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.model.account.logged_in {
            return;
        }
        if self
            .library_sync_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if force {
            self.model.library_sync_status = LibrarySyncStatus::Syncing;
            cx.notify();
        }
        let pipe = self.pipe_backend.clone();
        let inflight = self.library_sync_inflight.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let rp_fut = async {
                        match pipe {
                            Some(p) => p.fetch_recently_played(24).await,
                            None => Ok(Vec::new()),
                        }
                    };
                    let (playlists, favorites, saved_albums, favorite_artists, recently_played) = tokio::join!(
                        client.playlists(),
                        client.favorites(),
                        client.favorite_albums(),
                        client.favorite_artists(),
                        rp_fut,
                    );
                    (
                        playlists,
                        favorites,
                        saved_albums,
                        favorite_artists,
                        recently_played,
                    )
                })
                .await;
            inflight.store(false, Ordering::Release);

            let _ = this.update(cx, |store, cx| {
                let Ok((playlists, favorites, saved_albums, favorite_artists, recently_played)) =
                    res
                else {
                    return;
                };

                // Classify connectivity failure if all core pulls failed with NoNetwork.
                let mut network_err: Option<String> = None;
                let mut first_err: Option<String> = None;
                for r in [
                    playlists.as_ref().err(),
                    favorites.as_ref().err(),
                    saved_albums.as_ref().err(),
                    favorite_artists.as_ref().err(),
                ]
                .into_iter()
                .flatten()
                {
                    if r.is_no_network() {
                        network_err.get_or_insert_with(|| r.to_string());
                    } else {
                        first_err.get_or_insert_with(|| r.to_string());
                    }
                }

                let cur_snap = store.model.library_snapshot();
                let next_snap = LibrarySnapshot {
                    playlists: playlists.unwrap_or(cur_snap.playlists),
                    favorites: favorites.unwrap_or(cur_snap.favorites),
                    saved_albums: saved_albums.unwrap_or(cur_snap.saved_albums),
                    favorite_artists: favorite_artists.unwrap_or(cur_snap.favorite_artists),
                    recently_played: recently_played
                        .ok()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(cur_snap.recently_played),
                };

                let diff = store.model.apply_library_snapshot(next_snap);

                // If the user currently has a playlist open and its remote checksum/count/title
                // changed, refresh its tracks seamlessly without jumping navigation.
                if let Route::PlaylistDetail(open_id) = store.model.nav.current().clone()
                    && (force || diff.changed_playlist_ids.contains(&open_id))
                    && let Some(updated_pl) = store
                        .model
                        .user_playlists
                        .iter()
                        .find(|p| p.id == open_id)
                        .cloned()
                {
                    store.refresh_open_playlist_tracks(updated_pl, cx);
                }

                if let Some(_net) = network_err
                    && !diff.any_changed()
                {
                    store.model.library_sync_status = LibrarySyncStatus::Offline;
                } else if let Some(err) = first_err
                    && !diff.any_changed()
                {
                    store.model.library_sync_status = LibrarySyncStatus::Error(err);
                } else {
                    let now_unix = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    store.model.library_sync_status =
                        LibrarySyncStatus::Synced { at_unix: now_unix };
                }

                if force || diff.any_changed() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_open_playlist_tracks(&mut self, playlist: Playlist, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let pid = playlist.id.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.playlist_tracks(&pid).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                if let Ok(Ok(tracks)) = res
                    && matches!(store.model.nav.current(), Route::PlaylistDetail(id) if id == &playlist.id)
                {
                    store.model.detail_playlist = Some((playlist, Arc::new(tracks)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_cloud_write_policy(&mut self, policy: CloudWritePolicy, cx: &mut Context<Self>) {
        self.model.settings.cloud_write_policy = policy;
        if policy == CloudWritePolicy::ReadOnly {
            self.model.pending_cloud_write = None;
            if matches!(
                self.model.overlay,
                OverlayState::AddToPlaylistPicker(_)
                    | OverlayState::CreatePlaylistModal
                    | OverlayState::RenamePlaylistModal(_)
            ) {
                self.model.overlay = OverlayState::None;
            }
        }
        self.persist_settings();
        cx.notify();
    }

    pub fn toggle_library_auto_sync(&mut self, cx: &mut Context<Self>) {
        self.model.settings.library_auto_sync = !self.model.settings.library_auto_sync;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_library_sync_interval(&mut self, secs: u64, cx: &mut Context<Self>) {
        self.model.settings.library_sync_interval_secs = secs.clamp(30, 600);
        self.persist_settings();
        cx.notify();
    }

    pub fn toggle_scrobble_listening_history(&mut self, cx: &mut Context<Self>) {
        if self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
            self.model.status_banner = Some(
                "Read-only mode is active — disable Read-only mode to report listening history."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.model.settings.scrobble_listening_history =
            !self.model.settings.scrobble_listening_history;
        self.persist_settings();
        cx.notify();
    }

    pub fn open_add_to_playlist_picker(&mut self, track: Track, cx: &mut Context<Self>) {
        if self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
            self.model.status_banner = Some(
                "Read-only mode is active — cloud modifications are disabled (change in Settings)."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.model.overlay = OverlayState::AddToPlaylistPicker(Box::new(track));
        cx.notify();
    }

    pub fn open_create_playlist(&mut self, cx: &mut Context<Self>) {
        if self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
            self.model.status_banner = Some(
                "Read-only mode is active — cloud modifications are disabled (change in Settings)."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.model.new_playlist_title.clear();
        self.model.new_playlist_description.clear();
        self.model.new_playlist_status = PlaylistStatus::Public;
        self.model.overlay = OverlayState::CreatePlaylistModal;
        cx.notify();
    }

    pub fn open_rename_playlist(&mut self, playlist: Playlist, cx: &mut Context<Self>) {
        if self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
            self.model.status_banner = Some(
                "Read-only mode is active — cloud modifications are disabled (change in Settings)."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if !playlist.is_editable_by(&self.model.account.user_id) {
            self.model.status_banner = Some(
                "Only playlists you own (excluding Loved tracks) can be renamed.".to_string(),
            );
            cx.notify();
            return;
        }
        self.model.rename_playlist_input = playlist.name.clone();
        self.model.rename_playlist_description = playlist.description.clone();
        self.model.rename_playlist_status = playlist.status;
        self.model.overlay = OverlayState::RenamePlaylistModal(Box::new(playlist));
        cx.notify();
    }

    /// Single choke point for EVERY cloud-modifying action in `deezrs`.
    /// No view or helper may dispatch a Deezer write endpoint without passing through here.
    pub fn request_cloud_write(&mut self, action: CloudWriteAction, cx: &mut Context<Self>) {
        if self.client.is_none() || !self.model.account.logged_in {
            self.model.status_banner = Some("Sign in with a Deezer ARL to modify your library.".to_string());
            cx.notify();
            return;
        }
        // Pre-flight UI ownership guard before even opening the confirmation modal.
        let uid = self.model.account.user_id.clone();
        match &action {
            CloudWriteAction::AddTrackToPlaylist { playlist, .. }
            | CloudWriteAction::RemoveTrackFromPlaylist { playlist, .. }
            | CloudWriteAction::ReorderPlaylistTrack { playlist, .. }
            | CloudWriteAction::RenamePlaylist { playlist, .. }
            | CloudWriteAction::DeletePlaylist { playlist }
                if !playlist.is_editable_by(&uid) =>
            {
                self.model.status_banner = Some(if playlist.is_loved_track {
                    "The special Loved tracks playlist is protected from playlist edits."
                        .to_string()
                } else {
                    "Cannot modify a playlist you do not own.".to_string()
                });
                cx.notify();
                return;
            }
            _ => {}
        }

        match self.model.evaluate_cloud_write(action.clone()) {
            CloudWriteGateOutcome::BlockedReadOnly | CloudWriteGateOutcome::NeedsConfirmation => {
                cx.notify();
            }
            CloudWriteGateOutcome::ExecuteNow => {
                self.execute_cloud_write(action, cx);
            }
        }
    }

    /// Confirm the pending Safety Modal choice (`AskEveryTime`, `AllowSilently`, or `ReadOnly`).
    pub fn confirm_pending_cloud_write(
        &mut self,
        next_policy: CloudWritePolicy,
        cx: &mut Context<Self>,
    ) {
        let maybe_action = self.model.resolve_pending_cloud_write(next_policy);
        if next_policy == CloudWritePolicy::ReadOnly
            && matches!(
                self.model.overlay,
                OverlayState::AddToPlaylistPicker(_)
                    | OverlayState::CreatePlaylistModal
                    | OverlayState::RenamePlaylistModal(_)
            )
        {
            self.model.overlay = OverlayState::None;
        }
        self.persist_settings();
        if let Some(action) = maybe_action {
            self.execute_cloud_write(action, cx);
        } else {
            cx.notify();
        }
    }

    pub fn cancel_pending_cloud_write(&mut self, cx: &mut Context<Self>) {
        self.model.pending_cloud_write = None;
        cx.notify();
    }

    fn execute_cloud_write(&mut self, action: CloudWriteAction, cx: &mut Context<Self>) {
        if self.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let handle = self.tokio.clone();

        match action {
            CloudWriteAction::ToggleFavoriteTrack { track, add } => {
                let prev_favs = self.model.favorites.clone();
                let prev_ids = self.model.favorite_ids.clone();
                let favs = Arc::make_mut(&mut self.model.favorites);
                if add {
                    self.model.favorite_ids.insert(track.id.clone());
                    if !favs.iter().any(|t| t.id == track.id) {
                        let mut inserted = (*track).clone();
                        if inserted.added_at.is_none()
                            && let Ok(d) = SystemTime::now().duration_since(UNIX_EPOCH)
                        {
                            inserted.added_at = Some(d.as_secs() as i64);
                        }
                        favs.insert(0, inserted);
                    }
                } else {
                    self.model.favorite_ids.remove(&track.id);
                    favs.retain(|t| t.id != track.id);
                }
                cx.notify();

                let tid = track.id.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            if add {
                                client.add_favorite_track(&tid).await
                            } else {
                                client.remove_favorite_track(&tid).await
                            }
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        if let Ok(Err(err)) = res {
                            store.model.favorites = prev_favs;
                            store.model.favorite_ids = prev_ids;
                            store.model.status_banner =
                                Some(format!("Failed to update Favourite tracks: {err}"));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }

            CloudWriteAction::ToggleFavoriteAlbum { album, add } => {
                let prev_albums = self.model.saved_albums.clone();
                let prev_ids = self.model.saved_album_ids.clone();
                let albums = Arc::make_mut(&mut self.model.saved_albums);
                if add {
                    self.model.saved_album_ids.insert(album.id.clone());
                    if !albums.iter().any(|a| a.id == album.id) {
                        albums.insert(0, (*album).clone());
                    }
                } else {
                    self.model.saved_album_ids.remove(&album.id);
                    albums.retain(|a| a.id != album.id);
                }
                cx.notify();

                let aid = album.id.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            if add {
                                client.add_favorite_album(&aid).await
                            } else {
                                client.remove_favorite_album(&aid).await
                            }
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        if let Ok(Err(err)) = res {
                            store.model.saved_albums = prev_albums;
                            store.model.saved_album_ids = prev_ids;
                            store.model.status_banner =
                                Some(format!("Failed to update saved albums: {err}"));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }

            CloudWriteAction::ToggleFavoriteArtist { artist, add } => {
                let prev_artists = self.model.saved_artists.clone();
                let prev_ids = self.model.favorite_artist_ids.clone();
                let artists = Arc::make_mut(&mut self.model.saved_artists);
                if add {
                    self.model.favorite_artist_ids.insert(artist.id.clone());
                    if !artists.iter().any(|a| a.id == artist.id) {
                        artists.insert(0, (*artist).clone());
                    }
                } else {
                    self.model.favorite_artist_ids.remove(&artist.id);
                    artists.retain(|a| a.id != artist.id);
                }
                cx.notify();

                let aid = artist.id.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            if add {
                                client.add_favorite_artist(&aid).await
                            } else {
                                client.remove_favorite_artist(&aid).await
                            }
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        if let Ok(Err(err)) = res {
                            store.model.saved_artists = prev_artists;
                            store.model.favorite_artist_ids = prev_ids;
                            store.model.status_banner =
                                Some(format!("Failed to update favourite artists: {err}"));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }

            CloudWriteAction::CreatePlaylist {
                title,
                description,
                track_ids,
                status,
            } => {
                self.model.new_playlist_title.clear();
                self.model.new_playlist_description.clear();
                self.model.new_playlist_status = PlaylistStatus::Public;
                if matches!(self.model.overlay, OverlayState::CreatePlaylistModal) {
                    self.model.overlay = OverlayState::None;
                }
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            let id = client
                                .create_playlist_with_details(
                                    &title,
                                    &description,
                                    &track_ids,
                                    status,
                                )
                                .await?;
                            let pls = client.playlists().await?;
                            Ok::<_, DeezerError>((id, pls))
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok((_, pls))) => {
                                store.model.user_playlists = Arc::new(pls);
                                store.model.status_banner = Some("Playlist created.".to_string());
                            }
                            Ok(Err(err)) => {
                                store.model.status_banner =
                                    Some(format!("Failed to create playlist: {err}"));
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }

            CloudWriteAction::AddTrackToPlaylist { playlist, track } => {
                // Avoid accidental duplicate if this playlist is currently loaded in detail view.
                if let Some((ref open_pl, ref open_tracks)) = self.model.detail_playlist
                    && open_pl.id == playlist.id
                    && open_tracks.iter().any(|t| t.id == track.id)
                {
                    self.model.status_banner = Some(format!(
                        "\"{}\" is already in \"{}\".",
                        track.name, playlist.name
                    ));
                    cx.notify();
                    return;
                }
                let pid = playlist.id.clone();
                let pname = playlist.name.clone();
                let tid = track.id.clone();
                let tname = track.name.clone();
                if matches!(self.model.overlay, OverlayState::AddToPlaylistPicker(_)) {
                    self.model.overlay = OverlayState::None;
                }
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            client.add_to_playlist(&pid, &tid).await?;
                            let pls = client.playlists().await.ok();
                            Ok::<_, DeezerError>((pid, pls))
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok((pid, pls))) => {
                                if let Some(pls) = pls {
                                    store.model.user_playlists = Arc::new(pls);
                                }
                                if let Some(updated_pl) = store
                                    .model
                                    .user_playlists
                                    .iter()
                                    .find(|p| p.id == pid)
                                    .cloned()
                                    && matches!(store.model.nav.current(), Route::PlaylistDetail(id) if id == &pid)
                                {
                                    store.refresh_open_playlist_tracks(updated_pl, cx);
                                }
                                store.model.status_banner =
                                    Some(format!("Added \"{tname}\" to \"{pname}\"."));
                            }
                            Ok(Err(err)) => {
                                store.model.status_banner =
                                    Some(format!("Failed to add track to playlist: {err}"));
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }

            CloudWriteAction::RemoveTrackFromPlaylist { playlist, track } => {
                let prev_detail = self.model.detail_playlist.clone();
                if let Some((ref mut pl, ref mut tracks_arc)) = self.model.detail_playlist
                    && pl.id == playlist.id
                {
                    Arc::make_mut(tracks_arc).retain(|t| t.id != track.id);
                    pl.track_count = tracks_arc.len() as u32;
                }
                if matches!(self.model.overlay, OverlayState::TrackContextMenu(_)) {
                    self.model.overlay = OverlayState::None;
                }
                cx.notify();

                let pid = playlist.id.clone();
                let pname = playlist.name.clone();
                let tid = track.id.clone();
                let tname = track.name.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            client.remove_from_playlist(&pid, &tid).await?;
                            let pls = client.playlists().await.ok();
                            Ok::<_, DeezerError>(pls)
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok(pls)) => {
                                if let Some(pls) = pls {
                                    store.model.user_playlists = Arc::new(pls);
                                }
                                store.model.status_banner =
                                    Some(format!("Removed \"{tname}\" from \"{pname}\"."));
                            }
                            Ok(Err(err)) => {
                                store.model.detail_playlist = prev_detail;
                                store.model.status_banner =
                                    Some(format!("Failed to remove track: {err}"));
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }

            CloudWriteAction::ReorderPlaylistTrack { playlist, from, to } => {
                // Only reorder the full, unfiltered, unsorted playlist currently loaded.
                if !self.model.detail_filter.trim().is_empty()
                    || self.model.playlist_sort.key != TrackSortKey::Default
                {
                    self.model.status_banner = Some(
                        "Clear search filter and switch to Default order before reordering tracks."
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                let prev_detail = self.model.detail_playlist.clone();
                let Some((ref open_pl, ref mut open_tracks_arc)) = self.model.detail_playlist
                else {
                    return;
                };
                if open_pl.id != playlist.id {
                    return;
                }
                let len = open_tracks_arc.len();
                if from >= len || to >= len || from == to {
                    return;
                }
                let tracks_mut = Arc::make_mut(open_tracks_arc);
                let moved = tracks_mut.remove(from);
                tracks_mut.insert(to, moved);
                let new_ids: Vec<String> = tracks_mut.iter().map(|t| t.id.clone()).collect();
                let expected_checksum = if playlist.checksum.is_empty() {
                    None
                } else {
                    Some(playlist.checksum.clone())
                };
                cx.notify();

                let pid = playlist.id.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            client
                                .reorder_playlist_checked(
                                    &pid,
                                    expected_checksum.as_deref(),
                                    &new_ids,
                                )
                                .await?;
                            let meta = client.playlist_meta(&pid).await.ok();
                            let pls = client.playlists().await.ok();
                            Ok::<_, DeezerError>((meta, pls))
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok((meta, pls))) => {
                                if let Some(pls) = pls {
                                    store.model.user_playlists = Arc::new(pls);
                                }
                                if let Some(m) = meta
                                    && let Some((ref mut pl, _)) = store.model.detail_playlist
                                    && pl.id == m.id
                                {
                                    *pl = m;
                                }
                            }
                            Ok(Err(err)) => {
                                store.model.detail_playlist = prev_detail;
                                let is_conflict = matches!(err, DeezerError::PlaylistConflict { .. });
                                store.model.status_banner = Some(err.to_string());
                                if is_conflict {
                                    store.sync_library(true, cx);
                                }
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }

            CloudWriteAction::RenamePlaylist {
                playlist,
                new_title,
                new_description,
                new_status,
            } => {
                let trimmed = new_title.trim().to_string();
                if trimmed.is_empty() {
                    return;
                }
                let trimmed_desc = new_description.trim().to_string();
                let prev_pls = self.model.user_playlists.clone();
                let prev_detail = self.model.detail_playlist.clone();
                for p in Arc::make_mut(&mut self.model.user_playlists) {
                    if p.id == playlist.id {
                        p.name = trimmed.clone();
                        p.description = trimmed_desc.clone();
                        p.status = new_status;
                    }
                }
                if let Some((ref mut pl, _)) = self.model.detail_playlist
                    && pl.id == playlist.id
                {
                    pl.name = trimmed.clone();
                    pl.description = trimmed_desc.clone();
                    pl.status = new_status;
                }
                self.model.overlay = OverlayState::None;
                cx.notify();

                let pid = playlist.id.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            client
                                .update_playlist_with_description(
                                    &pid,
                                    &trimmed,
                                    &trimmed_desc,
                                    new_status,
                                )
                                .await?;
                            let pls = client.playlists().await.ok();
                            Ok::<_, DeezerError>(pls)
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok(pls)) => {
                                if let Some(pls) = pls {
                                    store.model.user_playlists = Arc::new(pls);
                                }
                                store.model.status_banner = Some("Playlist renamed.".to_string());
                            }
                            Ok(Err(err)) => {
                                store.model.user_playlists = prev_pls;
                                store.model.detail_playlist = prev_detail;
                                store.model.status_banner =
                                    Some(format!("Failed to rename playlist: {err}"));
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }

            CloudWriteAction::DeletePlaylist { playlist } => {
                let prev_pls = self.model.user_playlists.clone();
                let prev_detail = self.model.detail_playlist.clone();
                Arc::make_mut(&mut self.model.user_playlists).retain(|p| p.id != playlist.id);
                if matches!(self.model.nav.current(), Route::PlaylistDetail(id) if id == &playlist.id)
                {
                    self.model.detail_playlist = None;
                    self.model.nav.navigate(Route::Playlists);
                }
                cx.notify();

                let pid = playlist.id.clone();
                let pname = playlist.name.clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            client.delete_playlist(&pid).await?;
                            let pls = client.playlists().await.ok();
                            Ok::<_, DeezerError>(pls)
                        })
                        .await;
                    let _ = this.update(cx, |store, cx| {
                        match res {
                            Ok(Ok(pls)) => {
                                if let Some(pls) = pls {
                                    store.model.user_playlists = Arc::new(pls);
                                }
                                store.model.status_banner =
                                    Some(format!("Deleted playlist \"{pname}\"."));
                            }
                            Ok(Err(err)) => {
                                store.model.user_playlists = prev_pls;
                                store.model.detail_playlist = prev_detail;
                                store.model.status_banner =
                                    Some(format!("Failed to delete playlist: {err}"));
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    pub fn toggle_favorite(&mut self, track: Track, cx: &mut Context<Self>) {
        let add = !self.model.favorite_ids.contains(&track.id);
        self.request_cloud_write(
            CloudWriteAction::ToggleFavoriteTrack {
                track: Box::new(track),
                add,
            },
            cx,
        );
    }

    pub fn toggle_favorite_album(&mut self, album: Album, cx: &mut Context<Self>) {
        let add = !self.model.saved_album_ids.contains(&album.id);
        self.request_cloud_write(
            CloudWriteAction::ToggleFavoriteAlbum {
                album: Box::new(album),
                add,
            },
            cx,
        );
    }

    pub fn toggle_favorite_artist(&mut self, artist: ArtistInfo, cx: &mut Context<Self>) {
        let add = !self.model.favorite_artist_ids.contains(&artist.id);
        self.request_cloud_write(
            CloudWriteAction::ToggleFavoriteArtist {
                artist: Box::new(artist),
                add,
            },
            cx,
        );
    }

    pub fn create_playlist(&mut self, title: String, cx: &mut Context<Self>) {
        let status = self.model.new_playlist_status;
        let desc = self.model.new_playlist_description.clone();
        self.create_playlist_with_details(title, desc, status, cx);
    }

    pub fn create_playlist_with_status(
        &mut self,
        title: String,
        status: PlaylistStatus,
        cx: &mut Context<Self>,
    ) {
        self.create_playlist_with_details(title, String::new(), status, cx);
    }

    pub fn create_playlist_with_details(
        &mut self,
        title: String,
        description: String,
        status: PlaylistStatus,
        cx: &mut Context<Self>,
    ) {
        let trimmed = title.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.request_cloud_write(
            CloudWriteAction::CreatePlaylist {
                title: trimmed,
                description: description.trim().to_string(),
                track_ids: Vec::new(),
                status,
            },
            cx,
        );
    }

    pub fn add_track_to_playlist(
        &mut self,
        playlist: Playlist,
        track: Track,
        cx: &mut Context<Self>,
    ) {
        self.request_cloud_write(
            CloudWriteAction::AddTrackToPlaylist {
                playlist: Box::new(playlist),
                track: Box::new(track),
            },
            cx,
        );
    }

    pub fn remove_track_from_playlist(
        &mut self,
        playlist: Playlist,
        track: Track,
        cx: &mut Context<Self>,
    ) {
        self.request_cloud_write(
            CloudWriteAction::RemoveTrackFromPlaylist {
                playlist: Box::new(playlist),
                track: Box::new(track),
            },
            cx,
        );
    }

    pub fn reorder_playlist_track(
        &mut self,
        playlist: Playlist,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        self.request_cloud_write(
            CloudWriteAction::ReorderPlaylistTrack {
                playlist: Box::new(playlist),
                from,
                to,
            },
            cx,
        );
    }

    pub fn rename_playlist(&mut self, playlist: Playlist, new_title: String, cx: &mut Context<Self>) {
        let status = self.model.rename_playlist_status;
        let desc = self.model.rename_playlist_description.clone();
        self.update_playlist_details(playlist, new_title, desc, status, cx);
    }

    pub fn update_playlist_details(
        &mut self,
        playlist: Playlist,
        new_title: String,
        new_description: String,
        new_status: PlaylistStatus,
        cx: &mut Context<Self>,
    ) {
        let trimmed = new_title.trim().to_string();
        let trimmed_desc = new_description.trim().to_string();
        if trimmed.is_empty()
            || (trimmed == playlist.name
                && trimmed_desc == playlist.description.trim()
                && new_status == playlist.status)
        {
            self.model.overlay = OverlayState::None;
            cx.notify();
            return;
        }
        self.request_cloud_write(
            CloudWriteAction::RenamePlaylist {
                playlist: Box::new(playlist),
                new_title: trimmed,
                new_description: trimmed_desc,
                new_status,
            },
            cx,
        );
    }

    pub fn delete_playlist(&mut self, playlist: Playlist, cx: &mut Context<Self>) {
        self.request_cloud_write(
            CloudWriteAction::DeletePlaylist {
                playlist: Box::new(playlist),
            },
            cx,
        );
    }

    // -------------------------------------------------------------------------
    // Official Deezer Cloud Queue Sync (`pipe.deezer.com/api` + `live.deezer.com` WS)
    // -------------------------------------------------------------------------

    fn start_live_ws(&mut self, cx: &mut Context<Self>) {
        self.stop_live_ws();
        if !self.model.settings.cloud_queue_sync {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let (handle, mut rx) = {
            let _guard = self.tokio.enter();
            LiveWsHandle::start(client)
        };
        self.live_ws = Some(handle);

        cx.spawn(async move |this, cx| {
            loop {
                match rx.recv().await {
                    Ok(LiveEvent::RemotePlaybackStarted { track_id, .. }) => {
                        let res = this.update(cx, |store, cx| {
                            if !store.model.settings.cloud_queue_sync
                                || store.model.connect_active_device.is_some()
                            {
                                return;
                            }
                            tracing::info!(
                                track_id = %track_id,
                                "live.deezer.com WS signaled remote playback; stopping and pulling queue"
                            );
                            if store.model.is_actively_playing()
                                || store.model.playback_state == PlaybackState::Paused
                            {
                                store.play_seq.fetch_add(1, Ordering::AcqRel);
                                store.player.stop();
                                store.model.playback_state = PlaybackState::Stopped;
                                store.model.status_banner = Some(
                                    "Playback stopped — another Deezer client started playing"
                                        .to_string(),
                                );
                                store.sync_media_controls();
                                store.sync_clock(cx);
                                store.sync_connect_host(true);
                                cx.notify();
                            }
                            store.pull_cloud_queue_once(false, cx);
                        });
                        if res.is_err() {
                            break;
                        }
                        // Follow-up pull 450 ms later in case the remote client's `KmpQsPushQueueState`
                        // committed right after its `STREAM` WebSocket broadcast.
                        cx.background_executor()
                            .timer(Duration::from_millis(450))
                            .await;
                        if this
                            .update(cx, |store, cx| store.pull_cloud_queue_once(false, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(LiveEvent::QueueStateUpdated { new_cloud_id, .. }) => {
                        let res = this.update(cx, |store, cx| {
                            if !store.model.settings.cloud_queue_sync
                                || store.model.connect_active_device.is_some()
                            {
                                return;
                            }
                            if store.model.queue_sync.last_version() == Some(new_cloud_id.as_str()) {
                                return;
                            }
                            tracing::info!(
                                new_cloud_id = %new_cloud_id,
                                "live.deezer.com QueueSynchronizer signaled update; pulling queue"
                            );
                            store.pull_cloud_queue_once(false, cx);
                        });
                        if res.is_err() {
                            break;
                        }
                    }
                    Ok(LiveEvent::Connected | LiveEvent::Disconnected) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn stop_live_ws(&mut self) {
        if let Some(ws) = self.live_ws.take() {
            ws.shutdown();
        }
    }

    fn start_cloud_queue_poll_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let sleep_dur = match this.read_with(cx, |store, _| {
                    if !store.model.settings.cloud_queue_sync
                        || store.pipe_backend.is_none()
                        || store.model.connect_active_device.is_some()
                    {
                        Duration::from_secs(5)
                    } else if store.model.is_actively_playing() {
                        Duration::from_secs(4)
                    } else {
                        Duration::from_millis(2500)
                    }
                }) {
                    Ok(d) => d,
                    Err(_) => break,
                };

                cx.background_executor().timer(sleep_dur).await;

                let res = this.update(cx, |store, cx| {
                    if !store.model.settings.cloud_queue_sync
                        || store.pipe_backend.is_none()
                        || store.model.connect_active_device.is_some()
                    {
                        return;
                    }
                    // Send a lightweight progress heartbeat every ~15s while playing (if no pending conflict).
                    if store.model.is_actively_playing()
                        && store.model.queue_sync.pending_remote().is_none()
                        && !store.model.queue.is_empty()
                        && store.last_cloud_heartbeat_at.elapsed() >= Duration::from_secs(15)
                    {
                        store.last_cloud_heartbeat_at = Instant::now();
                        store.schedule_cloud_queue_sync(CloudSyncOp::Patch, false, false, 0, cx);
                        return;
                    }
                    store.pull_cloud_queue_once(false, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn persist_local_queue_snapshot(&self) {
        let path = self.platform.cache_dir().join("queue_snapshot.json");
        let snapshot = PersistedQueueFile::from_queue(
            self.model.queue_sync.local_queue_id().to_string(),
            self.model.queue_sync.last_version().map(ToOwned::to_owned),
            &self.model.queue,
            self.model.position_ms,
            self.model.current_source_label.clone(),
        );
        self.tokio.spawn(async move {
            if let Err(e) = save_local_queue_snapshot(&path, &snapshot) {
                tracing::debug!(error = %e, "failed to save local queue snapshot");
            }
        });
    }

    /// Toggle official Deezer cloud queue synchronisation in Settings.
    pub fn toggle_cloud_queue_sync(&mut self, cx: &mut Context<Self>) {
        self.model.settings.cloud_queue_sync = !self.model.settings.cloud_queue_sync;
        self.persist_settings();
        if self.model.settings.cloud_queue_sync {
            self.model.queue_sync.set_status(QueueSyncStatus::Idle);
            self.start_live_ws(cx);
            self.pull_cloud_queue_once(false, cx);
        } else {
            self.stop_live_ws();
            self.model.queue_sync.set_status(QueueSyncStatus::Disabled);
            self.model.queue_sync_conflict_device = None;
            self.model.queue_sync_conflict_track_count = 0;
        }
        cx.notify();
    }

    /// Fetch `me.lastKnownQueueState` (`KmpQsQueueState`) from `pipe.deezer.com/api`.
    pub fn pull_cloud_queue_once(&mut self, force_adopt: bool, cx: &mut Context<Self>) {
        if !self.model.settings.cloud_queue_sync && !force_adopt {
            return;
        }
        if self.model.connect_active_device.is_some() {
            return;
        }
        let Some(backend) = self.pipe_backend.clone() else {
            return;
        };
        if !force_adopt && self.queue_sync_push_inflight.load(Ordering::Acquire) {
            return;
        }
        if self
            .queue_sync_poll_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        if force_adopt {
            self.model.queue_sync.set_status(QueueSyncStatus::Syncing);
            cx.notify();
        }

        let inflight = self.queue_sync_poll_inflight.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { backend.fetch_queue_state().await })
                .await;
            inflight.store(false, Ordering::Release);

            let _ = this.update(cx, |store, cx| match res {
                Ok(Ok(Some(remote))) => {
                    store.handle_remote_queue_snapshot(remote, force_adopt, cx);
                }
                Ok(Ok(None)) => {
                    if force_adopt {
                        store.model.queue_sync.set_status(QueueSyncStatus::Idle);
                        store.model.status_banner =
                            Some("No cloud queue found on your Deezer account yet.".to_string());
                        cx.notify();
                    }
                }
                Ok(Err(err)) => {
                    store.handle_cloud_sync_error(&err, force_adopt);
                    cx.notify();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "cloud queue poll join error");
                }
            });
        })
        .detach();
    }

    fn schedule_cloud_queue_sync(
        &mut self,
        op: CloudSyncOp,
        force_takeover: bool,
        announce_live: bool,
        debounce_ms: u64,
        cx: &mut Context<Self>,
    ) {
        // Always persist local queue snapshot for offline/restart recovery.
        self.persist_local_queue_snapshot();

        if !self.model.settings.cloud_queue_sync || self.model.connect_active_device.is_some() {
            return;
        }
        if self.pipe_backend.is_none() || self.model.queue.is_empty() {
            return;
        }
        // Do not overwrite another device's pending conflict silently unless the user explicitly acts.
        if !force_takeover && op == CloudSyncOp::Patch && self.model.queue_sync.pending_remote().is_some() {
            return;
        }

        // Sticky flags ensure a rapid Patch never downgrades a pending Push or drops takeover/live announce.
        if op == CloudSyncOp::Push {
            self.queue_sync_pending_push = true;
        }
        if force_takeover {
            self.queue_sync_pending_takeover = true;
        }
        if announce_live {
            self.queue_sync_pending_announce = true;
        }

        let seq = self.queue_sync_push_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let seq_ref = self.queue_sync_push_seq.clone();
        cx.spawn(async move |this, cx| {
            if debounce_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(debounce_ms))
                    .await;
            }
            if seq_ref.load(Ordering::Acquire) != seq {
                return;
            }
            let _ = this.update(cx, |store, cx| {
                let effective_op = if store.queue_sync_pending_push {
                    CloudSyncOp::Push
                } else {
                    op
                };
                let effective_takeover = store.queue_sync_pending_takeover || force_takeover;
                let effective_announce = store.queue_sync_pending_announce || announce_live;
                store.queue_sync_pending_push = false;
                store.queue_sync_pending_takeover = false;
                store.queue_sync_pending_announce = false;
                store.execute_cloud_queue_sync(
                    effective_op,
                    effective_takeover,
                    effective_announce,
                    cx,
                );
            });
        })
        .detach();
    }

    fn execute_cloud_queue_sync(
        &mut self,
        op: CloudSyncOp,
        force_takeover: bool,
        announce_live: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.pipe_backend.clone() else {
            return;
        };
        if !self.model.settings.cloud_queue_sync || self.model.connect_active_device.is_some() {
            return;
        }
        let ctx_type = if self.model.flow_active {
            "flow"
        } else {
            "dynamic_page_track"
        };
        let ctx_id = self
            .model
            .queue
            .current()
            .map(|t| t.id.as_str())
            .unwrap_or("0");
        let Some(snapshot) = self.model.queue_sync.snapshot_from_queue(
            &self.model.queue,
            self.model.position_ms,
            ctx_type,
            ctx_id,
        ) else {
            return;
        };

        let fingerprint = snapshot.content_fingerprint();
        let prev_ver = self.model.queue_sync.last_version().map(ToOwned::to_owned);
        self.last_cloud_heartbeat_at = Instant::now();
        self.queue_sync_push_inflight.store(true, Ordering::Release);
        self.model.queue_sync.set_status(QueueSyncStatus::Syncing);
        cx.notify();

        let push_inflight = self.queue_sync_push_inflight.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let mut used_prev = prev_ver.clone();
                    let first = match (op, prev_ver.as_deref()) {
                        (CloudSyncOp::Patch, Some(ver)) => {
                            backend.patch_queue_state(&snapshot, ver).await
                        }
                        _ => {
                            backend
                                .push_queue_state(&snapshot, prev_ver.as_deref())
                                .await
                        }
                    };
                    // When the user explicitly initiates playback/skip/queue edit in `deezrs`
                    // and hits a stale `previousVersion` conflict (or BadRequest on Patch),
                    // retry with a full Push using the server's latest version to take ownership.
                    let outcome = match first {
                        Ok(QueueMutationOutcome::Conflict(remote)) if force_takeover => {
                            tracing::info!(
                                remote_ver = ?remote.version,
                                "cloud queue takeover retry after conflict"
                            );
                            used_prev = remote.version.clone();
                            backend
                                .push_queue_state(&snapshot, remote.version.as_deref())
                                .await
                        }
                        Ok(QueueMutationOutcome::BadRequest) if force_takeover => {
                            tracing::info!("cloud queue fetching latest version after BadRequest");
                            let latest_ver = backend
                                .fetch_queue_state()
                                .await
                                .ok()
                                .flatten()
                                .and_then(|s| s.version);
                            used_prev = latest_ver.clone();
                            let retry = backend
                                .push_queue_state(&snapshot, latest_ver.as_deref())
                                .await;
                            match retry {
                                Ok(QueueMutationOutcome::Conflict(remote)) => {
                                    used_prev = remote.version.clone();
                                    backend
                                        .push_queue_state(&snapshot, remote.version.as_deref())
                                        .await
                                }
                                other => other,
                            }
                        }
                        other => other,
                    };
                    (used_prev, outcome)
                })
                .await;
            push_inflight.store(false, Ordering::Release);

            let _ = this.update(cx, |store, cx| match res {
                Ok((used_prev, Ok(QueueMutationOutcome::Accepted { version, .. }))) => {
                    tracing::info!(
                        op = ?op,
                        version = %version,
                        pos = store.model.queue.current_index().unwrap_or(0),
                        "cloud queue sync accepted"
                    );
                    store
                        .model
                        .queue_sync
                        .record_push_accepted(version.clone(), fingerprint);
                    store.model.queue_sync_conflict_device = None;
                    store.model.queue_sync_conflict_track_count = 0;
                    store.persist_local_queue_snapshot();
                    // Notify all official Deezer clients on `{uid}_{uid}_QueueSynchronizer`
                    // (`QSReliveMessageV1`) so paused Web/Desktop/Mobile clients pull immediately
                    // on every skip, seek, pause, and queue edit!
                    if let Some(ref ws) = store.live_ws {
                        ws.announce_queue_sync(used_prev, version);
                        // Also broadcast `LIMITATION PLAY` on `{uid}_{uid}_STREAM` when
                        // starting/switching playback so actively playing clients pause right away.
                        if announce_live && let Some(cur) = store.model.queue.current() {
                            ws.announce_play(cur.id.clone());
                        }
                    }
                    cx.notify();
                }
                Ok((_, Ok(QueueMutationOutcome::Conflict(remote)))) => {
                    tracing::info!(
                        remote_ver = ?remote.version,
                        remote_pos = remote.position,
                        "cloud queue sync conflict received"
                    );
                    store.handle_remote_queue_snapshot(*remote, false, cx);
                }
                Ok((_, Ok(QueueMutationOutcome::BadRequest))) => {
                    tracing::warn!("cloud queue sync returned isBadRequest");
                    store.model.queue_sync.set_last_version(None);
                    store.model.queue_sync.set_status(QueueSyncStatus::Idle);
                    cx.notify();
                }
                Ok((_, Err(err))) => {
                    store.handle_cloud_sync_error(&err, false);
                    cx.notify();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "cloud queue sync join error");
                }
            });
        })
        .detach();
    }

    fn handle_remote_queue_snapshot(
        &mut self,
        remote: SyncedQueueSnapshot,
        force_adopt: bool,
        cx: &mut Context<Self>,
    ) {
        if force_adopt {
            let fp = remote.content_fingerprint();
            if let Some(ref v) = remote.version {
                self.model.queue_sync.record_push_accepted(v.clone(), fp);
            }
            self.model.queue_sync_conflict_device = None;
            self.model.queue_sync_conflict_track_count = 0;
            let resume = self.model.is_actively_playing();
            self.hydrate_and_apply_remote_queue(remote, resume, cx);
            return;
        }

        match self.model.reconcile_remote_queue(remote) {
            RemoteDecision::Ignore => {}
            RemoteDecision::AutoAdopt {
                snapshot,
                device_name,
                stop_playback,
            } => {
                tracing::info!(
                    device = %device_name,
                    stop_playback,
                    remote_pos = snapshot.position,
                    "auto-adopting remote Deezer cloud queue"
                );
                if stop_playback {
                    // Official Deezer behavior: immediately halt local playback when another
                    // client takes ownership, and mirror the remote queue & cursor.
                    self.play_seq.fetch_add(1, Ordering::AcqRel);
                    self.player.stop();
                    self.model.playback_state = PlaybackState::Stopped;
                    self.model.status_banner = Some(format!(
                        "Playback stopped — synced with {device_name}"
                    ));
                    self.sync_media_controls();
                    self.sync_clock(cx);
                    self.sync_connect_host(true);
                    cx.notify();
                }
                self.hydrate_and_apply_remote_queue(*snapshot, false, cx);
            }
            RemoteDecision::PromptConflict { .. } => {
                cx.notify();
            }
        }
    }

    fn hydrate_and_apply_remote_queue(
        &mut self,
        remote: SyncedQueueSnapshot,
        resume_playback: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ids = remote.all_track_ids();
        if ids.is_empty() {
            return;
        }

        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { client.tracks_by_ids_map(&ids).await })
                .await;

            let _ = this.update(cx, |store, cx| {
                let Ok(Ok(by_id)) = res else {
                    if let Ok(Err(err)) = res {
                        store.handle_cloud_sync_error(&err, resume_playback);
                        cx.notify();
                    }
                    return;
                };

                if let Some(hydrated) = hydrate_snapshot(&remote, &by_id) {
                    let seek_ms = hydrated.progress_ms;
                    if !resume_playback
                        && store.model.playback_state != PlaybackState::Stopped
                    {
                        // Stop any buffered audio so pressing Play streams the newly adopted track.
                        store.play_seq.fetch_add(1, Ordering::AcqRel);
                        store.player.stop();
                        store.model.playback_state = PlaybackState::Stopped;
                    }
                    store.model.apply_hydrated_queue(hydrated);
                    if seek_ms > 1500 {
                        store.pending_resume_seek_ms = Some(seek_ms);
                    } else {
                        store.pending_resume_seek_ms = None;
                    }
                    store.persist_local_queue_snapshot();
                    store.sync_media_controls();
                    store.sync_clock(cx);
                    store.sync_connect_host(true);

                    if resume_playback && let Some(cur) = store.model.queue.current().cloned() {
                        store.start_track_stream(cur, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// User clicked **"Sync now"** (on the conflict banner, Queue overlay, or Settings):
    /// adopts the pending remote queue (switching playback if currently playing) or pulls fresh state.
    pub fn sync_cloud_queue_now(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.model.queue_sync.accept_pending_remote() {
            self.model.queue_sync_conflict_device = None;
            self.model.queue_sync_conflict_track_count = 0;
            let resume = self.model.is_actively_playing();
            self.hydrate_and_apply_remote_queue(remote, resume, cx);
            cx.notify();
        } else {
            self.pull_cloud_queue_once(true, cx);
        }
    }

    /// User clicked **"Take over"** on the conflict banner (or **"Push queue"**):
    /// adopts the remote `version` as `previousVersion` and immediately pushes `deezrs`'s
    /// local queue to `pipe.deezer.com/api` so `deezrs` becomes the active cloud owner.
    pub fn take_over_cloud_queue(&mut self, cx: &mut Context<Self>) {
        self.model.queue_sync.take_over_from_pending();
        self.model.queue_sync_conflict_device = None;
        self.model.queue_sync_conflict_track_count = 0;
        self.execute_cloud_queue_sync(CloudSyncOp::Push, true, true, cx);
    }

    /// Explicitly push the current local queue to Deezer cloud (even without a pending conflict).
    pub fn push_cloud_queue_now(&mut self, cx: &mut Context<Self>) {
        if self.model.queue.is_empty() {
            return;
        }
        if self.model.queue_sync.pending_remote().is_some() {
            self.take_over_cloud_queue(cx);
        } else {
            self.execute_cloud_queue_sync(
                CloudSyncOp::Push,
                true,
                self.model.is_actively_playing(),
                cx,
            );
        }
    }

    /// Dismiss the remote conflict banner without adopting or pushing.
    pub fn dismiss_cloud_queue_conflict(&mut self, cx: &mut Context<Self>) {
        self.model.queue_sync_conflict_device = None;
        self.model.queue_sync_conflict_track_count = 0;
        cx.notify();
    }

    fn handle_cloud_sync_error(&mut self, err: &DeezerError, user_triggered: bool) {
        if err.is_no_network() {
            self.model
                .queue_sync
                .set_status(QueueSyncStatus::Error("Offline".to_string()));
        } else if err.is_arl_expired() {
            self.model
                .queue_sync
                .set_status(QueueSyncStatus::Unavailable("Re-login required".to_string()));
        } else {
            let msg = err.to_string();
            tracing::debug!(error = %msg, "cloud queue sync error");
            self.model
                .queue_sync
                .set_status(QueueSyncStatus::Unavailable(msg.clone()));
            if user_triggered {
                self.model.status_banner = Some(format!("Cloud queue sync: {msg}"));
            }
        }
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

    /// Download every loaded track of a SmartTracklist (server-generated mixes
    /// have no numeric playlist endpoint for `DownloadManager::download_playlist`).
    pub fn download_smart_tracklist(&mut self, tracks: Vec<Track>, cx: &mut Context<Self>) {
        let Some(mgr) = self.downloader.clone() else {
            self.model.status_banner = Some("Login with a paid ARL to download tracks.".into());
            cx.notify();
            return;
        };
        if tracks.is_empty() {
            self.model.status_banner = Some("This SmartTracklist has no tracks to download.".into());
            cx.notify();
            return;
        }
        let out_dir = self.model.settings.download_dir.clone();
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { mgr.download_tracks(tracks, &out_dir, None).await })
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

    // -------------------------------------------------------------------------
    // OpenDeezer Connect (Host & Remote Client)
    // -------------------------------------------------------------------------

    pub fn open_connect_picker(&mut self, cx: &mut Context<Self>) {
        self.model.overlay = match self.model.overlay {
            OverlayState::ConnectPicker => OverlayState::None,
            _ => {
                self.scan_connect_devices(cx);
                OverlayState::ConnectPicker
            }
        };
        cx.notify();
    }

    pub fn scan_connect_devices(&mut self, cx: &mut Context<Self>) {
        self.model.connect_scanning = true;
        self.model.connect_error = None;
        cx.notify();

        let self_port = self
            .model
            .connect_host_addr
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(0);
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move { discover(Duration::from_millis(1600), self_port, &[]).await })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.model.connect_scanning = false;
                match res {
                    Ok(Ok(devs)) => store.model.connect_devices = devs,
                    Ok(Err(e)) => store.model.connect_error = Some(e.to_string()),
                    Err(e) => store.model.connect_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn connect_to_device(&mut self, device: Device, cx: &mut Context<Self>) {
        self.disconnect_remote(cx);

        let token = self.model.settings.connect_token.clone();
        let account_id = self.model.account.user_id.clone();
        let rc = RemoteClient::new(&device.addr, token, account_id);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.remote_sse_cancel = Some(cancel_tx);
        self.remote_client = Some(rc.clone());
        self.model.connect_active_device = Some(device);
        self.model.connect_error = None;
        self.model.overlay = OverlayState::None;
        cx.notify();

        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let status_res = handle.spawn({
                let rc2 = rc.clone();
                async move { rc2.status().await }
            });
            if let Ok(Ok(st)) = status_res.await {
                let _ = this.update(cx, |store, cx| {
                    store.apply_remote_state(st, cx);
                });
            }

            let events_res = handle
                .spawn(async move { rc.events(cancel_rx).await })
                .await;
            let Ok(Ok(mut rx)) = events_res else {
                let _ = this.update(cx, |store, cx| {
                    store.model.connect_error = Some("Failed to subscribe to remote device".into());
                    cx.notify();
                });
                return;
            };

            while let Some(ev) = rx.recv().await {
                let updated = this.update(cx, |store, cx| {
                    if store.model.connect_active_device.is_none() {
                        return;
                    }
                    if let ControlEvent::State(st) = ev {
                        store.apply_remote_state(*st, cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn disconnect_remote(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.remote_sse_cancel.take() {
            let _ = cancel.send(true);
        }
        self.remote_client = None;
        self.model.connect_active_device = None;
        self.model.connect_remote_state = None;
        self.sync_clock(cx);
        cx.notify();
    }

    fn apply_remote_state(&mut self, st: ControlState, cx: &mut Context<Self>) {
        self.model.volume = (st.volume as f32).clamp(0.0, 1.0);
        self.model.connect_remote_state = Some(st);
        self.sync_clock(cx);
        cx.notify();
    }

    fn dispatch_remote_cmd<F>(&self, cx: &mut Context<Self>, fut: F)
    where
        F: std::future::Future<Output = deezer_connect::Result<ControlState>> + Send + 'static,
    {
        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle.spawn(fut).await;
            let _ = this.update(cx, |store, cx| {
                match res {
                    Ok(Ok(st)) => store.apply_remote_state(st, cx),
                    Ok(Err(e)) => {
                        store.model.connect_error = Some(e.to_string());
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn toggle_connect_host(&mut self, cx: &mut Context<Self>) {
        if self.model.connect_host_running {
            self.stop_connect_host(cx);
        } else {
            self.start_connect_host(cx);
        }
    }

    pub fn set_connect_auth_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.model.settings.connect_auth_mode = mode.to_string();
        self.persist_settings();
        if self.model.connect_host_running {
            self.start_connect_host(cx);
        } else {
            cx.notify();
        }
    }

    pub fn start_connect_host(&mut self, cx: &mut Context<Self>) {
        self.sync_connect_host(false);
        self.model.settings.connect_host_enabled = true;
        self.persist_settings();

        let auth_mode = self.model.settings.connect_auth_mode.clone();
        let port = if self.model.settings.connect_port == 0 {
            7654
        } else {
            self.model.settings.connect_port
        };
        let (addr, token, same_account_only, web_remote) = match auth_mode.as_str() {
            "none" | "localhost" => (format!("127.0.0.1:{port}"), String::new(), false, false),
            "token" => {
                let tok = if self.model.settings.connect_token.is_empty() {
                    let generated = format!("dz-{:016x}", std::process::id() as u64 ^ 0x5a5a_1234);
                    self.model.settings.connect_token = generated.clone();
                    self.persist_settings();
                    generated
                } else {
                    self.model.settings.connect_token.clone()
                };
                (format!("0.0.0.0:{port}"), tok, false, false)
            }
            "session" => (format!("0.0.0.0:{port}"), String::new(), false, true),
            _ => (format!("0.0.0.0:{port}"), String::new(), true, false),
        };

        let status_snap = Arc::clone(&self.connect_status_snap);
        let acct_snap = Arc::clone(&self.connect_account_snap);
        let eq_snap = Arc::clone(&self.connect_eq_snap);
        let tx = self.connect_cmd_tx.clone();
        let cmds = build_connect_commands(tx.clone());
        let eq_bridge = build_connect_eq_bridge(eq_snap, tx);
        let dz = self.client.clone();
        let host_arc = Arc::clone(&self.connect_host);
        let srv_arc = Arc::clone(&self.connect_server);
        let fallback_name = if self.model.account.name.is_empty() {
            "deezrs".to_string()
        } else {
            self.model.account.name.clone()
        };

        let mut host = ConnectHost::new(
            HostConfig {
                control: ControlConfig {
                    addr,
                    token,
                    same_account_only,
                    web_remote,
                },
                name: fallback_name,
                client: "deezrs".to_string(),
                device: "deezrs Desktop".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Arc::new(move || status_snap.read().expect("status snap").clone()),
            Some(Arc::new(move || acct_snap.read().expect("acct snap").clone())),
            cmds,
            Some(eq_bridge),
            dz,
        );

        let pairing_code = if web_remote {
            Some(host.server().enable_pairing())
        } else {
            None
        };
        let srv_handle = Arc::clone(host.server());

        let handle = self.tokio.clone();
        cx.spawn(async move |this, cx| {
            let res = handle
                .spawn(async move {
                    let mut g = host_arc.lock().await;
                    if let Some(mut old) = g.take() {
                        old.close().await;
                    }
                    let start_res = host.start().await;
                    let bound = host.addr();
                    match start_res {
                        Ok(()) | Err(deezer_connect::ConnectError::AdvertisePartial { .. }) => {
                            *srv_arc.write().expect("srv") = Some(srv_handle);
                            *g = Some(host);
                            Ok::<_, deezer_connect::ConnectError>(bound)
                        }
                        Err(e) => {
                            host.close().await;
                            Err(e)
                        }
                    }
                })
                .await;

            let _ = this.update(cx, |store, cx| {
                match res {
                    Ok(Ok(bound)) => {
                        store.model.connect_host_running = true;
                        store.model.connect_host_addr = bound;
                        store.model.connect_pairing_code = pairing_code;
                        store.model.connect_error = None;
                    }
                    Ok(Err(e)) => {
                        store.model.connect_host_running = false;
                        store.model.connect_error = Some(e.to_string());
                    }
                    Err(e) => {
                        store.model.connect_host_running = false;
                        store.model.connect_error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn stop_connect_host(&mut self, cx: &mut Context<Self>) {
        self.model.settings.connect_host_enabled = false;
        self.persist_settings();
        self.model.connect_host_running = false;
        self.model.connect_host_addr.clear();
        self.model.connect_pairing_code = None;
        *self.connect_server.write().expect("srv") = None;
        cx.notify();

        let host_arc = Arc::clone(&self.connect_host);
        let handle = self.tokio.clone();
        cx.spawn(async move |_, _| {
            let _ = handle
                .spawn(async move {
                    if let Some(mut h) = host_arc.lock().await.take() {
                        h.close().await;
                    }
                })
                .await;
        })
        .detach();
    }

    pub fn regenerate_pairing_code(&mut self, cx: &mut Context<Self>) {
        let code = self
            .connect_server
            .read()
            .expect("srv")
            .as_ref()
            .map(|srv| srv.enable_pairing());
        if let Some(c) = code {
            self.model.connect_pairing_code = Some(c);
            cx.notify();
        }
    }

    fn handle_inbound_connect_cmd(&mut self, cmd: InboundConnectCmd, cx: &mut Context<Self>) {
        match cmd {
            InboundConnectCmd::PlayPause => self.toggle_play_pause(cx),
            InboundConnectCmd::Next => self.next_track(cx),
            InboundConnectCmd::Prev => self.prev_track(cx),
            InboundConnectCmd::Stop => self.stop(cx),
            InboundConnectCmd::Restart => self.seek_ms(0, cx),
            InboundConnectCmd::CycleRepeat => self.cycle_repeat(cx),
            InboundConnectCmd::SetRepeat(mode) => {
                self.model.queue.set_repeat(repeat_mode_from_wire(&mode));
                self.model.settings.repeat_mode = self.model.queue.repeat();
                self.persist_settings();
                self.preload_next_track(cx);
                self.sync_connect_host(true);
                cx.notify();
            }
            InboundConnectCmd::ToggleShuffle => self.toggle_shuffle(cx),
            InboundConnectCmd::SetShuffle(on) => {
                if self.model.queue.is_shuffled() != on {
                    self.toggle_shuffle(cx);
                }
            }
            InboundConnectCmd::Seek(ms) => self.seek_ms(ms.max(0) as u64, cx),
            InboundConnectCmd::SetVolume(v) => self.set_volume(v as f32, cx),
            InboundConnectCmd::PlayTrack(id) => self.play_track_id(id, cx),
            InboundConnectCmd::PlayPlaylist(id) => self.play_playlist_id(id, String::new(), cx),
            InboundConnectCmd::PlayAlbum(id) => self.play_album_id(id, String::new(), cx),
            InboundConnectCmd::PlayMixTrack(id) => {
                self.start_track_mix(id, "Connect".to_string(), cx);
            }
            InboundConnectCmd::PlayMixArtist(id) => {
                self.start_artist_mix(id, "Connect".to_string(), cx);
            }
            InboundConnectCmd::QueueAdd { id, next } => {
                if let Some(client) = self.client.clone() {
                    let handle = self.tokio.clone();
                    cx.spawn(async move |this, cx| {
                        let res = handle
                            .spawn(async move { client.track(&id).await })
                            .await;
                        let _ = this.update(cx, |store, cx| {
                            if let Ok(Ok(t)) = res {
                                if next {
                                    store.add_next_in_queue(t, cx);
                                } else {
                                    store.append_to_queue(t, cx);
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            InboundConnectCmd::QueueJump(idx) => self.jump_queue(idx, cx),
            InboundConnectCmd::QueueRemove(idx) => self.remove_queue_index(idx, cx),
            InboundConnectCmd::QueueMove { from, to } => self.move_queue_item(from, to, cx),
            InboundConnectCmd::SetSleep {
                minutes,
                end_of_track,
            } => {
                self.set_sleep_timer(Some(u64::from(minutes)), end_of_track, cx);
            }
            InboundConnectCmd::CancelSleep => self.set_sleep_timer(None, false, cx),
            InboundConnectCmd::SetEqEnabled(on) => self.set_eq_enabled(on, cx),
            InboundConnectCmd::SetEqMono(on) => self.set_mono_downmix(on, cx),
            InboundConnectCmd::SetEqPreamp(db) => {
                self.player.set_eq_preamp(db);
                self.model.eq_config = self.player.eq_config();
                self.model.settings.eq_preamp_db = db;
                self.persist_settings();
                self.sync_connect_host(true);
                cx.notify();
            }
            InboundConnectCmd::SetEqPreset(name) => {
                if let Ok(preset) = EqPreset::parse(&name) {
                    self.set_eq_preset(preset, cx);
                }
            }
            InboundConnectCmd::SetEqBand { band, db } => self.set_eq_band(band, db, cx),
        }
    }
}

fn build_control_state(model: &AppModel) -> ControlState {
    let state = match model.playback_state {
        PlaybackState::Playing => "playing",
        PlaybackState::Paused => "paused",
        PlaybackState::Stopped => "stopped",
        PlaybackState::Loading => "loading",
        PlaybackState::Errored => "error",
    };
    let repeat = match model.queue.repeat() {
        RepeatMode::Off => "off",
        RepeatMode::All => "all",
        RepeatMode::One => "one",
    };
    ControlState {
        state: state.to_string(),
        track: model.queue.current().map(ControlTrack::from),
        position_ms: model.position_ms as i64,
        duration_ms: model.duration_ms as i64,
        volume: f64::from(model.volume),
        repeat: repeat.to_string(),
        shuffle: model.queue.is_shuffled(),
        format: model
            .current_format
            .as_ref()
            .map(quality_badge_label)
            .unwrap_or_default()
            .to_string(),
        queue: model
            .queue
            .ordered_tracks()
            .into_iter()
            .map(ControlTrack::from)
            .collect(),
        sleep_active: model.sleep_timer_label.is_some(),
        sleep_end_of_track: model.sleep_timer_label.as_deref() == Some("End of track"),
        sleep_remaining_ms: 0,
    }
}

fn build_eq_state(cfg: &EqConfig) -> EqState {
    EqState {
        enabled: cfg.enabled,
        mono: cfg.mono,
        preamp_db: cfg.preamp_db,
        gains_db: cfg.gains_db.to_vec(),
        preset: cfg.preset.as_str().to_string(),
        bands: EQ_FREQS.to_vec(),
        presets: EqPreset::ALL_NAMES
            .iter()
            .map(|p| (*p).to_string())
            .collect(),
    }
}

fn playback_state_from_wire(s: &str) -> PlaybackState {
    match s {
        "playing" => PlaybackState::Playing,
        "paused" => PlaybackState::Paused,
        "loading" => PlaybackState::Loading,
        "error" => PlaybackState::Errored,
        _ => PlaybackState::Stopped,
    }
}

fn repeat_mode_from_wire(s: &str) -> RepeatMode {
    match s {
        "all" => RepeatMode::All,
        "one" => RepeatMode::One,
        _ => RepeatMode::Off,
    }
}

fn build_connect_commands(tx: mpsc::UnboundedSender<InboundConnectCmd>) -> ControlCommands {
    let t1 = tx.clone();
    let t2 = tx.clone();
    let t3 = tx.clone();
    let t4 = tx.clone();
    let t5 = tx.clone();
    let t6 = tx.clone();
    let t7 = tx.clone();
    let t8 = tx.clone();
    let t9 = tx.clone();
    let t10 = tx.clone();
    let t11 = tx.clone();
    let t12 = tx.clone();
    let t13 = tx.clone();
    let t14 = tx.clone();
    let t15 = tx.clone();
    let t16 = tx.clone();
    let t17 = tx.clone();
    let t18 = tx.clone();
    let t19 = tx.clone();
    let t20 = tx.clone();
    let t21 = tx.clone();
    let t22 = tx;
    ControlCommands {
        play_pause: Some(Arc::new(move || {
            let _ = t1.send(InboundConnectCmd::PlayPause);
        })),
        next: Some(Arc::new(move || {
            let _ = t2.send(InboundConnectCmd::Next);
        })),
        prev: Some(Arc::new(move || {
            let _ = t3.send(InboundConnectCmd::Prev);
        })),
        stop: Some(Arc::new(move || {
            let _ = t4.send(InboundConnectCmd::Stop);
        })),
        restart: Some(Arc::new(move || {
            let _ = t5.send(InboundConnectCmd::Restart);
        })),
        cycle_repeat: Some(Arc::new(move || {
            let _ = t6.send(InboundConnectCmd::CycleRepeat);
        })),
        set_repeat: Some(Arc::new(move |m| {
            let _ = t7.send(InboundConnectCmd::SetRepeat(m.to_string()));
        })),
        toggle_shuffle: Some(Arc::new(move || {
            let _ = t8.send(InboundConnectCmd::ToggleShuffle);
        })),
        set_shuffle: Some(Arc::new(move |on| {
            let _ = t9.send(InboundConnectCmd::SetShuffle(on));
        })),
        seek: Some(Arc::new(move |ms| {
            let _ = t10.send(InboundConnectCmd::Seek(ms));
        })),
        set_volume: Some(Arc::new(move |v| {
            let _ = t11.send(InboundConnectCmd::SetVolume(v));
        })),
        play_track: Some(Arc::new(move |id| {
            let _ = t12.send(InboundConnectCmd::PlayTrack(id.to_string()));
        })),
        play_playlist: Some(Arc::new(move |id| {
            let _ = t13.send(InboundConnectCmd::PlayPlaylist(id.to_string()));
        })),
        play_album: Some(Arc::new(move |id| {
            let _ = t14.send(InboundConnectCmd::PlayAlbum(id.to_string()));
            Ok(())
        })),
        play_mix_track: Some(Arc::new(move |id| {
            let _ = t15.send(InboundConnectCmd::PlayMixTrack(id.to_string()));
            Ok(())
        })),
        play_mix_artist: Some(Arc::new(move |id| {
            let _ = t16.send(InboundConnectCmd::PlayMixArtist(id.to_string()));
            Ok(())
        })),
        queue_add: Some(Arc::new(move |id, next| {
            let _ = t17.send(InboundConnectCmd::QueueAdd {
                id: id.to_string(),
                next,
            });
            Ok(())
        })),
        queue_jump: Some(Arc::new(move |idx| {
            let _ = t18.send(InboundConnectCmd::QueueJump(idx));
            Ok(())
        })),
        queue_remove: Some(Arc::new(move |idx| {
            let _ = t19.send(InboundConnectCmd::QueueRemove(idx));
            Ok(())
        })),
        queue_move: Some(Arc::new(move |from, to| {
            let _ = t20.send(InboundConnectCmd::QueueMove { from, to });
            Ok(())
        })),
        set_sleep_timer: Some(Arc::new(move |minutes, end_of_track| {
            let _ = t21.send(InboundConnectCmd::SetSleep {
                minutes,
                end_of_track,
            });
        })),
        cancel_sleep_timer: Some(Arc::new(move || {
            let _ = t22.send(InboundConnectCmd::CancelSleep);
        })),
        ..Default::default()
    }
}

fn build_connect_eq_bridge(
    eq_snap: Arc<RwLock<EqState>>,
    tx: mpsc::UnboundedSender<InboundConnectCmd>,
) -> EqBridge {
    let t1 = tx.clone();
    let t2 = tx.clone();
    let t3 = tx.clone();
    let t4 = tx.clone();
    let t5 = tx;
    EqBridge {
        state: Some(Arc::new(move || eq_snap.read().expect("eq snap").clone())),
        set_enabled: Some(Arc::new(move |on| {
            let _ = t1.send(InboundConnectCmd::SetEqEnabled(on));
        })),
        set_mono: Some(Arc::new(move |on| {
            let _ = t2.send(InboundConnectCmd::SetEqMono(on));
        })),
        set_preamp: Some(Arc::new(move |db| {
            let _ = t3.send(InboundConnectCmd::SetEqPreamp(db));
        })),
        set_preset: Some(Arc::new(move |name| {
            let _ = t4.send(InboundConnectCmd::SetEqPreset(name.to_string()));
            Ok(())
        })),
        set_band: Some(Arc::new(move |band, db| {
            let _ = t5.send(InboundConnectCmd::SetEqBand { band, db });
            Ok(())
        })),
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
