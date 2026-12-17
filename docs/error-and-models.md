# Error Taxonomy & Domain Models

**Files:** `crates/deezer-core/src/error.rs`, `crates/deezer-core/src/models.rs`

## Error Taxonomy (`DeezerError`)

Callers distinguish failure classes without string matching:

- **`ArlExpired`** vs **`NoNetwork`**: Strictly mutually exclusive. Reachable Deezer rejecting the cookie (`checkForm == ""` or `USER_ID == 0`) yields `ArlExpired`; DNS/connect/timeout failures yield `NoNetwork` (via `DeezerError::from_reqwest`).
- **`NoFullMedia`** vs **`TrackUnavailable`**: Entitlement/geo rejection vs unplayable track (no full stream, no replacement, no preview, or `DATA_ERROR`).
- **Download gates:** `PremiumRequired` (Free account), `PreviewOnly` (refuses saving 30s clips), `PreferredBitrateNotFound` (when `bitrate_fallback == false`), `ShortFile { got, declared }`, `PartialDownload`, `Cancelled`.
- **Transient check (`is_transient()`):** True for `NoNetwork`, HTTP `429`, and HTTP `5xx` — retried without silently downgrading to a preview.

## Models & Format Selection

- **Default quality:** `AudioQuality` (`DownloadQuality`) and `MediaFormat` default to **`Mp3_320`** (320 kbps `.mp3`). Also supports `Mp3_128`, `Flac` (16-bit), and `Flac24` (24-bit up to 192 kHz).
- **`build_format_chain(...)`:**
  - Requests `FLAC_24` only when the track reports `FILESIZE_FLAC_24 > 0` (`FileSizes::has_hi_res()`) and the account has HiFi (`can_hifi`).
  - Never requests tiers the account isn't entitled to (Free accounts request `MP3_128`/`MP3_64`/`MP3_MISC`).
  - With `bitrate_fallback = false`, returns `PreferredBitrateNotFound` if the requested tier is absent.
- **Helpers:** `replay_gain_string(gain_db)` (`-(gain + 18.4)` formatted to 2 decimals + `" dB"`), `track_id_of(uri)`, `cover_url_from_md5(md5, size)`, `upgrade_artwork_url(url, size)`, `Lyrics::to_lrc()`.
- **Playback containers:** `Playlist` (user/library), `SmartTracklist` (read-only server-generated mix metadata from `deezer.pageSmartTracklist`; artwork built from the 4-MD5 `PICTURES` mosaic so thumbnails are not blank placeholders), `PlayContext` (`ctxt.t`/`ctxt.id` for `gw log.listen`).
