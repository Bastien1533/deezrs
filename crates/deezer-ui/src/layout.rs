//! Responsive breakpoint classification and safe-area geometry.
//!
//! Designed so desktop (`Expanded` / `Medium`) matches the official Deezer
//! 3-zone desktop layout while narrow windows & future mobile (`Compact`) switch
//! cleanly to a bottom tab bar + `>=44px` hit targets + `SafeAreaInsets`.

/// Viewport width breakpoint classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakpoint {
    /// `< 720px` — Compact window or future phone (bottom tab bar + mini-player).
    Compact,
    /// `720px..1080px` — Narrow desktop or tablet (icon navigation rail).
    Medium,
    /// `>= 1080px` — Full desktop (224px persistent sidebar + player bar).
    Expanded,
}

impl Breakpoint {
    pub const COMPACT_MAX_WIDTH: f32 = 720.0;
    pub const MEDIUM_MAX_WIDTH: f32 = 1080.0;

    /// Classify viewport logical width into [`Breakpoint`].
    pub fn from_width(width_px: f32) -> Self {
        if !width_px.is_finite() || width_px < Self::COMPACT_MAX_WIDTH {
            Self::Compact
        } else if width_px < Self::MEDIUM_MAX_WIDTH {
            Self::Medium
        } else {
            Self::Expanded
        }
    }

    /// Minimum interactive hit target size in logical pixels (`44px` on mobile/compact).
    pub fn min_touch_target_px(self) -> f32 {
        match self {
            Self::Compact => 44.0,
            Self::Medium | Self::Expanded => 32.0,
        }
    }

    /// Preferred sidebar width (`0px` when hidden behind bottom tabs in Compact).
    pub fn sidebar_width_px(self, collapsed: bool) -> f32 {
        match self {
            Self::Compact => 0.0,
            Self::Medium => 72.0,
            Self::Expanded => {
                if collapsed {
                    72.0
                } else {
                    224.0
                }
            }
        }
    }

    /// Number of columns for card grids (Playlists, Albums, Artists).
    pub fn grid_columns(self, content_width_px: f32) -> usize {
        if self == Self::Compact {
            return 2;
        }
        let approx = ((content_width_px - 48.0) / 196.0).floor() as isize;
        approx.clamp(2, 7) as usize
    }
}

/// Platform safe-area insets (all zero on desktop; populated by iOS/Android notch/home-bar later).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SafeAreaInsets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

impl SafeAreaInsets {
    pub const fn new(top: f32, bottom: f32, left: f32, right: f32) -> Self {
        Self {
            top,
            bottom,
            left,
            right,
        }
    }

    pub fn sanitized(self) -> Self {
        Self {
            top: if self.top.is_finite() {
                self.top.max(0.0)
            } else {
                0.0
            },
            bottom: if self.bottom.is_finite() {
                self.bottom.max(0.0)
            } else {
                0.0
            },
            left: if self.left.is_finite() {
                self.left.max(0.0)
            } else {
                0.0
            },
            right: if self.right.is_finite() {
                self.right.max(0.0)
            } else {
                0.0
            },
        }
    }

    pub fn total_vertical(self) -> f32 {
        let s = self.sanitized();
        s.top + s.bottom
    }

    pub fn total_horizontal(self) -> f32 {
        let s = self.sanitized();
        s.left + s.right
    }

    /// Remaining usable viewport size after subtracting safe-area insets.
    pub fn usable_size(self, width: f32, height: f32) -> (f32, f32) {
        let s = self.sanitized();
        (
            (width - s.left - s.right).max(0.0),
            (height - s.top - s.bottom).max(0.0),
        )
    }
}
