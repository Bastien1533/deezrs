//! Typed error taxonomy for `deezer-core`.
//!
//! Strictly distinguishes connectivity outages (`NoNetwork`) from invalid/expired
//! ARL sessions (`ArlExpired`), entitlement rejections (`NoFullMedia`), track-level
//! unavailability (`TrackUnavailable`), and download-specific gates (`PremiumRequired`,
//! `PreviewOnly`, `PreferredBitrateNotFound`).

use std::error::Error as StdError;
use std::io::ErrorKind;

use thiserror::Error;

/// Convenience result alias for `deezer-core`.
pub type Result<T> = std::result::Result<T, DeezerError>;

/// All errors produced by `deezer-core`.
#[derive(Debug, Error)]
pub enum DeezerError {
    /// The ARL cookie is missing, expired, or rejected by Deezer (`checkForm == ""` or `USER_ID == 0`).
    #[error("ARL expired or invalid — re-login required")]
    ArlExpired,

    /// Transport-level connectivity failure (DNS, connect refused, timeout, network unreachable).
    #[error("no internet connection: {0}")]
    NoNetwork(String),

    /// Deezer refused a full-length media source for this account (free tier, geo, licensing).
    #[error("no full-length media available for this account: {0}")]
    NoFullMedia(String),

    /// Track itself cannot be played/downloaded (no full source, no replacement, no preview, or `DATA_ERROR`).
    #[error("track unavailable: {0}")]
    TrackUnavailable(String),

    /// Downloads require a paid Deezer plan (`can_hq || can_hifi`).
    #[error("downloads require a paid Deezer plan")]
    PremiumRequired,

    /// Only a 30-second preview is available; refused for full-track download.
    #[error("full track not available for download (preview only)")]
    PreviewOnly,

    /// Strict quality mode (`bitrate_fallback == false`) and the requested bitrate/format is unavailable.
    #[error("preferred bitrate {requested} not available")]
    PreferredBitrateNotFound { requested: String },

    /// Requested Family profile could not be entered (default profile remains active).
    #[error("family profile unavailable: {0}")]
    ProfileUnavailable(String),

    /// Operation requires an authenticated session.
    #[error("not logged in")]
    NotLoggedIn,

    /// Deezer `gw-light.php` returned a populated `"error"` envelope.
    #[error("deezer gw {method}: {detail}")]
    GwApi { method: String, detail: String },

    /// Deezer public REST API returned an `"error"` envelope or non-2xx status.
    #[error("deezer rest {path}: {message}")]
    RestApi {
        path: String,
        message: String,
        code: Option<i64>,
    },

    /// Non-2xx HTTP response from media API or CDN.
    #[error("HTTP {status}: {detail}")]
    Http { status: u16, detail: String },

    /// Underlying reqwest error that was not classified as a transport outage.
    #[error("HTTP client error: {0}")]
    HttpClient(String),

    /// Cryptographic / Blowfish initialization or decryption error.
    #[error("crypto error: {0}")]
    Crypto(String),

    /// Filesystem or stream I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization/deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Metadata tagging error (`lofty`).
    #[error("tagging error: {0}")]
    Tagging(String),

    /// Downloaded byte count did not match declared `Content-Length`.
    #[error("short file (got {got}, declared {declared})")]
    ShortFile { got: u64, declared: u64 },

    /// One or more tracks in a batch download failed.
    #[error("batch download had failures ({failed} failed, {saved} saved): {first_error}")]
    PartialDownload {
        failed: usize,
        saved: usize,
        #[source]
        first_error: Box<DeezerError>,
    },

    /// Operation was cancelled via `CancellationToken`.
    #[error("operation cancelled")]
    Cancelled,

    /// Invalid caller input (e.g. malformed profile ID, empty cache dir).
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// A cloud-modifying action was rejected by pre-flight safety guards
    /// (e.g. non-owned playlist, protected Loved tracks playlist, invalid reorder permutation).
    #[error("write blocked by safety guard: {reason}")]
    WriteGuardRejected { reason: String },

    /// Playlist changed remotely on another Deezer client since it was loaded;
    /// aborting edit to prevent overwriting remote changes.
    #[error("playlist {playlist_id} changed on another Deezer client — refresh before editing")]
    PlaylistConflict { playlist_id: String },
}

impl DeezerError {
    /// Classify a `reqwest::Error` into `NoNetwork` when it represents a transport
    /// reachability/timeout failure, or `HttpClient` otherwise.
    pub fn from_reqwest(err: reqwest::Error) -> Self {
        if is_reqwest_network_error(&err) {
            Self::NoNetwork(err.to_string())
        } else if let Some(status) = err.status() {
            Self::Http {
                status: status.as_u16(),
                detail: err.to_string(),
            }
        } else {
            Self::HttpClient(err.to_string())
        }
    }

    pub fn is_arl_expired(&self) -> bool {
        matches!(self, Self::ArlExpired)
    }

    pub fn is_no_network(&self) -> bool {
        matches!(self, Self::NoNetwork(_))
    }

    pub fn is_no_full_media(&self) -> bool {
        matches!(self, Self::NoFullMedia(_))
    }

    pub fn is_track_unavailable(&self) -> bool {
        matches!(self, Self::TrackUnavailable(_))
    }

    pub fn is_premium_required(&self) -> bool {
        matches!(self, Self::PremiumRequired)
    }

    pub fn is_preview_only(&self) -> bool {
        matches!(self, Self::PreviewOnly)
    }

    pub fn is_preferred_bitrate_not_found(&self) -> bool {
        matches!(self, Self::PreferredBitrateNotFound { .. })
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// True for transport, timeout, HTTP 5xx, and HTTP 429 rate-limit failures
    /// that should be retried and must NOT silently downgrade to a 30s preview.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::NoNetwork(_) => true,
            Self::Http { status, detail } => {
                *status == 429
                    || (500..=599).contains(status)
                    || detail.to_ascii_lowercase().contains("too many requests")
                    || detail.to_ascii_lowercase().contains("rate")
            }
            Self::HttpClient(msg) => {
                let low = msg.to_ascii_lowercase();
                low.contains("timeout") || low.contains("timed out") || low.contains("connection")
            }
            _ => false,
        }
    }
}

fn is_reqwest_network_error(err: &reqwest::Error) -> bool {
    if err.is_connect() || err.is_timeout() {
        return true;
    }
    // Walk the source chain looking for std::io::Error connectivity failures
    // (DNS errors, connection refused/reset, host/network unreachable, broken pipe).
    let mut source = err.source();
    while let Some(s) = source {
        if let Some(io_err) = s.downcast_ref::<std::io::Error>() {
            match io_err.kind() {
                ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::NotConnected
                | ErrorKind::TimedOut
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::NetworkDown
                | ErrorKind::AddrNotAvailable
                | ErrorKind::UnexpectedEof
                | ErrorKind::BrokenPipe => return true,
                _ => {}
            }
        }
        let msg = s.to_string().to_ascii_lowercase();
        if msg.contains("dns error")
            || msg.contains("failed to lookup address")
            || msg.contains("no such host")
            || msg.contains("connection refused")
            || msg.contains("network is unreachable")
            || msg.contains("timed out")
        {
            return true;
        }
        source = s.source();
    }
    false
}
