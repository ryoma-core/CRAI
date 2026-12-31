-- Native Runtime and per-layer MoE telemetry history.
CREATE TABLE IF NOT EXISTS telemetry.native_runtime_telemetry (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,runtime_instance_id TEXT NOT NULL,
 model_fingerprint TEXT NOT NULL,process_id BIGINT NOT NULL CHECK(process_id>0),
 observed_at_unix_ms BIGINT NOT NULL CHECK(observed_at_unix_ms>0),
 kv_capacity_bytes BIGINT,kv_used_bytes BIGINT,kv_occupied_cells BIGINT,kv_total_cells BIGINT,
 kv_type_k TEXT,kv_type_v TEXT,moe_cache_capacity_bytes BIGINT,moe_cache_resident_bytes BIGINT,
 moe_cache_hits BIGINT,moe_cache_misses BIGINT,moe_cache_evictions BIGINT,moe_cpu_fallbacks BIGINT,
 moe_transfer_bytes BIGINT,moe_transfer_duration_us BIGINT,moe_prefetch_hits BIGINT,moe_prefetch_misses BIGINT,
 layer_count BIGINT NOT NULL DEFAULT 0,created_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,runtime_instance_id,observed_at_unix_ms),
 CHECK(kv_used_bytes IS NULL OR kv_capacity_bytes IS NULL OR kv_used_bytes<=kv_capacity_bytes),
 CHECK(kv_occupied_cells IS NULL OR kv_total_cells IS NULL OR kv_occupied_cells<=kv_total_cells),
 CHECK(moe_cache_resident_bytes IS NULL OR moe_cache_capacity_bytes IS NULL OR moe_cache_resident_bytes<=moe_cache_capacity_bytes)
);
CREATE INDEX IF NOT EXISTS idx_pg_native_runtime_telemetry_history ON telemetry.native_runtime_telemetry(project_id,observed_at_unix_ms DESC);
CREATE TABLE IF NOT EXISTS telemetry.native_moe_layer_telemetry (
 telemetry_id TEXT NOT NULL REFERENCES telemetry.native_runtime_telemetry(id) ON DELETE CASCADE,
 layer_index BIGINT NOT NULL CHECK(layer_index>=0),expert_count BIGINT NOT NULL CHECK(expert_count>=0),
 resident_expert_count BIGINT NOT NULL CHECK(resident_expert_count BETWEEN 0 AND expert_count),
 invocation_count BIGINT NOT NULL CHECK(invocation_count>=0),cache_hit_count BIGINT NOT NULL CHECK(cache_hit_count>=0),
 cache_miss_count BIGINT NOT NULL CHECK(cache_miss_count>=0),eviction_count BIGINT NOT NULL CHECK(eviction_count>=0),
 transfer_bytes BIGINT NOT NULL CHECK(transfer_bytes>=0),transfer_duration_us BIGINT NOT NULL CHECK(transfer_duration_us>=0),
 cpu_fallback_count BIGINT NOT NULL CHECK(cpu_fallback_count>=0),PRIMARY KEY(telemetry_id,layer_index)
);
