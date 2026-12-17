//! OpenDeezer Connect Device Picker Modal (`OverlayState::ConnectPicker`).

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, div, px,
};

use crate::icons::IconName;
use crate::state::{AppStore, OverlayState};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{icon_button, modal_frame, pill_button};

pub fn render_connect_picker(
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (devices, scanning, active_dev, host_running, host_addr, err_msg) = {
        let s = store.read(cx);
        (
            s.model.connect_devices.clone(),
            s.model.connect_scanning,
            s.model.connect_active_device.clone(),
            s.model.connect_host_running,
            s.model.connect_host_addr.clone(),
            s.model.connect_error.clone(),
        )
    };

    let store_backdrop = store.clone();
    let store_close = store.clone();
    let store_scan = store.clone();
    let store_disc = store.clone();

    modal_frame(
        "connect-picker",
        420.0,
        theme,
        move |cx| {
            store_backdrop.update(cx, |s, cx| {
                s.model.overlay = OverlayState::None;
                cx.notify();
            });
        },
        |card| {
            card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.text_primary)
                                .child("OpenDeezer Connect"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    pill_button(
                                        "cp-scan",
                                        if scanning { "Scanning..." } else { "Scan LAN" },
                                        false,
                                        theme,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        store_scan.update(cx, |s, cx| s.scan_connect_devices(cx));
                                    }),
                                )
                                .child(
                                    icon_button("cp-close", IconName::X, 28.0, false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_close.update(cx, |s, cx| {
                                                s.model.overlay = OverlayState::None;
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(if active_dev.is_none() {
                            theme.accent_soft
                        } else {
                            theme.bg_surface
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .child("This Computer (Local Audio)"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted)
                                        .child(if host_running {
                                            format!("Host active on {host_addr}")
                                        } else {
                                            "Connect host off (Settings to enable)".into()
                                        }),
                                ),
                        )
                        .child(pill_button(
                            "cp-local",
                            if active_dev.is_none() { "Active" } else { "Switch" },
                            active_dev.is_none(),
                            theme,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            store_disc.update(cx, |s, cx| s.disconnect_remote(cx));
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child("DISCOVERED LAN DEVICES"),
                        )
                        .children(if devices.is_empty() {
                            vec![
                                div()
                                    .py(px(12.0))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_secondary)
                                    .child(if scanning {
                                        "Searching for devices on your local network..."
                                    } else {
                                        "No remote OpenDeezer devices found yet."
                                    })
                                    .into_any_element(),
                            ]
                        } else {
                            devices
                                .into_iter()
                                .enumerate()
                                .map(|(i, dev)| {
                                    let is_active = active_dev
                                        .as_ref()
                                        .is_some_and(|a| a.addr == dev.addr);
                                    let dev_conn = dev.clone();
                                    let s_conn = store.clone();
                                    div()
                                        .id(SharedString::from(format!("cp-dev-{i}")))
                                        .p(px(12.0))
                                        .rounded(px(10.0))
                                        .bg(if is_active {
                                            theme.accent_soft
                                        } else {
                                            theme.bg_surface
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .text_size(px(13.0))
                                                        .text_color(theme.text_primary)
                                                        .truncate()
                                                        .child(dev.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(theme.text_muted)
                                                        .truncate()
                                                        .child(format!(
                                                            "{} · {} {}",
                                                            dev.addr, dev.client, dev.version
                                                        )),
                                                ),
                                        )
                                        .child(
                                            pill_button(
                                                SharedString::from(format!("cp-conn-{i}")),
                                                if is_active { "Connected" } else { "Connect" },
                                                is_active,
                                                theme,
                                            )
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                let d = dev_conn.clone();
                                                s_conn.update(cx, |s, cx| s.connect_to_device(d, cx));
                                            }),
                                        )
                                        .into_any_element()
                                })
                                .collect()
                        }),
                )
                .children(err_msg.into_iter().map(|msg| {
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.danger)
                        .child(msg)
                        .into_any_element()
                }))
        },
    )
}
