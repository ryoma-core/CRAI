-- PostgreSQL becomes the transactional source of truth only after
-- domain repositories are ported and the SQLite importer is verified.
-- These schemas establish bounded-context ownership without moving live data.
CREATE SCHEMA IF NOT EXISTS user_domain;
CREATE SCHEMA IF NOT EXISTS agent;
CREATE SCHEMA IF NOT EXISTS runtime;
CREATE SCHEMA IF NOT EXISTS evidence;
CREATE SCHEMA IF NOT EXISTS knowledge;
CREATE SCHEMA IF NOT EXISTS telemetry;

CREATE TABLE IF NOT EXISTS runtime.migration_checkpoints (
    migration_key TEXT PRIMARY KEY,
    source_database TEXT NOT NULL,
    last_source_key TEXT,
    rows_copied BIGINT NOT NULL DEFAULT 0 CHECK (rows_copied >= 0),
    checksum_sha256 TEXT,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'completed', 'failed')),
    started_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at TIMESTAMPTZ,
    last_error TEXT
);
CREATE INDEX IF NOT EXISTS idx_migration_checkpoints_status
    ON runtime.migration_checkpoints(status, updated_at);

CREATE TABLE IF NOT EXISTS runtime.outbox_events (
    event_id TEXT PRIMARY KEY,
    aggregate_type TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    processed_at TIMESTAMPTZ,
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    last_error TEXT,
    lease_owner TEXT,
    lease_expires_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_outbox_pending
    ON runtime.outbox_events(available_at, created_at)
    WHERE processed_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_outbox_aggregate
    ON runtime.outbox_events(aggregate_type, aggregate_id, created_at);
