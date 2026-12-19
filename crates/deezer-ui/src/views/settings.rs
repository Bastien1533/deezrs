//! Account, Audio Quality, Device, Equalizer, Download Path, & Appearance Settings.

use deezer_core::models::{AudioQuality, DownloadQuality};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, div, px,
};

use crate::icons::{Icon, IconName};
use crate::platform::CloudWritePolicy;
use crate::state::{AppStore, NowPlayingTab, Route};
use crate::theme::{ThemePreset, ThemeTokens};
use crate::views::RootView;
use crate::views::components::{
    TextInputBoxProps, cover_box, icon_button, pill_button, text_input_box,
};
use crate::views::shell::ActiveInput;

pub fn render_settings(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (
        account,
        profiles,
        profiles_loading,
        profile_switching,
        settings,
        devices,
        arl_input,
        auth_loading,
        connect_running,
        connect_addr,
        connect_code,
        cloud_sync_label,
        lib_sync_label,
    ) = {
        let s = store.read(cx);
        (
            s.model.account.clone(),
            s.model.profiles.clone(),
            s.model.profiles_loading,
            s.model.profile_switching,
            s.model.settings.clone(),
            s.model.audio_devices.clone(),
            s.model.arl_input.clone(),
            s.model.auth_loading,
            s.model.connect_host_running,
            s.model.connect_host_addr.clone(),
            s.model.connect_pairing_code.clone(),
            s.model.queue_sync_status().short_label(),
            s.model.library_sync_status.short_label(),
        )
    };

    let store_logout = store.clone();
    let store_login = store.clone();
    let store_arl_sync = store.clone();
    let store_rg = store.clone();
    let store_gap = store.clone();
    let store_theme = store.clone();
    let store_motion = store.clone();
    let store_connect_host = store.clone();
    let store_connect_code = store.clone();
    let store_cloud_toggle = store.clone();
    let store_lib_auto = store.clone();
    let store_lib_refresh = store.clone();
    let store_scrobble = store.clone();
    let store_eq = store.clone();
    let store_dl_open = store.clone();
    let dl_dir = settings.download_dir.clone();

    let mut account_rows: Vec<AnyElement> = vec![
            if account.logged_in {
                let s_go_login = store.clone();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .text_color(theme.text_primary)
                                    .child(format!(
                                        "{}{}",
                                        account.name,
                                        if account.can_hifi {
                                            " · HiFi / Lossless"
                                        } else if account.premium {
                                            " · Premium"
                                        } else {
                                            " · Standard"
                                        }
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_secondary)
                                    .child(format!(
                                        "Offer: {} · Can stream HQ: {}",
                                        if account.offer.is_empty() {
                                            "—"
                                        } else {
                                            &account.offer
                                        },
                                        if account.can_hq { "yes" } else { "no" }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                pill_button("set-switch-arl", "Switch ARL", false, theme)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        s_go_login.update(cx, |s, cx| {
                                            s.navigate(Route::Login, cx);
                                        });
                                    }),
                            )
                            .child(
                                pill_button("set-logout", "Log out", false, theme).on_mouse_down(
                                    MouseButton::Left,
                                    move |_, _, cx| {
                                        store_logout.update(cx, |s, cx| s.logout(cx));
                                    },
                                ),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .text_size(px(13.0))
                    .text_color(theme.text_secondary)
                    .child("Guest / Offline mode — enter your Deezer ARL cookie below to unlock personal library & 320 kbps / FLAC streams.")
                    .into_any_element()
            },
    ];
    if account.logged_in && (profiles.len() > 1 || account.family_enabled || profiles_loading) {
        let store_prof_refresh = store.clone();
        account_rows.push(
            div()
                .pt(px(10.0))
                .border_t_1()
                .border_color(theme.border_subtle)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(if profile_switching {
                                    "Family Profiles — switching..."
                                } else if profiles_loading && profiles.is_empty() {
                                    "Family Profiles — loading..."
                                } else {
                                    "Family Profiles"
                                }),
                        )
                        .child(
                            icon_button(
                                "set-profiles-refresh",
                                IconName::RefreshCw,
                                24.0,
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_prof_refresh.update(cx, |s, cx| s.load_profiles(cx));
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .children(profiles.iter().map(|p| {
                            let is_cur = p.current || p.user_id == account.user_id;
                            let uid = p.user_id.clone();
                            let pic_url = p.picture_url(120);
                            let s_sw = store.clone();
                            let suffix = if p.is_admin {
                                " (Admin)"
                            } else if p.is_kid {
                                " (Kids)"
                            } else {
                                ""
                            };
                            div()
                                .id(SharedString::from(format!("set-prof-{}", p.user_id)))
                                .h(px(34.0))
                                .pl(px(6.0))
                                .pr(px(12.0))
                                .rounded(px(999.0))
                                .bg(if is_cur {
                                    theme.accent
                                } else {
                                    theme.bg_hover
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_sw.update(cx, |s, cx| s.switch_profile(uid.clone(), cx));
                                })
                                .child(if pic_url.is_empty() {
                                    div()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(11.0))
                                        .bg(theme.bg_surface)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(IconName::User)
                                                .with_size(px(12.0))
                                                .color(theme.text_secondary),
                                        )
                                        .into_any_element()
                                } else {
                                    cover_box(&pic_url, 22.0, 11.0, &p.name, theme, store, cx)
                                })
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(if is_cur {
                                            theme.text_on_accent
                                        } else {
                                            theme.text_primary
                                        })
                                        .child(format!("{}{suffix}", p.name)),
                                )
                        })),
                )
                .into_any_element(),
        );
    }
    account_rows.push(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div().flex_1().child(text_input_box(
                        TextInputBoxProps {
                            id: "set-arl-input".into(),
                            display_text: mask_arl(&arl_input),
                            placeholder: "Paste ARL cookie token (click here, then Cmd/Ctrl+V or type)...",
                            is_empty: arl_input.is_empty(),
                            focused: active_input == ActiveInput::Arl,
                            reduced_motion: settings.reduced_motion,
                            multiline: false,
                            height_px: 38.0,
                            text_size_px: 13.0,
                            theme,
                        },
                        cx,
                        |view, cx| view.set_active_input(ActiveInput::Arl, cx),
                    )),
                )
                .child(
                    pill_button(
                        "set-arl-signin",
                        if auth_loading {
                            "Signing in..."
                        } else {
                            "Apply ARL"
                        },
                        true,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let arl = store_arl_sync.read(cx).model.arl_input.clone();
                        store_login.update(cx, |s, cx| s.login_with_arl(arl, cx));
                    }),
                )
                .into_any_element(),
    );
    let account_card = section_card("Account & Authentication", theme, account_rows);

    let stream_qualities = [
        (AudioQuality::Mp3_128, "MP3 128"),
        (AudioQuality::Mp3_320, "MP3 320 (Default)"),
        (AudioQuality::Flac, "FLAC"),
        (AudioQuality::Flac24, "FLAC 24-bit"),
    ];
    let dl_qualities = [
        (DownloadQuality::Mp3_128, "MP3 128"),
        (DownloadQuality::Mp3_320, "MP3 320 (Default)"),
        (DownloadQuality::Flac, "FLAC"),
        (DownloadQuality::Flac24, "FLAC 24-bit"),
    ];

    let quality_card = section_card(
        "Streaming & Download Quality",
        theme,
        vec![
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Playback quality"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .children(stream_qualities.into_iter().map(|(q, label)| {
                            let active = settings.stream_quality == q;
                            let s_q = store.clone();
                            pill_button(
                                SharedString::from(format!("set-sq-{}", q.as_str())),
                                label,
                                active,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_q.update(cx, |s, cx| s.set_stream_quality(q, cx));
                            })
                        })),
                )
                .into_any_element(),
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Default download quality"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .children(dl_qualities.into_iter().map(|(q, label)| {
                            let active = settings.download_quality == q;
                            let s_q = store.clone();
                            pill_button(
                                SharedString::from(format!("set-dq-{}", q.as_str())),
                                label,
                                active,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_q.update(cx, |s, cx| s.set_download_quality(q, cx));
                            })
                        })),
                )
                .into_any_element(),
        ],
    );

    let crossfade_opts: &[(u32, &str)] = &[(0, "Off"), (3000, "3s"), (6000, "6s"), (10000, "10s")];
    let audio_card = section_card(
        "Audio Playback & Output Device",
        theme,
        vec![
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    pill_button(
                        "set-rg",
                        if settings.replay_gain {
                            "✓ ReplayGain On"
                        } else {
                            "○ ReplayGain Off"
                        },
                        settings.replay_gain,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_rg.update(cx, |s, cx| {
                            s.model.settings.replay_gain = !s.model.settings.replay_gain;
                            let on = s.model.settings.replay_gain;
                            s.player.set_replay_gain(on);
                            s.persist_settings();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    pill_button(
                        "set-gapless",
                        if settings.gapless {
                            "✓ Gapless On"
                        } else {
                            "○ Gapless Off"
                        },
                        settings.gapless,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_gap.update(cx, |s, cx| {
                            s.model.settings.gapless = !s.model.settings.gapless;
                            let on = s.model.settings.gapless;
                            s.player.set_gapless(on);
                            s.persist_settings();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    pill_button("set-open-eq", "Open 10-band EQ & Sleep Timer", false, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_eq.update(cx, |s, cx| {
                                s.toggle_queue_overlay(NowPlayingTab::Equalizer, cx);
                            });
                        }),
                )
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Crossfade:"),
                )
                .children(crossfade_opts.iter().map(|&(ms, label)| {
                    let active = settings.crossfade_ms == ms;
                    let s_cf = store.clone();
                    pill_button(
                        SharedString::from(format!("set-cf-{ms}")),
                        label,
                        active,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        s_cf.update(cx, |s, cx| {
                            s.model.settings.crossfade_ms = ms;
                            s.player.set_crossfade_ms(ms);
                            s.persist_settings();
                            cx.notify();
                        });
                    })
                }))
                .into_any_element(),
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Output device"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child({
                            let s_def = store.clone();
                            pill_button(
                                "set-dev-default",
                                "System Default",
                                settings.output_device.is_none(),
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_def.update(cx, |s, cx| s.set_output_device(None, cx));
                            })
                        })
                        .children(devices.into_iter().enumerate().map(|(i, dev)| {
                            let active = settings.output_device.as_deref() == Some(&dev.id);
                            let id = dev.id.clone();
                            let s_d = store.clone();
                            pill_button(
                                SharedString::from(format!("set-dev-{i}")),
                                dev.name,
                                active,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_d.update(cx, |s, cx| s.set_output_device(Some(id.clone()), cx));
                            })
                        })),
                )
                .into_any_element(),
        ],
    );

    let storage_appearance_card = section_card(
        "Storage & Appearance",
        theme,
        vec![
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .child(format!("Downloads folder: {}", dl_dir.display())),
                )
                .child(
                    pill_button("set-open-dl-dir", "Open folder", false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            store_dl_open.read(cx).platform.reveal_in_folder(&dl_dir);
                        },
                    ),
                )
                .into_any_element(),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .child("Theme:"),
                )
                .children(ThemePreset::ALL.into_iter().map(|preset| {
                    let active = settings.theme_preset == preset;
                    let s_theme = store_theme.clone();
                    pill_button(
                        SharedString::from(format!("set-theme-{}", preset.as_str())),
                        preset.label(),
                        active,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        s_theme.update(cx, |s, cx| {
                            s.model.set_theme_preset(preset);
                            s.persist_settings();
                            cx.notify();
                        });
                    })
                }))
                .child(
                    pill_button(
                        "set-reduced-motion",
                        if settings.reduced_motion {
                            "Reduced motion: On"
                        } else {
                            "Reduced motion: Off"
                        },
                        settings.reduced_motion,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_motion.update(cx, |s, cx| s.toggle_reduced_motion(cx));
                    }),
                )
                .into_any_element(),
        ],
    );

    let connect_card = section_card(
        "OpenDeezer Connect (LAN Remote)",
        theme,
        vec![
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .child(if connect_running {
                                    format!("Active on {connect_addr} (LAN discovery)")
                                } else {
                                    "Allow other OpenDeezer devices on your LAN to control playback"
                                        .to_string()
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format!(
                                    "Auth mode: {} · Port: {}",
                                    settings.connect_auth_mode, settings.connect_port
                                )),
                        ),
                )
                .child(
                    pill_button(
                        "set-connect-host",
                        if connect_running {
                            "Disable Host"
                        } else {
                            "Enable Host"
                        },
                        connect_running,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_connect_host.update(cx, |s, cx| s.toggle_connect_host(cx));
                    }),
                )
                .into_any_element(),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Auth:"),
                )
                .children(
                    [
                        ("account", "Same Account"),
                        ("token", "Access Token"),
                        ("session", "6-Digit Pairing"),
                        ("none", "Localhost Only"),
                    ]
                    .into_iter()
                    .map(|(mode, label)| {
                        let s_mode = store.clone();
                        let active = settings.connect_auth_mode == mode;
                        pill_button(
                            SharedString::from(format!("set-cauth-{mode}")),
                            label,
                            active,
                            theme,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            s_mode.update(cx, |s, cx| s.set_connect_auth_mode(mode, cx));
                        })
                    }),
                )
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .child(match connect_code {
                            Some(code) => format!("Pairing PIN (5 min): {code}"),
                            None => "Pairing PIN: not generated".to_string(),
                        }),
                )
                .child(
                    pill_button("set-connect-pair-btn", "Generate Code", false, theme)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_connect_code.update(cx, |s, cx| s.regenerate_pairing_code(cx));
                        }),
                )
                .into_any_element(),
        ],
    );

    let cloud_sync_card = section_card(
        "Cloud Queue Sync (Official Deezer)",
        theme,
        vec![
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .child(if settings.cloud_queue_sync {
                                    "Sync active playing queue across Deezer Desktop, Web, and Mobile"
                                        .to_string()
                                } else {
                                    "Cloud queue sync paused (local queue persistence stays active)"
                                        .to_string()
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(if account.logged_in {
                                    format!("Status: {cloud_sync_label} · Automatically stops local playback and syncs when another Deezer client takes over")
                                } else {
                                    "Sign in with a paid Deezer ARL to enable cloud queue sync."
                                        .to_string()
                                }),
                        ),
                )
                .child(
                    pill_button(
                        "set-cloud-sync-toggle",
                        if settings.cloud_queue_sync {
                            "Enabled"
                        } else {
                            "Disabled"
                        },
                        settings.cloud_queue_sync,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_cloud_toggle.update(cx, |s, cx| s.toggle_cloud_queue_sync(cx));
                    }),
                )
                .into_any_element(),
        ],
    );

    let write_policy_desc = match settings.cloud_write_policy {
        CloudWritePolicy::AskEveryTime => {
            "Prompt with a risk & action summary before every Deezer cloud modification."
        }
        CloudWritePolicy::AllowSilently => {
            "Allow normal edits silently (deleting a playlist still always asks for confirmation)."
        }
        CloudWritePolicy::ReadOnly => {
            "All Deezer cloud-modifying buttons are locked & disabled. Read-only pull sync stays active."
        }
    };

    let library_safety_card = section_card(
        "Library Sync & Write Safety",
        theme,
        vec![
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .child("Cloud modification policy"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(write_policy_desc),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .children(
                            [
                                (CloudWritePolicy::AskEveryTime, "Ask every time"),
                                (CloudWritePolicy::AllowSilently, "Allow silently"),
                                (CloudWritePolicy::ReadOnly, "Read-only (Disabled)"),
                            ]
                            .into_iter()
                            .map(|(policy, label)| {
                                let s_pol = store.clone();
                                let active = settings.cloud_write_policy == policy;
                                pill_button(
                                    SharedString::from(format!("set-write-pol-{}", policy.as_str())),
                                    label,
                                    active,
                                    theme,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_pol.update(cx, |s, cx| s.set_cloud_write_policy(policy, cx));
                                })
                            }),
                        ),
                )
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .child("Auto-sync playlists, favourites & saved albums (read-only pull)"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format!(
                                    "Status: {lib_sync_label} · Never pushes or overwrites remote playlists automatically"
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            pill_button(
                                "set-lib-refresh-now",
                                "Refresh now",
                                false,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_lib_refresh.update(cx, |s, cx| s.sync_library(true, cx));
                            }),
                        )
                        .child(
                            pill_button(
                                "set-lib-auto-toggle",
                                if settings.library_auto_sync {
                                    "Enabled"
                                } else {
                                    "Manual"
                                },
                                settings.library_auto_sync,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_lib_auto.update(cx, |s, cx| s.toggle_library_auto_sync(cx));
                            }),
                        ),
                )
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child("Library pull interval"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .children([(30u64, "30s"), (90u64, "90s"), (300u64, "5m")].into_iter().map(
                            |(secs, label)| {
                                let s_iv = store.clone();
                                let active = settings.library_sync_interval_secs == secs;
                                pill_button(
                                    SharedString::from(format!("set-lib-iv-{secs}")),
                                    label,
                                    active,
                                    theme,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    s_iv.update(cx, |s, cx| s.set_library_sync_interval(secs, cx));
                                })
                            },
                        )),
                )
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_primary)
                                .child("Report listening history to Deezer (log.listen)"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(if settings.cloud_write_policy == CloudWritePolicy::ReadOnly {
                                    "Disabled automatically while Read-only mode is active."
                                } else {
                                    "Opt-in: updates official Recently played and trains Flow."
                                }),
                        ),
                )
                .child(
                    pill_button(
                        "set-scrobble-toggle",
                        if settings.scrobble_listening_history
                            && settings.cloud_write_policy != CloudWritePolicy::ReadOnly
                        {
                            "Enabled"
                        } else {
                            "Disabled"
                        },
                        settings.scrobble_listening_history
                            && settings.cloud_write_policy != CloudWritePolicy::ReadOnly,
                        theme,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        store_scrobble
                            .update(cx, |s, cx| s.toggle_scrobble_listening_history(cx));
                    }),
                )
                .into_any_element(),
        ],
    );

    div()
        .w_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .font_family(theme.font_display)
                .text_size(px(26.0))
                .text_color(theme.text_primary)
                .child("Settings"),
        )
        .child(account_card)
        .child(quality_card)
        .child(audio_card)
        .child(storage_appearance_card)
        .child(library_safety_card)
        .child(cloud_sync_card)
        .child(connect_card)
        .into_any_element()
}

fn section_card(
    title: &'static str,
    theme: &ThemeTokens,
    children: Vec<AnyElement>,
) -> AnyElement {
    div()
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(theme.bg_surface)
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme.text_primary)
                .child(title),
        )
        .children(children)
        .into_any_element()
}

fn mask_arl(arl: &str) -> String {
    let len = arl.len();
    if len <= 12 {
        "*".repeat(len)
    } else {
        format!("{}...{} ({} chars)", &arl[..6], &arl[len - 4..], len)
    }
}
