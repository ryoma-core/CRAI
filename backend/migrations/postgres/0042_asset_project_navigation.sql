CREATE TABLE IF NOT EXISTS agent.asset_projects (id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,target_project_id TEXT);
CREATE INDEX IF NOT EXISTS idx_pg_asset_projects_target_name ON agent.asset_projects(target_project_id,name);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.asset_projects;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.asset_projects FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.asset_projects;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.asset_projects FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
