//! Full-Screen Queue / Now Playing / Synced Lyrics / EQ Overlay.
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.02.45.png`:
//! - Top-right `⌄` chevron to collapse back to main app
//! - Left column (~28%): large 260×260 artwork + HiFi/MP3 320 badge + action
//!   icons (`♥`, `↓`, `⋯`) + title/artist/source pill + tabs (`Artwork`, `Lyrics`, `Equalizer`)
//! - Right column (~72%): interactive Queue list with active track highlighted
//!   in lavender (`#9BA8FF`), click-to-jump, move up/down, and `×` remove.

use deezer_audio::dsp::{EQ_FREQS, EqPreset};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px, uniform_list,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::state::{AppStore, NowPlayingTab, OverlayState};
use crate::theme::{ThemeTokens, format_duration_ms, quality_badge, quality_badge_label};
use crate::views::RootView;
use crate::views::components::{cover_box, icon_button, pill_button};

pub fn render_queue_overlay(
    bp: Breakpoint,
    active_tab: NowPlayingTab,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (
        current,
        current_idx,
        queue_len,
        source_label,
        lyrics,
        pos_ms,
        eq_cfg,
        fmt_label,
        is_hi_res,
        is_fav,
        logged_in,
        cloud_sync_label,
        conflict_device,
        conflict_tracks,
    ) = {
        let s = store.read(cx);
        let cur = s.model.queue.current().cloned();
        let is_fav = cur
            .as_ref()
            .is_some_and(|t| s.model.favorite_ids.contains(&t.id));
        let fmt = s.model.current_format.as_ref();
        (
            cur,
            s.model.queue.current_index(),
            s.model.queue.len(),
            s.model.current_source_label.clone(),
            s.model.current_lyrics.clone(),
            s.model.position_ms,
            s.model.eq_config,
            fmt.map(quality_badge_label).unwrap_or("MP3 320").to_string(),
            fmt.is_some_and(|f| f.is_hi_res()),
            is_fav,
            s.model.account.logged_in,
            s.model.queue_sync_status().short_label(),
            s.model.queue_sync_conflict_device.clone(),
            s.model.queue_sync_conflict_track_count,
        )
    };

    let store_close = store.clone();
    let store_fav = store.clone();
    let store_dl = store.clone();
    let cur_for_fav = current.clone();
    let cur_for_dl = current.clone();

    let left_panel = div()
        .w(if bp == Breakpoint::Compact {
            gpui::Length::Definite(px(340.0).into())
        } else {
            gpui::Length::Definite(px(320.0).into())
        })
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.0))
        .child(cover_box(
            current.as_ref().map(|t| t.artwork_url.as_str()).unwrap_or(""),
            250.0,
            12.0,
            current.as_ref().map(|t| t.name.as_str()).unwrap_or("♪"),
            theme,
            store,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(quality_badge(theme, fmt_label, is_hi_res))
                .child(
                    icon_button(
                        "qo-fav",
                        if is_fav {
                            Icon::filled(FilledIcon::Heart)
                        } else {
                            Icon::new(IconName::Heart)
                        },
                        32.0,
                        is_fav,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if let Some(t) = cur_for_fav.clone() {
                            store_fav.update(cx, |s, cx| s.toggle_favorite(t, cx));
                        }
                    }),
                )
                .child(
                    icon_button("qo-dl", IconName::Download, 32.0, false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            if let Some(t) = cur_for_dl.clone() {
                                store_dl.update(cx, |s, cx| s.download_track(t, cx));
                            }
                        },
                    ),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(17.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(
                            current
                                .as_ref()
                                .map(|t| t.name.clone())
                                .unwrap_or_else(|| "Nothing playing".into()),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(
                            current
                                .as_ref()
                                .map(|t| t.artist_line())
                                .unwrap_or_default(),
                        ),
                )
                .child(
                    div()
                        .mt(px(4.0))
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(theme.bg_surface)
                        .text_size(px(10.0))
                        .text_color(theme.text_muted)
                        .child(source_label.to_uppercase()),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .children(
                    [
                        (NowPlayingTab::Artwork, "Queue"),
                        (NowPlayingTab::Lyrics, "Lyrics"),
                        (NowPlayingTab::Equalizer, "EQ"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (tab, lbl))| {
                        let s_tab = store.clone();
                        pill_button(
                            SharedString::from(format!("qo-tab-{i}")),
                            lbl,
                            active_tab == tab,
                            theme,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            s_tab.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::QueueOverlay(tab);
                                if tab == NowPlayingTab::Lyrics
                                    && s.model.current_lyrics.is_none()
                                    && let Some(cur) = s.model.queue.current().cloned()
                                {
                                    s.load_lyrics(cur.id, cx);
                                }
                                cx.notify();
                            });
                        })
                    }),
                ),
        );

    // Right panel switches cleanly between Queue list, Synced Lyrics, and 10-Band EQ.
    let right_panel = match active_tab {
        NowPlayingTab::Artwork => {
            let list_theme = *theme;
            let list_store = store.clone();
            let store_adopt = store.clone();
            let store_take = store.clone();

            let mut queue_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_secondary)
                                .child(format!("Playing next ({queue_len} tracks)")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(999.0))
                                        .bg(theme.bg_surface)
                                        .text_size(px(11.0))
                                        .text_color(if conflict_device.is_some() {
                                            theme.accent
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(if logged_in {
                                            cloud_sync_label
                                        } else {
                                            "Local queue".to_string()
                                        }),
                                ),
                        ),
                );

            if let Some(dev) = conflict_device {
                let count_txt = if conflict_tracks > 0 {
                    format!(" ({conflict_tracks} tracks)")
                } else {
                    String::new()
                };
                queue_col = queue_col.child(
                    div()
                        .flex_none()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(theme.bg_surface)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text_primary)
                                .child(
                                    Icon::new(IconName::RefreshCw)
                                        .small()
                                        .color(theme.accent),
                                )
                                .child(format!("Updated on {dev}{count_txt}")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    pill_button("qo-conflict-sync", "Sync now", true, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_adopt.update(cx, |s, cx| {
                                                s.sync_cloud_queue_now(cx);
                                            });
                                        }),
                                )
                                .child(
                                    pill_button("qo-conflict-take", "Take over", false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_take.update(cx, |s, cx| {
                                                s.take_over_cloud_queue(cx);
                                            });
                                        }),
                                ),
                        ),
                );
            }

            queue_col
                .child(
                    uniform_list(
                        "qo-queue-list",
                        queue_len,
                        cx.processor(move |_view, range: std::ops::Range<usize>, _window, cx| {
                            let rows: Vec<deezer_core::models::Track> = {
                                let s = list_store.read(cx);
                                let ordered = s.model.queue.ordered_tracks();
                                let end = range.end.min(ordered.len());
                                if end < ordered.len() {
                                    let tier = crate::artwork::select_cover_tier(
                                        38.0,
                                        s.model.scale_factor,
                                    );
                                    let la_end = (end + 8).min(ordered.len());
                                    let urls: Vec<String> = ordered[end..la_end]
                                        .iter()
                                        .map(|t| {
                                            deezer_core::models::upgrade_artwork_url(
                                                &t.artwork_url,
                                                tier,
                                            )
                                        })
                                        .collect();
                                    s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                                }
                                if range.start < end {
                                    ordered[range.start..end]
                                        .iter()
                                        .copied()
                                        .cloned()
                                        .collect()
                                } else {
                                    Vec::new()
                                }
                            };
                            rows.into_iter()
                                .enumerate()
                                .map(|(off, t)| {
                                    let i = range.start + off;
                                    let is_cur = current_idx == Some(i);
                                    let s_jump = list_store.clone();
                                    let s_up = list_store.clone();
                                    let s_rem = list_store.clone();
                                    div()
                                        .id(SharedString::from(format!("qo-item-{i}-{}", t.id)))
                                        .w_full()
                                        .h(px(52.0))
                                        .px(px(12.0))
                                        .rounded(px(6.0))
                                        .bg(if is_cur {
                                            list_theme.bg_surface
                                        } else {
                                            gpui::transparent_black().into()
                                        })
                                        .hover(|s| s.bg(list_theme.bg_hover))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap(px(12.0))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            s_jump.update(cx, |s, cx| s.jump_queue(i, cx));
                                        })
                                        .child(cover_box(
                                            &t.artwork_url,
                                            38.0,
                                            4.0,
                                            &t.name,
                                            &list_theme,
                                            &list_store,
                                            cx,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(13.0))
                                                .font_weight(if is_cur {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(if is_cur {
                                                    list_theme.accent
                                                } else {
                                                    list_theme.text_primary
                                                })
                                                .truncate()
                                                .child(t.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .w(px(160.0))
                                                .text_size(px(12.0))
                                                .text_color(list_theme.text_secondary)
                                                .truncate()
                                                .child(t.artist_line()),
                                        )
                                        .child(
                                            div()
                                                .w(px(48.0))
                                                .text_size(px(12.0))
                                                .text_color(list_theme.text_muted)
                                                .text_right()
                                                .child(format_duration_ms(t.duration_ms)),
                                        )
                                        .child(
                                            icon_button(
                                                SharedString::from(format!("qo-up-{i}")),
                                                IconName::ArrowUp,
                                                26.0,
                                                false,
                                                &list_theme,
                                            )
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                cx.stop_propagation();
                                                if i > 0 {
                                                    s_up.update(cx, |s, cx| {
                                                        s.move_queue_item(i, i - 1, cx)
                                                    });
                                                }
                                            }),
                                        )
                                        .child(
                                            icon_button(
                                                SharedString::from(format!("qo-rm-{i}")),
                                                IconName::X,
                                                26.0,
                                                false,
                                                &list_theme,
                                            )
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                cx.stop_propagation();
                                                s_rem.update(cx, |s, cx| {
                                                    s.remove_queue_index(i, cx)
                                                });
                                            }),
                                        )
                                        .into_any_element()
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full(),
                )
                .into_any_element()
        }
        NowPlayingTab::Lyrics => {
            let mut lyr_col = div()
                .id("qo-lyrics-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(12.0));

            if let Some(lyr) = lyrics {
                if !lyr.synced.is_empty() {
                    let active_idx = lyr
                        .synced
                        .iter()
                        .rposition(|l| l.time_ms.max(0) as u64 <= pos_ms);
                    lyr_col = lyr_col.children(lyr.synced.into_iter().enumerate().map(|(i, line)| {
                        let is_active = active_idx == Some(i);
                        let s_seek = store.clone();
                        let ts = line.time_ms.max(0) as u64;
                        div()
                            .id(SharedString::from(format!("qo-lyr-{i}")))
                            .cursor_pointer()
                            .text_size(px(if is_active { 22.0 } else { 17.0 }))
                            .font_weight(if is_active {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_active {
                                theme.accent
                            } else {
                                theme.text_secondary
                            })
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_seek.update(cx, |s, cx| s.seek_ms(ts, cx));
                            })
                            .child(if line.text.trim().is_empty() {
                                "♪".to_string()
                            } else {
                                line.text
                            })
                    }));
                } else {
                    lyr_col = lyr_col.child(
                        div()
                            .text_size(px(16.0))
                            .text_color(theme.text_primary)
                            .child(lyr.plain),
                    );
                }
            } else {
                lyr_col = lyr_col.child(
                    div()
                        .text_size(px(14.0))
                        .text_color(theme.text_secondary)
                        .child("No lyrics loaded for this track yet."),
                );
            }
            lyr_col.into_any_element()
        }
        NowPlayingTab::Equalizer => {
            let s_eq = store.clone();
            div()
                .id("qo-eq-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child("10-Band Equalizer"),
                        )
                        .child(
                            pill_button(
                                "qo-eq-toggle",
                                if eq_cfg.enabled { "Enabled" } else { "Bypassed" },
                                eq_cfg.enabled,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_eq.update(cx, |s, cx| s.set_eq_enabled(!eq_cfg.enabled, cx));
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .children(EqPreset::ALL_NAMES.iter().map(|name| {
                            let preset = EqPreset::parse(name).unwrap_or(EqPreset::Flat);
                            let s_pr = store.clone();
                            pill_button(
                                SharedString::from(format!("qo-eq-p-{name}")),
                                *name,
                                eq_cfg.preset == preset,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_pr.update(cx, |s, cx| s.set_eq_preset(preset, cx));
                            })
                        })),
                )
                .child(
                    div()
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(theme.bg_chrome)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(EQ_FREQS.iter().enumerate().map(|(band, freq)| {
                            let db = eq_cfg.gains_db[band];
                            let s_m = store.clone();
                            let s_p = store.clone();
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .text_size(px(12.0))
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .text_color(theme.text_secondary)
                                        .child(format!("{freq} Hz")),
                                )
                                .child(
                                    icon_button(SharedString::from(format!("qo-eq-m-{band}")), IconName::Minus, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            s_m.update(cx, |s, cx| s.set_eq_band(band, db - 1.5, cx));
                                        }),
                                )
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .text_center()
                                        .text_color(theme.text_primary)
                                        .child(format!("{db:+.1} dB")),
                                )
                                .child(
                                    icon_button(SharedString::from(format!("qo-eq-p-{band}")), IconName::Plus, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            s_p.update(cx, |s, cx| s.set_eq_band(band, db + 1.5, cx));
                                        }),
                                )
                        })),
                )
                .into_any_element()
        }
    };

    div()
        .id("queue-fullscreen-overlay")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom(px(76.0))
        .bg(theme.bg_canvas)
        .p(px(28.0))
        .flex()
        .flex_col()
        .gap(px(16.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // Top collapse bar (right-aligned `⌄`)
        .child(
            div()
                .w_full()
                .flex()
                .justify_end()
                .child(
                    icon_button("qo-collapse", IconName::ChevronDown, 36.0, false, theme)
                        .on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            store_close.update(cx, |s, cx| {
                                s.close_queue_overlay(cx);
                            });
                        },
                    ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .gap(px(32.0))
                .child(left_panel)
                .child(right_panel),
        )
        .into_any_element()
}
