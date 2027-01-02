CREATE TABLE IF NOT EXISTS agent.cognitive_experience_deletion_audit (
 id TEXT PRIMARY KEY,
 experience_id TEXT NOT NULL,
 category TEXT NOT NULL,
 lifecycle_event_count BIGINT NOT NULL CHECK(lifecycle_event_count>=0),
 actor TEXT NOT NULL,
 deleted_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_deletion_audit
 ON agent.cognitive_experience_deletion_audit(deleted_at_unix DESC,id DESC);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.cognitive_experience_deletion_audit;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.cognitive_experience_deletion_audit FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.cognitive_experience_deletion_audit;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.cognitive_experience_deletion_audit FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
