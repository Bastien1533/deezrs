//! Bounded-LRU asynchronous artwork cache decoding off the UI thread directly into
//! `Arc<gpui::RenderImage>` (`ImageSource::Render`) with explicit GPU atlas eviction.
//!
//! Avoids GPUI's global unbounded `ImageSource::Image` cache and bounds both decoded
//! entry count (`MAX_ENTRIES`) and RGBA pixel memory (`MAX_BYTES`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use deezer_core::client::DeezerClient;
use gpui::{Image, ImageFormat, RenderImage, SvgRenderer};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{Semaphore, broadcast};

pub const DEFAULT_ARTWORK_MAX_ENTRIES: usize = 128;
pub const DEFAULT_ARTWORK_MAX_BYTES: usize = 36 * 1024 * 1024; // 36 MiB RGBA
const MAX_CONCURRENT_ARTWORK_FETCHES: usize = 8;

/// Generic bounded LRU container keyed by URL with entry-count and byte-budget caps.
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
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        let item = self.map.get_mut(key)?;
        item.last_used = stamp;
        Some(item.value.clone())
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

/// Bounded LRU async artwork cache decoding images off the UI thread directly
/// into `Arc<RenderImage>` and queueing evicted handles for `cx.drop_image`.
pub struct ArtworkCache {
    lru: Mutex<LruBudget<Arc<RenderImage>>>,
    evicted: Mutex<Vec<Arc<RenderImage>>>,
    notify_tx: broadcast::Sender<()>,
    fallback_client: Option<Arc<DeezerClient>>,
    svg_renderer: Option<SvgRenderer>,
    fetch_sem: Arc<Semaphore>,
}

impl Default for ArtworkCache {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ArtworkCache {
    pub fn new(svg_renderer: Option<SvgRenderer>) -> Self {
        let (notify_tx, _) = broadcast::channel(128);
        let fallback_client = DeezerClient::new("").ok().map(Arc::new);
        Self {
            lru: Mutex::new(LruBudget::new(
                DEFAULT_ARTWORK_MAX_ENTRIES,
                DEFAULT_ARTWORK_MAX_BYTES,
            )),
            evicted: Mutex::new(Vec::new()),
            notify_tx,
            fallback_client,
            svg_renderer,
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

    /// Retrieve cached `RenderImage` if ready (updating LRU recency), or queue a
    /// bounded background fetch + off-thread decode if not yet cached.
    pub fn get_or_fetch(
        self: &Arc<Self>,
        url: &str,
        client: Option<&Arc<DeezerClient>>,
        tokio: &TokioHandle,
    ) -> Option<Arc<RenderImage>> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }

        {
            let mut lru = self.lru.lock().expect("artwork cache lock");
            if let Some(img) = lru.get(trimmed) {
                return Some(img);
            }
            if !lru.begin_fetch(trimmed) {
                return None;
            }
        }

        let Some(client) = client.cloned().or_else(|| self.fallback_client.clone()) else {
            self.lru.lock().expect("artwork cache lock").mark_failed(trimmed);
            return None;
        };
        let Some(svg_renderer) = self.svg_renderer.clone() else {
            self.lru.lock().expect("artwork cache lock").mark_failed(trimmed);
            return None;
        };

        let cache = self.clone();
        let url_owned = trimmed.to_string();
        let sem = self.fetch_sem.clone();

        tokio.spawn(async move {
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

            let decoded = match fetched {
                Ok(bytes) if !bytes.is_empty() => {
                    tokio::task::spawn_blocking(move || {
                        let fmt = sniff_image_format(&bytes);
                        let raw_img = Image::from_bytes(fmt, bytes);
                        raw_img.to_image_data(svg_renderer)
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                }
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

        None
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
