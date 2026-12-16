//! Progressive seekable `MediaSource` backed by a growable buffer fed by an
//! async HTTP Range-resuming + Blowfish `StripeDecryptor` task, with transparent
//! `MediaCache` hit/TeeWriter support and direct local-file playback.

use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use deezer_core::cache::{MediaCache, StreamMeta};
use deezer_core::crypto::{CHUNK_SIZE, StripeDecryptor};
use deezer_core::downloader::{CancellationToken, PlanRefreshFn};
use deezer_core::models::StreamPlan;
use reqwest::StatusCode;
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, USER_AGENT,
};
use symphonia::core::io::MediaSource;
use tracing::{debug, warn};

use crate::error::{AudioError, Result};

const STREAM_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

const MAX_RESUME_ATTEMPTS: usize = 3;
const MAX_REFRESH_ATTEMPTS: usize = 2;
const RESUME_BACKOFF_MS: u64 = 300;
const MIN_RESUME_PROGRESS: u64 = 64 * 1024;

#[derive(Default)]
struct BufferState {
    data: Vec<u8>,
    expected_len: Option<u64>,
    eof: bool,
    aborted: bool,
    error: Option<String>,
}

/// Thread-safe growable byte buffer shared between the async producer task
/// (HTTP/cache/decryptor) and the synchronous Symphonia decoder thread.
pub struct GrowableStreamBuffer {
    state: Mutex<BufferState>,
    cvar: Condvar,
}

impl Default for GrowableStreamBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl GrowableStreamBuffer {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BufferState::default()),
            cvar: Condvar::new(),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            state: Mutex::new(BufferState {
                data: Vec::with_capacity(cap),
                ..Default::default()
            }),
            cvar: Condvar::new(),
        }
    }

    /// Append newly available plaintext bytes and wake any blocked readers.
    pub fn append(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut g = self.state.lock().expect("stream buffer lock poisoned");
        if g.aborted {
            return;
        }
        g.data.extend_from_slice(bytes);
        self.cvar.notify_all();
    }

    /// Record the total expected stream byte length (e.g., from HTTP `Content-Length`).
    pub fn set_expected_len(&self, len: u64) {
        let mut g = self.state.lock().expect("stream buffer lock poisoned");
        g.expected_len = Some(len);
        self.cvar.notify_all();
    }

    /// Signal clean end-of-stream.
    pub fn mark_eof(&self) {
        let mut g = self.state.lock().expect("stream buffer lock poisoned");
        g.eof = true;
        g.expected_len = Some(g.data.len() as u64);
        self.cvar.notify_all();
    }

    /// Signal a fatal producer error and wake any blocked readers.
    pub fn mark_error(&self, err: impl Into<String>) {
        let mut g = self.state.lock().expect("stream buffer lock poisoned");
        g.error = Some(err.into());
        g.eof = true;
        self.cvar.notify_all();
    }

    /// Abort the stream immediately (e.g., on Stop/Skip) so blocked readers unblock at once
    /// and buffered audio bytes are released back to the allocator.
    pub fn abort(&self) {
        let mut g = self.state.lock().expect("stream buffer lock poisoned");
        g.aborted = true;
        g.eof = true;
        g.data.clear();
        g.data.shrink_to_fit();
        self.cvar.notify_all();
    }

    /// Currently allocated byte capacity of the RAM buffer.
    pub fn capacity(&self) -> usize {
        self.state
            .lock()
            .expect("stream buffer lock poisoned")
            .data
            .capacity()
    }

    /// Number of bytes buffered so far.
    pub fn len(&self) -> usize {
        self.state
            .lock()
            .expect("stream buffer lock poisoned")
            .data
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_eof(&self) -> bool {
        self.state.lock().expect("stream buffer lock poisoned").eof
    }

    pub fn is_aborted(&self) -> bool {
        self.state
            .lock()
            .expect("stream buffer lock poisoned")
            .aborted
    }

    pub fn error(&self) -> Option<String> {
        self.state
            .lock()
            .expect("stream buffer lock poisoned")
            .error
            .clone()
    }
}

/// Progressive seekable [`MediaSource`] reading from a [`GrowableStreamBuffer`].
///
/// Decoding can begin as soon as the first header bytes arrive while backward
/// and forward seeking work seamlessly (forward seeks block until the producer
/// delivers the requested offset or signals EOF).
pub struct ProgressiveStreamSource {
    buf: Arc<GrowableStreamBuffer>,
    pos: u64,
}

impl ProgressiveStreamSource {
    pub fn new(buf: Arc<GrowableStreamBuffer>) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn buffer(&self) -> &Arc<GrowableStreamBuffer> {
        &self.buf
    }
}

impl Read for ProgressiveStreamSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut g = self.buf.state.lock().expect("stream buffer lock poisoned");
        loop {
            let pos = self.pos as usize;
            if pos < g.data.len() {
                let avail = g.data.len() - pos;
                let n = avail.min(out.len());
                out[..n].copy_from_slice(&g.data[pos..pos + n]);
                self.pos += n as u64;
                return Ok(n);
            }
            if g.aborted {
                return Ok(0);
            }
            if g.eof {
                if let Some(ref msg) = g.error
                    && g.data.is_empty()
                {
                    return Err(io::Error::other(msg.clone()));
                }
                return Ok(0);
            }
            g = self.buf.cvar.wait(g).expect("stream buffer lock poisoned");
        }
    }
}

impl Seek for ProgressiveStreamSource {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let mut g = self.buf.state.lock().expect("stream buffer lock poisoned");
        let target: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(delta) => (self.pos as i128) + (delta as i128),
            SeekFrom::End(delta) => {
                // Wait only if total length is not yet known and stream hasn't finished.
                while g.expected_len.is_none() && !g.eof && !g.aborted {
                    g = self.buf.cvar.wait(g).expect("stream buffer lock poisoned");
                }
                let end_len = g.expected_len.unwrap_or(g.data.len() as u64);
                (end_len as i128) + (delta as i128)
            }
        };

        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of stream",
            ));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

impl MediaSource for ProgressiveStreamSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        let g = self.buf.state.lock().expect("stream buffer lock poisoned");
        g.expected_len.or_else(|| g.eof.then_some(g.data.len() as u64))
    }
}

/// Seekable on-disk [`MediaSource`] that decrypts `BF_CBC_STRIPE` chunks
/// lazily (2 KiB window) from a completed `MediaCache` ciphertext file without
/// copying the entire track into RAM.
pub struct CachedDecryptingSource {
    file: File,
    byte_len: u64,
    pos: u64,
    decryptor: Option<StripeDecryptor>,
    cached_chunk_idx: u64,
    cached_chunk_len: usize,
    chunk_buf: [u8; CHUNK_SIZE],
}

impl CachedDecryptingSource {
    pub fn new(file: File, byte_len: u64, track_id: &str, encrypted: bool) -> Result<Self> {
        let decryptor = if encrypted {
            Some(StripeDecryptor::new(track_id)?)
        } else {
            None
        };
        Ok(Self {
            file,
            byte_len,
            pos: 0,
            decryptor,
            cached_chunk_idx: u64::MAX,
            cached_chunk_len: 0,
            chunk_buf: [0u8; CHUNK_SIZE],
        })
    }

    fn load_chunk(&mut self, chunk_idx: u64) -> io::Result<()> {
        let chunk_start = chunk_idx * (CHUNK_SIZE as u64);
        let remaining = self.byte_len.saturating_sub(chunk_start);
        let want = (remaining.min(CHUNK_SIZE as u64)) as usize;
        self.file.seek(SeekFrom::Start(chunk_start))?;
        let mut filled = 0usize;
        while filled < want {
            match self.file.read(&mut self.chunk_buf[filled..want]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if let Some(ref dec) = self.decryptor {
            dec.decrypt_chunk_in_place(chunk_idx, &mut self.chunk_buf[..filled]);
        }
        self.cached_chunk_idx = chunk_idx;
        self.cached_chunk_len = filled;
        Ok(())
    }
}

impl Read for CachedDecryptingSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.byte_len {
            return Ok(0);
        }
        let chunk_idx = self.pos / (CHUNK_SIZE as u64);
        if chunk_idx != self.cached_chunk_idx {
            self.load_chunk(chunk_idx)?;
        }
        let in_chunk = (self.pos % (CHUNK_SIZE as u64)) as usize;
        if in_chunk >= self.cached_chunk_len {
            return Ok(0);
        }
        let n = (self.cached_chunk_len - in_chunk).min(out.len());
        out[..n].copy_from_slice(&self.chunk_buf[in_chunk..in_chunk + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for CachedDecryptingSource {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let target: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(delta) => (self.pos as i128) + (delta as i128),
            SeekFrom::End(delta) => (self.byte_len as i128) + (delta as i128),
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of stream",
            ));
        }
        self.pos = (target as u64).min(self.byte_len);
        Ok(self.pos)
    }
}

impl MediaSource for CachedDecryptingSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.byte_len)
    }
}

/// Unified audio media input covering progressive HTTP/cache streams, on-disk
/// encrypted cache streams, direct local `.mp3`/`.flac` files, and memory buffers.
pub enum MediaInput {
    Progressive(ProgressiveStreamSource),
    CachedFile(Box<CachedDecryptingSource>),
    LocalFile { file: File, byte_len: u64 },
    Memory(Cursor<Vec<u8>>),
}

impl MediaInput {
    /// Open a local `.mp3` or `.flac` file directly without copying it into RAM.
    pub fn open_local_file(path: &Path) -> Result<(Self, Option<String>)> {
        let file = File::open(path)?;
        let byte_len = file.metadata()?.len();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        Ok((Self::LocalFile { file, byte_len }, ext))
    }

    /// Open a cached ciphertext file lazily with a 2 KiB stripe window (zero full-file RAM copy).
    pub fn open_cached_file(
        file: File,
        byte_len: u64,
        track_id: &str,
        encrypted: bool,
    ) -> Result<Self> {
        Ok(Self::CachedFile(Box::new(CachedDecryptingSource::new(
            file, byte_len, track_id, encrypted,
        )?)))
    }

    /// Wrap an in-memory byte buffer (ideal for headless unit tests).
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::Memory(Cursor::new(bytes))
    }
}

impl Read for MediaInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Progressive(s) => s.read(buf),
            Self::CachedFile(s) => s.read(buf),
            Self::LocalFile { file, .. } => file.read(buf),
            Self::Memory(c) => c.read(buf),
        }
    }
}

impl Seek for MediaInput {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Progressive(s) => s.seek(pos),
            Self::CachedFile(s) => s.seek(pos),
            Self::LocalFile { file, .. } => file.seek(pos),
            Self::Memory(c) => c.seek(pos),
        }
    }
}

impl MediaSource for MediaInput {
    fn is_seekable(&self) -> bool {
        match self {
            Self::Progressive(s) => s.is_seekable(),
            Self::CachedFile(s) => s.is_seekable(),
            Self::LocalFile { .. } | Self::Memory(_) => true,
        }
    }

    fn byte_len(&self) -> Option<u64> {
        match self {
            Self::Progressive(s) => s.byte_len(),
            Self::CachedFile(s) => s.byte_len(),
            Self::LocalFile { byte_len, .. } => Some(*byte_len),
            Self::Memory(c) => Some(c.get_ref().len() as u64),
        }
    }
}

/// Build an HTTP client tuned for long-lived audio streams (connect/TLS timeouts,
/// no overall body timeout; cancellation is handled via `CancellationToken`).
pub fn build_stream_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| AudioError::Stream(format!("build stream http client: {e}")))
}

/// Feed `buf` from `MediaCache` (hit) or from `plan.cdn_url` via HTTP `Range`
/// resume + Blowfish `StripeDecryptor`, transparently teeing raw CDN ciphertext
/// into `cache` on miss.
pub async fn feed_stream_plan(
    http: reqwest::Client,
    plan: StreamPlan,
    duration_ms: u64,
    buf: Arc<GrowableStreamBuffer>,
    cache: Option<MediaCache>,
    token: CancellationToken,
    mut refresh_fn: Option<PlanRefreshFn>,
) -> Result<()> {
    let cache_key = plan.cache_key();

    // 1. Transparent MediaCache hit (zero network I/O).
    if let Some(ref mc) = cache
        && let Some((mut file, size)) = mc.get(&cache_key)
    {
        debug!(key = %cache_key, size, "media cache hit");
        buf.set_expected_len(size);
        let feed_res = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut dec = if plan.encrypted {
                Some(StripeDecryptor::new(&plan.track_id)?)
            } else {
                None
            };
            let mut raw = [0u8; 32 * 1024];
            let mut plain = Vec::with_capacity(32 * 1024);
            loop {
                if token.is_cancelled() || buf.is_aborted() {
                    buf.abort();
                    return Ok(());
                }
                let n = file.read(&mut raw)?;
                if n == 0 {
                    break;
                }
                if let Some(ref mut d) = dec {
                    plain.clear();
                    d.feed(&raw[..n], &mut plain);
                    buf.append(&plain);
                } else {
                    buf.append(&raw[..n]);
                }
            }
            if let Some(ref mut d) = dec {
                plain.clear();
                d.finish(&mut plain);
                buf.append(&plain);
            }
            buf.mark_eof();
            Ok(())
        })
        .await
        .map_err(|e| AudioError::Stream(format!("cache reader task failed: {e}")))?;
        return feed_res;
    }

    // 2. Offline cache-only plan missed the cache.
    if plan.cdn_url.is_empty() {
        buf.mark_error(AudioError::OfflineNotCached.to_string());
        return Err(AudioError::OfflineNotCached);
    }

    // 3. Cache miss -> stream from CDN with HTTP Range resume + optional CacheWriter tee.
    let mut cache_writer = if !plan.preview {
        cache.as_ref().and_then(|mc| mc.put(&cache_key).ok())
    } else {
        None
    };

    let mut decryptor = if plan.encrypted {
        Some(StripeDecryptor::new(&plan.track_id)?)
    } else {
        None
    };

    let mut url = plan.cdn_url.clone();
    let mut consumed: u64 = 0;
    let mut attempts: usize = 0;
    let mut refreshes: usize = 0;
    let mut validator: Option<String> = None;
    let mut validator_set = false;
    let mut declared_total: Option<u64> = None;
    let mut plain_buf = Vec::with_capacity(32 * 1024);

    loop {
        if token.is_cancelled() || buf.is_aborted() {
            buf.abort();
            return Ok(());
        }

        let start_offset = consumed;
        let mut req = http.get(&url).header(USER_AGENT, STREAM_USER_AGENT);
        if consumed > 0 {
            req = req.header(RANGE, format!("bytes={consumed}-"));
            if let Some(ref v) = validator {
                req = req.header(IF_RANGE, v);
            }
        }

        let resp_res = tokio::select! {
            _ = token.cancelled() => {
                buf.abort();
                return Ok(());
            }
            res = req.send() => res,
        };

        let mut resp = match resp_res {
            Ok(r) => r,
            Err(e) => {
                attempts += 1;
                if attempts > MAX_RESUME_ATTEMPTS {
                    let msg = format!("CDN request failed: {e}");
                    buf.mark_error(msg.clone());
                    return Err(AudioError::Stream(msg));
                }
                backoff_cancellable(&token, attempts).await;
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
            if refreshes < MAX_REFRESH_ATTEMPTS
                && let Some(ref mut rf) = refresh_fn
            {
                refreshes += 1;
                if let Ok(new_plan) = rf().await
                    && !new_plan.cdn_url.is_empty()
                    && new_plan.track_id == plan.track_id
                    && new_plan.format == plan.format
                    && new_plan.encrypted == plan.encrypted
                    && new_plan.preview == plan.preview
                {
                    url = new_plan.cdn_url;
                    continue;
                }
            }
            let msg = format!("CDN returned HTTP {}", status.as_u16());
            buf.mark_error(msg.clone());
            return Err(AudioError::Stream(msg));
        }

        if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
            let msg = format!("CDN returned HTTP {}", status.as_u16());
            buf.mark_error(msg.clone());
            return Err(AudioError::Stream(msg));
        }

        if status == StatusCode::PARTIAL_CONTENT && consumed > 0 {
            match parse_content_range_start(&resp) {
                Some(start) if start == consumed => {}
                other => {
                    attempts += 1;
                    if attempts > MAX_RESUME_ATTEMPTS {
                        let msg = format!(
                            "CDN resume at {consumed} answered Content-Range start {other:?}"
                        );
                        buf.mark_error(msg.clone());
                        return Err(AudioError::Stream(msg));
                    }
                    backoff_cancellable(&token, attempts).await;
                    continue;
                }
            }
        }

        if let Some(total) = parse_total_length(&resp) {
            declared_total = Some(total);
            buf.set_expected_len(total);
        }

        if !validator_set {
            validator = extract_validator(&resp);
            validator_set = true;
        }

        let mut skip_bytes: u64 = 0;
        if consumed > 0 && status == StatusCode::OK {
            if let Some(ref expected) = validator {
                let current = extract_validator(&resp);
                if current.as_deref() != Some(expected.as_str()) {
                    let msg = "stream entity changed during resume (validator mismatch)".to_string();
                    buf.mark_error(msg.clone());
                    return Err(AudioError::Stream(msg));
                }
            }
            skip_bytes = consumed;
        }

        let mut chunk_err: Option<String> = None;
        loop {
            let next_chunk = tokio::select! {
                _ = token.cancelled() => {
                    buf.abort();
                    return Ok(());
                }
                c = resp.chunk() => c,
            };

            match next_chunk {
                Ok(Some(bytes)) => {
                    let mut slice = bytes.as_ref();
                    if skip_bytes > 0 {
                        let drop_n = skip_bytes.min(slice.len() as u64) as usize;
                        slice = &slice[drop_n..];
                        skip_bytes -= drop_n as u64;
                    }
                    if slice.is_empty() {
                        continue;
                    }

                    // Tee raw CDN bytes into MediaCache (best-effort; never breaks playback).
                    if let Some(ref mut cw) = cache_writer
                        && cw.write_all(slice).is_err()
                    {
                        cache_writer = None;
                    }

                    if let Some(ref mut dec) = decryptor {
                        plain_buf.clear();
                        dec.feed(slice, &mut plain_buf);
                        buf.append(&plain_buf);
                        consumed = dec.consumed_bytes();
                    } else {
                        buf.append(slice);
                        consumed += slice.len() as u64;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    chunk_err = Some(e.to_string());
                    break;
                }
            }
        }

        if let Some(err_msg) = chunk_err {
            if token.is_cancelled() || buf.is_aborted() {
                buf.abort();
                return Ok(());
            }
            if consumed.saturating_sub(start_offset) >= MIN_RESUME_PROGRESS {
                attempts = 0;
            }
            attempts += 1;
            if attempts > MAX_RESUME_ATTEMPTS {
                buf.mark_error(err_msg.clone());
                return Err(AudioError::Stream(err_msg));
            }
            warn!(attempt = attempts, offset = consumed, error = %err_msg, "retrying stream resume");
            backoff_cancellable(&token, attempts).await;
            continue;
        }

        if let Some(total) = declared_total
            && consumed < total
        {
            let msg = format!("short stream (got {consumed}, declared {total})");
            buf.mark_error(msg.clone());
            return Err(AudioError::Stream(msg));
        }

        // Flush trailing partial Blowfish chunk (< 2048 bytes, always plaintext).
        if let Some(ref mut dec) = decryptor {
            plain_buf.clear();
            dec.finish(&mut plain_buf);
            buf.append(&plain_buf);
        }

        // Commit completed ciphertext into MediaCache alongside StreamMeta sidecar.
        if let Some(cw) = cache_writer.take()
            && cw.commit().is_ok()
            && let Some(ref mc) = cache
        {
            let _ = mc.put_meta(
                &cache_key,
                StreamMeta {
                    format: plan.format.as_deezer_str().to_string(),
                    encrypted: plan.encrypted,
                    gain_db: plan.gain_db,
                    preview: plan.preview,
                    duration_ms,
                },
            );
        }

        buf.mark_eof();
        return Ok(());
    }
}

async fn backoff_cancellable(token: &CancellationToken, attempt: usize) {
    let delay = Duration::from_millis(RESUME_BACKOFF_MS * (attempt as u64));
    tokio::select! {
        _ = token.cancelled() => {}
        _ = tokio::time::sleep(delay) => {}
    }
}

fn parse_total_length(resp: &reqwest::Response) -> Option<u64> {
    if resp.status() == StatusCode::PARTIAL_CONTENT {
        let cr = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?;
        let (_, total_str) = cr.rsplit_once('/')?;
        let total = total_str.trim().parse::<u64>().ok()?;
        return (total > 0).then_some(total);
    }
    if let Some(cl) = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && cl > 0
    {
        return Some(cl);
    }
    resp.content_length().filter(|&n| n > 0)
}

fn parse_content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let cr = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = cr.strip_prefix("bytes")?.trim();
    let (start_str, _) = rest.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn extract_validator(resp: &reqwest::Response) -> Option<String> {
    if let Some(etag) = resp.headers().get(ETAG).and_then(|v| v.to_str().ok())
        && !etag.is_empty()
    {
        return Some(etag.to_string());
    }
    resp.headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
