use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TelemetryConfig {
    pub ewma_alpha: f64,
}
impl Default for TelemetryConfig {
    fn default() -> Self {
        Self { ewma_alpha: 0.2 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RequestObservation {
    pub queue_wait: Duration,
    pub time_to_first_token: Option<Duration>,
    pub prompt_tokens: u64,
    pub prefill_duration: Duration,
    pub generated_tokens: u64,
    pub decode_duration: Duration,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BackendObservation {
    pub host_working_set_bytes: u64,
    pub host_committed_bytes: u64,
    pub pinned_host_bytes: u64,
    pub device_vram_used_bytes: u64,
    pub device_vram_total_bytes: Option<u64>,
    pub device_vram_free_bytes: Option<u64>,
    pub model_weight_bytes: Option<u64>,
    pub kv_host_bytes: u64,
    pub kv_device_bytes: u64,
    /// Physical KV allocator observations reported by the inference backend.
    pub kv_cache_capacity_bytes: u64,
    pub kv_cache_occupied_bytes_estimate: u64,
    pub kv_cache_occupied_cells: u64,
    pub kv_cache_total_cells: u64,
    pub kv_cache_active_sequences: u64,
    pub kv_cache_resident_sequences: u64,
    pub transfer_host_to_device_bytes: u64,
    pub transfer_device_to_host_bytes: u64,
    pub expert_cache_hits: u64,
    pub expert_cache_misses: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TelemetrySnapshot {
    pub completed_requests: u64,
    pub failed_requests: u64,
    pub cancelled_requests: u64,
    pub prompt_tokens_total: u64,
    pub generated_tokens_total: u64,
    pub queue_wait_ms_ewma: Option<f64>,
    pub time_to_first_token_ms_ewma: Option<f64>,
    pub prefill_tokens_per_second_ewma: Option<f64>,
    pub decode_tokens_per_second_ewma: Option<f64>,
    pub host_working_set_bytes: u64,
    pub host_committed_bytes: u64,
    pub pinned_host_bytes: u64,
    pub device_vram_used_bytes: u64,
    pub device_vram_total_bytes: Option<u64>,
    pub device_vram_free_bytes: Option<u64>,
    pub model_weight_bytes: Option<u64>,
    pub kv_host_bytes: u64,
    pub kv_device_bytes: u64,
    /// Physical KV allocator observations reported by the inference backend.
    pub kv_cache_capacity_bytes: u64,
    pub kv_cache_occupied_bytes_estimate: u64,
    pub kv_cache_occupied_cells: u64,
    pub kv_cache_total_cells: u64,
    pub kv_cache_active_sequences: u64,
    pub kv_cache_resident_sequences: u64,
    pub transfer_host_to_device_bytes_total: u64,
    pub transfer_device_to_host_bytes_total: u64,
    pub expert_cache_hits_total: u64,
    pub expert_cache_misses_total: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelemetryError {
    InvalidEwmaAlpha,
}
impl std::fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEwmaAlpha => f.write_str("EWMA alpha must be finite and in (0, 1]"),
        }
    }
}
impl std::error::Error for TelemetryError {}

#[derive(Clone, Debug)]
pub struct RuntimeTelemetry {
    config: TelemetryConfig,
    state: Arc<Mutex<TelemetrySnapshot>>,
}
impl Default for RuntimeTelemetry {
    fn default() -> Self {
        Self::new(TelemetryConfig::default()).expect("default telemetry config is valid")
    }
}
impl RuntimeTelemetry {
    pub fn new(config: TelemetryConfig) -> Result<Self, TelemetryError> {
        if !config.ewma_alpha.is_finite() || config.ewma_alpha <= 0.0 || config.ewma_alpha > 1.0 {
            return Err(TelemetryError::InvalidEwmaAlpha);
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(TelemetrySnapshot::default())),
        })
    }

    /// Records a request that did not produce a successful completion.
    pub fn record_failed_request(&self, cancelled: bool) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if cancelled {
            state.cancelled_requests = state.cancelled_requests.saturating_add(1);
        } else {
            state.failed_requests = state.failed_requests.saturating_add(1);
        }
    }

    pub fn record_request(&self, observation: RequestObservation) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.completed_requests = state.completed_requests.saturating_add(1);
        state.prompt_tokens_total = state
            .prompt_tokens_total
            .saturating_add(observation.prompt_tokens);
        state.generated_tokens_total = state
            .generated_tokens_total
            .saturating_add(observation.generated_tokens);
        update_ewma(
            &mut state.queue_wait_ms_ewma,
            observation.queue_wait.as_secs_f64() * 1000.0,
            self.config.ewma_alpha,
        );
        if let Some(ttft) = observation.time_to_first_token {
            update_ewma(
                &mut state.time_to_first_token_ms_ewma,
                ttft.as_secs_f64() * 1000.0,
                self.config.ewma_alpha,
            );
        }
        if !observation.prefill_duration.is_zero() {
            let tps = observation.prompt_tokens as f64 / observation.prefill_duration.as_secs_f64();
            update_ewma(
                &mut state.prefill_tokens_per_second_ewma,
                tps,
                self.config.ewma_alpha,
            );
        }
        if !observation.decode_duration.is_zero() {
            let tps =
                observation.generated_tokens as f64 / observation.decode_duration.as_secs_f64();
            update_ewma(
                &mut state.decode_tokens_per_second_ewma,
                tps,
                self.config.ewma_alpha,
            );
        }
    }

    /// Updates GPU-wide memory gauges without overwriting KV or host telemetry.
    pub fn record_gpu_memory_observation(
        &self,
        used_bytes: u64,
        total_bytes: u64,
        free_bytes: u64,
    ) -> bool {
        if used_bytes > total_bytes || free_bytes > total_bytes {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.device_vram_used_bytes = used_bytes;
        state.device_vram_total_bytes = Some(total_bytes);
        state.device_vram_free_bytes = Some(free_bytes);
        true
    }

    /// Records only explicitly reported model-weight bytes; unknown units remain unknown.
    pub fn record_model_weight_bytes(&self, bytes: Option<u64>) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .model_weight_bytes = bytes;
    }

    /// Gauges are replaced by the latest backend observation; counters are cumulative.
    pub fn record_backend(&self, observation: BackendObservation) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.host_working_set_bytes = observation.host_working_set_bytes;
        state.host_committed_bytes = observation.host_committed_bytes;
        state.pinned_host_bytes = observation.pinned_host_bytes;
        state.device_vram_used_bytes = observation.device_vram_used_bytes;
        state.device_vram_total_bytes = observation.device_vram_total_bytes;
        state.device_vram_free_bytes = observation.device_vram_free_bytes;
        state.model_weight_bytes = observation.model_weight_bytes;
        state.kv_host_bytes = observation.kv_host_bytes;
        state.kv_device_bytes = observation.kv_device_bytes;
        state.kv_cache_capacity_bytes = observation.kv_cache_capacity_bytes;
        state.kv_cache_occupied_bytes_estimate = observation.kv_cache_occupied_bytes_estimate;
        state.kv_cache_occupied_cells = observation.kv_cache_occupied_cells;
        state.kv_cache_total_cells = observation.kv_cache_total_cells;
        state.kv_cache_active_sequences = observation.kv_cache_active_sequences;
        state.kv_cache_resident_sequences = observation.kv_cache_resident_sequences;
        state.transfer_host_to_device_bytes_total = state
            .transfer_host_to_device_bytes_total
            .saturating_add(observation.transfer_host_to_device_bytes);
        state.transfer_device_to_host_bytes_total = state
            .transfer_device_to_host_bytes_total
            .saturating_add(observation.transfer_device_to_host_bytes);
        state.expert_cache_hits_total = state
            .expert_cache_hits_total
            .saturating_add(observation.expert_cache_hits);
        state.expert_cache_misses_total = state
            .expert_cache_misses_total
            .saturating_add(observation.expert_cache_misses);
    }

    /// Records allocator-reported KV capacity and occupancy without overwriting
    /// unrelated host/device memory gauges.
    pub fn record_kv_cache_observation(
        &self,
        capacity_bytes: u64,
        occupied_bytes_estimate: u64,
        occupied_cells: u64,
        total_cells: u64,
        active_sequences: Option<u64>,
        resident_sequences: Option<u64>,
    ) -> bool {
        if occupied_bytes_estimate > capacity_bytes || occupied_cells > total_cells {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.kv_cache_capacity_bytes = capacity_bytes;
        state.kv_cache_occupied_bytes_estimate = occupied_bytes_estimate;
        state.kv_cache_occupied_cells = occupied_cells;
        state.kv_cache_total_cells = total_cells;
        if let Some(active_sequences) = active_sequences {
            state.kv_cache_active_sequences = active_sequences;
        }
        if let Some(resident_sequences) = resident_sequences {
            state.kv_cache_resident_sequences = resident_sequences;
        }
        true
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        *self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn update_ewma(current: &mut Option<f64>, sample: f64, alpha: f64) {
    if !sample.is_finite() || sample < 0.0 {
        return;
    }
    *current = Some(match *current {
        Some(previous) => alpha * sample + (1.0 - alpha) * previous,
        None => sample,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_rates_and_latency_use_ewma() {
        let telemetry = RuntimeTelemetry::new(TelemetryConfig { ewma_alpha: 0.5 }).unwrap();
        telemetry.record_request(RequestObservation {
            queue_wait: Duration::from_millis(10),
            time_to_first_token: Some(Duration::from_millis(100)),
            prompt_tokens: 100,
            prefill_duration: Duration::from_secs(2),
            generated_tokens: 50,
            decode_duration: Duration::from_secs(1),
        });
        telemetry.record_request(RequestObservation {
            queue_wait: Duration::from_millis(20),
            time_to_first_token: Some(Duration::from_millis(200)),
            prompt_tokens: 200,
            prefill_duration: Duration::from_secs(2),
            generated_tokens: 100,
            decode_duration: Duration::from_secs(2),
        });
        let s = telemetry.snapshot();
        assert_eq!(s.completed_requests, 2);
        assert_eq!(s.prompt_tokens_total, 300);
        assert_eq!(s.generated_tokens_total, 150);
        assert_eq!(s.queue_wait_ms_ewma, Some(15.0));
        assert_eq!(s.time_to_first_token_ms_ewma, Some(150.0));
        assert_eq!(s.prefill_tokens_per_second_ewma, Some(75.0));
        assert_eq!(s.decode_tokens_per_second_ewma, Some(50.0));
    }

    #[test]
    fn backend_gauges_replace_and_counters_accumulate() {
        let telemetry = RuntimeTelemetry::default();
        telemetry.record_backend(BackendObservation {
            host_working_set_bytes: 100,
            device_vram_used_bytes: 200,
            transfer_host_to_device_bytes: 50,
            expert_cache_hits: 3,
            ..Default::default()
        });
        telemetry.record_backend(BackendObservation {
            host_working_set_bytes: 120,
            device_vram_used_bytes: 180,
            transfer_host_to_device_bytes: 25,
            expert_cache_misses: 2,
            ..Default::default()
        });
        let s = telemetry.snapshot();
        assert_eq!(s.host_working_set_bytes, 120);
        assert_eq!(s.device_vram_used_bytes, 180);
        assert_eq!(s.transfer_host_to_device_bytes_total, 75);
        assert_eq!(s.expert_cache_hits_total, 3);
        assert_eq!(s.expert_cache_misses_total, 2);
    }

    #[test]
    fn zero_duration_samples_do_not_produce_infinite_rates() {
        let telemetry = RuntimeTelemetry::default();
        telemetry.record_request(RequestObservation {
            prompt_tokens: 10,
            generated_tokens: 5,
            ..Default::default()
        });
        let s = telemetry.snapshot();
        assert_eq!(s.prefill_tokens_per_second_ewma, None);
        assert_eq!(s.decode_tokens_per_second_ewma, None);
    }

    #[test]
    fn failed_and_cancelled_requests_are_counted_separately() {
        let telemetry = RuntimeTelemetry::default();
        telemetry.record_failed_request(false);
        telemetry.record_failed_request(true);
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.completed_requests, 0);
        assert_eq!(snapshot.failed_requests, 1);
        assert_eq!(snapshot.cancelled_requests, 1);
    }

    #[test]
    fn gpu_and_model_weight_memory_gauges_are_exposed_without_estimation() {
        let telemetry = RuntimeTelemetry::default();
        telemetry.record_backend(BackendObservation {
            device_vram_used_bytes: 7 * 1024 * 1024,
            device_vram_total_bytes: Some(12 * 1024 * 1024),
            device_vram_free_bytes: Some(5 * 1024 * 1024),
            model_weight_bytes: Some(4 * 1024 * 1024),
            ..Default::default()
        });
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.device_vram_used_bytes, 7 * 1024 * 1024);
        assert_eq!(snapshot.device_vram_total_bytes, Some(12 * 1024 * 1024));
        assert_eq!(snapshot.device_vram_free_bytes, Some(5 * 1024 * 1024));
        assert_eq!(snapshot.model_weight_bytes, Some(4 * 1024 * 1024));
        assert_eq!(snapshot.device_vram_total_bytes, Some(12 * 1024 * 1024));
        assert_eq!(snapshot.model_weight_bytes, Some(4 * 1024 * 1024));
    }

    #[test]
    fn gpu_memory_updates_do_not_clobber_kv_gauges_and_reject_invalid_samples() {
        let telemetry = RuntimeTelemetry::default();
        assert!(telemetry.record_kv_cache_observation(10_000, 4_000, 4, 10, Some(2), Some(3)));
        assert!(telemetry.record_gpu_memory_observation(8_000, 12_000, 4_000));
        telemetry.record_model_weight_bytes(Some(3_000));
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.device_vram_used_bytes, 8_000);
        assert_eq!(snapshot.device_vram_total_bytes, Some(12_000));
        assert_eq!(snapshot.device_vram_free_bytes, Some(4_000));
        assert_eq!(snapshot.model_weight_bytes, Some(3_000));
        assert_eq!(snapshot.kv_cache_capacity_bytes, 10_000);
        assert_eq!(snapshot.kv_cache_occupied_bytes_estimate, 4_000);
        assert_eq!(snapshot.kv_cache_active_sequences, 2);
        assert!(!telemetry.record_gpu_memory_observation(13_000, 12_000, 0));
        assert_eq!(telemetry.snapshot().device_vram_used_bytes, 8_000);
    }

    #[test]
    fn kv_allocator_observations_update_without_clobbering_other_gauges() {
        let telemetry = RuntimeTelemetry::default();
        telemetry.record_backend(BackendObservation {
            device_vram_used_bytes: 9_000,
            host_working_set_bytes: 4_000,
            ..Default::default()
        });
        assert!(telemetry.record_kv_cache_observation(8_192, 4_096, 12, 32, Some(2), Some(3),));
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.device_vram_used_bytes, 9_000);
        assert_eq!(snapshot.host_working_set_bytes, 4_000);
        assert_eq!(snapshot.kv_cache_capacity_bytes, 8_192);
        assert_eq!(snapshot.kv_cache_occupied_bytes_estimate, 4_096);
        assert_eq!(snapshot.kv_cache_occupied_cells, 12);
        assert_eq!(snapshot.kv_cache_total_cells, 32);
        assert_eq!(snapshot.kv_cache_active_sequences, 2);
        assert_eq!(snapshot.kv_cache_resident_sequences, 3);
        assert!(!telemetry.record_kv_cache_observation(8_192, 9_000, 12, 32, None, None,));
    }

    #[test]
    fn invalid_alpha_is_rejected() {
        assert_eq!(
            RuntimeTelemetry::new(TelemetryConfig {
                ewma_alpha: f64::NAN
            })
            .unwrap_err(),
            TelemetryError::InvalidEwmaAlpha
        );
    }
}
