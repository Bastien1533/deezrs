//! Official Deezer Search results page (`SearchView`).
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.03.31.png`:
//! - Filter tabs: `All`, `Tracks`, `Albums`, `Playlists`, `Artists`, `Podcasts`
//! - Elevated `#121216` **Top Result** card with Play circle
//! - **Tracks** table (`View all`), **Albums** & **Artists** carousels.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, div, px,
};

use crate::state::{AppStore, SearchTab, TrackListScope, apply_track_sort_and_filter};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{
    TrackColumns, accent_play_circle, album_card, artist_circle_card, cover_box, pill_button,
    playlist_card, track_row, track_sort_bar, track_table_header, underline_tab,
};

pub fn render_search(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (query, loading, results, podcasts, tab, search_sort) = {
        let s = store.read(cx);
        (
            s.model.search_query.clone(),
            s.model.search_loading,
            s.model.search_results.clone(),
            s.model.podcasts.clone(),
            s.model.search_tab,
            s.model.search_sort,
        )
    };

    let mut root = div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(22.0))
        // Category Tabs
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .children(
                    [
                        (SearchTab::All, "All"),
                        (SearchTab::Tracks, "Tracks"),
                        (SearchTab::Albums, "Albums"),
                        (SearchTab::Playlists, "Playlists"),
                        (SearchTab::Artists, "Artists"),
                        (SearchTab::Podcasts, "Podcasts"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (t, label))| {
                        let s_tab = store.clone();
                        underline_tab(SharedString::from(format!("sr-tab-{i}")), label, tab == t, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_tab.update(cx, |s, cx| {
                                    s.model.search_tab = t;
                                    cx.notify();
                                });
                            })
                    }),
                ),
        );

    if loading {
        return root
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(theme.text_secondary)
                    .child(format!("Searching for \"{query}\"..."))
            )
            .into_any_element();
    }

    let Some(sr) = results else {
        return root
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(theme.text_secondary)
                    .child("Search for artists, tracks, albums, playlists, or podcasts above."),
            )
            .into_any_element();
    };

    // All / Top Result card
    if tab == SearchTab::All
        && let Some(top_track) = sr.tracks.first().cloned()
    {
        let s_play = store.clone();
        let top_for_play = top_track.clone();
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Top Result"),
                )
                .child(
                    div()
                        .w(px(340.0))
                        .p(px(20.0))
                        .rounded(px(12.0))
                        .bg(theme.bg_chrome)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.0))
                        .child(cover_box(
                            &top_track.artwork_url,
                            110.0,
                            8.0,
                            &top_track.name,
                            theme,
                            store,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(top_track.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .truncate()
                                .child(format!("Track · {}", top_track.artist_line())),
                        )
                        .child(
                            accent_play_circle("sr-top-play", 40.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    let t = top_for_play.clone();
                                    s_play.update(cx, |s, cx| {
                                        s.play_single_track(t, "Search", cx);
                                    });
                                },
                            ),
                        ),
                ),
        );
    }

    // Tracks section
    if matches!(tab, SearchTab::All | SearchTab::Tracks) && !sr.tracks.is_empty() {
        let limit = if tab == SearchTab::Tracks { 40 } else { 6 };
        let s_view = store.clone();
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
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
                                .child("Tracks"),
                        )
                        .when(tab == SearchTab::All, |el| {
                            el.child(
                                pill_button("sr-tracks-all", "View all", false, theme)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        s_view.update(cx, |s, cx| {
                                            s.model.search_tab = SearchTab::Tracks;
                                            cx.notify();
                                        });
                                    }),
                            )
                        }),
                )
                .child({
                    let raw_tracks = Arc::new(sr.tracks.clone());
                    let tracks_arc = apply_track_sort_and_filter(&raw_tracks, "", search_sort);
                    let cols = TrackColumns::standard();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(track_sort_bar(
                            "search",
                            TrackListScope::Search,
                            search_sort,
                            cols,
                            theme,
                            store,
                        ))
                        .child(track_table_header(
                            "search",
                            TrackListScope::Search,
                            search_sort,
                            cols,
                            theme,
                            store,
                        ))
                        .children(tracks_arc.iter().take(limit).enumerate().map(|(i, t)| {
                            track_row(t, i, &tracks_arc, "Search", cols, theme, store, cx)
                        }))
                }),
        );
    }

    // Albums section
    if matches!(tab, SearchTab::All | SearchTab::Albums) && !sr.albums.is_empty() {
        let limit = if tab == SearchTab::Albums { 20 } else { 6 };
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Albums"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(16.0))
                        .children(
                            sr.albums
                                .iter()
                                .take(limit)
                                .enumerate()
                                .map(|(i, a)| album_card(a, i, theme, store, cx)),
                        ),
                ),
        );
    }

    // Artists section
    if matches!(tab, SearchTab::All | SearchTab::Artists) && !sr.artists.is_empty() {
        let limit = if tab == SearchTab::Artists { 20 } else { 6 };
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Artists"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(18.0))
                        .children(
                            sr.artists
                                .iter()
                                .take(limit)
                                .enumerate()
                                .map(|(i, a)| artist_circle_card(a, i, theme, store, cx)),
                        ),
                ),
        );
    }

    // Playlists section
    if matches!(tab, SearchTab::All | SearchTab::Playlists) && !sr.playlists.is_empty() {
        let limit = if tab == SearchTab::Playlists { 20 } else { 6 };
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Playlists"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(16.0))
                        .children(
                            sr.playlists
                                .iter()
                                .take(limit)
                                .enumerate()
                                .map(|(i, p)| playlist_card(p, i, theme, store, cx)),
                        ),
                ),
        );
    }

    // Podcasts section
    if matches!(tab, SearchTab::Podcasts) {
        root = root.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .children(podcasts.iter().enumerate().map(|(i, p)| {
                    div()
                        .id(SharedString::from(format!("sr-pod-{i}")))
                        .w(px(176.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(cover_box(
                            &p.artwork_url,
                            176.0,
                            8.0,
                            &p.name,
                            theme,
                            store,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(p.name.clone()),
                        )
                })),
        );
    }

    root.into_any_element()
}

use gpui::prelude::FluentBuilder as _;
