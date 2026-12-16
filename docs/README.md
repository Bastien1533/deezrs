# `deezrs` Documentation

Pure-Rust rewrite of OpenDeezer with a Deemix-style high-res `.mp3` (`MP3_320` default) & FLAC offline downloader.

## Workspace Layout & Invariants

- **`crates/deezer-core`** *(implemented — Milestone 1)*: Zero UI, zero OS-specific dependencies, zero OpenSSL/`aws-lc-sys` (`reqwest` with `rustls-tls`). All filesystem paths are injected by callers so desktop and future mobile hosts share this crate untouched.
- **`crates/deezer-audio`** *(implemented — Milestone 2)*: Pure-Rust `symphonia` (`MP3`/`FLAC`/`FLAC_24`) + `rubato` + `cpal` + lock-free RT DSP (`EqProcessor`, `AntiClickRamp`, gapless/crossfade, `SleepTimer`, `suspend(bool)`). Zero GPUI or C audio deps.
- **`crates/deezer-ui` & `crates/desktop-app`** *(implemented — Milestone 3)*: Official-Deezer-styled GPUI `0.3.0` UI (`deezer-ui`, zero OS crates) + cross-platform desktop entrypoint (`desktop-app`, `gpui_platform`, `souvlaki`, `directories`).
- **Upcoming crate:** `deezer-connect` (Milestone 4).

## Module Docs

| Doc | Source Files | Covers |
|---|---|---|
| [Error & Models](error-and-models.md) | `deezer-core/src/{error,models}.rs` | Error taxonomy, domain structs, `MP3_320` default, `build_format_chain` |
| [Blowfish Crypto](crypto.md) | `deezer-core/src/crypto.rs` | `BF_CBC_STRIPE` key derivation, streaming decryptor, Range offset |
| [Deezer API Client](client.md) | `deezer-core/src/client.rs` | ARL login, Family profiles, GW/REST APIs, `prepare_stream` |
| [Playback Queue](queue.md) | `deezer-core/src/queue.rs` | `PlayQueue`, repeat modes, Fisher-Yates shuffle, gapless peek |
| [Encrypted Media Cache](cache.md) | `deezer-core/src/cache.rs` | On-disk LRU ciphertext cache, crash recovery, `StreamMeta` |
| [Downloader, Templates & Tagging](downloader-and-tagging.md) | `deezer-core/src/{downloader,templates,tagger}.rs` | Deemix-style downloads, Range resume, `lofty` ID3v2.4/FLAC tags, retagger |
| [Audio Engine & DSP](audio-engine.md) | `deezer-audio/src/*.rs` | Progressive stream source, Symphonia/rubato decoder, lock-free DSP, `cpal`/`NullOutput`, `AudioPlayer` |
| [UI & Desktop App](ui-and-desktop.md) | `deezer-ui/src/*.rs`, `desktop-app/src/*.rs` | Official-Deezer GPUI theme/views, `AppStore`, `PlatformCapabilities`, `0600` config, `souvlaki` |
