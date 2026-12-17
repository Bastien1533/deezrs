//! Persistent 3-zone official-Deezer shell (`RootView`) + Responsive Compact mode
//! + Overlays (`RecentSearches`, `SoundPopover`, `TrackContextMenu`, `QueueOverlay`).

use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use deezer_core::models::{Playlist, PlaylistStatus, Track, upgrade_artwork_url};
use gpui::{
    Animation, AnimationExt as _, AnyElement, AppContext, ClipboardEntry, Context, Entity,
    FocusHandle, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ObjectFit, ParentElement, Render, ScrollHandle, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, div, ease_out_quint, img, px,
    uniform_list,
};

use crate::artwork::select_cover_tier;
use crate::icons::{APP_ICON_PATH, FilledIcon, Icon, IconName};
use crate::layout::Breakpoint;
use crate::platform::CloudWritePolicy;
use crate::state::{AppStore, CloudWriteAction, OverlayState, Route};
use crate::theme::{ThemeTokens, quality_badge};
use crate::views::components::{cover_box, icon_button, pill_button, pill_button_icon, text_caret};
use crate::views::player_bar::PlayerBarView;
use crate::views::{
    artist, connect, detail, downloads, home, library, login, player_bar, queue_overlay, search,
    settings,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveInput {
    #[default]
    None,
    Search,
    DetailFilter,
    NewPlaylist,
    NewPlaylistDescription,
    RenamePlaylist,
    EditPlaylistDescription,
    Arl,
    FolderTemplate,
    TrackTemplate,
}

pub struct RootView {
    pub store: Entity<AppStore>,
    pub player_bar: Entity<PlayerBarView>,
    pub focus_handle: FocusHandle,
    active_input: ActiveInput,
    home_recent_scroll: ScrollHandle,
    home_charts_scroll: ScrollHandle,
    home_feed_scrolls: HashMap<String, ScrollHandle>,
}

impl RootView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let store_for_act = store.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                store_for_act.update(cx, |s, cx| {
                    s.pull_cloud_queue_once(false, cx);
                    if s.model.settings.library_auto_sync {
                        s.sync_library(false, cx);
                    }
                });
            }
        })
        .detach();
        let store_for_pb = store.clone();
        let player_bar = cx.new(|cx| PlayerBarView::new(store_for_pb, window, cx));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            store,
            player_bar,
            focus_handle,
            active_input: ActiveInput::None,
            home_recent_scroll: ScrollHandle::new(),
            home_charts_scroll: ScrollHandle::new(),
            home_feed_scrolls: HashMap::new(),
        }
    }

    pub fn active_input(&self) -> ActiveInput {
        self.active_input
    }

    pub fn set_active_input(&mut self, target: ActiveInput, cx: &mut Context<Self>) {
        self.active_input = target;
        if target == ActiveInput::Search {
            self.store.update(cx, |s, cx| {
                if !s.model.recent_searches.is_empty() && s.model.search_query.is_empty() {
                    s.model.overlay = OverlayState::RecentSearches;
                }
                cx.notify();
            });
        }
        cx.notify();
    }

    fn apply_text_delta(&mut self, inserted: Option<&str>, backspace: bool, cx: &mut Context<Self>) {
        let target = self.active_input;
        if target == ActiveInput::None {
            return;
        }
        self.store.update(cx, |s, cx| {
            let buf: &mut String = match target {
                ActiveInput::None => return,
                ActiveInput::Search => &mut s.model.search_query,
                ActiveInput::DetailFilter => &mut s.model.detail_filter,
                ActiveInput::NewPlaylist => &mut s.model.new_playlist_title,
                ActiveInput::NewPlaylistDescription => &mut s.model.new_playlist_description,
                ActiveInput::RenamePlaylist => &mut s.model.rename_playlist_input,
                ActiveInput::EditPlaylistDescription => &mut s.model.rename_playlist_description,
                ActiveInput::Arl => &mut s.model.arl_input,
                ActiveInput::FolderTemplate => &mut s.model.settings.folder_template,
                ActiveInput::TrackTemplate => &mut s.model.settings.track_template,
            };
            if backspace {
                buf.pop();
            } else if let Some(text) = inserted {
                let cleaned = text.replace(['\r', '\n'], "");
                buf.push_str(&cleaned);
            }
            if matches!(
                target,
                ActiveInput::FolderTemplate | ActiveInput::TrackTemplate
            ) {
                s.persist_settings();
            }
            cx.notify();
        });
    }

    fn submit_active_input(&mut self, cx: &mut Context<Self>) {
        match self.active_input {
            ActiveInput::Search => {
                let q = self.store.read(cx).model.search_query.clone();
                if !q.trim().is_empty() {
                    self.store.update(cx, |s, cx| {
                        s.model.overlay = OverlayState::None;
                        s.submit_search(q, cx);
                    });
                }
            }
            ActiveInput::Arl => {
                let arl = self.store.read(cx).model.arl_input.clone();
                if !arl.trim().is_empty() {
                    self.store.update(cx, |s, cx| s.login_with_arl(arl, cx));
                }
            }
            ActiveInput::NewPlaylist | ActiveInput::NewPlaylistDescription => {
                let (title, desc, status) = {
                    let s = self.store.read(cx);
                    (
                        s.model.new_playlist_title.clone(),
                        s.model.new_playlist_description.clone(),
                        s.model.new_playlist_status,
                    )
                };
                if !title.trim().is_empty() {
                    self.active_input = ActiveInput::None;
                    self.store.update(cx, |s, cx| {
                        s.create_playlist_with_details(title, desc, status, cx);
                    });
                }
            }
            ActiveInput::RenamePlaylist | ActiveInput::EditPlaylistDescription => {
                let (pl, title, desc, status) = {
                    let s = self.store.read(cx);
                    let pl = match &s.model.overlay {
                        OverlayState::RenamePlaylistModal(pl) => Some((**pl).clone()),
                        _ => None,
                    };
                    (
                        pl,
                        s.model.rename_playlist_input.clone(),
                        s.model.rename_playlist_description.clone(),
                        s.model.rename_playlist_status,
                    )
                };
                if let Some(pl) = pl
                    && !title.trim().is_empty()
                {
                    self.active_input = ActiveInput::None;
                    self.store.update(cx, |s, cx| {
                        s.update_playlist_details(pl, title, desc, status, cx);
                    });
                }
            }
            ActiveInput::FolderTemplate | ActiveInput::TrackTemplate => {
                self.store.update(cx, |s, cx| {
                    s.rebuild_downloader(cx);
                    s.persist_settings();
                });
                self.active_input = ActiveInput::None;
                cx.notify();
            }
            ActiveInput::DetailFilter | ActiveInput::None => {}
        }
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let cmd_or_ctrl = ks.modifiers.platform || ks.modifiers.control;

        #[cfg(target_os = "macos")]
        if ks.modifiers.platform && ks.key.eq_ignore_ascii_case("q") {
            cx.quit();
            return;
        }

        // Paste into active text field (Cmd+V / Ctrl+V)
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("v") && self.active_input != ActiveInput::None
        {
            if let Some(item) = cx.read_from_clipboard() {
                let pasted: String = item
                    .entries
                    .into_iter()
                    .filter_map(|e| match e {
                        ClipboardEntry::String(s) => Some(s.text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !pasted.is_empty() {
                    self.apply_text_delta(Some(&pasted), false, cx);
                }
            }
            return;
        }

        match ks.key.as_str() {
            "escape" => {
                self.active_input = ActiveInput::None;
                self.store.update(cx, |s, cx| {
                    if s.model.pending_cloud_write.is_some() {
                        s.cancel_pending_cloud_write(cx);
                    } else {
                        s.model.overlay = OverlayState::None;
                        cx.notify();
                    }
                });
                return;
            }
            "enter" | "return" => {
                self.submit_active_input(cx);
                return;
            }
            "backspace" => {
                if self.active_input != ActiveInput::None {
                    self.apply_text_delta(None, true, cx);
                }
                return;
            }
            "space" if self.active_input == ActiveInput::None => {
                self.store.update(cx, |s, cx| s.toggle_play_pause(cx));
                return;
            }
            _ => {}
        }

        if self.active_input != ActiveInput::None && !cmd_or_ctrl && !ks.modifiers.alt {
            if let Some(ch) = ks.key_char.as_deref() {
                if !ch.is_empty() && !ch.chars().all(char::is_control) {
                    self.apply_text_delta(Some(ch), false, cx);
                }
            } else if ks.key == "space" {
                self.apply_text_delta(Some(" "), false, cx);
            } else if ks.key.chars().count() == 1 {
                let s = ks.key.clone();
                self.apply_text_delta(Some(&s), false, cx);
            }
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width_px = f32::from(viewport.width).max(320.0);
        let bp = Breakpoint::from_width(width_px);
        let scale_factor = window.scale_factor();
        if (self.store.read(cx).model.scale_factor - scale_factor).abs() > 0.01 {
            self.store.update(cx, |s, _| {
                s.model.scale_factor = scale_factor;
            });
        }

        let (
            theme_preset,
            route,
            can_back,
            can_fwd,
            sidebar_collapsed,
            overlay,
            account,
            search_query,
            recent_searches,
            playlists_count,
            active_dl,
            banner,
            safe_area,
            reduced_motion,
            route_seq,
            connect_active,
            cloud_conflict_device,
            cloud_conflict_tracks,
            pending_cloud_write,
            write_policy,
            queue_overlay_closing,
            queue_anim_seq,
        ) = {
            let s = self.store.read(cx);
            let active_dl = s.model.downloads.iter().filter(|d| !d.finished).count();
            (
                s.model.theme_preset(),
                s.model.nav.current().clone(),
                s.model.nav.can_back(),
                s.model.nav.can_forward(),
                s.model.sidebar_collapsed,
                s.model.overlay.clone(),
                s.model.account.clone(),
                s.model.search_query.clone(),
                s.model.recent_searches.clone(),
                s.model.user_playlists.len(),
                active_dl,
                s.model.status_banner.clone(),
                s.model.safe_area,
                s.model.settings.reduced_motion,
                s.model.route_transition_seq,
                s.model.connect_active_device.clone(),
                s.model.queue_sync_conflict_device.clone(),
                s.model.queue_sync_conflict_track_count,
                s.model.pending_cloud_write.clone(),
                s.model.settings.cloud_write_policy,
                s.model.queue_overlay_closing,
                s.model.queue_anim_seq,
            )
        };

        let theme = ThemeTokens::for_preset(theme_preset);
        let active_input = self.active_input;
        let store = self.store.clone();
        let content_width = (width_px - bp.sidebar_width_px(sidebar_collapsed)).max(280.0);

        let owns_virtual_scroll = matches!(
            route,
            Route::AlbumDetail(_)
                | Route::PlaylistDetail(_)
                | Route::SmartTracklistDetail(_)
                | Route::FavouriteTracks
                | Route::Downloads
                | Route::Playlists
                | Route::Albums
                | Route::Artists
        );
        let raw_body = render_route_body(
            bp,
            content_width,
            &route,
            active_input,
            &self.home_recent_scroll,
            &self.home_charts_scroll,
            &mut self.home_feed_scrolls,
            &theme,
            &store,
            cx,
        );

        let mut shell = div()
            .id("deezrs-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .w_full()
            .h_full()
            .relative()
            .bg(theme.bg_canvas)
            .font_family(theme.font_body)
            .text_color(theme.text_primary)
            .flex()
            .flex_col()
            .pt(px(safe_area.top));

        if route == Route::Login {
            shell = shell.child(
                div()
                    .id("login-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(raw_body),
            );
        } else if matches!(bp, Breakpoint::Compact) {
            // Compact (<720px) responsive layout: header + scrollable content + mini player + 5-tab bar
            shell = shell
                .child(render_top_header(
                    bp,
                    &theme,
                    &store,
                    active_input,
                    &search_query,
                    &account.name,
                    account.can_hifi,
                    banner.as_deref(),
                    cx,
                ))
                .child(wrap_route_scroll(
                    "compact-scroll",
                    owns_virtual_scroll,
                    route_seq,
                    reduced_motion,
                    raw_body,
                ))
                .when_some(connect_active.clone(), |el, dev| {
                    el.child(render_remote_banner(&dev.name, &theme, &store))
                })
                .when_some(cloud_conflict_device.clone(), |el, dev| {
                    el.child(render_cloud_conflict_banner(
                        &dev,
                        cloud_conflict_tracks,
                        &theme,
                        &store,
                    ))
                })
                .child(self.player_bar.clone())
                .child(render_compact_tab_bar(&route, active_dl, safe_area.bottom, &theme, &store));
        } else {
            // Expanded / Medium 3-zone official Deezer shell:
            // Left Sidebar + (Top Search Header + Scrollable Content) above Bottom PlayerBar
            let show_sidebar_labels = bp == Breakpoint::Expanded && !sidebar_collapsed;
            let sidebar = render_sidebar(
                show_sidebar_labels,
                reduced_motion,
                &route,
                can_back,
                can_fwd,
                playlists_count,
                active_dl,
                &theme,
                &store,
                cx,
            );

            let right_pane = div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .child(render_top_header(
                    bp,
                    &theme,
                    &store,
                    active_input,
                    &search_query,
                    &account.name,
                    account.can_hifi,
                    banner.as_deref(),
                    cx,
                ))
                .child(wrap_route_scroll(
                    "main-content-scroll",
                    owns_virtual_scroll,
                    route_seq,
                    reduced_motion,
                    raw_body,
                ));

            shell = shell
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .flex()
                        .child(sidebar)
                        .child(right_pane),
                )
                .when_some(connect_active, |el, dev| {
                    el.child(render_remote_banner(&dev.name, &theme, &store))
                })
                .when_some(cloud_conflict_device, |el, dev| {
                    el.child(render_cloud_conflict_banner(
                        &dev,
                        cloud_conflict_tracks,
                        &theme,
                        &store,
                    ))
                })
                .child(self.player_bar.clone());
        }

        // Floating overlays / popovers
        let queue_is_open = matches!(overlay, OverlayState::QueueOverlay(_));
        match overlay {
            OverlayState::None => {}
            OverlayState::RecentSearches => {
                if !recent_searches.is_empty() {
                    shell = shell.child(animate_overlay(
                        "ov-recent",
                        render_recent_searches_dropdown(
                            bp,
                            sidebar_collapsed,
                            &recent_searches,
                            &theme,
                            &store,
                        ),
                        reduced_motion,
                    ));
                }
            }
            OverlayState::SoundPopover => {
                shell = shell.child(animate_overlay(
                    "ov-sound",
                    div()
                        .absolute()
                        .right(px(18.0))
                        .bottom(px(86.0))
                        .child(player_bar::render_sound_popover(&theme, &store, cx))
                        .into_any_element(),
                    reduced_motion,
                ));
            }
            OverlayState::TrackContextMenu(track) => {
                shell = shell.child(animate_overlay(
                    "ov-ctx",
                    render_track_context_menu(&track, &theme, &store, cx),
                    reduced_motion,
                ));
            }
            OverlayState::AddToPlaylistPicker(track) => {
                shell = shell.child(animate_overlay(
                    "ov-add-pl",
                    render_add_to_playlist_picker(&track, &theme, &store, cx),
                    reduced_motion,
                ));
            }
            OverlayState::CreatePlaylistModal => {
                shell = shell.child(animate_overlay(
                    "ov-create-pl",
                    render_create_playlist_modal(active_input, &theme, &store, cx),
                    reduced_motion,
                ));
            }
            OverlayState::RenamePlaylistModal(playlist) => {
                shell = shell.child(animate_overlay(
                    "ov-rename-pl",
                    render_rename_playlist_modal(&playlist, active_input, &theme, &store, cx),
                    reduced_motion,
                ));
            }
            OverlayState::ConnectPicker => {
                shell = shell.child(animate_overlay(
                    "ov-connect",
                    connect::render_connect_picker(&theme, &store, cx),
                    reduced_motion,
                ));
            }
            OverlayState::QueueOverlay(tab) => {
                shell = shell.child(animate_queue_overlay(
                    queue_anim_seq,
                    false,
                    queue_overlay::render_queue_overlay(bp, tab, &theme, &store, cx),
                    &theme,
                    reduced_motion,
                ));
            }
        }

        if !queue_is_open
            && let Some(tab) = queue_overlay_closing
        {
            shell = shell.child(animate_queue_overlay(
                queue_anim_seq,
                true,
                queue_overlay::render_queue_overlay(bp, tab, &theme, &store, cx),
                &theme,
                reduced_motion,
            ));
        }

        if let Some(action) = pending_cloud_write {
            shell = shell.child(animate_overlay(
                "ov-cloud-write-safety",
                render_cloud_write_safety_modal(&action, write_policy, &theme, &store),
                reduced_motion,
            ));
        }

        shell
    }
}

fn wrap_route_scroll(
    id: &'static str,
    owns_virtual_scroll: bool,
    route_seq: u64,
    reduced_motion: bool,
    body: AnyElement,
) -> AnyElement {
    let container = if owns_virtual_scroll {
        div()
            .id(id)
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
    } else {
        div()
            .id(id)
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(body)
    };

    if reduced_motion {
        container.into_any_element()
    } else {
        container
            .with_animation(
                SharedString::from(format!("route-fade-{route_seq}")),
                Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                |el, d| el.opacity(d.clamp(0.0, 1.0)),
            )
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_route_body(
    bp: Breakpoint,
    content_width: f32,
    route: &Route,
    active_input: ActiveInput,
    home_recent_scroll: &ScrollHandle,
    home_charts_scroll: &ScrollHandle,
    home_feed_scrolls: &mut HashMap<String, ScrollHandle>,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    match route {
        Route::Login => login::render_login(active_input, theme, store, cx),
        Route::Home => home::render_home(
            bp,
            false,
            home_recent_scroll,
            home_charts_scroll,
            home_feed_scrolls,
            theme,
            store,
            cx,
        ),
        Route::Explore => home::render_home(
            bp,
            true,
            home_recent_scroll,
            home_charts_scroll,
            home_feed_scrolls,
            theme,
            store,
            cx,
        ),
        Route::Search => search::render_search(theme, store, cx),
        Route::FavouriteTracks => detail::render_favorites_detail(
            active_input,
            theme,
            store,
            cx,
            |view, cx| view.set_active_input(ActiveInput::DetailFilter, cx),
        ),
        Route::Playlists => library::render_playlists_grid(
            bp,
            content_width,
            active_input,
            theme,
            store,
            cx,
            |view, cx| view.set_active_input(ActiveInput::NewPlaylist, cx),
        ),
        Route::Albums => library::render_albums_grid(bp, content_width, theme, store, cx),
        Route::Artists => library::render_artists_grid(bp, content_width, theme, store, cx),
        Route::Podcasts => library::render_podcasts_view(theme, store, cx),
        Route::Downloads => downloads::render_downloads(active_input, theme, store, cx),
        Route::AlbumDetail(_) => detail::render_album_detail(theme, store, cx),
        Route::PlaylistDetail(_) => detail::render_playlist_detail(
            active_input,
            theme,
            store,
            cx,
            |view, cx| view.set_active_input(ActiveInput::DetailFilter, cx),
        ),
        Route::SmartTracklistDetail(_) => detail::render_smart_tracklist_detail(
            active_input,
            theme,
            store,
            cx,
            |view, cx| view.set_active_input(ActiveInput::DetailFilter, cx),
        ),
        Route::ArtistDetail(_) => artist::render_artist_page(bp, theme, store, cx),
        Route::Settings => settings::render_settings(active_input, theme, store, cx),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar(
    show_labels: bool,
    reduced_motion: bool,
    route: &Route,
    can_back: bool,
    can_fwd: bool,
    playlists_count: usize,
    active_dl: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let width = if show_labels { 224.0 } else { 68.0 };
    let store_back = store.clone();
    let store_fwd = store.clone();
    let store_collapse = store.clone();
    let store_new_pl = store.clone();
    let store_lib_sync = store.clone();
    let read_only = store.read(cx).model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly;

    let nav_item = |id: &'static str, icon: Icon, label: &'static str, target: Route, badge: Option<usize>| {
        let active = *route == target;
        let s_nav = store.clone();
        let target_clone = target.clone();
        let icon_color = if active {
            theme.accent
        } else {
            theme.text_secondary
        };
        div()
            .id(id)
            .h(px(36.0))
            .px(px(12.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .bg(if active {
                theme.bg_surface
            } else {
                gpui::transparent_black().into()
            })
            .hover(|s| s.bg(theme.bg_hover))
            .flex()
            .items_center()
            .justify_between()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                s_nav.update(cx, |s, cx| s.navigate(target_clone.clone(), cx));
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(icon.medium().color(icon_color))
                    .when(show_labels, |d| {
                        d.child(
                            div()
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
                                .child(label),
                        )
                    }),
            )
            .when_some(badge.filter(|&n| n > 0), |d, n| {
                d.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(999.0))
                        .bg(theme.accent)
                        .text_size(px(10.0))
                        .text_color(theme.text_on_accent)
                        .child(n.to_string()),
                )
            })
    };

    let sidebar_div = div()
        .w(px(width))
        .h_full()
        .flex_none()
        .overflow_hidden()
        .bg(theme.bg_chrome)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Header: Deezer logo + collapse + < > history arrows
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .child(
                    div()
                        .id("sidebar-brand")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_collapse.update(cx, |s, cx| {
                                s.model.sidebar_collapsed = !s.model.sidebar_collapsed;
                                cx.notify();
                            });
                        })
                        .child(
                            img(APP_ICON_PATH)
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .object_fit(ObjectFit::Cover),
                        )
                        .when(show_labels, |d| {
                            d.child(
                                div()
                                    .font_family(theme.font_display)
                                    .text_size(px(20.0))
                                    .text_color(theme.text_primary)
                                    .child("deezrs"),
                            )
                        }),
                )
                .when(show_labels, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                icon_button("nav-back", IconName::ChevronLeft, 26.0, can_back, theme)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        store_back.update(cx, |s, cx| s.go_back(cx));
                                    }),
                            )
                            .child(
                                icon_button(
                                    "nav-fwd",
                                    IconName::ChevronRight,
                                    26.0,
                                    can_fwd,
                                    theme,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_fwd.update(cx, |s, cx| s.go_forward(cx));
                                }),
                            ),
                    )
                }),
        )
        // Primary navigation
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(nav_item(
                    "nav-home",
                    Icon::new(IconName::House),
                    "Home",
                    Route::Home,
                    None,
                ))
                .child(nav_item(
                    "nav-explore",
                    Icon::new(IconName::Compass),
                    "Explore",
                    Route::Explore,
                    None,
                ))
                .child(nav_item(
                    "nav-favs",
                    Icon::filled(FilledIcon::Heart),
                    "Favourite tracks",
                    Route::FavouriteTracks,
                    None,
                )),
        )
        // Library section
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .when(show_labels, |d| {
                    d.child(
                        div()
                            .px(px(12.0))
                            .py(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_muted)
                                    .child("LIBRARY"),
                            )
                            .child(
                                icon_button(
                                    "nav-lib-sync",
                                    IconName::RefreshCw,
                                    22.0,
                                    false,
                                    theme,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    store_lib_sync.update(cx, |s, cx| s.sync_library(true, cx));
                                }),
                            ),
                    )
                })
                .child(nav_item(
                    "nav-playlists",
                    Icon::new(IconName::ListMusic),
                    "Playlists",
                    Route::Playlists,
                    None,
                ))
                .child(nav_item(
                    "nav-albums",
                    Icon::new(IconName::Disc3),
                    "Albums",
                    Route::Albums,
                    None,
                ))
                .child(nav_item(
                    "nav-artists",
                    Icon::new(IconName::User),
                    "Artists",
                    Route::Artists,
                    None,
                ))
                .child(nav_item(
                    "nav-podcasts",
                    Icon::new(IconName::Mic),
                    "Podcasts",
                    Route::Podcasts,
                    None,
                ))
                .child(nav_item(
                    "nav-downloads",
                    Icon::new(IconName::Download),
                    "Downloads",
                    Route::Downloads,
                    Some(active_dl),
                )),
        )
        // Scrollable Playlists list with + create button
        .when(show_labels, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .pt(px(10.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_secondary)
                                    .child("Playlists"),
                            )
                            .child(
                                icon_button("sidebar-new-pl", IconName::Plus, 24.0, false, theme)
                                    .when(read_only, |b| b.opacity(0.4))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        store_new_pl.update(cx, |s, cx| {
                                            s.open_create_playlist(cx);
                                        });
                                    }),
                            ),
                    )
                    .child({
                        let side_theme = *theme;
                        let side_store = store.clone();
                        let side_route = route.clone();
                        uniform_list(
                            "sidebar-playlists-list",
                            playlists_count,
                            cx.processor(move |_view, range: Range<usize>, _window, cx| {
                                let slice: Vec<Playlist> = {
                                    let s = side_store.read(cx);
                                    let total = s.model.user_playlists.len();
                                    let end = range.end.min(total);
                                    if end < total {
                                        let tier = select_cover_tier(26.0, s.model.scale_factor);
                                        let la_end = (end + 6).min(total);
                                        let urls: Vec<String> = s.model.user_playlists[end..la_end]
                                            .iter()
                                            .map(|pl| upgrade_artwork_url(&pl.artwork_url, tier))
                                            .collect();
                                        s.artwork.prefetch(urls, s.client.as_ref(), &s.tokio);
                                    }
                                    if range.start < end {
                                        s.model.user_playlists[range.start..end].to_vec()
                                    } else {
                                        Vec::new()
                                    }
                                };
                                slice
                                    .into_iter()
                                    .enumerate()
                                    .map(|(off, pl)| {
                                        let i = range.start + off;
                                        let is_cur =
                                            side_route == Route::PlaylistDetail(pl.id.clone());
                                        let s_pl = side_store.clone();
                                        let title = pl.name.clone();
                                        let art = pl.artwork_url.clone();
                                        div()
                                            .id(SharedString::from(format!("side-pl-{i}")))
                                            .w_full()
                                            .h(px(36.0))
                                            .px(px(8.0))
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .bg(if is_cur {
                                                side_theme.bg_surface
                                            } else {
                                                gpui::transparent_black().into()
                                            })
                                            .hover(|s| s.bg(side_theme.bg_hover))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                let p = pl.clone();
                                                s_pl.update(cx, |s, cx| s.open_playlist(p, cx));
                                            })
                                            .child(cover_box(
                                                &art,
                                                26.0,
                                                4.0,
                                                &title,
                                                &side_theme,
                                                &side_store,
                                                cx,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .truncate()
                                                    .text_size(px(12.0))
                                                    .font_weight(if is_cur {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(if is_cur {
                                                        side_theme.accent
                                                    } else {
                                                        side_theme.text_secondary
                                                    })
                                                    .child(title),
                                            )
                                            .into_any_element()
                                    })
                                    .collect()
                            }),
                        )
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                    }),
            )
        });

    if reduced_motion {
        sidebar_div.into_any_element()
    } else {
        sidebar_div
            .with_spring(
                "sidebar-width-spring",
                SpringAnimation::new(SpringConfig::new(320.0, 34.0, 1.0)).to(width),
                |el, w| el.w(px(w.max(56.0))),
            )
            .into_any_element()
    }
}

fn animate_queue_overlay(
    seq: u64,
    stowing: bool,
    content: AnyElement,
    theme: &ThemeTokens,
    reduced_motion: bool,
) -> AnyElement {
    let container = div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(76.0))
        .overflow_hidden();

    let sheet = div()
        .size_full()
        .flex()
        .flex_col()
        .bg(theme.bg_canvas)
        .child(content);

    if reduced_motion {
        return container.child(sheet).into_any_element();
    }

    let anim_id = SharedString::from(format!(
        "ov-queue-{}-{seq}",
        if stowing { "stow" } else { "deploy" }
    ));
    let dur = if stowing {
        Duration::from_millis(180)
    } else {
        Duration::from_millis(220)
    };
    let animated = sheet.with_animation(
        anim_id,
        Animation::new(dur).with_easing(ease_out_quint()),
        move |el, d| {
            let t = d.clamp(0.0, 1.0);
            if stowing {
                el.opacity(1.0 - t).mt(px(t * 40.0))
            } else {
                el.opacity(t).mt(px((1.0 - t) * 40.0))
            }
        },
    );

    container.child(animated).into_any_element()
}

fn animate_overlay(id: &'static str, content: AnyElement, reduced_motion: bool) -> AnyElement {
    if reduced_motion {
        return content;
    }
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .child(content)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
            |el, d| el.opacity(d.clamp(0.0, 1.0)).mt(px((1.0 - d) * 10.0)),
        )
        .into_any_element()
}

fn render_remote_banner(
    device_name: &str,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let store_disc = store.clone();
    div()
        .w_full()
        .h(px(30.0))
        .px(px(16.0))
        .bg(theme.accent)
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.0))
                .text_color(theme.text_on_accent)
                .child(Icon::new(IconName::Cast).small().color(theme.text_on_accent))
                .child(format!("Playing on {device_name}")),
        )
        .child(
            div()
                .id("connect-banner-disconnect")
                .px(px(10.0))
                .py(px(2.0))
                .rounded(px(999.0))
                .bg(theme.bg_canvas)
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(theme.text_primary)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    store_disc.update(cx, |s, cx| s.disconnect_remote(cx));
                })
                .child("Disconnect"),
        )
        .into_any_element()
}

fn render_cloud_conflict_banner(
    device_name: &str,
    track_count: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let store_sync = store.clone();
    let store_take = store.clone();
    let store_dismiss = store.clone();
    let track_suffix = if track_count > 0 {
        format!(" ({track_count} tracks)")
    } else {
        String::new()
    };

    div()
        .w_full()
        .min_h(px(34.0))
        .px(px(16.0))
        .py(px(5.0))
        .bg(theme.bg_surface)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .child(Icon::new(IconName::RefreshCw).small().color(theme.accent))
                .child(
                    div()
                        .truncate()
                        .child(format!("Updated on {device_name}{track_suffix}")),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("cloud-sync-adopt-btn")
                        .px(px(11.0))
                        .py(px(4.0))
                        .rounded(px(999.0))
                        .bg(theme.accent)
                        .hover(|s| s.bg(theme.accent_violet))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_on_accent)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_sync.update(cx, |s, cx| s.sync_cloud_queue_now(cx));
                        })
                        .child("Sync now"),
                )
                .child(
                    div()
                        .id("cloud-sync-takeover-btn")
                        .px(px(11.0))
                        .py(px(4.0))
                        .rounded(px(999.0))
                        .bg(theme.bg_chrome)
                        .hover(|s| s.bg(theme.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_take.update(cx, |s, cx| s.take_over_cloud_queue(cx));
                        })
                        .child("Take over"),
                )
                .child(
                    icon_button("cloud-sync-dismiss-btn", IconName::X, 22.0, false, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_dismiss.update(cx, |s, cx| s.dismiss_cloud_queue_conflict(cx));
                        }),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_top_header(
    bp: Breakpoint,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    active_input: ActiveInput,
    search_query: &str,
    account_name: &str,
    is_lossless: bool,
    banner: Option<&str>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let store_clear = store.clone();
    let store_submit = store.clone();
    let store_settings = store.clone();
    let store_dl = store.clone();
    let q_clone = search_query.to_string();

    let search_focused = active_input == ActiveInput::Search;
    let reduced_motion = store.read(cx).model.settings.reduced_motion;

    div()
        .h(px(56.0))
        .w_full()
        .flex_none()
        .px(px(20.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        // Global pill search box matching official Deezer desktop
        .child(
            div()
                .id("top-search-pill")
                .w(px(if matches!(bp, Breakpoint::Compact) { 220.0 } else { 360.0 }))
                .h(px(36.0))
                .px(px(14.0))
                .rounded(px(18.0))
                .bg(theme.bg_surface)
                .border_1()
                .border_color(if search_focused {
                    theme.accent.into()
                } else {
                    gpui::transparent_black()
                })
                .cursor_text()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.set_active_input(ActiveInput::Search, cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::Search)
                                .small()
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
                                .text_size(px(13.0))
                                .text_color(if search_query.is_empty() {
                                    theme.text_muted
                                } else {
                                    theme.text_primary
                                })
                                .when(search_focused && search_query.is_empty(), |d| {
                                    d.child(text_caret("caret-search", theme, reduced_motion))
                                })
                                .child(
                                    div()
                                        .truncate()
                                        .child(if search_query.is_empty() {
                                            "Artists, tracks, podcasts...".to_string()
                                        } else {
                                            search_query.to_string()
                                        }),
                                )
                                .when(search_focused && !search_query.is_empty(), |d| {
                                    d.child(text_caret("caret-search", theme, reduced_motion))
                                }),
                        ),
                )
                .when(!search_query.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                icon_button(
                                    "top-search-go",
                                    IconName::ArrowRight,
                                    22.0,
                                    true,
                                    theme,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    move |_, _, cx| {
                                        let q = q_clone.clone();
                                        store_submit.update(cx, |s, cx| {
                                            s.model.overlay = OverlayState::None;
                                            s.submit_search(q, cx);
                                        });
                                    },
                                ),
                            )
                            .child(
                                icon_button("top-search-clear", IconName::X, 22.0, false, theme)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        store_clear.update(cx, |s, cx| {
                                            s.model.search_query.clear();
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                }),
        )
        // Right side: optional status banner + quality + Settings/Profile pill
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .when_some(banner, |d, msg| {
                    d.child(
                        div()
                            .max_w(px(300.0))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(999.0))
                            .bg(theme.bg_surface)
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(theme.text_secondary)
                            .child(msg.to_string()),
                    )
                })
                .when(is_lossless && !matches!(bp, Breakpoint::Compact), |d| {
                    d.child(quality_badge(theme, "HiFi", true))
                })
                .when(!matches!(bp, Breakpoint::Compact), |d| {
                    d.child(
                        icon_button("top-dl-btn", IconName::Download, 30.0, false, theme)
                            .on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    store_dl.update(cx, |s, cx| s.navigate(Route::Downloads, cx));
                                },
                            ),
                    )
                })
                .child(
                    pill_button_icon(
                        "top-profile-settings",
                        IconName::Settings,
                        if account_name.is_empty() {
                            "Settings".to_string()
                        } else {
                            account_name.to_string()
                        },
                        false,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_settings.update(cx, |s, cx| s.navigate(Route::Settings, cx));
                    }),
                ),
        )
        .into_any_element()
}

fn render_compact_tab_bar(
    route: &Route,
    active_dl: usize,
    bottom_inset: f32,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let tabs = [
        ("tab-home", IconName::House, "Home", Route::Home),
        ("tab-search", IconName::Search, "Search", Route::Search),
        ("tab-lib", IconName::ListMusic, "Library", Route::Playlists),
        ("tab-dl", IconName::Download, "Downloads", Route::Downloads),
        ("tab-set", IconName::Settings, "Settings", Route::Settings),
    ];

    div()
        .w_full()
        .flex_none()
        .bg(theme.bg_chrome)
        .pb(px(bottom_inset))
        .flex()
        .items_center()
        .justify_around()
        .children(tabs.into_iter().map(|(id, icon, label, target)| {
            let active = *route == target;
            let s_tab = store.clone();
            let t = target.clone();
            let fg = if active {
                theme.accent
            } else {
                theme.text_secondary
            };
            div()
                .id(id)
                .min_w(px(56.0))
                .min_h(px(48.0))
                .py(px(6.0))
                .cursor_pointer()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    s_tab.update(cx, |s, cx| s.navigate(t.clone(), cx));
                })
                .child(Icon::new(icon).medium().color(fg))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(if active { theme.accent } else { theme.text_muted })
                        .child(if target == Route::Downloads && active_dl > 0 {
                            format!("{label} ({active_dl})")
                        } else {
                            label.to_string()
                        }),
                )
        }))
        .into_any_element()
}

fn render_recent_searches_dropdown(
    bp: Breakpoint,
    sidebar_collapsed: bool,
    recent: &[String],
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let left_px = if matches!(bp, Breakpoint::Compact) {
        20.0
    } else if bp == Breakpoint::Expanded && !sidebar_collapsed {
        244.0
    } else {
        92.0
    };
    let s_close = store.clone();
    let s_clear = store.clone();

    div()
        .absolute()
        .top(px(54.0))
        .left(px(left_px))
        .w(px(340.0))
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(theme.bg_surface)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child("Recent searches"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("rs-clear")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.bg_hover))
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_clear.update(cx, |s, cx| {
                                        s.model.recent_searches.clear();
                                        s.model.overlay = OverlayState::None;
                                        cx.notify();
                                    });
                                })
                                .child("Clear"),
                        )
                        .child(
                            icon_button("rs-close", IconName::X, 22.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    s_close.update(cx, |s, cx| {
                                        s.model.overlay = OverlayState::None;
                                        cx.notify();
                                    });
                                },
                            ),
                        ),
                ),
        )
        .children(recent.iter().enumerate().map(|(i, q)| {
            let query = q.clone();
            let s_go = store.clone();
            div()
                .id(SharedString::from(format!("rs-item-{i}")))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.bg_hover))
                .text_size(px(13.0))
                .text_color(theme.text_primary)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let qq = query.clone();
                    s_go.update(cx, |s, cx| {
                        s.model.overlay = OverlayState::None;
                        s.submit_search(qq, cx);
                    });
                })
                .child(q.clone())
        }))
        .into_any_element()
}

fn render_track_context_menu(
    track: &Track,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (editable_open_playlist, read_only) = {
        let s = store.read(cx);
        let uid = s.model.account.user_id.as_str();
        let pl = match (s.model.nav.current(), &s.model.detail_playlist) {
            (Route::PlaylistDetail(pid), Some((pl, _)))
                if &pl.id == pid && pl.is_editable_by(uid) =>
            {
                Some(pl.clone())
            }
            _ => None,
        };
        (
            pl,
            s.model.settings.cloud_write_policy == CloudWritePolicy::ReadOnly,
        )
    };

    let t_play = track.clone();
    let t_next = track.clone();
    let t_append = track.clone();
    let t_mix_id = track.id.clone();
    let t_mix_title = track.name.clone();
    let t_fav = track.clone();
    let t_add_pl = track.clone();
    let t_rm_pl = track.clone();
    let t_dl = track.clone();
    let album_id = track.album_id.clone();
    let album_title = track.album_name.clone();
    let album_cover = track.artwork_url.clone();
    let artist_id = track
        .artists
        .first()
        .map(|a| a.id.clone())
        .unwrap_or_default();

    let s_bg = store.clone();
    let s_close = store.clone();
    let s_play = store.clone();
    let s_next = store.clone();
    let s_append = store.clone();
    let s_mix = store.clone();
    let s_fav = store.clone();
    let s_add_pl = store.clone();
    let s_rm_pl = store.clone();
    let s_dl = store.clone();
    let s_alb = store.clone();
    let s_art = store.clone();

    let ctx_row = |id: &'static str,
                   icon: IconName,
                   label: &'static str,
                   on_click: Box<dyn Fn(&mut gpui::App) + 'static>| {
        div()
            .id(id)
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_hover))
            .flex()
            .items_center()
            .gap(px(10.0))
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_primary)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
            .child(Icon::new(icon).small().color(theme.text_secondary))
            .child(label)
    };

    div()
        .id("track-ctx-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            s_bg.update(cx, |s, cx| {
                s.model.overlay = OverlayState::None;
                cx.notify();
            });
        })
        .child(
            div()
                .id("track-ctx-card")
                .w(px(300.0))
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(theme.bg_surface)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .pb(px(8.0))
                        .mb(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .min_w(px(0.0))
                                .flex_1()
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .h(px(36.0))
                                        .rounded(px(6.0))
                                        .bg(theme.bg_surface)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(IconName::Music)
                                                .medium()
                                                .color(theme.accent),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .text_color(theme.text_primary)
                                                .child(track.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.0))
                                                .text_color(theme.text_secondary)
                                                .child(track.artist_line()),
                                        ),
                                ),
                        )
                        .child(
                            icon_button("ctx-close", IconName::X, 26.0, false, theme).on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    s_close.update(cx, |s, cx| {
                                        s.model.overlay = OverlayState::None;
                                        cx.notify();
                                    });
                                },
                            ),
                        ),
                )
                .child(ctx_row(
                    "ctx-play",
                    IconName::Play,
                    "Play now",
                    Box::new(move |cx| {
                        let t = t_play.clone();
                        s_play.update(cx, |s, cx| {
                            s.model.overlay = OverlayState::None;
                            s.play_single_track(t, "Track menu", cx);
                        });
                    }),
                ))
                .child(ctx_row(
                    "ctx-next",
                    IconName::ListStart,
                    "Listen next",
                    Box::new(move |cx| {
                        let t = t_next.clone();
                        s_next.update(cx, |s, cx| {
                            s.model.overlay = OverlayState::None;
                            s.add_next_in_queue(t, cx);
                        });
                    }),
                ))
                .child(ctx_row(
                    "ctx-queue",
                    IconName::ListPlus,
                    "Add to queue",
                    Box::new(move |cx| {
                        let t = t_append.clone();
                        s_append.update(cx, |s, cx| {
                            s.model.overlay = OverlayState::None;
                            s.append_to_queue(t, cx);
                        });
                    }),
                ))
                .child(ctx_row(
                    "ctx-mix",
                    IconName::Radio,
                    "Launch Track mix",
                    Box::new(move |cx| {
                        let id = t_mix_id.clone();
                        let title = t_mix_title.clone();
                        s_mix.update(cx, |s, cx| {
                            s.model.overlay = OverlayState::None;
                            s.start_track_mix(id, title, cx);
                        });
                    }),
                ))
                .child(
                    ctx_row(
                        "ctx-fav",
                        IconName::Heart,
                        if read_only {
                            "Toggle Favourite (Read-only)"
                        } else {
                            "Toggle Favourite"
                        },
                        Box::new(move |cx| {
                            let t = t_fav.clone();
                            s_fav.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::None;
                                s.toggle_favorite(t, cx);
                            });
                        }),
                    )
                    .when(read_only, |d| d.opacity(0.45)),
                )
                .child(
                    ctx_row(
                        "ctx-add-pl",
                        IconName::ListMusic,
                        if read_only {
                            "Add to playlist… (Read-only)"
                        } else {
                            "Add to playlist…"
                        },
                        Box::new(move |cx| {
                            let t = t_add_pl.clone();
                            s_add_pl.update(cx, |s, cx| s.open_add_to_playlist_picker(t, cx));
                        }),
                    )
                    .when(read_only, |d| d.opacity(0.45)),
                )
                .when_some(editable_open_playlist, |d, pl| {
                    d.child(
                        ctx_row(
                            "ctx-rm-pl",
                            IconName::Trash,
                            if read_only {
                                "Remove from playlist (Read-only)"
                            } else {
                                "Remove from playlist"
                            },
                            Box::new(move |cx| {
                                let p = pl.clone();
                                let t = t_rm_pl.clone();
                                s_rm_pl.update(cx, |s, cx| {
                                    s.model.overlay = OverlayState::None;
                                    s.remove_track_from_playlist(p, t, cx);
                                });
                            }),
                        )
                        .when(read_only, |r| r.opacity(0.45)),
                    )
                })
                .child(ctx_row(
                    "ctx-dl",
                    IconName::Download,
                    "Download track (MP3 320 / setting)",
                    Box::new(move |cx| {
                        let t = t_dl.clone();
                        s_dl.update(cx, |s, cx| {
                            s.model.overlay = OverlayState::None;
                            s.download_track(t, cx);
                        });
                    }),
                ))
                .when(!album_id.is_empty(), |d| {
                    d.child(ctx_row(
                        "ctx-alb",
                        IconName::Disc3,
                        "Go to album",
                        Box::new(move |cx| {
                            let alb = deezer_core::models::Album {
                                id: album_id.clone(),
                                name: album_title.clone(),
                                artwork_url: album_cover.clone(),
                                ..Default::default()
                            };
                            s_alb.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::None;
                                s.open_album(alb, cx);
                            });
                        }),
                    ))
                })
                .when(!artist_id.is_empty(), |d| {
                    d.child(ctx_row(
                        "ctx-art",
                        IconName::User,
                        "Go to artist",
                        Box::new(move |cx| {
                            let id = artist_id.clone();
                            s_art.update(cx, |s, cx| {
                                s.model.overlay = OverlayState::None;
                                s.open_artist(id, cx);
                            });
                        }),
                    ))
                }),
        )
        .into_any_element()
}

fn render_add_to_playlist_picker(
    track: &Track,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let editable_playlists: Vec<Playlist> = {
        let s = store.read(cx);
        let uid = s.model.account.user_id.as_str();
        s.model
            .user_playlists
            .iter()
            .filter(|p| p.is_editable_by(uid))
            .cloned()
            .collect()
    };

    let s_bg = store.clone();
    let s_close = store.clone();

    div()
        .id("add-pl-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.55))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            s_bg.update(cx, |s, cx| {
                s.model.overlay = OverlayState::None;
                cx.notify();
            });
        })
        .child(
            div()
                .id("add-pl-card")
                .w(px(360.0))
                .max_h(px(460.0))
                .p(px(18.0))
                .rounded(px(14.0))
                .bg(theme.bg_surface)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(theme.text_primary)
                                        .child("Add to playlist"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_secondary)
                                        .truncate()
                                        .child(format!("{} — {}", track.name, track.artist_line())),
                                ),
                        )
                        .child(
                            icon_button("add-pl-close", IconName::X, 26.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_close.update(cx, |s, cx| {
                                        s.model.overlay = OverlayState::None;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(if editable_playlists.is_empty() {
                    div()
                        .py(px(16.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child("No editable playlists found. Only playlists you own can be modified.")
                        .into_any_element()
                } else {
                    div()
                        .id("add-pl-list")
                        .flex_1()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(editable_playlists.into_iter().enumerate().map(|(i, pl)| {
                            let s_pick = store.clone();
                            let t_pick = track.clone();
                            let pl_name = pl.name.clone();
                            let pl_count = pl.track_count;
                            div()
                                .id(SharedString::from(format!("add-pl-row-{i}")))
                                .px(px(12.0))
                                .py(px(9.0))
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.bg_hover))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let p = pl.clone();
                                    let t = t_pick.clone();
                                    s_pick.update(cx, |s, cx| {
                                        s.add_track_to_playlist(p, t, cx);
                                    });
                                })
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .child(pl_name),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted)
                                        .child(format!("{pl_count} tracks")),
                                )
                        }))
                        .into_any_element()
                }),
        )
        .into_any_element()
}

fn render_create_playlist_modal(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (title_val, desc_val, selected_status, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.new_playlist_title.clone(),
            s.model.new_playlist_description.clone(),
            s.model.new_playlist_status,
            s.model.settings.reduced_motion,
        )
    };
    let s_submit = store.clone();
    let title_submit = title_val.clone();
    let desc_submit = desc_val.clone();
    let s_status_pub = store.clone();
    let s_status_priv = store.clone();
    let s_status_collab = store.clone();

    render_playlist_form_modal(
        "create-pl",
        "Create playlist",
        "Create",
        &title_val,
        "Playlist name",
        &desc_val,
        "Playlist description",
        selected_status,
        active_input == ActiveInput::NewPlaylist,
        active_input == ActiveInput::NewPlaylistDescription,
        reduced_motion,
        theme,
        store,
        cx,
        |view, cx| view.set_active_input(ActiveInput::NewPlaylist, cx),
        |view, cx| view.set_active_input(ActiveInput::NewPlaylistDescription, cx),
        move |cx| {
            s_status_pub.update(cx, |s, cx| {
                if s.model.new_playlist_status == PlaylistStatus::Private {
                    s.model.new_playlist_status = PlaylistStatus::Public;
                }
                cx.notify();
            });
        },
        move |cx| {
            s_status_priv.update(cx, |s, cx| {
                s.model.new_playlist_status = PlaylistStatus::Private;
                cx.notify();
            });
        },
        move |cx| {
            s_status_collab.update(cx, |s, cx| {
                s.model.new_playlist_status =
                    if s.model.new_playlist_status == PlaylistStatus::Collaborative {
                        PlaylistStatus::Public
                    } else {
                        PlaylistStatus::Collaborative
                    };
                cx.notify();
            });
        },
        move |cx| {
            let t = title_submit.clone();
            let d = desc_submit.clone();
            s_submit.update(cx, |s, cx| {
                s.create_playlist_with_details(t, d, selected_status, cx);
            });
        },
    )
}

fn render_rename_playlist_modal(
    playlist: &Playlist,
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (title_val, desc_val, selected_status, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.rename_playlist_input.clone(),
            s.model.rename_playlist_description.clone(),
            s.model.rename_playlist_status,
            s.model.settings.reduced_motion,
        )
    };
    let s_submit = store.clone();
    let pl_save = playlist.clone();
    let title_submit = title_val.clone();
    let desc_submit = desc_val.clone();
    let s_status_pub = store.clone();
    let s_status_priv = store.clone();
    let s_status_collab = store.clone();

    render_playlist_form_modal(
        "rename-pl",
        "Edit playlist",
        "Save",
        &title_val,
        "Playlist name",
        &desc_val,
        "Playlist description",
        selected_status,
        active_input == ActiveInput::RenamePlaylist,
        active_input == ActiveInput::EditPlaylistDescription,
        reduced_motion,
        theme,
        store,
        cx,
        |view, cx| view.set_active_input(ActiveInput::RenamePlaylist, cx),
        |view, cx| view.set_active_input(ActiveInput::EditPlaylistDescription, cx),
        move |cx| {
            s_status_pub.update(cx, |s, cx| {
                if s.model.rename_playlist_status == PlaylistStatus::Private {
                    s.model.rename_playlist_status = PlaylistStatus::Public;
                }
                cx.notify();
            });
        },
        move |cx| {
            s_status_priv.update(cx, |s, cx| {
                s.model.rename_playlist_status = PlaylistStatus::Private;
                cx.notify();
            });
        },
        move |cx| {
            s_status_collab.update(cx, |s, cx| {
                s.model.rename_playlist_status =
                    if s.model.rename_playlist_status == PlaylistStatus::Collaborative {
                        PlaylistStatus::Public
                    } else {
                        PlaylistStatus::Collaborative
                    };
                cx.notify();
            });
        },
        move |cx| {
            let p = pl_save.clone();
            let t = title_submit.clone();
            let d = desc_submit.clone();
            s_submit.update(cx, |s, cx| {
                s.update_playlist_details(p, t, d, selected_status, cx);
            });
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn render_playlist_form_modal(
    id_prefix: &'static str,
    heading: &'static str,
    submit_label: &'static str,
    name_val: &str,
    name_placeholder: &'static str,
    desc_val: &str,
    desc_placeholder: &'static str,
    selected_status: PlaylistStatus,
    name_focused: bool,
    desc_focused: bool,
    reduced_motion: bool,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
    on_focus_name: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
    on_focus_desc: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
    on_select_public: impl Fn(&mut gpui::App) + 'static,
    on_select_private: impl Fn(&mut gpui::App) + 'static,
    on_toggle_collab: impl Fn(&mut gpui::App) + 'static,
    on_submit: impl Fn(&mut gpui::App) + 'static,
) -> AnyElement {
    let s_bg = store.clone();
    let s_x = store.clone();
    let s_cancel = store.clone();
    let is_public = selected_status != PlaylistStatus::Private;
    let is_private = selected_status == PlaylistStatus::Private;
    let is_collab = selected_status == PlaylistStatus::Collaborative;
    let can_submit = !name_val.trim().is_empty();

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
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            s_bg.update(cx, |s, cx| {
                s.model.overlay = OverlayState::None;
                cx.notify();
            });
        })
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-card")))
                .w(px(560.0))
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
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                // Title + Close (×)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_family(theme.font_display)
                                .text_size(px(18.0))
                                .text_color(theme.text_primary)
                                .child(heading),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("{id_prefix}-close")),
                                IconName::X,
                                28.0,
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_x.update(cx, |s, cx| {
                                    s.model.overlay = OverlayState::None;
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Name field
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Name"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-name-input")))
                                .w_full()
                                .h(px(40.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(theme.bg_surface)
                                .when(name_focused, |d| d.border_1().border_color(theme.accent))
                                .cursor_text()
                                .flex()
                                .items_center()
                                .gap(px(2.0))
                                .text_size(px(13.0))
                                .text_color(if name_val.is_empty() {
                                    theme.text_muted
                                } else {
                                    theme.text_primary
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _, cx| {
                                        on_focus_name(view, cx);
                                    }),
                                )
                                .when(name_focused && name_val.is_empty(), |d| {
                                    d.child(text_caret(
                                        SharedString::from(format!("{id_prefix}-name-caret")),
                                        theme,
                                        reduced_motion,
                                    ))
                                })
                                .child(if name_val.is_empty() {
                                    name_placeholder.to_string()
                                } else {
                                    name_val.to_string()
                                })
                                .when(name_focused && !name_val.is_empty(), |d| {
                                    d.child(text_caret(
                                        SharedString::from(format!("{id_prefix}-name-caret")),
                                        theme,
                                        reduced_motion,
                                    ))
                                }),
                        ),
                )
                // Description field
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Description"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-desc-input")))
                                .w_full()
                                .min_h(px(88.0))
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(8.0))
                                .bg(theme.bg_surface)
                                .when(desc_focused, |d| d.border_1().border_color(theme.accent))
                                .cursor_text()
                                .flex()
                                .items_start()
                                .gap(px(2.0))
                                .text_size(px(13.0))
                                .text_color(if desc_val.is_empty() {
                                    theme.text_muted
                                } else {
                                    theme.text_primary
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _, cx| {
                                        on_focus_desc(view, cx);
                                    }),
                                )
                                .when(desc_focused && desc_val.is_empty(), |d| {
                                    d.child(text_caret(
                                        SharedString::from(format!("{id_prefix}-desc-caret")),
                                        theme,
                                        reduced_motion,
                                    ))
                                })
                                .child(if desc_val.is_empty() {
                                    desc_placeholder.to_string()
                                } else {
                                    desc_val.to_string()
                                })
                                .when(desc_focused && !desc_val.is_empty(), |d| {
                                    d.child(text_caret(
                                        SharedString::from(format!("{id_prefix}-desc-caret")),
                                        theme,
                                        reduced_motion,
                                    ))
                                }),
                        ),
                )
                // Visibility preferences (radios) | Collaborative mode (checkbox)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(20.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .w(px(300.0))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_primary)
                                        .child("Visibility preferences"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_start()
                                        .gap(px(16.0))
                                        .child(playlist_radio_option(
                                            SharedString::from(format!("{id_prefix}-vis-public")),
                                            "Public",
                                            "Anyone can see the playlist",
                                            is_public,
                                            theme,
                                            on_select_public,
                                        ))
                                        .child(playlist_radio_option(
                                            SharedString::from(format!("{id_prefix}-vis-private")),
                                            "Private",
                                            "Only you can see this playlist",
                                            is_private,
                                            theme,
                                            on_select_private,
                                        )),
                                ),
                        )
                        .child(div().w(px(1.0)).h(px(64.0)).flex_none().bg(theme.bg_surface))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_primary)
                                        .child("Collaborative mode"),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("{id_prefix}-collab-toggle")))
                                        .cursor_pointer()
                                        .py(px(2.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            cx.stop_propagation();
                                            on_toggle_collab(cx);
                                        })
                                        .child(
                                            div()
                                                .w(px(16.0))
                                                .h(px(16.0))
                                                .flex_none()
                                                .rounded(px(4.0))
                                                .border_1()
                                                .border_color(if is_collab {
                                                    theme.accent
                                                } else {
                                                    theme.text_muted
                                                })
                                                .bg(if is_collab {
                                                    theme.accent.into()
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(is_collab, |d| {
                                                    d.child(
                                                        Icon::new(IconName::Check)
                                                            .size(px(12.0))
                                                            .color(theme.text_on_accent),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(theme.text_primary)
                                                .child("Allow others to add tracks"),
                                        ),
                                ),
                        ),
                )
                // Footer buttons: Cancel + Save/Create
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(10.0))
                        .pt(px(4.0))
                        .child(
                            pill_button(
                                SharedString::from(format!("{id_prefix}-cancel")),
                                "Cancel",
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_cancel.update(cx, |s, cx| {
                                    s.model.overlay = OverlayState::None;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            pill_button(
                                SharedString::from(format!("{id_prefix}-submit")),
                                submit_label,
                                true,
                                theme,
                            )
                            .when(!can_submit, |b| b.opacity(0.45))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if can_submit {
                                    on_submit(cx);
                                }
                            }),
                        ),
                ),
        )
        .into_any_element()
}

fn playlist_radio_option(
    id: SharedString,
    title: &'static str,
    subtitle: &'static str,
    selected: bool,
    theme: &ThemeTokens,
    on_select: impl Fn(&mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex()
        .items_start()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            on_select(cx);
        })
        .child(
            div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    theme.accent
                } else {
                    theme.text_muted
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(theme.accent))
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(subtitle),
                ),
        )
        .into_any_element()
}

/// Top-most Cloud Modification Safety Modal shown before writing to Deezer's cloud API.
/// Gives the user three explicit choices:
/// 1. Proceed & keep warning (`AskEveryTime`)
/// 2. Proceed & mute warning (`AllowSilently`)
/// 3. Disable all modifications (`ReadOnly` — aborts this action and locks out all writes)
///
/// Also includes a Cancel button (abort without changing policy).
fn render_cloud_write_safety_modal(
    action: &CloudWriteAction,
    current_policy: CloudWritePolicy,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let destructive = action.is_destructive();
    let accent_color = if destructive {
        theme.danger
    } else {
        theme.accent
    };
    let show_mute_option = !(destructive && current_policy == CloudWritePolicy::AllowSilently);

    let s_bg = store.clone();
    let s_close = store.clone();
    let s_keep = store.clone();
    let s_mute = store.clone();
    let s_ro = store.clone();
    let s_cancel = store.clone();

    div()
        .id("cloud-write-safety-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.65))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            s_bg.update(cx, |s, cx| s.cancel_pending_cloud_write(cx));
        })
        .child(
            div()
                .id("cloud-write-safety-card")
                .w(px(460.0))
                .p(px(22.0))
                .rounded(px(14.0))
                .bg(theme.bg_surface)
                .border_1()
                .border_color(accent_color)
                .flex()
                .flex_col()
                .gap(px(14.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    Icon::new(IconName::ShieldAlert)
                                        .medium()
                                        .color(accent_color),
                                )
                                .child(
                                    div()
                                        .font_family(theme.font_display)
                                        .text_size(px(18.0))
                                        .text_color(theme.text_primary)
                                        .child(action.title()),
                                ),
                        )
                        .child(
                            icon_button("cws-close", IconName::X, 26.0, false, theme)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_close.update(cx, |s, cx| s.cancel_pending_cloud_write(cx));
                                }),
                        ),
                )
                .child(
                    div()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(theme.bg_chrome)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(action.summary()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(
                            "• This sends a live write request to your Deezer account and syncs immediately across official Deezer desktop, web, and mobile clients.",
                        )
                        .child(
                            "• Deezer does not offer automatic server-side undo for playlist modifications or deletions.",
                        )
                        .child(
                            "• You can switch between Ask every time, Allow silently, and Read-only mode anytime in Settings → Library Sync & Write Safety.",
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .id("cws-proceed-keep")
                                .w_full()
                                .px(px(14.0))
                                .py(px(10.0))
                                .rounded(px(9.0))
                                .bg(accent_color)
                                .hover(|s| s.opacity(0.9))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_on_accent)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let target_policy = if destructive
                                        && current_policy == CloudWritePolicy::AllowSilently
                                    {
                                        CloudWritePolicy::AllowSilently
                                    } else {
                                        CloudWritePolicy::AskEveryTime
                                    };
                                    s_keep.update(cx, |s, cx| {
                                        s.confirm_pending_cloud_write(target_policy, cx);
                                    });
                                })
                                .child(if destructive
                                    && current_policy == CloudWritePolicy::AllowSilently
                                {
                                    "Confirm permanent deletion"
                                } else {
                                    "Proceed & keep warning"
                                }),
                        )
                        .when(show_mute_option, |d| {
                            d.child(
                                div()
                                    .id("cws-proceed-mute")
                                    .w_full()
                                    .px(px(14.0))
                                    .py(px(9.0))
                                    .rounded(px(9.0))
                                    .bg(theme.bg_chrome)
                                    .hover(|s| s.bg(theme.bg_hover))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_primary)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        s_mute.update(cx, |s, cx| {
                                            s.confirm_pending_cloud_write(
                                                CloudWritePolicy::AllowSilently,
                                                cx,
                                            );
                                        });
                                    })
                                    .child("Proceed & mute future warnings"),
                            )
                        })
                        .child(
                            div()
                                .id("cws-disable-all")
                                .w_full()
                                .px(px(14.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(theme.bg_chrome)
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.warning)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_ro.update(cx, |s, cx| {
                                        s.confirm_pending_cloud_write(
                                            CloudWritePolicy::ReadOnly,
                                            cx,
                                        );
                                    });
                                })
                                .child(Icon::new(IconName::Lock).small().color(theme.warning))
                                .child("Disable all modifications (Read-only mode)"),
                        )
                        .child(
                            div()
                                .id("cws-cancel")
                                .w_full()
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_cancel
                                        .update(cx, |s, cx| s.cancel_pending_cloud_write(cx));
                                })
                                .child("Cancel"),
                        ),
                ),
        )
        .into_any_element()
}

trait ShellCondExt: Sized {
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
    fn when_some<T>(self, opt: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match opt {
            Some(v) => f(self, v),
            None => self,
        }
    }
}

impl ShellCondExt for gpui::Div {}
impl ShellCondExt for gpui::Stateful<gpui::Div> {}
