-- Relational projections over the captured SQLite contract JSON.
-- These views are read-only analysis surfaces; they do not generate target DDL.
CREATE OR REPLACE VIEW runtime.sqlite_contract_columns AS
SELECT
    c.source_database,
    c.table_name,
    column_data->>'name' AS column_name,
    column_data->>'declared_type' AS declared_type,
    CASE
        WHEN upper(coalesce(column_data->>'declared_type', '')) LIKE '%INT%' THEN 'INTEGER'
        WHEN upper(coalesce(column_data->>'declared_type', '')) LIKE '%CHAR%'
          OR upper(coalesce(column_data->>'declared_type', '')) LIKE '%CLOB%'
          OR upper(coalesce(column_data->>'declared_type', '')) LIKE '%TEXT%' THEN 'TEXT'
        WHEN upper(coalesce(column_data->>'declared_type', '')) LIKE '%BLOB%'
          OR btrim(coalesce(column_data->>'declared_type', '')) = '' THEN 'BLOB'
        WHEN upper(coalesce(column_data->>'declared_type', '')) LIKE '%REAL%'
          OR upper(coalesce(column_data->>'declared_type', '')) LIKE '%FLOA%'
          OR upper(coalesce(column_data->>'declared_type', '')) LIKE '%DOUB%' THEN 'REAL'
        ELSE 'NUMERIC'
    END AS sqlite_affinity,
    coalesce((column_data->>'not_null')::boolean, false) AS not_null,
    column_data->>'default_value' AS default_value,
    coalesce((column_data->>'primary_key_order')::integer, 0) AS primary_key_order,
    coalesce((column_data->>'hidden')::integer, 0) AS hidden,
    c.schema_fingerprint,
    c.inventory_generation
FROM runtime.sqlite_source_catalog c
CROSS JOIN LATERAL jsonb_array_elements(c.columns) AS column_data;

CREATE OR REPLACE VIEW runtime.sqlite_contract_foreign_keys AS
SELECT
    c.source_database,
    c.table_name,
    (fk_data->>'id')::integer AS constraint_id,
    (fk_data->>'sequence')::integer AS sequence,
    fk_data->>'from_column' AS from_column,
    fk_data->>'referenced_table' AS referenced_table,
    fk_data->>'to_column' AS to_column,
    fk_data->>'on_update' AS on_update,
    fk_data->>'on_delete' AS on_delete,
    fk_data->>'match' AS match_mode,
    c.inventory_generation
FROM runtime.sqlite_source_catalog c
CROSS JOIN LATERAL jsonb_array_elements(c.foreign_keys) AS fk_data;

CREATE OR REPLACE VIEW runtime.sqlite_contract_indexes AS
SELECT
    c.source_database,
    c.table_name,
    index_data->>'name' AS index_name,
    coalesce((index_data->>'unique')::boolean, false) AS is_unique,
    index_data->>'origin' AS origin,
    coalesce((index_data->>'partial')::boolean, false) AS is_partial,
    index_data->'columns' AS indexed_columns,
    c.inventory_generation
FROM runtime.sqlite_source_catalog c
CROSS JOIN LATERAL jsonb_array_elements(c.indexes) AS index_data;

CREATE OR REPLACE VIEW runtime.sqlite_contract_dependencies AS
SELECT DISTINCT
    source_database,
    table_name AS dependent_table,
    referenced_table AS dependency_table,
    on_delete,
    on_update,
    inventory_generation
FROM runtime.sqlite_contract_foreign_keys;

-- Human-reviewed decisions are intentionally separate from extracted facts.
CREATE TABLE IF NOT EXISTS runtime.sqlite_table_contract_reviews (
    source_database TEXT NOT NULL CHECK (source_database IN ('user', 'agent')),
    table_name TEXT NOT NULL,
    owner_schema TEXT CHECK (
        owner_schema IS NULL OR owner_schema IN
        ('user_domain', 'agent', 'runtime', 'evidence', 'knowledge', 'telemetry')
    ),
    ownership_status TEXT NOT NULL DEFAULT 'pending'
        CHECK (ownership_status IN ('pending', 'reviewed', 'rejected')),
    import_mode TEXT NOT NULL DEFAULT 'undecided'
        CHECK (import_mode IN ('undecided', 'copy', 'rebuild', 'exclude', 'provenance_only')),
    notes TEXT,
    reviewed_by TEXT,
    reviewed_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (source_database, table_name)
);
COMMENT ON TABLE runtime.sqlite_table_contract_reviews IS
    'Human decisions for SQLite-to-PostgreSQL table ownership and import policy; extraction never auto-approves a table.';
