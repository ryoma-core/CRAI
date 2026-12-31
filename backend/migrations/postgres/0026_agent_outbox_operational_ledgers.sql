-- Transactional cross-domain outbox and remaining Agent operational ledgers.
CREATE TABLE IF NOT EXISTS agent.agent_outbox (
 id TEXT PRIMARY KEY, project_id TEXT NOT NULL, aggregate_type TEXT NOT NULL, aggregate_id TEXT NOT NULL,
 event_type TEXT NOT NULL, idempotency_key TEXT NOT NULL UNIQUE, payload_json JSONB NOT NULL,
 status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','processing','delivered','dead_letter')),
 attempt_count BIGINT NOT NULL DEFAULT 0 CHECK(attempt_count>=0), available_at_unix BIGINT NOT NULL,
 lease_owner TEXT, lease_epoch BIGINT NOT NULL DEFAULT 0 CHECK(lease_epoch>=0), lease_expires_at_unix BIGINT,
 last_error TEXT NOT NULL DEFAULT '', created_at_unix BIGINT NOT NULL, updated_at_unix BIGINT NOT NULL,
 delivered_at_unix BIGINT
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_outbox_pending ON agent.agent_outbox(status,available_at_unix,created_at_unix,id) WHERE status IN ('pending','processing');
CREATE TABLE IF NOT EXISTS agent.agent_run_asset_jobs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 action_key TEXT NOT NULL,asset_project_id TEXT NOT NULL,job_id TEXT NOT NULL UNIQUE,created_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,run_id,action_key)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_run_asset_jobs_run ON agent.agent_run_asset_jobs(project_id,run_id);
CREATE TABLE IF NOT EXISTS agent.agent_run_toolchain_jobs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 action_key TEXT NOT NULL,asset_project_id TEXT NOT NULL,job_id TEXT NOT NULL UNIQUE,created_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,run_id,action_key)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_run_toolchain_jobs_run ON agent.agent_run_toolchain_jobs(project_id,run_id);
CREATE TABLE IF NOT EXISTS agent.agent_arbitration_labels (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 finding_id TEXT NOT NULL,expected_decision TEXT NOT NULL CHECK(expected_decision IN ('accept','reject','defer')),
 actual_decision TEXT NOT NULL CHECK(actual_decision IN ('accept','reject','defer')),
 labeler_id TEXT NOT NULL,rationale TEXT NOT NULL,evidence_refs_json JSONB NOT NULL DEFAULT '[]'::jsonb,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_arbitration_labels_finding ON agent.agent_arbitration_labels(project_id,run_id,finding_id,labeler_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.agent_runtime_probe_health (
 runtime_url TEXT PRIMARY KEY,consecutive_failures BIGINT NOT NULL DEFAULT 0 CHECK(consecutive_failures>=0),
 open_until_unix BIGINT,updated_at_unix BIGINT NOT NULL,probe_lease_until_unix BIGINT
);
CREATE TABLE IF NOT EXISTS agent.agent_runtime_pool_leases (
 id TEXT PRIMARY KEY,runtime_url TEXT NOT NULL,lease_expires_at_unix BIGINT NOT NULL,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_runtime_pool_leases_endpoint ON agent.agent_runtime_pool_leases(runtime_url,lease_expires_at_unix);
