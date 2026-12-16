# Pure-Rust Audio Engine (`crates/deezer-audio`)

**Files:** `crates/deezer-audio/src/{stream_source,decoder,dsp,output,player,error}.rs`

Pure-Rust streaming, decoding (`MP3` / `FLAC` / 24-bit `FLAC_24`), real-time DSP, and cross-platform playback engine strictly decoupled from GPUI and Connect.

## Pipeline

`CDN HTTPS / MediaCache / Local File` -> `GrowableStreamBuffer` + `ProgressiveStreamSource` -> `SymphoniaDecoder` (`rubato` resampler) -> lock-free SPSC `ringbuf::HeapRb<f32>` (~4 s) -> `RtAudioEngine` (RT callback, zero alloc / zero lock) -> `cpal 0.18` (or `NullOutput`).

## Modules

- **`stream_source.rs`**: `GrowableStreamBuffer` (clears and shrinks its heap buffer immediately on `abort()`) + `ProgressiveStreamSource` (`symphonia::core::io::MediaSource`, full backward/forward/end seeking), `CachedDecryptingSource` (lazy 2 KiB Blowfish stripe window for `MediaCache` hits without buffering full tracks in RAM), `MediaInput::open_local_file` (Deemix `.mp3`/`.flac` playback), and `feed_stream_plan` (HTTP `Range` + `If-Range` resume, `403`/`410` URL refresh, `StripeDecryptor`, `CacheWriter` tee).
- **`decoder.rs`**: `SymphoniaDecoder` supporting `MP3`, `FLAC`, and 24-bit/192 kHz `FLAC_24`, normalizing to interleaved `f32` stereo `[-1.0, 1.0]`, resampling via `rubato::FftFixedInOut` when source rate differs from device rate, and supporting millisecond `seek_ms`.
- **`dsp.rs`**: Lock-free, allocation-free RT processing:
  - 10-band ISO octave RBJ peaking biquad EQ (`31.5 Hz .. 16 kHz`, ±12 dB, 10 built-in presets + custom, `Copy` snapshot delivered via SPSC ring).
  - Independent stereo-to-mono downmix, ReplayGain (`10^(gain_db/20)` clamped to `[0, 1]`), cubic volume taper, 12 ms `AntiClickRamp`, gapless & crossfade (`0..=12000 ms`) mixer, and `SleepTimer` (8 s fade-out or end-of-track).
- **`output.rs`**: `AudioOutput` trait implemented by `CpalOutput` (dedicated thread owning `!Send` `cpal::Stream`, `ReturnOnDrop` preserving RT state across `set_device` / `suspend(bool)` mobile audio-focus hook, device-lost callback) and `NullOutput` (deterministic headless sink).
- **`player.rs`**: Non-blocking `AudioPlayer` actor with `tokio::sync::broadcast::Receiver<AudioEvent>` (`StateChanged`, `PositionTick`, `TrackFinished`, `PreloadedTransitioned`, `DeviceLost`, `Error`).
