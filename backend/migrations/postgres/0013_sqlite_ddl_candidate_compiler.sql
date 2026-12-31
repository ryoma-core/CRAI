-- Conservative, review-gated PostgreSQL CREATE TABLE candidate generator.
-- It intentionally omits defaults, foreign keys, generated columns and indexes.
CREATE OR REPLACE FUNCTION runtime.render_sqlite_table_ddl_candidate(
    p_source_database TEXT,
    p_source_table TEXT,
    p_target_schema TEXT,
    p_target_table TEXT
) RETURNS TEXT
LANGUAGE plpgsql
STABLE
AS $$
DECLARE
    v_fingerprint TEXT;
    v_owner_schema TEXT;
    v_ownership_status TEXT;
    v_import_mode TEXT;
    v_readiness TEXT;
    v_has_cycle BOOLEAN;
    v_column RECORD;
    v_column_sql TEXT := '';
    v_primary_key TEXT := '';
    v_primary_key_count INTEGER := 0;
    v_column_count INTEGER := 0;
BEGIN
    IF p_source_database NOT IN ('user', 'agent') THEN
        RAISE EXCEPTION 'unsupported source database: %', p_source_database;
    END IF;
    IF p_target_schema NOT IN ('user_domain','agent','runtime','evidence','knowledge','telemetry') THEN
        RAISE EXCEPTION 'unsupported target schema: %', p_target_schema;
    END IF;
    IF p_target_table IS NULL OR btrim(p_target_table) = '' THEN
        RAISE EXCEPTION 'target table must not be empty';
    END IF;

    SELECT c.schema_fingerprint, r.owner_schema, r.ownership_status, r.import_mode,
           d.ddl_review_status, coalesce(cycle.start_table IS NOT NULL, false)
      INTO v_fingerprint, v_owner_schema, v_ownership_status, v_import_mode,
           v_readiness, v_has_cycle
      FROM runtime.sqlite_source_catalog c
      JOIN runtime.sqlite_table_contract_reviews r
        ON r.source_database=c.source_database AND r.table_name=c.table_name
      LEFT JOIN runtime.sqlite_contract_ddl_readiness d
        ON d.source_database=c.source_database AND d.table_name=c.table_name
      LEFT JOIN (
          SELECT DISTINCT source_database, start_table
          FROM runtime.sqlite_contract_dependency_cycles
      ) cycle ON cycle.source_database=c.source_database AND cycle.start_table=c.table_name
     WHERE c.source_database=p_source_database AND c.table_name=p_source_table;

    IF NOT FOUND THEN
        RAISE EXCEPTION 'source table or ownership review not found: %.%', p_source_database, p_source_table;
    END IF;
    IF v_ownership_status <> 'reviewed' OR v_owner_schema <> p_target_schema THEN
        RAISE EXCEPTION 'ownership review does not approve target schema %', p_target_schema;
    END IF;
    IF v_import_mode NOT IN ('copy','rebuild') THEN
        RAISE EXCEPTION 'import mode % does not permit table DDL', v_import_mode;
    END IF;
    IF v_readiness IS DISTINCT FROM 'structural_review_required' OR v_has_cycle THEN
        RAISE EXCEPTION 'DDL candidate blocked by unresolved structural review or dependency cycle';
    END IF;

    FOR v_column IN
        SELECT column_name, postgres_type_candidate, not_null, primary_key_order
          FROM runtime.sqlite_contract_type_mapping
         WHERE source_database=p_source_database AND table_name=p_source_table
         ORDER BY primary_key_order NULLS LAST, column_name
    LOOP
        IF v_column.postgres_type_candidate IS NULL THEN
            RAISE EXCEPTION 'column % has no safe PostgreSQL type candidate', v_column.column_name;
        END IF;
        IF v_column.primary_key_order > 0 THEN
            v_primary_key_count := v_primary_key_count + 1;
            v_primary_key := v_primary_key ||
                CASE WHEN v_primary_key = '' THEN '' ELSE ', ' END ||
                format('%I', v_column.column_name);
        END IF;
        v_column_sql := v_column_sql ||
            CASE WHEN v_column_sql = '' THEN '' ELSE E',\n    ' END ||
            format('%I %s%s', v_column.column_name, v_column.postgres_type_candidate,
                   CASE WHEN v_column.not_null THEN ' NOT NULL' ELSE '' END);
        v_column_count := v_column_count + 1;
    END LOOP;

    IF v_column_count = 0 THEN
        RAISE EXCEPTION 'source table has no importable columns';
    END IF;
    IF v_primary_key_count > 0 THEN
        v_column_sql := v_column_sql || E',\n    PRIMARY KEY (' || v_primary_key || ')';
    END IF;

    RETURN format('CREATE TABLE %I.%I (\n    %s\n);',
                  p_target_schema, p_target_table, v_column_sql);
END;
$$;

COMMENT ON FUNCTION runtime.render_sqlite_table_ddl_candidate(TEXT,TEXT,TEXT,TEXT) IS
    'Returns a non-executable-by-default candidate CREATE TABLE statement after ownership and structural gates; defaults, FKs, indexes and generated columns require separate review.';
