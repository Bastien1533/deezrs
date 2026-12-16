//! Official Deezer Artist Page (`ArtistView`).
//!
//! Matches `screenshots/Screenshot 2026-12-16 at 15.04.21.png`:
//! - 210×210 circular portrait hero + bold title + fan count
//! - Pill lavender `▶ Mix` button + heart
//! - Sub-tabs: `Discography`, `Top tracks`, `Similar artists`, `Playlists`
//! - 2-column split body:
//!   * Left (~70%): Rounded `#121216` "Top tracks" card + Latest release / Albums grid
//!   * Right (~30%): Compact "Playlists" / "Similar artists" sidebar with circular avatars

use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, div, px,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::state::{AppStore, ArtistTab, TrackListScope, apply_track_sort_and_filter};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{
    TrackColumns, album_card, artist_circle_card, cover_box, format_fans, icon_button,
    pill_button_icon, track_row, track_sort_bar, track_table_header, underline_tab,
};

pub fn render_artist_page(
    bp: Breakpoint,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (page_opt, loading, tab, charts_playlists, artist_sort) = {
        let s = store.read(cx);
        (
            s.model.detail_artist.clone(),
            s.model.detail_loading,
            s.model.artist_tab,
            s.model
                .charts
                .as_ref()
                .map(|c| c.playlists.clone())
                .unwrap_or_default(),
            s.model.artist_sort,
        )
    };

    let Some(page) = page_opt else {
        return div()
            .p(px(28.0))
            .text_size(px(14.0))
            .text_color(theme.text_secondary)
            .child(if loading {
                "Loading artist profile..."
            } else {
                "Select an artist to view their discography."
            })
            .into_any_element();
    };

    let artist = &page.artist;
    let is_fav_artist = store.read(cx).model.favorite_artist_ids.contains(&artist.id);
    let artist_fav = artist.clone();
    let store_mix = store.clone();
    let store_fav = store.clone();
    let aid_mix = artist.id.clone();
    let aname_mix = artist.name.clone();

    let mut root = div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(20.0))
        // Hero Header with circular portrait
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(24.0))
                .child(cover_box(
                    &artist.artwork_url,
                    200.0,
                    100.0,
                    &artist.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .font_family(theme.font_display)
                                .text_size(px(38.0))
                                .text_color(theme.text_primary)
                                .child(artist.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_secondary)
                                .child(format!("{} fans", format_fans(artist.nb_fans))),
                        ),
                ),
        )
        // Lavender "▶ Mix" pill button + sub-tabs
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    pill_button_icon("art-mix-btn", FilledIcon::Play, "Mix", true, theme)
                        .on_mouse_down(
                            MouseButton::Left,
                            move |_, _, cx| {
                                let id = aid_mix.clone();
                                let name = aname_mix.clone();
                                store_mix.update(cx, |s, cx| {
                                    if s.client.is_some() {
                                        s.start_artist_mix(id, name, cx);
                                    } else {
                                        let top = page.top.clone();
                                        s.play_tracks(top, 0, name, cx);
                                    }
                                });
                            },
                        ),
                )
                .child(
                    icon_button(
                        "art-fav-btn",
                        if is_fav_artist {
                            Icon::filled(FilledIcon::Heart)
                        } else {
                            Icon::new(IconName::Heart)
                        },
                        34.0,
                        is_fav_artist,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let a = artist_fav.clone();
                        store_fav.update(cx, |s, cx| s.toggle_favorite_artist(a, cx));
                    }),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .children(
                    [
                        (ArtistTab::Discography, "Discography"),
                        (ArtistTab::TopTracks, "Top tracks"),
                        (ArtistTab::SimilarArtists, "Similar artists"),
                        (ArtistTab::Playlists, "Playlists"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (t, label))| {
                        let s_tab = store.clone();
                        underline_tab(
                            SharedString::from(format!("art-tab-{i}")),
                            label,
                            tab == t,
                            theme,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            s_tab.update(cx, |s, cx| {
                                s.model.artist_tab = t;
                                cx.notify();
                            });
                        })
                    }),
                ),
        );

    let artist_page = store.read(cx).model.detail_artist.clone().unwrap();

    let top_arc = apply_track_sort_and_filter(&Arc::new(artist_page.top.clone()), "", artist_sort);

    match tab {
        ArtistTab::TopTracks => {
            let cols = TrackColumns::standard();
            root = root.child(
                div()
                    .p(px(16.0))
                    .rounded(px(12.0))
                    .bg(theme.bg_chrome)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(track_sort_bar(
                        "artist-top",
                        TrackListScope::Artist,
                        artist_sort,
                        cols,
                        theme,
                        store,
                    ))
                    .child(track_table_header(
                        "artist-top",
                        TrackListScope::Artist,
                        artist_sort,
                        cols,
                        theme,
                        store,
                    ))
                    .children(top_arc.iter().enumerate().map(|(i, tr)| {
                        track_row(
                            tr,
                            i,
                            &top_arc,
                            &artist_page.artist.name,
                            cols,
                            theme,
                            store,
                            cx,
                        )
                    })),
            );
        }
        ArtistTab::SimilarArtists => {
            root = root.child(
                div().flex().flex_wrap().gap(px(16.0)).children(
                    artist_page
                        .related
                        .iter()
                        .enumerate()
                        .map(|(i, a)| artist_circle_card(a, i, theme, store, cx)),
                ),
            );
        }
        ArtistTab::Playlists => {
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(charts_playlists.iter().take(10).enumerate().map(|(i, pl)| {
                        let s_pl = store.clone();
                        let pl_clone = pl.clone();
                        div()
                            .id(SharedString::from(format!("art-pl-row-{i}")))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme.bg_chrome)
                            .hover(|s| s.bg(theme.bg_surface))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_pl.update(cx, |s, cx| s.open_playlist(pl_clone.clone(), cx));
                            })
                            .child(cover_box(
                                &pl.artwork_url,
                                44.0,
                                6.0,
                                &pl.name,
                                theme,
                                store,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_primary)
                                    .child(pl.name.clone()),
                            )
                    })),
            );
        }
        ArtistTab::Discography => {
            // 2-column official Deezer layout: Top tracks + Albums on left, Similar artists on right.
            let disco_cols = TrackColumns::compact();
            let left_col = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(22.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(theme.text_primary)
                                        .child("Top tracks"),
                                )
                                .child(track_sort_bar(
                                    "artist-disco",
                                    TrackListScope::Artist,
                                    artist_sort,
                                    disco_cols,
                                    theme,
                                    store,
                                )),
                        )
                        .child(
                            div()
                                .p(px(10.0))
                                .rounded(px(12.0))
                                .bg(theme.bg_chrome)
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(track_table_header(
                                    "artist-disco",
                                    TrackListScope::Artist,
                                    artist_sort,
                                    disco_cols,
                                    theme,
                                    store,
                                ))
                                .children(top_arc.iter().take(5).enumerate().map(|(i, t)| {
                                    track_row(
                                        t,
                                        i,
                                        &top_arc,
                                        &artist_page.artist.name,
                                        disco_cols,
                                        theme,
                                        store,
                                        cx,
                                    )
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child("Albums & Releases"),
                        )
                        .child(
                            div().flex().flex_wrap().gap(px(14.0)).children(
                                artist_page
                                    .albums
                                    .iter()
                                    .take(12)
                                    .enumerate()
                                    .map(|(i, a)| album_card(a, i, theme, store, cx)),
                            ),
                        ),
                );

            let right_col = div()
                .w(px(280.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary)
                        .child("Similar artists"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(artist_page.related.iter().take(8).enumerate().map(|(i, sim)| {
                            let s_sim = store.clone();
                            let sid = sim.id.clone();
                            div()
                                .id(SharedString::from(format!("art-sim-{i}-{}", sim.id)))
                                .p(px(6.0))
                                .rounded(px(8.0))
                                .hover(|s| s.bg(theme.bg_surface))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let id = sid.clone();
                                    s_sim.update(cx, |s, cx| s.open_artist(id, cx));
                                })
                                .child(cover_box(
                                    &sim.artwork_url,
                                    40.0,
                                    20.0,
                                    &sim.name,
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
                                                .child(sim.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(theme.text_muted)
                                                .child(format!("{} fans", format_fans(sim.nb_fans))),
                                        ),
                                )
                        })),
                );

            if bp == Breakpoint::Expanded {
                root = root.child(div().w_full().flex().items_start().gap(px(24.0)).child(left_col).child(right_col));
            } else {
                root = root.child(left_col).child(right_col);
            }
        }
    }

    root.into_any_element()
}
