-- Asset Agent now uses the leased domain outbox and Elasticsearch projection consumer.
ALTER TABLE runtime.domain_outbox
    DROP CONSTRAINT IF EXISTS domain_outbox_domain_check;

ALTER TABLE runtime.domain_outbox
    ADD CONSTRAINT domain_outbox_domain_check
    CHECK (domain IN ('user','agent','runtime','evidence','knowledge','telemetry','asset'));
