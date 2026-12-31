-- Fenced leases for scheduled Knowledge refresh workers.
ALTER TABLE knowledge.refresh_schedules
    ADD COLUMN IF NOT EXISTS lease_owner TEXT,
    ADD COLUMN IF NOT EXISTS lease_expires_at_unix BIGINT,
    ADD COLUMN IF NOT EXISTS lease_generation BIGINT NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_pg_knowledge_refresh_claim
    ON knowledge.refresh_schedules(next_refresh_at_unix,source_id)
    WHERE enabled=TRUE;
