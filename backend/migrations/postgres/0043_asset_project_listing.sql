ALTER TABLE agent.asset_projects ADD COLUMN IF NOT EXISTS created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP;
ALTER TABLE agent.asset_projects ADD COLUMN IF NOT EXISTS updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP;
CREATE TABLE IF NOT EXISTS agent.asset_agents (
 id TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 name TEXT NOT NULL,
 os TEXT NOT NULL,
 token_hash TEXT NOT NULL UNIQUE,
 blender_path TEXT,
 blender_version TEXT,
 status TEXT NOT NULL DEFAULT 'paired',
 last_seen_unix BIGINT,
 created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_agents_project ON agent.asset_agents(asset_project_id);
CREATE TABLE IF NOT EXISTS agent.asset_game_project_directories (
 id TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 game_project_id TEXT NOT NULL,
 agent_id TEXT NOT NULL REFERENCES agent.asset_agents(id) ON DELETE CASCADE,
 display_label TEXT NOT NULL,
 created_at_unix BIGINT NOT NULL,
 UNIQUE(asset_project_id,game_project_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_game_project_directories_project ON agent.asset_game_project_directories(asset_project_id,game_project_id);
DO $$ DECLARE t TEXT; BEGIN
 FOREACH t IN ARRAY ARRAY['asset_agents','asset_game_project_directories'] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',t);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',t);
 END LOOP;
END $$;
