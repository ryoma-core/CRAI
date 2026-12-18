//! Backend-neutral inference runtime primitives for CRazy AI.
//! This crate owns control contracts and bounded resource bookkeeping, not tensor kernels.

pub mod backend;
pub mod budget;
pub mod kv_cache;

pub use backend::{BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag, ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink};
pub use budget::{BudgetError, BudgetKind, BudgetLease, BudgetSnapshot, ResourceBudget};
pub use kv_cache::{KvCacheError, KvCachePool, KvCacheSnapshot, KvSequenceLease};
