-- Dedicated operator audit for dead-letter Outbox recovery.
-- Requeueing one event is not a domain cutover rollback and must not pollute
-- the domain cutover audit stream.
CREATE TABLE IF NOT EXISTS runtime.domain_outbox_recovery_audit (
    audit_id BIGSERIAL PRIMARY KEY,
    event_id TEXT NOT NULL REFERENCES runtime.domain_outbox(event_id),
    domain TEXT NOT NULL CHECK (domain IN ('user','agent','asset','runtime','evidence','knowledge','telemetry')),
    action TEXT NOT NULL CHECK (action = 'requeue'),
    actor TEXT NOT NULL CHECK (length(btrim(actor)) BETWEEN 1 AND 256),
    reason TEXT NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 4000),
    prior_attempt_count INTEGER NOT NULL CHECK (prior_attempt_count >= 0),
    requeued_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_domain_outbox_recovery_audit_event
    ON runtime.domain_outbox_recovery_audit (event_id, requeued_at DESC);

CREATE INDEX IF NOT EXISTS idx_domain_outbox_recovery_audit_domain
    ON runtime.domain_outbox_recovery_audit (domain, requeued_at DESC);

CREATE OR REPLACE FUNCTION runtime.reject_domain_outbox_recovery_audit_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $body$
BEGIN
    RAISE EXCEPTION 'domain_outbox_recovery_audit is append-only';
END;
$body$;

DROP TRIGGER IF EXISTS trg_domain_outbox_recovery_audit_immutable
    ON runtime.domain_outbox_recovery_audit;

CREATE TRIGGER trg_domain_outbox_recovery_audit_immutable
    BEFORE UPDATE OR DELETE ON runtime.domain_outbox_recovery_audit
    FOR EACH ROW
    EXECUTE FUNCTION runtime.reject_domain_outbox_recovery_audit_mutation();

COMMENT ON TABLE runtime.domain_outbox_recovery_audit IS
    'Append-only operator audit of dead-letter Outbox event requeues; distinct from domain cutover rollback audit.';
