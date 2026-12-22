use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KvCacheError {
    InvalidConfiguration,
    SequenceCannotShrink {
        current_tokens: u64,
        requested_tokens: u64,
    },
    PrefixOutOfRange {
        current_tokens: u64,
        requested_tokens: u64,
    },
    PrefixMustBeBlockAligned {
        block_tokens: u32,
        requested_tokens: u64,
    },
    CapacityExceeded {
        requested_blocks: usize,
        free_blocks: usize,
    },
    ArithmeticOverflow,
    BackingProvider(String),
    BackingSizeMismatch {
        expected_bytes: u64,
        actual_bytes: u64,
    },
    InvalidPrefixKey,
    EmptyPrefix,
    PrefixCacheDisabled,
}
impl std::fmt::Display for KvCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid KV cache pool configuration"),
            Self::SequenceCannotShrink {
                current_tokens,
                requested_tokens,
            } => write!(
                f,
                "cannot shrink KV sequence from {current_tokens} to {requested_tokens}"
            ),
            Self::PrefixOutOfRange {
                current_tokens,
                requested_tokens,
            } => write!(
                f,
                "prefix {requested_tokens} exceeds sequence length {current_tokens}"
            ),
            Self::PrefixMustBeBlockAligned {
                block_tokens,
                requested_tokens,
            } => write!(
                f,
                "prefix {requested_tokens} must align to {block_tokens}-token blocks"
            ),
            Self::CapacityExceeded {
                requested_blocks,
                free_blocks,
            } => write!(
                f,
                "KV cache needs {requested_blocks} blocks but only {free_blocks} are free"
            ),
            Self::ArithmeticOverflow => f.write_str("KV cache arithmetic overflow"),
            Self::BackingProvider(message) => write!(f, "KV backing allocator failed: {message}"),
            Self::BackingSizeMismatch {
                expected_bytes,
                actual_bytes,
            } => write!(
                f,
                "KV backing allocator returned {actual_bytes} bytes, expected {expected_bytes}"
            ),
            Self::InvalidPrefixKey => f.write_str("KV prefix cache key must not be empty"),
            Self::EmptyPrefix => f.write_str("KV prefix cache cannot retain an empty prefix"),
            Self::PrefixCacheDisabled => f.write_str("KV prefix cache is disabled"),
        }
    }
}
impl std::error::Error for KvCacheError {}

#[derive(Debug)]
struct PoolState {
    references: Vec<u32>,
    free: Vec<usize>,
    active_sequences: usize,
}
/// Backend-owned allocation containing the actual KV tensor storage. The runtime
/// retains this object for the lifetime of every pool/sequence lease.
pub trait KvBackingAllocation: Send + Sync + std::fmt::Debug {
    fn len_bytes(&self) -> u64;
}

/// Concrete inference adapters implement this using their supported KV allocator.
/// A successful allocation must remain valid until the returned Arc is dropped.
pub trait KvBackingAllocator: Send + Sync {
    fn allocate(&self, bytes: u64) -> Result<Arc<dyn KvBackingAllocation>, String>;
}

#[derive(Debug)]
struct PoolInner {
    block_tokens: u32,
    bytes_per_token: u64,
    backing: Option<Arc<dyn KvBackingAllocation>>,
    state: Mutex<PoolState>,
}

#[derive(Clone, Debug)]
pub struct KvCachePool {
    inner: Arc<PoolInner>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KvCacheSnapshot {
    pub block_tokens: u32,
    pub total_blocks: usize,
    pub free_blocks: usize,
    pub allocated_blocks: usize,
    pub shared_blocks: usize,
    pub block_bytes: u64,
    pub allocated_bytes: u64,
    /// Full physical backing capacity, zero for metadata-only pools.
    pub backing_allocated_bytes: u64,
    pub active_sequences: usize,
}

impl KvCachePool {
    /// Creates a metadata allocator. bytes_per_token is aggregate K+V storage across
    /// all model layers and KV heads. This does not allocate CUDA memory or KV tensors.
    pub fn new(
        block_tokens: u32,
        block_count: usize,
        bytes_per_token: u64,
    ) -> Result<Self, KvCacheError> {
        if block_tokens == 0 || block_count == 0 || bytes_per_token == 0 {
            return Err(KvCacheError::InvalidConfiguration);
        }
        (block_tokens as u64)
            .checked_mul(bytes_per_token)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        Self::new_inner(block_tokens, block_count, bytes_per_token, None)
    }

    /// Creates a pool backed by an allocation owned by the selected inference
    /// backend. This is the bridge from metadata-only block ownership to real KV
    /// storage; the adapter remains responsible for tensor layout and device memory.
    pub fn new_with_allocator(
        block_tokens: u32,
        block_count: usize,
        bytes_per_token: u64,
        allocator: &dyn KvBackingAllocator,
    ) -> Result<Self, KvCacheError> {
        if block_tokens == 0 || block_count == 0 || bytes_per_token == 0 {
            return Err(KvCacheError::InvalidConfiguration);
        }
        let block_bytes = u64::from(block_tokens)
            .checked_mul(bytes_per_token)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        let total_bytes = block_bytes
            .checked_mul(u64::try_from(block_count).map_err(|_| KvCacheError::ArithmeticOverflow)?)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        let backing = allocator
            .allocate(total_bytes)
            .map_err(KvCacheError::BackingProvider)?;
        if backing.len_bytes() != total_bytes {
            return Err(KvCacheError::BackingSizeMismatch {
                expected_bytes: total_bytes,
                actual_bytes: backing.len_bytes(),
            });
        }
        Self::new_inner(block_tokens, block_count, bytes_per_token, Some(backing))
    }

    fn new_inner(
        block_tokens: u32,
        block_count: usize,
        bytes_per_token: u64,
        backing: Option<Arc<dyn KvBackingAllocation>>,
    ) -> Result<Self, KvCacheError> {
        if block_tokens == 0 || block_count == 0 || bytes_per_token == 0 {
            return Err(KvCacheError::InvalidConfiguration);
        }
        u64::from(block_tokens)
            .checked_mul(bytes_per_token)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        Ok(Self {
            inner: Arc::new(PoolInner {
                block_tokens,
                bytes_per_token,
                backing,
                state: Mutex::new(PoolState {
                    references: vec![0; block_count],
                    free: (0..block_count).rev().collect(),
                    active_sequences: 0,
                }),
            }),
        })
    }

    pub fn has_backing_storage(&self) -> bool {
        self.inner.backing.is_some()
    }

    pub fn allocate(
        &self,
        sequence_id: impl Into<String>,
        token_count: u64,
    ) -> Result<KvSequenceLease, KvCacheError> {
        let required = self.blocks_for_tokens(token_count)?;
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if required > state.free.len() {
            return Err(KvCacheError::CapacityExceeded {
                requested_blocks: required,
                free_blocks: state.free.len(),
            });
        }
        let active_sequences = state
            .active_sequences
            .checked_add(1)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        let blocks = take_blocks(&mut state, required);
        state.active_sequences = active_sequences;
        Ok(KvSequenceLease {
            inner: self.inner.clone(),
            sequence_id: sequence_id.into(),
            token_count,
            blocks,
            active: true,
        })
    }
    pub fn snapshot(&self) -> KvCacheSnapshot {
        let s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        let allocated = s.references.iter().filter(|n| **n > 0).count();
        let shared = s.references.iter().filter(|n| **n > 1).count();
        let block_bytes =
            (self.inner.block_tokens as u64).saturating_mul(self.inner.bytes_per_token);
        KvCacheSnapshot {
            block_tokens: self.inner.block_tokens,
            total_blocks: s.references.len(),
            free_blocks: s.free.len(),
            allocated_blocks: allocated,
            shared_blocks: shared,
            block_bytes,
            allocated_bytes: block_bytes.saturating_mul(allocated as u64),
            backing_allocated_bytes: self
                .inner
                .backing
                .as_ref()
                .map_or(0, |backing| backing.len_bytes()),
            active_sequences: s.active_sequences,
        }
    }
    fn blocks_for_tokens(&self, tokens: u64) -> Result<usize, KvCacheError> {
        if tokens == 0 {
            return Ok(0);
        }
        let b = self.inner.block_tokens as u64;
        let rounded = tokens
            .checked_add(b - 1)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        usize::try_from(rounded / b).map_err(|_| KvCacheError::ArithmeticOverflow)
    }
}
fn take_blocks(s: &mut PoolState, count: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let id = s
            .free
            .pop()
            .expect("free capacity checked before allocation");
        s.references[id] = 1;
        out.push(id);
    }
    out
}

#[derive(Debug)]
pub struct KvSequenceLease {
    inner: Arc<PoolInner>,
    sequence_id: String,
    token_count: u64,
    blocks: Vec<usize>,
    active: bool,
}
impl KvSequenceLease {
    pub fn sequence_id(&self) -> &str {
        &self.sequence_id
    }
    pub fn token_count(&self) -> u64 {
        self.token_count
    }
    pub fn block_ids(&self) -> &[usize] {
        &self.blocks
    }
    pub fn extend_to(&mut self, requested_tokens: u64) -> Result<(), KvCacheError> {
        if requested_tokens < self.token_count {
            return Err(KvCacheError::SequenceCannotShrink {
                current_tokens: self.token_count,
                requested_tokens,
            });
        }
        let b = self.inner.block_tokens as u64;
        let rounded = requested_tokens
            .checked_add(b - 1)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        let required =
            usize::try_from(rounded / b).map_err(|_| KvCacheError::ArithmeticOverflow)?;
        let additional = required.saturating_sub(self.blocks.len());
        let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if additional > s.free.len() {
            return Err(KvCacheError::CapacityExceeded {
                requested_blocks: additional,
                free_blocks: s.free.len(),
            });
        }
        self.blocks.extend(take_blocks(&mut s, additional));
        self.token_count = requested_tokens;
        Ok(())
    }
    /// Shares an immutable, block-aligned prefix. Backends must use copy-on-write
    /// or otherwise prevent mutation of blocks still referenced by another sequence.
    pub fn fork_prefix(
        &self,
        new_id: impl Into<String>,
        prefix_tokens: u64,
    ) -> Result<KvSequenceLease, KvCacheError> {
        if prefix_tokens > self.token_count {
            return Err(KvCacheError::PrefixOutOfRange {
                current_tokens: self.token_count,
                requested_tokens: prefix_tokens,
            });
        }
        let b = self.inner.block_tokens as u64;
        if !prefix_tokens.is_multiple_of(b) {
            return Err(KvCacheError::PrefixMustBeBlockAligned {
                block_tokens: self.inner.block_tokens,
                requested_tokens: prefix_tokens,
            });
        }
        let count =
            usize::try_from(prefix_tokens / b).map_err(|_| KvCacheError::ArithmeticOverflow)?;
        let shared = self
            .blocks
            .get(..count)
            .ok_or(KvCacheError::PrefixOutOfRange {
                current_tokens: self.token_count,
                requested_tokens: prefix_tokens,
            })?
            .to_vec();
        let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        let active_sequences = s
            .active_sequences
            .checked_add(1)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        if shared.iter().any(|id| s.references[*id] == u32::MAX) {
            return Err(KvCacheError::ArithmeticOverflow);
        }
        for id in &shared {
            s.references[*id] += 1;
        }
        s.active_sequences = active_sequences;
        Ok(KvSequenceLease {
            inner: self.inner.clone(),
            sequence_id: new_id.into(),
            token_count: prefix_tokens,
            blocks: shared,
            active: true,
        })
    }
    fn release(&mut self) {
        if !self.active {
            return;
        }
        let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        for id in self.blocks.drain(..) {
            let refs = &mut s.references[id];
            *refs = refs.saturating_sub(1);
            if *refs == 0 {
                s.free.push(id);
            }
        }
        s.active_sequences = s.active_sequences.saturating_sub(1);
        self.active = false;
    }
}
impl Drop for KvSequenceLease {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct FakeBacking(u64);
    impl KvBackingAllocation for FakeBacking {
        fn len_bytes(&self) -> u64 {
            self.0
        }
    }
    struct FakeAllocator {
        returned_bytes: Option<u64>,
    }
    impl KvBackingAllocator for FakeAllocator {
        fn allocate(&self, bytes: u64) -> Result<Arc<dyn KvBackingAllocation>, String> {
            Ok(Arc::new(FakeBacking(self.returned_bytes.unwrap_or(bytes))))
        }
    }

    #[test]
    fn backend_backing_is_retained_and_reported() {
        let pool = KvCachePool::new_with_allocator(
            16,
            4,
            1024,
            &FakeAllocator {
                returned_bytes: None,
            },
        )
        .unwrap();
        assert!(pool.has_backing_storage());
        assert_eq!(pool.snapshot().backing_allocated_bytes, 65_536);
        let sequence = pool.allocate("session", 32).unwrap();
        assert_eq!(pool.snapshot().allocated_bytes, 32_768);
        drop(pool);
        assert_eq!(sequence.block_ids().len(), 2);
    }

    #[test]
    fn backend_backing_size_mismatch_is_rejected() {
        assert_eq!(
            KvCachePool::new_with_allocator(
                16,
                4,
                1024,
                &FakeAllocator {
                    returned_bytes: Some(1)
                }
            )
            .unwrap_err(),
            KvCacheError::BackingSizeMismatch {
                expected_bytes: 65_536,
                actual_bytes: 1,
            }
        );
    }

    #[test]
    fn metadata_only_pool_does_not_claim_physical_backing() {
        let pool = KvCachePool::new(16, 4, 1024).unwrap();
        assert!(!pool.has_backing_storage());
        assert_eq!(pool.snapshot().backing_allocated_bytes, 0);
    }

    #[test]
    fn blocks_are_released_when_sequence_drops() {
        let pool = KvCachePool::new(16, 4, 1024).unwrap();
        {
            let seq = pool.allocate("a", 17).unwrap();
            assert_eq!(seq.block_ids().len(), 2);
            assert_eq!(pool.snapshot().allocated_blocks, 2);
        }
        assert_eq!(pool.snapshot().free_blocks, 4);
    }
    #[test]
    fn failed_extension_is_atomic() {
        let pool = KvCachePool::new(8, 2, 256).unwrap();
        let mut seq = pool.allocate("a", 8).unwrap();
        assert_eq!(
            seq.extend_to(24).unwrap_err(),
            KvCacheError::CapacityExceeded {
                requested_blocks: 2,
                free_blocks: 1
            }
        );
        assert_eq!(seq.token_count(), 8);
        assert_eq!(pool.snapshot().allocated_blocks, 1);
    }
    #[test]
    fn prefix_blocks_are_shared_until_last_owner_releases() {
        let pool = KvCachePool::new(8, 4, 512).unwrap();
        let original = pool.allocate("original", 24).unwrap();
        let fork = original.fork_prefix("fork", 16).unwrap();
        assert_eq!(fork.block_ids(), &original.block_ids()[..2]);
        assert_eq!(pool.snapshot().shared_blocks, 2);
        drop(original);
        assert_eq!(pool.snapshot().allocated_blocks, 2);
        drop(fork);
        assert_eq!(pool.snapshot().free_blocks, 4);
    }
    #[test]
    fn unaligned_prefix_is_rejected_without_pool_mutation() {
        let pool = KvCachePool::new(16, 4, 128).unwrap();
        let original = pool.allocate("original", 32).unwrap();
        assert!(matches!(
            original.fork_prefix("fork", 17),
            Err(KvCacheError::PrefixMustBeBlockAligned { .. })
        ));
        assert_eq!(pool.snapshot().shared_blocks, 0);
    }
}
