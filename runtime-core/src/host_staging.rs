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

/// Owns a pageable Host RAM copy and its budget reservation. The allocation remains
/// alive while an Arc clone is retained by a transfer lease.
#[derive(Debug)]
pub struct HostStagingBuffer {
    bytes: Vec<u8>,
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
            bytes: data,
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
        let bytes = tensor.len() as u64;
        let lease = budget.reserve(BudgetKind::HostRam, bytes)?;
        let mut data = Vec::new();
        if data.try_reserve_exact(tensor.len()).is_err() {
            drop(lease);
            return Err(StagingError::AllocationFailed {
                requested_bytes: tensor.len(),
            });
        }
        // Extend directly from the mapped tensor. Unlike allocate()+copy_from_slice(),
        // this avoids zero-filling the entire staging region before overwriting it.
        data.extend_from_slice(tensor.as_bytes());
        Ok(Arc::new(Self {
            bytes: data,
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
            buffer.bytes.len() as u64,
            buffer,
        )
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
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
