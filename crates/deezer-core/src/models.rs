//! Domain models for Deezer entities, stream plans, and quality preferences.

use serde::{Deserialize, Serialize};

use crate::error::{DeezerError, Result};

/// Raw Deezer CDN audio format.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MediaFormat {
    Mp3_64,
    Mp3_128,
    Mp3_256,
    #[default]
    Mp3_320,
    Flac,
    Flac24,
    Mp3Misc,
    Other(String),
}

impl MediaFormat {
    /// Wire identifier used by `https://media.deezer.com/v1/get_url`.
    pub fn as_deezer_str(&self) -> &str {
        match self {
            Self::Mp3_64 => "MP3_64",
            Self::Mp3_128 => "MP3_128",
            Self::Mp3_256 => "MP3_256",
            Self::Mp3_320 => "MP3_320",
            Self::Flac => "FLAC",
            Self::Flac24 => "FLAC_24",
            Self::Mp3Misc => "MP3_MISC",
            Self::Other(s) => s.as_str(),
        }
    }

    /// Parse a wire format string from Deezer's media API.
    pub fn from_deezer_str(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "MP3_64" => Self::Mp3_64,
            "MP3_128" => Self::Mp3_128,
            "MP3_256" => Self::Mp3_256,
            "MP3_320" => Self::Mp3_320,
            "FLAC" => Self::Flac,
            "FLAC_24" => Self::Flac24,
            "MP3_MISC" => Self::Mp3Misc,
            other => Self::Other(other.to_string()),
        }
    }

    /// File extension without leading dot (`"flac"` or `"mp3"`).
    pub fn extension(&self) -> &'static str {
        if self.is_flac() {
            "flac"
        } else {
            "mp3"
        }
    }

    /// True for 16-bit `FLAC` and 24-bit Hi-Res `FLAC_24`.
    pub fn is_flac(&self) -> bool {
        match self {
            Self::Flac | Self::Flac24 => true,
            Self::Other(s) => s.to_ascii_uppercase().contains("FLAC"),
            _ => false,
        }
    }

    /// True specifically for 24-bit Hi-Res `FLAC_24`.
    pub fn is_hi_res(&self) -> bool {
        matches!(self, Self::Flac24)
    }

    /// Short bitrate/format token suitable for `%bitrate%` filename templates.
    pub fn bitrate_token(&self) -> &str {
        match self {
            Self::Mp3_64 => "64",
            Self::Mp3_128 => "128",
            Self::Mp3_256 => "256",
            Self::Mp3_320 => "320",
            Self::Flac => "FLAC",
            Self::Flac24 => "FLAC24",
            Self::Mp3Misc => "MP3",
            Self::Other(s) => s.as_str(),
        }
    }

    /// Human-readable label for UI badges.
    pub fn human_label(&self) -> String {
        match self {
            Self::Flac24 => "FLAC · Hi-Res 24-bit".to_string(),
            Self::Flac => "FLAC · lossless".to_string(),
            Self::Mp3_320 => "MP3 · 320 kbps".to_string(),
            Self::Mp3_256 => "MP3 · 256 kbps".to_string(),
            Self::Mp3_128 => "MP3 · 128 kbps".to_string(),
            Self::Mp3_64 => "MP3 · 64 kbps".to_string(),
            Self::Mp3Misc => "MP3".to_string(),
            Self::Other(s) => s.clone(),
        }
    }
}

impl std::fmt::Display for MediaFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_deezer_str())
    }
}

/// Preferred audio quality for streaming and local offline downloads.
///
/// Defaults to [`AudioQuality::Mp3_320`] (320 kbps `.mp3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AudioQuality {
    /// 128 kbps MP3.
    Mp3_128,
    /// 320 kbps MP3 (default).
    #[default]
    Mp3_320,
    /// Lossless FLAC (16-bit/44.1 kHz, or 24-bit `FLAC_24` when available on the track).
    Flac,
    /// Hi-Res 24-bit FLAC (`FLAC_24`, up to 24-bit/192 kHz).
    Flac24,
}

impl AudioQuality {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mp3_128 => "MP3_128",
            Self::Mp3_320 => "MP3_320",
            Self::Flac => "FLAC",
            Self::Flac24 => "FLAC_24",
        }
    }
}

/// Alias used by the offline downloader configuration (defaults to `Mp3_320`).
pub type DownloadQuality = AudioQuality;

/// Per-format byte sizes reported by Deezer's `song.getData` (`FILESIZE_*` fields).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSizes {
    pub mp3_64: u64,
    pub mp3_128: u64,
    pub mp3_320: u64,
    pub flac: u64,
    pub flac_24: u64,
}

impl FileSizes {
    pub fn has_mp3_128(&self) -> bool {
        self.mp3_128 > 0
    }

    pub fn has_mp3_320(&self) -> bool {
        self.mp3_320 > 0
    }

    pub fn has_flac(&self) -> bool {
        self.flac > 0
    }

    /// True when the track reports a hi-res (24-bit) FLAC master (`FILESIZE_FLAC_24 > 0`).
    pub fn has_hi_res(&self) -> bool {
        self.flac_24 > 0
    }
}

/// Build the ordered list of formats to request from `media.deezer.com/v1/get_url`.
///
/// Mirrors `deemix-remastered/electron/services/deezerFormats.ts` combined with
/// OpenDeezer's account-entitlement guards:
/// - `FLAC_24` is only requested when `sizes.has_hi_res()` (`FILESIZE_FLAC_24 > 0`)
///   and `allow_hifi` is true.
/// - With `bitrate_fallback == false`, returns [`DeezerError::PreferredBitrateNotFound`]
///   when the requested tier is unavailable on the track or account.
/// - When `include_streaming_low_fallbacks` is true (playback path), appends
///   `MP3_64` and `MP3_MISC` after `MP3_128` for free/legacy tracks.
pub fn build_format_chain(
    quality: AudioQuality,
    bitrate_fallback: bool,
    sizes: &FileSizes,
    allow_hq: bool,
    allow_hifi: bool,
    include_streaming_low_fallbacks: bool,
) -> Result<Vec<MediaFormat>> {
    let mut chain = Vec::with_capacity(6);

    match quality {
        AudioQuality::Flac24 => {
            if bitrate_fallback {
                if allow_hifi {
                    if sizes.has_hi_res() {
                        chain.push(MediaFormat::Flac24);
                    }
                    chain.push(MediaFormat::Flac);
                }
                if allow_hq {
                    chain.push(MediaFormat::Mp3_320);
                }
                chain.push(MediaFormat::Mp3_128);
            } else {
                if !allow_hifi || !sizes.has_hi_res() {
                    return Err(DeezerError::PreferredBitrateNotFound {
                        requested: "FLAC_24".to_string(),
                    });
                }
                chain.push(MediaFormat::Flac24);
            }
        }
        AudioQuality::Flac => {
            if bitrate_fallback {
                if allow_hifi {
                    if sizes.has_hi_res() {
                        chain.push(MediaFormat::Flac24);
                    }
                    chain.push(MediaFormat::Flac);
                }
                if allow_hq {
                    chain.push(MediaFormat::Mp3_320);
                }
                chain.push(MediaFormat::Mp3_128);
            } else {
                if !allow_hifi {
                    return Err(DeezerError::PreferredBitrateNotFound {
                        requested: "FLAC".to_string(),
                    });
                }
                if sizes.has_hi_res() {
                    chain.push(MediaFormat::Flac24);
                }
                if sizes.has_flac() {
                    chain.push(MediaFormat::Flac);
                }
                if chain.is_empty() {
                    return Err(DeezerError::PreferredBitrateNotFound {
                        requested: "FLAC".to_string(),
                    });
                }
            }
        }
        AudioQuality::Mp3_320 => {
            if bitrate_fallback {
                if allow_hq {
                    chain.push(MediaFormat::Mp3_320);
                }
                chain.push(MediaFormat::Mp3_128);
            } else {
                if !allow_hq || !sizes.has_mp3_320() {
                    return Err(DeezerError::PreferredBitrateNotFound {
                        requested: "MP3_320".to_string(),
                    });
                }
                chain.push(MediaFormat::Mp3_320);
            }
        }
        AudioQuality::Mp3_128 => {
            chain.push(MediaFormat::Mp3_128);
        }
    }

    if include_streaming_low_fallbacks && bitrate_fallback {
        chain.push(MediaFormat::Mp3_64);
        chain.push(MediaFormat::Mp3Misc);
    }

    Ok(chain)
}

/// Logged-in user's account and entitlement summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub user_id: String,
    pub name: String,
    #[serde(default)]
    pub picture: String,
    pub offer: String,
    pub can_hq: bool,
    pub can_hifi: bool,
    pub premium: bool,
    #[serde(default)]
    pub family_enabled: bool,
    pub logged_in: bool,
}

impl Account {
    /// Square avatar URL on Deezer's CDN, or empty string if no picture hash is set.
    pub fn picture_url(&self, size: u32) -> String {
        if self.picture.is_empty() {
            return String::new();
        }
        format!(
            "https://e-cdns-images.dzcdn.net/images/user/{}/{size}x{size}-000000-80-0-0.jpg",
            self.picture
        )
    }
}

/// One member profile on a Deezer Family plan (`deezer.getChildAccounts`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub user_id: String,
    pub name: String,
    pub picture: String,
    pub is_kid: bool,
    pub is_admin: bool,
    pub current: bool,
}

impl Profile {
    /// Square avatar URL on Deezer's CDN, or empty string if no picture hash is set.
    pub fn picture_url(&self, size: u32) -> String {
        if self.picture.is_empty() {
            return String::new();
        }
        format!(
            "https://e-cdns-images.dzcdn.net/images/user/{}/{size}x{size}-000000-80-0-0.jpg",
            self.picture
        )
    }
}

/// Track or album artist credit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artist {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Rich track metadata supporting both playback UI and Deemix-style tagging.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub name: String,
    pub duration_ms: u64,
    pub artists: Vec<Artist>,
    #[serde(default)]
    pub contributors: Vec<Artist>,
    #[serde(default)]
    pub album_id: String,
    pub album_name: String,
    #[serde(default)]
    pub album_artist: String,
    pub artwork_url: String,
    #[serde(default)]
    pub artwork_md5: String,
    pub explicit: bool,
    #[serde(default)]
    pub isrc: String,
    #[serde(default)]
    pub bpm: Option<f64>,
    #[serde(default)]
    pub gain_db: Option<f64>,
    #[serde(default)]
    pub track_number: u32,
    #[serde(default)]
    pub track_total: u32,
    #[serde(default)]
    pub disc_number: u32,
    #[serde(default)]
    pub disc_total: u32,
    #[serde(default)]
    pub release_date: String,
    #[serde(default)]
    pub year: String,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub upc: String,
    #[serde(default)]
    pub copyright: String,
    #[serde(default)]
    pub record_type: String,
    #[serde(default)]
    pub file_sizes: FileSizes,
    /// Unix epoch timestamp (seconds) when the track was added to a playlist or favourites, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<i64>,
}

impl Track {
    /// Primary artist names joined by `", "`.
    pub fn artist_line(&self) -> String {
        self.artists
            .iter()
            .map(|a| a.name.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Deduplicated contributors (Main + Featured) joined by `sep`, falling back
    /// to [`Self::artists`] when `contributors` is empty.
    pub fn contributors_line(&self, sep: &str) -> String {
        let source = if !self.contributors.is_empty() {
            &self.contributors
        } else {
            &self.artists
        };
        let mut seen = Vec::<String>::new();
        let mut out = Vec::<&str>::new();
        for a in source {
            let trimmed = a.name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if !seen.contains(&lower) {
                seen.push(lower);
                out.push(trimmed);
            }
        }
        out.join(sep)
    }

    /// Album artist, falling back to the primary artist name.
    pub fn effective_album_artist(&self) -> &str {
        if !self.album_artist.trim().is_empty() {
            self.album_artist.trim()
        } else if let Some(first) = self.artists.first() {
            first.name.trim()
        } else {
            ""
        }
    }

    /// 4-digit release year from `year` or `release_date` (`YYYY-MM-DD`).
    pub fn effective_year(&self) -> String {
        if self.year.len() >= 4 && self.year.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()) {
            return self.year[..4].to_string();
        }
        year_from_date(&self.release_date)
    }

    /// Deezer-to-ReplayGain track gain string (`-(gain + 18.4)` formatted to 2
    /// decimal places + `" dB"`), matching Deemix's exact formula.
    pub fn replay_gain_string(&self) -> Option<String> {
        self.gain_db.map(replay_gain_string)
    }
}

/// Compute Deemix-compatible `REPLAYGAIN_TRACK_GAIN` string from Deezer's `GAIN` value.
pub fn replay_gain_string(gain_db: f64) -> String {
    if !gain_db.is_finite() {
        return String::new();
    }
    let val = -(gain_db + 18.4);
    // Avoid "-0.00 dB" for exact -18.4 input.
    let clean = if val.abs() < 0.0005 { 0.0 } else { val };
    format!("{clean:.2} dB")
}

/// Extract a 4-digit release year from an ISO date string (`"2021-06-15"` -> `"2021"`).
pub fn year_from_date(date: &str) -> String {
    let bytes = date.as_bytes();
    if bytes.len() >= 4 && bytes[..4].iter().all(|b| b.is_ascii_digit()) {
        date[..4].to_string()
    } else {
        String::new()
    }
}

/// Map Deezer `record_type` (`album`/`single`/`ep`/`compile`) to MusicBrainz `RELEASETYPE`.
pub fn map_release_type(record_type: &str) -> Option<&'static str> {
    match record_type.trim().to_ascii_lowercase().as_str() {
        "album" => Some("Album"),
        "single" => Some("Single"),
        "ep" => Some("EP"),
        "compile" | "compilation" => Some("Compilation"),
        _ => None,
    }
}

/// Album metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artists: Vec<Artist>,
    pub artwork_url: String,
    #[serde(default)]
    pub artwork_md5: String,
    #[serde(default)]
    pub upc: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub record_type: String,
    #[serde(default)]
    pub release_date: String,
    #[serde(default)]
    pub nb_tracks: u32,
    #[serde(default)]
    pub genres: Vec<String>,
}

/// Artist profile summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistInfo {
    pub id: String,
    pub name: String,
    pub artwork_url: String,
    pub nb_fans: u64,
}

/// Complete artist page payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArtistPage {
    pub artist: ArtistInfo,
    pub top: Vec<Track>,
    pub albums: Vec<Album>,
    pub related: Vec<ArtistInfo>,
}

/// Visibility / collaboration mode of a Deezer playlist (`STATUS` field in GW API).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistStatus {
    #[default]
    Public = 0,
    Private = 1,
    Collaborative = 2,
}

impl PlaylistStatus {
    pub const ALL: [Self; 3] = [Self::Public, Self::Private, Self::Collaborative];

    pub const fn as_gw_code(self) -> u8 {
        self as u8
    }

    pub const fn from_gw_code(code: u64) -> Self {
        match code {
            1 => Self::Private,
            2 => Self::Collaborative,
            _ => Self::Public,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Public => "Public",
            Self::Private => "Private",
            Self::Collaborative => "Collaborative",
        }
    }
}

/// Playlist summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub owner: String,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub is_loved_track: bool,
    #[serde(default)]
    pub status: PlaylistStatus,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub date_mod: String,
    pub track_count: u32,
    pub artwork_url: String,
}

impl Playlist {
    /// True when `user_id` owns this playlist and it is NOT the protected
    /// special "Loved tracks" playlist.
    pub fn is_editable_by(&self, user_id: &str) -> bool {
        !self.is_loved_track && !user_id.is_empty() && self.owner_id == user_id
    }
}

/// SmartTracklist summary (`deezer.pageSmartTracklist`, e.g. "My top November",
/// "Electro Pop"). SmartTracklists are read-only, server-generated mixes rather
/// than user playlists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartTracklist {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub label: String,
    pub track_count: u32,
    pub duration_ms: u64,
    pub artwork_url: String,
    #[serde(default)]
    pub artwork_md5: String,
}

/// Public REST `/chart` response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Chart {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<ArtistInfo>,
    pub playlists: Vec<Playlist>,
}

/// Podcast show summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Podcast {
    pub id: String,
    pub name: String,
    pub description: String,
    pub artwork_url: String,
    pub episode_count: u32,
}

/// One container/item in Deezer's synced Homepage "Recently played" carousel
/// (`pipe.deezer.com/api` `me.recentlyPlayed` union `RecentlyPlayedContent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecentlyPlayedItem {
    Album {
        album: Album,
        #[serde(default)]
        explicit: bool,
    },
    Playlist(Playlist),
    Artist(ArtistInfo),
    Podcast(Podcast),
    Flow {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        artwork_url: String,
    },
}

impl RecentlyPlayedItem {
    pub fn kind_key(&self) -> &'static str {
        match self {
            Self::Album { .. } => "album",
            Self::Playlist(_) => "playlist",
            Self::Artist(_) => "artist",
            Self::Podcast(_) => "podcast",
            Self::Flow { .. } => "flow",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Album { album, .. } => &album.id,
            Self::Playlist(p) => &p.id,
            Self::Artist(a) => &a.id,
            Self::Podcast(p) => &p.id,
            Self::Flow { id, .. } => id,
        }
    }

    pub fn dedup_key(&self) -> (&'static str, &str) {
        (self.kind_key(), self.id())
    }
}

/// One item inside a personalized Homepage section carousel
/// (`dynamicPage(uri: "home")` / `madeForMe` / `recommendations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeFeedItem {
    Album {
        album: Album,
        #[serde(default)]
        explicit: bool,
    },
    Playlist {
        playlist: Playlist,
        #[serde(default)]
        fans_count: u64,
        #[serde(default)]
        subtitle: String,
    },
    Artist(ArtistInfo),
    Podcast(Podcast),
    SmartTracklist {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        artwork_url: String,
    },
    Flow {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        artwork_url: String,
    },
}

/// One auto-generated Homepage carousel section below Flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeSection {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub items: Vec<HomeFeedItem>,
}

/// Playback container context reported to Deezer (`gw log.listen` `ctxt`),
/// allowing official Deezer's Homepage "Recently played" carousel to reflect
/// Albums, Playlists, Favourite tracks, Artists, Podcasts, and Flow played in `deezrs`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlayContext {
    #[default]
    Unknown,
    Album(String),
    Playlist(String),
    Favorites(String),
    Artist(String),
    Podcast(String),
    Flow(String),
    Track(String),
}

impl PlayContext {
    /// Wire `(ctxt.t, ctxt.id)` pair matching official Deezer web client `log.listen`.
    pub fn to_gw_ctxt<'a>(&'a self, fallback_track_id: &'a str) -> (&'static str, &'a str) {
        match self {
            Self::Album(id) if !id.is_empty() => ("album_page", id.as_str()),
            Self::Playlist(id) if !id.is_empty() => ("playlist_page", id.as_str()),
            Self::Favorites(uid) if !uid.is_empty() => ("loved", uid.as_str()),
            Self::Artist(id) if !id.is_empty() => ("artist_top", id.as_str()),
            Self::Podcast(id) if !id.is_empty() => ("show_page", id.as_str()),
            Self::Flow(id) => ("flow", if id.is_empty() { "0" } else { id.as_str() }),
            Self::Track(id) if !id.is_empty() => ("dynamic_page_track", id.as_str()),
            _ => ("dynamic_page_track", fallback_track_id),
        }
    }
}

/// Podcast episode (streams as unencrypted MP3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub id: String,
    pub title: String,
    pub description: String,
    pub artwork_url: String,
    pub duration_ms: u64,
    pub release_date: String,
    pub podcast_name: String,
}

impl Episode {
    /// Adapt an episode into a `Track` for unified queue/now-playing handling.
    pub fn as_track(&self) -> Track {
        Track {
            id: self.id.clone(),
            name: self.title.clone(),
            duration_ms: self.duration_ms,
            artists: vec![Artist {
                id: String::new(),
                name: self.podcast_name.clone(),
                role: None,
            }],
            album_name: self.podcast_name.clone(),
            artwork_url: self.artwork_url.clone(),
            release_date: self.release_date.clone(),
            year: year_from_date(&self.release_date),
            ..Default::default()
        }
    }
}

/// One time-synced lyric line (`time_ms` is start offset in milliseconds).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_ms: i64,
    pub text: String,
}

/// Track lyrics (plain text + optional time-synced lines).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub plain: String,
    pub synced: Vec<LyricLine>,
}

impl Lyrics {
    /// True when time-synced lyrics lines are present.
    pub fn is_synced(&self) -> bool {
        !self.synced.is_empty()
    }

    /// Format synced lyrics as standard `.lrc` (`[mm:ss.xx] line`).
    pub fn to_lrc(&self) -> Option<String> {
        if self.synced.is_empty() {
            return None;
        }
        let mut out = String::new();
        for line in &self.synced {
            let ms = line.time_ms.max(0) as u64;
            let mins = ms / 60_000;
            let secs = (ms % 60_000) / 1_000;
            let centis = (ms % 1_000) / 10;
            out.push_str(&format!("[{mins:02}:{secs:02}.{centis:02}] {}\n", line.text));
        }
        Some(out)
    }
}

/// Aggregated search results across all four Deezer entity types.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<ArtistInfo>,
    pub playlists: Vec<Playlist>,
}

/// Options controlling `DeezerClient::prepare_stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareStreamOptions {
    /// Override quality; `None` uses the client's configured quality (defaults to `Mp3_320`).
    pub quality: Option<AudioQuality>,
    /// Allow falling back to lower bitrates (e.g. `MP3_320 -> MP3_128`). Defaults to `true`.
    pub bitrate_fallback: bool,
    /// Try public REST `/track/isrc:{isrc}` alternate release when the requested track has no full media.
    pub isrc_fallback: bool,
    /// Allow falling back to the unencrypted 30-second preview (true for playback, false for download).
    pub allow_preview_fallback: bool,
    /// Optional ISRC hint when caller already knows it (saves an extra lookup).
    pub isrc_hint: Option<String>,
}

impl Default for PrepareStreamOptions {
    fn default() -> Self {
        Self {
            quality: None,
            bitrate_fallback: true,
            isrc_fallback: false,
            allow_preview_fallback: true,
            isrc_hint: None,
        }
    }
}

impl PrepareStreamOptions {
    /// Preset for Deemix-style local downloads (defaults to `MP3_320`, forbids 30s previews).
    pub fn for_download(
        quality: DownloadQuality,
        bitrate_fallback: bool,
        isrc_fallback: bool,
    ) -> Self {
        Self {
            quality: Some(quality),
            bitrate_fallback,
            isrc_fallback,
            allow_preview_fallback: false,
            isrc_hint: None,
        }
    }
}

/// Resolved CDN URL and decryption parameters for streaming or downloading a track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamPlan {
    /// Signed CDN URL (empty string when sourced directly from `MediaCache`).
    pub cdn_url: String,
    /// Media track ID used for Blowfish key derivation and cache keying.
    /// May differ from `requested_track_id` when Deezer's `FALLBACK` or ISRC substitution applied.
    pub track_id: String,
    /// Originally requested track ID.
    pub requested_track_id: String,
    /// Actual resolved media format (e.g. `MP3_320`, `FLAC`, `FLAC_24`).
    pub format: MediaFormat,
    /// Track ReplayGain in dB (0.0 if unknown).
    pub gain_db: f64,
    /// True for Blowfish `BF_CBC_STRIPE` streams; false for plain streams (previews/podcasts).
    pub encrypted: bool,
    /// True when this plan points to Deezer's public 30-second preview clip.
    pub preview: bool,
    /// True when resolved through a `FALLBACK` or ISRC alternate release.
    pub substituted: bool,
    /// File sizes reported by `song.getData` for the resolved track.
    #[serde(default)]
    pub file_sizes: FileSizes,
}

impl StreamPlan {
    /// Canonical `MediaCache` key (`"<track_id>.<FORMAT>"`).
    pub fn cache_key(&self) -> String {
        format!("{}.{}", self.track_id, self.format.as_deezer_str())
    }
}

/// Extract a numeric Deezer track ID from `"deezer:track:123"`, a Deezer URL, or `"123"`.
/// Returns `None` when no valid ID is present.
pub fn track_id_of(uri: &str) -> Option<String> {
    let mut s = uri.trim();
    if let Some(idx) = s.find(['?', '#']) {
        s = &s[..idx];
    }
    s = s.trim_end_matches('/');
    if let Some(idx) = s.rfind([':', '/']) {
        s = &s[idx + 1..];
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(s.to_string())
}

/// Empty-cover placeholder MD5 returned by Deezer when a playlist has no artwork.
const EMPTY_PICTURE_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";

/// Build a Deezer CDN image URL from an MD5 hash and picture kind (`"cover"`,
/// `"playlist"`, `"artist"`, `"user"`, ...).
pub fn picture_url_from_md5(picture_type: &str, md5: &str, size: u32) -> String {
    let trimmed = md5.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(EMPTY_PICTURE_MD5) {
        return String::new();
    }
    let kind = picture_type.trim();
    let kind = if kind.is_empty()
        || !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        "cover"
    } else {
        kind
    };
    format!("https://e-cdns-images.dzcdn.net/images/{kind}/{trimmed}/{size}x{size}-000000-80-0-0.jpg")
}

/// Build a Deezer cover art URL from an MD5 hash and square pixel dimension.
pub fn cover_url_from_md5(md5: &str, size: u32) -> String {
    picture_url_from_md5("cover", md5, size)
}

/// Upgrade a Deezer artwork URL (typically 250x250) to a target size (e.g. 500 or 1000).
pub fn upgrade_artwork_url(url: &str, target_size: u32) -> String {
    if url.is_empty() {
        return String::new();
    }
    let size_token = format!("{target_size}x{target_size}");
    for old in [
        "250x250-000000-80-0-0.jpg",
        "250x250",
        "120x120",
        "56x56",
        "80x80",
    ] {
        if url.contains(old) {
            let rep = if old.contains("000000") {
                format!("{size_token}-000000-80-0-0.jpg")
            } else {
                size_token
            };
            return url.replacen(old, &rep, 1);
        }
    }
    url.to_string()
}

/// Layout hint for a Deezer channel/explore page section.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExploreLayout {
    #[default]
    HorizontalGrid,
    LargeCard,
    Grid,
}

/// Channel/genre tile in Deezer Explore & channel pages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExploreChannelTile {
    pub id: String,
    pub title: String,
    pub target: String,
    pub background_color: Option<String>,
    pub artwork_url: String,
}

/// Item inside an [`ExploreSection`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExploreItem {
    Channel(ExploreChannelTile),
    Playlist {
        playlist: Playlist,
        subtitle: String,
    },
    Album {
        album: Album,
        subtitle: String,
    },
    Podcast(Podcast),
    Track(Box<Track>),
}

/// Section from Deezer's `channels/explore/explore-tab` or `/channels/<slug>` page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExploreSection {
    pub id: String,
    pub title: Option<String>,
    pub layout: ExploreLayout,
    pub items: Vec<ExploreItem>,
}

/// Parsed Deezer Explore or Channel page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExplorePage {
    pub title: String,
    pub sections: Vec<ExploreSection>,
}
