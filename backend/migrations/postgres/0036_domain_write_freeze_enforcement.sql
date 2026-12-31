-- Enforce the domain cutover write state inside PostgreSQL itself.
-- Control-plane tables remain writable so parity and rollback operations can proceed.
CREATE OR REPLACE FUNCTION runtime.enforce_domain_write_state()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    v_domain TEXT;
    v_status TEXT;
BEGIN
    v_domain := CASE TG_TABLE_SCHEMA
        WHEN 'user_domain' THEN 'user'
        WHEN 'agent' THEN 'agent'
        WHEN 'runtime' THEN 'runtime'
        WHEN 'evidence' THEN 'evidence'
        WHEN 'knowledge' THEN 'knowledge'
        WHEN 'telemetry' THEN 'telemetry'
        ELSE NULL
    END;

    IF v_domain IS NULL OR (
        TG_TABLE_SCHEMA = 'runtime'
        AND TG_TABLE_NAME IN (
            'domain_migration_state',
            'domain_outbox',
            'domain_outbox_deliveries',
            'domain_cutover_audit',
            'domain_table_checksums',
            'domain_cutover_requirements',
            'migration_table_runs',
            'sqlite_import_checkpoints',
            'sqlite_import_ledger'
        )
    ) THEN
        IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
        RETURN NEW;
    END IF;

    SELECT status INTO v_status
      FROM runtime.domain_migration_state
     WHERE domain = v_domain;

    IF v_status IN ('frozen', 'rollback') THEN
        RAISE EXCEPTION 'CRAI_DOMAIN_WRITES_FROZEN: domain=% status=% table=%.%',
            v_domain, v_status, TG_TABLE_SCHEMA, TG_TABLE_NAME
            USING ERRCODE = '55000';
    END IF;

    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END;
$$;

DO $$
DECLARE
    v_schema TEXT;
    v_table TEXT;
BEGIN
    FOREACH v_schema IN ARRAY ARRAY['user_domain','agent','runtime','evidence','knowledge','telemetry']
    LOOP
        FOR v_table IN
            SELECT tablename FROM pg_tables
             WHERE schemaname = v_schema
               AND NOT (
                   v_schema = 'runtime'
                   AND tablename IN (
                       'domain_migration_state','domain_outbox','domain_outbox_deliveries',
                       'domain_cutover_audit','domain_table_checksums','domain_cutover_requirements',
                       'migration_table_runs','sqlite_import_checkpoints','sqlite_import_ledger'
                   )
               )
        LOOP
            EXECUTE format(
                'DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON %I.%I',
                v_schema, v_table
            );
            EXECUTE format(
                'CREATE TRIGGER crai_domain_write_state_guard
                 BEFORE INSERT OR UPDATE OR DELETE ON %I.%I
                 FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',
                v_schema, v_table
            );
        END LOOP;
    END LOOP;
END;
$$;
