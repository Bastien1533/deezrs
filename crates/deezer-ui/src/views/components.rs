//! Shared official-Deezer UI building blocks (artwork thumbnails, lavender play
//! buttons, track rows, album/playlist/artist cards, and interactive sliders).

use std::sync::Arc;
use std::time::Duration;

use deezer_audio::player::PlaybackState;
use deezer_core::models::{Album, ArtistInfo, Playlist, Track, upgrade_artwork_url};
use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ObjectFit, ParentElement, SharedString, Styled, StyledImage, div,
    ease_in_out, img, pulsating_between, px, relative,
};
#[cfg(not(target_os = "windows"))]
use gpui::ease_out_quint;

use crate::artwork::{ArtworkLookup, fnv1a_64, select_cover_tier};
use crate::icons::{FilledIcon, Icon, IconName};
use crate::state::{
    AppStore, OverlayState, Route, SortDir, TrackListScope, TrackSort, TrackSortKey,
};
use crate::theme::{ThemeTokens, explicit_badge, format_added_date, format_duration_ms};
use crate::views::RootView;

/// Render cached `RenderImage` artwork (sized to HiDPI display tier) with synced
/// shimmer placeholder while loading and a 180 ms first-decode fade-in.
pub fn cover_box<V: 'static>(
    url: &str,
    size_px: f32,
    radius_px: f32,
    fallback_text: &str,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<V>,
) -> AnyElement {
    let (scale_factor, reduced_motion, lookup) = {
        let s = store.read(cx);
        let sf = s.model.scale_factor;
        let rm = s.model.settings.reduced_motion;
        let tier = select_cover_tier(size_px, sf);
        let upgraded = upgrade_artwork_url(url, tier);
        let tokio = s.tokio.clone();
        let res = s
            .artwork
            .lookup_or_fetch(&upgraded, s.client.as_ref(), &tokio);
        (sf, rm, (upgraded, res))
    };
    let _ = scale_factor;
    let (upgraded_url, lookup) = lookup;
    let url_hash = fnv1a_64(&upgraded_url);

    let frame = div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_none()
        .rounded(px(radius_px))
        .overflow_hidden()
        .bg(theme.bg_surface)
        .flex()
        .items_center()
        .justify_center();

    match lookup {
        ArtworkLookup::Ready { image, should_fade } => {
            let img_el = img(image)
                .size_full()
                .rounded(px(radius_px))
                .object_fit(ObjectFit::Cover);
            let filled = frame.child(img_el);
            #[cfg(not(target_os = "windows"))]
            if should_fade && !reduced_motion {
                return filled
                    .with_animation(
                        SharedString::from(format!("cov-fade-{url_hash:x}-{}", size_px as u32)),
                        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                        |el, d| el.opacity(d.clamp(0.0, 1.0)),
                    )
                    .into_any_element();
            }
            let _ = should_fade;
            filled.into_any_element()
        }
        ArtworkLookup::Loading if !reduced_motion => {
            let shimmer = div()
                .size_full()
                .rounded(px(radius_px))
                .bg(theme.bg_hover)
                .with_animation(
                    SharedString::from(format!("cov-shim-{url_hash:x}-{}", size_px as u32)),
                    Animation::new(Duration::from_millis(1200))
                        .repeat_synced()
                        .with_easing(pulsating_between(0.35, 0.7))
                        .with_max_fps(30.0),
                    |el, alpha| el.opacity(alpha),
                );
            frame.child(shimmer).into_any_element()
        }
        ArtworkLookup::Loading | ArtworkLookup::Empty => {
            let trimmed = fallback_text.trim();
            let fallback_el = if trimmed.is_empty() || trimmed == "♪" {
                Icon::new(IconName::Music)
                    .with_size(px((size_px * 0.40).clamp(12.0, 36.0)))
                    .color(theme.text_muted)
                    .into_any_element()
            } else {
                let letter: String = trimmed
                    .chars()
                    .next()
                    .unwrap_or('♪')
                    .to_ascii_uppercase()
                    .to_string();
                div()
                    .text_size(px((size_px * 0.34).clamp(11.0, 40.0)))
                    .text_color(theme.text_muted)
                    .child(letter)
                    .into_any_element()
            };
            frame.child(fallback_el).into_any_element()
        }
    }
}

/// Deezer signature circular lavender-periwinkle Play / Pause button.
pub fn accent_play_circle(
    id: impl Into<SharedString>,
    size_px: f32,
    is_playing: bool,
    theme: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let icon_sz = (size_px * 0.44).clamp(13.0, 20.0);
    let icon = Icon::filled(if is_playing {
        FilledIcon::Pause
    } else {
        FilledIcon::Play
    })
    .with_size(px(icon_sz))
    .color(theme.text_on_accent);
    div()
        .id(id.into())
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(size_px / 2.0))
        .bg(theme.accent)
        .hover(|s| s.opacity(0.9))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .when(!is_playing, |d| d.pl(px(1.5)))
        .child(icon)
}

/// Subtle icon pill / circle button for transport and header actions.
pub fn icon_button(
    id: impl Into<SharedString>,
    icon: impl Into<Icon>,
    size_px: f32,
    active: bool,
    theme: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let mut icon = icon.into();
    if !icon.has_size() {
        icon = icon.with_size(px((size_px * 0.52).clamp(13.0, 20.0)));
    }
    let color = if active {
        theme.accent
    } else {
        theme.text_secondary
    };
    div()
        .id(id.into())
        .min_w(px(size_px))
        .h(px(size_px))
        .px(px(6.0))
        .rounded(px(size_px / 2.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .child(icon.color(color))
}

/// Pill filter tab (e.g. `All`, `Tracks`, `Albums`, `Artists`) with lavender bottom underline.
pub fn underline_tab(
    id: impl Into<SharedString>,
    label: impl Into<String>,
    active: bool,
    theme: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(12.0))
        .py(px(8.0))
        .cursor_pointer()
        .border_b_2()
        .border_color(if active {
            theme.accent
        } else {
            gpui::transparent_black().into()
        })
        .text_size(px(13.0))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            theme.text_primary
        } else {
            theme.text_secondary
        })
        .hover(|s| s.text_color(theme.text_primary))
        .child(label.into())
}

/// Square Playlist card styled like the official Deezer Playlists grid screenshot.
pub fn playlist_card(
    pl: &Playlist,
    idx: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let pl_open = pl.clone();
    let pl_play = pl.clone();
    let pl_dl = pl.clone();
    let store_open = store.clone();
    let store_play = store.clone();
    let store_dl = store.clone();
    let id = SharedString::from(format!("pl-card-{idx}-{}", pl.id));
    let grp = SharedString::from(format!("pl-grp-{idx}-{}", pl.id));

    div()
        .id(id)
        .group(grp.clone())
        .w(px(176.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let pl = pl_open.clone();
            store_open.update(cx, |s, cx| s.open_playlist(pl, cx));
        })
        .child(
            div()
                .relative()
                .rounded(px(8.0))
                .child(cover_box(
                    &pl.artwork_url,
                    176.0,
                    8.0,
                    &pl.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .id(SharedString::from(format!("pl-play-{idx}-{}", pl.id)))
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded(px(17.0))
                        .bg(theme.accent)
                        .opacity(0.0)
                        .group_hover(grp.clone(), |s| s.opacity(1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(theme.text_on_accent)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let pid = pl_play.id.clone();
                            let pname = pl_play.name.clone();
                            store_play.update(cx, |s, cx| s.play_playlist_id(pid, pname, cx));
                        })
                        .pl(px(1.5))
                        .child(
                            Icon::filled(FilledIcon::Play)
                                .with_size(px(14.0))
                                .color(theme.text_on_accent),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("pl-dl-{idx}-{}", pl.id)))
                        .absolute()
                        .bottom(px(8.0))
                        .right(px(8.0))
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(15.0))
                        .bg(theme.bg_chrome)
                        .opacity(0.85)
                        .group_hover(grp, |s| s.opacity(1.0))
                        .hover(|s| s.bg(theme.bg_hover))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let pid = pl_dl.id.clone();
                            store_dl.update(cx, |s, cx| s.download_playlist(pid, cx));
                        })
                        .child(
                            Icon::new(IconName::Download)
                                .small()
                                .color(theme.text_primary),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .truncate()
                .child(pl.name.clone()),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .truncate()
                .child(format!(
                    "{}{}",
                    if pl.owner.is_empty() {
                        String::new()
                    } else {
                        format!("{} · ", pl.owner)
                    },
                    if pl.track_count > 0 {
                        format!("{} tracks", pl.track_count)
                    } else {
                        "Playlist".to_string()
                    }
                )),
        )
        .into_any_element()
}

/// Square Album card styled like the official Deezer Albums grid & Dashboard carousels.
pub fn album_card(
    album: &Album,
    idx: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let alb_open = album.clone();
    let alb_play = album.clone();
    let alb_dl = album.clone();
    let store_open = store.clone();
    let store_play = store.clone();
    let store_dl = store.clone();
    let artist_line: String = album
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let grp = SharedString::from(format!("alb-grp-{idx}-{}", album.id));

    div()
        .id(SharedString::from(format!("alb-card-{idx}-{}", album.id)))
        .group(grp.clone())
        .w(px(176.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let alb = alb_open.clone();
            store_open.update(cx, |s, cx| s.open_album(alb, cx));
        })
        .child(
            div()
                .relative()
                .rounded(px(8.0))
                .child(cover_box(
                    &album.artwork_url,
                    176.0,
                    8.0,
                    &album.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .id(SharedString::from(format!("alb-play-{idx}-{}", album.id)))
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded(px(17.0))
                        .bg(theme.accent)
                        .opacity(0.0)
                        .group_hover(grp.clone(), |s| s.opacity(1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(theme.text_on_accent)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let aid = alb_play.id.clone();
                            let aname = alb_play.name.clone();
                            store_play.update(cx, |s, cx| s.play_album_id(aid, aname, cx));
                        })
                        .pl(px(1.5))
                        .child(
                            Icon::filled(FilledIcon::Play)
                                .with_size(px(14.0))
                                .color(theme.text_on_accent),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("alb-dl-{idx}-{}", album.id)))
                        .absolute()
                        .bottom(px(8.0))
                        .right(px(8.0))
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(15.0))
                        .bg(theme.bg_chrome)
                        .opacity(0.85)
                        .group_hover(grp, |s| s.opacity(1.0))
                        .hover(|s| s.bg(theme.bg_hover))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let aid = alb_dl.id.clone();
                            store_dl.update(cx, |s, cx| s.download_album(aid, cx));
                        })
                        .child(
                            Icon::new(IconName::Download)
                                .small()
                                .color(theme.text_primary),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .truncate()
                .child(album.name.clone()),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .truncate()
                .child(if artist_line.is_empty() {
                    album.release_date.clone()
                } else {
                    artist_line
                }),
        )
        .into_any_element()
}

/// Circular Artist portrait card matching the official Deezer Artists grid screenshot.
pub fn artist_circle_card(
    artist: &ArtistInfo,
    idx: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let aid = artist.id.clone();
    let aid_mix = artist.id.clone();
    let aname_mix = artist.name.clone();
    let store_open = store.clone();
    let store_mix = store.clone();
    let grp = SharedString::from(format!("art-grp-{idx}-{}", artist.id));

    div()
        .id(SharedString::from(format!("art-card-{idx}-{}", artist.id)))
        .group(grp.clone())
        .w(px(164.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let id = aid.clone();
            store_open.update(cx, |s, cx| s.open_artist(id, cx));
        })
        .child(
            div()
                .relative()
                .rounded(px(74.0))
                .child(cover_box(
                    &artist.artwork_url,
                    148.0,
                    74.0,
                    &artist.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .id(SharedString::from(format!("art-mix-{idx}-{}", artist.id)))
                        .absolute()
                        .bottom(px(6.0))
                        .right(px(6.0))
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded(px(17.0))
                        .bg(theme.accent)
                        .opacity(0.0)
                        .group_hover(grp, |s| s.opacity(1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(theme.text_on_accent)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let id = aid_mix.clone();
                            let name = aname_mix.clone();
                            store_mix.update(cx, |s, cx| s.start_artist_mix(id, name, cx));
                        })
                        .pl(px(1.5))
                        .child(
                            Icon::filled(FilledIcon::Play)
                                .with_size(px(14.0))
                                .color(theme.text_on_accent),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .truncate()
                .child(artist.name.clone()),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(if artist.nb_fans > 0 {
                    format!("{} fans", format_fans(artist.nb_fans))
                } else {
                    "Artist".to_string()
                }),
        )
        .into_any_element()
}

/// Column visibility flags for shared track tables & headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackColumns {
    pub show_album: bool,
    pub show_added: bool,
    pub show_track_number: bool,
}

impl TrackColumns {
    pub fn album() -> Self {
        Self {
            show_album: false,
            show_added: false,
            show_track_number: true,
        }
    }

    pub fn playlist() -> Self {
        Self {
            show_album: true,
            show_added: true,
            show_track_number: false,
        }
    }

    pub fn standard() -> Self {
        Self {
            show_album: true,
            show_added: false,
            show_track_number: false,
        }
    }

    pub fn compact() -> Self {
        Self {
            show_album: false,
            show_added: false,
            show_track_number: false,
        }
    }
}

/// Compact sort pill bar rendered above track tables (`Default`, `Title`, `Artist`, optional `Album`/`Added`, `Time`).
pub fn track_sort_bar(
    id_prefix: &str,
    scope: TrackListScope,
    sort: TrackSort,
    cols: TrackColumns,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let mut keys = vec![
        (TrackSortKey::Default, "Default", "def"),
        (TrackSortKey::Title, "Title", "title"),
        (TrackSortKey::Artist, "Artist", "artist"),
    ];
    if cols.show_album {
        keys.push((TrackSortKey::Album, "Album", "album"));
    }
    if cols.show_added {
        keys.push((TrackSortKey::Added, "Added", "added"));
    }
    keys.push((TrackSortKey::Duration, "Time", "time"));

    let mut row = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .mr(px(4.0))
                .child("Sort:"),
        );

    for (key, label, slug) in keys {
        let active = sort.key == key;
        let arrow_icon = if active && key != TrackSortKey::Default {
            Some(match sort.dir {
                SortDir::Asc => IconName::ArrowUp,
                SortDir::Desc => IconName::ArrowDown,
            })
        } else {
            None
        };
        let fg_color = if active {
            theme.text_on_accent
        } else {
            theme.text_secondary
        };
        let store_click = store.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("sort-{id_prefix}-{slug}")))
                .px(px(10.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .cursor_pointer()
                .bg(if active {
                    theme.accent
                } else {
                    theme.bg_surface
                })
                .hover(|s| {
                    if active {
                        s.opacity(0.92)
                    } else {
                        s.bg(theme.bg_hover)
                    }
                })
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg_color)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    store_click.update(cx, |s, cx| s.toggle_track_sort(scope, key, cx));
                })
                .child(label)
                .when_some(arrow_icon, |el, ic| {
                    el.child(Icon::new(ic).xsmall().color(fg_color))
                }),
        );
    }

    row.into_any_element()
}

/// Interactive track table column header aligned identically to [`track_row`].
pub fn track_table_header(
    id_prefix: &str,
    scope: TrackListScope,
    sort: TrackSort,
    cols: TrackColumns,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let col_label = |slug: &str,
                     title: &'static str,
                     key: TrackSortKey,
                     right_align: bool|
     -> gpui::Stateful<gpui::Div> {
        let active = sort.key == key;
        let chevron = if active {
            Some(match sort.dir {
                SortDir::Asc => IconName::ChevronUp,
                SortDir::Desc => IconName::ChevronDown,
            })
        } else {
            None
        };
        let fg = if active {
            theme.accent
        } else {
            theme.text_muted
        };
        let s_click = store.clone();
        let mut el = div()
            .id(SharedString::from(format!("hdr-{id_prefix}-{slug}")))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(3.0))
            .text_color(fg)
            .hover(|s| s.text_color(theme.text_primary))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                s_click.update(cx, |s, cx| s.toggle_track_sort(scope, key, cx));
            });
        if right_align {
            el = el.justify_end();
        }
        el.child(title)
            .when_some(chevron, |d, ic| d.child(Icon::new(ic).xsmall().color(fg)))
    };

    div()
        .flex_none()
        .px(px(12.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .gap(px(12.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .child(
            col_label("track", "TRACK", TrackSortKey::Title, false)
                .flex_1()
                .min_w(px(180.0)),
        )
        .child(div().w(px(124.0)).flex_none())
        .child(
            col_label("artist", "ARTIST", TrackSortKey::Artist, false)
                .w(px(160.0))
                .flex_none(),
        )
        .when(cols.show_album, |el| {
            el.child(
                col_label("album", "ALBUM", TrackSortKey::Album, false)
                    .w(px(160.0))
                    .flex_none(),
            )
        })
        .when(cols.show_added, |el| {
            el.child(
                col_label("added", "ADDED", TrackSortKey::Added, true)
                    .w(px(84.0))
                    .flex_none(),
            )
        })
        .child(
            col_label("time", "TIME", TrackSortKey::Duration, true)
                .w(px(52.0))
                .flex_none(),
        )
        .into_any_element()
}

/// Track row matching the official Deezer Album / Playlist / Search tables:
/// Cover thumb, track title (+ active lavender highlight), `E` badge, lyrics mic icon,
/// heart (`♥`), `...` context menu, artist name, optional album name, optional added date, duration.
#[allow(clippy::too_many_arguments)]
pub fn track_row(
    track: &Track,
    row_idx: usize,
    all_tracks: &Arc<Vec<Track>>,
    source_label: &str,
    cols: TrackColumns,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (is_current, is_playing, reduced_motion, is_fav) = {
        let s = store.read(cx);
        (
            s.model.queue.current().map(|t| t.id.as_str()) == Some(track.id.as_str()),
            matches!(s.model.playback_state, PlaybackState::Playing),
            s.model.settings.reduced_motion,
            s.model.favorite_ids.contains(&track.id),
        )
    };

    let play_tracks = Arc::clone(all_tracks);
    let fav_tracks = Arc::clone(all_tracks);
    let lyr_tracks = Arc::clone(all_tracks);
    let dl_tracks = Arc::clone(all_tracks);
    let menu_tracks = Arc::clone(all_tracks);
    let play_source = source_label.to_string();
    let store_play = store.clone();
    let store_fav = store.clone();
    let store_lyr = store.clone();
    let store_dl = store.clone();
    let store_menu = store.clone();
    let store_art = store.clone();

    let first_artist_id = track.artists.first().map(|a| a.id.clone()).unwrap_or_default();

    let mut row = div()
        .id(SharedString::from(format!("trk-row-{row_idx}-{}", track.id)))
        .w_full()
        .h(px(52.0))
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(theme.bg_hover))
        .bg(if is_current {
            theme.bg_surface
        } else {
            gpui::transparent_black().into()
        })
        .flex()
        .items_center()
        .gap(px(12.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let list = play_tracks.as_ref().clone();
            let src = play_source.clone();
            store_play.update(cx, |s, cx| s.play_tracks(list, row_idx, src, cx));
        })
        // Cover thumb + track number + title + E badge
        .child(
            div()
                .flex_1()
                .min_w(px(180.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(cover_box(
                    &track.artwork_url,
                    38.0,
                    4.0,
                    &track.name,
                    theme,
                    store,
                    cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(if is_current {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_current {
                                    theme.accent
                                } else {
                                    theme.text_primary
                                })
                                .truncate()
                                .child(if track.track_number > 0 && cols.show_track_number {
                                    format!("{}. {}", track.track_number, track.name)
                                } else {
                                    track.name.clone()
                                }),
                        )
                        .when(is_current, |el| {
                            el.child(mini_eq_bars(
                                row_idx,
                                is_playing && !reduced_motion,
                                theme,
                            ))
                        })
                        .when(track.explicit, |el| el.child(explicit_badge(theme, false))),
                ),
        )
        // Action icons: lyrics mic, heart, download, ...
        .child(
            div()
                .w(px(124.0))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    icon_button(
                        SharedString::from(format!("trk-lyr-{row_idx}")),
                        IconName::MicVocal,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        if let Some(t) = lyr_tracks.get(row_idx).cloned() {
                            store_lyr.update(cx, |s, cx| {
                                s.play_single_track(t.clone(), "Lyrics", cx);
                                s.load_lyrics(t.id, cx);
                                s.model.overlay =
                                    OverlayState::QueueOverlay(crate::state::NowPlayingTab::Lyrics);
                                cx.notify();
                            });
                        }
                    }),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("trk-fav-{row_idx}")),
                        if is_fav {
                            Icon::filled(FilledIcon::Heart)
                        } else {
                            Icon::new(IconName::Heart)
                        },
                        28.0,
                        is_fav,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        if let Some(t) = fav_tracks.get(row_idx).cloned() {
                            store_fav.update(cx, |s, cx| s.toggle_favorite(t, cx));
                        }
                    }),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("trk-dl-{row_idx}")),
                        IconName::Download,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        if let Some(t) = dl_tracks.get(row_idx).cloned() {
                            store_dl.update(cx, |s, cx| s.download_track(t, cx));
                        }
                    }),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("trk-more-{row_idx}")),
                        IconName::Ellipsis,
                        28.0,
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        if let Some(t) = menu_tracks.get(row_idx).cloned() {
                            store_menu.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::TrackContextMenu(Box::new(t));
                                cx.notify();
                            });
                        }
                    }),
                ),
        )
        // Artist column
        .child(
            div()
                .id(SharedString::from(format!("trk-art-{row_idx}")))
                .w(px(160.0))
                .flex_none()
                .text_size(px(12.0))
                .text_color(theme.text_secondary)
                .hover(|s| s.text_color(theme.text_primary))
                .truncate()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    if !first_artist_id.is_empty() {
                        cx.stop_propagation();
                        let id = first_artist_id.clone();
                        store_art.update(cx, |s, cx| s.open_artist(id, cx));
                    }
                })
                .child(track.artist_line()),
        );

    if cols.show_album {
        let store_alb = store.clone();
        let alb_id = track.album_id.clone();
        let alb_title = track.album_name.clone();
        let alb_art = track.artwork_url.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("trk-alb-{row_idx}")))
                .w(px(160.0))
                .flex_none()
                .text_size(px(12.0))
                .text_color(theme.text_secondary)
                .hover(|s| s.text_color(theme.text_primary))
                .truncate()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    if !alb_id.is_empty() {
                        cx.stop_propagation();
                        let alb = Album {
                            id: alb_id.clone(),
                            name: alb_title.clone(),
                            artwork_url: alb_art.clone(),
                            ..Default::default()
                        };
                        store_alb.update(cx, |s, cx| s.open_album(alb, cx));
                    }
                })
                .child(track.album_name.clone()),
        );
    }

    if cols.show_added {
        row = row.child(
            div()
                .w(px(84.0))
                .flex_none()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .text_right()
                .child(format_added_date(track.added_at)),
        );
    }

    // Duration column
    row = row.child(
        div()
            .w(px(52.0))
            .flex_none()
            .text_size(px(12.0))
            .text_color(theme.text_muted)
            .text_right()
            .child(format_duration_ms(track.duration_ms)),
    );

    row.into_any_element()
}

/// Interactive horizontal progress/value bar (`fraction` in `0.0..=1.0`).
/// Clicking anywhere along `width_px` calls `on_select(fraction)`.
pub fn interactive_bar(
    id: impl Into<SharedString>,
    width_px: f32,
    height_px: f32,
    fraction: f32,
    fill_color: gpui::Rgba,
    theme: &ThemeTokens,
    on_select: impl Fn(f32, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let clamped = fraction.clamp(0.0, 1.0);
    div()
        .id(id.into())
        .w(px(width_px))
        .h(px(height_px.max(14.0)))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            // Compute normalized horizontal position using viewport bounds fallback or
            // explicit bar geometry; estimate offset when clicking inside bottom controls.
            let win_w: f32 = window.viewport_size().width.into();
            let x_pos: f32 = ev.position.x.into();
            // Approximate normalized position from click relative to centered or right-aligned track:
            // Better: map inside [0..1] safely via modulo/clamp or allow exact ratio callbacks.
            let frac = if width_px > 0.0 && x_pos >= 0.0 && x_pos <= width_px {
                x_pos / width_px
            } else {
                // Fallback heuristic if container starts after left edge: use centered assumption.
                let start = ((win_w - width_px) * 0.5).max(0.0);
                ((x_pos - start) / width_px).clamp(0.0, 1.0)
            };
            on_select(frac.clamp(0.0, 1.0), cx);
        })
        .child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(theme.border_strong)
                .overflow_hidden()
                .child(
                    div()
                        .w(relative(clamped))
                        .h_full()
                        .rounded(px(2.0))
                        .bg(fill_color),
                ),
        )
}

/// Synced 3-bar active track equalizer indicator.
fn mini_eq_bars(row_idx: usize, animate: bool, theme: &ThemeTokens) -> AnyElement {
    let base_heights = [6.0_f32, 11.0, 8.0];
    let bars = (0..3).map(|b| {
        let bh = base_heights[b];
        if animate {
            let amp = 4.0 + b as f32 * 2.0;
            div()
                .w(px(3.0))
                .h(px(bh))
                .rounded(px(1.5))
                .bg(theme.accent)
                .with_animation(
                    SharedString::from(format!("trk-eq-{row_idx}-{b}")),
                    Animation::new(Duration::from_millis(700))
                        .repeat_synced()
                        .with_easing(ease_in_out)
                        .with_max_fps(30.0),
                    move |el, d| {
                        let phase = ((d + (b as f32) * 0.33) % 1.0) * std::f32::consts::TAU;
                        let h = 4.0 + (phase.sin() * 0.5 + 0.5) * amp;
                        el.h(px(h))
                    },
                )
                .into_any_element()
        } else {
            div()
                .w(px(3.0))
                .h(px(bh))
                .rounded(px(1.5))
                .bg(theme.accent)
                .into_any_element()
        }
    });

    div()
        .h(px(14.0))
        .flex_none()
        .flex()
        .items_end()
        .gap(px(2.0))
        .children(bars)
        .into_any_element()
}

/// Clickable route link badge helper.
pub fn pill_button(
    id: impl Into<SharedString>,
    label: impl Into<String>,
    filled_accent: bool,
    theme: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(14.0))
        .py(px(6.0))
        .rounded(px(999.0))
        .cursor_pointer()
        .bg(if filled_accent {
            theme.accent
        } else {
            theme.bg_surface
        })
        .hover(|s| {
            if filled_accent {
                s.opacity(0.9)
            } else {
                s.bg(theme.bg_hover)
            }
        })
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if filled_accent {
            theme.text_on_accent
        } else {
            theme.text_primary
        })
        .child(label.into())
}

/// Rounded pill button with a leading Lucide/filled [`Icon`].
pub fn pill_button_icon(
    id: impl Into<SharedString>,
    icon: impl Into<Icon>,
    label: impl Into<String>,
    filled_accent: bool,
    theme: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let fg = if filled_accent {
        theme.text_on_accent
    } else {
        theme.text_primary
    };
    let mut icon = icon.into();
    if !icon.has_size() {
        icon = icon.small();
    }
    div()
        .id(id.into())
        .px(px(14.0))
        .py(px(6.0))
        .rounded(px(999.0))
        .cursor_pointer()
        .bg(if filled_accent {
            theme.accent
        } else {
            theme.bg_surface
        })
        .hover(|s| {
            if filled_accent {
                s.opacity(0.9)
            } else {
                s.bg(theme.bg_hover)
            }
        })
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(icon.color(fg))
        .child(label.into())
}

pub fn format_fans(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn route_title(route: &Route) -> &'static str {
    match route {
        Route::Login => "Sign in",
        Route::Home => "Home",
        Route::Explore => "Explore",
        Route::Search => "Search",
        Route::FavouriteTracks => "Favourite tracks",
        Route::Playlists => "Playlists",
        Route::Albums => "Albums",
        Route::Artists => "Artists",
        Route::Podcasts => "Podcasts",
        Route::Downloads => "Downloads",
        Route::AlbumDetail(_) => "Album",
        Route::PlaylistDetail(_) => "Playlist",
        Route::SmartTracklistDetail(_) => "Smart tracklist",
        Route::ArtistDetail(_) => "Artist",
        Route::ChannelDetail(_) => "Channel",
        Route::Settings => "Settings",
    }
}

/// Blinking vertical text-cursor caret rendered inside an active text input.
pub fn text_caret(
    id: impl Into<SharedString>,
    theme: &ThemeTokens,
    reduced_motion: bool,
) -> AnyElement {
    let caret = div()
        .w(px(1.5))
        .h(px(15.0))
        .flex_none()
        .rounded(px(1.0))
        .bg(theme.accent);
    if reduced_motion {
        return caret.into_any_element();
    }
    caret
        .with_animation(
            id.into(),
            Animation::new(Duration::from_millis(1060))
                .repeat_synced()
                .with_easing(pulsating_between(0.0, 1.0))
                .with_max_fps(30.0),
            |el, delta| {
                let alpha = if delta >= 0.45 { 1.0 } else { 0.0 };
                el.opacity(alpha)
            },
        )
        .into_any_element()
}

use gpui::prelude::FluentBuilder as _;

/// Configuration for [`text_input_box`].
pub struct TextInputBoxProps<'a> {
    pub id: SharedString,
    pub display_text: String,
    pub placeholder: &'a str,
    pub is_empty: bool,
    pub focused: bool,
    pub reduced_motion: bool,
    pub multiline: bool,
    pub height_px: f32,
    pub text_size_px: f32,
    pub theme: &'a ThemeTokens,
}

/// Shared single-line or multi-line rounded text input with `.cursor_text()`
/// and blinking [`text_caret`].
pub fn text_input_box(
    props: TextInputBoxProps<'_>,
    cx: &mut Context<RootView>,
    on_focus: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let caret_id = SharedString::from(format!("{}-caret", props.id));
    let mut box_el = div()
        .id(props.id)
        .w_full()
        .px(px(12.0))
        .rounded(px(8.0))
        .bg(props.theme.bg_surface)
        .border_1()
        .border_color(if props.focused {
            props.theme.accent.into()
        } else {
            gpui::transparent_black()
        })
        .cursor_text()
        .flex()
        .gap(px(2.0))
        .text_size(px(props.text_size_px))
        .text_color(if props.is_empty {
            props.theme.text_muted
        } else {
            props.theme.text_primary
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, _, cx| {
                on_focus(view, cx);
            }),
        );

    box_el = if props.multiline {
        box_el.min_h(px(props.height_px)).py(px(10.0)).items_start()
    } else {
        box_el.h(px(props.height_px)).items_center()
    };

    box_el
        .when(props.focused && props.is_empty, |d| {
            d.child(text_caret(caret_id.clone(), props.theme, props.reduced_motion))
        })
        .child(
            div()
                .when(!props.multiline, |d| d.truncate())
                .child(if props.is_empty {
                    props.placeholder.to_string()
                } else {
                    props.display_text
                }),
        )
        .when(props.focused && !props.is_empty, |d| {
            d.child(text_caret(caret_id, props.theme, props.reduced_motion))
        })
}

/// Shared dimmed modal backdrop + elevated card container.
pub fn modal_frame(
    id_prefix: &str,
    width_px: f32,
    theme: &ThemeTokens,
    on_close: impl Fn(&mut gpui::App) + 'static,
    content: impl FnOnce(gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div>,
) -> AnyElement {
    let card = div()
        .id(SharedString::from(format!("{id_prefix}-card")))
        .w(px(width_px))
        .max_w_full()
        .p(px(24.0))
        .rounded(px(16.0))
        .bg(theme.bg_chrome)
        .shadow(vec![gpui::BoxShadow {
            color: gpui::hsla(0.0, 0.0, 0.0, 0.55),
            offset: gpui::point(px(0.0), px(16.0)),
            blur_radius: px(40.0),
            spread_radius: px(4.0),
            inset: false,
        }])
        .flex()
        .flex_col()
        .gap(px(16.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    div()
        .id(SharedString::from(format!("{id_prefix}-backdrop")))
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.65))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_close(cx))
        .child(content(card))
        .into_any_element()
}
