//! Bounded pageable Host RAM staging for file-backed Expert tensor windows.
//!
//! This module deliberately does not claim to pin memory. A backend-specific pinned
//! allocator can be layered on top once its API and completion semantics are known.

use std::sync::Arc;

use crate::budget::{BudgetError, BudgetKind, BudgetLease, ResourceBudget};
use crate::expert_store::MappedExpertTensor;
use crate::transfer::{TransferCoordinator, TransferDirection, TransferError, TransferLease};

#[derive(Debug)]
pub enum StagingError {
    Budget(BudgetError),
    AllocationFailed { requested_bytes: usize },
    SizeOverflow,
}

impl std::fmt::Display for StagingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Budget(error) => write!(f, "host staging budget error: {error}"),
            Self::AllocationFailed { requested_bytes } => write!(
                f,
                "host staging allocation failed for {requested_bytes} bytes"
            ),
            Self::SizeOverflow => f.write_str("host staging size does not fit this process"),
        }
    }
}
impl std::error::Error for StagingError {}
impl From<BudgetError> for StagingError {
    fn from(value: BudgetError) -> Self {
        Self::Budget(value)
    }
}

/// Owns either pageable bytes or a retained file-mapped Expert tensor view.
/// The backing allocation/mapping stays alive while a transfer lease retains this buffer.
#[derive(Debug)]
enum HostStagingStorage {
    Owned(Vec<u8>),
    Mapped(MappedExpertTensor),
}

#[derive(Debug)]
pub struct HostStagingBuffer {
    storage: HostStagingStorage,
    _budget: BudgetLease,
}

impl HostStagingBuffer {
    pub fn allocate(budget: &ResourceBudget, bytes: u64) -> Result<Arc<Self>, StagingError> {
        if bytes == 0 {
            return Err(StagingError::AllocationFailed { requested_bytes: 0 });
        }
        let len = usize::try_from(bytes).map_err(|_| StagingError::SizeOverflow)?;
        let lease = budget.reserve(BudgetKind::HostRam, bytes)?;
        let mut data = Vec::new();
        if data.try_reserve_exact(len).is_err() {
            drop(lease);
            return Err(StagingError::AllocationFailed {
                requested_bytes: len,
            });
        }
        data.resize(len, 0);
        Ok(Arc::new(Self {
            storage: HostStagingStorage::Owned(data),
            _budget: lease,
        }))
    }

    pub fn from_tensor(
        budget: &ResourceBudget,
        tensor: &MappedExpertTensor,
    ) -> Result<Arc<Self>, StagingError> {
        if tensor.is_empty() {
            return Err(StagingError::AllocationFailed { requested_bytes: 0 });
        }
        let bytes = u64::try_from(tensor.len()).map_err(|_| StagingError::SizeOverflow)?;
        let lease = budget.reserve(BudgetKind::HostRam, bytes)?;
        // Retain the original memory-mapped view. Copying it into a second Vec
        // doubles host-memory traffic and creates another full-size allocation.
        Ok(Arc::new(Self {
            storage: HostStagingStorage::Mapped(tensor.clone()),
            _budget: lease,
        }))
    }

    /// Reserves a Host-to-Device transfer and retains this staging allocation until
    /// the backend confirms completion. No DMA is submitted by this method.
    pub fn retain_for_host_to_device(
        buffer: Arc<Self>,
        transfers: &TransferCoordinator,
    ) -> Result<TransferLease, TransferError> {
        transfers.begin(
            TransferDirection::HostToDevice,
            buffer.len() as u64,
            buffer,
        )
    }

    pub fn as_bytes(&self) -> &[u8] {
        match &self.storage {
            HostStagingStorage::Owned(bytes) => bytes,
            HostStagingStorage::Mapped(tensor) => tensor.as_bytes(),
        }
    }
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::BudgetSnapshot;

    #[test]
    fn host_staging_is_bounded_and_released_with_last_owner() {
        let budget = ResourceBudget::new(64, 0, 0);
        let buffer = HostStagingBuffer::allocate(&budget, 48).unwrap();
        assert_eq!(buffer.len(), 48);
        assert_eq!(budget.snapshot().host_ram_reserved_bytes, 48);
        let retained = Arc::clone(&buffer);
        drop(buffer);
        assert_eq!(budget.snapshot().host_ram_reserved_bytes, 48);
        drop(retained);
        assert_eq!(budget.snapshot().host_ram_reserved_bytes, 0);
    }

    #[test]
    fn pinned_budget_is_not_claimed_by_pageable_staging() {
        let budget = ResourceBudget::new(64, 0, 8);
        let _buffer = HostStagingBuffer::allocate(&budget, 32).unwrap();
        let snapshot: BudgetSnapshot = budget.snapshot();
        assert_eq!(snapshot.host_ram_reserved_bytes, 32);
        assert_eq!(snapshot.pinned_host_ram_reserved_bytes, 0);
    }

    #[test]
    fn rejects_staging_when_host_budget_is_exhausted() {
        let budget = ResourceBudget::new(16, 0, 0);
        let _first = HostStagingBuffer::allocate(&budget, 12).unwrap();
        assert!(matches!(
            HostStagingBuffer::allocate(&budget, 8),
            Err(StagingError::Budget(BudgetError::CapacityExceeded {
                kind: BudgetKind::HostRam,
                ..
            }))
        ));
    }
}
