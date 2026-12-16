//! Official Deezer Dashboard (`HomeView` + `ExploreView`).
//!
//! Matches the Dashboard screenshot in `screenshots/Screenshot 2026-12-16 at 15.03.21.png`:
//! 1. "Mixes inspired by..." — 4×3 compact horizontal tiles (48×48 art + title + "by Artist").
//! 2. "Recently played" — horizontal square-cover carousel with `<` `>` scroll arrows & EXPLICIT chip.
//! 3. "Flow" — violet/pink circular `Flow` launcher + colorful mood circles.
//! 4. "Charts" — horizontal square-cover carousel with "View all" pill and `<` `>` arrows.

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, div, px, rgb,
};

use crate::icons::IconName;
use crate::layout::Breakpoint;
use crate::state::{AppStore, Route};
use crate::theme::{ThemeTokens, explicit_badge};
use crate::views::RootView;
use crate::views::components::{album_card, artist_circle_card, cover_box, icon_button, pill_button};

const FLOW_MOODS: &[(&str, &str, u32)] = &[
    ("Discovery", "✦", 0xF43F5E),
    ("Happy", "☺", 0xFACC15),
    ("Workout", "⚡", 0xF97316),
    ("Chill", "🌴", 0xD946EF),
    ("Party", "🎉", 0xEAB308),
    ("Focus", "✿", 0x818CF8),
    ("Sad", "☹", 0x38BDF8),
    ("Love", "💘", 0xEC4899),
];

pub fn render_home(
    bp: Breakpoint,
    explore_mode: bool,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (charts, flow_tracks, recent, favs, recent_off, chart_off, has_login) = {
        let s = store.read(cx);
        (
            s.model.charts.clone(),
            s.model.flow_tracks.clone(),
            s.model.recently_played.clone(),
            s.model.favorites.clone(),
            s.model.carousel_offset_recent,
            s.model.carousel_offset_charts,
            s.model.account.logged_in,
        )
    };

    // Build "Mixes inspired by..." items from Flow + Favorites + Chart tracks (up to 12).
    let mut mixes = Vec::new();
    for t in flow_tracks.iter().chain(favs.iter()) {
        if !mixes.iter().any(|x: &deezer_core::models::Track| x.id == t.id) {
            mixes.push(t.clone());
        }
        if mixes.len() >= 12 {
            break;
        }
    }
    if mixes.len() < 12
        && let Some(ref ch) = charts
    {
        for t in &ch.tracks {
            if !mixes.iter().any(|x| x.id == t.id) {
                mixes.push(t.clone());
            }
            if mixes.len() >= 12 {
                break;
            }
        }
    }

    let mix_cols = match bp {
        Breakpoint::Expanded => 4,
        Breakpoint::Medium => 2,
        Breakpoint::Compact => 1,
    };

    let store_flow = store.clone();
    let store_rec_prev = store.clone();
    let store_rec_next = store.clone();
    let store_ch_prev = store.clone();
    let store_ch_next = store.clone();
    let store_view_all = store.clone();

    // "Recently played" falls back to favorite/chart albums/tracks until the user plays tracks.
    let recent_items = if !recent.is_empty() {
        recent
    } else if !favs.is_empty() {
        favs.as_ref().clone()
    } else {
        charts
            .as_ref()
            .map(|c| c.tracks.clone())
            .unwrap_or_default()
    };

    let mut page = div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(28.0));

    if explore_mode {
        page = page.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_family(theme.font_display)
                        .text_size(px(28.0))
                        .text_color(theme.text_primary)
                        .child("Explore"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Global Charts & Releases"),
                ),
        );
    }

    // 1. Mixes inspired by... (4x3 grid of compact tiles)
    if !explore_mode && !mixes.is_empty() {
        let mut rows = Vec::new();
        for chunk in mixes.chunks(mix_cols) {
            let mut row = div().w_full().flex().gap(px(12.0));
            for (i, tr) in chunk.iter().enumerate() {
                let s_mix = store.clone();
                let t_id = tr.id.clone();
                let t_name = tr.name.clone();
                let t_clone = tr.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("mix-tile-{i}-{}", tr.id)))
                        .flex_1()
                        .min_w_0()
                        .h(px(64.0))
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .bg(theme.bg_chrome)
                        .hover(|s| s.bg(theme.bg_surface))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let tid = t_id.clone();
                            let name = t_name.clone();
                            let tr = t_clone.clone();
                            s_mix.update(cx, |s, cx| {
                                if s.client.is_some() {
                                    s.start_track_mix(tid, name, cx);
                                } else {
                                    s.play_single_track(tr, "Mix", cx);
                                }
                            });
                        })
                        .child(cover_box(
                            &tr.artwork_url,
                            48.0,
                            6.0,
                            &tr.name,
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
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_primary)
                                        .truncate()
                                        .child(tr.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.text_secondary)
                                        .truncate()
                                        .child(format!("by {}", tr.artist_line())),
                                ),
                        ),
                );
            }
            rows.push(row);
        }

        page = page.child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Mixes inspired by..."),
                )
                .child(div().flex().flex_col().gap(px(10.0)).children(rows)),
        );
    }

    // 2. Recently played carousel
    if !recent_items.is_empty() {
        let visible_count = match bp {
            Breakpoint::Expanded => 7,
            Breakpoint::Medium => 4,
            Breakpoint::Compact => 2,
        };
        let slice_start = recent_off.min(recent_items.len().saturating_sub(1));
        let slice_end = (slice_start + visible_count).min(recent_items.len());

        let rec_max_off = recent_items.len().saturating_sub(1);
        page = page.child(
            div()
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
                                .child("Recently played"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    icon_button("rec-prev", IconName::ChevronLeft, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_rec_prev.update(cx, |s, cx| {
                                                s.model.carousel_offset_recent =
                                                    s.model.carousel_offset_recent.saturating_sub(3);
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    icon_button("rec-next", IconName::ChevronRight, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_rec_next.update(cx, |s, cx| {
                                                s.model.carousel_offset_recent =
                                                    (s.model.carousel_offset_recent + 3)
                                                        .min(rec_max_off);
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(14.0))
                        .children(recent_items[slice_start..slice_end].iter().enumerate().map(
                            |(idx, tr)| {
                                let s_tr = store.clone();
                                let list = recent_items.clone();
                                let abs_idx = slice_start + idx;
                                let mut card = div()
                                    .id(SharedString::from(format!("rec-card-{abs_idx}-{}", tr.id)))
                                    .w(px(172.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let l = list.clone();
                                        s_tr.update(cx, |s, cx| {
                                            s.play_tracks(l, abs_idx, "Recently played", cx);
                                        });
                                    })
                                    .child(cover_box(
                                        &tr.artwork_url,
                                        172.0,
                                        8.0,
                                        &tr.name,
                                        theme,
                                        store,
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.text_primary)
                                            .truncate()
                                            .child(tr.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.text_secondary)
                                            .truncate()
                                            .child(tr.artist_line()),
                                    );
                                if tr.explicit {
                                    card = card.child(div().flex().child(explicit_badge(theme, true)));
                                }
                                card
                            },
                        )),
                ),
        );
    }

    // 3. Flow + Circular Mood Launcher row
    if !explore_mode {
        page = page.child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child("Flow"),
                        )
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(theme.bg_surface)
                                .text_size(px(11.0))
                                .text_color(theme.text_primary)
                                .child(if has_login { "Moods ✓" } else { "Sign in for Flow" }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(18.0))
                        // Glowing Flow circle
                        .child(
                            div()
                                .id("home-flow-btn")
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_flow.update(cx, |s, cx| s.start_flow(cx));
                                })
                                .child(
                                    div()
                                        .w(px(104.0))
                                        .h(px(104.0))
                                        .rounded(px(52.0))
                                        .bg(theme.accent_violet)
                                        .hover(|s| s.opacity(0.9))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(theme.font_display)
                                        .text_size(px(24.0))
                                        .text_color(rgb(0xFFFFFF))
                                        .child("Flow"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_secondary)
                                        .child("Flow"),
                                ),
                        )
                        .children(FLOW_MOODS.iter().enumerate().map(|(i, (name, glyph, color))| {
                            let s_mood = store.clone();
                            let mood_name = (*name).to_string();
                            div()
                                .id(SharedString::from(format!("flow-mood-{i}")))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let q = mood_name.clone();
                                    s_mood.update(cx, |s, cx| {
                                        if s.client.is_some() {
                                            s.start_flow(cx);
                                        } else {
                                            s.submit_search(q, cx);
                                        }
                                    });
                                })
                                .child(
                                    div()
                                        .w(px(96.0))
                                        .h(px(96.0))
                                        .rounded(px(48.0))
                                        .bg(theme.bg_surface)
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(28.0))
                                        .text_color(rgb(*color))
                                        .child(*glyph),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_secondary)
                                        .child(*name),
                                )
                        })),
                ),
        );
    }

    // 4. Charts (Albums & Top Artists carousels)
    if let Some(ch) = charts {
        if !ch.albums.is_empty() {
            let visible = match bp {
                Breakpoint::Expanded => 7,
                Breakpoint::Medium => 4,
                Breakpoint::Compact => 2,
            };
            let start = chart_off.min(ch.albums.len().saturating_sub(1));
            let end = (start + visible).min(ch.albums.len());

            let ch_max_off = ch.albums.len().saturating_sub(1);
            page = page.child(
                div()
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
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_size(px(18.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.text_primary)
                                            .child("Top Charts · Albums"),
                                    )
                                    .child(
                                        pill_button("charts-view-all", "View all", false, theme)
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                store_view_all.update(cx, |s, cx| {
                                                    s.navigate(Route::Explore, cx);
                                                });
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        icon_button("ch-prev", IconName::ChevronLeft, 28.0, false, theme)
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                store_ch_prev.update(cx, |s, cx| {
                                                    s.model.carousel_offset_charts = s
                                                        .model
                                                        .carousel_offset_charts
                                                        .saturating_sub(3);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        icon_button("ch-next", IconName::ChevronRight, 28.0, false, theme)
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                store_ch_next.update(cx, |s, cx| {
                                                    s.model.carousel_offset_charts =
                                                        (s.model.carousel_offset_charts + 3)
                                                            .min(ch_max_off);
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div().flex().gap(px(14.0)).children(
                            ch.albums[start..end]
                                .iter()
                                .enumerate()
                                .map(|(i, a)| album_card(a, start + i, theme, store, cx)),
                        ),
                    ),
            );
        }

        if !ch.artists.is_empty() {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.text_primary)
                            .child("Popular Artists"),
                    )
                    .child(
                        div().flex().flex_wrap().gap(px(16.0)).children(
                            ch.artists
                                .iter()
                                .take(if explore_mode { 14 } else { 7 })
                                .enumerate()
                                .map(|(i, a)| artist_circle_card(a, i, theme, store, cx)),
                        ),
                    ),
            );
        }
    }

    page.into_any_element()
}
