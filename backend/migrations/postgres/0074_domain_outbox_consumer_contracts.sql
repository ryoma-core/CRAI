-- Explicit per-event consumer identity contract for transactional outbox delivery.
-- Existing events with required_consumer_count=0 retain legacy single-ack semantics.
CREATE TABLE IF NOT EXISTS runtime.domain_outbox_required_consumers (
    event_id TEXT NOT NULL REFERENCES runtime.domain_outbox(event_id) ON DELETE CASCADE,
    consumer TEXT NOT NULL CHECK (length(btrim(consumer)) BETWEEN 1 AND 128),
    registered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (event_id, consumer)
);

CREATE INDEX IF NOT EXISTS idx_domain_outbox_required_consumers_consumer
    ON runtime.domain_outbox_required_consumers (consumer, event_id);

COMMENT ON TABLE runtime.domain_outbox_required_consumers IS
    'Immutable consumer identity contract for events whose required_consumer_count is greater than zero.';
