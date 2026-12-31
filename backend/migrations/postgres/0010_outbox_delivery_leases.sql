-- Bounded retries and dead-letter state for reliable ES projection delivery.
ALTER TABLE runtime.outbox_events
    ADD COLUMN IF NOT EXISTS max_attempts INTEGER NOT NULL DEFAULT 12
        CHECK (max_attempts BETWEEN 1 AND 100),
    ADD COLUMN IF NOT EXISTS dead_lettered_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_outbox_expired_leases
    ON runtime.outbox_events(lease_expires_at, available_at)
    WHERE processed_at IS NULL AND dead_lettered_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_outbox_dead_lettered
    ON runtime.outbox_events(dead_lettered_at DESC)
    WHERE dead_lettered_at IS NOT NULL;
