-- Lifecycle and acceptance repositories required by Engineering Intelligence
-- and Cognitive Memory. Agent execution spans are defined in migration 0034.
CREATE TABLE IF NOT EXISTS agent.cognitive_experience_lifecycle_events (
 id TEXT PRIMARY KEY,experience_id TEXT NOT NULL REFERENCES agent.agent_experiences(id) ON DELETE CASCADE,
 state TEXT NOT NULL CHECK(state IN ('active','quarantined','archived')),
 reason TEXT NOT NULL,evidence_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 evaluated_by TEXT NOT NULL,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_experience_lifecycle_latest
 ON agent.cognitive_experience_lifecycle_events(experience_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.cognitive_experience_evaluation_cursors (
 experience_id TEXT PRIMARY KEY REFERENCES agent.agent_experiences(id) ON DELETE CASCADE,
 last_evaluated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_experience_evaluation_due
 ON agent.cognitive_experience_evaluation_cursors(last_evaluated_at_unix);

CREATE TABLE IF NOT EXISTS agent.acceptance_test_links (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
 criterion_id TEXT NOT NULL,criterion_text TEXT NOT NULL,
 test_kind TEXT NOT NULL CHECK(test_kind IN ('cargo_test','compiler_check','integration_test','manual')),
 test_ref TEXT NOT NULL,status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','passed','failed','stale')),
 compiler_check_id TEXT,evidence_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,task_id,criterion_id,test_ref)
);
CREATE INDEX IF NOT EXISTS idx_pg_acceptance_links_task
 ON agent.acceptance_test_links(project_id,task_id,status);
CREATE TABLE IF NOT EXISTS agent.independent_completion_judgements (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 judge_identity TEXT NOT NULL,verdict TEXT NOT NULL CHECK(verdict IN ('approve','reject','defer')),
 rationale TEXT NOT NULL,evidence_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 input_sha256 TEXT NOT NULL CHECK(length(input_sha256)=64),created_at_unix BIGINT NOT NULL,
 UNIQUE(project_id,run_id,judge_identity,input_sha256)
);
CREATE INDEX IF NOT EXISTS idx_pg_completion_judgements_run
 ON agent.independent_completion_judgements(project_id,run_id,created_at_unix DESC);
DO $$
DECLARE item TEXT;
BEGIN
 FOREACH item IN ARRAY ARRAY[
 'cognitive_experience_lifecycle_events','cognitive_experience_evaluation_cursors',
 'acceptance_test_links','independent_completion_judgements'
 ] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',item);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',item);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',item);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',item);
 END LOOP;
END $$;
