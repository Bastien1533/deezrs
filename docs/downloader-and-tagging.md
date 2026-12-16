# Downloader, Templates & Metadata Tagging

**Files:** `crates/deezer-core/src/templates.rs`, `crates/deezer-core/src/tagger.rs`, `crates/deezer-core/src/downloader.rs`

Deemix-style local offline exporter defaulting to **`MP3_320`** (320 kbps `.mp3`), also supporting `MP3_128`, `FLAC`, and `FLAC_24`.

## Path Templates (`templates.rs`)

- Expands `%artist%`, `%artists%`, `%albumartist%`, `%album%`, `%title%`, `%tracknumber%` (zero-padded), `%discnumber%`, `%year%`, `%isrc%`, `%id%`, `%bitrate%`, `%explicit%`.
- `sanitize_component` replaces illegal filesystem chars (`<>:"/\|?*`, control chars), neutralizes Windows reserved names, prevents `..` path traversal per folder segment, and truncates safely on UTF-8 char boundaries (`truncate_utf8_safe`).

## Pure-Rust Tagging (`tagger.rs`, `lofty 0.26`)

- **Atomic writes:** Copies audio to a sibling `.tag-*.tmp` file, writes tags, and renames back so errors never corrupt audio.
- **MP3 (`ID3v2.4` UTF-8 + optional `ID3v1`):** `TIT2`, `TPE1`, `TPE2`, `TALB`, `TRCK`, `TPOS`, `TCON`, `TDRC`, `TSRC`, `TBPM`, `TPUB`, `TCOP`, `TLEN`, `TXXX` (`BARCODE`, `RELEASETYPE`, `MusicBrainz Album Type`, `REPLAYGAIN_TRACK_GAIN`, `EXPLICIT`, `ITUNESADVISORY`), `USLT`, `SYLT`, and `APIC` front cover (PNG/JPEG).
- **FLAC (`VorbisComments` + `PICTURE`):** Full Vorbis parity (multi-value `GENRE`, `REPLAYGAIN_TRACK_GAIN`, `LYRICS`, etc.) + `PictureType::CoverFront`.
- **Merge-safe retagger (`refresh_tags_merge`):** Updates only selected, non-empty `RetagFields` on existing `.mp3`/`.flac` files without touching embedded artwork or unrelated tags; supports `dry_run` previews.
- **Sidecars:** `.lrc` / `.txt` lyrics, folder `cover.jpg`, `.m3u8` playlist export, and `read_isrc` for ISRC duplicate skipping.

## Resilient Downloader & Manager (`downloader.rs`)

- **`download_stream_to_file`:** Streams CDN body through `StripeDecryptor`, resumes mid-body drops with HTTP `Range` + `If-Range` (up to 3 retries, 64 KiB progress reset), refreshes expired `403`/`410` URLs (up to 2 times, verifying identical stream identity), and enforces declared `Content-Length` (`DeezerError::ShortFile`).
- **`DownloadManager`:**
  - Enforces paid account (`PremiumRequired`) and refuses 30s clips (`PreviewOnly`).
  - Bounded concurrent worker pool (`Semaphore`, default 3), `broadcast::Receiver<DownloadEvent>` progress stream, and cooperative `CancellationToken`.
  - Atomic flow: write to unique `.part` file -> best-effort artwork/lyrics fetch -> `lofty` tagging -> atomic `fs::rename` -> optional sidecars.
  - Supports `OverwriteMode::{Skip, Overwrite, RefreshTags}` and single track, batch, album, playlist (strict pagination), and favorites downloads.
