//! Official Deezer Pipe GraphQL client (`pipe.deezer.com/api`) for cloud queue sync.
//!
//! Uses pure-Rust `reqwest` (`rustls-tls`) shared with [`DeezerClient`], exchanging the
//! session ARL/SID cookies at `auth.deezer.com/login/arl?jo=p&rto=c&i=c` for a short-lived
//! Bearer JWT (cached with single-flight refresh on expiry or HTTP 401).
//!
//! Wire operations match official Deezer clients (`KmpQsQueueState`,
//! `KmpQsPushQueueState`, `KmpQsPatchQueueState`).

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, warn};

use crate::client::DeezerClient;
use crate::error::{DeezerError, Result};
use crate::models::{
    Album, Artist, ArtistInfo, HomeFeedItem, HomeSection, Playlist, Podcast, RecentlyPlayedItem,
    Track, picture_url_from_md5,
};
use crate::queue::RepeatMode;
use crate::queue_sync::{
    BoxFuture, CloudQueueBackend, DEFAULT_QUEUE_CONFIGURATION, QueueMutationOutcome,
    SyncedQueueItem, SyncedQueueSnapshot,
};

const PIPE_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) deezrs/0.1 Chrome/140.0.0.0 Safari/537.36";
const DEFAULT_JWT_TTL_SECS: u64 = 300;
const JWT_REFRESH_MARGIN_SECS: u64 = 30;

/// Exact `KmpQsQueueState` query used by official Deezer clients.
pub const QUERY_QUEUE_STATE: &str = "query KmpQsQueueState { me { lastKnownQueueState { __typename ...QueueStateFragment } } } fragment QueueFragment on QueueChunk { id contexts { id content } queueMetadata { queueId chunkMetadataList { id } } mediaList { id type contextId localQueueItemId } } fragment QueueStateFragment on QueueState { position progressMS repeatMode version lastClientDetails { userAgent localQueueID locallyUpdatedAt } queueConfiguration originalQueue { __typename ...QueueFragment } queue { __typename ...QueueFragment } }";

/// Exact `KmpQsPushQueueState` mutation used by official Deezer clients.
pub const MUTATION_PUSH_QUEUE_STATE: &str = "mutation KmpQsPushQueueState($clientDetails: PushQueueStateClientDetailsInput!, $mediaList: [PushQueueMediaInput!]!, $context: [PushQueueContextInput!]!, $position: Int!, $progressMS: Int, $previousVersion: String, $queueConfiguration: String!, $repeatMode: RepeatModeInput!) { pushQueueState(input: { clientDetails: $clientDetails position: $position progressMS: $progressMS previousVersion: $previousVersion queueConfiguration: $queueConfiguration repeatMode: $repeatMode contexts: $context mediaList: $mediaList } ) { __typename ... on PushQueueStateOutput { version updatedAt } ... on PushQueueStateError { isBadRequest conflict { __typename current { __typename ...QueueStateFragment } } } } } fragment QueueFragment on QueueChunk { id contexts { id content } queueMetadata { queueId chunkMetadataList { id } } mediaList { id type contextId localQueueItemId } } fragment QueueStateFragment on QueueState { position progressMS repeatMode version lastClientDetails { userAgent localQueueID locallyUpdatedAt } queueConfiguration originalQueue { __typename ...QueueFragment } queue { __typename ...QueueFragment } }";

/// Exact `KmpQsPatchQueueState` mutation used by official Deezer clients.
pub const MUTATION_PATCH_QUEUE_STATE: &str = "mutation KmpQsPatchQueueState($clientDetails: PatchQueueStateClientDetailsInput!, $queueEvents: [PatchQueueStateEventInput!]!, $position: Int!, $progressMS: Int, $previousVersion: String!, $queueConfiguration: String!, $repeatMode: RepeatModeInput!) { patchQueueState(input: { clientDetails: $clientDetails position: $position progressMS: $progressMS previousVersion: $previousVersion queueConfiguration: $queueConfiguration repeatMode: $repeatMode queueEvents: $queueEvents } ) { __typename ... on PatchQueueStateOutput { version updatedAt } ... on PatchQueueStateError { isBadRequest conflict { __typename current { __typename ...QueueStateFragment } } } } } fragment QueueFragment on QueueChunk { id contexts { id content } queueMetadata { queueId chunkMetadataList { id } } mediaList { id type contextId localQueueItemId } } fragment QueueStateFragment on QueueState { position progressMS repeatMode version lastClientDetails { userAgent localQueueID locallyUpdatedAt } queueConfiguration originalQueue { __typename ...QueueFragment } queue { __typename ...QueueFragment } }";

/// Official `me.recentlyPlayed` GraphQL query returning synced Homepage
/// containers (Albums, Playlists, Artists, Podcasts, and Flow).
pub const QUERY_RECENTLY_PLAYED: &str = "query RecentlyPlayed($first: Int!) { me { recentlyPlayed(first: $first, support: [ALBUM, PLAYLIST, ARTIST, PODCAST, FLOW, FLOW_CONFIG]) { edges { node { __typename ... on Album { id displayTitle contributorNames releaseDate isExplicit tracksCount cover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Playlist { id title isFromFavoriteTracks estimatedTracksCount owner { id name } picture { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Artist { id name fansCount picture { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Podcast { id displayTitle description cover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Flow { id title subTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on FlowConfig { id title } } } } } }";

/// Official `me.recommendations.hotTracks` GraphQL query powering personalized
/// "Mixes inspired by..." track seeds on Deezer's Homepage.
pub const QUERY_RECOMMENDED_HOT_TRACKS: &str = "query RecommendedHotTracks { me { recommendations { hotTracks { id title duration isExplicit contributorNames album { id displayTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } } } } } }";

/// Primary server-driven Homepage feed query (`dynamicPage(uri: "home")`).
pub const QUERY_HOME_DYNAMIC_PAGE: &str = "fragment HomeItemFields on HorizontalGridSectionContentItem { __typename ... on Album { id displayTitle contributorNames releaseDate isExplicit tracksCount cover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Playlist { id title isFromFavoriteTracks estimatedTracksCount fansCount owner { id name } picture { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Artist { id name fansCount picture { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Podcast { id displayTitle description cover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on SmartTracklist { id title subTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } mosaicCover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Flow { id title subTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } } } query HomeDynamicPage { dynamicPage(uri: \"home\") { uri title sections(first: 20) { edges { node { __typename ... on HorizontalGridSection { id title subtitle content { items { nodes { item { ...HomeItemFields } } } } } ... on GridOneLineSection { id title subtitle content { items { nodes { item { ...HomeItemFields } } } } } ... on SmallHorizontalGridSection { id title subtitle content { items { nodes { item { ...HomeItemFields } } } } } } } } } }";

/// Structured fallback Homepage feed query (`me.madeForMe` + `me.recommendations`).
pub const QUERY_HOME_FALLBACK: &str = "query HomeFallbackFeed { me { madeForMe(first: 12) { edges { node { __typename ... on SmartTracklist { id title subTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } mosaicCover { id urls(pictureRequest: { width: 250, height: 250 }) } } ... on Flow { id title subTitle cover { id urls(pictureRequest: { width: 250, height: 250 }) } } } } } recommendations { artistPlaylists(first: 12) { edges { node { id title estimatedTracksCount fansCount owner { id name } picture { id urls(pictureRequest: { width: 250, height: 250 }) } } } } newReleases(first: 12) { edges { node { id displayTitle contributorNames releaseDate isExplicit tracksCount cover { id urls(pictureRequest: { width: 250, height: 250 }) } } } } playlists(first: 12) { edges { node { id title estimatedTracksCount fansCount owner { id name } picture { id urls(pictureRequest: { width: 250, height: 250 }) } } } } artists(first: 12) { edges { node { id name fansCount picture { id urls(pictureRequest: { width: 250, height: 250 }) } } } } } } }";

/// Fetch track IDs for a `SmartTracklist` (e.g. "My top November", "Electro Pop").
pub const QUERY_SMART_TRACKLIST_TRACKS: &str = "query SmartTracklistTracks($id: String!) { smartTracklist(smartTracklistId: $id) { id title rawTracks { id } } }";

#[derive(Debug, Default)]
struct CachedJwt {
    token: Option<String>,
    expires_at: Option<Instant>,
}

/// Official Deezer `pipe.deezer.com/api` implementation of [`CloudQueueBackend`].
pub struct DeezerPipeQueueBackend {
    client: Arc<DeezerClient>,
    jwt: AsyncMutex<CachedJwt>,
}

impl std::fmt::Debug for DeezerPipeQueueBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeezerPipeQueueBackend")
            .field("pipe_url", &self.client.endpoints().pipe_url)
            .finish()
    }
}

impl DeezerPipeQueueBackend {
    /// Construct a Pipe GraphQL queue backend bound to `client`'s session & HTTP stack.
    pub fn new(client: Arc<DeezerClient>) -> Self {
        Self {
            client,
            jwt: AsyncMutex::new(CachedJwt::default()),
        }
    }

    /// Fetch or return a cached Bearer JWT from `auth.deezer.com/login/arl`.
    pub async fn bearer_jwt(&self, force_refresh: bool) -> Result<String> {
        if !self.client.has_arl() {
            return Err(DeezerError::NotLoggedIn);
        }

        let mut guard = self.jwt.lock().await;
        if force_refresh {
            self.client.clear_autolog_jwt();
        } else {
            if let (Some(tok), Some(exp)) = (&guard.token, guard.expires_at)
                && Instant::now() + Duration::from_secs(JWT_REFRESH_MARGIN_SECS) < exp
            {
                return Ok(tok.clone());
            }
            if let Some((tok, exp)) = self.client.autolog_jwt()
                && Instant::now() + Duration::from_secs(JWT_REFRESH_MARGIN_SECS) < exp
            {
                guard.token = Some(tok.clone());
                guard.expires_at = Some(exp);
                return Ok(tok);
            }
        }

        let cookie = self.client.auth_cookie_header();
        let auth_url = &self.client.endpoints().auth_url;
        let resp = self
            .client
            .http_client()
            .post(auth_url)
            .header(COOKIE, cookie)
            .header(USER_AGENT, PIPE_USER_AGENT)
            .header(ORIGIN, "https://www.deezer.com")
            .header(REFERER, "https://www.deezer.com/")
            .send()
            .await
            .map_err(DeezerError::from_reqwest)?;

        let status = resp.status();
        let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;

        if status.as_u16() == 401 || status.as_u16() == 403 {
            guard.token = None;
            guard.expires_at = None;
            return Err(DeezerError::ArlExpired);
        }
        if !status.is_success() {
            return Err(DeezerError::Http {
                status: status.as_u16(),
                detail: format!("Pipe auth returned HTTP {}", status.as_u16()),
            });
        }

        let val: Value = serde_json::from_slice(&bytes)?;
        let jwt = val
            .get("jwt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(DeezerError::ArlExpired)?
            .to_string();

        let ttl_secs = compute_jwt_ttl_secs(&val);
        guard.token = Some(jwt.clone());
        guard.expires_at = Some(Instant::now() + Duration::from_secs(ttl_secs));
        debug!(ttl_secs, "acquired Pipe GraphQL JWT");
        Ok(jwt)
    }

    async fn execute_graphql(
        &self,
        operation_name: &str,
        query: &str,
        variables: Value,
    ) -> Result<Value> {
        let mut jwt = self.bearer_jwt(false).await?;
        for attempt in 0..2 {
            let payload = json!({
                "operationName": operation_name,
                "query": query,
                "variables": variables,
            });
            let resp = self
                .client
                .http_client()
                .post(&self.client.endpoints().pipe_url)
                .header(AUTHORIZATION, format!("Bearer {jwt}"))
                .header(CONTENT_TYPE, "application/json")
                .header(ORIGIN, "https://www.deezer.com")
                .header(REFERER, "https://www.deezer.com/")
                .header(USER_AGENT, PIPE_USER_AGENT)
                .json(&payload)
                .send()
                .await
                .map_err(DeezerError::from_reqwest)?;

            let status = resp.status();
            let bytes = resp.bytes().await.map_err(DeezerError::from_reqwest)?;

            if (status.as_u16() == 401 || status.as_u16() == 403) && attempt == 0 {
                jwt = self.bearer_jwt(true).await?;
                continue;
            }
            if !status.is_success() {
                return Err(DeezerError::Http {
                    status: status.as_u16(),
                    detail: format!(
                        "pipe {operation_name} returned HTTP {}",
                        status.as_u16()
                    ),
                });
            }

            let val: Value = serde_json::from_slice(&bytes)?;
            if let Some(errs) = val.get("errors").and_then(Value::as_array)
                && !errs.is_empty()
            {
                let summary = errs
                    .iter()
                    .filter_map(|e| e.get("message").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("; ");
                let low = summary.to_ascii_lowercase();
                if attempt == 0
                    && (low.contains("unauthenticated")
                        || low.contains("unauthorized")
                        || low.contains("jwt")
                        || low.contains("expired"))
                {
                    jwt = self.bearer_jwt(true).await?;
                    continue;
                }
                if val.get("data").is_none() || val.get("data") == Some(&Value::Null) {
                    return Err(DeezerError::GwApi {
                        method: format!("pipe:{operation_name}"),
                        detail: if summary.is_empty() {
                            errs[0].to_string()
                        } else {
                            summary
                        },
                    });
                }
            }
            return Ok(val);
        }

        Err(DeezerError::ArlExpired)
    }

    /// Fetch the user's official synced Homepage "Recently played" carousel
    /// (`me.recentlyPlayed` on `pipe.deezer.com/api`) containing Albums, Playlists,
    /// Artists, Podcasts, and Flow entries.
    pub async fn fetch_recently_played(&self, first: usize) -> Result<Vec<RecentlyPlayedItem>> {
        let limit = first.clamp(1, 50) as u64;
        let val = self
            .execute_graphql(
                "RecentlyPlayed",
                QUERY_RECENTLY_PLAYED,
                json!({ "first": limit }),
            )
            .await?;

        let edges = val
            .get("data")
            .and_then(|d| d.get("me"))
            .and_then(|m| m.get("recentlyPlayed"))
            .and_then(|rp| rp.get("edges"))
            .and_then(Value::as_array);
        let Some(edges) = edges else {
            return Ok(Vec::new());
        };

        let mut out = Vec::with_capacity(edges.len());
        let mut seen = std::collections::HashSet::new();
        for edge in edges {
            let Some(node) = edge.get("node") else {
                continue;
            };
            if let Some(item) = parse_recently_played_node(node) {
                let key = (item.kind_key(), item.id().to_string());
                if !key.1.is_empty() && seen.insert(key) {
                    out.push(item);
                }
            }
        }
        Ok(out)
    }

    /// Fetch personalized track-mix seeds from `me.recommendations.hotTracks`
    /// on `pipe.deezer.com/api` for the Homepage "Mixes inspired by..." grid.
    pub async fn fetch_recommended_hot_tracks(&self) -> Result<Vec<Track>> {
        let val = self
            .execute_graphql(
                "RecommendedHotTracks",
                QUERY_RECOMMENDED_HOT_TRACKS,
                json!({}),
            )
            .await?;

        let arr = val
            .get("data")
            .and_then(|d| d.get("me"))
            .and_then(|m| m.get("recommendations"))
            .and_then(|r| r.get("hotTracks"))
            .and_then(Value::as_array);
        let Some(arr) = arr else {
            return Ok(Vec::new());
        };

        let mut out = Vec::with_capacity(arr.len());
        let mut seen = std::collections::HashSet::new();
        for node in arr {
            let id = node
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let name = node
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let duration_secs = node.get("duration").and_then(Value::as_u64).unwrap_or(0);
            let explicit = node
                .get("isExplicit")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let artists: Vec<Artist> = node
                .get("contributorNames")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|n| Artist {
                            id: String::new(),
                            name: n.to_string(),
                            role: None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let alb = node.get("album");
            let album_id = alb
                .and_then(|a| a.get("id"))
                .and_then(|v| {
                    v.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let album_name = alb
                .and_then(|a| a.get("displayTitle"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (artwork_url, artwork_md5) =
                pipe_picture_url(alb.and_then(|a| a.get("cover")), "cover");

            out.push(Track {
                id,
                name,
                artists,
                album_id,
                album_name,
                duration_ms: duration_secs.saturating_mul(1000),
                artwork_url,
                artwork_md5,
                explicit,
                ..Default::default()
            });
        }
        Ok(out)
    }

    /// Fetch Deezer's auto-generated personalized Homepage feed below Flow:
    /// tries `dynamicPage(uri: "home")` first, falling back to `me.madeForMe`
    /// + `me.recommendations` if `dynamicPage` returns empty or errors.
    pub async fn fetch_home_feed(&self) -> Result<Vec<HomeSection>> {
        match self
            .execute_graphql("HomeDynamicPage", QUERY_HOME_DYNAMIC_PAGE, json!({}))
            .await
        {
            Ok(val) => {
                let sections = parse_dynamic_page_sections(&val);
                if !sections.is_empty() {
                    return Ok(sections);
                }
                warn!("dynamicPage(home) returned no sections; using madeForMe fallback");
            }
            Err(e) => warn!(error = %e, "dynamicPage(home) failed; using madeForMe fallback"),
        }

        let val = self
            .execute_graphql("HomeFallbackFeed", QUERY_HOME_FALLBACK, json!({}))
            .await?;
        Ok(parse_fallback_home_sections(&val))
    }

    /// Fetch track IDs for a `SmartTracklist` ("Made for you, every day" / "Feeling nostalgic?")
    /// and hydrate them via `song.getListData`.
    pub async fn fetch_smart_tracklist_tracks(&self, smart_id: &str) -> Result<Vec<Track>> {
        let val = self
            .execute_graphql(
                "SmartTracklistTracks",
                QUERY_SMART_TRACKLIST_TRACKS,
                json!({ "id": smart_id }),
            )
            .await?;
        let ids: Vec<String> = val
            .get("data")
            .and_then(|d| d.get("smartTracklist"))
            .and_then(|s| s.get("rawTracks"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| {
                        t.get("id").and_then(|v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                        })
                    })
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.client.tracks_by_ids(&ids).await
    }
}

fn parse_dynamic_page_sections(val: &Value) -> Vec<HomeSection> {
    let Some(edges) = val
        .get("data")
        .and_then(|d| d.get("dynamicPage"))
        .and_then(|dp| dp.get("sections"))
        .and_then(|s| s.get("edges"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (idx, edge) in edges.iter().enumerate() {
        let Some(node) = edge.get("node") else {
            continue;
        };
        let title = node
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        // Skip sections already rendered natively at the top of Home.
        let low = title.to_ascii_lowercase();
        if low.contains("recently played") || low.contains("mixes inspired") || low == "flow" {
            continue;
        }
        let subtitle = node
            .get("subtitle")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let id = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("dyn-{idx}"));

        let items: Vec<HomeFeedItem> = node
            .get("content")
            .and_then(|c| c.get("items"))
            .and_then(|i| i.get("nodes"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|n| n.get("item").and_then(parse_home_feed_item))
                    .collect()
            })
            .unwrap_or_default();
        if !items.is_empty() {
            out.push(HomeSection {
                id,
                title,
                subtitle,
                items,
            });
        }
    }
    out
}

fn parse_fallback_home_sections(val: &Value) -> Vec<HomeSection> {
    let Some(me) = val.get("data").and_then(|d| d.get("me")) else {
        return Vec::new();
    };
    let mut out = Vec::new();

    if let Some(edges) = me
        .get("madeForMe")
        .and_then(|m| m.get("edges"))
        .and_then(Value::as_array)
    {
        let items: Vec<HomeFeedItem> = edges
            .iter()
            .filter_map(|e| e.get("node").and_then(parse_home_feed_item))
            .collect();
        if !items.is_empty() {
            out.push(HomeSection {
                id: "made-for-you".to_string(),
                title: "Made for you, every day".to_string(),
                subtitle: None,
                items,
            });
        }
    }

    let rec = me.get("recommendations");
    if let Some(edges) = rec
        .and_then(|r| r.get("artistPlaylists"))
        .and_then(|c| c.get("edges"))
        .and_then(Value::as_array)
    {
        let items: Vec<HomeFeedItem> = edges
            .iter()
            .filter_map(|e| e.get("node").and_then(parse_home_playlist_node))
            .collect();
        if !items.is_empty() {
            out.push(HomeSection {
                id: "rec-artist-playlists".to_string(),
                title: "Recently you've been loving...".to_string(),
                subtitle: None,
                items,
            });
        }
    }

    if let Some(edges) = rec
        .and_then(|r| r.get("newReleases"))
        .and_then(|c| c.get("edges"))
        .and_then(Value::as_array)
    {
        let items: Vec<HomeFeedItem> = edges
            .iter()
            .filter_map(|e| e.get("node").and_then(parse_home_album_node))
            .collect();
        if !items.is_empty() {
            out.push(HomeSection {
                id: "rec-new-releases".to_string(),
                title: "New releases for you".to_string(),
                subtitle: None,
                items,
            });
        }
    }

    if let Some(edges) = rec
        .and_then(|r| r.get("playlists"))
        .and_then(|c| c.get("edges"))
        .and_then(Value::as_array)
    {
        let items: Vec<HomeFeedItem> = edges
            .iter()
            .filter_map(|e| e.get("node").and_then(parse_home_playlist_node))
            .collect();
        if !items.is_empty() {
            out.push(HomeSection {
                id: "rec-playlists".to_string(),
                title: "Playlists you'll love".to_string(),
                subtitle: Some("Handmade by our music curators".to_string()),
                items,
            });
        }
    }

    if let Some(edges) = rec
        .and_then(|r| r.get("artists"))
        .and_then(|c| c.get("edges"))
        .and_then(Value::as_array)
    {
        let items: Vec<HomeFeedItem> = edges
            .iter()
            .filter_map(|e| e.get("node").and_then(parse_home_artist_node))
            .collect();
        if !items.is_empty() {
            out.push(HomeSection {
                id: "rec-artists".to_string(),
                title: "Recommended artists".to_string(),
                subtitle: None,
                items,
            });
        }
    }

    out
}

fn parse_home_feed_item(node: &Value) -> Option<HomeFeedItem> {
    let typename = node.get("__typename").and_then(Value::as_str)?;
    match typename {
        "Album" => parse_home_album_node(node),
        "Playlist" => parse_home_playlist_node(node),
        "Artist" => parse_home_artist_node(node),
        "Podcast" => match parse_recently_played_node(node) {
            Some(RecentlyPlayedItem::Podcast(p)) => Some(HomeFeedItem::Podcast(p)),
            _ => None,
        },
        "Flow" => match parse_recently_played_node(node) {
            Some(RecentlyPlayedItem::Flow {
                id,
                title,
                subtitle,
                artwork_url,
            }) => Some(HomeFeedItem::Flow {
                id,
                title,
                subtitle,
                artwork_url,
            }),
            _ => None,
        },
        "SmartTracklist" => {
            let id = node
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            if id.is_empty() {
                return None;
            }
            let title = node
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let subtitle = node
                .get("subTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (mosaic_url, _) = pipe_picture_url(node.get("mosaicCover"), "cover");
            let artwork_url = if !mosaic_url.is_empty() {
                mosaic_url
            } else {
                pipe_picture_url(node.get("cover"), "cover").0
            };
            Some(HomeFeedItem::SmartTracklist {
                id,
                title,
                subtitle,
                artwork_url,
            })
        }
        _ => None,
    }
}

fn parse_home_album_node(node: &Value) -> Option<HomeFeedItem> {
    let mut obj = node.as_object()?.clone();
    obj.entry("__typename")
        .or_insert_with(|| Value::String("Album".to_string()));
    match parse_recently_played_node(&Value::Object(obj)) {
        Some(RecentlyPlayedItem::Album { album, explicit }) => {
            Some(HomeFeedItem::Album { album, explicit })
        }
        _ => None,
    }
}

fn parse_home_playlist_node(node: &Value) -> Option<HomeFeedItem> {
    let mut obj = node.as_object()?.clone();
    obj.entry("__typename")
        .or_insert_with(|| Value::String("Playlist".to_string()));
    let fans_count = node.get("fansCount").and_then(Value::as_u64).unwrap_or(0);
    match parse_recently_played_node(&Value::Object(obj)) {
        Some(RecentlyPlayedItem::Playlist(playlist)) => Some(HomeFeedItem::Playlist {
            playlist,
            fans_count,
            subtitle: String::new(),
        }),
        _ => None,
    }
}

fn parse_home_artist_node(node: &Value) -> Option<HomeFeedItem> {
    let mut obj = node.as_object()?.clone();
    obj.entry("__typename")
        .or_insert_with(|| Value::String("Artist".to_string()));
    match parse_recently_played_node(&Value::Object(obj)) {
        Some(RecentlyPlayedItem::Artist(a)) => Some(HomeFeedItem::Artist(a)),
        _ => None,
    }
}

fn pipe_picture_url(pic: Option<&Value>, fallback_kind: &str) -> (String, String) {
    let Some(pic) = pic else {
        return (String::new(), String::new());
    };
    let md5 = pic
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let first_url = pic
        .get("urls")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !first_url.is_empty() {
        (first_url, md5)
    } else if !md5.is_empty() {
        let kind = if md5.contains('-') && fallback_kind == "playlist" {
            "cover"
        } else {
            fallback_kind
        };
        (picture_url_from_md5(kind, &md5, 250), md5)
    } else {
        (String::new(), md5)
    }
}

fn parse_recently_played_node(node: &Value) -> Option<RecentlyPlayedItem> {
    let typename = node.get("__typename").and_then(Value::as_str)?;
    let id = node
        .get("id")
        .and_then(|v| {
            v.as_str()
                .map(ToOwned::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    if id.is_empty() {
        return None;
    }

    match typename {
        "Album" => {
            let name = node
                .get("displayTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let artists: Vec<Artist> = node
                .get("contributorNames")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|n| Artist {
                            id: String::new(),
                            name: n.to_string(),
                            role: None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (artwork_url, artwork_md5) = pipe_picture_url(node.get("cover"), "cover");
            let release_date = node
                .get("releaseDate")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let explicit = node
                .get("isExplicit")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let nb_tracks = node
                .get("tracksCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            Some(RecentlyPlayedItem::Album {
                album: Album {
                    id,
                    name,
                    artists,
                    artwork_url,
                    artwork_md5,
                    release_date,
                    nb_tracks,
                    ..Default::default()
                },
                explicit,
            })
        }
        "Playlist" => {
            let name = node
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_loved_track = node
                .get("isFromFavoriteTracks")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let track_count = node
                .get("estimatedTracksCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let owner = node
                .get("owner")
                .and_then(|o| o.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let owner_id = node
                .get("owner")
                .and_then(|o| o.get("id"))
                .and_then(|v| {
                    v.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let (artwork_url, _) = pipe_picture_url(node.get("picture"), "playlist");
            Some(RecentlyPlayedItem::Playlist(Playlist {
                id,
                name,
                description: String::new(),
                owner,
                owner_id,
                is_loved_track,
                status: crate::models::PlaylistStatus::Public,
                checksum: String::new(),
                date_mod: String::new(),
                track_count,
                artwork_url,
            }))
        }
        "Artist" => {
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let nb_fans = node.get("fansCount").and_then(Value::as_u64).unwrap_or(0);
            let (artwork_url, _) = pipe_picture_url(node.get("picture"), "artist");
            Some(RecentlyPlayedItem::Artist(ArtistInfo {
                id,
                name,
                artwork_url,
                nb_fans,
            }))
        }
        "Podcast" => {
            let name = node
                .get("displayTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let description = node
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (artwork_url, _) = pipe_picture_url(node.get("cover"), "talk");
            Some(RecentlyPlayedItem::Podcast(Podcast {
                id,
                name,
                description,
                artwork_url,
                episode_count: 0,
            }))
        }
        "Flow" | "FlowConfig" => {
            let title = node
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Flow")
                .to_string();
            let subtitle = node
                .get("subTitle")
                .and_then(Value::as_str)
                .unwrap_or("Infinite personalized mix")
                .to_string();
            let (artwork_url, _) = pipe_picture_url(node.get("cover"), "misc");
            Some(RecentlyPlayedItem::Flow {
                id,
                title,
                subtitle,
                artwork_url,
            })
        }
        _ => None,
    }
}

impl CloudQueueBackend for DeezerPipeQueueBackend {
    fn fetch_queue_state(&self) -> BoxFuture<'_, Result<Option<SyncedQueueSnapshot>>> {
        Box::pin(async move {
            let val = self
                .execute_graphql("KmpQsQueueState", QUERY_QUEUE_STATE, json!({}))
                .await?;
            let state_val = val
                .get("data")
                .and_then(|d| d.get("me"))
                .and_then(|m| m.get("lastKnownQueueState"));
            match state_val {
                Some(v) if !v.is_null() => Ok(parse_queue_state(v)),
                _ => Ok(None),
            }
        })
    }

    fn push_queue_state<'a>(
        &'a self,
        snapshot: &'a SyncedQueueSnapshot,
        previous_version: Option<&'a str>,
    ) -> BoxFuture<'a, Result<QueueMutationOutcome>> {
        Box::pin(async move {
            let vars = build_push_variables(snapshot, previous_version);
            let val = self
                .execute_graphql("KmpQsPushQueueState", MUTATION_PUSH_QUEUE_STATE, vars)
                .await?;
            let node = val
                .get("data")
                .and_then(|d| d.get("pushQueueState"))
                .ok_or_else(|| DeezerError::GwApi {
                    method: "pipe:KmpQsPushQueueState".to_string(),
                    detail: "missing pushQueueState field".to_string(),
                })?;
            parse_mutation_outcome(node, "PushQueueStateOutput", "PushQueueStateError")
        })
    }

    fn patch_queue_state<'a>(
        &'a self,
        snapshot: &'a SyncedQueueSnapshot,
        previous_version: &'a str,
    ) -> BoxFuture<'a, Result<QueueMutationOutcome>> {
        Box::pin(async move {
            let vars = build_patch_variables(snapshot, previous_version);
            let val = self
                .execute_graphql("KmpQsPatchQueueState", MUTATION_PATCH_QUEUE_STATE, vars)
                .await?;
            let node = val
                .get("data")
                .and_then(|d| d.get("patchQueueState"))
                .ok_or_else(|| DeezerError::GwApi {
                    method: "pipe:KmpQsPatchQueueState".to_string(),
                    detail: "missing patchQueueState field".to_string(),
                })?;
            parse_mutation_outcome(node, "PatchQueueStateOutput", "PatchQueueStateError")
        })
    }
}

/// Build the exact `KmpQsPushQueueState` GraphQL variables object.
pub fn build_push_variables(
    snapshot: &SyncedQueueSnapshot,
    previous_version: Option<&str>,
) -> Value {
    let media_list: Vec<Value> = snapshot
        .items
        .iter()
        .map(|item| {
            json!({
                "id": item.track_id,
                "type": "TRACK",
                "contextId": item.context_id,
                "localQueueItemId": item.local_queue_item_id,
                "unshuffledPosition": item.unshuffled_position,
            })
        })
        .collect();

    let contexts: Vec<Value> = snapshot
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let content = json!({
                "ctxId": snapshot.context_id,
                "ctxT": snapshot.context_type,
                "ctxC": format!("{},queue_index={i}", snapshot.context_id),
                "lt": "music_on_demand",
                "pipeTrackType": "full",
                "version": 2,
            })
            .to_string();
            json!({
                "id": item.context_id,
                "content": content,
            })
        })
        .collect();

    let queue_cfg = if snapshot.queue_configuration.trim().is_empty() {
        DEFAULT_QUEUE_CONFIGURATION
    } else {
        snapshot.queue_configuration.as_str()
    };

    json!({
        "clientDetails": {
            "localQueueID": snapshot.local_queue_id,
            "locallyUpdatedAt": snapshot.locally_updated_at,
        },
        "mediaList": media_list,
        "context": contexts,
        "position": snapshot.position,
        "progressMS": snapshot.progress_ms,
        "previousVersion": previous_version,
        "queueConfiguration": queue_cfg,
        "repeatMode": repeat_mode_to_wire(snapshot.repeat),
    })
}

/// Build the exact `KmpQsPatchQueueState` GraphQL variables object.
pub fn build_patch_variables(snapshot: &SyncedQueueSnapshot, previous_version: &str) -> Value {
    let queue_cfg = if snapshot.queue_configuration.trim().is_empty() {
        DEFAULT_QUEUE_CONFIGURATION
    } else {
        snapshot.queue_configuration.as_str()
    };

    json!({
        "clientDetails": {
            "localQueueID": snapshot.local_queue_id,
            "locallyUpdatedAt": snapshot.locally_updated_at,
        },
        "queueEvents": [],
        "position": snapshot.position,
        "progressMS": snapshot.progress_ms,
        "previousVersion": previous_version,
        "queueConfiguration": queue_cfg,
        "repeatMode": repeat_mode_to_wire(snapshot.repeat),
    })
}

fn parse_mutation_outcome(
    node: &Value,
    ok_typename: &str,
    err_typename: &str,
) -> Result<QueueMutationOutcome> {
    let typename = node
        .get("__typename")
        .and_then(Value::as_str)
        .unwrap_or_default();

    if typename == ok_typename || (typename.is_empty() && node.get("version").is_some()) {
        let version = node
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let updated_at = node
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        return Ok(QueueMutationOutcome::Accepted {
            version,
            updated_at,
        });
    }

    if typename == err_typename || node.get("conflict").is_some() || node.get("isBadRequest").is_some() {
        if let Some(current) = node
            .get("conflict")
            .and_then(|c| c.get("current"))
            .and_then(parse_queue_state)
        {
            return Ok(QueueMutationOutcome::Conflict(Box::new(current)));
        }
        if node
            .get("isBadRequest")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(QueueMutationOutcome::BadRequest);
        }
    }

    Err(DeezerError::GwApi {
        method: format!("pipe:{ok_typename}"),
        detail: format!("unexpected response shape: {node}"),
    })
}

/// Parse a GraphQL `QueueStateFragment` object into [`SyncedQueueSnapshot`].
pub fn parse_queue_state(v: &Value) -> Option<SyncedQueueSnapshot> {
    let queue_chunk = v.get("queue").filter(|q| !q.is_null())?;
    let items = parse_queue_chunk(queue_chunk);
    if items.is_empty() {
        return None;
    }

    let original_items = v
        .get("originalQueue")
        .filter(|q| !q.is_null())
        .map(parse_queue_chunk)
        .filter(|list| !list.is_empty());

    let (context_type, context_id) = extract_first_context(queue_chunk);
    let version = v
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let position = v
        .get("position")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let progress_ms = v
        .get("progressMS")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let repeat = repeat_mode_from_wire(
        v.get("repeatMode")
            .and_then(Value::as_str)
            .unwrap_or("NONE"),
    );

    let details = v.get("lastClientDetails");
    let local_queue_id = details
        .and_then(|d| d.get("localQueueID"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let locally_updated_at = details
        .and_then(|d| d.get("locallyUpdatedAt"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let remote_user_agent = details
        .and_then(|d| d.get("userAgent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let queue_configuration = v
        .get("queueConfiguration")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_QUEUE_CONFIGURATION)
        .to_string();

    let shuffle = original_items.is_some();
    let clamped_pos = position.min(items.len().saturating_sub(1));

    Some(SyncedQueueSnapshot {
        version,
        local_queue_id,
        locally_updated_at,
        items,
        original_items,
        position: clamped_pos,
        progress_ms,
        repeat,
        shuffle,
        context_type,
        context_id,
        remote_user_agent,
        queue_configuration,
    })
}

fn parse_queue_chunk(chunk: &Value) -> Vec<SyncedQueueItem> {
    let Some(arr) = chunk.get("mediaList").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let media_type = item.get("type").and_then(Value::as_str).unwrap_or("TRACK");
            if !media_type.eq_ignore_ascii_case("TRACK") {
                return None;
            }
            let track_id = match item.get("id") {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return None,
            };
            if track_id.is_empty() {
                return None;
            }
            let local_queue_item_id = item
                .get("localQueueItemId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let context_id = item
                .get("contextId")
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_string();
            Some(SyncedQueueItem {
                track_id,
                local_queue_item_id,
                context_id,
                unshuffled_position: i,
            })
        })
        .collect()
}

fn extract_first_context(chunk: &Value) -> (String, String) {
    if let Some(first) = chunk
        .get("contexts")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        && let Some(raw) = first.get("content").and_then(Value::as_str)
        && let Ok(parsed) = serde_json::from_str::<Value>(raw)
    {
        let ctx_t = parsed
            .get("ctxT")
            .and_then(Value::as_str)
            .unwrap_or("dynamic_page_track")
            .to_string();
        let ctx_id = parsed
            .get("ctxId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        return (ctx_t, ctx_id);
    }
    ("dynamic_page_track".to_string(), String::new())
}

fn repeat_mode_to_wire(mode: RepeatMode) -> &'static str {
    match mode {
        RepeatMode::Off => "NONE",
        RepeatMode::All => "ALL",
        RepeatMode::One => "ONE",
    }
}

fn repeat_mode_from_wire(raw: &str) -> RepeatMode {
    match raw.trim().to_ascii_uppercase().as_str() {
        "ALL" => RepeatMode::All,
        "ONE" => RepeatMode::One,
        _ => RepeatMode::Off,
    }
}

fn compute_jwt_ttl_secs(val: &Value) -> u64 {
    if let Some(exp_in) = val.get("expires_in").and_then(Value::as_u64) {
        return exp_in.clamp(60, 600);
    }
    if let Some(exp_ts) = val.get("expire").and_then(Value::as_u64) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if exp_ts > now {
            return (exp_ts - now).clamp(60, 600);
        }
    }
    DEFAULT_JWT_TTL_SECS
}
