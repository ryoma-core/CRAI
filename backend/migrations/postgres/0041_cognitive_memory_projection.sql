CREATE TABLE IF NOT EXISTS agent.cognitive_memory_nodes (
 id TEXT PRIMARY KEY,
 node_kind TEXT NOT NULL CHECK(node_kind IN ('tier_root','experience')),
 parent_id TEXT,
 source_experience_id TEXT UNIQUE,
 tier TEXT NOT NULL CHECK(tier IN ('working','episodic','semantic','procedural','archival_candidate')),
 category TEXT NOT NULL DEFAULT '',
 confidence DOUBLE PRECISION NOT NULL DEFAULT 0.5 CHECK(confidence BETWEEN 0 AND 1),
 outcome_class TEXT NOT NULL DEFAULT 'unknown',
 content_json JSONB NOT NULL DEFAULT '{}'::JSONB,
 created_at_unix BIGINT NOT NULL,
 updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_memory_tier ON agent.cognitive_memory_nodes(tier,node_kind,updated_at_unix DESC);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_memory_parent ON agent.cognitive_memory_nodes(parent_id,tier);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_memory_parent_kind_recent ON agent.cognitive_memory_nodes(parent_id,node_kind,updated_at_unix DESC,id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.cognitive_memory_nodes;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.cognitive_memory_nodes FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.cognitive_memory_nodes;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.cognitive_memory_nodes FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
