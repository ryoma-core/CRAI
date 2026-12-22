use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::kv_cache::{KvCacheError, KvSequenceLease};

#[derive(Debug)]
struct Entry {
    lease: KvSequenceLease,
    last_used: u64,
}

#[derive(Default, Debug)]
struct State {
    entries: HashMap<String, Entry>,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KvPrefixCacheSnapshot {
    pub capacity: usize,
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Bounded, process-local prefix ownership cache.
///
/// Entries retain pool-owned KV blocks through KvSequenceLease. Physical backing exists
/// only when the source KvCachePool was created with a concrete backend allocator.
/// A backend must ensure shared blocks are immutable or copy-on-write before extending
/// a sequence. This cache does not manufacture or copy tensor contents.
#[derive(Clone, Debug)]
pub struct KvPrefixCache {
    capacity: usize,
    state: Arc<Mutex<State>>,
}

impl KvPrefixCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Retains a block-aligned prefix from an existing sequence.
    ///
    /// When full, the least-recently-used cache entry is evicted. Active sequence
    /// leases created from that entry keep their shared blocks alive.
    pub fn insert(
        &self,
        key: impl Into<String>,
        source: &KvSequenceLease,
        prefix_tokens: u64,
    ) -> Result<Option<String>, KvCacheError> {
        let key = key.into();
        if key.trim().is_empty() {
            return Err(KvCacheError::InvalidPrefixKey);
        }
        if prefix_tokens == 0 {
            return Err(KvCacheError::EmptyPrefix);
        }
        if self.capacity == 0 {
            return Err(KvCacheError::PrefixCacheDisabled);
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let next_clock = state.clock.saturating_add(1);
        // Include a monotonic cache generation in the internal lease ID so
        // replacing the same key never collides with its still-live old lease.
        let lease = source.fork_prefix(
            format!("prefix-cache:{key}:{next_clock}"),
            prefix_tokens,
        )?;
        state.clock = next_clock;
        let last_used = state.clock;
        state.entries.remove(&key);

        let evicted = if state.entries.len() >= self.capacity {
            let victim = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            if let Some(victim) = victim {
                state.entries.remove(&victim);
                state.evictions = state.evictions.saturating_add(1);
                Some(victim)
            } else {
                None
            }
        } else {
            None
        };

        state.entries.insert(key, Entry { lease, last_used });
        Ok(evicted)
    }

    /// Acquires an independent sequence lease sharing the cached prefix blocks.
    pub fn acquire(
        &self,
        key: &str,
        sequence_id: impl Into<String>,
    ) -> Result<Option<KvSequenceLease>, KvCacheError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.clock = state.clock.saturating_add(1);
        let last_used = state.clock;
        let Some(entry) = state.entries.get_mut(key) else {
            state.misses = state.misses.saturating_add(1);
            return Ok(None);
        };
        let lease = entry
            .lease
            .fork_prefix(sequence_id, entry.lease.token_count())?;
        entry.last_used = last_used;
        state.hits = state.hits.saturating_add(1);
        Ok(Some(lease))
    }

    pub fn invalidate(&self, key: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entries
            .remove(key)
            .is_some()
    }

    pub fn clear(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entries
            .clear();
    }

    pub fn snapshot(&self) -> KvPrefixCacheSnapshot {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        KvPrefixCacheSnapshot {
            capacity: self.capacity,
            entries: state.entries.len(),
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv_cache::KvCachePool;

    #[test]
    fn prefix_cache_acquires_shared_blocks_and_tracks_hits_and_misses() {
        let pool = KvCachePool::new(8, 8, 128).unwrap();
        let source = pool.allocate("source", 24).unwrap();
        let cache = KvPrefixCache::new(2);
        cache.insert("prompt-a", &source, 16).unwrap();

        assert!(cache.acquire("missing", "miss").unwrap().is_none());
        let hit = cache.acquire("prompt-a", "hit").unwrap().unwrap();
        assert_eq!(hit.token_count(), 16);
        assert_eq!(hit.block_ids(), &source.block_ids()[..2]);
        assert_eq!(pool.snapshot().shared_blocks, 2);

        let snapshot = cache.snapshot();
        assert_eq!(snapshot.hits, 1);
        assert_eq!(snapshot.misses, 1);
    }

    #[test]
    fn prefix_cache_evicts_lru_entry_without_invalidating_active_leases() {
        let pool = KvCachePool::new(8, 8, 128).unwrap();
        let first = pool.allocate("first", 16).unwrap();
        let second = pool.allocate("second", 16).unwrap();
        let cache = KvPrefixCache::new(2);
        cache.insert("first", &first, 16).unwrap();
        cache.insert("second", &second, 16).unwrap();

        // Touch first so second becomes the least-recently-used entry.
        let retained = cache.acquire("first", "active-first").unwrap().unwrap();
        assert_eq!(
            cache.insert("third", &first, 8).unwrap().as_deref(),
            Some("second")
        );
        assert!(cache.acquire("second", "gone").unwrap().is_none());
        assert!(cache.acquire("first", "still-cached").unwrap().is_some());

        // Evicting the cache reference cannot free blocks still owned by a request.
        assert_eq!(retained.block_ids(), first.block_ids());
        assert_eq!(cache.snapshot().evictions, 1);
    }

    #[test]
    fn invalid_prefix_insert_does_not_mutate_cache() {
        let pool = KvCachePool::new(8, 4, 128).unwrap();
        let source = pool.allocate("source", 16).unwrap();
        let cache = KvPrefixCache::new(1);
        assert_eq!(
            cache.insert("", &source, 8).unwrap_err(),
            KvCacheError::InvalidPrefixKey
        );
        assert_eq!(
            cache.insert("empty", &source, 0).unwrap_err(),
            KvCacheError::EmptyPrefix
        );
        assert_eq!(cache.snapshot().entries, 0);
    }
}

    #[test]
    fn replacing_a_prefix_key_releases_the_previous_cache_lease() {
        let pool = KvCachePool::new(8, 8, 128).unwrap();
        let source = pool.allocate("source", 24).unwrap();
        let cache = KvPrefixCache::new(2);
        cache.insert("prompt", &source, 16).unwrap();
        cache.insert("prompt", &source, 8).unwrap();

        assert_eq!(cache.snapshot().entries, 1);
        assert_eq!(pool.snapshot().active_sequences, 2);
        let replacement = cache.acquire("prompt", "replacement").unwrap().unwrap();
        assert_eq!(replacement.token_count(), 8);

        drop(source);
        drop(replacement);
        cache.clear();
        assert_eq!(pool.snapshot().active_sequences, 0);
        assert_eq!(pool.snapshot().free_blocks, 8);
    }
}
