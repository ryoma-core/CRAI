CREATE TABLE IF NOT EXISTS agent.asset_agent_commands (
 id TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 agent_id TEXT NOT NULL REFERENCES agent.asset_agents(id) ON DELETE CASCADE,
 command_type TEXT NOT NULL,
 payload_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 status TEXT NOT NULL DEFAULT 'pending',
 result_json JSONB,
 created_at_unix BIGINT NOT NULL,
 claimed_at_unix BIGINT,
 claim_epoch BIGINT NOT NULL DEFAULT 0 CHECK(claim_epoch >= 0),
 completed_at_unix BIGINT
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_agent_commands_pending ON agent.asset_agent_commands(agent_id,status,created_at_unix);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.asset_agent_commands;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.asset_agent_commands FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.asset_agent_commands;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.asset_agent_commands FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
