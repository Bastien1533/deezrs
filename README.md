# deezrs

An unofficial, pure-Rust desktop client for Deezer built with [GPUI](https://www.gpui.rs/).

> **Disclaimer:** `deezrs` is an **unofficial** client and is **not affiliated with, endorsed by, or connected to Deezer** in any way. All trademarks belong to their respective owners. Requires your own Deezer account.

---

## Screenshots

| Artist View | Queue | Synced Lyrics |
| :---: | :---: | :---: |
| ![Artist view](docs/screenshots/artist.png) | ![Queue view](docs/screenshots/queue.png) | ![Synced lyrics](docs/screenshots/lyrics.png) |

---

## Quick Start

### 1. Download & launch
Download the latest build for your platform from **Releases** and launch `deezrs`.

- **macOS:** Release builds are currently unsigned. If Gatekeeper blocks the app, run `xattr -cr /Applications/deezrs.app` after dragging it to Applications.
- **Windows:** Click **More info → Run anyway** on the SmartScreen prompt.
- **Linux (`.deb`):** Install with `sudo apt install ./deezrs-*.deb`.

Or, if you prefer to run from source (requires [Rust](https://rustup.rs/) `1.89+`):
```bash
cargo run -p desktop-app
```
*(You can also browse public Charts and local offline files without signing in.)*

### 2. Sign in with your Deezer ARL
1. Follow **[ARL.md](ARL.md)** to copy your `arl` cookie from [deezer.com](https://www.deezer.com).
2. Paste it into the **deezrs** login screen (or **Settings**) and press Enter.

Your ARL is stored locally in a private `arl.txt` file (only readable by your user account, never inside `config.json`). You can also pass it via the `DEEZER_ARL` environment variable.

### 3. Customize your setup
See **[SETTINGS.md](SETTINGS.md)** for a quick overview of audio quality, themes, offline downloads, cloud sync, and OpenDeezer Connect options.

---

## Features

- **Playback & Audio:** MP3 128/320, FLAC, and 24-bit Hi-Res FLAC streaming, 10-band EQ, ReplayGain, gapless playback, crossfade, and sleep timer.
- **Browse & Library:** Home dashboard (*Mixes inspired by...*, *Recently played*, *Flow* & moods), Explore & genre channels, Favourite tracks, Playlists (Public / Private / Collaborative), Albums, Artists, Podcasts, and Synced Lyrics.
- **Offline Downloads:** Deemix-style concurrent downloads (MP3 320 by default, up to FLAC 24-bit) with embedded tags, cover art, ReplayGain, and `.lrc` lyrics.
- **Sync & Remote Control:** Real-time Deezer queue sync, configurable cloud write-safety policy, and LAN OpenDeezer Connect support.
- **Themes:** Official Dark / Light and Rust Dark / Light.

---

## Special Thanks

Thanks to **[OpenDeezer](https://github.com/opendeezer/opendeezer)** for the original reference implementation and Connect protocol.

---

## For Developers

### Prerequisites
- Rust `1.89+` (2024 edition)
- Platform audio/GPU system libraries for `cpal` and `gpui` (macOS CoreAudio/Metal; Linux ALSA/PipeWire + Vulkan/Wayland/X11; Windows WASAPI/DirectX).

### Workspace Crates
| Crate | Role |
| :--- | :--- |
| `crates/deezer-core` | Pure-Rust Deezer GW/REST/Pipe client, ARL auth, Blowfish decryption, queue, cache, downloader & tagger (zero UI/OS dependencies). |
| `crates/deezer-audio` | Progressive stream source, `symphonia` decoder, `rubato` resampler, DSP, and `cpal` output. |
| `crates/deezer-connect` | LAN UDP multicast discovery and Axum HTTP/SSE OpenDeezer Connect server & client. |
| `crates/deezer-ui` | Shared GPUI component library, themes, artwork LRU cache, and views. |
| `crates/desktop-app` | Desktop binary (`deezrs`), `0600` config/ARL storage, and OS media controls (`souvlaki`). |

### Commands
```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps --open
```

## License

`MIT` — see [LICENSE](LICENSE).
