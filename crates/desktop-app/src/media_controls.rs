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

/// Optional OS media-controls bridge (degrades cleanly to a no-op if unavailable).
pub struct DesktopMediaControls {
    inner: Option<MediaControls>,
    last_track_id: Option<String>,
}

impl DesktopMediaControls {
    pub fn new(cmd_tx: mpsc::UnboundedSender<MediaCommand>) -> Self {
        let config = PlatformConfig {
            dbus_name: "org.opendeezer.deezrs",
            display_name: "deezrs",
            hwnd: None,
        };

        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!("OS media controls unavailable: {err:?}");
                return Self {
                    inner: None,
                    last_track_id: None,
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
                last_track_id: None,
            };
        }

        Self {
            inner: Some(controls),
            last_track_id: None,
        }
    }

    pub fn apply_snapshot(&mut self, snap: &MediaSyncSnapshot) {
        let Some(ref mut controls) = self.inner else {
            return;
        };

        let next_id = snap.track.as_ref().map(|t| t.id.clone());
        if next_id != self.last_track_id {
            self.last_track_id = next_id;
            if let Some(ref tr) = snap.track {
                let artist = tr.artist_line();
                let cover = if tr.artwork_url.is_empty() {
                    None
                } else {
                    Some(tr.artwork_url.as_str())
                };
                let _ = controls.set_metadata(MediaMetadata {
                    title: Some(tr.name.as_str()),
                    album: Some(tr.album_name.as_str()),
                    artist: if artist.is_empty() {
                        None
                    } else {
                        Some(artist.as_str())
                    },
                    cover_url: cover,
                    duration: if snap.duration_ms > 0 {
                        Some(Duration::from_millis(snap.duration_ms))
                    } else if tr.duration_ms > 0 {
                        Some(Duration::from_millis(tr.duration_ms))
                    } else {
                        None
                    },
                });
            } else {
                let _ = controls.set_metadata(MediaMetadata::default());
            }
        }

        let pos = Some(MediaPosition(Duration::from_millis(snap.position_ms)));
        let pb = match snap.playback_state {
            PlaybackState::Playing | PlaybackState::Loading => MediaPlayback::Playing { progress: pos },
            PlaybackState::Paused => MediaPlayback::Paused { progress: pos },
            PlaybackState::Stopped | PlaybackState::Errored => MediaPlayback::Stopped,
        };
        let _ = controls.set_playback(pb);

        #[cfg(target_os = "macos")]
        let _ = controls.set_shuffle(Some(snap.shuffle));

        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = controls.set_volume(snap.volume as f64);
    }
}
