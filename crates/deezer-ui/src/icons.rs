//! Vector SVG icon primitives backed by `gpui-kit-assets` (Lucide icon set)
//! plus solid-fill media/heart variants matching the official Deezer desktop UI.

use std::borrow::Cow;

use gpui::{
    AnyElement, App, AssetSource, Hsla, IntoElement, Pixels, Radians, RenderOnce, SharedString,
    StyleRefinement, Styled, Transformation, Window, prelude::FluentBuilder as _, px, svg,
};
pub use gpui_kit_assets::{IconName, IconNamed};

macro_rules! define_catalog_icons {
    ($($variant:ident),* $(,)?) => {
        gpui_kit_assets::icon_assets!(pub CatalogIcons, [$($variant),*]);

        /// All Lucide catalog icons embedded via [`gpui_kit_assets::icon_assets!`].
        pub const USED_CATALOG_ICONS: &[IconName] = &[$(IconName::$variant),*];
    };
}

define_catalog_icons!(
    ArrowDown,
    ArrowUp,
    Cast,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    Clock,
    Compass,
    Disc3,
    Download,
    Ellipsis,
    Folder,
    Heart,
    House,
    ListMusic,
    ListPlus,
    ListStart,
    Lock,
    Mic,
    MicVocal,
    Minus,
    Music,
    PanelLeft,
    Pause,
    Pencil,
    Play,
    Plus,
    Radio,
    RefreshCw,
    Repeat,
    Repeat1,
    Search,
    Settings,
    ShieldAlert,
    Shuffle,
    SkipBack,
    SkipForward,
    SlidersVertical,
    Square,
    Trash,
    User,
    Volume1,
    Volume2,
    VolumeX,
    X,
);

/// Solid-fill Lucide-geometry SVG variants for active states and primary controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilledIcon {
    Heart,
    Play,
    Pause,
    Stop,
}

impl FilledIcon {
    pub const ALL: &'static [Self] = &[Self::Heart, Self::Play, Self::Pause, Self::Stop];

    pub const fn path_str(self) -> &'static str {
        match self {
            Self::Heart => "icons/heart-filled.svg",
            Self::Play => "icons/play-filled.svg",
            Self::Pause => "icons/pause-filled.svg",
            Self::Stop => "icons/stop-filled.svg",
        }
    }

    pub const fn svg_bytes(self) -> &'static [u8] {
        match self {
            Self::Heart => HEART_FILLED_SVG,
            Self::Play => PLAY_FILLED_SVG,
            Self::Pause => PAUSE_FILLED_SVG,
            Self::Stop => STOP_FILLED_SVG,
        }
    }
}

impl IconNamed for FilledIcon {
    fn path(self) -> SharedString {
        self.path_str().into()
    }
}

const HEART_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2 9.5a5.5 5.5 0 0 1 9.591-3.676.56.56 0 0 0 .818 0A5.49 5.49 0 0 1 22 9.5c0 2.29-1.5 4-3 5.5l-5.492 5.313a2 2 0 0 1-3 .019L5 15c-1.5-1.5-3-3.2-3-5.5" /></svg>"#;

const PLAY_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z" /></svg>"#;

const PAUSE_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="14" y="3" width="5" height="18" rx="1" /><rect x="5" y="3" width="5" height="18" rx="1" /></svg>"#;

const STOP_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2" /></svg>"#;

/// Embedded 128×128 PNG application icon served via [`AppAssets`].
pub const APP_ICON_PATH: &str = "icons/app-icon.png";
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon-128.png");

/// Unified application `AssetSource` serving solid-fill overrides, the app icon,
/// and the embedded Lucide subset.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if path == APP_ICON_PATH {
            return Ok(Some(Cow::Borrowed(APP_ICON_PNG)));
        }
        for filled in FilledIcon::ALL {
            if path == filled.path_str() {
                return Ok(Some(Cow::Borrowed(filled.svg_bytes())));
            }
        }
        CatalogIcons.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut paths = CatalogIcons.list(path)?;
        if APP_ICON_PATH.starts_with(path) {
            paths.push(APP_ICON_PATH.into());
        }
        for filled in FilledIcon::ALL {
            let p = filled.path_str();
            if p.starts_with(path) {
                paths.push(p.into());
            }
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Returns every SVG asset path registered by [`AppAssets`] (for tests/diagnostics).
pub fn all_registered_icon_paths() -> Vec<SharedString> {
    let mut paths: Vec<SharedString> = USED_CATALOG_ICONS.iter().map(|i| i.path()).collect();
    paths.extend(FilledIcon::ALL.iter().map(|i| i.path()));
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(debug_assertions)]
fn warn_missing_icon(path: &SharedString, cx: &App) {
    use std::{cell::RefCell, collections::HashSet};

    thread_local! {
        static CHECKED: RefCell<HashSet<SharedString>> = RefCell::default();
    }

    if path.is_empty() || !CHECKED.with(|c| c.borrow_mut().insert(path.clone())) {
        return;
    }
    match cx.asset_source().load(path) {
        Ok(Some(_)) => {}
        Ok(None) | Err(_) => {
            tracing::warn!(
                "icon `{path}` could not be loaded; register `.with_assets(deezer_ui::AppAssets)` on the GPUI application"
            );
        }
    }
}

/// Stateless SVG icon element modeled after `gpui-kit.com/component/icon/`.
#[derive(Clone, IntoElement)]
pub struct Icon {
    style: StyleRefinement,
    path: SharedString,
    text_color: Option<Hsla>,
    size_px: Option<Pixels>,
    transformation: Option<Transformation>,
}

impl Icon {
    pub fn new(icon: impl Into<Icon>) -> Self {
        icon.into()
    }

    pub fn filled(icon: FilledIcon) -> Self {
        Self::from_named(icon)
    }

    pub fn from_named(name: impl IconNamed) -> Self {
        Self {
            style: StyleRefinement::default(),
            path: name.path(),
            text_color: None,
            size_px: None,
            transformation: None,
        }
    }

    pub fn path(mut self, path: impl Into<SharedString>) -> Self {
        self.path = path.into();
        self
    }

    /// 12px icon (matches `gpui-kit` `.xsmall()`).
    pub fn xsmall(self) -> Self {
        self.with_size(px(12.0))
    }

    /// 14px icon (matches `gpui-kit` `.small()`).
    pub fn small(self) -> Self {
        self.with_size(px(14.0))
    }

    /// 16px icon (matches `gpui-kit` `.medium()`).
    pub fn medium(self) -> Self {
        self.with_size(px(16.0))
    }

    /// 24px icon (matches `gpui-kit` `.large()`).
    pub fn large(self) -> Self {
        self.with_size(px(24.0))
    }

    pub fn with_size(mut self, size: impl Into<Pixels>) -> Self {
        self.size_px = Some(size.into());
        self
    }

    pub fn has_size(&self) -> bool {
        self.size_px.is_some()
            || self.style.size.width.is_some()
            || self.style.size.height.is_some()
    }

    pub fn rotate(mut self, radians: impl Into<Radians>) -> Self {
        self.transformation = Some(Transformation::rotate(radians));
        self
    }

    pub fn transform(mut self, transformation: Transformation) -> Self {
        self.transformation = Some(transformation);
        self
    }

    /// Tint the SVG icon (accepts any `Into<Hsla>`, e.g. `theme.accent` or `gpui::Rgba`).
    pub fn color(mut self, color: impl Into<Hsla>) -> Self {
        self.text_color = Some(color.into());
        self
    }
}

impl From<IconName> for Icon {
    fn from(name: IconName) -> Self {
        Self::from_named(name)
    }
}

impl From<FilledIcon> for Icon {
    fn from(name: FilledIcon) -> Self {
        Self::from_named(name)
    }
}

impl Styled for Icon {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Icon {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        #[cfg(debug_assertions)]
        warn_missing_icon(&self.path, _cx);

        let text_size = window.text_style().font_size.to_pixels(window.rem_size());
        let color = self
            .text_color
            .or(self.style.text.color)
            .unwrap_or_else(|| window.text_style().color);
        let has_base_size =
            self.style.size.width.is_some() || self.style.size.height.is_some();

        svg()
            .map(|mut this| {
                *this.style() = self.style;
                this
            })
            .flex_shrink_0()
            .text_color(color)
            .when(!has_base_size && self.size_px.is_none(), |this| {
                this.size(text_size)
            })
            .when_some(self.size_px, |this, s| this.size(s))
            .path(self.path)
            .when_some(self.transformation, |this, tr| this.with_transformation(tr))
    }
}

impl From<Icon> for AnyElement {
    fn from(val: Icon) -> Self {
        val.into_any_element()
    }
}
