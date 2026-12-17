//! Deezer Explore & Channel page fetcher/parser (`window.__DZR_APP_STATE__`).

use std::time::Duration;

use reqwest::header::{COOKIE, USER_AGENT};
use serde::Deserialize;
use serde_json::Value;

use crate::client::{DeezerClient, parse_gw_playlist, parse_gw_track, value_to_string};
use crate::error::{DeezerError, Result};
use crate::models::{Album, Artist, Podcast, cover_url_from_md5, picture_url_from_md5};

impl DeezerClient {
    fn web_origin(&self) -> String {
        if let Ok(parsed) = url::Url::parse(&self.endpoints().gw_url)
            && let Some(host) = parsed.host_str()
        {
            return match parsed.port() {
                Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                None => format!("{}://{host}", parsed.scheme()),
            };
        }
        "https://www.deezer.com".to_string()
    }

    /// Fetch Deezer's official Explore page (`/us/channels/explore/explore-tab`).
    pub async fn fetch_explore_page(&self) -> Result<crate::models::ExplorePage> {
        self.fetch_channel_page("/channels/explore/explore-tab")
            .await
    }

    /// Fetch any Deezer channel page (e.g. `/channels/charts`, `/channels/rap`)
    /// by extracting `window.__DZR_APP_STATE__` from the official web page.
    pub async fn fetch_channel_page(&self, target: &str) -> Result<crate::models::ExplorePage> {
        let raw = target.trim();
        if raw.is_empty()
            || !raw.starts_with('/')
            || raw.contains("://")
            || raw.contains("..")
            || raw.contains('@')
            || raw.contains('\\')
            || raw.bytes().any(|b| b.is_ascii_control())
        {
            return Err(DeezerError::InvalidInput(format!(
                "invalid channel target: {raw}"
            )));
        }
        let trimmed = raw.trim_start_matches('/');
        let path = if trimmed.starts_with("us/") || trimmed.starts_with("en/") {
            format!("/{trimmed}")
        } else {
            format!("/us/{trimmed}")
        };
        let url = format!("{}{path}", self.web_origin());
        // Disable cross-host redirects so ARL/session cookies are never forwarded off-origin.
        let web_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(DeezerError::from_reqwest)?;
        let mut req = web_http
            .get(&url)
            .header(USER_AGENT, "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36")
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
        let cookie = self.auth_cookie_header();
        if !cookie.is_empty() {
            req = req.header(COOKIE, cookie);
        }
        let resp = req.send().await.map_err(DeezerError::from_reqwest)?;
        let status = resp.status();
        let body = resp.text().await.map_err(DeezerError::from_reqwest)?;
        if !status.is_success() {
            return Err(DeezerError::GwApi {
                method: format!("channel({path})"),
                detail: format!("HTTP {status}"),
            });
        }
        parse_explore_html_or_json(&body).ok_or_else(|| DeezerError::GwApi {
            method: format!("channel({path})"),
            detail: "missing __DZR_APP_STATE__ in response".to_string(),
        })
    }
}

/// Parse either raw JSON (`__DZR_APP_STATE__`) or an HTML page embedding
/// `window.__DZR_APP_STATE__ = {...};</script>`.
pub fn parse_explore_html_or_json(body: &str) -> Option<crate::models::ExplorePage> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return Some(parse_explore_state(&val));
    }
    let marker = "window.__DZR_APP_STATE__";
    let start = body.find(marker)?;
    let after = &body[start + marker.len()..];
    let eq_pos = after.find('=')?;
    let json_start = after[eq_pos + 1..].trim_start();
    // Stream-deserialize the single JSON object directly from the prefix.
    let mut de = serde_json::Deserializer::from_str(json_start);
    let val = Value::deserialize(&mut de).ok()?;
    Some(parse_explore_state(&val))
}

fn parse_explore_state(state: &Value) -> crate::models::ExplorePage {
    use crate::models::{ExploreLayout, ExplorePage, ExploreSection};

    let title = value_to_string(state.get("title"));
    let sections = state
        .get("sections")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|sec| {
                    let layout_str = value_to_string(sec.get("layout"));
                    let layout = match layout_str.as_str() {
                        "large-card" => ExploreLayout::LargeCard,
                        "grid" => ExploreLayout::Grid,
                        _ => ExploreLayout::HorizontalGrid,
                    };
                    let title = sec
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    let id = value_to_string(sec.get("group_id"));
                    let items: Vec<crate::models::ExploreItem> = sec
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(parse_explore_item).collect())
                        .unwrap_or_default();
                    if items.is_empty() {
                        None
                    } else {
                        Some(ExploreSection {
                            id,
                            title,
                            layout,
                            items,
                        })
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    ExplorePage {
        title: if title.is_empty() {
            "Explore".to_string()
        } else {
            title
        },
        sections,
    }
}

fn extract_explore_picture(item: &Value, default_kind: &str, size: u32) -> String {
    let pics = item
        .get("pictures")
        .and_then(Value::as_array)
        .or_else(|| {
            item.get("data")
                .and_then(|d| d.get("pictures"))
                .and_then(Value::as_array)
        });
    if let Some(arr) = pics
        && let Some(first) = arr.first()
    {
        let md5 = value_to_string(first.get("md5"));
        let kind = value_to_string(first.get("type"));
        if !md5.is_empty() {
            return picture_url_from_md5(
                if kind.is_empty() { default_kind } else { &kind },
                &md5,
                size,
            );
        }
    }
    String::new()
}

fn parse_explore_item(item: &Value) -> Option<crate::models::ExploreItem> {
    use crate::models::{ExploreChannelTile, ExploreItem};

    let item_type = value_to_string(item.get("type"));
    let data = item.get("data").unwrap_or(item);
    let title = value_to_string(item.get("title"));
    let subtitle = value_to_string(item.get("subtitle"));

    match item_type.as_str() {
        "channel" => {
            let target = value_to_string(item.get("target"));
            if title.is_empty() || target.is_empty() {
                return None;
            }
            let t_low = target.to_ascii_lowercase();
            if t_low.starts_with("/story/")
                || t_low == "/channels/mydeezeryear"
                || t_low == "/channels/games"
                || t_low == "/concerts"
                || t_low.starts_with("/concerts/")
            {
                return None;
            }
            let bg = item
                .get("background_color")
                .or_else(|| data.get("background_color"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let artwork_url = extract_explore_picture(item, "misc", 250);
            Some(ExploreItem::Channel(ExploreChannelTile {
                id: value_to_string(item.get("id")),
                title,
                target,
                background_color: bg,
                artwork_url,
            }))
        }
        "playlist" => {
            let mut pl = parse_gw_playlist(data, "");
            if pl.id.is_empty() {
                pl.id = value_to_string(item.get("id"));
            }
            if pl.name.is_empty() {
                pl.name = title;
            }
            if pl.artwork_url.is_empty() {
                pl.artwork_url = extract_explore_picture(item, "playlist", 250);
            }
            if pl.id.is_empty() {
                return None;
            }
            Some(ExploreItem::Playlist {
                playlist: pl,
                subtitle,
            })
        }
        "album" => {
            let id = {
                let d = value_to_string(data.get("ALB_ID"));
                if d.is_empty() {
                    value_to_string(item.get("id"))
                } else {
                    d
                }
            };
            if id.is_empty() {
                return None;
            }
            let name = {
                let d = value_to_string(data.get("ALB_TITLE"));
                if d.is_empty() { title } else { d }
            };
            let artist_name = value_to_string(data.get("ART_NAME"));
            let artist_id = value_to_string(data.get("ART_ID"));
            let pic = value_to_string(data.get("ALB_PICTURE"));
            let artwork_url = if !pic.is_empty() {
                cover_url_from_md5(&pic, 250)
            } else {
                extract_explore_picture(item, "cover", 250)
            };
            let resolved_artist = if artist_name.is_empty() {
                subtitle.strip_prefix("by ").unwrap_or(&subtitle).to_string()
            } else {
                artist_name
            };
            Some(ExploreItem::Album {
                album: Album {
                    id,
                    name,
                    artists: if resolved_artist.is_empty() {
                        Vec::new()
                    } else {
                        vec![Artist {
                            id: artist_id,
                            name: resolved_artist,
                            ..Default::default()
                        }]
                    },
                    artwork_url,
                    release_date: value_to_string(data.get("PHYSICAL_RELEASE_DATE")),
                    ..Default::default()
                },
                subtitle,
            })
        }
        "show" => {
            let id = {
                let d = value_to_string(data.get("SHOW_ID"));
                if d.is_empty() {
                    value_to_string(item.get("id"))
                } else {
                    d
                }
            };
            if id.is_empty() {
                return None;
            }
            let name = {
                let d = value_to_string(data.get("SHOW_NAME"));
                if d.is_empty() { title } else { d }
            };
            let description = {
                let d = value_to_string(data.get("SHOW_DESCRIPTION"));
                if d.is_empty() { subtitle } else { d }
            };
            let md5 = value_to_string(data.get("SHOW_ART_MD5"));
            let artwork_url = if !md5.is_empty() {
                picture_url_from_md5("talk", &md5, 250)
            } else {
                extract_explore_picture(item, "talk", 250)
            };
            Some(ExploreItem::Podcast(Podcast {
                id,
                name,
                description,
                artwork_url,
                ..Default::default()
            }))
        }
        "song" => {
            let track = parse_gw_track(data);
            if track.id.is_empty() {
                None
            } else {
                Some(ExploreItem::Track(Box::new(track)))
            }
        }
        _ => None,
    }
}
