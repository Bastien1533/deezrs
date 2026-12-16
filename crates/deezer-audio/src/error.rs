//! Error types for `deezer-audio`.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, AudioError>;

/// Errors returned by the streaming, decoding, DSP, or output layers.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("offline: track not cached and no CDN URL available")]
    OfflineNotCached,

    #[error("stream error: {0}")]
    Stream(String),

    #[error("decode error: {0}")]
    Decode(String),

    #[error("seek error: {0}")]
    Seek(String),

    #[error("resampler error: {0}")]
    Resample(String),

    #[error("DSP parameter error: {0}")]
    Dsp(String),

    #[error("audio output error: {0}")]
    Output(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("core error: {0}")]
    Core(#[from] deezer_core::DeezerError),
}
