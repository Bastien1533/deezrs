//! Unit tests for Blowfish BF_CBC_STRIPE crypto, PlayQueue, MediaCache, format chains, and templates.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use deezer_core::cache::{MediaCache, StreamMeta, encode_key, parse_file_name};
use deezer_core::crypto::{CHUNK_SIZE, StripeDecryptor, blowfish_key, decrypt_track, encrypt_track};
use deezer_core::models::{
    Artist, AudioQuality, DownloadQuality, FileSizes, MediaFormat, Track, build_format_chain,
    replay_gain_string, track_id_of, upgrade_artwork_url,
};
use deezer_core::queue::{PlayQueue, RepeatMode};
use deezer_core::templates::{
    TemplateOptions, render_track_path, sanitize_component, truncate_utf8_safe,
};
use rand::SeedableRng;
use rand::rngs::StdRng;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(label: &str) -> PathBuf {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "deezrs_test_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn make_track(id: &str, name: &str) -> Track {
    Track {
        id: id.to_string(),
        name: name.to_string(),
        duration_ms: 180_000,
        artists: vec![Artist {
            id: "1".to_string(),
            name: "Artist".to_string(),
            role: None,
        }],
        album_name: "Album".to_string(),
        ..Default::default()
    }
}

// =============================================================================
// 1. Blowfish BF_CBC_STRIPE Crypto Tests
// =============================================================================

#[test]
fn blowfish_key_derivation_matches_reference_algorithm() {
    // MD5("3135556") = "29a15fc70fb278009ab6988ce9a422e8"
    // Verify key[i] = md5_hex[i] ^ md5_hex[i+16] ^ b"g4el58wc0zvf9na1"[i]
    let md5_hex = b"29a15fc70fb278009ab6988ce9a422e8";
    let secret = b"g4el58wc0zvf9na1";
    let mut expected = [0u8; 16];
    for i in 0..16 {
        expected[i] = md5_hex[i] ^ md5_hex[i + 16] ^ secret[i];
    }
    assert_eq!(
        blowfish_key("3135556"),
        [108, 108, 102, 107, 57, 102, 44, 55, 101, 37, 117, 96, 60, 100, 52, 57]
    );
    assert_eq!(blowfish_key("3135556"), expected);
}

#[test]
fn stripe_encrypt_decrypt_multi_chunk_and_tail_passthrough() {
    let track_id = "3135556";
    // 7 full chunks (indices 0..=6) + 517-byte trailing tail.
    let total_len = CHUNK_SIZE * 7 + 517;
    let plaintext: Vec<u8> = (0..total_len).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();

    let ciphertext = encrypt_track(track_id, &plaintext).expect("encrypt");
    assert_eq!(ciphertext.len(), plaintext.len());

    // Chunks 0, 3, 6 MUST differ from plaintext (encrypted);
    // chunks 1, 2, 4, 5 and trailing 517-byte tail MUST match plaintext verbatim.
    for chunk_idx in 0..7 {
        let start = chunk_idx * CHUNK_SIZE;
        let end = start + CHUNK_SIZE;
        if chunk_idx % 3 == 0 {
            assert_ne!(
                &ciphertext[start..end],
                &plaintext[start..end],
                "chunk {chunk_idx} should be encrypted"
            );
        } else {
            assert_eq!(
                &ciphertext[start..end],
                &plaintext[start..end],
                "chunk {chunk_idx} should pass through verbatim"
            );
        }
    }
    let tail_start = CHUNK_SIZE * 7;
    assert_eq!(&ciphertext[tail_start..], &plaintext[tail_start..]);

    // Single-shot decrypt matches plaintext byte-for-byte.
    let decrypted = decrypt_track(track_id, &ciphertext).expect("decrypt");
    assert_eq!(decrypted, plaintext);

    // Arbitrary streaming piece sizes produce identical output.
    for step in [1usize, 7, 13, 509, 2048, 3333] {
        let mut dec = StripeDecryptor::new(track_id).unwrap();
        let mut out = Vec::with_capacity(ciphertext.len());
        for slice in ciphertext.chunks(step) {
            dec.feed(slice, &mut out);
        }
        assert_eq!(dec.consumed_bytes(), ciphertext.len() as u64);
        dec.finish(&mut out);
        assert_eq!(out, plaintext, "streaming step={step} mismatch");
    }
}

#[test]
fn stripe_decryptor_mid_stream_range_resume_parity() {
    let track_id = "99887766";
    let total_len = CHUNK_SIZE * 6 + 333;
    let plaintext: Vec<u8> = (0..total_len).map(|i| ((i * 73 + 5) & 0xff) as u8).collect();
    let ciphertext = encrypt_track(track_id, &plaintext).unwrap();

    // Test dropping & resuming at various boundaries:
    // inside encrypted chunk 0 (500), exact chunk boundary (2048),
    // inside passthrough chunk 1 (2048 + 777), inside encrypted chunk 3 (3*2048 + 19),
    // inside trailing tail (6*2048 + 100).
    for split_at in [500usize, CHUNK_SIZE, CHUNK_SIZE + 777, CHUNK_SIZE * 3 + 19, CHUNK_SIZE * 6 + 100] {
        let mut dec = StripeDecryptor::new(track_id).unwrap();
        let mut out = Vec::new();

        // First connection delivers bytes [0..split_at] then drops.
        dec.feed(&ciphertext[..split_at], &mut out);
        let resume_offset = dec.consumed_bytes() as usize;
        assert_eq!(resume_offset, split_at);

        // Resumed Range request delivers [resume_offset..].
        dec.feed(&ciphertext[resume_offset..], &mut out);
        assert_eq!(dec.consumed_bytes(), ciphertext.len() as u64);
        dec.finish(&mut out);

        assert_eq!(out, plaintext, "resume at split={split_at} failed");
    }
}

// =============================================================================
// 2. Quality Defaults & Format Chain Rules
// =============================================================================

#[test]
fn quality_defaults_to_mp3_320_and_format_chain_respects_hires_and_fallback() {
    assert_eq!(AudioQuality::default(), AudioQuality::Mp3_320);
    assert_eq!(DownloadQuality::default(), DownloadQuality::Mp3_320);
    assert_eq!(MediaFormat::default(), MediaFormat::Mp3_320);

    let hi_res_sizes = FileSizes {
        mp3_64: 100,
        mp3_128: 200,
        mp3_320: 500,
        flac: 1_000,
        flac_24: 2_500,
    };
    let cd_only_sizes = FileSizes {
        mp3_64: 100,
        mp3_128: 200,
        mp3_320: 500,
        flac: 1_000,
        flac_24: 0,
    };
    let mp3_128_only = FileSizes {
        mp3_128: 200,
        ..Default::default()
    };

    // Default MP3_320 with fallback enabled -> [MP3_320, MP3_128]
    let chain = build_format_chain(AudioQuality::Mp3_320, true, &cd_only_sizes, true, true, false)
        .unwrap();
    assert_eq!(chain, vec![MediaFormat::Mp3_320, MediaFormat::Mp3_128]);

    // Strict MP3_320 when track only has MP3_128 -> PreferredBitrateNotFound
    let err = build_format_chain(AudioQuality::Mp3_320, false, &mp3_128_only, true, true, false)
        .unwrap_err();
    assert!(err.is_preferred_bitrate_not_found());

    // FLAC on track with FILESIZE_FLAC_24 > 0 requests FLAC_24 first!
    let chain = build_format_chain(AudioQuality::Flac, true, &hi_res_sizes, true, true, false)
        .unwrap();
    assert_eq!(
        chain,
        vec![
            MediaFormat::Flac24,
            MediaFormat::Flac,
            MediaFormat::Mp3_320,
            MediaFormat::Mp3_128
        ]
    );

    // FLAC on CD-only track omits FLAC_24!
    let chain = build_format_chain(AudioQuality::Flac, true, &cd_only_sizes, true, true, false)
        .unwrap();
    assert_eq!(
        chain,
        vec![MediaFormat::Flac, MediaFormat::Mp3_320, MediaFormat::Mp3_128]
    );

    // Strict FLAC_24 on CD-only track -> PreferredBitrateNotFound
    let err = build_format_chain(AudioQuality::Flac24, false, &cd_only_sizes, true, true, false)
        .unwrap_err();
    assert!(err.is_preferred_bitrate_not_found());

    // Free account (can_hq=false, can_hifi=false) streaming only asks for MP3_128/64/MISC
    let chain = build_format_chain(AudioQuality::Flac, true, &hi_res_sizes, false, false, true)
        .unwrap();
    assert_eq!(
        chain,
        vec![MediaFormat::Mp3_128, MediaFormat::Mp3_64, MediaFormat::Mp3Misc]
    );

    // ReplayGain formula checks: -(gain + 18.4)
    assert_eq!(replay_gain_string(-8.4), "-10.00 dB");
    assert_eq!(replay_gain_string(-18.4), "0.00 dB");
    assert_eq!(replay_gain_string(-6.3), "-12.10 dB");

    // Track ID & artwork URL helpers
    assert_eq!(track_id_of("https://www.deezer.com/track/3135556?utm_source=x"), Some("3135556".into()));
    assert_eq!(track_id_of("deezer:track:12345"), Some("12345".into()));
    assert_eq!(track_id_of("not-a-track"), None);
    assert_eq!(
        upgrade_artwork_url("https://e-cdns-images.dzcdn.net/images/cover/abc/250x250-000000-80-0-0.jpg", 1000),
        "https://e-cdns-images.dzcdn.net/images/cover/abc/1000x1000-000000-80-0-0.jpg"
    );
}

// =============================================================================
// 3. PlayQueue State Machine Tests
// =============================================================================

#[test]
fn play_queue_navigation_repeat_shuffle_remove_and_move() {
    let mut q = PlayQueue::new();
    assert!(q.is_empty());
    assert!(q.current().is_none());

    let tracks: Vec<Track> = (1..=5)
        .map(|i| make_track(&i.to_string(), &format!("Track {i}")))
        .collect();
    q.replace_all(tracks, 1);
    assert_eq!(q.current().unwrap().id, "2");
    assert_eq!(q.peek_next().unwrap().id, "3");

    // add_next inserts right after current (index 2).
    q.add_next(make_track("99", "Up Next"));
    assert_eq!(q.peek_next().unwrap().id, "99");
    assert_eq!(q.next_track().unwrap().id, "99");
    assert_eq!(q.history().back().unwrap().id, "2");

    // RepeatMode::One repeats current on next_track, but skip_next advances.
    q.set_repeat(RepeatMode::One);
    assert_eq!(q.peek_next().unwrap().id, "99");
    assert_eq!(q.next_track().unwrap().id, "99");
    assert_eq!(q.skip_next().unwrap().id, "3");

    // RepeatMode::All wraps at ends.
    q.set_repeat(RepeatMode::All);
    q.jump(q.len() - 1);
    assert_eq!(q.current().unwrap().id, "5");
    assert_eq!(q.peek_next().unwrap().id, "1");
    assert_eq!(q.next_track().unwrap().id, "1");
    assert_eq!(q.prev_track().unwrap().id, "5");

    // Deterministic shuffle keeps current track at order index 0.
    let mut rng = StdRng::seed_from_u64(42);
    q.set_shuffle_with_rng(true, &mut rng);
    assert!(q.is_shuffled());
    assert_eq!(q.current_index(), Some(0));
    assert_eq!(q.current().unwrap().id, "5");

    // Disabling shuffle restores canonical order and preserves current track.
    q.set_shuffle_with_rng(false, &mut rng);
    assert!(!q.is_shuffled());
    assert_eq!(q.current().unwrap().id, "5");

    // Move & remove adjust cursor cleanly.
    q.jump(1); // id "2"
    assert_eq!(q.current().unwrap().id, "2");
    assert!(q.move_item(0, 3)); // moving item from before current to after current
    assert_eq!(q.current().unwrap().id, "2");
    assert_eq!(q.current_index(), Some(0));

    let removed = q.remove(0).unwrap();
    assert_eq!(removed.id, "2");
    assert!(q.current().is_some());
}

// =============================================================================
// 4. MediaCache LRU Eviction & Crash Recovery Tests
// =============================================================================

#[test]
fn media_cache_atomic_put_lru_eviction_and_replace_while_open() {
    let dir = temp_test_dir("cache_lru");
    let cache = MediaCache::open(&dir, 100).unwrap();

    // Uncommitted writer is invisible and cleaned up on drop.
    {
        let mut w = cache.put("1.MP3_320").unwrap();
        w.write_all(&[1u8; 40]).unwrap();
        // drop without commit
    }
    assert!(!cache.contains("1.MP3_320"));
    assert_eq!(cache.stats(), (0, 0));

    // Commit two 40-byte entries (total 80 <= 100).
    let mut w1 = cache.put("1.MP3_320").unwrap();
    w1.write_all(&[1u8; 40]).unwrap();
    w1.commit().unwrap();

    let mut w2 = cache.put("2.MP3_320").unwrap();
    w2.write_all(&[2u8; 40]).unwrap();
    w2.commit().unwrap();
    assert_eq!(cache.stats(), (2, 80));

    // Read "1.MP3_320" to bump its recency above "2.MP3_320".
    let (mut open_reader, sz) = cache.get("1.MP3_320").unwrap();
    assert_eq!(sz, 40);

    // Replace "1.MP3_320" while old reader is still open (unique filename scheme).
    let mut w1_new = cache.put("1.MP3_320").unwrap();
    w1_new.write_all(&[9u8; 45]).unwrap();
    w1_new.commit().unwrap();

    // Old reader still reads old bytes cleanly; new get reads new bytes.
    let mut old_buf = Vec::new();
    open_reader.read_to_end(&mut old_buf).unwrap();
    assert_eq!(old_buf, vec![1u8; 40]);
    assert_eq!(cache.get_bytes("1.MP3_320").unwrap(), vec![9u8; 45]);

    // Insert "3.MP3_320" (40 bytes) -> total 125 > 100 -> evicts LRU "2.MP3_320"!
    let mut w3 = cache.put("3.MP3_320").unwrap();
    w3.write_all(&[3u8; 40]).unwrap();
    w3.commit().unwrap();

    assert!(!cache.contains("2.MP3_320"), "LRU entry 2 should be evicted");
    assert!(cache.contains("1.MP3_320"));
    assert!(cache.contains("3.MP3_320"));
    assert_eq!(cache.stats(), (2, 85));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn media_cache_meta_persistence_and_crash_recovery() {
    let dir = temp_test_dir("cache_recover");
    {
        let cache = MediaCache::open(&dir, 1024).unwrap();
        let mut w = cache.put("42.MP3_320").unwrap();
        w.write_all(b"encrypted-payload-bytes").unwrap();
        w.commit().unwrap();
        cache
            .put_meta(
                "42.MP3_320",
                StreamMeta {
                    format: "MP3_320".to_string(),
                    encrypted: true,
                    gain_db: -7.5,
                    preview: false,
                    duration_ms: 210_000,
                },
            )
            .unwrap();
    }

    // Reopen cleanly from index.json -> body + meta preserved.
    {
        let cache = MediaCache::open(&dir, 1024).unwrap();
        assert_eq!(cache.get_bytes("42.MP3_320").unwrap(), b"encrypted-payload-bytes");
        let meta = cache.get_meta_for_track("42").unwrap();
        assert_eq!(meta.format, "MP3_320");
        assert!(meta.encrypted);
        assert_eq!(meta.duration_ms, 210_000);
    }

    // Simulate crash: corrupt index.json, drop a stale temp file and an older orphan
    // generation of the same key plus a random orphan file.
    fs::write(dir.join("index.json"), b"{not valid json").unwrap();
    fs::write(dir.join(".tmp-stale"), b"partial").unwrap();
    let older_orphan = dir.join(format!("{}-0", encode_key("42.MP3_320")));
    fs::write(&older_orphan, b"stale-old-gen").unwrap();
    let stray = dir.join("not-a-valid-cache-file");
    fs::write(&stray, b"stray").unwrap();

    let recovered = MediaCache::open(&dir, 1024).unwrap();
    assert_eq!(
        recovered.get_bytes("42.MP3_320").unwrap(),
        b"encrypted-payload-bytes"
    );
    assert!(!dir.join(".tmp-stale").exists());
    assert!(!older_orphan.exists());
    assert!(!stray.exists());
    assert_eq!(
        parse_file_name(&format!("{}-2a", encode_key("123.FLAC"))),
        Some(("123.FLAC".to_string(), 0x2a))
    );

    let _ = fs::remove_dir_all(&dir);
}

// =============================================================================
// 5. Filename Templates & Sanitization Tests
// =============================================================================

#[test]
fn templates_sanitize_illegal_chars_prevent_traversal_and_truncate_utf8() {
    let base = PathBuf::from("/tmp/music");
    let track = Track {
        id: "777".to_string(),
        name: "Hello: World? <Remix> / *Live*".to_string(),
        artists: vec![Artist {
            id: "1".into(),
            name: "../Evil/Artist".into(),
            role: None,
        }],
        album_artist: "../../RootEscape".into(),
        album_name: "CON".into(),
        track_number: 3,
        disc_number: 1,
        release_date: "2024-05-01".into(),
        isrc: "US1234567890".into(),
        explicit: true,
        ..Default::default()
    };

    let opts = TemplateOptions {
        folder_template: "%albumartist%/%album%".into(),
        track_template: "%tracknumber% - %artist% - %title% %explicit% [%bitrate%]".into(),
        pad_track_number: 2,
        artist_separator: ", ".into(),
        max_component_bytes: 180,
        append_track_id: true,
    };

    let rendered = render_track_path(&base, &track, &MediaFormat::Mp3_320, &opts);
    assert!(rendered.starts_with(&base), "path must stay inside base_dir: {rendered:?}");
    assert_eq!(rendered.extension().and_then(|e| e.to_str()), Some("mp3"));
    let file_name = rendered.file_name().unwrap().to_string_lossy();
    assert!(file_name.starts_with("03 - "));
    assert!(file_name.contains("(Explicit)"));
    assert!(file_name.contains("[320]"));
    assert!(file_name.contains("[777].mp3"));
    for bad in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
        assert!(!file_name.contains(bad), "filename should not contain {bad:?}");
    }

    // Multi-byte UTF-8 truncation must never split a char and must respect max_bytes.
    let jp = "日本語のとても長い曲タイトル🎵".repeat(20);
    let truncated = truncate_utf8_safe(&jp, 50);
    assert!(truncated.len() <= 50);
    assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());

    let sanitized_long = sanitize_component(&jp, 60);
    assert!(sanitized_long.len() <= 60);
    assert!(!sanitized_long.is_empty());
}

#[test]
fn picture_url_respects_kind_and_filters_empty_md5() {
    assert_eq!(
        deezer_core::picture_url_from_md5("playlist", "abc123", 250),
        "https://e-cdns-images.dzcdn.net/images/playlist/abc123/250x250-000000-80-0-0.jpg"
    );
    assert_eq!(
        deezer_core::cover_url_from_md5("deadbeef", 500),
        "https://e-cdns-images.dzcdn.net/images/cover/deadbeef/500x500-000000-80-0-0.jpg"
    );
    assert_eq!(
        deezer_core::picture_url_from_md5("playlist", "d41d8cd98f00b204e9800998ecf8427e", 250),
        ""
    );
    assert_eq!(deezer_core::picture_url_from_md5("playlist", "", 250), "");
}
