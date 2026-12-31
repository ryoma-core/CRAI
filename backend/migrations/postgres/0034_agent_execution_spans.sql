-- Durable Agent execution spans with dispatch lease fencing.
CREATE TABLE IF NOT EXISTS agent.agent_execution_spans (
    span_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    dispatch_id TEXT NOT NULL REFERENCES agent.agent_task_dispatches(id) ON DELETE CASCADE,
    agent_run_id TEXT REFERENCES agent.agent_runs(id) ON DELETE SET NULL,
    span_kind TEXT NOT NULL DEFAULT 'agent_llm_invocation',
    agent_role TEXT NOT NULL,
    lease_owner TEXT NOT NULL,
    lease_epoch BIGINT NOT NULL CHECK (lease_epoch >= 1),
    status TEXT NOT NULL CHECK (status IN ('running','completed','failed','cancelled','interrupted')),
    started_at_unix_ms BIGINT NOT NULL CHECK (started_at_unix_ms > 0),
    ended_at_unix_ms BIGINT,
    duration_ms BIGINT CHECK (duration_ms IS NULL OR duration_ms >= 0),
    failure_stage TEXT,
    CHECK (ended_at_unix_ms IS NULL OR ended_at_unix_ms >= started_at_unix_ms),
    CHECK ((status='running' AND ended_at_unix_ms IS NULL) OR status<>'running')
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_execution_spans_dispatch
    ON agent.agent_execution_spans(project_id,dispatch_id,started_at_unix_ms DESC);
CREATE INDEX IF NOT EXISTS idx_pg_agent_execution_spans_running
    ON agent.agent_execution_spans(project_id,started_at_unix_ms)
    WHERE status='running';
CREATE INDEX IF NOT EXISTS idx_pg_agent_execution_spans_run
    ON agent.agent_execution_spans(project_id,agent_run_id,started_at_unix_ms DESC);
