CREATE TABLE IF NOT EXISTS agent.cognitive_experiences (
 id TEXT PRIMARY KEY,category TEXT NOT NULL,situation TEXT NOT NULL,decision TEXT NOT NULL,
 rationale TEXT NOT NULL DEFAULT '',outcome TEXT NOT NULL DEFAULT '',tags_json JSONB NOT NULL DEFAULT '[]'::jsonb,
 confidence DOUBLE PRECISION NOT NULL DEFAULT 0.5 CHECK(confidence BETWEEN 0 AND 1),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 source_run_id TEXT,verification_run_id TEXT,artifact_path TEXT,artifact_sha256 TEXT NOT NULL DEFAULT '',
 verifier_identity TEXT NOT NULL DEFAULT '',verified_at_unix BIGINT,
 verification_status TEXT NOT NULL DEFAULT 'unverified' CHECK(verification_status IN ('unverified','verified_success','verified_failure'))
);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_experiences_source_run
 ON agent.cognitive_experiences(source_run_id,verification_status);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_experiences_verification_run
 ON agent.cognitive_experiences(verification_run_id);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_experiences_consolidation_cursor
 ON agent.cognitive_experiences(created_at DESC,id DESC);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.cognitive_experiences;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
 ON agent.cognitive_experiences FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.cognitive_experiences;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
 ON agent.cognitive_experiences FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
