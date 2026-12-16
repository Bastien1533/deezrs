//! Embedded open-source UI and display typography (`Noto Sans` + `Carter One`).
//!
//! Static per-weight TTF files are embedded directly via `include_bytes!` so
//! desktop and future mobile targets render identical weights without depending
//! on system font installation.

use std::borrow::Cow;

use gpui::App;

/// Normal UI font family with full 400/500/600/700 static weight coverage.
pub const FONT_BODY: &str = "Noto Sans";

/// Playful display font family for brand wordmark, Flow hero, and big headings.
pub const FONT_DISPLAY: &str = "Carter One";

/// Embedded `(filename, bytes)` font faces registered on application startup.
pub const BUNDLED_FONTS: &[(&str, &[u8])] = &[
    (
        "NotoSans-Regular.ttf",
        include_bytes!("../assets/fonts/NotoSans-Regular.ttf"),
    ),
    (
        "NotoSans-Medium.ttf",
        include_bytes!("../assets/fonts/NotoSans-Medium.ttf"),
    ),
    (
        "NotoSans-SemiBold.ttf",
        include_bytes!("../assets/fonts/NotoSans-SemiBold.ttf"),
    ),
    (
        "NotoSans-Bold.ttf",
        include_bytes!("../assets/fonts/NotoSans-Bold.ttf"),
    ),
    (
        "CarterOne-Regular.ttf",
        include_bytes!("../assets/fonts/CarterOne-Regular.ttf"),
    ),
];

/// Register all bundled `Noto Sans` weights and `Carter One` display font with GPUI.
pub fn register_fonts(cx: &mut App) -> gpui::Result<()> {
    let fonts = BUNDLED_FONTS
        .iter()
        .map(|(_, bytes)| Cow::Borrowed(*bytes))
        .collect();
    cx.text_system().add_fonts(fonts)
}
