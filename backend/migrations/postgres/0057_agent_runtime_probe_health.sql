CREATE TABLE IF NOT EXISTS runtime.agent_runtime_probe_health (
    runtime_url TEXT PRIMARY KEY,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK(consecutive_failures BETWEEN 0 AND 255),
    open_until_unix BIGINT,
    updated_at_unix BIGINT NOT NULL,
    probe_lease_until_unix BIGINT
);
CREATE INDEX IF NOT EXISTS idx_runtime_agent_probe_health_updated
    ON runtime.agent_runtime_probe_health(updated_at_unix DESC);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON runtime.agent_runtime_probe_health;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE
    ON runtime.agent_runtime_probe_health FOR EACH ROW
    EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON runtime.agent_runtime_probe_health;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE
    ON runtime.agent_runtime_probe_health FOR EACH STATEMENT
    EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
