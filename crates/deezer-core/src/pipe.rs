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
use tracing::debug;

use crate::client::DeezerClient;
use crate::error::{DeezerError, Result};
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
        if !force_refresh
            && let (Some(tok), Some(exp)) = (&guard.token, guard.expires_at)
            && Instant::now() + Duration::from_secs(JWT_REFRESH_MARGIN_SECS) < exp
        {
            return Ok(tok.clone());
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
