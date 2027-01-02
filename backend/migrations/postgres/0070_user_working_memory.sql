-- Ephemeral QueryExecution-scoped working memory belongs to the User domain.
-- Durable evidence remains in user_domain/messages and evidence repositories.
CREATE TABLE IF NOT EXISTS user_domain.working_memory_entries (
 run_id TEXT PRIMARY KEY REFERENCES evidence.query_executions(id) ON DELETE CASCADE,
 session_id TEXT,
 context_json JSONB NOT NULL,
 context_bytes BIGINT NOT NULL CHECK(context_bytes>=0),
 created_at_unix BIGINT NOT NULL,
 expires_at_unix BIGINT NOT NULL CHECK(expires_at_unix>=created_at_unix)
);
CREATE INDEX IF NOT EXISTS idx_pg_working_memory_expiry
 ON user_domain.working_memory_entries(expires_at_unix);
CREATE INDEX IF NOT EXISTS idx_pg_working_memory_session
 ON user_domain.working_memory_entries(session_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS user_domain.working_memory_retrieval_items (
 run_id TEXT NOT NULL REFERENCES user_domain.working_memory_entries(run_id) ON DELETE CASCADE,
 source_kind TEXT NOT NULL,
 source_id TEXT NOT NULL,
 content TEXT NOT NULL,
 metadata_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 content_bytes BIGINT NOT NULL CHECK(content_bytes>=0),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(run_id,source_kind,source_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_working_memory_retrieval_run
 ON user_domain.working_memory_retrieval_items(run_id,created_at);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON user_domain.working_memory_entries;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON user_domain.working_memory_entries FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON user_domain.working_memory_entries;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON user_domain.working_memory_entries FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON user_domain.working_memory_retrieval_items;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON user_domain.working_memory_retrieval_items FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON user_domain.working_memory_retrieval_items;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON user_domain.working_memory_retrieval_items FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
