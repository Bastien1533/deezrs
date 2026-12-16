//! Asynchronous in-memory artwork cache bridging `DeezerClient::fetch_bytes`
//! to decoded `gpui::Image` handles (with no `reqwest` dependency in `deezer-ui`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use deezer_core::client::DeezerClient;
use gpui::{Image, ImageFormat};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::broadcast;

#[derive(Clone)]
pub enum ArtworkEntry {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

/// Thread-safe async artwork cache deduplicating in-flight HTTP fetches.
pub struct ArtworkCache {
    entries: Mutex<HashMap<String, ArtworkEntry>>,
    in_flight: Mutex<HashSet<String>>,
    notify_tx: broadcast::Sender<()>,
    fallback_client: Option<Arc<DeezerClient>>,
}

impl Default for ArtworkCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ArtworkCache {
    pub fn new() -> Self {
        let (notify_tx, _) = broadcast::channel(64);
        let fallback_client = DeezerClient::new("").ok().map(Arc::new);
        Self {
            entries: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            notify_tx,
            fallback_client,
        }
    }

    /// Subscribe to notifications emitted whenever any image finishes loading.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.notify_tx.subscribe()
    }

    /// Retrieve cached image if ready, or trigger a background fetch if not yet requested.
    pub fn get_or_fetch(
        self: &Arc<Self>,
        url: &str,
        client: Option<&Arc<DeezerClient>>,
        tokio: &TokioHandle,
    ) -> Option<Arc<Image>> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }

        {
            let guard = self.entries.lock().expect("artwork cache lock");
            if let Some(entry) = guard.get(trimmed) {
                return match entry {
                    ArtworkEntry::Ready(img) => Some(img.clone()),
                    ArtworkEntry::Loading | ArtworkEntry::Failed => None,
                };
            }
        }

        let client = client
            .cloned()
            .or_else(|| self.fallback_client.clone())?;
        {
            let mut inflight = self.in_flight.lock().expect("artwork inflight lock");
            if !inflight.insert(trimmed.to_string()) {
                return None;
            }
        }
        {
            let mut guard = self.entries.lock().expect("artwork cache lock");
            guard.insert(trimmed.to_string(), ArtworkEntry::Loading);
        }

        let cache = self.clone();
        let url_owned = trimmed.to_string();
        tokio.spawn(async move {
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
            let entry = match fetched {
                Ok(bytes) if !bytes.is_empty() => {
                    let fmt = sniff_image_format(&bytes);
                    ArtworkEntry::Ready(Arc::new(Image::from_bytes(fmt, bytes)))
                }
                _ => ArtworkEntry::Failed,
            };

            {
                let mut guard = cache.entries.lock().expect("artwork cache lock");
                guard.insert(url_owned.clone(), entry);
            }
            {
                let mut inflight = cache.in_flight.lock().expect("artwork inflight lock");
                inflight.remove(&url_owned);
            }
            let _ = cache.notify_tx.send(());
        });

        None
    }

    pub fn clear(&self) {
        self.entries.lock().expect("artwork cache lock").clear();
        self.in_flight.lock().expect("artwork inflight lock").clear();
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
