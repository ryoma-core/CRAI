-- Reconstruct relational constraints and expose conservative DDL review signals.
-- Composite foreign keys are grouped by SQLite constraint id and ordered by seq.
CREATE OR REPLACE VIEW runtime.sqlite_contract_foreign_key_groups AS
SELECT
    source_database,
    table_name,
    constraint_id,
    referenced_table,
    jsonb_agg(
        jsonb_build_object(
            'sequence', sequence,
            'from_column', from_column,
            'to_column', to_column
        ) ORDER BY sequence
    ) AS column_pairs,
    max(on_update) AS on_update,
    max(on_delete) AS on_delete,
    max(match_mode) AS match_mode,
    inventory_generation
FROM runtime.sqlite_contract_foreign_keys
GROUP BY source_database, table_name, constraint_id, referenced_table, inventory_generation;

-- A directed edge means dependent_table has an FK to dependency_table.
-- The recursive walk stops when a node repeats, emitting each discovered cycle.
CREATE OR REPLACE VIEW runtime.sqlite_contract_dependency_cycles AS
WITH RECURSIVE edges AS (
    SELECT DISTINCT
        source_database,
        dependent_table,
        dependency_table
    FROM runtime.sqlite_contract_dependencies
), walk AS (
    SELECT
        source_database,
        dependent_table AS start_table,
        dependency_table AS current_table,
        ARRAY[dependent_table, dependency_table]::TEXT[] AS path,
        dependency_table = dependent_table AS is_cycle
    FROM edges
    UNION ALL
    SELECT
        w.source_database,
        w.start_table,
        e.dependency_table,
        w.path || e.dependency_table,
        e.dependency_table = ANY(w.path) AS is_cycle
    FROM walk w
    JOIN edges e
      ON e.source_database = w.source_database
     AND e.dependent_table = w.current_table
    WHERE NOT w.is_cycle
      AND cardinality(w.path) <= 256
)
SELECT DISTINCT
    source_database,
    start_table,
    current_table AS repeated_table,
    path
FROM walk
WHERE is_cycle;

-- Conservative flags only. A clear row is not proof that the table can be
-- migrated without reviewing SQL semantics and application serialization.
CREATE OR REPLACE VIEW runtime.sqlite_contract_ddl_readiness AS
WITH column_flags AS (
    SELECT
        source_database,
        table_name,
        bool_or(hidden <> 0) AS has_hidden_or_generated_columns,
        bool_or(sqlite_affinity = 'NUMERIC') AS has_numeric_affinity_columns,
        bool_or(declared_type = '') AS has_undeclared_type_columns
    FROM runtime.sqlite_contract_columns
    GROUP BY source_database, table_name
), index_flags AS (
    SELECT
        source_database,
        table_name,
        bool_or(is_partial) AS has_partial_indexes,
        bool_or(EXISTS (
            SELECT 1
            FROM jsonb_array_elements(indexed_columns) AS indexed_column
            WHERE indexed_column->>'column_name' IS NULL
        )) AS has_expression_or_unresolved_index_columns
    FROM runtime.sqlite_contract_indexes
    GROUP BY source_database, table_name
), fk_flags AS (
    SELECT source_database, table_name, count(*) AS foreign_key_count
    FROM runtime.sqlite_contract_foreign_key_groups
    GROUP BY source_database, table_name
)
SELECT
    c.source_database,
    c.table_name,
    coalesce(cf.has_hidden_or_generated_columns, false) AS has_hidden_or_generated_columns,
    coalesce(cf.has_numeric_affinity_columns, false) AS has_numeric_affinity_columns,
    coalesce(cf.has_undeclared_type_columns, false) AS has_undeclared_type_columns,
    coalesce(ix.has_partial_indexes, false) AS has_partial_indexes,
    coalesce(ix.has_expression_or_unresolved_index_columns, false)
        AS has_expression_or_unresolved_index_columns,
    coalesce(fk.foreign_key_count, 0) AS foreign_key_count,
    CASE
        WHEN coalesce(cf.has_hidden_or_generated_columns, false)
          OR coalesce(ix.has_partial_indexes, false)
          OR coalesce(ix.has_expression_or_unresolved_index_columns, false)
          OR coalesce(cf.has_numeric_affinity_columns, false)
          OR coalesce(cf.has_undeclared_type_columns, false)
        THEN 'review_required'
        ELSE 'structural_review_required'
    END AS ddl_review_status,
    c.schema_fingerprint,
    c.inventory_generation
FROM runtime.sqlite_source_catalog c
LEFT JOIN column_flags cf
  ON cf.source_database = c.source_database AND cf.table_name = c.table_name
LEFT JOIN index_flags ix
  ON ix.source_database = c.source_database AND ix.table_name = c.table_name
LEFT JOIN fk_flags fk
  ON fk.source_database = c.source_database AND fk.table_name = c.table_name;

