//! Pure-Rust metadata tagging & merge-safe retagging via `lofty 0.26.0`.
//!
//! - **MP3 (`ID3v2.4` UTF-8 + optional `ID3v1`)**: `TIT2`, `TPE1`, `TPE2`, `TALB`,
//!   `TRCK`, `TPOS`, `TCON`, `TDRC`, `TSRC`, `TBPM`, `TPUB`, `TCOP`, `TLEN`,
//!   `TXXX:BARCODE`, `TXXX:RELEASETYPE`, `TXXX:MusicBrainz Album Type`,
//!   `TXXX:REPLAYGAIN_TRACK_GAIN`, `TXXX:EXPLICIT`, `TXXX:ITUNESADVISORY`,
//!   `USLT`, `SYLT`, and `APIC` front cover art.
//! - **FLAC (`Vorbis Comments` + `PICTURE`)**: Full Vorbis tag parity plus
//!   `PictureType::CoverFront`.
//! - **Atomic writes**: Every tag write operates on a sibling temp copy and
//!   atomically renames into place so tagging errors can never corrupt audio.
//! - **Merge-safe retagger (`refresh_tags_merge`)**: Overlays only selected
//!   non-empty fields onto existing `.mp3`/`.flac` files without clobbering
//!   existing artwork or unrelated frames.

use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::Seek;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lofty::TextEncoding;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v1::Id3v1Tag;
use lofty::id3::v2::{
    BinaryFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame, UnsynchronizedTextFrame,
};
use lofty::mpeg::MpegFile;
use lofty::ogg::OggPictureStorage;
use lofty::ogg::tag::VorbisComments;
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::tag::Accessor;
use serde::{Deserialize, Serialize};

use crate::error::{DeezerError, Result};
use crate::models::{LyricLine, Lyrics, Track, map_release_type, replay_gain_string};

static TAG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Controls which metadata features are written on freshly downloaded files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagOptions {
    pub artist_separator: String,
    pub write_id3v1: bool,
    pub save_synced_lyrics_tag: bool,
    pub save_unsynced_lyrics_tag: bool,
    pub write_replay_gain: bool,
    pub embed_cover_art: bool,
}

impl Default for TagOptions {
    fn default() -> Self {
        Self {
            artist_separator: ", ".to_string(),
            write_id3v1: false,
            save_synced_lyrics_tag: true,
            save_unsynced_lyrics_tag: true,
            write_replay_gain: true,
            embed_cover_art: true,
        }
    }
}

/// Selective field mask for merge-safe `RefreshTags` retagging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetagFields {
    pub title: bool,
    pub artist: bool,
    pub album: bool,
    pub album_artist: bool,
    pub track_number: bool,
    pub track_total: bool,
    pub disc_number: bool,
    pub disc_total: bool,
    pub isrc: bool,
    pub year: bool,
    pub date: bool,
    pub bpm: bool,
    pub genre: bool,
    pub track_length: bool,
    pub explicit_lyrics: bool,
    pub album_barcode: bool,
    pub album_label: bool,
    pub copyright: bool,
    pub release_type: bool,
    pub replay_gain: bool,
}

impl Default for RetagFields {
    fn default() -> Self {
        Self {
            title: true,
            artist: true,
            album: true,
            album_artist: true,
            track_number: true,
            track_total: true,
            disc_number: true,
            disc_total: true,
            isrc: true,
            year: true,
            date: true,
            bpm: true,
            genre: true,
            track_length: true,
            explicit_lyrics: true,
            album_barcode: true,
            album_label: true,
            copyright: true,
            release_type: true,
            replay_gain: true,
        }
    }
}

/// One individual metadata field change observed during merge-safe retagging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagChange {
    pub field: String,
    pub from: Option<String>,
    pub to: String,
}

/// Outcome of a merge-safe [`refresh_tags_merge`] operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetagResult {
    pub path: PathBuf,
    pub updated: bool,
    pub dry_run: bool,
    pub changes: Vec<TagChange>,
    pub unchanged: Vec<String>,
    pub unavailable: Vec<String>,
}

/// Tag a freshly downloaded MP3 or FLAC file atomically (via sibling temp copy).
pub fn tag_audio_file(
    path: &Path,
    is_flac: bool,
    track: &Track,
    cover_art: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
    opts: &TagOptions,
) -> Result<()> {
    atomic_tag_update(path, |tmp_path| {
        if is_flac {
            write_flac_tags(tmp_path, track, cover_art, lyrics, opts)
        } else {
            write_mp3_tags(tmp_path, track, cover_art, lyrics, opts)
        }
    })
}

/// Merge-safe retagger (`OverwriteMode::RefreshTags`): updates only selected,
/// non-empty fields on an existing `.mp3` or `.flac` file while preserving
/// existing embedded artwork and any unselected frames/comments.
pub fn refresh_tags_merge(
    path: &Path,
    track: &Track,
    fields: &RetagFields,
    artist_separator: &str,
    dry_run: bool,
) -> Result<RetagResult> {
    let is_flac = match detect_audio_format(path) {
        Some(f) => f,
        None => {
            return Err(DeezerError::Tagging(format!(
                "unsupported audio extension: {}",
                path.display()
            )));
        }
    };

    let (plan, unavailable) = build_merge_plan(track, fields, artist_separator);
    if plan.is_empty() {
        return Ok(RetagResult {
            path: path.to_path_buf(),
            updated: false,
            dry_run,
            changes: Vec::new(),
            unchanged: Vec::new(),
            unavailable,
        });
    }

    if dry_run {
        let (changes, unchanged) = if is_flac {
            apply_flac_merge_in_place(path, &plan, true)?
        } else {
            apply_mp3_merge_in_place(path, &plan, true)?
        };
        return Ok(RetagResult {
            path: path.to_path_buf(),
            updated: false,
            dry_run: true,
            changes,
            unchanged,
            unavailable,
        });
    }

    let mut result_changes = Vec::new();
    let mut result_unchanged = Vec::new();
    atomic_tag_update(path, |tmp_path| {
        let (changes, unchanged) = if is_flac {
            apply_flac_merge_in_place(tmp_path, &plan, false)?
        } else {
            apply_mp3_merge_in_place(tmp_path, &plan, false)?
        };
        result_changes = changes;
        result_unchanged = unchanged;
        Ok(())
    })?;

    Ok(RetagResult {
        path: path.to_path_buf(),
        updated: !result_changes.is_empty(),
        dry_run: false,
        changes: result_changes,
        unchanged: result_unchanged,
        unavailable,
    })
}

/// Read the ISRC tag from an existing `.mp3` or `.flac` file (for duplicate
/// skipping and standalone ISRC-based retagging).
pub fn read_isrc(path: &Path) -> Result<Option<String>> {
    let Some(is_flac) = detect_audio_format(path) else {
        return Ok(None);
    };
    let mut file = File::open(path)?;
    let parse_opts = ParseOptions::new().read_properties(false);

    if is_flac {
        let flac = FlacFile::read_from(&mut file, parse_opts)
            .map_err(|e| DeezerError::Tagging(format!("read flac: {e}")))?;
        Ok(flac
            .vorbis_comments()
            .and_then(|vc| vc.get("ISRC"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    } else {
        let mpeg = MpegFile::read_from(&mut file, parse_opts)
            .map_err(|e| DeezerError::Tagging(format!("read mp3: {e}")))?;
        let tsrc = FrameId::Valid(Cow::Borrowed("TSRC"));
        Ok(mpeg
            .id3v2()
            .and_then(|tag| tag.get_text(&tsrc))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }
}

/// Write `.lrc` and/or `.txt` lyrics sidecars next to `audio_path`.
pub fn write_lyrics_sidecars(
    audio_path: &Path,
    lyrics: &Lyrics,
    save_lrc: bool,
    save_txt: bool,
    prefer_synced: bool,
) -> Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    let stem = audio_path.with_extension("");

    if save_lrc && let Some(lrc) = lyrics.to_lrc() {
        let lrc_path = stem.with_extension("lrc");
        fs::write(&lrc_path, lrc)?;
        written.push(lrc_path);
        if prefer_synced && !save_txt {
            return Ok(written);
        }
    }

    if save_txt && !lyrics.plain.trim().is_empty() {
        let txt_path = stem.with_extension("txt");
        fs::write(&txt_path, &lyrics.plain)?;
        written.push(txt_path);
    }

    Ok(written)
}

/// Write a folder cover image (e.g. `cover.jpg`) if not already present.
pub fn write_cover_sidecar(dir: &Path, filename: &str, bytes: &[u8]) -> Result<PathBuf> {
    let clean_name = if filename.trim().is_empty() {
        "cover.jpg"
    } else {
        filename.trim()
    };
    let path = dir.join(clean_name);
    if !path.exists() && !bytes.is_empty() {
        fs::write(&path, bytes)?;
    }
    Ok(path)
}

/// Write a UTF-8 `.m3u8` playlist file referencing downloaded tracks.
pub fn write_m3u8_playlist(path: &Path, entries: &[PathBuf]) -> Result<()> {
    let base_dir = path.parent();
    let mut out = String::from("#EXTM3U\n");
    for entry in entries {
        let rel = base_dir
            .and_then(|b| entry.strip_prefix(b).ok())
            .unwrap_or(entry.as_path());
        out.push_str(&rel.to_string_lossy().replace('\\', "/"));
        out.push('\n');
    }
    fs::write(path, out)?;
    Ok(())
}

// -----------------------------------------------------------------------------
// Fresh MP3 & FLAC Writers
// -----------------------------------------------------------------------------

fn write_mp3_tags(
    path: &Path,
    track: &Track,
    cover_art: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
    opts: &TagOptions,
) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut mpeg = MpegFile::read_from(&mut file, ParseOptions::new().read_properties(false))
        .map_err(|e| DeezerError::Tagging(format!("open mp3: {e}")))?;

    let mut tag = Id3v2Tag::new();

    insert_text_frame(&mut tag, "TIT2", &track.name);

    let artists = track.contributors_line(&opts.artist_separator);
    insert_text_frame(&mut tag, "TPE1", &artists);

    let album_artist = track.effective_album_artist();
    insert_text_frame(&mut tag, "TPE2", album_artist);

    insert_text_frame(&mut tag, "TALB", &track.album_name);

    if track.track_number > 0 {
        let trck = if track.track_total > 0 {
            format!("{}/{}", track.track_number, track.track_total)
        } else {
            track.track_number.to_string()
        };
        insert_text_frame(&mut tag, "TRCK", &trck);
    }

    if track.disc_number > 0 {
        let tpos = if track.disc_total > 0 {
            format!("{}/{}", track.disc_number, track.disc_total)
        } else {
            track.disc_number.to_string()
        };
        insert_text_frame(&mut tag, "TPOS", &tpos);
    }

    if !track.genres.is_empty() {
        insert_text_frame(&mut tag, "TCON", &track.genres.join("; "));
    }

    let date_val = if !track.release_date.trim().is_empty() {
        track.release_date.trim().to_string()
    } else {
        track.effective_year()
    };
    insert_text_frame(&mut tag, "TDRC", &date_val);
    insert_text_frame(&mut tag, "TSRC", track.isrc.trim());

    if let Some(bpm) = track.bpm
        && bpm > 0.0
    {
        insert_text_frame(&mut tag, "TBPM", &format!("{}", bpm.round() as u64));
    }

    insert_text_frame(&mut tag, "TPUB", track.label.trim());
    insert_text_frame(&mut tag, "TCOP", track.copyright.trim());

    if track.duration_ms > 0 {
        insert_text_frame(&mut tag, "TLEN", &track.duration_ms.to_string());
    }

    if !track.upc.trim().is_empty() {
        tag.insert_user_text("BARCODE".to_string(), track.upc.trim().to_string());
    }

    if let Some(rt) = map_release_type(&track.record_type) {
        tag.insert_user_text("RELEASETYPE".to_string(), rt.to_string());
        tag.insert_user_text("MusicBrainz Album Type".to_string(), rt.to_string());
    }

    if opts.write_replay_gain
        && let Some(gain) = track.gain_db
    {
        let rg = replay_gain_string(gain);
        if !rg.is_empty() {
            tag.insert_user_text("REPLAYGAIN_TRACK_GAIN".to_string(), rg);
        }
    }

    let exp_val = if track.explicit { "1" } else { "0" };
    tag.insert_user_text("EXPLICIT".to_string(), exp_val.to_string());
    tag.insert_user_text("ITUNESADVISORY".to_string(), exp_val.to_string());

    if let Some(lyr) = lyrics {
        if opts.save_unsynced_lyrics_tag && !lyr.plain.trim().is_empty() {
            let uslt = UnsynchronizedTextFrame::new(
                TextEncoding::UTF8,
                *b"XXX",
                Cow::Borrowed(""),
                Cow::Owned(lyr.plain.clone()),
            );
            tag.insert(Frame::UnsynchronizedText(uslt));
        }
        if opts.save_synced_lyrics_tag && !lyr.synced.is_empty() {
            let sylt_bytes = encode_sylt_frame(&lyr.synced);
            let sylt = BinaryFrame::new(FrameId::Valid(Cow::Borrowed("SYLT")), sylt_bytes);
            tag.insert(Frame::Binary(sylt));
        }
    }

    if opts.embed_cover_art
        && let Some(art) = cover_art
        && !art.is_empty()
    {
        let pic = build_cover_picture(art);
        tag.insert_picture(pic);
    }

    mpeg.set_id3v2(tag);

    if opts.write_id3v1 {
        let mut v1 = Id3v1Tag::default();
        if !track.name.is_empty() {
            v1.set_title(track.name.clone());
        }
        if !artists.is_empty() {
            v1.set_artist(artists);
        }
        if !track.album_name.is_empty() {
            v1.set_album(track.album_name.clone());
        }
        if let Ok(year_u32) = track.effective_year().parse::<u32>() {
            v1.set_date(lofty::tag::items::Timestamp {
                year: year_u32 as u16,
                ..Default::default()
            });
        }
        if track.track_number > 0 {
            v1.set_track(track.track_number);
        }
        mpeg.set_id3v1(v1);
    }

    file.rewind()?;
    mpeg.save_to(&mut file, WriteOptions::default())
        .map_err(|e| DeezerError::Tagging(format!("save mp3 tags: {e}")))?;
    Ok(())
}

fn write_flac_tags(
    path: &Path,
    track: &Track,
    cover_art: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
    opts: &TagOptions,
) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut flac = FlacFile::read_from(&mut file, ParseOptions::new().read_properties(false))
        .map_err(|e| DeezerError::Tagging(format!("open flac: {e}")))?;

    let mut vc = VorbisComments::new();
    vc.set_vendor("deezrs".to_string());

    insert_vorbis(&mut vc, "TITLE", &track.name);

    let artists = track.contributors_line(&opts.artist_separator);
    insert_vorbis(&mut vc, "ARTIST", &artists);
    insert_vorbis(&mut vc, "ALBUMARTIST", track.effective_album_artist());
    insert_vorbis(&mut vc, "ALBUM", &track.album_name);

    if track.track_number > 0 {
        vc.insert("TRACKNUMBER".to_string(), track.track_number.to_string());
    }
    if track.track_total > 0 {
        vc.insert("TRACKTOTAL".to_string(), track.track_total.to_string());
    }
    if track.disc_number > 0 {
        vc.insert("DISCNUMBER".to_string(), track.disc_number.to_string());
    }
    if track.disc_total > 0 {
        vc.insert("DISCTOTAL".to_string(), track.disc_total.to_string());
    }

    for genre in &track.genres {
        let g = genre.trim();
        if !g.is_empty() {
            vc.push("GENRE".to_string(), g.to_string());
        }
    }

    let year = track.effective_year();
    let date_val = if !track.release_date.trim().is_empty() {
        track.release_date.trim().to_string()
    } else {
        year.clone()
    };
    insert_vorbis(&mut vc, "DATE", &date_val);
    insert_vorbis(&mut vc, "YEAR", &year);
    insert_vorbis(&mut vc, "ISRC", track.isrc.trim());

    if let Some(bpm) = track.bpm
        && bpm > 0.0
    {
        vc.insert("BPM".to_string(), format!("{}", bpm.round() as u64));
    }

    insert_vorbis(&mut vc, "LABEL", track.label.trim());
    insert_vorbis(&mut vc, "COPYRIGHT", track.copyright.trim());

    if track.duration_ms > 0 {
        vc.insert("LENGTH".to_string(), (track.duration_ms / 1000).to_string());
    }

    insert_vorbis(&mut vc, "BARCODE", track.upc.trim());

    if let Some(rt) = map_release_type(&track.record_type) {
        vc.insert("RELEASETYPE".to_string(), rt.to_string());
        vc.insert("MUSICBRAINZ_ALBUMTYPE".to_string(), rt.to_string());
    }

    if opts.write_replay_gain
        && let Some(gain) = track.gain_db
    {
        let rg = replay_gain_string(gain);
        if !rg.is_empty() {
            vc.insert("REPLAYGAIN_TRACK_GAIN".to_string(), rg);
        }
    }

    vc.insert(
        "EXPLICIT".to_string(),
        if track.explicit { "1" } else { "0" }.to_string(),
    );

    if let Some(lyr) = lyrics {
        if opts.save_synced_lyrics_tag
            && let Some(lrc) = lyr.to_lrc()
        {
            vc.insert("LYRICS".to_string(), lrc);
        } else if opts.save_unsynced_lyrics_tag && !lyr.plain.trim().is_empty() {
            vc.insert("LYRICS".to_string(), lyr.plain.clone());
        }
    }

    flac.set_vorbis_comments(vc);
    flac.remove_pictures();

    if opts.embed_cover_art
        && let Some(art) = cover_art
        && !art.is_empty()
    {
        let pic = build_cover_picture(art);
        let info = PictureInformation::from_picture(&pic).unwrap_or_default();
        flac.insert_picture(pic, Some(info))
            .map_err(|e| DeezerError::Tagging(format!("insert flac picture: {e}")))?;
    }

    file.rewind()?;
    flac.save_to(&mut file, WriteOptions::default())
        .map_err(|e| DeezerError::Tagging(format!("save flac tags: {e}")))?;
    Ok(())
}

// -----------------------------------------------------------------------------
// Merge-Safe Retagger Implementation
// -----------------------------------------------------------------------------

struct PlannedField {
    field: &'static str,
    value: String,
}

fn build_merge_plan(
    track: &Track,
    fields: &RetagFields,
    artist_separator: &str,
) -> (Vec<PlannedField>, Vec<String>) {
    let mut plan = Vec::new();
    let mut unavailable = Vec::new();

    let mut add = |enabled: bool, name: &'static str, val: String| {
        if !enabled {
            return;
        }
        if !val.trim().is_empty() {
            plan.push(PlannedField {
                field: name,
                value: val,
            });
        } else {
            unavailable.push(name.to_string());
        }
    };

    add(fields.title, "title", track.name.clone());
    add(
        fields.artist,
        "artist",
        track.contributors_line(artist_separator),
    );
    add(fields.album, "album", track.album_name.clone());
    add(
        fields.album_artist,
        "albumArtist",
        track.effective_album_artist().to_string(),
    );
    add(
        fields.track_number,
        "trackNumber",
        if track.track_number > 0 {
            track.track_number.to_string()
        } else {
            String::new()
        },
    );
    add(
        fields.track_total,
        "trackTotal",
        if track.track_total > 0 {
            track.track_total.to_string()
        } else {
            String::new()
        },
    );
    add(
        fields.disc_number,
        "discNumber",
        if track.disc_number > 0 {
            track.disc_number.to_string()
        } else {
            String::new()
        },
    );
    add(
        fields.disc_total,
        "discTotal",
        if track.disc_total > 0 {
            track.disc_total.to_string()
        } else {
            String::new()
        },
    );
    add(fields.isrc, "isrc", track.isrc.trim().to_string());
    add(fields.year, "year", track.effective_year());
    add(fields.date, "date", track.release_date.trim().to_string());
    add(
        fields.bpm,
        "bpm",
        track
            .bpm
            .filter(|&b| b > 0.0)
            .map(|b| format!("{}", b.round() as u64))
            .unwrap_or_default(),
    );
    add(fields.genre, "genre", track.genres.join("; "));
    add(
        fields.track_length,
        "trackLength",
        if track.duration_ms > 0 {
            (track.duration_ms / 1000).to_string()
        } else {
            String::new()
        },
    );
    add(
        fields.explicit_lyrics,
        "explicitLyrics",
        if track.explicit { "1" } else { "0" }.to_string(),
    );
    add(fields.album_barcode, "albumBarcode", track.upc.trim().to_string());
    add(fields.album_label, "albumLabel", track.label.trim().to_string());
    add(
        fields.copyright,
        "copyright",
        track.copyright.trim().to_string(),
    );
    add(
        fields.release_type,
        "releaseType",
        map_release_type(&track.record_type)
            .unwrap_or_default()
            .to_string(),
    );
    add(
        fields.replay_gain,
        "replayGain",
        track.replay_gain_string().unwrap_or_default(),
    );

    (plan, unavailable)
}

fn apply_mp3_merge_in_place(
    path: &Path,
    plan: &[PlannedField],
    dry_run: bool,
) -> Result<(Vec<TagChange>, Vec<String>)> {
    let mut file = OpenOptions::new().read(true).write(!dry_run).open(path)?;
    let mut mpeg = MpegFile::read_from(&mut file, ParseOptions::new().read_properties(false))
        .map_err(|e| DeezerError::Tagging(format!("open mp3 for merge: {e}")))?;

    let mut tag = mpeg.id3v2().cloned().unwrap_or_default();
    let mut changes = Vec::new();
    let mut unchanged = Vec::new();

    for item in plan {
        match item.field {
            "title" => merge_mp3_text(&mut tag, "TIT2", item, &mut changes, &mut unchanged),
            "artist" => merge_mp3_text(&mut tag, "TPE1", item, &mut changes, &mut unchanged),
            "album" => merge_mp3_text(&mut tag, "TALB", item, &mut changes, &mut unchanged),
            "albumArtist" => merge_mp3_text(&mut tag, "TPE2", item, &mut changes, &mut unchanged),
            "trackNumber" => {
                let fid = FrameId::Valid(Cow::Borrowed("TRCK"));
                let prev = tag.get_text(&fid).map(str::to_string);
                let combined = match prev.as_deref().and_then(|p| p.split_once('/')) {
                    Some((_, total)) if !total.is_empty() => format!("{}/{}", item.value, total),
                    _ => item.value.clone(),
                };
                if prev.as_deref() == Some(combined.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: combined.clone(),
                    });
                    insert_text_frame(&mut tag, "TRCK", &combined);
                }
            }
            "trackTotal" => {
                let fid = FrameId::Valid(Cow::Borrowed("TRCK"));
                let prev = tag.get_text(&fid).map(str::to_string);
                let cur_num = prev
                    .as_deref()
                    .map(|p| p.split('/').next().unwrap_or(""))
                    .unwrap_or("");
                let combined = if cur_num.is_empty() {
                    format!("/{}", item.value)
                } else {
                    format!("{cur_num}/{}", item.value)
                };
                if prev.as_deref() == Some(combined.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: combined.clone(),
                    });
                    insert_text_frame(&mut tag, "TRCK", &combined);
                }
            }
            "discNumber" => {
                let fid = FrameId::Valid(Cow::Borrowed("TPOS"));
                let prev = tag.get_text(&fid).map(str::to_string);
                let combined = match prev.as_deref().and_then(|p| p.split_once('/')) {
                    Some((_, total)) if !total.is_empty() => format!("{}/{}", item.value, total),
                    _ => item.value.clone(),
                };
                if prev.as_deref() == Some(combined.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: combined.clone(),
                    });
                    insert_text_frame(&mut tag, "TPOS", &combined);
                }
            }
            "discTotal" => {
                let fid = FrameId::Valid(Cow::Borrowed("TPOS"));
                let prev = tag.get_text(&fid).map(str::to_string);
                let cur_num = prev
                    .as_deref()
                    .map(|p| p.split('/').next().unwrap_or(""))
                    .unwrap_or("");
                let combined = if cur_num.is_empty() {
                    format!("/{}", item.value)
                } else {
                    format!("{cur_num}/{}", item.value)
                };
                if prev.as_deref() == Some(combined.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: combined.clone(),
                    });
                    insert_text_frame(&mut tag, "TPOS", &combined);
                }
            }
            "isrc" => merge_mp3_text(&mut tag, "TSRC", item, &mut changes, &mut unchanged),
            "year" | "date" => {
                let fid = FrameId::Valid(Cow::Borrowed("TDRC"));
                let prev = tag
                    .date()
                    .map(|ts| ts.to_string())
                    .or_else(|| tag.get_text(&fid).map(str::to_string));
                if prev.as_deref() == Some(item.value.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: item.value.clone(),
                    });
                    insert_text_frame(&mut tag, "TDRC", &item.value);
                }
            }
            "bpm" => merge_mp3_text(&mut tag, "TBPM", item, &mut changes, &mut unchanged),
            "genre" => merge_mp3_text(&mut tag, "TCON", item, &mut changes, &mut unchanged),
            "trackLength" => {
                let ms = item
                    .value
                    .parse::<u64>()
                    .map(|s| (s * 1000).to_string())
                    .unwrap_or_else(|_| item.value.clone());
                let fid = FrameId::Valid(Cow::Borrowed("TLEN"));
                let prev = tag.get_text(&fid).map(str::to_string);
                if prev.as_deref() == Some(ms.as_str()) {
                    unchanged.push(item.field.to_string());
                } else {
                    changes.push(TagChange {
                        field: item.field.to_string(),
                        from: prev,
                        to: ms.clone(),
                    });
                    insert_text_frame(&mut tag, "TLEN", &ms);
                }
            }
            "albumLabel" => merge_mp3_text(&mut tag, "TPUB", item, &mut changes, &mut unchanged),
            "copyright" => merge_mp3_text(&mut tag, "TCOP", item, &mut changes, &mut unchanged),
            "albumBarcode" => {
                merge_mp3_user_text(&mut tag, "BARCODE", item, &mut changes, &mut unchanged)
            }
            "explicitLyrics" => {
                merge_mp3_user_text(&mut tag, "EXPLICIT", item, &mut changes, &mut unchanged);
                tag.insert_user_text("ITUNESADVISORY".to_string(), item.value.clone());
            }
            "releaseType" => {
                merge_mp3_user_text(&mut tag, "RELEASETYPE", item, &mut changes, &mut unchanged);
                tag.insert_user_text("MusicBrainz Album Type".to_string(), item.value.clone());
            }
            "replayGain" => merge_mp3_user_text(
                &mut tag,
                "REPLAYGAIN_TRACK_GAIN",
                item,
                &mut changes,
                &mut unchanged,
            ),
            _ => {}
        }
    }

    if !dry_run && !changes.is_empty() {
        mpeg.set_id3v2(tag);
        file.rewind()?;
        mpeg.save_to(&mut file, WriteOptions::default())
            .map_err(|e| DeezerError::Tagging(format!("save merged mp3: {e}")))?;
    }

    Ok((changes, unchanged))
}

fn apply_flac_merge_in_place(
    path: &Path,
    plan: &[PlannedField],
    dry_run: bool,
) -> Result<(Vec<TagChange>, Vec<String>)> {
    let mut file = OpenOptions::new().read(true).write(!dry_run).open(path)?;
    let mut flac = FlacFile::read_from(&mut file, ParseOptions::new().read_properties(false))
        .map_err(|e| DeezerError::Tagging(format!("open flac for merge: {e}")))?;

    let mut vc = flac.vorbis_comments().cloned().unwrap_or_else(|| {
        let mut v = VorbisComments::new();
        v.set_vendor("deezrs".to_string());
        v
    });

    let mut changes = Vec::new();
    let mut unchanged = Vec::new();

    for item in plan {
        if item.field == "releaseType" {
            let prev = vc.get("RELEASETYPE").map(str::to_string);
            if prev.as_deref() == Some(item.value.as_str()) {
                unchanged.push(item.field.to_string());
            } else {
                changes.push(TagChange {
                    field: item.field.to_string(),
                    from: prev,
                    to: item.value.clone(),
                });
                vc.insert("RELEASETYPE".to_string(), item.value.clone());
                vc.insert("MUSICBRAINZ_ALBUMTYPE".to_string(), item.value.clone());
            }
            continue;
        }
        if item.field == "genre" {
            let existing: Vec<&str> = vc.get_all("GENRE").collect();
            let prev = if existing.is_empty() {
                None
            } else {
                Some(existing.join("; "))
            };
            if prev.as_deref() == Some(item.value.as_str()) {
                unchanged.push(item.field.to_string());
            } else {
                changes.push(TagChange {
                    field: item.field.to_string(),
                    from: prev,
                    to: item.value.clone(),
                });
                let _ = vc.remove("GENRE").count();
                for g in item.value.split("; ") {
                    if !g.trim().is_empty() {
                        vc.push("GENRE".to_string(), g.trim().to_string());
                    }
                }
            }
            continue;
        }

        let Some(key) = flac_field_key(item.field) else {
            continue;
        };
        let prev = vc.get(key).map(str::to_string);
        if prev.as_deref() == Some(item.value.as_str()) {
            unchanged.push(item.field.to_string());
        } else {
            changes.push(TagChange {
                field: item.field.to_string(),
                from: prev,
                to: item.value.clone(),
            });
            vc.insert(key.to_string(), item.value.clone());
        }
    }

    if !dry_run && !changes.is_empty() {
        // Notice: `flac.pictures()` is untouched, preserving existing embedded cover art!
        flac.set_vorbis_comments(vc);
        file.rewind()?;
        flac.save_to(&mut file, WriteOptions::default())
            .map_err(|e| DeezerError::Tagging(format!("save merged flac: {e}")))?;
    }

    Ok((changes, unchanged))
}

fn flac_field_key(field: &str) -> Option<&'static str> {
    match field {
        "title" => Some("TITLE"),
        "artist" => Some("ARTIST"),
        "album" => Some("ALBUM"),
        "albumArtist" => Some("ALBUMARTIST"),
        "trackNumber" => Some("TRACKNUMBER"),
        "trackTotal" => Some("TRACKTOTAL"),
        "discNumber" => Some("DISCNUMBER"),
        "discTotal" => Some("DISCTOTAL"),
        "isrc" => Some("ISRC"),
        "year" => Some("YEAR"),
        "date" => Some("DATE"),
        "bpm" => Some("BPM"),
        "trackLength" => Some("LENGTH"),
        "explicitLyrics" => Some("EXPLICIT"),
        "albumBarcode" => Some("BARCODE"),
        "albumLabel" => Some("LABEL"),
        "copyright" => Some("COPYRIGHT"),
        "replayGain" => Some("REPLAYGAIN_TRACK_GAIN"),
        _ => None,
    }
}

fn merge_mp3_text(
    tag: &mut Id3v2Tag,
    frame_id: &'static str,
    item: &PlannedField,
    changes: &mut Vec<TagChange>,
    unchanged: &mut Vec<String>,
) {
    let fid = FrameId::Valid(Cow::Borrowed(frame_id));
    let prev = tag.get_text(&fid).map(str::to_string);
    if prev.as_deref() == Some(item.value.as_str()) {
        unchanged.push(item.field.to_string());
    } else {
        changes.push(TagChange {
            field: item.field.to_string(),
            from: prev,
            to: item.value.clone(),
        });
        insert_text_frame(tag, frame_id, &item.value);
    }
}

fn merge_mp3_user_text(
    tag: &mut Id3v2Tag,
    description: &str,
    item: &PlannedField,
    changes: &mut Vec<TagChange>,
    unchanged: &mut Vec<String>,
) {
    let prev = tag.get_user_text(description).map(str::to_string);
    if prev.as_deref() == Some(item.value.as_str()) {
        unchanged.push(item.field.to_string());
    } else {
        changes.push(TagChange {
            field: item.field.to_string(),
            from: prev,
            to: item.value.clone(),
        });
        tag.insert_user_text(description.to_string(), item.value.clone());
    }
}

// -----------------------------------------------------------------------------
// Frame & Atomic File Helpers
// -----------------------------------------------------------------------------

fn insert_text_frame(tag: &mut Id3v2Tag, id: &'static str, value: &str) {
    if value.is_empty() {
        return;
    }
    let frame = TextInformationFrame::new(
        FrameId::Valid(Cow::Borrowed(id)),
        TextEncoding::UTF8,
        value.to_string(),
    );
    tag.insert(Frame::Text(frame));
}

fn insert_vorbis(vc: &mut VorbisComments, key: &str, value: &str) {
    if !value.is_empty() {
        vc.insert(key.to_string(), value.to_string());
    }
}

fn detect_mime(bytes: &[u8]) -> MimeType {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        MimeType::Png
    } else {
        MimeType::Jpeg
    }
}

fn build_cover_picture(bytes: &[u8]) -> Picture {
    Picture::unchecked(bytes.to_vec())
        .pic_type(PictureType::CoverFront)
        .mime_type(detect_mime(bytes))
        .description("Front cover")
        .build()
}

/// Encode ID3v2.4 `SYLT` frame body:
/// `[0x03 UTF-8][3-byte lang "XXX"][0x02 ms timestamp][0x01 lyrics][0x00 empty desc]`
/// followed by `<utf-8 line>\0<u32 BE timestamp_ms>` for each synced lyric line.
pub fn encode_sylt_frame(lines: &[LyricLine]) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines.len() * 32 + 8);
    out.push(0x03); // UTF-8
    out.extend_from_slice(b"XXX");
    out.push(0x02); // Timestamp format: milliseconds
    out.push(0x01); // Content type: lyrics
    out.push(0x00); // Empty content descriptor (UTF-8 NUL-terminated)

    for line in lines {
        out.extend_from_slice(line.text.as_bytes());
        out.push(0x00);
        let ms = line.time_ms.clamp(0, u32::MAX as i64) as u32;
        out.extend_from_slice(&ms.to_be_bytes());
    }
    out
}

/// Detect whether `path` is FLAC (`Some(true)`), MP3 (`Some(false)`), or unsupported (`None`).
fn detect_audio_format(path: &Path) -> Option<bool> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let trimmed = name.strip_suffix(".part").unwrap_or(&name);
    if trimmed.ends_with(".flac") {
        Some(true)
    } else if trimmed.ends_with(".mp3") {
        Some(false)
    } else {
        None
    }
}

/// Copy `target` to a sibling temp file, apply `mutate_fn`, and atomically rename
/// back onto `target` only on success.
fn atomic_tag_update<F>(target: &Path, mutate_fn: F) -> Result<()>
where
    F: FnOnce(&Path) -> Result<()>,
{
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let base = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audio".to_string());
    let pid = std::process::id();
    let seq = TAG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{base}.tag-{pid}-{seq}.tmp"));

    fs::copy(target, &tmp_path)?;
    match mutate_fn(&tmp_path) {
        Ok(()) => {
            if let Err(e) = fs::rename(&tmp_path, target) {
                let _ = fs::remove_file(&tmp_path);
                return Err(e.into());
            }
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}
