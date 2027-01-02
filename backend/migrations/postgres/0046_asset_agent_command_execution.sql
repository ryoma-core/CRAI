CREATE TABLE IF NOT EXISTS agent.asset_directories (
 id TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 agent_id TEXT NOT NULL REFERENCES agent.asset_agents(id) ON DELETE CASCADE,
 display_label TEXT NOT NULL,
 created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_directories_project ON agent.asset_directories(asset_project_id,created_at_unix DESC);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.asset_directories;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.asset_directories FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.asset_directories;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.asset_directories FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
