//! Pure-Rust core engine for OpenDeezer (`deezrs`).
//!
//! Zero UI and zero OS-specific dependencies — all filesystem paths are supplied
//! explicitly by callers so desktop and future mobile hosts share this crate untouched.

pub mod cache;
pub mod client;
pub mod crypto;
pub mod downloader;
pub mod error;
pub mod models;
pub mod queue;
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
pub use models::{
    Account, Album, Artist, ArtistInfo, ArtistPage, AudioQuality, Chart, DownloadQuality, Episode,
    FileSizes, LyricLine, Lyrics, MediaFormat, Playlist, Podcast, PrepareStreamOptions, Profile,
    SearchResults, StreamPlan, Track, build_format_chain, cover_url_from_md5,
    picture_url_from_md5, replay_gain_string,
};
pub use queue::{PlayQueue, RepeatMode};
pub use tagger::{
    RetagFields, RetagResult, TagChange, TagOptions, read_isrc, refresh_tags_merge, tag_audio_file,
};
pub use templates::{TemplateOptions, render_track_path, sanitize_component, truncate_utf8_safe};
