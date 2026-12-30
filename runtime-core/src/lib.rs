//! Backend-neutral inference runtime primitives for CRazy AI.
//! Control-plane contracts and bounded policy bookkeeping; no tensor kernels.

pub mod backend;
pub mod backend_router;
pub mod batching;
pub mod budget;
pub mod capability;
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
pub mod llama_cpp;
pub mod lifecycle;
pub mod mapping;
pub mod pinned_memory;
pub mod placement;
pub mod prefix_cache;
pub mod runtime;
pub mod registry;
pub mod scheduler;
pub mod slots;
pub mod telemetry;
pub mod transfer;
pub mod verification;
pub mod working_set;

pub use backend::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, BackendKvCacheSnapshot,
    BackendKvSequenceSnapshot, BatchGenerationRequest, BatchGenerationResult, BatchTokenSink,
    CancellationFlag, ChatMessage, ExecutionStats, GenerationEvent, GenerationRequest,
    InferenceBackend, ModelSpec, TokenSink,
};
pub use batching::{
    BatchAssignment, BatchCandidate, BatchPlan, BatchPlanner, BatchPlannerConfig,
    BatchPlannerError, WorkPhase,
};
pub use budget::{BudgetError, BudgetKind, BudgetLease, BudgetSnapshot, ResourceBudget};
pub use capability::{BackendCapabilityError, BackendCapabilityRequirements};
pub use cognitive::{
    CognitiveError, CognitiveFuture, CognitiveRetrievalCoordinator, CognitiveRetrievalResult,
    CognitiveWorkspace, EvidenceRecord, EvidenceSource, EvidenceSourceKind, RetrievalRequest,
    RetrievalSummary,
};
pub use context_assembler::{
    ContextAssembler, ContextAssemblyConfig, ContextAssemblyError, ContextAssemblySummary,
    RequestContext, TokenEstimator, Utf8ByteUpperBound,
};
pub use expert_cache::{
    ExpertAccessSnapshot, ExpertCacheConfig, ExpertCacheError, ExpertCachePlan, ExpertCachePlanner,
    ExpertId, ExpertPlacement,
};
#[cfg(windows)]
pub use expert_dispatch::{
    ExpertDispatchCoordinator, ExpertDispatchError, ExpertDispatchPlan, ExpertDispatchSnapshot,
};
pub use expert_prefetch::{
    ExpertPrefetchScheduler, PrefetchConfig, PrefetchError, PrefetchId, PrefetchLease,
    PrefetchPriority, PrefetchRequest, PrefetchSnapshot,
};
#[cfg(windows)]
pub use expert_store::{ExpertWeightReader, ExpertWeightStoreError, MappedExpertTensor};
pub use expert_weights::{
    ExpertTensorRange, ExpertWeightDescriptor, ExpertWeightError, ExpertWeightManifest,
};
pub use gguf::{
    ggml_type_layout, GgufDescriptorError, GgufError, GgufFile, GgufLimits, GgufModelDescriptor,
    GgufTensorInfo, GgufValue,
};
#[cfg(windows)]
pub use host_staging::{HostStagingBuffer, StagingError};
pub use kv_cache::{
    CudaKvBackingAllocation, CudaKvBackingAllocator, KvBackingAllocation, KvBackingAllocator,
    KvCacheError, KvCachePool, KvCacheSnapshot, KvSequenceLease,
};
pub use lifecycle::{
    LifecycleError, ModelLifecycle, ModelOperation, ModelOperationKind, ModelSnapshot, ModelState,
};
#[cfg(windows)]
pub use mapping::{MappedFile, MappedRegion, MappingError, WeightManager, WeightManagerSnapshot};
pub use pinned_memory::{
    CudaContext, CudaContextOwner, CudaContextSnapshot, CudaDeviceAllocationOwner,
    CudaDeviceBuffer, CudaDeviceMemoryProvider, CudaShutdownCoordinator, CudaShutdownReport,
    CudaTransferAdapter, CudaTransferError, CudaTransferEvent, PinnedHostAllocation,
    PinnedHostBuffer, PinnedHostMemoryManager, PinnedHostMemoryProvider, PinnedMemoryError,
    TrackedCudaTransfer,
};
pub use placement::{
    MemoryPlacementConfig, MemoryPlacementPlan, MemoryPlacementPlanner, MemoryPlacementUsage,
    MemoryTier, PlacementEntry, PlacementError, PlacementRequest,
};
pub use prefix_cache::{KvPrefixCache, KvPrefixCacheSnapshot};
pub use runtime::{RuntimeCore, RuntimeError, RuntimeSnapshot};
pub use registry::{RuntimeCoreRegistry, RuntimeInstanceKey};
pub use scheduler::{
    RequestClass, RequestScheduler, RequestTicket, ScheduledRequest, SchedulerConfig,
    SchedulerError, SchedulerSnapshot,
};
pub use slots::{
    ConversationClass, ConversationSlotConfig, ConversationSlotError, ConversationSlotLease,
    ConversationSlotManager, ConversationSlotSnapshot,
};
pub use telemetry::{
    BackendObservation, RequestObservation, RuntimeTelemetry, TelemetryConfig, TelemetryError,
    TelemetrySnapshot,
};
pub use transfer::{
    TransferConfig, TransferCoordinator, TransferDirection, TransferError, TransferId,
    TransferLease, TransferSnapshot,
};

pub use verification::{
    Claim, ClaimVerification, Evidence, EvidenceAssessment, EvidenceRelation, SearchExclusions,
    VerificationContext, VerificationError, VerificationPolicy, VerificationStage,
    VerificationStatus, VerificationTraceEvent,
};

pub use working_set::{
    BufferDescriptor, BufferStorage, RequestWorkingSet, WorkingSetConfig, WorkingSetError,
    WorkingSetManager, WorkingSetSnapshot, WorkingSetTier,
};

pub use backend_router::BackendRouter;

pub use llama_cpp::LlamaCppHttpBackend;
