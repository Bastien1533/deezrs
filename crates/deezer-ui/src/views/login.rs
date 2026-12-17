//! ARL Login Screen with explicit network vs expired-ARL error differentiation
//! and optional Guest Browse mode.

use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Styled, div, px,
};

use crate::icons::{FilledIcon, Icon, IconName};
use crate::state::{AppStore, AuthErrorKind, Route};
use crate::theme::ThemeTokens;
use crate::views::RootView;
use crate::views::components::{TextInputBoxProps, pill_button, text_input_box};
use crate::views::shell::ActiveInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArlHelpBrowser {
    #[default]
    Chrome,
    Firefox,
    Safari,
}

impl ArlHelpBrowser {
    const ALL: [Self; 3] = [Self::Chrome, Self::Firefox, Self::Safari];

    fn id_suffix(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Firefox => "firefox",
            Self::Safari => "safari",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome / Edge / Brave",
            Self::Firefox => "Firefox",
            Self::Safari => "Safari",
        }
    }

    fn steps(self) -> &'static [&'static str] {
        match self {
            Self::Chrome => &[
                "Open deezer.com and sign in to your account.",
                "Open DevTools (F12, or Cmd+Option+I / Ctrl+Shift+I).",
                "Go to Application -> Cookies -> https://www.deezer.com.",
                "Copy the Value of the \"arl\" cookie and paste it above.",
            ],
            Self::Firefox => &[
                "Open deezer.com and sign in to your account.",
                "Open DevTools (F12, or Cmd+Option+I / Ctrl+Shift+I).",
                "Go to Storage -> Cookies -> https://www.deezer.com.",
                "Click \"arl\", copy its Value, and paste it above.",
            ],
            Self::Safari => &[
                "Enable Develop menu in Safari -> Settings -> Advanced.",
                "Open deezer.com and sign in to your account.",
                "Open Develop -> Show Web Inspector (Cmd+Option+I).",
                "Go to Storage -> Cookies -> www.deezer.com and copy \"arl\".",
            ],
        }
    }
}

pub fn render_login(
    active_input: ActiveInput,
    arl_help_open: bool,
    arl_help_browser: ArlHelpBrowser,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (arl_input, loading, err_kind, dl_count, reduced_motion) = {
        let s = store.read(cx);
        (
            s.model.arl_input.clone(),
            s.model.auth_loading,
            s.model.auth_error.clone(),
            s.model.local_files.len(),
            s.model.settings.reduced_motion,
        )
    };

    let store_submit = store.clone();
    let store_arl_read = store.clone();
    let store_guest = store.clone();
    let store_offline = store.clone();

    let banner = match &err_kind {
        AuthErrorKind::None => None,
        AuthErrorKind::ArlExpired => Some((
            theme.warning,
            "Your ARL cookie has expired or is invalid. Paste a fresh \"arl\" cookie from deezer.com to sign in.",
        )),
        AuthErrorKind::NoNetwork(msg) => Some((
            theme.danger,
            if msg.is_empty() {
                "Network unreachable — cannot contact deezer.com. You can still play local downloads offline."
            } else {
                msg.as_str()
            },
        )),
        AuthErrorKind::Other(msg) => Some((theme.danger, msg.as_str())),
    };

    let arl_display = if arl_input.is_empty() {
        String::new()
    } else if arl_input.len() > 16 {
        format!(
            "{}...{} ({} chars)",
            &arl_input[..8],
            &arl_input[arl_input.len() - 6..],
            arl_input.len()
        )
    } else {
        "*".repeat(arl_input.len())
    };

    div()
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .child(
            div()
                .w(px(460.0))
                .max_w_full()
                .p(px(28.0))
                .rounded(px(16.0))
                .bg(theme.bg_surface)
                .flex()
                .flex_col()
                .gap(px(18.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(8.0))
                                .bg(theme.accent_violet)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::filled(FilledIcon::Heart)
                                        .small()
                                        .color(theme.text_primary),
                                ),
                        )
                        .child(
                            div()
                                .font_family(theme.font_display)
                                .text_size(px(26.0))
                                .text_color(theme.text_primary)
                                .child("Sign in to Deezer"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .child("Authenticate using your Deezer \"arl\" browser cookie. Default quality is MP3 320 kbps (changeable anytime in Settings)."),
                )
                .when_some(banner, |d, (color, msg)| {
                    d.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme.bg_surface)
                            .border_1()
                            .border_color(color)
                            .text_size(px(12.0))
                            .text_color(color)
                            .child(msg.to_string()),
                    )
                })
                .child(text_input_box(
                    TextInputBoxProps {
                        id: "login-arl-box".into(),
                        display_text: arl_display,
                        placeholder:
                            "Click here, paste your Deezer ARL cookie (Cmd/Ctrl+V), and press Enter...",
                        is_empty: arl_input.is_empty(),
                        focused: active_input == ActiveInput::Arl,
                        reduced_motion,
                        multiline: false,
                        height_px: 40.0,
                        text_size_px: 13.0,
                        theme,
                    },
                    cx,
                    |view, cx| view.set_active_input(ActiveInput::Arl, cx),
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            pill_button(
                                "login-submit",
                                if loading { "Connecting..." } else { "Sign in with ARL" },
                                true,
                                theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let arl = store_arl_read.read(cx).model.arl_input.clone();
                                store_submit.update(cx, |s, cx| s.login_with_arl(arl, cx));
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    pill_button("login-guest", "Browse Charts", false, theme)
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            store_guest.update(cx, |s, cx| {
                                                s.navigate(Route::Home, cx);
                                                s.load_public_charts(cx);
                                            });
                                        }),
                                )
                                .when(dl_count > 0, |d| {
                                    d.child(
                                        pill_button(
                                            "login-offline",
                                            format!("Offline ({dl_count})"),
                                            false,
                                            theme,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |_, _, cx| {
                                                store_offline.update(cx, |s, cx| {
                                                    s.navigate(Route::Downloads, cx);
                                                });
                                            },
                                        ),
                                    )
                                }),
                        ),
                )
                .child(render_arl_explainer(
                    arl_help_open,
                    arl_help_browser,
                    theme,
                    cx,
                )),
        )
        .into_any_element()
}

fn render_arl_explainer(
    open: bool,
    browser: ArlHelpBrowser,
    theme: &ThemeTokens,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let mut box_el = div()
        .w_full()
        .pt(px(6.0))
        .border_t_1()
        .border_color(theme.border_subtle)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .id("login-arl-help-toggle")
                .py(px(4.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(12.0))
                .text_color(theme.text_secondary)
                .hover(|s| s.text_color(theme.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| view.toggle_arl_help(cx)),
                )
                .child("How do I get my ARL?")
                .child(
                    Icon::new(if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .small()
                    .color(theme.text_muted),
                ),
        );

    if open {
        box_el = box_el.child(
            div()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(theme.bg_canvas)
                .border_1()
                .border_color(theme.border_subtle)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .children(ArlHelpBrowser::ALL.into_iter().map(|tab| {
                            pill_button(
                                format!("login-arl-tab-{}", tab.id_suffix()),
                                tab.label(),
                                tab == browser,
                                theme,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, _, cx| {
                                    view.set_arl_help_browser(tab, cx);
                                }),
                            )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(browser.steps().iter().enumerate().map(|(idx, step)| {
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child(format!("{}. {step}", idx + 1))
                        })),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child("Never share your ARL."),
                ),
        );
    }

    box_el.into_any_element()
}

trait LoginCondExt: Sized {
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

impl LoginCondExt for gpui::Div {}
