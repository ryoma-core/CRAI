-- Apply the standard domain write-state guards to durable Agent DAG records.
BEGIN;

DO $$
DECLARE table_name TEXT;
BEGIN
    FOREACH table_name IN ARRAY ARRAY[
        'project_tasks',
        'agent_task_dispatches',
        'agent_task_role_states'
    ] LOOP
        EXECUTE format(
            'DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',
            table_name
        );
        EXECUTE format(
            'CREATE TRIGGER crai_domain_write_state_guard
             BEFORE INSERT OR UPDATE OR DELETE ON agent.%I
             FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',
            table_name
        );
        EXECUTE format(
            'DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',
            table_name
        );
        EXECUTE format(
            'CREATE TRIGGER crai_domain_truncate_guard
             BEFORE TRUNCATE ON agent.%I
             FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',
            table_name
        );
    END LOOP;
END $$;

COMMIT;
