//! Cross-platform `cpal 0.18.2` audio output manager + headless `NullOutput`.
//!
//! - Enumerates devices (`devices()`), supports live switching (`set_device`),
//!   exposes `suspend(bool)` (future-mobile ready for phone-call / audio-focus
//!   interruptions without tearing down decoder/ring state), and reports
//!   device-lost events via callback.
//! - Uses a dedicated output-control thread to own the `!Send` `cpal::Stream`,
//!   keeping `CpalOutput` cleanly `Send + Sync`.
//! - Transfers the RT render callback via a `ReturnOnDrop` slot so the audio
//!   callback itself is 100% lock-free, allocation-free, and zero-`unsafe`.

use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use tracing::{info, warn};

use crate::error::{AudioError, Result};

/// Default pipeline sample rate when no hardware device dictates otherwise.
pub const DEFAULT_SAMPLE_RATE: u32 = 44_100;

/// Selectable audio output device (`id == ""` represents the system default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Real-time stereo `f32` render callback invoked by the audio output backend.
///
/// Implementations MUST be lock-free and allocation-free.
pub type RenderCallback = Box<dyn FnMut(&mut [f32]) + Send + 'static>;

/// Callback invoked when the active output device disconnects or fails.
pub type DeviceLostCallback = Arc<dyn Fn(String) + Send + Sync + 'static>;

/// Platform audio output abstraction implemented by [`CpalOutput`] and [`NullOutput`].
pub trait AudioOutput: Send + Sync {
    /// Active output sample rate in Hz (e.g. `44100` or `48000`).
    fn sample_rate(&self) -> u32;

    /// Start pulling interleaved stereo `f32` audio through `callback`.
    fn start(&self, callback: RenderCallback) -> Result<()>;

    /// Enumerate available output devices (always includes the system default entry).
    fn devices(&self) -> Result<Vec<AudioDevice>>;

    /// Switch to the output device matching `device_id` (`None` = system default).
    fn set_device(&self, device_id: Option<String>) -> Result<()>;

    /// Currently selected device ID (`None` = system default).
    fn current_device(&self) -> Option<String>;

    /// Release (`true`) or restore (`false`) the OS audio stream without tearing down
    /// the render callback or playback state (used for mobile audio-focus / calls).
    fn suspend(&self, suspended: bool) -> Result<()>;

    /// True if output is currently suspended.
    fn is_suspended(&self) -> bool;

    /// Register a callback invoked when the output device is lost/disconnected.
    fn set_device_lost_handler(&self, handler: DeviceLostCallback);

    /// Shut down the output stream cleanly.
    fn close(&self);
}

// =============================================================================
// ReturnOnDrop helper (preserves RT callback across stream rebuilds with zero unsafe)
// =============================================================================

struct ReturnOnDrop {
    cb: Option<RenderCallback>,
    slot: Arc<Mutex<Option<RenderCallback>>>,
}

impl ReturnOnDrop {
    fn new(cb: RenderCallback, slot: Arc<Mutex<Option<RenderCallback>>>) -> Self {
        Self {
            cb: Some(cb),
            slot,
        }
    }

    #[inline]
    fn call(&mut self, buf: &mut [f32]) {
        if let Some(ref mut cb) = self.cb {
            cb(buf);
        }
    }
}

impl Drop for ReturnOnDrop {
    fn drop(&mut self) {
        if let Some(cb) = self.cb.take()
            && let Ok(mut guard) = self.slot.lock()
        {
            *guard = Some(cb);
        }
    }
}

// =============================================================================
// CpalOutput (CoreAudio, ALSA/PipeWire, WASAPI, future Android AAudio)
// =============================================================================

enum OutputCmd {
    Start {
        callback: RenderCallback,
        reply: mpsc::Sender<Result<()>>,
    },
    SetDevice {
        device_id: Option<String>,
        reply: mpsc::Sender<Result<()>>,
    },
    Suspend {
        suspended: bool,
        reply: mpsc::Sender<Result<()>>,
    },
    Close {
        reply: mpsc::Sender<()>,
    },
}

/// Cross-platform hardware audio output powered by `cpal 0.18.2`.
pub struct CpalOutput {
    tx: mpsc::Sender<OutputCmd>,
    sample_rate: u32,
    current_device: Arc<Mutex<Option<String>>>,
    suspended: Arc<std::sync::atomic::AtomicBool>,
    lost_handler: Arc<Mutex<Option<DeviceLostCallback>>>,
}

impl CpalOutput {
    /// Initialize the default `cpal` host and determine the active output sample rate.
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let default_rate = host
            .default_output_device()
            .and_then(|d| d.default_output_config().ok())
            .map(|c| c.sample_rate())
            .unwrap_or(DEFAULT_SAMPLE_RATE);

        let (tx, rx) = mpsc::channel::<OutputCmd>();
        let current_device = Arc::new(Mutex::new(None));
        let suspended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost_handler: Arc<Mutex<Option<DeviceLostCallback>>> = Arc::new(Mutex::new(None));

        let cur_dev_thread = current_device.clone();
        let susp_thread = suspended.clone();
        let lost_thread = lost_handler.clone();

        thread::Builder::new()
            .name("deezrs-cpal-output".to_string())
            .spawn(move || {
                cpal_output_thread(rx, default_rate, cur_dev_thread, susp_thread, lost_thread);
            })
            .map_err(|e| AudioError::Output(format!("spawn cpal thread: {e}")))?;

        Ok(Self {
            tx,
            sample_rate: default_rate,
            current_device,
            suspended,
            lost_handler,
        })
    }
}

impl AudioOutput for CpalOutput {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn start(&self, callback: RenderCallback) -> Result<()> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(OutputCmd::Start { callback, reply })
            .map_err(|_| AudioError::Output("output thread closed".into()))?;
        rx.recv()
            .map_err(|_| AudioError::Output("output thread dropped reply".into()))?
    }

    fn devices(&self) -> Result<Vec<AudioDevice>> {
        let host = cpal::default_host();
        let default_id = host
            .default_output_device()
            .and_then(|d| d.id().ok())
            .map(|id| id.to_string());

        let mut out = vec![AudioDevice {
            id: String::new(),
            name: "System Default".to_string(),
            is_default: true,
        }];

        if let Ok(devs) = host.output_devices() {
            for dev in devs {
                let id = match dev.id() {
                    Ok(i) => i.to_string(),
                    Err(_) => continue,
                };
                let name = dev
                    .description()
                    .map(|d| d.name().to_string())
                    .unwrap_or_else(|_| dev.to_string());
                let is_default = default_id.as_deref() == Some(id.as_str());
                out.push(AudioDevice {
                    id,
                    name,
                    is_default,
                });
            }
        }
        Ok(out)
    }

    fn set_device(&self, device_id: Option<String>) -> Result<()> {
        let normalized = device_id.filter(|s| !s.trim().is_empty());
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(OutputCmd::SetDevice {
                device_id: normalized,
                reply,
            })
            .map_err(|_| AudioError::Output("output thread closed".into()))?;
        rx.recv()
            .map_err(|_| AudioError::Output("output thread dropped reply".into()))?
    }

    fn current_device(&self) -> Option<String> {
        self.current_device
            .lock()
            .expect("device lock poisoned")
            .clone()
    }

    fn suspend(&self, suspended: bool) -> Result<()> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(OutputCmd::Suspend { suspended, reply })
            .map_err(|_| AudioError::Output("output thread closed".into()))?;
        rx.recv()
            .map_err(|_| AudioError::Output("output thread dropped reply".into()))?
    }

    fn is_suspended(&self) -> bool {
        self.suspended.load(std::sync::atomic::Ordering::Acquire)
    }

    fn set_device_lost_handler(&self, handler: DeviceLostCallback) {
        *self.lost_handler.lock().expect("lost handler lock poisoned") = Some(handler);
    }

    fn close(&self) {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(OutputCmd::Close { reply }).is_ok() {
            let _ = rx.recv();
        }
    }
}

impl Drop for CpalOutput {
    fn drop(&mut self) {
        self.close();
    }
}

fn cpal_output_thread(
    rx: mpsc::Receiver<OutputCmd>,
    target_rate: u32,
    current_device: Arc<Mutex<Option<String>>>,
    suspended_flag: Arc<std::sync::atomic::AtomicBool>,
    lost_handler: Arc<Mutex<Option<DeviceLostCallback>>>,
) {
    let host = cpal::default_host();
    let cb_slot: Arc<Mutex<Option<RenderCallback>>> = Arc::new(Mutex::new(None));
    let mut active_stream: Option<Stream> = None;
    let mut selected_id: Option<String> = None;
    let mut is_suspended = false;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            OutputCmd::Start { callback, reply } => {
                drop(active_stream.take());
                *cb_slot.lock().expect("cb_slot poisoned") = Some(callback);
                let res = if is_suspended {
                    Ok(())
                } else {
                    open_cpal_stream(
                        &host,
                        selected_id.as_deref(),
                        target_rate,
                        &cb_slot,
                        &lost_handler,
                    )
                    .map(|s| {
                        active_stream = Some(s);
                    })
                };
                let _ = reply.send(res);
            }
            OutputCmd::SetDevice { device_id, reply } => {
                selected_id = device_id.clone();
                *current_device.lock().expect("device lock poisoned") = device_id;
                drop(active_stream.take());
                let res = if is_suspended {
                    Ok(())
                } else {
                    open_cpal_stream(
                        &host,
                        selected_id.as_deref(),
                        target_rate,
                        &cb_slot,
                        &lost_handler,
                    )
                    .map(|s| {
                        active_stream = Some(s);
                    })
                };
                let _ = reply.send(res);
            }
            OutputCmd::Suspend { suspended, reply } => {
                if suspended == is_suspended {
                    let _ = reply.send(Ok(()));
                    continue;
                }
                is_suspended = suspended;
                suspended_flag.store(suspended, std::sync::atomic::Ordering::Release);
                if suspended {
                    // Drop stream (releasing OS audio session); ReturnOnDrop puts callback back in cb_slot.
                    drop(active_stream.take());
                    let _ = reply.send(Ok(()));
                } else {
                    let res = open_cpal_stream(
                        &host,
                        selected_id.as_deref(),
                        target_rate,
                        &cb_slot,
                        &lost_handler,
                    )
                    .map(|s| {
                        active_stream = Some(s);
                    });
                    let _ = reply.send(res);
                }
            }
            OutputCmd::Close { reply } => {
                drop(active_stream.take());
                let _ = reply.send(());
                break;
            }
        }
    }
}

fn find_cpal_device(host: &cpal::Host, device_id: Option<&str>) -> Result<Device> {
    if let Some(wanted) = device_id
        && !wanted.is_empty()
        && let Ok(devs) = host.output_devices()
    {
        for dev in devs {
            if dev.id().ok().map(|i| i.to_string()).as_deref() == Some(wanted) {
                return Ok(dev);
            }
        }
        warn!(device_id = wanted, "requested output device not found; falling back to default");
    }
    host.default_output_device()
        .ok_or_else(|| AudioError::Output("no default audio output device available".into()))
}

fn open_cpal_stream(
    host: &cpal::Host,
    device_id: Option<&str>,
    target_rate: u32,
    cb_slot: &Arc<Mutex<Option<RenderCallback>>>,
    lost_handler: &Arc<Mutex<Option<DeviceLostCallback>>>,
) -> Result<Stream> {
    let cb = cb_slot
        .lock()
        .expect("cb_slot poisoned")
        .take()
        .ok_or_else(|| AudioError::Output("no render callback registered".into()))?;

    let device = match find_cpal_device(host, device_id) {
        Ok(d) => d,
        Err(e) => {
            *cb_slot.lock().expect("cb_slot poisoned") = Some(cb);
            return Err(e);
        }
    };

    let default_cfg = match device.default_output_config() {
        Ok(c) => c,
        Err(e) => {
            *cb_slot.lock().expect("cb_slot poisoned") = Some(cb);
            return Err(AudioError::Output(format!("default output config: {e}")));
        }
    };

    let sample_format = default_cfg.sample_format();
    let channels = default_cfg.channels().max(1);
    let config = StreamConfig {
        channels,
        sample_rate: target_rate,
        buffer_size: cpal::BufferSize::Default,
    };

    let mut guard = ReturnOnDrop::new(cb, cb_slot.clone());
    let lost_ref = lost_handler.clone();
    let err_fn = move |err: cpal::Error| {
        warn!(error = %err, "cpal output stream error");
        if let Ok(g) = lost_ref.lock()
            && let Some(ref h) = *g
        {
            h(err.to_string());
        }
    };

    // Preallocated scratch for non-stereo / non-f32 device adaptation (RT allocation-free).
    let mut stereo_scratch = vec![0.0_f32; 8192];

    let stream = match sample_format {
        SampleFormat::F32 => device.build_output_stream(
            config,
            move |out: &mut [f32], _| {
                render_into_channels(out, channels as usize, &mut stereo_scratch, &mut guard);
            },
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_output_stream(
            config,
            move |out: &mut [i16], _| {
                let frames = out.len() / (channels as usize);
                let needed = frames * 2;
                if stereo_scratch.len() < needed {
                    for s in out.iter_mut() {
                        *s = 0;
                    }
                    return;
                }
                let slice = &mut stereo_scratch[..needed];
                slice.fill(0.0);
                guard.call(slice);
                write_stereo_to_i16(slice, out, channels as usize);
            },
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_output_stream(
            config,
            move |out: &mut [u16], _| {
                let frames = out.len() / (channels as usize);
                let needed = frames * 2;
                if stereo_scratch.len() < needed {
                    for s in out.iter_mut() {
                        *s = u16::MAX / 2;
                    }
                    return;
                }
                let slice = &mut stereo_scratch[..needed];
                slice.fill(0.0);
                guard.call(slice);
                write_stereo_to_u16(slice, out, channels as usize);
            },
            err_fn,
            None,
        ),
        other => {
            return Err(AudioError::Output(format!(
                "unsupported cpal sample format {other:?}"
            )));
        }
    }
    .map_err(|e| AudioError::Output(format!("build cpal output stream: {e}")))?;

    stream
        .play()
        .map_err(|e| AudioError::Output(format!("play cpal stream: {e}")))?;

    info!(sample_rate = target_rate, channels, "started cpal output stream");
    Ok(stream)
}

#[inline]
fn render_into_channels(
    out: &mut [f32],
    channels: usize,
    scratch: &mut [f32],
    guard: &mut ReturnOnDrop,
) {
    if channels == 2 {
        out.fill(0.0);
        guard.call(out);
        return;
    }
    let frames = out.len() / channels.max(1);
    let needed = frames * 2;
    if scratch.len() < needed {
        out.fill(0.0);
        return;
    }
    let slice = &mut scratch[..needed];
    slice.fill(0.0);
    guard.call(slice);
    for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
        let l = slice[i * 2];
        let r = slice[i * 2 + 1];
        if channels == 1 {
            frame[0] = (l + r) * 0.5;
        } else {
            frame[0] = l;
            frame[1] = r;
            for extra in &mut frame[2..] {
                *extra = 0.0;
            }
        }
    }
}

#[inline]
fn write_stereo_to_i16(stereo: &[f32], out: &mut [i16], channels: usize) {
    for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
        let l = (stereo[i * 2].clamp(-1.0, 1.0) * 32767.0) as i16;
        let r = (stereo[i * 2 + 1].clamp(-1.0, 1.0) * 32767.0) as i16;
        if channels == 1 {
            frame[0] = (((l as i32) + (r as i32)) / 2) as i16;
        } else {
            frame[0] = l;
            frame[1] = r;
            for extra in &mut frame[2..] {
                *extra = 0;
            }
        }
    }
}

#[inline]
fn write_stereo_to_u16(stereo: &[f32], out: &mut [u16], channels: usize) {
    for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
        let l = ((stereo[i * 2].clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
        let r = ((stereo[i * 2 + 1].clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
        if channels == 1 {
            frame[0] = (((l as u32) + (r as u32)) / 2) as u16;
        } else {
            frame[0] = l;
            frame[1] = r;
            for extra in &mut frame[2..] {
                *extra = 32768;
            }
        }
    }
}

// =============================================================================
// NullOutput (Deterministic Headless Test Sink)
// =============================================================================

/// Headless audio output sink for deterministic unit & CI tests.
///
/// Never touches OS audio hardware; tests pull exact frame blocks synchronously
/// via [`NullOutput::pump_frames`].
pub struct NullOutput {
    sample_rate: u32,
    callback: Mutex<Option<RenderCallback>>,
    current_device: Mutex<Option<String>>,
    suspended: std::sync::atomic::AtomicBool,
    lost_handler: Mutex<Option<DeviceLostCallback>>,
}

impl NullOutput {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8000),
            callback: Mutex::new(None),
            current_device: Mutex::new(None),
            suspended: std::sync::atomic::AtomicBool::new(false),
            lost_handler: Mutex::new(None),
        }
    }

    /// Synchronously render `frames` stereo frames (`frames * 2` `f32` samples)
    /// through the registered render callback. Returns silence while suspended.
    pub fn pump_frames(&self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0_f32; frames * 2];
        if self.is_suspended() {
            return out;
        }
        if let Some(ref mut cb) = *self.callback.lock().expect("null callback lock poisoned") {
            cb(&mut out);
        }
        out
    }

    /// Simulate a hardware device disconnect for testing `AudioEvent::DeviceLost`.
    pub fn simulate_device_lost(&self, reason: impl Into<String>) {
        if let Some(ref h) = *self.lost_handler.lock().expect("null lost lock poisoned") {
            h(reason.into());
        }
    }
}

impl AudioOutput for NullOutput {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn start(&self, callback: RenderCallback) -> Result<()> {
        *self.callback.lock().expect("null callback lock poisoned") = Some(callback);
        Ok(())
    }

    fn devices(&self) -> Result<Vec<AudioDevice>> {
        Ok(vec![
            AudioDevice {
                id: String::new(),
                name: "System Default".to_string(),
                is_default: true,
            },
            AudioDevice {
                id: "null-sink-0".to_string(),
                name: "Null Test Sink".to_string(),
                is_default: false,
            },
        ])
    }

    fn set_device(&self, device_id: Option<String>) -> Result<()> {
        *self.current_device.lock().expect("null device lock poisoned") =
            device_id.filter(|s| !s.trim().is_empty());
        Ok(())
    }

    fn current_device(&self) -> Option<String> {
        self.current_device
            .lock()
            .expect("null device lock poisoned")
            .clone()
    }

    fn suspend(&self, suspended: bool) -> Result<()> {
        self.suspended
            .store(suspended, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn is_suspended(&self) -> bool {
        self.suspended.load(std::sync::atomic::Ordering::Acquire)
    }

    fn set_device_lost_handler(&self, handler: DeviceLostCallback) {
        *self.lost_handler.lock().expect("null lost lock poisoned") = Some(handler);
    }

    fn close(&self) {
        self.callback.lock().expect("null callback lock poisoned").take();
    }
}
