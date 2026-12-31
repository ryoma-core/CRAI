-- A completed generation represents one full, atomic inventory of a SQLite source.
-- Catalog rows are pruned only after every table and object in that source was inspected.
CREATE TABLE IF NOT EXISTS runtime.sqlite_inventory_runs (
    generation BIGSERIAL PRIMARY KEY,
    source_database TEXT NOT NULL CHECK (source_database IN ('user', 'agent')),
    table_count BIGINT NOT NULL CHECK (table_count >= 0),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed')),
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_sqlite_inventory_runs_source
    ON runtime.sqlite_inventory_runs(source_database, generation DESC);

ALTER TABLE runtime.sqlite_source_catalog
    ADD COLUMN IF NOT EXISTS inventory_generation BIGINT
        REFERENCES runtime.sqlite_inventory_runs(generation);
ALTER TABLE runtime.sqlite_source_objects
    ADD COLUMN IF NOT EXISTS inventory_generation BIGINT
        REFERENCES runtime.sqlite_inventory_runs(generation);
