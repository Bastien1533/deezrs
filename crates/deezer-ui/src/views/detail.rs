//! Album detail, Playlist detail, and Favourite Tracks pages.
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.02.30.png` and
//! `screenshots/Screenshot 2026-12-16 at 15.03.01.png`:
//! 210×210 square hero cover, bold display title, metadata line, lavender
//! circular Play button + Heart + Download (`MP3_320` default) + `...` menu,
//! optional `"Search within tracks"` filter, and interactive track table.

use std::sync::Arc;

use deezer_core::models::{Playlist, Track, upgrade_artwork_url};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, px, uniform_list,
};

use crate::artwork::select_cover_tier;
use crate::icons::{FilledIcon, Icon, IconName};
use crate::platform::CloudWritePolicy;
use crate::state::{
    AppStore, TrackListScope, TrackSort, TrackSortKey, apply_track_sort_and_filter,
};
use crate::theme::{ThemeTokens, format_duration_ms};
use crate::views::RootView;
use crate::views::components::{
    TrackColumns, accent_play_circle, cover_box, icon_button, pill_button_icon, text_caret,
    track_row, track_sort_bar, track_table_header,
};
use crate::views::shell::ActiveInput;

/// Render `AlbumDetailView`.
pub fn render_album_detail(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (detail, loading, sort, is_saved, read_only) = {
        let s = store.read(cx);
        let det = s.model.detail_album.clone();
        let saved = det
            .as_ref()
            .is_some_and(|(a, _)| s.model.saved_album_ids.contains(&a.id));
        (
            det,
            s.model.detail_loading,
            s.model.album_sort,
            saved,
            s.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly,
        )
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

    let displayed = apply_track_sort_and_filter(&tracks, "", sort);
    let play_tracks = Arc::clone(&displayed);
    let qnext_tracks = Arc::clone(&displayed);
    let alb_name = album.name.clone();
    let alb_id = album.id.clone();
    let alb_for_fav = album.clone();
    let first_artist_id = album.artists.first().map(|a| a.id.clone()).unwrap_or_default();
    let store_play = store.clone();
    let store_fav = store.clone();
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
                                .font_family(theme.font_display)
                                .text_size(px(34.0))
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
                    icon_button(
                        "alb-fav-btn",
                        if is_saved {
                            Icon::filled(FilledIcon::Heart)
                        } else {
                            Icon::new(IconName::Heart)
                        },
                        36.0,
                        is_saved && !read_only,
                        theme,
                    )
                    .when(read_only, |d| d.opacity(0.45))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let alb = alb_for_fav.clone();
                        store_fav.update(cx, |s, cx| s.toggle_favorite_album(alb, cx));
                    }),
                )
                .child(
                    pill_button_icon(
                        "alb-dl-btn",
                        IconName::Download,
                        "Download MP3 320",
                        false,
                        theme,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let aid = alb_id.clone();
                            store_dl.update(cx, |s, cx| s.download_album(aid, cx));
                        },
                    ),
                )
                .child(
                    icon_button("alb-qnext", IconName::ListStart, 34.0, false, theme)
                        .on_mouse_down(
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
        TrackListScope::Album,
        sort,
        TrackColumns::album(),
        displayed,
        &album.name,
        loading,
        None,
        theme,
        store,
        cx,
    ));

    root.into_any_element()
}

/// Render `PlaylistDetailView`.
pub fn render_playlist_detail(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + Clone + 'static,
) -> AnyElement {
    let (detail, loading, filter, sort, user_id, read_only, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.detail_playlist.clone(),
            s.model.detail_loading,
            s.model.detail_filter.clone(),
            s.model.playlist_sort,
            s.model.account.user_id.clone(),
            s.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly,
            s.model.settings.reduced_motion,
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
    let vis_suffix = match pl.status {
        deezer_core::models::PlaylistStatus::Public => String::new(),
        other => format!(" · {}", other.label()),
    };
    let meta = format!(
        "{} tracks · {}{}",
        tracks.len(),
        format_duration_ms(total_ms),
        vis_suffix
    );

    let displayed = apply_track_sort_and_filter(&tracks, &filter, sort);
    let play_tracks = Arc::clone(&displayed);
    let pl_name = pl.name.clone();
    let pl_id = pl.id.clone();
    let editable = pl.is_editable_by(&user_id);
    let can_reorder =
        editable && !read_only && filter.trim().is_empty() && sort.key == TrackSortKey::Default;
    let pl_for_rename = pl.clone();
    let pl_for_delete = pl.clone();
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
    let store_rename = store.clone();
    let store_delete = store.clone();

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
                                .font_family(theme.font_display)
                                .text_size(px(34.0))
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
                            pill_button_icon(
                                "pl-dl-all",
                                IconName::Download,
                                "Download MP3 320",
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let id = pl_id.clone();
                                store_dl.update(cx, |s, cx| s.download_playlist(id, cx));
                            }),
                        )
                        .when(editable, |d| {
                            d.child(
                                icon_button("pl-rename-btn", IconName::Pencil, 34.0, false, theme)
                                    .when(read_only, |b| b.opacity(0.45))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let p = pl_for_rename.clone();
                                        store_rename
                                            .update(cx, |s, cx| s.open_rename_playlist(p, cx));
                                    }),
                            )
                            .child(
                                icon_button("pl-delete-btn", IconName::Trash, 34.0, false, theme)
                                    .when(read_only, |b| b.opacity(0.45))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let p = pl_for_delete.clone();
                                        store_delete.update(cx, |s, cx| s.delete_playlist(p, cx));
                                    }),
                            )
                        }),
                )
                .child(inline_filter_box(&filter, active_input == ActiveInput::DetailFilter, reduced_motion, theme, cx, on_focus_filter)),
        )
        .child(render_track_table(
            &format!("pl-{}", pl.id),
            TrackListScope::Playlist,
            sort,
            TrackColumns::playlist(),
            displayed,
            &pl.name,
            loading,
            if can_reorder { Some(pl.clone()) } else { None },
            theme,
            store,
            cx,
        ))
        .into_any_element()
}

/// Render a read-only `SmartTracklist` detail page (Home "Made for you, every
/// day" cards such as *My top November* / *Electro Pop*).
pub fn render_smart_tracklist_detail(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + Clone + 'static,
) -> AnyElement {
    let (detail, loading, filter, sort, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.detail_smart_tracklist.clone(),
            s.model.detail_loading,
            s.model.detail_filter.clone(),
            s.model.smarttracklist_sort,
            s.model.settings.reduced_motion,
        )
    };

    let Some((meta, tracks)) = detail else {
        return div()
            .p(px(28.0))
            .text_size(px(14.0))
            .text_color(theme.text_secondary)
            .child(if loading {
                "Loading smart tracklist..."
            } else {
                "Smart tracklist not found."
            })
            .into_any_element();
    };

    let track_count = if tracks.is_empty() {
        meta.track_count as usize
    } else {
        tracks.len()
    };
    let total_ms: u64 = if tracks.is_empty() {
        meta.duration_ms
    } else {
        tracks.iter().map(|t| t.duration_ms).sum()
    };
    let meta_line = format!(
        "{} {} · {}",
        track_count,
        if track_count == 1 { "track" } else { "tracks" },
        format_duration_ms(total_ms)
    );
    let hero_artwork = if !meta.artwork_url.is_empty() {
        meta.artwork_url.clone()
    } else {
        tracks
            .first()
            .map(|t| t.artwork_url.clone())
            .unwrap_or_default()
    };
    let displayed = apply_track_sort_and_filter(&tracks, &filter, sort);
    let play_tracks = Arc::clone(&displayed);
    let download_tracks = tracks.as_ref().clone();
    let title = meta.title.clone();
    let title_dl = meta.title.clone();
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
                    &meta.title,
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
                                .font_family(theme.font_display)
                                .text_size(px(34.0))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(meta.title.clone()),
                        )
                        .when(!meta.subtitle.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.text_secondary)
                                    .child(meta.subtitle.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(meta_line),
                        )
                        .when(!meta.label.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(theme.bg_surface)
                                    .text_size(px(10.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(meta.label.clone()),
                            )
                        })
                        .when(!meta.description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_secondary)
                                    .child(meta.description.clone()),
                            )
                        }),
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
                            accent_play_circle("stl-play-all", 44.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    let list = play_tracks.as_ref().clone();
                                    let label = title.clone();
                                    store_play.update(cx, |s, cx| s.play_tracks(list, 0, label, cx));
                                },
                            ),
                        )
                        .child(
                            pill_button_icon(
                                "stl-dl-all",
                                IconName::Download,
                                "Download MP3 320",
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let list = download_tracks.clone();
                                store_dl.update(cx, |s, cx| {
                                    s.download_smart_tracklist(list, cx);
                                });
                            }),
                        ),
                )
                .child(inline_filter_box(&filter, active_input == ActiveInput::DetailFilter, reduced_motion, theme, cx, on_focus_filter)),
        )
        .child(render_track_table(
            &format!("stl-{}", meta.id),
            TrackListScope::SmartTracklist,
            sort,
            TrackColumns::standard(),
            displayed,
            &title_dl,
            loading,
            None,
            theme,
            store,
            cx,
        ))
        .into_any_element()
}

/// Render `FavouriteTracksView` (matches `Screenshot 2026-12-16 at 15.03.01.png` with purple heart hero).
pub fn render_favorites_detail(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_filter: impl Fn(&mut RootView, &mut Context<RootView>) + Clone + 'static,
) -> AnyElement {
    let (tracks, account_name, filter, sort, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.favorites.clone(),
            if s.model.account.name.is_empty() {
                "Your Library".to_string()
            } else {
                s.model.account.name.clone()
            },
            s.model.detail_filter.clone(),
            s.model.favorites_sort,
            s.model.settings.reduced_motion,
        )
    };

    let total_ms: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    let displayed = apply_track_sort_and_filter(&tracks, &filter, sort);
    let play_tracks = Arc::clone(&displayed);
    let dl_tracks = Arc::clone(&displayed);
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
                        .child(
                            Icon::filled(FilledIcon::Heart)
                                .with_size(px(64.0))
                                .color(theme.hero_heart_tint),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_family(theme.font_display)
                                .text_size(px(36.0))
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
                            pill_button_icon(
                                "fav-dl-all",
                                IconName::Download,
                                "Download Top 25",
                                false,
                                theme,
                            )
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
                .child(inline_filter_box(&filter, active_input == ActiveInput::DetailFilter, reduced_motion, theme, cx, on_focus_filter)),
        )
        .child(render_track_table(
            "favorites",
            TrackListScope::Favorites,
            sort,
            TrackColumns::playlist(),
            displayed,
            "Favourite tracks",
            false,
            None,
            theme,
            store,
            cx,
        ))
        .into_any_element()
}

fn inline_filter_box(
    value: &str,
    is_focused: bool,
    reduced_motion: bool,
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
        .border_color(if is_focused {
            theme.accent.into()
        } else {
            gpui::transparent_black()
        })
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
            Icon::new(IconName::Search)
                .xsmall()
                .color(theme.text_muted),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(2.0))
                .overflow_hidden()
                .text_size(px(12.0))
                .text_color(if value.is_empty() {
                    theme.text_muted
                } else {
                    theme.text_primary
                })
                .when(is_focused && value.is_empty(), |d| {
                    d.child(text_caret("caret-detail-filter", theme, reduced_motion))
                })
                .child(
                    div()
                        .truncate()
                        .child(if value.is_empty() {
                            "Search within tracks...".to_string()
                        } else {
                            value.to_string()
                        }),
                )
                .when(is_focused && !value.is_empty(), |d| {
                    d.child(text_caret("caret-detail-filter", theme, reduced_motion))
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_track_table(
    list_key: &str,
    scope: TrackListScope,
    sort: TrackSort,
    cols: TrackColumns,
    filtered: Arc<Vec<Track>>,
    source_label: &str,
    loading: bool,
    reorder_playlist: Option<Playlist>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let mut table = div()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(track_sort_bar(list_key, scope, sort, cols, theme, store))
        .child(track_table_header(list_key, scope, sort, cols, theme, store));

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
                            let base_row = track_row(
                                t,
                                i,
                                &filtered,
                                &list_source,
                                cols,
                                &list_theme,
                                &list_store,
                                cx,
                            );
                            if let Some(ref pl_ro) = reorder_playlist {
                                let pl_up = pl_ro.clone();
                                let pl_dn = pl_ro.clone();
                                let s_up = list_store.clone();
                                let s_dn = list_store.clone();
                                let can_up = i > 0;
                                let can_dn = i + 1 < count;
                                items.push(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex_none()
                                                .flex()
                                                .items_center()
                                                .gap(px(1.0))
                                                .child(
                                                    icon_button(
                                                        SharedString::from(format!("pl-up-{i}")),
                                                        IconName::ArrowUp,
                                                        22.0,
                                                        false,
                                                        &list_theme,
                                                    )
                                                    .when(!can_up, |b| b.opacity(0.25))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        move |_, _, cx| {
                                                            cx.stop_propagation();
                                                            if can_up {
                                                                let p = pl_up.clone();
                                                                s_up.update(cx, |s, cx| {
                                                                    s.reorder_playlist_track(
                                                                        p,
                                                                        i,
                                                                        i - 1,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                    ),
                                                )
                                                .child(
                                                    icon_button(
                                                        SharedString::from(format!("pl-dn-{i}")),
                                                        IconName::ArrowDown,
                                                        22.0,
                                                        false,
                                                        &list_theme,
                                                    )
                                                    .when(!can_dn, |b| b.opacity(0.25))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        move |_, _, cx| {
                                                            cx.stop_propagation();
                                                            if can_dn {
                                                                let p = pl_dn.clone();
                                                                s_dn.update(cx, |s, cx| {
                                                                    s.reorder_playlist_track(
                                                                        p,
                                                                        i,
                                                                        i + 1,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                    ),
                                                ),
                                        )
                                        .child(div().flex_1().min_w_0().child(base_row))
                                        .into_any_element(),
                                );
                            } else {
                                items.push(base_row);
                            }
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
