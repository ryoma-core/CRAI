-- Preserve the exact canonical JSON strings used when computing cross-system event hashes.
ALTER TABLE runtime.cross_system_events
    ADD COLUMN IF NOT EXISTS payload_canonical_json TEXT,
    ADD COLUMN IF NOT EXISTS evidence_refs_canonical_json TEXT;

ALTER TABLE runtime.project_execution_audit
    ADD COLUMN IF NOT EXISTS details_canonical_json TEXT;

SET details_canonical_json = COALESCE(details_canonical_json, details_json::text)
WHERE details_canonical_json IS NULL;

