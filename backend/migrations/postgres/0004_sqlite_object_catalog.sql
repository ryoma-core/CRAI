CREATE TABLE IF NOT EXISTS runtime.sqlite_source_objects (
    source_database TEXT NOT NULL CHECK (source_database IN ('user', 'agent')),
    object_type TEXT NOT NULL CHECK (object_type IN ('view', 'trigger')),
    object_name TEXT NOT NULL,
    table_name TEXT NOT NULL,
    definition TEXT,
    discovered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (source_database, object_type, object_name)
);
CREATE INDEX IF NOT EXISTS idx_sqlite_source_objects_table
    ON runtime.sqlite_source_objects(source_database, table_name, object_type);
