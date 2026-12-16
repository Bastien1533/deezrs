//! Deemix-style folder & filename template expansion with cross-platform
//! sanitization and UTF-8 char-boundary truncation.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::models::{MediaFormat, Track};

/// Options controlling folder & filename template rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateOptions {
    /// Optional nested folder template relative to the base download directory
    /// (e.g. `"%albumartist%/%album%"` or `""` for a flat directory).
    pub folder_template: String,
    /// Filename stem template (extension `.mp3`/`.flac` is appended automatically).
    pub track_template: String,
    /// Zero-pad width for `%tracknumber%` (default `2` -> `"01"`).
    pub pad_track_number: usize,
    /// Separator when joining multiple artists/contributors (default `", "`).
    pub artist_separator: String,
    /// Maximum UTF-8 byte length per path component (default `180`).
    pub max_component_bytes: usize,
    /// When true, appends ` [<track_id>]` after truncating the stem so duplicate
    /// track titles never collide on disk.
    pub append_track_id: bool,
}

impl Default for TemplateOptions {
    fn default() -> Self {
        Self {
            folder_template: "%albumartist%/%album%".to_string(),
            track_template: "%tracknumber% - %artist% - %title%".to_string(),
            pad_track_number: 2,
            artist_separator: ", ".to_string(),
            max_component_bytes: 180,
            append_track_id: false,
        }
    }
}

/// Truncate `s` to at most `max_bytes` UTF-8 bytes without ever splitting a
/// multi-byte Unicode scalar value.
pub fn truncate_utf8_safe(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &s[..end]
}

/// Sanitize a single filename or folder name component for macOS, Linux, and Windows.
///
/// - Replaces control chars (`< 0x20`) and `<>:"/\|?*` with `_`.
/// - Runs `sanitize_filename` to neutralize Windows reserved device names (`CON`, `NUL`, etc.).
/// - Trims leading/trailing whitespace and dots.
/// - Truncates safely on a UTF-8 char boundary to `max_bytes`.
pub fn sanitize_component(raw: &str, max_bytes: usize) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();

    let sanitized = sanitize_filename::sanitize_with_options(
        &mapped,
        sanitize_filename::Options {
            windows: true,
            truncate: false,
            replacement: "_",
        },
    );

    let trimmed = sanitized.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let fallback = if trimmed.is_empty() { "track" } else { trimmed };
    let truncated = truncate_utf8_safe(fallback, max_bytes)
        .trim_matches(|c: char| c.is_whitespace() || c == '.');
    if truncated.is_empty() {
        "track".to_string()
    } else {
        truncated.to_string()
    }
}

/// Expand supported `%token%` placeholders in `template` for a given `track` and `format`.
pub fn expand_tokens(
    template: &str,
    track: &Track,
    format: &MediaFormat,
    opts: &TemplateOptions,
) -> String {
    let artist = {
        let a = track.artist_line();
        if a.is_empty() {
            "Unknown Artist".to_string()
        } else {
            a
        }
    };
    let artists = {
        let a = track.contributors_line(&opts.artist_separator);
        if a.is_empty() {
            artist.clone()
        } else {
            a
        }
    };
    let album_artist = {
        let aa = track.effective_album_artist();
        if aa.is_empty() {
            artist.clone()
        } else {
            aa.to_string()
        }
    };
    let album = if track.album_name.trim().is_empty() {
        "Unknown Album".to_string()
    } else {
        track.album_name.trim().to_string()
    };
    let title = if track.name.trim().is_empty() {
        "Unknown Track".to_string()
    } else {
        track.name.trim().to_string()
    };
    let track_number = if track.track_number > 0 {
        let width = opts.pad_track_number.max(1);
        format!("{:0width$}", track.track_number)
    } else {
        String::new()
    };
    let disc_number = if track.disc_number > 0 {
        track.disc_number.to_string()
    } else {
        String::new()
    };
    let year = track.effective_year();
    let explicit = if track.explicit { "(Explicit)" } else { "" };

    let mut out = template.to_string();
    for (token, val) in [
        ("%albumartist%", album_artist.as_str()),
        ("%artists%", artists.as_str()),
        ("%artist%", artist.as_str()),
        ("%album%", album.as_str()),
        ("%title%", title.as_str()),
        ("%tracknumber%", track_number.as_str()),
        ("%discnumber%", disc_number.as_str()),
        ("%year%", year.as_str()),
        ("%isrc%", track.isrc.trim()),
        ("%id%", track.id.trim()),
        ("%bitrate%", format.bitrate_token()),
        ("%explicit%", explicit),
    ] {
        out = out.replace(token, val);
    }

    // Collapse empty leading separators (e.g. when `%tracknumber%` is unknown in `"%tracknumber% - %artist%"`).
    out = out.trim().to_string();
    while let Some(rest) = out.strip_prefix("- ") {
        out = rest.trim_start().to_string();
    }
    while let Some(rest) = out.strip_suffix(" -") {
        out = rest.trim_end().to_string();
    }
    out
}

/// Render the full target file path under `base_dir` for `track` and `format`.
///
/// Each folder segment is expanded and sanitized individually so template values
/// containing `/` or `..` can never escape `base_dir`.
pub fn render_track_path(
    base_dir: &Path,
    track: &Track,
    format: &MediaFormat,
    opts: &TemplateOptions,
) -> PathBuf {
    let mut dir = base_dir.to_path_buf();

    if !opts.folder_template.trim().is_empty() {
        for raw_seg in opts.folder_template.split(['/', '\\']) {
            let trimmed = raw_seg.trim();
            if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                continue;
            }
            let expanded = expand_tokens(trimmed, track, format, opts);
            let clean = sanitize_component(&expanded, opts.max_component_bytes);
            if !clean.is_empty() && clean != "." && clean != ".." {
                dir.push(clean);
            }
        }
    }

    let expanded_stem = expand_tokens(&opts.track_template, track, format, opts);
    let stem = if opts.append_track_id && !track.id.is_empty() {
        let suffix = format!(" [{}]", track.id);
        let room = opts.max_component_bytes.saturating_sub(suffix.len());
        let base = sanitize_component(&expanded_stem, room);
        sanitize_component(&format!("{base}{suffix}"), opts.max_component_bytes)
    } else {
        sanitize_component(&expanded_stem, opts.max_component_bytes)
    };

    dir.join(format!("{stem}.{}", format.extension()))
}
