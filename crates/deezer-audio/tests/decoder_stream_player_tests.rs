//! Deterministic headless integration tests for:
//! - Progressive `StreamSource` concurrent read/seek (backward, forward, End)
//! - HTTP Range-resume + Blowfish `StripeDecryptor` + `MediaCache` hit/TeeWriter
//! - Symphonia decoding of real synthetic MP3, 16-bit FLAC, and 24-bit 96 kHz `FLAC_24` (+ `rubato`)
//! - `AudioPlayer` gapless handoff, `NullOutput` suspend/resume, SleepTimer EOT, and `DeviceLost`.

use std::f64::consts::PI;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use deezer_audio::decoder::{DecodeStatus, SymphoniaDecoder};
use deezer_audio::output::NullOutput;
use deezer_audio::player::{AudioEvent, AudioPlayer, PlaybackState};
use deezer_audio::stream_source::{
    GrowableStreamBuffer, MediaInput, ProgressiveStreamSource, build_stream_http_client,
    feed_stream_plan,
};
use deezer_core::cache::MediaCache;
use deezer_core::crypto::encrypt_track;
use deezer_core::downloader::CancellationToken;
use deezer_core::models::{FileSizes, MediaFormat, StreamPlan};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "deezrs_audio_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// =============================================================================
// Synthetic Spec-Compliant Audio Fixtures (Zero external files needed!)
// =============================================================================

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Encode a 100% spec-compliant stereo FLAC file (supports 16-bit 44.1 kHz and
/// 24-bit 96 kHz `FLAC_24`) using FLAC VERBATIM subframes.
fn build_valid_flac(
    sample_rate: u32,
    bits_per_sample: u8,
    left: &[i32],
    right: &[i32],
) -> Vec<u8> {
    assert_eq!(left.len(), right.len());
    assert!(bits_per_sample == 16 || bits_per_sample == 24);
    let total_samples = left.len() as u64;
    let block_size: usize = 512;

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // STREAMINFO block (type 0, last=1 -> 0x80, length 34).
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
    si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
    // min/max frame size = 0 (unknown)
    let packed: u64 = ((sample_rate as u64) << 44)
        | (1u64 << 41) // channels - 1 = 1 (stereo)
        | (((bits_per_sample - 1) as u64) << 36)
        | (total_samples & 0x000F_FFFF_FFFF);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    // MD5 left 0 (valid per FLAC spec = unset).
    out.extend_from_slice(&si);

    let sr_code: u8 = match sample_rate {
        44_100 => 0b1001,
        48_000 => 0b1010,
        96_000 => 0b1011,
        _ => panic!("unsupported test sample_rate {sample_rate}"),
    };
    let bps_code: u8 = match bits_per_sample {
        16 => 0b100,
        24 => 0b110,
        _ => unreachable!(),
    };

    let mut frame_num: u64 = 0;
    let mut pos = 0usize;
    while pos < left.len() {
        let cur_bs = (left.len() - pos).min(block_size);
        let mut frame = Vec::new();

        // Sync code 0xFFF8 (fixed blocksize strategy = 0).
        frame.push(0xFF);
        frame.push(0xF8);

        // Blocksize code: 0b0110 = 8-bit (bs-1) follows, or 0b0111 = 16-bit (bs-1) follows.
        let bs_code: u8 = if cur_bs == 512 { 0b1001 } else { 0b0111 };
        frame.push((bs_code << 4) | sr_code);

        // Channel assignment 0b0001 (independent stereo) | sample size code | reserved 0.
        frame.push((0b0001 << 4) | (bps_code << 1));

        // UTF-8 coded frame number (supports up to 127 frames easily; encode 1 or 2 bytes).
        if frame_num < 0x80 {
            frame.push(frame_num as u8);
        } else {
            frame.push(0xC0 | ((frame_num >> 6) as u8 & 0x1F));
            frame.push(0x80 | (frame_num as u8 & 0x3F));
        }

        if bs_code == 0b0111 {
            frame.extend_from_slice(&((cur_bs - 1) as u16).to_be_bytes());
        }

        let crc8 = flac_crc8(&frame);
        frame.push(crc8);

        // Two VERBATIM subframes: header byte 0b0_000001_0 = 0x02 (zero-bit=0, type=1 VERBATIM, wasted=0).
        for ch_samples in [&left[pos..pos + cur_bs], &right[pos..pos + cur_bs]] {
            frame.push(0x02);
            for &s in ch_samples {
                if bits_per_sample == 16 {
                    frame.extend_from_slice(&(s as i16).to_be_bytes());
                } else {
                    let b = s.to_be_bytes();
                    frame.extend_from_slice(&b[1..4]); // 24-bit big-endian two's complement
                }
            }
        }

        let crc16 = flac_crc16(&frame);
        frame.extend_from_slice(&crc16.to_be_bytes());
        out.extend_from_slice(&frame);

        pos += cur_bs;
        frame_num += 1;
    }

    out
}

/// Build a valid MPEG-1 Layer III 128 kbps 44.1 kHz stereo MP3 stream (`num_frames` frames).
/// Each frame is 417 bytes (0xFF 0xFB 0x90 0x00 header + zeroed side info/main_data -> valid silent MP3 frames).
fn build_valid_mp3(num_frames: usize) -> Vec<u8> {
    // Header: 0xFF 0xFB (sync + MPEG1 + Layer III + no CRC)
    //         0x90 (bitrate index 9 = 128 kbps, sample rate index 0 = 44100 Hz, padding 0)
    //         0x00 (stereo)
    // Frame size = floor(144 * 128000 / 44100) = 417 bytes.
    let frame_len = 417usize;
    let mut out = Vec::with_capacity(frame_len * num_frames);
    for _ in 0..num_frames {
        let mut frame = vec![0u8; frame_len];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame[3] = 0x00;
        out.extend_from_slice(&frame);
    }
    out
}

fn sine_i32(freq: f64, sr: u32, len: usize, scale: f64) -> Vec<i32> {
    (0..len)
        .map(|i| ((2.0 * PI * freq * (i as f64) / (sr as f64)).sin() * scale).round() as i32)
        .collect()
}

// =============================================================================
// 1. Progressive StreamSource Read / Seek Tests
// =============================================================================

#[test]
fn progressive_stream_source_concurrent_read_and_seek() {
    let payload: Vec<u8> = (0..12_000).map(|i| (i % 251) as u8).collect();
    let buf = Arc::new(GrowableStreamBuffer::new());
    buf.set_expected_len(payload.len() as u64);

    let prod_buf = buf.clone();
    let prod_data = payload.clone();
    let producer = thread::spawn(move || {
        for chunk in prod_data.chunks(1024) {
            prod_buf.append(chunk);
            thread::sleep(Duration::from_millis(3));
        }
        prod_buf.mark_eof();
    });

    let mut src = ProgressiveStreamSource::new(buf);

    // SeekFrom::End resolves immediately because expected_len is set.
    let end_pos = src.seek(SeekFrom::End(-16)).unwrap();
    assert_eq!(end_pos, (payload.len() - 16) as u64);

    // Forward read blocks until producer delivers the tail bytes!
    let mut tail = [0u8; 16];
    src.read_exact(&mut tail).unwrap();
    assert_eq!(&tail, &payload[payload.len() - 16..]);

    // Backward seek to start and read entire stream sequentially.
    assert_eq!(src.seek(SeekFrom::Start(0)).unwrap(), 0);
    let mut all = Vec::new();
    src.read_to_end(&mut all).unwrap();
    assert_eq!(all, payload);

    // Relative seek works cleanly.
    assert_eq!(src.seek(SeekFrom::Start(100)).unwrap(), 100);
    assert_eq!(src.seek(SeekFrom::Current(50)).unwrap(), 150);
    let mut probe = [0u8; 4];
    src.read_exact(&mut probe).unwrap();
    assert_eq!(&probe, &payload[150..154]);

    producer.join().unwrap();
}

// =============================================================================
// 2. HTTP Range Resume + StripeDecryptor + MediaCache Hit/TeeWriter Test
// =============================================================================

#[tokio::test]
async fn stream_feeder_range_resume_decrypt_and_media_cache_hit() {
    let track_id = "777001";
    let samples = sine_i32(440.0, 44_100, 2048, 16_000.0);
    let plain_flac = build_valid_flac(44_100, 16, &samples, &samples);
    let encrypted = encrypt_track(track_id, &plain_flac).unwrap();
    let enc_srv = encrypted.clone();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = req_count.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let data = enc_srv.clone();
            let counter = req_count_srv.clone();
            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&req_buf[..n]);
                let call = counter.fetch_add(1, Ordering::SeqCst);
                let total = data.len();
                if call == 0 {
                    // Drop TCP mid-body after 3000 bytes while declaring full Content-Length.
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"e1\"\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(&data[..3000]).await;
                } else {
                    assert!(head.contains("range: bytes=3000-") || head.contains("Range: bytes=3000-"));
                    let rest = &data[3000..];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 3000-{}/{total}\r\nETag: \"e1\"\r\nConnection: close\r\n\r\n",
                        rest.len(),
                        total - 1
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(rest).await;
                }
                let _ = sock.shutdown().await;
            });
        }
    });

    let cache_dir = temp_dir("feeder_cache");
    let cache = MediaCache::open(&cache_dir, 10 * 1024 * 1024).unwrap();
    let http = build_stream_http_client().unwrap();

    let plan = StreamPlan {
        cdn_url: format!("http://{addr}/stream.flac"),
        track_id: track_id.into(),
        requested_track_id: track_id.into(),
        format: MediaFormat::Flac,
        gain_db: -5.0,
        encrypted: true,
        preview: false,
        substituted: false,
        file_sizes: FileSizes::default(),
    };

    // Pass 1: Cache miss -> HTTP Range resume + Blowfish decrypt + TeeWriter commits to cache!
    let buf1 = Arc::new(GrowableStreamBuffer::new());
    feed_stream_plan(
        http.clone(),
        plan.clone(),
        100,
        buf1.clone(),
        Some(cache.clone()),
        CancellationToken::new(),
        None,
    )
    .await
    .expect("pass 1 feed ok");
    assert_eq!(req_count.load(Ordering::SeqCst), 2, "resumed once via Range");

    let mut out1 = Vec::new();
    ProgressiveStreamSource::new(buf1)
        .read_to_end(&mut out1)
        .unwrap();
    assert_eq!(out1, plain_flac);
    assert!(cache.contains(&plan.cache_key()));

    // Pass 2: Offline cache hit (empty CDN URL!) -> zero additional HTTP requests!
    let mut offline_plan = plan.clone();
    offline_plan.cdn_url.clear();
    let buf2 = Arc::new(GrowableStreamBuffer::new());
    feed_stream_plan(
        http,
        offline_plan,
        100,
        buf2.clone(),
        Some(cache),
        CancellationToken::new(),
        None,
    )
    .await
    .expect("pass 2 cache hit ok");
    assert_eq!(req_count.load(Ordering::SeqCst), 2, "no network traffic on cache hit");

    let mut out2 = Vec::new();
    ProgressiveStreamSource::new(buf2)
        .read_to_end(&mut out2)
        .unwrap();
    assert_eq!(out2, plain_flac);

    let _ = fs::remove_dir_all(&cache_dir);
}

// =============================================================================
// 3. Symphonia Decoding of MP3, 16-bit FLAC, and 24-bit 96 kHz FLAC_24 (+ rubato)
// =============================================================================

#[test]
fn symphonia_decodes_mp3_flac16_and_resamples_flac24_96khz() {
    // 1. MP3 (128 kbps 44.1 kHz, 12 frames = 12 * 1152 = 13,824 frames)
    let mp3_bytes = build_valid_mp3(12);
    let mut mp3_dec =
        SymphoniaDecoder::open(Box::new(MediaInput::from_bytes(mp3_bytes)), Some("mp3"), 44_100)
            .expect("open mp3");
    assert_eq!(mp3_dec.source_sample_rate(), 44_100);
    let mut mp3_pcm = Vec::new();
    let mut total_mp3_frames = 0usize;
    while let DecodeStatus::Frames(n) = mp3_dec.decode_next(&mut mp3_pcm).unwrap() {
        total_mp3_frames += n;
    }
    assert!(total_mp3_frames >= 10_000, "decoded {total_mp3_frames} MP3 frames");
    assert_eq!(mp3_pcm.len(), total_mp3_frames * 2);

    // 2. 16-bit 44.1 kHz FLAC (exact waveform + millisecond seek!)
    let n_samples = 4410; // 100 ms at 44.1 kHz
    let left_16 = sine_i32(440.0, 44_100, n_samples, 20_000.0);
    let right_16 = sine_i32(880.0, 44_100, n_samples, 10_000.0);
    let flac16_bytes = build_valid_flac(44_100, 16, &left_16, &right_16);
    let mut flac_dec = SymphoniaDecoder::open(
        Box::new(MediaInput::from_bytes(flac16_bytes)),
        Some("flac"),
        44_100,
    )
    .expect("open flac16");
    assert_eq!(flac_dec.source_sample_rate(), 44_100);
    assert_eq!(flac_dec.duration_ms(), Some(100));

    let mut pcm16 = Vec::new();
    let mut decoded16 = 0usize;
    while let DecodeStatus::Frames(n) = flac_dec.decode_next(&mut pcm16).unwrap() {
        decoded16 += n;
    }
    assert_eq!(decoded16, n_samples);
    // Spot-check normalized stereo values match input PCM closely.
    let expected_l = (left_16[100] as f32) / 32768.0;
    let expected_r = (right_16[100] as f32) / 32768.0;
    assert!((pcm16[100 * 2] - expected_l).abs() < 1e-4);
    assert!((pcm16[100 * 2 + 1] - expected_r).abs() < 1e-4);

    // Seek back to 50 ms and decode remaining ~50 ms!
    let seeked_ms = flac_dec.seek_ms(50).expect("seek flac16");
    assert!(seeked_ms <= 60);
    let mut after_seek = Vec::new();
    let mut rem_frames = 0usize;
    while let DecodeStatus::Frames(n) = flac_dec.decode_next(&mut after_seek).unwrap() {
        rem_frames += n;
    }
    assert!(rem_frames > 1000 && rem_frames < n_samples);

    // 3. 24-bit 96 kHz Hi-Res FLAC_24 resampled down to 44.1 kHz via rubato!
    let n_96k = 9_600; // 100 ms at 96 kHz
    let left_24 = sine_i32(1000.0, 96_000, n_96k, 4_000_000.0);
    let right_24 = sine_i32(1000.0, 96_000, n_96k, 4_000_000.0);
    let flac24_bytes = build_valid_flac(96_000, 24, &left_24, &right_24);
    let mut hires_dec = SymphoniaDecoder::open(
        Box::new(MediaInput::from_bytes(flac24_bytes)),
        Some("flac"),
        44_100,
    )
    .expect("open flac24");
    assert_eq!(hires_dec.source_sample_rate(), 96_000);
    assert_eq!(hires_dec.target_sample_rate(), 44_100);

    let mut pcm24 = Vec::new();
    let mut decoded24 = 0usize;
    while let DecodeStatus::Frames(n) = hires_dec.decode_next(&mut pcm24).unwrap() {
        decoded24 += n;
    }
    // 100 ms at 44.1 kHz ≈ 4410 frames (FFT block windowing tolerance ±15%).
    assert!(
        (3500..=5000).contains(&decoded24),
        "expected ~4410 resampled frames, got {decoded24}"
    );
    let peak = pcm24.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    assert!(peak > 0.3 && peak <= 1.0, "unexpected resampled peak {peak}");
}

// =============================================================================
// 4. AudioPlayer Gapless Handoff, Suspend, Local File & DeviceLost (NullOutput)
// =============================================================================

#[test]
fn player_gapless_handoff_suspend_and_device_lost_via_null_output() {
    let sr = 44_100;
    let out = Arc::new(NullOutput::new(sr));
    let player = AudioPlayer::with_output(out.clone(), None).expect("create player");
    let mut events = player.subscribe();

    player.set_volume(1.0);
    player.set_replay_gain(false);
    player.set_gapless(true);
    player.set_crossfade_ms(0);

    // Track A: 2048 frames of constant +0.5; Track B: 2048 frames of constant -0.5.
    let val_a = vec![16_384i32; 2048];
    let val_b = vec![-16_384i32; 2048];
    let flac_a = build_valid_flac(sr, 16, &val_a, &val_a);
    let flac_b = build_valid_flac(sr, 16, &val_b, &val_b);

    player
        .play_memory("track-a", flac_a, Some("flac"), 46, 0.0)
        .unwrap();
    player
        .preload_memory("track-b", flac_b, Some("flac"), 46, 0.0)
        .unwrap();

    // Wait briefly for both background decoder threads to fill their rings & reach EOF.
    let start = Instant::now();
    while player.state() != PlaybackState::Playing && start.elapsed() < Duration::from_secs(2) {
        player.tick_supervisor(Instant::now());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(player.state(), PlaybackState::Playing);
    // Give preload decoder a moment to populate its ring too.
    thread::sleep(Duration::from_millis(25));

    // Pump 1024 frames (first half of Track A, includes 529-frame anti-click fade-in).
    let block1 = out.pump_frames(1024);
    assert!(block1[900 * 2] > 0.4, "Track A should be positive after fade-in");

    // Suspend output (simulating mobile audio-focus loss) -> outputs silence without advancing track.
    player.suspend_output(true).unwrap();
    assert!(player.is_output_suspended());
    let silenced = out.pump_frames(256);
    assert!(silenced.iter().all(|&s| s == 0.0));
    player.suspend_output(false).unwrap();

    // Pump 2048 frames spanning the Track A -> Track B boundary (1024 frames A + 1024 frames B).
    let boundary = out.pump_frames(2048);
    // Frame 1023 is the very last frame of Track A (> +0.4); frame 1024 is the VERY FIRST frame of Track B (< -0.4) -> ZERO gap!
    assert!(
        boundary[1023 * 2] > 0.4,
        "last frame of Track A should be positive, got {}",
        boundary[1023 * 2]
    );
    assert!(
        boundary[1024 * 2] < -0.4,
        "first frame of Track B should be negative immediately (zero-frame gapless), got {}",
        boundary[1024 * 2]
    );

    // Tick supervisor -> should emit PreloadedTransitioned("track-b").
    player.tick_supervisor(Instant::now());
    assert_eq!(player.current_track_id().as_deref(), Some("track-b"));

    // Pump remaining 1024 frames of Track B + extra to trigger TrackDrained.
    let _tail = out.pump_frames(1200);
    player.tick_supervisor(Instant::now());
    assert_eq!(player.state(), PlaybackState::Stopped);

    let mut saw_preloaded = false;
    let mut saw_finished = false;
    while let Ok(ev) = events.try_recv() {
        match ev {
            AudioEvent::PreloadedTransitioned { track_id } if track_id == "track-b" => {
                saw_preloaded = true;
            }
            AudioEvent::TrackFinished { track_id } if track_id == "track-b" => {
                saw_finished = true;
            }
            _ => {}
        }
    }
    assert!(saw_preloaded, "expected PreloadedTransitioned(track-b)");
    assert!(saw_finished, "expected TrackFinished(track-b)");

    // Simulate DeviceLost -> emits DeviceLost and sets state to Errored.
    out.simulate_device_lost("USB DAC unplugged");
    assert_eq!(player.state(), PlaybackState::Errored);
    assert_eq!(player.last_error().as_deref(), Some("USB DAC unplugged"));
    let mut saw_lost = false;
    while let Ok(ev) = events.try_recv() {
        if matches!(ev, AudioEvent::DeviceLost(ref m) if m == "USB DAC unplugged") {
            saw_lost = true;
        }
    }
    assert!(saw_lost, "expected AudioEvent::DeviceLost");

    // Verify local-file playback path works directly on disk (.flac).
    let dir = temp_dir("local_file");
    let flac_path = dir.join("offline.flac");
    fs::write(&flac_path, build_valid_flac(sr, 16, &val_a, &val_a)).unwrap();
    player
        .play_local_file("local-1", &flac_path, 46, 0.0)
        .expect("play local file");
    let t0 = Instant::now();
    while player.state() != PlaybackState::Playing && t0.elapsed() < Duration::from_secs(2) {
        player.tick_supervisor(Instant::now());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(player.state(), PlaybackState::Playing);
    let local_pcm = out.pump_frames(1024);
    assert!(local_pcm[900 * 2] > 0.4);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn player_created_outside_tokio_starts_supervisor_on_play_inside_tokio() {
    let sr = 44_100;
    let out = Arc::new(NullOutput::new(sr));
    // Construct AudioPlayer BEFORE any Tokio runtime context is entered.
    let player = AudioPlayer::with_output(out.clone(), None).expect("player outside tokio");
    let pcm_a: Vec<i32> = vec![12_000; 4096];
    let flac = build_valid_flac(sr, 16, &pcm_a, &pcm_a);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        player
            .play_memory("sup-late", flac, Some("flac"), 93, 0.0)
            .expect("play inside tokio");

        let deadline = Instant::now() + Duration::from_secs(2);
        while player.state() != PlaybackState::Playing && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            player.state(),
            PlaybackState::Playing,
            "supervisor must auto-start on play even if AudioPlayer was created outside Tokio"
        );
    });
    let rendered = out.pump_frames(1024);
    assert!(rendered.iter().any(|&s| s.abs() > 0.1));
}

#[test]
fn cached_decrypting_source_reads_and_seeks_lazily_and_abort_frees_ram() {
    use std::io::{Read, Seek, SeekFrom};

    let buf = GrowableStreamBuffer::with_capacity(128 * 1024);
    buf.append(&[42u8; 64 * 1024]);
    assert!(buf.capacity() >= 64 * 1024);
    buf.abort();
    assert_eq!(buf.len(), 0);
    assert_eq!(buf.capacity(), 0);

    // Build an arbitrary 15,000-byte multi-stripe Blowfish ciphertext file (7 full chunks + tail).
    let plain: Vec<u8> = (0..15_000).map(|i| ((i * 37) % 251) as u8).collect();
    let track_id = "998877";
    let cipher = encrypt_track(track_id, &plain).unwrap();

    let dir = temp_dir("cached_src");
    let path = dir.join("track.enc");
    fs::write(&path, &cipher).unwrap();

    let file = fs::File::open(&path).unwrap();
    let mut src =
        deezer_audio::stream_source::CachedDecryptingSource::new(file, cipher.len() as u64, track_id, true)
            .unwrap();

    // Random-stride sequential read across multiple stripe boundaries.
    let mut read_back = Vec::new();
    let mut tmp = [0u8; 777];
    loop {
        let n = src.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        read_back.extend_from_slice(&tmp[..n]);
    }
    assert_eq!(read_back, plain);

    // Backward + middle-of-stripe seeks match exact plaintext bytes.
    src.seek(SeekFrom::Start(4096 + 123)).unwrap();
    let mut slice = [0u8; 3000];
    let mut filled = 0;
    while filled < slice.len() {
        let n = src.read(&mut slice[filled..]).unwrap();
        assert!(n > 0);
        filled += n;
    }
    assert_eq!(&slice[..], &plain[4096 + 123..4096 + 123 + 3000]);

    let _ = src.seek(SeekFrom::End(-500)).unwrap();
    let mut tail = [0u8; 500];
    src.read_exact(&mut tail).unwrap();
    assert_eq!(&tail[..], &plain[plain.len() - 500..]);

    let _ = fs::remove_dir_all(&dir);
}
