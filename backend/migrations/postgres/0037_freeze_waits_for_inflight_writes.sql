-- Serialize the freeze transition against in-flight application writes.
-- Each domain DML trigger holds a shared row lock on its migration-state row
-- until its transaction ends. The freeze UPDATE therefore waits for all writes
-- that passed the old state check; subsequent writes observe the committed
-- frozen state and fail before changing domain data.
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
     WHERE domain = v_domain
     FOR SHARE;

    IF v_status IN ('frozen', 'rollback') THEN
        RAISE EXCEPTION 'CRAI_DOMAIN_WRITES_FROZEN: domain=% status=% table=%.%',
            v_domain, v_status, TG_TABLE_SCHEMA, TG_TABLE_NAME
            USING ERRCODE = '55000';
    END IF;

    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END;
$$;
