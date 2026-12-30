use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use crate::pinned_memory::{CudaContext, CudaDeviceBuffer, CudaDeviceMemoryProvider};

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
    InvalidBlockId {
        block_id: usize,
        total_blocks: usize,
    },
    InvalidSequenceId,
    DuplicateSequenceId(String),
    SequencePoolMismatch,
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
            Self::InvalidBlockId {
                block_id,
                total_blocks,
            } => {
                write!(
                    f,
                    "KV block {block_id} is outside pool capacity {total_blocks}"
                )
            }
            Self::InvalidSequenceId => f.write_str("KV sequence ID must not be empty"),
            Self::DuplicateSequenceId(id) => write!(f, "KV sequence ID is already active: {id}"),
            Self::SequencePoolMismatch => {
                f.write_str("KV sequence lease belongs to a different model pool")
            }
        }
    }
}
impl std::error::Error for KvCacheError {}

#[derive(Debug)]
struct PoolState {
    references: Vec<u32>,
    free: Vec<usize>,
    active_sequences: usize,
    sequence_ids: HashSet<String>,
}
/// Backend-owned allocation containing the actual KV tensor storage. The runtime
/// retains this object for the lifetime of every pool/sequence lease.
pub trait KvBackingAllocation: Send + Sync + std::fmt::Debug {
    fn len_bytes(&self) -> u64;
    fn device_handle(&self) -> Option<u64> {
        None
    }
    fn device_context_id(&self) -> Option<u64> {
        None
    }
}

/// Concrete inference adapters implement this using their supported KV allocator.
/// A successful allocation must remain valid until the returned Arc is dropped.
pub trait KvBackingAllocator: Send + Sync {
    fn allocate(&self, bytes: u64) -> Result<Arc<dyn KvBackingAllocation>, String>;
}

/// Owns a real device allocation for the lifetime of a KV pool. The device handle
/// is opaque to RuntimeCore; only the backend that created it may interpret it.
pub struct CudaKvBackingAllocation {
    buffer: CudaDeviceBuffer,
}
impl std::fmt::Debug for CudaKvBackingAllocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CudaKvBackingAllocation")
            .field("context_id", &self.buffer.context_id())
            .field("device_ordinal", &self.buffer.device_ordinal())
            .field("handle", &self.buffer.handle())
            .field("len_bytes", &self.buffer.len())
            .finish()
    }
}
impl KvBackingAllocation for CudaKvBackingAllocation {
    fn len_bytes(&self) -> u64 {
        self.buffer.len()
    }
    fn device_handle(&self) -> Option<u64> {
        Some(self.buffer.handle())
    }
    fn device_context_id(&self) -> Option<u64> {
        Some(self.buffer.context_id())
    }
}
impl CudaKvBackingAllocation {
    pub fn device_handle(&self) -> u64 {
        self.buffer.handle()
    }
    pub fn context_id(&self) -> u64 {
        self.buffer.context_id()
    }
}

/// Bridges RuntimeCore's KV pool allocator to the CUDA allocator owned by the
/// selected inference backend. The provider must allocate in the same context
/// that the backend uses for KV tensor access.
#[derive(Clone)]
pub struct CudaKvBackingAllocator {
    context: CudaContext,
    provider: Arc<dyn CudaDeviceMemoryProvider>,
}
impl std::fmt::Debug for CudaKvBackingAllocator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CudaKvBackingAllocator")
            .field("context_id", &self.context.context_id())
            .field("device_ordinal", &self.context.device_ordinal())
            .finish_non_exhaustive()
    }
}
impl CudaKvBackingAllocator {
    pub fn new(context: CudaContext, provider: Arc<dyn CudaDeviceMemoryProvider>) -> Self {
        Self { context, provider }
    }
    pub fn context(&self) -> &CudaContext {
        &self.context
    }
}
impl KvBackingAllocator for CudaKvBackingAllocator {
    fn allocate(&self, bytes: u64) -> Result<Arc<dyn KvBackingAllocation>, String> {
        if bytes == 0 {
            return Err("CUDA KV backing allocation must be non-zero".into());
        }
        let owner = self
            .provider
            .allocate_device(&self.context, bytes)
            .map_err(|error| error.to_string())?;
        let buffer = CudaDeviceBuffer::new(self.context.clone(), owner)
            .map_err(|error| error.to_string())?;
        if buffer.len() != bytes {
            return Err(format!(
                "CUDA KV allocator returned {} bytes, expected {bytes}",
                buffer.len()
            ));
        }
        Ok(Arc::new(CudaKvBackingAllocation { buffer }))
    }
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
    pub backing_device_handle: Option<u64>,
    pub backing_device_context_id: Option<u64>,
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
                    sequence_ids: HashSet::new(),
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
        let sequence_id = sequence_id.into();
        if sequence_id.trim().is_empty() {
            return Err(KvCacheError::InvalidSequenceId);
        }
        let required = self.blocks_for_tokens(token_count)?;
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.sequence_ids.contains(&sequence_id) {
            return Err(KvCacheError::DuplicateSequenceId(sequence_id));
        }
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
        state.sequence_ids.insert(sequence_id.clone());
        Ok(KvSequenceLease {
            inner: self.inner.clone(),
            sequence_id,
            token_count,
            blocks,
            active: true,
        })
    }
    /// Returns the byte offset of a block in the contiguous backend allocation.
    /// A backend may use this with the opaque device handle to address its block.
    pub fn block_offset_bytes(&self, block_id: usize) -> Result<u64, KvCacheError> {
        let total_blocks = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .references
            .len();
        if block_id >= total_blocks {
            return Err(KvCacheError::InvalidBlockId {
                block_id,
                total_blocks,
            });
        }
        let block_bytes = u64::from(self.inner.block_tokens)
            .checked_mul(self.inner.bytes_per_token)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        block_bytes
            .checked_mul(u64::try_from(block_id).map_err(|_| KvCacheError::ArithmeticOverflow)?)
            .ok_or(KvCacheError::ArithmeticOverflow)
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
            backing_device_handle: self
                .inner
                .backing
                .as_ref()
                .and_then(|backing| backing.device_handle()),
            backing_device_context_id: self
                .inner
                .backing
                .as_ref()
                .and_then(|backing| backing.device_context_id()),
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
    pub fn belongs_to_pool(&self, pool: &KvCachePool) -> bool {
        Arc::ptr_eq(&self.inner, &pool.inner)
    }
    pub fn token_count(&self) -> u64 {
        self.token_count
    }
    pub fn block_ids(&self) -> &[usize] {
        &self.blocks
    }
    pub fn block_offsets_bytes(&self) -> Result<Vec<u64>, KvCacheError> {
        let block_bytes = u64::from(self.inner.block_tokens)
            .checked_mul(self.inner.bytes_per_token)
            .ok_or(KvCacheError::ArithmeticOverflow)?;
        self.blocks
            .iter()
            .map(|block_id| {
                block_bytes
                    .checked_mul(
                        u64::try_from(*block_id).map_err(|_| KvCacheError::ArithmeticOverflow)?,
                    )
                    .ok_or(KvCacheError::ArithmeticOverflow)
            })
            .collect()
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
        let sequence_id = new_id.into();
        if sequence_id.trim().is_empty() {
            return Err(KvCacheError::InvalidSequenceId);
        }
        let shared = self
            .blocks
            .get(..count)
            .ok_or(KvCacheError::PrefixOutOfRange {
                current_tokens: self.token_count,
                requested_tokens: prefix_tokens,
            })?
            .to_vec();
        let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if s.sequence_ids.contains(&sequence_id) {
            return Err(KvCacheError::DuplicateSequenceId(sequence_id));
        }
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
        s.sequence_ids.insert(sequence_id.clone());
        Ok(KvSequenceLease {
            inner: self.inner.clone(),
            sequence_id,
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
        s.sequence_ids.remove(&self.sequence_id);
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

    struct TestCudaContextOwner {
        context_id: u64,
        device: u32,
    }
    impl crate::pinned_memory::CudaContextOwner for TestCudaContextOwner {
        fn context_id(&self) -> u64 {
            self.context_id
        }
        fn device_ordinal(&self) -> u32 {
            self.device
        }
    }

    struct TestCudaAllocationOwner {
        context_id: u64,
        bytes: u64,
        handle: u64,
        drops: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl crate::pinned_memory::CudaDeviceAllocationOwner for TestCudaAllocationOwner {
        fn context_id(&self) -> u64 {
            self.context_id
        }
        fn len(&self) -> u64 {
            self.bytes
        }
        fn handle(&self) -> u64 {
            self.handle
        }
    }
    impl Drop for TestCudaAllocationOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct TestCudaProvider {
        drops: Arc<std::sync::atomic::AtomicUsize>,
        handle: u64,
    }
    impl CudaDeviceMemoryProvider for TestCudaProvider {
        fn allocate_device(
            &self,
            context: &CudaContext,
            bytes: u64,
        ) -> Result<
            Box<dyn crate::pinned_memory::CudaDeviceAllocationOwner>,
            crate::pinned_memory::CudaTransferError,
        > {
            Ok(Box::new(TestCudaAllocationOwner {
                context_id: context.context_id(),
                bytes,
                handle: self.handle,
                drops: self.drops.clone(),
            }))
        }
    }

    #[test]
    fn cuda_backing_is_owned_until_last_sequence_lease_drops() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let context = CudaContext::new(Arc::new(TestCudaContextOwner {
            context_id: 77,
            device: 0,
        }));
        let drops = Arc::new(AtomicUsize::new(0));
        let allocator = CudaKvBackingAllocator::new(
            context.clone(),
            Arc::new(TestCudaProvider {
                drops: drops.clone(),
                handle: 0x1000,
            }),
        );
        let pool = KvCachePool::new_with_allocator(8, 4, 64, &allocator).unwrap();
        let snapshot = pool.snapshot();
        assert_eq!(snapshot.backing_allocated_bytes, 2048);
        assert_eq!(snapshot.backing_device_handle, Some(0x1000));
        assert_eq!(snapshot.backing_device_context_id, Some(77));

        let sequence = pool.allocate("cuda-sequence", 9).unwrap();
        assert_eq!(sequence.block_offsets_bytes().unwrap(), vec![0, 512]);
        assert_eq!(pool.block_offset_bytes(3).unwrap(), 1536);
        assert_eq!(
            pool.block_offset_bytes(4).unwrap_err(),
            KvCacheError::InvalidBlockId {
                block_id: 4,
                total_blocks: 4
            }
        );

        drop(pool);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(context.snapshot().live_allocations, 1);
        drop(sequence);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(context.snapshot().live_allocations, 0);
    }

    #[test]
    fn sequence_ids_are_unique_until_the_last_lease_is_dropped() {
        let pool = KvCachePool::new(8, 4, 64).unwrap();
        let original = pool.allocate("same-id", 8).unwrap();
        assert_eq!(
            pool.allocate("same-id", 8).unwrap_err(),
            KvCacheError::DuplicateSequenceId("same-id".into())
        );
        drop(original);
        assert!(pool.allocate("same-id", 8).is_ok());
    }

    #[test]
    fn prefix_fork_rejects_duplicate_sequence_id_without_mutation() {
        let pool = KvCachePool::new(8, 4, 64).unwrap();
        let original = pool.allocate("original", 16).unwrap();
        let first = original.fork_prefix("fork", 8).unwrap();
        assert_eq!(
            original.fork_prefix("fork", 8).unwrap_err(),
            KvCacheError::DuplicateSequenceId("fork".into())
        );
        assert_eq!(pool.snapshot().shared_blocks, 1);
        drop(first);
    }
}
