//! Axum HTTP/JSON + SSE ControlServer wire-compatible with Go
//! `OpenDeezer/internal/control`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use deezer_core::client::DeezerClient;
use rand::Rng;
use serde::Serialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;

use crate::error::{ConnectError, Result};
use crate::protocol::{
    ConnectAccount, ControlState, ControlTrack, EqState, FinishedEvent, PairRequest, PairResponse,
    Whoami,
};

const MAX_SLEEP_MINUTES: u32 = 24 * 60;
const DEFAULT_HISTORY_RECENT: usize = 50;
const MAX_HISTORY_RECENT: usize = 500;
const MAX_QUEUE_SET_BYTES: usize = 8 << 20;
const EVENT_FALLBACK_INTERVAL: Duration = Duration::from_secs(1);
const EVENT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
const FINISHED_SUBSCRIBER_BUFFER: usize = 16;

const PAIR_SOURCE_ATTEMPT_LIMIT: u32 = 5;
const PAIR_SOURCE_LOCKOUT: Duration = Duration::from_secs(15 * 60);
const PAIR_GLOBAL_ATTEMPT_LIMIT: u32 = 100;
const PAIR_GLOBAL_WINDOW: Duration = Duration::from_secs(60);
const PAIR_GLOBAL_LOCKOUT: Duration = Duration::from_secs(60);
const PAIR_CODE_TTL: Duration = Duration::from_secs(5 * 60);
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);

pub type StatusProvider = Arc<dyn Fn() -> ControlState + Send + Sync>;
pub type AccountProvider = Arc<dyn Fn() -> ConnectAccount + Send + Sync>;
pub type VoidCb = Arc<dyn Fn() + Send + Sync>;
pub type StrCb = Arc<dyn Fn(&str) + Send + Sync>;
pub type BoolCb = Arc<dyn Fn(bool) + Send + Sync>;
pub type I64Cb = Arc<dyn Fn(i64) + Send + Sync>;
pub type F64Cb = Arc<dyn Fn(f64) + Send + Sync>;
pub type StrErrCb = Arc<dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync>;
pub type QueueAddCb = Arc<dyn Fn(&str, bool) -> std::result::Result<(), String> + Send + Sync>;
pub type SetQueueCb = Arc<dyn Fn(&str, i64) -> std::result::Result<(), String> + Send + Sync>;
pub type UsizeErrCb = Arc<dyn Fn(usize) -> std::result::Result<(), String> + Send + Sync>;
pub type MoveErrCb = Arc<dyn Fn(usize, usize) -> std::result::Result<(), String> + Send + Sync>;
pub type HistoryCb = Arc<dyn Fn(usize) -> std::result::Result<Value, String> + Send + Sync>;
pub type SleepCb = Arc<dyn Fn(u32, bool) + Send + Sync>;
pub type EqStateCb = Arc<dyn Fn() -> EqState + Send + Sync>;
pub type EqBandCb = Arc<dyn Fn(usize, f64) -> std::result::Result<(), String> + Send + Sync>;

/// Playback command callbacks exposed by the host application.
#[derive(Default, Clone)]
pub struct ControlCommands {
    pub play_pause: Option<VoidCb>,
    pub next: Option<VoidCb>,
    pub prev: Option<VoidCb>,
    pub stop: Option<VoidCb>,
    pub restart: Option<VoidCb>,
    pub cycle_repeat: Option<VoidCb>,
    pub toggle_shuffle: Option<VoidCb>,
    pub set_repeat: Option<StrCb>,
    pub set_shuffle: Option<BoolCb>,
    pub seek: Option<I64Cb>,
    pub set_volume: Option<F64Cb>,
    pub play_track: Option<StrCb>,
    pub play_playlist: Option<StrCb>,
    pub queue_add: Option<QueueAddCb>,
    pub set_queue: Option<SetQueueCb>,
    pub queue_jump: Option<UsizeErrCb>,
    pub queue_remove: Option<UsizeErrCb>,
    pub queue_move: Option<MoveErrCb>,
    pub play_album: Option<StrErrCb>,
    pub play_mix_track: Option<StrErrCb>,
    pub play_mix_artist: Option<StrErrCb>,
    pub history_recent: Option<HistoryCb>,
    pub set_sleep_timer: Option<SleepCb>,
    pub cancel_sleep_timer: Option<VoidCb>,
}

/// Optional `/eq` controller bridge (when `None`, `/eq` returns 404).
#[derive(Default, Clone)]
pub struct EqBridge {
    pub state: Option<EqStateCb>,
    pub set_enabled: Option<BoolCb>,
    pub set_mono: Option<BoolCb>,
    pub set_preamp: Option<F64Cb>,
    pub set_preset: Option<StrErrCb>,
    pub set_band: Option<EqBandCb>,
}

/// Server bind + authentication configuration.
#[derive(Debug, Clone)]
pub struct ControlConfig {
    pub addr: String,
    pub token: String,
    pub same_account_only: bool,
    pub web_remote: bool,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            addr: "127.0.0.1:7654".to_string(),
            token: String::new(),
            same_account_only: false,
            web_remote: false,
        }
    }
}

#[derive(Clone)]
struct SessionEntry {
    expiry: Instant,
    id: String,
}

#[derive(Default, Clone)]
struct PairAttemptState {
    attempts: u32,
    lockout_until: Option<Instant>,
}

struct PairState {
    web_remote: bool,
    session_only: bool,
    pair_enabled: bool,
    pair_code: String,
    pair_code_expiry: Option<Instant>,
    sessions: HashMap<String, SessionEntry>,
    attempts_by_ip: HashMap<String, PairAttemptState>,
    global_attempts: u32,
    global_reset: Option<Instant>,
    global_lockout_until: Option<Instant>,
    paired_account: String,
}

struct EventSubscriber {
    state_tx: mpsc::Sender<()>,
    finished_tx: mpsc::Sender<FinishedEvent>,
}

struct ServerInner {
    status: StatusProvider,
    account: Option<AccountProvider>,
    cmds: ControlCommands,
    eq: RwLock<Option<EqBridge>>,
    client: Option<Arc<DeezerClient>>,
    token: String,
    same_account: bool,
    configured_addr: String,
    bound_addr: RwLock<String>,
    version: RwLock<String>,
    client_id: RwLock<String>,
    device: RwLock<String>,
    pair: Mutex<PairState>,
    subscribers: Mutex<HashMap<u64, EventSubscriber>>,
    next_sub_id: std::sync::atomic::AtomicU64,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    serve_task: Mutex<Option<JoinHandle<()>>>,
}

/// OpenDeezer HTTP/JSON + SSE Control Server.
pub struct ControlServer {
    inner: Arc<ServerInner>,
}

impl ControlServer {
    pub fn new(
        cfg: ControlConfig,
        status: StatusProvider,
        account: Option<AccountProvider>,
        cmds: ControlCommands,
        client: Option<Arc<DeezerClient>>,
    ) -> Self {
        let pair_state = PairState {
            web_remote: cfg.web_remote,
            session_only: cfg.web_remote,
            pair_enabled: false,
            pair_code: String::new(),
            pair_code_expiry: None,
            sessions: HashMap::new(),
            attempts_by_ip: HashMap::new(),
            global_attempts: 0,
            global_reset: None,
            global_lockout_until: None,
            paired_account: String::new(),
        };
        let configured_addr = cfg.addr.clone();
        Self {
            inner: Arc::new(ServerInner {
                status,
                account,
                cmds,
                eq: RwLock::new(None),
                client,
                token: cfg.token,
                same_account: cfg.same_account_only,
                configured_addr: cfg.addr,
                bound_addr: RwLock::new(configured_addr),
                version: RwLock::new(String::new()),
                client_id: RwLock::new(String::new()),
                device: RwLock::new(String::new()),
                pair: Mutex::new(pair_state),
                subscribers: Mutex::new(HashMap::new()),
                next_sub_id: std::sync::atomic::AtomicU64::new(1),
                shutdown_tx: Mutex::new(None),
                serve_task: Mutex::new(None),
            }),
        }
    }

    pub fn set_version(&self, v: impl Into<String>) {
        *self.inner.version.write().expect("version lock") = v.into();
    }

    pub fn set_client_info(&self, client: impl Into<String>, device: impl Into<String>) {
        *self.inner.client_id.write().expect("client_id lock") = client.into();
        *self.inner.device.write().expect("device lock") = device.into();
    }

    pub fn set_eq(&self, eq: Option<EqBridge>) {
        *self.inner.eq.write().expect("eq lock") = eq;
    }

    pub fn addr(&self) -> String {
        self.inner.bound_addr.read().expect("addr lock").clone()
    }

    pub fn account_name(&self) -> String {
        self.inner
            .account
            .as_ref()
            .map(|a| a().name)
            .unwrap_or_default()
    }

    /// Mint a single-use 6-digit pairing code (5 min TTL) and activate pairing.
    pub fn enable_pairing(&self) -> String {
        let code_num: u32 = rand::rng().random_range(0..1_000_000);
        let code = format!("{code_num:06}");
        let curr_uid = self.inner.account_id();
        let mut p = self.inner.pair.lock().expect("pair lock");
        reset_pair_limits(&mut p);
        if !p.paired_account.is_empty() && !curr_uid.is_empty() && p.paired_account != curr_uid {
            p.sessions.clear();
            p.paired_account.clear();
        }
        p.web_remote = true;
        p.session_only = true;
        p.pair_enabled = true;
        p.pair_code = code.clone();
        p.pair_code_expiry = Some(Instant::now() + PAIR_CODE_TTL);
        code
    }

    /// Disable pairing and revoke all issued session tokens. Never drops to open
    /// mode on a non-loopback bind.
    pub fn disable_pairing(&self) {
        let mut p = self.inner.pair.lock().expect("pair lock");
        p.web_remote = false;
        p.session_only = self.inner.token.is_empty()
            && !self.inner.same_account
            && !is_loopback_addr(&self.inner.configured_addr);
        p.pair_enabled = false;
        p.pair_code.clear();
        p.pair_code_expiry = None;
        reset_pair_limits(&mut p);
        p.sessions.clear();
        p.paired_account.clear();
    }

    pub fn pairing_active(&self) -> bool {
        self.inner.pair.lock().expect("pair lock").pair_enabled
    }

    pub fn pairing_code(&self) -> String {
        self.inner.pair.lock().expect("pair lock").pair_code.clone()
    }

    /// Revoke an individual session by its public `id` or token.
    pub fn revoke_session(&self, id_or_token: &str) {
        if id_or_token.is_empty() {
            return;
        }
        let mut p = self.inner.pair.lock().expect("pair lock");
        p.sessions
            .retain(|tok, entry| tok != id_or_token && entry.id != id_or_token);
    }

    /// Notify SSE subscribers that playback state changed (coalesced).
    pub fn notify_state_changed(&self) {
        let subs = self.inner.subscribers.lock().expect("subs lock");
        for sub in subs.values() {
            let _ = sub.state_tx.try_send(());
        }
    }

    /// Publish a natural end-of-track edge event to SSE subscribers.
    pub fn notify_finished(&self, track_id: &str) {
        let ev = FinishedEvent {
            track_id: track_id.to_string(),
        };
        let subs = self.inner.subscribers.lock().expect("subs lock");
        for sub in subs.values() {
            let _ = sub.finished_tx.try_send(ev.clone());
        }
    }

    /// Build an Axum [`Router`] (useful both for `serve` and in-process `tower::ServiceExt` tests).
    pub fn router(&self) -> Router {
        build_router(Arc::clone(&self.inner))
    }

    /// Bind TCP listener and start serving HTTP/SSE in a background task.
    /// Fails closed if configured off-loopback with no authentication enabled.
    pub async fn start(&self) -> Result<()> {
        let session_req = self.inner.pair.lock().expect("pair lock").session_only;
        if self.inner.token.is_empty()
            && !self.inner.same_account
            && !session_req
            && !is_loopback_addr(&self.inner.configured_addr)
        {
            return Err(ConnectError::InvalidConfig(
                "refusing to serve unauthenticated on a non-loopback address; set token, same_account_only, or web_remote".to_string(),
            ));
        }

        let listener = TcpListener::bind(&self.inner.configured_addr).await?;
        let actual = listener.local_addr()?;
        *self.inner.bound_addr.write().expect("addr lock") = actual.to_string();

        let (tx, rx) = oneshot::channel();
        *self.inner.shutdown_tx.lock().expect("shutdown lock") = Some(tx);

        let app = build_router(Arc::clone(&self.inner));
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
        });
        *self.inner.serve_task.lock().expect("task lock") = Some(task);
        Ok(())
    }

    pub async fn close(&self) {
        if let Some(tx) = self.inner.shutdown_tx.lock().expect("shutdown lock").take() {
            let _ = tx.send(());
        }
        let task = self.inner.serve_task.lock().expect("task lock").take();
        if let Some(h) = task {
            let _ = h.await;
        }
    }
}

impl ServerInner {
    fn account_id(&self) -> String {
        self.account
            .as_ref()
            .map(|a| a().user_id)
            .unwrap_or_default()
    }

    fn auth_mode(&self) -> &'static str {
        if !self.token.is_empty() {
            "token"
        } else if self.same_account {
            "account"
        } else if self.pair.lock().expect("pair lock").session_only {
            "session"
        } else {
            "none"
        }
    }

    fn has_valid_session(&self, tok: &str) -> bool {
        if tok.is_empty() {
            return false;
        }
        let now = Instant::now();
        let curr_uid = self.account_id();
        let mut p = self.pair.lock().expect("pair lock");
        if !p.paired_account.is_empty() && !curr_uid.is_empty() && p.paired_account != curr_uid {
            p.sessions.clear();
            p.paired_account.clear();
            return false;
        }
        let mut found = false;
        for (stored, entry) in &p.sessions {
            let eq = bool::from(tok.as_bytes().ct_eq(stored.as_bytes()));
            if eq && now < entry.expiry {
                found = true;
            }
        }
        found
    }

    fn command_capabilities(&self) -> Vec<String> {
        let mut caps = Vec::with_capacity(22);
        if self.cmds.play_pause.is_some() {
            caps.push("playPause".into());
        }
        if self.cmds.next.is_some() {
            caps.push("next".into());
        }
        if self.cmds.prev.is_some() {
            caps.push("prev".into());
        }
        if self.cmds.stop.is_some() {
            caps.push("stop".into());
        }
        if self.cmds.restart.is_some() {
            caps.push("restart".into());
        }
        if self.cmds.cycle_repeat.is_some() || self.cmds.set_repeat.is_some() {
            caps.push("repeat".into());
        }
        if self.cmds.toggle_shuffle.is_some() || self.cmds.set_shuffle.is_some() {
            caps.push("shuffle".into());
        }
        if self.cmds.seek.is_some() {
            caps.push("seek".into());
        }
        if self.cmds.set_volume.is_some() {
            caps.push("volume".into());
        }
        if self.cmds.play_track.is_some() {
            caps.push("playTrack".into());
        }
        if self.cmds.play_playlist.is_some() {
            caps.push("playPlaylist".into());
        }
        if self.cmds.queue_add.is_some() {
            caps.push("queueAdd".into());
        }
        if self.cmds.set_queue.is_some() {
            caps.push("queueSet".into());
        }
        if self.cmds.queue_jump.is_some() {
            caps.push("queueJump".into());
        }
        if self.cmds.queue_remove.is_some() {
            caps.push("queueRemove".into());
        }
        if self.cmds.queue_move.is_some() {
            caps.push("queueMove".into());
        }
        if self.cmds.play_album.is_some() {
            caps.push("playAlbum".into());
        }
        if self.cmds.play_mix_track.is_some() || self.cmds.play_mix_artist.is_some() {
            caps.push("playMix".into());
        }
        if self.cmds.history_recent.is_some() {
            caps.push("history".into());
        }
        if self.cmds.set_sleep_timer.is_some() || self.cmds.cancel_sleep_timer.is_some() {
            caps.push("sleep".into());
        }
        if self.eq.read().expect("eq lock").is_some() {
            caps.push("eq".into());
        }
        caps.push("finished".into());
        caps
    }
}

fn build_router(state: Arc<ServerInner>) -> Router {
    let authed_gets = Router::new()
        .route("/status", get(handle_status))
        .route("/playlists", get(handle_playlists))
        .route("/search", get(handle_search))
        .route("/history/recent", get(handle_history_recent))
        .route("/eq", get(handle_eq_get))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth_middleware,
        ));

    let authed_posts = Router::new()
        .route("/playpause", post(handle_playpause))
        .route("/next", post(handle_next))
        .route("/prev", post(handle_prev))
        .route("/stop", post(handle_stop))
        .route("/restart", post(handle_restart))
        .route("/repeat", post(handle_repeat))
        .route("/shuffle", post(handle_shuffle))
        .route("/seek", post(handle_seek))
        .route("/volume", post(handle_volume))
        .route("/sleep", post(handle_sleep))
        .route("/play/track", post(handle_play_track))
        .route("/play/playlist", post(handle_play_playlist))
        .route("/play/album", post(handle_play_album))
        .route("/play/mix/track", post(handle_play_mix_track))
        .route("/play/mix/artist", post(handle_play_mix_artist))
        .route("/queue/add", post(handle_queue_add))
        .route("/queue/set", post(handle_queue_set))
        .route("/queue/jump", post(handle_queue_jump))
        .route("/queue/remove", post(handle_queue_remove))
        .route("/queue/move", post(handle_queue_move))
        .route("/eq", post(handle_eq_set))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth_middleware,
        ))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            csrf_origin_guard,
        ));

    let events_route = Router::new()
        .route("/events", get(handle_events))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth_events_middleware,
        ));

    Router::new()
        .route("/whoami", get(handle_whoami))
        .route("/pair", post(handle_pair))
        .merge(events_route)
        .merge(authed_gets)
        .merge(authed_posts)
        .fallback(handle_method_or_not_found)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            host_rebinding_guard,
        ))
        .with_state(state)
}

async fn host_rebinding_guard(
    State(state): State<Arc<ServerInner>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(host_val) = req.headers().get("host").and_then(|v| v.to_str().ok())
        && !allowed_host(&state.configured_addr, host_val)
    {
        return json_error(StatusCode::FORBIDDEN, "invalid host");
    }
    next.run(req).await
}

async fn csrf_origin_guard(
    State(state): State<Arc<ServerInner>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(origin) = req.headers().get("origin").and_then(|v| v.to_str().ok())
        && !origin.is_empty()
    {
        let sess = header_str(req.headers(), "X-OpenDeezer-Session");
        if !state.has_valid_session(&sess) {
            return json_error(StatusCode::FORBIDDEN, "cross-origin requests are not allowed");
        }
    }
    next.run(req).await
}

async fn require_auth_middleware(
    State(state): State<Arc<ServerInner>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(err_resp) = check_auth(&state, req.headers(), None) {
        return err_resp;
    }
    next.run(req).await
}

async fn require_auth_events_middleware(
    State(state): State<Arc<ServerInner>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let query_session = single_query_value(req.uri().query(), "session")
        .ok()
        .flatten();
    if let Some(err_resp) = check_auth(&state, req.headers(), query_session.as_deref()) {
        return err_resp;
    }
    next.run(req).await
}

fn check_auth(state: &ServerInner, headers: &HeaderMap, query_session: Option<&str>) -> Option<Response> {
    let hdr_session = header_str(headers, "X-OpenDeezer-Session");
    let sess_tok = if !hdr_session.is_empty() {
        hdr_session.as_str()
    } else {
        query_session.unwrap_or_default()
    };

    if !sess_tok.is_empty() {
        if state.has_valid_session(sess_tok) {
            return None;
        }
        return Some(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }

    if !state.token.is_empty() {
        let got = header_str(headers, "X-OpenDeezer-Token");
        if !bool::from(got.as_bytes().ct_eq(state.token.as_bytes())) {
            return Some(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        return None;
    }

    if state.same_account {
        let want = state.account_id();
        let got = header_str(headers, "X-OpenDeezer-Account");
        if want.is_empty() || !bool::from(got.as_bytes().ct_eq(want.as_bytes())) {
            return Some(json_error(StatusCode::UNAUTHORIZED, "account mismatch"));
        }
        return None;
    }

    if state.pair.lock().expect("pair lock").session_only {
        return Some(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }

    None
}

async fn handle_method_or_not_found(method: Method) -> Response {
    if method != Method::GET && method != Method::POST {
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    json_error(StatusCode::NOT_FOUND, "not found")
}

async fn handle_whoami(State(state): State<Arc<ServerInner>>) -> Response {
    let (name, offer) = match &state.account {
        Some(acc) => {
            let a = acc();
            (a.name, a.offer)
        }
        None => (String::new(), String::new()),
    };
    let who = Whoami {
        name,
        offer,
        auth: state.auth_mode().to_string(),
        version: state.version.read().expect("version").clone(),
        client: state.client_id.read().expect("client_id").clone(),
        device: state.device.read().expect("device").clone(),
        commands: state.command_capabilities(),
    };
    json_ok(&who)
}

async fn handle_status(State(state): State<Arc<ServerInner>>) -> Response {
    json_ok(&(state.status)())
}

async fn handle_events(State(state): State<Arc<ServerInner>>) -> Response {
    let sub_id = state
        .next_sub_id
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (state_tx, mut state_rx) = mpsc::channel::<()>(1);
    let (finished_tx, mut finished_rx) = mpsc::channel::<FinishedEvent>(FINISHED_SUBSCRIBER_BUFFER);

    state.subscribers.lock().expect("subs lock").insert(
        sub_id,
        EventSubscriber {
            state_tx,
            finished_tx,
        },
    );

    let (sse_tx, sse_rx) = mpsc::channel::<std::result::Result<Bytes, Infallible>>(32);
    let initial_json = serde_json::to_string(&(state.status)()).unwrap_or_else(|_| "{}".into());

    tokio::spawn(async move {
        struct UnsubOnDrop {
            state: Arc<ServerInner>,
            sub_id: u64,
        }
        impl Drop for UnsubOnDrop {
            fn drop(&mut self) {
                self.state
                    .subscribers
                    .lock()
                    .expect("subs lock")
                    .remove(&self.sub_id);
            }
        }
        let _guard = UnsubOnDrop {
            state: Arc::clone(&state),
            sub_id,
        };

        let mut last_sent = initial_json;
        let init_chunk = format!("event: state\ndata: {last_sent}\n\n");
        if sse_tx.send(Ok(Bytes::from(init_chunk))).await.is_err() {
            return;
        }

        let mut fallback = tokio::time::interval(EVENT_FALLBACK_INTERVAL);
        fallback.tick().await;
        let mut keepalive = tokio::time::interval(EVENT_KEEPALIVE_INTERVAL);
        keepalive.tick().await;

        loop {
            while let Ok(fin) = finished_rx.try_recv() {
                let payload = serde_json::to_string(&fin).unwrap_or_else(|_| "{}".into());
                let chunk = format!("event: finished\ndata: {payload}\n\n");
                if sse_tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                    return;
                }
            }

            tokio::select! {
                biased;
                fin_opt = finished_rx.recv() => {
                    let Some(fin) = fin_opt else { break; };
                    let payload = serde_json::to_string(&fin).unwrap_or_else(|_| "{}".into());
                    let chunk = format!("event: finished\ndata: {payload}\n\n");
                    if sse_tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                        break;
                    }
                }
                ev_opt = state_rx.recv() => {
                    if ev_opt.is_none() {
                        break;
                    }
                    while state_rx.try_recv().is_ok() {}
                    while let Ok(fin) = finished_rx.try_recv() {
                        let payload = serde_json::to_string(&fin).unwrap_or_else(|_| "{}".into());
                        let chunk = format!("event: finished\ndata: {payload}\n\n");
                        if sse_tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                            return;
                        }
                    }
                    if let Ok(payload) = serde_json::to_string(&(state.status)())
                        && payload != last_sent
                    {
                        last_sent = payload.clone();
                        let chunk = format!("event: state\ndata: {payload}\n\n");
                        if sse_tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                            break;
                        }
                    }
                }
                _ = fallback.tick() => {
                    if let Ok(payload) = serde_json::to_string(&(state.status)())
                        && payload != last_sent
                    {
                        last_sent = payload.clone();
                        let chunk = format!("event: state\ndata: {payload}\n\n");
                        if sse_tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                            break;
                        }
                    }
                }
                _ = keepalive.tick() => {
                    if sse_tx.send(Ok(Bytes::from_static(b": keepalive\n\n"))).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", HeaderValue::from_static("text/event-stream"))
        .header("Cache-Control", HeaderValue::from_static("no-cache"))
        .header("X-Accel-Buffering", HeaderValue::from_static("no"))
        .body(Body::from_stream(ReceiverStream::new(sse_rx)))
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "stream error"))
}

async fn handle_pair(
    State(state): State<Arc<ServerInner>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Bytes,
) -> Response {
    let source_ip = connect_info
        .map(|Extension(ConnectInfo(sa))| sa.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let parsed: std::result::Result<PairRequest, _> = serde_json::from_slice(&body);
    let code = parsed.map(|p| p.code).unwrap_or_default();

    let mut p = state.pair.lock().expect("pair lock");
    if !p.pair_enabled {
        return json_error(StatusCode::NOT_FOUND, "pairing not active");
    }

    let now = Instant::now();
    if let Some(exp) = p.pair_code_expiry
        && now > exp
    {
        p.pair_enabled = false;
        p.pair_code.clear();
        p.pair_code_expiry = None;
        return json_error(StatusCode::UNAUTHORIZED, "pairing code expired");
    }

    if source_rate_limited(&mut p, &source_ip, now) || global_rate_limited(&mut p, now) {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts, try again later",
        );
    }

    if !bool::from(code.as_bytes().ct_eq(p.pair_code.as_bytes())) {
        record_pair_failure(&mut p, &source_ip, now);
        return json_error(StatusCode::UNAUTHORIZED, "invalid code");
    }

    let mut tok_bytes = [0u8; 32];
    let mut id_bytes = [0u8; 8];
    rand::rng().fill(&mut tok_bytes);
    rand::rng().fill(&mut id_bytes);
    let tok = hex::encode(tok_bytes);
    let sid = hex::encode(id_bytes);

    p.sessions.retain(|_, se| now < se.expiry);
    p.sessions.insert(
        tok.clone(),
        SessionEntry {
            expiry: now + SESSION_TTL,
            id: sid.clone(),
        },
    );
    p.paired_account = state.account_id();
    reset_pair_limits(&mut p);
    p.pair_enabled = false;
    p.pair_code.clear();
    p.pair_code_expiry = None;

    json_ok(&PairResponse { token: tok, id: sid })
}

async fn handle_playpause(State(state): State<Arc<ServerInner>>) -> Response {
    if let Some(f) = &state.cmds.play_pause {
        f();
    }
    json_ok(&(state.status)())
}

async fn handle_next(State(state): State<Arc<ServerInner>>) -> Response {
    if let Some(f) = &state.cmds.next {
        f();
    }
    json_ok(&(state.status)())
}

async fn handle_prev(State(state): State<Arc<ServerInner>>) -> Response {
    if let Some(f) = &state.cmds.prev {
        f();
    }
    json_ok(&(state.status)())
}

async fn handle_stop(State(state): State<Arc<ServerInner>>) -> Response {
    if let Some(f) = &state.cmds.stop {
        f();
    }
    json_ok(&(state.status)())
}

async fn handle_restart(State(state): State<Arc<ServerInner>>) -> Response {
    if let Some(f) = &state.cmds.restart {
        f();
    }
    json_ok(&(state.status)())
}

async fn handle_repeat(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    match single_query_value(raw_q.as_deref(), "mode") {
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "mode must be one of off, all, one"),
        Ok(Some(mode)) => {
            if mode != "off" && mode != "all" && mode != "one" {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "mode must be one of off, all, one",
                );
            }
            if let Some(set_fn) = &state.cmds.set_repeat {
                set_fn(&mode);
            } else if let Some(cycle_fn) = &state.cmds.cycle_repeat {
                let cycles = repeat_cycles_to(&(state.status)().repeat, &mode);
                for _ in 0..cycles {
                    cycle_fn();
                }
            } else {
                return json_error(StatusCode::NOT_IMPLEMENTED, "repeat not supported");
            }
        }
        Ok(None) => {
            if let Some(cycle_fn) = &state.cmds.cycle_repeat {
                cycle_fn();
            } else if let Some(set_fn) = &state.cmds.set_repeat {
                let nxt = next_repeat_mode(&(state.status)().repeat);
                set_fn(nxt);
            } else {
                return json_error(StatusCode::NOT_IMPLEMENTED, "repeat not supported");
            }
        }
    }
    json_ok(&(state.status)())
}

async fn handle_shuffle(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    match single_query_value(raw_q.as_deref(), "on") {
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "on must be one of true, false, 1, 0",
            );
        }
        Ok(Some(raw)) => {
            let Some(on) = strict_bool(&raw) else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "on must be one of true, false, 1, 0",
                );
            };
            if let Some(set_fn) = &state.cmds.set_shuffle {
                set_fn(on);
            } else if let Some(toggle_fn) = &state.cmds.toggle_shuffle {
                if (state.status)().shuffle != on {
                    toggle_fn();
                }
            } else {
                return json_error(StatusCode::NOT_IMPLEMENTED, "shuffle not supported");
            }
        }
        Ok(None) => {
            if let Some(toggle_fn) = &state.cmds.toggle_shuffle {
                toggle_fn();
            } else if let Some(set_fn) = &state.cmds.set_shuffle {
                let cur = (state.status)().shuffle;
                set_fn(!cur);
            } else {
                return json_error(StatusCode::NOT_IMPLEMENTED, "shuffle not supported");
            }
        }
    }
    json_ok(&(state.status)())
}

async fn handle_seek(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Ok(Some(raw_ms)) = single_query_value(raw_q.as_deref(), "ms") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "ms must be a non-negative integer",
        );
    };
    let Ok(ms) = raw_ms.parse::<i64>() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "ms must be a non-negative integer",
        );
    };
    if ms < 0 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "ms must be a non-negative integer",
        );
    }
    if let Some(seek_fn) = &state.cmds.seek {
        seek_fn(ms);
    }
    json_ok(&(state.status)())
}

async fn handle_volume(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Ok(Some(raw_v)) = single_query_value(raw_q.as_deref(), "v") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "v must be a finite number between 0 and 1",
        );
    };
    let Ok(v) = raw_v.parse::<f64>() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "v must be a finite number between 0 and 1",
        );
    };
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "v must be a finite number between 0 and 1",
        );
    }
    if let Some(vol_fn) = &state.cmds.set_volume {
        vol_fn(v);
    }
    json_ok(&(state.status)())
}

async fn handle_sleep(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let cancel = match single_query_value(raw_q.as_deref(), "cancel") {
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "cancel must be one of true, false, 1, 0",
            );
        }
        Ok(Some(v)) => match strict_bool(&v) {
            Some(b) => Some(b),
            None => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "cancel must be one of true, false, 1, 0",
                );
            }
        },
        Ok(None) => None,
    };

    let eot = match single_query_value(raw_q.as_deref(), "eot") {
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "eot must be one of true, false, 1, 0",
            );
        }
        Ok(Some(v)) => match strict_bool(&v) {
            Some(b) => b,
            None => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "eot must be one of true, false, 1, 0",
                );
            }
        },
        Ok(None) => false,
    };

    let minutes = match single_query_value(raw_q.as_deref(), "minutes") {
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "minutes must be an integer between 0 and 1440",
            );
        }
        Ok(Some(v)) => match v.parse::<u32>() {
            Ok(m) if m <= MAX_SLEEP_MINUTES => Some(m),
            _ => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "minutes must be an integer between 0 and 1440",
                );
            }
        },
        Ok(None) => None,
    };

    if cancel == Some(true) || (!eot && minutes.unwrap_or(0) == 0) {
        if let Some(f) = &state.cmds.cancel_sleep_timer {
            f();
        }
        return json_ok(&(state.status)());
    }

    if let Some(f) = &state.cmds.set_sleep_timer {
        f(minutes.unwrap_or(0), eot);
    }
    json_ok(&(state.status)())
}

async fn handle_play_track(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Ok(Some(id)) = single_query_value(raw_q.as_deref(), "id") else {
        return json_error(StatusCode::BAD_REQUEST, "id required");
    };
    if let Some(f) = &state.cmds.play_track {
        f(&id);
    }
    json_ok(&(state.status)())
}

async fn handle_play_playlist(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Ok(Some(id)) = single_query_value(raw_q.as_deref(), "id") else {
        return json_error(StatusCode::BAD_REQUEST, "id required");
    };
    if let Some(f) = &state.cmds.play_playlist {
        f(&id);
    }
    json_ok(&(state.status)())
}

async fn handle_play_album(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    run_optional_id_cmd(&state, raw_q.as_deref(), &state.cmds.play_album)
}

async fn handle_play_mix_track(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    run_optional_id_cmd(&state, raw_q.as_deref(), &state.cmds.play_mix_track)
}

async fn handle_play_mix_artist(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    run_optional_id_cmd(&state, raw_q.as_deref(), &state.cmds.play_mix_artist)
}

fn run_optional_id_cmd(
    state: &ServerInner,
    raw_q: Option<&str>,
    cmd: &Option<StrErrCb>,
) -> Response {
    let Some(id) = strict_positive_id(raw_q, "id") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "id must be a non-zero decimal integer",
        );
    };
    let Some(f) = cmd else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    if let Err(err) = f(&id) {
        return json_error(StatusCode::CONFLICT, &err);
    }
    let subs = state.subscribers.lock().expect("subs lock");
    for sub in subs.values() {
        let _ = sub.state_tx.try_send(());
    }
    drop(subs);
    json_ok(&(state.status)())
}

async fn handle_queue_add(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Some(id) = strict_positive_id(raw_q.as_deref(), "id") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "id must be a non-zero decimal integer",
        );
    };
    let Ok(Some(next_raw)) = single_query_value(raw_q.as_deref(), "next") else {
        return json_error(StatusCode::BAD_REQUEST, "next must be 0 or 1");
    };
    if next_raw != "0" && next_raw != "1" {
        return json_error(StatusCode::BAD_REQUEST, "next must be 0 or 1");
    }
    let Some(f) = &state.cmds.queue_add else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    if let Err(err) = f(&id, next_raw == "1") {
        return json_error(StatusCode::CONFLICT, &err);
    }
    notify_subscribers(&state);
    json_ok(&(state.status)())
}

async fn handle_queue_set(State(state): State<Arc<ServerInner>>, body: Bytes) -> Response {
    if body.len() > MAX_QUEUE_SET_BYTES {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
    }
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "body must contain tracks and index");
    };
    for key in map.keys() {
        if key != "tracks" && key != "index" {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("unknown queue set field {key:?}"),
            );
        }
    }
    let Some(tracks_val) = map.get("tracks").filter(|v| v.is_array()) else {
        return json_error(StatusCode::BAD_REQUEST, "tracks must be a JSON array");
    };
    let Ok(tracks) = serde_json::from_value::<Vec<ControlTrack>>(tracks_val.clone()) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "tracks must be a valid ControlTrack array",
        );
    };
    for tr in &tracks {
        if tr.id.trim().is_empty() {
            return json_error(
                StatusCode::BAD_REQUEST,
                "every track must have a non-empty id",
            );
        }
        if tr.duration_ms < 0 {
            return json_error(
                StatusCode::BAD_REQUEST,
                "track durationMs must be non-negative",
            );
        }
    }
    let Some(index) = map.get("index").and_then(Value::as_i64) else {
        return json_error(StatusCode::BAD_REQUEST, "index is required");
    };
    let valid_idx = if tracks.is_empty() {
        index == -1
    } else {
        index >= 0 && (index as usize) < tracks.len()
    };
    if !valid_idx {
        return json_error(
            StatusCode::BAD_REQUEST,
            "index must identify a track, or be -1 for an empty queue",
        );
    }
    let Some(f) = &state.cmds.set_queue else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    let tracks_json = serde_json::to_string(tracks_val).unwrap_or_else(|_| "[]".into());
    if let Err(err) = f(&tracks_json, index) {
        return json_error(StatusCode::CONFLICT, &err);
    }
    notify_subscribers(&state);
    json_ok(&(state.status)())
}

async fn handle_queue_jump(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Some(idx) = strict_non_negative_usize(raw_q.as_deref(), "i") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "i must be a non-negative integer",
        );
    };
    let Some(f) = &state.cmds.queue_jump else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    if let Err(err) = f(idx) {
        return json_error(StatusCode::CONFLICT, &err);
    }
    notify_subscribers(&state);
    json_ok(&(state.status)())
}

async fn handle_queue_remove(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Some(idx) = strict_non_negative_usize(raw_q.as_deref(), "i") else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "i must be a non-negative integer",
        );
    };
    let Some(f) = &state.cmds.queue_remove else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    if let Err(err) = f(idx) {
        return json_error(StatusCode::CONFLICT, &err);
    }
    notify_subscribers(&state);
    json_ok(&(state.status)())
}

async fn handle_queue_move(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let from = strict_non_negative_usize(raw_q.as_deref(), "from");
    let to = strict_non_negative_usize(raw_q.as_deref(), "to");
    let (Some(from), Some(to)) = (from, to) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "from and to must be non-negative integers",
        );
    };
    let Some(f) = &state.cmds.queue_move else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "not available");
    };
    if let Err(err) = f(from, to) {
        return json_error(StatusCode::CONFLICT, &err);
    }
    notify_subscribers(&state);
    json_ok(&(state.status)())
}

async fn handle_eq_get(State(state): State<Arc<ServerInner>>) -> Response {
    let eq_guard = state.eq.read().expect("eq lock").clone();
    let Some(eq) = eq_guard else {
        return json_error(StatusCode::NOT_FOUND, "not found");
    };
    let Some(st_fn) = eq.state else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
    };
    json_ok(&st_fn())
}

async fn handle_eq_set(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let eq_guard = state.eq.read().expect("eq lock").clone();
    let Some(eq) = eq_guard else {
        return json_error(StatusCode::NOT_FOUND, "not found");
    };

    let pairs = parse_query_pairs(raw_q.as_deref());
    let mut touched = false;

    if let Some(preset) = first_query_param(&pairs, "preset") {
        touched = true;
        let Some(ref set_preset) = eq.set_preset else {
            return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
        };
        if let Err(err) = set_preset(&preset) {
            return json_error(StatusCode::BAD_GATEWAY, &err);
        }
    }

    if let Some(band_raw) = first_query_param(&pairs, "band") {
        touched = true;
        let Ok(band) = band_raw.parse::<usize>() else {
            return json_error(StatusCode::BAD_REQUEST, "band (int) and db (number) required");
        };
        let Some(db_raw) = first_query_param(&pairs, "db") else {
            return json_error(StatusCode::BAD_REQUEST, "band (int) and db (number) required");
        };
        let Ok(db) = db_raw.parse::<f64>() else {
            return json_error(StatusCode::BAD_REQUEST, "band (int) and db (number) required");
        };
        let Some(ref set_band) = eq.set_band else {
            return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
        };
        if let Err(err) = set_band(band, db) {
            return json_error(StatusCode::BAD_GATEWAY, &err);
        }
    }

    if let Some(on_raw) = first_query_param(&pairs, "on") {
        touched = true;
        if let Some(ref set_en) = eq.set_enabled {
            set_en(on_raw == "1" || on_raw.eq_ignore_ascii_case("true"));
        }
    }

    if let Some(mono_raw) = first_query_param(&pairs, "mono") {
        touched = true;
        if let Some(ref set_mono) = eq.set_mono {
            set_mono(mono_raw == "1" || mono_raw.eq_ignore_ascii_case("true"));
        }
    }

    if let Some(preamp_raw) = first_query_param(&pairs, "preamp") {
        touched = true;
        let Ok(db) = preamp_raw.parse::<f64>() else {
            return json_error(StatusCode::BAD_REQUEST, "preamp must be a number");
        };
        if let Some(ref set_preamp) = eq.set_preamp {
            set_preamp(db);
        }
    }

    if !touched {
        return json_error(StatusCode::BAD_REQUEST, "no eq parameter given");
    }
    if let Some(ref st_fn) = eq.state {
        return json_ok(&st_fn());
    }
    json_ok(&(state.status)())
}

async fn handle_playlists(State(state): State<Arc<ServerInner>>) -> Response {
    let Some(client) = &state.client else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
    };
    match client.playlists().await {
        Ok(ps) => json_ok(&json!({ "playlists": ps })),
        Err(err) => json_error(StatusCode::BAD_GATEWAY, &err.to_string()),
    }
}

async fn handle_search(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let Some(client) = &state.client else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
    };
    let pairs = parse_query_pairs(raw_q.as_deref());
    let Some(q) = first_query_param(&pairs, "q").filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "q required");
    };
    match client.search(&q).await {
        Ok(res) => json_ok(&res),
        Err(err) => json_error(StatusCode::BAD_GATEWAY, &err.to_string()),
    }
}

async fn handle_history_recent(
    State(state): State<Arc<ServerInner>>,
    RawQuery(raw_q): RawQuery,
) -> Response {
    let n = if has_query_param(raw_q.as_deref(), "n") {
        match strict_non_negative_usize(raw_q.as_deref(), "n") {
            Some(v) if (1..=MAX_HISTORY_RECENT).contains(&v) => v,
            _ => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "n must be an integer between 1 and 500",
                );
            }
        }
    } else {
        DEFAULT_HISTORY_RECENT
    };
    let Some(f) = &state.cmds.history_recent else {
        return json_error(StatusCode::NOT_FOUND, "not available");
    };
    match f(n) {
        Ok(val) => json_ok(&val),
        Err(err) => json_error(StatusCode::CONFLICT, &err),
    }
}

fn notify_subscribers(state: &ServerInner) {
    let subs = state.subscribers.lock().expect("subs lock");
    for sub in subs.values() {
        let _ = sub.state_tx.try_send(());
    }
}

fn header_str(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn reset_pair_limits(p: &mut PairState) {
    p.attempts_by_ip.clear();
    p.global_attempts = 0;
    p.global_reset = None;
    p.global_lockout_until = None;
}

fn source_rate_limited(p: &mut PairState, ip: &str, now: Instant) -> bool {
    if let Some(entry) = p.attempts_by_ip.get(ip)
        && let Some(until) = entry.lockout_until
    {
        if now < until {
            return true;
        }
        p.attempts_by_ip.remove(ip);
    }
    false
}

fn global_rate_limited(p: &mut PairState, now: Instant) -> bool {
    if let Some(until) = p.global_lockout_until {
        if now < until {
            return true;
        }
        p.global_lockout_until = None;
        p.global_attempts = 0;
        p.global_reset = None;
    }
    if let Some(reset) = p.global_reset
        && now >= reset
    {
        p.global_attempts = 0;
        p.global_reset = None;
    }
    false
}

fn record_pair_failure(p: &mut PairState, ip: &str, now: Instant) {
    let entry = p.attempts_by_ip.entry(ip.to_string()).or_default();
    entry.attempts += 1;
    if entry.attempts >= PAIR_SOURCE_ATTEMPT_LIMIT {
        entry.attempts = 0;
        entry.lockout_until = Some(now + PAIR_SOURCE_LOCKOUT);
    }
    if p.global_reset.is_none() {
        p.global_reset = Some(now + PAIR_GLOBAL_WINDOW);
    }
    p.global_attempts += 1;
    if p.global_attempts >= PAIR_GLOBAL_ATTEMPT_LIMIT {
        p.global_lockout_until = Some(now + PAIR_GLOBAL_LOCKOUT);
    }
}

fn allowed_host(configured_addr: &str, raw_host: &str) -> bool {
    let host = if let Some((h, p)) = raw_host.rsplit_once(':') {
        if !raw_host.starts_with('[') && p.parse::<u16>().is_ok() {
            h
        } else if raw_host.starts_with('[') {
            raw_host
                .rsplit_once("]:")
                .map(|(inside, _)| inside.trim_start_matches('['))
                .unwrap_or(raw_host)
        } else {
            raw_host
        }
    } else {
        raw_host.trim_matches(['[', ']'])
    };

    if host.is_empty() || host == "localhost" {
        return true;
    }
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    if let Some((bind_host, _)) = configured_addr.rsplit_once(':')
        && !bind_host.is_empty()
        && host == bind_host
    {
        return true;
    }
    false
}

pub fn is_loopback_addr(addr: &str) -> bool {
    let host = addr
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(addr)
        .trim_matches(['[', ']']);
    match host {
        "" | "0.0.0.0" | "::" => false,
        "localhost" => true,
        other => other.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
    }
}

fn next_repeat_mode(cur: &str) -> &'static str {
    match cur {
        "all" => "one",
        "one" => "off",
        _ => "all",
    }
}

fn repeat_cycles_to(cur: &str, target: &str) -> usize {
    let from = match cur {
        "off" => 0,
        "all" => 1,
        "one" => 2,
        _ => return 1,
    };
    let to = match target {
        "off" => 0,
        "all" => 1,
        "one" => 2,
        _ => return 0,
    };
    (to + 3 - from) % 3
}

fn strict_bool(raw: &str) -> Option<bool> {
    match raw {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_query_pairs(raw_q: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = raw_q else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn first_query_param(pairs: &[(String, String)], name: &str) -> Option<String> {
    pairs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

fn has_query_param(raw_q: Option<&str>, name: &str) -> bool {
    parse_query_pairs(raw_q).iter().any(|(k, _)| k == name)
}

fn single_query_value(
    raw_q: Option<&str>,
    name: &str,
) -> std::result::Result<Option<String>, ()> {
    let vals: Vec<String> = parse_query_pairs(raw_q)
        .into_iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v)
        .collect();
    if vals.is_empty() {
        return Ok(None);
    }
    if vals.len() != 1 || vals[0].is_empty() {
        return Err(());
    }
    Ok(Some(vals[0].clone()))
}

fn strict_non_negative_usize(raw_q: Option<&str>, name: &str) -> Option<usize> {
    let Ok(Some(raw)) = single_query_value(raw_q, name) else {
        return None;
    };
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.parse::<usize>().ok()
    } else {
        None
    }
}

fn strict_positive_id(raw_q: Option<&str>, name: &str) -> Option<String> {
    let Ok(Some(raw)) = single_query_value(raw_q, name) else {
        return None;
    };
    let digits = raw.strip_prefix('-').unwrap_or(&raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !digits.bytes().any(|b| b != b'0') {
        return None;
    }
    if digits.parse::<u64>().is_err() {
        return None;
    }
    Some(raw)
}

fn json_ok<T: Serialize>(v: &T) -> Response {
    match serde_json::to_vec(v) {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", HeaderValue::from_static("application/json"))
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "serialization error"),
    }
}

fn json_error(status: StatusCode, msg: &str) -> Response {
    let body = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
    Response::builder()
        .status(status)
        .header("Content-Type", HeaderValue::from_static("application/json"))
        .body(Body::from(body))
        .unwrap_or_else(|_| status.into_response())
}
