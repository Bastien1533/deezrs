//! Local HTTP-mock tests for Safe Cloud Library & Playlist Synchronisation:
//! - Playlist ownership / Loved-tracks metadata & `is_editable_by`
//! - `favorite_albums` (GW + REST fallback) & `add_favorite_album` / `remove_favorite_album`
//! - `listening_history` (`user.getListeningHistory` + `pageProfile` fallback)
//! - `reorder_playlist_checked` safety invariants (valid permutation, stale checksum conflict,
//!   dropped/extra track rejection, non-owned & Loved-tracks rejection — asserting zero
//!   `playlist.updateOrder` calls on every rejected path)
//! - `diff_library` non-disruptive change detection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use deezer_core::{
    Album, DeezerClient, DeezerEndpoints, DeezerError, LibrarySnapshot, Playlist, Track,
    diff_library, validate_reorder_permutation,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct MockLibState {
    playlist_checksum: Mutex<String>,
    playlist_owner: Mutex<String>,
    playlist_is_loved: Mutex<bool>,
    playlist_track_ids: Mutex<Vec<String>>,
    update_order_calls: AtomicUsize,
    last_update_order_songs: Mutex<Vec<String>>,
    album_fav_calls: Mutex<Vec<(String, String)>>,
    fail_gw_albums: Mutex<bool>,
    empty_gw_history: Mutex<bool>,
}

struct HttpReq {
    target: String,
    body: Vec<u8>,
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
    let target = req_line.split_whitespace().nth(1)?.to_string();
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
    Some(HttpReq { target, body })
}

fn query_param<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    let (_, qs) = target.split_once('?')?;
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

async fn start_mock_lib_server(state: Arc<MockLibState>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                let (extra_hdr, payload) = dispatch(&st, &req);
                let body_bytes = serde_json::to_vec(&payload).unwrap();
                let mut raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body_bytes.len()
                );
                if let Some(h) = extra_hdr {
                    raw.push_str(&format!("{h}\r\n"));
                }
                raw.push_str("\r\n");
                let _ = stream.write_all(raw.as_bytes()).await;
                let _ = stream.write_all(&body_bytes).await;
            });
        }
    });
    format!("http://{addr}")
}

fn dispatch(st: &MockLibState, req: &HttpReq) -> (Option<&'static str>, Value) {
    if req.target.starts_with("/user/") && req.target.contains("/albums") {
        return (
            None,
            json!({
                "data": [{
                    "id": 9001,
                    "title": "REST Fallback Album",
                    "artist": { "id": 10, "name": "Daft Punk" },
                    "cover_medium": "https://cdn.example/rest-alb.jpg",
                    "nb_tracks": 12
                }]
            }),
        );
    }

    let method = query_param(&req.target, "method").unwrap_or("");
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);

    match method {
        "deezer.getUserData" => (
            Some("Set-Cookie: sid=mock_sid; Path=/"),
            json!({
                "error": [],
                "results": {
                    "checkForm": "tok_lib_123",
                    "USER_TOKEN": "utok_lib",
                    "USER": {
                        "USER_ID": 777,
                        "BLOG_NAME": "Tester",
                        "LOVEDTRACKS_ID": "999000",
                        "OPTIONS": {
                            "web_hq": true,
                            "web_lossless": true,
                            "license_token": "lic_1"
                        }
                    }
                }
            }),
        ),
        "deezer.pageProfile" => {
            let tab = body.get("tab").and_then(Value::as_str).unwrap_or("");
            match tab {
                "playlists" => (
                    None,
                    json!({
                        "error": [],
                        "results": {
                            "TAB": {
                                "playlists": {
                                    "data": [
                                        {
                                            "PLAYLIST_ID": "999000",
                                            "TITLE": "Favourite tracks",
                                            "PARENT_USERNAME": "Tester",
                                            "PARENT_USER_ID": "777",
                                            "TYPE": "4",
                                            "IS_LOVED_TRACK": true,
                                            "CHECKSUM": "chk_loved",
                                            "DATE_MOD": "2026-12-16 10:00:00",
                                            "NB_SONG": 25,
                                            "PLAYLIST_PICTURE": "abc"
                                        },
                                        {
                                            "PLAYLIST_ID": "101",
                                            "TITLE": "My Mix",
                                            "PARENT_USERNAME": "Tester",
                                            "PARENT_USER_ID": "777",
                                            "TYPE": "0",
                                            "CHECKSUM": "chk_v1",
                                            "DATE_MOD": "2026-12-16 12:00:00",
                                            "NB_SONG": 3,
                                            "PLAYLIST_PICTURE": "def"
                                        },
                                        {
                                            "PLAYLIST_ID": "202",
                                            "TITLE": "Friend's Mix",
                                            "PARENT_USERNAME": "OtherUser",
                                            "PARENT_USER_ID": "888",
                                            "TYPE": "0",
                                            "CHECKSUM": "chk_other",
                                            "DATE_MOD": "2026-12-16 12:00:00",
                                            "NB_SONG": 10,
                                            "PLAYLIST_PICTURE": "ghi"
                                        }
                                    ]
                                }
                            }
                        }
                    }),
                ),
                "albums" => {
                    if *st.fail_gw_albums.lock().unwrap() {
                        (
                            None,
                            json!({
                                "error": { "GATEWAY_ERROR": "temporary failure" },
                                "results": {}
                            }),
                        )
                    } else {
                        (
                            None,
                            json!({
                                "error": [],
                                "results": {
                                    "TAB": {
                                        "albums": {
                                            "data": [{
                                                "ALB_ID": "5001",
                                                "ALB_TITLE": "Discovery",
                                                "ART_ID": "27",
                                                "ART_NAME": "Daft Punk",
                                                "ALB_PICTURE": "aabbcc",
                                                "PHYSICAL_RELEASE_DATE": "2001-03-12",
                                                "NB_SONG": 14
                                            }]
                                        }
                                    }
                                }
                            }),
                        )
                    }
                }
                "history" => (
                    None,
                    json!({
                        "error": [],
                        "results": {
                            "TAB": {
                                "history": {
                                    "data": [{
                                        "SNG_ID": "7002",
                                        "SNG_TITLE": "History Fallback Track",
                                        "ART_ID": "1",
                                        "ART_NAME": "Artist",
                                        "DURATION": "200"
                                    }]
                                }
                            }
                        }
                    }),
                ),
                _ => (None, json!({ "error": [], "results": {} })),
            }
        }
        "user.getListeningHistory" => {
            if *st.empty_gw_history.lock().unwrap() {
                (None, json!({ "error": [], "results": { "data": [] } }))
            } else {
                (
                    None,
                    json!({
                        "error": [],
                        "results": {
                            "data": [{
                                "SNG_ID": "7001",
                                "SNG_TITLE": "Recent Track",
                                "ART_ID": "27",
                                "ART_NAME": "Daft Punk",
                                "DURATION": "240"
                            }]
                        }
                    }),
                )
            }
        }
        "album.addFavorite" | "album.deleteFavorite" => {
            let alb_id = body
                .get("ALB_ID")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            st.album_fav_calls
                .lock()
                .unwrap()
                .push((method.to_string(), alb_id));
            (None, json!({ "error": [], "results": true }))
        }
        "deezer.pagePlaylist" => {
            let pid = body
                .get("playlist_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let owner = st.playlist_owner.lock().unwrap().clone();
            let checksum = st.playlist_checksum.lock().unwrap().clone();
            let is_loved = *st.playlist_is_loved.lock().unwrap();
            (
                None,
                json!({
                    "error": [],
                    "results": {
                        "DATA": {
                            "PLAYLIST_ID": pid,
                            "TITLE": "My Mix",
                            "PARENT_USERNAME": "Tester",
                            "PARENT_USER_ID": owner,
                            "TYPE": if is_loved { "4" } else { "0" },
                            "IS_LOVED_TRACK": is_loved,
                            "CHECKSUM": checksum,
                            "DATE_MOD": "2026-12-16 12:00:00",
                            "NB_SONG": st.playlist_track_ids.lock().unwrap().len()
                        }
                    }
                }),
            )
        }
        "playlist.getSongs" => {
            let ids = st.playlist_track_ids.lock().unwrap().clone();
            let rows: Vec<Value> = ids
                .into_iter()
                .map(|id| {
                    json!({
                        "SNG_ID": id,
                        "SNG_TITLE": format!("Track {id}"),
                        "ART_ID": "1",
                        "ART_NAME": "Artist",
                        "DURATION": "180"
                    })
                })
                .collect();
            (None, json!({ "error": [], "results": { "data": rows } }))
        }
        "playlist.updateOrder" => {
            let pos_ok = body.get("position").and_then(Value::as_str) == Some("0");
            let order = body.get("order").and_then(Value::as_array);
            if !pos_ok || order.is_none() {
                return (
                    None,
                    json!({
                        "error": { "MISSING_PARAM": "position or order missing" },
                        "results": false
                    }),
                );
            }
            st.update_order_calls.fetch_add(1, Ordering::SeqCst);
            let songs: Vec<String> = order
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect();
            *st.last_update_order_songs.lock().unwrap() = songs;
            (None, json!({ "error": [], "results": true }))
        }
        "playlist.delete" | "playlist.update" => {
            panic!("protected playlist write must not reach GW server for Loved tracks!");
        }
        _ => (None, json!({ "error": [], "results": {} })),
    }
}

fn client_for(base: &str) -> DeezerClient {
    let ep = DeezerEndpoints {
        gw_url: format!("{base}/ajax/gw-light.php"),
        rest_url: base.to_string(),
        media_url: format!("{base}/media"),
        auth_url: format!("{base}/auth"),
        pipe_url: format!("{base}/pipe"),
        live_ws_url: format!("{base}/ws"),
    };
    DeezerClient::with_endpoints("test_arl", ep).expect("client")
}

#[tokio::test]
async fn playlists_metadata_ownership_and_loved_tracks_guards() {
    let st = Arc::new(MockLibState::default());
    let base = start_mock_lib_server(st).await;
    let client = client_for(&base);
    client.login().await.expect("login");

    let pls = client.playlists().await.expect("playlists");
    assert_eq!(pls.len(), 3);

    assert!(pls[0].is_loved_track);
    assert!(!pls[0].is_editable_by("777"));

    assert!(!pls[1].is_loved_track);
    assert_eq!(pls[1].owner_id, "777");
    assert_eq!(pls[1].checksum, "chk_v1");
    assert!(pls[1].is_editable_by("777"));

    assert_eq!(pls[2].owner_id, "888");
    assert!(!pls[2].is_editable_by("777"));

    let del_err = client.delete_playlist("999000").await.unwrap_err();
    assert!(matches!(del_err, DeezerError::WriteGuardRejected { .. }));
    let ren_err = client.rename_playlist("999000", "Oops").await.unwrap_err();
    assert!(matches!(ren_err, DeezerError::WriteGuardRejected { .. }));
}

#[tokio::test]
async fn favorite_albums_and_listening_history_with_fallbacks() {
    let st = Arc::new(MockLibState::default());
    let base = start_mock_lib_server(Arc::clone(&st)).await;
    let client = client_for(&base);
    client.login().await.expect("login");

    let albums = client.favorite_albums().await.expect("gw albums");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].id, "5001");
    assert_eq!(albums[0].name, "Discovery");
    assert_eq!(albums[0].artists[0].name, "Daft Punk");

    *st.fail_gw_albums.lock().unwrap() = true;
    let fallback_albums = client.favorite_albums().await.expect("rest albums");
    assert_eq!(fallback_albums.len(), 1);
    assert_eq!(fallback_albums[0].id, "9001");

    client.add_favorite_album("5001").await.expect("add album");
    client
        .remove_favorite_album("5001")
        .await
        .expect("remove album");
    let calls = st.album_fav_calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            ("album.addFavorite".to_string(), "5001".to_string()),
            ("album.deleteFavorite".to_string(), "5001".to_string()),
        ]
    );

    let hist = client.listening_history(10).await.expect("history");
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].id, "7001");

    *st.empty_gw_history.lock().unwrap() = true;
    let hist_fb = client.listening_history(10).await.expect("history fallback");
    assert_eq!(hist_fb.len(), 1);
    assert_eq!(hist_fb[0].id, "7002");
}

#[tokio::test]
async fn reorder_playlist_checked_enforces_ownership_checksum_and_permutation() {
    let st = Arc::new(MockLibState {
        playlist_checksum: Mutex::new("chk_v1".to_string()),
        playlist_owner: Mutex::new("777".to_string()),
        playlist_is_loved: Mutex::new(false),
        playlist_track_ids: Mutex::new(vec!["1".into(), "2".into(), "3".into()]),
        ..Default::default()
    });
    let base = start_mock_lib_server(Arc::clone(&st)).await;
    let client = client_for(&base);
    client.login().await.expect("login");

    let err = client
        .reorder_playlist_checked("101", Some("chk_old"), &["2".into(), "1".into(), "3".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, DeezerError::PlaylistConflict { .. }));
    assert_eq!(st.update_order_calls.load(Ordering::SeqCst), 0);

    let err = client
        .reorder_playlist_checked("101", Some("chk_v1"), &["2".into(), "1".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, DeezerError::WriteGuardRejected { .. }));
    assert_eq!(st.update_order_calls.load(Ordering::SeqCst), 0);

    *st.playlist_owner.lock().unwrap() = "888".to_string();
    let err = client
        .reorder_playlist_checked("101", Some("chk_v1"), &["2".into(), "1".into(), "3".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, DeezerError::WriteGuardRejected { .. }));
    assert_eq!(st.update_order_calls.load(Ordering::SeqCst), 0);
    *st.playlist_owner.lock().unwrap() = "777".to_string();

    *st.playlist_is_loved.lock().unwrap() = true;
    let err = client
        .reorder_playlist_checked("101", Some("chk_v1"), &["2".into(), "1".into(), "3".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, DeezerError::WriteGuardRejected { .. }));
    assert_eq!(st.update_order_calls.load(Ordering::SeqCst), 0);
    *st.playlist_is_loved.lock().unwrap() = false;

    client
        .reorder_playlist_checked("101", Some("chk_v1"), &["3".into(), "1".into(), "2".into()])
        .await
        .expect("valid reorder");
    assert_eq!(st.update_order_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *st.last_update_order_songs.lock().unwrap(),
        vec!["3".to_string(), "1".to_string(), "2".to_string()]
    );
}

#[test]
fn permutation_validator_and_library_diff_behave_deterministically() {
    assert!(
        validate_reorder_permutation(
            &["1".into(), "1".into(), "2".into()],
            &["1".into(), "2".into(), "1".into()]
        )
        .is_ok()
    );
    assert!(
        validate_reorder_permutation(
            &["1".into(), "1".into(), "2".into()],
            &["1".into(), "2".into(), "2".into()]
        )
        .is_err()
    );

    let snap_a = LibrarySnapshot {
        playlists: vec![Playlist {
            id: "101".into(),
            name: "Mix".into(),
            owner: "Me".into(),
            owner_id: "777".into(),
            is_loved_track: false,
            checksum: "c1".into(),
            date_mod: "d1".into(),
            track_count: 2,
            artwork_url: String::new(),
        }],
        favorites: vec![Track {
            id: "t1".into(),
            ..Default::default()
        }],
        saved_albums: vec![Album {
            id: "a1".into(),
            ..Default::default()
        }],
        favorite_artists: vec![],
        listening_history: vec![],
    };

    assert!(!diff_library(&snap_a, &snap_a).any_changed());

    let mut snap_b = snap_a.clone();
    snap_b.playlists[0].checksum = "c2".into();
    let diff = diff_library(&snap_a, &snap_b);
    assert!(diff.any_changed());
    assert!(diff.playlists_changed);
    assert_eq!(diff.changed_playlist_ids, vec!["101".to_string()]);
    assert!(!diff.favorites_changed);
    assert!(!diff.saved_albums_changed);
}
