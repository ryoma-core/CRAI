-- Durable Agent execution repository. SQLite remains authoritative until
-- explicit import parity and domain cutover approval are complete.
CREATE SCHEMA IF NOT EXISTS agent;

CREATE TABLE IF NOT EXISTS agent.agent_runs (
    id TEXT PRIMARY KEY,
    parent_execution_id TEXT,
    project_id TEXT NOT NULL,
    conversation_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('running','completed','awaiting_approval','awaiting_user_verification','failed')),
    request_text TEXT NOT NULL,
    request_payload_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    initial_answer TEXT NOT NULL DEFAULT '',
    tool_feedback_text TEXT NOT NULL DEFAULT '',
    final_answer TEXT NOT NULL DEFAULT '',
    actions_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    result_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    error_text TEXT,
    started_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    finished_at_unix BIGINT
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_runs_project_started
    ON agent.agent_runs(project_id,started_at_unix DESC);

CREATE TABLE IF NOT EXISTS agent.agent_run_role_states (
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('Architect','Developer','Reviewer','Tester')),
    stage TEXT NOT NULL,
    cycle BIGINT NOT NULL DEFAULT 0 CHECK (cycle >= 0),
    status TEXT NOT NULL CHECK (status IN ('running','completed','warning','failed')),
    output_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision >= 1),
    started_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    PRIMARY KEY(run_id,role,stage,cycle)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_role_states_project
    ON agent.agent_run_role_states(project_id,run_id,updated_at_unix DESC);

CREATE TABLE IF NOT EXISTS agent.agent_run_execution_state (
    run_id TEXT PRIMARY KEY REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    plan_json JSONB NOT NULL,
    current_stage TEXT NOT NULL,
    current_round BIGINT NOT NULL DEFAULT 0 CHECK (current_round >= 0),
    current_action_index BIGINT NOT NULL DEFAULT 0 CHECK (current_action_index >= 0),
    stage_budget_seconds BIGINT NOT NULL CHECK (stage_budget_seconds >= 0),
    stage_started_at_unix BIGINT NOT NULL,
    deadline_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision >= 1)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_execution_project
    ON agent.agent_run_execution_state(project_id,current_stage,updated_at_unix DESC);

CREATE TABLE IF NOT EXISTS agent.agent_run_rounds (
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    action_round BIGINT NOT NULL CHECK (action_round IN (1,2)),
    actions_json JSONB NOT NULL,
    action_count BIGINT NOT NULL CHECK (action_count BETWEEN 1 AND 12),
    status TEXT NOT NULL CHECK (status IN ('planned','running','completed')),
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    PRIMARY KEY(run_id,action_round)
);

CREATE TABLE IF NOT EXISTS agent.agent_run_checkpoints (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    action_round BIGINT NOT NULL CHECK (action_round IN (1,2)),
    action_index BIGINT NOT NULL CHECK (action_index >= 0),
    action_type TEXT NOT NULL,
    action_json JSONB NOT NULL,
    result_json JSONB NOT NULL,
    created_at_unix BIGINT NOT NULL,
    UNIQUE(run_id,action_round,action_index)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_checkpoints_run
    ON agent.agent_run_checkpoints(project_id,run_id,action_round,action_index);
