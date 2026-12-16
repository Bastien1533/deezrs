//! Pure-Rust Symphonia MP3 / FLAC / `FLAC_24` decoder with `rubato` resampling
//! to the active output sample rate.

use rubato::{FftFixedInOut, Resampler};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};
use tracing::debug;

use crate::error::{AudioError, Result};

/// Status returned by [`SymphoniaDecoder::decode_next`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeStatus {
    /// Decoded `frames` stereo `f32` frames (`frames * 2` samples) into the output buffer.
    Frames(usize),
    /// Reached end of stream (all residual resampler frames flushed).
    Eof,
}

/// Pure-Rust MP3 / FLAC / 24-bit `FLAC_24` decoder producing interleaved `f32`
/// stereo samples at `target_sample_rate`.
pub struct SymphoniaDecoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    source_sample_rate: u32,
    target_sample_rate: u32,
    source_channels: usize,
    time_base: Option<TimeBase>,
    duration_ms: Option<u64>,

    // Reusable scratch buffer for decoded interleaved samples before stereo conversion.
    raw_interleaved: Vec<f32>,

    // Optional synchronous FFT resampler when `source_sample_rate != target_sample_rate`.
    resampler: Option<StereoResampler>,
    eof_reached: bool,
}

struct StereoResampler {
    inner: FftFixedInOut<f32>,
    in_left: Vec<f32>,
    in_right: Vec<f32>,
    chunk_in: usize,
    flushed: bool,
}

impl StereoResampler {
    fn new(source_rate: u32, target_rate: u32) -> Result<Self> {
        let inner = FftFixedInOut::<f32>::new(source_rate as usize, target_rate as usize, 1024, 2)
            .map_err(|e| AudioError::Resample(format!("init resampler {source_rate}->{target_rate}: {e}")))?;
        let chunk_in = inner.input_frames_max();
        Ok(Self {
            inner,
            in_left: Vec::with_capacity(chunk_in * 2),
            in_right: Vec::with_capacity(chunk_in * 2),
            chunk_in,
            flushed: false,
        })
    }

    fn reset(&mut self) {
        self.inner.reset();
        self.in_left.clear();
        self.in_right.clear();
        self.flushed = false;
    }

    fn push_interleaved(&mut self, stereo: &[f32], out_interleaved: &mut Vec<f32>) -> Result<usize> {
        for frame in stereo.as_chunks::<2>().0 {
            self.in_left.push(frame[0]);
            self.in_right.push(frame[1]);
        }

        let mut total_frames = 0usize;
        while self.in_left.len() >= self.chunk_in {
            let needed = self.inner.input_frames_next();
            if self.in_left.len() < needed {
                break;
            }
            let waves_in = [&self.in_left[..needed], &self.in_right[..needed]];
            let waves_out = self
                .inner
                .process(&waves_in, None)
                .map_err(|e| AudioError::Resample(format!("resample process: {e}")))?;
            self.in_left.drain(..needed);
            self.in_right.drain(..needed);

            let out_frames = waves_out[0].len();
            out_interleaved.reserve(out_frames * 2);
            for (&l, &r) in waves_out[0].iter().zip(waves_out[1].iter()) {
                out_interleaved.push(l);
                out_interleaved.push(r);
            }
            total_frames += out_frames;
        }
        Ok(total_frames)
    }

    fn flush(&mut self, out_interleaved: &mut Vec<f32>) -> Result<usize> {
        if self.flushed {
            return Ok(0);
        }
        self.flushed = true;
        if self.in_left.is_empty() {
            return Ok(0);
        }
        let needed = self.inner.input_frames_next();
        let remaining_in = self.in_left.len();
        self.in_left.resize(needed, 0.0);
        self.in_right.resize(needed, 0.0);
        let waves_in = [&self.in_left[..needed], &self.in_right[..needed]];
        let waves_out = self
            .inner
            .process(&waves_in, None)
            .map_err(|e| AudioError::Resample(format!("resample flush: {e}")))?;
        self.in_left.clear();
        self.in_right.clear();

        // Trim output proportionally to actual non-padded input frames.
        let keep = ((waves_out[0].len() * remaining_in) / needed.max(1)).min(waves_out[0].len());
        out_interleaved.reserve(keep * 2);
        for (&l, &r) in waves_out[0].iter().zip(waves_out[1].iter()).take(keep) {
            out_interleaved.push(l);
            out_interleaved.push(r);
        }
        Ok(keep)
    }
}

impl SymphoniaDecoder {
    /// Probe `source` (MP3, FLAC, or 24-bit `FLAC_24`) and initialize decoder +
    /// optional `rubato` resampler targeting `target_sample_rate`.
    pub fn open(
        source: Box<dyn MediaSource>,
        extension_hint: Option<&str>,
        target_sample_rate: u32,
    ) -> Result<Self> {
        let mut hint = Hint::new();
        if let Some(ext) = extension_hint
            && !ext.is_empty()
        {
            hint.with_extension(ext);
        }

        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let reader = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| AudioError::Decode(format!("probe audio stream: {e}")))?;

        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| AudioError::Decode("no audio track found in media".into()))?;

        let track_id = track.id;
        let time_base = track.time_base;
        let num_frames = track.num_frames;

        let audio_params = track
            .codec_params
            .as_ref()
            .and_then(|cp| cp.audio())
            .ok_or_else(|| AudioError::Decode("missing audio codec parameters".into()))?
            .clone();

        let source_sample_rate = audio_params.sample_rate.unwrap_or(target_sample_rate);
        let source_channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);

        let duration_ms = match (time_base, num_frames) {
            (Some(tb), Some(n)) => tb
                .calc_time(Timestamp::new(n as i64))
                .map(|t| t.as_millis().max(0) as u64),
            (None, Some(n)) if source_sample_rate > 0 => {
                Some((n * 1000) / (source_sample_rate as u64))
            }
            _ => None,
        };

        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| AudioError::Decode(format!("create audio decoder: {e}")))?;

        let resampler = if source_sample_rate != target_sample_rate && source_sample_rate > 0 {
            debug!(
                source_sample_rate,
                target_sample_rate, "enabling rubato resampler"
            );
            Some(StereoResampler::new(source_sample_rate, target_sample_rate)?)
        } else {
            None
        };

        Ok(Self {
            reader,
            decoder,
            track_id,
            source_sample_rate,
            target_sample_rate,
            source_channels,
            time_base,
            duration_ms,
            raw_interleaved: Vec::new(),
            resampler,
            eof_reached: false,
        })
    }

    pub fn source_sample_rate(&self) -> u32 {
        self.source_sample_rate
    }

    pub fn target_sample_rate(&self) -> u32 {
        self.target_sample_rate
    }

    pub fn source_channels(&self) -> usize {
        self.source_channels
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    /// Decode the next audio packet, appending interleaved `f32` stereo samples
    /// (at `target_sample_rate`, normalized to `[-1.0, 1.0]`) to `out`.
    pub fn decode_next(&mut self, out: &mut Vec<f32>) -> Result<DecodeStatus> {
        if self.eof_reached {
            return Ok(DecodeStatus::Eof);
        }

        loop {
            let packet = match self.reader.next_packet() {
                Ok(Some(pkt)) => pkt,
                Ok(None) => {
                    self.eof_reached = true;
                    if let Some(ref mut rs) = self.resampler {
                        let flushed = rs.flush(out)?;
                        if flushed > 0 {
                            return Ok(DecodeStatus::Frames(flushed));
                        }
                    }
                    return Ok(DecodeStatus::Eof);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymphoniaError::IoError(ref e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof_reached = true;
                    if let Some(ref mut rs) = self.resampler {
                        let flushed = rs.flush(out)?;
                        if flushed > 0 {
                            return Ok(DecodeStatus::Frames(flushed));
                        }
                    }
                    return Ok(DecodeStatus::Eof);
                }
                Err(e) => return Err(AudioError::Decode(format!("next_packet: {e}"))),
            };

            if packet.track_id != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(_)) => {
                    // Corrupt frame — skip and continue decoding (standard Symphonia guidance).
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(AudioError::Decode(format!("decode packet: {e}"))),
            };

            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }

            let ch = decoded.num_planes().max(1);
            let spec_rate = decoded.spec().rate();
            if spec_rate > 0 && spec_rate != self.source_sample_rate {
                self.source_sample_rate = spec_rate;
                self.resampler = if spec_rate != self.target_sample_rate {
                    Some(StereoResampler::new(spec_rate, self.target_sample_rate)?)
                } else {
                    None
                };
            }

            let sample_count = frames * ch;
            self.raw_interleaved.resize(sample_count, 0.0);
            decoded.copy_to_slice_interleaved(&mut self.raw_interleaved[..sample_count]);

            // Convert arbitrary channel count into interleaved stereo f32.
            let mut stereo_buf = Vec::with_capacity(frames * 2);
            match ch {
                1 => {
                    for &s in &self.raw_interleaved[..sample_count] {
                        stereo_buf.push(s);
                        stereo_buf.push(s);
                    }
                }
                2 => {
                    stereo_buf.extend_from_slice(&self.raw_interleaved[..sample_count]);
                }
                _ => {
                    for frame in self.raw_interleaved[..sample_count].chunks_exact(ch) {
                        stereo_buf.push(frame[0]);
                        stereo_buf.push(frame[1]);
                    }
                }
            }

            if let Some(ref mut rs) = self.resampler {
                let produced = rs.push_interleaved(&stereo_buf, out)?;
                if produced > 0 {
                    return Ok(DecodeStatus::Frames(produced));
                }
                // Resampler is accumulating its first FFT block; continue pulling packets.
            } else {
                out.extend_from_slice(&stereo_buf);
                return Ok(DecodeStatus::Frames(frames));
            }
        }
    }

    /// Seek to an absolute millisecond offset and reset decoder + resampler state.
    /// Returns the actual seeked position in milliseconds.
    pub fn seek_ms(&mut self, ms: u64) -> Result<u64> {
        let time = Time::from_millis_u64(ms);
        let to = SeekTo::Time {
            time,
            track_id: Some(self.track_id),
        };

        let seeked = self
            .reader
            .seek(SeekMode::Accurate, to)
            .or_else(|_| {
                self.reader.seek(
                    SeekMode::Coarse,
                    SeekTo::Time {
                        time,
                        track_id: Some(self.track_id),
                    },
                )
            })
            .map_err(|e| AudioError::Seek(format!("seek to {ms}ms: {e}")))?;

        self.decoder.reset();
        if let Some(ref mut rs) = self.resampler {
            rs.reset();
        }
        self.eof_reached = false;

        let actual_ms = if let Some(tb) = self.time_base {
            tb.calc_time(seeked.actual_ts)
                .map(|t| t.as_millis().max(0) as u64)
                .unwrap_or(ms)
        } else if self.source_sample_rate > 0 {
            ((seeked.actual_ts.get().max(0) as u64) * 1000) / (self.source_sample_rate as u64)
        } else {
            ms
        };
        Ok(actual_ms)
    }
}
