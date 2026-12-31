-- Deterministic dependency-first order for reviewed SQLite imports.
-- Edges point from a dependent table to the table it references. Tables with
-- no dependencies sort first. Cyclic tables remain visible but are marked.
CREATE OR REPLACE VIEW runtime.sqlite_contract_dependency_order AS
WITH RECURSIVE
tables AS (
    SELECT source_database, table_name FROM runtime.sqlite_source_catalog
),
edges AS (
    SELECT DISTINCT source_database, dependent_table, dependency_table
    FROM runtime.sqlite_contract_dependencies
),
walk AS (
    SELECT t.source_database, t.table_name AS root_table,
           e.dependency_table AS current_table, 1::INTEGER AS depth,
           ARRAY[t.table_name, e.dependency_table]::TEXT[] AS path
    FROM tables t
    JOIN edges e ON e.source_database=t.source_database
                AND e.dependent_table=t.table_name
    UNION ALL
    SELECT w.source_database, w.root_table, e.dependency_table,
           w.depth+1, w.path || e.dependency_table
    FROM walk w
    JOIN edges e ON e.source_database=w.source_database
                AND e.dependent_table=w.current_table
    WHERE NOT e.dependency_table = ANY(w.path) AND w.depth < 256
),
depths AS (
    SELECT source_database, root_table, max(depth) AS dependency_depth
    FROM walk GROUP BY source_database, root_table
),
cycles AS (
    SELECT DISTINCT source_database, start_table AS table_name
    FROM runtime.sqlite_contract_dependency_cycles
)
SELECT t.source_database, t.table_name,
       coalesce(d.dependency_depth,0)::BIGINT AS creation_order,
       (c.table_name IS NOT NULL) AS has_cycle
FROM tables t
LEFT JOIN depths d ON d.source_database=t.source_database AND d.root_table=t.table_name
LEFT JOIN cycles c ON c.source_database=t.source_database AND c.table_name=t.table_name;

COMMENT ON VIEW runtime.sqlite_contract_dependency_order IS
    'Dependency-first deterministic import order; cyclic tables are marked and excluded by the import runner.';
