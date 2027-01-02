-- Rust domain repositories bind these values as i64; keep PostgreSQL
-- parameter types aligned with the SQLx model to avoid INT8/INT4 mismatches.
ALTER TABLE agent.engineering_resource_policies
 ALTER COLUMN min_free_memory_mb TYPE BIGINT USING min_free_memory_mb::BIGINT;
