-- Index the bounded PostgreSQL Agent stale-run recovery scan.
CREATE INDEX IF NOT EXISTS idx_pg_agent_runs_stale_recovery
    ON agent.agent_runs(project_id,updated_at_unix,id)
    WHERE status='running' AND cancel_requested_at_unix IS NULL;
