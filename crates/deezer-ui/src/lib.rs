//! Pure-GPUI cross-platform UI library for `deezrs` (no OS-specific crates).

pub mod artwork;
pub mod layout;
pub mod platform;
pub mod state;
pub mod theme;
pub mod views;

pub use layout::{Breakpoint, SafeAreaInsets};
pub use platform::{MemoryPlatform, PlatformCapabilities, UiSettings};
pub use state::{
    AppModel, AppStore, ArtistTab, AuthErrorKind, DownloadRow, DownloadsTab, MediaSyncSnapshot,
    NavHistory, NowPlayingTab, OverlayState, Route, SearchTab,
};
pub use theme::{ThemeMode, ThemeTokens};
pub use views::RootView;
