-- Durable control plane for resumable SQLite table imports and parity checks.
CREATE TABLE IF NOT EXISTS runtime.migration_table_runs (
    migration_key TEXT PRIMARY KEY,
    source_database TEXT NOT NULL CHECK (source_database IN ('user', 'agent')),
    source_table TEXT NOT NULL,
    target_schema TEXT NOT NULL CHECK (
        target_schema IN ('user_domain', 'agent', 'runtime', 'evidence', 'knowledge', 'telemetry')
    ),
    target_table TEXT NOT NULL,
    import_mode TEXT NOT NULL CHECK (
        import_mode IN ('copy', 'rebuild', 'exclude', 'provenance_only')
    ),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'validating', 'completed', 'failed', 'blocked')),
    source_fingerprint TEXT NOT NULL,
    rows_read BIGINT NOT NULL DEFAULT 0 CHECK (rows_read >= 0),
    rows_written BIGINT NOT NULL DEFAULT 0 CHECK (rows_written >= 0),
    last_source_key JSONB,
    started_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at TIMESTAMPTZ,
    last_error TEXT,
    UNIQUE (source_database, source_table),
    FOREIGN KEY (source_database, source_table)
        REFERENCES runtime.sqlite_source_catalog(source_database, table_name)
        ON UPDATE CASCADE ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_migration_table_runs_status
    ON runtime.migration_table_runs(status, updated_at);

CREATE TABLE IF NOT EXISTS runtime.migration_batch_ledger (
    batch_id BIGSERIAL PRIMARY KEY,
    migration_key TEXT NOT NULL REFERENCES runtime.migration_table_runs(migration_key)
        ON DELETE RESTRICT,
    batch_number BIGINT NOT NULL CHECK (batch_number > 0),
    first_source_key JSONB,
    last_source_key JSONB,
    rows_read BIGINT NOT NULL CHECK (rows_read >= 0),
    rows_written BIGINT NOT NULL CHECK (rows_written >= 0),
    source_checksum_sha256 TEXT,
    target_checksum_sha256 TEXT,
    status TEXT NOT NULL CHECK (status IN ('committed', 'validated', 'failed')),
    committed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (migration_key, batch_number)
);
CREATE INDEX IF NOT EXISTS idx_migration_batch_ledger_key
    ON runtime.migration_batch_ledger(migration_key, batch_number);

CREATE TABLE IF NOT EXISTS runtime.migration_validation_results (
    validation_id BIGSERIAL PRIMARY KEY,
    migration_key TEXT NOT NULL REFERENCES runtime.migration_table_runs(migration_key)
        ON DELETE RESTRICT,
    validation_type TEXT NOT NULL CHECK (
        validation_type IN ('row_count', 'checksum', 'primary_key', 'foreign_key', 'sample', 'schema')
    ),
    status TEXT NOT NULL CHECK (status IN ('passed', 'failed', 'inconclusive')),
    source_value JSONB,
    target_value JSONB,
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    validated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_migration_validation_key
    ON runtime.migration_validation_results(migration_key, validated_at DESC);

COMMENT ON TABLE runtime.migration_table_runs IS
    'Approved per-table import execution state; only explicitly reviewed source contracts may be registered.';
COMMENT ON TABLE runtime.migration_batch_ledger IS
    'Immutable record of committed import batches and their source/target checksums.';
COMMENT ON TABLE runtime.migration_validation_results IS
    'Append-only parity evidence for table import validation.';
