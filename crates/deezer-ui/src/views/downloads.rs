//! Deemix-style Local High-Res Downloader & Offline Library view.
//!
//! Uses GPUI `uniform_list` virtualization for both the Download Queue and
//! Downloaded Offline Tracks so thousands of queued/completed tracks scroll at
//! full frame rate without per-frame cloning.

use std::ops::Range;

use deezer_core::models::DownloadQuality;
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px, relative,
    uniform_list,
};

use crate::icons::{FilledIcon, IconName};
use crate::state::{AppStore, DownloadRow, DownloadsTab};
use crate::theme::{ThemeTokens, format_speed_bps, quality_badge, quality_badge_label};
use crate::views::RootView;
use crate::views::components::{icon_button, pill_button, text_caret, underline_tab};
use crate::views::shell::ActiveInput;

pub fn render_downloads(
    active_input: ActiveInput,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let (settings, dl_count, finished_count, active_dl_count, total_speed_bps, local_count, tab) = {
        let s = store.read(cx);
        let active = s.model.downloads.iter().filter(|r| !r.finished).count();
        let finished = s.model.downloads.len().saturating_sub(active);
        let speed: u64 = s
            .model
            .downloads
            .iter()
            .filter(|r| !r.finished)
            .map(|r| r.speed_bps)
            .sum();
        (
            s.model.settings.clone(),
            s.model.downloads.len(),
            finished,
            active,
            speed,
            s.model.local_files.len(),
            s.model.downloads_tab,
        )
    };

    let store_cancel = store.clone();
    let store_clear_fin = store.clone();
    let store_retag = store.clone();
    let store_scan = store.clone();
    let store_reveal_dir = store.clone();
    let dl_dir = settings.download_dir.clone();

    let header = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .font_family(theme.font_display)
                        .text_size(px(26.0))
                        .text_color(theme.text_primary)
                        .child("Downloads"),
                )
                .child(quality_badge(
                    theme,
                    settings.download_quality.as_str(),
                    matches!(
                        settings.download_quality,
                        DownloadQuality::Flac | DownloadQuality::Flac24
                    ),
                ))
                .when(active_dl_count > 0, |d| {
                    let badge_txt = if total_speed_bps > 0 {
                        format!(
                            "{active_dl_count} active · {}",
                            format_speed_bps(total_speed_bps)
                        )
                    } else {
                        format!("{active_dl_count} active")
                    };
                    d.child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(theme.accent)
                            .text_size(px(11.0))
                            .text_color(theme.text_on_accent)
                            .child(badge_txt),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    pill_button("dl-reveal", "Open folder", false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            let s = store_reveal_dir.read(cx);
                            s.platform.reveal_in_folder(&dl_dir);
                        },
                    ),
                )
                .child(
                    pill_button("dl-rescan", "Rescan local", false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            store_scan.update(cx, |s, cx| s.scan_local_downloads_async(cx));
                        },
                    ),
                )
                .child(
                    pill_button("dl-retag", "Retag Library", false, theme).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, cx| {
                            store_retag.update(cx, |s, cx| s.run_retagger(cx));
                        },
                    ),
                )
                .when(finished_count > 0, |d| {
                    d.child(
                        pill_button("dl-clear-done", "Clear finished", false, theme)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                store_clear_fin.update(cx, |s, cx| {
                                    s.model.clear_finished_downloads();
                                    cx.notify();
                                });
                            }),
                    )
                })
                .when(active_dl_count > 0, |d| {
                    d.child(
                        pill_button("dl-cancel-all", "Cancel all", false, theme).on_mouse_down(
                            MouseButton::Left,
                            move |_, _, cx| {
                                store_cancel.update(cx, |s, cx| s.cancel_downloads(cx));
                            },
                        ),
                    )
                }),
        );

    let tabs_bar = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child({
            let s_t = store.clone();
            underline_tab(
                "dl-tab-queue",
                format!("Queue ({dl_count})"),
                tab == DownloadsTab::Queue,
                theme,
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                s_t.update(cx, |s, cx| {
                    s.model.downloads_tab = DownloadsTab::Queue;
                    cx.notify();
                });
            })
        })
        .child({
            let s_t = store.clone();
            underline_tab(
                "dl-tab-offline",
                format!("Offline tracks ({local_count})"),
                tab == DownloadsTab::Offline,
                theme,
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                s_t.update(cx, |s, cx| {
                    s.model.downloads_tab = DownloadsTab::Offline;
                    cx.notify();
                });
            })
        })
        .child({
            let s_t = store.clone();
            underline_tab(
                "dl-tab-settings",
                "Format & Templates",
                tab == DownloadsTab::Settings,
                theme,
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                s_t.update(cx, |s, cx| {
                    s.model.downloads_tab = DownloadsTab::Settings;
                    cx.notify();
                });
            })
        });

    let body = match tab {
        DownloadsTab::Queue => render_queue_tab(dl_count, theme, store, cx),
        DownloadsTab::Offline => render_offline_tab(local_count, theme, store, cx),
        DownloadsTab::Settings => render_settings_tab(active_input, &settings, theme, store, cx),
    };

    div()
        .w_full()
        .h_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(header)
        .child(tabs_bar)
        .child(div().flex_1().min_h(px(0.0)).w_full().child(body))
        .into_any_element()
}

fn render_queue_tab(
    dl_count: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    if dl_count == 0 {
        return div()
            .p(px(16.0))
            .rounded(px(10.0))
            .bg(theme.bg_surface)
            .text_size(px(13.0))
            .text_color(theme.text_muted)
            .child("No active or recent downloads. Click ↓ on any track, album, or playlist.")
            .into_any_element();
    }

    let list_theme = *theme;
    let list_store = store.clone();

    uniform_list(
        "dl-queue-list",
        dl_count,
        cx.processor(move |_view, range: Range<usize>, _window, cx| {
            let rows_slice: Vec<DownloadRow> = {
                let s = list_store.read(cx);
                let end = range.end.min(s.model.downloads.len());
                if range.start < end {
                    s.model.downloads[range.start..end].to_vec()
                } else {
                    Vec::new()
                }
            };
            rows_slice
                .into_iter()
                .map(|row| render_download_row(row, &list_theme, &list_store))
                .collect()
        }),
    )
    .h_full()
    .w_full()
    .into_any_element()
}

fn render_download_row(
    row: DownloadRow,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
) -> AnyElement {
    let frac = row.progress_fraction();
    let fmt_label = row
        .actual_format
        .as_ref()
        .map(quality_badge_label)
        .unwrap_or("MP3 320");
    let speed_str = if row.speed_bps > 0 && !row.finished {
        format!(" · {}", format_speed_bps(row.speed_bps))
    } else {
        String::new()
    };

    let mut right_actions = div().flex().items_center().gap(px(6.0));
    if let Some(path) = row.completed_path.clone() {
        let s_play = store.clone();
        let s_rev = store.clone();
        let path_rev = path.clone();
        right_actions = right_actions
            .child(
                icon_button(
                    SharedString::from(format!("dl-play-{}", row.job_id)),
                    FilledIcon::Play,
                    28.0,
                    false,
                    theme,
                )
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    s_play.update(cx, |s, cx| s.play_local_file(path.clone(), cx));
                }),
            )
            .child(
                icon_button(
                    SharedString::from(format!("dl-rev-{}", row.job_id)),
                    IconName::Folder,
                    28.0,
                    false,
                    theme,
                )
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    s_rev.read(cx).platform.reveal_in_folder(&path_rev);
                }),
            );
    }

    div()
        .id(SharedString::from(format!("dl-row-wrap-{}", row.job_id)))
        .w_full()
        .h(px(78.0))
        .pb(px(8.0))
        .child(
            div()
                .w_full()
                .h(px(70.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(theme.bg_surface)
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text_primary)
                                        .child(row.title),
                                )
                                .child(quality_badge(
                                    theme,
                                    fmt_label,
                                    fmt_label.contains("FLAC") || fmt_label.contains("24"),
                                )),
                        )
                        .child(right_actions),
                )
                .child(
                    div()
                        .h(px(4.0))
                        .w_full()
                        .rounded(px(2.0))
                        .bg(theme.bg_hover)
                        .overflow_hidden()
                        .child(
                            div()
                                .h(px(4.0))
                                .w(relative(frac.clamp(0.02, 1.0)))
                                .rounded(px(2.0))
                                .bg(if row.error.is_some() {
                                    theme.danger
                                } else {
                                    theme.accent
                                }),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(if row.error.is_some() {
                            theme.danger
                        } else {
                            theme.text_secondary
                        })
                        .child(format!(
                            "{}{}",
                            row.error.as_deref().unwrap_or(&row.status_label),
                            speed_str
                        )),
                ),
        )
        .into_any_element()
}

fn render_offline_tab(
    local_count: usize,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    if local_count == 0 {
        return div()
            .p(px(16.0))
            .rounded(px(10.0))
            .bg(theme.bg_surface)
            .text_size(px(13.0))
            .text_color(theme.text_muted)
            .child("No local .mp3 or .flac files found in your download folder yet.")
            .into_any_element();
    }

    let list_theme = *theme;
    let list_store = store.clone();

    uniform_list(
        "dl-local-list",
        local_count,
        cx.processor(move |_view, range: Range<usize>, _window, cx| {
            let paths: Vec<std::path::PathBuf> = {
                let s = list_store.read(cx);
                let end = range.end.min(s.model.local_files.len());
                if range.start < end {
                    s.model.local_files[range.start..end].to_vec()
                } else {
                    Vec::new()
                }
            };
            paths
                .into_iter()
                .enumerate()
                .map(|(off, path)| {
                    let i = range.start + off;
                    let filename = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    let parent = path
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let ext = path
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_uppercase())
                        .unwrap_or_else(|| "AUDIO".to_string());
                    let p_play = path.clone();
                    let p_rev = path.clone();
                    let s_play = list_store.clone();
                    let s_rev = list_store.clone();

                    div()
                        .id(SharedString::from(format!("local-file-{i}")))
                        .w_full()
                        .h(px(52.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .hover(|s| s.bg(list_theme.bg_hover))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let p = p_play.clone();
                                    s_play.update(cx, |s, cx| s.play_local_file(p, cx));
                                })
                                .child(quality_badge(&list_theme, &ext, ext == "FLAC"))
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
                                                .text_color(list_theme.text_primary)
                                                .child(filename),
                                        )
                                        .when(!parent.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.0))
                                                    .text_color(list_theme.text_muted)
                                                    .child(parent),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("local-rev-{i}")),
                                IconName::Folder,
                                28.0,
                                false,
                                &list_theme,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                s_rev.read(cx).platform.reveal_in_folder(&p_rev);
                            }),
                        )
                        .into_any_element()
                })
                .collect()
        }),
    )
    .h_full()
    .w_full()
    .into_any_element()
}

fn render_settings_tab(
    active_input: ActiveInput,
    settings: &crate::UiSettings,
    theme: &ThemeTokens,
    store: &Entity<AppStore>,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let qualities = [
        (DownloadQuality::Mp3_320, "MP3 320 kbps (Default)"),
        (DownloadQuality::Mp3_128, "MP3 128 kbps"),
        (DownloadQuality::Flac, "FLAC 16-bit"),
        (DownloadQuality::Flac24, "FLAC 24-bit Hi-Res"),
    ];

    let store_bf = store.clone();
    let store_isrc = store.clone();
    let store_cover = store.clone();
    let store_lrc = store.clone();

    div()
        .id("dl-settings-scroll")
        .w_full()
        .h_full()
        .overflow_y_scroll()
        .child(
            div()
                .p(px(18.0))
                .rounded(px(12.0))
                .bg(theme.bg_surface)
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.text_secondary)
                                .child("Download format & quality"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(8.0))
                                .children(qualities.into_iter().map(|(q, label)| {
                                    let active = settings.download_quality == q;
                                    let store_q = store.clone();
                                    pill_button(
                                        SharedString::from(format!("dl-q-{}", q.as_str())),
                                        label,
                                        active,
                                        theme,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        store_q.update(cx, |s, cx| s.set_download_quality(q, cx));
                                    })
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(10.0))
                        .child(toggle_pill(
                            "dl-toggle-bf",
                            "Bitrate fallback",
                            settings.bitrate_fallback,
                            theme,
                            move |cx| {
                                store_bf.update(cx, |s, cx| {
                                    s.model.settings.bitrate_fallback =
                                        !s.model.settings.bitrate_fallback;
                                    s.rebuild_downloader(cx);
                                    s.persist_settings();
                                    cx.notify();
                                });
                            },
                        ))
                        .child(toggle_pill(
                            "dl-toggle-isrc",
                            "ISRC fallback",
                            settings.isrc_fallback,
                            theme,
                            move |cx| {
                                store_isrc.update(cx, |s, cx| {
                                    s.model.settings.isrc_fallback =
                                        !s.model.settings.isrc_fallback;
                                    s.rebuild_downloader(cx);
                                    s.persist_settings();
                                    cx.notify();
                                });
                            },
                        ))
                        .child(toggle_pill(
                            "dl-toggle-cover",
                            "Save folder cover.jpg",
                            settings.save_folder_cover,
                            theme,
                            move |cx| {
                                store_cover.update(cx, |s, cx| {
                                    s.model.settings.save_folder_cover =
                                        !s.model.settings.save_folder_cover;
                                    s.rebuild_downloader(cx);
                                    s.persist_settings();
                                    cx.notify();
                                });
                            },
                        ))
                        .child(toggle_pill(
                            "dl-toggle-lrc",
                            "Save .lrc lyrics",
                            settings.save_lrc_lyrics,
                            theme,
                            move |cx| {
                                store_lrc.update(cx, |s, cx| {
                                    s.model.settings.save_lrc_lyrics =
                                        !s.model.settings.save_lrc_lyrics;
                                    s.rebuild_downloader(cx);
                                    s.persist_settings();
                                    cx.notify();
                                });
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child("Folder template"),
                                )
                                .child(
                                    div()
                                        .id("dl-folder-tpl-input")
                                        .px(px(12.0))
                                        .py(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(theme.bg_surface)
                                        .border_1()
                                        .border_color(
                                            if active_input == ActiveInput::FolderTemplate {
                                                theme.accent.into()
                                            } else {
                                                gpui::transparent_black()
                                            },
                                        )
                                        .cursor_text()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                view.set_active_input(
                                                    ActiveInput::FolderTemplate,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .when(
                                            active_input == ActiveInput::FolderTemplate
                                                && settings.folder_template.is_empty(),
                                            |d| {
                                                d.child(text_caret(
                                                    "caret-dl-folder",
                                                    theme,
                                                    settings.reduced_motion,
                                                ))
                                            },
                                        )
                                        .child(if settings.folder_template.is_empty() {
                                            "%albumartist%/%album%".to_string()
                                        } else {
                                            settings.folder_template.clone()
                                        })
                                        .when(
                                            active_input == ActiveInput::FolderTemplate
                                                && !settings.folder_template.is_empty(),
                                            |d| {
                                                d.child(text_caret(
                                                    "caret-dl-folder",
                                                    theme,
                                                    settings.reduced_motion,
                                                ))
                                            },
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child("Track template"),
                                )
                                .child(
                                    div()
                                        .id("dl-track-tpl-input")
                                        .px(px(12.0))
                                        .py(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(theme.bg_surface)
                                        .border_1()
                                        .border_color(
                                            if active_input == ActiveInput::TrackTemplate {
                                                theme.accent.into()
                                            } else {
                                                gpui::transparent_black()
                                            },
                                        )
                                        .cursor_text()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                view.set_active_input(
                                                    ActiveInput::TrackTemplate,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .when(
                                            active_input == ActiveInput::TrackTemplate
                                                && settings.track_template.is_empty(),
                                            |d| {
                                                d.child(text_caret(
                                                    "caret-dl-track",
                                                    theme,
                                                    settings.reduced_motion,
                                                ))
                                            },
                                        )
                                        .child(if settings.track_template.is_empty() {
                                            "%tracknumber% - %artist% - %title%".to_string()
                                        } else {
                                            settings.track_template.clone()
                                        })
                                        .when(
                                            active_input == ActiveInput::TrackTemplate
                                                && !settings.track_template.is_empty(),
                                            |d| {
                                                d.child(text_caret(
                                                    "caret-dl-track",
                                                    theme,
                                                    settings.reduced_motion,
                                                ))
                                            },
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(format!(
                            "Target directory: {}",
                            settings.download_dir.display()
                        )),
                ),
        )
        .into_any_element()
}

fn toggle_pill(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> impl IntoElement {
    let prefix = if enabled { "✓ " } else { "○ " };
    pill_button(id, format!("{prefix}{label}"), enabled, theme)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
}

trait ConditionalExt: Sized {
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl ConditionalExt for gpui::Div {}
impl ConditionalExt for gpui::Stateful<gpui::Div> {}
