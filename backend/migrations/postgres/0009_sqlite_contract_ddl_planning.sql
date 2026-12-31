-- Complete the extracted index contract and expose deterministic migration planning.
CREATE OR REPLACE VIEW runtime.sqlite_contract_indexes AS
SELECT
    c.source_database,
    c.table_name,
    index_data->>'name' AS index_name,
    coalesce((index_data->>'unique')::boolean, false) AS is_unique,
    index_data->>'origin' AS origin,
    coalesce((index_data->>'partial')::boolean, false) AS is_partial,
    index_data->'columns' AS indexed_columns,
    c.inventory_generation,
    index_data->>'definition' AS index_definition
FROM runtime.sqlite_source_catalog c
CROSS JOIN LATERAL jsonb_array_elements(c.indexes) AS index_data;

-- SQLite's affinity rules are applied in their documented precedence order.
CREATE OR REPLACE VIEW runtime.sqlite_contract_type_mapping AS
SELECT
    source_database,
    table_name,
    column_name,
    declared_type,
    sqlite_affinity,
    CASE sqlite_affinity
        WHEN 'INTEGER' THEN 'BIGINT'
        WHEN 'TEXT' THEN 'TEXT'
        WHEN 'BLOB' THEN 'BYTEA'
        WHEN 'REAL' THEN 'DOUBLE PRECISION'
        ELSE NULL
    END AS postgres_type_candidate,
    CASE
        WHEN sqlite_affinity = 'NUMERIC' THEN 'review_required'
        WHEN hidden <> 0 THEN 'generated_column_review'
        ELSE 'candidate_only'
    END AS mapping_status,
    CASE
        WHEN sqlite_affinity = 'INTEGER' THEN 'SQLite INTEGER affinity; range and application semantics must be verified.'
        WHEN sqlite_affinity = 'TEXT' THEN 'SQLite TEXT affinity; encoding and length constraints require review.'
        WHEN sqlite_affinity = 'BLOB' THEN 'SQLite BLOB affinity; byte representation must be verified.'
        WHEN sqlite_affinity = 'REAL' THEN 'SQLite REAL affinity; floating-point precision semantics require review.'
        ELSE 'NUMERIC affinity is dynamic; inspect actual values and application serialization before mapping.'
    END AS mapping_reason,
    not_null,
    default_value,
    primary_key_order,
    hidden,
    schema_fingerprint,
    inventory_generation
FROM runtime.sqlite_contract_columns;

-- Defaults are retained verbatim and classified, never evaluated or rewritten.
CREATE OR REPLACE VIEW runtime.sqlite_contract_default_review AS
SELECT
    source_database,
    table_name,
    column_name,
    default_value,
    CASE
        WHEN default_value IS NULL THEN 'no_default'
        WHEN upper(btrim(default_value)) IN ('CURRENT_TIMESTAMP', 'CURRENT_DATE', 'CURRENT_TIME')
          OR default_value ~* '^(CURRENT_TIMESTAMP|CURRENT_DATE|CURRENT_TIME)\\s*\\('
          OR default_value ~* '^[A-Za-z_][A-Za-z0-9_]*\\s*\\('
          OR position('(' IN default_value) > 0
        THEN 'expression_review_required'
        ELSE 'literal_or_constant_review_required'
    END AS default_review_status,
    schema_fingerprint,
    inventory_generation
FROM runtime.sqlite_contract_columns;

-- A dependency depth is the longest path from a table to its referenced tables.
-- Sorting by ascending depth puts dependencies before their dependents.
CREATE OR REPLACE VIEW runtime.sqlite_contract_dependency_order AS
WITH RECURSIVE nodes AS (
    SELECT source_database, table_name
    FROM runtime.sqlite_source_catalog
), edges AS (
    SELECT DISTINCT source_database, dependent_table, dependency_table
    FROM runtime.sqlite_contract_dependencies
), walk AS (
    SELECT
        n.source_database,
        n.table_name AS start_table,
        n.table_name AS current_table,
        ARRAY[n.table_name]::TEXT[] AS path,
        0::integer AS depth,
        false AS has_cycle
    FROM nodes n
    UNION ALL
    SELECT
        w.source_database,
        w.start_table,
        e.dependency_table,
        w.path || e.dependency_table,
        w.depth + 1,
        e.dependency_table = ANY(w.path)
    FROM walk w
    JOIN edges e
      ON e.source_database = w.source_database
     AND e.dependent_table = w.current_table
    WHERE NOT w.has_cycle
      AND w.depth < 256
), table_depth AS (
    SELECT
        source_database,
        start_table AS table_name,
        max(depth) FILTER (WHERE NOT has_cycle) AS dependency_depth,
        bool_or(has_cycle) AS has_cycle
    FROM walk
    GROUP BY source_database, start_table
)
SELECT
    source_database,
    table_name,
    dependency_depth,
    has_cycle,
    CASE WHEN has_cycle THEN NULL
         ELSE row_number() OVER (
             PARTITION BY source_database, has_cycle
             ORDER BY dependency_depth ASC NULLS FIRST, table_name
         )
    END AS creation_order
FROM table_depth;

-- Human-readable column fragments are planning output only, not executable DDL.
CREATE OR REPLACE VIEW runtime.sqlite_contract_column_plan AS
SELECT
    source_database,
    table_name,
    column_name,
    CASE
        WHEN postgres_type_candidate IS NULL THEN NULL
        ELSE '"' || replace(column_name, '"', '""') || '" ' || postgres_type_candidate
    END AS candidate_column_fragment,
    mapping_status,
    mapping_reason,
    not_null,
    default_value,
    primary_key_order,
    hidden,
    schema_fingerprint,
    inventory_generation
FROM runtime.sqlite_contract_type_mapping;

