//! Official Deezer persistent bottom PlayerBar (`~76px`, `#121216`) +
//! Compact mobile MiniPlayer + interactive Sound & EQ Popover.
//!
//! Focus areas: Play / Pause / Stop / Previous / Next / Shuffle / Repeat (`Off`/`All`/`One`),
//! scrubbable track progress bar, Volume slider + Mute + Output device + 10-Band EQ +
//! Sleep Timer, Quality badge (`MP3 320` / `FLAC` / `HiFi 24`), and full-screen Queue toggle.

use deezer_audio::dsp::{EQ_FREQS, EqPreset};
use deezer_audio::player::PlaybackState;
use deezer_core::queue::RepeatMode;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px, relative,
};

use crate::layout::Breakpoint;
use crate::state::{AppStore, NowPlayingTab, OverlayState};
use crate::theme::{ThemeTokens, format_duration_ms, quality_badge, quality_badge_label};
use crate::views::RootView;
use crate::views::components::{accent_play_circle, cover_box, icon_button, pill_button};

/// Isolated bottom PlayerBar entity so 200 ms `PlaybackClock` position ticks
/// never force `RootView` or active album/playlist/library lists to re-render.
pub struct PlayerBarView {
    store: Entity<AppStore>,
}

impl PlayerBarView {
    pub fn new(store: Entity<AppStore>, cx: &mut Context<Self>) -> Self {
        let clock = store.read(cx).playback_clock.clone();
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&clock, |_, _, cx| cx.notify()).detach();
        Self { store }
    }
}

impl Render for PlayerBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width_px = f32::from(window.viewport_size().width).max(320.0);
        let bp = Breakpoint::from_width(width_px);
        let theme = ThemeTokens::for_mode(self.store.read(cx).model.theme_mode());
        render_player_bar(bp, width_px, &theme, &self.store, cx)
    }
}

/// Render the persistent bottom PlayerBar (`76px` on Expanded/Medium; compact MiniPlayer on Compact).
pub fn render_player_bar<V: 'static>(
    bp: Breakpoint,
    viewport_width: f32,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<V>,
) -> AnyElement {
    let (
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
    ) = {
        let s = store.read(cx);
        let clk = s.playback_clock.read(cx);
        let cur = s.model.queue.current().cloned();
        let is_fav = cur
            .as_ref()
            .is_some_and(|t| s.model.favorite_ids.contains(&t.id));
        let fmt = s.model.current_format.as_ref();
        let label = fmt.map(quality_badge_label).unwrap_or("MP3 320").to_string();
        let hi_res = fmt.is_some_and(|f| f.is_hi_res());
        (
            cur,
            clk.playback_state,
            clk.position_ms,
            clk.duration_ms,
            s.model.volume,
            s.model.muted,
            s.model.queue.repeat(),
            s.model.queue.is_shuffled(),
            is_fav,
            label,
            hi_res,
            s.model.current_source_label.clone(),
            matches!(s.model.overlay, OverlayState::SoundPopover),
            matches!(s.model.overlay, OverlayState::QueueOverlay(_)),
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
            .px(px(12.0))
            .bg(theme.bg_chrome)
            .border_t_1()
            .border_color(theme.border_subtle)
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
                        current_track.as_ref().map(|t| t.artwork_url.as_str()).unwrap_or(""),
                        42.0,
                        6.0,
                        current_track.as_ref().map(|t| t.name.as_str()).unwrap_or("♪"),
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
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(
                                        current_track
                                            .as_ref()
                                            .map(|t| t.name.clone())
                                            .unwrap_or_else(|| "Nothing playing".into()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_secondary)
                                    .truncate()
                                    .child(
                                        current_track
                                            .as_ref()
                                            .map(|t| t.artist_line())
                                            .unwrap_or_else(|| "deezrs · MP3 320".into()),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        icon_button("mini-stop", "■", 44.0, false, theme)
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
                        icon_button("mini-next", "⏭", 44.0, false, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_next.update(cx, |s, cx| s.next_track(cx));
                            }),
                    ),
            )
            .into_any_element();
    }

    let left_col_w = 290.0_f32;
    let right_col_w = 340.0_f32;
    let center_bar_w = (viewport_width - left_col_w - right_col_w - 130.0).clamp(240.0, 520.0);

    let store_open_np = store.clone();
    let store_fav = store.clone();
    let store_shuf = store.clone();
    let store_prev = store.clone();
    let store_play = store.clone();
    let store_stop = store.clone();
    let store_next = store.clone();
    let store_rep = store.clone();
    let store_seek = store.clone();
    let store_queue = store.clone();
    let store_mute = store.clone();
    let store_vol = store.clone();
    let store_sound = store.clone();
    let store_lyr = store.clone();

    let track_for_fav = current_track.clone();
    let repeat_label = match repeat {
        RepeatMode::Off => "↻",
        RepeatMode::All => "↻ All",
        RepeatMode::One => "↻ 1",
    };

    div()
        .h(px(76.0))
        .w_full()
        .px(px(16.0))
        .bg(theme.bg_chrome)
        .border_t_1()
        .border_color(theme.border_subtle)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        // LEFT: Artwork + Track Title + Artist + Heart + Lyrics
        .child(
            div()
                .w(px(left_col_w))
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .id("pb-open-queue")
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_open_np.update(cx, |s, cx| {
                                s.toggle_queue_overlay(NowPlayingTab::Artwork, cx);
                            });
                        })
                        .child(cover_box(
                            current_track.as_ref().map(|t| t.artwork_url.as_str()).unwrap_or(""),
                            48.0,
                            6.0,
                            current_track.as_ref().map(|t| t.name.as_str()).unwrap_or("♪"),
                            theme,
                            store,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(
                                    current_track
                                        .as_ref()
                                        .map(|t| t.name.clone())
                                        .unwrap_or_else(|| "Select a track".into()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .truncate()
                                .child(
                                    current_track
                                        .as_ref()
                                        .map(|t| t.artist_line())
                                        .unwrap_or_else(|| "OpenDeezer Rust Engine".into()),
                                ),
                        ),
                )
                .child(
                    icon_button(
                        "pb-fav",
                        if is_fav { "♥" } else { "♡" },
                        28.0,
                        is_fav,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if let Some(t) = track_for_fav.clone() {
                            store_fav.update(cx, |s, cx| s.toggle_favorite(t, cx));
                        }
                    }),
                )
                .child(
                    icon_button("pb-lyrics", "🎤", 28.0, false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            store_lyr.update(cx, |s, cx| {
                                s.toggle_queue_overlay(NowPlayingTab::Lyrics, cx);
                            });
                        },
                    ),
                ),
        )
        // CENTER: Transport buttons (Shuffle, Prev, Play/Pause, Stop, Next, Repeat) + Seek bar
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            icon_button("pb-shuffle", "⇄", 28.0, shuffle, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_shuf.update(cx, |s, cx| s.toggle_shuffle(cx));
                                }),
                        )
                        .child(
                            icon_button("pb-prev", "⏮", 28.0, false, theme)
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
                            icon_button("pb-stop", "■", 28.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_stop.update(cx, |s, cx| s.stop(cx));
                                }),
                        )
                        .child(
                            icon_button("pb-next", "⏭", 28.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_next.update(cx, |s, cx| s.next_track(cx));
                                }),
                        )
                        .child(
                            icon_button(
                                "pb-repeat",
                                repeat_label,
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
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .bg(theme.bg_surface)
                                .text_size(px(10.0))
                                .text_color(theme.text_secondary)
                                .child(source_label),
                        )
                        .child(
                            div()
                                .w(px(36.0))
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .text_right()
                                .child(format_duration_ms(pos_ms)),
                        )
                        .child(
                            div()
                                .id("pb-seek-track")
                                .w(px(center_bar_w))
                                .h(px(14.0))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                    let win_w: f32 = window.viewport_size().width.into();
                                    let bar_left = (win_w - center_bar_w) * 0.5;
                                    let click_x: f32 = ev.position.x.into();
                                    let frac = ((click_x - bar_left) / center_bar_w).clamp(0.0, 1.0);
                                    if dur_ms > 0 {
                                        let target = (dur_ms as f32 * frac) as u64;
                                        store_seek.update(cx, |s, cx| s.seek_ms(target, cx));
                                    }
                                })
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.0))
                                        .rounded(px(2.0))
                                        .bg(theme.border_strong)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .w(relative(progress))
                                                .h_full()
                                                .rounded(px(2.0))
                                                .bg(theme.accent),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w(px(36.0))
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format_duration_ms(dur_ms)),
                        ),
                ),
        )
        // RIGHT: Quality badge + Queue toggle + Mute + Volume slider + Sound/EQ Popover
        .child(
            div()
                .w(px(right_col_w))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(10.0))
                .child(quality_badge(theme, format_label, hi_res))
                .child(
                    icon_button("pb-queue-btn", "☰", 30.0, queue_open, theme)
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
                            "🔇"
                        } else if volume < 0.5 {
                            "🔉"
                        } else {
                            "🔊"
                        },
                        28.0,
                        muted,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_mute.update(cx, |s, cx| s.toggle_mute(cx));
                    }),
                )
                .child(
                    div()
                        .id("pb-vol-slider")
                        .w(px(88.0))
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                            let win_w: f32 = window.viewport_size().width.into();
                            // Right edge padding 16px + Sound button (~38px) + gap (10px) -> slider ends ~64px from right.
                            let slider_left = (win_w - 64.0 - 88.0).max(0.0);
                            let click_x: f32 = ev.position.x.into();
                            let frac = ((click_x - slider_left) / 88.0).clamp(0.0, 1.0);
                            store_vol.update(cx, |s, cx| s.set_volume(frac, cx));
                        })
                        .child(
                            div()
                                .w_full()
                                .h(px(4.0))
                                .rounded(px(2.0))
                                .bg(theme.border_strong)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .w(relative(volume.clamp(0.0, 1.0)))
                                        .h_full()
                                        .rounded(px(2.0))
                                        .bg(theme.text_primary),
                                ),
                        ),
                )
                .child(
                    icon_button("pb-sound-pop", "🎚", 30.0, overlay_eq, theme)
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
        .border_1()
        .border_color(theme.border_strong)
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
                        .text_color(theme.text_primary)
                        .child("Sound & Equalizer"),
                )
                .child(
                    icon_button("sp-close", "✕", 28.0, false, theme)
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
                                        "−",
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
                                        "+",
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
