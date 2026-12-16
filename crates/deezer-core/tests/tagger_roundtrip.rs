//! MP3 (ID3v2.4) and FLAC (Vorbis Comments + PICTURE) pure-Rust lofty tagging
//! round-trip tests, including embedded cover art, ReplayGain, USLT/SYLT lyrics,
//! sidecars, and merge-safe `refresh_tags_merge` retagging.

use std::borrow::Cow;
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use deezer_core::models::{Artist, LyricLine, Lyrics, Track};
use deezer_core::tagger::{
    RetagFields, TagOptions, read_isrc, refresh_tags_merge, tag_audio_file, write_lyrics_sidecars,
};
use lofty::config::ParseOptions;
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, FrameId};
use lofty::mpeg::MpegFile;
use lofty::ogg::OggPictureStorage;
use lofty::picture::PictureType;
use lofty::tag::Accessor;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "deezrs_tagger_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Build a syntactically valid minimal MPEG-1 Layer III 320 kbps 44.1 kHz stereo MP3 buffer
/// (3 frames of 1044 bytes each) that `lofty::mpeg::MpegFile` parses and saves cleanly.
fn minimal_mp3_bytes() -> Vec<u8> {
    // Frame header: 0xFF 0xFB (sync + MPEG1 + Layer III + no CRC)
    //               0xE0 (bitrate index 14 = 320 kbps, sample rate index 0 = 44100 Hz, padding 0)
    //               0x00 (stereo)
    // Frame length = floor(144 * 320000 / 44100) = 1044 bytes.
    let frame_len = 1044usize;
    let mut out = Vec::with_capacity(frame_len * 3);
    for _ in 0..3 {
        let mut frame = vec![0u8; frame_len];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0xE0;
        frame[3] = 0x00;
        out.extend_from_slice(&frame);
    }
    out
}

/// Build a syntactically valid minimal FLAC buffer (`fLaC` magic + 34-byte STREAMINFO block).
fn minimal_flac_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 4 + 34 + 16);
    out.extend_from_slice(b"fLaC");
    // Metadata block header: last-metadata-block flag (0x80) | STREAMINFO type (0), length 34.
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    // 34-byte STREAMINFO:
    // min_block_size = 4096 (0x1000), max_block_size = 4096 (0x1000)
    // min_frame_size = 0, max_frame_size = 0
    // sample_rate = 44100 (20 bits), channels-1 = 1 (3 bits), bps-1 = 15 (5 bits), total_samples = 44100 (36 bits)
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&4096u16.to_be_bytes());
    si[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let sr: u64 = 44100;
    let ch_minus_1: u64 = 1; // stereo
    let bps_minus_1: u64 = 15; // 16-bit
    let total_samples: u64 = 44100;
    let packed: u64 = (sr << 44) | (ch_minus_1 << 41) | (bps_minus_1 << 36) | total_samples;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&si);
    // Minimal dummy audio bytes after metadata blocks.
    out.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x02, 0x00, 0x00, 0x00, 0x00]);
    out
}

/// Minimal valid 1x1 PNG image bytes (signature + IHDR + IDAT + IEND) for cover art embedding.
fn minimal_png_bytes() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R', // IHDR
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
        0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE,
        0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', // IDAT
        0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00,
        0x18, 0xDD, 0x8D, 0xB0,
        0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn sample_track() -> Track {
    Track {
        id: "3135556".into(),
        name: "Harder, Better, Faster, Stronger".into(),
        duration_ms: 224_000,
        artists: vec![Artist {
            id: "27".into(),
            name: "Daft Punk".into(),
            role: Some("Main".into()),
        }],
        contributors: vec![
            Artist {
                id: "27".into(),
                name: "Daft Punk".into(),
                role: Some("Main".into()),
            },
            Artist {
                id: "28".into(),
                name: "Thomas Bangalter".into(),
                role: Some("Featured".into()),
            },
        ],
        album_id: "302127".into(),
        album_name: "Discovery".into(),
        album_artist: "Daft Punk".into(),
        explicit: true,
        isrc: "GBDUW0000059".into(),
        bpm: Some(123.4),
        gain_db: Some(-8.4), // ReplayGain = -(-8.4 + 18.4) = -10.00 dB
        track_number: 4,
        track_total: 14,
        disc_number: 1,
        disc_total: 1,
        release_date: "2001-03-12".into(),
        year: "2001".into(),
        genres: vec!["Electronic".into(), "French House".into()],
        label: "Virgin Records".into(),
        upc: "724384960650".into(),
        copyright: "(P) 2001 Daft Life Ltd.".into(),
        record_type: "album".into(),
        ..Default::default()
    }
}

fn sample_lyrics() -> Lyrics {
    Lyrics {
        plain: "Work it\nMake it\nDo it\nMakes us".into(),
        synced: vec![
            LyricLine {
                time_ms: 12_340,
                text: "Work it".into(),
            },
            LyricLine {
                time_ms: 14_500,
                text: "Make it".into(),
            },
        ],
    }
}

#[test]
fn mp3_id3v24_tag_roundtrip_and_merge_safe_retag() {
    let dir = temp_dir("mp3");
    let mp3_path = dir.join("track.mp3");
    fs::write(&mp3_path, minimal_mp3_bytes()).unwrap();

    let track = sample_track();
    let art = minimal_png_bytes();
    let lyrics = sample_lyrics();

    tag_audio_file(
        &mp3_path,
        false,
        &track,
        Some(&art),
        Some(&lyrics),
        &TagOptions::default(),
    )
    .expect("tag mp3");

    // Re-read with lofty and verify every ID3v2.4 frame, ReplayGain, lyrics, and embedded art.
    let mut f = File::open(&mp3_path).unwrap();
    let mpeg = MpegFile::read_from(&mut f, ParseOptions::new().read_properties(false)).unwrap();
    let tag = mpeg.id3v2().expect("id3v2 tag present");

    let text = |id: &'static str| tag.get_text(&FrameId::Valid(Cow::Borrowed(id))).map(str::to_string);
    assert_eq!(text("TIT2").as_deref(), Some("Harder, Better, Faster, Stronger"));
    assert_eq!(text("TPE1").as_deref(), Some("Daft Punk, Thomas Bangalter"));
    assert_eq!(text("TPE2").as_deref(), Some("Daft Punk"));
    assert_eq!(text("TALB").as_deref(), Some("Discovery"));
    assert_eq!(text("TRCK").as_deref(), Some("4/14"));
    assert_eq!(text("TPOS").as_deref(), Some("1/1"));
    assert_eq!(text("TCON").as_deref(), Some("Electronic; French House"));
    assert_eq!(tag.date().map(|d| d.to_string()).as_deref(), Some("2001-03-12"));
    assert_eq!(text("TSRC").as_deref(), Some("GBDUW0000059"));
    assert_eq!(text("TBPM").as_deref(), Some("123"));
    assert_eq!(text("TPUB").as_deref(), Some("Virgin Records"));
    assert_eq!(text("TCOP").as_deref(), Some("(P) 2001 Daft Life Ltd."));
    assert_eq!(text("TLEN").as_deref(), Some("224000"));

    assert_eq!(tag.get_user_text("BARCODE"), Some("724384960650"));
    assert_eq!(tag.get_user_text("RELEASETYPE"), Some("Album"));
    assert_eq!(tag.get_user_text("MusicBrainz Album Type"), Some("Album"));
    assert_eq!(tag.get_user_text("REPLAYGAIN_TRACK_GAIN"), Some("-10.00 dB"));
    assert_eq!(tag.get_user_text("EXPLICIT"), Some("1"));
    assert_eq!(tag.get_user_text("ITUNESADVISORY"), Some("1"));

    // Verify USLT & SYLT lyrics.
    let uslt = tag.unsync_text().next().expect("USLT frame");
    assert_eq!(uslt.content, lyrics.plain);
    let sylt_id = FrameId::Valid(Cow::Borrowed("SYLT"));
    assert!(tag.get(&sylt_id).is_some(), "SYLT frame should be present");

    // Verify embedded APIC front cover bytes.
    let apic = tag
        .into_iter()
        .find_map(|frame| match frame {
            Frame::Picture(p) => Some(p),
            _ => None,
        })
        .expect("APIC frame present");
    assert_eq!(apic.picture.pic_type(), PictureType::CoverFront);
    assert_eq!(apic.picture.data(), art.as_slice());

    // Verify ISRC reader helper.
    assert_eq!(read_isrc(&mp3_path).unwrap().as_deref(), Some("GBDUW0000059"));

    // Sidecar .lrc / .txt export.
    let sidecars = write_lyrics_sidecars(&mp3_path, &lyrics, true, true, true).unwrap();
    assert_eq!(sidecars.len(), 2);
    let lrc_content = fs::read_to_string(dir.join("track.lrc")).unwrap();
    assert!(lrc_content.contains("[00:12.34] Work it"));

    // Merge-safe RefreshTags: change ONLY label + gain; verify cover art & title are preserved!
    let mut updated_track = track.clone();
    updated_track.label = "Daft Life / ADA".into();
    updated_track.gain_db = Some(-6.3); // -> -12.10 dB
    updated_track.name = "SHOULD NOT OVERWRITE".into();

    let only_label_and_rg = RetagFields {
        title: false,
        artist: false,
        album: false,
        album_artist: false,
        track_number: false,
        track_total: false,
        disc_number: false,
        disc_total: false,
        isrc: false,
        year: false,
        date: false,
        bpm: false,
        genre: false,
        track_length: false,
        explicit_lyrics: false,
        album_barcode: false,
        album_label: true,
        copyright: false,
        release_type: false,
        replay_gain: true,
    };

    // Dry run reports diff without mutating file.
    let preview = refresh_tags_merge(&mp3_path, &updated_track, &only_label_and_rg, ", ", true).unwrap();
    assert!(!preview.updated);
    assert_eq!(preview.changes.len(), 2);

    // Real merge writes only selected fields and keeps existing title & cover art.
    let applied = refresh_tags_merge(&mp3_path, &updated_track, &only_label_and_rg, ", ", false).unwrap();
    assert!(applied.updated);
    assert_eq!(applied.changes.len(), 2);

    let mut f2 = File::open(&mp3_path).unwrap();
    let mpeg2 = MpegFile::read_from(&mut f2, ParseOptions::new().read_properties(false)).unwrap();
    let tag2 = mpeg2.id3v2().unwrap();
    assert_eq!(
        tag2.get_text(&FrameId::Valid(Cow::Borrowed("TIT2"))),
        Some("Harder, Better, Faster, Stronger")
    );
    assert_eq!(
        tag2.get_text(&FrameId::Valid(Cow::Borrowed("TPUB"))),
        Some("Daft Life / ADA")
    );
    assert_eq!(tag2.get_user_text("REPLAYGAIN_TRACK_GAIN"), Some("-12.10 dB"));
    let still_has_cover = tag2
        .into_iter()
        .any(|frame| matches!(frame, Frame::Picture(p) if p.picture.data() == art.as_slice()));
    assert!(still_has_cover, "merge-safe retag must preserve embedded cover art");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flac_vorbis_and_picture_roundtrip_and_merge_safe_retag() {
    let dir = temp_dir("flac");
    let flac_path = dir.join("track.flac");
    fs::write(&flac_path, minimal_flac_bytes()).unwrap();

    let track = sample_track();
    let art = minimal_png_bytes();
    let lyrics = sample_lyrics();

    tag_audio_file(
        &flac_path,
        true,
        &track,
        Some(&art),
        Some(&lyrics),
        &TagOptions::default(),
    )
    .expect("tag flac");

    let mut f = File::open(&flac_path).unwrap();
    let flac = FlacFile::read_from(&mut f, ParseOptions::new().read_properties(false)).unwrap();
    let vc = flac.vorbis_comments().expect("vorbis comments present");

    assert_eq!(vc.get("TITLE"), Some("Harder, Better, Faster, Stronger"));
    assert_eq!(vc.get("ARTIST"), Some("Daft Punk, Thomas Bangalter"));
    assert_eq!(vc.get("ALBUMARTIST"), Some("Daft Punk"));
    assert_eq!(vc.get("ALBUM"), Some("Discovery"));
    assert_eq!(vc.get("TRACKNUMBER"), Some("4"));
    assert_eq!(vc.get("TRACKTOTAL"), Some("14"));
    assert_eq!(vc.get("DISCNUMBER"), Some("1"));
    assert_eq!(vc.get("DISCTOTAL"), Some("1"));
    assert_eq!(vc.get("DATE"), Some("2001-03-12"));
    assert_eq!(vc.get("YEAR"), Some("2001"));
    assert_eq!(vc.get("ISRC"), Some("GBDUW0000059"));
    assert_eq!(vc.get("BPM"), Some("123"));
    assert_eq!(vc.get("LABEL"), Some("Virgin Records"));
    assert_eq!(vc.get("COPYRIGHT"), Some("(P) 2001 Daft Life Ltd."));
    assert_eq!(vc.get("BARCODE"), Some("724384960650"));
    assert_eq!(vc.get("RELEASETYPE"), Some("Album"));
    assert_eq!(vc.get("MUSICBRAINZ_ALBUMTYPE"), Some("Album"));
    assert_eq!(vc.get("REPLAYGAIN_TRACK_GAIN"), Some("-10.00 dB"));
    assert_eq!(vc.get("EXPLICIT"), Some("1"));
    assert!(vc.get("LYRICS").unwrap().contains("[00:12.34] Work it"));

    let genres: Vec<&str> = vc.get_all("GENRE").collect();
    assert_eq!(genres, vec!["Electronic", "French House"]);

    // Verify embedded PICTURE block.
    assert_eq!(flac.pictures().len(), 1);
    assert_eq!(flac.pictures()[0].0.pic_type(), PictureType::CoverFront);
    assert_eq!(flac.pictures()[0].0.data(), art.as_slice());

    assert_eq!(read_isrc(&flac_path).unwrap().as_deref(), Some("GBDUW0000059"));

    // Merge-safe RefreshTags on FLAC preserves PICTURE block and unselected tags.
    let mut updated = track.clone();
    updated.label = "New Label".into();
    updated.name = "DO NOT CHANGE".into();
    let only_label = RetagFields {
        title: false,
        artist: false,
        album: false,
        album_artist: false,
        track_number: false,
        track_total: false,
        disc_number: false,
        disc_total: false,
        isrc: false,
        year: false,
        date: false,
        bpm: false,
        genre: false,
        track_length: false,
        explicit_lyrics: false,
        album_barcode: false,
        album_label: true,
        copyright: false,
        release_type: false,
        replay_gain: false,
    };

    let res = refresh_tags_merge(&flac_path, &updated, &only_label, ", ", false).unwrap();
    assert!(res.updated);
    assert_eq!(res.changes.len(), 1);

    let mut f2 = File::open(&flac_path).unwrap();
    let flac2 = FlacFile::read_from(&mut f2, ParseOptions::new().read_properties(false)).unwrap();
    assert_eq!(flac2.vorbis_comments().unwrap().get("LABEL"), Some("New Label"));
    assert_eq!(
        flac2.vorbis_comments().unwrap().get("TITLE"),
        Some("Harder, Better, Faster, Stronger")
    );
    assert_eq!(flac2.pictures().len(), 1);
    assert_eq!(flac2.pictures()[0].0.data(), art.as_slice());

    let _ = fs::remove_dir_all(&dir);
}
