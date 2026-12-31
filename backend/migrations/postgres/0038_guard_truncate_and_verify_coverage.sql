-- Row triggers do not fire for TRUNCATE. Protect that path separately and
-- expose a startup-verifiable coverage contract for every domain table.
CREATE OR REPLACE FUNCTION runtime.enforce_domain_truncate_state()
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
        TG_TABLE_SCHEMA='runtime'
        AND TG_TABLE_NAME IN (
            'domain_migration_state','domain_outbox','domain_outbox_deliveries',
            'domain_cutover_audit','domain_table_checksums','domain_cutover_requirements',
            'migration_table_runs','sqlite_import_checkpoints','sqlite_import_ledger'
        )
    ) THEN
        RETURN NULL;
    END IF;

    SELECT status INTO v_status
      FROM runtime.domain_migration_state
     WHERE domain=v_domain
     FOR SHARE;

    IF v_status IN ('frozen','rollback') THEN
        RAISE EXCEPTION 'CRAI_DOMAIN_WRITES_FROZEN: TRUNCATE denied for domain=% table=%.%',
            v_domain,TG_TABLE_SCHEMA,TG_TABLE_NAME
            USING ERRCODE='55000';
    END IF;
    RETURN NULL;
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
             WHERE schemaname=v_schema
               AND NOT (v_schema='runtime' AND tablename IN (
                   'domain_migration_state','domain_outbox','domain_outbox_deliveries',
                   'domain_cutover_audit','domain_table_checksums','domain_cutover_requirements',
                   'migration_table_runs','sqlite_import_checkpoints','sqlite_import_ledger'
               ))
        LOOP
            EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON %I.%I',v_schema,v_table);
            EXECUTE format(
                'CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON %I.%I
                 FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',
                v_schema,v_table
            );
        END LOOP;
    END LOOP;
END;
$$;

CREATE OR REPLACE FUNCTION runtime.domain_write_guard_coverage()
RETURNS TABLE(schema_name TEXT,table_name TEXT,row_guard BOOLEAN,truncate_guard BOOLEAN)
LANGUAGE sql
STABLE
AS $$
    SELECT t.schemaname::TEXT,t.tablename::TEXT,
           EXISTS(
             SELECT 1 FROM pg_trigger g
             WHERE g.tgrelid=format('%I.%I',t.schemaname,t.tablename)::regclass
               AND g.tgname='crai_domain_write_state_guard' AND NOT g.tgisinternal
           ),
           EXISTS(
             SELECT 1 FROM pg_trigger g
             WHERE g.tgrelid=format('%I.%I',t.schemaname,t.tablename)::regclass
               AND g.tgname='crai_domain_truncate_guard' AND NOT g.tgisinternal
           )
      FROM pg_tables t
     WHERE t.schemaname IN ('user_domain','agent','runtime','evidence','knowledge','telemetry')
       AND NOT (t.schemaname='runtime' AND t.tablename IN (
           'domain_migration_state','domain_outbox','domain_outbox_deliveries',
           'domain_cutover_audit','domain_table_checksums','domain_cutover_requirements',
           'migration_table_runs','sqlite_import_checkpoints','sqlite_import_ledger'
       ))
$$;
