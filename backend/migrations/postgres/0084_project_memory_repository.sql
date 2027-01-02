-- PostgreSQL-native project memory, replacing the SQLite-only project_memory table.
CREATE TABLE IF NOT EXISTS agent.project_memory (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
    memory_type TEXT NOT NULL CHECK(length(memory_type) BETWEEN 1 AND 80),
    memory_key TEXT NOT NULL CHECK(length(memory_key) BETWEEN 1 AND 512),
    content_json JSONB NOT NULL,
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    UNIQUE(project_id,memory_type,memory_key)
);
CREATE INDEX IF NOT EXISTS idx_pg_project_memory_recent
    ON agent.project_memory(project_id,updated_at_unix DESC,id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.project_memory;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
    ON agent.project_memory FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.project_memory;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
    ON agent.project_memory FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
