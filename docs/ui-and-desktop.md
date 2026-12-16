# GPUI UI & Desktop Application (`deezer-ui`, `desktop-app`)

## `crates/deezer-ui`
Pure GPUI `0.3.0` interface matching the official Deezer desktop look-and-feel without any OS-specific dependencies (`gpui_platform`, `souvlaki`, `directories`, `reqwest`, `openssl-sys` are excluded so future mobile hosts can share this crate).

- **`theme.rs`**: Official Deezer dark palette (`#000000` canvas, `#121216` sidebar/player chrome, `#1B1B20` cards/search pill/menus, `#9BA8FF` lavender Play circles/active accents, `#A238FF` Flow/Favourite violet) plus Light tokens and `EXPLICIT` / `MP3 320` / `FLAC` / `HiFi 24` badges.
- **`layout.rs`**: `Breakpoint` (`Compact < 720px`, `Medium 720..1080px`, `Expanded >= 1080px`), `44px` minimum touch targets on `Compact`, and `SafeAreaInsets`.
- **`platform.rs`**: `PlatformCapabilities` trait (`default_download_dir`, `cache_dir`, `reveal_in_folder`, `load_settings`, `save_settings`) and `UiSettings` (defaulting both stream and download quality to `MP3_320`), plus `MemoryPlatform` for tests.
- **`artwork.rs`**: Bounded LRU `ArtworkCache` (`128` entries / `36 MiB` decoded RGBA cap, `8` concurrent fetches) decoding off-thread into `Arc<RenderImage>` (`ImageSource::Render`) with right-sized CDN tiers (`120` / `250` / `500`), explicit `cx.drop_image` Metal GPU atlas eviction, and coalesced (`100 ms`) UI notifications.
- **`state.rs`**: Pure synchronous `AppModel` (queue progression, repeat/shuffle, volume/mute, EQ, downloads, auth error distinction, `NavHistory`, `Arc<Vec<_>>` library collections) + GPUI `AppStore` entity and isolated `PlaybackClock` entity so 200 ms `PositionTick`s only re-render `PlayerBarView` (unless `QueueOverlay` Lyrics tab is active).
- **`views/`**: Persistent 3-zone desktop shell + Compact 5-tab bottom bar (`shell.rs`), `HomeView` / `ExploreView` (`home.rs`), isolated `PlayerBarView` + `SoundPopover` (`player_bar.rs`), `AlbumDetailView` / `PlaylistDetailView` / `FavouriteTracksView` (`detail.rs`), `ArtistView` (`artist.rs`), virtualized Library grids (`library.rs`), `SearchView` (`search.rs`), Full-screen `QueueOverlayView` with virtualized queue, Synced Lyrics & 10-band EQ (`queue_overlay.rs`), Deemix-style `DownloadsView` (`downloads.rs`), `SettingsView` (`settings.rs`), and `LoginView` (`login.rs`). Uses GPUI `uniform_list` across track tables, downloads, sidebar playlists, queue list, and library grids.

## `crates/desktop-app` (`deezrs` binary)
- **`config.rs`**: `DesktopConfig` persisted atomically via `directories` (`ProjectDirs` + `UserDirs` audio folder) with `0o600` Unix permissions on `config.json` and resilient corrupt-file fallback; implements `PlatformCapabilities`.
- **`media_controls.rs`**: `souvlaki 0.9.3` OS media keys / Now Playing / MPRIS / SMTC bridge wrapped safely for graceful fallback when headless.
- **`main.rs`**: Launches a multi-threaded Tokio runtime, opens `MediaCache` + `AudioPlayer` (falling back to `NullOutput` if no audio hardware is present), runs `gpui_platform::application()` with `runtime_shaders`, and synchronizes `MediaControls` on the main UI thread.
