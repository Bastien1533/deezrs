//! Official Deezer cloud queue synchronisation state machine & local persistence.
//!
//! Pure Rust, zero UI/OS dependencies — callers pass explicit file paths for local
//! queue snapshot persistence so desktop and future mobile hosts share this module
//! untouched.
//!
//! Wire compatibility matches Deezer's `pipe.deezer.com/api` `KmpQs*` protocol:
//! optimistic concurrency via a server-minted UUIDv7 `version` (`previousVersion`),
//! conflict payloads (`conflict.current`), and an "auto-adopt when paused + prompt
//! to Sync / Take over when playing" reconciliation policy.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::models::Track;
use crate::queue::{PlayQueue, RepeatMode};

/// Maximum number of tracks pushed in a single `KmpQsPushQueueState` chunk.
/// Matches the official Deezer desktop/web client (80 items per chunk), keeping
/// Pipe GraphQL `queryCost` comfortably below Deezer's complexity ceiling.
pub const MAX_CLOUD_QUEUE_ITEMS: usize = 80;

/// Default `queueConfiguration` JSON string sent by official Deezer clients.
pub const DEFAULT_QUEUE_CONFIGURATION: &str =
    r#"{"allowEdit":true,"allowShuffle":true,"allowedRepeatModes":["ONE","ALL"],"version":2,"queueType":"basic"}"#;

/// Boxed `Send` future alias used by object-safe [`CloudQueueBackend`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Single entry inside a cloud-synced queue chunk (`QueueChunk.mediaList`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedQueueItem {
    /// Deezer numeric track ID (`SNG_ID`).
    pub track_id: String,
    /// Per-item UUID (`localQueueItemId`) used by official clients to correlate items.
    pub local_queue_item_id: String,
    /// Index string referencing `QueueChunk.contexts` (`"0"`, `"1"`, ...).
    pub context_id: String,
    /// Canonical unshuffled position (`unshuffledPosition`).
    pub unshuffled_position: usize,
}

/// Canonical cloud queue snapshot corresponding 1:1 to `QueueStateFragment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedQueueSnapshot {
    /// Server-assigned optimistic-concurrency version token (UUIDv7).
    pub version: Option<String>,
    /// Client-owned persistent queue UUID (`lastClientDetails.localQueueID`).
    pub local_queue_id: String,
    /// RFC 3339 UTC timestamp (`lastClientDetails.locallyUpdatedAt`).
    pub locally_updated_at: String,
    /// Active playback order (`queue.mediaList`).
    pub items: Vec<SyncedQueueItem>,
    /// Unshuffled order (`originalQueue.mediaList`), present when shuffle is active.
    pub original_items: Option<Vec<SyncedQueueItem>>,
    /// Zero-based active cursor within `items` (`position`).
    pub position: usize,
    /// Current playback offset within the active track (`progressMS`).
    pub progress_ms: u64,
    /// Active repeat mode (`NONE` | `ONE` | `ALL`).
    pub repeat: RepeatMode,
    /// Whether shuffle is active (`originalQueue != null`).
    pub shuffle: bool,
    /// Playback context type (e.g. `"album"`, `"playlist"`, `"dynamic_page_track"`).
    pub context_type: String,
    /// Playback context identifier (e.g. album/playlist/seed track ID).
    pub context_id: String,
    /// User-Agent of the last client that mutated the queue (`lastClientDetails.userAgent`).
    pub remote_user_agent: Option<String>,
    /// Raw `queueConfiguration` JSON string.
    pub queue_configuration: String,
}

impl SyncedQueueSnapshot {
    /// Track ID at the current cursor, if in bounds.
    pub fn current_track_id(&self) -> Option<&str> {
        self.items.get(self.position).map(|i| i.track_id.as_str())
    }

    /// Collect all unique track IDs across `items` and `original_items` for batch hydration.
    pub fn all_track_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut ids = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if !item.track_id.is_empty() && seen.insert(item.track_id.clone()) {
                ids.push(item.track_id.clone());
            }
        }
        if let Some(ref orig) = self.original_items {
            for item in orig {
                if !item.track_id.is_empty() && seen.insert(item.track_id.clone()) {
                    ids.push(item.track_id.clone());
                }
            }
        }
        ids
    }

    /// Content fingerprint covering track sequence, cursor, repeat, and shuffle.
    /// Deliberately ignores `progress_ms` and timestamps so heartbeat ticks don't
    /// look like structural queue changes.
    pub fn content_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        mix(&mut h, &(self.items.len() as u64).to_le_bytes());
        for item in &self.items {
            mix(&mut h, item.track_id.as_bytes());
            mix(&mut h, &[0xff]);
        }
        mix(&mut h, &(self.position as u64).to_le_bytes());
        let rep_byte = match self.repeat {
            RepeatMode::Off => 0u8,
            RepeatMode::All => 1u8,
            RepeatMode::One => 2u8,
        };
        mix(&mut h, &[rep_byte, u8::from(self.shuffle)]);
        h
    }
}

/// Outcome of a `KmpQsPushQueueState` or `KmpQsPatchQueueState` mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueMutationOutcome {
    /// Mutation succeeded and minted a new server version.
    Accepted { version: String, updated_at: String },
    /// Optimistic concurrency conflict: another client updated the queue first.
    Conflict(Box<SyncedQueueSnapshot>),
    /// Server rejected the payload as malformed (`isBadRequest == true`).
    BadRequest,
}

/// Live UI-facing status of cloud queue synchronisation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QueueSyncStatus {
    Disabled,
    #[default]
    Idle,
    Syncing,
    Synced {
        version: String,
        updated_at_unix: u64,
    },
    ConflictPending {
        device_name: String,
    },
    Unavailable(String),
    Error(String),
}

impl QueueSyncStatus {
    /// Compact human-readable label for Queue overlay & Settings pills.
    pub fn short_label(&self) -> String {
        match self {
            Self::Disabled => "Sync off".to_string(),
            Self::Idle => "Cloud queue ready".to_string(),
            Self::Syncing => "Syncing queue...".to_string(),
            Self::Synced { .. } => "Synced with Deezer".to_string(),
            Self::ConflictPending { device_name } => format!("Updated on {device_name}"),
            Self::Unavailable(_) => "Cloud sync unavailable".to_string(),
            Self::Error(_) => "Sync error".to_string(),
        }
    }
}

/// Reconciliation decision returned when a remote queue state arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteDecision {
    /// Already synced, originated from this client, or empty.
    Ignore,
    /// Adopt the remote queue immediately (official Deezer behavior: stops local
    /// playback when `stop_playback == true` and mirrors the active client's queue).
    AutoAdopt {
        snapshot: Box<SyncedQueueSnapshot>,
        device_name: String,
        stop_playback: bool,
    },
    /// Optional prompt mode (kept for manual conflict workflows).
    PromptConflict {
        snapshot: Box<SyncedQueueSnapshot>,
        device_name: String,
    },
}

/// Resolved tracks and ordering ready to pass directly into [`PlayQueue::restore_synced`].
#[derive(Debug, Clone)]
pub struct HydratedQueue {
    pub items: Vec<Track>,
    pub order: Option<Vec<usize>>,
    pub position: usize,
    pub progress_ms: u64,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub source_label: String,
}

/// Abstract cloud queue backend (implemented by [`crate::pipe::DeezerPipeQueueBackend`]
/// and mockable in deterministic unit tests).
pub trait CloudQueueBackend: Send + Sync {
    /// Fetch `me.lastKnownQueueState` (`KmpQsQueueState`).
    fn fetch_queue_state(&self) -> BoxFuture<'_, Result<Option<SyncedQueueSnapshot>>>;

    /// Push a full track list replacement (`KmpQsPushQueueState`).
    fn push_queue_state<'a>(
        &'a self,
        snapshot: &'a SyncedQueueSnapshot,
        previous_version: Option<&'a str>,
    ) -> BoxFuture<'a, Result<QueueMutationOutcome>>;

    /// Patch cursor/progress/repeat on the existing cloud queue (`KmpQsPatchQueueState`).
    fn patch_queue_state<'a>(
        &'a self,
        snapshot: &'a SyncedQueueSnapshot,
        previous_version: &'a str,
    ) -> BoxFuture<'a, Result<QueueMutationOutcome>>;
}

/// On-disk local queue snapshot stored at `<cache_dir>/queue_snapshot.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedQueueFile {
    pub local_queue_id: String,
    pub last_version: Option<String>,
    pub tracks: Vec<Track>,
    pub order: Vec<usize>,
    pub position: Option<usize>,
    pub progress_ms: u64,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub source_label: String,
}

impl PersistedQueueFile {
    /// Capture the current [`PlayQueue`] and sync identity for local disk persistence.
    pub fn from_queue(
        local_queue_id: String,
        last_version: Option<String>,
        queue: &PlayQueue,
        progress_ms: u64,
        source_label: String,
    ) -> Self {
        Self {
            local_queue_id,
            last_version,
            tracks: queue.items().to_vec(),
            order: queue.order_indices().to_vec(),
            position: queue.current_index(),
            progress_ms,
            repeat: queue.repeat(),
            shuffle: queue.is_shuffled(),
            source_label,
        }
    }
}

/// Atomically persist `snapshot` to `path` via a sibling `.tmp` file + rename.
pub fn save_local_queue_snapshot(path: &Path, snapshot: &PersistedQueueFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(snapshot)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Load a persisted queue snapshot from `path`, returning `None` if missing or unreadable.
pub fn load_local_queue_snapshot(path: &Path) -> Option<PersistedQueueFile> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<PersistedQueueFile>(&raw).ok()
}

/// Pure-Rust state machine managing optimistic-concurrency versions, conflict prompts,
/// and loop-free adoption of remote Deezer cloud queues.
#[derive(Debug, Clone)]
pub struct QueueSyncEngine {
    local_queue_id: String,
    last_version: Option<String>,
    last_applied_fingerprint: Option<u64>,
    pending_remote: Option<SyncedQueueSnapshot>,
    status: QueueSyncStatus,
}

impl Default for QueueSyncEngine {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl QueueSyncEngine {
    /// Create a sync engine reusing a persisted `local_queue_id` and `last_version` if available.
    pub fn new(local_queue_id: Option<String>, last_version: Option<String>) -> Self {
        let id = local_queue_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(new_uuid_v4);
        Self {
            local_queue_id: id,
            last_version: last_version.filter(|s| !s.trim().is_empty()),
            last_applied_fingerprint: None,
            pending_remote: None,
            status: QueueSyncStatus::Idle,
        }
    }

    pub fn local_queue_id(&self) -> &str {
        &self.local_queue_id
    }

    pub fn last_version(&self) -> Option<&str> {
        self.last_version.as_deref()
    }

    pub fn set_last_version(&mut self, version: Option<String>) {
        self.last_version = version.filter(|s| !s.trim().is_empty());
    }

    pub fn pending_remote(&self) -> Option<&SyncedQueueSnapshot> {
        self.pending_remote.as_ref()
    }

    pub fn status(&self) -> &QueueSyncStatus {
        &self.status
    }

    pub fn set_status(&mut self, status: QueueSyncStatus) {
        self.status = status;
    }

    /// Clear transient remote state (e.g. on logout) while retaining a fresh `local_queue_id`.
    pub fn reset_session(&mut self) {
        self.last_version = None;
        self.last_applied_fingerprint = None;
        self.pending_remote = None;
        self.status = QueueSyncStatus::Idle;
    }

    /// Record that our local push/patch was accepted by `pipe.deezer.com/api`.
    pub fn record_push_accepted(&mut self, version: String, fingerprint: u64) {
        self.last_version = Some(version.clone());
        self.last_applied_fingerprint = Some(fingerprint);
        self.pending_remote = None;
        self.status = QueueSyncStatus::Synced {
            version,
            updated_at_unix: unix_now_secs(),
        };
    }

    /// Build a [`SyncedQueueSnapshot`] from the current [`PlayQueue`].
    ///
    /// Caps the outgoing slice to [`MAX_CLOUD_QUEUE_ITEMS`] (80 tracks) centered
    /// cleanly around the active cursor when queues exceed 80 items, skipping local-only
    /// synthetic tracks (`local:...`).
    pub fn snapshot_from_queue(
        &self,
        queue: &PlayQueue,
        progress_ms: u64,
        context_type: &str,
        context_id: &str,
    ) -> Option<SyncedQueueSnapshot> {
        let ordered = queue.ordered_tracks();
        if ordered.is_empty() {
            return None;
        }

        // Exclude synthetic offline local-file tracks that Deezer's cloud doesn't recognize.
        let valid_positions: Vec<(usize, &Track)> = ordered
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.id.is_empty() && !t.id.starts_with("local:"))
            .map(|(i, t)| (i, *t))
            .collect();
        if valid_positions.is_empty() {
            return None;
        }

        let raw_cursor = queue.current_index().unwrap_or(0);
        let mapped_cursor = valid_positions
            .iter()
            .position(|(orig_i, _)| *orig_i >= raw_cursor)
            .unwrap_or(valid_positions.len() - 1);

        let total = valid_positions.len();
        let (window_start, window_end) = if total <= MAX_CLOUD_QUEUE_ITEMS {
            (0, total)
        } else if mapped_cursor < MAX_CLOUD_QUEUE_ITEMS {
            (0, MAX_CLOUD_QUEUE_ITEMS)
        } else {
            let start = mapped_cursor
                .saturating_sub(10)
                .min(total - MAX_CLOUD_QUEUE_ITEMS);
            (start, start + MAX_CLOUD_QUEUE_ITEMS)
        };

        let slice = &valid_positions[window_start..window_end];
        let rel_position = mapped_cursor.saturating_sub(window_start);
        let ctx_type = if context_type.trim().is_empty() {
            "dynamic_page_track"
        } else {
            context_type
        };
        let ctx_id = if context_id.trim().is_empty() {
            slice
                .first()
                .map(|(_, t)| t.id.as_str())
                .unwrap_or("0")
        } else {
            context_id
        };

        let items: Vec<SyncedQueueItem> = slice
            .iter()
            .enumerate()
            .map(|(idx, (_, track))| SyncedQueueItem {
                track_id: track.id.clone(),
                local_queue_item_id: deterministic_item_uuid(&self.local_queue_id, &track.id, window_start + idx),
                context_id: idx.to_string(),
                unshuffled_position: idx,
            })
            .collect();

        Some(SyncedQueueSnapshot {
            version: self.last_version.clone(),
            local_queue_id: self.local_queue_id.clone(),
            locally_updated_at: now_rfc3339_utc(),
            items,
            original_items: None,
            position: rel_position,
            progress_ms,
            repeat: queue.repeat(),
            shuffle: queue.is_shuffled(),
            context_type: ctx_type.to_string(),
            context_id: ctx_id.to_string(),
            remote_user_agent: None,
            queue_configuration: DEFAULT_QUEUE_CONFIGURATION.to_string(),
        })
    }

    /// Reconcile an incoming remote cloud queue (from `KmpQsQueueState` or a
    /// `PatchQueueStateError`/`PushQueueStateError` conflict) using official Deezer
    /// behavior: immediately stop local playback if playing and auto-adopt the remote queue.
    pub fn reconcile_remote(
        &mut self,
        remote: SyncedQueueSnapshot,
        is_playing: bool,
    ) -> RemoteDecision {
        self.reconcile_remote_with_policy(remote, is_playing, true)
    }

    /// Reconcile an incoming remote cloud queue with an explicit conflict policy.
    ///
    /// - When `auto_yield_when_playing == true` (official Deezer behavior): stops local
    ///   playback (`stop_playback: is_playing`) and auto-adopts immediately.
    /// - When `auto_yield_when_playing == false`: auto-adopts while paused/stopped and
    ///   returns [`RemoteDecision::PromptConflict`] while actively playing.
    pub fn reconcile_remote_with_policy(
        &mut self,
        remote: SyncedQueueSnapshot,
        is_playing: bool,
        auto_yield_when_playing: bool,
    ) -> RemoteDecision {
        if remote.items.is_empty() {
            return RemoteDecision::Ignore;
        }

        // Already on this exact server version? (Authoritative self-echo check:
        // every accepted Push/Patch from this client records its minted UUIDv7 `version`,
        // whereas `localQueueID` is shared across official clients synced to the same queue.)
        if let (Some(known), Some(incoming)) = (&self.last_version, &remote.version)
            && known == incoming
        {
            return RemoteDecision::Ignore;
        }

        let fp = remote.content_fingerprint();
        if self.last_applied_fingerprint == Some(fp) && is_playing {
            // Identical tracks/cursor/repeat/shuffle while playing — just fast-forward version.
            if let Some(ref v) = remote.version {
                self.last_version = Some(v.clone());
            }
            return RemoteDecision::Ignore;
        }

        let device_name = format_remote_device_name(remote.remote_user_agent.as_deref());

        if !is_playing || auto_yield_when_playing {
            if !remote.local_queue_id.is_empty() {
                self.local_queue_id = remote.local_queue_id.clone();
            }
            if let Some(ref v) = remote.version {
                self.last_version = Some(v.clone());
                self.status = QueueSyncStatus::Synced {
                    version: v.clone(),
                    updated_at_unix: unix_now_secs(),
                };
            }
            self.last_applied_fingerprint = Some(fp);
            self.pending_remote = None;
            RemoteDecision::AutoAdopt {
                snapshot: Box::new(remote),
                device_name,
                stop_playback: is_playing,
            }
        } else {
            self.pending_remote = Some(remote.clone());
            self.status = QueueSyncStatus::ConflictPending {
                device_name: device_name.clone(),
            };
            RemoteDecision::PromptConflict {
                snapshot: Box::new(remote),
                device_name,
            }
        }
    }

    /// User clicked **"Sync now"** on the conflict banner: promote the pending remote
    /// snapshot's version as authoritative and return the snapshot for hydration.
    pub fn accept_pending_remote(&mut self) -> Option<SyncedQueueSnapshot> {
        let remote = self.pending_remote.take()?;
        let fp = remote.content_fingerprint();
        self.last_applied_fingerprint = Some(fp);
        if !remote.local_queue_id.is_empty() {
            self.local_queue_id = remote.local_queue_id.clone();
        }
        if let Some(ref v) = remote.version {
            self.last_version = Some(v.clone());
            self.status = QueueSyncStatus::Synced {
                version: v.clone(),
                updated_at_unix: unix_now_secs(),
            };
        }
        Some(remote)
    }

    /// User clicked **"Take over"** on the conflict banner: adopt only the remote
    /// `version` as `previousVersion` so the caller can immediately push our local queue
    /// via `KmpQsPushQueueState` and win optimistic-concurrency CAS cleanly.
    pub fn take_over_from_pending(&mut self) -> Option<String> {
        let remote = self.pending_remote.take()?;
        if let Some(ref v) = remote.version {
            self.last_version = Some(v.clone());
        }
        self.status = QueueSyncStatus::Syncing;
        self.last_version.clone()
    }
}

/// Hydrate a [`SyncedQueueSnapshot`] using batch-fetched track metadata (`song.getListData`).
///
/// Preserves shuffle ordering (`originalQueue` -> canonical `items`, `queue` -> `order`)
/// and gracefully adjusts `position` if any track ID was missing/deleted in Deezer.
pub fn hydrate_snapshot(
    snap: &SyncedQueueSnapshot,
    by_id: &HashMap<String, Track>,
) -> Option<HydratedQueue> {
    if snap.items.is_empty() {
        return None;
    }

    let source_label = format!(
        "Synced · {}",
        format_remote_device_name(snap.remote_user_agent.as_deref())
    );

    if let Some(ref orig_items) = snap.original_items
        && !orig_items.is_empty()
    {
        let mut canonical_tracks = Vec::with_capacity(orig_items.len());
        let mut by_local_id: HashMap<&str, usize> = HashMap::new();
        let mut by_track_id: HashMap<&str, Vec<usize>> = HashMap::new();

        for item in orig_items {
            if let Some(track) = by_id.get(&item.track_id) {
                let idx = canonical_tracks.len();
                canonical_tracks.push(track.clone());
                if !item.local_queue_item_id.is_empty() {
                    by_local_id.insert(item.local_queue_item_id.as_str(), idx);
                }
                by_track_id
                    .entry(item.track_id.as_str())
                    .or_default()
                    .push(idx);
            }
        }

        if !canonical_tracks.is_empty() {
            let mut order = Vec::with_capacity(snap.items.len());
            let mut used_track_cursor: HashMap<&str, usize> = HashMap::new();
            let mut new_pos = 0usize;
            let mut resolved_before_cursor = 0usize;

            for (i, item) in snap.items.iter().enumerate() {
                let maybe_idx = by_local_id
                    .get(item.local_queue_item_id.as_str())
                    .copied()
                    .or_else(|| {
                        let list = by_track_id.get(item.track_id.as_str())?;
                        let slot = used_track_cursor
                            .entry(item.track_id.as_str())
                            .or_insert(0);
                        let chosen = list.get(*slot).or_else(|| list.first()).copied();
                        *slot += 1;
                        chosen
                    });

                if let Some(idx) = maybe_idx {
                    if i == snap.position {
                        new_pos = order.len();
                    }
                    if i < snap.position {
                        resolved_before_cursor += 1;
                    }
                    order.push(idx);
                }
            }

            if !order.is_empty() {
                if snap.position >= snap.items.len()
                    || !by_id.contains_key(&snap.items[snap.position].track_id)
                {
                    new_pos = resolved_before_cursor.min(order.len() - 1);
                }
                return Some(HydratedQueue {
                    items: canonical_tracks,
                    order: Some(order),
                    position: new_pos,
                    progress_ms: snap.progress_ms,
                    repeat: snap.repeat,
                    shuffle: true,
                    source_label,
                });
            }
        }
    }

    // Unshuffled (or fallback when `originalQueue` was absent/empty).
    let mut tracks = Vec::with_capacity(snap.items.len());
    let mut new_pos = 0usize;
    let mut resolved_before_cursor = 0usize;
    for (i, item) in snap.items.iter().enumerate() {
        if let Some(track) = by_id.get(&item.track_id) {
            if i == snap.position {
                new_pos = tracks.len();
            }
            if i < snap.position {
                resolved_before_cursor += 1;
            }
            tracks.push(track.clone());
        }
    }
    if tracks.is_empty() {
        return None;
    }
    if snap.position >= snap.items.len()
        || !by_id.contains_key(&snap.items[snap.position].track_id)
    {
        new_pos = resolved_before_cursor.min(tracks.len() - 1);
    }

    Some(HydratedQueue {
        items: tracks,
        order: None,
        position: new_pos,
        progress_ms: snap.progress_ms,
        repeat: snap.repeat,
        shuffle: snap.shuffle,
        source_label,
    })
}

/// Produce a friendly device label from `lastClientDetails.userAgent`.
pub fn format_remote_device_name(user_agent: Option<&str>) -> String {
    let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) else {
        return "another Deezer client".to_string();
    };
    let low = ua.to_ascii_lowercase();
    if low.contains("deezrs") || low.contains("opendeezer") {
        "another deezrs".to_string()
    } else if low.contains("iphone") || low.contains("ipad") || low.contains("ios") || low.contains("cfnetwork") {
        "Deezer iOS".to_string()
    } else if low.contains("android") || low.contains("okhttp") {
        "Deezer Android".to_string()
    } else if low.contains("electron") || low.contains("deezer/") {
        "Deezer Desktop".to_string()
    } else if low.contains("chrome") || low.contains("firefox") || low.contains("safari") || low.contains("mozilla") {
        "Deezer Web".to_string()
    } else {
        "another Deezer client".to_string()
    }
}

/// Generate a random RFC 4122 UUIDv4 string using pure-Rust `rand`.
pub fn new_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid_bytes(b)
}

/// Deterministic UUID-shaped identifier for a track at `(local_queue_id, track_id, index)`
/// so pushing the same queue twice yields stable `localQueueItemId` values.
fn deterministic_item_uuid(local_queue_id: &str, track_id: &str, index: usize) -> String {
    use md5::{Digest, Md5};
    let mut hasher = Md5::new();
    hasher.update(local_queue_id.as_bytes());
    hasher.update(b":");
    hasher.update(track_id.as_bytes());
    hasher.update(b":");
    hasher.update(index.to_string().as_bytes());
    let mut b: [u8; 16] = hasher.finalize().into();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid_bytes(b)
}

fn format_uuid_bytes(b: [u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15],
    )
}

/// Current UTC time formatted as RFC 3339 millisecond timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn now_rfc3339_utc() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let hh = rem / 3_600;
    let mm = (rem % 3_600) / 60;
    let ss = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> (Y, M, D)).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
