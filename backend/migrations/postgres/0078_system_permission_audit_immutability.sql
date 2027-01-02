-- Enforce append-only semantics for the PostgreSQL system permission audit ledger.
BEGIN;

CREATE OR REPLACE FUNCTION agent.reject_system_permission_audit_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'system_permission_audit is append-only; % is not permitted', TG_OP
        USING ERRCODE = '55000';
END;
$$;

DROP TRIGGER IF EXISTS system_permission_audit_no_update_delete
    ON agent.system_permission_audit;
CREATE TRIGGER system_permission_audit_no_update_delete
    BEFORE UPDATE OR DELETE ON agent.system_permission_audit
    FOR EACH ROW
    EXECUTE FUNCTION agent.reject_system_permission_audit_mutation();

DROP TRIGGER IF EXISTS system_permission_audit_no_truncate
    ON agent.system_permission_audit;
CREATE TRIGGER system_permission_audit_no_truncate
    BEFORE TRUNCATE ON agent.system_permission_audit
    FOR EACH STATEMENT
    EXECUTE FUNCTION agent.reject_system_permission_audit_mutation();

COMMIT;
