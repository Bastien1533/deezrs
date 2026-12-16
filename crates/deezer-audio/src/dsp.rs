//! Lock-free, zero-allocation real-time audio DSP chain.
//!
//! Ports `OpenDeezer/internal/audio/eq.go` and the RT callback DSP stages from
//! `player.go`:
//! - 10-band ISO octave RBJ peaking biquad EQ (`31.5 Hz .. 16 kHz`, ±12 dB,
//!   10 built-in presets + custom) with immutable snapshot updates.
//! - Independent stereo-to-mono downmix.
//! - Per-track ReplayGain (`10^(gain_db / 20)`) and perceptual cubic volume taper.
//! - 12 ms anti-click fade-in and fade-out ramps on start/pause/stop/seek/skip.
//! - Gapless handoff & configurable crossfade mixer (`0..=12000 ms`).
//! - Sleep timer (duration mode with 8 s linear fade-out or end-of-track mode).

use std::f64::consts::{LN_2, PI};
use std::time::{Duration, Instant};

use crate::error::{AudioError, Result};

/// Number of graphic EQ bands (ISO octave centers).
pub const EQ_BANDS: usize = 10;
pub const EQ_GAIN_MIN_DB: f64 = -12.0;
pub const EQ_GAIN_MAX_DB: f64 = 12.0;

/// ISO octave band center frequencies in Hz.
pub const EQ_FREQS: [f64; EQ_BANDS] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Maximum configurable crossfade window in milliseconds.
pub const MAX_CROSSFADE_MS: u32 = 12_000;

/// Duration of the sleep-timer fade-out window before pausing (8 seconds).
pub const SLEEP_FADE_DURATION: Duration = Duration::from_secs(8);

/// Anti-click ramp duration in milliseconds.
pub const ANTI_CLICK_MS: u32 = 12;

/// Built-in equalizer presets matching OpenDeezer's exact preset list and gains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EqPreset {
    #[default]
    Flat,
    BassBoost,
    BassReducer,
    TrebleBoost,
    Vocal,
    Rock,
    Pop,
    Jazz,
    Classical,
    Electronic,
    Custom,
}

impl EqPreset {
    /// Ordered list of named presets (excluding implicit `"custom"`).
    pub const ALL_NAMES: &'static [&'static str] = &[
        "flat",
        "bass-boost",
        "bass-reducer",
        "treble-boost",
        "vocal",
        "rock",
        "pop",
        "jazz",
        "classical",
        "electronic",
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::BassBoost => "bass-boost",
            Self::BassReducer => "bass-reducer",
            Self::TrebleBoost => "treble-boost",
            Self::Vocal => "vocal",
            Self::Rock => "rock",
            Self::Pop => "pop",
            Self::Jazz => "jazz",
            Self::Classical => "classical",
            Self::Electronic => "electronic",
            Self::Custom => "custom",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "flat" => Ok(Self::Flat),
            "bass-boost" => Ok(Self::BassBoost),
            "bass-reducer" => Ok(Self::BassReducer),
            "treble-boost" => Ok(Self::TrebleBoost),
            "vocal" => Ok(Self::Vocal),
            "rock" => Ok(Self::Rock),
            "pop" => Ok(Self::Pop),
            "jazz" => Ok(Self::Jazz),
            "classical" => Ok(Self::Classical),
            "electronic" => Ok(Self::Electronic),
            other => Err(AudioError::Dsp(format!("unknown EQ preset {other:?}"))),
        }
    }

    /// Band gains in dB for this preset.
    pub fn gains_db(self) -> [f64; EQ_BANDS] {
        match self {
            Self::Flat | Self::Custom => [0.0; EQ_BANDS],
            Self::BassBoost => [6.0, 5.0, 4.0, 2.5, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::BassReducer => [-6.0, -5.0, -4.0, -2.5, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::TrebleBoost => [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.5, 4.0, 5.0, 6.0],
            Self::Vocal => [-2.0, -1.0, 0.0, 1.5, 3.0, 3.0, 2.0, 1.0, 0.0, -1.0],
            Self::Rock => [5.0, 4.0, 3.0, 1.0, -0.5, -1.0, 0.5, 2.5, 3.5, 4.5],
            Self::Pop => [-1.0, 0.0, 1.5, 3.0, 4.0, 3.0, 1.0, 0.0, -1.0, -1.5],
            Self::Jazz => [3.0, 2.0, 1.0, 2.0, -1.5, -1.5, 0.0, 1.0, 2.0, 3.0],
            Self::Classical => [4.0, 3.0, 2.0, 1.5, -1.0, -1.0, 0.0, 1.5, 3.0, 4.0],
            Self::Electronic => [4.0, 3.5, 1.0, 0.0, -2.0, 1.0, 0.5, 1.0, 3.0, 4.5],
        }
    }
}

/// Normalized (`a0 = 1`) biquad filter coefficients.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self::identity()
    }
}

impl BiquadCoeffs {
    pub const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    /// Compute RBJ Audio EQ Cookbook peaking-EQ biquad coefficients for a
    /// 1.0-octave bandwidth at `sample_rate`.
    pub fn peaking(freq_hz: f64, gain_db: f64, sample_rate: f64) -> Self {
        if !gain_db.is_finite()
            || gain_db == 0.0
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
            || freq_hz <= 0.0
            || freq_hz >= sample_rate * 0.495
        {
            return Self::identity();
        }
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / sample_rate;
        let sw = w0.sin();
        let cw = w0.cos();
        if sw.abs() < 1e-12 {
            return Self::identity();
        }
        const BW_OCTAVES: f64 = 1.0;
        let alpha = (sw / 2.0) * ((LN_2 / 2.0) * BW_OCTAVES * w0 / sw).sinh();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cw) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cw) / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }
}

/// Clamp an EQ band or preamp gain in dB to `[-12.0, +12.0]`, replacing NaN with 0.
pub fn clamp_eq_db(db: f64) -> f64 {
    if !db.is_finite() {
        0.0
    } else {
        db.clamp(EQ_GAIN_MIN_DB, EQ_GAIN_MAX_DB)
    }
}

/// Immutable, `Copy` snapshot of EQ + mono configuration with precomputed biquad
/// coefficients. Passed lock-free to the RT audio thread without heap allocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqConfig {
    pub enabled: bool,
    pub mono: bool,
    pub preamp_db: f64,
    pub preamp_linear: f64,
    pub gains_db: [f64; EQ_BANDS],
    pub preset: EqPreset,
    pub sample_rate: u32,
    coeffs: [BiquadCoeffs; EQ_BANDS],
    active: [bool; EQ_BANDS],
}

impl EqConfig {
    /// Build a fresh EQ snapshot with precomputed RBJ coefficients at `sample_rate`.
    pub fn new(
        enabled: bool,
        mono: bool,
        preamp_db: f64,
        gains_db: [f64; EQ_BANDS],
        preset: EqPreset,
        sample_rate: u32,
    ) -> Self {
        let clamped_preamp = clamp_eq_db(preamp_db);
        let sr = sample_rate.max(8000);
        let mut clean_gains = [0.0; EQ_BANDS];
        let mut coeffs = [BiquadCoeffs::identity(); EQ_BANDS];
        let mut active = [false; EQ_BANDS];

        for i in 0..EQ_BANDS {
            let g = clamp_eq_db(gains_db[i]);
            clean_gains[i] = g;
            if g != 0.0 {
                coeffs[i] = BiquadCoeffs::peaking(EQ_FREQS[i], g, sr as f64);
                active[i] = true;
            }
        }

        Self {
            enabled,
            mono,
            preamp_db: clamped_preamp,
            preamp_linear: 10.0_f64.powf(clamped_preamp / 20.0),
            gains_db: clean_gains,
            preset,
            sample_rate: sr,
            coeffs,
            active,
        }
    }

    pub fn flat(sample_rate: u32) -> Self {
        Self::new(false, false, 0.0, [0.0; EQ_BANDS], EqPreset::Flat, sample_rate)
    }

    pub fn with_sample_rate(self, sample_rate: u32) -> Self {
        Self::new(
            self.enabled,
            self.mono,
            self.preamp_db,
            self.gains_db,
            self.preset,
            sample_rate,
        )
    }

    pub fn coeff(&self, band: usize) -> BiquadCoeffs {
        self.coeffs[band]
    }
}

/// Real-time EQ + mono filter bank owning per-channel Direct Form II Transposed
/// biquad delay lines. Touched exclusively on the RT audio thread.
#[derive(Debug, Clone)]
pub struct EqProcessor {
    cfg: EqConfig,
    /// `[channel (0=L, 1=R)][band (0..10)][z1, z2]`
    z: [[[f64; 2]; EQ_BANDS]; 2],
}

impl EqProcessor {
    pub fn new(cfg: EqConfig) -> Self {
        Self {
            cfg,
            z: [[[0.0; 2]; EQ_BANDS]; 2],
        }
    }

    pub fn config(&self) -> EqConfig {
        self.cfg
    }

    /// Swap in a new precomputed [`EqConfig`]. Resets filter memory only when
    /// turning EQ on from off (or changing sample rate) so live slider drags stay
    /// click-free while stale memory can't pop.
    pub fn update_config(&mut self, next: EqConfig) {
        let turning_on = next.enabled && !self.cfg.enabled;
        let rate_changed = next.sample_rate != self.cfg.sample_rate;
        if turning_on || rate_changed {
            self.reset_state();
        }
        self.cfg = next;
    }

    pub fn reset_state(&mut self) {
        self.z = [[[0.0; 2]; EQ_BANDS]; 2];
    }

    /// Process interleaved stereo `f32` PCM in-place (zero allocation, zero locks).
    #[inline]
    pub fn process_interleaved(&mut self, stereo: &mut [f32]) {
        if !self.cfg.enabled && !self.cfg.mono {
            return;
        }
        for frame in stereo.as_chunks_mut::<2>().0 {
            let mut l = frame[0] as f64;
            let mut r = frame[1] as f64;

            if self.cfg.mono {
                let m = (l + r) * 0.5;
                l = m;
                r = m;
            }

            if self.cfg.enabled {
                l = process_channel(&self.cfg, &mut self.z[0], l);
                r = process_channel(&self.cfg, &mut self.z[1], r);
            }

            frame[0] = sanitize_sample(l);
            frame[1] = sanitize_sample(r);
        }
    }
}

#[inline]
fn process_channel(cfg: &EqConfig, z: &mut [[f64; 2]; EQ_BANDS], mut x: f64) -> f64 {
    for (b, zb) in z.iter_mut().enumerate() {
        if !cfg.active[b] {
            continue;
        }
        let c = &cfg.coeffs[b];
        let y = c.b0 * x + zb[0];
        zb[0] = c.b1 * x - c.a1 * y + zb[1];
        zb[1] = c.b2 * x - c.a2 * y;
        x = y;
    }
    x * cfg.preamp_linear
}

/// Sanitize a processed sample: replaces NaN/Inf with `0.0` and clamps to `[-1.0, 1.0]`.
#[inline]
pub fn sanitize_sample(v: f64) -> f32 {
    if !v.is_finite() {
        0.0
    } else {
        (v as f32).clamp(-1.0, 1.0)
    }
}

/// ReplayGain linear amplitude factor `10^(gain_db / 20)` clamped to `[0.0, 1.0]`.
pub fn replay_gain_factor(gain_db: f64) -> f32 {
    if !gain_db.is_finite() || gain_db == 0.0 {
        return 1.0;
    }
    (10.0_f64.powf(gain_db / 20.0)).clamp(0.0, 1.0) as f32
}

/// Perceptual cubic volume taper mapping slider `[0.0, 1.0]` to linear gain.
pub fn volume_taper(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else {
        v * v * v
    }
}

/// Number of frames in a 12 ms anti-click ramp at `sample_rate`.
pub const fn anti_click_frames(sample_rate: u32) -> usize {
    ((sample_rate as usize) * (ANTI_CLICK_MS as usize)) / 1000
}

/// 12 ms anti-click fade-in / fade-out ramp state operated on the RT thread.
#[derive(Debug, Clone)]
pub struct AntiClickRamp {
    total_frames: usize,
    fade_in_left: usize,
    fade_out_left: usize,
    fade_out_armed: bool,
}

impl AntiClickRamp {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            total_frames: anti_click_frames(sample_rate).max(1),
            fade_in_left: 0,
            fade_out_left: 0,
            fade_out_armed: false,
        }
    }

    pub fn total_frames(&self) -> usize {
        self.total_frames
    }

    /// Arm a fresh 12 ms fade-in ramp (on start / resume / seek).
    pub fn trigger_fade_in(&mut self) {
        self.fade_out_armed = false;
        self.fade_out_left = 0;
        self.fade_in_left = self.total_frames;
    }

    /// Arm a 12 ms fade-out ramp (before pause / stop / skip / seek).
    pub fn trigger_fade_out(&mut self) {
        self.fade_in_left = 0;
        self.fade_out_left = self.total_frames;
        self.fade_out_armed = true;
    }

    /// Clear any active fade-out mute hold.
    pub fn clear_fade_out(&mut self) {
        self.fade_out_left = 0;
        self.fade_out_armed = false;
    }

    pub fn is_fade_out_complete(&self) -> bool {
        self.fade_out_armed && self.fade_out_left == 0
    }

    pub fn fade_in_remaining(&self) -> usize {
        self.fade_in_left
    }

    pub fn fade_out_remaining(&self) -> usize {
        self.fade_out_left
    }

    /// Apply active fade-in and/or fade-out ramp in-place to interleaved stereo `f32` PCM.
    #[inline]
    pub fn process_interleaved(&mut self, stereo: &mut [f32]) {
        let total = self.total_frames as f32;

        if self.fade_in_left > 0 {
            for frame in stereo.as_chunks_mut::<2>().0 {
                if self.fade_in_left == 0 {
                    break;
                }
                let done = (self.total_frames - self.fade_in_left) as f32;
                let g = (done / total).clamp(0.0, 1.0);
                frame[0] *= g;
                frame[1] *= g;
                self.fade_in_left -= 1;
            }
        }

        if self.fade_out_armed {
            for frame in stereo.as_chunks_mut::<2>().0 {
                if self.fade_out_left > 0 {
                    self.fade_out_left -= 1;
                    let g = (self.fade_out_left as f32 / total).clamp(0.0, 1.0);
                    frame[0] *= g;
                    frame[1] *= g;
                } else {
                    frame[0] = 0.0;
                    frame[1] = 0.0;
                }
            }
        }
    }
}

/// Mix outgoing `cur` and incoming `next` stereo buffers during a crossfade window
/// into `cur` in-place, applying each track's individual gain (`cur_gain`, `next_gain`)
/// and linear crossfade progress `progress` in `[0.0, 1.0]`.
#[inline]
pub fn mix_crossfade_in_place(
    cur: &mut [f32],
    next: &[f32],
    cur_gain: f32,
    next_gain: f32,
    progress: f32,
) {
    let p = progress.clamp(0.0, 1.0);
    let cg = cur_gain * (1.0 - p);
    let ng = next_gain * p;
    let common = cur.len().min(next.len());
    for i in 0..common {
        cur[i] = sanitize_sample((cur[i] * cg + next[i] * ng) as f64);
    }
    for s in &mut cur[common..] {
        *s = sanitize_sample((*s * cg) as f64);
    }
}

/// Sleep timer mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTimerMode {
    /// Inactive.
    Off,
    /// Pause after a wall-clock duration, fading out smoothly over the final 8 seconds.
    Duration { deadline: Instant },
    /// Stop cleanly when the current track finishes (do not auto-advance).
    EndOfTrack,
}

/// Result of evaluating [`SleepTimer::evaluate_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SleepTick {
    /// Not armed, or end-of-track mode (full volume `1.0`).
    Inactive,
    /// Active in duration mode; apply `gain` in `[0.0, 1.0]` (`< 1.0` during final 8 s).
    Active { gain: f32, remaining: Duration },
    /// Duration deadline elapsed — caller should pause playback and disarm timer.
    Expired,
}

/// Sleep timer supporting duration fade-out (8 s) and end-of-track stop.
#[derive(Debug, Clone, Copy)]
pub struct SleepTimer {
    mode: SleepTimerMode,
}

impl Default for SleepTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl SleepTimer {
    pub const fn new() -> Self {
        Self {
            mode: SleepTimerMode::Off,
        }
    }

    pub fn arm_duration(&mut self, duration: Duration, now: Instant) {
        if duration.is_zero() {
            self.cancel();
        } else {
            self.mode = SleepTimerMode::Duration {
                deadline: now + duration,
            };
        }
    }

    pub fn arm_end_of_track(&mut self) {
        self.mode = SleepTimerMode::EndOfTrack;
    }

    pub fn cancel(&mut self) {
        self.mode = SleepTimerMode::Off;
    }

    pub fn mode(&self) -> SleepTimerMode {
        self.mode
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.mode, SleepTimerMode::Off)
    }

    pub fn is_end_of_track(&self) -> bool {
        matches!(self.mode, SleepTimerMode::EndOfTrack)
    }

    /// Evaluate sleep timer at timestamp `now` (pure and deterministic for testing).
    pub fn evaluate_at(&self, now: Instant) -> SleepTick {
        match self.mode {
            SleepTimerMode::Off | SleepTimerMode::EndOfTrack => SleepTick::Inactive,
            SleepTimerMode::Duration { deadline } => {
                if now >= deadline {
                    return SleepTick::Expired;
                }
                let remaining = deadline.saturating_duration_since(now);
                let gain = if remaining <= SLEEP_FADE_DURATION {
                    (remaining.as_secs_f64() / SLEEP_FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0)
                        as f32
                } else {
                    1.0
                };
                SleepTick::Active { gain, remaining }
            }
        }
    }
}
