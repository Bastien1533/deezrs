//! JSON wire DTOs matching Go `OpenDeezer/internal/control` and `internal/discovery`
//! field names (camelCase JSON) verbatim.

use deezer_core::models::{Artist, Track};
use serde::{Deserialize, Serialize};

/// Discovered OpenDeezer instance on the LAN or loopback.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub addr: String,
    pub client: String,
    pub version: String,
}

/// Advertised identity answered on each `OPENDEEZER_DISCOVER_v1` probe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvertiseInfo {
    pub name: String,
    pub client: String,
    pub version: String,
}

/// Controlled instance's Deezer identity snapshot (`accountID` stays private).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectAccount {
    pub user_id: String,
    pub name: String,
    pub offer: String,
}

/// Wire track representation inside [`ControlState`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(rename = "artistId", default, skip_serializing_if = "String::is_empty")]
    pub artist_id: String,
    pub album: String,
    pub explicit: bool,
    #[serde(rename = "durationMs")]
    pub duration_ms: i64,
    #[serde(rename = "artworkUrl", default, skip_serializing_if = "String::is_empty")]
    pub artwork_url: String,
}

impl From<&Track> for ControlTrack {
    fn from(t: &Track) -> Self {
        let first_artist_id = t
            .artists
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_default();
        Self {
            id: t.id.clone(),
            title: t.name.clone(),
            artist: t.artist_line(),
            artist_id: first_artist_id,
            album: t.album_name.clone(),
            explicit: t.explicit,
            duration_ms: t.duration_ms as i64,
            artwork_url: t.artwork_url.clone(),
        }
    }
}

impl From<&ControlTrack> for Track {
    fn from(t: &ControlTrack) -> Self {
        let artists = if t.artist.is_empty() && t.artist_id.is_empty() {
            Vec::new()
        } else {
            vec![Artist {
                id: t.artist_id.clone(),
                name: t.artist.clone(),
                role: None,
            }]
        };
        Track {
            id: t.id.clone(),
            name: t.title.clone(),
            duration_ms: t.duration_ms.max(0) as u64,
            album_name: t.album.clone(),
            explicit: t.explicit,
            artwork_url: t.artwork_url.clone(),
            artists,
            ..Default::default()
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

/// Complete playback snapshot returned by `GET /status` and command endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlState {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<ControlTrack>,
    #[serde(rename = "positionMs")]
    pub position_ms: i64,
    #[serde(rename = "durationMs")]
    pub duration_ms: i64,
    pub volume: f64,
    pub repeat: String,
    pub shuffle: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<ControlTrack>,
    #[serde(
        rename = "sleepActive",
        default,
        skip_serializing_if = "is_false"
    )]
    pub sleep_active: bool,
    #[serde(
        rename = "sleepEndOfTrack",
        default,
        skip_serializing_if = "is_false"
    )]
    pub sleep_end_of_track: bool,
    #[serde(
        rename = "sleepRemainingMs",
        default,
        skip_serializing_if = "is_zero_i64"
    )]
    pub sleep_remaining_ms: i64,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            state: "stopped".to_string(),
            track: None,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.85,
            repeat: "off".to_string(),
            shuffle: false,
            format: String::new(),
            queue: Vec::new(),
            sleep_active: false,
            sleep_end_of_track: false,
            sleep_remaining_ms: 0,
        }
    }
}

/// SSE `"finished"` event payload (natural end-of-track only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishedEvent {
    #[serde(rename = "trackId")]
    pub track_id: String,
}

/// Equalizer snapshot returned by `GET /eq` and `POST /eq`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EqState {
    pub enabled: bool,
    pub mono: bool,
    #[serde(rename = "preampDb")]
    pub preamp_db: f64,
    #[serde(rename = "gainsDb")]
    pub gains_db: Vec<f64>,
    pub preset: String,
    pub bands: Vec<f64>,
    pub presets: Vec<String>,
}

/// Unauthenticated capability discovery response returned by `GET /whoami`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whoami {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub offer: String,
    pub auth: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    pub commands: Vec<String>,
}

/// Tagged SSE event delivered by `GET /events`.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlEvent {
    State(Box<ControlState>),
    Finished(FinishedEvent),
}

/// Request envelope for `POST /pair`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub code: String,
}

/// Response payload from successful `POST /pair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairResponse {
    pub token: String,
    pub id: String,
}
