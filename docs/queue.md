# Playback Queue (`PlayQueue`)

**File:** `crates/deezer-core/src/queue.rs`

Pure-Rust queue state machine managing canonical tracks (`items`) and an active playback ordering (`order` + `position`).

## Key Operations

- **Mutation:** `replace_all(tracks, start_index)`, `append`, `extend`, `add_next` (inserts directly after current track), `remove(order_index)`, `move_item(from, to)`, `clear`.
- **Navigation:**
  - `next_track()` — natural track completion; repeats current on `RepeatMode::One`, wraps on `RepeatMode::All`.
  - `skip_next()` — manual skip; advances even under `RepeatMode::One`.
  - `prev_track()`, `jump(order_index)`.
  - `peek_next()` — non-mutating lookahead used by `deezer-audio` for gapless preloading.
- **Shuffle (`set_shuffle` / `set_shuffle_with_rng`):** Fisher-Yates shuffle that pins the currently playing track at order index `0`; disabling shuffle restores canonical order and updates the cursor to the same track.
- **History:** Bounded `VecDeque<Track>` (200 entries) recording previously played tracks.
