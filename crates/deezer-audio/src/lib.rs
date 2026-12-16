//! Pure-Rust audio streaming, decoding, lock-free DSP, and cross-platform playback engine.
//!
//! Strictly decoupled from GPUI and Connect — communicates via non-blocking
//! commands on [`AudioPlayer`] and a `tokio::sync::broadcast::Receiver<AudioEvent>`.

pub mod decoder;
pub mod dsp;
pub mod error;
pub mod output;
pub mod player;
pub mod stream_source;

pub use decoder::{DecodeStatus, SymphoniaDecoder};
pub use dsp::{
    ANTI_CLICK_MS, AntiClickRamp, BiquadCoeffs, EQ_BANDS, EQ_FREQS, EQ_GAIN_MAX_DB, EQ_GAIN_MIN_DB,
    EqConfig, EqPreset, EqProcessor, MAX_CROSSFADE_MS, SLEEP_FADE_DURATION, SleepTick, SleepTimer,
    SleepTimerMode, mix_crossfade_in_place, replay_gain_factor, sanitize_sample, volume_taper,
};
pub use error::{AudioError, Result};
pub use output::{
    AudioDevice, AudioOutput, CpalOutput, DEFAULT_SAMPLE_RATE, DeviceLostCallback, NullOutput,
    RenderCallback,
};
pub use player::{AudioEvent, AudioPlayer, PlaybackState};
pub use stream_source::{
    GrowableStreamBuffer, MediaInput, ProgressiveStreamSource, build_stream_http_client,
    feed_stream_plan,
};
