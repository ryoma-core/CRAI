-- Single preflight surface for operator review before any table import.
CREATE OR REPLACE VIEW runtime.sqlite_migration_preflight AS
SELECT
    c.source_database,
    c.table_name AS source_table,
    r.owner_schema AS target_schema,
    c.table_name AS suggested_target_table,
    r.ownership_status,
    r.import_mode,
    c.schema_fingerprint,
    readiness.ddl_review_status,
    coalesce(cycles.has_cycle, false) AS has_dependency_cycle,
    run.migration_key,
    run.status AS import_status,
    CASE
        WHEN r.table_name IS NULL THEN 'blocked_ownership_missing'
        WHEN r.ownership_status <> 'reviewed' THEN 'blocked_ownership_unreviewed'
        WHEN r.owner_schema IS NULL THEN 'blocked_target_schema_missing'
        WHEN r.import_mode = 'undecided' THEN 'blocked_import_mode_undecided'
        WHEN readiness.ddl_review_status = 'review_required' THEN 'blocked_ddl_review'
        WHEN coalesce(cycles.has_cycle, false) THEN 'blocked_dependency_cycle_review'
        WHEN run.migration_key IS NOT NULL
             AND run.source_fingerprint <> c.schema_fingerprint THEN 'blocked_source_schema_changed'
        WHEN run.status = 'completed' THEN 'already_completed'
        WHEN run.status IN ('pending','running','failed') THEN 'resume_or_execute'
        WHEN r.import_mode IN ('exclude','provenance_only') THEN 'policy_action_required'
        ELSE 'reviewed_candidate'
    END AS preflight_status
FROM runtime.sqlite_source_catalog c
LEFT JOIN runtime.sqlite_table_contract_reviews r
  ON r.source_database = c.source_database AND r.table_name = c.table_name
LEFT JOIN runtime.sqlite_contract_ddl_readiness readiness
  ON readiness.source_database = c.source_database AND readiness.table_name = c.table_name
LEFT JOIN (
    SELECT source_database, start_table, bool_or(true) AS has_cycle
    FROM runtime.sqlite_contract_dependency_cycles
    GROUP BY source_database, start_table
) cycles
  ON cycles.source_database = c.source_database AND cycles.start_table = c.table_name
LEFT JOIN runtime.migration_table_runs run
  ON run.source_database = c.source_database AND run.source_table = c.table_name;

COMMENT ON VIEW runtime.sqlite_migration_preflight IS
    'Operator-facing gate; reviewed_candidate is not permission to execute DDL or copy rows without a table-specific plan.';
