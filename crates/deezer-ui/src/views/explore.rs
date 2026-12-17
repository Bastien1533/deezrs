//! Official Deezer Explore & Channel Pages (`channels/explore/explore-tab`).
//!
//! Mirrors the real Deezer web/desktop Explore structure captured from
//! `www.deezer.com/us/channels/explore/explore-tab`:
//! 1. Featured channel tiles row (`My Deezer Year`, `Podcasts`, `Music Quiz`, `Radios`, `Concerts`, `Originals`).
//! 2. `Discover something new` large spotlight playlist card.
//! 3. Horizontal carousels (`Albums of the week`, `Podcasts`, `This week's freshest releases`, `Today's hits`, ...).
//! 4. `Explore all` colored genre & mood channel grid (`Charts`, `New releases`, `Rap`, `Rock`, ...).

use std::collections::HashMap;

use deezer_core::models::{
    ExploreChannelTile, ExploreItem, ExploreLayout, ExplorePage, ExploreSection,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled, div, point,
    prelude::FluentBuilder as _, px, rgb,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::state::{AppStore, Route};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{album_card, cover_box, icon_button, playlist_card};

pub fn render_explore(
    bp: Breakpoint,
    feed_scrolls: &mut HashMap<String, ScrollHandle>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (page, loading) = {
        let s = store.read(cx);
        (s.model.explore_page.clone(), s.model.explore_loading)
    };
    render_explore_page_body(
        ExplorePageProps {
            heading: "Explore",
            is_root_explore: true,
            page,
            loading,
            bp,
            theme,
        },
        feed_scrolls,
        store,
        cx,
    )
}

pub fn render_channel_detail(
    bp: Breakpoint,
    feed_scrolls: &mut HashMap<String, ScrollHandle>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (channel, loading) = {
        let s = store.read(cx);
        (s.model.channel_page.clone(), s.model.channel_loading)
    };
    let (title, page) = match channel {
        Some((t, p)) => (t, Some(p)),
        None => ("Channel".to_string(), None),
    };
    render_explore_page_body(
        ExplorePageProps {
            heading: &title,
            is_root_explore: false,
            page,
            loading,
            bp,
            theme,
        },
        feed_scrolls,
        store,
        cx,
    )
}

struct ExplorePageProps<'a> {
    heading: &'a str,
    is_root_explore: bool,
    page: Option<ExplorePage>,
    loading: bool,
    bp: Breakpoint,
    theme: &'a ThemeTokens,
}

fn render_explore_page_body(
    props: ExplorePageProps<'_>,
    feed_scrolls: &mut HashMap<String, ScrollHandle>,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let ExplorePageProps {
        heading,
        is_root_explore,
        page,
        loading,
        bp,
        theme,
    } = props;
    let pad = if bp == Breakpoint::Compact { 16.0 } else { 28.0 };
    let store_refresh = store.clone();

    let mut root = div()
        .w_full()
        .p(px(pad))
        .flex()
        .flex_col()
        .gap(px(28.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_family(theme.font_display)
                        .text_size(px(28.0))
                        .text_color(theme.text_primary)
                        .child(heading.to_string()),
                )
                .when(is_root_explore, |d| {
                    d.child(
                        icon_button(
                            "explore-refresh",
                            IconName::RefreshCw,
                            30.0,
                            loading,
                            theme,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_refresh.update(cx, |s, cx| {
                                s.model.explore_page = None;
                                s.load_explore(cx);
                            });
                        }),
                    )
                }),
        );

    if loading && page.as_ref().is_none_or(|p| p.sections.is_empty()) {
        return root
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.text_secondary)
                    .child("Loading Explore..."),
            )
            .into_any_element();
    }

    let Some(page) = page else {
        return root
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child("Explore feed unavailable offline."),
            )
            .into_any_element();
    };

    for (idx, sec) in page.sections.iter().enumerate() {
        root = root.child(render_explore_section(
            idx,
            sec,
            feed_scrolls,
            theme,
            store,
            cx,
        ));
    }

    root.into_any_element()
}

fn render_explore_section(
    idx: usize,
    sec: &ExploreSection,
    feed_scrolls: &mut HashMap<String, ScrollHandle>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    match sec.layout {
        ExploreLayout::LargeCard => render_large_card_section(idx, sec, theme, store, cx),
        ExploreLayout::Grid => render_channel_grid_section(idx, sec, theme, store),
        ExploreLayout::HorizontalGrid => {
            let key = format!("explore-sec-{idx}-{}", sec.id);
            let handle = feed_scrolls.entry(key).or_default().clone();
            render_horizontal_section(idx, sec, &handle, theme, store, cx)
        }
    }
}

fn render_large_card_section(
    idx: usize,
    sec: &ExploreSection,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let Some(first) = sec.items.first() else {
        return div().into_any_element();
    };
    let mut wrap = div().flex().flex_col().gap(px(12.0));
    if let Some(ref title) = sec.title {
        wrap = wrap.child(
            div()
                .font_family(theme.font_display)
                .text_size(px(20.0))
                .text_color(theme.text_primary)
                .child(title.clone()),
        );
    }

    let card = match first {
        ExploreItem::Playlist { playlist, subtitle } => {
            let pl_open = playlist.clone();
            let pl_play = playlist.clone();
            let s_open = store.clone();
            let s_play = store.clone();
            div()
                .id(SharedString::from(format!("explore-large-{idx}")))
                .w_full()
                .p(px(18.0))
                .rounded(px(14.0))
                .bg(theme.bg_surface)
                .hover(|s| s.opacity(0.92))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(20.0))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let pl = pl_open.clone();
                    s_open.update(cx, |s, cx| s.open_playlist(pl, cx));
                })
                .child(cover_box(
                    &playlist.artwork_url,
                    152.0,
                    10.0,
                    &playlist.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.accent)
                                .child("FEATURED PLAYLIST"),
                        )
                        .child(
                            div()
                                .font_family(theme.font_display)
                                .text_size(px(22.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(playlist.name.clone()),
                        )
                        .when(!subtitle.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_secondary)
                                    .truncate()
                                    .child(subtitle.clone()),
                            )
                        })
                        .when(!playlist.description.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .truncate()
                                    .child(playlist.description.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("explore-large-play-{idx}")))
                        .w(px(46.0))
                        .h(px(46.0))
                        .flex_none()
                        .rounded_full()
                        .bg(theme.accent)
                        .hover(|s| s.opacity(0.9))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let id = pl_play.id.clone();
                            let name = pl_play.name.clone();
                            s_play.update(cx, |s, cx| s.play_playlist_id(id, name, cx));
                        })
                        .child(
                            Icon::from(FilledIcon::Play)
                                .size(px(20.0))
                                .color(theme.text_on_accent),
                        ),
                )
                .into_any_element()
        }
        _ => div().into_any_element(),
    };

    wrap.child(card).into_any_element()
}

fn render_horizontal_section(
    idx: usize,
    sec: &ExploreSection,
    scroll: &ScrollHandle,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let left_h = scroll.clone();
    let right_h = scroll.clone();
    let wheel_h = scroll.clone();

    let mut header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .font_family(theme.font_display)
                .text_size(px(20.0))
                .text_color(theme.text_primary)
                .child(sec.title.clone().unwrap_or_default()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    icon_button(
                        SharedString::from(format!("exp-l-{idx}")),
                        IconName::ChevronLeft,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        let cur = left_h.offset();
                        left_h.set_offset(point((cur.x + px(480.0)).min(px(0.0)), cur.y));
                    }),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("exp-r-{idx}")),
                        IconName::ChevronRight,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        let cur = right_h.offset();
                        let min_x = -right_h.max_offset().x;
                        right_h.set_offset(point((cur.x - px(480.0)).max(min_x), cur.y));
                    }),
                ),
        );

    if sec.title.is_none() {
        let left_h2 = scroll.clone();
        let right_h2 = scroll.clone();
        header = div().flex().justify_end().child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    icon_button(
                        SharedString::from(format!("exp-l-{idx}")),
                        IconName::ChevronLeft,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        let cur = left_h2.offset();
                        left_h2.set_offset(point((cur.x + px(480.0)).min(px(0.0)), cur.y));
                    }),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("exp-r-{idx}")),
                        IconName::ChevronRight,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        let cur = right_h2.offset();
                        let min_x = -right_h2.max_offset().x;
                        right_h2.set_offset(point((cur.x - px(480.0)).max(min_x), cur.y));
                    }),
                ),
        );
    }

    let cards: Vec<AnyElement> = sec
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| render_explore_card(idx, i, item, theme, store, cx))
        .collect();

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(header)
        .child(
            div()
                .id(SharedString::from(format!("exp-scroll-{idx}")))
                .w_full()
                .overflow_x_scroll()
                .track_scroll(&wheel_h)
                .on_scroll(move |ev, window, _| {
                    let delta = ev.delta.pixel_delta(window.line_height());
                    if delta.x.abs() > px(0.5) && delta.x.abs() >= delta.y.abs() {
                        window.prevent_default();
                    }
                })
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(16.0))
                        .pb(px(4.0))
                        .children(cards),
                ),
        )
        .into_any_element()
}

fn render_explore_card(
    sec_idx: usize,
    item_idx: usize,
    item: &ExploreItem,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    match item {
        ExploreItem::Channel(ch) => {
            let target = ch.target.clone();
            let title = ch.title.clone();
            let s_open = store.clone();
            let bg = ch
                .background_color
                .as_deref()
                .and_then(parse_hex_rgb)
                .unwrap_or(theme.bg_surface);
            div()
                .id(SharedString::from(format!("exp-ch-{sec_idx}-{item_idx}")))
                .w(px(184.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let tgt = target.clone();
                    let ttl = title.clone();
                    s_open.update(cx, |s, cx| s.open_channel(tgt, ttl, cx));
                })
                .child(
                    div()
                        .w(px(184.0))
                        .h(px(116.0))
                        .rounded(px(10.0))
                        .overflow_hidden()
                        .bg(bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(cover_box(
                            &ch.artwork_url,
                            184.0,
                            10.0,
                            &ch.title,
                            theme,
                            store,
                            cx,
                        )),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(ch.title.clone()),
                )
                .into_any_element()
        }
        ExploreItem::Playlist { playlist, .. } => {
            playlist_card(playlist, sec_idx * 1000 + item_idx, theme, store, cx)
        }
        ExploreItem::Album { album, .. } => {
            album_card(album, sec_idx * 1000 + item_idx, theme, store, cx)
        }
        ExploreItem::Podcast(pod) => {
            let s_open = store.clone();
            div()
                .id(SharedString::from(format!("exp-pod-{sec_idx}-{item_idx}")))
                .w(px(168.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    s_open.update(cx, |s, cx| s.navigate(Route::Podcasts, cx));
                })
                .child(cover_box(
                    &pod.artwork_url,
                    168.0,
                    10.0,
                    &pod.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(pod.name.clone()),
                )
                .when(!pod.description.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .truncate()
                            .child(pod.description.clone()),
                    )
                })
                .into_any_element()
        }
        ExploreItem::Track(tr) => {
            let tr_play = (**tr).clone();
            let s_play = store.clone();
            div()
                .id(SharedString::from(format!("exp-tr-{sec_idx}-{item_idx}")))
                .w(px(168.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let t = tr_play.clone();
                    s_play.update(cx, |s, cx| s.play_tracks(vec![t], 0, "Explore", cx));
                })
                .child(cover_box(
                    &tr.artwork_url,
                    168.0,
                    10.0,
                    &tr.name,
                    theme,
                    store,
                    cx,
                ))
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
                        .text_color(theme.text_muted)
                        .truncate()
                        .child(tr.artist_line()),
                )
                .into_any_element()
        }
    }
}

fn render_channel_grid_section(
    idx: usize,
    sec: &ExploreSection,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let tiles: Vec<AnyElement> = sec
        .items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| match item {
            ExploreItem::Channel(ch) => Some(render_colored_genre_tile(idx, i, ch, theme, store)),
            _ => None,
        })
        .collect();

    let mut wrap = div().flex().flex_col().gap(px(14.0));
    if let Some(ref title) = sec.title {
        wrap = wrap.child(
            div()
                .font_family(theme.font_display)
                .text_size(px(20.0))
                .text_color(theme.text_primary)
                .child(title.clone()),
        );
    }

    wrap.child(
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(12.0))
            .children(tiles),
    )
    .into_any_element()
}

fn render_colored_genre_tile(
    sec_idx: usize,
    item_idx: usize,
    ch: &ExploreChannelTile,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let bg = ch
        .background_color
        .as_deref()
        .and_then(parse_hex_rgb)
        .unwrap_or(theme.bg_surface);
    let target = ch.target.clone();
    let title = ch.title.clone();
    let s_open = store.clone();

    div()
        .id(SharedString::from(format!("exp-tile-{sec_idx}-{item_idx}")))
        .w(px(184.0))
        .h(px(90.0))
        .p(px(14.0))
        .rounded(px(10.0))
        .bg(bg)
        .hover(|s| s.opacity(0.88))
        .cursor_pointer()
        .flex()
        .items_end()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let tgt = target.clone();
            let ttl = title.clone();
            s_open.update(cx, |s, cx| s.open_channel(tgt, ttl, cx));
        })
        .child(
            div()
                .font_family(theme.font_display)
                .text_size(px(16.0))
                .text_color(rgb(0xFFFFFF))
                .truncate()
                .child(ch.title.clone()),
        )
        .into_any_element()
}

fn parse_hex_rgb(hex: &str) -> Option<gpui::Rgba> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(h, 16).ok()?;
    Some(rgb(val))
}
