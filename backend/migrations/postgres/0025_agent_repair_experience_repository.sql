-- Agent repair lifecycle, strategy memory, patch linkage and experience store.
CREATE TABLE IF NOT EXISTS agent.agent_run_repair_attempts (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 parent_execution_id TEXT,attempt_number BIGINT NOT NULL CHECK(attempt_number BETWEEN 1 AND 3),
 error_fingerprint TEXT NOT NULL,error_summary TEXT NOT NULL DEFAULT '',created_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,run_id,attempt_number),UNIQUE(project_id,run_id,error_fingerprint)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_repair_attempts_run ON agent.agent_run_repair_attempts(project_id,run_id,attempt_number);
CREATE TABLE IF NOT EXISTS agent.agent_repair_runs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','interrupted','awaiting_approval','awaiting_verification','verified_success','unresolved')),
 current_attempt_id TEXT REFERENCES agent.agent_run_repair_attempts(id) ON DELETE SET NULL,
 started_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL,interrupted_at_unix BIGINT,
 recovery_count BIGINT NOT NULL DEFAULT 0 CHECK(recovery_count>=0),last_error TEXT NOT NULL DEFAULT '',
 verification_evidence_json JSONB NOT NULL DEFAULT '[]'::jsonb,verification_evidence_sha256 TEXT NOT NULL DEFAULT '',
 UNIQUE(project_id,run_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_repair_runs_status ON agent.agent_repair_runs(status,updated_at_unix);
CREATE TABLE IF NOT EXISTS agent.agent_repair_strategy_attempts (
 attempt_id TEXT PRIMARY KEY REFERENCES agent.agent_run_repair_attempts(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 failure_class TEXT NOT NULL,strategy_id TEXT NOT NULL,strategy_text TEXT NOT NULL,
 outcome TEXT NOT NULL DEFAULT 'pending' CHECK(outcome IN ('pending','verified_success','unresolved','awaiting_user_verification','unverified')),
 outcome_summary TEXT NOT NULL DEFAULT '',verification_evidence_json JSONB NOT NULL DEFAULT '[]'::jsonb,
 verification_evidence_sha256 TEXT NOT NULL DEFAULT '',updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_repair_strategy_history
 ON agent.agent_repair_strategy_attempts(project_id,failure_class,outcome,updated_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.agent_repair_strategy_memory (
 project_id TEXT NOT NULL,failure_class TEXT NOT NULL,strategy_id TEXT NOT NULL,strategy_text TEXT NOT NULL,
 attempts BIGINT NOT NULL DEFAULT 0 CHECK(attempts>=0),verified_successes BIGINT NOT NULL DEFAULT 0 CHECK(verified_successes>=0),
 unresolved_count BIGINT NOT NULL DEFAULT 0 CHECK(unresolved_count>=0),last_outcome TEXT NOT NULL DEFAULT 'pending',
 last_summary TEXT NOT NULL DEFAULT '',last_verified_run_id TEXT,last_verification_evidence_sha256 TEXT NOT NULL DEFAULT '',
 updated_at_unix BIGINT NOT NULL,PRIMARY KEY(project_id,failure_class,strategy_id)
);
CREATE TABLE IF NOT EXISTS agent.agent_run_patch_batches (
 run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,project_id TEXT NOT NULL,
 batch_id TEXT NOT NULL,action_round BIGINT NOT NULL CHECK(action_round IN (1,2)),
 action_index BIGINT NOT NULL CHECK(action_index>=0),created_at_unix BIGINT NOT NULL,
 PRIMARY KEY(run_id,batch_id),UNIQUE(batch_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_run_patch_batches_run ON agent.agent_run_patch_batches(project_id,run_id);
CREATE TABLE IF NOT EXISTS agent.agent_experiences (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 action_type TEXT NOT NULL,outcome TEXT NOT NULL,summary TEXT NOT NULL,
 confidence DOUBLE PRECISION NOT NULL DEFAULT 0.5 CHECK(confidence>=0 AND confidence<=1),created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_experiences_project_created ON agent.agent_experiences(project_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.agent_experience_consolidations (
 project_id TEXT PRIMARY KEY,source_count BIGINT NOT NULL CHECK(source_count>=0),
 source_digest TEXT NOT NULL CHECK(length(source_digest)=64),consolidated_json JSONB NOT NULL,
 consolidated_at_unix BIGINT NOT NULL,source_revision BIGINT NOT NULL DEFAULT 0 CHECK(source_revision>=0)
);
CREATE TABLE IF NOT EXISTS agent.agent_experience_embedding_consolidations (
 project_id TEXT PRIMARY KEY,source_digest TEXT NOT NULL CHECK(length(source_digest)=64),
 model_id TEXT NOT NULL,clusters_json JSONB NOT NULL,created_at_unix BIGINT NOT NULL
);
