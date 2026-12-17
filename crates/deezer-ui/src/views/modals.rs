//! Overlay modals (`AddToPlaylistPicker`, `CreatePlaylistModal`, `RenamePlaylistModal`, `CloudWriteSafetyModal`).

use deezer_core::models::{Playlist, PlaylistStatus, Track};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{Icon, IconName};
use crate::platform::CloudWritePolicy;
use crate::state::{AppStore, CloudWriteAction, OverlayState};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{
    TextInputBoxProps, icon_button, modal_frame, pill_button, text_input_box,
};
use crate::views::shell::ActiveInput;

pub fn render_add_to_playlist_picker(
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

enum PlaylistFormMode {
    Create,
    Edit(Playlist),
}

pub fn render_create_playlist_modal(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    render_playlist_form_modal(PlaylistFormMode::Create, active_input, theme, store, cx)
}

pub fn render_rename_playlist_modal(
    playlist: &Playlist,
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    render_playlist_form_modal(
        PlaylistFormMode::Edit(playlist.clone()),
        active_input,
        theme,
        store,
        cx,
    )
}

fn render_playlist_form_modal(
    mode: PlaylistFormMode,
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let is_edit = matches!(mode, PlaylistFormMode::Edit(_));
    let id_prefix = if is_edit { "rename-pl" } else { "create-pl" };
    let heading = if is_edit { "Edit playlist" } else { "Create playlist" };
    let submit_label = if is_edit { "Save" } else { "Create" };

    let (name_val, desc_val, selected_status, reduced_motion) = {
        let s = store.read(cx);
        if is_edit {
            (
                s.model.rename_playlist_input.clone(),
                s.model.rename_playlist_description.clone(),
                s.model.rename_playlist_status,
                s.model.settings.reduced_motion,
            )
        } else {
            (
                s.model.new_playlist_title.clone(),
                s.model.new_playlist_description.clone(),
                s.model.new_playlist_status,
                s.model.settings.reduced_motion,
            )
        }
    };
    let name_focused = if is_edit {
        active_input == ActiveInput::RenamePlaylist
    } else {
        active_input == ActiveInput::NewPlaylist
    };
    let desc_focused = if is_edit {
        active_input == ActiveInput::EditPlaylistDescription
    } else {
        active_input == ActiveInput::NewPlaylistDescription
    };

    let s_bg = store.clone();
    let s_x = store.clone();
    let s_cancel = store.clone();
    let s_pub = store.clone();
    let s_priv = store.clone();
    let s_collab = store.clone();
    let s_submit = store.clone();
    let title_submit = name_val.clone();
    let desc_submit = desc_val.clone();

    let is_public = selected_status != PlaylistStatus::Private;
    let is_private = selected_status == PlaylistStatus::Private;
    let is_collab = selected_status == PlaylistStatus::Collaborative;
    let can_submit = !name_val.trim().is_empty();

    let name_input = text_input_box(
        TextInputBoxProps {
            id: SharedString::from(format!("{id_prefix}-name-input")),
            display_text: name_val.clone(),
            placeholder: "Playlist name",
            is_empty: name_val.is_empty(),
            focused: name_focused,
            reduced_motion,
            multiline: false,
            height_px: 40.0,
            text_size_px: 13.0,
            theme,
        },
        cx,
        move |view, cx| {
            view.set_active_input(
                if is_edit {
                    ActiveInput::RenamePlaylist
                } else {
                    ActiveInput::NewPlaylist
                },
                cx,
            );
        },
    );

    let desc_input = text_input_box(
        TextInputBoxProps {
            id: SharedString::from(format!("{id_prefix}-desc-input")),
            display_text: desc_val.clone(),
            placeholder: "Playlist description",
            is_empty: desc_val.is_empty(),
            focused: desc_focused,
            reduced_motion,
            multiline: true,
            height_px: 88.0,
            text_size_px: 13.0,
            theme,
        },
        cx,
        move |view, cx| {
            view.set_active_input(
                if is_edit {
                    ActiveInput::EditPlaylistDescription
                } else {
                    ActiveInput::NewPlaylistDescription
                },
                cx,
            );
        },
    );

    let on_select_public = move |cx: &mut gpui::App| {
        s_pub.update(cx, |s, cx| {
            let st = if is_edit {
                &mut s.model.rename_playlist_status
            } else {
                &mut s.model.new_playlist_status
            };
            if *st == PlaylistStatus::Private {
                *st = PlaylistStatus::Public;
            }
            cx.notify();
        });
    };
    let on_select_private = move |cx: &mut gpui::App| {
        s_priv.update(cx, |s, cx| {
            let st = if is_edit {
                &mut s.model.rename_playlist_status
            } else {
                &mut s.model.new_playlist_status
            };
            *st = PlaylistStatus::Private;
            cx.notify();
        });
    };
    let on_toggle_collab = move |cx: &mut gpui::App| {
        s_collab.update(cx, |s, cx| {
            let st = if is_edit {
                &mut s.model.rename_playlist_status
            } else {
                &mut s.model.new_playlist_status
            };
            *st = if *st == PlaylistStatus::Collaborative {
                PlaylistStatus::Public
            } else {
                PlaylistStatus::Collaborative
            };
            cx.notify();
        });
    };
    let on_submit = move |cx: &mut gpui::App| {
        let t = title_submit.clone();
        let d = desc_submit.clone();
        match &mode {
            PlaylistFormMode::Create => {
                s_submit.update(cx, |s, cx| {
                    s.create_playlist_with_details(t, d, selected_status, cx);
                });
            }
            PlaylistFormMode::Edit(pl) => {
                let p = pl.clone();
                s_submit.update(cx, |s, cx| {
                    s.update_playlist_details(p, t, d, selected_status, cx);
                });
            }
        }
    };

    modal_frame(
        id_prefix,
        560.0,
        theme,
        move |cx| {
            s_bg.update(cx, |s, cx| {
                s.model.overlay = OverlayState::None;
                cx.notify();
            });
        },
        |card| {
            card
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
                        .child(name_input),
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
                        .child(desc_input),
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
                )
        },
    )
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
pub fn render_cloud_write_safety_modal(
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

