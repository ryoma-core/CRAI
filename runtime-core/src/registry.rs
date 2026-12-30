use crate::runtime::{RuntimeCore, RuntimeSnapshot};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// Stable identity for a RuntimeCore instance bound to one concrete inference
/// endpoint and one model. Failover routing must never reuse a core adopted
/// from a different endpoint/model pair.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RuntimeInstanceKey {
    pub endpoint: String,
    pub model_id: String,
}

impl RuntimeInstanceKey {
    pub fn new(endpoint: impl Into<String>, model_id: impl Into<String>) -> Result<Self, String> {
        let endpoint = endpoint.into().trim_end_matches('/').to_owned();
        let model_id = model_id.into();
        if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
            return Err("runtime endpoint must use HTTP or HTTPS".to_owned());
        }
        if model_id.trim().is_empty() {
            return Err("runtime model ID must not be empty".to_owned());
        }
        Ok(Self { endpoint, model_id })
    }
}

/// Thread-safe registry of independently adopted RuntimeCore instances.
/// The registry does not perform network failover itself: callers must resolve
/// the effective endpoint/model from the existing admission authority first.
#[derive(Default)]
pub struct RuntimeCoreRegistry {
    instances: RwLock<HashMap<RuntimeInstanceKey, Arc<RuntimeCore>>>,
}

impl RuntimeCoreRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        key: RuntimeInstanceKey,
        runtime: Arc<RuntimeCore>,
    ) -> Result<Option<Arc<RuntimeCore>>, String> {
        let mut instances = self
            .instances
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(instances.insert(key, runtime))
    }

    pub fn get(&self, key: &RuntimeInstanceKey) -> Option<Arc<RuntimeCore>> {
        self.instances
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    /// Resolves an already-adopted runtime for the exact failover target.
    /// No fallback to another endpoint or model is permitted.
    pub fn get_for_target(
        &self,
        endpoint: &str,
        model_id: &str,
    ) -> Result<Option<Arc<RuntimeCore>>, String> {
        let key = RuntimeInstanceKey::new(endpoint, model_id)?;
        Ok(self.get(&key))
    }

    /// Returns all registered targets for diagnostics without exposing mutable
    /// access to the registry internals.
    pub fn registered_targets(&self) -> Vec<RuntimeInstanceKey> {
        let instances = self
            .instances
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut targets = instances.keys().cloned().collect::<Vec<_>>();
        targets.sort_by(|left, right| {
            left.endpoint
                .cmp(&right.endpoint)
                .then_with(|| left.model_id.cmp(&right.model_id))
        });
        targets
    }

    pub fn remove(&self, key: &RuntimeInstanceKey) -> Option<Arc<RuntimeCore>> {
        self.instances
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key)
    }

    pub fn snapshots(&self) -> Vec<(RuntimeInstanceKey, RuntimeSnapshot)> {
        let instances = self
            .instances
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut snapshots = instances
            .iter()
            .map(|(key, runtime)| (key.clone(), runtime.snapshot()))
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| {
            left.0
                .endpoint
                .cmp(&right.0.endpoint)
                .then_with(|| left.0.model_id.cmp(&right.0.model_id))
        });
        snapshots
    }

    pub fn len(&self) -> usize {
        self.instances
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_instance_key_normalizes_endpoint_and_rejects_invalid_values() {
        let key = RuntimeInstanceKey::new("http://127.0.0.1:8081/", "model-a").unwrap();
        assert_eq!(key.endpoint, "http://127.0.0.1:8081");
        assert_eq!(key.model_id, "model-a");
        assert!(RuntimeInstanceKey::new("127.0.0.1:8081", "model-a").is_err());
        assert!(RuntimeInstanceKey::new("http://127.0.0.1:8081", " ").is_err());
    }
}
