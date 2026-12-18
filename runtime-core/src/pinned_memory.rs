//! Backend-provided page-locked Host memory ownership contracts.
//!
//! This module does not implement CUDA pinning. A concrete provider must allocate
//! memory using the selected inference backend's supported host-registration or
//! host-allocation API and release/unregister it when the allocation is dropped.

use std::sync::Arc;

use crate::budget::{BudgetError, BudgetKind, BudgetLease, ResourceBudget};
use crate::transfer::{TransferCoordinator, TransferDirection, TransferError, TransferLease};

pub trait PinnedHostAllocation: Send + Sync {
    fn len(&self) -> usize;
    fn as_ptr(&self) -> *const u8;
    fn copy_from(&mut self, source: &[u8]) -> Result<(), PinnedMemoryError>;
}

/// Implemented by a concrete CUDA/backend adapter. Implementations must ensure
/// that the returned allocation remains page-locked until its Drop completes.
pub trait PinnedHostMemoryProvider: Send + Sync {
    fn allocate(&self, bytes: usize) -> Result<Box<dyn PinnedHostAllocation>, PinnedMemoryError>;
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum PinnedMemoryError {
    InvalidSize,
    SizeOverflow,
    Budget(BudgetError),
    Provider(String),
    AllocationSizeMismatch { expected: usize, actual: usize },
    CopySizeMismatch { expected: usize, actual: usize },
}

impl std::fmt::Display for PinnedMemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSize => f.write_str("pinned host allocation size must be non-zero"),
            Self::SizeOverflow => f.write_str("pinned host allocation size does not fit this process"),
            Self::Budget(error) => write!(f, "pinned host memory budget error: {error}"),
            Self::Provider(message) => write!(f, "pinned host memory provider failed: {message}"),
            Self::AllocationSizeMismatch { expected, actual } => write!(f, "pinned provider returned {actual} bytes, expected {expected}"),
            Self::CopySizeMismatch { expected, actual } => write!(f, "pinned host copy has {actual} bytes, expected {expected}"),
        }
    }
}
impl std::error::Error for PinnedMemoryError {}
impl From<BudgetError> for PinnedMemoryError {
    fn from(value: BudgetError) -> Self { Self::Budget(value) }
}

/// Owns one backend-pinned allocation and its dual Host RAM/Pinned Host RAM
/// reservation. Clone the Arc to retain it until an asynchronous transfer event
/// has completed. Dropping the last owner releases the provider allocation first,
/// then the budget lease.
pub struct PinnedHostBuffer {
    allocation: Box<dyn PinnedHostAllocation>,
    _budget: BudgetLease,
}
impl std::fmt::Debug for PinnedHostBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedHostBuffer").field("len", &self.len()).finish()
    }
}
impl PinnedHostBuffer {
    pub fn allocate(
        budget: &ResourceBudget,
        provider: &dyn PinnedHostMemoryProvider,
        bytes: u64,
    ) -> Result<Arc<Self>, PinnedMemoryError> {
        if bytes == 0 { return Err(PinnedMemoryError::InvalidSize); }
        let len = usize::try_from(bytes).map_err(|_| PinnedMemoryError::SizeOverflow)?;
        let lease = budget.reserve(BudgetKind::PinnedHostRam, bytes)?;
        let allocation = provider.allocate(len)?;
        if allocation.len() != len {
            return Err(PinnedMemoryError::AllocationSizeMismatch { expected: len, actual: allocation.len() });
        }
        Ok(Arc::new(Self { allocation, _budget: lease }))
    }

    pub fn from_bytes(
        budget: &ResourceBudget,
        provider: &dyn PinnedHostMemoryProvider,
        source: &[u8],
    ) -> Result<Arc<Self>, PinnedMemoryError> {
        if source.is_empty() { return Err(PinnedMemoryError::InvalidSize); }
        let lease = budget.reserve(BudgetKind::PinnedHostRam, source.len() as u64)?;
        let mut allocation = provider.allocate(source.len())?;
        if allocation.len() != source.len() {
            return Err(PinnedMemoryError::AllocationSizeMismatch { expected: source.len(), actual: allocation.len() });
        }
        allocation.copy_from(source)?;
        Ok(Arc::new(Self { allocation, _budget: lease }))
    }

    pub fn len(&self) -> usize { self.allocation.len() }
    pub fn is_empty(&self) -> bool { self.allocation.len() == 0 }
    /// Read-only pointer for a backend adapter. Valid only while this buffer is alive.
    pub fn as_ptr(&self) -> *const u8 { self.allocation.as_ptr() }

    /// Reserves an H2D transfer and retains the pinned allocation until the
    /// backend completion event is confirmed through the returned TransferLease.
    /// This method does not submit a CUDA operation.
    pub fn retain_for_host_to_device(
        buffer: Arc<Self>,
        transfers: &TransferCoordinator,
    ) -> Result<TransferLease, TransferError> {
        transfers.begin(TransferDirection::HostToDevice, buffer.len() as u64, buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeAllocation { bytes: Vec<u8>, drops: Arc<AtomicUsize> }
    impl PinnedHostAllocation for FakeAllocation {
        fn len(&self) -> usize { self.bytes.len() }
        fn as_ptr(&self) -> *const u8 { self.bytes.as_ptr() }
        fn copy_from(&mut self, source: &[u8]) -> Result<(), PinnedMemoryError> {
            if source.len() != self.bytes.len() {
                return Err(PinnedMemoryError::CopySizeMismatch { expected: self.bytes.len(), actual: source.len() });
            }
            self.bytes.copy_from_slice(source);
            Ok(())
        }
    }
    impl Drop for FakeAllocation {
        fn drop(&mut self) { self.drops.fetch_add(1, Ordering::SeqCst); }
    }
    struct FakeProvider { drops: Arc<AtomicUsize> }
    impl PinnedHostMemoryProvider for FakeProvider {
        fn allocate(&self, bytes: usize) -> Result<Box<dyn PinnedHostAllocation>, PinnedMemoryError> {
            Ok(Box::new(FakeAllocation { bytes: vec![0; bytes], drops: self.drops.clone() }))
        }
    }

    #[test]
    fn pinned_reservation_charges_host_and_pinned_budgets_until_last_owner() {
        let budget = ResourceBudget::new(128, 0, 96);
        let drops = Arc::new(AtomicUsize::new(0));
        let provider = FakeProvider { drops: drops.clone() };
        let buffer = PinnedHostBuffer::allocate(&budget, &provider, 64).unwrap();
        assert_eq!(budget.snapshot().host_ram_reserved_bytes, 64);
        assert_eq!(budget.snapshot().pinned_host_ram_reserved_bytes, 64);
        let retained = buffer.clone();
        drop(buffer);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(retained);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(budget.snapshot().host_ram_reserved_bytes, 0);
        assert_eq!(budget.snapshot().pinned_host_ram_reserved_bytes, 0);
    }

    #[test]
    fn from_bytes_copies_payload_into_provider_allocation() {
        let budget = ResourceBudget::new(64, 0, 64);
        let provider = FakeProvider { drops: Arc::new(AtomicUsize::new(0)) };
        let buffer = PinnedHostBuffer::from_bytes(&budget, &provider, b"pinned").unwrap();
        assert_eq!(buffer.len(), 6);
        assert!(!buffer.as_ptr().is_null());
    }

    #[test]
    fn rejects_when_pinned_budget_is_exhausted() {
        let budget = ResourceBudget::new(128, 0, 16);
        let provider = FakeProvider { drops: Arc::new(AtomicUsize::new(0)) };
        assert!(matches!(PinnedHostBuffer::allocate(&budget, &provider, 32), Err(PinnedMemoryError::Budget(BudgetError::CapacityExceeded { kind: BudgetKind::PinnedHostRam, .. }))));
    }
}
