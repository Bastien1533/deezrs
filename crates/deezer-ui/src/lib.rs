//! Pure-GPUI cross-platform UI library for `deezrs` (no OS-specific crates).

pub mod artwork;
pub mod layout;
pub mod platform;
pub mod state;
pub mod theme;
pub mod views;

pub use artwork::{
    ArtworkCache, ArtworkLookup, DEFAULT_ARTWORK_MAX_BYTES, DEFAULT_ARTWORK_MAX_ENTRIES,
    DEFAULT_DISK_THUMB_MAX_BYTES, DiskThumbCache, LruBudget, select_cover_tier,
};
pub use layout::{Breakpoint, SafeAreaInsets};
pub use platform::{MemoryPlatform, PlatformCapabilities, UiSettings};
pub use state::{
    AppModel, AppStore, ArtistTab, AuthErrorKind, DownloadRow, DownloadsTab, MediaSyncSnapshot,
    NavHistory, NowPlayingTab, OverlayState, PlaybackClock, Route, SearchTab,
};
pub use theme::{ThemeMode, ThemeTokens};
pub use views::RootView;
pub use views::player_bar::{PlayerBarLayout, slider_fraction};
