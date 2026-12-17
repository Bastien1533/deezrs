//! Desktop persisted configuration (`0600` JSON) and OS `PlatformCapabilities`.

use std::fs;
use std::path::{Path, PathBuf};

use deezer_audio::dsp::{EQ_BANDS, EqPreset};
use deezer_core::models::{AudioQuality, DownloadQuality};
use deezer_core::queue::RepeatMode;
use deezer_ui::{CloudWritePolicy, PlatformCapabilities, ThemePreset, UiSettings};
use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};

/// Persisted JSON configuration stored in the user's config directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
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
    pub eq_preset: String,
    pub eq_gains_db: [f64; EQ_BANDS],
    pub eq_preamp_db: f64,
    pub repeat_mode: RepeatMode,
    pub shuffle: bool,
    pub dark_mode: bool,
    pub theme_preset: Option<String>,
    pub reduced_motion: bool,
    pub output_device: Option<String>,
    pub connect_host_enabled: bool,
    pub connect_auth_mode: String,
    pub connect_port: u16,
    pub connect_token: String,
    pub cloud_queue_sync: bool,
    pub cloud_write_policy: String,
    pub library_auto_sync: bool,
    pub library_sync_interval_secs: u64,
    pub scrobble_listening_history: bool,
    pub window_width: f32,
    pub window_height: f32,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        let ui = UiSettings::default();
        Self {
            arl: ui.arl,
            profile_id: ui.profile_id,
            stream_quality: AudioQuality::Mp3_320,
            download_quality: DownloadQuality::Mp3_320,
            bitrate_fallback: ui.bitrate_fallback,
            isrc_fallback: ui.isrc_fallback,
            download_dir: default_music_dir(),
            folder_template: ui.folder_template,
            track_template: ui.track_template,
            save_folder_cover: ui.save_folder_cover,
            save_lrc_lyrics: ui.save_lrc_lyrics,
            volume: ui.volume,
            replay_gain: ui.replay_gain,
            gapless: ui.gapless,
            crossfade_ms: ui.crossfade_ms,
            eq_enabled: ui.eq_enabled,
            mono_downmix: ui.mono_downmix,
            eq_preset: ui.eq_preset.as_str().to_string(),
            eq_gains_db: ui.eq_gains_db,
            eq_preamp_db: ui.eq_preamp_db,
            repeat_mode: ui.repeat_mode,
            shuffle: ui.shuffle,
            dark_mode: ui.dark_mode,
            theme_preset: Some(ui.theme_preset.as_str().to_string()),
            reduced_motion: ui.reduced_motion,
            output_device: ui.output_device,
            connect_host_enabled: ui.connect_host_enabled,
            connect_auth_mode: ui.connect_auth_mode,
            connect_port: ui.connect_port,
            connect_token: ui.connect_token,
            cloud_queue_sync: ui.cloud_queue_sync,
            cloud_write_policy: ui.cloud_write_policy.as_str().to_string(),
            library_auto_sync: ui.library_auto_sync,
            library_sync_interval_secs: ui.library_sync_interval_secs,
            scrobble_listening_history: ui.scrobble_listening_history,
            window_width: 1280.0,
            window_height: 820.0,
        }
    }
}

impl DesktopConfig {
    pub fn to_ui_settings(&self, fallback_dl_dir: &Path) -> UiSettings {
        let eq_preset = if self.eq_preset.eq_ignore_ascii_case("custom") {
            EqPreset::Custom
        } else {
            EqPreset::parse(&self.eq_preset).unwrap_or(EqPreset::Flat)
        };
        let download_dir = if self.download_dir.as_os_str().is_empty() {
            fallback_dl_dir.to_path_buf()
        } else {
            self.download_dir.clone()
        };
        let theme_preset =
            ThemePreset::from_str_or_legacy(self.theme_preset.as_deref(), self.dark_mode);
        UiSettings {
            arl: self.arl.clone(),
            profile_id: self.profile_id.clone(),
            stream_quality: self.stream_quality,
            download_quality: self.download_quality,
            bitrate_fallback: self.bitrate_fallback,
            isrc_fallback: self.isrc_fallback,
            download_dir,
            folder_template: self.folder_template.clone(),
            track_template: self.track_template.clone(),
            save_folder_cover: self.save_folder_cover,
            save_lrc_lyrics: self.save_lrc_lyrics,
            volume: self.volume,
            replay_gain: self.replay_gain,
            gapless: self.gapless,
            crossfade_ms: self.crossfade_ms,
            eq_enabled: self.eq_enabled,
            mono_downmix: self.mono_downmix,
            eq_preset,
            eq_gains_db: self.eq_gains_db,
            eq_preamp_db: self.eq_preamp_db,
            repeat_mode: self.repeat_mode,
            shuffle: self.shuffle,
            dark_mode: theme_preset.is_dark(),
            theme_preset,
            reduced_motion: self.reduced_motion,
            output_device: self.output_device.clone(),
            connect_host_enabled: self.connect_host_enabled,
            connect_auth_mode: self.connect_auth_mode.clone(),
            connect_port: self.connect_port,
            connect_token: self.connect_token.clone(),
            cloud_queue_sync: self.cloud_queue_sync,
            cloud_write_policy: CloudWritePolicy::parse(&self.cloud_write_policy),
            library_auto_sync: self.library_auto_sync,
            library_sync_interval_secs: self.library_sync_interval_secs.clamp(30, 600),
            scrobble_listening_history: self.scrobble_listening_history,
        }
    }

    pub fn update_from_ui(&mut self, ui: &UiSettings) {
        self.arl = ui.arl.clone();
        self.profile_id = ui.profile_id.clone();
        self.stream_quality = ui.stream_quality;
        self.download_quality = ui.download_quality;
        self.bitrate_fallback = ui.bitrate_fallback;
        self.isrc_fallback = ui.isrc_fallback;
        self.download_dir = ui.download_dir.clone();
        self.folder_template = ui.folder_template.clone();
        self.track_template = ui.track_template.clone();
        self.save_folder_cover = ui.save_folder_cover;
        self.save_lrc_lyrics = ui.save_lrc_lyrics;
        self.volume = ui.volume;
        self.replay_gain = ui.replay_gain;
        self.gapless = ui.gapless;
        self.crossfade_ms = ui.crossfade_ms;
        self.eq_enabled = ui.eq_enabled;
        self.mono_downmix = ui.mono_downmix;
        self.eq_preset = ui.eq_preset.as_str().to_string();
        self.eq_gains_db = ui.eq_gains_db;
        self.eq_preamp_db = ui.eq_preamp_db;
        self.repeat_mode = ui.repeat_mode;
        self.shuffle = ui.shuffle;
        self.dark_mode = ui.theme_preset.is_dark();
        self.theme_preset = Some(ui.theme_preset.as_str().to_string());
        self.reduced_motion = ui.reduced_motion;
        self.output_device = ui.output_device.clone();
        self.connect_host_enabled = ui.connect_host_enabled;
        self.connect_auth_mode = ui.connect_auth_mode.clone();
        self.connect_port = ui.connect_port;
        self.connect_token = ui.connect_token.clone();
        self.cloud_queue_sync = ui.cloud_queue_sync;
        self.cloud_write_policy = ui.cloud_write_policy.as_str().to_string();
        self.library_auto_sync = ui.library_auto_sync;
        self.library_sync_interval_secs = ui.library_sync_interval_secs.clamp(30, 600);
        self.scrobble_listening_history = ui.scrobble_listening_history;
    }
}

/// Concrete desktop [`PlatformCapabilities`] backed by `directories` and OS keychain.
pub struct DesktopPlatform {
    config_path: PathBuf,
    cache_dir: PathBuf,
    download_dir: PathBuf,
    use_keyring: bool,
}

const KEYRING_SERVICE: &str = "org.opendeezer.deezrs";
const KEYRING_ARL_USER: &str = "deezer-arl";

impl DesktopPlatform {
    pub fn discover() -> Self {
        if let Some(proj) = ProjectDirs::from("org", "OpenDeezer", "deezrs") {
            Self {
                config_path: proj.config_dir().join("config.json"),
                cache_dir: proj.cache_dir().join("media"),
                download_dir: default_music_dir(),
                use_keyring: true,
            }
        } else {
            let base = std::env::temp_dir().join("deezrs");
            Self {
                config_path: base.join("config.json"),
                cache_dir: base.join("cache"),
                download_dir: default_music_dir(),
                use_keyring: true,
            }
        }
    }

    #[cfg(test)]
    pub fn with_paths(config_path: PathBuf, cache_dir: PathBuf, download_dir: PathBuf) -> Self {
        Self {
            config_path,
            cache_dir,
            download_dir,
            use_keyring: false,
        }
    }

    fn keyring_get_arl(&self) -> Option<String> {
        if !self.use_keyring {
            return None;
        }
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ARL_USER).ok()?;
        match entry.get_password() {
            Ok(v) if !v.trim().is_empty() => Some(v),
            _ => None,
        }
    }

    fn keyring_set_arl(&self, arl: &str) -> Result<(), String> {
        if !self.use_keyring {
            return Err("keyring disabled".to_string());
        }
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ARL_USER)
            .map_err(|e| format!("keyring entry: {e}"))?;
        entry
            .set_password(arl)
            .map_err(|e| format!("keyring store: {e}"))
    }

    fn keyring_delete_arl(&self) {
        if !self.use_keyring {
            return;
        }
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ARL_USER) {
            let _ = entry.delete_credential();
        }
    }

    pub fn load_desktop_config(&self) -> DesktopConfig {
        let Ok(raw) = fs::read_to_string(&self.config_path) else {
            return DesktopConfig {
                download_dir: self.download_dir.clone(),
                ..Default::default()
            };
        };
        serde_json::from_str::<DesktopConfig>(&raw).unwrap_or_else(|err| {
            tracing::warn!("invalid config {}: {err}; falling back to defaults", self.config_path.display());
            DesktopConfig {
                download_dir: self.download_dir.clone(),
                ..Default::default()
            }
        })
    }

    pub fn save_desktop_config(&self, cfg: &DesktopConfig) -> Result<(), String> {
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
        }
        let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config: {e}"))?;
        let tmp_path = self.config_path.with_extension("json.tmp");
        fs::write(&tmp_path, json.as_bytes()).map_err(|e| format!("write temp config: {e}"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&tmp_path, perm).map_err(|e| format!("chmod config: {e}"))?;
        }

        fs::rename(&tmp_path, &self.config_path).map_err(|e| format!("commit config: {e}"))?;
        Ok(())
    }
}

impl PlatformCapabilities for DesktopPlatform {
    fn default_download_dir(&self) -> PathBuf {
        self.download_dir.clone()
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    fn reveal_in_folder(&self, path: &Path) {
        if let Err(err) = spawn_reveal(path) {
            tracing::debug!(error = %err, path = %path.display(), "failed to reveal path in file manager");
        }
    }

    fn load_settings(&self) -> UiSettings {
        let mut cfg = self.load_desktop_config();
        if self.use_keyring {
            if let Some(arl) = self.keyring_get_arl() {
                cfg.arl = Some(arl);
            } else if let Some(legacy_arl) = cfg.arl.clone().filter(|s| !s.trim().is_empty()) {
                // Migrate legacy plaintext ARL from config.json into the OS keychain.
                if self.keyring_set_arl(&legacy_arl).is_ok() {
                    let mut scrubbed = cfg.clone();
                    scrubbed.arl = None;
                    let _ = self.save_desktop_config(&scrubbed);
                }
            }
        }
        cfg.to_ui_settings(&self.download_dir)
    }

    fn save_settings(&self, settings: &UiSettings) -> Result<(), String> {
        let mut cfg = self.load_desktop_config();
        cfg.update_from_ui(settings);
        if self.use_keyring {
            match settings.arl.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(arl) => match self.keyring_set_arl(arl) {
                    Ok(()) => cfg.arl = None,
                    Err(err) => {
                        tracing::warn!(error = %err, "OS keychain unavailable; falling back to 0600 config.json");
                    }
                },
                None => {
                    self.keyring_delete_arl();
                    cfg.arl = None;
                }
            }
        }
        self.save_desktop_config(&cfg)
    }
}

fn default_music_dir() -> PathBuf {
    if let Some(user_dirs) = UserDirs::new()
        && let Some(audio) = user_dirs.audio_dir()
    {
        return audio.join("deezrs");
    }
    if let Some(proj) = ProjectDirs::from("org", "OpenDeezer", "deezrs") {
        return proj.data_local_dir().join("downloads");
    }
    std::env::temp_dir().join("deezrs_downloads")
}

fn spawn_reveal(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if path.is_file() {
            std::process::Command::new("open").arg("-R").arg(path).spawn()?;
        } else {
            let dir = if path.exists() {
                path
            } else {
                path.parent().unwrap_or(path)
            };
            let _ = fs::create_dir_all(dir);
            std::process::Command::new("open").arg(dir).spawn()?;
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            let _ = fs::create_dir_all(path);
            path
        };
        std::process::Command::new("xdg-open").arg(dir).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        if path.is_file() {
            std::process::Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn()?;
        } else {
            let _ = fs::create_dir_all(path);
            std::process::Command::new("explorer").arg(path).spawn()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_config_defaults_to_mp3_320() {
        let cfg = DesktopConfig::default();
        assert_eq!(cfg.stream_quality, AudioQuality::Mp3_320);
        assert_eq!(cfg.download_quality, DownloadQuality::Mp3_320);
        assert!(cfg.bitrate_fallback);
        assert!(cfg.isrc_fallback);
        assert!(cfg.dark_mode);
        assert_eq!(cfg.cloud_write_policy, "ask");
        assert!(cfg.library_auto_sync);
        assert_eq!(cfg.library_sync_interval_secs, 90);
        assert!(cfg.scrobble_listening_history);
        assert_eq!(cfg.window_width, 1280.0);
        assert_eq!(cfg.window_height, 820.0);
    }

    #[test]
    fn desktop_platform_atomic_save_0600_and_corrupt_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "deezrs_cfg_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let cfg_path = dir.join("config.json");
        let plat = DesktopPlatform::with_paths(
            cfg_path.clone(),
            dir.join("cache"),
            dir.join("downloads"),
        );

        let mut settings = plat.load_settings();
        assert_eq!(settings.download_quality, DownloadQuality::Mp3_320);
        settings.arl = Some("secret_arl_token".to_string());
        settings.stream_quality = AudioQuality::Flac;
        settings.volume = 0.42;
        settings.reduced_motion = true;
        settings.connect_host_enabled = true;
        settings.connect_auth_mode = "session".to_string();
        settings.connect_port = 7699;
        settings.cloud_queue_sync = false;
        settings.cloud_write_policy = CloudWritePolicy::ReadOnly;
        settings.library_auto_sync = false;
        settings.library_sync_interval_secs = 300;
        settings.scrobble_listening_history = false;
        plat.save_settings(&settings).expect("save settings");

        let reloaded = plat.load_settings();
        assert_eq!(reloaded.arl.as_deref(), Some("secret_arl_token"));
        assert_eq!(reloaded.stream_quality, AudioQuality::Flac);
        assert_eq!(reloaded.download_quality, DownloadQuality::Mp3_320);
        assert!((reloaded.volume - 0.42).abs() < 1e-5);
        assert!(reloaded.reduced_motion);
        assert!(reloaded.connect_host_enabled);
        assert_eq!(reloaded.connect_auth_mode, "session");
        assert_eq!(reloaded.connect_port, 7699);
        assert!(!reloaded.cloud_queue_sync);
        assert_eq!(reloaded.cloud_write_policy, CloudWritePolicy::ReadOnly);
        assert!(!reloaded.library_auto_sync);
        assert_eq!(reloaded.library_sync_interval_secs, 300);
        assert!(!reloaded.scrobble_listening_history);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Corrupt JSON recovers safely to defaults instead of panicking.
        fs::write(&cfg_path, "{broken json").unwrap();
        let fallback = plat.load_settings();
        assert_eq!(fallback.stream_quality, AudioQuality::Mp3_320);

        let _ = fs::remove_dir_all(&dir);
    }
}
