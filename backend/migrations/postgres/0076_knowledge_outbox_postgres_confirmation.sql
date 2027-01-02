-- Durable Knowledge sources, versions and artifacts are owned by PostgreSQL.
-- Rebind pending outbox events from the legacy Elasticsearch-copy worker to a
-- PostgreSQL persistence confirmation worker. Already processed events retain
-- their historical delivery identity for auditability.
BEGIN;

UPDATE runtime.domain_outbox_deliveries delivery
SET consumer = 'crai-postgres-knowledge-confirm-v1'
FROM runtime.domain_outbox event
WHERE event.event_id = delivery.event_id
  AND event.domain = 'knowledge'
  AND event.processed_at IS NULL
  AND delivery.consumer = 'crai-elasticsearch-knowledge-v1';

UPDATE runtime.domain_outbox_required_consumers required
SET consumer = 'crai-postgres-knowledge-confirm-v1'
FROM runtime.domain_outbox event
WHERE event.event_id = required.event_id
  AND event.domain = 'knowledge'
  AND event.processed_at IS NULL
  AND required.consumer = 'crai-elasticsearch-knowledge-v1';


-- Agent and Asset durable lifecycle records also remain in PostgreSQL.
-- Their pending events are confirmed from the PostgreSQL outbox, not copied
-- into long-lived Elasticsearch indexes.
UPDATE runtime.domain_outbox_deliveries delivery
SET consumer = CASE event.domain
    WHEN 'agent' THEN 'crai-postgres-agent-event-confirm-v1'
    WHEN 'asset' THEN 'crai-postgres-asset-event-confirm-v1'
END
FROM runtime.domain_outbox event
WHERE event.event_id = delivery.event_id
  AND event.domain IN ('agent','asset')
  AND event.processed_at IS NULL
  AND delivery.consumer = CASE event.domain
    WHEN 'agent' THEN 'crai-elasticsearch-agent-v1'
    WHEN 'asset' THEN 'crai-elasticsearch-asset-v1'
END;

UPDATE runtime.domain_outbox_required_consumers required
SET consumer = CASE event.domain
    WHEN 'agent' THEN 'crai-postgres-agent-event-confirm-v1'
    WHEN 'asset' THEN 'crai-postgres-asset-event-confirm-v1'
END
FROM runtime.domain_outbox event
WHERE event.event_id = required.event_id
  AND event.domain IN ('agent','asset')
  AND event.processed_at IS NULL
  AND required.consumer = CASE event.domain
    WHEN 'agent' THEN 'crai-elasticsearch-agent-v1'
    WHEN 'asset' THEN 'crai-elasticsearch-asset-v1'
END;

COMMIT;
