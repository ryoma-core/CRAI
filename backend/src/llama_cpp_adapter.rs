use crazy_ai_runtime_core::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag,
    ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::{sync::RwLock, time::Instant};

/// OpenAI-compatible HTTP adapter for a llama.cpp server/router.
///
/// This adapter deliberately reports only capabilities it implements. Streaming,
/// in-flight cancellation, and backend KV telemetry are not claimed here.
pub struct LlamaCppHttpAdapter {
    client: Client,
    base_url: String,
    loaded_model: RwLock<Option<String>>,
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
        Ok(Self { client, base_url, loaded_model: RwLock::new(None) })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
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
        BackendCapabilities {
            structured_output: true,
            ..BackendCapabilities::default()
        }
    }

    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            model.validate()?;
            let response = self
                .client
                .post(self.endpoint("/models/load"))
                .json(&json!({ "model": model.model_id }))
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp model load failed: {error}")))?;
            Self::ensure_success(response, "model load").await?;
            *self.loaded_model.write().map_err(|_| BackendError::new("loaded model state lock poisoned"))? = Some(model.model_id.clone());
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
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp model unload failed: {error}")))?;
            Self::ensure_success(response, "model unload").await?;
            let mut loaded = self.loaded_model.write().map_err(|_| BackendError::new("loaded model state lock poisoned"))?;
            if loaded.as_deref() == Some(model_id) { *loaded = None; }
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
            request.validate()?;
            if cancellation.is_cancelled() {
                return Err(BackendError::new("generation cancelled before dispatch"));
            }

            let model_id = self.loaded_model.read()
                .map_err(|_| BackendError::new("loaded model state lock poisoned"))?
                .clone()
                .ok_or_else(|| BackendError::new("no model is registered as loaded in the llama.cpp adapter"))?;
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
                .send()
                .await
                .map_err(|error| BackendError::new(format!("llama.cpp generation failed: {error}")))?;
            let response = Self::ensure_success(response, "chat completion").await?;
            let body: Value = response
                .json()
                .await
                .map_err(|error| BackendError::new(format!("invalid llama.cpp response: {error}")))?;

            if cancellation.is_cancelled() {
                return Err(BackendError::new(
                    "generation cancelled after backend response; result discarded",
                ));
            }

            let content = body
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .ok_or_else(|| BackendError::new("llama.cpp response has no assistant message content"))?;
            let usage = body.get("usage");
            let prompt_tokens = usage
                .and_then(|value| value.get("prompt_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let generated_tokens = usage
                .and_then(|value| value.get("completion_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);

            sink.push(GenerationEvent::Token(content.to_owned()))?;
            sink.push(GenerationEvent::Finished)?;
            let total_duration = started.elapsed();
            Ok(ExecutionStats {
                prompt_tokens,
                generated_tokens,
                time_to_first_token: Some(total_duration),
                prefill_duration: total_duration,
                decode_duration: Default::default(),
                total_duration,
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
        assert!(capabilities.structured_output);
    }
}
