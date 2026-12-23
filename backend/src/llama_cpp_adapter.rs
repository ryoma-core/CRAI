use crazy_ai_runtime_core::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, BackendKvCacheSnapshot,
    BackendKvSequenceSnapshot, BatchGenerationRequest, BatchGenerationResult, BatchTokenSink,
    CancellationFlag, ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend,
    ModelSpec, TokenSink,
};
use futures_util::{future::join_all, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Mutex, RwLock},
    time::{Duration, Instant},
};

const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
const MAX_TRACKED_SLOT_OWNERS: usize = 4096;
// The /props and /slots probes run concurrently, bounding telemetry-only latency.
const KV_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Eq, PartialEq)]
struct SlotOwner {
    model_id: String,
    slot_id: u64,
}

#[derive(Default)]
struct SlotOwnershipState {
    by_request: HashMap<String, SlotOwner>,
    order: VecDeque<String>,
}

/// Observed KV allocator state exported by the CRAI-instrumented llama.cpp server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LlamaCppKvTelemetry {
    pub capacity_bytes: u64,
    pub occupied_bytes_estimate: u64,
    pub occupied_cells: u64,
    pub total_cells: u64,
    pub type_k: Option<String>,
    pub type_v: Option<String>,
}

/// A llama-server slot is the backend's actual KV sequence owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LlamaCppSlotTelemetry {
    pub id: u64,
    pub context_tokens: u64,
    pub is_processing: bool,
    pub prompt_tokens: u64,
    pub processed_prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub generated_tokens: u64,
    pub task_id: Option<u64>,
}

fn parse_native_slots(body: &Value) -> Result<Vec<LlamaCppSlotTelemetry>, BackendError> {
    let slots = body
        .as_array()
        .ok_or_else(|| BackendError::new("llama.cpp /slots response must be a JSON array"))?;
    slots
        .iter()
        .map(|slot| {
            let required = |field: &str| {
                slot.get(field).and_then(Value::as_u64).ok_or_else(|| {
                    BackendError::new(format!(
                        "llama.cpp /slots entry is missing or has invalid '{field}'"
                    ))
                })
            };
            let is_processing = slot
                .get("is_processing")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    BackendError::new("llama.cpp /slots entry has invalid 'is_processing'")
                })?;
            let next = slot
                .get("next_token")
                .and_then(Value::as_array)
                .and_then(|items| items.first());
            Ok(LlamaCppSlotTelemetry {
                id: required("id")?,
                context_tokens: required("n_ctx")?,
                is_processing,
                prompt_tokens: slot
                    .get("n_prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                processed_prompt_tokens: slot
                    .get("n_prompt_tokens_processed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cached_prompt_tokens: slot
                    .get("n_prompt_tokens_cache")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                generated_tokens: next
                    .and_then(|item| item.get("n_decoded"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                task_id: slot.get("id_task").and_then(Value::as_u64),
            })
        })
        .collect()
}

fn parse_native_kv_telemetry(body: &Value) -> Result<Option<LlamaCppKvTelemetry>, BackendError> {
    let Some(kv) = body
        .pointer("/crai_native_telemetry/kv")
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    let required = |field: &str| {
        kv.get(field).and_then(Value::as_u64).ok_or_else(|| {
            BackendError::new(format!(
                "llama.cpp native KV telemetry is missing or invalid '{field}'"
            ))
        })
    };
    let telemetry = LlamaCppKvTelemetry {
        capacity_bytes: required("capacity_bytes")?,
        occupied_bytes_estimate: required("occupied_bytes_estimate")?,
        occupied_cells: required("occupied_cells")?,
        total_cells: required("total_cells")?,
        type_k: kv.get("type_k").and_then(Value::as_str).map(str::to_owned),
        type_v: kv.get("type_v").and_then(Value::as_str).map(str::to_owned),
    };
    if telemetry.occupied_bytes_estimate > telemetry.capacity_bytes
        || telemetry.occupied_cells > telemetry.total_cells
    {
        return Err(BackendError::new(
            "llama.cpp native KV telemetry exceeds reported capacity",
        ));
    }
    Ok(Some(telemetry))
}

/// OpenAI-compatible HTTP adapter for a llama.cpp server/router.
///
/// This adapter reports only capabilities implemented by the HTTP transport.
/// Streaming cancellation drops the upstream response body. Physical KV telemetry is available
/// when the server is built with the CRAI patch series; otherwise the endpoint returns None.
pub struct LlamaCppHttpAdapter {
    client: Client,
    base_url: String,
    model_endpoints: RwLock<HashMap<String, String>>,
    loaded_models: RwLock<HashSet<String>>,
    kv_telemetry_models: RwLock<HashSet<String>>,
    slot_owners: Mutex<SlotOwnershipState>,
}

impl LlamaCppHttpAdapter {
    pub fn new(client: Client, base_url: impl Into<String>) -> Result<Self, BackendError> {
        let base_url = base_url.into();
        let base_url = base_url.trim().trim_end_matches('/').to_owned();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(BackendError::new(
                "llama.cpp base_url must use http:// or https://",
            ));
        }
        Ok(Self {
            client,
            base_url,
            model_endpoints: RwLock::new(HashMap::new()),
            loaded_models: RwLock::new(HashSet::new()),
            kv_telemetry_models: RwLock::new(HashSet::new()),
            slot_owners: Mutex::new(SlotOwnershipState::default()),
        })
    }

    fn endpoint_for_model(&self, model_id: &str, path: &str) -> Result<String, BackendError> {
        let routes = self
            .model_endpoints
            .read()
            .map_err(|_| BackendError::new("model endpoint state lock poisoned"))?;
        let base_url = routes.get(model_id).unwrap_or(&self.base_url);
        Ok(format!("{}{path}", base_url))
    }

    /// Bind a model identity to the endpoint selected by RuntimeManager.
    /// RuntimeManager's lease must be held for the full request lifetime so a
    /// failover transition cannot retarget an in-flight model execution.
    pub fn bind_model_endpoint(
        &self,
        model_id: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<(), BackendError> {
        let model_id = model_id.into();
        let base_url = base_url.into().trim().trim_end_matches('/').to_owned();
        if model_id.trim().is_empty() {
            return Err(BackendError::new("model_id must not be empty"));
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(BackendError::new(
                "model endpoint must use http:// or https://",
            ));
        }
        self.model_endpoints
            .write()
            .map_err(|_| BackendError::new("model endpoint state lock poisoned"))?
            .insert(model_id, base_url);
        Ok(())
    }

    fn record_slot_owner(
        &self,
        model_id: &str,
        request_id: &str,
        slot_id: u64,
    ) -> Result<(), BackendError> {
        let mut owners = self
            .slot_owners
            .lock()
            .map_err(|_| BackendError::new("KV slot ownership lock poisoned"))?;
        if owners.by_request.contains_key(request_id) {
            owners.order.retain(|existing| existing != request_id);
        }
        owners.by_request.insert(
            request_id.to_owned(),
            SlotOwner {
                model_id: model_id.to_owned(),
                slot_id,
            },
        );
        owners.order.push_back(request_id.to_owned());
        while owners.by_request.len() > MAX_TRACKED_SLOT_OWNERS {
            if let Some(expired) = owners.order.pop_front() {
                owners.by_request.remove(&expired);
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Returns the llama.cpp slot currently associated with a completed or in-flight request.
    pub fn slot_for_request(&self, request_id: &str) -> Result<Option<u64>, BackendError> {
        let owners = self
            .slot_owners
            .lock()
            .map_err(|_| BackendError::new("KV slot ownership lock poisoned"))?;
        Ok(owners.by_request.get(request_id).map(|owner| owner.slot_id))
    }

    pub fn slot_owner_for_request(
        &self,
        request_id: &str,
    ) -> Result<Option<(String, u64)>, BackendError> {
        let owners = self
            .slot_owners
            .lock()
            .map_err(|_| BackendError::new("KV slot ownership lock poisoned"))?;
        Ok(owners
            .by_request
            .get(request_id)
            .map(|owner| (owner.model_id.clone(), owner.slot_id)))
    }

    fn forget_slot_owners_for_model(&self, model_id: &str) -> Result<(), BackendError> {
        let mut owners = self
            .slot_owners
            .lock()
            .map_err(|_| BackendError::new("KV slot ownership lock poisoned"))?;
        owners
            .by_request
            .retain(|_, owner| owner.model_id != model_id);
        let retained_requests = owners.by_request.keys().cloned().collect::<HashSet<_>>();
        owners
            .order
            .retain(|request_id| retained_requests.contains(request_id));
        Ok(())
    }

    fn forget_slot_owners_for_slot(
        &self,
        model_id: &str,
        slot_id: u64,
    ) -> Result<(), BackendError> {
        let mut owners = self
            .slot_owners
            .lock()
            .map_err(|_| BackendError::new("KV slot ownership lock poisoned"))?;
        owners
            .by_request
            .retain(|_, owner| owner.model_id != model_id || owner.slot_id != slot_id);
        let retained_requests = owners.by_request.keys().cloned().collect::<HashSet<_>>();
        owners
            .order
            .retain(|request_id| retained_requests.contains(request_id));
        Ok(())
    }

    /// Lists llama-server slots, which own the actual llama.cpp KV sequences.
    /// The endpoint must be enabled with the server's --slots option.
    pub async fn native_slots(
        &self,
        model_id: &str,
    ) -> Result<Option<Vec<LlamaCppSlotTelemetry>>, BackendError> {
        let response = self
            .client
            .get(self.endpoint_for_model(model_id, "/slots")?)
            .timeout(KV_TELEMETRY_TIMEOUT)
            .send()
            .await
            .map_err(|error| {
                BackendError::new(format!("llama.cpp /slots request failed: {error}"))
            })?;
        if matches!(response.status().as_u16(), 404 | 405 | 501) {
            return Ok(None);
        }
        let response = Self::ensure_success(response, "slot status").await?;
        let body: Value = response.json().await.map_err(|error| {
            BackendError::new(format!("invalid llama.cpp /slots response: {error}"))
        })?;
        parse_native_slots(&body).map(Some)
    }

    /// Erases an idle llama-server slot and releases the KV sequence it owns.
    /// The CRAI llama.cpp patch permits this action without enabling slot save/restore.
    pub async fn evict_idle_slot(&self, model_id: &str, slot_id: u64) -> Result<u64, BackendError> {
        let slots = self
            .native_slots(model_id)
            .await?
            .ok_or_else(|| BackendError::new("llama.cpp slots endpoint is not enabled"))?;
        let slot = slots
            .iter()
            .find(|slot| slot.id == slot_id)
            .ok_or_else(|| BackendError::new(format!("llama.cpp slot {slot_id} does not exist")))?;
        if slot.is_processing {
            return Err(BackendError::new(format!(
                "cannot evict active llama.cpp KV slot {slot_id}"
            )));
        }

        let endpoint =
            self.endpoint_for_model(model_id, &format!("/slots?id_slot={slot_id}&action=erase"))?;
        let response = self
            .client
            .post(endpoint)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| {
                BackendError::new(format!("llama.cpp KV slot eviction failed: {error}"))
            })?;
        let response = Self::ensure_success(response, "KV slot eviction").await?;
        let body: Value = response.json().await.map_err(|error| {
            BackendError::new(format!("invalid llama.cpp KV eviction response: {error}"))
        })?;
        let erased = body
            .get("n_erased")
            .and_then(Value::as_u64)
            .ok_or_else(|| BackendError::new("llama.cpp KV eviction response omitted n_erased"))?;
        self.forget_slot_owners_for_slot(model_id, slot_id)?;
        Ok(erased)
    }

    /// Reads physical KV allocator observations from the CRAI-instrumented llama.cpp /props.
    /// Returns None when the server was built without the CRAI telemetry patch or has no
    /// active context. Values are backend observations, not RuntimeCore estimates.
    pub async fn native_kv_telemetry(
        &self,
        model_id: &str,
    ) -> Result<Option<LlamaCppKvTelemetry>, BackendError> {
        let response = self
            .client
            .get(self.endpoint_for_model(model_id, "/props")?)
            .timeout(KV_TELEMETRY_TIMEOUT)
            .send()
            .await
            .map_err(|error| {
                BackendError::new(format!("llama.cpp /props request failed: {error}"))
            })?;
        if matches!(response.status().as_u16(), 404 | 405 | 501) {
            return Ok(None);
        }
        let response = Self::ensure_success(response, "properties").await?;
        let body: Value = response.json().await.map_err(|error| {
            BackendError::new(format!("invalid llama.cpp /props response: {error}"))
        })?;
        parse_native_kv_telemetry(&body)
    }

    async fn wait_for_model_state(&self, model_id: &str, loaded: bool) -> Result<(), BackendError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        loop {
            let response = self
                .client
                .get(self.endpoint_for_model(model_id, "/models")?)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|error| {
                    BackendError::new(format!("llama.cpp model status request failed: {error}"))
                })?;
            let response = Self::ensure_success(response, "model status").await?;
            let body: Value = response.json().await.map_err(|error| {
                BackendError::new(format!("invalid llama.cpp /models response: {error}"))
            })?;
            let entry = body
                .get("data")
                .and_then(Value::as_array)
                .and_then(|models| {
                    models
                        .iter()
                        .find(|item| item.get("id").and_then(Value::as_str) == Some(model_id))
                })
                .ok_or_else(|| {
                    BackendError::new(format!(
                        "model '{model_id}' was not discovered by llama.cpp /models"
                    ))
                })?;
            let status = entry
                .get("status")
                .ok_or_else(|| BackendError::new(format!("model '{model_id}' has no status")))?;
            if status.get("failed").and_then(Value::as_bool) == Some(true) {
                return Err(BackendError::new(format!(
                    "llama.cpp model '{model_id}' entered failed state"
                )));
            }
            let value = status.get("value").and_then(Value::as_str).ok_or_else(|| {
                BackendError::new(format!("model '{model_id}' status has no value"))
            })?;
            if loaded && value == "loaded" {
                return Ok(());
            }
            if !loaded && matches!(value, "unloaded" | "sleeping") {
                return Ok(());
            }
            if matches!(value, "failed" | "incomplete") {
                return Err(BackendError::new(format!(
                    "llama.cpp model '{model_id}' entered terminal state '{value}'"
                )));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::new(format!(
                    "timed out waiting for model '{model_id}' residency transition"
                )));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn ensure_success(
        response: reqwest::Response,
        operation: &str,
    ) -> Result<reqwest::Response, BackendError> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Err(BackendError::new(format!(
            "llama.cpp {operation} returned HTTP {status}: {}",
            body.chars().take(800).collect::<String>()
        )))
    }
}

struct LlamaBatchSinkBridge<'a> {
    request_id: &'a str,
    sink: &'a dyn BatchTokenSink,
}
impl TokenSink for LlamaBatchSinkBridge<'_> {
    fn push(&mut self, event: GenerationEvent) -> Result<(), BackendError> {
        self.sink.push(self.request_id, event)
    }
}

impl InferenceBackend for LlamaCppHttpAdapter {
    fn kind(&self) -> BackendKind {
        BackendKind::LlamaCpp
    }

    fn capabilities(&self) -> BackendCapabilities {
        let kv_cache_telemetry = self
            .kv_telemetry_models
            .read()
            .map(|models| !models.is_empty())
            .unwrap_or(false);
        BackendCapabilities {
            streaming: true,
            cancellation: true,
            continuous_batching: true,
            prefix_cache: true,
            kv_cache_telemetry,
            ..Default::default()
        }
    }

    fn adopt_loaded_model<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            model.validate()?;
            self.wait_for_model_state(&model.model_id, true).await?;
            self.loaded_models
                .write()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .insert(model.model_id.clone());
            if matches!(self.native_kv_telemetry(&model.model_id).await, Ok(Some(_))) {
                self.kv_telemetry_models
                    .write()
                    .map_err(|_| BackendError::new("KV telemetry model state lock poisoned"))?
                    .insert(model.model_id.clone());
            }
            Ok(())
        })
    }

    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            model.validate()?;
            let response = self
                .client
                .post(self.endpoint_for_model(&model.model_id, "/models/load")?)
                .json(&json!({ "model": model.model_id }))
                .timeout(Duration::from_secs(180))
                .send()
                .await
                .map_err(|error| {
                    BackendError::new(format!("llama.cpp model load failed: {error}"))
                })?;
            Self::ensure_success(response, "model load").await?;
            self.wait_for_model_state(&model.model_id, true).await?;
            self.loaded_models
                .write()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .insert(model.model_id.clone());
            if matches!(self.native_kv_telemetry(&model.model_id).await, Ok(Some(_))) {
                self.kv_telemetry_models
                    .write()
                    .map_err(|_| BackendError::new("KV telemetry model state lock poisoned"))?
                    .insert(model.model_id.clone());
            }
            Ok(())
        })
    }

    fn unload<'a>(&'a self, model_id: &'a str) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            if model_id.trim().is_empty() {
                return Err(BackendError::new("model_id must not be empty"));
            }
            let response = self
                .client
                .post(self.endpoint_for_model(model_id, "/models/unload")?)
                .json(&json!({ "model": model_id }))
                .timeout(Duration::from_secs(180))
                .send()
                .await
                .map_err(|error| {
                    BackendError::new(format!("llama.cpp model unload failed: {error}"))
                })?;
            Self::ensure_success(response, "model unload").await?;
            self.wait_for_model_state(model_id, false).await?;
            self.loaded_models
                .write()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .remove(model_id);
            self.forget_slot_owners_for_model(model_id)?;
            self.kv_telemetry_models
                .write()
                .map_err(|_| BackendError::new("KV telemetry model state lock poisoned"))?
                .remove(model_id);
            Ok(())
        })
    }

    fn generate<'a>(
        &'a self,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            let model_id = {
                let loaded = self
                    .loaded_models
                    .read()
                    .map_err(|_| BackendError::new("loaded model state lock poisoned"))?;
                if loaded.len() != 1 {
                    return Err(BackendError::new(
                        "model identity is required when zero or multiple models are loaded",
                    ));
                }
                loaded.iter().next().cloned().expect("one loaded model")
            };
            self.generate_for_model(&model_id, request, cancellation, sink)
                .await
        })
    }

    fn generate_for_model<'a>(
        &'a self,
        model_id: &'a str,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            request.validate()?;
            if cancellation.is_cancelled() {
                return Err(BackendError::new("generation cancelled before dispatch"));
            }
            let is_loaded = self
                .loaded_models
                .read()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .contains(model_id);
            if !is_loaded {
                return Err(BackendError::new(format!(
                    "model '{model_id}' is not loaded in the llama.cpp adapter"
                )));
            }
            let request_id = request.request_id.clone();
            let started = Instant::now();
            let mut payload: Value =
                serde_json::from_str(&request.extra_json).map_err(|error| {
                    BackendError::new(format!("invalid generation options JSON: {error}"))
                })?;
            if !payload.is_object() {
                return Err(BackendError::new(
                    "generation options must be a JSON object",
                ));
            }
            payload["model"] = json!(model_id);
            payload["messages"] = if request.messages.is_empty() {
                json!([{ "role": "user", "content": request.prompt }])
            } else {
                json!(request
                    .messages
                    .iter()
                    .map(|message| {
                        if message.raw_json.trim().is_empty() {
                            json!({ "role": message.role, "content": message.content })
                        } else {
                            serde_json::from_str::<Value>(&message.raw_json).unwrap_or_else(
                                |_| json!({ "role": message.role, "content": message.content }),
                            )
                        }
                    })
                    .collect::<Vec<_>>())
            };
            payload["max_tokens"] = json!(request.max_new_tokens);
            payload["temperature"] = json!(request.temperature);
            payload["stream"] = json!(true);
            // Request the final usage event so RuntimeCore can calculate actual
            // generated-token throughput instead of inferring token counts from text chunks.
            payload["stream_options"] = json!({ "include_usage": true });
            // llama.cpp owns the physical KV cells and reuses matching prompt prefixes.
            payload["cache_prompt"] = json!(true);
            let response = self
                .client
                .post(self.endpoint_for_model(model_id, "/v1/chat/completions")?)
                .json(&payload)
                .timeout(Duration::from_secs(300))
                .send()
                .await
                .map_err(|error| {
                    BackendError::new(format!("llama.cpp generation failed: {error}"))
                })?;
            let response = Self::ensure_success(response, "chat completion").await?;
            let mut stream = response.bytes_stream();
            let mut pending = Vec::<u8>::new();
            let mut first_token_at: Option<Instant> = None;
            let mut prompt_tokens = 0_u64;
            let mut generated_tokens = 0_u64;
            let mut saw_done = false;

            loop {
                let next_chunk = tokio::select! {
                    chunk = stream.next() => chunk,
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {
                        if cancellation.is_cancelled() {
                            return Err(BackendError::new("generation cancelled; upstream response stream dropped"));
                        }
                        continue;
                    }
                };
                let Some(chunk) = next_chunk else {
                    break;
                };
                let chunk = chunk.map_err(|error| {
                    BackendError::new(format!("llama.cpp response stream failed: {error}"))
                })?;
                pending.extend_from_slice(&chunk);
                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let mut line = pending.drain(..=newline).collect::<Vec<_>>();
                    if line.last() == Some(&b'\n') {
                        line.pop();
                    }
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    let line = String::from_utf8_lossy(&line);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data.is_empty() {
                        continue;
                    }
                    if data == "[DONE]" {
                        saw_done = true;
                        break;
                    }
                    let event: Value = serde_json::from_str(data).map_err(|error| {
                        BackendError::new(format!("invalid llama.cpp SSE event: {error}"))
                    })?;
                    if let Some(slot_id) = event.get("id_slot").and_then(Value::as_u64) {
                        self.record_slot_owner(model_id, &request_id, slot_id)?;
                    }
                    if let Some(message) = event.get("error") {
                        return Err(BackendError::new(format!(
                            "llama.cpp stream error: {message}"
                        )));
                    }
                    if let Some(content) = event
                        .pointer("/choices/0/delta/content")
                        .and_then(Value::as_str)
                    {
                        if !content.is_empty() {
                            first_token_at.get_or_insert_with(Instant::now);
                            sink.push(GenerationEvent::Token(content.to_owned()))?;
                        }
                    }
                    if let Some(usage) = event.get("usage") {
                        prompt_tokens = usage
                            .get("prompt_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(prompt_tokens);
                        generated_tokens = usage
                            .get("completion_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(generated_tokens);
                    }
                }
                if saw_done {
                    break;
                }
                if pending.len() > MAX_SSE_LINE_BYTES {
                    return Err(BackendError::new(
                        "llama.cpp SSE event exceeded the 1 MiB line limit",
                    ));
                }
                if cancellation.is_cancelled() {
                    return Err(BackendError::new(
                        "generation cancelled; upstream response stream dropped",
                    ));
                }
            }
            if !saw_done {
                return Err(BackendError::new(
                    "llama.cpp response stream ended without [DONE]",
                ));
            }
            sink.push(GenerationEvent::Finished)?;
            let first_token_duration = first_token_at.map(|at| at.duration_since(started));
            let decode_duration = first_token_at.map(|at| at.elapsed()).unwrap_or_default();
            Ok(ExecutionStats {
                prompt_tokens,
                generated_tokens,
                time_to_first_token: first_token_duration,
                prefill_duration: first_token_duration.unwrap_or_default(),
                decode_duration,
                total_duration: started.elapsed(),
            })
        })
    }
    /// Dispatches requests concurrently. llama-server owns iteration-level
    /// prefill/decode scheduling and dynamically assembles the physical token batch.
    /// Each request retains its own cancellation flag and event route.
    fn generate_batch<'a>(
        &'a self,
        requests: Vec<BatchGenerationRequest>,
        sink: &'a dyn BatchTokenSink,
    ) -> BackendFuture<'a, Vec<BatchGenerationResult>> {
        Box::pin(async move {
            let futures = requests.into_iter().map(|item| async move {
                let request_id = item.request.request_id.clone();
                let mut bridge = LlamaBatchSinkBridge {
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
                BatchGenerationResult { request_id, result }
            });
            Ok(join_all(futures).await)
        })
    }

    /// Collects allocator occupancy and backend sequence ownership concurrently.
    fn kv_cache_snapshot<'a>(
        &'a self,
        model_id: &'a str,
    ) -> BackendFuture<'a, Option<BackendKvCacheSnapshot>> {
        Box::pin(async move {
            // /props synchronizes allocator state while /slots reports sequence
            // ownership. Query them concurrently to bound post-generation overhead.
            let (kv_result, slots_result) = tokio::join!(
                self.native_kv_telemetry(model_id),
                self.native_slots(model_id),
            );
            let Some(kv) = kv_result? else {
                return Ok(None);
            };
            let slots = slots_result?;
            let (active_sequences, resident_sequences, sequences) = match slots {
                Some(slots) => {
                    let active = slots.iter().filter(|slot| slot.is_processing).count() as u64;
                    let resident =
                        slots.iter().filter(|slot| slot.prompt_tokens > 0).count() as u64;
                    let sequences = slots
                        .into_iter()
                        .map(|slot| BackendKvSequenceSnapshot {
                            sequence_id: slot.id,
                            active: slot.is_processing,
                            prompt_tokens: slot.prompt_tokens,
                            cached_prompt_tokens: slot.cached_prompt_tokens,
                            generated_tokens: slot.generated_tokens,
                        })
                        .collect();
                    (Some(active), Some(resident), sequences)
                }
                None => (None, None, Vec::new()),
            };
            Ok(Some(BackendKvCacheSnapshot {
                capacity_bytes: kv.capacity_bytes,
                occupied_bytes_estimate: kv.occupied_bytes_estimate,
                occupied_cells: kv.occupied_cells,
                total_cells: kv.total_cells,
                active_sequences,
                resident_sequences,
                sequences,
            }))
        })
    }

    fn evict_idle_kv_sequence<'a>(
        &'a self,
        model_id: &'a str,
        sequence_id: u64,
    ) -> BackendFuture<'a, u64> {
        Box::pin(async move { self.evict_idle_slot(model_id, sequence_id).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batch_dispatch_runs_concurrently_and_keeps_cancellation_request_scoped() {
        use axum::{http::header, routing::post, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let received = Arc::new(AtomicUsize::new(0));
        let received_handler = Arc::clone(&received);
        let active = Arc::new(AtomicUsize::new(0));
        let active_handler = Arc::clone(&active);
        let max_active = Arc::new(AtomicUsize::new(0));
        let max_active_handler = Arc::clone(&max_active);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let received = Arc::clone(&received_handler);
                let active = Arc::clone(&active_handler);
                let max_active = Arc::clone(&max_active_handler);
                async move {
                    received.fetch_add(1, Ordering::SeqCst);
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"id_slot\":1,\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let adapter = LlamaCppHttpAdapter::new(Client::new(), format!("http://{address}"))
            .expect("valid test endpoint");
        adapter
            .loaded_models
            .write()
            .unwrap()
            .insert("test-model".into());

        #[derive(Default)]
        struct Sink(Mutex<Vec<(String, GenerationEvent)>>);
        impl BatchTokenSink for Sink {
            fn push(&self, request_id: &str, event: GenerationEvent) -> Result<(), BackendError> {
                self.0
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push((request_id.to_owned(), event));
                Ok(())
            }
        }
        let cancelled = CancellationFlag::default();
        cancelled.cancel();
        let requests = ["cancelled", "active-a", "active-b"]
            .into_iter()
            .map(|id| BatchGenerationRequest {
                model_id: "test-model".into(),
                request: GenerationRequest {
                    request_id: id.into(),
                    prompt: "hello".into(),
                    messages: Vec::new(),
                    extra_json: "{}".into(),
                    max_new_tokens: 4,
                    temperature: 0.0,
                },
                cancellation: if id == "cancelled" {
                    cancelled.clone()
                } else {
                    CancellationFlag::default()
                },
                phase: crazy_ai_runtime_core::batching::WorkPhase::Prefill,
                token_budget: 2,
                context: None,
            })
            .collect();
        let sink = Sink::default();
        let results = adapter.generate_batch(requests, &sink).await.unwrap();
        assert_eq!(results.len(), 3);
        assert!(results
            .iter()
            .find(|item| item.request_id == "cancelled")
            .unwrap()
            .result
            .is_err());
        assert!(results
            .iter()
            .filter(|item| item.request_id.starts_with("active-"))
            .all(|item| item.result.is_ok()));
        assert!(results
            .iter()
            .filter(|item| item.request_id.starts_with("active-"))
            .all(|item| {
                let stats = item.result.as_ref().unwrap();
                stats.prompt_tokens == 10 && stats.generated_tokens == 3
            }));
        assert_eq!(received.load(Ordering::SeqCst), 2);
        assert!(max_active.load(Ordering::SeqCst) >= 2);
        let events = sink.0.lock().unwrap_or_else(|poison| poison.into_inner());
        assert!(events.iter().all(|(id, _)| id.starts_with("active-")));
        assert!(events
            .iter()
            .any(|(_, event)| *event == GenerationEvent::Finished));
        server.abort();
    }

    #[tokio::test]
    async fn adapter_reads_native_kv_and_evicts_only_idle_backend_slots() {
        use axum::{
            http::header,
            routing::{get, post},
            Json, Router,
        };

        let app = Router::new()
            .route(
                "/models",
                get(|| async {
                    Json(json!({
                        "data": [{
                            "id": "test-model",
                            "status": { "value": "loaded" }
                        }]
                    }))
                }),
            )
            .route(
                "/props",
                get(|| async {
                    Json(json!({
                        "crai_native_telemetry": {
                            "kv": {
                                "capacity_bytes": 16_384,
                                "occupied_bytes_estimate": 8_192,
                                "occupied_cells": 16,
                                "total_cells": 32,
                                "type_k": "q8_0",
                                "type_v": "q8_0"
                            }
                        }
                    }))
                }),
            )
            .route(
                "/slots",
                get(|| async {
                    Json(json!([
                        {
                            "id": 0,
                            "n_ctx": 8192,
                            "is_processing": true,
                            "n_prompt_tokens": 1024
                        },
                        {
                            "id": 1,
                            "n_ctx": 8192,
                            "is_processing": false,
                            "n_prompt_tokens": 2048
                        }
                    ]))
                })
                .post(|| async { Json(json!({ "id_slot": 1, "n_erased": 2048 })) }),
            )
            .route(
                "/v1/chat/completions",
                post(|Json(payload): Json<Value>| async move {
                    assert_eq!(payload.get("cache_prompt").and_then(Value::as_bool), Some(true));
                    assert_eq!(
                        payload.pointer("/stream_options/include_usage").and_then(Value::as_bool),
                        Some(true)
                    );
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"id_slot\":1,\"choices\":[{\"delta\":{\"content\":\"kv\"}}]}\n\ndata: [DONE]\n\n",
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let adapter = LlamaCppHttpAdapter::new(Client::new(), format!("http://{address}"))
            .expect("test adapter should initialize");
        adapter
            .adopt_loaded_model(&ModelSpec {
                model_id: "test-model".into(),
                model_path: "test-model.gguf".into(),
                context_tokens: 8192,
            })
            .await
            .unwrap();
        assert!(adapter.capabilities().kv_cache_telemetry);

        let kv = adapter
            .native_kv_telemetry("test-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kv.capacity_bytes, 16_384);
        assert_eq!(kv.occupied_bytes_estimate, 8_192);
        assert_eq!(kv.occupied_cells, 16);

        let slots = adapter.native_slots("test-model").await.unwrap().unwrap();
        assert_eq!(slots.len(), 2);
        assert!(adapter.evict_idle_slot("test-model", 0).await.is_err());
        let snapshot = adapter
            .kv_cache_snapshot("test-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.capacity_bytes, 16_384);
        assert_eq!(snapshot.occupied_bytes_estimate, 8_192);
        assert_eq!(snapshot.active_sequences, Some(1));
        assert_eq!(snapshot.resident_sequences, Some(2));
        assert_eq!(snapshot.sequences.len(), 2);

        #[derive(Default)]
        struct Sink(Vec<GenerationEvent>);
        impl TokenSink for Sink {
            fn push(&mut self, event: GenerationEvent) -> Result<(), BackendError> {
                self.0.push(event);
                Ok(())
            }
        }
        let mut sink = Sink::default();
        adapter
            .generate_for_model(
                "test-model",
                GenerationRequest {
                    request_id: "chat-request-1".into(),
                    prompt: String::new(),
                    messages: vec![crazy_ai_runtime_core::ChatMessage {
                        role: "user".into(),
                        content: "hello".into(),
                        raw_json: r#"{"role":"user","content":"hello"}"#.into(),
                    }],
                    extra_json: "{}".into(),
                    max_new_tokens: 8,
                    temperature: 0.0,
                },
                CancellationFlag::default(),
                &mut sink,
            )
            .await
            .unwrap();
        assert_eq!(adapter.slot_for_request("chat-request-1").unwrap(), Some(1));
        assert!(sink.0.contains(&GenerationEvent::Token("kv".into())));
        assert_eq!(
            adapter.evict_idle_slot("test-model", 1).await.unwrap(),
            2_048
        );
        assert_eq!(adapter.slot_for_request("chat-request-1").unwrap(), None);

        server.abort();
    }

    #[test]
    fn adapter_normalizes_base_url_and_rejects_non_http_urls() {
        let client = Client::new();
        let adapter = LlamaCppHttpAdapter::new(client.clone(), "http://127.0.0.1:8080///")
            .expect("valid HTTP URL");
        assert_eq!(
            adapter.endpoint_for_model("default", "/models").unwrap(),
            "http://127.0.0.1:8080/models"
        );
        adapter
            .bind_model_endpoint("qwen", "http://127.0.0.1:8081///")
            .unwrap();
        assert_eq!(
            adapter.endpoint_for_model("qwen", "/models").unwrap(),
            "http://127.0.0.1:8081/models"
        );
        assert_eq!(
            adapter.endpoint_for_model("other", "/models").unwrap(),
            "http://127.0.0.1:8080/models"
        );
        assert!(LlamaCppHttpAdapter::new(client, "127.0.0.1:8080").is_err());
    }

    #[test]
    fn request_slot_ownership_is_bounded_and_cleared_on_eviction() {
        let adapter = LlamaCppHttpAdapter::new(Client::new(), "http://127.0.0.1:8080")
            .expect("valid HTTP URL");
        adapter
            .record_slot_owner("model-a", "request-a", 3)
            .unwrap();
        adapter
            .record_slot_owner("model-b", "request-b", 3)
            .unwrap();
        assert_eq!(adapter.slot_for_request("request-a").unwrap(), Some(3));
        adapter.forget_slot_owners_for_slot("model-a", 3).unwrap();
        assert_eq!(adapter.slot_for_request("request-a").unwrap(), None);
        assert_eq!(adapter.slot_for_request("request-b").unwrap(), Some(3));
        assert_eq!(
            adapter.slot_owner_for_request("request-b").unwrap(),
            Some(("model-b".to_string(), 3))
        );
    }

    #[test]
    fn native_slots_preserve_backend_sequence_ownership_and_usage() {
        let body = json!([
            {
                "id": 2,
                "n_ctx": 8192,
                "is_processing": true,
                "id_task": 91,
                "n_prompt_tokens": 1024,
                "n_prompt_tokens_processed": 1024,
                "n_prompt_tokens_cache": 768,
                "next_token": [{ "n_decoded": 12 }]
            },
            {
                "id": 3,
                "n_ctx": 8192,
                "is_processing": false
            }
        ]);
        let slots = parse_native_slots(&body).unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].id, 2);
        assert!(slots[0].is_processing);
        assert_eq!(slots[0].task_id, Some(91));
        assert_eq!(slots[0].cached_prompt_tokens, 768);
        assert_eq!(slots[0].generated_tokens, 12);
        assert!(!slots[1].is_processing);
    }

    #[test]
    fn native_slots_reject_malformed_slot_ownership_data() {
        assert!(parse_native_slots(&json!([{ "id": 1 }])).is_err());
    }

    #[test]
    fn native_kv_telemetry_parses_observed_allocator_values() {
        let body = json!({
            "crai_native_telemetry": {
                "kv": {
                    "capacity_bytes": 8_192,
                    "occupied_bytes_estimate": 4_096,
                    "occupied_cells": 12,
                    "total_cells": 32,
                    "type_k": "q8_0",
                    "type_v": "q8_0"
                }
            }
        });
        assert_eq!(
            parse_native_kv_telemetry(&body).unwrap(),
            Some(LlamaCppKvTelemetry {
                capacity_bytes: 8_192,
                occupied_bytes_estimate: 4_096,
                occupied_cells: 12,
                total_cells: 32,
                type_k: Some("q8_0".into()),
                type_v: Some("q8_0".into()),
            })
        );
    }

    #[test]
    fn native_kv_telemetry_is_unavailable_without_instrumented_server() {
        assert_eq!(
            parse_native_kv_telemetry(&json!({"model": "qwen"})).unwrap(),
            None
        );
        assert_eq!(
            parse_native_kv_telemetry(&json!({
                "crai_native_telemetry": { "kv": null }
            }))
            .unwrap(),
            None
        );
    }

    #[test]
    fn native_kv_telemetry_rejects_impossible_allocator_counters() {
        let body = json!({
            "crai_native_telemetry": {
                "kv": {
                    "capacity_bytes": 10,
                    "occupied_bytes_estimate": 11,
                    "occupied_cells": 1,
                    "total_cells": 2
                }
            }
        });
        assert!(parse_native_kv_telemetry(&body).is_err());
    }

    #[test]
    fn adapter_reports_supported_concurrent_batch_dispatch_capability() {
        let adapter = LlamaCppHttpAdapter::new(Client::new(), "http://127.0.0.1:8080")
            .expect("valid HTTP URL");
        let capabilities = adapter.capabilities();
        assert!(capabilities.streaming);
        assert!(capabilities.cancellation);
        assert!(capabilities.continuous_batching);
        assert!(!capabilities.paged_kv_cache);
        assert!(!capabilities.kv_cache_telemetry);
        assert!(capabilities.prefix_cache);
        assert!(!capabilities.structured_output);

        adapter
            .kv_telemetry_models
            .write()
            .unwrap()
            .insert("instrumented-model".into());
        assert!(adapter.capabilities().kv_cache_telemetry);
    }
}
