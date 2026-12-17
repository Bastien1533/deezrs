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
    Album, DeezerClient, DeezerEndpoints, DeezerError, HomeFeedItem, LibrarySnapshot, PlayContext,
    Playlist, RecentlyPlayedItem, Track, diff_library, validate_reorder_permutation,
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
    empty_dynamic_home: Mutex<bool>,
    log_listens: Mutex<Vec<Value>>,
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
    if req.target.starts_with("/auth") {
        return (
            None,
            json!({
                "jwt": "mock_pipe_jwt",
                "refresh_token": "mock_ref",
                "ttl": 300
            }),
        );
    }

    if req.target.starts_with("/pipe") {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let op = body
            .get("operationName")
            .and_then(Value::as_str)
            .unwrap_or("");
        if op == "HomeDynamicPage" {
            if *st.empty_dynamic_home.lock().unwrap() {
                return (None, json!({ "data": { "dynamicPage": null } }));
            }
            return (
                None,
                json!({
                    "data": {
                        "dynamicPage": {
                            "uri": "home",
                            "title": "Home",
                            "sections": {
                                "edges": [
                                    {
                                        "node": {
                                            "__typename": "HorizontalGridSection",
                                            "id": "sec-80s",
                                            "title": "80s Pop",
                                            "subtitle": null,
                                            "content": {
                                                "items": {
                                                    "nodes": [{
                                                        "item": {
                                                            "__typename": "Playlist",
                                                            "id": "301",
                                                            "title": "80s Pop",
                                                            "isFromFavoriteTracks": false,
                                                            "estimatedTracksCount": 100,
                                                            "fansCount": 94287,
                                                            "owner": { "id": "1", "name": "Deezer" },
                                                            "picture": { "id": "p301", "urls": ["https://cdn.example/80s.jpg"] }
                                                        }
                                                    }]
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "HorizontalGridSection",
                                            "id": "sec-mfy",
                                            "title": "Made for you, every day",
                                            "subtitle": null,
                                            "content": {
                                                "items": {
                                                    "nodes": [{
                                                        "item": {
                                                            "__typename": "SmartTracklist",
                                                            "id": "stl-nov",
                                                            "title": "My top November",
                                                            "subTitle": "Featuring Daft Punk",
                                                            "cover": { "id": "s1", "urls": ["https://cdn.example/nov.jpg"] },
                                                            "mosaicCover": { "id": "sm1", "urls": ["https://cdn.example/nov-mosaic.jpg"] }
                                                        }
                                                    }]
                                                }
                                            }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }),
            );
        }
        if op == "HomeFallbackFeed" {
            return (
                None,
                json!({
                    "data": {
                        "me": {
                            "madeForMe": {
                                "edges": [{
                                    "node": {
                                        "__typename": "SmartTracklist",
                                        "id": "stl-fb",
                                        "title": "Electro Pop",
                                        "subTitle": "Daily mix",
                                        "cover": { "id": "sfb", "urls": ["https://cdn.example/epop.jpg"] },
                                        "mosaicCover": { "id": "sfbm", "urls": ["https://cdn.example/epop-mosaic.jpg"] }
                                    }
                                }]
                            },
                            "recommendations": {
                                "artistPlaylists": { "edges": [] },
                                "newReleases": {
                                    "edges": [{
                                        "node": {
                                            "__typename": "Album",
                                            "id": "5009",
                                            "displayTitle": "The Night's Coming",
                                            "contributorNames": ["Justice"],
                                            "releaseDate": "2026-12-11",
                                            "isExplicit": false,
                                            "tracksCount": 8,
                                            "cover": { "id": "a5009", "urls": ["https://cdn.example/j.jpg"] }
                                        }
                                    }]
                                },
                                "playlists": { "edges": [] },
                                "artists": { "edges": [] }
                            }
                        }
                    }
                }),
            );
        }
        if op == "SmartTracklistTracks" {
            let id = body
                .get("variables")
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str);
            assert_eq!(
                id,
                Some("stl-nov"),
                "SmartTracklistTracks must send smartTracklistId as a String"
            );
            return (
                None,
                json!({
                    "data": {
                        "smartTracklist": {
                            "id": "stl-nov",
                            "title": "My top November",
                            "rawTracks": [{ "id": "111" }, { "id": "222" }]
                        }
                    }
                }),
            );
        }
        if op == "RecommendedHotTracks" {
            return (
                None,
                json!({
                    "data": {
                        "me": {
                            "recommendations": {
                                "hotTracks": [
                                    {
                                        "id": "901",
                                        "title": "La lune",
                                        "duration": 215,
                                        "isExplicit": false,
                                        "contributorNames": ["L'Impératrice"],
                                        "album": {
                                            "id": "601",
                                            "displayTitle": "Odyssée",
                                            "cover": { "id": "md5_lune", "urls": ["https://cdn.example/lune.jpg"] }
                                        }
                                    },
                                    {
                                        "id": "902",
                                        "title": "Starlight",
                                        "duration": 240,
                                        "isExplicit": true,
                                        "contributorNames": ["The Supermen Lovers"],
                                        "album": {
                                            "id": "602",
                                            "displayTitle": "The Player",
                                            "cover": { "id": "md5_star", "urls": ["https://cdn.example/star.jpg"] }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }),
            );
        }
        if op == "RecentlyPlayed" {
            return (
                None,
                json!({
                    "data": {
                        "me": {
                            "recentlyPlayed": {
                                "edges": [
                                    {
                                        "node": {
                                            "__typename": "Album",
                                            "id": "5001",
                                            "displayTitle": "Matahari",
                                            "contributorNames": ["L'Impératrice"],
                                            "releaseDate": "2018-03-02",
                                            "isExplicit": true,
                                            "tracksCount": 14,
                                            "cover": { "id": "albmd5", "urls": ["https://cdn.example/alb.jpg"] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "Playlist",
                                            "id": "999000",
                                            "title": "Favourite tracks",
                                            "isFromFavoriteTracks": true,
                                            "estimatedTracksCount": 228,
                                            "owner": { "id": "777", "name": "Bastien" },
                                            "picture": { "id": "", "urls": [] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "Playlist",
                                            "id": "101",
                                            "title": "Chill",
                                            "isFromFavoriteTracks": false,
                                            "estimatedTracksCount": 133,
                                            "owner": { "id": "777", "name": "Bastien" },
                                            "picture": { "id": "plmd5", "urls": ["https://cdn.example/pl.jpg"] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "Artist",
                                            "id": "27",
                                            "name": "Daft Punk",
                                            "fansCount": 5000000,
                                            "picture": { "id": "artmd5", "urls": ["https://cdn.example/art.jpg"] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "Podcast",
                                            "id": "8800",
                                            "displayTitle": "Tech Talk",
                                            "description": "Weekly show",
                                            "cover": { "id": "podmd5", "urls": ["https://cdn.example/pod.jpg"] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "Flow",
                                            "id": "flow-1",
                                            "title": "Flow",
                                            "subTitle": "Your endless mix",
                                            "cover": { "id": "flmd5", "urls": ["https://cdn.example/flow.jpg"] }
                                        }
                                    },
                                    {
                                        "node": {
                                            "__typename": "FlowConfig",
                                            "id": "flow-chill",
                                            "title": "Flow Chill"
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }),
            );
        }
        return (None, json!({ "data": {} }));
    }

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
        "user.getSongsHistory" => {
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
        "log.listen" => {
            st.log_listens.lock().unwrap().push(body);
            (None, json!({ "error": [], "results": true }))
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
        "deezer.pageSmartTracklist" => {
            assert_eq!(
                body.get("smarttracklist_id").and_then(Value::as_str),
                Some("inspired-by-1")
            );
            assert_eq!(body.get("lang").and_then(Value::as_str), Some("en"));
            (
                None,
                json!({
                    "error": [],
                    "results": {
                        "DATA": {
                            "SMARTTRACKLIST_ID": "inspired-by-1",
                            "TITLE": "Electro Pop",
                            "SUBTITLE": "Featuring Daft Punk",
                            "DESCRIPTION": "Daily mix",
                            "LABEL": "TODAY",
                            "DURATION": 420,
                            "NB_SONG": 2,
                            "COVER": { "MD5": "abc123-dup-def456-gh789", "TYPE": "artist" },
                            "PICTURES": [
                                { "MD5": "pic111", "TYPE": "artist" },
                                { "MD5": "pic222", "TYPE": "artist" },
                                { "MD5": "pic333", "TYPE": "artist" },
                                { "MD5": "pic444", "TYPE": "artist" }
                            ]
                        },
                        "SONGS": {
                            "count": 2,
                            "total": 2,
                            "data": [
                                {
                                    "SNG_ID": "555",
                                    "SNG_TITLE": "Smart Track 555",
                                    "ART_ID": "27",
                                    "ART_NAME": "Daft Punk",
                                    "DURATION": "210"
                                },
                                {
                                    "SNG_ID": "666",
                                    "SNG_TITLE": "Smart Track 666",
                                    "ART_ID": "27",
                                    "ART_NAME": "Daft Punk",
                                    "DURATION": "210"
                                }
                            ]
                        }
                    }
                }),
            )
        }
        "radio.getUserRadio" => {
            assert_eq!(
                body.get("user_id").and_then(Value::as_str),
                Some("777"),
                "radio.getUserRadio must send the logged-in user id"
            );
            let configured = body.get("config_id").and_then(Value::as_str);
            let (first, second) = if configured == Some("happy") {
                ("333", "444")
            } else {
                ("111", "222")
            };
            (
                None,
                json!({
                    "error": [],
                    "results": {
                        "data": [
                            {
                                "SNG_ID": first,
                                "SNG_TITLE": format!("Flow Track {first}"),
                                "ART_ID": "27",
                                "ART_NAME": "Daft Punk",
                                "DURATION": "210"
                            },
                            {
                                "SNG_ID": second,
                                "SNG_TITLE": format!("Flow Track {second}"),
                                "ART_ID": "27",
                                "ART_NAME": "Daft Punk",
                                "DURATION": "210"
                            }
                        ]
                    }
                }),
            )
        }
        "song.getListData" => {
            let ids = body
                .get("sng_ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let rows: Vec<Value> = ids
                .into_iter()
                .map(|id| {
                    json!({
                        "SNG_ID": id,
                        "SNG_TITLE": format!("Smart Track {id}"),
                        "ART_ID": "27",
                        "ART_NAME": "Daft Punk",
                        "DURATION": "210"
                    })
                })
                .collect();
            (None, json!({ "error": [], "results": { "data": rows } }))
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
            description: String::new(),
            owner: "Me".into(),
            owner_id: "777".into(),
            is_loved_track: false,
            status: deezer_core::PlaylistStatus::Public,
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
        recently_played: vec![],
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

#[test]
fn playlist_status_gw_codes_and_labels_roundtrip() {
    use deezer_core::PlaylistStatus;

    assert_eq!(PlaylistStatus::Public.as_gw_code(), 0);
    assert_eq!(PlaylistStatus::Private.as_gw_code(), 1);
    assert_eq!(PlaylistStatus::Collaborative.as_gw_code(), 2);
    assert_eq!(PlaylistStatus::from_gw_code(0), PlaylistStatus::Public);
    assert_eq!(PlaylistStatus::from_gw_code(1), PlaylistStatus::Private);
    assert_eq!(PlaylistStatus::from_gw_code(2), PlaylistStatus::Collaborative);
    assert_eq!(PlaylistStatus::Collaborative.label(), "Collaborative");
}

#[tokio::test]
async fn pipe_recently_played_parses_albums_playlists_artists_podcasts_and_flow() {
    let st = Arc::new(MockLibState::default());
    let base = start_mock_lib_server(Arc::clone(&st)).await;
    let client = Arc::new(client_for(&base));
    client.login().await.expect("login");

    let pipe = client.pipe_queue_backend();
    let items = pipe.fetch_recently_played(20).await.expect("recently played");
    assert_eq!(items.len(), 7);

    assert!(matches!(
        &items[0],
        RecentlyPlayedItem::Album { album, explicit: true }
            if album.id == "5001" && album.name == "Matahari" && album.artists[0].name == "L'Impératrice"
    ));
    assert!(matches!(
        &items[1],
        RecentlyPlayedItem::Playlist(p) if p.id == "999000" && p.is_loved_track && p.track_count == 228
    ));
    assert!(matches!(
        &items[2],
        RecentlyPlayedItem::Playlist(p) if p.id == "101" && !p.is_loved_track && p.name == "Chill"
    ));
    assert!(matches!(
        &items[3],
        RecentlyPlayedItem::Artist(a) if a.id == "27" && a.name == "Daft Punk"
    ));
    assert!(matches!(
        &items[4],
        RecentlyPlayedItem::Podcast(p) if p.id == "8800" && p.name == "Tech Talk"
    ));
    assert!(matches!(
        &items[5],
        RecentlyPlayedItem::Flow { id, title, .. } if id == "flow-1" && title == "Flow"
    ));
    assert!(matches!(
        &items[6],
        RecentlyPlayedItem::Flow { id, title, .. } if id == "flow-chill" && title == "Flow Chill"
    ));

    // Verify PlayContext maps to official Deezer log.listen ctxt types
    assert_eq!(PlayContext::Album("5001".into()).to_gw_ctxt("1"), ("album_page", "5001"));
    assert_eq!(PlayContext::Playlist("101".into()).to_gw_ctxt("1"), ("playlist_page", "101"));
    assert_eq!(PlayContext::Favorites("777".into()).to_gw_ctxt("1"), ("loved", "777"));
    assert_eq!(PlayContext::Artist("27".into()).to_gw_ctxt("1"), ("artist_top", "27"));
    assert_eq!(PlayContext::Podcast("8800".into()).to_gw_ctxt("1"), ("show_page", "8800"));
    assert_eq!(PlayContext::Flow("0".into()).to_gw_ctxt("1"), ("flow", "0"));

    let hot = pipe
        .fetch_recommended_hot_tracks()
        .await
        .expect("hot tracks");
    assert_eq!(hot.len(), 2);
    assert_eq!(hot[0].id, "901");
    assert_eq!(hot[0].name, "La lune");
    assert_eq!(hot[0].artist_line(), "L'Impératrice");
    assert_eq!(hot[0].duration_ms, 215_000);
    assert!(hot[1].explicit);

    // Primary dynamicPage(uri: "home") feed
    let dyn_sections = pipe.fetch_home_feed().await.expect("dynamic home feed");
    assert_eq!(dyn_sections.len(), 2);
    assert_eq!(dyn_sections[0].title, "80s Pop");
    assert!(matches!(
        &dyn_sections[0].items[0],
        HomeFeedItem::Playlist { playlist, fans_count: 94287, .. } if playlist.id == "301"
    ));
    assert_eq!(dyn_sections[1].title, "Made for you, every day");
    assert!(matches!(
        &dyn_sections[1].items[0],
        HomeFeedItem::SmartTracklist { id, title, artwork_url, .. }
            if id == "stl-nov"
                && title == "My top November"
                && artwork_url == "https://cdn.example/nov-mosaic.jpg"
    ));

    // Fallback to madeForMe + recommendations when dynamicPage is empty
    *st.empty_dynamic_home.lock().unwrap() = true;
    let fb_sections = pipe.fetch_home_feed().await.expect("fallback home feed");
    assert_eq!(fb_sections.len(), 2);
    assert_eq!(fb_sections[0].title, "Made for you, every day");
    assert!(matches!(
        &fb_sections[0].items[0],
        HomeFeedItem::SmartTracklist { id, artwork_url, .. }
            if id == "stl-fb" && artwork_url == "https://cdn.example/epop-mosaic.jpg"
    ));
    assert_eq!(fb_sections[1].title, "New releases for you");

    // SmartTracklist hydration
    let stl_tracks = pipe
        .fetch_smart_tracklist_tracks("stl-nov")
        .await
        .expect("smart tracklist tracks");
    assert_eq!(stl_tracks.len(), 2);
    assert_eq!(stl_tracks[0].id, "111");
    assert_eq!(stl_tracks[1].id, "222");

    // SmartTracklist detail via GW deezer.pageSmartTracklist
    let (meta, stl_gw_tracks) = client
        .smart_tracklist("inspired-by-1", "en")
        .await
        .expect("smart tracklist detail");
    assert_eq!(meta.id, "inspired-by-1");
    assert_eq!(meta.title, "Electro Pop");
    assert_eq!(meta.subtitle, "Featuring Daft Punk");
    assert_eq!(meta.description, "Daily mix");
    assert_eq!(meta.label, "TODAY");
    assert_eq!(meta.track_count, 2);
    assert_eq!(meta.duration_ms, 420_000);
    assert_eq!(
        meta.artwork_url,
        "https://e-cdns-images.dzcdn.net/images/artist/pic111-pic222-pic333-pic444/500x500-000000-80-0-0.jpg"
    );
    assert_eq!(meta.artwork_md5, "pic111-pic222-pic333-pic444");
    let gw_ids: Vec<&str> = stl_gw_tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(gw_ids, ["555", "666"]);
    assert_eq!(stl_gw_tracks[0].name, "Smart Track 555");

    // Flow moods use GW radio.getUserRadio with config_id, generic Flow has none
    let happy = client.flow_config("happy").await.expect("happy flow config");
    assert_eq!(happy.len(), 2);
    assert_eq!(happy[0].id, "333");
    assert_eq!(happy[0].name, "Flow Track 333");
    let generic = client.flow_config("").await.expect("default flow");
    assert_eq!(generic[0].id, "111");
    let generic_zero = client.flow_config("0").await.expect("zero flow");
    assert_eq!(generic_zero[1].id, "222");
}

#[test]
fn parse_explore_html_extracts_channels_spotlight_and_genre_grid() {
    use deezer_core::{ExploreItem, ExploreLayout, client::parse_explore_html_or_json};

    let html = r##"<!doctype html><html><body><script>window.__DZR_APP_STATE__ = {
        "title": "Explore",
        "sections": [
            {
                "group_id": "top-channels",
                "layout": "horizontal-grid",
                "title": null,
                "items": [
                    {
                        "id": null,
                        "type": "channel",
                        "title": "My Deezer Year",
                        "target": "/story/mdy"
                    },
                    {
                        "id": null,
                        "type": "channel",
                        "title": "Music Quiz",
                        "target": "/channels/games"
                    },
                    {
                        "id": null,
                        "type": "channel",
                        "title": "Concerts",
                        "target": "/concerts"
                    },
                    {
                        "id": null,
                        "type": "channel",
                        "title": "Podcasts",
                        "target": "/channels/podcasts",
                        "pictures": [{"md5": "1d947a55e5df739b601bdb707cf7243f", "type": "misc"}]
                    }
                ]
            },
            {
                "group_id": "spotlight",
                "layout": "large-card",
                "title": "Discover something new",
                "items": [
                    {
                        "id": "8840851662",
                        "type": "playlist",
                        "title": "100% SDM",
                        "subtitle": "50 tracks - 43 790 fans",
                        "data": {
                            "PLAYLIST_ID": "8840851662",
                            "TITLE": "100% SDM",
                            "PLAYLIST_PICTURE": "d2768bd697949568d876811e0c761e98",
                            "PICTURE_TYPE": "playlist",
                            "NB_SONG": 50
                        }
                    }
                ]
            },
            {
                "group_id": "explore-all",
                "layout": "grid",
                "title": "Explore all",
                "items": [
                    {
                        "id": "90c81be3",
                        "type": "channel",
                        "title": "Charts",
                        "target": "/channels/charts",
                        "background_color": "#A238FF"
                    }
                ]
            }
        ]
    };</script></body></html>"##;

    let page = parse_explore_html_or_json(html).expect("parsed explore page");
    assert_eq!(page.title, "Explore");
    assert_eq!(page.sections.len(), 3);
    assert_eq!(page.sections[0].layout, ExploreLayout::HorizontalGrid);
    assert!(page.sections[0].title.is_none());
    match &page.sections[0].items[0] {
        ExploreItem::Channel(ch) => {
            assert_eq!(ch.title, "Podcasts");
            assert_eq!(ch.target, "/channels/podcasts");
            assert!(ch.artwork_url.contains("misc/1d947a55e5df739b601bdb707cf7243f"));
        }
        other => panic!("expected channel, got {other:?}"),
    }
    assert_eq!(page.sections[1].layout, ExploreLayout::LargeCard);
    assert_eq!(page.sections[2].layout, ExploreLayout::Grid);
    match &page.sections[2].items[0] {
        ExploreItem::Channel(ch) => {
            assert_eq!(ch.background_color.as_deref(), Some("#A238FF"));
        }
        other => panic!("expected genre channel, got {other:?}"),
    }
}

#[tokio::test]
async fn log_listen_start_and_commit_share_stream_id_and_report_duration() {
    let st = Arc::new(MockLibState::default());
    let base = start_mock_lib_server(Arc::clone(&st)).await;
    let client = client_for(&base);
    client.login().await.expect("login");

    let ctx = PlayContext::Playlist("998877".to_string());
    client
        .log_listen_start(
            "445566",
            &deezer_core::MediaFormat::Mp3_320,
            "stream-uuid-123",
            1_700_000_000,
            true,
            Some("445567"),
            &ctx,
        )
        .await
        .expect("log_listen_start");

    client
        .log_listen_commit(
            "445566",
            &deezer_core::MediaFormat::Mp3_320,
            "stream-uuid-123",
            1_700_000_000,
            34,
            2,
            1,
            true,
            Some("445567"),
            &ctx,
        )
        .await
        .expect("log_listen_commit");

    let calls = st.log_listens.lock().unwrap();
    assert_eq!(calls.len(), 2);

    let start_p = &calls[0]["params"];
    assert_eq!(start_p["stream_id"], "stream-uuid-123");
    assert_eq!(start_p["lt"], 0);
    assert_eq!(start_p["ts_listen"], 1_700_000_000);
    assert_eq!(start_p["ctxt"]["t"], "playlist_page");
    assert_eq!(start_p["ctxt"]["id"], "998877");
    assert_eq!(calls[0]["next_media"]["media"]["id"], "445567");

    let commit_p = &calls[1]["params"];
    assert_eq!(commit_p["stream_id"], "stream-uuid-123");
    assert_eq!(commit_p["lt"], 34);
    assert_eq!(commit_p["ts_listen"], 1_700_000_000);
    assert!(commit_p["timestamp"].as_u64().unwrap() >= 1_700_000_000);
    assert_eq!(commit_p["stat"]["seek"], 2);
    assert_eq!(commit_p["stat"]["pause"], 1);
    assert_eq!(commit_p["ctxt"]["t"], "playlist_page");
    assert_eq!(commit_p["ctxt"]["id"], "998877");
}
