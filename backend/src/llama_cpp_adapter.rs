use crazy_ai_runtime_core::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag,
    ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::{collections::HashSet, sync::RwLock, time::{Duration, Instant}};

/// OpenAI-compatible HTTP adapter for a llama.cpp server/router.
///
/// This adapter deliberately reports only capabilities it implements. Streaming,
/// in-flight cancellation, and backend KV telemetry are not claimed here.
pub struct LlamaCppHttpAdapter {
    client: Client,
    base_url: String,
    loaded_models: RwLock<HashSet<String>>,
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
        Ok(Self { client, base_url, loaded_models: RwLock::new(HashSet::new()) })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn wait_for_model_state(&self, model_id: &str, loaded: bool) -> Result<(), BackendError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        loop {
            let response = self.client.get(self.endpoint("/models"))
                .timeout(Duration::from_secs(10)).send().await
                .map_err(|error| BackendError::new(format!("llama.cpp model status request failed: {error}")))?;
            let response = Self::ensure_success(response, "model status").await?;
            let body: Value = response.json().await
                .map_err(|error| BackendError::new(format!("invalid llama.cpp /models response: {error}")))?;
            let entry = body.get("data").and_then(Value::as_array)
                .and_then(|models| models.iter().find(|item| item.get("id").and_then(Value::as_str) == Some(model_id)))
                .ok_or_else(|| BackendError::new(format!("model '{model_id}' was not discovered by llama.cpp /models")))?;
            let status = entry.get("status").ok_or_else(|| BackendError::new(format!("model '{model_id}' has no status")))?;
            if status.get("failed").and_then(Value::as_bool) == Some(true) {
                return Err(BackendError::new(format!("llama.cpp model '{model_id}' entered failed state")));
            }
            let value = status.get("value").and_then(Value::as_str)
                .ok_or_else(|| BackendError::new(format!("model '{model_id}' status has no value")))?;
            if loaded && value == "loaded" { return Ok(()); }
            if !loaded && matches!(value, "unloaded" | "sleeping") { return Ok(()); }
            if matches!(value, "failed" | "incomplete") {
                return Err(BackendError::new(format!("llama.cpp model '{model_id}' entered terminal state '{value}'")));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BackendError::new(format!("timed out waiting for model '{model_id}' residency transition")));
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

impl InferenceBackend for LlamaCppHttpAdapter {
    fn kind(&self) -> BackendKind {
        BackendKind::LlamaCpp
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }

    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            model.validate()?;
            let response = self
                .client
                .post(self.endpoint("/models/load"))
                .json(&json!({ "model": model.model_id }))
                .timeout(Duration::from_secs(180))
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp model load failed: {error}")))?;
            Self::ensure_success(response, "model load").await?;
            self.wait_for_model_state(&model.model_id, true).await?;
            self.loaded_models.write().map_err(|_| BackendError::new("loaded model state lock poisoned"))?.insert(model.model_id.clone());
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
                .post(self.endpoint("/models/unload"))
                .json(&json!({ "model": model_id }))
                .timeout(Duration::from_secs(180))
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp model unload failed: {error}")))?;
            Self::ensure_success(response, "model unload").await?;
            self.wait_for_model_state(model_id, false).await?;
            self.loaded_models.write().map_err(|_| BackendError::new("loaded model state lock poisoned"))?.remove(model_id);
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
                let loaded = self.loaded_models.read()
                    .map_err(|_| BackendError::new("loaded model state lock poisoned"))?;
                if loaded.len() != 1 {
                    return Err(BackendError::new(
                        "model identity is required when zero or multiple models are loaded",
                    ));
                }
                loaded.iter().next().cloned().expect("one loaded model")
            };
            self.generate_for_model(&model_id, request, cancellation, sink).await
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
            let is_loaded = self.loaded_models.read()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .contains(model_id);
            if !is_loaded {
                return Err(BackendError::new(format!("model '{model_id}' is not loaded in the llama.cpp adapter")));
            }
            let started = Instant::now();
            let response = self
                .client
                .post(self.endpoint("/v1/chat/completions"))
                .json(&json!({
                    "model": model_id,
                    "messages": [{ "role": "user", "content": request.prompt }],
                    "max_tokens": request.max_new_tokens,
                    "temperature": request.temperature,
                    "stream": false
                }))
                .timeout(Duration::from_secs(300))
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp generation failed: {error}")))?;
            let response = Self::ensure_success(response, "chat completion").await?;
            let body: Value = response.json().await
                .map_err(|error| BackendError::new(format!("invalid llama.cpp response: {error}")))?;
            if cancellation.is_cancelled() {
                return Err(BackendError::new("generation cancelled after backend response; result discarded"));
            }
            let content = body.pointer("/choices/0/message/content").and_then(Value::as_str)
                .ok_or_else(|| BackendError::new("llama.cpp response has no assistant message content"))?;
            let usage = body.get("usage");
            let prompt_tokens = usage.and_then(|value| value.get("prompt_tokens")).and_then(Value::as_u64).unwrap_or(0);
            let generated_tokens = usage.and_then(|value| value.get("completion_tokens")).and_then(Value::as_u64).unwrap_or(0);
            sink.push(GenerationEvent::Token(content.to_owned()))?;
            sink.push(GenerationEvent::Finished)?;
            Ok(ExecutionStats {
                prompt_tokens,
                generated_tokens,
                time_to_first_token: None,
                prefill_duration: Default::default(),
                decode_duration: Default::default(),
                total_duration: started.elapsed(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_normalizes_base_url_and_rejects_non_http_urls() {
        let client = Client::new();
        let adapter = LlamaCppHttpAdapter::new(client.clone(), "http://127.0.0.1:8080///")
            .expect("valid HTTP URL");
        assert_eq!(adapter.endpoint("/models"), "http://127.0.0.1:8080/models");
        assert!(LlamaCppHttpAdapter::new(client, "127.0.0.1:8080").is_err());
    }

    #[test]
    fn adapter_does_not_claim_unimplemented_execution_capabilities() {
        let adapter = LlamaCppHttpAdapter::new(Client::new(), "http://127.0.0.1:8080")
            .expect("valid HTTP URL");
        let capabilities = adapter.capabilities();
        assert!(!capabilities.streaming);
        assert!(!capabilities.cancellation);
        assert!(!capabilities.continuous_batching);
        assert!(!capabilities.paged_kv_cache);
        assert!(!capabilities.kv_cache_telemetry);
        assert!(!capabilities.structured_output);
    }
}
