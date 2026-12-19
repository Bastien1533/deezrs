//! Local HTTP-mock integration tests for `DeezerClient` and `DownloadManager`.
//!
//! Uses a lightweight raw `tokio::net::TcpListener` HTTP/1.1 mock server so tests
//! run 100% offline with full control over `Set-Cookie`, `Range` / `If-Range` /
//! `206 Partial Content`, mid-body TCP drops, short `Content-Length`, stale GW
//! token rotation, Family profile switching, `FALLBACK` hops, ISRC fallback,
//! transient 5xx retries, and preview fallback.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use deezer_core::cache::{MediaCache, StreamMeta};
use deezer_core::client::{DeezerClient, DeezerEndpoints};
use deezer_core::crypto::encrypt_track;
use deezer_core::downloader::{
    CancellationToken, DownloadConfig, DownloadEvent, DownloadManager, OverwriteMode,
    download_stream_to_file,
};
use deezer_core::error::DeezerError;
use deezer_core::models::{
    AudioQuality, FileSizes, MediaFormat, PrepareStreamOptions, StreamPlan,
};
use lofty::config::ParseOptions;
use lofty::file::AudioFile;
use lofty::id3::v2::FrameId;
use lofty::mpeg::MpegFile;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "deezrs_http_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Minimal raw HTTP/1.1 request parsed from a TCP stream.
struct MockRequest {
    _method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Raw HTTP/1.1 response returned by mock handlers (supports simulating mid-body TCP drop!).
struct MockResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// If set, declares `Content-Length` as `declared_content_length` while only writing `body`
    /// and closing the socket (simulating a mid-body TCP drop or truncated transfer).
    declared_content_length: Option<usize>,
}

impl MockResponse {
    fn json(val: serde_json::Value) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&val).unwrap(),
            declared_content_length: None,
        }
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn status(status: u16, reason: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body,
            declared_content_length: None,
        }
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<MockRequest> {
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

    let head_str = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head_str.lines();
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

    let content_len: usize = headers
        .get("content-length")
        .and_then(|s| s.parse().ok())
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

    Some(MockRequest {
        _method: method,
        target,
        headers,
        body,
    })
}

async fn spawn_mock_server<F>(handler: F) -> String
where
    F: Fn(MockRequest) -> MockResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut socket).await else {
                    return;
                };
                let resp = h(req);
                let cl = resp.declared_content_length.unwrap_or(resp.body.len());
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {cl}\r\nConnection: close\r\n",
                    resp.status, resp.reason
                );
                for (k, v) in &resp.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&resp.body).await;
                let _ = socket.shutdown().await;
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

fn minimal_mp3_10kb() -> Vec<u8> {
    // 10 frames * 1044 bytes = 10,440 bytes (> 5 Blowfish stripes + tail).
    let frame_len = 1044usize;
    let mut out = Vec::with_capacity(frame_len * 10);
    for idx in 0..10u8 {
        let mut frame = vec![idx.wrapping_add(1); frame_len];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0xE0;
        frame[3] = 0x00;
        out.extend_from_slice(&frame);
    }
    out
}

fn minimal_png_bytes() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE,
        0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T',
        0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00,
        0x18, 0xDD, 0x8D, 0xB0,
        0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ]
}

// =============================================================================
// 1. ARL Login, Expired ARL, Network Error, Stale Token Re-Login & Family Profile
// =============================================================================

#[tokio::test]
async fn arl_login_expired_arl_and_network_error_classification() {
    let base = spawn_mock_server(|req| {
        let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
        if cookie.contains("arl=good_arl") {
            MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok-123",
                    "USER": {
                        "USER_ID": 4242,
                        "BLOG_NAME": "Bastien",
                        "OPTIONS": {
                            "license_token": "lic-abc",
                            "web_hq": true,
                            "web_lossless": true
                        }
                    },
                    "OFFERS": [{ "title": "Deezer HiFi" }]
                }
            }))
            .with_header("Set-Cookie", "sid=sid-xyz; Path=/; HttpOnly")
        } else if cookie.contains("arl=quota_arl") {
            MockResponse::json(json!({
                "error": { "QUOTA_ERROR": "rate limit" },
                "results": {}
            }))
        } else {
            // Anonymous / expired ARL response from Deezer.
            MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "",
                    "USER": { "USER_ID": 0 }
                }
            }))
        }
    })
    .await;

    // Good ARL
    let client = DeezerClient::with_endpoints("good_arl", endpoints_for(&base)).unwrap();
    assert_eq!(client.quality(), AudioQuality::Mp3_320);
    let acc = client.login().await.expect("login ok");
    assert!(acc.logged_in);
    assert!(acc.can_hq);
    assert!(acc.can_hifi);
    assert!(acc.premium);
    assert_eq!(acc.user_id, "4242");
    assert_eq!(acc.name, "Bastien");
    assert_eq!(acc.offer, "Deezer HiFi");

    // Expired ARL -> DeezerError::ArlExpired
    let bad = DeezerClient::with_endpoints("expired_arl", endpoints_for(&base)).unwrap();
    let err = bad.login().await.unwrap_err();
    assert!(err.is_arl_expired(), "expected ArlExpired, got {err:?}");

    // Non-AUTH gateway error -> GwApi (not misclassified as ArlExpired)
    let quota = DeezerClient::with_endpoints("quota_arl", endpoints_for(&base)).unwrap();
    let err = quota.login().await.unwrap_err();
    assert!(matches!(err, DeezerError::GwApi { .. }), "got {err:?}");

    // Unreachable port -> DeezerError::NoNetwork
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = listener.local_addr().unwrap().port();
    drop(listener);
    let dead_ep = endpoints_for(&format!("http://127.0.0.1:{dead_port}"));
    let offline = DeezerClient::with_endpoints("good_arl", dead_ep).unwrap();
    let err = offline.login().await.unwrap_err();
    assert!(err.is_no_network(), "expected NoNetwork, got {err:?}");
}

#[tokio::test]
async fn gw_stale_token_auto_relogin_and_family_profile_switch() {
    let login_calls = Arc::new(AtomicUsize::new(0));
    let login_calls_srv = login_calls.clone();

    let base = spawn_mock_server(move |req| {
        if req.target.contains("method=deezer.getUserData") {
            let n = login_calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
            let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
            // After user.loginMulti, same sid returns kid profile 9002.
            if cookie.contains("sid=sid-family") {
                return MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "checkForm": format!("tok-fam-{n}"),
                        "USER": {
                            "USER_ID": 9002,
                            "BLOG_NAME": "Family Member",
                            "OPTIONS": { "license_token": "lic-fam", "web_hq": true }
                        }
                    }
                }));
            }
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": format!("tok-{n}"),
                    "USER": {
                        "USER_ID": 1001,
                        "BLOG_NAME": "Admin",
                        "OPTIONS": { "license_token": "lic-1", "web_hq": true }
                    }
                }
            }))
            .with_header("Set-Cookie", "sid=sid-family; Path=/");
        }

        if req.target.contains("method=user.loginMulti") {
            return MockResponse::json(json!({ "error": {}, "results": true }));
        }

        if req.target.contains("method=song.getData") {
            // First call with stale token `tok-fam-2` fails with VALID_TOKEN_REQUIRED;
            // auto-relogin produces a fresh token and succeeds!
            if req.target.contains("api_token=tok-fam-2") {
                return MockResponse::json(json!({
                    "error": { "VALID_TOKEN_REQUIRED": "Invalid CSRF token" },
                    "results": {}
                }));
            }
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "SNG_ID": "555",
                    "SNG_TITLE": "Recovered Track",
                    "DURATION": "200",
                    "ART_ID": "10",
                    "ART_NAME": "Artist",
                    "ALB_TITLE": "Album"
                }
            }));
        }

        MockResponse::status(404, "Not Found", Vec::new())
    })
    .await;

    let client = DeezerClient::with_endpoints("arl_fam", endpoints_for(&base)).unwrap();
    client.set_profile_id(Some("9002")).unwrap();
    let acc = client.login().await.expect("family login");
    assert_eq!(acc.user_id, "9002");
    assert_eq!(acc.name, "Family Member");

    // First `track()` sees stale token -> triggers automatic re-login -> succeeds on retry!
    let t = client.track("555").await.expect("auto-relogin succeeded");
    assert_eq!(t.name, "Recovered Track");
    assert_eq!(client.user_id(), "9002", "re-login kept Family profile");
}

#[tokio::test]
async fn family_profiles_list_and_autolog_pipe_jwt_scoping() {
    let auth_cookies = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let auth_cookies_srv = auth_cookies.clone();

    let base = spawn_mock_server(move |req| {
        let cookie = req.headers.get("cookie").cloned().unwrap_or_default();

        if req.target.contains("method=deezer.getUserData") {
            if cookie.contains("arl=arl_sub_2002") || cookie.contains("sid=sid-sub") {
                return MockResponse::json(json!({
                    "error": [],
                    "results": {
                        "SESSION_ID": "sid-root",
                        "checkForm": "tok-sub",
                        "USER_TOKEN": "utok-sub",
                        "USER": {
                            "USER_ID": 2002u64,
                            "BLOG_NAME": "Sub Profile",
                            "USER_PICTURE": "aabbccddeeff00112233445566778899",
                            "MULTI_ACCOUNT": { "ENABLED": true, "ACTIVE": true },
                            "OPTIONS": { "license_token": "lic-sub", "web_hq": true, "web_lossless": true }
                        }
                    }
                }));
            }
            return MockResponse::json(json!({
                "error": [],
                "results": {
                    "SESSION_ID": "sid-root",
                    "checkForm": "tok-admin",
                    "USER_TOKEN": "utok-admin",
                    "USER": {
                        "USER_ID": 1001,
                        "BLOG_NAME": "Admin",
                        "USER_PICTURE": "",
                        "MULTI_ACCOUNT": { "ENABLED": true, "ACTIVE": true },
                        "OPTIONS": { "license_token": "lic-admin", "web_hq": true, "web_lossless": true }
                    }
                }
            }));
        }

        if req.target.contains("method=deezer.getChildAccounts") {
            return MockResponse::json(json!({
                "error": [],
                "results": [
                    {
                        "USER_ID": "1001",
                        "USER_PICTURE": "",
                        "BLOG_NAME": "Admin",
                        "IS_KID": false,
                        "PARENT_ID": null,
                        "EXTRA_FAMILY": { "IS_LOGGABLE_AS": true, "CAPTION": "Admin" }
                    },
                    {
                        "USER_ID": "2002",
                        "USER_PICTURE": "aabbccddeeff00112233445566778899",
                        "BLOG_NAME": "Sub Profile",
                        "IS_KID": false,
                        "PARENT_ID": 1001,
                        "EXTRA_FAMILY": { "IS_LOGGABLE_AS": true, "CAPTION": "" }
                    },
                    {
                        "USER_ID": "5555",
                        "USER_PICTURE": "",
                        "BLOG_NAME": "Kid",
                        "IS_KID": true,
                        "PARENT_ID": 1001,
                        "EXTRA_FAMILY": { "IS_LOGGABLE_AS": true, "CAPTION": "" }
                    },
                    {
                        "USER_ID": "9999",
                        "USER_PICTURE": "",
                        "BLOG_NAME": "Independent",
                        "IS_KID": false,
                        "PARENT_ID": 1001,
                        "EXTRA_FAMILY": { "IS_LOGGABLE_AS": false, "CAPTION": "" }
                    }
                ]
            }));
        }

        if req.target.contains("method=user.loginMulti") {
            // Simulate PHP deleting the parent ARL cookie while switching the session.
            return MockResponse::json(json!({ "error": [], "results": { "USER_ID": 2002u64 } }))
                .with_header(
                    "Set-Cookie",
                    "arl=deleted; expires=Thu, 01-Jan-1970 00:00:01 GMT; Max-Age=0; path=/",
                );
        }

        if req.target.contains("method=deezer.userAutolog") {
            // Real Deezer reverts to parent if the parent's root ARL is still sent,
            // and rejects `arl=deleted`!
            assert!(
                !cookie.contains("arl=arl_root") && !cookie.contains("arl=deleted"),
                "deezer.userAutolog must not send parent arl_root or arl=deleted: {cookie}"
            );
            assert!(cookie.contains("sid=sid-root"));
            return MockResponse::json(json!({
                "error": [],
                "results": {
                    "sid": "sid-root",
                    "user_id": 2002u64,
                    "jwt": "jwt_from_autolog_sub",
                    "arl": "arl_sub_2002"
                }
            }));
        }

        if req.target.starts_with("/auth") {
            auth_cookies_srv.lock().unwrap().push(cookie.clone());
            let jwt = if cookie.contains("arl=arl_sub_2002") {
                "jwt_renewed_sub"
            } else {
                "jwt_renewed_admin"
            };
            return MockResponse::json(json!({ "jwt": jwt, "expires_in": 360 }));
        }

        MockResponse::status(404, "Not Found", Vec::new())
    })
    .await;

    let mut ep = endpoints_for(&base);
    ep.auth_url = format!("{base}/auth");
    let client = Arc::new(DeezerClient::with_endpoints("arl_root", ep).unwrap());

    let admin = client.login().await.expect("admin login");
    assert_eq!(admin.user_id, "1001");
    assert!(admin.family_enabled);
    assert!(admin.picture_url(120).is_empty());

    let profiles = client.profiles().await.expect("profiles");
    assert_eq!(profiles.len(), 3, "non-loggable profile should be filtered out");
    assert!(profiles[0].is_admin && profiles[0].current);
    assert_eq!(profiles[1].user_id, "2002");
    assert!(!profiles[1].picture_url(120).is_empty());
    assert!(profiles[2].is_kid);

    // Switch into sub-profile -> deezer.userAutolog seeds JWT & active_arl.
    let sub = client
        .switch_profile(Some("2002"))
        .await
        .expect("switch to sub");
    assert_eq!(sub.user_id, "2002");
    assert_eq!(sub.name, "Sub Profile");
    assert!(sub.picture_url(120).contains("aabbccddeeff00112233445566778899"));

    let pipe_sub = client.pipe_queue_backend();
    assert_eq!(
        pipe_sub.bearer_jwt(false).await.expect("seeded autolog jwt"),
        "jwt_from_autolog_sub"
    );
    // Forced refresh hits /auth with the sub-profile's active_arl!
    assert_eq!(
        pipe_sub.bearer_jwt(true).await.expect("renewed sub jwt"),
        "jwt_renewed_sub"
    );

    // Switching back to Admin uses the preserved root ARL (never overwritten).
    let back = client
        .switch_profile(Some("1001"))
        .await
        .expect("switch back to admin");
    assert_eq!(back.user_id, "1001");
    let pipe_admin = client.pipe_queue_backend();
    assert_eq!(
        pipe_admin.bearer_jwt(true).await.expect("renewed admin jwt"),
        "jwt_renewed_admin"
    );

    let seen = auth_cookies.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].contains("arl=arl_sub_2002"));
    assert!(seen[1].contains("arl=arl_root"));
}

// =============================================================================
// 2. prepare_stream: MP3_320 default, FLAC_24, FALLBACK hops, ISRC, 5xx retry, Preview
// =============================================================================

#[tokio::test]
async fn prepare_stream_fallback_hops_isrc_hires_and_preview_rules() {
    let media_503_once = Arc::new(AtomicUsize::new(0));
    let media_503_srv = media_503_once.clone();

    let base = spawn_mock_server(move |req| {
        if req.target.contains("method=deezer.getUserData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok",
                    "USER": {
                        "USER_ID": 7,
                        "BLOG_NAME": "Tester",
                        "OPTIONS": {
                            "license_token": "lic",
                            "web_hq": true,
                            "web_lossless": true
                        }
                    }
                }
            }));
        }

        if req.target.contains("method=song.getData") {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let id = body.get("sng_id").and_then(|v| v.as_str()).unwrap_or("");
            return match id {
                // Track 100 -> FALLBACK to 101
                "100" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "100",
                        "TRACK_TOKEN": "tok-100-unentitled",
                        "GAIN": "-7.0",
                        "FILESIZE_MP3_320": "5000000",
                        "FALLBACK": { "SNG_ID": "101" }
                    }
                })),
                // Track 101 -> valid MP3_320
                "101" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "101",
                        "TRACK_TOKEN": "tok-101-ok",
                        "GAIN": "-6.5",
                        "FILESIZE_MP3_320": "5000000"
                    }
                })),
                // Track 200 -> has FILESIZE_FLAC_24 > 0
                "200" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "200",
                        "TRACK_TOKEN": "tok-200-hires",
                        "FILESIZE_FLAC_24": "99999999",
                        "FILESIZE_FLAC": "30000000",
                        "FILESIZE_MP3_320": "8000000"
                    }
                })),
                // Track 300 -> no full media, no FALLBACK, has ISRC -> resolves via /track/isrc:
                "300" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "300",
                        "TRACK_TOKEN": "tok-300-unentitled",
                        "ISRC": "USALT0000301",
                        "FILESIZE_MP3_320": "5000000"
                    }
                })),
                "301" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "301",
                        "TRACK_TOKEN": "tok-301-ok",
                        "FILESIZE_MP3_320": "5000000"
                    }
                })),
                // Track 400 -> preview only
                "400" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "400",
                        "TRACK_TOKEN": "tok-400-preview-only",
                        "FILESIZE_MP3_320": "5000000"
                    }
                })),
                // Track 500 -> transient 503 once, then succeeds
                "500" => MockResponse::json(json!({
                    "error": {},
                    "results": {
                        "SNG_ID": "500",
                        "TRACK_TOKEN": "tok-500-flaky",
                        "FILESIZE_MP3_320": "5000000"
                    }
                })),
                _ => MockResponse::json(json!({ "error": { "DATA_ERROR": "not found" }, "results": {} })),
            };
        }

        if req.target == "/media" {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let tok = body["track_tokens"][0].as_str().unwrap_or("");
            let first_fmt = body["media"][0]["formats"][0]["format"]
                .as_str()
                .unwrap_or("MP3_320");

            if tok == "tok-500-flaky" && media_503_srv.fetch_add(1, Ordering::SeqCst) == 0 {
                return MockResponse::status(503, "Service Unavailable", Vec::new());
            }
            if tok.ends_with("-ok") || tok == "tok-200-hires" || tok == "tok-500-flaky" {
                return MockResponse::json(json!({
                    "data": [{
                        "media": [{
                            "format": first_fmt,
                            "sources": [{ "url": format!("https://cdn.example/{tok}.{first_fmt}") }]
                        }]
                    }]
                }));
            }
            return MockResponse::json(json!({
                "data": [{
                    "errors": [{ "code": 2002, "message": "Track not available" }]
                }]
            }));
        }

        if req.target == "/rest/track/isrc:USALT0000301" {
            return MockResponse::json(json!({
                "id": 301,
                "title": "ISRC Replacement",
                "duration": 180,
                "artist": { "id": 1, "name": "Artist" },
                "album": { "id": 2, "title": "Album" }
            }));
        }

        if req.target == "/rest/track/400" {
            return MockResponse::json(json!({
                "id": 400,
                "preview": "https://cdn.example/preview-400.mp3"
            }));
        }

        MockResponse::status(404, "Not Found", Vec::new())
    })
    .await;

    let client = DeezerClient::with_endpoints("arl", endpoints_for(&base)).unwrap();
    client.login().await.unwrap();

    // 1. FALLBACK hop 100 -> 101 defaults to MP3_320.
    let plan = client
        .prepare_stream("100", &PrepareStreamOptions::default())
        .await
        .unwrap();
    assert_eq!(plan.track_id, "101");
    assert_eq!(plan.requested_track_id, "100");
    assert_eq!(plan.format, MediaFormat::Mp3_320);
    assert!(plan.substituted);
    assert!(plan.encrypted);
    assert!(!plan.preview);

    // 2. Hi-Res FLAC_24 requested when quality=Flac and FILESIZE_FLAC_24 > 0.
    let hires_opts = PrepareStreamOptions {
        quality: Some(AudioQuality::Flac),
        ..Default::default()
    };
    let plan = client.prepare_stream("200", &hires_opts).await.unwrap();
    assert_eq!(plan.format, MediaFormat::Flac24);

    // 3. ISRC fallback resolves 300 -> 301 when enabled.
    let isrc_opts = PrepareStreamOptions::for_download(AudioQuality::Mp3_320, true, true);
    let plan = client.prepare_stream("300", &isrc_opts).await.unwrap();
    assert_eq!(plan.track_id, "301");
    assert!(plan.substituted);

    // 4. Preview-only track: playback gets unencrypted preview; download gets Err(PreviewOnly).
    let prev_plan = client
        .prepare_stream("400", &PrepareStreamOptions::default())
        .await
        .unwrap();
    assert!(prev_plan.preview);
    assert!(!prev_plan.encrypted);

    let dl_err = client
        .prepare_stream("400", &PrepareStreamOptions::for_download(AudioQuality::Mp3_320, true, false))
        .await
        .unwrap_err();
    assert!(dl_err.is_preview_only(), "expected PreviewOnly, got {dl_err:?}");

    // 5. Transient 503 retries and succeeds without downgrading to preview.
    let plan = client
        .prepare_stream("500", &PrepareStreamOptions::default())
        .await
        .unwrap();
    assert!(!plan.preview);
    assert_eq!(plan.format, MediaFormat::Mp3_320);

    // 6. Zero-network prepare_stream_cached hits MediaCache metadata.
    let cache_dir = temp_dir("cached_plan");
    let cache = MediaCache::open(&cache_dir, 4096).unwrap();
    cache
        .put_meta(
            "999.MP3_320",
            StreamMeta {
                format: "MP3_320".into(),
                encrypted: true,
                gain_db: -5.5,
                preview: false,
                duration_ms: 190_000,
            },
        )
        .unwrap();
    let cached_plan = client
        .prepare_stream_cached("999", Some(&cache), &PrepareStreamOptions::default())
        .await
        .unwrap();
    assert!(cached_plan.cdn_url.is_empty());
    assert_eq!(cached_plan.format, MediaFormat::Mp3_320);
    assert_eq!(cached_plan.gain_db, -5.5);

    let _ = fs::remove_dir_all(&cache_dir);
}

// =============================================================================
// 3. End-to-End Deemix-Style DownloadManager w/ Range Resume, Tagging & Errors
// =============================================================================

#[tokio::test]
async fn downloader_end_to_end_range_resume_decrypt_tag_and_sidecars() {
    let track_id = "88888";
    let plain_mp3 = minimal_mp3_10kb();
    let encrypted_mp3 = encrypt_track(track_id, &plain_mp3).unwrap();
    let art_png = minimal_png_bytes();

    let cdn_calls = Arc::new(AtomicUsize::new(0));
    let cdn_calls_srv = cdn_calls.clone();
    let enc_for_srv = encrypted_mp3.clone();
    let art_for_srv = art_png.clone();

    let base_holder = Arc::new(tokio::sync::RwLock::new(String::new()));
    let base_for_srv = base_holder.clone();

    let base = spawn_mock_server(move |req| {
        let base_url = base_for_srv.try_read().map(|g| g.clone()).unwrap_or_default();

        if req.target.contains("method=deezer.getUserData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok-dl",
                    "USER": {
                        "USER_ID": 11,
                        "BLOG_NAME": "Downloader",
                        "OPTIONS": {
                            "license_token": "lic-dl",
                            "web_hq": true,
                            "web_lossless": true
                        }
                    }
                }
            }));
        }

        if req.target.contains("method=song.getData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "SNG_ID": "88888",
                    "SNG_TITLE": "Midnight City",
                    "TRACK_TOKEN": "tok-88888",
                    "DURATION": "243",
                    "ART_ID": "50",
                    "ART_NAME": "M83",
                    "ALB_ID": "60",
                    "ALB_TITLE": "Hurry Up, We're Dreaming",
                    "ALB_PICTURE": "",
                    "TRACK_NUMBER": "2",
                    "DISK_NUMBER": "1",
                    "ISRC": "FR9W11101234",
                    "BPM": "105",
                    "GAIN": "-8.4",
                    "COPYRIGHT": "(P) 2011 M83",
                    "EXPLICIT_LYRICS": "0",
                    "FILESIZE_MP3_320": "9700000"
                }
            }));
        }

        if req.target.contains("method=song.getLyrics") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "LYRICS_TEXT": "Waiting in a car",
                    "LYRICS_SYNC_JSON": [
                        { "milliseconds": "5000", "line": "Waiting in a car" }
                    ]
                }
            }));
        }

        if req.target == "/rest/track/88888" {
            return MockResponse::json(json!({
                "id": 88888,
                "title": "Midnight City",
                "duration": 243,
                "track_position": 2,
                "disk_number": 1,
                "isrc": "FR9W11101234",
                "bpm": 105,
                "gain": -8.4,
                "release_date": "2011-10-18",
                "artist": { "id": 50, "name": "M83" },
                "album": {
                    "id": 60,
                    "title": "Hurry Up, We're Dreaming",
                    "cover_medium": format!("{base_url}/cover.png")
                }
            }));
        }

        if req.target == "/rest/album/60" {
            return MockResponse::json(json!({
                "id": 60,
                "title": "Hurry Up, We're Dreaming",
                "upc": "5099908455529",
                "label": "Naive",
                "record_type": "album",
                "release_date": "2011-10-18",
                "nb_tracks": 22,
                "artist": { "id": 50, "name": "M83" },
                "genres": { "data": [{ "name": "Electronic" }] },
                "cover_medium": format!("{base_url}/cover.png")
            }));
        }

        if req.target == "/media" {
            return MockResponse::json(json!({
                "data": [{
                    "media": [{
                        "format": "MP3_320",
                        "sources": [{ "url": format!("{base_url}/cdn/88888.mp3") }]
                    }]
                }]
            }));
        }

        if req.target == "/cover.png" {
            return MockResponse {
                status: 200,
                reason: "OK",
                headers: vec![("Content-Type".into(), "image/png".into())],
                body: art_for_srv.clone(),
                declared_content_length: None,
            };
        }

        if req.target == "/cdn/88888.mp3" {
            let call = cdn_calls_srv.fetch_add(1, Ordering::SeqCst);
            let total = enc_for_srv.len();
            if call == 0 {
                // First request: deliver first 4500 bytes while declaring full Content-Length
                // and closing the socket -> reqwest observes premature EOF error -> Range resume!
                return MockResponse {
                    status: 200,
                    reason: "OK",
                    headers: vec![("ETag".into(), "\"v1\"".into())],
                    body: enc_for_srv[..4500].to_vec(),
                    declared_content_length: Some(total),
                };
            }
            // Resumed request MUST carry Range: bytes=4500- and If-Range: "v1".
            let range = req.headers.get("range").cloned().unwrap_or_default();
            let if_range = req.headers.get("if-range").cloned().unwrap_or_default();
            assert_eq!(range, "bytes=4500-");
            assert_eq!(if_range, "\"v1\"");
            return MockResponse {
                status: 206,
                reason: "Partial Content",
                headers: vec![
                    ("ETag".into(), "\"v1\"".into()),
                    ("Content-Range".into(), format!("bytes 4500-{}/{total}", total - 1)),
                ],
                body: enc_for_srv[4500..].to_vec(),
                declared_content_length: None,
            };
        }

        MockResponse::status(404, "Not Found", Vec::new())
    })
    .await;

    *base_holder.write().await = base.clone();

    let client = Arc::new(DeezerClient::with_endpoints("arl", endpoints_for(&base)).unwrap());
    client.login().await.unwrap();

    let mut cfg = DownloadConfig::default();
    assert_eq!(cfg.quality, AudioQuality::Mp3_320);
    cfg.save_folder_cover = true;
    cfg.save_lrc_lyrics = true;

    let mgr = DownloadManager::new(client.clone(), cfg);
    let mut rx = mgr.subscribe();
    let out_dir = temp_dir("dl_e2e");

    let outcome = mgr
        .download_track_by_id("88888", &out_dir, None)
        .await
        .expect("download succeeded with Range resume");

    assert_eq!(outcome.actual_format, MediaFormat::Mp3_320);
    assert!(!outcome.skipped);
    assert!(outcome.path.exists());
    assert_eq!(cdn_calls.load(Ordering::SeqCst), 2, "should have resumed once via Range");

    // Verify MP3 tags + embedded cover art + ReplayGain on downloaded file.
    let mut f = File::open(&outcome.path).unwrap();
    let mpeg = MpegFile::read_from(&mut f, ParseOptions::new().read_properties(false)).unwrap();
    let tag = mpeg.id3v2().expect("id3v2 tag written");
    assert_eq!(
        tag.get_text(&FrameId::Valid(Cow::Borrowed("TIT2"))),
        Some("Midnight City")
    );
    assert_eq!(
        tag.get_text(&FrameId::Valid(Cow::Borrowed("TPE1"))),
        Some("M83")
    );
    assert_eq!(
        tag.get_text(&FrameId::Valid(Cow::Borrowed("TRCK"))),
        Some("2/22")
    );
    assert_eq!(tag.get_user_text("BARCODE"), Some("5099908455529"));
    assert_eq!(tag.get_user_text("REPLAYGAIN_TRACK_GAIN"), Some("-10.00 dB"));
    let embedded_cover = tag.into_iter().any(|frame| {
        matches!(frame, lofty::id3::v2::Frame::Picture(p) if p.picture.data() == art_png.as_slice())
    });
    assert!(embedded_cover, "downloaded MP3 must embed fetched cover art");

    // Sidecars written cleanly.
    let lrc_path = outcome.path.with_extension("lrc");
    assert!(lrc_path.exists());
    assert!(fs::read_to_string(&lrc_path).unwrap().contains("[00:05.00] Waiting in a car"));
    assert!(outcome.path.parent().unwrap().join("cover.jpg").exists());

    // Confirm progress/lifecycle events were emitted.
    let mut saw_completed = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, DownloadEvent::Completed { .. }) {
            saw_completed = true;
        }
    }
    assert!(saw_completed);

    // Second run with OverwriteMode::Skip skips without touching CDN again.
    let outcome2 = mgr.download_track_by_id("88888", &out_dir, None).await.unwrap();
    assert!(outcome2.skipped);
    assert_eq!(cdn_calls.load(Ordering::SeqCst), 2);

    // OverwriteMode::RefreshTags runs merge-safe retag without re-downloading.
    let refresh_cfg = DownloadConfig {
        overwrite: OverwriteMode::RefreshTags,
        ..Default::default()
    };
    let mgr_refresh = DownloadManager::new(client.clone(), refresh_cfg);
    let outcome3 = mgr_refresh
        .download_track_by_id("88888", &out_dir, None)
        .await
        .unwrap();
    assert!(!outcome3.skipped);
    assert_eq!(cdn_calls.load(Ordering::SeqCst), 2);

    let _ = fs::remove_dir_all(&out_dir);
}

#[tokio::test]
async fn downloader_rejects_free_account_and_honors_cancellation() {
    let base = spawn_mock_server(|req| {
        if req.target.contains("method=deezer.getUserData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok-free",
                    "USER": {
                        "USER_ID": 22,
                        "BLOG_NAME": "FreeUser",
                        "OPTIONS": {
                            "license_token": "lic",
                            "web_hq": false,
                            "web_lossless": false
                        }
                    }
                }
            }));
        }
        MockResponse::status(404, "Not Found", Vec::new())
    })
    .await;

    let client = Arc::new(DeezerClient::with_endpoints("arl", endpoints_for(&base)).unwrap());
    client.login().await.unwrap();
    assert!(!client.account().premium);

    let mgr = DownloadManager::new(client.clone(), DownloadConfig::default());
    let out_dir = temp_dir("free_gate");
    let err = mgr
        .download_track_by_id("123", &out_dir, None)
        .await
        .unwrap_err();
    assert!(err.is_premium_required());

    // Pre-cancelled token aborts `download_stream_to_file` immediately.
    let tok = CancellationToken::new();
    tok.cancel();
    let plan = StreamPlan {
        cdn_url: format!("{base}/never"),
        track_id: "1".into(),
        requested_track_id: "1".into(),
        format: MediaFormat::Mp3_320,
        gain_db: 0.0,
        encrypted: false,
        preview: false,
        substituted: false,
        file_sizes: FileSizes::default(),
    };
    let part = out_dir.join("cancel.part");
    let err = download_stream_to_file(client.http_client(), &plan, &part, &tok, None, None)
        .await
        .unwrap_err();
    assert!(err.is_cancelled());

    let _ = fs::remove_dir_all(&out_dir);
}

#[tokio::test]
async fn downloader_cdn_403_refresh_and_search_partial_tolerance() {
    let base_holder = Arc::new(tokio::sync::RwLock::new(String::new()));
    let base_srv = base_holder.clone();
    let payload = b"fresh-unencrypted-stream-payload".to_vec();
    let payload_srv = payload.clone();

    let base = spawn_mock_server(move |req| {
        let _ = base_srv.try_read();
        match req.target.as_str() {
            "/cdn/expired" => MockResponse::status(403, "Forbidden", Vec::new()),
            "/cdn/fresh" => MockResponse::status(200, "OK", payload_srv.clone()),
            t if t.starts_with("/rest/search?q=") => MockResponse::json(json!({
                "data": [{
                    "id": 123,
                    "title": "Daft Track",
                    "duration": 200,
                    "artist": { "id": 27, "name": "Daft Punk" },
                    "album": { "id": 1, "title": "Discovery" }
                }]
            })),
            // Simulate albums/artists/playlists failing while tracks succeeds -> search still returns tracks!
            t if t.starts_with("/rest/search/") => MockResponse::status(500, "Internal Server Error", Vec::new()),
            _ => MockResponse::status(404, "Not Found", Vec::new()),
        }
    })
    .await;

    *base_holder.write().await = base.clone();

    let client = DeezerClient::with_endpoints("arl", endpoints_for(&base)).unwrap();

    // Search tolerates 3 failing categories when 1 succeeds.
    let sr = client.search("daft").await.expect("partial search ok");
    assert_eq!(sr.tracks.len(), 1);
    assert_eq!(sr.tracks[0].name, "Daft Track");

    // 403 triggers refresh callback and downloads from fresh URL.
    let out_dir = temp_dir("cdn_403");
    let dest = out_dir.join("refreshed.mp3");
    let expired_plan = StreamPlan {
        cdn_url: format!("{base}/cdn/expired"),
        track_id: "7".into(),
        requested_track_id: "7".into(),
        format: MediaFormat::Mp3_320,
        gain_db: 0.0,
        encrypted: false,
        preview: false,
        substituted: false,
        file_sizes: FileSizes::default(),
    };
    let fresh_url = format!("{base}/cdn/fresh");
    let refresh_fn: deezer_core::downloader::PlanRefreshFn = Box::new(move || {
        let u = fresh_url.clone();
        Box::pin(async move {
            Ok(StreamPlan {
                cdn_url: u,
                track_id: "7".into(),
                requested_track_id: "7".into(),
                format: MediaFormat::Mp3_320,
                gain_db: 0.0,
                encrypted: false,
                preview: false,
                substituted: false,
                file_sizes: FileSizes::default(),
            })
        })
    });

    let tok = CancellationToken::new();
    let written = download_stream_to_file(
        client.http_client(),
        &expired_plan,
        &dest,
        &tok,
        Some(refresh_fn),
        None,
    )
    .await
    .expect("403 refresh succeeded");
    assert_eq!(written as usize, payload.len());
    assert_eq!(fs::read(&dest).unwrap(), payload);

    let _ = fs::remove_dir_all(&out_dir);
}

#[tokio::test]
async fn guest_prepare_stream_returns_preview_when_allowed() {
    let base = spawn_mock_server(|req| {
        if req.target.starts_with("/rest/track/42") {
            MockResponse::json(json!({
                "id": 42,
                "preview": "http://127.0.0.1:9/preview/42.mp3"
            }))
        } else {
            MockResponse {
                status: 404,
                reason: "Not Found",
                headers: vec![],
                declared_content_length: None,
                body: vec![],
            }
        }
    })
    .await;
    let client = DeezerClient::with_endpoints("", endpoints_for(&base)).unwrap();
    assert!(!client.is_logged_in());

    let preview_plan = client
        .prepare_stream(
            "42",
            &PrepareStreamOptions {
                allow_preview_fallback: true,
                ..Default::default()
            },
        )
        .await
        .expect("guest preview plan should resolve");
    assert!(preview_plan.preview);
    assert!(!preview_plan.encrypted);
    assert!(preview_plan.cdn_url.ends_with("/preview/42.mp3"));

    let strict_err = client
        .prepare_stream(
            "42",
            &PrepareStreamOptions {
                allow_preview_fallback: false,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(strict_err, DeezerError::NotLoggedIn));
}

#[tokio::test]
async fn favorite_artists_fetches_gw_falls_back_to_rest_and_toggles_favorite() {
    use std::sync::Mutex;

    let gw_return_empty = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let recorded_gw = Arc::new(Mutex::new(Vec::<(String, String)>::new()));

    let empty_flag = gw_return_empty.clone();
    let rec = recorded_gw.clone();

    let base = spawn_mock_server(move |req| {
        let body_str = String::from_utf8_lossy(&req.body).to_string();

        if req.target.contains("method=deezer.getUserData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok-art",
                    "USER": {
                        "USER_ID": 77,
                        "BLOG_NAME": "Listener",
                        "OPTIONS": {
                            "license_token": "lic-art",
                            "web_hq": true
                        }
                    }
                }
            }));
        }

        if req.target.contains("method=deezer.pageProfile") {
            rec.lock()
                .unwrap()
                .push(("deezer.pageProfile".into(), body_str));
            if empty_flag.load(Ordering::SeqCst) {
                return MockResponse::json(json!({
                    "error": {},
                    "results": { "TAB": { "artists": { "data": [] } } }
                }));
            }
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "TAB": {
                        "artists": {
                            "data": [
                                {
                                    "ART_ID": "27",
                                    "ART_NAME": "Daft Punk",
                                    "ART_PICTURE": "pic_daft",
                                    "NB_FAN": "4500000"
                                },
                                {
                                    "ART_ID": "27",
                                    "ART_NAME": "Daft Punk",
                                    "ART_PICTURE": "pic_daft",
                                    "NB_FAN": "4500000"
                                },
                                {
                                    "ART_ID": "29",
                                    "ART_NAME": "Justice",
                                    "ART_PICTURE": "pic_justice",
                                    "NB_FAN": "1200000"
                                }
                            ]
                        }
                    }
                }
            }));
        }

        if req.target.starts_with("/rest/user/77/artists") {
            return MockResponse::json(json!({
                "data": [
                    {
                        "id": 31,
                        "name": "Phoenix",
                        "picture_medium": "http://127.0.0.1/rest/phoenix.jpg",
                        "nb_fan": 900000
                    }
                ]
            }));
        }

        if req.target.contains("method=artist.addFavorite") {
            rec.lock()
                .unwrap()
                .push(("artist.addFavorite".into(), body_str));
            return MockResponse::json(json!({ "error": {}, "results": true }));
        }

        if req.target.contains("method=artist.deleteFavorite") {
            rec.lock()
                .unwrap()
                .push(("artist.deleteFavorite".into(), body_str));
            return MockResponse::json(json!({ "error": {}, "results": true }));
        }

        MockResponse::json(json!({ "error": {} }))
    })
    .await;

    let client = DeezerClient::with_endpoints("valid-arl", endpoints_for(&base)).unwrap();
    client.login().await.expect("login ok");

    // 1. Primary GW deezer.pageProfile tab="artists" parses & deduplicates.
    let gw_artists = client.favorite_artists().await.expect("gw favorite artists");
    assert_eq!(gw_artists.len(), 2);
    assert_eq!(gw_artists[0].id, "27");
    assert_eq!(gw_artists[0].name, "Daft Punk");
    assert_eq!(gw_artists[0].nb_fans, 4_500_000);
    assert!(gw_artists[0].artwork_url.contains("/images/artist/pic_daft/"));
    assert_eq!(gw_artists[1].id, "29");

    // 2. Fallback to REST /user/{uid}/artists when GW returns empty.
    gw_return_empty.store(true, Ordering::SeqCst);
    let rest_artists = client
        .favorite_artists()
        .await
        .expect("rest fallback favorite artists");
    assert_eq!(rest_artists.len(), 1);
    assert_eq!(rest_artists[0].id, "31");
    assert_eq!(rest_artists[0].name, "Phoenix");
    assert_eq!(
        rest_artists[0].artwork_url,
        "http://127.0.0.1/rest/phoenix.jpg"
    );

    // 3. Add and remove favorite artist GW mutations.
    client
        .add_favorite_artist("999")
        .await
        .expect("add_favorite_artist");
    client
        .remove_favorite_artist("999")
        .await
        .expect("remove_favorite_artist");

    let calls = recorded_gw.lock().unwrap();
    assert!(calls.iter().any(|(m, b)| m == "artist.addFavorite" && b.contains("\"ART_ID\":\"999\"")));
    assert!(
        calls
            .iter()
            .any(|(m, b)| m == "artist.deleteFavorite" && b.contains("\"ART_ID\":\"999\""))
    );
}

#[tokio::test]
async fn playlist_and_favorites_parse_added_at_timestamps() {
    let base = spawn_mock_server(|req| {
        if req.target.contains("method=deezer.getUserData") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "checkForm": "tok-add",
                    "USER": {
                        "USER_ID": 77,
                        "BLOG_NAME": "Listener",
                        "OPTIONS": {
                            "license_token": "lic-add",
                            "web_hq": true
                        }
                    }
                }
            }));
        }
        if req.target.contains("method=playlist.getSongs") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "data": [
                        {
                            "SNG_ID": "101",
                            "SNG_TITLE": "From DateAdd Int",
                            "DURATION": "180",
                            "DATE_ADD": 1765584000
                        },
                        {
                            "SNG_ID": "102",
                            "SNG_TITLE": "From TimeAdd",
                            "DURATION": "200",
                            "DATE_ADD": 0,
                            "TIME_ADD": "1765497600"
                        },
                        {
                            "SNG_ID": "103",
                            "SNG_TITLE": "From TsAdd",
                            "DURATION": "210",
                            "TS_ADD": 1765411200000_i64
                        },
                        {
                            "SNG_ID": "104",
                            "SNG_TITLE": "Invalid Date",
                            "DURATION": "150",
                            "DATE_ADD": "0000-00-00 00:00:00"
                        }
                    ]
                }
            }));
        }
        if req.target.contains("method=favorite_song.getList") {
            return MockResponse::json(json!({
                "error": {},
                "results": {
                    "data": [
                        {
                            "SNG_ID": "201",
                            "SNG_TITLE": "Fav ISO DateTime",
                            "DURATION": "190",
                            "DATE_FAVORITE": "2026-12-13 14:30:00"
                        },
                        {
                            "SNG_ID": "202",
                            "SNG_TITLE": "Fav Zero",
                            "DURATION": "195",
                            "DATE_ADD": 0
                        }
                    ]
                }
            }));
        }
        MockResponse::json(json!({ "error": {} }))
    })
    .await;

    let client = DeezerClient::with_endpoints("valid-arl", endpoints_for(&base)).unwrap();
    client.login().await.expect("login ok");

    let pl_tracks = client.playlist_tracks("999").await.expect("playlist tracks");
    assert_eq!(pl_tracks.len(), 4);
    assert_eq!(pl_tracks[0].added_at, Some(1_765_584_000));
    assert_eq!(pl_tracks[1].added_at, Some(1_765_497_600));
    assert_eq!(pl_tracks[2].added_at, Some(1_765_411_200));
    assert_eq!(pl_tracks[3].added_at, None);

    let fav_tracks = client.favorites().await.expect("favorites");
    assert_eq!(fav_tracks.len(), 2);
    assert_eq!(fav_tracks[0].added_at, Some(1_797_172_200));
    assert_eq!(fav_tracks[1].added_at, None);

    // Also test direct REST track parsing returning `time_add`.
    let base2 = spawn_mock_server(|req| {
        if req.target.starts_with("/rest/search") {
            return MockResponse::json(json!({
                "data": [
                    {
                        "id": 301,
                        "title": "REST TimeAdd",
                        "duration": 185,
                        "time_add": 1765584000,
                        "artist": { "id": 1, "name": "Art" },
                        "album": { "id": 2, "title": "Alb" }
                    }
                ]
            }));
        }
        MockResponse::json(json!({ "error": {} }))
    })
    .await;
    let client2 = DeezerClient::with_endpoints("", endpoints_for(&base2)).unwrap();
    let res = client2.search("test").await.expect("rest track parse").tracks;
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].added_at, Some(1_765_584_000));
}
