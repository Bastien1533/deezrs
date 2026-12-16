//! Local HTTP-mock & deterministic state-machine tests for Official Deezer Cloud Queue Sync
//! (`pipe.deezer.com/api` `KmpQs*` GraphQL protocol, `song.getListData` batch hydration,
//! conflict resolution & takeover, shuffle preservation, and local snapshot persistence).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use deezer_core::client::{DeezerClient, DeezerEndpoints};
use deezer_core::models::{Artist, Track};
use deezer_core::pipe::DeezerPipeQueueBackend;
use deezer_core::queue::{PlayQueue, RepeatMode};
use deezer_core::queue_sync::{
    CloudQueueBackend, DEFAULT_QUEUE_CONFIGURATION, MAX_CLOUD_QUEUE_ITEMS, PersistedQueueFile,
    QueueMutationOutcome, QueueSyncEngine, QueueSyncStatus, RemoteDecision, SyncedQueueItem,
    SyncedQueueSnapshot, format_remote_device_name, hydrate_snapshot, load_local_queue_snapshot,
    save_local_queue_snapshot,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct HttpReq {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct HttpResp {
    status: u16,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResp {
    fn json(status: u16, val: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body: serde_json::to_vec(val).unwrap(),
        }
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<HttpReq> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);

    Some(HttpReq {
        method,
        target,
        headers,
        body,
    })
}

async fn spawn_mock_server<F>(handler: F) -> String
where
    F: Fn(HttpReq) -> HttpResp + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                while let Some(req) = read_http_request(&mut stream).await {
                    let resp = h(req);
                    let mut head = format!(
                        "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
                        resp.status,
                        resp.content_type,
                        resp.body.len()
                    );
                    for (k, v) in resp.headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str("\r\n");
                    if stream.write_all(head.as_bytes()).await.is_err() {
                        break;
                    }
                    if stream.write_all(&resp.body).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    format!("http://{addr}")
}

fn endpoints_for(base: &str) -> DeezerEndpoints {
    DeezerEndpoints {
        gw_url: format!("{base}/gw"),
        media_url: format!("{base}/media"),
        rest_url: format!("{base}/rest"),
        auth_url: format!("{base}/auth"),
        pipe_url: format!("{base}/pipe"),
        live_ws_url: format!("{base}/ws/"),
    }
}

fn sample_track(id: &str, name: &str) -> Track {
    Track {
        id: id.to_string(),
        name: name.to_string(),
        duration_ms: 210_000,
        artists: vec![Artist {
            id: format!("art-{id}"),
            name: format!("Artist {id}"),
            role: None,
        }],
        album_id: format!("alb-{id}"),
        album_name: format!("Album {id}"),
        ..Default::default()
    }
}

fn login_response() -> HttpResp {
    let mut resp = HttpResp::json(
        200,
        &json!({
            "error": [],
            "results": {
                "checkForm": "tok_sync_test",
                "USER_TOKEN": "utok_live_999",
                "USER": {
                    "USER_ID": 4242,
                    "BLOG_NAME": "SyncTester",
                    "OPTIONS": {
                        "web_hq": true,
                        "web_lossless": true,
                        "license_token": "lic_123"
                    }
                },
                "OFFER_NAME": "Deezer HiFi"
            }
        }),
    );
    resp.headers
        .push(("Set-Cookie".to_string(), "sid=sid_sync_1; Path=/".to_string()));
    resp
}

#[allow(clippy::too_many_arguments)]
fn queue_state_json(
    version: &str,
    local_queue_id: &str,
    user_agent: &str,
    position: usize,
    progress_ms: u64,
    repeat_mode: &str,
    track_ids: &[&str],
    original_track_ids: Option<&[&str]>,
) -> Value {
    let make_chunk = |ids: &[&str]| {
        let media: Vec<Value> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                json!({
                    "id": id,
                    "type": "TRACK",
                    "contextId": i.to_string(),
                    "localQueueItemId": format!("item-{id}-{i}")
                })
            })
            .collect();
        let contexts: Vec<Value> = ids
            .iter()
            .enumerate()
            .map(|(i, _)| {
                json!({
                    "id": i.to_string(),
                    "content": "{\"ctxId\":\"14482629\",\"ctxT\":\"dynamic_page_track\",\"ctxC\":\"14482629,queue_index=0\",\"lt\":\"music_on_demand\",\"pipeTrackType\":\"full\",\"version\":2}"
                })
            })
            .collect();
        json!({
            "__typename": "QueueChunk",
            "id": "chunk-1",
            "contexts": contexts,
            "queueMetadata": {
                "queueId": "chunk-1",
                "chunkMetadataList": [{ "id": "chunk-1" }]
            },
            "mediaList": media
        })
    };

    json!({
        "__typename": "QueueState",
        "position": position,
        "progressMS": progress_ms,
        "repeatMode": repeat_mode,
        "version": version,
        "lastClientDetails": {
            "userAgent": user_agent,
            "localQueueID": local_queue_id,
            "locallyUpdatedAt": "2026-12-16T20:34:08.206Z"
        },
        "queueConfiguration": DEFAULT_QUEUE_CONFIGURATION,
        "originalQueue": original_track_ids.map(make_chunk),
        "queue": make_chunk(track_ids)
    })
}

#[tokio::test]
async fn tracks_by_ids_batches_over_100_and_preserves_order_and_duplicates() {
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let batch_calls_srv = batch_calls.clone();

    let base = spawn_mock_server(move |req| {
        if req.target.contains("method=deezer.getUserData") {
            return login_response();
        }
        if req.target.contains("method=song.getListData") {
            batch_calls_srv.fetch_add(1, Ordering::SeqCst);
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            let ids = body["sng_ids"].as_array().unwrap();
            assert!(ids.len() <= 100);
            let data: Vec<Value> = ids
                .iter()
                .filter_map(|id| {
                    let s = id.as_str()?;
                    if s == "missing_999" {
                        return None;
                    }
                    Some(json!({
                        "SNG_ID": s,
                        "SNG_TITLE": format!("Track {s}"),
                        "DURATION": "180",
                        "ART_ID": "10",
                        "ART_NAME": "Batch Artist",
                        "ALB_ID": "20",
                        "ALB_TITLE": "Batch Album",
                        "ALB_PICTURE": "abcdef0123456789"
                    }))
                })
                .collect();
            return HttpResp::json(200, &json!({ "error": [], "results": { "data": data } }));
        }
        HttpResp::json(404, &json!({ "error": "not found" }))
    })
    .await;

    let client = DeezerClient::with_endpoints("test_arl", endpoints_for(&base)).unwrap();
    client.login().await.unwrap();

    // 130 unique IDs + 1 duplicate + 1 missing track -> 2 batch requests (100 + 31).
    let mut requested: Vec<String> = (1..=130).map(|i| i.to_string()).collect();
    requested.push("5".to_string()); // duplicate
    requested.push("missing_999".to_string());

    let tracks = client.tracks_by_ids(&requested).await.unwrap();
    assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
    assert_eq!(tracks.len(), 131);
    assert_eq!(tracks[0].id, "1");
    assert_eq!(tracks[129].id, "130");
    assert_eq!(tracks[130].id, "5");
    assert_eq!(tracks[130].name, "Track 5");
}

#[tokio::test]
async fn pipe_jwt_caches_and_auto_refreshes_on_401() {
    let auth_calls = Arc::new(AtomicUsize::new(0));
    let auth_calls_srv = auth_calls.clone();

    let base = spawn_mock_server(move |req| {
        if req.target.contains("method=deezer.getUserData") {
            return login_response();
        }
        if req.target == "/auth" {
            assert_eq!(req.method, "POST");
            let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
            assert!(cookie.contains("arl=secret_arl"));
            assert!(cookie.contains("sid=sid_sync_1"));
            let n = auth_calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
            return HttpResp::json(200, &json!({ "jwt": format!("jwt_token_{n}"), "expires_in": 300 }));
        }
        if req.target == "/pipe" {
            assert_eq!(req.method, "POST");
            let auth = req.headers.get("authorization").cloned().unwrap_or_default();
            if auth == "Bearer jwt_token_1" {
                return HttpResp::json(401, &json!({ "error": "expired" }));
            }
            assert_eq!(auth, "Bearer jwt_token_2");
            let state = queue_state_json(
                "01a2808f-v1",
                "remote-client-uuid",
                "Deezer/8.0.10 Electron/38.4.0",
                1,
                4200,
                "ALL",
                &["101", "102", "103"],
                None,
            );
            return HttpResp::json(
                200,
                &json!({ "data": { "me": { "lastKnownQueueState": state } } }),
            );
        }
        HttpResp::json(404, &json!({}))
    })
    .await;

    let client = Arc::new(DeezerClient::with_endpoints("secret_arl", endpoints_for(&base)).unwrap());
    client.login().await.unwrap();

    let backend = DeezerPipeQueueBackend::new(client);
    let snap = backend.fetch_queue_state().await.unwrap().expect("snapshot");
    assert_eq!(auth_calls.load(Ordering::SeqCst), 2);
    assert_eq!(snap.version.as_deref(), Some("01a2808f-v1"));
    assert_eq!(snap.position, 1);
    assert_eq!(snap.progress_ms, 4200);
    assert_eq!(snap.repeat, RepeatMode::All);
    assert_eq!(snap.items.len(), 3);

    // Second fetch reuses cached jwt_token_2 without hitting /auth again.
    let _ = backend.fetch_queue_state().await.unwrap();
    assert_eq!(auth_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn pipe_queue_push_patch_conflict_and_takeover_roundtrip() {
    #[derive(Default)]
    struct ServerState {
        version: String,
        override_with_other_device: bool,
    }
    let srv_state = Arc::new(Mutex::new(ServerState::default()));
    let srv_state_clone = srv_state.clone();

    let base = spawn_mock_server(move |req| {
        if req.target.contains("method=deezer.getUserData") {
            return login_response();
        }
        if req.target == "/auth" {
            return HttpResp::json(200, &json!({ "jwt": "jwt_ok", "expires_in": 300 }));
        }
        if req.target == "/pipe" {
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            let op = body["operationName"].as_str().unwrap_or("");
            let vars = &body["variables"];

            let mut guard = srv_state_clone.lock().unwrap();
            match op {
                "KmpQsPushQueueState" => {
                    assert!(vars["clientDetails"]["localQueueID"].as_str().is_some());
                    assert_eq!(vars["mediaList"][0]["type"], "TRACK");
                    assert_eq!(vars["repeatMode"], "NONE");
                    let prev = vars["previousVersion"].as_str().unwrap_or("");
                    if guard.override_with_other_device && prev != "ver-other-3" {
                        let conflict = queue_state_json(
                            "ver-other-3",
                            "other-desktop-uuid",
                            "Deezer/8.0.10 Electron/38.4.0",
                            2,
                            9500,
                            "NONE",
                            &["501", "502", "503"],
                            None,
                        );
                        return HttpResp::json(
                            200,
                            &json!({
                                "data": {
                                    "pushQueueState": {
                                        "__typename": "PushQueueStateError",
                                        "isBadRequest": false,
                                        "conflict": {
                                            "__typename": "PushQueueStateConflict",
                                            "current": conflict
                                        }
                                    }
                                }
                            }),
                        );
                    }
                    let next_ver = if prev == "ver-other-3" {
                        "ver-deezrs-4"
                    } else {
                        "ver-deezrs-1"
                    };
                    guard.version = next_ver.to_string();
                    guard.override_with_other_device = false;
                    return HttpResp::json(
                        200,
                        &json!({
                            "data": {
                                "pushQueueState": {
                                    "__typename": "PushQueueStateOutput",
                                    "version": next_ver,
                                    "updatedAt": "2026-12-16T20:34:11.223Z"
                                }
                            }
                        }),
                    );
                }
                "KmpQsPatchQueueState" => {
                    let prev = vars["previousVersion"].as_str().unwrap_or("");
                    if guard.override_with_other_device && prev != "ver-other-3" {
                        let conflict = queue_state_json(
                            "ver-other-3",
                            "other-desktop-uuid",
                            "Mozilla/5.0 Deezer/8.0.10 Electron/38.4.0",
                            2,
                            9500,
                            "ONE",
                            &["501", "502", "503"],
                            None,
                        );
                        return HttpResp::json(
                            200,
                            &json!({
                                "data": {
                                    "patchQueueState": {
                                        "__typename": "PatchQueueStateError",
                                        "isBadRequest": false,
                                        "conflict": {
                                            "__typename": "PatchQueueStateConflict",
                                            "current": conflict
                                        }
                                    }
                                }
                            }),
                        );
                    }
                    guard.version = "ver-deezrs-2".to_string();
                    return HttpResp::json(
                        200,
                        &json!({
                            "data": {
                                "patchQueueState": {
                                    "__typename": "PatchQueueStateOutput",
                                    "version": "ver-deezrs-2",
                                    "updatedAt": "2026-12-16T20:34:13.434Z"
                                }
                            }
                        }),
                    );
                }
                _ => {}
            }
        }
        HttpResp::json(404, &json!({}))
    })
    .await;

    let client = Arc::new(DeezerClient::with_endpoints("arl_ok", endpoints_for(&base)).unwrap());
    client.login().await.unwrap();
    let backend = client.pipe_queue_backend();

    let mut q = PlayQueue::new();
    q.replace_all(
        vec![sample_track("10", "A"), sample_track("11", "B")],
        0,
    );
    let mut engine = QueueSyncEngine::new(Some("deezrs-uuid-1".into()), None);

    // 1. Initial Push -> ver-deezrs-1.
    let snap1 = engine
        .snapshot_from_queue(&q, 0, "album", "alb-1")
        .unwrap();
    let out1 = backend
        .push_queue_state(&snap1, engine.last_version())
        .await
        .unwrap();
    match out1 {
        QueueMutationOutcome::Accepted { version, .. } => {
            assert_eq!(version, "ver-deezrs-1");
            engine.record_push_accepted(version, snap1.content_fingerprint());
        }
        other => panic!("expected Accepted, got {other:?}"),
    }

    // 2. Normal Patch -> ver-deezrs-2.
    q.skip_next();
    let snap2 = engine
        .snapshot_from_queue(&q, 1200, "album", "alb-1")
        .unwrap();
    let out2 = backend
        .patch_queue_state(&snap2, engine.last_version().unwrap())
        .await
        .unwrap();
    match out2 {
        QueueMutationOutcome::Accepted { version, .. } => {
            assert_eq!(version, "ver-deezrs-2");
            engine.record_push_accepted(version, snap2.content_fingerprint());
        }
        other => panic!("expected Accepted, got {other:?}"),
    }

    // 3. Official desktop client overrides queue -> our Patch receives Conflict(ver-other-3).
    srv_state.lock().unwrap().override_with_other_device = true;
    let out3 = backend
        .patch_queue_state(&snap2, engine.last_version().unwrap())
        .await
        .unwrap();
    let remote = match out3 {
        QueueMutationOutcome::Conflict(snap) => *snap,
        other => panic!("expected Conflict, got {other:?}"),
    };
    assert_eq!(remote.version.as_deref(), Some("ver-other-3"));
    assert_eq!(remote.position, 2);
    assert_eq!(remote.progress_ms, 9500);
    assert_eq!(remote.repeat, RepeatMode::One);

    // 4. Official behavior: while playing, reconcile_remote auto-adopts & stops local playback!
    match engine.reconcile_remote(remote.clone(), true) {
        RemoteDecision::AutoAdopt {
            device_name,
            stop_playback,
            ..
        } => {
            assert_eq!(device_name, "Deezer Desktop");
            assert!(stop_playback);
        }
        other => panic!("expected AutoAdopt with stop_playback while playing, got {other:?}"),
    }
    assert_eq!(engine.last_version(), Some("ver-other-3"));

    // 5. User plays/takes over in deezrs -> pushes with previousVersion = ver-other-3 -> ver-deezrs-4!
    let prev_for_takeover = engine.last_version().unwrap().to_string();
    assert_eq!(prev_for_takeover, "ver-other-3");
    let out4 = backend
        .push_queue_state(&snap2, Some(&prev_for_takeover))
        .await
        .unwrap();
    match out4 {
        QueueMutationOutcome::Accepted { version, .. } => {
            assert_eq!(version, "ver-deezrs-4");
            engine.record_push_accepted(version, snap2.content_fingerprint());
        }
        other => panic!("expected takeover Accepted, got {other:?}"),
    }
    assert_eq!(engine.last_version(), Some("ver-deezrs-4"));
    assert!(engine.pending_remote().is_none());
}

#[test]
fn queue_sync_engine_auto_adopt_paused_vs_prompt_playing_and_no_self_echo() {
    let mut engine = QueueSyncEngine::new(Some("my-client-id".into()), Some("v1".into()));

    let make_remote = |ver: &str, client_id: &str, ua: &str, tids: &[&str]| SyncedQueueSnapshot {
        version: Some(ver.to_string()),
        local_queue_id: client_id.to_string(),
        locally_updated_at: "2026-12-16T20:34:00.000Z".to_string(),
        items: tids
            .iter()
            .enumerate()
            .map(|(i, id)| SyncedQueueItem {
                track_id: (*id).to_string(),
                local_queue_item_id: format!("li-{i}"),
                context_id: i.to_string(),
                unshuffled_position: i,
            })
            .collect(),
        original_items: None,
        position: 0,
        progress_ms: 5000,
        repeat: RepeatMode::Off,
        shuffle: false,
        context_type: "album".to_string(),
        context_id: "1".to_string(),
        remote_user_agent: Some(ua.to_string()),
        queue_configuration: DEFAULT_QUEUE_CONFIGURATION.to_string(),
    };

    // Same version -> Ignore (authoritative self-echo check).
    assert_eq!(
        engine.reconcile_remote(make_remote("v1", "other", "Deezer/8.0 Electron", &["1"]), false),
        RemoteDecision::Ignore
    );

    // Regression: official Deezer clients share `localQueueID` once synced to the same queue!
    // A *new* `version` ("v2") carrying the SAME `local_queue_id` MUST still AutoAdopt when paused.
    let d_same_qid = engine.reconcile_remote(
        make_remote("v2", "my-client-id", "Mozilla/5.0 Chrome/140", &["1", "2"]),
        false,
    );
    assert!(matches!(
        d_same_qid,
        RemoteDecision::AutoAdopt {
            stop_playback: false,
            ..
        }
    ));
    assert_eq!(engine.last_version(), Some("v2"));

    // Remote client while paused/stopped -> AutoAdopt (stop_playback=false) and adopt shared `local_queue_id`!
    let d_paused = engine.reconcile_remote(
        make_remote("v3", "phone-id", "Deezer/10 iPhone CFNetwork", &["7", "8"]),
        false,
    );
    assert!(matches!(
        d_paused,
        RemoteDecision::AutoAdopt {
            stop_playback: false,
            ..
        }
    ));
    assert_eq!(engine.last_version(), Some("v3"));
    assert_eq!(engine.local_queue_id(), "phone-id");

    // Remote client while playing -> Official behavior: AutoAdopt with stop_playback=true!
    let d_playing = engine.reconcile_remote(
        make_remote("v4", "phone-id", "Deezer/10 Android okhttp", &["9", "10"]),
        true,
    );
    match d_playing {
        RemoteDecision::AutoAdopt {
            device_name,
            stop_playback,
            ..
        } => {
            assert_eq!(device_name, "Deezer Android");
            assert!(stop_playback);
        }
        other => panic!("expected AutoAdopt(stop_playback=true), got {other:?}"),
    }
    assert_eq!(engine.last_version(), Some("v4"));
    assert_eq!(format_remote_device_name(Some("Deezer/8.0 Electron")), "Deezer Desktop");
    assert_eq!(format_remote_device_name(Some("Mozilla/5.0 Chrome/140")), "Deezer Web");

    // Explicit opt-in prompt policy still works when auto_yield_when_playing == false.
    let d_prompt = engine.reconcile_remote_with_policy(
        make_remote("v5", "phone-id", "Deezer/10 Android okhttp", &["11", "12"]),
        true,
        false,
    );
    assert!(matches!(d_prompt, RemoteDecision::PromptConflict { .. }));
    assert!(matches!(
        engine.status(),
        QueueSyncStatus::ConflictPending { .. }
    ));
    let accepted = engine.accept_pending_remote().unwrap();
    assert_eq!(accepted.version.as_deref(), Some("v5"));
    assert_eq!(engine.last_version(), Some("v5"));
    assert!(engine.pending_remote().is_none());
}

#[test]
fn hydrate_shuffled_and_unshuffled_queues_and_missing_track_cursor_shift() {
    let mut by_id = HashMap::new();
    by_id.insert("1".to_string(), sample_track("1", "One"));
    by_id.insert("2".to_string(), sample_track("2", "Two"));
    by_id.insert("3".to_string(), sample_track("3", "Three"));

    // Shuffled queue: original=[1, 2, 3], active=[3, 1, 2], cursor at active index 1 ("1").
    let shuffled_snap = SyncedQueueSnapshot {
        version: Some("v-shuf".into()),
        local_queue_id: "remote".into(),
        locally_updated_at: "2026-12-16T20:34:00.000Z".into(),
        items: vec![
            SyncedQueueItem { track_id: "3".into(), local_queue_item_id: "u3".into(), context_id: "0".into(), unshuffled_position: 2 },
            SyncedQueueItem { track_id: "1".into(), local_queue_item_id: "u1".into(), context_id: "1".into(), unshuffled_position: 0 },
            SyncedQueueItem { track_id: "2".into(), local_queue_item_id: "u2".into(), context_id: "2".into(), unshuffled_position: 1 },
        ],
        original_items: Some(vec![
            SyncedQueueItem { track_id: "1".into(), local_queue_item_id: "u1".into(), context_id: "0".into(), unshuffled_position: 0 },
            SyncedQueueItem { track_id: "2".into(), local_queue_item_id: "u2".into(), context_id: "1".into(), unshuffled_position: 1 },
            SyncedQueueItem { track_id: "3".into(), local_queue_item_id: "u3".into(), context_id: "2".into(), unshuffled_position: 2 },
        ]),
        position: 1,
        progress_ms: 12_345,
        repeat: RepeatMode::All,
        shuffle: true,
        context_type: "playlist".into(),
        context_id: "p1".into(),
        remote_user_agent: Some("Deezer/8.0 Electron".into()),
        queue_configuration: DEFAULT_QUEUE_CONFIGURATION.into(),
    };

    let hydrated = hydrate_snapshot(&shuffled_snap, &by_id).unwrap();
    let mut q = PlayQueue::new();
    q.restore_synced(
        hydrated.items,
        hydrated.order,
        Some(hydrated.position),
        hydrated.repeat,
        hydrated.shuffle,
    );
    assert!(q.is_shuffled());
    assert_eq!(q.repeat(), RepeatMode::All);
    assert_eq!(q.current().unwrap().id, "1");
    let ordered_ids: Vec<&str> = q.ordered_tracks().iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ordered_ids, vec!["3", "1", "2"]);
    // Turning shuffle OFF restores canonical unshuffled order [1, 2, 3] keeping "1" active!
    q.set_shuffle(false);
    let unshuffled_ids: Vec<&str> = q.ordered_tracks().iter().map(|t| t.id.as_str()).collect();
    assert_eq!(unshuffled_ids, vec!["1", "2", "3"]);
    assert_eq!(q.current().unwrap().id, "1");

    // Missing track before cursor shifts cursor cleanly.
    let missing_snap = SyncedQueueSnapshot {
        items: vec![
            SyncedQueueItem { track_id: "gone".into(), local_queue_item_id: "x0".into(), context_id: "0".into(), unshuffled_position: 0 },
            SyncedQueueItem { track_id: "2".into(), local_queue_item_id: "x1".into(), context_id: "1".into(), unshuffled_position: 1 },
            SyncedQueueItem { track_id: "3".into(), local_queue_item_id: "x2".into(), context_id: "2".into(), unshuffled_position: 2 },
        ],
        original_items: None,
        position: 2,
        shuffle: false,
        ..shuffled_snap
    };
    let h2 = hydrate_snapshot(&missing_snap, &by_id).unwrap();
    assert_eq!(h2.items.len(), 2);
    assert_eq!(h2.position, 1);
    assert_eq!(h2.items[h2.position].id, "3");
}

#[test]
fn snapshot_from_queue_caps_at_80_and_skips_local_files() {
    let mut tracks = Vec::new();
    tracks.push(sample_track("local:/tmp/offline.mp3", "Local Offline"));
    for i in 1..=120 {
        tracks.push(sample_track(&i.to_string(), &format!("Song {i}")));
    }
    let mut q = PlayQueue::new();
    q.replace_all(tracks, 95); // track "95"

    let engine = QueueSyncEngine::new(Some("q-id".into()), None);
    let snap = engine.snapshot_from_queue(&q, 3000, "playlist", "pl-1").unwrap();
    assert_eq!(snap.items.len(), MAX_CLOUD_QUEUE_ITEMS);
    assert!(snap.items.iter().all(|i| !i.track_id.starts_with("local:")));
    assert_eq!(snap.current_track_id(), Some("95"));
}

#[test]
fn local_queue_snapshot_atomic_roundtrip_and_corrupt_fallback() {
    let dir = std::env::temp_dir().join(format!(
        "deezrs_qsnap_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = dir.join("queue_snapshot.json");

    let mut q = PlayQueue::new();
    q.replace_all(vec![sample_track("1", "A"), sample_track("2", "B")], 1);
    q.set_repeat(RepeatMode::All);

    let file = PersistedQueueFile::from_queue(
        "local-uuid-abc".into(),
        Some("ver-99".into()),
        &q,
        45_000,
        "Album X".into(),
    );
    save_local_queue_snapshot(&path, &file).unwrap();

    let loaded = load_local_queue_snapshot(&path).expect("loaded");
    assert_eq!(loaded.local_queue_id, "local-uuid-abc");
    assert_eq!(loaded.last_version.as_deref(), Some("ver-99"));
    assert_eq!(loaded.tracks.len(), 2);
    assert_eq!(loaded.position, Some(1));
    assert_eq!(loaded.progress_ms, 45_000);
    assert_eq!(loaded.repeat, RepeatMode::All);

    std::fs::write(&path, "{not valid json").unwrap();
    assert!(load_local_queue_snapshot(&path).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_ws_stream_frame_format_and_self_echo_filter() {
    use std::collections::VecDeque;

    use deezer_core::live_ws::{
        LiveEvent, build_queue_sync_frame, build_queue_sync_subscribe_frame,
        build_stream_play_frame, build_subscribe_frame, parse_queue_sync_frame, parse_stream_frame,
        queue_sync_channel_name, stream_channel_name,
    };

    assert_eq!(stream_channel_name("4242"), "4242_4242_STREAM");
    assert_eq!(queue_sync_channel_name("4242"), "4242_4242_QueueSynchronizer");
    assert_eq!(build_subscribe_frame("4242"), r#"["sub","4242_4242_STREAM"]"#);
    assert_eq!(
        build_queue_sync_subscribe_frame("4242"),
        r#"["sub","4242_4242_QueueSynchronizer"]"#
    );

    let own_frame = build_stream_play_frame("4242", "my-uuid", "12345");
    // Own UNIQID must be ignored to prevent self-stop loops.
    assert_eq!(parse_stream_frame(&own_frame, "4242", "my-uuid"), None);

    // Foreign UNIQID on same user triggers RemotePlaybackStarted.
    let foreign = r#"["msg","4242_4242_STREAM",{"ACTION":"PLAY","APP":"LIMITATION","VALUE":{"USER_ID":"4242","UNIQID":"other-web-uuid","SNG_ID":"998877"}}]"#;
    assert_eq!(
        parse_stream_frame(foreign, "4242", "my-uuid"),
        Some(LiveEvent::RemotePlaybackStarted {
            track_id: "998877".to_string(),
            remote_uniqid: "other-web-uuid".to_string(),
        })
    );

    // Different user ID is ignored.
    assert_eq!(parse_stream_frame(foreign, "9999", "my-uuid"), None);

    // QSReliveMessageV1 formatting, self-echo filtering, and foreign version parsing.
    let qs_frame = build_queue_sync_frame("4242", Some("ver-1"), "ver-2");
    let qs_val: Value = serde_json::from_str(&qs_frame).unwrap();
    assert_eq!(qs_val[0], "send");
    assert_eq!(qs_val[1], "4242_4242_QueueSynchronizer");
    assert_eq!(qs_val[2]["previousCloudId"], "ver-1");
    assert_eq!(qs_val[2]["newCloudId"], "ver-2");
    assert_eq!(qs_val[2]["version"], 1);

    let mut recent = VecDeque::new();
    recent.push_back("ver-2".to_string());
    assert_eq!(parse_queue_sync_frame(&qs_frame, "4242", &recent), None);

    let foreign_qs = r#"["msg","4242_4242_QueueSynchronizer",{"previousCloudId":"ver-2","newCloudId":"ver-3","version":1}]"#;
    assert_eq!(
        parse_queue_sync_frame(foreign_qs, "4242", &recent),
        Some(LiveEvent::QueueStateUpdated {
            previous_cloud_id: Some("ver-2".to_string()),
            new_cloud_id: "ver-3".to_string(),
        })
    );
}

#[tokio::test]
async fn live_ws_connects_subscribes_announces_play_and_receives_foreign_stream() {
    use std::time::Duration;

    use deezer_core::live_ws::{LiveEvent, LiveWsHandle};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    // 1. Mock GW login server returning USER_TOKEN="utok_live_999" and USER_ID=4242.
    let gw_base = spawn_mock_server(|req| {
        if req.target.contains("method=deezer.getUserData") {
            return login_response();
        }
        HttpResp::json(404, &json!({}))
    })
    .await;

    // 2. Mock local WebSocket server validating handshake URI, Cookie, both subscriptions,
    //    QSReliveMessageV1 skip broadcast, and LIMITATION PLAY frames.
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<(String, String, Value, Value)>();

    tokio::spawn(async move {
        let (tcp, _) = ws_listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                let path_q = req.uri().path_and_query().map(|pq| pq.as_str()).unwrap_or("");
                assert!(path_q.starts_with("/ws/utok_live_999?version="));
                let cookie = req
                    .headers()
                    .get("cookie")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert!(cookie.contains("arl=ws_test_arl"));
                assert!(cookie.contains("sid=sid_sync_1"));
                Ok(resp)
            },
        )
        .await
        .unwrap();

        let (mut tx, mut rx) = ws.split();
        // Expect both subscribe frames first (_STREAM + _QueueSynchronizer).
        let sub_stream = match rx.next().await.unwrap().unwrap() {
            WsMessage::Text(t) => t.to_string(),
            other => panic!("expected Text stream subscribe frame, got {other:?}"),
        };
        let sub_qs = match rx.next().await.unwrap().unwrap() {
            WsMessage::Text(t) => t.to_string(),
            other => panic!("expected Text QueueSynchronizer subscribe frame, got {other:?}"),
        };

        // Expect QueueSynchronizer update frame, then LIMITATION PLAY frame.
        let qs_text = match rx.next().await.unwrap().unwrap() {
            WsMessage::Text(t) => t.to_string(),
            other => panic!("expected Text QueueSynchronizer frame, got {other:?}"),
        };
        let qs_json: Value = serde_json::from_str(&qs_text).unwrap();

        let play_text = match rx.next().await.unwrap().unwrap() {
            WsMessage::Text(t) => t.to_string(),
            other => panic!("expected Text play frame, got {other:?}"),
        };
        let play_json: Value = serde_json::from_str(&play_text).unwrap();

        // Echo own frames back (both must be ignored by client).
        let echo_qs = json!(["msg", "4242_4242_QueueSynchronizer", qs_json[2]]).to_string();
        tx.send(WsMessage::Text(echo_qs.into())).await.unwrap();
        let echo_play = json!(["msg", "4242_4242_STREAM", play_json[2]]).to_string();
        tx.send(WsMessage::Text(echo_play.into())).await.unwrap();

        // Send a foreign QueueSynchronizer skip update, then a foreign LIMITATION PLAY.
        let foreign_qs = json!([
            "msg",
            "4242_4242_QueueSynchronizer",
            {
                "previousCloudId": "ver-2",
                "newCloudId": "ver-3",
                "version": 1
            }
        ])
        .to_string();
        tx.send(WsMessage::Text(foreign_qs.into())).await.unwrap();

        let foreign_play = json!([
            "msg",
            "4242_4242_STREAM",
            {
                "ACTION": "PLAY",
                "APP": "LIMITATION",
                "VALUE": {
                    "USER_ID": "4242",
                    "UNIQID": "official-web-session",
                    "SNG_ID": "55555"
                }
            }
        ])
        .to_string();
        tx.send(WsMessage::Text(foreign_play.into())).await.unwrap();

        let _ = done_tx.send((sub_stream, sub_qs, qs_json, play_json));
        let _ = tokio::time::timeout(Duration::from_secs(2), rx.next()).await;
    });

    let mut ep = endpoints_for(&gw_base);
    ep.live_ws_url = format!("ws://{ws_addr}/ws/");

    let client = Arc::new(DeezerClient::with_endpoints("ws_test_arl", ep).unwrap());
    client.login().await.unwrap();

    let (ws_handle, mut ev_rx) = LiveWsHandle::start(client);
    let ev1 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev1, LiveEvent::Connected);

    // Announce a skip while owning (QueueSynchronizer + LIMITATION PLAY).
    ws_handle.announce_queue_sync(Some("ver-1".to_string()), "ver-2");
    ws_handle.announce_play("987654");

    let (sub_stream, sub_qs, qs_json, play_json) =
        tokio::time::timeout(Duration::from_secs(3), done_rx)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(sub_stream, r#"["sub","4242_4242_STREAM"]"#);
    assert_eq!(sub_qs, r#"["sub","4242_4242_QueueSynchronizer"]"#);
    assert_eq!(qs_json[0], "send");
    assert_eq!(qs_json[1], "4242_4242_QueueSynchronizer");
    assert_eq!(qs_json[2]["previousCloudId"], "ver-1");
    assert_eq!(qs_json[2]["newCloudId"], "ver-2");
    assert_eq!(qs_json[2]["version"], 1);

    assert_eq!(play_json[0], "send");
    assert_eq!(play_json[1], "4242_4242_STREAM");
    assert_eq!(play_json[2]["ACTION"], "PLAY");
    assert_eq!(play_json[2]["APP"], "LIMITATION");
    assert_eq!(play_json[2]["VALUE"]["USER_ID"], "4242");
    assert_eq!(play_json[2]["VALUE"]["SNG_ID"], "987654");
    assert_eq!(play_json[2]["VALUE"]["UNIQID"], ws_handle.session_uuid());

    // Client skips both self-echoes and receives foreign QueueStateUpdated then RemotePlaybackStarted.
    let ev2 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev2,
        LiveEvent::QueueStateUpdated {
            previous_cloud_id: Some("ver-2".to_string()),
            new_cloud_id: "ver-3".to_string(),
        }
    );

    let ev3 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev3,
        LiveEvent::RemotePlaybackStarted {
            track_id: "55555".to_string(),
            remote_uniqid: "official-web-session".to_string(),
        }
    );

    ws_handle.shutdown();
}
