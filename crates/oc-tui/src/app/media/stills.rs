//! Stills: the frame a video tile shows while nobody plays it (upstream
//! `media/stills.rs`, port-shaped). One decode at a time, off the draw path,
//! gated on scroll-rest (150 ms) or a tile staying near the screen (1 s);
//! the cache is bounded by count (~30 stills) instead of upstream's byte LRU.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How many stills the cache keeps beyond the ones near the screen.
const CACHE_COUNT: usize = 30;
/// A still waits until scrolling has stopped for this long.
const REST: Duration = Duration::from_millis(150);
/// Or until its tile has stayed near the screen for this long.
const STAY: Duration = Duration::from_secs(1);

/// One decoded poster frame: the graphics-store key it resolves under and
/// the video's duration for the tile badge.
#[derive(Clone)]
pub struct Still {
    pub frame_key: String,
    pub duration_ms: Option<u64>,
    pub used: u64,
}

#[derive(Default)]
pub struct Stills {
    cache: HashMap<String, Still>,
    clock: u64,
    reading: bool,
    scrolled_at: Option<Instant>,
    near_since: HashMap<String, Instant>,
}

/// The graphics-store key a still resolves under.
pub fn still_uri(uri: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    format!("video-still:{:016x}", hasher.finish())
}

impl Stills {
    pub fn scrolled(&mut self) {
        self.scrolled_at = Some(Instant::now());
    }

    pub fn get(&self, uri: &str) -> Option<&Still> {
        self.cache.get(uri)
    }

    pub fn reading(&self) -> bool {
        self.reading
    }

    /// Marks `near` as used (the tiles currently drawn) and drops the least
    /// recently used others beyond the cache bound.
    pub fn keep(&mut self, near: &[String]) {
        self.clock += 1;
        let now = self.clock;
        for uri in near {
            if let Some(still) = self.cache.get_mut(uri) {
                still.used = now;
            }
        }
        let mut others: Vec<(u64, String)> = self
            .cache
            .iter()
            .filter(|(uri, still)| still.used != now && !near.iter().any(|n| n == *uri))
            .map(|(uri, still)| (still.used, uri.clone()))
            .collect();
        others.sort_unstable_by_key(|(used, _)| std::cmp::Reverse(*used));
        for (dropped, (_, uri)) in others.into_iter().enumerate() {
            if dropped >= CACHE_COUNT {
                self.cache.remove(&uri);
            }
        }
    }

    /// Whether a still for `uri` is due: the scroll rested 150 ms, or the
    /// tile stayed near the screen for a second. Records the near sighting.
    pub fn due(&mut self, uri: &str) -> bool {
        let now = Instant::now();
        let since = *self.near_since.entry(uri.to_string()).or_insert(now);
        let rested = self.scrolled_at.map(|at| at + REST).unwrap_or_else(|| now);
        now >= rested.min(since + STAY)
    }

    pub fn insert(&mut self, uri: String, still: Still) {
        self.cache.insert(uri, still);
    }

    pub fn set_reading(&mut self, reading: bool) {
        self.reading = reading;
    }

    pub fn forget_far(&mut self, near: &[String]) {
        self.near_since
            .retain(|uri, _| near.iter().any(|n| n == uri));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_least_recently_used_beyond_bound() {
        let mut stills = Stills::default();
        for i in 0..(CACHE_COUNT + 5) {
            stills.insert(
                format!("u{i}"),
                Still {
                    frame_key: format!("k{i}"),
                    duration_ms: None,
                    used: 0,
                },
            );
        }
        stills.keep(&["u0".to_string()]);
        assert!(stills.get("u0").is_some());
        assert!(
            stills.cache.len() <= CACHE_COUNT + 1,
            "{}",
            stills.cache.len()
        );
    }
}
