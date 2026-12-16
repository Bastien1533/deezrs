//! Wire-compatible OpenDeezer Connect crate (`discovery`, `protocol`, `server`, `client`).
//!
//! Shares exact UDP discovery magic (`OPENDEEZER_DISCOVER_v1` / `OPENDEEZER_DEVICE_v1`),
//! HTTP/JSON + SSE routes, auth modes (`token`, `account`, `session`, `none`), CSRF
//! protections, and camelCase JSON DTOs with Go OpenDeezer.

pub mod client;
pub mod discovery;
pub mod error;
pub mod protocol;
pub mod server;

pub use client::{ConnectHost, HostConfig, RemoteClient};
pub use discovery::{
    DISCOVERY_PORT, MULTICAST_GROUP, PROBE_MAGIC, REPLY_MAGIC, Responder, discover,
    discover_on_port, is_lan_ip,
};
pub use error::{ConnectError, Result};
pub use protocol::{
    AdvertiseInfo, ConnectAccount, ControlEvent, ControlState, ControlTrack, Device, EqState,
    FinishedEvent, PairRequest, PairResponse, Whoami,
};
pub use server::{ControlCommands, ControlConfig, ControlServer, EqBridge};
