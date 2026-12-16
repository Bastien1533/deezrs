//! Integration tests for `deezer-connect`: UDP LAN discovery, all 4 auth modes,
//! fail-closed guard, CSRF & Host DNS-rebinding guards, 6-digit pairing w/ lockout,
//! SSE `/events` delivery, and full `RemoteClient` <-> `ControlServer` round-trips.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deezer_connect::discovery::{PROBE_MAGIC, REPLY_MAGIC, ips_changed};
use deezer_connect::{
    AdvertiseInfo, ConnectAccount, ConnectError, ConnectHost, ControlCommands, ControlConfig,
    ControlEvent, ControlServer, ControlState, ControlTrack, EqBridge, EqState, HostConfig,
    RemoteClient, Responder, discover_on_port, is_lan_ip,
};
use serde_json::{Value, json};
use tokio::net::UdpSocket;
use tokio::sync::watch;

fn test_account(uid: &str, name: &str) -> Arc<Mutex<ConnectAccount>> {
    Arc::new(Mutex::new(ConnectAccount {
        user_id: uid.to_string(),
        name: name.to_string(),
        offer: "Deezer HiFi".to_string(),
    }))
}

#[test]
fn is_lan_ip_rejects_public_and_accepts_private_loopback_link_local() {
    assert!(is_lan_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    assert!(is_lan_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 4))));
    assert!(is_lan_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9))));
    assert!(is_lan_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1))));
    assert!(is_lan_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1))));
    assert!(!is_lan_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    assert!(!is_lan_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));

    assert!(!ips_changed(
        &["127.0.0.1".into(), "192.168.1.5".into()],
        &["192.168.1.5".into(), "127.0.0.1".into()]
    ));
    assert!(ips_changed(
        &["127.0.0.1".into()],
        &["127.0.0.1".into(), "192.168.1.5".into()]
    ));
}

#[tokio::test]
async fn udp_discovery_advertise_discover_self_filter_and_probe_validation() {
    let r1 = Responder::advertise_on_port(
        Arc::new(|| AdvertiseInfo {
            name: "Self Instance".into(),
            client: "deezrs".into(),
            version: "0.1.0".into(),
        }),
        17001,
        0,
    )
    .await
    .expect("bind r1");

    let disc_port = r1.discovery_port();

    let r2 = Responder::advertise_on_port(
        Arc::new(|| AdvertiseInfo {
            name: "Peer Instance".into(),
            client: "tui".into(),
            version: "3.0.0".into(),
        }),
        17002,
        disc_port,
    )
    .await
    .expect("r2 share SO_REUSEPORT");

    // Async socket check: non-probe ignored, valid probe answered with REPLY_MAGIC.
    let probe_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    probe_sock
        .send_to(b"not-a-probe", ("127.0.0.1", disc_port))
        .await
        .unwrap();
    let mut buf = [0u8; 512];
    assert!(
        tokio::time::timeout(Duration::from_millis(120), probe_sock.recv_from(&mut buf))
            .await
            .is_err()
    );

    probe_sock
        .send_to(PROBE_MAGIC.as_bytes(), ("127.0.0.1", disc_port))
        .await
        .unwrap();
    let (n, _) = tokio::time::timeout(Duration::from_secs(1), probe_sock.recv_from(&mut buf))
        .await
        .expect("probe timeout")
        .expect("probe reply");
    let v: Value = serde_json::from_slice(&buf[..n]).unwrap();
    assert_eq!(v["magic"], REPLY_MAGIC);

    // Self-port 17001 is filtered out; peer or loopback discovery via static peer works.
    let found_self_filtered = discover_on_port(
        Duration::from_millis(350),
        17001,
        disc_port,
        &["127.0.0.1".into()],
    )
    .await
    .expect("discover");
    assert!(
        found_self_filtered.iter().all(|d| !d.addr.ends_with(":17001")),
        "self_port 17001 must be filtered out: {found_self_filtered:?}"
    );

    // Probing without filtering finds a responder when static peer hits 127.0.0.1.
    let found_any = discover_on_port(
        Duration::from_millis(350),
        0,
        disc_port,
        &["127.0.0.1".into()],
    )
    .await
    .expect("discover all");
    assert!(!found_any.is_empty(), "expected at least one responder on static loopback");

    r2.close();
    r1.close();
}

#[tokio::test]
async fn server_refuses_unauthenticated_off_loopback() {
    let srv = ControlServer::new(
        ControlConfig {
            addr: "0.0.0.0:0".into(),
            token: String::new(),
            same_account_only: false,
            web_remote: false,
        },
        Arc::new(ControlState::default),
        None,
        ControlCommands::default(),
        None,
    );
    let err = srv.start().await.expect_err("must fail closed off loopback");
    assert!(matches!(err, ConnectError::InvalidConfig(_)));
}

#[tokio::test]
async fn auth_modes_csrf_origin_and_host_rebinding_guards() {
    // 1. Token auth
    let tok_srv = ControlServer::new(
        ControlConfig {
            addr: "127.0.0.1:0".into(),
            token: "secret-tok-123".into(),
            same_account_only: false,
            web_remote: false,
        },
        Arc::new(ControlState::default),
        Some(Arc::new(|| ConnectAccount {
            user_id: "uid-hidden".into(),
            name: "Alice".into(),
            offer: "HiFi".into(),
        })),
        ControlCommands {
            play_pause: Some(Arc::new(|| {})),
            ..Default::default()
        },
        None,
    );
    tok_srv.set_client_info("deezrs", "Mac Studio");
    tok_srv.set_version("0.1.0");
    tok_srv.start().await.unwrap();
    let base = format!("http://{}", tok_srv.addr());

    // /whoami is unauthenticated and omits user_id.
    let no_auth = RemoteClient::new(tok_srv.addr(), "", "");
    let who = no_auth.whoami().await.expect("whoami unauth");
    assert_eq!(who.auth, "token");
    assert_eq!(who.name, "Alice");
    assert_eq!(who.device, "Mac Studio");
    let raw_whoami = reqwest::get(format!("{base}/whoami"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!raw_whoami.contains("uid-hidden"));

    // Wrong token -> 401; valid token -> 200.
    let bad = RemoteClient::new(tok_srv.addr(), "wrong", "");
    assert!(matches!(
        bad.status().await,
        Err(ConnectError::ServerStatus { status: 401, .. })
    ));
    let good = RemoteClient::new(tok_srv.addr(), "secret-tok-123", "");
    assert_eq!(good.status().await.unwrap().state, "stopped");

    // CSRF Origin guard rejects cross-origin POST -> 403.
    let http = reqwest::Client::new();
    let csrf = http
        .post(format!("{base}/playpause"))
        .header("X-OpenDeezer-Token", "secret-tok-123")
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(csrf.status().as_u16(), 403);

    // DNS rebinding Host guard rejects untrusted Host header -> 403.
    let rebind = http
        .get(format!("{base}/whoami"))
        .header("Host", "attacker.example:7654")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status().as_u16(), 403);

    tok_srv.close().await;

    // 2. Account auth
    let acc_srv = ControlServer::new(
        ControlConfig {
            addr: "127.0.0.1:0".into(),
            token: String::new(),
            same_account_only: true,
            web_remote: false,
        },
        Arc::new(ControlState::default),
        Some(Arc::new(|| ConnectAccount {
            user_id: "acct-42".into(),
            name: "Bob".into(),
            offer: String::new(),
        })),
        ControlCommands::default(),
        None,
    );
    acc_srv.start().await.unwrap();
    let bad_acct = RemoteClient::new(acc_srv.addr(), "", "acct-other");
    assert!(matches!(
        bad_acct.status().await,
        Err(ConnectError::ServerStatus { status: 401, .. })
    ));
    let ok_acct = RemoteClient::new(acc_srv.addr(), "", "acct-42");
    assert_eq!(ok_acct.whoami().await.unwrap().auth, "account");
    assert_eq!(ok_acct.status().await.unwrap().state, "stopped");
    acc_srv.close().await;

    // 3. None (loopback-only open mode)
    let open_srv = ControlServer::new(
        ControlConfig {
            addr: "127.0.0.1:0".into(),
            ..Default::default()
        },
        Arc::new(ControlState::default),
        None,
        ControlCommands::default(),
        None,
    );
    open_srv.start().await.unwrap();
    let open_client = RemoteClient::new(open_srv.addr(), "", "");
    assert_eq!(open_client.whoami().await.unwrap().auth, "none");
    assert_eq!(open_client.status().await.unwrap().state, "stopped");
    open_srv.close().await;
}

#[tokio::test]
async fn pairing_single_use_lockout_session_auth_revocation_and_account_switch() {
    let acc = test_account("uid-1", "User 1");
    let acc_p = acc.clone();
    let srv = ControlServer::new(
        ControlConfig {
            addr: "127.0.0.1:0".into(),
            token: String::new(),
            same_account_only: false,
            web_remote: true,
        },
        Arc::new(ControlState::default),
        Some(Arc::new(move || acc_p.lock().unwrap().clone())),
        ControlCommands {
            play_pause: Some(Arc::new(|| {})),
            ..Default::default()
        },
        None,
    );
    srv.start().await.unwrap();
    let base = format!("http://{}", srv.addr());

    // Unpaired client rejected in session mode.
    let client0 = RemoteClient::new(srv.addr(), "", "");
    assert_eq!(client0.whoami().await.unwrap().auth, "session");
    assert!(matches!(
        client0.status().await,
        Err(ConnectError::ServerStatus { status: 401, .. })
    ));

    // Wrong code 5 times -> locked out with 429 on 6th attempt.
    let _code1 = srv.enable_pairing();
    let mut guesser = RemoteClient::new(srv.addr(), "", "");
    for _ in 0..5 {
        let err = guesser.pair("000000").await.unwrap_err();
        assert!(matches!(err, ConnectError::ServerStatus { status: 401, .. }));
    }
    let locked = guesser.pair("000000").await.unwrap_err();
    assert!(matches!(
        locked,
        ConnectError::ServerStatus { status: 429, .. }
    ));

    // Re-enabling pairing resets lockout and issues a valid 6-digit single-use code.
    let code2 = srv.enable_pairing();
    assert_eq!(code2.len(), 6);
    let mut paired = RemoteClient::new(srv.addr(), "", "");
    let pair_resp = paired.pair(&code2).await.expect("pair succeeded");
    assert!(!pair_resp.token.is_empty());
    assert!(!srv.pairing_active());

    // Reusing the single-use code must fail (404 pairing not active).
    let reuse_err = guesser.pair(&code2).await.unwrap_err();
    assert!(matches!(
        reuse_err,
        ConnectError::ServerStatus { status: 404, .. }
    ));

    // Paired session succeeds AND allows Origin header (same SPA localStorage proof).
    assert_eq!(paired.status().await.unwrap().state, "stopped");
    let http = reqwest::Client::new();
    let spa_post = http
        .post(format!("{base}/playpause"))
        .header("X-OpenDeezer-Session", &pair_resp.token)
        .header("Origin", &base)
        .send()
        .await
        .unwrap();
    assert_eq!(spa_post.status().as_u16(), 200);

    // EventSource query ?session=... fallback works on GET /events.
    let es_resp = http
        .get(format!("{base}/events?session={}", pair_resp.token))
        .send()
        .await
        .unwrap();
    assert_eq!(es_resp.status().as_u16(), 200);
    drop(es_resp);

    // Per-device revocation via session id immediately invalidates session.
    srv.revoke_session(&pair_resp.id);
    assert!(matches!(
        paired.status().await,
        Err(ConnectError::ServerStatus { status: 401, .. })
    ));

    // Account switch revokes all sessions.
    let code3 = srv.enable_pairing();
    paired.pair(&code3).await.unwrap();
    assert!(paired.status().await.is_ok());
    acc.lock().unwrap().user_id = "uid-2".into();
    assert!(matches!(
        paired.status().await,
        Err(ConnectError::ServerStatus { status: 401, .. })
    ));

    srv.close().await;
}

#[tokio::test]
async fn sse_events_delivers_initial_state_updates_and_finished_edge() {
    let st = Arc::new(Mutex::new(ControlState {
        state: "playing".into(),
        track: Some(ControlTrack {
            id: "101".into(),
            title: "Veridis Quo".into(),
            artist: "Daft Punk".into(),
            duration_ms: 345_000,
            ..Default::default()
        }),
        ..Default::default()
    }));
    let st_p = st.clone();

    let srv = ControlServer::new(
        ControlConfig {
            addr: "127.0.0.1:0".into(),
            ..Default::default()
        },
        Arc::new(move || st_p.lock().unwrap().clone()),
        None,
        ControlCommands::default(),
        None,
    );
    srv.start().await.unwrap();

    let client = RemoteClient::new(srv.addr(), "", "");
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let mut rx = client.events(cancel_rx).await.expect("connect sse");

    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .expect("initial state");
    match ev1 {
        ControlEvent::State(s) => {
            assert_eq!(s.state, "playing");
            assert_eq!(s.track.as_ref().unwrap().id, "101");
        }
        other => panic!("expected initial state, got {other:?}"),
    }

    // Trigger natural track finish edge + state change to paused.
    srv.notify_finished("101");
    st.lock().unwrap().state = "paused".into();
    srv.notify_state_changed();

    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .expect("finished event");
    assert!(matches!(
        ev2,
        ControlEvent::Finished(ref f) if f.track_id == "101"
    ));

    let ev3 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .expect("paused state event");
    assert!(matches!(ev3, ControlEvent::State(ref s) if s.state == "paused"));

    let _ = cancel_tx.send(true);
    srv.close().await;
}

#[tokio::test]
async fn remote_client_and_connect_host_command_round_trips() {
    let st = Arc::new(Mutex::new(ControlState {
        state: "stopped".into(),
        volume: 0.5,
        repeat: "off".into(),
        shuffle: false,
        ..Default::default()
    }));
    let eq_st = Arc::new(Mutex::new(EqState {
        enabled: false,
        mono: false,
        preamp_db: 0.0,
        gains_db: vec![0.0; 10],
        preset: "flat".into(),
        bands: vec![31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0],
        presets: vec!["flat".into(), "rock".into()],
    }));
    let counters = Arc::new(AtomicUsize::new(0));
    let shuffled = Arc::new(AtomicBool::new(false));

    let st_play = st.clone();
    let st_next = st.clone();
    let st_prev = st.clone();
    let st_stop = st.clone();
    let st_restart = st.clone();
    let st_rep = st.clone();
    let st_shuf = st.clone();
    let st_seek = st.clone();
    let st_vol = st.clone();
    let st_sleep = st.clone();
    let st_unsleep = st.clone();
    let st_qset = st.clone();
    let st_qadd = st.clone();
    let st_qjump = st.clone();
    let st_qrm = st.clone();
    let st_qmv = st.clone();
    let st_pt = st.clone();
    let st_pp = st.clone();
    let st_pa = st.clone();
    let st_pmt = st.clone();
    let st_pma = st.clone();
    let c_ref = counters.clone();
    let shuf_flag = shuffled.clone();

    let cmds = ControlCommands {
        play_pause: Some(Arc::new(move || {
            c_ref.fetch_add(1, Ordering::SeqCst);
            st_play.lock().unwrap().state = "playing".into();
        })),
        next: Some(Arc::new(move || {
            st_next.lock().unwrap().position_ms = 100;
        })),
        prev: Some(Arc::new(move || {
            st_prev.lock().unwrap().position_ms = 200;
        })),
        stop: Some(Arc::new(move || {
            st_stop.lock().unwrap().state = "stopped".into();
        })),
        restart: Some(Arc::new(move || {
            st_restart.lock().unwrap().position_ms = 0;
        })),
        set_repeat: Some(Arc::new(move |m| {
            st_rep.lock().unwrap().repeat = m.to_string();
        })),
        set_shuffle: Some(Arc::new(move |on| {
            shuf_flag.store(on, Ordering::SeqCst);
            st_shuf.lock().unwrap().shuffle = on;
        })),
        seek: Some(Arc::new(move |ms| {
            st_seek.lock().unwrap().position_ms = ms;
        })),
        set_volume: Some(Arc::new(move |v| {
            st_vol.lock().unwrap().volume = v;
        })),
        set_sleep_timer: Some(Arc::new(move |min, eot| {
            let mut g = st_sleep.lock().unwrap();
            g.sleep_active = true;
            g.sleep_end_of_track = eot;
            g.sleep_remaining_ms = i64::from(min) * 60_000;
        })),
        cancel_sleep_timer: Some(Arc::new(move || {
            let mut g = st_unsleep.lock().unwrap();
            g.sleep_active = false;
            g.sleep_remaining_ms = 0;
        })),
        play_track: Some(Arc::new(move |id| {
            st_pt.lock().unwrap().format = format!("track:{id}");
        })),
        play_playlist: Some(Arc::new(move |id| {
            st_pp.lock().unwrap().format = format!("pl:{id}");
        })),
        play_album: Some(Arc::new(move |id| {
            st_pa.lock().unwrap().format = format!("alb:{id}");
            Ok(())
        })),
        play_mix_track: Some(Arc::new(move |id| {
            st_pmt.lock().unwrap().format = format!("mixt:{id}");
            Ok(())
        })),
        play_mix_artist: Some(Arc::new(move |id| {
            st_pma.lock().unwrap().format = format!("mixa:{id}");
            Ok(())
        })),
        queue_add: Some(Arc::new(move |id, _| {
            st_qadd.lock().unwrap().queue.push(ControlTrack {
                id: id.to_string(),
                title: "Added".into(),
                ..Default::default()
            });
            Ok(())
        })),
        set_queue: Some(Arc::new(move |tracks_json, _| {
            let v: Vec<ControlTrack> = serde_json::from_str(tracks_json).unwrap();
            st_qset.lock().unwrap().queue = v;
            Ok(())
        })),
        queue_jump: Some(Arc::new(move |idx| {
            st_qjump.lock().unwrap().position_ms = idx as i64;
            Ok(())
        })),
        queue_remove: Some(Arc::new(move |idx| {
            let mut g = st_qrm.lock().unwrap();
            if idx < g.queue.len() {
                g.queue.remove(idx);
            }
            Ok(())
        })),
        queue_move: Some(Arc::new(move |from, to| {
            let mut g = st_qmv.lock().unwrap();
            if from < g.queue.len() && to < g.queue.len() {
                let item = g.queue.remove(from);
                g.queue.insert(to, item);
            }
            Ok(())
        })),
        history_recent: Some(Arc::new(|n| Ok(json!([{"id": "h1", "limit": n}])))),
        ..Default::default()
    };

    let eq_get = eq_st.clone();
    let eq_en = eq_st.clone();
    let eq_mono = eq_st.clone();
    let eq_pre = eq_st.clone();
    let eq_pres = eq_st.clone();
    let eq_band = eq_st.clone();
    let eq = EqBridge {
        state: Some(Arc::new(move || eq_get.lock().unwrap().clone())),
        set_enabled: Some(Arc::new(move |on| eq_en.lock().unwrap().enabled = on)),
        set_mono: Some(Arc::new(move |on| eq_mono.lock().unwrap().mono = on)),
        set_preamp: Some(Arc::new(move |db| eq_pre.lock().unwrap().preamp_db = db)),
        set_preset: Some(Arc::new(move |name| {
            eq_pres.lock().unwrap().preset = name.to_string();
            Ok(())
        })),
        set_band: Some(Arc::new(move |b, db| {
            eq_band.lock().unwrap().gains_db[b] = db;
            Ok(())
        })),
    };

    let st_read = st.clone();
    let mut host = ConnectHost::new(
        HostConfig {
            control: ControlConfig {
                addr: "127.0.0.1:0".into(),
                ..Default::default()
            },
            name: "Living Room".into(),
            client: "deezrs".into(),
            device: "Living Room".into(),
            version: "0.1.0".into(),
        },
        Arc::new(move || st_read.lock().unwrap().clone()),
        None,
        cmds,
        Some(eq),
        None,
    );
    host.start_with_discovery_port(0).await.expect("start host");

    let rc = RemoteClient::new(host.addr(), "", "");
    let who = rc.whoami().await.unwrap();
    assert!(who.commands.contains(&"playPause".to_string()));
    assert!(who.commands.contains(&"eq".to_string()));
    assert!(who.commands.contains(&"finished".to_string()));

    assert_eq!(rc.play_pause().await.unwrap().state, "playing");
    assert_eq!(rc.next().await.unwrap().position_ms, 100);
    assert_eq!(rc.prev().await.unwrap().position_ms, 200);
    assert_eq!(rc.restart().await.unwrap().position_ms, 0);
    assert_eq!(rc.seek_ms(12345).await.unwrap().position_ms, 12345);
    assert!((rc.set_volume(0.35).await.unwrap().volume - 0.35).abs() < 1e-6);
    assert_eq!(rc.set_repeat("one").await.unwrap().repeat, "one");
    assert!(rc.set_shuffle(true).await.unwrap().shuffle);
    assert!(shuffled.load(Ordering::SeqCst));

    let slp = rc.set_sleep_timer(15, false).await.unwrap();
    assert!(slp.sleep_active);
    assert_eq!(slp.sleep_remaining_ms, 900_000);
    assert!(!rc.cancel_sleep_timer().await.unwrap().sleep_active);

    assert_eq!(rc.play_track("11").await.unwrap().format, "track:11");
    assert_eq!(rc.play_playlist("22").await.unwrap().format, "pl:22");
    assert_eq!(rc.play_album("33").await.unwrap().format, "alb:33");
    assert_eq!(rc.play_mix_track("44").await.unwrap().format, "mixt:44");
    assert_eq!(rc.play_mix_artist("55").await.unwrap().format, "mixa:55");

    let q_res = rc
        .set_queue(
            json!([
                {"id": "1", "title": "A", "artist": "X", "album": "Y", "explicit": false, "durationMs": 1000},
                {"id": "2", "title": "B", "artist": "X", "album": "Y", "explicit": false, "durationMs": 1000}
            ]),
            0,
        )
        .await
        .unwrap();
    assert_eq!(q_res.queue.len(), 2);
    assert_eq!(rc.queue_add("3", false).await.unwrap().queue.len(), 3);
    assert_eq!(rc.queue_move(0, 2).await.unwrap().queue[2].id, "1");
    assert_eq!(rc.queue_jump(1).await.unwrap().position_ms, 1);
    assert_eq!(rc.queue_remove(0).await.unwrap().queue.len(), 2);

    let eq1 = rc
        .set_eq(&[("on", "1"), ("mono", "1"), ("preset", "rock"), ("band", "2"), ("db", "4.5"), ("preamp", "-1.5")])
        .await
        .unwrap();
    assert!(eq1.enabled);
    assert!(eq1.mono);
    assert_eq!(eq1.preset, "rock");
    assert!((eq1.gains_db[2] - 4.5).abs() < 1e-6);
    assert!((eq1.preamp_db + 1.5).abs() < 1e-6);
    assert_eq!(rc.eq().await.unwrap(), eq1);

    let hist = rc.history_recent(Some(10)).await.unwrap();
    assert_eq!(hist[0]["limit"], 10);

    // Search/playlists return 503 Service Unavailable cleanly when DeezerClient is None.
    assert!(matches!(
        rc.search("daft").await,
        Err(ConnectError::ServerStatus { status: 503, .. })
    ));
    assert!(matches!(
        rc.playlists().await,
        Err(ConnectError::ServerStatus { status: 503, .. })
    ));

    assert_eq!(rc.stop().await.unwrap().state, "stopped");
    host.close().await;
}
