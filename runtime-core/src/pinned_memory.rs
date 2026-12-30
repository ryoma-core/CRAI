//! Backend-provided page-locked Host memory ownership contracts.
//!
//! This module does not implement CUDA pinning. A concrete provider must allocate
//! memory using the selected inference backend's supported host-registration or
//! host-allocation API and release/unregister it when the allocation is dropped.

use std::{
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use crate::budget::{BudgetError, BudgetKind, BudgetLease, ResourceBudget};
use crate::transfer::{TransferCoordinator, TransferDirection, TransferError, TransferLease};

pub trait PinnedHostAllocation: Send + Sync {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len().checked_sub(1).is_none()
    }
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
            Self::SizeOverflow => {
                f.write_str("pinned host allocation size does not fit this process")
            }
            Self::Budget(error) => write!(f, "pinned host memory budget error: {error}"),
            Self::Provider(message) => write!(f, "pinned host memory provider failed: {message}"),
            Self::AllocationSizeMismatch { expected, actual } => write!(
                f,
                "pinned provider returned {actual} bytes, expected {expected}"
            ),
            Self::CopySizeMismatch { expected, actual } => write!(
                f,
                "pinned host copy has {actual} bytes, expected {expected}"
            ),
        }
    }
}
impl std::error::Error for PinnedMemoryError {}
impl From<BudgetError> for PinnedMemoryError {
    fn from(value: BudgetError) -> Self {
        Self::Budget(value)
    }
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
        f.debug_struct("PinnedHostBuffer")
            .field("len", &self.len())
            .finish()
    }
}
impl PinnedHostBuffer {
    pub fn allocate(
        budget: &ResourceBudget,
        provider: &dyn PinnedHostMemoryProvider,
        bytes: u64,
    ) -> Result<Arc<Self>, PinnedMemoryError> {
        if bytes == 0 {
            return Err(PinnedMemoryError::InvalidSize);
        }
        let len = usize::try_from(bytes).map_err(|_| PinnedMemoryError::SizeOverflow)?;
        let lease = budget.reserve(BudgetKind::PinnedHostRam, bytes)?;
        let allocation = provider.allocate(len)?;
        if allocation.len() != len {
            return Err(PinnedMemoryError::AllocationSizeMismatch {
                expected: len,
                actual: allocation.len(),
            });
        }
        Ok(Arc::new(Self {
            allocation,
            _budget: lease,
        }))
    }

    pub fn from_bytes(
        budget: &ResourceBudget,
        provider: &dyn PinnedHostMemoryProvider,
        source: &[u8],
    ) -> Result<Arc<Self>, PinnedMemoryError> {
        if source.is_empty() {
            return Err(PinnedMemoryError::InvalidSize);
        }
        let lease = budget.reserve(BudgetKind::PinnedHostRam, source.len() as u64)?;
        let mut allocation = provider.allocate(source.len())?;
        if allocation.len() != source.len() {
            return Err(PinnedMemoryError::AllocationSizeMismatch {
                expected: source.len(),
                actual: allocation.len(),
            });
        }
        allocation.copy_from(source)?;
        Ok(Arc::new(Self {
            allocation,
            _budget: lease,
        }))
    }

    pub fn len(&self) -> usize {
        self.allocation.len()
    }
    pub fn is_empty(&self) -> bool {
        self.allocation.is_empty()
    }
    /// Read-only pointer for a backend adapter. Valid only while this buffer is alive.
    pub fn as_ptr(&self) -> *const u8 {
        self.allocation.as_ptr()
    }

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

/// Owns the process-level pinned-memory provider and shared resource budget.
/// Individual buffers remain independently reference-counted so transfer leases
/// can outlive the request that created them.
#[derive(Clone)]
pub struct PinnedHostMemoryManager {
    budget: ResourceBudget,
    provider: Arc<dyn PinnedHostMemoryProvider>,
}
impl std::fmt::Debug for PinnedHostMemoryManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedHostMemoryManager")
            .field("budget", &self.budget.snapshot())
            .finish_non_exhaustive()
    }
}
impl PinnedHostMemoryManager {
    pub fn new(budget: ResourceBudget, provider: Arc<dyn PinnedHostMemoryProvider>) -> Self {
        Self { budget, provider }
    }
    pub fn allocate(&self, bytes: u64) -> Result<Arc<PinnedHostBuffer>, PinnedMemoryError> {
        PinnedHostBuffer::allocate(&self.budget, self.provider.as_ref(), bytes)
    }
    pub fn from_bytes(&self, source: &[u8]) -> Result<Arc<PinnedHostBuffer>, PinnedMemoryError> {
        PinnedHostBuffer::from_bytes(&self.budget, self.provider.as_ref(), source)
    }
    pub fn budget_snapshot(&self) -> crate::budget::BudgetSnapshot {
        self.budget.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakeAllocation {
        bytes: Vec<u8>,
        drops: Arc<AtomicUsize>,
    }
    impl PinnedHostAllocation for FakeAllocation {
        fn len(&self) -> usize {
            self.bytes.len()
        }
        fn as_ptr(&self) -> *const u8 {
            self.bytes.as_ptr()
        }
        fn copy_from(&mut self, source: &[u8]) -> Result<(), PinnedMemoryError> {
            if source.len() != self.bytes.len() {
                return Err(PinnedMemoryError::CopySizeMismatch {
                    expected: self.bytes.len(),
                    actual: source.len(),
                });
            }
            self.bytes.copy_from_slice(source);
            Ok(())
        }
    }
    impl Drop for FakeAllocation {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    struct FakeProvider {
        drops: Arc<AtomicUsize>,
    }
    impl PinnedHostMemoryProvider for FakeProvider {
        fn allocate(
            &self,
            bytes: usize,
        ) -> Result<Box<dyn PinnedHostAllocation>, PinnedMemoryError> {
            Ok(Box::new(FakeAllocation {
                bytes: vec![0; bytes],
                drops: self.drops.clone(),
            }))
        }
    }

    #[test]
    fn pinned_reservation_charges_host_and_pinned_budgets_until_last_owner() {
        let budget = ResourceBudget::new(128, 0, 96);
        let drops = Arc::new(AtomicUsize::new(0));
        let provider = FakeProvider {
            drops: drops.clone(),
        };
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
        let provider = FakeProvider {
            drops: Arc::new(AtomicUsize::new(0)),
        };
        let buffer = PinnedHostBuffer::from_bytes(&budget, &provider, b"pinned").unwrap();
        assert_eq!(buffer.len(), 6);
        assert!(!buffer.as_ptr().is_null());
    }

    #[test]
    fn rejects_when_pinned_budget_is_exhausted() {
        let budget = ResourceBudget::new(128, 0, 16);
        let provider = FakeProvider {
            drops: Arc::new(AtomicUsize::new(0)),
        };
        assert!(matches!(
            PinnedHostBuffer::allocate(&budget, &provider, 32),
            Err(PinnedMemoryError::Budget(BudgetError::CapacityExceeded {
                kind: BudgetKind::PinnedHostRam,
                ..
            }))
        ));
    }

    struct FakeContextOwner {
        id: u64,
        device: u32,
        drops: Arc<AtomicUsize>,
    }
    impl CudaContextOwner for FakeContextOwner {
        fn context_id(&self) -> u64 {
            self.id
        }
        fn device_ordinal(&self) -> u32 {
            self.device
        }
    }
    impl Drop for FakeContextOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeDeviceAllocationOwner {
        context_id: u64,
        bytes: u64,
        handle: u64,
        drops: Arc<AtomicUsize>,
    }
    impl CudaDeviceAllocationOwner for FakeDeviceAllocationOwner {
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
    impl Drop for FakeDeviceAllocationOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeCudaAdapter {
        complete: AtomicBool,
        context: u64,
    }
    impl CudaTransferAdapter for FakeCudaAdapter {
        fn context_id(&self) -> u64 {
            self.context
        }
        fn begin_shutdown(&self) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn synchronize(&self, _timeout: Duration) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn submit_host_to_device(
            &self,
            source: *const u8,
            _destination: &CudaDeviceBuffer,
            _bytes: u64,
        ) -> Result<CudaTransferEvent, CudaTransferError> {
            if source.is_null() {
                return Err(CudaTransferError::Backend("null source".into()));
            }
            Ok(CudaTransferEvent(7))
        }
        fn is_complete(&self, _event: CudaTransferEvent) -> Result<bool, CudaTransferError> {
            Ok(self.complete.load(Ordering::SeqCst))
        }
        fn wait(
            &self,
            _event: CudaTransferEvent,
            _timeout: Duration,
        ) -> Result<bool, CudaTransferError> {
            Ok(self.complete.load(Ordering::SeqCst))
        }
    }

    #[test]
    fn cuda_shutdown_closes_admission_and_waits_for_device_allocations() {
        use std::time::Duration;

        let context_drops = Arc::new(AtomicUsize::new(0));
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 61,
            device: 0,
            drops: context_drops.clone(),
        }));
        let device_drops = Arc::new(AtomicUsize::new(0));
        let allocation = Box::new(FakeDeviceAllocationOwner {
            context_id: 61,
            bytes: 32,
            handle: 21,
            drops: device_drops.clone(),
        });
        let buffer = Arc::new(CudaDeviceBuffer::new(context.clone(), allocation).unwrap());
        assert_eq!(context.snapshot().live_allocations, 1);

        let transfers = TransferCoordinator::default();
        let adapter: Arc<dyn CudaTransferAdapter> = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(true),
            context: 61,
        });
        let mut shutdown =
            CudaShutdownCoordinator::new(context.clone(), transfers.clone(), adapter).unwrap();
        assert!(!shutdown.begin_shutdown().unwrap().accepting_submissions);
        assert!(!context.snapshot().accepting_allocations);

        let rejected = CudaDeviceBuffer::new(
            context.clone(),
            Box::new(FakeDeviceAllocationOwner {
                context_id: 61,
                bytes: 8,
                handle: 22,
                drops: Arc::new(AtomicUsize::new(0)),
            }),
        );
        assert!(matches!(
            rejected,
            Err(CudaTransferError::ContextShuttingDown)
        ));
        assert_eq!(context.snapshot().live_allocations, 1);

        drop(buffer);
        let report = shutdown.finish(Duration::from_millis(20)).unwrap();
        assert_eq!(report.transfers.active_transfers, 0);
        assert_eq!(report.context.live_allocations, 0);
        assert_eq!(device_drops.load(Ordering::SeqCst), 1);
        drop(shutdown);
        drop(context);
        assert_eq!(context_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cuda_shutdown_timeout_preserves_live_device_allocation() {
        use std::time::Duration;

        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 62,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let buffer = CudaDeviceBuffer::new(
            context.clone(),
            Box::new(FakeDeviceAllocationOwner {
                context_id: 62,
                bytes: 16,
                handle: 23,
                drops: Arc::new(AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        let transfers = TransferCoordinator::default();
        let adapter: Arc<dyn CudaTransferAdapter> = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(true),
            context: 62,
        });
        let mut shutdown = CudaShutdownCoordinator::new(context, transfers, adapter).unwrap();
        shutdown.begin_shutdown().unwrap();

        assert_eq!(
            shutdown.finish(Duration::from_millis(1)),
            Err(CudaTransferError::ContextShutdownTimeout {
                live_allocations: 1
            })
        );
        drop(buffer);
        assert!(shutdown.finish(Duration::from_millis(20)).is_ok());
    }

    #[test]
    fn cuda_shutdown_drains_detached_transfer_event_without_request_handle() {
        use std::time::Duration;

        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 64,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let device_drops = Arc::new(AtomicUsize::new(0));
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context.clone(),
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 64,
                    bytes: 32,
                    handle: 24,
                    drops: device_drops.clone(),
                }),
            )
            .unwrap(),
        );
        let host_drops = Arc::new(AtomicUsize::new(0));
        let provider = FakeProvider {
            drops: host_drops.clone(),
        };
        let source =
            PinnedHostBuffer::allocate(&ResourceBudget::new(128, 64, 96), &provider, 32).unwrap();
        let transfers = TransferCoordinator::default();
        let adapter = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(false),
            context: 64,
        });
        let tracked = PinnedHostBuffer::submit_host_to_device(
            source.clone(),
            destination.clone(),
            32,
            &transfers,
            adapter.clone(),
        )
        .unwrap();
        drop(source);
        drop(destination);

        let mut shutdown =
            CudaShutdownCoordinator::new(context.clone(), transfers.clone(), adapter.clone())
                .unwrap();
        // Drop the request-side handle. The coordinator must still find and
        // drain the detached event through its retained transfer resource.
        drop(tracked);
        shutdown.begin_shutdown().unwrap();
        assert!(matches!(
            shutdown.finish(Duration::from_millis(1)),
            Err(CudaTransferError::EventWaitTimeout)
        ));
        assert_eq!(host_drops.load(Ordering::SeqCst), 0);
        assert_eq!(device_drops.load(Ordering::SeqCst), 0);

        // The shutdown coordinator retries the same retained event after the
        // backend reports completion, then releases both transfer endpoints.
        adapter.complete.store(true, Ordering::SeqCst);
        let report = shutdown.finish(Duration::from_millis(20)).unwrap();
        assert_eq!(report.transfers.active_transfers, 0);
        assert_eq!(report.context.live_allocations, 0);
        assert_eq!(host_drops.load(Ordering::SeqCst), 1);
        assert_eq!(device_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn one_live_adapter_instance_is_bound_to_each_cuda_context() {
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 65,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let transfers = TransferCoordinator::default();
        let adapter_a: Arc<dyn CudaTransferAdapter> = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(true),
            context: 65,
        });
        let adapter_b: Arc<dyn CudaTransferAdapter> = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(true),
            context: 65,
        });
        let _shutdown =
            CudaShutdownCoordinator::new(context.clone(), transfers.clone(), adapter_a).unwrap();
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context,
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 65,
                    bytes: 16,
                    handle: 30,
                    drops: Arc::new(AtomicUsize::new(0)),
                }),
            )
            .unwrap(),
        );
        let provider = FakeProvider {
            drops: Arc::new(AtomicUsize::new(0)),
        };
        let source =
            PinnedHostBuffer::allocate(&ResourceBudget::new(64, 32, 48), &provider, 16).unwrap();
        assert!(matches!(
            PinnedHostBuffer::submit_host_to_device(source, destination, 16, &transfers, adapter_b),
            Err(CudaTransferError::AdapterMismatch)
        ));
        assert_eq!(transfers.snapshot().active_transfers, 0);
    }

    #[test]
    fn cuda_shutdown_requires_explicit_begin() {
        use std::time::Duration;

        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 63,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let transfers = TransferCoordinator::default();
        let adapter: Arc<dyn CudaTransferAdapter> = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(true),
            context: 63,
        });
        let shutdown = CudaShutdownCoordinator::new(context, transfers, adapter).unwrap();
        assert_eq!(
            shutdown.finish(Duration::from_millis(1)),
            Err(CudaTransferError::ShutdownNotStarted)
        );
    }

    #[test]
    fn device_allocation_must_belong_to_its_context() {
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 21,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let result = CudaDeviceBuffer::new(
            context,
            Box::new(FakeDeviceAllocationOwner {
                context_id: 22,
                bytes: 64,
                handle: 9,
                drops: Arc::new(AtomicUsize::new(0)),
            }),
        );
        assert!(matches!(
            result,
            Err(CudaTransferError::DeviceContextMismatch {
                expected: 21,
                actual: 22
            })
        ));
    }

    #[test]
    fn transfer_rejects_adapter_from_another_context_before_reserving() {
        let budget = ResourceBudget::new(128, 64, 96);
        let provider = FakeProvider {
            drops: Arc::new(AtomicUsize::new(0)),
        };
        let source = PinnedHostBuffer::allocate(&budget, &provider, 32).unwrap();
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 31,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context,
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 31,
                    bytes: 32,
                    handle: 10,
                    drops: Arc::new(AtomicUsize::new(0)),
                }),
            )
            .unwrap(),
        );
        let transfers = TransferCoordinator::default();
        let adapter = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(false),
            context: 32,
        });
        assert!(matches!(
            PinnedHostBuffer::submit_host_to_device(
                source,
                destination,
                16,
                &transfers,
                adapter.clone()
            ),
            Err(CudaTransferError::DeviceContextMismatch {
                expected: 31,
                actual: 32
            })
        ));
        assert_eq!(transfers.snapshot().active_transfers, 0);
    }

    struct RejectingCudaAdapter {
        context: u64,
    }
    impl CudaTransferAdapter for RejectingCudaAdapter {
        fn context_id(&self) -> u64 {
            self.context
        }
        fn begin_shutdown(&self) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn synchronize(&self, _timeout: Duration) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn submit_host_to_device(
            &self,
            _source: *const u8,
            _destination: &CudaDeviceBuffer,
            _bytes: u64,
        ) -> Result<CudaTransferEvent, CudaTransferError> {
            // Contract: this failure occurs before any DMA is queued.
            Err(CudaTransferError::Backend("rejected before enqueue".into()))
        }
        fn is_complete(&self, _event: CudaTransferEvent) -> Result<bool, CudaTransferError> {
            Ok(false)
        }
        fn wait(
            &self,
            _event: CudaTransferEvent,
            _timeout: Duration,
        ) -> Result<bool, CudaTransferError> {
            Ok(false)
        }
    }

    #[test]
    fn rejected_submission_releases_unqueued_transfer_resources() {
        let budget = ResourceBudget::new(128, 64, 96);
        let host_drops = Arc::new(AtomicUsize::new(0));
        let provider = FakeProvider {
            drops: host_drops.clone(),
        };
        let source = PinnedHostBuffer::allocate(&budget, &provider, 32).unwrap();

        let context_drops = Arc::new(AtomicUsize::new(0));
        let device_drops = Arc::new(AtomicUsize::new(0));
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 41,
            device: 0,
            drops: context_drops.clone(),
        }));
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context,
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 41,
                    bytes: 32,
                    handle: 11,
                    drops: device_drops.clone(),
                }),
            )
            .unwrap(),
        );

        let transfers = TransferCoordinator::default();
        let adapter = Arc::new(RejectingCudaAdapter { context: 41 });
        assert!(matches!(
            PinnedHostBuffer::submit_host_to_device(
                source,
                destination,
                16,
                &transfers,
                adapter.clone()
            ),
            Err(CudaTransferError::Backend(_))
        ));
        assert_eq!(transfers.snapshot().active_transfers, 0);
        assert_eq!(host_drops.load(Ordering::SeqCst), 1);
        assert_eq!(device_drops.load(Ordering::SeqCst), 1);
        assert_eq!(context_drops.load(Ordering::SeqCst), 1);
        assert_eq!(budget.snapshot().pinned_host_ram_reserved_bytes, 0);
    }

    struct DropObservedCudaAdapter {
        context: u64,
        drops: Arc<AtomicUsize>,
    }
    impl CudaTransferAdapter for DropObservedCudaAdapter {
        fn context_id(&self) -> u64 {
            self.context
        }
        fn begin_shutdown(&self) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn synchronize(&self, _timeout: Duration) -> Result<(), CudaTransferError> {
            Ok(())
        }
        fn submit_host_to_device(
            &self,
            _source: *const u8,
            _destination: &CudaDeviceBuffer,
            _bytes: u64,
        ) -> Result<CudaTransferEvent, CudaTransferError> {
            Ok(CudaTransferEvent(99))
        }
        fn is_complete(&self, _event: CudaTransferEvent) -> Result<bool, CudaTransferError> {
            Ok(false)
        }
        fn wait(
            &self,
            _event: CudaTransferEvent,
            _timeout: Duration,
        ) -> Result<bool, CudaTransferError> {
            Ok(false)
        }
    }
    impl Drop for DropObservedCudaAdapter {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn detached_transfer_retains_adapter_until_explicit_completion() {
        let budget = ResourceBudget::new(128, 64, 96);
        let provider = FakeProvider {
            drops: Arc::new(AtomicUsize::new(0)),
        };
        let source = PinnedHostBuffer::allocate(&budget, &provider, 16).unwrap();
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 51,
            device: 0,
            drops: Arc::new(AtomicUsize::new(0)),
        }));
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context,
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 51,
                    bytes: 16,
                    handle: 12,
                    drops: Arc::new(AtomicUsize::new(0)),
                }),
            )
            .unwrap(),
        );
        let adapter_drops = Arc::new(AtomicUsize::new(0));
        let adapter: Arc<dyn CudaTransferAdapter> = Arc::new(DropObservedCudaAdapter {
            context: 51,
            drops: adapter_drops.clone(),
        });
        let transfers = TransferCoordinator::default();
        let tracked = PinnedHostBuffer::submit_host_to_device(
            source,
            destination,
            16,
            &transfers,
            adapter.clone(),
        )
        .unwrap();
        let transfer_id = tracked.transfer_id().unwrap();
        drop(adapter);
        drop(tracked);
        assert_eq!(adapter_drops.load(Ordering::SeqCst), 0);
        assert_eq!(transfers.snapshot().detached_submitted_transfers, 1);

        // The external event watcher has confirmed completion and reconciles
        // the detached record by its retained transfer ID.
        transfers.complete(transfer_id).unwrap();
        assert_eq!(adapter_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cuda_event_controls_pinned_source_lifetime() {
        let budget = ResourceBudget::new(128, 64, 96);
        let drops = Arc::new(AtomicUsize::new(0));
        let provider = FakeProvider {
            drops: drops.clone(),
        };
        let buffer = PinnedHostBuffer::allocate(&budget, &provider, 48).unwrap();
        let transfers = TransferCoordinator::default();
        let context_drops = Arc::new(AtomicUsize::new(0));
        let device_drops = Arc::new(AtomicUsize::new(0));
        let context = CudaContext::new(Arc::new(FakeContextOwner {
            id: 11,
            device: 0,
            drops: context_drops.clone(),
        }));
        let destination = Arc::new(
            CudaDeviceBuffer::new(
                context,
                Box::new(FakeDeviceAllocationOwner {
                    context_id: 11,
                    bytes: 64,
                    handle: 3,
                    drops: device_drops.clone(),
                }),
            )
            .unwrap(),
        );
        let adapter = Arc::new(FakeCudaAdapter {
            complete: AtomicBool::new(false),
            context: 11,
        });
        let mut tracked = PinnedHostBuffer::submit_host_to_device(
            buffer.clone(),
            destination.clone(),
            48,
            &transfers,
            adapter.clone(),
        )
        .unwrap();
        drop(buffer);
        drop(destination);
        assert_eq!(budget.snapshot().pinned_host_ram_reserved_bytes, 48);
        assert_eq!(device_drops.load(Ordering::SeqCst), 0);
        assert_eq!(context_drops.load(Ordering::SeqCst), 0);
        assert!(!tracked.poll_complete().unwrap());
        assert_eq!(transfers.snapshot().in_flight_bytes, 48);
        adapter.complete.store(true, Ordering::SeqCst);
        assert!(tracked.poll_complete().unwrap());
        drop(tracked);
        assert_eq!(transfers.snapshot().in_flight_bytes, 0);
        assert_eq!(budget.snapshot().pinned_host_ram_reserved_bytes, 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(device_drops.load(Ordering::SeqCst), 1);
        assert_eq!(context_drops.load(Ordering::SeqCst), 1);
    }
}

/// Backend-owned CUDA context lifetime. The owner must keep the native context
/// alive until its final Arc is dropped.
pub trait CudaContextOwner: Send + Sync {
    /// Stable identity unique among live CUDA contexts in this process.
    fn context_id(&self) -> u64;
    fn device_ordinal(&self) -> u32;
}

struct ContextLifecycleState {
    accepting_allocations: bool,
    live_allocations: usize,
    adapter: Option<std::sync::Weak<dyn CudaTransferAdapter>>,
}
struct ContextLifecycle {
    state: Mutex<ContextLifecycleState>,
    allocations_drained: Condvar,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CudaContextSnapshot {
    pub accepting_allocations: bool,
    pub live_allocations: usize,
}

/// Backend-owned device allocation. Its Drop implementation must release the
/// allocation while the associated context is still alive.
pub trait CudaDeviceAllocationOwner: Send + Sync {
    /// Must equal the unique identity reported by the allocation's context owner.
    fn context_id(&self) -> u64;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len().checked_sub(1).is_none()
    }
    fn handle(&self) -> u64;
}

/// Concrete CUDA providers implement this with the allocator used by the inference
/// backend (for example, the backend's CUDA driver/runtime integration). The returned
/// owner must release the allocation in Drop while the supplied context is alive.
/// This trait deliberately does not load or link a CUDA runtime in RuntimeCore.
pub trait CudaDeviceMemoryProvider: Send + Sync {
    fn allocate_device(
        &self,
        context: &CudaContext,
        bytes: u64,
    ) -> Result<Box<dyn CudaDeviceAllocationOwner>, CudaTransferError>;
}

/// Reference-counted ownership of one concrete CUDA context.
#[derive(Clone)]
pub struct CudaContext {
    owner: Arc<dyn CudaContextOwner>,
    lifecycle: Arc<ContextLifecycle>,
}
impl std::fmt::Debug for CudaContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CudaContext")
            .field("context_id", &self.context_id())
            .field("device_ordinal", &self.device_ordinal())
            .finish()
    }
}
impl CudaContext {
    pub fn new(owner: Arc<dyn CudaContextOwner>) -> Self {
        Self {
            owner,
            lifecycle: Arc::new(ContextLifecycle {
                state: Mutex::new(ContextLifecycleState {
                    accepting_allocations: true,
                    live_allocations: 0,
                    adapter: None,
                }),
                allocations_drained: Condvar::new(),
            }),
        }
    }
    pub fn context_id(&self) -> u64 {
        self.owner.context_id()
    }
    pub fn device_ordinal(&self) -> u32 {
        self.owner.device_ordinal()
    }

    fn register_adapter(
        &self,
        adapter: &Arc<dyn CudaTransferAdapter>,
    ) -> Result<(), CudaTransferError> {
        if adapter.context_id() != self.context_id() {
            return Err(CudaTransferError::DeviceContextMismatch {
                expected: self.context_id(),
                actual: adapter.context_id(),
            });
        }
        let mut state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !state.accepting_allocations {
            return Err(CudaTransferError::ContextShuttingDown);
        }
        if let Some(existing) = state.adapter.as_ref().and_then(|weak| weak.upgrade()) {
            if !Arc::ptr_eq(&existing, adapter) {
                return Err(CudaTransferError::AdapterMismatch);
            }
        } else {
            state.adapter = Some(Arc::downgrade(adapter));
        }
        Ok(())
    }

    /// Closes device-allocation admission. Existing allocations remain valid
    /// and must be released before native context teardown.
    pub fn begin_shutdown(&self) -> CudaContextSnapshot {
        let mut state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.accepting_allocations = false;
        self.lifecycle.allocations_drained.notify_all();
        CudaContextSnapshot {
            accepting_allocations: false,
            live_allocations: state.live_allocations,
        }
    }

    pub fn snapshot(&self) -> CudaContextSnapshot {
        let state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        CudaContextSnapshot {
            accepting_allocations: state.accepting_allocations,
            live_allocations: state.live_allocations,
        }
    }

    /// Waits until every CudaDeviceBuffer has dropped its backend allocation.
    pub fn wait_for_allocations(&self, timeout: Duration) -> Result<(), CudaTransferError> {
        let state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (state, _wait) = self
            .lifecycle
            .allocations_drained
            .wait_timeout_while(state, timeout, |s| s.live_allocations != 0)
            .unwrap_or_else(|p| p.into_inner());
        if state.live_allocations != 0 {
            return Err(CudaTransferError::ContextShutdownTimeout {
                live_allocations: state.live_allocations,
            });
        }
        Ok(())
    }
}

/// One allocation bound to one CUDA context. Field order is intentional:
/// allocation is dropped before context, so native free operations can still
/// use the owning context. Transfer records retain this whole value.
struct CudaAllocationRegistration {
    lifecycle: Arc<ContextLifecycle>,
}
impl Drop for CudaAllocationRegistration {
    fn drop(&mut self) {
        let mut state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.live_allocations = state.live_allocations.saturating_sub(1);
        self.lifecycle.allocations_drained.notify_all();
    }
}

pub struct CudaDeviceBuffer {
    // Drop order: native allocation, registration counter, then context owner.
    allocation: Box<dyn CudaDeviceAllocationOwner>,
    _registration: CudaAllocationRegistration,
    context: CudaContext,
}
impl std::fmt::Debug for CudaDeviceBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CudaDeviceBuffer")
            .field("context_id", &self.context_id())
            .field("device_ordinal", &self.device_ordinal())
            .field("handle", &self.handle())
            .field("len", &self.len())
            .finish()
    }
}
impl CudaDeviceBuffer {
    pub fn new(
        context: CudaContext,
        allocation: Box<dyn CudaDeviceAllocationOwner>,
    ) -> Result<Self, CudaTransferError> {
        if allocation.is_empty() {
            return Err(CudaTransferError::InvalidDeviceAllocation);
        }
        if allocation.context_id() != context.context_id() {
            return Err(CudaTransferError::DeviceContextMismatch {
                expected: context.context_id(),
                actual: allocation.context_id(),
            });
        }
        let mut lifecycle = context
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !lifecycle.accepting_allocations {
            return Err(CudaTransferError::ContextShuttingDown);
        }
        lifecycle.live_allocations = lifecycle
            .live_allocations
            .checked_add(1)
            .ok_or(CudaTransferError::InvalidDeviceAllocation)?;
        drop(lifecycle);
        let registration = CudaAllocationRegistration {
            lifecycle: context.lifecycle.clone(),
        };
        Ok(Self {
            allocation,
            _registration: registration,
            context,
        })
    }
    pub fn context_id(&self) -> u64 {
        self.context.context_id()
    }
    pub fn device_ordinal(&self) -> u32 {
        self.context.device_ordinal()
    }
    pub fn len(&self) -> u64 {
        self.allocation.len()
    }
    pub fn is_empty(&self) -> bool {
        self.allocation.is_empty()
    }
    pub fn handle(&self) -> u64 {
        self.allocation.handle()
    }
}

/// Opaque completion event token owned and interpreted by one CUDA adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct CudaTransferEvent(pub u64);

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CudaTransferError {
    InvalidByteCount,
    InvalidDeviceAllocation,
    DestinationTooSmall {
        requested_bytes: u64,
        available_bytes: u64,
    },
    DeviceContextMismatch {
        expected: u64,
        actual: u64,
    },
    AdapterMismatch,
    ContextShuttingDown,
    ContextShutdownTimeout {
        live_allocations: usize,
    },
    EventWaitTimeout,
    ShutdownNotStarted,
    ShutdownAlreadyStarted,
    Transfer(TransferError),
    Backend(String),
}
impl std::fmt::Display for CudaTransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidByteCount => f.write_str("CUDA transfer byte count exceeds pinned source"),
            Self::InvalidDeviceAllocation => f.write_str("CUDA device allocation must be non-empty"),
            Self::DestinationTooSmall { requested_bytes, available_bytes } => write!(f, "CUDA destination has {available_bytes} bytes, but {requested_bytes} were requested"),
            Self::DeviceContextMismatch { expected, actual } => write!(f, "CUDA context mismatch: expected context {expected}, got context {actual}"),
            Self::AdapterMismatch => f.write_str("a CUDA context can be managed by only one live transfer adapter instance"),
            Self::ContextShuttingDown => f.write_str("CUDA context is shutting down and rejects new device allocations"),
            Self::ContextShutdownTimeout { live_allocations } => write!(f, "CUDA context shutdown timed out with {live_allocations} live device allocations"),
            Self::EventWaitTimeout => f.write_str("CUDA completion event did not finish before the shutdown deadline"),
            Self::ShutdownNotStarted => f.write_str("CUDA shutdown must be started before it can be finished"),
            Self::ShutdownAlreadyStarted => f.write_str("CUDA shutdown has already been started"),
            Self::Transfer(error) => write!(f, "transfer coordinator error: {error}"),
            Self::Backend(message) => write!(f, "CUDA transfer backend error: {message}"),
        }
    }
}
impl std::error::Error for CudaTransferError {}
impl From<TransferError> for CudaTransferError {
    fn from(value: TransferError) -> Self {
        Self::Transfer(value)
    }
}

/// Contract for a future CUDA implementation. The adapter must operate on
/// the same stable context identity as the destination allocation. Implementations
/// enqueue asynchronous H2D work and report completion only after the device no
/// longer reads the host source. Returning Err from submission guarantees that
/// no DMA was queued. No CUDA runtime is linked by this trait.
pub trait CudaTransferAdapter: Send + Sync {
    /// Must match the unique context identity used by its device allocations.
    fn context_id(&self) -> u64;

    /// Stops accepting backend work and serializes with in-progress submissions.
    /// On return, each racing submission is either rejected or event-owned.
    /// This operation must be idempotent because a failed shutdown attempt may
    /// be retried after the context and transfer admission gates are already closed.
    fn begin_shutdown(&self) -> Result<(), CudaTransferError>;

    /// Synchronizes the native context after tracked transfers are reconciled.
    /// Implementations must honor the supplied remaining shutdown timeout.
    fn synchronize(&self, timeout: Duration) -> Result<(), CudaTransferError>;

    fn submit_host_to_device(
        &self,
        source: *const u8,
        destination: &CudaDeviceBuffer,
        bytes: u64,
    ) -> Result<CudaTransferEvent, CudaTransferError>;

    fn is_complete(&self, event: CudaTransferEvent) -> Result<bool, CudaTransferError>;
    /// Waits at most timeout for one event. Returns false when the deadline
    /// expires without completion; it must never release transfer resources.
    /// Implementations must serialize or safely support concurrent query/wait.
    fn wait(&self, event: CudaTransferEvent, timeout: Duration) -> Result<bool, CudaTransferError>;
}

/// Couples a backend event with the coordinator lease retaining both
/// transfer endpoints and the destination context. Dropping this value before
/// completion deliberately leaves the submitted record detached in
/// TransferCoordinator, preserving memory safety.
pub struct TrackedCudaTransfer {
    event: CudaTransferEvent,
    lease: Option<TransferLease>,
    adapter: Arc<dyn CudaTransferAdapter>,
}
impl std::fmt::Debug for TrackedCudaTransfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackedCudaTransfer")
            .field("event", &self.event)
            .field("lease", &self.lease)
            .field("adapter_context", &self.adapter.context_id())
            .finish()
    }
}
impl TrackedCudaTransfer {
    pub fn event(&self) -> CudaTransferEvent {
        self.event
    }
    pub fn transfer_id(&self) -> Option<crate::transfer::TransferId> {
        self.lease
            .as_ref()
            .filter(|lease| lease.is_active())
            .map(TransferLease::id)
    }

    pub fn poll_complete(&mut self) -> Result<bool, CudaTransferError> {
        if self
            .lease
            .as_ref()
            .map(|lease| !lease.is_active())
            .unwrap_or(true)
        {
            self.lease.take();
            return Ok(true);
        }
        if !self.adapter.is_complete(self.event)? {
            return Ok(false);
        }
        if let Some(lease) = self.lease.take() {
            lease.complete()?;
        }
        Ok(true)
    }

    pub fn wait_complete(&mut self, timeout: Duration) -> Result<(), CudaTransferError> {
        if self
            .lease
            .as_ref()
            .map(|lease| !lease.is_active())
            .unwrap_or(true)
        {
            self.lease.take();
            return Ok(());
        }
        if !self.adapter.wait(self.event, timeout)? {
            return Err(CudaTransferError::EventWaitTimeout);
        }
        if let Some(lease) = self.lease.take() {
            lease.complete()?;
        }
        Ok(())
    }
}

/// Readiness report returned after submissions, transfers, allocations, and
/// native context work have been drained. The caller must then drop all remaining
/// CudaContext/adapter owners; native destruction occurs with the final owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CudaShutdownReport {
    pub transfers: crate::transfer::TransferSnapshot,
    pub context: CudaContextSnapshot,
}

/// Coordinates the ordered shutdown barrier for one CUDA context.
///
/// The coordinator drains every submitted CudaTransferResources event itself,
/// including detached transfers. Other transfer-resource types still require
/// their own completion watcher to reconcile them while finish() waits.
pub struct CudaShutdownCoordinator {
    // Drop order: backend adapter/event resources, coordinator clone, context.
    adapter: Arc<dyn CudaTransferAdapter>,
    transfers: TransferCoordinator,
    context: CudaContext,
    finish_lock: Mutex<()>,
    started: bool,
}
impl std::fmt::Debug for CudaShutdownCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CudaShutdownCoordinator")
            .field("context_id", &self.context.context_id())
            .field("started", &self.started)
            .field("transfers", &self.transfers.snapshot())
            .field("context", &self.context.snapshot())
            .finish()
    }
}
impl CudaShutdownCoordinator {
    /// The transfer coordinator must be dedicated to this CUDA context;
    /// sharing it across independently managed contexts would couple shutdown.
    pub fn new(
        context: CudaContext,
        transfers: TransferCoordinator,
        adapter: Arc<dyn CudaTransferAdapter>,
    ) -> Result<Self, CudaTransferError> {
        context.register_adapter(&adapter)?;
        Ok(Self {
            adapter,
            transfers,
            context,
            finish_lock: Mutex::new(()),
            started: false,
        })
    }

    /// Closes transfer admission, device-allocation admission, and backend work.
    /// The adapter must serialize this with submissions already in progress.
    pub fn begin_shutdown(
        &mut self,
    ) -> Result<crate::transfer::TransferSnapshot, CudaTransferError> {
        if self.started {
            return Err(CudaTransferError::ShutdownAlreadyStarted);
        }
        self.transfers.begin_shutdown();
        self.context.begin_shutdown();

        self.adapter.begin_shutdown()?;
        self.started = true;
        Ok(self.transfers.snapshot())
    }

    /// Waits for event reconciliation, then all device buffers to drop, and only
    /// then synchronizes the native context. On timeout, ownership is preserved
    /// and the caller may retry after the outstanding work is resolved.
    pub fn finish(&self, timeout: Duration) -> Result<CudaShutdownReport, CudaTransferError> {
        if !self.started {
            return Err(CudaTransferError::ShutdownNotStarted);
        }
        let _finish_guard = self.finish_lock.lock().unwrap_or_else(|p| p.into_inner());
        let started_at = Instant::now();
        for (id, resource) in self
            .transfers
            .submitted_resources::<CudaTransferResources>()
        {
            if !Arc::ptr_eq(&resource._adapter, &self.adapter) {
                return Err(CudaTransferError::AdapterMismatch);
            }
            let remaining = timeout.saturating_sub(started_at.elapsed());
            if let Some(event) = resource.wait_for_event(remaining)? {
                let remaining = timeout.saturating_sub(started_at.elapsed());
                if !resource._adapter.wait(event, remaining)? {
                    return Err(CudaTransferError::EventWaitTimeout);
                }
            }
            self.transfers.complete_if_present(id)?;
        }
        let remaining = timeout.saturating_sub(started_at.elapsed());
        self.transfers.wait_until_drained(remaining)?;
        let remaining = timeout.saturating_sub(started_at.elapsed());
        self.context.wait_for_allocations(remaining)?;
        let remaining = timeout.saturating_sub(started_at.elapsed());
        self.adapter.synchronize(remaining)?;
        Ok(CudaShutdownReport {
            transfers: self.transfers.snapshot(),
            context: self.context.snapshot(),
        })
    }
}

struct CudaTransferResources {
    // Drop adapter-owned event/stream resources while the destination context
    // is still retained. Then release the allocation, context, and host source.
    _adapter: Arc<dyn CudaTransferAdapter>,
    _destination: Arc<CudaDeviceBuffer>,
    _source: Arc<PinnedHostBuffer>,
    event: Mutex<CudaTransferEventState>,
    event_ready: Condvar,
}
#[derive(Default)]
struct CudaTransferEventState {
    event: Option<CudaTransferEvent>,
    rejected_before_enqueue: bool,
}
impl CudaTransferResources {
    fn publish_event(&self, event: CudaTransferEvent) {
        let mut state = self.event.lock().unwrap_or_else(|p| p.into_inner());
        state.event = Some(event);
        self.event_ready.notify_all();
    }

    fn reject_before_enqueue(&self) {
        let mut state = self.event.lock().unwrap_or_else(|p| p.into_inner());
        state.rejected_before_enqueue = true;
        self.event_ready.notify_all();
    }

    fn wait_for_event(
        &self,
        timeout: Duration,
    ) -> Result<Option<CudaTransferEvent>, CudaTransferError> {
        let state = self.event.lock().unwrap_or_else(|p| p.into_inner());
        let (state, _wait) = self
            .event_ready
            .wait_timeout_while(state, timeout, |state| {
                state.event.is_none() && !state.rejected_before_enqueue
            })
            .unwrap_or_else(|p| p.into_inner());
        if state.rejected_before_enqueue {
            Ok(None)
        } else {
            state
                .event
                .ok_or(CudaTransferError::EventWaitTimeout)
                .map(Some)
        }
    }
}

impl PinnedHostBuffer {
    /// Enqueues H2D and retains both transfer endpoints and the owning CUDA
    /// context until the completion event confirms the device is done reading.
    /// The adapter contract requires Err to mean that no DMA was queued.
    pub fn submit_host_to_device(
        buffer: Arc<Self>,
        destination: Arc<CudaDeviceBuffer>,
        bytes: u64,
        transfers: &TransferCoordinator,
        adapter: Arc<dyn CudaTransferAdapter>,
    ) -> Result<TrackedCudaTransfer, CudaTransferError> {
        if bytes == 0 || bytes > buffer.len() as u64 {
            return Err(CudaTransferError::InvalidByteCount);
        }
        if bytes > destination.len() {
            return Err(CudaTransferError::DestinationTooSmall {
                requested_bytes: bytes,
                available_bytes: destination.len(),
            });
        }
        destination.context.register_adapter(&adapter)?;

        let resources = Arc::new(CudaTransferResources {
            _adapter: adapter.clone(),
            _destination: destination.clone(),
            _source: buffer.clone(),
            event: Mutex::new(CudaTransferEventState::default()),
            event_ready: Condvar::new(),
        });
        let lease = transfers.begin(TransferDirection::HostToDevice, bytes, resources.clone())?;
        // Publish submitted ownership before entering the backend. This removes
        // a fallible bookkeeping step after DMA may already have been queued.
        lease.mark_submitted()?;
        let event =
            match adapter.submit_host_to_device(buffer.as_ptr(), destination.as_ref(), bytes) {
                Ok(event) => {
                    resources.publish_event(event);
                    event
                }
                Err(error) => {
                    // The adapter guarantees no DMA was queued on Err. Wake a
                    // concurrent shutdown drainer before removing the reservation.
                    resources.reject_before_enqueue();
                    // If reconciliation unexpectedly fails, Drop detaches the
                    // submitted record and conservatively retains both endpoints.
                    let _ = lease.abort_after_drain();
                    return Err(error);
                }
            };
        Ok(TrackedCudaTransfer {
            event,
            lease: Some(lease),
            adapter,
        })
    }
}
