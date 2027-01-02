CREATE TABLE IF NOT EXISTS agent.asset_conversation_messages (
 id TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 job_id TEXT REFERENCES agent.asset_jobs(id) ON DELETE SET NULL,
 role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
 content TEXT NOT NULL,
 created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_conversation_project ON agent.asset_conversation_messages(asset_project_id,created_at_unix,id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.asset_conversation_messages;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.asset_conversation_messages FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.asset_conversation_messages;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.asset_conversation_messages FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
