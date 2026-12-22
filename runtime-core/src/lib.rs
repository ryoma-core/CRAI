//! Backend-neutral inference runtime primitives for CRazy AI.
//! Control-plane contracts and bounded policy bookkeeping; no tensor kernels.

pub mod backend;
pub mod batching;
pub mod budget;
pub mod cognitive;
pub mod context_assembler;
pub mod expert_cache;
#[cfg(windows)]
pub mod expert_dispatch;
pub mod expert_prefetch;
#[cfg(windows)]
pub mod expert_store;
pub mod expert_weights;
pub mod gguf;
#[cfg(windows)]
pub mod host_staging;
pub mod kv_cache;
pub mod lifecycle;
pub mod mapping;
pub mod placement;
pub mod runtime;
pub mod scheduler;
pub mod slots;
pub mod transfer;
pub mod verification;
pub mod telemetry;
pub mod working_set;

pub use backend::{BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag, ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink};
pub use context_assembler::{ContextAssembler, ContextAssemblyConfig, ContextAssemblyError, ContextAssemblySummary, RequestContext, TokenEstimator, Utf8ByteUpperBound};
pub use cognitive::{CognitiveError, CognitiveFuture, CognitiveRetrievalCoordinator, CognitiveRetrievalResult, CognitiveWorkspace, EvidenceRecord, EvidenceSource, EvidenceSourceKind, RetrievalRequest, RetrievalSummary};
pub use batching::{BatchAssignment, BatchCandidate, BatchPlan, BatchPlanner, BatchPlannerConfig, BatchPlannerError, WorkPhase};
pub use budget::{BudgetError, BudgetKind, BudgetLease, BudgetSnapshot, ResourceBudget};
pub use gguf::{ggml_type_layout, GgufDescriptorError, GgufError, GgufFile, GgufLimits, GgufModelDescriptor, GgufTensorInfo, GgufValue};
pub use expert_weights::{ExpertTensorRange, ExpertWeightDescriptor, ExpertWeightError, ExpertWeightManifest};
pub use expert_prefetch::{ExpertPrefetchScheduler, PrefetchConfig, PrefetchError, PrefetchId, PrefetchLease, PrefetchPriority, PrefetchRequest, PrefetchSnapshot};
pub use pinned_memory::{CudaContext, CudaContextOwner, CudaContextSnapshot, CudaDeviceAllocationOwner, CudaDeviceBuffer, CudaShutdownCoordinator, CudaShutdownReport, CudaTransferAdapter, CudaTransferError, CudaTransferEvent, PinnedHostAllocation, PinnedHostBuffer, PinnedHostMemoryManager, PinnedHostMemoryProvider, PinnedMemoryError, TrackedCudaTransfer};
#[cfg(windows)]
pub use host_staging::{HostStagingBuffer, StagingError};
#[cfg(windows)]
pub use expert_dispatch::{ExpertDispatchCoordinator, ExpertDispatchError, ExpertDispatchPlan, ExpertDispatchSnapshot};
#[cfg(windows)]
pub use expert_store::{ExpertWeightReader, ExpertWeightStoreError, MappedExpertTensor};
pub use expert_cache::{ExpertId, ExpertAccessSnapshot, ExpertCacheConfig, ExpertCacheError, ExpertCachePlan, ExpertCachePlanner, ExpertPlacement};
pub use kv_cache::{KvCacheError, KvCachePool, KvCacheSnapshot, KvSequenceLease};
pub use placement::{MemoryPlacementPlan, MemoryPlacementPlanner, MemoryPlacementUsage, MemoryPlacementConfig, MemoryTier, PlacementEntry, PlacementError, PlacementRequest};
#[cfg(windows)]
pub use mapping::{MappedFile, MappedRegion, MappingError, WeightManager, WeightManagerSnapshot};
pub use lifecycle::{LifecycleError, ModelLifecycle, ModelOperation, ModelOperationKind, ModelSnapshot, ModelState};
pub use runtime::{RuntimeCore, RuntimeError, RuntimeSnapshot};
pub use telemetry::{BackendObservation, RequestObservation, RuntimeTelemetry, TelemetryConfig, TelemetryError, TelemetrySnapshot};
pub use transfer::{TransferConfig, TransferCoordinator, TransferDirection, TransferError, TransferId, TransferLease, TransferSnapshot};
pub use slots::{ConversationClass, ConversationSlotConfig, ConversationSlotError, ConversationSlotLease, ConversationSlotManager, ConversationSlotSnapshot};
pub use scheduler::{RequestClass, RequestScheduler, RequestTicket, ScheduledRequest, SchedulerConfig, SchedulerError, SchedulerSnapshot};

pub use verification::{Claim, ClaimVerification, Evidence, EvidenceAssessment, EvidenceRelation, SearchExclusions, VerificationContext, VerificationError, VerificationPolicy, VerificationStage, VerificationStatus};

pub use working_set::{BufferDescriptor, BufferStorage, RequestWorkingSet, WorkingSetConfig, WorkingSetError, WorkingSetManager, WorkingSetSnapshot, WorkingSetTier};
