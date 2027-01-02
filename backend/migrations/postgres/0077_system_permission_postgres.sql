-- PostgreSQL-native global system permission grants and append-only audit chain.
-- Grant mutations, audit records, and outbox events are committed atomically.
BEGIN;

CREATE TABLE IF NOT EXISTS agent.system_permission_grants (
    id TEXT PRIMARY KEY,
    capability TEXT NOT NULL CHECK (capability = 'knowledge.acquire'),
    expires_at_unix BIGINT NOT NULL CHECK (expires_at_unix > 0),
    revoked_at_unix BIGINT,
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    CHECK (revoked_at_unix IS NULL OR revoked_at_unix >= created_at_unix)
);

CREATE INDEX IF NOT EXISTS idx_system_permission_grants_active
    ON agent.system_permission_grants(capability, created_at_unix DESC, id)
    WHERE revoked_at_unix IS NULL;

CREATE TABLE IF NOT EXISTS agent.system_permission_audit (
    ledger_sequence BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    grant_id TEXT NOT NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('granted','revoked','used')),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    details_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    details_canonical_json TEXT NOT NULL,
    previous_hash TEXT,
    event_hash TEXT NOT NULL CHECK (length(event_hash) = 64),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0)
);

CREATE INDEX IF NOT EXISTS idx_system_permission_audit_grant_sequence
    ON agent.system_permission_audit(grant_id, ledger_sequence DESC);

DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.system_permission_grants;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.system_permission_grants
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();

DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.system_permission_grants;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.system_permission_grants
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();

COMMIT;
