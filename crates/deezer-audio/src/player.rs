//! `AudioPlayer` actor exposing non-blocking playback/DSP controls and a
//! `tokio::sync::broadcast::Receiver<AudioEvent>` channel.
//!
//! Architecture:
//! - Producer tasks (async HTTP/cache/decryptor + blocking Symphonia decoder thread)
//!   decode stereo `f32` PCM into a lock-free SPSC `ringbuf::HeapRb<f32>` (~4 s).
//! - The real-time audio callback (`RtAudioEngine`) owns the consumer halves of
//!   the active and preloaded ring buffers, `EqProcessor`, `AntiClickRamp`, and a
//!   preallocated crossfade scratch buffer — zero locks and zero allocations on
//!   the RT audio thread.
//! - A lightweight supervisor task promotes `Loading -> Playing` after prebuffering,
//!   drives `PositionTick` & `SleepTimer`, and forwards RT notices (`TrackFinished`,
//!   `PreloadedTransitioned`, `DeviceLost`, `Error`) over `broadcast::Sender<AudioEvent>`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deezer_core::cache::MediaCache;
use deezer_core::downloader::{CancellationToken, PlanRefreshFn};
use deezer_core::models::{MediaFormat, StreamPlan};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use tokio::sync::broadcast;
use tracing::{debug, warn};

use crate::decoder::{DecodeStatus, SymphoniaDecoder};
use crate::dsp::{
    AntiClickRamp, EQ_BANDS, EqConfig, EqPreset, EqProcessor, MAX_CROSSFADE_MS, SleepTick,
    SleepTimer, mix_crossfade_in_place, replay_gain_factor, sanitize_sample, volume_taper,
};
use crate::error::{AudioError, Result};
use crate::output::{AudioDevice, AudioOutput, CpalOutput};
use crate::stream_source::{
    GrowableStreamBuffer, MediaInput, ProgressiveStreamSource, build_stream_http_client,
    feed_stream_plan,
};

/// Playback lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PlaybackState {
    Stopped = 0,
    Loading = 1,
    Playing = 2,
    Paused = 3,
    Errored = 4,
}

impl PlaybackState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Loading,
            2 => Self::Playing,
            3 => Self::Paused,
            4 => Self::Errored,
            _ => Self::Stopped,
        }
    }
}

/// Typed events broadcast from `AudioPlayer` back to `deezer-core` / UI / Connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEvent {
    StateChanged(PlaybackState),
    PositionTick {
        position_ms: u64,
        duration_ms: u64,
    },
    TrackFinished {
        track_id: String,
    },
    PreloadedTransitioned {
        track_id: String,
    },
    DeviceLost(String),
    Error(String),
}

// =============================================================================
// Lock-Free RT Pipeline Types
// =============================================================================

struct SharedAtomics {
    state: AtomicU8,
    volume_bits: AtomicU32,
    rg_enabled: AtomicBool,
    sleep_gain_bits: AtomicU32,
    sleep_eot: AtomicBool,
    gapless: AtomicBool,
    crossfade_ms: AtomicU32,
    played_frames: AtomicU64,
    duration_ms: AtomicU64,
    sample_rate: AtomicU32,
    fade_out_done: AtomicBool,
    cb_count: AtomicU64,
    cb_underruns: AtomicU64,
}

impl SharedAtomics {
    fn new(sample_rate: u32) -> Self {
        Self {
            state: AtomicU8::new(PlaybackState::Stopped as u8),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            rg_enabled: AtomicBool::new(true),
            sleep_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            sleep_eot: AtomicBool::new(false),
            gapless: AtomicBool::new(true),
            crossfade_ms: AtomicU32::new(0),
            played_frames: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            sample_rate: AtomicU32::new(sample_rate),
            fade_out_done: AtomicBool::new(false),
            cb_count: AtomicU64::new(0),
            cb_underruns: AtomicU64::new(0),
        }
    }

    #[inline]
    fn state(&self) -> PlaybackState {
        PlaybackState::from_u8(self.state.load(Ordering::Acquire))
    }

    #[inline]
    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    #[inline]
    fn sleep_gain(&self) -> f32 {
        let g = f32::from_bits(self.sleep_gain_bits.load(Ordering::Relaxed));
        if g.is_finite() {
            g.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

/// Control-side handle for one decoded audio track pipeline.
struct TrackHandle {
    track_id: String,
    format: MediaFormat,
    eof: Arc<AtomicBool>,
    decoded_frames: Arc<AtomicU64>,
    ring_buffered_samples: Arc<AtomicU64>,
    seek_target_ms: Arc<AtomicI64>,
    seek_pending: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    cancel: CancellationToken,
    stream_buf: Option<Arc<GrowableStreamBuffer>>,
    error: Arc<Mutex<Option<String>>>,
}

impl TrackHandle {
    fn kill(&self) {
        self.cancel.cancel();
        if let Some(ref sb) = self.stream_buf {
            sb.abort();
        }
        let (_g, cv) = &*self.wake;
        cv.notify_all();
    }

    fn request_seek(&self, ms: u64) {
        self.seek_pending.store(true, Ordering::Release);
        self.seek_target_ms.store(ms as i64, Ordering::Release);
        let (_g, cv) = &*self.wake;
        cv.notify_all();
    }
}

/// RT-side track consumer slot owned exclusively by [`RtAudioEngine`].
struct RtTrackSlot {
    track_id: String,
    duration_ms: u64,
    replay_gain: f32,
    cons: HeapCons<f32>,
    eof: Arc<AtomicBool>,
    seek_pending: Arc<AtomicBool>,
    ring_buffered_samples: Arc<AtomicU64>,
    xfade_consumed_frames: u64,
}

// Keep `UpdateEq(EqConfig)` inline (Copy) rather than boxed so the RT callback
// never allocates or frees heap memory when receiving live EQ updates.
#[allow(clippy::large_enum_variant)]
enum RtCommand {
    SwapCurrent(Box<RtTrackSlot>),
    SetPreload(Option<Box<RtTrackSlot>>),
    ClearAll,
    UpdateEq(EqConfig),
    TriggerFadeIn,
    TriggerFadeOut,
    ClearFadeOut,
    FlushCurrentRing,
}

enum RtNotice {
    TrackDrained {
        track_id: String,
        stopped_by_sleep_eot: bool,
    },
    GaplessTransitioned {
        to_track_id: String,
        duration_ms: u64,
    },
}

/// Lock-free, zero-allocation real-time audio engine invoked inside the output callback.
struct RtAudioEngine {
    shared: Arc<SharedAtomics>,
    cmd_rx: HeapCons<RtCommand>,
    notice_tx: HeapProd<RtNotice>,
    cur: Option<RtTrackSlot>,
    next: Option<RtTrackSlot>,
    eq: EqProcessor,
    ramp: AntiClickRamp,
    xfade_scratch: Vec<f32>,
}

impl RtAudioEngine {
    fn new(
        shared: Arc<SharedAtomics>,
        cmd_rx: HeapCons<RtCommand>,
        notice_tx: HeapProd<RtNotice>,
        eq_cfg: EqConfig,
    ) -> Self {
        let sr = shared.sample_rate.load(Ordering::Relaxed);
        Self {
            shared,
            cmd_rx,
            notice_tx,
            cur: None,
            next: None,
            eq: EqProcessor::new(eq_cfg),
            ramp: AntiClickRamp::new(sr),
            xfade_scratch: vec![0.0_f32; 16_384],
        }
    }

    #[inline]
    fn drain_commands(&mut self) {
        while let Some(cmd) = self.cmd_rx.try_pop() {
            match cmd {
                RtCommand::SwapCurrent(slot) => {
                    self.cur = Some(*slot);
                    self.next = None;
                }
                RtCommand::SetPreload(slot) => {
                    self.next = slot.map(|b| *b);
                }
                RtCommand::ClearAll => {
                    self.cur = None;
                    self.next = None;
                }
                RtCommand::UpdateEq(cfg) => {
                    self.eq.update_config(cfg);
                }
                RtCommand::TriggerFadeIn => {
                    self.shared.fade_out_done.store(false, Ordering::Release);
                    self.ramp.trigger_fade_in();
                }
                RtCommand::TriggerFadeOut => {
                    self.shared.fade_out_done.store(false, Ordering::Release);
                    self.ramp.trigger_fade_out();
                }
                RtCommand::ClearFadeOut => {
                    self.shared.fade_out_done.store(false, Ordering::Release);
                    self.ramp.clear_fade_out();
                }
                RtCommand::FlushCurrentRing => {
                    if let Some(ref mut cur) = self.cur {
                        let skipped = cur.cons.clear();
                        cur.ring_buffered_samples
                            .fetch_sub(skipped as u64, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Render interleaved stereo `f32` frames into `out`.
    /// Strictly lock-free and allocation-free.
    #[inline]
    fn render(&mut self, out: &mut [f32]) {
        self.drain_commands();
        out.fill(0.0);

        if self.shared.state() != PlaybackState::Playing {
            return;
        }

        let sr = self.shared.sample_rate.load(Ordering::Relaxed).max(1) as u64;
        let rg_on = self.shared.rg_enabled.load(Ordering::Relaxed);
        let vol = volume_taper(self.shared.volume()) * self.shared.sleep_gain();
        let xfade_ms = self.shared.crossfade_ms.load(Ordering::Relaxed) as u64;
        let gapless = self.shared.gapless.load(Ordering::Relaxed);

        let mut written_samples = 0usize;

        while written_samples < out.len() {
            let Some(ref mut cur) = self.cur else {
                break;
            };

            let slice = &mut out[written_samples..];
            let n = cur.cons.pop_slice(slice);
            if n > 0 {
                cur.ring_buffered_samples
                    .fetch_sub(n as u64, Ordering::Relaxed);
                let cur_frames = (n / 2) as u64;
                let prev_played = self
                    .shared
                    .played_frames
                    .fetch_add(cur_frames, Ordering::Relaxed);

                let cur_rg = if rg_on { cur.replay_gain } else { 1.0 };
                let cur_gain = vol * cur_rg;

                // Crossfade mixing if within the crossfade window and next is preloaded.
                let mut mixed_xfade = false;
                if xfade_ms > 0
                    && cur.duration_ms > xfade_ms
                    && !self.shared.sleep_eot.load(Ordering::Relaxed)
                    && let Some(ref mut next) = self.next
                {
                    let pos_ms = (prev_played * 1000) / sr;
                    let window_start = cur.duration_ms.saturating_sub(xfade_ms);
                    if pos_ms >= window_start && n <= self.xfade_scratch.len() {
                        let next_slice = &mut self.xfade_scratch[..n];
                        next_slice.fill(0.0);
                        let m = next.cons.pop_slice(next_slice);
                        if m > 0 {
                            next.ring_buffered_samples
                                .fetch_sub(m as u64, Ordering::Relaxed);
                            next.xfade_consumed_frames += (m / 2) as u64;
                            let next_rg = if rg_on { next.replay_gain } else { 1.0 };
                            let next_gain = vol * next_rg;
                            let progress =
                                ((pos_ms - window_start) as f32 / (xfade_ms as f32)).clamp(0.0, 1.0);
                            mix_crossfade_in_place(
                                &mut slice[..n],
                                &next_slice[..n],
                                cur_gain,
                                next_gain,
                                progress,
                            );
                            mixed_xfade = true;
                        }
                    }
                }

                if !mixed_xfade {
                    for s in &mut slice[..n] {
                        *s = sanitize_sample((*s * cur_gain) as f64);
                    }
                }

                written_samples += n;
            }

            // Check whether current track has completely drained.
            let drained = cur.cons.is_empty()
                && cur.eof.load(Ordering::Acquire)
                && !cur.seek_pending.load(Ordering::Acquire);

            if !drained {
                break;
            }

            let finished_id = cur.track_id.clone();
            let sleep_eot = self.shared.sleep_eot.load(Ordering::Acquire);

            if !sleep_eot && (gapless || xfade_ms > 0) && self.next.is_some() {
                // Seamless gapless handoff within the exact same audio callback!
                let next_slot = self.next.take().unwrap();
                let next_id = next_slot.track_id.clone();
                let next_dur = next_slot.duration_ms;
                let xfade_frames = next_slot.xfade_consumed_frames;
                self.cur = Some(next_slot);
                self.shared
                    .played_frames
                    .store(xfade_frames, Ordering::Release);
                self.shared.duration_ms.store(next_dur, Ordering::Release);
                let _ = self.notice_tx.try_push(RtNotice::GaplessTransitioned {
                    to_track_id: next_id,
                    duration_ms: next_dur,
                });
                // Continue filling the remaining samples of `out` seamlessly from the new `cur`.
                continue;
            } else {
                self.cur = None;
                self.shared
                    .state
                    .store(PlaybackState::Stopped as u8, Ordering::Release);
                let _ = self.notice_tx.try_push(RtNotice::TrackDrained {
                    track_id: finished_id,
                    stopped_by_sleep_eot: sleep_eot,
                });
                break;
            }
        }

        // Apply 10-band RBJ EQ + mono downmix + 12 ms anti-click ramps in-place.
        if written_samples > 0 {
            self.eq.process_interleaved(&mut out[..written_samples]);
            self.ramp.process_interleaved(&mut out[..written_samples]);
        } else if self.ramp.fade_out_remaining() > 0 {
            self.ramp.process_interleaved(out);
        }

        if self.ramp.is_fade_out_complete() {
            self.shared.fade_out_done.store(true, Ordering::Release);
        }

        self.shared.cb_count.fetch_add(1, Ordering::Relaxed);
        if written_samples < out.len() && self.cur.is_some() {
            self.shared.cb_underruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// =============================================================================
// AudioPlayer Actor & Public API
// =============================================================================

struct PlayerControlState {
    cmd_tx: HeapProd<RtCommand>,
    notice_rx: HeapCons<RtNotice>,
    cur: Option<TrackHandle>,
    next: Option<TrackHandle>,
    eq_cfg: EqConfig,
    sleep_timer: SleepTimer,
    last_error: Option<String>,
    format: Option<MediaFormat>,
    last_reported_state: PlaybackState,
    last_position_tick: Instant,
}

/// Non-blocking cross-platform audio player actor with typed [`AudioEvent`] channel.
pub struct AudioPlayer {
    output: Arc<dyn AudioOutput>,
    http: reqwest::Client,
    cache: Option<MediaCache>,
    shared: Arc<SharedAtomics>,
    ctrl: Arc<Mutex<PlayerControlState>>,
    events: broadcast::Sender<AudioEvent>,
    shutdown: CancellationToken,
    supervisor_started: AtomicBool,
}

impl AudioPlayer {
    /// Create a player backed by the system's hardware [`CpalOutput`].
    pub fn new(cache: Option<MediaCache>) -> Result<Self> {
        let output = Arc::new(CpalOutput::new()?);
        Self::with_output(output, cache)
    }

    /// Create a player backed by a custom [`AudioOutput`] (e.g., [`crate::output::NullOutput`]
    /// for deterministic headless tests).
    pub fn with_output(output: Arc<dyn AudioOutput>, cache: Option<MediaCache>) -> Result<Self> {
        let sample_rate = output.sample_rate().max(8000);
        let shared = Arc::new(SharedAtomics::new(sample_rate));
        let eq_cfg = EqConfig::flat(sample_rate);

        let (cmd_tx, cmd_rx) = HeapRb::<RtCommand>::new(64).split();
        let (notice_tx, notice_rx) = HeapRb::<RtNotice>::new(64).split();

        let (events, _) = broadcast::channel(256);
        let http = build_stream_http_client()?;

        let mut rt_engine = RtAudioEngine::new(shared.clone(), cmd_rx, notice_tx, eq_cfg);
        output.start(Box::new(move |buf: &mut [f32]| {
            rt_engine.render(buf);
        }))?;

        let ctrl = Arc::new(Mutex::new(PlayerControlState {
            cmd_tx,
            notice_rx,
            cur: None,
            next: None,
            eq_cfg,
            sleep_timer: SleepTimer::new(),
            last_error: None,
            format: None,
            last_reported_state: PlaybackState::Stopped,
            last_position_tick: Instant::now(),
        }));

        // Wire hardware DeviceLost callback -> state + AudioEvent::DeviceLost.
        let lost_events = events.clone();
        let lost_shared = shared.clone();
        let lost_ctrl = ctrl.clone();
        output.set_device_lost_handler(Arc::new(move |msg: String| {
            lost_shared
                .state
                .store(PlaybackState::Errored as u8, Ordering::Release);
            if let Ok(mut g) = lost_ctrl.lock() {
                g.last_error = Some(msg.clone());
                g.last_reported_state = PlaybackState::Errored;
            }
            let _ = lost_events.send(AudioEvent::DeviceLost(msg.clone()));
            let _ = lost_events.send(AudioEvent::StateChanged(PlaybackState::Errored));
        }));

        let shutdown = CancellationToken::new();

        let player = Self {
            output,
            http,
            cache,
            shared,
            ctrl,
            events,
            shutdown,
            supervisor_started: AtomicBool::new(false),
        };
        player.ensure_supervisor_running();
        Ok(player)
    }

    /// Spawn the 40ms background supervisor task once if a Tokio runtime is active.
    fn ensure_supervisor_running(&self) {
        if self.supervisor_started.load(Ordering::Acquire) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current()
            && !self.supervisor_started.swap(true, Ordering::AcqRel)
        {
            let sup_shared = self.shared.clone();
            let sup_ctrl = self.ctrl.clone();
            let sup_events = self.events.clone();
            let sup_shutdown = self.shutdown.clone();
            handle.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_millis(40));
                loop {
                    tokio::select! {
                        _ = sup_shutdown.cancelled() => break,
                        _ = interval.tick() => {
                            poll_supervisor(&sup_shared, &sup_ctrl, &sup_events, Instant::now());
                        }
                    }
                }
            });
        }
    }

    /// Subscribe to [`AudioEvent`] updates (`StateChanged`, `PositionTick`, `TrackFinished`,
    /// `PreloadedTransitioned`, `DeviceLost`, `Error`).
    pub fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.events.subscribe()
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate.load(Ordering::Relaxed)
    }

    pub fn state(&self) -> PlaybackState {
        self.shared.state()
    }

    pub fn position_ms(&self) -> u64 {
        let frames = self.shared.played_frames.load(Ordering::Relaxed);
        let sr = self.sample_rate().max(1) as u64;
        (frames * 1000) / sr
    }

    pub fn duration_ms(&self) -> u64 {
        self.shared.duration_ms.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.ctrl
            .lock()
            .expect("ctrl lock poisoned")
            .last_error
            .clone()
    }

    pub fn current_format(&self) -> Option<MediaFormat> {
        self.ctrl
            .lock()
            .expect("ctrl lock poisoned")
            .format
            .clone()
    }

    pub fn current_track_id(&self) -> Option<String> {
        self.ctrl
            .lock()
            .expect("ctrl lock poisoned")
            .cur
            .as_ref()
            .map(|c| c.track_id.clone())
    }

    /// Manually run one supervisor cycle at timestamp `now` (used by deterministic
    /// headless tests with [`crate::output::NullOutput`]).
    pub fn tick_supervisor(&self, now: Instant) {
        poll_supervisor(&self.shared, &self.ctrl, &self.events, now);
    }

    // -------------------------------------------------------------------------
    // Playback Controls
    // -------------------------------------------------------------------------

    /// Stream and play a Deezer [`StreamPlan`] (uses `MediaCache` transparently when attached).
    pub fn play(
        &self,
        plan: StreamPlan,
        duration_ms: u64,
        refresh_fn: Option<PlanRefreshFn>,
    ) -> Result<()> {
        let ext = plan.format.extension().to_string();
        let track_id = plan.track_id.clone();
        let gain_db = plan.gain_db;
        let format = plan.format.clone();
        let cancel = CancellationToken::new();

        // Cache hit: stream & decrypt directly from disk using a 2 KiB window (zero RAM copy).
        if let Some(ref mc) = self.cache
            && let Some((file, byte_len)) = mc.get(&plan.cache_key())
        {
            let source = MediaInput::open_cached_file(file, byte_len, &track_id, plan.encrypted)?;
            return self.start_source(
                track_id,
                source,
                Some(ext),
                duration_ms,
                gain_db,
                format,
                cancel,
                None,
            );
        }

        let buf = Arc::new(GrowableStreamBuffer::with_capacity(256 * 1024));
        let source = MediaInput::Progressive(ProgressiveStreamSource::new(buf.clone()));

        // Spawn async HTTP/cache feeder task.
        let http = self.http.clone();
        let cache = self.cache.clone();
        let feed_buf = buf.clone();
        let feed_tok = cancel.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Err(e) = feed_stream_plan(
                    http,
                    plan,
                    duration_ms,
                    feed_buf,
                    cache,
                    feed_tok,
                    refresh_fn,
                )
                .await
                {
                    debug!(error = %e, "stream feeder ended with error");
                }
            });
        } else {
            return Err(AudioError::Stream(
                "AudioPlayer::play requires an active Tokio runtime".into(),
            ));
        }

        self.start_source(
            track_id,
            source,
            Some(ext),
            duration_ms,
            gain_db,
            format,
            cancel,
            Some(buf),
        )
    }

    /// Play a locally downloaded `.mp3` or `.flac` file directly from disk.
    pub fn play_local_file(
        &self,
        track_id: impl Into<String>,
        path: impl AsRef<Path>,
        duration_ms: u64,
        gain_db: f64,
    ) -> Result<()> {
        let (input, ext) = MediaInput::open_local_file(path.as_ref())?;
        let format = match ext.as_deref() {
            Some("flac") => MediaFormat::Flac,
            _ => MediaFormat::Mp3_320,
        };
        self.start_source(
            track_id.into(),
            input,
            ext,
            duration_ms,
            gain_db,
            format,
            CancellationToken::new(),
            None,
        )
    }

    /// Play an in-memory encoded audio buffer (MP3 or FLAC) — ideal for headless tests.
    pub fn play_memory(
        &self,
        track_id: impl Into<String>,
        bytes: Vec<u8>,
        ext_hint: Option<&str>,
        duration_ms: u64,
        gain_db: f64,
    ) -> Result<()> {
        let format = match ext_hint {
            Some("flac") => MediaFormat::Flac,
            _ => MediaFormat::Mp3_320,
        };
        self.start_source(
            track_id.into(),
            MediaInput::from_bytes(bytes),
            ext_hint.map(str::to_string),
            duration_ms,
            gain_db,
            format,
            CancellationToken::new(),
            None,
        )
    }

    /// Preload the next [`StreamPlan`] for gapless / crossfade handoff.
    pub fn preload(
        &self,
        plan: StreamPlan,
        duration_ms: u64,
        refresh_fn: Option<PlanRefreshFn>,
    ) -> Result<()> {
        if !self.gapless() && self.crossfade_ms() == 0 {
            return Ok(());
        }
        let ext = plan.format.extension().to_string();
        let track_id = plan.track_id.clone();
        let gain_db = plan.gain_db;
        let format = plan.format.clone();
        let cancel = CancellationToken::new();

        // Cache hit: stream & decrypt directly from disk (zero full-file RAM buffer).
        if let Some(ref mc) = self.cache
            && let Some((file, byte_len)) = mc.get(&plan.cache_key())
        {
            let source = MediaInput::open_cached_file(file, byte_len, &track_id, plan.encrypted)?;
            return self.install_preload(
                track_id,
                source,
                Some(ext),
                duration_ms,
                gain_db,
                format,
                cancel,
                None,
            );
        }

        let buf = Arc::new(GrowableStreamBuffer::with_capacity(256 * 1024));
        let source = MediaInput::Progressive(ProgressiveStreamSource::new(buf.clone()));

        let http = self.http.clone();
        let cache = self.cache.clone();
        let feed_buf = buf.clone();
        let feed_tok = cancel.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = feed_stream_plan(
                    http,
                    plan,
                    duration_ms,
                    feed_buf,
                    cache,
                    feed_tok,
                    refresh_fn,
                )
                .await;
            });
        } else {
            return Err(AudioError::Stream(
                "AudioPlayer::preload requires an active Tokio runtime".into(),
            ));
        }

        self.install_preload(
            track_id,
            source,
            Some(ext),
            duration_ms,
            gain_db,
            format,
            cancel,
            Some(buf),
        )
    }

    /// Preload an in-memory encoded audio buffer for deterministic gapless/crossfade tests.
    pub fn preload_memory(
        &self,
        track_id: impl Into<String>,
        bytes: Vec<u8>,
        ext_hint: Option<&str>,
        duration_ms: u64,
        gain_db: f64,
    ) -> Result<()> {
        if !self.gapless() && self.crossfade_ms() == 0 {
            return Ok(());
        }
        let format = match ext_hint {
            Some("flac") => MediaFormat::Flac,
            _ => MediaFormat::Mp3_320,
        };
        self.install_preload(
            track_id.into(),
            MediaInput::from_bytes(bytes),
            ext_hint.map(str::to_string),
            duration_ms,
            gain_db,
            format,
            CancellationToken::new(),
            None,
        )
    }

    /// Discard any preloaded next track.
    pub fn clear_preload(&self) {
        let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
        if let Some(old) = g.next.take() {
            old.kill();
        }
        let _ = g.cmd_tx.try_push(RtCommand::SetPreload(None));
    }

    pub fn pause(&self) {
        if self.state() != PlaybackState::Playing {
            return;
        }
        self.arm_fade_out_brief();
        self.set_state(PlaybackState::Paused);
    }

    pub fn resume(&self) {
        if self.state() == PlaybackState::Paused {
            {
                let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
                let _ = g.cmd_tx.try_push(RtCommand::ClearFadeOut);
                let _ = g.cmd_tx.try_push(RtCommand::TriggerFadeIn);
            }
            self.set_state(PlaybackState::Playing);
        }
    }

    pub fn toggle_pause(&self) {
        match self.state() {
            PlaybackState::Playing => self.pause(),
            PlaybackState::Paused => self.resume(),
            _ => {}
        }
    }

    pub fn stop(&self) {
        if self.state() == PlaybackState::Playing {
            self.arm_fade_out_brief();
        }
        {
            let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
            if let Some(old) = g.cur.take() {
                old.kill();
            }
            if let Some(old_next) = g.next.take() {
                old_next.kill();
            }
            let _ = g.cmd_tx.try_push(RtCommand::ClearAll);
            let _ = g.cmd_tx.try_push(RtCommand::ClearFadeOut);
        }
        self.shared.played_frames.store(0, Ordering::Release);
        self.set_state(PlaybackState::Stopped);
    }

    pub fn seek_ms(&self, ms: u64) {
        let dur = self.duration_ms();
        let target = if dur > 0 { ms.min(dur) } else { ms };
        let sr = self.sample_rate().max(1) as u64;
        let target_frames = (target * sr) / 1000;

        if self.state() == PlaybackState::Playing {
            self.arm_fade_out_brief();
        }
        {
            let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
            if let Some(ref cur) = g.cur {
                cur.request_seek(target);
                let _ = g.cmd_tx.try_push(RtCommand::FlushCurrentRing);
                self.shared
                    .played_frames
                    .store(target_frames, Ordering::Release);
                let _ = g.cmd_tx.try_push(RtCommand::ClearFadeOut);
                let _ = g.cmd_tx.try_push(RtCommand::TriggerFadeIn);
            }
        }
    }

    // -------------------------------------------------------------------------
    // Volume, ReplayGain, Gapless, Crossfade, EQ, Sleep Timer
    // -------------------------------------------------------------------------

    pub fn volume(&self) -> f32 {
        self.shared.volume()
    }

    pub fn set_volume(&self, v: f32) {
        if !v.is_finite() {
            return;
        }
        self.shared
            .volume_bits
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn replay_gain(&self) -> bool {
        self.shared.rg_enabled.load(Ordering::Relaxed)
    }

    pub fn set_replay_gain(&self, enabled: bool) {
        self.shared.rg_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn gapless(&self) -> bool {
        self.shared.gapless.load(Ordering::Relaxed)
    }

    pub fn set_gapless(&self, enabled: bool) {
        self.shared.gapless.store(enabled, Ordering::Relaxed);
    }

    pub fn crossfade_ms(&self) -> u32 {
        self.shared.crossfade_ms.load(Ordering::Relaxed)
    }

    pub fn set_crossfade_ms(&self, ms: u32) {
        self.shared
            .crossfade_ms
            .store(ms.min(MAX_CROSSFADE_MS), Ordering::Relaxed);
    }

    pub fn eq_config(&self) -> EqConfig {
        self.ctrl.lock().expect("ctrl lock poisoned").eq_cfg
    }

    pub fn set_eq_enabled(&self, enabled: bool) {
        self.update_eq(|c| {
            EqConfig::new(
                enabled,
                c.mono,
                c.preamp_db,
                c.gains_db,
                c.preset,
                c.sample_rate,
            )
        });
    }

    pub fn set_mono_downmix(&self, mono: bool) {
        self.update_eq(|c| {
            EqConfig::new(
                c.enabled,
                mono,
                c.preamp_db,
                c.gains_db,
                c.preset,
                c.sample_rate,
            )
        });
    }

    pub fn set_eq_gain(&self, band: usize, db: f64) -> Result<()> {
        if band >= EQ_BANDS {
            return Err(AudioError::Dsp(format!(
                "EQ band {band} out of range 0..{}",
                EQ_BANDS - 1
            )));
        }
        self.update_eq(|c| {
            let mut g = c.gains_db;
            g[band] = db;
            EqConfig::new(
                c.enabled,
                c.mono,
                c.preamp_db,
                g,
                EqPreset::Custom,
                c.sample_rate,
            )
        });
        Ok(())
    }

    pub fn set_eq_gains(&self, gains: [f64; EQ_BANDS]) {
        self.update_eq(|c| {
            EqConfig::new(
                c.enabled,
                c.mono,
                c.preamp_db,
                gains,
                EqPreset::Custom,
                c.sample_rate,
            )
        });
    }

    pub fn set_eq_preamp(&self, db: f64) {
        self.update_eq(|c| {
            EqConfig::new(
                c.enabled,
                c.mono,
                db,
                c.gains_db,
                c.preset,
                c.sample_rate,
            )
        });
    }

    pub fn set_eq_preset(&self, preset: EqPreset) {
        self.update_eq(|c| {
            EqConfig::new(
                c.enabled,
                c.mono,
                c.preamp_db,
                preset.gains_db(),
                preset,
                c.sample_rate,
            )
        });
    }

    pub fn set_eq_preset_name(&self, name: &str) -> Result<()> {
        let preset = EqPreset::parse(name)?;
        self.set_eq_preset(preset);
        Ok(())
    }

    pub fn set_sleep_timer(&self, duration: Option<Duration>, end_of_track: bool) {
        let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
        if end_of_track {
            g.sleep_timer.arm_end_of_track();
            self.shared.sleep_eot.store(true, Ordering::Release);
            self.shared
                .sleep_gain_bits
                .store(1.0_f32.to_bits(), Ordering::Release);
        } else if let Some(d) = duration
            && !d.is_zero()
        {
            g.sleep_timer.arm_duration(d, Instant::now());
            self.shared.sleep_eot.store(false, Ordering::Release);
            self.shared
                .sleep_gain_bits
                .store(1.0_f32.to_bits(), Ordering::Release);
        } else {
            g.sleep_timer.cancel();
            self.shared.sleep_eot.store(false, Ordering::Release);
            self.shared
                .sleep_gain_bits
                .store(1.0_f32.to_bits(), Ordering::Release);
        }
    }

    pub fn cancel_sleep_timer(&self) {
        self.set_sleep_timer(None, false);
    }

    pub fn sleep_active(&self) -> bool {
        self.ctrl
            .lock()
            .expect("ctrl lock poisoned")
            .sleep_timer
            .is_active()
    }

    pub fn sleep_end_of_track(&self) -> bool {
        self.ctrl
            .lock()
            .expect("ctrl lock poisoned")
            .sleep_timer
            .is_end_of_track()
    }

    pub fn sleep_remaining_ms(&self) -> u64 {
        let g = self.ctrl.lock().expect("ctrl lock poisoned");
        if g.sleep_timer.is_end_of_track() {
            return self.duration_ms().saturating_sub(self.position_ms());
        }
        match g.sleep_timer.evaluate_at(Instant::now()) {
            SleepTick::Active { remaining, .. } => remaining.as_millis() as u64,
            _ => 0,
        }
    }

    // -------------------------------------------------------------------------
    // Output Device & Future-Mobile Audio-Focus Suspend Hook
    // -------------------------------------------------------------------------

    pub fn devices(&self) -> Result<Vec<AudioDevice>> {
        self.output.devices()
    }

    pub fn current_device(&self) -> Option<String> {
        self.output.current_device()
    }

    pub fn set_device(&self, device_id: Option<String>) -> Result<()> {
        self.output.set_device(device_id)
    }

    /// Release (`true`) or restore (`false`) the OS audio output without tearing
    /// down playback state (decoder, ring buffer, position). Ready for future
    /// mobile audio-focus / phone-call interruptions.
    pub fn suspend_output(&self, suspended: bool) -> Result<()> {
        self.output.suspend(suspended)
    }

    pub fn is_output_suspended(&self) -> bool {
        self.output.is_suspended()
    }

    // -------------------------------------------------------------------------
    // Internal Source & Decoder Spawning
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn start_source(
        &self,
        track_id: String,
        input: MediaInput,
        ext_hint: Option<String>,
        duration_ms: u64,
        gain_db: f64,
        format: MediaFormat,
        cancel: CancellationToken,
        stream_buf: Option<Arc<GrowableStreamBuffer>>,
    ) -> Result<()> {
        if self.state() == PlaybackState::Playing {
            self.arm_fade_out_brief();
        }

        let (handle, rt_slot) = self.spawn_decoder_pipeline(
            track_id,
            input,
            ext_hint,
            duration_ms,
            gain_db,
            format.clone(),
            cancel,
            stream_buf,
        )?;

        {
            let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
            if let Some(old) = g.cur.replace(handle) {
                old.kill();
            }
            if let Some(old_next) = g.next.take() {
                old_next.kill();
            }
            g.last_error = None;
            g.format = Some(format);
            let _ = g.cmd_tx.try_push(RtCommand::SwapCurrent(Box::new(rt_slot)));
            let _ = g.cmd_tx.try_push(RtCommand::ClearFadeOut);
            let _ = g.cmd_tx.try_push(RtCommand::TriggerFadeIn);
        }

        self.shared.played_frames.store(0, Ordering::Release);
        self.shared
            .duration_ms
            .store(duration_ms, Ordering::Release);
        self.set_state(PlaybackState::Loading);
        self.ensure_supervisor_running();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn install_preload(
        &self,
        track_id: String,
        input: MediaInput,
        ext_hint: Option<String>,
        duration_ms: u64,
        gain_db: f64,
        format: MediaFormat,
        cancel: CancellationToken,
        stream_buf: Option<Arc<GrowableStreamBuffer>>,
    ) -> Result<()> {
        let (handle, rt_slot) = self.spawn_decoder_pipeline(
            track_id,
            input,
            ext_hint,
            duration_ms,
            gain_db,
            format,
            cancel,
            stream_buf,
        )?;

        let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
        if let Some(old_next) = g.next.replace(handle) {
            old_next.kill();
        }
        let _ = g
            .cmd_tx
            .try_push(RtCommand::SetPreload(Some(Box::new(rt_slot))));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_decoder_pipeline(
        &self,
        track_id: String,
        input: MediaInput,
        ext_hint: Option<String>,
        duration_ms: u64,
        gain_db: f64,
        format: MediaFormat,
        cancel: CancellationToken,
        stream_buf: Option<Arc<GrowableStreamBuffer>>,
    ) -> Result<(TrackHandle, RtTrackSlot)> {
        let sr = self.sample_rate().max(8000);
        // ~4 seconds of interleaved stereo f32 samples in the SPSC ring buffer.
        let ring_cap_samples = (sr as usize) * 2 * 4;
        let (prod, cons) = HeapRb::<f32>::new(ring_cap_samples).split();

        let eof = Arc::new(AtomicBool::new(false));
        let decoded_frames = Arc::new(AtomicU64::new(0));
        let ring_buffered_samples = Arc::new(AtomicU64::new(0));
        let seek_target_ms = Arc::new(AtomicI64::new(-1));
        let seek_pending = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));
        let error = Arc::new(Mutex::new(None));

        let dec_eof = eof.clone();
        let dec_frames = decoded_frames.clone();
        let dec_buffered = ring_buffered_samples.clone();
        let dec_seek_ms = seek_target_ms.clone();
        let dec_seek_pending = seek_pending.clone();
        let dec_wake = wake.clone();
        let dec_cancel = cancel.clone();
        let dec_err = error.clone();
        let dec_shared_dur = self.shared.clone();
        let dec_tid = track_id.clone();

        thread::Builder::new()
            .name(format!("deezrs-dec-{dec_tid}"))
            .spawn(move || {
                decoder_thread_loop(
                    input,
                    ext_hint.as_deref(),
                    sr,
                    duration_ms,
                    prod,
                    dec_eof,
                    dec_frames,
                    dec_buffered,
                    dec_seek_ms,
                    dec_seek_pending,
                    dec_wake,
                    dec_cancel,
                    dec_err,
                    dec_shared_dur,
                );
            })
            .map_err(|e| AudioError::Decode(format!("spawn decoder thread: {e}")))?;

        let handle = TrackHandle {
            track_id: track_id.clone(),
            format,
            eof: eof.clone(),
            decoded_frames,
            ring_buffered_samples: ring_buffered_samples.clone(),
            seek_target_ms,
            seek_pending: seek_pending.clone(),
            wake,
            cancel,
            stream_buf,
            error,
        };

        let rt_slot = RtTrackSlot {
            track_id,
            duration_ms,
            replay_gain: replay_gain_factor(gain_db),
            cons,
            eof,
            seek_pending,
            ring_buffered_samples,
            xfade_consumed_frames: 0,
        };

        Ok((handle, rt_slot))
    }

    fn update_eq<F: FnOnce(EqConfig) -> EqConfig>(&self, f: F) {
        let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
        let next = f(g.eq_cfg);
        g.eq_cfg = next;
        let _ = g.cmd_tx.try_push(RtCommand::UpdateEq(next));
    }

    fn set_state(&self, next: PlaybackState) {
        self.shared.state.store(next as u8, Ordering::Release);
        let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
        if g.last_reported_state != next {
            g.last_reported_state = next;
            let _ = self.events.send(AudioEvent::StateChanged(next));
        }
    }

    fn arm_fade_out_brief(&self) {
        {
            let mut g = self.ctrl.lock().expect("ctrl lock poisoned");
            self.shared.fade_out_done.store(false, Ordering::Release);
            let _ = g.cmd_tx.try_push(RtCommand::TriggerFadeOut);
        }
        // Wait briefly (bounded at 30ms) so hardware callbacks complete the 12ms down-ramp.
        let deadline = Instant::now() + Duration::from_millis(30);
        while !self.shared.fade_out_done.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.stop();
        self.output.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn decoder_thread_loop(
    input: MediaInput,
    ext_hint: Option<&str>,
    target_sr: u32,
    hinted_duration_ms: u64,
    mut prod: HeapProd<f32>,
    eof: Arc<AtomicBool>,
    decoded_frames: Arc<AtomicU64>,
    ring_buffered_samples: Arc<AtomicU64>,
    seek_target_ms: Arc<AtomicI64>,
    seek_pending: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    cancel: CancellationToken,
    error: Arc<Mutex<Option<String>>>,
    shared: Arc<SharedAtomics>,
) {
    let mut decoder = match SymphoniaDecoder::open(Box::new(input), ext_hint, target_sr) {
        Ok(d) => d,
        Err(e) => {
            warn!(error = %e, "failed to open audio decoder");
            *error.lock().expect("err lock poisoned") = Some(e.to_string());
            eof.store(true, Ordering::Release);
            return;
        }
    };

    if hinted_duration_ms == 0
        && let Some(dur) = decoder.duration_ms()
    {
        shared.duration_ms.store(dur, Ordering::Relaxed);
    }

    let mut pcm_buf = Vec::with_capacity(8192);

    loop {
        if cancel.is_cancelled() {
            return;
        }

        // Handle pending seek request before decoding more packets.
        let seek_ms = seek_target_ms.swap(-1, Ordering::AcqRel);
        if seek_ms >= 0 {
            match decoder.seek_ms(seek_ms as u64) {
                Ok(_) => {
                    eof.store(false, Ordering::Release);
                }
                Err(e) => {
                    warn!(seek_ms, error = %e, "seek failed");
                }
            }
            seek_pending.store(false, Ordering::Release);
        }

        pcm_buf.clear();
        match decoder.decode_next(&mut pcm_buf) {
            Ok(DecodeStatus::Frames(frames)) => {
                decoded_frames.fetch_add(frames as u64, Ordering::Relaxed);
                let mut offset = 0usize;
                while offset < pcm_buf.len() {
                    if cancel.is_cancelled() {
                        return;
                    }
                    if seek_target_ms.load(Ordering::Acquire) >= 0 {
                        break;
                    }
                    let pushed = prod.push_slice(&pcm_buf[offset..]);
                    if pushed > 0 {
                        ring_buffered_samples.fetch_add(pushed as u64, Ordering::Relaxed);
                        offset += pushed;
                    } else {
                        // Ring is full: wait briefly for the RT callback to drain space.
                        let (lock, cv) = &*wake;
                        let g = lock.lock().expect("wake lock poisoned");
                        let _ = cv.wait_timeout(g, Duration::from_millis(5));
                    }
                }
            }
            Ok(DecodeStatus::Eof) => {
                eof.store(true, Ordering::Release);
                // Park so a seek back into a finished track can still wake the decoder.
                let (lock, cv) = &*wake;
                let mut g = lock.lock().expect("wake lock poisoned");
                while !cancel.is_cancelled() && seek_target_ms.load(Ordering::Acquire) < 0 {
                    let (ng, _) = cv
                        .wait_timeout(g, Duration::from_millis(50))
                        .expect("wake lock poisoned");
                    g = ng;
                }
            }
            Err(e) => {
                warn!(error = %e, "decoder error");
                *error.lock().expect("err lock poisoned") = Some(e.to_string());
                eof.store(true, Ordering::Release);
                return;
            }
        }
    }
}

fn poll_supervisor(
    shared: &Arc<SharedAtomics>,
    ctrl: &Arc<Mutex<PlayerControlState>>,
    events: &broadcast::Sender<AudioEvent>,
    now: Instant,
) {
    let mut g = ctrl.lock().expect("ctrl lock poisoned");

    // 1. Evaluate sleep timer (duration fade-out & expiry).
    match g.sleep_timer.evaluate_at(now) {
        SleepTick::Active { gain, .. } => {
            shared
                .sleep_gain_bits
                .store(gain.to_bits(), Ordering::Release);
        }
        SleepTick::Expired => {
            if shared.state() == PlaybackState::Playing {
                shared
                    .state
                    .store(PlaybackState::Paused as u8, Ordering::Release);
                g.last_reported_state = PlaybackState::Paused;
                let _ = events.send(AudioEvent::StateChanged(PlaybackState::Paused));
            }
            g.sleep_timer.cancel();
            shared.sleep_eot.store(false, Ordering::Release);
            shared
                .sleep_gain_bits
                .store(1.0_f32.to_bits(), Ordering::Release);
        }
        SleepTick::Inactive => {}
    }

    // 2. Drain notices produced by the RT callback.
    while let Some(notice) = g.notice_rx.try_pop() {
        match notice {
            RtNotice::GaplessTransitioned {
                to_track_id,
                duration_ms,
            } => {
                if let Some(old_cur) = g.cur.take() {
                    old_cur.kill();
                }
                g.cur = g.next.take();
                if let Some(ref c) = g.cur {
                    g.format = Some(c.format.clone());
                }
                shared.duration_ms.store(duration_ms, Ordering::Release);
                let _ = events.send(AudioEvent::PreloadedTransitioned {
                    track_id: to_track_id,
                });
            }
            RtNotice::TrackDrained {
                track_id,
                stopped_by_sleep_eot,
            } => {
                let mut err_msg: Option<String> = None;
                let mut zero_decoded = false;
                if let Some(old_cur) = g.cur.take() {
                    err_msg = old_cur.error.lock().expect("err lock poisoned").clone();
                    zero_decoded = old_cur.decoded_frames.load(Ordering::Relaxed) == 0;
                    old_cur.kill();
                }
                if let Some(old_next) = g.next.take() {
                    old_next.kill();
                }

                if stopped_by_sleep_eot {
                    g.sleep_timer.cancel();
                    shared.sleep_eot.store(false, Ordering::Release);
                    shared
                        .state
                        .store(PlaybackState::Stopped as u8, Ordering::Release);
                    g.last_reported_state = PlaybackState::Stopped;
                    let _ = events.send(AudioEvent::StateChanged(PlaybackState::Stopped));
                } else if let Some(err) = err_msg
                    && zero_decoded
                {
                    g.last_error = Some(err.clone());
                    shared
                        .state
                        .store(PlaybackState::Errored as u8, Ordering::Release);
                    g.last_reported_state = PlaybackState::Errored;
                    let _ = events.send(AudioEvent::Error(err));
                    let _ = events.send(AudioEvent::StateChanged(PlaybackState::Errored));
                } else {
                    shared
                        .state
                        .store(PlaybackState::Stopped as u8, Ordering::Release);
                    g.last_reported_state = PlaybackState::Stopped;
                    let _ = events.send(AudioEvent::StateChanged(PlaybackState::Stopped));
                    let _ = events.send(AudioEvent::TrackFinished { track_id });
                }
            }
        }
    }

    // 3. Prebuffer gate: promote Loading -> Playing once ~0.5s buffered OR track reached EOF.
    let sr = shared.sample_rate.load(Ordering::Relaxed).max(1) as u64;
    let prebuffer_samples = sr; // 0.5s stereo f32 (sr/2 frames * 2 channels)
    if shared.state() == PlaybackState::Loading
        && let Some(ref cur) = g.cur
    {
        let buffered = cur.ring_buffered_samples.load(Ordering::Relaxed);
        let at_eof = cur.eof.load(Ordering::Acquire);
        if buffered >= prebuffer_samples || at_eof {
            // If decoder errored immediately with 0 frames, transition to Errored.
            let zero = cur.decoded_frames.load(Ordering::Relaxed) == 0;
            let err_opt = cur.error.lock().expect("err lock poisoned").clone();
            if at_eof && zero && let Some(err) = err_opt {
                g.last_error = Some(err.clone());
                shared
                    .state
                    .store(PlaybackState::Errored as u8, Ordering::Release);
                g.last_reported_state = PlaybackState::Errored;
                let _ = events.send(AudioEvent::Error(err));
                let _ = events.send(AudioEvent::StateChanged(PlaybackState::Errored));
            } else {
                shared
                    .state
                    .store(PlaybackState::Playing as u8, Ordering::Release);
                g.last_reported_state = PlaybackState::Playing;
                let _ = events.send(AudioEvent::StateChanged(PlaybackState::Playing));
            }
        }
    }

    // 4. Emit PositionTick roughly every 200ms while playing.
    if shared.state() == PlaybackState::Playing
        && now.duration_since(g.last_position_tick) >= Duration::from_millis(200)
    {
        g.last_position_tick = now;
        let frames = shared.played_frames.load(Ordering::Relaxed);
        let position_ms = (frames * 1000) / sr;
        let duration_ms = shared.duration_ms.load(Ordering::Relaxed);
        let _ = events.send(AudioEvent::PositionTick {
            position_ms,
            duration_ms,
        });
    }
}
