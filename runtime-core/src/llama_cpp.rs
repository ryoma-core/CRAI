use crate::backend::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, ExecutionStats, GenerationEvent,
    GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Instant;

/// OpenAI-compatible llama.cpp server adapter.
///
/// This adapter deliberately advertises only HTTP capabilities it can verify:
/// token streaming and cooperative request cancellation. Native continuous
/// batching and physical KV-cache control remain disabled because the HTTP
/// endpoint does not expose safe per-request control for those operations.
#[derive(Clone)]
pub struct LlamaCppHttpBackend {
    client: Client,
    base_url: String,
    model_id: String,
}

impl LlamaCppHttpBackend {
    pub fn new(
        client: Client,
        base_url: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<Self, BackendError> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let model_id = model_id.into();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(BackendError::new(
                "llama.cpp base URL must use HTTP or HTTPS",
            ));
        }
        if model_id.trim().is_empty() {
            return Err(BackendError::new("llama.cpp model ID must not be empty"));
        }
        Ok(Self {
            client,
            base_url,
            model_id,
        })
    }

    async fn verify_loaded(&self, model: &ModelSpec) -> Result<(), BackendError> {
        if model.model_id != self.model_id {
            return Err(BackendError::new(format!(
                "llama.cpp adapter is configured for '{}', not '{}'",
                self.model_id, model.model_id
            )));
        }
        let response = self
            .client
            .get(format!("{}/v1/models", self.base_url))
            .send()
            .await
            .map_err(|error| BackendError::new(format!("llama.cpp model probe failed: {error}")))?;
        if !response.status().is_success() {
            return Err(BackendError::new(format!(
                "llama.cpp model probe returned HTTP {}",
                response.status()
            )));
        }
        let body: Value = response.json().await.map_err(|error| {
            BackendError::new(format!("invalid llama.cpp /v1/models response: {error}"))
        })?;
        let models = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| BackendError::new("llama.cpp /v1/models response has no data array"))?;
        let found = models
            .iter()
            .any(|entry| entry.get("id").and_then(Value::as_str) == Some(self.model_id.as_str()));
        if found {
            Ok(())
        } else {
            Err(BackendError::new(format!(
                "configured llama.cpp model '{}' is not present in /v1/models",
                self.model_id
            )))
        }
    }

    fn request_body(&self, request: &GenerationRequest) -> Result<Value, BackendError> {
        let mut body = if request.messages.is_empty() {
            json!({"messages":[{"role":"user","content":request.prompt}]})
        } else {
            let messages = request
                .messages
                .iter()
                .map(|message| {
                    if !message.raw_json.trim().is_empty() {
                        serde_json::from_str::<Value>(&message.raw_json).map_err(|error| {
                            BackendError::new(format!("invalid raw chat message JSON: {error}"))
                        })
                    } else {
                        Ok(json!({"role":message.role,"content":message.content}))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            json!({"messages":messages})
        };
        let object = body.as_object_mut().expect("constructed JSON object");
        object.insert("model".into(), Value::String(self.model_id.clone()));
        object.insert("max_tokens".into(), json!(request.max_new_tokens));
        object.insert("temperature".into(), json!(request.temperature));
        object.insert("stream".into(), Value::Bool(true));
        let extra: Value = serde_json::from_str(&request.extra_json).map_err(|error| {
            BackendError::new(format!("invalid generation options JSON: {error}"))
        })?;
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                if !matches!(
                    key.as_str(),
                    "model" | "messages" | "max_tokens" | "temperature" | "stream"
                ) {
                    object.insert(key.clone(), value.clone());
                }
            }
        } else if !extra.is_null() {
            return Err(BackendError::new(
                "generation options must be a JSON object",
            ));
        }
        Ok(body)
    }
}

async fn wait_for_cancellation(cancellation: &crate::backend::CancellationFlag) {
    while !cancellation.is_cancelled() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

impl InferenceBackend for LlamaCppHttpBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::LlamaCpp
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            streaming: true,
            cancellation: true,
            ..BackendCapabilities::default()
        }
    }

    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move { self.verify_loaded(model).await })
    }

    fn adopt_loaded_model<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move { self.verify_loaded(model).await })
    }

    fn unload<'a>(&'a self, model_id: &'a str) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            if model_id != self.model_id {
                return Err(BackendError::new(
                    "model ID does not match llama.cpp adapter",
                ));
            }
            Err(BackendError::new(
                "llama.cpp static HTTP server does not expose safe model unload; stop the service externally"
            ))
        })
    }

    fn generate<'a>(
        &'a self,
        request: GenerationRequest,
        cancellation: crate::backend::CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            request.validate()?;
            if cancellation.is_cancelled() {
                return Err(BackendError::new("generation cancelled before dispatch"));
            }
            let body = self.request_body(&request)?;
            let started = Instant::now();
            // Cancellation must also cover connection establishment and response
            // headers. Checking only while consuming the body leaves queued or
            // stalled HTTP handshakes alive after a client disconnect.
            let response = tokio::select! {
                biased;
                _ = wait_for_cancellation(&cancellation) => {
                    return Err(BackendError::new("generation cancelled while waiting for llama.cpp response headers"));
                }
                result = self.client
                    .post(format!("{}/v1/chat/completions", self.base_url))
                    .json(&body)
                    .send() => result
                    .map_err(|error| BackendError::new(format!("llama.cpp completion request failed: {error}")))?,
            };
            if !response.status().is_success() {
                let status = response.status();
                let detail = response.text().await.unwrap_or_default();
                return Err(BackendError::new(format!(
                    "llama.cpp completion returned HTTP {status}: {}",
                    detail.chars().take(2048).collect::<String>()
                )));
            }
            let mut stream = response.bytes_stream();
            // SSE chunks may split UTF-8 code points. Buffer raw bytes until
            // a complete line is available, then decode once per line.
            let mut buffer = Vec::<u8>::new();
            let mut stats = ExecutionStats::default();
            let mut first_token_at = None;
            loop {
                let item = tokio::select! {
                    biased;
                    _ = wait_for_cancellation(&cancellation) => {
                        return Err(BackendError::new("generation cancelled while waiting for the next llama.cpp chunk"));
                    }
                    item = stream.next() => item,
                };
                let Some(item) = item else { break };
                let bytes = item.map_err(|error| {
                    BackendError::new(format!("llama.cpp stream failed: {error}"))
                })?;
                buffer.extend_from_slice(&bytes);
                while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                    let line = buffer.drain(..=end).collect::<Vec<_>>();
                    let line = String::from_utf8_lossy(&line);
                    let line = line.trim();
                    let Some(payload) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let payload = payload.trim();
                    if payload == "[DONE]" {
                        sink.push(GenerationEvent::Finished)?;
                        stats.total_duration = started.elapsed();
                        stats.time_to_first_token =
                            first_token_at.map(|at: Instant| at.duration_since(started));
                        return Ok(stats);
                    }
                    let value: Value = match serde_json::from_str(payload) {
                        Ok(value) => value,
                        Err(_) => continue,
                    };
                    if let Some(error) = value.get("error") {
                        return Err(BackendError::new(format!(
                            "llama.cpp stream error: {error}"
                        )));
                    }
                    // Preserve the complete OpenAI chunk. Extracting only delta.content
                    // loses tool_calls, refusal, audio/multimodal deltas, finish_reason,
                    // and provider usage metadata required by CRAI's existing Chat contract.
                    if value
                        .pointer("/choices/0/delta/content")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                    {
                        first_token_at.get_or_insert_with(Instant::now);
                        stats.generated_tokens += 1;
                    }
                    sink.push(GenerationEvent::OpenAiChunk(payload.to_owned()))?;
                    if let Some(usage) = value.get("usage") {
                        stats.prompt_tokens = usage
                            .get("prompt_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(stats.prompt_tokens);
                        stats.generated_tokens = usage
                            .get("completion_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(stats.generated_tokens);
                    }
                }
            }
            // Process a final SSE data line even when the provider closes
            // without a trailing newline.
            if !buffer.is_empty() {
                let final_line = String::from_utf8_lossy(&buffer);
                if let Some(payload) = final_line.trim().strip_prefix("data:").map(str::trim) {
                    if payload == "[DONE]" {
                        stats.total_duration = started.elapsed();
                        stats.time_to_first_token =
                            first_token_at.map(|at| at.duration_since(started));
                        sink.push(GenerationEvent::Finished)?;
                        return Ok(stats);
                    }
                    if let Ok(value) = serde_json::from_str::<Value>(payload) {
                        if value.get("error").is_some() {
                            return Err(BackendError::new(format!(
                                "llama.cpp stream error: {}",
                                value["error"]
                            )));
                        }
                        if value
                            .pointer("/choices/0/delta/content")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.is_empty())
                        {
                            first_token_at.get_or_insert_with(Instant::now);
                            stats.generated_tokens += 1;
                        }
                        if let Some(usage) = value.get("usage") {
                            stats.prompt_tokens = usage
                                .get("prompt_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(stats.prompt_tokens);
                            stats.generated_tokens = usage
                                .get("completion_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(stats.generated_tokens);
                        }
                        sink.push(GenerationEvent::OpenAiChunk(payload.to_owned()))?;
                    }
                }
            }
            stats.total_duration = started.elapsed();
            stats.time_to_first_token = first_token_at.map(|at| at.duration_since(started));
            sink.push(GenerationEvent::Finished)?;
            Ok(stats)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_only_advertises_verified_http_capabilities() {
        let backend =
            LlamaCppHttpBackend::new(Client::new(), "http://127.0.0.1:8081", "model").unwrap();
        let caps = backend.capabilities();
        assert!(caps.streaming);
        assert!(caps.cancellation);
        assert!(!caps.continuous_batching);
        assert!(!caps.paged_kv_cache);
        assert!(!caps.kv_cache_telemetry);
    }

    #[test]
    fn request_options_cannot_override_runtime_owned_fields() {
        let backend =
            LlamaCppHttpBackend::new(Client::new(), "http://127.0.0.1:8081", "model").unwrap();
        let request = GenerationRequest {
            request_id: "r1".into(),
            prompt: "hello".into(),
            messages: Vec::new(),
            extra_json: r#"{"model":"wrong","stream":false,"top_p":0.8}"#.into(),
            max_new_tokens: 64,
            temperature: 0.2,
        };
        let body = backend.request_body(&request).unwrap();
        assert_eq!(body["model"], "model");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["top_p"], 0.8);
    }
}
