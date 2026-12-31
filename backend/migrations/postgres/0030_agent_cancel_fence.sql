-- Persist cancellation requests separately from terminal execution status.
-- The worker must observe this flag before PostgreSQL cancellation can be enabled
-- at the HTTP layer; this migration alone does not switch application traffic.
ALTER TABLE agent.agent_runs
    ADD COLUMN IF NOT EXISTS cancel_requested_at_unix BIGINT;
CREATE INDEX IF NOT EXISTS idx_pg_agent_runs_cancel_requested
    ON agent.agent_runs(project_id,cancel_requested_at_unix)
    WHERE cancel_requested_at_unix IS NOT NULL;
