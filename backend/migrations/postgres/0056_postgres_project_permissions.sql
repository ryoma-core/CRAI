-- PostgreSQL-native project permission grants. Grant lifecycle and consumption
-- are serialized by row locks and audited in the same database transaction.
CREATE TABLE IF NOT EXISTS agent.project_permission_grants (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 capability TEXT NOT NULL CHECK(capability IN ('workspace.read','workspace.write','process.execute')),
 resource_scope TEXT NOT NULL,
 expires_at_unix BIGINT,
 one_time BOOLEAN NOT NULL DEFAULT FALSE,
 consumed_at_unix BIGINT,
 revoked_at_unix BIGINT,
 created_at_unix BIGINT NOT NULL,
 CHECK (one_time OR consumed_at_unix IS NULL),
 CHECK (capability <> 'process.execute' OR (one_time AND expires_at_unix IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS idx_pg_permission_grants_active
 ON agent.project_permission_grants(project_id,capability,created_at_unix DESC)
 WHERE revoked_at_unix IS NULL;
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.project_permission_grants;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.project_permission_grants FOR EACH ROW
 EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.project_permission_grants;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.project_permission_grants FOR EACH STATEMENT
 EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
