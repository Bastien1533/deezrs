//! Async Deezer API client (GW-light, Media API, and Public REST).
//!
//! Uses `reqwest` with pure-Rust `rustls-tls` (strictly zero OpenSSL / C TLS).
//! Supports ARL cookie login, Family profile switching (`user.loginMulti`),
//! automatic one-shot re-login on stale `TOKEN` responses, concurrent search,
//! paginated browse/library endpoints, lyrics, podcasts, and resilient stream
//! resolution defaulting to `MP3_320` with `MP3_128`/`FLAC`/`FLAC_24`,
//! `FALLBACK` hops, ISRC substitution, and 30-second preview fallback.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, COOKIE, SET_COOKIE, USER_AGENT};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, info};
use url::form_urlencoded;

use crate::error::{DeezerError, Result};
use crate::models::{
    Account, Album, Artist, ArtistInfo, ArtistPage, AudioQuality, Chart, Episode, FileSizes,
    LyricLine, Lyrics, MediaFormat, Playlist, Podcast, PrepareStreamOptions, Profile,
    SearchResults, SmartTracklist, StreamPlan, Track, build_format_chain, cover_url_from_md5,
    picture_url_from_md5, track_id_of, year_from_date,
};

pub const DEFAULT_GW_URL: &str = "https://www.deezer.com/ajax/gw-light.php";
pub const DEFAULT_MEDIA_URL: &str = "https://media.deezer.com/v1/get_url";
pub const DEFAULT_REST_URL: &str = "https://api.deezer.com";
pub const DEFAULT_AUTH_URL: &str = "https://auth.deezer.com/login/arl?jo=p&rto=c&i=c";
pub const DEFAULT_PIPE_URL: &str = "https://pipe.deezer.com/api";
pub const DEFAULT_LIVE_WS_URL: &str = "wss://live.deezer.com/ws/";
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 OpenDeezer/0.1";

const ALBUM_PAGE_SIZE: usize = 100;
const GW_PAGE_SIZE: usize = 200;
const SONG_LIST_BATCH_SIZE: usize = 100;
const PLAYLIST_PAGE_SIZE: usize = 100;
const FAVORITE_ARTISTS_PAGE_SIZE: usize = 500;
const MAX_TRACKS: usize = 5000;
const MAX_REPLACEMENT_HOPS: usize = 3;

/// Base URLs for Deezer endpoints (overridable for local HTTP-mock tests).
#[derive(Debug, Clone)]
pub struct DeezerEndpoints {
    pub gw_url: String,
    pub media_url: String,
    pub rest_url: String,
    pub auth_url: String,
    pub pipe_url: String,
    pub live_ws_url: String,
}

impl Default for DeezerEndpoints {
    fn default() -> Self {
        Self {
            gw_url: DEFAULT_GW_URL.to_string(),
            media_url: DEFAULT_MEDIA_URL.to_string(),
            rest_url: DEFAULT_REST_URL.to_string(),
            auth_url: DEFAULT_AUTH_URL.to_string(),
            pipe_url: DEFAULT_PIPE_URL.to_string(),
            live_ws_url: DEFAULT_LIVE_WS_URL.to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Session {
    sid: String,
    api_token: String,
    user_token: String,
    license_token: String,
    user_id: String,
    user_name: String,
    offer_name: String,
    loved_tracks_id: String,
    can_hq: bool,
    can_hifi: bool,
}

/// Async Deezer client holding an ARL-authenticated session.
pub struct DeezerClient {
    arl: String,
    http: reqwest::Client,
    endpoints: DeezerEndpoints,
    quality: RwLock<AudioQuality>,
    profile_id: RwLock<Option<String>>,
    login_lock: AsyncMutex<()>,
    session: RwLock<Session>,
}

impl std::fmt::Debug for DeezerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeezerClient")
            .field("logged_in", &self.is_logged_in())
            .field("user_id", &self.user_id())
            .field("quality", &self.quality())
            .finish()
    }
}

impl DeezerClient {
    /// Build a new client for the given ARL token (not yet logged in).
    ///
    /// Stream quality defaults to [`AudioQuality::Mp3_320`].
    pub fn new(arl: impl Into<String>) -> Result<Self> {
        Self::with_endpoints(arl, DeezerEndpoints::default())
    }

    /// Build a client pointing at custom endpoints (primarily for local HTTP-mock tests).
    pub fn with_endpoints(arl: impl Into<String>, endpoints: DeezerEndpoints) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(DeezerError::from_reqwest)?;

        Ok(Self {
            arl: arl.into().trim().to_string(),
            http,
            endpoints,
            quality: RwLock::new(AudioQuality::default()),
            profile_id: RwLock::new(None),
            login_lock: AsyncMutex::new(()),
            session: RwLock::new(Session::default()),
        })
    }

    /// Expose the shared `reqwest::Client` (rustls-tls) for CDN/artwork transfers.
    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Configured endpoint URLs (GW, Media, REST, Auth, Pipe GraphQL).
    pub fn endpoints(&self) -> &DeezerEndpoints {
        &self.endpoints
    }

    /// Current session Cookie header (`arl=...` plus `sid=...` when logged in).
    /// Used internally by `DeezerPipeQueueBackend` to exchange ARL for a Pipe JWT.
    pub(crate) fn auth_cookie_header(&self) -> String {
        let sid = self.session.read().expect("session lock poisoned").sid.clone();
        self.session_cookie(&sid)
    }

    /// True if an ARL cookie token was provided to this client.
    pub(crate) fn has_arl(&self) -> bool {
        !self.arl.is_empty()
    }

    /// `USER_TOKEN` returned by `deezer.getUserData` (used for `wss://live.deezer.com/ws/{USER_TOKEN}`).
    pub(crate) fn user_token(&self) -> String {
        self.session
            .read()
            .expect("session lock poisoned")
            .user_token
            .clone()
    }

    /// Construct a [`crate::pipe::DeezerPipeQueueBackend`] bound to this client's session.
    pub fn pipe_queue_backend(self: &Arc<Self>) -> crate::pipe::DeezerPipeQueueBackend {
        crate::pipe::DeezerPipeQueueBackend::new(Arc::clone(self))
    }

    /// Fetch raw bytes (e.g., cover artwork) over the shared pure-Rust `rustls` client.
    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        if url.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty URL".into()));
        }
        let resp = self
            .http
            .get(url)
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("GET {url} returned HTTP {}", status.as_u16()),
            });
        }
        Ok(bytes.to_vec())
    }

    /// Configured preferred quality (defaults to [`AudioQuality::Mp3_320`]).
    pub fn quality(&self) -> AudioQuality {
        *self.quality.read().expect("quality lock poisoned")
    }

    /// Update the preferred stream quality.
    pub fn set_quality(&self, quality: AudioQuality) {
        *self.quality.write().expect("quality lock poisoned") = quality;
    }

    /// True after [`Self::login`] succeeds.
    pub fn is_logged_in(&self) -> bool {
        !self
            .session
            .read()
            .expect("session lock poisoned")
            .api_token
            .is_empty()
    }

    /// Numeric Deezer user ID (empty before login).
    pub fn user_id(&self) -> String {
        self.session
            .read()
            .expect("session lock poisoned")
            .user_id
            .clone()
    }

    /// Special "Loved tracks" playlist ID if reported by `deezer.getUserData`.
    pub fn loved_tracks_id(&self) -> String {
        self.session
            .read()
            .expect("session lock poisoned")
            .loved_tracks_id
            .clone()
    }

    /// Current logged-in account & entitlement summary.
    pub fn account(&self) -> Account {
        let s = self.session.read().expect("session lock poisoned");
        Account {
            user_id: s.user_id.clone(),
            name: s.user_name.clone(),
            offer: s.offer_name.clone(),
            can_hq: s.can_hq,
            can_hifi: s.can_hifi,
            premium: s.can_hq || s.can_hifi,
            logged_in: !s.api_token.is_empty(),
        }
    }

    /// Selected Family profile ID (`None` = default profile).
    pub fn profile_id(&self) -> Option<String> {
        self.profile_id
            .read()
            .expect("profile_id lock poisoned")
            .clone()
    }

    /// Configure the Family profile ID that [`Self::login`] will switch into.
    /// Does not perform network I/O; call [`Self::switch_profile`] for a live switch.
    pub fn set_profile_id(&self, id: Option<&str>) -> Result<()> {
        let cleaned = match id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => {
                if !is_valid_profile_id(s) {
                    return Err(DeezerError::InvalidInput(format!(
                        "invalid profile id {s:?}"
                    )));
                }
                Some(s.to_string())
            }
            None => None,
        };
        *self.profile_id.write().expect("profile_id lock poisoned") = cleaned;
        Ok(())
    }

    /// Authenticate with the ARL cookie via `deezer.getUserData`, optionally
    /// switching into the configured Family profile via `user.loginMulti`.
    ///
    /// Session fields are committed atomically so concurrent readers never observe
    /// a half-initialized or intermediate default-profile identity.
    pub async fn login(&self) -> Result<Account> {
        let _guard = self.login_lock.lock().await;

        let initial_cookie = format!("arl={}", self.arl);
        let staged = self.fetch_session(&initial_cookie, "").await?;

        let want = self.profile_id();
        let Some(target_profile) = want else {
            self.commit_session(staged);
            return Ok(self.account());
        };
        if target_profile == staged.user_id {
            self.commit_session(staged);
            return Ok(self.account());
        }

        let target_num: u64 = target_profile.parse().map_err(|_| {
            DeezerError::InvalidInput(format!("invalid profile id {target_profile:?}"))
        })?;
        let cookie_with_sid = self.session_cookie(&staged.sid);
        let body = json!({ "account_id": target_num });
        let resp_bytes = self
            .gw_raw_with(
                &staged.api_token,
                &cookie_with_sid,
                "user.loginMulti",
                &body,
            )
            .await?;

        if let Some(gw_err) = extract_gw_error(&resp_bytes) {
            return Err(self.handle_profile_unavailable(
                staged,
                &target_profile,
                format!("deezer gw user.loginMulti: {gw_err}"),
            ));
        }

        // Same `sid`, now bound to the chosen Family profile — reload identity + tokens.
        let staged2 = self.fetch_session(&cookie_with_sid, &staged.sid).await?;
        if staged2.user_id != target_profile {
            let actual_uid = staged2.user_id.clone();
            return Err(self.handle_profile_unavailable(
                staged2,
                &target_profile,
                format!("session still on user {actual_uid}"),
            ));
        }

        self.commit_session(staged2);
        Ok(self.account())
    }

    /// List switchable Family plan profiles (`deezer.getChildAccounts`).
    pub async fn profiles(&self) -> Result<Vec<Profile>> {
        let val = self.gw("deezer.getChildAccounts", &json!({})).await?;
        let current_uid = self.user_id();
        let mut out = Vec::new();

        if let Some(arr) = val.get("results").and_then(Value::as_array) {
            for item in arr {
                let is_loggable = item
                    .get("EXTRA_FAMILY")
                    .and_then(|ef| ef.get("IS_LOGGABLE_AS"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let uid = value_to_string(item.get("USER_ID"));
                if !is_loggable || !is_valid_profile_id(&uid) {
                    continue;
                }
                let parent_id = value_to_string(item.get("PARENT_ID"));
                out.push(Profile {
                    is_admin: parent_id.is_empty() || parent_id == "0",
                    current: uid == current_uid,
                    user_id: uid,
                    name: value_to_string(item.get("BLOG_NAME")),
                    picture: value_to_string(item.get("USER_PICTURE")),
                    is_kid: item
                        .get("IS_KID")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
            }
        }
        Ok(out)
    }

    /// Switch the live session to another Family profile (or `None` for default).
    /// On failure, restores the previous profile selection best-effort.
    pub async fn switch_profile(&self, id: Option<&str>) -> Result<Account> {
        let prev = self.profile_id();
        self.set_profile_id(id)?;
        match self.login().await {
            Ok(acc) => Ok(acc),
            Err(err) => {
                let _ = self.set_profile_id(prev.as_deref());
                let _ = self.login().await;
                Err(err)
            }
        }
    }

    fn handle_profile_unavailable(
        &self,
        fallback_session: Session,
        want: &str,
        reason: String,
    ) -> DeezerError {
        self.commit_session(fallback_session);
        let mut pid = self.profile_id.write().expect("profile_id lock poisoned");
        if pid.as_deref() == Some(want) {
            *pid = None;
        }
        DeezerError::ProfileUnavailable(reason)
    }

    fn commit_session(&self, s: Session) {
        *self.session.write().expect("session lock poisoned") = s;
    }

    fn session_cookie(&self, sid: &str) -> String {
        if sid.is_empty() {
            format!("arl={}", self.arl)
        } else {
            format!("arl={}; sid={sid}", self.arl)
        }
    }

    fn current_credentials(&self) -> (String, String, String) {
        let s = self.session.read().expect("session lock poisoned");
        (
            s.api_token.clone(),
            s.license_token.clone(),
            self.session_cookie(&s.sid),
        )
    }

    async fn fetch_session(&self, cookie: &str, prev_sid: &str) -> Result<Session> {
        let url = format!(
            "{}?method=deezer.getUserData&input=3&api_version=1.0&api_token=",
            self.endpoints.gw_url
        );

        let resp = self
            .http
            .post(&url)
            .header(COOKIE, cookie)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .body("{}")
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;

        let mut sid = prev_sid.to_string();
        for header_val in resp.headers().get_all(SET_COOKIE) {
            if let Ok(raw) = header_val.to_str()
                && let Some(val) = parse_set_cookie_value(raw, "sid")
            {
                sid = val;
            }
        }

        let status = resp.status();
        let body = resp.bytes().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("deezer.getUserData returned HTTP {}", status.as_u16()),
            });
        }

        let val: Value = serde_json::from_slice(&body)?;

        // A populated non-AUTH error envelope is a gateway/quota error, not an expired ARL.
        if let Some(gw_err) = extract_gw_error(&body)
            && !gw_err.contains("AUTH")
        {
            return Err(DeezerError::GwApi {
                method: "deezer.getUserData".to_string(),
                detail: gw_err,
            });
        }

        let results = val.get("results").unwrap_or(&Value::Null);
        let api_token = value_to_string(results.get("checkForm"));
        let user_token = value_to_string(results.get("USER_TOKEN"));
        let user = results.get("USER").unwrap_or(&Value::Null);
        let user_id = value_to_string(user.get("USER_ID"));
        let loved_tracks_id = value_to_string(user.get("LOVEDTRACKS_ID"));

        if api_token.is_empty() || user_id.is_empty() || user_id == "0" {
            return Err(DeezerError::ArlExpired);
        }

        let options = user.get("OPTIONS").unwrap_or(&Value::Null);
        let license_token = value_to_string(options.get("license_token"));
        let web_hq = options
            .get("web_hq")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mobile_hq = options
            .get("mobile_hq")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let web_lossless = options
            .get("web_lossless")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mobile_lossless = options
            .get("mobile_lossless")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let can_hq = web_hq || mobile_hq;
        let can_hifi = web_lossless || mobile_lossless;

        let mut user_name = value_to_string(user.get("BLOG_NAME"));
        if user_name.is_empty() {
            user_name = value_to_string(user.get("FIRSTNAME"));
        }

        let mut offer_name = results
            .get("OFFERS")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .map(|o| value_to_string(o.get("title")))
            .unwrap_or_default();

        if offer_name.is_empty() {
            offer_name = if can_hifi {
                "Deezer (HiFi)".to_string()
            } else if can_hq {
                "Deezer Premium".to_string()
            } else {
                "Deezer Free".to_string()
            };
        }

        Ok(Session {
            sid,
            api_token,
            user_token,
            license_token,
            user_id,
            user_name,
            offer_name,
            loved_tracks_id,
            can_hq,
            can_hifi,
        })
    }

    async fn gw_raw_with(
        &self,
        api_token: &str,
        cookie: &str,
        method: &str,
        body: &Value,
    ) -> Result<Vec<u8>> {
        if api_token.is_empty() {
            return Err(DeezerError::NotLoggedIn);
        }
        let encoded_tok: String = form_urlencoded::byte_serialize(api_token.as_bytes()).collect();
        let url = format!(
            "{}?method={method}&input=3&api_version=1.0&api_token={encoded_tok}",
            self.endpoints.gw_url
        );

        let payload = serde_json::to_vec(body)?;
        let resp = self
            .http
            .post(&url)
            .header(COOKIE, cookie)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .body(payload)
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;

        let status = resp.status();
        let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("gw {method} HTTP {}", status.as_u16()),
            });
        }
        Ok(bytes.to_vec())
    }

    /// Invoke a `gw-light.php` method, automatically re-logging in once on a stale `TOKEN` error.
    pub async fn gw(&self, method: &str, body: &Value) -> Result<Value> {
        let (api_token, _, cookie) = self.current_credentials();
        let mut raw = self.gw_raw_with(&api_token, &cookie, method, body).await?;
        let mut gw_err = extract_gw_error(&raw);

        if let Some(ref err_detail) = gw_err
            && err_detail.contains("TOKEN")
        {
            debug!(method, "stale GW token detected; re-logging in once");
            match self.login().await {
                Ok(_) | Err(DeezerError::ProfileUnavailable(_)) => {}
                Err(e) => return Err(e),
            }
            let (new_tok, _, new_cookie) = self.current_credentials();
            raw = self
                .gw_raw_with(&new_tok, &new_cookie, method, body)
                .await?;
            gw_err = extract_gw_error(&raw);
        }

        if let Some(detail) = gw_err {
            return Err(DeezerError::GwApi {
                method: method.to_string(),
                detail,
            });
        }

        let parsed: Value = serde_json::from_slice(&raw)?;
        Ok(parsed)
    }

    /// Perform an unauthenticated GET against the public Deezer REST API (`api.deezer.com`).
    pub async fn rest_get(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.endpoints.rest_url);
        let resp = self
            .http
            .get(&url)
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;

        let status = resp.status();
        let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::RestApi {
                path: path.to_string(),
                message: format!("HTTP {}", status.as_u16()),
                code: Some(status.as_u16() as i64),
            });
        }

        let val: Value = serde_json::from_slice(&bytes)?;
        if let Some(err_obj) = val.get("error").and_then(Value::as_object) {
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err_obj.get("type").and_then(Value::as_str))
                .unwrap_or("unknown REST error")
                .to_string();
            let code = err_obj.get("code").and_then(Value::as_i64);
            if !msg.is_empty() || code.unwrap_or(0) != 0 {
                return Err(DeezerError::RestApi {
                    path: path.to_string(),
                    message: msg,
                    code,
                });
            }
        }
        Ok(val)
    }

    // -------------------------------------------------------------------------
    // Public REST & GW Browse / Search
    // -------------------------------------------------------------------------

    /// Search tracks, albums, artists, and playlists concurrently.
    /// Tolerates partial category failures as long as at least one category succeeds.
    pub async fn search(&self, query: &str) -> Result<SearchResults> {
        let enc: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();

        let tracks_path = format!("/search?q={enc}&limit=40");
        let albums_path = format!("/search/album?q={enc}&limit=20");
        let artists_path = format!("/search/artist?q={enc}&limit=20");
        let playlists_path = format!("/search/playlist?q={enc}&limit=20");

        let (tracks_res, albums_res, artists_res, playlists_res) = tokio::join!(
            self.rest_get(&tracks_path),
            self.rest_get(&albums_path),
            self.rest_get(&artists_path),
            self.rest_get(&playlists_path),
        );

        let mut fail_count = 0usize;
        let mut first_err: Option<DeezerError> = None;

        let tracks = match tracks_res {
            Ok(v) => parse_rest_track_list(v.get("data")),
            Err(e) => {
                fail_count += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };
        let albums = match albums_res {
            Ok(v) => parse_rest_album_list(v.get("data")),
            Err(e) => {
                fail_count += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };
        let artists = match artists_res {
            Ok(v) => parse_rest_artist_list(v.get("data")),
            Err(e) => {
                fail_count += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };
        let playlists = match playlists_res {
            Ok(v) => parse_rest_playlist_list(v.get("data")),
            Err(e) => {
                fail_count += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };

        if fail_count == 4
            && let Some(err) = first_err
        {
            return Err(err);
        }

        Ok(SearchResults {
            tracks,
            albums,
            artists,
            playlists,
        })
    }

    /// Global or genre top charts (`/chart/{genre_id}`). Pass `""` or `"0"` for global.
    pub async fn charts(&self, genre_id: &str) -> Result<Chart> {
        let gid = if genre_id.trim().is_empty() {
            "0"
        } else {
            genre_id.trim()
        };
        let v = self.rest_get(&format!("/chart/{gid}?limit=50")).await?;
        Ok(Chart {
            tracks: parse_rest_track_list(v.get("tracks").and_then(|x| x.get("data"))),
            albums: parse_rest_album_list(v.get("albums").and_then(|x| x.get("data"))),
            artists: parse_rest_artist_list(v.get("artists").and_then(|x| x.get("data"))),
            playlists: parse_rest_playlist_list(v.get("playlists").and_then(|x| x.get("data"))),
        })
    }

    /// Personalized Flow radio batch (`radio.getUserRadio`).
    pub async fn flow(&self) -> Result<Vec<Track>> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let v = self
            .gw("radio.getUserRadio", &json!({ "user_id": self.user_id() }))
            .await?;
        Ok(parse_gw_track_list(&v))
    }

    /// Track batch for a `FlowConfig` mood/genre mix (`radio.getUserRadio`
    /// with `config_id`, e.g. `"happy"`, `"chill"`, `"discovery"`).
    pub async fn flow_config(&self, config_id: &str) -> Result<Vec<Track>> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let cid = config_id.trim();
        if cid.is_empty() || cid == "0" {
            return self.flow().await;
        }
        let v = self
            .gw(
                "radio.getUserRadio",
                &json!({ "config_id": cid, "user_id": self.user_id() }),
            )
            .await?;
        Ok(parse_gw_track_list(&v))
    }

    /// Load a `SmartTracklist` page via GW `deezer.pageSmartTracklist`:
    /// metadata from `results.DATA` and ordered tracks from `results.SONGS.data`.
    pub async fn smart_tracklist(
        &self,
        id: &str,
        lang: &str,
    ) -> Result<(SmartTracklist, Vec<Track>)> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let sid = id.trim();
        if sid.is_empty() {
            return Err(DeezerError::GwApi {
                method: "deezer.pageSmartTracklist".to_string(),
                detail: "missing smart tracklist id".to_string(),
            });
        }
        let lang = if lang.trim().is_empty() {
            "en"
        } else {
            lang.trim()
        };
        let v = self
            .gw(
                "deezer.pageSmartTracklist",
                &json!({ "smarttracklist_id": sid, "lang": lang }),
            )
            .await?;
        let data = v
            .pointer("/results/DATA")
            .filter(|d| d.is_object())
            .ok_or_else(|| DeezerError::GwApi {
                method: "deezer.pageSmartTracklist".to_string(),
                detail: format!("smart tracklist \"{sid}\" not found or expired"),
            })?;
        let s = |key: &str| {
            data.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let title = {
            let t = s("TITLE");
            if t.is_empty() { s("AUTO_GENERATED_TITLE") } else { t }
        };
        let duration_secs = data.get("DURATION").and_then(Value::as_u64).unwrap_or(0);
        let cover_md5 = data
            .pointer("/COVER/MD5")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let cover_type = data
            .pointer("/COVER/TYPE")
            .and_then(Value::as_str)
            .unwrap_or("cover");
        // GW `PICTURES` holds the 4 artist/cover MD5s that make up the SmartTracklist
        // mosaic collage; joining them with `-` reproduces Deezer's `mosaicCover` CDN
        // URL. Using a single MD5 or `COVER.MD5` directly resolves to a mostly blank
        // placeholder image on the CDN.
        let pictures: Vec<(String, String)> = data
            .get("PICTURES")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|pic| {
                        let md5 = pic
                            .get("MD5")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if md5.is_empty() {
                            return None;
                        }
                        let kind = pic
                            .get("TYPE")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        Some((kind, md5))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (artwork_kind, artwork_md5) = if !pictures.is_empty() {
            let kind = pictures
                .iter()
                .map(|(kind, _)| kind.as_str())
                .find(|kind| !kind.is_empty())
                .unwrap_or(cover_type);
            let composite = pictures
                .iter()
                .map(|(_, md5)| md5.as_str())
                .collect::<Vec<_>>()
                .join("-");
            (kind.to_string(), composite)
        } else {
            (cover_type.to_string(), cover_md5)
        };
        let artwork_url = picture_url_from_md5(&artwork_kind, &artwork_md5, 500);
        let tracks: Vec<Track> = v
            .pointer("/results/SONGS/data")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(parse_gw_track)
                    .filter(|t| !t.id.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let track_count = data
            .get("NB_SONG")
            .and_then(Value::as_u64)
            .map(|n| n as u32)
            .unwrap_or(tracks.len() as u32);
        let duration_ms = if duration_secs > 0 {
            duration_secs.saturating_mul(1000)
        } else {
            tracks.iter().map(|t| t.duration_ms).sum()
        };
        let meta = SmartTracklist {
            id: sid.to_string(),
            title,
            subtitle: s("SUBTITLE"),
            description: s("DESCRIPTION"),
            label: s("LABEL"),
            track_count,
            duration_ms,
            artwork_url,
            artwork_md5,
        };
        Ok((meta, tracks))
    }

    /// Song radio mix seeded from a track (`song.getSearchTrackMix`).
    pub async fn track_mix(&self, track_id: &str) -> Result<Vec<Track>> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let v = self
            .gw(
                "song.getSearchTrackMix",
                &json!({ "sng_id": track_id, "start_with_input_track": "true" }),
            )
            .await?;
        Ok(parse_gw_track_list(&v))
    }

    /// Artist smart radio mix (`smart.getSmartRadio`).
    pub async fn artist_mix(&self, artist_id: &str) -> Result<Vec<Track>> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let v = self
            .gw(
                "smart.getSmartRadio",
                &json!({ "art_id": artist_id, "limit": 50 }),
            )
            .await?;
        Ok(parse_gw_track_list(&v))
    }

    /// Full album details via public REST `/album/{id}` (includes UPC, label, genres, record_type).
    pub async fn album(&self, id: &str) -> Result<Album> {
        let v = self.rest_get(&format!("/album/{id}")).await?;
        Ok(parse_rest_album(&v))
    }

    /// Paginated album tracklist via public REST `/album/{id}/tracks`.
    /// Fails on any page error so album downloads are never silently truncated.
    pub async fn album_tracks(&self, id: &str) -> Result<Vec<Track>> {
        let mut out = Vec::new();
        let mut index = 0usize;
        while index < MAX_TRACKS {
            let v = self
                .rest_get(&format!(
                    "/album/{id}/tracks?limit={ALBUM_PAGE_SIZE}&index={index}"
                ))
                .await?;
            let page = parse_rest_track_list(v.get("data"));
            let page_len = page.len();
            out.extend(page);
            let has_next = v
                .get("next")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            if page_len < ALBUM_PAGE_SIZE || !has_next {
                break;
            }
            index += ALBUM_PAGE_SIZE;
        }
        Ok(out)
    }

    /// Single track metadata via `gw song.getData` (includes ISRC, BPM, gain, file sizes, contributors).
    pub async fn track(&self, id: &str) -> Result<Track> {
        let v = self.gw("song.getData", &json!({ "sng_id": id })).await?;
        let res = v.get("results").unwrap_or(&Value::Null);
        let t = parse_gw_track(res);
        if t.id.is_empty() {
            return Err(DeezerError::TrackUnavailable(format!(
                "track {id}: not found"
            )));
        }
        Ok(t)
    }

    /// Batch-hydrate track metadata via `gw song.getListData` (chunked by 100 IDs).
    ///
    /// Returns a map keyed by track ID (`SNG_ID`). Missing/unavailable tracks are omitted
    /// without failing the entire batch so cloud-synced queues remain resilient.
    pub async fn tracks_by_ids_map(&self, ids: &[String]) -> Result<HashMap<String, Track>> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let mut unique: Vec<String> = Vec::with_capacity(ids.len());
        let mut seen = HashSet::new();
        for id in ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique.push(trimmed.to_string());
            }
        }
        let mut by_id = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(SONG_LIST_BATCH_SIZE) {
            let v = self
                .gw("song.getListData", &json!({ "sng_ids": chunk }))
                .await?;
            for track in parse_gw_track_list(&v) {
                if !track.id.is_empty() {
                    by_id.insert(track.id.clone(), track);
                }
            }
        }
        Ok(by_id)
    }

    /// Batch-hydrate track metadata preserving the caller's exact order (including duplicates).
    pub async fn tracks_by_ids(&self, ids: &[String]) -> Result<Vec<Track>> {
        let by_id = self.tracks_by_ids_map(ids).await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = by_id.get(id.trim()) {
                out.push(t.clone());
            }
        }
        Ok(out)
    }

    /// Single track metadata via public REST `/track/{id}` (no auth required).
    pub async fn track_rest(&self, id: &str) -> Result<Track> {
        let v = self.rest_get(&format!("/track/{id}")).await?;
        Ok(parse_rest_track(&v))
    }

    /// Look up a track by ISRC via public REST `/track/isrc:{isrc}`.
    /// Returns `Ok(None)` if Deezer has no matching track (error code 800 / empty ID).
    pub async fn track_by_isrc(&self, isrc: &str) -> Result<Option<Track>> {
        let trimmed = isrc.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let enc: String = form_urlencoded::byte_serialize(trimmed.as_bytes()).collect();
        match self.rest_get(&format!("/track/isrc:{enc}")).await {
            Ok(v) => {
                let t = parse_rest_track(&v);
                if t.id.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(t))
                }
            }
            Err(DeezerError::RestApi {
                code: Some(800), ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Enrich a track best-effort with `song.getData`, REST `/track/{id}`, and `/album/{album_id}`
    /// so Deemix-style tagging receives complete UPC, label, genres, track total, record type,
    /// BPM, gain, ISRC, copyright, and full contributor credits.
    pub async fn enrich_track_metadata(&self, base: &Track) -> Track {
        let mut out = base.clone();

        if self.is_logged_in()
            && let Ok(gw_track) = self.track(&base.id).await
        {
            merge_track(&mut out, &gw_track);
        }

        if let Ok(rest_track) = self.track_rest(&base.id).await {
            merge_track(&mut out, &rest_track);
        }

        if !out.album_id.is_empty()
            && let Ok(alb) = self.album(&out.album_id).await
        {
            if out.album_name.is_empty() {
                out.album_name = alb.name;
            }
            if out.album_artist.is_empty()
                && let Some(first) = alb.artists.first()
            {
                out.album_artist = first.name.clone();
            }
            if out.upc.is_empty() {
                out.upc = alb.upc;
            }
            if out.label.is_empty() {
                out.label = alb.label;
            }
            if out.record_type.is_empty() {
                out.record_type = alb.record_type;
            }
            if out.track_total == 0 {
                out.track_total = alb.nb_tracks;
            }
            if out.release_date.is_empty() {
                out.release_date = alb.release_date;
            }
            if out.year.is_empty() {
                out.year = year_from_date(&out.release_date);
            }
            if out.genres.is_empty() {
                out.genres = alb.genres;
            }
            if out.artwork_url.is_empty() {
                out.artwork_url = alb.artwork_url;
            }
            if out.artwork_md5.is_empty() {
                out.artwork_md5 = alb.artwork_md5;
            }
        }

        out
    }

    /// User's liked songs (`favorite_song.getList`, paginated).
    pub async fn favorites(&self) -> Result<Vec<Track>> {
        self.gw_track_all("favorite_song.getList", "user_id", &self.user_id(), false)
            .await
    }

    /// User's playlists (`deezer.pageProfile`, paginated).
    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut out = Vec::new();
        let mut index = 0usize;
        let uid = self.user_id();
        let loved_id = self.loved_tracks_id();
        while index < MAX_TRACKS {
            let v = self
                .gw(
                    "deezer.pageProfile",
                    &json!({
                        "user_id": uid,
                        "tab": "playlists",
                        "nb": PLAYLIST_PAGE_SIZE,
                        "index": index,
                    }),
                )
                .await?;
            let data = v
                .get("results")
                .and_then(|r| r.get("TAB"))
                .and_then(|t| t.get("playlists"))
                .and_then(|p| p.get("data"))
                .and_then(Value::as_array);
            let Some(arr) = data else {
                break;
            };
            let count = arr.len();
            for p in arr {
                out.push(parse_gw_playlist(p, &loved_id));
            }
            if count < PLAYLIST_PAGE_SIZE {
                break;
            }
            index += PLAYLIST_PAGE_SIZE;
        }
        Ok(out)
    }

    /// Fetch authoritative playlist header metadata (`deezer.pagePlaylist`) including
    /// `owner_id`, `is_loved_track`, `checksum`, and `date_mod`.
    pub async fn playlist_meta(&self, playlist_id: &str) -> Result<Playlist> {
        let v = self
            .gw(
                "deezer.pagePlaylist",
                &json!({
                    "playlist_id": playlist_id,
                    "lang": "en",
                    "nb": 1,
                    "start": 0,
                    "tab": 0,
                    "tags": true,
                    "header": true,
                }),
            )
            .await?;
        let data = v
            .get("results")
            .and_then(|r| r.get("DATA"))
            .ok_or_else(|| DeezerError::GwApi {
                method: "deezer.pagePlaylist".to_string(),
                detail: "missing playlist DATA".to_string(),
            })?;
        let loved_id = self.loved_tracks_id();
        Ok(parse_gw_playlist(data, &loved_id))
    }

    /// User's saved albums (`deezer.pageProfile` tab `"albums"`, falling back to `/user/{id}/albums`).
    pub async fn favorite_albums(&self) -> Result<Vec<Album>> {
        let uid = self.user_id();
        if uid.is_empty() {
            return Err(DeezerError::NotLoggedIn);
        }

        let mut gw_out = Vec::new();
        let mut seen = HashSet::new();
        let mut index = 0usize;
        let mut gw_err: Option<DeezerError> = None;

        while index < MAX_TRACKS {
            match self
                .gw(
                    "deezer.pageProfile",
                    &json!({
                        "user_id": uid,
                        "tab": "albums",
                        "nb": FAVORITE_ARTISTS_PAGE_SIZE,
                        "index": index,
                    }),
                )
                .await
            {
                Ok(v) => {
                    let data = v
                        .get("results")
                        .and_then(|r| r.get("TAB"))
                        .and_then(|t| t.get("albums"))
                        .and_then(|a| a.get("data"))
                        .and_then(Value::as_array);
                    let Some(arr) = data else {
                        break;
                    };
                    let count = arr.len();
                    let mut added_this_page = 0usize;
                    for a in arr {
                        let id = value_to_string(a.get("ALB_ID"));
                        if id.is_empty() || !seen.insert(id.clone()) {
                            continue;
                        }
                        let pic = value_to_string(a.get("ALB_PICTURE"));
                        let release_date = {
                            let d = value_to_string(a.get("PHYSICAL_RELEASE_DATE"));
                            if !d.is_empty() {
                                d
                            } else {
                                value_to_string(a.get("DIGITAL_RELEASE_DATE"))
                            }
                        };
                        let art_id = value_to_string(a.get("ART_ID"));
                        let art_name = value_to_string(a.get("ART_NAME"));
                        let artists = if !art_name.is_empty() {
                            vec![Artist {
                                id: art_id,
                                name: art_name,
                                role: None,
                            }]
                        } else {
                            Vec::new()
                        };
                        gw_out.push(Album {
                            id,
                            name: value_to_string(a.get("ALB_TITLE")),
                            artists,
                            artwork_url: picture_url_from_md5("cover", &pic, 250),
                            artwork_md5: pic,
                            upc: value_to_string(a.get("UPC")),
                            label: value_to_string(a.get("LABEL_NAME")),
                            record_type: value_to_string(a.get("RECORD_TYPE")),
                            release_date,
                            nb_tracks: value_to_u64(a.get("NB_SONG")) as u32,
                            genres: Vec::new(),
                        });
                        added_this_page += 1;
                    }
                    if count < FAVORITE_ARTISTS_PAGE_SIZE || added_this_page == 0 {
                        break;
                    }
                    index += FAVORITE_ARTISTS_PAGE_SIZE;
                }
                Err(e) => {
                    gw_err = Some(e);
                    break;
                }
            }
        }

        if gw_err.is_none() && !gw_out.is_empty() {
            return Ok(gw_out);
        }

        // Fallback to public REST `/user/{uid}/albums` if GW failed or returned empty.
        let mut rest_out = Vec::new();
        let mut rest_seen = HashSet::new();
        let mut rest_index = 0usize;
        const REST_PAGE_SIZE: usize = 200;
        while rest_index < MAX_TRACKS {
            match self
                .rest_get(&format!(
                    "/user/{uid}/albums?limit={REST_PAGE_SIZE}&index={rest_index}"
                ))
                .await
            {
                Ok(v) => {
                    let page = parse_rest_album_list(v.get("data"));
                    let page_len = page.len();
                    let mut added_this_page = 0usize;
                    for a in page {
                        if a.id.is_empty() || !rest_seen.insert(a.id.clone()) {
                            continue;
                        }
                        rest_out.push(a);
                        added_this_page += 1;
                    }
                    if page_len < REST_PAGE_SIZE || added_this_page == 0 {
                        break;
                    }
                    rest_index += REST_PAGE_SIZE;
                }
                Err(e) => {
                    if !rest_out.is_empty() {
                        return Ok(rest_out);
                    }
                    return Err(gw_err.unwrap_or(e));
                }
            }
        }
        if !rest_out.is_empty() {
            return Ok(rest_out);
        }
        if let Some(e) = gw_err {
            return Err(e);
        }
        Ok(Vec::new())
    }

    /// User's recently played tracks from Deezer (`user.getSongsHistory`, falling back to
    /// `deezer.pageProfile` tab `"history"`).
    pub async fn listening_history(&self, limit: usize) -> Result<Vec<Track>> {
        let uid = self.user_id();
        if uid.is_empty() {
            return Err(DeezerError::NotLoggedIn);
        }
        let nb = limit.clamp(1, 100);
        if let Ok(v) = self
            .gw("user.getSongsHistory", &json!({ "nb": nb, "start": 0 }))
            .await
        {
            let tracks = parse_gw_track_list(&v);
            if !tracks.is_empty() {
                return Ok(tracks.into_iter().take(nb).collect());
            }
        }
        let v = self
            .gw(
                "deezer.pageProfile",
                &json!({
                    "user_id": uid,
                    "tab": "history",
                    "nb": nb,
                    "index": 0,
                }),
            )
            .await?;
        let data = v
            .get("results")
            .and_then(|r| r.get("TAB"))
            .and_then(|t| t.get("history"))
            .and_then(|h| h.get("data"))
            .and_then(Value::as_array);
        let tracks = data
            .map(|arr| {
                arr.iter()
                    .map(parse_gw_track)
                    .filter(|t| !t.id.is_empty())
                    .take(nb)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(tracks)
    }

    /// User's favorited artists (`deezer.pageProfile` tab `"artists"`, falling back to `/user/{id}/artists`).
    pub async fn favorite_artists(&self) -> Result<Vec<ArtistInfo>> {
        let uid = self.user_id();
        if uid.is_empty() {
            return Err(DeezerError::NotLoggedIn);
        }

        let mut gw_out = Vec::new();
        let mut seen = HashSet::new();
        let mut index = 0usize;
        let mut gw_err: Option<DeezerError> = None;

        while index < MAX_TRACKS {
            match self
                .gw(
                    "deezer.pageProfile",
                    &json!({
                        "user_id": uid,
                        "tab": "artists",
                        "nb": FAVORITE_ARTISTS_PAGE_SIZE,
                        "index": index,
                    }),
                )
                .await
            {
                Ok(v) => {
                    let data = v
                        .get("results")
                        .and_then(|r| r.get("TAB"))
                        .and_then(|t| t.get("artists"))
                        .and_then(|a| a.get("data"))
                        .and_then(Value::as_array);
                    let Some(arr) = data else {
                        break;
                    };
                    let count = arr.len();
                    let mut added_this_page = 0usize;
                    for a in arr {
                        let id = value_to_string(a.get("ART_ID"));
                        if id.is_empty() || !seen.insert(id.clone()) {
                            continue;
                        }
                        let pic = value_to_string(a.get("ART_PICTURE"));
                        gw_out.push(ArtistInfo {
                            id,
                            name: value_to_string(a.get("ART_NAME")),
                            artwork_url: picture_url_from_md5("artist", &pic, 250),
                            nb_fans: value_to_u64(a.get("NB_FAN")),
                        });
                        added_this_page += 1;
                    }
                    if count < FAVORITE_ARTISTS_PAGE_SIZE || added_this_page == 0 {
                        break;
                    }
                    index += FAVORITE_ARTISTS_PAGE_SIZE;
                }
                Err(e) => {
                    gw_err = Some(e);
                    break;
                }
            }
        }

        if gw_err.is_none() && !gw_out.is_empty() {
            return Ok(gw_out);
        }

        // Fallback to public REST `/user/{uid}/artists` if GW failed or returned empty.
        let mut rest_out = Vec::new();
        let mut rest_seen = HashSet::new();
        let mut rest_index = 0usize;
        const REST_PAGE_SIZE: usize = 200;
        while rest_index < MAX_TRACKS {
            match self
                .rest_get(&format!(
                    "/user/{uid}/artists?limit={REST_PAGE_SIZE}&index={rest_index}"
                ))
                .await
            {
                Ok(v) => {
                    let page = parse_rest_artist_list(v.get("data"));
                    let page_len = page.len();
                    let mut added_this_page = 0usize;
                    for a in page {
                        if !a.id.is_empty() && rest_seen.insert(a.id.clone()) {
                            rest_out.push(a);
                            added_this_page += 1;
                        }
                    }
                    let has_next = v
                        .get("next")
                        .and_then(Value::as_str)
                        .map(|s| !s.is_empty())
                        .unwrap_or(false);
                    if page_len < REST_PAGE_SIZE || !has_next || added_this_page == 0 {
                        break;
                    }
                    rest_index += REST_PAGE_SIZE;
                }
                Err(_) => break,
            }
        }

        if !rest_out.is_empty() {
            return Ok(rest_out);
        }
        if let Some(err) = gw_err {
            return Err(err);
        }
        Ok(Vec::new())
    }

    /// Playlist tracks (browse-tolerant: returns partial list if a later page errors).
    pub async fn playlist_tracks(&self, playlist_id: &str) -> Result<Vec<Track>> {
        self.gw_track_all("playlist.getSongs", "playlist_id", playlist_id, false)
            .await
    }

    /// Playlist tracks (strict: fails if any page fails — used by batch downloads).
    pub async fn playlist_tracks_strict(&self, playlist_id: &str) -> Result<Vec<Track>> {
        self.gw_track_all("playlist.getSongs", "playlist_id", playlist_id, true)
            .await
    }

    async fn gw_track_all(
        &self,
        method: &str,
        key: &str,
        id: &str,
        strict: bool,
    ) -> Result<Vec<Track>> {
        let mut all = Vec::new();
        let mut start = 0usize;
        while start < MAX_TRACKS {
            let body = json!({
                key: id,
                "nb": GW_PAGE_SIZE,
                "start": start,
            });
            match self.gw(method, &body).await {
                Ok(v) => {
                    let page = parse_gw_track_list(&v);
                    let page_len = page.len();
                    all.extend(page);
                    if page_len < GW_PAGE_SIZE {
                        break;
                    }
                }
                Err(e) => {
                    if !strict && !all.is_empty() {
                        return Ok(all);
                    }
                    return Err(e);
                }
            }
            start += GW_PAGE_SIZE;
        }
        Ok(all)
    }

    /// Artist's top tracks via public REST `/artist/{id}/top`.
    pub async fn artist_top(&self, id: &str) -> Result<Vec<Track>> {
        let v = self.rest_get(&format!("/artist/{id}/top?limit=50")).await?;
        Ok(parse_rest_track_list(v.get("data")))
    }

    /// Artist profile bundled with top tracks, albums, and related artists.
    pub async fn artist_profile(&self, id: &str) -> Result<ArtistPage> {
        let info_val = self.rest_get(&format!("/artist/{id}")).await?;
        let artist = parse_rest_artist_info(&info_val);

        let albums_path = format!("/artist/{id}/albums?limit=50");
        let related_path = format!("/artist/{id}/related?limit=20");

        let (top_res, albums_res, related_res) = tokio::join!(
            self.artist_top(id),
            self.rest_get(&albums_path),
            self.rest_get(&related_path),
        );

        Ok(ArtistPage {
            artist,
            top: top_res.unwrap_or_default(),
            albums: albums_res
                .ok()
                .map(|v| parse_rest_album_list(v.get("data")))
                .unwrap_or_default(),
            related: related_res
                .ok()
                .map(|v| parse_rest_artist_list(v.get("data")))
                .unwrap_or_default(),
        })
    }

    /// Track lyrics via `gw song.getLyrics` (plain + time-synced lines).
    pub async fn lyrics(&self, track_id: &str) -> Result<Lyrics> {
        let v = self
            .gw("song.getLyrics", &json!({ "sng_id": track_id }))
            .await?;
        let res = v.get("results").unwrap_or(&Value::Null);
        let plain = value_to_string(res.get("LYRICS_TEXT"));
        let mut synced = Vec::new();
        if let Some(arr) = res.get("LYRICS_SYNC_JSON").and_then(Value::as_array) {
            for item in arr {
                let time_ms = value_to_i64(item.get("milliseconds"));
                let text = value_to_string(item.get("line"));
                if !text.is_empty() || item.get("milliseconds").is_some() {
                    synced.push(LyricLine { time_ms, text });
                }
            }
        }
        Ok(Lyrics { plain, synced })
    }

    // -------------------------------------------------------------------------
    // Podcasts
    // -------------------------------------------------------------------------

    pub async fn search_podcasts(&self, query: &str) -> Result<Vec<Podcast>> {
        let enc: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();
        let v = self
            .rest_get(&format!("/search/podcast?q={enc}&limit=40"))
            .await?;
        let mut out = Vec::new();
        if let Some(arr) = v.get("data").and_then(Value::as_array) {
            for p in arr {
                out.push(Podcast {
                    id: value_to_string(p.get("id")),
                    name: value_to_string(p.get("title")),
                    description: value_to_string(p.get("description")),
                    artwork_url: value_to_string(p.get("picture_medium")),
                    episode_count: value_to_u64(p.get("nb_episodes")) as u32,
                });
            }
        }
        Ok(out)
    }

    pub async fn podcast_episodes(&self, podcast_id: &str) -> Result<Vec<Episode>> {
        let mut out = Vec::new();
        let mut index = 0usize;
        while index < MAX_TRACKS {
            let v = self
                .rest_get(&format!(
                    "/podcast/{podcast_id}/episodes?limit={ALBUM_PAGE_SIZE}&index={index}"
                ))
                .await?;
            let Some(arr) = v.get("data").and_then(Value::as_array) else {
                break;
            };
            let count = arr.len();
            for e in arr {
                out.push(Episode {
                    id: value_to_string(e.get("id")),
                    title: value_to_string(e.get("title")),
                    description: value_to_string(e.get("description")),
                    release_date: value_to_string(e.get("release_date")),
                    duration_ms: value_to_u64(e.get("duration")) * 1000,
                    artwork_url: value_to_string(e.get("picture_medium")),
                    podcast_name: String::new(),
                });
            }
            let has_next = v
                .get("next")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            if count < ALBUM_PAGE_SIZE || !has_next {
                break;
            }
            index += ALBUM_PAGE_SIZE;
        }
        Ok(out)
    }

    pub async fn episode_meta(&self, episode_id: &str) -> Result<Episode> {
        let v = self.rest_get(&format!("/episode/{episode_id}")).await?;
        Ok(Episode {
            id: value_to_string(v.get("id")),
            title: value_to_string(v.get("title")),
            description: value_to_string(v.get("description")),
            release_date: value_to_string(v.get("release_date")),
            duration_ms: value_to_u64(v.get("duration")) * 1000,
            artwork_url: value_to_string(v.get("picture_medium")),
            podcast_name: value_to_string(v.get("podcast").and_then(|p| p.get("title"))),
        })
    }

    /// Resolve a podcast episode to an unencrypted MP3 stream via `gw episode.getData`.
    pub async fn podcast_episode_stream(&self, episode_id: &str) -> Result<StreamPlan> {
        if !self.is_logged_in() {
            return Err(DeezerError::NotLoggedIn);
        }
        let v = self
            .gw("episode.getData", &json!({ "episode_id": episode_id }))
            .await?;
        let Some(map) = v.get("results").and_then(Value::as_object) else {
            return Err(DeezerError::TrackUnavailable(format!(
                "episode {episode_id}: missing results"
            )));
        };

        for key in [
            "EPISODE_DIRECT_STREAM_URL",
            "DIRECT_STREAM_URL",
            "EPISODE_STREAM_URL",
            "MEDIA_URL",
        ] {
            if let Some(u) = map.get(key).and_then(Value::as_str)
                && u.starts_with("http")
            {
                info!(episode_id, field = key, "resolved podcast stream url");
                return Ok(StreamPlan {
                    cdn_url: u.to_string(),
                    track_id: episode_id.to_string(),
                    requested_track_id: episode_id.to_string(),
                    format: MediaFormat::Mp3Misc,
                    gain_db: 0.0,
                    encrypted: false,
                    preview: false,
                    substituted: false,
                    file_sizes: FileSizes::default(),
                });
            }
        }

        if let Some(u) = find_episode_stream_url(map) {
            return Ok(StreamPlan {
                cdn_url: u,
                track_id: episode_id.to_string(),
                requested_track_id: episode_id.to_string(),
                format: MediaFormat::Mp3Misc,
                gain_db: 0.0,
                encrypted: false,
                preview: false,
                substituted: false,
                file_sizes: FileSizes::default(),
            });
        }

        Err(DeezerError::TrackUnavailable(format!(
            "episode {episode_id}: no direct stream url"
        )))
    }

    // -------------------------------------------------------------------------
    // Library Mutations
    // -------------------------------------------------------------------------

    pub async fn add_favorite_track(&self, track_id: &str) -> Result<()> {
        self.gw("favorite_song.add", &json!({ "SNG_ID": track_id }))
            .await?;
        Ok(())
    }

    pub async fn remove_favorite_track(&self, track_id: &str) -> Result<()> {
        self.gw("favorite_song.remove", &json!({ "SNG_ID": track_id }))
            .await?;
        Ok(())
    }

    pub async fn add_favorite_artist(&self, artist_id: &str) -> Result<()> {
        self.gw("artist.addFavorite", &json!({ "ART_ID": artist_id }))
            .await?;
        Ok(())
    }

    pub async fn remove_favorite_artist(&self, artist_id: &str) -> Result<()> {
        self.gw("artist.deleteFavorite", &json!({ "ART_ID": artist_id }))
            .await?;
        Ok(())
    }

    pub async fn add_favorite_album(&self, album_id: &str) -> Result<()> {
        if album_id.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty album_id".to_string()));
        }
        self.gw("album.addFavorite", &json!({ "ALB_ID": album_id }))
            .await?;
        Ok(())
    }

    pub async fn remove_favorite_album(&self, album_id: &str) -> Result<()> {
        if album_id.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty album_id".to_string()));
        }
        self.gw("album.deleteFavorite", &json!({ "ALB_ID": album_id }))
            .await?;
        Ok(())
    }

    pub async fn add_to_playlist(&self, playlist_id: &str, track_id: &str) -> Result<()> {
        self.guard_editable_playlist_id(playlist_id)?;
        if track_id.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty track_id".to_string()));
        }
        self.gw(
            "playlist.addSongs",
            &json!({ "playlist_id": playlist_id, "songs": [[track_id, 0]] }),
        )
        .await?;
        Ok(())
    }

    pub async fn remove_from_playlist(&self, playlist_id: &str, track_id: &str) -> Result<()> {
        self.guard_editable_playlist_id(playlist_id)?;
        if track_id.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty track_id".to_string()));
        }
        self.gw(
            "playlist.deleteSongs",
            &json!({ "playlist_id": playlist_id, "songs": [[track_id, 0]] }),
        )
        .await?;
        Ok(())
    }

    pub async fn create_playlist(&self, title: &str, track_ids: &[String]) -> Result<String> {
        self.create_playlist_with_details(title, "", track_ids, crate::models::PlaylistStatus::Public)
            .await
    }

    pub async fn create_playlist_with_status(
        &self,
        title: &str,
        track_ids: &[String],
        status: crate::models::PlaylistStatus,
    ) -> Result<String> {
        self.create_playlist_with_details(title, "", track_ids, status)
            .await
    }

    pub async fn create_playlist_with_details(
        &self,
        title: &str,
        description: &str,
        track_ids: &[String],
        status: crate::models::PlaylistStatus,
    ) -> Result<String> {
        let title = title.trim();
        if title.is_empty() {
            return Err(DeezerError::InvalidInput("empty playlist title".to_string()));
        }
        let description = description.trim();
        let songs: Vec<Value> = track_ids.iter().map(|id| json!([id, 0])).collect();
        let v = self
            .gw(
                "playlist.create",
                &json!({
                    "title": title,
                    "description": description,
                    "songs": songs,
                    "status": status.as_gw_code(),
                }),
            )
            .await?;
        let id = value_to_string(v.get("results"));
        if id.is_empty() || id == "null" {
            return Err(DeezerError::GwApi {
                method: "playlist.create".to_string(),
                detail: "no playlist id returned".to_string(),
            });
        }
        Ok(id)
    }

    pub async fn rename_playlist(&self, playlist_id: &str, title: &str) -> Result<()> {
        self.update_playlist_with_description(
            playlist_id,
            title,
            "",
            crate::models::PlaylistStatus::Public,
        )
        .await
    }

    pub async fn update_playlist(
        &self,
        playlist_id: &str,
        title: &str,
        status: crate::models::PlaylistStatus,
    ) -> Result<()> {
        self.update_playlist_with_description(playlist_id, title, "", status)
            .await
    }

    pub async fn update_playlist_with_description(
        &self,
        playlist_id: &str,
        title: &str,
        description: &str,
        status: crate::models::PlaylistStatus,
    ) -> Result<()> {
        self.guard_editable_playlist_id(playlist_id)?;
        let title = title.trim();
        if title.is_empty() {
            return Err(DeezerError::InvalidInput("empty playlist title".to_string()));
        }
        let description = description.trim();
        self.gw(
            "playlist.update",
            &json!({
                "playlist_id": playlist_id,
                "title": title,
                "description": description,
                "status": status.as_gw_code(),
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_playlist(&self, playlist_id: &str) -> Result<()> {
        self.guard_editable_playlist_id(playlist_id)?;
        self.gw("playlist.delete", &json!({ "playlist_id": playlist_id }))
            .await?;
        Ok(())
    }

    /// Safety-checked playlist reorder (`playlist.updateOrder`).
    ///
    /// Before issuing any write request, verifies:
    /// 1. Caller is logged in and `playlist_id` is non-empty and not the Loved tracks playlist.
    /// 2. Authoritative `deezer.pagePlaylist` metadata confirms `is_editable_by(user_id)`.
    /// 3. If `expected_checksum` is provided and remote `checksum` is present, they must match
    ///    (otherwise aborts with [`DeezerError::PlaylistConflict`] so remote edits are never clobbered).
    /// 4. Authoritative `playlist_tracks_strict` confirms `new_track_ids` is an exact multiset
    ///    permutation of the full playlist (so no track can ever be dropped or duplicated).
    pub async fn reorder_playlist_checked(
        &self,
        playlist_id: &str,
        expected_checksum: Option<&str>,
        new_track_ids: &[String],
    ) -> Result<()> {
        let uid = self.user_id();
        if uid.is_empty() {
            return Err(DeezerError::NotLoggedIn);
        }
        self.guard_editable_playlist_id(playlist_id)?;

        let meta = self.playlist_meta(playlist_id).await?;
        if !meta.is_editable_by(&uid) {
            return Err(DeezerError::WriteGuardRejected {
                reason: if meta.is_loved_track {
                    "cannot reorder the protected Loved tracks playlist".to_string()
                } else {
                    format!("playlist {playlist_id} is not owned by the current user")
                },
            });
        }
        if let Some(expected) = expected_checksum.map(str::trim).filter(|s| !s.is_empty())
            && !meta.checksum.is_empty()
            && meta.checksum != expected
        {
            return Err(DeezerError::PlaylistConflict {
                playlist_id: playlist_id.to_string(),
            });
        }

        let current_tracks = self.playlist_tracks_strict(playlist_id).await?;
        let current_ids: Vec<String> = current_tracks.into_iter().map(|t| t.id).collect();
        crate::library_sync::validate_reorder_permutation(&current_ids, new_track_ids)?;

        if current_ids == new_track_ids {
            return Ok(());
        }

        self.gw(
            "playlist.updateOrder",
            &json!({
                "playlist_id": playlist_id,
                "position": "0",
                "order": new_track_ids,
            }),
        )
        .await?;
        Ok(())
    }

    fn guard_editable_playlist_id(&self, playlist_id: &str) -> Result<()> {
        if playlist_id.trim().is_empty() {
            return Err(DeezerError::InvalidInput("empty playlist_id".to_string()));
        }
        let loved = self.loved_tracks_id();
        if !loved.is_empty() && playlist_id == loved {
            return Err(DeezerError::WriteGuardRejected {
                reason: "cannot modify or delete the protected Loved tracks playlist".to_string(),
            });
        }
        Ok(())
    }

    /// Notify Deezer's gateway that this client is starting playback of `track_id`
    /// (`gw log.listen` payload observed in official Deezer clients).
    pub async fn log_listen_next_media(&self, track_id: &str) -> Result<()> {
        if !self.is_logged_in() || track_id.trim().is_empty() {
            return Ok(());
        }
        self.gw(
            "log.listen",
            &json!({
                "next_media": {
                    "media": {
                        "id": track_id,
                        "type": "song"
                    }
                }
            }),
        )
        .await?;
        Ok(())
    }

    /// Report an active track stream start/transition to `gw log.listen` using the
    /// exact `params` + `stream_id` envelope sent by official Deezer clients.
    pub async fn log_listen_stream(
        &self,
        track_id: &str,
        format: &MediaFormat,
        is_shuffle: bool,
        next_track_id: Option<&str>,
        context: &crate::models::PlayContext,
    ) -> Result<()> {
        if !self.is_logged_in() || track_id.trim().is_empty() {
            return Ok(());
        }
        let now = crate::queue_sync::unix_now_secs();
        let stream_id = crate::queue_sync::new_uuid_v4();
        let (ctx_type, ctx_id) = context.to_gw_ctxt(track_id);
        let mut body = json!({
            "params": {
                "media": {
                    "id": track_id,
                    "type": "song",
                    "format": format.as_deezer_str(),
                },
                "type": 0,
                "stat": {
                    "seek": 0,
                    "pause": 0,
                    "sync": 0,
                    "next": true,
                },
                "lt": 1,
                "ctxt": {
                    "t": ctx_type,
                    "id": ctx_id,
                    "c": "",
                },
                "payload": {},
                "dev": {
                    "v": "10020261215142743",
                    "t": 0,
                },
                "ls": [],
                "ts_listen": now,
                "timestamp": now,
                "is_shuffle": is_shuffle,
                "stream_id": stream_id,
            }
        });
        if let Some(next_id) = next_track_id.filter(|s| !s.trim().is_empty() && !s.starts_with("local:")) {
            body["next_media"] = json!({
                "media": {
                    "id": next_id,
                    "type": "song",
                }
            });
        }
        self.gw("log.listen", &body).await?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Stream Resolution (`prepare_stream`)
    // -------------------------------------------------------------------------

    /// Resolve `track_id` into a playable or downloadable [`StreamPlan`].
    ///
    /// - Defaults to the client's quality (`MP3_320`) when `opts.quality` is `None`.
    /// - Requests `FLAC_24` only when user selected FLAC/FLAC_24 AND `FILESIZE_FLAC_24 > 0`.
    /// - Retries transient 5xx / 429 / network errors without downgrading to a preview.
    /// - Follows up to 3 `FALLBACK.SNG_ID` hops plus optional ISRC alternate lookup.
    /// - Falls back to the unencrypted 30-second preview only when `opts.allow_preview_fallback`
    ///   is `true` and full media was rejected for entitlement/availability reasons.
    pub async fn prepare_stream(
        &self,
        track_id: &str,
        opts: &PrepareStreamOptions,
    ) -> Result<StreamPlan> {
        if !self.is_logged_in() {
            if opts.allow_preview_fallback
                && let Ok(Some(preview_url)) = self.track_preview(track_id).await
            {
                return Ok(StreamPlan {
                    cdn_url: preview_url,
                    track_id: track_id.to_string(),
                    requested_track_id: track_id.to_string(),
                    format: MediaFormat::Mp3_128,
                    gain_db: 0.0,
                    encrypted: false,
                    preview: true,
                    substituted: false,
                    file_sizes: FileSizes::default(),
                });
            }
            return Err(DeezerError::NotLoggedIn);
        }

        let target_quality = opts.quality.unwrap_or_else(|| self.quality());
        let account = self.account();

        let mut chain = vec![track_id.to_string()];
        let mut seen = HashSet::new();
        seen.insert(track_id.to_string());

        let mut first_err: Option<DeezerError> = None;
        let mut requested_gain = 0.0_f64;
        let mut discovered_isrc = opts.isrc_hint.clone().unwrap_or_default();
        let mut tried_isrc_fallback = false;

        let mut idx = 0usize;
        while idx < chain.len() {
            let current_id = chain[idx].clone();
            idx += 1;

            let song_res = self.fetch_song_media(&current_id).await;
            let sm = match song_res {
                Ok(sm) => sm,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    // If `song.getData` itself returned a transient/network error, abort immediately.
                    if first_err.as_ref().is_some_and(DeezerError::is_transient) {
                        return Err(first_err.unwrap());
                    }
                    // Still allow ISRC fallback if caller gave an ISRC hint.
                    if opts.isrc_fallback && !tried_isrc_fallback && !discovered_isrc.is_empty() {
                        tried_isrc_fallback = true;
                        if let Ok(Some(alt)) = self.track_by_isrc(&discovered_isrc).await
                            && !alt.id.is_empty()
                            && seen.insert(alt.id.clone())
                        {
                            chain.push(alt.id);
                        }
                    }
                    continue;
                }
            };

            if current_id == track_id {
                requested_gain = sm.gain_db;
            }
            if discovered_isrc.is_empty() && !sm.isrc.is_empty() {
                discovered_isrc = sm.isrc.clone();
            }

            if !sm.track_token.is_empty() {
                let format_chain_res = build_format_chain(
                    target_quality,
                    opts.bitrate_fallback,
                    &sm.file_sizes,
                    account.can_hq,
                    account.can_hifi,
                    opts.allow_preview_fallback,
                );

                match format_chain_res {
                    Ok(formats) => match self.resolve_media_url(&sm.track_token, &formats).await {
                        Ok((cdn_url, format)) => {
                            return Ok(StreamPlan {
                                cdn_url,
                                track_id: current_id.clone(),
                                requested_track_id: track_id.to_string(),
                                format,
                                gain_db: sm.gain_db,
                                encrypted: true,
                                preview: false,
                                substituted: current_id != track_id,
                                file_sizes: sm.file_sizes,
                            });
                        }
                        Err(m_err) => {
                            if !m_err.is_no_full_media() {
                                // Transient or non-entitlement failure: surface directly.
                                return Err(m_err);
                            }
                            if first_err.is_none() {
                                first_err = Some(m_err);
                            }
                        }
                    },
                    Err(bitrate_err) => {
                        if first_err.is_none() {
                            first_err = Some(bitrate_err);
                        }
                    }
                }
            } else if first_err.is_none() {
                first_err = Some(DeezerError::NoFullMedia(format!(
                    "track {current_id}: missing TRACK_TOKEN"
                )));
            }

            // Enqueue Deezer FALLBACK replacement (up to MAX_REPLACEMENT_HOPS).
            if chain.len() <= MAX_REPLACEMENT_HOPS
                && let Some(fb_id) = sm.fallback_id
                && seen.insert(fb_id.clone())
            {
                debug!(
                    requested = track_id,
                    current = %current_id,
                    replacement = %fb_id,
                    "trying Deezer FALLBACK track"
                );
                chain.push(fb_id);
                continue;
            }

            // Optional ISRC alternate release fallback.
            if opts.isrc_fallback
                && !tried_isrc_fallback
                && !discovered_isrc.is_empty()
                && chain.len() <= MAX_REPLACEMENT_HOPS + 1
            {
                tried_isrc_fallback = true;
                if let Ok(Some(alt)) = self.track_by_isrc(&discovered_isrc).await
                    && !alt.id.is_empty()
                    && seen.insert(alt.id.clone())
                {
                    debug!(
                        requested = track_id,
                        isrc = %discovered_isrc,
                        alt_id = %alt.id,
                        "trying ISRC fallback track"
                    );
                    chain.push(alt.id);
                }
            }
        }

        // Strict bitrate failure takes precedence when preview fallback is disabled.
        if !opts.allow_preview_fallback
            && let Some(ref err) = first_err
            && err.is_preferred_bitrate_not_found()
        {
            return Err(first_err.unwrap());
        }

        // Preview fallback (playback returns the unencrypted preview plan; download refuses with PreviewOnly).
        for id in &chain {
            if let Ok(Some(preview_url)) = self.track_preview(id).await {
                if opts.allow_preview_fallback {
                    return Ok(StreamPlan {
                        cdn_url: preview_url,
                        track_id: id.clone(),
                        requested_track_id: track_id.to_string(),
                        format: MediaFormat::Mp3_128,
                        gain_db: requested_gain,
                        encrypted: false,
                        preview: true,
                        substituted: id != track_id,
                        file_sizes: FileSizes::default(),
                    });
                } else {
                    return Err(DeezerError::PreviewOnly);
                }
            }
        }

        match first_err {
            Some(err) => Err(classify_unavailable(err)),
            None => Err(DeezerError::TrackUnavailable(
                "no media source for this account".to_string(),
            )),
        }
    }

    /// Zero-network offline playback helper: returns a cache-backed [`StreamPlan`]
    /// when `cache` holds metadata for `track_id`, otherwise delegates to [`Self::prepare_stream`].
    pub async fn prepare_stream_cached(
        &self,
        track_id: &str,
        cache: Option<&crate::cache::MediaCache>,
        opts: &PrepareStreamOptions,
    ) -> Result<StreamPlan> {
        if let Some(mc) = cache
            && let Some(meta) = mc.get_meta_for_track(track_id)
        {
            return Ok(StreamPlan {
                cdn_url: String::new(),
                track_id: track_id.to_string(),
                requested_track_id: track_id.to_string(),
                format: MediaFormat::from_deezer_str(&meta.format),
                gain_db: meta.gain_db,
                encrypted: meta.encrypted,
                preview: meta.preview,
                substituted: false,
                file_sizes: FileSizes::default(),
            });
        }
        self.prepare_stream(track_id, opts).await
    }

    async fn fetch_song_media(&self, track_id: &str) -> Result<SongMedia> {
        let v = self
            .gw("song.getData", &json!({ "sng_id": track_id }))
            .await?;
        let res = v.get("results").unwrap_or(&Value::Null);
        let track_token = value_to_string(res.get("TRACK_TOKEN"));
        let gain_db = value_to_f64(res.get("GAIN")).unwrap_or(0.0);
        let isrc = value_to_string(res.get("ISRC"));
        let file_sizes = parse_file_sizes(res);

        let fallback_id = res
            .get("FALLBACK")
            .and_then(|fb| fb.get("SNG_ID"))
            .map(|v| value_to_string(Some(v)))
            .filter(|id| {
                !id.is_empty() && id != track_id && track_id_of(id).as_deref() == Some(id.as_str())
            });

        Ok(SongMedia {
            track_token,
            gain_db,
            fallback_id,
            isrc,
            file_sizes,
        })
    }

    async fn resolve_media_url(
        &self,
        track_token: &str,
        formats: &[MediaFormat],
    ) -> Result<(String, MediaFormat)> {
        let (_, license_token, _) = self.current_credentials();
        if license_token.is_empty() || track_token.is_empty() {
            return Err(DeezerError::NoFullMedia(
                "missing license or track token".to_string(),
            ));
        }

        const MAX_ATTEMPTS: usize = 3;
        let mut last_err: Option<DeezerError> = None;

        for attempt in 0..MAX_ATTEMPTS {
            match self
                .get_media_url(&license_token, track_token, formats)
                .await
            {
                Ok(MediaLookup::Found { url, format }) => return Ok((url, format)),
                Ok(MediaLookup::ApiError { status, message }) => {
                    let transient = is_transient_api_err(status, &message);
                    if transient {
                        let err = DeezerError::Http {
                            status: status.unwrap_or(503),
                            detail: format!("get_url: {message}"),
                        };
                        last_err = Some(err);
                        if attempt + 1 < MAX_ATTEMPTS {
                            tokio::time::sleep(Duration::from_millis(50 * (attempt as u64 + 1)))
                                .await;
                            continue;
                        }
                        return Err(last_err.unwrap());
                    }

                    // Non-transient rejection: try one re-login (license token rotation case).
                    match self.login().await {
                        Ok(_) | Err(DeezerError::ProfileUnavailable(_)) => {}
                        Err(relogin_err) => return Err(relogin_err),
                    }
                    let (_, fresh_license, _) = self.current_credentials();
                    match self
                        .get_media_url(&fresh_license, track_token, formats)
                        .await?
                    {
                        MediaLookup::Found { url, format } => return Ok((url, format)),
                        MediaLookup::ApiError { status, message } => {
                            if is_transient_api_err(status, &message) {
                                return Err(DeezerError::Http {
                                    status: status.unwrap_or(503),
                                    detail: format!("get_url: {message}"),
                                });
                            }
                            return Err(DeezerError::NoFullMedia(message));
                        }
                        MediaLookup::Empty => {
                            return Err(DeezerError::NoFullMedia(
                                "no media sources returned".to_string(),
                            ));
                        }
                    }
                }
                Ok(MediaLookup::Empty) => {
                    return Err(DeezerError::NoFullMedia(
                        "no media sources returned".to_string(),
                    ));
                }
                Err(err) => {
                    if err.is_transient() && attempt + 1 < MAX_ATTEMPTS {
                        last_err = Some(err);
                        tokio::time::sleep(Duration::from_millis(50 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| DeezerError::NoFullMedia("exhausted retries".to_string())))
    }

    async fn get_media_url(
        &self,
        license_token: &str,
        track_token: &str,
        formats: &[MediaFormat],
    ) -> Result<MediaLookup> {
        let fmt_json: Vec<Value> = formats
            .iter()
            .map(|f| json!({ "cipher": "BF_CBC_STRIPE", "format": f.as_deezer_str() }))
            .collect();
        let body = json!({
            "license_token": license_token,
            "media": [{ "type": "FULL", "formats": fmt_json }],
            "track_tokens": [track_token],
        });

        let resp = self
            .http
            .post(&self.endpoints.media_url)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .json(&body)
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;

        let status = resp.status();
        let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Ok(MediaLookup::ApiError {
                status: Some(status.as_u16()),
                message: format!("HTTP {}", status.as_u16()),
            });
        }

        let parsed: MediaApiResponse = serde_json::from_slice(&bytes)?;
        if let Some(first) = parsed.data.into_iter().next() {
            if let Some(media) = first.media.into_iter().next()
                && let Some(src) = media.sources.into_iter().next()
                && !src.url.is_empty()
            {
                return Ok(MediaLookup::Found {
                    url: src.url,
                    format: MediaFormat::from_deezer_str(&media.format),
                });
            }
            if let Some(err) = first.errors.into_iter().next() {
                return Ok(MediaLookup::ApiError {
                    status: None,
                    message: format!("{} (code {})", err.message, err.code),
                });
            }
        }

        Ok(MediaLookup::Empty)
    }

    async fn track_preview(&self, track_id: &str) -> Result<Option<String>> {
        let enc: String = form_urlencoded::byte_serialize(track_id.as_bytes()).collect();
        let v = self.rest_get(&format!("/track/{enc}")).await?;
        let preview = value_to_string(v.get("preview"));
        if preview.is_empty() {
            Ok(None)
        } else {
            Ok(Some(preview))
        }
    }
}

// -----------------------------------------------------------------------------
// Internal DTOs & JSON Parsers
// -----------------------------------------------------------------------------

struct SongMedia {
    track_token: String,
    gain_db: f64,
    fallback_id: Option<String>,
    isrc: String,
    file_sizes: FileSizes,
}

enum MediaLookup {
    Found { url: String, format: MediaFormat },
    ApiError { status: Option<u16>, message: String },
    Empty,
}

#[derive(Deserialize)]
struct MediaApiResponse {
    #[serde(default)]
    data: Vec<MediaApiItem>,
}

#[derive(Deserialize)]
struct MediaApiItem {
    #[serde(default)]
    errors: Vec<MediaApiError>,
    #[serde(default)]
    media: Vec<MediaApiMedia>,
}

#[derive(Deserialize)]
struct MediaApiError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct MediaApiMedia {
    #[serde(default)]
    format: String,
    #[serde(default)]
    sources: Vec<MediaApiSource>,
}

#[derive(Deserialize)]
struct MediaApiSource {
    #[serde(default)]
    url: String,
}

fn is_valid_profile_id(id: &str) -> bool {
    !id.is_empty() && id.parse::<u64>().is_ok()
}

fn is_transient_api_err(status: Option<u16>, msg: &str) -> bool {
    if let Some(code) = status
        && (code == 429 || (500..=599).contains(&code))
    {
        return true;
    }
    let low = msg.to_ascii_lowercase();
    low.contains("429") || low.contains("too many requests") || low.contains("rate")
}

fn classify_unavailable(err: DeezerError) -> DeezerError {
    match &err {
        DeezerError::NoFullMedia(msg) => DeezerError::TrackUnavailable(msg.clone()),
        DeezerError::GwApi { detail, .. } if detail.contains("DATA_ERROR") => {
            DeezerError::TrackUnavailable(detail.clone())
        }
        _ => err,
    }
}

/// Extract a non-empty `gw-light.php` error envelope (returns `None` for `{}`, `[]`, `null`).
fn extract_gw_error(body: &[u8]) -> Option<String> {
    let val: Value = serde_json::from_slice(body).ok()?;
    let err = val.get("error")?;
    match err {
        Value::Null => None,
        Value::Array(arr) if arr.is_empty() => None,
        Value::Object(map) if map.is_empty() => None,
        Value::String(s) if s.trim().is_empty() => None,
        other => Some(other.to_string()),
    }
}

fn parse_set_cookie_value(header: &str, wanted_name: &str) -> Option<String> {
    let first_pair = header.split(';').next()?.trim();
    let (name, value) = first_pair.split_once('=')?;
    if name.trim().eq_ignore_ascii_case(wanted_name) {
        Some(value.trim().to_string())
    } else {
        None
    }
}

fn value_to_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn value_to_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn value_to_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn value_to_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn parse_file_sizes(v: &Value) -> FileSizes {
    FileSizes {
        mp3_64: value_to_u64(v.get("FILESIZE_MP3_64")),
        mp3_128: value_to_u64(v.get("FILESIZE_MP3_128")),
        mp3_320: value_to_u64(v.get("FILESIZE_MP3_320")),
        flac: value_to_u64(v.get("FILESIZE_FLAC")),
        flac_24: value_to_u64(v.get("FILESIZE_FLAC_24")),
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_iso_datetime_secs(s: &str) -> Option<i64> {
    // Accepts "YYYY-MM-DD" or "YYYY-MM-DD HH:MM:SS" / "YYYY-MM-DDTHH:MM:SS..."
    let (date_part, time_part) = match s.split_once([' ', 'T']) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let mut dp = date_part.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || y < 1970 || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m)
    {
        return None;
    }

    let (mut hh, mut mm, mut ss) = (0i64, 0i64, 0i64);
    if let Some(t) = time_part {
        let t_clean = t.trim_end_matches('Z').split(['.', '+', '-']).next()?;
        let mut tp = t_clean.split(':');
        if let Some(h) = tp.next() {
            hh = h.parse().ok()?;
        }
        if let Some(mi) = tp.next() {
            mm = mi.parse().ok()?;
        }
        if let Some(se) = tp.next() {
            ss = se.parse().ok()?;
        }
        if !(0..24).contains(&hh) || !(0..60).contains(&mm) || !(0..60).contains(&ss) {
            return None;
        }
    }

    let ts = days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss;
    (ts > 0).then_some(ts)
}

fn parse_added_at(v: &Value, keys: &[&str]) -> Option<i64> {
    for &key in keys {
        let Some(val) = v.get(key) else {
            continue;
        };
        if let Some(n) = val.as_i64() {
            if n > 0 {
                return Some(if n > 10_000_000_000 { n / 1000 } else { n });
            }
            continue;
        }
        if let Some(n) = val.as_u64() {
            let secs = if n > 10_000_000_000 { n / 1000 } else { n };
            if secs > 0
                && let Ok(i) = i64::try_from(secs)
            {
                return Some(i);
            }
            continue;
        }
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(n) = trimmed.parse::<i64>() {
                if n > 0 {
                    return Some(if n > 10_000_000_000 { n / 1000 } else { n });
                }
                continue;
            }
            if let Some(ts) = parse_iso_datetime_secs(trimmed) {
                return Some(ts);
            }
        }
    }
    None
}

fn parse_gw_track(v: &Value) -> Track {
    let dur_sec = value_to_u64(v.get("DURATION"));
    let art_id = value_to_string(v.get("ART_ID"));
    let art_name = value_to_string(v.get("ART_NAME"));
    let artists = if art_name.is_empty() && art_id.is_empty() {
        Vec::new()
    } else {
        vec![Artist {
            id: art_id,
            name: art_name,
            role: None,
        }]
    };

    let mut contributors = Vec::new();
    if let Some(arr) = v.get("ARTISTS").and_then(Value::as_array) {
        for a in arr {
            let name = value_to_string(a.get("ART_NAME"));
            if !name.is_empty() {
                contributors.push(Artist {
                    id: value_to_string(a.get("ART_ID")),
                    name,
                    role: a.get("ROLE_ID").map(|r| value_to_string(Some(r))),
                });
            }
        }
    }

    let alb_pic = value_to_string(v.get("ALB_PICTURE"));
    let release_date = {
        let phys = value_to_string(v.get("PHYSICAL_RELEASE_DATE"));
        if !phys.is_empty() {
            phys
        } else {
            value_to_string(v.get("DIGITAL_RELEASE_DATE"))
        }
    };
    let explicit = value_to_i64(v.get("EXPLICIT_LYRICS")) != 0;

    Track {
        id: value_to_string(v.get("SNG_ID")),
        name: value_to_string(v.get("SNG_TITLE")),
        duration_ms: dur_sec * 1000,
        artists,
        contributors,
        album_id: value_to_string(v.get("ALB_ID")),
        album_name: value_to_string(v.get("ALB_TITLE")),
        album_artist: String::new(),
        artwork_url: cover_url_from_md5(&alb_pic, 250),
        artwork_md5: alb_pic,
        explicit,
        isrc: value_to_string(v.get("ISRC")),
        bpm: value_to_f64(v.get("BPM")).filter(|&b| b > 0.0),
        gain_db: value_to_f64(v.get("GAIN")),
        track_number: value_to_u64(v.get("TRACK_NUMBER")) as u32,
        track_total: 0,
        disc_number: value_to_u64(v.get("DISK_NUMBER")) as u32,
        disc_total: 0,
        year: year_from_date(&release_date),
        release_date,
        genres: Vec::new(),
        label: String::new(),
        upc: String::new(),
        copyright: value_to_string(v.get("COPYRIGHT")),
        record_type: String::new(),
        file_sizes: parse_file_sizes(v),
        added_at: parse_added_at(
            v,
            &[
                "DATE_ADD",
                "TIME_ADD",
                "TS_ADD",
                "DATE_FAVORITE",
                "time_add",
                "date_add",
            ],
        ),
    }
}

fn parse_gw_track_list(v: &Value) -> Vec<Track> {
    let Some(res) = v.get("results") else {
        return Vec::new();
    };
    if let Some(arr) = res.get("data").and_then(Value::as_array) {
        return arr.iter().map(parse_gw_track).collect();
    }
    if let Some(arr) = res.as_array() {
        return arr.iter().map(parse_gw_track).collect();
    }
    Vec::new()
}

fn parse_rest_track(v: &Value) -> Track {
    let dur_sec = value_to_u64(v.get("duration"));
    let art = v.get("artist").unwrap_or(&Value::Null);
    let art_id = value_to_string(art.get("id"));
    let art_name = value_to_string(art.get("name"));
    let artists = if art_name.is_empty() && art_id.is_empty() {
        Vec::new()
    } else {
        vec![Artist {
            id: art_id,
            name: art_name,
            role: None,
        }]
    };

    let mut contributors = Vec::new();
    if let Some(arr) = v.get("contributors").and_then(Value::as_array) {
        for c in arr {
            let name = value_to_string(c.get("name"));
            if !name.is_empty() {
                contributors.push(Artist {
                    id: value_to_string(c.get("id")),
                    name,
                    role: c.get("role").and_then(Value::as_str).map(str::to_string),
                });
            }
        }
    }

    let album = v.get("album").unwrap_or(&Value::Null);
    let release_date = {
        let trd = value_to_string(v.get("release_date"));
        if !trd.is_empty() {
            trd
        } else {
            value_to_string(album.get("release_date"))
        }
    };
    let artwork_md5 = value_to_string(v.get("md5_image"));
    let mut artwork_url = value_to_string(album.get("cover_medium"));
    if artwork_url.is_empty() && !artwork_md5.is_empty() {
        artwork_url = cover_url_from_md5(&artwork_md5, 250);
    }

    Track {
        id: value_to_string(v.get("id")),
        name: value_to_string(v.get("title")),
        duration_ms: dur_sec * 1000,
        artists,
        contributors,
        album_id: value_to_string(album.get("id")),
        album_name: value_to_string(album.get("title")),
        album_artist: String::new(),
        artwork_url,
        artwork_md5,
        explicit: v
            .get("explicit_lyrics")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        isrc: value_to_string(v.get("isrc")),
        bpm: value_to_f64(v.get("bpm")).filter(|&b| b > 0.0),
        gain_db: value_to_f64(v.get("gain")),
        track_number: value_to_u64(v.get("track_position")) as u32,
        track_total: 0,
        disc_number: value_to_u64(v.get("disk_number")) as u32,
        disc_total: 0,
        year: year_from_date(&release_date),
        release_date,
        genres: Vec::new(),
        label: String::new(),
        upc: String::new(),
        copyright: String::new(),
        record_type: value_to_string(album.get("record_type")),
        file_sizes: FileSizes::default(),
        added_at: parse_added_at(v, &["time_add", "date_add", "DATE_ADD", "TIME_ADD"]),
    }
}

fn parse_rest_track_list(v: Option<&Value>) -> Vec<Track> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_rest_track).collect())
        .unwrap_or_default()
}

fn parse_rest_album(v: &Value) -> Album {
    let art = v.get("artist").unwrap_or(&Value::Null);
    let art_id = value_to_string(art.get("id"));
    let art_name = value_to_string(art.get("name"));
    let artists = if art_name.is_empty() && art_id.is_empty() {
        Vec::new()
    } else {
        vec![Artist {
            id: art_id,
            name: art_name,
            role: None,
        }]
    };

    let genres = v
        .get("genres")
        .and_then(|g| g.get("data"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|g| value_to_string(g.get("name")))
                .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("all"))
                .collect()
        })
        .unwrap_or_default();

    Album {
        id: value_to_string(v.get("id")),
        name: value_to_string(v.get("title")),
        artists,
        artwork_url: value_to_string(v.get("cover_medium")),
        artwork_md5: value_to_string(v.get("md5_image")),
        upc: value_to_string(v.get("upc")),
        label: value_to_string(v.get("label")),
        record_type: value_to_string(v.get("record_type")),
        release_date: value_to_string(v.get("release_date")),
        nb_tracks: value_to_u64(v.get("nb_tracks")) as u32,
        genres,
    }
}

fn parse_rest_album_list(v: Option<&Value>) -> Vec<Album> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_rest_album).collect())
        .unwrap_or_default()
}

fn parse_rest_artist_info(v: &Value) -> ArtistInfo {
    ArtistInfo {
        id: value_to_string(v.get("id")),
        name: value_to_string(v.get("name")),
        artwork_url: value_to_string(v.get("picture_medium")),
        nb_fans: value_to_u64(v.get("nb_fan")),
    }
}

fn parse_rest_artist_list(v: Option<&Value>) -> Vec<ArtistInfo> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_rest_artist_info).collect())
        .unwrap_or_default()
}

fn parse_gw_playlist(p: &Value, loved_tracks_id: &str) -> Playlist {
    let id = value_to_string(p.get("PLAYLIST_ID"));
    let pic = value_to_string(p.get("PLAYLIST_PICTURE"));
    let pic_type = value_to_string(p.get("PICTURE_TYPE"));
    let kind = if !pic_type.is_empty() {
        pic_type.as_str()
    } else if pic.contains('-') {
        "cover"
    } else {
        "playlist"
    };
    let pl_type = value_to_string(p.get("TYPE"));
    let is_loved_flag = p
        .get("IS_LOVED_TRACK")
        .and_then(|v| {
            v.as_bool()
                .or_else(|| v.as_u64().map(|n| n != 0))
                .or_else(|| v.as_str().map(|s| s == "1" || s.eq_ignore_ascii_case("true")))
        })
        .unwrap_or(false);
    let is_loved_track =
        is_loved_flag || pl_type == "4" || (!loved_tracks_id.is_empty() && id == loved_tracks_id);
    Playlist {
        id,
        name: value_to_string(p.get("TITLE")),
        description: value_to_string(p.get("DESCRIPTION")),
        owner: value_to_string(p.get("PARENT_USERNAME")),
        owner_id: value_to_string(p.get("PARENT_USER_ID")),
        is_loved_track,
        status: crate::models::PlaylistStatus::from_gw_code(value_to_u64(p.get("STATUS"))),
        checksum: value_to_string(p.get("CHECKSUM")),
        date_mod: value_to_string(p.get("DATE_MOD")),
        track_count: value_to_u64(p.get("NB_SONG")) as u32,
        artwork_url: picture_url_from_md5(kind, &pic, 250),
    }
}

fn parse_rest_playlist_list(v: Option<&Value>) -> Vec<Playlist> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| Playlist {
                    id: value_to_string(p.get("id")),
                    name: value_to_string(p.get("title")),
                    description: value_to_string(p.get("description")),
                    owner: value_to_string(p.get("user").and_then(|u| u.get("name"))),
                    owner_id: value_to_string(p.get("user").and_then(|u| u.get("id"))),
                    is_loved_track: p
                        .get("is_loved_track")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    status: if p.get("collaborative").and_then(Value::as_bool).unwrap_or(false) {
                        crate::models::PlaylistStatus::Collaborative
                    } else if !p.get("public").and_then(Value::as_bool).unwrap_or(true) {
                        crate::models::PlaylistStatus::Private
                    } else {
                        crate::models::PlaylistStatus::Public
                    },
                    checksum: value_to_string(p.get("checksum")),
                    date_mod: value_to_string(p.get("time_mod")),
                    track_count: value_to_u64(p.get("nb_tracks")) as u32,
                    artwork_url: value_to_string(p.get("picture_medium")),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn find_episode_stream_url(map: &serde_json::Map<String, Value>) -> Option<String> {
    let mut best_url: Option<String> = None;
    let mut best_score = 0u8;

    for (k, val) in map {
        let Some(s) = val.as_str() else {
            continue;
        };
        if !s.starts_with("http") {
            continue;
        }
        let ku = k.to_ascii_uppercase();
        if ku.contains("PICTURE") || ku.contains("IMAGE") || ku.contains("COVER") {
            continue;
        }
        let low = s.to_ascii_lowercase();
        if low.ends_with(".jpg")
            || low.ends_with(".jpeg")
            || low.ends_with(".png")
            || low.ends_with(".gif")
        {
            continue;
        }
        let score = if ku.contains("STREAM") {
            3
        } else if ku.contains("MEDIA") || ku.contains("URL") {
            2
        } else {
            1
        };
        if score > best_score {
            best_score = score;
            best_url = Some(s.to_string());
        }
    }
    best_url
}

fn merge_track(dst: &mut Track, src: &Track) {
    if dst.name.is_empty() {
        dst.name = src.name.clone();
    }
    if dst.duration_ms == 0 {
        dst.duration_ms = src.duration_ms;
    }
    if dst.artists.is_empty() {
        dst.artists = src.artists.clone();
    }
    if dst.contributors.is_empty() && !src.contributors.is_empty() {
        dst.contributors = src.contributors.clone();
    }
    if dst.album_id.is_empty() {
        dst.album_id = src.album_id.clone();
    }
    if dst.album_name.is_empty() {
        dst.album_name = src.album_name.clone();
    }
    if dst.album_artist.is_empty() {
        dst.album_artist = src.album_artist.clone();
    }
    if dst.artwork_url.is_empty() {
        dst.artwork_url = src.artwork_url.clone();
    }
    if dst.artwork_md5.is_empty() {
        dst.artwork_md5 = src.artwork_md5.clone();
    }
    dst.explicit = dst.explicit || src.explicit;
    if dst.isrc.is_empty() {
        dst.isrc = src.isrc.clone();
    }
    if dst.bpm.is_none() {
        dst.bpm = src.bpm;
    }
    if dst.gain_db.is_none() {
        dst.gain_db = src.gain_db;
    }
    if dst.track_number == 0 {
        dst.track_number = src.track_number;
    }
    if dst.track_total == 0 {
        dst.track_total = src.track_total;
    }
    if dst.disc_number == 0 {
        dst.disc_number = src.disc_number;
    }
    if dst.disc_total == 0 {
        dst.disc_total = src.disc_total;
    }
    if dst.release_date.is_empty() {
        dst.release_date = src.release_date.clone();
    }
    if dst.year.is_empty() {
        dst.year = src.year.clone();
    }
    if dst.copyright.is_empty() {
        dst.copyright = src.copyright.clone();
    }
    if dst.record_type.is_empty() {
        dst.record_type = src.record_type.clone();
    }
    if dst.file_sizes == FileSizes::default() {
        dst.file_sizes = src.file_sizes;
    }
    if dst.added_at.is_none() {
        dst.added_at = src.added_at;
    }
}

impl DeezerClient {
    fn web_origin(&self) -> String {
        if let Ok(parsed) = url::Url::parse(&self.endpoints.gw_url)
            && let Some(host) = parsed.host_str()
        {
            return match parsed.port() {
                Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                None => format!("{}://{host}", parsed.scheme()),
            };
        }
        "https://www.deezer.com".to_string()
    }

    /// Fetch Deezer's official Explore page (`/us/channels/explore/explore-tab`).
    pub async fn fetch_explore_page(&self) -> Result<crate::models::ExplorePage> {
        self.fetch_channel_page("/channels/explore/explore-tab")
            .await
    }

    /// Fetch any Deezer channel page (e.g. `/channels/charts`, `/channels/rap`)
    /// by extracting `window.__DZR_APP_STATE__` from the official web page.
    pub async fn fetch_channel_page(&self, target: &str) -> Result<crate::models::ExplorePage> {
        let raw = target.trim();
        if raw.is_empty()
            || !raw.starts_with('/')
            || raw.contains("://")
            || raw.contains("..")
            || raw.contains('@')
            || raw.contains('\\')
            || raw.bytes().any(|b| b.is_ascii_control())
        {
            return Err(DeezerError::InvalidInput(format!(
                "invalid channel target: {raw}"
            )));
        }
        let trimmed = raw.trim_start_matches('/');
        let path = if trimmed.starts_with("us/") || trimmed.starts_with("en/") {
            format!("/{trimmed}")
        } else {
            format!("/us/{trimmed}")
        };
        let url = format!("{}{path}", self.web_origin());
        // Disable cross-host redirects so ARL/session cookies are never forwarded off-origin.
        let web_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(DeezerError::from_reqwest)?;
        let mut req = web_http
            .get(&url)
            .header(USER_AGENT, "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36")
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
        let cookie = self.auth_cookie_header();
        if !cookie.is_empty() {
            req = req.header(COOKIE, cookie);
        }
        let resp = req.send().await.map_err(DeezerError::from_reqwest)?;
        let status = resp.status();
        let body = resp.text().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::GwApi {
                method: format!("channel({path})"),
                detail: format!("HTTP {status}"),
            });
        }
        parse_explore_html_or_json(&body).ok_or_else(|| DeezerError::GwApi {
            method: format!("channel({path})"),
            detail: "missing __DZR_APP_STATE__ in response".to_string(),
        })
    }
}

/// Parse either raw JSON (`__DZR_APP_STATE__`) or an HTML page embedding
/// `window.__DZR_APP_STATE__ = {...};</script>`.
pub fn parse_explore_html_or_json(body: &str) -> Option<crate::models::ExplorePage> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return Some(parse_explore_state(&val));
    }
    let marker = "window.__DZR_APP_STATE__";
    let start = body.find(marker)?;
    let after = &body[start + marker.len()..];
    let eq_pos = after.find('=')?;
    let json_start = after[eq_pos + 1..].trim_start();
    // Stream-deserialize the single JSON object directly from the prefix.
    let mut de = serde_json::Deserializer::from_str(json_start);
    let val = Value::deserialize(&mut de).ok()?;
    Some(parse_explore_state(&val))
}

fn parse_explore_state(state: &Value) -> crate::models::ExplorePage {
    use crate::models::{ExploreLayout, ExplorePage, ExploreSection};

    let title = value_to_string(state.get("title"));
    let sections = state
        .get("sections")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|sec| {
                    let layout_str = value_to_string(sec.get("layout"));
                    let layout = match layout_str.as_str() {
                        "large-card" => ExploreLayout::LargeCard,
                        "grid" => ExploreLayout::Grid,
                        _ => ExploreLayout::HorizontalGrid,
                    };
                    let title = sec
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    let id = value_to_string(sec.get("group_id"));
                    let items: Vec<crate::models::ExploreItem> = sec
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(parse_explore_item).collect())
                        .unwrap_or_default();
                    if items.is_empty() {
                        None
                    } else {
                        Some(ExploreSection {
                            id,
                            title,
                            layout,
                            items,
                        })
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    ExplorePage {
        title: if title.is_empty() {
            "Explore".to_string()
        } else {
            title
        },
        sections,
    }
}

fn extract_explore_picture(item: &Value, default_kind: &str, size: u32) -> String {
    let pics = item
        .get("pictures")
        .and_then(Value::as_array)
        .or_else(|| {
            item.get("data")
                .and_then(|d| d.get("pictures"))
                .and_then(Value::as_array)
        });
    if let Some(arr) = pics
        && let Some(first) = arr.first()
    {
        let md5 = value_to_string(first.get("md5"));
        let kind = value_to_string(first.get("type"));
        if !md5.is_empty() {
            return picture_url_from_md5(
                if kind.is_empty() { default_kind } else { &kind },
                &md5,
                size,
            );
        }
    }
    String::new()
}

fn parse_explore_item(item: &Value) -> Option<crate::models::ExploreItem> {
    use crate::models::{ExploreChannelTile, ExploreItem};

    let item_type = value_to_string(item.get("type"));
    let data = item.get("data").unwrap_or(item);
    let title = value_to_string(item.get("title"));
    let subtitle = value_to_string(item.get("subtitle"));

    match item_type.as_str() {
        "channel" => {
            let target = value_to_string(item.get("target"));
            if title.is_empty() || target.is_empty() {
                return None;
            }
            let t_low = target.to_ascii_lowercase();
            if t_low.starts_with("/story/")
                || t_low == "/channels/mydeezeryear"
                || t_low == "/channels/games"
                || t_low == "/concerts"
                || t_low.starts_with("/concerts/")
            {
                return None;
            }
            let bg = item
                .get("background_color")
                .or_else(|| data.get("background_color"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let artwork_url = extract_explore_picture(item, "misc", 250);
            Some(ExploreItem::Channel(ExploreChannelTile {
                id: value_to_string(item.get("id")),
                title,
                target,
                background_color: bg,
                artwork_url,
            }))
        }
        "playlist" => {
            let mut pl = parse_gw_playlist(data, "");
            if pl.id.is_empty() {
                pl.id = value_to_string(item.get("id"));
            }
            if pl.name.is_empty() {
                pl.name = title;
            }
            if pl.artwork_url.is_empty() {
                pl.artwork_url = extract_explore_picture(item, "playlist", 250);
            }
            if pl.id.is_empty() {
                return None;
            }
            Some(ExploreItem::Playlist {
                playlist: pl,
                subtitle,
            })
        }
        "album" => {
            let id = {
                let d = value_to_string(data.get("ALB_ID"));
                if d.is_empty() {
                    value_to_string(item.get("id"))
                } else {
                    d
                }
            };
            if id.is_empty() {
                return None;
            }
            let name = {
                let d = value_to_string(data.get("ALB_TITLE"));
                if d.is_empty() { title } else { d }
            };
            let artist_name = value_to_string(data.get("ART_NAME"));
            let artist_id = value_to_string(data.get("ART_ID"));
            let pic = value_to_string(data.get("ALB_PICTURE"));
            let artwork_url = if !pic.is_empty() {
                cover_url_from_md5(&pic, 250)
            } else {
                extract_explore_picture(item, "cover", 250)
            };
            let resolved_artist = if artist_name.is_empty() {
                subtitle.strip_prefix("by ").unwrap_or(&subtitle).to_string()
            } else {
                artist_name
            };
            Some(ExploreItem::Album {
                album: Album {
                    id,
                    name,
                    artists: if resolved_artist.is_empty() {
                        Vec::new()
                    } else {
                        vec![Artist {
                            id: artist_id,
                            name: resolved_artist,
                            ..Default::default()
                        }]
                    },
                    artwork_url,
                    release_date: value_to_string(data.get("PHYSICAL_RELEASE_DATE")),
                    ..Default::default()
                },
                subtitle,
            })
        }
        "show" => {
            let id = {
                let d = value_to_string(data.get("SHOW_ID"));
                if d.is_empty() {
                    value_to_string(item.get("id"))
                } else {
                    d
                }
            };
            if id.is_empty() {
                return None;
            }
            let name = {
                let d = value_to_string(data.get("SHOW_NAME"));
                if d.is_empty() { title } else { d }
            };
            let description = {
                let d = value_to_string(data.get("SHOW_DESCRIPTION"));
                if d.is_empty() { subtitle } else { d }
            };
            let md5 = value_to_string(data.get("SHOW_ART_MD5"));
            let artwork_url = if !md5.is_empty() {
                picture_url_from_md5("talk", &md5, 250)
            } else {
                extract_explore_picture(item, "talk", 250)
            };
            Some(ExploreItem::Podcast(Podcast {
                id,
                name,
                description,
                artwork_url,
                ..Default::default()
            }))
        }
        "song" => {
            let track = parse_gw_track(data);
            if track.id.is_empty() {
                None
            } else {
                Some(ExploreItem::Track(Box::new(track)))
            }
        }
        _ => None,
    }
}
