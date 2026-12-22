//! Conservative runtime memory planning from explicitly configured hardware/model metadata.
//!
//! The budget is an estimate, not allocator telemetry. A fit is reported only
//! when model weights, KV cache, compute buffers, and available VRAM are known.

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeBudget {
    total_vram_mib: Option<u64>,
    reserve_vram_mib: u64,
    kv_cache_mib: Option<u64>,
    model_weights_mib: Option<u64>,
    compute_buffer_mib: Option<u64>,
    moe_cache_mib: u64,
    estimated_required_vram_mib: Option<u64>,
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
        Self::from_environment_with_live_vram_and_weights(live_free_vram_mib, None, None)
    }

    pub fn from_environment_with_live_vram_and_weights(
        live_free_vram_mib: Option<u64>,
        model_weights_override_mib: Option<u64>,
        moe_cache_override_mib: Option<u64>,
    ) -> Self {
        let total_vram_mib = env_u64("CRAI_VRAM_TOTAL_MIB");
        let reserve_vram_mib = env_u64("CRAI_VRAM_RESERVE_MIB").unwrap_or(1024);
        let model_weights_mib = model_weights_override_mib
            .filter(|value| *value > 0)
            .or_else(|| env_u64("CRAI_MODEL_WEIGHTS_MIB").filter(|value| *value > 0));
        let compute_buffer_mib = Some(env_u64("CRAI_COMPUTE_BUFFER_MIB").unwrap_or(512));
        let moe_cache_mib =
            moe_cache_override_mib.unwrap_or_else(|| env_u64("CRAI_MOE_CACHE_MIB").unwrap_or(0));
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

        let estimated_required_vram_mib = estimate_required_vram_mib(
            model_weights_mib,
            kv_cache_mib,
            compute_buffer_mib,
            moe_cache_mib,
        );

        let (status, recommendation) = match (available_vram_mib, estimated_required_vram_mib) {
            (Some(available), Some(required)) if required > available => {
                ("over_budget", "reduce_context_or_unload_or_offload")
            }
            (Some(available), Some(required)) if is_constrained(required, available) => {
                ("constrained", "prefer_single_runtime_and_monitor_vram")
            }
            (Some(_), Some(_)) => (
                "within_configured_budget",
                "continue_with_runtime_telemetry",
            ),
            _ => ("unknown", "configure_model_weights_and_kv_metadata"),
        };

        Self {
            total_vram_mib,
            reserve_vram_mib,
            kv_cache_mib,
            model_weights_mib,
            compute_buffer_mib,
            moe_cache_mib,
            estimated_required_vram_mib,
            available_vram_mib,
            live_free_vram_mib,
            status,
            recommendation,
        }
    }

    pub fn kv_cache_mib(&self) -> Option<u64> {
        self.kv_cache_mib
    }

    pub fn compute_buffer_mib(&self) -> Option<u64> {
        self.compute_buffer_mib
    }

    pub fn moe_cache_mib(&self) -> u64 {
        self.moe_cache_mib
    }

    pub fn as_json(&self) -> Value {
        json!({
            "source": if self.live_free_vram_mib.is_some() {
                "nvidia_smi_live_free_memory_plus_configured_model_and_kv_estimates"
            } else {
                "environment_estimate_not_live_telemetry"
            },
            "total_vram_mib": self.total_vram_mib,
            "live_free_vram_mib_min_visible_gpu": self.live_free_vram_mib,
            "reserve_vram_mib": self.reserve_vram_mib,
            "available_vram_mib": self.available_vram_mib,
            "estimated_kv_cache_mib": self.kv_cache_mib,
            "configured_model_weights_mib": self.model_weights_mib,
            "configured_compute_buffer_mib": self.compute_buffer_mib,
            "configured_moe_cache_mib": self.moe_cache_mib,
            "estimated_required_vram_mib": self.estimated_required_vram_mib,
            "status": self.status,
            "recommendation": self.recommendation,
            "limitations": [
                "Model-weight and compute-buffer values are configured estimates, not measured allocator residency",
                "KV estimate excludes allocator fragmentation and per-process non-KV buffers",
                "GQA/MQA head counts and quantized KV element size must match the loaded model",
                "Live free VRAM is device-wide; other processes can change it after this sample",
                "No automatic model unload, context reduction, or failover is performed by this estimate"
            ]
        })
    }
}

fn estimate_required_vram_mib(
    model_weights_mib: Option<u64>,
    kv_cache_mib: Option<u64>,
    compute_buffer_mib: Option<u64>,
    moe_cache_mib: u64,
) -> Option<u64> {
    model_weights_mib?
        .checked_add(kv_cache_mib?)?
        .checked_add(compute_buffer_mib?)?
        .checked_add(moe_cache_mib)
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
    // Saturation would turn arithmetic overflow into a plausible-looking
    // u64::MAX estimate. Treat an unrepresentable estimate as unknown instead.
    let bytes = 2u128
        .checked_mul(context_tokens as u128)?
        .checked_mul(layers as u128)?
        .checked_mul(kv_heads as u128)?
        .checked_mul(head_dim as u128)?
        .checked_mul(element_bytes as u128)?;
    let rounded_bytes = bytes.checked_add(1024 * 1024 - 1)?;
    u64::try_from(rounded_bytes / (1024 * 1024)).ok()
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
        let expected_mib = u64::try_from(expected_bytes.div_ceil(1024 * 1024)).unwrap();
        assert_eq!(actual, expected_mib);
    }

    #[test]
    fn kv_cache_estimate_rejects_zero_dimensions() {
        assert_eq!(estimate_kv_cache_mib(4096, 0, 8, 128, 2), None);
    }

    #[test]
    fn kv_cache_estimate_returns_unknown_when_arithmetic_or_result_overflows() {
        assert_eq!(
            estimate_kv_cache_mib(u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX),
            None
        );
        // u128 intermediates can represent this byte count, and the final MiB
        // result still fits u64. It must not be rejected merely because bytes do not.
        assert_eq!(
            estimate_kv_cache_mib(u64::MAX, 1024, 1, 1, 1),
            Some(36_028_797_018_963_968)
        );
    }

    #[test]
    fn constrained_threshold_preserves_ordering_for_large_values() {
        assert!(is_constrained(u64::MAX, u64::MAX - 1));
        assert!(is_constrained(u64::MAX - 1, u64::MAX));
        assert!(is_constrained(81, 100));
        assert!(!is_constrained(80, 100));
    }

    #[test]
    fn budget_json_is_explicit_about_missing_live_telemetry_and_weights() {
        let budget = RuntimeBudget {
            total_vram_mib: None,
            reserve_vram_mib: 1024,
            kv_cache_mib: None,
            model_weights_mib: None,
            compute_buffer_mib: Some(512),
            moe_cache_mib: 0,
            estimated_required_vram_mib: None,
            available_vram_mib: None,
            live_free_vram_mib: None,
            status: "unknown",
            recommendation: "configure_model_weights_and_kv_metadata",
        };
        let value = budget.as_json();
        assert_eq!(value["status"], "unknown");
        assert_eq!(value["source"], "environment_estimate_not_live_telemetry");
        assert_eq!(value["estimated_required_vram_mib"], Value::Null);
        assert!(value["limitations"].as_array().unwrap().len() >= 4);
    }

    #[test]
    fn complete_budget_includes_weights_kv_and_compute_buffers() {
        let weights = 10_500u64;
        let kv = estimate_kv_cache_mib(8192, 32, 8, 128, 2).unwrap();
        let compute = 1_024u64;
        let moe_cache = 0u64;
        let required = weights + kv + compute + moe_cache;
        let available = 12_288u64 - 1_024;
        let status = if required > available {
            "over_budget"
        } else {
            "within_configured_budget"
        };
        let budget = RuntimeBudget {
            total_vram_mib: Some(12_288),
            reserve_vram_mib: 1_024,
            kv_cache_mib: Some(kv),
            model_weights_mib: Some(weights),
            compute_buffer_mib: Some(compute),
            moe_cache_mib: moe_cache,
            estimated_required_vram_mib: Some(required),
            available_vram_mib: Some(available),
            live_free_vram_mib: None,
            status,
            recommendation: "reduce_context_or_unload_or_offload",
        };
        assert_eq!(
            budget.estimated_required_vram_mib,
            Some(weights + kv + compute + moe_cache)
        );
        assert_eq!(budget.status, "over_budget");
        assert_eq!(budget.as_json()["configured_model_weights_mib"], 10_500);
        assert_eq!(budget.as_json()["configured_moe_cache_mib"], 0);
    }

    #[test]
    fn moe_gpu_cache_is_included_in_vram_requirement() {
        assert_eq!(
            estimate_required_vram_mib(Some(100), Some(200), Some(50), 300),
            Some(650)
        );
        assert_eq!(
            estimate_required_vram_mib(Some(u64::MAX), Some(0), Some(0), 1),
            None
        );
    }

    #[test]
    fn vram_estimate_overflow_is_unknown_not_a_false_fit() {
        assert_eq!(
            estimate_required_vram_mib(Some(u64::MAX), Some(1), Some(1), 0),
            None
        );
    }
}
