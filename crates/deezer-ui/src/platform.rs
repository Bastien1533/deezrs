//! Platform-agnostic capabilities & user settings contract (`platform.rs`).
//!
//! Keeps `deezer-ui` 100% free of OS-specific crates (`directories`, `souvlaki`,
//! etc.). Desktop and future mobile hosts inject their concrete implementation
//! at startup.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deezer_audio::dsp::{EQ_BANDS, EqPreset};
use deezer_core::models::{AudioQuality, DownloadQuality};
use deezer_core::queue::RepeatMode;

use crate::theme::ThemePreset;

/// Safety policy governing all Deezer cloud-modifying actions (favorites,
/// playlists, saved albums, and listening-history reporting).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CloudWritePolicy {
    /// Default on fresh install: show the risk & action confirmation modal before
    /// every cloud-modifying action (allowing the user to keep asking, mute, or lock Read-Only).
    #[default]
    AskEveryTime,
    /// User acknowledged the risks and muted the prompt for normal edits.
    /// Catastrophic actions (such as deleting a playlist) still always confirm.
    AllowSilently,
    /// Hard-locks all cloud-modifying actions across the UI and `AppStore`.
    /// Read-only library pull sync continues working normally.
    ReadOnly,
}

impl CloudWritePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskEveryTime => "ask",
            Self::AllowSilently => "allow",
            Self::ReadOnly => "readonly",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" | "allow_silently" | "mute" => Self::AllowSilently,
            "readonly" | "read_only" | "disabled" => Self::ReadOnly,
            _ => Self::AskEveryTime,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AskEveryTime => "Ask every time",
            Self::AllowSilently => "Allow silently",
            Self::ReadOnly => "Read-only",
        }
    }
}

/// Persisted user preferences exposed in `SettingsView` and `DownloadsView`.
#[derive(Debug, Clone, PartialEq)]
pub struct UiSettings {
    pub arl: Option<String>,
    pub profile_id: Option<String>,
    pub stream_quality: AudioQuality,
    pub download_quality: DownloadQuality,
    pub bitrate_fallback: bool,
    pub isrc_fallback: bool,
    pub download_dir: PathBuf,
    pub folder_template: String,
    pub track_template: String,
    pub save_folder_cover: bool,
    pub save_lrc_lyrics: bool,
    pub volume: f32,
    pub replay_gain: bool,
    pub gapless: bool,
    pub crossfade_ms: u32,
    pub eq_enabled: bool,
    pub mono_downmix: bool,
    pub eq_preset: EqPreset,
    pub eq_gains_db: [f64; EQ_BANDS],
    pub eq_preamp_db: f64,
    pub repeat_mode: RepeatMode,
    pub shuffle: bool,
    pub dark_mode: bool,
    pub theme_preset: ThemePreset,
    pub reduced_motion: bool,
    pub output_device: Option<String>,
    pub connect_host_enabled: bool,
    pub connect_auth_mode: String,
    pub connect_port: u16,
    pub connect_token: String,
    pub cloud_queue_sync: bool,
    pub cloud_write_policy: CloudWritePolicy,
    pub library_auto_sync: bool,
    pub library_sync_interval_secs: u64,
    pub scrobble_listening_history: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            arl: None,
            profile_id: None,
            stream_quality: AudioQuality::Mp3_320,
            download_quality: DownloadQuality::Mp3_320,
            bitrate_fallback: true,
            isrc_fallback: true,
            download_dir: PathBuf::from("Music/deezrs"),
            folder_template: "%albumartist%/%album%".to_string(),
            track_template: "%tracknumber% - %artist% - %title%".to_string(),
            save_folder_cover: false,
            save_lrc_lyrics: true,
            volume: 0.85,
            replay_gain: true,
            gapless: true,
            crossfade_ms: 0,
            eq_enabled: false,
            mono_downmix: false,
            eq_preset: EqPreset::Flat,
            eq_gains_db: [0.0; EQ_BANDS],
            eq_preamp_db: 0.0,
            repeat_mode: RepeatMode::Off,
            shuffle: false,
            dark_mode: true,
            theme_preset: ThemePreset::OfficialDark,
            reduced_motion: false,
            output_device: None,
            connect_host_enabled: false,
            connect_auth_mode: "account".to_string(),
            connect_port: 7654,
            connect_token: String::new(),
            cloud_queue_sync: true,
            cloud_write_policy: CloudWritePolicy::AskEveryTime,
            library_auto_sync: true,
            library_sync_interval_secs: 90,
            scrobble_listening_history: false,
        }
    }
}

/// Host platform adapter trait injected by `desktop-app` (or future `mobile-app`).
pub trait PlatformCapabilities: Send + Sync {
    fn default_download_dir(&self) -> PathBuf;
    fn cache_dir(&self) -> PathBuf;
    fn reveal_in_folder(&self, path: &Path);
    fn load_settings(&self) -> UiSettings;
    fn save_settings(&self, settings: &UiSettings) -> Result<(), String>;
}

/// Pure in-memory [`PlatformCapabilities`] implementation for tests and fallbacks.
pub struct MemoryPlatform {
    download_dir: PathBuf,
    cache_dir: PathBuf,
    settings: Mutex<UiSettings>,
}

impl Default for MemoryPlatform {
    fn default() -> Self {
        Self::new(
            std::env::temp_dir().join("deezrs_music"),
            std::env::temp_dir().join("deezrs_cache"),
        )
    }
}

impl MemoryPlatform {
    pub fn new(download_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let settings = UiSettings {
            download_dir: download_dir.clone(),
            ..Default::default()
        };
        Self {
            download_dir,
            cache_dir,
            settings: Mutex::new(settings),
        }
    }
}

impl PlatformCapabilities for MemoryPlatform {
    fn default_download_dir(&self) -> PathBuf {
        self.download_dir.clone()
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    fn reveal_in_folder(&self, _path: &Path) {}

    fn load_settings(&self) -> UiSettings {
        self.settings.lock().expect("settings lock").clone()
    }

    fn save_settings(&self, settings: &UiSettings) -> Result<(), String> {
        *self.settings.lock().expect("settings lock") = settings.clone();
        Ok(())
    }
}
