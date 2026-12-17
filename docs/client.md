# Async Deezer API Client

**File:** `crates/deezer-core/src/client.rs`

`DeezerClient` wraps `reqwest` (`rustls-tls`, no cookie jar — sends `Cookie: arl=...; sid=...` explicitly) with configurable `DeezerEndpoints` (real Deezer URLs by default; overridable for offline HTTP-mock tests).

## Authentication & Sessions

- **`login()`:** Serialized with `tokio::sync::Mutex`. Calls `gw-light.php?method=deezer.getUserData`, captures `Set-Cookie: sid`, `checkForm` (`api_token`), `USER_ID`, `OPTIONS.license_token`, and `can_hq`/`can_hifi` entitlements.
- **Family profiles:** When `set_profile_id(Some(id))` is set, calls `user.loginMulti` and reloads `getUserData` on the same `sid`. Commits the session atomically under `RwLock` only when complete; on `ProfileUnavailable`, keeps the default profile active and clears the selection.
- **Auto-relogin (`gw()`):** Automatically re-logs in once and retries when Deezer returns a stale `TOKEN` error envelope.

## Browse, Search & Library

- **Public REST (`api.deezer.com`):** `search` (4 concurrent sub-queries, tolerates up to 3 failing categories), `charts`, `album`, `album_tracks` (paginated), `track_rest`, `track_by_isrc`, `artist_top`, `artist_profile`, `search_podcasts`, `podcast_episodes`, `episode_meta`.
- **Gateway (`gw-light.php`):** `track`, `flow`, `flow_config` (`radio.getUserRadio` with `config_id` for Flow moods such as `happy`, `chill`, `motivation`, `melancholy`, `you_and_me`), `smart_tracklist` (`deezer.pageSmartTracklist`: `results.DATA` metadata with `PICTURES`-joined mosaic artwork URL + `results.SONGS.data` ordered tracks), `track_mix`, `artist_mix`, `favorites`, `playlists`, `playlist_tracks` (tolerant) / `playlist_tracks_strict` (strict for downloads), `lyrics`, `podcast_episode_stream`, `profiles`, and library writes (`add/remove_favorite_track`, `add/remove_from_playlist`, `create/rename/delete_playlist`).
- **`enrich_track_metadata`:** Best-effort merges `song.getData`, `/track/{id}`, and `/album/{id}` for complete tagging fields (UPC, label, genres, track total, record type, copyright).

## Stream Resolution (`prepare_stream`)

1. Fetches `song.getData` (`TRACK_TOKEN`, `GAIN`, `FALLBACK.SNG_ID`, `ISRC`, `FILESIZE_*`).
2. Builds format chain via `build_format_chain` (defaults to `MP3_320`).
3. Calls `POST media.deezer.com/v1/get_url` (retries transient `5xx`/`429`/network errors up to 3 times; one-shot `login()` on non-transient rejection).
4. Follows up to 3 `FALLBACK.SNG_ID` hops (cycle-checked) + optional `isrc_fallback` via `/track/isrc:{isrc}`.
5. Falls back to unencrypted 30s preview only when `allow_preview_fallback == true` (returns `Err(PreviewOnly)` for downloads).
6. `prepare_stream_cached` checks `MediaCache::get_meta_for_track` first for zero-network offline playback.
