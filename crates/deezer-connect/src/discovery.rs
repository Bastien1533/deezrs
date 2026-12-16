//! IPv4 UDP multicast + broadcast LAN discovery wire-compatible with Go
//! `OpenDeezer/internal/discovery`.
//!
//! - Group: `239.255.42.99:7655`
//! - Probe magic: `"OPENDEEZER_DISCOVER_v1"`
//! - Reply magic: `"OPENDEEZER_DEVICE_v1"`
//! - Security: responder only answers exact probes from LAN/loopback/link-local
//!   sources (`is_lan_ip`), never reflects to public IPs, and omits `user_id`.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockAddr, SockRef, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::error::Result;
use crate::protocol::{AdvertiseInfo, Device};

pub const DISCOVERY_PORT: u16 = 7655;
pub const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
pub const PROBE_MAGIC: &str = "OPENDEEZER_DISCOVER_v1";
pub const REPLY_MAGIC: &str = "OPENDEEZER_DEVICE_v1";
pub const MAX_PACKET: usize = 512;
pub const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Serialize, Deserialize)]
struct WireReply {
    magic: String,
    name: String,
    port: u16,
    #[serde(default)]
    client: String,
    #[serde(default)]
    version: String,
}

/// Callback invoked on every valid incoming discovery probe.
pub type InfoProvider = Arc<dyn Fn() -> AdvertiseInfo + Send + Sync>;

/// Returns true for loopback, RFC1918 private, RFC4193 ULA, or link-local IPs.
/// Public internet addresses return false so the responder cannot be abused as
/// a reflection amplifier.
pub fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

/// Running OpenDeezer Connect UDP discovery responder. Call `close()` on shutdown.
pub struct Responder {
    discovery_port: u16,
    stop_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Responder {
    /// Start advertising on standard UDP port `7655` (`DISCOVERY_PORT`).
    pub async fn advertise(info: InfoProvider, control_port: u16) -> Result<Self> {
        Self::advertise_on_port(info, control_port, DISCOVERY_PORT).await
    }

    /// Start advertising on an explicit UDP discovery port (`0` allocates an ephemeral port).
    pub async fn advertise_on_port(
        info: InfoProvider,
        control_port: u16,
        discovery_port: u16,
    ) -> Result<Self> {
        let (sock, actual_port) = bind_responder_socket(discovery_port)?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let shared_sock = Arc::new(tokio::sync::RwLock::new(Arc::new(sock)));
        let base_ips = local_ip_strings();

        let serve_sock = Arc::clone(&shared_sock);
        let serve_info = Arc::clone(&info);
        let mut serve_stop = stop_rx.clone();
        let serve_handle = tokio::spawn(async move {
            run_serve_loop(serve_sock, serve_info, control_port, &mut serve_stop).await;
        });

        let sup_sock = Arc::clone(&shared_sock);
        let mut sup_stop = stop_rx;
        let sup_handle = tokio::spawn(async move {
            run_supervisor(sup_sock, actual_port, base_ips, &mut sup_stop).await;
        });

        Ok(Self {
            discovery_port: actual_port,
            stop_tx,
            tasks: Mutex::new(vec![serve_handle, sup_handle]),
        })
    }

    pub fn discovery_port(&self) -> u16 {
        self.discovery_port
    }

    /// Stop serving and cancel background tasks.
    pub fn close(&self) {
        let _ = self.stop_tx.send(true);
        if let Ok(mut tasks) = self.tasks.lock() {
            for h in tasks.drain(..) {
                h.abort();
            }
        }
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.close();
    }
}

fn bind_responder_socket(discovery_port: u16) -> Result<(UdpSocket, u16)> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;

    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, discovery_port);
    socket.bind(&SockAddr::from(addr))?;
    socket.set_nonblocking(true)?;

    let std_sock: std::net::UdpSocket = socket.into();
    let actual_port = std_sock.local_addr()?.port();
    let tokio_sock = UdpSocket::from_std(std_sock)?;

    let mut joined_any = false;
    for iface_ip in local_ipv4_addrs() {
        if tokio_sock.join_multicast_v4(MULTICAST_GROUP, iface_ip).is_ok() {
            joined_any = true;
        }
    }
    if !joined_any {
        let _ = tokio_sock.join_multicast_v4(MULTICAST_GROUP, Ipv4Addr::UNSPECIFIED);
    }

    Ok((tokio_sock, actual_port))
}

async fn run_serve_loop(
    shared_sock: Arc<tokio::sync::RwLock<Arc<UdpSocket>>>,
    info: InfoProvider,
    control_port: u16,
    stop_rx: &mut watch::Receiver<bool>,
) {
    let mut buf = [0u8; MAX_PACKET];
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let sock = Arc::clone(&*shared_sock.read().await);
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return;
                }
            }
            res = sock.recv_from(&mut buf) => {
                match res {
                    Ok((n, src)) => {
                        if buf[..n] != *PROBE_MAGIC.as_bytes() || !is_lan_ip(src.ip()) {
                            continue;
                        }
                        let id = info();
                        let reply = WireReply {
                            magic: REPLY_MAGIC.to_string(),
                            name: id.name,
                            port: control_port,
                            client: id.client,
                            version: id.version,
                        };
                        if let Ok(payload) = serde_json::to_vec(&reply) {
                            let _ = sock.send_to(&payload, src).await;
                        }
                    }
                    Err(e) => {
                        debug!("discovery recv error: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn run_supervisor(
    shared_sock: Arc<tokio::sync::RwLock<Arc<UdpSocket>>>,
    discovery_port: u16,
    mut last_ips: Vec<String>,
    stop_rx: &mut watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(SUPERVISOR_INTERVAL);
    interval.tick().await;
    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return;
                }
            }
            _ = interval.tick() => {
                let current_ips = local_ip_strings();
                if ips_changed(&last_ips, &current_ips) {
                    match bind_responder_socket(discovery_port) {
                        Ok((new_sock, _)) => {
                            let mut g = shared_sock.write().await;
                            *g = Arc::new(new_sock);
                            last_ips = current_ips;
                            debug!(discovery_port, "rebound discovery socket after interface change");
                        }
                        Err(e) => {
                            warn!(discovery_port, "discovery rebind failed: {e}");
                        }
                    }
                }
            }
        }
    }
}

/// Multicast + broadcast + static-peer probe on default `DISCOVERY_PORT` (`7655`).
pub async fn discover(
    timeout: Duration,
    self_port: u16,
    static_peers: &[String],
) -> Result<Vec<Device>> {
    discover_on_port(timeout, self_port, DISCOVERY_PORT, static_peers).await
}

/// Discover devices probing an explicit UDP `discovery_port`.
pub async fn discover_on_port(
    timeout: Duration,
    self_port: u16,
    discovery_port: u16,
    static_peers: &[String],
) -> Result<Vec<Device>> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_broadcast(true)?;
    socket.set_multicast_ttl_v4(4)?;
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    socket.bind(&SockAddr::from(bind_addr))?;
    socket.set_nonblocking(true)?;

    let std_sock: std::net::UdpSocket = socket.into();
    let tx_std = std_sock.try_clone()?;
    let sock = Arc::new(UdpSocket::from_std(std_sock)?);

    let probe = PROBE_MAGIC.as_bytes().to_vec();
    let peers = static_peers.to_vec();

    // Send initial probe burst.
    send_probes(&sock, &tx_std, &probe, discovery_port, &peers).await;

    // Periodic 2s re-probe during longer scans.
    let sock_tx = Arc::clone(&sock);
    let probe_tx = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            send_probes(&sock_tx, &tx_std, &probe, discovery_port, &peers).await;
        }
    });

    let locals: HashSet<IpAddr> = local_ip_addrs().into_iter().collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut devices = Vec::new();
    let mut buf = [0u8; MAX_PACKET];
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            res = sock.recv_from(&mut buf) => {
                let Ok((n, src)) = res else {
                    break;
                };
                let Ok(rep) = serde_json::from_slice::<WireReply>(&buf[..n]) else {
                    continue;
                };
                if rep.magic != REPLY_MAGIC || rep.port == 0 {
                    continue;
                }
                if self_port != 0
                    && rep.port == self_port
                    && (src.ip().is_loopback() || locals.contains(&src.ip()))
                {
                    continue;
                }
                let addr = format!("{}:{}", src.ip(), rep.port);
                if !seen.insert(addr.clone()) {
                    continue;
                }
                let name = if rep.name.is_empty() {
                    addr.clone()
                } else {
                    rep.name
                };
                devices.push(Device {
                    name,
                    addr,
                    client: rep.client,
                    version: rep.version,
                });
            }
        }
    }

    probe_tx.abort();
    Ok(devices)
}

async fn send_probes(
    sock: &UdpSocket,
    tx_std: &std::net::UdpSocket,
    probe: &[u8],
    discovery_port: u16,
    static_peers: &[String],
) {
    let group_target = SocketAddr::new(IpAddr::V4(MULTICAST_GROUP), discovery_port);

    let mut sent_iface = false;
    for iface_ip in local_ipv4_addrs() {
        if SockRef::from(tx_std).set_multicast_if_v4(&iface_ip).is_ok() {
            let _ = sock.send_to(probe, group_target).await;
            sent_iface = true;
        }
    }
    if !sent_iface {
        let _ = sock.send_to(probe, group_target).await;
    }

    for bc in directed_broadcast_addrs() {
        let _ = sock
            .send_to(probe, SocketAddr::new(IpAddr::V4(bc), discovery_port))
            .await;
    }
    let _ = sock
        .send_to(
            probe,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), discovery_port),
        )
        .await;

    for peer in static_peers {
        let host = if let Ok(sa) = peer.parse::<SocketAddr>() {
            sa.ip().to_string()
        } else if let Some((h, p)) = peer.rsplit_once(':')
            && p.parse::<u16>().is_ok()
        {
            h.trim_matches(['[', ']']).to_string()
        } else {
            peer.clone()
        };
        let target_str = format!("{host}:{discovery_port}");
        if let Ok(mut addrs) = tokio::net::lookup_host(&target_str).await {
            for addr in addrs.by_ref() {
                if addr.is_ipv4() {
                    let _ = sock.send_to(probe, addr).await;
                    break;
                }
            }
        }
    }
}

pub fn ips_changed(old_ips: &[String], new_ips: &[String]) -> bool {
    if old_ips.len() != new_ips.len() {
        return true;
    }
    let old_set: HashSet<&str> = old_ips.iter().map(String::as_str).collect();
    new_ips.iter().any(|ip| !old_set.contains(ip.as_str()))
}

fn local_ip_addrs() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|iface| iface.ip())
        .collect()
}

fn local_ipv4_addrs() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some(v4.ip),
            _ => None,
        })
        .collect()
}

fn local_ip_strings() -> Vec<String> {
    local_ip_addrs().into_iter().map(|ip| ip.to_string()).collect()
}

fn directed_broadcast_addrs() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => v4.broadcast.or_else(|| {
                let ip = u32::from(v4.ip);
                let mask = u32::from(v4.netmask);
                Some(Ipv4Addr::from(ip | !mask))
            }),
            _ => None,
        })
        .collect()
}
