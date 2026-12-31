-- Domain migration control plane. This does not switch application traffic.
CREATE SCHEMA IF NOT EXISTS agent;
CREATE SCHEMA IF NOT EXISTS runtime;
CREATE SCHEMA IF NOT EXISTS knowledge;
CREATE SCHEMA IF NOT EXISTS telemetry;

CREATE TABLE IF NOT EXISTS runtime.domain_migration_state (
    domain TEXT PRIMARY KEY CHECK (domain IN ('user','agent','runtime','evidence','knowledge','telemetry')),
    source_instance TEXT NOT NULL,
    source_revision BIGINT NOT NULL DEFAULT 0,
    imported_revision BIGINT NOT NULL DEFAULT 0,
    source_row_count BIGINT NOT NULL DEFAULT 0,
    target_row_count BIGINT NOT NULL DEFAULT 0,
    source_digest TEXT,
    target_digest TEXT,
    parity_verified_at TIMESTAMPTZ,
    writes_frozen_at TIMESTAMPTZ,
    cutover_approved_at TIMESTAMPTZ,
    rollback_window_until TIMESTAMPTZ,
    status TEXT NOT NULL DEFAULT 'shadow'
        CHECK (status IN ('shadow','importing','parity_failed','parity_verified','frozen','cutover','rollback')),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (imported_revision <= source_revision OR source_revision = 0)
);

CREATE TABLE IF NOT EXISTS runtime.domain_outbox (
    event_id TEXT PRIMARY KEY,
    domain TEXT NOT NULL CHECK (domain IN ('user','agent','runtime','evidence','knowledge','telemetry')),
    aggregate_type TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 1,
    payload JSONB NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    source_revision BIGINT NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    attempt_count INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 12,
    lease_owner TEXT,
    lease_expires_at TIMESTAMPTZ,
    processed_at TIMESTAMPTZ,
    dead_lettered_at TIMESTAMPTZ,
    last_error TEXT
);
CREATE INDEX IF NOT EXISTS idx_domain_outbox_ready
    ON runtime.domain_outbox(domain,available_at,occurred_at,event_id)
    WHERE processed_at IS NULL AND dead_lettered_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_domain_outbox_expired
    ON runtime.domain_outbox(lease_expires_at)
    WHERE processed_at IS NULL AND dead_lettered_at IS NULL;

CREATE TABLE IF NOT EXISTS runtime.domain_outbox_deliveries (
    event_id TEXT NOT NULL REFERENCES runtime.domain_outbox(event_id) ON DELETE CASCADE,
    consumer TEXT NOT NULL,
    delivered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    result_digest TEXT,
    PRIMARY KEY(event_id,consumer)
);

CREATE TABLE IF NOT EXISTS runtime.domain_cutover_audit (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('freeze','approve','cutover','rollback','unfreeze')),
    actor TEXT NOT NULL,
    reason TEXT NOT NULL,
    source_digest TEXT,
    target_digest TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
