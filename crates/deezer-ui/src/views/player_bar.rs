//! Official Deezer persistent bottom PlayerBar (`~76px`, `#121216`) +
//! Compact mobile MiniPlayer + interactive Sound & EQ Popover.
//!
//! Focus areas: Play / Pause / Stop / Previous / Next / Shuffle / Repeat (`Off`/`All`/`One`),
//! scrubbable track progress bar, Volume slider + Mute + Output device + 10-Band EQ +
//! Sleep Timer, Quality badge (`MP3 320` / `FLAC` / `HiFi 24`), and full-screen Queue toggle.

use std::cell::Cell;
use std::rc::Rc;

use deezer_audio::dsp::{EQ_FREQS, EqPreset};
use deezer_audio::player::PlaybackState;
use deezer_core::queue::RepeatMode;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Bounds, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    px, relative,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::state::{AppStore, NowPlayingTab, OverlayState};
use crate::theme::{ThemeTokens, format_duration_ms, quality_badge, quality_badge_label};
use crate::views::RootView;
use crate::views::components::{accent_play_circle, cover_box, icon_button, pill_button};

/// Map a window pointer X coordinate onto `[0.0, 1.0]` for a slider's painted horizontal bounds.
pub fn slider_fraction(click_x: f32, bar_left: f32, bar_width: f32) -> f32 {
    if !click_x.is_finite() || !bar_left.is_finite() || !bar_width.is_finite() || bar_width <= 0.0
    {
        return 0.0;
    }
    ((click_x - bar_left) / bar_width).clamp(0.0, 1.0)
}

/// Responsive layout parameters for the desktop / medium bottom PlayerBar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerBarLayout {
    pub padding_x: f32,
    pub col_gap: f32,
    pub cover_size: f32,
    pub left_col_w: f32,
    pub right_col_w: Option<f32>,
    pub show_lyrics_btn: bool,
    pub show_source_badge: bool,
    pub show_quality_badge: bool,
    pub show_volume_slider: bool,
    pub volume_slider_w: f32,
    pub compact_transport: bool,
}

impl PlayerBarLayout {
    pub fn for_width(viewport_width: f32) -> Self {
        let w = if viewport_width.is_finite() {
            viewport_width.max(320.0)
        } else {
            1080.0
        };
        let is_expanded = w >= 1080.0;
        let left_col_w = if is_expanded {
            (w * 0.23).clamp(220.0, 300.0)
        } else {
            (w * 0.24).clamp(150.0, 220.0)
        };
        Self {
            padding_x: if is_expanded { 16.0 } else { 12.0 },
            col_gap: if is_expanded { 16.0 } else { 10.0 },
            cover_size: if w < 960.0 { 42.0 } else { 48.0 },
            left_col_w,
            right_col_w: is_expanded.then(|| left_col_w.max(250.0)),
            show_lyrics_btn: w >= 940.0,
            show_source_badge: w >= 1040.0,
            show_quality_badge: w >= 900.0,
            show_volume_slider: w >= 820.0,
            volume_slider_w: if is_expanded { 88.0 } else { 64.0 },
            compact_transport: w < 880.0,
        }
    }
}

/// Isolated bottom PlayerBar entity so 200 ms `PlaybackClock` position ticks
/// never force `RootView` or active album/playlist/library lists to re-render.
pub struct PlayerBarView {
    store: Entity<AppStore>,
    seek_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl PlayerBarView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let clock = store.read(cx).playback_clock.clone();
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&clock, |_, _, cx| cx.notify()).detach();
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        Self {
            store,
            seek_bounds: Rc::new(Cell::new(None)),
            vol_bounds: Rc::new(Cell::new(None)),
        }
    }
}

impl Render for PlayerBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width_px = f32::from(window.viewport_size().width).max(320.0);
        let bp = Breakpoint::from_width(width_px);
        let theme = ThemeTokens::for_preset(self.store.read(cx).model.theme_preset());
        render_player_bar(
            bp,
            width_px,
            &theme,
            &self.store,
            &self.seek_bounds,
            &self.vol_bounds,
            cx,
        )
    }
}

/// Render the persistent bottom PlayerBar (`76px` on Expanded/Medium; compact MiniPlayer on Compact).
pub fn render_player_bar<V: 'static>(
    bp: Breakpoint,
    viewport_width: f32,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    seek_bounds: &Rc<Cell<Option<Bounds<Pixels>>>>,
    vol_bounds: &Rc<Cell<Option<Bounds<Pixels>>>>,
    cx: &mut Context<V>,
) -> AnyElement {
    let (
        cur_title,
        cur_artist,
        cur_art,
        current_track,
        state,
        pos_ms,
        dur_ms,
        volume,
        muted,
        repeat,
        shuffle,
        is_fav,
        format_label,
        hi_res,
        source_label,
        overlay_eq,
        queue_open,
        connect_highlight,
    ) = {
        let s = store.read(cx);
        let clk = s.playback_clock.read(cx);
        let (
            cur_track_title,
            cur_track_artist,
            cur_track_art,
            track_for_fav,
            is_fav,
            repeat,
            shuffle,
            volume,
            connect_active,
        ) = if let Some(ref rs) = s.model.connect_remote_state {
            let rt = rs.track.as_ref();
            let rep = match rs.repeat.as_str() {
                "all" => RepeatMode::All,
                "one" => RepeatMode::One,
                _ => RepeatMode::Off,
            };
            (
                rt.map(|t| t.title.clone()),
                rt.map(|t| t.artist.clone()),
                rt.map(|t| t.artwork_url.clone()).unwrap_or_default(),
                None,
                false,
                rep,
                rs.shuffle,
                (rs.volume as f32).clamp(0.0, 1.0),
                true,
            )
        } else {
            let cur = s.model.queue.current().cloned();
            let is_fav = cur
                .as_ref()
                .is_some_and(|t| s.model.favorite_ids.contains(&t.id));
            (
                cur.as_ref().map(|t| t.name.clone()),
                cur.as_ref().map(|t| t.artist_line()),
                cur.as_ref().map(|t| t.artwork_url.clone()).unwrap_or_default(),
                cur,
                is_fav,
                s.model.queue.repeat(),
                s.model.queue.is_shuffled(),
                s.model.volume,
                s.model.connect_active_device.is_some(),
            )
        };
        let fmt = s.model.current_format.as_ref();
        let label = fmt.map(quality_badge_label).unwrap_or("MP3 320").to_string();
        let hi_res = fmt.is_some_and(|f| f.is_hi_res());
        (
            cur_track_title,
            cur_track_artist,
            cur_track_art,
            track_for_fav,
            clk.playback_state,
            clk.position_ms,
            clk.duration_ms,
            volume,
            s.model.muted,
            repeat,
            shuffle,
            is_fav,
            label,
            hi_res,
            s.model.current_source_label.clone(),
            matches!(s.model.overlay, OverlayState::SoundPopover),
            matches!(s.model.overlay, OverlayState::QueueOverlay(_))
                || s.model.queue_sync_conflict_device.is_some(),
            matches!(s.model.overlay, OverlayState::ConnectPicker) || connect_active,
        )
    };

    let is_playing = matches!(state, PlaybackState::Playing | PlaybackState::Loading);
    let progress = if dur_ms > 0 {
        (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    if bp == Breakpoint::Compact {
        let store_open = store.clone();
        let store_toggle = store.clone();
        let store_next = store.clone();
        let store_stop = store.clone();
        return div()
            .h(px(62.0))
            .w_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .px(px(12.0))
            .bg(theme.bg_chrome)
            .font_family(theme.font_body)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .id("mini-open-np")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_open.update(cx, |s, cx| {
                            s.toggle_queue_overlay(NowPlayingTab::Artwork, cx);
                        });
                    })
                    .child(cover_box(
                        &cur_art,
                        42.0,
                        6.0,
                        cur_title.as_deref().unwrap_or("♪"),
                        theme,
                        store,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(
                                        cur_title
                                            .clone()
                                            .unwrap_or_else(|| "Nothing playing".into()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_secondary)
                                    .truncate()
                                    .child(
                                        cur_artist
                                            .clone()
                                            .unwrap_or_else(|| "deezrs · MP3 320".into()),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        icon_button("mini-stop", FilledIcon::Stop, 44.0, false, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_stop.update(cx, |s, cx| s.stop(cx));
                            }),
                    )
                    .child(
                        accent_play_circle("mini-play", 44.0, is_playing, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_toggle.update(cx, |s, cx| s.toggle_play_pause(cx));
                            }),
                    )
                    .child(
                        icon_button("mini-next", IconName::SkipForward, 44.0, false, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_next.update(cx, |s, cx| s.next_track(cx));
                            }),
                    ),
            )
            .into_any_element();
    }

    let layout = PlayerBarLayout::for_width(viewport_width);

    let store_open_np = store.clone();
    let store_fav = store.clone();
    let store_shuf = store.clone();
    let store_prev = store.clone();
    let store_play = store.clone();
    let store_stop = store.clone();
    let store_next = store.clone();
    let store_rep = store.clone();
    let store_seek = store.clone();
    let store_seek_drag = store.clone();
    let store_queue = store.clone();
    let store_mute = store.clone();
    let store_vol = store.clone();
    let store_vol_drag = store.clone();
    let store_sound = store.clone();
    let store_connect = store.clone();
    let store_lyr = store.clone();

    let seek_bounds_paint = Rc::clone(seek_bounds);
    let seek_bounds_down = Rc::clone(seek_bounds);
    let seek_bounds_move = Rc::clone(seek_bounds);
    let vol_bounds_paint = Rc::clone(vol_bounds);
    let vol_bounds_down = Rc::clone(vol_bounds);
    let vol_bounds_move = Rc::clone(vol_bounds);

    let track_for_fav = current_track.clone();
    let repeat_icon = match repeat {
        RepeatMode::One => IconName::Repeat1,
        RepeatMode::Off | RepeatMode::All => IconName::Repeat,
    };

    div()
        .h(px(76.0))
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(layout.padding_x))
        .bg(theme.bg_chrome)
        .font_family(theme.font_body)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(layout.col_gap))
        // LEFT: Artwork + Track Title + Artist + Heart + optional Lyrics
        .child(
            div()
                .w(px(layout.left_col_w))
                .flex_shrink_0()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(if layout.compact_transport { 8.0 } else { 12.0 }))
                .child(
                    div()
                        .id("pb-open-queue")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_open_np.update(cx, |s, cx| {
                                s.toggle_queue_overlay(NowPlayingTab::Artwork, cx);
                            });
                        })
                        .child(cover_box(
                            &cur_art,
                            layout.cover_size,
                            6.0,
                            cur_title.as_deref().unwrap_or("♪"),
                            theme,
                            store,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(
                                    cur_title
                                        .unwrap_or_else(|| "Select a track".into()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .truncate()
                                .child(
                                    cur_artist
                                        .unwrap_or_else(|| "OpenDeezer Rust Engine".into()),
                                ),
                        ),
                )
                .child(
                    icon_button(
                        "pb-fav",
                        if is_fav {
                            Icon::filled(FilledIcon::Heart)
                        } else {
                            Icon::new(IconName::Heart)
                        },
                        28.0,
                        is_fav,
                        theme,
                    )
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if let Some(t) = track_for_fav.clone() {
                            store_fav.update(cx, |s, cx| s.toggle_favorite(t, cx));
                        }
                    }),
                )
                .when(layout.show_lyrics_btn, |row| {
                    row.child(
                        icon_button("pb-lyrics", IconName::MicVocal, 28.0, false, theme)
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_lyr.update(cx, |s, cx| {
                                    s.toggle_queue_overlay(NowPlayingTab::Lyrics, cx);
                                });
                            }),
                    )
                }),
        )
        // CENTER: Transport buttons (Shuffle, Prev, Play/Pause, Stop, Next, Repeat) + Seek bar
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .max_w(px(640.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(if layout.compact_transport { 4.0 } else { 10.0 }))
                        .child(
                            icon_button("pb-shuffle", IconName::Shuffle, 28.0, shuffle, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_shuf.update(cx, |s, cx| s.toggle_shuffle(cx));
                                }),
                        )
                        .child(
                            icon_button("pb-prev", IconName::SkipBack, 28.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_prev.update(cx, |s, cx| s.prev_track(cx));
                                }),
                        )
                        .child(
                            accent_play_circle("pb-play", 36.0, is_playing, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_play.update(cx, |s, cx| s.toggle_play_pause(cx));
                                }),
                        )
                        .child(
                            icon_button(
                                "pb-stop",
                                Icon::filled(FilledIcon::Stop).xsmall(),
                                28.0,
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_stop.update(cx, |s, cx| s.stop(cx));
                            }),
                        )
                        .child(
                            icon_button("pb-next", IconName::SkipForward, 28.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_next.update(cx, |s, cx| s.next_track(cx));
                                }),
                        )
                        .child(
                            icon_button(
                                "pb-repeat",
                                repeat_icon,
                                28.0,
                                repeat != RepeatMode::Off,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_rep.update(cx, |s, cx| s.cycle_repeat(cx));
                            }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when(layout.show_source_badge && !source_label.is_empty(), |row| {
                            row.child(
                                div()
                                    .max_w(px(120.0))
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(theme.bg_surface)
                                    .text_size(px(10.0))
                                    .text_color(theme.text_secondary)
                                    .truncate()
                                    .child(source_label),
                            )
                        })
                        .child(
                            div()
                                .w(px(36.0))
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .text_right()
                                .child(format_duration_ms(pos_ms)),
                        )
                        .child(
                            div()
                                .on_children_prepainted(move |bounds, _, _| {
                                    if let Some(track_bounds) = bounds.first().copied() {
                                        seek_bounds_paint.set(Some(track_bounds));
                                    }
                                })
                                .id("pb-seek-track")
                                .group("pb-seek")
                                .relative()
                                .flex_1()
                                .min_w(px(48.0))
                                .h(px(18.0))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                                    if let Some(b) = seek_bounds_down.get()
                                        && dur_ms > 0
                                    {
                                        let w: f32 = b.size.width.into();
                                        let frac =
                                            slider_fraction(ev.position.x.into(), b.origin.x.into(), w);
                                        let target = (dur_ms as f32 * frac).round() as u64;
                                        store_seek.update(cx, |s, cx| s.seek_ms(target, cx));
                                    }
                                })
                                .on_mouse_move(move |ev, _, cx| {
                                    if ev.pressed_button == Some(MouseButton::Left)
                                        && let Some(b) = seek_bounds_move.get()
                                        && dur_ms > 0
                                    {
                                        let w: f32 = b.size.width.into();
                                        let frac =
                                            slider_fraction(ev.position.x.into(), b.origin.x.into(), w);
                                        let target = (dur_ms as f32 * frac).round() as u64;
                                        store_seek_drag.update(cx, |s, cx| s.seek_ms(target, cx));
                                    }
                                })
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.0))
                                        .group_hover("pb-seek", |s| s.h(px(6.0)))
                                        .rounded(px(3.0))
                                        .bg(theme.border_strong)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .w(relative(progress))
                                                .h_full()
                                                .rounded(px(3.0))
                                                .bg(theme.accent),
                                        ),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(4.0))
                                        .left(relative(progress))
                                        .ml(px(-5.0))
                                        .w(px(10.0))
                                        .h(px(10.0))
                                        .rounded(px(5.0))
                                        .bg(theme.text_primary)
                                        .opacity(0.0)
                                        .group_hover("pb-seek", |s| s.opacity(1.0)),
                                ),
                        )
                        .child(
                            div()
                                .w(px(36.0))
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format_duration_ms(dur_ms)),
                        ),
                ),
        )
        // RIGHT: Quality badge + Queue toggle + Mute + Volume slider + Sound/EQ Popover
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(if layout.compact_transport { 6.0 } else { 10.0 }))
                .when_some(layout.right_col_w, |el, w| el.w(px(w)))
                .when(layout.show_quality_badge, |row| {
                    row.child(quality_badge(theme, format_label, hi_res))
                })
                .child(
                    icon_button("pb-queue-btn", IconName::ListMusic, 30.0, queue_open, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_queue.update(cx, |s, cx| {
                                s.toggle_queue_overlay(NowPlayingTab::Artwork, cx);
                            });
                        }),
                )
                .child(
                    icon_button(
                        "pb-mute",
                        if muted || volume <= 0.001 {
                            IconName::VolumeX
                        } else if volume < 0.5 {
                            IconName::Volume1
                        } else {
                            IconName::Volume2
                        },
                        28.0,
                        muted,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_mute.update(cx, |s, cx| s.toggle_mute(cx));
                    }),
                )
                .when(layout.show_volume_slider, |row| {
                    row.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(slider_bounds) = bounds.first().copied() {
                                    vol_bounds_paint.set(Some(slider_bounds));
                                }
                            })
                            .id("pb-vol-slider")
                            .group("pb-vol")
                            .relative()
                            .w(px(layout.volume_slider_w))
                            .h(px(18.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                                if let Some(b) = vol_bounds_down.get() {
                                    let w: f32 = b.size.width.into();
                                    let frac = slider_fraction(
                                        ev.position.x.into(),
                                        b.origin.x.into(),
                                        w,
                                    );
                                    store_vol.update(cx, |s, cx| s.set_volume(frac, cx));
                                }
                            })
                            .on_mouse_move(move |ev, _, cx| {
                                if ev.pressed_button == Some(MouseButton::Left)
                                    && let Some(b) = vol_bounds_move.get()
                                {
                                    let w: f32 = b.size.width.into();
                                    let frac = slider_fraction(
                                        ev.position.x.into(),
                                        b.origin.x.into(),
                                        w,
                                    );
                                    store_vol_drag.update(cx, |s, cx| s.set_volume(frac, cx));
                                }
                            })
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.0))
                                    .group_hover("pb-vol", |s| s.h(px(6.0)))
                                    .rounded(px(3.0))
                                    .bg(theme.border_strong)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .w(relative(volume.clamp(0.0, 1.0)))
                                            .h_full()
                                            .rounded(px(3.0))
                                            .bg(theme.text_primary),
                                    ),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(4.0))
                                    .left(relative(volume.clamp(0.0, 1.0)))
                                    .ml(px(-5.0))
                                    .w(px(10.0))
                                    .h(px(10.0))
                                    .rounded(px(5.0))
                                    .bg(theme.text_primary)
                                    .opacity(0.0)
                                    .group_hover("pb-vol", |s| s.opacity(1.0)),
                            ),
                    )
                })
                .child(
                    icon_button("pb-connect", IconName::Cast, 30.0, connect_highlight, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_connect.update(cx, |s, cx| s.open_connect_picker(cx));
                        }),
                )
                .child(
                    icon_button(
                        "pb-sound-pop",
                        IconName::SlidersVertical,
                        30.0,
                        overlay_eq,
                        theme,
                    )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_sound.update(cx, |s, cx| {
                                s.model.overlay = match s.model.overlay {
                                    OverlayState::SoundPopover => OverlayState::None,
                                    _ => OverlayState::SoundPopover,
                                };
                                if matches!(s.model.overlay, OverlayState::SoundPopover) {
                                    s.model.audio_devices = s.player.devices().unwrap_or_default();
                                }
                                cx.notify();
                            });
                        }),
                ),
        )
        .into_any_element()
}

/// Anchored Sound, 10-Band EQ, Output Device & Sleep Timer popover (`PlayerBar` right button).
pub fn render_sound_popover(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (eq_cfg, devices, selected_dev, volume, rg_on, sleep_label) = {
        let s = store.read(cx);
        (
            s.model.eq_config,
            s.model.audio_devices.clone(),
            s.model.settings.output_device.clone(),
            s.model.volume,
            s.model.settings.replay_gain,
            s.model.sleep_timer_label.clone(),
        )
    };

    let store_close = store.clone();
    let store_eq_on = store.clone();
    let store_mono = store.clone();
    let store_rg = store.clone();
    let store_vdown = store.clone();
    let store_vup = store.clone();

    div()
        .id("sound-popover")
        .absolute()
        .bottom(px(86.0))
        .right(px(16.0))
        .w(px(420.0))
        .max_h(px(540.0))
        .overflow_y_scroll()
        .p(px(16.0))
        .rounded(px(12.0))
        .bg(theme.bg_surface)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Sound & Equalizer"),
                )
                .child(
                    icon_button("sp-close", IconName::X, 28.0, false, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_close.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::None;
                                cx.notify();
                            });
                        }),
                ),
        )
        // Quick volume + toggles row
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            pill_button("sp-vdown", "−5%", false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    store_vdown.update(cx, |s, cx| {
                                        let v = (s.model.volume - 0.05).clamp(0.0, 1.0);
                                        s.set_volume(v, cx);
                                    });
                                },
                            ),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_primary)
                                .child(format!("Vol {}%", (volume * 100.0).round() as u32)),
                        )
                        .child(
                            pill_button("sp-vup", "+5%", false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    store_vup.update(cx, |s, cx| {
                                        let v = (s.model.volume + 0.05).clamp(0.0, 1.0);
                                        s.set_volume(v, cx);
                                    });
                                },
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            pill_button(
                                "sp-rg",
                                if rg_on { "ReplayGain ✓" } else { "ReplayGain" },
                                rg_on,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_rg.update(cx, |s, cx| {
                                    let next = !s.model.settings.replay_gain;
                                    s.model.settings.replay_gain = next;
                                    s.player.set_replay_gain(next);
                                    s.persist_settings();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            pill_button(
                                "sp-mono",
                                if eq_cfg.mono { "Mono ✓" } else { "Mono" },
                                eq_cfg.mono,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_mono.update(cx, |s, cx| s.set_mono_downmix(!eq_cfg.mono, cx));
                            }),
                        ),
                ),
        )
        // EQ Enable + Presets
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(format!("10-Band EQ ({})", eq_cfg.preset.as_str())),
                )
                .child(
                    pill_button(
                        "sp-eq-toggle",
                        if eq_cfg.enabled { "EQ On" } else { "EQ Off" },
                        eq_cfg.enabled,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_eq_on.update(cx, |s, cx| s.set_eq_enabled(!eq_cfg.enabled, cx));
                    }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(EqPreset::ALL_NAMES.iter().map(|name| {
                    let preset = EqPreset::parse(name).unwrap_or(EqPreset::Flat);
                    let active = eq_cfg.preset == preset;
                    let s_preset = store.clone();
                    pill_button(SharedString::from(format!("sp-p-{name}")), *name, active, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            s_preset.update(cx, |s, cx| s.set_eq_preset(preset, cx));
                        })
                })),
        )
        // 10-band Gain controls (±12 dB)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(EQ_FREQS.iter().enumerate().map(|(band, freq)| {
                    let db = eq_cfg.gains_db[band];
                    let s_minus = store.clone();
                    let s_plus = store.clone();
                    let freq_lbl = if *freq >= 1000.0 {
                        format!("{}k", (*freq / 1000.0) as u32)
                    } else if *freq < 100.0 && *freq == 31.5 {
                        "31.5".to_string()
                    } else {
                        format!("{}", *freq as u32)
                    };
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .child(
                            div()
                                .w(px(44.0))
                                .text_color(theme.text_muted)
                                .child(freq_lbl),
                        )
                        .child(
                            div()
                                .flex_1()
                                .mx(px(8.0))
                                .h(px(4.0))
                                .rounded(px(2.0))
                                .bg(theme.border_strong)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .w(relative(((db + 12.0) / 24.0).clamp(0.0, 1.0) as f32))
                                        .h_full()
                                        .bg(theme.accent),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    icon_button(
                                        SharedString::from(format!("eq-b-{band}-m")),
                                        IconName::Minus,
                                        22.0,
                                        false,
                                        theme,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        s_minus.update(cx, |s, cx| s.set_eq_band(band, db - 1.5, cx));
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(44.0))
                                        .text_right()
                                        .text_color(theme.text_primary)
                                        .child(format!("{db:+.1}")),
                                )
                                .child(
                                    icon_button(
                                        SharedString::from(format!("eq-b-{band}-p")),
                                        IconName::Plus,
                                        22.0,
                                        false,
                                        theme,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        s_plus.update(cx, |s, cx| s.set_eq_band(band, db + 1.5, cx));
                                    }),
                                ),
                        )
                })),
        )
        // Sleep Timer
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(format!(
                            "Sleep Timer: {}",
                            sleep_label.as_deref().unwrap_or("Off")
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children([(Some(15), false, "15m"), (Some(30), false, "30m"), (None, true, "End of track"), (None, false, "Off")].into_iter().enumerate().map(|(i, (mins, eot, lbl))| {
                            let s_sl = store.clone();
                            let active = matches!(
                                (mins, eot, sleep_label.as_deref()),
                                (None, true, Some("End of track"))
                                    | (Some(15), false, Some("15 min"))
                                    | (Some(30), false, Some("30 min"))
                                    | (None, false, None)
                            );
                            pill_button(SharedString::from(format!("sp-sl-{i}")), lbl, active, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_sl.update(cx, |s, cx| s.set_sleep_timer(mins, eot, cx));
                                })
                        })),
                ),
        )
        // Audio Output Device selector
        .when(!devices.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_secondary)
                            .child("Audio Output Device"),
                    )
                    .children(devices.into_iter().take(6).enumerate().map(|(idx, dev)| {
                        let is_selected = if dev.id.is_empty() {
                            selected_dev.is_none()
                        } else {
                            selected_dev.as_deref() == Some(dev.id.as_str())
                        };
                        let id_opt = if dev.id.is_empty() {
                            None
                        } else {
                            Some(dev.id.clone())
                        };
                        let s_dev = store.clone();
                        div()
                            .id(SharedString::from(format!("sp-dev-{idx}")))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .bg(if is_selected {
                                theme.bg_active
                            } else {
                                gpui::transparent_black().into()
                            })
                            .hover(|s| s.bg(theme.bg_hover))
                            .text_size(px(12.0))
                            .text_color(if is_selected {
                                theme.accent
                            } else {
                                theme.text_primary
                            })
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let dev = id_opt.clone();
                                s_dev.update(cx, |s, cx| s.set_output_device(dev, cx));
                            })
                            .child(if is_selected {
                                format!("● {}", dev.name)
                            } else {
                                format!("○ {}", dev.name)
                            })
                    })),
            )
        })
        .into_any_element()
}
