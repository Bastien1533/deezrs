//! Library Grid Views (`Playlists`, `Albums`, `Artists`, `Podcasts`).
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.03.07.png`, `15.03.10.png`,
//! and `15.03.13.png`: count pills, `+ Create a playlist`, inline filter,
//! square cards for Playlists/Albums, and circular portrait cards for Artists.

use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, px,
};

use crate::state::AppStore;
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{album_card, artist_circle_card, cover_box, pill_button, playlist_card};

pub fn render_playlists_grid(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_new_pl: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    let (playlists, show_new, new_title, filter) = {
        let s = store.read(cx);
        (
            s.model.user_playlists.clone(),
            s.model.show_new_playlist_input,
            s.model.new_playlist_title.clone(),
            s.model.library_filter.clone(),
        )
    };

    let q = filter.trim().to_ascii_lowercase();
    let visible: Vec<_> = playlists
        .into_iter()
        .filter(|p| q.is_empty() || p.name.to_ascii_lowercase().contains(&q))
        .collect();

    let store_create = store.clone();

    let mut root = div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(20.0))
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
                                .text_size(px(24.0))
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
                    pill_button("lib-new-pl", "+ Create a playlist", false, theme).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.store.update(cx, |s, cx| {
                                s.model.show_new_playlist_input = !s.model.show_new_playlist_input;
                                cx.notify();
                            });
                            on_focus_new_pl(view, cx);
                        }),
                    ),
                ),
        );

    if show_new {
        root = root.child(
            div()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(theme.bg_surface)
                .border_1()
                .border_color(theme.accent)
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(13.0))
                        .text_color(if new_title.is_empty() {
                            theme.text_muted
                        } else {
                            theme.text_primary
                        })
                        .child(if new_title.is_empty() {
                            "Type new playlist title and press Enter...".to_string()
                        } else {
                            new_title.clone()
                        }),
                )
                .child(
                    pill_button("lib-create-submit", "Create", true, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let title = new_title.clone();
                            store_create.update(cx, |s, cx| s.create_playlist(title, cx));
                        },
                    ),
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
        root = root.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(18.0))
                .children(visible.iter().enumerate().map(|(i, p)| playlist_card(p, i, theme, store, cx))),
        );
    }

    root.into_any_element()
}

pub fn render_albums_grid(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let albums = {
        let s = store.read(cx);
        if !s.model.saved_albums.is_empty() {
            s.model.saved_albums.clone()
        } else {
            s.model
                .charts
                .as_ref()
                .map(|c| c.albums.clone())
                .unwrap_or_default()
        }
    };

    div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(24.0))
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
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(18.0))
                .children(albums.iter().enumerate().map(|(i, a)| album_card(a, i, theme, store, cx))),
        )
        .into_any_element()
}

pub fn render_artists_grid(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let artists = {
        let s = store.read(cx);
        if !s.model.saved_artists.is_empty() {
            s.model.saved_artists.clone()
        } else {
            s.model
                .charts
                .as_ref()
                .map(|c| c.artists.clone())
                .unwrap_or_default()
        }
    };

    div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(24.0))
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
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(20.0))
                .children(
                    artists
                        .iter()
                        .enumerate()
                        .map(|(i, a)| artist_circle_card(a, i, theme, store, cx)),
                ),
        )
        .into_any_element()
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
                .text_size(px(24.0))
                .text_color(theme.text_primary)
                .child("Podcasts"),
        )
        .child(if podcasts.is_empty() {
            div()
                .text_size(px(13.0))
                .text_color(theme.text_secondary)
                .child("Use the top search bar to discover podcasts and episodes.")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .children(podcasts.iter().enumerate().map(|(i, p)| {
                    div()
                        .id(SharedString::from(format!("pod-card-{i}-{}", p.id)))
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
