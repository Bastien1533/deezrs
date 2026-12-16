//! Async HTTP/JSON + SSE [`RemoteClient`] and inbound [`ConnectHost`] facade,
//! mirroring Go `sdk/connect`.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use url::form_urlencoded;

use crate::discovery::{InfoProvider, Responder};
use crate::error::{ConnectError, Result};
use crate::protocol::{
    AdvertiseInfo, ControlEvent, ControlState, EqState, FinishedEvent, PairRequest, PairResponse,
    Whoami,
};
use crate::server::{ControlCommands, ControlConfig, ControlServer, EqBridge};

const MAX_CONTROL_RESPONSE_BYTES: usize = 8 << 20;

/// Drives a remote OpenDeezer instance over HTTP/JSON + SSE (`/events`).
#[derive(Clone)]
pub struct RemoteClient {
    base: String,
    token: String,
    account: String,
    session: String,
    http: Client,
    stream_http: Client,
}

impl RemoteClient {
    pub fn new(
        addr: impl AsRef<str>,
        token: impl Into<String>,
        account_id: impl Into<String>,
    ) -> Self {
        let base = normalize_base(addr.as_ref());
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        let stream_http = Client::builder().build().expect("reqwest stream client");
        Self {
            base,
            token: token.into(),
            account: account_id.into(),
            session: String::new(),
            http,
            stream_http,
        }
    }

    pub fn with_session(addr: impl AsRef<str>, session_token: impl Into<String>) -> Self {
        let mut c = Self::new(addr, "", "");
        c.session = session_token.into();
        c
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn apply_headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut r = req;
        if !self.session.is_empty() {
            r = r.header("X-OpenDeezer-Session", &self.session);
        }
        if !self.token.is_empty() {
            r = r.header("X-OpenDeezer-Token", &self.token);
        }
        if !self.account.is_empty() {
            r = r.header("X-OpenDeezer-Account", &self.account);
        }
        r
    }

    async fn raw(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        let url = format!("{}{}", self.base, path);
        let m_str = method.as_str().to_string();
        let mut req = self.apply_headers(self.http.request(method, &url));
        if let Some(json_body) = body {
            req = req.json(&json_body);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_CONTROL_RESPONSE_BYTES {
            return Err(ConnectError::ServerStatus {
                method: m_str,
                path: path.to_string(),
                status: status.as_u16(),
                body: "response exceeds 8 MiB cap".to_string(),
            });
        }
        if !status.is_success() {
            return Err(ConnectError::ServerStatus {
                method: m_str,
                path: path.to_string(),
                status: status.as_u16(),
                body: String::from_utf8_lossy(&bytes).to_string(),
            });
        }
        Ok(bytes.to_vec())
    }

    async fn state_req(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<ControlState> {
        let b = self.raw(method, path, body).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    /// Pair using a 6-digit PIN (`POST /pair`) and store the returned session token.
    pub async fn pair(&mut self, code: &str) -> Result<PairResponse> {
        let b = self
            .raw(
                reqwest::Method::POST,
                "/pair",
                Some(serde_json::to_value(PairRequest {
                    code: code.to_string(),
                })?),
            )
            .await?;
        let pr: PairResponse = serde_json::from_slice(&b)?;
        self.session = pr.token.clone();
        Ok(pr)
    }

    pub async fn whoami(&self) -> Result<Whoami> {
        let b = self.raw(reqwest::Method::GET, "/whoami", None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn status(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::GET, "/status", None).await
    }

    /// Subscribe to the remote device's `GET /events` SSE stream (`state` + `finished`).
    pub async fn events(
        &self,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<mpsc::Receiver<ControlEvent>> {
        let path = "/events";
        let url = format!("{}{}", self.base, path);
        let resp = self
            .apply_headers(
                self.stream_http
                    .get(&url)
                    .header("Accept", "text/event-stream"),
            )
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ConnectError::ServerStatus {
                method: "GET".to_string(),
                path: path.to_string(),
                status: status.as_u16(),
                body,
            });
        }

        let (tx, rx) = mpsc::channel(32);
        let mut byte_stream = resp.bytes_stream();
        tokio::spawn(async move {
            let mut buf = String::new();
            let mut cur_event = String::new();
            let mut cur_data = String::new();
            let mut has_data = false;

            let dispatch = |ev_name: &str, data_str: &str| -> Option<ControlEvent> {
                match ev_name {
                    "state" => serde_json::from_str::<ControlState>(data_str)
                        .ok()
                        .map(|s| ControlEvent::State(Box::new(s))),
                    "finished" => serde_json::from_str::<FinishedEvent>(data_str)
                        .ok()
                        .map(ControlEvent::Finished),
                    _ => None,
                }
            };

            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                    chunk_opt = byte_stream.next() => {
                        let Some(chunk_res) = chunk_opt else {
                            if has_data
                                && let Some(ev) = dispatch(&cur_event, &cur_data)
                            {
                                let _ = tx.send(ev).await;
                            }
                            break;
                        };
                        let Ok(chunk) = chunk_res else {
                            break;
                        };
                        buf.push_str(&String::from_utf8_lossy(&chunk));
                        while let Some(pos) = buf.find('\n') {
                            let line = buf[..pos].trim_end_matches('\r').to_string();
                            buf.drain(..=pos);
                            if line.is_empty() {
                                if has_data {
                                    if let Some(ev) = dispatch(&cur_event, &cur_data)
                                        && tx.send(ev).await.is_err()
                                    {
                                        return;
                                    }
                                    cur_event.clear();
                                    cur_data.clear();
                                    has_data = false;
                                }
                                continue;
                            }
                            if line.starts_with(':') {
                                continue;
                            }
                            if let Some((field, raw_val)) = line.split_once(':') {
                                let val = raw_val.strip_prefix(' ').unwrap_or(raw_val);
                                match field {
                                    "event" => cur_event = val.to_string(),
                                    "data" => {
                                        if has_data {
                                            cur_data.push('\n');
                                        }
                                        cur_data.push_str(val);
                                        has_data = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        });

        Ok(rx)
    }

    pub async fn play_pause(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/playpause", None).await
    }

    pub async fn next(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/next", None).await
    }

    pub async fn prev(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/prev", None).await
    }

    pub async fn stop(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/stop", None).await
    }

    pub async fn restart(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/restart", None).await
    }

    pub async fn cycle_repeat(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/repeat", None).await
    }

    pub async fn set_repeat(&self, mode: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(mode.as_bytes()).collect();
        self.state_req(reqwest::Method::POST, &format!("/repeat?mode={enc}"), None)
            .await
    }

    pub async fn toggle_shuffle(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/shuffle", None).await
    }

    pub async fn set_shuffle(&self, on: bool) -> Result<ControlState> {
        let v = if on { "true" } else { "false" };
        self.state_req(reqwest::Method::POST, &format!("/shuffle?on={v}"), None)
            .await
    }

    pub async fn seek_ms(&self, ms: i64) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, &format!("/seek?ms={ms}"), None)
            .await
    }

    pub async fn set_volume(&self, v: f64) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, &format!("/volume?v={v}"), None)
            .await
    }

    pub async fn play_track(&self, id: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.state_req(reqwest::Method::POST, &format!("/play/track?id={enc}"), None)
            .await
    }

    pub async fn play_playlist(&self, id: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.state_req(
            reqwest::Method::POST,
            &format!("/play/playlist?id={enc}"),
            None,
        )
        .await
    }

    pub async fn play_album(&self, id: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.state_req(reqwest::Method::POST, &format!("/play/album?id={enc}"), None)
            .await
    }

    pub async fn play_mix_track(&self, id: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.state_req(
            reqwest::Method::POST,
            &format!("/play/mix/track?id={enc}"),
            None,
        )
        .await
    }

    pub async fn play_mix_artist(&self, id: &str) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.state_req(
            reqwest::Method::POST,
            &format!("/play/mix/artist?id={enc}"),
            None,
        )
        .await
    }

    pub async fn queue_add(&self, id: &str, next: bool) -> Result<ControlState> {
        let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
        let n = if next { 1 } else { 0 };
        self.state_req(
            reqwest::Method::POST,
            &format!("/queue/add?id={enc}&next={n}"),
            None,
        )
        .await
    }

    pub async fn set_queue(&self, tracks: Value, index: i64) -> Result<ControlState> {
        self.state_req(
            reqwest::Method::POST,
            "/queue/set",
            Some(json!({ "tracks": tracks, "index": index })),
        )
        .await
    }

    pub async fn queue_jump(&self, index: usize) -> Result<ControlState> {
        self.state_req(
            reqwest::Method::POST,
            &format!("/queue/jump?i={index}"),
            None,
        )
        .await
    }

    pub async fn queue_remove(&self, index: usize) -> Result<ControlState> {
        self.state_req(
            reqwest::Method::POST,
            &format!("/queue/remove?i={index}"),
            None,
        )
        .await
    }

    pub async fn queue_move(&self, from: usize, to: usize) -> Result<ControlState> {
        self.state_req(
            reqwest::Method::POST,
            &format!("/queue/move?from={from}&to={to}"),
            None,
        )
        .await
    }

    pub async fn set_sleep_timer(&self, minutes: u32, end_of_track: bool) -> Result<ControlState> {
        let mut path = format!("/sleep?minutes={minutes}");
        if end_of_track {
            path.push_str("&eot=1");
        }
        self.state_req(reqwest::Method::POST, &path, None).await
    }

    pub async fn cancel_sleep_timer(&self) -> Result<ControlState> {
        self.state_req(reqwest::Method::POST, "/sleep?cancel=1", None)
            .await
    }

    pub async fn eq(&self) -> Result<EqState> {
        let b = self.raw(reqwest::Method::GET, "/eq", None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn set_eq(&self, query_params: &[(&str, &str)]) -> Result<EqState> {
        let encoded: String = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query_params)
            .finish();
        let b = self
            .raw(reqwest::Method::POST, &format!("/eq?{encoded}"), None)
            .await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn search(&self, q: &str) -> Result<Value> {
        let enc: String = form_urlencoded::byte_serialize(q.as_bytes()).collect();
        let b = self
            .raw(reqwest::Method::GET, &format!("/search?q={enc}"), None)
            .await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn playlists(&self) -> Result<Value> {
        let b = self.raw(reqwest::Method::GET, "/playlists", None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn history_recent(&self, n: Option<usize>) -> Result<Value> {
        let path = match n {
            Some(count) => format!("/history/recent?n={count}"),
            None => "/history/recent".to_string(),
        };
        let b = self.raw(reqwest::Method::GET, &path, None).await?;
        Ok(serde_json::from_slice(&b)?)
    }
}

fn normalize_base(addr: &str) -> String {
    let trimmed = addr.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

/// Configuration for [`ConnectHost`], combining HTTP control + LAN advertisement.
#[derive(Clone)]
pub struct HostConfig {
    pub control: ControlConfig,
    pub name: String,
    pub client: String,
    pub device: String,
    pub version: String,
}

/// Inbound Connect device: HTTP/SSE [`ControlServer`] paired with UDP [`Responder`].
pub struct ConnectHost {
    server: Arc<ControlServer>,
    responder: Option<Responder>,
    name: String,
    client: String,
    version: String,
    same_account_only: bool,
    has_account: bool,
}

impl ConnectHost {
    pub fn new(
        cfg: HostConfig,
        status: crate::server::StatusProvider,
        account: Option<crate::server::AccountProvider>,
        cmds: ControlCommands,
        eq: Option<EqBridge>,
        dz: Option<Arc<deezer_core::client::DeezerClient>>,
    ) -> Self {
        let device = if cfg.device.is_empty() {
            cfg.client.clone()
        } else {
            cfg.device.clone()
        };
        let same_account_only = cfg.control.same_account_only;
        let has_account = account.is_some();
        let server = Arc::new(ControlServer::new(cfg.control, status, account, cmds, dz));
        server.set_client_info(cfg.client.clone(), device);
        server.set_version(cfg.version.clone());
        if let Some(eq_bridge) = eq {
            server.set_eq(Some(eq_bridge));
        }
        Self {
            server,
            responder: None,
            name: cfg.name,
            client: cfg.client,
            version: cfg.version,
            same_account_only,
            has_account,
        }
    }

    pub fn server(&self) -> &Arc<ControlServer> {
        &self.server
    }

    pub fn addr(&self) -> String {
        self.server.addr()
    }

    /// Start the HTTP control endpoint and advertise on LAN UDP port `7655`.
    pub async fn start(&mut self) -> Result<()> {
        self.start_with_discovery_port(crate::discovery::DISCOVERY_PORT)
            .await
    }

    /// Start HTTP control endpoint and advertise on an explicit UDP discovery port.
    pub async fn start_with_discovery_port(&mut self, discovery_port: u16) -> Result<()> {
        if self.same_account_only && !self.has_account {
            return Err(ConnectError::InvalidConfig(
                "same_account_only requires an account provider".to_string(),
            ));
        }
        self.server.start().await?;
        let bound_addr = self.server.addr();
        let port = bound_addr
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(0);

        let srv_ref = Arc::clone(&self.server);
        let fallback_name = self.name.clone();
        let client_id = self.client.clone();
        let version = self.version.clone();
        let info: InfoProvider = Arc::new(move || {
            let live_name = srv_ref.account_name();
            AdvertiseInfo {
                name: if live_name.is_empty() {
                    fallback_name.clone()
                } else {
                    live_name
                },
                client: client_id.clone(),
                version: version.clone(),
            }
        });

        match Responder::advertise_on_port(info, port, discovery_port).await {
            Ok(resp) => {
                self.responder = Some(resp);
                Ok(())
            }
            Err(err) => Err(ConnectError::AdvertisePartial {
                addr: bound_addr,
                reason: err.to_string(),
            }),
        }
    }

    pub async fn close(&mut self) {
        if let Some(resp) = self.responder.take() {
            resp.close();
        }
        self.server.close().await;
    }
}
