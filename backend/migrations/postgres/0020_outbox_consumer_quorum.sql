ALTER TABLE runtime.domain_outbox
    ADD COLUMN IF NOT EXISTS required_consumer_count INTEGER NOT NULL DEFAULT 1
        CHECK (required_consumer_count BETWEEN 1 AND 64);
CREATE INDEX IF NOT EXISTS idx_domain_outbox_pending_consumers
    ON runtime.domain_outbox(event_id,required_consumer_count)
    WHERE processed_at IS NULL AND dead_lettered_at IS NULL;
