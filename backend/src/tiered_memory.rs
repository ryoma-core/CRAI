//! Conservative tiered model-weight placement planning.
//!
//! This module does not allocate memory or change llama.cpp placement. It
//! computes a transparent plan from explicitly configured capacities so the
//! runtime can reject impossible budgets before attempting a model load.

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TieredMemoryConfig {
    pub model_weights_mib: Option<u64>,
    pub gpu_available_mib: Option<u64>,
    pub system_ram_available_mib: Option<u64>,
    pub nvme_cache_budget_mib: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TieredMemoryPlan {
    pub model_weights_mib: Option<u64>,
    pub gpu_resident_mib: Option<u64>,
    pub system_ram_backed_mib: Option<u64>,
    pub nvme_backed_mib: Option<u64>,
    pub unplaced_mib: Option<u64>,
    pub gpu_capacity_mib: Option<u64>,
    pub system_ram_capacity_mib: Option<u64>,
    pub nvme_cache_budget_mib: u64,
    pub status: &'static str,
    pub execution_mode: &'static str,
}

impl TieredMemoryConfig {
    /// Read explicitly configured capacities. Live free VRAM is a device-wide
    /// sample and is treated as an upper bound, not a reservation.
    pub fn from_environment(
        live_free_vram_mib: Option<u64>,
        kv_cache_mib: Option<u64>,
        compute_buffer_mib: Option<u64>,
        moe_cache_mib: u64,
        model_weights_override_mib: Option<u64>,
    ) -> Self {
        let gpu_total = env_mib("CRAI_VRAM_TOTAL_MIB");
        let gpu_reserve = env_mib("CRAI_VRAM_RESERVE_MIB").unwrap_or(1024);
        let gpu_base = live_free_vram_mib.or(gpu_total);
        // Unknown KV sizing must not be treated as zero: doing so could report
        // a false fit and encourage an unsafe model load.
        let gpu_available_mib = available_gpu_for_weights_mib(
            gpu_base,
            gpu_reserve,
            kv_cache_mib,
            compute_buffer_mib,
            moe_cache_mib,
        );

        let ram_total = env_mib("CRAI_SYSTEM_RAM_TOTAL_MIB");
        let ram_available = env_mib("CRAI_SYSTEM_RAM_AVAILABLE_MIB")
            .or_else(query_available_system_ram_mib)
            .or(ram_total);
        let ram_reserve = env_mib("CRAI_SYSTEM_RAM_RESERVE_MIB").unwrap_or(4096);
        let system_ram_available_mib =
            ram_available.map(|available| available.saturating_sub(ram_reserve));

        let model_weights_mib = model_weights_override_mib
            .filter(|value| *value > 0)
            .or_else(|| env_mib("CRAI_MODEL_WEIGHTS_MIB").filter(|value| *value > 0))
            .or_else(|| {
                env_bytes("CRAI_MODEL_WEIGHTS_BYTES")
                    .and_then(|bytes| bytes.checked_add(1024 * 1024 - 1))
                    .map(|bytes| bytes / (1024 * 1024))
                    .filter(|value| *value > 0)
            });

        Self {
            model_weights_mib,
            gpu_available_mib,
            system_ram_available_mib,
            nvme_cache_budget_mib: env_mib("CRAI_NVME_CACHE_BUDGET_MIB").unwrap_or(0),
        }
    }
}

impl TieredMemoryPlan {
    pub fn calculate(config: TieredMemoryConfig) -> Self {
        let (Some(weights), Some(gpu_capacity), Some(ram_capacity)) = (
            config.model_weights_mib,
            config.gpu_available_mib,
            config.system_ram_available_mib,
        ) else {
            return Self {
                model_weights_mib: config.model_weights_mib,
                gpu_resident_mib: None,
                system_ram_backed_mib: None,
                nvme_backed_mib: None,
                unplaced_mib: None,
                gpu_capacity_mib: config.gpu_available_mib,
                system_ram_capacity_mib: config.system_ram_available_mib,
                nvme_cache_budget_mib: config.nvme_cache_budget_mib,
                status: "unknown",
                execution_mode: "insufficient_telemetry",
            };
        };

        let gpu = weights.min(gpu_capacity);
        let after_gpu = weights - gpu;
        let ram = after_gpu.min(ram_capacity);
        let after_ram = after_gpu - ram;
        let nvme = after_ram.min(config.nvme_cache_budget_mib);
        let unplaced = after_ram - nvme;

        let (status, execution_mode) = if unplaced > 0 {
            ("insufficient_capacity", "cannot_fit_configured_tiers")
        } else if nvme > 0 {
            ("planned", "nvme_backed_offload")
        } else if ram > 0 {
            ("planned", "system_ram_offload")
        } else {
            ("planned", "gpu_resident")
        };

        Self {
            model_weights_mib: Some(weights),
            gpu_resident_mib: Some(gpu),
            system_ram_backed_mib: Some(ram),
            nvme_backed_mib: Some(nvme),
            unplaced_mib: Some(unplaced),
            gpu_capacity_mib: Some(gpu_capacity),
            system_ram_capacity_mib: Some(ram_capacity),
            nvme_cache_budget_mib: config.nvme_cache_budget_mib,
            status,
            execution_mode,
        }
    }

    pub fn as_json(&self) -> Value {
        json!({
            "source": "configured_capacity_plan_not_live_allocator_residency",
            "model_weights_mib": self.model_weights_mib,
            "gpu_weight_placement_planned_mib": self.gpu_resident_mib,
            "system_ram_weight_placement_planned_mib": self.system_ram_backed_mib,
            "file_backed_weight_placement_planned_mib": self.nvme_backed_mib,
            "unplaced_weight_mib": self.unplaced_mib,
            "gpu_weight_capacity_mib": self.gpu_capacity_mib,
            "system_ram_weight_capacity_mib": self.system_ram_capacity_mib,
            "file_backed_cache_budget_mib": self.nvme_cache_budget_mib,
            "status": self.status,
            "recommended_mode": self.execution_mode,
            "limitations": [
                "This is a placement estimate only; it does not allocate, migrate, pin, or prefetch model weights",
                "GPU free memory is device-wide, includes current process allocations, and may change before model loading",
                "The planner does not estimate memory that would be reclaimed by unloading the currently active model",
                "System RAM and NVMe capacities must be explicitly configured",
                "Actual llama.cpp offload behavior depends on backend, model format, GPU layer settings, and runtime build"
            ]
        })
    }
}

#[cfg(target_os = "windows")]
fn query_available_system_ram_mib() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_physical: u64,
        available_physical: u64,
        total_page_file: u64,
        available_page_file: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_physical: 0,
        available_physical: 0,
        total_page_file: 0,
        available_page_file: 0,
        total_virtual: 0,
        available_virtual: 0,
        available_extended_virtual: 0,
    };
    // GlobalMemoryStatusEx writes into the caller-owned, correctly sized
    // structure and does not retain the pointer.
    let succeeded = unsafe { GlobalMemoryStatusEx(&mut status) };
    if succeeded == 0 {
        return None;
    }
    Some(status.available_physical / (1024 * 1024))
}

#[cfg(target_os = "linux")]
fn query_available_system_ram_mib() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_mem_available_mib(&contents)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn query_available_system_ram_mib() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn parse_mem_available_mib(contents: &str) -> Option<u64> {
    let kib = contents.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() != "MemAvailable" {
            return None;
        }
        value.split_whitespace().next()?.parse::<u64>().ok()
    })?;
    Some(kib / 1024)
}

fn available_gpu_for_weights_mib(
    gpu_base_mib: Option<u64>,
    reserve_mib: u64,
    kv_cache_mib: Option<u64>,
    compute_buffer_mib: Option<u64>,
    moe_cache_mib: u64,
) -> Option<u64> {
    gpu_base_mib
        .zip(kv_cache_mib)
        .zip(compute_buffer_mib)
        .map(|((total, kv), compute)| {
            total
                .saturating_sub(reserve_mib)
                .saturating_sub(kv)
                .saturating_sub(compute)
                .saturating_sub(moe_cache_mib)
        })
}

fn env_mib(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

fn env_bytes(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(weights: u64, gpu: u64, ram: u64, nvme: u64) -> TieredMemoryConfig {
        TieredMemoryConfig {
            model_weights_mib: Some(weights),
            gpu_available_mib: Some(gpu),
            system_ram_available_mib: Some(ram),
            nvme_cache_budget_mib: nvme,
        }
    }

    #[test]
    fn gpu_weight_budget_reserves_kv_compute_and_moe_cache() {
        assert_eq!(
            available_gpu_for_weights_mib(Some(12_288), 1_024, Some(1_024), Some(512), 4_096),
            Some(5_632)
        );
    }

    #[test]
    fn gpu_weight_budget_is_unknown_when_kv_or_compute_size_is_unknown() {
        assert_eq!(
            available_gpu_for_weights_mib(Some(12_288), 1_024, None, Some(512), 0),
            None
        );
        assert_eq!(
            available_gpu_for_weights_mib(Some(12_288), 1_024, Some(512), None, 0),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_linux_mem_available_without_assuming_total_ram_is_free() {
        let contents = "MemTotal: 65536000 kB\nMemFree: 1024000 kB\nMemAvailable: 32768000 kB\n";
        assert_eq!(parse_mem_available_mib(contents), Some(32_000));
        assert_eq!(parse_mem_available_mib("MemTotal: 65536000 kB\n"), None);
    }

    #[test]
    fn keeps_weights_gpu_resident_when_they_fit() {
        let plan = TieredMemoryPlan::calculate(config(8_000, 10_000, 20_000, 0));
        assert_eq!(plan.gpu_resident_mib, Some(8_000));
        assert_eq!(plan.system_ram_backed_mib, Some(0));
        assert_eq!(plan.nvme_backed_mib, Some(0));
        assert_eq!(plan.unplaced_mib, Some(0));
        assert_eq!(plan.execution_mode, "gpu_resident");
    }

    #[test]
    fn spills_weights_to_system_ram_after_gpu_capacity_is_exhausted() {
        let plan = TieredMemoryPlan::calculate(config(20_000, 8_000, 16_000, 0));
        assert_eq!(plan.gpu_resident_mib, Some(8_000));
        assert_eq!(plan.system_ram_backed_mib, Some(12_000));
        assert_eq!(plan.unplaced_mib, Some(0));
        assert_eq!(plan.execution_mode, "system_ram_offload");
    }

    #[test]
    fn uses_nvme_only_after_gpu_and_system_ram() {
        let plan = TieredMemoryPlan::calculate(config(30_000, 8_000, 16_000, 8_000));
        assert_eq!(plan.gpu_resident_mib, Some(8_000));
        assert_eq!(plan.system_ram_backed_mib, Some(16_000));
        assert_eq!(plan.nvme_backed_mib, Some(6_000));
        assert_eq!(plan.unplaced_mib, Some(0));
        assert_eq!(plan.execution_mode, "nvme_backed_offload");
    }

    #[test]
    fn reports_unplaced_weights_instead_of_claiming_a_fit() {
        let plan = TieredMemoryPlan::calculate(config(40_000, 8_000, 16_000, 8_000));
        assert_eq!(plan.unplaced_mib, Some(8_000));
        assert_eq!(plan.status, "insufficient_capacity");
    }

    #[test]
    fn missing_capacity_is_unknown_not_zero_or_a_false_fit() {
        let plan = TieredMemoryPlan::calculate(TieredMemoryConfig {
            model_weights_mib: Some(100),
            gpu_available_mib: Some(100),
            system_ram_available_mib: None,
            nvme_cache_budget_mib: 0,
        });
        assert_eq!(plan.status, "unknown");
        assert_eq!(plan.gpu_resident_mib, None);
        assert_eq!(plan.unplaced_mib, None);
        assert_eq!(plan.gpu_capacity_mib, Some(100));
        assert_eq!(plan.system_ram_capacity_mib, None);
    }

    #[test]
    fn arithmetic_is_bounded_by_subtraction_and_never_underflows() {
        let plan = TieredMemoryPlan::calculate(config(u64::MAX, 1, 1, 1));
        assert_eq!(plan.unplaced_mib, Some(u64::MAX - 3));
    }
}
