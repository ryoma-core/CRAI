-- Per-table deterministic checksum ledger and guarded domain cutover approvals.
CREATE TABLE IF NOT EXISTS runtime.domain_table_checksums (
 domain TEXT NOT NULL CHECK(domain IN ('user','agent','runtime','evidence','knowledge','telemetry')),
 table_name TEXT NOT NULL,source_row_count BIGINT NOT NULL CHECK(source_row_count>=0),
 target_row_count BIGINT NOT NULL CHECK(target_row_count>=0),
 source_digest TEXT NOT NULL CHECK(length(source_digest)=64),
 target_digest TEXT NOT NULL CHECK(length(target_digest)=64),
 source_revision BIGINT NOT NULL CHECK(source_revision>=0),
 imported_revision BIGINT NOT NULL CHECK(imported_revision>=0 AND imported_revision<=source_revision),
 verified_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(domain,table_name)
);
CREATE INDEX IF NOT EXISTS idx_domain_table_checksums_revision
 ON runtime.domain_table_checksums(domain,source_revision,verified_at DESC);
CREATE TABLE IF NOT EXISTS runtime.domain_cutover_requirements (
 domain TEXT PRIMARY KEY CHECK(domain IN ('user','agent','runtime','evidence','knowledge','telemetry')),
 required_tables JSONB NOT NULL DEFAULT '[]'::jsonb,
 minimum_rollback_seconds BIGINT NOT NULL DEFAULT 86400 CHECK(minimum_rollback_seconds>=0),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
