use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use crate::{
    backend::{
        BackendCapabilities, BackendError, BackendKind, CancellationFlag, ExecutionStats,
        GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
    },
    budget::ResourceBudget,
    lifecycle::{LifecycleError, ModelLifecycle, ModelOperation, ModelOperationKind, ModelSnapshot, ModelState},
    scheduler::{
        RequestClass, RequestScheduler, RequestTicket, ScheduledRequest, SchedulerConfig,
        SchedulerError, SchedulerSnapshot,
    },
};

#[derive(Clone, Debug)]
struct QueuedRuntimeRequest {
    model_id: String,
    request: GenerationRequest,
}

#[derive(Clone, Debug)]
struct InFlightRequest {
    model_id: String,
    request_id: String,
    cancellation: CancellationFlag,
}

#[derive(Default)]
struct RuntimeState {
    models: HashMap<String, ModelSpec>,
    pending: HashMap<RequestTicket, QueuedRuntimeRequest>,
    in_flight: HashMap<RequestTicket, InFlightRequest>,
}

/// Coordinates model lifecycle, admission, scheduling, and backend execution.
/// The gate makes admission/dispatch/unload transitions mutually consistent.
pub struct RuntimeCore {
    backend: Arc<dyn InferenceBackend>,
    lifecycle: ModelLifecycle,
    scheduler: RequestScheduler,
    budget: ResourceBudget,
    gate: Arc<Mutex<RuntimeState>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeError {
    Backend(BackendError),
    Lifecycle(LifecycleError),
    Scheduler(SchedulerError),
    ModelNotReady(String),
    ModelBusy(String),
    DuplicateRequestId(String),
    CancellationUnsupported,
    QueuePayloadMissing,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Backend(error) => write!(f, "backend error: {error}"),
            Self::Lifecycle(error) => write!(f, "model lifecycle error: {error}"),
            Self::Scheduler(error) => write!(f, "scheduler error: {error}"),
            Self::ModelNotReady(id) => write!(f, "model is not ready: {id}"),
            Self::ModelBusy(id) => write!(f, "model has queued or running requests: {id}"),
            Self::DuplicateRequestId(id) => write!(f, "request ID is already active: {id}"),
            Self::CancellationUnsupported => f.write_str("backend does not support in-flight cancellation"),
            Self::QueuePayloadMissing => f.write_str("scheduler ticket has no matching runtime request payload"),
        }
    }
}
impl std::error::Error for RuntimeError {}
impl From<BackendError> for RuntimeError {
    fn from(value: BackendError) -> Self { Self::Backend(value) }
}
impl From<LifecycleError> for RuntimeError {
    fn from(value: LifecycleError) -> Self { Self::Lifecycle(value) }
}
impl From<SchedulerError> for RuntimeError {
    fn from(value: SchedulerError) -> Self { Self::Scheduler(value) }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeSnapshot {
    pub backend: BackendKind,
    pub capabilities: BackendCapabilities,
    pub scheduler: SchedulerSnapshot,
    pub pending_requests: usize,
    pub in_flight_requests: usize,
    pub loaded_models: usize,
}

struct InFlightGuard {
    state: Arc<Mutex<RuntimeState>>,
    ticket: RequestTicket,
    cancellation: CancellationFlag,
}
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        // Dropping run_next must not silently abandon a backend request.
        self.cancellation.cancel();
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.in_flight.remove(&self.ticket);
    }
}

struct ModelOperationGuard {
    lifecycle: ModelLifecycle,
    operation: Option<ModelOperation>,
}
impl ModelOperationGuard {
    fn new(lifecycle: ModelLifecycle, operation: ModelOperation) -> Self {
        Self { lifecycle, operation: Some(operation) }
    }

    fn complete(mut self, result: Result<(), String>) -> Result<ModelSnapshot, LifecycleError> {
        let operation = self.operation.take().expect("operation guard is active");
        match operation.kind() {
            ModelOperationKind::Load => self.lifecycle.complete_load(operation, result),
            ModelOperationKind::Unload => self.lifecycle.complete_unload(operation, result),
        }
    }
}
impl Drop for ModelOperationGuard {
    fn drop(&mut self) {
        let Some(operation) = self.operation.take() else { return; };
        let failure = Err("backend operation future was dropped; physical model residency is uncertain".to_owned());
        match operation.kind() {
            ModelOperationKind::Load => { let _ = self.lifecycle.complete_load(operation, failure); }
            ModelOperationKind::Unload => { let _ = self.lifecycle.complete_unload(operation, failure); }
        }
    }
}

impl RuntimeCore {
    pub fn new(
        backend: Arc<dyn InferenceBackend>,
        scheduler_config: SchedulerConfig,
        budget: ResourceBudget,
    ) -> Result<Self, SchedulerError> {
        Ok(Self {
            backend,
            lifecycle: ModelLifecycle::new(),
            scheduler: RequestScheduler::new(scheduler_config)?,
            budget,
            gate: Arc::new(Mutex::new(RuntimeState::default())),
        })
    }

    pub fn backend_kind(&self) -> BackendKind { self.backend.kind() }
    pub fn backend_capabilities(&self) -> BackendCapabilities { self.backend.capabilities() }
    pub fn resource_budget(&self) -> &ResourceBudget { &self.budget }

    pub async fn load_model(&self, spec: ModelSpec) -> Result<ModelSnapshot, RuntimeError> {
        spec.validate()?;
        let operation = {
            let mut state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            let operation = self.lifecycle.begin_load(spec.model_id.clone())?;
            state.models.insert(spec.model_id.clone(), spec.clone());
            operation
        };

        let operation = ModelOperationGuard::new(self.lifecycle.clone(), operation);
        match self.backend.load(&spec).await {
            Ok(()) => Ok(operation.complete(Ok(()))?),
            Err(error) => {
                let message = error.message().to_owned();
                let _ = operation.complete(Err(message));
                Err(RuntimeError::Backend(error))
            }
        }
    }

    pub async fn unload_model(&self, model_id: &str) -> Result<ModelSnapshot, RuntimeError> {
        let operation = {
            let state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            let pending = state.pending.values().any(|request| request.model_id == model_id);
            let running = state.in_flight.values().any(|request| request.model_id == model_id);
            if pending || running {
                return Err(RuntimeError::ModelBusy(model_id.to_owned()));
            }
            self.lifecycle.begin_unload(model_id)?
        };

        let operation = ModelOperationGuard::new(self.lifecycle.clone(), operation);
        match self.backend.unload(model_id).await {
            Ok(()) => {
                let mut state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
                let snapshot = operation.complete(Ok(()))?;
                state.models.remove(model_id);
                Ok(snapshot)
            }
            Err(error) => {
                let message = error.message().to_owned();
                let _ = operation.complete(Err(message));
                Err(RuntimeError::Backend(error))
            }
        }
    }

    pub fn submit(
        &self,
        model_id: impl Into<String>,
        request: GenerationRequest,
        class: RequestClass,
    ) -> Result<RequestTicket, RuntimeError> {
        request.validate()?;
        let model_id = model_id.into();
        let mut state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        let model = self.lifecycle.snapshot(&model_id)?;
        if !matches!(model.state, ModelState::Ready { .. }) {
            return Err(RuntimeError::ModelNotReady(model_id));
        }
        let duplicate_pending = state.pending.values().any(|r| r.request.request_id == request.request_id);
        let duplicate_running = state.in_flight.values().any(|r| r.request_id == request.request_id);
        if duplicate_pending || duplicate_running {
            return Err(RuntimeError::DuplicateRequestId(request.request_id));
        }
        let ticket = self.scheduler.enqueue(request.request_id.clone(), class)?;
        state.pending.insert(ticket, QueuedRuntimeRequest { model_id, request });
        Ok(ticket)
    }

    pub fn cancel(&self, ticket: RequestTicket) -> Result<bool, RuntimeError> {
        let mut state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        if state.pending.remove(&ticket).is_some() {
            self.scheduler.cancel(ticket);
            return Ok(true);
        }
        if let Some(request) = state.in_flight.get(&ticket) {
            if !self.backend.capabilities().cancellation {
                return Err(RuntimeError::CancellationUnsupported);
            }
            request.cancellation.cancel();
            return Ok(true);
        }
        Ok(false)
    }

    /// Executes one queued request. Returns None when the queue is empty.
    /// The in-flight guard removes ownership even if this future is dropped.
    pub async fn run_next(
        &self,
        sink: &mut dyn TokenSink,
    ) -> Result<Option<(ScheduledRequest, ExecutionStats)>, RuntimeError> {
        let (scheduled, queued, cancellation) = {
            let mut state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            let Some(scheduled) = self.scheduler.dequeue_next() else { return Ok(None); };
            let Some(queued) = state.pending.remove(&scheduled.ticket) else {
                return Err(RuntimeError::QueuePayloadMissing);
            };
            let model = self.lifecycle.snapshot(&queued.model_id)?;
            if !matches!(model.state, ModelState::Ready { .. }) {
                return Err(RuntimeError::ModelNotReady(queued.model_id));
            }
            let cancellation = CancellationFlag::default();
            state.in_flight.insert(scheduled.ticket, InFlightRequest {
                model_id: queued.model_id.clone(),
                request_id: queued.request.request_id.clone(),
                cancellation: cancellation.clone(),
            });
            (scheduled, queued, cancellation)
        };

        let _guard = InFlightGuard {
            state: self.gate.clone(),
            ticket: scheduled.ticket,
            cancellation: cancellation.clone(),
        };
        let stats = self.backend.generate(queued.request, cancellation, sink).await?;
        Ok(Some((scheduled, stats)))
    }

    pub fn snapshot(&self) -> RuntimeSnapshot {
        let state = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        let loaded_models = state.models.keys().filter(|model_id| {
            self.lifecycle.snapshot(model_id)
                .map(|snapshot| matches!(snapshot.state, ModelState::Ready { .. }))
                .unwrap_or(false)
        }).count();
        RuntimeSnapshot {
            backend: self.backend.kind(),
            capabilities: self.backend.capabilities(),
            scheduler: self.scheduler.snapshot(std::time::Instant::now()),
            pending_requests: state.pending.len(),
            in_flight_requests: state.in_flight.len(),
            loaded_models,
        }
    }
}
