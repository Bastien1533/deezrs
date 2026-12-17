# Settings Guide

Everything in **Settings** is saved automatically to your local `config.json` (and your login token is stored separately in `arl.txt`).

## Account
- **ARL Login:** Paste your Deezer `arl` cookie to sign in, or browse charts / local downloads in guest/offline mode.
- **Family Profiles:** Switch between profiles on a Deezer Family account.

## Audio & Playback
- **Playback quality:** Choose between `MP3 128`, `MP3 320` (default), `FLAC`, or `FLAC 24-bit` (Hi-Res, when available).
- **Output device:** Pick a specific speaker/DAC or leave on the system default.
- **ReplayGain & Gapless:** Normalize volume across tracks and remove gaps between tracks.
- **Crossfade:** Smoothly blend the end of one track into the next.
- **Equalizer:** Enable the 10-band EQ, pick a preset, or adjust bands from the Queue/Now Playing overlay or bottom bar.

## Downloads
- **Default download quality:** Defaults to `MP3 320` (also supports `MP3 128`, `FLAC`, and `FLAC 24-bit`).
- **Fallbacks:** Automatically fall back to the next available quality or an alternative release of the same track if a track isn't available in your chosen format.
- **Folder & Tags:** Customize the download folder, folder/track naming templates, embedded cover art, and `.lrc` lyrics files in **Downloads** & **Settings**.

## Appearance
- **Theme:** Switch between `Official Dark`, `Official Light`, `Rust Dark`, and `Rust Light`.
- **Reduced motion:** Disable slide/fade UI animations.

## Sync & Listening History
- **Cloud queue sync:** Sync your active queue and playback state with other Deezer clients.
- **Library auto-sync:** Periodically refresh your playlists, favourites, and saved albums (plus pull interval).
- **Cloud modification policy:** Control whether `deezrs` asks before modifying your Deezer account (`Ask every time`), allows edits directly, or stays strictly `Read-only`.
- **Report listening history:** Enabled by default so tracks you listen to update your Deezer listening history and *Recently played*.

## OpenDeezer Connect
- **Remote control host:** Allow other OpenDeezer Connect clients on your local network to view and control playback, using account auth, a token, or a 6-digit pairing code.

## Config File Locations
- **macOS:** `~/Library/Application Support/deezrs/` (`arl.txt` & `config.json`)
- **Linux:** `~/.config/deezrs/`
- **Windows:** `%APPDATA%\deezrs\config\`
