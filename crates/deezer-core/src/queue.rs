//! Pure-Rust playback queue state machine (`PlayQueue`).
//!
//! Supports repeat (`Off`, `All`, `One`), Fisher-Yates shuffle preserving the
//! active track, `add_next`, `append`, `jump`, `remove`, `move_item`, `peek_next`
//! (for gapless preloading), and a bounded recent-listening history ring.

use std::collections::VecDeque;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

use crate::models::Track;

const DEFAULT_HISTORY_LIMIT: usize = 200;

/// Queue repeat behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    /// Cycle `Off -> All -> One -> Off`.
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

/// Pure-Rust playback queue state machine.
#[derive(Debug, Clone, Default)]
pub struct PlayQueue {
    /// Tracks in their canonical insertion order.
    items: Vec<Track>,
    /// Active playback order as indices into `items`.
    order: Vec<usize>,
    /// Current playback cursor as an index into `order`.
    position: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
    history: VecDeque<Track>,
    history_limit: usize,
}

impl PlayQueue {
    /// Create an empty playback queue.
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            order: Vec::new(),
            position: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            history: VecDeque::new(),
            history_limit: DEFAULT_HISTORY_LIMIT,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Canonical list of tracks in insertion order.
    pub fn items(&self) -> &[Track] {
        &self.items
    }

    /// Active playback order as indices into [`Self::items`].
    pub fn order_indices(&self) -> &[usize] {
        &self.order
    }

    /// Tracks in the active playback order (shuffled when shuffle is enabled).
    pub fn ordered_tracks(&self) -> Vec<&Track> {
        self.order
            .iter()
            .filter_map(|&idx| self.items.get(idx))
            .collect()
    }

    /// Currently active track, if any.
    pub fn current(&self) -> Option<&Track> {
        let pos = self.position?;
        let item_idx = *self.order.get(pos)?;
        self.items.get(item_idx)
    }

    /// Current cursor index within the active playback order.
    pub fn current_index(&self) -> Option<usize> {
        self.position
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.cycle();
        self.repeat
    }

    pub fn is_shuffled(&self) -> bool {
        self.shuffle
    }

    /// Toggle shuffle mode.
    ///
    /// - Turning shuffle ON performs a Fisher-Yates shuffle over all tracks while
    ///   pinning the currently playing track at order index `0` so playback never
    ///   jumps unexpectedly.
    /// - Turning shuffle OFF restores canonical insertion order and repositions
    ///   the cursor to the currently playing track's canonical index.
    pub fn set_shuffle(&mut self, enabled: bool) {
        let mut rng = rand::rng();
        self.set_shuffle_with_rng(enabled, &mut rng);
    }

    /// Deterministic shuffle toggle using a caller-supplied RNG (ideal for tests).
    pub fn set_shuffle_with_rng<R: rand::Rng + ?Sized>(&mut self, enabled: bool, rng: &mut R) {
        if self.shuffle == enabled {
            return;
        }
        self.shuffle = enabled;
        if self.items.is_empty() {
            self.order.clear();
            self.position = None;
            return;
        }

        let current_item_idx = self.position.and_then(|p| self.order.get(p).copied());

        if enabled {
            let mut rest: Vec<usize> = (0..self.items.len())
                .filter(|&i| Some(i) != current_item_idx)
                .collect();
            rest.shuffle(rng);
            self.order.clear();
            if let Some(cur) = current_item_idx {
                self.order.push(cur);
                self.order.extend(rest);
                self.position = Some(0);
            } else {
                self.order = rest;
                self.position = None;
            }
        } else {
            self.order = (0..self.items.len()).collect();
            self.position = current_item_idx;
        }
    }

    /// Restore queue state directly from a local or cloud-synced snapshot without
    /// mutating listening history or re-shuffling.
    ///
    /// - `items` holds the canonical (unshuffled) track list.
    /// - `order` (when valid and matching `items.len()`) holds the active playback
    ///   index order (used when `shuffle == true` and `originalQueue` was provided).
    pub fn restore_synced(
        &mut self,
        items: Vec<Track>,
        order: Option<Vec<usize>>,
        position: Option<usize>,
        repeat: RepeatMode,
        shuffle: bool,
    ) -> Option<&Track> {
        self.items = items;
        self.repeat = repeat;
        self.shuffle = shuffle;

        if self.items.is_empty() {
            self.order.clear();
            self.position = None;
            return None;
        }

        let valid_order = order.filter(|ord| {
            !ord.is_empty() && ord.iter().all(|&idx| idx < self.items.len())
        });
        self.order = valid_order.unwrap_or_else(|| (0..self.items.len()).collect());
        self.position = position
            .map(|p| p.min(self.order.len().saturating_sub(1)))
            .or(Some(0));
        self.current()
    }

    /// Replace the entire queue and select `start_index` (clamped if out of range).
    pub fn replace_all(&mut self, tracks: Vec<Track>, start_index: usize) -> Option<&Track> {
        if let Some(cur) = self.current().cloned() {
            self.push_history(cur);
        }
        self.items = tracks;
        if self.items.is_empty() {
            self.order.clear();
            self.position = None;
            return None;
        }
        let clamped = start_index.min(self.items.len() - 1);
        self.order = (0..self.items.len()).collect();
        self.position = Some(clamped);

        if self.shuffle {
            self.shuffle = false;
            self.set_shuffle(true);
        }
        self.current()
    }

    /// Append a track to the end of the queue.
    pub fn append(&mut self, track: Track) {
        let idx = self.items.len();
        self.items.push(track);
        self.order.push(idx);
        if self.position.is_none() {
            self.position = Some(0);
        }
    }

    /// Append multiple tracks to the end of the queue.
    pub fn extend<I: IntoIterator<Item = Track>>(&mut self, tracks: I) {
        for t in tracks {
            self.append(t);
        }
    }

    /// Insert a track immediately after the currently playing track (or at index 0 if empty).
    pub fn add_next(&mut self, track: Track) {
        let idx = self.items.len();
        self.items.push(track);
        match self.position {
            Some(pos) => {
                let insert_at = (pos + 1).min(self.order.len());
                self.order.insert(insert_at, idx);
            }
            None => {
                self.order.push(idx);
                self.position = Some(0);
            }
        }
    }

    /// Jump directly to `order_index` in the active playback order.
    pub fn jump(&mut self, order_index: usize) -> Option<&Track> {
        if order_index >= self.order.len() {
            return None;
        }
        if let Some(cur) = self.current().cloned() {
            self.push_history(cur);
        }
        self.position = Some(order_index);
        self.current()
    }

    /// Peek the track that will play next on natural track completion (for gapless preloading).
    ///
    /// Does not mutate queue state.
    pub fn peek_next(&self) -> Option<&Track> {
        let next_pos = self.next_position(true)?;
        let item_idx = *self.order.get(next_pos)?;
        self.items.get(item_idx)
    }

    /// Advance to the next track upon natural track finish (respects `RepeatMode::One`).
    pub fn next_track(&mut self) -> Option<&Track> {
        let next_pos = self.next_position(true)?;
        if let Some(cur) = self.current().cloned() {
            self.push_history(cur);
        }
        self.position = Some(next_pos);
        self.current()
    }

    /// Manual skip forward: advances past the current track even if `RepeatMode::One` is set,
    /// wrapping around when `RepeatMode::All` is active.
    pub fn skip_next(&mut self) -> Option<&Track> {
        let next_pos = self.next_position(false)?;
        if let Some(cur) = self.current().cloned() {
            self.push_history(cur);
        }
        self.position = Some(next_pos);
        self.current()
    }

    /// Move to the previous track in the active playback order.
    /// Wraps to the end when `RepeatMode::All` is active.
    pub fn prev_track(&mut self) -> Option<&Track> {
        let pos = self.position?;
        if self.order.is_empty() {
            return None;
        }
        let prev_pos = if pos > 0 {
            pos - 1
        } else if self.repeat == RepeatMode::All {
            self.order.len() - 1
        } else {
            return None;
        };
        self.position = Some(prev_pos);
        self.current()
    }

    /// Remove the track at `order_index` in the active playback order.
    pub fn remove(&mut self, order_index: usize) -> Option<Track> {
        if order_index >= self.order.len() {
            return None;
        }
        let item_idx = self.order.remove(order_index);
        let removed = self.items.remove(item_idx);

        // Re-index remaining pointers into `self.items`.
        for idx in &mut self.order {
            if *idx > item_idx {
                *idx -= 1;
            }
        }

        if self.order.is_empty() {
            self.position = None;
        } else if let Some(pos) = self.position {
            if order_index < pos {
                self.position = Some(pos - 1);
            } else if order_index == pos && pos >= self.order.len() {
                self.position = Some(self.order.len() - 1);
            }
        }

        Some(removed)
    }

    /// Move a track from `from` to `to` within the active playback order while
    /// keeping `position` pointing at the same currently playing track.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.order.len();
        if from >= len || to >= len {
            return false;
        }
        if from == to {
            return true;
        }

        let elem = self.order.remove(from);
        self.order.insert(to, elem);

        if let Some(pos) = self.position {
            let new_pos = if pos == from {
                to
            } else if from < pos && pos <= to {
                pos - 1
            } else if to <= pos && pos < from {
                pos + 1
            } else {
                pos
            };
            self.position = Some(new_pos);
        }

        // When not shuffled, keep canonical `items` aligned with `order` so
        // toggling shuffle later preserves the user's manual ordering.
        if !self.shuffle {
            let track = self.items.remove(from);
            self.items.insert(to, track);
            self.order = (0..self.items.len()).collect();
        }

        true
    }

    /// Remove all tracks from the queue (history is preserved).
    pub fn clear(&mut self) {
        self.items.clear();
        self.order.clear();
        self.position = None;
    }

    /// Recently played tracks (most recent at the back).
    pub fn history(&self) -> &VecDeque<Track> {
        &self.history
    }

    fn next_position(&self, honor_repeat_one: bool) -> Option<usize> {
        let pos = self.position?;
        if self.order.is_empty() {
            return None;
        }
        if honor_repeat_one && self.repeat == RepeatMode::One {
            return Some(pos);
        }
        if pos + 1 < self.order.len() {
            Some(pos + 1)
        } else if self.repeat == RepeatMode::All {
            Some(0)
        } else {
            None
        }
    }

    fn push_history(&mut self, track: Track) {
        if self.history_limit == 0 {
            self.history_limit = DEFAULT_HISTORY_LIMIT;
        }
        if self.history.len() >= self.history_limit {
            self.history.pop_front();
        }
        self.history.push_back(track);
    }
}
