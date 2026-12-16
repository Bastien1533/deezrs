//! Pure-Rust, read-only library diffing and pre-flight reorder safety validation.
//!
//! Zero UI and zero OS-specific dependencies.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::{DeezerError, Result};
use crate::models::{Album, ArtistInfo, Playlist, RecentlyPlayedItem, Track};

/// Sync status for the read-only Cloud Library pull engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LibrarySyncStatus {
    #[default]
    Idle,
    Syncing,
    Synced {
        at_unix: u64,
    },
    Offline,
    Error(String),
}

impl LibrarySyncStatus {
    pub fn short_label(&self) -> String {
        match self {
            Self::Idle => "Idle".to_string(),
            Self::Syncing => "Syncing…".to_string(),
            Self::Synced { .. } => "Synced".to_string(),
            Self::Offline => "Offline".to_string(),
            Self::Error(_) => "Sync error".to_string(),
        }
    }
}

/// Snapshot of user library collections pulled from Deezer (read-only).
#[derive(Debug, Clone, Default)]
pub struct LibrarySnapshot {
    pub playlists: Vec<Playlist>,
    pub favorites: Vec<Track>,
    pub saved_albums: Vec<Album>,
    pub favorite_artists: Vec<ArtistInfo>,
    pub recently_played: Vec<RecentlyPlayedItem>,
}

/// Result of comparing a previous [`LibrarySnapshot`] with a freshly pulled one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryDiff {
    pub playlists_changed: bool,
    /// IDs of playlists whose `checksum`, `date_mod`, `track_count`, or `name` changed
    /// (so an open `PlaylistDetail` view knows to re-fetch tracks).
    pub changed_playlist_ids: Vec<String>,
    pub favorites_changed: bool,
    pub saved_albums_changed: bool,
    pub favorite_artists_changed: bool,
    pub history_changed: bool,
}

impl LibraryDiff {
    pub fn any_changed(&self) -> bool {
        self.playlists_changed
            || !self.changed_playlist_ids.is_empty()
            || self.favorites_changed
            || self.saved_albums_changed
            || self.favorite_artists_changed
            || self.history_changed
    }
}

/// Compute a fine-grained diff between `prev` and `next` snapshots without mutating anything.
///
/// Unchanged collections produce `false` so UI lists keep scroll position and avoid redundant redraws.
pub fn diff_library(prev: &LibrarySnapshot, next: &LibrarySnapshot) -> LibraryDiff {
    let prev_playlists: HashMap<&str, &Playlist> = prev
        .playlists
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();

    let playlists_changed = prev.playlists.len() != next.playlists.len()
        || prev
            .playlists
            .iter()
            .zip(next.playlists.iter())
            .any(|(a, b)| !playlist_meta_equal(a, b));

    let mut changed_playlist_ids = Vec::new();
    for p in &next.playlists {
        match prev_playlists.get(p.id.as_str()) {
            Some(old) if !playlist_content_equal(old, p) => {
                changed_playlist_ids.push(p.id.clone());
            }
            None => {
                changed_playlist_ids.push(p.id.clone());
            }
            _ => {}
        }
    }

    let favorites_changed =
        prev.favorites.len() != next.favorites.len()
            || prev
                .favorites
                .iter()
                .zip(next.favorites.iter())
                .any(|(a, b)| a.id != b.id);

    let saved_albums_changed = prev.saved_albums.len() != next.saved_albums.len()
        || prev
            .saved_albums
            .iter()
            .zip(next.saved_albums.iter())
            .any(|(a, b)| a.id != b.id);

    let favorite_artists_changed = prev.favorite_artists.len() != next.favorite_artists.len()
        || prev
            .favorite_artists
            .iter()
            .zip(next.favorite_artists.iter())
            .any(|(a, b)| a.id != b.id);

    let history_changed = prev.recently_played.len() != next.recently_played.len()
        || prev
            .recently_played
            .iter()
            .zip(next.recently_played.iter())
            .any(|(a, b)| a.dedup_key() != b.dedup_key());

    LibraryDiff {
        playlists_changed,
        changed_playlist_ids,
        favorites_changed,
        saved_albums_changed,
        favorite_artists_changed,
        history_changed,
    }
}

fn playlist_meta_equal(a: &Playlist, b: &Playlist) -> bool {
    a.id == b.id
        && a.name == b.name
        && a.owner == b.owner
        && a.owner_id == b.owner_id
        && a.is_loved_track == b.is_loved_track
        && a.track_count == b.track_count
        && a.checksum == b.checksum
        && a.date_mod == b.date_mod
        && a.artwork_url == b.artwork_url
}

fn playlist_content_equal(a: &Playlist, b: &Playlist) -> bool {
    a.track_count == b.track_count
        && a.checksum == b.checksum
        && a.date_mod == b.date_mod
        && a.name == b.name
}

/// Validate that `proposed_ids` is a strict permutation (exact same multiset of track IDs)
/// of `current_ids`, guaranteeing `playlist.updateOrder` can never drop, add, or corrupt tracks.
pub fn validate_reorder_permutation(current_ids: &[String], proposed_ids: &[String]) -> Result<()> {
    if current_ids.is_empty() || proposed_ids.is_empty() {
        return Err(DeezerError::WriteGuardRejected {
            reason: "cannot reorder an empty playlist".to_string(),
        });
    }
    if current_ids.len() != proposed_ids.len() {
        return Err(DeezerError::WriteGuardRejected {
            reason: format!(
                "reorder track count mismatch (playlist has {}, submitted {})",
                current_ids.len(),
                proposed_ids.len()
            ),
        });
    }
    if proposed_ids.iter().any(|id| id.trim().is_empty()) {
        return Err(DeezerError::WriteGuardRejected {
            reason: "reorder list contains an empty track id".to_string(),
        });
    }

    let mut counts: HashMap<&str, isize> = HashMap::with_capacity(current_ids.len());
    for id in current_ids {
        *counts.entry(id.as_str()).or_insert(0) += 1;
    }
    for id in proposed_ids {
        let entry = counts.entry(id.as_str()).or_insert(0);
        *entry -= 1;
        if *entry < 0 {
            return Err(DeezerError::WriteGuardRejected {
                reason: format!("reorder list contains unexpected or extra track id {id}"),
            });
        }
    }
    if counts.values().any(|&c| c != 0) {
        return Err(DeezerError::WriteGuardRejected {
            reason: "reorder list is missing one or more tracks from the playlist".to_string(),
        });
    }
    Ok(())
}
