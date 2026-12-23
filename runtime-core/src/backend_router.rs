use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use crate::backend::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, BackendKvCacheSnapshot,
    BatchGenerationRequest, BatchGenerationResult, BatchTokenSink, CancellationFlag,
    ExecutionStats, GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};

/// Routes each model to its owning backend while retaining a fallback backend.
///
/// The router does not pretend that backend capabilities are interchangeable:
/// callers can query the selected backend for a model and validate requirements
/// before admitting that model.
pub struct BackendRouter {
    fallback: Arc<dyn InferenceBackend>,
    models: RwLock<HashMap<String, Arc<dyn InferenceBackend>>>,
}

impl BackendRouter {
    pub fn new(fallback: Arc<dyn InferenceBackend>) -> Self {
        Self {
            fallback,
            models: RwLock::new(HashMap::new()),
        }
    }

    pub fn register_model_backend(
        &self,
        model_id: impl Into<String>,
        backend: Arc<dyn InferenceBackend>,
    ) -> Result<(), BackendError> {
        let model_id = model_id.into();
        if model_id.trim().is_empty() {
            return Err(BackendError::new("model_id must not be empty"));
        }
        let mut models = self.models.write().unwrap_or_else(|p| p.into_inner());
        models.insert(model_id, backend);
        Ok(())
    }

    pub fn unregister_model_backend(&self, model_id: &str) -> bool {
        self.models
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(model_id)
            .is_some()
    }

    pub fn backend_for_model(&self, model_id: &str) -> Arc<dyn InferenceBackend> {
        self.models
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(model_id)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.fallback))
    }

    pub fn capabilities_for_model(&self, model_id: &str) -> BackendCapabilities {
        self.backend_for_model(model_id).capabilities()
    }

    pub fn kind_for_model(&self, model_id: &str) -> BackendKind {
        self.backend_for_model(model_id).kind()
    }
}

impl InferenceBackend for BackendRouter {
    fn kind(&self) -> BackendKind {
        self.fallback.kind()
    }

    fn capabilities(&self) -> BackendCapabilities {
        self.fallback.capabilities()
    }

    fn capabilities_for_model(&self, model_id: &str) -> BackendCapabilities {
        BackendRouter::capabilities_for_model(self, model_id)
    }

    fn kind_for_model(&self, model_id: &str) -> BackendKind {
        BackendRouter::kind_for_model(self, model_id)
    }

    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        let backend = self.backend_for_model(&model.model_id);
        Box::pin(async move { backend.load(model).await })
    }

    fn unload<'a>(&'a self, model_id: &'a str) -> BackendFuture<'a, ()> {
        let backend = self.backend_for_model(model_id);
        Box::pin(async move { backend.unload(model_id).await })
    }

    fn adopt_loaded_model<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        let backend = self.backend_for_model(&model.model_id);
        Box::pin(async move { backend.adopt_loaded_model(model).await })
    }

    fn generate<'a>(
        &'a self,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        let backend = self.backend_for_model("");
        Box::pin(async move { backend.generate(request, cancellation, sink).await })
    }

    fn generate_for_model<'a>(
        &'a self,
        model_id: &'a str,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        let backend = self.backend_for_model(model_id);
        Box::pin(async move {
            backend
                .generate_for_model(model_id, request, cancellation, sink)
                .await
        })
    }

    fn generate_batch<'a>(
        &'a self,
        requests: Vec<BatchGenerationRequest>,
        sink: &'a dyn BatchTokenSink,
    ) -> BackendFuture<'a, Vec<BatchGenerationResult>> {
        Box::pin(async move {
            let mut results = Vec::with_capacity(requests.len());
            for item in requests {
                let backend = self.backend_for_model(&item.model_id);
                let request_id = item.request.request_id.clone();
                struct RoutedSink<'a> {
                    request_id: &'a str,
                    downstream: &'a dyn BatchTokenSink,
                }
                impl BatchTokenSink for RoutedSink<'_> {
                    fn push(
                        &self,
                        _request_id: &str,
                        event: crate::backend::GenerationEvent,
                    ) -> Result<(), BackendError> {
                        self.downstream.push(self.request_id, event)
                    }
                }
                let bridge = RoutedSink {
                    request_id: &request_id,
                    downstream: sink,
                };
                let result = match item.context {
                    Some(context) => {
                        backend
                            .generate_with_context_for_model(
                                &item.model_id,
                                item.request,
                                context,
                                item.cancellation,
                                &mut BatchTokenBridge {
                                    request_id: &request_id,
                                    sink: &bridge,
                                },
                            )
                            .await
                    }
                    None => {
                        backend
                            .generate_for_model(
                                &item.model_id,
                                item.request,
                                item.cancellation,
                                &mut BatchTokenBridge {
                                    request_id: &request_id,
                                    sink: &bridge,
                                },
                            )
                            .await
                    }
                };
                results.push(BatchGenerationResult { request_id, result });
            }
            Ok(results)
        })
    }

    fn kv_cache_snapshot<'a>(
        &'a self,
        model_id: &'a str,
    ) -> BackendFuture<'a, Option<BackendKvCacheSnapshot>> {
        let backend = self.backend_for_model(model_id);
        Box::pin(async move { backend.kv_cache_snapshot(model_id).await })
    }

    fn evict_idle_kv_sequence<'a>(
        &'a self,
        model_id: &'a str,
        sequence_id: u64,
    ) -> BackendFuture<'a, u64> {
        let backend = self.backend_for_model(model_id);
        Box::pin(async move { backend.evict_idle_kv_sequence(model_id, sequence_id).await })
    }
}

struct BatchTokenBridge<'a> {
    request_id: &'a str,
    sink: &'a dyn BatchTokenSink,
}
impl TokenSink for BatchTokenBridge<'_> {
    fn push(&mut self, event: crate::backend::GenerationEvent) -> Result<(), BackendError> {
        self.sink.push(self.request_id, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        BackendCapabilities, BackendError, BackendFuture, BackendKind, BackendKvCacheSnapshot,
        BatchGenerationRequest, BatchGenerationResult, BatchTokenSink, CancellationFlag,
        ExecutionStats, GenerationRequest, ModelSpec, TokenSink,
    };
    use std::time::Duration;

    struct TestBackend {
        kind: BackendKind,
        capabilities: BackendCapabilities,
    }
    impl InferenceBackend for TestBackend {
        fn kind(&self) -> BackendKind {
            self.kind
        }
        fn capabilities(&self) -> BackendCapabilities {
            self.capabilities
        }
        fn load<'a>(&'a self, _model: &'a ModelSpec) -> BackendFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn unload<'a>(&'a self, _model_id: &'a str) -> BackendFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn generate<'a>(
            &'a self,
            _request: GenerationRequest,
            _cancellation: CancellationFlag,
            sink: &'a mut dyn TokenSink,
        ) -> BackendFuture<'a, ExecutionStats> {
            Box::pin(async move {
                sink.push(crate::backend::GenerationEvent::Finished)?;
                Ok(ExecutionStats {
                    total_duration: Duration::ZERO,
                    ..Default::default()
                })
            })
        }
        fn generate_batch<'a>(
            &'a self,
            _requests: Vec<BatchGenerationRequest>,
            _sink: &'a dyn BatchTokenSink,
        ) -> BackendFuture<'a, Vec<BatchGenerationResult>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn kv_cache_snapshot<'a>(
            &'a self,
            _model_id: &'a str,
        ) -> BackendFuture<'a, Option<BackendKvCacheSnapshot>> {
            Box::pin(async { Ok(None) })
        }
    }

    #[test]
    fn routes_model_kind_and_capabilities_to_registered_backend() {
        let fallback = Arc::new(TestBackend {
            kind: BackendKind::LlamaCpp,
            capabilities: BackendCapabilities::default(),
        });
        let native = Arc::new(TestBackend {
            kind: BackendKind::Native,
            capabilities: BackendCapabilities {
                streaming: true,
                gpu_offload: true,
                ..Default::default()
            },
        });
        let router = BackendRouter::new(fallback);
        router
            .register_model_backend("native-model", native)
            .unwrap();
        assert_eq!(router.kind_for_model("native-model"), BackendKind::Native);
        assert!(router.capabilities_for_model("native-model").gpu_offload);
        assert_eq!(router.kind_for_model("unregistered"), BackendKind::LlamaCpp);
        assert!(!router.capabilities_for_model("unregistered").gpu_offload);
    }

    #[test]
    fn unregister_restores_fallback_backend() {
        let fallback = Arc::new(TestBackend {
            kind: BackendKind::LlamaCpp,
            capabilities: BackendCapabilities::default(),
        });
        let native = Arc::new(TestBackend {
            kind: BackendKind::Native,
            capabilities: BackendCapabilities::default(),
        });
        let router = BackendRouter::new(fallback);
        router.register_model_backend("m", native).unwrap();
        assert!(router.unregister_model_backend("m"));
        assert!(!router.unregister_model_backend("m"));
        assert_eq!(router.kind_for_model("m"), BackendKind::LlamaCpp);
    }

    #[test]
    fn rejects_empty_model_registration() {
        let fallback = Arc::new(TestBackend {
            kind: BackendKind::LlamaCpp,
            capabilities: BackendCapabilities::default(),
        });
        let router = BackendRouter::new(fallback);
        let native = Arc::new(TestBackend {
            kind: BackendKind::Native,
            capabilities: BackendCapabilities::default(),
        });
        assert!(router.register_model_backend("  ", native).is_err());
    }
}
