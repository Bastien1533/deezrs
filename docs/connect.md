# OpenDeezer Connect (`crates/deezer-connect`)

**Files:** `crates/deezer-connect/src/{discovery,protocol,server,client,error}.rs`

Pure-Rust LAN discovery and HTTP/JSON + SSE playback control protocol wire-compatible with Go `OpenDeezer/internal/discovery` and `OpenDeezer/internal/control`.

## Modules

- **`discovery.rs`**: IPv4 UDP multicast (`239.255.42.99:7655`) + directed/limited broadcast + static unicast peer discovery using `"OPENDEEZER_DISCOVER_v1"` probes and `"OPENDEEZER_DEVICE_v1"` JSON replies (`SO_REUSEADDR`/`SO_REUSEPORT`), self-port filtering, LAN/loopback/link-local source validation (`is_lan_ip`), and a 30s interface-change rebind supervisor.
- **`protocol.rs`**: Exact camelCase wire DTOs (`Device`, `Whoami`, `ControlState`, `ControlTrack`, `EqState`, `FinishedEvent`, `ControlEvent`, `PairRequest`, `PairResponse`).
- **`server.rs`**: Axum `0.8.9` HTTP/JSON + SSE `ControlServer` supporting all 4 auth modes (`token`, `account`, `session` w/ 6-digit single-use 5-min TTL + per-IP/global lockout, and loopback-only `none` w/ fail-closed off-loopback guard), `Host` DNS-rebinding protection, `Origin` CSRF guard, coalesced SSE state updates + edge-triggered `finished` delivery (`/events`), and full route parity (`/whoami`, `/status`, `/events`, `/eq`, `/playpause`, `/next`, `/prev`, `/stop`, `/restart`, `/repeat`, `/shuffle`, `/seek`, `/volume`, `/sleep`, `/play/*`, `/queue/*`, `/search`, `/playlists`, `/history/recent`).
- **`client.rs`**: Async `RemoteClient` (`reqwest` w/ `rustls-tls`, SSE event stream reader) and `ConnectHost` facade pairing `ControlServer` + `Responder`.
