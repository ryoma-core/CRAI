use std::{
    collections::{HashMap, HashSet},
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
            // Preserve input order while grouping requests by the exact backend
            // instance. Native adapters can now receive their whole model batch.
            let mut request_order = Vec::with_capacity(requests.len());
            let mut seen_ids = HashSet::with_capacity(requests.len());
            let mut groups: Vec<(Arc<dyn InferenceBackend>, Vec<BatchGenerationRequest>)> =
                Vec::new();

            for item in requests {
                let request_id = item.request.request_id.clone();
                if !seen_ids.insert(request_id.clone()) {
                    return Err(BackendError::new(format!(
                        "duplicate request ID in routed batch: {request_id}"
                    )));
                }
                request_order.push(request_id);
                let backend = self.backend_for_model(&item.model_id);
                if let Some((_, grouped)) = groups
                    .iter_mut()
                    .find(|(candidate, _)| Arc::ptr_eq(candidate, &backend))
                {
                    grouped.push(item);
                } else {
                    groups.push((backend, vec![item]));
                }
            }

            let mut results_by_id = HashMap::with_capacity(request_order.len());
            for (backend, grouped_requests) in groups {
                let expected_ids: Vec<_> = grouped_requests
                    .iter()
                    .map(|item| item.request.request_id.clone())
                    .collect();
                let routed_sink = RoutedBatchSink {
                    request_ids: expected_ids.iter().cloned().collect(),
                    downstream: sink,
                };
                let group_results = backend
                    .generate_batch(grouped_requests, &routed_sink)
                    .await?;
                let mut group_results_by_id = HashMap::with_capacity(group_results.len());
                for result in group_results {
                    if !routed_sink.request_ids.contains(&result.request_id) {
                        return Err(BackendError::new(format!(
                            "backend returned a result for unknown request ID: {}",
                            result.request_id
                        )));
                    }
                    if group_results_by_id
                        .insert(result.request_id.clone(), result.result)
                        .is_some()
                    {
                        return Err(BackendError::new(format!(
                            "backend returned duplicate result for request ID: {}",
                            result.request_id
                        )));
                    }
                }
                for request_id in expected_ids {
                    let result = group_results_by_id.remove(&request_id).unwrap_or_else(|| {
                        Err(BackendError::new(format!(
                            "backend batch omitted result for request '{request_id}'"
                        )))
                    });
                    results_by_id.insert(request_id, result);
                }
            }

            Ok(request_order
                .into_iter()
                .map(|request_id| BatchGenerationResult {
                    result: results_by_id.remove(&request_id).unwrap_or_else(|| {
                        Err(BackendError::new(format!(
                            "router lost result for request '{request_id}'"
                        )))
                    }),
                    request_id,
                })
                .collect())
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

struct RoutedBatchSink<'a> {
    request_ids: HashSet<String>,
    downstream: &'a dyn BatchTokenSink,
}
impl BatchTokenSink for RoutedBatchSink<'_> {
    fn push(
        &self,
        request_id: &str,
        event: crate::backend::GenerationEvent,
    ) -> Result<(), BackendError> {
        if !self.request_ids.contains(request_id) {
            return Err(BackendError::new(format!(
                "backend emitted an event for unknown batch request ID: {request_id}"
            )));
        }
        self.downstream.push(request_id, event)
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
        BackendCapabilities, BackendFuture, BackendKind, BackendKvCacheSnapshot,
        BatchGenerationRequest, BatchGenerationResult, BatchTokenSink, CancellationFlag,
        ExecutionStats, GenerationRequest, ModelSpec, TokenSink,
    };
    use std::{
        future::Future,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Waker},
        time::Duration,
    };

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

    struct BatchSpyBackend {
        batch_calls: Arc<AtomicUsize>,
        single_calls: Arc<AtomicUsize>,
    }
    impl InferenceBackend for BatchSpyBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Custom
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities::default()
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
            self.single_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                sink.push(crate::backend::GenerationEvent::Finished)?;
                Ok(ExecutionStats::default())
            })
        }
        fn generate_batch<'a>(
            &'a self,
            requests: Vec<BatchGenerationRequest>,
            sink: &'a dyn BatchTokenSink,
        ) -> BackendFuture<'a, Vec<BatchGenerationResult>> {
            self.batch_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let mut results = Vec::with_capacity(requests.len());
                for item in requests {
                    let request_id = item.request.request_id.clone();
                    sink.push(
                        &request_id,
                        crate::backend::GenerationEvent::Token("batch".into()),
                    )?;
                    results.push(BatchGenerationResult {
                        request_id,
                        result: Ok(ExecutionStats::default()),
                    });
                }
                Ok(results)
            })
        }
    }

    #[derive(Default)]
    struct EventCollector;
    impl BatchTokenSink for EventCollector {
        fn push(
            &self,
            _request_id: &str,
            _event: crate::backend::GenerationEvent,
        ) -> Result<(), BackendError> {
            Ok(())
        }
    }

    fn block_on_ready<F: Future>(future: F) -> F::Output {
        let mut future = Box::pin(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn router_delegates_grouped_requests_to_native_backend_batch() {
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let single_calls = Arc::new(AtomicUsize::new(0));
        let backend: Arc<dyn InferenceBackend> = Arc::new(BatchSpyBackend {
            batch_calls: batch_calls.clone(),
            single_calls: single_calls.clone(),
        });
        let router = BackendRouter::new(backend.clone());
        router
            .register_model_backend("model-a", backend.clone())
            .unwrap();
        router.register_model_backend("model-b", backend).unwrap();

        let make_request = |model_id: &str, request_id: &str| BatchGenerationRequest {
            model_id: model_id.into(),
            request: GenerationRequest {
                request_id: request_id.into(),
                prompt: "test".into(),
                messages: Vec::new(),
                extra_json: "{}".into(),
                max_new_tokens: 1,
                temperature: 0.0,
            },
            cancellation: CancellationFlag::default(),
            phase: crate::batching::WorkPhase::Prefill,
            token_budget: 1,
            context: None,
        };
        let sink = EventCollector;
        let results = block_on_ready(router.generate_batch(
            vec![
                make_request("model-b", "second"),
                make_request("model-a", "first"),
            ],
            &sink,
        ))
        .unwrap();

        assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(single_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            results
                .iter()
                .map(|item| item.request_id.as_str())
                .collect::<Vec<_>>(),
            vec!["second", "first"]
        );
        assert!(results.iter().all(|item| item.result.is_ok()));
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
