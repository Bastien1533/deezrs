//! On-disk, thread-safe LRU cache for raw Deezer CDN stream payloads.
//!
//! Ports `OpenDeezer/internal/mediacache/cache.go` with strict zero-OS-path-lookup
//! isolation (the cache directory is passed in explicitly).
//!
//! - Keys have the form `"<track_id>.<FORMAT>"` (e.g. `"12345.MP3_320"`).
//! - Stored bytes are raw CDN bytes (Blowfish-encrypted ciphertext for tracks).
//! - Every committed entry receives a unique `<hexKey>-<hexSeq>` filename so
//!   replacing a key never overwrites a file held open by an existing reader.
//! - Writes go to `.tmp-*` files and become visible only on atomic rename in
//!   [`CacheWriter::commit`].
//! - Persists `index.json` (entries + `StreamMeta` sidecars) with automatic
//!   filesystem fallback recovery and orphan cleanup on [`MediaCache::open`].

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{DeezerError, Result};

const FILE_SEP: char = '-';

/// Minimal stream metadata persisted per cache key for zero-network offline playback.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamMeta {
    pub format: String,
    pub encrypted: bool,
    pub gain_db: f64,
    pub preview: bool,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    path: PathBuf,
    size: u64,
    access_seq: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexEntry {
    file: String,
    size: u64,
    #[serde(rename = "accessSeq")]
    access_seq: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexData {
    entries: HashMap<String, IndexEntry>,
    #[serde(rename = "nextSeq")]
    next_seq: u64,
    #[serde(rename = "fileSeq")]
    file_seq: u64,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    metas: HashMap<String, StreamMeta>,
}

struct CacheInner {
    dir: PathBuf,
    max_bytes: u64,
    entries: HashMap<String, CacheEntry>,
    total_bytes: u64,
    next_seq: u64,
    file_seq: u64,
    writing: HashSet<String>,
    metas: HashMap<String, StreamMeta>,
    tmp_seq: u64,
}

/// Thread-safe, crash-resilient on-disk LRU cache for raw CDN stream bytes.
#[derive(Clone)]
pub struct MediaCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl std::fmt::Debug for MediaCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (count, bytes) = self.stats();
        f.debug_struct("MediaCache")
            .field("entries", &count)
            .field("total_bytes", &bytes)
            .finish()
    }
}

impl MediaCache {
    /// Open or create a media cache inside `dir` bounded by `max_bytes`.
    pub fn open(dir: impl AsRef<Path>, max_bytes: u64) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        if dir.as_os_str().is_empty() {
            return Err(DeezerError::InvalidInput("mediacache: empty dir".into()));
        }
        fs::create_dir_all(&dir)?;

        let mut inner = CacheInner {
            dir,
            max_bytes,
            entries: HashMap::new(),
            total_bytes: 0,
            next_seq: 1,
            file_seq: 0,
            writing: HashSet::new(),
            metas: HashMap::new(),
            tmp_seq: 0,
        };
        inner.recover();

        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }

    /// Cache root directory.
    pub fn dir(&self) -> PathBuf {
        self.inner.lock().expect("cache lock poisoned").dir.clone()
    }

    /// Current `(entry_count, total_bytes)`.
    pub fn stats(&self) -> (usize, u64) {
        let g = self.inner.lock().expect("cache lock poisoned");
        (g.entries.len(), g.total_bytes)
    }

    /// Open a cached entry for reading and bump its LRU recency.
    pub fn get(&self, key: &str) -> Option<(File, u64)> {
        if key.is_empty() {
            return None;
        }
        let (path, size) = {
            let mut g = self.inner.lock().expect("cache lock poisoned");
            if !g.entries.contains_key(key) {
                return None;
            }
            g.next_seq += 1;
            let next_seq = g.next_seq;
            let e = g.entries.get_mut(key)?;
            e.access_seq = next_seq;
            (e.path.clone(), e.size)
        };

        match File::open(&path) {
            Ok(file) => {
                // Best-effort mtime bump so restart recovery preserves recency.
                let _ = file.set_modified(SystemTime::now());
                Some((file, size))
            }
            Err(_) => {
                // Raced with eviction or vanished on disk: prune stale index entry.
                let mut g = self.inner.lock().expect("cache lock poisoned");
                if let Some(cur) = g.entries.get(key)
                    && cur.path == path
                {
                    let old_size = cur.size;
                    g.entries.remove(key);
                    g.total_bytes = g.total_bytes.saturating_sub(old_size);
                }
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    /// Convenience helper: read an entire cached entry into memory.
    pub fn get_bytes(&self, key: &str) -> Option<Vec<u8>> {
        let (mut file, size) = self.get(key)?;
        let mut buf = Vec::with_capacity(size as usize);
        file.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    /// Check whether `key` is currently cached on disk without altering LRU order.
    pub fn contains(&self, key: &str) -> bool {
        self.inner
            .lock()
            .expect("cache lock poisoned")
            .entries
            .contains_key(key)
    }

    /// Begin an atomic write into the cache under `key`.
    ///
    /// The entry only becomes visible after [`CacheWriter::commit`] succeeds.
    /// Dropping the returned [`CacheWriter`] without calling `commit` deletes the
    /// temporary file and leaves any previous cached copy intact.
    pub fn put(&self, key: impl Into<String>) -> Result<CacheWriter> {
        let key = key.into();
        if key.is_empty() {
            return Err(DeezerError::InvalidInput("mediacache: empty key".into()));
        }

        let tmp_path = {
            let mut g = self.inner.lock().expect("cache lock poisoned");
            if g.writing.contains(&key) {
                return Err(DeezerError::InvalidInput(format!(
                    "mediacache: put already in progress for {key}"
                )));
            }
            g.writing.insert(key.clone());
            g.allocate_temp_path(".tmp-")
        };

        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => f,
            Err(e) => {
                let mut g = self.inner.lock().expect("cache lock poisoned");
                g.writing.remove(&key);
                return Err(e.into());
            }
        };

        Ok(CacheWriter {
            cache: self.clone(),
            key,
            tmp_path,
            file: Some(file),
            written: 0,
            finished: false,
        })
    }

    /// Store or overwrite stream metadata sidecar for `key` and persist `index.json`.
    pub fn put_meta(&self, key: impl Into<String>, meta: StreamMeta) -> Result<()> {
        let key = key.into();
        if key.is_empty() {
            return Err(DeezerError::InvalidInput("mediacache: empty key".into()));
        }
        let mut g = self.inner.lock().expect("cache lock poisoned");
        g.metas.insert(key, meta);
        g.save_index();
        Ok(())
    }

    /// Look up persisted [`StreamMeta`] by exact cache key (`"<track_id>.<FORMAT>"`).
    pub fn get_meta(&self, key: &str) -> Option<StreamMeta> {
        if key.is_empty() {
            return None;
        }
        self.inner
            .lock()
            .expect("cache lock poisoned")
            .metas
            .get(key)
            .cloned()
    }

    /// Look up persisted [`StreamMeta`] for any cached format of `track_id`
    /// (prefix `"<track_id>."`).
    pub fn get_meta_for_track(&self, track_id: &str) -> Option<StreamMeta> {
        if track_id.is_empty() {
            return None;
        }
        let prefix = format!("{track_id}.");
        let g = self.inner.lock().expect("cache lock poisoned");
        g.metas
            .iter()
            .find(|(k, _)| k.starts_with(&prefix))
            .map(|(_, v)| v.clone())
    }

    /// Remove all entries and metadata from the cache (directory itself is preserved).
    pub fn clear(&self) -> Result<()> {
        let (paths, dir) = {
            let mut g = self.inner.lock().expect("cache lock poisoned");
            let mut paths: Vec<PathBuf> = g.entries.values().map(|e| e.path.clone()).collect();
            g.entries.clear();
            g.metas.clear();
            g.total_bytes = 0;
            g.next_seq = 1;
            if let Ok(rd) = fs::read_dir(&g.dir) {
                for entry in rd.flatten() {
                    let name = entry.file_name();
                    let s = name.to_string_lossy();
                    if !s.starts_with("index.json")
                        && !s.ends_with(".tmp")
                        && !s.starts_with(".tmp-")
                    {
                        paths.push(entry.path());
                    }
                }
            }
            (paths, g.dir.clone())
        };

        for p in paths {
            let _ = fs::remove_file(p);
        }
        let _ = fs::remove_file(dir.join("index.json"));

        let mut g = self.inner.lock().expect("cache lock poisoned");
        g.save_index();
        Ok(())
    }
}

/// Atomic writer returned by [`MediaCache::put`].
pub struct CacheWriter {
    cache: MediaCache,
    key: String,
    tmp_path: PathBuf,
    file: Option<File>,
    written: u64,
    finished: bool,
}

impl CacheWriter {
    /// Bytes written so far.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Discard this write and remove the temporary file.
    pub fn abort(mut self) {
        self.cleanup_abort();
    }

    /// Flush, atomically rename into a unique `<hexKey>-<hexSeq>` filename,
    /// update the LRU index, evict old entries if over `max_bytes`, and persist `index.json`.
    pub fn commit(mut self) -> Result<u64> {
        if self.finished {
            return Ok(self.written);
        }
        self.finished = true;

        if let Some(mut f) = self.file.take() {
            f.flush()?;
        }

        if self.written == 0 {
            let _ = fs::remove_file(&self.tmp_path);
            let mut g = self.cache.inner.lock().expect("cache lock poisoned");
            g.writing.remove(&self.key);
            return Ok(0);
        }

        let final_path = {
            let mut g = self.cache.inner.lock().expect("cache lock poisoned");
            g.allocate_final_path(&self.key)
        };

        if let Err(e) = fs::rename(&self.tmp_path, &final_path) {
            let _ = fs::remove_file(&self.tmp_path);
            let mut g = self.cache.inner.lock().expect("cache lock poisoned");
            g.writing.remove(&self.key);
            return Err(e.into());
        }

        let old_path = {
            let mut g = self.cache.inner.lock().expect("cache lock poisoned");
            g.writing.remove(&self.key);
            let old = g.entries.get(&self.key).cloned();
            if let Some(ref old_entry) = old {
                g.total_bytes = g.total_bytes.saturating_sub(old_entry.size);
            }
            g.total_bytes += self.written;
            g.next_seq += 1;
            let seq = g.next_seq;
            g.entries.insert(
                self.key.clone(),
                CacheEntry {
                    path: final_path.clone(),
                    size: self.written,
                    access_seq: seq,
                },
            );
            old.map(|o| o.path)
        };

        if let Some(old_p) = old_path
            && old_p != final_path
        {
            let _ = fs::remove_file(old_p);
        }

        {
            let mut g = self.cache.inner.lock().expect("cache lock poisoned");
            g.evict_if_needed();
            g.save_index();
        }

        Ok(self.written)
    }

    fn cleanup_abort(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        drop(self.file.take());
        let _ = fs::remove_file(&self.tmp_path);
        let mut g = self.cache.inner.lock().expect("cache lock poisoned");
        g.writing.remove(&self.key);
    }
}

impl Write for CacheWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(ref mut f) = self.file else {
            return Err(io::Error::other("mediacache: write after close"));
        };
        let n = f.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ref mut f) = self.file {
            f.flush()?;
        }
        Ok(())
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        self.cleanup_abort();
    }
}

impl CacheInner {
    fn allocate_temp_path(&mut self, prefix: &str) -> PathBuf {
        let pid = std::process::id();
        loop {
            self.tmp_seq += 1;
            let candidate = self.dir.join(format!("{prefix}{pid}-{:x}", self.tmp_seq));
            if !candidate.exists() {
                return candidate;
            }
        }
    }

    fn allocate_final_path(&mut self, key: &str) -> PathBuf {
        let encoded = encode_key(key);
        loop {
            self.file_seq += 1;
            let candidate = self.dir.join(format!("{encoded}{FILE_SEP}{:x}", self.file_seq));
            if !candidate.exists() {
                return candidate;
            }
        }
    }

    fn recover(&mut self) {
        self.clean_temps();
        if let Some((ents, metas, next_seq, file_seq)) = self.load_index()
            && !ents.is_empty()
        {
            self.total_bytes = ents.values().map(|e| e.size).sum();
            self.entries = ents;
            self.metas = metas;
            self.next_seq = next_seq;
            self.file_seq = file_seq;
        } else {
            self.rebuild_from_fs();
        }
        self.reclaim_orphans();
    }

    fn clean_temps(&self) {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in rd.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.ends_with(".tmp") || s.starts_with(".tmp-") || s.starts_with("index.json.tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn load_index(
        &self,
    ) -> Option<(
        HashMap<String, CacheEntry>,
        HashMap<String, StreamMeta>,
        u64,
        u64,
    )> {
        let raw_bytes = fs::read(self.dir.join("index.json")).ok()?;
        let root: Value = serde_json::from_slice(&raw_bytes).ok()?;
        let entries_obj = root.get("entries")?.as_object()?;

        let mut max_seq = root.get("nextSeq").and_then(Value::as_u64).unwrap_or(0);
        let mut max_file_seq = root.get("fileSeq").and_then(Value::as_u64).unwrap_or(0);

        let mut valid_entries = HashMap::new();
        for (k, v) in entries_obj {
            if k.is_empty() {
                continue;
            }
            let Ok(ie) = serde_json::from_value::<IndexEntry>(v.clone()) else {
                continue;
            };
            if ie.file.is_empty() {
                continue;
            }
            let path = self.dir.join(&ie.file);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.len() != ie.size {
                continue;
            }
            max_seq = max_seq.max(ie.access_seq);
            if let Some((_, fseq)) = parse_file_name(&ie.file) {
                max_file_seq = max_file_seq.max(fseq);
            }
            valid_entries.insert(
                k.clone(),
                CacheEntry {
                    path,
                    size: ie.size,
                    access_seq: ie.access_seq,
                },
            );
        }

        // Tolerate individual corrupt meta entries without invalidating the whole index.
        let mut valid_metas = HashMap::new();
        if let Some(metas_obj) = root.get("metas").and_then(Value::as_object) {
            for (k, v) in metas_obj {
                if let Ok(m) = serde_json::from_value::<StreamMeta>(v.clone()) {
                    valid_metas.insert(k.clone(), m);
                }
            }
        }

        Some((valid_entries, valid_metas, max_seq + 1, max_file_seq))
    }

    fn rebuild_from_fs(&mut self) {
        self.entries.clear();
        self.metas.clear();
        self.total_bytes = 0;
        self.next_seq = 1;
        self.file_seq = 0;

        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };

        struct Cand {
            key: String,
            path: PathBuf,
            size: u64,
            mtime: SystemTime,
            seq: u64,
        }

        let mut best: HashMap<String, Cand> = HashMap::new();
        for entry in rd.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.ends_with(".tmp") || s.starts_with(".tmp-") || s.starts_with("index.json") {
                continue;
            }
            let Some((key, seq)) = parse_file_name(&s) else {
                continue;
            };
            self.file_seq = self.file_seq.max(seq);
            let path = entry.path();
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.len() == 0 {
                continue;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let replace = match best.get(&key) {
                None => true,
                Some(existing) => seq > existing.seq,
            };
            if replace {
                best.insert(
                    key.clone(),
                    Cand {
                        key,
                        path,
                        size: meta.len(),
                        mtime,
                        seq,
                    },
                );
            }
        }

        let mut cands: Vec<Cand> = best.into_values().collect();
        cands.sort_by_key(|c| (c.mtime, c.seq));

        for (i, c) in cands.into_iter().enumerate() {
            let access_seq = (i as u64) + 1;
            self.total_bytes += c.size;
            self.entries.insert(
                c.key,
                CacheEntry {
                    path: c.path,
                    size: c.size,
                    access_seq,
                },
            );
            self.next_seq = access_seq + 1;
        }
    }

    fn reclaim_orphans(&mut self) {
        let live: HashSet<String> = self
            .entries
            .values()
            .filter_map(|e| e.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();

        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };

        let mut max_seq = self.file_seq;
        for entry in rd.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("index.json") || s.ends_with(".tmp") || s.starts_with(".tmp-") {
                continue;
            }
            if let Some((_, seq)) = parse_file_name(&s) {
                max_seq = max_seq.max(seq);
            }
            if live.contains(s.as_ref()) {
                continue;
            }
            let _ = fs::remove_file(entry.path());
        }
        self.file_seq = max_seq;
    }

    fn evict_if_needed(&mut self) {
        while self.total_bytes > self.max_bytes && !self.entries.is_empty() {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| !self.writing.contains(*k))
                .min_by_key(|(_, e)| e.access_seq)
                .map(|(k, _)| k.clone());

            let Some(victim_key) = victim else {
                break;
            };

            let entry = self.entries.get(&victim_key).cloned().unwrap();
            match fs::remove_file(&entry.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    // Busy/undeletable file (e.g. open reader on Windows): keep accounting
                    // intact and retry on the next commit.
                    break;
                }
            }
            self.total_bytes = self.total_bytes.saturating_sub(entry.size);
            self.entries.remove(&victim_key);
            self.metas.remove(&victim_key);
        }
    }

    fn save_index(&mut self) {
        let mut entries = HashMap::with_capacity(self.entries.len());
        for (k, e) in &self.entries {
            if let Some(base) = e.path.file_name() {
                entries.insert(
                    k.clone(),
                    IndexEntry {
                        file: base.to_string_lossy().into_owned(),
                        size: e.size,
                        access_seq: e.access_seq,
                    },
                );
            }
        }
        let data = IndexData {
            entries,
            next_seq: self.next_seq,
            file_seq: self.file_seq,
            metas: self.metas.clone(),
        };
        let Ok(bytes) = serde_json::to_vec(&data) else {
            return;
        };
        let tmp_path = self.allocate_temp_path("index.json.tmp");
        let Ok(mut f) = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        else {
            return;
        };
        if f.write_all(&bytes).is_err() || f.flush().is_err() {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        drop(f);
        let _ = fs::rename(&tmp_path, self.dir.join("index.json"));
    }
}

/// Hex-encode a cache key so any arbitrary string becomes a safe, reversible filename prefix.
pub fn encode_key(key: &str) -> String {
    hex::encode(key.as_bytes())
}

/// Parse `<hexKey>-<hexSeq>` back into `(key, seq)`.
pub fn parse_file_name(name: &str) -> Option<(String, u64)> {
    let (hex_key, hex_seq) = name.rsplit_once(FILE_SEP)?;
    if hex_key.is_empty() || hex_seq.is_empty() {
        return None;
    }
    let key_bytes = hex::decode(hex_key).ok()?;
    let key = String::from_utf8(key_bytes).ok()?;
    let seq = u64::from_str_radix(hex_seq, 16).ok()?;
    Some((key, seq))
}
