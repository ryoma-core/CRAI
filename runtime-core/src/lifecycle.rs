use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelOperationKind {
    Load,
    Unload,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelState {
    Unloaded,
    Loading { operation_id: u64 },
    Ready { generation: u64 },
    Unloading { operation_id: u64 },
    Failed { message: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelOperation {
    model_id: String,
    operation_id: u64,
    kind: ModelOperationKind,
}
impl ModelOperation {
    pub fn model_id(&self) -> &str {
        &self.model_id
    }
    pub fn operation_id(&self) -> u64 {
        self.operation_id
    }
    pub fn kind(&self) -> ModelOperationKind {
        self.kind
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelSnapshot {
    pub model_id: String,
    pub state: ModelState,
    pub generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LifecycleError {
    InvalidModelId,
    UnknownModel(String),
    ModelAlreadyReady(String),
    ModelNotReady(String),
    ReconciliationRequired(String),
    OperationInProgress(String),
    OperationIdExhausted,
    GenerationExhausted(String),
    StaleOperation { model_id: String, operation_id: u64 },
    WrongOperationKind,
}
impl std::fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidModelId => f.write_str("model ID must not be empty"),
            Self::UnknownModel(id) => write!(f, "unknown model: {id}"),
            Self::ModelAlreadyReady(id) => write!(f, "model is already ready: {id}"),
            Self::ModelNotReady(id) => write!(f, "model is not ready: {id}"),
            Self::ReconciliationRequired(id) => write!(
                f,
                "model residency is uncertain; unload/reconcile it before loading: {id}"
            ),
            Self::OperationInProgress(id) => {
                write!(f, "model operation is already in progress: {id}")
            }
            Self::OperationIdExhausted => f.write_str("model operation ID counter exhausted"),
            Self::GenerationExhausted(id) => write!(f, "model generation counter exhausted: {id}"),
            Self::StaleOperation {
                model_id,
                operation_id,
            } => write!(f, "stale operation {operation_id} for model {model_id}"),
            Self::WrongOperationKind => {
                f.write_str("operation kind does not match completion method")
            }
        }
    }
}
impl std::error::Error for LifecycleError {}

#[derive(Clone, Debug)]
struct ModelRecord {
    state: ModelState,
    generation: u64,
}
#[derive(Debug)]
struct RegistryState {
    next_operation_id: u64,
    models: HashMap<String, ModelRecord>,
}

#[derive(Clone, Debug)]
pub struct ModelLifecycle {
    state: Arc<Mutex<RegistryState>>,
}
impl Default for ModelLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelLifecycle {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(RegistryState {
                next_operation_id: 1,
                models: HashMap::new(),
            })),
        }
    }

    pub fn begin_load(
        &self,
        model_id: impl Into<String>,
    ) -> Result<ModelOperation, LifecycleError> {
        let model_id = model_id.into();
        if model_id.trim().is_empty() {
            return Err(LifecycleError::InvalidModelId);
        }
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match registry.models.get(&model_id).map(|r| &r.state) {
            Some(ModelState::Ready { .. }) => {
                return Err(LifecycleError::ModelAlreadyReady(model_id))
            }
            Some(ModelState::Loading { .. } | ModelState::Unloading { .. }) => {
                return Err(LifecycleError::OperationInProgress(model_id))
            }
            Some(ModelState::Failed { .. }) => {
                return Err(LifecycleError::ReconciliationRequired(model_id))
            }
            _ => {}
        }
        let operation_id = registry.next_operation_id;
        registry.next_operation_id = operation_id
            .checked_add(1)
            .ok_or(LifecycleError::OperationIdExhausted)?;
        let record = registry
            .models
            .entry(model_id.clone())
            .or_insert(ModelRecord {
                state: ModelState::Unloaded,
                generation: 0,
            });
        record.state = ModelState::Loading { operation_id };
        Ok(ModelOperation {
            model_id,
            operation_id,
            kind: ModelOperationKind::Load,
        })
    }

    pub fn complete_load(
        &self,
        operation: ModelOperation,
        result: Result<(), String>,
    ) -> Result<ModelSnapshot, LifecycleError> {
        if operation.kind != ModelOperationKind::Load {
            return Err(LifecycleError::WrongOperationKind);
        }
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = registry
            .models
            .get_mut(&operation.model_id)
            .ok_or_else(|| LifecycleError::UnknownModel(operation.model_id.clone()))?;
        if record.state
            != (ModelState::Loading {
                operation_id: operation.operation_id,
            })
        {
            return Err(LifecycleError::StaleOperation {
                model_id: operation.model_id,
                operation_id: operation.operation_id,
            });
        }
        match result {
            Ok(()) => {
                let Some(next_generation) = record.generation.checked_add(1) else {
                    record.state = ModelState::Failed {
                        message: "model generation counter exhausted; backend residency requires reconciliation".into(),
                    };
                    return Err(LifecycleError::GenerationExhausted(operation.model_id));
                };
                record.generation = next_generation;
                record.state = ModelState::Ready {
                    generation: record.generation,
                };
            }
            Err(message) => record.state = ModelState::Failed { message },
        }
        Ok(ModelSnapshot {
            model_id: operation.model_id,
            state: record.state.clone(),
            generation: record.generation,
        })
    }

    /// Marks an externally loaded model Ready without issuing a second load.
    /// The caller must verify physical backend residency before adoption.
    pub fn adopt_ready(
        &self,
        model_id: impl Into<String>,
    ) -> Result<ModelSnapshot, LifecycleError> {
        let model_id = model_id.into();
        if model_id.trim().is_empty() {
            return Err(LifecycleError::InvalidModelId);
        }
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(record) = registry.models.get(&model_id) {
            match &record.state {
                ModelState::Ready { .. } => {
                    return Err(LifecycleError::ModelAlreadyReady(model_id))
                }
                ModelState::Loading { .. } | ModelState::Unloading { .. } => {
                    return Err(LifecycleError::OperationInProgress(model_id));
                }
                ModelState::Failed { .. } => {
                    return Err(LifecycleError::ReconciliationRequired(model_id))
                }
                ModelState::Unloaded => {}
            }
        }
        let record = registry
            .models
            .entry(model_id.clone())
            .or_insert(ModelRecord {
                state: ModelState::Unloaded,
                generation: 0,
            });
        let Some(next_generation) = record.generation.checked_add(1) else {
            record.state = ModelState::Failed {
                message: "model generation counter exhausted during external adoption".into(),
            };
            return Err(LifecycleError::GenerationExhausted(model_id));
        };
        record.generation = next_generation;
        record.state = ModelState::Ready {
            generation: next_generation,
        };
        Ok(ModelSnapshot {
            model_id,
            state: record.state.clone(),
            generation: record.generation,
        })
    }

    pub fn begin_unload(&self, model_id: &str) -> Result<ModelOperation, LifecycleError> {
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = registry
            .models
            .get(model_id)
            .ok_or_else(|| LifecycleError::UnknownModel(model_id.to_owned()))?;
        match &record.state {
            ModelState::Ready { .. } | ModelState::Failed { .. } => {}
            ModelState::Loading { .. } | ModelState::Unloading { .. } => {
                return Err(LifecycleError::OperationInProgress(model_id.to_owned()))
            }
            _ => return Err(LifecycleError::ModelNotReady(model_id.to_owned())),
        }
        let operation_id = registry.next_operation_id;
        registry.next_operation_id = operation_id
            .checked_add(1)
            .ok_or(LifecycleError::OperationIdExhausted)?;
        let record = registry
            .models
            .get_mut(model_id)
            .expect("model record checked above");
        record.state = ModelState::Unloading { operation_id };
        Ok(ModelOperation {
            model_id: model_id.to_owned(),
            operation_id,
            kind: ModelOperationKind::Unload,
        })
    }

    pub fn complete_unload(
        &self,
        operation: ModelOperation,
        result: Result<(), String>,
    ) -> Result<ModelSnapshot, LifecycleError> {
        if operation.kind != ModelOperationKind::Unload {
            return Err(LifecycleError::WrongOperationKind);
        }
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = registry
            .models
            .get_mut(&operation.model_id)
            .ok_or_else(|| LifecycleError::UnknownModel(operation.model_id.clone()))?;
        if record.state
            != (ModelState::Unloading {
                operation_id: operation.operation_id,
            })
        {
            return Err(LifecycleError::StaleOperation {
                model_id: operation.model_id,
                operation_id: operation.operation_id,
            });
        }
        // Failed unload means physical residency is uncertain; never advertise Ready.
        record.state = match result {
            Ok(()) => ModelState::Unloaded,
            Err(message) => ModelState::Failed { message },
        };
        Ok(ModelSnapshot {
            model_id: operation.model_id,
            state: record.state.clone(),
            generation: record.generation,
        })
    }

    /// Marks a previously ready model as residency-uncertain when an execution
    /// future is abandoned before the backend confirms that native work stopped.
    /// Recovery must pass through unload/reconciliation before another load.
    pub fn mark_residency_uncertain(
        &self,
        model_id: &str,
        message: impl Into<String>,
    ) -> Result<ModelSnapshot, LifecycleError> {
        let mut registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = registry
            .models
            .get_mut(model_id)
            .ok_or_else(|| LifecycleError::UnknownModel(model_id.to_owned()))?;
        match &record.state {
            ModelState::Ready { .. } => {
                record.state = ModelState::Failed {
                    message: message.into(),
                };
            }
            ModelState::Failed { .. } => {}
            _ => return Err(LifecycleError::OperationInProgress(model_id.to_owned())),
        }
        Ok(ModelSnapshot {
            model_id: model_id.to_owned(),
            state: record.state.clone(),
            generation: record.generation,
        })
    }

    pub fn snapshot(&self, model_id: &str) -> Result<ModelSnapshot, LifecycleError> {
        let registry = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = registry
            .models
            .get(model_id)
            .ok_or_else(|| LifecycleError::UnknownModel(model_id.to_owned()))?;
        Ok(ModelSnapshot {
            model_id: model_id.to_owned(),
            state: record.state.clone(),
            generation: record.generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn load_transitions_to_ready_and_increments_generation() {
        let lifecycle = ModelLifecycle::new();
        let op = lifecycle.begin_load("qwen").unwrap();
        let state = lifecycle.complete_load(op, Ok(())).unwrap();
        assert_eq!(state.state, ModelState::Ready { generation: 1 });
        assert_eq!(state.generation, 1);
    }
    #[test]
    fn external_adoption_marks_model_ready_and_advances_generation() {
        let lifecycle = ModelLifecycle::new();
        let adopted = lifecycle.adopt_ready("externally-loaded").unwrap();
        assert_eq!(adopted.state, ModelState::Ready { generation: 1 });
        assert_eq!(lifecycle.snapshot("externally-loaded").unwrap(), adopted);
        assert_eq!(
            lifecycle.adopt_ready("externally-loaded").unwrap_err(),
            LifecycleError::ModelAlreadyReady("externally-loaded".into())
        );
    }

    #[test]
    fn concurrent_load_is_rejected() {
        let lifecycle = ModelLifecycle::new();
        let _op = lifecycle.begin_load("qwen").unwrap();
        assert_eq!(
            lifecycle.begin_load("qwen").unwrap_err(),
            LifecycleError::OperationInProgress("qwen".into())
        );
    }
    #[test]
    fn stale_completion_cannot_overwrite_newer_operation() {
        let lifecycle = ModelLifecycle::new();
        let first = lifecycle.begin_load("qwen").unwrap();
        lifecycle
            .complete_load(first.clone(), Err("failed".into()))
            .unwrap();
        assert_eq!(
            lifecycle.begin_load("qwen").unwrap_err(),
            LifecycleError::ReconciliationRequired("qwen".into())
        );
        let recovery = lifecycle.begin_unload("qwen").unwrap();
        lifecycle.complete_unload(recovery, Ok(())).unwrap();
        let second = lifecycle.begin_load("qwen").unwrap();
        assert!(matches!(
            lifecycle.complete_load(first, Ok(())),
            Err(LifecycleError::StaleOperation { .. })
        ));
        lifecycle.complete_load(second, Ok(())).unwrap();
        assert_eq!(lifecycle.snapshot("qwen").unwrap().generation, 1);
    }
    #[test]
    fn failed_unload_marks_residency_uncertain() {
        let lifecycle = ModelLifecycle::new();
        let load = lifecycle.begin_load("qwen").unwrap();
        lifecycle.complete_load(load, Ok(())).unwrap();
        let unload = lifecycle.begin_unload("qwen").unwrap();
        let snapshot = lifecycle
            .complete_unload(unload, Err("backend timeout".into()))
            .unwrap();
        assert_eq!(
            snapshot.state,
            ModelState::Failed {
                message: "backend timeout".into()
            }
        );
        assert_eq!(
            lifecycle.begin_load("qwen").unwrap_err(),
            LifecycleError::ReconciliationRequired("qwen".into())
        );
        let recovery = lifecycle.begin_unload("qwen").unwrap();
        assert_eq!(
            lifecycle.complete_unload(recovery, Ok(())).unwrap().state,
            ModelState::Unloaded
        );
    }
    #[test]
    fn abandoned_execution_marks_ready_residency_uncertain_until_unload() {
        let lifecycle = ModelLifecycle::new();
        let load = lifecycle.begin_load("qwen").unwrap();
        lifecycle.complete_load(load, Ok(())).unwrap();

        let uncertain = lifecycle
            .mark_residency_uncertain("qwen", "execution future was dropped")
            .unwrap();
        assert!(matches!(uncertain.state, ModelState::Failed { .. }));
        assert_eq!(
            lifecycle.begin_load("qwen").unwrap_err(),
            LifecycleError::ReconciliationRequired("qwen".into())
        );

        let unload = lifecycle.begin_unload("qwen").unwrap();
        assert_eq!(
            lifecycle.complete_unload(unload, Ok(())).unwrap().state,
            ModelState::Unloaded
        );
    }

    #[test]
    fn reload_increments_generation_monotonically() {
        let lifecycle = ModelLifecycle::new();
        let load = lifecycle.begin_load("qwen").unwrap();
        lifecycle.complete_load(load, Ok(())).unwrap();
        let unload = lifecycle.begin_unload("qwen").unwrap();
        lifecycle.complete_unload(unload, Ok(())).unwrap();
        let reload = lifecycle.begin_load("qwen").unwrap();
        assert_eq!(
            lifecycle.complete_load(reload, Ok(())).unwrap().generation,
            2
        );
    }
}
