CREATE TABLE IF NOT EXISTS agent.engineering_fault_injection_runs (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 scenario TEXT NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('planned','running','passed','failed')),
 plan_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 result_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 created_at_unix BIGINT NOT NULL,
 updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_fault_injection_project
 ON agent.engineering_fault_injection_runs(project_id,created_at_unix DESC,id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.engineering_fault_injection_runs;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.engineering_fault_injection_runs FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.engineering_fault_injection_runs;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.engineering_fault_injection_runs FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
