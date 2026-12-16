//! Album detail, Playlist detail, and Favourite Tracks pages.
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.02.30.png` and
//! `screenshots/Screenshot 2026-12-16 at 15.03.01.png`:
//! 210×210 square hero cover, bold display title, metadata line, lavender
//! circular Play button + Heart + Download (`MP3_320` default) + `...` menu,
//! optional `"Search within tracks"` filter, and interactive track table.

use std::sync::Arc;

use deezer_core::models::{Track, upgrade_artwork_url};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, px, rgb, uniform_list,
};

use crate::artwork::select_cover_tier;
use crate::state::AppStore;
use crate::theme::{ThemeTokens, format_duration_ms};
use crate::views::RootView;
use crate::views::components::{accent_play_circle, cover_box, icon_button, pill_button, track_row};

/// Render `AlbumDetailView`.
pub fn render_album_detail(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (detail, loading) = {
        let s = store.read(cx);
        (s.model.detail_album.clone(), s.model.detail_loading)
    };

    let Some((album, tracks)) = detail else {
        return div()
            .p(px(28.0))
            .text_size(px(14.0))
            .text_color(theme.text_secondary)
            .child(if loading {
                "Loading album..."
            } else {
                "Album not found."
            })
            .into_any_element();
    };

    let total_ms: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    let total_mins = (total_ms / 60_000).max(1);
    let artist_line: String = album
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    let meta_line = format!(
        "{} tracks · {} minutes{}",
        tracks.len(),
        total_mins,
        if album.release_date.is_empty() {
            String::new()
        } else {
            format!(" · {}", album.release_date)
        }
    );

    let play_tracks = Arc::clone(&tracks);
    let qnext_tracks = Arc::clone(&tracks);
    let alb_name = album.name.clone();
    let alb_id = album.id.clone();
    let first_artist_id = album.artists.first().map(|a| a.id.clone()).unwrap_or_default();
    let store_play = store.clone();
    let store_dl = store.clone();
    let store_art = store.clone();
    let store_next = store.clone();

    let mut root = div()
        .w_full()
        .h_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        // Hero Header
        .child(
            div()
                .flex_none()
                .flex()
                .items_end()
                .gap(px(24.0))
                .child(cover_box(
                    &album.artwork_url,
                    168.0,
                    10.0,
                    &album.name,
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
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(32.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(album.name.clone()),
                        )
                        .child(
                            div()
                                .id("alb-hero-artist")
                                .text_size(px(14.0))
                                .text_color(theme.text_primary)
                                .hover(|s| s.text_color(theme.accent))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    if !first_artist_id.is_empty() {
                                        let id = first_artist_id.clone();
                                        store_art.update(cx, |s, cx| s.open_artist(id, cx));
                                    }
                                })
                                .child(if artist_line.is_empty() {
                                    "Various Artists".to_string()
                                } else {
                                    artist_line
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(meta_line),
                        ),
                ),
        )
        // Action Bar (Play circle, Download MP3 320, Queue Next)
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    accent_play_circle("alb-play-all", 44.0, false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let list = play_tracks.as_ref().clone();
                            let name = alb_name.clone();
                            store_play.update(cx, |s, cx| s.play_tracks(list, 0, name, cx));
                        },
                    ),
                )
                .child(
                    pill_button("alb-dl-btn", "↓ Download MP3 320", false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let aid = alb_id.clone();
                            store_dl.update(cx, |s, cx| s.download_album(aid, cx));
                        },
                    ),
                )
                .child(
                    icon_button("alb-qnext", "⤵", 34.0, false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let tracks_q = qnext_tracks.as_ref().clone();
                            store_next.update(cx, |s, cx| {
                                for t in tracks_q.into_iter().rev() {
                                    s.add_next_in_queue(t, cx);
                                }
                            });
                        },
                    ),
                ),
        );

    let list_key = format!("alb-{}", album.id);
    root = root.child(render_track_table(
        &list_key,
        &tracks,
        &album.name,
        false,
        "",
        loading,
        theme,
        store,
        cx,
    ));

    root.into_any_element()
}

/// Render `PlaylistDetailView`.
pub fn render_playlist_detail(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + Clone + 'static,
) -> AnyElement {
    let (detail, loading, filter) = {
        let s = store.read(cx);
        (
            s.model.detail_playlist.clone(),
            s.model.detail_loading,
            s.model.detail_filter.clone(),
        )
    };

    let Some((pl, tracks)) = detail else {
        return div()
            .p(px(28.0))
            .text_size(px(14.0))
            .text_color(theme.text_secondary)
            .child(if loading {
                "Loading playlist..."
            } else {
                "Playlist not found."
            })
            .into_any_element();
    };

    let total_ms: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    let meta = format!(
        "{} tracks · {}",
        tracks.len(),
        format_duration_ms(total_ms)
    );

    let play_tracks = Arc::clone(&tracks);
    let pl_name = pl.name.clone();
    let pl_id = pl.id.clone();
    let hero_artwork = if !pl.artwork_url.is_empty() {
        pl.artwork_url.clone()
    } else {
        tracks
            .first()
            .map(|t| t.artwork_url.clone())
            .unwrap_or_default()
    };
    let store_play = store.clone();
    let store_dl = store.clone();

    div()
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
                .items_end()
                .gap(px(24.0))
                .child(cover_box(
                    &hero_artwork,
                    168.0,
                    10.0,
                    &pl.name,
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
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(32.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(pl.name.clone()),
                        )
                        .when(!pl.owner.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.text_secondary)
                                    .child(format!("by {}", pl.owner)),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(meta),
                        ),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            accent_play_circle("pl-play-all", 44.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    let list = play_tracks.as_ref().clone();
                                    let label = pl_name.clone();
                                    store_play.update(cx, |s, cx| s.play_tracks(list, 0, label, cx));
                                },
                            ),
                        )
                        .child(
                            pill_button("pl-dl-all", "↓ Download MP3 320", false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let id = pl_id.clone();
                                    store_dl.update(cx, |s, cx| s.download_playlist(id, cx));
                                }),
                        ),
                )
                .child(inline_filter_box(&filter, theme, cx, on_focus_filter)),
        )
        .child(render_track_table(
            &format!("pl-{}", pl.id),
            &tracks,
            &pl.name,
            true,
            &filter,
            loading,
            theme,
            store,
            cx,
        ))
        .into_any_element()
}

/// Render `FavouriteTracksView` (matches `Screenshot 2026-12-16 at 15.03.01.png` with purple heart hero).
pub fn render_favorites_detail(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + Clone + 'static,
) -> AnyElement {
    let (tracks, account_name, filter) = {
        let s = store.read(cx);
        (
            s.model.favorites.clone(),
            if s.model.account.name.is_empty() {
                "Your Library".to_string()
            } else {
                s.model.account.name.clone()
            },
            s.model.detail_filter.clone(),
        )
    };

    let total_ms: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    let play_tracks = Arc::clone(&tracks);
    let dl_tracks = Arc::clone(&tracks);
    let store_play = store.clone();
    let store_dl = store.clone();

    div()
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
                .items_end()
                .gap(px(24.0))
                .child(
                    div()
                        .w(px(168.0))
                        .h(px(168.0))
                        .rounded(px(12.0))
                        .bg(theme.accent_violet)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(72.0))
                        .text_color(rgb(0xE9D5FF))
                        .child("♥"),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(34.0))
                                .text_color(theme.text_primary)
                                .child("Favourite tracks"),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .text_color(theme.text_secondary)
                                .child(account_name),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(format!(
                                    "{} tracks · {}",
                                    tracks.len(),
                                    format_duration_ms(total_ms)
                                )),
                        ),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            accent_play_circle("fav-play-all", 44.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    let list = play_tracks.as_ref().clone();
                                    store_play.update(cx, |s, cx| {
                                        s.play_tracks(list, 0, "Favourite tracks", cx);
                                    });
                                },
                            ),
                        )
                        .child(
                            pill_button("fav-dl-all", "↓ Download Top 25", false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let list: Vec<Track> =
                                        dl_tracks.iter().take(25).cloned().collect();
                                    store_dl.update(cx, |s, cx| {
                                        for t in list {
                                            s.download_track(t, cx);
                                        }
                                    });
                                }),
                        ),
                )
                .child(inline_filter_box(&filter, theme, cx, on_focus_filter)),
        )
        .child(render_track_table(
            "favorites",
            &tracks,
            "Favourite tracks",
            true,
            &filter,
            false,
            theme,
            store,
            cx,
        ))
        .into_any_element()
}

fn inline_filter_box(
    value: &str,
    theme: &ThemeTokens,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    div()
        .id("detail-track-filter")
        .w(px(280.0))
        .h(px(34.0))
        .px(px(12.0))
        .rounded(px(8.0))
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_subtle)
        .cursor_text()
        .flex()
        .items_center()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, _, cx| {
                on_focus_filter(view, cx);
            }),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child("🔍"),
        )
        .child(
            div()
                .flex_1()
                .text_size(px(12.0))
                .text_color(if value.is_empty() {
                    theme.text_muted
                } else {
                    theme.text_primary
                })
                .truncate()
                .child(if value.is_empty() {
                    "Search within tracks...".to_string()
                } else {
                    value.to_string()
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_track_table(
    list_key: &str,
    tracks: &Arc<Vec<Track>>,
    source_label: &str,
    show_album_col: bool,
    filter: &str,
    loading: bool,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let q = filter.trim().to_ascii_lowercase();
    let filtered: Arc<Vec<Track>> = if q.is_empty() {
        Arc::clone(tracks)
    } else {
        Arc::new(
            tracks
                .iter()
                .filter(|t| {
                    t.name.to_ascii_lowercase().contains(&q)
                        || t.artist_line().to_ascii_lowercase().contains(&q)
                        || t.album_name.to_ascii_lowercase().contains(&q)
                })
                .cloned()
                .collect(),
        )
    };

    let mut table = div()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex_none()
                .px(px(12.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(theme.border_subtle)
                .flex()
                .items_center()
                .gap(px(12.0))
                .text_size(px(10.0))
                .text_color(theme.text_muted)
                .child(div().flex_1().min_w(px(220.0)).child("TRACK"))
                .child(div().w(px(124.0)).child(""))
                .child(div().w(px(180.0)).child("ARTIST"))
                .when(show_album_col, |el| el.child(div().w(px(180.0)).child("ALBUM")))
                .child(div().w(px(52.0)).text_right().child("TIME")),
        );

    if loading && filtered.is_empty() {
        table = table.child(
            div()
                .p(px(24.0))
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("Loading tracks..."),
        );
    } else if filtered.is_empty() {
        table = table.child(
            div()
                .p(px(24.0))
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("No matching tracks."),
        );
    } else {
        let count = filtered.len();
        let list_source = source_label.to_string();
        let list_theme = *theme;
        let list_store = store.clone();
        table = table.child(
            uniform_list(
                SharedString::from(format!("tracks-{list_key}")),
                count,
                cx.processor(move |_view, range: std::ops::Range<usize>, _window, cx| {
                    if range.end < filtered.len() {
                        let s = list_store.read(cx);
                        let tier = select_cover_tier(38.0, s.model.scale_factor);
                        let la_end = (range.end + 6).min(filtered.len());
                        let urls: Vec<String> = filtered[range.end..la_end]
                            .iter()
                            .map(|t| upgrade_artwork_url(&t.artwork_url, tier))
                            .collect();
                        s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                    }
                    let mut items = Vec::with_capacity(range.len());
                    for i in range {
                        if let Some(t) = filtered.get(i) {
                            items.push(track_row(
                                t,
                                i,
                                &filtered,
                                &list_source,
                                show_album_col,
                                &list_theme,
                                &list_store,
                                cx,
                            ));
                        }
                    }
                    items
                }),
            )
            .flex_1()
            .min_h(px(0.0))
            .w_full(),
        );
    }

    table.into_any_element()
}

use gpui::prelude::FluentBuilder as _;
