//! OS Media Keys / Now Playing / MPRIS / SMTC integration via `souvlaki`.

use std::time::Duration;

use deezer_audio::player::PlaybackState;
use deezer_ui::MediaSyncSnapshot;
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};
use tokio::sync::mpsc;

/// Commands emitted from OS media keys / lockscreen controls toward `AppStore`.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    SeekByMs(i64),
    SetPositionMs(u64),
    SetVolume(f32),
    SetShuffle(bool),
}

/// Deduplicated metadata key so OS media controls refresh whenever track
/// identity or resolved duration/artwork changes, without re-triggering
/// artwork fetches on every 200 ms position tick.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MetadataKey {
    track_id: String,
    title: String,
    artist: String,
    album: String,
    cover_url: String,
    duration_ms: u64,
}

impl MetadataKey {
    fn from_snapshot(snap: &MediaSyncSnapshot) -> Option<Self> {
        let tr = snap.track.as_ref()?;
        let duration_ms = if snap.duration_ms > 0 {
            snap.duration_ms
        } else {
            tr.duration_ms
        };
        Some(Self {
            track_id: tr.id.clone(),
            title: tr.name.clone(),
            artist: tr.artist_line(),
            album: tr.album_name.clone(),
            cover_url: tr.artwork_url.clone(),
            duration_ms,
        })
    }
}

fn should_refresh_playback(
    prev_state: Option<PlaybackState>,
    prev_pos_ms: u64,
    next_state: PlaybackState,
    next_pos_ms: u64,
) -> bool {
    if prev_state != Some(next_state) {
        return true;
    }
    // Re-sync elapsed position on seeks/jumps (> 1.5s discontinuity) without
    // spamming MPNowPlayingInfoCenter / MPRIS on every 200 ms tick.
    next_pos_ms.abs_diff(prev_pos_ms) > 1_500
}

/// Optional OS media-controls bridge (degrades cleanly to a no-op if unavailable).
pub struct DesktopMediaControls {
    inner: Option<MediaControls>,
    last_metadata: Option<MetadataKey>,
    last_playback_state: Option<PlaybackState>,
    last_position_ms: u64,
    last_shuffle: Option<bool>,
    last_volume_pct: Option<u8>,
}

impl DesktopMediaControls {
    pub fn new(
        cmd_tx: mpsc::UnboundedSender<MediaCommand>,
        hwnd: Option<*mut core::ffi::c_void>,
    ) -> Self {
        #[cfg(windows)]
        if hwnd.is_none() {
            tracing::warn!("OS media controls unavailable on Windows without an HWND");
            return Self {
                inner: None,
                last_metadata: None,
                last_playback_state: None,
                last_position_ms: 0,
                last_shuffle: None,
                last_volume_pct: None,
            };
        }

        let config = PlatformConfig {
            dbus_name: "org.opendeezer.deezrs",
            display_name: "deezrs",
            hwnd,
        };

        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!("OS media controls unavailable: {err:?}");
                return Self {
                    inner: None,
                    last_metadata: None,
                    last_playback_state: None,
                    last_position_ms: 0,
                    last_shuffle: None,
                    last_volume_pct: None,
                };
            }
        };

        if let Err(err) = controls.attach(move |ev: MediaControlEvent| {
            let cmd = match ev {
                MediaControlEvent::Play => Some(MediaCommand::Play),
                MediaControlEvent::Pause => Some(MediaCommand::Pause),
                MediaControlEvent::Toggle => Some(MediaCommand::Toggle),
                MediaControlEvent::Next => Some(MediaCommand::Next),
                MediaControlEvent::Previous => Some(MediaCommand::Previous),
                MediaControlEvent::Stop => Some(MediaCommand::Stop),
                MediaControlEvent::Seek(dir) => Some(MediaCommand::SeekByMs(match dir {
                    SeekDirection::Forward => 10_000,
                    SeekDirection::Backward => -10_000,
                })),
                MediaControlEvent::SeekBy(dir, dur) => {
                    let ms = dur.as_millis() as i64;
                    Some(MediaCommand::SeekByMs(match dir {
                        SeekDirection::Forward => ms,
                        SeekDirection::Backward => -ms,
                    }))
                }
                MediaControlEvent::SetPosition(MediaPosition(dur)) => {
                    Some(MediaCommand::SetPositionMs(dur.as_millis() as u64))
                }
                MediaControlEvent::SetVolume(v) => Some(MediaCommand::SetVolume(v as f32)),
                MediaControlEvent::SetShuffle(on) => Some(MediaCommand::SetShuffle(on)),
                _ => None,
            };
            if let Some(c) = cmd {
                let _ = cmd_tx.send(c);
            }
        }) {
            tracing::warn!("failed to attach OS media controls: {err:?}");
            return Self {
                inner: None,
                last_metadata: None,
                last_playback_state: None,
                last_position_ms: 0,
                last_shuffle: None,
                last_volume_pct: None,
            };
        }

        Self {
            inner: Some(controls),
            last_metadata: None,
            last_playback_state: None,
            last_position_ms: 0,
            last_shuffle: None,
            last_volume_pct: None,
        }
    }

    pub fn apply_snapshot(&mut self, snap: &MediaSyncSnapshot) {
        let Some(ref mut controls) = self.inner else {
            return;
        };

        let next_meta = MetadataKey::from_snapshot(snap);
        let meta_changed = next_meta != self.last_metadata;
        if meta_changed {
            self.last_metadata = next_meta.clone();
            if let Some(ref meta) = next_meta {
                let cover = if meta.cover_url.is_empty() {
                    None
                } else {
                    Some(meta.cover_url.as_str())
                };
                let _ = controls.set_metadata(MediaMetadata {
                    title: Some(meta.title.as_str()),
                    album: Some(meta.album.as_str()),
                    artist: if meta.artist.is_empty() {
                        None
                    } else {
                        Some(meta.artist.as_str())
                    },
                    cover_url: cover,
                    duration: (meta.duration_ms > 0)
                        .then(|| Duration::from_millis(meta.duration_ms)),
                });
            } else {
                let _ = controls.set_metadata(MediaMetadata::default());
            }
        }

        if meta_changed
            || should_refresh_playback(
                self.last_playback_state,
                self.last_position_ms,
                snap.playback_state,
                snap.position_ms,
            )
        {
            self.last_playback_state = Some(snap.playback_state);
            self.last_position_ms = snap.position_ms;
            let pos = Some(MediaPosition(Duration::from_millis(snap.position_ms)));
            let pb = match snap.playback_state {
                PlaybackState::Playing | PlaybackState::Loading => {
                    MediaPlayback::Playing { progress: pos }
                }
                PlaybackState::Paused => MediaPlayback::Paused { progress: pos },
                PlaybackState::Stopped | PlaybackState::Errored => MediaPlayback::Stopped,
            };
            let _ = controls.set_playback(pb);
        }

        #[cfg(target_os = "macos")]
        if self.last_shuffle != Some(snap.shuffle) {
            self.last_shuffle = Some(snap.shuffle);
            let _ = controls.set_shuffle(Some(snap.shuffle));
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let pct = (snap.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
            if self.last_volume_pct != Some(pct) {
                self.last_volume_pct = Some(pct);
                let _ = controls.set_volume(snap.volume as f64);
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        {
            let _ = self.last_volume_pct;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = self.last_shuffle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deezer_core::models::Track;

    #[test]
    fn metadata_key_detects_resolved_duration_change() {
        let mut tr = Track {
            id: "42".into(),
            name: "Track".into(),
            artists: vec![deezer_core::models::Artist {
                name: "Artist".into(),
                ..Default::default()
            }],
            album_name: "Album".into(),
            duration_ms: 0,
            ..Default::default()
        };
        let snap1 = MediaSyncSnapshot {
            track: Some(tr.clone()),
            playback_state: PlaybackState::Loading,
            position_ms: 0,
            duration_ms: 0,
            volume: 1.0,
            shuffle: false,
        };
        tr.duration_ms = 210_000;
        let snap2 = MediaSyncSnapshot {
            track: Some(tr),
            playback_state: PlaybackState::Playing,
            position_ms: 200,
            duration_ms: 210_000,
            volume: 1.0,
            shuffle: false,
        };
        assert_ne!(
            MetadataKey::from_snapshot(&snap1),
            MetadataKey::from_snapshot(&snap2)
        );
    }

    #[test]
    fn playback_refresh_coalesces_small_ticks_and_catches_seeks() {
        assert!(should_refresh_playback(
            None,
            0,
            PlaybackState::Playing,
            0
        ));
        assert!(!should_refresh_playback(
            Some(PlaybackState::Playing),
            1000,
            PlaybackState::Playing,
            1200
        ));
        assert!(should_refresh_playback(
            Some(PlaybackState::Playing),
            1000,
            PlaybackState::Playing,
            15_000
        ));
        assert!(should_refresh_playback(
            Some(PlaybackState::Playing),
            1000,
            PlaybackState::Paused,
            1000
        ));
    }
}
