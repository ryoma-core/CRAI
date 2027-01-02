-- PostgreSQL task and agent-run links required by Patch Batch workflows.
CREATE TABLE IF NOT EXISTS agent.project_tasks (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 title TEXT NOT NULL,
 status TEXT NOT NULL DEFAULT 'planned',
 details_json JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_project_tasks_project_updated
 ON agent.project_tasks(project_id,updated_at DESC);

CREATE TABLE IF NOT EXISTS agent.agent_run_patch_batches (
 run_id TEXT NOT NULL,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 batch_id TEXT NOT NULL UNIQUE REFERENCES agent.project_patch_batches(id) ON DELETE CASCADE,
 action_round INTEGER NOT NULL CHECK(action_round IN (1,2)),
 action_index INTEGER NOT NULL CHECK(action_index>=0),
 created_at_unix BIGINT NOT NULL,
 PRIMARY KEY(run_id,batch_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_run_patch_batches_run
 ON agent.agent_run_patch_batches(project_id,run_id);

DO $$ DECLARE t TEXT; BEGIN
 FOREACH t IN ARRAY ARRAY['project_tasks','agent_run_patch_batches'] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',t);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',t);
 END LOOP;
END $$;
