//! Real-time Deezer live WebSocket client (`wss://live.deezer.com/ws/{USER_TOKEN}`).
//!
//! Pure-Rust TLS via `rustls` (`ring` crypto provider + `webpki-roots`), zero OpenSSL
//! or C TLS bindings. Subscribes to two official channels:
//! 1. `{USER_ID}_{USER_ID}_STREAM`:
//!    - Broadcasts `ACTION: "PLAY", APP: "LIMITATION"` whenever `deezrs` starts or
//!      switches playback so actively playing official Deezer clients immediately pause.
//!    - Receives foreign `LIMITATION` / `PLAY` frames in <100 ms when another Deezer
//!      client starts playing.
//! 2. `{USER_ID}_{USER_ID}_QueueSynchronizer`:
//!    - Broadcasts `QSReliveMessageV1` (`{ previousCloudId, newCloudId, version: 1 }`)
//!      after every accepted `KmpQsPushQueueState` or `KmpQsPatchQueueState` so paused
//!      official Deezer Web / Desktop / Mobile clients immediately pull `KmpQsQueueState`
//!      on every skip, seek, pause, repeat/shuffle toggle, and queue edit.
//!    - Receives foreign `QSReliveMessageV1` frames in <100 ms so `deezrs` mirrors
//!      queue edits and track changes from other clients immediately.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{COOKIE, ORIGIN, USER_AGENT};
use tokio_tungstenite::{Connector, connect_async_tls_with_config};
use tracing::{debug, info, warn};

use crate::client::DeezerClient;
use crate::queue_sync::new_uuid_v4;

const LIVE_WS_VERSION: &str = "800010";
const LIVE_WS_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) deezrs/0.1 Chrome/140.0.0.0 Safari/537.36";
const PING_INTERVAL: Duration = Duration::from_secs(25);
const QUEUE_SYNC_CHANNEL_SUFFIX: &str = "QueueSynchronizer";
const RECENT_SENT_VERSIONS_CAP: usize = 32;

/// Real-time events received from `wss://live.deezer.com/ws/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// Connected and subscribed to `_STREAM` and `_QueueSynchronizer`.
    Connected,
    /// Disconnected (will reconnect automatically).
    Disconnected,
    /// Another Deezer client on this account started playing `track_id` (`_STREAM`).
    RemotePlaybackStarted {
        track_id: String,
        remote_uniqid: String,
    },
    /// Another Deezer client committed a new cloud queue version (`_QueueSynchronizer`).
    QueueStateUpdated {
        previous_cloud_id: Option<String>,
        new_cloud_id: String,
    },
}

enum LiveWsCmd {
    AnnouncePlay(String),
    AnnounceQueueSync {
        previous_cloud_id: Option<String>,
        new_cloud_id: String,
    },
}

/// Handle to the background `wss://live.deezer.com/ws/` task.
///
/// Dropping the handle (or calling [`Self::shutdown`]) cleanly closes the socket.
#[derive(Debug)]
pub struct LiveWsHandle {
    session_uuid: String,
    cmd_tx: mpsc::UnboundedSender<LiveWsCmd>,
    shutdown_tx: watch::Sender<bool>,
}

impl LiveWsHandle {
    /// Spawn the background `live.deezer.com` WebSocket supervisor bound to `client`.
    pub fn start(client: Arc<DeezerClient>) -> (Self, broadcast::Receiver<LiveEvent>) {
        let session_uuid = new_uuid_v4();
        let (event_tx, event_rx) = broadcast::channel(64);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let uuid_clone = session_uuid.clone();
        tokio::spawn(run_live_ws_loop(
            client,
            uuid_clone,
            cmd_rx,
            event_tx,
            shutdown_rx,
        ));

        (
            Self {
                session_uuid,
                cmd_tx,
                shutdown_tx,
            },
            event_rx,
        )
    }

    /// Unique session UUID sent as `VALUE.UNIQID` in `_STREAM` messages.
    pub fn session_uuid(&self) -> &str {
        &self.session_uuid
    }

    /// Broadcast `ACTION: "PLAY", APP: "LIMITATION"` for `track_id` on `{uid}_{uid}_STREAM`.
    /// Non-blocking; queues the latest track ID if the socket is momentarily reconnecting.
    pub fn announce_play(&self, track_id: impl Into<String>) {
        let tid = track_id.into();
        if !tid.trim().is_empty() && !tid.starts_with("local:") {
            let _ = self.cmd_tx.send(LiveWsCmd::AnnouncePlay(tid));
        }
    }

    /// Broadcast `QSReliveMessageV1` on `{uid}_{uid}_QueueSynchronizer` right after
    /// `KmpQsPushQueueState` or `KmpQsPatchQueueState` commits `new_cloud_id`.
    /// Non-blocking; wakes up paused official Deezer clients immediately.
    pub fn announce_queue_sync(
        &self,
        previous_cloud_id: Option<String>,
        new_cloud_id: impl Into<String>,
    ) {
        let new_id = new_cloud_id.into();
        if !new_id.trim().is_empty() {
            let _ = self.cmd_tx.send(LiveWsCmd::AnnounceQueueSync {
                previous_cloud_id: previous_cloud_id.filter(|s| !s.trim().is_empty()),
                new_cloud_id: new_id,
            });
        }
    }

    /// Stop the background WebSocket supervisor cleanly.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for LiveWsHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Format the Deezer `STREAM` channel string: `{USER_ID}_{USER_ID}_STREAM`.
pub fn stream_channel_name(user_id: &str) -> String {
    format!("{user_id}_{user_id}_STREAM")
}

/// Format the Deezer `QueueSynchronizer` channel string: `{USER_ID}_{USER_ID}_QueueSynchronizer`.
pub fn queue_sync_channel_name(user_id: &str) -> String {
    format!("{user_id}_{user_id}_{QUEUE_SYNC_CHANNEL_SUFFIX}")
}

/// Build the `["sub", "{uid}_{uid}_STREAM"]` JSON text frame.
pub fn build_subscribe_frame(user_id: &str) -> String {
    json!(["sub", stream_channel_name(user_id)]).to_string()
}

/// Build the `["sub", "{uid}_{uid}_QueueSynchronizer"]` JSON text frame.
pub fn build_queue_sync_subscribe_frame(user_id: &str) -> String {
    json!(["sub", queue_sync_channel_name(user_id)]).to_string()
}

/// Build the `["send", "{uid}_{uid}_STREAM", { "ACTION": "PLAY", "APP": "LIMITATION", ... }]` frame.
pub fn build_stream_play_frame(user_id: &str, session_uuid: &str, track_id: &str) -> String {
    json!([
        "send",
        stream_channel_name(user_id),
        {
            "ACTION": "PLAY",
            "APP": "LIMITATION",
            "VALUE": {
                "USER_ID": user_id,
                "UNIQID": session_uuid,
                "SNG_ID": track_id,
            }
        }
    ])
    .to_string()
}

/// Build the `["send", "{uid}_{uid}_QueueSynchronizer", { "previousCloudId": ..., "newCloudId": ..., "version": 1 }]`
/// (`QSReliveMessageV1`) JSON text frame.
pub fn build_queue_sync_frame(
    user_id: &str,
    previous_cloud_id: Option<&str>,
    new_cloud_id: &str,
) -> String {
    json!([
        "send",
        queue_sync_channel_name(user_id),
        {
            "previousCloudId": previous_cloud_id,
            "newCloudId": new_cloud_id,
            "version": 1,
        }
    ])
    .to_string()
}

/// Parse an incoming `_STREAM` WebSocket text frame from `live.deezer.com`.
///
/// Returns `Some(LiveEvent::RemotePlaybackStarted)` when another client (different
/// `UNIQID`) on the same `user_id` broadcasts `APP: "LIMITATION", ACTION: "PLAY"`.
pub fn parse_stream_frame(
    text: &str,
    own_user_id: &str,
    own_session_uuid: &str,
) -> Option<LiveEvent> {
    let arr = serde_json::from_str::<Value>(text).ok()?;
    let items = arr.as_array()?;
    if items.len() < 3 {
        return None;
    }
    let stanza = items[0].as_str()?;
    if stanza != "msg" && stanza != "send" {
        return None;
    }
    let channel = items[1].as_str()?;
    if !channel.to_ascii_uppercase().ends_with("_STREAM") {
        return None;
    }
    let payload = items[2].as_object()?;
    let app = payload.get("APP").and_then(Value::as_str)?;
    let action = payload.get("ACTION").and_then(Value::as_str)?;
    if !app.eq_ignore_ascii_case("LIMITATION") || !action.eq_ignore_ascii_case("PLAY") {
        return None;
    }

    let val = payload.get("VALUE")?.as_object()?;
    let msg_uid = value_str(val.get("USER_ID"))?;
    let remote_uniqid = value_str(val.get("UNIQID"))?;
    let track_id = value_str(val.get("SNG_ID")).unwrap_or_default();

    if msg_uid != own_user_id || remote_uniqid.is_empty() || remote_uniqid == own_session_uuid {
        return None;
    }

    Some(LiveEvent::RemotePlaybackStarted {
        track_id,
        remote_uniqid,
    })
}

/// Parse an incoming `_QueueSynchronizer` (`QSReliveMessageV1`) WebSocket text frame.
///
/// Ignores messages whose `newCloudId` is in `recent_sent_versions` (our own echoes).
pub fn parse_queue_sync_frame(
    text: &str,
    own_user_id: &str,
    recent_sent_versions: &VecDeque<String>,
) -> Option<LiveEvent> {
    let arr = serde_json::from_str::<Value>(text).ok()?;
    let items = arr.as_array()?;
    if items.len() < 3 {
        return None;
    }
    let stanza = items[0].as_str()?;
    if stanza != "msg" && stanza != "send" {
        return None;
    }
    let channel = items[1].as_str()?;
    let expected = queue_sync_channel_name(own_user_id);
    if !channel.eq_ignore_ascii_case(&expected) {
        return None;
    }
    let payload = items[2].as_object()?;
    let msg_ver = payload.get("version").and_then(Value::as_i64).unwrap_or(0);
    if msg_ver != 1 {
        return None;
    }
    let new_cloud_id = value_str(payload.get("newCloudId")).filter(|s| !s.is_empty())?;
    if recent_sent_versions.iter().any(|v| v == &new_cloud_id) {
        return None;
    }
    let previous_cloud_id = value_str(payload.get("previousCloudId")).filter(|s| !s.is_empty());

    Some(LiveEvent::QueueStateUpdated {
        previous_cloud_id,
        new_cloud_id,
    })
}

fn value_str(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn record_sent_version(recent: &mut VecDeque<String>, version: &str) {
    if recent.iter().any(|v| v == version) {
        return;
    }
    if recent.len() >= RECENT_SENT_VERSIONS_CAP {
        recent.pop_front();
    }
    recent.push_back(version.to_string());
}

#[allow(deprecated)] // Intentional: pure-Rust `ring` provider avoids C/CMake `aws-lc-sys`.
fn build_rustls_connector() -> Option<Connector> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Some(Connector::Rustls(Arc::new(cfg)))
}

async fn run_live_ws_loop(
    client: Arc<DeezerClient>,
    session_uuid: String,
    mut cmd_rx: mpsc::UnboundedReceiver<LiveWsCmd>,
    event_tx: broadcast::Sender<LiveEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff_secs = 1u64;
    let mut pending_play: Option<String> = None;
    let mut pending_qs: Option<(Option<String>, String)> = None;
    let mut recent_sent_versions: VecDeque<String> = VecDeque::with_capacity(RECENT_SENT_VERSIONS_CAP);
    let mut consecutive_failures = 0u32;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        // Drain any queued commands while disconnected, keeping the latest of each type.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                LiveWsCmd::AnnouncePlay(tid) => pending_play = Some(tid),
                LiveWsCmd::AnnounceQueueSync {
                    previous_cloud_id,
                    new_cloud_id,
                } => pending_qs = Some((previous_cloud_id, new_cloud_id)),
            }
        }

        let mut user_token = client.user_token();
        let mut user_id = client.user_id();
        if (user_token.is_empty() || user_id.is_empty() || consecutive_failures >= 2)
            && client.has_arl()
            && client.login().await.is_ok()
        {
            user_token = client.user_token();
            user_id = client.user_id();
        }

        if user_token.is_empty() || user_id.is_empty() {
            debug!("live.deezer.com WS waiting for USER_TOKEN / user_id");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                _ = shutdown_rx.changed() => break,
            }
            backoff_secs = (backoff_secs * 2).min(30);
            continue;
        }

        let base = client.endpoints().live_ws_url.trim_end_matches('/');
        let uri = format!("{base}/{user_token}?version={LIVE_WS_VERSION}");
        let is_tls = uri.starts_with("wss://");
        let mut req = match uri.into_client_request() {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e, "invalid live.deezer.com WS URI");
                break;
            }
        };
        let cookie = client.auth_cookie_header();
        if let Ok(v) = cookie.parse() {
            req.headers_mut().insert(COOKIE, v);
        }
        if let Ok(v) = "https://www.deezer.com".parse() {
            req.headers_mut().insert(ORIGIN, v);
        }
        if let Ok(v) = LIVE_WS_USER_AGENT.parse() {
            req.headers_mut().insert(USER_AGENT, v);
        }

        let connector = if is_tls {
            build_rustls_connector()
        } else {
            None
        };

        let connect_res = connect_async_tls_with_config(req, None, false, connector).await;
        let (ws_stream, _) = match connect_res {
            Ok(pair) => pair,
            Err(e) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                debug!(error = %e, backoff_secs, "live.deezer.com WS connect failed");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = shutdown_rx.changed() => break,
                }
                backoff_secs = (backoff_secs * 2).min(30);
                continue;
            }
        };

        backoff_secs = 1;
        consecutive_failures = 0;
        let (mut ws_tx, mut ws_rx) = ws_stream.split();

        let sub_stream = build_subscribe_frame(&user_id);
        let sub_qs = build_queue_sync_subscribe_frame(&user_id);
        if let Err(e) = ws_tx.send(WsMessage::Text(sub_stream.into())).await {
            debug!(error = %e, "failed to subscribe to STREAM channel");
            continue;
        }
        if let Err(e) = ws_tx.send(WsMessage::Text(sub_qs.into())).await {
            debug!(error = %e, "failed to subscribe to QueueSynchronizer channel");
            continue;
        }
        info!(
            stream_channel = %stream_channel_name(&user_id),
            queue_sync_channel = %queue_sync_channel_name(&user_id),
            "connected to live.deezer.com WS"
        );
        let _ = event_tx.send(LiveEvent::Connected);

        if let Some((prev_id, new_id)) = pending_qs.take() {
            record_sent_version(&mut recent_sent_versions, &new_id);
            let frame = build_queue_sync_frame(&user_id, prev_id.as_deref(), &new_id);
            if ws_tx.send(WsMessage::Text(frame.into())).await.is_ok() {
                info!(new_cloud_id = %new_id, "broadcasted queued QueueSynchronizer update");
            }
        }
        if let Some(tid) = pending_play.take() {
            let frame = build_stream_play_frame(&user_id, &session_uuid, &tid);
            if ws_tx.send(WsMessage::Text(frame.into())).await.is_ok() {
                info!(track_id = %tid, "broadcasted queued LIMITATION PLAY on live.deezer.com WS");
            }
        }

        let mut ping_interval = tokio::time::interval(PING_INTERVAL);
        ping_interval.tick().await; // consume immediate tick

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        let _ = ws_tx.send(WsMessage::Close(None)).await;
                        return;
                    }
                }
                _ = ping_interval.tick() => {
                    if ws_tx.send(WsMessage::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(LiveWsCmd::AnnouncePlay(tid)) => {
                            let frame = build_stream_play_frame(&user_id, &session_uuid, &tid);
                            if ws_tx.send(WsMessage::Text(frame.into())).await.is_err() {
                                pending_play = Some(tid);
                                break;
                            }
                            info!(track_id = %tid, "broadcasted LIMITATION PLAY on live.deezer.com WS");
                        }
                        Some(LiveWsCmd::AnnounceQueueSync { previous_cloud_id, new_cloud_id }) => {
                            record_sent_version(&mut recent_sent_versions, &new_cloud_id);
                            let frame = build_queue_sync_frame(
                                &user_id,
                                previous_cloud_id.as_deref(),
                                &new_cloud_id,
                            );
                            if ws_tx.send(WsMessage::Text(frame.into())).await.is_err() {
                                pending_qs = Some((previous_cloud_id, new_cloud_id));
                                break;
                            }
                            info!(
                                prev_cloud_id = ?previous_cloud_id,
                                new_cloud_id = %new_cloud_id,
                                "broadcasted QueueSynchronizer update on live.deezer.com WS"
                            );
                        }
                        None => {
                            let _ = ws_tx.send(WsMessage::Close(None)).await;
                            return;
                        }
                    }
                }
                maybe_msg = ws_rx.next() => {
                    match maybe_msg {
                        Some(Ok(WsMessage::Text(text))) => {
                            if let Some(ev) = parse_queue_sync_frame(&text, &user_id, &recent_sent_versions) {
                                info!(?ev, "received foreign QueueSynchronizer event from live.deezer.com WS");
                                let _ = event_tx.send(ev);
                            } else if let Some(ev) = parse_stream_frame(&text, &user_id, &session_uuid) {
                                info!(?ev, "received foreign playback event from live.deezer.com WS");
                                let _ = event_tx.send(ev);
                            }
                        }
                        Some(Ok(WsMessage::Ping(payload))) => {
                            if ws_tx.send(WsMessage::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Binary(_))) => {}
                        Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                            break;
                        }
                        Some(Ok(WsMessage::Frame(_))) => {}
                    }
                }
            }
        }

        let _ = event_tx.send(LiveEvent::Disconnected);
        debug!(backoff_secs, "live.deezer.com WS disconnected; scheduling reconnect");
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            _ = shutdown_rx.changed() => break,
        }
        backoff_secs = (backoff_secs * 2).min(30);
    }
}
