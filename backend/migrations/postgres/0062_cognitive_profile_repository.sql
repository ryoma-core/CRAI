CREATE TABLE IF NOT EXISTS agent.cognitive_profiles (
 id TEXT PRIMARY KEY CHECK(id='default'),
 personality_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 philosophy_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 communication_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 boundaries_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.cognitive_profiles;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.cognitive_profiles FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.cognitive_profiles;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.cognitive_profiles FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
