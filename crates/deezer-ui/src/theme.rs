//! Official Deezer desktop visual tokens (`theme.rs`).
//!
//! Colors and surfaces are modeled directly on the official Deezer desktop
//! screenshots (`#000000` main canvas, `#121216` sidebar/player chrome, `#1B1B20`
//! cards/menus/inputs, lavender-violet `#9BA8FF` / `#A238FF` primary play and
//! active accents). Includes Light mode tokens as well.

use deezer_core::models::MediaFormat;
use gpui::{AnyElement, IntoElement, ParentElement, Rgba, Styled, div, px, rgb};

/// User-selectable UI theme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// Complete design-system color palette.
#[derive(Debug, Clone, Copy)]
pub struct ThemeTokens {
    pub mode: ThemeMode,
    /// Main scrollable canvas (`#000000` in dark mode).
    pub bg_canvas: Rgba,
    /// Persistent sidebar & bottom player chrome (`#121216` in dark mode).
    pub bg_chrome: Rgba,
    /// Elevated card, search pill, and context menu background (`#1B1B20`).
    pub bg_surface: Rgba,
    /// Hover row / card hover state (`#25252C`).
    pub bg_hover: Rgba,
    /// Selected nav item / active chip (`#23232C`).
    pub bg_active: Rgba,
    /// Subtle divider hairlines (`#23232A`).
    pub border_subtle: Rgba,
    /// Strong borders & secondary controls (`#2F2F3A`).
    pub border_strong: Rgba,
    /// Official Deezer lavender-periwinkle primary play/active accent (`#9BA8FF`).
    pub accent: Rgba,
    /// Deezer Flow / Favourite tracks violet-purple accent (`#A238FF`).
    pub accent_violet: Rgba,
    /// Subtle tinted accent background.
    pub accent_soft: Rgba,
    /// Primary ink (`#FFFFFF` in dark mode).
    pub text_primary: Rgba,
    /// Secondary ink for artist names and metadata (`#A1A1AA`).
    pub text_secondary: Rgba,
    /// Muted ink for timestamps and column headers (`#6E6E78`).
    pub text_muted: Rgba,
    /// Contrasting text on lavender accent buttons (`#0D0D12`).
    pub text_on_accent: Rgba,
    pub danger: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
}

impl ThemeTokens {
    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            bg_canvas: rgb(0x000000),
            bg_chrome: rgb(0x121216),
            bg_surface: rgb(0x1B1B20),
            bg_hover: rgb(0x25252C),
            bg_active: rgb(0x23232C),
            border_subtle: rgb(0x23232A),
            border_strong: rgb(0x2F2F3A),
            accent: rgb(0x9BA8FF),
            accent_violet: rgb(0xA238FF),
            accent_soft: rgb(0x22243A),
            text_primary: rgb(0xFFFFFF),
            text_secondary: rgb(0xA1A1AA),
            text_muted: rgb(0x6E6E78),
            text_on_accent: rgb(0x0B0B10),
            danger: rgb(0xEF4444),
            success: rgb(0x22C55E),
            warning: rgb(0xF59E0B),
        }
    }

    pub fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            bg_canvas: rgb(0xFAFAFC),
            bg_chrome: rgb(0xF2F2F6),
            bg_surface: rgb(0xFFFFFF),
            bg_hover: rgb(0xE8E8EF),
            bg_active: rgb(0xE2E3F4),
            border_subtle: rgb(0xE4E4EA),
            border_strong: rgb(0xD0D0DB),
            accent: rgb(0x6D5BFF),
            accent_violet: rgb(0xA238FF),
            accent_soft: rgb(0xEAE8FF),
            text_primary: rgb(0x111118),
            text_secondary: rgb(0x52525E),
            text_muted: rgb(0x7C7C88),
            text_on_accent: rgb(0xFFFFFF),
            danger: rgb(0xDC2626),
            success: rgb(0x16A34A),
            warning: rgb(0xD97706),
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }
}

/// Format millisecond duration as `MM:SS` (or `H:MM:SS` when >= 1 hour).
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Format transfer byte rate (`KB/s` or `MB/s`).
pub fn format_speed_bps(bps: u64) -> String {
    if bps >= 1_048_576 {
        format!("{:.1} MB/s", bps as f64 / 1_048_576.0)
    } else if bps >= 1024 {
        format!("{} KB/s", bps / 1024)
    } else {
        format!("{bps} B/s")
    }
}

/// Short badge label for audio formats (`MP3 320`, `FLAC`, `HiFi 24`, etc.).
pub fn quality_badge_label(fmt: &MediaFormat) -> &'static str {
    match fmt {
        MediaFormat::Flac24 => "HiFi 24",
        MediaFormat::Flac => "FLAC",
        MediaFormat::Mp3_320 => "MP3 320",
        MediaFormat::Mp3_256 => "MP3 256",
        MediaFormat::Mp3_128 => "MP3 128",
        MediaFormat::Mp3_64 => "MP3 64",
        MediaFormat::Mp3Misc | MediaFormat::Other(_) => "MP3",
    }
}

/// Muted rectangular `E` / `EXPLICIT` badge matching the official Deezer screenshots.
pub fn explicit_badge(theme: &ThemeTokens, full_word: bool) -> AnyElement {
    let label = if full_word { "EXPLICIT" } else { "E" };
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(theme.bg_active)
        .border_1()
        .border_color(theme.border_strong)
        .text_size(px(10.0))
        .text_color(theme.text_secondary)
        .child(label)
        .into_any_element()
}

/// Audio quality badge (`MP3 320`, `FLAC`, `HiFi 24`).
pub fn quality_badge(theme: &ThemeTokens, label: impl Into<String>, hi_res: bool) -> AnyElement {
    let text_col = if hi_res {
        theme.accent
    } else {
        theme.text_secondary
    };
    div()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(theme.bg_surface)
        .border_1()
        .border_color(if hi_res {
            theme.accent
        } else {
            theme.border_strong
        })
        .text_size(px(10.0))
        .text_color(text_col)
        .child(label.into())
        .into_any_element()
}
