//! Deemix-style local high-res `.mp3` (`MP3_320` default) & FLAC offline downloader.
//!
//! Features:
//! - Defaults to [`DownloadQuality::Mp3_320`] (320 kbps `.mp3`), also supporting
//!   `MP3_128`, `FLAC` (16-bit), and `FLAC_24` (24-bit/up to 192 kHz).
//! - Configurable `bitrate_fallback` (default `true`: `MP3_320 -> MP3_128`; if
//!   `false`, returns [`DeezerError::PreferredBitrateNotFound`]) and `isrc_fallback`.
//! - Refuses 30-second previews ([`DeezerError::PreviewOnly`]) and requires a paid
//!   account ([`DeezerError::PremiumRequired`]).
//! - Resilient HTTP `Range` + `If-Range` resume (up to 3 attempts, 64 KiB progress
//!   reset), CDN URL refresh on `403`/`410`, and `Content-Length` verification.
//! - Atomic `.part` temp write -> pure-Rust `lofty` tagging -> atomic rename.
//! - Merge-safe [`OverwriteMode::RefreshTags`] retagger mode, `.lrc`/`.txt` lyrics
//!   and `cover.jpg`/`.m3u8` exports, ISRC-based duplicate skipping, and bounded
//!   concurrent [`DownloadManager`] with progress events & cancellation.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, USER_AGENT};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, broadcast, watch};
use tracing::warn;

use crate::client::{DEFAULT_USER_AGENT, DeezerClient};
use crate::crypto::StripeDecryptor;
use crate::error::{DeezerError, Result};
use crate::models::{
    DownloadQuality, MediaFormat, PrepareStreamOptions, StreamPlan, Track, upgrade_artwork_url,
};
use crate::tagger::{
    RetagFields, TagOptions, read_isrc, refresh_tags_merge, tag_audio_file, write_cover_sidecar,
    write_lyrics_sidecars, write_m3u8_playlist,
};
use crate::templates::{TemplateOptions, render_track_path};

const MAX_RESUME_ATTEMPTS: usize = 3;
const MAX_REFRESH_ATTEMPTS: usize = 2;
const RESUME_BACKOFF_MS: u64 = 300;
const MIN_RESUME_PROGRESS: u64 = 64 * 1024;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);
static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

/// Lightweight cooperative cancellation token built on `tokio::sync::watch`.
#[derive(Clone, Debug)]
pub struct CancellationToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    /// Signal cancellation to all clones of this token.
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolves immediately if already cancelled, or waits until cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

/// Behavior when a target audio file already exists on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OverwriteMode {
    /// Leave existing files untouched and report as skipped.
    #[default]
    Skip,
    /// Re-download audio and atomically overwrite the existing file.
    Overwrite,
    /// Do not re-download audio; merge-update selected metadata tags in place.
    RefreshTags,
}

/// Full configuration for Deemix-style local offline downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadConfig {
    /// Preferred download quality (defaults to [`DownloadQuality::Mp3_320`]).
    pub quality: DownloadQuality,
    /// Allow bitrate downgrade (default `true`: `MP3_320 -> MP3_128`).
    /// When `false`, fails with [`DeezerError::PreferredBitrateNotFound`].
    pub bitrate_fallback: bool,
    /// Try alternate release via `/track/isrc:{isrc}` when requested track lacks full media.
    pub isrc_fallback: bool,
    /// Maximum concurrent track downloads (default `3`).
    pub concurrency: usize,
    /// Existing-file handling (`Skip`, `Overwrite`, or merge-safe `RefreshTags`).
    pub overwrite: OverwriteMode,
    /// Skip downloading a track if another audio file in `output_dir` already carries its ISRC.
    pub skip_duplicate_isrc: bool,
    /// Folder & filename templates.
    pub templates: TemplateOptions,
    /// Metadata tagger options.
    pub tags: TagOptions,
    /// Field mask used when `overwrite == OverwriteMode::RefreshTags`.
    pub retag_fields: RetagFields,
    /// Target cover art square resolution (e.g. `500`, `1000`, `1200`).
    pub cover_size: u32,
    /// Write a folder cover file (e.g. `cover.jpg`) alongside downloaded tracks.
    pub save_folder_cover: bool,
    /// Filename for the folder cover image (default `"cover.jpg"`).
    pub folder_cover_name: String,
    /// Export synced `.lrc` lyrics sidecars next to downloaded tracks.
    pub save_lrc_lyrics: bool,
    /// Export plain `.txt` lyrics sidecars next to downloaded tracks.
    pub save_txt_lyrics: bool,
    /// Prefer synced lyrics when exporting sidecars.
    pub prefer_synced_lyrics: bool,
    /// Create an `.m3u8` playlist file when downloading playlists.
    pub create_m3u8: bool,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            quality: DownloadQuality::Mp3_320,
            bitrate_fallback: true,
            isrc_fallback: true,
            concurrency: 3,
            overwrite: OverwriteMode::Skip,
            skip_duplicate_isrc: false,
            templates: TemplateOptions::default(),
            tags: TagOptions::default(),
            retag_fields: RetagFields::default(),
            cover_size: 1000,
            save_folder_cover: false,
            folder_cover_name: "cover.jpg".to_string(),
            save_lrc_lyrics: false,
            save_txt_lyrics: false,
            prefer_synced_lyrics: true,
            create_m3u8: false,
        }
    }
}

/// Live progress & lifecycle events emitted by [`DownloadManager`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DownloadEvent {
    Pending {
        job_id: u64,
        track_id: String,
        title: String,
    },
    Downloading {
        job_id: u64,
        track_id: String,
        bytes: u64,
        total: Option<u64>,
        speed_bps: u64,
    },
    Decrypting {
        job_id: u64,
        track_id: String,
    },
    Tagging {
        job_id: u64,
        track_id: String,
    },
    Completed {
        job_id: u64,
        track_id: String,
        path: PathBuf,
        actual_format: MediaFormat,
        substituted: bool,
        skipped: bool,
    },
    Failed {
        job_id: u64,
        track_id: String,
        error: String,
    },
}

/// Summary returned for each completed track download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOutcome {
    pub track_id: String,
    pub path: PathBuf,
    pub actual_format: MediaFormat,
    pub substituted: bool,
    pub skipped: bool,
    pub tags_refreshed: bool,
}

/// Optional async callback to refresh an expired CDN URL on `403`/`410`.
pub type PlanRefreshFn =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<StreamPlan>> + Send>> + Send + Sync>;

/// Optional byte-progress callback `(bytes_received, total_bytes, speed_bps)`.
pub type ProgressCallback = Box<dyn FnMut(u64, Option<u64>, u64) + Send>;

/// Download and decrypt `plan` into `dest_path` using resilient HTTP `Range` +
/// `If-Range` resume, CDN URL refresh on `403`/`410`, and `Content-Length`
/// verification.
///
/// Writes to `dest_path` directly (callers normally pass a unique `.part` path
/// and atomically rename on success).
pub async fn download_stream_to_file(
    http: &reqwest::Client,
    plan: &StreamPlan,
    dest_path: &Path,
    token: &CancellationToken,
    mut refresh_fn: Option<PlanRefreshFn>,
    mut on_progress: Option<ProgressCallback>,
) -> Result<u64> {
    if plan.cdn_url.is_empty() {
        return Err(DeezerError::InvalidInput("download: empty CDN URL".into()));
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dest_path)?;

    let mut decryptor = if plan.encrypted {
        Some(StripeDecryptor::new(&plan.track_id)?)
    } else {
        None
    };

    let mut url = plan.cdn_url.clone();
    let mut consumed: u64 = 0;
    let mut attempts: usize = 0;
    let mut refreshes: usize = 0;
    let mut validator: Option<String> = None;
    let mut validator_captured = false;
    let mut declared_total: Option<u64> = None;
    let mut plain_buf = Vec::with_capacity(64 * 1024);
    let started = Instant::now();

    loop {
        if token.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }

        let start_offset = consumed;
        let mut req = http.get(&url).header(USER_AGENT, DEFAULT_USER_AGENT);
        if consumed > 0 {
            req = req.header(RANGE, format!("bytes={consumed}-"));
            if let Some(ref val) = validator {
                req = req.header(IF_RANGE, val);
            }
        }

        let resp_res = tokio::select! {
            _ = token.cancelled() => return Err(DeezerError::Cancelled),
            res = req.send() => res,
        };

        let resp = match resp_res {
            Ok(r) => r,
            Err(e) => {
                attempts += 1;
                if attempts > MAX_RESUME_ATTEMPTS {
                    return Err(DeezerError::from_reqwest(e));
                }
                backoff_cancellable(token, attempts).await?;
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
            if refreshes < MAX_REFRESH_ATTEMPTS
                && let Some(ref mut rf) = refresh_fn
            {
                refreshes += 1;
                if let Ok(new_plan) = rf().await
                    && !new_plan.cdn_url.is_empty()
                    && new_plan.track_id == plan.track_id
                    && new_plan.format == plan.format
                    && new_plan.encrypted == plan.encrypted
                    && new_plan.preview == plan.preview
                {
                    url = new_plan.cdn_url;
                    continue;
                }
            }
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("CDN returned HTTP {}", status.as_u16()),
            });
        }

        if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("CDN returned HTTP {}", status.as_u16()),
            });
        }

        // Verify 206 Content-Range start matches our resume offset.
        if status == StatusCode::PARTIAL_CONTENT && consumed > 0 {
            match parse_content_range_start(&resp) {
                Some(start) if start == consumed => {}
                other => {
                    attempts += 1;
                    if attempts > MAX_RESUME_ATTEMPTS {
                        return Err(DeezerError::Http {
                            status: 206,
                            detail: format!(
                                "CDN resume at {consumed} answered Content-Range start {other:?}"
                            ),
                        });
                    }
                    backoff_cancellable(token, attempts).await?;
                    continue;
                }
            }
        }

        if let Some(total) = parse_total_length(&resp) {
            declared_total = Some(total);
        }

        if !validator_captured {
            validator = extract_validator(&resp);
            validator_captured = true;
        }

        // If server ignored our Range header and replied 200 OK, verify validator
        // and skip already-consumed prefix bytes.
        let mut skip_bytes: u64 = 0;
        if consumed > 0 && status == StatusCode::OK {
            if let Some(ref expected) = validator {
                let current = extract_validator(&resp);
                if current.as_deref() != Some(expected.as_str()) {
                    return Err(DeezerError::Http {
                        status: 200,
                        detail: "stream entity changed during resume (validator mismatch)"
                            .to_string(),
                    });
                }
            }
            skip_bytes = consumed;
        }

        let mut stream = resp.bytes_stream();
        let mut stream_err: Option<DeezerError> = None;

        loop {
            let next_item = tokio::select! {
                _ = token.cancelled() => return Err(DeezerError::Cancelled),
                item = stream.next() => item,
            };

            match next_item {
                Some(Ok(chunk)) => {
                    let mut slice = chunk.as_ref();
                    if skip_bytes > 0 {
                        let drop_n = skip_bytes.min(slice.len() as u64) as usize;
                        slice = &slice[drop_n..];
                        skip_bytes -= drop_n as u64;
                    }
                    if slice.is_empty() {
                        continue;
                    }
                    if let Some(ref mut dec) = decryptor {
                        plain_buf.clear();
                        dec.feed(slice, &mut plain_buf);
                        if !plain_buf.is_empty() {
                            file.write_all(&plain_buf)?;
                        }
                        consumed = dec.consumed_bytes();
                    } else {
                        file.write_all(slice)?;
                        consumed += slice.len() as u64;
                    }

                    if let Some(ref mut cb) = on_progress {
                        let elapsed = started.elapsed().as_secs_f64().max(0.001);
                        let speed_bps = (consumed as f64 / elapsed) as u64;
                        cb(consumed, declared_total, speed_bps);
                    }
                }
                Some(Err(e)) => {
                    stream_err = Some(DeezerError::from_reqwest(e));
                    break;
                }
                None => {
                    // Clean EOF from HTTP body stream.
                    break;
                }
            }
        }

        if let Some(err) = stream_err {
            if token.is_cancelled() {
                return Err(DeezerError::Cancelled);
            }
            // Mid-body drop: reset retry budget when meaningful progress was made.
            if consumed.saturating_sub(start_offset) >= MIN_RESUME_PROGRESS {
                attempts = 0;
            }
            attempts += 1;
            if attempts > MAX_RESUME_ATTEMPTS {
                return Err(err);
            }
            backoff_cancellable(token, attempts).await?;
            continue;
        }

        // Clean EOF reached on HTTP stream: check against declared Content-Length.
        if let Some(total) = declared_total
            && consumed < total
        {
            // Short EOF: if server closed early under Content-Length without raising a
            // transport error, treat as a short file (mirrors OpenDeezer download.go).
            return Err(DeezerError::ShortFile {
                got: consumed,
                declared: total,
            });
        }

        // Flush trailing partial decryptor chunk (<2048 bytes, unencrypted).
        if let Some(ref mut dec) = decryptor {
            plain_buf.clear();
            dec.finish(&mut plain_buf);
            if !plain_buf.is_empty() {
                file.write_all(&plain_buf)?;
            }
        }
        file.flush()?;
        return Ok(consumed);
    }
}

/// Bounded concurrent Deemix-style offline download manager.
pub struct DownloadManager {
    client: Arc<DeezerClient>,
    config: DownloadConfig,
    events: broadcast::Sender<DownloadEvent>,
    semaphore: Arc<Semaphore>,
    cancel_token: CancellationToken,
}

impl DownloadManager {
    /// Create a new manager with bounded concurrency (`config.concurrency`, min 1).
    pub fn new(client: Arc<DeezerClient>, config: DownloadConfig) -> Self {
        let concurrency = config.concurrency.max(1);
        let (events, _) = broadcast::channel(512);
        Self {
            client,
            config,
            events,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            cancel_token: CancellationToken::new(),
        }
    }

    pub fn config(&self) -> &DownloadConfig {
        &self.config
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DownloadEvent> {
        self.events.subscribe()
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }

    pub fn cancel_all(&self) {
        self.cancel_token.cancel();
    }

    /// Download a single track by ID into `output_dir`.
    pub async fn download_track_by_id(
        &self,
        track_id: &str,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<DownloadOutcome> {
        self.ensure_paid_session()?;
        let track = self.client.track(track_id).await?;
        self.download_track(&track, output_dir, token).await
    }

    /// Download a single `Track` into `output_dir` (acquires a concurrency permit).
    pub async fn download_track(
        &self,
        track: &Track,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<DownloadOutcome> {
        self.ensure_paid_session()?;
        let tok = token.unwrap_or_else(|| self.cancel_token.clone());
        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }

        let job_id = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
        let _ = self.events.send(DownloadEvent::Pending {
            job_id,
            track_id: track.id.clone(),
            title: track.name.clone(),
        });

        let permit = tokio::select! {
            _ = tok.cancelled() => return Err(DeezerError::Cancelled),
            p = self.semaphore.clone().acquire_owned() => {
                p.map_err(|_| DeezerError::Cancelled)?
            }
        };

        let existing_isrcs = if self.config.skip_duplicate_isrc {
            scan_dir_isrcs(output_dir)
        } else {
            HashSet::new()
        };

        let res = self
            .download_track_inner(job_id, track, output_dir, &tok, &existing_isrcs)
            .await;
        drop(permit);

        if let Err(ref e) = res {
            let _ = self.events.send(DownloadEvent::Failed {
                job_id,
                track_id: track.id.clone(),
                error: e.to_string(),
            });
        }
        res
    }

    /// Download a batch of tracks concurrently (bounded by `config.concurrency`).
    pub async fn download_tracks(
        &self,
        tracks: Vec<Track>,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<Vec<DownloadOutcome>> {
        self.ensure_paid_session()?;
        let tok = token.unwrap_or_else(|| self.cancel_token.clone());
        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }

        fs::create_dir_all(output_dir)?;
        let existing_isrcs = Arc::new(if self.config.skip_duplicate_isrc {
            scan_dir_isrcs(output_dir)
        } else {
            HashSet::new()
        });

        let mut handles = Vec::with_capacity(tracks.len());
        for track in tracks {
            let job_id = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
            let _ = self.events.send(DownloadEvent::Pending {
                job_id,
                track_id: track.id.clone(),
                title: track.name.clone(),
            });

            let sem = self.semaphore.clone();
            let client = self.client.clone();
            let config = self.config.clone();
            let events = self.events.clone();
            let tok = tok.clone();
            let out_dir = output_dir.to_path_buf();
            let isrcs = existing_isrcs.clone();

            handles.push(tokio::spawn(async move {
                let _permit = tokio::select! {
                    _ = tok.cancelled() => return Err(DeezerError::Cancelled),
                    p = sem.clone().acquire_owned() => p.map_err(|_| DeezerError::Cancelled)?,
                };
                let mgr = DownloadManager {
                    client,
                    config,
                    events: events.clone(),
                    semaphore: sem,
                    cancel_token: tok.clone(),
                };
                let r = mgr
                    .download_track_inner(job_id, &track, &out_dir, &tok, &isrcs)
                    .await;
                if let Err(ref e) = r {
                    let _ = events.send(DownloadEvent::Failed {
                        job_id,
                        track_id: track.id.clone(),
                        error: e.to_string(),
                    });
                }
                r
            }));
        }

        let mut outcomes = Vec::new();
        let mut failed = 0usize;
        let mut first_err: Option<DeezerError> = None;

        for handle in handles {
            match handle.await {
                Ok(Ok(outcome)) => outcomes.push(outcome),
                Ok(Err(e)) => {
                    failed += 1;
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(join_err) => {
                    failed += 1;
                    if first_err.is_none() {
                        first_err = Some(DeezerError::InvalidInput(format!(
                            "download task panicked: {join_err}"
                        )));
                    }
                }
            }
        }

        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }
        if failed > 0
            && let Some(err) = first_err
        {
            return Err(DeezerError::PartialDownload {
                failed,
                saved: outcomes.len(),
                first_error: Box::new(err),
            });
        }
        Ok(outcomes)
    }

    /// Download all tracks of an album.
    pub async fn download_album(
        &self,
        album_id: &str,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<Vec<DownloadOutcome>> {
        self.ensure_paid_session()?;
        let tok = token.unwrap_or_else(|| self.cancel_token.clone());
        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }
        let tracks = self.client.album_tracks(album_id).await?;
        self.download_tracks(tracks, output_dir, Some(tok)).await
    }

    /// Download all tracks of a playlist using strict pagination (and optional `.m3u8`).
    pub async fn download_playlist(
        &self,
        playlist_id: &str,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<Vec<DownloadOutcome>> {
        self.ensure_paid_session()?;
        let tok = token.unwrap_or_else(|| self.cancel_token.clone());
        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }
        let tracks = self.client.playlist_tracks_strict(playlist_id).await?;
        let outcomes = self
            .download_tracks(tracks, output_dir, Some(tok))
            .await?;

        if self.config.create_m3u8 && !outcomes.is_empty() {
            let paths: Vec<PathBuf> = outcomes.iter().map(|o| o.path.clone()).collect();
            let m3u_path = output_dir.join(format!("playlist_{playlist_id}.m3u8"));
            let _ = write_m3u8_playlist(&m3u_path, &paths);
        }
        Ok(outcomes)
    }

    /// Download the user's liked songs.
    pub async fn download_favorites(
        &self,
        output_dir: &Path,
        token: Option<CancellationToken>,
    ) -> Result<Vec<DownloadOutcome>> {
        self.ensure_paid_session()?;
        let tok = token.unwrap_or_else(|| self.cancel_token.clone());
        if tok.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }
        let tracks = self.client.favorites().await?;
        self.download_tracks(tracks, output_dir, Some(tok)).await
    }

    fn ensure_paid_session(&self) -> Result<()> {
        if !self.client.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        if !self.client.account().premium {
            return Err(DeezerError::PremiumRequired);
        }
        Ok(())
    }

    async fn download_track_inner(
        &self,
        job_id: u64,
        base_track: &Track,
        output_dir: &Path,
        token: &CancellationToken,
        existing_isrcs: &HashSet<String>,
    ) -> Result<DownloadOutcome> {
        if token.is_cancelled() {
            return Err(DeezerError::Cancelled);
        }

        let mut track = self.client.enrich_track_metadata(base_track).await;

        // Optional ISRC duplicate check before resolving stream.
        if self.config.skip_duplicate_isrc
            && !track.isrc.trim().is_empty()
            && existing_isrcs.contains(&track.isrc.trim().to_ascii_uppercase())
        {
            let expected_fmt = MediaFormat::from_deezer_str(self.config.quality.as_str());
            let path = render_track_path(output_dir, &track, &expected_fmt, &self.config.templates);
            let _ = self.events.send(DownloadEvent::Completed {
                job_id,
                track_id: track.id.clone(),
                path: path.clone(),
                actual_format: expected_fmt.clone(),
                substituted: false,
                skipped: true,
            });
            return Ok(DownloadOutcome {
                track_id: track.id,
                path,
                actual_format: expected_fmt,
                substituted: false,
                skipped: true,
                tags_refreshed: false,
            });
        }

        let mut stream_opts = PrepareStreamOptions::for_download(
            self.config.quality,
            self.config.bitrate_fallback,
            self.config.isrc_fallback,
        );
        if !track.isrc.is_empty() {
            stream_opts.isrc_hint = Some(track.isrc.clone());
        }

        let plan = self.client.prepare_stream(&track.id, &stream_opts).await?;
        if plan.preview {
            return Err(DeezerError::PreviewOnly);
        }
        if track.gain_db.is_none() && plan.gain_db != 0.0 {
            track.gain_db = Some(plan.gain_db);
        }

        let final_path = render_track_path(output_dir, &track, &plan.format, &self.config.templates);
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Handle existing destination according to OverwriteMode.
        if final_path.exists() {
            match self.config.overwrite {
                OverwriteMode::Skip => {
                    let _ = self.events.send(DownloadEvent::Completed {
                        job_id,
                        track_id: track.id.clone(),
                        path: final_path.clone(),
                        actual_format: plan.format.clone(),
                        substituted: plan.substituted,
                        skipped: true,
                    });
                    return Ok(DownloadOutcome {
                        track_id: track.id,
                        path: final_path,
                        actual_format: plan.format,
                        substituted: plan.substituted,
                        skipped: true,
                        tags_refreshed: false,
                    });
                }
                OverwriteMode::RefreshTags => {
                    let _ = self.events.send(DownloadEvent::Tagging {
                        job_id,
                        track_id: track.id.clone(),
                    });
                    let retag = refresh_tags_merge(
                        &final_path,
                        &track,
                        &self.config.retag_fields,
                        &self.config.tags.artist_separator,
                        false,
                    )?;
                    let _ = self.events.send(DownloadEvent::Completed {
                        job_id,
                        track_id: track.id.clone(),
                        path: final_path.clone(),
                        actual_format: plan.format.clone(),
                        substituted: plan.substituted,
                        skipped: false,
                    });
                    return Ok(DownloadOutcome {
                        track_id: track.id,
                        path: final_path,
                        actual_format: plan.format,
                        substituted: plan.substituted,
                        skipped: false,
                        tags_refreshed: retag.updated,
                    });
                }
                OverwriteMode::Overwrite => {}
            }
        }

        // Allocate unique `.part` temp file in the destination directory for atomic rename.
        let part_path = make_part_path(&final_path);

        let refresh_client = self.client.clone();
        let refresh_track_id = track.id.clone();
        let refresh_opts = stream_opts.clone();
        let refresh_fn: PlanRefreshFn = Box::new(move || {
            let c = refresh_client.clone();
            let tid = refresh_track_id.clone();
            let o = refresh_opts.clone();
            Box::pin(async move { c.prepare_stream(&tid, &o).await })
        });

        let ev_tx = self.events.clone();
        let tid_for_cb = track.id.clone();
        let mut last_emit: Option<Instant> = None;
        let progress_cb: ProgressCallback = Box::new(move |bytes, total, speed_bps| {
            let now = Instant::now();
            let done = total.is_some_and(|t| t > 0 && bytes >= t);
            let due = last_emit
                .map(|prev| now.duration_since(prev) >= Duration::from_millis(120))
                .unwrap_or(true);
            if !due && !done {
                return;
            }
            last_emit = Some(now);
            let _ = ev_tx.send(DownloadEvent::Downloading {
                job_id,
                track_id: tid_for_cb.clone(),
                bytes,
                total,
                speed_bps,
            });
        });

        let dl_res = download_stream_to_file(
            self.client.http_client(),
            &plan,
            &part_path,
            token,
            Some(refresh_fn),
            Some(progress_cb),
        )
        .await;

        if let Err(e) = dl_res {
            let _ = fs::remove_file(&part_path);
            return Err(e);
        }

        if token.is_cancelled() {
            let _ = fs::remove_file(&part_path);
            return Err(DeezerError::Cancelled);
        }

        let _ = self.events.send(DownloadEvent::Tagging {
            job_id,
            track_id: track.id.clone(),
        });

        // Best-effort artwork fetch (never fails the download).
        let cover_bytes = if (self.config.tags.embed_cover_art || self.config.save_folder_cover)
            && !track.artwork_url.is_empty()
        {
            let art_url = upgrade_artwork_url(&track.artwork_url, self.config.cover_size);
            fetch_artwork_best_effort(self.client.http_client(), &art_url).await
        } else {
            None
        };

        // Best-effort lyrics fetch when either embedded or sidecar lyrics are enabled.
        let want_lyrics = self.config.tags.save_synced_lyrics_tag
            || self.config.tags.save_unsynced_lyrics_tag
            || self.config.save_lrc_lyrics
            || self.config.save_txt_lyrics;
        let lyrics = if want_lyrics {
            self.client.lyrics(&track.id).await.ok()
        } else {
            None
        };

        // Apply pure-Rust lofty tags onto the `.part` file before atomic rename (non-fatal on error).
        if let Err(tag_err) = tag_audio_file(
            &part_path,
            plan.format.is_flac(),
            &track,
            cover_bytes.as_deref(),
            lyrics.as_ref(),
            &self.config.tags,
        ) {
            warn!(
                track_id = %track.id,
                error = %tag_err,
                "tagging failed (non-fatal; leaving decrypted audio intact)"
            );
        }

        if let Err(rename_err) = fs::rename(&part_path, &final_path) {
            let _ = fs::remove_file(&part_path);
            return Err(rename_err.into());
        }

        // Optional sidecars (cover.jpg, .lrc / .txt).
        if self.config.save_folder_cover
            && let Some(ref bytes) = cover_bytes
            && let Some(dir) = final_path.parent()
        {
            let _ = write_cover_sidecar(dir, &self.config.folder_cover_name, bytes);
        }

        if (self.config.save_lrc_lyrics || self.config.save_txt_lyrics)
            && let Some(ref lyr) = lyrics
        {
            let _ = write_lyrics_sidecars(
                &final_path,
                lyr,
                self.config.save_lrc_lyrics,
                self.config.save_txt_lyrics,
                self.config.prefer_synced_lyrics,
            );
        }

        let _ = self.events.send(DownloadEvent::Completed {
            job_id,
            track_id: track.id.clone(),
            path: final_path.clone(),
            actual_format: plan.format.clone(),
            substituted: plan.substituted,
            skipped: false,
        });

        Ok(DownloadOutcome {
            track_id: track.id,
            path: final_path,
            actual_format: plan.format,
            substituted: plan.substituted,
            skipped: false,
            tags_refreshed: false,
        })
    }
}

// -----------------------------------------------------------------------------
// Internal Helpers
// -----------------------------------------------------------------------------

fn make_part_path(final_path: &Path) -> PathBuf {
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = final_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "track.mp3".to_string());
    let pid = std::process::id();
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{file_name}.{pid}-{seq}.part"))
}

async fn backoff_cancellable(token: &CancellationToken, attempt: usize) -> Result<()> {
    let delay = Duration::from_millis(RESUME_BACKOFF_MS * (attempt as u64));
    tokio::select! {
        _ = token.cancelled() => Err(DeezerError::Cancelled),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

fn parse_total_length(resp: &reqwest::Response) -> Option<u64> {
    if resp.status() == StatusCode::PARTIAL_CONTENT {
        let cr = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?;
        let (_, total_str) = cr.rsplit_once('/')?;
        let total = total_str.trim().parse::<u64>().ok()?;
        return (total > 0).then_some(total);
    }
    if let Some(cl) = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && cl > 0
    {
        return Some(cl);
    }
    resp.content_length().filter(|&n| n > 0)
}

fn parse_content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let cr = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = cr.strip_prefix("bytes")?.trim();
    let (start_str, _) = rest.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn extract_validator(resp: &reqwest::Response) -> Option<String> {
    if let Some(etag) = resp.headers().get(ETAG).and_then(|v| v.to_str().ok())
        && !etag.is_empty()
    {
        return Some(etag.to_string());
    }
    resp.headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn fetch_artwork_best_effort(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let resp = http
        .get(url)
        .header(USER_AGENT, DEFAULT_USER_AGENT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() {
        None
    } else {
        Some(bytes.to_vec())
    }
}

fn scan_dir_isrcs(root: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(Some(isrc)) = read_isrc(&p) {
                out.insert(isrc.to_ascii_uppercase());
            }
        }
    }
    out
}
