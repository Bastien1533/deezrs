//! Pure-GPUI cross-platform UI library for `deezrs` (no OS-specific crates).

pub mod artwork;
pub mod fonts;
pub mod icons;
pub mod layout;
pub mod platform;
pub mod state;
pub mod theme;
pub mod views;

pub use artwork::{
    ArtworkCache, ArtworkLookup, DEFAULT_ARTWORK_MAX_BYTES, DEFAULT_ARTWORK_MAX_ENTRIES,
    DEFAULT_DISK_THUMB_MAX_BYTES, DiskThumbCache, LruBudget, select_cover_tier,
};
pub use fonts::{BUNDLED_FONTS, FONT_BODY, FONT_DISPLAY, register_fonts};
pub use icons::{
    APP_ICON_PATH, AppAssets, CatalogIcons, FilledIcon, Icon, IconName, all_registered_icon_paths,
};
pub use layout::{Breakpoint, SafeAreaInsets};
pub use platform::{CloudWritePolicy, MemoryPlatform, PlatformCapabilities, UiSettings};
pub use state::{
    AppModel, AppStore, ArtistTab, AuthErrorKind, CloudWriteAction, CloudWriteGateOutcome,
    DownloadRow, DownloadsTab, MediaSyncSnapshot, NavHistory, NowPlayingTab, OverlayState,
    PlaybackClock, Route, SearchTab, SortDir, TrackListScope, TrackSort, TrackSortKey,
    apply_track_sort_and_filter,
};
pub use theme::{ThemeMode, ThemePreset, ThemeTokens, format_added_date};
pub use views::RootView;
pub use views::player_bar::{PlayerBarLayout, slider_fraction};
