use crate::{context_assembler::RequestContext, kv_cache::KvBackingAllocator};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, BackendError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BackendKind {
    LlamaCpp,
    Vllm,
    Sglang,
    TensorRtLlm,
    ExLlama,
    KTransformers,
    Native,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BackendCapabilities {
    pub streaming: bool,
    pub cancellation: bool,
    pub continuous_batching: bool,
    pub paged_kv_cache: bool,
    pub prefix_cache: bool,
    pub kv_cache_telemetry: bool,
    pub cpu_offload: bool,
    pub gpu_offload: bool,
    pub speculative_decoding: bool,
    pub batched_speculative_decoding: bool,
    pub structured_output: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelSpec {
    pub model_id: String,
    pub model_path: String,
    pub context_tokens: u32,
}

impl ModelSpec {
    pub fn validate(&self) -> Result<(), BackendError> {
        if self.model_id.trim().is_empty() {
            return Err(BackendError::new("model_id must not be empty"));
        }
        if self.model_path.trim().is_empty() {
            return Err(BackendError::new("model_path must not be empty"));
        }
        if self.context_tokens == 0 {
            return Err(BackendError::new(
                "context_tokens must be greater than zero",
            ));
        }
        Ok(())
    }
}

/// OpenAI-compatible chat message preserved across RuntimeCore dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    /// Original OpenAI-compatible message JSON, preserving tool calls and metadata.
    pub raw_json: String,
}

impl ChatMessage {
    pub fn validate(&self) -> Result<(), BackendError> {
        if !matches!(
            self.role.as_str(),
            "system" | "developer" | "user" | "assistant" | "tool" | "function"
        ) {
            return Err(BackendError::new(format!(
                "unsupported chat message role: {}",
                self.role
            )));
        }
        if self.content.trim().is_empty() && self.raw_json.trim().is_empty() {
            return Err(BackendError::new(
                "chat message content or raw_json must not be empty",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GenerationRequest {
    pub request_id: String,
    /// Legacy single-prompt input. Ignored when structured messages are supplied.
    pub prompt: String,
    /// Structured role/content messages, preserved without flattening into a user prompt.
    pub messages: Vec<ChatMessage>,
    /// Additional OpenAI-compatible generation options serialized as JSON.
    /// The transport adapter merges these without allowing them to override
    /// RuntimeCore-owned model, messages, token limit, temperature, or stream.
    pub extra_json: String,
    pub max_new_tokens: u32,
    pub temperature: f32,
}

impl GenerationRequest {
    pub fn validate(&self) -> Result<(), BackendError> {
        self.validate_options()?;
        if self.messages.is_empty() && self.prompt.is_empty() {
            return Err(BackendError::new(
                "prompt or structured messages must not be empty",
            ));
        }
        for message in &self.messages {
            message.validate()?;
        }
        Ok(())
    }

    pub fn validate_with_context(&self) -> Result<(), BackendError> {
        self.validate_options()
    }

    fn validate_options(&self) -> Result<(), BackendError> {
        if self.request_id.trim().is_empty() {
            return Err(BackendError::new("request_id must not be empty"));
        }
        if self.max_new_tokens == 0 {
            return Err(BackendError::new(
                "max_new_tokens must be greater than zero",
            ));
        }
        if !self.temperature.is_finite() || self.temperature < 0.0 {
            return Err(BackendError::new(
                "temperature must be finite and non-negative",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GenerationEvent {
    /// Plain text token for native/token-oriented backends.
    Token(String),
    /// Original OpenAI-compatible SSE data payload, preserved losslessly for
    /// callers that need tool calls, finish reasons, usage, or multimodal deltas.
    OpenAiChunk(String),
    Finished,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExecutionStats {
    pub prompt_tokens: u64,
    pub generated_tokens: u64,
    pub time_to_first_token: Option<Duration>,
    pub prefill_duration: Duration,
    pub decode_duration: Duration,
    pub total_duration: Duration,
}

/// Physical KV state observed from an inference backend.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendKvSequenceSnapshot {
    pub sequence_id: u64,
    pub active: bool,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub generated_tokens: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendKvCacheSnapshot {
    pub capacity_bytes: u64,
    pub occupied_bytes_estimate: u64,
    pub occupied_cells: u64,
    pub total_cells: u64,
    pub active_sequences: Option<u64>,
    pub resident_sequences: Option<u64>,
    pub sequences: Vec<BackendKvSequenceSnapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendError {
    message: String,
}

impl BackendError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for BackendError {}

#[derive(Clone, Debug, Default)]
pub struct CancellationFlag {
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}
impl CancellationFlag {
    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    /// Waits without periodic timer wakeups. The notification future is
    /// registered before checking the flag to avoid a lost cancellation race.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

pub trait TokenSink: Send {
    fn push(&mut self, event: GenerationEvent) -> Result<(), BackendError>;
}

/// Routes token events to the request that owns them inside a backend batch.
pub trait BatchTokenSink: Send + Sync {
    fn push(&self, request_id: &str, event: GenerationEvent) -> Result<(), BackendError>;
}

/// One independently cancellable request admitted to a backend batch.
pub struct BatchGenerationRequest {
    pub model_id: String,
    pub request: GenerationRequest,
    pub cancellation: CancellationFlag,
    pub phase: crate::batching::WorkPhase,
    pub token_budget: usize,
    pub context: Option<RequestContext>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BatchGenerationResult {
    pub request_id: String,
    pub result: Result<ExecutionStats, BackendError>,
}

struct BatchSinkBridge<'a> {
    request_id: &'a str,
    sink: &'a dyn BatchTokenSink,
}
impl TokenSink for BatchSinkBridge<'_> {
    fn push(&mut self, event: GenerationEvent) -> Result<(), BackendError> {
        self.sink.push(self.request_id, event)
    }
}

/// Object-safe execution boundary for llama.cpp and future engines.
/// Adapters must report observed metrics, honor cancellation between safe steps,
/// and expose only capabilities they actually implement.
pub trait InferenceBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn capabilities(&self) -> BackendCapabilities;
    /// Returns the capabilities of the backend selected for a model. Routers override this.
    fn capabilities_for_model(&self, _model_id: &str) -> BackendCapabilities {
        self.capabilities()
    }
    /// Returns the kind of the backend selected for a model. Routers override this.
    fn kind_for_model(&self, _model_id: &str) -> BackendKind {
        self.kind()
    }
    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()>;
    /// Must be idempotent: success means the backend confirms the model is absent,
    /// including when a previous load/unload operation left residency uncertain.
    fn unload<'a>(&'a self, model_id: &'a str) -> BackendFuture<'a, ()>;
    /// Registers a model that an external lifecycle owner has already loaded.
    /// Implementations should verify residency before returning success.
    fn adopt_loaded_model<'a>(&'a self, _model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn generate<'a>(
        &'a self,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats>;

    /// Model-aware execution boundary. Multi-model backends should override this
    /// method; the default preserves compatibility with single-model adapters.
    fn generate_for_model<'a>(
        &'a self,
        _model_id: &'a str,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        self.generate(request, cancellation, sink)
    }

    /// Context-backed, model-aware execution. Keeps model routing explicit when
    /// several models share one RuntimeCore.
    fn generate_with_context_for_model<'a>(
        &'a self,
        model_id: &'a str,
        mut request: GenerationRequest,
        context: RequestContext,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            request.prompt = context.to_prompt_string().map_err(|error| {
                BackendError::new(format!("failed to materialize request context: {error}"))
            })?;
            let result = self
                .generate_for_model(model_id, request, cancellation, sink)
                .await;
            drop(context);
            result
        })
    }

    /// Returns the backend-owned allocator for a model when it can expose
    /// externally addressable KV backing storage. HTTP servers that exclusively
    /// own their internal KV tensors should return None and use physical telemetry
    /// plus backend sequence eviction instead.
    fn kv_backing_allocator(&self, _model_id: &str) -> Option<Arc<dyn KvBackingAllocator>> {
        None
    }

    /// Executes a dynamically assembled group of independent requests.
    /// Backends with native batching should override this method. The compatibility
    /// fallback deliberately executes requests serially: it must not assume that an
    /// arbitrary single-request adapter is re-entrant or safe for concurrent access.
    fn generate_batch<'a>(
        &'a self,
        requests: Vec<BatchGenerationRequest>,
        sink: &'a dyn BatchTokenSink,
    ) -> BackendFuture<'a, Vec<BatchGenerationResult>> {
        Box::pin(async move {
            let mut results = Vec::with_capacity(requests.len());
            for item in requests {
                let request_id = item.request.request_id.clone();
                let mut bridge = BatchSinkBridge {
                    request_id: &request_id,
                    sink,
                };
                let result = match item.context {
                    Some(context) => {
                        self.generate_with_context_for_model(
                            &item.model_id,
                            item.request,
                            context,
                            item.cancellation,
                            &mut bridge,
                        )
                        .await
                    }
                    None => {
                        self.generate_for_model(
                            &item.model_id,
                            item.request,
                            item.cancellation,
                            &mut bridge,
                        )
                        .await
                    }
                };
                results.push(BatchGenerationResult { request_id, result });
            }
            Ok(results)
        })
    }

    /// Returns physical KV allocator state when the backend exposes it.
    fn kv_cache_snapshot<'a>(
        &'a self,
        _model_id: &'a str,
    ) -> BackendFuture<'a, Option<BackendKvCacheSnapshot>> {
        Box::pin(async { Ok(None) })
    }

    /// Evicts a backend-owned KV sequence only when the backend confirms it is idle.
    fn evict_idle_kv_sequence<'a>(
        &'a self,
        _model_id: &'a str,
        _sequence_id: u64,
    ) -> BackendFuture<'a, u64> {
        Box::pin(async {
            Err(BackendError::new(
                "backend does not support explicit KV sequence eviction",
            ))
        })
    }

    /// Context-backed extension point. Existing adapters use the compatibility
    /// String path; native adapters can override and consume the bounded context.
    fn generate_with_context<'a>(
        &'a self,
        mut request: GenerationRequest,
        context: RequestContext,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            request.prompt = context.to_prompt_string().map_err(|error| {
                BackendError::new(format!("failed to materialize request context: {error}"))
            })?;
            // Keep the WorkingSet reservation alive until backend execution returns.
            let result = self.generate(request, cancellation, sink).await;
            drop(context);
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_waiter_observes_notification_without_timer_polling() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let flag = CancellationFlag::default();
        let waiter = flag.clone();
        let mut waiting = Box::pin(waiter.cancelled());
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(waiting.as_mut().poll(&mut context), Poll::Pending));
        flag.cancel();
        assert!(matches!(
            waiting.as_mut().poll(&mut context),
            Poll::Ready(())
        ));
    }

    #[test]
    fn cancellation_is_shared_between_clones() {
        let flag = CancellationFlag::default();
        let worker = flag.clone();
        assert!(!worker.is_cancelled());
        flag.cancel();
        assert!(worker.is_cancelled());
    }
    #[test]
    fn model_spec_rejects_missing_identity_or_context() {
        assert!(ModelSpec {
            model_id: " ".into(),
            model_path: "model.gguf".into(),
            context_tokens: 10
        }
        .validate()
        .is_err());
        assert!(ModelSpec {
            model_id: "m".into(),
            model_path: "model.gguf".into(),
            context_tokens: 0
        }
        .validate()
        .is_err());
    }
    #[test]
    fn structured_chat_messages_preserve_roles_and_validate_content() {
        let request = GenerationRequest {
            request_id: "chat-1".into(),
            prompt: String::new(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: "Be concise".into(),
                    raw_json: String::new(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: "Explain ownership".into(),
                    raw_json: String::new(),
                },
            ],
            extra_json: "{}".into(),
            max_new_tokens: 128,
            temperature: 0.2,
        };
        assert!(request.validate().is_ok());
        assert_eq!(request.messages[0].role, "system");
        assert_eq!(request.messages[1].content, "Explain ownership");
    }

    #[test]
    fn structured_chat_preserves_tool_call_message_payloads() {
        let assistant_tool_call = ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            raw_json: r#"{"role":"assistant","tool_calls":[{"id":"call-1","type":"function","function":{"name":"navigate","arguments":"{}"}}]}"#.into(),
        };
        assert!(assistant_tool_call.validate().is_ok());
        assert!(assistant_tool_call.raw_json.contains("tool_calls"));
    }

    #[test]
    fn structured_chat_rejects_unsupported_roles_and_empty_content() {
        let invalid_role = ChatMessage {
            role: "root".into(),
            content: "hello".into(),
            raw_json: String::new(),
        };
        assert!(invalid_role.validate().is_err());
        let empty_content = ChatMessage {
            role: "user".into(),
            content: "  ".into(),
            raw_json: String::new(),
        };
        assert!(empty_content.validate().is_err());
    }

    #[test]
    fn generation_rejects_non_finite_sampling_values() {
        let request = GenerationRequest {
            request_id: "r".into(),
            prompt: "hi".into(),
            messages: Vec::new(),
            extra_json: "{}".into(),
            max_new_tokens: 1,
            temperature: f32::NAN,
        };
        assert!(request.validate().is_err());
    }
}
