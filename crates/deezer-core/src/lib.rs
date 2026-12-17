//! Pure-Rust core engine for OpenDeezer (`deezrs`).
//!
//! Zero UI and zero OS-specific dependencies — all filesystem paths are supplied
//! explicitly by callers so desktop and future mobile hosts share this crate untouched.

pub mod cache;
pub mod client;
pub mod crypto;
pub mod downloader;
pub mod error;
pub mod explore;
pub mod library_sync;
pub mod live_ws;
pub mod models;
pub mod pipe;
pub mod queue;
pub mod queue_sync;
pub mod tagger;
pub mod templates;

pub use cache::{CacheWriter, MediaCache, StreamMeta};
pub use client::{DeezerClient, DeezerEndpoints};
pub use crypto::{CHUNK_SIZE, STRIPE_IV, STRIPE_SECRET, StripeDecryptor, blowfish_key, decrypt_track, encrypt_track};
pub use downloader::{
    CancellationToken, DownloadConfig, DownloadEvent, DownloadManager, DownloadOutcome,
    OverwriteMode, download_stream_to_file,
};
pub use error::{DeezerError, Result};
pub use library_sync::{
    LibraryDiff, LibrarySnapshot, LibrarySyncStatus, diff_library, validate_reorder_permutation,
};
pub use live_ws::{
    LiveEvent, LiveWsHandle, build_queue_sync_frame, build_queue_sync_subscribe_frame,
    build_stream_play_frame, build_subscribe_frame, parse_queue_sync_frame, parse_stream_frame,
    queue_sync_channel_name, stream_channel_name,
};
pub use models::{
    Account, Album, Artist, ArtistInfo, ArtistPage, AudioQuality, Chart, DownloadQuality, Episode,
    ExploreChannelTile, ExploreItem, ExploreLayout, ExplorePage, ExploreSection, FileSizes,
    HomeFeedItem, HomeSection, LyricLine, Lyrics, MediaFormat, PlayContext, Playlist,
    PlaylistStatus, Podcast, PrepareStreamOptions, Profile, RecentlyPlayedItem, SearchResults,
    SmartTracklist, StreamPlan, Track, build_format_chain, cover_url_from_md5,
    picture_url_from_md5, replay_gain_string,
};
pub use pipe::{
    DeezerPipeQueueBackend, QUERY_HOME_DYNAMIC_PAGE, QUERY_HOME_FALLBACK, QUERY_RECENTLY_PLAYED,
    QUERY_RECOMMENDED_HOT_TRACKS, QUERY_SMART_TRACKLIST_TRACKS,
};
pub use queue::{PlayQueue, RepeatMode};
pub use queue_sync::{
    CloudQueueBackend, HydratedQueue, MAX_CLOUD_QUEUE_ITEMS, PersistedQueueFile,
    QueueMutationOutcome, QueueSyncEngine, QueueSyncStatus, RemoteDecision, SyncedQueueItem,
    SyncedQueueSnapshot, format_remote_device_name, hydrate_snapshot, load_local_queue_snapshot,
    new_uuid_v4, now_rfc3339_utc, save_local_queue_snapshot,
};
pub use tagger::{
    RetagFields, RetagResult, TagChange, TagOptions, read_isrc, refresh_tags_merge, tag_audio_file,
};
pub use templates::{TemplateOptions, render_track_path, sanitize_component, truncate_utf8_safe};
