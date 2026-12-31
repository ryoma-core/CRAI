ALTER TABLE runtime.sqlite_source_catalog
    ADD COLUMN IF NOT EXISTS foreign_keys JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN IF NOT EXISTS indexes JSONB NOT NULL DEFAULT '[]'::jsonb;

COMMENT ON COLUMN runtime.sqlite_source_catalog.foreign_keys IS
    'SQLite PRAGMA foreign_key_list metadata captured without modifying the source database.';
COMMENT ON COLUMN runtime.sqlite_source_catalog.indexes IS
    'SQLite index_list/index_info metadata captured without modifying the source database.';
