CREATE TABLE IF NOT EXISTS runtime.sqlite_source_catalog (
    source_database TEXT NOT NULL CHECK (source_database IN ('user', 'agent')),
    table_name TEXT NOT NULL,
    columns JSONB NOT NULL,
    primary_key_columns JSONB NOT NULL DEFAULT '[]'::jsonb,
    row_count BIGINT,
    schema_fingerprint TEXT NOT NULL,
    discovered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    counted_at TIMESTAMPTZ,
    PRIMARY KEY (source_database, table_name)
);
CREATE INDEX IF NOT EXISTS idx_sqlite_source_catalog_discovered
    ON runtime.sqlite_source_catalog(discovered_at DESC);
