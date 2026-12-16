//! Bounded-LRU asynchronous artwork cache with a 50 MiB compressed on-disk LRU
//! layer backing off-thread decoding into `Arc<gpui::RenderImage>` (`ImageSource::Render`)
//! with explicit GPU atlas eviction and first-decode fade tracking.
//!
//! Avoids GPUI's global unbounded `ImageSource::Image` cache and bounds both decoded
//! entry count (`MAX_ENTRIES`) and RGBA pixel memory (`MAX_BYTES`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deezer_core::client::DeezerClient;
use gpui::{Image, ImageFormat, RenderImage, SvgRenderer};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{Semaphore, broadcast};

pub const DEFAULT_ARTWORK_MAX_ENTRIES: usize = 128;
pub const DEFAULT_ARTWORK_MAX_BYTES: usize = 36 * 1024 * 1024; // 36 MiB RGBA
pub const DEFAULT_DISK_THUMB_MAX_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB compressed JPEG/PNG
const MAX_CONCURRENT_ARTWORK_FETCHES: usize = 8;
const FIRST_DECODE_FADE_WINDOW: Duration = Duration::from_millis(240);

/// Map logical cover `display_px` and `scale_factor` onto Deezer CDN image tiers (`120`/`250`/`500`).
pub fn select_cover_tier(display_px: f32, scale_factor: f32) -> u32 {
    let scale = if scale_factor.is_finite() {
        scale_factor.clamp(1.0, 3.0)
    } else {
        1.0
    };
    let phys = if display_px.is_finite() {
        (display_px * scale).max(1.0)
    } else {
        120.0
    };
    if phys <= 140.0 {
        120
    } else if phys <= 360.0 {
        250
    } else {
        500
    }
}

/// Stable 64-bit FNV-1a hash used for thumbnail filenames and animation element IDs.
pub fn fnv1a_64(input: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Result of looking up an artwork URL in [`ArtworkCache`].
#[derive(Clone)]
pub enum ArtworkLookup {
    Empty,
    Loading,
    Ready {
        image: Arc<RenderImage>,
        should_fade: bool,
    },
}

/// Generic bounded LRU container keyed by URL with entry-count, byte-budget caps,
/// and first-insertion recency window tracking (`should_fade`).
///
/// Exposed publicly so unit tests can verify eviction order and byte budgets
/// deterministically without needing a GPUI window / Metal context.
pub struct LruBudget<V> {
    map: HashMap<String, LruItem<V>>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

struct LruItem<V> {
    value: V,
    bytes: usize,
    last_used: u64,
    inserted_at: Instant,
}

impl<V: Clone> LruBudget<V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            total_bytes: 0,
            tick: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Touch & return cached value if present, updating its LRU stamp.
    pub fn get(&mut self, key: &str) -> Option<V> {
        self.get_with_fade(key, Instant::now()).map(|(v, _)| v)
    }

    /// Touch & return `(value, should_fade)` where `should_fade` is true only
    /// within `FIRST_DECODE_FADE_WINDOW` after insertion.
    pub fn get_with_fade(&mut self, key: &str, now: Instant) -> Option<(V, bool)> {
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        let item = self.map.get_mut(key)?;
        item.last_used = stamp;
        let should_fade = now.saturating_duration_since(item.inserted_at) < FIRST_DECODE_FADE_WINDOW;
        Some((item.value.clone(), should_fade))
    }

    /// Reserve an in-flight fetch slot if the key isn't cached, failed, or active.
    pub fn begin_fetch(&mut self, key: &str) -> bool {
        if self.map.contains_key(key)
            || self.failed.contains(key)
            || self.in_flight.contains(key)
        {
            return false;
        }
        self.in_flight.insert(key.to_string());
        true
    }

    /// Complete a failed fetch (removes in-flight marker; bounds `failed` set).
    pub fn mark_failed(&mut self, key: &str) {
        self.in_flight.remove(key);
        if self.failed.len() >= 1024 {
            self.failed.clear();
        }
        self.failed.insert(key.to_string());
    }

    /// Insert a decoded entry and return any least-recently-used values evicted
    /// to stay within `max_entries` and `max_bytes`.
    pub fn insert(&mut self, key: String, value: V, bytes: usize) -> Vec<V> {
        self.insert_at(key, value, bytes, Instant::now())
    }

    pub fn insert_at(
        &mut self,
        key: String,
        value: V,
        bytes: usize,
        inserted_at: Instant,
    ) -> Vec<V> {
        self.in_flight.remove(&key);
        self.failed.remove(&key);

        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }

        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.map.insert(
            key,
            LruItem {
                value,
                bytes,
                last_used: stamp,
                inserted_at,
            },
        );

        let mut evicted = Vec::new();
        while self.map.len() > self.max_entries
            || (self.total_bytes > self.max_bytes && self.map.len() > 1)
        {
            let Some(victim_key) = self
                .map
                .iter()
                .min_by_key(|(_, item)| item.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(victim) = self.map.remove(&victim_key) {
                self.total_bytes = self.total_bytes.saturating_sub(victim.bytes);
                evicted.push(victim.value);
            }
        }
        evicted
    }

    pub fn clear(&mut self) -> Vec<V> {
        self.in_flight.clear();
        self.failed.clear();
        self.total_bytes = 0;
        self.map.drain().map(|(_, item)| item.value).collect()
    }
}

/// Pure-std bounded LRU on-disk compressed thumbnail store (`cache_dir/artwork/`).
/// Avoids CDN re-fetches across page changes, LRU RAM evictions, and app restarts.
pub struct DiskThumbCache {
    dir: PathBuf,
    max_bytes: u64,
    state: Mutex<DiskThumbState>,
}

struct DiskThumbEntry {
    size: u64,
    last_used: u64,
}

struct DiskThumbState {
    entries: HashMap<String, DiskThumbEntry>,
    total_bytes: u64,
    tick: u64,
}

impl DiskThumbCache {
    pub fn open(dir: impl AsRef<Path>, max_bytes: u64) -> std::io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let mut entries = HashMap::new();
        let mut total_bytes = 0u64;
        let mut tick = 0u64;

        let mut existing: Vec<(String, u64, std::time::SystemTime)> = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.ends_with(".tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !name.ends_with(".img") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                existing.push((name.to_string(), meta.len(), modified));
            }
        }
        existing.sort_by_key(|(_, _, t)| *t);

        for (file_name, size, _) in existing {
            tick = tick.wrapping_add(1);
            total_bytes = total_bytes.saturating_add(size);
            entries.insert(
                file_name,
                DiskThumbEntry {
                    size,
                    last_used: tick,
                },
            );
        }

        let cache = Self {
            dir,
            max_bytes: max_bytes.max(1024),
            state: Mutex::new(DiskThumbState {
                entries,
                total_bytes,
                tick,
            }),
        };
        cache.evict_excess();
        Ok(cache)
    }

    pub fn total_bytes(&self) -> u64 {
        self.state.lock().expect("disk thumb lock").total_bytes
    }

    pub fn len(&self) -> usize {
        self.state.lock().expect("disk thumb lock").entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn key_filename(url: &str) -> String {
        format!("{:016x}.img", fnv1a_64(url))
    }

    pub fn get(&self, url: &str) -> Option<Vec<u8>> {
        let name = Self::key_filename(url);
        let path = self.dir.join(&name);
        {
            let g = self.state.lock().expect("disk thumb lock");
            if !g.entries.contains_key(&name) {
                return None;
            }
        }
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                let mut g = self.state.lock().expect("disk thumb lock");
                g.tick = g.tick.wrapping_add(1);
                let stamp = g.tick;
                if let Some(e) = g.entries.get_mut(&name) {
                    e.last_used = stamp;
                }
                Some(bytes)
            }
            _ => {
                let mut g = self.state.lock().expect("disk thumb lock");
                if let Some(e) = g.entries.remove(&name) {
                    g.total_bytes = g.total_bytes.saturating_sub(e.size);
                }
                None
            }
        }
    }

    pub fn put(&self, url: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let name = Self::key_filename(url);
        let tmp_path = self.dir.join(format!("{name}.{}.tmp", std::process::id()));
        let final_path = self.dir.join(&name);
        if fs::write(&tmp_path, bytes).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        if fs::rename(&tmp_path, &final_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        let size = bytes.len() as u64;
        {
            let mut g = self.state.lock().expect("disk thumb lock");
            if let Some(old) = g.entries.remove(&name) {
                g.total_bytes = g.total_bytes.saturating_sub(old.size);
            }
            g.tick = g.tick.wrapping_add(1);
            let stamp = g.tick;
            g.total_bytes = g.total_bytes.saturating_add(size);
            g.entries.insert(
                name,
                DiskThumbEntry {
                    size,
                    last_used: stamp,
                },
            );
        }
        self.evict_excess();
    }

    fn evict_excess(&self) {
        let mut to_remove = Vec::new();
        {
            let mut g = self.state.lock().expect("disk thumb lock");
            while g.total_bytes > self.max_bytes && g.entries.len() > 1 {
                let Some(victim) = g
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                if let Some(e) = g.entries.remove(&victim) {
                    g.total_bytes = g.total_bytes.saturating_sub(e.size);
                    to_remove.push(self.dir.join(victim));
                }
            }
        }
        for p in to_remove {
            let _ = fs::remove_file(p);
        }
    }
}

/// Bounded LRU async artwork cache decoding images off the UI thread directly
/// into `Arc<RenderImage>` and queueing evicted handles for `cx.drop_image`.
pub struct ArtworkCache {
    lru: Mutex<LruBudget<Arc<RenderImage>>>,
    evicted: Mutex<Vec<Arc<RenderImage>>>,
    notify_tx: broadcast::Sender<()>,
    fallback_client: Option<Arc<DeezerClient>>,
    svg_renderer: Option<SvgRenderer>,
    disk: Option<Arc<DiskThumbCache>>,
    fetch_sem: Arc<Semaphore>,
}

impl Default for ArtworkCache {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl ArtworkCache {
    pub fn new(svg_renderer: Option<SvgRenderer>, disk_cache_dir: Option<PathBuf>) -> Self {
        let (notify_tx, _) = broadcast::channel(128);
        let fallback_client = DeezerClient::new("").ok().map(Arc::new);
        let disk = disk_cache_dir
            .and_then(|dir| DiskThumbCache::open(dir, DEFAULT_DISK_THUMB_MAX_BYTES).ok())
            .map(Arc::new);
        Self {
            lru: Mutex::new(LruBudget::new(
                DEFAULT_ARTWORK_MAX_ENTRIES,
                DEFAULT_ARTWORK_MAX_BYTES,
            )),
            evicted: Mutex::new(Vec::new()),
            notify_tx,
            fallback_client,
            svg_renderer,
            disk,
            fetch_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_ARTWORK_FETCHES)),
        }
    }

    /// Subscribe to notifications emitted whenever any image finishes decoding.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.notify_tx.subscribe()
    }

    /// Drain evicted `RenderImage` handles so the UI thread can free GPU atlas tiles
    /// via `cx.drop_image(img, None)`.
    pub fn take_evicted(&self) -> Vec<Arc<RenderImage>> {
        let mut g = self.evicted.lock().expect("evicted lock");
        std::mem::take(&mut *g)
    }

    /// Retrieve cached `RenderImage` if ready (updating LRU recency) and report whether
    /// it was newly decoded within the fade-in window, or queue background load/decode.
    pub fn lookup_or_fetch(
        self: &Arc<Self>,
        url: &str,
        client: Option<&Arc<DeezerClient>>,
        tokio: &TokioHandle,
    ) -> ArtworkLookup {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return ArtworkLookup::Empty;
        }

        {
            let mut lru = self.lru.lock().expect("artwork cache lock");
            if let Some((image, should_fade)) = lru.get_with_fade(trimmed, Instant::now()) {
                return ArtworkLookup::Ready { image, should_fade };
            }
            if !lru.begin_fetch(trimmed) {
                return ArtworkLookup::Loading;
            }
        }

        let Some(client) = client.cloned().or_else(|| self.fallback_client.clone()) else {
            self.lru.lock().expect("artwork cache lock").mark_failed(trimmed);
            return ArtworkLookup::Empty;
        };
        let Some(svg_renderer) = self.svg_renderer.clone() else {
            self.lru.lock().expect("artwork cache lock").mark_failed(trimmed);
            return ArtworkLookup::Empty;
        };

        let cache = self.clone();
        let url_owned = trimmed.to_string();
        let sem = self.fetch_sem.clone();
        let disk = self.disk.clone();

        tokio.spawn(async move {
            let cached_bytes = if let Some(d) = disk.as_ref() {
                let d_clone = Arc::clone(d);
                let u_clone = url_owned.clone();
                tokio::task::spawn_blocking(move || d_clone.get(&u_clone))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let raw_bytes = if let Some(bytes) = cached_bytes {
                Some(bytes)
            } else {
                let Ok(_permit) = sem.acquire_owned().await else {
                    cache
                        .lru
                        .lock()
                        .expect("artwork cache lock")
                        .mark_failed(&url_owned);
                    return;
                };

                let mut fetched = client.fetch_bytes(&url_owned).await;
                let needs_retry = match &fetched {
                    Ok(b) => b.is_empty(),
                    Err(_) => true,
                };
                if needs_retry {
                    let alt = if url_owned.contains("/images/playlist/") {
                        Some(url_owned.replacen("/images/playlist/", "/images/cover/", 1))
                    } else if url_owned.contains("/images/cover/") {
                        Some(url_owned.replacen("/images/cover/", "/images/playlist/", 1))
                    } else {
                        None
                    };
                    if let Some(alt_url) = alt {
                        fetched = client.fetch_bytes(&alt_url).await;
                    }
                }

                match fetched {
                    Ok(bytes) if !bytes.is_empty() => {
                        if let Some(d) = disk.as_ref() {
                            let d_clone = Arc::clone(d);
                            let u_clone = url_owned.clone();
                            let b_clone = bytes.clone();
                            tokio::task::spawn_blocking(move || d_clone.put(&u_clone, &b_clone));
                        }
                        Some(bytes)
                    }
                    _ => None,
                }
            };

            let decoded = match raw_bytes {
                Some(bytes) if !bytes.is_empty() => tokio::task::spawn_blocking(move || {
                    let fmt = sniff_image_format(&bytes);
                    let raw_img = Image::from_bytes(fmt, bytes);
                    raw_img.to_image_data(svg_renderer)
                })
                .await
                .ok()
                .and_then(Result::ok),
                _ => None,
            };

            if let Some(render_img) = decoded {
                let sz = render_img.size(0);
                let byte_est = (sz.width.0.max(1) as usize)
                    .saturating_mul(sz.height.0.max(1) as usize)
                    .saturating_mul(4)
                    .saturating_mul(render_img.frame_count().max(1));
                let evicted_imgs = {
                    let mut lru = cache.lru.lock().expect("artwork cache lock");
                    lru.insert(url_owned, render_img, byte_est)
                };
                if !evicted_imgs.is_empty() {
                    cache
                        .evicted
                        .lock()
                        .expect("evicted lock")
                        .extend(evicted_imgs);
                }
            } else {
                cache
                    .lru
                    .lock()
                    .expect("artwork cache lock")
                    .mark_failed(&url_owned);
            }

            let _ = cache.notify_tx.send(());
        });

        ArtworkLookup::Loading
    }

    pub fn get_or_fetch(
        self: &Arc<Self>,
        url: &str,
        client: Option<&Arc<DeezerClient>>,
        tokio: &TokioHandle,
    ) -> Option<Arc<RenderImage>> {
        match self.lookup_or_fetch(url, client, tokio) {
            ArtworkLookup::Ready { image, .. } => Some(image),
            ArtworkLookup::Loading | ArtworkLookup::Empty => None,
        }
    }

    /// Warm upcoming viewport URLs asynchronously so scrolled rows decode ahead of paint.
    pub fn prefetch(
        self: &Arc<Self>,
        urls: impl IntoIterator<Item = String>,
        client: Option<&Arc<DeezerClient>>,
        tokio: &TokioHandle,
    ) {
        for url in urls {
            let _ = self.lookup_or_fetch(&url, client, tokio);
        }
    }

    pub fn clear(&self) {
        let evicted_imgs = self.lru.lock().expect("artwork cache lock").clear();
        if !evicted_imgs.is_empty() {
            self.evicted
                .lock()
                .expect("evicted lock")
                .extend(evicted_imgs);
        }
    }
}

fn sniff_image_format(bytes: &[u8]) -> ImageFormat {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        ImageFormat::Png
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else if bytes.starts_with(b"GIF8") {
        ImageFormat::Gif
    } else {
        ImageFormat::Jpeg
    }
}
