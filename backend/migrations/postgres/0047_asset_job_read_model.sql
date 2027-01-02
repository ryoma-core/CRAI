CREATE TABLE IF NOT EXISTS agent.asset_jobs (
 id TEXT PRIMARY KEY, asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 agent_id TEXT REFERENCES agent.asset_agents(id) ON DELETE SET NULL, job_type TEXT NOT NULL,title TEXT NOT NULL,brief TEXT NOT NULL,
 parameters_json JSONB NOT NULL DEFAULT '{}'::jsonb,status TEXT NOT NULL CHECK(status IN ('awaiting_approval','queued','running','succeeded','failed','cancelled')),
 priority INTEGER NOT NULL DEFAULT 50 CHECK(priority BETWEEN 0 AND 100),parent_job_id TEXT REFERENCES agent.asset_jobs(id) ON DELETE SET NULL,
 revision_number INTEGER NOT NULL DEFAULT 0 CHECK(revision_number>=0),result_json JSONB,created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_jobs_project_queue ON agent.asset_jobs(asset_project_id,status,created_at_unix,id);
CREATE TABLE IF NOT EXISTS agent.asset_artifacts (
 id TEXT PRIMARY KEY,asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 job_id TEXT NOT NULL REFERENCES agent.asset_jobs(id) ON DELETE CASCADE,filename TEXT NOT NULL,content_type TEXT NOT NULL,
 size_bytes BIGINT NOT NULL CHECK(size_bytes>=0),sha256 TEXT NOT NULL,storage_path TEXT NOT NULL,created_at_unix BIGINT NOT NULL,UNIQUE(job_id,filename)
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_artifacts_job ON agent.asset_artifacts(job_id);
CREATE TABLE IF NOT EXISTS agent.asset_promotions (
 id TEXT PRIMARY KEY,asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,game_project_id TEXT NOT NULL,
 job_id TEXT NOT NULL REFERENCES agent.asset_jobs(id) ON DELETE CASCADE,agent_id TEXT NOT NULL REFERENCES agent.asset_agents(id) ON DELETE CASCADE,
 sha256 TEXT NOT NULL,destination_relative_path TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN ('queued','completed','failed')),
 error_text TEXT,created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL,UNIQUE(job_id,game_project_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_promotions_project ON agent.asset_promotions(asset_project_id,created_at_unix DESC);
DO $$ DECLARE t TEXT; BEGIN FOREACH t IN ARRAY ARRAY['asset_jobs','asset_artifacts','asset_promotions'] LOOP
 EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',t);
 EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',t);
 EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',t);
 EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',t);
END LOOP; END $$;
