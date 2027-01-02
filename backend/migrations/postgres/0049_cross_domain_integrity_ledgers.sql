-- PostgreSQL-native cross-domain event ledger and project execution audit.
-- Writers serialize per project inside the caller-owned transaction.
CREATE TABLE IF NOT EXISTS runtime.cross_system_events (
    id TEXT PRIMARY KEY,
    ledger_sequence BIGSERIAL UNIQUE,
    project_id TEXT NOT NULL,
    source TEXT NOT NULL,
    event_type TEXT NOT NULL,
    external_event_id TEXT NOT NULL,
    correlation_id TEXT,
    actor TEXT NOT NULL,
    occurred_at_unix BIGINT NOT NULL CHECK (occurred_at_unix >= 0),
    payload_json JSONB NOT NULL,
    evidence_refs_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    payload_sha256 TEXT NOT NULL CHECK (length(payload_sha256) = 64),
    previous_hash TEXT,
    event_hash TEXT NOT NULL,
    received_at_unix BIGINT NOT NULL CHECK (received_at_unix >= 0),
    UNIQUE(project_id, source, external_event_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_cross_system_events_project_order
    ON runtime.cross_system_events(project_id, ledger_sequence);
CREATE INDEX IF NOT EXISTS idx_pg_cross_system_events_correlation
    ON runtime.cross_system_events(project_id, correlation_id)
    WHERE correlation_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS runtime.project_execution_audit (
    id TEXT PRIMARY KEY,
    ledger_sequence BIGSERIAL UNIQUE,
    project_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    resource_id TEXT,
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    details_json JSONB NOT NULL,
    previous_hash TEXT,
    event_hash TEXT NOT NULL,
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0)
);
CREATE INDEX IF NOT EXISTS idx_pg_project_execution_audit_project_order
    ON runtime.project_execution_audit(project_id, ledger_sequence);
