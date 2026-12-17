//! Official Deezer Dashboard (`HomeView` + `ExploreView`).
//!
//! Matches the Dashboard screenshot in `screenshots/Screenshot 2026-12-16 at 15.03.21.png`:
//! 1. "Mixes inspired by..." — 4×3 compact horizontal tiles (48×48 art + title + "by Artist").
//! 2. "Recently played" — horizontal square-cover carousel with `<` `>` scroll arrows & EXPLICIT chip.
//! 3. "Flow" — violet/pink circular `Flow` launcher + colorful mood circles.
//! 4. "Charts" — horizontal square-cover carousel with "View all" pill and `<` `>` arrows.

use std::collections::HashMap;

use deezer_core::models::{HomeFeedItem, HomeSection, RecentlyPlayedItem, Track};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled, div,
    point, prelude::FluentBuilder as _, px, rgb,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::state::{AppStore, Route};
use crate::theme::{ThemeTokens, explicit_badge};
use crate::views::RootView;
use crate::views::components::{album_card, artist_circle_card, cover_box, icon_button, pill_button};

const FLOW_MOODS: &[(&str, &str, &str, u32)] = &[
    ("Discovery", "discovery", "✦", 0xF43F5E),
    ("Happy", "happy", "☺", 0xFACC15),
    ("Workout", "motivation", "⚡", 0xF97316),
    ("Chill", "chill", "🌴", 0xD946EF),
    ("Party", "party", "🎉", 0xEAB308),
    ("Focus", "focus", "✿", 0x818CF8),
    ("Sad", "melancholy", "☹", 0x38BDF8),
    ("Love", "you_and_me", "💘", 0xEC4899),
];

#[allow(clippy::too_many_arguments)]
pub fn render_home(
    bp: Breakpoint,
    explore_mode: bool,
    recent_scroll: &ScrollHandle,
    charts_scroll: &ScrollHandle,
    feed_scrolls: &mut HashMap<String, ScrollHandle>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (
        charts,
        flow_tracks,
        hot_mixes,
        mixes_offset,
        mixes_refreshing,
        home_sections,
        recent,
        favs,
        has_login,
    ) = {
        let s = store.read(cx);
        (
            s.model.charts.clone(),
            s.model.flow_tracks.clone(),
            s.model.mixes_inspired_by.clone(),
            s.model.mixes_refresh_offset,
            s.model.mixes_refreshing,
            s.model.home_sections.clone(),
            s.model.recently_played.clone(),
            s.model.favorites.clone(),
            s.model.account.logged_in,
        )
    };

    // Build "Mixes inspired by..." pool prioritizing Deezer's personalized
    // `me.recommendations.hotTracks`, then Flow, Favorites, and Chart tracks.
    let mut mix_pool: Vec<Track> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    let chart_tracks = charts
        .as_ref()
        .map(|c| c.tracks.as_slice())
        .unwrap_or(&[]);
    for t in hot_mixes
        .iter()
        .chain(flow_tracks.iter())
        .chain(favs.iter())
        .chain(chart_tracks.iter())
    {
        if !t.id.is_empty() && seen_ids.insert(t.id.clone()) {
            mix_pool.push(t.clone());
        }
        if mix_pool.len() >= 60 {
            break;
        }
    }

    let mixes: Vec<Track> = if mix_pool.is_empty() {
        Vec::new()
    } else {
        let start = mixes_offset % mix_pool.len();
        (0..mix_pool.len().min(12))
            .map(|i| mix_pool[(start + i) % mix_pool.len()].clone())
            .collect()
    };

    let mix_cols = match bp {
        Breakpoint::Expanded => 4,
        Breakpoint::Medium => 2,
        Breakpoint::Compact => 1,
    };

    let store_mix_refresh = store.clone();
    let store_flow = store.clone();
    let store_view_all = store.clone();

    // "Recently played" shows synced Albums, Playlists, Artists, Podcasts, and Flow from
    // official Deezer (`me.recentlyPlayed`), falling back to chart albums only when logged out.
    let recent_items: Vec<RecentlyPlayedItem> = if !recent.is_empty() {
        recent
    } else if !has_login {
        charts
            .as_ref()
            .map(|c| {
                c.albums
                    .iter()
                    .cloned()
                    .map(|album| RecentlyPlayedItem::Album {
                        album,
                        explicit: false,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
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
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child("Mixes inspired by..."),
                        )
                        .child(
                            icon_button(
                                "mixes-refresh",
                                IconName::RefreshCw,
                                28.0,
                                mixes_refreshing,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_mix_refresh
                                    .update(cx, |s, cx| s.refresh_mixes_inspired_by(cx));
                            }),
                        ),
                )
                .child(div().flex().flex_col().gap(px(10.0)).children(rows)),
        );
    }

    // 2. Recently played carousel (horizontally scrollable via trackpad/wheel + < > buttons)
    if !recent_items.is_empty() {
        let rec_scroll_prev = recent_scroll.clone();
        let rec_scroll_next = recent_scroll.clone();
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
                                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                            scroll_carousel_by(&rec_scroll_prev, 558.0);
                                        }),
                                )
                                .child(
                                    icon_button("rec-next", IconName::ChevronRight, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                            scroll_carousel_by(&rec_scroll_next, -558.0);
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("home-recent-scroll")
                        .w_full()
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(recent_scroll)
                        .on_scroll(stop_vertical_on_horizontal_scroll)
                        .pb(px(4.0))
                        .flex()
                        .gap(px(14.0))
                        .children(recent_items.iter().enumerate().map(|(abs_idx, item)| {
                            render_recently_played_card(item, abs_idx, theme, store, cx)
                        })),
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
                        .children(FLOW_MOODS.iter().enumerate().map(|(i, (name, config_id, glyph, color))| {
                            let s_mood = store.clone();
                            let mood_name = (*name).to_string();
                            let mood_config = (*config_id).to_string();
                            div()
                                .id(SharedString::from(format!("flow-mood-{i}")))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let cfg = mood_config.clone();
                                    let name = mood_name.clone();
                                    s_mood.update(cx, |s, cx| {
                                        if s.client.is_some() {
                                            s.play_flow_config(cfg, name, cx);
                                        } else {
                                            s.submit_search(name, cx);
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

    // 4. Below Flow:
    //    - On Home (when logged in and feed loaded): Deezer's auto-generated personalized sections.
    //    - On Explore (or logged-out / fallback): Top Charts & Popular Artists.
    if !explore_mode && !home_sections.is_empty() {
        for (sec_idx, section) in home_sections.iter().enumerate() {
            let scroll_handle = feed_scrolls
                .entry(section.id.clone())
                .or_default()
                .clone();
            page = page.child(render_home_feed_section(
                section,
                sec_idx,
                &scroll_handle,
                theme,
                store,
                cx,
            ));
        }
    } else if let Some(ch) = charts {
        if !ch.albums.is_empty() {
            let ch_scroll_prev = charts_scroll.clone();
            let ch_scroll_next = charts_scroll.clone();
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
                                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                                scroll_carousel_by(&ch_scroll_prev, 558.0);
                                            }),
                                    )
                                    .child(
                                        icon_button("ch-next", IconName::ChevronRight, 28.0, false, theme)
                                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                                scroll_carousel_by(&ch_scroll_next, -558.0);
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("home-charts-scroll")
                            .w_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(charts_scroll)
                            .on_scroll(stop_vertical_on_horizontal_scroll)
                            .pb(px(4.0))
                            .flex()
                            .gap(px(14.0))
                            .children(
                                ch.albums
                                    .iter()
                                    .enumerate()
                                    .map(|(i, a)| album_card(a, i, theme, store, cx)),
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

/// Prevent horizontal carousel wheel/trackpad gestures from bubbling up to the
/// outer page's vertical scroll container.
fn stop_vertical_on_horizontal_scroll(
    ev: &gpui::ScrollEvent,
    _window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let d = ev.delta.pixel_delta(px(20.0));
    if f32::from(d.x).abs() > f32::from(d.y).abs() {
        cx.stop_propagation();
    }
}

fn render_home_feed_section(
    section: &HomeSection,
    sec_idx: usize,
    scroll_handle: &ScrollHandle,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let s_prev = scroll_handle.clone();
    let s_next = scroll_handle.clone();
    let subtitle = section.subtitle.clone();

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
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child(section.title.clone()),
                        )
                        .children(subtitle.map(|sub| {
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(sub)
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            icon_button(
                                SharedString::from(format!("sec-{sec_idx}-prev")),
                                IconName::ChevronLeft,
                                28.0,
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                scroll_carousel_by(&s_prev, 558.0);
                            }),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("sec-{sec_idx}-next")),
                                IconName::ChevronRight,
                                28.0,
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                scroll_carousel_by(&s_next, -558.0);
                            }),
                        ),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("home-sec-scroll-{sec_idx}")))
                .w_full()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(scroll_handle)
                .on_scroll(stop_vertical_on_horizontal_scroll)
                .pb(px(4.0))
                .flex()
                .gap(px(14.0))
                .children(section.items.iter().enumerate().map(|(item_idx, item)| {
                    render_home_feed_card(item, sec_idx, item_idx, theme, store, cx)
                })),
        )
        .into_any_element()
}

fn render_home_feed_card(
    item: &HomeFeedItem,
    sec_idx: usize,
    item_idx: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let key = sec_idx * 1000 + item_idx;
    match item {
        HomeFeedItem::Album { album, explicit } => render_recently_played_card(
            &RecentlyPlayedItem::Album {
                album: album.clone(),
                explicit: *explicit,
            },
            key,
            theme,
            store,
            cx,
        ),
        HomeFeedItem::Playlist {
            playlist,
            fans_count,
            subtitle,
        } => {
            let pl_open = playlist.clone();
            let s_open = store.clone();
            let sub = if !subtitle.is_empty() {
                subtitle.clone()
            } else if playlist.track_count > 0 && *fans_count > 0 {
                format!("{} tracks · {} fans", playlist.track_count, fans_count)
            } else if playlist.track_count > 0 {
                format!("{} tracks", playlist.track_count)
            } else if !playlist.owner.is_empty() {
                format!("by {}", playlist.owner)
            } else {
                "Playlist".to_string()
            };
            div()
                .id(SharedString::from(format!("hf-pl-{key}-{}", playlist.id)))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let p = pl_open.clone();
                    s_open.update(cx, |s, cx| s.open_playlist(p, cx));
                })
                .child(cover_box(
                    &playlist.artwork_url,
                    172.0,
                    8.0,
                    &playlist.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(playlist.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(sub),
                )
                .into_any_element()
        }
        HomeFeedItem::Artist(artist) => artist_circle_card(artist, key, theme, store, cx),
        HomeFeedItem::Podcast(podcast) => render_recently_played_card(
            &RecentlyPlayedItem::Podcast(podcast.clone()),
            key,
            theme,
            store,
            cx,
        ),
        HomeFeedItem::Flow {
            id,
            title,
            subtitle,
            artwork_url,
        } => render_recently_played_card(
            &RecentlyPlayedItem::Flow {
                id: id.clone(),
                title: title.clone(),
                subtitle: subtitle.clone(),
                artwork_url: artwork_url.clone(),
            },
            key,
            theme,
            store,
            cx,
        ),
        HomeFeedItem::SmartTracklist {
            id,
            title,
            subtitle,
            artwork_url,
        } => {
            let sid = id.clone();
            let stitle = title.clone();
            let ssubtitle = subtitle.clone();
            let sartwork = artwork_url.clone();
            let s_play = store.clone();
            div()
                .id(SharedString::from(format!("hf-stl-{key}-{id}")))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let i = sid.clone();
                    let t = stitle.clone();
                    let sub = ssubtitle.clone();
                    let art = sartwork.clone();
                    s_play.update(cx, |s, cx| s.open_smart_tracklist(i, t, sub, art, cx));
                })
                .child(cover_box(
                    artwork_url,
                    172.0,
                    8.0,
                    title,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(title.clone()),
                )
                .when(!subtitle.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_secondary)
                            .truncate()
                            .child(subtitle.clone()),
                    )
                })
                .into_any_element()
        }
    }
}

fn scroll_carousel_by(handle: &ScrollHandle, delta_x: f32) {
    let cur = handle.offset();
    let max = handle.max_offset();
    let max_x = f32::from(max.x).max(0.0);
    let next_x = (f32::from(cur.x) + delta_x).clamp(-max_x, 0.0);
    handle.set_offset(point(px(next_x), cur.y));
}

fn render_recently_played_card(
    item: &RecentlyPlayedItem,
    abs_idx: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    match item {
        RecentlyPlayedItem::Album { album, explicit } => {
            let alb_open = album.clone();
            let s_open = store.clone();
            let artist_line: String = album
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let mut card = div()
                .id(SharedString::from(format!("rec-alb-{abs_idx}-{}", album.id)))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let a = alb_open.clone();
                    s_open.update(cx, |s, cx| s.open_album(a, cx));
                })
                .child(cover_box(
                    &album.artwork_url,
                    172.0,
                    8.0,
                    &album.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(album.name.clone()),
                );
            if !artist_line.is_empty() {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(artist_line),
                );
            }
            if !album.release_date.is_empty() {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .truncate()
                        .child(format!("Released on {}", album.release_date)),
                );
            }
            if *explicit {
                card = card.child(div().flex().child(explicit_badge(theme, true)));
            }
            card.into_any_element()
        }
        RecentlyPlayedItem::Playlist(pl) => {
            let pl_open = pl.clone();
            let is_loved = pl.is_loved_track;
            let s_open = store.clone();
            let cover = if is_loved {
                div()
                    .w(px(172.0))
                    .h(px(172.0))
                    .rounded(px(8.0))
                    .bg(theme.accent_violet)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::filled(FilledIcon::Heart)
                            .size(px(72.0))
                            .color(theme.accent),
                    )
                    .into_any_element()
            } else {
                cover_box(
                    &pl.artwork_url,
                    172.0,
                    8.0,
                    &pl.name,
                    theme,
                    store,
                    cx,
                )
            };
            div()
                .id(SharedString::from(format!("rec-pl-{abs_idx}-{}", pl.id)))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let p = pl_open.clone();
                    s_open.update(cx, |s, cx| {
                        if is_loved {
                            s.navigate(Route::FavouriteTracks, cx);
                        } else {
                            s.open_playlist(p, cx);
                        }
                    });
                })
                .child(cover)
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(if is_loved && pl.name.is_empty() {
                            "Favourite tracks".to_string()
                        } else {
                            pl.name.clone()
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(if pl.track_count > 0 {
                            format!("{} tracks", pl.track_count)
                        } else if !pl.owner.is_empty() {
                            format!("by {}", pl.owner)
                        } else {
                            "Playlist".to_string()
                        }),
                )
                .into_any_element()
        }
        RecentlyPlayedItem::Artist(artist) => {
            artist_circle_card(artist, abs_idx, theme, store, cx)
        }
        RecentlyPlayedItem::Podcast(podcast) => {
            let pod_play = podcast.clone();
            let s_pod = store.clone();
            div()
                .id(SharedString::from(format!(
                    "rec-pod-{abs_idx}-{}",
                    podcast.id
                )))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let p = pod_play.clone();
                    s_pod.update(cx, |s, cx| s.play_podcast(p, cx));
                })
                .child(cover_box(
                    &podcast.artwork_url,
                    172.0,
                    8.0,
                    &podcast.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(podcast.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child("Podcast"),
                )
                .into_any_element()
        }
        RecentlyPlayedItem::Flow {
            id,
            title,
            subtitle,
            artwork_url,
        } => {
            let s_flow = store.clone();
            let flow_id = id.clone();
            let flow_title = title.clone();
            let cover = if !artwork_url.is_empty() {
                cover_box(artwork_url, 172.0, 8.0, title, theme, store, cx)
            } else {
                div()
                    .w(px(172.0))
                    .h(px(172.0))
                    .rounded(px(8.0))
                    .bg(theme.accent_violet)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .font_family(theme.font_display)
                            .text_size(px(30.0))
                            .text_color(theme.text_on_accent)
                            .child(title.clone()),
                    )
                    .into_any_element()
            };
            div()
                .id(SharedString::from(format!("rec-flow-{abs_idx}-{id}")))
                .w(px(172.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let id = flow_id.clone();
                    let title = flow_title.clone();
                    s_flow.update(cx, |s, cx| s.play_flow_config(id, title, cx));
                })
                .child(cover)
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(title.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(if subtitle.is_empty() {
                            "Flow".to_string()
                        } else {
                            subtitle.clone()
                        }),
                )
                .into_any_element()
        }
    }
}
