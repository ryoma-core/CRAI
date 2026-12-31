ALTER TABLE runtime.sqlite_source_catalog
    ADD COLUMN IF NOT EXISTS table_definition TEXT,
    ADD COLUMN IF NOT EXISTS table_options JSONB NOT NULL DEFAULT '{}'::jsonb;

COMMENT ON COLUMN runtime.sqlite_source_catalog.table_definition IS
    'Original SQLite CREATE TABLE SQL, retained for exact migration review.';
COMMENT ON COLUMN runtime.sqlite_source_catalog.table_options IS
    'SQLite table options such as WITHOUT ROWID and STRICT.';
