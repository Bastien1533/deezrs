//! Library Grid Views (`Playlists`, `Albums`, `Artists`, `Podcasts`).
//!
//! Uses GPUI `uniform_list` over responsive grid rows so large Libraries scroll
//! smoothly without cloning or rendering off-screen cards.

use std::ops::Range;
use std::sync::Arc;

use deezer_core::models::{Album, ArtistInfo, Playlist, PlaylistStatus, upgrade_artwork_url};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, prelude::FluentBuilder as _, px, uniform_list,
};

use crate::artwork::select_cover_tier;
use crate::layout::Breakpoint;
use crate::platform::CloudWritePolicy;
use crate::state::AppStore;
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{
    album_card, artist_circle_card, cover_box, pill_button, playlist_card, text_caret,
};
use crate::views::shell::ActiveInput;

pub fn render_playlists_grid(
    bp: Breakpoint,
    content_width: f32,
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_new_pl: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    let (playlists, show_new, new_title, new_status, filter, read_only, reduced_motion) = {
        let s = store.read(cx);
        (
            Arc::clone(&s.model.user_playlists),
            s.model.show_new_playlist_input,
            s.model.new_playlist_title.clone(),
            s.model.new_playlist_status,
            s.model.library_filter.clone(),
            s.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly,
            s.model.settings.reduced_motion,
        )
    };

    let q = filter.trim().to_ascii_lowercase();
    let visible: Arc<Vec<Playlist>> = if q.is_empty() {
        playlists
    } else {
        Arc::new(
            playlists
                .iter()
                .filter(|p| p.name.to_ascii_lowercase().contains(&q))
                .cloned()
                .collect(),
        )
    };

    let store_create = store.clone();

    let mut root = div()
        .w_full()
        .h_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .flex_none()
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
                                .font_family(theme.font_display)
                                .text_size(px(26.0))
                                .text_color(theme.text_primary)
                                .child("Playlists"),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(theme.bg_surface)
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(visible.len().to_string()),
                        ),
                )
                .child(
                    pill_button(
                        "lib-new-pl",
                        if read_only {
                            "+ Create a playlist (Read-only)"
                        } else {
                            "+ Create a playlist"
                        },
                        false,
                        theme,
                    )
                    .when(read_only, |b| b.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            let blocked = view.store.update(cx, |s, cx| {
                                if s.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly
                                {
                                    s.model.status_banner = Some(
                                        "Read-only mode is active — cloud modifications are disabled (change in Settings)."
                                            .to_string(),
                                    );
                                    cx.notify();
                                    true
                                } else {
                                    s.model.show_new_playlist_input =
                                        !s.model.show_new_playlist_input;
                                    cx.notify();
                                    false
                                }
                            });
                            if !blocked {
                                on_focus_new_pl(view, cx);
                            }
                        }),
                    ),
                ),
        );

    if show_new {
        root = root.child(
            div()
                .flex_none()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(theme.bg_surface)
                .border_1()
                .border_color(theme.accent)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .cursor_text()
                                .flex()
                                .items_center()
                                .gap(px(2.0))
                                .text_size(px(13.0))
                                .text_color(if new_title.is_empty() {
                                    theme.text_muted
                                } else {
                                    theme.text_primary
                                })
                                .when(
                                    active_input == ActiveInput::NewPlaylist
                                        && new_title.is_empty(),
                                    |d| d.child(text_caret("caret-new-pl", theme, reduced_motion)),
                                )
                                .child(if new_title.is_empty() {
                                    "Type new playlist title and press Enter...".to_string()
                                } else {
                                    new_title.clone()
                                })
                                .when(
                                    active_input == ActiveInput::NewPlaylist
                                        && !new_title.is_empty(),
                                    |d| d.child(text_caret("caret-new-pl", theme, reduced_motion)),
                                ),
                        )
                        .child(
                            pill_button("lib-create-submit", "Create", true, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    let title = new_title.clone();
                                    store_create.update(cx, |s, cx| {
                                        s.create_playlist_with_status(title, new_status, cx);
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
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child("Visibility:"),
                        )
                        .children(PlaylistStatus::ALL.into_iter().map(|st| {
                            let s_vis = store.clone();
                            pill_button(
                                SharedString::from(format!("lib-new-vis-{}", st.as_gw_code())),
                                st.label(),
                                new_status == st,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_vis.update(cx, |s, cx| {
                                    s.model.new_playlist_status = st;
                                    cx.notify();
                                });
                            })
                        })),
                ),
        );
    }

    if visible.is_empty() {
        root = root.child(
            div()
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("No playlists loaded yet. Login with ARL or create one above."),
        );
    } else {
        let cols = bp.grid_columns(content_width).max(2);
        let row_count = visible.len().div_ceil(cols);
        let grid_theme = *theme;
        let grid_store = store.clone();
        let lookahead_pls = Arc::clone(&visible);

        root = root.child(
            uniform_list(
                "lib-playlists-grid",
                row_count,
                cx.processor(move |_view, range: Range<usize>, _window, cx| {
                    let la_start = range.end.saturating_mul(cols);
                    let la_end = ((range.end + 2).min(row_count)).saturating_mul(cols);
                    if la_start < lookahead_pls.len() {
                        let s = grid_store.read(cx);
                        let tier = select_cover_tier(176.0, s.model.scale_factor);
                        let urls: Vec<String> = lookahead_pls[la_start..la_end.min(lookahead_pls.len())]
                            .iter()
                            .map(|pl| upgrade_artwork_url(&pl.artwork_url, tier))
                            .collect();
                        s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                    }
                    let mut rows = Vec::with_capacity(range.len());
                    for row_idx in range {
                        let start = row_idx * cols;
                        let end = (start + cols).min(visible.len());
                        let row_el = div()
                            .id(SharedString::from(format!("pl-grid-row-{row_idx}")))
                            .w_full()
                            .h(px(238.0))
                            .pb(px(18.0))
                            .flex()
                            .items_start()
                            .gap(px(18.0))
                            .children((start..end).map(|i| {
                                playlist_card(&visible[i], i, &grid_theme, &grid_store, cx)
                            }))
                            .into_any_element();
                        rows.push(row_el);
                    }
                    rows
                }),
            )
            .flex_1()
            .min_h(px(0.0))
            .w_full(),
        );
    }

    root.into_any_element()
}

pub fn render_albums_grid(
    bp: Breakpoint,
    content_width: f32,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let albums: Arc<Vec<Album>> = {
        let s = store.read(cx);
        if !s.model.saved_albums.is_empty() {
            Arc::clone(&s.model.saved_albums)
        } else {
            Arc::new(
                s.model
                    .charts
                    .as_ref()
                    .map(|c| c.albums.clone())
                    .unwrap_or_default(),
            )
        }
    };

    let mut root = div()
        .w_full()
        .h_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .font_family(theme.font_display)
                        .text_size(px(26.0))
                        .text_color(theme.text_primary)
                        .child("Albums"),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(theme.bg_surface)
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(albums.len().to_string()),
                ),
        );

    if albums.is_empty() {
        root = root.child(
            div()
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("No saved albums yet."),
        );
    } else {
        let cols = bp.grid_columns(content_width).max(2);
        let row_count = albums.len().div_ceil(cols);
        let grid_theme = *theme;
        let grid_store = store.clone();
        let lookahead_albs = Arc::clone(&albums);

        root = root.child(
            uniform_list(
                "lib-albums-grid",
                row_count,
                cx.processor(move |_view, range: Range<usize>, _window, cx| {
                    let la_start = range.end.saturating_mul(cols);
                    let la_end = ((range.end + 2).min(row_count)).saturating_mul(cols);
                    if la_start < lookahead_albs.len() {
                        let s = grid_store.read(cx);
                        let tier = select_cover_tier(176.0, s.model.scale_factor);
                        let urls: Vec<String> = lookahead_albs[la_start..la_end.min(lookahead_albs.len())]
                            .iter()
                            .map(|a| upgrade_artwork_url(&a.artwork_url, tier))
                            .collect();
                        s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                    }
                    let mut rows = Vec::with_capacity(range.len());
                    for row_idx in range {
                        let start = row_idx * cols;
                        let end = (start + cols).min(albums.len());
                        let row_el = div()
                            .id(SharedString::from(format!("alb-grid-row-{row_idx}")))
                            .w_full()
                            .h(px(236.0))
                            .pb(px(18.0))
                            .flex()
                            .items_start()
                            .gap(px(18.0))
                            .children((start..end).map(|i| {
                                album_card(&albums[i], i, &grid_theme, &grid_store, cx)
                            }))
                            .into_any_element();
                        rows.push(row_el);
                    }
                    rows
                }),
            )
            .flex_1()
            .min_h(px(0.0))
            .w_full(),
        );
    }

    root.into_any_element()
}

pub fn render_artists_grid(
    bp: Breakpoint,
    content_width: f32,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (artists, logged_in): (Arc<Vec<ArtistInfo>>, bool) = {
        let s = store.read(cx);
        (Arc::clone(&s.model.saved_artists), s.client.is_some())
    };

    let mut root = div()
        .w_full()
        .h_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .font_family(theme.font_display)
                        .text_size(px(26.0))
                        .text_color(theme.text_primary)
                        .child("Artists"),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(theme.bg_surface)
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(artists.len().to_string()),
                ),
        );

    if artists.is_empty() {
        root = root.child(
            div()
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child(if logged_in {
                    "No favourite artists yet."
                } else {
                    "Sign in to see your favourite artists."
                }),
        );
    } else {
        let cols = bp.grid_columns(content_width).max(2);
        let row_count = artists.len().div_ceil(cols);
        let grid_theme = *theme;
        let grid_store = store.clone();
        let lookahead_arts = Arc::clone(&artists);

        root = root.child(
            uniform_list(
                "lib-artists-grid",
                row_count,
                cx.processor(move |_view, range: Range<usize>, _window, cx| {
                    let la_start = range.end.saturating_mul(cols);
                    let la_end = ((range.end + 2).min(row_count)).saturating_mul(cols);
                    if la_start < lookahead_arts.len() {
                        let s = grid_store.read(cx);
                        let tier = select_cover_tier(148.0, s.model.scale_factor);
                        let urls: Vec<String> = lookahead_arts[la_start..la_end.min(lookahead_arts.len())]
                            .iter()
                            .map(|a| upgrade_artwork_url(&a.artwork_url, tier))
                            .collect();
                        s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                    }
                    let mut rows = Vec::with_capacity(range.len());
                    for row_idx in range {
                        let start = row_idx * cols;
                        let end = (start + cols).min(artists.len());
                        let row_el = div()
                            .id(SharedString::from(format!("art-grid-row-{row_idx}")))
                            .w_full()
                            .h(px(214.0))
                            .pb(px(18.0))
                            .flex()
                            .items_start()
                            .gap(px(20.0))
                            .children((start..end).map(|i| {
                                artist_circle_card(&artists[i], i, &grid_theme, &grid_store, cx)
                            }))
                            .into_any_element();
                        rows.push(row_el);
                    }
                    rows
                }),
            )
            .flex_1()
            .min_h(px(0.0))
            .w_full(),
        );
    }

    root.into_any_element()
}

pub fn render_podcasts_view(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let podcasts = store.read(cx).model.podcasts.clone();
    div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .font_family(theme.font_display)
                .text_size(px(26.0))
                .text_color(theme.text_primary)
                .child("Podcasts"),
        )
        .child(if podcasts.is_empty() {
            div()
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("Search for a show in the top search bar to explore podcasts.")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(px(18.0))
                .children(podcasts.iter().enumerate().map(|(i, p)| {
                    div()
                        .id(SharedString::from(format!("pod-card-{i}")))
                        .w(px(176.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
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
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format!("{} episodes", p.episode_count)),
                        )
                }))
                .into_any_element()
        })
        .into_any_element()
}
