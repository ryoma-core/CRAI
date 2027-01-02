-- Durable PostgreSQL scheduler state for the Project Engineering DAG.
BEGIN;

CREATE TABLE IF NOT EXISTS agent.project_dag_schedulers (
    project_id TEXT PRIMARY KEY REFERENCES agent.projects(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    max_parallelism BIGINT NOT NULL DEFAULT 1 CHECK (max_parallelism BETWEEN 1 AND 4),
    worker_id TEXT NOT NULL DEFAULT '',
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pg_project_dag_schedulers_enabled
    ON agent.project_dag_schedulers(project_id)
    WHERE enabled=TRUE;

DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.project_dag_schedulers;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.project_dag_schedulers
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();

DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.project_dag_schedulers;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.project_dag_schedulers
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();

COMMIT;
