//! Conservative runtime memory planning from explicitly configured hardware/model metadata.
//!
//! This is an estimate, not live VRAM telemetry. It deliberately reports unknown
//! when required inputs are absent and never claims that a model fits based only
//! on context length.

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeBudget {
    total_vram_mib: Option<u64>,
    reserve_vram_mib: u64,
    kv_cache_mib: Option<u64>,
    available_vram_mib: Option<u64>,
    live_free_vram_mib: Option<u64>,
    status: &'static str,
    recommendation: &'static str,
}

impl RuntimeBudget {
    pub fn from_environment() -> Self {
        Self::from_environment_with_live_vram(None)
    }

    pub fn from_environment_with_live_vram(live_free_vram_mib: Option<u64>) -> Self {
        let total_vram_mib = env_u64("CRAI_VRAM_TOTAL_MIB");
        let reserve_vram_mib = env_u64("CRAI_VRAM_RESERVE_MIB").unwrap_or(1024);
        let context = env_u64("CRAI_KV_CONTEXT_TOKENS");
        let layers = env_u64("CRAI_KV_LAYERS");
        let kv_heads = env_u64("CRAI_KV_HEADS");
        let head_dim = env_u64("CRAI_KV_HEAD_DIM");
        let element_bytes = env_u64("CRAI_KV_ELEMENT_BYTES").unwrap_or(2);

        let kv_cache_mib = match (context, layers, kv_heads, head_dim) {
            (Some(context), Some(layers), Some(heads), Some(dim))
                if context > 0 && layers > 0 && heads > 0 && dim > 0 && element_bytes > 0 =>
            {
                estimate_kv_cache_mib(context, layers, heads, dim, element_bytes)
            }
            _ => None,
        };

        let available_vram_mib = live_free_vram_mib
            .map(|free| free.saturating_sub(reserve_vram_mib))
            .or_else(|| total_vram_mib.map(|total| total.saturating_sub(reserve_vram_mib)));

        let (status, recommendation) = match (available_vram_mib, kv_cache_mib) {
            (Some(available), Some(required)) if required > available => {
                ("over_budget", "reduce_context_or_offload")
            }
            (Some(available), Some(required))
                if is_constrained(required, available) =>
            {
                ("constrained", "prefer_single_runtime_and_monitor_vram")
            }
            (Some(_), Some(_)) => (
                "within_configured_budget",
                "continue_with_runtime_telemetry",
            ),
            _ => ("unknown", "configure_vram_and_kv_model_metadata"),
        };

        Self {
            total_vram_mib,
            reserve_vram_mib,
            kv_cache_mib,
            available_vram_mib,
            live_free_vram_mib,
            status,
            recommendation,
        }
    }

    pub fn as_json(&self) -> Value {
        json!({
            "source": if self.live_free_vram_mib.is_some() {
                "nvidia_smi_live_free_memory_with_configured_kv_estimate"
            } else {
                "environment_estimate_not_live_telemetry"
            },
            "total_vram_mib": self.total_vram_mib,
            "live_free_vram_mib_min_visible_gpu": self.live_free_vram_mib,
            "reserve_vram_mib": self.reserve_vram_mib,
            "available_vram_mib": self.available_vram_mib,
            "estimated_kv_cache_mib": self.kv_cache_mib,
            "status": self.status,
            "recommendation": self.recommendation,
            "limitations": [
                "KV estimate excludes model weights, compute buffers, allocator fragmentation, and other processes",
                "GQA/MQA head counts and quantized KV element size must match the loaded model",
                "No automatic model unload, context reduction, or failover is performed by this estimate"
            ]
        })
    }
}

fn is_constrained(required_mib: u64, available_mib: u64) -> bool {
    // Compare the 80% threshold in a wider integer domain. Saturating u64
    // multiplication can collapse distinct very-large values to u64::MAX
    // and make the threshold comparison lose its ordering information.
    (required_mib as u128) * 5 > (available_mib as u128) * 4
}

fn estimate_kv_cache_mib(
    context_tokens: u64,
    layers: u64,
    kv_heads: u64,
    head_dim: u64,
    element_bytes: u64,
) -> Option<u64> {
    if [context_tokens, layers, kv_heads, head_dim, element_bytes].contains(&0) {
        return None;
    }
    let bytes = 2u128
        .saturating_mul(context_tokens as u128)
        .saturating_mul(layers as u128)
        .saturating_mul(kv_heads as u128)
        .saturating_mul(head_dim as u128)
        .saturating_mul(element_bytes as u128);
    Some((bytes.saturating_add(1024 * 1024 - 1) / (1024 * 1024)).min(u64::MAX as u128) as u64)
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_cache_estimate_accounts_for_key_and_value_tensors() {
        let actual = estimate_kv_cache_mib(4096, 32, 8, 128, 2).unwrap();
        let expected_bytes = 2u128 * 4096 * 32 * 8 * 128 * 2;
        let expected_mib = ((expected_bytes + 1024 * 1024 - 1) / (1024 * 1024)) as u64;
        assert_eq!(actual, expected_mib);
    }

    #[test]
    fn kv_cache_estimate_rejects_zero_dimensions() {
        assert_eq!(estimate_kv_cache_mib(4096, 0, 8, 128, 2), None);
    }

    #[test]
    fn constrained_threshold_preserves_ordering_for_large_values() {
        assert!(is_constrained(u64::MAX, u64::MAX - 1));
        assert!(!is_constrained(u64::MAX - 1, u64::MAX));
        assert!(is_constrained(81, 100));
        assert!(!is_constrained(80, 100));
    }

    #[test]
    fn budget_json_is_explicit_about_missing_live_telemetry() {
        let budget = RuntimeBudget {
            total_vram_mib: None,
            reserve_vram_mib: 1024,
            kv_cache_mib: None,
            available_vram_mib: None,
            live_free_vram_mib: None,
            status: "unknown",
            recommendation: "configure_vram_and_kv_model_metadata",
        };
        let value = budget.as_json();
        assert_eq!(value["status"], "unknown");
        assert_eq!(value["source"], "environment_estimate_not_live_telemetry");
        assert!(value["limitations"].as_array().unwrap().len() >= 3);
    }
}
