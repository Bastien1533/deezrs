# Encrypted On-Disk Media Cache (`MediaCache`)

**File:** `crates/deezer-core/src/cache.rs`

Thread-safe, size-bounded LRU cache for raw CDN stream bytes (Blowfish ciphertext for tracks — never plaintext audio). Cache directory is passed in explicitly (`MediaCache::open(dir, max_bytes)`).

## Design

- **Keying:** Keys use `"<track_id>.<FORMAT>"` (e.g. `"12345.MP3_320"`).
- **Unique filenames:** Every commit gets a fresh `<hexKey>-<hexSeq>` filename so replacing a key never overwrites a file currently held open by a reader (Windows-safe).
- **Atomic commits:** `put(key)` returns a `CacheWriter` writing to `.tmp-*`. The entry becomes visible only on `commit()`, which flushes, renames atomically, updates LRU accounting, evicts oldest entries until `total_bytes <= max_bytes` (skipping actively written keys), and atomically rewrites `index.json`. Dropping without `commit()` deletes the temp file.
- **Stream metadata sidecar:** `put_meta`, `get_meta`, and `get_meta_for_track` persist `StreamMeta` (`format`, `encrypted`, `gain_db`, `preview`, `duration_ms`) in `index.json` for zero-network offline playback.
- **Crash recovery (`recover()`):** On startup, removes `.tmp*` files, validates `index.json` sizes (tolerating individual corrupt meta entries), falls back to rebuilding from `<hexKey>-<hexSeq>` filenames ordered by mtime if `index.json` is missing/corrupt, and deletes unreferenced orphan files.
