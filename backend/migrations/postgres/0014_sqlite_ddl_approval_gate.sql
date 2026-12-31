-- Human approval gate for generated CREATE TABLE candidates.
CREATE TABLE IF NOT EXISTS runtime.sqlite_ddl_approvals (
    approval_id BIGSERIAL PRIMARY KEY,
    source_database TEXT NOT NULL CHECK (source_database IN ('user','agent')),
    source_table TEXT NOT NULL,
    target_schema TEXT NOT NULL CHECK (
        target_schema IN ('user_domain','agent','runtime','evidence','knowledge','telemetry')
    ),
    target_table TEXT NOT NULL,
    ddl_candidate TEXT NOT NULL,
    ddl_sha256 TEXT NOT NULL CHECK (ddl_sha256 ~ '^[0-9a-f]{64}$'),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending','approved','rejected','applied')),
    approved_by TEXT,
    approved_at TIMESTAMPTZ,
    applied_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (source_database,source_table,target_schema,target_table)
);
COMMENT ON TABLE runtime.sqlite_ddl_approvals IS
    'Explicit human approval gate for exact, checksum-pinned SQLite DDL candidates. Candidate generation never approves or executes DDL.';
