-- Outbox delivery quorum and monotonically increasing lease fencing token.
-- Existing events default to one required consumer, preserving prior single-consumer intent.
ALTER TABLE runtime.domain_outbox
    ADD COLUMN IF NOT EXISTS required_consumer_count INTEGER NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS lease_generation BIGINT NOT NULL DEFAULT 0;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid='runtime.domain_outbox'::regclass
          AND conname='ck_domain_outbox_required_consumer_count'
    ) THEN
        ALTER TABLE runtime.domain_outbox
            ADD CONSTRAINT ck_domain_outbox_required_consumer_count
            CHECK (required_consumer_count > 0);
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_domain_outbox_lease_generation
    ON runtime.domain_outbox(event_id,lease_generation)
    WHERE processed_at IS NULL AND dead_lettered_at IS NULL;
