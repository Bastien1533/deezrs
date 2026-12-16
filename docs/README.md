# `deezrs` Documentation

Pure-Rust rewrite of OpenDeezer with a Deemix-style high-res `.mp3` (`MP3_320` default) & FLAC offline downloader.

## Workspace Layout & Invariants

- **`crates/deezer-core`** *(implemented — Milestone 1)*: Zero UI, zero OS-specific dependencies, zero OpenSSL/`aws-lc-sys` (`reqwest` with `rustls-tls`). All filesystem paths are injected by callers so desktop and future mobile hosts share this crate untouched.
- **Upcoming crates:** `deezer-audio` (Milestone 2), `deezer-ui` & `desktop-app` (Milestone 3), `deezer-connect` (Milestone 4).

## Module Docs (`crates/deezer-core`)

| Doc | Source Files | Covers |
|---|---|---|
| [Error & Models](error-and-models.md) | `error.rs`, `models.rs` | Error taxonomy, domain structs, `MP3_320` default, `build_format_chain` |
| [Blowfish Crypto](crypto.md) | `crypto.rs` | `BF_CBC_STRIPE` key derivation, streaming decryptor, Range offset |
| [Deezer API Client](client.md) | `client.rs` | ARL login, Family profiles, GW/REST APIs, `prepare_stream` |
| [Playback Queue](queue.md) | `queue.rs` | `PlayQueue`, repeat modes, Fisher-Yates shuffle, gapless peek |
| [Encrypted Media Cache](cache.md) | `cache.rs` | On-disk LRU ciphertext cache, crash recovery, `StreamMeta` |
| [Downloader, Templates & Tagging](downloader-and-tagging.md) | `downloader.rs`, `templates.rs`, `tagger.rs` | Deemix-style downloads, Range resume, `lofty` ID3v2.4/FLAC tags, retagger |
