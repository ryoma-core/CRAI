use reqwest::Client;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeProfile {
    General,
    Asset,
}

impl RuntimeProfile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "general" => Ok(Self::General),
            "asset" => Ok(Self::Asset),
            _ => Err("profile must be 'general' or 'asset'".to_string()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Asset => "asset",
        }
    }
}

pub struct RuntimeLease {
    _guard: OwnedRwLockReadGuard<()>,
    model_id: Option<String>,
    profile: RuntimeProfile,
}

impl RuntimeLease {
    pub fn model_id(&self) -> Option<&str> {
        self.model_id.as_deref()
    }

    pub fn profile(&self) -> RuntimeProfile {
        self.profile
    }
}

fn parse_model_status(status: &Value, model_id: &str) -> Result<String, String> {
    if status.get("failed").and_then(Value::as_bool) == Some(true) {
        let exit_code = status.get("exit_code").and_then(Value::as_i64);
        return Err(format!(
            "llama.cpp model '{}' failed to load (exit code: {:?})",
            model_id,
            exit_code
        ));
    }
    status.get("value").and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("Model '{}' status has no value in llama.cpp /models response", model_id))
}

pub struct RuntimeManager {
    client: Client,
    base_url: String,
    text_model_id: String,
    vision_model_id: String,
    gate: Arc<RwLock<()>>,
    active_profile: RwLock<RuntimeProfile>,
    operation_timeout: Duration,
}

impl RuntimeManager {
    pub fn new(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
    ) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            text_model_id: text_model_id.trim().to_string(),
            vision_model_id: vision_model_id.trim().to_string(),
            gate: Arc::new(RwLock::new(())),
            active_profile: RwLock::new(RuntimeProfile::General),
            operation_timeout: Duration::from_secs(180),
        }
    }

    fn model_id(&self, profile: RuntimeProfile) -> Option<&str> {
        let value = match profile {
            RuntimeProfile::General => &self.text_model_id,
            RuntimeProfile::Asset => &self.vision_model_id,
        };
        if value.is_empty() { None } else { Some(value.as_str()) }
    }

    pub fn with_model(&self, mut payload: Value, lease: &RuntimeLease) -> Value {
        if let Some(model_id) = lease.model_id() {
            payload["model"] = json!(model_id);
        }
        payload
    }

    pub fn model_id_for_profile(&self, profile: RuntimeProfile) -> Option<&str> {
        self.model_id(profile)
    }

    pub async fn active_profile(&self) -> RuntimeProfile {
        *self.active_profile.read().await
    }

    pub fn status_json(&self, profile: RuntimeProfile) -> Value {
        json!({
            "active_profile": profile.as_str(),
            "router_url": self.base_url,
            "text_model_configured": !self.text_model_id.is_empty(),
            "vision_model_configured": !self.vision_model_id.is_empty(),
            "text_model_id": if self.text_model_id.is_empty() { Value::Null } else { json!(self.text_model_id) },
            "vision_model_id": if self.vision_model_id.is_empty() { Value::Null } else { json!(self.vision_model_id) },
            "switching_supported": !self.text_model_id.is_empty() && !self.vision_model_id.is_empty()
        })
    }

    pub async fn lease(
        self: &Arc<Self>,
        requested: RuntimeProfile,
    ) -> Result<RuntimeLease, String> {
        loop {
            let guard = self.gate.clone().read_owned().await;
            let active = *self.active_profile.read().await;
            let model_id = self.model_id(requested).map(str::to_string);

            if model_id.is_none() {
                if active == requested {
                    return Ok(RuntimeLease {
                        _guard: guard,
                        model_id: None,
                        profile: requested,
                    });
                }
                drop(guard);
                return Err(format!(
                    "No model ID is configured for the '{}' runtime profile",
                    requested.as_str()
                ));
            }

            let model_id = model_id.expect("checked above");
            let model_loaded = self.model_is_loaded(&model_id).await.unwrap_or(false);
            if active == requested && model_loaded {
                return Ok(RuntimeLease {
                    _guard: guard,
                    model_id: Some(model_id),
                    profile: requested,
                });
            }

            drop(guard);
            self.switch_to(requested).await?;
        }
    }

    pub async fn switch_to(&self, requested: RuntimeProfile) -> Result<Value, String> {
        let _exclusive = self.gate.clone().write_owned().await;
        let previous = *self.active_profile.read().await;
        let target_model = self.model_id(requested)
            .ok_or_else(|| format!("No model ID is configured for the '{}' runtime profile", requested.as_str()))?
            .to_string();
        let previous_model = self.model_id(previous).map(str::to_string);

        if previous == requested && self.model_is_loaded(&target_model).await.unwrap_or(false) {
            return Ok(json!({
                "active_profile": requested.as_str(),
                "model_id": target_model,
                "changed": false,
                "status": "ready"
            }));
        }

        if let Some(old_model) = previous_model.as_deref() {
            let old_model_loaded = self.model_is_loaded(old_model).await.unwrap_or(false);
            if old_model != target_model && old_model_loaded {
                self.unload_model(old_model).await?;
            }
        }

        if let Err(load_error) = self.load_model(&target_model).await {
            let rollback = if let Some(old_model) = previous_model.as_deref() {
                if old_model != target_model {
                    self.load_model(old_model).await
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            };

            let rollback_status = if rollback.is_ok() { "restored" } else { "failed" };
            return Err(format!(
                "Failed to load '{}' model: {}. Previous profile '{}' rollback: {}",
                target_model,
                load_error,
                previous.as_str(),
                rollback_status
            ));
        }

        *self.active_profile.write().await = requested;
        Ok(json!({
            "active_profile": requested.as_str(),
            "model_id": target_model,
            "previous_profile": previous.as_str(),
            "changed": previous != requested,
            "status": "ready"
        }))
    }

    async fn model_status(&self, model_id: &str) -> Result<String, String> {
        let response = self.client
            .get(format!("{}/models", self.base_url))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| format!("llama.cpp router /models request failed: {error}"))?;

        if !response.status().is_success() {
            return Err(format!("llama.cpp router /models returned HTTP {}", response.status()));
        }

        let body = response.json::<Value>().await
            .map_err(|error| format!("Invalid llama.cpp /models response: {error}"))?;
        let models = body.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let entry = models.iter().find(|item| item.get("id").and_then(Value::as_str) == Some(model_id));
        let Some(entry) = entry else {
            return Err(format!("Model ID '{}' was not discovered by the llama.cpp router", model_id));
        };
        let status = entry.get("status")
            .ok_or_else(|| format!("Model '{}' has no status in llama.cpp /models response", model_id))?;
        parse_model_status(status, model_id)
    }

    async fn model_is_loaded(&self, model_id: &str) -> Result<bool, String> {
        Ok(self.model_status(model_id).await? == "loaded")
    }

    async fn wait_for_model_state(&self, model_id: &str, loaded: bool) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + self.operation_timeout;
        loop {
            let status = self.model_status(model_id).await?;
            if loaded && status == "loaded" {
                return Ok(());
            }
            if !loaded && matches!(status.as_str(), "unloaded" | "sleeping") {
                return Ok(());
            }
            if status == "incomplete" {
                return Err(format!("llama.cpp model '{}' is incomplete on disk", model_id));
            }
            if status == "failed" {
                return Err(format!("llama.cpp reported model '{}' in failed state", model_id));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for model '{}' to become {} (last state: {})",
                    model_id,
                    if loaded { "loaded" } else { "unloaded" },
                    status
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn load_model(&self, model_id: &str) -> Result<(), String> {
        let response = self.client
            .post(format!("{}/models/load", self.base_url))
            .json(&json!({ "model": model_id }))
            .timeout(self.operation_timeout)
            .send()
            .await
            .map_err(|error| format!("llama.cpp model load request failed: {error}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!("llama.cpp /models/load returned HTTP {status}: {}", body.chars().take(500).collect::<String>()));
        }
        self.wait_for_model_state(model_id, true).await
    }

    async fn unload_model(&self, model_id: &str) -> Result<(), String> {
        let response = self.client
            .post(format!("{}/models/unload", self.base_url))
            .json(&json!({ "model": model_id }))
            .timeout(self.operation_timeout)
            .send()
            .await
            .map_err(|error| format!("llama.cpp model unload request failed: {error}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!("llama.cpp /models/unload returned HTTP {status}: {}", body.chars().take(500).collect::<String>()));
        }
        self.wait_for_model_state(model_id, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_model_status, RuntimeProfile};
    use serde_json::json;

    #[test]
    fn parses_only_supported_runtime_profiles() {
        assert_eq!(RuntimeProfile::parse("general").unwrap(), RuntimeProfile::General);
        assert_eq!(RuntimeProfile::parse("ASSET").unwrap(), RuntimeProfile::Asset);
        assert!(RuntimeProfile::parse("chat").is_err());
    }

    #[test]
    fn exposes_stable_profile_names() {
        assert_eq!(RuntimeProfile::General.as_str(), "general");
        assert_eq!(RuntimeProfile::Asset.as_str(), "asset");
    }

    #[test]
    fn parses_nested_router_model_status() {
        assert_eq!(
            parse_model_status(&json!({ "value": "loaded" }), "model-a").unwrap(),
            "loaded"
        );
        assert_eq!(
            parse_model_status(&json!({ "value": "sleeping" }), "model-a").unwrap(),
            "sleeping"
        );
    }

    #[test]
    fn rejects_failed_router_model_status() {
        let error = parse_model_status(
            &json!({ "value": "unloaded", "failed": true, "exit_code": 1 }),
            "model-a",
        ).unwrap_err();
        assert!(error.contains("failed to load"));
    }
}
