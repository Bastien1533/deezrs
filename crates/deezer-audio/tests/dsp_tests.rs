//! Deterministic headless unit tests for `deezer-audio::dsp`:
//! RBJ biquad EQ frequency/gain response, NaN/clipping safety, mono downmix,
//! anti-click fade ramps, ReplayGain scaling, crossfade mixing, and sleep timer.

use std::f64::consts::PI;
use std::time::{Duration, Instant};

use deezer_audio::dsp::{
    AntiClickRamp, EQ_BANDS, EQ_FREQS, EqConfig, EqPreset, EqProcessor, SLEEP_FADE_DURATION,
    SleepTick, SleepTimer, anti_click_frames, mix_crossfade_in_place, replay_gain_factor,
    volume_taper,
};

fn generate_stereo_sine(freq_hz: f64, sample_rate: u32, frames: usize, amp: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = ((2.0 * PI * freq_hz * (i as f64) / (sample_rate as f64)).sin() as f32) * amp;
        out.push(s);
        out.push(s);
    }
    out
}

fn rms_left(stereo: &[f32], skip_frames: usize) -> f64 {
    let slice = &stereo[skip_frames * 2..];
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for frame in slice.as_chunks::<2>().0 {
        let s = frame[0] as f64;
        sum += s * s;
        count += 1;
    }
    (sum / (count.max(1) as f64)).sqrt()
}

#[test]
fn rbj_biquad_eq_frequency_gain_response_and_no_nan_or_clipping() {
    let sr = 44_100;
    let frames = 8_192;
    let settle = 2_048;

    // 1. Boost band 5 (1000 Hz) by +6 dB: 1000 Hz sine should gain ~+6 dB, 125 Hz should stay ~0 dB.
    let mut gains = [0.0; EQ_BANDS];
    gains[5] = 6.0; // 1000 Hz
    let cfg = EqConfig::new(true, false, 0.0, gains, EqPreset::Custom, sr);
    let mut eq = EqProcessor::new(cfg);

    let input_1k = generate_stereo_sine(1000.0, sr, frames, 0.25);
    let mut processed_1k = input_1k.clone();
    eq.process_interleaved(&mut processed_1k);

    let gain_db_1k = 20.0 * (rms_left(&processed_1k, settle) / rms_left(&input_1k, settle)).log10();
    assert!(
        (gain_db_1k - 6.0).abs() < 0.35,
        "expected ~+6.0 dB at 1000 Hz, got {gain_db_1k:.3} dB"
    );

    eq.reset_state();
    let input_125 = generate_stereo_sine(125.0, sr, frames, 0.25);
    let mut processed_125 = input_125.clone();
    eq.process_interleaved(&mut processed_125);
    let gain_db_125 =
        20.0 * (rms_left(&processed_125, settle) / rms_left(&input_125, settle)).log10();
    assert!(
        gain_db_125.abs() < 0.35,
        "expected ~0.0 dB far off-band at 125 Hz, got {gain_db_125:.3} dB"
    );

    // 2. Cut band 1 (63 Hz) by -6 dB: 63 Hz sine should attenuate ~-6 dB.
    let mut cut_gains = [0.0; EQ_BANDS];
    cut_gains[1] = -6.0;
    let mut eq_cut = EqProcessor::new(EqConfig::new(
        true,
        false,
        0.0,
        cut_gains,
        EqPreset::Custom,
        sr,
    ));
    let input_63 = generate_stereo_sine(63.0, sr, 16_384, 0.4);
    let mut processed_63 = input_63.clone();
    eq_cut.process_interleaved(&mut processed_63);
    let gain_db_63 =
        20.0 * (rms_left(&processed_63, 6_000) / rms_left(&input_63, 6_000)).log10();
    assert!(
        (gain_db_63 + 6.0).abs() < 0.5,
        "expected ~-6.0 dB at 63 Hz, got {gain_db_63:.3} dB"
    );

    // 3. All 10 presets + extreme +12 dB + NaN/Inf inputs never produce NaN or exceed [-1, 1].
    assert_eq!(EqPreset::ALL_NAMES.len(), 10);
    assert_eq!(EQ_FREQS.len(), EQ_BANDS);
    for name in EqPreset::ALL_NAMES {
        let preset = EqPreset::parse(name).expect("known preset");
        let mut p = EqProcessor::new(EqConfig::new(
            true,
            false,
            0.0,
            preset.gains_db(),
            preset,
            sr,
        ));
        let mut buf = generate_stereo_sine(440.0, sr, 2048, 0.95);
        p.process_interleaved(&mut buf);
        for &s in &buf {
            assert!(s.is_finite() && (-1.0..=1.0).contains(&s));
        }
    }

    let mut extreme = EqProcessor::new(EqConfig::new(
        true,
        false,
        12.0,
        [12.0; EQ_BANDS],
        EqPreset::Custom,
        sr,
    ));
    let mut hot = vec![0.99_f32; 2048];
    hot[10] = f32::NAN;
    hot[11] = f32::INFINITY;
    extreme.process_interleaved(&mut hot);
    for &s in &hot {
        assert!(s.is_finite(), "output must never contain NaN/Inf");
        assert!((-1.0..=1.0).contains(&s), "output sample {s} out of [-1, 1]");
    }
}

#[test]
fn mono_downmix_works_independently_of_eq() {
    let cfg = EqConfig::new(false, true, 0.0, [0.0; EQ_BANDS], EqPreset::Flat, 44_100);
    let mut eq = EqProcessor::new(cfg);

    let mut stereo = vec![1.0_f32, -0.2, -0.6, 0.2, 0.8, 0.8];
    eq.process_interleaved(&mut stereo);

    assert!((stereo[0] - 0.4).abs() < 1e-6);
    assert!((stereo[1] - 0.4).abs() < 1e-6);
    assert!((stereo[2] - (-0.2)).abs() < 1e-6);
    assert!((stereo[3] - (-0.2)).abs() < 1e-6);
    assert!((stereo[4] - 0.8).abs() < 1e-6);
    assert!((stereo[5] - 0.8).abs() < 1e-6);
}

#[test]
fn anti_click_fade_in_and_fade_out_ramps_are_smooth_and_monotonic() {
    let sr = 44_100;
    let total = anti_click_frames(sr);
    assert_eq!(total, 529);

    let mut ramp = AntiClickRamp::new(sr);
    ramp.trigger_fade_in();

    let mut buf = vec![1.0_f32; (total + 64) * 2];
    ramp.process_interleaved(&mut buf);

    // Starts at 0.0, rises monotonically with small per-frame steps, hits 1.0 after ramp.
    assert_eq!(buf[0], 0.0);
    let max_step = (1.0 / total as f32) + 1e-5;
    for i in 1..total {
        let prev = buf[(i - 1) * 2];
        let cur = buf[i * 2];
        assert!(cur >= prev, "fade-in not monotonic at frame {i}");
        assert!(
            (cur - prev) <= max_step,
            "fade-in step too large at frame {i}: {}",
            cur - prev
        );
    }
    assert!((buf[total * 2] - 1.0).abs() < 1e-6);
    assert_eq!(ramp.fade_in_remaining(), 0);

    // Fade-out ramps down monotonically to 0.0 and holds silence while armed.
    ramp.trigger_fade_out();
    let mut out_buf = vec![1.0_f32; (total + 64) * 2];
    ramp.process_interleaved(&mut out_buf);

    for i in 1..total {
        let prev = out_buf[(i - 1) * 2];
        let cur = out_buf[i * 2];
        assert!(cur <= prev, "fade-out not monotonic at frame {i}");
        assert!((prev - cur) <= max_step);
    }
    assert!(ramp.is_fade_out_complete());
    for i in total..(total + 64) {
        assert_eq!(out_buf[i * 2], 0.0, "post-fadeout tail must stay muted");
        assert_eq!(out_buf[i * 2 + 1], 0.0);
    }
}

#[test]
fn replay_gain_volume_taper_crossfade_and_sleep_timer_fade() {
    // ReplayGain scaling
    assert_eq!(replay_gain_factor(0.0), 1.0);
    assert!((replay_gain_factor(-6.0) - 0.501_187).abs() < 0.001);
    assert!((replay_gain_factor(-20.0) - 0.1).abs() < 0.001);
    assert_eq!(replay_gain_factor(6.0), 1.0, "positive gain clamped to avoid clipping");
    assert_eq!(replay_gain_factor(f64::NAN), 1.0);

    // Cubic volume taper
    assert_eq!(volume_taper(0.0), 0.0);
    assert!((volume_taper(0.5) - 0.125).abs() < 1e-6);
    assert_eq!(volume_taper(1.0), 1.0);
    assert_eq!(volume_taper(2.0), 1.0);
    assert_eq!(volume_taper(-1.0), 0.0);

    // Crossfade mixer midpoint
    let mut cur = vec![0.8_f32, 0.8, 0.8, 0.8];
    let next = vec![0.4_f32, 0.4, 0.4, 0.4];
    mix_crossfade_in_place(&mut cur, &next, 1.0, 1.0, 0.5);
    for &s in &cur {
        assert!((s - 0.6).abs() < 1e-5);
    }

    // Sleep timer duration fade-out over final 8 seconds
    let t0 = Instant::now();
    let mut timer = SleepTimer::new();
    timer.arm_duration(Duration::from_secs(20), t0);

    // 15s left (> 8s fade window) -> gain 1.0
    match timer.evaluate_at(t0 + Duration::from_secs(5)) {
        SleepTick::Active { gain, .. } => assert_eq!(gain, 1.0),
        other => panic!("expected Active, got {other:?}"),
    }

    // 4s left (halfway through 8s fade) -> gain 0.5
    let half_fade = Duration::from_secs(20) - (SLEEP_FADE_DURATION / 2);
    match timer.evaluate_at(t0 + half_fade) {
        SleepTick::Active { gain, .. } => assert!((gain - 0.5).abs() < 1e-4),
        other => panic!("expected Active(0.5), got {other:?}"),
    }

    // 1s left -> gain 0.125
    match timer.evaluate_at(t0 + Duration::from_secs(19)) {
        SleepTick::Active { gain, .. } => assert!((gain - 0.125).abs() < 1e-4),
        other => panic!("expected Active(0.125), got {other:?}"),
    }

    // At deadline -> Expired
    assert_eq!(
        timer.evaluate_at(t0 + Duration::from_secs(20)),
        SleepTick::Expired
    );
}
