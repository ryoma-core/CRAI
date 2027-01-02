CREATE TABLE IF NOT EXISTS agent.compiler_checks (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 command TEXT NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('succeeded','failed','timed_out','output_limited','unavailable')),
 exit_code BIGINT,
 timed_out BOOLEAN NOT NULL DEFAULT FALSE,
 output_limited BOOLEAN NOT NULL DEFAULT FALSE,
 stdout TEXT NOT NULL DEFAULT '',
 stderr TEXT NOT NULL DEFAULT '',
 diagnostics_json JSONB NOT NULL DEFAULT '[]'::jsonb,
 malformed_json_lines BIGINT NOT NULL DEFAULT 0,
 error_code TEXT,
 started_at_unix BIGINT NOT NULL,
 finished_at_unix BIGINT NOT NULL,
 duration_ms BIGINT NOT NULL CHECK(duration_ms>=0)
);
CREATE INDEX IF NOT EXISTS idx_pg_compiler_checks_project_created
 ON agent.compiler_checks(project_id,started_at_unix DESC,id);
CREATE TABLE IF NOT EXISTS agent.agent_run_verification_checks (
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
 check_id TEXT NOT NULL REFERENCES agent.compiler_checks(id) ON DELETE CASCADE,
 created_at_unix BIGINT NOT NULL,
 PRIMARY KEY(project_id,run_id,check_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_run_verification_checks_check
 ON agent.agent_run_verification_checks(project_id,check_id,run_id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.compiler_checks;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.compiler_checks FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.compiler_checks;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.compiler_checks FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.agent_run_verification_checks;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.agent_run_verification_checks FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.agent_run_verification_checks;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.agent_run_verification_checks FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
