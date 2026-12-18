//! Backend-neutral inference runtime primitives for CRazy AI.
//! This crate owns control contracts and bounded resource bookkeeping, not tensor kernels.

pub mod backend;
pub mod budget;
pub mod kv_cache;
pub mod lifecycle;
pub mod scheduler;

pub use backend::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag,
    ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};
pub use budget::{BudgetError, BudgetKind, BudgetLease, BudgetSnapshot, ResourceBudget};
pub use kv_cache::{KvCacheError, KvCachePool, KvCacheSnapshot, KvSequenceLease};

pub use lifecycle::{
    LifecycleError, ModelLifecycle, ModelOperation, ModelOperationKind, ModelSnapshot, ModelState,
};
pub use scheduler::{
    RequestClass, RequestScheduler, RequestTicket, ScheduledRequest, SchedulerConfig,
    SchedulerError, SchedulerSnapshot,
};
