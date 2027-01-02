-- PostgreSQL Patch Proposal and Patch Batch repositories.
CREATE TABLE IF NOT EXISTS agent.project_patch_proposals (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 path TEXT NOT NULL,
 expected_sha256 TEXT NOT NULL CHECK(length(expected_sha256)=64),
 proposed_sha256 TEXT NOT NULL CHECK(length(proposed_sha256)=64),
 original_content TEXT NOT NULL,
 proposed_content TEXT NOT NULL,
 unified_diff TEXT NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('proposed','approved','applied','rejected','rolled_back')),
 applied_sha256 TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_patch_proposals_project
 ON agent.project_patch_proposals(project_id,created_at DESC);

CREATE TABLE IF NOT EXISTS agent.project_patch_batches (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 task_id TEXT,
 title TEXT NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('proposed','approved','applied','rejected')),
 file_count INTEGER NOT NULL CHECK(file_count BETWEEN 1 AND 20),
 total_bytes BIGINT NOT NULL CHECK(total_bytes BETWEEN 0 AND 5242880),
 agent_action_key TEXT,
 agent_action_hash TEXT,
 impact_analysis_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_patch_batches_project
 ON agent.project_patch_batches(project_id,created_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_pg_patch_batches_agent_action_key
 ON agent.project_patch_batches(project_id,agent_action_key)
 WHERE agent_action_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS agent.project_patch_batch_items (
 batch_id TEXT NOT NULL REFERENCES agent.project_patch_batches(id) ON DELETE CASCADE,
 proposal_id TEXT NOT NULL UNIQUE REFERENCES agent.project_patch_proposals(id) ON DELETE CASCADE,
 ordinal INTEGER NOT NULL CHECK(ordinal>=0),
 PRIMARY KEY(batch_id,proposal_id),
 UNIQUE(batch_id,ordinal)
);

CREATE TABLE IF NOT EXISTS agent.project_patch_batch_rollbacks (
 batch_id TEXT PRIMARY KEY REFERENCES agent.project_patch_batches(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 status TEXT NOT NULL CHECK(status='rolled_back'),
 files_json JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS agent.project_patch_events (
 id TEXT PRIMARY KEY,
 proposal_id TEXT NOT NULL REFERENCES agent.project_patch_proposals(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 event_type TEXT NOT NULL,
 from_status TEXT,
 to_status TEXT NOT NULL,
 actor TEXT NOT NULL DEFAULT 'user',
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_patch_events_proposal
 ON agent.project_patch_events(proposal_id,created_at,id);

CREATE TABLE IF NOT EXISTS agent.project_patch_locks (
 proposal_id TEXT PRIMARY KEY REFERENCES agent.project_patch_proposals(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 operation TEXT NOT NULL CHECK(operation IN ('apply','rollback')),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_patch_locks_project
 ON agent.project_patch_locks(project_id);

DO $$ DECLARE t TEXT; BEGIN
 FOREACH t IN ARRAY ARRAY[
  'project_patch_proposals','project_patch_batches','project_patch_batch_items',
  'project_patch_batch_rollbacks','project_patch_events','project_patch_locks'
 ] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',t);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',t);
 END LOOP;
END $$;
