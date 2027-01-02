-- PostgreSQL-native deterministic projection checkpoints for cross-system and audit ledgers.
CREATE TABLE IF NOT EXISTS runtime.cross_system_projection_checkpoints (
    project_id TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL DEFAULT 2,
    last_ledger_sequence BIGINT NOT NULL DEFAULT 0,
    head_hash TEXT,
    source_counts_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    event_type_counts_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    event_count BIGINT NOT NULL DEFAULT 0,
    audit_last_ledger_sequence BIGINT NOT NULL DEFAULT 0,
    audit_head_hash TEXT,
    audit_event_count BIGINT NOT NULL DEFAULT 0,
    checkpoint_hash TEXT NOT NULL,
    verification_status TEXT NOT NULL CHECK (verification_status IN ('verified','incomplete','failed')),
    verification_errors JSONB NOT NULL DEFAULT '[]'::jsonb,
    updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_cross_system_projection_updated
    ON runtime.cross_system_projection_checkpoints(updated_at_unix DESC);
