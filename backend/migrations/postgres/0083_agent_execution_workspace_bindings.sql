-- Durable binding between PostgreSQL execution identities and their shared
-- Elasticsearch cognitive workspace. Workspace bodies remain Elasticsearch-only.
CREATE TABLE IF NOT EXISTS agent.execution_workspace_bindings (
    execution_id TEXT PRIMARY KEY,
    root_execution_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    agent_run_id TEXT,
    task_id TEXT,
    parent_execution_id TEXT,
    binding_role TEXT NOT NULL DEFAULT 'root',
    lifecycle_state TEXT NOT NULL DEFAULT 'active'
        CHECK (lifecycle_state IN ('active','closing','cleanup_pending','cleaned','failed')),
    lease_epoch BIGINT NOT NULL DEFAULT 1 CHECK (lease_epoch > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (length(trim(execution_id)) > 0),
    CHECK (length(trim(root_execution_id)) > 0),
    CHECK (length(trim(workspace_id)) > 0),
    CHECK (length(trim(project_id)) > 0),
    CHECK (binding_role IN ('root','child','background'))
);

CREATE INDEX IF NOT EXISTS idx_execution_workspace_bindings_root
    ON agent.execution_workspace_bindings(root_execution_id, lifecycle_state);

CREATE INDEX IF NOT EXISTS idx_execution_workspace_bindings_workspace
    ON agent.execution_workspace_bindings(workspace_id, lifecycle_state);

CREATE INDEX IF NOT EXISTS idx_execution_workspace_bindings_run_task
    ON agent.execution_workspace_bindings(agent_run_id, task_id)
    WHERE agent_run_id IS NOT NULL;

COMMENT ON TABLE agent.execution_workspace_bindings IS
    'Durable control-plane mapping from Agent execution identities to a shared ephemeral Elasticsearch workspace. No workspace body is stored here.';
