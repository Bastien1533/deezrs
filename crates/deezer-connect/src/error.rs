//! Error types for `deezer-connect`.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, ConnectError>;

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid address: {0}")]
    InvalidAddress(String),

    #[error("control {method} {path}: {status}: {body}")]
    ServerStatus {
        method: String,
        path: String,
        status: u16,
        body: String,
    },

    #[error("control endpoint is serving on {addr}, but LAN advertising failed: {reason}")]
    AdvertisePartial { addr: String, reason: String },
}
