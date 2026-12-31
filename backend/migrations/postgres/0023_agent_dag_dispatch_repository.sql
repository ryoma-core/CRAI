-- Agent DAG task identity and fenced dispatch/role state.
CREATE TABLE IF NOT EXISTS agent.project_tasks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'planned',
    details_json JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_project_tasks_project_updated
    ON agent.project_tasks(project_id,updated_at DESC);

CREATE TABLE IF NOT EXISTS agent.agent_task_dispatches (
    id TEXT PRIMARY KEY,
    parent_execution_id TEXT,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    agent_role TEXT NOT NULL CHECK(agent_role IN ('Architect','Developer','Reviewer','Tester')),
    status TEXT NOT NULL CHECK(status IN ('claimed','running','completed','failed','cancelled','expired')),
    attempt BIGINT NOT NULL DEFAULT 1 CHECK(attempt >= 1),
    lease_epoch BIGINT NOT NULL DEFAULT 1 CHECK(lease_epoch >= 1),
    lease_owner TEXT NOT NULL,
    lease_expires_at_unix BIGINT NOT NULL,
    retry_after_unix BIGINT NOT NULL DEFAULT 0,
    agent_run_id TEXT REFERENCES agent.agent_runs(id) ON DELETE SET NULL,
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_pg_agent_dispatch_active_task
    ON agent.agent_task_dispatches(task_id) WHERE status IN ('claimed','running');
CREATE INDEX IF NOT EXISTS idx_pg_agent_dispatch_lease_expiry
    ON agent.agent_task_dispatches(project_id,lease_expires_at_unix,created_at_unix,id)
    WHERE status IN ('claimed','running');

CREATE TABLE IF NOT EXISTS agent.agent_task_role_states (
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK(role IN ('Architect','Developer','Reviewer','Tester')),
    stage TEXT NOT NULL,
    cycle BIGINT NOT NULL DEFAULT 0 CHECK(cycle >= 0),
    status TEXT NOT NULL CHECK(status IN ('running','completed','warning','failed')),
    output_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    revision BIGINT NOT NULL DEFAULT 1 CHECK(revision >= 1),
    started_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    PRIMARY KEY(run_id,task_id,role,stage,cycle)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_task_role_states_task
    ON agent.agent_task_role_states(project_id,task_id,updated_at_unix DESC);
